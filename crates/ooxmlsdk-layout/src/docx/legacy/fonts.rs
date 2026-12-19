use std::sync::Arc;

use olecfsdk::doc::{DocFile, FontFamilyName};
use ooxmlsdk_fonts::{FontFamilyClass, FontRegistry};

use crate::fonts::font_table_named_face;
use crate::localization::OfficeResourceLocale;

use super::super::font_fallback::{WordFontFallback, charset};
use super::super::{office_default_font_family_for_resource_locale, theme_language_script};
use super::{OfficeLocaleContext, TextStyle};

type FontNames = (Option<Arc<str>>, Option<Arc<str>>);

pub(super) struct FontTable(Vec<FontNames>);

impl FontTable {
  pub fn read_with_default_style(
    file: &DocFile,
    locales: &OfficeLocaleContext,
  ) -> (Self, TextStyle) {
    // Resolve the FFN once. A single font index can occur in every CHPX
    // and can specify the same alternate for several writing systems.
    let mut registry = FontRegistry::new();
    let fonts = file
      .table
      .fonts
      .iter()
      .flat_map(|table| &table.value.fonts)
      .map(|record| {
        font_names(record, |alternate| {
          font_table_named_face(&mut registry, alternate).is_some()
        })
      })
      .collect();
    let fonts = Self(fonts);
    let mut style = super::default_text_style(file, &fonts);
    recover_default_east_asia_font(&mut style, locales, |name| {
      let id = font_table_named_face(&mut registry, name)?;
      Some(
        registry
          .face(&id)?
          .metrics
          .vertical
          .wordprocessingml_cjk_line_metrics,
      )
    });
    (fonts, style)
  }

  pub fn names(&self, index: u16) -> FontNames {
    self.0.get(usize::from(index)).cloned().unwrap_or_default()
  }
}

fn recover_default_east_asia_font(
  style: &mut TextStyle,
  locales: &OfficeLocaleContext,
  is_cjk: impl FnMut(&str) -> Option<bool>,
) {
  let Some(primary) = style.east_asia_font_family.as_deref() else {
    return;
  };
  // Word reopens a Western STSHI East Asian default as the host's minor
  // East Asian theme font. MS-DOC fcOssTheme and lidThemeFE are ignored.
  // An installed face wins over FFN metadata, even when it is Western.
  if locales
    .format_locale()
    .and_then(theme_language_script)
    .as_deref()
    != Some("Hans")
  {
    return;
  }
  if std::iter::once(primary)
    .chain(style.east_asia_fallback_font_family.as_deref())
    .find_map(is_cjk)
    == Some(true)
  {
    return;
  }
  style.east_asia_font_family = Some(office_default_font_family_for_resource_locale(
    OfficeResourceLocale::SimplifiedChinese,
  ));
  style.east_asia_fallback_font_family = None;
}

fn font_names(record: &FontFamilyName, available: impl FnOnce(&str) -> bool) -> FontNames {
  let decode = |units: &[u16]| {
    let name = String::from_utf16_lossy(units);
    (!name.trim().is_empty()).then(|| Arc::<str>::from(name.trim()))
  };
  let primary = decode(record.primary_name());
  let alternate = record.alternate_name().and_then(decode);
  let Some(name) = primary.as_deref() else {
    return (primary, alternate);
  };
  let alternate = alternate.filter(|alt| !alt.eq_ignore_ascii_case(name));

  // Word recognizes these legacy FFN names before the alternate name
  // and symbol signature. Monotype Sorts uses a Unicode face even for
  // a SYMBOL_CHARSET record. Keep an installed primary face first.
  if let Some(face) = legacy_symbol_substitute(name) {
    return (primary, Some(Arc::from(face)));
  }

  // MS-DOC FFN.ff uses the LOGFONT family nibble. Word's Western FFN
  // controls use Calibri for both pitches of Script and Decorative too.
  let fallback = WordFontFallback {
    name,
    family_class: match record.family.family {
      1 => Some(FontFamilyClass::Serif),
      2 => Some(FontFamilyClass::SansSerif),
      3 => Some(FontFamilyClass::Fixed),
      _ => None,
    },
    charset: Some(charset(record.character_set)),
    unicode_range: record.signature.unicode_subsets[0],
    code_page0: Some(record.signature.code_pages[0]),
    code_page1: Some(record.signature.code_pages[1]),
    panose: Some(record.panose.to_bytes()),
  };
  let mapped = fallback
    .japanese_default()
    .or_else(|| fallback.chinese_default())
    .or_else(|| fallback.symbol_default())
    .or_else(|| fallback.rtl_fallback())
    .or_else(|| fallback.latin_fallback())
    .or_else(|| super::super::word_latin_name_substitute(name))
    .filter(|mapped| !name.eq_ignore_ascii_case(mapped));
  // The primary face remains first. An unavailable alternate does not
  // prevent Word from continuing with the FFN's own substitution metadata.
  let alternate = match mapped {
    Some(mapped) if alternate.as_deref().is_none_or(|alt| !available(alt)) => {
      Some(Arc::from(mapped))
    }
    _ => alternate,
  };
  (primary, alternate)
}

fn legacy_symbol_substitute(name: &str) -> Option<&'static str> {
  if name
    .get(.."Monotype Sorts".len())
    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Monotype Sorts"))
  {
    Some("Segoe UI Symbol")
  } else if name.eq_ignore_ascii_case("Zapf Dingbats") {
    Some("Wingdings")
  } else {
    None
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use olecfsdk::doc::{FontFamilyIdentifier, FontSignature, Panose};

  #[test]
  fn explicit_zero_and_one_half_point_sizes_keep_script_slots_independent() {
    let fonts = FontTable(Vec::new());
    for size in [0, 1, 2, 13] {
      let props =
        super::super::GrpPrl::from_bytes(&[0x43, 0x4a, size, 0, 0x61, 0x4a, 13 - size, 0]).unwrap();
      let mut style = TextStyle::default();
      super::super::apply_character_base_properties(&fonts, &mut style, &props);
      assert_eq!(style.font_size_pt, f32::from(size.max(1)) / 2.0);
      assert_eq!(
        style.complex_font_size_pt,
        Some(f32::from((13 - size).max(1)) / 2.0)
      );
    }
  }

  #[test]
  fn east_asia_default_recovery_uses_the_first_available_face_and_host_script() {
    for (host, primary, alternate, expected) in [
      ("zh-CN", "Calibri", Some("SimSun"), "DengXian"),
      ("zh-CN", "Missing", Some("Calibri"), "DengXian"),
      ("zh-CN", "Missing", None, "DengXian"),
      ("zh-CN", "Missing", Some("SimSun"), "Missing"),
      ("zh-CN", "SimSun", Some("Calibri"), "SimSun"),
      ("en-US", "Calibri", Some("SimSun"), "Calibri"),
    ] {
      let locales = OfficeLocaleContext::new(Some("fr-FR"), Some(host), Some("en-US"));
      let mut style = TextStyle {
        east_asia_font_family: Some(Arc::from(primary)),
        east_asia_fallback_font_family: alternate.map(Arc::from),
        ..Default::default()
      };
      recover_default_east_asia_font(&mut style, &locales, |face| match face {
        "Calibri" => Some(false),
        "SimSun" => Some(true),
        _ => None,
      });
      assert_eq!(style.east_asia_font_family.as_deref(), Some(expected));
      assert_eq!(
        style.east_asia_fallback_font_family.as_deref(),
        alternate.filter(|_| expected == primary)
      );
    }
  }

  #[test]
  fn legacy_symbol_names_precede_alternates_and_panose() {
    let ffn = |name: &str| FontFamilyName {
      family: FontFamilyIdentifier {
        pitch: 2,
        true_type: true,
        unused1: false,
        family: 0,
        unused2: false,
      },
      weight: 400,
      character_set: 2,
      alternate_name_index: (name.len() + 1) as u8,
      panose: Panose::from_bytes([1, 1, 6, 1, 1, 1, 1, 1, 1, 1]),
      signature: FontSignature {
        unicode_subsets: [0, 0x1000_0000, 0, 0],
        code_pages: [0x8000_0000, 0],
      },
      name_units: format!("{name}\0Arial\0").encode_utf16().collect(),
      trailing_name_nulls: 0,
    };
    for (name, available, expected) in [
      ("Monotype Sorts", true, "Segoe UI Symbol"),
      ("MONOTYPE SORTS ABC", false, "Segoe UI Symbol"),
      ("Monotype", true, "Arial"),
      ("Monotype", false, "MT Extra"),
      ("Zapf Dingbats", false, "Wingdings"),
    ] {
      let (primary, alternate) = font_names(&ffn(name), |_| available);
      assert_eq!(primary.as_deref(), Some(name));
      assert_eq!(alternate.as_deref(), Some(expected), "{name}");
    }
  }
}
