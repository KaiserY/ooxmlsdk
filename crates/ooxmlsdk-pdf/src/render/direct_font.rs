use std::borrow::Cow;
use std::io::Write as _;
use std::sync::Arc;

use emfsdk_render::GdiOutlineScaler;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use pdf_writer::types::{CidFontType, FontFlags, SystemInfo, UnicodeCmap};
use pdf_writer::writers::WMode;
use pdf_writer::{Filter, Finish, Name, Pdf, Rect, Ref, Str};
use rustc_hash::FxHashMap as HashMap;
use skrifa::instance::{Location, Size};
use skrifa::raw::tables::cff::Cff;
use skrifa::raw::{TableProvider, TopLevelTable};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use subsetter::GlyphRemapper;

use super::paint::RgbColor;
use crate::error::{PdfError, Result};
use ooxmlsdk_fonts::FontBytes;
use ooxmlsdk_layout::fonts::FontFaceData;

mod winansi;

const IDENTITY_H: &[u8] = b"Identity-H";
const SUBSET_TAG_LEN: usize = 6;
const PDF_UNITS_PER_EM: f32 = 1000.0;
const SYSTEM_INFO: SystemInfo = SystemInfo {
  registry: Str(b"Adobe"),
  ordering: Str(b"Identity"),
  supplement: 0,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FontHandle(usize);

#[derive(Clone, Copy, Debug)]
pub(super) struct RegisteredGlyph {
  pub(super) cid: u16,
  pub(super) natural_advance_pdf_units: f32,
  pub(super) semantic_conflict: bool,
}

#[derive(Debug)]
struct FontObjects {
  type0: Ref,
  cid: Ref,
  descriptor: Ref,
  cmap: Ref,
  data: Ref,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum GlyphWidths {
  Exact,
  Integer,
  RecordedGdi,
}

impl From<bool> for GlyphWidths {
  fn from(integer: bool) -> Self {
    if integer { Self::Integer } else { Self::Exact }
  }
}

/// The EMF print driver queries TrueType at 1000 ppem. Above all possible
/// (byte-sized) linear thresholds, GDI bypasses the interpreter if the font
/// supplies a valid LTSH. Some fonts ship a stale count after adding glyphs.
fn recorded_grid(face: &DirectFontFace) -> bool {
  use skrifa::raw::tables::head::Flags;
  let Ok(font) = FontRef::from_index(face.data.as_slice(), face.index) else {
    return false;
  };
  if !face.variations.is_empty()
    || font.fvar().is_ok()
    || !font.head().is_ok_and(|head| {
      head
        .flags()
        .contains(Flags::INSTRUCTIONS_MAY_ALTER_ADVANCE_WIDTH)
    })
    || font.glyf().is_err()
  {
    return false;
  }
  let Some(data) = font.data_for_tag(skrifa::Tag::new(b"LTSH")) else {
    return true;
  };
  let [0, 0, hi, lo, thresholds @ ..] = data.as_bytes() else {
    return true;
  };
  let count = u16::from_be_bytes([*hi, *lo]);
  thresholds.len() < usize::from(count) || !font.maxp().is_ok_and(|maxp| maxp.num_glyphs() == count)
}

#[derive(Debug)]
struct DirectFont {
  widths: GlyphWidths,
  scaler: Option<Box<GdiOutlineScaler>>,
  face: DirectFontFace,
  resource_name: Vec<u8>,
  objects: FontObjects,
  metadata: FontMetadata,
  glyphs: GlyphRemapper,
  missing_cells: Option<Box<MissingCells>>,
  codepoints: HashMap<u16, String>,
  advance_widths: HashMap<u16, f32>,
  word_winansi: Option<winansi::WordWinAnsiFont>,
}

// Many controls or bitmap text cells can share one replacement glyph.
// Preserve each ToUnicode mapping while subsetting the glyph only once.
#[derive(Debug)]
struct MissingCells {
  gids: Vec<u16>,
  primary: Vec<u16>,
  aliases: HashMap<String, u16>,
}

impl MissingCells {
  fn new(count: u16) -> Self {
    let primary: Vec<_> = (0..count).collect();
    Self {
      gids: primary.clone(),
      primary,
      aliases: HashMap::default(),
    }
  }

  fn register(&mut self, gid: u16, alias: Option<&str>) -> Result<u16> {
    if let Some(cid) = match alias {
      Some(text) => self.aliases.get(text),
      None => self.primary.get(usize::from(gid)),
    } {
      return Ok(*cid);
    }
    let cid = u16::try_from(self.gids.len())
      .map_err(|_| PdfError::Writer("TrueType subset exceeds the PDF CID range".into()))?;
    self.gids.push(gid);
    if let Some(text) = alias {
      self.aliases.insert(text.into(), cid);
    } else {
      debug_assert_eq!(usize::from(gid), self.primary.len());
      self.primary.push(cid);
    }
    Ok(cid)
  }
}

// Office preserves these legacy names while embedding the
// corresponding Windows TrueType faces. Other substitutions use the
// physical face name.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum OfficeFontAlias {
  ArialSubstitute(Cow<'static, str>),
  Times(Cow<'static, str>),
  BitmapCalibri,
  MetafileSystem,
  MsSansSerif,
  ExcelSemibold(String),
  ExcelAlias {
    face: &'static str,
    name: &'static str,
  },
  WindowsVector(ooxmlsdk_fonts::WindowsVectorFont),
  PowerPointEmbedded(usize),
}

impl OfficeFontAlias {
  fn spelling(family: &str, canonical: &'static str) -> Cow<'static, str> {
    if family == canonical {
      Cow::Borrowed(canonical)
    } else {
      Cow::Owned(family.to_owned())
    }
  }

  fn from_family(family: &str, preserve_spelling: bool) -> Option<Self> {
    let spelling = |canonical| {
      if preserve_spelling {
        Self::spelling(family, canonical)
      } else {
        Cow::Borrowed(canonical)
      }
    };
    if family.eq_ignore_ascii_case("Helvetica") {
      Some(Self::ArialSubstitute(spelling("Helvetica")))
    } else if family.eq_ignore_ascii_case("Times") {
      Some(Self::Times(spelling("Times")))
    } else {
      None
    }
  }

  fn postscript_name(&self, physical_name: &str) -> Option<Cow<'_, str>> {
    let (family, suffix) = match (self, physical_name) {
      (Self::ArialSubstitute(name), "ArialMT") | (Self::Times(name), "TimesNewRomanPSMT") => {
        (name, "")
      }
      (Self::ArialSubstitute(name), "Arial-ItalicMT")
      | (Self::Times(name), "TimesNewRomanPS-ItalicMT") => (name, ",Italic"),
      (Self::ArialSubstitute(name), "Arial-BoldMT")
      | (Self::Times(name), "TimesNewRomanPS-BoldMT") => (name, ",Bold"),
      (Self::ArialSubstitute(name), "Arial-BoldItalicMT")
      | (Self::Times(name), "TimesNewRomanPS-BoldItalicMT") => (name, ",BoldItalic"),
      (Self::BitmapCalibri, "MingLiU-ExtB" | "SimSun") => return Some(Cow::Borrowed("Calibri")),
      (Self::MetafileSystem, "SimSun") => return Some(Cow::Borrowed("Arial")),
      (Self::MsSansSerif, "ArialMT") => return Some(Cow::Borrowed("MS Sans Serif")),
      (Self::ExcelSemibold(name), _) => return Some(Cow::Borrowed(name)),
      (Self::ExcelAlias { face, name }, actual) if *face == actual => {
        return Some(Cow::Borrowed(name));
      }
      (Self::WindowsVector(font), _) => return Some(Cow::Borrowed(font.family())),
      _ => return None,
    };
    if suffix.is_empty() {
      Some(Cow::Borrowed(family))
    } else {
      Some(Cow::Owned(format!("{family}{suffix}")))
    }
  }
}

#[derive(Clone, Copy)]
pub(super) enum TextFontNames<'a> {
  Physical,
  Word(Option<&'a str>),
  Excel(&'a str),
  ExcelSemibold(&'a super::paint::TextStyle<'a>),
  ExcelAlias {
    face: &'static str,
    name: &'static str,
  },
  PowerPoint(&'a str),
}

impl<'a> TextFontNames<'a> {
  pub(super) fn excel(family: &'a str, fallback: Option<&str>, size_pt: f32) -> Self {
    // Excel uses localized PostScript names for GDI vertical families
    // and the fixed GB2312 substitute. Horizontal authored names (even
    // the Chinese spellings) retain the English PostScript name.
    let vertical = family.starts_with('@');
    let explicit = family.eq_ignore_ascii_case("NSimSun") || family == "新宋体";
    match fallback {
      Some("Arial") if family.eq_ignore_ascii_case("MS Sans Serif") => Self::ExcelAlias {
        face: "ArialMT",
        // Excel retains the bitmap name through the 72-dot strike. The
        // next strike (80 dots at 600 dpi) carries the outline face name.
        name: if size_pt <= 8.64 {
          "MS Sans Serif"
        } else {
          "Arial"
        },
      },
      Some("NSimSun") if !explicit => Self::ExcelAlias {
        face: "NSimSun",
        name: "新宋体",
      },
      Some("SimSun") if vertical => Self::ExcelAlias {
        face: "SimSun",
        name: "宋体",
      },
      Some("SimHei") if vertical => Self::ExcelAlias {
        face: "SimHei",
        name: "黑体",
      },
      _ => Self::Excel(family),
    }
  }

  fn office_alias(self) -> Option<OfficeFontAlias> {
    match self {
      Self::Physical | Self::Word(None) | Self::ExcelSemibold(_) => None,
      // Excel retains the spelling of GDI charset aliases, including the
      // style suffix, only when the embedded TrueType face is Arial.
      Self::Excel(family) => ["Arial Cyr", "Arial Tur"]
        .into_iter()
        .find(|name| family.eq_ignore_ascii_case(name))
        .map(|name| OfficeFontAlias::ArialSubstitute(OfficeFontAlias::spelling(family, name)))
        .or_else(|| OfficeFontAlias::from_family(family, false)),
      Self::Word(Some(family)) => OfficeFontAlias::from_family(family, false),
      Self::ExcelAlias { face, name } => Some(OfficeFontAlias::ExcelAlias { face, name }),
      Self::PowerPoint(family) => OfficeFontAlias::from_family(family, true),
    }
  }
}

#[derive(Clone, Debug)]
struct DirectFontFace {
  office_alias: Option<OfficeFontAlias>,
  word_names: bool,
  data: Arc<FontBytes>,
  index: u32,
  id: Arc<str>,
  variations: Arc<[DirectFontVariation]>,
}

impl DirectFontFace {
  fn from_layout(face: &FontFaceData) -> Self {
    let variations = face
      .named_instance
      .as_ref()
      .and_then(|instance| {
        let font = FontRef::from_index(face.data.as_slice(), face.index).ok()?;
        let named = font.named_instances().get(instance.index as usize)?;
        Some(
          font
            .axes()
            .iter()
            .zip(named.user_coords())
            .map(|(axis, value)| DirectFontVariation {
              tag: axis.tag().to_be_bytes(),
              value,
            })
            .collect::<Vec<_>>(),
        )
      })
      .unwrap_or_default();
    Self {
      office_alias: None,
      word_names: false,
      data: face.data.clone(),
      index: face.index,
      id: Arc::from(face.id()),
      variations: variations.into(),
    }
  }

  fn key(&self, widths: GlyphWidths) -> DirectFontKey {
    DirectFontKey {
      widths,
      office_alias: self.office_alias.clone(),
      word_names: self.word_names,
      id: self.id.clone(),
      index: self.index,
      variations: self
        .variations
        .iter()
        .map(|variation| DirectFontVariationKey {
          tag: variation.tag,
          value_bits: variation.value.to_bits(),
        })
        .collect(),
    }
  }

  fn id(&self) -> &str {
    &self.id
  }

  fn location(&self, face: &FontRef<'_>) -> Location {
    face.axes().location(
      self
        .variations
        .iter()
        .map(|variation| (skrifa::Tag::new(&variation.tag), variation.value)),
    )
  }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct DirectFontKey {
  widths: GlyphWidths,
  office_alias: Option<OfficeFontAlias>,
  word_names: bool,
  id: Arc<str>,
  index: u32,
  variations: Vec<DirectFontVariationKey>,
}

#[derive(Clone, Copy, Debug)]
struct DirectFontVariation {
  tag: [u8; 4],
  value: f32,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct DirectFontVariationKey {
  tag: [u8; 4],
  value_bits: u32,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum DirectExternalFontCacheKey {
  Resolved(usvg::FontKey),
  Source(usvg::fontdb::ID),
}

#[derive(Clone, Debug)]
struct DirectExternalFontSource {
  data: Arc<FontBytes>,
  index: u32,
  id: Arc<str>,
  units_per_em: f32,
  num_glyphs: u32,
  supported_axes: Vec<[u8; 4]>,
}

#[derive(Clone, Debug)]
struct FontMetadata {
  postscript_name: String,
  is_cff: bool,
  bbox: [f32; 4],
  ascent: f32,
  descent: f32,
  cap_height: f32,
  italic_angle: f32,
  stem_v: f32,
  serif: bool,
  monospaced: bool,
  word_synthetic_bold_stroke: bool,
  powerpoint_heavy_regular: bool,
}

#[derive(Debug, Default)]
pub(super) struct DirectFontSet {
  pub(super) synthetic_outlines: ooxmlsdk_layout::text_metrics::GdiSyntheticBoldOutlines,
  by_face: HashMap<DirectFontKey, usize>,
  fonts: Vec<DirectFont>,
  last_face: Option<(DirectFontKey, usize)>,
  external_sources: HashMap<DirectExternalFontCacheKey, DirectExternalFontSource>,
  word_missing_glyph_faces: [Option<Option<FontFaceData>>; 2],
}

type SymbolLayers = smallvec::SmallVec<[(u32, RgbColor); 8]>;

// Word emits the COLR v0 layers of a symbol at one origin. Read the whole
// stack before painting so unsupported alpha or an invalid palette can
// fall back to the base glyph without leaving a partial symbol on the page.
pub(super) fn opaque_symbol_layers(
  face: &FontFaceData,
  glyph_id: u32,
  foreground: RgbColor,
) -> Option<SymbolLayers> {
  let font = FontRef::from_index(face.data.as_slice(), face.index).ok()?;
  symbol_layers(font, glyph_id, foreground)
}

fn symbol_layers<'a>(
  font: impl TableProvider<'a>,
  glyph_id: u32,
  foreground: RgbColor,
) -> Option<SymbolLayers> {
  let colr = font.colr().ok()?;
  let range = colr.v0_base_glyph(GlyphId::new(glyph_id))?;
  let layers = colr.layer_records()?.ok()?.get(range)?;
  if layers.is_empty() {
    return None;
  }
  let cpal = font.cpal().ok()?;
  let first = usize::from(cpal.color_record_indices().first()?.get());
  let palette = cpal
    .color_records_array()?
    .ok()?
    .get(first..first + usize::from(cpal.num_palette_entries()))?;
  let glyph_count = font.maxp().ok()?.num_glyphs();
  layers
    .iter()
    .map(|layer| {
      let id = layer.glyph_id();
      let index = layer.palette_index();
      if id.to_u16() >= glyph_count {
        return None;
      }
      let color = if index == u16::MAX {
        foreground
      } else {
        let entry = palette.get(usize::from(index))?;
        if entry.alpha() != u8::MAX {
          return None;
        }
        RgbColor {
          r: entry.red(),
          g: entry.green(),
          b: entry.blue(),
        }
      };
      Some((id.to_u32(), color))
    })
    .collect()
}

pub(super) fn word_gb2312_face(face: &FontRef<'_>) -> bool {
  face
    .os2()
    .ok()
    .and_then(|os2| os2.ul_code_page_range_1())
    .is_some_and(|pages| pages & (1 << 18) != 0)
}

impl DirectFontSet {
  pub(super) fn word_missing_glyph_face(&mut self, source: &FontFaceData) -> Option<FontFaceData> {
    // Word's transparent BMP private-use carrier follows the realized
    // charset. GB2312 SimSun and YaHei select SimSun, while Big5, Korean,
    // Japanese and Western faces select Calibri under both bitmap options.
    let gb2312 = FontRef::from_index(source.data.as_slice(), source.index)
      .is_ok_and(|face| word_gb2312_face(&face));
    self.word_missing_glyph_faces[usize::from(gb2312)]
      .get_or_insert_with(|| {
        ooxmlsdk_layout::fonts::FontResolver::default().cached_text_face(
          &ooxmlsdk_layout::common::TextStyle {
            font_family: Some(if gb2312 { "SimSun" } else { "Calibri" }.into()),
            ..Default::default()
          },
        )
      })
      .clone()
  }

  pub(super) fn register_face(
    &mut self,
    face: &FontFaceData,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<FontHandle> {
    self.register_direct_face(DirectFontFace::from_layout(face), GlyphWidths::Exact, alloc)
  }

  pub(super) fn register_word_device_face(
    &mut self,
    face: &FontFaceData,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<FontHandle> {
    self.register_direct_face(
      DirectFontFace::from_layout(face),
      GlyphWidths::Integer,
      alloc,
    )
  }

  pub(super) fn register_text_face(
    &mut self,
    face: &FontFaceData,
    widths: GlyphWidths,
    names: TextFontNames<'_>,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<FontHandle> {
    let office_alias = match names {
      TextFontNames::ExcelSemibold(style) => excel_semibold_alias(face, style),
      _ => names.office_alias(),
    };
    let word_names = matches!(names, TextFontNames::Word(_));
    if office_alias.is_none() && !word_names && widths != GlyphWidths::RecordedGdi {
      return if widths == GlyphWidths::Integer {
        self.register_word_device_face(face, alloc)
      } else {
        self.register_face(face, alloc)
      };
    }
    let mut direct_face = DirectFontFace::from_layout(face);
    direct_face.office_alias = office_alias;
    direct_face.word_names = word_names;
    self.register_direct_face(direct_face, widths, alloc)
  }

  pub(super) fn register_powerpoint_embedded_face(
    &mut self,
    face: &FontFaceData,
    index: usize,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<FontHandle> {
    let mut direct_face = DirectFontFace::from_layout(face);
    direct_face.office_alias = Some(OfficeFontAlias::PowerPointEmbedded(index));
    self.register_direct_face(direct_face, GlyphWidths::Integer, alloc)
  }

  pub(super) fn register_bitmap_semantic_face(
    &mut self,
    face: &FontFaceData,
    integer_widths: bool,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<FontHandle> {
    let mut direct_face = DirectFontFace::from_layout(face);
    // Native CFF bitmap carriers keep the requested Calibri resource name
    // while embedding the physical GDI charset/family substitute. Keep this
    // alias in the resource key; ordinary text in that face is independent.
    direct_face.office_alias = Some(OfficeFontAlias::BitmapCalibri);
    self.register_direct_face(direct_face, integer_widths.into(), alloc)
  }

  pub(super) fn register_metafile_face(
    &mut self,
    face: &FontFaceData,
    metafile_font: super::paint::MetafileFont,
    integer_widths: bool,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<FontHandle> {
    // Keep the printer resource name and the actual outline program together.
    // Ordinary text using the same physical face has a separate resource key.
    let mut source = DirectFontFace::from_layout(face);
    source.office_alias = match metafile_font {
      super::paint::MetafileFont::StockSystem => Some(OfficeFontAlias::MetafileSystem),
      super::paint::MetafileFont::MsSansSerif => Some(OfficeFontAlias::MsSansSerif),
      super::paint::MetafileFont::Outline
      | super::paint::MetafileFont::UnpairedSurrogate
      | super::paint::MetafileFont::BitmapSymbol => None,
    };
    self.register_direct_face(source, integer_widths.into(), alloc)
  }

  pub(super) fn register_windows_vector_face(
    &mut self,
    face: &FontFaceData,
    font: ooxmlsdk_fonts::WindowsVectorFont,
    integer_widths: bool,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<FontHandle> {
    let mut source = DirectFontFace::from_layout(face);
    // Preserve the Windows device font name with the embedded outline
    // substitute, including for PDF/A where a font program is required.
    source.office_alias = Some(OfficeFontAlias::WindowsVector(font));
    self.register_direct_face(source, integer_widths.into(), alloc)
  }

  fn register_external_face(
    &mut self,
    data: Arc<FontBytes>,
    index: u32,
    id: Arc<str>,
    variations: Arc<[DirectFontVariation]>,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<FontHandle> {
    self.register_direct_face(
      DirectFontFace {
        office_alias: None,
        word_names: false,
        data,
        index,
        id,
        variations,
      },
      GlyphWidths::Exact,
      alloc,
    )
  }

  pub(super) fn register_usvg_span_face(
    &mut self,
    tree: &usvg::Tree,
    span: &usvg::layout::Span,
    font_id: usvg::FontKey,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<(FontHandle, f32, u32)> {
    self.register_usvg_face(
      DirectExternalFontCacheKey::Resolved(font_id),
      || tree.font(font_id).cloned(),
      &span.variations,
      span.font_optical_sizing,
      span.font_size.get(),
      alloc,
    )
  }

  pub(super) fn register_usvg_source_face(
    &mut self,
    database: &usvg::fontdb::Database,
    font_id: usvg::fontdb::ID,
    font_size: f32,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<(FontHandle, f32, u32)> {
    self.register_usvg_face(
      DirectExternalFontCacheKey::Source(font_id),
      || {
        let (source, index) = database.face_source(font_id)?;
        match source {
          usvg::fontdb::Source::Binary(data) => Some(usvg::FontData { data, index }),
          _ => database.with_face_data(font_id, |bytes, index| {
            usvg::FontData::new(bytes.to_vec(), index)
          }),
        }
      },
      &[],
      usvg::FontOpticalSizing::Auto,
      font_size,
      alloc,
    )
  }

  fn register_usvg_face(
    &mut self,
    cache_key: DirectExternalFontCacheKey,
    load: impl FnOnce() -> Option<usvg::FontData>,
    declared_variations: &[usvg::FontVariation],
    font_optical_sizing: usvg::FontOpticalSizing,
    font_size: f32,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<(FontHandle, f32, u32)> {
    if let std::collections::hash_map::Entry::Vacant(entry) = self.external_sources.entry(cache_key)
    {
      let usvg::FontData { data, index } = load().ok_or_else(|| {
        PdfError::Writer(format!(
          "OfficeMath SVG font {cache_key:?} data could not be read"
        ))
      })?;
      let data = Arc::new(FontBytes::from(data));
      let face = FontRef::from_index(data.as_slice(), index).map_err(|error| {
        PdfError::Writer(format!(
          "OfficeMath SVG font {cache_key:?} face {index} could not be parsed: {error}"
        ))
      })?;
      let units_per_em = f32::from(
        face
          .head()
          .map_err(|error| {
            PdfError::Writer(format!(
              "OfficeMath SVG font {cache_key:?} face {index} has no head table: {error}"
            ))
          })?
          .units_per_em(),
      );
      if !units_per_em.is_finite() || units_per_em <= 0.0 {
        return Err(PdfError::Writer(format!(
          "OfficeMath SVG font {cache_key:?} face {index} has an invalid units-per-em value"
        )));
      }
      let num_glyphs = face.glyph_names().num_glyphs();
      let supported_axes = face
        .axes()
        .iter()
        .map(|axis| axis.tag().to_be_bytes())
        .collect();
      let stable_id = Arc::from(format!(
        "office-math-svg-font:{}:{index}",
        uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, data.as_slice())
      ));
      entry.insert(DirectExternalFontSource {
        data,
        index,
        id: stable_id,
        units_per_em,
        num_glyphs,
        supported_axes,
      });
    }

    let source = self
      .external_sources
      .get(&cache_key)
      .expect("OfficeMath SVG font source was inserted above")
      .clone();
    let mut variations = Vec::<DirectFontVariation>::new();
    for variation in declared_variations {
      if !source.supported_axes.contains(&variation.tag) {
        continue;
      }
      if let Some(existing) = variations
        .iter_mut()
        .find(|existing| existing.tag == variation.tag)
      {
        existing.value = variation.value;
      } else {
        variations.push(DirectFontVariation {
          tag: variation.tag,
          value: variation.value,
        });
      }
    }
    const OPTICAL_SIZE_TAG: [u8; 4] = *b"opsz";
    if font_optical_sizing == usvg::FontOpticalSizing::Auto
      && source.supported_axes.contains(&OPTICAL_SIZE_TAG)
      && !variations
        .iter()
        .any(|variation| variation.tag == OPTICAL_SIZE_TAG)
    {
      variations.push(DirectFontVariation {
        tag: OPTICAL_SIZE_TAG,
        value: font_size,
      });
    }
    if variations
      .iter()
      .any(|variation| !variation.value.is_finite())
    {
      return Err(PdfError::Writer(
        "OfficeMath SVG font variation contains a non-finite value".to_string(),
      ));
    }
    variations.sort_by_key(|variation| variation.tag);
    let handle = self.register_external_face(
      source.data,
      source.index,
      source.id,
      variations.into(),
      alloc,
    )?;
    Ok((handle, source.units_per_em, source.num_glyphs))
  }

  fn register_direct_face(
    &mut self,
    face: DirectFontFace,
    widths: GlyphWidths,
    mut alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<FontHandle> {
    // Widths belong to the positioning contract, not just the physical face.
    // Exact cluster painting and device text must not share one /W array:
    // rounding also changes ActualText's extraction bounds, even when TJ
    // compensates the visible pen positions.
    let key = face.key(widths);
    if let Some((last_key, index)) = self.last_face.as_ref()
      && last_key == &key
    {
      return Ok(FontHandle(*index));
    }

    if let Some(&index) = self.by_face.get(&key) {
      self.last_face = Some((key, index));
      return Ok(FontHandle(index));
    }

    let index = self.fonts.len();
    let metadata = FontMetadata::from_face(&face)?;
    let (widths, scaler) = if widths == GlyphWidths::RecordedGdi {
      if recorded_grid(&face) {
        (
          widths,
          GdiOutlineScaler::monochrome(face.data.clone(), face.index, PDF_UNITS_PER_EM as u16)
            .map(Box::new),
        )
      } else {
        (GlyphWidths::Integer, None)
      }
    } else {
      (widths, None)
    };
    self.fonts.push(DirectFont {
      widths,
      scaler,
      face: face.clone(),
      resource_name: format!("F{index}").into_bytes(),
      objects: FontObjects {
        type0: alloc()?,
        cid: alloc()?,
        descriptor: alloc()?,
        cmap: alloc()?,
        data: alloc()?,
      },
      metadata,
      glyphs: GlyphRemapper::new(),
      missing_cells: None,
      codepoints: HashMap::default(),
      advance_widths: HashMap::default(),
      word_winansi: None,
    });
    self.by_face.insert(key.clone(), index);
    self.last_face = Some((key, index));
    Ok(FontHandle(index))
  }

  pub(super) fn register_glyph(
    &mut self,
    handle: FontHandle,
    glyph_id: u32,
    semantic_text: Option<&str>,
  ) -> Result<RegisteredGlyph> {
    let font = self
      .fonts
      .get_mut(handle.0)
      .ok_or_else(|| PdfError::Writer("direct font handle is out of range".to_string()))?;
    let glyph_id = u16::try_from(glyph_id).map_err(|_| {
      PdfError::Writer(format!(
        "OpenType glyph ID {glyph_id} exceeds the CID font range"
      ))
    })?;
    let gid = font.glyphs.remap(glyph_id);
    let bitmap = matches!(font.face.office_alias, Some(OfficeFontAlias::BitmapCalibri));
    let alias = semantic_text.filter(|text| {
      if (gid != 0 && !bitmap) || font.metadata.is_cff || text.is_empty() {
        return false;
      }
      let primary = match &font.missing_cells {
        Some(cells) => cells.primary.get(usize::from(gid)).copied(),
        None => Some(gid),
      };
      primary
        .and_then(|cid| font.codepoints.get(&cid))
        .is_some_and(|first| {
          first != *text
            && (bitmap
              || font.missing_cells.is_some()
              || matches!(first.as_bytes(), [1..=31 | 127])
              || matches!(text.as_bytes(), [1..=31 | 127]))
        })
    });
    if alias.is_some() && font.missing_cells.is_none() {
      font.missing_cells = Some(Box::new(MissingCells::new(font.glyphs.num_gids())));
    }
    let cid = match &mut font.missing_cells {
      Some(cells) => cells.register(gid, alias)?,
      None => gid,
    };
    let semantic_conflict = if let Some(semantic_text) = semantic_text {
      match font.codepoints.get(&cid) {
        Some(existing) => existing != semantic_text,
        None => {
          font.codepoints.insert(cid, semantic_text.to_string());
          false
        }
      }
    } else {
      false
    };

    let natural_advance_pdf_units = if let Some(width) = font.advance_widths.get(&glyph_id) {
      *width
    } else {
      let face =
        FontRef::from_index(font.face.data.as_slice(), font.face.index).map_err(|error| {
          PdfError::Writer(format!(
            "resolved PDF font binary could not be parsed: font_id={} face_index={} error={error}",
            font.face.id(),
            font.face.index
          ))
        })?;
      let location = font.face.location(&face);
      let metrics = face.glyph_metrics(Size::new(PDF_UNITS_PER_EM), &location);
      let width = metrics
        .advance_width(GlyphId::new(u32::from(glyph_id)))
        .unwrap_or(0.0);
      if !width.is_finite() {
        return Err(PdfError::Writer(format!(
          "font {} glyph {glyph_id} has a non-finite advance width",
          font.face.id()
        )));
      }
      let width = font.pdf_width(glyph_id, width);
      font.advance_widths.insert(glyph_id, width);
      width
    };

    Ok(RegisteredGlyph {
      cid,
      natural_advance_pdf_units,
      semantic_conflict,
    })
  }

  pub(super) fn resource(&self, handle: FontHandle) -> Result<(&[u8], Ref)> {
    let font = self
      .fonts
      .get(handle.0)
      .ok_or_else(|| PdfError::Writer("direct font handle is out of range".to_string()))?;
    Ok((&font.resource_name, font.objects.type0))
  }

  pub(super) fn enable_word_winansi(
    &mut self,
    handle: FontHandle,
    alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<bool> {
    let font = self
      .fonts
      .get_mut(handle.0)
      .ok_or_else(|| PdfError::Writer("direct font handle is out of range".to_string()))?;
    if font.metadata.is_cff {
      return Ok(false);
    }
    if font.word_winansi.is_none() {
      font.word_winansi = Some(winansi::WordWinAnsiFont::new(
        format!("F{}W", handle.0).into_bytes(),
        alloc,
      )?);
    }
    Ok(true)
  }

  pub(super) fn word_winansi_resource(&self, handle: FontHandle) -> Result<(&[u8], Ref)> {
    self
      .fonts
      .get(handle.0)
      .and_then(|font| font.word_winansi.as_ref())
      .map(winansi::WordWinAnsiFont::resource)
      .ok_or_else(|| PdfError::Writer("Word WinAnsi font has not been registered".into()))
  }

  pub(super) fn register_word_winansi_control(
    &mut self,
    handle: FontHandle,
    code: u8,
  ) -> Result<RegisteredGlyph> {
    // Preserve the source .notdef advance. WinAnsi's character name chooses
    // paint/extraction independently through the shared subset's cmap.
    let registered = self.register_glyph(handle, 0, None)?;
    self.fonts[handle.0]
      .word_winansi
      .as_mut()
      .ok_or_else(|| PdfError::Writer("Word WinAnsi font has not been registered".into()))?
      .register_width(code, registered.natural_advance_pdf_units)?;
    Ok(RegisteredGlyph {
      cid: u16::from(code),
      ..registered
    })
  }

  pub(super) fn word_synthetic_bold_stroke(&self, handle: FontHandle) -> bool {
    self
      .fonts
      .get(handle.0)
      .is_some_and(|font| font.metadata.word_synthetic_bold_stroke)
  }

  pub(super) fn powerpoint_heavy_regular(&self, handle: FontHandle) -> bool {
    self
      .fonts
      .get(handle.0)
      .is_some_and(|font| font.metadata.powerpoint_heavy_regular)
  }

  pub(super) fn write_objects(
    &self,
    pdf: &mut Pdf,
    mut alloc: impl FnMut() -> Result<Ref>,
  ) -> Result<()> {
    for font in &self.fonts {
      font.write(pdf, &mut alloc)?;
    }
    Ok(())
  }
}

impl DirectFont {
  fn pdf_width(&self, glyph_id: u16, design: f32) -> f32 {
    match self.widths {
      GlyphWidths::Exact => design,
      GlyphWidths::Integer => design.round(),
      // Disabled programs still round via the GDI 26.6 grid.
      GlyphWidths::RecordedGdi => self
        .scaler
        .as_ref()
        .and_then(|scaler| scaler.glyph_advance_px(u32::from(glyph_id)))
        .map_or_else(
          || ((design * 64.).round() / 64.).round(),
          |width| width as f32,
        ),
    }
  }

  fn write(&self, pdf: &mut Pdf, alloc: &mut impl FnMut() -> Result<Ref>) -> Result<()> {
    let variation_coordinates = self
      .face
      .variations
      .iter()
      .map(|variation| (subsetter::Tag::new(&variation.tag), variation.value))
      .collect::<Vec<_>>();
    let mut subset = subsetter::subset_with_variations(
      self.face.data.as_slice(),
      self.face.index,
      &variation_coordinates,
      &self.glyphs,
    )
    .map_err(|error| {
      PdfError::Writer(format!(
        "failed to subset PDF font {} at face {}: {error}",
        self.face.id(),
        self.face.index
      ))
    })?;
    if self.word_winansi.is_some() {
      subset = winansi::with_subset_cmap(&subset, &self.face, &self.glyphs)?;
    }
    let embedded = if self.metadata.is_cff {
      let subset_face = FontRef::new(&subset)
        .map_err(|error| PdfError::Writer(format!("failed to parse CFF font subset: {error}")))?;
      subset_face
        .data_for_tag(Cff::TAG)
        .ok_or_else(|| PdfError::Writer("CFF subset has no CFF table".to_string()))?
        .as_bytes()
    } else {
      subset.as_slice()
    };

    let base_name = self.base_font_name();
    let type0_name = if self.metadata.is_cff {
      format!("{base_name}-Identity-H")
    } else {
      base_name.clone()
    };
    pdf
      .type0_font(self.objects.type0)
      .base_font(Name(type0_name.as_bytes()))
      .encoding_predefined(Name(IDENTITY_H))
      .descendant_font(self.objects.cid)
      .to_unicode(self.objects.cmap);

    let face =
      FontRef::from_index(self.face.data.as_slice(), self.face.index).map_err(|error| {
        PdfError::Writer(format!(
          "resolved PDF font binary could not be parsed while writing widths: {error}"
        ))
      })?;
    let location = self.face.location(&face);
    let metrics = face.glyph_metrics(Size::new(PDF_UNITS_PER_EM), &location);
    let widths = self
      .glyphs
      .remapped_gids()
      .map(|glyph_id| {
        self
          .advance_widths
          .get(&glyph_id)
          .copied()
          .unwrap_or_else(|| {
            let width = metrics
              .advance_width(GlyphId::new(u32::from(glyph_id)))
              .unwrap_or(0.0);
            self.pdf_width(glyph_id, width)
          })
      })
      .collect::<Vec<_>>();

    let (widths, map) = if let Some(cells) = &self.missing_cells {
      let id = alloc()?;
      let bytes: Vec<_> = cells
        .gids
        .iter()
        .flat_map(|gid| gid.to_be_bytes())
        .collect();
      pdf
        .stream(id, &deflate(&bytes)?)
        .filter(Filter::FlateDecode);
      (
        cells
          .gids
          .iter()
          .map(|&gid| widths[usize::from(gid)])
          .collect(),
        Some(id),
      )
    } else {
      (widths, None)
    };
    let mut cid = pdf.cid_font(self.objects.cid);
    cid
      .subtype(if self.metadata.is_cff {
        CidFontType::Type0
      } else {
        CidFontType::Type2
      })
      .base_font(Name(base_name.as_bytes()))
      .system_info(SYSTEM_INFO)
      .font_descriptor(self.objects.descriptor)
      .default_width(0.0);
    if let Some(id) = map {
      cid.cid_to_gid_map_stream(id);
    } else if !self.metadata.is_cff {
      cid.cid_to_gid_map_predefined(Name(b"Identity"));
    }
    let count = widths.len();
    cid.widths().consecutive(0, widths).finish();
    cid.finish();

    self.metadata.write_descriptor(
      pdf,
      self.objects.descriptor,
      self.objects.data,
      &base_name,
      font_descriptor_flags(&self.metadata),
    );
    if let Some(winansi) = &self.word_winansi {
      winansi.write(pdf, &base_name, &self.metadata, self.objects.data)?;
    }

    let mut cmap = UnicodeCmap::new(Name(b"Custom"), SYSTEM_INFO);
    for cid in (0..=u16::MAX).take(count) {
      if let Some(text) = self.codepoints.get(&cid)
        && !text.is_empty()
      {
        cmap.pair_with_multiple(cid, text.chars());
      }
    }
    let cmap = deflate(&cmap.finish())?;
    pdf
      .cmap(self.objects.cmap, &cmap)
      .writing_mode(WMode::Horizontal)
      .filter(Filter::FlateDecode);

    let embedded = deflate(embedded)?;
    let mut stream = pdf.stream(self.objects.data, &embedded);
    stream.filter(Filter::FlateDecode);
    if self.metadata.is_cff {
      stream.pair(Name(b"Subtype"), Name(b"CIDFontType0C"));
    }
    stream.finish();
    Ok(())
  }

  fn base_font_name(&self) -> String {
    const REST_LEN: usize = SUBSET_TAG_LEN + 1 + 1 + IDENTITY_H.len();
    // ISO 19005 constrains PDF/A names to 127 bytes. Reserve the subset tag
    // and the possible Type0 `-Identity-H` suffix even for ordinary output so
    // the same embedded-font identity remains valid when conformance arrives.
    const MAX_POSTSCRIPT_NAME_LEN: usize = 127 - REST_LEN;
    let mut end = self
      .metadata
      .postscript_name
      .len()
      .min(MAX_POSTSCRIPT_NAME_LEN);
    while end > 0 && !self.metadata.postscript_name.is_char_boundary(end) {
      end -= 1;
    }
    format!(
      "{}+{}",
      subset_tag(&self.face, &self.glyphs),
      &self.metadata.postscript_name[..end]
    )
  }
}

fn font_descriptor_flags(metadata: &FontMetadata) -> FontFlags {
  let mut flags = FontFlags::empty();
  flags.set(FontFlags::SERIF, metadata.serif);
  flags.set(FontFlags::FIXED_PITCH, metadata.monospaced);
  flags.set(FontFlags::ITALIC, metadata.italic_angle != 0.0);
  flags.insert(FontFlags::SYMBOLIC);
  // PDF 1.7 section 5.7 defines SmallCap as a property of the embedded
  // typeface: its lowercase glyphs must themselves be scaled uppercase
  // designs. A regular face stays regular even when the layout has already
  // selected or synthesized small-cap glyphs.
  flags
}

impl FontMetadata {
  fn write_descriptor(
    &self,
    pdf: &mut Pdf,
    reference: Ref,
    data: Ref,
    name: &str,
    flags: FontFlags,
  ) {
    let mut descriptor = pdf.font_descriptor(reference);
    descriptor
      .name(Name(name.as_bytes()))
      .flags(flags)
      .bbox(Rect::new(
        self.bbox[0],
        self.bbox[1],
        self.bbox[2],
        self.bbox[3],
      ))
      .italic_angle(self.italic_angle)
      .ascent(self.ascent)
      .descent(self.descent)
      .cap_height(self.cap_height)
      .stem_v(self.stem_v);
    if self.is_cff {
      descriptor.font_file3(data);
    } else {
      descriptor.font_file2(data);
    }
    descriptor.finish();
  }

  fn from_face(face_data: &DirectFontFace) -> Result<Self> {
    let face =
      FontRef::from_index(face_data.data.as_slice(), face_data.index).map_err(|error| {
        PdfError::Writer(format!(
          "resolved PDF font binary could not be parsed: font_id={} face_index={} error={error}",
          face_data.id(),
          face_data.index
        ))
      })?;
    let is_glyf = face.glyf().is_ok();
    let is_cff = face.cff().is_ok();
    let is_cff2 = face.cff2().is_ok();
    if !is_glyf && !is_cff && !is_cff2 {
      return Err(PdfError::DirectWriterUnsupported {
        feature: "fonts without TrueType or CFF outlines",
      });
    }

    let location = face_data.location(&face);
    let metrics = face.metrics(Size::new(PDF_UNITS_PER_EM), &location);
    let fallback_bounds = metrics.bounds.unwrap_or_default();
    let fallback_bbox = [
      fallback_bounds.x_min,
      fallback_bounds.y_min,
      fallback_bounds.x_max,
      fallback_bounds.y_max,
    ];
    let (bbox, ascent, descent, cap_height) = match (face.head(), face.hhea(), face.os2()) {
      (Ok(head), Ok(hhea), Ok(os2)) => {
        let units_per_em = f32::from(head.units_per_em());
        if units_per_em <= 0.0 {
          return Err(PdfError::Writer(format!(
            "font {} has a zero units-per-em value",
            face_data.id()
          )));
        }
        let scale = PDF_UNITS_PER_EM / units_per_em;
        let scaled = |value: i16| f32::from(value) * scale;
        let typo_ascent = scaled(os2.s_typo_ascender());
        let typo_descent = scaled(os2.s_typo_descender());
        (
          [
            scaled(head.x_min()),
            typo_descent,
            scaled(head.x_max()),
            typo_ascent,
          ],
          scaled(hhea.ascender().to_i16()),
          scaled(hhea.descender().to_i16()),
          // Word's fixed writer uses OS/2.sTypoAscender here; this is the
          // source-backed value written directly into the font descriptor.
          typo_ascent,
        )
      }
      _ => (
        fallback_bbox,
        metrics.ascent,
        metrics.descent,
        metrics.cap_height.unwrap_or(metrics.ascent),
      ),
    };
    if !bbox.into_iter().all(f32::is_finite)
      || !ascent.is_finite()
      || !descent.is_finite()
      || !cap_height.is_finite()
    {
      return Err(PdfError::Writer(format!(
        "font {} has non-finite PDF descriptor metrics",
        face_data.id()
      )));
    }

    let postscript_name = font_postscript_name(&face).unwrap_or_else(|| "unknown".to_string());
    let postscript_name =
      if let Some(OfficeFontAlias::PowerPointEmbedded(index)) = &face_data.office_alias {
        index.to_string()
      } else if let Some(alias_name) = face_data
        .office_alias
        .as_ref()
        .and_then(|alias| alias.postscript_name(&postscript_name))
      {
        alias_name.into_owned()
      } else if face_data.word_names && is_glyf {
        word_truetype_font_name(&face, &postscript_name).to_owned()
      } else {
        postscript_name
      };
    let weight = face.attributes().weight.value();
    Ok(Self {
      serif: postscript_name.contains("Serif"),
      postscript_name,
      is_cff,
      bbox,
      ascent,
      descent,
      cap_height,
      italic_angle: metrics.italic_angle,
      stem_v: 10.0 + 0.244 * (weight - 50.0),
      monospaced: metrics.is_monospace,
      powerpoint_heavy_regular: face
        .os2()
        .is_ok_and(|os2| powerpoint_heavy_regular(os2.us_weight_class(), os2.fs_selection())),
      // Native Word controls isolate OS/2 weight with identical outlines:
      // 100/200/299/300/301/399/400/401/450/499/500/501/550/600/700.
      // Only regular weights 300 and 400 acquire a PDF synthetic stroke.
      // Word's EMF requests natural_weight+300 for all these bold runs, and
      // GDI can still synthesize their metrics. Keep this PDF paint decision
      // separate from layout synthesis and cache it with the physical face.
      // CFF controls with the same outlines at 299/300/301/399/400/401/500/600
      // confirm the same rule; e.g. a medium CFF face must not acquire a stroke.
      word_synthetic_bold_stroke: (!is_glyf && !is_cff)
        || face.os2().map_or(true, |os2| {
          word_synthetic_bold_weight(os2.us_weight_class())
        }),
    })
  }
}

fn word_synthetic_bold_weight(weight: u16) -> bool {
  matches!(weight, 300 | 400)
}

fn powerpoint_heavy_regular(
  weight: u16,
  selection: skrifa::raw::tables::os2::SelectionFlags,
) -> bool {
  use skrifa::raw::tables::os2::SelectionFlags;
  // PowerPoint adds a stroke to Arial Black and Rockwell Extra Bold.
  // Script MT Bold also sets REGULAR but already has the requested 700 weight.
  weight > 700
    && selection.contains(SelectionFlags::REGULAR)
    && !selection.contains(SelectionFlags::BOLD)
}

fn font_postscript_name(face: &FontRef<'_>) -> Option<String> {
  let name = face
    .localized_strings(skrifa::string::StringId::POSTSCRIPT_NAME)
    .english_or_first()?
    .to_string();
  (!name.is_empty()).then_some(name)
}

fn excel_semibold_alias(
  face: &FontFaceData,
  style: &super::paint::TextStyle<'_>,
) -> Option<OfficeFontAlias> {
  // Excel names the resource for the measurement face. Do not rename
  // linked glyphs or assume any naming convention for bold families.
  let mut fonts = ooxmlsdk_layout::fonts::FontResolver::default();
  if fonts.cached_text_face(style)?.id() != face.id() {
    return None;
  }
  let mut regular = style.clone();
  regular.bold = false;
  let data = fonts.cached_text_face(&regular)?;
  let regular = FontRef::from_index(&data.data, data.index).ok()?;
  font_postscript_name(&regular).map(OfficeFontAlias::ExcelSemibold)
}

fn word_truetype_font_name<'a>(face: &FontRef<'_>, postscript_name: &'a str) -> &'a str {
  // Native Word preserves the physical TrueType outlines and italic
  // descriptor but omits the terminal Oblique token from the PDF name.
  // DejaVu Sans/Condensed/Mono and Miriam Mono CLM controls cover plain,
  // bold and book subfamilies; Sans/Mono also cover both text orders. Serif/Arial Italic
  // retain their names. Keep the intrinsic subfamily authoritative, and
  // leave CFF, non-Word output and explicit legacy aliases alone.
  let Some(name) = postscript_name.strip_suffix("Oblique") else {
    return postscript_name;
  };
  let name = name.trim_end_matches('-');
  let oblique = face
    .localized_strings(skrifa::string::StringId::SUBFAMILY_NAME)
    .english_or_first()
    .is_some_and(|name| name.to_string().split_whitespace().next_back() == Some("Oblique"));
  if oblique && !name.is_empty() {
    name
  } else {
    postscript_name
  }
}

fn subset_tag(face: &DirectFontFace, glyphs: &GlyphRemapper) -> String {
  let mut identity = Vec::with_capacity(face.id().len() + 4 + glyphs.num_gids() as usize * 2);
  identity.extend_from_slice(face.id().as_bytes());
  identity.extend_from_slice(&face.index.to_be_bytes());
  for variation in face.variations.iter() {
    identity.extend_from_slice(&variation.tag);
    identity.extend_from_slice(&variation.value.to_bits().to_be_bytes());
  }
  for glyph in glyphs.remapped_gids() {
    identity.extend_from_slice(&glyph.to_be_bytes());
  }
  let mut hash = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, &identity).as_u128();
  let mut tag = [b'A'; SUBSET_TAG_LEN];
  for byte in &mut tag {
    *byte = b'A' + (hash % 26) as u8;
    hash /= 26;
  }
  String::from_utf8(tag.to_vec()).expect("subset tag contains only ASCII letters")
}

fn deflate(data: &[u8]) -> Result<Vec<u8>> {
  let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
  encoder
    .write_all(data)
    .map_err(|error| PdfError::Writer(format!("font compression failed: {error}")))?;
  encoder
    .finish()
    .map_err(|error| PdfError::Writer(format!("font compression failed: {error}")))
}

#[cfg(test)]
mod tests {
  #[test]
  fn word_symbol_layers_preserve_order_and_fall_back_as_a_unit() {
    use super::{RgbColor, TableProvider, symbol_layers};
    use skrifa::raw::FontData;

    struct SymbolFace {
      colr: [u8; 28],
      cpal: [u8; 22],
    }
    impl<'a> TableProvider<'a> for &'a SymbolFace {
      fn data_for_tag(&self, tag: skrifa::Tag) -> Option<FontData<'a>> {
        Some(FontData::new(match &tag.to_be_bytes() {
          b"COLR" => &self.colr,
          b"CPAL" => &self.cpal,
          b"maxp" => &[0, 0, 0x50, 0, 0, 4],
          _ => return None,
        }))
      }
    }
    let mut face = SymbolFace {
      colr: [
        0, 0, 0, 1, 0, 0, 0, 14, 0, 0, 0, 20, 0, 2, 0, 1, 0, 0, 0,
        2, // glyph 1 has two layers
        0, 3, 255, 255, 0, 2, 0, 0, // foreground then palette entry 0
      ],
      cpal: [
        0, 0, 0, 1, 0, 1, 0, 2, 0, 0, 0, 14, 0, 1, // palette starts at record 1
        0, 0, 0, 0, 10, 20, 30, 255,
      ],
    };
    let ink = RgbColor { r: 6, g: 7, b: 8 };
    assert_eq!(
      symbol_layers(&face, 1, ink).unwrap().as_slice(),
      [
        (3, ink),
        (
          2,
          RgbColor {
            r: 30,
            g: 20,
            b: 10
          }
        )
      ]
    );
    assert!(symbol_layers(&face, 2, ink).is_none());
    face.cpal[21] = 200;
    assert!(symbol_layers(&face, 1, ink).is_none());
    face.cpal[21] = 255;
    face.colr[27] = 1;
    assert!(symbol_layers(&face, 1, ink).is_none());
    face.colr[27] = 0;
    face.colr[25] = 4;
    assert!(symbol_layers(&face, 1, ink).is_none());
  }

  #[test]
  fn missing_cells_preserve_existing_and_future_subset_indices() {
    let mut cells = super::MissingCells::new(2);
    assert_eq!(cells.register(0, Some("\u{2}")).unwrap(), 2);
    assert_eq!(cells.register(2, None).unwrap(), 3);
    assert_eq!(cells.register(0, Some("\u{16}")).unwrap(), 4);
    assert_eq!(cells.register(0, Some("\u{2}")).unwrap(), 2);
    assert_eq!(cells.register(1, None).unwrap(), 1);
    assert_eq!(cells.register(2, None).unwrap(), 3);
    assert_eq!(cells.gids, [0, 1, 0, 2, 0]);
  }

  use super::TextFontNames::{Excel, Physical, PowerPoint, Word};
  use super::{FontMetadata, font_descriptor_flags};
  use pdf_writer::types::FontFlags;

  #[test]
  fn word_oblique_names_keep_physical_faces_and_non_word_resources_distinct() {
    let mut resolver = ooxmlsdk_layout::fonts::FontResolver::default();
    let mut fonts = super::DirectFontSet::default();
    let mut next_ref = 1;
    let mut allocate = || {
      let reference = pdf_writer::Ref::new(next_ref);
      next_ref += 1;
      Ok(reference)
    };
    for family in [
      "DejaVu Sans",
      "DejaVu Sans Condensed",
      "DejaVu Sans Mono",
      "Miriam Mono CLM",
      "DejaVu Serif",
      "Arial",
    ] {
      for (bold, italic) in [(false, false), (false, true), (true, false), (true, true)] {
        let face = resolver
          .cached_text_face(&ooxmlsdk_layout::common::TextStyle {
            font_family: Some(family.into()),
            bold,
            italic,
            ..Default::default()
          })
          .expect("native-control font face");
        for integer_widths in [
          super::GlyphWidths::Exact,
          super::GlyphWidths::Integer,
          super::GlyphWidths::RecordedGdi,
        ] {
          let physical = fonts
            .register_text_face(&face, integer_widths, Physical, &mut allocate)
            .unwrap();
          let word = fonts
            .register_text_face(&face, integer_widths, Word(Some(family)), &mut allocate)
            .unwrap();
          // Portion leaders use Word's spelling without opting into line
          // placement, integer widths or requested-family aliasing.
          let word_portion = fonts
            .register_text_face(&face, integer_widths, Word(None), &mut allocate)
            .unwrap();
          assert_eq!(word_portion, word);
          let physical_font = &fonts.fonts[physical.0];
          let word_font = &fonts.fonts[word.0];
          let physical_name = &physical_font.metadata.postscript_name;
          let expected = if italic && !matches!(family, "DejaVu Serif" | "Arial") {
            physical_name
              .strip_suffix("Oblique")
              .expect("the native control selects a real Oblique face")
              .trim_end_matches('-')
          } else {
            physical_name
          };
          assert_eq!(word_font.metadata.postscript_name, expected, "{family}");
          assert_eq!(word_font.face.id, physical_font.face.id);
          assert_eq!(word_font.face.data, physical_font.face.data);
          assert_eq!(
            word_font.metadata.italic_angle,
            physical_font.metadata.italic_angle
          );
          assert_eq!(word_font.metadata.italic_angle != 0.0, italic);
          assert_eq!(
            fonts
              .register_text_face(&face, integer_widths, Word(Some(family)), &mut allocate)
              .unwrap(),
            word
          );
          assert_eq!(
            fonts
              .register_text_face(&face, integer_widths, Physical, &mut allocate)
              .unwrap(),
            physical
          );
        }
      }
    }
  }

  #[test]
  fn bitmap_carrier_alias_keeps_physical_metrics_and_separate_resources() {
    let mut resolver = ooxmlsdk_layout::fonts::FontResolver::default();
    let mut fonts = super::DirectFontSet::default();
    let mut next = 1;
    let mut allocate = || {
      let reference = pdf_writer::Ref::new(next);
      next += 1;
      Ok(reference)
    };
    for family in ["MingLiU-ExtB", "SimSun", "Calibri"] {
      let face = resolver
        .cached_text_face(&ooxmlsdk_layout::common::TextStyle {
          font_family: Some(family.into()),
          ..Default::default()
        })
        .unwrap();
      let ordinary = fonts.register_face(&face, &mut allocate).unwrap();
      let carrier = fonts
        .register_bitmap_semantic_face(&face, false, &mut allocate)
        .unwrap();
      assert_ne!(ordinary, carrier);
      assert_eq!(fonts.fonts[carrier.0].metadata.postscript_name, "Calibri");
      assert_eq!(
        fonts.fonts[ordinary.0].metadata.bbox,
        fonts.fonts[carrier.0].metadata.bbox
      );
      assert_eq!(
        fonts.fonts[ordinary.0].face.id,
        fonts.fonts[carrier.0].face.id
      );
      assert_eq!(
        fonts
          .register_bitmap_semantic_face(&face, false, &mut allocate)
          .unwrap(),
        carrier
      );
      assert_eq!(fonts.register_face(&face, &mut allocate).unwrap(), ordinary);
      if family == "SimSun" {
        // After the first alias, the next physical glyph and its primary
        // CID have different indices. Both must still round-trip.
        let mut register = |gid, source| {
          fonts
            .register_glyph(carrier, gid, Some(source))
            .unwrap()
            .cid
        };
        let square = register(1, "□");
        let first = register(1, "\u{e011}");
        let second = register(2, "A");
        assert_ne!(first, square);
        assert_ne!(first, second);
        assert_ne!(register(2, "\u{e012}"), second);
        assert_eq!(register(1, "\u{e011}"), first);
        assert_eq!(register(2, "A"), second);
        let stock = fonts
          .register_metafile_face(
            &face,
            crate::render::paint::MetafileFont::StockSystem,
            false,
            &mut allocate,
          )
          .unwrap();
        assert_ne!(stock, ordinary);
        assert_ne!(stock, carrier);
        assert_eq!(fonts.fonts[stock.0].metadata.postscript_name, "Arial");
        assert_eq!(fonts.fonts[ordinary.0].metadata.postscript_name, "SimSun");
        assert_eq!(
          fonts.fonts[stock.0].metadata.bbox,
          fonts.fonts[ordinary.0].metadata.bbox
        );
        assert_eq!(
          fonts.fonts[stock.0].face.id,
          fonts.fonts[ordinary.0].face.id
        );
        assert_eq!(
          fonts
            .register_metafile_face(
              &face,
              crate::render::paint::MetafileFont::StockSystem,
              false,
              &mut allocate
            )
            .unwrap(),
          stock
        );
      }
    }
  }

  #[test]
  fn excel_aliases_only_match_the_selected_physical_face() {
    use super::TextFontNames;
    let turkish = TextFontNames::excel("Arial Tur", Some("Arial"), 10.)
      .office_alias()
      .unwrap();
    assert_eq!(
      turkish.postscript_name("Arial-BoldMT").as_deref(),
      Some("Arial Tur,Bold")
    );
    assert!(turkish.postscript_name("DejaVuSans-Bold").is_none());
    let cyrillic = TextFontNames::excel("arial cyr", None, 10.)
      .office_alias()
      .unwrap();
    assert_eq!(
      cyrillic.postscript_name("ArialMT").as_deref(),
      Some("arial cyr")
    );
    assert_eq!(
      cyrillic.postscript_name("Arial-BoldMT").as_deref(),
      Some("arial cyr,Bold")
    );
    assert!(cyrillic.postscript_name("SimSun").is_none());
    let small = TextFontNames::excel("MS Sans Serif", Some("Arial"), 8.64)
      .office_alias()
      .unwrap();
    assert_eq!(
      small.postscript_name("ArialMT").as_deref(),
      Some("MS Sans Serif")
    );
    let bitmap = TextFontNames::excel("MS Sans Serif", Some("Arial"), 9.6)
      .office_alias()
      .unwrap();
    assert_eq!(bitmap.postscript_name("ArialMT").as_deref(), Some("Arial"));
    assert!(bitmap.postscript_name("DejaVuSans").is_none());
    let mapped = TextFontNames::excel("Missing Modern", Some("NSimSun"), 11.0)
      .office_alias()
      .unwrap();
    assert_eq!(mapped.postscript_name("NSimSun").as_deref(), Some("新宋体"));
    assert!(mapped.postscript_name("SimSun").is_none());
    let vertical = TextFontNames::excel("@SimSun", Some("SimSun"), 11.0)
      .office_alias()
      .unwrap();
    assert_eq!(vertical.postscript_name("SimSun").as_deref(), Some("宋体"));
    assert!(vertical.postscript_name("NSimSun").is_none());
    for name in ["NSimSun", "新宋体"] {
      assert!(
        TextFontNames::excel(name, Some("NSimSun"), 11.0)
          .office_alias()
          .is_none()
      );
    }
  }

  #[test]
  fn office_postscript_aliases_keep_distinct_resources_for_the_same_outline_face() {
    let style = ooxmlsdk_layout::common::TextStyle {
      font_family: Some("Arial".into()),
      font_size: ooxmlsdk_layout::common::Pt(10.0),
      ..Default::default()
    };
    let face = ooxmlsdk_layout::fonts::FontResolver::default()
      .cached_text_face(&style)
      .expect("Arial face");
    let mut refs = 1;
    let mut allocate = || {
      let reference = pdf_writer::Ref::new(refs);
      refs += 1;
      Ok(reference)
    };
    let mut fonts = super::DirectFontSet::default();
    for integer in [
      super::GlyphWidths::Exact,
      super::GlyphWidths::Integer,
      super::GlyphWidths::RecordedGdi,
    ] {
      let physical = fonts
        .register_text_face(&face, integer, PowerPoint("Arial"), &mut allocate)
        .unwrap();
      let alias = fonts
        .register_text_face(&face, integer, PowerPoint("Helvetica"), &mut allocate)
        .unwrap();
      assert_ne!(physical, alias);
      assert_eq!(fonts.fonts[physical.0].metadata.postscript_name, "ArialMT");
      assert_eq!(fonts.fonts[alias.0].metadata.postscript_name, "Helvetica");
      assert_eq!(
        fonts.fonts[physical.0].face.id,
        fonts.fonts[alias.0].face.id
      );
      assert_eq!(
        fonts
          .register_text_face(&face, integer, PowerPoint("Helv"), &mut allocate)
          .unwrap(),
        physical
      );
      assert_eq!(
        fonts
          .register_text_face(&face, integer, Excel("helvetica"), &mut allocate)
          .unwrap(),
        alias
      );
      let lowercase = fonts
        .register_text_face(&face, integer, PowerPoint("helvetica"), &mut allocate)
        .unwrap();
      assert_ne!(alias, lowercase);
      assert_eq!(
        fonts.fonts[lowercase.0].metadata.postscript_name,
        "helvetica"
      );
      let word = fonts
        .register_text_face(&face, integer, Word(Some("helvetica")), &mut allocate)
        .unwrap();
      assert_eq!(fonts.fonts[word.0].metadata.postscript_name, "Helvetica");
    }
    let helvetica = super::OfficeFontAlias::from_family("Helvetica", false).unwrap();
    let times = super::OfficeFontAlias::from_family("Times", false).unwrap();
    assert_eq!(
      helvetica.postscript_name("Arial-BoldItalicMT").as_deref(),
      Some("Helvetica,BoldItalic")
    );
    assert_eq!(
      times.postscript_name("TimesNewRomanPS-ItalicMT").as_deref(),
      Some("Times,Italic")
    );
    assert_eq!(helvetica.postscript_name("Cambria"), None);
    assert_eq!(times.postscript_name("ArialMT"), None);
    assert_eq!(super::OfficeFontAlias::from_family("Courier", false), None);
    assert_eq!(
      super::OfficeFontAlias::from_family("MissingProbeFont", false),
      None
    );
  }

  fn metadata() -> FontMetadata {
    FontMetadata {
      postscript_name: "TestSans".to_string(),
      is_cff: false,
      bbox: [0.0; 4],
      ascent: 0.0,
      descent: 0.0,
      cap_height: 0.0,
      italic_angle: 0.0,
      stem_v: 0.0,
      serif: false,
      monospaced: false,
      word_synthetic_bold_stroke: true,
      powerpoint_heavy_regular: false,
    }
  }

  #[test]
  fn powerpoint_extra_stroke_depends_on_face_weight_and_style_link() {
    use skrifa::raw::tables::os2::SelectionFlags as Flags;
    for (weight, flags, expected) in [
      (700, Flags::REGULAR, false),
      (800, Flags::REGULAR, true),
      (900, Flags::REGULAR, true),
      (900, Flags::BOLD, false),
    ] {
      assert_eq!(super::powerpoint_heavy_regular(weight, flags), expected);
    }
  }

  #[test]
  fn word_synthetic_stroke_matches_native_weight_boundary_controls() {
    // Office PDF observations with identical outlines and varied OS/2 weight;
    // adjacent values distinguish discrete classes from a numeric threshold.
    for (weight, stroke) in [
      (100, false),
      (200, false),
      (299, false),
      (300, true),
      (301, false),
      (399, false),
      (400, true),
      (401, false),
      (450, false),
      (499, false),
      (500, false),
      (501, false),
      (550, false),
      (600, false),
      (700, false),
    ] {
      assert_eq!(
        super::word_synthetic_bold_weight(weight),
        stroke,
        "weight={weight}"
      );
    }
  }

  #[test]
  fn regular_face_is_not_mislabeled_as_small_caps() {
    let flags = font_descriptor_flags(&metadata());
    assert!(flags.contains(FontFlags::SYMBOLIC));
    assert!(!flags.contains(FontFlags::SMALL_CAP));
  }

  #[test]
  fn descriptor_flags_preserve_intrinsic_face_traits() {
    let mut metadata = metadata();
    metadata.serif = true;
    metadata.monospaced = true;
    metadata.italic_angle = -12.0;
    let flags = font_descriptor_flags(&metadata);
    assert!(flags.contains(FontFlags::SERIF));
    assert!(flags.contains(FontFlags::FIXED_PITCH));
    assert!(flags.contains(FontFlags::ITALIC));
  }
}
