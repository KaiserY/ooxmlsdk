mod binary;

use std::ops::RangeInclusive;

use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
use ooxmlsdk::parts::table_definition_part::TableDefinitionPart;
use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;

use crate::error::Result;
use crate::model::{BorderStyle, RgbColor, TextStyle};

use super::styles::{BorderRecord, FillRecord, StylesCatalog, TableStyleRecord};
use super::worksheet::{CalcRow, CellAddress, CellRange};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TableResourceCatalog {
  pub(crate) id: u32,
  pub(crate) name: Option<String>,
  pub(crate) display_name: String,
  pub(crate) reference: String,
  pub(crate) range: Option<CellRange>,
  pub(crate) table_type: Option<x::TableValues>,
  pub(crate) header_rows: u32,
  pub(crate) totals_rows: u32,
  pub(crate) border_format_id: Option<u32>,
  pub(crate) columns: Vec<TableColumnModel>,
  pub(crate) has_sort_state: bool,
  pub(crate) style: TableStyleModel,
  pub(crate) has_extensions: bool,
  pub(crate) query_tables: usize,
  filtered_data_rows: Option<RangeInclusive<u32>>,
  hidden_rows: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TableColumnModel {
  pub(crate) id: u32,
  pub(crate) name: String,
  pub(crate) unique_name: Option<String>,
  pub(crate) totals_row_function: Option<x::TotalsRowFunctionValues>,
  pub(crate) totals_row_label: Option<String>,
  pub(crate) query_table_field_id: Option<u32>,
  pub(crate) has_calculated_formula: bool,
  pub(crate) has_totals_formula: bool,
  pub(crate) has_xml_column_properties: bool,
  pub(crate) has_extensions: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TableStyleModel {
  pub(crate) name: Option<String>,
  pub(crate) show_first_column: bool,
  pub(crate) show_last_column: bool,
  pub(crate) show_row_stripes: bool,
  pub(crate) show_column_stripes: bool,
}

impl TableResourceCatalog {
  pub(super) fn query_table_range(&self) -> Option<CellRange> {
    self
      .range
      .filter(|_| self.table_type == Some(x::TableValues::QueryTable))
  }

  pub(crate) fn from_part(
    package: &SpreadsheetDocument,
    part: &TableDefinitionPart,
  ) -> Result<Self> {
    let table = part.root_element(package)?;
    let range = CellRange::parse_a1_range(&table.reference);
    let header_rows = table.header_row_count.unwrap_or(1);
    let totals_rows = table.totals_row_count.unwrap_or(0);
    let filtered_data_rows = range.and_then(|range| {
      let filter = table.auto_filter.as_ref()?;
      // A table can show filter buttons while all criteria are cleared.
      if !filter
        .filter_column
        .iter()
        .any(|column| column.filter_column_choice.is_some())
      {
        return None;
      }
      let filtered = CellRange::parse_a1_range(filter.reference.as_deref()?)?;
      let first = range
        .start
        .row
        .saturating_add(header_rows)
        .max(filtered.start.row);
      let last = range
        .end
        .row
        .saturating_sub(totals_rows)
        .min(filtered.end.row);
      (first <= last).then_some(first..=last)
    });
    Ok(Self {
      id: table.id,
      name: table.name.clone(),
      display_name: table.display_name.clone(),
      reference: table.reference.clone(),
      range,
      table_type: table.table_type,
      header_rows,
      totals_rows,
      border_format_id: table.border_format_id,
      columns: table
        .table_columns
        .table_column
        .iter()
        .map(TableColumnModel::from_table_column)
        .collect(),
      has_sort_state: table.sort_state.is_some(),
      style: table
        .table_style_info
        .as_ref()
        .map(TableStyleModel::from_table_style_info)
        .unwrap_or_default(),
      has_extensions: table.table_extension_list.is_some(),
      query_tables: part.query_table_parts(package).count(),
      filtered_data_rows,
      hidden_rows: Vec::new(),
    })
  }

  pub(crate) fn set_row_visibility(&mut self, rows: &[CalcRow]) {
    self.hidden_rows = rows
      .iter()
      .filter(|row| row.hidden)
      .filter_map(|row| row.row_index)
      .filter(|row| {
        self
          .range
          .is_some_and(|range| (range.start.row..=range.end.row).contains(row))
      })
      .collect();
    self.hidden_rows.sort_unstable();
    self.hidden_rows.dedup();
  }

  pub(super) fn filtered_rows(&self) -> &[u32] {
    let Some(range) = &self.filtered_data_rows else {
      return &[];
    };
    let start = self.hidden_rows.partition_point(|row| row < range.start());
    let end = self.hidden_rows.partition_point(|row| row <= range.end());
    &self.hidden_rows[start..end]
  }

  fn visible_row_offset(&self, start: u32, row: u32) -> u32 {
    if row <= start {
      return 0;
    }
    let first = self.hidden_rows.partition_point(|hidden| *hidden < start);
    let last = self.hidden_rows.partition_point(|hidden| *hidden < row);
    row - start - (last - first) as u32
  }

  fn row_at_visible_offset(&self, start: u32, end: u32, offset: u32) -> Option<u32> {
    if start > end || offset >= self.visible_row_offset(start, end.saturating_add(1)) {
      return None;
    }
    // Select a visible row by rank without scanning long runs of hidden rows.
    let mut low = start;
    let mut high = end;
    while low < high {
      let middle = low + (high - low) / 2;
      if self.visible_row_offset(start, middle + 1) > offset {
        high = middle;
      } else {
        low = middle + 1;
      }
    }
    Some(low)
  }
}

// ECMA-376's table style precedence applies subsequent regions over earlier ones.
const TABLE_STYLE_PRECEDENCE: [x::TableStyleValues; 13] = [
  x::TableStyleValues::WholeTable,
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
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TableFill {
  Solid(RgbColor),
  Differential(u32),
}

impl TableFill {
  pub(super) fn resolve(self, styles: &StylesCatalog) -> Option<FillRecord> {
    match self {
      Self::Solid(color) => Some(FillRecord::solid(color)),
      Self::Differential(id) => styles.differential_fill_record(id).cloned(),
    }
  }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BuiltinTableCellStyle {
  pub(crate) fill: Option<TableFill>,
  pub(crate) text_color: Option<RgbColor>,
  pub(crate) bold: bool,
  pub(crate) borders: BorderRecord,
  pub(crate) outline_borders: BorderRecord,
  font_format_ids: [Option<u32>; TABLE_STYLE_PRECEDENCE.len()],
}

pub(crate) fn builtin_table_style_for_address(
  tables: &[TableResourceCatalog],
  styles: &StylesCatalog,
  address: CellAddress,
) -> BuiltinTableCellStyle {
  let Some(table) = tables
    .iter()
    .find(|table| table.range.is_some_and(|range| range.contains(address)))
  else {
    return BuiltinTableCellStyle::default();
  };
  let Some(range) = table.range else {
    return BuiltinTableCellStyle::default();
  };
  let mut result = table_style_for_address(table, styles, range, address);
  // Unlike cached data/header/totals DXFs, tableBorderDxfId paints the
  // table perimeter. It also applies when no named table style is selected.
  if let Some(outline) = table
    .border_format_id
    .and_then(|id| styles.differential_borders(id))
  {
    if address.col == range.start.col && outline.left.is_some() {
      result.outline_borders.left = outline.left;
    }
    if address.col == range.end.col && outline.right.is_some() {
      result.outline_borders.right = outline.right;
    }
    if address.row == range.start.row && outline.top.is_some() {
      result.outline_borders.top = outline.top;
    }
    if address.row == range.end.row && outline.bottom.is_some() {
      result.outline_borders.bottom = outline.bottom;
    }
  }
  result
}

fn table_style_for_address(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  range: CellRange,
  address: CellAddress,
) -> BuiltinTableCellStyle {
  let Some(name) = table.style.name.as_deref() else {
    return BuiltinTableCellStyle::default();
  };
  if let Some(style) = styles.table_style(name) {
    return custom_table_style(table, styles, style, range, address);
  }
  match name {
    "TableStyleLight1" => light1_style(table, styles, range, address),
    "TableStyleLight2" => light_accent_outline_style(table, styles, range, address, 4),
    "TableStyleLight3" => light_accent_outline_style(table, styles, range, address, 5),
    "TableStyleLight4" => light_accent_outline_style(table, styles, range, address, 6),
    "TableStyleLight5" => light_accent_outline_style(table, styles, range, address, 7),
    "TableStyleLight6" => light_accent_outline_style(table, styles, range, address, 8),
    "TableStyleLight7" => light_accent_outline_style(table, styles, range, address, 9),
    "TableStyleLight8" => light_accent_grid_style(table, styles, range, address, 1),
    "TableStyleLight9" => light_accent_grid_style(table, styles, range, address, 4),
    "TableStyleLight10" => light_accent_grid_style(table, styles, range, address, 5),
    "TableStyleLight11" => light_accent_grid_style(table, styles, range, address, 6),
    "TableStyleLight12" => light_accent_grid_style(table, styles, range, address, 7),
    "TableStyleLight13" => light_accent_grid_style(table, styles, range, address, 8),
    "TableStyleLight14" => light_accent_grid_style(table, styles, range, address, 9),
    "TableStyleLight15" => light_tinted_grid_style(table, styles, range, address, 1),
    "TableStyleLight16" => light_tinted_grid_style(table, styles, range, address, 4),
    "TableStyleLight17" => light_tinted_grid_style(table, styles, range, address, 5),
    "TableStyleLight18" => light_tinted_grid_style(table, styles, range, address, 6),
    "TableStyleLight19" => light_tinted_grid_style(table, styles, range, address, 7),
    "TableStyleLight20" => light_tinted_grid_style(table, styles, range, address, 8),
    "TableStyleLight21" => light_tinted_grid_style(table, styles, range, address, 9),
    "TableStyleMedium1" => medium_header_fill_style(
      table,
      styles,
      range,
      address,
      1,
      Some((0, -0.149_998_474_074_526_2)),
    ),
    "TableStyleMedium2" => medium2_style(table, styles, range, address),
    "TableStyleMedium3" => medium_header_fill_style(
      table,
      styles,
      range,
      address,
      5,
      Some((5, 0.799_981_688_894_314_4)),
    ),
    "TableStyleMedium4" => medium_header_fill_style(
      table,
      styles,
      range,
      address,
      6,
      Some((6, 0.799_981_688_894_314_4)),
    ),
    "TableStyleMedium5" => medium_header_fill_style(
      table,
      styles,
      range,
      address,
      7,
      Some((7, 0.799_981_688_894_314_4)),
    ),
    "TableStyleMedium6" => medium_header_fill_style(
      table,
      styles,
      range,
      address,
      8,
      Some((8, 0.799_981_688_894_314_4)),
    ),
    "TableStyleMedium7" => medium_header_fill_style(
      table,
      styles,
      range,
      address,
      9,
      Some((9, 0.799_981_688_894_314_4)),
    ),
    "TableStyleMedium8" => medium_inner_grid_style(table, styles, range, address, 1),
    "TableStyleMedium9" => medium_inner_grid_style(table, styles, range, address, 4),
    "TableStyleMedium10" => medium_inner_grid_style(table, styles, range, address, 5),
    "TableStyleMedium11" => medium_inner_grid_style(table, styles, range, address, 6),
    "TableStyleMedium12" => medium_inner_grid_style(table, styles, range, address, 7),
    "TableStyleMedium13" => medium_inner_grid_style(table, styles, range, address, 8),
    "TableStyleMedium14" => medium_inner_grid_style(table, styles, range, address, 9),
    "TableStyleMedium21" => medium_dark_header_style(table, styles, range, address, 9),
    "TableStyleMedium22" => medium_tinted_grid_style(table, styles, range, address, 1),
    "TableStyleMedium23" => medium_tinted_grid_style(table, styles, range, address, 4),
    "TableStyleMedium24" => medium_tinted_grid_style(table, styles, range, address, 5),
    "TableStyleMedium25" => medium_tinted_grid_style(table, styles, range, address, 6),
    "TableStyleMedium26" => medium_tinted_grid_style(table, styles, range, address, 7),
    "TableStyleMedium27" => medium_tinted_grid_style(table, styles, range, address, 8),
    "TableStyleMedium28" => medium_tinted_grid_style(table, styles, range, address, 9),
    "TableStyleDark11" => dark_split_accent_style(table, styles, range, address, 8, 9),
    _ => BuiltinTableCellStyle::default(),
  }
}

fn custom_table_style(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  style: &TableStyleRecord,
  table_range: CellRange,
  address: CellAddress,
) -> BuiltinTableCellStyle {
  let mut result = BuiltinTableCellStyle::default();
  // Excel paints existing table cells from the cell XF and the style's
  // regions. The table and column DXFs retain formatting for table edits.
  for (slot, element_type) in TABLE_STYLE_PRECEDENCE.into_iter().enumerate() {
    let Some(element) = style
      .elements
      .iter()
      .find(|element| element.r#type == element_type)
    else {
      continue;
    };
    let Some(region) =
      table_style_element_region(table, style, table_range, address, element.r#type)
    else {
      continue;
    };
    let Some(format_id) = element.format_id else {
      continue;
    };
    result.font_format_ids[slot] = styles.differential_has_font(format_id).then_some(format_id);
    merge_custom_table_differential(&mut result, styles, format_id, region, address);
  }
  result
}

fn table_style_element_region(
  table: &TableResourceCatalog,
  style: &TableStyleRecord,
  table_range: CellRange,
  address: CellAddress,
  element_type: x::TableStyleValues,
) -> Option<CellRange> {
  let single_column = |col| {
    CellRange::new(
      CellAddress {
        col,
        row: table_range.start.row,
      },
      CellAddress {
        col,
        row: table_range.end.row,
      },
    )
  };
  // The four corner DXFs apply only where both their row and their
  // emphasized column are active. Otherwise the row style shows through.
  let single_cell = |col, row| CellRange::new(CellAddress { col, row }, CellAddress { col, row });
  match element_type {
    x::TableStyleValues::WholeTable => Some(table_range),
    x::TableStyleValues::FirstColumn if table.style.show_first_column => {
      Some(single_column(table_range.start.col))
    }
    x::TableStyleValues::LastColumn if table.style.show_last_column => {
      Some(single_column(table_range.end.col))
    }
    x::TableStyleValues::HeaderRow if table.header_rows > 0 => Some(CellRange::new(
      table_range.start,
      CellAddress {
        col: table_range.end.col,
        row: table_range
          .start
          .row
          .saturating_add(table.header_rows.saturating_sub(1)),
      },
    )),
    x::TableStyleValues::TotalRow if table.totals_rows > 0 => Some(CellRange::new(
      CellAddress {
        col: table_range.start.col,
        row: table_range
          .end
          .row
          .saturating_sub(table.totals_rows.saturating_sub(1)),
      },
      table_range.end,
    )),
    x::TableStyleValues::FirstHeaderCell
      if table.header_rows > 0 && table.style.show_first_column =>
    {
      Some(single_cell(table_range.start.col, table_range.start.row))
    }
    x::TableStyleValues::LastHeaderCell
      if table.header_rows > 0 && table.style.show_last_column =>
    {
      Some(single_cell(table_range.end.col, table_range.start.row))
    }
    x::TableStyleValues::FirstTotalCell
      if table.totals_rows > 0 && table.style.show_first_column =>
    {
      Some(single_cell(table_range.start.col, table_range.end.row))
    }
    x::TableStyleValues::LastTotalCell if table.totals_rows > 0 && table.style.show_last_column => {
      Some(single_cell(table_range.end.col, table_range.end.row))
    }
    x::TableStyleValues::FirstRowStripe | x::TableStyleValues::SecondRowStripe
      if table.style.show_row_stripes =>
    {
      stripe_region(
        style,
        table,
        table_range,
        address,
        true,
        element_type == x::TableStyleValues::FirstRowStripe,
      )
    }
    x::TableStyleValues::FirstColumnStripe | x::TableStyleValues::SecondColumnStripe
      if table.style.show_column_stripes =>
    {
      stripe_region(
        style,
        table,
        table_range,
        address,
        false,
        element_type == x::TableStyleValues::FirstColumnStripe,
      )
    }
    _ => None,
  }
  .filter(|region| region.contains(address))
}

fn stripe_region(
  style: &TableStyleRecord,
  table: &TableResourceCatalog,
  table_range: CellRange,
  address: CellAddress,
  rows: bool,
  first: bool,
) -> Option<CellRange> {
  // Both stripe types apply to the data body, including their region edges.
  let first_row = table_range.start.row.saturating_add(table.header_rows);
  let last_row = table_range.end.row.checked_sub(table.totals_rows)?;
  if !(first_row..=last_row).contains(&address.row) {
    return None;
  }
  let first_type = if rows {
    x::TableStyleValues::FirstRowStripe
  } else {
    x::TableStyleValues::FirstColumnStripe
  };
  let second_type = if rows {
    x::TableStyleValues::SecondRowStripe
  } else {
    x::TableStyleValues::SecondColumnStripe
  };
  let size = |kind| {
    style
      .elements
      .iter()
      .find(|element| element.r#type == kind)
      .map_or(1, |element| element.size.max(1))
  };
  let first_size = size(first_type);
  let second_size = size(second_type);
  let (start, target, end) = if rows {
    (first_row, address.row, last_row)
  } else {
    (table_range.start.col, address.col, table_range.end.col)
  };
  let period = first_size.saturating_add(second_size);
  if target < start || target > end || period == 0 {
    return None;
  }
  let offset = if rows {
    table.visible_row_offset(start, target)
  } else {
    target - start
  };
  let period_start = offset / period * period;
  let (stripe_offset, stripe_size) = if first {
    (period_start, first_size)
  } else {
    (period_start.saturating_add(first_size), second_size)
  };
  let stripe_last_offset = stripe_offset.saturating_add(stripe_size.saturating_sub(1));
  if offset < stripe_offset || offset > stripe_last_offset {
    return None;
  }
  let (stripe_start, stripe_end) = if rows {
    let last_visible = table
      .visible_row_offset(start, end.saturating_add(1))
      .checked_sub(1)?;
    (
      table.row_at_visible_offset(start, end, stripe_offset)?,
      table.row_at_visible_offset(start, end, stripe_last_offset.min(last_visible))?,
    )
  } else {
    (
      start.saturating_add(stripe_offset),
      start.saturating_add(stripe_last_offset).min(end),
    )
  };
  Some(if rows {
    CellRange::new(
      CellAddress {
        col: table_range.start.col,
        row: stripe_start,
      },
      CellAddress {
        col: table_range.end.col,
        row: stripe_end,
      },
    )
  } else {
    CellRange::new(
      CellAddress {
        col: stripe_start,
        row: first_row,
      },
      CellAddress {
        col: stripe_end,
        row: last_row,
      },
    )
  })
}

fn merge_custom_table_differential(
  result: &mut BuiltinTableCellStyle,
  styles: &StylesCatalog,
  format_id: u32,
  region: CellRange,
  address: CellAddress,
) {
  if styles.differential_fill_record(format_id).is_some() {
    result.fill = Some(TableFill::Differential(format_id));
  }
  let Some([left, right, top, bottom, vertical, horizontal]) =
    styles.differential_border_edits(format_id)
  else {
    return;
  };
  for (side, (on_edge, edge, inside)) in [
    (address.col == region.start.col, left, vertical),
    (address.col == region.end.col, right, vertical),
    (address.row == region.start.row, top, horizontal),
    (address.row == region.end.row, bottom, horizontal),
  ]
  .into_iter()
  .enumerate()
  {
    if let Some(line) = if on_edge { edge } else { inside } {
      result.borders.set_side(side, line);
    }
  }
}

fn light1_style(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  range: CellRange,
  address: CellAddress,
) -> BuiltinTableCellStyle {
  // Light1's whole-table DXF draws the top and bottom of the range.
  // Header and total rows add their own rules at the data boundary.
  let dark1 = styles.theme_color(1, 0.0);
  let mut result = BuiltinTableCellStyle {
    borders: horizontal_outer_table_rules(range, address, dark1, 1.0),
    ..BuiltinTableCellStyle::default()
  };
  if is_header(table, range, address) {
    result.bold = true;
    result.text_color = dark1;
    result.borders.bottom = border(dark1, 1.0, false);
  } else if is_total(table, range, address) {
    result.bold = true;
    result.text_color = dark1;
    result.borders.top = border(dark1, 1.0, false);
  } else {
    apply_emphasized_edge_columns(table, range, address, dark1, &mut result);
    apply_first_table_stripe_fill(
      table,
      range,
      address,
      styles.theme_color(0, -0.149_998_474_074_526_2),
      &mut result,
    );
  }
  result
}

fn light_accent_grid_style(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  range: CellRange,
  address: CellAddress,
  accent_theme: u32,
) -> BuiltinTableCellStyle {
  // POI presetTableStyles.xml and LibreOffice defaulttablestyles.inc:
  // Light8..14 share one definition, varying only the accent theme. The
  // whole-table DXF draws the outside box; both stripe DXFs add the internal
  // top/left rules when their table options are enabled.
  let accent = styles.theme_color(accent_theme, 0.0);
  let light1 = styles.theme_color(0, 0.0);
  let dark1 = styles.theme_color(1, 0.0);
  let mut result = BuiltinTableCellStyle {
    text_color: dark1,
    borders: outer_table_rules(range, address, accent, 1.0),
    ..BuiltinTableCellStyle::default()
  };

  if table.style.show_row_stripes
    && address.row >= range.start.row.saturating_add(table.header_rows)
  {
    result.borders.top = border(accent, 1.0, false);
  }
  if table.style.show_column_stripes {
    result.borders.left = border(accent, 1.0, false);
  }
  apply_emphasized_edge_columns(table, range, address, dark1, &mut result);

  if is_header(table, range, address) {
    result.fill = accent.map(TableFill::Solid);
    result.text_color = light1;
    result.bold = true;
  } else if is_total(table, range, address) {
    result.text_color = dark1;
    result.bold = true;
    result.borders.top = border(accent, 1.0, true);
  }
  result
}

fn light_accent_outline_style(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  range: CellRange,
  address: CellAddress,
  accent_theme: u32,
) -> BuiltinTableCellStyle {
  // POI presetTableStyles.xml Light2..7: darkened accent text, accent
  // top/bottom rules, and a tint-0.8 first row/column stripe.
  let accent = styles.theme_color(accent_theme, 0.0);
  let dark_accent = styles.theme_color(accent_theme, -0.249_977_111_117_893);
  let stripe = styles.theme_color(accent_theme, 0.799_981_688_894_314_4);
  let mut result = BuiltinTableCellStyle {
    text_color: dark_accent,
    borders: horizontal_outer_table_rules(range, address, accent, 1.0),
    ..BuiltinTableCellStyle::default()
  };
  apply_first_table_stripe_fill(table, range, address, stripe, &mut result);
  apply_emphasized_edge_columns(table, range, address, dark_accent, &mut result);
  if is_header(table, range, address) {
    result.bold = true;
    result.borders.bottom = border(accent, 1.0, false);
  } else if is_total(table, range, address) {
    result.bold = true;
    result.borders.top = border(accent, 1.0, false);
  }
  result
}

fn light_tinted_grid_style(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  range: CellRange,
  address: CellAddress,
  accent_theme: u32,
) -> BuiltinTableCellStyle {
  // POI presetTableStyles.xml Light15..21: accent grid, a tint-0.8
  // first stripe, and unfilled bold header/total rows.
  let accent = styles.theme_color(accent_theme, 0.0);
  let dark1 = styles.theme_color(1, 0.0);
  let stripe = if accent_theme == 1 {
    styles.theme_color(0, -0.149_998_474_074_526_2)
  } else {
    styles.theme_color(accent_theme, 0.799_981_688_894_314_4)
  };
  let mut result = BuiltinTableCellStyle {
    text_color: dark1,
    borders: grid_table_rules(accent, 1.0),
    ..BuiltinTableCellStyle::default()
  };
  apply_emphasized_edge_columns(table, range, address, dark1, &mut result);
  if is_header(table, range, address) {
    result.bold = true;
    result.borders.bottom = border(accent, 2.0, false);
  } else if is_total(table, range, address) {
    result.bold = true;
    result.borders.top = border(accent, 1.0, true);
  } else {
    apply_first_table_stripe_fill(table, range, address, stripe, &mut result);
  }
  result
}

fn medium_header_fill_style(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  range: CellRange,
  address: CellAddress,
  accent_theme: u32,
  stripe_theme: Option<(u32, f64)>,
) -> BuiltinTableCellStyle {
  // POI presetTableStyles.xml Medium1..7. Medium2 remains on its calibrated
  // path above; the remaining family members use this equivalent preset.
  let accent = styles.theme_color(accent_theme, 0.0);
  let light1 = styles.theme_color(0, 0.0);
  let dark1 = styles.theme_color(1, 0.0);
  // Medium1 specifies untinted Dark1 for the whole-table borders.
  let rule = if accent_theme == 1 {
    dark1
  } else {
    styles.theme_color(accent_theme, 0.399_975_585_192_419_2)
  };
  let stripe = stripe_theme.and_then(|(theme, tint)| styles.theme_color(theme, tint));
  let mut result = BuiltinTableCellStyle {
    text_color: dark1,
    borders: all_table_rules(range, address, rule, 1.0),
    ..BuiltinTableCellStyle::default()
  };
  apply_first_table_stripe_fill(table, range, address, stripe, &mut result);
  apply_emphasized_edge_columns(table, range, address, dark1, &mut result);
  if is_header(table, range, address) {
    result.fill = accent.map(TableFill::Solid);
    result.text_color = light1;
    result.bold = true;
  } else if is_total(table, range, address) {
    result.text_color = dark1;
    result.bold = true;
    result.borders.top = border(accent, 1.0, true);
  }
  result
}

fn medium_dark_header_style(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  range: CellRange,
  address: CellAddress,
  accent_theme: u32,
) -> BuiltinTableCellStyle {
  // POI presetTableStyles.xml Medium15..21. This corpus currently exercises
  // Medium21; the definition uses a solid accent header/edge and light stripe.
  let accent = styles.theme_color(accent_theme, 0.0);
  let light1 = styles.theme_color(0, 0.0);
  let dark1 = styles.theme_color(1, 0.0);
  let stripe = styles.theme_color(0, -0.149_998_474_074_526_2);
  let mut result = BuiltinTableCellStyle {
    text_color: dark1,
    borders: horizontal_outer_table_rules(range, address, dark1, 2.0),
    ..BuiltinTableCellStyle::default()
  };
  apply_first_table_stripe_fill(table, range, address, stripe, &mut result);
  if (table.style.show_first_column && address.col == range.start.col)
    || (table.style.show_last_column && address.col == range.end.col)
  {
    result.fill = accent.map(TableFill::Solid);
    result.text_color = light1;
    result.bold = true;
  }
  if is_header(table, range, address) {
    result.fill = accent.map(TableFill::Solid);
    result.text_color = light1;
    result.bold = true;
    result.borders.bottom = border(dark1, 2.0, false);
  } else if is_total(table, range, address) {
    result.borders.top = border(dark1, 1.0, true);
  }
  result
}

fn medium_tinted_grid_style(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  range: CellRange,
  address: CellAddress,
  accent_theme: u32,
) -> BuiltinTableCellStyle {
  // POI presetTableStyles.xml Medium23..28: tint-0.8 base, tint-0.6
  // first stripe, and tint-0.4 full cell grid. Medium22 uses shaded
  // Light1 fills and an untinted Dark1 grid instead.
  let accent = styles.theme_color(accent_theme, 0.0);
  let dark1 = styles.theme_color(1, 0.0);
  let (fill, stripe, grid) = if accent_theme == 1 {
    (
      styles.theme_color(0, -0.149_998_474_074_526_2),
      styles.theme_color(0, -0.349_986_266_670_735_8),
      dark1,
    )
  } else {
    (
      styles.theme_color(accent_theme, 0.799_981_688_894_314_4),
      styles.theme_color(accent_theme, 0.599_993_896_298_104_8),
      styles.theme_color(accent_theme, 0.399_975_585_192_419_2),
    )
  };
  let mut result = BuiltinTableCellStyle {
    fill: fill.map(TableFill::Solid),
    text_color: dark1,
    borders: grid_table_rules(grid, 1.0),
    ..BuiltinTableCellStyle::default()
  };
  if !is_header(table, range, address) && !is_total(table, range, address) {
    apply_first_table_stripe_fill(table, range, address, stripe, &mut result);
  }
  apply_emphasized_edge_columns(table, range, address, dark1, &mut result);
  if is_header(table, range, address) {
    result.bold = true;
  } else if is_total(table, range, address) {
    result.bold = true;
    result.borders.top = border(accent, 2.0, false);
  }
  result
}

fn dark_split_accent_style(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  range: CellRange,
  address: CellAddress,
  body_theme: u32,
  header_theme: u32,
) -> BuiltinTableCellStyle {
  // POI presetTableStyles.xml Dark11: tint-0.8 body, tint-0.6 first stripe,
  // and a contrasting Accent6 header.
  let dark1 = styles.theme_color(1, 0.0);
  let light1 = styles.theme_color(0, 0.0);
  let mut result = BuiltinTableCellStyle {
    fill: styles
      .theme_color(body_theme, 0.799_981_688_894_314_4)
      .map(TableFill::Solid),
    ..BuiltinTableCellStyle::default()
  };
  apply_first_table_stripe_fill(
    table,
    range,
    address,
    styles.theme_color(body_theme, 0.599_993_896_298_104_8),
    &mut result,
  );
  apply_emphasized_edge_columns(table, range, address, dark1, &mut result);
  if is_header(table, range, address) {
    result.fill = styles.theme_color(header_theme, 0.0).map(TableFill::Solid);
    result.text_color = light1;
  } else if is_total(table, range, address) {
    result.text_color = dark1;
    result.bold = true;
    result.borders.top = border(dark1, 1.0, true);
  }
  result
}

fn medium2_style(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  range: CellRange,
  address: CellAddress,
) -> BuiltinTableCellStyle {
  // LibreOffice defaulttablestyles.inc: Medium2 header/total are Accent1
  // with bold lt1 text; body rules are Accent1 tint 0.4 and the first stripe
  // is Accent1 tint 0.8.
  let accent1 = styles.theme_color(4, 0.0);
  let light1 = styles.theme_color(0, 0.0);
  let dark1 = styles.theme_color(1, 0.0);
  let rule = styles.theme_color(4, 0.399_975_585_192_419_2);
  let mut result = BuiltinTableCellStyle {
    borders: all_table_rules(range, address, rule, 1.0),
    ..BuiltinTableCellStyle::default()
  };
  if is_header(table, range, address) {
    result.fill = accent1.map(TableFill::Solid);
    result.text_color = light1;
    result.bold = true;
  } else if is_total(table, range, address) {
    // Medium2 totalRow is DXF 156: bold dk1 with a double Accent1 top rule;
    // unlike Medium9 it deliberately has no fill.
    result.fill = None;
    result.text_color = dark1;
    result.bold = true;
    result.borders.top = border(accent1, 1.0, true);
  } else {
    apply_emphasized_edge_columns(table, range, address, dark1, &mut result);
    if is_first_row_stripe(table, range, address) {
      result.fill = styles
        .theme_color(4, 0.799_981_688_894_314_4)
        .map(TableFill::Solid);
    }
  }
  result
}

fn medium_inner_grid_style(
  table: &TableResourceCatalog,
  styles: &StylesCatalog,
  range: CellRange,
  address: CellAddress,
  theme: u32,
) -> BuiltinTableCellStyle {
  // Medium8–14 share white inner rules, including the thick header and
  // totals separators. Medium8 uses shades of Light1 for its body bands.
  let accent = styles.theme_color(theme, 0.0);
  let light = styles.theme_color(0, 0.0);
  let (base, stripe) = if theme == 1 {
    (
      styles.theme_color(0, -0.149_998_474_074_526_2),
      styles.theme_color(0, -0.349_986_266_670_735_8),
    )
  } else {
    (
      styles.theme_color(theme, 0.799_981_688_894_314_4),
      styles.theme_color(theme, 0.599_993_896_298_104_8),
    )
  };
  let mut result = BuiltinTableCellStyle {
    fill: base.map(TableFill::Solid),
    borders: inner_table_rules(range, address, light, 1.0),
    text_color: styles.theme_color(1, 0.0),
    ..BuiltinTableCellStyle::default()
  };
  apply_first_table_stripe_fill(table, range, address, stripe, &mut result);
  apply_emphasized_edge_columns(table, range, address, light, &mut result);
  if is_header(table, range, address) {
    result.bold = true;
    result.borders.bottom = border(light, 3.0, false);
  } else if is_total(table, range, address) {
    result.bold = true;
    result.borders.top = border(light, 3.0, false);
  }
  if result.bold {
    result.fill = accent.map(TableFill::Solid);
    result.text_color = light;
  }
  result
}

fn apply_emphasized_edge_columns(
  table: &TableResourceCatalog,
  range: CellRange,
  address: CellAddress,
  color: Option<RgbColor>,
  result: &mut BuiltinTableCellStyle,
) {
  if (table.style.show_first_column && address.col == range.start.col)
    || (table.style.show_last_column && address.col == range.end.col)
  {
    result.bold = true;
    result.text_color = color;
  }
}

fn is_header(table: &TableResourceCatalog, range: CellRange, address: CellAddress) -> bool {
  table.header_rows > 0 && address.row < range.start.row.saturating_add(table.header_rows)
}

fn is_total(table: &TableResourceCatalog, range: CellRange, address: CellAddress) -> bool {
  table.totals_rows > 0 && address.row > range.end.row.saturating_sub(table.totals_rows)
}

fn is_first_row_stripe(
  table: &TableResourceCatalog,
  range: CellRange,
  address: CellAddress,
) -> bool {
  if !table.style.show_row_stripes {
    return false;
  }
  let data_start = range.start.row.saturating_add(table.header_rows);
  // Both manual hiding and AutoFilter skip rows in Office table banding.
  // The phase belongs to the table's visible data rows, not a printed page.
  address.row >= data_start
    && table
      .visible_row_offset(data_start, address.row)
      .is_multiple_of(2)
}

fn is_first_column_stripe(
  table: &TableResourceCatalog,
  range: CellRange,
  address: CellAddress,
) -> bool {
  table.style.show_column_stripes
    && address.col >= range.start.col
    && (address.col - range.start.col).is_multiple_of(2)
}

fn apply_first_table_stripe_fill(
  table: &TableResourceCatalog,
  range: CellRange,
  address: CellAddress,
  fill: Option<RgbColor>,
  result: &mut BuiltinTableCellStyle,
) {
  if is_first_row_stripe(table, range, address) || is_first_column_stripe(table, range, address) {
    result.fill = fill.map(TableFill::Solid);
  }
}

fn border(color: Option<RgbColor>, width_pt: f32, compound: bool) -> Option<BorderStyle> {
  color.map(|color| BorderStyle {
    width_pt,
    color,
    compound,
    ..BorderStyle::default()
  })
}

fn outer_table_rules(
  range: CellRange,
  address: CellAddress,
  color: Option<RgbColor>,
  width_pt: f32,
) -> BorderRecord {
  let line = border(color, width_pt, false);
  BorderRecord {
    left: (address.col == range.start.col).then_some(line).flatten(),
    right: (address.col == range.end.col).then_some(line).flatten(),
    top: (address.row == range.start.row).then_some(line).flatten(),
    bottom: (address.row == range.end.row).then_some(line).flatten(),
    ..Default::default()
  }
}

fn horizontal_outer_table_rules(
  range: CellRange,
  address: CellAddress,
  color: Option<RgbColor>,
  width_pt: f32,
) -> BorderRecord {
  let line = border(color, width_pt, false);
  BorderRecord {
    top: (address.row == range.start.row).then_some(line).flatten(),
    bottom: (address.row == range.end.row).then_some(line).flatten(),
    ..BorderRecord::default()
  }
}

fn grid_table_rules(color: Option<RgbColor>, width_pt: f32) -> BorderRecord {
  let line = border(color, width_pt, false);
  BorderRecord {
    left: line,
    right: line,
    top: line,
    bottom: line,
    ..Default::default()
  }
}

fn all_table_rules(
  range: CellRange,
  address: CellAddress,
  color: Option<RgbColor>,
  width_pt: f32,
) -> BorderRecord {
  let line = border(color, width_pt, false);
  BorderRecord {
    left: (address.col == range.start.col).then_some(line).flatten(),
    right: (address.col == range.end.col).then_some(line).flatten(),
    top: line,
    bottom: line,
    ..Default::default()
  }
}

fn inner_table_rules(
  range: CellRange,
  address: CellAddress,
  color: Option<RgbColor>,
  width_pt: f32,
) -> BorderRecord {
  let line = border(color, width_pt, false);
  BorderRecord {
    left: (address.col > range.start.col).then_some(line).flatten(),
    right: (address.col < range.end.col).then_some(line).flatten(),
    top: (address.row > range.start.row).then_some(line).flatten(),
    bottom: (address.row < range.end.row).then_some(line).flatten(),
    ..Default::default()
  }
}

pub(crate) fn apply_builtin_table_text_style(
  style: BuiltinTableCellStyle,
  styles: &StylesCatalog,
  text_style: &mut TextStyle,
) {
  for format_id in style.font_format_ids.into_iter().flatten() {
    styles.apply_differential_text_style(format_id, text_style);
  }
  if let Some(color) = style.text_color {
    text_style.color = color;
  }
  if style.bold {
    text_style.bold = true;
  }
}

impl TableColumnModel {
  fn from_table_column(column: &x::TableColumn) -> Self {
    Self {
      id: column.id,
      name: super::text::decode_excel_escaped_text(&column.name),
      unique_name: column.unique_name.clone(),
      totals_row_function: column.totals_row_function,
      totals_row_label: column.totals_row_label.clone(),
      query_table_field_id: column.query_table_field_id,
      has_calculated_formula: column.calculated_column_formula.is_some(),
      has_totals_formula: column.totals_row_formula.is_some(),
      has_xml_column_properties: column.xml_column_properties.is_some(),
      has_extensions: column.extension_list.is_some(),
    }
  }
}

impl TableStyleModel {
  fn from_table_style_info(style: &x::TableStyleInfo) -> Self {
    Self {
      // TableStyleInfo uses ST_Xstring. The matching stylesheet definition
      // uses xsd:string and can store the same newline as an XML character ref.
      name: style
        .name
        .as_deref()
        .map(super::text::decode_excel_escaped_text),
      show_first_column: style.show_first_column.is_some_and(|value| value.as_bool()),
      show_last_column: style.show_last_column.is_some_and(|value| value.as_bool()),
      show_row_stripes: style.show_row_stripes.is_some_and(|value| value.as_bool()),
      show_column_stripes: style
        .show_column_stripes
        .is_some_and(|value| value.as_bool()),
    }
  }
}

#[cfg(test)]
mod tests {
  use std::sync::Arc;

  use super::super::styles::{DifferentialFormatRecord, FontRecord, TableStyleElementRecord};
  use super::*;

  fn custom_table(style_name: &str) -> TableResourceCatalog {
    TableResourceCatalog {
      id: 1,
      name: Some("Table1".to_string()),
      display_name: "Table1".to_string(),
      reference: "A1:C5".to_string(),
      range: Some(CellRange::new(
        CellAddress { col: 1, row: 1 },
        CellAddress { col: 3, row: 5 },
      )),
      table_type: None,
      header_rows: 1,
      totals_rows: 1,
      border_format_id: None,
      columns: Vec::new(),
      has_sort_state: false,
      style: TableStyleModel {
        name: Some(style_name.to_string()),
        show_row_stripes: true,
        ..TableStyleModel::default()
      },
      has_extensions: false,
      query_tables: 0,
      filtered_data_rows: None,
      hidden_rows: Vec::new(),
    }
  }

  #[test]
  fn custom_table_style_applies_spec_precedence_and_stripe_sizes() {
    let red = RgbColor { r: 255, g: 0, b: 0 };
    let blue = RgbColor { r: 0, g: 0, b: 255 };
    let white = RgbColor {
      r: 255,
      g: 255,
      b: 255,
    };
    let mut styles = StylesCatalog::default();
    styles.differential_format_records = vec![
      DifferentialFormatRecord {
        fill: Some(FillRecord {
          color: Some(red),
          ..Default::default()
        }),
        ..DifferentialFormatRecord::default()
      },
      DifferentialFormatRecord {
        fill: Some(FillRecord {
          color: Some(blue),
          ..Default::default()
        }),
        font: Some(FontRecord {
          name: Some(Arc::from("Arial")),
          color: Some(white),
          bold: Some(true),
          ..FontRecord::default()
        }),
        ..DifferentialFormatRecord::default()
      },
    ];
    styles.table_style_records = vec![TableStyleRecord {
      name: "CustomStyle".to_string(),
      elements: vec![
        TableStyleElementRecord {
          r#type: x::TableStyleValues::WholeTable,
          size: 1,
          format_id: Some(0),
        },
        TableStyleElementRecord {
          r#type: x::TableStyleValues::HeaderRow,
          size: 1,
          format_id: Some(1),
        },
        TableStyleElementRecord {
          r#type: x::TableStyleValues::FirstRowStripe,
          size: 2,
          format_id: Some(1),
        },
      ],
    }];
    let table = custom_table("CustomStyle");

    let header = builtin_table_style_for_address(
      std::slice::from_ref(&table),
      &styles,
      CellAddress { col: 2, row: 1 },
    );
    assert_eq!(
      header.fill.and_then(|fill| fill.resolve(&styles)),
      Some(FillRecord::solid(blue))
    );
    let mut header_text = TextStyle::default();
    apply_builtin_table_text_style(header, &styles, &mut header_text);
    assert_eq!(header_text.font_family.as_deref(), Some("Arial"));
    assert_eq!(header_text.color, white);
    assert!(header_text.bold);

    let first_stripe = builtin_table_style_for_address(
      std::slice::from_ref(&table),
      &styles,
      CellAddress { col: 2, row: 3 },
    );
    assert_eq!(
      first_stripe.fill.and_then(|fill| fill.resolve(&styles)),
      Some(FillRecord::solid(blue))
    );
    let second_stripe = builtin_table_style_for_address(
      std::slice::from_ref(&table),
      &styles,
      CellAddress { col: 2, row: 4 },
    );
    assert_eq!(
      second_stripe.fill.and_then(|fill| fill.resolve(&styles)),
      Some(FillRecord::solid(red))
    );

    let totals = builtin_table_style_for_address(
      std::slice::from_ref(&table),
      &styles,
      CellAddress { col: 2, row: 5 },
    );
    assert_eq!(
      totals.fill.and_then(|fill| fill.resolve(&styles)),
      Some(FillRecord::solid(red))
    );
  }

  #[test]
  fn table_border_differential_paints_only_the_perimeter_without_a_named_style() {
    let red = RgbColor { r: 255, g: 0, b: 0 };
    let mut styles = StylesCatalog::default();
    styles.differential_format_records = vec![DifferentialFormatRecord {
      border: Some(grid_table_rules(Some(red), 1.0)),
      ..Default::default()
    }];
    let mut table = custom_table("TableStyleLight17");
    table.style.name = None;
    table.border_format_id = Some(0);
    for row in 1..=5 {
      for col in 1..=3 {
        let cell = builtin_table_style_for_address(
          std::slice::from_ref(&table),
          &styles,
          CellAddress { row, col },
        );
        assert_eq!(cell.outline_borders.left.is_some(), col == 1);
        assert_eq!(cell.outline_borders.right.is_some(), col == 3);
        assert_eq!(cell.outline_borders.top.is_some(), row == 1);
        assert_eq!(cell.outline_borders.bottom.is_some(), row == 5);
      }
    }
  }

  #[test]
  fn custom_table_style_applies_differential_inner_borders() {
    let outer = RgbColor { r: 0, g: 128, b: 0 };
    let vertical = RgbColor { r: 255, g: 0, b: 0 };
    let horizontal = RgbColor { r: 0, g: 0, b: 255 };
    let mut styles = StylesCatalog::default();
    styles.differential_format_records = vec![DifferentialFormatRecord {
      border: Some(grid_table_rules(Some(outer), 1.0)),
      vertical_border: border(Some(vertical), 1.0, false),
      horizontal_border: border(Some(horizontal), 1.0, false),
      ..Default::default()
    }];
    styles.table_style_records = vec![TableStyleRecord {
      name: "CustomStyle".to_string(),
      elements: vec![TableStyleElementRecord {
        r#type: x::TableStyleValues::WholeTable,
        size: 1,
        format_id: Some(0),
      }],
    }];
    let table = custom_table("CustomStyle");

    for row in 1..=5 {
      for col in 1..=3 {
        let cell = builtin_table_style_for_address(
          std::slice::from_ref(&table),
          &styles,
          CellAddress { row, col },
        );
        assert_eq!(
          cell.borders.left.map(|border| border.color),
          Some(if col == 1 { outer } else { vertical })
        );
        assert_eq!(
          cell.borders.right.map(|border| border.color),
          Some(if col == 3 { outer } else { vertical })
        );
        assert_eq!(
          cell.borders.top.map(|border| border.color),
          Some(if row == 1 { outer } else { horizontal })
        );
        assert_eq!(
          cell.borders.bottom.map(|border| border.color),
          Some(if row == 5 { outer } else { horizontal })
        );
      }
    }
  }

  #[test]
  fn preset_table_weights_match_office_thin_and_medium_borders() {
    let mut package = SpreadsheetDocument::create(ooxmlsdk::sdk::SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::default(),
    )
    .unwrap();
    for (name, top_width) in [
      ("TableStyleLight1", 1.0),
      ("TableStyleLight2", 1.0),
      ("TableStyleLight9", 1.0),
      ("TableStyleLight17", 1.0),
      ("TableStyleMedium1", 1.0),
      ("TableStyleMedium2", 1.0),
      ("TableStyleMedium21", 2.0),
    ] {
      let table = custom_table(name);
      let header = builtin_table_style_for_address(
        std::slice::from_ref(&table),
        &styles,
        CellAddress { col: 1, row: 1 },
      );
      assert_eq!(header.borders.top.unwrap().width_pt, top_width, "{name}");
      if name == "TableStyleMedium1" {
        assert_eq!(
          header.borders.top.map(|border| border.color),
          styles.theme_color(1, 0.0)
        );
      }
      if name == "TableStyleLight17" || name == "TableStyleMedium21" {
        assert_eq!(header.borders.bottom.unwrap().width_pt, 2.0, "{name}");
      }
    }
  }

  #[test]
  fn light_accent_grid_family_routes_header_and_total_regions() {
    for style_name in [
      "TableStyleLight8",
      "TableStyleLight9",
      "TableStyleLight10",
      "TableStyleLight14",
    ] {
      let table = custom_table(style_name);
      let styles = StylesCatalog::default();
      let header = builtin_table_style_for_address(
        std::slice::from_ref(&table),
        &styles,
        CellAddress { col: 2, row: 1 },
      );
      let total = builtin_table_style_for_address(
        std::slice::from_ref(&table),
        &styles,
        CellAddress { col: 2, row: 5 },
      );
      assert!(header.bold, "{style_name} header");
      assert!(total.bold, "{style_name} total");
    }
  }

  #[test]
  fn medium9_rules_follow_office_header_and_totals_regions() {
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::default(),
    )
    .unwrap();
    let white = RgbColor {
      r: 255,
      g: 255,
      b: 255,
    };
    for headers in [0, 1] {
      for totals in [0, 1] {
        let mut table = custom_table("TableStyleMedium9");
        table.header_rows = headers;
        table.totals_rows = totals;
        for (address, expected) in [
          (
            CellAddress { col: 1, row: 1 },
            [
              None,
              Some(1.0),
              None,
              Some(if headers == 1 { 3.0 } else { 1.0 }),
            ],
          ),
          (
            CellAddress { col: 2, row: 3 },
            [Some(1.0), Some(1.0), Some(1.0), Some(1.0)],
          ),
          (
            CellAddress { col: 3, row: 5 },
            [
              Some(1.0),
              None,
              Some(if totals == 1 { 3.0 } else { 1.0 }),
              None,
            ],
          ),
        ] {
          let result =
            builtin_table_style_for_address(std::slice::from_ref(&table), &styles, address);
          for (line, width) in [
            result.borders.left,
            result.borders.right,
            result.borders.top,
            result.borders.bottom,
          ]
          .into_iter()
          .zip(expected)
          {
            assert_eq!(line.map(|line| line.width_pt), width);
            if let Some(line) = line {
              assert_eq!(line.color, white);
            }
          }
        }
      }
    }
  }

  #[test]
  fn table_stripes_skip_hidden_rows_and_keep_custom_region_edges() {
    use super::super::worksheet::{
      CalcSheet, SheetIdentity, SheetResourceCatalog, SpreadsheetProducerProfile,
    };
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let mut styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::default(),
    )
    .unwrap();
    let dark = styles.theme_color(4, 0.599_993_896_298_104_8);
    let light = styles.theme_color(4, 0.799_981_688_894_314_4);
    let mut table = custom_table("TableStyleMedium9");
    table.range = CellRange::parse_a1_range("F12:O30");
    table.totals_rows = 0;
    let worksheet = x::Worksheet::from_bytes(br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="16" hidden="1"/></sheetData></worksheet>"#).unwrap();
    let sheet = CalcSheet::from_worksheet(
      SheetIdentity {
        workbook_index: 0,
        name: "Bands".into(),
        state: None,
        active: true,
      },
      worksheet,
      SheetResourceCatalog {
        tables: vec![table],
        ..Default::default()
      },
      &[],
      &styles,
      SpreadsheetProducerProfile::default(),
    );
    let mut table = sheet.resources.tables[0].clone();
    // Office's filtered and manually hidden F16 controls have the same
    // visible colors: F17 continues with the second stripe after F15.
    for (row, expected) in [(13, dark), (14, light), (15, dark), (17, light), (18, dark)] {
      let actual = builtin_table_style_for_address(
        std::slice::from_ref(&table),
        &styles,
        CellAddress { col: 6, row },
      );
      assert_eq!(
        actual.fill,
        expected.map(TableFill::Solid),
        "Medium9 row {row}"
      );
    }
    styles.differential_format_records = [dark, light]
      .into_iter()
      .map(|color| DifferentialFormatRecord {
        fill: Some(FillRecord {
          color,
          ..Default::default()
        }),
        ..Default::default()
      })
      .collect();
    styles.table_style_records = vec![TableStyleRecord {
      name: "TwoThree".into(),
      elements: vec![
        TableStyleElementRecord {
          r#type: x::TableStyleValues::FirstRowStripe,
          size: 2,
          format_id: Some(0),
        },
        TableStyleElementRecord {
          r#type: x::TableStyleValues::SecondRowStripe,
          size: 3,
          format_id: Some(1),
        },
      ],
    }];
    table.style.name = Some("TwoThree".into());
    for (row, expected) in [
      (13, dark),
      (14, dark),
      (15, light),
      (17, light),
      (18, light),
      (19, dark),
      (20, dark),
    ] {
      let actual = builtin_table_style_for_address(
        std::slice::from_ref(&table),
        &styles,
        CellAddress { col: 6, row },
      );
      assert_eq!(
        actual.fill.and_then(|fill| fill.resolve(&styles)),
        expected.map(FillRecord::solid),
        "2/3 stripe row {row}"
      );
    }
    let region = table_style_element_region(
      &table,
      &styles.table_style_records[0],
      table.range.unwrap(),
      CellAddress { col: 6, row: 17 },
      x::TableStyleValues::SecondRowStripe,
    )
    .unwrap();
    assert_eq!((region.start.row, region.end.row), (15, 18));
    table.hidden_rows.push(17);
    let actual = builtin_table_style_for_address(
      std::slice::from_ref(&table),
      &styles,
      CellAddress { col: 6, row: 19 },
    );
    assert_eq!(
      actual.fill.and_then(|fill| fill.resolve(&styles)),
      light.map(FillRecord::solid),
      "mixed hiding retains three visible rows in the second stripe"
    );
  }

  #[test]
  fn tinted_grid_stripes_leave_header_and_totals_unbanded() {
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::default(),
    )
    .unwrap();
    // Office's Medium22..28 controls keep both regions unbanded, including
    // when the totals row would otherwise be the next first-stripe row.
    for number in 22..=28 {
      for column_stripes in [false, true] {
        let mut table = custom_table(&format!("TableStyleMedium{number}"));
        table.range.as_mut().unwrap().end.row = 6;
        table.style.show_row_stripes = !column_stripes;
        table.style.show_column_stripes = column_stripes;
        let at = |col, row| {
          builtin_table_style_for_address(
            std::slice::from_ref(&table),
            &styles,
            CellAddress { col, row },
          )
        };
        let base = at(2, 3).fill;
        assert!(base.is_some());
        assert_ne!(at(1, 2).fill, base);
        for col in 1..=3 {
          let header = at(col, 1);
          let total = at(col, 6);
          assert_eq!(header.fill, base, "Medium{number} header column {col}");
          assert_eq!(total.fill, base, "Medium{number} total column {col}");
          assert!(header.bold && total.bold);
          assert_eq!(header.borders.bottom.unwrap().width_pt, 1.0);
          assert_eq!(total.borders.top.unwrap().width_pt, 2.0);
        }
      }
    }
  }

  #[test]
  fn corpus_builtin_table_style_families_route_their_regions() {
    for style_name in [
      "TableStyleLight3",
      "TableStyleLight21",
      "TableStyleMedium1",
      "TableStyleMedium4",
      "TableStyleMedium6",
      "TableStyleMedium7",
      "TableStyleMedium21",
      "TableStyleMedium24",
      "TableStyleDark11",
    ] {
      let table = custom_table(style_name);
      let styles = StylesCatalog::default();
      let total = builtin_table_style_for_address(
        std::slice::from_ref(&table),
        &styles,
        CellAddress { col: 2, row: 5 },
      );
      if style_name != "TableStyleMedium21" {
        assert!(total.bold, "{style_name} total");
      }
    }
  }
}
