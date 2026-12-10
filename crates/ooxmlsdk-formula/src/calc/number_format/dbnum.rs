use icu_locale::Locale;

use super::{
  format_fixed_decimal_magnitude, scientific_mantissa_and_exponent, trim_general_fraction,
};

#[derive(Clone, Copy)]
pub(super) enum DbNumKind {
  Ordinary,
  Financial,
  Fullwidth,
  Fourth,
}

impl DbNumKind {
  pub(super) fn parse(marker: &str) -> Option<Self> {
    let (prefix, digit) = marker.trim().split_at_checked(5)?;
    if !prefix.eq_ignore_ascii_case("DBNum") {
      return None;
    }
    match digit {
      "1" => Some(Self::Ordinary),
      "2" => Some(Self::Financial),
      "3" => Some(Self::Fullwidth),
      "4" => Some(Self::Fourth),
      _ => None,
    }
  }
}

#[derive(Clone, Copy)]
pub(super) enum DbNumLocale {
  SimplifiedChinese,
  TraditionalChinese,
  Japanese,
  Korean,
}

impl DbNumLocale {
  pub(super) fn from_locale(locale: &Locale) -> Option<Self> {
    match locale.id.language.as_str() {
      "zh" => {
        let traditional = locale.id.script.map_or_else(
          || {
            locale
              .id
              .region
              .is_some_and(|region| matches!(region.as_str(), "TW" | "HK" | "MO"))
          },
          |script| script.as_str() == "Hant",
        );
        Some(if traditional {
          Self::TraditionalChinese
        } else {
          Self::SimplifiedChinese
        })
      }
      "ja" => Some(Self::Japanese),
      "ko" => Some(Self::Korean),
      _ => None,
    }
  }
}

#[derive(Clone, Copy)]
pub(super) struct DbNum {
  digits: [char; 10],
  small_units: [char; 3],
  large_units: [char; 3],
  fill_zero_gaps: bool,
  omit_unit_one: bool,
}

impl DbNum {
  pub(super) fn new(kind: DbNumKind, locale: DbNumLocale) -> Option<Self> {
    use DbNumKind::{Financial, Fourth, Fullwidth, Ordinary};
    use DbNumLocale::{Japanese, Korean, SimplifiedChinese, TraditionalChinese};

    let digits = match (locale, kind) {
      (SimplifiedChinese | TraditionalChinese, Ordinary) => "○一二三四五六七八九",
      (SimplifiedChinese, Financial) => "零壹贰叁肆伍陆柒捌玖",
      (TraditionalChinese, Financial) => "零壹貳參肆伍陸柒捌玖",
      (Japanese, Ordinary) => "〇一二三四五六七八九",
      (Japanese, Financial) => "〇壱弐参四伍六七八九",
      (Korean, Ordinary) => "０一二三四五六七八九",
      (Korean, Financial) | (_, Fourth) => return None,
      (_, Fullwidth) => "０１２３４５６７８９",
    };
    let small_units = match (locale, kind) {
      (SimplifiedChinese | TraditionalChinese, Financial) => ['拾', '佰', '仟'],
      (Japanese, Financial) => ['拾', '百', '阡'],
      _ => ['十', '百', '千'],
    };
    let large_units = match (locale, kind) {
      (TraditionalChinese, _) | (Japanese, Financial) => ['萬', '億', '兆'],
      (SimplifiedChinese, _) => ['万', '亿', '兆'],
      _ => ['万', '億', '兆'],
    };
    let mut digit_chars = digits.chars();
    Some(Self {
      digits: std::array::from_fn(|_| digit_chars.next().unwrap()),
      small_units,
      large_units,
      fill_zero_gaps: matches!(locale, SimplifiedChinese | TraditionalChinese),
      omit_unit_one: matches!((locale, kind), (Japanese, Ordinary | Fullwidth)),
    })
  }

  pub(super) fn format_general_magnitude(self, value: f64) -> String {
    let Some((_, exponent)) = scientific_mantissa_and_exponent(value) else {
      return value.to_string();
    };
    let decimals = (14 - exponent).max(0) as usize;
    let decimal = trim_general_fraction(format_fixed_decimal_magnitude(value, decimals));
    let (integer, fraction) = decimal.split_once('.').unwrap_or((&decimal, ""));
    let mut output = String::new();
    self.format_integer(integer.as_bytes(), &mut output);
    if !fraction.is_empty() {
      output.push('.');
      output.extend(fraction.bytes().map(|digit| self.digit(digit)));
    }
    output
  }

  fn format_integer(self, mut digits: &[u8], output: &mut String) {
    if digits == b"0" {
      output.push(self.digits[0]);
      return;
    }
    // Excel's unit table stops at 10^12. When its leading group needs more
    // than four digits, the group uses digits followed by the same unit.
    if digits.len() > 16 {
      let (leading, lower) = digits.split_at(digits.len() - 12);
      output.extend(leading.iter().map(|&digit| self.digit(digit)));
      output.push(self.large_units[2]);
      digits = lower;
    }
    let mut empty_group = false;
    let groups = digits.rchunks(4);
    for (unit, group) in groups.enumerate().rev() {
      let Some(first) = group.iter().position(|&digit| digit != b'0') else {
        empty_group = true;
        continue;
      };
      if self.fill_zero_gaps && !output.is_empty() && (first > 0 || empty_group) {
        output.push(self.digits[0]);
      }
      empty_group = false;
      let mut zero_gap = false;
      for (offset, &digit) in group.iter().enumerate().skip(first) {
        if digit == b'0' {
          zero_gap = true;
          continue;
        }
        if zero_gap && self.fill_zero_gaps {
          output.push(self.digits[0]);
        }
        zero_gap = false;
        let power = group.len() - offset - 1;
        if digit != b'1' || power == 0 || !self.omit_unit_one {
          output.push(self.digit(digit));
        }
        if power > 0 {
          output.push(self.small_units[power - 1]);
        }
      }
      if unit > 0 {
        output.push(self.large_units[unit - 1]);
      }
    }
  }

  fn digit(self, byte: u8) -> char {
    self.digits[usize::from(byte - b'0')]
  }
}
