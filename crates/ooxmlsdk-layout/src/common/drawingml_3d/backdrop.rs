//! A complete effect drawable has a texture domain separate from the solid.

use super::super::drawingml_shape_raster::PageToRasterMapping;
use super::*;

#[derive(Clone, Copy, Debug)]
pub(crate) struct BackdropTexturePlan {
  pub(crate) mapping: PageToRasterMapping,
  target: PageToRasterMapping,
  inverse: [[f32; 3]; 3],
  centre: (f32, f32),
  source_origin_in_target: (f32, f32),
  projected_corners: [(f32, f32); 4],
}

impl BackdropTexturePlan {
  pub(crate) fn new(
    source_bounds: Rect,
    target: PageToRasterMapping,
    model: Static3dSurface,
    projection: Static3dProjection,
    plane_z_pt: f32,
    allocation_pixels_per_point: f32,
  ) -> Option<Self> {
    let scale = target.scale_x;
    if !scale.is_finite()
      || scale <= 0.0
      || target.scale_y != scale
      || !allocation_pixels_per_point.is_finite()
      || allocation_pixels_per_point <= 0.0
      || !source_bounds.size.width.0.is_finite()
      || !source_bounds.size.height.0.is_finite()
      || source_bounds.size.width.0 <= 0.0
      || source_bounds.size.height.0 <= 0.0
      || target.width_px == 0
      || target.height_px == 0
    {
      return None;
    }
    let centre = (
      model.left_px + model.width_px * 0.5,
      model.top_px + model.height_px * 0.5,
    );
    let matrix = plane_homography(
      projection,
      plane_z_pt * scale,
      model.width_px,
      model.height_px,
      scale,
    );
    let inverse = inverse_3x3(matrix)?;
    let source_origin_in_target = (
      source_bounds.origin.x.0 * scale + target.translate_x,
      source_bounds.origin.y.0 * scale + target.translate_y,
    );
    let left = source_origin_in_target.0 - centre.0;
    let top = source_origin_in_target.1 - centre.1;
    let right = left + source_bounds.size.width.0 * scale;
    let bottom = top + source_bounds.size.height.0 * scale;
    let projected_corners =
      [(left, top), (right, top), (right, bottom), (left, bottom)].map(|(x, y)| {
        let p = map_homogeneous(matrix, x, y);
        (p.0 + centre.0, p.1 + centre.1)
      });
    Self::from_corners(
      source_bounds,
      target,
      inverse,
      centre,
      source_origin_in_target,
      projected_corners,
      allocation_pixels_per_point,
    )
  }

  fn from_corners(
    source_bounds: Rect,
    target: PageToRasterMapping,
    inverse: [[f32; 3]; 3],
    centre: (f32, f32),
    source_origin_in_target: (f32, f32),
    projected_corners: [(f32, f32); 4],
    allocation_pixels_per_point: f32,
  ) -> Option<Self> {
    if projected_corners
      .iter()
      .any(|p| !p.0.is_finite() || !p.1.is_finite())
    {
      return None;
    }
    let edge = |a: usize, b: usize| {
      let dx = (projected_corners[b].0 - projected_corners[a].0) / target.scale_x;
      let dy = (projected_corners[b].1 - projected_corners[a].1) / target.scale_y;
      dx.hypot(dy) * allocation_pixels_per_point
    };
    let [width_px, height_px] = material_texture::projected_texture_size(edge)?;
    let scale_x = width_px as f32 / source_bounds.size.width.0;
    let scale_y = height_px as f32 / source_bounds.size.height.0;
    let mapping = PageToRasterMapping {
      width_px,
      height_px,
      scale_x,
      scale_y,
      translate_x: -source_bounds.origin.x.0 * scale_x,
      translate_y: -source_bounds.origin.y.0 * scale_y,
      text_hinting: None,
    };
    Some(Self {
      mapping,
      target,
      inverse,
      centre,
      source_origin_in_target,
      projected_corners,
    })
  }

  /// Keep prerequisite source/intermediate pixels even when they lie outside
  /// the final effect drawable. Expansion is by whole texture pixels: the
  /// final crop is a subrectangle, never another resize or a shifted grid.
  pub(crate) fn working_mapping(self, bounds: Rect) -> Option<(PageToRasterMapping, u32, u32)> {
    let m = self.mapping;
    let left = (bounds.origin.x.0 * m.scale_x + m.translate_x)
      .floor()
      .min(0.0);
    let top = (bounds.origin.y.0 * m.scale_y + m.translate_y)
      .floor()
      .min(0.0);
    let right = ((bounds.origin.x.0 + bounds.size.width.0) * m.scale_x + m.translate_x)
      .ceil()
      .max(m.width_px as f32);
    let bottom = ((bounds.origin.y.0 + bounds.size.height.0) * m.scale_y + m.translate_y)
      .ceil()
      .max(m.height_px as f32);
    if [left, top, right, bottom].iter().any(|v| !v.is_finite())
      || right - left >= u32::MAX as f32
      || bottom - top >= u32::MAX as f32
    {
      return None;
    }
    Some((
      PageToRasterMapping {
        width_px: (right - left) as u32,
        height_px: (bottom - top) as u32,
        translate_x: m.translate_x - left,
        translate_y: m.translate_y - top,
        ..m
      },
      -left as u32,
      -top as u32,
    ))
  }

  pub(crate) fn project(self, texture: &RgbaImage) -> Option<RgbaImage> {
    if texture.dimensions() != (self.mapping.width_px, self.mapping.height_px) {
      return None;
    }
    let mut output = RgbaImage::new(self.target.width_px, self.target.height_px);
    let x0 = self
      .projected_corners
      .iter()
      .map(|p| p.0)
      .fold(f32::INFINITY, f32::min)
      .floor()
      .max(0.0) as u32;
    let y0 = self
      .projected_corners
      .iter()
      .map(|p| p.1)
      .fold(f32::INFINITY, f32::min)
      .floor()
      .max(0.0) as u32;
    let x1 = self
      .projected_corners
      .iter()
      .map(|p| p.0)
      .fold(f32::NEG_INFINITY, f32::max)
      .ceil()
      .max(0.0) as u32;
    let y1 = self
      .projected_corners
      .iter()
      .map(|p| p.1)
      .fold(f32::NEG_INFINITY, f32::max)
      .ceil()
      .max(0.0) as u32;
    for y in y0..y1.min(output.height()) {
      for x in x0..x1.min(output.width()) {
        let local = map_homogeneous(
          self.inverse,
          x as f32 + 0.5 - self.centre.0,
          y as f32 + 0.5 - self.centre.1,
        );
        let tx = (local.0 + self.centre.0 - self.source_origin_in_target.0)
          * (self.mapping.scale_x / self.target.scale_x)
          - 0.5;
        let ty = (local.1 + self.centre.1 - self.source_origin_in_target.1)
          * (self.mapping.scale_y / self.target.scale_y)
          - 0.5;
        if let Some(pixel) = sample_bilinear(texture, tx, ty) {
          output.put_pixel(x, y, pixel);
        }
      }
    }
    Some(output)
  }

  /// Sample the source drawable on the scene's final target, without first
  /// projecting it into a working bitmap and resampling that bitmap. The
  /// window is in the same model coordinates as the physical scene; texture
  /// allocation and the PDF placement rectangle do not redefine this window.
  pub(crate) fn project_on_grid(
    self,
    texture: &RgbaImage,
    grid: Static3dTextFinalGrid,
  ) -> Option<RgbaImage> {
    self.project_samples(
      texture,
      (grid.width_px, grid.height_px),
      TextSurfaceRasterization::Final(grid),
      sample_bilinear,
    )
  }

  /// On the destination grid the projected quad supplies edge coverage.
  /// Clamp its texture to avoid attenuating partially covered edges again.
  pub(crate) fn project_multisampled(self, texture: &RgbaImage) -> Option<RgbaImage> {
    self.project_samples(
      texture,
      (self.target.width_px, self.target.height_px),
      TextSurfaceRasterization::MultisampleSource,
      sample_bilinear_clamped,
    )
  }

  fn project_samples(
    self,
    texture: &RgbaImage,
    dimensions: (u32, u32),
    raster: TextSurfaceRasterization<'_>,
    sample: impl Fn(&RgbaImage, f32, f32) -> Option<Rgba<u8>>,
  ) -> Option<RgbaImage> {
    if texture.dimensions() != (self.mapping.width_px, self.mapping.height_px) {
      return None;
    }
    let pattern = raster.sample_pattern();
    let corners = self
      .projected_corners
      .map(|point| raster.surface_to_raster(point, dimensions));
    if corners.iter().any(|p| !p.0.is_finite() || !p.1.is_finite()) {
      return None;
    }
    let mut output = RgbaImage::new(dimensions.0, dimensions.1);
    let left = corners
      .iter()
      .map(|p| p.0)
      .fold(f32::INFINITY, f32::min)
      .floor()
      .max(0.0) as u32;
    let top = corners
      .iter()
      .map(|p| p.1)
      .fold(f32::INFINITY, f32::min)
      .floor()
      .max(0.0) as u32;
    let right = corners
      .iter()
      .map(|p| p.0)
      .fold(f32::NEG_INFINITY, f32::max)
      .ceil()
      .max(0.0) as u32;
    let bottom = corners
      .iter()
      .map(|p| p.1)
      .fold(f32::NEG_INFINITY, f32::max)
      .ceil()
      .max(0.0) as u32;
    let triangles = [
      [corners[0], corners[1], corners[2]],
      [corners[0], corners[2], corners[3]],
    ];
    for y in top..bottom.min(dimensions.1) {
      for x in left..right.min(dimensions.0) {
        let mut associated = [0.0_f32; 4];
        for [a, b, c] in triangles {
          let area = text_surface_edge(a, b, c);
          if area.abs() <= 1.0e-6 {
            continue;
          }
          let mut coverage = 0;
          for i in 0..pattern.count() {
            let s = pattern.position(i);
            if text_surface_triangle_covers_sample(a, b, c, (x as f32 + s.0, y as f32 + s.1), area)
            {
              coverage |= 1 << i;
            }
          }
          let Some(centroid) = pattern.centroid(coverage) else {
            continue;
          };
          let point =
            raster.raster_to_surface((x as f32 + centroid.0, y as f32 + centroid.1), dimensions);
          let local = map_homogeneous(
            self.inverse,
            point.0 - self.centre.0,
            point.1 - self.centre.1,
          );
          let tx = (local.0 + self.centre.0 - self.source_origin_in_target.0)
            * (self.mapping.scale_x / self.target.scale_x)
            - 0.5;
          let ty = (local.1 + self.centre.1 - self.source_origin_in_target.1)
            * (self.mapping.scale_y / self.target.scale_y)
            - 0.5;
          // Retain the source's associated bilinear filter. MSAA evaluates
          // this once per primitive/pixel, not once per coverage sample.
          let Some(pixel) = sample(texture, tx, ty) else {
            continue;
          };
          let weight = coverage.count_ones() as f32 / pattern.count() as f32;
          let alpha = f32::from(pixel[3]);
          for channel in 0..3 {
            associated[channel] += f32::from(pixel[channel]) * alpha / 255.0 * weight;
          }
          associated[3] += alpha * weight;
        }
        let mut pixel = [0; 4];
        pixel[3] = associated[3].round().clamp(0.0, 255.0) as u8;
        if associated[3] > f32::EPSILON {
          for channel in 0..3 {
            pixel[channel] = (associated[channel] * 255.0 / associated[3])
              .round()
              .clamp(0.0, 255.0) as u8;
          }
        }
        output.put_pixel(x, y, Rgba(pixel));
      }
    }
    Some(output)
  }
}

/// Projection of an authored effect rectangle (ECMA-376 §20.1.5.2).
/// Keep the projected bounds even when the camera sees the back of the plane.
pub(crate) struct ProjectedBackdrop {
  source: Rect,
  /// Maps the source unit square to homogeneous page coordinates.
  matrix: [[f32; 3]; 3],
  pub(crate) bounds: kurbo::Rect,
  pub(crate) visible: bool,
}

impl ProjectedBackdrop {
  /// A front-parallel effect can be authored in page or shape coordinates.
  pub(crate) fn in_page(source: Rect, transform: kurbo::Affine) -> Self {
    let rect = kurbo::Rect::from_origin_size(
      (f64::from(source.origin.x.0), f64::from(source.origin.y.0)),
      (
        f64::from(source.size.width.0),
        f64::from(source.size.height.0),
      ),
    );
    let [xx, yx, xy, yy, dx, dy] = (transform
      * kurbo::Affine::translate(rect.origin().to_vec2())
      * kurbo::Affine::scale_non_uniform(rect.width(), rect.height()))
    .as_coeffs()
    .map(|v| v as f32);
    Self {
      source,
      matrix: [[xx, xy, dx], [yx, yy, dy], [0.0, 0.0, 1.0]],
      bounds: transform.transform_rect_bbox(rect),
      visible: true,
    }
  }

  pub(crate) fn new(
    backdrop: Option<&a::Backdrop>,
    camera: Static3dProjection,
    frame: Rect,
    source: Rect,
  ) -> Option<Self> {
    let cross = |a: [f32; 3], b: [f32; 3]| {
      [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
      ]
    };
    let (mut anchor, mut normal, mut up) =
      backdrop.map_or(([0., 0., 0.], [0., 0., 1.], [0., 1., 0.]), |backdrop| {
        let a = &backdrop.anchor;
        let n = &backdrop.normal;
        let v = &backdrop.up_vector;
        (
          [a.x, a.y, a.z].map(|c| c.to_emu() as f32 / EMUS_PER_POINT),
          [n.dx, n.dy, n.dz].map(|c| c.to_emu() as f32),
          [v.dx, v.dy, v.dz].map(|c| c.to_emu() as f32),
        )
      });
    normalize3(&mut normal);
    normalize3(&mut up);
    let mut u = cross(up, normal);
    if dot3(u, u) <= f32::EPSILON {
      return None;
    }
    normalize3(&mut u);
    let v = cross(normal, u);
    let (width, height) = (frame.size.width.0, frame.size.height.0);
    let (cx, cy) = (width * 0.5, height * 0.5);
    anchor[0] -= cx;
    anchor[1] -= cy;
    let origin = (
      source.origin.x.0 - frame.origin.x.0,
      source.origin.y.0 - frame.origin.y.0,
    );
    let corner = |x: f32, y: f32| {
      let model = std::array::from_fn::<_, 3, _>(|i| anchor[i] + u[i] * x + v[i] * y);
      let m = plane_homography(camera, model[2], width, height, 1.0);
      let mut point = m.map(|r| r[0] * model[0] + r[1] * model[1] + r[2]);
      point[0] += (frame.origin.x.0 + cx) * point[2];
      point[1] += (frame.origin.y.0 + cy) * point[2];
      point
    };
    let o = corner(origin.0, origin.1);
    let x = corner(origin.0 + source.size.width.0, origin.1);
    let y = corner(origin.0, origin.1 + source.size.height.0);
    let matrix: [[f32; 3]; 3] = std::array::from_fn(|i| [x[i] - o[i], y[i] - o[i], o[i]]);
    let mut bounds = None;
    for (u, v) in [(0., 0.), (1., 0.), (1., 1.), (0., 1.)] {
      if matrix[2][0] * u + matrix[2][1] * v + matrix[2][2] <= f32::EPSILON {
        return None;
      }
      let (px, py) = map_homogeneous(matrix, u, v);
      if !px.is_finite() || !py.is_finite() {
        return None;
      }
      let point = kurbo::Point::new(f64::from(px), f64::from(py));
      bounds = Some(
        bounds.map_or(kurbo::Rect::from_points(point, point), |r: kurbo::Rect| {
          r.union_pt(point)
        }),
      );
    }
    Some(Self {
      source,
      matrix,
      bounds: bounds?,
      visible: surface_faces_camera(camera, normal, anchor, width, height, 1.0),
    })
  }

  pub(crate) fn texture_plan(
    &self,
    target: PageToRasterMapping,
    density: f32,
  ) -> Option<BackdropTexturePlan> {
    let mut matrix = self.matrix;
    let denominator = matrix[2];
    for (row, scale, offset) in [
      (0, target.scale_x, target.translate_x),
      (1, target.scale_y, target.translate_y),
    ] {
      for (value, w) in matrix[row].iter_mut().zip(denominator) {
        *value = *value * scale + offset * w;
      }
    }
    let corners =
      [(0., 0.), (1., 0.), (1., 1.), (0., 1.)].map(|(u, v)| map_homogeneous(matrix, u, v));
    // The inverse returns source coordinates measured in target pixels.
    // Use the same per-axis densities when allocating and sampling the effect
    // texture. A shadow on an anisotropic viewport otherwise moves in Y.
    for row in &mut matrix {
      row[0] /= self.source.size.width.0 * target.scale_x;
      row[1] /= self.source.size.height.0 * target.scale_y;
    }
    BackdropTexturePlan::from_corners(
      self.source,
      target,
      inverse_3x3(matrix)?,
      (0., 0.),
      (0., 0.),
      corners,
      density,
    )
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn plan(origin: (f32, f32), allocation: f32) -> BackdropTexturePlan {
    let scene = a::Scene3DType {
      camera: Box::new(a::Camera {
        preset: a::PresetCameraValues::OrthographicFront,
        ..Default::default()
      }),
      ..Default::default()
    };
    BackdropTexturePlan::new(
      crate::model::common_rect(origin.0, origin.1, 32.0, 16.0),
      PageToRasterMapping {
        width_px: 100,
        height_px: 100,
        scale_x: 2.0,
        scale_y: 2.0,
        translate_x: -origin.0 * 2.0,
        translate_y: -origin.1 * 2.0,
        text_hinting: None,
      },
      Static3dSurface {
        left_px: 0.0,
        top_px: 0.0,
        width_px: 64.0,
        height_px: 32.0,
      },
      camera_projection(&scene, 0.0),
      0.0,
      allocation,
    )
    .unwrap()
  }

  #[test]
  fn authored_backdrop_projects_its_local_anchor_and_culls_only_its_paint() {
    use ooxmlsdk::simple_type::CoordinateValue::Emu;
    let frame = crate::model::common_rect(8.0, 12.0, 32.0, 16.0);
    let source = crate::model::common_rect(6.0, 11.0, 36.0, 18.0);
    let scene = a::Scene3DType {
      camera: Box::new(a::Camera {
        preset: a::PresetCameraValues::OrthographicFront,
        ..Default::default()
      }),
      ..Default::default()
    };
    let camera = camera_projection(&scene, 0.0);
    let mut backdrop = a::Backdrop {
      anchor: a::Anchor {
        x: Emu(60 * 12700),
        y: Emu(20 * 12700),
        ..Default::default()
      },
      normal: a::Normal {
        dz: Emu(-10),
        ..Default::default()
      },
      up_vector: a::UpVector {
        dy: Emu(7),
        ..Default::default()
      },
      ..Default::default()
    };
    let back = ProjectedBackdrop::new(Some(&backdrop), camera, frame, source).unwrap();
    assert!(!back.visible);
    assert_eq!(back.bounds, kurbo::Rect::new(34.0, 31.0, 70.0, 49.0));
    backdrop.normal.dz = Emu(3);
    let front = ProjectedBackdrop::new(Some(&backdrop), camera, frame, source).unwrap();
    assert!(front.visible);
    assert_eq!(front.bounds, kurbo::Rect::new(66.0, 31.0, 102.0, 49.0));
    let target = PageToRasterMapping {
      width_px: 128,
      height_px: 120,
      scale_x: 1.,
      scale_y: 2.,
      translate_x: 0.,
      translate_y: 0.,
      text_hinting: None,
    };
    let plan = front.texture_plan(target, 1.0).unwrap();
    assert_eq!((plan.mapping.width_px, plan.mapping.height_px), (32, 16));
    let tex = RgbaImage::from_fn(32, 16, |x, y| Rgba([x as u8, y as u8, 30, 255]));
    let pixels = plan.project(&tex).unwrap();
    assert_eq!(pixels.get_pixel(74, 72).0, [7, 4, 30, 255]);
    assert_eq!(pixels.get_pixel(74, 94).0, [7, 14, 30, 255]);
    assert_eq!(pixels.get_pixel(64, 72).0, [0; 4]);
    assert_eq!(pixels.get_pixel(74, 60).0, [0; 4]);
    backdrop.up_vector = a::UpVector {
      dz: Emu(-1),
      ..Default::default()
    };
    assert!(ProjectedBackdrop::new(Some(&backdrop), camera, frame, source).is_none());
  }

  #[test]
  fn backdrop_texture_mapping_depends_on_source_not_page_translation() {
    let a = plan((0.0, 0.0), 2.0);
    let b = plan((75.0, 120.0), 2.0);
    assert_eq!((a.mapping.width_px, a.mapping.height_px), (64, 32));
    assert_eq!(a.projected_corners, b.projected_corners);
    let texture = RgbaImage::from_fn(64, 32, |x, y| image::Rgba([x as u8, y as u8, 90, 255]));
    let output = a.project(&texture).unwrap();
    assert_eq!(output, b.project(&texture).unwrap());
    assert_eq!(
      image::imageops::crop_imm(&output, 0, 0, 64, 32).to_image(),
      texture
    );
    assert_eq!(output.get_pixel(64, 32).0, [0; 4]);
    assert!(a.project(&RgbaImage::new(63, 32)).is_none());
  }

  #[test]
  fn backdrop_working_padding_keeps_exact_final_lattice() {
    let plan = plan((75.0, 120.0), 2.0);
    let (working, x, y) = plan
      .working_mapping(crate::model::common_rect(71.25, 110.25, 40.0, 30.0))
      .unwrap();
    assert_eq!((x, y), (8, 20));
    assert_eq!(working.scale_x, plan.mapping.scale_x);
    assert_eq!(working.scale_y, plan.mapping.scale_y);
    for (px, py) in [(75.0, 120.0), (79.375, 125.625), (107.0, 136.0)] {
      assert_eq!(
        px * working.scale_x + working.translate_x - x as f32,
        px * plan.mapping.scale_x + plan.mapping.translate_x
      );
      assert_eq!(
        py * working.scale_y + working.translate_y - y as f32,
        py * plan.mapping.scale_y + plan.mapping.translate_y
      );
    }
    assert!(x + plan.mapping.width_px <= working.width_px);
    assert!(y + plan.mapping.height_px <= working.height_px);
  }

  #[test]
  fn backdrop_allocation_changes_texture_not_camera_output() {
    let low = plan((75.0, 120.0), 1.0);
    let high = plan((75.0, 120.0), 4.0);
    assert_eq!((low.mapping.width_px, low.mapping.height_px), (32, 16));
    assert_eq!((high.mapping.width_px, high.mapping.height_px), (128, 64));
    assert_eq!(low.projected_corners, high.projected_corners);
    assert_eq!(low.inverse, high.inverse);
    assert_eq!(low.target.width_px, high.target.width_px);
    assert_eq!(low.target.height_px, high.target.height_px);
  }

  #[test]
  fn backdrop_final_grid_samples_source_once_and_ignores_working_extent() {
    let plan = plan((75.0, 120.0), 2.0);
    let texture = RgbaImage::from_fn(64, 32, |x, y| {
      Rgba([if x % 2 == 0 { 0 } else { 240 }, y as u8, 90, 255])
    });
    for (width, height, left, top) in [
      (32, 16, 0.25, 0.5),
      (21, 13, 1.125, 2.25),
      (40, 20, -3.0, -2.0),
    ] {
      let grid = Static3dTextFinalGrid::new(width, height, left, top, 60.0, 28.0).unwrap();
      let actual = plan.project_on_grid(&texture, grid).unwrap();
      let resized_target = BackdropTexturePlan {
        target: PageToRasterMapping {
          width_px: 700,
          height_px: 430,
          ..plan.target
        },
        ..plan
      };
      assert_eq!(
        actual,
        resized_target.project_on_grid(&texture, grid).unwrap()
      );
      // Away from all primitive boundaries, a pixel is shaded at its centre
      // once. A high-frequency texture distinguishes this from averaging
      // eight separate UV fetches or filtering a projected intermediate.
      let x = width / 4;
      let y = height / 2;
      let sx = left + (x as f32 + 0.5) * 60.0 / width as f32 - 0.5;
      let sy = top + (y as f32 + 0.5) * 28.0 / height as f32 - 0.5;
      assert_eq!(
        *actual.get_pixel(x, y),
        sample_bilinear(&texture, sx, sy).unwrap()
      );
    }
    assert!(
      plan
        .project_on_grid(
          &RgbaImage::new(63, 32),
          Static3dTextFinalGrid::new(32, 16, 0.0, 0.0, 64.0, 32.0).unwrap()
        )
        .is_none()
    );
  }

  #[test]
  fn backdrop_final_grid_shared_diagonal_has_one_owner_per_sample() {
    let plan = plan((0.0, 0.0), 2.0);
    let texture = RgbaImage::from_pixel(64, 32, Rgba([90, 120, 180, 128]));
    // Keep the output inside the texture support so this tests the shared
    // triangle boundary independently of the finite texture's outer edge.
    let grid = Static3dTextFinalGrid::new(31, 15, 1.0, 1.0, 62.0, 30.0).unwrap();
    let output = plan.project_on_grid(&texture, grid).unwrap();
    assert!(output.pixels().all(|p| p.0 == [90, 120, 180, 128]));
  }
}
