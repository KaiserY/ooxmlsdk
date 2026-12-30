use ooxmlsdk::schemas::schemas_microsoft_com_office_drawing_2012_chart_style as cs;
use ooxmlsdk::schemas::schemas_microsoft_com_office_drawing_2014_chartex as cx;

use crate::model::{PageItem, TextStyle};
use crate::pptx::chart::ChartFrame;
use crate::render::chartex::{
  self as shared_chartex, ChartExHost, ChartExRenderOptions, ChartExStyleResources, ChartExTheme,
};

use super::import::ExcelImport;
use super::worksheet::{CellAddress, CellRange, CellRect};

pub(crate) fn lower_extended_chart(
  import: &ExcelImport,
  chart_space: &cx::ChartSpace,
  frame: CellRect,
  chart_styles: &[cs::ChartStyle],
  color_styles: &[cs::ColorStyle],
) -> Vec<PageItem> {
  let mut title_style = import.styles.default_chart_text_style();
  title_style.font_size_pt = 14.0;
  title_style.bold = true;
  let mut label_style = import.styles.default_chart_text_style();
  label_style.font_size_pt = 9.0;
  let ui_language = import.styles.output_ui_language();
  let mut resolver = |formula: &str, direction| defined_levels(import, formula, direction);
  shared_chartex::lower_extended_chart(
    chart_space,
    ChartExRenderOptions {
      host: ChartExHost::Excel,
      frame: ChartFrame {
        x_pt: frame.x_pt,
        y_pt: frame.y_pt,
        width_pt: frame.width_pt,
        height_pt: frame.height_pt,
      },
      title_style,
      label_style,
      ui_language: Some(ui_language),
      theme: xlsx_theme(import),
      resources: ChartExStyleResources {
        chart_styles,
        color_styles,
      },
    },
    Some(&mut resolver),
  )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_extended_chart_cached_with_resources(
  chart_space: &cx::ChartSpace,
  frame: ChartFrame,
  title_style: TextStyle,
  label_style: TextStyle,
  ui_language: Option<&str>,
  host: ChartExHost,
  theme: ChartExTheme,
  chart_styles: &[cs::ChartStyle],
  color_styles: &[cs::ColorStyle],
) -> Vec<PageItem> {
  shared_chartex::lower_extended_chart(
    chart_space,
    ChartExRenderOptions {
      host,
      frame,
      title_style,
      label_style,
      ui_language,
      theme,
      resources: ChartExStyleResources {
        chart_styles,
        color_styles,
      },
    },
    None,
  )
}

fn xlsx_theme(import: &ExcelImport) -> ChartExTheme {
  let defaults = ChartExTheme::default();
  ChartExTheme {
    light1: import.styles.theme_color(0, 0.0).unwrap_or(defaults.light1),
    dark1: import.styles.theme_color(1, 0.0).unwrap_or(defaults.dark1),
    light2: import.styles.theme_color(2, 0.0).unwrap_or(defaults.light2),
    dark2: import.styles.theme_color(3, 0.0).unwrap_or(defaults.dark2),
    accents: std::array::from_fn(|index| {
      import
        .styles
        .theme_color(4 + index as u32, 0.0)
        .unwrap_or(defaults.accents[index])
    }),
    hyperlink: import
      .styles
      .theme_color(10, 0.0)
      .unwrap_or(defaults.hyperlink),
    followed_hyperlink: import
      .styles
      .theme_color(11, 0.0)
      .unwrap_or(defaults.followed_hyperlink),
  }
}

fn defined_levels<'a>(
  import: &'a ExcelImport,
  name_or_formula: &str,
  direction: cx::FormulaDirection,
) -> Option<Vec<Vec<&'a str>>> {
  let formula = import
    .defined_names
    .records
    .iter()
    .find(|record| record.name == name_or_formula)
    .map_or(name_or_formula, |record| record.formula.as_str());
  let sheet_name = formula
    .rsplit_once('!')
    .map(|(sheet, _)| sheet.trim_matches('\''));
  let sheet = sheet_name
    .and_then(|name| import.sheets.iter().find(|sheet| sheet.name == name))
    .or_else(|| import.sheets.first())?;
  let range = CellRange::parse_a1_range(formula)?;
  Some(range_levels(range, direction, |address| {
    sheet
      .cell_at(address)
      .map(|cell| cell.value_text())
      .unwrap_or_default()
  }))
}

fn range_levels<'a>(
  range: CellRange,
  direction: cx::FormulaDirection,
  cell: impl Fn(CellAddress) -> &'a str,
) -> Vec<Vec<&'a str>> {
  let rows = range.start.row..=range.end.row;
  let cols = range.start.col..=range.end.col;
  let (levels, points) = match direction {
    cx::FormulaDirection::Row => (rows, cols),
    cx::FormulaDirection::Col => (cols, rows),
  };
  levels
    .map(|level| {
      points
        .clone()
        .map(|point| {
          let (row, col) = match direction {
            cx::FormulaDirection::Row => (level, point),
            cx::FormulaDirection::Col => (point, level),
          };
          cell(CellAddress { col, row })
        })
        .collect()
    })
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn formula_direction_preserves_the_orientation_and_offset_of_the_range() {
    let range = CellRange {
      start: CellAddress { row: 4, col: 2 },
      end: CellAddress { row: 5, col: 4 },
    };
    let values = [["a", "b", "c"], ["d", "e", "f"]];
    let cell =
      |address: CellAddress| values[(address.row - 4) as usize][(address.col - 2) as usize];
    assert_eq!(
      range_levels(range, cx::FormulaDirection::Col, cell),
      [["a", "d"], ["b", "e"], ["c", "f"]]
    );
    assert_eq!(range_levels(range, cx::FormulaDirection::Row, cell), values);
  }
}
