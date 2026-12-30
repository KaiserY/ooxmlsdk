use color::{ColorSpace, Hsl, OpaqueColor, Srgb};
use ooxmlsdk::units::DRAWINGML_PERCENT_SCALE;

/// Office 2023 defaults in DrawingML scheme order (dk1, lt1, dk2, lt2,
/// accent1–6, hyperlink, followed hyperlink).
pub(crate) const OFFICE_THEME_RGB: [u32; 12] = [
  0x000000, 0xFFFFFF, 0x0E2841, 0xE8E8E8, 0x156082, 0xE97132, 0x196B24, 0x0F9ED5, 0xA02B93,
  0x4EA72E, 0x467886, 0x96607D,
];

/// Shared color-space representation used only after OOXML integer values have
/// crossed their schema/Office compatibility boundary.
///
/// DrawingML stores percentages in thousandths of one percent and angles in
/// 1/60000 degree units. Those integers remain authoritative in the import
/// layer. This type uses `f32` because `color`, the layout display lists, image
/// processing, and the PDF backend all use `f32`; converting once at this
/// boundary avoids repeated `f32`/`f64` round trips.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HslColor {
  pub(crate) hue_degrees: f32,
  pub(crate) saturation: f32,
  pub(crate) lightness: f32,
}

impl HslColor {
  pub(crate) fn from_srgb8(rgb: [u8; 3]) -> Self {
    let [r, g, b] = rgb;
    let [hue_degrees, saturation_percent, lightness_percent] =
      OpaqueColor::<Srgb>::from_rgb8(r, g, b)
        .convert::<Hsl>()
        .components;
    Self {
      hue_degrees,
      saturation: saturation_percent * 0.01,
      lightness: lightness_percent * 0.01,
    }
  }

  pub(crate) fn to_srgb8(self) -> [u8; 3] {
    let rgb = OpaqueColor::<Hsl>::new([
      self.hue_degrees,
      self.saturation.clamp(0.0, 1.0) * 100.0,
      self.lightness.clamp(0.0, 1.0) * 100.0,
    ])
    .convert::<Srgb>()
    .components;
    rgb.map(normalized_to_u8)
  }
}

pub(crate) fn drawingml_srgb_unit_to_u8(channel: f64) -> u8 {
  let scaled = channel.clamp(0.0, 1.0) * 255.0;
  let nearest_integer = scaled.round();
  let mathematical_value = if (scaled - nearest_integer).abs() <= 1.0e-9 {
    nearest_integer
  } else {
    scaled.floor()
  };
  mathematical_value as u8
}

pub(crate) fn srgb_to_linear_channel(value: f32) -> f32 {
  Srgb::to_linear_srgb([value, 0.0, 0.0])[0]
}

pub(crate) fn linear_to_srgb_channel(value: f32) -> f32 {
  Srgb::from_linear_srgb([value, 0.0, 0.0])[0]
}

pub(crate) fn apply_linear_saturation_mod(rgb: [u8; 3], amount: f32) -> [u8; 3] {
  let linear = rgb.map(|channel| srgb_to_linear_channel(f32::from(channel) / 255.0));
  let maximum = linear.iter().copied().fold(f32::NEG_INFINITY, f32::max);
  let minimum = linear.iter().copied().fold(f32::INFINITY, f32::min);
  let lightness = (maximum + minimum) * 0.5;
  let spread = maximum - minimum;
  let saturation = if spread <= f32::EPSILON {
    0.0
  } else {
    spread / (1.0 - (2.0 * lightness - 1.0).abs()).max(f32::EPSILON)
  };
  let saturation = (saturation * amount).clamp(0.0, 1.0);
  if spread <= f32::EPSILON || saturation <= f32::EPSILON {
    let channel = normalized_to_u8(linear_to_srgb_channel(lightness));
    return [channel; 3];
  }
  let hue = if maximum == linear[0] {
    60.0 * ((linear[1] - linear[2]) / spread).rem_euclid(6.0)
  } else if maximum == linear[1] {
    60.0 * ((linear[2] - linear[0]) / spread + 2.0)
  } else {
    60.0 * ((linear[0] - linear[1]) / spread + 4.0)
  };
  let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
  let secondary = chroma * (1.0 - ((hue / 60.0).rem_euclid(2.0) - 1.0).abs());
  let offset = lightness - chroma * 0.5;
  let linear = match hue {
    value if value < 60.0 => [chroma, secondary, 0.0],
    value if value < 120.0 => [secondary, chroma, 0.0],
    value if value < 180.0 => [0.0, chroma, secondary],
    value if value < 240.0 => [0.0, secondary, chroma],
    value if value < 300.0 => [secondary, 0.0, chroma],
    _ => [chroma, 0.0, secondary],
  };
  linear.map(|channel| normalized_to_u8(linear_to_srgb_channel(channel + offset)))
}

pub(crate) fn drawingml_srgb8_to_scrgb(value: u8) -> i32 {
  normalized_to_drawingml_percent(srgb_to_linear_channel(f32::from(value) / 255.0))
}

pub(crate) fn drawingml_scrgb_to_srgb8(value: i32) -> u8 {
  normalized_to_u8(linear_to_srgb_channel(drawingml_percent_to_normalized(
    value,
  )))
}

pub(crate) fn drawingml_shade_srgb8(rgb: [u8; 3], retention: i32) -> [u8; 3] {
  let retention = retention.clamp(0, DRAWINGML_PERCENT_SCALE);
  rgb.map(|channel| {
    let linear = drawingml_srgb8_to_scrgb(channel);
    let shaded = i64::from(linear) * i64::from(retention) / i64::from(DRAWINGML_PERCENT_SCALE);
    drawingml_scrgb_to_srgb8(shaded as i32)
  })
}

pub(crate) fn drawingml_tint_srgb8(rgb: [u8; 3], retention: i32) -> [u8; 3] {
  let retention = retention.clamp(0, DRAWINGML_PERCENT_SCALE);
  rgb.map(|channel| {
    let linear = drawingml_srgb8_to_scrgb(channel);
    let tinted = i64::from(DRAWINGML_PERCENT_SCALE)
      - i64::from(DRAWINGML_PERCENT_SCALE - linear) * i64::from(retention)
        / i64::from(DRAWINGML_PERCENT_SCALE);
    drawingml_scrgb_to_srgb8(tinted as i32)
  })
}

pub(crate) fn rgb_hex(value: &str) -> Option<crate::model::RgbColor> {
  let [_, r, g, b] = fixed_hex::<6>(value)?.to_be_bytes();
  Some(crate::model::RgbColor { r, g, b })
}

/// Parse fixed-width XML hex without slicing across UTF-8 code points.
pub(crate) fn fixed_hex<const N: usize>(value: &str) -> Option<u32> {
  if value.len() != N || value.starts_with('+') {
    return None;
  }
  u32::from_str_radix(value, 16).ok()
}

pub(crate) fn relative_luminance(rgb: [u8; 3]) -> f32 {
  let [r, g, b] = rgb;
  OpaqueColor::<Srgb>::from_rgb8(r, g, b).relative_luminance()
}

fn normalized_to_u8(value: f32) -> u8 {
  (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn drawingml_percent_to_normalized(value: i32) -> f32 {
  value.clamp(0, DRAWINGML_PERCENT_SCALE) as f32 / DRAWINGML_PERCENT_SCALE as f32
}

fn normalized_to_drawingml_percent(value: f32) -> i32 {
  (value.clamp(0.0, 1.0) * DRAWINGML_PERCENT_SCALE as f32).round() as i32
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn fixed_hex_requires_exactly_the_specified_number_of_digits() {
    assert_eq!(fixed_hex::<3>("bCD"), Some(0xBCD));
    assert_eq!(fixed_hex::<6>("a0fE25"), Some(0xA0FE25));
    assert_eq!(fixed_hex::<8>("FFFFFFFF"), Some(u32::MAX));
    for invalid in ["1💚2", "A€00", "+12345", "00+123", "a0fe2", "#ff00ff"] {
      assert_eq!(fixed_hex::<6>(invalid), None);
    }
  }

  #[test]
  fn srgb_linear_channel_round_trips_every_u8_value() {
    for value in u8::MIN..=u8::MAX {
      assert_eq!(
        drawingml_scrgb_to_srgb8(drawingml_srgb8_to_scrgb(value)),
        value
      );
    }
  }

  #[test]
  fn hsl_round_trips_primary_and_achromatic_colors() {
    for rgb in [
      [0, 0, 0],
      [255, 255, 255],
      [128, 128, 128],
      [255, 0, 0],
      [0, 255, 0],
      [0, 0, 255],
      [13, 44, 64],
    ] {
      assert_eq!(HslColor::from_srgb8(rgb).to_srgb8(), rgb);
    }
  }

  #[test]
  fn linear_saturation_mod_matches_word_group_glow_color_management() {
    assert_eq!(
      apply_linear_saturation_mod([0xF7, 0x96, 0x46], 1.75),
      [0xFE, 0x90, 0x00]
    );
  }

  #[test]
  fn drawingml_shade_and_tint_operate_in_scrgb() {
    let accent = [0x5B, 0x9B, 0xD5];
    assert_eq!(drawingml_shade_srgb8(accent, 58_000), [0x46, 0x79, 0xA7]);
    assert_eq!(drawingml_shade_srgb8(accent, 86_000), [0x55, 0x91, 0xC7]);
    assert_eq!(drawingml_tint_srgb8(accent, 86_000), [0x84, 0xAE, 0xDC]);
  }
}
