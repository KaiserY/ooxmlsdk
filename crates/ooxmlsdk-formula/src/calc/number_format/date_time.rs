use std::fmt::Write;

use icu_locale::Locale;

use crate::DateSystem;

use super::calendar::{CalendarDate, localized_day_period, spreadsheet_format_locale};
use super::{
  NumberFormatAtom, SpreadsheetNumerals, format_color_marker, number_format_atoms,
  number_format_marker, rounded_clock_ticks,
};
use NumberFormatAtom::{Fill, Literal, Reserve, Syntax};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DateTimeFormatError {
  InvalidFormat,
  InvalidDate,
}

#[derive(Clone, Copy)]
enum FormatOutput<'a> {
  Cell,
  Text { ui_language: Option<&'a str> },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ClockUnit {
  Second,
  Minute,
  Hour,
}

impl ClockUnit {
  fn from_symbol(symbol: char) -> Option<Self> {
    match symbol.to_ascii_lowercase() {
      's' => Some(Self::Second),
      'm' => Some(Self::Minute),
      'h' => Some(Self::Hour),
      _ => None,
    }
  }

  fn seconds(self) -> i64 {
    match self {
      Self::Second => 1,
      Self::Minute => 60,
      Self::Hour => 3600,
    }
  }
}

enum Part {
  Literal(char),
  Clock(ClockUnit, usize, bool),
  Calendar(char, usize),
  Fraction(usize),
  Period(String, String),
  Numeric,
  Invalid,
}

const SECONDS_PER_DAY: i64 = 86_400;

pub(super) fn calendar_clock_ticks(serial: f64, precision: usize) -> i64 {
  // Excel adds half a display unit to the full serial, then extracts
  // successive clock fields. Reordering these steps changes boundary ties.
  let scale = 10_i64.pow(precision as u32);
  let rounded = serial + 0.5 / (SECONDS_PER_DAY * scale) as f64;
  let day = rounded.floor();
  let carry = (day - serial.floor()) as i64;
  let hours = (rounded - day) * 24.0;
  let minutes = hours.fract() * 60.0;
  let seconds = minutes.fract() * 60.0;
  (carry * SECONDS_PER_DAY + hours as i64 * 3600 + minutes as i64 * 60) * scale
    + (seconds * scale as f64) as i64
}

struct DateTimePicture {
  parts: Vec<Part>,
  locale: Option<Locale>,
  elapsed_unit: Option<ClockUnit>,
}

/// Format an elapsed-time section. The original sign determines whether
/// the 1900 calendar can be entered, even if the selected section owns the
/// minus sign and receives the magnitude. Calendar names stay with the caller.
pub fn format_elapsed_time(
  number: f64,
  section: &str,
  negative_1900_serial: bool,
  calendar_field: impl FnMut(i64, char, usize) -> Option<String>,
) -> Result<Option<String>, DateTimeFormatError> {
  format_elapsed_time_with_system(
    number,
    section,
    DateSystem::Date1900,
    negative_1900_serial,
    calendar_field,
  )
}

pub fn format_elapsed_time_with_system(
  number: f64,
  section: &str,
  date_system: DateSystem,
  negative_1900_serial: bool,
  calendar_field: impl FnMut(i64, char, usize) -> Option<String>,
) -> Result<Option<String>, DateTimeFormatError> {
  format_elapsed_time_with_numerals(
    number,
    section,
    date_system,
    negative_1900_serial,
    SpreadsheetNumerals::for_format(section),
    calendar_field,
  )
}

/// Format elapsed time with the numeral system already resolved for the
/// complete format code, including sections outside the selected picture.
pub fn format_elapsed_time_with_numerals(
  number: f64,
  section: &str,
  date_system: DateSystem,
  negative_1900_serial: bool,
  numerals: SpreadsheetNumerals,
  calendar_field: impl FnMut(i64, char, usize) -> Option<String>,
) -> Result<Option<String>, DateTimeFormatError> {
  if !section.contains('[') {
    return Ok(None);
  }
  let Some(atoms) = number_format_atoms(section) else {
    return Ok(None);
  };
  if !(0..atoms.len()).any(|index| elapsed_marker(&atoms[index..]).is_some()) {
    return Ok(None);
  }
  let picture = DateTimePicture::parse(&atoms, FormatOutput::Cell)?
    .ok_or(DateTimeFormatError::InvalidFormat)?;
  picture
    .render(
      number,
      negative_1900_serial,
      date_system,
      numerals,
      calendar_field,
    )
    .map(Some)
}

pub(crate) fn format_text_date_time(
  number: f64,
  section: &str,
  date_system: DateSystem,
  negative_1900_serial: bool,
  ui_language: Option<&str>,
  numerals: SpreadsheetNumerals,
) -> Result<Option<String>, DateTimeFormatError> {
  if !section.bytes().any(|ch| {
    matches!(
      ch.to_ascii_lowercase(),
      b'a' | b'b' | b'd' | b'e' | b'g' | b'h' | b'm' | b's' | b'y'
    )
  }) {
    return Ok(None);
  }
  let Some(atoms) = number_format_atoms(section) else {
    return Ok(None);
  };
  let Some(picture) = DateTimePicture::parse(&atoms, FormatOutput::Text { ui_language })? else {
    return Ok(None);
  };
  let date = std::cell::OnceCell::new();
  picture
    .render(
      number,
      negative_1900_serial,
      date_system,
      numerals,
      |serial, symbol, width| {
        date
          .get_or_init(|| CalendarDate::from_serial(serial, date_system))
          .as_ref()?
          .format_field(symbol, width, picture.locale.as_ref())
      },
    )
    .map(Some)
}

pub(super) fn validate_text_era_picture(
  atoms: &[NumberFormatAtom],
  ui_language: Option<&str>,
) -> Result<(), ()> {
  DateTimePicture::parse(atoms, FormatOutput::Text { ui_language })
    .ok()
    .flatten()
    .map(|_| ())
    .ok_or(())
}

impl DateTimePicture {
  fn parse(
    atoms: &[NumberFormatAtom],
    output: FormatOutput<'_>,
  ) -> Result<Option<Self>, DateTimeFormatError> {
    let (mut parts, locale) = parse_parts(atoms, output);
    let numeric = parts.iter().any(|part| matches!(part, Part::Numeric));
    let temporal = parts.iter().any(|part| match part {
      Part::Clock(..) | Part::Period(..) | Part::Calendar('d' | 'm' | 'y', _) => true,
      // With numeric placeholders an E can belong to a scientific picture.
      Part::Calendar(..) => !numeric,
      _ => false,
    });
    if !temporal {
      return Ok(None);
    }
    if numeric || parts.iter().any(|part| matches!(part, Part::Invalid)) {
      return Err(DateTimeFormatError::InvalidFormat);
    }
    let elapsed_unit = resolve_clock_fields(&mut parts)?;
    Ok(Some(Self {
      parts,
      locale,
      elapsed_unit,
    }))
  }

  fn render(
    &self,
    number: f64,
    negative_1900_serial: bool,
    date_system: DateSystem,
    numerals: SpreadsheetNumerals,
    mut calendar_field: impl FnMut(i64, char, usize) -> Option<String>,
  ) -> Result<String, DateTimeFormatError> {
    use DateTimeFormatError::{InvalidDate, InvalidFormat};

    if !number.is_finite() {
      return Err(InvalidDate);
    }
    let elapsed = self.elapsed_unit.is_some();
    let signed_calendar = date_system == DateSystem::LibreOffice;
    let serial_value = if signed_calendar && !elapsed {
      number
    } else {
      number.abs()
    };
    let day = serial_value.floor();
    let time = if elapsed {
      serial_value
    } else {
      serial_value - day
    };
    let precision = self
      .parts
      .iter()
      .filter_map(|part| match part {
        Part::Fraction(width) => Some(*width),
        _ => None,
      })
      .max()
      .unwrap_or(0);
    let scale = 10_i64.pow(precision as u32);
    let raw_seconds = time * SECONDS_PER_DAY as f64;
    let ticks = if elapsed || signed_calendar {
      rounded_clock_ticks(raw_seconds, precision)
    } else {
      calendar_clock_ticks(serial_value, precision)
    };
    let seconds = ticks / scale;
    let fraction = ticks % scale;
    let first_day = if elapsed { 0 } else { day as i64 };
    let serial = first_day
      .checked_add(seconds / SECONDS_PER_DAY)
      .ok_or(InvalidDate)?;
    let invalid_calendar = negative_1900_serial
      || !crate::calc::datetime::is_displayable_calendar_day(serial, date_system);
    let hour = (seconds / ClockUnit::Hour.seconds()) % 24;
    let uses_day_period = self
      .parts
      .iter()
      .any(|part| matches!(part, Part::Period(..)));

    let mut elapsed_seconds = seconds;
    let mut clock_initialized = false;
    let mut formatted = String::new();
    if number < 0.0 && (elapsed || !signed_calendar) {
      formatted.push('-');
    }
    for part in &self.parts {
      match part {
        Part::Literal(ch) => {
          formatted.push(*ch);
          continue;
        }
        Part::Clock(unit, width, _) if self.elapsed_unit == Some(*unit) => {
          let total = elapsed_seconds / unit.seconds();
          write_numeric_field(&mut formatted, total, *width, numerals);
          continue;
        }
        _ if invalid_calendar => return Err(InvalidDate),
        Part::Clock(unit, width, _) => {
          let value = match unit {
            ClockUnit::Hour if uses_day_period => (hour + 11) % 12 + 1,
            ClockUnit::Hour => hour,
            _ => (seconds / unit.seconds()) % 60,
          };
          write_numeric_field(&mut formatted, value, *width, numerals);
        }
        Part::Fraction(width) => {
          let digits = fraction / 10_i64.pow((precision - width) as u32);
          formatted.push('.');
          write_numeric_field(&mut formatted, digits, *width, numerals);
        }
        Part::Calendar(symbol, width) => {
          let value = calendar_field(serial, *symbol, *width).ok_or(InvalidDate)?;
          formatted.push_str(&numerals.format(value));
        }
        Part::Period(am, pm) => {
          let label = if hour < 12 { am } else { pm };
          if let Some(locale) = &self.locale
            && let Some(designator) = localized_day_period(locale, hour as u8, label.len() == 1)
          {
            formatted.push_str(&designator);
          } else {
            formatted.push_str(label);
          }
        }
        Part::Numeric | Part::Invalid => return Err(InvalidFormat),
      }
      if elapsed && !clock_initialized {
        elapsed_seconds = elapsed_clock_remainder(raw_seconds, seconds, scale);
        clock_initialized = true;
      }
    }
    Ok(formatted)
  }
}

fn write_numeric_field(
  output: &mut String,
  value: i64,
  width: usize,
  numerals: SpreadsheetNumerals,
) {
  if numerals == SpreadsheetNumerals::default() {
    write!(output, "{value:0width$}").unwrap();
  } else {
    output.push_str(&numerals.format(format!("{value:0width$}")));
  }
}

fn elapsed_clock_remainder(raw_seconds: f64, seconds: i64, scale: i64) -> i64 {
  // Once Office initializes its clock, subsequent totals use the biased
  // remainder as the day operand. Include carry to the minute or second.
  if scale == 1 {
    let days = (raw_seconds - (seconds / 60 * 60) as f64) + 0.5;
    (days * SECONDS_PER_DAY as f64).round() as i64
  } else {
    let days = (raw_seconds - seconds as f64) * scale as f64 + 0.5;
    (days * SECONDS_PER_DAY as f64) as i64
  }
}

fn elapsed_marker(atoms: &[NumberFormatAtom]) -> Option<(ClockUnit, usize)> {
  let [Syntax('['), Syntax(symbol), ..] = atoms else {
    return None;
  };
  let unit = ClockUnit::from_symbol(*symbol)?;
  let width = symbol_width(&atoms[1..], *symbol);
  matches!(atoms.get(width + 1), Some(Syntax(']'))).then_some((unit, width))
}

fn symbol_width(atoms: &[NumberFormatAtom], symbol: char) -> usize {
  atoms
    .iter()
    .take_while(|atom| matches!(atom, Syntax(ch) if ch.eq_ignore_ascii_case(&symbol)))
    .count()
}

fn parse_parts(
  mut atoms: &[NumberFormatAtom],
  output: FormatOutput<'_>,
) -> (Vec<Part>, Option<Locale>) {
  let ui_language = match output {
    FormatOutput::Cell => None,
    FormatOutput::Text { ui_language } => ui_language,
  };
  let mut parts = Vec::new();
  let mut locale = None;
  while let Some((&atom, rest)) = atoms.split_first() {
    let (part, consumed) = match atom {
      Syntax('[') => {
        if let Some((unit, width)) = elapsed_marker(atoms) {
          (Part::Clock(unit, width, true), width + 2)
        } else {
          let Some((marker, remaining)) = number_format_marker(rest) else {
            parts.push(Part::Invalid);
            break;
          };
          if let Some(currency) = marker.strip_prefix('$') {
            let name = if let Some((name, culture)) = currency.split_once('-') {
              if let Some(resolved) = spreadsheet_format_locale(culture) {
                locale = Some(resolved);
              }
              name
            } else {
              currency
            };
            parts.extend(name.chars().map(Part::Literal));
          } else if !format_color_marker(&marker, ui_language) {
            parts.push(Part::Invalid);
          }
          atoms = remaining;
          continue;
        }
      }
      Syntax('.') if matches!(rest.first(), Some(Syntax('0'))) => {
        let width = symbol_width(rest, '0');
        let part = if width <= 3 {
          Part::Fraction(width)
        } else {
          Part::Numeric
        };
        (part, width + 1)
      }
      Syntax(ch @ ('a' | 'A')) if matches!(rest.first(), Some(Syntax('m' | 'M' | '/'))) => {
        if let [Syntax(m), Syntax('/'), Syntax(p), Syntax(suffix), ..] = rest
          && m.eq_ignore_ascii_case(&'m')
          && p.eq_ignore_ascii_case(&'p')
          && suffix.eq_ignore_ascii_case(&'m')
        {
          (
            Part::Period(
              String::from_iter([ch, *m]),
              String::from_iter([*p, *suffix]),
            ),
            5,
          )
        } else if let [Syntax('/'), Syntax(p), ..] = rest
          && p.eq_ignore_ascii_case(&'p')
        {
          (Part::Period(ch.to_string(), p.to_string()), 3)
        } else {
          (Part::Literal(ch), 1)
        }
      }
      Syntax(ch) => {
        let symbol = ch.to_ascii_lowercase();
        match symbol {
          's' | 'h' => {
            let width = symbol_width(atoms, ch);
            let unit = if symbol == 'h' {
              ClockUnit::Hour
            } else {
              ClockUnit::Second
            };
            (Part::Clock(unit, width.min(2), false), width)
          }
          'y' | 'm' | 'd' | 'e' | 'g' | 'b' => {
            let width = symbol_width(atoms, ch);
            (Part::Calendar(symbol, width), width)
          }
          '0' | '#' | '?' | '@' => (Part::Numeric, 1),
          '!' | 'n' | ']' => (Part::Invalid, 1),
          _ => (Part::Literal(ch), 1),
        }
      }
      Literal(ch) => (Part::Literal(ch), 1),
      Reserve(_) if matches!(output, FormatOutput::Text { .. }) => (Part::Literal(' '), 1),
      Reserve(_) | Fill(_) => {
        atoms = rest;
        continue;
      }
    };
    parts.push(part);
    atoms = &atoms[consumed..];
  }
  (parts, locale)
}

fn resolve_clock_fields(parts: &mut [Part]) -> Result<Option<ClockUnit>, DateTimeFormatError> {
  let mut total = None;
  let mut absolute_seen = false;
  let mut minute_seen = false;
  for index in 0..parts.len() {
    if let Part::Calendar('m', width @ 1..=2) = parts[index]
      && !minute_seen
      && (total.is_some()
        || matches!(
          parts[index + 1..].iter().find(|part| matches!(
            part,
            Part::Clock(..) | Part::Calendar(..) | Part::Period(..)
          )),
          Some(Part::Clock(ClockUnit::Second, _, false))
        ))
    {
      parts[index] = Part::Clock(ClockUnit::Minute, width, false);
    }
    match parts[index] {
      Part::Clock(unit, _, absolute) => {
        if absolute {
          if absolute_seen || total.is_some_and(|earlier| earlier >= unit) {
            return Err(DateTimeFormatError::InvalidFormat);
          }
          absolute_seen = true;
        }
        total = total.max(Some(unit));
        match unit {
          ClockUnit::Hour => minute_seen = false,
          ClockUnit::Minute => minute_seen = true,
          ClockUnit::Second => {}
        }
      }
      Part::Period(..) if absolute_seen => return Err(DateTimeFormatError::InvalidFormat),
      _ => {}
    }
  }
  Ok(total.filter(|_| absolute_seen))
}
