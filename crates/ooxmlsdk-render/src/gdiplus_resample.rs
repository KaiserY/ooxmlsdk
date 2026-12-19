use fearless_simd::{Level, dispatch, prelude::*, u32x4};
use fearless_simd_macros::simd;
use image::{Rgba, RgbaImage};

pub fn gdiplus_round_down_f32(value: f64) -> f32 {
  // GDI+ raster spans run with MXCSR rounding toward negative infinity.
  // Preserve that operation locally without changing the caller's FP state.
  let rounded = value as f32;
  if f64::from(rounded) > value {
    rounded.next_down()
  } else {
    rounded
  }
}

/// Reads the straight RGB of a GDI+ premultiplied bitmap pixel.
/// GDI+ truncates its Q15 reciprocal before multiplying each channel.
#[doc(hidden)]
pub fn gdiplus_unassociate_rgb(rgb: [u8; 3], alpha: u8) -> [u8; 3] {
  let reciprocal = (255_u32 << 15).checked_div(u32::from(alpha)).unwrap_or(0);
  rgb.map(|c| {
    if c > alpha {
      255
    } else {
      ((u32::from(c) * reciprocal) >> 15) as u8
    }
  })
}

/// GDI+ switches to area filtering when either source axis reaches this size.
pub const GDIPLUS_BITMAP_AREA_THRESHOLD: u32 = 420;

pub const GDIPLUS_BILINEAR_ONE: u32 = 1 << 11;

pub fn gdiplus_bilinear_axes(
  (source_width, source_height): (u32, u32),
  (target_width, target_height): (u32, u32),
) -> [Vec<(u32, u32, u32)>; 2] {
  let add = |a: f32, b: f32| gdiplus_round_down_f32(f64::from(a) + f64::from(b));
  let mul = |a: f32, b: f32| gdiplus_round_down_f32(f64::from(a) * f64::from(b));
  let div = |a: f32, b: f32| gdiplus_round_down_f32(f64::from(a) / f64::from(b));
  let sw = source_width as f32;
  let sh = source_height as f32;
  let tw = target_width as f32;
  let th = target_height as f32;

  // Native DrawImage first maps the far rectangle corner, normalizes its
  // three destination points, then inverts that affine matrix. These f32
  // operations do not reduce to a direct source/target ratio under round-down.
  let point_x = add(tw, -mul(div(tw, sw), sw));
  let point_y = add(th, -mul(div(th, sh), sh));
  let area = mul(sw, sh);
  let reciprocal_area = div(1.0, area);
  let forward_x = mul(add(mul(sh, tw), mul(-sh, point_x)), reciprocal_area);
  let forward_y = mul(add(mul(sw, th), mul(-sw, point_y)), reciprocal_area);
  let forward_dx = mul(mul(area, point_x), reciprocal_area);
  let forward_dy = mul(mul(area, point_y), reciprocal_area);
  let reciprocal_determinant = div(1.0, mul(forward_x, forward_y));
  let scale_x = mul(forward_y, reciprocal_determinant);
  let scale_y = mul(forward_x, reciprocal_determinant);
  let origin_x = mul(-mul(forward_dx, forward_y), reciprocal_determinant);
  let origin_y = mul(-mul(forward_dy, forward_x), reciprocal_determinant);

  let end_x = add(mul(tw, scale_x), origin_x);
  let step_x = div(add(end_x, -origin_x), tw);
  bilinear_axes(
    (source_width, source_height),
    (target_width, target_height),
    [origin_x, origin_y],
    [step_x, scale_y],
  )
}

fn bilinear_axes(
  (source_width, source_height): (u32, u32),
  (target_width, target_height): (u32, u32),
  [origin_x, origin_y]: [f32; 2],
  [step_x, step_y]: [f32; 2],
) -> [Vec<(u32, u32, u32)>; 2] {
  let add = |a: f32, b: f32| gdiplus_round_down_f32(f64::from(a) + f64::from(b));
  let mul = |a: f32, b: f32| gdiplus_round_down_f32(f64::from(a) * f64::from(b));
  let axis_sample = |position: f32, size: u32| {
    let first = position.floor() as i32;
    let fraction = add(position, -(first as f32));
    let weight = add(mul(fraction, GDIPLUS_BILINEAR_ONE as f32), 0.5).floor() as u32;
    (
      first.clamp(0, size as i32 - 1) as u32,
      (first + 1).clamp(0, size as i32 - 1) as u32,
      weight,
    )
  };
  let mut position_x = origin_x;
  let horizontal = (0..target_width)
    .map(|_| {
      let sample = axis_sample(position_x, source_width);
      position_x = add(position_x, step_x);
      sample
    })
    .collect::<Vec<_>>();
  let vertical = (0..target_height)
    .map(|y| axis_sample(add(mul(y as f32, step_y), origin_y), source_height))
    .collect::<Vec<_>>();

  [horizontal, vertical]
}

/// Resamples RGBA channels independently. Supply associated RGB for translucent pixels.
pub fn resize_gdiplus_bilinear(source: RgbaImage, target_size: (u32, u32)) -> RgbaImage {
  let (source_width, source_height) = source.dimensions();
  let (target_width, target_height) = target_size;
  if source_width == 0
    || source_height == 0
    || target_width == 0
    || target_height == 0
    || source.dimensions() == target_size
  {
    return source;
  }

  let axes = gdiplus_bilinear_axes(source.dimensions(), target_size);
  filter_bilinear(&source, target_size, axes)
}

/// Sample an axis-aligned window with edge clamping on both axes.
pub fn gdiplus_bilinear_rgba_window(
  source: &RgbaImage,
  target: (u32, u32),
  origin: [f32; 2],
  step: [f32; 2],
) -> RgbaImage {
  if source.width() == 0 || source.height() == 0 {
    return RgbaImage::new(target.0, target.1);
  }
  let axes = bilinear_axes(source.dimensions(), target, origin, step);
  filter_bilinear(source, target, axes)
}

/// Samples a window from the reduced color plane. GDI+'s 24-bit target uses
/// black for taps that extend beyond the reduced source.
pub fn gdiplus_bilinear_rgb_window(
  source: &RgbaImage,
  target: (u32, u32),
  origin: [f32; 2],
  step: [f32; 2],
) -> RgbaImage {
  let (width, height) = source.dimensions();
  let axes = bilinear_axes((width + 1, height + 1), target, origin, step);
  filter_bilinear(source, target, axes)
}

fn filter_bilinear(
  source: &RgbaImage,
  target: (u32, u32),
  axes: [Vec<(u32, u32, u32)>; 2],
) -> RgbaImage {
  dispatch!(Level::new(), simd => filter_bilinear_with(simd, source, target, &axes))
}

#[simd]
fn filter_bilinear_with<S: Simd>(
  simd: S,
  source: &RgbaImage,
  (target_width, target_height): (u32, u32),
  [horizontal, vertical]: &[Vec<(u32, u32, u32)>; 2],
) -> RgbaImage {
  let sample = |x, y| {
    let channels = source
      .get_pixel_checked(x, y)
      .map_or([0, 0, 0, 255], |pixel| pixel.0);
    u32x4::from_slice(simd, &channels.map(u32::from))
  };
  let one = GDIPLUS_BILINEAR_ONE;
  // Native bilinear spans retain both Q11 axes until the final rounded Q22
  // result; rounding the horizontal colors first changes otherwise opaque RGB.
  // Partial-alpha callers supply associated RGB and filter A8 in the same pass.
  RgbaImage::from_fn(target_width, target_height, |x, y| {
    let (left, right, fx) = horizontal[x as usize];
    let (top, bottom, fy) = vertical[y as usize];
    let upper = sample(left, top) * (one - fx) + sample(right, top) * fx;
    let lower = sample(left, bottom) * (one - fx) + sample(right, bottom) * fx;
    let rgba = (upper * (one - fy) + lower * fy + (1 << 21)) >> 22;
    let mut channels = [0; 4];
    rgba.store_slice(&mut channels);
    Rgba(channels.map(|value| value as u8))
  })
}

/// Filters straight RGBA through GDI+'s small associated bitmap.
pub fn resize_gdiplus_straight_rgba_bilinear(
  mut source: RgbaImage,
  target_size: (u32, u32),
) -> RgbaImage {
  for pixel in source.pixels_mut() {
    let alpha = u16::from(pixel[3]);
    for value in &mut pixel.0[..3] {
      *value = ((u16::from(*value) * alpha + 127) / 255) as u8;
    }
  }
  let mut resized = resize_gdiplus_bilinear(source, target_size);
  for pixel in resized.pixels_mut() {
    let [r, g, b, alpha] = pixel.0;
    let rgb = gdiplus_unassociate_rgb([r, g, b], alpha);
    pixel.0[..3].copy_from_slice(&rgb);
  }
  resized
}

/// Integral from zero of the Keys cubic with a = -1. GDI+ impulse images
/// show that each source texel contributes its unit interval under this
/// kernel. On a shrinking axis the support expands with the source footprint.
pub fn gdiplus_cubic_integral(x: f64) -> f64 {
  let t = x.abs().min(2.0);
  let area = if t <= 1.0 {
    t + t * t * t * (t * 0.25 - 2.0 / 3.0)
  } else {
    // Express the outer segment relative to 2 to retain the small negative lobe.
    let d = t - 2.0;
    0.5 - d * d * d * (1.0 / 3.0 + d * 0.25)
  };
  area.copysign(x)
}

// GDI+ looks up the integrated Keys filter at the center of each 1/128
// interval. The sign of the distance matters at an exact table boundary.
fn cubic_sample_area(distance: f64) -> f64 {
  gdiplus_cubic_integral(((distance * 128.).floor() + 0.5) / 128.)
}

struct BicubicAxis {
  count: u32,
  origin: f64,
  step: f64,
}

impl BicubicAxis {
  fn taps(&self, index: u32, weights: &mut Vec<(u32, f64)>) {
    let center = self.origin + (f64::from(index) + 0.5) * self.step;
    let scale = self.step.max(1.);
    let first = (center - 2. * scale).floor() as i64;
    let end = (center + 2. * scale).ceil() as i64;
    let period = 2 * i64::from(self.count);
    weights.clear();
    let edge = |p: i64| cubic_sample_area((p as f64 - center) / scale);
    let mut left = edge(first);
    for p in first..end {
      let right = edge(p + 1);
      // WrapModeTileFlipXY mirrors the source at each bitmap edge.
      let sample = p.rem_euclid(period);
      weights.push((sample.min(period - 1 - sample) as u32, right - left));
      left = right;
    }
  }
}

fn cubic_pixel(weights: &[(u32, f64)], sample: impl Fn(u32) -> [u8; 4]) -> [u8; 4] {
  let mut sum = [0.; 4];
  for &(position, weight) in weights {
    for (channel, value) in sum.iter_mut().zip(sample(position)) {
      *channel += weight * f64::from(value);
    }
  }
  sum.map(|v| v.round().clamp(0., 255.) as u8)
}

/// Draw a source window into a straight RGBA bitmap using the GDI+
/// HighQualityBicubic image filter. Each axis writes a clamped byte plane.
/// A single floating point convolution changes hard color-key boundaries.
pub fn gdiplus_bicubic_window(
  source: &RgbaImage,
  [left, top, width, height]: [f64; 4],
  (tw, th): (u32, u32),
) -> Option<RgbaImage> {
  use crate::raster::associate;
  if tw == 0
    || th == 0
    || !(width > 0.
      && height > 0.
      && left >= 0.
      && top >= 0.
      && left + width <= f64::from(source.width()).next_up()
      && top + height <= f64::from(source.height()).next_up())
  {
    return None;
  }
  let x_axis = BicubicAxis {
    count: source.width(),
    origin: left,
    step: width / f64::from(tw),
  };
  let y_axis = BicubicAxis {
    count: source.height(),
    origin: top,
    step: height / f64::from(th),
  };
  // Only the rows under the vertical filter can contribute to a narrow crop.
  let radius = 2. * y_axis.step.max(1.);
  let first = (top - radius).floor() as u32;
  let end = ((top + height + radius).ceil() as u32).min(source.height());
  let mut rows = RgbaImage::new(tw, end - first);
  let mut weights = Vec::new();
  for x in 0..tw {
    x_axis.taps(x, &mut weights);
    for y in first..end {
      let pixel = cubic_pixel(&weights, |i| associate(source.get_pixel(i, y).0));
      rows.put_pixel(x, y - first, Rgba(pixel));
    }
  }
  let mut output = RgbaImage::new(tw, th);
  for y in 0..th {
    y_axis.taps(y, &mut weights);
    for x in 0..tw {
      let [r, g, b, a] = cubic_pixel(&weights, |j| rows.get_pixel(x, j - first).0);
      let [r, g, b] = gdiplus_unassociate_rgb([r, g, b], a);
      output.put_pixel(x, y, Rgba([r, g, b, a]));
    }
  }
  Some(output)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn bicubic_window_rounds_each_axis_and_reflects_outer_samples() {
    let source = RgbaImage::from_fn(80, 68, |x, y| {
      if x >= 2 && y >= 2 {
        Rgba([0, 255, 0, 255])
      } else {
        Rgba([255, 0, 0, 0])
      }
    });
    let result = gdiplus_bicubic_window(&source, [0., 0., 80., 68.], (81, 69)).unwrap();
    // A8 step responses from PowerPoint's lossless print mask.
    assert_eq!(
      [0, 1, 2, 3].map(|x| result.get_pixel(x, 32)[3]),
      [0, 14, 233, 255]
    );
    assert_eq!(
      [0, 1, 2, 3].map(|y| result.get_pixel(40, y)[3]),
      [0, 14, 232, 255]
    );
    assert!(result.pixels().all(|p| p[0] == 0 && p[2] == 0));
    assert!(gdiplus_bicubic_window(&source, [0., 0., 80., 0.], (81, 69)).is_none());
  }

  #[test]
  fn bilinear_keeps_both_fixed_point_weights_until_the_final_rounding() {
    let source = RgbaImage::from_fn(19, 37, |x, y| {
      Rgba([
        (x * 89 + y * 13) as u8,
        (x * 17 + y * 37) as u8,
        (x * 29 + y * 23) as u8,
        (x * 11 + y * 53) as u8,
      ])
    });
    let target = (53, 29);
    let axes = gdiplus_bilinear_axes(source.dimensions(), target);
    let result = resize_gdiplus_bilinear(source.clone(), target);
    let one = GDIPLUS_BILINEAR_ONE;

    for (x, y, pixel) in result.enumerate_pixels() {
      let (left, right, fx) = axes[0][x as usize];
      let (top, bottom, fy) = axes[1][y as usize];
      let taps = [
        (left, top, (one - fx) * (one - fy)),
        (right, top, fx * (one - fy)),
        (left, bottom, (one - fx) * fy),
        (right, bottom, fx * fy),
      ];
      for (channel, &actual) in pixel.0.iter().enumerate() {
        let expected = taps
          .iter()
          .map(|&(sx, sy, weight)| u32::from(source.get_pixel(sx, sy)[channel]) * weight)
          .sum::<u32>();
        assert_eq!(actual, ((expected + (1 << 21)) >> 22) as u8);
      }
    }
  }
}
