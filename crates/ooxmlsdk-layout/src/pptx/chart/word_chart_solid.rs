//! Word renders filled chart polygons and their legend keys as DrawingML solids.

use super::ImageItem;
use crate::common::drawingml_3d::{self, Static3dColor};
use crate::common::drawingml_image_effects as fx;
use crate::common::drawingml_shape_raster::{
  PageToRasterMapping, rasterize_vector_scene_at_mapping,
};
use crate::common::{DisplayItem, PathItem};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk::units::CoordinateValue;

pub(super) struct RasterAxis {
  pub(super) near: f32,
  pub(super) span: f32,
  pub(super) pixels: u32,
  pub(super) model_radius: f64,
}

impl RasterAxis {
  pub(super) fn new(position: f32, size: f32, dpi: f32) -> Option<Self> {
    Self::from_origin(position, size, dpi, 0.0)
  }

  // The worksheet printer enclosure and the projected GFX tile have
  // different sample counts when Excel fits the sheet to a page.
  fn worksheet_samples(&self, origin: f64, scale: f32) -> u32 {
    let dot = 72.0 / f64::from(crate::units::OFFICE_FIXED_OUTPUT_DPI);
    let first = ((f64::from(self.near) - origin) / dot).round();
    let end = first + (f64::from(self.span) / dot).round();
    super::chart_tile_axis_samples(first, end, f64::from(scale))
  }

  fn chart_window(
    start: &mut f32,
    end: &mut f32,
    chart: f32,
    span: f32,
    dpi: f32,
    origin: f64,
  ) -> Option<Self> {
    const DOT: f64 = 72.0 / 600.0;
    let boundary = |v: f32| ((f64::from(v) - origin) / DOT).floor();
    let lo = ((f64::from(*start) - origin) / DOT).max(boundary(chart));
    let hi = ((f64::from(*end) - origin) / DOT).min(boundary(chart + span));
    if hi <= lo {
      return None;
    }
    let scale = f64::from(dpi) / 600.;
    let pixels = (hi * scale).ceil() - (lo * scale).floor();
    if !(1.0..=4096.0).contains(&pixels) {
      return None;
    }
    *start = (lo * DOT + origin) as f32;
    *end = (hi * DOT + origin) as f32;
    Some(Self {
      near: (lo.floor() * DOT + origin) as f32,
      span: ((hi.ceil() - lo.floor()) * DOT) as f32,
      pixels: pixels as u32,
      model_radius: pixels * 0.5,
    })
  }

  fn from_origin(position: f32, size: f32, dpi: f32, origin: f64) -> Option<Self> {
    const DOT: f64 = 72.0 / 600.0;
    let left = f64::from(position) - origin;
    let right = left + f64::from(size);
    let near = ((left / DOT).floor() - 2.0) * DOT;
    let far = ((right / DOT).ceil() + 2.0) * DOT;
    let span = far - near;
    let density = f64::from(dpi) / 72.0;
    let pixels = ((right + 2.0 * DOT) * density).ceil() - ((left - 2.0 * DOT) * density).floor();
    if !pixels.is_finite() || !(1.0..=4096.0).contains(&pixels) {
      return None;
    }
    Some(Self {
      near: (near + origin) as f32,
      span: span as f32,
      pixels: pixels as u32,
      // The bitmap encloses both endpoints, but the solid retains the ratio
      // of its logical diameter to that diameter plus four guard dots.
      model_radius: f64::from(size) / (f64::from(size) + 4.0 * DOT) * pixels * 0.5,
    })
  }
}

#[derive(Clone, Copy)]
pub(super) enum SolidOutput<'a> {
  WorksheetBox {
    print: super::WorksheetChartPrint,
    chart: super::ChartFrame,
    effects: Option<&'a fx::ImageEffectContainer>,
  },
  Chart,
  Worksheet(super::WorksheetChartPrint),
  WorksheetPlot(super::WorksheetChartPrint),
  ChartsheetKey,
}

impl From<Option<super::WorksheetChartPrint>> for SolidOutput<'_> {
  fn from(print: Option<super::WorksheetChartPrint>) -> Self {
    print.map_or(Self::Chart, Self::Worksheet)
  }
}

pub(super) fn lower_in_chart(
  path: &PathItem<'static>,
  scene: &a::Scene3DType,
  shape: &a::Shape3DType,
  extrusion_color: Option<Static3dColor>,
  contour_color: Option<Static3dColor>,
  output_dpi: f32,
  output: SolidOutput<'_>,
) -> Option<ImageItem> {
  let worksheet = match output {
    SolidOutput::Worksheet(print)
    | SolidOutput::WorksheetPlot(print)
    | SolidOutput::WorksheetBox { print, .. } => Some(print),
    _ => None,
  };
  let mut physical = path.clone();
  if physical.commands.is_empty() {
    let (first, rest) = physical.points.split_first()?;
    physical.commands = std::iter::once(crate::common::PathCommand::MoveTo(*first))
      .chain(rest.iter().copied().map(crate::common::PathCommand::LineTo))
      .chain(std::iter::once(crate::common::PathCommand::Close))
      .collect();
  }
  if let Some(stroke) = &mut physical.stroke {
    // The fill solid is widened by the native one-point geometry floor.
    // The unlit outline tube independently retains the actual line width.
    stroke.width.0 = stroke.width.0.max(1.0);
  }
  // The chart texture carries its gradient through projection. An opaque
  // gradient has the same closed pen envelope as an opaque solid color.
  let filled = match &physical.fill {
    crate::common::Fill::None => Some(false),
    crate::common::Fill::Solid(_) | crate::common::Fill::Gradient(_) => {
      (crate::common::drawingml_shape_raster::uniform_fill_opacity(&physical.fill) == Some(1.0))
        .then_some(true)
    }
    _ => None,
  };
  let painted_geometry = filled.and_then(|filled| {
    crate::common::drawingml_stroke::closed_shape_pen_geometry(&physical, filled)
  });
  if physical.stroke.is_some() && painted_geometry.is_none() {
    return None;
  }
  let (commands, model_bounds) = painted_geometry.as_ref().map_or(
    (physical.commands.as_slice(), physical.bounds),
    |(commands, bounds)| (commands.as_slice(), *bounds),
  );
  // Native indexed legend meshes use z=0 at the outline/extrusion, then
  // bevelT above it. The common WPS adapter instead accepts the cap's z.
  let mut solid = shape.clone();
  if let Some(bevel) = &solid.bevel_top {
    solid.z = Some(CoordinateValue::Emu(
      solid.z.map_or(0, |z| z.to_emu()) + bevel.height.map_or(76_200, |h| h.to_emu()),
    ));
  }
  let mut contour_color = contour_color;
  // Outlined gradient polygons and Excel chartsheet keys retain the pen in
  // the cap texture. The chartsheet's GFX draw uses the widened mesh without
  // an independent tube, even when the legend key's pen is visible.
  if let Some(stroke) = &path.stroke
    && !matches!(path.fill, crate::common::Fill::Gradient(_))
    && !matches!(output, SolidOutput::ChartsheetKey)
  {
    if solid.contour_width.is_some_and(|w| w.to_emu() > 0) {
      return None;
    }
    solid.contour_width = Some(CoordinateValue::Emu(
      (stroke.width.0 * 12_700.0).round() as i64
    ));
    contour_color = Some(drawingml_3d::Static3dColor {
      color: crate::model::RgbColor {
        r: stroke.color.r,
        g: stroke.color.g,
        b: stroke.color.b,
      },
      alpha: stroke.color.a,
    });
  }
  let projection = drawingml_3d::camera_projection(scene, 0.0);
  let projected = drawingml_3d::projected_output_bounds(
    projection,
    &solid,
    model_bounds.size.width.0,
    model_bounds.size.height.0,
  );
  let left = model_bounds.origin.x.0 + projected.left_pt;
  let top = model_bounds.origin.y.0 + projected.top_pt;
  let w = projected.right_pt - projected.left_pt;
  let h = projected.bottom_pt - projected.top_pt;
  let [origin_x, origin_y] = worksheet.map_or([0.0; 2], |print| print.sheet_origin);
  let mut x = RasterAxis::from_origin(left, w, output_dpi, origin_x)?;
  let mut y = RasterAxis::from_origin(top, h, output_dpi, origin_y)?;
  // Independent Word screen-quality exports place the larger filled polygon
  // directly on its output lattice; keys and small polygons take the same
  // printer-resolution path as small bubble surfaces.
  let printer_surface = (x.span.max(y.span) * output_dpi / 72.0).round() < 50.0;
  let dpi = if printer_surface {
    crate::units::OFFICE_FIXED_OUTPUT_DPI
  } else {
    output_dpi
  };
  if printer_surface {
    x = RasterAxis::from_origin(left, w, dpi, origin_x)?;
    y = RasterAxis::from_origin(top, h, dpi, origin_y)?;
    if let SolidOutput::Worksheet(print) = output {
      x.pixels = x.worksheet_samples(origin_x, print.scale);
      y.pixels = y.worksheet_samples(origin_y, print.scale);
    }
  }
  let guard = 2.0 * (72.0 / crate::units::OFFICE_FIXED_OUTPUT_DPI);
  let mut camera_near = [left - guard, top - guard];
  let mut camera_far = [left + w + guard, top + h + guard];
  // Excel renders a beveled title or legend and its shadow into one
  // target. Restrict the continuous viewport to chart space before fitting
  // the mesh. Clipping a finished image changes both edge samples.
  let mut composite = None;
  if let SolidOutput::WorksheetBox {
    chart,
    effects: Some(effects),
    ..
  } = output
  {
    let extent = fx::container_output_bounds(effects, w, h)?;
    camera_near[0] += extent.left_pt.min(0.);
    camera_near[1] += extent.top_pt.min(0.);
    camera_far[0] += (extent.right_pt - w).max(0.);
    camera_far[1] += (extent.bottom_pt - h).max(0.);
    x = RasterAxis::chart_window(
      &mut camera_near[0],
      &mut camera_far[0],
      chart.x_pt,
      chart.width_pt,
      dpi,
      origin_x,
    )?;
    y = RasterAxis::chart_window(
      &mut camera_near[1],
      &mut camera_far[1],
      chart.y_pt,
      chart.height_pt,
      dpi,
      origin_y,
    )?;
    composite = Some(effects);
  }
  let (width, height) = (x.pixels, y.pixels);
  if !crate::common::drawingml_shape_raster::fixed_output_effect_raster_size_fits(width, height) {
    return None;
  }
  let pixels_per_point = dpi / 72.0;
  let raster_bounds = super::common_rect(x.near, y.near, x.span, y.span);
  // VF11 is an independent unlit tube, but the bevel's texture retains
  // fill-plus-line paint as well. Native green-quarter-point controls tint
  // visible bevel samples beyond the tube's spatial/depth support; their
  // neutral COLOR0/1 streams cannot supply that tint. The physical paint
  // shares the observed one-point minimum, independently of tube width.
  let material_path = &physical;
  let display = DisplayItem::Path(material_path.clone());
  let mut image = rasterize_vector_scene_at_mapping(
    std::slice::from_ref(&display),
    PageToRasterMapping {
      width_px: width,
      height_px: height,
      scale_x: pixels_per_point,
      scale_y: pixels_per_point,
      translate_x: -x.near * pixels_per_point,
      translate_y: -y.near * pixels_per_point,
      text_hinting: None,
    },
  )?;
  let geometry = crate::common::drawingml_shape_raster::static_3d_shape_geometry(
    commands,
    raster_bounds,
    pixels_per_point,
  )?;
  let options = drawingml_3d::Static3dRenderOptions {
    extrusion_color: extrusion_color.or_else(|| {
      drawingml_3d::automatic_extrusion_color_from_items(std::slice::from_ref(&display))
    }),
    contour_color,
    pixels_per_point,
    model_surface: Some(drawingml_3d::Static3dSurface {
      left_px: (model_bounds.origin.x.0 - raster_bounds.origin.x.0) * pixels_per_point,
      top_px: (model_bounds.origin.y.0 - raster_bounds.origin.y.0) * pixels_per_point,
      width_px: model_bounds.size.width.0 * pixels_per_point,
      height_px: model_bounds.size.height.0 * pixels_per_point,
    }),
  };
  // The captured native matrix fits the continuous guarded window, then
  // stretches it onto the independently enclosed printer target. For the
  // half-point control its X scale is19.271128/inch, not144/7.56.
  let sx = width as f32 / (camera_far[0] - camera_near[0]);
  let sy = height as f32 / (camera_far[1] - camera_near[1]);
  let center = [
    model_bounds.origin.x.0 + model_bounds.size.width.0 * 0.5,
    model_bounds.origin.y.0 + model_bounds.size.height.0 * 0.5,
  ];
  let projection = projection
    .with_viewport_scale(sx / pixels_per_point, sy / pixels_per_point)
    .with_viewport_translation_px(
      (center[0] - camera_near[0]) * sx - (center[0] - raster_bounds.origin.x.0) * pixels_per_point,
      (center[1] - camera_near[1]) * sy - (center[1] - raster_bounds.origin.y.0) * pixels_per_point,
    );
  let realization = drawingml_3d::TextSurfaceRealizationPlan::for_shape(
    &geometry,
    projection,
    &solid,
    options,
    pixels_per_point,
  );
  let texture = realization.and_then(|realization| {
    let plan =
      drawingml_3d::TextMaterialTexturePlan::from_shape_realization(&geometry, realization)?;
    crate::common::drawingml_shape_raster::chart_fill_material_texture(material_path, plan)
  });
  let realized = realization.map(|realization| {
    geometry
      .clone()
      .with_shape_profile_realization(realization, pixels_per_point)
  });
  drawingml_3d::apply_static_3d_chart_legend_geometry(
    &mut image,
    drawingml_3d::Static3dShapeSurface {
      lighting: drawingml_3d::Static3dGeometryLighting::WordShape,
      material_texture: texture.as_ref(),
      geometry: realized.as_ref().unwrap_or(&geometry),
      material_geometry: &geometry,
      rasterization: drawingml_3d::Static3dShapeRasterization::Multisample8,
      uniform_paint_opacity: crate::common::drawingml_shape_raster::ShapeSurfacePaint::from_path(
        material_path,
      )
      .uniform_opacity(),
      two_sided_extrusion: false,
    },
    scene,
    projection,
    &solid,
    options,
  );
  if let Some(effects) = composite {
    let mut graph = effects.clone();
    fx::scale_container_pixel_lengths(&mut graph, dpi / 96.0);
    fx::apply_container_to_padded_image_with_sources(
      &mut image,
      &graph,
      (left - camera_near[0]) * sx,
      (top - camera_near[1]) * sy,
      w * sx,
      h * sy,
      Default::default(),
    );
  }
  let mut display_bounds = super::common_rect(
    raster_bounds.origin.x.0,
    raster_bounds.origin.y.0,
    x.span * (1.0 - 0.5 / width as f32),
    y.span * (1.0 - 0.5 / height as f32),
  );
  if let SolidOutput::WorksheetPlot(print) = output
    && let Some(clip) = print.page_clip
  {
    super::worksheet_scene_intersection(raster_bounds, clip)?;
    let dot = 72.0 / crate::units::OFFICE_FIXED_OUTPUT_DPI;
    let printer_size = ((x.span / dot).round() as u32, (y.span / dot).round() as u32);
    if let Some((clipped, bounds)) =
      super::clip_worksheet_scene_bitmap(&image, raster_bounds, printer_size, clip, true)
    {
      image = clipped;
      display_bounds = bounds;
    }
  }
  // Existing Office fixed-output bitmap policy: integer twips, inclusive
  // device endpoints. Keep the 600-DPI mesh independent of this resample.
  let extent = |pt: f32| {
    (((f64::from((pt * 20.0).floor()) * f64::from(output_dpi) / 1440.0).ceil() - 1.0).max(1.0))
      as u32
  };
  let target = printer_surface.then(|| {
    (
      extent(display_bounds.size.width.0),
      extent(display_bounds.size.height.0),
    )
  });
  let display_bounds = worksheet.map_or(display_bounds, |print| {
    let scale = print.scale;
    let [left, top, width, height] = crate::units::office_image_matrix_bounds(
      print.page_size[1],
      display_bounds.origin.x.0 * scale,
      print.page_size[1] - (display_bounds.origin.y.0 + display_bounds.size.height.0) * scale,
      display_bounds.size.width.0 * scale,
      display_bounds.size.height.0 * scale,
    );
    super::common_rect(left / scale, top / scale, width / scale, height / scale)
  });
  if worksheet.is_some() && !printer_surface {
    // Excel exports the sector's RGB already associated with black. Keep
    // its independent A8 mask and the chart's completed raster dimensions.
    for pixel in image.pixels_mut() {
      let alpha = u16::from(pixel[3]);
      for channel in &mut pixel.0[..3] {
        *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
      }
    }
    let mut item = super::chart_raster_image(&image, display_bounds)?;
    item.content_type = Some(
      if matches!(output, SolidOutput::WorksheetBox { effects: None, .. }) {
        crate::common::EXCEL_CHART_EFFECT_BITMAP_CONTENT_TYPE
      } else {
        crate::common::OFFICE_BLACK_MATTED_PNG_CONTENT_TYPE
      }
      .to_owned(),
    );
    return Some(item);
  }
  let mut output = super::chart_raster_image_with_target(&image, display_bounds, target, None)?;
  if printer_surface {
    output.content_type = Some("application/vnd.ooxmlsdk.wordprocessing-chart-3d+png".to_owned());
  }
  Some(output)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::common::{Color, Fill, PathCommand, Stroke};

  #[test]
  fn fitted_worksheet_keys_use_the_absolute_phase_of_the_printer_enclosure() {
    // Two equally wide keys at 86% scale can cover different GFX tiles.
    let origin = 36.0 / 0.86;
    let at = |first: f64| {
      RasterAxis::from_origin(
        (origin + (first + 2.25) * 0.12) as f32,
        78.5 * 0.12,
        600.0,
        origin,
      )
      .unwrap()
    };
    let left = at(2265.0);
    let right = at(2268.0);
    assert_eq!(left.pixels, 83);
    assert_eq!(right.pixels, 83);
    assert_eq!(left.worksheet_samples(origin, 1.0), 83);
    assert_eq!(left.worksheet_samples(origin, 0.86), 73);
    assert_eq!(right.worksheet_samples(origin, 0.86), 72);
  }

  #[test]
  fn legend_key_keeps_native_printer_targets_separate_from_pdf_images() {
    let bounds = super::super::common_rect(416.941_62, 188.027_4, 5.492_25, 5.492_25);
    let corners = [
      (bounds.origin.x.0, bounds.origin.y.0),
      (bounds.origin.x.0 + bounds.size.width.0, bounds.origin.y.0),
      (
        bounds.origin.x.0 + bounds.size.width.0,
        bounds.origin.y.0 + bounds.size.height.0,
      ),
      (bounds.origin.x.0, bounds.origin.y.0 + bounds.size.height.0),
    ]
    .map(|(x, y)| super::super::common_point(x, y));
    let mut scene = a::Scene3DType::default();
    scene.camera.preset = a::PresetCameraValues::OrthographicFront;
    scene.light_rig.rig = a::LightRigValues::ThreePoints;
    scene.light_rig.direction = a::LightRigDirectionValues::Top;
    let shape = a::Shape3DType {
      preset_material: Some(a::PresetMaterialTypeValues::Clear),
      bevel_top: Some(a::BevelTop {
        width: Some(CoordinateValue::Emu(260_350)),
        height: Some(CoordinateValue::Emu(50_800)),
        preset: Some(a::BevelPresetValues::SoftRound),
      }),
      bevel_bottom: Some(a::BevelBottom {
        preset: Some(a::BevelPresetValues::SoftRound),
        ..Default::default()
      }),
      ..Default::default()
    };
    // Actual native line controls: NoFill/.25/.5/2/4pt. A half-point
    // key's GFX full/target rectangles are3466,1558..3529,1621 /0..63.
    // The independently exported PDF places20samples in7.5physical points.
    for (width, printer, left, top, extent) in [
      (None, 51, 416.64, 187.68, 6.06),
      (Some(0.25), 61, 416.04, 187.08, 7.26),
      (Some(0.5), 63, 415.92, 186.96, 7.5),
      (Some(2.0), 84, 414.6, 185.76, 10.02),
      (Some(4.0), 117, 412.68, 183.72, 13.98),
    ] {
      let path = PathItem {
        bounds,
        points: corners.to_vec(),
        commands: std::iter::once(PathCommand::MoveTo(corners[0]))
          .chain(corners[1..].iter().copied().map(PathCommand::LineTo))
          .chain(std::iter::once(PathCommand::Close))
          .collect(),
        closed: true,
        fill: Fill::Solid(Color {
          r: 191,
          g: 191,
          b: 191,
          a: 255,
        }),
        stroke: width.map(|w| Stroke {
          width: crate::common::Pt(w),
          color: Color {
            r: 174,
            g: 90,
            b: 33,
            a: 255,
          },
          ..Default::default()
        }),
      };
      let key =
        lower_in_chart(&path, &scene, &shape, None, None, 200.0, SolidOutput::Chart).unwrap();
      let raw = image::load_from_memory(&key.data).unwrap();
      assert_eq!((raw.width(), raw.height()), (printer, printer));
      for (actual, native) in [
        (key.x_pt, left),
        (key.y_pt, top),
        (key.width_pt, extent),
        (key.height_pt, extent),
      ] {
        assert!(
          (actual - native).abs() < 0.000_1,
          "line{width:?}: {actual} != {native}"
        );
      }
      assert!(raw.to_rgba8().pixels().any(|p| p[3] > 0 && p[0] < 240));
      if width == Some(0.5) {
        // Native GPU mesh rays and the independently exported20x20 mask
        // distinguish front-face source-over from nearest-only resolve:
        // right/bottom inner edges are236/235, not184; the center is27.
        let rgba = raw.to_rgba8();
        let alpha_at_output = |x: f64, y: f64| {
          let x = x * f64::from(printer) / 20.0;
          let y = y * f64::from(printer) / 20.0;
          let left = x.floor() as u32;
          let top = y.floor() as u32;
          let fx = x - x.floor();
          let fy = y - y.floor();
          f64::from(rgba.get_pixel(left, top)[3]) * (1.0 - fx) * (1.0 - fy)
            + f64::from(rgba.get_pixel(left + 1, top)[3]) * fx * (1.0 - fy)
            + f64::from(rgba.get_pixel(left, top + 1)[3]) * (1.0 - fx) * fy
            + f64::from(rgba.get_pixel(left + 1, top + 1)[3]) * fx * fy
        };
        for (x, y, native) in [(18.0, 10.0, 236.0), (10.0, 18.0, 235.0), (10.0, 10.0, 27.0)] {
          let alpha = alpha_at_output(x, y);
          assert!(
            (alpha - native).abs() <= 3.0,
            "({x},{y}): alpha{alpha} != native{native}"
          );
        }
      }
      if width.is_none() {
        assert!(raw.to_rgba8().pixels().any(|p| p[3] > 0 && p[3] < 128));
      }
    }
  }
}
