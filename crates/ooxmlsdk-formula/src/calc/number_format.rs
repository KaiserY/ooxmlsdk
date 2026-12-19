use std::borrow::Cow;
use std::ops::Range;

use super::numeric::round_to_decimal_places;

mod calendar;
mod date_time;
mod dbnum;
mod decimal;
mod fraction;
mod general;
mod numerals;
mod separators;

pub use calendar::{
  format_spreadsheet_era_field, spreadsheet_format_locale, spreadsheet_wide_month_name,
  windows_language_tag,
};
pub(crate) use date_time::format_text_date_time;
pub use date_time::{
  DateTimeFormatError, format_elapsed_time, format_elapsed_time_with_numerals,
  format_elapsed_time_with_system,
};
use decimal::ScientificPicture;
pub(crate) use decimal::excel_fixed_magnitude;
pub use decimal::format_fixed_decimal_magnitude;
pub use fraction::{approximate_fraction, fraction_layout};
pub use general::format_dbnum_general;
use general::{GeneralFormatLocale, SimpleFormulaNumberFormat};
pub use numerals::SpreadsheetNumerals;
pub use separators::NumberSeparators;

/// Split a SpreadsheetML format into its value sections. Quoted and escaped
/// semicolons belong to their section, as do characters inside bracket tags.
pub fn split_sections(code: &str) -> Vec<&str> {
  let mut sections = Vec::new();
  let mut start = 0;
  let mut quoted = false;
  let mut escaped = false;
  let mut bracket_depth = 0usize;
  for (index, ch) in code.char_indices() {
    if escaped {
      escaped = false;
      continue;
    }
    match ch {
      '\\' | '_' | '*' if !quoted => escaped = true,
      '"' => quoted = !quoted,
      '[' if !quoted => bracket_depth += 1,
      ']' if !quoted => bracket_depth = bracket_depth.saturating_sub(1),
      ';' if !quoted && bracket_depth == 0 => {
        sections.push(&code[start..index]);
        start = index + ch.len_utf8();
      }
      _ => {}
    }
  }
  sections.push(&code[start..]);
  sections
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NumberFormatAtom {
  Literal(char),
  Syntax(char),
  Reserve(char),
  Fill(char),
}

/// Scan a single format section while retaining literal characters, field
/// syntax, and the two width-dependent formatting operations.
pub fn number_format_atoms(section: &str) -> Option<Vec<NumberFormatAtom>> {
  scan_number_format(section).map(|format| format.atoms)
}

struct ScannedNumberFormat {
  atoms: Vec<NumberFormatAtom>,
  // Empty quotes and zero-width directives can separate otherwise adjacent atoms.
  has_exponent_marker: bool,
}

fn scan_number_format(section: &str) -> Option<ScannedNumberFormat> {
  let mut atoms = Vec::new();
  let mut quoted = false;
  let mut bracketed = false;
  let mut has_exponent_marker = false;
  let mut chars = section.chars().peekable();
  while let Some(ch) = chars.next() {
    atoms.push(match ch {
      '"' => {
        quoted = !quoted;
        continue;
      }
      _ if quoted => NumberFormatAtom::Literal(ch),
      '\\' => NumberFormatAtom::Literal(chars.next()?),
      '_' => NumberFormatAtom::Reserve(chars.next()?),
      '*' => NumberFormatAtom::Fill(chars.next()?),
      _ => {
        match ch {
          '[' => bracketed = true,
          ']' => bracketed = false,
          'E' if !bracketed && matches!(chars.peek(), Some('+' | '-')) => {
            has_exponent_marker = true;
          }
          _ => {}
        }
        NumberFormatAtom::Syntax(ch)
      }
    });
  }
  (!quoted).then_some(ScannedNumberFormat {
    atoms,
    has_exponent_marker,
  })
}

fn number_format_marker(atoms: &[NumberFormatAtom]) -> Option<(String, &[NumberFormatAtom])> {
  use NumberFormatAtom::Syntax;

  let closing = atoms.iter().position(|atom| *atom == Syntax(']'))?;
  let marker = atoms[..closing]
    .iter()
    .map(|atom| match atom {
      Syntax(ch) => Some(*ch),
      _ => None,
    })
    .collect::<Option<String>>()?;
  Some((marker, &atoms[closing + 1..]))
}

fn format_currency_literal(marker: &str) -> Option<&str> {
  Some(
    marker
      .strip_prefix('$')?
      .split('-')
      .next()
      .unwrap_or_default(),
  )
}

pub(crate) fn format_number_picture(
  number: f64,
  section: &str,
  numerals: SpreadsheetNumerals,
) -> Result<Option<String>, ()> {
  use NumberFormatAtom::Syntax;

  if section.is_empty() {
    return Ok(Some(String::new()));
  }
  let tokens = scan_number_format(section).ok_or(())?;
  let atoms = numeric_picture_atoms(&tokens, |_| {}).ok_or(())?;
  if let Some(scientific) = ScientificPicture::parse(&atoms, tokens.has_exponent_marker)? {
    return scientific.format(number, numerals).map(Some);
  }
  if !atoms.iter().any(is_digit) {
    return Ok(None);
  }
  if atoms.contains(&Syntax('e')) || atoms.iter().filter(|atom| **atom == Syntax('%')).count() > 1 {
    return Err(());
  }
  let percent = atoms.contains(&Syntax('%'));
  if atoms.contains(&Syntax('/')) {
    let value = if percent { number * 100.0 } else { number };
    if let Some(formatted) = fraction::format_fraction_picture(value, &atoms, numerals)? {
      return Ok(Some(formatted));
    }
  }
  decimal::format_decimal_picture(number, &atoms, percent, numerals).map(Some)
}

fn numeric_picture_atoms(
  tokens: &ScannedNumberFormat,
  mut inspect_directive: impl FnMut(&str),
) -> Option<Vec<NumberFormatAtom>> {
  use NumberFormatAtom::{Fill, Literal, Syntax};

  let mut atoms = tokens.atoms.as_slice();
  let mut normalized = Vec::with_capacity(atoms.len());
  while let Some((&atom, rest)) = atoms.split_first() {
    atoms = rest;
    match atom {
      Syntax('[') => {
        let (marker, suffix) = number_format_marker(rest)?;
        if let Some(currency) = format_currency_literal(&marker) {
          normalized.extend(currency.chars().map(Literal));
        } else {
          inspect_directive(&marker);
        }
        atoms = suffix;
      }
      Fill(_) if !tokens.has_exponent_marker => {}
      _ => normalized.push(atom),
    }
  }
  Some(normalized)
}

fn is_digit(atom: &NumberFormatAtom) -> bool {
  matches!(atom, NumberFormatAtom::Syntax('0' | '#' | '?'))
}

fn format_color_marker(marker: &str, ui_language: Option<&str>) -> bool {
  let language = ui_language
    .and_then(|language| language.split(['-', '_']).next())
    .unwrap_or_default()
    .to_ascii_lowercase();
  let (colors, indexed) = match language.as_str() {
    "de" => (
      [
        "schwarz", "blau", "zyan", "grün", "magenta", "rot", "weiß", "gelb",
      ],
      "farbe",
    ),
    "fr" => (
      [
        "noir", "bleu", "cyan", "vert", "magenta", "rouge", "blanc", "jaune",
      ],
      "couleur",
    ),
    "es" => (
      [
        "negro", "azul", "cian", "verde", "magenta", "rojo", "blanco", "amarillo",
      ],
      "color",
    ),
    _ => (
      [
        "black", "blue", "cyan", "green", "magenta", "red", "white", "yellow",
      ],
      "color",
    ),
  };
  let marker = marker.to_lowercase();
  colors.contains(&marker.as_str())
    || marker
      .strip_prefix(indexed)
      .and_then(|index| index.trim().parse::<u8>().ok())
      .is_some_and(|index| (1..=56).contains(&index))
}

/// Round a calendar clock to the precision of the active format section.
/// The returned seconds can carry into the next day. The picture contains
/// the realized fractional digits as literals for whole-second renderers.
pub fn rounded_calendar_time_picture(seconds: f64, code: &str) -> (i64, Cow<'_, str>) {
  rounded_calendar_time_picture_with_numerals(seconds, code, SpreadsheetNumerals::for_format(code))
}

/// Round an active section while keeping the complete picture's numeral set.
pub fn rounded_calendar_time_picture_with_numerals(
  seconds: f64,
  code: &str,
  numerals: SpreadsheetNumerals,
) -> (i64, Cow<'_, str>) {
  rounded_time_picture(code, numerals, |precision| {
    rounded_clock_ticks(seconds, precision)
  })
}

/// Format an Excel date serial, preserving the date through clock rounding.
/// The returned seconds are relative to the original day's midnight.
pub fn rounded_serial_time_picture(
  serial: f64,
  code: &str,
  numerals: SpreadsheetNumerals,
) -> (i64, Cow<'_, str>) {
  rounded_time_picture(code, numerals, |precision| {
    date_time::calendar_clock_ticks(serial, precision)
  })
}

fn rounded_time_picture(
  code: &str,
  numerals: SpreadsheetNumerals,
  ticks_for_precision: impl FnOnce(usize) -> i64,
) -> (i64, Cow<'_, str>) {
  let fields = subsecond_format_fields(code);
  let Some(precision) = fields.iter().map(|field| field.len() - 1).max() else {
    return (ticks_for_precision(0), Cow::Borrowed(code));
  };
  let scale = 10_i64.pow(precision as u32);
  let ticks = ticks_for_precision(precision);
  let fraction = ticks % scale;
  let mut picture = String::with_capacity(code.len());
  let mut start = 0;
  for field in fields {
    let width = field.len() - 1;
    let digits = fraction / 10_i64.pow((precision - width) as u32);
    picture.push_str(&code[start..field.start]);
    picture.push_str("\".");
    picture.push_str(&numerals.format(format!("{digits:0width$}")));
    picture.push('"');
    start = field.end;
  }
  picture.push_str(&code[start..]);
  (ticks / scale, Cow::Owned(picture))
}

fn rounded_clock_ticks(seconds: f64, precision: usize) -> i64 {
  if precision == 0 {
    return seconds.round() as i64;
  }
  let scale = 10_i64.pow(precision as u32) as f64;
  (round_to_decimal_places(seconds, precision as i32) * scale).round() as i64
}

fn subsecond_format_fields(code: &str) -> Vec<Range<usize>> {
  let mut fields = Vec::new();
  let mut chars = code.char_indices().peekable();
  while let Some((start, ch)) = chars.next() {
    match ch {
      ';' => break,
      '\\' | '_' | '*' => {
        chars.next();
      }
      '"' | '[' => {
        let closing = if ch == '[' { ']' } else { '"' };
        for (_, ch) in chars.by_ref() {
          if ch == closing {
            break;
          }
        }
      }
      '.' => {
        let mut end = start + 1;
        while chars.peek().is_some_and(|(_, ch)| *ch == '0') {
          chars.next();
          end += 1;
        }
        // MS-OI29500 NFPartSubSecond permits one to three zero digits.
        if (1..=3).contains(&(end - start - 1)) {
          fields.push(start..end);
        }
      }
      _ => {}
    }
  }
  fields
}

// Excel retains fifteen significant decimal digits when deciding how a
// number fits a format. Keep the rounded coefficient in decimal.
fn display_scientific(value: f64) -> String {
  format!("{value:.14e}")
}

/// Format a value in Excel's General picture before fitting to a column.
pub fn format_general_number(value: f64) -> String {
  if value == 0.0 {
    return "0".to_string();
  }
  let abs = value.abs();
  if abs < 1.0e11 {
    // The leading zero of a fraction counts toward the ten-digit budget.
    let integer_digits = if abs >= 1.0 {
      abs.log10().floor() as usize + 1
    } else {
      1
    };
    let decimals = 10usize.saturating_sub(integer_digits);
    let rounded = round_to_decimal_places(value, decimals as i32);
    // Below 10^-4 Excel uses fixed notation only when the fractional
    // slots can represent all 15 display digits. Ignore binary arithmetic
    // noise beyond them without rounding the value used by formulas.
    if rounded.abs() < 1.0e11
      && (abs >= 1.0e-4
        || rounded == value
        || (rounded != 0.0 && display_scientific(value).parse::<f64>().ok() == Some(rounded)))
    {
      return trim_general_fraction(format!("{rounded:.decimals$}"));
    }
  }
  let Some(scientific) = GeneralScientific::new(value) else {
    return value.to_string();
  };
  scientific.format(scientific.precision())
}

/// Decimal components shared by General and its narrower print variants.
#[derive(Clone, Copy)]
pub struct GeneralScientific {
  mantissa: f64,
  exponent: i32,
}

impl GeneralScientific {
  pub fn new(value: f64) -> Option<Self> {
    let (mantissa, exponent) = scientific_mantissa_and_exponent(value)?;
    Some(Self {
      mantissa: mantissa.copysign(value),
      exponent,
    })
  }

  /// Excel reserves room for a third exponent digit starting at 99,
  /// before rounding the mantissa can carry into the next decade.
  pub fn precision(self) -> usize {
    if self.exponent.unsigned_abs() >= 99 {
      5
    } else {
      6
    }
  }

  pub fn format(self, significant_digits: usize) -> String {
    let decimals = significant_digits.clamp(1, 15) - 1;
    let mut mantissa = round_to_decimal_places(self.mantissa, decimals as i32);
    let mut exponent = self.exponent;
    if mantissa.abs() >= 10.0 {
      mantissa /= 10.0;
      exponent += 1;
    }
    let mantissa = trim_general_fraction(format!("{mantissa:.decimals$}"));
    format!("{mantissa}E{exponent:+03}")
  }
}

pub fn scientific_mantissa_and_exponent(value: f64) -> Option<(f64, i32)> {
  // Decimal normalization also handles subnormals, where a binary
  // division by 10.powi(exponent) can divide by zero.
  let decimal = format!("{:e}", value.abs());
  let (mantissa, exponent) = decimal.split_once('e')?;
  Some((mantissa.parse().ok()?, exponent.parse().ok()?))
}

pub fn trim_general_fraction(mut text: String) -> String {
  if text.contains('.') {
    while text.ends_with('0') {
      text.pop();
    }
    if text.ends_with('.') {
      text.pop();
    }
  }
  if text == "-0" { "0".to_string() } else { text }
}

pub(crate) struct FormulaTextFormat<'a> {
  numeric_sections: Vec<&'a str>,
  compiled_pictures: Vec<(usize, FormulaNumberPicture)>,
  general_locale: GeneralFormatLocale,
  text_section: Option<Vec<NumberFormatAtom>>,
  pub(crate) numerals: SpreadsheetNumerals,
}

enum FormulaNumberPicture {
  Simple(SimpleFormulaNumberFormat),
  Scientific(ScientificPicture),
}

pub(crate) enum FormulaNumberDisplay<'a> {
  Formatted(String),
  Picture(f64, &'a str),
}

impl<'a> FormulaTextFormat<'a> {
  pub(crate) fn parse(
    code: &'a str,
    format_locale: Option<&str>,
    ui_language: Option<&str>,
  ) -> Option<Self> {
    let mut sections = split_sections(code);
    if sections.len() > 4 {
      return None;
    }
    let last = scan_number_format(sections.last()?)?;
    let has_text = sections.len() == 4 || last.atoms.contains(&NumberFormatAtom::Syntax('@'));
    if has_text {
      // A text section can replace its operand with a pure literal. Active
      // numeric/date placeholders and an unescaped exclamation mark make it
      // invalid in TEXT. An escaped or quoted character is already literal.
      if last.atoms.iter().any(|atom| {
        matches!(atom, NumberFormatAtom::Syntax(ch)
          if ch.is_ascii_alphabetic() || matches!(ch, '0' | '#' | '?' | '!'))
      }) {
        return None;
      }
      sections.pop();
    }
    let general_locale = GeneralFormatLocale::from_locale(format_locale);
    let mut compiled_pictures = Vec::new();
    // Excel validates explicit format words in every section before it
    // chooses a section or handles an input that is already text.
    for (index, section) in sections.iter().enumerate() {
      if section.is_empty() {
        continue;
      }
      let other;
      let tokens = if !has_text && index + 1 == sections.len() {
        &last
      } else {
        other = scan_number_format(section)?;
        &other
      };
      if let Some(picture) =
        SimpleFormulaNumberFormat::parse(&tokens.atoms, general_locale, ui_language).ok()?
      {
        compiled_pictures.push((index, FormulaNumberPicture::Simple(picture)));
      } else if let Some(picture) = compile_scientific_picture(section, tokens, ui_language).ok()? {
        compiled_pictures.push((index, FormulaNumberPicture::Scientific(picture)));
      }
    }
    Some(Self {
      numeric_sections: sections,
      compiled_pictures,
      general_locale,
      text_section: has_text.then_some(last.atoms),
      numerals: SpreadsheetNumerals::for_format(code),
    })
  }

  pub(crate) fn format_number(&self, original: f64) -> Option<FormulaNumberDisplay<'a>> {
    use FormulaNumberDisplay::{Formatted, Picture};

    let Some(index) = numeric_section_index(&self.numeric_sections, original) else {
      // A conditional picture without a matching section normally falls back
      // to General. An explicitly conditional General section has no fallback.
      if self
        .compiled_pictures
        .iter()
        .any(|(_, picture)| matches!(picture, FormulaNumberPicture::Simple(simple) if simple.is_general()))
      {
        return None;
      }
      let value = if self.numeric_sections.is_empty() {
        original
      } else {
        numeric_general_fallback(&self.numeric_sections, original)?
      };
      return Some(Formatted(self.general_locale.format(value)));
    };
    let (value, section) = selected_numeric_section(&self.numeric_sections, index, original);
    if let Some((_, picture)) = self
      .compiled_pictures
      .iter()
      .find(|(candidate, _)| *candidate == index)
    {
      let text = match picture {
        FormulaNumberPicture::Simple(picture) => {
          // General keeps the sign when a condition chose the section. A
          // positional negative section already receives the magnitude.
          let value =
            if picture.is_general() && leading_condition(self.numeric_sections[index]).is_some() {
              original
            } else {
              value
            };
          picture.render(value, self.general_locale)
        }
        FormulaNumberPicture::Scientific(picture) => picture.format(value, self.numerals).ok()?,
      };
      return Some(Formatted(text));
    }
    Some(Picture(value, section))
  }

  pub(crate) fn render_text<'value>(&self, value: Cow<'value, str>) -> Cow<'value, str> {
    let Some(section) = &self.text_section else {
      return value;
    };
    if section.as_slice() == [NumberFormatAtom::Syntax('@')] {
      return value;
    }
    let mut formatted = String::new();
    for atom in section {
      match *atom {
        NumberFormatAtom::Syntax('@') => formatted.push_str(&value),
        NumberFormatAtom::Literal(ch) | NumberFormatAtom::Syntax(ch) => formatted.push(ch),
        // TEXT emits the reserved space itself and has no column to fill.
        NumberFormatAtom::Reserve(_) => formatted.push(' '),
        NumberFormatAtom::Fill(_) => {}
      }
    }
    Cow::Owned(formatted)
  }
}

fn compile_scientific_picture(
  section: &str,
  tokens: &ScannedNumberFormat,
  ui_language: Option<&str>,
) -> Result<Option<ScientificPicture>, ()> {
  use NumberFormatAtom::Syntax;

  if !tokens
    .atoms
    .iter()
    .any(|atom| matches!(atom, Syntax('e' | 'E')))
  {
    return Ok(None);
  }
  let mut invalid_marker = false;
  let atoms = numeric_picture_atoms(tokens, |marker| {
    invalid_marker |=
      !format_color_marker(marker, ui_language) && parse_condition_marker(marker).is_none();
  })
  .ok_or(())?;
  if let Some(picture) = ScientificPicture::parse(&atoms, tokens.has_exponent_marker)? {
    return if invalid_marker {
      Err(())
    } else {
      Ok(Some(picture))
    };
  }
  if atoms.contains(&Syntax('e')) {
    // Lowercase e belongs to a calendar picture. Validate it before TEXT
    // selects a section, while retaining date fields such as e.000.
    let body;
    let atoms = if let Some(condition) = leading_condition(section) {
      body = number_format_atoms(condition.body).ok_or(())?;
      &body
    } else {
      &tokens.atoms
    };
    date_time::validate_text_era_picture(atoms, ui_language)?;
  }
  Ok(None)
}

/// Choose the numeric section shared by cell display and the TEXT function.
pub fn numeric_section_index(sections: &[&str], number: f64) -> Option<usize> {
  let condition = |index: usize| {
    sections
      .get(index)
      .and_then(|section| leading_condition(section))
  };
  let first = condition(0);
  let second = condition(1);
  if first.is_some() || second.is_some() {
    let three_numeric_sections = sections.len() > 2;
    let positive = number > 0.0 || (!three_numeric_sections && number == 0.0);
    let negative = !three_numeric_sections || number < 0.0;
    if first.map_or(positive, |condition| condition.matches(number)) {
      Some(0)
    } else if sections.len() > 1 && second.map_or(negative, |condition| condition.matches(number)) {
      Some(1)
    } else {
      three_numeric_sections.then_some(2)
    }
  } else {
    let index = if number < 0.0 && sections.len() > 1 {
      1
    } else if number == 0.0 && sections.len() > 2 {
      2
    } else {
      0
    };
    (index < sections.len()).then_some(index)
  }
}

pub(crate) fn select_numeric_text_section<'a>(
  sections: &[&'a str],
  number: f64,
) -> Option<(f64, &'a str)> {
  let Some(index) = numeric_section_index(sections, number) else {
    return Some((numeric_general_fallback(sections, number)?, "General"));
  };
  Some(selected_numeric_section(sections, index, number))
}

/// A single unmatched conditional section uses an implicit General picture.
pub fn numeric_general_fallback(sections: &[&str], number: f64) -> Option<f64> {
  let [section] = sections else {
    return None;
  };
  let condition = leading_condition(section)?;
  Some(if condition.formats_magnitude(false) {
    number.abs()
  } else {
    number
  })
}

/// The selected numeric picture and the operand used to format it. A section
/// that owns the negative sign receives the magnitude.
pub fn selected_numeric_section<'a>(
  sections: &[&'a str],
  index: usize,
  number: f64,
) -> (f64, &'a str) {
  let section = sections[index];
  if let Some(condition) = leading_condition(section) {
    let number = if condition.formats_magnitude(true) {
      number.abs()
    } else {
      number
    };
    return (number, condition.body);
  }
  let ordinary_negative = index == 1 && leading_condition(sections[0]).is_none();
  (
    if ordinary_negative {
      number.abs()
    } else {
      number
    },
    section,
  )
}

#[derive(Clone, Copy)]
struct FormatCondition<'a> {
  operator: &'a str,
  threshold: f64,
  body: &'a str,
}

impl FormatCondition<'_> {
  fn matches(self, number: f64) -> bool {
    match self.operator {
      "<=" => number <= self.threshold,
      ">=" => number >= self.threshold,
      "<>" => number != self.threshold,
      "<" => number < self.threshold,
      ">" => number > self.threshold,
      _ => number == self.threshold,
    }
  }

  fn formats_magnitude(self, matched: bool) -> bool {
    // Excel formats negative-only conditional sections as magnitudes. Its
    // implicit General section also uses the magnitude for a negative-only
    // inequality on either side of the split, or the excluded negative value.
    match self.operator {
      "<" => self.threshold <= 0.0,
      "<=" => self.threshold < 0.0,
      ">" | ">=" => !matched && self.threshold <= 0.0,
      "=" => matched && self.threshold < 0.0,
      "<>" => !matched && self.threshold < 0.0,
      _ => false,
    }
  }
}

fn leading_condition(mut section: &str) -> Option<FormatCondition<'_>> {
  while let Some(rest) = section.trim_start().strip_prefix('[') {
    let (marker, body) = rest.split_once(']')?;
    if marker.starts_with(['<', '>', '=']) {
      let (operator, threshold) = parse_condition_marker(marker)?;
      return Some(FormatCondition {
        operator,
        threshold,
        body,
      });
    }
    section = body;
  }
  None
}

fn parse_condition_marker(marker: &str) -> Option<(&'static str, f64)> {
  for operator in ["<=", ">=", "<>", "<", ">", "="] {
    if let Some(operand) = marker.strip_prefix(operator) {
      return Some((operator, operand.trim().parse().ok()?));
    }
  }
  None
}

#[cfg(test)]
mod tests {
  use super::format_general_number;

  #[test]
  fn general_uses_display_precision_for_small_decimals() {
    for (n, text) in [
      (1.7010000000000015e-5, "0.00001701"),
      (-1.7010000000000008e-5, "-0.00001701"),
      (1.7010000000000062e-5, "1.701E-05"),
      (1.0000000000000003e-9, "0.000000001"),
      (1.0000000000000003e-10, "1E-10"),
    ] {
      assert_eq!(format_general_number(n), text, "{n}");
    }
  }
}
