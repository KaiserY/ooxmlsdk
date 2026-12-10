use super::dbnum::{DbNum, DbNumKind, DbNumLocale};
use super::{
  NumberFormatAtom, format_color_marker, format_currency_literal, format_general_number,
  number_format_atoms, number_format_marker, parse_condition_marker, spreadsheet_format_locale,
};
use NumberFormatAtom::{Fill, Literal, Reserve, Syntax};

#[derive(Clone, Copy)]
pub(super) struct GeneralFormatLocale {
  keyword: &'static str,
  decimal: char,
  dbnum_locale: Option<DbNumLocale>,
}

impl GeneralFormatLocale {
  pub(super) fn from_locale(locale: Option<&str>) -> Self {
    let locale = locale.and_then(spreadsheet_format_locale);
    let language = locale.as_ref().map(|locale| locale.id.language.as_str());
    // Excel Application.International reports these number-format names
    // and decimal separators. They belong to the regional format locale.
    let (keyword, decimal) = match language {
      Some("zh") => ("g/通用格式", '.'),
      Some("ja") => ("g/標準", '.'),
      Some("ko") => ("g/표준", '.'),
      Some("de" | "fr" | "it") => ("standard", ','),
      Some("es") => ("estándar", ','),
      Some("pt") => ("geral", ','),
      Some("ru") => ("основной", ','),
      _ => ("general", '.'),
    };
    Self {
      keyword,
      decimal,
      dbnum_locale: locale.as_ref().and_then(DbNumLocale::from_locale),
    }
  }

  pub(super) fn format(self, value: f64) -> String {
    let text = format_general_number(value);
    if self.decimal == '.' {
      text
    } else {
      text.replace('.', &self.decimal.to_string())
    }
  }
}

pub(super) enum SimpleFormulaNumberFormat {
  Literal(String),
  General {
    prefix: String,
    suffix: String,
    dbnum: Option<DbNum>,
  },
}

/// Apply a DBNum modifier to the General field of a persisted worksheet format.
pub fn format_dbnum_general(value: f64, section: &str, locale: Option<&str>) -> Option<String> {
  if !section.split('[').skip(1).any(|opening| {
    opening
      .get(..5)
      .is_some_and(|name| name.eq_ignore_ascii_case("DBNum"))
  }) {
    return None;
  }
  let atoms = number_format_atoms(section)?;
  if !atoms.iter().enumerate().any(|(index, atom)| {
    *atom == Syntax('[')
      && number_format_marker(&atoms[index + 1..])
        .is_some_and(|(marker, _)| DbNumKind::parse(&marker).is_some())
  }) {
    return None;
  }
  let locale = GeneralFormatLocale {
    keyword: "general",
    ..GeneralFormatLocale::from_locale(locale)
  };
  let general = SimpleFormulaNumberFormat::parse(&atoms, locale, None).ok()??;
  general.is_general().then(|| general.render(value, locale))
}

impl SimpleFormulaNumberFormat {
  pub(super) fn parse(
    mut atoms: &[NumberFormatAtom],
    locale: GeneralFormatLocale,
    ui_language: Option<&str>,
  ) -> Result<Option<Self>, ()> {
    let mut text = String::new();
    let mut general_position = None;
    let mut other_field = false;
    let mut invalid_marker = false;
    let mut dbnum_kind = None;
    let mut explicit_culture = None;
    while let Some((&atom, rest)) = atoms.split_first() {
      if atom == Syntax('[') {
        let Some((marker, suffix)) = number_format_marker(rest) else {
          return if general_position.is_some() {
            Err(())
          } else {
            Ok(None)
          };
        };
        if let Some(kind) = DbNumKind::parse(&marker) {
          dbnum_kind = Some(kind);
        } else if let Some(currency) = format_currency_literal(&marker) {
          text.push_str(currency);
          if let Some((_, culture)) = marker.split_once('-') {
            explicit_culture = Some(culture.to_owned());
          }
        } else if !format_color_marker(&marker, ui_language)
          && parse_condition_marker(&marker).is_none()
        {
          if format_color_marker(&marker, None) {
            return Err(());
          }
          invalid_marker = true;
        }
        atoms = suffix;
        continue;
      }

      if let Some(width) = keyword_width(atoms, locale.keyword) {
        if general_position.replace(text.len()).is_some() {
          return Err(());
        }
        atoms = &atoms[width..];
        continue;
      }
      // Unquoted Western General names are invalid format words in other
      // regions. Other script and calendar tokens retain their usual syntax.
      if ["general", "standard", "général", "estándar", "geral"]
        .into_iter()
        .any(|keyword| keyword_width(atoms, keyword).is_some())
      {
        return Err(());
      }
      match atom {
        Literal(ch) => text.push(ch),
        Syntax(ch)
          if !ch.is_ascii_alphabetic() && !matches!(ch, '0' | '#' | '?' | '@' | '!' | ']') =>
        {
          text.push(ch)
        }
        Syntax(_) => other_field = true,
        Reserve(_) => text.push(' '),
        Fill(_) => {}
      }
      atoms = rest;
    }

    if let Some(position) = general_position {
      if other_field || invalid_marker {
        return Err(());
      }
      let suffix = text.split_off(position);
      let dbnum = dbnum_kind.and_then(|kind| {
        let native_locale = explicit_culture
          .as_deref()
          .and_then(spreadsheet_format_locale)
          .as_ref()
          .map_or(locale.dbnum_locale, DbNumLocale::from_locale)?;
        DbNum::new(kind, native_locale)
      });
      Ok(Some(Self::General {
        prefix: text,
        suffix,
        dbnum,
      }))
    } else if other_field || invalid_marker || dbnum_kind.is_some() {
      Ok(None)
    } else {
      Ok(Some(Self::Literal(text)))
    }
  }

  pub(super) fn is_general(&self) -> bool {
    matches!(self, Self::General { .. })
  }

  pub(super) fn render(&self, value: f64, locale: GeneralFormatLocale) -> String {
    let mut result = String::new();
    if value < 0.0 {
      result.push('-');
    }
    match self {
      Self::Literal(text) => result.push_str(text),
      Self::General {
        prefix,
        suffix,
        dbnum,
      } => {
        result.push_str(prefix);
        let magnitude = value.abs();
        let text = if let Some(dbnum) = dbnum {
          dbnum.format_general_magnitude(magnitude)
        } else {
          locale.format(magnitude)
        };
        result.push_str(&text);
        result.push_str(suffix);
      }
    }
    result
  }
}

fn keyword_width(atoms: &[NumberFormatAtom], keyword: &str) -> Option<usize> {
  let mut width = 0;
  for letter in keyword.chars() {
    if !matches!(atoms.get(width), Some(Syntax(ch)) if
      ch.eq_ignore_ascii_case(&letter)
        || (!letter.is_ascii() && ch.to_lowercase().eq(letter.to_lowercase())))
    {
      return None;
    }
    width += 1;
  }
  // A suffix such as a zero field remains part of the picture and gets
  // validated separately. Don't recognize a name inside a longer word.
  (!matches!(atoms.get(width), Some(Syntax(ch)) if ch.is_alphabetic())).then_some(width)
}
