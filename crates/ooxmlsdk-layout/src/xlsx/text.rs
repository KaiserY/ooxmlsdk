use std::borrow::Cow;

use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;
use ooxmlsdk::schemas::xml::SpaceProcessingModeValues;

use crate::model::TextStyle;
use crate::text_metrics::TextMetrics;
use crate::units;

const XLSX_SCRIPT_FONT_SCALE: f32 = 2.0 / 3.0;
pub(super) const XML_WHITESPACE: [char; 4] = [' ', '\t', '\r', '\n'];
pub(super) const PLAIN_CELL_PRINT_BUFFER_UNITS: usize = 1024;

pub(super) fn cell_text_rotation_degrees(rotation: u32) -> Option<f32> {
  match rotation {
    1..=90 => Some(-(rotation as f32)),
    91..=180 => Some(rotation as f32 - 90.0),
    _ => None,
  }
}

pub(super) fn unwrapped_cell_text(text: &str) -> Cow<'_, str> {
  if text.contains(['\r', '\n']) {
    Cow::Owned(text.replace(['\r', '\n'], ""))
  } else {
    Cow::Borrowed(text)
  }
}

pub(super) fn plain_cell_print_text(
  text: &str,
  alignment: Option<super::styles::AlignmentRecord>,
) -> Cow<'_, str> {
  if text.len() <= PLAIN_CELL_PRINT_BUFFER_UNITS
    || alignment
      .is_some_and(|alignment| alignment.wrap_text || alignment.text_rotation.unwrap_or(0) != 0)
  {
    return Cow::Borrowed(text);
  }
  let mut units = 0;
  for (offset, character) in text.char_indices() {
    units += character.len_utf16();
    if units > PLAIN_CELL_PRINT_BUFFER_UNITS {
      // The single-line print buffer truncates in UTF-16 units. A
      // terminal half-surrogate has no extractable character in the PDF.
      let prefix = &text[..offset];
      return if prefix.contains(['\r', '\n']) {
        Cow::Owned(prefix.replace(['\r', '\n'], " "))
      } else {
        Cow::Borrowed(prefix)
      };
    }
  }
  Cow::Borrowed(text)
}

pub(super) fn uses_emoji_selector_glyphs(text: &str) -> bool {
  text.contains("\u{fe0f}\u{fe0f}")
}

pub(super) fn apply_underline(style: &mut TextStyle, underline: Option<x::UnderlineValues>) {
  style.spreadsheet_underline = underline;
  style.underline = underline.is_some_and(|value| value != x::UnderlineValues::None);
}

pub(super) fn double_underline_thickness_px(descent_px: f32) -> f32 {
  ((descent_px - 3.0) / 3.0).floor().max(1.0)
}

pub(super) fn printer_single_underline_thickness_px(
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
) -> f32 {
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  (text_metrics
    .text_decoration_metrics(style)
    .underline_width_pt
    / dot)
    .round()
    .max(1.0)
}

pub(crate) use ooxmlsdk_formula::decode_xstring as decode_excel_escaped_text;

pub(super) fn decode_text_element(text: &x::Text) -> Option<String> {
  // MS-OI29500 2.1.678 applies XML whitespace handling to x:t.
  decode_xstring_element(&text.0, |content| content.trim_matches(XML_WHITESPACE))
}

pub(super) fn decode_xstring_element(
  value: &x::XstringType,
  trim_default_space: impl FnOnce(&str) -> &str,
) -> Option<String> {
  let content = value.xml_content.as_deref()?;
  let content = if value.space == Some(SpaceProcessingModeValues::Preserve) {
    content
  } else {
    trim_default_space(content)
  };
  // Escaped boundary whitespace remains significant after XML trimming.
  Some(decode_excel_escaped_text(content))
}

pub(super) fn inline_string_text(value: &x::InlineString) -> String {
  value
    .text
    .as_ref()
    .and_then(decode_text_element)
    .unwrap_or_else(|| {
      value
        .run
        .iter()
        .filter_map(|run| decode_text_element(&run.text))
        .collect()
    })
}

pub(crate) fn apply_vertical_text_alignment(
  style: &mut TextStyle,
  vertical_alignment: x::VerticalAlignmentRunValues,
) {
  restore_automatic_escapement(style);
  if vertical_alignment == x::VerticalAlignmentRunValues::Baseline {
    return;
  }

  let original_size_pt = style.font_size_pt;
  let original_complex_size_pt = style.complex_font_size_pt;
  let (font_scale, baseline_shift_scale) = vertical_alignment_parameters(vertical_alignment);
  style.automatic_escapement_font_size_pt = Some(original_size_pt);
  style.automatic_escapement_complex_font_size_pt = original_complex_size_pt;
  style.font_size_pt = (original_size_pt * font_scale).max(1.0);
  style.complex_font_size_pt =
    original_complex_size_pt.map(|size_pt| (size_pt * font_scale).max(1.0));
  style.baseline_shift_pt = original_size_pt * baseline_shift_scale;
}

pub(crate) fn apply_fixed_output_vertical_text_alignment(
  style: &mut TextStyle,
  vertical_alignment: x::VerticalAlignmentRunValues,
) {
  restore_automatic_escapement(style);
  if vertical_alignment == x::VerticalAlignmentRunValues::Baseline {
    return;
  }

  let original_size_pt = style.font_size_pt;
  let original_complex_size_pt = style.complex_font_size_pt;
  style.automatic_escapement_font_size_pt = Some(original_size_pt);
  style.automatic_escapement_complex_font_size_pt = original_complex_size_pt;
  let device_metrics = |size_pt: f32| {
    let nominal_px = (size_pt * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round();
    vertical_alignment_device_metrics(nominal_px, vertical_alignment)
  };
  let (font_px, shift_px) = device_metrics(original_size_pt);
  let to_points = |pixels: f32| pixels * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  style.font_size_pt = to_points(font_px).max(1.0);
  style.complex_font_size_pt =
    original_complex_size_pt.map(|size_pt| to_points(device_metrics(size_pt).0).max(1.0));
  style.baseline_shift_pt = to_points(shift_px);
}

pub(super) fn automatic_vertical_alignment(
  style: &TextStyle,
) -> Option<x::VerticalAlignmentRunValues> {
  style.automatic_escapement_font_size_pt.map(|_| {
    if style.baseline_shift_pt.is_sign_negative() {
      x::VerticalAlignmentRunValues::Subscript
    } else {
      x::VerticalAlignmentRunValues::Superscript
    }
  })
}

/// Excel realizes the nominal font on the output device before setting the
/// script size and displacement. Screen EMFs and the configured PDF agree:
/// both scripts round a two-thirds size, then truncate the signed shift.
pub(super) fn vertical_alignment_device_metrics(
  nominal_px: f32,
  alignment: x::VerticalAlignmentRunValues,
) -> (f32, f32) {
  let (size_scale, shift_scale) = vertical_alignment_parameters(alignment);
  (
    (nominal_px * size_scale).round().max(1.0),
    (nominal_px * shift_scale).trunc(),
  )
}

pub(crate) fn scale_text_style_for_fixed_output(style: &mut TextStyle, print_scale: f32) {
  if let Some(vertical_alignment) = automatic_vertical_alignment(style) {
    let original_size_pt = style
      .automatic_escapement_font_size_pt
      .expect("automatic alignment retains its original size");
    let original_complex_size_pt = style.automatic_escapement_complex_font_size_pt;
    restore_automatic_escapement(style);
    style.font_size_pt = fixed_output_font_size_pt(original_size_pt, print_scale);
    style.complex_font_size_pt =
      original_complex_size_pt.map(|size_pt| fixed_output_font_size_pt(size_pt, print_scale));
    apply_fixed_output_vertical_text_alignment(style, vertical_alignment);
    return;
  }

  style.font_size_pt = fixed_output_font_size_pt(style.font_size_pt, print_scale);
  style.complex_font_size_pt = style
    .complex_font_size_pt
    .map(|size_pt| fixed_output_font_size_pt(size_pt, print_scale));
  style.baseline_shift_pt *= print_scale;
}

pub(super) fn fixed_output_font_size_pt(font_size_pt: f32, print_scale: f32) -> f32 {
  // The integral print percentage scales the font in twips before the
  // 600dpi device realizes the character height. At 74%, 9pt becomes
  // 133 twips and 55 dots. At 71%, 8pt becomes 114 twips and 48 dots.
  let percentage = (f64::from(print_scale) * 100.0).round();
  let twips_per_point = f64::from(units::TWIPS_PER_POINT);
  let twips = (f64::from(font_size_pt) * percentage * twips_per_point / 100.0).round();
  let dots_per_point =
    f64::from(units::OFFICE_FIXED_OUTPUT_DPI) / f64::from(units::POINTS_PER_INCH);
  ((twips * dots_per_point / twips_per_point).round() / dots_per_point) as f32
}

fn restore_automatic_escapement(style: &mut TextStyle) {
  if let Some(original_size_pt) = style.automatic_escapement_font_size_pt {
    style.font_size_pt = original_size_pt;
    style.complex_font_size_pt = style.automatic_escapement_complex_font_size_pt;
  }
  style.baseline_shift_pt = 0.0;
  style.automatic_escapement_font_size_pt = None;
  style.automatic_escapement_complex_font_size_pt = None;
}

fn vertical_alignment_parameters(vertical_alignment: x::VerticalAlignmentRunValues) -> (f32, f32) {
  match vertical_alignment {
    x::VerticalAlignmentRunValues::Superscript => (XLSX_SCRIPT_FONT_SCALE, 0.5),
    x::VerticalAlignmentRunValues::Subscript => (XLSX_SCRIPT_FONT_SCALE, -0.2),
    x::VerticalAlignmentRunValues::Baseline => (1.0, 0.0),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn excel_text_keeps_quoted_and_malformed_escapes_literal() {
    assert_eq!(decode_excel_escaped_text("_x005F_x000D_"), "_x000D_");
    assert_eq!(
      decode_excel_escaped_text("_x文文甲文_x0041_"),
      "_x文文甲文A"
    );
    assert_eq!(decode_excel_escaped_text("_x文文甲文"), "_x文文甲文");
  }

  #[test]
  fn fixed_output_font_height_preserves_half_dot_percentage_ties() {
    // Native font controls at 59/95% print both plain and inherited rich 6pt
    // characters at 30/48 dots. Keep superscript's separately calibrated path.
    for (size, scale, expected) in [
      (6.0, 0.59, 3.6),
      (6.0, 0.95, 5.76),
      (12.0, 0.95, 11.4),
      (8.0, 0.71, 5.76),
      (9.0, 0.74, 6.6),
    ] {
      assert!((fixed_output_font_size_pt(size, scale) - expected).abs() < 1.0e-5);
      let mut style = TextStyle {
        font_size_pt: size,
        complex_font_size_pt: Some(size),
        ..Default::default()
      };
      scale_text_style_for_fixed_output(&mut style, scale);
      assert!((style.font_size_pt - expected).abs() < 1.0e-5);
      assert!((style.complex_font_size_pt.unwrap() - expected).abs() < 1.0e-5);
    }
  }

  #[test]
  fn excel_superscript_fixed_output_uses_the_frozen_printer_device_transform() {
    let mut style = TextStyle {
      font_size_pt: 10.0,
      ..TextStyle::default()
    };
    apply_vertical_text_alignment(&mut style, x::VerticalAlignmentRunValues::Superscript);
    scale_text_style_for_fixed_output(&mut style, 0.95);

    assert_eq!(style.automatic_escapement_font_size_pt, Some(9.48));
    assert!((style.font_size_pt - 6.36).abs() < 1.0e-5);
    assert!((style.baseline_shift_pt - 4.68).abs() < 1.0e-5);
  }

  #[test]
  fn explicit_baseline_restores_the_unshrunk_font() {
    let mut style = TextStyle {
      font_size_pt: 10.0,
      ..TextStyle::default()
    };
    apply_vertical_text_alignment(&mut style, x::VerticalAlignmentRunValues::Superscript);
    apply_vertical_text_alignment(&mut style, x::VerticalAlignmentRunValues::Baseline);

    assert_eq!(style.font_size_pt, 10.0);
    assert_eq!(style.baseline_shift_pt, 0.0);
    assert_eq!(style.automatic_escapement_font_size_pt, None);
  }
}
