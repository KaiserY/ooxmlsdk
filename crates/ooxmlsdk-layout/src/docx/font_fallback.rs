use ooxmlsdk_fonts::{FontCharset, FontFamilyClass};

use super::{w, word_latin_name_substitute};

pub(super) fn charset(value: u8) -> FontCharset {
  match value {
    0x00 => FontCharset::Ansi,
    0x02 => FontCharset::Symbol,
    0x80 => FontCharset::ShiftJis,
    0x81 => FontCharset::Hangul,
    0x86 => FontCharset::Gb2312,
    0x88 => FontCharset::ChineseBig5,
    0xA1 => FontCharset::Greek,
    0xA2 => FontCharset::Turkish,
    0xA3 => FontCharset::Vietnamese,
    0xB1 => FontCharset::Hebrew,
    0xB2 => FontCharset::Arabic,
    0xBA => FontCharset::Baltic,
    0xCC => FontCharset::Russian,
    0xDE => FontCharset::Thai,
    0xEE => FontCharset::EastEurope,
    0xFF => FontCharset::Oem,
    value => FontCharset::Other(value),
  }
}

/// Word consults the same face metadata for FFN and fontTable entries.
/// A missing signature advertises no bits. Malformed words remain unknown.
pub(super) struct WordFontFallback<'a> {
  pub name: &'a str,
  pub family_class: Option<FontFamilyClass>,
  pub charset: Option<FontCharset>,
  pub unicode_range: u32,
  pub code_page0: Option<u32>,
  pub code_page1: Option<u32>,
  pub panose: Option<[u8; 10]>,
}

fn panose_bytes(font: &w::Font) -> Option<[u8; 10]> {
  let Some(panose) = font.panose1_number.as_ref() else {
    return Some([0; 10]);
  };
  if panose.val.len() != 20 {
    return None;
  }
  let mut digits = [0; 10];
  for (index, digit) in digits.iter_mut().enumerate() {
    *digit = u8::from_str_radix(panose.val.get(index * 2..index * 2 + 2)?, 16).ok()?;
  }
  Some(digits)
}

impl<'a> WordFontFallback<'a> {
  pub(super) fn from_table(font: &'a w::Font, charset: Option<FontCharset>) -> Self {
    let family_class = font
      .font_family
      .as_ref()
      .and_then(|family| match family.val {
        w::FontFamilyValues::Roman => Some(FontFamilyClass::Serif),
        w::FontFamilyValues::Swiss => Some(FontFamilyClass::SansSerif),
        w::FontFamilyValues::Modern => Some(FontFamilyClass::Fixed),
        w::FontFamilyValues::Decorative => Some(FontFamilyClass::Decorative),
        w::FontFamilyValues::Script => Some(FontFamilyClass::BrushScript),
        w::FontFamilyValues::Auto => None,
      });
    let signature = font.font_signature.as_ref();
    Self {
      name: font.name.trim(),
      family_class,
      charset,
      unicode_range: signature
        .and_then(|sig| u32::from_str_radix(&sig.unicode_signature0, 16).ok())
        .unwrap_or(0),
      code_page0: signature.map_or(Some(0), |sig| {
        u32::from_str_radix(&sig.code_page_signature0, 16).ok()
      }),
      code_page1: signature.map_or(Some(0), |sig| {
        u32::from_str_radix(&sig.code_page_signature1, 16).ok()
      }),
      panose: panose_bytes(font),
    }
  }

  fn is_roman(&self) -> bool {
    self.family_class == Some(FontFamilyClass::Serif)
  }

  pub(super) fn japanese_default(&self) -> Option<&'static str> {
    // Word has a separate name/class-dependent mapper for this legacy face,
    // including its auto family. Native controls distinguish it from arbitrary
    // missing Japanese names; retain the preceding legacy mapper's ownership.
    if self.name.eq_ignore_ascii_case("Arial Unicode MS") {
      return None;
    }
    // ECMA-376 §17.8.2 supplies substitution metadata, not a fixed algorithm.
    // Native Word PDF/font-table controls select Yu Gothic for a missing
    // Shift-JIS face, independently of family, PANOSE, pitch and outline kind.
    // An explicit East Asian charset wins over a contradictory signature.
    // ANSI/default records instead use Japanese-only CJK code-page coverage;
    // mixed Chinese/Japanese and symbol repertoires have different owners.
    let japanese = match self.charset {
      Some(FontCharset::ShiftJis) => true,
      None | Some(FontCharset::Ansi | FontCharset::Other(1)) => {
        let code_pages = self.code_page0?;
        code_pages & 0x20000 != 0 && code_pages & !0x201ff == 0 && self.code_page1 == Some(0)
      }
      _ => false,
    };
    // Installed/embedded primary names and authored alternates still precede
    // this missing-face fallback. Compute it once when importing the font table.
    japanese.then_some("Yu Gothic")
  }

  pub(super) fn chinese_default(&self) -> Option<&'static str> {
    // The existing Arial Unicode MS alias/legacy mapper precedes generic
    // missing-family metadata. Native alias opposites retain Arial/SimSun,
    // while a genuinely missing name with this signature uses the CJK default.
    if self.name.eq_ignore_ascii_case("Arial Unicode MS") {
      return None;
    }
    // Word recognizes the DFKai family prefix and the localized DFKai-SB
    // name before applying the Big5 family-class defaults. This is specific
    // to the requested face. A missing alternate with that name is ignored.
    if self.charset == Some(FontCharset::ChineseBig5) {
      let starts_with = |prefix: &str| {
        self
          .name
          .get(..prefix.len())
          .is_some_and(|name| name.eq_ignore_ascii_case(prefix))
      };
      if self.name == "標楷體" || starts_with("DFKai") {
        return Some("Microsoft YaHei");
      }
      // KaiTi requires a hyphen before the suffix. KaiTiTest continues
      // through the ordinary Big5 family mapping.
      if starts_with("KaiTi-") {
        return Some("KaiTi");
      }
    }
    // Native Word's missing-face controls distinguish an explicit Chinese
    // charset from ANSI/default records classified by their code-page words.
    // GB2312 has priority in a mixed Chinese/Japanese/Big5 signature. PANOSE,
    // pitch and outline flags retain the same family-dependent defaults.
    let simplified = match self.charset {
      Some(FontCharset::Gb2312) => true,
      Some(FontCharset::ChineseBig5) => false,
      None | Some(FontCharset::Ansi | FontCharset::Other(1)) => {
        let code_pages = self.code_page0?;
        if code_pages & 0x40000 != 0 {
          true
        } else if code_pages & 0x100000 != 0 {
          false
        } else {
          return None;
        }
      }
      _ => return None,
    };
    // Word also realizes missing Script and Decorative faces using the
    // non-Roman Chinese default. An available alternate takes precedence.
    Some(match (simplified, self.is_roman()) {
      (true, true) => "SimSun",
      (false, true) => "PMingLiU",
      (true, false) => "Microsoft YaHei",
      (false, false) => "Microsoft JhengHei",
    })
  }

  pub(super) fn symbol_default(&self) -> Option<&'static str> {
    // MS-DOC FFN and ECMA-376 §17.8.2 use the same code-page bits. Word
    // consults PANOSE only for a symbol-only signature. Charset 02 alone
    // and mixed code-page signatures do not select this mapping.
    if !matches!(
      self.charset,
      None | Some(FontCharset::Ansi | FontCharset::Other(1) | FontCharset::Symbol)
    ) || self.code_page0 != Some(0x8000_0000)
      || self.code_page1 != Some(0)
    {
      return None;
    }
    let digits = self.panose?;
    match digits[0] {
      0 if digits == [0; 10] => Some("Wingdings"),
      0..=4 => Some("MT Extra"),
      5 => Some("Symbol"),
      _ => None,
    }
  }

  fn allows_latin_fallback(&self) -> bool {
    if !matches!(
      self.charset,
      None | Some(FontCharset::Ansi | FontCharset::Other(1))
    ) {
      return false;
    }
    // Keep this Word mapping separate from the general GDI font mapper and
    // higher-priority RTL/symbol branches. Native missing-face controls choose
    // Office's Latin defaults for Windows code pages 0..8, including a broad
    // WGL repertoire, zero coverage and absent signatures. CJK/symbol coverage
    // and other code-page words retain their independent realization.
    self
      .code_page0
      .is_some_and(|bits| bits & !0x1ff == 0 && (bits & 0x60 == 0 || bits & 0x1f == 0x1f))
      && self.code_page1 == Some(0)
  }

  fn range_or_name(&self) -> Option<&'static str> {
    // OpenType OS/2 ulUnicodeRange1 bits 15 and 16 identify Devanagari
    // and Bengali. Word uses this declaration even for a Latin glyph in a
    // missing face. Mixed-range and family controls establish the order.
    let ranges = self.unicode_range;
    if ranges & (1 << 15) != 0 && !self.is_roman() {
      return Some("Mangal");
    }
    if ranges & ((1 << 15) | (1 << 16)) != 0 {
      return Some("Nirmala UI");
    }
    word_latin_name_substitute(self.name)
  }

  pub(super) fn latin_fallback(&self) -> Option<&'static str> {
    if !self.allows_latin_fallback() {
      return None;
    }
    if let Some(mapped) = self.range_or_name() {
      return Some(mapped);
    }
    // ECMA-376 §17.8.2 describes font-table substitution metadata. Word's
    // native family controls select Calibri or Roman Cambria regardless of
    // PANOSE, pitch, outline flags or document theme. Installed names and
    // authored altName still precede this missing-face fallback.
    match self.family_class {
      None | Some(FontFamilyClass::SansSerif | FontFamilyClass::Fixed) => Some("Calibri"),
      Some(FontFamilyClass::Serif) => Some("Cambria"),
      _ => None,
    }
  }

  pub(super) fn rtl_fallback(&self) -> Option<&'static str> {
    // Word's missing-face mapping uses the font table, independently of the
    // script being shaped. Explicit Arabic/Hebrew charsets select the RTL
    // defaults even with a broad signature. ANSI/default records can instead
    // identify an RTL face through csb0 (OpenType OS/2 code-page bits 5/6).
    // Native Word controls distinguish this from usb0's Unicode coverage and
    // from PANOSE: neither an Arabic Unicode bit alone nor a serif PANOSE
    // selects this branch. Do not change the global Arabic glyph fallback.
    let rtl = match self.charset {
      Some(FontCharset::Arabic | FontCharset::Hebrew) => true,
      None | Some(FontCharset::Ansi | FontCharset::Other(1)) => {
        let code_pages = self.code_page0?;
        // WGL4 covers Windows-1252, 1250, 1251, 1253 and 1254 (bits 0..4).
        // Word treats that complete repertoire as a general-purpose face,
        // even when Arabic/Hebrew is also advertised. The all-WGL4 and
        // missing-Turkish controls distinguish that boundary. Other script
        // and symbol code pages retain the ordinary matching path.
        code_pages & 0x60 != 0 && code_pages & 0x1f != 0x1f && code_pages & !0x1ff == 0
      }
      _ => false,
    };
    if !rtl {
      return None;
    }
    // Office's auto/Swiss and modern defaults differ; pitch alone does not
    // change them. Roman/script/decorative require separate face matching.
    // This is a fallback only: installed names and authored altName still win.
    match self.family_class {
      None | Some(FontFamilyClass::SansSerif) => Some("Arial"),
      Some(FontFamilyClass::Fixed) => Some("Tahoma"),
      _ => None,
    }
  }
}
