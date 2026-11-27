//! Word theme-language recovery for Windows regional formats.

use icu_locale::subtags::Language;
use std::borrow::Cow;
use std::sync::Arc;

pub(super) fn resolve(language: &str, format_locale: Option<&str>) -> Option<Arc<str>> {
  // An explicit empty or private slot is distinct from an unrecognized
  // language. Preserve it for the Word theme consumer.
  if language.is_empty()
    || language
      .get(..2)
      .is_some_and(|p| p.eq_ignore_ascii_case("x-"))
  {
    return Some(Arc::from(language));
  }
  let trimmed = language.trim();
  let (primary, tail) =
    trimmed.split_at(trimmed.find(['-', '_', '.', '@']).unwrap_or(trimmed.len()));
  let primary = primary.parse::<Language>().ok()?;
  let fixed = fixed_suffixes(primary.as_str())?;
  // Word saves an unrecognized primary (e.g. yue-FR or xx-YY) the same
  // way as a missing setting for that slot. A recognized language with an
  // unassigned region instead recovers the configured regional format.
  let regional = || Some(Arc::from(format_locale.unwrap_or(language)));
  if trimmed != language || matches!(tail.as_bytes().first(), Some(b'.' | b'@')) || tail.len() == 1
  {
    return regional();
  }
  let suffix = tail.get(1..).unwrap_or_default();
  let suffix = if suffix.contains('_') {
    Cow::Owned(suffix.replace('_', "-"))
  } else {
    Cow::Borrowed(suffix)
  };
  if let Some(alias) = fixed_script_alias(primary.as_str(), &suffix) {
    return Some(Arc::from(alias));
  }
  let is_fixed = |suffix: &str| fixed.iter().any(|s| s.eq_ignore_ascii_case(suffix));
  if is_fixed(&suffix) {
    return Some(Arc::from(language));
  }
  // en-Latn-CA and zh-Hant-TW round-trip through Word as en-CA and zh-TW.
  // An explicit non-default script or additional variant stays custom.
  let (script, region) = suffix.split_once('-').unwrap_or((&suffix, ""));
  if script.len() == 4 && script.bytes().all(|byte| byte.is_ascii_alphabetic()) && is_fixed(region)
  {
    let base = if region.is_empty() {
      Cow::Borrowed(primary.as_str())
    } else {
      Cow::Owned(format!("{primary}-{region}"))
    };
    if super::theme_language_script(&base)
      .is_some_and(|expected| expected.eq_ignore_ascii_case(script))
    {
      return Some(Arc::from(language));
    }
  }
  regional()
}

fn fixed_script_alias(primary: &str, suffix: &str) -> Option<&'static str> {
  match (primary, suffix) {
    // MS-LCID explicitly assigns these neutral names the Latin script.
    // ICU's likely script for an unqualified name can differ.
    ("iu", "") => Some("iu-Latn"),
    ("sr", "") => Some("sr-Latn"),
    ("tzm", "") => Some("tzm-Latn"),
    ("zh", s) if s.eq_ignore_ascii_case("chs") => Some("zh-Hans"),
    ("zh", s) if s.eq_ignore_ascii_case("cht") => Some("zh-Hant"),
    _ => None,
  }
}

// MS-LCID Appendix A gives the recognized languages and their permanent
// locale identifiers. Store only the fixed suffixes of each language; every
// other regional combination of a recognized language can share 0x1000.
// An empty suffix is a fixed neutral language. An empty slice is a language
// whose named locales all use the regional format. Section 2.2 adds sorts.
// https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-lcid/a9eac961-e77d-41a6-90a5-ce1a8b0cdb9c
// https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-lcid/926e694f-1797-4418-a922-343d1c5e91a6
fn fixed_suffixes(primary: &str) -> Option<&'static [&'static str]> {
  Some(match primary {
    "aa" | "agq" | "ak" | "asa" | "ast" | "bas" | "bem" | "bez" | "bgc" | "bho" | "bm" | "brx"
    | "byn" | "ccp" | "ceb" | "cgg" | "cv" | "dav" | "dje" | "dua" | "dyo" | "ebu" | "ee"
    | "eo" | "ewo" | "fur" | "guz" | "gv" | "ia" | "jgo" | "jmc" | "jv" | "kab" | "kam" | "kde"
    | "kea" | "kgp" | "khq" | "ki" | "kkj" | "kln" | "ksb" | "ksf" | "ksh" | "kw" | "lag"
    | "lg" | "lkt" | "ln" | "lu" | "luo" | "luy" | "mas" | "mer" | "mfe" | "mg" | "mgh" | "mgo"
    | "mua" | "naq" | "nd" | "nds" | "nmg" | "nnh" | "nqo" | "nr" | "nus" | "nyn" | "os"
    | "raj" | "rn" | "rof" | "rwk" | "saq" | "sbp" | "sc" | "seh" | "ses" | "sg" | "shi" | "sn"
    | "ss" | "ssy" | "swc" | "teo" | "tig" | "to" | "twq" | "und" | "vai" | "vo" | "vun"
    | "wae" | "wal" | "xog" | "yav" | "yrl" | "zgh" | "zxx" => &[],
    "af" | "nso" | "st" | "ts" | "ve" | "xh" | "zu" => &["", "za"],
    "am" | "om" => &["", "et"],
    "ar" => &[
      "", "ae", "bh", "dz", "eg", "iq", "jo", "kw", "lb", "ly", "ma", "om", "qa", "sa", "sy", "tn",
      "ye",
    ],
    "arn" => &["", "cl"],
    "as" | "gu" | "hi" | "kn" | "kok" | "ml" | "mr" | "or" | "sa" | "te" => &["", "in"],
    "az" => &["", "cyrl", "cyrl-az", "latn", "latn-az"],
    "ba" | "sah" | "tt" => &["", "ru"],
    "be" => &["", "by"],
    "bg" => &["", "bg"],
    "bn" => &["", "bd", "in"],
    "bo" | "ii" | "ug" => &["", "cn"],
    "br" | "co" | "gsw" | "oc" => &["", "fr"],
    "bs" => &["", "cyrl", "cyrl-ba", "latn", "latn-ba"],
    "ca" => &["", "es", "es-valencia"],
    "ce" | "cu" | "iw" | "lrc" | "mzn" | "no" | "prg" => &[""],
    "chr" => &["", "cher", "cher-us"],
    "cs" => &["", "cz"],
    "cy" | "gd" => &["", "gb"],
    "da" => &["", "dk"],
    "de" => &["", "at", "ch", "de", "de-phoneb", "li", "lu"],
    "dsb" | "hsb" => &["", "de"],
    "dv" => &["", "mv"],
    "dz" => &["bt"],
    "el" => &["", "gr"],
    "en" => &[
      "", "029", "ae", "au", "bz", "ca", "gb", "hk", "ie", "in", "jm", "my", "nz", "ph", "sg",
      "tt", "us", "za", "zw",
    ],
    "es" => &[
      "",
      "419",
      "ar",
      "bo",
      "cl",
      "co",
      "cr",
      "cu",
      "do",
      "ec",
      "es",
      "es-tradnl",
      "gt",
      "hn",
      "mx",
      "ni",
      "pa",
      "pe",
      "pr",
      "py",
      "sv",
      "us",
      "uy",
      "ve",
    ],
    "et" => &["", "ee"],
    "eu" | "gl" => &["", "es"],
    "fa" => &["", "ir"],
    "ff" => &["", "latn", "latn-ng", "latn-sn", "ng"],
    "fi" | "smn" | "sms" => &["", "fi"],
    "fil" => &["", "ph"],
    "fo" => &["", "fo"],
    "fr" => &[
      "", "029", "be", "ca", "cd", "ch", "ci", "cm", "fr", "ht", "lu", "ma", "mc", "ml", "re", "sn",
    ],
    "fy" => &["", "nl"],
    "ga" => &["", "ie"],
    "gn" => &["", "py"],
    "ha" => &["", "latn", "latn-ng"],
    "haw" => &["", "us"],
    "he" => &["", "il"],
    "hr" => &["", "ba", "hr"],
    "hu" => &["", "hu", "hu-tchncl"],
    "hy" => &["", "am"],
    "id" => &["", "id"],
    "ig" | "yo" => &["", "ng"],
    "is" => &["", "is"],
    "it" => &["", "ch", "it"],
    "iu" => &["", "cans", "cans-ca", "latn", "latn-ca"],
    "ja" => &["", "jp", "jp-radstr"],
    "ka" => &["", "ge", "ge-modern"],
    "kk" => &["", "kz"],
    "kl" => &["", "gl"],
    "km" => &["", "kh"],
    "ko" => &["", "kr"],
    "kr" => &["", "latn-ng"],
    "ks" => &["", "arab", "deva-in"],
    "ku" => &["", "arab", "arab-iq"],
    "ky" => &["", "kg"],
    "la" => &["", "va"],
    "lb" => &["", "lu"],
    "lo" => &["", "la"],
    "lt" => &["", "lt"],
    "lv" => &["", "lv"],
    "mi" => &["", "nz"],
    "mk" => &["", "mk"],
    "mn" => &["", "cyrl", "mn", "mong", "mong-cn", "mong-mn"],
    "moh" => &["", "ca"],
    "ms" => &["", "bn", "my"],
    "mt" => &["", "mt"],
    "my" => &["", "mm"],
    "nb" | "nn" => &["", "no"],
    "ne" => &["", "in", "np"],
    "nl" => &["", "be", "nl"],
    "pa" => &["", "arab", "arab-pk", "in"],
    "pl" => &["", "pl"],
    "prs" | "ps" => &["", "af"],
    "pt" => &["", "br", "pt"],
    "qps" => &["", "ploc", "ploca", "plocm"],
    "quc" => &["", "latn-gt"],
    "quz" => &["", "bo", "ec", "pe"],
    "rm" => &["", "ch"],
    "ro" => &["", "md", "ro"],
    "ru" => &["", "md", "ru"],
    "rw" => &["", "rw"],
    "sd" => &["", "arab", "arab-pk"],
    "se" => &["", "fi", "no", "se"],
    "si" => &["", "lk"],
    "sk" => &["", "sk"],
    "sl" => &["", "si"],
    "sma" | "smj" => &["", "no", "se"],
    "so" => &["", "so"],
    "sq" => &["", "al"],
    "sr" => &[
      "", "cyrl", "cyrl-ba", "cyrl-cs", "cyrl-me", "cyrl-rs", "latn", "latn-ba", "latn-cs",
      "latn-me", "latn-rs",
    ],
    "sv" => &["", "fi", "se"],
    "sw" => &["", "ke"],
    "syr" => &["", "sy"],
    "ta" => &["", "in", "lk"],
    "tg" => &["", "cyrl", "cyrl-tj"],
    "th" => &["", "th"],
    "ti" => &["", "er", "et"],
    "tk" => &["", "tm"],
    "tn" => &["", "bw", "za"],
    "tr" => &["", "tr"],
    "tzm" => &["", "arab-ma", "latn", "latn-dz"],
    "uk" => &["", "ua"],
    "ur" => &["", "in", "pk"],
    "uz" => &["", "cyrl", "cyrl-uz", "latn", "latn-uz"],
    "vi" => &["", "vn"],
    "wo" => &["", "sn"],
    "yi" => &["", "001"],
    "zh" => &[
      "",
      "cn",
      "cn-stroke",
      "hans",
      "hant",
      "hk",
      "mo",
      "mo-stroke",
      "sg",
      "sg-stroke",
      "tw",
      "tw-pronun",
    ],
    _ => return None,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn custom_theme_languages_follow_regional_format() {
    for language in [
      "en-NL",
      "EN-nl",
      "en-150",
      "af-NA",
      "nl-SR",
      "en-FR",
      "EN-jp",
      "fr-DE",
      "ja-US",
      "en-Latn-FR",
      "en-US-u-nu-thai",
      "en.fr",
      "EN-",
    ] {
      for format in ["zh-CN", "zh-TW", "ja-JP", "en-US"] {
        assert_eq!(resolve(language, Some(format)).as_deref(), Some(format));
      }
      assert_eq!(resolve(language, None).as_deref(), Some(language));
    }
  }

  #[test]
  fn fixed_and_empty_theme_languages_preserve_their_slots() {
    for language in [
      "en-US",
      "en-Latn-CA",
      "de-DE_phoneb",
      "es-419",
      "nl-NL",
      "zh-SG",
      "zh-Hant-TW",
      "ja-JP",
      "ar-SA",
      "en",
      "",
    ] {
      assert_eq!(resolve(language, Some("zh-CN")).as_deref(), Some(language));
    }
  }

  #[test]
  fn unknown_languages_leave_the_theme_slot_unset() {
    for language in ["xx-YY", "yue-FR", "qaa-FR"] {
      assert_eq!(resolve(language, Some("zh-CN")), None);
    }
    assert_eq!(resolve("iu", Some("zh-CN")).as_deref(), Some("iu-Latn"));
  }
}
