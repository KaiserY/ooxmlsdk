use super::*;
use crate::calc::number_format::{
  SpreadsheetNumerals, format_number_picture, select_numeric_text_section, split_sections,
};

pub(crate) fn display_text_from_value(value: &FormulaValue<'_>) -> String {
  match value {
    FormulaValue::Number(value) if value.is_finite() && value.fract() == 0.0 => value.to_string(),
    FormulaValue::Number(value) if value.is_finite() => value.to_string(),
    FormulaValue::Number(_) => error_text_value(FormulaErrorValue::Value).to_string(),
    FormulaValue::String(value) => value.to_string(),
    FormulaValue::Boolean(value) => {
      if *value {
        "TRUE".to_string()
      } else {
        "FALSE".to_string()
      }
    }
    FormulaValue::Error(value) => error_text_value(*value).to_string(),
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
    FormulaValue::Error(error) => Some(error_text_value(*error)),
    _ => None,
  }
}

pub(crate) fn error_value(value: &str) -> FormulaErrorValue {
  crate::parser::formula_error_value(value)
    .map(crate::code::formula_error_from_lex)
    .unwrap_or(FormulaErrorValue::Error)
}

pub(crate) fn error_text_value(value: FormulaErrorValue) -> &'static str {
  match value {
    FormulaErrorValue::Null => "#NULL!",
    FormulaErrorValue::Div0 => "#DIV/0!",
    FormulaErrorValue::Value => "#VALUE!",
    FormulaErrorValue::Ref => "#REF!",
    FormulaErrorValue::Name => "#NAME?",
    FormulaErrorValue::Num => "#NUM!",
    FormulaErrorValue::NA => "#N/A",
    FormulaErrorValue::GettingData => "#GETTING_DATA",
    FormulaErrorValue::Spill => "#SPILL!",
    FormulaErrorValue::Calc => "#CALC!",
    FormulaErrorValue::Error => "#ERROR!",
    FormulaErrorValue::NotImplemented => "#N/IMPL!",
    FormulaErrorValue::CircularReference => "#CIRC!",
    FormulaErrorValue::IllegalChar => "Err:501",
    FormulaErrorValue::IllegalArgument => "Err:502",
    FormulaErrorValue::IllegalParameter => "Err:504",
    FormulaErrorValue::Pair => "Err:507",
    FormulaErrorValue::PairExpected => "Err:508",
    FormulaErrorValue::OperatorExpected => "Err:509",
    FormulaErrorValue::VariableExpected => "Err:510",
    FormulaErrorValue::Parameter => "Err:511",
    FormulaErrorValue::CodeOverflow => "Err:512",
    FormulaErrorValue::StringOverflow => "Err:513",
    FormulaErrorValue::StackOverflow => "Err:514",
    FormulaErrorValue::InvalidVariable => "Err:516",
    FormulaErrorValue::InvalidOpcode => "Err:517",
    FormulaErrorValue::InvalidStackValue => "Err:518",
    FormulaErrorValue::InvalidToken => "Err:520",
    FormulaErrorValue::NoConvergence => "Err:523",
    FormulaErrorValue::NoAddin => "Err:530",
    FormulaErrorValue::NoMacro => "Err:531",
    FormulaErrorValue::NestedArray => "Err:533",
    FormulaErrorValue::MatrixSize => "Err:538",
    FormulaErrorValue::BadArrayContent => "Err:539",
    FormulaErrorValue::LinkFormulaNeedingCheck => "Err:540",
  }
}
