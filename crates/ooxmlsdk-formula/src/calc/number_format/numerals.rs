use std::borrow::Cow;

use super::{NumberFormatAtom, number_format_atoms, number_format_marker};

/// The positional digit set of an Excel number picture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpreadsheetNumerals {
  zero: char,
  numbering_system: Option<&'static str>,
}

impl Default for SpreadsheetNumerals {
  fn default() -> Self {
    Self {
      zero: '0',
      numbering_system: None,
    }
  }
}

impl SpreadsheetNumerals {
  /// Read the numeral-system byte of a legacy LCID or a formatCode16 tag.
  pub fn for_format(code: &str) -> Self {
    if !code.contains("[$") {
      return Self::default();
    }
    let Some(atoms) = number_format_atoms(code) else {
      return Self::default();
    };
    let mut rest = atoms.as_slice();
    while let Some((&atom, tail)) = rest.split_first() {
      rest = tail;
      if atom == NumberFormatAtom::Syntax('[')
        && let Some((marker, suffix)) = number_format_marker(tail)
      {
        rest = suffix;
        if let Some(system) = numeral_system_byte(&marker) {
          return Self::from_system_byte(system);
        }
      }
    }
    Self::default()
  }

  fn from_system_byte(system: u8) -> Self {
    // The extended LCID table assigns the same positional forms to these
    // scripts in both SpreadsheetML formatCode and MS-XLSX formatCode16.
    let (zero, name) = match system {
      0x01 => ('0', "latn"),
      0x02 => ('٠', "arab"),
      0x03 => ('۰', "arabext"),
      0x04 => ('०', "deva"),
      0x05 => ('০', "beng"),
      0x06 => ('੦', "guru"),
      0x07 => ('૦', "gujr"),
      0x08 => ('୦', "orya"),
      0x09 => ('௦', "tamldec"),
      0x0a => ('౦', "telu"),
      0x0b => ('೦', "knda"),
      0x0c => ('൦', "mlym"),
      0x0d => ('๐', "thai"),
      0x0e => ('໐', "laoo"),
      0x0f => ('༠', "tibt"),
      0x10 => ('၀', "mymr"),
      0x12 => ('០', "khmr"),
      0x13 => ('᠐', "mong"),
      0x1d | 0x20 | 0x23 | 0x26 => ('０', "fullwide"),
      _ => return Self::default(),
    };
    Self {
      zero,
      numbering_system: Some(name),
    }
  }

  /// CLDR numbering system for locale-aware calendar fields.
  pub fn numbering_system(self) -> Option<&'static str> {
    self.numbering_system
  }

  /// Convert a generated digit and preserve punctuation.
  pub fn digit(self, ch: char) -> char {
    if self.zero == '0' {
      return ch;
    }
    ch.to_digit(10).map_or(ch, |value| {
      char::from_u32(self.zero as u32 + value).expect("decimal digit is a Unicode scalar")
    })
  }

  /// Convert generated numeric text. The caller retains authored literals.
  pub fn format<'a>(self, digits: impl Into<Cow<'a, str>>) -> Cow<'a, str> {
    let digits = digits.into();
    if self.zero == '0' {
      digits
    } else {
      Cow::Owned(digits.chars().map(|ch| self.digit(ch)).collect())
    }
  }
}

fn numeral_system_byte(marker: &str) -> Option<u8> {
  let (_, culture) = marker.strip_prefix('$')?.split_once('-')?;
  let system = if let Some((_, modifiers)) = culture.split_once(',') {
    (u16::from_str_radix(modifiers, 16).ok()? >> 8) as u8
  } else {
    (u32::from_str_radix(culture, 16).ok()? >> 24) as u8
  };
  (system != 0).then_some(system)
}
