use super::decimal::{append_literal, integral_reversed};
use super::{NumberFormatAtom, SpreadsheetNumerals, is_digit, round_to_decimal_places};
use NumberFormatAtom::{Literal, Reserve, Syntax};

const MAX_IMPROPER_NUMERATOR: u64 = u32::MAX as u64;

pub(super) fn format_fraction_picture(
  value: f64,
  atoms: &[NumberFormatAtom],
  numerals: SpreadsheetNumerals,
) -> Result<Option<String>, ()> {
  let Some(items) = fraction_atoms(value, atoms, numerals)? else {
    return Ok(None);
  };
  let mut text = String::with_capacity(items.len());
  for atom in items {
    append_literal(&mut text, atom);
  }
  Ok(Some(text))
}

/// Render a selected, scaled fraction section for fixed output. Mapped
/// digits are literals. Missing fields retain the glyph widths that TEXT
/// converts to ordinary spaces.
pub fn fraction_layout(
  value: f64,
  atoms: &[NumberFormatAtom],
  numerals: SpreadsheetNumerals,
) -> Option<Vec<NumberFormatAtom>> {
  fraction_atoms(value, atoms, numerals).ok().flatten()
}

fn fraction_atoms(
  value: f64,
  atoms: &[NumberFormatAtom],
  numerals: SpreadsheetNumerals,
) -> Result<Option<Vec<NumberFormatAtom>>, ()> {
  let Some(slash) = atoms.iter().position(|atom| *atom == Syntax('/')) else {
    return Ok(None);
  };
  let (before, after) = (&atoms[..slash], &atoms[slash + 1..]);
  if !before.iter().any(is_digit) {
    return Ok(None);
  }
  if atoms.contains(&Syntax('.')) || after.contains(&Syntax('/')) {
    return Err(());
  }
  let (denominator, suffix) = DenominatorPicture::parse(after)?;
  let (whole, numerator) = split_numerator(before);
  let picture = FractionPicture {
    whole,
    numerator,
    denominator,
    suffix,
  };
  picture.render(value, numerals).map(Some)
}

struct FractionPicture<'a> {
  whole: Option<WholePicture<'a>>,
  numerator: &'a [NumberFormatAtom],
  denominator: DenominatorPicture<'a>,
  suffix: &'a [NumberFormatAtom],
}

struct WholePicture<'a> {
  digits: &'a [NumberFormatAtom],
  separator: &'a [NumberFormatAtom],
}

fn split_numerator(atoms: &[NumberFormatAtom]) -> (Option<WholePicture<'_>>, &[NumberFormatAtom]) {
  let Some(last) = atoms.iter().rposition(is_digit) else {
    return (None, atoms);
  };
  // A literal between two digit runs delimits the whole and numerator.
  // A width reservation belongs to its digit run, as in #_#/#.
  let separator = atoms[..last]
    .iter()
    .rposition(|atom| !is_digit(atom) && !matches!(atom, Reserve(_)));
  let Some(separator) = separator else {
    return (None, atoms);
  };
  let Some(whole_end) = atoms[..separator].iter().rposition(is_digit) else {
    return (None, atoms);
  };
  (
    Some(WholePicture {
      digits: &atoms[..=whole_end],
      separator: &atoms[whole_end + 1..=separator],
    }),
    &atoms[separator + 1..],
  )
}

impl FractionPicture<'_> {
  fn render(&self, value: f64, numerals: SpreadsheetNumerals) -> Result<Vec<NumberFormatAtom>, ()> {
    if !value.is_finite() {
      return Err(());
    }
    let mut integral = value.abs().floor();
    let fraction = value.abs() - integral;
    let mixed = self.whole.is_some();
    if !mixed && integral > MAX_IMPROPER_NUMERATOR as f64 {
      return Err(());
    }
    let improper_whole = (!mixed).then_some(integral as u64);
    let (mut numerator, denominator) = self.denominator.approximate(fraction, improper_whole);
    if mixed && numerator == denominator {
      integral += 1.0;
      numerator = 0;
    }
    let mut output = Vec::new();
    if value < 0.0 && (mixed || integral != 0.0 || numerator != 0) {
      output.push(Literal('-'));
    }
    if let Some(whole) = &self.whole {
      let numerator_required = self.numerator.contains(&Syntax('0'));
      let whole_padded = whole.digits.contains(&Syntax('?'));
      let numerator_padded = self
        .numerator
        .iter()
        .take_while(|atom| **atom != Syntax('0'))
        .any(|atom| *atom == Syntax('?'));
      if numerator == 0 && !numerator_required {
        render_integral(
          &mut output,
          whole.digits,
          &format!("{integral:.0}"),
          numerals,
        );
        self.reserve_fraction(
          &mut output,
          whole,
          whole_padded || numerator_padded,
          numerals,
        );
        return Ok(output);
      }
      let whole_digits = if integral != 0.0
        || (numerator == 0 && !omit_redundant_zero(whole.digits, self.numerator))
      {
        format!("{integral:.0}")
      } else {
        String::new()
      };
      render_integral(&mut output, whole.digits, &whole_digits, numerals);
      if !whole_digits.is_empty() || whole.digits.contains(&Syntax('0')) {
        output.extend_from_slice(whole.separator);
      } else if whole_padded || numerator_padded {
        reserve(&mut output, whole.separator, numerals);
      }
    }
    let numerator = improper_whole
      .unwrap_or_default()
      .checked_mul(denominator)
      .and_then(|whole| whole.checked_add(numerator))
      .filter(|numerator| mixed || *numerator <= MAX_IMPROPER_NUMERATOR)
      .ok_or(())?;
    let digits = numerator.to_string();
    render_integral(&mut output, self.numerator, &digits, numerals);
    output.push(Literal('/'));
    self.denominator.render(&mut output, denominator, numerals);
    render_integral(&mut output, self.suffix, "", numerals);
    Ok(output)
  }

  fn reserve_fraction(
    &self,
    output: &mut Vec<NumberFormatAtom>,
    whole: &WholePicture<'_>,
    reserve_digits: bool,
    numerals: SpreadsheetNumerals,
  ) {
    let denominator = &self.denominator;
    let left_aligned = denominator.digits.first() == Some(&Syntax('?'));
    if reserve_digits || left_aligned {
      reserve(output, whole.separator, numerals);
      reserve(output, self.numerator, numerals);
      output.push(Reserve('/'));
      reserve(output, denominator.prefix, numerals);
    }
    for &atom in denominator.digits {
      let keep = if reserve_digits || left_aligned {
        !left_aligned || atom != Syntax('#')
      } else {
        atom == Syntax('?')
      };
      if keep {
        output.push(reservation(atom, numerals));
      }
    }
    let suffix = self.suffix;
    if let Some(end) = suffix.iter().rposition(|atom| *atom == Syntax('?')) {
      reserve(output, &suffix[..=end], numerals);
      output.extend_from_slice(&suffix[end + 1..]);
    } else {
      output.extend_from_slice(suffix);
    }
  }
}

fn render_integral(
  output: &mut Vec<NumberFormatAtom>,
  atoms: &[NumberFormatAtom],
  digits: &str,
  numerals: SpreadsheetNumerals,
) {
  let start = output.len();
  integral_reversed(atoms, digits, false, numerals, |atom| output.push(atom));
  output[start..].reverse();
}

fn reservation(atom: NumberFormatAtom, numerals: SpreadsheetNumerals) -> NumberFormatAtom {
  Reserve(match atom {
    Syntax('0' | '?' | '#') => numerals.digit('0'),
    Syntax(ch) | Literal(ch) | Reserve(ch) | NumberFormatAtom::Fill(ch) => ch,
  })
}

fn reserve(
  output: &mut Vec<NumberFormatAtom>,
  atoms: &[NumberFormatAtom],
  numerals: SpreadsheetNumerals,
) {
  output.extend(atoms.iter().map(|&atom| reservation(atom, numerals)));
}

fn omit_redundant_zero(whole: &[NumberFormatAtom], numerator: &[NumberFormatAtom]) -> bool {
  whole
    .iter()
    .filter(|atom| is_digit(atom))
    .copied()
    .eq([Syntax('#')])
    && numerator.iter().find(|atom| is_digit(atom)) == Some(&Syntax('0'))
}

struct DenominatorPicture<'a> {
  prefix: &'a [NumberFormatAtom],
  digits: &'a [NumberFormatAtom],
  fixed: Option<u64>,
}

impl<'a> DenominatorPicture<'a> {
  fn parse(atoms: &'a [NumberFormatAtom]) -> Result<(Self, &'a [NumberFormatAtom]), ()> {
    let start = atoms
      .iter()
      .position(|atom| is_digit(atom) || is_fixed_digit(atom))
      .ok_or(())?;
    let candidate = &atoms[start..];
    let fixed_width = candidate
      .iter()
      .take_while(|atom| is_fixed_digit(atom))
      .count();
    let fixed_digits = &candidate[..fixed_width];
    let fixed = if fixed_digits.iter().any(|atom| *atom != Syntax('0')) {
      Some(
        fixed_digits
          .iter()
          .try_fold(0u64, |value, atom| {
            let Syntax(digit) = *atom else { return None };
            value
              .checked_mul(10)?
              .checked_add(u64::from(digit.to_digit(10)?))
          })
          .ok_or(())?,
      )
    } else {
      None
    };
    let width = if fixed.is_some() {
      fixed_width
    } else {
      candidate.iter().take_while(|atom| is_digit(atom)).count()
    };
    Ok((
      Self {
        prefix: &atoms[..start],
        digits: &candidate[..width],
        fixed,
      },
      &candidate[width..],
    ))
  }

  fn approximate(&self, fraction: f64, improper_whole: Option<u64>) -> (u64, u64) {
    if let Some(fixed) = self.fixed {
      if fixed == 1 {
        return (round_to_decimal_places(fraction, 0) as u64, fixed);
      }
      // Excel applies the rounding tolerance to the fractional part
      // before multiplying it by the denominator. Use one relative
      // epsilon at the half step. Decimal ROUND on the product would
      // carry the residual of 1.15 up to 2/10 instead of 1/10.
      let scale = fixed as f64;
      let midpoint = ((fraction * scale).floor() + 0.5) / scale;
      let adjusted = (fraction + midpoint * f64::EPSILON).min(1.0);
      return ((adjusted * scale).round() as u64, fixed);
    }
    approximate_fraction(fraction, self.digits.len(), improper_whole)
  }

  fn render(&self, output: &mut Vec<NumberFormatAtom>, value: u64, numerals: SpreadsheetNumerals) {
    output.extend_from_slice(self.prefix);
    let digits = value.to_string();
    if self.fixed.is_some() {
      if self.digits.starts_with(&[Syntax('0')]) {
        for atom in self.digits {
          output.push(if *atom == Syntax('0') {
            Literal(numerals.digit('0'))
          } else {
            reservation(*atom, numerals)
          });
        }
      } else {
        output.extend(digits.chars().map(Literal));
      }
    } else if self.digits.starts_with(&[Syntax('?')]) {
      output.extend(numerals.format(&digits).chars().map(Literal));
      render_integral(
        output,
        self.digits.get(digits.len()..).unwrap_or_default(),
        "",
        numerals,
      );
    } else {
      render_integral(output, self.digits, &digits, numerals);
    }
  }
}

fn is_fixed_digit(atom: &NumberFormatAtom) -> bool {
  matches!(atom, Syntax('0'..='9'))
}

/// Approximate the fractional part of a magnitude for an Excel fraction
/// picture. Supply the whole part for an improper fraction so the combined
/// numerator respects Excel's limit. The result can carry into the next unit.
pub fn approximate_fraction(
  fraction: f64,
  denominator_digits: usize,
  improper_whole: Option<u64>,
) -> (u64, u64) {
  if !(0.0..=1.0).contains(&fraction) || fraction == 0.0 || denominator_digits == 0 {
    return (0, 1);
  }
  // Excel keeps the last continued-fraction convergent that fits the picture.
  // It stops once the fractional value is within its decimal tolerance, even
  // when the picture could accommodate more denominator digits.
  let maximum = 10_u64.pow(denominator_digits.min(15) as u32) - 1;
  let (mut previous_numerator, mut previous_denominator) = (1, 0);
  let (mut numerator, mut denominator) = (0, 1);
  let mut reciprocal = 1.0 / fraction;
  loop {
    let term = reciprocal.floor();
    let capacity = (maximum - previous_denominator) / denominator;
    if term > capacity as f64 {
      return (numerator, denominator);
    }
    let coefficient = term as u64;
    let next_numerator = previous_numerator + coefficient * numerator;
    let next_denominator = previous_denominator + coefficient * denominator;
    if let Some(whole) = improper_whole
      && (next_numerator > MAX_IMPROPER_NUMERATOR
        || whole > 0 && next_denominator > (MAX_IMPROPER_NUMERATOR - next_numerator) / whole)
    {
      return (numerator, denominator);
    }
    (previous_numerator, numerator) = (numerator, next_numerator);
    (previous_denominator, denominator) = (denominator, next_denominator);
    let remainder = reciprocal - term;
    if remainder == 0.0 || (fraction - numerator as f64 / denominator as f64).abs() <= 1.0e-14 {
      return (numerator, denominator);
    }
    reciprocal = 1.0 / remainder;
  }
}

#[cfg(test)]
mod tests {
  use super::super::{SpreadsheetNumerals, format_number_picture};

  #[test]
  fn fixed_fraction_text_preserves_spacing_and_half_step_rounding() {
    for (value, pattern, expected) in [
      (0.0625, "# ??/8", "  1/8"),
      (0.15, "# ??/10", "  2/10"),
      (1.15, "# ??/10", "1  1/10"),
      (1.005, "# ??/100", "1       "),
      (1.095, "# ??/100", "1 10/100"),
    ] {
      let text = format_number_picture(value, pattern, SpreadsheetNumerals::default()).unwrap();
      assert_eq!(text.as_deref(), Some(expected), "{value} {pattern}");
    }
  }
}
