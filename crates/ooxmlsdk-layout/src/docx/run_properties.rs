//! Borrow Word character formatting for the duration of one import.
//! The source tree remains ordered and editable. A later rPr changes only
//! the properties it supplies and only for the content that follows it.
use super::{revision_recovery, w, w14};

pub(super) struct RunSpans<'a> {
  run: &'a w::Run,
  remaining: &'a [w::RunChoice],
  properties: Option<DirectRunProperties<'a>>,
}

#[derive(Clone, Copy)]
pub(super) struct RunSpan<'a> {
  pub(super) run: &'a w::Run,
  pub(super) choices: &'a [w::RunChoice],
  pub(super) properties: Option<&'a DirectRunProperties<'a>>,
}

impl<'a> RunSpans<'a> {
  pub(super) fn new(run: &'a w::Run, revisions: Option<&revision_recovery::Context>) -> Self {
    Self {
      run,
      remaining: revision_recovery::run(run, revisions),
      properties: None,
    }
  }

  // CT_R normally has one leading rPr. Word also accepts several, even
  // between payloads (e.g. br/rPr/t in OriginReport.dotx). Existing
  // properties remain in effect until the corresponding choice is replaced.
  pub(super) fn next(&mut self) -> Option<RunSpan<'_>> {
    if self.remaining.is_empty() {
      return None;
    }
    while let [w::RunChoice::RunProperties(properties), rest @ ..] = self.remaining {
      self
        .properties
        .get_or_insert_with(Default::default)
        .apply(properties);
      self.remaining = rest;
    }
    let end = self
      .remaining
      .iter()
      .position(|choice| matches!(choice, w::RunChoice::RunProperties(_)))
      .unwrap_or(self.remaining.len());
    let (choices, rest) = self.remaining.split_at(end);
    self.remaining = rest;
    Some(RunSpan {
      run: self.run,
      choices,
      properties: self.properties.as_ref(),
    })
  }
}

#[derive(Clone, Copy)]
pub(super) enum RunProps<'a> {
  Direct(&'a DirectRunProperties<'a>),
  Style(&'a w::StyleRunProperties),
  BaseStyle(&'a w::RunPropertiesBaseStyle),
  Numbering(&'a w::NumberingSymbolRunProperties),
  ParagraphMark(&'a w::ParagraphMarkRunProperties),
}

// Some producers split the four scripts across several rFonts elements
// (e.g. tdf92335's numbering levels). Within one slot, a new face also
// replaces a previously selected theme and vice versa.
#[derive(Default, Clone, Copy)]
pub(super) struct RunFontSlots<'a> {
  pub(super) ascii: Option<&'a str>,
  pub(super) high_ansi: Option<&'a str>,
  pub(super) east_asia: Option<&'a str>,
  pub(super) complex_script: Option<&'a str>,
  pub(super) ascii_theme: Option<w::ThemeFontValues>,
  pub(super) high_ansi_theme: Option<w::ThemeFontValues>,
  pub(super) east_asia_theme: Option<w::ThemeFontValues>,
  pub(super) complex_script_theme: Option<w::ThemeFontValues>,
  pub(super) hint: Option<w::FontTypeHintValues>,
}

impl<'a> RunFontSlots<'a> {
  fn apply(&mut self, fonts: &'a w::RunFonts) {
    macro_rules! slot {
      ($face:ident, $theme:ident) => {
        if fonts.$face.is_some() || fonts.$theme.is_some() {
          self.$face = fonts.$face.as_deref();
          self.$theme = fonts.$theme;
        }
      };
    }
    slot!(ascii, ascii_theme);
    slot!(high_ansi, high_ansi_theme);
    slot!(east_asia, east_asia_theme);
    slot!(complex_script, complex_script_theme);
    self.hint = fonts.hint.or(self.hint);
  }

  fn collect(fonts: impl Iterator<Item = &'a w::RunFonts>) -> Option<Self> {
    let mut slots = None;
    for font in fonts {
      slots.get_or_insert_with(Self::default).apply(font);
    }
    slots
  }
}

impl<'a> From<&'a w::RunFonts> for RunFontSlots<'a> {
  fn from(fonts: &'a w::RunFonts) -> Self {
    let mut slots = Self::default();
    slots.apply(fonts);
    slots
  }
}

macro_rules! paragraph_property {
  ($properties:expr, $variant:ident) => {
    $properties
      .paragraph_mark_run_properties_choice2
      .iter()
      .rev()
      .find_map(|choice| match choice {
        w::ParagraphMarkRunPropertiesChoice2::$variant(value) => {
          let value: &w::$variant = value;
          Some(value)
        }
        _ => None,
      })
  };
}

pub(super) fn paragraph_mark_run_properties_run_style(
  properties: &w::ParagraphMarkRunProperties,
) -> Option<&w::RunStyle> {
  paragraph_property!(properties, RunStyle)
}

// Direct formatting is consulted repeatedly for each run. Resolve the
// ordered choices once. Styles already have fields for individual properties.
macro_rules! run_properties {
  (
    word { $($name:ident: $variant:ident,)* }
    typography { $($feature:ident: $kind:ident,)* }
    effects { $($getter:ident: $effect:ident = $field:ident,)* }
  ) => {
    #[derive(Default)]
    pub(super) struct DirectRunProperties<'a> {
      pub(super) run_style: Option<&'a w::RunStyle>,
      fonts: Option<RunFontSlots<'a>>,
      complex_script: Option<&'a w::ComplexScript>,
      text_shadow: Option<&'a w14::Shadow>,
      highlight: Option<&'a w::Highlight>,
      $( $name: Option<&'a w::$variant>, )*
      $( $feature: Option<&'a w14::$kind>, )*
      $( $getter: Option<&'a w14::$effect>, )*
    }

    impl<'a> DirectRunProperties<'a> {
      pub(super) fn apply(&mut self, properties: &'a w::RunProperties) {
        use w::RunPropertiesChoice as Property;
        for property in &properties.run_properties_choice {
          match property {
            Property::RunStyle(v) => self.run_style = Some(v),
            Property::RunFonts(v) => self.fonts.get_or_insert_with(Default::default).apply(v),
            Property::ComplexScript(v) => self.complex_script = Some(v),
            Property::Highlight(v) => self.highlight = Some(v),
            $( Property::$variant(v) => self.$name = Some(v), )*
            _ => {}
          }
        }
        self.text_shadow = properties.shadow14.as_deref().or(self.text_shadow);
        $( self.$feature = properties.$feature.as_ref().or(self.$feature); )*
        $( self.$getter = properties.$field.as_deref().or(self.$getter); )*
      }
    }

    impl<'a> RunProps<'a> {
      $(
        pub(super) fn $name(self) -> Option<&'a w::$variant> {
          Some(match self {
            Self::Direct(p) => p.$name?,
            Self::Style(p) => p.$name.as_ref()?,
            Self::BaseStyle(p) => p.$name.as_ref()?,
            Self::Numbering(p) => p.$name.as_ref()?,
            Self::ParagraphMark(p) => paragraph_property!(p, $variant)?,
          })
        }
      )*
      $(
        pub(super) fn $feature(self) -> Option<&'a w14::$kind> {
          match self {
            Self::Direct(p) => p.$feature,
            Self::Style(p) => p.$feature.as_ref(),
            Self::BaseStyle(p) => p.$feature.as_ref(),
            Self::Numbering(p) => p.$feature.as_ref(),
            Self::ParagraphMark(p) => p.$feature.as_ref(),
          }
        }
      )*
      $(
        pub(super) fn $getter(self) -> Option<&'a w14::$effect> {
          match self {
            Self::Direct(p) => p.$getter,
            Self::Style(p) => p.$field.as_deref(),
            Self::BaseStyle(_) => None,
            Self::Numbering(p) => p.$field.as_deref(),
            Self::ParagraphMark(p) => p.$field.as_deref(),
          }
        }
      )*
    }
  };
}

run_properties! {
  word {
    bold: Bold,
    bold_complex_script: BoldComplexScript,
    italic: Italic,
    italic_complex_script: ItalicComplexScript,
    caps: Caps,
    small_caps: SmallCaps,
    strike: Strike,
    double_strike: DoubleStrike,
    outline: Outline,
    shadow: Shadow,
    emboss: Emboss,
    imprint: Imprint,
    no_proof: NoProof,
    vanish: Vanish,
    color: Color,
    spacing: Spacing,
    character_scale: CharacterScale,
    kern: Kern,
    position: Position,
    font_size: FontSize,
    font_size_complex_script: FontSizeComplexScript,
    underline: Underline,
    border: Border,
    shading: Shading,
    fit_text: FitText,
    vertical_text_alignment: VerticalTextAlignment,
    right_to_left_text: RightToLeftText,
    emphasis: Emphasis,
    languages: Languages,
    east_asian_layout: EastAsianLayout,
    spec_vanish: SpecVanish,
  }
  typography {
    ligatures: Ligatures,
    numbering_format: NumberingFormat,
    number_spacing: NumberSpacing,
    stylistic_sets: StylisticSets,
    contextual_alternatives: ContextualAlternatives,
  }
  effects {
    text_fill: FillTextEffect = fill_text_effect,
    text_outline: TextOutlineEffect = text_outline_effect,
    text_glow: Glow = glow,
    text_reflection: Reflection = reflection,
    text_scene_3d: Scene3D = scene3_d,
    text_properties_3d: Properties3D = properties3_d,
  }
}

impl<'a> From<&'a w::RunProperties> for DirectRunProperties<'a> {
  fn from(properties: &'a w::RunProperties) -> Self {
    let mut direct = Self::default();
    direct.apply(properties);
    direct
  }
}

impl<'a> RunProps<'a> {
  pub(super) fn run_fonts(self) -> Option<RunFontSlots<'a>> {
    match self {
      Self::Direct(p) => p.fonts,
      Self::Style(p) => p.run_fonts.as_ref().map(Into::into),
      Self::BaseStyle(p) => p.run_fonts.as_ref().map(Into::into),
      Self::Numbering(p) => RunFontSlots::collect(p.run_fonts.iter()),
      Self::ParagraphMark(p) => RunFontSlots::collect(
        p.paragraph_mark_run_properties_choice2
          .iter()
          .filter_map(|choice| match choice {
            w::ParagraphMarkRunPropertiesChoice2::RunFonts(fonts) => Some(fonts.as_ref()),
            _ => None,
          }),
      ),
    }
  }

  pub(super) fn complex_script(self) -> Option<&'a w::ComplexScript> {
    match self {
      Self::Direct(p) => p.complex_script,
      Self::Style(_) | Self::BaseStyle(_) => None,
      Self::Numbering(p) => p.complex_script.as_ref(),
      Self::ParagraphMark(p) => paragraph_property!(p, ComplexScript),
    }
  }

  pub(super) fn highlight(self) -> Option<&'a w::Highlight> {
    match self {
      Self::Direct(p) => p.highlight,
      Self::Numbering(p) => p.highlight.as_ref(),
      Self::ParagraphMark(p) => paragraph_property!(p, Highlight),
      // Word excludes highlight from character/table style run properties
      // (MS-OI29500 §17.7.5.4/§17.7.6.2). Paragraph-style recovery handles
      // its observed exception at the catalog boundary, where kind is known.
      Self::Style(_) => None,
      Self::BaseStyle(p) => p.highlight.as_ref(),
    }
  }

  pub(super) fn text_shadow(self) -> Option<&'a w14::Shadow> {
    match self {
      Self::Direct(p) => p.text_shadow,
      Self::Style(p) => p.shadow14.as_deref(),
      Self::BaseStyle(_) => None,
      Self::Numbering(p) => p.shadow14.as_deref(),
      Self::ParagraphMark(p) => p.shadow.as_deref(),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::super::*;
  use ooxmlsdk::sdk::SdkType;

  fn text_runs(content: &str) -> Vec<TextRun> {
    let xml = format!(
      r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w16se="http://schemas.microsoft.com/office/word/2015/wordml/symex"><w:r>{content}</w:r></w:p>"#
    );
    let paragraph = w::Paragraph::from_bytes(xml.as_bytes()).unwrap();
    paragraph_inlines(
      &paragraph,
      TextStyle::default(),
      &StylesCatalog::default(),
      &ImageCatalog::default(),
      &HyperlinkCatalog::default(),
      &CustomXmlBindings::default(),
      &mut FormWidgetIdAllocator::default(),
    )
    .into_iter()
    .filter_map(|inline| match inline {
      InlineItem::Text(run) => Some(run),
      _ => None,
    })
    .collect()
  }

  #[test]
  fn formatting_starts_at_its_source_position_and_keeps_other_properties() {
    // Word 16.0.20625 exports A as regular red and B as bold blue, both 20 pt.
    let runs = text_runs(
      r#"
      <w:rPr><w:color w:val="DD3300"/><w:sz w:val="40"/></w:rPr><w:t>A</w:t>
      <w:rPr><w:color w:val="006699"/><w:b/></w:rPr><w:t>B</w:t>
      <w:rPr><w:sz w:val="44"/><w:sz w:val="20"/><w:b w:val="0"/></w:rPr><w:t>C</w:t>
      <w:rPr><w:sz w:val="60"/></w:rPr>"#,
    );
    let [a, b, c] = runs.as_slice() else {
      panic!("three text spans expected")
    };
    assert_eq!((&*a.text, &*b.text, &*c.text), ("A", "B", "C"));
    assert_eq!(
      a.style.color,
      RgbColor {
        r: 221,
        g: 51,
        b: 0
      }
    );
    assert_eq!(
      b.style.color,
      RgbColor {
        r: 0,
        g: 102,
        b: 153
      }
    );
    assert_eq!(b.style.color, c.style.color);
    assert!(!a.style.bold && b.style.bold && !c.style.bold);
    assert_eq!(
      (
        a.style.font_size_pt,
        b.style.font_size_pt,
        c.style.font_size_pt
      ),
      (20.0, 20.0, 10.0)
    );
  }

  #[test]
  fn hidden_formatting_can_end_within_the_same_run() {
    let runs = text_runs(
      r#"<w:rPr><w:sz w:val="40"/></w:rPr><w:t>F</w:t>
         <w:rPr><w:vanish/></w:rPr><w:t>G</w:t>
         <w:rPr><w:vanish w:val="0"/></w:rPr><w:t>H</w:t>"#,
    );
    let [before, hidden, after] = runs.as_slice() else {
      panic!("expected a hidden boundary between two visible spans")
    };
    assert_eq!(before.text, "F");
    assert!(hidden.text.is_empty());
    assert_eq!(after.text, "H");
    assert_eq!(after.style.font_size_pt, 20.0);
  }

  #[test]
  fn field_result_and_following_text_use_their_own_spans() {
    let runs = text_runs(
      r#"
      <w:rPr><w:sz w:val="28"/></w:rPr>
      <w:fldChar w:fldCharType="begin" w:fldLock="1"/><w:instrText> UNKNOWN </w:instrText>
      <w:fldChar w:fldCharType="separate"/><w:rPr><w:b/></w:rPr><w:t>result</w:t>
      <w:fldChar w:fldCharType="end"/><w:rPr><w:b w:val="false"/></w:rPr><w:t>after</w:t>"#,
    );
    let [first, second] = runs.as_slice() else {
      panic!("expected result and following text")
    };
    assert_eq!(first.text, "result");
    assert_eq!(second.text, "after");
    assert!(first.style.bold && !second.style.bold);
    assert_eq!(first.style.font_size_pt, 14.0);
    assert_eq!(second.style.font_size_pt, 14.0);
  }

  #[test]
  fn repeated_fonts_replace_only_explicit_slots() {
    let runs = text_runs(
      r#"
      <w:rPr><w:rFonts w:asciiTheme="minorHAnsi" w:hAnsi="Arial"/></w:rPr>
      <w:rPr><w:rFonts w:ascii="Calibri"/><w:rFonts w:cs="Tahoma"/></w:rPr><w:t>A</w:t>"#,
    );
    let style = &runs[0].style;
    assert_eq!(style.font_family.as_deref(), Some("Calibri"));
    assert_eq!(style.high_ansi_font_family.as_deref(), Some("Arial"));
    assert_eq!(style.complex_font_family.as_deref(), Some("Tahoma"));
    let numbering = w::NumberingSymbolRunProperties::from_bytes(
      br#"<w:rPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:rFonts w:ascii="Symbol"/><w:rFonts w:cs="Arial"/></w:rPr>"#,
    ).unwrap();
    let fonts = RunProps::Numbering(&numbering).run_fonts().unwrap();
    assert_eq!(
      (fonts.ascii, fonts.complex_script),
      (Some("Symbol"), Some("Arial"))
    );
  }

  #[test]
  fn word_ignores_the_legacy_extension_spelling_of_sym() {
    let runs = text_runs(
      r#"<w16se:sym w:font="Webdings" w:char="F04E"/>
         <w:sym w:font="Webdings" w:char="F04E"/>
         <w16se:symEx w16se:font="Webdings" w16se:char="0000F04E"/>
         <w16se:symEx w16se:font="Webdings" w16se:char="0000004E"/>"#,
    );
    assert_eq!(runs.len(), 3);
    for run in runs {
      assert_eq!(run.text, "\u{f04e}");
    }
  }

  #[test]
  fn extended_symbols_keep_unicode_scalars_and_their_own_font() {
    let runs = text_runs(
      r#"
      <w16se:symEx w16se:font="Segoe UI Emoji" w16se:char="0001F600"/>
      <w16se:symEx w16se:font="Cambria Math" w16se:char="0001D7D8"/>
      <w16se:symEx w16se:char="0000D800"/><w16se:symEx w16se:char="00110000"/>"#,
    );
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].text, "😀");
    assert_eq!(runs[1].text, "𝟘");
    assert_eq!(
      runs[0].style.symbol_font_family.as_deref(),
      Some("Segoe UI Emoji")
    );
    assert_eq!(
      runs[1].style.symbol_font_family.as_deref(),
      Some("Cambria Math")
    );
  }
}
