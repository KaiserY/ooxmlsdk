//! Cached BIFF pivot reports. The worksheet already contains the displayed
//! values. Reconstruct their axes and style regions without refreshing them.
use olecfsdk::xls::{
  BiffRecordData, SxAddlData, SxAddlTableStyleFlags as StyleFlags, SxAxis, SxLiRecord,
  SxLineItemType, SxViewFlags, SxViewRecord, XlsSheetRef,
};

use super::{
  CellAddress, CellRange, PivotAxisFieldLayout, PivotDataLayoutAxis, PivotFormatAxis,
  PivotFormatFieldData, PivotFormatLineData, PivotOutputGeometry, PivotTableCatalog,
  PivotTableModel, format_axis_line,
};
use crate::xlsx::legacy::{address, binary_text};

impl PivotTableCatalog {
  pub(in crate::xlsx) fn from_binary_sheet(sheet: XlsSheetRef<'_>) -> Self {
    let mut reports: Vec<Report<'_>> = Vec::new();
    for record in sheet.direct_records() {
      if let BiffRecordData::SxView(view) = &record.data {
        reports.push(Report {
          view,
          fields: [None; 2],
          lines: [None; 2],
          style: None,
          zero_compact_indent: false,
        });
        continue;
      }
      let Some(report) = reports.last_mut() else {
        continue;
      };
      match &record.data {
        // MS-XLS 2.4.292 omits empty axes. SXLI (2.4.293) keeps both
        // records, with the row lines first, even on a column-only report.
        BiffRecordData::SxIvd(fields) => {
          let axis = usize::from(report.view.row_field_count == 0 || report.fields[0].is_some());
          report.fields[axis] = Some(&fields.field_indices);
        }
        BiffRecordData::SxLi(lines) => {
          let axis = usize::from(report.lines[0].is_some());
          report.lines[axis] = Some(lines);
        }
        BiffRecordData::SxAddl(extra) => match &extra.data {
          SxAddlData::ViewVersion12 { flags, .. } => {
            // MS-XLS 2.4.273.109, cIndentInc. The high bit is fNoHeaders.
            report.zero_compact_indent = (flags.bits() >> 24) & 0x7f == 0;
          }
          SxAddlData::ViewTableStyle {
            flags, style_name, ..
          } if !style_name.characters.is_empty() => {
            report.style = Some((*flags, String::from_utf16_lossy(&style_name.characters)));
          }
          _ => {}
        },
        _ => {}
      }
    }
    Self {
      tables: reports.into_iter().filter_map(Report::model).collect(),
    }
  }
}

struct Report<'a> {
  view: &'a SxViewRecord,
  fields: [Option<&'a [i16]>; 2],
  lines: [Option<&'a SxLiRecord>; 2],
  style: Option<(StyleFlags, String)>,
  zero_compact_indent: bool,
}

impl Report<'_> {
  fn model(self) -> Option<PivotTableModel> {
    let view = self.view;
    let body = view.report_body;
    let table_start = address(body.first_row, body.first_column);
    let table_end = address(body.last_row, body.last_column);
    let table_range = CellRange::new(table_start, table_end);
    let data_start = address(view.first_data_row, view.first_data_column);
    if table_range.start != table_start || !table_range.contains(data_start) {
      return None;
    }
    let filters = u32::from(view.page_field_count);
    let output_start = CellAddress {
      row: table_start
        .row
        .saturating_sub(filters + u32::from(filters > 0))
        .max(1),
      ..table_start
    };
    let first_data_column = data_start.col - table_start.col;
    let first_data_row = data_start.row - table_start.row;
    let header_rows = u32::from(view.first_header_row.saturating_sub(body.first_row));
    let geometry = PivotOutputGeometry {
      whole_range: CellRange::new(output_start, table_end),
      table_range,
      result_range: CellRange::new(data_start, table_end),
      output_start,
      table_start,
      data_start,
      row_field_columns: first_data_column,
      column_field_rows: first_data_row.saturating_sub(header_rows),
      header_rows,
      data_rows: table_end.row - data_start.row + 1,
      data_columns: table_end.col - data_start.col + 1,
    };
    let [rows, columns] = self.fields.map(|idx| idx.unwrap_or_default());
    let row_field_layouts = layouts(rows, first_data_column);
    let column_layouts = layouts(columns, geometry.column_field_rows);
    let format_row_lines = axis_lines(
      &geometry,
      PivotFormatAxis::Row,
      rows,
      &row_field_layouts,
      self.lines[0],
    );
    let format_column_lines = axis_lines(
      &geometry,
      PivotFormatAxis::Column,
      columns,
      &column_layouts,
      self.lines[1],
    );
    let (flags, style_name) = self.style.unzip();
    let show = |flag| flags.is_some_and(|value| value.contains(flag));
    let reference = table_range.to_a1_range_string();
    Some(PivotTableModel {
      name: binary_text(&view.table_name.characters),
      cache_id: u32::try_from(view.cache_index).unwrap_or_default(),
      location_reference: reference.clone(),
      printable_location_reference: reference,
      output_geometry: geometry,
      first_data_row,
      first_data_column,
      first_header_row: header_rows,
      data_caption: binary_text(&view.data_name.characters),
      data_layout_axis: if view.data_position < 0 {
        PivotDataLayoutAxis::Hidden
      } else if view.data_axis.contains(SxAxis::ROW) {
        PivotDataLayoutAxis::Rows
      } else {
        PivotDataLayoutAxis::Columns
      },
      pivot_fields: usize::try_from(view.field_count).unwrap_or_default(),
      row_fields: rows.len(),
      column_fields: columns.len(),
      page_fields: usize::from(view.page_field_count),
      data_fields: usize::try_from(view.data_field_count).unwrap_or_default(),
      row_field_indexes: rows.iter().copied().map(i32::from).collect(),
      column_field_indexes: columns.iter().copied().map(i32::from).collect(),
      row_grand_totals: view.flags.contains(SxViewFlags::ROW_GRAND_TOTALS),
      column_grand_totals: view.flags.contains(SxViewFlags::COLUMN_GRAND_TOTALS),
      style_name,
      style_show_row_headers: show(StyleFlags::ROW_HEADERS),
      style_show_column_headers: show(StyleFlags::COLUMN_HEADERS),
      style_show_row_stripes: show(StyleFlags::ROW_STRIPES),
      style_show_column_stripes: show(StyleFlags::COLUMN_STRIPES),
      style_show_last_column: show(StyleFlags::LAST_COLUMN),
      zero_compact_indent: self.zero_compact_indent,
      row_field_layouts,
      column_field_indents: column_layouts
        .iter()
        .map(|axis| axis.indent_level())
        .collect(),
      format_row_lines,
      format_column_lines,
      ..Default::default()
    })
  }
}

fn layouts(fields: &[i16], width: u32) -> Vec<PivotAxisFieldLayout> {
  // Excel reserves the drill slot even when PrintDrillIndicators is off.
  // The synthetic Values field (-2) does not add a hierarchy level.
  let leaf = fields.iter().rposition(|&id| id >= 0).unwrap_or_default();
  fields
    .iter()
    .enumerate()
    .map(|(i, &id)| {
      // The cached field band can be narrower than the hierarchy.
      // Keep the depth of labels sharing the same worksheet position.
      let offset = (i as u32).min(width.saturating_sub(1));
      PivotAxisFieldLayout {
        offset,
        packed_levels: i as u32 - offset,
        show_drill: id >= 0 && i < leaf,
      }
    })
    .collect()
}

fn axis_lines(
  geometry: &PivotOutputGeometry,
  axis: PivotFormatAxis,
  fields: &[i16],
  layouts: &[PivotAxisFieldLayout],
  lines: Option<&SxLiRecord>,
) -> Vec<PivotFormatLineData> {
  let Some(lines) =
    lines.filter(|l| !fields.is_empty() && fields.len() == usize::from(l.axis_dimension_count))
  else {
    return Vec::new();
  };
  lines
    .items
    .iter()
    .enumerate()
    .map(|(index, line)| {
      // MS-XLS SXLIItem.cSic repeats a prefix from the preceding line.
      // Only isxviMac entries are displayed. Total rows carry no new label.
      let first = line.shared_prefix_count.max(0) as usize;
      let end = line.displayed_item_count.max(0) as usize;
      let grand = line.item_type == SxLineItemType::GrandTotal;
      let member = line.item_type == SxLineItemType::Data;
      let subtotal = !matches!(
        line.item_type,
        SxLineItemType::Blank | SxLineItemType::Data | SxLineItemType::GrandTotal
      );
      let entries = fields
        .iter()
        .zip(&line.item_indices)
        .enumerate()
        .map(|(i, (&dimension, &item))| PivotFormatFieldData {
          dimension: i32::from(dimension),
          index: i32::from(item),
          is_member: member && (first..end).contains(&i),
          subtotal: subtotal && i + 1 == end,
          continues: i < first,
        })
        .collect();
      format_axis_line(
        geometry,
        axis,
        layouts,
        index,
        first.min(fields.len() - 1),
        entries,
        grand,
      )
    })
    .collect()
}
