//! Workbook-local copies of cells from closed workbooks. XTI chooses
//! a sheet in a SupBook, XCT owns its sparse CRN rows. No link is opened.
use std::cell::OnceCell;
use std::collections::BTreeMap;

use olecfsdk::xls::{BiffConstant, FormulaTokenData, XlsExternalCellCacheRef, XlsWorkbookView};
use ooxmlsdk_formula::{CellAddress, FormulaValue};

use super::binary_text;
use crate::xlsx::formula::{self, formula_error_value};

struct CachedSheet<'view, 'a> {
  name: String,
  cache: &'view XlsExternalCellCacheRef<'a>,
  qualifier: OnceCell<String>,
}

#[derive(Default)]
pub(super) struct ExternalLinks<'view, 'a> {
  sheets: BTreeMap<(usize, u16), CachedSheet<'view, 'a>>,
}

impl<'view, 'a> ExternalLinks<'view, 'a> {
  pub(super) fn read(workbook: &'view XlsWorkbookView<'a>) -> Self {
    let mut links = Self::default();
    for link in workbook.supporting_links() {
      for cache in link.external_cell_caches() {
        let Some(source) = link.external_cache_sheet_name(cache) else {
          continue;
        };
        if cache.crn_records().is_empty() {
          continue;
        }
        // A negative XCT count records a failed link update. Excel still
        // uses the previous CRNs on a full calculation with updates off.
        links
          .sheets
          .entry((link.id().index(), cache.value().sheet_table_index))
          .or_insert_with(|| CachedSheet {
            name: binary_text(&source.name.characters),
            cache,
            qualifier: OnceCell::new(),
          });
      }
    }
    links
  }

  pub(super) fn references_cache(
    &self,
    workbook: &XlsWorkbookView<'_>,
    definition: olecfsdk::xls::XlsFormulaDefinitionRef<'_>,
  ) -> bool {
    !self.sheets.is_empty()
      && super::formula_stream(definition).is_some_and(|stream| {
        stream
          .tokens
          .iter()
          .any(|token| self.sheet_name(workbook, &token.data).is_some())
      })
  }

  pub(super) fn sheet_name(
    &self,
    workbook: &XlsWorkbookView<'_>,
    token: &FormulaTokenData,
  ) -> Option<&str> {
    if self.sheets.is_empty() {
      return None;
    }
    let target = workbook
      .resolve_formula_token_external_sheet(token)
      .ok()??;
    let source = target.source();
    if source.first_sheet_index != source.last_sheet_index {
      return None;
    }
    let book = target.supporting_link_id()?.index();
    let sheet = self.sheets.get(&(book, source.first_sheet_index))?;
    Some(
      sheet
        .qualifier
        .get_or_init(|| format!("[{}]{}", book + 1, sheet.name)),
    )
  }

  pub(super) fn into_sheets(self) -> Vec<formula::CachedSheet> {
    let mut sheets = Vec::new();
    for ((book, _), sheet) in self.sheets {
      // Some workbooks retain thousands of unused external sheets.
      // Materialize the values only for formulas bound to this sheet.
      if sheet.qualifier.get().is_none() {
        continue;
      }
      let mut cells = Vec::new();
      for row in sheet.cache.crns() {
        for (col, constant) in (row.first_column..=row.last_column).zip(&row.values) {
          let address = CellAddress {
            column: u32::from(col),
            row: u32::from(row.row),
          };
          cells.push((address, cached_value(constant)));
        }
      }
      sheets.push(formula::CachedSheet {
        link_index: book + 1,
        name: sheet.name,
        cells,
      });
    }
    sheets
  }
}

fn cached_value(constant: &BiffConstant) -> FormulaValue<'static> {
  match constant {
    BiffConstant::Empty { .. } => FormulaValue::Blank,
    BiffConstant::NumberBits(bits) => FormulaValue::Number(f64::from_bits(*bits)),
    BiffConstant::Boolean { value, .. } => FormulaValue::Boolean(*value != 0),
    BiffConstant::String { characters, .. } => FormulaValue::String(binary_text(characters).into()),
    BiffConstant::Error { code, .. } => {
      let literal = u8::try_from(*code)
        .ok()
        .and_then(olecfsdk::xls::formula::error_literal)
        .unwrap_or("#VALUE!");
      FormulaValue::Error(formula_error_value(literal))
    }
  }
}
