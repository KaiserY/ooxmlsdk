use super::*;
use crate::calc::number_format::{
  SpreadsheetNumerals, format_number_picture, select_numeric_text_section, split_sections,
};

pub(crate) fn display_text_from_value(value: &FormulaValue<'_>) -> String {
  match value {
    FormulaValue::Number(value) if value.is_finite() && value.fract() == 0.0 => value.to_string(),
    FormulaValue::Number(value) if value.is_finite() => value.to_string(),
    FormulaValue::Number(_) => FormulaErrorValue::Value.literal().to_string(),
    FormulaValue::String(value) => value.to_string(),
    FormulaValue::Boolean(value) => {
      if *value {
        "TRUE".to_string()
      } else {
        "FALSE".to_string()
      }
    }
    FormulaValue::Error(value) => value.literal().to_string(),
    FormulaValue::Blank => String::new(),
    FormulaValue::Matrix(_) | FormulaValue::Reference(_) | FormulaValue::RefList(_) => {
      String::new()
    }
  }
}

pub(crate) fn display_text_from_value_with_number_format(
  value: &FormulaValue<'_>,
  context: Option<&NumberFormatContext<'_>>,
) -> Option<String> {
  let FormulaValue::Number(number) = value else {
    return None;
  };
  let format = context?.format_code.as_deref()?;
  format_number_with_format_code(*number, format)
}

fn format_number_with_format_code(number: f64, format: &str) -> Option<String> {
  let (value, section) = select_numeric_text_section(&split_sections(format), number)?;
  format_number_picture(value, section, SpreadsheetNumerals::for_format(format))
    .ok()
    .flatten()
    .or_else(|| (value != number).then(|| value.to_string()))
}

pub(crate) fn error_text(value: &FormulaValue<'_>) -> Option<&'static str> {
  match value {
    FormulaValue::Error(error) => Some(error.literal()),
    _ => None,
  }
}

pub(crate) fn error_value(value: &str) -> FormulaErrorValue {
  crate::parser::formula_error_value(value).unwrap_or(FormulaErrorValue::Error)
}
