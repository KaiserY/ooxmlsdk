//! Excel projects marker footprints onto the plane at the value-axis origin.
//! Columns cast onto the floor and horizontal bars onto the side wall.
//! Stacked segments share a footprint even when only the last one casts it.
use super::shadow_plane::{ImagePlane, PlaneVertex, Shadow, TEXTURE_SIZE};
use super::*;
use crate::common::drawingml_image_effects::{
  EffectRasterScale, GlowSpreadKernel, chart_shadow_texture, simple_outer_shadow_translation,
  unchanged_foreground_backdrop,
};
use image::RgbaImage;
use ooxmlsdk_render::{
  coverage::FillRule,
  raster::{AlphaColor, RasterPaint, Surface},
};
use tiny_skia_path::{PathBuilder, Rect, Transform};

pub(super) fn lower(
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  camera: Chart3DProjection,
  categories: usize,
) -> Option<ImagePlane> {
  let kind = chart.series.first()?.kind;
  let category_extent = match kind {
    ChartSeriesKind::Column if camera.rotate_x_rad > 0.0 => camera.model_width,
    ChartSeriesKind::Bar if camera.depth_vector().0 > 0.0 => camera.model_height,
    _ => return None,
  };
  if !chart
    .series
    .iter()
    .all(|series| series.is_3d && series.kind == kind)
  {
    return None;
  }
  let mut selected = None;
  let mut footprints = PathBuilder::new();
  // On a floor 100 model units wide, the 2/4/8 pt controls extend the
  // half-alpha edge by 1/2/4 units. Preserve the model aspect in the kernel.
  let depth = camera.model_depth / category_extent;
  if !depth.is_finite() || depth <= 0.0 {
    return None;
  }
  let perspective_bar = kind == ChartSeriesKind::Bar && !camera.right_angle_axes;
  let perspective_chartsheet_column =
    style.chartsheet && kind == ChartSeriesKind::Column && !camera.right_angle_axes;
  let parallel_chartsheet_column =
    worksheet_3d::parallel_column_chartsheet(chart, style.chartsheet);
  let projected_texture = perspective_bar || parallel_chartsheet_column;
  let plot = camera.input;
  let floor_point = |u: f32, v: f32| {
    if kind == ChartSeriesKind::Bar {
      camera.model_point(plot.left, plot.top + u * plot.height, v)
    } else {
      camera.model_point(plot.left + u * plot.width, plot.top + plot.height, v)
    }
  };
  let (width_px, height_px, category_span, depth_span) = if projected_texture {
    // The receiver uses independent power-of-two texture axes. Camera-yaw and
    // depth controls retain the normalized world coordinates in both axes.
    let extent = |span: f32| {
      let mut pixels = span / crate::units::POINTS_PER_CSS_PIXEL;
      // Projected walls request enough texels to enclose the full
      // edge before selecting the power-of-two allocation.
      if perspective_bar {
        pixels = pixels.ceil();
      }
      // The shadow receiver retains at least 16 texels per axis. A shallow
      // box-bar floor can project to only six screen pixels. Its opacity ramp
      // still traverses the first pair of samples of a 16-texel texture.
      crate::common::drawingml_3d::material_texture_extent(pixels)
        .map(|n| n.clamp(16, TEXTURE_SIZE) as f32)
    };
    // In a parallel volume the receiver keeps the unforeshortened model
    // axes. Only the subsequent projection compresses the floor depth.
    let (width, height) = if parallel_chartsheet_column {
      (
        extent(camera.scale * category_extent)?,
        extent(camera.scale * camera.model_depth)?,
      )
    } else {
      let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]
        .map(|(u, v)| camera.project_model(floor_point(u, v)));
      let edge =
        |a: usize, b: usize| (corners[a].0 - corners[b].0).hypot(corners[a].1 - corners[b].1);
      (
        extent((edge(0, 1) + edge(2, 3)) * 0.5)?,
        extent((edge(0, 2) + edge(1, 3)) * 0.5)?,
      )
    };
    (
      width,
      height,
      width / depth.max(1.0),
      height * depth.min(1.0),
    )
  } else {
    let width = (TEXTURE_SIZE as f32 / depth.max(1.0)).round().max(1.0);
    let height = (width * depth).round().clamp(1.0, TEXTURE_SIZE as f32);
    (width, height, width, height)
  };
  for (series_index, series) in chart.series.iter().enumerate() {
    let (front, back) = chart_3d_series_depth_slot(chart, series_index);
    let slots = SeriesPeerSlot::new(chart, series_index, false);
    for (index, value) in series.values.iter().enumerate() {
      if value.is_none() {
        continue;
      }
      let effects = resolved_chart_shape_effects(
        style,
        series_index,
        Some(index),
        ChartShapeEffectTarget::FilledPolygon,
      );
      let Some(shadow) = effects
        .image_effects
        .and_then(unchanged_foreground_backdrop)
        .and_then(|backdrop| simple_outer_shadow_translation(&backdrop))
      else {
        continue;
      };
      if shadow.color.alpha == 0
        || (!perspective_bar && !perspective_chartsheet_column && shadow.blur_radius_px <= 0.0)
      {
        continue;
      }
      if shadow.color.color != RgbColor::default()
        || (kind == ChartSeriesKind::Bar
          && !perspective_bar
          && (shadow.offset_x_px != 0.0 || shadow.offset_y_px != 0.0))
      {
        continue;
      }
      let effect = Shadow {
        radius_px: shadow.blur_radius_px,
        color: shadow.color,
      };
      if selected.is_some_and(|previous| previous != effect) {
        return None;
      }
      selected = Some(effect);
      let Some(slot) = slots.at(chart, series.kind, index, categories) else {
        continue;
      };
      // The perspective chartsheet's floor pass contracts box footprints
      // along depth before blurring. The category width remains the full
      // slot; independent chart-width and blur controls retain that split.
      let inset = if perspective_chartsheet_column && series.shape_3d == c::ShapeValues::Box {
        (back - front) / 6.0
      } else {
        0.0
      };
      let bounds = Rect::from_xywh(
        (slot.center - slot.width * 0.5) as f32 * category_span,
        (if projected_texture {
          1.0 - back
        } else {
          front + inset
        }) * depth_span,
        slot.width as f32 * category_span,
        (back - front - 2.0 * inset) * depth_span,
      )?;
      match series.shape_3d {
        c::ShapeValues::Cone | c::ShapeValues::ConeToMax | c::ShapeValues::Cylinder => {
          footprints.push_oval(bounds)
        }
        c::ShapeValues::Box | c::ShapeValues::Pyramid | c::ShapeValues::PyramidToMaximum => {
          footprints.push_rect(bounds)
        }
      }
    }
  }

  let effect = selected?;
  let model_scale = category_span / (100.0 * category_extent / camera.model_width);
  let radius = effect.radius_px * crate::units::POINTS_PER_CSS_PIXEL * model_scale;
  let y_scale = depth_span / (depth * category_span);
  if radius * y_scale.max(1.0) > TEXTURE_SIZE as f32 {
    return None;
  }
  let padding = (radius * y_scale.max(1.0)).ceil() as u32 + 1;
  let (width, height) = (width_px as u32, height_px as u32);
  let mut mask = Surface::new(width + 2 * padding, height + 2 * padding)?;
  // Projected receiver textures rasterize the footprint at texel
  // centers before dilation and blur. Fractional coverage can add a
  // whole extra row to the narrow depth axis of a horizontal bar.
  let mut paint = RasterPaint::solid(AlphaColor::BLACK);
  paint.anti_alias = !projected_texture;
  mask.fill_path(
    &footprints.finish()?,
    &paint,
    FillRule::Winding,
    Transform::from_translate(padding as f32, padding as f32),
  );
  let mask = RgbaImage::from_raw(mask.width(), mask.height(), mask.into_premultiplied())?;
  let image = chart_shadow_texture(
    &mask,
    radius,
    EffectRasterScale {
      x: 1.0,
      y: if projected_texture { y_scale } else { 1.0 },
    },
    effect.color,
    false,
    if perspective_bar {
      // Along the short texture axis the outermost row retains the
      // expanded category footprint before the Gaussian pass.
      GlowSpreadKernel::Square
    } else {
      GlowSpreadKernel::Disk
    },
  );
  let image = image::imageops::crop_imm(&image, padding, padding, width, height).to_image();
  let vertices = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].map(|(u, v)| {
    let model = floor_point(u, v);
    let (x, y) = camera.project_model(model);
    let w = camera.camera_distance.map_or(1.0, |distance| {
      let z = rotate_chart_model_point(camera.rotate_x_rad, camera.rotate_y_rad, model)[2];
      distance / (distance + z).max(distance * 0.15)
    });
    let v = if projected_texture {
      (1.0 - v) * depth_span / height_px
    } else {
      v
    };
    PlaneVertex {
      point: [f64::from(x), f64::from(y)],
      texture: [
        f64::from(u * category_span / width_px * w),
        f64::from(v * w),
        f64::from(w),
      ],
    }
  });
  Some(ImagePlane { vertices, image })
}
