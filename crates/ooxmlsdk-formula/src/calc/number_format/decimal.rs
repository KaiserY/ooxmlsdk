use super::{
  NumberFormatAtom, SpreadsheetNumerals, is_digit, round_to_decimal_places,
  scientific_mantissa_and_exponent,
};
use NumberFormatAtom::{Fill, Literal, Reserve, Syntax};

// FIXED and DOLLAR truncate the optional places argument. Negative
// places round before formatting. Every finite double rounds
// to zero at -309 places.
pub(crate) fn excel_fixed_magnitude(value: f64, places: f64) -> Option<(bool, String)> {
  if !places.is_finite() || places.trunc() > 127.0 {
    return None;
  }
  let places = places.trunc().max(-309.0) as i32;
  let rounded = if places < 0 {
    crate::calc::numeric::normalize_formula_number(round_to_decimal_places(value, places))
  } else {
    value
  };
  let magnitude = format_fixed_decimal_magnitude(rounded.abs(), places.max(0) as usize);
  Some((rounded < 0.0, magnitude))
}

/// Render a nonnegative magnitude with Excel's display precision.
pub fn format_fixed_decimal_magnitude(value: f64, decimals: usize) -> String {
  let places = i32::try_from(decimals).unwrap_or(i32::MAX);
  if value.is_finite() && value != 0.0 && value >= 10_f64.powi(15 - places) {
    // Office retains fifteen significant digits and fills remaining digit
    // placeholders with zeros. Keep those digits in decimal through output.
    let scientific = super::display_scientific(value);
    let (mantissa, exponent) = scientific.split_once('e').unwrap();
    let point = exponent.parse::<i32>().unwrap() + 1;
    let digits = mantissa.replace('.', "");
    let integer_digits = point.max(0) as usize;
    let coefficient_digits = integer_digits.min(digits.len());
    let mut result = String::new();
    if integer_digits == 0 {
      result.push('0');
    } else {
      result.push_str(&digits[..coefficient_digits]);
      result.extend(std::iter::repeat_n(
        '0',
        integer_digits - coefficient_digits,
      ));
    }
    if decimals > 0 {
      result.push('.');
      let leading_zeros = decimals.min(point.min(0).unsigned_abs() as usize);
      let remaining = decimals - leading_zeros;
      let fraction = &digits[coefficient_digits..];
      let rendered_digits = remaining.min(fraction.len());
      result.extend(std::iter::repeat_n('0', leading_zeros));
      result.push_str(&fraction[..rendered_digits]);
      result.extend(std::iter::repeat_n('0', remaining - rendered_digits));
    }
    result
  } else {
    let rounded = round_to_decimal_places(value, places);
    format!("{rounded:.decimals$}")
  }
}

pub(super) fn format_decimal_picture(
  number: f64,
  atoms: &[NumberFormatAtom],
  percent: bool,
  numerals: SpreadsheetNumerals,
) -> Result<String, ()> {
  let picture = DecimalPicture::parse(atoms);
  let mut absolute = number.abs();
  for _ in 0..picture.scaling_commas {
    absolute /= 1000.0;
  }
  if percent {
    absolute *= 100.0;
  }
  if !absolute.is_finite() {
    return Err(());
  }
  let digits = format_fixed_decimal_magnitude(absolute, picture.decimal_places());
  let negative = number < 0.0 && digits.bytes().any(|byte| matches!(byte, b'1'..=b'9'));
  Ok(picture.render_digits(&digits, negative, 0, numerals))
}

struct DecimalPicture {
  integral: Vec<NumberFormatAtom>,
  fraction: Option<Vec<NumberFormatAtom>>,
  grouping: bool,
  scaling_commas: usize,
}

impl DecimalPicture {
  fn parse(atoms: &[NumberFormatAtom]) -> Self {
    let mut picture = Self {
      integral: Vec::new(),
      fraction: None,
      grouping: false,
      scaling_commas: 0,
    };
    let mut index = 0;
    while let Some(&atom) = atoms.get(index) {
      if atom == Syntax('.') && picture.fraction.is_none() {
        picture.fraction = Some(Vec::new());
      } else if atom == Syntax(',') {
        let end = atoms[index..]
          .iter()
          .take_while(|atom| **atom == Syntax(','))
          .count()
          + index;
        let after_digit = index > 0 && is_digit(&atoms[index - 1]);
        let before_digit = atoms.get(end).is_some_and(is_digit);
        let after_decimal = picture.fraction.as_ref().is_some_and(Vec::is_empty)
          && index > 0
          && atoms[index - 1] == Syntax('.')
          && picture.integral.iter().any(is_digit);
        if after_digit && before_digit {
          picture.grouping |= picture.fraction.is_none();
        } else if (after_digit || after_decimal) && !before_digit {
          picture.scaling_commas += end - index;
        } else {
          picture.output_atoms().extend_from_slice(&atoms[index..end]);
        }
        index = end;
        continue;
      } else {
        picture.output_atoms().push(atom);
      }
      index += 1;
    }
    picture
  }

  fn output_atoms(&mut self) -> &mut Vec<NumberFormatAtom> {
    self.fraction.as_mut().unwrap_or(&mut self.integral)
  }

  fn decimal_places(&self) -> usize {
    self.fraction.as_ref().map_or(0, |atoms| {
      atoms.iter().filter(|atom| is_digit(atom)).count()
    })
  }

  fn round(&self, value: f64) -> f64 {
    round_to_decimal_places(value, self.decimal_places() as i32)
  }

  fn render(
    &self,
    rounded: f64,
    negative: bool,
    zero_integer_width: usize,
    numerals: SpreadsheetNumerals,
  ) -> String {
    let decimal_places = self.decimal_places();
    let digits = format!("{rounded:.decimal_places$}");
    self.render_digits(&digits, negative, zero_integer_width, numerals)
  }

  fn render_digits(
    &self,
    digits: &str,
    negative: bool,
    zero_integer_width: usize,
    numerals: SpreadsheetNumerals,
  ) -> String {
    let (integer, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let zeroes;
    let integer = if integer == "0" {
      zeroes = "0".repeat(zero_integer_width);
      &zeroes
    } else {
      integer
    };
    let mut output = String::new();
    if negative {
      output.push('-');
    }
    render_integral(
      &mut output,
      &self.integral,
      integer,
      self.grouping,
      numerals,
    );
    self.render_fraction(&mut output, fraction, numerals);
    output
  }

  fn render_fraction(&self, output: &mut String, digits: &str, numerals: SpreadsheetNumerals) {
    if let Some(atoms) = &self.fraction {
      output.push('.');
      render_decimal_places(output, atoms, digits, numerals);
    }
  }
}

fn render_integral(
  output: &mut String,
  atoms: &[NumberFormatAtom],
  digits: &str,
  grouping: bool,
  numerals: SpreadsheetNumerals,
) {
  let mut reversed = String::new();
  integral_reversed(atoms, digits, grouping, numerals, |atom| {
    append_literal(&mut reversed, atom)
  });
  output.extend(reversed.chars().rev());
}

// Digit fields consume their input from the right. Keep unfilled '?' slots
// distinct from literal spaces until the caller chooses text or print output.
pub(super) fn integral_reversed(
  atoms: &[NumberFormatAtom],
  digits: &str,
  grouping: bool,
  numerals: SpreadsheetNumerals,
  mut emit: impl FnMut(NumberFormatAtom),
) {
  let first = atoms.iter().position(is_digit).unwrap_or(atoms.len());
  let mut digits = digits.bytes().rev().map(char::from);
  let mut rendered = 0usize;
  let mut field = atoms[first..].iter().rev();
  loop {
    let digit = match field.next().copied() {
      Some(Syntax(placeholder @ ('0' | '#' | '?'))) => match (digits.next(), placeholder) {
        (None, '#') => continue,
        (None, '0') => Some('0'),
        (value, _) => value,
      },
      Some(atom) => {
        emit(atom);
        continue;
      }
      None => match digits.next() {
        Some(value) => Some(value),
        None => break,
      },
    };
    if grouping && rendered > 0 && rendered.is_multiple_of(3) {
      emit(if digit.is_some() {
        Literal(',')
      } else {
        Reserve(',')
      });
    }
    emit(digit.map_or(Reserve(numerals.digit('0')), |ch| {
      Literal(numerals.digit(ch))
    }));
    rendered += 1;
  }
  for &atom in atoms[..first].iter().rev() {
    emit(atom);
  }
}

fn render_decimal_places(
  output: &mut String,
  atoms: &[NumberFormatAtom],
  digits: &str,
  numerals: SpreadsheetNumerals,
) {
  let significant = digits.trim_end_matches('0').len();
  let mut index = 0;
  for &atom in atoms {
    if let Syntax(placeholder @ ('0' | '#' | '?')) = atom {
      if index < significant || placeholder == '0' {
        output.push(numerals.digit(char::from(digits.as_bytes()[index])));
      } else if placeholder == '?' {
        output.push(' ');
      }
      index += 1;
    } else {
      append_literal(output, atom);
    }
  }
}

pub(super) fn append_literal(output: &mut String, atom: NumberFormatAtom) {
  match atom {
    Literal(ch) | Syntax(ch) => output.push(ch),
    Reserve(_) => output.push(' '),
    Fill(_) => {}
  }
}

pub(super) struct ScientificPicture {
  mantissa: DecimalPicture,
  exponent: DecimalPicture,
  positive_sign: bool,
}

impl ScientificPicture {
  pub(super) fn parse(
    atoms: &[NumberFormatAtom],
    has_exponent_marker: bool,
  ) -> Result<Option<Self>, ()> {
    let Some(index) = atoms.iter().position(|atom| *atom == Syntax('E')) else {
      return Ok(None);
    };
    let [Syntax(sign @ ('+' | '-')), exponent @ ..] = &atoms[index + 1..] else {
      return Err(());
    };
    let mantissa = &atoms[..index];
    if !has_exponent_marker
      || atoms
        .iter()
        .any(|atom| matches!(atom, Syntax('e' | '/' | '%')))
      || exponent.contains(&Syntax('E'))
      || !mantissa.iter().any(is_scientific_field)
      || !exponent.iter().any(is_scientific_field)
      || exponent
        .windows(3)
        .any(|atoms| matches!(atoms, [Syntax(','), Syntax(','), digit] if is_digit(digit)))
    {
      return Err(());
    }
    Ok(Some(Self {
      mantissa: DecimalPicture::parse(mantissa),
      exponent: DecimalPicture::parse(exponent),
      positive_sign: *sign == '+',
    }))
  }

  pub(super) fn format(&self, value: f64, numerals: SpreadsheetNumerals) -> Result<String, ()> {
    let mantissa = &self.mantissa;
    let integer_width = mantissa
      .integral
      .iter()
      .filter(|atom| is_digit(atom))
      .count();
    // A grouping separator gives the mantissa at least four integer places.
    let integer_width = if mantissa.grouping {
      integer_width.max(4)
    } else {
      integer_width
    };
    let (rounded, power) = scientific_digits(value, mantissa, integer_width).ok_or(())?;
    let zero_width = if value == 0.0 { integer_width } else { 0 };
    let mut output = mantissa.render(rounded, value < 0.0, zero_width, numerals);
    output.push('E');
    self.render_exponent(&mut output, power, numerals);
    Ok(output)
  }

  fn render_exponent(&self, output: &mut String, power: i32, numerals: SpreadsheetNumerals) {
    let exponent = &self.exponent;
    let first = exponent
      .integral
      .iter()
      .position(is_scientific_field)
      .unwrap_or(exponent.integral.len());
    for &atom in &exponent.integral[..first] {
      append_literal(output, atom);
    }
    // E and its authored sign form one token. The realized sign follows
    // any literals that precede the exponent's first numeric field.
    if power < 0 {
      output.push('-');
    } else if self.positive_sign {
      output.push('+');
    }
    let integral = &exponent.integral[first..];
    let digits = if exponent.fraction.is_some() || integral.iter().any(is_digit) {
      power.unsigned_abs().to_string()
    } else {
      String::new()
    };
    render_integral(output, integral, &digits, false, numerals);
    exponent.render_fraction(output, &"0".repeat(exponent.decimal_places()), numerals);
  }
}

fn is_scientific_field(atom: &NumberFormatAtom) -> bool {
  matches!(atom, Syntax('0'..='9' | '#' | '?' | '.'))
}

fn scientific_digits(
  value: f64,
  mantissa: &DecimalPicture,
  integer_width: usize,
) -> Option<(f64, i32)> {
  let (normalized, decimal_exponent) = scientific_mantissa_and_exponent(value)?;
  if value == 0.0 {
    return Some((0.0, 0));
  }
  if integer_width == 0 && mantissa.decimal_places() == 0 {
    // A mantissa made of fixed digits or a bare decimal point has no
    // output slots for the significant digits.
    return Some((0.0, 1));
  }
  let period = integer_width.max(1) as i32;
  let (mut power, digits) = if integer_width == 0 {
    (decimal_exponent + 1, normalized / 10.0)
  } else {
    let power = decimal_exponent.div_euclid(period) * period;
    (power, normalized * 10_f64.powi(decimal_exponent - power))
  };
  let limit = 10_f64.powi(integer_width as i32);
  let mut rounded = mantissa.round(digits);
  if rounded >= limit {
    rounded = mantissa.round(digits / 10_f64.powi(period));
    power += period;
  }
  Some((rounded, power))
}
