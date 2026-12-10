use std::collections::HashMap;

use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;
use ooxmlsdk_formula::calc::query::{lookup_search_key, may_be_wildcard, wildcard_match};
use ooxmlsdk_formula::calc::text::half_width_like_asc;

use super::worksheet::{CalcCell, CalcSheet, CellAddress, CellRange};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Value {
  Number(u64),
  Text(String),
  Boolean(bool),
  Error(String),
}

fn number(text: &str) -> Option<Value> {
  let value = text.trim().parse::<f64>().ok().filter(|v| v.is_finite())?;
  Some(Value::Number(if value == 0.0 {
    0
  } else {
    value.to_bits()
  }))
}

fn value(cell: &CalcCell, texts: &mut HashMap<String, usize>) -> Option<Value> {
  let text = cell.display_text.as_str();
  match cell.data_type {
    Some(x::CellValues::Error) => Some(Value::Error(text.to_owned())),
    Some(x::CellValues::Boolean) => Some(Value::Boolean(
      text == "1" || text.eq_ignore_ascii_case("true"),
    )),
    Some(x::CellValues::String | x::CellValues::SharedString | x::CellValues::InlineString)
      if cell.has_value() =>
    {
      let key = if text.is_ascii() {
        text.to_ascii_lowercase()
      } else {
        lookup_search_key(&half_width_like_asc(text))
      };
      *texts.entry(key.clone()).or_default() += 1;
      Some(number(&key).unwrap_or(Value::Text(key)))
    }
    _ => number(text),
  }
}

/// Excel counts across the union of the rule's areas. A physical blank can
/// match an empty string criterion but never receives either format itself.
pub(super) fn evaluate(sheet: &CalcSheet, references: &[CellRange]) -> HashMap<CellAddress, bool> {
  let mut areas: Vec<_> = references
    .iter()
    .map(|&r| {
      (
        r,
        u64::from(r.end.row - r.start.row + 1) * u64::from(r.end.col - r.start.col + 1),
      )
    })
    .collect();
  let mut values = Vec::new();
  let mut counts = HashMap::new();
  let mut texts = HashMap::new();
  for cell in sheet.rows.iter().flat_map(|row| &row.cells) {
    let Some(address) = cell.address() else {
      continue;
    };
    if !areas.iter().any(|(range, _)| range.contains(address)) {
      continue;
    }
    let Some(key) = value(cell, &mut texts) else {
      continue;
    };
    for (_, blanks) in areas
      .iter_mut()
      .filter(|(range, _)| range.contains(address))
    {
      *blanks -= 1;
    }
    *counts.entry(key.clone()).or_insert(0_usize) += 1;
    values.push((address, key));
  }
  if areas.iter().any(|(_, blanks)| *blanks > 0)
    && let Some(count) = counts.get_mut(&Value::Text(String::new()))
  {
    *count += 1;
  }
  // A wildcard is a criterion only for the cell containing it. Other text
  // still compares literally. Numeric text remains searchable as text too.
  for (key, count) in &mut counts {
    if let Value::Text(pattern) = key
      && may_be_wildcard(pattern)
    {
      *count = texts
        .iter()
        .filter(|(text, _)| wildcard_match(pattern, text))
        .map(|(_, n)| n)
        .take(2)
        .sum();
    }
  }
  values
    .into_iter()
    .map(|(address, key)| (address, counts[&key] > 1))
    .collect()
}
