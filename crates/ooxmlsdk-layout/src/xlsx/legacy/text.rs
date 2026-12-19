//! Excel's delimited text converter, selected before BIFF import.
use super::{
  CalcCell, CalcRow, CellAddress, LayoutOptions, OfficeLocaleContext, StylesCatalog, XlsCellValue,
  cached_value,
};
use crate::xlsx::worksheet::{FormulaModel, XLSX_MAX_COLUMN, XLSX_MAX_ROW};

pub(super) fn rows(
  source: &[u8],
  options: &LayoutOptions,
  locales: &OfficeLocaleContext,
  styles: &StylesCatalog,
) -> Option<Vec<CalcRow>> {
  let decoded = decode_text(source, options.windows_ansi_code_page, locales)?;
  Some(text_rows(&decoded, styles.output_ui_language()))
}

fn decode_text(
  source: &[u8],
  code_page: Option<u16>,
  locales: &OfficeLocaleContext,
) -> Option<String> {
  let decoded = if let Some((encoding, prefix)) = encoding_rs::Encoding::for_bom(source) {
    encoding
      .decode_without_bom_handling(&source[prefix..])
      .0
      .into_owned()
  } else {
    if !source.iter().any(|b| matches!(b, b'\t' | b'\r' | b'\n'))
      || source.trim_ascii_start().starts_with(b"<")
    {
      return None;
    }
    let default = if locales
      .default_document_resource_locale()
      .is_simplified_chinese()
    {
      936
    } else {
      1252
    };
    crate::legacy_text::TextSource::ExcelText.decode_ansi(source, code_page.unwrap_or(default))?
  };
  (!decoded.trim_start().starts_with('<') && decoded.contains(['\t', '\n', '\r']))
    .then_some(decoded)
}

// MS-XLSX §2.2.2 permits '?' within a name, including after non-Latin
// letters. The formula lexer also accepts wider reference syntax.
fn local_name(name: &str) -> bool {
  let mut chars = name.chars();
  chars
    .next()
    .is_some_and(|c| c.is_alphabetic() || matches!(c, '_' | '\\'))
    && chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '?' | '\\'))
}

fn general_field(value: String, ui: &str) -> (XlsCellValue, Option<FormulaModel>) {
  use super::CellErrorCode;
  use ooxmlsdk_formula::calc::text::office_boolean_text;
  use ooxmlsdk_formula::{FormulaToken, SheetId, parse_formula_text};

  if let Ok(n) = value.trim().parse::<f64>()
    && n.is_finite()
  {
    return (XlsCellValue::Number(n), None);
  }
  // Excel also accepts a leading sign instead of '='. Leading space
  // retains the original text, as does an incomplete expression.
  if !value.starts_with(['=', '+', '-'])
    || value.contains(['~', '#'])
    || value.chars().any(char::is_control)
  {
    return (XlsCellValue::String(value), None);
  }
  let expression = value.strip_prefix('=').unwrap_or(&value);
  let operand = expression
    .strip_prefix(['+', '-'])
    .unwrap_or(expression)
    .trim();
  // A text import creates a single sheet with no defined names. Resolve
  // plain names and their intersections before the invariant formula
  // parser can mistake an English Boolean for a localized literal.
  if !operand.is_empty() && operand.split_whitespace().all(local_name) {
    for logical in [true, false] {
      if operand.eq_ignore_ascii_case(office_boolean_text(Some(ui), logical)) {
        let result = if expression.starts_with('-') {
          XlsCellValue::Number(if logical { -1.0 } else { 0.0 })
        } else {
          XlsCellValue::Boolean(logical)
        };
        return (result, None);
      }
    }
    if operand
      .split_whitespace()
      .any(|name| ooxmlsdk_formula::CellAddress::parse_a1(name).is_err())
    {
      return (XlsCellValue::Error(CellErrorCode::Name), None);
    }
  }
  // Pass local calculations to the same evaluator as BIFF. Keep text as
  // the fallback, without resolving links, calls or sheet qualifiers.
  let parsed = parse_formula_text(SheetId(0), expression);
  let local = parsed.unsupported.is_empty()
    && !parsed.tokens.is_empty()
    && parsed.tokens.iter().all(|token| match token {
      FormulaToken::Literal(_) | FormulaToken::Operator(_) => true,
      FormulaToken::Reference(range) => {
        range.sheet_name.is_none() && range.end_sheet_name.is_none()
      }
      FormulaToken::Name(name) => local_name(name),
      _ => false,
    });
  let formula = local.then(|| FormulaModel {
    text: expression.to_owned(),
    ..Default::default()
  });
  (XlsCellValue::String(value), formula)
}

fn text_rows(text: &str, ui: &str) -> Vec<CalcRow> {
  let mut rows = Vec::new();
  let mut chars = text.chars().filter(|&c| c != '\0').peekable();
  for row_index in 1..=XLSX_MAX_ROW {
    if chars.peek().is_none() {
      break;
    }
    let mut row = CalcRow::default();
    row.row_index = Some(row_index);
    let mut col = 1;
    loop {
      let mut value = String::new();
      let mut quoted = chars.next_if_eq(&'"').is_some();
      let mut units = 0;
      let delimiter = loop {
        let Some(c) = chars.next() else {
          break None;
        };
        if quoted && c == '"' {
          if chars.next_if_eq(&'"').is_none() {
            quoted = false;
            continue;
          }
        } else if !quoted && matches!(c, '\n' | '\r' | '\t') {
          break Some(c);
        }
        // The text importer's cell buffer is measured in UTF-16 units.
        units += c.len_utf16();
        if units <= 32767 {
          value.push(c);
        }
      };
      if col <= XLSX_MAX_COLUMN && !value.is_empty() {
        let style = u32::from(value.contains('\n'));
        let (value, formula) = general_field(value, ui);
        let (kind, value) = cached_value(value);
        let address = CellAddress {
          row: row_index,
          col,
        };
        let mut cell = CalcCell::from_binary_value(address, style, kind, value);
        cell.formula = formula;
        row.cells.push(cell);
      }
      if delimiter != Some('\t') {
        if delimiter == Some('\r') {
          chars.next_if_eq(&'\n');
        }
        break;
      }
      col += 1;
    }
    if !row.cells.is_empty() {
      rows.push(row);
    }
  }
  rows
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn general_fields_distinguish_signed_numbers_expressions_and_text() {
    let rows = text_rows(
      "-13\t-甲方?成本+乙方\t+5+2\t=A1\t-Budget#\t -Cost\t-120x\t=Other!A1",
      "en-US",
    );
    assert_eq!(
      text_rows("-New York", "en-US")[0].cells[0].display_text,
      "#NAME?"
    );
    assert_eq!(
      text_rows("-TRUE", "es-MX")[0].cells[0].display_text,
      "#NAME?"
    );
    assert_eq!(
      text_rows("-VERDADERO", "es-MX")[0].cells[0].display_text,
      "-1"
    );
    let cells = &rows[0].cells;
    assert_eq!(cells[0].display_text, "-13");
    let expressions = cells
      .iter()
      .map(|cell| cell.formula.as_ref().map(|f| f.text.as_str()))
      .collect::<Vec<_>>();
    assert_eq!(
      expressions,
      [
        None,
        Some("-甲方?成本+乙方"),
        Some("+5+2"),
        Some("A1"),
        None,
        None,
        None,
        None
      ]
    );
  }

  #[test]
  fn delimiters_follow_code_page_decoding() {
    let locales = OfficeLocaleContext::new(Some("es-MX"), Some("zh-CN"), Some("zh-CN"));
    let decoded = decode_text(
      b"abc\x98\txyz\ndef\x99\0ghi\t\x9a\x1bx\nlast\x81",
      Some(936),
      &locales,
    )
    .unwrap();
    let rows = text_rows(&decoded, "en-US");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].cells.len(), 1);
    assert_eq!(rows[0].cells[0].display_text, "abc?xyz");
    assert_eq!(rows[1].cells[0].display_text, "def?ghi");
    assert_eq!(rows[1].cells[1].display_text, "?x");
    assert_eq!(rows[2].cells[0].display_text, "last");
  }

  #[test]
  fn tabs_quotes_and_empty_rows_keep_their_grid_positions() {
    let rows = text_rows("01\t\"A\"\"B\"\r\n\r\n\t\"x\ny\"tail\t42\0", "en-US");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].cells[0].display_text, "1");
    assert_eq!(rows[0].cells[1].display_text, "A\"B");
    assert_eq!(rows[1].row_index, Some(3));
    assert_eq!(rows[1].cells[0].display_text, "x\nytail");
    assert_eq!(
      rows[1].cells[1].address(),
      Some(CellAddress { row: 3, col: 3 })
    );
  }

  #[test]
  fn leading_empty_field_can_share_the_biff_record_prefix() {
    let source = b"\t\x00\x04\x00  North\tWest\n";
    assert!(super::super::try_layout_excel_flat(source, &LayoutOptions::default()).is_some());
  }

  #[test]
  fn structured_inputs_are_not_text_fallbacks() {
    let options = LayoutOptions::default();
    for source in [
      b"\xd0\xcf\x11\xe0\tA\n".as_slice(),
      b"PK\x03\x04\tA\n",
      b"<?xml version=\"1.0\"?>\n<Workbook/>",
      b"\x09\x08\x10\x00\n",
      b"\x09\x00\x04\x00\x02\x00\x10\x00",
      b"\x09\x08\x10\x00\x00\x06\xff\xff",
      b"\x09\x02\x06\x00\xff\xff\x10\x00",
    ] {
      assert!(super::super::try_layout_excel_flat(source, &options).is_none());
    }
  }
}
