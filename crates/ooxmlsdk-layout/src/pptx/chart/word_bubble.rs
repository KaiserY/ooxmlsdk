//! Intrinsic Word bubble surfaces. Flat chart paths establish the ellipse;
//! the fixed-format surface has its own printer guards and lighting mesh.
use super::{
  ImageItem, OFFICE_BUBBLE_3D_SCENE, chart_raster_image_with_target, common_rect, word_pie_scene,
};
use crate::common::drawingml_3d::bubble_sphere_vertex_lighting;
use crate::common::drawingml_shape_raster::PageToRasterMapping;
use crate::common::{Fill, PathItem, Rect};

use super::word_chart_solid::RasterAxis;

pub(super) fn visible_bounds(bounds: Rect, plot: Rect) -> Option<Rect> {
  let left = bounds.origin.x.0.max(plot.origin.x.0);
  let right = (bounds.origin.x.0 + bounds.size.width.0).min(plot.origin.x.0 + plot.size.width.0);
  let top = bounds.origin.y.0.max(plot.origin.y.0);
  let bottom = (bounds.origin.y.0 + bounds.size.height.0).min(plot.origin.y.0 + plot.size.height.0);
  if right <= left || bottom <= top {
    return None;
  }
  if left == bounds.origin.x.0
    && right == bounds.origin.x.0 + bounds.size.width.0
    && top == bounds.origin.y.0
    && bottom == bounds.origin.y.0 + bounds.size.height.0
  {
    return Some(bounds);
  }
  Some(common_rect(left, top, right - left, bottom - top))
}

/// Word's GDI plot clip includes the terminal 96-dpi pixel and then snaps
/// both corners down to printer dots. The shadow bitmap can extend beyond
/// that clip in the PDF resource dictionary.
pub(super) fn shadow_clip(plot: super::PlotRect) -> Rect {
  let dot = 72.0 / crate::units::OFFICE_FIXED_OUTPUT_DPI;
  let snap = |v: f32| (v / dot).floor() * dot;
  let left = snap(plot.left);
  let top = snap(plot.top);
  let right = snap(plot.left + plot.width + 72.0 / 96.0);
  let bottom = snap(plot.top + plot.height + 72.0 / 96.0);
  common_rect(left, top, right - left, bottom - top)
}

// The sphere is lit on the original mesh. Only the output allocation is
// intersected with the plot, on the 600 dpi printer lattice.
struct SurfaceWindow {
  position: f32,
  span: f32,
  offset: f32,
  pixels: u32,
}

impl SurfaceWindow {
  fn new(axis: &RasterAxis, clip: Option<(f32, f32)>) -> Option<Self> {
    let (inset_near, inset_far) = clip.map_or((0.0, 0.0), |(near, far)| {
      let dot = 72.0 / crate::units::OFFICE_FIXED_OUTPUT_DPI;
      (
        ((near / dot).floor() * dot - axis.near).max(0.0),
        (axis.near + axis.span - (far / dot).ceil() * dot).max(0.0),
      )
    });
    let density = axis.pixels as f32 / axis.span;
    let offset = (inset_near * density).round();
    let pixels = axis
      .pixels
      .checked_sub(offset as u32 + (inset_far * density).round() as u32)?;
    (pixels > 0).then_some(Self {
      position: axis.near + inset_near,
      span: axis.span - inset_near - inset_far,
      offset,
      pixels,
    })
  }

  fn printed_span(&self) -> f32 {
    self.span * (1.0 - 0.5 / self.pixels as f32)
  }
}

pub(super) fn sphere(path: &PathItem<'static>, dpi: f32, clip: Option<Rect>) -> Option<ImageItem> {
  if path.stroke.is_some() {
    return None;
  }
  let b = path.bounds;
  let mut x = RasterAxis::new(b.origin.x.0, b.size.width.0, dpi)?;
  let mut y = RasterAxis::new(b.origin.y.0, b.size.height.0, dpi)?;
  // Native Print and Screen size ladders switch to a printer-resolution
  // surface below 50 output samples. Its PDF matrix retains the original
  // half printer sample, even after the color and mask are reduced.
  let printer_surface = (x.span.max(y.span) * dpi / 72.0).round() < 50.0;
  if printer_surface {
    x = RasterAxis::new(b.origin.x.0, b.size.width.0, 600.0)?;
    y = RasterAxis::new(b.origin.y.0, b.size.height.0, 600.0)?;
  }
  if u64::from(x.pixels) * u64::from(y.pixels) > 4_000_000 {
    return None;
  }
  let mut scene = word_pie_scene::Scene::default();
  let (color, material) = match &path.fill {
    Fill::Solid(color) if color.a == 255 => (
      [f64::from(color.r), f64::from(color.g), f64::from(color.b)],
      None,
    ),
    Fill::Gradient(gradient)
      if gradient.path.is_none() && gradient.stops.iter().all(|stop| stop.color.a == 255) =>
    {
      (
        [255.0; 3],
        Some(scene.linear_material(
          gradient,
          [
            0.0,
            0.0,
            f64::from(b.size.width.0),
            f64::from(b.size.height.0),
          ],
        )),
      )
    }
    _ => return None,
  };
  // The EMF lighting changes slope on a cubic quarter-circle profile. Large
  // surfaces have extra rings near each end before subdivision reaches the
  // middle of the arc. Flatten the realized profile on the raster lattice.
  let k = 4.0 / 3.0 * (std::f64::consts::PI / 8.0).tan();
  let quarter = [[0.0, 1.0], [k, 1.0], [1.0, k], [1.0, 0.0]];
  let sample_dpi = if printer_surface {
    crate::units::OFFICE_FIXED_OUTPUT_DPI
  } else {
    dpi
  };
  let radius = f64::from(b.size.width.0.max(b.size.height.0)) * f64::from(sample_dpi) / 144.0;
  if radius <= 0.0 {
    return None;
  }
  // The equator is the same four physical cubic arcs used by Office's
  // outline flattener. The final two chords of each quadrant share the
  // remaining span; evenly spacing a full turn moves the native creases.
  let arc = kurbo::CubicBez::new((1.0, 0.0), (1.0, k), (k, 1.0), (0.0, 1.0));
  let mut vertices = vec![arc.p0];
  crate::common::drawingml_3d::flatten_physical_cubic(arc, 0.125 / radius, &mut |p| {
    vertices.push(p)
  });
  vertices.pop();
  let equator: Vec<_> = (0..4)
    .flat_map(|quadrant| {
      vertices.iter().map(move |p| match quadrant {
        0 => (p.x, p.y),
        1 => (-p.y, p.x),
        2 => (-p.x, -p.y),
        _ => (p.y, -p.x),
      })
    })
    .collect();
  let parameters = crate::common::drawingml_3d::flatten_cubic_profile_parameters(
    quarter.map(|p| p.map(|v| v * radius)),
    0.5,
  );
  let ring = |t| {
    let ([radial, _], [dr, dz]) =
      crate::common::drawingml_3d::sample_cubic_profile(quarter, f64::from(t));
    let length = dr.hypot(dz);
    let normal_r = -dz / length;
    let normal_z = dr / length;
    equator
      .iter()
      .map(|&(u, v)| {
        let direction_length = u.hypot(v);
        let normal = [
          (normal_r * u / direction_length) as f32,
          (normal_r * v / direction_length) as f32,
          normal_z as f32,
        ];
        let point = [
          f64::from(x.pixels) * 0.5 + radial * u * x.model_radius,
          f64::from(y.pixels) * 0.5 + radial * v * y.model_radius,
        ];
        let (diffuse, specular) = bubble_sphere_vertex_lighting(&OFFICE_BUBBLE_3D_SCENE, normal);
        word_pie_scene::LitVertex {
          point,
          uv: [0.5 + radial * u * 0.5, 0.5 + radial * v * 0.5],
          diffuse,
          specular,
        }
      })
      .collect::<Vec<_>>()
  };
  let mut inner = ring(0.0);
  for &t in &parameters[1..] {
    let outer = ring(t);
    for i in 0..equator.len() {
      let j = (i + 1) % equator.len();
      scene.lit_triangle([inner[i], outer[i], inner[j]], color, material);
      scene.lit_triangle([inner[j], outer[i], outer[j]], color, material);
    }
    inner = outer;
  }
  let x = SurfaceWindow::new(
    &x,
    clip.map(|c| (c.origin.x.0, c.origin.x.0 + c.size.width.0)),
  )?;
  let y = SurfaceWindow::new(
    &y,
    clip.map(|c| (c.origin.y.0, c.origin.y.0 + c.size.height.0)),
  )?;
  let image = scene.rasterize(PageToRasterMapping {
    width_px: x.pixels,
    height_px: y.pixels,
    scale_x: 1.0,
    scale_y: 1.0,
    translate_x: -x.offset,
    translate_y: -y.offset,
    text_hinting: None,
  })?;
  let bounds = common_rect(x.position, y.position, x.printed_span(), y.printed_span());
  let target_size = printer_surface.then(|| {
    let target = |axis: &SurfaceWindow| ((axis.span - 0.06) * dpi / 72.0).floor().max(1.0) as u32;
    (target(&x), target(&y))
  });
  let mut item = chart_raster_image_with_target(&image, bounds, target_size, None)?;
  if printer_surface {
    item.content_type = Some("application/vnd.ooxmlsdk.wordprocessing-chart-3d+png".to_owned());
  }
  Some(item)
}
