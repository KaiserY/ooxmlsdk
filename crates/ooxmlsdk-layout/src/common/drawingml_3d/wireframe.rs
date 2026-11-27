//! Legacy wireframes retain the solid's indexed edges, not the boundary of
//! its antialiased fill bitmap. Word's observed meshes submit front/back
//! perimeter segments and longitudinal edges as a Direct3D line list.

use image::{Rgba, RgbaImage};

use super::{
  DIRECT3D_STANDARD_8_SAMPLES, PictureTileGrid, Static3dColor, Static3dProjection, Static3dSurface,
  Static3dTextContour, Static3dTextGeometry, TextSurfaceRasterization, blend_over, map_homogeneous,
  plane_homography, snap_direct3d_raster_point, text_surface_edge,
  text_surface_triangle_covers_sample,
};
use crate::model::RgbColor;

pub(super) const BLACK: Static3dColor = Static3dColor {
  color: RgbColor { r: 0, g: 0, b: 0 },
  alpha: 255,
};

#[derive(Clone, Copy)]
pub(super) struct Options {
  pub projection: Static3dProjection,
  pub model_surface: Static3dSurface,
  pub pixels_per_point: f32,
  pub front_z_px: f32,
  pub back_z_px: f32,
  pub color: Static3dColor,
}

#[derive(Clone, Copy)]
pub(super) enum Target<'a> {
  Source,
  PowerPointFixedOutput(Option<&'a PictureTileGrid>),
}

#[derive(Clone, Copy)]
enum LineCoverage {
  Direct3d,
  PowerPointFixedOutput,
}

pub(super) fn composite(
  destination: &mut RgbaImage,
  geometry: &Static3dTextGeometry,
  options: Options,
  target: Target<'_>,
) {
  if let Target::PowerPointFixedOutput(Some(tiles)) = target {
    for ([left, top], target) in tiles.mesh_targets() {
      let mut tile = RgbaImage::new(target.width_px, target.height_px);
      composite_on_grid(
        &mut tile,
        geometry,
        options,
        TextSurfaceRasterization::Final(target),
        LineCoverage::PowerPointFixedOutput,
      );
      image::imageops::replace(destination, &tile, i64::from(left), i64::from(top));
    }
  } else {
    composite_on_grid(
      destination,
      geometry,
      options,
      TextSurfaceRasterization::MultisampleSource,
      match target {
        Target::Source => LineCoverage::Direct3d,
        Target::PowerPointFixedOutput(_) => LineCoverage::PowerPointFixedOutput,
      },
    );
  }
}

fn composite_on_grid(
  destination: &mut RgbaImage,
  geometry: &Static3dTextGeometry,
  options: Options,
  grid: TextSurfaceRasterization,
  line: LineCoverage,
) {
  let (width, height) = destination.dimensions();
  if width == 0 || height == 0 || options.color.alpha == 0 {
    return;
  }
  // One byte holds all eight sample owners. Resolve once after the complete
  // line list so coincident front/back edges and shared endpoints do not
  // repeatedly blend fractional pixel alpha. No depth storage is needed for
  // this constant-color, opaque wire material.
  let mut coverage = vec![0_u8; width as usize * height as usize];
  let surface = options.model_surface;
  let center = (
    surface.left_px + surface.width_px * 0.5,
    surface.top_px + surface.height_px * 0.5,
  );
  let matrices = [options.front_z_px, options.back_z_px].map(|z| {
    plane_homography(
      options.projection,
      z,
      surface.width_px.max(1.0),
      surface.height_px.max(1.0),
      options.pixels_per_point,
    )
  });
  let project = |point: (f32, f32)| {
    matrices.map(|matrix| {
      let point = map_homogeneous(matrix, point.0 - center.0, point.1 - center.1);
      grid.surface_to_raster((point.0 + center.0, point.1 + center.1), (width, height))
    })
  };
  for contour in &geometry.contours {
    // Widening a pen inserts vertices on both sides of a miter. GFX's
    // physical perimeter coalesces these straight runs before extruding them.
    let mut points = contour
      .points
      .iter()
      .copied()
      .enumerate()
      .filter_map(|(index, point)| {
        (!matches!(line, LineCoverage::PowerPointFixedOutput) || !straight_join(contour, index))
          .then_some(point)
      });
    let Some(first) = points.next() else {
      continue;
    };
    let mut previous = project(first);
    for point in points.chain([first]) {
      let current = project(point);
      for (start, end) in [
        (previous[0], current[0]),
        (current[0], current[1]),
        (current[1], previous[1]),
      ] {
        line_coverage(&mut coverage, width, height, start, end, line);
      }
      previous = current;
    }
  }
  for (pixel, mask) in destination.pixels_mut().zip(coverage) {
    if mask == 0 {
      continue;
    }
    let color = options.color;
    let alpha = ((u32::from(color.alpha) * mask.count_ones() + 4) / 8) as u8;
    blend_over(
      pixel,
      Rgba([color.color.r, color.color.g, color.color.b, alpha]),
    );
  }
}

fn straight_join(contour: &Static3dTextContour, index: usize) -> bool {
  let count = contour.points.len();
  let next = (index + 1) % count;
  if contour.incoming_curve_edges[index] || contour.incoming_curve_edges[next] {
    return false;
  }
  let (ax, ay) = contour.points[(index + count - 1) % count];
  let (bx, by) = contour.points[index];
  let (cx, cy) = contour.points[next];
  let incoming = kurbo::Vec2::new(f64::from(bx) - f64::from(ax), f64::from(by) - f64::from(ay));
  let outgoing = kurbo::Vec2::new(f64::from(cx) - f64::from(bx), f64::from(cy) - f64::from(by));
  incoming.cross(outgoing) == 0.0 && incoming.dot(outgoing) > 0.0
}

fn line_coverage(
  coverage: &mut [u8],
  width: u32,
  height: u32,
  start: (f32, f32),
  end: (f32, f32),
  line: LineCoverage,
) {
  let dx = end.0 - start.0;
  let dy = end.1 - start.1;
  let length = dx.hypot(dy);
  if !length.is_finite() || length <= f32::EPSILON {
    return;
  }
  // D3D11.3 §3.4.5: MultisampleEnable=true, AntialiasedLineEnable=false
  // expands a line to a 1.4-device-pixel rectangle, with butt endpoints.
  // Those exact state flags were observed on Word's line-list submissions.
  // Width belongs to the output grid, independently of camera magnification.
  let half_width = match line {
    LineCoverage::Direct3d => 0.7,
    // The fixed-output device rounds the radius to sixteenths of a pixel.
    LineCoverage::PowerPointFixedOutput => 11.0 / 16.0,
  };
  let normal = (-dy * (half_width / length), dx * (half_width / length));
  let corners = [
    (start.0 + normal.0, start.1 + normal.1),
    (start.0 - normal.0, start.1 - normal.1),
    (end.0 - normal.0, end.1 - normal.1),
    (end.0 + normal.0, end.1 + normal.1),
  ]
  .map(snap_direct3d_raster_point);
  let [clip_left, clip_top, clip_right, clip_bottom] = match line {
    LineCoverage::Direct3d => [0.0, 0.0, width as f32, height as f32],
    LineCoverage::PowerPointFixedOutput => {
      // Test pixel centers against the expanded primitive's bounds before
      // evaluating its eight sample positions. The lower edge is inclusive.
      let [a, b, c, d] = corners;
      [
        (a.0.min(b.0).min(c.0).min(d.0) - 0.5).ceil(),
        (a.1.min(b.1).min(c.1).min(d.1) - 0.5).ceil(),
        (a.0.max(b.0).max(c.0).max(d.0) - 0.5).ceil(),
        (a.1.max(b.1).max(c.1).max(d.1) - 0.5).ceil(),
      ]
    }
  };
  for [a, b, c] in [
    [corners[0], corners[1], corners[2]],
    [corners[0], corners[2], corners[3]],
  ] {
    let area = text_surface_edge(a, b, c);
    if area.abs() <= f32::EPSILON {
      continue;
    }
    let left = a.0.min(b.0).min(c.0).floor().max(clip_left).max(0.0) as u32;
    let top = a.1.min(b.1).min(c.1).floor().max(clip_top).max(0.0) as u32;
    let right = a
      .0
      .max(b.0)
      .max(c.0)
      .ceil()
      .min(clip_right)
      .min(width as f32) as u32;
    let bottom = a
      .1
      .max(b.1)
      .max(c.1)
      .ceil()
      .min(clip_bottom)
      .min(height as f32) as u32;
    for y in top..bottom {
      for x in left..right {
        let mask = &mut coverage[y as usize * width as usize + x as usize];
        for (sample, &(sx, sy)) in DIRECT3D_STANDARD_8_SAMPLES.iter().enumerate() {
          if *mask & (1 << sample) == 0
            && text_surface_triangle_covers_sample(a, b, c, (x as f32 + sx, y as f32 + sy), area)
          {
            *mask |= 1 << sample;
          }
        }
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::{LineCoverage, line_coverage};

  #[test]
  fn coincident_and_reversed_lines_resolve_each_sample_once() {
    for (start, end) in [((2.3, 3.8), (26.7, 21.4)), ((3.5, 2.1), (3.5, 27.2))] {
      let mut coverage = vec![0; 32 * 32];
      line_coverage(&mut coverage, 32, 32, start, end, LineCoverage::Direct3d);
      let once = coverage.clone();
      assert!(once.iter().any(|&mask| mask != 0 && mask != 255));
      line_coverage(&mut coverage, 32, 32, end, start, LineCoverage::Direct3d);
      line_coverage(&mut coverage, 32, 32, start, end, LineCoverage::Direct3d);
      assert_eq!(coverage, once);
    }
  }

  #[test]
  fn line_coverage_uses_device_width_and_butt_endpoints() {
    for extent in [8.0, 16.0, 28.0] {
      let mut coverage = vec![0; 32 * 8];
      line_coverage(
        &mut coverage,
        32,
        8,
        (2.0, 3.5),
        (extent, 3.5),
        LineCoverage::Direct3d,
      );
      for y in 0..8 {
        for x in 0..32 {
          let count = coverage[y * 32 + x].count_ones();
          let expected = if x >= 2 && (x as f32) < extent {
            match y {
              2 | 4 => 2,
              3 => 8,
              _ => 0,
            }
          } else {
            0
          };
          assert_eq!(count, expected, "extent={extent}, pixel=({x},{y})");
        }
      }
    }
  }

  #[test]
  fn fixed_output_line_checks_pixel_centers_before_coverage_samples() {
    for (position, expected) in [
      (3.671875, [0, 8, 0]),
      (3.8125, [0, 7, 0]),
      (3.84375, [0, 7, 4]),
    ] {
      let mut coverage = vec![0; 16 * 8];
      line_coverage(
        &mut coverage,
        16,
        8,
        (2.0, position),
        (14.0, position),
        LineCoverage::PowerPointFixedOutput,
      );
      assert_eq!(
        [2, 3, 4].map(|y| coverage[y * 16 + 8].count_ones()),
        expected
      );
    }
  }

  #[test]
  fn collapsed_and_offscreen_lines_do_not_change_coverage() {
    let mut coverage = vec![0; 16 * 16];
    for (start, end) in [
      ((4.5, 4.5), (4.5, 4.5)),
      ((-4.0, -5.0), (-1.0, -2.0)),
      ((20.0, 30.0), (24.0, 25.0)),
    ] {
      line_coverage(&mut coverage, 16, 16, start, end, LineCoverage::Direct3d);
    }
    assert!(coverage.iter().all(|&mask| mask == 0));
  }
}
