mod gdi_outline;
mod kashida;

use std::sync::Arc;

use ooxmlsdk_fonts::{FeatureValue, TextScript};
use rustc_hash::FxHashMap as HashMap;
use skrifa::{
  GlyphId, MetadataProvider,
  instance::{LocationRef, Size},
  outline::{DrawSettings, HintingInstance, HintingOptions, pen::NullPen},
  raw::{FontRef, TableProvider, types::Tag},
};

use unicode_script::{Script, UnicodeScript};

use crate::fonts::{FontFaceCacheKey, FontFaceData, FontResolver, FontStyleRef};

/// PowerPoint's line formatter carries both positions through paint and
/// proofing run boundaries. A space reconciles printer dots with the master
/// position accumulated from the beginning of the physical line.
#[derive(Default)]
pub(crate) struct PowerPointTextAdvanceCursor {
  master_steps: i64,
  printer_dots: i64,
}

pub(crate) const POWERPOINT_TEXT_STEPS_PER_POINT: f32 = 200.0;
pub(crate) const GDI_ROTATED_FONT_EM_PADDING: f32 = 1.0 / 64.0;

pub(crate) fn powerpoint_master_grid(value: f32) -> f32 {
  let step = crate::units::POWERPOINT_MASTER_UNIT_PT;
  (value / step).round() * step
}

pub(crate) struct PowerPointTextAdvances {
  pub advances_pt: Arc<[f32]>,
  /// The aligned part of this run, including pair kerning, in 1/200 pt.
  pub master_width_steps: i64,
}

pub(crate) struct ExcelObliqueTextLayout {
  pub(crate) extent_dots: f32,
  pub(crate) advances_pt: Arc<[f32]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PowerPointAdvanceGrid {
  Printer,
  Master,
}

/// Font-style view used only for automatic WordprocessingML escapement line
/// metrics. Shaping and painting keep the reduced size on the underlying
/// style; Writer likewise keeps the original ascent/height solely for line
/// formatting.
struct AutomaticEscapementMetricsStyle<'a, S: ?Sized> {
  style: &'a S,
  font_size_pt: f32,
  complex_font_size_pt: Option<f32>,
}

impl<S: FontStyleRef + ?Sized> FontStyleRef for AutomaticEscapementMetricsStyle<'_, S> {
  fn wordprocessingml_bidi_language(&self) -> Option<&str> {
    self.style.wordprocessingml_bidi_language()
  }
  fn embedded_fonts(&self) -> Option<&Arc<crate::fonts::EmbeddedFontSet>> {
    self.style.embedded_fonts()
  }
  fn font_family(&self) -> Option<&str> {
    self.style.font_family()
  }

  fn font_charset(&self) -> Option<ooxmlsdk_fonts::FontCharset> {
    self.style.font_charset()
  }
  fn font_pitch(&self) -> Option<ooxmlsdk_fonts::FontPitch> {
    self.style.font_pitch()
  }
  fn high_ansi_font_family(&self) -> Option<&str> {
    self.style.high_ansi_font_family()
  }
  fn high_ansi_font_family_class(&self) -> Option<ooxmlsdk_fonts::FontFamilyClass> {
    self.style.high_ansi_font_family_class()
  }
  fn high_ansi_font_charset(&self) -> Option<ooxmlsdk_fonts::FontCharset> {
    self.style.high_ansi_font_charset()
  }
  fn high_ansi_font_pitch(&self) -> Option<ooxmlsdk_fonts::FontPitch> {
    self.style.high_ansi_font_pitch()
  }
  fn east_asia_font_family_class(&self) -> Option<ooxmlsdk_fonts::FontFamilyClass> {
    self.style.east_asia_font_family_class()
  }
  fn wordprocessingml_east_asia_font_charset(&self) -> Option<ooxmlsdk_fonts::FontCharset> {
    self.style.wordprocessingml_east_asia_font_charset()
  }
  fn east_asia_font_pitch(&self) -> Option<ooxmlsdk_fonts::FontPitch> {
    self.style.east_asia_font_pitch()
  }
  fn complex_font_family_class(&self) -> Option<ooxmlsdk_fonts::FontFamilyClass> {
    self.style.complex_font_family_class()
  }
  fn complex_font_charset(&self) -> Option<ooxmlsdk_fonts::FontCharset> {
    self.style.complex_font_charset()
  }
  fn complex_font_pitch(&self) -> Option<ooxmlsdk_fonts::FontPitch> {
    self.style.complex_font_pitch()
  }

  fn fallback_font_family(&self) -> Option<&str> {
    self.style.fallback_font_family()
  }

  fn font_family_class(&self) -> Option<ooxmlsdk_fonts::FontFamilyClass> {
    self.style.font_family_class()
  }

  fn east_asia_font_family(&self) -> Option<&str> {
    self.style.east_asia_font_family()
  }
  fn drawingml_japanese_font_family(&self) -> Option<&str> {
    self.style.drawingml_japanese_font_family()
  }

  fn complex_font_family(&self) -> Option<&str> {
    self.style.complex_font_family()
  }

  fn configured_complex_font_family(&self) -> Option<&str> {
    self.style.configured_complex_font_family()
  }

  fn font_size_pt(&self) -> f32 {
    self.font_size_pt
  }

  fn complex_font_size_pt(&self) -> Option<f32> {
    self.complex_font_size_pt
  }

  fn complex_script_override(&self) -> Option<bool> {
    self.style.complex_script_override()
  }
  fn complex_script_property(&self) -> Option<bool> {
    self.style.complex_script_property()
  }

  fn right_to_left(&self) -> bool {
    self.style.right_to_left()
  }

  fn wordprocessing_nominal_control_metrics(&self) -> bool {
    self.style.wordprocessing_nominal_control_metrics()
  }

  fn resolved_bidi_level(&self) -> Option<u8> {
    self.style.resolved_bidi_level()
  }

  fn wordprocessing_simple_latin_glyphs(&self) -> Option<bool> {
    self.style.wordprocessing_simple_latin_glyphs()
  }

  fn complex_bold(&self) -> Option<bool> {
    self.style.complex_bold()
  }

  fn complex_italic(&self) -> Option<bool> {
    self.style.complex_italic()
  }

  fn character_spacing_pt(&self) -> f32 {
    self.style.character_spacing_pt()
  }

  fn baseline_shift_pt(&self) -> f32 {
    self.style.baseline_shift_pt()
  }

  fn bold(&self) -> bool {
    self.style.bold()
  }

  fn italic(&self) -> bool {
    self.style.italic()
  }

  fn small_caps(&self) -> bool {
    self.style.small_caps()
  }
  fn small_caps_size_pt(&self) -> Option<f32> {
    self.style.small_caps_size_pt()
  }

  fn kerning_enabled(&self) -> bool {
    self.style.kerning_enabled()
  }

  fn ligatures(&self) -> Option<crate::common::OpenTypeLigatures> {
    self.style.ligatures()
  }

  fn open_type_features(&self) -> crate::common::OpenTypeFeatureSettings {
    self.style.open_type_features()
  }

  fn horizontal_scale(&self) -> f32 {
    self.style.horizontal_scale()
  }
  fn wordprocessing_layout_font_sizes(&self) -> Option<crate::common::LayoutFontSizes> {
    self.style.wordprocessing_layout_font_sizes()
  }

  fn wordprocessing_measurement_profile(&self) -> Option<(bool, u16)> {
    self.style.wordprocessing_measurement_profile()
  }

  fn wordprocessingml_font_slots(&self) -> bool {
    self.style.wordprocessingml_font_slots()
  }
  fn wordprocessingml_complex_numbering(&self) -> bool {
    self.style.wordprocessingml_complex_numbering()
  }

  fn wordprocessingml_no_break_hyphen(&self) -> bool {
    self.style.wordprocessingml_no_break_hyphen()
  }
  fn wordprocessingml_literal_soft_hyphen(&self) -> bool {
    self.style.wordprocessingml_literal_soft_hyphen()
  }
  fn powerpoint_font_mode(&self) -> crate::common::PowerPointFontMode {
    self.style.powerpoint_font_mode()
  }

  fn powerpoint_arabic_digits(&self) -> bool {
    self.style.powerpoint_arabic_digits()
  }

  fn spreadsheet_kana_glyph_fallback(&self) -> bool {
    self.style.spreadsheet_kana_glyph_fallback()
  }
  fn spreadsheet_chart_east_asia_glyph_fallback(&self) -> bool {
    self.style.spreadsheet_chart_east_asia_glyph_fallback()
  }
  fn spreadsheet_emoji_selector_glyphs(&self) -> bool {
    self.style.spreadsheet_emoji_selector_glyphs()
  }
  fn spreadsheet_literal_soft_hyphen(&self) -> bool {
    self.style.spreadsheet_literal_soft_hyphen()
  }

  fn simsun_han_glyph_fallback(&self) -> bool {
    self.style.simsun_han_glyph_fallback()
  }

  fn wordprocessingml_han_fallback(&self) -> bool {
    self.style.wordprocessingml_han_fallback()
  }
  fn wordprocessingml_symbol_fallback(&self) -> bool {
    self.style.wordprocessingml_symbol_fallback()
  }
  fn wordprocessingml_resolved_font_slot(&self) -> Option<ooxmlsdk_fonts::WordprocessingFontSlot> {
    self.style.wordprocessingml_resolved_font_slot()
  }

  fn wordprocessingml_form_text_blank_cell(&self) -> bool {
    self.style.wordprocessingml_form_text_blank_cell()
  }

  fn wordprocessingml_cjk_line_metrics(&self) -> bool {
    self.style.wordprocessingml_cjk_line_metrics()
  }
  fn wordprocessingml_no_leading(&self) -> bool {
    self.style.wordprocessingml_no_leading()
  }
  fn wordprocessingml_static_leading(&self) -> bool {
    self.style.wordprocessingml_static_leading()
  }

  fn wordprocessing_justification_expansion_pt(&self) -> &[f32] {
    self.style.wordprocessing_justification_expansion_pt()
  }

  fn cjk_punctuation_compression_ratio(&self) -> f32 {
    self.style.cjk_punctuation_compression_ratio()
  }
  fn cjk_bracket_compression_ratio(&self) -> f32 {
    self.style.cjk_bracket_compression_ratio()
  }
  fn cjk_quotation_compression_ratio(&self) -> f32 {
    self.style.cjk_quotation_compression_ratio()
  }
  fn wordprocessing_terminal_punctuation(&self) -> Option<(usize, f32)> {
    self.style.wordprocessing_terminal_punctuation()
  }
  fn wordprocessing_paired_punctuation_em(&self) -> f32 {
    self.style.wordprocessing_paired_punctuation_em()
  }
  fn wordprocessingml_punctuation_language(&self) -> crate::common::WordprocessingTextLanguage {
    self.style.wordprocessingml_punctuation_language()
  }
  fn wordprocessingml_legacy_punctuation_spacing(&self) -> bool {
    self.style.wordprocessingml_legacy_punctuation_spacing()
  }
  fn wordprocessingml_punctuation_spacing(&self) -> bool {
    self.style.wordprocessingml_punctuation_spacing()
  }
  fn wordprocessingml_bracket_spacing(&self) -> bool {
    self.style.wordprocessingml_bracket_spacing()
  }
  fn wordprocessingml_vertical_punctuation(&self) -> bool {
    self.style.wordprocessingml_vertical_punctuation()
  }

  fn wordprocessingml_balance_single_byte_double_byte_width(&self) -> bool {
    self
      .style
      .wordprocessingml_balance_single_byte_double_byte_width()
  }

  fn wordprocessingml_balanced_space_portion(&self) -> bool {
    self.style.wordprocessingml_balanced_space_portion()
  }

  fn wordprocessingml_balance_with_run_average(&self) -> bool {
    self.style.wordprocessingml_balance_with_run_average()
  }

  fn wordprocessingml_balance_reference_font_family(&self) -> Option<&str> {
    self.style.wordprocessingml_balance_reference_font_family()
  }
}

// Last-resort vertical metrics when no usable font face can be loaded. Keep
// this out of horizontal measurement: LibreOffice and Typst both shape with
// real font data instead of estimating glyph advances by character class.
const FALLBACK_ASCENT_EM: f32 = 0.8;
const FALLBACK_DESCENT_EM: f32 = 0.2;
const FALLBACK_LINE_GAP_EM: f32 = 0.05;
// Word's DOC/DOCX compatibility metrics require this much leading on each
// side of the natural font ink box for a face whose OS/2 code-page ranges
// advertise CP932/936/949/950. Existing hhea line gap contributes to those
// side bands; it must not be appended a second time. A 25pt DengXian control
// gives a 33.84pt single-line advance from a 26.05pt ink box and moves the
// first baseline down by 3.90pt, independently confirming the two 15% bands.
// Writer's tdf#129808 path confirms the same four-code-page capability rule.
pub(crate) const WORDPROCESSINGML_CJK_SIDE_LEADING_RATIO: f32 = 0.15;
// FontMetricData::ImplInitTextLineSize.
const LO_TEXT_LINE_DESCENT_FALLBACK_DIVISOR: f32 = 10.0;
const LO_TEXT_LINE_MAX_DESCENT_DIVISOR: f32 = 3.0;
const LO_TEXT_LINE_WIDTH_FRACTION_OF_DESCENT: f32 = 0.25;
const LO_TEXT_LINE_MIN_WIDTH_PT: f32 = 1.0;
const LO_TEXT_LINE_WIDTH_HALF_DIVISOR: f32 = 2.0;
const LO_TEXT_LINE_STRIKEOUT_OFFSET_DIVISOR: f32 = 3.0;
const LO_TEXT_LINE_UNDERLINE_BASELINE_OFFSET_PT: f32 = 1.0;

#[derive(Clone, Debug)]
pub struct ShapedText {
  pub glyphs: Vec<ShapedGlyph>,
  pub font_faces: Vec<FontFaceData>,
  pub width_pt: f32,
}

impl ShapedText {
  fn single_physical_face(&self) -> Option<&FontFaceData> {
    let (face, other_runs) = self.font_faces.split_first()?;
    other_runs
      .iter()
      .all(|other| {
        other.index == face.index
          && other.synthetic_bold == face.synthetic_bold
          && other.synthetic_italic == face.synthetic_italic
          && Arc::ptr_eq(&other.data, &face.data)
          && other.location().coords() == face.location().coords()
      })
      .then_some(face)
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextVerticalMetrics {
  /// Size of one font design unit, retained until face-specific line metrics.
  pub font_design_unit_pt: f32,
  pub ascent_pt: f32,
  pub descent_pt: f32,
  pub windows_line_height_pt: f32,
  pub line_gap_pt: f32,
  pub baseline_offset_pt: f32,
  pub directwrite_baseline_offset_pt: f32,
  pub wordprocessingml_cjk_line_metrics: bool,
}

impl TextVerticalMetrics {
  pub fn ink_height_pt(self) -> f32 {
    self.ascent_pt + self.descent_pt
  }

  pub fn line_height_pt(self) -> f32 {
    self.ink_height_pt() + self.line_gap_pt
  }

  pub fn windows_line_height_pt(self) -> f32 {
    self.windows_line_height_pt.max(self.ink_height_pt())
  }

  pub(crate) fn windows_external_leading_pt(self) -> f32 {
    (self.line_height_pt() - self.windows_line_height_pt).max(0.0)
  }

  pub fn leading_above_pt(self) -> f32 {
    self.line_gap_pt / 2.0
  }

  pub(crate) fn drawingml_stacked_cell_pt(self) -> f32 {
    self.windows_line_height_pt * (7.0 / 6.0)
  }
}

#[derive(Clone, Copy, Debug)]
pub struct TextDecorationMetrics {
  pub underline_offset_pt: f32,
  pub underline_width_pt: f32,
  pub strikethrough_offset_pt: f32,
  pub strikethrough_width_pt: f32,
}

/// Hinted classic printer metrics retain raw ascent separately from the
/// external leading added above the text cell. Legacy EQ fractions centre
/// their rule on half the raw ascent, while operands consume the whole cell.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GdiPrinterCellMetrics {
  pub(crate) ascent_pt: f32,
  pub(crate) ascent_with_leading_pt: f32,
  pub(crate) descent_pt: f32,
}

pub(crate) struct WindowsCellExtents {
  pub(crate) ascent: f32,
  pub(crate) descent: f32,
  pub(crate) design_descent_fraction: f32,
}

/// OpenType MATH constants scaled to the requested text size.
///
/// The `read-fonts` version re-exported by `skrifa` deliberately exposes an
/// untyped MATH table, so this reads the fixed MathConstants prefix directly
/// from the font-defined binary layout.  Values fall back to the OpenType
/// recommendations when the selected face has no usable MATH table.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MathFontMetrics {
  pub script_scale: f32,
  pub script_script_scale: f32,
  /// Effective OfficeMath minimum for display n-ary operators. Word uses the
  /// MATH table's `delimitedSubFormulaMinHeight` field here, despite the
  /// OpenType name `displayOperatorMinHeight` describing a different field.
  pub office_display_operator_min_height_pt: f32,
  pub math_leading_pt: f32,
  pub axis_height_pt: f32,
  pub accent_base_height_pt: f32,
  pub flattened_accent_base_height_pt: f32,
  pub subscript_shift_down_pt: f32,
  pub subscript_top_max_pt: f32,
  pub subscript_baseline_drop_min_pt: f32,
  pub superscript_shift_up_pt: f32,
  pub superscript_shift_up_cramped_pt: f32,
  pub superscript_bottom_min_pt: f32,
  pub superscript_baseline_drop_max_pt: f32,
  pub sub_superscript_gap_min_pt: f32,
  pub superscript_bottom_max_with_subscript_pt: f32,
  pub space_after_script_pt: f32,
  pub upper_limit_gap_min_pt: f32,
  pub upper_limit_baseline_rise_min_pt: f32,
  pub lower_limit_gap_min_pt: f32,
  pub lower_limit_baseline_drop_min_pt: f32,
  pub stack_top_shift_up_pt: f32,
  pub stack_top_display_style_shift_up_pt: f32,
  pub stack_bottom_shift_down_pt: f32,
  pub stack_bottom_display_style_shift_down_pt: f32,
  pub stack_gap_min_pt: f32,
  pub stack_display_style_gap_min_pt: f32,
  pub fraction_numerator_shift_up_pt: f32,
  pub fraction_numerator_display_style_shift_up_pt: f32,
  pub fraction_denominator_shift_down_pt: f32,
  pub fraction_denominator_display_style_shift_down_pt: f32,
  pub fraction_numerator_gap_min_pt: f32,
  pub fraction_num_display_style_gap_min_pt: f32,
  pub fraction_rule_thickness_pt: f32,
  pub fraction_denominator_gap_min_pt: f32,
  pub fraction_denom_display_style_gap_min_pt: f32,
  pub skewed_fraction_horizontal_gap_pt: f32,
  pub skewed_fraction_vertical_gap_pt: f32,
  pub overbar_vertical_gap_pt: f32,
  pub overbar_rule_thickness_pt: f32,
  pub underbar_vertical_gap_pt: f32,
  pub underbar_rule_thickness_pt: f32,
  pub radical_vertical_gap_pt: f32,
  pub radical_display_style_vertical_gap_pt: f32,
  pub radical_rule_thickness_pt: f32,
  pub radical_extra_ascender_pt: f32,
  pub radical_kern_before_degree_pt: f32,
  pub radical_kern_after_degree_pt: f32,
  pub radical_degree_bottom_raise_percent: f32,
}

impl MathFontMetrics {
  fn recommended(font_size_pt: f32) -> Self {
    let em = font_size_pt.max(1.0);
    let rule = (em * 0.04).max(0.4);
    Self {
      script_scale: 0.8,
      script_script_scale: 0.6,
      // OpenType suggests normal line height × 1.5 for a delimited
      // sub-formula minimum. This fallback is used only when no MATH table
      // is available; a real MATH face supplies the authored value below.
      // Keep the pre-MATH renderer default for faces without an explicit
      // OfficeMath constant; only a real MATH table supplies the Word-specific
      // `delimitedSubFormulaMinHeight` value below.
      office_display_operator_min_height_pt: em * 1.3,
      // OpenType defines MathLeading as font-authored whitespace between
      // formulas. A face without a usable MATH table has no such authored
      // whitespace; its ordinary text line metrics remain authoritative.
      math_leading_pt: 0.0,
      axis_height_pt: em * 0.25,
      // OpenType recommends the face's x-height and cap height. These ratios
      // are used only when no face can be resolved at all; a resolved
      // MATH-less face is completed from its actual OS/2 metrics below.
      accent_base_height_pt: em * 0.45,
      flattened_accent_base_height_pt: em * 0.7,
      subscript_shift_down_pt: em * 0.2,
      subscript_top_max_pt: em * 0.36,
      subscript_baseline_drop_min_pt: 0.0,
      superscript_shift_up_pt: em * 0.36,
      superscript_shift_up_cramped_pt: 0.0,
      superscript_bottom_min_pt: em * 0.1125,
      superscript_baseline_drop_max_pt: 0.0,
      sub_superscript_gap_min_pt: em * 0.2,
      superscript_bottom_max_with_subscript_pt: em * 0.36,
      space_after_script_pt: em * 0.05,
      upper_limit_gap_min_pt: em * 0.12,
      upper_limit_baseline_rise_min_pt: 0.0,
      lower_limit_gap_min_pt: em * 0.12,
      lower_limit_baseline_drop_min_pt: 0.0,
      // MathML Core's MATH-less fallback uses zero preferred stack shifts;
      // the minimum gaps below then determine a non-overlapping placement.
      stack_top_shift_up_pt: 0.0,
      stack_top_display_style_shift_up_pt: 0.0,
      stack_bottom_shift_down_pt: 0.0,
      stack_bottom_display_style_shift_down_pt: 0.0,
      stack_gap_min_pt: rule * 3.0,
      stack_display_style_gap_min_pt: rule * 7.0,
      fraction_numerator_shift_up_pt: em * 0.4,
      fraction_numerator_display_style_shift_up_pt: em * 0.4,
      fraction_denominator_shift_down_pt: em * 0.4,
      fraction_denominator_display_style_shift_down_pt: em * 0.4,
      fraction_numerator_gap_min_pt: em * 0.12,
      fraction_num_display_style_gap_min_pt: rule * 3.0,
      fraction_rule_thickness_pt: rule,
      fraction_denominator_gap_min_pt: em * 0.12,
      fraction_denom_display_style_gap_min_pt: rule * 3.0,
      // MathML Core does not supply skewed-fraction fallback constants;
      // Typst's documented MATH-less fallback keeps zero vertical gap and a
      // half-em horizontal gap.
      skewed_fraction_horizontal_gap_pt: em * 0.5,
      skewed_fraction_vertical_gap_pt: 0.0,
      overbar_vertical_gap_pt: em * 0.08,
      overbar_rule_thickness_pt: (em * 0.04).max(0.4),
      underbar_vertical_gap_pt: em * 0.08,
      underbar_rule_thickness_pt: (em * 0.04).max(0.4),
      radical_vertical_gap_pt: em * 0.08,
      // OpenType recommends the default rule thickness plus one quarter of
      // the face's x-height. The resolved face path below replaces this
      // provisional x-height ratio with the actual OS/2 metric.
      radical_display_style_vertical_gap_pt: rule + em * 0.45 * 0.25,
      radical_rule_thickness_pt: (em * 0.04).max(0.4),
      radical_extra_ascender_pt: em * 0.08,
      radical_kern_before_degree_pt: em * 0.04,
      radical_kern_after_degree_pt: -em * 0.1,
      radical_degree_bottom_raise_percent: 60.0,
    }
  }
}

#[derive(Clone, Debug)]
pub struct ShapedGlyph {
  pub font_index: usize,
  pub font_size_pt: f32,
  pub glyph_id: u32,
  pub text_range: std::ops::Range<usize>,
  pub safe_to_insert_tatweel: bool,
  pub x_advance_em: f32,
  pub x_offset_em: f32,
  pub y_offset_em: f32,
  pub y_advance_em: f32,
  pub bounds_em: Option<ShapedGlyphBounds>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShapedGlyphBounds {
  pub x_min_em: f32,
  pub y_min_em: f32,
  pub x_max_em: f32,
  pub y_max_em: f32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct MeasureStyleKey {
  embedded_fonts: Option<Arc<crate::fonts::EmbeddedFontSet>>,
  shaping_context: Option<crate::common::TextShapingContext>,
  font_family: Option<Box<str>>,
  high_ansi_font_family: Option<Box<str>>,
  fallback_font_family: Option<Box<str>>,
  high_ansi_fallback_font_family: Option<Box<str>>,
  east_asia_fallback_font_family: Option<Box<str>>,
  complex_fallback_font_family: Option<Box<str>>,
  font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  high_ansi_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  east_asia_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  complex_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  east_asia_font_family: Option<Box<str>>,
  drawingml_japanese_font_family: Option<Box<str>>,
  complex_font_family: Option<Box<str>>,
  font_size_bits: u32,
  complex_font_size_bits: Option<u32>,
  complex_script_override: Option<bool>,
  complex_script_property: Option<bool>,
  right_to_left: bool,
  resolved_bidi_level: Option<u8>,
  wordprocessing_simple_latin_glyphs: Option<bool>,
  wordprocessing_nominal_control_metrics: bool,
  character_spacing_bits: u32,
  horizontal_scale_bits: u32,
  wordprocessing_measurement_profile: Option<(bool, u16)>,
  wordprocessing_layout_font_size_bits: Option<(u32, Option<u32>)>,
  bold: bool,
  italic: bool,
  complex_bold: Option<bool>,
  complex_italic: Option<bool>,
  small_caps: bool,
  small_caps_size_bits: Option<u32>,
  kerning_enabled: bool,
  ligatures: Option<crate::common::OpenTypeLigatures>,
  open_type_features: crate::common::OpenTypeFeatureSettings,
  wordprocessingml_font_slots: bool,
  wordprocessingml_complex_numbering: bool,
  wordprocessingml_no_break_hyphen: bool,
  wordprocessingml_literal_soft_hyphen: bool,
  powerpoint_font_mode: crate::common::PowerPointFontMode,
  powerpoint_arabic_digits: bool,
  spreadsheet_kana_glyph_fallback: bool,
  spreadsheet_chart_east_asia_glyph_fallback: bool,
  spreadsheet_emoji_selector_glyphs: bool,
  spreadsheet_literal_soft_hyphen: bool,
  simsun_han_glyph_fallback: bool,
  wordprocessingml_han_fallback: bool,
  wordprocessingml_symbol_fallback: bool,
  wordprocessingml_cjk_line_metrics: bool,
  wordprocessingml_font_hint: Option<ooxmlsdk_fonts::WordprocessingFontTypeHint>,
  wordprocessingml_resolved_font_slot: Option<ooxmlsdk_fonts::WordprocessingFontSlot>,
  wordprocessingml_east_asia_language_is_chinese: bool,
  wordprocessingml_bidi_language_is_hebrew: bool,
  wordprocessingml_bidi_language: Option<Box<str>>,
  font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  high_ansi_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  wordprocessingml_east_asia_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  complex_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  high_ansi_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  east_asia_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  complex_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  cjk_punctuation_compression_ratio_bits: u32,
  cjk_bracket_compression_ratio_bits: u32,
  cjk_quotation_compression_ratio_bits: u32,
  wordprocessing_terminal_punctuation_bits: Option<(usize, u32)>,
  wordprocessing_paired_punctuation_bits: u32,
  wordprocessing_justification_expansion_bits: Vec<u32>,
  wordprocessingml_punctuation_language: crate::common::WordprocessingTextLanguage,
  wordprocessingml_legacy_punctuation_spacing: bool,
  wordprocessingml_punctuation_spacing: bool,
  wordprocessingml_bracket_spacing: bool,
  wordprocessingml_vertical_punctuation: bool,
  wordprocessingml_balance_single_byte_double_byte_width: bool,
  wordprocessingml_balanced_space_portion: bool,
  wordprocessingml_balance_with_run_average: bool,
  wordprocessingml_balance_reference_font_family: Option<Box<str>>,
}

impl MeasureStyleKey {
  fn from_style(style: &(impl FontStyleRef + ?Sized)) -> Self {
    Self {
      embedded_fonts: style.embedded_fonts().cloned(),
      shaping_context: style.shaping_context().cloned(),
      font_family: style.font_family().map(Into::into),
      high_ansi_font_family: style.high_ansi_font_family().map(Into::into),
      fallback_font_family: style.fallback_font_family().map(Into::into),
      high_ansi_fallback_font_family: style.high_ansi_fallback_font_family().map(Into::into),
      east_asia_fallback_font_family: style.east_asia_fallback_font_family().map(Into::into),
      complex_fallback_font_family: style.complex_fallback_font_family().map(Into::into),
      font_family_class: style.font_family_class(),
      high_ansi_font_family_class: style.high_ansi_font_family_class(),
      east_asia_font_family_class: style.east_asia_font_family_class(),
      complex_font_family_class: style.complex_font_family_class(),
      east_asia_font_family: style.east_asia_font_family().map(Into::into),
      drawingml_japanese_font_family: style.drawingml_japanese_font_family().map(Into::into),
      complex_font_family: style.configured_complex_font_family().map(Into::into),
      font_size_bits: style.font_size_pt().to_bits(),
      complex_font_size_bits: style.complex_font_size_pt().map(f32::to_bits),
      complex_script_override: style.complex_script_override(),
      complex_script_property: style.complex_script_property(),
      right_to_left: style.right_to_left(),
      resolved_bidi_level: style.resolved_bidi_level(),
      wordprocessing_simple_latin_glyphs: style.wordprocessing_simple_latin_glyphs(),
      wordprocessing_nominal_control_metrics: style.wordprocessing_nominal_control_metrics(),
      character_spacing_bits: style.character_spacing_pt().to_bits(),
      horizontal_scale_bits: style.horizontal_scale().to_bits(),
      wordprocessing_measurement_profile: style.wordprocessing_measurement_profile(),
      wordprocessing_layout_font_size_bits: style.wordprocessing_layout_font_sizes().map(|sizes| {
        (
          sizes.primary.0.to_bits(),
          sizes.complex.map(|size| size.0.to_bits()),
        )
      }),
      bold: style.bold(),
      italic: style.italic(),
      complex_bold: style.complex_bold(),
      complex_italic: style.complex_italic(),
      small_caps: style.small_caps(),
      small_caps_size_bits: style.small_caps_size_pt().map(f32::to_bits),
      kerning_enabled: style.kerning_enabled(),
      ligatures: style.ligatures(),
      open_type_features: style.open_type_features(),
      wordprocessingml_font_slots: style.wordprocessingml_font_slots(),
      wordprocessingml_complex_numbering: style.wordprocessingml_complex_numbering(),
      wordprocessingml_no_break_hyphen: style.wordprocessingml_no_break_hyphen(),
      wordprocessingml_literal_soft_hyphen: style.wordprocessingml_literal_soft_hyphen(),
      powerpoint_font_mode: style.powerpoint_font_mode(),
      powerpoint_arabic_digits: style.powerpoint_arabic_digits(),
      spreadsheet_kana_glyph_fallback: style.spreadsheet_kana_glyph_fallback(),
      spreadsheet_chart_east_asia_glyph_fallback: style
        .spreadsheet_chart_east_asia_glyph_fallback(),
      spreadsheet_emoji_selector_glyphs: style.spreadsheet_emoji_selector_glyphs(),
      spreadsheet_literal_soft_hyphen: style.spreadsheet_literal_soft_hyphen(),
      simsun_han_glyph_fallback: style.simsun_han_glyph_fallback(),
      wordprocessingml_han_fallback: style.wordprocessingml_han_fallback(),
      wordprocessingml_symbol_fallback: style.wordprocessingml_symbol_fallback(),
      wordprocessingml_cjk_line_metrics: style.wordprocessingml_cjk_line_metrics(),
      wordprocessingml_font_hint: style.wordprocessingml_font_hint(),
      wordprocessingml_resolved_font_slot: style.wordprocessingml_resolved_font_slot(),
      wordprocessingml_east_asia_language_is_chinese: style
        .wordprocessingml_east_asia_language_is_chinese(),
      wordprocessingml_bidi_language_is_hebrew: style.wordprocessingml_bidi_language_is_hebrew(),
      wordprocessingml_bidi_language: style.wordprocessingml_bidi_language().map(Into::into),
      font_charset: style.font_charset(),
      high_ansi_font_charset: style.high_ansi_font_charset(),
      wordprocessingml_east_asia_font_charset: style.wordprocessingml_east_asia_font_charset(),
      complex_font_charset: style.complex_font_charset(),
      font_pitch: style.font_pitch(),
      high_ansi_font_pitch: style.high_ansi_font_pitch(),
      east_asia_font_pitch: style.east_asia_font_pitch(),
      complex_font_pitch: style.complex_font_pitch(),
      cjk_punctuation_compression_ratio_bits: style.cjk_punctuation_compression_ratio().to_bits(),
      cjk_bracket_compression_ratio_bits: style.cjk_bracket_compression_ratio().to_bits(),
      cjk_quotation_compression_ratio_bits: style.cjk_quotation_compression_ratio().to_bits(),
      wordprocessing_paired_punctuation_bits: style
        .wordprocessing_paired_punctuation_em()
        .to_bits(),
      wordprocessing_terminal_punctuation_bits: style
        .wordprocessing_terminal_punctuation()
        .map(|(index, ratio)| (index, ratio.to_bits())),
      wordprocessing_justification_expansion_bits: style
        .wordprocessing_justification_expansion_pt()
        .iter()
        .map(|value| value.to_bits())
        .collect(),
      wordprocessingml_punctuation_language: style.wordprocessingml_punctuation_language(),
      wordprocessingml_legacy_punctuation_spacing: style
        .wordprocessingml_legacy_punctuation_spacing(),
      wordprocessingml_punctuation_spacing: style.wordprocessingml_punctuation_spacing(),
      wordprocessingml_bracket_spacing: style.wordprocessingml_bracket_spacing(),
      wordprocessingml_vertical_punctuation: style.wordprocessingml_vertical_punctuation(),
      wordprocessingml_balance_single_byte_double_byte_width: style
        .wordprocessingml_balance_single_byte_double_byte_width(),
      wordprocessingml_balanced_space_portion: style.wordprocessingml_balanced_space_portion(),
      wordprocessingml_balance_with_run_average: style.wordprocessingml_balance_with_run_average(),
      wordprocessingml_balance_reference_font_family: style
        .wordprocessingml_balance_reference_font_family()
        .map(Into::into),
    }
  }

  fn matches(&self, style: &(impl FontStyleRef + ?Sized)) -> bool {
    self.embedded_fonts.as_ref() == style.embedded_fonts()
      && self.shaping_context.as_ref() == style.shaping_context()
      && self.font_family.as_deref() == style.font_family()
      && self.high_ansi_font_family.as_deref() == style.high_ansi_font_family()
      && self.fallback_font_family.as_deref() == style.fallback_font_family()
      && self.high_ansi_fallback_font_family.as_deref() == style.high_ansi_fallback_font_family()
      && self.east_asia_fallback_font_family.as_deref() == style.east_asia_fallback_font_family()
      && self.complex_fallback_font_family.as_deref() == style.complex_fallback_font_family()
      && self.font_family_class == style.font_family_class()
      && self.high_ansi_font_family_class == style.high_ansi_font_family_class()
      && self.east_asia_font_family_class == style.east_asia_font_family_class()
      && self.complex_font_family_class == style.complex_font_family_class()
      && self.east_asia_font_family.as_deref() == style.east_asia_font_family()
      && self.drawingml_japanese_font_family.as_deref() == style.drawingml_japanese_font_family()
      && self.complex_font_family.as_deref() == style.configured_complex_font_family()
      && self.font_size_bits == style.font_size_pt().to_bits()
      && self.complex_font_size_bits == style.complex_font_size_pt().map(f32::to_bits)
      && self.complex_script_override == style.complex_script_override()
      && self.complex_script_property == style.complex_script_property()
      && self.right_to_left == style.right_to_left()
      && self.resolved_bidi_level == style.resolved_bidi_level()
      && self.wordprocessing_simple_latin_glyphs == style.wordprocessing_simple_latin_glyphs()
      && self.wordprocessing_nominal_control_metrics
        == style.wordprocessing_nominal_control_metrics()
      && self.character_spacing_bits == style.character_spacing_pt().to_bits()
      && self.horizontal_scale_bits == style.horizontal_scale().to_bits()
      && self.wordprocessing_measurement_profile == style.wordprocessing_measurement_profile()
      && self.wordprocessing_layout_font_size_bits
        == style.wordprocessing_layout_font_sizes().map(|sizes| {
          (
            sizes.primary.0.to_bits(),
            sizes.complex.map(|size| size.0.to_bits()),
          )
        })
      && self.bold == style.bold()
      && self.italic == style.italic()
      && self.complex_bold == style.complex_bold()
      && self.complex_italic == style.complex_italic()
      && self.small_caps == style.small_caps()
      && self.small_caps_size_bits == style.small_caps_size_pt().map(f32::to_bits)
      && self.kerning_enabled == style.kerning_enabled()
      && self.ligatures == style.ligatures()
      && self.open_type_features == style.open_type_features()
      && self.wordprocessingml_font_slots == style.wordprocessingml_font_slots()
      && self.wordprocessingml_complex_numbering == style.wordprocessingml_complex_numbering()
      && self.wordprocessingml_no_break_hyphen == style.wordprocessingml_no_break_hyphen()
      && self.wordprocessingml_literal_soft_hyphen == style.wordprocessingml_literal_soft_hyphen()
      && self.powerpoint_font_mode == style.powerpoint_font_mode()
      && self.powerpoint_arabic_digits == style.powerpoint_arabic_digits()
      && self.spreadsheet_kana_glyph_fallback == style.spreadsheet_kana_glyph_fallback()
      && self.spreadsheet_chart_east_asia_glyph_fallback
        == style.spreadsheet_chart_east_asia_glyph_fallback()
      && self.spreadsheet_emoji_selector_glyphs == style.spreadsheet_emoji_selector_glyphs()
      && self.spreadsheet_literal_soft_hyphen == style.spreadsheet_literal_soft_hyphen()
      && self.simsun_han_glyph_fallback == style.simsun_han_glyph_fallback()
      && self.wordprocessingml_han_fallback == style.wordprocessingml_han_fallback()
      && self.wordprocessingml_symbol_fallback == style.wordprocessingml_symbol_fallback()
      && self.wordprocessingml_cjk_line_metrics == style.wordprocessingml_cjk_line_metrics()
      && self.wordprocessingml_font_hint == style.wordprocessingml_font_hint()
      && self.wordprocessingml_resolved_font_slot == style.wordprocessingml_resolved_font_slot()
      && self.wordprocessingml_east_asia_language_is_chinese
        == style.wordprocessingml_east_asia_language_is_chinese()
      && self.wordprocessingml_bidi_language_is_hebrew
        == style.wordprocessingml_bidi_language_is_hebrew()
      && self.wordprocessingml_bidi_language.as_deref() == style.wordprocessingml_bidi_language()
      && self.font_charset == style.font_charset()
      && self.high_ansi_font_charset == style.high_ansi_font_charset()
      && self.wordprocessingml_east_asia_font_charset
        == style.wordprocessingml_east_asia_font_charset()
      && self.complex_font_charset == style.complex_font_charset()
      && self.font_pitch == style.font_pitch()
      && self.high_ansi_font_pitch == style.high_ansi_font_pitch()
      && self.east_asia_font_pitch == style.east_asia_font_pitch()
      && self.complex_font_pitch == style.complex_font_pitch()
      && self
        .wordprocessing_justification_expansion_bits
        .iter()
        .copied()
        .eq(
          style
            .wordprocessing_justification_expansion_pt()
            .iter()
            .map(|value| value.to_bits()),
        )
      && self.cjk_punctuation_compression_ratio_bits
        == style.cjk_punctuation_compression_ratio().to_bits()
      && self.cjk_bracket_compression_ratio_bits == style.cjk_bracket_compression_ratio().to_bits()
      && self.cjk_quotation_compression_ratio_bits
        == style.cjk_quotation_compression_ratio().to_bits()
      && self.wordprocessing_paired_punctuation_bits
        == style.wordprocessing_paired_punctuation_em().to_bits()
      && self.wordprocessing_terminal_punctuation_bits
        == style
          .wordprocessing_terminal_punctuation()
          .map(|(index, ratio)| (index, ratio.to_bits()))
      && self.wordprocessingml_punctuation_language == style.wordprocessingml_punctuation_language()
      && self.wordprocessingml_legacy_punctuation_spacing
        == style.wordprocessingml_legacy_punctuation_spacing()
      && self.wordprocessingml_punctuation_spacing == style.wordprocessingml_punctuation_spacing()
      && self.wordprocessingml_bracket_spacing == style.wordprocessingml_bracket_spacing()
      && self.wordprocessingml_vertical_punctuation == style.wordprocessingml_vertical_punctuation()
      && self.wordprocessingml_balance_single_byte_double_byte_width
        == style.wordprocessingml_balance_single_byte_double_byte_width()
      && self.wordprocessingml_balanced_space_portion
        == style.wordprocessingml_balanced_space_portion()
      && self.wordprocessingml_balance_with_run_average
        == style.wordprocessingml_balance_with_run_average()
      && self
        .wordprocessingml_balance_reference_font_family
        .as_deref()
        == style.wordprocessingml_balance_reference_font_family()
  }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GdiHintedTextExtents {
  pub(crate) positioned_width_pt: f32,
  pub(crate) unpositioned_width_pt: f32,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum GdiTextHintingTarget {
  Smooth,
  Mono,
}

type GdiHintingInstanceKey = (FontFaceCacheKey, u16, GdiTextHintingTarget);
type GdiHintedExtentCache =
  HashMap<(u32, GdiTextHintingTarget), HashMap<Arc<str>, Option<GdiHintedTextExtents>>>;

/// Font-unit GDI contours shared by the shape rasterizer and PDF path writer.
#[derive(Debug, Default)]
pub struct GdiSyntheticBoldOutlines {
  glyphs: HashMap<(FontFaceCacheKey, u32), Option<kurbo::BezPath>>,
}

impl GdiSyntheticBoldOutlines {
  pub fn get(&mut self, face: &FontFaceData, glyph: u32) -> Option<&kurbo::BezPath> {
    if !face.synthetic_bold {
      return None;
    }
    // One design outline per physical glyph, shared across source/effect
    // passes and font sizes within this formatter. No global lock or cache.
    self
      .glyphs
      .entry((face.cache_key(), glyph))
      .or_insert_with(|| {
        let font = FontRef::from_index(face.data.as_ref(), face.index).ok()?;
        gdi_outline::synthetic_bold(&font, GlyphId::new(glyph), None)
      })
      .as_ref()
  }
}

#[derive(Debug, Default)]
pub struct TextMetrics {
  fonts: FontResolver,
  measure_styles: Vec<MeasureStyleKey>,
  measure_widths: Vec<HashMap<Arc<str>, f32>>,
  powerpoint_fractional_advances: bool,
  powerpoint_wrap_widths: HashMap<(usize, u32), HashMap<Arc<str>, f32>>,
  gdi_hinted_extents: Vec<GdiHintedExtentCache>,
  gdi_hinting_instances: GdiHintingInstanceCache,
  word_natural_instances: WordNaturalMetricCache,
  gdi_bold_outlines: GdiSyntheticBoldOutlines,
  gdi_design_bold_outlines: GdiSyntheticBoldOutlines,
  excel_cell_digit_widths: HashMap<usize, Option<f32>>,
  auxiliary_font_coverages: HashMap<&'static str, Option<Arc<ooxmlsdk_fonts::FontCoverage>>>,
  last_measure_style: Option<usize>,
}

#[derive(Default)]
struct GdiHintingInstanceCache {
  natural_symmetric: HashMap<(FontFaceCacheKey, u32), Option<emfsdk_render::GdiOutlineScaler>>,
  design_bold: HashMap<FontFaceCacheKey, Option<emfsdk_render::GdiOutlineScaler>>,
  instances: HashMap<GdiHintingInstanceKey, HintingInstance>,
  glyph_advances: HashMap<(GdiHintingInstanceKey, u32), (f32, f32)>,
}

impl GdiHintingInstanceCache {
  fn instance(
    &mut self,
    font: &FontRef<'_>,
    key: GdiHintingInstanceKey,
  ) -> Option<&HintingInstance> {
    let (_, ppem, target) = key;
    Some(match self.instances.entry(key) {
      std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
      std::collections::hash_map::Entry::Vacant(entry) => entry.insert(
        HintingInstance::new(
          &font.outline_glyphs(),
          Size::new(f32::from(ppem)),
          LocationRef::default(),
          match target {
            GdiTextHintingTarget::Smooth => HintingOptions::default(),
            GdiTextHintingTarget::Mono => skrifa::outline::Target::Mono.into(),
          },
        )
        .ok()?,
      ),
    })
  }

  fn advances(
    &mut self,
    face: &FontFaceData,
    glyph_id: u32,
    ppem: u8,
    target: GdiTextHintingTarget,
  ) -> Option<(f32, f32)> {
    let key = (face.cache_key(), u16::from(ppem), target);
    let glyph_key = (key.clone(), glyph_id);
    if let Some(advances) = self.glyph_advances.get(&glyph_key) {
      return Some(*advances);
    }
    let font = FontRef::from_index(face.data.as_ref(), face.index).ok()?;
    if target == GdiTextHintingTarget::Mono {
      if let Some(width) = gdi_double_cell_width(&font, ppem)
        && font
          .glyph_metrics(Size::new(f32::from(ppem)), LocationRef::default())
          .advance_width(GlyphId::new(glyph_id))
          == Some(f32::from(ppem))
      {
        let advances = (f32::from(ppem), width);
        self.glyph_advances.insert(glyph_key, advances);
        return Some(advances);
      }
      if let Some(advance) = gdi_linear_advance(&font, glyph_id, ppem) {
        let advances = (advance, advance.round());
        self.glyph_advances.insert(glyph_key, advances);
        return Some(advances);
      }
    }
    let outlines = font.outline_glyphs();
    let instance = self.instance(&font, key)?;
    let outline = outlines.get(GlyphId::new(glyph_id))?;
    let unhinted = outline
      .draw(
        DrawSettings::unhinted(Size::new(f32::from(ppem)), LocationRef::default()),
        &mut NullPen,
      )
      .ok()?
      .advance_width?;
    let hinted = outline
      .draw(DrawSettings::hinted(instance, false), &mut NullPen)
      .ok()?
      .advance_width?;
    self.glyph_advances.insert(glyph_key, (unhinted, hinted));
    Some((unhinted, hinted))
  }
}

fn gdi_double_cell_width(font: &FontRef<'_>, ppem: u8) -> Option<f32> {
  // Classic GDI fits full-em glyphs to two rounded half cells in fixed
  // pitch East Asian fonts. At 83 ppem this gives 84 dots for SimHei and
  // NSimSun, but 83 for SimSun. SimHei advertises its pitch via PANOSE.
  if ppem.is_multiple_of(2) {
    return None;
  }
  let os2 = font.os2().ok()?;
  let panose = os2.panose_10();
  (panose[0] == 2
    && panose[3] == 9
    && os2.ul_code_page_range_1()? & 0x001e_0000 != 0
    && i32::from(os2.x_avg_char_width()) * 2 == i32::from(font.head().ok()?.units_per_em()))
  .then(|| f32::from(ppem) + 1.0)
}

fn gdi_linear_advance(font: &FontRef<'_>, glyph_id: u32, ppem: u8) -> Option<f32> {
  // GDI gives exact hdmx records priority. At other sizes OpenType LTSH
  // allows rounding the design advance directly once the glyph reaches
  // its linear threshold. Native Arial at 80 ppem rounds 44.492 to 44
  // dots, while running the hinter yields 45.
  let table = font.table_data(Tag::new(b"LTSH"))?;
  let index = usize::try_from(glyph_id).ok()?;
  let count = usize::from(table.read_at::<u16>(2).ok()?);
  if table.read_at::<u16>(0).ok()? != 0 || index >= count {
    return None;
  }
  let threshold: u8 = table.read_at(4 + index).ok()?;
  if threshold == 0
    || ppem < threshold
    || gdi_device_widths(font, ppem).is_some_and(|widths| index < widths.len())
  {
    return None;
  }
  font
    .glyph_metrics(Size::new(f32::from(ppem)), LocationRef::default())
    .advance_width(GlyphId::new(glyph_id))
}

impl std::fmt::Debug for GdiHintingInstanceCache {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter
      .debug_struct("GdiHintingInstanceCache")
      .field("len", &self.instances.len())
      .field("glyphs", &self.glyph_advances.len())
      .finish()
  }
}

#[derive(Default)]
struct WordNaturalMetricCache {
  instances: HashMap<(FontFaceCacheKey, u16), Option<emfsdk_render::GdiNaturalMetrics>>,
  design_units: HashMap<FontFaceCacheKey, Option<u16>>,
}

impl WordNaturalMetricCache {
  fn positioned_advance(
    &mut self,
    face: &FontFaceData,
    pixels: u16,
    advance_em: f32,
  ) -> Option<i32> {
    let units = *self
      .design_units
      .entry(face.cache_key())
      .or_insert_with(|| {
        let font = FontRef::from_index(face.data.as_slice(), face.index).ok()?;
        font.glyf().ok()?;
        let units = font.head().ok()?.units_per_em();
        (units != 0).then_some(units)
      });
    let units = f64::from(units?);
    // The enabled w:kern branch uses rounded positioned design advances,
    // not the unkerned GDI Natural width. This is the same native Line
    // Services contract used by the PDF writer before line balancing.
    let design = (f64::from(advance_em) * units).round();
    let advance = (design * f64::from(pixels) / units + 0.5).trunc();
    (advance.is_finite() && advance >= 0.0 && advance <= f64::from(i32::MAX))
      .then_some(advance as i32)
  }

  fn advance(&mut self, face: &FontFaceData, pixels: u16, glyph: u32) -> Option<i32> {
    self
      .instances
      .entry((face.cache_key(), pixels))
      .or_insert_with(|| {
        emfsdk_render::GdiNaturalMetrics::new(Arc::from(face.data.as_slice()), face.index, pixels)
      })
      .as_mut()?
      .glyph_advance_px(glyph)
  }
}

impl std::fmt::Debug for WordNaturalMetricCache {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter
      .debug_struct("WordNaturalMetricCache")
      .field("len", &self.instances.len())
      .finish()
  }
}

impl TextMetrics {
  pub fn new() -> Self {
    Self::default()
  }

  pub(crate) fn for_powerpoint_text(compatible_line_spacing: bool) -> Self {
    Self {
      powerpoint_fractional_advances: !compatible_line_spacing,
      ..Self::default()
    }
  }

  /// Word leaders repeat an integer GDI Natural device advance. RTL
  /// fixed output normalizes that advance to integral hundredths of an em
  /// before converting it back to points. Source counting retains the device
  /// advance. Native ExtTextOut/PDF captures cover 288 independent rows.
  pub(crate) fn word_tab_leader_advances(
    &mut self,
    fill: char,
    style: &crate::model::TextStyle,
    bidi: bool,
  ) -> Option<(f32, f32)> {
    let percent = style.wordprocessing_font_width_percent.unwrap_or(100);
    if !style.character_spacing_pt.is_finite()
      || (style.horizontal_scale.unwrap_or(1.0) - f32::from(percent) / 100.0).abs() > 0.00001
    {
      return None;
    }
    let mut encoded = [0; 4];
    let shaped = self.shape_text(fill.encode_utf8(&mut encoded), style)?;
    let glyph = shaped.glyphs.first()?;
    let face = shaped.font_faces.get(glyph.font_index)?;
    let ratio =
      crate::common::wordprocessing_device::font_width_ratio(face, glyph.font_size_pt, percent)?;
    let pixel_pt = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
    let pixels = (glyph.font_size_pt / pixel_pt).round();
    if !(1.0..=f32::from(u16::MAX)).contains(&pixels) {
      return None;
    }
    let natural = self
      .word_natural_instances
      .advance(face, pixels as u16, glyph.glyph_id)?;
    // Native ExtTextOut advances add authored spacing after the physical
    // font-width transform. Round its printer pixels independently; applying
    // the font ratio to the spacing changes scaled TOC leader counts.
    let advance =
      (f64::from(natural) * ratio).round() as f32 + (style.character_spacing_pt / pixel_pt).round();
    if advance <= 0.0 {
      return None;
    }
    let source = advance * pixel_pt;
    let paint = if bidi && style.right_to_left == Some(true) {
      (advance / pixels * 100.0).round() * (pixels * pixel_pt) / 100.0
    } else {
      source
    };
    Some((source, paint))
  }

  pub fn into_font_resolver(self) -> FontResolver {
    self.fonts
  }

  pub(crate) fn cached_text_face(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<FontFaceData> {
    self.fonts.cached_text_face(style)
  }

  /// PowerPoint scales the selected alignment cell to a compatible single
  /// line. Runs and the paragraph mark each supply their own physical face.
  /// At fixed-output glow's printer ppem, the legacy Windows cell rounds
  /// each metric independently. Typographic opt-in keeps the design ratio.
  pub(crate) fn powerpoint_single_line_ascent_fraction(
    &mut self,
    style: &impl FontStyleRef,
    printer_ppem: Option<f32>,
  ) -> Option<f32> {
    self.fonts.with_cached_text_face(style, |data| {
      let face = FontRef::from_index(&data.data, data.index).ok()?;
      let os2 = face.os2().ok()?;
      // PowerPoint's private CFF fonts keep the Windows alignment cell
      // when the face requests typographic line metrics.
      let use_windows_cell = data.powerpoint_pdf_alias.is_some() && face.cff().is_ok();
      let (ascent, descent) = if !use_windows_cell
        && let Some(cell) = crate::fonts::typographic_cell_extents(&face, &os2)
      {
        cell
      } else {
        let ascent = f32::from(os2.us_win_ascent());
        let descent = f32::from(os2.us_win_descent());
        if let Some(ppem) = printer_ppem {
          let units = f32::from(face.head().ok()?.units_per_em());
          if units <= 0.0 {
            return None;
          }
          (
            (ascent * ppem / units).round(),
            (descent * ppem / units).round(),
          )
        } else {
          (ascent, descent)
        }
      };
      let height = ascent + descent;
      (height > 0.0).then(|| ascent / height)
    })?
  }

  /// Fraction of the Windows clipping cell above the baseline.
  /// Fixed-output effects realize each OS/2 metric at the printer ppem first.
  pub(crate) fn windows_ascent_fraction(
    &mut self,
    style: &impl FontStyleRef,
    pixels_per_em: Option<f32>,
  ) -> Option<f32> {
    let cell = self.windows_cell_extents(style, pixels_per_em, false)?;
    Some(cell.ascent / (cell.ascent + cell.descent))
  }

  /// OS/2 Windows ascent and descent in design units or realized device dots.
  /// Natural PowerPoint bullet cells also put the external leading above the baseline.
  pub(crate) fn windows_cell_extents(
    &mut self,
    style: &impl FontStyleRef,
    pixels_per_em: Option<f32>,
    include_external_leading: bool,
  ) -> Option<WindowsCellExtents> {
    self.fonts.with_cached_text_face(style, |data| {
      let face = FontRef::from_index(&data.data, data.index).ok()?;
      let os2 = face.os2().ok()?;
      let ascent = f32::from(os2.us_win_ascent());
      let descent = f32::from(os2.us_win_descent());
      let leading = if include_external_leading {
        let hhea = face.hhea().ok()?;
        (f32::from(hhea.ascender().to_i16()) - f32::from(hhea.descender().to_i16())
          + f32::from(hhea.line_gap().to_i16())
          - ascent
          - descent)
          .max(0.0)
      } else {
        0.0
      };
      let design_height = ascent + leading + descent;
      if design_height <= 0.0 {
        return None;
      }
      let design_descent_fraction = descent / design_height;
      let (ascent, descent) = if let Some(ppem) = pixels_per_em {
        let units = f32::from(face.head().ok()?.units_per_em());
        if units <= 0.0 {
          return None;
        }
        let dots = |value: f32| (value * ppem / units).round();
        (dots(ascent) + dots(leading), dots(descent))
      } else {
        (ascent + leading, descent)
      };
      (ascent + descent > 0.0).then_some(WindowsCellExtents {
        ascent,
        descent,
        design_descent_fraction,
      })
    })?
  }

  pub(crate) fn auxiliary_font_coverage(
    &mut self,
    family: &'static str,
  ) -> Option<Arc<ooxmlsdk_fonts::FontCoverage>> {
    self
      .auxiliary_font_coverages
      .entry(family)
      .or_insert_with(|| self.fonts.exact_family_coverage(family).map(Arc::new))
      .clone()
  }

  pub(crate) fn has_exact_ascii_face(&mut self, style: &(impl FontStyleRef + ?Sized)) -> bool {
    self.fonts.has_exact_ascii_face(style)
  }

  pub(crate) fn wordprocessing_legacy_kerning_uses_glyphs(
    &mut self,
    character: char,
    style: &(impl FontStyleRef + ?Sized),
  ) -> bool {
    self
      .fonts
      .wordprocessing_legacy_kerning_uses_glyphs(character, style)
  }

  pub(crate) fn wordprocessing_auto_script_spacing(
    &mut self,
    character: char,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<(bool, f32)> {
    self
      .fonts
      .wordprocessing_auto_script_spacing(character, style)
  }

  pub fn measure_text(&mut self, text: &str, style: &(impl FontStyleRef + ?Sized)) -> f32 {
    if text.is_empty() {
      return 0.0;
    }

    // Word's empty legacy text form field reserves five digit cells. Its
    // serialized result can contain en spaces, whose glyph advances are not
    // the field's layout width. Use the authored marker face's digit advance
    // only when that face is available: substituting another face's digits
    // for a missing marker font changes the field width (tdf92472). Preserve
    // the cached en-space fallback when the authored metric is unknown.
    if style.wordprocessingml_form_text_blank_cell()
      && text.chars().all(|character| character == '\u{2002}')
      && self.fonts.has_exact_ascii_face(style)
    {
      return self
        .shape_text(&"0".repeat(text.chars().count()), style)
        .map_or(0.0, |shaped| shaped.width_pt);
    }

    // Justification belongs to this laid-out portion, not the natural-width
    // cache. Subsequent unadjusted measurements must remain unchanged.
    if !style.kashida_expansions().is_empty() || style.wordprocessing_kashida().is_some() {
      return self
        .shape_text(text, style)
        .map_or(0.0, |shaped| shaped.width_pt);
    }

    let style_index = self.measure_style_index(style);
    if let Some(width) = self.measure_widths[style_index].get(text) {
      return *width;
    }
    let width = self
      .shape_text(text, style)
      .map_or(0.0, |shaped| shaped.width_pt);
    self.measure_widths[style_index].insert(Arc::from(text), width);
    width
  }

  fn measure_style_index(&mut self, style: &(impl FontStyleRef + ?Sized)) -> usize {
    if let Some(index) = self.last_measure_style
      && self.measure_styles[index].matches(style)
    {
      return index;
    }
    if let Some(index) = self
      .measure_styles
      .iter()
      .position(|key| key.matches(style))
    {
      self.last_measure_style = Some(index);
      return index;
    }
    let index = self.measure_styles.len();
    self.measure_styles.push(MeasureStyleKey::from_style(style));
    self.measure_widths.push(HashMap::default());
    self.gdi_hinted_extents.push(HashMap::default());
    self.last_measure_style = Some(index);
    index
  }

  pub fn shape_text(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<ShapedText> {
    if text.is_empty() {
      return Some(ShapedText {
        glyphs: Vec::new(),
        font_faces: Vec::new(),
        width_pt: 0.0,
      });
    }

    let runs = self.fonts.shape_text_runs(text, style)?;
    let mut shaped = shaped_text_from_runs(runs, |font_id| self.fonts.font_face_data(font_id))?;
    if style.spreadsheet_emoji_selector_glyphs() && style.horizontal_scale() == 1.0 {
      self.realize_spreadsheet_emoji_printer_advances(text, &mut shaped);
    }
    let shaped = wordprocessingml_synthetic_bold_advances(text, shaped, style);
    let shaped = if let Some(device) = style.wordprocessing_kashida() {
      kashida::realize_device(
        text,
        shaped,
        style.horizontal_scale(),
        device,
        style.character_spacing_pt(),
        &mut self.word_natural_instances,
      )?
    } else {
      shaped
    };
    Some(kashida::expand(shaped, style))
  }

  fn realize_spreadsheet_emoji_printer_advances(&mut self, text: &str, shaped: &mut ShapedText) {
    let dpi = crate::units::OFFICE_FIXED_OUTPUT_DPI;
    let dot = crate::units::POINTS_PER_INCH / dpi;
    for glyph in &mut shaped.glyphs {
      if glyph.x_advance_em <= 0.0 || text.get(glyph.text_range.clone()) == Some("\u{fe0f}") {
        continue;
      }
      let advance = gdi_device_ppem(glyph.font_size_pt, dpi).and_then(|ppem| {
        self.gdi_hinting_instances.advances(
          &shaped.font_faces[glyph.font_index],
          glyph.glyph_id,
          ppem,
          GdiTextHintingTarget::Mono,
        )
      });
      let dots = advance.map_or(
        glyph.x_advance_em * glyph.font_size_pt / dot,
        |(_, hinted)| hinted,
      );
      glyph.x_advance_em = dots.round() * dot / glyph.font_size_pt;
    }
    shaped.width_pt = shaped
      .glyphs
      .iter()
      .map(|glyph| glyph.x_advance_em * glyph.font_size_pt)
      .sum();
  }

  /// GDI's upright CJK origin relative to the rotated horizontal baseline.
  /// HarfRust owns vmtx/VORG and variation/GSUB positioning. OS/2 defines the
  /// ideographic em-box bottom through sTypoDescender; Wine's vertical GDI
  /// compute_metrics uses that separate outline metric for the cross axis.
  pub(crate) fn word_upright_glyph_offset(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<(f32, f32)> {
    let runs = self.fonts.shape_vertical_text_runs(text, style)?;
    let run = runs.first()?;
    let glyph = run.glyphs.first()?;
    let face = self.fonts.font_face_data(&run.font_id)?;
    let font = FontRef::from_index(face.data.as_slice(), face.index).ok()?;
    let units = f64::from(font.head().ok()?.units_per_em());
    if units == 0.0 || run.font_size_pt.0 <= 0.0 {
      return None;
    }
    let coords = face.location().coords();
    let mut descent = f64::from(font.os2().ok()?.s_typo_descender());
    if let Ok(mvar) = font.mvar() {
      descent += f64::from(mvar.metric_delta(Tag::new(b"hdsc"), coords)?.to_f32());
    }
    let pixels = (f64::from(run.font_size_pt.0) * 600.0 / 72.0).round();
    let cross = (descent * pixels / units).round();
    let inline = (-f64::from(glyph.y_offset_pt) / f64::from(run.font_size_pt.0) * pixels).round();
    Some((
      (cross * 72.0 / 600.0) as f32,
      (inline * 72.0 / 600.0) as f32,
    ))
  }

  /// Lower a vertically upright Word font to its physical paint axes.
  /// Native rightVertical ruby EMFs retain the horizontal LOGFONT width;
  /// its glyph origin is upright, so that width scales page Y. The PDF font
  /// height is rounded on the printer grid and X uses the inverse serialized
  /// ratio. Keep this separate from the column's logical advance/line box.
  pub(crate) fn word_upright_paint_style(
    &mut self,
    text: &str,
    style: &crate::model::TextStyle,
  ) -> Option<crate::model::TextStyle> {
    let shaped = self.shape_text(text, style)?;
    let glyph = shaped.glyphs.first()?;
    let face = shaped.font_faces.get(glyph.font_index)?;
    let percent = style.wordprocessing_font_width_percent.unwrap_or(100);
    let ratio =
      crate::common::wordprocessing_device::font_width_ratio(face, glyph.font_size_pt, percent)?
        * f64::from(style.horizontal_scale.unwrap_or(1.0))
        / (f64::from(percent) / 100.0);
    if !ratio.is_finite() || ratio <= 0.0 {
      return None;
    }
    let pixels = (f64::from(glyph.font_size_pt) * 600.0 / 72.0).round();
    let size = ((pixels * ratio).round().max(1.0) * 72.0 / 600.0) as f32;
    let mut paint = style.clone();
    paint.font_size_pt = size;
    paint.complex_font_size_pt = Some(size);
    paint.horizontal_scale =
      Some(crate::common::wordprocessing_device::serialize_font_width_ratio(ratio.recip()));
    paint.wordprocessing_font_width_percent = None;
    Some(paint)
  }

  pub(crate) fn kashida_opportunities(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Vec<kashida::KashidaOpportunity> {
    self
      .shape_text(text, style)
      .map_or_else(Vec::new, |shaped| {
        kashida::opportunities(text, &shaped, style)
      })
  }

  /// Modern Word's finite, non-emergency connection expansion capacity.
  /// Native LS ideal arrays use three natural spaces for Seen's first
  /// priority and half that amount for each eligible secondary connection.
  /// Ordinary spaces are counted separately by the line-fitting owner.
  pub(crate) fn modern_kashida_expansion_capacity(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> f32 {
    if text.is_ascii() || text.contains('\u{0640}') {
      return 0.0;
    }
    let Some(shaped) = self.shape_text(text, style) else {
      return 0.0;
    };
    let positions = kashida::modern_opportunities(text, &shaped, style);
    if positions.is_empty() {
      return 0.0;
    }
    let space = (f64::from(self.measure_text(" ", style)) * 4096.0).round() as i64;
    let reference = 3 * space;
    let secondary = (reference + 1) / 2;
    positions
      .iter()
      .map(|position| {
        let secondary = if position.modern_secondary {
          secondary
        } else {
          0
        };
        let primary = if position.priority == 7 { reference } else { 0 };
        secondary + primary
      })
      .sum::<i64>() as f32
      / 4096.0
  }

  pub(crate) fn modern_kashida_opportunities(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Vec<kashida::KashidaOpportunity> {
    self
      .shape_text(text, style)
      .map_or_else(Vec::new, |shaped| {
        kashida::modern_opportunities(text, &shaped, style)
      })
  }

  pub(crate) fn shape_text_with_features(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    features: &[FeatureValue<'_>],
  ) -> Option<ShapedText> {
    if text.is_empty() {
      return Some(ShapedText {
        glyphs: Vec::new(),
        font_faces: Vec::new(),
        width_pt: 0.0,
      });
    }

    let runs = self
      .fonts
      .shape_text_runs_with_features(text, style, features)?;
    shaped_text_from_runs(runs, |font_id| self.fonts.font_face_data(font_id))
      .map(|shaped| wordprocessingml_synthetic_bold_advances(text, shaped, style))
      .map(|shaped| kashida::expand(shaped, style))
  }

  /// Returns the integer device advances used by classic GDI for a simple
  /// one-glyph-per-character text run.
  ///
  /// TrueType `hdmx` records contain the hinted advance of every glyph at an
  /// exact integer ppem. When that optional table is absent, classic GDI still
  /// exposes an integer device width: Wine's `get_advance_metric` rounds the
  /// scaled advance up to the next 26.6 pixel boundary before
  /// `GetTextExtentExPoint` accumulates it. Complex clusters deliberately fall
  /// back to the normal shaping path.
  pub(crate) fn gdi_device_character_advances_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    device_dpi: f32,
  ) -> Option<Arc<[f32]>> {
    if text.is_empty()
      || !device_dpi.is_finite()
      || device_dpi <= 0.0
      || style.character_spacing_pt().abs() > f32::EPSILON
      || (style.horizontal_scale() - 1.0).abs() > f32::EPSILON
    {
      return None;
    }

    let shaped = self.shape_text(text, style)?;
    let character_indices = one_glyph_per_character_indices(text, &shaped.glyphs)?;

    let mut advances = vec![None; character_indices.len()];
    for (glyph, character_index) in shaped.glyphs.iter().zip(character_indices) {
      let face = shaped.font_faces.get(glyph.font_index)?;
      advances[character_index] = Some(gdi_device_glyph_advance_pt(glyph, face, device_dpi)?);
    }

    advances
      .into_iter()
      .collect::<Option<Vec<_>>>()
      .map(Arc::from)
  }

  /// Ideal and GDI Natural metrics for simple Word line-service characters.
  /// The caller balances a complete physical line before assigning cells;
  /// summing ordinary GDI widths loses Word's neighbouring-error carry.
  pub(crate) fn word_printer_character_metrics(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<Vec<(i32, i32)>> {
    if style.character_spacing_pt().abs() > f32::EPSILON {
      return None;
    }
    self.word_printer_character_metrics_with_tracking(text, style)
  }

  pub(crate) fn word_printer_character_metrics_with_tracking(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<Vec<(i32, i32)>> {
    use crate::common::wordprocessing_device::MAX_IDEAL_ADVANCE;

    let tracking = style.character_spacing_pt();
    let tracked = tracking.abs() > f32::EPSILON;
    if text.is_empty()
      || !tracking.is_finite()
      || (tracked && style.wordprocessing_measurement_profile() != Some((false, 100)))
      || (style.horizontal_scale() - 1.0).abs() > f32::EPSILON
    {
      return None;
    }
    let tracking_pixels = i32::try_from(crate::common::wordprocessing_device::source_coordinate(
      tracking,
    ))
    .ok()?;
    let shaped = self.shape_text(text, style)?;
    let indices = one_glyph_per_character_indices(text, &shaped.glyphs)?;
    let mut metrics = Vec::with_capacity(indices.len());
    for (index, (glyph, character_index)) in shaped.glyphs.iter().zip(indices).enumerate() {
      let source = text.get(glyph.text_range.clone())?;
      if index != character_index
        || glyph.x_offset_em != 0.0
        || glyph.y_offset_em != 0.0
        || source.chars().any(char::is_control)
        || matches!(source, "\u{2004}" | "\u{2006}" | "\u{2028}" | "\u{2029}")
      {
        return None;
      }
      let face = shaped.font_faces.get(glyph.font_index)?;
      if face.synthetic_bold || face.synthetic_italic {
        return None;
      }
      let ideal = (glyph.x_advance_em * glyph.font_size_pt * 4096.0).round();
      if !ideal.is_finite() || ideal < 0.0 || ideal > MAX_IDEAL_ADVANCE as f32 {
        return None;
      }
      // GDI Natural instances accept u16 ppem. The hdmx table's u8 size
      // limit belongs to that table, not to Word's printer character cells.
      let pixels = (glyph.font_size_pt * crate::units::OFFICE_FIXED_OUTPUT_DPI
        / crate::units::POINTS_PER_INCH)
        .round();
      if !(1.0..=f32::from(u16::MAX)).contains(&pixels) {
        return None;
      }
      let natural = if style.kerning_enabled() {
        let advance = if tracked {
          glyph.x_advance_em - tracking / glyph.font_size_pt
        } else {
          glyph.x_advance_em
        };
        self
          .word_natural_instances
          .positioned_advance(face, pixels as u16, advance)?
      } else {
        self
          .word_natural_instances
          .advance(face, pixels as u16, glyph.glyph_id)?
      };
      // Match PDF's existing Word Line Services path: shaping retains ideal
      // tracking, while the natural font gets an independently converted
      // printer contribution. Round neither through the realized font em.
      let natural = natural.checked_add(tracking_pixels)?;
      if natural < 0 {
        return None;
      }
      metrics.push((ideal as i32, natural));
    }
    Some(metrics)
  }

  /// DrawingML's simple glyph-path run uses rounded layout widths followed
  /// by a FLOAT printer carry. This is independent of Word Line Services.
  pub(crate) fn drawingml_printer_character_cells(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    allow_synthetic_bold: bool,
  ) -> Option<Vec<i32>> {
    if text.is_empty()
      || style.character_spacing_pt().abs() > f32::EPSILON
      || (style.horizontal_scale() - 1.0).abs() > f32::EPSILON
    {
      return None;
    }
    let shaped = self.shape_text(text, style)?;
    let indices = one_glyph_per_character_indices(text, &shaped.glyphs)?;
    // Script segmentation can retain several references to one physical
    // face (Cyrillic text, space, numero sign and digits). Those are one
    // DrawingML font run, so they must share the same fractional carry.
    let face = shaped.single_physical_face()?;
    if (face.synthetic_bold && (!allow_synthetic_bold || !style.wordprocessingml_font_slots()))
      || face.synthetic_italic
    {
      return None;
    }
    let font = FontRef::from_index(face.data.as_ref(), face.index).ok()?;
    if font.fvar().is_ok() {
      return None;
    }
    let units = f64::from(font.head().ok()?.units_per_em());
    if units <= 0.0 {
      return None;
    }
    let glyph_metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
    let mut cells = Vec::with_capacity(indices.len());
    let mut carry = 0.0_f32;
    for (index, (glyph, character)) in shaped.glyphs.iter().zip(indices).enumerate() {
      if index != character
        || glyph.x_offset_em != 0.0
        || glyph.y_offset_em != 0.0
        || text
          .get(glyph.text_range.clone())?
          .chars()
          .any(char::is_control)
      {
        return None;
      }
      // The legacy bold layout advance includes one design unit, already
      // present in shape_text's positioned advance. This is independent of
      // the synthesized contour. Native GFX input/cell/cursor observations
      // retain the same separately rounded width and kerning at 192/600 dpi.
      let design = f64::from(glyph_metrics.advance_width(GlyphId::new(glyph.glyph_id))?)
        + f64::from(u8::from(face.synthetic_bold));
      let positioned = (f64::from(glyph.x_advance_em) * units).round();
      let layout_scale = f64::from(glyph.font_size_pt) * 200.0 / units;
      // Native Monotype Corsiva/Calibri/Arial controls at 5.5/11/22pt
      // distinguish separate rounding of the base width and kerning from
      // rounding their sum. The latter changes Calibri's kerned 'о'.
      let layout = (design * layout_scale).round() + ((positioned - design) * layout_scale).round();
      let device = layout as f32 * (crate::units::OFFICE_FIXED_OUTPUT_DPI / 14_400.0);
      let total = device + carry;
      let rounded = total.round();
      if !rounded.is_finite() || rounded < 0.0 || rounded >= i32::MAX as f32 {
        return None;
      }
      carry = total - rounded;
      cells.push(rounded as i32);
    }
    Some(cells)
  }

  pub(crate) fn gdi_synthetic_bold_outline(
    &mut self,
    face: &FontFaceData,
    glyph: u32,
  ) -> Option<&kurbo::BezPath> {
    self.gdi_bold_outlines.get(face, glyph)
  }

  pub(crate) fn natural_symmetric_outline(
    &mut self,
    face: &FontFaceData,
    glyph: u32,
    ppem: f32,
  ) -> Option<kurbo::BezPath> {
    if face.synthetic_bold || face.synthetic_italic {
      return None;
    }
    let scaler = self
      .gdi_hinting_instances
      .natural_symmetric
      .entry((face.cache_key(), ppem.to_bits()))
      .or_insert_with(|| {
        emfsdk_render::GdiOutlineScaler::natural_symmetric(face.data.clone(), face.index, ppem)
      })
      .as_ref()?;
    gdi_outline::hinted_outline(scaler, glyph)
  }

  pub(crate) fn gdi_design_bold_outline(
    &mut self,
    face: &FontFaceData,
    font: &FontRef<'_>,
    glyph: u32,
  ) -> Option<&kurbo::BezPath> {
    if !face.synthetic_bold {
      return None;
    }
    self
      .gdi_design_bold_outlines
      .glyphs
      .entry((face.cache_key(), glyph))
      .or_insert_with(|| {
        let ppem = gdi_outline::bold_ppem(font.head().ok()?.units_per_em());
        let instance = self
          .gdi_hinting_instances
          .design_bold
          .entry(face.cache_key())
          .or_insert_with(|| {
            emfsdk_render::GdiOutlineScaler::monochrome(face.data.clone(), face.index, ppem)
          });
        gdi_outline::synthetic_bold(font, GlyphId::new(glyph), instance.as_ref())
      })
      .as_ref()
  }

  pub(crate) fn gdi_design_outline_hinting(
    &mut self,
    face: &FontFaceData,
    font: &FontRef<'_>,
  ) -> Option<&HintingInstance> {
    font.table_data(Tag::new(b"glyf"))?;
    self.gdi_hinting_instances.instance(
      font,
      (
        face.cache_key(),
        font.head().ok()?.units_per_em(),
        GdiTextHintingTarget::Mono,
      ),
    )
  }

  /// Excel's unrotated text uses hinted printer advances. A synthesized bold
  /// glyph gains one device dot even when its neighbours use a real bold face.
  pub(crate) fn excel_unrotated_character_advances_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<Arc<[f32]>> {
    if text.is_empty()
      || style.character_spacing_pt().abs() > f32::EPSILON
      || (style.horizontal_scale() - 1.0).abs() > f32::EPSILON
    {
      return None;
    }

    let shaped = self.shape_text(text, style)?;
    let character_indices = one_glyph_per_character_indices(text, &shaped.glyphs)?;
    let dpi = crate::units::OFFICE_FIXED_OUTPUT_DPI;
    let pixel_pt = crate::units::POINTS_PER_INCH / dpi;
    let mut advances = vec![None; character_indices.len()];
    for (glyph, character_index) in shaped.glyphs.iter().zip(character_indices) {
      let face = shaped.font_faces.get(glyph.font_index)?;
      if face.synthetic_bold {
        advances[character_index] = Some(gdi_device_glyph_advance_pt(glyph, face, dpi)? + pixel_pt);
        continue;
      }
      let ppem = gdi_device_ppem(glyph.font_size_pt, dpi)?;
      let (_, hinted) = self.gdi_hinting_instances.advances(
        face,
        glyph.glyph_id,
        ppem,
        GdiTextHintingTarget::Mono,
      )?;
      let device_pixels = hinted.round();
      if !device_pixels.is_finite() {
        return None;
      }
      advances[character_index] = Some(device_pixels * pixel_pt);
    }
    advances
      .into_iter()
      .collect::<Option<Vec<_>>>()
      .map(Arc::from)
  }

  /// A linked East Asian face supplies line and effect metrics as well
  /// as glyphs when PowerPoint cannot resolve a theme font.
  pub(crate) fn powerpoint_linked_family(
    &mut self,
    text: &str,
    style: &crate::model::TextStyle,
  ) -> Option<Arc<str>> {
    let runs = self.fonts.shape_text_runs(text, style)?;
    let first = runs.first()?;
    let family = first.diagnostics.fallback_runs.first()?.family.as_deref()?;
    runs
      .iter()
      .all(|run| run.font_id == first.font_id)
      .then(|| Arc::from(family))
  }

  pub(crate) fn same_powerpoint_paint_font(
    &mut self,
    left: &crate::model::TextStyle,
    right: &crate::model::TextStyle,
  ) -> bool {
    if left.drawingml_nominal_font_size_pt != right.drawingml_nominal_font_size_pt {
      return false;
    }
    let index = self.measure_style_index(left);
    self.measure_styles[index].matches(right)
  }

  pub(crate) fn powerpoint_wrap_width_pt(
    &mut self,
    text: &str,
    style: &crate::model::TextStyle,
  ) -> f32 {
    if text.is_empty() {
      return 0.0;
    }
    let latin = text.is_ascii()
      || text
        .chars()
        .all(|c| matches!(c.script(), Script::Latin | Script::Common));
    let rtl_script = (!latin)
      .then(|| {
        text
          .chars()
          .map(|c| c.script())
          .find(|script| matches!(script, Script::Hebrew | Script::Arabic))
      })
      .flatten()
      .filter(|&script| {
        text.chars().all(|c| {
          let current = c.script();
          current == script || matches!(current, Script::Latin | Script::Common | Script::Inherited)
        })
      });
    if style.symbol_font_family.is_some()
      || style.semantic_character_advances_pt.is_some()
      || !(latin || rtl_script.is_some())
    {
      return self.measure_text(text, style);
    }
    let nominal = style
      .drawingml_nominal_font_size_pt
      .unwrap_or(style.font_size_pt);
    let key = (self.measure_style_index(style), nominal.to_bits());
    if let Some(width) = self
      .powerpoint_wrap_widths
      .get(&key)
      .and_then(|widths| widths.get(text))
    {
      return *width;
    }
    // Wrapping and word placement use the same master grid. PDF glyph
    // positions subsequently round those word origins to printer dots.
    let width = if let Some(script) = rtl_script
      && style.character_spacing_pt == 0.0
      && style.horizontal_scale.unwrap_or(1.0) == 1.0
      && !style.small_caps
    {
      // Fit shaped RTL words at the layout em. Arabic uses the same
      // compatLnSpc-dependent width grid as the ordinary text formatter.
      let em = powerpoint_master_grid(nominal);
      let fractional = script == Script::Arabic && self.powerpoint_fractional_advances;
      self.shape_text(text, style).map(|shaped| {
        shaped
          .glyphs
          .iter()
          .map(|glyph| {
            let advance = glyph.x_advance_em * em;
            if fractional {
              (advance * POWERPOINT_TEXT_STEPS_PER_POINT).round() / POWERPOINT_TEXT_STEPS_PER_POINT
            } else {
              powerpoint_master_grid(advance)
            }
          })
          .sum()
      })
    } else {
      self
        .powerpoint_text_paint_advances_pt(text, 0, style, &mut Default::default())
        .map(|a| a.master_width_steps as f32 / POWERPOINT_TEXT_STEPS_PER_POINT)
    }
    .unwrap_or_else(|| self.measure_text(text, style));
    self
      .powerpoint_wrap_widths
      .entry(key)
      .or_default()
      .insert(Arc::from(text), width);
    width
  }

  /// PowerPoint places each word using master units (1/576 inch), then
  /// paints that word's glyphs on the 600-DPI printer. Native outlined
  /// words and their individual character bounds distinguish the two grids.
  pub(crate) fn powerpoint_text_paint_advances_pt(
    &mut self,
    text: &str,
    trailing_spaces: usize,
    style: &crate::model::TextStyle,
    cursor: &mut PowerPointTextAdvanceCursor,
  ) -> Option<PowerPointTextAdvances> {
    self.powerpoint_text_portion_advances_pt(
      text,
      trailing_spaces,
      style,
      cursor,
      std::iter::once(text),
      PowerPointAdvanceGrid::Printer,
    )
  }

  pub(crate) fn powerpoint_text_portion_advances_pt<'a>(
    &mut self,
    text: &str,
    trailing_spaces: usize,
    style: &crate::model::TextStyle,
    cursor: &mut PowerPointTextAdvanceCursor,
    portions: impl ExactSizeIterator<Item = &'a str>,
    grid: PowerPointAdvanceGrid,
  ) -> Option<PowerPointTextAdvances> {
    let tracking = style.character_spacing_pt;
    let small_caps_em = style
      .powerpoint_small_caps_nominal_size_pt()
      .map(|em| (em, crate::units::quantize_points_to_office_print_grid(em)));
    if (style.small_caps && (small_caps_em.is_none() || tracking != 0.0))
      || !tracking.is_finite()
      || style.horizontal_scale.unwrap_or(1.0) != 1.0
    {
      return None;
    }
    let shaped = self.shape_text(text, style)?;
    if shaped.glyphs.len() != text.chars().count() {
      return None;
    }
    // Legacy kern tables can split a pair adjustment across an advance
    // and the next glyph's origin. PowerPoint positions the complete pair.
    // Each painted portion is shaped independently, so subtract only the
    // origin adjustments that its own shaping will put back.
    let paint_offsets = if portions.len() > 1 && shaped.glyphs.iter().any(|g| g.x_offset_em != 0.0)
    {
      let mut offsets = Vec::with_capacity(shaped.glyphs.len());
      for portion in portions {
        let local = self.shape_text(portion, style)?;
        if local.glyphs.len() != portion.chars().count() {
          return None;
        }
        offsets.extend(
          local
            .glyphs
            .iter()
            .map(|glyph| glyph.x_offset_em * glyph.font_size_pt),
        );
      }
      offsets.resize(shaped.glyphs.len() + 1, 0.0);
      Some(offsets)
    } else {
      None
    };
    // A script change can start another shaping run of the same face.
    // Keep the printer cursor across those boundaries, including CJK.
    let font = shaped.single_physical_face()?;
    if font.synthetic_italic {
      return None;
    }
    let face = FontRef::from_index(&font.data, font.index).ok()?;
    let head = face.head().ok()?;
    let units = f32::from(head.units_per_em());
    let metrics = face.glyph_metrics(Size::unscaled(), LocationRef::default());
    let nominal = style
      .drawingml_nominal_font_size_pt
      .unwrap_or(style.font_size_pt);
    let master_em = powerpoint_master_grid(nominal);
    // The master measures widths on eighths of a point and pair kerning on
    // a 1/200 pt grid in the PowerPoint text range.
    const STEPS_PER_DOT: i64 = 24;
    const PRINTER_DOT: f32 = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
    // At word starts and when checking synthesized bold widths, an exact
    // 1023.5 printer dots rounds down and 1024.5 up. The threshold follows
    // the master line advance, independent of the text box position.
    let master_dot = |steps: i64| {
      let below_1024_dots = i64::from(steps < 1024 * STEPS_PER_DOT);
      (steps + STEPS_PER_DOT / 2 - below_1024_dots).div_euclid(STEPS_PER_DOT)
    };
    let nearest_dot = |steps: i64| (steps + STEPS_PER_DOT / 2).div_euclid(STEPS_PER_DOT);
    let tracking_steps = (tracking * POWERPOINT_TEXT_STEPS_PER_POINT).round() as i64;
    // Ordinary printed text rounds signed half dots away from zero.
    // The static 3-D text recorder rounds them toward zero.
    let rounding_bias = STEPS_PER_DOT / 2 - i64::from(style.drawingml_text_static3d.is_some());
    let tracking_dots =
      tracking_steps.signum() * ((tracking_steps.abs() + rounding_bias) / STEPS_PER_DOT);
    // PowerPoint measures the line on the master grid, but uses GDI's
    // exact hdmx cells on the printer. For example, at 58 ppem Times
    // New Roman 'n' and 'd' both measure half an em but print at 28 and
    // 29 dots. Load the matching record once per size, outside the loop.
    let device_widths = |size_pt| {
      let ppem = gdi_device_ppem(size_pt, crate::units::OFFICE_FIXED_OUTPUT_DPI)?;
      gdi_device_widths(&face, ppem)
    };
    let normal_widths = device_widths(style.font_size_pt);
    let caps_widths = small_caps_em.and_then(|(_, printer_em)| device_widths(printer_em));
    // Without LTSH, GDI uses a 26.6 cell only when instructions can
    // change the advance (head bit 4). Otherwise it rounds directly
    // from design units, e.g. Curlz MT 'E' at 217 ppem is 115 dots.
    let fixed_advance = head
      .flags()
      .contains(skrifa::raw::tables::head::Flags::INSTRUCTIONS_MAY_ALTER_ADVANCE_WIDTH)
      && face.table_data(Tag::new(b"LTSH")).is_none()
      && face.table_data(Tag::new(b"glyf")).is_some();
    let mut cells = text
      .char_indices()
      .zip(&shaped.glyphs)
      .enumerate()
      .map(|(i, ((start, character), glyph))| {
        if glyph.text_range != (start..start + character.len_utf8())
          || glyph.y_offset_em != 0.0
          || (tracking != 0.0 && glyph.x_advance_em <= 0.0)
        {
          return None;
        }
        let width = metrics.advance_width(GlyphId::new(glyph.glyph_id))?;
        let next_offset = shaped.glyphs.get(i + 1).map_or(0.0, |g| g.x_offset_em);
        let offset_change = next_offset - glyph.x_offset_em;
        let positioned = glyph.x_advance_em + offset_change - tracking / glyph.font_size_pt;
        let kern = (positioned * units).round() - width;
        // Small caps fit the line at the scaled authored em. Their rounded
        // glyph size determines the device cells used for paint.
        let master_em = small_caps_em
          .filter(|&(_, printer_em)| character.is_lowercase() && glyph.font_size_pt == printer_em)
          .map_or(master_em, |(em, _)| em);
        let kern_steps =
          (kern * master_em / units * POWERPOINT_TEXT_STEPS_PER_POINT).round() as i64;
        // The synthetic master glyph gains one font design unit before it
        // snaps to master steps. Its GDI device cell gains one printer dot.
        let master_design = width + f32::from(u8::from(font.synthetic_bold));
        let width_pt = master_design * master_em / units;
        // compatLnSpc selects the legacy per-glyph master grid for width as
        // well as line spacing. The other formatter retains design advances
        // for both wrapping and placement, with the same printer glyph cells.
        let master_width =
          if self.powerpoint_fractional_advances && grid == PowerPointAdvanceGrid::Printer {
            width_pt
          } else {
            powerpoint_master_grid(width_pt)
          };
        let master_steps = (master_width * POWERPOINT_TEXT_STEPS_PER_POINT).round() as i64
          + kern_steps
          + tracking_steps;
        let printer_width = if glyph.font_size_pt == style.font_size_pt {
          normal_widths
        } else {
          caps_widths
        };
        let glyph_dots = printer_width
          .and_then(|widths| widths.get(glyph.glyph_id as usize))
          .map_or_else(
            || {
              let ppem = (glyph.font_size_pt / PRINTER_DOT).round();
              let dots = width * ppem / units;
              if fixed_advance {
                ((dots * 64.0).round() / 64.0).round() as i64
              } else {
                (width * glyph.font_size_pt / units / PRINTER_DOT).round() as i64
              }
            },
            |&dots| i64::from(dots),
          );
        let dots =
          glyph_dots + nearest_dot(kern_steps) + i64::from(font.synthetic_bold) + tracking_dots;
        if tracking != 0.0 && (dots <= 0 || master_steps <= 0) {
          return None;
        }
        Some((
          dots,
          master_steps,
          paint_offsets
            .as_ref()
            .map_or(offset_change * glyph.font_size_pt, |offsets| {
              offsets[i + 1] - offsets[i]
            }),
          character,
        ))
      })
      .peekable();
    let mut master_cursor = cursor.master_steps;
    let aligned_count = shaped.glyphs.len().checked_sub(trailing_spaces)?;
    if grid == PowerPointAdvanceGrid::Master {
      // GFX places WordArt on its path with the master advance cells. Keep
      // those positions through glyph rotation and apply device rounding
      // when exporting the transformed outlines.
      let mut advances = Vec::with_capacity(shaped.glyphs.len());
      let mut master_width_steps = 0;
      for (index, cell) in cells.enumerate() {
        let (_, steps, offset_pt, _) = cell?;
        advances.push(steps as f32 / POWERPOINT_TEXT_STEPS_PER_POINT - offset_pt);
        if index < aligned_count {
          master_width_steps += steps;
        }
      }
      return Some(PowerPointTextAdvances {
        advances_pt: advances.into(),
        master_width_steps,
      });
    }
    let mut aligned_end = master_cursor;
    let mut printer_cursor = cursor.printer_dots;
    let mut advances = Vec::with_capacity(shaped.glyphs.len());
    while let Some(cell) = cells.next() {
      let (dots, steps, offset_pt, character) = cell?;
      master_cursor += steps;
      let mut next = printer_cursor + dots;
      if matches!(character, ' ' | '\u{a0}') {
        next = master_dot(master_cursor);
      } else {
        // On long words PowerPoint corrects one dot at a time. It pulls the
        // current boundary back once it leads by four rounded dots. It adds a
        // dot before the next cell if that cell would finish six dots behind.
        let drift = next * STEPS_PER_DOT - master_cursor;
        let (next_dots, next_steps) = cells
          .peek()
          .copied()
          .flatten()
          .map_or((0, 0), |(d, s, _, _)| (d, s));
        let following_drift = next_dots * STEPS_PER_DOT - next_steps;
        let leading_dots = if font.synthetic_bold {
          // Each synthesized glyph gains a printer dot. Limit the lead to
          // three dots and take one off this boundary early if the next
          // glyph would put the recorder five dots ahead of the master.
          let lead = next - master_dot(master_cursor);
          let following_lead = next + next_dots - master_dot(master_cursor + next_steps);
          (lead - 3).max(i64::from(following_lead >= 5))
        } else {
          i64::from(drift > 3 * STEPS_PER_DOT + STEPS_PER_DOT / 2)
        };
        if leading_dots > 0 {
          next -= leading_dots;
        } else if drift + following_drift <= -(5 * STEPS_PER_DOT + STEPS_PER_DOT / 2) {
          next += 1;
        }
      }
      advances.push((next - printer_cursor) as f32 * PRINTER_DOT - offset_pt);
      if advances.len() == aligned_count {
        aligned_end = master_cursor;
      }
      printer_cursor = next;
    }
    let master_width_steps = aligned_end - cursor.master_steps;
    cursor.master_steps = master_cursor;
    cursor.printer_dots = printer_cursor;
    Some(PowerPointTextAdvances {
      advances_pt: advances.into(),
      master_width_steps,
    })
  }

  fn excel_outline_character_advances_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    device_width: impl Fn(f32, f32, f32) -> f32,
  ) -> Option<Arc<[f32]>> {
    if text.is_empty()
      || style.character_spacing_pt().abs() > f32::EPSILON
      || (style.horizontal_scale() - 1.0).abs() > f32::EPSILON
    {
      return None;
    }
    let shaped = self.shape_text(text, style)?;
    if shaped.font_faces.iter().any(|face| face.synthetic_bold) {
      return None;
    }
    let character_indices = one_glyph_per_character_indices(text, &shaped.glyphs)?;
    let pixel_pt = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
    let mut advances = vec![None; character_indices.len()];
    for (glyph, character_index) in shaped.glyphs.iter().zip(character_indices) {
      let device_pixels = device_width(glyph.x_advance_em, glyph.font_size_pt, pixel_pt);
      if !device_pixels.is_finite() {
        return None;
      }
      advances[character_index] = Some(device_pixels * pixel_pt);
    }
    advances
      .into_iter()
      .collect::<Option<Vec<_>>>()
      .map(Arc::from)
  }

  /// For a quarter turn Excel fits the line with hinted horizontal widths,
  /// then paints each glyph from its own sixteenth-dot outline advance.
  pub(crate) fn excel_quarter_turn_advances_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<Arc<[f32]>> {
    self.excel_outline_character_advances_pt(text, style, |advance, size, dot| {
      let ppem = (size / dot).round();
      ((advance * ppem * 16.0).round() / 16.0).round()
    })
  }

  /// The worksheet text pen aligns the line with printer cells. Within a
  /// word each outlined glyph advances by whole dots. After a space the
  /// next word starts at the rounded cumulative typographic position.
  pub(crate) fn worksheet_wordart_advances(
    &mut self,
    text: &str,
    style: &crate::model::TextStyle,
  ) -> Option<(f32, Arc<[f32]>)> {
    let shaped = self.shape_text(text, style)?;
    if shaped.glyphs.len() != text.chars().count() {
      return None;
    }
    let mut natural = 0.0;
    let mut painted = 0.0;
    let mut line_width = 0.0;
    let mut advances = Vec::with_capacity(shaped.glyphs.len());
    for ((offset, ch), glyph) in text.char_indices().zip(&shaped.glyphs) {
      if glyph.text_range != (offset..offset + ch.len_utf8()) {
        return None;
      }
      let width = glyph.x_advance_em * glyph.font_size_pt;
      let cell = crate::units::quantize_points_to_office_print_grid(width);
      line_width += cell;
      natural += width;
      let next = if ch == ' ' {
        crate::units::quantize_points_to_office_print_grid(natural)
      } else {
        painted + cell
      };
      advances.push(next - painted);
      painted = next;
    }
    Some((line_width, advances.into()))
  }

  /// Returns the largest digit advance of Excel's realized cell font.
  ///
  /// A worksheet reuses this metric for every cell and continuation page.
  /// Cache it by the same complete font/shaping key as natural text widths,
  /// rather than shaping the ten digits again for each cell.
  pub(crate) fn excel_cell_digit_width_pt(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<f32> {
    let style_index = self.measure_style_index(style);
    let cacheable = style.kashida_expansions().is_empty();
    if cacheable && let Some(width) = self.excel_cell_digit_widths.get(&style_index) {
      return *width;
    }
    let width = self
      .excel_outline_character_advances_pt("0123456789", style, |advance, size, dot| {
        (advance * size / dot).round()
      })
      .map(|advances| advances.iter().copied().fold(0.0_f32, f32::max));
    if cacheable {
      self.excel_cell_digit_widths.insert(style_index, width);
    }
    width
  }

  /// Returns the quarter-digit inset of Excel's realized cell font.
  pub(crate) fn excel_cell_text_inset_pt(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<f32> {
    let dot = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
    self
      .excel_cell_digit_width_pt(style)
      .map(|width| (width / (4.0 * dot)).ceil() * dot)
  }

  /// The rotated alignment box uses the horizontal printer extent, with
  /// quarter-digit insets on both sides and one final device pixel. This is
  /// distinct from the projected advances used to paint the same run.
  pub(crate) fn excel_rotated_layout_extents_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    degrees: f32,
  ) -> Option<(f32, f32)> {
    let pixel = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
    let mut extent = |value: &str| {
      // Quarter turns keep the horizontal printer's hinted integer widths.
      // Rounding up unhinted outlines can move a whole word to a new line.
      if degrees.abs() == 90.0
        && let Some(advances) = self.excel_unrotated_character_advances_pt(value, style)
      {
        return Some(advances.iter().sum::<f32>());
      }
      self.excel_gdi_text_extent_pt(value, style, crate::units::OFFICE_FIXED_OUTPUT_DPI)
    };
    let width = extent(text)?;
    let digit = extent("0")?;
    let padding = (2.0 * ((digit / pixel).round() / 4.0).ceil() + 1.0) * pixel;
    Some((width, padding))
  }

  pub(crate) fn excel_gdi_text_extent_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    dpi: f32,
  ) -> Option<f32> {
    let advances = self.gdi_device_character_advances_pt(text, style, dpi)?;
    let shaped = self.shape_text(text, style)?;
    let pixel = crate::units::POINTS_PER_INCH / dpi;
    let mut width = advances.iter().sum::<f32>();
    for glyph in &shaped.glyphs {
      if shaped.font_faces.get(glyph.font_index)?.synthetic_bold {
        width += pixel;
      }
    }
    Some(width)
  }

  /// Excel projects the integer advances of a slanted printer-font run onto
  /// the device grid before emitting its PDF/XPS glyph positions. Off-axis
  /// fonts retain fractional outline widths instead of horizontal hdmx widths.
  pub(crate) fn excel_oblique_text_layout(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    degrees: f32,
    edit_after_break: bool,
  ) -> Option<ExcelObliqueTextLayout> {
    let angle = degrees.abs() % 90.0;
    if !angle.is_finite() || angle <= f32::EPSILON {
      return None;
    }
    let dpi = crate::units::OFFICE_FIXED_OUTPUT_DPI;
    let shaped = self.shape_text(text, style)?;
    let indices = one_glyph_per_character_indices(text, &shaped.glyphs)?;
    let mut widths = vec![0.0_f64; indices.len()];
    let mut extent_dots = 0.0_f64;
    for (glyph, index) in shaped.glyphs.iter().zip(indices) {
      let face = shaped.font_faces.get(glyph.font_index)?;
      // GDI's off-axis ABC widths use sixteenth-pixel outline advances and
      // one extra pixel for synthesized bold. Native SimSun/SimHei and Arial
      // printer-DC controls distinguish this from integer hinted widths.
      let ppem = (glyph.font_size_pt * dpi / crate::units::POINTS_PER_INCH).round();
      let natural = glyph.x_advance_em as f64 * ppem as f64;
      let overhang = if face.synthetic_bold { 1.0 } else { 0.0 };
      extent_dots += natural + overhang;
      widths[index] = (natural * 16.0).ceil() / 16.0 + overhang;
    }
    let (sin, cos) = angle.to_radians().sin_cos();
    let mut cumulative = 0.0_f64;
    let mut previous = 0.0_f64;
    let advances = widths
      .into_iter()
      .map(|width| {
        let advance = if edit_after_break {
          // An edit portion following the retained zero-advance LF uses
          // individually truncated device advances. The XPS indices for
          // Calibri World, Hell and repeated letters expose the difference.
          width.floor() as f32
        } else {
          cumulative += width;
          let rounded = cumulative.round();
          let advance = (rounded - previous) as f32;
          previous = rounded;
          advance
        };
        let x = (advance * cos).trunc();
        let y = (advance * sin).trunc();
        // Office's XPS Indices expose fifth-pixel distances after the
        // integer projection. Keep f32 angles: at 60 degrees the cosine
        // lies just below one half, which decides the device truncation.
        let projected = (x.hypot(y) * 5.0).trunc() / 5.0;
        projected * crate::units::POINTS_PER_INCH / dpi
      })
      .collect::<Vec<_>>();
    Some(ExcelObliqueTextLayout {
      extent_dots: extent_dots.round() as f32,
      advances_pt: Arc::from(advances),
    })
  }

  /// Returns both the shaped and unpositioned GDI-compatible hinted extents.
  ///
  /// Classic GDI accumulates hinted 26.6 advances and rounds the complete
  /// extent; Skrifa exposes the adjusted advances through its TrueType hinter.
  /// `GetTextExtentPoint32W` accumulates the hinted advance of each
  /// character without applying the pairs exposed by `GetKerningPairsW`.
  /// DrawingML paint can independently enable kerning, so callers that model
  /// a GDI measurement rectangle need both widths.
  pub(crate) fn gdi_hinted_text_extents_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    device_dpi: f32,
  ) -> Option<GdiHintedTextExtents> {
    self.gdi_text_extents_pt(text, style, device_dpi, GdiTextHintingTarget::Smooth)
  }

  /// Classic printer GDI retains integer device metrics, including hdmx
  /// records. Skrifa's default smooth target enables backward compatibility
  /// and can deliberately ignore those records; it is a separate producer.
  pub(crate) fn gdi_printer_text_extents_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    device_dpi: f32,
  ) -> Option<GdiHintedTextExtents> {
    self.gdi_text_extents_pt(text, style, device_dpi, GdiTextHintingTarget::Mono)
  }

  fn gdi_text_extents_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    device_dpi: f32,
    target: GdiTextHintingTarget,
  ) -> Option<GdiHintedTextExtents> {
    if text.is_empty() {
      return Some(GdiHintedTextExtents {
        positioned_width_pt: 0.0,
        unpositioned_width_pt: 0.0,
      });
    }
    if !device_dpi.is_finite()
      || device_dpi <= 0.0
      || style.character_spacing_pt().abs() > f32::EPSILON
      || (style.horizontal_scale() - 1.0).abs() > f32::EPSILON
    {
      return None;
    }

    let style_index = self.measure_style_index(style);
    let device_key = (device_dpi.to_bits(), target);
    if let Some(cached) = self.gdi_hinted_extents[style_index]
      .get(&device_key)
      .and_then(|extents| extents.get(text))
    {
      return *cached;
    }

    let extent = self.compute_gdi_hinted_text_extents_pt(text, style, device_dpi, target);
    let text_key = self.measure_widths[style_index]
      .get_key_value(text)
      .map_or_else(|| Arc::from(text), |(text, _)| text.clone());
    self.gdi_hinted_extents[style_index]
      .entry(device_key)
      .or_default()
      .insert(text_key, extent);
    extent
  }

  fn compute_gdi_hinted_text_extents_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    device_dpi: f32,
    target: GdiTextHintingTarget,
  ) -> Option<GdiHintedTextExtents> {
    let shaped = self.shape_text(text, style)?;
    if shaped.font_faces.iter().any(|face| face.synthetic_bold) {
      return None;
    }
    one_glyph_per_character_indices(text, &shaped.glyphs)?;

    let points_per_device_pixel = crate::units::POINTS_PER_INCH / device_dpi;
    let mut positioned_width_pt = shaped.width_pt;
    let mut unpositioned_width_pt = 0.0;
    for glyph in &shaped.glyphs {
      let ppem = gdi_device_ppem(glyph.font_size_pt, device_dpi)?;
      let face = shaped.font_faces.get(glyph.font_index)?;
      let (unhinted_advance, hinted_advance) =
        self
          .gdi_hinting_instances
          .advances(face, glyph.glyph_id, ppem, target)?;
      positioned_width_pt += (hinted_advance - unhinted_advance) * points_per_device_pixel;
      unpositioned_width_pt += hinted_advance * points_per_device_pixel;
    }
    let positioned_device_pixels = positioned_width_pt / points_per_device_pixel;
    let unpositioned_device_pixels = unpositioned_width_pt / points_per_device_pixel;
    (positioned_device_pixels.is_finite() && unpositioned_device_pixels.is_finite()).then_some(
      GdiHintedTextExtents {
        positioned_width_pt: positioned_device_pixels.round() * points_per_device_pixel,
        unpositioned_width_pt: unpositioned_device_pixels.round() * points_per_device_pixel,
      },
    )
  }

  /// Returns a uniform spacing adjustment when classic GDI's hinted device
  /// advances differ from the shaped advances by the same amount for every
  /// character. Proportional differences, clusters, and fonts without an
  /// exact `hdmx` record deliberately remain on the normal shaping path.
  pub(crate) fn gdi_uniform_device_character_spacing_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    device_dpi: f32,
  ) -> Option<f32> {
    let device_advances = self.gdi_device_character_advances_pt(text, style, device_dpi)?;
    let shaped = self.shape_text(text, style)?;
    let character_indices = one_glyph_per_character_indices(text, &shaped.glyphs)?;
    let mut natural_advances = vec![None; character_indices.len()];
    for (glyph, character_index) in shaped.glyphs.iter().zip(character_indices) {
      natural_advances[character_index] = Some(glyph.x_advance_em * glyph.font_size_pt);
    }
    let natural_advances = natural_advances.into_iter().collect::<Option<Vec<_>>>()?;
    uniform_character_spacing_from_advances(&natural_advances, &device_advances)
  }

  /// Classic GDI adds one device pixel to each synthesized-bold advance.
  /// Keep this worksheet adjustment separate from consumers that supply
  /// their own positioned glyph advances or use outline measurements.
  pub(crate) fn gdi_synthetic_bold_character_spacing_pt(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    device_dpi: f32,
  ) -> Option<f32> {
    if text.is_empty() || !style.bold() {
      return None;
    }
    let shaped = self.shape_text(text, style)?;
    if shaped.font_faces.is_empty() || !shaped.font_faces.iter().all(|face| face.synthetic_bold) {
      return None;
    }
    let character_indices = one_glyph_per_character_indices(text, &shaped.glyphs)?;
    let mut natural_advances = vec![0.0; character_indices.len()];
    for (glyph, index) in shaped.glyphs.iter().zip(character_indices) {
      natural_advances[index] = glyph.x_advance_em * glyph.font_size_pt;
    }
    let device_advances = self.gdi_device_character_advances_pt(text, style, device_dpi)?;
    let bold_advances = device_advances
      .iter()
      .map(|advance| advance + crate::units::POINTS_PER_INCH / device_dpi)
      .collect::<Vec<_>>();
    uniform_character_spacing_from_advances(&natural_advances, &bold_advances)
  }

  pub fn vertical_metrics(&mut self, style: &(impl FontStyleRef + ?Sized)) -> TextVerticalMetrics {
    self
      .fonts
      .vertical_metrics(style)
      .map(text_vertical_metrics_from_font_metrics)
      .unwrap_or_else(|| approximate_vertical_metrics(style.font_size_pt()))
  }

  /// Classic GDI's printer cell, with external leading above the baseline.
  /// VDMX owns hinted Windows ascent/descent; without a matching record GDI
  /// rounds the two OS/2 Windows metrics independently at the realized ppem.
  /// This is distinct from the unhinted line metrics used by ordinary flow.
  pub(crate) fn gdi_printer_line_metrics(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    dpi: f32,
  ) -> Option<(f32, f32)> {
    self
      .gdi_printer_cell_metrics(text, style, dpi)
      .map(|cell| (cell.ascent_with_leading_pt, cell.descent_pt))
  }

  pub(crate) fn gdi_printer_cell_metrics(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    dpi: f32,
  ) -> Option<GdiPrinterCellMetrics> {
    let shaped = self.shape_text(text, style)?;
    let charset = match style.font_charset() {
      Some(ooxmlsdk_fonts::FontCharset::Symbol) => 2,
      None | Some(ooxmlsdk_fonts::FontCharset::Ansi | ooxmlsdk_fonts::FontCharset::Other(1)) => 0,
      Some(_) => 1,
    };
    let mut ascent = 0.0_f32;
    let mut raw_ascent = 0.0_f32;
    let mut descent = 0.0_f32;
    for (index, data) in shaped.font_faces.iter().enumerate() {
      let Some(glyph) = shaped.glyphs.iter().find(|glyph| glyph.font_index == index) else {
        continue;
      };
      let face = FontRef::from_index(data.data.as_slice(), data.index).ok()?;
      if face.fvar().is_ok() || data.synthetic_bold {
        return None;
      }
      let ppem = (glyph.font_size_pt * dpi / crate::units::POINTS_PER_INCH).round();
      if !ppem.is_finite() || !(1.0..=f32::from(u16::MAX)).contains(&ppem) {
        return None;
      }
      let ppem = ppem as u16;
      let units = f32::from(face.head().ok()?.units_per_em());
      if units == 0.0 {
        return None;
      }
      let os2 = face.os2().ok()?;
      let hhea = face.hhea().ok()?;
      let win_ascent = f32::from(os2.us_win_ascent());
      let win_descent = f32::from(os2.us_win_descent());
      let scale = |value: f32| (value * f32::from(ppem) / units).round();
      let leading = (f32::from(hhea.ascender().to_i16()) - f32::from(hhea.descender().to_i16())
        + f32::from(hhea.line_gap().to_i16())
        - win_ascent
        - win_descent)
        .max(0.0);
      let hinted = face.table_data(Tag::new(b"VDMX")).and_then(|table| {
        emfsdk_render::font::vdmx_vertical_device_metrics(table.as_bytes(), ppem, charset)
      });
      let (a, d) = hinted.map_or_else(
        || (scale(win_ascent), scale(win_descent)),
        |metrics| (metrics.ascent as f32, metrics.descent as f32),
      );
      ascent = ascent.max(a + scale(leading));
      raw_ascent = raw_ascent.max(a);
      descent = descent.max(d);
    }
    (ascent > 0.0).then_some(GdiPrinterCellMetrics {
      ascent_pt: raw_ascent * 72.0 / dpi,
      ascent_with_leading_pt: ascent * 72.0 / dpi,
      descent_pt: descent * 72.0 / dpi,
    })
  }

  pub(crate) fn vertical_metrics_for_script(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
    script: TextScript,
  ) -> TextVerticalMetrics {
    self
      .fonts
      .vertical_metrics_for_script(style, script)
      .or_else(|| self.fonts.vertical_metrics(style))
      .map(text_vertical_metrics_from_font_metrics)
      .unwrap_or_else(|| approximate_vertical_metrics(style.font_size_pt()))
  }

  pub fn vertical_metrics_for_text(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> TextVerticalMetrics {
    self
      .fonts
      .text_vertical_metrics(text, style)
      .or_else(|| self.fonts.vertical_metrics(style))
      .map(text_vertical_metrics_from_font_metrics)
      .unwrap_or_else(|| approximate_vertical_metrics(style.font_size_pt()))
  }

  pub(crate) fn realized_cjk_vertical_metrics_for_text(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<TextVerticalMetrics> {
    self
      .fonts
      .realized_cjk_vertical_metrics(text, style)
      .map(text_vertical_metrics_from_font_metrics)
  }

  pub fn text_decoration_metrics(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
  ) -> TextDecorationMetrics {
    self
      .fonts
      .decoration_metrics(style)
      .and_then(|metrics| {
        (metrics.underline_thickness_pt > f32::EPSILON
          && metrics.strikeout_thickness_pt > f32::EPSILON)
          .then_some(TextDecorationMetrics {
            underline_offset_pt: metrics.underline_offset_pt,
            underline_width_pt: metrics.underline_thickness_pt,
            strikethrough_offset_pt: metrics.strikeout_offset_pt,
            strikethrough_width_pt: metrics.strikeout_thickness_pt,
          })
      })
      .unwrap_or_else(|| approximate_decoration_metrics(style.font_size_pt()))
  }

  /// For East Asian faces Word uses the device cell even for Latin letters.
  /// The gap is ten twips plus 70% of the hinted descent. Word rounds the
  /// thickness (1/20 em) to whole twips before realizing it on the printer.
  pub fn wordprocessing_cjk_text_decoration_metrics(
    &mut self,
    text: &str,
    style: &impl FontStyleRef,
  ) -> TextDecorationMetrics {
    use crate::units::{
      OFFICE_FIXED_OUTPUT_DPI, POINTS_PER_INCH, quantize_points_to_office_print_grid,
      twips_to_points,
    };
    let mut metrics = self.text_decoration_metrics(style);
    let pixel = POINTS_PER_INCH / OFFICE_FIXED_OUTPUT_DPI;
    let descent = self
      .gdi_printer_cell_metrics(text, style, OFFICE_FIXED_OUTPUT_DPI)
      .map_or_else(
        || {
          let face = self.vertical_metrics(style);
          quantize_points_to_office_print_grid(
            face.windows_line_height_pt - face.baseline_offset_pt,
          )
        },
        |cell| cell.descent_pt,
      );
    let descent_pixels = (descent / pixel).round();
    metrics.underline_offset_pt = quantize_points_to_office_print_grid(twips_to_points(10.0))
      + (descent_pixels * 0.7).round() * pixel;
    metrics.underline_width_pt =
      quantize_points_to_office_print_grid(twips_to_points(style.font_size_pt().round()))
        .max(pixel);
    metrics
  }

  /// PowerPoint measures the underline with the East Asian font slot and
  /// keeps the whole band within the visible run's printer cell.
  pub fn powerpoint_text_decoration_metrics(
    &mut self,
    style: &impl FontStyleRef,
    cell_height_pt: f32,
  ) -> TextDecorationMetrics {
    use crate::units::{
      OFFICE_FIXED_OUTPUT_DPI, POINTS_PER_INCH, quantize_points_to_office_print_grid,
    };
    let mut metrics = self.text_decoration_metrics(style);
    if style.east_asia_font_family() != style.font_family()
      && let Some(east_asia) = self.fonts.east_asia_decoration_metrics(style)
      && east_asia.underline_thickness_pt > 0.0
    {
      metrics.underline_width_pt = east_asia.underline_thickness_pt;
      metrics.underline_offset_pt = east_asia.underline_offset_pt;
    }
    let pixel = POINTS_PER_INCH / OFFICE_FIXED_OUTPUT_DPI;
    let width = quantize_points_to_office_print_grid(metrics.underline_width_pt).max(pixel);
    let ppem = (style.font_size_pt() / pixel).round();
    if let Some(fraction) = self.windows_ascent_fraction(style, Some(ppem)) {
      let descent =
        cell_height_pt - quantize_points_to_office_print_grid(cell_height_pt * fraction);
      metrics.underline_offset_pt = metrics.underline_offset_pt.min((descent - width).max(0.0));
    }
    metrics.underline_width_pt = width;
    metrics
  }

  pub(crate) fn math_font_metrics(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
  ) -> MathFontMetrics {
    let fallback = MathFontMetrics::recommended(style.font_size_pt());
    self
      .fonts
      .with_cached_text_face(style, |face| {
        math_font_metrics_from_face(face, style.font_size_pt())
      })
      .flatten()
      .unwrap_or(fallback)
  }

  /// Read the selected face's source ink extents without shaping or copying
  /// its font bytes. Legacy EQ assembly overlaps use these design bounds,
  /// independently of the GDI cell used to place the pieces.
  pub(crate) fn font_character_ink_extents(
    &mut self,
    character: char,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<(f32, f32)> {
    self
      .fonts
      .with_cached_text_face(style, |data| {
        let font = FontRef::from_index(data.data.as_slice(), data.index).ok()?;
        let glyph = font.charmap().map(character)?;
        let bounds = font
          .glyph_metrics(Size::new(style.font_size_pt()), LocationRef::default())
          .bounds(glyph)?;
        Some((bounds.y_max, -bounds.y_min))
      })
      .flatten()
  }

  /// Legacy Word's first justification level expands a blank up to the
  /// selected face's OS/2 average character width. This is an expansion hint,
  /// not a replacement for the blank's actual glyph advance.
  pub(crate) fn legacy_word_space_expansion_capacity(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<f32> {
    let (space, average, _) = self.legacy_word_space_metrics(style)?;
    Some((average - space).max(0.0))
  }

  /// The minimum belongs to the blank's formatting portion. Ordinary Western
  /// spaces use half the selected face's OS/2 average. In documents using
  /// East Asian width balancing, Word uses a quarter em. A resolved Times
  /// New Roman balancing reference retains the Western minimum.
  pub(crate) fn legacy_word_space_contraction_capacity(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<f32> {
    // The importer marks source blanks that own a balanced character cell.
    // Word keeps those cells fixed while contracting ordinary Western spaces
    // on the same line, including when a formatting run separates the blank.
    if style.wordprocessingml_balanced_space_portion() {
      return Some(0.0);
    }
    let (space, average, em) = self.legacy_word_space_metrics(style)?;
    let balanced = style.wordprocessingml_balance_single_byte_double_byte_width()
      && !style
        .wordprocessingml_balance_reference_font_family()
        .is_some_and(crate::fonts::is_word_default_space_reference);
    let minimum = if balanced { em * 0.25 } else { average * 0.5 };
    let pitch = style.character_spacing_pt();
    // The blank itself receives the full pitch. Only the capacity above
    // the tracked minimum is available for an additional word on this line.
    let minimum = crate::fonts::wordprocessing_tracked_quarter_cell(minimum, pitch, balanced);
    Some((space + pitch - minimum).max(0.0))
  }

  fn legacy_word_space_metrics(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<(f32, f32, f32)> {
    let shaped = self.shape_text(" ", style)?;
    let glyph = shaped.glyphs.first()?;
    let face = shaped.font_faces.get(glyph.font_index)?;
    let font = FontRef::from_index(face.data.as_ref(), face.index).ok()?;
    let size = Size::new(glyph.font_size_pt);
    let location = LocationRef::default();
    let average = font.metrics(size, location).average_width?;
    let space = font
      .glyph_metrics(size, location)
      .advance_width(GlyphId::new(glyph.glyph_id))?;
    Some((
      space * style.horizontal_scale(),
      average * style.horizontal_scale(),
      glyph.font_size_pt * style.horizontal_scale(),
    ))
  }

  pub fn baseline_offset_in_line(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
    line_height_pt: f32,
  ) -> f32 {
    baseline_offset_in_line_from_metrics(self.line_vertical_metrics(style), style, line_height_pt)
  }

  pub fn baseline_offset_in_line_for_text(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    line_height_pt: f32,
  ) -> f32 {
    baseline_offset_in_line_from_metrics(
      self.line_vertical_metrics_for_text(text, style),
      style,
      line_height_pt,
    )
  }

  pub fn baseline_offset_in_line_with_windows_metrics(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
    line_height_pt: f32,
  ) -> f32 {
    baseline_offset_in_line_with_windows_metrics_from_metrics(
      self.line_vertical_metrics(style),
      style,
      line_height_pt,
    )
  }

  pub fn baseline_offset_in_line_with_windows_metrics_for_text(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    line_height_pt: f32,
  ) -> f32 {
    baseline_offset_in_line_with_windows_metrics_from_metrics(
      self.line_vertical_metrics_for_text(text, style),
      style,
      line_height_pt,
    )
  }

  pub fn inline_text_box_height(&mut self, style: &(impl FontStyleRef + ?Sized)) -> f32 {
    let automatic_escapement = style.automatic_escapement_font_sizes_pt().is_some();
    self.line_vertical_metrics(style).line_height_pt()
      + if automatic_escapement {
        0.0
      } else {
        style.baseline_shift_pt().abs()
      }
  }

  pub fn inline_text_box_height_for_text(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> f32 {
    let automatic_escapement = style.automatic_escapement_font_sizes_pt().is_some();
    self.line_text_height(text, style)
      + if automatic_escapement {
        0.0
      } else {
        style.baseline_shift_pt().abs()
      }
  }

  pub fn line_vertical_metrics(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
  ) -> TextVerticalMetrics {
    self.line_vertical_metrics_with_cell_rotation(style, false)
  }

  pub(crate) fn rotated_line_vertical_metrics(
    &mut self,
    text: Option<&str>,
    style: &(impl FontStyleRef + ?Sized),
  ) -> TextVerticalMetrics {
    match text {
      Some(text) => self.line_vertical_metrics_for_text_with_cell_rotation(text, style, true),
      None => self.line_vertical_metrics_with_cell_rotation(style, true),
    }
  }

  fn line_vertical_metrics_with_cell_rotation(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
    rotated: bool,
  ) -> TextVerticalMetrics {
    let metrics = if let Some((font_size_pt, complex_font_size_pt)) =
      style.automatic_escapement_font_sizes_pt()
    {
      self.font_line_vertical_metrics(
        None,
        &AutomaticEscapementMetricsStyle {
          style,
          font_size_pt,
          complex_font_size_pt,
        },
      )
    } else {
      self.font_line_vertical_metrics(None, style)
    };
    wordprocessingml_line_vertical_metrics(
      style,
      rotated_cell_font_metrics(style, metrics, rotated),
    )
  }

  pub(crate) fn wordprocessingml_paragraph_mark_line_metrics(
    &mut self,
    style: &(impl FontStyleRef + ?Sized),
  ) -> Option<TextVerticalMetrics> {
    if style.automatic_escapement_font_sizes_pt().is_some() {
      return None;
    }
    if let Some(logical) = self
      .fonts
      .wordprocessingml_default_charset_line_metrics(style, " ")
    {
      return Some(wordprocessingml_leading_metrics(
        style,
        text_vertical_metrics_from_font_metrics(logical),
      ));
    }
    if style.wordprocessingml_font_slots()
      && let Some(runs) = self.fonts.wordprocessingml_line_metric_runs(" ", style)
      && runs
        .iter()
        .any(|metrics| metrics.wordprocessingml_cjk_line_metrics)
    {
      // An empty Word paragraph still owns its mark's realized font line
      // cell. Native empty/visible DengXian, SimSun and Batang controls use
      // the same CJK side leading. Keep physical font geometry and automatic
      // escapement separate from this paragraph-mark layout API.
      return Some(combine_wordprocessingml_line_metric_runs(
        style, &runs, false,
      ));
    }
    None
  }

  pub fn line_vertical_metrics_for_text(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
  ) -> TextVerticalMetrics {
    self.line_vertical_metrics_for_text_with_cell_rotation(text, style, false)
  }

  fn line_vertical_metrics_for_text_with_cell_rotation(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    rotated: bool,
  ) -> TextVerticalMetrics {
    let metrics = self.unemphasized_line_vertical_metrics_for_text(text, style, rotated);
    if !style.wordprocessingml_font_slots() {
      return metrics;
    }
    let Some(emphasis) = style.wordprocessing_emphasis() else {
      return metrics;
    };
    if !text.chars().any(|character| !character.is_whitespace()) {
      return metrics;
    }
    wordprocessing_emphasis_line_metrics(metrics, emphasis.reserves_above())
  }

  fn unemphasized_line_vertical_metrics_for_text(
    &mut self,
    text: &str,
    style: &(impl FontStyleRef + ?Sized),
    rotated: bool,
  ) -> TextVerticalMetrics {
    if style.automatic_escapement_font_sizes_pt().is_none() {
      if let Some(logical) = self
        .fonts
        .wordprocessingml_default_charset_line_metrics(style, text)
      {
        return wordprocessingml_leading_metrics(
          style,
          rotated_cell_font_metrics(
            style,
            text_vertical_metrics_from_font_metrics(logical),
            rotated,
          ),
        );
      }
      let symbol_text = crate::fonts::wordprocessingml_symbol_metric_text(style, text);
      if (style.wordprocessingml_cjk_line_metrics() || symbol_text)
        && let Some(runs) = self.fonts.wordprocessingml_line_metric_runs(text, style)
        && (runs
          .iter()
          .any(|metrics| metrics.wordprocessingml_cjk_line_metrics)
          || (symbol_text && runs.windows(2).any(|pair| pair[0] != pair[1])))
      {
        // Word adjusts the line box of each selected face before combining
        // portions. Combining Calibri and Batang's raw ascent, descent and
        // gap first fabricates a taller font, then adds CJK leading to that
        // synthetic box. The resulting Korean mixed-script line is about
        // 1.7 pt too tall at 11 pt despite neither face needing that height.
        return combine_wordprocessingml_line_metric_runs(style, &runs, rotated);
      }
    }
    let metrics = if let Some((font_size_pt, complex_font_size_pt)) =
      style.automatic_escapement_font_sizes_pt()
    {
      let original = AutomaticEscapementMetricsStyle {
        style,
        font_size_pt,
        complex_font_size_pt,
      };
      // Automatic scripts keep the original logical font cell, including a
      // retained DEFAULT_CHARSET record's side leading. The reduced paint
      // size must neither shrink this cell nor discard its charset metadata.
      if let Some(logical) = self
        .fonts
        .wordprocessingml_default_charset_line_metrics(&original, text)
      {
        return wordprocessingml_leading_metrics(
          style,
          rotated_cell_font_metrics(
            style,
            text_vertical_metrics_from_font_metrics(logical),
            rotated,
          ),
        );
      }
      self.font_line_vertical_metrics(Some(text), &original)
    } else {
      self.font_line_vertical_metrics(Some(text), style)
    };
    if style.automatic_escapement_font_sizes_pt().is_none()
      && style.wordprocessingml_font_slots()
      && metrics.wordprocessingml_cjk_line_metrics
      && let Some(runs) = self.fonts.wordprocessingml_line_metric_runs(text, style)
    {
      // Word's CJK font line cell is independent of noLeading/useFELayout.
      // Native DengXian, SimSun and Batang controls retain their side leading
      // with either setting omitted, disabled or enabled, for Latin and CJK
      // text. Adjust each realized face before combining a mixed line. Keep
      // automatic escapement and the generic no-text metric API on their
      // established physical-metric paths.
      return combine_wordprocessingml_line_metric_runs(style, &runs, rotated);
    }
    wordprocessingml_line_vertical_metrics(
      style,
      rotated_cell_font_metrics(style, metrics, rotated),
    )
  }

  fn font_line_vertical_metrics(
    &mut self,
    text: Option<&str>,
    style: &(impl FontStyleRef + ?Sized),
  ) -> TextVerticalMetrics {
    self
      .fonts
      .line_vertical_metrics(text, style)
      .map(text_vertical_metrics_from_font_metrics)
      .unwrap_or_else(|| approximate_vertical_metrics(style.font_size_pt()))
  }

  fn line_text_height(&mut self, text: &str, style: &(impl FontStyleRef + ?Sized)) -> f32 {
    self
      .line_vertical_metrics_for_text(text, style)
      .line_height_pt()
  }
}

fn rotated_cell_font_metrics(
  style: &(impl FontStyleRef + ?Sized),
  mut metrics: TextVerticalMetrics,
  rotated: bool,
) -> TextVerticalMetrics {
  if rotated {
    // Native GetTextMetrics at 2048 ppem reports +32 units of ascent and
    // descent for rotated TrueType fonts, with unchanged external leading.
    // Word's rotated-cell controls apply this 1/64-em reserve before CJK
    // side leading and proportional spacing. Keep it outside the cached
    // physical metrics: shape stories and PDF glyph paint retain their own
    // coordinate owners.
    let font_size = style
      .automatic_escapement_font_sizes_pt()
      .map_or_else(|| style.font_size_pt(), |sizes| sizes.0);
    let padding = font_size * GDI_ROTATED_FONT_EM_PADDING;
    metrics.ascent_pt += padding;
    metrics.descent_pt += padding;
    metrics.windows_line_height_pt += padding * 2.0;
    metrics.baseline_offset_pt += padding;
    metrics.directwrite_baseline_offset_pt += padding;
  }
  metrics
}

fn wordprocessing_emphasis_line_metrics(
  mut metrics: TextVerticalMetrics,
  above: bool,
) -> TextVerticalMetrics {
  // VCL OutputDevice::ImplNewFont reserves one quarter of the natural line
  // cell. Word's 57 Native controls retain that owner independently of the
  // painted annotation font and of the paragraph line-spacing multiplier.
  let reserve = metrics.line_height_pt() * 0.25;
  if above {
    metrics.ascent_pt += reserve;
    metrics.baseline_offset_pt += reserve;
    metrics.directwrite_baseline_offset_pt += reserve;
  } else {
    metrics.descent_pt += reserve;
  }
  metrics.windows_line_height_pt += reserve;
  metrics
}

fn wordprocessingml_line_vertical_metrics(
  style: &(impl FontStyleRef + ?Sized),
  metrics: TextVerticalMetrics,
) -> TextVerticalMetrics {
  let metrics = wordprocessingml_leading_metrics(style, metrics);
  // Keep the physical font metrics available to callers that are sizing an
  // implicit paragraph mark, drawing, or other non-line geometry. Word's
  // DOC/DOCX CJK compatibility leading belongs to formatted text lines only.
  // In particular, tscp.docx selects an East Asian face for its legacy
  // automatic-superscript paragraph mark while its visible Latin line keeps
  // the unscaled paragraph-mark box.
  if !style.wordprocessingml_font_slots()
    || !style.wordprocessingml_cjk_line_metrics()
    || !metrics.wordprocessingml_cjk_line_metrics
  {
    return metrics;
  }

  wordprocessingml_side_leading(metrics)
}

fn combine_wordprocessingml_line_metric_runs(
  style: &(impl FontStyleRef + ?Sized),
  runs: &[ooxmlsdk_fonts::VerticalMetrics],
  rotated: bool,
) -> TextVerticalMetrics {
  let adjusted = runs
    .iter()
    .map(|metrics| {
      wordprocessingml_text_line_vertical_metrics(
        style,
        rotated_cell_font_metrics(
          style,
          text_vertical_metrics_from_font_metrics(*metrics),
          rotated,
        ),
      )
    })
    .collect::<Vec<_>>();
  let top = adjusted
    .iter()
    .map(|metrics| metrics.directwrite_baseline_offset_pt)
    .fold(0.0, f32::max);
  let bottom = adjusted
    .iter()
    .map(|metrics| (metrics.line_height_pt() - metrics.directwrite_baseline_offset_pt).max(0.0))
    .fold(0.0, f32::max);
  if let Some(dominant) = adjusted.iter().find(|metrics| {
    (metrics.directwrite_baseline_offset_pt - top).abs() < f32::EPSILON
      && (metrics.line_height_pt() - metrics.directwrite_baseline_offset_pt - bottom).abs()
        < f32::EPSILON
  }) {
    return *dominant;
  }
  TextVerticalMetrics {
    font_design_unit_pt: 0.0,
    ascent_pt: top,
    descent_pt: bottom,
    windows_line_height_pt: adjusted
      .iter()
      .map(|metrics| metrics.windows_line_height_pt())
      .fold(0.0, f32::max),
    line_gap_pt: 0.0,
    baseline_offset_pt: adjusted
      .iter()
      .map(|metrics| metrics.baseline_offset_pt)
      .fold(0.0, f32::max),
    directwrite_baseline_offset_pt: top,
    wordprocessingml_cjk_line_metrics: adjusted
      .iter()
      .any(|metrics| metrics.wordprocessingml_cjk_line_metrics),
  }
}

fn wordprocessingml_text_line_vertical_metrics(
  style: &(impl FontStyleRef + ?Sized),
  metrics: TextVerticalMetrics,
) -> TextVerticalMetrics {
  if style.wordprocessingml_font_slots() && metrics.wordprocessingml_cjk_line_metrics {
    wordprocessingml_side_leading(metrics)
  } else {
    wordprocessingml_leading_metrics(style, metrics)
  }
}

fn wordprocessingml_leading_metrics(
  style: &(impl FontStyleRef + ?Sized),
  mut metrics: TextVerticalMetrics,
) -> TextVerticalMetrics {
  if style.wordprocessingml_font_slots() && style.wordprocessingml_static_leading() {
    // ECMA-376 Part 4 §14.8.3.44 and MS-DOC Copts80.f2ptExtLeadingOnly.
    // Native Word keeps the font descent below the baseline and assigns
    // the rest of the fixed single-line cell above it.
    let em = style
      .automatic_escapement_font_sizes_pt()
      .map_or_else(|| style.font_size_pt(), |size| size.0);
    let height = em + 2.0;
    let descent =
      (metrics.line_height_pt() - metrics.directwrite_baseline_offset_pt).clamp(0.0, height);
    let ascent = height - descent;
    return TextVerticalMetrics {
      ascent_pt: ascent,
      descent_pt: descent,
      windows_line_height_pt: height,
      line_gap_pt: 0.0,
      baseline_offset_pt: ascent,
      directwrite_baseline_offset_pt: ascent,
      ..metrics
    };
  }
  if style.wordprocessingml_font_slots()
    && style.wordprocessingml_no_leading()
    && !metrics.wordprocessingml_cjk_line_metrics
  {
    // ECMA noLeading removes extra font leading from the formatted line.
    // Native mode14 font/spacing controls expose both the shorter line and
    // its earlier baseline. Exact/AtLeast frames keep their independent
    // height and descent; CJK side-leading controls remain unchanged.
    // Preserve the physical font ascent/descent and Windows alignment box.
    // hhea leading can already be inside the Windows line cell. Calibri's
    // native controls therefore retain its 2.6484pt hhea gap, whereas the
    // Serif faces omit their 0.5098pt external gap. The derived alignment
    // baseline separates that extra leading from the Windows box.
    let external = (metrics.directwrite_baseline_offset_pt - metrics.baseline_offset_pt)
      .max(0.0)
      .min(metrics.line_gap_pt);
    metrics.directwrite_baseline_offset_pt -= external;
    metrics.line_gap_pt -= external;
  }
  metrics
}

fn wordprocessingml_side_leading(mut metrics: TextVerticalMetrics) -> TextVerticalMetrics {
  // Word's CJK minimum cell pads the Windows ascent/descent, not hhea ink.
  // Yu Gothic/Mincho distinguish the two: even their large intrinsic gap
  // leaves the natural line shorter than this minimum. Native plain/ruby
  // controls share the same cell; retain any larger intrinsic line height.
  let required_side_leading_pt = wordprocessingml_cjk_side_leading_pt(
    metrics.windows_line_height_pt,
    metrics.font_design_unit_pt,
  );
  let minimum_line_height_pt = metrics.windows_line_height_pt + required_side_leading_pt * 2.0;
  let additional_side_leading_pt =
    ((minimum_line_height_pt - metrics.line_height_pt()) * 0.5).max(0.0);
  // Word centers a CJK face's external leading around its line baseline.
  // DirectWrite's unadjusted alignment baseline includes the full amount.
  // Native SimSun/SimHei/KaiTi and six counter-families distinguish this
  // half-gap from the independent CJK side leading and the line's height.
  let external_leading_above_pt = (metrics.directwrite_baseline_offset_pt
    - metrics.baseline_offset_pt)
    .max(0.0)
    .min(metrics.line_gap_pt)
    * 0.5;
  metrics.ascent_pt += additional_side_leading_pt;
  metrics.descent_pt += additional_side_leading_pt;
  metrics.windows_line_height_pt += additional_side_leading_pt * 2.0;
  metrics.baseline_offset_pt += additional_side_leading_pt;
  metrics.directwrite_baseline_offset_pt += additional_side_leading_pt - external_leading_above_pt;
  metrics
}

/// One side of Word's CJK font leading, rounded in the face's design grid.
/// Ordinary lines use two sides; emphasis annotation placement uses one.
pub fn wordprocessingml_cjk_side_leading_pt(ink_height_pt: f32, design_unit_pt: f32) -> f32 {
  if design_unit_pt.is_finite() && design_unit_pt > 0.0 {
    // Word rounds 15% of the font's design height before scaling it to
    // points. Native 256-UPEM faces use38 units per side, not38.4; Meiryo
    // and Malgun controls distinguish nearest-integer rounding from floor.
    // Recover the integral design height from cached scaled metrics, so
    // floating division cannot turn an exact half into the wrong integer.
    let design_height = (ink_height_pt / design_unit_pt).round();
    (design_height * 15.0 / 100.0).round() * design_unit_pt
  } else {
    ink_height_pt * WORDPROCESSINGML_CJK_SIDE_LEADING_RATIO
  }
}

fn text_vertical_metrics_from_font_metrics(
  metrics: ooxmlsdk_fonts::VerticalMetrics,
) -> TextVerticalMetrics {
  TextVerticalMetrics {
    font_design_unit_pt: metrics.font_design_unit_pt,
    ascent_pt: metrics.ascent_pt,
    descent_pt: metrics.descent_pt,
    windows_line_height_pt: metrics.windows_line_height_pt,
    line_gap_pt: metrics.line_gap_pt,
    baseline_offset_pt: metrics.baseline_offset_pt,
    directwrite_baseline_offset_pt: metrics.directwrite_baseline_offset_pt,
    wordprocessingml_cjk_line_metrics: metrics.wordprocessingml_cjk_line_metrics,
  }
}

fn gdi_device_ppem(font_size_pt: f32, device_dpi: f32) -> Option<u8> {
  let ppem = (font_size_pt * device_dpi / crate::units::POINTS_PER_INCH).round();
  (ppem.is_finite() && (1.0..=f32::from(u8::MAX)).contains(&ppem)).then_some(ppem as u8)
}

fn gdi_device_widths<'a>(font: &FontRef<'a>, ppem: u8) -> Option<&'a [u8]> {
  Some(font.hdmx().ok()?.record_for_size(ppem)?.widths)
}

fn gdi_device_glyph_advance_pt(
  glyph: &ShapedGlyph,
  face: &FontFaceData,
  device_dpi: f32,
) -> Option<f32> {
  let font = FontRef::from_index(face.data.as_ref(), face.index).ok()?;
  let ppem = gdi_device_ppem(glyph.font_size_pt, device_dpi)?;
  if glyph.x_advance_em == 1.0
    && let Some(width) = gdi_double_cell_width(&font, ppem)
  {
    return Some(width * crate::units::POINTS_PER_INCH / device_dpi);
  }
  let glyph_index = usize::try_from(glyph.glyph_id).ok()?;
  gdi_device_widths(&font, ppem)
    .and_then(|widths| widths.get(glyph_index).copied())
    .map(|width_px| gdi_device_advance_pt(width_px, device_dpi))
    .or_else(|| gdi_scaled_device_advance_pt(glyph.x_advance_em * glyph.font_size_pt, device_dpi))
}

fn gdi_device_advance_pt(width_px: u8, device_dpi: f32) -> f32 {
  f32::from(width_px) * crate::units::POINTS_PER_INCH / device_dpi
}

fn gdi_scaled_device_advance_pt(natural_advance_pt: f32, device_dpi: f32) -> Option<f32> {
  let device_advance = natural_advance_pt * device_dpi / crate::units::POINTS_PER_INCH;
  if !device_advance.is_finite() || device_advance < 0.0 {
    return None;
  }
  let nearest_device_pixel = device_advance.round();
  let integer_device_advance = if (device_advance - nearest_device_pixel).abs() <= 1.0e-4 {
    nearest_device_pixel
  } else {
    device_advance.ceil()
  };
  Some(integer_device_advance * crate::units::POINTS_PER_INCH / device_dpi)
}

fn uniform_character_spacing_from_advances(
  natural_advances: &[f32],
  device_advances: &[f32],
) -> Option<f32> {
  const UNIFORM_SPACING_EPSILON_PT: f32 = 1.0e-4;

  if natural_advances.len() < 2 || natural_advances.len() != device_advances.len() {
    return None;
  }
  let spacing = device_advances[0] - natural_advances[0];
  if !spacing.is_finite() || spacing.abs() <= UNIFORM_SPACING_EPSILON_PT {
    return None;
  }
  natural_advances
    .iter()
    .zip(device_advances)
    .all(|(natural, device)| {
      natural.is_finite()
        && device.is_finite()
        && ((device - natural) - spacing).abs() <= UNIFORM_SPACING_EPSILON_PT
    })
    .then_some(spacing)
}

fn math_font_metrics_from_face(face: &FontFaceData, font_size_pt: f32) -> Option<MathFontMetrics> {
  let font = FontRef::from_index(face.data.as_ref(), face.index).ok()?;
  let units_per_em = f32::from(font.head().ok()?.units_per_em()).max(1.0);
  let font_size_pt = font_size_pt.max(1.0);
  let mut fallback = MathFontMetrics::recommended(font_size_pt);
  let global_metrics = font.metrics(Size::new(font_size_pt), LocationRef::default());
  let x_height_pt = global_metrics
    .x_height
    .filter(|value| *value > 0.0)
    .unwrap_or(fallback.accent_base_height_pt);
  fallback.accent_base_height_pt = x_height_pt;
  fallback.flattened_accent_base_height_pt = global_metrics
    .cap_height
    .filter(|value| *value > 0.0)
    .unwrap_or(fallback.flattened_accent_base_height_pt);
  // OpenType's recommendations for the side-script ink constraints are
  // expressed in terms of the selected face's x-height. Complete a MATH-less
  // face from that authored metric rather than from the requested em size.
  fallback.subscript_top_max_pt = x_height_pt * 0.8;
  fallback.superscript_bottom_min_pt = x_height_pt * 0.25;
  fallback.superscript_bottom_max_with_subscript_pt = x_height_pt * 0.8;
  fallback.radical_display_style_vertical_gap_pt =
    fallback.radical_rule_thickness_pt + x_height_pt * 0.25;
  let Some(table) = font.table_data(Tag::new(b"MATH")) else {
    return Some(fallback);
  };
  let bytes = table.as_bytes();
  let constants_offset = usize::from(be_u16(bytes, 4)?);
  let scale = font_size_pt / units_per_em;
  let value = |index: usize| -> Option<f32> {
    be_i16(
      bytes,
      constants_offset.checked_add(8 + index.checked_mul(4)?)?,
    )
    .map(|value| f32::from(value) * scale)
  };
  let percentage = |offset: usize| -> Option<f32> {
    be_i16(bytes, constants_offset.checked_add(offset)?)
      .map(|value| f32::from(value) / 100.0)
      .filter(|value| *value > 0.0 && *value <= 1.0)
  };

  Some(MathFontMetrics {
    script_scale: percentage(0).unwrap_or(0.8),
    script_script_scale: percentage(2).unwrap_or(0.6),
    // Word selects display n-ary variants with delimitedSubFormulaMinHeight
    // (the third MathConstants field), not displayOperatorMinHeight (the
    // fourth field prescribed by OpenType).
    office_display_operator_min_height_pt: f32::from(be_u16(bytes, constants_offset + 4)?) * scale,
    math_leading_pt: value(0)?,
    axis_height_pt: value(1)?,
    accent_base_height_pt: value(2)?,
    flattened_accent_base_height_pt: value(3)?,
    subscript_shift_down_pt: value(4)?,
    subscript_top_max_pt: value(5)?,
    subscript_baseline_drop_min_pt: value(6)?,
    superscript_shift_up_pt: value(7)?,
    superscript_shift_up_cramped_pt: value(8)?,
    superscript_bottom_min_pt: value(9)?,
    superscript_baseline_drop_max_pt: value(10)?,
    sub_superscript_gap_min_pt: value(11)?,
    superscript_bottom_max_with_subscript_pt: value(12)?,
    space_after_script_pt: value(13)?,
    upper_limit_gap_min_pt: value(14)?,
    upper_limit_baseline_rise_min_pt: value(15)?,
    lower_limit_gap_min_pt: value(16)?,
    lower_limit_baseline_drop_min_pt: value(17)?,
    stack_top_shift_up_pt: value(18)?,
    stack_top_display_style_shift_up_pt: value(19)?,
    stack_bottom_shift_down_pt: value(20)?,
    stack_bottom_display_style_shift_down_pt: value(21)?,
    stack_gap_min_pt: value(22)?,
    stack_display_style_gap_min_pt: value(23)?,
    fraction_numerator_shift_up_pt: value(28)?,
    fraction_numerator_display_style_shift_up_pt: value(29)?,
    fraction_denominator_shift_down_pt: value(30)?,
    fraction_denominator_display_style_shift_down_pt: value(31)?,
    fraction_numerator_gap_min_pt: value(32)?,
    fraction_num_display_style_gap_min_pt: value(33)?,
    fraction_rule_thickness_pt: value(34)?.max(0.2),
    fraction_denominator_gap_min_pt: value(35)?,
    fraction_denom_display_style_gap_min_pt: value(36)?,
    skewed_fraction_horizontal_gap_pt: value(37)?,
    skewed_fraction_vertical_gap_pt: value(38)?,
    overbar_vertical_gap_pt: value(39)?,
    overbar_rule_thickness_pt: value(40)?.max(0.2),
    underbar_vertical_gap_pt: value(42)?,
    underbar_rule_thickness_pt: value(43)?.max(0.2),
    radical_vertical_gap_pt: value(45)?,
    radical_display_style_vertical_gap_pt: value(46)?,
    radical_rule_thickness_pt: value(47)?.max(0.2),
    radical_extra_ascender_pt: value(48)?,
    radical_kern_before_degree_pt: value(49)?,
    radical_kern_after_degree_pt: value(50)?,
    radical_degree_bottom_raise_percent: f32::from(be_u16(bytes, constants_offset + 212)?),
  })
}

fn be_u16(bytes: &[u8], offset: usize) -> Option<u16> {
  let value = bytes.get(offset..offset.checked_add(2)?)?;
  Some(u16::from_be_bytes([value[0], value[1]]))
}

fn be_i16(bytes: &[u8], offset: usize) -> Option<i16> {
  let value = bytes.get(offset..offset.checked_add(2)?)?;
  Some(i16::from_be_bytes([value[0], value[1]]))
}

fn baseline_offset_in_line_from_metrics(
  metrics: TextVerticalMetrics,
  style: &(impl FontStyleRef + ?Sized),
  line_height_pt: f32,
) -> f32 {
  let natural_height_pt = metrics.line_height_pt() + style.baseline_shift_pt().abs();
  let extra_leading_pt = (line_height_pt - natural_height_pt).max(0.0) / 2.0;
  extra_leading_pt + metrics.leading_above_pt() + metrics.ascent_pt - style.baseline_shift_pt()
}

pub(crate) fn baseline_offset_in_line_with_windows_metrics_from_metrics(
  metrics: TextVerticalMetrics,
  style: &(impl FontStyleRef + ?Sized),
  line_height_pt: f32,
) -> f32 {
  let natural_height_pt = metrics.line_height_pt() + style.baseline_shift_pt().abs();
  let extra_leading_pt = (line_height_pt - natural_height_pt).max(0.0) / 2.0;
  let baseline_offset_pt = if metrics.baseline_offset_pt > 0.0 {
    metrics.baseline_offset_pt
  } else {
    metrics.leading_above_pt() + metrics.ascent_pt
  };
  let fitted_baseline_pt =
    fit_windows_baseline_to_line(baseline_offset_pt, metrics.descent_pt, line_height_pt);
  if fitted_baseline_pt < baseline_offset_pt {
    fitted_baseline_pt - style.baseline_shift_pt()
  } else {
    extra_leading_pt + baseline_offset_pt - style.baseline_shift_pt()
  }
}

fn fit_windows_baseline_to_line(
  baseline_offset_pt: f32,
  descent_pt: f32,
  line_height_pt: f32,
) -> f32 {
  // OS/2 usWinAscent/usWinDescent are clipping extents and can exceed the
  // actual PowerPoint line box (Arial Black is a common example). PowerPoint
  // preserves their ascent/descent ratio while fitting that box, rather than
  // placing the raw clipping ascent below the next line.
  let windows_height_pt = baseline_offset_pt + descent_pt;
  if windows_height_pt > line_height_pt && windows_height_pt > f32::EPSILON {
    baseline_offset_pt * line_height_pt / windows_height_pt
  } else {
    baseline_offset_pt
  }
}

fn one_glyph_per_character_indices(text: &str, glyphs: &[ShapedGlyph]) -> Option<Vec<usize>> {
  let mut characters = text
    .char_indices()
    .enumerate()
    .map(|(index, (start, character))| ((start, start + character.len_utf8()), index))
    .collect::<HashMap<_, _>>();
  if glyphs.len() != characters.len() {
    return None;
  }
  glyphs
    .iter()
    .map(|glyph| characters.remove(&(glyph.text_range.start, glyph.text_range.end)))
    .collect()
}

pub fn measure_text(text: &str, style: &(impl FontStyleRef + ?Sized)) -> f32 {
  TextMetrics::new().measure_text(text, style)
}

pub fn shape_text(text: &str, style: &(impl FontStyleRef + ?Sized)) -> Option<ShapedText> {
  TextMetrics::new().shape_text(text, style)
}

fn wordprocessingml_synthetic_bold_advances(
  text: &str,
  mut shaped: ShapedText,
  style: &(impl FontStyleRef + ?Sized),
) -> ShapedText {
  if !style.wordprocessingml_font_slots()
    || !shaped.font_faces.iter().any(|face| face.synthetic_bold)
    || one_glyph_per_character_indices(text, &shaped.glyphs).is_none()
  {
    return shaped;
  }

  // Word obtains its independent-character ideal advances with a font at
  // design-unit height. GDI's extra synthetic-bold pixel consequently owns
  // one design unit, including on blanks. Pinned native MSLS input arrays
  // confirm this for 84 font/size/weight controls, with 256 and 2048 upem.
  // This is distinct from the 600-dpi advance and em/35 painted stroke.
  // Complex clusters retain their existing shaping measurements.
  let additions = shaped
    .font_faces
    .iter()
    .map(|face| {
      if !face.synthetic_bold {
        return 0.0;
      }
      FontRef::from_index(face.data.as_ref(), face.index)
        .ok()
        .and_then(|font| font.head().ok())
        .map(|head| head.units_per_em())
        .filter(|&upem| upem != 0)
        .map_or(0.0, |upem| style.horizontal_scale() / f32::from(upem))
    })
    .collect::<Vec<_>>();
  for glyph in &mut shaped.glyphs {
    if glyph.x_advance_em <= 0.0 {
      continue;
    }
    let addition = additions[glyph.font_index];
    glyph.x_advance_em += addition;
    shaped.width_pt += addition * glyph.font_size_pt;
  }
  shaped
}

fn shaped_text_from_runs(
  runs: Vec<ooxmlsdk_fonts::ShapedRun<'_, '_>>,
  mut font_face: impl FnMut(&ooxmlsdk_fonts::FontId) -> Option<FontFaceData>,
) -> Option<ShapedText> {
  let glyph_count = runs.iter().map(|run| run.glyphs.len()).sum();
  let mut glyphs = Vec::with_capacity(glyph_count);
  let mut font_faces = Vec::with_capacity(runs.len());
  let mut width_pt = 0.0;
  for run in runs {
    let font_index = font_faces.len();
    font_faces.push(font_face(&run.font_id)?);
    width_pt += run.advance_pt;
    let font_size_pt = run.font_size_pt.0;
    let em_divisor = font_size_pt.max(f32::EPSILON);
    glyphs.extend(run.glyphs.iter().map(|glyph| ShapedGlyph {
      font_index,
      font_size_pt,
      glyph_id: glyph.glyph_id,
      text_range: glyph.text_range.clone(),
      safe_to_insert_tatweel: glyph.safe_to_insert_tatweel,
      x_advance_em: glyph.x_advance_pt / em_divisor,
      x_offset_em: glyph.x_offset_pt / em_divisor,
      y_offset_em: glyph.y_offset_pt / em_divisor,
      y_advance_em: glyph.y_advance_pt / em_divisor,
      bounds_em: glyph.bounds.map(|bounds| ShapedGlyphBounds {
        x_min_em: bounds.x_min_pt / em_divisor,
        y_min_em: bounds.y_min_pt / em_divisor,
        x_max_em: bounds.x_max_pt / em_divisor,
        y_max_em: bounds.y_max_pt / em_divisor,
      }),
    }));
  }

  Some(ShapedText {
    glyphs,
    font_faces,
    width_pt,
  })
}

pub fn vertical_metrics(style: &(impl FontStyleRef + ?Sized)) -> TextVerticalMetrics {
  TextMetrics::new().vertical_metrics(style)
}

pub fn text_decoration_metrics(style: &(impl FontStyleRef + ?Sized)) -> TextDecorationMetrics {
  TextMetrics::new().text_decoration_metrics(style)
}

pub fn inline_text_box_height(style: &(impl FontStyleRef + ?Sized)) -> f32 {
  vertical_metrics(style).line_height_pt() + style.baseline_shift_pt().abs()
}

pub fn baseline_offset_in_line(style: &(impl FontStyleRef + ?Sized), line_height_pt: f32) -> f32 {
  let metrics = vertical_metrics(style);
  let natural_height_pt = metrics.line_height_pt() + style.baseline_shift_pt().abs();
  let extra_leading_pt = (line_height_pt - natural_height_pt).max(0.0) / 2.0;
  extra_leading_pt + metrics.leading_above_pt() + metrics.ascent_pt - style.baseline_shift_pt()
}

fn approximate_vertical_metrics(font_size: f32) -> TextVerticalMetrics {
  TextVerticalMetrics {
    font_design_unit_pt: 0.0,
    ascent_pt: font_size * FALLBACK_ASCENT_EM,
    descent_pt: font_size * FALLBACK_DESCENT_EM,
    windows_line_height_pt: font_size * (FALLBACK_ASCENT_EM + FALLBACK_DESCENT_EM),
    line_gap_pt: font_size * FALLBACK_LINE_GAP_EM,
    baseline_offset_pt: font_size * (FALLBACK_ASCENT_EM + FALLBACK_LINE_GAP_EM / 2.0),
    directwrite_baseline_offset_pt: font_size * (FALLBACK_ASCENT_EM + FALLBACK_LINE_GAP_EM),
    wordprocessingml_cjk_line_metrics: false,
  }
}

fn approximate_decoration_metrics(font_size: f32) -> TextDecorationMetrics {
  // FontMetricData::ImplInitTextLineSize. This branch is only used when no
  // usable OpenType underline/strikeout metrics can be loaded for the face.
  let metrics = approximate_vertical_metrics(font_size);
  let descent = if metrics.descent_pt > 0.0 {
    metrics.descent_pt
  } else {
    (metrics.ascent_pt / LO_TEXT_LINE_DESCENT_FALLBACK_DIVISOR).max(LO_TEXT_LINE_MIN_WIDTH_PT)
  };
  let descent = if LO_TEXT_LINE_MAX_DESCENT_DIVISOR * descent > metrics.ascent_pt {
    metrics.ascent_pt / LO_TEXT_LINE_MAX_DESCENT_DIVISOR
  } else {
    descent
  };
  let line_width =
    (descent * LO_TEXT_LINE_WIDTH_FRACTION_OF_DESCENT).max(LO_TEXT_LINE_MIN_WIDTH_PT);
  let half_line_width =
    (line_width / LO_TEXT_LINE_WIDTH_HALF_DIVISOR).max(LO_TEXT_LINE_MIN_WIDTH_PT);
  TextDecorationMetrics {
    underline_offset_pt: descent / LO_TEXT_LINE_WIDTH_HALF_DIVISOR
      + LO_TEXT_LINE_UNDERLINE_BASELINE_OFFSET_PT
      - half_line_width,
    underline_width_pt: line_width,
    strikethrough_offset_pt: (metrics.ascent_pt - metrics.line_gap_pt)
      / LO_TEXT_LINE_STRIKEOUT_OFFSET_DIVISOR
      + half_line_width,
    strikethrough_width_pt: line_width,
  }
}

#[cfg(test)]
mod tests {
  #[test]
  fn word_bidi_glyph_protocol_survives_warm_metrics_and_display_adapters() {
    let mut metrics = super::TextMetrics::new();
    let mut style = crate::model::TextStyle {
      font_family: Some("Calibri".into()),
      complex_font_family: Some("Calibri".into()),
      font_size_pt: 11.0,
      wordprocessingml_font_slots: true,
      resolved_bidi_level: Some(1),
      ..Default::default()
    };
    let source = "اب ( اب";
    let mut signatures = Vec::new();
    for protocol in [Some(false), Some(true), Some(false), Some(true)] {
      style.wordprocessing_simple_latin_glyphs = protocol;
      let cold = crate::fonts::shape_text_runs(source, &style).unwrap();
      let expected = cold
        .iter()
        .flat_map(|r| r.glyphs.iter())
        .map(|g| (g.glyph_id, g.text_range.clone()))
        .collect::<Vec<_>>();
      let display = crate::model::common_text_style(style.clone());
      for proxy in [&style as &dyn crate::fonts::FontStyleRef, &display] {
        let actual = metrics.shape_text(source, proxy).unwrap();
        assert_eq!(
          actual
            .glyphs
            .iter()
            .map(|g| (g.glyph_id, g.text_range.clone()))
            .collect::<Vec<_>>(),
          expected
        );
      }
      signatures.push(expected);
    }
    assert_ne!(signatures[0], signatures[1]);
    assert_eq!(signatures[0], signatures[2]);
    assert_eq!(signatures[1], signatures[3]);
  }

  #[test]
  fn wordprocessingml_bidi_language_separates_cached_glyphs_and_widths() {
    let mut metrics = super::TextMetrics::new();
    let mut style = crate::docx::TextStyle {
      font_family: Some("Traditional Arabic".into()),
      complex_font_family: Some("Traditional Arabic".into()),
      font_size_pt: 15.0,
      complex_font_size_pt: Some(15.0),
      wordprocessingml_font_slots: true,
      right_to_left: Some(true),
      ..Default::default()
    };
    let mut persian_width = None;
    for (language, extenders) in [
      ("fa-IR", 1),
      ("ar-SA", 2),
      ("fa-IR", 1),
      ("ur-PK", 2),
      ("en-US", 2),
      ("fa-IR", 1),
    ] {
      style.bidi_language = Some(language.into());
      let shaped = metrics.shape_text("يَعْبَؤُا", &style).unwrap();
      assert_eq!(
        shaped.glyphs.iter().filter(|g| g.glyph_id == 186).count(),
        extenders,
        "cached shaping for {language}"
      );
      let width = metrics.measure_text("يَعْبَؤُا", &style);
      if language == "fa-IR" {
        if let Some(expected) = persian_width {
          assert_eq!(width, expected);
        }
        persian_width = Some(width);
      } else {
        assert!(width > persian_width.unwrap());
      }
    }
  }

  use crate::common::{Pt, TextStyle};

  use super::*;

  #[test]
  fn rotated_cell_font_metrics_expand_before_cjk_side_leading() {
    // Independent native GetTextMetrics at one 2048-pixel em: Arial,
    // Calibri and Times New Roman, horizontal and 90/270-degree fonts.
    let style = crate::model::TextStyle {
      font_size_pt: 2048.0,
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    for (ascent, descent, gap, expected_height) in [
      (1854.0, 434.0, 67.0, 2419.0),
      (1950.0, 550.0, 0.0, 2564.0),
      (1825.0, 443.0, 87.0, 2419.0),
    ] {
      let metrics = TextVerticalMetrics {
        font_design_unit_pt: 1.0,
        ascent_pt: ascent,
        descent_pt: descent,
        windows_line_height_pt: ascent + descent,
        line_gap_pt: gap,
        baseline_offset_pt: ascent,
        directwrite_baseline_offset_pt: ascent + gap,
        wordprocessingml_cjk_line_metrics: false,
      };
      assert_eq!(
        rotated_cell_font_metrics(&style, metrics, false).line_height_pt(),
        ascent + descent + gap
      );
      let rotated = rotated_cell_font_metrics(&style, metrics, true);
      assert_eq!(rotated.line_height_pt(), expected_height);
      assert_eq!(rotated.baseline_offset_pt, ascent + 32.0);
      assert_eq!(rotated.line_gap_pt, gap);
    }
    // MS Gothic's 256-UPEM font first gains 8 units, then its existing
    // rounded 15% leading uses 264 (40 per side), not 256 (38 per side).
    // Native Word 11pt single-spacing is 14.7832pt before PDF grid residuals.
    let cjk = TextVerticalMetrics {
      font_design_unit_pt: 8.0,
      ascent_pt: 1760.0,
      descent_pt: 288.0,
      windows_line_height_pt: 2048.0,
      line_gap_pt: 0.0,
      baseline_offset_pt: 1760.0,
      directwrite_baseline_offset_pt: 1760.0,
      wordprocessingml_cjk_line_metrics: true,
    };
    let rotated = wordprocessingml_text_line_vertical_metrics(
      &style,
      rotated_cell_font_metrics(&style, cjk, true),
    );
    assert_eq!(rotated.line_height_pt(), 2752.0);
    assert_eq!(rotated.line_height_pt() * 11.0 / 2048.0, 14.78125);
  }

  #[test]
  fn default_charset_neighbour_preserves_cjk_line_cell() {
    let mut metrics = TextMetrics::new();
    for family in ["Noto Serif CJK SC", "SimSun"] {
      for charset in [
        ooxmlsdk_fonts::FontCharset::Ansi,
        ooxmlsdk_fonts::FontCharset::Other(1),
      ] {
        for leading in [false, true, false] {
          let style = TextStyle {
            font_family: Some("Liberation Serif".into()),
            high_ansi_font_family: Some("Liberation Serif".into()),
            east_asia_font_family: Some(family.into()),
            font_charset: Some(charset),
            font_size: Pt(12.0),
            wordprocessingml_font_slots: true,
            wordprocessingml_font_hint: Some(ooxmlsdk_fonts::WordprocessingFontTypeHint::EastAsia),
            wordprocessingml_cjk_line_metrics: leading,
            wordprocessingml_no_leading: leading,
            ..Default::default()
          };
          let cjk = metrics.line_vertical_metrics_for_text("①", &style);
          let western = metrics.line_vertical_metrics_for_text(".", &style);
          let mixed = metrics.line_vertical_metrics_for_text("①.", &style);
          let expected = cjk
            .directwrite_baseline_offset_pt
            .max(western.directwrite_baseline_offset_pt);
          assert!(
            (mixed.directwrite_baseline_offset_pt - expected).abs() < 0.0001,
            "{family}, {charset:?}, leading={leading}: {mixed:?}"
          );
        }
      }
    }
  }

  #[test]
  fn literal_soft_hyphen_has_distinct_warm_shaping_and_measurement_context() {
    let mut style = TextStyle {
      font_family: Some("Arial".into()),
      high_ansi_font_family: Some("Times New Roman".into()),
      font_size: Pt(12.0),
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    let ordinary_key = MeasureStyleKey::from_style(&style);
    let mut metrics = TextMetrics::new();
    for literal in [false, true, false, true] {
      style.wordprocessingml_literal_soft_hyphen = literal;
      assert_eq!(ordinary_key.matches(&style), !literal);
      let shaped = metrics.shape_text("\u{00ad}", &style).unwrap();
      let advance = shaped
        .glyphs
        .iter()
        .map(|glyph| glyph.x_advance_em)
        .sum::<f32>();
      assert_eq!(advance > 0.0, literal);
      assert!(shaped.font_faces[0].id().contains("TimesNewRoman"));
      assert_eq!(metrics.measure_text("\u{00ad}", &style) > 0.0, literal);
    }
    let automatic = AutomaticEscapementMetricsStyle {
      style: &style,
      font_size_pt: 12.0,
      complex_font_size_pt: None,
    };
    assert!(automatic.wordprocessingml_literal_soft_hyphen());
    // The importer's isolated portion is essential: a caller supplying a
    // mixed buffer must not make an unrelated joiner visible.
    let mixed = metrics.shape_text("\u{00ad}\u{200d}", &style).unwrap();
    assert!(mixed.glyphs.iter().all(|glyph| glyph.x_advance_em == 0.0));
  }

  #[test]
  fn worksheet_soft_hyphens_keep_their_source_ranges_and_leave_joiners_hidden() {
    let mut style = TextStyle {
      font_family: Some("Arial".into()),
      font_size: Pt(12.0),
      ..Default::default()
    };
    let text = "ро\u{00ad}\u{200d}и\u{00ad}";
    let mut metrics = TextMetrics::new();
    let visible = metrics.measure_text("ро-и-", &style);
    let hidden = metrics.measure_text("рои", &style);
    assert!(visible > hidden);
    for cell in [false, true, false, true] {
      style.spreadsheet_literal_soft_hyphen = cell;
      let expected = if cell { visible } else { hidden };
      assert!((metrics.measure_text(text, &style) - expected).abs() < 0.01);
      let shaped = metrics.shape_text(text, &style).unwrap();
      let hyphens = shaped
        .glyphs
        .iter()
        .filter(|glyph| &text[glyph.text_range.clone()] == "\u{00ad}" && glyph.x_advance_em > 0.0);
      assert_eq!(hyphens.count(), if cell { 2 } else { 0 });
    }
  }

  #[test]
  fn no_break_hyphen_control_has_distinct_warm_font_and_measurement_context() {
    let mut style = TextStyle {
      font_family: Some("Arial".into()),
      high_ansi_font_family: Some("Times New Roman".into()),
      complex_font_family: Some("Cambria".into()),
      font_size: Pt(12.0),
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    let ordinary_key = MeasureStyleKey::from_style(&style);
    let mut metrics = TextMetrics::new();
    for control in [false, true, false, true] {
      style.wordprocessingml_no_break_hyphen = control;
      assert_eq!(ordinary_key.matches(&style), !control);
      let shaped = metrics.shape_text("\u{2011}", &style).unwrap();
      assert_eq!(shaped.glyphs.len(), 1);
      assert!(
        shaped.font_faces[0]
          .id()
          .contains(if control { "Arial" } else { "TimesNewRoman" })
      );
      if control {
        let ascii = metrics.shape_text("-", &style).unwrap();
        assert_eq!(shaped.glyphs[0].glyph_id, ascii.glyphs[0].glyph_id);
        assert_eq!(shaped.glyphs[0].x_advance_em, ascii.glyphs[0].x_advance_em);
      }
    }
    let automatic = AutomaticEscapementMetricsStyle {
      style: &style,
      font_size_pt: 12.0,
      complex_font_size_pt: None,
    };
    assert!(automatic.wordprocessingml_no_break_hyphen());
    for rtl in [false, true] {
      style.right_to_left = Some(rtl);
      style.complex_script = (!rtl).then_some(true);
      let shaped = metrics.shape_text("\u{2011}", &style).unwrap();
      assert!(shaped.font_faces[0].id().contains("Cambria"));
    }
  }

  #[test]
  fn complex_numbering_has_a_distinct_warm_measurement_context() {
    let mut style = TextStyle {
      font_family: Some("Calibri".into()),
      complex_font_family: Some("Arial".into()),
      font_size: Pt(11.0),
      complex_font_size: Some(Pt(16.0)),
      complex_script: Some(true),
      complex_bold: Some(true),
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    let ordinary_key = MeasureStyleKey::from_style(&style);
    let mut metrics = TextMetrics::new();
    for numbered in [false, true, false, true] {
      style.wordprocessingml_complex_numbering = numbered;
      assert_eq!(ordinary_key.matches(&style), !numbered);
      let shaped = metrics.shape_text("א.", &style).unwrap();
      assert_eq!(shaped.glyphs.len(), 2);
      if numbered {
        assert_eq!(shaped.glyphs[0].font_size_pt, 16.0);
        assert_eq!(shaped.glyphs[1].font_size_pt, 11.0);
        assert!(
          shaped.font_faces[shaped.glyphs[1].font_index]
            .id()
            .contains("Calibri")
        );
      } else {
        assert!(shaped.glyphs.iter().all(|g| g.font_size_pt == 16.0));
      }
    }
    let automatic = AutomaticEscapementMetricsStyle {
      style: &style,
      font_size_pt: 11.0,
      complex_font_size_pt: Some(16.0),
    };
    assert!(automatic.wordprocessingml_complex_numbering());
  }

  #[test]
  fn shaped_measurement_handles_ligatures_and_cjk() {
    let style = test_style();

    assert!(measure_text("office", &style) > 0.0);
    assert!(measure_text("商务文档", &style) > measure_text("abc", &style));
  }

  #[test]
  fn blank_form_cells_measure_digit_advances_without_changing_plain_en_spaces() {
    let mut style = crate::model::TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 10.0,
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    let blank = "\u{2002}".repeat(5);
    let plain_width = metrics.measure_text(&blank, &style);
    style.wordprocessingml_form_text_blank_cell = true;
    let form_width = metrics.measure_text(&blank, &style);
    let digit_width = metrics.measure_text("00000", &style);
    assert!((form_width - digit_width).abs() < 0.001);
    style.wordprocessingml_form_text_blank_cell = false;
    assert!((metrics.measure_text(&blank, &style) - plain_width).abs() < 0.001);

    style.font_family = Some(Arc::from("OOXMLSDK Missing Form Placeholder Family"));
    let unavailable_plain_width = metrics.measure_text(&blank, &style);
    style.wordprocessingml_form_text_blank_cell = true;
    assert!((metrics.measure_text(&blank, &style) - unavailable_plain_width).abs() < 0.001);
  }

  #[test]
  fn legacy_space_contraction_uses_the_resolved_balance_reference() {
    let mut metrics = TextMetrics::new();
    for (face, reference, capacity) in [
      ("Times New Roman", "Times New Roman", 0.50),
      ("Times New Roman", "SimSun", 0.0),
      ("Courier New", "Times New Roman", 3.0),
      ("Courier New", "SimSun", 3.50),
    ] {
      let style = crate::model::TextStyle {
        font_family: Some(Arc::from(face)),
        high_ansi_font_family: Some(Arc::from(face)),
        // A docDefaults Times New Roman EA slot can resolve to a different
        // width-balancing reference while retaining its original paint face.
        east_asia_font_family: Some(Arc::from("Times New Roman")),
        wordprocessingml_balance_single_byte_double_byte_width: true,
        wordprocessingml_balance_reference_font_family: Some(Arc::from(reference)),
        font_size_pt: 10.0,
        ..Default::default()
      };
      let actual = metrics
        .legacy_word_space_contraction_capacity(&style)
        .unwrap();
      assert!(
        (actual - capacity).abs() < 0.01,
        "{face}/{reference}: {actual}"
      );
    }
  }

  #[test]
  fn legacy_space_contraction_accounts_for_signed_character_spacing() {
    let mut metrics = TextMetrics::new();
    for (balanced, pitch, expected) in [
      (false, -1.0, 0.0),
      (false, -0.7, 0.1034),
      (false, 0.0, 0.6284),
      (false, 0.1, 0.7034),
      (true, -0.7, 0.0),
      (true, -0.3, 0.1562),
      (true, 0.1, 0.3562),
    ] {
      let style = crate::model::TextStyle {
        font_family: Some(Arc::from("Arial")),
        high_ansi_font_family: Some(Arc::from("Arial")),
        font_size_pt: 11.0,
        wordprocessingml_font_slots: true,
        wordprocessingml_balance_single_byte_double_byte_width: balanced,
        character_spacing_pt: pitch,
        ..Default::default()
      };
      let actual = metrics
        .legacy_word_space_contraction_capacity(&style)
        .unwrap();
      assert!(
        (actual - expected).abs() < 0.001,
        "{balanced}/{pitch}: {actual}"
      );
    }
  }

  #[test]
  fn balanced_doc_spaces_use_the_run_average_only_for_western_references() {
    let mut metrics = TextMetrics::new();
    let mut style = crate::model::TextStyle {
      font_family: Some(Arc::from("Courier New")),
      east_asia_font_family: Some(Arc::from("Arial")),
      font_size_pt: 12.0,
      wordprocessingml_font_slots: true,
      wordprocessingml_balance_single_byte_double_byte_width: true,
      ..Default::default()
    };
    assert_eq!(metrics.measure_text("  ", &style), 12.0);
    style.wordprocessingml_balance_with_run_average = true;
    let average = 1229.0 / 2048.0 * 12.0;
    assert_eq!(metrics.measure_text("  ", &style), 2.0 * average);
    let spacing = |metrics: &mut TextMetrics, ch, style: &crate::model::TextStyle| {
      metrics
        .wordprocessing_auto_script_spacing(ch, style)
        .unwrap()
        .1
    };
    assert_eq!(spacing(&mut metrics, ' ', &style), average / 2.0);
    assert_eq!(spacing(&mut metrics, 'a', &style), 3.0);
    style.east_asia_font_family = Some(Arc::from("SimSun"));
    assert_eq!(metrics.measure_text("  ", &style), 12.0);
    assert_eq!(spacing(&mut metrics, ' ', &style), 3.0);
  }

  #[test]
  fn balanced_source_space_cache_keeps_ordinary_and_qualified_metrics_distinct() {
    let mut metrics = TextMetrics::new();
    let plain = crate::model::TextStyle {
      font_family: Some(Arc::from("Times New Roman")),
      font_size_pt: 8.0,
      wordprocessingml_font_slots: true,
      wordprocessingml_balance_single_byte_double_byte_width: true,
      ..Default::default()
    };
    let qualified = crate::model::TextStyle {
      wordprocessingml_balanced_space_portion: true,
      ..plain.clone()
    };
    for _ in 0..2 {
      assert_eq!(metrics.measure_text(" ", &plain), 2.0);
      assert_eq!(metrics.measure_text(" ", &qualified), 4.0);
      assert_eq!(
        metrics.legacy_word_space_contraction_capacity(&qualified),
        Some(0.0)
      );
      assert_eq!(metrics.measure_text("  ", &plain), 8.0);
      assert_eq!(
        metrics.measure_text("A B", &qualified),
        metrics.measure_text("A B", &plain)
      );
    }
  }

  #[test]
  fn shaped_text_exposes_glyph_advances_for_pdf_paint() {
    let style = test_style();
    let shaped = shape_text("office", &style).expect("shaped text");

    assert!(!shaped.glyphs.is_empty());
    assert!(shaped.width_pt > 0.0);
    assert!(
      shaped
        .glyphs
        .iter()
        .all(|glyph| glyph.text_range.end <= "office".len())
    );
    assert!(shaped.glyphs.iter().any(|glyph| glyph.bounds_em.is_some()));
  }

  #[test]
  fn word_arabic_punctuation_retains_required_contextual_positioning() {
    // Native Word's regular/bold and enabled/disabled w:kern controls retain
    // the same Arabic placement arrays. This space has a contextual advance
    // of 200 design units (upem2048), rather than its nominal 500 units.
    let text = "الخصوص. كما ترجو اللجنة ";
    let space = text.find('.').unwrap() + 1;
    let mut metrics = TextMetrics::new();
    for bold in [false, true] {
      for minimum in [Some(7.0), Some(16383.5)] {
        let mut style = crate::model::TextStyle {
          font_family: Some(Arc::from("Traditional Arabic")),
          complex_font_family: Some(Arc::from("Traditional Arabic")),
          font_size_pt: 15.0,
          complex_font_size_pt: Some(15.0),
          bold,
          complex_bold: Some(bold),
          kerning_minimum_size_pt: minimum,
          horizontal_scale: Some(1.03),
          wordprocessing_font_width_percent: Some(103),
          wordprocessing_legacy_font_measurement: Some(true),
          wordprocessingml_font_slots: true,
          right_to_left: Some(true),
          complex_script: Some(true),
          ..Default::default()
        };
        let ideal = metrics.shape_text(text, &style).unwrap();
        let blank = ideal
          .glyphs
          .iter()
          .find(|glyph| glyph.text_range.start == space)
          .unwrap();
        assert_eq!((blank.x_advance_em * 15.0 * 4096.0).round(), 6144.0);
        style.wordprocessing_kashida = Some(Arc::new(crate::common::WordprocessingKashida {
          retain_trailing_blank: false,
          unshaped_blanks: false,
          glyph_advances: Vec::new(),
          font_width_percent: 103,
          space_expansions: Vec::new(),
        }));
        let device = metrics.shape_text(text, &style).unwrap();
        let blank = device
          .glyphs
          .iter()
          .find(|glyph| glyph.text_range.start == space)
          .unwrap();
        assert!((blank.x_advance_em * 15.0 - 1.44).abs() < 0.00001);
      }
    }
  }

  #[test]
  fn word_kashida_nbsp_retains_native_unshaped_space_metrics() {
    // Read-only Word lowKashida draw callbacks, before Kashida insertion.
    // U+00A0 is a separate U+0020 Unicode draw run. These are observed whole
    // device widths at 600 DPI, not expectations calculated by this code.
    let cases = [
      (
        "Traditional Arabic",
        false,
        [[24, 25, 26], [31, 32, 34], [37, 38, 40]],
      ),
      (
        "Traditional Arabic",
        true,
        [[24, 25, 26], [31, 32, 34], [37, 38, 41]],
      ),
      ("Arial", false, [[28, 29, 31], [35, 36, 38], [42, 43, 46]]),
      ("Arial", true, [[28, 29, 30], [35, 36, 39], [42, 43, 46]]),
      (
        "Times New Roman",
        false,
        [[25, 26, 28], [31, 32, 34], [38, 39, 42]],
      ),
      (
        "Times New Roman",
        true,
        [[25, 26, 27], [31, 32, 34], [38, 39, 42]],
      ),
    ];
    let mut metrics = TextMetrics::new();
    for (family, bold, widths) in cases {
      for (size_index, size) in [12.0, 15.0, 18.0].into_iter().enumerate() {
        for (percent_index, percent) in [100, 103, 110].into_iter().enumerate() {
          let mut style = crate::model::TextStyle {
            font_family: Some(Arc::from(family)),
            complex_font_family: Some(Arc::from(family)),
            font_size_pt: size,
            complex_font_size_pt: Some(size),
            bold,
            complex_bold: Some(bold),
            horizontal_scale: Some(f32::from(percent) / 100.0),
            wordprocessing_font_width_percent: Some(percent),
            wordprocessing_legacy_font_measurement: Some(true),
            wordprocessingml_font_slots: true,
            right_to_left: Some(true),
            complex_script: Some(true),
            ..Default::default()
          };
          let text = "السياسات\u{00a0}التعليم";
          let ideal = metrics.measure_text(text, &style);
          style.wordprocessing_kashida = Some(Arc::new(crate::common::WordprocessingKashida {
            retain_trailing_blank: false,
            unshaped_blanks: false,
            glyph_advances: Vec::new(),
            font_width_percent: percent,
            space_expansions: Vec::new(),
          }));
          let shaped = metrics.shape_text(text, &style).unwrap();
          let blank = shaped
            .glyphs
            .iter()
            .find(|glyph| text.get(glyph.text_range.clone()) == Some("\u{00a0}"))
            .unwrap();
          assert_eq!(
            (blank.x_advance_em * size
              / (crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI))
              .round() as i32,
            widths[size_index][percent_index],
            "{family}, bold={bold}, size={size}, width={percent}"
          );
          style.wordprocessing_kashida = None;
          assert_eq!(metrics.measure_text(text, &style), ideal);
        }
      }
    }
  }

  #[test]
  fn word_cursive_advances_preserve_native_signed_conversion() {
    let mut metrics = TextMetrics::new();
    for size in [13.0, 15.0] {
      for percent in [100, 103] {
        for italic in [false, true] {
          let mut style = crate::model::TextStyle {
            font_family: Some(Arc::from("Traditional Arabic")),
            complex_font_family: Some(Arc::from("Traditional Arabic")),
            font_size_pt: size,
            complex_font_size_pt: Some(size),
            italic,
            complex_italic: Some(italic),
            horizontal_scale: Some(f32::from(percent) / 100.0),
            wordprocessing_font_width_percent: Some(percent),
            wordprocessing_legacy_font_measurement: Some(true),
            wordprocessingml_font_slots: true,
            right_to_left: Some(true),
            complex_script: Some(true),
            ..Default::default()
          };
          for text in [
            " في مركز بنغلاديش ",
            "قدم هذا المركز اقتراحا بتوفير التدريب التقني لـ ",
          ] {
            // The native placement API retains the negative cursive width;
            // Word converts it to -5 ideal pixels and zero printer pixels.
            let ideal = metrics.shape_text(text, &style).unwrap();
            let glyph = ideal.glyphs.iter().find(|g| g.glyph_id == 450).unwrap();
            let expected = if size == 13.0 { -266.0 } else { -307.0 };
            assert_eq!((glyph.x_advance_em * size * 4096.0).round(), expected);
            style.wordprocessing_kashida = Some(Arc::new(crate::common::WordprocessingKashida {
              retain_trailing_blank: false,
              unshaped_blanks: false,
              glyph_advances: Vec::new(),
              font_width_percent: percent,
              space_expansions: Vec::new(),
            }));
            let device = metrics.shape_text(text, &style).unwrap();
            assert!(device.width_pt > 0.0);
            assert_eq!(device.glyphs.len(), ideal.glyphs.len());
            let glyph = device.glyphs.iter().find(|g| g.glyph_id == 450).unwrap();
            assert_eq!(glyph.x_advance_em, 0.0);
            style.wordprocessing_kashida = None;
          }
        }
      }
    }
  }

  #[test]
  fn word_synthetic_italic_preserves_native_ideal_and_device_advances() {
    // Native Word's 32 Arabic controls retain identical ideal and device
    // arrays in every regular/italic pair: two regular-only font families,
    // two sizes, two width percentages, and two paragraph widths. GDI and
    // actual CreateFontIndirectW observations independently retain averages.
    let mut metrics = TextMetrics::new();
    for family in ["Traditional Arabic", "Tahoma"] {
      for size in [15.0, 19.0] {
        for percent in [100, 103] {
          for device in [false, true] {
            let mut style = crate::model::TextStyle {
              font_family: Some(Arc::from(family)),
              complex_font_family: Some(Arc::from(family)),
              font_size_pt: size,
              complex_font_size_pt: Some(size),
              horizontal_scale: Some(f32::from(percent) / 100.0),
              wordprocessing_font_width_percent: Some(percent),
              wordprocessing_legacy_font_measurement: Some(true),
              wordprocessingml_font_slots: true,
              right_to_left: Some(true),
              complex_script: Some(true),
              kerning_minimum_size_pt: Some(32767.0),
              wordprocessing_kashida: device.then(|| {
                Arc::new(crate::common::WordprocessingKashida {
                  retain_trailing_blank: false,
                  unshaped_blanks: false,
                  glyph_advances: Vec::new(),
                  font_width_percent: percent,
                  space_expansions: Vec::new(),
                })
              }),
              ..Default::default()
            };
            let text = "التدابير الملائمة التدابير الملائمة";
            let regular = metrics.shape_text(text, &style).unwrap();
            style.italic = true;
            style.complex_italic = Some(true);
            let italic = metrics.shape_text(text, &style).unwrap();
            assert!(italic.font_faces.iter().all(|face| face.synthetic_italic));
            assert_eq!(
              regular.width_pt, italic.width_pt,
              "{family}, {size}, {percent}, device={device}"
            );
            assert_eq!(
              regular
                .glyphs
                .iter()
                .map(|g| (g.glyph_id, g.x_advance_em))
                .collect::<Vec<_>>(),
              italic
                .glyphs
                .iter()
                .map(|g| (g.glyph_id, g.x_advance_em))
                .collect::<Vec<_>>(),
              "{family}, {size}, {percent}, device={device}"
            );
          }
        }
      }
    }
  }

  #[test]
  fn word_synthetic_bold_ideal_advances_match_native_font_units() {
    // Native Line Services ideal arrays, captured independently at six sizes
    // for regular-only faces. The space entries also own the extra unit.
    let cases = [
      (
        "Lucida Sans Unicode",
        2048,
        [
          1413, 1289, 1049, 648, 1295, 1295, 1295, 648, 1256, 1070, 1174,
        ],
      ),
      ("Lucida Console", 2048, [1234; 11]),
      (
        "Sylfaen",
        2048,
        [1454, 1075, 913, 512, 1024, 1024, 1024, 512, 999, 1061, 920],
      ),
      ("MS Gothic", 256, [128; 11]),
      (
        "Cambria Math",
        2048,
        [1276, 1121, 903, 451, 1134, 1134, 1134, 451, 990, 1032, 931],
      ),
    ];
    let mut metrics = TextMetrics::new();
    for (family, upem, widths) in cases {
      for size in [8.0, 9.5, 10.0, 12.0, 18.0, 24.0] {
        let style = crate::model::TextStyle {
          font_family: Some(Arc::from(family)),
          font_size_pt: size,
          bold: true,
          // These native controls have no authored Word kerning threshold.
          kerning_minimum_size_pt: Some(f32::MAX),
          wordprocessingml_font_slots: true,
          ..Default::default()
        };
        let shaped = metrics
          .shape_text("Abc 123 xyz", &style)
          .expect("native face");
        assert!(
          shaped.font_faces.iter().all(|face| face.synthetic_bold),
          "{family}"
        );
        assert_eq!(shaped.glyphs.len(), widths.len(), "{family}");
        for (glyph, width) in shaped.glyphs.iter().zip(widths) {
          let expected = (width + 1) as f32 * size / upem as f32;
          assert!(
            (glyph.x_advance_em * glyph.font_size_pt - expected).abs() < 0.0001,
            "{family} {size}: {glyph:?}"
          );
        }
        let expected = (widths.iter().sum::<i32>() + 11) as f32 * size / upem as f32;
        assert!(
          (shaped.width_pt - expected).abs() < 0.0001,
          "{family} {size}"
        );
      }
    }
  }

  #[test]
  fn word_synthetic_bold_prefix_preserves_generic_and_real_bold_metrics() {
    let mut metrics = TextMetrics::new();
    let mut style = crate::model::TextStyle {
      font_family: Some(Arc::from("Lucida Calligraphy")),
      font_size_pt: 16.0,
      bold: true,
      ..Default::default()
    };
    let text = format!("{}L", " ".repeat(27));
    let generic = metrics.measure_text(&text, &style);
    assert!((generic - 154.148_44).abs() < 0.0001);
    style.wordprocessingml_font_slots = true;
    assert!((metrics.measure_text(&text, &style) - 154.367_19).abs() < 0.0001);
    style.wordprocessingml_font_slots = false;
    assert_eq!(metrics.measure_text(&text, &style), generic);

    style.font_family = Some(Arc::from("Times New Roman"));
    let generic = metrics
      .shape_text("Abc 123 xyz", &style)
      .expect("real bold face");
    assert!(generic.font_faces.iter().all(|face| !face.synthetic_bold));
    style.wordprocessingml_font_slots = true;
    let word = metrics
      .shape_text("Abc 123 xyz", &style)
      .expect("real bold face");
    assert_eq!(word.width_pt, generic.width_pt);
    assert_eq!(word.glyphs.len(), generic.glyphs.len());
    for (word, generic) in word.glyphs.iter().zip(&generic.glyphs) {
      assert_eq!(word.glyph_id, generic.glyph_id);
      assert_eq!(word.text_range, generic.text_range);
      assert_eq!(word.x_advance_em, generic.x_advance_em);
      assert_eq!(word.bounds_em, generic.bounds_em);
    }
  }

  #[test]
  fn shaped_text_preserves_synthesized_small_caps_run_sizes() {
    // LibreOffice sw/source/core/txtnode/fntcap.cxx renders lowercase small
    // capitals at 80%, while ISO/IEC 29500-1 §17.3.2.33 leaves
    // non-alphabetic characters unchanged. PDF must retain both shaped sizes
    // instead of reshaping the original lowercase text.
    let mut style = test_style();
    style.small_caps = true;
    let shaped = shape_text("Aa,1", &style).expect("small-caps shaped text");

    assert!(
      shaped
        .glyphs
        .iter()
        .any(|glyph| (glyph.font_size_pt - style.font_size.0).abs() < 0.01)
    );
    assert!(
      shaped
        .glyphs
        .iter()
        .any(|glyph| glyph.font_size_pt < style.font_size.0)
    );
    assert!(
      shaped
        .glyphs
        .iter()
        .filter(|glyph| glyph.text_range.start >= 2)
        .all(|glyph| (glyph.font_size_pt - style.font_size.0).abs() < 0.01)
    );
  }

  #[test]
  fn word_small_caps_realizes_half_point_sizes_before_device_sizes() {
    // Native Word Cambria controls: nominal, synthesized nominal, painted em.
    // Capital letters and punctuation retain the full run size.
    let cases = [
      (4.5, 3.5, 3.48),
      (8.0, 6.5, 6.48),
      (8.5, 7.0, 6.96),
      (9.5, 7.5, 7.56),
      (10.0, 8.0, 8.04),
      (11.0, 9.0, 9.0),
      (12.0, 9.5, 9.48),
      (14.0, 11.0, 11.04),
      (16.0, 13.0, 12.96),
      (18.0, 14.5, 14.52),
      (20.0, 16.0, 15.96),
    ];
    let mut metrics = TextMetrics::new();
    for (nominal, synthesized, painted) in cases {
      for realized in [false, true] {
        let full = if realized {
          crate::units::quantize_points_to_office_print_grid(nominal)
        } else {
          nominal
        };
        let style = TextStyle {
          font_family: Some("Cambria".into()),
          font_size: Pt(full),
          small_caps: true,
          wordprocessingml_font_slots: true,
          layout_font_sizes: realized.then_some(crate::common::LayoutFontSizes {
            primary: Pt(nominal),
            complex: None,
          }),
          ..test_style()
        };
        let shaped = metrics.shape_text("Aa,1", &style).expect("small caps");
        assert_eq!(shaped.glyphs.len(), 4);
        for glyph in &shaped.glyphs {
          let expected = if glyph.text_range.start == 1 {
            if realized { painted } else { synthesized }
          } else {
            full
          };
          assert!(
            (glyph.font_size_pt - expected).abs() < 0.001,
            "nominal={nominal} realized={realized}: {:?}",
            glyph
          );
        }
      }
    }
  }

  #[test]
  fn repeated_measurement_reuses_the_shaped_width() {
    let style = test_style();
    let mut metrics = TextMetrics::new();

    let first = metrics.measure_text("repeated", &style);
    let second = metrics.measure_text("repeated", &style);

    assert_eq!(first, second);
    assert_eq!(metrics.measure_styles.len(), 1);
    assert_eq!(metrics.measure_widths[0].len(), 1);
  }

  #[test]
  fn wordprocessing_rtl_measurement_separates_explicit_cs_and_painted_slots() {
    let rtl = crate::model::TextStyle {
      font_family: Some(Arc::from("Calibri")),
      complex_font_family: Some(Arc::from("Times New Roman")),
      right_to_left: Some(true),
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    let cs = crate::model::TextStyle {
      complex_script: Some(true),
      ..rtl.clone()
    };
    let selected_cs = crate::model::TextStyle {
      wordprocessingml_resolved_font_slot: Some(
        ooxmlsdk_fonts::WordprocessingFontSlot::ComplexScript,
      ),
      ..rtl.clone()
    };
    let mut metrics = TextMetrics::new();
    let latin_width = metrics.measure_text("123", &rtl);
    let complex_width = metrics.measure_text("123", &cs);
    assert!((latin_width - complex_width).abs() > 0.1);
    assert_eq!(metrics.measure_text("123", &selected_cs), complex_width);
    assert_eq!(metrics.measure_text("123", &rtl), latin_width);
  }

  #[test]
  fn drawingml_chart_measurement_cache_distinguishes_the_japanese_theme_face() {
    let style = crate::model::TextStyle {
      east_asia_font_family: Some(Arc::from("SimSun")),
      drawingml_japanese_font_family: Some(Arc::from("MS Mincho")),
      ..Default::default()
    };
    let key = super::MeasureStyleKey::from_style(&style);
    assert!(key.matches(&style));
    let explicit = crate::model::TextStyle {
      drawingml_japanese_font_family: None,
      ..style
    };
    assert!(
      !key.matches(&explicit),
      "equal Han faces do not imply equal kana faces"
    );
  }

  #[test]
  fn word_balance_reference_separates_warm_measurement_cache_entries() {
    let mut metrics = TextMetrics::new();
    let plain = TextStyle {
      font_family: Some("Times New Roman".into()),
      wordprocessingml_balance_single_byte_double_byte_width: true,
      wordprocessingml_balanced_space_portion: true,
      ..Default::default()
    };
    let plain_index = metrics.measure_style_index(&plain);
    let mut references = Vec::new();
    for family in ["SimSun", "Times New Roman", "Microsoft YaHei"] {
      let style = TextStyle {
        wordprocessingml_balance_reference_font_family: Some(Arc::from(family)),
        ..plain.clone()
      };
      let key = MeasureStyleKey::from_style(&style);
      assert!(key.matches(&style));
      assert!(!key.matches(&plain));
      let index = metrics.measure_style_index(&style);
      assert_ne!(index, plain_index);
      assert!(references.iter().all(|(_, previous)| *previous != index));
      metrics.measure_widths[index].insert(Arc::from("  "), index as f32);
      references.push((style, index));
    }
    for (style, index) in references.iter().rev() {
      assert_eq!(metrics.measure_style_index(style), *index);
      assert_eq!(metrics.measure_text("  ", style), *index as f32);
      let logical = AutomaticEscapementMetricsStyle {
        style,
        font_size_pt: 16.0,
        complex_font_size_pt: None,
      };
      assert_eq!(
        logical.wordprocessingml_balance_reference_font_family(),
        style.wordprocessingml_balance_reference_font_family(),
      );
    }
    assert_eq!(metrics.measure_style_index(&plain), plain_index);
    assert_eq!(metrics.measure_styles.len(), 4);
    let disabled = TextStyle {
      wordprocessingml_balance_single_byte_double_byte_width: false,
      wordprocessingml_balance_reference_font_family: Some(Arc::from("SimSun")),
      ..plain.clone()
    };
    let disabled_plain = TextStyle {
      wordprocessingml_balance_reference_font_family: None,
      ..disabled.clone()
    };
    assert_eq!(
      metrics.measure_style_index(&disabled),
      metrics.measure_style_index(&disabled_plain)
    );
  }

  #[test]
  fn measurement_cache_keys_every_shaping_feature() {
    let plain = test_style();
    let mut old_style = plain.clone();
    old_style.open_type_features.number_form = Some(crate::common::OpenTypeNumberForm::OldStyle);
    old_style.open_type_features.number_spacing =
      Some(crate::common::OpenTypeNumberSpacing::Proportional);
    let mut ligatures = plain.clone();
    ligatures.ligatures = Some(crate::common::OpenTypeLigatures {
      standard: true,
      ..Default::default()
    });
    let mut metrics = TextMetrics::new();

    let plain_index = metrics.measure_style_index(&plain);
    let mut nominal_controls = plain.clone();
    nominal_controls.wordprocessing_nominal_control_metrics = true;
    assert_ne!(plain_index, metrics.measure_style_index(&nominal_controls));
    let mut balanced_space = plain.clone();
    balanced_space.wordprocessingml_balanced_space_portion = true;
    let balanced_space_index = metrics.measure_style_index(&balanced_space);
    assert_ne!(plain_index, balanced_space_index);
    assert_eq!(plain_index, metrics.measure_style_index(&plain));
    assert_eq!(
      balanced_space_index,
      metrics.measure_style_index(&balanced_space)
    );
    let old_style_index = metrics.measure_style_index(&old_style);
    let ligature_index = metrics.measure_style_index(&ligatures);

    assert_ne!(plain_index, old_style_index);
    assert_ne!(plain_index, ligature_index);
    assert_ne!(old_style_index, ligature_index);
    assert_eq!(old_style_index, metrics.measure_style_index(&old_style));
  }

  #[test]
  fn word_cjk_underline_uses_printer_descent_and_whole_twip_thickness() {
    let mut metrics = TextMetrics::new();
    for (family, size, offset, width) in [
      ("MingLiU", 7.5, 13, 3),
      ("MS Mincho", 7.5, 10, 3),
      ("Microsoft JhengHei", 7.5, 16, 3),
      ("SimSun", 10.5, 12, 5),
    ] {
      let style = crate::model::TextStyle {
        font_family: Some(Arc::from(family)),
        high_ansi_font_family: Some(Arc::from(family)),
        east_asia_font_family: Some(Arc::from(family)),
        font_size_pt: size,
        use_windows_font_metrics: true,
        wordprocessingml_font_slots: true,
        ..Default::default()
      };
      for text in ["亞洲", "AZ"] {
        let measured = metrics.wordprocessing_cjk_text_decoration_metrics(text, &style);
        assert!(
          (measured.underline_offset_pt - offset as f32 * 0.12).abs() < 0.001,
          "{family} {text}: {measured:?}"
        );
        assert!((measured.underline_width_pt - width as f32 * 0.12).abs() < 0.001);
      }
    }
  }

  #[test]
  fn gdi_device_metrics_use_integer_ppem_and_device_pixel_advances() {
    assert_eq!(gdi_device_ppem(8.04, 600.0), Some(67));
    assert_eq!(gdi_device_ppem(8.0, 0.0), None);
    assert_eq!(gdi_device_ppem(72.0, 300.0), None);
    assert!((gdi_device_advance_pt(36, 600.0) - 4.32).abs() < 0.0001);
    assert!((gdi_scaled_device_advance_pt(5.22, 600.0).unwrap() - 5.28).abs() < 0.0001);
    assert!((gdi_scaled_device_advance_pt(5.28, 600.0).unwrap() - 5.28).abs() < 0.0001);
  }

  #[test]
  fn gdi_hinted_extent_rounds_the_complete_run_to_a_device_pixel() {
    let style = test_style();
    let mut metrics = TextMetrics::new();
    let device_dpi = 600.0;
    let extent_pt = metrics
      .gdi_hinted_text_extents_pt("iiii", &style, device_dpi)
      .expect("simple hinted run")
      .positioned_width_pt;
    let extent_px = extent_pt * device_dpi / crate::units::POINTS_PER_INCH;

    assert!((extent_px - extent_px.round()).abs() < 0.0001);
  }

  #[test]
  fn printer_gdi_keeps_native_small_font_device_metrics() {
    let style = crate::docx::TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 3.48,
      kerning_minimum_size_pt: Some(f32::INFINITY),
      ligatures: Some(crate::common::OpenTypeLigatures::default()),
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    let extent = metrics
      .gdi_printer_text_extents_pt("AV A", &style, 600.0)
      .expect("Arial printer device record at 29ppem");
    // Native printer GetTextExtentPoint32W at lfHeight=-29: 65 device dots.
    assert!((extent.unpositioned_width_pt - 7.8).abs() < 1.0e-4);
  }

  #[test]
  fn vertical_word_quotation_cells_use_realized_design_metrics_and_separate_measure_cache() {
    let mut metrics = TextMetrics::new();
    // Actual IDWriteFontFace::GetDesignGlyphMetrics at2048UPEM. These
    // Latin faces have no vmtx: their independent native advanceHeight is
    // the typographic cell, not the proportional quotation-mark width.
    for (family, height) in [
      ("Corbel", 2048.0),
      ("Calibri", 2048.0),
      ("Arial", 1922.0),
      ("Times New Roman", 1829.0),
      ("DejaVu Serif Condensed", 2048.0),
    ] {
      let horizontal = crate::model::TextStyle {
        font_family: Some(Arc::from(family)),
        high_ansi_font_family: Some(Arc::from(family)),
        font_size_pt: 18.0,
        bold: true,
        wordprocessingml_font_slots: true,
        ..Default::default()
      };
      let mut vertical = horizontal.clone();
      vertical.wordprocessingml_vertical_punctuation = true;
      for quote in ["‘", "’", "“", "”"] {
        let original = metrics.measure_text(quote, &horizontal);
        let shaped = metrics.shape_text(quote, &vertical).unwrap();
        assert!(
          (shaped.width_pt - height * 18.0 / 2048.0).abs() < 0.001,
          "family={family}, quote={quote}, width={}",
          shaped.width_pt
        );
        assert_eq!(metrics.measure_text(quote, &vertical), shaped.width_pt);
        assert_eq!(metrics.measure_text(quote, &horizontal), original);
      }
      for text in ["A'B A\"B", "The Kings Experience"] {
        assert_eq!(
          metrics.measure_text(text, &horizontal),
          metrics.measure_text(text, &vertical),
          "straight quotes and ordinary letters retain horizontal metrics"
        );
      }
      for scale in [0.75, 1.0, 1.25] {
        let mut tracked = horizontal.clone();
        tracked.horizontal_scale = Some(scale);
        tracked.character_spacing_pt = 1.5;
        let mut tracked_vertical = tracked.clone();
        tracked_vertical.wordprocessingml_vertical_punctuation = true;
        let difference =
          metrics.measure_text("’", &tracked_vertical) - metrics.measure_text("’", &tracked);
        let untracked_difference =
          metrics.measure_text("’", &vertical) - metrics.measure_text("’", &horizontal);
        assert!((difference - untracked_difference * scale).abs() < 0.001);
      }
    }
  }

  #[test]
  fn upright_word_font_width_acts_on_the_vertical_paint_axis() {
    let mut metrics = TextMetrics::new();
    // Native rightVertical ruby PDF/EMF pairs: PMingLiU at29/58 device
    // pixels. Quantize the logical-width product, then invert its original
    // ratio; inverse of the rounded font-height ratio is a different matrix.
    for (size, percent, height, width_ratio) in [
      (3.5, 50, 1.68, 2.1429),
      (3.5, 75, 2.52, 1.3636),
      (3.5, 100, 3.48, 1.0),
      (7.0, 50, 3.36, 2.0714),
      (7.0, 75, 5.04, 1.3810),
      (7.0, 100, 6.96, 1.0),
    ] {
      let style = crate::model::TextStyle {
        font_family: Some(Arc::from("PMingLiU")),
        font_size_pt: size,
        horizontal_scale: Some(f32::from(percent) / 100.0),
        wordprocessing_font_width_percent: Some(percent),
        ..Default::default()
      };
      let paint = metrics.word_upright_paint_style("ㄓ", &style).unwrap();
      assert!(
        (paint.font_size_pt - height).abs() < 0.0001,
        "{size}/{percent}"
      );
      assert!(
        (paint.horizontal_scale.unwrap() - width_ratio).abs() < 0.0001,
        "{size}/{percent}"
      );
      assert!(paint.wordprocessing_font_width_percent.is_none());
      assert_eq!(style.font_size_pt, size);
    }
  }

  #[test]
  fn upright_vertical_glyph_origins_match_word_font_controls() {
    let mut metrics = TextMetrics::new();
    // Actual Office lrTb/tbRl controls: three faces, two sizes. Fullwidth A
    // has a different vmtx origin from Han in Yu Mincho, so an em-wide box
    // or a single font ascent cannot replace per-glyph vertical positioning.
    for (family, size, text, cross, inline) in [
      ("Yu Mincho", 10.5, "彼", -1.32, 9.24),
      ("Yu Mincho", 18.0, "彼", -2.16, 15.84),
      ("Yu Mincho", 10.5, "Ａ", -1.32, 9.36),
      ("Yu Mincho", 18.0, "Ａ", -2.16, 15.96),
      ("MS Mincho", 10.5, "彼", -1.44, 9.12),
      ("MS Mincho", 18.0, "彼", -2.52, 15.48),
      ("MS Gothic", 10.5, "彼", -1.44, 9.12),
      ("MS Gothic", 18.0, "彼", -2.52, 15.48),
    ] {
      let style = crate::model::TextStyle {
        font_family: Some(Arc::from(family)),
        font_size_pt: size,
        ..Default::default()
      };
      let actual = metrics.word_upright_glyph_offset(text, &style).unwrap();
      assert!(
        (actual.0 - cross).abs() < 0.0001,
        "{family} {size} {text}: {actual:?}"
      );
      assert!(
        (actual.1 - inline).abs() < 0.0001,
        "{family} {size} {text}: {actual:?}"
      );
    }
  }

  #[test]
  fn word_pathing_character_metrics_match_native_line_service_cells() {
    let style = crate::model::TextStyle {
      font_family: Some(Arc::from("DejaVu Sans")),
      font_size_pt: 10.0,
      kerning_minimum_size_pt: Some(f32::INFINITY),
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    // Word's private ITextPrimitive initialization inputs, not inferred PDF
    // origins. Repeated spaces and the final e distinguish line balancing
    // from independently rounded printer advances.
    for (text, expected) in [
      (
        " Air Quality Roundtable",
        &[
          26, 57, 23, 34, 27, 65, 53, 51, 23, 23, 33, 50, 26, 58, 51, 53, 53, 53, 33, 51, 53, 23,
          51,
        ][..],
      ),
      (
        "Williams Lake",
        &[82, 23, 23, 23, 23, 51, 82, 43, 27, 46, 51, 48, 52][..],
      ),
    ] {
      let input = metrics
        .word_printer_character_metrics(text, &style)
        .unwrap();
      assert_eq!(
        crate::common::wordprocessing_device::balance_advances(&input),
        expected,
        "{text}"
      );
    }
    assert_eq!(metrics.word_natural_instances.instances.len(), 1);
  }

  #[test]
  fn word_positioned_character_metrics_keep_the_native_kerning_branch() {
    let mut metrics = TextMetrics::new();
    let style = crate::model::TextStyle {
      font_family: Some(Arc::from("Times New Roman")),
      font_size_pt: 14.0,
      kerning_minimum_size_pt: Some(1.0),
      ..Default::default()
    };
    // Independent MSLS70 inputs from the enabled/disabled 3-font matrix;
    // the PDF consumer checks the same native contract after font realization.
    let text = "Universal PROBE minimum WHITE 01234";
    let positioned = metrics
      .word_printer_character_metrics(text, &style)
      .unwrap();
    assert_eq!(
      positioned.iter().map(|pair| pair.1).collect::<Vec<_>>(),
      [
        84, 59, 33, 59, 52, 39, 46, 52, 33, 29, 65, 78, 84, 78, 71, 29, 91, 33, 59, 33, 91, 59, 91,
        27, 110, 84, 39, 71, 71, 29, 59, 59, 59, 59, 59
      ],
    );
    let unkerned = metrics
      .word_printer_character_metrics(
        text,
        &crate::model::TextStyle {
          kerning_minimum_size_pt: Some(f32::INFINITY),
          ..style
        },
      )
      .unwrap();
    assert_eq!(unkerned[0].1, 85);
    assert_eq!(metrics.word_natural_instances.design_units.len(), 1);
    assert_eq!(metrics.word_natural_instances.instances.len(), 1);
  }

  #[test]
  fn word_envelope_character_metrics_match_native_printer_cells() {
    let mut metrics = TextMetrics::new();
    // Actual GFX paired-envelope glyph inputs at 600 dpi. These retain
    // line-service balancing (including differing repeated spaces/t's),
    // rather than independently rounding each glyph's design advance.
    let mut observed = Vec::new();
    let mut expected = Vec::new();
    for (font_size_pt, cells) in [
      (
        9.0,
        [37, 38, 34, 26, 17, 56, 18, 26, 40, 17, 56, 37, 27, 41],
      ),
      (
        18.0,
        [74, 76, 69, 52, 34, 112, 37, 52, 81, 33, 112, 74, 53, 80],
      ),
      (
        36.0,
        [
          149, 151, 138, 104, 68, 224, 74, 103, 161, 68, 224, 148, 107, 160,
        ],
      ),
    ] {
      let style = crate::model::TextStyle {
        font_family: Some(Arc::from("Calibri")),
        font_size_pt,
        bold: true,
        kerning_minimum_size_pt: Some(f32::INFINITY),
        ..Default::default()
      };
      let input = metrics
        .word_printer_character_metrics("Text with warp", &style)
        .expect("simple printer cells, including 300 ppem");
      observed.push(crate::common::wordprocessing_device::balance_advances(
        &input,
      ));
      expected.push(cells.to_vec());
    }
    assert_eq!(observed, expected);
    assert_eq!(metrics.word_natural_instances.instances.len(), 3);
  }

  #[test]
  fn drawingml_printer_cells_match_native_font_size_and_kerning_controls() {
    let mut metrics = TextMetrics::new();
    // Actual GFX glyph input/cell/cursor observations at 600 dpi; at 22pt
    // the authored kern=12pt threshold enables Calibri/Arial pair adjustments.
    for (family, expected) in [
      (
        "Monotype Corsiva",
        [
          [44, 20, 18, 20, 19, 10, 41, 20, 21],
          [87, 41, 36, 39, 39, 20, 83, 40, 40],
          [175, 80, 74, 77, 77, 41, 165, 81, 81],
        ],
      ),
      (
        "Calibri",
        [
          [40, 21, 24, 24, 22, 10, 47, 23, 23],
          [80, 42, 48, 47, 44, 21, 94, 46, 47],
          [159, 83, 93, 93, 88, 42, 188, 93, 92],
        ],
      ),
      (
        "Arial",
        [
          [42, 20, 26, 26, 26, 13, 49, 25, 26],
          [84, 40, 51, 54, 51, 25, 98, 51, 51],
          [168, 82, 98, 107, 102, 51, 197, 102, 102],
        ],
      ),
    ] {
      for (size, expected) in [5.5, 11.0, 22.0].into_iter().zip(expected) {
        let style = crate::model::TextStyle {
          font_family: Some(Arc::from(family)),
          font_size_pt: size,
          kerning_minimum_size_pt: Some(12.0),
          ..Default::default()
        };
        assert_eq!(
          metrics.drawingml_printer_character_cells("Школа №14", &style, false),
          Some(expected.to_vec()),
          "{family} {size}pt"
        );
      }
    }
  }

  #[test]
  fn powerpoint_printer_cells_round_truetype_advances_before_integer_dots() {
    let mut metrics = TextMetrics::new();
    // GetCharWidth32W at 300 ppem. T advances 204.4921875 design pixels.
    let style = crate::model::TextStyle {
      font_family: Some(Arc::from("Verdana")),
      font_size_pt: 36.0,
      bold: true,
      ..Default::default()
    };
    let paint = metrics
      .powerpoint_text_paint_advances_pt("Th", 0, &style, &mut Default::default())
      .unwrap();
    assert_eq!(&*paint.advances_pt, &[205.0 * 0.12, 214.0 * 0.12]);
  }

  #[test]
  fn powerpoint_simulated_bold_corrects_the_boundary_before_the_next_cell() {
    let mut metrics = TextMetrics::new();
    let style = crate::model::TextStyle {
      font_family: Some(Arc::from("Lucida Sans Unicode")),
      font_size_pt: 48.0,
      bold: true,
      ..Default::default()
    };
    // PowerPoint's flat vector export places the following i glyphs at
    // these origins. The last two reach a 4.5-dot lead on either side
    // of the master grid's half-dot rounding threshold.
    for (text, index, dots) in [
      ("Brainstorming", 3, 617),
      ("Brainstorming", 10, 2119),
      ("Session", 4, 849),
      ("WWiaio", 4, 1025),
    ] {
      let paint = metrics
        .powerpoint_text_paint_advances_pt(text, 0, &style, &mut Default::default())
        .unwrap();
      let advance = paint.advances_pt[..index].iter().sum::<f32>();
      assert_eq!((advance / 0.12).round() as i32, dots, "{text}[{index}]");
    }
  }

  #[test]
  fn powerpoint_simulated_bold_keeps_master_and_printer_advances_separate() {
    let mut metrics = TextMetrics::new();
    for (font, size, regular, bold) in [
      ("Algerian", 54.0, 1359, 1363),
      ("Impact", 24.0, 478, 481),
      ("Monotype Corsiva", 12.0, 184, 187),
    ] {
      for (simulated, dots) in [(false, regular), (true, bold)] {
        let style = crate::model::TextStyle {
          font_family: Some(Arc::from(font)),
          font_size_pt: size,
          bold: simulated,
          ..Default::default()
        };
        let paint = metrics
          .powerpoint_text_paint_advances_pt("Score", 0, &style, &mut Default::default())
          .unwrap();
        assert_eq!(
          (paint.advances_pt.iter().sum::<f32>() / 0.12).round() as i32,
          dots
        );
      }
    }
  }

  #[test]
  fn drawingml_printer_cells_match_native_synthetic_bold_glyph_paths() {
    let mut metrics = TextMetrics::new();
    for (text, size, expected) in [
      ("ЮНЫЕ", 32.0, vec![255, 181, 246, 166]),
      ("ЭКОЛОГИ", 24.0, vec![104, 132, 120, 124, 121, 110, 136]),
      ("ЮГРЫ", 32.0, vec![255, 147, 144, 245]),
    ] {
      let style = crate::model::TextStyle {
        font_family: Some(Arc::from("Monotype Corsiva")),
        font_size_pt: size,
        bold: true,
        wordprocessingml_font_slots: true,
        kerning_minimum_size_pt: Some(12.0),
        ..Default::default()
      };
      assert_eq!(
        metrics.drawingml_printer_character_cells(text, &style, true),
        Some(expected),
        "{text} {size}pt"
      );
      // Warped bold sources need their own contour-fitting contract; this
      // admission does not silently move those runs onto the regular fitter.
      assert!(
        metrics
          .drawingml_printer_character_cells(text, &style, false)
          .is_none()
      );
    }
  }

  #[test]
  fn printer_character_advances_use_native_hint_programs() {
    let style = crate::docx::TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 7.08,
      kerning_minimum_size_pt: Some(f32::INFINITY),
      ligatures: Some(crate::common::OpenTypeLigatures::default()),
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    let advances = metrics
      .excel_unrotated_character_advances_pt("CS Worksheet  (the Child Support Worksheet)", &style)
      .expect("Arial59 printer glyph metrics");
    // Independent native GetTextExtentPoint32W single-character readback.
    // In particular W is58dots, although its unhinted outline rounds to56.
    let native_dots = [
      43, 39, 16, 58, 33, 20, 30, 30, 33, 33, 33, 16, 16, 16, 20, 16, 33, 33, 16, 43, 33, 13, 13,
      33, 16, 39, 33, 33, 33, 33, 20, 16, 16, 58, 33, 20, 30, 30, 33, 33, 33, 16, 20,
    ];
    assert_eq!(advances.len(), native_dots.len());
    for (actual, dots) in advances.iter().zip(native_dots) {
      assert!((actual - dots as f32 * 0.12).abs() < 1.0e-4);
    }
    let glyph_count = metrics.gdi_hinting_instances.glyph_advances.len();
    metrics
      .gdi_printer_text_extents_pt("CS Worksheet  (the Child Support Worksheet)", &style, 600.0)
      .expect("same printer glyphs used for string extent");
    assert_eq!(
      metrics.gdi_hinting_instances.glyph_advances.len(),
      glyph_count
    );
  }

  #[test]
  fn gdi_hinting_instance_is_reused_across_text_runs() {
    let style = test_style();
    let mut metrics = TextMetrics::new();
    let device_dpi = 600.0;

    metrics
      .gdi_hinted_text_extents_pt("iiii", &style, device_dpi)
      .expect("first simple hinted run");
    let instance_count = metrics.gdi_hinting_instances.instances.len();
    assert!(instance_count > 0);

    metrics
      .gdi_hinted_text_extents_pt("WWWW", &style, device_dpi)
      .expect("second simple hinted run");
    assert_eq!(
      metrics.gdi_hinting_instances.instances.len(),
      instance_count
    );
  }

  #[test]
  fn gdi_uniform_device_spacing_rejects_nonuniform_advance_changes() {
    let spacing = uniform_character_spacing_from_advances(&[5.22, 5.22, 5.22], &[5.28, 5.28, 5.28])
      .expect("uniform spacing");
    assert!((spacing - 0.06).abs() < 0.0001);
    assert!(uniform_character_spacing_from_advances(&[5.22, 5.22], &[5.28, 5.16]).is_none());
    assert!(uniform_character_spacing_from_advances(&[5.22], &[5.28]).is_none());
  }

  #[test]
  fn east_asian_fixed_pitch_uses_two_rounded_half_cells() {
    let mut metrics = TextMetrics::new();
    for (family, full) in [("SimHei", 84), ("KaiTi", 84), ("SimSun", 83)] {
      for (size, half, whole) in [(9.96, 42, full), (11.04, 46, 92)] {
        for bold in [false, true] {
          let style = TextStyle {
            font_family: Some(family.into()),
            font_size: Pt(size),
            bold,
            ..TextStyle::default()
          };
          let advances = metrics
            .excel_unrotated_character_advances_pt("0中", &style)
            .unwrap();
          for (advance, dots) in advances.iter().zip([half, whole]) {
            assert_eq!(
              (advance / 0.12).round() as i32,
              dots + i32::from(bold),
              "{family} {size} {bold}"
            );
          }
        }
      }
    }
  }

  #[test]
  fn synthetic_bold_spacing_matches_windows_device_widths() {
    let mut metrics = TextMetrics::new();
    for (size, expected_advance) in [(9.48, 4.92), (13.32, 6.84), (17.16, 8.76)] {
      let style = TextStyle {
        font_family: Some("SimHei".into()),
        font_size: Pt(size),
        bold: true,
        ..TextStyle::default()
      };
      let spacing = metrics
        .gdi_synthetic_bold_character_spacing_pt("Blood Pressure Tracker", &style, 600.0)
        .expect("SimHei synthetic bold");
      assert!((size * 0.5 + spacing - expected_advance).abs() < 0.0001);
      let regular = TextStyle {
        bold: false,
        ..style
      };
      assert!(
        metrics
          .gdi_synthetic_bold_character_spacing_pt("Blood", &regular, 600.0)
          .is_none()
      );
    }
    let real_bold = TextStyle {
      font_family: Some("Arial".into()),
      bold: true,
      ..TextStyle::default()
    };
    assert!(
      metrics
        .gdi_synthetic_bold_character_spacing_pt("Blood", &real_bold, 600.0)
        .is_none()
    );
  }

  #[test]
  fn quarter_turn_fits_hinted_text_and_paints_outline_advances() {
    let mut metrics = TextMetrics::new();
    let mut style = TextStyle {
      font_family: Some("Arial".into()),
      font_size: Pt(4.8),
      bold: true,
      ..TextStyle::default()
    };
    for angle in [-90.0, 90.0] {
      let (width, padding) = metrics
        .excel_rotated_layout_extents_pt("Spring Hill Engine", &style, angle)
        .expect("40 ppem printer extent");
      assert!((width - 40.68).abs() < 0.0001);
      assert!((padding - 1.56).abs() < 0.0001);
    }
    for (size, letter, dots) in [(4.8, "n", 24.0), (4.68, "M", 33.0)] {
      style.font_size = Pt(size);
      let advances = metrics
        .excel_quarter_turn_advances_pt(letter, &style)
        .unwrap();
      assert!((advances[0] - dots * 0.12).abs() < 0.0001);
    }
  }

  #[test]
  fn rotated_alignment_extent_matches_office_top_bottom_controls() {
    let mut metrics = TextMetrics::new();
    for (size, text, width, padding) in [
      (7.08, "CCCCCCCCCC", 37.2, 2.04),
      (4.68, "CCCCCCCCCC", 25.2, 1.56),
      (7.08, "Constructed Key Field", 78.12, 2.04),
    ] {
      let style = TextStyle {
        font_family: Some("SimSun".into()),
        font_size: Pt(size),
        bold: true,
        ..TextStyle::default()
      };
      let actual = metrics
        .excel_rotated_layout_extents_pt(text, &style, 45.0)
        .expect("simple printer text");
      assert!((actual.0 - width).abs() < 0.0001, "{actual:?}");
      assert!((actual.1 - padding).abs() < 0.0001, "{actual:?}");
    }
  }

  #[test]
  fn rotated_printer_advances_match_office_xps_device_projection() {
    let mut metrics = TextMetrics::new();
    for (bold, angle, expected) in [
      (true, 15.0, [3.6, 3.456]),
      (true, 30.0, [3.6, 3.48]),
      (true, 45.0, [3.552, 3.552]),
      (true, 60.0, [3.6, 3.432]),
      (false, 15.0, [3.456, 3.456]),
      (false, 30.0, [3.48, 3.432]),
      (false, 45.0, [3.552, 3.384]),
      (false, 60.0, [3.432, 3.432]),
    ] {
      let style = TextStyle {
        font_family: Some("SimSun".into()),
        font_size: Pt(7.08),
        bold,
        ..TextStyle::default()
      };
      for sign in [-1.0, 1.0] {
        let advances = metrics
          .excel_oblique_text_layout("CCCCCCCCCC", &style, angle * sign, false)
          .expect("simple slanted run")
          .advances_pt;
        for (index, advance) in advances.iter().enumerate() {
          assert!(
            (advance - expected[index % 2]).abs() < 0.0001,
            "bold={bold}, angle={angle}, character={index}: {advance}"
          );
        }
      }
      assert!(
        metrics
          .excel_oblique_text_layout("CC", &style, 90.0, false)
          .is_none()
      );
    }
  }

  #[test]
  fn oversized_windows_metrics_are_fitted_proportionally_into_the_line_box() {
    let font_size_pt = 24.0;
    let line_height_pt = font_size_pt * 1.2;
    let windows_ascent_pt = 2_254.0 / 2_048.0 * font_size_pt;
    let windows_descent_pt = 634.0 / 2_048.0 * font_size_pt;

    let baseline =
      fit_windows_baseline_to_line(windows_ascent_pt, windows_descent_pt, line_height_pt);

    assert!((baseline - 22.48).abs() < 0.01);
    assert_eq!(fit_windows_baseline_to_line(9.0, 3.0, 14.4), 9.0);
  }

  #[test]
  fn automatic_script_lines_preserve_retained_charset_and_original_font_size() {
    use ooxmlsdk_fonts::{FontCharset, FontFamilyClass, FontPitch};
    let mut metrics = TextMetrics::new();
    for (family, class) in [
      ("Liberation Serif", FontFamilyClass::Serif),
      ("Calibri", FontFamilyClass::SansSerif),
      ("Arial", FontFamilyClass::SansSerif),
    ] {
      for charset in [FontCharset::Ansi, FontCharset::Other(1)] {
        let original = crate::model::TextStyle {
          font_family: Some(family.into()),
          font_family_class: Some(class),
          font_charset: Some(charset),
          font_pitch: Some(FontPitch::Variable),
          font_size_pt: 36.0,
          wordprocessingml_font_slots: true,
          ..Default::default()
        };
        let automatic = crate::model::TextStyle {
          font_size_pt: 23.5,
          automatic_escapement_font_size_pt: Some(36.0),
          baseline_shift_pt: 16.5,
          ..original.clone()
        };
        assert_eq!(
          metrics.line_vertical_metrics_for_text("i", &automatic),
          metrics.line_vertical_metrics_for_text("i", &original),
          "{family}/{charset:?}: Native ordinary and superscript lines share the original cell"
        );
        assert!(
          metrics
            .vertical_metrics_for_text("i", &automatic)
            .line_height_pt()
            < metrics
              .line_vertical_metrics_for_text("i", &automatic)
              .line_height_pt()
        );
      }
    }
  }

  #[test]
  fn word_default_charset_line_leading_matches_native_font_records() {
    use ooxmlsdk_fonts::{FontCharset, FontFamilyClass, FontPitch};
    let mut metrics = TextMetrics::new();
    for (family, class, pitch, expected_step) in [
      (
        "Liberation Serif",
        FontFamilyClass::Serif,
        FontPitch::Variable,
        17.28,
      ),
      (
        "Liberation Sans",
        FontFamilyClass::SansSerif,
        FontPitch::Variable,
        17.4,
      ),
      (
        "Calibri",
        FontFamilyClass::SansSerif,
        FontPitch::Variable,
        19.08,
      ),
      (
        "Courier New",
        FontFamilyClass::Fixed,
        FontPitch::Fixed,
        17.64,
      ),
      (
        "Arial",
        FontFamilyClass::SansSerif,
        FontPitch::Variable,
        13.8,
      ),
      (
        "Times New Roman",
        FontFamilyClass::Serif,
        FontPitch::Variable,
        13.8,
      ),
    ] {
      let style = TextStyle {
        font_family: Some(family.into()),
        font_family_class: Some(class),
        font_charset: Some(FontCharset::Other(1)),
        font_pitch: Some(pitch),
        font_size: Pt(12.0),
        wordprocessingml_font_slots: true,
        ..TextStyle::default()
      };
      // Native PDF steps are rounded to the export device; allow one twip.
      let actual = metrics.line_vertical_metrics_for_text("Text", &style);
      assert!(
        (actual.line_height_pt() - expected_step).abs() < 0.05,
        "{family}: {actual:?}"
      );
      let implicit_mark = metrics
        .wordprocessingml_paragraph_mark_line_metrics(&style)
        .unwrap_or_else(|| metrics.line_vertical_metrics(&style));
      assert!(
        (implicit_mark.line_height_pt() - expected_step).abs() < 0.05,
        "{family} paragraph mark: {implicit_mark:?}"
      );
      let physical = metrics.vertical_metrics(&style);
      let drawing = TextStyle {
        wordprocessingml_font_slots: false,
        ..style.clone()
      };
      assert_eq!(
        metrics.line_vertical_metrics_for_text("Text", &drawing),
        physical
      );
      let ansi = TextStyle {
        font_charset: Some(FontCharset::Ansi),
        ..style.clone()
      };
      assert_eq!(
        metrics.line_vertical_metrics_for_text("Text", &ansi),
        physical
      );
      let automatic_family = TextStyle {
        font_family_class: None,
        ..style
      };
      assert_eq!(
        metrics.line_vertical_metrics_for_text("Text", &automatic_family),
        physical
      );
    }
  }

  #[test]
  fn word_default_charset_arabic_uses_the_normalized_physical_cell() {
    use ooxmlsdk_fonts::{FontCharset, FontFamilyClass, FontPitch};
    let mut metrics = TextMetrics::new();
    for size in [12.0, 15.0] {
      for text in ["Test", "فهرست موضوعات"] {
        let physical_style = crate::model::TextStyle {
          font_family: Some("Traditional Arabic".into()),
          complex_font_family: Some("Traditional Arabic".into()),
          font_family_class: Some(FontFamilyClass::Serif),
          complex_font_family_class: Some(FontFamilyClass::Serif),
          font_pitch: Some(FontPitch::Variable),
          complex_font_pitch: Some(FontPitch::Variable),
          font_size_pt: size,
          complex_font_size_pt: Some(size),
          ..Default::default()
        };
        let physical = metrics.vertical_metrics_for_text(text, &physical_style);
        // Isolated Word exports normalize every declaration to B2; the Latin
        // and Arabic runs share the same cell without DEFAULT_CHARSET leading.
        for charset in [
          Some(FontCharset::Other(1)),
          Some(FontCharset::Ansi),
          Some(FontCharset::Other(178)),
          None,
        ] {
          let style = crate::model::TextStyle {
            font_charset: charset,
            complex_font_charset: charset,
            wordprocessingml_font_slots: true,
            ..physical_style.clone()
          };
          assert_eq!(
            metrics.line_vertical_metrics_for_text(text, &style),
            physical,
            "{text}/{size}pt/{charset:?}"
          );
        }
      }
    }
  }

  #[test]
  fn word_pictorial_default_charset_uses_its_typographic_logical_cell() {
    use ooxmlsdk_fonts::{FontCharset, FontFamilyClass, FontPitch};
    let mut metrics = TextMetrics::new();
    let style = TextStyle {
      font_family: Some("OpenSymbol".into()),
      font_charset: Some(FontCharset::Other(1)),
      font_pitch: Some(FontPitch::Variable),
      font_size: Pt(10.0),
      wordprocessingml_font_slots: true,
      ..TextStyle::default()
    };
    let logical = metrics.line_vertical_metrics_for_text("◦", &style);
    // Actual native inline controls advance 13.75pt and put the baseline
    // 10.1pt below the line top, rounded independently on the export device.
    assert!(
      (logical.line_height_pt() - 13.75).abs() < 0.13,
      "{logical:?}"
    );
    assert!((logical.directwrite_baseline_offset_pt - 10.1).abs() < 0.13);
    assert_eq!(
      metrics.wordprocessingml_paragraph_mark_line_metrics(&style),
      Some(logical)
    );
    let physical = metrics.vertical_metrics(&style);
    for opposite in [
      TextStyle {
        font_charset: Some(FontCharset::Ansi),
        ..style.clone()
      },
      TextStyle {
        font_charset: Some(FontCharset::Symbol),
        ..style.clone()
      },
      TextStyle {
        font_charset: None,
        ..style.clone()
      },
      TextStyle {
        font_family_class: Some(FontFamilyClass::Decorative),
        ..style.clone()
      },
      TextStyle {
        font_pitch: None,
        ..style.clone()
      },
      TextStyle {
        wordprocessingml_font_slots: false,
        ..style.clone()
      },
    ] {
      assert_eq!(
        metrics.line_vertical_metrics_for_text("◦", &opposite),
        physical
      );
    }
    let larger = TextStyle {
      font_size: Pt(12.0),
      ..style
    };
    let larger = metrics.line_vertical_metrics_for_text("◦", &larger);
    // Independent 12pt number-label controls expose the same ascent owner.
    assert!((larger.directwrite_baseline_offset_pt - 12.02).abs() < 0.05);
  }

  #[test]
  fn word_static_leading_keeps_font_descent_in_a_two_point_larger_cell() {
    use crate::model::TextStyle;

    let mut metrics = TextMetrics::new();
    for (family, size) in [("Times New Roman", 14.0), ("Calibri", 18.0)] {
      let ordinary = TextStyle {
        font_family: Some(family.into()),
        font_size_pt: size,
        use_windows_font_metrics: true,
        wordprocessingml_font_slots: true,
        ..TextStyle::default()
      };
      let fixed = TextStyle {
        wordprocessingml_static_leading: true,
        ..ordinary.clone()
      };
      let line = metrics.line_vertical_metrics_for_text("Heading", &ordinary);
      let adjusted = metrics.line_vertical_metrics_for_text("Heading", &fixed);
      assert_eq!(adjusted.line_height_pt(), size + 2.0);
      assert_eq!(
        adjusted.descent_pt,
        line.line_height_pt() - line.directwrite_baseline_offset_pt
      );
      assert_eq!(
        metrics.vertical_metrics(&ordinary),
        metrics.vertical_metrics(&fixed)
      );
      let common = Box::new(crate::model::common_text_style(fixed));
      assert_eq!(
        metrics.line_vertical_metrics_for_text("Heading", &common),
        adjusted
      );
    }
  }

  #[test]
  fn word_no_leading_uses_native_legacy_lines_and_keeps_physical_font_metrics() {
    let mut metrics = TextMetrics::new();
    // Actual Word mode14 controls at12pt. Calibri has no removable leading;
    // LiberationSerif and TimesNewRoman distinguish the extra font gap.
    for (family, native_off, native_on) in [
      ("Liberation Serif", 13.8, 13.32),
      ("Times New Roman", 13.8, 13.32),
      ("Calibri", 14.64, 14.64),
    ] {
      let off = crate::model::TextStyle {
        font_family: Some(family.into()),
        font_size_pt: 12.0,
        use_windows_font_metrics: true,
        wordprocessingml_font_slots: true,
        ..Default::default()
      };
      let on = crate::model::TextStyle {
        wordprocessingml_no_leading: true,
        ..off.clone()
      };
      let physical = metrics.vertical_metrics(&off);
      let ordinary = metrics.line_vertical_metrics_for_text("Heading", &off);
      let adjusted = metrics.line_vertical_metrics_for_text("Heading", &on);
      assert!(
        (ordinary.line_height_pt() - native_off).abs() < 0.06,
        "{family}: {ordinary:?}"
      );
      assert!(
        (adjusted.line_height_pt() - native_on).abs() < 0.06,
        "{family}: {adjusted:?}"
      );
      assert_eq!(metrics.vertical_metrics(&on), physical);
      assert_eq!(
        metrics.measure_text("Heading", &on),
        metrics.measure_text("Heading", &off)
      );
      let common = Box::new(crate::model::common_text_style(on));
      assert!(common.wordprocessingml_no_leading());
      assert_eq!(
        metrics.line_vertical_metrics_for_text("Heading", &common),
        adjusted
      );
      let automatic = AutomaticEscapementMetricsStyle {
        style: &common,
        font_size_pt: 12.0,
        complex_font_size_pt: None,
      };
      assert!(automatic.wordprocessingml_no_leading());
      assert_eq!(
        metrics.line_vertical_metrics_for_text("Heading", &automatic),
        adjusted
      );
    }
  }

  #[test]
  fn word_emphasis_native_line_reserve_does_not_change_physical_font_metrics() {
    use crate::model::TextStyle;
    use ooxmlsdk::schemas::schemas_openxmlformats_org_wordprocessingml_2006_main as w;
    let mut metrics = TextMetrics::new();
    for (family, size, expected) in [
      ("Calibri", 8.0, 2.52),
      ("Calibri", 11.0, 3.36),
      ("Calibri", 20.0, 6.12),
      ("Arial", 11.0, 3.12),
      ("MS Mincho", 11.0, 3.60),
    ] {
      let ordinary = TextStyle {
        font_family: Some(family.into()),
        font_size_pt: size,
        wordprocessingml_font_slots: true,
        use_windows_font_metrics: true,
        east_asia_language: Some("ja-JP".into()),
        ..TextStyle::default()
      };
      let baseline =
        metrics.line_vertical_metrics_for_text("nonedotcommacircleunderDot", &ordinary);
      let physical = metrics.vertical_metrics_for_text("nonedotcommacircleunderDot", &ordinary);
      for mark in [w::EmphasisMarkValues::Dot, w::EmphasisMarkValues::UnderDot] {
        let emphasized = TextStyle {
          wordprocessing_emphasis_mark: Some(mark),
          ..ordinary.clone()
        };
        let actual =
          metrics.line_vertical_metrics_for_text("nonedotcommacircleunderDot", &emphasized);
        assert_eq!(
          metrics.vertical_metrics_for_text("nonedotcommacircleunderDot", &emphasized),
          physical
        );
        assert_eq!(
          metrics.line_vertical_metrics_for_text(" \u{a0}", &emphasized),
          metrics.line_vertical_metrics_for_text(" \u{a0}", &ordinary)
        );
        let reserve = actual.line_height_pt() - baseline.line_height_pt();
        assert!(
          (reserve - expected).abs() < 0.12,
          "{family} {size}: {reserve} vs Native {expected}"
        );
        if mark == w::EmphasisMarkValues::Dot {
          assert!(
            (actual.directwrite_baseline_offset_pt
              - baseline.directwrite_baseline_offset_pt
              - reserve)
              .abs()
              < 0.0001
          );
        } else {
          assert_eq!(
            actual.directwrite_baseline_offset_pt,
            baseline.directwrite_baseline_offset_pt
          );
        }
      }
    }
  }

  #[test]
  fn wordprocessingml_cjk_capability_adds_symmetric_side_leading() {
    let metrics = TextVerticalMetrics {
      font_design_unit_pt: 0.0,
      ascent_pt: 20.0,
      descent_pt: 6.0,
      windows_line_height_pt: 26.0,
      line_gap_pt: 0.0,
      baseline_offset_pt: 20.0,
      directwrite_baseline_offset_pt: 20.0,
      wordprocessingml_cjk_line_metrics: true,
    };
    let style = TextStyle {
      wordprocessingml_font_slots: true,
      wordprocessingml_cjk_line_metrics: true,
      ..TextStyle::default()
    };

    let adjusted = wordprocessingml_line_vertical_metrics(&style, metrics);
    // Native legacy NSimSun/DengXian/Batang pairs keep this CJK line owner
    // with noLeading both off and on, independently of the Latin font gap.
    let no_leading = TextStyle {
      wordprocessingml_no_leading: true,
      ..style.clone()
    };
    assert_eq!(
      wordprocessingml_line_vertical_metrics(&no_leading, metrics),
      adjusted
    );
    assert!((adjusted.ascent_pt - 23.9).abs() < 0.0001);
    assert!((adjusted.descent_pt - 9.9).abs() < 0.0001);
    assert!((adjusted.line_height_pt() - 33.8).abs() < 0.0001);
    assert!((adjusted.baseline_offset_pt - 23.9).abs() < 0.0001);
    assert!((adjusted.directwrite_baseline_offset_pt - 23.9).abs() < 0.0001);

    let with_intrinsic_leading = TextVerticalMetrics {
      line_gap_pt: 4.0,
      ..metrics
    };
    let adjusted = wordprocessingml_line_vertical_metrics(&style, with_intrinsic_leading);
    assert!((adjusted.ascent_pt - 21.9).abs() < 0.0001);
    assert!((adjusted.descent_pt - 7.9).abs() < 0.0001);
    assert!((adjusted.line_height_pt() - 33.8).abs() < 0.0001);
    assert!((adjusted.baseline_offset_pt - 21.9).abs() < 0.0001);
    assert!((adjusted.directwrite_baseline_offset_pt - 21.9).abs() < 0.0001);

    let drawingml = TextStyle::default();
    assert_eq!(
      wordprocessingml_line_vertical_metrics(&drawingml, metrics),
      metrics
    );
    let no_leading_unset = TextStyle {
      wordprocessingml_font_slots: true,
      ..TextStyle::default()
    };
    assert_eq!(
      wordprocessingml_line_vertical_metrics(&no_leading_unset, metrics),
      metrics
    );
    // Native noLeading/useFELayout controls leave actual Word text's CJK
    // line cell unchanged. The no-text API above still exposes raw metrics.
    let text_adjusted = wordprocessingml_text_line_vertical_metrics(&no_leading_unset, metrics);
    assert!((text_adjusted.line_height_pt() - 33.8).abs() < 0.0001);
    assert!((text_adjusted.directwrite_baseline_offset_pt - 23.9).abs() < 0.0001);
    assert_eq!(
      wordprocessingml_text_line_vertical_metrics(&drawingml, metrics),
      metrics
    );
    assert_eq!(
      wordprocessingml_line_vertical_metrics(
        &style,
        TextVerticalMetrics {
          wordprocessingml_cjk_line_metrics: false,
          ..metrics
        },
      ),
      TextVerticalMetrics {
        wordprocessingml_cjk_line_metrics: false,
        ..metrics
      }
    );
  }

  #[test]
  fn word_cjk_side_leading_rounds_in_the_font_design_grid_before_scaling() {
    for (family, units, height_units) in [
      ("SimSun", 256.0, 332.0),
      ("Meiryo", 2048.0, 3994.0),
      ("Malgun Gothic", 2048.0, 3542.0),
      ("Yu Gothic", 2048.0, 3426.0),
      ("Yu Mincho", 2048.0, 3426.0),
    ] {
      let mut metrics = TextMetrics::new();
      for size in [8.0, 10.5, 12.0, 24.0] {
        let style = crate::model::TextStyle {
          font_family: Some(family.into()),
          high_ansi_font_family: Some(family.into()),
          east_asia_font_family: Some(family.into()),
          font_size_pt: size,
          wordprocessingml_font_slots: true,
          wordprocessingml_cjk_line_metrics: true,
          use_windows_font_metrics: true,
          ..Default::default()
        };
        let physical = metrics.vertical_metrics_for_text("ABC", &style);
        let line = metrics.line_vertical_metrics_for_text("ABC", &style);
        assert!((line.font_design_unit_pt - size / units).abs() < 0.00001);
        assert!(
          (line.line_height_pt() - height_units / units * size).abs() < 0.001,
          "{family} / {size}: {line:?}"
        );
        assert_eq!(metrics.vertical_metrics_for_text("ABC", &style), physical);
      }
    }
    // Synthetic metrics do not invent a design grid.
    assert_eq!(wordprocessingml_cjk_side_leading_pt(20.0, 0.0), 3.0);
  }

  #[test]
  fn word_cjk_external_leading_centers_the_line_baseline_without_changing_height() {
    let mut metrics = TextMetrics::new();
    for family in ["SimSun", "SimHei", "KaiTi"] {
      let style = crate::model::TextStyle {
        font_family: Some(family.into()),
        high_ansi_font_family: Some(family.into()),
        east_asia_font_family: Some(family.into()),
        font_size_pt: 10.5,
        wordprocessingml_font_slots: true,
        wordprocessingml_cjk_line_metrics: true,
        use_windows_font_metrics: true,
        ..Default::default()
      };
      let physical = metrics.vertical_metrics_for_text("BASE", &style);
      for text in ["BASE", "中文"] {
        let line = metrics.line_vertical_metrics_for_text(text, &style);
        // Native configured output: 10.56pt alignment baseline and a
        // 332/256em single-line cell, with independent printer rounding.
        assert!(
          (line.directwrite_baseline_offset_pt - 10.56).abs() < 0.06,
          "{family}: {line:?}"
        );
        assert!(
          (line.line_height_pt() - 13.6171875).abs() < 0.001,
          "{family}"
        );
        assert_eq!(metrics.vertical_metrics_for_text("BASE", &style), physical);
      }
      let mark = metrics
        .wordprocessingml_paragraph_mark_line_metrics(&style)
        .unwrap();
      assert!((mark.directwrite_baseline_offset_pt - 10.56).abs() < 0.06);
      assert!((mark.line_height_pt() - 13.6171875).abs() < 0.001);
    }
  }

  #[test]
  fn word_cjk_text_line_metrics_ignore_the_legacy_switch_and_keep_geometry_physical() {
    let mut metrics = TextMetrics::new();
    // Face design heights plus rounded per-side padding: 2134+2*320,
    // 256+2*38 and1024+2*154, independently of the legacy switch.
    for (family, expected_height) in [
      ("DengXian", 14.899414),
      ("SimSun", 14.265625),
      ("Batang", 14.308594),
    ] {
      let mut previous_line = None;
      for legacy_cjk_switch in [false, true] {
        let style = crate::model::TextStyle {
          font_family: Some(Arc::from(family)),
          high_ansi_font_family: Some(Arc::from(family)),
          east_asia_font_family: Some(Arc::from(family)),
          font_size_pt: 11.0,
          use_windows_font_metrics: true,
          wordprocessingml_font_slots: true,
          wordprocessingml_cjk_line_metrics: legacy_cjk_switch,
          ..Default::default()
        };
        let line = metrics.line_vertical_metrics_for_text("TARGET", &style);
        assert!(
          (line.line_height_pt() - expected_height).abs() < 0.03,
          "{family}: {line:?}"
        );
        if let Some(previous) = previous_line {
          assert_eq!(line, previous, "{family}");
        }
        previous_line = Some(line);
        if family == "DengXian" {
          assert!((line.directwrite_baseline_offset_pt - 10.629_395).abs() < 0.0001);
        }
        let physical = metrics.vertical_metrics_for_text("TARGET", &style);
        assert!(physical.line_height_pt() < line.line_height_pt());
        assert_eq!(
          metrics.wordprocessingml_paragraph_mark_line_metrics(&style),
          Some(line),
          "{family}: empty mark keeps the same CJK line cell"
        );
        let automatic_mark = crate::model::TextStyle {
          automatic_escapement_font_size_pt: Some(style.font_size_pt),
          ..style.clone()
        };
        assert!(
          metrics
            .wordprocessingml_paragraph_mark_line_metrics(&automatic_mark)
            .is_none()
        );
        if !legacy_cjk_switch {
          assert_eq!(metrics.line_vertical_metrics(&style), physical);
        }
      }
    }
    for family in ["Arial", "Calibri"] {
      let style = crate::model::TextStyle {
        font_family: Some(Arc::from(family)),
        font_size_pt: 11.0,
        use_windows_font_metrics: true,
        wordprocessingml_font_slots: true,
        ..Default::default()
      };
      assert_eq!(
        metrics.line_vertical_metrics_for_text("TARGET", &style),
        metrics.vertical_metrics_for_text("TARGET", &style)
      );
      assert!(
        metrics
          .wordprocessingml_paragraph_mark_line_metrics(&style)
          .is_none()
      );
    }
  }

  fn test_style() -> TextStyle<'static> {
    TextStyle {
      font_size: Pt(11.0),
      ..TextStyle::default()
    }
  }
}
