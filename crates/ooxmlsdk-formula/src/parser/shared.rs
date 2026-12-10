use crate::CellAddress;
use crate::model::{XLSX_MAX_COLUMN_ZERO_BASED, XLSX_MAX_ROW_ZERO_BASED};

pub(crate) fn translate_shared_formula_text(
  formula: &str,
  origin: CellAddress,
  target: CellAddress,
) -> String {
  translate_formula_text(formula, origin, target, false)
}

pub(crate) fn translate_wrapped_formula_text(
  formula: &str,
  origin: CellAddress,
  target: CellAddress,
) -> String {
  translate_formula_text(formula, origin, target, true)
}

fn translate_formula_text(
  formula: &str,
  origin: CellAddress,
  target: CellAddress,
  wrap: bool,
) -> String {
  if origin == target {
    return formula.to_string();
  }
  let translation = ReferenceTranslation {
    columns: i64::from(target.column) - i64::from(origin.column),
    rows: i64::from(target.row) - i64::from(origin.row),
    wrap,
  };

  let mut output = String::with_capacity(formula.len());
  let mut index = 0;
  while let Some((ch, next)) = next_char(formula, index) {
    match ch {
      '"' => {
        let start = index;
        index = skip_quoted(formula, index, '"');
        output.push_str(&formula[start..index]);
      }
      '\'' => {
        let start = index;
        index = skip_quoted(formula, index, '\'');
        if next_char(formula, index).is_some_and(|(ch, _)| ch == '!') {
          index += '!'.len_utf8();
          while let Some((ch, next)) = next_char(formula, index) {
            if !is_a1_tail_char(ch) {
              break;
            }
            index = next;
          }
          output.push_str(&translate_reference_token(
            &formula[start..index],
            translation,
          ));
        } else {
          output.push_str(&formula[start..index]);
        }
      }
      ch if is_formula_token_start(ch) => {
        let start = index;
        index = next;
        while let Some((ch, next)) = next_char(formula, index) {
          if !is_formula_token_char(ch) {
            break;
          }
          index = next;
        }
        let token = &formula[start..index];
        if formula[index..].trim_start().starts_with('(') {
          // Function names such as LOG10 are also syntactically valid A1 cells.
          output.push_str(token);
        } else {
          output.push_str(&translate_reference_token(token, translation));
        }
      }
      _ => {
        output.push_str(&formula[index..next]);
        index = next;
      }
    }
  }
  output
}

fn next_char(source: &str, index: usize) -> Option<(char, usize)> {
  let ch = source.get(index..)?.chars().next()?;
  Some((ch, index + ch.len_utf8()))
}

fn skip_quoted(source: &str, mut index: usize, quote: char) -> usize {
  index += quote.len_utf8();
  while let Some((ch, next)) = next_char(source, index) {
    index = next;
    if ch == quote {
      if next_char(source, index).is_some_and(|(next, _)| next == quote) {
        index += quote.len_utf8();
        continue;
      }
      break;
    }
  }
  index
}

fn is_formula_token_start(ch: char) -> bool {
  ch.is_ascii_alphanumeric() || ch == '$' || ch == '[' || ch == '_'
}

fn is_formula_token_char(ch: char) -> bool {
  ch.is_ascii_alphanumeric() || matches!(ch, '$' | '.' | '_' | ':' | '!' | '[' | ']')
}

fn is_a1_tail_char(ch: char) -> bool {
  ch.is_ascii_alphanumeric() || matches!(ch, '$' | ':' | '.')
}

fn translate_reference_token(token: &str, translation: ReferenceTranslation) -> String {
  if token.contains('[') && !token.starts_with('[') {
    return token.to_string();
  }
  let Some((prefix, range)) = split_reference_prefix(token) else {
    return token.to_string();
  };
  let Some(translated) = translate_a1_range(range, translation) else {
    return token.to_string();
  };
  format!("{prefix}{translated}")
}

fn split_reference_prefix(token: &str) -> Option<(&str, &str)> {
  if let Some((prefix, range)) = token.rsplit_once('!') {
    return Some((&token[..prefix.len() + 1], range));
  }
  Some(("", token))
}

fn translate_a1_range(range: &str, translation: ReferenceTranslation) -> Option<String> {
  if let Some((start, end)) = range.split_once(':') {
    let start = A1Reference::parse(start)?;
    let end = A1Reference::parse(end)?;
    // Whole-axis syntax only applies to a pair of the same kind. A bare
    // column name, row number, or mixed endpoint can have other meanings.
    if (start.col == 0) != (end.col == 0) || (start.row == 0) != (end.row == 0) {
      return None;
    }
    let start = translate_a1_reference(start, translation)?;
    let end = translate_a1_reference(end, translation)?;
    return Some(format!("{start}:{end}"));
  }
  let parsed = A1Reference::parse(range)?;
  if parsed.col == 0 || parsed.row == 0 {
    return None;
  }
  translate_a1_reference(parsed, translation)
}

fn translate_a1_reference(
  parsed: A1Reference,
  translation: ReferenceTranslation,
) -> Option<String> {
  let whole_axis = parsed.col == 0 || parsed.row == 0;
  if (translation.wrap || whole_axis) && (parsed.col > SHEET_COLUMNS || parsed.row > SHEET_ROWS) {
    return None;
  }
  Some(parsed.translate(translation).format())
}

const SHEET_COLUMNS: u32 = XLSX_MAX_COLUMN_ZERO_BASED + 1;
const SHEET_ROWS: u32 = XLSX_MAX_ROW_ZERO_BASED + 1;

#[derive(Clone, Copy)]
struct ReferenceTranslation {
  columns: i64,
  rows: i64,
  wrap: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct A1Reference {
  absolute_col: bool,
  col: u32,
  absolute_row: bool,
  row: u32,
}

impl A1Reference {
  fn parse(reference: &str) -> Option<Self> {
    let mut chars = reference.chars().peekable();
    let absolute_start = chars.next_if_eq(&'$').is_some();
    let mut col = 0u32;
    while chars.peek().is_some_and(|ch| ch.is_ascii_alphabetic()) {
      let ch = chars.next()?.to_ascii_uppercase();
      col = col
        .saturating_mul(26)
        .saturating_add(ch as u32 - 'A' as u32 + 1);
    }
    let absolute_col = col != 0 && absolute_start;
    let absolute_row = if col == 0 {
      absolute_start
    } else {
      chars.next_if_eq(&'$').is_some()
    };
    let has_row = chars.peek().is_some_and(|ch| ch.is_ascii_digit());
    let mut row = 0u32;
    while chars.peek().is_some_and(|ch| ch.is_ascii_digit()) {
      let ch = chars.next()?;
      row = row
        .saturating_mul(10)
        .saturating_add(ch as u32 - '0' as u32);
    }
    if chars.next().is_some() || (row == 0 && (has_row || absolute_row || col == 0)) {
      return None;
    }
    Some(Self {
      absolute_col,
      col,
      absolute_row,
      row,
    })
  }

  fn translate(self, translation: ReferenceTranslation) -> Self {
    Self {
      absolute_col: self.absolute_col,
      col: if self.col == 0 || self.absolute_col {
        self.col
      } else {
        translate_one_based_index(
          self.col,
          translation.columns,
          SHEET_COLUMNS,
          translation.wrap,
        )
      },
      absolute_row: self.absolute_row,
      row: if self.row == 0 || self.absolute_row {
        self.row
      } else {
        translate_one_based_index(self.row, translation.rows, SHEET_ROWS, translation.wrap)
      },
    }
  }

  fn format(self) -> String {
    let col_prefix = if self.absolute_col { "$" } else { "" };
    let col = column_name(self.col);
    if self.row == 0 {
      return format!("{col_prefix}{col}");
    }
    format!(
      "{col_prefix}{col}{}{}",
      if self.absolute_row { "$" } else { "" },
      self.row
    )
  }
}

fn translate_one_based_index(index: u32, delta: i64, limit: u32, wrap: bool) -> u32 {
  let shifted = i64::from(index) + delta;
  if wrap {
    // Excel relative formula offsets wrap at the grid bounds (MS-XLSB RgceLocRel).
    return ((shifted - 1).rem_euclid(i64::from(limit)) + 1) as u32;
  }
  u32::try_from(shifted.max(1)).unwrap_or(u32::MAX)
}

fn column_name(mut col: u32) -> String {
  let mut chars = Vec::new();
  while col > 0 {
    col -= 1;
    chars.push(char::from_u32('A' as u32 + col % 26).unwrap_or('A'));
    col /= 26;
  }
  chars.into_iter().rev().collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn range_threshold_references_wrap_at_the_grid_edges() {
    let origin = CellAddress { column: 6, row: 4 };
    assert_eq!(
      translate_wrapped_formula_text(
        "LOG10($F$5) + F5 + $F4 + G$5",
        origin,
        CellAddress::default(),
      ),
      "LOG10($F$5) + XFD1 + $F1048576 + A$5"
    );
  }
}
