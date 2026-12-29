//! Office fixed-output text-array realization, independent of line layout.
//!
//! Native PDF-export observations cover 1,737 runs and 5,840 adjustments.
//! The exporter accumulates nominal PDF widths and requested paint advances
//! separately in FLOAT, then emits an integer adjustment at each boundary.
//! Independent Excel GDI/PDF controls share this same width-array contract.

use super::common;

/// Realize authored Word character width on the selected physical font.
/// Native CreateFontIndirectW observations use integer lfWidth relative to
/// tmAveCharWidth. Word's PDF transform is serialized with five significant
/// digits. Layout advances remain independently owned by the completed line.
pub(super) fn font_horizontal_scale(
  face: &ooxmlsdk_layout::fonts::FontFaceData,
  font_size_pt: f32,
  percent: u16,
) -> Option<f32> {
  let ratio = common::wordprocessing_device::font_width_ratio(face, font_size_pt, percent)?;
  Some(serialize_font_width_ratio(ratio))
}

fn serialize_font_width_ratio(ratio: f64) -> f32 {
  common::wordprocessing_device::serialize_font_width_ratio(ratio)
}

/// Native ordinary leader operations serialize Tc with three significant
/// digits, after computing it using the unserialized LOGFONT width ratio.
/// This is independent of the five-digit text matrix and RTL TD operations.
/// PowerPoint retains at least two decimal places even for large adjustments
/// such as lead bytes measured against a double-byte printer code page.
pub(super) fn serialize_character_spacing(spacing: f32, powerpoint: bool) -> f32 {
  if spacing == 0.0 || !spacing.is_finite() {
    return spacing;
  }
  let spacing = f64::from(spacing);
  let places = 2 - spacing.abs().log10().floor() as i32;
  let scale = 10.0_f64.powi(if powerpoint { places.max(2) } else { places });
  ((spacing * scale).round() / scale) as f32
}

#[cfg(test)]
fn font_horizontal_scale_from_average(average_pixels: u32, percent: u16) -> Option<f32> {
  common::wordprocessing_device::font_width_ratio_from_average(average_pixels, percent)
    .map(serialize_font_width_ratio)
}

#[derive(Default)]
pub(super) struct OfficeTextPositioning {
  pub character_spacing_pt: f32,
  /// Index of the last glyph before the adjustment, and its PDF text units.
  pub adjustments: Vec<(usize, i32)>,
}

impl OfficeTextPositioning {
  pub fn new(
    widths: &[f32],
    advances_pt: &[f32],
    size_pt: f32,
    scale: f32,
    tolerance_mpt: Option<f32>,
  ) -> Self {
    debug_assert_eq!(widths.len(), advances_pt.len());
    // Office tests at most the first seven nonterminal advances for a uniform
    // character-space term. The final advance has no following glyph to move.
    let mut differences = widths
      .iter()
      .zip(advances_pt)
      .take(widths.len().saturating_sub(1).min(7))
      .map(|(&width, &advance)| advance / scale - width * size_pt / 1000.0);
    let character_spacing_pt = differences.next().map_or(0.0, |first| {
      if differences.all(|delta| f64::from((first - delta).abs()) <= 0.01) {
        first
      } else {
        0.0
      }
    });
    // The native paint tolerance has a three-text-unit floor. Keep the two
    // FLOAT divisions separate, as at the writer's device/EM normalization.
    let threshold = (tolerance_mpt.unwrap_or(0.3) / (size_pt * scale) / 1000.0).max(0.003);
    let mut nominal = 0.0f32;
    let mut requested = 0.0f32;
    let mut adjustments = Vec::new();
    for (index, (&width, &advance)) in widths.iter().zip(advances_pt).enumerate() {
      nominal += character_spacing_pt / size_pt + width / 1000.0;
      requested += advance / size_pt / scale;
      let delta = nominal - requested;
      if delta.abs() > threshold || index + 1 == widths.len() {
        if index + 1 != widths.len() {
          // Observed conversion is +0.5 followed by truncation, including
          // negative values; Rust round() would give a different negative TJ.
          adjustments.push((index, (delta * 1000.0 + 0.5) as i32));
        }
        nominal = 0.0;
        requested = 0.0;
      }
    }
    Self {
      character_spacing_pt,
      adjustments,
    }
  }
}

#[cfg(test)]
mod tests {
  use super::{OfficeTextPositioning, font_horizontal_scale_from_average};

  #[test]
  fn recorded_gdi_compares_spacing_on_the_source_grid() {
    // Arial at four reference pixels, a 129-dot em and two 64-dot cells.
    // In the recorded form the residual half dot after 's' carries
    // through to 't'. Ordinary page text adjusts both positions.
    let dot = 72.0 / (25.4 * 1280.0 / 360.0 * 32.0);
    let widths = [611., 556., 500., 278., 278., 334.];
    let dx = [64., 64., 64., 32., 32., 64.].map(|n| n * dot);
    let position =
      |step| OfficeTextPositioning::new(&widths, &dx, 129. * dot, 1., step).adjustments;
    assert_eq!(
      position(Some(0.5 * 32. * 32. * dot)),
      [(0, 115), (1, 60), (3, 34), (4, 30)]
    );
    assert_eq!(
      position(None),
      [(0, 115), (1, 60), (2, 4), (3, 30), (4, 30)]
    );
  }

  #[test]
  fn powerpoint_tc_keeps_hundredths_for_wide_printer_adjustments() {
    for (value, expected) in [(-12.69379, -12.69), (-1.48267, -1.48), (0.02928, 0.0293)] {
      assert_eq!(super::serialize_character_spacing(value, true), expected);
    }
  }

  #[test]
  fn native_leader_tc_uses_three_significant_digits() {
    for (value, expected) in [
      (0.05088, 0.0509),
      (0.10155, 0.102),
      (3.05088, 3.05),
      (-2.94912, -2.95),
      (0.0, 0.0),
    ] {
      assert_eq!(super::serialize_character_spacing(value, false), expected);
    }
  }

  #[test]
  fn native_excel_text_array_shares_integer_width_and_adjustment_realization() {
    // Independent Arial printer/PDF control: "CS Worksheet  (the Child
    // Support Worksheet)". Its59-pixel paint font has a58-dot hinted W;
    // the Office PDF carries integer CID widths and a-38 text adjustment.
    let widths = [
      722., 667., 278., 944., 556., 333., 500., 500., 556., 556., 556., 278., 278., 278., 333.,
      278., 556., 556., 278., 722., 556., 222., 222., 556., 278., 667., 556., 556., 556., 556.,
      333., 278., 278., 944., 556., 333., 500., 500., 556., 556., 556., 278., 333.,
    ];
    let advances = [
      43., 39., 16., 58., 33., 20., 30., 30., 33., 33., 33., 16., 16., 16., 20., 16., 33., 33.,
      16., 43., 33., 13., 13., 33., 16., 39., 33., 33., 33., 33., 20., 16., 16., 58., 33., 20.,
      30., 30., 33., 33., 33., 16., 20.,
    ]
    .map(|dots| dots * 0.12);
    let result = OfficeTextPositioning::new(&widths, &advances, 7.08, 1.0, None);
    assert_eq!(result.character_spacing_pt, 0.0);
    assert_eq!(
      result.adjustments,
      [
        (0, -6),
        (1, 6),
        (2, 7),
        (3, -38),
        (4, -2),
        (5, -5),
        (6, -7),
        (7, -7),
        (8, -2),
        (9, -2),
        (10, -2),
        (11, 7),
        (12, 7),
        (13, 7),
        (14, -5),
        (15, 7),
        (16, -2),
        (17, -2),
        (18, 7),
        (19, -6),
        (20, -2),
        (22, 3),
        (23, -2),
        (24, 7),
        (25, 6),
        (26, -2),
        (27, -2),
        (28, -2),
        (29, -2),
        (30, -5),
        (31, 7),
        (32, 7),
        (33, -38),
        (34, -2),
        (35, -5),
        (36, -7),
        (37, -7),
        (38, -2),
        (39, -2),
        (40, -2),
        (41, 7),
      ]
    );
  }

  #[test]
  fn native_word_font_width_uses_integer_average_width_and_pdf_precision() {
    // Independent Office PDF transforms and actual LOGFONT captures.
    for (average, percentage, expected) in [
      (41, 103, 1.0244),
      (57, 103, 1.0175),
      (41, 110, 1.0976),
      (57, 110, 1.0877),
      (41, 80, 0.78049),
      (44, 80, 0.79545),
      (55, 50, 0.49091),
      (57, 50, 0.49123),
      (67, 80, 0.79104),
      (76, 80, 0.78947),
      (41, 1, 0.02439),
      (57, 1, 0.017544),
    ] {
      assert_eq!(
        font_horizontal_scale_from_average(average, percentage),
        Some(expected)
      );
    }
  }

  #[test]
  fn native_word_text_array_accumulates_and_resets_at_observed_boundaries() {
    // Times New Roman Bold 12pt, native "Left sample". Source advances
    // are the FLOAT values observed at the PDF writer, not fitted positions.
    let widths = [
      667., 444., 333., 333., 250., 389., 500., 833., 556., 278., 444.,
    ];
    let advances = [
      0x4100a3d7, 0x40a8f5c2, 0x407d70a4, 0x407d70a4, 0x40400000, 0x4095c28f, 0x40c00000,
      0x412147ae, 0x40d70a3e, 0x40570a3e, 0x40a8f5c2,
    ]
    .map(f32::from_bits);
    let result = OfficeTextPositioning::new(&widths, &advances, 12.0, 1.0, None);
    assert_eq!(result.character_spacing_pt, 0.0);
    assert_eq!(
      result.adjustments,
      [(0, -2), (1, 4), (3, 6), (7, -7), (8, -3)]
    );
  }

  #[test]
  fn native_word_character_space_ignores_the_terminal_advance() {
    let widths = [500.; 4];
    let advances = [67., 67., 67., 66.].map(|dots| dots * 0.12);
    let result = OfficeTextPositioning::new(&widths, &advances, 15.96, 1.0, None);
    assert_eq!(result.character_spacing_pt, 0.059999943);
    assert!(result.adjustments.is_empty());
  }
}
