//! Grayscale glyph coverage for PowerPoint's bitmap text shadows.
//!
//! DirectWrite's downsampled natural-symmetric mode fits the outline at
//! the effect density. A 4x4 coverage grid resolves to four binary samples,
//! with alternating ties anchored at the glyph's half-pixel origin.

use super::{TextItem, TextMetrics, common, pptx_text_baseline_offset, raster};
use image::{Rgba, RgbaImage};
use kurbo::{Affine, BezPath, Shape};
use ooxmlsdk_render::coverage::{GlyphCoverage, grayscale_glyph_mask};

pub(in crate::pptx::display) fn shadow(
  text: &TextItem,
  run: &common::TextRun<'_>,
  metrics: &mut TextMetrics,
  mapping: raster::PageToRasterMapping,
) -> Option<RgbaImage> {
  if text.style.rotation_deg != 0.0 || run.style.horizontal_scale.unwrap_or(1.0) != 1.0 {
    return None;
  }
  let shaped = metrics.shape_text(&run.text, &run.style)?;
  let [glyph] = shaped.glyphs.as_slice() else {
    return None;
  };
  let face = shaped.font_faces.get(glyph.font_index)?;
  let ppem = glyph.font_size_pt * mapping.scale_y;
  if !(1.0..=256.0).contains(&ppem) {
    return None;
  }
  let path = metrics.natural_symmetric_outline(face, glyph.glyph_id, ppem)?;
  let x = text.x_pt + glyph.x_offset_em * glyph.font_size_pt;
  let y =
    text.y_pt + pptx_text_baseline_offset(text, metrics) - glyph.y_offset_em * glyph.font_size_pt;
  let x = (x * mapping.scale_x + mapping.translate_x) * 2.;
  let y = y * mapping.scale_y + mapping.translate_y;
  let color = match run
    .style
    .pdf_glyph_outline_options
    .as_deref()
    .and_then(|o| o.fill.as_ref())
  {
    Some(common::Fill::Solid(color)) => *color,
    None => run.color,
    _ => return None,
  };
  render(
    path,
    x.round() as i32,
    y.round(),
    color,
    (mapping.width_px, mapping.height_px),
  )
}

// D2D grayscale brush readbacks at quarter coverage. Dark and light
// foregrounds use different contrast curves. The interpolation coordinate
// weights green twice as much as red and blue.
fn alpha_levels(color: common::Color) -> [u8; 5] {
  let l = (u16::from(color.r) + 2 * u16::from(color.g) + u16::from(color.b)) as f32 / (4. * 255.);
  let (a, b, t) = if l <= 0.5 {
    ([60., 118., 184.], [107., 162., 209.], l * 2.)
  } else if l <= 0.625 {
    ([107., 162., 209.], [103., 159., 205.], (l - 0.5) * 8.)
  } else if l <= 0.75 {
    ([103., 159., 205.], [92., 152., 199.], (l - 0.625) * 8.)
  } else {
    ([92., 152., 199.], [110., 177., 218.], (l - 0.75) * 4.)
  };
  let alpha = |i: usize| (((a[i] + (b[i] - a[i]) * t) * f32::from(color.a)) / 255.).round() as u8;
  [0, alpha(0), alpha(1), alpha(2), color.a]
}

fn render(
  path: BezPath,
  half_x: i32,
  baseline: f32,
  color: common::Color,
  (w, h): (u32, u32),
) -> Option<RgbaImage> {
  // The leftmost covered quarter sample determines the phase when
  // packing the glyph into a buffer of half-pixel pairs.
  let left = (path.bounding_box().x0 * 4. - 0.5).ceil() as i32;
  let x = f64::from(half_x) * 0.5 - f64::from(left & 1) * 0.25;
  let path = Affine::new([1., 0., 0., -1., x, f64::from(baseline)]) * path;
  let grid = GlyphCoverage::Downsampled {
    half_pixel: half_x & 1 != 0,
    levels: alpha_levels(color),
  };
  let mask = grayscale_glyph_mask(&path, w, h, grid)?;
  Some(RgbaImage::from_fn(w, h, |x, y| {
    Rgba([color.r, color.g, color.b, mask[(x, y)][0]])
  }))
}
