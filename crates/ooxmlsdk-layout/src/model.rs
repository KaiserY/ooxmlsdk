use std::borrow::Cow;
use std::sync::Arc;

use bytes::Bytes;
use ooxmlsdk::schemas::{
  schemas_openxmlformats_org_drawingml_2006_main as a,
  schemas_openxmlformats_org_wordprocessingml_2006_main as w,
};

use crate::common;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CellBordersModel {
  pub top: Option<BorderStyle>,
  pub right: Option<BorderStyle>,
  pub bottom: Option<BorderStyle>,
  pub left: Option<BorderStyle>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorderRelief {
  pub inset: bool,
  pub automatic_color: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorderStyle {
  pub width_pt: f32,
  pub spacing_pt: f32,
  pub color: RgbColor,
  pub compound: bool,
  pub compound_pattern: BorderCompoundPattern,
  pub dash_pattern: BorderDashPattern,
  pub shadow: bool,
  pub relief: Option<BorderRelief>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BorderCompoundPattern {
  #[default]
  Equal,
  /// Explicit double rule, distinct from the generic compound fallback.
  Double,
  ThinThickSmallGap,
  ThickThinSmallGap,
  ThinThickThinSmallGap,
  ThinThickMediumGap,
  ThickThinMediumGap,
  ThinThickThinMediumGap,
  ThinThickLargeGap,
  ThickThinLargeGap,
  ThreeDEmboss,
  ThreeDEngrave,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BorderDashPattern {
  #[default]
  Solid,
  Dotted,
  Dashed,
  FineDashed,
  DashDot,
  DashDotDot,
  SlantDashDot,
  /// Groups of five and one diagonal strokes, rather than a dash array.
  DashDotStroked,
  Wave,
}

impl BorderDashPattern {
  pub(crate) fn common_dash(self, width_pt: f32) -> Option<Vec<common::Pt>> {
    let multipliers: &[f32] = match self {
      Self::Solid | Self::SlantDashDot | Self::DashDotStroked | Self::Wave => return None,
      Self::Dotted => &[1.0, 1.0],
      Self::Dashed => &[3.0, 1.0],
      // Word's fixed-format writer emits a 0.5 pt dashSmallGap border as a
      // repeating six-pixel mask spanning 2.4 pt: five opaque pixels followed
      // by one transparent pixel. That is a four-width dash and a 0.8-width
      // gap. The other patterns match the width-relative GDI+ DashStyle arrays.
      Self::FineDashed => &[4.0, 0.8],
      Self::DashDot => &[3.0, 1.0, 1.0, 1.0],
      Self::DashDotDot => &[3.0, 1.0, 1.0, 1.0, 1.0, 1.0],
    };
    Some(
      multipliers
        .iter()
        .map(|multiplier| common::Pt(multiplier * width_pt))
        .collect(),
    )
  }
}

impl Default for BorderStyle {
  fn default() -> Self {
    Self {
      width_pt: 0.5,
      spacing_pt: 0.0,
      color: RgbColor { r: 0, g: 0, b: 0 },
      compound: false,
      compound_pattern: BorderCompoundPattern::Equal,
      dash_pattern: BorderDashPattern::Solid,
      shadow: false,
      relief: None,
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum LegacyTextRelief {
  #[default]
  None,
  Embossed,
  Engraved,
}

impl LegacyTextRelief {
  pub(crate) fn set_effect(&mut self, effect: Self, enabled: bool) {
    if enabled {
      *self = effect;
    } else if *self == effect {
      *self = Self::None;
    }
  }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WordprocessingRunColor {
  #[default]
  Automatic,
  Rgb(RgbColor),
  Theme {
    slot:
      ooxmlsdk::schemas::schemas_openxmlformats_org_wordprocessingml_2006_main::ThemeColorValues,
    tint: Option<u8>,
    shade: Option<u8>,
  },
}

/// A WordprocessingML directional container in logical source order. The
/// paragraph-local ID distinguishes adjacent containers with equal direction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WordprocessingBidiScope {
  pub id: usize,
  pub right_to_left: bool,
  pub override_direction: bool,
}

/// Authored Word fit-text region. Equal IDs join contiguous source runs;
/// layout resolves the first run's width before applying distributed pitch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WordprocessingFitText {
  pub id: i32,
  pub width_pt: f32,
}

/// Contiguous two-lines-in-one runs (ECMA-376 §17.3.2.10).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WordprocessingTwoLines {
  pub id: Option<i32>,
  pub brackets: w::CombineBracketValues,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
  pub embedded_fonts: Option<Arc<crate::fonts::EmbeddedFontSet>>,
  pub english_hyphenation_dictionary: Option<Arc<crate::hyphenation::EnglishHyphenationDictionary>>,
  /// Effective Word run border. The outer option retains cascade presence;
  /// `Some(None)` explicitly clears an inherited border with `w:val="nil"`.
  pub word_run_border: Option<Option<BorderStyle>>,
  /// Authored Word emphasis. Omission inherits; `Some(None)` explicitly
  /// cancels an inherited mark without changing the text or its font.
  pub wordprocessing_emphasis_mark: Option<w::EmphasisMarkValues>,
  pub font_family: Option<Arc<str>>,
  pub(crate) legacy_excel_header_font_name: Option<&'static str>,
  /// Effective WordprocessingML `w:rFonts/@w:hAnsi` face. Word classifies
  /// this slot independently from ASCII even when both usually resolve to
  /// the same theme face.
  pub high_ansi_font_family: Option<Arc<str>>,
  pub fallback_font_family: Option<Arc<str>>,
  pub high_ansi_fallback_font_family: Option<Arc<str>>,
  pub east_asia_fallback_font_family: Option<Arc<str>>,
  pub complex_fallback_font_family: Option<Arc<str>>,
  /// OOXML font-table family classification used when the named face and its
  /// explicit alternate names are unavailable.
  pub font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  pub high_ansi_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  pub east_asia_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  pub complex_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  pub east_asia_font_family: Option<Arc<str>>,
  /// DrawingML's unresolved East Asian theme slot selects Jpan for kana,
  /// independently of the Han face selected by the authoring language.
  /// An explicit East Asian typeface clears this supplemental theme choice.
  pub drawingml_japanese_font_family: Option<Arc<str>>,
  pub complex_font_family: Option<Arc<str>>,
  pub symbol_font_family: Option<Arc<str>>,
  /// This text was authored through an explicit OOXML symbol-character
  /// transport (`w:sym`, a Word SYMBOL field, a symbol numbering level, or a
  /// DrawingML symbol segment). A resolved symbol face may therefore retain
  /// its visible `.notdef` glyph when the requested legacy code is absent.
  pub explicit_symbol_character: bool,
  /// Resolved WordprocessingML `w:lang/@w:val` language tag.
  pub language: Option<Arc<str>>,
  /// Resolved WordprocessingML `w:lang/@w:eastAsia` language tag.
  pub east_asia_language: Option<Arc<str>>,
  /// Resolved WordprocessingML `w:lang/@w:bidi` language tag.
  pub bidi_language: Option<Arc<str>>,
  /// Effective WordprocessingML `w:rFonts/@w:hint` for ambiguous font slots.
  pub wordprocessingml_font_hint: Option<ooxmlsdk_fonts::WordprocessingFontTypeHint>,
  /// Painted font slot selected from the complete source portion, independently
  /// of later line-break, automatic-spacing and shaping-script boundaries.
  pub wordprocessingml_resolved_font_slot: Option<ooxmlsdk_fonts::WordprocessingFontSlot>,
  /// Character sets declared by the effective WordprocessingML font-table
  /// entries.  These belong to the four rFonts faces independently; they do
  /// not reclassify the Unicode characters into another rFonts slot.
  pub font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  pub high_ansi_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  pub east_asia_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  pub complex_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  /// Pitch metadata from the same four font-table entries.
  pub font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  pub high_ansi_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  pub east_asia_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  pub complex_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  pub font_size_pt: f32,
  /// Fitted DrawingML em before printer-grid rounding, used by kerning,
  /// text measurement and character effects.
  pub(crate) drawingml_nominal_font_size_pt: Option<f32>,
  /// A generated character bullet has its own font cell for DrawingML effects.
  pub(crate) drawingml_character_bullet: bool,
  pub complex_font_size_pt: Option<f32>,
  /// Complex-script formatting selected by WordprocessingML `w:cs`.
  /// `None` leaves script selection to the Unicode content.
  pub complex_script: Option<bool>,
  /// Right-to-left run override selected by WordprocessingML `w:rtl`.
  /// `None` leaves direction and script selection to the Unicode content.
  pub right_to_left: Option<bool>,
  /// Resolved Unicode bidi level for one directionally uniform laid-out
  /// portion. This controls glyph order and mirroring without selecting the
  /// WordprocessingML complex-script formatting attached to `w:rtl`.
  pub(crate) resolved_bidi_level: Option<u8>,
  /// Word's ordinary non-complex Latin portions retain nominal glyphs and
  /// LTR glyph order inside an automatically resolved RTL layout portion.
  /// Authored directional controls and complex formatting keep bidi shaping.
  /// None retains the unresolved source protocol; false selects complex glyphs.
  pub(crate) wordprocessing_simple_latin_glyphs: Option<bool>,
  /// Nested w:dir/w:bdo boundaries used by paragraph bidi resolution. These
  /// are layout metadata, not additional characters in PDF semantic text.
  pub(crate) wordprocessing_bidi_scopes: Option<Arc<[WordprocessingBidiScope]>>,
  /// A literal interior control portion measured through nominal font glyphs
  /// by Word. Its source characters stay nonprinting in PDF output.
  pub(crate) wordprocessing_nominal_control_metrics: bool,
  /// Literal directional controls consumed before this portion in the same
  /// Word direction region. Replayed when a new line resumes that region.
  pub(crate) wordprocessing_bidi_prefix: Option<Arc<str>>,
  pub complex_bold: Option<bool>,
  pub complex_italic: Option<bool>,
  /// Minimum WordprocessingML font size at which OpenType kerning is active.
  /// `None` leaves the shaping engine's native default unchanged.
  pub kerning_minimum_size_pt: Option<f32>,
  /// OpenType ligature categories selected by the source document. `None`
  /// leaves the shaping engine's native defaults unchanged.
  pub ligatures: Option<common::OpenTypeLigatures>,
  /// Word 2010 numeral, contextual-alternate, and stylistic-set controls.
  pub open_type_features: common::OpenTypeFeatureSettings,
  /// Horizontal WordprocessingML character scale. `None` means 100% and
  /// preserves explicit 100% overrides in style inheritance.
  pub horizontal_scale: Option<f32>,
  /// Authored Word `w:w`, independently of later geometric text transforms.
  pub(crate) wordprocessing_font_width_percent: Option<u16>,
  /// Legacy Word97 measurement, enabled only before compatibility mode 15.
  pub(crate) wordprocessing_legacy_font_measurement: Option<bool>,
  pub(crate) wordprocessing_tab_leader: Option<common::wordprocessing_device::TabLeader>,
  /// Authored tab endpoints relative to the generated item's origin, retained
  /// until RTL reflection can place its cells on the physical page grid.
  pub(crate) wordprocessing_tab_leader_span: Option<(f32, f32)>,
  /// Explicit PDF-semantic distances between consecutive character origins.
  /// Used for GDI `ExtTextOut` replacement layers and Word tab leaders whose
  /// device advances must remain independent of the rounded paint font size.
  pub(crate) semantic_character_advances_pt: Option<Arc<[f32]>>,
  /// The measured paint advances use Office PDF integer-width text arrays.
  /// Only layout paths that measure those arrays opt in.
  pub(crate) office_text_array: bool,
  pub(crate) powerpoint_device_baseline: bool,
  /// Word replays chart text origins through the page device after pagination.
  pub(crate) word_chart_text: bool,
  pub(crate) shaping_context: Option<Arc<common::TextShapingContext>>,
  pub(crate) kashida_expansions: Option<Arc<[common::KashidaExpansion]>>,
  pub(crate) wordprocessing_kashida: Option<Arc<common::WordprocessingKashida>>,
  pub character_spacing_pt: f32,
  pub(crate) wordprocessing_fit_text: Option<WordprocessingFitText>,
  pub baseline_shift_pt: f32,
  /// Authored w:position stays independent of automatic w:vertAlign. Import
  /// composes both displacements after resolving the physical script font.
  pub(crate) wordprocessingml_position_pt: Option<f32>,
  /// Original WordprocessingML font size retained for the line box when
  /// automatic `w:vertAlign` shrinks and shifts the painted glyph.
  pub(crate) automatic_escapement_font_size_pt: Option<f32>,
  /// Complex-script counterpart of `automatic_escapement_font_size_pt`.
  pub(crate) automatic_escapement_complex_font_size_pt: Option<f32>,
  /// Preserve the automatic alignment independently of an explicit w:position
  /// or a completed line normalizing its painted baseline shift.
  pub(crate) automatic_escapement_is_subscript: bool,
  /// The paragraph has already incorporated this script displacement into
  /// its line box. A naturally zero script shift is a separate state.
  pub(crate) automatic_escapement_baseline_normalized: bool,
  /// Word 97 compatibility rounds automatic escapement half-point ties up.
  /// This document policy is inactive in compatibility mode 15 and later.
  pub(crate) wordprocessingml_legacy_escapement_rounding: bool,
  /// Layout-only minimum line box for generated resources whose Office UI
  /// metrics are taller than their embedded glyph bounds.
  pub(crate) line_height_override_pt: Option<f32>,
  pub line_vertical_alignment: common::LineVerticalAlignment,
  pub semantic_only: bool,
  /// Visible PDF text used as decoration rather than logical document text.
  pub pdf_painted_artifact: bool,
  pub use_windows_font_metrics: bool,
  /// Select Common characters using the WordprocessingML rFonts slot table.
  pub wordprocessingml_font_slots: bool,
  /// An alphabetic RTL numbering portion selects its font and size per script,
  /// independently of the complex properties shared with its Latin suffix.
  pub wordprocessingml_complex_numbering: bool,
  /// OOXML `w:noBreakHyphen`: retain U+2011 for line breaking, but use
  /// the U+002D font slot and glyph. Literal U+2011 text remains distinct.
  pub wordprocessingml_no_break_hyphen: bool,
  /// A literal U+00AD in w:t is painted; w:softHyphen remains discretionary.
  /// Import isolates literal portions so preserving their glyphs cannot expose
  /// unrelated default-ignorable characters in the same shaping buffer.
  pub wordprocessingml_literal_soft_hyphen: bool,
  pub powerpoint_font_mode: common::PowerPointFontMode,
  pub powerpoint_arabic_digits: bool,
  /// Use Excel's Chinese printer glyph links for kana.
  pub spreadsheet_kana_glyph_fallback: bool,
  /// Resolve the chart's East Asian slot by glyph coverage.
  pub spreadsheet_chart_east_asia_glyph_fallback: bool,
  pub(crate) spreadsheet_emoji_selector_glyphs: bool,
  pub(crate) spreadsheet_literal_soft_hyphen: bool,
  /// BIFF semibold uses regular printer metrics before glyph placement.
  pub(crate) spreadsheet_semibold: bool,
  /// Link missing Han glyphs from Latin faces through SimSun.
  pub simsun_han_glyph_fallback: bool,
  /// Use Word's missing-Han policy for a logical font without CJK charsets.
  /// DrawingML also uses rFonts-like slots, with a separate fallback policy.
  pub wordprocessingml_han_fallback: bool,
  /// Use Word's missing-geometric-symbol glyph chain, independently of
  /// DrawingML's shared rFonts-like slot dispatch.
  pub wordprocessingml_symbol_fallback: bool,
  /// Enable the CJK-capable font line metrics selected by the document-level
  /// WordprocessingML `w:noLeading` compatibility setting.
  pub wordprocessingml_cjk_line_metrics: bool,
  /// Omit the font's extra line leading for legacy Word `w:noLeading`.
  pub wordprocessingml_no_leading: bool,
  /// Use WordPerfect single spacing (one em plus two points).
  pub wordprocessingml_static_leading: bool,
  /// Fraction of Word's maximum full-width punctuation compression to apply.
  pub cjk_punctuation_compression_ratio: f32,
  /// Completed-line terminal byte index and independent compression ratio.
  /// Its glyph origin is preserved independently of internal punctuation.
  pub wordprocessing_terminal_punctuation: Option<(usize, f32)>,
  /// Natural kerning at the next source run, attached to its preceding punctuation cell.
  pub wordprocessing_paired_punctuation_em: f32,
  /// Completed-line character adjustments, including negative trailing
  /// side-bearing compression for hanging punctuation.
  pub wordprocessing_justification_expansion_pt: Option<Arc<[f32]>>,
  /// Word 95 spacing classes, active only in pre-Word-2013 compatibility.
  pub wordprocessingml_legacy_punctuation_spacing: bool,
  /// Apply Word prose punctuation spacing, excluded from OMML math zones.
  pub wordprocessingml_punctuation_spacing: bool,
  /// Word paragraph-frame writing uses vertical cells for curly quotation
  /// marks, independently of the glyph's painted sideways orientation.
  pub wordprocessingml_vertical_punctuation: bool,
  /// Printer advance from the first upright glyph in this vertical font run.
  pub wordprocessing_upright_run_offset_pt: f32,
  /// Apply WordprocessingML's document-level half-width/full-width space
  /// balancing compatibility rule before line justification.
  pub wordprocessingml_balance_single_byte_double_byte_width: bool,
  /// This whitespace-only portion owns a source-qualified balanced blank.
  /// Trial shaping boundaries never infer this qualification.
  pub wordprocessingml_balanced_space_portion: bool,
  /// For a Western reference face, balance spaces using the painted run's average width.
  pub wordprocessingml_balance_with_run_average: bool,
  /// Import-only OMML boundary for qualifying adjacent ordinary-text blanks.
  /// This does not change font shaping or add space around a math zone.
  pub(crate) wordprocessingml_math_run: bool,
  /// Physical font used to measure Word's balanced spaces, independently of
  /// the face that paints the source characters.
  pub wordprocessingml_balance_reference_font_family: Option<Arc<str>>,
  /// Unresolved source theme for the balance reference during the DOCX
  /// cascade. Fixed output receives only the resolved reference family.
  pub(crate) wordprocessingml_balance_reference_theme: Option<w::ThemeFontValues>,
  pub pdf_glyph_outlines: bool,
  pub pdf_glyph_outline_options: Option<Arc<common::PdfGlyphOutlineOptions>>,
  /// Resolve the inherited picture brush after PowerPoint has warped the glyphs.
  pub(crate) powerpoint_text_picture_fill: Option<Arc<a::BlipFill>>,
  pub(crate) text_glow: Option<common::drawingml_image_effects::WordprocessingTextGlow>,
  pub(crate) text_shadow: Option<common::drawingml_image_effects::WordprocessingTextShadow>,
  pub(crate) text_reflection: Option<common::drawingml_image_effects::WordprocessingTextReflection>,
  /// Complete `w14:scene3d`/`w14:props3d` run data. The two elements inherit
  /// independently and are combined with a DrawingML text body's 3-D scene
  /// only at fixed-output materialization time. The resolved style is also
  /// the single source of truth for whether Word's 3-D bitmap path is active.
  pub(crate) wordprocessing_text_3d_parts: Option<common::drawingml_3d::Static3dStyleParts>,
  /// Resolved legacy WordprocessingML `w:outline` toggle. This remains
  /// separate from DrawingML/w14 outlines until fixed-output materialization
  /// because Word uses a distinct one-pixel glyph contour.
  pub(crate) legacy_outline: bool,
  /// Resolved legacy WordprocessingML `w:shadow` toggle.
  pub(crate) legacy_shadow: bool,
  /// Resolved legacy WordprocessingML `w:emboss`/`w:imprint` relief.
  pub(crate) legacy_relief: LegacyTextRelief,
  /// Logical paragraph/cell background used by legacy text effects.
  pub(crate) legacy_effect_background: Option<RgbColor>,
  /// Document compatibility permits legacy effects to paint one shaped run
  /// per layer. The physical font and kerning must also qualify at layout.
  pub(crate) legacy_effect_glyph_runs: bool,
  /// Resolved DrawingML `a:effectLst`/`a:effectDag` attached to character
  /// properties. This remains on the implementation-side style until the
  /// owning text body materializes the visible glyph raster.
  pub(crate) drawingml_text_effects: Option<common::drawingml_image_effects::ImageEffectContainer>,
  /// DrawingML `a:bodyPr/a:scene3d` plus `a:sp3d` text extrusion.
  pub(crate) drawingml_text_static3d: Option<common::drawingml_3d::Static3dStyle>,
  /// WPS `upright`/`flatTx` excludes this story from its authored body scene.
  /// Keep run 3-D properties for line formatting and glyph-path ownership;
  /// only fixed-output physical paint is flattened.
  pub(crate) wordprocessing_flat_text_scene: bool,
  /// Direct WordprocessingML `w:b` state applicable to generated field text.
  ///
  /// Generated diagnostics combine this direct state with their resource
  /// formatting. Most use it as an explicit override. PAGEREF and STYLEREF
  /// diagnostics apply their bold toggle to the effective field owner.
  pub(crate) wordprocessingml_field_bold_override: Option<bool>,
  /// Whether this run contains an application-generated field diagnostic.
  ///
  /// Word's legacy aligned-tab paint reserves the field portion's boundary
  /// advance before repeating a leader; persisted numeric results do not use
  /// that diagnostic boundary policy.
  pub(crate) wordprocessingml_generated_field_diagnostic: bool,
  /// The run is displayed as part of a Word field result.
  ///
  /// This is layout context rather than authored character formatting.
  /// Writer's `SwTextGuess` excludes every field portion from hanging
  /// punctuation even when `w:overflowPunct` is otherwise enabled.
  pub(crate) wordprocessingml_field_group: bool,
  /// A displayed MACROBUTTON label qualifies adjacent blanks for Word's
  /// single-byte / double-byte width balancing.
  pub(crate) wordprocessingml_button_label: bool,
  /// WordprocessingML `w:noProof` excludes this run from automatic proofing,
  /// including automatic hyphenation. Authored discretionary breaks remain.
  pub(crate) wordprocessingml_no_proof: bool,
  /// Editing-session ownership retained for Word's variable-font bitmap
  /// portions. Equal identities can coalesce; changing any rsid field splits
  /// the visible surface and its independently positioned semantic carrier.
  pub(crate) wordprocessingml_bitmap_revisions: Option<Arc<[Option<u32>; 3]>>,
  /// Blank legacy FORMTEXT results reserve five digit-sized form cells in
  /// Word fixed output, even when their cached XML uses en-space characters.
  /// This is a field layout semantic, not ordinary U+2002 font shaping.
  pub(crate) wordprocessingml_form_text_blank_cell: bool,
  /// Office keeps the field-generated trailing blank after an unresolved
  /// mail-merge placeholder in the fixed PDF stream; it is a layout advance,
  /// not visible normalized paragraph text.
  pub(crate) wordprocessingml_mail_merge_placeholder: bool,
  /// A w:eastAsianLayout/@w:vert inline portion, before its font cell and
  /// baseline have been realized. Whole-cell/frame rotation has another owner.
  pub(crate) wordprocessingml_vertical_run: bool,
  pub(crate) wordprocessingml_two_lines: Option<WordprocessingTwoLines>,
  pub bold: bool,
  pub italic: bool,
  pub underline: bool,
  pub(crate) spreadsheet_underline: Option<ooxmlsdk::schemas::x::UnderlineValues>,
  pub strikethrough: bool,
  pub(crate) wordprocessing_double_strike: bool,
  pub(crate) wordprocessing_underline: w::UnderlineValues,
  pub uppercase: bool,
  pub small_caps: bool,
  pub hidden: bool,
  /// Word style separator (w:specVanish), resolved for paragraph marks.
  pub(crate) wordprocessingml_spec_vanish: Option<bool>,
  pub rotation_deg: f32,
  pub color: RgbColor,
  /// Ordinary WML color before w14 replaces visible paint. None denotes an
  /// absent override; effect-run aggregation compares this independently.
  pub(crate) wordprocessing_run_color: Option<WordprocessingRunColor>,
  /// Whether the WordprocessingML text color is still automatic and may
  /// adapt to an inherited run background.
  pub(crate) color_is_automatic: bool,
  /// Word's run shading can govern automatic ink even when a highlight
  /// replaces its visible background.
  pub(crate) wordprocessing_run_shading: Option<RgbColor>,
  /// Authored highlight before combining it with shading for display.
  /// An explicit "none" clears an inherited highlight but retains shading.
  pub(crate) wordprocessing_run_highlight: Option<Option<RgbColor>>,
  pub opacity: f32,
  pub outline_color: Option<RgbColor>,
  pub outline_opacity: f32,
  pub outline_width_pt: f32,
  pub highlight: Option<RgbColor>,
  pub wordprocessing_highlight_limit_pt: Option<f32>,
  pub decoration_end: Option<common::TextDecorationEnd>,
  pub(crate) wordprocessing_underline_color_set: bool,
  pub underline_color: Option<RgbColor>,
  pub(crate) drawingml_underline: Option<common::DrawingmlUnderline>,
  /// Absent or uLnTx follows the final glyph outline after run inheritance.
  pub(crate) drawingml_underline_outline: Option<Arc<ooxmlsdk::schemas::a::Outline>>,
  pub(crate) drawingml_underline_fill: Option<Arc<common::Fill<'static>>>,
}

impl TextStyle {
  pub(crate) fn apply_drawingml_automatic_escapement(&mut self, use_nominal_font_size: bool) {
    if self.baseline_shift_pt == 0.0 {
      return;
    }
    // MS-OI29500 §21.1.2.3.9(d) describes the two-thirds paint size in
    // PowerPoint. Excel rich chart titles use the same reduction and
    // retain the original font size for line measurement.
    let cell_size = self
      .drawingml_nominal_font_size_pt
      .unwrap_or(self.font_size_pt);
    self.automatic_escapement_font_size_pt = Some(cell_size);
    let script_size = (cell_size * (2.0 / 3.0)).max(1.0);
    self.drawingml_nominal_font_size_pt = Some(script_size);
    self.font_size_pt = if use_nominal_font_size {
      script_size
    } else {
      crate::units::quantize_points_to_office_print_grid(script_size)
    };
  }

  pub(crate) fn clear_searchable_glyph_fill(&mut self) {
    self.powerpoint_text_picture_fill = None;
    let Some(current) = self.pdf_glyph_outline_options.as_deref() else {
      return;
    };
    let mut options = current.clone();
    if options.fill.take().is_none() {
      return;
    }
    let fill_was_only_outline_reason = self.pdf_glyph_outlines
      && self.opacity > f32::EPSILON
      && options.semantic_text_overlay
      && options.outline_fill.is_none()
      && options.outline_stroke.is_none()
      && options.transform.is_none()
      && options.text_warp.is_none()
      && self.outline_width_pt <= f32::EPSILON;
    if fill_was_only_outline_reason {
      self.pdf_glyph_outlines = false;
      self.pdf_glyph_outline_options = None;
    } else {
      self.pdf_glyph_outline_options = Some(Arc::new(options));
    }
  }

  pub(crate) fn set_searchable_glyph_fill(&mut self, fill: common::Fill<'static>) {
    self.pdf_glyph_outlines = true;
    self.opacity = 1.0;
    let options = self.pdf_glyph_outline_options.get_or_insert_with(|| {
      Arc::new(common::PdfGlyphOutlineOptions {
        semantic_text_overlay: true,
        ..common::PdfGlyphOutlineOptions::default()
      })
    });
    let options = Arc::make_mut(options);
    options.gdi_synthetic_bold = true;
    options.fill = Some(fill);
  }

  pub(crate) fn powerpoint_small_caps_nominal_size_pt(&self) -> Option<f32> {
    self
      .drawingml_nominal_font_size_pt
      .filter(|_| self.small_caps && self.powerpoint_font_mode.is_shape_text())
      .map(|size| size * 0.8)
  }

  pub(crate) fn powerpoint_small_caps_size_pt(&self) -> Option<f32> {
    self
      .powerpoint_small_caps_nominal_size_pt()
      .map(crate::units::quantize_points_to_office_print_grid)
  }

  pub(crate) fn wordprocessingml_punctuation_language(&self) -> common::WordprocessingTextLanguage {
    if self.wordprocessingml_font_slots && !self.wordprocessingml_vertical_punctuation {
      self
        .east_asia_language
        .as_deref()
        .map(common::WordprocessingTextLanguage::from_tag)
        .unwrap_or_default()
    } else {
      common::WordprocessingTextLanguage::Unknown
    }
  }

  fn cjk_punctuation_language_enabled(&self) -> bool {
    !self.wordprocessingml_font_slots
      || self.east_asia_language.as_deref().is_none_or(|language| {
        let primary = language.split(['-', '_']).next().unwrap_or_default();
        primary.eq_ignore_ascii_case("zh") || primary.eq_ignore_ascii_case("ja")
      })
  }

  fn cjk_bracket_language_enabled(&self) -> bool {
    !self.wordprocessingml_font_slots
      || self.east_asia_language.as_deref().is_none_or(|language| {
        !language
          .split(['-', '_'])
          .next()
          .is_some_and(|primary| primary.eq_ignore_ascii_case("ko"))
      })
  }

  pub(crate) fn effective_cjk_punctuation_compression_ratio(&self) -> f32 {
    // Commas, stops and centered punctuation require Chinese/Japanese
    // proofing. Full-width brackets have a separate native language policy.
    // Retain the raw setting through the language cascade and line fitting.
    if self.cjk_punctuation_language_enabled() {
      self.cjk_punctuation_compression_ratio
    } else {
      0.0
    }
  }

  pub(crate) fn effective_cjk_bracket_compression_ratio(&self) -> f32 {
    if self.cjk_bracket_language_enabled() {
      self.cjk_punctuation_compression_ratio
    } else {
      0.0
    }
  }

  pub(crate) fn effective_cjk_quotation_compression_ratio(&self) -> f32 {
    if self.cjk_punctuation_compression_ratio > 0.0
      && self.wordprocessingml_font_slots
      && !self.wordprocessingml_vertical_punctuation
      && self.east_asia_language.as_deref().is_none_or(|language| {
        matches!(
          common::WordprocessingTextLanguage::from_tag(language),
          common::WordprocessingTextLanguage::SimplifiedChinese
            | common::WordprocessingTextLanguage::Japanese
        )
      })
    {
      self.cjk_punctuation_compression_ratio
    } else {
      0.0
    }
  }

  pub(crate) fn realized_kerning_minimum_size_pt(&self) -> Option<f32> {
    let minimum = self.kerning_minimum_size_pt?;
    if let Some(nominal) = self.drawingml_nominal_font_size_pt {
      // PowerPoint compares the fitted point size before rounding glyphs to
      // its printer grid. A 32 pt run paints at 32.04 pt but does not meet
      // a 32.01 pt threshold. Keep the authored minimum whenever it gives
      // the same decision to the layout and PDF shapers.
      let enabled = crate::fonts::font_size_reaches_kerning_minimum(nominal, minimum);
      if enabled != crate::fonts::font_size_reaches_kerning_minimum(self.font_size_pt, minimum) {
        return Some(if enabled { 0.0 } else { f32::INFINITY });
      }
    }
    Some(minimum)
  }

  pub(crate) fn effective_wordprocessing_punctuation_spacing(&self) -> bool {
    self.wordprocessingml_punctuation_spacing
      && crate::fonts::FontStyleRef::kerning_enabled(self)
      && self.cjk_punctuation_language_enabled()
  }

  pub(crate) fn effective_wordprocessing_bracket_spacing(&self) -> bool {
    self.wordprocessingml_punctuation_spacing
      && crate::fonts::FontStyleRef::kerning_enabled(self)
      && self.cjk_bracket_language_enabled()
  }

  pub(crate) fn resolved_wordprocessing_emphasis(&self) -> Option<common::WordprocessingEmphasis> {
    use common::EmphasisMark;
    let mark = match self.wordprocessing_emphasis_mark? {
      w::EmphasisMarkValues::None => return None,
      w::EmphasisMarkValues::Dot => EmphasisMark::Dot,
      w::EmphasisMarkValues::Comma => EmphasisMark::Comma,
      w::EmphasisMarkValues::Circle => EmphasisMark::Circle,
      w::EmphasisMarkValues::UnderDot => EmphasisMark::UnderDot,
    };
    Some(common::WordprocessingEmphasis::new(
      mark,
      self.east_asia_language.as_deref(),
    ))
  }
}

impl Default for TextStyle {
  fn default() -> Self {
    Self {
      embedded_fonts: None,
      english_hyphenation_dictionary: None,
      word_run_border: None,
      wordprocessing_emphasis_mark: None,
      font_family: None,
      legacy_excel_header_font_name: None,
      high_ansi_font_family: None,
      fallback_font_family: None,
      high_ansi_fallback_font_family: None,
      east_asia_fallback_font_family: None,
      complex_fallback_font_family: None,
      font_family_class: None,
      high_ansi_font_family_class: None,
      east_asia_font_family_class: None,
      complex_font_family_class: None,
      east_asia_font_family: None,
      drawingml_japanese_font_family: None,
      complex_font_family: None,
      symbol_font_family: None,
      explicit_symbol_character: false,
      language: None,
      east_asia_language: None,
      bidi_language: None,
      wordprocessingml_font_hint: None,
      wordprocessingml_resolved_font_slot: None,
      font_charset: None,
      high_ansi_font_charset: None,
      east_asia_font_charset: None,
      complex_font_charset: None,
      font_pitch: None,
      high_ansi_font_pitch: None,
      east_asia_font_pitch: None,
      complex_font_pitch: None,
      font_size_pt: 11.0,
      drawingml_nominal_font_size_pt: None,
      drawingml_character_bullet: false,
      complex_font_size_pt: None,
      complex_script: None,
      right_to_left: None,
      resolved_bidi_level: None,
      wordprocessing_simple_latin_glyphs: None,
      wordprocessing_bidi_scopes: None,
      wordprocessing_nominal_control_metrics: false,
      wordprocessing_bidi_prefix: None,
      complex_bold: None,
      complex_italic: None,
      kerning_minimum_size_pt: None,
      ligatures: None,
      open_type_features: common::OpenTypeFeatureSettings::default(),
      horizontal_scale: None,
      wordprocessing_font_width_percent: None,
      wordprocessing_legacy_font_measurement: None,
      wordprocessing_tab_leader: None,
      wordprocessing_tab_leader_span: None,
      semantic_character_advances_pt: None,
      office_text_array: false,
      powerpoint_device_baseline: false,
      word_chart_text: false,
      shaping_context: None,
      kashida_expansions: None,
      wordprocessing_kashida: None,
      character_spacing_pt: 0.0,
      wordprocessing_fit_text: None,
      baseline_shift_pt: 0.0,
      wordprocessingml_position_pt: None,
      automatic_escapement_font_size_pt: None,
      automatic_escapement_complex_font_size_pt: None,
      automatic_escapement_is_subscript: false,
      automatic_escapement_baseline_normalized: false,
      wordprocessingml_legacy_escapement_rounding: false,
      line_height_override_pt: None,
      line_vertical_alignment: common::LineVerticalAlignment::Auto,
      semantic_only: false,
      pdf_painted_artifact: false,
      use_windows_font_metrics: false,
      wordprocessingml_font_slots: false,
      wordprocessingml_complex_numbering: false,
      wordprocessingml_no_break_hyphen: false,
      wordprocessingml_literal_soft_hyphen: false,
      powerpoint_font_mode: common::PowerPointFontMode::Default,
      powerpoint_arabic_digits: false,
      spreadsheet_kana_glyph_fallback: false,
      spreadsheet_chart_east_asia_glyph_fallback: false,
      spreadsheet_emoji_selector_glyphs: false,
      spreadsheet_literal_soft_hyphen: false,
      spreadsheet_semibold: false,
      simsun_han_glyph_fallback: false,
      wordprocessingml_han_fallback: false,
      wordprocessingml_symbol_fallback: false,
      wordprocessingml_cjk_line_metrics: false,
      wordprocessingml_no_leading: false,
      wordprocessingml_static_leading: false,
      cjk_punctuation_compression_ratio: 0.0,
      wordprocessing_terminal_punctuation: None,
      wordprocessing_paired_punctuation_em: 0.0,
      wordprocessing_justification_expansion_pt: None,
      wordprocessingml_legacy_punctuation_spacing: false,
      wordprocessingml_punctuation_spacing: false,
      wordprocessingml_vertical_punctuation: false,
      wordprocessing_upright_run_offset_pt: 0.0,
      wordprocessingml_balance_single_byte_double_byte_width: false,
      wordprocessingml_balanced_space_portion: false,
      wordprocessingml_balance_with_run_average: false,
      wordprocessingml_math_run: false,
      wordprocessingml_balance_reference_font_family: None,
      wordprocessingml_balance_reference_theme: None,
      pdf_glyph_outlines: false,
      pdf_glyph_outline_options: None,
      powerpoint_text_picture_fill: None,
      text_glow: None,
      text_shadow: None,
      text_reflection: None,
      wordprocessing_text_3d_parts: None,
      legacy_outline: false,
      legacy_shadow: false,
      legacy_relief: LegacyTextRelief::None,
      legacy_effect_background: None,
      legacy_effect_glyph_runs: false,
      drawingml_text_effects: None,
      drawingml_text_static3d: None,
      wordprocessing_flat_text_scene: false,
      wordprocessingml_field_bold_override: None,
      wordprocessingml_generated_field_diagnostic: false,
      wordprocessingml_field_group: false,
      wordprocessingml_button_label: false,
      wordprocessingml_no_proof: false,
      wordprocessingml_bitmap_revisions: None,
      wordprocessingml_form_text_blank_cell: false,
      wordprocessingml_mail_merge_placeholder: false,
      wordprocessingml_vertical_run: false,
      wordprocessingml_two_lines: None,
      bold: false,
      italic: false,
      underline: false,
      spreadsheet_underline: None,
      strikethrough: false,
      wordprocessing_double_strike: false,
      wordprocessing_underline: w::UnderlineValues::Single,
      uppercase: false,
      small_caps: false,
      hidden: false,
      wordprocessingml_spec_vanish: None,
      rotation_deg: 0.0,
      color: RgbColor { r: 0, g: 0, b: 0 },
      wordprocessing_run_color: None,
      wordprocessing_run_shading: None,
      wordprocessing_run_highlight: None,
      color_is_automatic: true,
      opacity: 1.0,
      outline_color: None,
      outline_opacity: 1.0,
      outline_width_pt: 0.0,
      highlight: None,
      wordprocessing_highlight_limit_pt: None,
      decoration_end: None,
      wordprocessing_underline_color_set: false,
      underline_color: None,
      drawingml_underline_outline: None,
      drawingml_underline_fill: None,
      drawingml_underline: None,
    }
  }
}

/// Resolves the Office DrawingML `kern` attribute to the minimum point size
/// used by the shaping layer. The schema stores hundredths of a point.
///
/// [MS-OI29500] Part 1 §21.1.2.3.9 records that Office disables kerning
/// when the attribute is omitted, rather than using ECMA-376's zero-point
/// default. Omission is therefore left to the host's inherited style. Office
/// fixed-output controls additionally show that an explicit zero disables
/// kerning, while positive values are inclusive minimum sizes.
pub(crate) fn drawingml_kerning_minimum_size_pt(value: Option<i32>) -> Option<f32> {
  value.map(|value| {
    if value <= 0 {
      f32::INFINITY
    } else {
      value as f32 / 100.0
    }
  })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RgbColor {
  pub r: u8,
  pub g: u8,
  pub b: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImageCrop {
  pub left: f32,
  pub top: f32,
  pub right: f32,
  pub bottom: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageChapterNumbering {
  /// One-based built-in heading level, from Word's w:pgNumType/@w:chapStyle.
  pub heading_level: u8,
  pub separator: char,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageSetup {
  pub width_pt: f32,
  pub height_pt: f32,
  pub margin_top_pt: f32,
  pub margin_right_pt: f32,
  pub margin_bottom_pt: f32,
  pub margin_left_pt: f32,
  pub gutter_pt: f32,
  pub gutter_at_top: bool,
  /// Word's two-pages-per-sheet binding mode, independent of PDF imposition.
  pub print_two_on_one: bool,
  pub rtl_gutter: bool,
  pub mirror_margins: bool,
  /// The opening page sets the physical binding side across section restarts.
  pub binding_starts_even: bool,
  pub top_margin_was_negative: bool,
  pub bottom_margin_was_negative: bool,
  pub header_distance_pt: f32,
  pub footer_distance_pt: f32,
  pub background: Option<RgbColor>,
  pub borders: CellBordersModel,
  pub borders_offset_from_text: bool,
  pub page_border_art: Option<PageBorderArt>,
  pub page_border_display: PageBorderDisplay,
  pub line_numbering: Option<LineNumbering>,
  pub doc_grid_line_pitch_pt: Option<f32>,
  /// Line pitch retained for Word 2007-and-later fixed output's
  /// `adjustLineHeightInTable` path when `w:docGrid/@w:type` is omitted.
  ///
  /// ECMA-376 defaults that omission to no body grid, but Word still applies
  /// the authored pitch inside table cells when the compatibility switch is
  /// enabled. Keeping this separate prevents the dormant pitch from snapping
  /// ordinary body paragraphs.
  pub table_cell_doc_grid_line_pitch_pt: Option<f32>,
  pub doc_grid_character_spacing_pt: Option<f32>,
  /// `snapToChars` centers a Latin block in whole character cells; this is
  /// distinct from the extra character spacing of `linesAndChars`.
  pub doc_grid_snap_to_chars: bool,
  pub adjust_table_line_heights_to_grid: bool,
  pub page_number_start: Option<i32>,
  /// Display format from WordprocessingML `w:pgNumType/@w:fmt`.
  pub page_number_format: FieldNumberFormat,
  pub page_number_chapter: Option<PageChapterNumbering>,
}

impl Default for PageSetup {
  fn default() -> Self {
    Self {
      // The fixed-output reference environment uses A4 as its default paper.
      // Explicit w:pgSz and SpreadsheetML paper sizes replace these values.
      width_pt: 595.2756,
      height_pt: 841.8898,
      margin_top_pt: 72.0,
      margin_right_pt: 72.0,
      margin_bottom_pt: 72.0,
      margin_left_pt: 72.0,
      gutter_pt: 0.0,
      gutter_at_top: false,
      print_two_on_one: false,
      rtl_gutter: false,
      mirror_margins: false,
      binding_starts_even: false,
      top_margin_was_negative: false,
      bottom_margin_was_negative: false,
      header_distance_pt: 36.0,
      footer_distance_pt: 36.0,
      background: None,
      borders: CellBordersModel::default(),
      borders_offset_from_text: false,
      page_border_art: None,
      page_border_display: PageBorderDisplay::AllPages,
      line_numbering: None,
      doc_grid_line_pitch_pt: None,
      table_cell_doc_grid_line_pitch_pt: None,
      doc_grid_character_spacing_pt: None,
      doc_grid_snap_to_chars: false,
      adjust_table_line_heights_to_grid: false,
      page_number_start: None,
      page_number_format: FieldNumberFormat::Decimal,
      page_number_chapter: None,
    }
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageBorderArt {
  BasicWideMidline,
  MapleMuffins,
  Holly,
  Gems,
  WeavingAngles,
  Handmade2,
  CakeSlice,
  PeopleHats,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PageBorderDisplay {
  #[default]
  AllPages,
  FirstPage,
  NotFirstPage,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineNumbering {
  pub count_by: i16,
  pub start: i16,
  pub distance_pt: f32,
  pub restart_each_page: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DynamicFieldKind {
  Page {
    number_format: FieldNumberFormat,
  },
  NumPages {
    number_format: FieldNumberFormat,
  },
  Section {
    number_format: FieldNumberFormat,
    section_index: Option<usize>,
  },
  SectionPages {
    number_format: FieldNumberFormat,
    section_index: Option<usize>,
  },
  Sequence {
    identifier: Arc<str>,
    /// Read the sequence at this bookmark instead of advancing it.
    bookmark_name: Option<Arc<str>>,
    number_format: FieldNumberFormat,
  },
  PageRef {
    bookmark_name: Arc<str>,
    number_format: FieldNumberFormat,
    relative_position: bool,
  },
  StyleRef {
    style_name: Arc<str>,
    /// The source style namespace (or builtin heading shorthand) defines this target.
    /// A defined style without eligible text has a different diagnostic from a missing style.
    target_style_exists: bool,
    from_bottom: bool,
    numbering_only: bool,
    /// Word's caption switch `\s` requests a chapter number, with zero for
    /// an unnumbered target and no surrounding label text or delimiters.
    chapter_number: bool,
    suppress_non_numerical: bool,
    full_context: bool,
  },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FieldNumberFormat {
  /// Use the numbering format of the page on which the field target lies.
  PageStyle,
  #[default]
  Decimal,
  LowerRoman,
  UpperRoman,
  LowerLetter,
  UpperLetter,
  /// Preserve any page-number format authored through
  /// WordprocessingML `w:pgNumType/@w:fmt`.
  WordprocessingMl(w::NumberFormatValues),
}

#[derive(Clone, Debug)]
pub struct FormWidget {
  pub id: u32,
  pub kind: FormWidgetKind,
  pub entries: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FormWidgetKind {
  Text,
  DropDownList,
  ComboBox,
}

#[derive(Clone, Debug)]
pub(crate) enum PageItem {
  Text(TextItem),
  Image(ImageItem),
  Group {
    mask: Option<ImageItem>,
    clip: Option<common::GroupClip>,
    transform: Option<common::Transform>,
    blend_mode: common::BlendMode,
    opacity: f32,
    items: Vec<PageItem>,
  },
  LinkArea(LinkAreaItem),
  Path(common::PathItem<'static>),
  Rect(RectItem),
  Line(LineItem),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DrawingmlTextEffectBounds {
  /// Logical line box used to position character effects.
  Line(common::Rect),
  /// Continuous shadow before bitmap allocation, used by the parent scene.
  Shadow(common::Rect),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DrawingmlTextEffectAnchor {
  pub bounds: DrawingmlTextEffectBounds,
  /// Height above the baseline of the largest natural font cell on the line.
  pub ascent_pt: f32,
  /// Printer-aligned ascent of the largest font cell used by character glow.
  pub glow_ascent_pt: f32,
  pub compatible_line_spacing: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextItem {
  pub x_pt: f32,
  pub y_pt: f32,
  pub line_height_pt: f32,
  /// Character effects share the logical bounds and font metrics of their physical line.
  pub drawingml_text_effect_anchor: Option<DrawingmlTextEffectAnchor>,
  pub paint_clip: Option<common::Rect>,
  pub page_culling_bounds: Option<common::Rect>,
  pub discard_if_horizontally_clipped: bool,
  pub text: String,
  pub style: Box<TextStyle>,
  pub rotation_center_pt: Option<(f32, f32)>,
  pub hyperlink_url: Option<String>,
  pub form_widget_id: Option<u32>,
  pub paragraph_bidi: bool,
  pub preserve_text_portion: bool,
  pub pdf_text_segmentation: PdfTextSegmentation,
  pub source_path: Vec<usize>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PdfTextSegmentation {
  Line,
  WordLine,
  Portion,
}

#[derive(Clone, Debug)]
pub(crate) struct ImageItem {
  pub x_pt: f32,
  pub y_pt: f32,
  pub width_pt: f32,
  pub height_pt: f32,
  pub crop: ImageCrop,
  pub clip_path: Vec<common::PathCommand>,
  pub rotation_deg: f32,
  pub flip_horizontal: bool,
  pub flip_vertical: bool,
  pub data: Bytes,
  pub content_type: Option<String>,
  pub blip_compression_state: common::BlipCompressionState,
  pub metafile_monochrome_dib_palette_override: Option<[[u8; 3]; 2]>,
  pub metafile_background_color: Option<[u8; 3]>,
  pub metafile_external_header: Option<crate::render::emf_wmf::WmfExternalHeader>,
  pub metafile_fixed_output_profile: common::MetafileFixedOutputProfile,
  pub metafile_semantic_text_includes_raster_backdrop: bool,
  pub alt_text: Option<String>,
  pub hyperlink_url: Option<String>,
  pub floating: bool,
  pub behind_text: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct LinkAreaItem {
  pub x_pt: f32,
  pub y_pt: f32,
  pub width_pt: f32,
  pub height_pt: f32,
  pub hyperlink_url: String,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RectItem {
  pub x_pt: f32,
  pub y_pt: f32,
  pub width_pt: f32,
  pub height_pt: f32,
  pub fill_color: Option<RgbColor>,
  pub fill_opacity: f32,
  pub stroke: Option<BorderStyle>,
  pub stroke_opacity: f32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LineItem {
  pub x1_pt: f32,
  pub y1_pt: f32,
  pub x2_pt: f32,
  pub y2_pt: f32,
  pub width_pt: f32,
  pub color: RgbColor,
  pub kind: LineItemKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LineItemKind {
  Stroke,
}

pub(crate) fn common_page_setup(setup: PageSetup) -> common::PageSetup {
  common::PageSetup {
    size: common::Size {
      width: common::Pt(setup.width_pt),
      height: common::Pt(setup.height_pt),
    },
    margins: common::Insets {
      top: common::Pt(setup.margin_top_pt),
      right: common::Pt(setup.margin_right_pt),
      bottom: common::Pt(setup.margin_bottom_pt),
      left: common::Pt(setup.margin_left_pt),
    },
    mirror_margins: setup.mirror_margins,
    top_margin_was_negative: setup.top_margin_was_negative,
    bottom_margin_was_negative: setup.bottom_margin_was_negative,
    header_distance: common::Pt(setup.header_distance_pt),
    footer_distance: common::Pt(setup.footer_distance_pt),
    background: setup.background.map(|color| common_rgb(color, 1.0)),
    borders: common::CellBorders {
      top: setup.borders.top.map(common_border_style),
      right: setup.borders.right.map(common_border_style),
      bottom: setup.borders.bottom.map(common_border_style),
      left: setup.borders.left.map(common_border_style),
    },
    borders_offset_from_text: setup.borders_offset_from_text,
    line_numbering: setup.line_numbering.map(|line| common::LineNumbering {
      count_by: line.count_by,
      start: line.start,
      distance: common::Pt(line.distance_pt),
      restart_each_page: line.restart_each_page,
    }),
    doc_grid_line_pitch: setup.doc_grid_line_pitch_pt.map(common::Pt),
    page_number_start: setup.page_number_start,
  }
}

pub(crate) fn common_text_style(style: TextStyle) -> common::TextStyle<'static> {
  let kerning_minimum_size = style.realized_kerning_minimum_size_pt().map(common::Pt);
  let small_caps_size = style.powerpoint_small_caps_size_pt().map(common::Pt);
  let wordprocessing_emphasis = style.resolved_wordprocessing_emphasis();
  let cjk_punctuation_compression_ratio = style.effective_cjk_punctuation_compression_ratio();
  let cjk_bracket_compression_ratio = style.effective_cjk_bracket_compression_ratio();
  let wordprocessingml_punctuation_language = style.wordprocessingml_punctuation_language();
  let cjk_quotation_compression_ratio = style.effective_cjk_quotation_compression_ratio();
  let wordprocessingml_punctuation_spacing = style.effective_wordprocessing_punctuation_spacing();
  let wordprocessingml_bracket_spacing = style.effective_wordprocessing_bracket_spacing();
  common::TextStyle {
    wordprocessing_emphasis,
    embedded_fonts: style.embedded_fonts,
    font_family: style.font_family.map(|value| Cow::Owned(value.to_string())),
    legacy_excel_header_font_name: style.legacy_excel_header_font_name,
    spreadsheet_semibold: style.spreadsheet_semibold && style.bold,
    high_ansi_font_family: style
      .high_ansi_font_family
      .map(|value| Cow::Owned(value.to_string())),
    fallback_font_family: style
      .fallback_font_family
      .map(|value| Cow::Owned(value.to_string())),
    high_ansi_fallback_font_family: style
      .high_ansi_fallback_font_family
      .map(|value| Cow::Owned(value.to_string())),
    east_asia_fallback_font_family: style
      .east_asia_fallback_font_family
      .map(|value| Cow::Owned(value.to_string())),
    complex_fallback_font_family: style
      .complex_fallback_font_family
      .map(|value| Cow::Owned(value.to_string())),
    font_family_class: style.font_family_class,
    high_ansi_font_family_class: style.high_ansi_font_family_class,
    east_asia_font_family_class: style.east_asia_font_family_class,
    complex_font_family_class: style.complex_font_family_class,
    east_asia_font_family: style
      .east_asia_font_family
      .map(|value| Cow::Owned(value.to_string())),
    drawingml_japanese_font_family: style
      .drawingml_japanese_font_family
      .map(|value| Cow::Owned(value.to_string())),
    complex_font_family: style
      .complex_font_family
      .map(|value| Cow::Owned(value.to_string())),
    symbol_font_family: style
      .symbol_font_family
      .map(|value| Cow::Owned(value.to_string())),
    explicit_symbol_character: style.explicit_symbol_character,
    drawingml_character_bullet: style.drawingml_character_bullet,
    wordprocessingml_font_hint: style.wordprocessingml_font_hint,
    wordprocessingml_resolved_font_slot: style.wordprocessingml_resolved_font_slot,
    wordprocessingml_east_asia_language_is_chinese: style
      .east_asia_language
      .as_deref()
      .and_then(|language| language.split(['-', '_']).next())
      .is_some_and(|language| language.eq_ignore_ascii_case("zh")),
    wordprocessingml_bidi_language_is_hebrew: style
      .bidi_language
      .as_deref()
      .and_then(|language| language.split(['-', '_']).next())
      .is_some_and(|language| {
        language.eq_ignore_ascii_case("he") || language.eq_ignore_ascii_case("iw")
      }),
    wordprocessingml_bidi_language: style.bidi_language,
    font_charset: style.font_charset,
    high_ansi_font_charset: style.high_ansi_font_charset,
    wordprocessingml_east_asia_font_charset: style.east_asia_font_charset,
    complex_font_charset: style.complex_font_charset,
    font_pitch: style.font_pitch,
    high_ansi_font_pitch: style.high_ansi_font_pitch,
    east_asia_font_pitch: style.east_asia_font_pitch,
    complex_font_pitch: style.complex_font_pitch,
    font_size: common::Pt(style.font_size_pt),
    complex_font_size: style.complex_font_size_pt.map(common::Pt),
    layout_font_sizes: None,
    complex_script: style.complex_script,
    right_to_left: style.right_to_left,
    resolved_bidi_level: style.resolved_bidi_level,
    wordprocessing_simple_latin_glyphs: style
      .wordprocessing_simple_latin_glyphs
      .or_else(|| style.wordprocessing_bidi_scopes.as_ref().map(|_| false)),
    wordprocessing_nominal_control_metrics: style.wordprocessing_nominal_control_metrics,
    complex_bold: style.complex_bold,
    complex_italic: style.complex_italic,
    kerning_minimum_size,
    ligatures: style.ligatures,
    open_type_features: style.open_type_features,
    horizontal_scale: style.horizontal_scale,
    wordprocessing_font_width_percent: style.wordprocessing_font_width_percent,
    wordprocessing_legacy_font_measurement: style.wordprocessing_legacy_font_measurement,
    wordprocessing_tab_leader: style.wordprocessing_tab_leader,
    semantic_character_advances_pt: style.semantic_character_advances_pt,
    office_text_array: style.office_text_array,
    powerpoint_device_baseline: style.powerpoint_device_baseline,
    word_chart_text: style.word_chart_text,
    shaping_context: style.shaping_context,
    kashida_expansions: style.kashida_expansions,
    wordprocessing_kashida: style.wordprocessing_kashida,
    character_spacing: common::Pt(style.character_spacing_pt),
    baseline_shift: common::Pt(style.baseline_shift_pt),
    automatic_escapement_font_size: style.automatic_escapement_font_size_pt.map(common::Pt),
    automatic_escapement_complex_font_size: style
      .automatic_escapement_complex_font_size_pt
      .map(common::Pt),
    automatic_escapement_baseline_normalized: style.automatic_escapement_baseline_normalized,
    line_vertical_alignment: style.line_vertical_alignment,
    semantic_only: style.semantic_only,
    pdf_painted_artifact: style.pdf_painted_artifact,
    use_windows_font_metrics: style.use_windows_font_metrics,
    wordprocessingml_font_slots: style.wordprocessingml_font_slots,
    wordprocessingml_complex_numbering: style.wordprocessingml_complex_numbering,
    wordprocessingml_no_break_hyphen: style.wordprocessingml_no_break_hyphen,
    wordprocessingml_literal_soft_hyphen: style.wordprocessingml_literal_soft_hyphen,
    wordprocessingml_bitmap_revisions: style.wordprocessingml_bitmap_revisions.clone(),
    powerpoint_font_mode: style.powerpoint_font_mode,
    powerpoint_arabic_digits: style.powerpoint_arabic_digits,
    spreadsheet_kana_glyph_fallback: style.spreadsheet_kana_glyph_fallback,
    spreadsheet_chart_east_asia_glyph_fallback: style.spreadsheet_chart_east_asia_glyph_fallback,
    spreadsheet_emoji_selector_glyphs: style.spreadsheet_emoji_selector_glyphs,
    spreadsheet_literal_soft_hyphen: style.spreadsheet_literal_soft_hyphen,
    simsun_han_glyph_fallback: style.simsun_han_glyph_fallback,
    wordprocessingml_han_fallback: style.wordprocessingml_han_fallback,
    wordprocessingml_symbol_fallback: style.wordprocessingml_symbol_fallback,
    wordprocessingml_cjk_line_metrics: style.wordprocessingml_cjk_line_metrics,
    wordprocessingml_no_leading: style.wordprocessingml_no_leading,
    wordprocessingml_static_leading: style.wordprocessingml_static_leading,
    cjk_punctuation_compression_ratio,
    cjk_bracket_compression_ratio,
    cjk_quotation_compression_ratio,
    wordprocessingml_punctuation_language,
    wordprocessing_terminal_punctuation: style.wordprocessing_terminal_punctuation,
    wordprocessing_paired_punctuation_em: style.wordprocessing_paired_punctuation_em,
    wordprocessing_justification_expansion_pt: style
      .wordprocessing_justification_expansion_pt
      .clone(),
    wordprocessingml_legacy_punctuation_spacing: style.wordprocessingml_legacy_punctuation_spacing,
    wordprocessingml_punctuation_spacing,
    wordprocessingml_bracket_spacing,
    wordprocessingml_vertical_punctuation: style.wordprocessingml_vertical_punctuation,
    wordprocessing_upright_run_offset_pt: style.wordprocessing_upright_run_offset_pt,
    wordprocessingml_balance_single_byte_double_byte_width: style
      .wordprocessingml_balance_single_byte_double_byte_width,
    wordprocessingml_balanced_space_portion: style.wordprocessingml_balanced_space_portion,
    wordprocessingml_balance_with_run_average: style.wordprocessingml_balance_with_run_average,
    wordprocessingml_balance_reference_font_family: style
      .wordprocessingml_balance_single_byte_double_byte_width
      .then_some(style.wordprocessingml_balance_reference_font_family)
      .flatten(),
    pdf_glyph_outlines: style.pdf_glyph_outlines,
    pdf_glyph_outline_options: style.pdf_glyph_outline_options,
    bold: style.bold,
    italic: style.italic,
    underline: style.underline,
    strikethrough: style.strikethrough,
    uppercase: style.uppercase,
    small_caps: style.small_caps,
    small_caps_size,
    hidden: style.hidden,
    rotation_degrees: style.rotation_deg,
    color: common_rgb(style.color, style.opacity),
    outline_color: style
      .outline_color
      .map(|color| common_rgb(color, style.outline_opacity)),
    outline_width: common::Pt(style.outline_width_pt),
    highlight: style.highlight.map(|color| common_rgb(color, 1.0)),
    wordprocessing_highlight_limit_pt: style.wordprocessing_highlight_limit_pt,
    wordprocessing_highlight_inset_pt: 0.0,
    decoration_end: style.decoration_end,
    underline_color: style.underline_color.map(|color| common_rgb(color, 1.0)),
    drawingml_underline: style.drawingml_underline,
  }
}

pub(crate) fn common_border_style(style: BorderStyle) -> common::BorderStyle {
  common::BorderStyle {
    width: common::Pt(style.width_pt),
    spacing: common::Pt(style.spacing_pt),
    color: common_rgb(style.color, 1.0),
    compound: style.compound,
  }
}

pub(crate) fn common_stroke_from_border(
  style: BorderStyle,
  opacity: f32,
) -> common::Stroke<'static> {
  common::Stroke {
    width: common::Pt(style.width_pt),
    color: common_rgb(style.color, opacity),
    dash: style.dash_pattern.common_dash(style.width_pt),
    source_style_id: None,
    ..Default::default()
  }
}

pub(crate) fn common_rect(x: f32, y: f32, width: f32, height: f32) -> common::Rect {
  common::Rect {
    origin: common_point(x, y),
    size: common::Size {
      width: common::Pt(width),
      height: common::Pt(height),
    },
  }
}

pub(crate) fn common_point(x: f32, y: f32) -> common::Point {
  common::Point {
    x: common::Pt(x),
    y: common::Pt(y),
  }
}

pub(crate) fn common_rgb(color: RgbColor, opacity: f32) -> common::Color {
  common::Color {
    r: color.r,
    g: color.g,
    b: color.b,
    a: (opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
  }
}

#[cfg(test)]
mod tests {
  use super::{TextStyle, common_text_style, drawingml_kerning_minimum_size_pt};

  #[test]
  fn word_balance_reference_survives_common_style_without_changing_painted_faces() {
    use std::sync::Arc;

    for family in [None, Some("SimSun"), Some("Times New Roman")] {
      let reference = family.map(Arc::<str>::from);
      let layout = TextStyle {
        font_family: Some(Arc::from("Arial")),
        east_asia_font_family: Some(Arc::from("Microsoft YaHei")),
        wordprocessingml_balance_single_byte_double_byte_width: true,
        wordprocessingml_balance_reference_font_family: reference.clone(),
        wordprocessingml_balance_reference_theme: Some(super::w::ThemeFontValues::MinorEastAsia),
        ..Default::default()
      };
      let common = common_text_style(layout);
      assert_eq!(common.font_family.as_deref(), Some("Arial"));
      assert_eq!(
        common.east_asia_font_family.as_deref(),
        Some("Microsoft YaHei")
      );
      assert_eq!(
        common
          .wordprocessingml_balance_reference_font_family
          .as_deref(),
        family
      );
      if let Some(reference) = reference {
        assert!(Arc::ptr_eq(
          &reference,
          common
            .wordprocessingml_balance_reference_font_family
            .as_ref()
            .unwrap(),
        ));
      }
    }
    let disabled = common_text_style(TextStyle {
      wordprocessingml_balance_reference_font_family: Some(Arc::from("SimSun")),
      ..Default::default()
    });
    assert_eq!(
      disabled.wordprocessingml_balance_reference_font_family,
      None
    );
  }

  #[test]
  fn common_text_style_preserves_layout_font_size() {
    let layout_style = TextStyle {
      font_size_pt: 11.0,
      complex_font_size_pt: Some(20.0),
      ..TextStyle::default()
    };

    let paint_style = common_text_style(layout_style.clone());

    assert_eq!(layout_style.font_size_pt, 11.0);
    assert_eq!(layout_style.complex_font_size_pt, Some(20.0));
    assert_eq!(paint_style.font_size.0, 11.0);
    assert_eq!(paint_style.complex_font_size.expect("complex size").0, 20.0);
  }

  #[test]
  fn drawingml_kerning_preserves_inheritance_and_office_zero_semantics() {
    assert_eq!(drawingml_kerning_minimum_size_pt(None), None);
    assert_eq!(
      drawingml_kerning_minimum_size_pt(Some(0)),
      Some(f32::INFINITY)
    );
    assert_eq!(drawingml_kerning_minimum_size_pt(Some(1200)), Some(12.0));
    assert_eq!(drawingml_kerning_minimum_size_pt(Some(6601)), Some(66.01));
  }

  #[test]
  fn drawingml_kerning_compares_nominal_size_before_printer_rounding() {
    use crate::fonts::FontStyleRef;

    for (nominal, painted, minimum, expected) in [
      (32.0, 32.04, 32.0, true),
      (32.0, 32.04, 32.01, false),
      (16.0, 15.96, 16.0, true),
    ] {
      let layout = TextStyle {
        font_size_pt: painted,
        drawingml_nominal_font_size_pt: Some(nominal),
        kerning_minimum_size_pt: Some(minimum),
        ..Default::default()
      };
      assert_eq!(layout.kerning_enabled(), expected);
      assert_eq!(common_text_style(layout).kerning_enabled(), expected);
    }
  }
}
