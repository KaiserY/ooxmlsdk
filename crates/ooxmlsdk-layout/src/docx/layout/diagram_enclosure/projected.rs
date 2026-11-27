//! Device-space enclosure for orthographic SmartArt with a planar shadow.

use super::*;
use common::drawingml_image_effects as effects;
use image::{GrayImage, Luma};
use kurbo::{PathEl, Point, Rect, Vec2};

const PX_PER_PT: f64 = RECORDING_DPI as f64 / 72.0;

// The renderer resolves the eight jittered drawing passes into an A8
// surface, quantizing the incoming and retained weights at every pass.
const PASS_X: [u8; 8] = [0, 6, 4, 7, 1, 3, 5, 2];

pub(super) struct Caster {
  path: BezPath,
  face: Rect,
  projected: bool,
  shadow_offset: Vec2,
  radius: f64,
  shadow_alpha: u8,
  text: Option<Rect>,
}

impl Caster {
  fn new(shape: &InlineShape) -> Option<Self> {
    if shape.rotation_deg != 0.0
      || shape.flip_horizontal
      || shape.flip_vertical
      || shape.stroke.is_some()
      || shape.stroke_override.is_some()
      || shape.fill_image.is_some()
      || shape.canvas_children.is_some()
      || shape.text_warp.is_some()
      || shape
        .static3d
        .as_ref()
        .is_some_and(|s| !wordprocessing_shape_3d_flat_front_bevel(s))
    {
      return None;
    }
    if let Some(fill) = shape.fill_override.as_deref() {
      if common::drawingml_shape_raster::uniform_fill_opacity(fill)? != 1.0 {
        return None;
      }
    } else if shape.fill_color.is_none() || shape.fill_pattern.is_some() {
      return None;
    }
    let projected = shape.static3d.is_some();
    let InlineShapeGeometry::Path { paths, preset, .. } = &shape.geometry else {
      return None;
    };
    if projected && *preset != Some(a::ShapeTypeValues::Ellipse) {
      return None;
    }
    if !projected && !shape.text_box_blocks.is_empty() {
      return None;
    }
    let source = Rect::new(
      f64::from(shape.offset_x_pt),
      f64::from(shape.offset_y_pt),
      f64::from(shape.offset_x_pt + shape.width_pt),
      f64::from(shape.offset_y_pt + shape.height_pt),
    );
    let quantize = |pt: f64| (pt * PX_PER_PT).round();
    let face = Rect::new(
      quantize(source.x0),
      quantize(source.y0),
      quantize(source.x1),
      quantize(source.y1),
    );
    if !source.is_finite() || face.width() <= 0.0 || face.height() <= 0.0 {
      return None;
    }
    let path = if projected {
      let radii = Vec2::new(face.width() / 2.0, face.height() / 2.0);
      let mut path = BezPath::new();
      path.move_to(face.center() + Vec2::new(radii.x, 0.0));
      common::drawingml_geometry::append_transformed_word_shape_arc(
        &mut path,
        kurbo::Arc {
          center: face.center(),
          radii,
          start_angle: 0.0,
          sweep_angle: std::f64::consts::TAU,
          x_rotation: 0.0,
        },
        Affine::IDENTITY,
      );
      path.close_path();
      path
    } else {
      let [path] = paths.as_slice() else {
        return None;
      };
      if path.fill_mode != common::DrawingPathFillMode::Normal {
        return None;
      }
      BezPath::from_vec(common::drawingml_geometry::mapped_path_elements(
        &path.commands,
        |p| {
          Point::new(
            face.x0 + f64::from(p.x.0) * face.width() / source.width(),
            face.y0 + f64::from(p.y.0) * face.height() / source.height(),
          )
        },
      ))
    };
    let (radius, shadow_offset, shadow_alpha) = match shape.effects.as_ref() {
      None if !projected => (0.0, Vec2::ZERO, 0),
      Some(common::DrawingEffectSource::List {
        resolved: Some(e), ..
      }) if !projected && e.effects.is_empty() => (0.0, Vec2::ZERO, 0),
      Some(common::DrawingEffectSource::List {
        resolved: Some(e), ..
      }) => {
        let backdrop = effects::unchanged_foreground_backdrop(e)?;
        let shadow = effects::simple_outer_shadow_translation(&backdrop)?;
        let [effects::ImageEffect::OuterShadow { color, .. }] = backdrop.effects.as_slice() else {
          return None;
        };
        let scale = f64::from(RECORDING_DPI / units::CSS_PIXELS_PER_INCH);
        (
          f64::from(shadow.blur_radius_px) * scale,
          Vec2::new(
            f64::from(shadow.offset_x_px) * scale,
            f64::from(shadow.offset_y_px) * scale,
          ),
          color.alpha,
        )
      }
      _ => return None,
    };
    // Device coordinates are bounded before constructing textures or scanning bands.
    if !radius.is_finite() || radius < 0.0 || !shadow_offset.is_finite() {
      return None;
    }
    Some(Self {
      path,
      face,
      projected,
      shadow_offset,
      radius,
      shadow_alpha,
      text: None,
    })
  }

  fn texture_frame(&self) -> Rect {
    let recorded = self.text.map_or(self.face, |r| self.face.union(r));
    self
      .face
      .union((recorded + self.shadow_offset).inflate(self.radius, self.radius))
  }

  fn window(&self) -> Rect {
    let guard = if self.projected { 2.0 } else { 0.0 };
    self.texture_frame().inflate(guard, guard)
  }

  fn composite(&self, target: &mut GrayImage, origin: (i32, i32)) -> Option<()> {
    let texture = self.texture_frame();
    let window = self.window();
    let device = window.expand();
    let extent = |length: f64| {
      if self.projected {
        common::drawingml_3d::material_texture_extent(length as f32)
      } else {
        Some(length.ceil().max(1.0) as u32)
      }
    };
    let (w, h) = (extent(texture.width())?, extent(texture.height())?);
    if !common::drawingml_shape_raster::fixed_output_effect_raster_size_fits(w, h) {
      return None;
    }
    let (sx, sy) = (
      f64::from(w) / texture.width(),
      f64::from(h) / texture.height(),
    );
    let shadow = if self.shadow_alpha == 0 {
      None
    } else {
      let to_texture = Affine::scale_non_uniform(sx, sy)
        * Affine::translate(self.shadow_offset - texture.origin().to_vec2());
      let coverage = coverage(&(to_texture * &self.path), w, h)?;
      let (rx, ry) = (self.radius * sx, self.radius * sy);
      let mut shadow = effects::finite_gaussian_blur_alpha_with_sigma(
        &coverage,
        rx as usize,
        rx as f32 / 3.0,
        ry as usize,
        ry as f32 / 3.0,
      );
      for a in shadow.as_mut() {
        *a = ((u16::from(*a) * u16::from(self.shadow_alpha) + 127) / 255) as u8;
      }
      Some(shadow)
    };
    let (dw, dh) = (device.width() as u32, device.height() as u32);
    let to_device = Affine::scale_non_uniform(
      device.width() / window.width(),
      device.height() / window.height(),
    ) * Affine::translate(-window.origin().to_vec2());
    let flat_face = if self.projected {
      None
    } else {
      Some(coverage(&(to_device * &self.path), dw, dh)?)
    };
    for y in 0..dh {
      for x in 0..dw {
        let at = |offset: (f64, f64)| {
          Point::new(
            window.x0 + (f64::from(x) + offset.0) * window.width() / device.width(),
            window.y0 + (f64::from(y) + offset.1) * window.height() / device.height(),
          )
        };
        let sample = |p: Point| {
          let Some(shadow) = &shadow else {
            return 0;
          };
          if !texture.contains(p) {
            return 0;
          }
          let texel = |v: f64, dim: u32| {
            (((v * 256.0).round_ties_even() / 256.0).floor() as u32).min(dim - 1)
          };
          shadow
            .get_pixel(
              texel((p.x - texture.x0) * sx, w),
              texel((p.y - texture.y0) * sy, h),
            )
            .0[0]
        };
        let alpha = if let Some(flat) = &flat_face {
          over(flat.get_pixel(x, y).0[0], sample(at((0.5, 0.5))))
        } else {
          let mut alpha = 0u32;
          for (j, sub_x) in PASS_X.into_iter().enumerate() {
            let p = at(((f64::from(sub_x) + 0.5) / 8.0, (j as f64 + 0.5) / 8.0));
            let delta = p - self.face.center();
            let inside = (delta.x / (self.face.width() / 2.0)).powi(2)
              + (delta.y / (self.face.height() / 2.0)).powi(2)
              <= 1.0;
            let value = if inside { 255 } else { u32::from(sample(p)) };
            let pass = j as u32 + 1;
            alpha = (value * (255 / pass) + alpha * ((255 * (pass - 1)) / pass) + 127) / 255;
          }
          alpha as u8
        };
        let out = target.get_pixel_mut(
          (device.x0 as i32 - origin.0) as u32 + x,
          (device.y0 as i32 - origin.1) as u32 + y,
        );
        out.0[0] = over(alpha, out.0[0]);
      }
    }
    Some(())
  }
}

fn over(source: u8, dest: u8) -> u8 {
  source + ((u16::from(dest) * u16::from(255 - source) + 127) / 255) as u8
}

/// GDI+ PixelOffsetModeHalf samples a flattened path at i/8, j/4. Only
/// one row of subpixel intersections is needed to accumulate its A8 mask.
fn coverage(path: &BezPath, w: u32, h: u32) -> Option<GrayImage> {
  let path = common::flatten_gdiplus_device_path(path)?;
  let mut edges = Vec::new();
  let mut start = Point::ZERO;
  let mut last = start;
  for &el in path.elements() {
    let next = match el {
      PathEl::MoveTo(p) => {
        start = p;
        last = p;
        continue;
      }
      PathEl::LineTo(p) => p,
      PathEl::ClosePath => start,
      _ => return None,
    };
    if next.y != last.y {
      edges.push((last, next));
    }
    last = next;
  }
  let mut image = GrayImage::new(w, h);
  let mut crossings = Vec::with_capacity(edges.len());
  for y in 0..h {
    for sub in 0..4 {
      crossings.clear();
      let yy = f64::from(y) + f64::from(sub) / 4.0;
      for &(a, b) in &edges {
        if (a.y > yy) != (b.y > yy) {
          crossings.push(a.x + (b.x - a.x) * (yy - a.y) / (b.y - a.y));
        }
      }
      crossings.sort_unstable_by(f64::total_cmp);
      for &[left, right] in crossings.as_chunks::<2>().0 {
        let start = (left * 8.0).ceil().clamp(0.0, f64::from(w) * 8.0) as u32;
        let end = (right * 8.0).ceil().clamp(0.0, f64::from(w) * 8.0) as u32;
        for x in start / 8..end.div_ceil(8) {
          image.get_pixel_mut(x, y).0[0] += (end.min(8 * x + 8) - start.max(8 * x)) as u8;
        }
      }
    }
  }
  for a in image.as_mut() {
    *a = ((u16::from(*a) * 255 + 16) / 32) as u8;
  }
  Some(image)
}

fn text_cells(items: &[PageItem], casters: &mut [Caster], metrics: &mut TextMetrics) -> Option<()> {
  for item in items {
    match item {
      PageItem::IndependentTextFrame(children)
      | PageItem::Group(children)
      | PageItem::InlineObjectGroup(children)
      | PageItem::FloatingDrawing {
        items: children, ..
      } => text_cells(children, casters, metrics)?,
      PageItem::Text(run)
        if !run.style.hidden
          && !run.style.semantic_only
          && !run
            .text
            .chars()
            .all(|c| c.is_whitespace() || c == '\u{200b}') =>
      {
        let host = run.wordprocessing_effect_host?;
        let frame = host.shape_bounds;
        let source = Rect::new(
          pixel(frame.x_pt),
          pixel(frame.y_pt),
          pixel(frame.x_pt + frame.width_pt),
          pixel(frame.y_pt + frame.height_pt),
        );
        let mut owners = casters
          .iter_mut()
          .filter(|c| c.projected && c.face == source);
        let caster = owners.next()?;
        if owners.next().is_some() || run.style.rotation_deg != 0.0 {
          return None;
        }
        // The shadow source below is the opaque face. A glyph protruding
        // beyond it supplies independent alpha and needs its own caster.
        let y = baseline(run, metrics);
        if let Some((l, t, r, b)) = text_item_ink_bounds_with_paint_metrics(
          run,
          metrics,
          &run.style,
          std::convert::identity,
          Some(y),
          false,
          true,
        ) {
          let center = caster.face.center();
          for (x, y) in [(l, t), (l, b), (r, t), (r, b)] {
            let dx = (f64::from(x) * PX_PER_PT - center.x) / (caster.face.width() / 2.0);
            let dy = (f64::from(y) * PX_PER_PT - center.y) / (caster.face.height() / 2.0);
            if dx * dx + dy * dy > 1.0 {
              return None;
            }
          }
        }
        let cell = recorded_text_cell(run, metrics, RECORDING_DPI)?;
        let bounds = Rect::new(
          f64::from(cell.origin.x.0),
          f64::from(cell.origin.y.0),
          f64::from(cell.origin.x.0 + cell.size.width.0),
          f64::from(cell.origin.y.0 + cell.size.height.0),
        );
        include(
          &mut caster.text,
          Affine::scale(PX_PER_PT).transform_rect_bbox(bounds),
        );
      }
      _ => {}
    }
  }
  Some(())
}

pub(super) fn casters(children: &[InlineItem]) -> Option<Vec<Caster>> {
  children
    .iter()
    .map(|item| match item {
      InlineItem::Shape(shape) => Caster::new(shape),
      _ => None,
    })
    .collect()
}

pub(super) fn extent(
  mut casters: Vec<Caster>,
  items: &[PageItem],
  metrics: &mut TextMetrics,
  width: f32,
  height: f32,
) -> Option<super::super::super::DrawingEffectExtent> {
  text_cells(items, &mut casters, metrics)?;
  let mut frame = Rect::new(0.0, 0.0, pixel(width), pixel(height));
  for c in &casters {
    frame = frame.union(c.window().expand());
  }
  // Keep all float-to-integer conversions and raster allocations bounded.
  if !frame.is_finite()
    || frame.width().max(frame.height()) > 65535.0
    || frame.x0 < -65535.0
    || frame.y0 < -65535.0
  {
    return None;
  }
  let (w, h) = (frame.width() as u32, frame.height() as u32);
  if !common::drawingml_shape_raster::fixed_output_effect_raster_size_fits(w, h) {
    return None;
  }
  let mut alpha = GrayImage::from_pixel(w, h, Luma([0]));
  let origin = (frame.x0 as i32, frame.y0 as i32);
  for c in &casters {
    c.composite(&mut alpha, origin)?;
  }
  let bounds = super::contour::bounds(&alpha, origin)?;
  Some(recording_effect_extent(bounds, width, height))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn diagram_shadow_caster_uses_gdiplus_curve_coverage_before_blurring() {
    // First quadrant returned by GraphicsPath.AddEllipse at this nonintegral
    // device size. Flattening and scan conversion are separate stages.
    let mut path = BezPath::new();
    path.move_to((61.026546, 29.931704));
    path.curve_to(
      (61.026546, 44.015228),
      (48.030914, 55.432186),
      (32.0, 55.432186),
    );
    let flat = common::flatten_gdiplus_device_path(&path).unwrap();
    let vertices: Vec<_> = flat
      .elements()
      .iter()
      .filter_map(|el| match *el {
        PathEl::MoveTo(p) | PathEl::LineTo(p) => Some((p.x, p.y)),
        _ => None,
      })
      .collect();
    assert_eq!(
      vertices,
      [
        (61.0625, 29.9375),
        (60.5, 35.0625),
        (58.75, 39.875),
        (56.125, 44.1875),
        (52.5625, 48.0),
        (48.25, 51.0625),
        (43.3125, 53.4375),
        (37.875, 54.9375),
        (32.0, 55.4375)
      ]
    );
    let path = Rect::new(0.25, 0.5, 1.75, 1.5).to_path(0.25);
    assert_eq!(
      coverage(&path, 3, 2).unwrap().as_raw(),
      &[96, 96, 0, 96, 96, 0]
    );
  }

  #[test]
  fn diagram_placement_moves_resolved_gradient_endpoints_with_the_path() {
    let common_point = |x, y| common::Point {
      x: common::Pt(x),
      y: common::Pt(y),
    };
    let endpoints = (common_point(3.0, 4.0), common_point(3.0, 8.0));
    let mut item = PageItem::path(common::PathItem {
      fill: common::Fill::Gradient(common::GradientFill {
        line: Some(endpoints),
        ..Default::default()
      }),
      ..Default::default()
    });
    translate_page_item_in_place(&mut item, 12.0, 20.0);
    shift_page_item_y(&mut item, 2.0);
    let PageItem::Path(path) = item else {
      panic!("expected translated path")
    };
    let common::Fill::Gradient(gradient) = &path.fill else {
      panic!("expected gradient")
    };
    assert_eq!(
      gradient.line,
      Some((common_point(15.0, 26.0), common_point(15.0, 30.0)))
    );
  }
}
