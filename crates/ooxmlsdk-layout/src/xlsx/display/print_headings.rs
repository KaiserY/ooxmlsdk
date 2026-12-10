use crate::common::fixed_output_device::PageCoordinates;
use crate::model::{PageItem, RgbColor, TextStyle};
use crate::text_metrics::TextMetrics;
use crate::units;

use super::super::worksheet::{CellRange, CellRect, printer_font_vertical_metrics};
use super::{
  CalcPrintPage, XLSX_GRID_DOT_PT, column_label, effective_repeated_columns,
  effective_repeated_rows, fixed_output_content_scale, fixed_output_device, styled_header_text,
};

const HEADING_RULE_PT: f32 = 8.0 * XLSX_GRID_DOT_PT;

pub(super) fn render(
  items: &mut Vec<PageItem>,
  page: &CalcPrintPage<'_>,
  area: CellRange,
  body: CellRect,
  paper: CellRect,
  mut font: TextStyle,
  text_metrics: &mut TextMetrics,
) {
  let scale = fixed_output_content_scale(page.zoom, page.paper_scale_percent);
  super::super::text::scale_text_style_for_fixed_output(&mut font, scale);
  font.bold = false;
  font.italic = false;
  font.color = RgbColor { r: 0, g: 0, b: 0 };
  font.kerning_minimum_size_pt = Some(f32::INFINITY);

  let baseline_shift = font.baseline_shift_pt;
  font.baseline_shift_pt = 0.0;
  let descent = printer_font_vertical_metrics(&font, 0, text_metrics).map_or_else(
    || text_metrics.vertical_metrics(&font).descent_pt,
    |metrics| metrics.descent_px * XLSX_GRID_DOT_PT,
  );
  let rtl = page.sheet.right_to_left();
  let snap = units::quantize_points_to_office_print_grid;
  let (x, y) = fixed_output_device::printer_page_origin(body.x_pt, body.y_pt);
  let right = x + snap(body.width_pt);
  let bottom = y + snap(body.height_pt);
  let (width, height) = page.heading_size_pt;
  let label_left = if rtl { right } else { x - width };
  let divider = if rtl { right } else { x };
  let header_top = y - height;
  let device = PageCoordinates::for_standard_size(paper.width_pt, paper.height_pt);
  let draft = page.page_settings.draft;
  let rule = |items: &mut Vec<PageItem>, vertical, coordinate, start, end| {
    if draft {
      return;
    }
    fixed_output_device::push_print_grid_band(
      items,
      device.as_ref(),
      vertical,
      snap(coordinate),
      snap(start),
      snap(end),
      HEADING_RULE_PT,
    );
  };
  let rule_inset = HEADING_RULE_PT - XLSX_GRID_DOT_PT;
  rule(items, true, divider, y + rule_inset, bottom + rule_inset);
  rule(items, false, y, x + HEADING_RULE_PT, right + rule_inset);

  let mut edge = divider;
  let sign = if rtl { -1.0 } else { 1.0 };
  for range in effective_repeated_columns(page).into_iter().chain([area]) {
    for column in range.start.col..=range.end.col {
      let extent = page
        .sheet
        .fixed_output_column_range_width_pt(column, column, scale);
      if extent <= 0.0 {
        continue;
      }
      let center = edge + sign * extent * 0.5;
      rule(
        items,
        true,
        edge,
        header_top + rule_inset,
        y + 6.0 * XLSX_GRID_DOT_PT,
      );
      push_label(
        items,
        column_label(column),
        (center, y - descent + baseline_shift),
        &font,
        rtl,
        text_metrics,
      );
      edge += sign * extent;
    }
  }

  // Draft keeps the heading frame's space and prints only column labels.
  if draft {
    return;
  }
  let (rule_start, rule_end) = if rtl {
    (
      label_left - 6.0 * XLSX_GRID_DOT_PT,
      label_left + width - XLSX_GRID_DOT_PT,
    )
  } else {
    (label_left + HEADING_RULE_PT, x + rule_inset)
  };
  let mut edge = y;
  for range in effective_repeated_rows(page).into_iter().chain([area]) {
    for row in range.start.row..=range.end.row {
      let extent = page.sheet.fixed_output_row_height_pt(row, scale);
      if extent <= 0.0 {
        continue;
      }
      rule(items, false, edge, rule_start, rule_end);
      edge += extent;
      // Row numbers follow the bottom edge of tall and wrapped rows.
      let baseline = edge - descent - 4.0 * XLSX_GRID_DOT_PT + baseline_shift;
      push_label(
        items,
        row.to_string(),
        (label_left + width * 0.5, baseline),
        &font,
        rtl,
        text_metrics,
      );
    }
  }
}

fn push_label(
  items: &mut Vec<PageItem>,
  label: String,
  (center, baseline): (f32, f32),
  font: &TextStyle,
  rtl: bool,
  text_metrics: &mut TextMetrics,
) {
  let advances = text_metrics.excel_unrotated_character_advances_pt(&label, font);
  let label_width = advances.as_ref().map_or_else(
    || text_metrics.measure_text(&label, font),
    |advances| advances.iter().sum::<f32>(),
  );
  let phase = if rtl {
    // The mirrored heading measures from the leading glyph cell.
    let first_advance = advances.as_ref().and_then(|widths| widths.first()).copied();
    -HEADING_RULE_PT - first_advance.unwrap_or(0.0) * 0.5
  } else {
    HEADING_RULE_PT
  };
  let mut style = font.clone();
  style.semantic_character_advances_pt = advances;
  let mut item = styled_header_text(center - label_width * 0.5 + phase, 0.0, label, style);
  if let PageItem::Text(text) = &mut item {
    text.y_pt = baseline - fixed_output_device::cell_text_baseline_offset(text, text_metrics);
  }
  items.push(item);
}
