use std::collections::HashMap;
use std::sync::Arc;

use olecfsdk::xls::{
  BiffRecordData, ExtFontScheme, ExtProperty, ExtPropertyData, FixedU16RecordKind, FontAttributes,
  FullColorExt, StyleData, XfRecord, XlsWorkbookView,
};

use super::{
  AlignmentRecord, BorderRecord, CellFormatRecord, DEFAULT_INDEXED_COLORS, DiagonalBorder,
  FillRecord, FontColorSource, FontRecord, ImplicitMinorTheme, NumberFormatRecord, OrderedF64,
  StylesCatalog, ThemeColorPalette, builtin_number_format_codes, indexed_color,
  resolved_border_style, x,
};
use crate::Result;
use crate::localization::OfficeLocaleContext;
use crate::model::{BorderStyle, RgbColor};
use crate::xlsx::workbook::SharedStringRun;

fn binary_underline(value: u8) -> Option<x::UnderlineValues> {
  match value {
    1 => Some(x::UnderlineValues::Single),
    2 => Some(x::UnderlineValues::Double),
    0x21 => Some(x::UnderlineValues::SingleAccounting),
    0x22 => Some(x::UnderlineValues::DoubleAccounting),
    _ => None,
  }
}

fn binary_escapement(value: u16) -> Option<x::VerticalAlignmentRunValues> {
  match value {
    1 => Some(x::VerticalAlignmentRunValues::Superscript),
    2 => Some(x::VerticalAlignmentRunValues::Subscript),
    _ => None,
  }
}

fn full_color(props: &[ExtProperty], kind: u16) -> Option<FullColorExt> {
  props.iter().find_map(|p| match p.data {
    ExtPropertyData::FullColor {
      property_type,
      color,
    } if property_type == kind => Some(color),
    _ => None,
  })
}

impl StylesCatalog {
  pub(in crate::xlsx) fn binary_chart_source_format(
    &self,
    style_index: Option<u32>,
  ) -> Option<&str> {
    let id = self.effective_cell_format(style_index)?.number_format_id?;
    let code = self.number_format_code(id)?;
    // Excel charts fall back to General for linked custom formats with
    // a color directive, even in the negative section. Built-ins such
    // as 38 retain their grouping. MS-XLS IFmt starts custom IDs at 164.
    if id >= 164
      && code.contains('[')
      && ooxmlsdk_formula::calc::number_format::split_sections(code)
        .into_iter()
        .filter_map(super::number_format_color_marker)
        .any(|marker| self.number_format_color(marker).is_some())
    {
      return None;
    }
    Some(code)
  }

  fn apply_binary_theme(
    &mut self,
    theme: Option<&olecfsdk::xls::ThemeRecord>,
    locales: &OfficeLocaleContext,
  ) {
    let Some(theme) = theme.filter(|record| !record.contents.is_empty()) else {
      // Excel 12 can store only a built-in version. When even Theme
      // is absent, valid XFExt schemes use the application theme.
      let version = ImplicitMinorTheme::from_version(theme.map(|record| record.version));
      if version == ImplicitMinorTheme::Office2007 {
        self.theme_colors = ThemeColorPalette {
          colors: [
            0xffffff, 0x000000, 0xeeece1, 0x1f497d, 0x4f81bd, 0xc0504d, 0x9bbb59, 0x8064a2,
            0x4bacc6, 0xf79646, 0x0000ff, 0x800080,
          ]
          .map(|rgb| Some(super::indexed_rgb(rgb))),
        };
      }
      if locales
        .default_document_resource_locale()
        .is_simplified_chinese()
      {
        self.implicit_minor_theme = Some(version);
        self.theme_minor_east_asian = Some(Arc::from(version.font_family()));
        self.theme_major_east_asian = Some(Arc::from(match version {
          ImplicitMinorTheme::Office2007 => version.font_family(),
          ImplicitMinorTheme::ApplicationDefault => "DengXian Light",
        }));
      }
      return;
    };
    // MS-XLS Theme.rgb holds a theme manager and its DrawingML theme.
    // Resolve the script of the document, independent of the UI language.
    let Some(theme) =
      crate::common::office_art::embedded_xml(&theme.contents, "theme/theme/theme1.xml")
        .and_then(|xml| xml.parse::<super::a::Theme>().ok())
    else {
      return;
    };
    let elements = &theme.theme_elements;
    let fonts = super::ThemeFontScheme::from_dml(&elements.font_scheme);
    let face = |token| {
      fonts
        .resolve_font_for_language(token, locales.default_document_language())
        .map(Arc::from)
    };
    self.theme_major_east_asian = face("+mj-ea");
    self.theme_minor_east_asian = face("+mn-ea");
    self.theme_fonts = Some(fonts);
    self.theme_format = Some(super::ThemeFormatScheme::from_dml(&elements.format_scheme));
    self.theme_colors = ThemeColorPalette::from_dml(&elements.color_scheme);
  }

  pub(in crate::xlsx) fn push_binary_differential(
    &mut self,
    base: Option<&olecfsdk::xls::DxfN>,
    extended: Option<&olecfsdk::xls::DxfN12>,
  ) -> Option<u32> {
    let (format, extension) = match extended {
      Some(olecfsdk::xls::DxfN12::Formatting { format, extension }) => {
        (format.as_ref(), extension.as_ref())
      }
      _ => (base?, None),
    };
    let full_color = |kind| self.binary_extended_color(full_color(&extension?.properties, kind)?);
    let fill = format.pattern.and_then(|pattern| {
      // MS-XLS DXFN flsNinch, icvFNinch and icvBNinch are independent.
      // A CF rule can supply just the background of a solid fill.
      let flags = format.flags.bits();
      let color = |index: u16| indexed_color(&self.indexed_colors, u32::from(index & 0x7f));
      let foreground = (flags & (1 << 17) == 0)
        .then(|| full_color(4).or_else(|| color(pattern.color_indexes)))
        .flatten();
      let background = (flags & (1 << 18) == 0)
        .then(|| full_color(5).or_else(|| color(pattern.color_indexes >> 7)))
        .flatten();
      if foreground.is_none() && background.is_none() {
        return None;
      }
      let kind = if flags & (1 << 16) != 0 {
        x::PatternValues::Solid
      } else {
        binary_pattern(u32::from(pattern.pattern_style >> 10))
      };
      // In a DXF, unlike a cell XF, a solid fill uses the background
      // even if a foreground is also present (including XFExt colors).
      if kind == x::PatternValues::Solid {
        return background.or(foreground).map(FillRecord::solid);
      }
      Some(FillRecord::from_pattern(kind, foreground, background))
    });
    let font = format.font.as_ref().map(|font| FontRecord {
      name: font.font_family().map(Arc::from),
      color: full_color(13)
        .or_else(|| indexed_color(&self.indexed_colors, font.color_index as u32)),
      size_pt: (font.font_height > 0).then(|| OrderedF64::new(f64::from(font.font_height) / 20.0)),
      bold: (font.weight_modified == 0).then_some(font.font_weight >= 700),
      italic: (font.option_flags & 2 == 0).then_some(font.font_options & 2 != 0),
      strikethrough: (font.option_flags & 0x80 == 0).then_some(font.font_options & 0x80 != 0),
      // DXFFntD fUlsNinch and fSssNinch suppress individual overrides.
      // An explicit zero clears the effect inherited from the cell XF.
      underline: match (font.underline_modified, font.underline_and_unused as u8) {
        (0, 0) => Some(x::UnderlineValues::None),
        (0, code) => binary_underline(code),
        _ => None,
      },
      vertical_alignment: match (font.escapement_modified, font.escapement) {
        (0, 0) => Some(x::VerticalAlignmentRunValues::Baseline),
        (0, code) => binary_escapement(code),
        _ => None,
      },
      ..Default::default()
    });
    // DXFN has the same four edge descriptors as XF, with independent
    // gl*Ninch flags. An explicit empty edge must still clear its border.
    let ignored = |bit: u8| format.flags.bits() & (1u64 << bit) != 0;
    let mut border_side_present = [false; 6];
    let border = format.border.map(|edge| {
      let mut record = binary_border(
        edge.styles_and_side_colors,
        edge.remaining_colors_and_diagonal,
        &self.indexed_colors,
        full_color,
      );
      for (i, side) in [
        &mut record.left,
        &mut record.right,
        &mut record.top,
        &mut record.bottom,
      ]
      .into_iter()
      .enumerate()
      {
        border_side_present[i] = !ignored(10 + i as u8);
        if !border_side_present[i] {
          *side = None;
        }
      }
      record
    });
    let number_format = format
      .number_format
      .as_ref()
      .filter(|_| !ignored(19))
      .and_then(|value| {
        use olecfsdk::xls::DxfNumberFormat;
        Some(match value {
          DxfNumberFormat::BuiltIn { format_index, .. } => {
            let id = u32::from(*format_index);
            NumberFormatRecord {
              id,
              code: self.number_format_code(id)?.to_owned(),
            }
          }
          DxfNumberFormat::UserDefined { format, .. } => NumberFormatRecord {
            id: 0,
            code: String::try_from(&format.text).ok()?,
          },
        })
      });
    let index = self.differential_format_records.len() as u32;
    self
      .differential_format_records
      .push(super::DifferentialFormatRecord {
        fill,
        font,
        border,
        border_side_present,
        number_format,
        ..Default::default()
      });
    Some(index)
  }

  pub(in crate::xlsx) fn binary_series_fill(&self, slot: usize) -> Option<RgbColor> {
    // BIFF's automatic series fills cycle through the 56 workbook
    // palette entries starting at index 24, wrapping from 63 to 8.
    indexed_color(&self.indexed_colors, 8 + ((slot % 56 + 16) % 56) as u32)
  }

  fn binary_extended_color(&self, color: olecfsdk::xls::FullColorExt) -> Option<RgbColor> {
    let tint = (f64::from(color.tint) / 32767.).clamp(-1., 1.);
    let base = match color.color_type {
      1 => indexed_color(&self.indexed_colors, color.color_value)?,
      2 => {
        let [r, g, b, _] = color.color_value.to_le_bytes();
        RgbColor { r, g, b }
      }
      3 => return self.theme_color(color.color_value, tint),
      _ => return None,
    };
    if tint == 0. {
      return Some(base);
    }
    Some(super::rgb_from_resolved(super::apply_excel_tint(
      super::ResolvedColor::new(base.r, base.g, base.b),
      tint,
    )))
  }

  pub(in crate::xlsx) fn binary_shape_color(&self, value: u32) -> Option<RgbColor> {
    let [r, g, b, flags] = value.to_le_bytes();
    match flags {
      0 | 2 => Some(RgbColor { r, g, b }),
      1 | 8 => indexed_color(&self.indexed_colors, value & 0xffff),
      _ => None,
    }
  }

  pub(in crate::xlsx) fn binary_string_run(
    &self,
    text: &str,
    index: Option<u16>,
  ) -> SharedStringRun {
    let mut run = SharedStringRun {
      text: text.to_owned(),
      ..Default::default()
    };
    if let Some(font) = index.and_then(|index| self.font_records.get(usize::from(index))) {
      let mut style = crate::model::TextStyle::default();
      // An SST FormatRun names a physical FONT, not the first cell XF
      // using that font. Index zero returns to the workbook default.
      let physical;
      let font = if index != Some(0) && font.scheme != x::FontSchemeValues::None {
        physical = FontRecord {
          scheme: x::FontSchemeValues::None,
          ..font.clone()
        };
        &physical
      } else {
        font
      };
      self.apply_font_family(font, &mut style);
      run.has_properties = true;
      run.font_family = style.font_family.as_deref().map(str::to_owned);
      run.east_asia_font_family = style
        .east_asia_font_family
        .or(style.font_family)
        .as_deref()
        .map(str::to_owned);
      run.fallback_font_family = style.fallback_font_family.as_deref().map(str::to_owned);
      run.font_size_pt = font.size_pt.map(|size| size.get() as f32);
      run.color = font.color;
      run.bold = font.bold;
      run.italic = font.italic;
      run.underline = font.underline;
      run.strikethrough = font.strikethrough;
      run.vertical_alignment = font.vertical_alignment;
    }
    run
  }

  pub(in crate::xlsx) fn from_binary_workbook(
    workbook: &XlsWorkbookView<'_>,
    date_system: ooxmlsdk_formula::DateSystem,
    locales: &OfficeLocaleContext,
  ) -> Result<Self> {
    let mut indexed_colors = DEFAULT_INDEXED_COLORS.to_vec();
    let mut normal_xf = 0;
    let mut theme_fonts = false;
    let mut theme = None;
    let mut format_checksum = None;
    let mut catalog = Self {
      theme_colors: ThemeColorPalette::office_default(),
      ..Self::default()
    };
    for record in workbook.globals_records() {
      match &record.data {
        // A pre-Excel 2007 save can retain Theme and XFExt records.
        // Excel uses the physical FONT faces for those files.
        BiffRecordData::Bof(bof) => theme_fonts = bof.last_saved_version() >= 4,
        BiffRecordData::XfCrc(crc) => format_checksum = Some(crc),
        BiffRecordData::Theme(record) => theme = Some(record),
        BiffRecordData::Palette(palette) => {
          for (rgb, value) in indexed_colors[8..].iter_mut().zip(&palette.colors) {
            let [r, g, b, _] = value.to_le_bytes();
            *rgb = RgbColor { r, g, b };
          }
        }
        BiffRecordData::Style(style)
          if matches!(style.data, StyleData::BuiltIn { style_id: 0, .. }) =>
        {
          normal_xf = usize::from(style.xf_and_flags & 0x0fff);
        }
        _ => {}
      }
    }
    let mut registry = ooxmlsdk_fonts::FontRegistry::new();
    // A formula outside the print area also triggers Excel's font refresh.
    // Only workbooks with charset aliases need this extra lookup.
    let refresh_aliases = std::cell::LazyCell::new(|| {
      workbook.sheets().iter().any(|sheet| {
        sheet.direct_records().find_map(|record| match record.data {
          BiffRecordData::FixedU16 {
            kind: FixedU16RecordKind::CalcMode,
            value: 0,
          } => Some(false),
          BiffRecordData::Formula(_) | BiffRecordData::Formula4Compatibility(_) => Some(true),
          _ => None,
        }) == Some(true)
      })
    });
    let mut font_records = workbook
      .fonts()
      .map(|font| {
        let index = u32::from(font.color_index);
        let color = indexed_color(&indexed_colors, index);
        let mut name = String::try_from(&font.name)?;
        if super::arial_alias_charset(&name) == Some(i32::from(font.charset)) && !*refresh_aliases {
          name = "Arial".into();
        }
        // Missing Big5 script/decorative fonts have separate metric and
        // Han faces. Excel measures the row with Ebrima even for Han-only
        // cells. A real installed face always wins over the substitution.
        let binary_substitution = (font.charset == 136
          && matches!(font.family, 4 | 5)
          && !name.is_empty()
          && crate::fonts::font_table_named_face(&mut registry, &name).is_none())
        .then_some(("Ebrima", "SimSun"));
        Ok(FontRecord {
          name: (!name.is_empty()).then(|| name.into()),
          binary_substitution,
          family: Some(i32::from(font.family)),
          charset: Some(i32::from(font.charset)),
          size_pt: (font.height_twips > 0)
            .then(|| OrderedF64::new(f64::from(font.height_twips) / 20.0)),
          color,
          color_source: color.map(|_| (FontColorSource::Indexed(index), OrderedF64::new(0.0))),
          bold: Some(font.bold_weight >= 700),
          // MS-XLS §2.4.122 Font.bls can also carry GDI FW_SEMIBOLD.
          binary_semibold: font.bold_weight == 600,
          italic: Some(font.attributes.contains(FontAttributes::ITALIC)),
          strikethrough: Some(font.attributes.contains(FontAttributes::STRIKEOUT)),
          underline: binary_underline(font.underline),
          vertical_alignment: binary_escapement(font.escapement),
          ..FontRecord::default()
        })
      })
      .collect::<olecfsdk::Result<Vec<_>>>()?;
    // MS-XLS reserves FontIndex 4. The format indices otherwise stay as stored.
    if font_records.len() > 4 {
      font_records.insert(4, FontRecord::default());
    }
    let custom_number_formats = workbook
      .formats()
      .map(|format| {
        let code = String::try_from(&format.format_string)?;
        Ok(NumberFormatRecord {
          id: u32::from(format.format_index),
          code: if code.is_empty() {
            "General".into()
          } else {
            code
          },
        })
      })
      .collect::<olecfsdk::Result<Vec<_>>>()?;
    let mut extensions = HashMap::new();
    if format_checksum.is_none_or(|crc| crc.matches_formats(workbook.xfs())) {
      extensions.extend(
        workbook
          .xf_extensions()
          .map(|ext| (usize::from(ext.xf_index), ext.properties.as_slice())),
      );
    }
    if theme.is_some() || (theme_fonts && !extensions.is_empty()) {
      catalog.apply_binary_theme(theme, locales);
    }
    catalog.indexed_colors = indexed_colors;
    let mut cell_xfs = Vec::new();
    let mut fill_records = Vec::new();
    let mut border_records = Vec::new();
    for (index, xf) in resolved_xfs(workbook.xfs()).enumerate() {
      let props = extensions.get(&index).copied().unwrap_or_default();
      let color = |kind| catalog.binary_extended_color(full_color(props, kind)?);
      fill_records.push(binary_fill(xf, &catalog.indexed_colors, color));
      border_records.push(binary_border(
        u32::from(xf.border_style_flags) | (u32::from(xf.border_color_flags) << 16),
        xf.additional_border_color_flags,
        &catalog.indexed_colors,
        color,
      ));
      cell_xfs.push(binary_format(xf, index as u32));
    }
    catalog.font_records = font_records;
    if !extensions.is_empty() {
      catalog.apply_binary_fonts(&extensions, &mut cell_xfs, theme_fonts);
    }
    // BIFF embeds a fill in every XF. Intern the Normal fill so an XF
    // that changes only font or alignment leaves the table style visible.
    if let Some(normal) = fill_records.get(normal_xf) {
      for (format, fill) in cell_xfs.iter_mut().zip(&fill_records) {
        if fill == normal {
          format.fill_id = Some(normal_xf as u32);
        }
      }
    }
    let style_xfs = cell_xfs.clone();
    let normal_format = style_xfs.get(normal_xf);
    resolve_style_references_in_cells(&mut cell_xfs);
    Ok(Self {
      normal_font_id: normal_format.and_then(|format| format.font_id).unwrap_or(0),
      normal_fill_id: normal_format.and_then(|format| format.fill_id).unwrap_or(0),
      style_xfs,
      cell_xfs,
      custom_number_formats,
      fill_records,
      border_records,
      date_system,
      locales: locales.clone(),
      builtin_number_formats: builtin_number_format_codes(locales),
      ..catalog
    })
  }

  // Font schemes and colors live on XFExt. Keep the physical FONT slots
  // available to chart and TxO runs, interning distinct cell overrides.
  fn apply_binary_fonts(
    &mut self,
    extensions: &HashMap<usize, &[ExtProperty]>,
    formats: &mut [CellFormatRecord],
    theme_fonts: bool,
  ) {
    let mut schemes = vec![None; self.font_records.len()];
    let mut variants = HashMap::new();
    for (index, format) in formats.iter_mut().enumerate() {
      let Some(id) = format.font_id else { continue };
      let Some(slot) = schemes.get_mut(id as usize) else {
        continue;
      };
      let source = format
        .style_xf_id
        .filter(|_| !format.apply_font)
        .map_or(index, |id| id as usize);
      let props = extensions.get(&source).copied().unwrap_or_default();
      let scheme = props
        .iter()
        .find_map(|p| match p.data {
          ExtPropertyData::FontScheme(ExtFontScheme::Byte(value)) => Some(u16::from(value)),
          ExtPropertyData::FontScheme(ExtFontScheme::Word(value)) => Some(value),
          _ => None,
        })
        .filter(|_| theme_fonts)
        .unwrap_or(0);
      let color = full_color(props, 13);
      let key = (
        id,
        scheme,
        color.map(|v| (v.color_type, v.color_value, v.tint)),
      );
      if let Some(&variant) = variants.get(&key) {
        format.font_id = Some(variant);
        continue;
      }
      let scheme = match scheme {
        1 => x::FontSchemeValues::Major,
        2 => x::FontSchemeValues::Minor,
        _ => x::FontSchemeValues::None,
      };
      let original = &mut self.font_records[id as usize];
      original.scheme = *slot.get_or_insert(scheme);
      let mut font = original.clone();
      font.scheme = scheme;
      if let Some(c) = color
        && let Some(rgb) = self.binary_extended_color(c)
      {
        let source = match c.color_type {
          1 => FontColorSource::Indexed(c.color_value),
          3 => FontColorSource::Theme(c.color_value),
          _ => FontColorSource::Rgb(rgb),
        };
        font.color = Some(rgb);
        font.color_source = Some((source, OrderedF64::new(f64::from(c.tint) / 32767.)));
      }
      let variant = if font == self.font_records[id as usize] {
        id
      } else {
        self.font_records.push(font);
        (self.font_records.len() - 1) as u32
      };
      variants.insert(key, variant);
      format.font_id = Some(variant);
    }
  }
}

const XF_STYLE: u16 = 0x0004;
const DEFAULT_CELL_XF: usize = 15;

fn resolve_style_references_in_cells(formats: &mut [CellFormatRecord]) {
  // BIFF stores StyleXF and CellXF in the same table. A style slot used
  // as a cell (including the implicit slot zero) resolves to CellXF 0x0F.
  // Preserve the original slots separately for parent-style lookups.
  let Some(default) = formats.get(DEFAULT_CELL_XF) else {
    return;
  };
  let default = if default.style_xf_id.is_some() {
    default.clone()
  } else {
    // With a StyleXF in the default slot, Excel uses FONT 0 and centers
    // the cell vertically. It cannot supply a shared bottom baseline.
    CellFormatRecord {
      number_format_id: Some(0),
      font_id: Some(0),
      apply_number_format: true,
      apply_font: true,
      apply_alignment: true,
      has_alignment: true,
      alignment: Some(AlignmentRecord {
        vertical: Some(x::VerticalAlignmentValues::Center),
        ..Default::default()
      }),
      ..Default::default()
    }
  };
  for format in formats.iter_mut().filter(|f| f.style_xf_id.is_none()) {
    format.clone_from(&default);
  }
}

// Excel uses a contiguous format table until it encounters the first
// repeated cell XF. Style XFs retain independent slots. Native probes
// show a 32-slot growth step for the contiguous prefix, then a further
// 32 slots starting at each new format's physical index. A duplicate
// outside that range renders with the default cell XF, without changing
// the source indices used by XFExt or the BIFF writer.
fn resolved_xfs<'a>(xfs: impl Iterator<Item = &'a XfRecord>) -> impl Iterator<Item = &'a XfRecord> {
  const BLOCK: usize = 32;
  let mut distinct = std::collections::HashSet::new();
  let mut prefix = 0usize;
  let mut limit = 0;
  let mut default = None;
  xfs.enumerate().map(move |(index, xf)| {
    if index == DEFAULT_CELL_XF {
      default = Some(xf);
    }
    if xf.cell_flags & XF_STYLE != 0 || distinct.insert(xf) {
      limit = index.max(prefix.next_multiple_of(BLOCK)) + BLOCK;
      if index == prefix {
        prefix += 1;
      }
    } else if index >= limit {
      return default.unwrap_or(xf);
    }
    xf
  })
}

fn binary_format(xf: &XfRecord, index: u32) -> CellFormatRecord {
  let is_style = xf.cell_flags & XF_STYLE != 0;
  let applies = |group| is_style || xf.indentation_flags & group != 0;
  let horizontal = match xf.alignment_flags & 7 {
    1 => x::HorizontalAlignmentValues::Left,
    2 => x::HorizontalAlignmentValues::Center,
    3 => x::HorizontalAlignmentValues::Right,
    4 => x::HorizontalAlignmentValues::Fill,
    5 => x::HorizontalAlignmentValues::Justify,
    6 => x::HorizontalAlignmentValues::CenterContinuous,
    7 => x::HorizontalAlignmentValues::Distributed,
    _ => x::HorizontalAlignmentValues::General,
  };
  let vertical = match (xf.alignment_flags >> 4) & 7 {
    0 => x::VerticalAlignmentValues::Top,
    1 => x::VerticalAlignmentValues::Center,
    3 => x::VerticalAlignmentValues::Justify,
    4 => x::VerticalAlignmentValues::Distributed,
    _ => x::VerticalAlignmentValues::Bottom,
  };
  CellFormatRecord {
    number_format_id: Some(u32::from(xf.number_format_index)),
    font_id: Some(u32::from(xf.font_index)),
    fill_id: Some(index),
    border_id: Some(index),
    style_xf_id: (!is_style).then_some(u32::from(xf.cell_flags >> 4)),
    quote_prefix: xf.cell_flags & 8 != 0,
    pivot_button: xf.fill_flags & 0x4000 != 0,
    apply_number_format: applies(0x0400),
    apply_font: applies(0x0800),
    // MS-XLS CellXF.fAtrAlc controls propagation of later parent edits.
    // The alignment stored in this XF is already the current alignment.
    apply_alignment: true,
    apply_border: applies(0x2000),
    apply_fill: applies(0x4000),
    apply_protection: applies(0x8000),
    has_alignment: true,
    alignment: Some(AlignmentRecord {
      horizontal: Some(horizontal),
      vertical: Some(vertical),
      text_rotation: Some(u32::from(xf.alignment_flags >> 8)),
      wrap_text: xf.alignment_flags & 8 != 0,
      indent: Some(u32::from(xf.indentation_flags & 15)),
      relative_indent: None,
      justify_last_line: xf.alignment_flags & 0x0080 != 0,
      shrink_to_fit: xf.indentation_flags & 0x0010 != 0,
      reading_order: Some(u32::from((xf.indentation_flags >> 6) & 3)),
    }),
  }
}

fn binary_fill(
  xf: &XfRecord,
  palette: &[RgbColor],
  extended: impl Fn(u16) -> Option<RgbColor>,
) -> FillRecord {
  let kind = binary_pattern(xf.additional_border_color_flags >> 26);
  let foreground = indexed_color(palette, u32::from(xf.fill_flags & 0x7f));
  let background = indexed_color(palette, u32::from((xf.fill_flags >> 7) & 0x7f));
  FillRecord::from_pattern(kind, extended(4).or(foreground), extended(5).or(background))
}

fn binary_pattern(code: u32) -> x::PatternValues {
  use x::PatternValues::*;
  match code {
    1 => Solid,
    2 => MediumGray,
    3 => DarkGray,
    4 => LightGray,
    5 => DarkHorizontal,
    6 => DarkVertical,
    7 => DarkDown,
    8 => DarkUp,
    9 => DarkGrid,
    10 => DarkTrellis,
    11 => LightHorizontal,
    12 => LightVertical,
    13 => LightDown,
    14 => LightUp,
    15 => LightGrid,
    16 => LightTrellis,
    17 => Gray125,
    18 => Gray0625,
    _ => None,
  }
}

fn binary_border(
  styles: u32,
  other: u32,
  palette: &[RgbColor],
  extended: impl Fn(u16) -> Option<RgbColor>,
) -> BorderRecord {
  let sides = styles >> 16;
  let border = |kind, style: u32, color: u32| {
    let override_color = extended(kind);
    let index = color & 127;
    if index == 65 && override_color.is_none() {
      return None;
    }
    binary_border_style(
      style & 15,
      override_color.or_else(|| indexed_color(palette, index)),
    )
  };
  let diagonal = (sides >> 14 != 0)
    .then(|| border(11, other >> 21, other >> 14))
    .flatten()
    .map(|style| DiagonalBorder {
      up: sides & 0x8000 != 0,
      down: sides & 0x4000 != 0,
      style,
    });
  BorderRecord {
    left: border(9, styles, sides),
    right: border(10, styles >> 4, sides >> 7),
    top: border(7, styles >> 8, other),
    bottom: border(8, styles >> 12, other >> 7),
    diagonal,
  }
}

fn binary_border_style(style: u32, color: Option<RgbColor>) -> Option<BorderStyle> {
  use x::BorderStyleValues as Kind;
  let style = match style {
    1 => Kind::Thin,
    2 => Kind::Medium,
    3 => Kind::Dashed,
    4 => Kind::Dotted,
    5 => Kind::Thick,
    6 => Kind::Double,
    7 => Kind::Hair,
    8 => Kind::MediumDashed,
    9 => Kind::DashDot,
    10 => Kind::MediumDashDot,
    11 => Kind::DashDotDot,
    12 => Kind::MediumDashDotDot,
    13 => Kind::SlantDashDot,
    _ => return None,
  };
  Some(resolved_border_style(style, color))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn linked_chart_formats_distinguish_custom_colors_from_padding() {
    let mut styles = StylesCatalog::default();
    styles.cell_xfs.push(CellFormatRecord {
      number_format_id: Some(38),
      ..Default::default()
    });
    assert!(
      styles
        .binary_chart_source_format(None)
        .unwrap()
        .contains("#,##0")
    );
    styles.cell_xfs[0].number_format_id = Some(176);
    styles.custom_number_formats.push(NumberFormatRecord {
      id: 176,
      code: r"#,##0_ ;[Red]\-#,##0\ ".into(),
    });
    assert_eq!(styles.binary_chart_source_format(None), None);
    assert!(
      styles
        .number_format_code_for_cell(None)
        .unwrap()
        .contains("[Red]")
    );
    for code in ["#,##0_ ;-#,##0 ", "0.00%", "[h]:mm:ss", r#"0";[Red]""#] {
      styles.custom_number_formats[0].code = code.into();
      assert_eq!(styles.binary_chart_source_format(None), Some(code));
    }
  }

  #[test]
  fn automatic_series_fills_follow_the_workbook_palette_cycle() {
    let mut styles = StylesCatalog::default();
    let expected = super::super::indexed_rgb(0x9999ff);
    assert_eq!(styles.binary_series_fill(0), Some(expected));
    styles.indexed_colors = DEFAULT_INDEXED_COLORS.to_vec();
    let custom = super::super::indexed_rgb(0x123456);
    styles.indexed_colors[24] = custom;
    assert_eq!(styles.binary_series_fill(0), Some(custom));
    assert_eq!(
      styles.binary_series_fill(40),
      Some(DEFAULT_INDEXED_COLORS[8])
    );
    assert_eq!(styles.binary_series_fill(56), Some(custom));
  }

  #[test]
  fn cell_references_to_style_slots_use_the_default_cell_xf() {
    let style = CellFormatRecord {
      font_id: Some(5),
      ..Default::default()
    };
    let cell = CellFormatRecord {
      font_id: Some(6),
      style_xf_id: Some(0),
      ..Default::default()
    };
    let mut formats = vec![style; DEFAULT_CELL_XF + 1];
    formats.push(cell.clone());
    let mut valid = formats.clone();
    valid[DEFAULT_CELL_XF] = cell.clone();
    resolve_style_references_in_cells(&mut valid);
    assert_eq!(valid[0], cell);

    resolve_style_references_in_cells(&mut formats);
    assert_eq!(formats[DEFAULT_CELL_XF + 1], cell);
    assert_eq!(formats[0], formats[DEFAULT_CELL_XF]);
    assert_eq!(formats[0].font_id, Some(0));
    assert_eq!(
      formats[0].alignment.unwrap().vertical,
      Some(x::VerticalAlignmentValues::Center)
    );
  }

  #[test]
  fn repeated_cell_formats_follow_the_first_duplicate_and_later_distinct_slots() {
    let cell = |font_index| XfRecord {
      font_index,
      number_format_index: 0,
      cell_flags: 1,
      alignment_flags: 0,
      indentation_flags: 0,
      border_style_flags: 0,
      border_color_flags: 0,
      additional_border_color_flags: 0,
      fill_flags: 0,
    };
    // Excel controls with the same repeated style records, then a
    // variable number of distinct cell formats and a long duplicate run.
    for (last, expected) in [(32, 64), (33, 96), (64, 96), (65, 128)] {
      let mut xfs = vec![cell(1); 168];
      for xf in &mut xfs[..15] {
        xf.cell_flags |= XF_STYLE;
      }
      for (index, xf) in xfs.iter_mut().enumerate().take(last + 1).skip(15) {
        *xf = cell(index as u16);
      }
      xfs[last + 1..].fill(cell(last as u16));
      xfs[130] = cell(130);
      let mapped = resolved_xfs(xfs.iter()).collect::<Vec<_>>();
      assert_eq!(mapped[expected - 1], &xfs[last]);
      assert_eq!(mapped[expected], &xfs[15]);
      assert_eq!(mapped[130], &xfs[130]);
      assert_eq!(mapped[161], &xfs[last]);
      assert_eq!(mapped[162], &xfs[15]);
    }
  }
}
