//! Native Office grid pens are three-dimensional hexagonal tubes, including
//! rounded caps and bends. Projecting a uniform two-dimensional pen loses
//! their physical cross section. Native VF7 buffers corroborate this mesh.

use super::*;

type Vertex = [f32; 3];
type Triangle = [Vertex; 3];
type Section = [Vertex; 6];

fn dot(a: Vertex, b: Vertex) -> f32 {
  a.into_iter().zip(b).map(|(a, b)| a * b).sum()
}

fn cross(a: Vertex, b: Vertex) -> Vertex {
  [
    a[1] * b[2] - a[2] * b[1],
    a[2] * b[0] - a[0] * b[2],
    a[0] * b[1] - a[1] * b[0],
  ]
}

fn rotate(v: Vertex, axis: Vertex, cosine: f32, sine: f32) -> Vertex {
  let c = cross(axis, v);
  let d = dot(axis, v) * (1.0 - cosine);
  std::array::from_fn(|i| v[i] * cosine + c[i] * sine + axis[i] * d)
}

fn join_triangles(triangles: &mut Vec<Triangle>, start: Section, end: Section) {
  for i in 0..6 {
    let j = (i + 1) % 6;
    triangles.extend([[start[i], end[i], start[j]], [start[j], end[i], end[j]]]);
  }
}

pub(super) fn tube(path: &[Vertex], radius: f32) -> Vec<Triangle> {
  tube_with_normal(path, radius, None)
}

/// The front and rear area outlines keep a hexagon vertex in their
/// own plane. A vertical end and a steep segment share that orientation.
pub(super) fn perspective_edge(a: Vertex, b: Vertex, radius: f32) -> Vec<Triangle> {
  let normal = (a[2] == b[2]).then_some([b[1] - a[1], a[0] - b[0], 0.0]);
  tube_with_normal(&[a, b], radius, normal)
}

pub(super) fn tube_with_normal(
  path: &[Vertex],
  radius: f32,
  initial: Option<Vertex>,
) -> Vec<Triangle> {
  let path = path.iter().copied().fold(Vec::new(), |mut points, point| {
    if points.last() != Some(&point) {
      points.push(point);
    }
    points
  });
  if path.len() < 2 {
    return Vec::new();
  }
  let directions = path
    .windows(2)
    .map(|p| {
      let d = std::array::from_fn(|i| p[1][i] - p[0][i]);
      let length = dot(d, d).sqrt();
      d.map(|v| v / length)
    })
    .collect::<Vec<_>>();
  // These paths follow the three physical chart axes. Preserve the native
  // initial frame and transport it through each bend; restarting a frame
  // on every edge changes the projected hexagon.
  let normal = initial.unwrap_or(if directions[0][1].abs() > 0.5 {
    [0.0, 0.0, 1.0]
  } else {
    [0.0, 1.0, 0.0]
  });
  // A sloped area ridge also needs its ring perpendicular to the segment.
  let binormal = cross(directions[0], normal);
  let length = dot(binormal, binormal).sqrt();
  let binormal = binormal.map(|v| v / length);
  let normal = cross(binormal, directions[0]);
  let sine60 = 3.0_f32.sqrt() * 0.5;
  let rays = [
    (1.0, 0.0),
    (0.5, sine60),
    (-0.5, sine60),
    (-1.0, 0.0),
    (-0.5, -sine60),
    (0.5, -sine60),
  ];
  let mut offsets: Section =
    rays.map(|(c, s)| std::array::from_fn(|i| radius * (normal[i] * c + binormal[i] * s)));
  let first: Section = offsets.map(|o| std::array::from_fn(|i| path[0][i] + o[i]));
  let mut current = first;
  let mut triangles = Vec::new();
  for index in 1..path.len() {
    let incoming: Section = offsets.map(|o| std::array::from_fn(|i| path[index][i] + o[i]));
    join_triangles(&mut triangles, current, incoming);
    if index == path.len() - 1 {
      current = incoming;
      break;
    }
    let incoming_direction = directions[index - 1];
    let outgoing_direction = directions[index];
    let axis = cross(incoming_direction, outgoing_direction);
    let sine = dot(axis, axis).sqrt();
    let cosine = dot(incoming_direction, outgoing_direction);
    if sine == 0.0 {
      current = incoming;
      continue;
    }
    let axis = axis.map(|v| v / sine);
    let next = offsets.map(|o| rotate(o, axis, cosine, sine));
    let outgoing: Section = next.map(|o| std::array::from_fn(|i| path[index][i] + o[i]));
    let half_cosine = ((1.0 + cosine) * 0.5).sqrt();
    let half_sine = sine / (2.0 * half_cosine);
    let middle: Section = offsets.map(|o| {
      let rotated = rotate(o, axis, half_cosine, half_sine);
      std::array::from_fn(|i| path[index][i] + rotated[i])
    });
    let outside = offsets.map(|o| dot(o, outgoing_direction) <= 0.0);
    for i in 0..6 {
      let j = (i + 1) % 6;
      match (outside[i], outside[j]) {
        (true, true) => triangles.extend([
          [incoming[i], middle[i], incoming[j]],
          [incoming[j], middle[i], middle[j]],
          [middle[i], outgoing[i], middle[j]],
          [middle[j], outgoing[i], outgoing[j]],
        ]),
        (true, false) => triangles.extend([
          [incoming[i], middle[i], incoming[j]],
          [middle[i], outgoing[i], incoming[j]],
        ]),
        (false, true) => triangles.extend([
          [incoming[j], middle[j], incoming[i]],
          [middle[j], outgoing[j], incoming[i]],
        ]),
        (false, false) => {}
      }
    }
    offsets = next;
    current = outgoing;
  }
  for (center, direction, base, sign) in [
    (path[0], directions[0], first, -1.0),
    (
      path[path.len() - 1],
      directions[directions.len() - 1],
      current,
      1.0,
    ),
  ] {
    let middle: Section = base.map(|p| {
      std::array::from_fn(|i| {
        center[i]
          + (p[i] - center[i] + sign * direction[i] * radius) * std::f32::consts::FRAC_1_SQRT_2
      })
    });
    let pole = std::array::from_fn(|i| center[i] + sign * direction[i] * radius);
    for i in 0..6 {
      let j = (i + 1) % 6;
      if sign < 0.0 {
        triangles.extend([
          [base[i], base[j], middle[j]],
          [middle[j], middle[i], base[i]],
        ]);
      } else {
        triangles.extend([
          [base[i], middle[i], base[j]],
          [base[j], middle[i], middle[j]],
        ]);
      }
      triangles.push([middle[i], pole, middle[j]]);
    }
  }
  triangles
}

fn lower(
  items: &mut Vec<PageItem>,
  projection: Chart3DProjection,
  path: &[Vertex],
  width: f32,
  minimum: f32,
  color: crate::common::Color,
  occlude_with_floor: bool,
) {
  let radius = if projection.camera_distance.is_some() && !projection.right_angle_axes {
    // The perspective camera scales a model-space pen separately at
    // every vertex. A screen-space ribbon loses its hexagonal section.
    width.max(minimum) * projection.model_width / projection.input.width * 0.5
  } else {
    projection.pen_width(width, minimum) / projection.scale * 0.5
  };
  let material = projection.unlit_pen_color(RgbColor {
    r: color.r,
    g: color.g,
    b: color.b,
  });
  let mut paint = |face: &[Vertex]| {
    // A triangle gains at most one vertex per floor clipping plane.
    let mut projected = [(0.0, 0.0); 8];
    for (out, p) in projected.iter_mut().zip(face) {
      *out = projection.project_model([
        p[0] - projection.model_width * 0.5,
        p[1] - projection.model_height * 0.5,
        projection.model_depth * 0.5 - p[2],
      ]);
    }
    // Native indexed triangles own independent coverage. PathItem uses
    // even-odd fill, so combining both sides of a closed tube would cancel
    // its interior. The scene resolves these opaque faces together on the
    // same MSAA samples, without independently antialiasing their seams.
    push_chart_polygon(items, &projected[..face.len()], material, None);
  };
  for triangle in tube(path, radius) {
    if occlude_with_floor {
      paint_with_floor_occlusion(triangle, projection, &mut paint);
    } else {
      paint(&triangle);
    }
  }
}

fn paint_with_floor_occlusion(
  triangle: Triangle,
  projection: Chart3DProjection,
  paint: &mut impl FnMut(&[Vertex]),
) {
  let elevation = projection.rotate_x_rad.sin();
  let rotation = projection.rotate_y_rad.sin();
  let floor = projection.model_height;
  if elevation <= 0.0 || triangle.iter().all(|point| point[1] <= floor) {
    paint(&triangle);
    return;
  }
  // The native renderer depth-tests the tube against the floor. A point
  // below it is hidden only when its view ray intersects the floor rectangle
  // on the way to the camera. Express those five half-planes in model space.
  let distances = |[x, y, z]: Vertex| {
    let below = y - floor;
    let intersection_x = x * elevation + below * rotation;
    let intersection_z = z * elevation + below;
    [
      below,
      intersection_x,
      projection.model_width * elevation - intersection_x,
      intersection_z,
      projection.model_depth * elevation - intersection_z,
    ]
  };
  let mut inside = triangle.to_vec();
  for plane in 0..5 {
    let mut clipped = Vec::new();
    let mut outside = Vec::new();
    for (a, b) in inside.iter().zip(inside.iter().cycle().skip(1)) {
      let da = distances(*a)[plane];
      let db = distances(*b)[plane];
      if da >= 0.0 {
        clipped.push(*a);
      }
      if da <= 0.0 {
        outside.push(*a);
      }
      if (da > 0.0 && db < 0.0) || (da < 0.0 && db > 0.0) {
        let t = da / (da - db);
        let point = std::array::from_fn(|i| a[i] + t * (b[i] - a[i]));
        clipped.push(point);
        outside.push(point);
      }
    }
    if outside.len() >= 3 {
      paint(&outside);
    }
    if clipped.len() < 3 {
      return;
    }
    inside = clipped;
  }
}

pub(super) fn lower_grid(
  items: &mut Vec<PageItem>,
  projection: Chart3DProjection,
  position: f32,
  horizontal_value: bool,
  width: f32,
  minimum: f32,
  color: crate::common::Color,
) -> bool {
  if !projection.right_angle_axes || projection.model_pen_scale.is_none() || color.a != 255 {
    return false;
  }
  let path = grid_path(projection, position, horizontal_value);
  lower(items, projection, &path, width, minimum, color, false);
  true
}

pub(super) fn grid_path(
  projection: Chart3DProjection,
  position: f32,
  horizontal_value: bool,
) -> [Vertex; 5] {
  // Native paths extend across their walls by twice the existing model
  // plane guard (.014 in a100-unit scene), before generating rounded caps.
  let guard = 2.0 * projection.parallel_plane_guard();
  let [w, h, d] = [
    projection.model_width,
    projection.model_height,
    projection.model_depth,
  ];
  if horizontal_value {
    let x = (position - projection.input.left) / projection.input.width * w;
    [
      [x, h + guard, d],
      [x, h, d],
      [x, h, 0.0],
      [x, 0.0, 0.0],
      [x, 0.0, -guard],
    ]
  } else {
    let y = (position - projection.input.top) / projection.input.height * h;
    let mut path = [
      [-guard, y, d],
      [0.0, y, d],
      [0.0, y, 0.0],
      [w, y, 0.0],
      [w, y, -guard],
    ];
    if projection.rotate_y_rad.sin() < 0.0 {
      for point in &mut path {
        point[0] = w - point[0];
      }
    }
    path
  }
}

pub(super) fn lower_styled_grid(
  items: &mut Vec<PageItem>,
  projection: Chart3DProjection,
  position: f32,
  horizontal_value: bool,
  stroke: &crate::common::Stroke<'_>,
  minimum: f32,
) -> bool {
  if !solid_pen(stroke) {
    return false;
  }
  lower_grid(
    items,
    projection,
    position,
    horizontal_value,
    stroke.width.0,
    minimum,
    stroke.color,
  )
}

pub(super) fn lower_grid_over_floor(
  items: &mut Vec<PageItem>,
  projection: Chart3DProjection,
  position: f32,
  stroke: &crate::common::Stroke<'_>,
  minimum: f32,
) -> bool {
  if !solid_opaque_pen(stroke) {
    return false;
  }
  let path = grid_path(projection, position, false);
  lower(
    items,
    projection,
    &path,
    stroke.width.0,
    minimum,
    stroke.color,
    true,
  );
  true
}

fn mesh_pen(
  scene: &mut word_pie_scene::Scene,
  p: Chart3DProjection,
  path: &[Vertex],
  pen: &crate::common::Stroke<'_>,
  device: f32,
  bias: f32,
) {
  let color = p.unlit_pen_color(chart_common_color(pen.color));
  let radius = p.pen_width(pen.width.0, device) / (2.0 * p.scale);
  for triangle in tube(path, radius) {
    let screen = triangle.map(|[x, y, z]| {
      let (x, y) = p.project_model([
        x - p.model_width * 0.5,
        y - p.model_height * 0.5,
        p.model_depth * 0.5 - z,
      ]);
      [f64::from(x), f64::from(y)]
    });
    scene.projected_triangle(
      screen,
      triangle.map(|v| f64::from(v[2] - p.model_depth * 0.5 + bias)),
      [color; 3],
      255,
    );
  }
}

pub(super) fn bar_axis(
  scene: &mut word_pie_scene::Scene,
  p: Chart3DProjection,
  points: &[(f32, f32, f32)],
  pen: &crate::common::Stroke<'_>,
  device: f32,
) {
  // A front-axis pen receives a small positive depth bias over the
  // coincident floor. The measured transition follows the complete
  // camera depth range, including the guard planes and the print margin.
  let span = p.model_depth
    + 2.0 * p.parallel_plane_guard()
    + p.model_width * (0.002 + 4.0 * device / p.input.width);
  mesh_pen(scene, p, &axis_path(p, points), pen, device, 0.00026 * span);
}

pub(super) fn bar_mesh(
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  geometry: SeriesPlotGeometry<'_>,
  scale: crate::render::chart::LinearAxisScale,
  ticks: &[(f64, String)],
) -> Option<word_pie_scene::Scene> {
  use crate::common::ShapeStyleValue;
  let p = geometry.projection_3d?;
  let floor = &style.floor_style.stroke;
  let grid = &style.value_major_gridline_stroke;
  if !p.right_angle_axes
    || p.model_pen_scale.is_none()
    || style.chartsheet
    || style
      .planar_axis_strokes
      .iter()
      .chain([floor, grid])
      .any(|s| matches!(s, ShapeStyleValue::Paint(pen) if !solid_opaque_pen(pen)))
  {
    return None;
  }
  let (mesh, _) = cartesian_prism::boxes(chart, style, geometry, false)?;
  let mut scene = mesh.scene;
  scene.snap_to_subpixels = true;
  if chart.value_axis.is_none_or(|a| a.major_gridlines.is_some())
    && let ShapeStyleValue::Paint(pen) = grid
  {
    for (value, _) in ticks {
      let x = value_x(*value, scale, geometry.plot);
      mesh_pen(
        &mut scene,
        p,
        &grid_path(p, x, true),
        pen,
        style.stroke_scale,
        0.0,
      );
    }
  }
  if let ShapeStyleValue::Paint(pen) = floor {
    for rim in bar_floor_rims(p) {
      mesh_pen(&mut scene, p, &rim, pen, style.stroke_scale, 0.0);
    }
  }
  Some(scene)
}

// A horizontal bar exchanges the floor and side planes. The vertical
// floor has two rims one plane thickness apart. Each return extends
// through the back wall, just like the grid.
fn bar_floor_rims(p: Chart3DProjection) -> [[Vertex; 5]; 2] {
  let gap = 2.0 * p.parallel_plane_guard();
  let x = if p.depth_vector().0 >= 0.0 {
    [0.0, -gap]
  } else {
    [p.model_width, p.model_width + gap]
  };
  let h = p.model_height;
  let d = p.model_depth;
  x.map(|x| {
    [
      [x, h, d],
      [x, h, -gap],
      [x, 0.0, -gap],
      [x, 0.0, d],
      [x, h, d],
    ]
  })
}

pub(super) enum Wall {
  Floor { occlude: bool },
  BarFloor,
  Back,
}

pub(super) fn replace_wall_outline(
  items: &mut Vec<PageItem>,
  index: usize,
  projection: Chart3DProjection,
  device: f32,
  wall: Wall,
) {
  if let Some(PageItem::Path(path)) = items.get(index)
    && let Some(stroke) = path.stroke.clone()
    && lower_wall_outline(items, projection, &stroke, device, wall)
    && let Some(PageItem::Path(path)) = items.get_mut(index)
  {
    path.stroke = None;
  }
}

pub(super) fn lower_wall_outline(
  items: &mut Vec<PageItem>,
  projection: Chart3DProjection,
  stroke: &crate::common::Stroke<'_>,
  device: f32,
  wall: Wall,
) -> bool {
  if !solid_opaque_pen(stroke) {
    return false;
  }
  let [w, h, d] = [
    projection.model_width,
    projection.model_height,
    projection.model_depth,
  ];
  let path = match wall {
    Wall::Floor { .. } => [
      [0.0, h, d],
      [0.0, h, 0.0],
      [w, h, 0.0],
      [w, h, d],
      [0.0, h, d],
    ],
    Wall::BarFloor => {
      for rim in bar_floor_rims(projection) {
        lower(
          items,
          projection,
          &rim,
          stroke.width.0,
          device,
          stroke.color,
          false,
        );
      }
      return true;
    }
    Wall::Back => {
      // The rear pen shares the grid's far face. Start with a vertical
      // edge to preserve the orientation of the hexagonal pen at the turn.
      let z = -2.0 * projection.parallel_plane_guard();
      [
        [0.0, 0.0, z],
        [0.0, h, z],
        [w, h, z],
        [w, 0.0, z],
        [0.0, 0.0, z],
      ]
    }
  };
  lower(
    items,
    projection,
    &path,
    stroke.width.0,
    device,
    stroke.color,
    matches!(wall, Wall::Floor { occlude: true }),
  );
  true
}

fn axis_path(camera: Chart3DProjection, points: &[(f32, f32, f32)]) -> Vec<Vertex> {
  points
    .iter()
    .map(|&(x, y, depth)| {
      let [x, y, z] = camera.model_point(x, y, depth);
      [
        x + camera.model_width * 0.5,
        y + camera.model_height * 0.5,
        camera.model_depth * 0.5 - z,
      ]
    })
    .collect()
}

pub(super) fn lower_styled_axis(
  items: &mut Vec<PageItem>,
  camera: Chart3DProjection,
  points: &[(f32, f32, f32)],
  stroke: &crate::common::Stroke<'static>,
  device: f32,
) {
  if solid_opaque_pen(stroke) {
    let path = axis_path(camera, points);
    lower(
      items,
      camera,
      &path,
      stroke.width.0,
      device,
      stroke.color,
      false,
    );
  } else {
    let projected = points
      .iter()
      .map(|&(x, y, depth)| camera.project(x, y, depth))
      .collect::<Vec<_>>();
    lower_projected_chart_grid(items, &projected, stroke, Some(camera), device);
  }
}

pub(super) fn solid_opaque_pen(stroke: &crate::common::Stroke<'_>) -> bool {
  stroke.color.a == 255 && solid_pen(stroke)
}

fn solid_pen(stroke: &crate::common::Stroke<'_>) -> bool {
  stroke.dash.is_none()
    && stroke
      .preset_dash
      .is_none_or(|d| d == crate::common::StrokeDashPreset::Solid)
    && stroke.pattern.is_none()
    && stroke.gradient.is_none()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn word_chart_grid_tube_keeps_overlapping_faces_opaque() {
    let mut projection = cartesian_3d_projection(
      Chart3DView {
        rotate_x_deg: 0.0,
        rotate_y_deg: 0.0,
        right_angle_axes: true,
        height_percent: 50.0,
        height_percent_is_explicit: true,
        ..Default::default()
      },
      PlotRect {
        left: 0.0,
        top: 0.0,
        width: 40.0,
        height: 20.0,
      },
      ChartLayoutProfile::Word,
      0.1,
      false,
    );
    projection.model_pen_scale = Some(1.0);
    let mut items = Vec::new();
    lower(
      &mut items,
      projection,
      &[[0.1, 0.25, 0.0], [0.9, 0.25, 0.0]],
      4.0,
      1.0,
      common_rgb(RgbColor { r: 0, g: 0, b: 0 }, 1.0),
      false,
    );
    let display = items
      .into_iter()
      .map(|item| match item {
        PageItem::Path(path) => crate::common::DisplayItem::Path(path),
        _ => panic!("expected physical tube faces"),
      })
      .collect::<Vec<_>>();
    let image = crate::common::drawingml_shape_raster::rasterize_vector_scene_at_mapping(
      &display,
      crate::common::drawingml_shape_raster::PageToRasterMapping {
        width_px: 40,
        height_px: 20,
        scale_x: 1.0,
        scale_y: 1.0,
        translate_x: 0.0,
        translate_y: 0.0,
        text_hinting: None,
      },
    )
    .unwrap();
    for x in 5..35 {
      assert_eq!(image.get_pixel(x, 10).0, [0, 0, 0, 255]);
    }
  }

  #[test]
  fn perspective_prism_keeps_the_first_ray_in_the_series_plane() {
    for b in [[0.0, 1.0, 0.0], [0.8, 0.6, 0.0], [0.6, -0.8, 0.0]] {
      let edge = perspective_edge([0.0; 3], b, 0.25);
      let start = edge[0][0];
      assert_eq!(start[2], 0.0);
      assert!(dot(start, b).abs() < 1e-6);
      assert!((dot(start, start) - 0.0625).abs() < 1e-6);
    }
    assert!(perspective_edge([0.0; 3], [0.0; 3], 1.0).is_empty());
  }

  #[test]
  fn word_chart_grid_tubes_match_native_axis_and_bend_meshes() {
    let triangles = tube(
      &[
        [100.0, 65.133_53, 6.783_284],
        [100.0, 65.119_53, 6.783_284],
        [100.0, 65.119_53, 0.0],
        [100.0, 0.0, 0.0],
        [100.0, 0.0, -0.014],
      ],
      0.176_572_81,
    );
    assert_eq!(triangles.len() * 3, 360);
    for expected in [
      [100.152_916, 65.133_53, 6.871_571],
      [100.0, 65.296_104, 0.0],
      [100.152_916, 65.181_96, -0.062_428],
      [100.0, -0.176_573, -0.014],
    ] {
      assert!(
        triangles.iter().flatten().any(|p| p
          .iter()
          .zip(expected)
          .all(|(a, b)| (*a - b).abs() < 0.000_01)),
        "missing native vertex {expected:?}"
      );
    }
    assert_eq!(
      tube(
        &[
          [-0.014, 0.0, 25.0],
          [0.0, 0.0, 25.0],
          [0.0, 0.0, 0.0],
          [100.0, 0.0, 0.0],
          [100.0, 0.0, -0.014]
        ],
        0.146_828_01
      )
      .len()
        * 3,
      396
    );
    assert_eq!(
      tube(
        &[[0.0, 63.398_426, 25.0], [100.0, 63.398_426, 25.0]],
        0.146_828_01
      )
      .len()
        * 3,
      144
    );
  }
}
