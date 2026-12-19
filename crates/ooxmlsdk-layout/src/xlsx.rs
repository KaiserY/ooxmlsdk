pub(crate) mod chartex;
mod comments;
mod conditional_duplicates;
mod data_model;
mod display;
mod drawing;
mod formula;
mod icon_set;
mod import;
mod legacy;
mod mdx_number_format;
mod model;
pub(crate) mod object_resources;
mod office_web_extension_assets;
mod page_settings;
mod phonetics;
mod pivot;
mod pivot_style;
mod print;
mod query;
mod sheet_conditions;
mod sheet_objects;
mod sheet_relationships;
mod sheet_settings;
mod sheet_view;
mod stock_vector_font;
mod styles;
mod table;
mod text;
mod workbook;
mod workbook_catalog;
mod workbook_settings;
mod worksheet;

use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;

use crate::error::Result;
use crate::options::LayoutOptions;

use import::ExcelImport;

pub use legacy::{layout_binary_workbook, try_layout_excel_flat};

pub(crate) use display::{
  common_transform_from_affine, parse_vml_opacity, parse_vml_ratio,
  recolor_typed_vml_pattern_image, recolor_vml_pattern_image, vml_common_color, vml_common_fill,
  vml_gradient_intermediate_stops, vml_shape_common_fill, vml_shape_common_stroke,
  vml_shape_drawing_paths, vml_tile_phase,
};
pub use model::*;

pub(crate) fn format_spreadsheet_number(value: f64, format_code: &str) -> String {
  // DrawingML chart `c:numFmt` uses the same format-code language as
  // SpreadsheetML cells. Keep one parser for digit placeholders, grouping,
  // literal/currency sections, percentages, scaling commas and scientific
  // notation so DOCX, PPTX and XLSX charts cannot drift from worksheet text.
  print::rendered_number_text(&value.to_string(), Some(format_code), None, false).0
}

pub(crate) fn chart_number_with_spacing(value: f64, format_code: &str) -> Option<String> {
  use print::{NumberFormatLayoutItem, NumberFormatRenderState};

  let parts = print::number_format_layout(
    &value.to_string(),
    format_code,
    NumberFormatRenderState::Number,
  )?;
  let mut label = String::new();
  for part in parts {
    match part {
      NumberFormatLayoutItem::Text(text) => label.push_str(&text),
      // PowerPoint's numeric chart bands and Excel's legacy manual plots
      // use ordinary spaces for underscores and unused question marks.
      NumberFormatLayoutItem::Reserve(_) => label.push(' '),
      NumberFormatLayoutItem::Fill(_) => {}
    }
  }
  Some(label)
}

pub(crate) fn chart_number_format_color(
  value: f64,
  format_code: &str,
) -> Option<crate::model::RgbColor> {
  use ooxmlsdk_formula::calc::number_format::{numeric_section_index, split_sections};

  if !format_code.contains('[') {
    return None;
  }
  let sections = split_sections(format_code);
  let section = sections[numeric_section_index(&sections, value)?];
  let marker = styles::number_format_color_marker(section)?;
  styles::number_format_color(marker, &[])
}

pub fn layout(
  package: &SpreadsheetDocument,
  options: &LayoutOptions,
) -> Result<crate::common::LayoutDocument<'static>> {
  layout_document(package, options)
}

pub fn layout_document(
  package: &SpreadsheetDocument,
  options: &LayoutOptions,
) -> Result<crate::common::LayoutDocument<'static>> {
  let import = ExcelImport::import_document(package, options)?;
  Ok(display::lower_to_layout_document(&import, options))
}

fn normalize_hyperlink_target(target: &str) -> String {
  if target.starts_with("file:///") {
    target.replace('\\', "/")
  } else {
    target.to_string()
  }
}
