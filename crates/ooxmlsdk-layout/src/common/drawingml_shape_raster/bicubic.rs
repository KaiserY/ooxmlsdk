//! GDI+ HighQualityBicubic sampling of a flat rectangular picture material.

use ooxmlsdk_render::gdiplus_resample::gdiplus_cubic_integral as cubic_integral;

use super::{
  FillRule, ImageItem, RgbaImage, SkTransform, Surface, path_coverage, path_from_commands,
};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum PictureBoundary {
  Effect,
  PaintedFrame,
  FlatPicture,
  SolidMesh,
}

struct FilterSpan {
  start: usize,
  weights: Vec<f32>,
}

fn axis_spans(
  source: u32,
  target: u32,
  origin: f32,
  extent: f32,
  flipped: bool,
  sample_phase: f64,
  boundary: PictureBoundary,
) -> Vec<FilterSpan> {
  let step = f64::from(source) / f64::from(extent);
  let origin = f64::from(origin);
  let scale = step.max(1.0);
  // A filtered bitmap clips to the GDI+ scanline grid. Keep its original
  // fractional texture phase even when the last pixel falls outside.
  let edge = |v: f64| {
    if boundary == PictureBoundary::Effect {
      (v * 16.0 + 0.5).floor() / 16.0
    } else {
      v
    }
  };
  let covered = edge(origin)..edge(origin + f64::from(extent));
  (0..target)
    .map(|pixel| {
      let center = f64::from(pixel) + 0.5;
      let offset = center - origin;
      if !covered.contains(&center) {
        return FilterSpan {
          start: 0,
          weights: Vec::new(),
        };
      }
      let sample_offset = offset + sample_phase;
      let position = if flipped {
        f64::from(extent) - sample_offset
      } else {
        sample_offset
      };
      let center = position * step - 0.5;
      let radius = 2.0 * scale + 0.5;
      let start = (center - radius).ceil().clamp(0.0, f64::from(source)) as usize;
      let end = ((center + radius).floor() + 1.0).min(f64::from(source)) as usize;
      let mut weights: Vec<_> = (start..end)
        .map(|sample| {
          let d = sample as f64 - center;
          (cubic_integral((d + 0.5) / scale) - cubic_integral((d - 0.5) / scale)) as f32
        })
        .collect();
      if boundary != PictureBoundary::PaintedFrame && !weights.is_empty() {
        // The texture sampler extends the end texels to the mesh boundary.
        // Integrate the portions of the cubic kernel outside the source.
        if start == 0 {
          weights[0] += (0.5 + cubic_integral((-0.5 - center) / scale)) as f32;
        }
        if end == source as usize {
          weights[end - start - 1] +=
            (0.5 - cubic_integral((f64::from(source) - 0.5 - center) / scale)) as f32;
        }
      }
      FilterSpan { start, weights }
    })
    .collect()
}

fn horizontal_sample_phase(origin: f32) -> f64 {
  // The GDI+ scanline starts on a 1/16-pixel grid. Its two integer edges
  // coincide except at a half pixel, where they straddle the start. Public
  // DrawImage controls transposed across both axes show this phase only in x.
  let origin = f64::from(origin);
  let start = (origin * 16.0 + 0.5).floor() / 16.0;
  2.0 * origin - (start + 0.5).floor() - (start - 0.5).ceil()
}

pub(super) fn draw_picture(
  pixmap: &mut Surface,
  source: &RgbaImage,
  image: &ImageItem<'_>,
  transform: SkTransform,
  outset_pt: f32,
  boundary: PictureBoundary,
) -> Option<()> {
  let width = (image.bounds.size.width.0 + 2.0 * outset_pt) * transform.sx;
  let height = (image.bounds.size.height.0 + 2.0 * outset_pt) * transform.sy;
  if !(width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite()) {
    return None;
  }
  let left = (image.bounds.origin.x.0 - outset_pt) * transform.sx + transform.tx;
  let top = (image.bounds.origin.y.0 - outset_pt) * transform.sy + transform.ty;
  let xs = axis_spans(
    source.width(),
    pixmap.width(),
    left,
    width,
    image.flip_horizontal,
    horizontal_sample_phase(left),
    boundary,
  );
  let ys = axis_spans(
    source.height(),
    pixmap.height(),
    top,
    height,
    image.flip_vertical,
    0.0,
    boundary,
  );
  let source_pixels = source.as_raw().as_chunks::<4>().0;
  let dest_pixels = pixmap.data_mut().as_chunks_mut::<4>().0;
  let mut row = vec![[0.0_f32; 4]; source.width() as usize];
  for (y, vertical) in ys
    .iter()
    .enumerate()
    .filter(|(_, span)| !span.weights.is_empty())
  {
    row.fill([0.0; 4]);
    for (dy, weight) in vertical.weights.iter().enumerate() {
      let start = (vertical.start + dy) * row.len();
      for (sum, rgba) in row.iter_mut().zip(&source_pixels[start..]) {
        let alpha = f32::from(rgba[3]);
        let rgb_weight = weight * alpha / 255.0;
        for k in 0..3 {
          sum[k] += f32::from(rgba[k]) * rgb_weight;
        }
        sum[3] += alpha * weight;
      }
    }
    let target_width = xs.len();
    let dst = &mut dest_pixels[y * target_width..(y + 1) * target_width];
    for (pixel, horizontal) in dst.iter_mut().zip(&xs) {
      let mut sum = [0.0_f32; 4];
      for (color, weight) in row[horizontal.start..].iter().zip(&horizontal.weights) {
        for k in 0..4 {
          sum[k] += color[k] * weight;
        }
      }
      let alpha = sum[3].round().clamp(0.0, 255.0);
      for k in 0..3 {
        pixel[k] = sum[k].round().clamp(0.0, alpha) as u8;
      }
      pixel[3] = alpha as u8;
    }
  }
  if boundary != PictureBoundary::SolidMesh && !image.clip_path.is_empty() {
    let path = path_from_commands(&image.clip_path, &[], true)?;
    let clip = path_coverage(
      &path,
      (pixmap.width(), pixmap.height()),
      FillRule::EvenOdd,
      true,
      transform,
    )?;
    pixmap.apply_mask(&clip);
  }
  Some(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn effect_clips_the_last_scanline_without_shifting_the_texture() {
    let spans = |boundary| axis_spans(10, 9, 0.44, 8.08, false, 0.0, boundary);
    let plain = spans(PictureBoundary::FlatPicture);
    let effect = spans(PictureBoundary::Effect);
    assert!(!plain[8].weights.is_empty());
    assert!(effect[8].weights.is_empty());
    for (a, b) in plain[..8].iter().zip(&effect) {
      assert_eq!(a.start, b.start);
      assert_eq!(a.weights, b.weights);
    }
  }

  #[test]
  fn high_quality_bicubic_scanline_matches_draw_image() {
    // Public GDI+ DrawImage of five light texels in each 23-texel period.
    // The three fractional frames exercise magnification, reduction and the
    // half-pixel scanline boundary independently of the page camera.
    for (source, width, left, start, expected) in [
      (
        701,
        1006.32,
        8.839,
        42,
        [165, 223, 212, 210, 210, 219, 208, 114, 40, 46],
      ),
      (
        121,
        701.0,
        0.75,
        135,
        [158, 182, 201, 215, 222, 223, 221, 217, 213, 211],
      ),
      (
        350,
        116.524,
        0.5,
        25,
        [76, 43, 50, 50, 48, 50, 194, 181, 45, 49],
      ),
    ] {
      let spans = axis_spans(
        source,
        1024,
        left,
        width,
        false,
        horizontal_sample_phase(left),
        super::PictureBoundary::PaintedFrame,
      );
      for (span, value) in spans[start..].iter().zip(expected) {
        let sample = span
          .weights
          .iter()
          .enumerate()
          .map(|(i, w)| {
            w * if (span.start + i) % 23 < 5 {
              210.0
            } else {
              50.0
            }
          })
          .sum::<f32>();
        assert!(
          (sample.round() as i32 - value).abs() <= 2,
          "{sample} vs {value}"
        );
      }
    }
  }
}
