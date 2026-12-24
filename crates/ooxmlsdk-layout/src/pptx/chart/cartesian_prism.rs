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
    // Excel adds the white vertex highlight after sampling the
    // texture. Each corner sees a different direction to the eye.
    let highlights = if matches!(self.specular, ChartSpecular::Flat(_))
      && let Some(eye) = self.projection.perspective_eye()
    {
      vertices.map(|point| {
        let (_, light) = office_chart_lighting(normal, ChartSpecular::at_vertex(eye, point));
        f64::from((light * 255.0) as u8)
      })
    } else {
      [0.0; 4]
    };
    self.material_face(
      vertices,
      uv,
      material,
      word_parallel_box_diffuse(normal),
      highlights,
    );
  }

  pub(super) fn material_face(
    &mut self,
    vertices: [Vertex; 4],
    uv: [[f64; 2]; 4],
    material: usize,
    diffuse: f32,
    highlights: [f64; 4],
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
        tri.map(|i| highlights[i]),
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
      if self.projection.camera_distance.is_some() {
        for tri in word_parallel_lines::perspective_edge(a, b, radius) {
          self.triangle(tri, [pen; 3]);
        }
      } else {
        self.stroke(&[a, b], pen, radius);
      }
    }
  }

  pub(super) fn pen_path<const N: usize>(
    &mut self,
    points: [(f32, f32, f32); N],
    color: RgbColor,
    width: f32,
    device: f32,
  ) {
    let p = self.projection;
    let path = points.map(|(x, y, z)| p.model_point(x, y, z));
    let (pen, radius) = self.edge_pen(p.unlit_pen_color(color), width, device);
    self.stroke(&path, pen, radius);
  }

  // Both slabs extend through the side wall on the receding side.
  fn parallel_span(&self) -> [f32; 2] {
    let p = self.projection;
    let gap = 2.0 * p.parallel_plane_guard();
    let x = p.model_width * 0.5;
    if p.depth_vector().0 >= 0.0 {
      [-x - gap, x]
    } else {
      [-x, x + gap]
    }
  }

  // An opaque floor masks the rear half of the edge tubes. Its paint and
  // contact shadow already live in the underlying path, so only store depth.
  fn floor_depth(&mut self) {
    let p = self.projection;
    let gap = 2.0 * p.parallel_plane_guard();
    let y = p.model_height * 0.5;
    let z = p.model_depth * 0.5;
    let [left, right] = self.parallel_span();
    let plane = [
      [left, y, -z],
      [right, y, -z],
      [right, y, z + gap],
      [left, y, z + gap],
    ]
    .map(|v| self.point(v));
    for tri in [[0, 1, 2], [2, 3, 0]] {
      self.scene.projected_triangle(
        tri.map(|k| plane[k].0),
        tri.map(|k| plane[k].1),
        [RgbColor::default(); 3],
        0,
      );
    }
  }

  pub(super) fn parallel_grid(&mut self, y: f32, color: RgbColor, projected_width: f32) {
    let p = self.projection;
    let path = word_parallel_lines::grid_path(p, y, false).map(|[x, y, z]| {
      [
        x - p.model_width * 0.5,
        y - p.model_height * 0.5,
        p.model_depth * 0.5 - z,
      ]
    });
    self.stroke(&path, color, projected_width / (2.0 * p.scale));
  }

  pub(super) fn back_rims(&mut self, stroke: &crate::common::Stroke<'_>, device: f32) {
    let p = self.projection;
    let (color, radius) = self.edge_pen(chart_common_color(stroke.color), stroke.width.0, device);
    let gap = 2.0 * p.parallel_plane_guard();
    let y = p.model_height * 0.5;
    let [left, right] = self.parallel_span();
    for z in [p.model_depth * 0.5, p.model_depth * 0.5 + gap] {
      let path = [
        [left, -y, z],
        [left, y, z],
        [right, y, z],
        [right, -y, z],
        [left, -y, z],
      ];
      for edge in path.windows(2) {
        // At equal depth the lower wall seam covers the bottom grid.
        // The upper grid covers the rim. Keep this tie break subpixel.
        let tie = if edge[0][1] == y && edge[1][1] == y {
          f32::EPSILON * p.model_width
        } else {
          0.0
        };
        self.tube(edge, (color, radius), None, tie);
      }
    }
  }

  // Outline both faces of the floor slab. Edges along the category
  // direction use a depth-facing pen vertex. The returning edges share
  // the vertical pen orientation of the value grid.
  pub(super) fn floor_rims(&mut self, plot: PlotRect, color: RgbColor, width: f32, device: f32) {
    let p = self.projection;
    let (pen, radius) = self.edge_pen(color, width, device);
    let bottom = plot.top + plot.height;
    let right = plot.left + plot.width;
    let corners = [
      (plot.left, 0.),
      (plot.left, 1.),
      (right, 1.),
      (right, 0.),
      (plot.left, 0.),
    ];
    let gap = profiles::WORD_PERSPECTIVE_MODEL_GUARD_RATIO * p.model_width;
    let (side, back) = p.perspective_wall_edges().unwrap_or_else(|| {
      (
        if p.depth_vector().0 >= 0. {
          plot.left
        } else {
          right
        },
        1.,
      )
    });
    for offset in [0., gap] {
      let path = corners.map(|(x, z)| {
        let [mx, my, mz] = p.model_point(x, bottom, z);
        [
          if x == side { mx + gap.copysign(mx) } else { mx },
          my + offset,
          if z == back { mz + gap.copysign(mz) } else { mz },
        ]
      });
      for edge in path.windows(2) {
        let normal = (edge[0][2] == edge[1][2]).then_some([0., 0., 1.]);
        self.tube(edge, (pen, radius), normal, 0.0);
      }
    }
  }

  pub(super) fn axis(
    &mut self,
    edge: [(f32, f32, f32); 2],
    pen: &crate::common::Stroke<'_>,
    device: f32,
  ) {
    let p = self.projection;
    let [a, b] = edge.map(|(x, y, z)| p.model_point(x, y, z));
    let color = chart_common_color(pen.color);
    if p.right_angle_axes {
      self.tube(
        &[a, b],
        self.edge_pen(color, pen.width.0, device),
        None,
        p.parallel_plane_guard(),
      );
    } else {
      self.edge(
        a,
        b,
        Some(self.edge_pen(p.unlit_pen_color(color), pen.width.0, device)),
      );
    }
  }

  pub(super) fn edge_pen(&self, color: RgbColor, width: f32, scale: f32) -> (RgbColor, f32) {
    let p = self.projection;
    if p.camera_distance.is_some() {
      // Perspective prisms use a one-point minimum in chart space.
      // Front and rear edges preserve RGB without grid material quantization.
      (
        color,
        width.max(scale) * p.model_width / (2.0 * p.input.width),
      )
    } else {
      (
        p.unlit_pen_color(color),
        p.pen_width(width, scale) / (2.0 * p.scale),
      )
    }
  }

  pub(super) fn stroke(&mut self, path: &[Vertex], pen: RgbColor, radius: f32) {
    self.tube(path, (pen, radius), None, 0.0);
  }

  fn tube(
    &mut self,
    path: &[Vertex],
    (color, radius): (RgbColor, f32),
    normal: Option<Vertex>,
    depth_bias: f32,
  ) {
    for tri in word_parallel_lines::tube_with_normal(path, radius, normal) {
      let points = tri.map(|v| self.point(v));
      self.scene.projected_triangle(
        points.map(|p| p.0),
        points.map(|p| p.1 + f64::from(depth_bias)),
        [color; 3],
        255,
      );
    }
  }

  // PowerPoint extrudes the top and bottom outlines along the value
  // axis. The hexagons face depth on the horizontal and vertical edges
  // and face across the plot on the returns. Markers and axes share
  // one guard of depth priority over the floor without moving in XY.
  fn column_outline(&mut self, a: Vertex, b: Vertex, pen: (RgbColor, f32)) {
    let bias = self.projection.parallel_plane_guard();
    for (bit, normal) in [
      (1, [0.0, 0.0, 1.0]),
      (2, [0.0, 0.0, 1.0]),
      (4, [1.0, 0.0, 0.0]),
    ] {
      for i in 0..8 {
        if i & bit == 0 {
          let edge = [box_vertex(a, b, i), box_vertex(a, b, i | bit)];
          self.tube(&edge, pen, Some(normal), bias);
        }
      }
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

  fn run_face(
    &mut self,
    vertices: [Vertex; 4],
    normals: [Vertex; 2],
    color: RgbColor,
    eye: Option<Vertex>,
  ) {
    let Some(eye) = eye else {
      self.face(vertices, normals.map(|n| self.surface_color(color, n)));
      return;
    };
    // Excel computes the eight-bit highlight at the original vertices.
    let [a, b, c, d] = vertices;
    let [start, end] = normals;
    let shade =
      |point, normal| office_chart_lit_color(color, normal, ChartSpecular::at_vertex(eye, point));
    let (ca, cb, cc, cd) = (
      shade(a, start),
      shade(b, end),
      shade(c, end),
      shade(d, start),
    );
    self.triangle([a, b, c], [ca, cb, cc]);
    self.triangle([a, c, d], [ca, cc, cd]);
  }

  pub(super) fn run(
    &mut self,
    run: &[[(f32, f32); 2]],
    depths: [f32; 2],
    fill: Option<RgbColor>,
    stroke: Option<(RgbColor, f32)>,
    eye: Option<Vertex>,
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
          self.run_face(*section, [normal; 2], color, eye);
        }
      }
      let Some(next) = sections.get(i + 1) else {
        break;
      };
      for edge in 0..4 {
        let j = (edge + 1) % 4;
        self.edge(section[edge], next[edge], stroke);
        if let Some(color) = fill {
          let normals = if edge == 0 || edge == 2 {
            // Both broad faces retain the same material when yaw crosses 90°.
            [[0.0, 0.0, 1.0]; 2]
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
            [before, after].map(|adjacent| slope_vertex_normal(face, adjacent))
          };
          self.run_face(
            [section[edge], next[edge], next[j], section[j]],
            normals,
            color,
            eye,
          );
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
) -> Option<(PrismMesh, Option<word_pie_scene::Scene>)> {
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
  let parallel_columns =
    style.layout_profile == ChartLayoutProfile::PowerPoint && p.right_angle_axes;
  if parallel_columns && opaque_parallel_floor(style, p) {
    foreground.floor_depth();
  }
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
          Some(mesh.edge_pen(color, width, style.stroke_scale))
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
      let pen = if parallel_columns && let Some(pen) = pen {
        mesh.column_outline(
          p.model_point(left, top, front),
          p.model_point(right, bottom, back),
          pen,
        );
        None
      } else {
        pen
      };
      let section = |x| [(x, top), (x, bottom)];
      mesh.run(
        &[section(left), section(right)],
        [front, back],
        fill,
        pen,
        None,
      );
    }
  }
  Some((foreground, floor.map(|mesh| mesh.scene)))
}
