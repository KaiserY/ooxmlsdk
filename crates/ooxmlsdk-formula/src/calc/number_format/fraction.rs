use super::decimal::{append_literal, render_integral};
use super::{NumberFormatAtom, SpreadsheetNumerals, is_digit, round_to_decimal_places};
use NumberFormatAtom::{Reserve, Syntax};

const MAX_IMPROPER_NUMERATOR: u64 = u32::MAX as u64;

pub(super) fn format_fraction_picture(
  value: f64,
  atoms: &[NumberFormatAtom],
  numerals: SpreadsheetNumerals,
) -> Result<Option<String>, ()> {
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
  fn render(&self, value: f64, numerals: SpreadsheetNumerals) -> Result<String, ()> {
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
    let mut output = String::new();
    if value < 0.0 && (mixed || integral != 0.0 || numerator != 0) {
      output.push('-');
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
          false,
          numerals,
        );
        self.reserve_fraction(&mut output, whole, whole_padded || numerator_padded);
        return Ok(output);
      }
      let whole_digits = if integral != 0.0
        || (numerator == 0 && !omit_redundant_zero(whole.digits, self.numerator))
      {
        format!("{integral:.0}")
      } else {
        String::new()
      };
      render_integral(&mut output, whole.digits, &whole_digits, false, numerals);
      if !whole_digits.is_empty() || whole.digits.contains(&Syntax('0')) {
        append_atoms(&mut output, whole.separator);
      } else if whole_padded || numerator_padded {
        reserve(&mut output, whole.separator.len());
      }
    }
    let numerator = improper_whole
      .unwrap_or_default()
      .checked_mul(denominator)
      .and_then(|whole| whole.checked_add(numerator))
      .filter(|numerator| mixed || *numerator <= MAX_IMPROPER_NUMERATOR)
      .ok_or(())?;
    let digits = numerator.to_string();
    render_integral(&mut output, self.numerator, &digits, false, numerals);
    output.push('/');
    self.denominator.render(&mut output, denominator, numerals);
    render_integral(&mut output, self.suffix, "", false, numerals);
    Ok(output)
  }

  fn reserve_fraction(&self, output: &mut String, whole: &WholePicture<'_>, reserve_digits: bool) {
    let denominator = &self.denominator;
    let left_aligned = denominator.digits.first() == Some(&Syntax('?'));
    if reserve_digits || left_aligned {
      let denominator_width = denominator
        .digits
        .iter()
        .filter(|atom| !left_aligned || **atom != Syntax('#'))
        .count();
      reserve(
        output,
        whole.separator.len()
          + self.numerator.len()
          + 1
          + denominator.prefix.len()
          + denominator_width,
      );
    } else {
      reserve(
        output,
        denominator
          .digits
          .iter()
          .filter(|atom| **atom == Syntax('?'))
          .count(),
      );
    }
    let suffix = self.suffix;
    let reserved_suffix = suffix.iter().rposition(|atom| *atom == Syntax('?'));
    if let Some(end) = reserved_suffix {
      reserve(output, end + 1);
      append_atoms(output, &suffix[end + 1..]);
    } else {
      append_atoms(output, suffix);
    }
  }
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
      return (
        round_to_decimal_places(fraction * fixed as f64, 0) as u64,
        fixed,
      );
    }
    let maximum = 10_u64.pow(self.digits.len().min(15) as u32) - 1;
    approximate_fraction(fraction, maximum, improper_whole)
  }

  fn render(&self, output: &mut String, value: u64, numerals: SpreadsheetNumerals) {
    append_atoms(output, self.prefix);
    let digits = value.to_string();
    if self.fixed.is_some() {
      if self.digits.starts_with(&[Syntax('0')]) {
        for atom in self.digits {
          output.push(if *atom == Syntax('0') {
            numerals.digit('0')
          } else {
            ' '
          });
        }
      } else {
        output.push_str(&digits);
      }
    } else if self.digits.starts_with(&[Syntax('?')]) {
      output.push_str(&numerals.format(&digits));
      render_integral(
        output,
        self.digits.get(digits.len()..).unwrap_or_default(),
        "",
        false,
        numerals,
      );
    } else {
      render_integral(output, self.digits, &digits, false, numerals);
    }
  }
}

fn is_fixed_digit(atom: &NumberFormatAtom) -> bool {
  matches!(atom, Syntax('0'..='9'))
}

// Excel keeps the last continued-fraction convergent that fits the picture.
// It stops once the fractional value is within its decimal tolerance, even
// when the picture could accommodate more denominator digits.
fn approximate_fraction(fraction: f64, maximum: u64, improper_whole: Option<u64>) -> (u64, u64) {
  if fraction == 0.0 {
    return (0, 1);
  }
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

fn append_atoms(output: &mut String, atoms: &[NumberFormatAtom]) {
  for &atom in atoms {
    append_literal(output, atom);
  }
}

fn reserve(output: &mut String, count: usize) {
  output.extend(std::iter::repeat_n(' ', count));
}
