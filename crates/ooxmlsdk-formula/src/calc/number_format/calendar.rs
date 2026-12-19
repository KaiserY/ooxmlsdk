use icu_calendar::Gregorian;
use icu_calendar::cal::Japanese;
use icu_datetime::input::{Date, DateTime, Time};
use icu_datetime::pattern::{DateTimePattern, FixedCalendarDateTimeNames};
use icu_locale::{Locale, LocaleCanonicalizer};
use writeable::TryWriteable;

use crate::DateSystem;
use crate::calc::datetime::{date_from_serial_with_system, weekday_index_from_serial};

const MONTHS: [&str; 12] = [
  "January",
  "February",
  "March",
  "April",
  "May",
  "June",
  "July",
  "August",
  "September",
  "October",
  "November",
  "December",
];
const WEEKDAYS: [&str; 7] = [
  "Monday",
  "Tuesday",
  "Wednesday",
  "Thursday",
  "Friday",
  "Saturday",
  "Sunday",
];

pub(super) struct CalendarDate {
  year: i32,
  month: u8,
  day: u8,
  weekday: usize,
}

impl CalendarDate {
  pub(super) fn from_serial(serial: i64, date_system: DateSystem) -> Option<Self> {
    let narrow_serial = i32::try_from(serial).ok()?;
    let (year, month, day) = if serial == 0 && date_system == DateSystem::Date1900 {
      // Excel's display calendar has January 0 as well as February 29.
      (1900, 1, 0)
    } else {
      date_from_serial_with_system(narrow_serial, date_system)?
    };
    let weekday = match date_system {
      DateSystem::Date1900 if (0..=60).contains(&serial) => (serial + 5).rem_euclid(7) as usize,
      DateSystem::Date1900 => weekday_index_from_serial(serial),
      DateSystem::Date1904 => weekday_index_from_serial(serial + 1462),
      DateSystem::Date1900Strict | DateSystem::LibreOffice => (serial + 5).rem_euclid(7) as usize,
    };
    Some(Self {
      year,
      month: month as u8,
      day: day as u8,
      weekday,
    })
  }

  pub(super) fn format_field(
    &self,
    symbol: char,
    width: usize,
    locale: Option<&Locale>,
  ) -> Option<String> {
    let Self {
      year,
      month,
      day,
      weekday,
    } = *self;
    Some(match symbol {
      'y' if width <= 2 => format!("{:02}", year.rem_euclid(100)),
      'y' => format!("{year:04}"),
      'e' | 'g' => {
        let localized = locale.and_then(|locale| {
          format_spreadsheet_era_field(symbol, width, locale, self.anchor_date()?)
        });
        localized.unwrap_or_else(|| {
          if symbol == 'e' {
            format!("{year:04}")
          } else {
            String::new()
          }
        })
      }
      'b' if width <= 2 => format!("{:02}", (year + 543).rem_euclid(100)),
      'b' => format!("{:04}", year + 543),
      'm' if width <= 2 => format!("{month:0width$}"),
      'm' => {
        let name = MONTHS[usize::from(month) - 1];
        let localized = locale.and_then(|locale| {
          if width != 3
            && let Some(name) = spreadsheet_wide_month_name(locale, month)
          {
            return Some(name.to_owned());
          }
          let pattern = if width == 3 { "MMM" } else { "MMMM" };
          format_localized_field(pattern, locale, self.anchor_date()?, 0)
        });
        let name = localized.unwrap_or_else(|| {
          if width == 3 {
            name[..3].to_owned()
          } else {
            name.to_owned()
          }
        });
        if width == 5 {
          name.chars().take(1).collect()
        } else {
          name
        }
      }
      'd' if width <= 2 => format!("{day:0width$}"),
      'd' => {
        let name = WEEKDAYS[weekday];
        let localized = locale.and_then(|locale| {
          // The reference Monday also supplies the display weekdays for
          // Excel's fictitious dates when ICU needs a valid Gregorian date.
          let date = Date::try_new_gregorian(2000, 1, 3 + weekday as u8).ok()?;
          let pattern = if width == 3 { "EEE" } else { "EEEE" };
          format_localized_field(pattern, locale, date, 0)
        });
        localized.unwrap_or_else(|| {
          if width == 3 {
            name[..3].to_owned()
          } else {
            name.to_owned()
          }
        })
      }
      _ => return None,
    })
  }

  fn anchor_date(&self) -> Option<Date<Gregorian>> {
    let day = match (self.year, self.month, self.day) {
      (1900, 1, 0) => 1,
      (1900, 2, 29) => 28,
      _ => self.day,
    };
    Date::try_new_gregorian(self.year, self.month, day).ok()
  }
}

pub(super) fn localized_day_period(locale: &Locale, hour: u8, short: bool) -> Option<String> {
  let date = Date::try_new_gregorian(2000, 1, 1).ok()?;
  let mut label = format_localized_field("a", locale, date, hour)?;
  if label.eq_ignore_ascii_case("am") || label.eq_ignore_ascii_case("pm") {
    label.make_ascii_uppercase();
  }
  if short {
    label.truncate(label.chars().next()?.len_utf8());
  }
  Some(label)
}

fn format_localized_field(
  pattern: &str,
  locale: &Locale,
  date: Date<Gregorian>,
  hour: u8,
) -> Option<String> {
  let pattern = DateTimePattern::try_from_pattern_str(pattern).ok()?;
  let mut names = FixedCalendarDateTimeNames::<Gregorian>::try_new(locale.clone().into()).ok()?;
  let formatter = names.include_for_pattern(&pattern).ok()?;
  let datetime = DateTime {
    date,
    time: Time::try_new(hour, 0, 0, 0).ok()?,
  };
  Some(
    formatter
      .format(&datetime)
      .try_write_to_string()
      .ok()?
      .into_owned(),
  )
}

pub fn format_spreadsheet_era_field(
  symbol: char,
  width: usize,
  locale: &Locale,
  date: Date<Gregorian>,
) -> Option<String> {
  if locale.id.language.as_str() != "ja" {
    // MS-OI29500 2.1.713(f) maps e and ee to yyyy outside Japan and Taiwan.
    let taiwanese = locale.id.language.as_str() == "zh"
      && locale
        .id
        .region
        .is_some_and(|region| region.as_str() == "TW");
    return (symbol == 'e' && !taiwanese).then(|| format!("{:04}", date.year().extended_year()));
  }
  let date = date.to_calendar(Japanese::new());
  if symbol == 'e' {
    let year = date.era_year().year;
    if year == 1 && locale.to_string().contains("-x-gannen") {
      return Some("元".to_owned());
    }
    return Some(format!("{year:0width$}", width = width.min(2)));
  }
  let pattern =
    DateTimePattern::try_from_pattern_str(if width == 1 { "GGGGG" } else { "GGGG" }).ok()?;
  let mut names = FixedCalendarDateTimeNames::<Japanese>::try_new(locale.clone().into()).ok()?;
  let formatter = names.include_for_pattern(&pattern).ok()?;
  let datetime = DateTime {
    date,
    time: Time::try_new(0, 0, 0, 0).ok()?,
  };
  let name = formatter
    .format(&datetime)
    .try_write_to_string()
    .ok()?
    .into_owned();
  Some(if width == 2 {
    name.chars().take(1).collect()
  } else {
    name
  })
}

/// Excel's sr-Cyrl-BA output and Windows GetLocaleInfoEx use these month names.
pub fn spreadsheet_wide_month_name(locale: &Locale, month: u8) -> Option<&'static str> {
  if locale.id.language.as_str() != "sr"
    || locale
      .id
      .region
      .is_none_or(|region| region.as_str() != "BA")
    || locale
      .id
      .script
      .is_some_and(|script| script.as_str() != "Cyrl")
  {
    return None;
  }
  match month {
    6 => Some("јуни"),
    7 => Some("јули"),
    _ => None,
  }
}

/// Shared Windows language IDs used by Office run properties and number formats
/// (MS-LCID §2.2). Leave unrecognized IDs to the caller's locale fallback.
pub fn windows_language_tag(lid: u16) -> Option<&'static str> {
  Some(match lid {
    0x0401 => "ar-SA",
    0x0404 => "zh-TW",
    0x0407 => "de-DE",
    0x0408 => "el-GR",
    0x0409 => "en-US",
    0x040c => "fr-FR",
    0x040d => "he-IL",
    0x040e => "hu-HU",
    0x0410 => "it-IT",
    0x0411 => "ja-JP",
    0x0412 => "ko-KR",
    0x0413 => "nl-NL",
    0x0415 => "pl-PL",
    0x0416 => "pt-BR",
    0x0419 => "ru-RU",
    0x041e => "th-TH",
    0x041f => "tr-TR",
    0x0420 => "ur-PK",
    0x0429 => "fa-IR",
    0x0801 => "ar-IQ",
    0x0804 => "zh-CN",
    0x0809 => "en-GB",
    0x080a => "es-MX",
    0x080c => "fr-BE",
    0x0813 => "nl-BE",
    0x0816 => "pt-PT",
    0x0c01 => "ar-EG",
    0x0c04 => "zh-HK",
    0x0c09 => "en-AU",
    0x0c0a => "es-ES",
    0x0c0c => "fr-CA",
    0x1004 => "zh-SG",
    0x100c => "fr-CH",
    0x1404 => "zh-MO",
    0x1c1a => "sr-Cyrl-BA",
    _ => return None,
  })
}

/// Resolve the explicit locale in a legacy hexadecimal LCID or a culture tag.
pub fn spreadsheet_format_locale(culture: &str) -> Option<Locale> {
  let culture = culture.trim();
  let culture = culture.split_once(',').map_or(culture, |(tag, _)| tag);
  let tag = u32::from_str_radix(culture, 16)
    .ok()
    .and_then(|code| windows_language_tag(code as u16))
    .unwrap_or(culture);
  let mut locale = tag.replace('_', "-").parse::<Locale>().ok()?;
  LocaleCanonicalizer::new_extended().canonicalize(&mut locale);
  Some(locale)
}
