mod binary;

use std::collections::HashMap;
use std::ops::Range;

use ooxmlsdk::parts::PartRef;
use ooxmlsdk::parts::pivot_table_part::PivotTablePart;
use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
use ooxmlsdk::schemas::c::PivotSource;
use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;

use super::import::ExcelImport;
use super::print::rendered_number_text_for_locale;
use super::styles::BorderRecord;
use super::styles::StylesCatalog;
use super::styles::TableStyleRecord;
use super::text::{decode_excel_escaped_text, inline_string_text};
use super::workbook::SharedStringModel;
use super::worksheet::{
  CalcRow, CalcSheet, CellAddress, CellRange, OFFICE_WORKSHEET_FONT_DPI, worksheet_row_cells,
};
use crate::error::Result;
use crate::localization::OfficeStringCatalog;
use crate::model::{BorderStyle, RgbColor, TextStyle};
use crate::render::chart::ClusteredColumnChart;
use crate::text_metrics::TextMetrics;
use crate::units::POINTS_PER_INCH;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PivotTableCatalog {
  pub(crate) tables: Vec<PivotTableModel>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PivotTableModel {
  pub(crate) name: String,
  pub(crate) cache_id: u32,
  pub(crate) rebuild_on_load: bool,
  pub(crate) location_reference: String,
  pub(crate) printable_location_reference: String,
  pub(crate) output_geometry: PivotOutputGeometry,
  pub(crate) first_header_row: u32,
  pub(crate) first_data_row: u32,
  pub(crate) first_data_column: u32,
  pub(crate) calculated_only_data_fields: bool,
  pub(crate) data_layout_axis: PivotDataLayoutAxis,
  pub(crate) style_name: Option<String>,
  pub(crate) style_show_row_headers: bool,
  pub(crate) style_show_column_headers: bool,
  pub(crate) style_show_row_stripes: bool,
  pub(crate) style_show_column_stripes: bool,
  pub(crate) style_show_last_column: bool,
  pub(crate) pivot_fields: usize,
  pub(crate) row_fields: usize,
  pub(crate) column_fields: usize,
  pub(crate) page_fields: usize,
  pub(crate) data_fields: usize,
  pub(crate) filters: usize,
  pub(crate) formats: usize,
  pub(crate) compact: bool,
  olap_cache: bool,
  column_field_indents: Vec<u32>,
  column_subheading_spans: Vec<Vec<Range<u32>>>,
  item_print_titles: bool,
  row_field_layouts: Vec<PivotAxisFieldLayout>,
  zero_compact_indent: bool,
  pub(crate) row_grand_totals: bool,
  pub(crate) column_grand_totals: bool,
  pub(crate) data_caption: String,
  pub(crate) grand_total_caption: Option<String>,
  pub(crate) row_header_caption: Option<String>,
  pub(crate) column_header_caption: Option<String>,
  pub(crate) missing_caption: Option<String>,
  pub(crate) show_missing: bool,
  pub(crate) error_caption: Option<String>,
  pub(crate) show_error: bool,
  pub(crate) row_field_indexes: Vec<i32>,
  generated_blank_row_fields: Vec<usize>,
  pub(crate) column_field_indexes: Vec<i32>,
  pub(crate) row_field_names: Vec<String>,
  pub(crate) column_field_names: Vec<String>,
  pub(crate) row_field_number_format_ids: Vec<Option<u32>>,
  pub(crate) column_field_number_format_ids: Vec<Option<u32>>,
  pub(crate) data_field_names: Vec<String>,
  data_field_number_format_ids: Vec<Option<u32>>,
  pub(crate) data_cell_text_overrides: Vec<PivotDataCellTextOverride>,
  pub(crate) worksheet_report: Option<WorksheetPivotReport>,
  worksheet_refresh: HashMap<CellAddress, WorksheetPivotValue>,
  pub(crate) page_field_models: Vec<PivotPageFieldModel>,
  format_models: Vec<PivotTableFormatModel>,
  format_item_names: Vec<Vec<String>>,
  pub(crate) format_row_lines: Vec<PivotFormatLineData>,
  pub(crate) format_column_lines: Vec<PivotFormatLineData>,
  pub(crate) builtin_frame_ranges: Vec<PivotFrameRange>,
  pub(crate) has_cache_definition_part: bool,
  pub(crate) has_extensions: bool,
  pub(crate) flag_count: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PivotPageFieldModel {
  pub(crate) field_name: String,
  pub(crate) value: PivotPageFieldValue,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PivotDataCellTextOverride {
  pub(crate) address: CellAddress,
  pub(crate) text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WorksheetPivotReport {
  pub(crate) range: CellRange,
  pub(crate) data_start: CellAddress,
  pub(crate) row_field: String,
  pub(crate) data_source_field: String,
  pub(crate) grand_total_row: Option<u32>,
  autofit_columns: bool,
  row_header_dropdown: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum WorksheetPivotValue {
  Caption(String),
  Number(f64),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PivotPageFieldValue {
  All,
  Multiple,
  Member(String),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PivotOutputGeometry {
  pub(crate) whole_range: CellRange,
  pub(crate) table_range: CellRange,
  pub(crate) result_range: CellRange,
  pub(crate) output_start: CellAddress,
  pub(crate) table_start: CellAddress,
  pub(crate) data_start: CellAddress,
  pub(crate) row_field_columns: u32,
  pub(crate) column_field_rows: u32,
  pub(crate) header_rows: u32,
  pub(crate) data_rows: u32,
  pub(crate) data_columns: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PivotTableFormatModel {
  format_id: u32,
  kind: PivotTableFormatKind,
  selections: Vec<PivotTableFormatSelection>,
  selection_count: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PivotTableFormatKind {
  Data,
  Label,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PivotTableFormatSelection {
  dimension: i32,
  item_indexes: Vec<u32>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PivotBuiltinCellStyle {
  pub(crate) fill: Option<RgbColor>,
  pub(crate) text_color: Option<RgbColor>,
  pub(crate) bold: bool,
  pub(crate) left_align: bool,
  pub(crate) cached_report: bool,
  indent_level: u32,
  pub(crate) olap_report: bool,
  zero_compact_indent: bool,
  pub(crate) cached_indent: Option<CachedPivotIndent>,
  pub(crate) borders: BorderRecord,
  pub(crate) border_precedence: Option<PivotBorderPrecedence>,
  differential_format_ids: [Option<u32>; 28],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CachedPivotIndent {
  NoDrill,
  Drill,
  WideDrill,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PivotBorderPrecedence {
  pub(crate) table_start: CellAddress,
  pub(crate) sides: [u8; 4],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PivotRenderGeometry {
  pub(crate) whole_range: CellRange,
  pub(crate) table_range: CellRange,
  pub(crate) result_range: CellRange,
  pub(crate) data_start: CellAddress,
}

impl PivotRenderGeometry {
  fn page_field_column(self, page_fields: usize, column_offset: u32) -> Option<CellRange> {
    let last_row_offset = u32::try_from(page_fields.checked_sub(1)?).unwrap_or(u32::MAX);
    let start = CellAddress {
      col: self.whole_range.start.col + column_offset,
      row: self.whole_range.start.row,
    };
    Some(CellRange::new(
      start,
      CellAddress {
        row: start.row.saturating_add(last_row_offset),
        ..start
      },
    ))
  }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PivotFormatLineData {
  line: u32,
  position: u32,
  field_position: usize,
  indent_level: u32,
  grand_total: bool,
  fields: Vec<PivotFormatFieldData>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct PivotAxisFieldLayout {
  offset: u32,
  packed_levels: u32,
  show_drill: bool,
}

impl PivotAxisFieldLayout {
  fn indent_level(self) -> u32 {
    self.packed_levels + u32::from(self.show_drill)
  }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PivotFormatFieldData {
  dimension: i32,
  index: i32,
  is_member: bool,
  subtotal: bool,
  continues: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PivotFrameRange {
  range: CellRange,
  horizontal_inner: bool,
  field_frame: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PivotFormatAxis {
  Row,
  Column,
}

const PIVOT_FORMAT_DATA_DIMENSION: i32 = -2;

#[derive(Clone, Debug)]
enum PivotCacheItemValue {
  Empty,
  String(String),
  Value(f64),
  Boolean(bool),
  DateTime { serial: f64, text: String },
  Error(String),
}

impl PivotCacheItemValue {
  fn text(&self) -> String {
    match self {
      Self::Empty => String::new(),
      Self::String(text) | Self::Error(text) => text.clone(),
      Self::DateTime { text, .. } => text.clone(),
      Self::Value(value) => format_pivot_cache_number(*value),
      Self::Boolean(value) => {
        if *value {
          "TRUE".to_string()
        } else {
          "FALSE".to_string()
        }
      }
    }
  }

  fn is_empty(&self) -> bool {
    matches!(self, Self::Empty)
  }
}

impl PartialEq for PivotCacheItemValue {
  fn eq(&self, other: &Self) -> bool {
    match (self, other) {
      (Self::Empty, Self::Empty) => true,
      (Self::String(left), Self::String(right)) | (Self::Error(left), Self::Error(right)) => {
        left == right
      }
      (Self::Value(left), Self::Value(right)) => (left - right).abs() <= f64::EPSILON,
      (Self::DateTime { serial: left, .. }, Self::DateTime { serial: right, .. }) => {
        (left - right).abs() <= f64::EPSILON
      }
      (Self::Boolean(left), Self::Boolean(right)) => left == right,
      _ => false,
    }
  }
}

impl Eq for PivotCacheItemValue {}

pub(crate) fn rebuilt_pivot_format_id_for_address(
  sheet: &CalcSheet,
  address: CellAddress,
) -> Option<u32> {
  let mut format_id = None;
  for pivot in &sheet.resources.pivot_tables.tables {
    let geometry = &pivot.output_geometry;
    if pivot.format_models.is_empty() || !geometry.table_range.contains(address) {
      continue;
    }
    let kind = if geometry.result_range.contains(address) {
      PivotTableFormatKind::Data
    } else {
      PivotTableFormatKind::Label
    };
    let row_line = pivot_format_axis_line_at(
      &pivot.format_row_lines,
      geometry.data_start.row,
      address.row,
    );
    let column_line = pivot_format_axis_line_at(
      &pivot.format_column_lines,
      geometry.data_start.col,
      address.col,
    );
    for format in &pivot.format_models {
      if format.kind == kind
        && pivot_format_selection_matches(pivot, format, address, row_line, column_line)
      {
        format_id = Some(format.format_id);
      }
    }
  }
  format_id
}

pub(crate) fn pivot_table_contains_address(sheet: &CalcSheet, address: CellAddress) -> bool {
  sheet
    .resources
    .pivot_tables
    .tables
    .iter()
    .any(|pivot| pivot_render_geometry(pivot).table_range.contains(address))
}

pub(super) fn chart_pivot_table<'book, 'chart>(
  import: &'book ExcelImport,
  source: &'chart PivotSource,
) -> Option<(&'book PivotTableModel, &'chart str)> {
  let (sheet_reference, table_name) = source.pivot_table_name.rsplit_once('!')?;
  let (workbook, sheet_name) = sheet_reference
    .trim_matches('\'')
    .strip_prefix('[')?
    .split_once(']')?;
  let sheet_name = sheet_name.replace("''", "'");
  let table = import
    .sheets
    .iter()
    .find(|sheet| sheet.name.eq_ignore_ascii_case(&sheet_name))?
    .resources
    .pivot_tables
    .tables
    .iter()
    .find(|table| table.name.eq_ignore_ascii_case(table_name))?;
  Some((table, workbook))
}

pub(super) fn pivot_chart_has_no_assigned_fields(
  import: &ExcelImport,
  source: &PivotSource,
) -> bool {
  // Excel resolves the local table even after the workbook has been renamed.
  // Assigning a report filter alone suppresses the empty chart instructions.
  chart_pivot_table(import, source).is_some_and(|(pivot, _)| {
    pivot.row_fields == 0
      && pivot.column_fields == 0
      && pivot.page_fields == 0
      && pivot.data_fields == 0
  })
}

pub(super) fn localize_pivot_chart_empty_members(
  import: &ExcelImport,
  chart: &mut ClusteredColumnChart<'_>,
  chart_language: Option<&str>,
) {
  let stored = OfficeStringCatalog::for_ui_language(chart_language).excel_pivot_blank();
  let localized = OfficeStringCatalog::for_ui_language(Some(import.styles.output_ui_language()))
    .excel_pivot_blank();
  if stored == localized {
    return;
  }
  let Some((hierarchy, source)) = chart.category_hierarchy.as_mut().zip(chart.pivot_source) else {
    return;
  };
  let Some((pivot, workbook)) = chart_pivot_table(import, source) else {
    return;
  };
  if import
    .source_file_name
    .as_deref()
    .and_then(|name| name.rsplit(['/', '\\']).next())
    .is_some_and(|name| !name.eq_ignore_ascii_case(workbook))
  {
    return;
  }
  let level_count = hierarchy.levels.len();
  if level_count != pivot.row_field_indexes.len() {
    return;
  }
  // The chart cache stores leaf-first levels. The PivotTable's row fields
  // are ordered from the outer heading to its innermost member.
  let mut leaf_changed = false;
  for field in &pivot.generated_blank_row_fields {
    let level = level_count - 1 - field;
    for group in &mut hierarchy.levels[level].groups {
      if group.text == stored {
        localized.clone_into(&mut group.text);
        leaf_changed |= level == 0;
      }
    }
  }
  if leaf_changed {
    chart.categories = hierarchy.expanded_level(0);
  }
}

pub(crate) fn pivot_builtin_style_for_address(
  sheet: &CalcSheet,
  styles: &StylesCatalog,
  address: CellAddress,
  title_field: Option<PivotPrintTitleField>,
) -> PivotBuiltinCellStyle {
  let Some((pivot, geometry)) = sheet
    .resources
    .pivot_tables
    .tables
    .iter()
    .map(|pivot| (pivot, pivot_render_geometry(pivot)))
    .find(|(pivot, geometry)| {
      // A page-field value can extend past a one-column report body.
      geometry.whole_range.contains(address)
        || geometry
          .page_field_column(pivot.page_fields, 1)
          .is_some_and(|range| range.contains(address))
    })
  else {
    return PivotBuiltinCellStyle::default();
  };
  if pivot.row_fields == 0
    && pivot.column_fields == 0
    && pivot.page_fields == 0
    && pivot.data_fields == 0
  {
    // Excel retains an empty report's placeholder cell borders, but does
    // not apply its named style, including whole-table fills and stripes.
    // Cache fields alone do not make report regions; a page-only report,
    // however, still has styled filter labels/values.
    return PivotBuiltinCellStyle::default();
  }
  let mut style =
    pivot_named_style_for_address(pivot, styles, geometry, address).unwrap_or_else(|| {
      if pivot.rebuild_on_load {
        pivot_fallback_style_for_address(pivot, geometry, address)
      } else {
        // The cached report carries the worksheet's persisted cell styles.
        PivotBuiltinCellStyle::default()
      }
    });
  let inside_report = geometry.table_range.contains(address);
  style.olap_report = pivot.olap_cache && inside_report;
  style.cached_report = !pivot.rebuild_on_load && inside_report;
  let repeated_row_field = title_field.and_then(PivotPrintTitleField::row);
  if pivot.data_fields > 0
    && pivot.style_name.as_deref() == Some("PivotStyleLight16")
    && pivot_grand_total_row_at_address(pivot, geometry, address)
  {
    // ScDPOutput::HeaderCell applies its result style to a generated grand
    // total row. A label-only PivotTable has no result cells and does not get
    // that bold result layer.
    style.bold = true;
  }
  if pivot.rebuild_on_load
    || pivot.style_name.is_some()
    || pivot.olap_cache
    || title_field.is_some()
  {
    style.left_align |=
      title_field.is_some() || pivot_label_line_at_address(pivot, geometry, address);
    style.indent_level = repeated_row_field
      .and_then(|field| pivot.row_field_layouts.get(field))
      .map(|layout| layout.indent_level())
      .unwrap_or_else(|| pivot_label_indent_level_at_address(pivot, geometry, address));
    style.zero_compact_indent =
      styles.has_explicit_ui_language() && pivot.zero_compact_indent && style.indent_level > 0;
  }
  style.cached_indent = match title_field {
    Some(PivotPrintTitleField::Column(level)) => {
      cached_pivot_column_indent(pivot, geometry, address, Some(level))
    }
    _ => cached_pivot_row_indent(pivot, geometry, address, repeated_row_field)
      .or_else(|| cached_pivot_column_indent(pivot, geometry, address, None)),
  };
  style
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum PivotPrintTitleField {
  Row(usize),
  Column(usize),
}

impl PivotPrintTitleField {
  pub(crate) fn row(self) -> Option<usize> {
    match self {
      Self::Row(level) => Some(level),
      Self::Column(_) => None,
    }
  }
}

pub(crate) struct PivotItemPrintTitle {
  pub(crate) source: CellAddress,
  pub(crate) target: CellAddress,
  pub(crate) field: PivotPrintTitleField,
}

pub(crate) fn pivot_item_print_titles(
  sheet: &CalcSheet,
  area: CellRange,
) -> Vec<PivotItemPrintTitle> {
  let mut titles = Vec::new();
  for pivot in &sheet.resources.pivot_tables.tables {
    if !pivot.item_print_titles {
      continue;
    }
    let geometry = pivot_render_geometry(pivot);
    if !geometry.table_range.intersects(area) {
      continue;
    }
    if area.start.row > geometry.data_start.row
      && area.start.row <= geometry.table_range.end.row
      && sheet.row_height_pt(area.start.row) > 0.0
    {
      let row = area.start.row;
      let index = (row - geometry.data_start.row) as usize;
      let label_end = pivot
        .format_row_lines
        .get(index)
        .and_then(|line| pivot.row_field_layouts.get(line.field_position))
        .map_or(geometry.data_start.col, |layout| {
          geometry.table_range.start.col.saturating_add(layout.offset)
        });
      // A packed column shows the deepest active caption before a break.
      // Starting with the deepest field also leaves a new label's column
      // to the data already printed on this row.
      let mut previous_column = None;
      for (level, previous) in repeated_pivot_members(&pivot.format_row_lines, index).rev() {
        let Some(layout) = pivot.row_field_layouts.get(level) else {
          continue;
        };
        let col = geometry.table_range.start.col.saturating_add(layout.offset);
        let target = CellAddress { col, row };
        if previous_column == Some(col)
          || col >= label_end.min(geometry.data_start.col)
          || !area.contains(target)
          || sheet.column_width_pt(col) <= 0.0
        {
          continue;
        }
        previous_column = Some(col);
        let source = CellAddress {
          col,
          row: pivot_shifted_axis_line(
            previous.line,
            pivot.output_geometry.data_start.row,
            geometry.data_start.row,
          ),
        };
        titles.push(PivotItemPrintTitle {
          source,
          target,
          field: PivotPrintTitleField::Row(level),
        });
      }
    }
    if area.start.col > geometry.data_start.col
      && let Some(col) = (area.start.col..=area.end.col.min(geometry.table_range.end.col))
        .find(|&col| sheet.column_width_pt(col) > 0.0)
    {
      let index = (col - geometry.data_start.col) as usize;
      for (level, previous) in repeated_pivot_members(&pivot.format_column_lines, index) {
        let row = pivot_column_header_start(pivot, geometry) + level as u32;
        let target = CellAddress { row, col };
        if area.contains(target) && geometry.table_range.contains(target) {
          let source = CellAddress {
            row,
            col: pivot_shifted_axis_line(
              previous.line,
              pivot.output_geometry.data_start.col,
              geometry.data_start.col,
            ),
          };
          titles.push(PivotItemPrintTitle {
            source,
            target,
            field: PivotPrintTitleField::Column(level),
          });
        }
      }
    }
  }
  titles
}

fn repeated_pivot_members(
  lines: &[PivotFormatLineData],
  index: usize,
) -> impl DoubleEndedIterator<Item = (usize, &PivotFormatLineData)> {
  let level_count = lines.get(index).map_or(0, |line| line.field_position);
  (0..level_count).filter_map(move |level| {
    lines[..index]
      .iter()
      .rev()
      .find(|line| {
        line
          .fields
          .get(level)
          .is_some_and(|field| field.is_member && !field.subtotal)
      })
      .map(|line| (level, line))
  })
}

fn pivot_column_header_start(pivot: &PivotTableModel, geometry: PivotRenderGeometry) -> u32 {
  geometry
    .data_start
    .row
    .saturating_sub(pivot.column_field_indexes.len() as u32)
}

impl PivotBuiltinCellStyle {
  /// The previous row still participates in border precedence at a page
  /// break. Its bottom edge may belong to a header or a banded row.
  pub(crate) fn resolve_printed_top_edge(
    &mut self,
    sheet: &CalcSheet,
    styles: &StylesCatalog,
    address: CellAddress,
  ) {
    let Some(rank) = &mut self.border_precedence else {
      return;
    };
    if address.row <= rank.table_start.row {
      return;
    }
    let above = CellAddress {
      row: address.row - 1,
      ..address
    };
    let previous = pivot_builtin_style_for_address(sheet, styles, above, None);
    if let Some(other) = previous.border_precedence
      && other.table_start == rank.table_start
      && other.sides[3] > rank.sides[2]
    {
      self.borders.top = previous.borders.bottom;
      rank.sides[2] = other.sides[3];
    }
  }

  pub(crate) fn preserves_saved_alignment(&self) -> bool {
    // A stored column label with a drillable hierarchy still uses the
    // header's report-owned placement. Terminal labels retain their XF.
    self.cached_report && self.indent_level == 0
  }

  pub(crate) fn has_paint(self) -> bool {
    self.fill.is_some()
      || self.borders.left.is_some()
      || self.borders.right.is_some()
      || self.borders.top.is_some()
      || self.borders.bottom.is_some()
  }

  pub(crate) fn alignment_indent_increment_pt(
    self,
    normal_increment_pt: f32,
    font_size_pt: f32,
  ) -> f32 {
    if self.zero_compact_indent {
      // With a visible drill indentation and an explicit zero compact
      // increment, Excel includes an extra font-sized spacing allowance plus
      // two device dots per authored indent. Arial and SimSun size controls
      // separate this allowance from the Normal font's three-space advance.
      normal_increment_pt
        + crate::units::quantize_points_to_office_print_grid(font_size_pt * 0.28)
        + 2.0 * crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI
    } else {
      normal_increment_pt
    }
  }

  pub(crate) fn text_indent_pt(self, font_size_pt: f32, scale: f32) -> f32 {
    use crate::units;

    if self.indent_level == 0 {
      return 0.0;
    }
    if self.olap_report {
      // The legacy OLAP indicator keeps its slot with printDrill disabled.
      // Native 8/11/14pt controls reserve 60/80/100 unscaled printer dots.
      let screen_em = (font_size_pt / units::POINTS_PER_CSS_PIXEL).round();
      let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
      units::quantize_points_to_office_print_grid(
        self.indent_level as f32 * (screen_em + 1.0) * 5.0 * dot * scale,
      )
    } else {
      // DataPilot spaces packed field levels by 13 logical screen pixels.
      self.indent_level as f32 * 13.0 * units::POINTS_PER_CSS_PIXEL * scale
    }
  }
}

pub(crate) fn apply_builtin_pivot_text_style(
  style: PivotBuiltinCellStyle,
  styles: &StylesCatalog,
  text_style: &mut TextStyle,
) {
  for format_id in style.differential_format_ids.into_iter().flatten() {
    styles.apply_differential_text_style(format_id, text_style);
  }
  if let Some(color) = style.text_color {
    text_style.color = color;
  }
  if style.bold {
    text_style.bold = true;
  }
}

pub(crate) fn pivot_print_address(sheet: &CalcSheet, address: CellAddress) -> Option<CellAddress> {
  for pivot in &sheet.resources.pivot_tables.tables {
    let Some(location) = CellRange::parse_a1_range(&pivot.location_reference) else {
      continue;
    };
    let printable_location = pivot.output_geometry.table_range;
    if !location.contains(address) {
      continue;
    }
    if !pivot.rebuild_on_load {
      // Cached output keeps the worksheet's materialized report in its
      // original geometry, including the label and style regions.
      return Some(address);
    }
    let mut print_address = address;
    if pivot.first_header_row > 1 {
      // clears the persisted pivot cache range and inserts ScDPOutput at the
      // location start. Cached rows before firstHeaderRow are not emitted; the
      // first cached header row maps to ScDPOutput::mnTabStartRow.
      let cached_header_row = location.start.row + pivot.first_header_row - 1;
      if address.row < cached_header_row {
        return None;
      }
      let row_shift = cached_header_row.saturating_sub(pivot.output_geometry.table_start.row);
      print_address.row = address.row.saturating_sub(row_shift);
    }
    let cached_data_start_col = location.start.col + pivot.first_data_column;
    let calc_data_start_col =
      pivot.output_geometry.table_start.col + pivot.output_geometry.row_field_columns;
    if cached_data_start_col > calc_data_start_col {
      let col_shift = cached_data_start_col - calc_data_start_col;
      if print_address.col < location.start.col + col_shift {
        return None;
      }
      print_address.col = print_address.col.saturating_sub(col_shift);
    }
    if pivot.calculated_only_data_fields
      && pivot.data_layout_axis == PivotDataLayoutAxis::Columns
      && print_address.col == location.start.col
      && print_address.row > location.start.row
    {
      let shifted = CellAddress {
        col: print_address.col,
        row: print_address.row - 1,
      };
      return printable_location.contains(shifted).then_some(shifted);
    }
    if !pivot.output_geometry.whole_range.contains(print_address) {
      return None;
    }
    if !pivot.calculated_only_data_fields {
      return Some(print_address);
    }
    let suppress = match pivot.data_layout_axis {
      PivotDataLayoutAxis::Rows => {
        print_address.row > printable_location.start.row
          && print_address.col > printable_location.start.col
      }
      PivotDataLayoutAxis::Columns | PivotDataLayoutAxis::Hidden => {
        print_address.col > printable_location.start.col
          && print_address.row > printable_location.start.row
      }
    };
    return (!suppress).then_some(print_address);
  }
  Some(address)
}

const PIVOT_STYLE_PRECEDENCE: [x::TableStyleValues; 28] = [
  x::TableStyleValues::WholeTable,
  x::TableStyleValues::PageFieldLabels,
  x::TableStyleValues::PageFieldValues,
  x::TableStyleValues::FirstColumnStripe,
  x::TableStyleValues::SecondColumnStripe,
  x::TableStyleValues::FirstRowStripe,
  x::TableStyleValues::SecondRowStripe,
  x::TableStyleValues::LastColumn,
  x::TableStyleValues::FirstColumn,
  x::TableStyleValues::HeaderRow,
  x::TableStyleValues::TotalRow,
  x::TableStyleValues::FirstHeaderCell,
  x::TableStyleValues::LastHeaderCell,
  x::TableStyleValues::FirstTotalCell,
  x::TableStyleValues::LastTotalCell,
  x::TableStyleValues::FirstSubtotalColumn,
  x::TableStyleValues::SecondSubtotalColumn,
  x::TableStyleValues::ThirdSubtotalColumn,
  x::TableStyleValues::BlankRow,
  x::TableStyleValues::FirstSubtotalRow,
  x::TableStyleValues::SecondSubtotalRow,
  x::TableStyleValues::ThirdSubtotalRow,
  x::TableStyleValues::FirstColumnSubheading,
  x::TableStyleValues::SecondColumnSubheading,
  x::TableStyleValues::ThirdColumnSubheading,
  x::TableStyleValues::FirstRowSubheading,
  x::TableStyleValues::SecondRowSubheading,
  x::TableStyleValues::ThirdRowSubheading,
];

pub(crate) fn pivot_render_geometry(pivot: &PivotTableModel) -> PivotRenderGeometry {
  if pivot.rebuild_on_load {
    return PivotRenderGeometry {
      whole_range: pivot.output_geometry.whole_range,
      table_range: pivot.output_geometry.table_range,
      result_range: pivot.output_geometry.result_range,
      data_start: pivot.output_geometry.data_start,
    };
  }
  let table_range = CellRange::parse_a1_range(&pivot.location_reference)
    .unwrap_or(pivot.output_geometry.table_range);
  let data_start = CellAddress {
    col: table_range
      .start
      .col
      .saturating_add(pivot.first_data_column)
      .min(table_range.end.col),
    row: table_range
      .start
      .row
      .saturating_add(pivot.first_data_row)
      .min(table_range.end.row),
  };
  PivotRenderGeometry {
    whole_range: CellRange::new(pivot.output_geometry.output_start, table_range.end),
    table_range,
    result_range: CellRange::new(data_start, table_range.end),
    data_start,
  }
}

impl PivotTableModel {
  pub(super) fn data_number_format_id(&self, address: CellAddress) -> Option<u32> {
    let geometry = pivot_render_geometry(self);
    if !self.rebuild_on_load || !geometry.result_range.contains(address) {
      return None;
    }
    let formats = &self.data_field_number_format_ids;
    let last_field = formats.len().checked_sub(1)?;
    if last_field == 0 || self.data_layout_axis == PivotDataLayoutAxis::Hidden {
      return formats[0];
    }
    let (lines, start, position) = match self.data_layout_axis {
      PivotDataLayoutAxis::Rows => (&self.format_row_lines, geometry.data_start.row, address.row),
      PivotDataLayoutAxis::Columns | PivotDataLayoutAxis::Hidden => (
        &self.format_column_lines,
        geometry.data_start.col,
        address.col,
      ),
    };
    // The values field can repeat for every group and grand total. The saved
    // axis items carry its measure index even when those columns are split
    // across printed pages.
    let index = (self.data_fields == formats.len())
      .then(|| pivot_format_axis_line_at(lines, start, position))
      .flatten()
      .and_then(|line| {
        line
          .fields
          .iter()
          .find(|field| field.dimension == PIVOT_FORMAT_DATA_DIMENSION)
      })
      .and_then(|field| usize::try_from(field.index).ok())
      .unwrap_or_else(|| (position.saturating_sub(start) as usize).min(last_field));
    formats.get(index).copied().flatten()
  }
}

pub(crate) fn pivot_named_style_for_address(
  pivot: &PivotTableModel,
  styles: &StylesCatalog,
  geometry: PivotRenderGeometry,
  address: CellAddress,
) -> Option<PivotBuiltinCellStyle> {
  let name = pivot.style_name.as_deref()?;
  let mut result = PivotBuiltinCellStyle {
    border_precedence: Some(PivotBorderPrecedence {
      table_start: geometry.table_range.start,
      sides: [0; 4],
    }),
    ..PivotBuiltinCellStyle::default()
  };
  if let Some(custom) = styles.table_style(name) {
    apply_custom_pivot_style(&mut result, pivot, styles, custom, geometry, address);
    return Some(result);
  }
  let preset = super::pivot_style::PresetPivotStyle::from_name(name)?;
  for (index, element_type) in PIVOT_STYLE_PRECEDENCE.into_iter().enumerate() {
    let Some(differential) = preset.differential(element_type) else {
      continue;
    };
    let Some(region) =
      pivot_style_element_region(pivot, geometry, address, element_type, (1, 1), (1, 1))
    else {
      continue;
    };
    merge_preset_pivot_differential(
      &mut result,
      styles,
      differential,
      region,
      address,
      pivot_style_border_priority(element_type, index),
    );
  }
  Some(result)
}

fn apply_custom_pivot_style(
  result: &mut PivotBuiltinCellStyle,
  pivot: &PivotTableModel,
  styles: &StylesCatalog,
  style: &TableStyleRecord,
  geometry: PivotRenderGeometry,
  address: CellAddress,
) {
  let row_stripes = pivot_style_stripe_sizes(style, true);
  let column_stripes = pivot_style_stripe_sizes(style, false);
  for (index, element_type) in PIVOT_STYLE_PRECEDENCE.into_iter().enumerate() {
    let Some(element) = style
      .elements
      .iter()
      .find(|element| element.r#type == element_type)
    else {
      continue;
    };
    let Some(region) = pivot_style_element_region(
      pivot,
      geometry,
      address,
      element_type,
      row_stripes,
      column_stripes,
    ) else {
      continue;
    };
    let Some(format_id) = element.format_id else {
      continue;
    };
    merge_custom_pivot_differential(
      result,
      styles,
      format_id,
      region,
      address,
      pivot_style_border_priority(element_type, index),
    );
  }
}

fn pivot_style_border_priority(element_type: x::TableStyleValues, index: usize) -> u8 {
  if element_type == x::TableStyleValues::TotalRow {
    // Excel lets the grand total's rule cover a coincident subtotal rule,
    // even when the subtotal's border is thicker or darker.
    u8::MAX - 1
  } else {
    index as u8 + 1
  }
}

fn pivot_style_stripe_sizes(style: &TableStyleRecord, rows: bool) -> (u32, u32) {
  let (first, second) = if rows {
    (
      x::TableStyleValues::FirstRowStripe,
      x::TableStyleValues::SecondRowStripe,
    )
  } else {
    (
      x::TableStyleValues::FirstColumnStripe,
      x::TableStyleValues::SecondColumnStripe,
    )
  };
  let size = |kind| {
    style
      .elements
      .iter()
      .find(|element| element.r#type == kind)
      .map_or(1, |element| element.size.clamp(1, 9))
  };
  (size(first), size(second))
}

fn pivot_style_element_region(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
  element_type: x::TableStyleValues,
  row_stripes: (u32, u32),
  column_stripes: (u32, u32),
) -> Option<CellRange> {
  let table = geometry.table_range;
  let single_row = |row| {
    CellRange::new(
      CellAddress {
        col: table.start.col,
        row,
      },
      CellAddress {
        col: table.end.col,
        row,
      },
    )
  };
  let single_column = |col| {
    CellRange::new(
      CellAddress {
        col,
        row: table.start.row,
      },
      CellAddress {
        col,
        row: table.end.row,
      },
    )
  };
  let header = (geometry.data_start.row > table.start.row).then(|| {
    CellRange::new(
      table.start,
      CellAddress {
        col: table.end.col,
        row: geometry.data_start.row - 1,
      },
    )
  });
  let row_labels = (geometry.data_start.col > table.start.col).then(|| {
    CellRange::new(
      table.start,
      CellAddress {
        col: geometry.data_start.col - 1,
        row: table.end.row,
      },
    )
  });
  let row_stripe_body = CellRange::new(
    CellAddress {
      col: table.start.col,
      ..geometry.result_range.start
    },
    geometry.result_range.end,
  );
  let region = match element_type {
    x::TableStyleValues::WholeTable if table.contains(address) => Some(table),
    x::TableStyleValues::WholeTable => {
      let labels = geometry.page_field_column(pivot.page_fields, 0)?;
      let values = geometry.page_field_column(pivot.page_fields, 1)?;
      Some(CellRange::new(labels.start, values.end))
    }
    x::TableStyleValues::PageFieldLabels => geometry.page_field_column(pivot.page_fields, 0),
    x::TableStyleValues::PageFieldValues => geometry.page_field_column(pivot.page_fields, 1),
    x::TableStyleValues::FirstColumnStripe if pivot.style_show_column_stripes => {
      pivot_stripe_region(geometry.result_range, address, false, true, column_stripes)
    }
    x::TableStyleValues::SecondColumnStripe if pivot.style_show_column_stripes => {
      pivot_stripe_region(geometry.result_range, address, false, false, column_stripes)
    }
    x::TableStyleValues::FirstRowStripe if pivot.style_show_row_stripes => {
      pivot_stripe_region(row_stripe_body, address, true, true, row_stripes)
    }
    x::TableStyleValues::SecondRowStripe if pivot.style_show_row_stripes => {
      pivot_stripe_region(row_stripe_body, address, true, false, row_stripes)
    }
    x::TableStyleValues::LastColumn
      if pivot.style_show_last_column && pivot.column_grand_totals =>
    {
      Some(single_column(table.end.col))
    }
    x::TableStyleValues::FirstColumn if pivot.style_show_row_headers => row_labels,
    x::TableStyleValues::HeaderRow if pivot.style_show_column_headers => header,
    x::TableStyleValues::TotalRow if pivot.row_grand_totals => {
      // The saved row items identify explicit totals, and a single measure
      // can also occupy the implicit total row of a column-only report.
      if pivot.row_fields > 0 && (pivot.rebuild_on_load || pivot.format_row_lines.is_empty()) {
        Some(single_row(table.end.row))
      } else {
        pivot_grand_total_row_at_address(pivot, geometry, address).then(|| single_row(address.row))
      }
    }
    x::TableStyleValues::FirstHeaderCell
      if pivot.style_show_row_headers && pivot.style_show_column_headers =>
    {
      let mut corner = header?;
      // The bottom header row holds the field captions. The corner element
      // covers the row-label columns above those captions.
      if corner.start.row == corner.end.row {
        return None;
      }
      corner.end.row -= 1;
      pivot_range_intersection(row_labels?, corner)
    }
    x::TableStyleValues::FirstSubtotalColumn
    | x::TableStyleValues::SecondSubtotalColumn
    | x::TableStyleValues::ThirdSubtotalColumn
      if pivot.data_fields > 0 =>
    {
      // A label-only report can have subtotal captions without any
      // aggregate values to which the subtotal-column style applies.
      let level = pivot_style_level(element_type);
      pivot_column_style_line(pivot, geometry, address, true, level).map(single_column)
    }
    x::TableStyleValues::FirstSubtotalRow
    | x::TableStyleValues::SecondSubtotalRow
    | x::TableStyleValues::ThirdSubtotalRow => {
      let level = pivot_style_level(element_type);
      pivot_row_style_line(pivot, geometry, address, true, level).map(single_row)
    }
    x::TableStyleValues::FirstColumnSubheading
    | x::TableStyleValues::SecondColumnSubheading
    | x::TableStyleValues::ThirdColumnSubheading => {
      let level = pivot_style_level(element_type);
      pivot_column_subheading_cell(pivot, geometry, address, level)
    }
    x::TableStyleValues::FirstRowSubheading
    | x::TableStyleValues::SecondRowSubheading
    | x::TableStyleValues::ThirdRowSubheading
      if pivot.style_show_row_headers =>
    {
      let level = pivot_style_level(element_type);
      pivot_row_subheading_cell(pivot, geometry, address, level)
    }
    _ => None,
  }?;
  region.contains(address).then_some(region)
}

fn pivot_range_intersection(left: CellRange, right: CellRange) -> Option<CellRange> {
  let start = CellAddress {
    col: left.start.col.max(right.start.col),
    row: left.start.row.max(right.start.row),
  };
  let end = CellAddress {
    col: left.end.col.min(right.end.col),
    row: left.end.row.min(right.end.row),
  };
  (start.col <= end.col && start.row <= end.row).then_some(CellRange::new(start, end))
}

fn pivot_stripe_region(
  range: CellRange,
  address: CellAddress,
  rows: bool,
  first: bool,
  sizes: (u32, u32),
) -> Option<CellRange> {
  let start = if rows {
    range.start.row
  } else {
    range.start.col
  };
  let end = if rows { range.end.row } else { range.end.col };
  let target = if rows { address.row } else { address.col };
  if target < start || target > end {
    return None;
  }
  let period = sizes.0.saturating_add(sizes.1);
  let offset = target - start;
  let band_offset = offset % period;
  let applies = if first {
    band_offset < sizes.0
  } else {
    band_offset >= sizes.0
  };
  if !applies {
    return None;
  }
  let period_start = target - band_offset;
  let (stripe_start, stripe_end) = if first {
    (period_start, period_start + sizes.0 - 1)
  } else {
    (period_start + sizes.0, period_start + sizes.0 + sizes.1 - 1)
  };
  Some(if rows {
    CellRange::new(
      CellAddress {
        col: range.start.col,
        row: stripe_start,
      },
      CellAddress {
        col: range.end.col,
        row: stripe_end.min(range.end.row),
      },
    )
  } else {
    CellRange::new(
      CellAddress {
        col: stripe_start,
        row: range.start.row,
      },
      CellAddress {
        col: stripe_end.min(range.end.col),
        row: range.end.row,
      },
    )
  })
}

fn pivot_style_level(element_type: x::TableStyleValues) -> usize {
  match element_type {
    x::TableStyleValues::FirstSubtotalColumn
    | x::TableStyleValues::FirstSubtotalRow
    | x::TableStyleValues::FirstColumnSubheading
    | x::TableStyleValues::FirstRowSubheading => 0,
    x::TableStyleValues::SecondSubtotalColumn
    | x::TableStyleValues::SecondSubtotalRow
    | x::TableStyleValues::SecondColumnSubheading
    | x::TableStyleValues::SecondRowSubheading => 1,
    _ => 2,
  }
}

fn pivot_row_style_line(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
  subtotal: bool,
  style_level: usize,
) -> Option<u32> {
  let line = pivot_format_axis_line_at(
    &pivot.format_row_lines,
    geometry.data_start.row,
    address.row,
  )?;
  (pivot_format_line_style_position(line, subtotal).map(|level| level.min(2)) == Some(style_level))
    .then_some(address.row)
}

fn pivot_column_style_line(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
  subtotal: bool,
  style_level: usize,
) -> Option<u32> {
  let line = pivot_format_axis_line_at(
    &pivot.format_column_lines,
    geometry.data_start.col,
    address.col,
  )?;
  (pivot_format_line_style_position(line, subtotal).map(|level| level.min(2)) == Some(style_level))
    .then_some(address.col)
}

fn pivot_row_subheading_cell(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
  style_level: usize,
) -> Option<CellRange> {
  let line = pivot_format_axis_line_at(
    &pivot.format_row_lines,
    geometry.data_start.row,
    address.row,
  )?;
  let level = pivot_format_line_style_position(line, false)?;
  // Excel uses the first row subheading for the outermost field and
  // alternates the second and third styles for deeper group headings.
  if (if level == 0 { 0 } else { 1 + (level - 1) % 2 }) != style_level {
    return None;
  }
  let row = address.row;
  let col = pivot_shifted_axis_line(
    line.position,
    pivot.output_geometry.table_start.col,
    geometry.table_range.start.col,
  );
  let nested_block_heading = line
    .fields
    .iter()
    .skip(line.field_position.saturating_add(1))
    .all(|field| field.continues);
  let region = if nested_block_heading {
    CellRange::new(
      CellAddress { col, row },
      CellAddress {
        col: geometry.table_range.end.col,
        row,
      },
    )
  } else {
    CellRange::single(CellAddress { col, row })
  };
  region.contains(address).then_some(region)
}

fn pivot_column_subheading_cell(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
  style_level: usize,
) -> Option<CellRange> {
  if !pivot.column_subheading_spans.is_empty() {
    return cached_column_subheading_span(pivot, geometry, address, style_level);
  }
  let line = pivot_format_axis_line_at(
    &pivot.format_column_lines,
    geometry.data_start.col,
    address.col,
  )?;
  if pivot_format_line_style_position(line, false).map(|level| level.min(2)) != Some(style_level) {
    return None;
  }
  let col = address.col;
  let row = pivot_shifted_axis_line(
    line.position,
    pivot.output_geometry.table_start.row,
    geometry.table_range.start.row,
  );
  let nested_block_heading = line
    .fields
    .iter()
    .skip(line.field_position.saturating_add(1))
    .all(|field| field.continues);
  let region = if nested_block_heading {
    CellRange::new(
      CellAddress { col, row },
      CellAddress {
        col,
        row: geometry.table_range.end.row,
      },
    )
  } else {
    CellRange::single(CellAddress { col, row })
  };
  region.contains(address).then_some(region)
}

fn cached_column_subheading_span(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
  style_level: usize,
) -> Option<CellRange> {
  let level = address
    .row
    .checked_sub(pivot_column_header_start(pivot, geometry))? as usize;
  if level.min(2) != style_level || !geometry.table_range.contains(address) {
    return None;
  }
  let column = address.col.checked_sub(geometry.data_start.col)?;
  let spans = pivot.column_subheading_spans.get(level)?;
  let span = spans
    .get(spans.partition_point(|span| span.end <= column))
    .filter(|span| span.contains(&column))?;
  Some(CellRange::new(
    CellAddress {
      col: geometry.data_start.col + span.start,
      row: address.row,
    },
    CellAddress {
      col: (geometry.data_start.col + span.end - 1).min(geometry.table_range.end.col),
      row: address.row,
    },
  ))
}

fn column_subheading_spans(lines: &[PivotFormatLineData], level: usize) -> Vec<Range<u32>> {
  // Later measures repeat the group's caption without storing another member.
  let mut groups = lines
    .iter()
    .enumerate()
    .filter(|(_, line)| line.field_position <= level || line.grand_total)
    .peekable();
  let mut spans = Vec::new();
  while let Some((first, line)) = groups.next() {
    if line
      .fields
      .get(level)
      .is_some_and(|field| field.is_member && !field.subtotal)
    {
      let end = groups.peek().map_or(lines.len(), |(next, _)| *next);
      spans.push(first as u32..end as u32);
    }
  }
  spans
}

fn pivot_format_line_style_position(line: &PivotFormatLineData, subtotal: bool) -> Option<usize> {
  let field = if subtotal {
    line.fields.iter().position(|field| field.subtotal)?
  } else {
    let field = line.fields.get(line.field_position)?;
    // ECMA-376 Part 1 §18.8.46/47 calls these regions a subheading, not a
    // generic member label. A terminal row/column field has no subordinate
    // field to head and therefore remains in the ordinary first-column/header
    // region. This also mirrors ScDPOutput's hierarchy boundary: only a member
    // followed by another field opens a nested output block.
    if !field.is_member || line.field_position + 1 >= line.fields.len() {
      return None;
    }
    line.field_position
  };
  Some(field)
}

fn pivot_shifted_axis_line(line: u32, imported_start: u32, rendered_start: u32) -> u32 {
  if line >= imported_start {
    rendered_start.saturating_add(line - imported_start)
  } else {
    rendered_start.saturating_sub(imported_start - line)
  }
}

fn merge_custom_pivot_differential(
  result: &mut PivotBuiltinCellStyle,
  styles: &StylesCatalog,
  format_id: u32,
  region: CellRange,
  address: CellAddress,
  precedence: u8,
) {
  if let Some(slot) = result
    .differential_format_ids
    .iter_mut()
    .find(|slot| slot.is_none())
  {
    *slot = Some(format_id);
  }
  if let Some(fill) = styles
    .differential_fill_record(format_id)
    .and_then(|fill| fill.color)
  {
    result.fill = Some(fill);
  }
  let Some(border) = styles.differential_borders(format_id) else {
    return;
  };
  let (vertical, horizontal) = styles.differential_inner_borders(format_id);
  let sides = pivot_region_border_sides(
    [
      border.left,
      border.right,
      border.top,
      border.bottom,
      vertical,
      horizontal,
    ],
    region,
    address,
  );
  merge_pivot_style_borders(result, sides.map(|side| side.map(Some)), precedence);
}

fn merge_preset_pivot_differential(
  result: &mut PivotBuiltinCellStyle,
  styles: &StylesCatalog,
  differential: super::pivot_style::PresetPivotDifferential,
  region: CellRange,
  address: CellAddress,
  precedence: u8,
) {
  if let Some(color) = differential.font_color {
    result.text_color = styles.theme_color(color.theme, color.tint);
  }
  if differential.bold {
    result.bold = true;
  }
  if let Some(color) = differential.fill {
    result.fill = styles.theme_color(color.theme, color.tint);
  }
  let borders = differential.borders;
  let sides = pivot_region_border_sides(
    [
      borders.left,
      borders.right,
      borders.top,
      borders.bottom,
      borders.vertical,
      borders.horizontal,
    ],
    region,
    address,
  );
  merge_pivot_style_borders(
    result,
    sides.map(|side| resolve_preset_border(styles, side)),
    precedence,
  );
}

fn pivot_region_border_sides<T: Default + Copy>(
  [left, right, top, bottom, vertical, horizontal]: [T; 6],
  region: CellRange,
  address: CellAddress,
) -> [T; 4] {
  [
    if address.col == region.start.col {
      left
    } else {
      vertical
    },
    if address.col == region.end.col {
      right
    } else {
      T::default()
    },
    if address.row == region.start.row {
      top
    } else {
      horizontal
    },
    if address.row == region.end.row {
      bottom
    } else {
      T::default()
    },
  ]
}

fn merge_pivot_style_borders(
  result: &mut PivotBuiltinCellStyle,
  sides: [Option<Option<BorderStyle>>; 4],
  precedence: u8,
) {
  for (index, side) in sides.into_iter().enumerate() {
    if let Some(border) = side {
      result.borders.set_side(index, border);
      if let Some(priority) = &mut result.border_precedence {
        priority.sides[index] = if border.is_some() { precedence } else { 0 };
      }
    }
  }
}

// The outer option records whether the style specifies this side. An
// explicit no-line differential can clear an earlier region's border.
fn resolve_preset_border(
  styles: &StylesCatalog,
  border: super::pivot_style::PresetBorderSide,
) -> Option<Option<BorderStyle>> {
  match border {
    super::pivot_style::PresetBorderSide::Inherit => None,
    super::pivot_style::PresetBorderSide::NoLine => Some(None),
    super::pivot_style::PresetBorderSide::Line(line) => {
      let color = styles.theme_color(line.color.theme, line.color.tint)?;
      let (width_pt, compound) = match line.weight {
        super::pivot_style::PresetBorderWeight::Thin => (1.0, false),
        super::pivot_style::PresetBorderWeight::Medium => (2.0, false),
        super::pivot_style::PresetBorderWeight::Double => (2.0, true),
      };
      Some(Some(BorderStyle {
        width_pt,
        color,
        compound,
        ..BorderStyle::default()
      }))
    }
  }
}

fn pivot_fallback_style_for_address(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
) -> PivotBuiltinCellStyle {
  let mut style = PivotBuiltinCellStyle::default();
  if geometry.result_range.contains(address) {
    style.bold = pivot_format_axis_line_at(
      &pivot.format_row_lines,
      geometry.data_start.row,
      address.row,
    )
    .is_some_and(pivot_format_line_has_subtotal)
      || pivot_format_axis_line_at(
        &pivot.format_column_lines,
        geometry.data_start.col,
        address.col,
      )
      .is_some_and(pivot_format_line_has_subtotal);
  }
  style.borders = pivot_builtin_borders_for_address(pivot, address);
  style
}

fn pivot_label_line_at_address(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
) -> bool {
  pivot_format_axis_line_at(
    &pivot.format_row_lines,
    geometry.data_start.row,
    address.row,
  )
  .is_some_and(|line| {
    pivot_shifted_axis_line(
      line.position,
      pivot.output_geometry.table_start.col,
      geometry.table_range.start.col,
    ) == address.col
  }) || pivot_format_axis_line_at(
    &pivot.format_column_lines,
    geometry.data_start.col,
    address.col,
  )
  .is_some_and(|line| {
    pivot_shifted_axis_line(
      line.position,
      pivot.output_geometry.table_start.row,
      geometry.table_range.start.row,
    ) == address.row
  })
}

fn cached_pivot_row_indent(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
  repeated_row_field: Option<usize>,
) -> Option<CachedPivotIndent> {
  if pivot.rebuild_on_load
    || !geometry.table_range.contains(address)
    || address.col >= geometry.data_start.col
  {
    return None;
  }
  let column = address.col - geometry.table_range.start.col;
  let packed_report = geometry.data_start.col - geometry.table_range.start.col == 1;
  let layouts = &pivot.row_field_layouts;
  let position = repeated_row_field.or_else(|| {
    let line = pivot_format_axis_line_at(
      &pivot.format_row_lines,
      geometry.data_start.row,
      address.row,
    )?;
    if packed_report {
      let field = line.fields.get(line.field_position)?;
      return (field.is_member && !field.subtotal).then_some(line.field_position);
    }
    // A tabular report can show several new row members on the same line.
    // Select the field whose layout actually owns this worksheet column.
    line
      .fields
      .iter()
      .zip(layouts)
      .position(|(field, layout)| field.is_member && !field.subtotal && layout.offset == column)
  })?;
  let layout = layouts.get(position)?;
  if layout.offset != column && !packed_report {
    return None;
  }
  // The saved cell alignment owns the hierarchy distance. Keep one drill
  // slot for the label column, including leaves below its drillable rows.
  let show_drill = layouts
    .iter()
    .any(|field| field.offset == column && field.show_drill);
  if !show_drill {
    Some(CachedPivotIndent::NoDrill)
  } else if pivot.zero_compact_indent && layout.offset == column && layout.packed_levels > 0 {
    Some(CachedPivotIndent::WideDrill)
  } else {
    Some(CachedPivotIndent::Drill)
  }
}

fn cached_pivot_column_indent(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
  repeated_column_field: Option<usize>,
) -> Option<CachedPivotIndent> {
  if pivot.rebuild_on_load
    || pivot.olap_cache
    || !geometry.table_range.contains(address)
    || address.row >= geometry.data_start.row
  {
    return None;
  }
  let line = pivot_format_axis_line_at(
    &pivot.format_column_lines,
    geometry.data_start.col,
    address.col,
  )?;
  let level = repeated_column_field.or_else(|| {
    let level = address
      .row
      .checked_sub(pivot_column_header_start(pivot, geometry))? as usize;
    let field = line.fields.get(level)?;
    (field.is_member && field.dimension >= 0).then_some(level)
  })?;
  let show_drill = pivot.column_field_indents.get(level).copied()? > 0;
  let drill_here = if repeated_column_field.is_some() {
    // The copy at a horizontal page break takes its button slot from
    // the destination column. A subtotal carries the title without one.
    line.fields.iter().any(|field| field.is_member)
  } else {
    pivot
      .column_field_indexes
      .iter()
      .skip(level + 1)
      .any(|&field| field >= 0)
  };
  Some(if show_drill && drill_here {
    CachedPivotIndent::Drill
  } else {
    CachedPivotIndent::NoDrill
  })
}

fn pivot_label_indent_level_at_address(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
) -> u32 {
  let row_indent = pivot_format_axis_line_at(
    &pivot.format_row_lines,
    geometry.data_start.row,
    address.row,
  )
  .filter(|line| {
    pivot_shifted_axis_line(
      line.position,
      pivot.output_geometry.table_start.col,
      geometry.table_range.start.col,
    ) == address.col
  })
  .map_or(0, |line| line.indent_level);
  if row_indent > 0 {
    return row_indent;
  }
  if pivot.olap_cache {
    let Some(level) = address
      .row
      .checked_sub(pivot_column_header_start(pivot, geometry))
    else {
      return 0;
    };
    let Some(column) = pivot_format_axis_line_at(
      &pivot.format_column_lines,
      geometry.data_start.col,
      address.col,
    ) else {
      return 0;
    };
    let level = level as usize;
    if pivot.item_print_titles && level < column.field_position {
      return column.indent_level;
    }
    return column
      .fields
      .get(level)
      .filter(|field| field.is_member && !field.subtotal)
      .and_then(|_| pivot.column_field_indents.get(level).copied())
      .unwrap_or(0);
  }
  pivot_format_axis_line_at(
    &pivot.format_column_lines,
    geometry.data_start.col,
    address.col,
  )
  .filter(|line| {
    // A synthetic Values field does not add a drill button to the cached
    // source caption. Repeated print captions reserve their button separately.
    if !pivot.rebuild_on_load
      && !line
        .fields
        .iter()
        .skip(line.field_position + 1)
        .any(|field| field.dimension != PIVOT_FORMAT_DATA_DIMENSION)
    {
      return false;
    }
    let row = pivot_shifted_axis_line(
      line.position,
      pivot.output_geometry.table_start.row,
      geometry.table_range.start.row,
    );
    row == address.row
      || (pivot.item_print_titles
        && (pivot_column_header_start(pivot, geometry)..row).contains(&address.row))
  })
  .map_or(0, |line| line.indent_level)
}

fn pivot_grand_total_row_at_address(
  pivot: &PivotTableModel,
  geometry: PivotRenderGeometry,
  address: CellAddress,
) -> bool {
  // In a saved column-only report, the sole result row summarizes the
  // whole row axis. Excel applies TotalRow even without a grand row item.
  if !pivot.rebuild_on_load
    && pivot.row_grand_totals
    && pivot.row_fields == 0
    && pivot.column_fields > 0
    && pivot.data_fields == 1
    && geometry.result_range.start.row == geometry.result_range.end.row
  {
    return address.row == geometry.data_start.row && geometry.table_range.contains(address);
  }
  pivot_format_axis_line_at(
    &pivot.format_row_lines,
    geometry.data_start.row,
    address.row,
  )
  .is_some_and(|line| line.grand_total)
}

fn pivot_format_line_has_subtotal(line: &PivotFormatLineData) -> bool {
  line.fields.iter().any(|field| field.subtotal)
}

fn pivot_builtin_borders_for_address(
  pivot: &PivotTableModel,
  address: CellAddress,
) -> BorderRecord {
  let mut borders = BorderRecord::default();
  for frame in &pivot.builtin_frame_ranges {
    if !frame.range.contains(address) {
      continue;
    }
    let inner = pivot_inner_frame_border();
    let left = if frame.field_frame {
      inner
    } else if frame.range.start.col == pivot.output_geometry.table_start.col {
      pivot_outer_frame_border()
    } else {
      inner
    };
    let top = if frame.field_frame {
      inner
    } else if frame.range.start.row == pivot.output_geometry.table_start.row {
      pivot_outer_frame_border()
    } else {
      inner
    };
    let right = if frame.field_frame {
      inner
    } else if frame.range.end.col == pivot.output_geometry.table_range.end.col {
      pivot_outer_frame_border()
    } else {
      inner
    };
    let bottom = if frame.field_frame {
      inner
    } else if frame.range.end.row == pivot.output_geometry.table_range.end.row {
      pivot_outer_frame_border()
    } else {
      inner
    };
    if address.col == frame.range.start.col {
      borders.left = Some(left);
    }
    if address.row == frame.range.start.row {
      borders.top = Some(top);
    }
    if address.col == frame.range.end.col {
      borders.right = Some(right);
    }
    if address.row == frame.range.end.row {
      borders.bottom = Some(bottom);
    }
    if frame.horizontal_inner && address.row > frame.range.start.row {
      borders.top = Some(inner);
    }
  }
  borders
}

fn pivot_inner_frame_border() -> BorderStyle {
  pivot_frame_border(20)
}

fn pivot_outer_frame_border() -> BorderStyle {
  pivot_frame_border(40)
}

fn pivot_frame_border(width_twips: u16) -> BorderStyle {
  BorderStyle {
    width_pt: f32::from(width_twips) / 20.0,
    color: RgbColor { r: 0, g: 0, b: 0 },
    ..BorderStyle::default()
  }
}

fn pivot_format_axis_line_at(
  lines: &[PivotFormatLineData],
  rendered_start: u32,
  position: u32,
) -> Option<&PivotFormatLineData> {
  let offset = position.checked_sub(rendered_start)?;
  lines.get(offset as usize)
}

fn pivot_format_selection_matches(
  pivot: &PivotTableModel,
  format: &PivotTableFormatModel,
  address: CellAddress,
  row_line: Option<&PivotFormatLineData>,
  column_line: Option<&PivotFormatLineData>,
) -> bool {
  (0..format.selection_count).any(|selection_index| {
    let matches =
      |line| pivot_format_line_matches(line, format, selection_index, &pivot.format_item_names);
    match format.kind {
      PivotTableFormatKind::Data => {
        row_line.map_or(pivot.format_row_lines.is_empty(), matches)
          && column_line.map_or(pivot.format_column_lines.is_empty(), matches)
      }
      PivotTableFormatKind::Label => {
        row_line
          .filter(|line| line.position == address.col)
          .is_some_and(matches)
          || column_line
            .filter(|line| line.position == address.row)
            .is_some_and(matches)
      }
    }
  })
}

fn pivot_format_line_matches(
  line: &PivotFormatLineData,
  format: &PivotTableFormatModel,
  selection_index: usize,
  item_names: &[Vec<String>],
) -> bool {
  line.fields.iter().all(|field| {
    let Some(selection) = format
      .selections
      .iter()
      .find(|selection| selection.dimension == field.dimension)
    else {
      return format.kind == PivotTableFormatKind::Data;
    };
    let names = item_names.get(field.dimension as usize);
    let name = |index: i32| {
      names
        .and_then(|names| names.get(index as usize))
        .map_or("", String::as_str)
    };
    let index = selection
      .item_indexes
      .get(selection_index)
      .or_else(|| selection.item_indexes.first())
      .map_or(-1, |&index| index as i32);
    if selection.item_indexes.is_empty() && !field.subtotal {
      true
    } else if field.dimension == PIVOT_FORMAT_DATA_DIMENSION {
      field.index == index
    } else {
      name(field.index) == name(index)
    }
  })
}

#[derive(Clone, Debug, PartialEq)]
struct PivotPageRecordFilter {
  field_index: usize,
  kind: PivotSourceFilterKind,
}

#[derive(Clone, Debug, PartialEq)]
enum PivotSourceFilterKind {
  Group(Vec<PivotCacheItemValue>),
}

#[derive(Clone, Debug, Default, PartialEq)]
struct PivotSourceCacheTable {
  rows: Vec<Vec<PivotCacheItemValue>>,
}

impl PivotSourceCacheTable {
  fn from_worksheet_source(
    worksheet: &x::Worksheet,
    source_range: CellRange,
    record_count: Option<u32>,
    shared_strings: &[SharedStringModel],
  ) -> Self {
    // PivotTable::finalizeImport creates the DataPilot descriptor from the
    // worksheet source range.  The cache records are supplemental import data,
    // but source-backed pivots are recalculated from the sheet cells.
    let cells = worksheet
      .sheet_data
      .row
      .iter()
      .flat_map(|row| row.cell.iter())
      .filter_map(|cell| {
        let address = cell
          .cell_reference
          .as_deref()
          .and_then(CellAddress::parse_a1)?;
        source_range.contains(address).then_some((address, cell))
      })
      .collect::<HashMap<_, _>>();
    let last_data_row = cells
      .keys()
      .map(|address| address.row)
      .max()
      .unwrap_or(source_range.start.row);
    let record_end_row = record_count
      .map(|count| source_range.start.row.saturating_add(count))
      .unwrap_or(source_range.end.row);
    let end_row = source_range.end.row.min(last_data_row).min(record_end_row);
    let rows = (source_range.start.row + 1..=end_row)
      .map(|row| {
        (source_range.start.col..=source_range.end.col)
          .map(|col| {
            let address = CellAddress { col, row };
            cells
              .get(&address)
              .map(|cell| pivot_source_cell_value(cell, shared_strings))
              .unwrap_or(PivotCacheItemValue::Empty)
          })
          .collect()
      })
      .collect();
    Self { rows }
  }

  fn from_records(
    records: &x::PivotCacheRecords,
    cache_field_item_values: &[Vec<PivotCacheItemValue>],
  ) -> Self {
    // Indexed record items are resolved through shared items; missing items do
    // not write a backing data cell.
    let rows = records
      .pivot_cache_record
      .iter()
      .map(|record| {
        (0..cache_field_item_values.len())
          .map(|field_index| record_cache_item_value(record, field_index, cache_field_item_values))
          .collect()
      })
      .collect();
    Self { rows }
  }

  fn item(
    &self,
    mut row_index: usize,
    field_index: usize,
    repeat_if_empty: bool,
  ) -> PivotCacheItemValue {
    loop {
      let value = self
        .rows
        .get(row_index)
        .and_then(|row| row.get(field_index))
        .cloned()
        .unwrap_or(PivotCacheItemValue::Empty);
      if !repeat_if_empty || !value.is_empty() || row_index == 0 {
        return value;
      }
      row_index -= 1;
    }
  }
}

fn pivot_source_cell_value(
  cell: &x::Cell,
  shared_strings: &[SharedStringModel],
) -> PivotCacheItemValue {
  let text = match cell.data_type {
    Some(x::CellValues::SharedString) => cell
      .cell_value
      .as_ref()
      .and_then(|value| value.xml_content.as_deref())
      .and_then(|index| index.parse::<usize>().ok())
      .and_then(|index| shared_strings.get(index))
      .map(|shared| shared.text.clone())
      .unwrap_or_default(),
    Some(x::CellValues::InlineString) => cell
      .inline_string
      .as_deref()
      .map(inline_string_text)
      .unwrap_or_default(),
    Some(x::CellValues::Boolean) => {
      let value = cell
        .cell_value
        .as_ref()
        .and_then(|value| value.xml_content.as_deref())
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
      return PivotCacheItemValue::Boolean(value);
    }
    Some(x::CellValues::Error) => cell
      .cell_value
      .as_ref()
      .and_then(|value| value.xml_content.as_deref())
      .map(ToString::to_string)
      .unwrap_or_default(),
    _ => cell
      .cell_value
      .as_ref()
      .and_then(|value| value.xml_content.as_deref())
      .map(decode_excel_escaped_text)
      .unwrap_or_default(),
  };
  if text.is_empty() {
    PivotCacheItemValue::Empty
  } else if cell.data_type == Some(x::CellValues::Error) {
    PivotCacheItemValue::Error(text)
  } else if matches!(cell.data_type, None | Some(x::CellValues::Number)) {
    text
      .parse::<f64>()
      .map(PivotCacheItemValue::Value)
      .unwrap_or(PivotCacheItemValue::String(text))
  } else {
    PivotCacheItemValue::String(text)
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PivotDataLayoutAxis {
  Columns,
  Rows,
  #[default]
  Hidden,
}

#[derive(Clone, Copy)]
pub(crate) struct PivotTableImportContext<'a> {
  pub(crate) current_worksheet: &'a x::Worksheet,
  pub(crate) current_sheet_name: &'a str,
  pub(crate) shared_strings: &'a [SharedStringModel],
  pub(crate) styles: &'a StylesCatalog,
  pub(crate) date_1904: bool,
  pub(crate) repair_captions: bool,
}

impl PivotTableCatalog {
  pub(crate) fn apply_worksheet_refresh(
    &mut self,
    rows: &mut [CalcRow],
    positions: &HashMap<CellAddress, (usize, usize)>,
    styles: &StylesCatalog,
    digit_width_px: Option<u32>,
  ) -> Vec<(u32, f64)> {
    let mut widths = Vec::new();
    for pivot in &mut self.tables {
      let updates = std::mem::take(&mut pivot.worksheet_refresh);
      if updates.is_empty()
        || !updates.keys().all(|address| {
          positions
            .get(address)
            .is_some_and(|&(row, cell)| rows[row].cells[cell].formula.is_none())
        })
      {
        continue;
      }
      for (address, value) in updates {
        let (row, cell) = positions[&address];
        let cell = &mut rows[row].cells[cell];
        let (text, data_type) = match value {
          WorksheetPivotValue::Caption(text) => (text, x::CellValues::String),
          WorksheetPivotValue::Number(value) => (value.to_string(), x::CellValues::Number),
        };
        cell.cached_value = Some(text.clone());
        cell.display_text = text;
        cell.data_type = Some(data_type);
        cell.rich_text_runs.clear();
      }
      if let (Some(report), Some(digit_width_px)) = (&pivot.worksheet_report, digit_width_px)
        && report.autofit_columns
      {
        widths.extend(report.autofit(pivot, rows, positions, styles, digit_width_px));
      }
    }
    widths
  }

  pub(crate) fn from_parts(
    package: &SpreadsheetDocument,
    parts: &[PivotTablePart],
    context: PivotTableImportContext<'_>,
  ) -> Result<Self> {
    Ok(Self {
      tables: parts
        .iter()
        .map(|part| PivotTableModel::from_part(package, part, context))
        .collect::<Result<Vec<_>>>()?,
    })
  }
}

impl WorksheetPivotReport {
  fn from_definition(
    definition: &x::PivotTableDefinition,
    cache_field_names: &[String],
  ) -> Option<Self> {
    let [row] = definition.row_fields.as_ref()?.field.as_slice() else {
      return None;
    };
    let [data] = definition.data_fields.as_ref()?.data_field.as_slice() else {
      return None;
    };
    if definition
      .column_fields
      .as_ref()
      .is_some_and(|fields| !fields.field.is_empty())
      || definition
        .page_fields
        .as_ref()
        .is_some_and(|fields| !fields.page_field.is_empty())
      || definition.location.first_data_row != 1
      || definition.location.first_data_column != 1
      || definition.location.first_header_row > 1
    {
      return None;
    }
    let range = CellRange::parse_a1_range(&definition.location.reference)?;
    let data_start = CellAddress {
      col: range.start.col + 1,
      row: range.start.row + 1,
    };
    if data_start.col != range.end.col || data_start.row > range.end.row {
      return None;
    }
    let (last, details) = definition.row_items.as_ref()?.row_item.split_last()?;
    if details.len() as u32 != range.end.row - data_start.row
      || details
        .iter()
        .any(|item| item.item_type.unwrap_or_default() != x::ItemValues::Data)
      || !matches!(
        last.item_type.unwrap_or_default(),
        x::ItemValues::Grand | x::ItemValues::Data
      )
    {
      return None;
    }
    let row_index = usize::try_from(row.index).ok()?;
    let field = definition
      .pivot_fields
      .as_ref()
      .and_then(|fields| fields.pivot_field.get(row_index));
    let row_field = field
      .and_then(|field| field.name.as_ref())
      .or_else(|| cache_field_names.get(row_index))?;
    Some(Self {
      range,
      data_start,
      row_field: decode_excel_escaped_text(row_field),
      data_source_field: decode_excel_escaped_text(cache_field_names.get(data.field as usize)?),
      grand_total_row: (last.item_type == Some(x::ItemValues::Grand)).then_some(range.end.row),
      autofit_columns: definition
        .use_auto_formatting
        .is_some_and(|value| value.as_bool())
        && definition
          .apply_width_height_formats
          .is_some_and(|value| value.as_bool()),
      row_header_dropdown: definition.show_headers.is_none_or(|value| value.as_bool())
        && field
          .and_then(|field| field.show_drop_downs)
          .is_none_or(|value| value.as_bool()),
    })
  }

  fn refresh(
    &self,
    package: &SpreadsheetDocument,
    definition: &x::PivotTableDefinition,
    cache: &x::PivotCacheDefinition,
    context: PivotTableImportContext<'_>,
    cache_field_items: &[Vec<String>],
  ) -> Option<HashMap<CellAddress, WorksheetPivotValue>> {
    let data_field = definition.data_fields.as_ref()?.data_field.first()?;
    let row_index = usize::try_from(definition.row_fields.as_ref()?.field.first()?.index).ok()?;
    let row_field = definition
      .pivot_fields
      .as_ref()?
      .pivot_field
      .get(row_index)?;
    if data_field
      .subtotal
      .unwrap_or(x::DataConsolidateFunctionValues::Sum)
      != x::DataConsolidateFunctionValues::Sum
      || data_field.show_data_as.unwrap_or_default() != x::ShowDataAsValues::Normal
      || row_field.auto_sort_scope.is_some()
      || definition
        .pivot_filters
        .as_ref()
        .is_some_and(|filters| !filters.pivot_filter.is_empty())
      || pivot_cache_field_grouped(cache).get(row_index) == Some(&true)
    {
      return None;
    }
    // Reuse the saved report layout while the source still has its recorded
    // set of row members. A new or removed member requires regenerating it.
    let source = pivot_source_cache_table(package, cache, context, None).ok()??;
    let mut totals = HashMap::<&str, f64>::new();
    let mut grand_total = 0.0;
    for row in &source.rows {
      let PivotCacheItemValue::String(member) = row.get(row_index)? else {
        return None;
      };
      let PivotCacheItemValue::Value(value) = row.get(data_field.field as usize)? else {
        return None;
      };
      *totals.entry(member).or_default() += value;
      grand_total += value;
    }
    let row_items = &definition.row_items.as_ref()?.row_item;
    let detail_count = row_items.len() - usize::from(self.grand_total_row.is_some());
    let cache_values = pivot_cache_field_item_values(cache);
    let mut updates = HashMap::new();
    for (index, item) in row_items[..detail_count].iter().enumerate() {
      let property = item.member_property_index.first()?;
      let member_index = usize::try_from(property.val.unwrap_or(0)).ok()?;
      let PivotCacheItemValue::String(member) = pivot_row_item_cache_value(
        definition,
        row_index,
        member_index,
        cache_field_items,
        &cache_values,
      )?
      else {
        return None;
      };
      let total = totals
        .remove(member.as_str())
        .filter(|value| value.is_finite())?;
      updates.insert(
        CellAddress {
          row: self.data_start.row + index as u32,
          ..self.data_start
        },
        WorksheetPivotValue::Number(total),
      );
    }
    if !totals.is_empty() || !grand_total.is_finite() {
      return None;
    }
    let default_captions =
      crate::localization::office_excel_pivot_captions(context.styles.output_ui_language());
    let row_header = if definition
      .show_headers
      .is_some_and(|value| !value.as_bool())
    {
      Some("")
    } else {
      definition.row_header_caption.as_deref().or_else(|| {
        (definition.compact.is_none_or(|value| value.as_bool())
          && row_field.compact.is_none_or(|value| value.as_bool()))
        .then_some(default_captions?.0)
      })
    };
    if let Some(caption) = row_header {
      updates.insert(
        self.range.start,
        WorksheetPivotValue::Caption(decode_excel_escaped_text(caption)),
      );
    }
    if let Some(caption) = data_field.name.as_deref().filter(|name| !name.is_empty()) {
      updates.insert(
        CellAddress {
          row: self.range.start.row,
          ..self.data_start
        },
        WorksheetPivotValue::Caption(decode_excel_escaped_text(caption)),
      );
    }
    if let Some(row) = self.grand_total_row {
      updates.insert(
        CellAddress {
          row,
          ..self.data_start
        },
        WorksheetPivotValue::Number(grand_total),
      );
      if let Some(caption) = definition
        .grand_total_caption
        .as_deref()
        .or(default_captions.map(|captions| captions.1))
      {
        updates.insert(
          CellAddress {
            row,
            ..self.range.start
          },
          WorksheetPivotValue::Caption(decode_excel_escaped_text(caption)),
        );
      }
    }
    Some(updates)
  }

  fn autofit(
    &self,
    pivot: &PivotTableModel,
    rows: &[CalcRow],
    positions: &HashMap<CellAddress, (usize, usize)>,
    styles: &StylesCatalog,
    normal_digit_px: u32,
  ) -> Vec<(u32, f64)> {
    let mut metrics = TextMetrics::new();
    let geometry = pivot_render_geometry(pivot);
    (self.range.start.col..=self.range.end.col)
      .filter_map(|col| {
        let mut max_width = 0.0_f32;
        for row in self.range.start.row..=self.range.end.row {
          let address = CellAddress { col, row };
          let Some(&(row_index, cell_index)) = positions.get(&address) else {
            continue;
          };
          let cell = &rows[row_index].cells[cell_index];
          let text = cell.number_formatted_text(styles);
          if text.is_empty() {
            continue;
          }
          let mut style = styles.text_style_for_cell(cell.style_index);
          if let Some(pivot_style) = pivot_named_style_for_address(pivot, styles, geometry, address)
          {
            apply_builtin_pivot_text_style(pivot_style, styles, &mut style);
          }
          style.kerning_minimum_size_pt = Some(f32::INFINITY);
          style.ligatures = Some(crate::common::OpenTypeLigatures::default());
          let pixel_pt = POINTS_PER_INCH / OFFICE_WORKSHEET_FONT_DPI;
          let px = |points: f32| (points / pixel_pt).round();
          // AutoFit selects a whole-pixel LOGFONT before measuring linked
          // glyphs. At 11pt the device em is 29px, including the Hangul fallback.
          style.font_size_pt = px(style.font_size_pt) * pixel_pt;
          let digit = metrics.excel_gdi_text_extent_pt("0", &style, OFFICE_WORKSHEET_FONT_DPI)?;
          for line in text.lines().filter(|line| !line.is_empty()) {
            let extent =
              metrics.excel_gdi_text_extent_pt(line, &style, OFFICE_WORKSHEET_FONT_DPI)?;
            let extent_px = px(extent);
            // Excel AutoFit uses an even digit-width inset. Wider strings add
            // padding in units of 1/256 of the Normal font's maximum digit.
            let inset = 2.0 * (px(digit) / 2.0).ceil();
            let extra = (extent_px * normal_digit_px as f32 / 256.0).ceil();
            let dropdown = if self.row_header_dropdown && address == self.range.start {
              33.0
            } else {
              0.0
            };
            let width = extent_px + inset + (extra - 8.0).max(0.0) + dropdown;
            max_width = max_width.max(width);
          }
        }
        (max_width > 0.0).then_some((
          col,
          (f64::from(max_width) / f64::from(normal_digit_px)).min(255.0),
        ))
      })
      .collect()
  }
}

fn repaired_pivot_captions(
  definition: &x::PivotTableDefinition,
  cache: &x::PivotCacheDefinition,
  context: PivotTableImportContext<'_>,
  strings: &OfficeStringCatalog,
  row_lines: &[PivotFormatLineData],
  column_lines: &[PivotFormatLineData],
  row_layouts: &[PivotAxisFieldLayout],
) -> HashMap<CellAddress, WorksheetPivotValue> {
  let Some(grand_total) = strings.excel_repaired_pivot_grand_total() else {
    return HashMap::new();
  };
  let Some(range) = CellRange::parse_a1_range(&definition.location.reference) else {
    return HashMap::new();
  };
  let location = &definition.location;
  // Repair refreshes labels in Excel's persisted cell grid. Its location
  // offsets locate the cached rows and columns independently of Calc's
  // regenerated layout geometry.
  let data_row = range.start.row.saturating_add(location.first_data_row);
  let data_column = range.start.col.saturating_add(location.first_data_column);
  let column_header_row = range.start.row.saturating_add(location.first_header_row);
  let total = definition
    .grand_total_caption
    .as_deref()
    .unwrap_or(grand_total);
  let blank = strings.excel_pivot_blank();
  let mut captions = HashMap::new();
  if definition.show_headers.is_none_or(bool::from) {
    if !row_lines.is_empty() && location.first_data_row > 0 {
      captions.insert(
        CellAddress {
          row: data_row - 1,
          ..range.start
        },
        (
          "Row Labels",
          definition
            .row_header_caption
            .as_deref()
            .unwrap_or(strings.pivot_row_labels()),
        ),
      );
    }
    if definition
      .column_fields
      .as_ref()
      .is_some_and(|fields| fields.field.iter().any(|field| field.index >= 0))
    {
      captions.insert(
        CellAddress {
          col: data_column,
          ..range.start
        },
        (
          "Column Labels",
          definition
            .column_header_caption
            .as_deref()
            .unwrap_or(strings.pivot_column_labels()),
        ),
      );
    }
  }
  for (row, line) in (data_row..=range.end.row).zip(row_lines) {
    if line.grand_total {
      captions.insert(CellAddress { row, ..range.start }, ("Grand Total", total));
    }
    for (field, layout) in line.fields.iter().zip(row_layouts) {
      if pivot_format_member_is_blank(definition, cache, field) {
        captions.insert(
          CellAddress {
            row,
            col: range.start.col + layout.offset,
          },
          ("(blank)", blank),
        );
      }
    }
  }
  for (col, line) in (data_column..=range.end.col).zip(column_lines) {
    if line.grand_total {
      captions.insert(
        CellAddress {
          col,
          row: column_header_row,
        },
        ("Grand Total", total),
      );
    }
    for (row, field) in (column_header_row..data_row).zip(&line.fields) {
      if pivot_format_member_is_blank(definition, cache, field) {
        captions.insert(CellAddress { col, row }, ("(blank)", blank));
      }
    }
  }
  stored_pivot_cells(context.current_worksheet, range)
    .filter_map(|(address, cell)| {
      let (cached_caption, replacement) = captions.get(&address)?;
      if cell.cell_formula.is_some() {
        return None;
      }
      let PivotCacheItemValue::String(text) = pivot_source_cell_value(cell, context.shared_strings)
      else {
        return None;
      };
      (text == *cached_caption && text != *replacement).then(|| {
        (
          address,
          WorksheetPivotValue::Caption(decode_excel_escaped_text(replacement)),
        )
      })
    })
    .collect()
}

fn stored_pivot_cells(
  worksheet: &x::Worksheet,
  range: CellRange,
) -> impl Iterator<Item = (CellAddress, &x::Cell)> {
  ooxmlsdk_formula::worksheet_rows_with_numbers(worksheet)
    .filter(move |(row, _)| (range.start.row..=range.end.row).contains(row))
    .flat_map(|(row_index, row)| worksheet_row_cells(row_index, row))
    .filter(move |(address, _)| range.contains(*address))
}

fn has_saved_pivot_results(worksheet: &x::Worksheet, location: &x::Location) -> bool {
  let Some(mut range) = CellRange::parse_a1_range(&location.reference) else {
    return false;
  };
  range.start.row = range.start.row.saturating_add(location.first_data_row);
  range.start.col = range.start.col.saturating_add(location.first_data_column);
  stored_pivot_cells(worksheet, range).any(|(_, cell)| {
    cell.cell_formula.is_none() && (cell.cell_value.is_some() || cell.inline_string.is_some())
  })
}

fn pivot_format_member_is_blank(
  definition: &x::PivotTableDefinition,
  cache: &x::PivotCacheDefinition,
  field: &PivotFormatFieldData,
) -> bool {
  if !field.is_member {
    return false;
  }
  let dimension = field.dimension as usize;
  let Some(member) = pivot_definition_member(definition, dimension, field.index as usize) else {
    return false;
  };
  let Some(index) = member.index.filter(|_| member.item_name.is_none()) else {
    return false;
  };
  let item = cache
    .cache_fields
    .cache_field
    .get(dimension)
    .filter(|field| field.field_group.is_none())
    .and_then(|field| field.shared_items.as_ref())
    .and_then(|items| items.shared_items_choice.get(index as usize));
  matches!(item, Some(x::SharedItemsChoice::MissingItem(item)) if item.caption.is_none())
}

impl PivotTableModel {
  fn from_part(
    package: &SpreadsheetDocument,
    part: &PivotTablePart,
    context: PivotTableImportContext<'_>,
  ) -> Result<Self> {
    let cache_part = part.pivot_table_cache_definition_part(package);
    let cache_definition = cache_part
      .as_ref()
      .and_then(|part| part.root_element(package).ok());
    let external_cache =
      cache_definition.filter(|cache| cache.cache_source.r#type == x::SourceValues::External);
    let olap_cache = external_cache.filter(|cache| cache.cache_hierarchies.is_some());
    // Fixed output uses the materialized report for external sources.
    // A refresh request cannot update it without the source connection.
    let refresh_on_load = external_cache.is_none()
      && cache_definition.is_some_and(|cache| {
        cache.enable_refresh.is_none_or(|value| value.as_bool())
          && cache.refresh_on_load.is_some_and(|value| value.as_bool())
      });
    let cache_field_names = cache_definition
      .map(pivot_cache_field_names)
      .unwrap_or_default();
    let cache_field_items = cache_definition
      .map(pivot_cache_field_items)
      .unwrap_or_default();
    let cache_field_number_format_ids = cache_definition
      .map(pivot_cache_field_number_format_ids)
      .unwrap_or_default();
    let source_field_number_format_ids = cache_definition
      .map(|cache| pivot_cache_source_number_format_ids(package, cache).unwrap_or_default())
      .unwrap_or_default();
    let source_field_names = cache_definition.map_or(Ok(Vec::new()), |cache| {
      pivot_cache_current_sheet_source_field_names(
        cache,
        context.current_sheet_name,
        context.current_worksheet,
        context.shared_strings,
      )
      .map_or_else(
        || pivot_cache_source_field_names(package, cache, context.shared_strings),
        Ok,
      )
    })?;
    let calculated_cache_fields = cache_definition
      .map(calculated_cache_field_indexes)
      .unwrap_or_default();
    let stale_source_data_fields = cache_definition
      .map(|cache| stale_source_data_field_indexes(cache, &source_field_names))
      .unwrap_or_default();
    let definition = part.root_element(package)?;
    let style_name = definition
      .pivot_table_style
      .as_ref()
      .and_then(|style| style.name.clone())
      .or_else(|| definition.pivot_table_style_name.clone())
      .filter(|name| !name.is_empty());
    let has_cache_definition_part = !cache_field_names.is_empty();
    let unsupported_data_field_positions = unsupported_data_field_positions(
      definition.data_fields.as_ref(),
      &calculated_cache_fields,
      &stale_source_data_fields,
    );
    let refresh_cache = cache_definition.filter(|_| refresh_on_load);
    let repair = refresh_cache
      .filter(|cache| {
        context.repair_captions
          && cache.cache_source.r#type == x::SourceValues::Worksheet
          && unsupported_data_field_positions.is_empty()
      })
      .and_then(|cache| {
        let strings =
          OfficeStringCatalog::for_ui_language(Some(context.styles.output_ui_language()));
        strings.excel_repaired_pivot_grand_total()?;
        Some((cache, strings))
      });
    // A saved worksheet report with an explicit "None" PivotTable style
    // retains its worksheet formatting during fixed output, including XFs
    // for the subtotal rows. Repair refreshes also reuse the saved grid.
    let use_saved_report = repair.is_some()
      || (style_name.is_none()
        && definition.pivot_table_style.is_some()
        && unsupported_data_field_positions.is_empty()
        && refresh_cache
          .is_some_and(|cache| cache.cache_source.r#type == x::SourceValues::Worksheet)
        && has_saved_pivot_results(context.current_worksheet, &definition.location));
    let rebuild_on_load = refresh_on_load && !use_saved_report;
    let (data_fields, unsupported_data_fields) = data_field_counts(
      definition.data_fields.as_ref(),
      &unsupported_data_field_positions,
    );
    let calculated_only_data_fields = data_fields > 0 && data_fields == unsupported_data_fields;
    let data_layout_axis = data_layout_axis(definition);
    let printable_location_reference = printable_location_reference(
      &definition.location.reference,
      unsupported_data_fields,
      calculated_only_data_fields,
      data_layout_axis,
    );
    let output_geometry = pivot_output_geometry(definition, &printable_location_reference);
    let row_field_indexes = row_field_indexes(definition.row_fields.as_ref());
    let column_field_indexes = column_field_indexes(definition.column_fields.as_ref());
    let generated_blank_row_fields = cache_definition.map_or_else(Vec::new, |cache| {
      row_field_indexes
        .iter()
        .enumerate()
        .filter_map(|(position, &field)| {
          let index = usize::try_from(field).ok()?;
          let items = cache
            .cache_fields
            .cache_field
            .get(index)?
            .shared_items
            .as_ref()?;
          let has_missing = items.shared_items_choice.iter().any(|item| {
            matches!(item, x::SharedItemsChoice::MissingItem(item) if item.caption.is_none())
          });
          if !has_missing {
            return None;
          }
          let has_literal = cache_field_items
            .get(index)?
            .iter()
            .any(|text| matches!(text.as_str(), "(blank)" | "(空白)"));
          (!has_literal).then_some(position)
        })
        .collect()
    });
    // Differential formats are reapplied when the report is rebuilt. A
    // cached report already stores their visible result in its cell XFs.
    let format_models = if rebuild_on_load {
      pivot_table_format_models(definition)
    } else {
      Vec::new()
    };
    let show_drill = definition.show_drill.is_none_or(|value| value.as_bool());
    let field_shows_drill = |field_index, has_following_field| {
      show_drill
        && olap_cache.map_or(has_following_field, |cache| {
          olap_field_can_drill(cache, field_index)
        })
    };
    let row_field_layouts = pivot_row_field_layouts(definition, field_shows_drill);
    let column_field_layouts = column_field_indexes
      .iter()
      .enumerate()
      .map(|(position, &index)| PivotAxisFieldLayout {
        offset: position as u32,
        packed_levels: 0,
        show_drill: field_shows_drill(index, position + 1 < column_field_indexes.len()),
      })
      .collect::<Vec<_>>();
    let format_row_lines = pivot_format_axis_lines(
      definition
        .row_items
        .as_ref()
        .map(|items| items.row_item.as_slice()),
      &row_field_indexes,
      &output_geometry,
      PivotFormatAxis::Row,
      &row_field_layouts,
    );
    let format_column_lines = pivot_format_axis_lines(
      definition
        .column_items
        .as_ref()
        .map(|items| items.row_item.as_slice()),
      &column_field_indexes,
      &output_geometry,
      PivotFormatAxis::Column,
      &column_field_layouts,
    );
    let column_subheading_spans = if !rebuild_on_load
      && let Some((&PIVOT_FORMAT_DATA_DIMENSION, fields)) = column_field_indexes.split_last()
    {
      (0..fields.len())
        .map(|level| column_subheading_spans(&format_column_lines, level))
        .collect()
    } else {
      Vec::new()
    };
    let builtin_frame_ranges = pivot_builtin_frame_ranges(
      definition,
      &output_geometry,
      &format_row_lines,
      &format_column_lines,
    );
    let row_field_number_format_ids = pivot_axis_field_number_format_ids(
      definition,
      &row_field_indexes,
      &cache_field_number_format_ids,
      &source_field_number_format_ids,
    );
    let column_field_number_format_ids = pivot_axis_field_number_format_ids(
      definition,
      &column_field_indexes,
      &cache_field_number_format_ids,
      &source_field_number_format_ids,
    );
    let worksheet_report = unsupported_data_field_positions
      .is_empty()
      .then(|| WorksheetPivotReport::from_definition(definition, &cache_field_names))
      .flatten();
    let mut worksheet_refresh = if let (Some(report), Some(cache)) =
      (worksheet_report.as_ref(), refresh_cache)
      && context.styles.has_explicit_ui_language()
    {
      report
        .refresh(package, definition, cache, context, &cache_field_items)
        .unwrap_or_default()
    } else {
      HashMap::new()
    };
    if let Some((cache, strings)) = repair {
      worksheet_refresh.extend(repaired_pivot_captions(
        definition,
        cache,
        context,
        strings,
        &format_row_lines,
        &format_column_lines,
        &row_field_layouts,
      ));
    }
    let is_count = definition
      .data_fields
      .as_ref()
      .and_then(|fields| fields.data_field.first())
      .is_some_and(|field| field.subtotal == Some(x::DataConsolidateFunctionValues::Count));
    let data_cell_text_overrides =
      if let Some(cache) = refresh_cache.filter(|_| is_count && rebuild_on_load) {
        let source_cache = pivot_source_cache_table(package, cache, context, cache.record_count)
          .ok()
          .flatten();
        let records = cache_part
          .and_then(|part| part.pivot_table_cache_records_part(package))
          .and_then(|part| part.root_element(package).ok());
        let source_field_number_format_codes = source_field_number_format_ids
          .iter()
          .map(|id| {
            id.and_then(|id| context.styles.number_format_code(id))
              .map(ToString::to_string)
          })
          .collect::<Vec<_>>();
        pivot_count_data_cell_text_overrides(
          definition,
          PivotCountOverrideContext {
            records,
            source_cache: source_cache.as_ref(),
            cache_field_items: &cache_field_items,
            cache_field_item_values: &pivot_cache_field_item_values(cache),
            cache_field_grouped: &pivot_cache_field_grouped(cache),
            source_field_number_format_codes: &source_field_number_format_codes,
            date_1904: context.date_1904,
            format_locale: context.styles.output_format_locale(),
          },
        )
      } else {
        Vec::new()
      };
    Ok(Self {
      name: definition.name.clone(),
      cache_id: definition.cache_id,
      rebuild_on_load,
      location_reference: definition.location.reference.clone(),
      printable_location_reference,
      output_geometry,
      first_header_row: definition.location.first_header_row,
      first_data_row: definition.location.first_data_row,
      first_data_column: definition.location.first_data_column,
      calculated_only_data_fields,
      data_layout_axis,
      style_name,
      olap_cache: olap_cache.is_some(),
      column_field_indents: column_field_layouts
        .iter()
        .map(|layout| layout.indent_level())
        .collect(),
      column_subheading_spans,
      item_print_titles: definition
        .item_print_titles
        .is_some_and(|value| value.as_bool()),
      row_field_layouts,
      zero_compact_indent: definition.indent == Some(0),
      style_show_row_headers: definition
        .pivot_table_style
        .as_ref()
        .and_then(|style| style.show_row_headers)
        .is_some_and(|value| value.as_bool()),
      style_show_column_headers: definition
        .pivot_table_style
        .as_ref()
        .and_then(|style| style.show_column_headers)
        .is_some_and(|value| value.as_bool()),
      style_show_row_stripes: definition
        .pivot_table_style
        .as_ref()
        .and_then(|style| style.show_row_stripes)
        .is_some_and(|value| value.as_bool()),
      style_show_column_stripes: definition
        .pivot_table_style
        .as_ref()
        .and_then(|style| style.show_column_stripes)
        .is_some_and(|value| value.as_bool()),
      style_show_last_column: definition
        .pivot_table_style
        .as_ref()
        .and_then(|style| style.show_last_column)
        .is_some_and(|value| value.as_bool()),
      pivot_fields: definition
        .pivot_fields
        .as_ref()
        .map_or(0, |fields| fields.pivot_field.len()),
      row_fields: definition
        .row_fields
        .as_ref()
        .map_or(0, |fields| fields.field.len()),
      column_fields: definition
        .column_fields
        .as_ref()
        .map_or(0, |fields| fields.field.len()),
      page_fields: definition
        .page_fields
        .as_ref()
        .map_or(0, |fields| fields.page_field.len()),
      data_fields: definition
        .data_fields
        .as_ref()
        .map_or(0, |fields| fields.data_field.len()),
      filters: definition
        .pivot_filters
        .as_ref()
        .map_or(0, |filters| filters.pivot_filter.len()),
      formats: definition
        .formats
        .as_ref()
        .map_or(0, |formats| formats.format.len()),
      compact: definition.compact.is_none_or(|value| value.as_bool()),
      row_grand_totals: definition
        .row_grand_totals
        .is_none_or(|value| value.as_bool()),
      column_grand_totals: definition
        .column_grand_totals
        .is_none_or(|value| value.as_bool()),
      data_caption: decode_excel_escaped_text(&definition.data_caption),
      grand_total_caption: definition
        .grand_total_caption
        .as_deref()
        .map(decode_excel_escaped_text),
      row_header_caption: definition
        .row_header_caption
        .as_deref()
        .map(decode_excel_escaped_text),
      column_header_caption: definition
        .column_header_caption
        .as_deref()
        .map(decode_excel_escaped_text),
      missing_caption: definition
        .missing_caption
        .as_deref()
        .map(decode_excel_escaped_text),
      show_missing: definition.show_missing.is_some_and(|value| value.as_bool()),
      error_caption: definition
        .error_caption
        .as_deref()
        .map(decode_excel_escaped_text),
      show_error: definition.show_error.is_some_and(|value| value.as_bool()),
      row_field_indexes,
      generated_blank_row_fields,
      column_field_indexes,
      row_field_names: row_field_names(definition.row_fields.as_ref(), &cache_field_names),
      column_field_names: column_field_names(definition.column_fields.as_ref(), &cache_field_names),
      row_field_number_format_ids,
      column_field_number_format_ids,
      data_field_names: data_field_names(
        definition.data_fields.as_ref(),
        &cache_field_names,
        &unsupported_data_field_positions,
      ),
      data_field_number_format_ids: data_field_number_format_ids(
        definition.data_fields.as_ref(),
        &unsupported_data_field_positions,
      ),
      data_cell_text_overrides,
      worksheet_report,
      worksheet_refresh,
      page_field_models: page_field_models(definition, &cache_field_names, &cache_field_items),
      format_item_names: if format_models.is_empty() {
        Vec::new()
      } else {
        cache_field_items
      },
      format_models,
      format_row_lines,
      format_column_lines,
      builtin_frame_ranges,
      has_cache_definition_part,
      has_extensions: definition.pivot_table_definition_extension_list.is_some(),
      flag_count: pivot_table_flag_count(definition),
    })
  }
}

fn pivot_cache_field_names(cache: &x::PivotCacheDefinition) -> Vec<String> {
  cache
    .cache_fields
    .cache_field
    .iter()
    .map(|field| field.caption.clone().unwrap_or_else(|| field.name.clone()))
    .collect()
}

fn pivot_cache_field_raw_names(cache: &x::PivotCacheDefinition) -> Vec<String> {
  cache
    .cache_fields
    .cache_field
    .iter()
    .map(|field| field.name.clone())
    .collect()
}

fn pivot_cache_field_items(cache: &x::PivotCacheDefinition) -> Vec<Vec<String>> {
  cache
    .cache_fields
    .cache_field
    .iter()
    .map(|field| {
      field
        .shared_items
        .as_ref()
        .map(|shared| {
          shared
            .shared_items_choice
            .iter()
            .map(pivot_cache_shared_item_text)
            .collect()
        })
        .unwrap_or_default()
    })
    .collect()
}

fn pivot_cache_field_item_values(cache: &x::PivotCacheDefinition) -> Vec<Vec<PivotCacheItemValue>> {
  cache
    .cache_fields
    .cache_field
    .iter()
    .map(|field| {
      field
        .shared_items
        .as_ref()
        .map(|shared| {
          shared
            .shared_items_choice
            .iter()
            .map(pivot_cache_shared_item_value)
            .collect()
        })
        .unwrap_or_default()
    })
    .collect()
}

fn pivot_cache_field_number_format_ids(cache: &x::PivotCacheDefinition) -> Vec<Option<u32>> {
  cache
    .cache_fields
    .cache_field
    .iter()
    .map(|field| field.number_format_id)
    .collect()
}

fn pivot_cache_field_grouped(cache: &x::PivotCacheDefinition) -> Vec<bool> {
  cache
    .cache_fields
    .cache_field
    .iter()
    .map(|field| field.field_group.is_some())
    .collect()
}

fn pivot_cache_source_number_format_ids(
  package: &SpreadsheetDocument,
  cache: &x::PivotCacheDefinition,
) -> Result<Vec<Option<u32>>> {
  let Some(x::CacheSourceChoice::WorksheetSource(source)) =
    cache.cache_source.cache_source_choice.as_ref()
  else {
    return Ok(Vec::new());
  };
  let (Some(sheet_name), Some(reference)) = (source.sheet.as_deref(), source.reference.as_deref())
  else {
    return Ok(Vec::new());
  };
  let Some(source_range) = CellRange::parse_a1_range(reference) else {
    return Ok(Vec::new());
  };
  let workbook_part = package.workbook_part()?;
  let workbook = workbook_part.root_element(package)?.clone();
  let Some(workbook_sheet) = workbook
    .sheets
    .sheet
    .iter()
    .find(|sheet| sheet.name == sheet_name)
  else {
    return Ok(Vec::new());
  };
  let Some(PartRef::WorksheetPart(worksheet_part)) =
    workbook_part.get_part_by_id(package, workbook_sheet.id.as_str())
  else {
    return Ok(Vec::new());
  };
  let styles = StylesCatalog::from_workbook_part(
    package,
    &workbook_part,
    &crate::localization::OfficeLocaleContext::default(),
  )?;
  let worksheet = worksheet_part.root_element(package)?.clone();
  let mut field_formats = Vec::new();
  for column in source_range.start.col..=source_range.end.col {
    field_formats.push(source_column_number_format_id(
      &worksheet,
      &styles,
      source_range,
      column,
    ));
  }
  Ok(field_formats)
}

fn pivot_cache_source_field_names(
  package: &SpreadsheetDocument,
  cache: &x::PivotCacheDefinition,
  shared_strings: &[SharedStringModel],
) -> Result<Vec<String>> {
  let Some(x::CacheSourceChoice::WorksheetSource(source)) =
    cache.cache_source.cache_source_choice.as_ref()
  else {
    return Ok(Vec::new());
  };
  let (Some(sheet_name), Some(reference)) = (source.sheet.as_deref(), source.reference.as_deref())
  else {
    return Ok(Vec::new());
  };
  let Some(source_range) = CellRange::parse_a1_range(reference) else {
    return Ok(Vec::new());
  };
  let workbook_part = package.workbook_part()?;
  let workbook = workbook_part.root_element(package)?.clone();
  let Some((workbook_sheet_index, workbook_sheet)) = workbook
    .sheets
    .sheet
    .iter()
    .enumerate()
    .find(|(_, sheet)| sheet.name == sheet_name)
  else {
    return Ok(Vec::new());
  };
  let worksheet_part = match workbook_part.get_part_by_id(package, workbook_sheet.id.as_str()) {
    Some(PartRef::WorksheetPart(part)) => Some(part),
    _ => workbook_part
      .worksheet_parts(package)
      .nth(workbook_sheet_index),
  };
  let Some(worksheet_part) = worksheet_part else {
    return Ok(Vec::new());
  };
  let worksheet = worksheet_part.root_element(package)?.clone();
  Ok(pivot_source_field_names_from_worksheet(
    &worksheet,
    source_range,
    shared_strings,
  ))
}

fn pivot_cache_current_sheet_source_field_names(
  cache: &x::PivotCacheDefinition,
  current_sheet_name: &str,
  worksheet: &x::Worksheet,
  shared_strings: &[SharedStringModel],
) -> Option<Vec<String>> {
  let x::CacheSourceChoice::WorksheetSource(source) =
    cache.cache_source.cache_source_choice.as_ref()?
  else {
    return None;
  };
  let (Some(sheet_name), Some(reference)) = (source.sheet.as_deref(), source.reference.as_deref())
  else {
    return None;
  };
  if sheet_name != current_sheet_name {
    return None;
  }
  let source_range = CellRange::parse_a1_range(reference)?;
  Some(pivot_source_field_names_from_worksheet(
    worksheet,
    source_range,
    shared_strings,
  ))
}

fn pivot_source_field_names_from_worksheet(
  worksheet: &x::Worksheet,
  source_range: CellRange,
  shared_strings: &[SharedStringModel],
) -> Vec<String> {
  let header_cells = worksheet
    .sheet_data
    .row
    .iter()
    .flat_map(|row| row.cell.iter())
    .filter_map(|cell| {
      let address = cell
        .cell_reference
        .as_deref()
        .and_then(CellAddress::parse_a1)?;
      (address.row == source_range.start.row
        && address.col >= source_range.start.col
        && address.col <= source_range.end.col)
        .then_some((address.col, cell))
    })
    .collect::<HashMap<_, _>>();
  (source_range.start.col..=source_range.end.col)
    .map(|col| {
      header_cells
        .get(&col)
        .map(|cell| pivot_source_cell_value(cell, shared_strings).text())
        .unwrap_or_default()
    })
    .collect()
}

fn pivot_source_cache_table(
  package: &SpreadsheetDocument,
  cache: &x::PivotCacheDefinition,
  context: PivotTableImportContext<'_>,
  record_count: Option<u32>,
) -> Result<Option<PivotSourceCacheTable>> {
  let Some(x::CacheSourceChoice::WorksheetSource(source)) =
    cache.cache_source.cache_source_choice.as_ref()
  else {
    return Ok(None);
  };
  let (Some(sheet_name), Some(reference)) = (source.sheet.as_deref(), source.reference.as_deref())
  else {
    return Ok(None);
  };
  let Some(source_range) = CellRange::parse_a1_range(reference) else {
    return Ok(None);
  };
  let source_table = |worksheet: &x::Worksheet| {
    PivotSourceCacheTable::from_worksheet_source(
      worksheet,
      source_range,
      record_count,
      context.shared_strings,
    )
  };
  if sheet_name.eq_ignore_ascii_case(context.current_sheet_name) {
    return Ok(Some(source_table(context.current_worksheet)));
  }
  let workbook_part = package.workbook_part()?;
  let workbook = workbook_part.root_element(package)?.clone();
  let Some((workbook_sheet_index, workbook_sheet)) = workbook
    .sheets
    .sheet
    .iter()
    .enumerate()
    .find(|(_, sheet)| sheet.name.eq_ignore_ascii_case(sheet_name))
  else {
    return Ok(None);
  };
  let worksheet_part = match workbook_part.get_part_by_id(package, workbook_sheet.id.as_str()) {
    Some(PartRef::WorksheetPart(part)) => Some(part),
    _ => workbook_part
      .worksheet_parts(package)
      .nth(workbook_sheet_index),
  };
  let Some(worksheet_part) = worksheet_part else {
    return Ok(None);
  };
  Ok(Some(source_table(worksheet_part.root_element(package)?)))
}

fn source_column_number_format_id(
  worksheet: &x::Worksheet,
  styles: &StylesCatalog,
  source_range: CellRange,
  column: u32,
) -> Option<u32> {
  worksheet
    .sheet_data
    .row
    .iter()
    .filter(|row| {
      row.row_index.is_some_and(|row_index| {
        row_index > source_range.start.row && row_index <= source_range.end.row
      })
    })
    .flat_map(|row| row.cell.iter())
    .filter(|cell| {
      cell
        .cell_reference
        .as_deref()
        .and_then(CellAddress::parse_a1)
        .is_some_and(|address| address.col == column)
    })
    .filter_map(|cell| {
      cell
        .style_index
        .and_then(|style_index| styles.cell_xfs.get(style_index as usize))
        .and_then(|format| format.number_format_id)
        .filter(|id| *id != 0)
    })
    .next()
}

fn pivot_cache_shared_item_text(item: &x::SharedItemsChoice) -> String {
  pivot_cache_shared_item_value(item).text()
}

fn pivot_cache_shared_item_value(item: &x::SharedItemsChoice) -> PivotCacheItemValue {
  match item {
    x::SharedItemsChoice::MissingItem(item) => item
      .caption
      .as_ref()
      .map(|caption| PivotCacheItemValue::String(caption.clone()))
      .unwrap_or(PivotCacheItemValue::Empty),
    x::SharedItemsChoice::NumberItem(item) => item
      .caption
      .as_ref()
      .map(|caption| PivotCacheItemValue::String(caption.clone()))
      .unwrap_or(PivotCacheItemValue::Value(item.val)),
    x::SharedItemsChoice::BooleanItem(item) => item
      .caption
      .as_ref()
      .map(|caption| PivotCacheItemValue::String(caption.clone()))
      .unwrap_or_else(|| PivotCacheItemValue::Boolean(item.val.as_bool())),
    x::SharedItemsChoice::ErrorItem(item) => item
      .caption
      .as_ref()
      .map(|caption| PivotCacheItemValue::String(caption.clone()))
      .unwrap_or_else(|| PivotCacheItemValue::Error(item.val.clone())),
    x::SharedItemsChoice::StringItem(item) => {
      PivotCacheItemValue::String(item.caption.clone().unwrap_or_else(|| item.val.clone()))
    }
    x::SharedItemsChoice::DateTimeItem(item) => item
      .caption
      .as_ref()
      .map(|caption| PivotCacheItemValue::String(caption.clone()))
      .unwrap_or_else(|| {
        pivot_cache_datetime_serial(&item.val)
          .map(|serial| PivotCacheItemValue::DateTime {
            serial,
            text: item.val.clone(),
          })
          .unwrap_or_else(|| PivotCacheItemValue::String(item.val.clone()))
      }),
  }
}

fn format_pivot_cache_number(value: f64) -> String {
  if value.fract() == 0.0 {
    format!("{value:.0}")
  } else {
    let mut text = value.to_string();
    if text.contains('.') {
      while text.ends_with('0') {
        text.pop();
      }
      if text.ends_with('.') {
        text.pop();
      }
    }
    text
  }
}

fn pivot_cache_datetime_serial(text: &str) -> Option<f64> {
  // DateTime cache items are materialized as cells, and DataPilot stores them
  // as numeric items.
  let (date, time) = text.split_once('T')?;
  let mut date_parts = date.split('-');
  let year = date_parts.next()?.parse::<i64>().ok()?;
  let month = date_parts.next()?.parse::<i64>().ok()?;
  let day = date_parts.next()?.parse::<i64>().ok()?;
  let mut time_parts = time.split(':');
  let hour = time_parts.next()?.parse::<i64>().ok()?;
  let minute = time_parts.next()?.parse::<i64>().ok()?;
  let second = time_parts.next()?.parse::<i64>().ok()?;
  let unix_days = days_from_civil(year, month, day);
  let excel_epoch_unix_days = days_from_civil(1899, 12, 30);
  let day_serial = (unix_days - excel_epoch_unix_days) as f64;
  let time_serial = (hour * 3_600 + minute * 60 + second) as f64 / 86_400.0;
  Some(day_serial + time_serial)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
  let year = year - i64::from(month <= 2);
  let era = if year >= 0 { year } else { year - 399 } / 400;
  let year_of_era = year - era * 400;
  let month_prime = month + if month > 2 { -3 } else { 9 };
  let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
  let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
  era * 146_097 + day_of_era - 719_468
}

fn calculated_cache_field_indexes(cache: &x::PivotCacheDefinition) -> Vec<usize> {
  cache
    .cache_fields
    .cache_field
    .iter()
    .enumerate()
    .filter_map(|(index, field)| {
      field
        .formula
        .as_ref()
        .is_some_and(|formula| !formula.is_empty())
        .then_some(index)
    })
    .collect()
}

fn pivot_table_format_models(definition: &x::PivotTableDefinition) -> Vec<PivotTableFormatModel> {
  let Some(formats) = definition.formats.as_ref() else {
    return Vec::new();
  };
  formats
    .format
    .iter()
    .filter_map(|format| {
      let format_id = format.format_id?;
      let pivot_area = &format.pivot_area;
      let data_only = pivot_area.data_only.is_none_or(|value| value.as_bool());
      let label_only = pivot_area.label_only.is_some_and(|value| value.as_bool());
      let kind = if data_only {
        PivotTableFormatKind::Data
      } else if label_only {
        PivotTableFormatKind::Label
      } else {
        return None;
      };
      let selections: Vec<_> = pivot_area
        .pivot_area_references
        .iter()
        .flat_map(|references| &references.pivot_area_reference)
        .filter_map(|reference| {
          Some(PivotTableFormatSelection {
            dimension: reference.field? as i32,
            item_indexes: reference.field_item.iter().map(|item| item.val).collect(),
          })
        })
        .collect();
      let selection_count = selections
        .iter()
        .map(|selection| selection.item_indexes.len())
        .max()
        .unwrap_or(0)
        .max(1);
      Some(PivotTableFormatModel {
        format_id,
        kind,
        selections,
        selection_count,
      })
    })
    .collect()
}

fn pivot_format_axis_lines(
  items: Option<&[x::RowItem]>,
  field_indexes: &[i32],
  geometry: &PivotOutputGeometry,
  axis: PivotFormatAxis,
  field_layouts: &[PivotAxisFieldLayout],
) -> Vec<PivotFormatLineData> {
  let Some(items) = items.filter(|_| !field_indexes.is_empty()) else {
    return Vec::new();
  };
  items
    .iter()
    .enumerate()
    .map(|(index, item)| {
      let field_position =
        (item.repeated_item_count.unwrap_or(0) as usize).min(field_indexes.len() - 1);
      let fields = pivot_format_item_fields(item, field_indexes);
      format_axis_line(
        geometry,
        axis,
        field_layouts,
        index,
        field_position,
        fields,
        item.item_type == Some(x::ItemValues::Grand),
      )
    })
    .collect()
}

fn format_axis_line(
  geometry: &PivotOutputGeometry,
  axis: PivotFormatAxis,
  field_layouts: &[PivotAxisFieldLayout],
  index: usize,
  field_position: usize,
  fields: Vec<PivotFormatFieldData>,
  grand_total: bool,
) -> PivotFormatLineData {
  let layout = field_layouts
    .get(field_position)
    .copied()
    .unwrap_or_default();
  let member = fields
    .get(field_position)
    .is_some_and(|field| field.is_member && !field.subtotal);
  let (line, position) = match axis {
    PivotFormatAxis::Row => (
      geometry.data_start.row + index as u32,
      geometry.table_start.col + layout.offset,
    ),
    PivotFormatAxis::Column => (
      geometry.data_start.col + index as u32,
      geometry.table_start.row + geometry.header_rows + layout.offset,
    ),
  };
  PivotFormatLineData {
    line,
    position,
    field_position,
    indent_level: if member { layout.indent_level() } else { 0 },
    grand_total,
    fields,
  }
}

fn olap_field_can_drill(cache: &x::PivotCacheDefinition, field_index: i32) -> bool {
  let Some((hierarchy, level)) = olap_field_hierarchy_level(cache, field_index) else {
    return false;
  };
  if hierarchy.measure.is_some_and(|value| value.as_bool())
    || hierarchy.set.is_some_and(|value| value.as_bool())
    || hierarchy.attribute.is_some_and(|value| value.as_bool())
  {
    return false;
  }
  // The lower level can be omitted from the displayed axis. A second axis
  // entry, such as the data-layout field, does not add an OLAP level.
  let levels = hierarchy.count as usize;
  let saved_levels = hierarchy
    .fields_usage
    .as_ref()
    .map_or(0, |usage| usage.field_usage.len());
  level < levels.max(saved_levels).saturating_sub(1)
}

fn olap_field_hierarchy_level(
  cache: &x::PivotCacheDefinition,
  field_index: i32,
) -> Option<(&x::CacheHierarchy, usize)> {
  let field = cache
    .cache_fields
    .cache_field
    .get(usize::try_from(field_index).ok()?)?;
  if field
    .member_property_field
    .is_some_and(|value| value.as_bool())
  {
    return None;
  }
  let hierarchies = &cache.cache_hierarchies.as_ref()?.cache_hierarchy;
  let usage_level = |hierarchy: &x::CacheHierarchy| {
    hierarchy
      .fields_usage
      .as_ref()?
      .field_usage
      .iter()
      .position(|usage| usage.index == field_index)
  };
  if let Some(hierarchy) = field
    .hierarchy
    .and_then(|index| usize::try_from(index).ok())
    .and_then(|index| hierarchies.get(index))
  {
    let level = usage_level(hierarchy).or_else(|| field.level.map(|level| level as usize))?;
    return Some((hierarchy, level));
  }
  // Older grouped caches can retain the level only in fieldsUsage, whose
  // ordered entries map the cache fields back to the hierarchy.
  hierarchies
    .iter()
    .find_map(|hierarchy| usage_level(hierarchy).map(|level| (hierarchy, level)))
}

fn pivot_row_field_layouts(
  definition: &x::PivotTableDefinition,
  field_shows_drill: impl Fn(i32, bool) -> bool,
) -> Vec<PivotAxisFieldLayout> {
  let Some(row_fields) = definition.row_fields.as_ref() else {
    return Vec::new();
  };
  let mut column_offset = 0u32;
  let mut packed_indent = 0u32;
  let field_count = row_fields.field.len();
  row_fields
    .field
    .iter()
    .enumerate()
    .map(|(position, field)| {
      let layout = PivotAxisFieldLayout {
        offset: column_offset,
        packed_levels: packed_indent,
        show_drill: field_shows_drill(field.index, position + 1 < field_count),
      };
      if pivot_row_field_is_compact(definition, field) {
        packed_indent = packed_indent.saturating_add(1);
      } else {
        column_offset = column_offset.saturating_add(1);
        packed_indent = 0;
      }
      layout
    })
    .collect()
}

fn pivot_row_field_is_compact(definition: &x::PivotTableDefinition, field: &x::Field) -> bool {
  usize::try_from(field.index)
    .ok()
    .and_then(|index| {
      definition
        .pivot_fields
        .as_ref()
        .and_then(|fields| fields.pivot_field.get(index))
    })
    .is_some_and(|field| field.compact.is_none_or(|value| value.as_bool()))
}

fn pivot_builtin_frame_ranges(
  definition: &x::PivotTableDefinition,
  geometry: &PivotOutputGeometry,
  row_lines: &[PivotFormatLineData],
  column_lines: &[PivotFormatLineData],
) -> Vec<PivotFrameRange> {
  let mut ranges = Vec::new();
  let table_end = geometry.table_range.end;
  if geometry.data_start.col > geometry.table_start.col {
    if geometry.data_start.row > geometry.table_start.row {
      ranges.push(PivotFrameRange {
        range: CellRange::new(
          geometry.table_start,
          CellAddress {
            col: geometry.data_start.col - 1,
            row: geometry.data_start.row - 1,
          },
        ),
        horizontal_inner: false,
        field_frame: false,
      });
    }
    ranges.push(PivotFrameRange {
      range: CellRange::new(
        CellAddress {
          col: geometry.table_start.col,
          row: geometry.data_start.row,
        },
        CellAddress {
          col: geometry.data_start.col - 1,
          row: table_end.row,
        },
      ),
      horizontal_inner: false,
      field_frame: false,
    });
  }
  if geometry.data_start.row > geometry.table_start.row {
    ranges.push(PivotFrameRange {
      range: CellRange::new(
        CellAddress {
          col: geometry.data_start.col,
          row: geometry.table_start.row,
        },
        CellAddress {
          col: table_end.col,
          row: geometry.data_start.row - 1,
        },
      ),
      horizontal_inner: false,
      field_frame: false,
    });
  }
  ranges.extend(pivot_data_block_frame_ranges(
    geometry,
    row_lines,
    column_lines,
  ));
  ranges.extend(pivot_field_cell_frame_ranges(definition, geometry));
  ranges
}

fn pivot_data_block_frame_ranges(
  geometry: &PivotOutputGeometry,
  row_lines: &[PivotFormatLineData],
  column_lines: &[PivotFormatLineData],
) -> Vec<PivotFrameRange> {
  let mut rows = row_lines
    .iter()
    .filter(|line| pivot_format_line_adds_block_boundary(line, PivotFormatAxis::Row))
    .map(|line| line.line)
    .filter(|row| *row >= geometry.data_start.row && *row <= geometry.table_range.end.row)
    .collect::<Vec<_>>();
  rows.sort_unstable();
  rows.dedup();
  if rows.first().copied() != Some(geometry.data_start.row) {
    rows.insert(0, geometry.data_start.row);
  }
  rows.push(geometry.table_range.end.row + 1);

  let mut cols = column_lines
    .iter()
    .filter(|line| pivot_format_line_adds_block_boundary(line, PivotFormatAxis::Column))
    .map(|line| line.line)
    .filter(|col| *col >= geometry.data_start.col && *col <= geometry.table_range.end.col)
    .collect::<Vec<_>>();
  cols.sort_unstable();
  cols.dedup();
  if cols.first().copied() != Some(geometry.data_start.col) {
    cols.insert(0, geometry.data_start.col);
  }
  cols.push(geometry.table_range.end.col + 1);

  let mut ranges = Vec::new();
  for row_pair in rows.windows(2) {
    for col_pair in cols.windows(2) {
      let start = CellAddress {
        col: col_pair[0],
        row: row_pair[0],
      };
      let end = CellAddress {
        col: col_pair[1] - 1,
        row: row_pair[1] - 1,
      };
      if start.col <= end.col && start.row <= end.row {
        ranges.push(PivotFrameRange {
          range: CellRange::new(start, end),
          horizontal_inner: row_pair[1] - row_pair[0] > 1,
          field_frame: false,
        });
      }
    }
  }
  ranges
}

fn pivot_format_line_adds_block_boundary(
  line: &PivotFormatLineData,
  axis: PivotFormatAxis,
) -> bool {
  if pivot_format_line_has_subtotal(line) {
    return true;
  }
  let field_count = line.fields.len();
  line.fields.iter().enumerate().any(|(index, field)| {
    field.is_member
      && !field.subtotal
      && match axis {
        PivotFormatAxis::Row => index + 1 < field_count,
        PivotFormatAxis::Column => index + 1 < field_count,
      }
  })
}

fn pivot_field_cell_frame_ranges(
  definition: &x::PivotTableDefinition,
  geometry: &PivotOutputGeometry,
) -> Vec<PivotFrameRange> {
  let mut ranges = Vec::new();
  if geometry.header_rows > 0 {
    let row_field_count = definition
      .row_fields
      .as_ref()
      .map_or(0, |fields| fields.field.len() as u32);
    if row_field_count == 1 || !pivot_has_compact_row_field(definition) {
      for offset in 0..row_field_count {
        let address = CellAddress {
          col: geometry.table_start.col + offset,
          row: geometry.data_start.row - 1,
        };
        ranges.push(PivotFrameRange {
          range: CellRange::new(address, address),
          horizontal_inner: false,
          field_frame: true,
        });
      }
    }
    let column_field_count = pivot_column_field_count(definition);
    if column_field_count == 1 || !pivot_has_compact_row_field(definition) {
      for offset in 0..column_field_count {
        let address = CellAddress {
          col: geometry.data_start.col + offset,
          row: geometry.table_start.row,
        };
        ranges.push(PivotFrameRange {
          range: CellRange::new(address, address),
          horizontal_inner: false,
          field_frame: true,
        });
      }
    }
  }
  for offset in 0..definition
    .page_fields
    .as_ref()
    .map_or(0, |fields| fields.page_field.len() as u32)
  {
    let address = CellAddress {
      col: geometry.output_start.col + 1,
      row: geometry.output_start.row + offset,
    };
    ranges.push(PivotFrameRange {
      range: CellRange::new(address, address),
      horizontal_inner: false,
      field_frame: true,
    });
  }
  ranges
}

fn pivot_format_item_fields(item: &x::RowItem, field_indexes: &[i32]) -> Vec<PivotFormatFieldData> {
  let item_type = item.item_type.unwrap_or_default();
  let subtotal_item = pivot_format_item_is_subtotal(item_type);
  let explicit_fields = u32::try_from(item.member_property_index.len()).unwrap_or(u32::MAX);
  let subtotal_position = usize::try_from(
    item
      .repeated_item_count
      .unwrap_or(0)
      .saturating_add(explicit_fields)
      .saturating_sub(1),
  )
  .unwrap_or(usize::MAX);
  field_indexes
    .iter()
    .enumerate()
    .map(|(field_position, dimension)| {
      let continues = pivot_format_item_continues(item, field_position);
      let index = if *dimension == PIVOT_FORMAT_DATA_DIMENSION {
        item.index.map(|index| index as i32).unwrap_or(0)
      } else {
        pivot_format_member_index(item, field_position)
      };
      PivotFormatFieldData {
        dimension: *dimension,
        index,
        is_member: item_type == x::ItemValues::Data && !continues,
        subtotal: subtotal_item && field_position == subtotal_position,
        continues,
      }
    })
    .collect()
}

fn pivot_format_member_index(item: &x::RowItem, field_position: usize) -> i32 {
  let repeated = item.repeated_item_count.unwrap_or(0) as usize;
  if field_position < repeated {
    return -1;
  }
  item
    .member_property_index
    .get(field_position - repeated)
    .and_then(|member| member.val)
    .unwrap_or(0)
}

fn pivot_format_item_continues(item: &x::RowItem, field_position: usize) -> bool {
  let repeated = item.repeated_item_count.unwrap_or(0) as usize;
  field_position < repeated || field_position - repeated >= item.member_property_index.len()
}

fn pivot_format_item_is_subtotal(item_type: x::ItemValues) -> bool {
  matches!(
    item_type,
    x::ItemValues::Default
      | x::ItemValues::Sum
      | x::ItemValues::CountA
      | x::ItemValues::Average
      | x::ItemValues::Maximum
      | x::ItemValues::Minimum
      | x::ItemValues::Product
      | x::ItemValues::Count
      | x::ItemValues::StandardDeviation
      | x::ItemValues::StandardDeviationP
      | x::ItemValues::Variance
      | x::ItemValues::VarianceP
  )
}

fn page_field_models(
  definition: &x::PivotTableDefinition,
  cache_field_names: &[String],
  cache_field_items: &[Vec<String>],
) -> Vec<PivotPageFieldModel> {
  let Some(page_fields) = definition.page_fields.as_ref() else {
    return Vec::new();
  };
  page_fields
    .page_field
    .iter()
    .filter_map(|page_field| {
      let field_index = usize::try_from(page_field.field).ok()?;
      let field_name = page_field
        .caption
        .clone()
        .or_else(|| page_field.name.clone())
        .or_else(|| cache_field_names.get(field_index).cloned())
        .unwrap_or_default();
      if field_name.is_empty() {
        return None;
      }
      let pivot_field = definition
        .pivot_fields
        .as_ref()
        .and_then(|fields| fields.pivot_field.get(field_index));
      let value = page_field_value(page_field, pivot_field, cache_field_items.get(field_index));
      Some(PivotPageFieldModel { field_name, value })
    })
    .collect()
}

fn page_field_value(
  page_field: &x::PageField,
  pivot_field: Option<&x::PivotField>,
  cache_items: Option<&Vec<String>>,
) -> PivotPageFieldValue {
  let Some(pivot_field) = pivot_field else {
    return PivotPageFieldValue::All;
  };
  if let Some(item_index) = page_field.item {
    return pivot_field
      .items
      .as_ref()
      .and_then(|items| items.item.get(item_index as usize))
      .and_then(|item| page_item_member_text(item, cache_items))
      .map(PivotPageFieldValue::Member)
      .unwrap_or(PivotPageFieldValue::All);
  }
  let Some(items) = pivot_field.items.as_ref() else {
    return PivotPageFieldValue::All;
  };
  let hidden_data_items = items
    .item
    .iter()
    .filter(|item| page_item_is_data(item) && item.hidden.is_some_and(|hidden| hidden.as_bool()))
    .count();
  if hidden_data_items == 0
    && !pivot_field
      .multiple_item_selection_allowed
      .is_some_and(|value| value.as_bool())
  {
    return PivotPageFieldValue::All;
  }
  let mut visible = items
    .item
    .iter()
    .filter(|item| page_item_is_data(item) && !item.hidden.is_some_and(|hidden| hidden.as_bool()))
    .filter_map(|item| page_item_member_text(item, cache_items));
  let Some(first) = visible.next() else {
    return PivotPageFieldValue::All;
  };
  if visible.next().is_some() {
    PivotPageFieldValue::Multiple
  } else {
    PivotPageFieldValue::Member(first)
  }
}

fn page_item_is_data(item: &x::Item) -> bool {
  item
    .item_type
    .is_none_or(|item_type| item_type == x::ItemValues::Data)
}

fn page_item_member_text(item: &x::Item, cache_items: Option<&Vec<String>>) -> Option<String> {
  if let Some(name) = item.item_name.as_ref().filter(|name| !name.is_empty()) {
    return Some(name.clone());
  }
  let cache_index = item.index? as usize;
  cache_items.and_then(|items| items.get(cache_index).cloned())
}

struct PivotCountOverrideContext<'a> {
  records: Option<&'a x::PivotCacheRecords>,
  source_cache: Option<&'a PivotSourceCacheTable>,
  cache_field_items: &'a [Vec<String>],
  cache_field_item_values: &'a [Vec<PivotCacheItemValue>],
  cache_field_grouped: &'a [bool],
  source_field_number_format_codes: &'a [Option<String>],
  date_1904: bool,
  format_locale: Option<&'a str>,
}

fn pivot_count_data_cell_text_overrides(
  definition: &x::PivotTableDefinition,
  context: PivotCountOverrideContext<'_>,
) -> Vec<PivotDataCellTextOverride> {
  let Some(location) = CellRange::parse_a1_range(&definition.location.reference) else {
    return Vec::new();
  };
  if definition
    .column_fields
    .as_ref()
    .is_some_and(|fields| !fields.field.is_empty())
  {
    return Vec::new();
  }
  let row_field_indexes = definition
    .row_fields
    .as_ref()
    .map(|fields| {
      fields
        .field
        .iter()
        .filter_map(|field| usize::try_from(field.index).ok())
        .collect::<Vec<_>>()
    })
    .unwrap_or_default();
  if row_field_indexes.is_empty() {
    return Vec::new();
  }
  let Some(data_field) = definition
    .data_fields
    .as_ref()
    .and_then(|fields| fields.data_field.first())
  else {
    return Vec::new();
  };
  if data_field.subtotal != Some(x::DataConsolidateFunctionValues::Count) {
    return Vec::new();
  }
  let cache_records_table;
  let source_cache = if let Some(source_cache) = context.source_cache {
    source_cache
  } else if let Some(records) = context.records {
    cache_records_table =
      PivotSourceCacheTable::from_records(records, context.cache_field_item_values);
    &cache_records_table
  } else {
    return Vec::new();
  };
  let page_filters = pivot_cache_page_filters(
    definition,
    source_cache,
    context.cache_field_item_values,
    context.cache_field_grouped,
    context.source_field_number_format_codes,
    context.date_1904,
    context.format_locale,
  );
  let row_items = pivot_count_row_items(
    definition,
    &row_field_indexes,
    context.cache_field_items,
    context.cache_field_item_values,
  );
  if row_items.is_empty() {
    return Vec::new();
  }
  let mut counts = vec![0u32; row_items.len()];
  let mut detail_total = 0u32;
  let mut missing_detail_counts = HashMap::<Vec<String>, u32>::new();
  for record_index in 0..source_cache.rows.len() {
    if !source_cache_matches_page_filters(source_cache, record_index, &page_filters, false) {
      continue;
    }
    let mut matched_detail = false;
    for (row_position, row_item) in row_items.iter().enumerate() {
      if row_item.grand_total {
        continue;
      }
      if row_item.matches_source_record(source_cache, record_index, &row_field_indexes) {
        matched_detail |= row_item.detail;
        counts[row_position] += 1;
      }
    }
    if matched_detail {
      detail_total += 1;
    } else if let Some(values) =
      pivot_count_source_row_values(source_cache, record_index, &row_field_indexes)
    {
      *missing_detail_counts.entry(values).or_default() += 1;
    }
  }
  let total = detail_total
    + missing_detail_counts
      .values()
      .copied()
      .filter(|count| *count >= 2)
      .sum::<u32>();
  for (position, row_item) in row_items.iter().enumerate() {
    if row_item.grand_total {
      counts[position] = total;
    }
  }
  let data_col = location.start.col + definition.location.first_data_column;
  let data_row = location.start.row + definition.location.first_data_row;
  let mut overrides = counts
    .into_iter()
    .enumerate()
    .map(|(index, count)| PivotDataCellTextOverride {
      address: CellAddress {
        col: data_col,
        row: data_row + index as u32,
      },
      text: count.to_string(),
    })
    .collect::<Vec<_>>();
  if total > 0 {
    overrides.push(PivotDataCellTextOverride {
      address: CellAddress {
        col: data_col,
        row: data_row + row_items.len() as u32,
      },
      text: total.to_string(),
    });
  }
  overrides
}

#[derive(Clone, Debug)]
struct PivotCountRowItem {
  values: Vec<PivotCacheItemValue>,
  depth: usize,
  grand_total: bool,
  detail: bool,
}

impl PivotCountRowItem {
  fn matches_source_record(
    &self,
    source_cache: &PivotSourceCacheTable,
    record_index: usize,
    row_field_indexes: &[usize],
  ) -> bool {
    if self.grand_total {
      return true;
    }
    self
      .values
      .iter()
      .zip(row_field_indexes.iter())
      .take(self.depth)
      .all(|(value, field_index)| source_cache.item(record_index, *field_index, false) == *value)
  }
}

fn pivot_count_row_items(
  definition: &x::PivotTableDefinition,
  row_field_indexes: &[usize],
  cache_field_items: &[Vec<String>],
  cache_field_item_values: &[Vec<PivotCacheItemValue>],
) -> Vec<PivotCountRowItem> {
  let Some(row_items) = definition.row_items.as_ref() else {
    return Vec::new();
  };
  let mut current_values = vec![PivotCacheItemValue::Empty; row_field_indexes.len()];
  row_items
    .row_item
    .iter()
    .map(|row_item| {
      let item_type = row_item.item_type.unwrap_or(x::ItemValues::Data);
      let grand_total = item_type == x::ItemValues::Grand;
      let repeated = row_item.repeated_item_count.unwrap_or(0) as usize;
      let raw_depth = repeated + row_item.member_property_index.len();
      let depth = if grand_total {
        0
      } else if pivot_format_item_is_subtotal(item_type)
        || (item_type == x::ItemValues::Default && raw_depth < row_field_indexes.len())
      {
        raw_depth
      } else {
        row_field_indexes.len()
      }
      .min(row_field_indexes.len());
      let mut member_properties = row_item.member_property_index.iter();
      for field_position in 0..row_field_indexes.len() {
        if field_position >= repeated {
          let Some(member_index) = member_properties
            .next()
            .map(|property| property.val.unwrap_or(0))
            .and_then(|value| usize::try_from(value).ok())
          else {
            break;
          };
          let field_index = row_field_indexes[field_position];
          current_values[field_position] = pivot_row_item_cache_value(
            definition,
            field_index,
            member_index,
            cache_field_items,
            cache_field_item_values,
          )
          .unwrap_or(PivotCacheItemValue::Empty);
        }
      }
      PivotCountRowItem {
        values: current_values.clone(),
        depth,
        grand_total,
        detail: !grand_total && depth == row_field_indexes.len(),
      }
    })
    .collect()
}

fn pivot_count_source_row_values(
  source_cache: &PivotSourceCacheTable,
  record_index: usize,
  row_field_indexes: &[usize],
) -> Option<Vec<String>> {
  let values = row_field_indexes
    .iter()
    .map(|field_index| source_cache.item(record_index, *field_index, false))
    .collect::<Vec<_>>();
  values
    .iter()
    .all(|value| !value.is_empty())
    .then(|| values.into_iter().map(|value| value.text()).collect())
}

fn pivot_row_item_cache_value(
  definition: &x::PivotTableDefinition,
  field_index: usize,
  member_index: usize,
  cache_field_items: &[Vec<String>],
  cache_field_item_values: &[Vec<PivotCacheItemValue>],
) -> Option<PivotCacheItemValue> {
  let cache_index = pivot_definition_member(definition, field_index, member_index)?.index? as usize;
  cache_field_item_values
    .get(field_index)
    .and_then(|items| items.get(cache_index))
    .cloned()
    .or_else(|| {
      cache_field_items
        .get(field_index)
        .and_then(|items| items.get(cache_index))
        .map(|text| PivotCacheItemValue::String(text.clone()))
    })
}

fn pivot_definition_member(
  definition: &x::PivotTableDefinition,
  field_index: usize,
  member_index: usize,
) -> Option<&x::Item> {
  definition
    .pivot_fields
    .as_ref()?
    .pivot_field
    .get(field_index)?
    .items
    .as_ref()?
    .item
    .get(member_index)
}

fn pivot_cache_page_filters(
  definition: &x::PivotTableDefinition,
  source_cache: &PivotSourceCacheTable,
  cache_field_item_values: &[Vec<PivotCacheItemValue>],
  cache_field_grouped: &[bool],
  source_field_number_format_codes: &[Option<String>],
  date_1904: bool,
  format_locale: Option<&str>,
) -> Vec<PivotPageRecordFilter> {
  let Some(page_fields) = definition.page_fields.as_ref() else {
    return Vec::new();
  };
  page_fields
    .page_field
    .iter()
    .flat_map(|page_field| {
      let Some(field_index) = usize::try_from(page_field.field).ok() else {
        return Vec::new();
      };
      if cache_field_grouped
        .get(field_index)
        .copied()
        .unwrap_or(false)
      {
        return Vec::new();
      }
      let Some(pivot_field) = definition
        .pivot_fields
        .as_ref()
        .and_then(|fields| fields.pivot_field.get(field_index))
      else {
        return Vec::new();
      };
      let visible_items = pivot_field_source_visible_items(
        pivot_field,
        source_cache,
        field_index,
        cache_field_item_values.get(field_index).map(Vec::as_slice),
        source_field_number_format_codes
          .get(field_index)
          .and_then(Option::as_deref),
        date_1904,
        format_locale,
      );
      let visible_filter = visible_items.map(|items| PivotPageRecordFilter {
        field_index,
        kind: PivotSourceFilterKind::Group(items),
      });
      // PivotTableField::convertPageField sets PROP_SelectedPage, which
      // ScDPSaveDimension::SetCurrentPage applies only to already registered
      // save members.  The source cache is filtered later from member
      // visibility in dptabsrc.cxx::FilterCacheByPageDimensions; it is not an
      // unconditional source-record equality filter.
      visible_filter.into_iter().collect::<Vec<_>>()
    })
    .collect()
}

fn pivot_field_source_visible_items(
  pivot_field: &x::PivotField,
  source_cache: &PivotSourceCacheTable,
  field_index: usize,
  cache_items: Option<&[PivotCacheItemValue]>,
  number_format_code: Option<&str>,
  date_1904: bool,
  format_locale: Option<&str>,
) -> Option<Vec<PivotCacheItemValue>> {
  let items = pivot_field.items.as_ref()?;
  let mut source_members = pivot_source_field_members(
    source_cache,
    field_index,
    number_format_code,
    date_1904,
    format_locale,
  );
  if source_members.is_empty() {
    return None;
  }
  let mut changed = false;
  for item in &items.item {
    if !page_item_is_data(item) {
      continue;
    }
    let Some(value) = pivot_item_cache_value(item, cache_items) else {
      continue;
    };
    let text = pivot_member_display_text(&value, number_format_code, date_1904, format_locale);
    if let Some(member) = source_members
      .iter_mut()
      .rev()
      .find(|member| member.display_text == text)
    {
      member.visible = !item.hidden.is_some_and(|hidden| hidden.as_bool());
      changed = true;
    }
  }
  changed.then(|| {
    source_members
      .into_iter()
      .filter(|member| member.visible)
      .map(|member| member.value)
      .collect()
  })
}

#[derive(Clone, Debug)]
struct PivotSourceFieldMember {
  value: PivotCacheItemValue,
  display_text: String,
  visible: bool,
}

fn pivot_source_field_members(
  source_cache: &PivotSourceCacheTable,
  field_index: usize,
  number_format_code: Option<&str>,
  date_1904: bool,
  format_locale: Option<&str>,
) -> Vec<PivotSourceFieldMember> {
  let mut values = Vec::new();
  for row in &source_cache.rows {
    let value = row
      .get(field_index)
      .cloned()
      .unwrap_or(PivotCacheItemValue::Empty);
    if !values.contains(&value) {
      values.push(value);
    }
  }
  values.sort_by(pivot_cache_item_compare);
  values
    .into_iter()
    .map(|value| PivotSourceFieldMember {
      display_text: pivot_member_display_text(&value, number_format_code, date_1904, format_locale),
      value,
      visible: true,
    })
    .collect()
}

fn pivot_member_display_text(
  value: &PivotCacheItemValue,
  number_format_code: Option<&str>,
  date_1904: bool,
  format_locale: Option<&str>,
) -> String {
  match value {
    PivotCacheItemValue::Value(value) => {
      rendered_number_text_for_locale(
        &value.to_string(),
        number_format_code,
        None,
        ooxmlsdk_formula::DateSystem::excel_compatible(date_1904),
        format_locale,
      )
      .0
    }
    PivotCacheItemValue::DateTime { serial, .. } => {
      rendered_number_text_for_locale(
        &serial.to_string(),
        number_format_code,
        None,
        ooxmlsdk_formula::DateSystem::excel_compatible(date_1904),
        format_locale,
      )
      .0
    }
    _ => value.text(),
  }
}

fn pivot_cache_item_compare(
  left: &PivotCacheItemValue,
  right: &PivotCacheItemValue,
) -> std::cmp::Ordering {
  let left_rank = pivot_cache_item_type_rank(left);
  let right_rank = pivot_cache_item_type_rank(right);
  left_rank
    .cmp(&right_rank)
    .then_with(|| match (left, right) {
      (PivotCacheItemValue::Value(left), PivotCacheItemValue::Value(right))
      | (
        PivotCacheItemValue::DateTime { serial: left, .. },
        PivotCacheItemValue::DateTime { serial: right, .. },
      )
      | (PivotCacheItemValue::Value(left), PivotCacheItemValue::DateTime { serial: right, .. })
      | (PivotCacheItemValue::DateTime { serial: left, .. }, PivotCacheItemValue::Value(right)) => {
        left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal)
      }
      (PivotCacheItemValue::String(left), PivotCacheItemValue::String(right))
      | (PivotCacheItemValue::Error(left), PivotCacheItemValue::Error(right)) => left.cmp(right),
      (PivotCacheItemValue::Boolean(left), PivotCacheItemValue::Boolean(right)) => left.cmp(right),
      _ => std::cmp::Ordering::Equal,
    })
}

fn pivot_cache_item_type_rank(value: &PivotCacheItemValue) -> u8 {
  match value {
    PivotCacheItemValue::Value(_) | PivotCacheItemValue::DateTime { .. } => 0,
    PivotCacheItemValue::Boolean(_) => 1,
    PivotCacheItemValue::String(_) | PivotCacheItemValue::Error(_) => 2,
    PivotCacheItemValue::Empty => 3,
  }
}

fn pivot_item_cache_value(
  item: &x::Item,
  cache_items: Option<&[PivotCacheItemValue]>,
) -> Option<PivotCacheItemValue> {
  if let Some(name) = item.item_name.as_ref().filter(|name| !name.is_empty()) {
    return Some(PivotCacheItemValue::String(name.clone()));
  }
  let cache_index = item.index? as usize;
  cache_items.and_then(|items| items.get(cache_index).cloned())
}

fn source_cache_matches_page_filters(
  source_cache: &PivotSourceCacheTable,
  record_index: usize,
  page_filters: &[PivotPageRecordFilter],
  repeat_if_empty: bool,
) -> bool {
  page_filters.iter().all(|filter| {
    let value = source_cache.item(record_index, filter.field_index, repeat_if_empty);
    filter.kind.matches(&value)
  })
}

impl PivotSourceFilterKind {
  fn matches(&self, value: &PivotCacheItemValue) -> bool {
    match self {
      Self::Group(items) => items.contains(value),
    }
  }
}

fn record_cache_item_value(
  record: &x::PivotCacheRecord,
  field_index: usize,
  cache_field_item_values: &[Vec<PivotCacheItemValue>],
) -> PivotCacheItemValue {
  let Some(choice) = record.pivot_cache_record_choice.get(field_index) else {
    return PivotCacheItemValue::Empty;
  };
  match choice {
    x::PivotCacheRecordChoice::MissingItem(item) => item
      .caption
      .as_ref()
      .map(|caption| PivotCacheItemValue::String(caption.clone()))
      .unwrap_or(PivotCacheItemValue::Empty),
    x::PivotCacheRecordChoice::NumberItem(item) => item
      .caption
      .as_ref()
      .map(|caption| PivotCacheItemValue::String(caption.clone()))
      .unwrap_or(PivotCacheItemValue::Value(item.val)),
    x::PivotCacheRecordChoice::BooleanItem(item) => item
      .caption
      .as_ref()
      .map(|caption| PivotCacheItemValue::String(caption.clone()))
      .unwrap_or_else(|| PivotCacheItemValue::Boolean(item.val.as_bool())),
    x::PivotCacheRecordChoice::ErrorItem(item) => item
      .caption
      .as_ref()
      .map(|caption| PivotCacheItemValue::String(caption.clone()))
      .unwrap_or_else(|| PivotCacheItemValue::Error(item.val.clone())),
    x::PivotCacheRecordChoice::StringItem(item) => {
      PivotCacheItemValue::String(item.caption.clone().unwrap_or_else(|| item.val.clone()))
    }
    x::PivotCacheRecordChoice::DateTimeItem(item) => item
      .caption
      .as_ref()
      .map(|caption| PivotCacheItemValue::String(caption.clone()))
      .unwrap_or_else(|| {
        pivot_cache_datetime_serial(&item.val)
          .map(|serial| PivotCacheItemValue::DateTime {
            serial,
            text: item.val.clone(),
          })
          .unwrap_or_else(|| PivotCacheItemValue::String(item.val.clone()))
      }),
    x::PivotCacheRecordChoice::FieldItem(item) => cache_field_item_values
      .get(field_index)
      .and_then(|items| items.get(item.val as usize))
      .cloned()
      .unwrap_or(PivotCacheItemValue::Empty),
  }
}

fn stale_source_data_field_indexes(
  cache: &x::PivotCacheDefinition,
  source_field_names: &[String],
) -> Vec<usize> {
  if source_field_names.is_empty() {
    return Vec::new();
  }
  let cache_field_names = pivot_cache_field_raw_names(cache);
  cache
    .cache_fields
    .cache_field
    .iter()
    .enumerate()
    .filter_map(|(field_index, field)| {
      let database_field = field.database_field.is_none_or(|value| value.as_bool());
      let name = cache_field_names.get(field_index)?;
      (database_field
        && !name.is_empty()
        && !source_field_names
          .iter()
          .any(|source_name| source_name.eq_ignore_ascii_case(name)))
      .then_some(field_index)
    })
    .collect()
}

fn unsupported_data_field_positions(
  fields: Option<&x::DataFields>,
  calculated_cache_fields: &[usize],
  stale_source_data_fields: &[usize],
) -> Vec<usize> {
  let Some(fields) = fields else {
    return Vec::new();
  };
  fields
    .data_field
    .iter()
    .enumerate()
    .filter_map(|(position, field)| {
      let field_index = field.field as usize;
      (calculated_cache_fields.contains(&field_index)
        || stale_source_data_fields.contains(&field_index))
      .then_some(position)
    })
    .collect()
}

fn data_field_counts(
  fields: Option<&x::DataFields>,
  unsupported_data_field_positions: &[usize],
) -> (u32, u32) {
  let Some(fields) = fields else {
    return (0, 0);
  };
  let total = fields.data_field.len() as u32;
  let unsupported = unsupported_data_field_positions.len() as u32;
  (total, unsupported)
}

fn printable_location_reference(
  reference: &str,
  unsupported_data_fields: u32,
  calculated_only_data_fields: bool,
  data_layout_axis: PivotDataLayoutAxis,
) -> String {
  if unsupported_data_fields == 0 {
    return reference.to_string();
  }
  let Some(range) = CellRange::parse_a1_range(reference) else {
    return reference.to_string();
  };
  // Data dimensions expand the generated DataPilot output along the data
  // layout axis. The stale OOXML destination cache is reduced along that same
  // axis when calculated data fields are not part of the generated PDF model.
  match data_layout_axis {
    PivotDataLayoutAxis::Columns | PivotDataLayoutAxis::Hidden => {
      let width = range.end.col.saturating_sub(range.start.col) + 1;
      let printable_width = width.saturating_sub(unsupported_data_fields).max(2);
      let printable_end_col = range.start.col + printable_width - 1;
      let printable_end_row = if calculated_only_data_fields
        && data_layout_axis == PivotDataLayoutAxis::Columns
        && range.end.row > range.start.row
      {
        range.end.row - 1
      } else {
        range.end.row
      };
      CellRange::new(
        range.start,
        CellAddress {
          col: printable_end_col.min(range.end.col),
          row: printable_end_row,
        },
      )
    }
    PivotDataLayoutAxis::Rows => {
      let height = range.end.row.saturating_sub(range.start.row) + 1;
      let printable_height = height.saturating_sub(unsupported_data_fields).max(2);
      let printable_end_row = range.start.row + printable_height - 1;
      CellRange::new(
        range.start,
        CellAddress {
          col: range.end.col,
          row: printable_end_row.min(range.end.row),
        },
      )
    }
  }
  .to_a1_range_string()
}

fn pivot_output_geometry(
  definition: &x::PivotTableDefinition,
  printable_reference: &str,
) -> PivotOutputGeometry {
  let location = CellRange::parse_a1_range(printable_reference)
    .or_else(|| CellRange::parse_a1_range(&definition.location.reference))
    .unwrap_or_default();
  // OOXML location is the insertion start plus a persisted cached area; Calc
  // recomputes member/data starts and table/result ends from row/column fields
  // and the data result matrix.
  let page_fields = definition
    .page_fields
    .as_ref()
    .map_or(0u32, |fields| fields.page_field.len() as u32);
  let page_rows = if page_fields > 0 { page_fields + 1 } else { 0 };
  let output_start = CellAddress {
    col: location.start.col,
    row: location.start.row.saturating_sub(page_rows),
  };
  let table_start = CellAddress {
    col: output_start.col,
    row: output_start.row + page_rows,
  };
  let header_rows = if definition.location.first_header_row == 0 {
    0
  } else if pivot_header_layout(definition) && pivot_column_field_count(definition) == 0 {
    2
  } else {
    1
  };
  let row_field_columns = pivot_columns_for_row_fields(definition);
  let column_field_rows = pivot_column_field_count(definition);
  // ScDPOutput::CalcSizes recomputes mnDataStartCol from the generated row
  // field column count, and mnDataStartRow from header rows plus column field
  // levels.  The OOXML firstDataCol/firstDataRow values describe Excel's stale
  // cached output range and are not used as lower bounds by Calc.
  let data_start_col_offset = row_field_columns;
  let data_start_row_offset = header_rows + column_field_rows;
  let data_start = CellAddress {
    col: table_start.col + data_start_col_offset,
    row: table_start.row + data_start_row_offset,
  };
  // Calc takes mnRowCount/mnColCount from the generated DataPilot result
  // matrix.  The PDF bridge still prints the imported cached sheetData, so the
  // printable location range is the closest upstream-backed matrix boundary;
  // printable_location_reference() has already reduced it for unsupported data
  // fields.
  let data_rows = location.end.row.saturating_sub(data_start.row) + 1;
  let data_columns = location.end.col.saturating_sub(data_start.col) + 1;
  let end = CellAddress {
    col: data_start.col + data_columns - 1,
    row: data_start.row + data_rows - 1,
  };
  let whole_range = CellRange::new(output_start, end);
  let table_range = CellRange::new(
    table_start,
    CellAddress {
      col: end.col,
      row: end.row,
    },
  );
  let result_range = CellRange::new(
    data_start,
    CellAddress {
      col: end.col,
      row: end.row,
    },
  );
  PivotOutputGeometry {
    whole_range,
    table_range,
    result_range,
    output_start,
    table_start,
    data_start,
    row_field_columns,
    column_field_rows,
    header_rows,
    data_rows,
    data_columns,
  }
}

fn pivot_header_layout(definition: &x::PivotTableDefinition) -> bool {
  // Excel writes `location/@firstHeaderRow=2` for the grid-header layout
  // when there is no column field.  LibreOffice's XLS exporter derives that
  // value directly from ScDPObject::GetHeaderLayout(), while ScDPOutput adds
  // the second header row only for an empty column axis.  Treating every
  // imported PivotTable as the one-row standard layout moves refreshed row
  // labels and the result matrix up by one row.
  definition.location.first_header_row > 1 && pivot_column_field_count(definition) == 0
}

fn pivot_columns_for_row_fields(definition: &x::PivotTableDefinition) -> u32 {
  let Some(row_fields) = definition.row_fields.as_ref() else {
    return 0;
  };
  let row_field_count = row_fields.field.len() as u32;
  if !pivot_has_compact_row_field(definition) {
    return row_field_count;
  }
  let compact_flags = row_fields
    .field
    .iter()
    .map(|field| {
      usize::try_from(field.index)
        .ok()
        .and_then(|index| {
          definition
            .pivot_fields
            .as_ref()
            .and_then(|fields| fields.pivot_field.get(index))
        })
        .is_none_or(|field| field.compact.is_none_or(|value| value.as_bool()))
    })
    .collect::<Vec<_>>();
  let mut columns = compact_flags.iter().filter(|compact| !**compact).count() as u32;
  if compact_flags.last().copied().unwrap_or(false) {
    columns += 1;
  }
  columns
}

fn pivot_has_compact_row_field(definition: &x::PivotTableDefinition) -> bool {
  definition.row_fields.as_ref().is_some_and(|row_fields| {
    row_fields.field.iter().any(|field| {
      usize::try_from(field.index)
        .ok()
        .and_then(|index| {
          definition
            .pivot_fields
            .as_ref()
            .and_then(|fields| fields.pivot_field.get(index))
        })
        .is_some_and(|field| field.compact.is_none_or(|value| value.as_bool()))
    })
  })
}

fn pivot_column_field_count(definition: &x::PivotTableDefinition) -> u32 {
  definition
    .column_fields
    .as_ref()
    .map_or(0, |fields| fields.field.len() as u32)
}

fn data_layout_axis(definition: &x::PivotTableDefinition) -> PivotDataLayoutAxis {
  if fields_contain_data_layout(definition.row_fields.as_ref()) {
    PivotDataLayoutAxis::Rows
  } else if fields_contain_data_layout(definition.column_fields.as_ref()) {
    PivotDataLayoutAxis::Columns
  } else if definition.data_on_rows.is_some_and(|value| value.as_bool()) {
    PivotDataLayoutAxis::Rows
  } else if definition
    .data_fields
    .as_ref()
    .is_some_and(|fields| fields.data_field.len() > 1)
  {
    PivotDataLayoutAxis::Columns
  } else {
    PivotDataLayoutAxis::Hidden
  }
}

fn fields_contain_data_layout<T>(fields: Option<&T>) -> bool
where
  T: PivotAxisFields,
{
  fields.is_some_and(|fields| fields.fields().iter().any(|field| field.index == -2))
}

trait PivotAxisFields {
  fn fields(&self) -> &[x::Field];
}

impl PivotAxisFields for x::RowFields {
  fn fields(&self) -> &[x::Field] {
    &self.field
  }
}

impl PivotAxisFields for x::ColumnFields {
  fn fields(&self) -> &[x::Field] {
    &self.field
  }
}

fn row_field_names(fields: Option<&x::RowFields>, cache_field_names: &[String]) -> Vec<String> {
  fields
    .map(|fields| {
      fields
        .field
        .iter()
        .filter_map(|field| usize::try_from(field.index).ok())
        .filter_map(|index| cache_field_names.get(index).cloned())
        .collect()
    })
    .unwrap_or_default()
}

fn row_field_indexes(fields: Option<&x::RowFields>) -> Vec<i32> {
  fields
    .map(|fields| fields.field.iter().map(|field| field.index).collect())
    .unwrap_or_default()
}

fn column_field_names(
  fields: Option<&x::ColumnFields>,
  cache_field_names: &[String],
) -> Vec<String> {
  fields
    .map(|fields| {
      fields
        .field
        .iter()
        .filter_map(|field| usize::try_from(field.index).ok())
        .filter_map(|index| cache_field_names.get(index).cloned())
        .collect()
    })
    .unwrap_or_default()
}

fn column_field_indexes(fields: Option<&x::ColumnFields>) -> Vec<i32> {
  fields
    .map(|fields| fields.field.iter().map(|field| field.index).collect())
    .unwrap_or_default()
}

fn data_field_names(
  fields: Option<&x::DataFields>,
  cache_field_names: &[String],
  unsupported_data_field_positions: &[usize],
) -> Vec<String> {
  fields
    .map(|fields| {
      fields
        .data_field
        .iter()
        .enumerate()
        .filter(|(position, _)| !unsupported_data_field_positions.contains(position))
        .map(|(_, field)| field)
        .map(|field| {
          if let Some(name) = field.name.as_ref().filter(|name| !name.is_empty()) {
            return name.clone();
          }
          let field_name = cache_field_names
            .get(field.field as usize)
            .cloned()
            .unwrap_or_default();
          if field_name.is_empty() {
            return String::new();
          }
          data_field_default_name(field.subtotal, &field_name)
        })
        .filter(|name| !name.is_empty())
        .collect()
    })
    .unwrap_or_default()
}

fn data_field_default_name(
  subtotal: Option<x::DataConsolidateFunctionValues>,
  field_name: &str,
) -> String {
  let function = match subtotal.unwrap_or(x::DataConsolidateFunctionValues::Sum) {
    x::DataConsolidateFunctionValues::Average => "Average",
    x::DataConsolidateFunctionValues::Count => "Count",
    x::DataConsolidateFunctionValues::CountNumbers => "Count",
    x::DataConsolidateFunctionValues::Maximum => "Max",
    x::DataConsolidateFunctionValues::Minimum => "Min",
    x::DataConsolidateFunctionValues::Product => "Product",
    x::DataConsolidateFunctionValues::StandardDeviation => "StdDev",
    x::DataConsolidateFunctionValues::StandardDeviationP => "StdDevP",
    x::DataConsolidateFunctionValues::Sum => "Sum",
    x::DataConsolidateFunctionValues::Variance => "Var",
    x::DataConsolidateFunctionValues::VarianceP => "VarP",
  };
  format!("{function} - {field_name}")
}

fn data_field_number_format_ids(
  data_fields: Option<&x::DataFields>,
  unsupported_data_field_positions: &[usize],
) -> Vec<Option<u32>> {
  // MS-OI29500 18.10.1.22: an omitted measure format uses the default.
  // Source field formats describe the labels, not the aggregated values.
  data_fields
    .map(|fields| {
      fields
        .data_field
        .iter()
        .enumerate()
        .filter(|(position, _)| !unsupported_data_field_positions.contains(position))
        .map(|(_, data_field)| data_field.number_format_id)
        .collect()
    })
    .unwrap_or_default()
}

fn pivot_axis_field_number_format_ids(
  definition: &x::PivotTableDefinition,
  field_indexes: &[i32],
  cache_field_number_format_ids: &[Option<u32>],
  source_field_number_format_ids: &[Option<u32>],
) -> Vec<Option<u32>> {
  field_indexes
    .iter()
    .map(|field_index| {
      if *field_index < 0 {
        return None;
      }
      let field_index = *field_index as usize;
      definition
        .pivot_fields
        .as_ref()
        .and_then(|fields| fields.pivot_field.get(field_index))
        .and_then(|field| field.number_format_id)
        .filter(|id| *id != 0)
        .or_else(|| {
          cache_field_number_format_ids
            .get(field_index)
            .copied()
            .flatten()
            .filter(|id| *id != 0)
        })
        .or_else(|| {
          source_field_number_format_ids
            .get(field_index)
            .copied()
            .flatten()
            .filter(|id| *id != 0)
        })
    })
    .collect()
}

fn pivot_table_flag_count(definition: &x::PivotTableDefinition) -> usize {
  [
    definition.data_on_rows,
    definition.apply_number_formats,
    definition.apply_border_formats,
    definition.apply_font_formats,
    definition.apply_pattern_formats,
    definition.apply_alignment_formats,
    definition.apply_width_height_formats,
    definition.show_error,
    definition.show_missing,
    definition.show_drill,
    definition.print_drill,
    definition.preserve_formatting,
    definition.row_grand_totals,
    definition.column_grand_totals,
    definition.field_print_titles,
    definition.item_print_titles,
    definition.multiple_field_filters,
  ]
  .iter()
  .filter(|value| value.is_some_and(|value| value.as_bool()))
  .count()
}

#[cfg(test)]
mod tests {
  use super::*;
  use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
  use ooxmlsdk::parts::worksheet_part::WorksheetPart;
  use ooxmlsdk::sdk::SpreadsheetDocumentType;

  #[test]
  fn empty_pivot_placeholders_keep_cell_borders_without_named_style_paint() {
    // Office exports: empty Light16, Dark9 and custom whole-table/header/
    // total fills all print the same undecorated placeholder. Separately,
    // page-, row-, column- and values-only reports retain their styled cells.
    for (name, fields, location, styled_address) in [
      ("PivotStyleLight16", "", "A3:C20", None),
      ("PivotStyleDark9", "", "A3:C20", None),
      ("EmptyPivotProbe", "", "A3:C20", None),
      (
        "EmptyPivotProbe",
        r#"<rowFields count="1"><field x="0"/></rowFields>"#,
        "A3:A7",
        Some("A3"),
      ),
      (
        "PivotStyleLight16",
        r#"<pageFields count="1"><pageField fld="0" hier="-1"/></pageFields>"#,
        "A3",
        Some("A1"),
      ),
      (
        "PivotStyleLight16",
        r#"<rowFields count="1"><field x="0"/></rowFields>"#,
        "A3:A7",
        Some("A3"),
      ),
      (
        "PivotStyleLight16",
        r#"<colFields count="1"><field x="0"/></colFields>"#,
        "A3:D4",
        Some("A3"),
      ),
      (
        "PivotStyleLight16",
        r#"<dataFields count="1"><dataField name="Total Numbers" fld="0" subtotal="sum"/></dataFields>"#,
        "A3:A4",
        Some("A3"),
      ),
    ] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let worksheet = workbook
        .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
        .unwrap();
      let id = workbook
        .get_id_of_part(&package, &worksheet)
        .unwrap()
        .to_string();
      workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets></workbook>"#).into_bytes()).unwrap();
      worksheet.set_data(&mut package, br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="3"><c r="A3" s="1"/></row></sheetData></worksheet>"#.to_vec()).unwrap();
      let styles_part = workbook
        .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
        .unwrap();
      styles_part.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <borders count="2"><border/><border><left style="thin"><color rgb="FFABABAB"/></left><top style="thin"><color rgb="FFABABAB"/></top></border></borders>
        <cellXfs count="2"><xf borderId="0"/><xf borderId="1" applyBorder="1"/></cellXfs>
        <dxfs count="3">
          <dxf><fill><patternFill patternType="solid"><bgColor rgb="FFFF0000"/></patternFill></fill></dxf>
          <dxf><fill><patternFill patternType="solid"><bgColor rgb="FF00FF00"/></patternFill></fill></dxf>
          <dxf><fill><patternFill patternType="solid"><bgColor rgb="FF0000FF"/></patternFill></fill></dxf>
        </dxfs><tableStyles count="1"><tableStyle name="EmptyPivotProbe" pivot="1" table="0" count="3">
          <tableStyleElement type="wholeTable" dxfId="0"/><tableStyleElement type="headerRow" dxfId="1"/><tableStyleElement type="totalRow" dxfId="2"/>
        </tableStyle></tableStyles></styleSheet>"#.to_vec()).unwrap();
      let pivot_part = worksheet
        .add_new_part_auto_id::<_, PivotTablePart>(&mut package)
        .unwrap();
      let first_data_row = if styled_address == Some("A1") { 0 } else { 1 };
      pivot_part.set_data(&mut package, format!(r#"<pivotTableDefinition xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" name="Report" cacheId="0" dataCaption="Values">
        <location ref="{location}" firstHeaderRow="{first_data_row}" firstDataRow="{first_data_row}" firstDataCol="0"/>
        <pivotFields count="1"><pivotField/></pivotFields>{fields}
        <pivotTableStyleInfo name="{name}" showRowHeaders="1" showColHeaders="1" showRowStripes="1" showColStripes="1" showLastColumn="1"/>
      </pivotTableDefinition>"#).into_bytes()).unwrap();
      let import = super::super::import::ExcelImport::import_document(
        &package,
        &crate::LayoutOptions::default(),
      )
      .unwrap();
      let sheet = &import.sheets[0];
      let pivot = &sheet.resources.pivot_tables.tables[0];
      assert_eq!(pivot.pivot_fields, 1);
      if name == "EmptyPivotProbe" && styled_address.is_some() {
        for (row, expected) in [
          (3, RgbColor { r: 0, g: 255, b: 0 }),
          (4, RgbColor { r: 255, g: 0, b: 0 }),
          (7, RgbColor { r: 0, g: 0, b: 255 }),
        ] {
          assert_eq!(
            pivot_builtin_style_for_address(
              sheet,
              &import.styles,
              CellAddress { row, col: 1 },
              None
            )
            .fill,
            Some(expected)
          );
        }
      }
      if let Some(address) = styled_address {
        assert!(
          pivot_builtin_style_for_address(
            sheet,
            &import.styles,
            CellAddress::parse_a1(address).unwrap(),
            None,
          )
          .fill
          .is_some(),
          "{fields}"
        );
      } else {
        for row in 3..=20 {
          for col in 1..=3 {
            let style = pivot_builtin_style_for_address(
              sheet,
              &import.styles,
              CellAddress { row, col },
              None,
            );
            assert!(
              style.fill.is_none() && style.text_color.is_none() && !style.bold,
              "{name} row={row} col={col}"
            );
            assert!(
              style.borders.left.is_none()
                && style.borders.right.is_none()
                && style.borders.top.is_none()
                && style.borders.bottom.is_none()
            );
          }
        }
        let cell = sheet.cell_at(CellAddress::parse_a1("A3").unwrap()).unwrap();
        let borders = import.styles.borders_for_cell(cell.style_index);
        assert!(borders.left.is_some() && borders.top.is_some());
      }
    }
  }
}
