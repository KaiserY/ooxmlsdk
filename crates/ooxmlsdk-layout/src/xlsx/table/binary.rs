use olecfsdk::xls::{
  BiffRecordData, Feature11FieldDataItem, Feature11Record, List12Data,
  List12TableStyleFlags as Flags, XlUnicodeString, XlsSheetRef,
};

use super::{CellRange, TableColumnModel, TableResourceCatalog, TableStyleModel, x};
use crate::xlsx::legacy::{address, binary_text};

fn text(value: &XlUnicodeString) -> String {
  binary_text(&value.text.characters)
}

impl TableResourceCatalog {
  pub(in crate::xlsx) fn from_binary_sheet(sheet: XlsSheetRef<'_>) -> Vec<Self> {
    let mut tables = Vec::new();
    // MS-XLS FEAT11. The Feature record owns the table and List12
    // records supply optional settings keyed by the table's list ID.
    for record in sheet.direct_records() {
      match &record.data {
        BiffRecordData::Feature11(feature) => tables.extend(Self::from_feature(feature)),
        BiffRecordData::Feature12(feature) => tables.extend(Self::from_feature(&feature.feature)),
        BiffRecordData::List12(list) => {
          let Some(table) = tables.last_mut().filter(|t| t.id == list.list_id) else {
            continue;
          };
          match &list.data {
            List12Data::TableStyle { flags, style_name } => {
              table.style = TableStyleModel {
                name: Some(text(style_name)),
                show_first_column: flags.contains(Flags::FIRST_COLUMN),
                show_last_column: flags.contains(Flags::LAST_COLUMN),
                show_row_stripes: flags.contains(Flags::ROW_STRIPES),
                show_column_stripes: flags.contains(Flags::COLUMN_STRIPES),
              };
            }
            List12Data::DisplayName { list_name, .. } => table.display_name = text(list_name),
            List12Data::BlockLevel(_) => {}
          }
        }
        _ => {}
      }
    }
    tables
  }

  fn from_feature(record: &Feature11Record) -> Option<Self> {
    let r = record.references.first()?;
    let range = CellRange::new(
      address(r.first_row, r.first_column),
      address(r.last_row, r.last_column),
    );
    let table = &record.feature;
    let name = text(&table.name);
    let filtered_data_rows = table
      .fields
      .iter()
      .any(|f| f.auto_filter.as_ref().is_some_and(|a| a.filter.is_some()))
      .then(|| {
        range.start.row.saturating_add(table.header_row_count)
          ..=range.end.row.saturating_sub(table.total_row_count)
      });
    Some(Self {
      id: table.list_id,
      name: Some(name.clone()),
      display_name: name,
      reference: range.to_a1_range_string(),
      range: Some(range),
      table_type: Some(match table.source_type {
        2 => x::TableValues::Xml,
        3 => x::TableValues::QueryTable,
        _ => x::TableValues::Worksheet,
      }),
      header_rows: table.header_row_count,
      totals_rows: table.total_row_count,
      border_format_id: None,
      columns: table
        .fields
        .iter()
        .map(TableColumnModel::from_binary)
        .collect(),
      has_sort_state: false,
      style: TableStyleModel::default(),
      has_extensions: false,
      query_tables: usize::from(table.source_type == 3),
      filtered_data_rows,
      hidden_rows: Vec::new(),
    })
  }
}

impl TableColumnModel {
  fn from_binary(field: &Feature11FieldDataItem) -> Self {
    use x::TotalsRowFunctionValues as Total;
    Self {
      id: field.field_id,
      name: text(field.caption.as_ref().unwrap_or(&field.field_name)),
      unique_name: field.caption.as_ref().map(|_| text(&field.field_name)),
      totals_row_function: match field.total_aggregation {
        1 => Some(Total::Average),
        2 => Some(Total::Count),
        3 => Some(Total::CountNumbers),
        4 => Some(Total::Maximum),
        5 => Some(Total::Minimum),
        6 => Some(Total::Sum),
        7 => Some(Total::StandardDeviation),
        8 => Some(Total::Variance),
        9 => Some(Total::Custom),
        _ => None,
      },
      totals_row_label: field.total_text.as_ref().map(text),
      query_table_field_id: field.query_field_id,
      has_calculated_formula: field.formula.is_some(),
      has_totals_formula: field.total_formula.is_some(),
      has_xml_column_properties: field.xml_map.is_some(),
      has_extensions: false,
    }
  }
}
