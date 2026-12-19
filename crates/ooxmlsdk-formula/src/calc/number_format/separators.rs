/// Decimal and grouping glyphs from the configured regional format.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NumberSeparators {
  pub decimal: char,
  pub grouping: char,
}

impl Default for NumberSeparators {
  fn default() -> Self {
    Self {
      decimal: '.',
      grouping: ',',
    }
  }
}

impl NumberSeparators {
  pub fn for_locale(locale: Option<icu_locale::Locale>) -> Self {
    use icu_decimal::{DecimalFormatter, input::Decimal, parts};
    use std::fmt;
    use writeable::{Part, PartsWrite, Writeable};

    // Consume ICU's annotated symbols, independently of its digit shapes,
    // signs and grouping sizes.
    struct Symbols {
      value: NumberSeparators,
      part: Option<Part>,
    }
    impl fmt::Write for Symbols {
      fn write_str(&mut self, text: &str) -> fmt::Result {
        if let Some(character) = text.chars().next() {
          match self.part {
            Some(parts::DECIMAL) => self.value.decimal = character,
            Some(parts::GROUP) => self.value.grouping = character,
            _ => {}
          }
        }
        Ok(())
      }
    }
    impl PartsWrite for Symbols {
      type SubPartsWrite = Self;

      fn with_part(
        &mut self,
        part: Part,
        mut write: impl FnMut(&mut Self) -> fmt::Result,
      ) -> fmt::Result {
        let previous = self.part.replace(part);
        let result = write(self);
        self.part = previous;
        result
      }
    }

    let Some(locale) = locale else {
      return Self::default();
    };
    let Ok(formatter) = DecimalFormatter::try_new(locale.into(), Default::default()) else {
      return Self::default();
    };
    let mut number = Decimal::from(1234567);
    number.multiply_pow10(-1);
    let mut symbols = Symbols {
      value: Self::default(),
      part: None,
    };
    let _ = formatter.format(&number).write_to_parts(&mut symbols);
    symbols.value
  }

  pub(crate) fn format(self, prefix: &str, magnitude: &str, group: bool) -> String {
    let (integer, fraction) = magnitude.split_once('.').unwrap_or((magnitude, ""));
    let mut result = String::from(prefix);
    for (index, digit) in integer.char_indices() {
      if group && index != 0 && (integer.len() - index).is_multiple_of(3) {
        result.push(self.grouping);
      }
      result.push(digit);
    }
    if !fraction.is_empty() {
      result.push(self.decimal);
      result.push_str(fraction);
    }
    result
  }
}
