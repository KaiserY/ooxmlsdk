//! A 3-D pie shadow is an unlit texture at the extrusion's bottom.
//!
//! The Word texture occupies a 512-square raster on a radius-100 circle's
//! 212-square support. PowerPoint and Excel chartsheets use the projected
//! chart. Changes to shadow distance and direction leave that plane unchanged.

use super::super::shadow_plane::{ImagePlane, PlaneVertex, Shadow, TEXTURE_SIZE, blur_texture};
use super::{Projector, RadialChartStyle, RadialSlice};
use crate::common::drawingml_3d::material_texture_extent;
use crate::common::drawingml_image_effects::{
  GlowSpreadKernel, ImageEffect, ImageEffectContainer, ImageEffectContainerKind,
};
use crate::common::drawingml_shape_raster::PageToRasterMapping;
use crate::common::{Fill, ShapeStyleValue};
use crate::pptx::chart::excel_chart::RadialLayoutHost;
use crate::pptx::chart::word_pie_shadow::{MODEL_RADIUS, SHADOW_SUPPORT_OUTSET};
use image::{Rgba, RgbaImage};
use ooxmlsdk_render::{
  coverage::FillRule,
  raster::{AlphaColor, RasterPaint, Surface},
};
use tiny_skia_path::{PathBuilder, Rect, Transform};

fn shadow(
  container: &ImageEffectContainer,
  worksheet_pie: bool,
  presentation: bool,
) -> Result<Option<Shadow>, ()> {
  let mut result = None;
  for effect in &container.effects {
    let next = match effect {
      // Native Word's original/empty-effect controls are pixel-identical:
      // the 3-D pie producer has no inner-shadow surface pass. Retain the
      // outer-shadow plane while ignoring this unsupported native operation.
      ImageEffect::Identity | ImageEffect::InnerShadow { .. } => None,
      ImageEffect::Container(nested) => shadow(nested, worksheet_pie, presentation)?,
      ImageEffect::OuterShadow {
        blur_radius_px,
        raster_length_scale,
        transform,
        color,
        ..
      } if (worksheet_pie || transform.is_identity())
        && *raster_length_scale == 1.0
        && blur_radius_px.is_finite()
        && *blur_radius_px >= 0.0
        && (presentation || [color.color.r, color.color.g, color.color.b] == [0; 3]) =>
      {
        Some(Shadow {
          radius_px: *blur_radius_px,
          color: *color,
        })
      }
      _ => return Err(()),
    };
    if let Some(next) = next
      && result.replace(next).is_some()
    {
      return Err(());
    }
  }
  if result.is_some() && container.kind != ImageEffectContainerKind::Sibling {
    return Err(());
  }
  Ok(result)
}

pub(super) fn lower(
  slices: &[RadialSlice],
  style: &RadialChartStyle,
  projector: &Projector,
) -> Result<Option<ImagePlane>, ()> {
  // Excel's worksheet scene projects the shadow onto the pie's floor.
  // Native controls with and without the authored scaling reuse that plane.
  let worksheet_pie = style.excel_radial_layout == Some(RadialLayoutHost::Worksheet);
  let chartsheet = style.excel_radial_layout == Some(RadialLayoutHost::Chartsheet);
  let presentation = style.layout_profile == super::super::ChartLayoutProfile::PowerPoint;
  let mut selected = None;
  let mut missing = false;
  for slice in slices {
    let effect = match style
      .point_image_effects
      .get(slice.index)
      .and_then(Option::as_ref)
    {
      Some(container) => shadow(container, worksheet_pie, presentation)?,
      None => None,
    };
    match effect {
      Some(effect) => {
        if selected.is_some_and(|previous| previous != effect) {
          return Err(());
        }
        selected = Some(effect);
      }
      None => missing = true,
    }
  }
  let Some(shadow) = selected else {
    return Ok(None);
  };
  // A uniform shadow lies under the full set of opaque sectors in their
  // own translated model positions. Project its plane once with the body.
  if missing
    || projector.parallel
    || (!chartsheet && projector.sine <= f64::EPSILON)
    || (slices.iter().map(|slice| slice.sweep).sum::<f32>() - std::f32::consts::TAU).abs() > 0.0001
    || slices.iter().any(|slice| {
      style.point_styles.get(slice.index).is_some_and(|paint| {
        matches!(
          paint.fill,
          ShapeStyleValue::NoPaint | ShapeStyleValue::Paint(Fill::None)
        ) || (!chartsheet && matches!(paint.stroke, ShapeStyleValue::Paint(_)))
      })
    })
  {
    return Err(());
  }
  let explosion = slices
    .iter()
    .map(|slice| slice.explosion)
    .fold(0.0, f32::max);
  let outset = if worksheet_pie {
    5.0
  } else {
    SHADOW_SUPPORT_OUTSET
  };
  let radius = 1.0 + f64::from(explosion) + outset / MODEL_RADIUS;
  let vertices = [
    ([-radius, -radius], [0.0, 0.0]),
    ([radius, -radius], [1.0, 0.0]),
    ([radius, radius], [1.0, 1.0]),
    ([-radius, radius], [0.0, 1.0]),
  ]
  .map(|(point, uv)| {
    let vertex = projector.vertex([point[0], point[1], -projector.thickness], [255.0; 3]);
    let reciprocal_w = vertex.texture[2];
    PlaneVertex {
      point: vertex.point,
      texture: [uv[0] * reciprocal_w, uv[1] * reciprocal_w, reciprocal_w],
    }
  });
  let dimensions = if chartsheet {
    // The side of the receiver still has a projected length at zero
    // elevation. Its vertical span alone misses perspective foreshortening.
    crate::common::drawingml_3d::projected_texture_size(|a, b| {
      let [x, y] = vertices[a].point;
      let [u, v] = vertices[b].point;
      (x - u).hypot(y - v) as f32 / crate::units::POINTS_PER_CSS_PIXEL
    })
    .ok_or(())?
  } else if presentation {
    // The PowerPoint receiver uses the camera's projected width and height
    // on the Screen lattice. Tilt and chart fit can change either texture axis.
    let extent = |axis: usize| {
      let points = vertices.map(|vertex| vertex.point[axis]);
      let min = points.into_iter().fold(f64::INFINITY, f64::min);
      let max = points.into_iter().fold(f64::NEG_INFINITY, f64::max);
      material_texture_extent((max - min) as f32 / crate::units::POINTS_PER_CSS_PIXEL)
    };
    [extent(0).ok_or(())?, extent(1).ok_or(())?]
  } else {
    [TEXTURE_SIZE; 2]
  };
  let image = texture(
    shadow,
    slices,
    radius,
    dimensions,
    presentation || chartsheet,
  )
  .ok_or(())?;
  Ok(Some(ImagePlane { vertices, image }))
}

// A chartsheet pie can have a pen and a shadow on the same bottom rim.
// The lower half of the tube passes *behind* the black shadow receiver.
// Its opacity attenuates only these samples, before resolving the outline.
pub(super) struct Receiver {
  samples: Vec<[u8; 2]>,
  width: usize,
  origin: f64,
  slope: f64,
}

impl Receiver {
  pub(super) fn new(plane: &ImagePlane, mapping: PageToRasterMapping) -> Option<Self> {
    // Reciprocal W is constant across each scanline of a pie's base.
    let [top, _, _, bottom] = plane.vertices;
    let dy = (bottom.point[1] - top.point[1]) * f64::from(mapping.scale_y);
    if dy.abs() <= f64::EPSILON {
      return None;
    }
    let slope = (bottom.texture[2] - top.texture[2]) / dy;
    let y = top.point[1] * f64::from(mapping.scale_y) + f64::from(mapping.translate_y);
    let width = mapping.width_px as usize;
    let mut samples = vec![[0; 2]; width * mapping.height_px as usize];
    plane.rasterize_samples(mapping, true, |x, y, mask, color| {
      samples[y as usize * width + x as usize] = [mask, color[3].round() as u8];
    })?;
    Some(Self {
      samples,
      width,
      slope,
      origin: top.texture[2] - y * slope,
    })
  }

  pub(super) fn composite(&self, depth: &mut [f64], colors: &mut [[u8; 4]], index: usize, sy: f64) {
    for (row, ((z, rgb), shadow)) in depth
      .chunks_exact_mut(self.width)
      .zip(colors.chunks_exact_mut(self.width))
      .zip(self.samples.chunks_exact(self.width))
      .enumerate()
    {
      let limit = self.origin + (row as f64 + sy) * self.slope;
      for ((d, c), &[mask, opacity]) in z.iter_mut().zip(rgb).zip(shadow) {
        if mask & (1 << index) == 0 || *d >= limit {
          continue;
        }
        if d.is_finite() {
          for channel in &mut c[..3] {
            *channel = ((u16::from(*channel) * u16::from(255 - opacity) + 127) / 255) as u8;
          }
        } else {
          *c = [0, 0, 0, opacity];
        }
        *d = limit;
      }
    }
  }
}

fn texture(
  shadow: Shadow,
  slices: &[RadialSlice],
  radius: f64,
  dimensions: [u32; 2],
  independent_color_coverage: bool,
) -> Option<RgbaImage> {
  let [width, height] = dimensions;
  let model_scale =
    dimensions.map(|dimension| f64::from(dimension) / (2.0 * radius * MODEL_RADIUS));
  let [radius_x, radius_y] = model_scale.map(|scale| (MODEL_RADIUS * scale) as f32);
  let [center_x, center_y] = dimensions.map(|dimension| dimension as f32 * 0.5);
  // The PowerPoint circle uses a binary caster and the shared alpha outset
  // before the public blur. Rounding during the outset retains the full
  // rectangular support at small radii and trims its corners at larger ones.
  let solid_caster = independent_color_coverage
    && shadow.radius_px > 0.0
    && slices.iter().all(|slice| slice.explosion == 0.0);
  let mut image = if solid_caster {
    RgbaImage::from_fn(width, height, |x, y| {
      let u = (x as f32 + 0.5 - center_x) / radius_x;
      let v = (y as f32 + 0.5 - center_y) / radius_y;
      let coverage = if u * u + v * v <= 1.0 { 255 } else { 0 };
      Rgba([coverage; 4])
    })
  } else {
    antialiased_caster(
      dimensions,
      [center_x, center_y],
      [radius_x, radius_y],
      slices,
    )?
  };
  let spread = if solid_caster {
    GlowSpreadKernel::AlphaOutset
  } else {
    GlowSpreadKernel::Disk
  };
  blur_texture(
    &mut image,
    shadow,
    model_scale.map(|scale| scale as f32),
    independent_color_coverage,
    spread,
  );
  Some(image)
}

fn antialiased_caster(
  [width, height]: [u32; 2],
  [center_x, center_y]: [f32; 2],
  [radius_x, radius_y]: [f32; 2],
  slices: &[RadialSlice],
) -> Option<RgbaImage> {
  let mut source = Surface::new(width, height)?;
  let mut path = PathBuilder::new();
  if slices.iter().any(|slice| slice.explosion > 0.0) {
    for slice in slices {
      let x = center_x + radius_x * slice.perspective_plane_offset.0;
      let y = center_y + radius_y * slice.perspective_plane_offset.1;
      path.move_to(x, y);
      let steps = (slice.sweep.abs() / super::word_chart_lathe_maximum_step(1.0)).ceil() as usize;
      for (_, point) in super::pie_ring(slice.start_angle, slice.sweep, steps.max(1)) {
        path.line_to(
          x + radius_x * point[0] as f32,
          y + radius_y * point[1] as f32,
        );
      }
      path.close();
    }
  } else {
    path.push_oval(Rect::from_xywh(
      center_x - radius_x,
      center_y - radius_y,
      2.0 * radius_x,
      2.0 * radius_y,
    )?);
  }
  source.fill_path(
    &path.finish()?,
    &RasterPaint::solid(AlphaColor::WHITE),
    FillRule::Winding,
    Transform::identity(),
  );
  RgbaImage::from_raw(width, height, source.into_premultiplied())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn receiver_shades_only_covered_samples_behind_the_base() {
    let receiver = Receiver {
      samples: vec![[1, 109], [1, 109], [1, 109], [2, 109]],
      width: 4,
      origin: 1.0,
      slope: 0.0,
    };
    let mut depth = [1.1, 0.9, f64::NEG_INFINITY, 0.9];
    let pen = [231, 231, 231, 255];
    let mut colors = [pen; 4];
    receiver.composite(&mut depth, &mut colors, 0, 5.0 / 16.0);
    assert_eq!(colors, [pen, [132, 132, 132, 255], [0, 0, 0, 109], pen]);
  }
}
