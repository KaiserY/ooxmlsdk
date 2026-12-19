//! Depth-tested faces and physical edges of extruded Cartesian series.
use super::*;

type Vertex = [f32; 3];

fn slope_vertex_normal(face: [f32; 2], adjacent: Option<[f32; 2]>) -> Vertex {
  // The 29.9° join is smooth and the 30° join is sharp. At a smooth
  // join the two unnormalized normals contribute in proportion to face area.
  let [x, y] = face;
  let length = x.hypot(y);
  if let Some([u, v]) = adjacent
    && x * u + y * v > (30.0_f32.to_radians().cos() + 4.0 * f32::EPSILON) * length * u.hypot(v)
  {
    let length = (x + u).hypot(y + v);
    return [(x + u) / length, (y + v) / length, 0.0];
  }
  [x / length, y / length, 0.0]
}

pub(super) struct PrismMesh {
  pub(super) scene: word_pie_scene::Scene,
  projection: Chart3DProjection,
  specular: ChartSpecular,
}

impl PrismMesh {
  pub(super) fn new(projection: Chart3DProjection, specular: ChartSpecular) -> Self {
    Self {
      scene: Default::default(),
      projection,
      specular,
    }
  }

  fn surface_color(&self, color: RgbColor, normal: Vertex) -> RgbColor {
    office_chart_lit_color(color, normal, self.specular)
  }

  fn point(&self, vertex: Vertex) -> ([f64; 2], f64) {
    let p = self.projection;
    let (x, y) = p.project_model(vertex);
    let depth = if let Some(distance) = p.camera_distance {
      let rotated = rotate_chart_model_point(p.rotate_x_rad, p.rotate_y_rad, vertex);
      1.0 / f64::from(distance + rotated[2])
    } else {
      // Along an oblique parallel view ray, smaller model Z is nearer.
      -f64::from(vertex[2])
    };
    ([f64::from(x), f64::from(y)], depth)
  }

  fn triangle(&mut self, vertices: [Vertex; 3], colors: [RgbColor; 3]) {
    let points = vertices.map(|v| self.point(v));
    self
      .scene
      .projected_triangle(points.map(|p| p.0), points.map(|p| p.1), colors, 255);
  }

  fn textured_face(
    &mut self,
    vertices: [Vertex; 4],
    uv: [[f64; 2]; 4],
    material: usize,
    normal: Vertex,
  ) {
    self.material_face(vertices, uv, material, word_parallel_box_diffuse(normal));
  }

  pub(super) fn material_face(
    &mut self,
    vertices: [Vertex; 4],
    uv: [[f64; 2]; 4],
    material: usize,
    diffuse: f32,
  ) {
    let points = vertices.map(|v| self.point(v));
    let texture = std::array::from_fn::<_, 4, _>(|i| {
      let w = if self.projection.camera_distance.is_some() {
        points[i].1
      } else {
        1.0
      };
      [uv[i][0] * w, uv[i][1] * w, w]
    });
    for tri in [[0, 1, 2], [0, 2, 3]] {
      self.scene.projected_textured_triangle(
        tri.map(|i| points[i].0),
        tri.map(|i| points[i].1),
        tri.map(|i| texture[i]),
        material,
        diffuse,
      );
    }
  }

  pub(super) fn face(&mut self, corners: [Vertex; 4], colors: [RgbColor; 2]) {
    let [a, b, c, d] = corners;
    let [start, end] = colors;
    self.triangle([a, b, c], [start, end, end]);
    self.triangle([a, c, d], [start, end, start]);
  }

  fn edge(&mut self, a: Vertex, b: Vertex, stroke: Option<(RgbColor, f32)>) {
    if let Some((pen, radius)) = stroke {
      self.stroke(&[a, b], pen, radius);
    }
  }

  pub(super) fn stroke(&mut self, path: &[Vertex], pen: RgbColor, radius: f32) {
    for tri in word_parallel_lines::tube(path, radius) {
      self.triangle(tri, [pen; 3]);
    }
  }

  fn beveled_column(
    &mut self,
    a: Vertex,
    b: Vertex,
    end_is_top: bool,
    radius: f32,
    color: RgbColor,
  ) {
    use crate::common::drawingml_3d::{flatten_cubic_profile_parameters, sample_cubic_profile};

    let (base, cap) = if end_is_top {
      (b[1], a[1])
    } else {
      (a[1], b[1])
    };
    let direction = (cap - base).signum();
    let shoulder = cap - direction * radius;
    // GFX extrudes the rounded footprint from a flat base to the shoulder.
    // Only the value end gets a bevel. That bevel reduces the corner radius
    // along the same quarter-circle used on the four sides of the column.
    let k = 4.0 / 3.0 * (std::f64::consts::PI / 8.0).tan();
    let profile = [[0.0, 0.0], [0.0, k], [1.0 - k, 1.0], [1.0, 1.0]]
      .map(|point| point.map(|v| v * f64::from(radius)));
    let tolerance = self.projection.model_width * (0.01 / 100.0);
    let parameters = flatten_cubic_profile_parameters(profile, tolerance);
    let corners = [
      ([b[0] - radius, a[2] + radius], [0.0, -1.0]),
      ([b[0] - radius, b[2] - radius], [1.0, 0.0]),
      ([a[0] + radius, b[2] - radius], [0.0, 1.0]),
      ([a[0] + radius, a[2] + radius], [-1.0, 0.0]),
    ];
    let boundary: Vec<_> = corners
      .into_iter()
      .flat_map(|(center, [x, z])| {
        parameters.iter().map(move |&parameter| {
          let (point, _) = sample_cubic_profile(profile, f64::from(parameter));
          let (u, v) = (1.0 - point[0] as f32 / radius, point[1] as f32 / radius);
          (center, [x * u - z * v, z * u + x * v])
        })
      })
      .collect();
    let ring = |y: f32, inset: f32, outward: f32, up: f32| {
      boundary
        .iter()
        .map(|&([x, z], [u, v])| {
          let r = radius - inset;
          let length = u.hypot(v);
          (
            [x + r * u, y, z + r * v],
            self.surface_color(
              color,
              [outward * u / length, -direction * up, -outward * v / length],
            ),
          )
        })
        .collect::<Vec<_>>()
    };
    let base_ring = ring(base, 0.0, 1.0, 0.0);
    let mut rings = vec![base_ring];
    rings.extend(parameters.into_iter().map(|t| {
      let ([inset, rise], [dx, dy]) = sample_cubic_profile(profile, f64::from(t));
      let length = dx.hypot(dy);
      ring(
        shoulder + direction * rise as f32,
        inset as f32,
        (dy / length) as f32,
        (dx / length) as f32,
      )
    }));
    for pair in rings.windows(2) {
      for i in 0..boundary.len() {
        let j = (i + 1) % boundary.len();
        let face = [pair[0][i], pair[0][j], pair[1][j], pair[1][i]];
        for tri in [[0, 1, 2], [0, 2, 3]] {
          self.triangle(tri.map(|k| face[k].0), tri.map(|k| face[k].1));
        }
      }
    }
    for (rim, up) in [(&rings[0], direction), (rings.last().unwrap(), -direction)] {
      let paint = self.surface_color(color, [0.0, up, 0.0]);
      let center = [(a[0] + b[0]) * 0.5, rim[0].0[1], (a[2] + b[2]) * 0.5];
      for i in 0..rim.len() {
        self.triangle([center, rim[i].0, rim[(i + 1) % rim.len()].0], [paint; 3]);
      }
    }
  }

  fn patterned_box(
    &mut self,
    bounds: [(f32, f32); 2],
    depths: [f32; 2],
    pattern: crate::common::PatternFill,
  ) -> Option<()> {
    use crate::common::drawingml_3d::material_texture_extent;
    let p = self.projection;
    let [(left, top), (right, bottom)] = bounds;
    let a = p.model_point(left, top, depths[0]);
    let b = p.model_point(right, bottom, depths[1]);
    let [width, height, depth] = std::array::from_fn(|i| (b[i] - a[i]).abs());
    let perimeter = 2.0 * (width + depth);
    if perimeter == 0.0 || height == 0.0 {
      return Some(());
    }
    // The rectangular marker wraps one texture around its four upright faces.
    // The Office height sweep gives 61.44, 122.88 and 245.76 hatch cells
    // across the same mask at successive power-of-two texture allocations.
    let cells = |extent| material_texture_extent(extent).map(|n| f64::from(n) * 0.96);
    let wrap = cells(perimeter * p.scale)?;
    let rows = cells(height * p.scale)?;
    let across = wrap * f64::from(width / perimeter);
    let side = wrap * f64::from(depth / perimeter);
    let u0 = (wrap - across) * 0.5 - 2.0;
    let v0 = -2.0;
    let mat = self.scene.hatch_material(pattern);
    let mut quad = |indices: [usize; 4], u: f64, v: f64, du: f64, dv: f64, normal| {
      let uv = [[u, v], [u + du, v], [u + du, v + dv], [u, v + dv]];
      self.textured_face(indices.map(|i| box_vertex(a, b, i)), uv, mat, normal);
    };
    quad([0, 1, 3, 2], u0, v0, across, rows, [0.0, 0.0, 1.0]);
    quad([1, 5, 7, 3], u0 + across, v0, side, rows, [1.0, 0.0, 0.0]);
    quad(
      [5, 4, 6, 7],
      u0 + across + side,
      v0,
      across,
      rows,
      [0.0, 0.0, 1.0],
    );
    quad([4, 0, 2, 6], u0 - side, v0, side, rows, [-1.0, 0.0, 0.0]);
    quad([4, 5, 1, 0], u0, v0 - side, across, side, [0.0, 1.0, 0.0]);
    quad([2, 3, 7, 6], u0, v0 + rows, across, side, [0.0, -1.0, 0.0]);
    Some(())
  }

  fn painted_box(
    &mut self,
    a: Vertex,
    b: Vertex,
    paint: &crate::common::Fill<'static>,
    flip: [bool; 2],
  ) -> Option<()> {
    use crate::common::Fill;
    let width = f64::from((b[0] - a[0]).abs());
    let height = f64::from((b[1] - a[1]).abs());
    if width == 0.0 {
      return Some(());
    }
    let gradient = match paint {
      Fill::Gradient(g) if g.path.is_none() && g.stops.iter().all(|s| s.color.a == 255) => {
        Some(self.scene.linear_material(
          g,
          [0.0, 0.0, width, if height == 0.0 { width } else { height }],
        ))
      }
      Fill::Solid(_) => None,
      _ => return None,
    };
    let faces = [
      ([5, 4, 6, 7], [0.0, 0.0, -1.0]),
      ([4, 0, 2, 6], [-1.0, 0.0, 0.0]),
      ([1, 5, 7, 3], [1.0, 0.0, 0.0]),
      ([4, 5, 1, 0], [0.0, 1.0, 0.0]),
      ([2, 3, 7, 6], [0.0, -1.0, 0.0]),
      ([0, 1, 3, 2], [0.0, 0.0, 1.0]),
    ];
    for (indices, normal) in faces {
      // A zero-height column retains its top cap. Its vertical gradient
      // samples the middle of the missing extent throughout that cap.
      if height == 0.0 && normal[1] != 1.0 {
        continue;
      }
      let vertices = indices.map(|i| box_vertex(a, b, i));
      if let Some(material) = gradient {
        let uv = indices.map(|i| {
          [
            f64::from((i & 1 != 0) ^ flip[0]),
            if height == 0.0 {
              0.5
            } else {
              f64::from((i & 2 != 0) ^ flip[1])
            },
          ]
        });
        self.textured_face(vertices, uv, material, normal);
      } else if let Fill::Solid(color) = paint {
        let rgb = self.surface_color(chart_common_color(*color), normal);
        let points = vertices.map(|v| self.point(v));
        // Excel culls the rear faces before blending a translucent marker.
        let [a, b, c, _] = points.map(|(point, _)| point);
        if (b[0] - a[0]) * (c[1] - a[1]) <= (b[1] - a[1]) * (c[0] - a[0]) {
          continue;
        }
        for tri in [[0, 1, 2], [0, 2, 3]] {
          self.scene.projected_triangle(
            tri.map(|i| points[i].0),
            tri.map(|i| points[i].1),
            [rgb; 3],
            color.a,
          );
        }
      }
    }
    Some(())
  }

  pub(super) fn run(
    &mut self,
    run: &[[(f32, f32); 2]],
    depths: [f32; 2],
    fill: Option<RgbColor>,
    stroke: Option<(RgbColor, f32)>,
  ) {
    let p = self.projection;
    let sections = run
      .iter()
      .map(|section| {
        let vertex = |i: usize, d: f32| p.model_point(section[i].0, section[i].1, d);
        [
          vertex(0, depths[0]),
          vertex(1, depths[0]),
          vertex(1, depths[1]),
          vertex(0, depths[1]),
        ]
      })
      .collect::<Vec<_>>();
    let sign = if sections[0][0][0] <= sections[sections.len() - 1][0][0] {
      1.0
    } else {
      -1.0
    };
    for (i, section) in sections.iter().enumerate() {
      let end = i == 0 || i + 1 == sections.len();
      self.edge(section[0], section[3], stroke);
      self.edge(section[1], section[2], stroke);
      if end {
        self.edge(section[0], section[1], stroke);
        self.edge(section[3], section[2], stroke);
        if let Some(color) = fill {
          let normal = [if i == 0 { -sign } else { sign }, 0.0, 0.0];
          self.face(*section, [self.surface_color(color, normal); 2]);
        }
      }
      let Some(next) = sections.get(i + 1) else {
        break;
      };
      for edge in 0..4 {
        let j = (edge + 1) % 4;
        self.edge(section[edge], next[edge], stroke);
        if let Some(color) = fill {
          let colors = if edge == 0 || edge == 2 {
            // Both broad faces retain the same material when yaw crosses 90°.
            [self.surface_color(color, [0.0, 0.0, 1.0]); 2]
          } else {
            let side = if edge == 3 { sign } else { -sign };
            let normal = |a: Vertex, b: Vertex| [side * (b[1] - a[1]), side * (b[0] - a[0])];
            let face = normal(section[edge], next[edge]);
            if face[0].hypot(face[1]) <= f32::EPSILON {
              continue;
            }
            let before = i
              .checked_sub(1)
              .map(|j| normal(sections[j][edge], section[edge]));
            let after = sections.get(i + 2).map(|s| normal(next[edge], s[edge]));
            [before, after]
              .map(|adjacent| self.surface_color(color, slope_vertex_normal(face, adjacent)))
          };
          self.face([section[edge], next[edge], next[j], section[j]], colors);
        }
      }
    }
  }
}

/// Solid faces and edge tubes share one depth buffer across adjacent markers.
fn box_vertex(a: Vertex, b: Vertex, index: usize) -> Vertex {
  std::array::from_fn(|axis| {
    if index & (1 << axis) == 0 {
      a[axis]
    } else {
      b[axis]
    }
  })
}

pub(super) fn boxes(
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  geometry: SeriesPlotGeometry<'_>,
  has_base_shadow: bool,
) -> Option<(word_pie_scene::Scene, Option<word_pie_scene::Scene>)> {
  use crate::common::{Fill, ShapeStyleValue};
  let p = geometry.projection_3d?;
  let first = chart.series.first()?;
  let perspective_columns = style.chartsheet
    && !p.right_angle_axes
    && first.kind == ChartSeriesKind::Column
    && first.grouping == ChartSeriesGrouping::Clustered;
  if !(p.right_angle_axes
    || perspective_columns
    || style.worksheet_3d_print.is_some() && first.kind == ChartSeriesKind::Bar)
    || !chart.series.iter().all(|s| {
      s.is_3d
        && matches!(s.kind, ChartSeriesKind::Column | ChartSeriesKind::Bar)
        && s.shape_3d == c::ShapeValues::Box
    })
  {
    return None;
  }
  let plot = geometry.plot;
  let specular = if first.kind == ChartSeriesKind::Bar {
    worksheet_bar_specular(style, p)
  } else {
    ChartSpecular::None
  };
  let mut foreground = PrismMesh::new(p, specular);
  let mut floor = None;
  for (i, series) in chart.series.iter().enumerate() {
    let (front, back) = chart_3d_series_depth_slot(chart, i);
    let slots = SeriesPeerSlot::new(
      chart,
      i,
      chart.category_axis_reversed && geometry.parallel_axes.is_some(),
    );
    let scale = geometry.axis_scales.get(series.axis_set_index)?.y;
    let baseline = geometry.column_axis_crossing.map_or_else(
      || 0.0_f64.clamp(scale.minimum, scale.maximum),
      |crossing| crossing.value(scale),
    );
    for (index, value) in series.values.iter().enumerate() {
      let Some(value) = value else { continue };
      let Some(slot) = slots.at(chart, series.kind, index, geometry.category_count) else {
        continue;
      };
      let (start, end) = if series.grouping == ChartSeriesGrouping::Clustered {
        (baseline, *value)
      } else {
        stacked_value_bounds(chart, i, index, *value)
      };
      let slot_start = (slot.center - slot.width / 2.0) as f32;
      let (left, right, top, bottom) = if series.kind == ChartSeriesKind::Bar {
        let a = value_x(start, scale, plot);
        let b = value_x(end, scale, plot);
        let top = plot.top + slot_start * plot.height;
        (
          a.min(b),
          a.max(b),
          top,
          top + slot.width as f32 * plot.height,
        )
      } else {
        let a = value_y(start, scale, plot.top, plot.height);
        let b = value_y(end, scale, plot.top, plot.height);
        let left = plot.left + slot_start * plot.width;
        (
          left,
          left + slot.width as f32 * plot.width,
          a.min(b),
          a.max(b),
        )
      };
      let mesh = if has_base_shadow
        && series.kind == ChartSeriesKind::Column
        && top == bottom
        && start == scale.minimum
        && !scale.reversed
      {
        floor.get_or_insert_with(|| PrismMesh::new(p, specular))
      } else {
        &mut foreground
      };
      let fill = match chart_series_fill_style(style, i, Some(index)) {
        Some(ShapeStyleValue::NoPaint | ShapeStyleValue::Paint(Fill::None)) => None,
        Some(ShapeStyleValue::Paint(Fill::Solid(color))) if color.a == 255 => {
          Some(chart_common_color(*color))
        }
        Some(ShapeStyleValue::Paint(paint @ (Fill::Gradient(_) | Fill::Solid(_))))
          if series.kind == ChartSeriesKind::Bar || style.worksheet_3d_print.is_some() =>
        {
          mesh.painted_box(
            p.model_point(left, top, front),
            p.model_point(right, bottom, back),
            paint,
            if series.kind == ChartSeriesKind::Bar {
              [(end < start) != scale.reversed, false]
            } else {
              [false, (end < start) != scale.reversed]
            },
          )?;
          None
        }
        None | Some(ShapeStyleValue::Unspecified) => {
          Some(chart_point_color(style, i, index).or_else(|| style.series_colors.get(i).copied())?)
        }
        Some(ShapeStyleValue::Paint(Fill::Pattern(pattern)))
          if pattern.foreground.a == 255 && pattern.background.a == 255 =>
        {
          mesh.patterned_box([(left, top), (right, bottom)], [front, back], *pattern)?;
          None
        }
        _ => return None,
      };
      if perspective_columns
        && let Some(color) = fill
        && let Some(ChartStatic3dSurface::DrawingMl { shape, .. }) =
          resolved_chart_shape_effects(style, i, Some(index), ChartShapeEffectTarget::FilledPolygon)
            .static_3d
      {
        // Excel uses the top bevel's physical height to round the whole
        // marker. The width and preset describe the legend key's profile.
        let [surface, box_front, ..] = crate::common::drawingml_3d::model_depth_planes(shape);
        let a = p.model_point(left, top, front);
        let b = p.model_point(right, bottom, back);
        let half_extent = (0..3)
          .map(|axis| (b[axis] - a[axis]) * 0.5)
          .fold(f32::INFINITY, f32::min);
        let radius = ((surface - box_front) * style.stroke_scale * p.model_width / p.input.width)
          .min(half_extent);
        if radius > f32::EPSILON {
          mesh.beveled_column(a, b, (end >= start) != scale.reversed, radius, color);
          continue;
        }
      }
      let pen = match chart_series_stroke_style(style, i, Some(index)) {
        Some(ShapeStyleValue::Paint(s))
          if s.color.a == 255
            && s.gradient.is_none()
            && s.pattern.is_none()
            && s.resolved_dash().is_none()
            && s
              .compound
              .is_none_or(|c| c == crate::common::StrokeCompound::Single)
            && s
              .alignment
              .is_none_or(|a| a == crate::common::StrokeAlignment::Center) =>
        {
          let width = s.width.0 * style.stroke_scale;
          let color = chart_common_color(s.color);
          Some(if p.camera_distance.is_some() {
            // The perspective pen has a one-point minimum in chart space.
            // Project its physical tube with the marker. Explicit RGB edges
            // retain their unlit color across the front and rear faces.
            (
              color,
              width.max(style.stroke_scale) * p.model_width / (2.0 * p.input.width),
            )
          } else {
            (
              p.unlit_pen_color(color),
              p.pen_width(width, style.stroke_scale) / (2.0 * p.scale),
            )
          })
        }
        Some(ShapeStyleValue::Paint(_)) => return None,
        _ => None,
      };
      let fill = if top == bottom
        && let Some(color) = fill
      {
        let a = p.model_point(left, top, front);
        let b = p.model_point(right, bottom, back);
        mesh.face(
          [4, 5, 1, 0].map(|i| box_vertex(a, b, i)),
          [mesh.surface_color(color, [0.0, 1.0, 0.0]); 2],
        );
        None
      } else {
        fill
      };
      let section = |x| [(x, top), (x, bottom)];
      mesh.run(&[section(left), section(right)], [front, back], fill, pen);
    }
  }
  Some((foreground.scene, floor.map(|mesh| mesh.scene)))
}
