//! Office bitmap text for CFF, variable fonts and missing Excel glyphs.
//!
//! The private CFF versus TrueType and bitmap-option controls distinguish this
//! branch from ordinary font substitution. Font rasters are glyph surfaces,
//! not source pictures: Screen/Print use 300/600 DPI independently of picture
//! optimization, with a Win-metric cell and one average glyph of horizontal padding.
use std::borrow::Cow;
use std::collections::hash_map::Entry;

use ooxmlsdk_layout::fonts::{FontFaceCacheKey, FontFaceData};
use ooxmlsdk_render::{
  coverage::{FillRule, point_sample_mask, truetype_glyph_mask},
  raster::bezier,
};
use skrifa::{
  FontRef, GlyphId, MetadataProvider,
  instance::Size,
  outline::{DrawSettings, HintingInstance, OutlineGlyphFormat, Target},
  raw::TableProvider,
};
use tiny_skia_path::{PathBuilder, Transform};

use super::{
  HashMap, ImageCrop, ImageItem, MetafileFont, PaintItem, PaintText, TextMetrics, common,
};
use crate::{PdfDocumentKind, PdfOptimizeFor};

#[path = "paint_cff_hints.rs"]
mod cff_hints;

const MAX_BITMAP_PIXELS: u64 = 16_777_216;

pub(super) struct FontBitmaps {
  bitmap_missing_fonts: bool,
  archival: bool,
  document: PdfDocumentKind,
  kinds: HashMap<FontFaceCacheKey, BitmapFontKind>,
  instances: HashMap<(FontFaceCacheKey, u32), RasterInstance>,
}

#[derive(Clone, Copy)]
enum BitmapFontKind {
  Ordinary,
  Variable,
  Cff {
    cid: bool,
    carrier_family: &'static str,
  },
}

struct RasterInstance {
  hinting: HintingInstance,
  glyphs: HashMap<u32, Option<RasterGlyph>>,
}

struct RasterGlyph {
  left: i32,
  top: i32,
  width: u32,
  height: u32,
  alpha: Vec<u8>,
}

impl RasterGlyph {
  fn composite(&self, target: &mut [u8], width: u32, height: u32, x: i32, y: i32) {
    let x = x + self.left;
    let y = y + self.top;
    let left = x.max(0);
    let right = (x + self.width as i32).min(width as i32);
    let top = y.max(0);
    let bottom = (y + self.height as i32).min(height as i32);
    if left >= right || top >= bottom {
      return;
    }
    for row in top..bottom {
      let source_start = ((row - y) as u32 * self.width + (left - x) as u32) as usize;
      let target_start = (row as u32 * width + left as u32) as usize;
      let length = (right - left) as usize;
      for (dest, source) in target[target_start..target_start + length]
        .iter_mut()
        .zip(&self.alpha[source_start..source_start + length])
      {
        *dest |= *source;
      }
    }
  }
}

impl FontBitmaps {
  pub(super) fn new(kind: PdfDocumentKind, bitmap_missing_fonts: bool, archival: bool) -> Self {
    Self {
      document: kind,
      bitmap_missing_fonts,
      archival,
      kinds: HashMap::default(),
      instances: HashMap::default(),
    }
  }

  fn kind(&mut self, face: &FontFaceData) -> BitmapFontKind {
    *self.kinds.entry(face.cache_key()).or_insert_with(|| {
      let Ok(font) = FontRef::from_index(face.data.as_slice(), face.index) else {
        return BitmapFontKind::Ordinary;
      };
      if !font.axes().is_empty() {
        return BitmapFontKind::Variable;
      }
      if let Ok(cff) = font.cff() {
        return BitmapFontKind::Cff {
          cid: skrifa::raw::ps::cff::CffFontRef::new_cff(cff.offset_data().as_bytes(), 0, None)
            .is_ok_and(|font| font.is_cid()),
          // The native PDF bitmap path preserves the realized face's
          // charset and PANOSE family in its replacement LOGFONT. Office
          // CreateFontIndirectW/GetFontData observations and independent GDI
          // controls establish these GB2312 mappings for serif/sans faces.
          // The PDF resource retains the requested Calibri name separately.
          carrier_family: font.os2().ok().map_or("Calibri", |os2| {
            if os2.ul_code_page_range_1().unwrap_or_default() & (1 << 18) == 0 {
              "Calibri"
            } else if os2.panose_10()[0] == 2 && (2..=10).contains(&os2.panose_10()[1]) {
              "MingLiU-ExtB"
            } else {
              "SimSun"
            }
          }),
        };
      }
      BitmapFontKind::Ordinary
    })
  }

  fn needs_bitmap(&mut self, text: &PaintText<'_>, run: &super::PaintGlyphFontRun) -> bool {
    if self.document == PdfDocumentKind::Pptx {
      // The archival writer rasterizes private CFF faces and retains its
      // independent searchable font. Private TrueType remains vector text.
      return text.item.style.metafile_font == MetafileFont::BitmapSymbol
        || (self.archival
          && run.font_face.powerpoint_pdf_alias.is_some()
          && matches!(self.kind(&run.font_face), BitmapFontKind::Cff { .. }));
    }
    match self.kind(&run.font_face) {
      BitmapFontKind::Ordinary => false,
      BitmapFontKind::Variable => self.bitmap_missing_fonts || self.archival,
      BitmapFontKind::Cff { cid, .. } => {
        // Native CID-CFF controls retain ASCII as Type1 with the bitmap
        // option off, but force non-ASCII portions through GGO_BITMAP.
        // Name-keyed CFF is separate: e.g. Libertine's Latin-1 é remains text.
        self.bitmap_missing_fonts
          || (cid
            && run.glyphs.iter().any(|glyph| {
              text
                .item
                .text
                .get(glyph.text_range.clone())
                .is_some_and(|text| !text.is_ascii())
            }))
      }
    }
  }

  pub(super) fn realize<'doc>(
    &mut self,
    items: &mut [PaintItem<'doc>],
    quality: PdfOptimizeFor,
    page_width_pt: f32,
    page_height_pt: f32,
    metrics: &mut TextMetrics,
  ) {
    for item in items {
      match item {
        PaintItem::Text(text) => {
          // For a symbol bullet with no printable glyph, PowerPoint exports
          // an empty bitmap mask and a searchable, transparent text run.
          // Preserve the character and advance without painting .notdef.
          if self.document == PdfDocumentKind::Pptx && missing_symbol_bullet(text) {
            text.item.style.color = super::RgbColor::default();
            text.item.style.opacity = 0.;
            text.item.style.bitmap_semantic_text = true;
            continue;
          }
          if self.document == PdfDocumentKind::Xlsx && !excel_private_use_bitmap(text) {
            continue;
          }
          if self.document == PdfDocumentKind::Pptx
            && !text
              .portions
              .iter()
              .flat_map(|portion| portion.glyphs.iter().flatten())
              .any(|run| self.needs_bitmap(text, run))
          {
            continue;
          }
          if let Some(realized) =
            self.realize_text(text, quality, page_width_pt, page_height_pt, metrics)
          {
            *item = realized;
          } else if self.document != PdfDocumentKind::Xlsx
            && let Some(fragments) = self.bitmap_font_fragments(text)
          {
            let children = fragments
              .into_iter()
              .map(|fragment| {
                self
                  .realize_text(&fragment, quality, page_width_pt, page_height_pt, metrics)
                  .unwrap_or_else(|| PaintItem::Text(Box::new(fragment)))
              })
              .collect();
            *item = PaintItem::Group {
              mask: None,
              clip: None,
              transform: None,
              blend_mode: common::BlendMode::Normal,
              opacity: 1.0,
              flatten_identity: true,
              items: children,
            };
          }
        }
        PaintItem::Group { items, .. } => {
          self.realize(items, quality, page_width_pt, page_height_pt, metrics)
        }
        _ => {}
      }
    }
  }

  fn realize_text<'doc>(
    &mut self,
    text: &PaintText<'doc>,
    quality: PdfOptimizeFor,
    page_width_pt: f32,
    page_height_pt: f32,
    metrics: &mut TextMetrics,
  ) -> Option<PaintItem<'doc>> {
    let (images, baseline, semantic_x) =
      self.images(text, quality, page_width_pt, page_height_pt, metrics)?;
    let carrier_family = if self.document == PdfDocumentKind::Xlsx
      && text.item.style.spreadsheet_printer_cells(&text.item.text)
    {
      "SimSun"
    } else if self.document != PdfDocumentKind::Docx {
      "Calibri"
    } else {
      text
        .portions
        .iter()
        .flat_map(|portion| portion.glyphs.iter().flatten())
        .find_map(|run| match self.kind(&run.font_face) {
          BitmapFontKind::Cff { carrier_family, .. } => Some(carrier_family),
          _ => None,
        })
        .unwrap_or("Calibri")
    };
    let mut semantic = text.item.clone();
    semantic.x_pt = semantic_x;
    // A quoted tab survives in Excel's transparent text as U+0009.
    // Its nominal carrier advance can differ from both a space and the
    // zero advance used to paint the original bitmap.
    let replace_control = |c: char| c < ' ' && c != '\t';
    if self.document == PdfDocumentKind::Xlsx && semantic.text.contains(replace_control) {
      semantic.text = Cow::Owned(semantic.text.replace(replace_control, " "));
    }
    if self.document != PdfDocumentKind::Xlsx && semantic.text.starts_with(' ') {
      semantic.text = Cow::Owned(semantic.text.trim_start_matches(' ').to_owned());
    }
    semantic.y_pt = baseline;
    semantic.origin_is_baseline = true;
    semantic.style.baseline_shift_pt = 0.0;
    semantic.style.embedded_fonts = None;
    semantic.style.metafile_font = MetafileFont::Outline;
    semantic.style.font_family = Some(Cow::Borrowed(carrier_family));
    semantic.style.high_ansi_font_family = None;
    semantic.style.east_asia_font_family = None;
    semantic.style.complex_font_family = None;
    semantic.style.fallback_font_family = None;
    semantic.style.high_ansi_fallback_font_family = None;
    semantic.style.east_asia_fallback_font_family = None;
    semantic.style.complex_fallback_font_family = None;
    semantic.style.font_charset = None;
    semantic.style.high_ansi_font_charset = None;
    semantic.style.wordprocessingml_east_asia_font_charset = None;
    semantic.style.complex_font_charset = None;
    if self.document == PdfDocumentKind::Xlsx {
      // The bitmap carries the original color. Excel uses transparent
      // black for its separate selection and extraction text.
      semantic.style.color = super::RgbColor::default();
    }
    semantic.style.opacity = 0.0;
    semantic.style.bitmap_semantic_text = true;
    semantic.style.semantic_character_advances_pt = None;
    semantic.style.powerpoint_device_baseline |= self.document == PdfDocumentKind::Pptx;
    // Resolve the physical replacement independently of the source's font
    // slots. Its requested PDF name remains Calibri, even where the GDI
    // charset/family mapper selected another physical face.
    semantic.style.wordprocessingml_font_slots = false;
    semantic.style.wordprocessingml_font_hint = None;
    semantic.style.wordprocessingml_resolved_font_slot = None;
    semantic.style.complex_script = None;
    semantic.style.right_to_left = None;
    // Native bitmap carriers use nominal fallback-font widths, not
    // the original face's positioning features or kerned advances.
    semantic.style.kerning_minimum_size_pt = Some(f32::MAX);
    let mut semantic = PaintText::from_layout_text(semantic, None, None, page_width_pt, metrics);
    semantic.source_frame_index = text.source_frame_index;
    semantic.source_line_index = text.source_line_index;
    let mut children = images.into_iter().map(PaintItem::Image).collect::<Vec<_>>();
    children.push(PaintItem::Text(Box::new(semantic)));
    Some(PaintItem::Group {
      mask: None,
      clip: text
        .portions
        .first()
        .and_then(|portion| portion.clip)
        .or(text.item.paint_clip)
        .map(Into::into),
      transform: None,
      blend_mode: common::BlendMode::Normal,
      opacity: 1.0,
      flatten_identity: true,
      items: children,
    })
  }

  fn bitmap_font_fragments<'doc>(
    &mut self,
    text: &PaintText<'doc>,
  ) -> Option<Vec<PaintText<'doc>>> {
    if !supported_style(text)
      || !text.portions.iter().any(|portion| {
        portion
          .glyphs
          .as_ref()
          .is_some_and(|runs| runs.iter().any(|run| self.needs_bitmap(text, run)))
      })
    {
      return None;
    }
    let mut fragments = Vec::new();
    for portion in &text.portions {
      for run in super::merge_word_font_runs(portion.glyphs.as_ref()?).iter() {
        let start = run
          .glyphs
          .iter()
          .map(|glyph| glyph.text_range.start)
          .min()?;
        let end = run.glyphs.iter().map(|glyph| glyph.text_range.end).max()?;
        let mut fragment = text.clone();
        fragment.item.text = Cow::Owned(text.item.text.get(start..end)?.to_owned());
        fragment.item.x_pt = portion.x_pt + run.x_offset_pt;
        let width = run
          .glyphs
          .iter()
          .map(|glyph| glyph.x_advance * run.font_size_pt)
          .sum();
        fragment.width_pt = width;
        let mut single = portion.clone();
        single.x_pt = fragment.item.x_pt;
        single.text_range = 0..end - start;
        single.width_pt = width;
        let mut run = run.clone();
        run.x_offset_pt = 0.0;
        for glyph in &mut run.glyphs {
          glyph.text_range = glyph.text_range.start - start..glyph.text_range.end - start;
        }
        single.glyphs = Some(std::iter::once(run).collect());
        fragment.portions = vec![single];
        fragments.push(fragment);
      }
    }
    (fragments.len() > 1).then_some(fragments)
  }

  fn images<'doc>(
    &mut self,
    text: &PaintText<'doc>,
    quality: PdfOptimizeFor,
    page_width_pt: f32,
    page_height_pt: f32,
    metrics: &mut TextMetrics,
  ) -> Option<(Vec<ImageItem<'doc>>, f32, f32)> {
    let style = &text.item.style;
    if !supported_style(text)
      || self.document != PdfDocumentKind::Xlsx
        && text.portions.iter().any(|portion| {
          portion.glyphs.as_ref().is_none_or(|runs| {
            super::merge_word_font_runs(runs)
              .iter()
              .any(|run| !self.needs_bitmap(text, run))
          })
        })
    {
      return None;
    }
    let dpi = match quality {
      PdfOptimizeFor::Screen => 300.0,
      PdfOptimizeFor::Print => 600.0,
    };
    let device = if self.document == PdfDocumentKind::Xlsx {
      common::fixed_output_device::PageCoordinates::for_standard_size(page_width_pt, page_height_pt)
    } else if self.document == PdfDocumentKind::Pptx {
      common::fixed_output_device::PageCoordinates::for_powerpoint_slide(
        page_width_pt,
        page_height_pt,
      )
    } else {
      common::wordprocessing_device::page_coordinates(page_width_pt, page_height_pt)
    }?;
    let mut images = Vec::new();
    let mut semantic_baseline = None;
    let mut semantic_x = None;
    let linked_cells =
      self.document == PdfDocumentKind::Xlsx && style.spreadsheet_printer_cells(&text.item.text);
    let control_face = (linked_cells && text.item.text.chars().any(|c| c.is_ascii_control()))
      .then(|| excel_control_face(metrics, style, "Microsoft Sans Serif"))
      .flatten();
    let form_feed = (linked_cells && text.item.text.contains('\x0c'))
      .then(|| excel_control_face(metrics, style, "Segoe UI Symbol"))
      .flatten();
    for portion in &text.portions {
      let runs = portion.glyphs.as_ref()?;
      for run in super::merge_word_font_runs(runs).iter() {
        let font = FontRef::from_index(run.font_face.data.as_slice(), run.font_face.index).ok()?;
        let variable = !font.axes().is_empty();
        if run.font_face.synthetic_bold || run.font_face.synthetic_italic {
          return None;
        }
        // Word drops a leading blank into its own unpainted portion before
        // rasterizing text; trailing and internal blanks remain in the cell.
        let skip = if self.document == PdfDocumentKind::Xlsx {
          0
        } else {
          run
            .glyphs
            .iter()
            .take_while(|glyph| text.item.text.get(glyph.text_range.clone()) == Some(" "))
            .count()
        };
        let glyphs = &run.glyphs[skip..];
        if glyphs.is_empty() {
          continue;
        }
        let leading = run.glyphs[..skip]
          .iter()
          .map(|glyph| glyph.x_advance * run.font_size_pt)
          .sum::<f32>();
        let origin_x = portion.x_pt + run.x_offset_pt + leading;
        semantic_x.get_or_insert(origin_x);
        let upem = f32::from(font.head().ok()?.units_per_em());
        let os2 = font.os2().ok()?;
        let ascent = f32::from(os2.us_win_ascent());
        let cell_height = ascent + f32::from(os2.us_win_descent());
        let scale_metric = |units: f32, em: f32| {
          if self.document == PdfDocumentKind::Pptx {
            // Preserve half-dot ties in the Win cell of a private CFF face.
            (units * em / upem).round()
          } else {
            (units / upem * em).round()
          }
        };
        // The font is selected in the 600-DPI reference DC. Natural
        // character cells own the bitmap extent, independently of the ideal
        // advances used to position the separately rasterized glyphs.
        let printer_em = (run.font_size_pt * 600.0 / 72.0).round();
        let natural = font.glyph_metrics(Size::new(printer_em), run.font_face.location());
        let advance_px = if linked_cells {
          glyphs
            .iter()
            .map(|g| (g.x_advance * printer_em).round() as i64)
            .sum()
        } else if variable {
          // Completed Word device advances, already balanced across the body
          // line. Natural metrics alone lose GPOS and neighbouring rounding.
          (glyphs
            .iter()
            .map(|glyph| glyph.x_advance * run.font_size_pt)
            .sum::<f32>()
            / 0.12)
            .round() as i64
        } else {
          glyphs.iter().try_fold(0_i64, |total, glyph| {
            if self.document == PdfDocumentKind::Xlsx && missing_private_glyph(text, glyph) {
              return Some(total + excel_missing_cell(printer_em) as i64);
            }
            Some(total + natural.advance_width(GlyphId::new(glyph.glyph_id))?.round() as i64)
          })?
        };
        // Excel uses the realized VDMX baseline inside a bitmap whose
        // height is still the rounded Windows design cell.
        let bitmap_ascent = |em: f32| {
          if self.document == PdfDocumentKind::Xlsx {
            use ooxmlsdk_fonts::FontCharset;
            let ansi = matches!(
              style.font_charset,
              None | Some(FontCharset::Ansi | FontCharset::Other(0 | 1))
            );
            if let Some(table) = font.table_data(skrifa::Tag::new(b"VDMX"))
              && let Some(metrics) = emfsdk::font::vdmx_vertical_device_metrics(
                table.as_bytes(),
                em as u16,
                u8::from(!ansi),
              )
            {
              return metrics.ascent as f32;
            }
          }
          scale_metric(ascent, em)
        };
        let ascent_px = bitmap_ascent(printer_em) as i64;
        let height_px = scale_metric(cell_height, printer_em) as i64;
        let (source_baseline, baseline_pt) = if self.document == PdfDocumentKind::Xlsx {
          (portion.baseline_y, portion.baseline_y)
        } else if self.document == PdfDocumentKind::Pptx {
          // The bitmap and its searchable text share the ordinary slide
          // text origin, including its fractional source-device position.
          let baseline = portion.baseline_y;
          (baseline, device.map_point(0.0, baseline).1)
        } else {
          // Installed Word CFF shares the completed line baseline with
          // vector text. Private and variable faces can use the source cell.
          let installed_cff = !variable && !run.font_face.document_embedded;
          let y = if installed_cff {
            text.baseline_y
          } else {
            text.item.y_pt
          };
          let baseline_px = common::wordprocessing_device::source_coordinate(y)
            + if installed_cff || text.item.origin_is_baseline {
              0
            } else {
              ascent_px
            };
          (
            baseline_px as f32 * 0.12,
            device.map_device_point(0, baseline_px).1,
          )
        };
        semantic_baseline.get_or_insert(source_baseline);
        let ascent_pt = device.map_device_point(0, ascent_px).1;
        // MSO's bitmap allocator reserves one average glyph beyond the text.
        // Keep replay FLOAT division/multiplication before pixel truncation:
        // a 392-dot span can become 440.99997 pixels, whose width is 440.
        let (_, _, advance_pt, cell_height_pt) =
          device.map_device_bitmap_rectangle((0, 0, advance_px, height_px));
        let width_pt = advance_pt + advance_pt / glyphs.len() as f32;
        // Horizontal continuations retain the cell's searchable text,
        // including operations whose bitmap is entirely off the sheet.
        if self.document == PdfDocumentKind::Xlsx
          && (origin_x >= page_width_pt || origin_x + width_pt <= 0.0)
        {
          continue;
        }
        let height_pt = cell_height_pt;
        if !width_pt.is_finite() || !height_pt.is_finite() || width_pt <= 0.0 || height_pt <= 0.0 {
          return None;
        }
        let cell_width = advance_pt * dpi / 72.0;
        let width = (cell_width + cell_width / glyphs.len() as f32).floor() as u32;
        let height = (height_pt * dpi / 72.0).floor() as u32;
        let ppem = (printer_em * dpi / 600.0).round() as u32;
        // Bound generated surfaces like the existing SVG raster path. An
        // oversized private-font run can retain vector output rather than
        // allocate an unbounded bitmap while preparing the whole document.
        if width == 0
          || height == 0
          || ppem == 0
          || u64::from(width) * u64::from(height) > MAX_BITMAP_PIXELS
        {
          return None;
        }
        let mut alpha = vec![0; width as usize * height as usize];
        let baseline = bitmap_ascent(ppem as f32);
        let mut advances = linked_cells.then(|| {
          excel_bitmap_advances(
            glyphs.iter().map(|g| (g.x_advance * printer_em).round()),
            dpi,
          )
        });
        let mut del_linked = common::fixed_output_device::excel_del_linking(&text.item.text);
        let mut cursor = 0.0;
        for glyph in glyphs {
          let dx = advances.as_mut().and_then(Vec::pop);
          if self.document == PdfDocumentKind::Xlsx && missing_private_glyph(text, glyph) {
            cursor += dx.unwrap_or_else(|| excel_missing_cell(printer_em) * dpi / 600.0);
            continue;
          }
          let mut face = &run.font_face;
          let mut render_em = ppem;
          let mut gid = glyph.glyph_id;
          let mut render_baseline = baseline;
          if let Some(linked) = &control_face
            && let Some([code]) = text.item.text.as_bytes().get(glyph.text_range.clone())
          {
            match code {
              12 if glyph.x_advance > 0.9 => gid = font.charmap().map('□')?.to_u32(),
              12 if let Some(symbol) = &form_feed => {
                face = symbol;
                if glyph.x_advance > 0.625 {
                  render_em = (ppem as f32 * 0.76).round() as u32;
                } else {
                  render_baseline += 1.0;
                  render_em = (ppem as f32 * 0.68).round() as u32;
                }
                gid = FontRef::from_index(face.data.as_slice(), face.index)
                  .ok()?
                  .charmap()
                  .map('\x0c')?
                  .to_u32();
              }
              127 if del_linked(glyph.text_range.start) => {
                cursor += dx?;
                continue;
              }
              1 | 3..=8 | 11 | 14..=27 | 127 => {
                face = linked;
                render_baseline += 1.0;
                render_em = (ppem as f32 * if *code == 127 { 0.88 } else { 0.92 }).round() as u32;
                gid = 0;
              }
              _ => {}
            }
          }
          if let Some(bitmap) = self.glyph(face, render_em, gid)? {
            // GetGlyphOutline(GGO_BITMAP) realizes one glyph independently.
            // Native CFF controls reproduce both complete golden masks with
            // zero differing pixels when those glyphs use rounded origins.
            bitmap.composite(
              &mut alpha,
              width,
              height,
              (cursor + glyph.x_offset * ppem as f32).round() as i32,
              (render_baseline - glyph.y_offset * ppem as f32).round() as i32,
            );
          }
          cursor += dx.unwrap_or(glyph.x_advance * ppem as f32);
        }
        let raster = super::super::image::PreparedRasterImage::font_bitmap(
          width,
          height,
          [style.color.r, style.color.g, style.color.b],
          alpha,
        );
        let bottom = page_height_pt - baseline_pt + ascent_pt - height_pt;
        let [x_pt, y_pt, width_pt, height_pt] = if self.document == PdfDocumentKind::Xlsx {
          let height = excel_bitmap_coordinate(height_pt);
          [
            excel_bitmap_coordinate(origin_x),
            page_height_pt - excel_bitmap_coordinate(bottom) - height,
            excel_bitmap_coordinate(width_pt),
            height,
          ]
        } else {
          ooxmlsdk_layout::units::office_image_matrix_bounds(
            page_height_pt,
            device.map_point(origin_x, 0.0).0,
            bottom,
            width_pt,
            height_pt,
          )
        };
        images.push(ImageItem {
          font_bitmap: Some(raster),
          x_pt,
          y_pt,
          width_pt,
          height_pt,
          crop: ImageCrop::default(),
          clip_path: &[],
          rotation_deg: 0.0,
          flip_horizontal: false,
          flip_vertical: false,
          data: Cow::Borrowed(&[]),
          content_type: None,
          blip_compression_state: common::BlipCompressionState::NotApplicable,
          metafile_monochrome_dib_palette_override: None,
          metafile_background_color: None,
          metafile_external_header: None,
          metafile_fixed_output_profile: common::MetafileFixedOutputProfile::default(),
          alt_text: None,
          hyperlink_url: None,
          semantic_metafile_text: false,
          metafile_semantic_text_includes_raster_backdrop: false,
          signature_line: None,
          metafile_native_size: false,
          metafile_drawing: None,
        });
      }
    }
    Some((images, semantic_baseline?, semantic_x?))
  }

  fn glyph(&mut self, face: &FontFaceData, ppem: u32, glyph: u32) -> Option<Option<&RasterGlyph>> {
    let font = FontRef::from_index(face.data.as_slice(), face.index).ok()?;
    let outlines = font.outline_glyphs();
    let instance = match self.instances.entry((face.cache_key(), ppem)) {
      Entry::Occupied(entry) => entry.into_mut(),
      Entry::Vacant(entry) => entry.insert(RasterInstance {
        hinting: HintingInstance::new(
          &outlines,
          Size::new(ppem as f32),
          face.location(),
          Target::Mono,
        )
        .ok()?,
        glyphs: HashMap::default(),
      }),
    };
    let bitmap = match instance.glyphs.entry(glyph) {
      Entry::Occupied(entry) => entry.into_mut(),
      Entry::Vacant(entry) => {
        let mut pen = BitmapPen(PathBuilder::new());
        let glyph_outline = outlines.get(GlyphId::new(glyph))?;
        glyph_outline
          .draw(DrawSettings::hinted(&instance.hinting, false), &mut pen)
          .ok()?;
        let bitmap = if let Some(path) = pen.0.finish() {
          let path = cff_hints::horizontal(&font, ppem, glyph, &path).unwrap_or(path);
          let bounds = path.bounds();
          let left = bounds.left().floor();
          let top = bounds.top().floor();
          let right = bounds.right().ceil();
          let bottom = bounds.bottom().ceil();
          let width = (right - left) as u32;
          let height = (bottom - top) as u32;
          if u64::from(width) * u64::from(height) > MAX_BITMAP_PIXELS {
            return None;
          }
          let device = path.transform(Transform::from_row(1.0, 0.0, 0.0, -1.0, -left, bottom))?;
          let mut outline = bezier(&device);
          let mask = if matches!(outlines.format(), Some(OutlineGlyphFormat::Glyf)) {
            let excel = self.document == PdfDocumentKind::Xlsx;
            if excel && top < 0. && font.axes().is_empty() {
              let scale = ppem as f32 * 64. / f32::from(font.head().ok()?.units_per_em());
              let mut unscaled = BitmapPen(PathBuilder::new());
              if scale.fract() != 0.
                && glyph_outline
                  .draw(
                    DrawSettings::unhinted(Size::unscaled(), face.location()),
                    &mut unscaled,
                  )
                  .is_ok()
                && let Some(design) = unscaled.0.finish()
              {
                excel_descender_ties(&mut outline, &device, &design, bottom, scale);
              }
            }
            truetype_glyph_mask(&outline, width, height, excel)?
          } else {
            point_sample_mask(&outline, width, height, FillRule::Winding, [0.5; 2])?
          };
          Some(RasterGlyph {
            left: left as i32,
            top: -(bottom as i32),
            width,
            height,
            alpha: mask.into_raw(),
          })
        } else {
          None
        };
        entry.insert(bitmap)
      }
    };
    Some(bitmap.as_ref())
  }
}

// Win32 scales negative design coordinates with half ties toward +infinity.
// Skrifa rounds them away from zero. A hint can subsequently move a point
// independently. Only restore ties at translated extrema where the two
// adjacent points agree on the same shift. Keep snapped stems untouched.
fn excel_descender_ties(
  outline: &mut kurbo::BezPath,
  device: &tiny_skia_path::Path,
  design: &tiny_skia_path::Path,
  baseline: f32,
  scale: f32,
) {
  use kurbo::PathEl;
  if design.verbs() != device.verbs() {
    return;
  }
  let mut next = 0;
  for (index, element) in outline.elements_mut().iter_mut().enumerate() {
    let point = match element {
      PathEl::MoveTo(_) => {
        next += 1;
        continue;
      }
      PathEl::LineTo(p) => {
        next += 1;
        p
      }
      PathEl::QuadTo(_, p) => {
        next += 2;
        p
      }
      PathEl::CurveTo(..) => return,
      PathEl::ClosePath => continue,
    };
    let n = next - 1;
    let y = design.points()[n].y * scale;
    if y.fract() != -0.5 || point.y.fract() == 0. {
      continue;
    }
    if !matches!(
      design.verbs().get(index + 1),
      Some(tiny_skia_path::PathVerb::Line | tiny_skia_path::PathVerb::Quad)
    ) {
      continue;
    }
    let Some(neighbors) = design.points().get(n - 1..=n + 1) else {
      continue;
    };
    let h = neighbors[1].y;
    if (neighbors[0].y - h) * (neighbors[2].y - h) <= 0. {
      continue;
    }
    let shift =
      |i: usize| (baseline - device.points()[i].y) * 64. - (design.points()[i].y * scale).round();
    if shift(n - 1) == shift(n) && shift(n + 1) == shift(n) {
      point.y -= 1. / 64.;
    }
  }
}

#[test]
fn translated_descender_keeps_win32_half_ties() {
  let contour = |ys: [f32; 3]| {
    let mut path = PathBuilder::new();
    path.move_to(0., ys[0]);
    path.line_to(1., ys[1]);
    path.line_to(2., ys[2]);
    path.close();
    path.finish().unwrap()
  };
  // At 46 ppem, -152 design units in a 2048 em give -218.5
  // on the 26.6 grid. The local hint adds a shift of -1.
  let design = contour([-238., -152., -163.]);
  for (last, expected) in [(235., 219.), (236., 220.)] {
    let device = contour([343., 220., last].map(|v| v / 64.));
    let mut outline = bezier(&device);
    excel_descender_ties(&mut outline, &device, &design, 0., 46. / 32.);
    let kurbo::PathEl::LineTo(p) = outline.elements()[1] else {
      panic!("expected line endpoint")
    };
    assert_eq!(p.y * 64., expected);
  }
}

// Excel distributes the rounding remainder from the end of the run.
// Keep the two FLOAT conversions. At 300 dpi, 53 printer dots cross
// the half-pixel boundary differently from 27 dots.
fn excel_bitmap_advances(dots: impl DoubleEndedIterator<Item = f32>, dpi: f32) -> Vec<f32> {
  let mut remainder = 0.0;
  dots
    .rev()
    .map(|dots| {
      let points = dots / 600.0 * 72.0;
      let pixels = points * dpi / 72.0 + remainder;
      let rounded = (pixels + 0.5).floor();
      remainder = pixels - rounded;
      rounded
    })
    .collect()
}

#[test]
fn excel_bitmap_carries_half_dots_backwards() {
  let screen = |dots: &[f32]| {
    excel_bitmap_advances(dots.iter().copied(), 300.0)
      .into_iter()
      .rev()
      .collect::<Vec<_>>()
  };
  assert_eq!(screen(&[27., 40., 92.]), [14., 20., 46.]);
  assert_eq!(screen(&[27., 40., 92., 21.]), [13., 20., 46., 11.]);
  assert_eq!(screen(&[53., 40., 92.]), [26., 20., 46.]);
  assert_eq!(screen(&[27., 0., 21.]), [13., 0., 11.]);
}

// Excel's bitmap replay links missing control cells separately from
// normal text. The outline and em can differ from the printer face.
fn excel_control_face(
  metrics: &mut TextMetrics,
  source: &super::TextStyle<'_>,
  family: &'static str,
) -> Option<FontFaceData> {
  let mut style = source.clone();
  style.font_family = Some(Cow::Borrowed(family));
  style.high_ansi_font_family = None;
  style.east_asia_font_family = None;
  style.font_charset = None;
  style.semantic_character_advances_pt = None;
  metrics.shape_text(" ", &style)?.font_faces.first().cloned()
}

// Wide Excel strings can span multiple sheets. The PDF matrix retains
// at least two decimal places even beyond five significant digits.
fn excel_bitmap_coordinate(value: f32) -> f32 {
  if value.abs() >= 1000.0 {
    ((f64::from(value) * 100.0).round() / 100.0) as f32
  } else {
    ooxmlsdk_layout::units::office_pdf_matrix_number(value)
  }
}

// The empty cell occupies two individually rounded half-em advances
// on the printer. A 61-dot em uses 62 dots and a 92-dot em uses 92.
fn excel_missing_cell(printer_em: f32) -> f32 {
  2.0 * (printer_em * 0.5).round()
}

// Excel rasterizes the entire printer operation for private-use cells
// in a DengXian array, including mapped CP936 glyphs. Other faces need
// this fallback only for missing glyphs. Keep explicit symbols as text.
fn excel_private_use_bitmap(text: &PaintText<'_>) -> bool {
  let item = &text.item;
  if item.style.explicit_symbol_character || item.text.is_ascii() {
    return false;
  }
  if item.style.spreadsheet_printer_cells(&item.text) {
    return item.text.chars().any(super::is_unicode_private_use);
  }
  text
    .portions
    .iter()
    .flat_map(|portion| portion.glyphs.iter().flatten())
    .flat_map(|run| &run.glyphs)
    .any(|glyph| missing_private_glyph(text, glyph))
}

fn missing_symbol_bullet(text: &PaintText<'_>) -> bool {
  let style = &text.item.style;
  if !style.drawingml_character_bullet || style.symbol_font_family.is_none() {
    return false;
  }
  let mut glyphs = text
    .portions
    .iter()
    .flat_map(|portion| portion.glyphs.iter().flatten())
    .flat_map(|run| &run.glyphs);
  glyphs
    .next()
    .is_some_and(|glyph| missing_private_glyph(text, glyph))
    && glyphs.next().is_none()
}

fn missing_private_glyph(text: &PaintText<'_>, glyph: &super::PaintGlyph) -> bool {
  glyph.glyph_id == 0
    && text
      .item
      .text
      .get(glyph.text_range.clone())
      .is_some_and(|part| part.chars().any(super::is_unicode_private_use))
}

fn supported_style(text: &PaintText<'_>) -> bool {
  let style = &text.item.style;
  !(style.semantic_only
    || style.opacity != 1.0
    || style.rotation_deg != 0.0
    || style.pdf_glyph_outlines
    || style.pdf_glyph_outline_options.is_some()
    || style.outline_color.is_some()
    || style.highlight.is_some()
    || style.underline
    || style.strikethrough
    || style.bold
    || style.italic
    || style.horizontal_scale.unwrap_or(1.0) != 1.0
    || style.character_spacing_pt != 0.0
    || text.item.word_spacing_pt != 0.0
    || text.item.paragraph_bidi
    || text.item.hyperlink_url.is_some())
}

struct BitmapPen(PathBuilder);

impl skrifa::outline::OutlinePen for BitmapPen {
  fn move_to(&mut self, x: f32, y: f32) {
    self.0.move_to(x, y);
  }
  fn line_to(&mut self, x: f32, y: f32) {
    self.0.line_to(x, y);
  }
  fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
    self.0.quad_to(cx, cy, x, y);
  }
  fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
    self.0.cubic_to(cx0, cy0, cx1, cy1, x, y);
  }
  fn close(&mut self) {
    self.0.close();
  }
}
