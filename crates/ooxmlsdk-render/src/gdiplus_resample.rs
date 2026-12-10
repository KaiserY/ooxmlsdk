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

#[cfg(test)]
mod tests {
  use super::*;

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
