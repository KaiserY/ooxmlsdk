use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
use ooxmlsdk::parts::workbook_part::WorkbookPart;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;
use std::sync::Arc;

use crate::common::drawingml_color::{
  Color, ResolvedColor, apply_excel_tint, apply_transformations,
};
use crate::error::Result;
use crate::field_datetime;
use crate::localization::{OfficeLocaleContext, OfficeResourceLocale};
use crate::model::{BorderDashPattern, BorderStyle, RgbColor, TextStyle};
use crate::pptx::drawingml::fill::FillProperties;
use crate::pptx::drawingml::line::LineProperties;
use crate::pptx::drawingml::shape_properties::EffectProperties;
use crate::pptx::drawingml::theme::{ThemeColorScheme, ThemeFontScheme, ThemeFormatScheme};
use crate::units;

use super::worksheet::{CellAddress, CellRange};

mod binary;

#[derive(Clone, Debug, Default)]
pub(crate) struct StylesCatalog {
  pub(crate) custom_number_formats: Vec<NumberFormatRecord>,
  pub(crate) style_xfs: Vec<CellFormatRecord>,
  pub(crate) cell_xfs: Vec<CellFormatRecord>,
  pub(crate) font_records: Vec<FontRecord>,
  normal_font_id: u32,
  normal_fill_id: u32,
  pub(crate) fill_records: Vec<FillRecord>,
  pub(crate) border_records: Vec<BorderRecord>,
  pub(crate) differential_format_records: Vec<DifferentialFormatRecord>,
  pub(crate) table_style_records: Vec<TableStyleRecord>,
  theme_fonts: Option<ThemeFontScheme>,
  theme_format: Option<ThemeFormatScheme>,
  pub(super) theme_colors: ThemeColorPalette,
  indexed_colors: Vec<RgbColor>,
  theme_major_east_asian: Option<Arc<str>>,
  theme_minor_east_asian: Option<Arc<str>>,
  implicit_minor_theme: Option<ImplicitMinorTheme>,
  modern_excel_stylesheet_extensions: bool,
  pub(crate) date_system: ooxmlsdk_formula::DateSystem,
  builtin_number_formats: BuiltinNumberFormatCodes,
  locales: OfficeLocaleContext,
}

pub(super) fn office_2007_theme(version: Option<u32>) -> bool {
  matches!(version, Some(123_820 | 124_226))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ImplicitMinorTheme {
  Office2007,
  ApplicationDefault,
}

impl ImplicitMinorTheme {
  fn from_version(version: Option<u32>) -> Self {
    // The 123820 and 124226 built-in themes retain the Office 2007
    // body face. A current or omitted version uses the application theme.
    if office_2007_theme(version) {
      Self::Office2007
    } else {
      Self::ApplicationDefault
    }
  }

  fn font_family(self) -> &'static str {
    match self {
      Self::Office2007 => "SimSun",
      Self::ApplicationDefault => "DengXian",
    }
  }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ThemeColorPalette {
  colors: [Option<RgbColor>; 12],
}

impl ThemeColorPalette {
  pub(super) fn header_footer_color(&self, code: &str) -> Option<RgbColor> {
    if code.len() != 6 || !code.is_ascii() {
      return None;
    }
    if matches!(code.as_bytes()[2], b'+' | b'-') {
      // SpreadsheetML header/footer colors use a decimal theme index and a
      // signed three-digit tint percentage, alongside the six-digit RGB form.
      if !code.as_bytes()[..2].iter().all(u8::is_ascii_digit) {
        return None;
      }
      let index = code[..2].parse::<u32>().ok()?;
      let tint = f64::from(code[2..].parse::<i16>().ok()?) / 100.0;
      return color_from_components(
        Some(index),
        None,
        None,
        (tint.abs() <= 1.0).then_some(tint),
        &[],
        self,
      )
      .or(Some(RgbColor {
        r: 255,
        g: 255,
        b: 255,
      }));
    }
    // Excel also accepts letters beyond F in the RGB form, accumulating
    // each pair in a byte (for example AZ gives A3).
    let channel = |pair: &[u8]| {
      let high = char::from(pair[0]).to_digit(36)?;
      let low = char::from(pair[1]).to_digit(36)?;
      Some((16 * high + low) as u8)
    };
    let bytes = code.as_bytes();
    Some(RgbColor {
      r: channel(&bytes[..2])?,
      g: channel(&bytes[2..4])?,
      b: channel(&bytes[4..])?,
    })
  }

  fn office_default() -> Self {
    // The current Office default theme (introduced in 2023), used by Excel
    // when the workbook has no theme part. Spreadsheet theme indices start
    // with lt1/dk1/lt2/dk2 rather than DrawingML's dk1/lt1/dk2/lt2 order.
    let mut colors = crate::common::color_math::OFFICE_THEME_RGB;
    colors.swap(0, 1);
    colors.swap(2, 3);
    Self {
      colors: colors.map(|color| Some(indexed_rgb(color))),
    }
  }

  fn from_dml(scheme: &a::ColorScheme) -> Self {
    let scheme = ThemeColorScheme::from_dml(scheme);
    let tokens = [
      a::ColorSchemeIndexValues::Light1,
      a::ColorSchemeIndexValues::Dark1,
      a::ColorSchemeIndexValues::Light2,
      a::ColorSchemeIndexValues::Dark2,
      a::ColorSchemeIndexValues::Accent1,
      a::ColorSchemeIndexValues::Accent2,
      a::ColorSchemeIndexValues::Accent3,
      a::ColorSchemeIndexValues::Accent4,
      a::ColorSchemeIndexValues::Accent5,
      a::ColorSchemeIndexValues::Accent6,
      a::ColorSchemeIndexValues::Hyperlink,
      a::ColorSchemeIndexValues::FollowedHyperlink,
    ];
    let mut colors = [None; 12];
    for (index, token) in tokens.into_iter().enumerate() {
      colors[index] = scheme
        .get_color(token)
        .and_then(resolve_spreadsheet_theme_color)
        .map(rgb_from_resolved);
    }
    Self { colors }
  }

  fn get(&self, index: u32) -> Option<RgbColor> {
    self.colors.get(index as usize).copied().flatten()
  }
}

fn resolve_spreadsheet_theme_color(color: &Color) -> Option<ResolvedColor> {
  if let Color::System(system) = color {
    // ECMA-376 Part 1 §20.1.10.58 binds sysClr to the viewing system and
    // reserves lastClr for systems that cannot resolve it. The configured
    // Windows Office environment exposes the two system colors used by
    // spreadsheet theme backgrounds/text as white and black respectively.
    // Keep the authored fallback for less common system colors until their
    // fixed-output values are established independently.
    let mut base = match system.value {
      a::SystemColorValues::Window => ResolvedColor::new(255, 255, 255),
      a::SystemColorValues::WindowText => ResolvedColor::new(0, 0, 0),
      _ => return color.resolve_rgb(&mut |_| None::<Color>, None),
    };
    apply_transformations(&mut base, &system.transformations);
    return Some(base);
  }
  color.resolve_rgb(&mut |_| None::<Color>, None)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct BuiltinNumberFormatCodes {
  short_date: Arc<str>,
  short_date_time: Arc<str>,
}

impl Default for BuiltinNumberFormatCodes {
  fn default() -> Self {
    Self {
      short_date: Arc::from("M/D/YYYY"),
      short_date_time: Arc::from("M/D/YYYY h:mm"),
    }
  }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NumberFormatRecord {
  pub(crate) id: u32,
  pub(crate) code: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CellFormatRecord {
  pub(crate) number_format_id: Option<u32>,
  pub(crate) font_id: Option<u32>,
  pub(crate) fill_id: Option<u32>,
  pub(crate) border_id: Option<u32>,
  pub(crate) style_xf_id: Option<u32>,
  pub(crate) quote_prefix: bool,
  pub(crate) pivot_button: bool,
  pub(crate) apply_number_format: bool,
  pub(crate) apply_font: bool,
  pub(crate) apply_fill: bool,
  pub(crate) apply_border: bool,
  pub(crate) apply_alignment: bool,
  pub(crate) apply_protection: bool,
  pub(crate) has_alignment: bool,
  pub(crate) alignment: Option<AlignmentRecord>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FontColorSource {
  Theme(u32),
  Rgb(RgbColor),
  Indexed(u32),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct FontRecord {
  pub(crate) name: Option<Arc<str>>,
  pub(super) binary_substitution: Option<(&'static str, &'static str)>,
  pub(super) binary_semibold: bool,
  pub(crate) family: Option<i32>,
  pub(crate) charset: Option<i32>,
  pub(crate) size_pt: Option<OrderedF64>,
  pub(crate) color: Option<RgbColor>,
  // Automatic color has no source. Preserve theme and palette identity even
  // when they resolve to the same RGB as a literal color.
  pub(super) color_source: Option<(FontColorSource, OrderedF64)>,
  // DXF font properties are sparse: an omitted effect inherits, while an
  // explicit false clears the underlying cell/table effect (§18.8.14–15).
  pub(crate) bold: Option<bool>,
  pub(crate) italic: Option<bool>,
  pub(crate) underline: Option<x::UnderlineValues>,
  pub(crate) strikethrough: Option<bool>,
  pub(crate) vertical_alignment: Option<x::VerticalAlignmentRunValues>,
  pub(crate) scheme: x::FontSchemeValues,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FillRecord {
  pub(crate) color: Option<RgbColor>,
  pub(crate) pattern: Option<crate::common::PatternFill>,
  pub(super) gradient: Option<CellGradientFill>,
  pub(super) inherited_pattern_background: Option<x::PatternValues>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CellGradientFill {
  pub(super) stops: Arc<[crate::common::GradientStop<'static>]>,
  pub(super) kind: CellGradientKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CellGradientKind {
  Linear(f64),
  Path(crate::common::RelativeRect),
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BorderRecord {
  pub(crate) left: Option<BorderStyle>,
  pub(crate) right: Option<BorderStyle>,
  pub(crate) top: Option<BorderStyle>,
  pub(crate) bottom: Option<BorderStyle>,
  pub(crate) diagonal: Option<DiagonalBorder>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DiagonalBorder {
  pub(crate) up: bool,
  pub(crate) down: bool,
  pub(crate) style: BorderStyle,
}

impl BorderRecord {
  pub(super) fn on_merged_perimeter(mut self, merged: CellRange, address: CellAddress) -> Self {
    if address.col != merged.start.col {
      self.left = None;
    }
    if address.col != merged.end.col {
      self.right = None;
    }
    if address.row != merged.start.row {
      self.top = None;
    }
    if address.row != merged.end.row {
      self.bottom = None;
    }
    self
  }

  pub(crate) fn sides(self) -> [Option<BorderStyle>; 4] {
    [self.left, self.right, self.top, self.bottom]
  }

  pub(crate) fn set_side(&mut self, side: usize, border: Option<BorderStyle>) {
    match side {
      0 => self.left = border,
      1 => self.right = border,
      2 => self.top = border,
      3 => self.bottom = border,
      _ => unreachable!("cell border side {side}"),
    }
  }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DifferentialFormatRecord {
  pub(crate) font: Option<FontRecord>,
  pub(crate) fill: Option<FillRecord>,
  pub(crate) border: Option<BorderRecord>,
  pub(crate) vertical_border: Option<BorderStyle>,
  pub(crate) horizontal_border: Option<BorderStyle>,
  pub(super) border_side_present: [bool; 6],
  pub(crate) alignment: Option<AlignmentRecord>,
  pub(crate) number_format: Option<NumberFormatRecord>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TableStyleRecord {
  pub(crate) name: String,
  pub(crate) elements: Vec<TableStyleElementRecord>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TableStyleElementRecord {
  pub(crate) r#type: x::TableStyleValues,
  pub(crate) size: u32,
  pub(crate) format_id: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AlignmentRecord {
  pub(crate) horizontal: Option<x::HorizontalAlignmentValues>,
  pub(crate) vertical: Option<x::VerticalAlignmentValues>,
  pub(crate) text_rotation: Option<u32>,
  pub(crate) wrap_text: bool,
  pub(crate) indent: Option<u32>,
  pub(crate) relative_indent: Option<i32>,
  pub(crate) justify_last_line: bool,
  pub(crate) shrink_to_fit: bool,
  pub(crate) reading_order: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct IconSetPrintMetrics {
  pub(crate) width_pt: f32,
  pub(crate) height_pt: f32,
  pub(crate) leading_inset_pt: f32,
  pub(crate) bottom_inset_pt: f32,
  pub(crate) expanded: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct OrderedF64(u64);

impl OrderedF64 {
  pub(super) fn new(value: f64) -> Self {
    Self(value.to_bits())
  }

  pub(crate) fn get(self) -> f64 {
    f64::from_bits(self.0)
  }
}

impl StylesCatalog {
  pub(crate) fn has_explicit_ui_language(&self) -> bool {
    self.locales.ui_language().is_some()
  }

  pub(crate) fn output_ui_language(&self) -> &str {
    self.locales.ui_language_or_default()
  }

  pub(crate) fn auxiliary_line_break_font(&self) -> Option<&'static str> {
    self.locales.excel_auxiliary_line_break_font()
  }

  pub(crate) fn output_format_locale(&self) -> Option<&str> {
    self.locales.format_locale()
  }

  pub(crate) fn theme_color(&self, index: u32, tint: f64) -> Option<RgbColor> {
    let base = self.theme_colors.get(index)?;
    if tint == 0.0 {
      return Some(base);
    }
    Some(rgb_from_resolved(apply_excel_tint(
      ResolvedColor::new(base.r, base.g, base.b),
      tint,
    )))
  }

  pub(crate) fn spreadsheet_color(&self, color: &x::Color) -> Option<RgbColor> {
    color_from_color(color, &self.indexed_colors, &self.theme_colors)
  }

  pub(crate) fn number_format_color(&self, marker: &str) -> Option<RgbColor> {
    number_format_color(marker, &self.indexed_colors)
  }

  pub(crate) fn theme_fill_style(&self, index: u32) -> Option<&FillProperties> {
    self.theme_format.as_ref()?.get_fill_style(index)
  }

  pub(crate) fn theme_line_style(&self, index: u32) -> Option<&LineProperties> {
    self.theme_format.as_ref()?.get_line_style(index)
  }

  pub(crate) fn theme_effect_style(&self, index: u32) -> Option<&EffectProperties> {
    self.theme_format.as_ref()?.get_effect_style(index)
  }

  pub(crate) fn theme_effect_style_source(&self, index: u32) -> Option<&a::EffectStyle> {
    self.theme_format.as_ref()?.get_effect_style_source(index)
  }

  pub(super) fn application_defaults(locales: &OfficeLocaleContext) -> Self {
    let chinese = locales
      .default_document_resource_locale()
      .is_simplified_chinese();
    let implicit_minor_theme = chinese.then_some(ImplicitMinorTheme::ApplicationDefault);
    // For delimited text and SpreadsheetML without an explicit Normal
    // size, Excel takes the size from its UI and the face from the
    // document language. Both feed the initial row and column grid.
    let size = match locales.resource_locale() {
      OfficeResourceLocale::TraditionalChinese => 12.0,
      _ => 11.0,
    };
    let font = FontRecord {
      name: Some(Arc::from("Aptos Narrow")),
      size_pt: Some(OrderedF64::new(size)),
      scheme: x::FontSchemeValues::Minor,
      ..Default::default()
    };
    let alignment = AlignmentRecord {
      vertical: Some(x::VerticalAlignmentValues::Center),
      ..Default::default()
    };
    let normal = CellFormatRecord {
      font_id: Some(0),
      apply_font: true,
      alignment: Some(alignment),
      apply_alignment: true,
      has_alignment: true,
      ..Default::default()
    };
    let wrapped = CellFormatRecord {
      alignment: Some(AlignmentRecord {
        wrap_text: true,
        ..alignment
      }),
      ..normal.clone()
    };
    Self {
      implicit_minor_theme,
      theme_minor_east_asian: implicit_minor_theme.map(|theme| Arc::from(theme.font_family())),
      theme_colors: ThemeColorPalette::office_default(),
      font_records: vec![font],
      cell_xfs: vec![normal, wrapped],
      builtin_number_formats: builtin_number_format_codes(locales),
      locales: locales.clone(),
      ..Self::default()
    }
  }

  pub(crate) fn from_workbook_part(
    package: &SpreadsheetDocument,
    workbook_part: &WorkbookPart,
    locales: &OfficeLocaleContext,
  ) -> Result<Self> {
    let (theme_fonts, theme_format, theme_colors) =
      if let Some(theme_part) = workbook_part.theme_part(package) {
        let theme = theme_part.root_element(package)?;
        (
          Some(ThemeFontScheme::from_dml(&theme.theme_elements.font_scheme)),
          Some(ThemeFormatScheme::from_dml(
            &theme.theme_elements.format_scheme,
          )),
          ThemeColorPalette::from_dml(&theme.theme_elements.color_scheme),
        )
      } else {
        (None, None, ThemeColorPalette::office_default())
      };
    let implicit_minor_theme = if theme_fonts.is_none()
      && locales
        .default_document_resource_locale()
        .is_simplified_chinese()
    {
      let workbook = workbook_part.root_element(package)?;
      let version = workbook
        .workbook_properties
        .as_ref()
        .and_then(|properties| properties.default_theme_version);
      // MS-OI29500 §2.1.585 gives an omitted defaultThemeVersion value of 0.
      Some(ImplicitMinorTheme::from_version(version))
    } else {
      None
    };
    let implicit_minor_font = implicit_minor_theme.map(|theme| Arc::from(theme.font_family()));
    let Some(styles_part) = workbook_part.workbook_styles_part(package) else {
      return Ok(Self {
        theme_fonts,
        theme_format,
        theme_colors,
        implicit_minor_theme,
        theme_minor_east_asian: implicit_minor_font,
        builtin_number_formats: builtin_number_format_codes(locales),
        locales: locales.clone(),
        ..Self::default()
      });
    };

    let stylesheet = styles_part.root_element(package)?;
    let mut catalog =
      Self::from_stylesheet(stylesheet, theme_fonts.as_ref(), theme_colors, locales);
    catalog.theme_format = theme_format;
    catalog.implicit_minor_theme = implicit_minor_theme;
    catalog.theme_minor_east_asian = catalog.theme_minor_east_asian.or(implicit_minor_font);
    Ok(catalog)
  }

  fn from_stylesheet(
    stylesheet: &x::Stylesheet,
    theme_fonts: Option<&ThemeFontScheme>,
    theme_colors: ThemeColorPalette,
    locales: &OfficeLocaleContext,
  ) -> Self {
    let document_language = locales.default_document_language();
    let indexed_colors = stylesheet
      .colors
      .as_ref()
      .and_then(|colors| colors.indexed_colors.as_ref())
      .map(|colors| {
        colors
          .rgb_color
          .iter()
          .filter_map(|color| color_from_ooxml(color.rgb.as_deref()))
          .collect::<Vec<_>>()
      })
      .unwrap_or_default();
    let normal_style = stylesheet
      .cell_styles
      .as_ref()
      .and_then(|styles| {
        styles
          .cell_style
          .iter()
          .find(|style| style.builtin_id == Some(0))
      })
      .map_or(0, |style| style.format_id);
    let normal_format = stylesheet
      .cell_style_formats
      .as_ref()
      .and_then(|formats| formats.cell_format.get(normal_style as usize));
    Self {
      normal_font_id: normal_format.and_then(|format| format.font_id).unwrap_or(0),
      normal_fill_id: normal_format.and_then(|format| format.fill_id).unwrap_or(0),
      date_system: ooxmlsdk_formula::DateSystem::Date1900,
      custom_number_formats: stylesheet
        .numbering_formats
        .as_ref()
        .map(|formats| {
          formats
            .numbering_format
            .iter()
            .map(|format| {
              let code = effective_number_format_code(format);
              // Excel loads an explicitly empty registration as General,
              // even when it replaces a non-General built-in ID.
              NumberFormatRecord {
                id: format.number_format_id,
                code: if code.is_empty() { "General" } else { code }.to_owned(),
              }
            })
            .collect()
        })
        .unwrap_or_default(),
      style_xfs: stylesheet
        .cell_style_formats
        .as_ref()
        .map(|formats| {
          formats
            .cell_format
            .iter()
            .map(|format| CellFormatRecord::from_cell_format(format, true))
            .collect()
        })
        .unwrap_or_default(),
      cell_xfs: stylesheet
        .cell_formats
        .as_ref()
        .map(|formats| {
          formats
            .xml_children
            .iter()
            .filter_map(|child| match child {
              x::CellFormatsChoice::CellFormat(format) => Some(format.as_ref()),
              x::CellFormatsChoice::AlternateContent(_) => None,
            })
            .map(|format| CellFormatRecord::from_cell_format(format, false))
            .collect()
        })
        .unwrap_or_default(),
      font_records: stylesheet
        .fonts
        .as_ref()
        .map(|fonts| {
          fonts
            .xml_children
            .iter()
            .filter_map(|child| match child {
              x::FontsChoice::Font(font) => Some(font),
              x::FontsChoice::AlternateContent(_) => None,
            })
            .map(|font| FontRecord::from_font_with_colors(font, &indexed_colors, &theme_colors))
            .collect()
        })
        .unwrap_or_default(),
      fill_records: stylesheet
        .fills
        .as_ref()
        .map(|fills| {
          fills
            .xml_children
            .iter()
            .filter_map(|child| match child {
              x::FillsChoice::Fill(fill) => Some(fill.as_ref()),
              x::FillsChoice::AlternateContent(_) => None,
            })
            .map(|fill| FillRecord::from_fill_with_colors(fill, &indexed_colors, &theme_colors))
            .collect()
        })
        .unwrap_or_default(),
      border_records: stylesheet
        .borders
        .as_ref()
        .map(|borders| {
          borders
            .border
            .iter()
            .map(|border| {
              BorderRecord::from_border_with_colors(border, &indexed_colors, &theme_colors)
            })
            .collect()
        })
        .unwrap_or_default(),
      differential_format_records: stylesheet
        .differential_formats
        .as_ref()
        .map(|formats| {
          formats
            .xml_children
            .iter()
            .filter_map(|child| match child {
              x::DifferentialFormatsChoice::DifferentialFormat(format) => Some(format.as_ref()),
              x::DifferentialFormatsChoice::AlternateContent(_) => None,
            })
            .map(|format| {
              DifferentialFormatRecord::from_differential_format_with_colors(
                format,
                &indexed_colors,
                &theme_colors,
              )
            })
            .collect()
        })
        .unwrap_or_default(),
      table_style_records: stylesheet
        .table_styles
        .as_ref()
        .map(|styles| {
          styles
            .table_style
            .iter()
            .map(|style| TableStyleRecord {
              name: style.name.clone(),
              elements: style
                .table_style_element
                .iter()
                .map(|element| TableStyleElementRecord {
                  r#type: element.r#type,
                  size: element.size.unwrap_or(1).max(1),
                  format_id: element.format_id,
                })
                .collect(),
            })
            .collect()
        })
        .unwrap_or_default(),
      theme_fonts: theme_fonts.cloned(),
      theme_format: None,
      theme_major_east_asian: theme_fonts
        .and_then(|fonts| fonts.resolve_font_for_language("+mj-ea", document_language))
        .map(Arc::from),
      theme_minor_east_asian: theme_fonts
        .and_then(|fonts| fonts.resolve_font_for_language("+mn-ea", document_language))
        .map(Arc::from),
      implicit_minor_theme: None,
      modern_excel_stylesheet_extensions: stylesheet
        .stylesheet_extension_list
        .as_ref()
        .is_some_and(|extensions| {
          extensions.stylesheet_extension.iter().any(|extension| {
            matches!(
              extension.stylesheet_extension_choice.as_ref(),
              Some(
                x::StylesheetExtensionChoice::X14DifferentialFormats(_)
                  | x::StylesheetExtensionChoice::SlicerStyles(_)
                  | x::StylesheetExtensionChoice::X15DifferentialFormats(_)
                  | x::StylesheetExtensionChoice::TimelineStyles(_)
              )
            )
          })
        }),
      theme_colors,
      indexed_colors,
      builtin_number_formats: builtin_number_format_codes(locales),
      locales: locales.clone(),
    }
  }

  pub(crate) fn number_format_code(&self, id: u32) -> Option<&str> {
    if let Some(format) = self
      .custom_number_formats
      .iter()
      .find(|format| format.id == id)
    {
      return Some(format.code.as_str());
    }
    match id {
      // maps OOXML numFmtId 0 to NUMBER_STANDARD (General).
      0 => Some("General"),
      1 => Some("0"),
      2 => Some("0.00"),
      3 => Some("#,##0"),
      4 => Some("#,##0.00"),
      9 => Some("0%"),
      10 => Some("0.00%"),
      11 => Some("0.00E+00"),
      12 => Some("# ?/?"),
      13 => Some("# ??/??"),
      // Excel built-in date formats are locale-dependent. Calc maps id 14 to
      // NF_DATE_SYS_DDMMYYYY and resolves it through the active locale-data
      // table instead of treating the OOXML English table as universal.
      14 => Some(self.builtin_number_formats.short_date.as_ref()),
      // ECMA-376 Part 1 §18.8.30 lists ids 15–17 in the all-languages
      // table. Unlike the system short-date ids 14 and 22, their English
      // month-name vocabulary is package-stable. Carry that ownership as the
      // standard SpreadsheetML LCID marker so the generic formatter can still
      // honor a different locale embedded in a custom format. Office's zh-CN
      // fixed output for tdf134118.xlsx (id 16) and
      // 50755_workday_formula_example.xlsx (id 15) is the counterexample to
      // applying the host format locale to every built-in date code.
      15 => Some("[$-0409]d-mmm-yy"),
      16 => Some("[$-0409]d-mmm"),
      17 => Some("[$-0409]mmm-yy"),
      18 => Some("h:mm AM/PM"),
      19 => Some("h:mm:ss AM/PM"),
      20 => Some("h:mm"),
      21 => Some("h:mm:ss"),
      22 => Some(self.builtin_number_formats.short_date_time.as_ref()),
      // Excel's grouped negative formats use the system number convention.
      // The zh-CN variants also omit the positive section's padding.
      37..=40 => {
        let codes = if self.locales.format_locale() == Some("zh-CN") {
          [
            "#,##0;-#,##0",
            "#,##0;[Red]-#,##0",
            "#,##0.00;-#,##0.00",
            "#,##0.00;[Red]-#,##0.00",
          ]
        } else {
          [
            "#,##0 ;(#,##0)",
            "#,##0 ;[Red](#,##0)",
            "#,##0.00;(#,##0.00)",
            "#,##0.00;[Red](#,##0.00)",
          ]
        };
        Some(codes[(id - 37) as usize])
      }
      // maps OOXML builtin ids 41..44 to accounting formats without a
      // currency symbol in the default OOXML table.
      41 => Some("_-* #,##0_-;-* #,##0_-;_-* \"-\"_-;_-@_-"),
      42 => Some("_-* #,##0_-;-* #,##0_-;_-* \"-\"_-;_-@_-"),
      43 => Some("_-* #,##0.00_-;-* #,##0.00_-;_-* \"-\"??_-;_-@_-"),
      44 => Some("_-* #,##0.00_-;-* #,##0.00_-;_-* \"-\"??_-;_-@_-"),
      45 => Some("mm:ss"),
      46 => Some("[h]:mm:ss"),
      // MS-OI29500 18.8.30(a): Excel includes the time separator here.
      47 => Some("mm:ss.0"),
      48 => Some("##0.0E+0"),
      49 => Some("@"),
      // Excel localizes both blocks of East Asian built-ins using the
      // format locale, independently of the workbook's font charset.
      _ if self.locales.format_locale() == Some("zh-CN") => match id {
        27 | 36 | 50 | 52 | 57 => Some(r#"yyyy"年"m"月""#),
        28 | 29 | 51 | 53 | 54 | 58 => Some(r#"m"月"d"日""#),
        30 => Some("m/d/yy"),
        31 => Some(r#"yyyy"年"m"月"d"日""#),
        32 => Some(r#"h"时"mm"分""#),
        33 => Some(r#"h"时"mm"分"ss"秒""#),
        34 | 55 => Some(r#"上午/下午h"时"mm"分""#),
        35 | 56 => Some(r#"上午/下午h"时"mm"分"ss"秒""#),
        _ => None,
      },
      _ => None,
    }
  }

  pub(crate) fn number_format_code_for_cell(&self, style_index: Option<u32>) -> Option<&str> {
    self
      .effective_cell_format(style_index)?
      .number_format_id
      .and_then(|id| self.number_format_code(id))
  }

  pub(crate) fn resolve_drawingml_theme_font<'a>(&'a self, typeface: &'a str) -> &'a str {
    self.resolve_drawingml_theme_font_for_language(typeface, None)
  }

  pub(crate) fn resolve_drawingml_theme_font_for_language<'a>(
    &'a self,
    typeface: &'a str,
    language: Option<&str>,
  ) -> &'a str {
    let language = language.or(self.locales.default_document_language());
    self
      .theme_fonts
      .as_ref()
      .and_then(|fonts| fonts.resolve_font_for_language(typeface, language))
      .unwrap_or(typeface)
  }

  pub(crate) fn drawingml_minor_east_asian_font_for_language(
    &self,
    language: Option<&str>,
  ) -> Option<&str> {
    let language = language.or(self.locales.default_document_language());
    self
      .theme_fonts
      .as_ref()
      .and_then(|fonts| fonts.resolve_font_for_language("+mn-ea", language))
      .or(self.theme_minor_east_asian.as_deref())
  }

  pub(crate) fn header_footer_theme_font(&self, heading: bool) -> Option<&str> {
    let fonts = self.theme_fonts.as_ref()?;
    let language = self.locales.default_document_language();
    let (east_asian, latin) = if heading {
      ("+mj-ea", "+mj-lt")
    } else {
      ("+mn-ea", "+mn-lt")
    };
    // Excel's header/footer `&"+"` and `&"-"` controls select the
    // current theme's heading and body fonts. In a Chinese document Office
    // uses a matching East Asian face even for Latin header text. Without
    // that face, the placeholder keeps the active footer font.
    fonts
      .resolve_font_for_language(east_asian, language)
      .or_else(|| {
        (!self.locales.default_document_resource_locale().is_chinese())
          .then(|| fonts.resolve_font(latin))
          .flatten()
      })
  }

  pub(super) fn header_footer_default_text_style(&self) -> TextStyle {
    let mut style = self.default_font_text_style();
    // Native exports link missing Han glyphs through SimSun when the
    // authoring language is Simplified Chinese. Covered glyphs still use
    // the Normal font or the explicit header/footer font.
    style.simsun_han_glyph_fallback = self
      .locales
      .default_document_resource_locale()
      .is_simplified_chinese();
    style
  }

  pub(crate) fn text_style_for_cell(&self, style_index: Option<u32>) -> TextStyle {
    let mut style = self.worksheet_text_style_base();
    if let Some(font) = self.cell_font_override(style_index) {
      self.apply_cell_font_record(font, &mut style);
    }
    style
  }

  pub(super) fn indexed_text_style(&self, font_id: Option<u32>) -> TextStyle {
    let mut style = self.worksheet_text_style_base();
    if let Some(font) = self
      .font_records
      .get(font_id.unwrap_or(self.normal_font_id) as usize)
      .or_else(|| self.font_records.get(self.normal_font_id as usize))
    {
      self.apply_cell_font_record(font, &mut style);
    }
    style
  }

  fn worksheet_text_style_base(&self) -> TextStyle {
    let mut style = self.default_font_text_style();
    style.spreadsheet_literal_soft_hyphen = true;
    style.spreadsheet_kana_glyph_fallback = self
      .locales
      .default_document_resource_locale()
      .is_simplified_chinese();
    style
  }

  fn apply_cell_font_record(&self, font: &FontRecord, style: &mut TextStyle) {
    // A cell XF font is a complete font record. Clear any escapement inherited
    // from the Normal font before applying its size, then apply this font's
    // authored alignment (whose omitted state is baseline).
    super::text::apply_vertical_text_alignment(style, x::VerticalAlignmentRunValues::Baseline);
    self.apply_font_family(font, style);
    if let Some(size_pt) = font.size_pt {
      style.font_size_pt = size_pt.get() as f32;
    }
    if let Some(color) = font.color {
      style.color = color;
    }
    style.bold = font.bold.unwrap_or(false);
    style.spreadsheet_semibold = font.binary_semibold;
    style.italic = font.italic.unwrap_or(false);
    super::text::apply_underline(style, font.underline);
    style.strikethrough = font.strikethrough.unwrap_or(false);
    super::text::apply_vertical_text_alignment(
      style,
      font
        .vertical_alignment
        .unwrap_or(x::VerticalAlignmentRunValues::Baseline),
    );
  }

  fn cell_font_override(&self, style_index: Option<u32>) -> Option<&FontRecord> {
    self
      .effective_cell_format(style_index)
      .filter(|format| format.apply_font)
      .and_then(|format| format.font_id)
      .and_then(|id| self.font_records.get(id as usize))
  }

  pub(super) fn cell_overrides_east_asian_font(&self, style_index: Option<u32>) -> bool {
    self.cell_font_override(style_index).is_some_and(|font| {
      font.name.is_some()
        && !matches!(font.charset, Some(128..=130 | 134 | 136))
        && self.theme_east_asian_font(font.scheme).is_none()
    })
  }

  pub(crate) fn font_charset_for_cell(&self, style_index: Option<u32>) -> Option<i32> {
    self
      .cell_font_override(style_index)
      .or_else(|| self.font_records.first())
      .and_then(|font| font.charset)
  }

  pub(crate) fn table_font_color_for_cell(&self, style_index: Option<u32>) -> Option<RgbColor> {
    let format = self.cell_xfs.get(style_index.unwrap_or(0) as usize)?;
    let normal = self.font_records.get(self.normal_font_id as usize)?;
    let parent = format
      .style_xf_id
      .and_then(|id| self.style_xfs.get(id as usize))
      .and_then(|xf| xf.font_id)
      .and_then(|id| self.font_records.get(id as usize))
      .unwrap_or(normal);
    let cell = format
      .font_id
      .and_then(|id| self.font_records.get(id as usize))
      .unwrap_or(parent);
    // Excel allows the table color through when both the cell and its named
    // style retain Normal's color. The XF applyFont flag does not select it.
    (cell.color_source != normal.color_source || parent.color_source != normal.color_source)
      .then(|| cell.color.unwrap_or_default())
  }

  pub(crate) fn direct_nondefault_font_color_for_cell(
    &self,
    style_index: Option<u32>,
  ) -> Option<RgbColor> {
    let format = self.cell_xfs.get(style_index? as usize)?;
    if !format.apply_font {
      return None;
    }
    let color = format
      .font_id
      .and_then(|id| self.font_records.get(id as usize))
      .and_then(|font| font.color)?;
    // LibreOffice ScPatternAttr::lcl_populateresult gives a non-default
    // direct cell font value precedence over table formatting. Black is the
    // font-color default for table styles, so it deliberately falls through
    // and lets the table style supply its region color.
    (color != RgbColor { r: 0, g: 0, b: 0 }).then_some(color)
  }

  pub(crate) fn default_font_text_style(&self) -> TextStyle {
    let mut style = TextStyle::default();
    if let Some(font) = self.font_records.first() {
      self.apply_cell_font_record(font, &mut style);
    }
    if let Some(font_family) = self.implicit_family_for_unnamed_normal_font() {
      style.font_family = Some(Arc::clone(font_family));
      style.east_asia_font_family = Some(Arc::clone(font_family));
    }
    style
  }

  pub(crate) fn default_chart_text_style(&self) -> TextStyle {
    TextStyle {
      font_family: Some(Arc::from(
        self
          .theme_fonts
          .as_ref()
          .and_then(|fonts| fonts.minor_latin.as_deref())
          // A chart without theme1.xml still uses the current Office
          // application theme. Microsoft 365 fixed output resolves that chart
          // default independently from the worksheet Normal style.
          .unwrap_or("Aptos Narrow"),
      )),
      east_asia_font_family: self.theme_minor_east_asian.clone(),
      // DrawingML's latin/eastAsian/complex-script faces are font slots just
      // like WordprocessingML rFonts. In particular, ASCII digits following
      // Han text remain on the latin face.
      wordprocessingml_font_slots: true,
      spreadsheet_chart_east_asia_glyph_fallback: true,
      // Legacy c:chart without a related ChartStyle part inherits plain tx1.
      // A related Office 2013+ ChartStyle supplies its own transformed font
      // reference and is layered by the drawing chart lowerer.
      color: RgbColor::default(),
      ..TextStyle::default()
    }
  }

  pub(crate) fn default_drawing_text_style(&self) -> TextStyle {
    // ECMA-376 Part 1 §20.1.4.1.26: an omitted DrawingML latin face inherits
    // the theme minor font. Spreadsheet shapes use the workbook theme rather
    // than the worksheet cell-XF font; Office's pre-Aptos built-in theme is
    // Calibri when the package has no theme part.
    TextStyle {
      font_family: Some(Arc::from(
        self
          .theme_fonts
          .as_ref()
          .and_then(|fonts| fonts.minor_latin.as_deref())
          .unwrap_or("Calibri"),
      )),
      east_asia_font_family: self.theme_minor_east_asian.clone(),
      wordprocessingml_font_slots: true,
      // Office leaves kerning disabled until DrawingML supplies a threshold
      // in the run or its inherited properties (MS-OI29500 §21.1.2.3.9).
      kerning_minimum_size_pt: Some(f32::INFINITY),
      // Excel realizes worksheet DrawingML text through the same Windows
      // font metrics contract as PowerPoint shape text. The distinction is
      // visible at large sizes: the 60pt character-spacing controls retain
      // the Windows ascent inside their top-anchored line box.
      use_windows_font_metrics: true,
      ..TextStyle::default()
    }
  }

  pub(crate) fn document_font_text_style_for_column_width(&self) -> Option<TextStyle> {
    let mut style = TextStyle::default();
    let font = self.font_records.first()?;
    if let Some(font_family) = self.implicit_family_for_unnamed_normal_font() {
      style.font_family = Some(Arc::clone(font_family));
    } else if self.implicit_minor_theme == Some(ImplicitMinorTheme::ApplicationDefault) {
      if let Some(name) = &font.name {
        style.font_family = Some(Arc::clone(name));
      }
    } else {
      self.apply_font_family(font, &mut style);
    }
    if let Some(size_pt) = font.size_pt {
      style.font_size_pt = size_pt.get() as f32;
    }
    if let Some(color) = font.color {
      style.color = color;
    }
    style.bold = font.bold.unwrap_or(false);
    style.italic = font.italic.unwrap_or(false);
    super::text::apply_underline(&mut style, font.underline);
    style.strikethrough = font.strikethrough.unwrap_or(false);
    Some(style)
  }

  pub(crate) fn alignment_for_cell(&self, style_index: Option<u32>) -> Option<AlignmentRecord> {
    let format = self.effective_cell_format(style_index)?;
    if !format.apply_alignment {
      return None;
    }
    format.alignment
  }

  pub(super) fn text_alignment_for_cell(
    &self,
    style_index: Option<u32>,
    show_phonetics: bool,
  ) -> Option<AlignmentRecord> {
    self.alignment_for_cell(style_index).map(|mut alignment| {
      if show_phonetics {
        // Excel lays out the reading and base together as a bottom-aligned
        // edit line even when the cell specifies Wrap Text or top alignment.
        alignment.wrap_text = false;
        alignment.vertical = Some(x::VerticalAlignmentValues::Bottom);
      }
      alignment
    })
  }

  pub(super) fn differential_fill_record(&self, format_id: u32) -> Option<&FillRecord> {
    self
      .differential_format_records
      .get(format_id as usize)
      .and_then(|format| format.fill.as_ref())
  }

  pub(crate) fn differential_fill(&self, format_id: u32) -> Option<FillRecord> {
    self
      .differential_fill_record(format_id)
      .filter(|fill| fill.color.is_some() || fill.pattern.is_some())
      .cloned()
  }

  pub(crate) fn table_style(&self, name: &str) -> Option<&TableStyleRecord> {
    self
      .table_style_records
      .iter()
      .find(|style| style.name == name)
  }

  pub(crate) fn differential_number_format_code(&self, format_id: u32) -> Option<&str> {
    self
      .differential_format_records
      .get(format_id as usize)
      .and_then(|format| format.number_format.as_ref())
      .map(|format| format.code.as_str())
  }

  pub(crate) fn apply_differential_text_style(&self, format_id: u32, style: &mut TextStyle) {
    let Some(font) = self
      .differential_format_records
      .get(format_id as usize)
      .and_then(|format| format.font.as_ref())
    else {
      return;
    };
    if font.vertical_alignment.is_some() {
      // Unlike a normal font record, DXF is sparse. Reset first only when the
      // DXF explicitly owns vertical alignment so a following size is applied
      // to the unescaped font.
      super::text::apply_vertical_text_alignment(style, x::VerticalAlignmentRunValues::Baseline);
    }
    self.apply_font_family(font, style);
    if let Some(size_pt) = font.size_pt {
      style.font_size_pt = size_pt.get() as f32;
    }
    if let Some(color) = font.color {
      style.color = color;
    }
    if let Some(value) = font.bold {
      style.bold = value;
      style.spreadsheet_semibold = font.binary_semibold;
    }
    if let Some(value) = font.italic {
      style.italic = value;
    }
    if font.underline.is_some() {
      super::text::apply_underline(style, font.underline);
    }
    if let Some(value) = font.strikethrough {
      style.strikethrough = value;
    }
    if let Some(vertical_alignment) = font.vertical_alignment {
      super::text::apply_vertical_text_alignment(style, vertical_alignment);
    }
  }

  pub(crate) fn differential_has_font(&self, format_id: u32) -> bool {
    self
      .differential_format_records
      .get(format_id as usize)
      .is_some_and(|format| format.font.is_some())
  }

  pub(crate) fn differential_borders(&self, format_id: u32) -> Option<BorderRecord> {
    self
      .differential_format_records
      .get(format_id as usize)
      .and_then(|format| format.border)
  }

  pub(crate) fn differential_inner_borders(
    &self,
    format_id: u32,
  ) -> (Option<BorderStyle>, Option<BorderStyle>) {
    self
      .differential_format_records
      .get(format_id as usize)
      .map_or((None, None), |format| {
        (format.vertical_border, format.horizontal_border)
      })
  }

  pub(super) fn differential_border_edits(
    &self,
    format_id: u32,
  ) -> Option<[Option<Option<BorderStyle>>; 6]> {
    let format = self.differential_format_records.get(format_id as usize)?;
    let [left, right, top, bottom] = format.border.unwrap_or_default().sides();
    let borders = [
      left,
      right,
      top,
      bottom,
      format.vertical_border,
      format.horizontal_border,
    ];
    // A present empty side clears an earlier region. An omitted side
    // leaves that region's edge in place.
    Some(std::array::from_fn(|side| {
      (format.border_side_present[side] || borders[side].is_some()).then_some(borders[side])
    }))
  }

  pub(crate) fn differential_alignment(&self, format_id: u32) -> Option<AlignmentRecord> {
    self
      .differential_format_records
      .get(format_id as usize)
      .and_then(|format| format.alignment)
  }

  pub(crate) fn borders_for_cell(&self, style_index: Option<u32>) -> BorderRecord {
    let Some(format) = self.effective_cell_format(style_index) else {
      return BorderRecord::default();
    };
    if !format.apply_border {
      return BorderRecord::default();
    }
    format
      .border_id
      .and_then(|id| self.border_records.get(id as usize).copied())
      .unwrap_or_default()
  }

  pub(crate) fn fill_for_cell(&self, style_index: Option<u32>) -> FillRecord {
    let Some(format) = self.effective_cell_format(style_index) else {
      return FillRecord::default();
    };
    if !format.apply_fill {
      return FillRecord::default();
    }
    format
      .fill_id
      .and_then(|id| self.fill_records.get(id as usize).cloned())
      .unwrap_or_default()
  }

  pub(crate) fn cell_has_visible_paint(&self, style_index: Option<u32>) -> bool {
    let borders = self.borders_for_cell(style_index);
    let fill = self.fill_for_cell(style_index);
    borders.left.is_some()
      || borders.right.is_some()
      || borders.top.is_some()
      || borders.bottom.is_some()
      || fill.color.is_some()
      || fill.pattern.is_some()
  }

  pub(super) fn cell_fill_overrides_table(&self, style_index: Option<u32>) -> bool {
    self
      .effective_cell_format(style_index)
      .is_some_and(|format| {
        format.apply_fill
          && format
            .fill_id
            .is_some_and(|id| id != self.normal_fill_id && (id as usize) < self.fill_records.len())
      })
  }

  pub(crate) fn direct_cell_format_differs_from_parent(&self, style_index: u32) -> bool {
    let Some(format) = self.cell_xfs.get(style_index as usize) else {
      return false;
    };
    let parent = format
      .style_xf_id
      .and_then(|id| self.style_xfs.get(id as usize));
    let Some(effective) = self.effective_cell_format(Some(style_index)) else {
      return false;
    };
    let normalized_id = |id: Option<u32>| id.unwrap_or(0);
    let parent_number_format = parent.and_then(|format| format.number_format_id);
    let parent_font = parent.and_then(|format| format.font_id);
    let parent_fill = parent.and_then(|format| format.fill_id);
    let parent_border = parent.and_then(|format| format.border_id);
    let parent_alignment = parent
      .and_then(|format| format.alignment)
      .unwrap_or_default();

    // ECMA-376 Part 1 section 18.3.1.35 and Microsoft's Dimensions records
    // include directly formatted cells in a worksheet's used extent. Compare
    // the cell XF with its parent style XF property by property: an explicit
    // applyFill="1" with fillId="0" is still default-equivalent, while an
    // authored alignment such as wrapText is a real format delta even though
    // a blank cell paints no ink of its own.
    (effective.apply_number_format
      && normalized_id(format.number_format_id) != normalized_id(parent_number_format))
      || (effective.apply_font && normalized_id(format.font_id) != normalized_id(parent_font))
      || (effective.apply_fill && normalized_id(format.fill_id) != normalized_id(parent_fill))
      || (effective.apply_border && normalized_id(format.border_id) != normalized_id(parent_border))
      || ((effective.apply_alignment || format.has_alignment)
        && format.alignment.unwrap_or_default() != parent_alignment)
  }

  fn effective_cell_format(&self, style_index: Option<u32>) -> Option<CellFormatRecord> {
    // ECMA-376 Part 1 §18.3.1.4: an omitted c@s selects cellXfs entry
    // zero. Keep the optional source attribute at the worksheet boundary so
    // serialized cells remain distinguishable from row/column-inherited
    // virtual cells, but resolve both through Excel's default cell XF here.
    let mut format = self
      .cell_xfs
      .get(style_index.unwrap_or(0) as usize)?
      .clone();
    let Some(style_xf) = format
      .style_xf_id
      .and_then(|id| self.style_xfs.get(id as usize))
    else {
      return Some(format);
    };
    // Xf::createPattern enables a cell XF property when it differs from the
    // parent style XF, even if the cell XF apply flag was initially false.
    if !format.apply_font {
      format.apply_font = if format.font_id == style_xf.font_id {
        style_xf.apply_font
      } else {
        !style_xf.apply_font || format.font_id != style_xf.font_id
      }
    }
    if !format.apply_number_format {
      format.apply_number_format = if format.number_format_id == style_xf.number_format_id {
        style_xf.apply_number_format
      } else {
        !style_xf.apply_number_format || format.number_format_id != style_xf.number_format_id
      }
    }
    if !format.apply_border {
      format.apply_border = !style_xf.apply_border || format.border_id != style_xf.border_id;
    }
    if !format.apply_fill {
      format.apply_fill = !style_xf.apply_fill || format.fill_id != style_xf.fill_id;
    }
    Some(format)
  }

  fn theme_east_asian_font(&self, scheme: x::FontSchemeValues) -> Option<Arc<str>> {
    match scheme {
      x::FontSchemeValues::Major => self.theme_major_east_asian.clone(),
      x::FontSchemeValues::Minor => self.theme_minor_east_asian.clone(),
      x::FontSchemeValues::None => None,
    }
  }

  fn apply_font_family(&self, font: &FontRecord, style: &mut TextStyle) {
    style.font_charset = (font.charset == Some(255)).then_some(ooxmlsdk_fonts::FontCharset::Oem);
    if let Some(theme_font) = self.theme_east_asian_font(font.scheme) {
      // SpreadsheetML stores Calibri/Aptos alongside the major/minor scheme.
      // Office's CJK output resolves the complete cell run through the
      // theme's matching supplemental script font.
      style.font_family = Some(Arc::clone(&theme_font));
      style.east_asia_font_family = Some(theme_font);
      // Excel maps a missing supplemental face through the UI font mapper.
      // The same Hans theme and cell text use SimSun in zh-CN and Arial in
      // fr-CA. An installed supplemental face keeps precedence in both.
      style.fallback_font_family = Some(Arc::from(
        if self.locales.resource_locale().is_simplified_chinese() {
          "SimSun"
        } else {
          "Arial"
        },
      ));
    } else if let Some((latin, east_asia)) = font.binary_substitution {
      style.font_family = Some(latin.into());
      style.east_asia_font_family = Some(east_asia.into());
      style.wordprocessingml_font_slots = true;
    } else if let Some(name) = &font.name {
      // A GDI vertical family still uses the underlying CJK face for
      // horizontal cell text. Preserve the requested spelling for PDF.
      let vertical = vertical_excel_family(name);
      let missing_family_fallback = vertical
        .or_else(|| font.missing_family_fallback(&self.locales))
        .map(Arc::from);
      // These GDI names denote Arial only with the matching character set.
      // Otherwise Excel prints the substitute selected for the supplied
      // charset, even when the font registry recognizes the alias.
      let mismatched_alias =
        arial_alias_charset(name).is_some_and(|charset| font.charset != Some(charset));
      style.font_family = Some(if mismatched_alias {
        missing_family_fallback
          .clone()
          .unwrap_or_else(|| Arc::from("Arial"))
      } else {
        Arc::clone(name)
      });
      style.fallback_font_family = missing_family_fallback.clone();
      // Common digits can share the Han script run in a formatted date.
      // Preserve the Roman substitute for them, then link missing Han
      // glyphs through the document's Simplified Chinese print font.
      let roman = font.is_windows_roman();
      if roman
        && self
          .locales
          .default_document_resource_locale()
          .is_simplified_chinese()
      {
        style.simsun_han_glyph_fallback = true;
      }
      style.east_asia_fallback_font_family = (vertical.is_some()
        || roman
        || matches!(
          (font.family, font.charset),
          (_, Some(128)) | (Some(3), Some(134 | 136))
        ))
      .then_some(missing_family_fallback.clone())
      .flatten();
      // SpreadsheetML has one cell-font face rather than Word's independent
      // script slots. An Arabic charset substitution therefore applies to
      // both the Latin prefix and the complex-script portion of the cell.
      style.complex_fallback_font_family = (font.charset == Some(178))
        .then_some(missing_family_fallback)
        .flatten();
    }
  }

  pub(crate) fn resolve_rich_text_run(&self, run: &mut super::workbook::SharedStringRun) {
    if let Some(color) = &run.color_definition {
      // Rich runs use the same workbook palette/theme as cell fonts. Parsing
      // only rgb loses an explicit indexed or theme color, which must not be
      // confused with an omitted run color's automatic default.
      run.color = self.spreadsheet_color(color);
    }
    let Some(scheme) = run.font_scheme else {
      return;
    };
    let font = FontRecord {
      name: run.font_family.as_deref().map(Arc::from),
      scheme,
      ..FontRecord::default()
    };
    let mut style = TextStyle::default();
    self.apply_font_family(&font, &mut style);
    run.font_family = style.font_family.as_deref().map(str::to_owned);
    run.fallback_font_family = style.fallback_font_family.as_deref().map(str::to_owned);
  }

  pub(crate) fn has_implicit_minor_theme(&self) -> bool {
    self.implicit_minor_theme.is_some()
  }

  fn implicit_family_for_unnamed_normal_font(&self) -> Option<&Arc<str>> {
    // An empty Normal font (or one with only a size or other effects)
    // uses the same application face as an omitted font table. Sparse
    // cell fonts then inherit that face through the Normal style.
    if self.has_implicit_minor_theme()
      && self
        .font_records
        .first()
        .is_none_or(|font| font.name.is_none() && font.scheme == x::FontSchemeValues::None)
    {
      self.theme_minor_east_asian.as_ref()
    } else {
      None
    }
  }

  pub(crate) fn column_width_uses_implicit_minor_theme(&self) -> bool {
    self.has_implicit_minor_theme()
      && (self.font_records.is_empty()
        || self.default_font_uses_theme()
        || self.implicit_family_for_unnamed_normal_font().is_some())
  }

  pub(super) fn normal_style_uses_legacy_implicit_minor_theme(&self) -> bool {
    self.implicit_minor_theme == Some(ImplicitMinorTheme::Office2007)
      && self
        .font_records
        .first()
        .is_some_and(|font| font.scheme == x::FontSchemeValues::Minor)
  }

  pub(crate) fn default_font_uses_theme(&self) -> bool {
    self
      .font_records
      .first()
      .is_some_and(|font| font.scheme != x::FontSchemeValues::default())
  }

  pub(super) fn normal_style_uses_theme_east_asian_font(&self) -> bool {
    self
      .font_records
      .first()
      .is_some_and(|font| self.theme_east_asian_font(font.scheme).is_some())
  }

  pub(crate) fn normal_style_uses_calibri_minor_theme(&self) -> bool {
    let Some(normal_font) = self.font_records.first() else {
      return false;
    };
    normal_font
      .name
      .as_deref()
      .is_some_and(|font| font.eq_ignore_ascii_case("Calibri"))
      && normal_font.scheme == x::FontSchemeValues::Minor
      && self
        .theme_fonts
        .as_ref()
        .and_then(|fonts| fonts.minor_latin.as_deref())
        .is_some_and(|font| font.eq_ignore_ascii_case("Calibri"))
  }

  pub(crate) fn normal_style_uses_calibri_11_minor_theme(&self) -> bool {
    self.normal_style_uses_calibri_minor_theme()
      && self
        .font_records
        .first()
        .and_then(|font| font.size_pt)
        .is_some_and(|size| (size.get() - 11.0).abs() <= f64::EPSILON)
  }

  pub(crate) fn normal_style_resolves_to_calibri_11(&self) -> bool {
    let Some(font) = self.font_records.first() else {
      return false;
    };
    let theme_font = self.theme_east_asian_font(font.scheme);
    theme_font
      .as_deref()
      .or(font.name.as_deref())
      .is_some_and(|name| name.eq_ignore_ascii_case("Calibri"))
      && font
        .size_pt
        .is_some_and(|size| (size.get() - 11.0).abs() <= f64::EPSILON)
  }

  pub(crate) fn normal_style_uses_explicit_calibri_11(&self) -> bool {
    let Some(normal_font) = self.font_records.first() else {
      return false;
    };
    normal_font
      .name
      .as_deref()
      .is_some_and(|font| font.eq_ignore_ascii_case("Calibri"))
      && normal_font
        .size_pt
        .is_some_and(|size| (size.get() - 11.0).abs() <= f64::EPSILON)
      && normal_font.scheme == x::FontSchemeValues::None
  }

  pub(crate) fn has_modern_excel_stylesheet_extensions(&self) -> bool {
    self.modern_excel_stylesheet_extensions
  }

  pub(crate) fn normal_style_uses_explicit_arial_10(&self) -> bool {
    let Some(normal_font) = self.font_records.first() else {
      return false;
    };
    normal_font
      .name
      .as_deref()
      .is_some_and(|font| font.eq_ignore_ascii_case("Arial"))
      && normal_font
        .size_pt
        .is_some_and(|size| (size.get() - 10.0).abs() <= f64::EPSILON)
      && normal_font.scheme == x::FontSchemeValues::None
  }

  pub(crate) fn normal_style_uses_explicit_arial_11(&self) -> bool {
    let Some(normal_font) = self.font_records.first() else {
      return false;
    };
    normal_font
      .name
      .as_deref()
      .is_some_and(|font| font.eq_ignore_ascii_case("Arial"))
      && normal_font
        .size_pt
        .is_some_and(|size| (size.get() - 11.0).abs() <= f64::EPSILON)
      && normal_font.scheme == x::FontSchemeValues::None
  }

  pub(crate) fn normal_style_uses_japanese_gothic_11_minor_theme(&self) -> bool {
    let Some(normal_font) = self.font_records.first() else {
      return false;
    };
    normal_font.name.as_deref().is_some_and(is_ms_pgothic)
      && normal_font
        .size_pt
        .is_some_and(|size| (size.get() - 11.0).abs() <= f64::EPSILON)
      && normal_font.charset == Some(128)
      && normal_font.scheme == x::FontSchemeValues::Minor
  }

  pub(crate) fn fixed_output_alignment_indent_increment_pt(
    &self,
    text_metrics: &mut crate::text_metrics::TextMetrics,
  ) -> f32 {
    let normal_style = self.default_font_text_style();
    // ECMA-376 §18.8.1 owns the three spaces in the Normal font. Native
    // zoom/cell-font/Normal-font controls keep this unscaled reference-device
    // metric: Arial10/20 and TNR10 give8.28/16.56/7.56pt at every sheet zoom.
    text_metrics
      .excel_unrotated_character_advances_pt("   ", &normal_style)
      .map(|advances| advances.iter().sum())
      .unwrap_or_else(|| text_metrics.measure_text("   ", &normal_style))
  }

  pub(crate) fn normal_style_uses_explicit_verdana_10(&self) -> bool {
    let Some(normal_font) = self.font_records.first() else {
      return false;
    };
    normal_font
      .name
      .as_deref()
      .is_some_and(|font| font.eq_ignore_ascii_case("Verdana"))
      && normal_font
        .size_pt
        .is_some_and(|size| (size.get() - 10.0).abs() <= f64::EPSILON)
      && normal_font.scheme == x::FontSchemeValues::None
  }

  pub(crate) fn icon_set_print_metrics(
    &self,
    font_size_pt: f32,
    print_scale: f32,
    expanded: bool,
  ) -> IconSetPrintMetrics {
    let modern_aptos = self
      .theme_fonts
      .as_ref()
      .and_then(|fonts| fonts.minor_latin.as_deref())
      .is_some_and(|font| font.eq_ignore_ascii_case("Aptos Narrow"));
    if modern_aptos {
      // Microsoft 365's Aptos Narrow theme uses the enlarged 24px icon slot
      // observed in tdf162948: 12.48x12.36pt for a 12pt cell font.
      let width_pt = units::quantize_points_to_office_print_grid(font_size_pt * 1.04);
      IconSetPrintMetrics {
        width_pt,
        height_pt: (width_pt - units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI).max(0.0),
        leading_inset_pt: 1.68,
        bottom_inset_pt: 1.0,
        expanded: false,
      }
    } else if expanded {
      // The icon uses the realized cell font plus one scaled point, for
      // both screen-quality and print-quality fixed output.
      let scaled_slot_pt = font_size_pt + print_scale;
      let side_pt = units::quantize_points_to_office_print_grid(scaled_slot_pt);
      IconSetPrintMetrics {
        width_pt: side_pt,
        height_pt: side_pt,
        leading_inset_pt: scaled_slot_pt.floor() * units::POINTS_PER_INCH
          / units::OFFICE_FIXED_OUTPUT_DPI,
        bottom_inset_pt: 0.48 * print_scale,
        expanded: true,
      }
    } else {
      // Legacy Calibri-theme Office output and Calc's ScIconSetInfo both use
      // the effective cell-font height. Office quantizes 11pt to 11.04pt on
      // its 600dpi print grid; complex_icon_set and POI's conditional-format
      // samples also retain the two legacy device insets shown here.
      let side_pt = units::quantize_points_to_office_print_grid(font_size_pt);
      IconSetPrintMetrics {
        width_pt: side_pt,
        height_pt: side_pt,
        leading_inset_pt: 1.44,
        bottom_inset_pt: 1.6,
        expanded: false,
      }
    }
  }
}

pub(super) fn is_ms_pgothic(font: &str) -> bool {
  font.eq_ignore_ascii_case("MS PGothic") || font.eq_ignore_ascii_case("ＭＳ Ｐゴシック")
}

fn builtin_number_format_codes(locales: &OfficeLocaleContext) -> BuiltinNumberFormatCodes {
  let Some(short_date) =
    field_datetime::spreadsheet_builtin_short_date_picture(locales.format_locale())
  else {
    return BuiltinNumberFormatCodes::default();
  };
  BuiltinNumberFormatCodes {
    short_date_time: Arc::from(format!("{short_date} h:mm")),
    short_date: Arc::from(short_date),
  }
}

impl CellFormatRecord {
  fn from_cell_format(format: &x::CellFormat, style_xf: bool) -> Self {
    // Xf::importXf. Office effectively lets explicit xf properties apply by
    // default; cellXf records with xfId are the branch where apply defaults to
    // false unless an id makes the property used.
    let apply_default = style_xf || format.format_id.is_none();
    let number_format_id = format.number_format_id;
    let font_id = format.font_id;
    let fill_id = format.fill_id;
    let border_id = format.border_id;
    Self {
      number_format_id,
      font_id,
      fill_id,
      border_id,
      style_xf_id: format.format_id,
      quote_prefix: format.quote_prefix.is_some_and(|value| value.as_bool()),
      pivot_button: format.pivot_button.is_some_and(|value| value.as_bool()),
      apply_number_format: format.apply_number_format.map_or(
        apply_default || number_format_id.is_some_and(|id| id > 0),
        |value| value.as_bool(),
      ),
      apply_font: format
        .apply_font
        .map_or(apply_default || font_id.is_some_and(|id| id > 0), |value| {
          value.as_bool()
        }),
      apply_fill: format
        .apply_fill
        .map_or(apply_default || fill_id.is_some_and(|id| id > 0), |value| {
          value.as_bool()
        }),
      apply_border: format.apply_border.map_or(
        apply_default || border_id.is_some_and(|id| id > 0),
        |value| value.as_bool(),
      ),
      apply_alignment: format
        .apply_alignment
        .map_or(apply_default, |value| value.as_bool())
        || (!style_xf && format.alignment.is_some()),
      apply_protection: format
        .apply_protection
        .map_or(apply_default, |value| value.as_bool()),
      has_alignment: format.alignment.is_some(),
      alignment: format
        .alignment
        .as_ref()
        .map(AlignmentRecord::from_cell_alignment),
    }
  }
}

pub(super) fn arial_alias_charset(name: &str) -> Option<i32> {
  if name.eq_ignore_ascii_case("Arial Cyr") {
    Some(204)
  } else if name.eq_ignore_ascii_case("Arial Tur") {
    Some(162)
  } else {
    None
  }
}

fn vertical_excel_family(name: &str) -> Option<&'static str> {
  let face = name.strip_prefix('@')?;
  // Windows exposes vertical variants for these families. Prefixing
  // an arbitrary Western font does not select that font in Excel.
  [
    ("SimSun", "宋体"),
    ("NSimSun", "新宋体"),
    ("SimHei", "黑体"),
  ]
  .into_iter()
  .find_map(|(latin, local)| (face.eq_ignore_ascii_case(latin) || face == local).then_some(latin))
}

impl FontRecord {
  fn is_windows_roman(&self) -> bool {
    self.family == Some(1) && matches!(self.charset, Some(0 | 1))
  }

  fn missing_family_fallback(&self, locales: &OfficeLocaleContext) -> Option<&'static str> {
    // GDI maps the Windows bitmap face to Arial when a printer requests
    // outlines. JET can store the raw FF_SWISS byte instead of family 2.
    if self
      .name
      .as_deref()
      .is_some_and(|name| name.eq_ignore_ascii_case("MS Sans Serif"))
    {
      return Some("Arial");
    }
    if self.family == Some(3) {
      // SpreadsheetML family 3 is the Windows modern/fixed family. Excel
      // resolves missing faces through the charset while keeping installed
      // authored faces primary.
      return match self.charset {
        Some(128 | 136) => Some("MS Gothic"),
        Some(134) => Some("NSimSun"),
        Some(0 | 238) => Some("Courier New"),
        _ => None,
      };
    }

    // A missing Roman face resolves to Times New Roman for both
    // ANSI_CHARSET and DEFAULT_CHARSET. Its metrics also drive AutoFit.
    if self.is_windows_roman() {
      return Some("Times New Roman");
    }

    if !matches!(self.family, Some(0 | 2)) {
      return None;
    }

    // Excel's Windows mapper uses SimSun for a missing Swiss or unclassified
    // face with GB2312_CHARSET, or DEFAULT_CHARSET in the zh-CN environment.
    // Keep the authored face first: Arial with the same metadata stays Arial.
    if self.charset == Some(134)
      || (self.charset == Some(1) && locales.format_locale() == Some("zh-CN"))
    {
      return Some("SimSun");
    }
    // Missing ANSI, Turkish, Cyrillic, East European and charset-omitted faces
    // resolve to Arial for both legacy aliases and unknown names.
    if matches!(self.charset, None | Some(0 | 162 | 204 | 238)) {
      return Some("Arial");
    }

    // Office maps a missing Arabic Typesetting face carrying ARABIC_CHARSET
    // to Calibri. Limit this to the complete authored signature: other Arabic
    // faces use their own system-font fallback chains.
    (self.family == Some(2)
      && self.charset == Some(178)
      && self
        .name
        .as_deref()
        .is_some_and(|name| name.eq_ignore_ascii_case("Arabic Typesetting")))
    .then_some("Calibri")
  }

  fn from_font_with_colors(
    font: &x::Font,
    indexed_colors: &[RgbColor],
    theme_colors: &ThemeColorPalette,
  ) -> Self {
    let mut record = Self::default();
    for choice in &font.font_choice {
      match choice {
        x::FontChoice::Bold(value) => {
          record.bold = Some(value.val.is_none_or(|value| value.as_bool()));
        }
        x::FontChoice::Italic(value) => {
          record.italic = Some(value.val.is_none_or(|value| value.as_bool()));
        }
        x::FontChoice::Strike(value) => {
          record.strikethrough = Some(value.val.is_none_or(|value| value.as_bool()));
        }
        x::FontChoice::Underline(value) => {
          record.underline = Some(value.val.unwrap_or_default());
        }
        x::FontChoice::VerticalTextAlignment(value) => {
          record.vertical_alignment = Some(value.val);
        }
        x::FontChoice::FontSize(value) => {
          record.size_pt = Some(OrderedF64::new(value.val));
        }
        x::FontChoice::Color(value) => {
          let source = value
            .theme
            .map(FontColorSource::Theme)
            .or_else(|| color_from_ooxml(value.rgb.as_deref()).map(FontColorSource::Rgb))
            .or_else(|| value.indexed.map(FontColorSource::Indexed));
          record.color_source =
            source.map(|source| (source, OrderedF64::new(value.tint.unwrap_or(0.0))));
          // A present color without RGB, theme or palette source selects
          // automatic text color. This also resets the inherited color in
          // a sparse DXF. Explicit color sources retain their precedence.
          record.color = color_from_color(value, indexed_colors, theme_colors)
            .or_else(|| source.is_none().then_some(RgbColor::default()));
        }
        x::FontChoice::FontName(value) => {
          // The SpreadsheetML fixed-output profile resolves Arial Cyr
          // to the base family. BIFF resolves aliases on workbook load.
          let name = value.val.as_str();
          record.name = Some(Arc::from(if name.eq_ignore_ascii_case("Arial Cyr") {
            "Arial"
          } else {
            name
          }));
        }
        x::FontChoice::FontFamilyNumbering(value) => {
          record.family = Some(value.val);
        }
        x::FontChoice::FontCharSet(value) => {
          record.charset = Some(value.val);
        }
        x::FontChoice::FontScheme(value) => {
          record.scheme = value.val;
        }
        _ => {}
      }
    }
    record
  }
}

impl FillRecord {
  pub(super) fn solid(color: RgbColor) -> Self {
    Self {
      color: Some(color),
      ..Self::default()
    }
  }

  fn from_differential_fill_with_colors(
    fill: &x::Fill,
    indexed_colors: &[RgbColor],
    theme_colors: &ThemeColorPalette,
  ) -> Self {
    // A DXF can specify just a background color, without a pattern attribute.
    // Office renders this as the cell's solid background (POI's conditional
    // formatting multiple-ranges fixture). With an explicit solid pattern,
    // DXF bgColor also owns the solid color, unlike an ordinary cell fill.
    // sc/filter/oox/stylesbuffer.cxx Fill::finalizeImport handles the same
    // distinction; an explicit patternType="none" remains transparent.
    if let Some(x::FillChoice::PatternFill(pattern)) = &fill.fill_choice
      && pattern
        .pattern_type
        .is_none_or(|value| value == x::PatternValues::Solid)
      && let Some(background) = &pattern.background_color
    {
      return Self {
        color: color_from_background_color(background, indexed_colors, theme_colors),
        ..Self::default()
      };
    }
    let mut record = Self::from_fill_with_colors(fill, indexed_colors, theme_colors);
    if let Some(x::FillChoice::PatternFill(pattern)) = &fill.fill_choice
      && record.pattern.is_some()
      && pattern.background_color.is_none()
    {
      // In a sparse DXF the existing cell background remains visible through
      // the pattern. A present automatic color explicitly selects white.
      record.inherited_pattern_background = pattern.pattern_type;
    }
    record
  }

  pub(super) fn with_pattern_background_from(mut self, base: impl FnOnce() -> Self) -> Self {
    if let (Some(kind), Some(pattern)) = (
      self.inherited_pattern_background.take(),
      self.pattern.as_mut(),
    ) {
      let base = base();
      if let Some(color) = base
        .pattern
        .map(|pattern| pattern.background)
        .or_else(|| base.color.map(|color| crate::model::common_rgb(color, 1.0)))
      {
        pattern.background = color;
        let rgb = |color: crate::common::Color| RgbColor {
          r: color.r,
          g: color.g,
          b: color.b,
        };
        self.color = Some(mix_colors(
          rgb(pattern.foreground),
          rgb(pattern.background),
          pattern_alpha(kind),
        ));
      }
    }
    self
  }

  fn from_fill_with_colors(
    fill: &x::Fill,
    indexed_colors: &[RgbColor],
    theme_colors: &ThemeColorPalette,
  ) -> Self {
    let Some(choice) = &fill.fill_choice else {
      return Self::default();
    };
    let fill = match choice {
      x::FillChoice::GradientFill(gradient) => {
        return Self::from_gradient(gradient, indexed_colors, theme_colors);
      }
      x::FillChoice::PatternFill(pattern) => pattern,
    };
    let foreground = fill
      .foreground_color
      .as_ref()
      .and_then(|color| color_from_foreground_color(color, indexed_colors, theme_colors));
    let background = fill
      .background_color
      .as_ref()
      .and_then(|color| color_from_background_color(color, indexed_colors, theme_colors));
    Self::from_pattern(
      fill.pattern_type.unwrap_or_default(),
      foreground,
      background,
    )
  }

  fn from_pattern(
    kind: x::PatternValues,
    foreground: Option<RgbColor>,
    background: Option<RgbColor>,
  ) -> Self {
    let Some(rows) = worksheet_pattern_rows(kind) else {
      return Self {
        color: (kind == x::PatternValues::Solid)
          .then_some(foreground.or(background))
          .flatten(),
        ..Self::default()
      };
    };
    let foreground = foreground.unwrap_or(RgbColor { r: 0, g: 0, b: 0 });
    let background = background.unwrap_or(RgbColor {
      r: 255,
      g: 255,
      b: 255,
    });
    let mut pattern = crate::common::PatternFill::bitmap8(
      rows,
      960,
      crate::model::common_rgb(foreground, 1.0),
      crate::model::common_rgb(background, 1.0),
    );
    pattern.page_origin = true;
    Self {
      color: Some(mix_colors(foreground, background, pattern_alpha(kind))),
      pattern: Some(pattern),
      ..Self::default()
    }
  }

  fn from_gradient(
    gradient: &x::GradientFill,
    indexed_colors: &[RgbColor],
    theme_colors: &ThemeColorPalette,
  ) -> Self {
    let mut stops: Vec<_> = gradient
      .gradient_stop
      .iter()
      .filter_map(|stop| {
        let color = color_from_color(&stop.color, indexed_colors, theme_colors)?;
        let position = stop.position;
        position.is_finite().then_some(crate::common::GradientStop {
          position: position.clamp(0.0, 1.0) as f32,
          color: crate::model::common_rgb(color, 1.0),
          scheme: None,
        })
      })
      .collect();
    // Color filters and the table-style cascade also use a representative
    // solid color. Keep their existing interpretation of the first stops.
    let rgb = |stop: &crate::common::GradientStop<'_>| RgbColor {
      r: stop.color.r,
      g: stop.color.g,
      b: stop.color.b,
    };
    let color = match stops.as_slice() {
      [first, second, ..] => Some(mix_colors(rgb(first), rgb(second), 0x40)),
      [first] => Some(rgb(first)),
      [] => None,
    };
    if stops.is_empty() {
      return Self::default();
    }
    stops.sort_by(|left, right| left.position.total_cmp(&right.position));
    // Excel supplies black for either missing endpoint, including the
    // omitted side of a gradient containing a single authored stop.
    let black = |position| crate::common::GradientStop {
      position,
      color: crate::model::common_rgb(RgbColor::default(), 1.0),
      scheme: None,
    };
    if stops[0].position > 0.0 {
      stops.insert(0, black(0.0));
    }
    if stops.last().is_some_and(|stop| stop.position < 1.0) {
      stops.push(black(1.0));
    }
    let kind = if gradient.r#type == Some(x::GradientValues::Path) {
      let fraction = |value: Option<f64>| {
        value
          .filter(|value| value.is_finite())
          .map_or(0.0, |value| value.clamp(0.0, 1.0) as f32)
      };
      // SpreadsheetML records all four coordinates from the leading edge
      // of their axis. The common path uses insets from each named side.
      CellGradientKind::Path(crate::common::RelativeRect {
        left: fraction(gradient.left),
        top: fraction(gradient.top),
        right: 1.0 - fraction(gradient.right),
        bottom: 1.0 - fraction(gradient.bottom),
      })
    } else {
      CellGradientKind::Linear(
        gradient
          .degree
          .filter(|degree| degree.is_finite())
          .map_or(0.0, |degree| degree.rem_euclid(360.0)),
      )
    };
    Self {
      color,
      gradient: Some(CellGradientFill {
        stops: stops.into(),
        kind,
      }),
      ..Self::default()
    }
  }
}

impl BorderRecord {
  fn from_border_with_colors(
    border: &x::Border,
    indexed_colors: &[RgbColor],
    theme_colors: &ThemeColorPalette,
  ) -> Self {
    let resolve = |style, color| border_style(style, color, indexed_colors, theme_colors);
    let up = border
      .diagonal_up
      .as_ref()
      .is_some_and(|value| value.as_bool());
    let down = border
      .diagonal_down
      .as_ref()
      .is_some_and(|value| value.as_bool());
    Self {
      left: border
        .left_border
        .as_deref()
        .and_then(|side| resolve(side.style, side.color.as_ref())),
      right: border
        .right_border
        .as_deref()
        .and_then(|side| resolve(side.style, side.color.as_ref())),
      top: border
        .top_border
        .as_deref()
        .and_then(|side| resolve(side.style, side.color.as_ref())),
      bottom: border
        .bottom_border
        .as_deref()
        .and_then(|side| resolve(side.style, side.color.as_ref())),
      diagonal: border
        .diagonal_border
        .as_deref()
        .filter(|_| up || down)
        .and_then(|side| resolve(side.style, side.color.as_ref()))
        .map(|style| DiagonalBorder { up, down, style }),
    }
  }
}

impl DifferentialFormatRecord {
  fn from_differential_format_with_colors(
    format: &x::DifferentialFormat,
    indexed_colors: &[RgbColor],
    theme_colors: &ThemeColorPalette,
  ) -> Self {
    let border = format.border.as_deref();
    Self {
      font: format
        .font
        .as_ref()
        .map(|font| FontRecord::from_font_with_colors(font, indexed_colors, theme_colors)),
      fill: format.fill.as_deref().map(|fill| {
        FillRecord::from_differential_fill_with_colors(fill, indexed_colors, theme_colors)
      }),
      border: border
        .map(|border| BorderRecord::from_border_with_colors(border, indexed_colors, theme_colors)),
      vertical_border: border
        .and_then(|border| border.vertical_border.as_deref())
        .and_then(|border| {
          border_style(
            border.style,
            border.color.as_ref(),
            indexed_colors,
            theme_colors,
          )
        }),
      horizontal_border: border
        .and_then(|border| border.horizontal_border.as_deref())
        .and_then(|border| {
          border_style(
            border.style,
            border.color.as_ref(),
            indexed_colors,
            theme_colors,
          )
        }),
      border_side_present: border.map_or([false; 6], |border| {
        [
          border.left_border.is_some(),
          border.right_border.is_some(),
          border.top_border.is_some(),
          border.bottom_border.is_some(),
          border.vertical_border.is_some(),
          border.horizontal_border.is_some(),
        ]
      }),
      alignment: format
        .alignment
        .as_ref()
        .map(AlignmentRecord::from_alignment),
      number_format: format.numbering_format.as_ref().and_then(|format| {
        // An empty differential code leaves the cell's base format in use.
        let code = effective_number_format_code(format);
        (!code.is_empty()).then(|| NumberFormatRecord {
          id: format.number_format_id,
          code: code.to_owned(),
        })
      }),
    }
  }
}

fn effective_number_format_code(format: &x::NumberingFormat) -> &str {
  // [MS-XLSX] §2.5.4: formatCode16 takes precedence when present, including
  // culture tags such as ja-JP-x-gannen that cannot survive the old fallback.
  format
    .x16r2_format_code16
    .as_deref()
    .unwrap_or(&format.format_code)
}

impl AlignmentRecord {
  pub(super) fn has_oblique_rotation(self) -> bool {
    matches!(self.text_rotation, Some(1..=89 | 91..=179))
  }

  pub(super) fn indent_levels(self) -> i64 {
    (i64::from(self.indent.unwrap_or(0)) + i64::from(self.relative_indent.unwrap_or(0))).max(0)
  }

  fn from_cell_alignment(alignment: &x::Alignment) -> Self {
    let mut record = Self::from_alignment(alignment);
    // ECMA-376 §18.8.1 limits relativeIndent to differential formatting.
    // ClosedXML can serialize the property on a cell XF, but Excel ignores
    // it there; retaining it would turn the sparse DXF adjustment into a
    // six-space ordinary cell indent.
    record.relative_indent = None;
    record
  }

  fn from_alignment(alignment: &x::Alignment) -> Self {
    let horizontal = alignment.horizontal.or_else(|| {
      // Alignment::importAlignment. Rotated OOXML cells default to left for
      // rotations below 90 degrees or exactly 180, and to right otherwise.
      // Excel's special 255 Vertical Text mode centers each upright glyph.
      alignment.text_rotation.and_then(|rotation| {
        if rotation != 0 {
          Some(if rotation == 255 {
            x::HorizontalAlignmentValues::Center
          } else if rotation < 90 || rotation == 180 {
            x::HorizontalAlignmentValues::Left
          } else {
            x::HorizontalAlignmentValues::Right
          })
        } else {
          None
        }
      })
    });
    Self {
      horizontal,
      vertical: alignment.vertical,
      text_rotation: alignment.text_rotation,
      // Excel lays out justified paragraphs inside the cell even when
      // wrapText is omitted or disabled.
      wrap_text: horizontal == Some(x::HorizontalAlignmentValues::Justify)
        || alignment.wrap_text.is_some_and(|value| value.as_bool()),
      indent: alignment.indent,
      relative_indent: alignment.relative_indent,
      justify_last_line: alignment
        .justify_last_line
        .is_some_and(|value| value.as_bool()),
      shrink_to_fit: alignment.shrink_to_fit.is_some_and(|value| value.as_bool()),
      reading_order: alignment.reading_order,
    }
  }
}

// Excel prints these 8 × 8 worksheet brushes on the 600 dpi page grid.
fn worksheet_pattern_rows(pattern: x::PatternValues) -> Option<[u8; 8]> {
  use x::PatternValues::*;
  Some(match pattern {
    None | Solid => return Option::None,
    MediumGray => [0x88, 0x22, 0x88, 0x22, 0x88, 0x22, 0x88, 0x22],
    DarkGray => [0xaa, 0x55, 0xaa, 0x55, 0xaa, 0x55, 0xaa, 0x55],
    LightGray => [0x88, 0x00, 0x22, 0x00, 0x88, 0x00, 0x22, 0x00],
    DarkHorizontal => [0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00],
    DarkVertical => [0xf0; 8],
    DarkDown => [0xf0, 0x78, 0x3c, 0x1e, 0x0f, 0x87, 0xc3, 0xe1],
    DarkUp => [0x3c, 0x78, 0xf0, 0xe1, 0xc3, 0x87, 0x0f, 0x1e],
    DarkGrid => [0xf0, 0xf0, 0xf0, 0xf0, 0x0f, 0x0f, 0x0f, 0x0f],
    DarkTrellis => [0xff, 0x7e, 0x3c, 0x7e, 0xff, 0xe7, 0xc3, 0xe7],
    LightHorizontal => [0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    LightVertical => [0xc0; 8],
    LightDown => [0xc0, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x03, 0x81],
    LightUp => [0x18, 0x30, 0x60, 0xc0, 0x81, 0x03, 0x06, 0x0c],
    LightGrid => [0xff, 0xff, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0],
    LightTrellis => [0xd8, 0x70, 0x70, 0xd8, 0x8d, 0x07, 0x07, 0x8d],
    Gray125 => [0x80, 0x00, 0x08, 0x00, 0x80, 0x00, 0x08, 0x00],
    Gray0625 => [0x80, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00],
  })
}

fn pattern_alpha(pattern_type: x::PatternValues) -> i32 {
  match pattern_type {
    x::PatternValues::DarkDown
    | x::PatternValues::DarkGrid
    | x::PatternValues::DarkHorizontal
    | x::PatternValues::DarkUp
    | x::PatternValues::DarkVertical
    | x::PatternValues::MediumGray => 0x40,
    x::PatternValues::DarkGray | x::PatternValues::DarkTrellis => 0x60,
    x::PatternValues::Gray0625 => 0x08,
    x::PatternValues::Gray125 => 0x10,
    x::PatternValues::LightDown
    | x::PatternValues::LightGray
    | x::PatternValues::LightHorizontal
    | x::PatternValues::LightUp
    | x::PatternValues::LightVertical => 0x20,
    x::PatternValues::LightGrid => 0x38,
    x::PatternValues::LightTrellis => 0x30,
    x::PatternValues::Solid | x::PatternValues::None => 0x80,
  }
}

fn mix_colors(pattern: RgbColor, fill: RgbColor, alpha: i32) -> RgbColor {
  RgbColor {
    r: mix_color_component(pattern.r, fill.r, alpha),
    g: mix_color_component(pattern.g, fill.g, alpha),
    b: mix_color_component(pattern.b, fill.b, alpha),
  }
}

fn mix_color_component(pattern: u8, fill: u8, alpha: i32) -> u8 {
  (((i32::from(pattern) - i32::from(fill)) * alpha) / 0x80 + i32::from(fill)).clamp(0, 255) as u8
}

fn border_style(
  style: Option<x::BorderStyleValues>,
  color: Option<&x::Color>,
  indexed_colors: &[RgbColor],
  theme_colors: &ThemeColorPalette,
) -> Option<BorderStyle> {
  let style = style?;
  if matches!(style, x::BorderStyleValues::None) {
    return None;
  }
  // ECMA-376 §18.8.27 reserves index 65 for the system background. Excel
  // omits these border strokes, including over a colored cell fill: 61652's
  // yellow-fill control keeps only its gray outer border. Explicit white
  // instead paints white interior strokes, so a white RGB fallback is wrong.
  // Preserve the existing theme/RGB precedence when multiple forms occur.
  if color.is_some_and(|color| {
    color.indexed == Some(65)
      && color
        .theme
        .and_then(|index| theme_colors.get(index))
        .is_none()
      && color_from_ooxml(color.rgb.as_deref()).is_none()
  }) {
    return None;
  }
  let color = color.and_then(|color| color_from_color(color, indexed_colors, theme_colors));
  Some(resolved_border_style(style, color))
}

pub(super) fn resolved_border_style(
  style: x::BorderStyleValues,
  color: Option<RgbColor>,
) -> BorderStyle {
  BorderStyle {
    width_pt: border_width_pt(style),
    color: color.unwrap_or(RgbColor { r: 0, g: 0, b: 0 }),
    compound: matches!(style, x::BorderStyleValues::Double),
    dash_pattern: border_dash_pattern(style),
    ..BorderStyle::default()
  }
}

fn border_dash_pattern(style: x::BorderStyleValues) -> BorderDashPattern {
  match style {
    x::BorderStyleValues::Dotted => BorderDashPattern::Dotted,
    x::BorderStyleValues::Dashed | x::BorderStyleValues::MediumDashed => BorderDashPattern::Dashed,
    x::BorderStyleValues::DashDot | x::BorderStyleValues::MediumDashDot => {
      BorderDashPattern::DashDot
    }
    x::BorderStyleValues::DashDotDot | x::BorderStyleValues::MediumDashDotDot => {
      BorderDashPattern::DashDotDot
    }
    x::BorderStyleValues::SlantDashDot => BorderDashPattern::SlantDashDot,
    _ => BorderDashPattern::Solid,
  }
}

fn border_width_pt(style: x::BorderStyleValues) -> f32 {
  // Excel fixed output emits the named border weights on a one-point grid:
  // thin is 1pt, medium is 2pt, and thick is 3pt. Keep dashed variants in
  // the corresponding weight group. Hair retains its own weight for
  // border arbitration and paints as a single device dot.
  match style {
    x::BorderStyleValues::Hair => 0.5,
    x::BorderStyleValues::Thin
    | x::BorderStyleValues::Dashed
    | x::BorderStyleValues::Dotted
    | x::BorderStyleValues::DashDot
    | x::BorderStyleValues::DashDotDot => 1.0,
    x::BorderStyleValues::Medium
    | x::BorderStyleValues::MediumDashed
    | x::BorderStyleValues::MediumDashDot
    | x::BorderStyleValues::MediumDashDotDot
    | x::BorderStyleValues::SlantDashDot
    | x::BorderStyleValues::Double => 2.0,
    x::BorderStyleValues::Thick => 3.0,
    x::BorderStyleValues::None => 0.0,
  }
}

fn color_from_color(
  color: &x::Color,
  indexed_colors: &[RgbColor],
  theme_colors: &ThemeColorPalette,
) -> Option<RgbColor> {
  color_from_components(
    color.theme,
    color.rgb.as_deref(),
    color.indexed,
    color.tint,
    indexed_colors,
    theme_colors,
  )
}

fn color_from_foreground_color(
  color: &x::ForegroundColor,
  indexed_colors: &[RgbColor],
  theme_colors: &ThemeColorPalette,
) -> Option<RgbColor> {
  color_from_components(
    color.theme,
    color.rgb.as_deref(),
    color.indexed,
    color.tint,
    indexed_colors,
    theme_colors,
  )
}

fn color_from_background_color(
  color: &x::BackgroundColor,
  indexed_colors: &[RgbColor],
  theme_colors: &ThemeColorPalette,
) -> Option<RgbColor> {
  color_from_components(
    color.theme,
    color.rgb.as_deref(),
    color.indexed,
    color.tint,
    indexed_colors,
    theme_colors,
  )
}

fn color_from_components(
  theme: Option<u32>,
  rgb: Option<&str>,
  indexed: Option<u32>,
  tint: Option<f64>,
  indexed_colors: &[RgbColor],
  theme_colors: &ThemeColorPalette,
) -> Option<RgbColor> {
  // sc/source/filter/oox/stylesbuffer.cxx XlsColor::importColor(). Excel gives
  // theme precedence over rgb and indexed when malformed input supplies more
  // than one representation.
  let base = theme
    .and_then(|index| theme_colors.get(index))
    .or_else(|| color_from_ooxml(rgb))
    .or_else(|| indexed.and_then(|index| indexed_color(indexed_colors, index)))?;
  Some(match tint {
    Some(tint) if tint != 0.0 => rgb_from_resolved(apply_excel_tint(
      ResolvedColor::new(base.r, base.g, base.b),
      tint,
    )),
    _ => base,
  })
}

fn indexed_color(custom_colors: &[RgbColor], index: u32) -> Option<RgbColor> {
  if custom_colors.is_empty() {
    return DEFAULT_INDEXED_COLORS.get(index as usize).copied();
  }
  custom_colors.get(index as usize).copied()
}

pub(super) fn number_format_color_marker(section: &str) -> Option<&str> {
  // ECMA-376 18.8.31 places the color directive first in its section.
  Some(section.strip_prefix('[')?.split_once(']')?.0)
}

pub(super) fn number_format_color(marker: &str, palette: &[RgbColor]) -> Option<RgbColor> {
  let marker = marker.to_ascii_lowercase();
  let rgb = match marker.as_str() {
    "black" => 0x000000,
    "blue" => 0x0000FF,
    "cyan" => 0x00FFFF,
    "green" => 0x00FF00,
    "magenta" => 0xFF00FF,
    "red" => 0xFF0000,
    "white" => 0xFFFFFF,
    "yellow" => 0xFFFF00,
    _ => {
      // Format Color1..Color56 map to indexed palette entries 8..63,
      // including a workbook's replacement palette (ECMA-376 18.8.31).
      let index = marker.strip_prefix("color")?.parse::<u32>().ok()?;
      return (1..=56)
        .contains(&index)
        .then(|| indexed_color(palette, index + 7))
        .flatten();
    }
  };
  Some(indexed_rgb(rgb))
}

// ECMA-376 Part 1 §18.8.27: the default indexed palette is implied and is
// therefore normally absent from styles.xml. LibreOffice's spnDefColors8 and
// Apache POI's DefaultIndexedColorMap carry the same 64-entry table. Indexes
// 64 and 65 are system foreground/background colors rather than fixed RGB.
const DEFAULT_INDEXED_COLORS: [RgbColor; 64] = [
  indexed_rgb(0x000000),
  indexed_rgb(0xFFFFFF),
  indexed_rgb(0xFF0000),
  indexed_rgb(0x00FF00),
  indexed_rgb(0x0000FF),
  indexed_rgb(0xFFFF00),
  indexed_rgb(0xFF00FF),
  indexed_rgb(0x00FFFF),
  indexed_rgb(0x000000),
  indexed_rgb(0xFFFFFF),
  indexed_rgb(0xFF0000),
  indexed_rgb(0x00FF00),
  indexed_rgb(0x0000FF),
  indexed_rgb(0xFFFF00),
  indexed_rgb(0xFF00FF),
  indexed_rgb(0x00FFFF),
  indexed_rgb(0x800000),
  indexed_rgb(0x008000),
  indexed_rgb(0x000080),
  indexed_rgb(0x808000),
  indexed_rgb(0x800080),
  indexed_rgb(0x008080),
  indexed_rgb(0xC0C0C0),
  indexed_rgb(0x808080),
  indexed_rgb(0x9999FF),
  indexed_rgb(0x993366),
  indexed_rgb(0xFFFFCC),
  indexed_rgb(0xCCFFFF),
  indexed_rgb(0x660066),
  indexed_rgb(0xFF8080),
  indexed_rgb(0x0066CC),
  indexed_rgb(0xCCCCFF),
  indexed_rgb(0x000080),
  indexed_rgb(0xFF00FF),
  indexed_rgb(0xFFFF00),
  indexed_rgb(0x00FFFF),
  indexed_rgb(0x800080),
  indexed_rgb(0x800000),
  indexed_rgb(0x008080),
  indexed_rgb(0x0000FF),
  indexed_rgb(0x00CCFF),
  indexed_rgb(0xCCFFFF),
  indexed_rgb(0xCCFFCC),
  indexed_rgb(0xFFFF99),
  indexed_rgb(0x99CCFF),
  indexed_rgb(0xFF99CC),
  indexed_rgb(0xCC99FF),
  indexed_rgb(0xFFCC99),
  indexed_rgb(0x3366FF),
  indexed_rgb(0x33CCCC),
  indexed_rgb(0x99CC00),
  indexed_rgb(0xFFCC00),
  indexed_rgb(0xFF9900),
  indexed_rgb(0xFF6600),
  indexed_rgb(0x666699),
  indexed_rgb(0x969696),
  indexed_rgb(0x003366),
  indexed_rgb(0x339966),
  indexed_rgb(0x003300),
  indexed_rgb(0x333300),
  indexed_rgb(0x993300),
  indexed_rgb(0x993366),
  indexed_rgb(0x333399),
  indexed_rgb(0x333333),
];

const fn indexed_rgb(rgb: u32) -> RgbColor {
  RgbColor {
    r: ((rgb >> 16) & 0xFF) as u8,
    g: ((rgb >> 8) & 0xFF) as u8,
    b: (rgb & 0xFF) as u8,
  }
}

fn rgb_from_resolved(color: ResolvedColor) -> RgbColor {
  RgbColor {
    r: color.r,
    g: color.g,
    b: color.b,
  }
}

pub(super) fn color_from_ooxml(rgb: Option<&str>) -> Option<RgbColor> {
  let rgb = rgb?;
  let color = rgb.strip_prefix('#').unwrap_or(rgb);
  let color = match color.len() {
    8 => &color[2..],
    6 => color,
    _ => return None,
  };
  let value = u32::from_str_radix(color, 16).ok()?;
  Some(RgbColor {
    r: ((value >> 16) & 0xff) as u8,
    g: ((value >> 8) & 0xff) as u8,
    b: (value & 0xff) as u8,
  })
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DefinedNamesCatalog {
  pub(super) resolved_print_names:
    std::collections::BTreeMap<usize, super::print::CalcPrintNamedRanges>,
  pub(crate) records: Vec<DefinedNameRecord>,
  pub(crate) print_areas: usize,
  pub(crate) print_titles: usize,
  pub(crate) filter_databases: usize,
  pub(crate) local_names: usize,
  pub(crate) hidden_names: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DefinedNameRecord {
  pub(crate) name: String,
  pub(crate) builtin: Option<DefinedNameBuiltin>,
  pub(crate) local_sheet_id: Option<u32>,
  pub(crate) hidden: bool,
  pub(crate) formula: String,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum DefinedNameBuiltin {
  PrintArea,
  PrintTitles,
  FilterDatabase,
}

impl DefinedNamesCatalog {
  pub(crate) fn from_workbook(workbook: &x::Workbook) -> Self {
    let Some(defined_names) = &workbook.defined_names else {
      return Self::default();
    };

    let records = defined_names
      .defined_name
      .iter()
      .map(|name| DefinedNameRecord {
        name: name.name.clone(),
        builtin: defined_name_builtin(name.name.as_str()),
        local_sheet_id: name.local_sheet_id,
        hidden: name.hidden.map(|hidden| hidden.as_bool()).unwrap_or(false),
        formula: name.xml_content.clone().unwrap_or_default(),
      })
      .collect::<Vec<_>>();

    let mut catalog = Self {
      records,
      ..Self::default()
    };
    for record in &catalog.records {
      match record.builtin {
        Some(DefinedNameBuiltin::PrintArea) => catalog.print_areas += 1,
        Some(DefinedNameBuiltin::PrintTitles) => catalog.print_titles += 1,
        Some(DefinedNameBuiltin::FilterDatabase) => catalog.filter_databases += 1,
        _ => {}
      }
      if record.local_sheet_id.is_some() {
        catalog.local_names += 1;
      }
      if record.hidden {
        catalog.hidden_names += 1;
      }
    }
    catalog
  }

  pub(crate) fn records_for_sheet(
    &self,
    sheet_index: usize,
    builtin: DefinedNameBuiltin,
  ) -> Vec<&DefinedNameRecord> {
    self
      .records
      .iter()
      .filter(|record| {
        record.builtin == Some(builtin) && record.local_sheet_id == Some(sheet_index as u32)
      })
      .collect()
  }
}

fn defined_name_builtin(name: &str) -> Option<DefinedNameBuiltin> {
  let base = name
    .strip_prefix("_xlnm.")
    .or_else(|| name.strip_prefix("_XLNM."))
    .unwrap_or(name);
  if base.eq_ignore_ascii_case("Print_Area") {
    Some(DefinedNameBuiltin::PrintArea)
  } else if base.eq_ignore_ascii_case("Print_Titles") {
    Some(DefinedNameBuiltin::PrintTitles)
  } else if base.eq_ignore_ascii_case("_FilterDatabase") {
    Some(DefinedNameBuiltin::FilterDatabase)
  } else {
    None
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn omitted_cell_style_index_selects_cell_xf_zero() {
    use ooxmlsdk::sdk::SdkType;

    let stylesheet = x::Stylesheet::from_bytes(
      br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <cellStyleXfs count="1"><xf><alignment vertical="center"/></xf></cellStyleXfs>
        <cellXfs count="1"><xf xfId="0"><alignment vertical="center"/></xf></cellXfs>
      </styleSheet>"#,
    )
    .expect("stylesheet with a default centered cell XF");
    let catalog = StylesCatalog::from_stylesheet(
      &stylesheet,
      None,
      ThemeColorPalette::default(),
      &OfficeLocaleContext::new(None, Some("en-US"), None),
    );

    assert_eq!(
      catalog
        .alignment_for_cell(None)
        .and_then(|alignment| alignment.vertical),
      Some(x::VerticalAlignmentValues::Center)
    );
  }

  #[test]
  fn typed_x14_x15_stylesheet_extensions_mark_a_modern_excel_profile() {
    use ooxmlsdk::sdk::SdkType;

    let modern = x::Stylesheet::from_bytes(
      br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
          xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"
          xmlns:x15="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main">
        <extLst>
          <ext uri="{EB79DEF2-80B8-43e5-95BD-54CBDDF9020C}">
            <x14:slicerStyles defaultSlicerStyle="SlicerStyleLight1"/>
          </ext>
          <ext uri="{9260A510-F301-46a8-8635-F512D64BE5F5}">
            <x15:timelineStyles defaultTimelineStyle="TimeSlicerStyleLight1"/>
          </ext>
        </extLst>
      </styleSheet>"#,
    )
    .expect("modern stylesheet extensions");
    let legacy = x::Stylesheet::from_bytes(
      br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"/>"#,
    )
    .expect("legacy stylesheet");
    let locales = OfficeLocaleContext::new(None, Some("en-US"), None);

    assert!(
      StylesCatalog::from_stylesheet(&modern, None, ThemeColorPalette::default(), &locales,)
        .has_modern_excel_stylesheet_extensions()
    );
    assert!(
      !StylesCatalog::from_stylesheet(&legacy, None, ThemeColorPalette::default(), &locales,)
        .has_modern_excel_stylesheet_extensions()
    );
  }

  #[test]
  fn cell_and_differential_number_formats_use_extended_and_empty_codes() {
    use ooxmlsdk::sdk::SdkType;

    let stylesheet = x::Stylesheet::from_bytes(
      br#"
      <styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
          xmlns:x16r2="http://schemas.microsoft.com/office/spreadsheetml/2015/02/main">
        <numFmts count="6">
          <numFmt numFmtId="0" formatCode=""/>
          <numFmt numFmtId="2" formatCode=""/>
          <numFmt numFmtId="176" formatCode="0"
              x16r2:formatCode16="[$-ja-JP-x-gannen]ggge/m/d"/>
          <numFmt numFmtId="177" formatCode="0.00"/>
          <numFmt numFmtId="178" formatCode=""/>
          <numFmt numFmtId="179" formatCode=" "/>
        </numFmts>
        <dxfs count="2">
          <dxf><numFmt numFmtId="176" formatCode="0"
              x16r2:formatCode16="[$-ja-JP-x-gannen]ggge/m/d"/></dxf>
          <dxf><numFmt numFmtId="178" formatCode=""/></dxf>
        </dxfs>
      </styleSheet>"#,
    )
    .expect("extended number formats");
    let catalog = StylesCatalog::from_stylesheet(
      &stylesheet,
      None,
      ThemeColorPalette::default(),
      &OfficeLocaleContext::new(None, Some("en-US"), None),
    );
    assert_eq!(
      catalog.number_format_code(176),
      Some("[$-ja-JP-x-gannen]ggge/m/d")
    );
    assert_eq!(catalog.number_format_code(177), Some("0.00"));
    for id in [0, 2, 178] {
      assert_eq!(catalog.number_format_code(id), Some("General"));
    }
    assert_eq!(catalog.number_format_code(179), Some(" "));
    assert_eq!(
      catalog.differential_number_format_code(0),
      Some("[$-ja-JP-x-gannen]ggge/m/d")
    );
    assert_eq!(catalog.differential_number_format_code(1), None);
  }

  #[test]
  fn missing_theme_palette_keeps_authored_colors_and_tints() {
    use ooxmlsdk::sdk::SdkType;

    let fallback = ThemeColorPalette::office_default();
    let white = Some(RgbColor {
      r: 255,
      g: 255,
      b: 255,
    });
    let accent = Some(RgbColor {
      r: 0x15,
      g: 0x60,
      b: 0x82,
    });
    assert_eq!(
      color_from_components(Some(0), None, None, None, &[], &fallback),
      white
    );
    assert_eq!(
      color_from_components(Some(4), None, None, None, &[], &fallback),
      accent
    );
    assert_eq!(
      color_from_components(Some(4), None, None, Some(1.0), &[], &fallback),
      white
    );
    let authored = Some(RgbColor {
      r: 0x12,
      g: 0x34,
      b: 0x56,
    });
    assert_eq!(
      color_from_components(None, Some("FF123456"), None, None, &[], &fallback),
      authored
    );

    // A supplied theme owns every color slot; the missing-theme defaults
    // must not replace an authored accent or leak into an empty test catalog.
    let slots = [
      "dk1", "lt1", "dk2", "lt2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6",
      "hlink", "folHlink",
    ];
    let body = slots
      .map(|slot| format!("<a:{slot}><a:srgbClr val=\"123456\"/></a:{slot}>"))
      .join("");
    let xml = format!(
      "<a:clrScheme xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" name=\"Authored\">{body}</a:clrScheme>"
    );
    let theme = ThemeColorPalette::from_dml(&a::ColorScheme::from_bytes(xml.as_bytes()).unwrap());
    assert_eq!(theme.get(4), authored);
    assert_eq!(ThemeColorPalette::default().get(4), None);
  }

  #[test]
  fn spreadsheet_theme_uses_configured_windows_system_colors_before_last_color() {
    use ooxmlsdk::sdk::SdkType;

    let scheme = a::ColorScheme::from_bytes(
      br#"<a:clrScheme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="System colors">
        <a:dk1><a:sysClr val="windowText" lastClr="00FF00"/></a:dk1>
        <a:lt1><a:sysClr val="window" lastClr="C8ECCC"/></a:lt1>
        <a:dk2><a:sysClr val="menuText" lastClr="123456"/></a:dk2>
        <a:lt2><a:srgbClr val="EEEEEE"/></a:lt2>
        <a:accent1><a:srgbClr val="111111"/></a:accent1>
        <a:accent2><a:srgbClr val="222222"/></a:accent2>
        <a:accent3><a:srgbClr val="333333"/></a:accent3>
        <a:accent4><a:srgbClr val="444444"/></a:accent4>
        <a:accent5><a:srgbClr val="555555"/></a:accent5>
        <a:accent6><a:srgbClr val="666666"/></a:accent6>
        <a:hlink><a:srgbClr val="0000FF"/></a:hlink>
        <a:folHlink><a:srgbClr val="800080"/></a:folHlink>
      </a:clrScheme>"#,
    )
    .expect("theme color scheme");
    let palette = ThemeColorPalette::from_dml(&scheme);

    assert_eq!(
      palette.get(0),
      Some(RgbColor {
        r: 255,
        g: 255,
        b: 255
      })
    );
    assert_eq!(palette.get(1), Some(RgbColor { r: 0, g: 0, b: 0 }));
    // Only independently established configured colors replace lastClr.
    assert_eq!(
      palette.get(3),
      Some(RgbColor {
        r: 0x12,
        g: 0x34,
        b: 0x56,
      })
    );
  }

  #[test]
  fn differential_background_fill_keeps_ordinary_pattern_defaults_separate() {
    use ooxmlsdk::sdk::SdkType;

    let red = Some(RgbColor { r: 255, g: 0, b: 0 });
    let blue = Some(RgbColor { r: 0, g: 0, b: 255 });
    for (attribute, ordinary, differential) in [
      ("", None, red),
      ("patternType=\"solid\"", blue, red),
      ("patternType=\"none\"", None, None),
    ] {
      let xml = format!(
        "<fill xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><patternFill {attribute}><fgColor rgb=\"FF0000FF\"/><bgColor rgb=\"FFFF0000\"/></patternFill></fill>"
      );
      let fill = x::Fill::from_bytes(xml.as_bytes()).unwrap();
      let theme = ThemeColorPalette::default();
      assert_eq!(
        FillRecord::from_fill_with_colors(&fill, &[], &theme).color,
        ordinary
      );
      assert_eq!(
        FillRecord::from_differential_fill_with_colors(&fill, &[], &theme).color,
        differential
      );
    }
  }

  #[test]
  fn rich_text_cell_font_vertical_alignment_parses_with_baseline_opposite_state() {
    let superscript = FontRecord::from_font_with_colors(
      &x::Font {
        font_choice: vec![
          x::FontChoice::VerticalTextAlignment(x::VerticalTextAlignment {
            val: x::VerticalAlignmentRunValues::Superscript,
          }),
          x::FontChoice::FontSize(x::FontSize { val: 10.0 }),
          x::FontChoice::FontName(x::FontName {
            val: "Arial".to_string(),
          }),
        ],
      },
      &[],
      &ThemeColorPalette::default(),
    );
    assert_eq!(
      superscript.vertical_alignment,
      Some(x::VerticalAlignmentRunValues::Superscript)
    );

    let regular = FontRecord {
      name: Some(Arc::from("Arial")),
      size_pt: Some(OrderedF64::new(10.0)),
      ..FontRecord::default()
    };
    let catalog = StylesCatalog {
      font_records: vec![superscript, regular],
      cell_xfs: vec![CellFormatRecord::from_cell_format(
        &x::CellFormat {
          font_id: Some(1),
          ..x::CellFormat::default()
        },
        false,
      )],
      ..StylesCatalog::default()
    };

    let default_style = catalog.default_font_text_style();
    assert_eq!(default_style.automatic_escapement_font_size_pt, Some(10.0));
    assert!((default_style.font_size_pt - 20.0 / 3.0).abs() < 1.0e-5);
    assert_eq!(default_style.baseline_shift_pt, 5.0);

    let regular_style = catalog.text_style_for_cell(Some(0));
    assert_eq!(regular_style.font_size_pt, 10.0);
    assert_eq!(regular_style.baseline_shift_pt, 0.0);
    assert_eq!(regular_style.automatic_escapement_font_size_pt, None);
  }

  #[test]
  fn number_format_colors_use_the_workbook_indexed_palette() {
    let replacement = indexed_rgb(0x123456);
    let mut palette = DEFAULT_INDEXED_COLORS.to_vec();
    palette[10] = replacement;
    let catalog = StylesCatalog {
      indexed_colors: palette,
      ..StylesCatalog::default()
    };
    assert_eq!(catalog.number_format_color("Color3"), Some(replacement));
    assert_eq!(
      catalog.number_format_color("RED"),
      Some(indexed_rgb(0xFF0000))
    );
    for marker in ["Color0", "Color57", "Color9999999999999", "[Red]", "Red0"] {
      assert_eq!(catalog.number_format_color(marker), None);
    }
    let defaults = StylesCatalog::default();
    for (marker, rgb) in [
      ("Black", 0x000000),
      ("Blue", 0x0000FF),
      ("Cyan", 0x00FFFF),
      ("Green", 0x00FF00),
      ("Magenta", 0xFF00FF),
      ("Red", 0xFF0000),
      ("White", 0xFFFFFF),
      ("Yellow", 0xFFFF00),
    ] {
      assert_eq!(defaults.number_format_color(marker), Some(indexed_rgb(rgb)));
    }
  }

  #[test]
  fn rich_run_colors_resolve_in_the_workbook_palette_and_theme() {
    use ooxmlsdk::sdk::SdkType;

    let parsed = |attributes: &str| {
      let xml = format!(
        r#"<r xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><rPr><color {attributes}/></rPr><t>Run</t></r>"#
      );
      super::super::workbook::shared_string_run(&x::Run::from_bytes(xml.as_bytes()).unwrap())
    };
    let mut catalog = StylesCatalog {
      theme_colors: ThemeColorPalette::office_default(),
      ..StylesCatalog::default()
    };
    // No font scheme is authored: color resolution must happen before the
    // optional theme-font path returns. Index55 is the billing template's
    // native gray, and a custom palette owns the same index independently.
    let mut indexed = parsed(r#"indexed="55""#);
    assert!(indexed.color_definition.is_some());
    assert!(indexed.color.is_none());
    catalog.resolve_rich_text_run(&mut indexed);
    assert_eq!(indexed.color, Some(indexed_rgb(0x969696)));
    catalog.indexed_colors = vec![indexed_rgb(0x000000); 56];
    catalog.indexed_colors[55] = indexed_rgb(0x12AB34);
    catalog.resolve_rich_text_run(&mut indexed);
    assert_eq!(indexed.color, Some(indexed_rgb(0x12AB34)));

    for (attributes, expected) in [
      (r#"theme="4""#, Some(indexed_rgb(0x156082))),
      (r#"theme="4" tint="1""#, Some(indexed_rgb(0xFFFFFF))),
      (r#"rgb="FF123456""#, Some(indexed_rgb(0x123456))),
      (r#"rgb="FF123456" tint="-1""#, Some(indexed_rgb(0x000000))),
      (r#"auto="1""#, None),
    ] {
      let mut run = parsed(attributes);
      catalog.resolve_rich_text_run(&mut run);
      assert_eq!(run.color, expected, "{attributes}");
    }
  }

  #[test]
  fn omitted_indexed_color_table_uses_the_implied_ecma_palette() {
    assert_eq!(
      indexed_color(&[], 22),
      Some(RgbColor {
        r: 0xC0,
        g: 0xC0,
        b: 0xC0,
      })
    );
    assert_eq!(
      indexed_color(&[], 45),
      Some(RgbColor {
        r: 0xFF,
        g: 0x99,
        b: 0xCC,
      })
    );
    assert_eq!(indexed_color(&[], 64), None);
  }

  #[test]
  fn custom_indexed_color_table_replaces_the_implied_palette() {
    let custom = [RgbColor { r: 1, g: 2, b: 3 }];

    assert_eq!(indexed_color(&custom, 0), Some(custom[0]));
    assert_eq!(indexed_color(&custom, 22), None);
  }

  #[test]
  fn system_background_borders_are_unpainted_but_explicit_white_is_retained() {
    use ooxmlsdk::sdk::SdkType;

    for (attributes, expected) in [
      ("indexed=\"65\"", None),
      ("indexed=\"64\"", Some(indexed_rgb(0x000000))),
      ("rgb=\"FFFFFFFF\"", Some(indexed_rgb(0xFFFFFF))),
      (
        "indexed=\"65\" rgb=\"FFABABAB\"",
        Some(indexed_rgb(0xABABAB)),
      ),
      ("indexed=\"65\" theme=\"0\"", Some(indexed_rgb(0xFFFFFF))),
    ] {
      let color = x::Color::from_bytes(
        format!(r#"<color xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" {attributes}/>"#).as_bytes(),
      ).unwrap();
      let border = border_style(
        Some(x::BorderStyleValues::Thin),
        Some(&color),
        &[],
        &ThemeColorPalette::office_default(),
      );
      assert_eq!(border.map(|border| border.color), expected, "{attributes}");
    }
  }

  #[test]
  fn office_border_weights_follow_fixed_output_point_grid() {
    assert_eq!(border_width_pt(x::BorderStyleValues::Hair), 0.5);
    assert_eq!(border_width_pt(x::BorderStyleValues::Thin), 1.0);
    assert_eq!(border_width_pt(x::BorderStyleValues::Medium), 2.0);
    assert_eq!(border_width_pt(x::BorderStyleValues::Thick), 3.0);
  }

  #[test]
  fn excel_border_dash_styles_are_preserved() {
    assert_eq!(
      border_dash_pattern(x::BorderStyleValues::Dotted),
      BorderDashPattern::Dotted
    );
    assert_eq!(
      border_dash_pattern(x::BorderStyleValues::MediumDashed),
      BorderDashPattern::Dashed
    );
    assert_eq!(
      border_dash_pattern(x::BorderStyleValues::SlantDashDot),
      BorderDashPattern::SlantDashDot
    );
    assert_eq!(
      border_dash_pattern(x::BorderStyleValues::MediumDashDotDot),
      BorderDashPattern::DashDotDot
    );
  }

  #[test]
  fn rotated_alignment_defaults_match_libreoffice_import() {
    // Alignment::importAlignment and
    // sc/qa/unit/subsequent_export_test2.cxx:testTdf120168.
    let left = AlignmentRecord::from_alignment(&x::Alignment {
      text_rotation: Some(45),
      ..x::Alignment::default()
    });
    let right = AlignmentRecord::from_alignment(&x::Alignment {
      text_rotation: Some(135),
      ..x::Alignment::default()
    });
    let upside_down = AlignmentRecord::from_alignment(&x::Alignment {
      text_rotation: Some(180),
      ..x::Alignment::default()
    });
    let horizontal = AlignmentRecord::from_alignment(&x::Alignment {
      text_rotation: Some(0),
      ..x::Alignment::default()
    });
    let stacked = AlignmentRecord::from_alignment(&x::Alignment {
      text_rotation: Some(255),
      ..x::Alignment::default()
    });

    assert_eq!(left.horizontal, Some(x::HorizontalAlignmentValues::Left));
    assert_eq!(right.horizontal, Some(x::HorizontalAlignmentValues::Right));
    assert_eq!(
      upside_down.horizontal,
      Some(x::HorizontalAlignmentValues::Left)
    );
    assert_eq!(horizontal.horizontal, None);
    assert_eq!(
      stacked.horizontal,
      Some(x::HorizontalAlignmentValues::Center)
    );
  }

  #[test]
  fn alignment_indent_uses_unscaled_normal_font_printer_spaces() {
    use ooxmlsdk::sdk::SdkType;
    let mut metrics = crate::text_metrics::TextMetrics::new();
    for (family, size, native) in [
      ("Arial", 10, 8.28),
      ("Arial", 20, 16.56),
      ("Times New Roman", 10, 7.56),
    ] {
      let stylesheet = x::Stylesheet::from_bytes(format!(
        r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts count="1"><font><sz val="{size}"/><name val="{family}"/></font></fonts>
        <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
        <cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs>
        <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#
      ).as_bytes()).unwrap();
      let catalog = StylesCatalog::from_stylesheet(
        &stylesheet,
        None,
        ThemeColorPalette::office_default(),
        &OfficeLocaleContext::default(),
      );
      assert!(
        (catalog.fixed_output_alignment_indent_increment_pt(&mut metrics) - native).abs() < 0.001,
        "{family} {size}"
      );
    }
  }

  #[test]
  fn relative_indent_is_retained_only_for_differential_alignment() {
    let alignment = x::Alignment {
      relative_indent: Some(2),
      ..x::Alignment::default()
    };
    assert_eq!(
      AlignmentRecord::from_alignment(&alignment).relative_indent,
      Some(2)
    );
    assert_eq!(
      AlignmentRecord::from_cell_alignment(&alignment).relative_indent,
      None
    );
  }

  #[test]
  fn font_family_and_charset_select_a_fallback_without_replacing_the_name() {
    use ooxmlsdk::sdk::SdkType;

    for (family, charset, locale, expected) in [
      (2, Some(1), "zh-CN", Some("SimSun")),
      (2, Some(134), "zh-CN", Some("SimSun")),
      (2, Some(162), "zh-CN", Some("Arial")),
      (2, Some(204), "zh-CN", Some("Arial")),
      (2, Some(0), "zh-CN", Some("Arial")),
      (2, Some(238), "zh-CN", Some("Arial")),
      (2, None, "zh-CN", Some("Arial")),
      (0, Some(1), "zh-CN", Some("SimSun")),
      (0, Some(0), "zh-CN", Some("Arial")),
      (0, Some(204), "zh-CN", Some("Arial")),
      (0, Some(238), "zh-CN", Some("Arial")),
      (1, Some(0), "zh-CN", Some("Times New Roman")),
      (1, Some(1), "zh-CN", Some("Times New Roman")),
      (3, Some(0), "zh-CN", Some("Courier New")),
      (3, Some(1), "zh-CN", None),
      (2, Some(1), "en-US", None),
    ] {
      let charset_xml = charset
        .map(|value| format!("<charset val=\"{value}\"/>"))
        .unwrap_or_default();
      let xml = format!(
        "<font xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><name val=\"FreeSans\"/><family val=\"{family}\"/>{charset_xml}</font>"
      );
      let font = FontRecord::from_font_with_colors(
        &x::Font::from_bytes(xml.as_bytes()).unwrap(),
        &[],
        &ThemeColorPalette::default(),
      );
      let catalog = StylesCatalog {
        locales: OfficeLocaleContext::new(Some("de-DE"), Some(locale), Some("zh-CN")),
        ..StylesCatalog::default()
      };
      // A new explicit font also clears a substitute inherited from Normal.
      let mut style = TextStyle {
        fallback_font_family: Some(Arc::from("inherited substitute")),
        ..TextStyle::default()
      };
      catalog.apply_font_family(&font, &mut style);
      assert_eq!(style.font_family.as_deref(), Some("FreeSans"));
      assert_eq!(style.fallback_font_family.as_deref(), expected);
    }
  }

  #[test]
  fn excel_arial_aliases_require_the_matching_character_set() {
    use ooxmlsdk::sdk::SdkType;

    let catalog = StylesCatalog::default();
    let xml = r#"<font xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><name val="Arial Cyr"/><charset val="204"/></font>"#;
    let spreadsheet_font = FontRecord::from_font_with_colors(
      &x::Font::from_bytes(xml.as_bytes()).unwrap(),
      &[],
      &ThemeColorPalette::default(),
    );
    let mut style = TextStyle::default();
    catalog.apply_font_family(&spreadsheet_font, &mut style);
    assert_eq!(style.font_family.as_deref(), Some("Arial"));
    for (name, charset, expected) in [
      ("arial cyr", 204, "arial cyr"),
      ("Arial Cyr", 0, "Arial"),
      ("Arial Cyr", 134, "SimSun"),
      ("Arial Cyr", 162, "Arial"),
      ("Arial Tur", 162, "Arial Tur"),
      ("Arial Tur", 204, "Arial"),
    ] {
      let font = FontRecord {
        name: Some(Arc::from(name)),
        family: Some(0),
        charset: Some(charset),
        ..FontRecord::default()
      };
      let mut style = TextStyle::default();
      catalog.apply_font_family(&font, &mut style);
      assert_eq!(style.font_family.as_deref(), Some(expected));
    }
  }

  #[test]
  fn arabic_typesetting_charset_selects_calibri_only_for_the_verified_signature() {
    let catalog = StylesCatalog::default();
    for (name, family, charset, expected) in [
      ("Arabic Typesetting", 2, Some(178), Some("Calibri")),
      ("arabic typesetting", 2, Some(178), Some("Calibri")),
      ("Arabic Typesetting", 2, Some(1), None),
      ("Arabic Typesetting", 1, Some(178), None),
      ("Missing Arabic Face", 2, Some(178), None),
    ] {
      let font = FontRecord {
        name: Some(Arc::from(name)),
        family: Some(family),
        charset,
        ..FontRecord::default()
      };
      let mut style = TextStyle {
        fallback_font_family: Some(Arc::from("inherited substitute")),
        ..TextStyle::default()
      };
      catalog.apply_font_family(&font, &mut style);
      assert_eq!(style.font_family.as_deref(), Some(name));
      assert_eq!(style.fallback_font_family.as_deref(), expected);
      assert_eq!(style.complex_fallback_font_family.as_deref(), expected);
      if expected == Some("Calibri") {
        let runs = crate::fonts::shape_text_runs("العربية التنضيد", &style).unwrap();
        assert!(
          runs
            .iter()
            .all(|run| run.font_id.0.to_ascii_lowercase().contains("calibri")),
          "{runs:#?}"
        );
      }
    }
  }

  #[test]
  fn vertical_excel_names_resolve_cjk_families_without_removing_arbitrary_prefixes() {
    for (name, expected) in [
      ("@SimSun", "SimSun"),
      ("@宋体", "SimSun"),
      ("@新宋体", "NSimSun"),
      ("@SimHei", "SimHei"),
    ] {
      assert_eq!(vertical_excel_family(name), Some(expected));
    }
    assert_eq!(vertical_excel_family("@Arial"), None);
    assert_eq!(vertical_excel_family("宋体"), None);
  }

  #[test]
  fn modern_cjk_fonts_share_the_charset_substitute_only_when_missing() {
    let catalog = StylesCatalog::default();
    for (name, family, charset, expected) in [
      ("Arial Unicode MS", 3, Some(128), Some("MS Gothic")),
      ("Missing Japanese Face", 3, Some(128), Some("MS Gothic")),
      ("Missing Roman Face", 1, Some(0), Some("Times New Roman")),
      ("Missing Roman Face", 1, Some(1), Some("Times New Roman")),
      ("Missing Simplified Face", 3, Some(134), Some("NSimSun")),
      ("Missing Traditional Face", 3, Some(136), Some("MS Gothic")),
      ("Arial Unicode MS", 3, Some(1), None),
      ("Arial Unicode MS", 3, None, None),
    ] {
      let font = FontRecord {
        name: Some(Arc::from(name)),
        family: Some(family),
        charset,
        ..FontRecord::default()
      };
      let mut style = TextStyle::default();
      catalog.apply_font_family(&font, &mut style);
      assert_eq!(style.font_family.as_deref(), Some(name));
      assert_eq!(style.fallback_font_family.as_deref(), expected);
      assert_eq!(style.east_asia_fallback_font_family.as_deref(), expected);
    }

    let font = FontRecord {
      name: Some(Arc::from("Arial Unicode MS")),
      family: Some(3),
      charset: Some(128),
      ..FontRecord::default()
    };
    let mut style = TextStyle::default();
    catalog.apply_font_family(&font, &mut style);
    let runs = crate::fonts::shape_text_runs("Latin ← 「日本語」", &style).unwrap();
    assert!(
      runs.iter().all(|run| run
        .font_id
        .0
        .to_ascii_lowercase()
        .replace('-', "")
        .contains("msgothic")),
      "{runs:#?}"
    );

    let installed = FontRecord {
      name: Some(Arc::from("Arial")),
      family: Some(3),
      charset: Some(128),
      ..FontRecord::default()
    };
    let mut installed_style = TextStyle::default();
    catalog.apply_font_family(&installed, &mut installed_style);
    let installed_runs = crate::fonts::shape_text_runs("Latin", &installed_style).unwrap();
    assert!(
      installed_runs
        .iter()
        .all(|run| run.font_id.0.to_ascii_lowercase().contains("arial")),
      "{installed_runs:#?}"
    );
  }

  #[test]
  fn cjk_theme_scheme_replaces_the_stored_latin_snapshot_for_the_cell_run() {
    let catalog = StylesCatalog {
      theme_minor_east_asian: Some(Arc::from("SimSun")),
      ..StylesCatalog::default()
    };
    let font = FontRecord {
      name: Some(Arc::from("Calibri")),
      scheme: x::FontSchemeValues::Minor,
      ..FontRecord::default()
    };
    let mut style = TextStyle {
      fallback_font_family: Some(Arc::from("inherited substitute")),
      ..TextStyle::default()
    };

    catalog.apply_font_family(&font, &mut style);

    assert_eq!(style.font_family.as_deref(), Some("SimSun"));
    assert_eq!(style.east_asia_font_family.as_deref(), Some("SimSun"));
    assert_eq!(style.fallback_font_family.as_deref(), Some("Arial"));
  }

  #[test]
  fn explicit_latin_cell_font_overrides_the_normal_east_asian_wrap_grid() {
    let mut catalog = StylesCatalog {
      theme_minor_east_asian: Some(Arc::from("SimSun")),
      font_records: vec![
        FontRecord {
          scheme: x::FontSchemeValues::Minor,
          ..Default::default()
        },
        FontRecord {
          name: Some("Arial".into()),
          charset: Some(204),
          ..Default::default()
        },
      ],
      cell_xfs: vec![CellFormatRecord {
        font_id: Some(1),
        apply_font: true,
        ..Default::default()
      }],
      ..Default::default()
    };
    assert!(catalog.normal_style_uses_theme_east_asian_font());
    assert!(catalog.cell_overrides_east_asian_font(None));
    catalog.font_records[1].scheme = x::FontSchemeValues::Minor;
    assert!(!catalog.cell_overrides_east_asian_font(None));
    catalog.font_records[1].scheme = x::FontSchemeValues::None;
    catalog.font_records[1].charset = Some(128);
    assert!(!catalog.cell_overrides_east_asian_font(None));
  }

  #[test]
  fn rich_text_theme_scheme_uses_the_same_font_policy_as_cells() {
    use ooxmlsdk::sdk::SdkType;

    let catalog = StylesCatalog {
      theme_major_east_asian: Some(Arc::from("SimSun")),
      theme_minor_east_asian: Some(Arc::from("SimHei")),
      ..StylesCatalog::default()
    };
    for (scheme, expected, fallback) in [
      ("<scheme val=\"minor\"/>", "SimHei", Some("Arial")),
      ("<scheme val=\"major\"/>", "SimSun", Some("Arial")),
      ("<scheme val=\"none\"/>", "Gill Sans MT", None),
      ("", "Gill Sans MT", None),
    ] {
      let xml = format!(
        "<r xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><rPr><rFont val=\"Gill Sans MT\"/>{scheme}</rPr><t>Reminder</t></r>"
      );
      let mut run =
        super::super::workbook::shared_string_run(&x::Run::from_bytes(xml.as_bytes()).unwrap());
      catalog.resolve_rich_text_run(&mut run);
      assert_eq!(run.font_family.as_deref(), Some(expected), "{scheme}");
      assert_eq!(run.fallback_font_family.as_deref(), fallback, "{scheme}");
    }
  }

  #[test]
  fn drawing_theme_east_asian_font_uses_the_run_language() {
    let theme_fonts = ThemeFontScheme {
      minor_supplemental_fonts: vec![
        ("Hans".to_owned(), "SimSun".to_owned()),
        ("Jpan".to_owned(), "MS PGothic".to_owned()),
      ],
      ..ThemeFontScheme::default()
    };
    let catalog = StylesCatalog {
      theme_fonts: Some(theme_fonts),
      theme_minor_east_asian: Some(Arc::from("SimSun")),
      locales: OfficeLocaleContext::new(None, None, Some("zh-CN")),
      ..StylesCatalog::default()
    };

    assert_eq!(
      catalog.drawingml_minor_east_asian_font_for_language(Some("ja-JP")),
      Some("MS PGothic")
    );
    assert_eq!(
      catalog.resolve_drawingml_theme_font_for_language("+mn-ea", Some("ja-JP")),
      "MS PGothic"
    );
    assert_eq!(
      catalog.drawingml_minor_east_asian_font_for_language(None),
      Some("SimSun")
    );
  }

  #[test]
  fn header_footer_theme_fonts_use_document_script_then_latin_fallback() {
    let catalog = StylesCatalog {
      theme_fonts: Some(ThemeFontScheme {
        major_latin: Some("Cambria".to_owned()),
        minor_latin: Some("Calibri".to_owned()),
        major_supplemental_fonts: vec![("Hans".to_owned(), "SimHei".to_owned())],
        minor_supplemental_fonts: vec![("Hans".to_owned(), "SimSun".to_owned())],
        ..ThemeFontScheme::default()
      }),
      locales: OfficeLocaleContext::new(None, None, Some("zh-CN")),
      ..StylesCatalog::default()
    };

    assert_eq!(catalog.header_footer_theme_font(true), Some("SimHei"));
    assert_eq!(catalog.header_footer_theme_font(false), Some("SimSun"));

    let latin_only = StylesCatalog {
      theme_fonts: Some(ThemeFontScheme {
        major_latin: Some("Cambria".to_owned()),
        minor_latin: Some("Calibri".to_owned()),
        ..ThemeFontScheme::default()
      }),
      locales: OfficeLocaleContext::new(None, Some("zh-CN"), None),
      ..StylesCatalog::default()
    };
    assert_eq!(latin_only.header_footer_theme_font(true), Some("Cambria"));
    assert_eq!(latin_only.header_footer_theme_font(false), Some("Calibri"));
    let chinese = StylesCatalog {
      locales: OfficeLocaleContext::new(None, None, Some("zh-CN")),
      ..latin_only
    };
    assert_eq!(chinese.header_footer_theme_font(true), None);
    assert_eq!(chinese.header_footer_theme_font(false), None);
  }

  #[test]
  fn japanese_gothic_minor_theme_profile_uses_source_font_metadata() {
    let catalog = StylesCatalog {
      font_records: vec![FontRecord {
        name: Some(Arc::from("ＭＳ Ｐゴシック")),
        charset: Some(128),
        size_pt: Some(OrderedF64::new(11.0)),
        scheme: x::FontSchemeValues::Minor,
        ..FontRecord::default()
      }],
      ..StylesCatalog::default()
    };
    assert!(catalog.normal_style_uses_japanese_gothic_11_minor_theme());

    let resolved = StylesCatalog {
      font_records: vec![FontRecord {
        name: Some(Arc::from("SimSun")),
        charset: Some(134),
        size_pt: Some(OrderedF64::new(11.0)),
        scheme: x::FontSchemeValues::Minor,
        ..FontRecord::default()
      }],
      ..StylesCatalog::default()
    };
    assert!(!resolved.normal_style_uses_japanese_gothic_11_minor_theme());
  }

  #[test]
  fn builtin_grouped_negatives_use_the_format_locale_unless_overridden() {
    let mut styles = StylesCatalog {
      locales: OfficeLocaleContext::new(Some("fr-CA"), Some("zh-CN"), None),
      ..Default::default()
    };
    assert_eq!(styles.number_format_code(37), Some("#,##0;-#,##0"));
    assert_eq!(styles.number_format_code(38), Some("#,##0;[Red]-#,##0"));
    assert_eq!(styles.number_format_code(39), Some("#,##0.00;-#,##0.00"));
    assert_eq!(
      styles.number_format_code(40),
      Some("#,##0.00;[Red]-#,##0.00")
    );
    styles.custom_number_formats.push(NumberFormatRecord {
      id: 37,
      code: "0;(0)".into(),
    });
    assert_eq!(styles.number_format_code(37), Some("0;(0)"));
    styles.locales = OfficeLocaleContext::new(Some("zh-CN"), Some("en-US"), None);
    assert_eq!(styles.number_format_code(39), Some("#,##0.00;(#,##0.00)"));
  }

  #[test]
  fn builtin_short_date_format_follows_the_format_locale() {
    let simplified_chinese = StylesCatalog {
      builtin_number_formats: builtin_number_format_codes(&OfficeLocaleContext::new(
        None,
        Some("zh-CN"),
        None,
      )),
      ..StylesCatalog::default()
    };
    let english_gb = StylesCatalog {
      builtin_number_formats: builtin_number_format_codes(&OfficeLocaleContext::new(
        None,
        Some("en-GB"),
        None,
      )),
      ..StylesCatalog::default()
    };
    let english = StylesCatalog::default();

    assert_eq!(simplified_chinese.number_format_code(14), Some("YYYY/M/D"));
    assert_eq!(
      simplified_chinese.number_format_code(22),
      Some("YYYY/M/D h:mm")
    );
    assert_eq!(english_gb.number_format_code(14), Some("DD/MM/YYYY"));
    assert_eq!(english.number_format_code(14), Some("M/D/YYYY"));
    assert_eq!(
      simplified_chinese.number_format_code(15),
      Some("[$-0409]d-mmm-yy")
    );
    assert_eq!(
      simplified_chinese.number_format_code(16),
      Some("[$-0409]d-mmm")
    );
    assert_eq!(
      simplified_chinese.number_format_code(17),
      Some("[$-0409]mmm-yy")
    );
  }

  #[test]
  fn drawing_text_inherits_the_workbook_minor_latin_theme_font() {
    let catalog = StylesCatalog::default();

    let style = catalog.default_drawing_text_style();

    assert_eq!(style.font_family.as_deref(), Some("Calibri"));
    assert!(style.use_windows_font_metrics);
  }

  #[test]
  fn nondefault_direct_font_color_has_precedence_over_table_formatting() {
    let black = RgbColor { r: 0, g: 0, b: 0 };
    let dark_gray = RgbColor {
      r: 0x26,
      g: 0x26,
      b: 0x26,
    };
    let cell_format = |font_id| CellFormatRecord {
      number_format_id: None,
      font_id: Some(font_id),
      fill_id: None,
      border_id: None,
      style_xf_id: None,
      quote_prefix: false,
      pivot_button: false,
      apply_number_format: false,
      apply_font: true,
      apply_fill: false,
      apply_border: false,
      apply_alignment: false,
      apply_protection: false,
      has_alignment: false,
      alignment: None,
    };
    let catalog = StylesCatalog {
      cell_xfs: vec![cell_format(0), cell_format(1)],
      font_records: vec![
        FontRecord {
          color: Some(black),
          ..FontRecord::default()
        },
        FontRecord {
          color: Some(dark_gray),
          ..FontRecord::default()
        },
      ],
      ..StylesCatalog::default()
    };

    assert_eq!(catalog.direct_nondefault_font_color_for_cell(Some(0)), None);
    assert_eq!(
      catalog.direct_nondefault_font_color_for_cell(Some(1)),
      Some(dark_gray)
    );
  }

  #[test]
  fn direct_cell_format_delta_distinguishes_default_ids_from_alignment() {
    let baseline = CellFormatRecord {
      number_format_id: None,
      font_id: None,
      fill_id: None,
      border_id: None,
      style_xf_id: None,
      quote_prefix: false,
      pivot_button: false,
      apply_number_format: true,
      apply_font: true,
      apply_fill: true,
      apply_border: true,
      apply_alignment: true,
      apply_protection: true,
      has_alignment: false,
      alignment: None,
    };
    let direct_format = |alignment: Option<AlignmentRecord>| CellFormatRecord {
      number_format_id: Some(0),
      font_id: Some(0),
      fill_id: Some(0),
      border_id: Some(0),
      style_xf_id: Some(0),
      quote_prefix: false,
      pivot_button: false,
      apply_number_format: false,
      apply_font: false,
      apply_fill: true,
      apply_border: false,
      apply_alignment: alignment.is_some(),
      apply_protection: false,
      has_alignment: alignment.is_some(),
      alignment,
    };
    let catalog = StylesCatalog {
      style_xfs: vec![baseline],
      cell_xfs: vec![
        // Job Source style 16: explicit zero ids and applyFill are equivalent
        // to the parent Normal XF.
        direct_format(None),
        // Location style 120 and Top Five style 19 each own a real alignment
        // delta. The page-axis selector decides which one can retain a page.
        direct_format(Some(AlignmentRecord {
          wrap_text: true,
          ..AlignmentRecord::default()
        })),
        direct_format(Some(AlignmentRecord {
          horizontal: Some(x::HorizontalAlignmentValues::Center),
          ..AlignmentRecord::default()
        })),
      ],
      ..StylesCatalog::default()
    };

    assert!(!catalog.direct_cell_format_differs_from_parent(0));
    assert!(catalog.direct_cell_format_differs_from_parent(1));
    assert!(catalog.direct_cell_format_differs_from_parent(2));
  }

  #[test]
  fn missing_theme_uses_the_saved_office_minor_font_for_simplified_chinese() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    for (version, document_language, expected_face, expected_column_face) in [
      (None, "zh-CN", "DengXian", "Calibri"),
      (Some(0), "zh-CN", "DengXian", "Calibri"),
      (Some(123_820), "zh-CN", "SimSun", "SimSun"),
      (Some(124_226), "zh-CN", "SimSun", "SimSun"),
      (Some(166_925), "zh-CN", "DengXian", "Calibri"),
      (Some(123_820), "en-US", "Calibri", "Calibri"),
    ] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let properties = version.map_or_else(String::new, |version| {
        format!(r#"<workbookPr defaultThemeVersion="{version}"/>"#)
      });
      let workbook_xml = format!(
        r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          {properties}<sheets/>
        </workbook>"#
      );
      workbook
        .set_data(&mut package, workbook_xml.into_bytes())
        .unwrap();
      let styles = workbook
        .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
        .unwrap();
      let style_xml = br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts count="2"><font><sz val="11"/><name val="Calibri"/><scheme val="minor"/></font>
        <font><sz val="11"/><name val="Calibri"/></font></fonts>
        <cellStyleXfs count="1"><xf fontId="0"/></cellStyleXfs>
        <cellXfs count="2"><xf fontId="0" xfId="0"/><xf fontId="1" xfId="0" applyFont="1"/></cellXfs>
        <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles>
      </styleSheet>"#;
      styles.set_data(&mut package, style_xml.to_vec()).unwrap();
      let locales = OfficeLocaleContext::new(Some("fr-CA"), Some("zh-CN"), Some(document_language));
      let catalog = StylesCatalog::from_workbook_part(&package, &workbook, &locales).unwrap();

      assert_eq!(
        catalog.default_font_text_style().font_family.as_deref(),
        Some(expected_face)
      );
      assert_eq!(
        catalog.text_style_for_cell(Some(1)).font_family.as_deref(),
        Some("Calibri")
      );
      assert_eq!(
        catalog
          .document_font_text_style_for_column_width()
          .unwrap()
          .font_family
          .as_deref(),
        Some(expected_column_face)
      );
    }
  }

  #[test]
  fn missing_theme_replaces_only_theme_backed_normal_font_column_metrics() {
    let missing_normal = StylesCatalog {
      implicit_minor_theme: Some(ImplicitMinorTheme::ApplicationDefault),
      ..StylesCatalog::default()
    };
    assert!(missing_normal.column_width_uses_implicit_minor_theme());

    let explicit = StylesCatalog {
      font_records: vec![FontRecord {
        name: Some(Arc::from("Calibri")),
        size_pt: Some(OrderedF64::new(11.0)),
        ..FontRecord::default()
      }],
      implicit_minor_theme: Some(ImplicitMinorTheme::ApplicationDefault),
      ..StylesCatalog::default()
    };
    assert!(!explicit.column_width_uses_implicit_minor_theme());

    let themed = StylesCatalog {
      font_records: vec![FontRecord {
        name: Some(Arc::from("Calibri")),
        size_pt: Some(OrderedF64::new(11.0)),
        scheme: x::FontSchemeValues::Minor,
        ..FontRecord::default()
      }],
      ..explicit
    };
    assert!(themed.column_width_uses_implicit_minor_theme());
  }

  #[test]
  fn workbook_without_a_styles_part_uses_the_application_default_font() {
    let catalog = StylesCatalog {
      theme_minor_east_asian: Some(Arc::from("DengXian")),
      implicit_minor_theme: Some(ImplicitMinorTheme::ApplicationDefault),
      ..StylesCatalog::default()
    };

    let style = catalog.default_font_text_style();

    assert_eq!(style.font_family.as_deref(), Some("DengXian"));
    assert_eq!(style.east_asia_font_family.as_deref(), Some("DengXian"));
  }

  #[test]
  fn explicit_column_width_keeps_the_stored_normal_font_snapshot() {
    let catalog = StylesCatalog {
      font_records: vec![FontRecord {
        name: Some(Arc::from("Calibri")),
        scheme: x::FontSchemeValues::Minor,
        ..FontRecord::default()
      }],
      theme_minor_east_asian: Some(Arc::from("DengXian")),
      implicit_minor_theme: Some(ImplicitMinorTheme::ApplicationDefault),
      ..StylesCatalog::default()
    };

    assert_eq!(
      catalog.default_font_text_style().font_family.as_deref(),
      Some("DengXian")
    );
    assert_eq!(
      catalog
        .document_font_text_style_for_column_width()
        .unwrap()
        .font_family
        .as_deref(),
      Some("Calibri")
    );
  }

  #[test]
  fn missing_default_font_keeps_unit_converter_digit_fallback() {
    let catalog = StylesCatalog::default();

    assert!(
      catalog
        .document_font_text_style_for_column_width()
        .is_none()
    );
  }

  #[test]
  fn calibri_application_column_profile_requires_the_normal_style_font() {
    let theme_fonts = ThemeFontScheme {
      minor_latin: Some("Calibri".to_owned()),
      ..ThemeFontScheme::default()
    };
    let calibri = StylesCatalog {
      font_records: vec![FontRecord {
        name: Some(Arc::from("Calibri")),
        size_pt: Some(OrderedF64::new(11.0)),
        scheme: x::FontSchemeValues::Minor,
        ..FontRecord::default()
      }],
      theme_fonts: Some(theme_fonts.clone()),
      ..StylesCatalog::default()
    };
    let arial = StylesCatalog {
      font_records: vec![FontRecord {
        name: Some(Arc::from("Arial")),
        size_pt: Some(OrderedF64::new(11.0)),
        ..FontRecord::default()
      }],
      theme_fonts: Some(theme_fonts),
      ..StylesCatalog::default()
    };

    assert!(calibri.normal_style_uses_calibri_11_minor_theme());
    assert!(!arial.normal_style_uses_calibri_11_minor_theme());
  }
}
