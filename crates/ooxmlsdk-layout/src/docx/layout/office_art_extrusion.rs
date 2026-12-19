//! Word projects OfficeArt shapes and fitted geometry text in a common
//! camera and light space. Only the text host fits a new inline envelope
//! to the projected paths.
use super::{
  InlineShape, PageItem, ShapeTextBoxRect, TextMetrics, VmlWordartInlineMetrics, common,
  common_point, drawing_path_bounds, into_common_text_run, translate_page_item_in_place,
};
use kurbo::{BezPath, PathEl, Point, Rect, Shape, flatten};
use olecfsdk::doc::{DocOfficeArtColor, DocOfficeArtExtrusion};

const EMU: f64 = 12700.0;
const FIXED: f64 = 65536.0;

struct View {
  pivot: Point,
  center: [f64; 3],
  skew: kurbo::Vec2,
  camera: Point,
  distance: f64,
  depth_offset: f64,
  x: (f64, f64),
  y: (f64, f64),
}

impl View {
  fn new(scene: &DocOfficeArtExtrusion, bounds: Rect, frame: ShapeTextBoxRect) -> Self {
    let angle = |v: i32| (f64::from(v) / FIXED).to_radians().sin_cos();
    let [x, y, z] = scene.viewpoint.map(|v| f64::from(v) / EMU);
    let [u, v] = scene.origin.map(|v| f64::from(v) / FIXED);
    let rotation_x = angle(scene.rotation_x);
    // Deflated text retains the authored frame's rotation depth, even
    // though the projected front is centered on the fitted glyphs.
    let inset = (f64::from(frame.height) - bounds.height()) * 0.5;
    let [u0, v0, w0] = scene.rotation_center.map(f64::from);
    let center = if scene.auto_center {
      [
        0.0,
        0.0,
        (f64::from(scene.forward) - f64::from(scene.backward)) * 0.5 / EMU,
      ]
    } else {
      [
        u0 / FIXED * bounds.width(),
        v0 / FIXED * bounds.height(),
        w0 / EMU,
      ]
    };
    let (s, c) = angle(scene.skew_angle);
    let skew = if scene.parallel {
      kurbo::Vec2::new(c, -s) * (f64::from(scene.skew_percent.clamp(-100, 100)) / 100.0)
    } else {
      kurbo::Vec2::ZERO
    };
    Self {
      pivot: bounds.center(),
      center,
      skew,
      camera: Point::new(
        x + u * f64::from(frame.width),
        y + v * f64::from(frame.height),
      ),
      distance: if scene.parallel { 0.0 } else { z },
      depth_offset: -inset * rotation_x.0,
      x: rotation_x,
      y: angle(scene.rotation_y.saturating_neg()),
    }
  }

  fn rotate(&self, x: f64, y: f64, z: f64) -> [f64; 3] {
    // Paired single-axis and combined Word exports establish Y before X
    // in a downward-positive page coordinate system.
    let (sy, cy) = self.y;
    let (sx, cx) = self.x;
    let depth = cy * z - sy * x;
    [cy * x + sy * z, cx * y - sx * depth, sx * y + cx * depth]
  }

  fn project(&self, point: Point, z: f64) -> Option<Vertex> {
    let v = point - self.pivot;
    let [ox, oy, oz] = self.center;
    let [x, y, depth] = self.rotate(v.x - ox, v.y - oy, z - oz);
    let depth = depth + oz + self.depth_offset;
    let scale = if self.distance > 0.0 {
      if self.distance - depth < 1.0 {
        return None;
      }
      self.distance / (self.distance - depth)
    } else {
      1.0
    };
    let point =
      self.camera + (Point::new(x + ox, y + oy) - self.camera) * scale + self.skew * depth;
    Some(Vertex { point, depth })
  }

  // The projected basis includes oblique and perspective projection. Its
  // determinant changes sign at a back view and vanishes edge-on.
  fn facing(&self, z: f64) -> Option<f64> {
    let p = self.project(self.pivot, z)?.point;
    let u = self.project(self.pivot + (1., 0.), z)?.point - p;
    let v = self.project(self.pivot + (0., 1.), z)?.point - p;
    Some(u.cross(v))
  }
}

#[derive(Clone, Copy)]
struct Vertex {
  point: Point,
  depth: f64,
}

struct Light {
  direction: [f64; 3],
  intensity: f64,
  harsh: bool,
}

fn normalized([x, y, z]: [f64; 3]) -> [f64; 3] {
  let length = (x * x + y * y + z * z).sqrt();
  if length == 0.0 {
    return [0.0; 3];
  }
  [x / length, y / length, z / length]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
  a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl Light {
  fn new(direction: [i32; 3], intensity: i32, harsh: bool) -> Self {
    Self {
      direction: normalized(direction.map(f64::from)),
      intensity: f64::from(intensity) / FIXED,
      harsh,
    }
  }

  fn diffuse(&self, normal: [f64; 3]) -> f64 {
    let cosine = dot(normal, self.direction);
    self.intensity
      * if self.harsh {
        cosine.max(0.0)
      } else {
        (1.0 + cosine) * 0.5
      }
  }
}

struct Lighting {
  ambient: f64,
  diffuse: f64,
  specular: f64,
  metallic: bool,
  key: Light,
  fill: Light,
  halfway: [f64; 3],
  exponent: i32,
}

impl Lighting {
  fn new(scene: &DocOfficeArtExtrusion) -> Self {
    let key = Light::new(scene.key_light, scene.key_intensity, scene.key_harsh);
    let [x, y, z] = key.direction;
    Self {
      ambient: f64::from(scene.ambient) / FIXED,
      diffuse: f64::from(scene.diffuse) / FIXED,
      specular: f64::from(scene.specular) / FIXED * key.intensity,
      metallic: scene.metallic,
      halfway: normalized([x, y, z + 1.0]),
      exponent: 1 << scene.shininess.clamp(0, 30),
      key,
      fill: Light::new(scene.fill_light, scene.fill_intensity, scene.fill_harsh),
    }
  }

  fn shade(&self, normal: [f64; 3], color: common::Color) -> common::Color {
    // Word uses both lights for diffuse reflection. Only the key contributes
    // a Blinn highlight, with the stored shininess as the base-two exponent.
    let specular = if self.specular > 0.0 {
      dot(normal, self.halfway)
        .clamp(0.0, 1.0)
        .powi(self.exponent)
    } else {
      0.0
    };
    self.reflected(normal, color, color, specular, self.ambient)
  }

  fn rim(
    &self,
    normal: [f64; 3],
    tangent: [f64; 3],
    face: common::Color,
    wall: common::Color,
  ) -> common::Color {
    // The narrow bevel bisects the face and wall normals. Its specular
    // lobe is measured across the edge, in the plane normal to its tangent.
    let specular = if self.specular > 0.0 {
      let along = dot(tangent, self.halfway);
      let across = (1.0 - along * along).max(0.0).sqrt();
      dot(normal, self.halfway).max(0.0) * across.powi(self.exponent)
    } else {
      0.0
    };
    // Metal bevels respond to both directed lights but omit ambient
    // light, even when the specular amount is zero.
    let ambient = if self.metallic { 0.0 } else { self.ambient };
    self.reflected(normal, face, wall, specular, ambient)
  }

  fn reflected(
    &self,
    normal: [f64; 3],
    color: common::Color,
    other: common::Color,
    highlight: f64,
    ambient: f64,
  ) -> common::Color {
    let diffuse = self.diffuse * (ambient + self.key.diffuse(normal) + self.fill.diffuse(normal));
    let specular = self.specular * highlight;
    let [r, g, b] = [(color.r, other.r), (color.g, other.g), (color.b, other.b)].map(|(u, v)| {
      let base = (f64::from(u) + f64::from(v)) / 510.0;
      let reflection = if self.metallic { base } else { 1.0 };
      // Native 25/50/75% controls truncate in 256 bins.
      ((base * diffuse + reflection * specular) * 256.0) as u8
    });
    common::Color {
      r,
      g,
      b,
      a: color.a,
    }
  }
}

fn extrusion_color(color: DocOfficeArtColor, automatic: common::Color) -> common::Color {
  // Word resolves c3DExtrusionColor even with fc3DUseExtrusionColor off.
  // The MS-ODRAW default 0x100000F7 follows the shape fill.
  crate::docx::legacy::office_art_rgb(color)
    .map_or(automatic, |rgb| crate::model::common_rgb(rgb, 1.0))
}

fn path_item(path: BezPath, fill: common::Fill<'static>) -> Option<Box<common::PathItem<'static>>> {
  let commands = common::drawingml_geometry::bez_path_commands(path);
  let bounds = drawing_path_bounds(&commands)?;
  Some(Box::new(common::PathItem {
    bounds,
    commands,
    closed: true,
    fill,
    ..Default::default()
  }))
}

pub(super) fn project(
  scene: &DocOfficeArtExtrusion,
  shape: &InlineShape,
  items: &[PageItem],
  rect: ShapeTextBoxRect,
  metrics: &mut TextMetrics,
) -> Option<Vec<PageItem>> {
  let mut outline = BezPath::new();
  for item in items {
    let PageItem::Text(text) = item else { continue };
    let run = into_common_text_run((**text).clone());
    let warp = run
      .style
      .pdf_glyph_outline_options
      .as_ref()?
      .text_warp
      .as_deref()?;
    let path = common::drawingml_shape_raster::warped_text_outline(&run, warp, metrics)?;
    outline.extend(path);
  }
  let ink = outline.bounding_box();
  let view = View::new(scene, ink, rect);
  let mut painted = project_outline(
    scene,
    &view,
    outline,
    Surface::Text(shape.text_fill.as_deref()?),
  )?;
  let bounds = bounds(&painted)?;
  // The inline envelope starts on the 96-DPI line grid. Word reserves
  // one additional row above projected geometry, including zero depth.
  let row = crate::units::POINTS_PER_CSS_PIXEL;
  let center_x = rect.width * 0.5;
  let left = (-bounds.x0 as f32 - center_x).max(0.0);
  let shift_x = rect.x + center_x + (left / row).ceil() * row;
  let center_y = ink.height() as f32 * 0.5;
  let above = (-bounds.y0 as f32 - center_y).max(0.0);
  let shift_y = rect.y + center_y + ((above / row).ceil() + 1.0) * row;
  for item in &mut painted {
    translate_page_item_in_place(item, shift_x, shift_y);
  }
  Some(painted)
}

pub(super) fn project_shape(
  scene: &DocOfficeArtExtrusion,
  shape: &InlineShape,
  rect: ShapeTextBoxRect,
  transform: kurbo::Affine,
) -> Option<Vec<PageItem>> {
  // Leave outlined, open and textured shapes on their existing paint path
  // until their pen and texture can participate in the solid.
  if shape.stroke.is_some() || shape.fill_image.is_some() {
    return None;
  }
  let common::Fill::Solid(color) = super::inline_shape_common_fill(shape, None) else {
    return None;
  };
  let commands =
    super::inline_shape_image_clip_path(shape, rect.x, rect.y, rect.width, rect.height, transform);
  if !matches!(commands.last(), Some(common::PathCommand::Close)) {
    return None;
  }
  let outline = BezPath::from_vec(common::drawingml_geometry::mapped_path_elements(
    &commands,
    common::drawingml_geometry::kurbo_point,
  ));
  let frame = Rect::from_origin_size(
    (f64::from(rect.x), f64::from(rect.y)),
    (f64::from(rect.width), f64::from(rect.height)),
  );
  let view = View::new(scene, frame, rect);
  let mut items = project_outline(scene, &view, outline, Surface::Shape(color))?;
  let center = frame.center();
  for item in &mut items {
    translate_page_item_in_place(item, center.x as f32, center.y as f32);
  }
  Some(items)
}

enum Surface<'a> {
  Text(&'a common::Fill<'static>),
  Shape(common::Color),
}

// At a parallel quarter turn Word paints the near rim at +90 and the far
// rim at −90 for either axis. Resolve the tie before trigonometric roundoff.
fn edge_on_front(x: i32, y: i32) -> bool {
  let reversed = |angle: i32| {
    let angle = angle.rem_euclid(360 << 16);
    angle > (90 << 16) && angle <= (270 << 16)
  };
  reversed(x) == reversed(y)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Face {
  Front,
  Back,
  RimOnly { front: bool },
  Hidden,
}

// A perspective camera can sit between the planes and see only the walls.
// On an exact plane Word keeps the front rim at −90 and the back rim at
// +90. A zero-area fill would invalidate the entire projected path.
fn visible_face(front: f64, back: f64, parallel: bool, front_rim: bool) -> Face {
  const EDGE_ON: f64 = 1e-9;
  if front > EDGE_ON {
    Face::Front
  } else if back < -EDGE_ON {
    Face::Back
  } else if parallel {
    Face::RimOnly { front: front_rim }
  } else if !front_rim && front.abs() <= EDGE_ON {
    Face::RimOnly { front: true }
  } else if front_rim && back.abs() <= EDGE_ON {
    Face::RimOnly { front: false }
  } else {
    Face::Hidden
  }
}

fn edge_width(emu: i32) -> Option<f32> {
  // c3DEdgeThickness uses whole printer dots. An exact half-dot rounds
  // down. A single dot still receives Word's hairline width.
  const EMU_PER_DOT: i64 = 914400 / super::WORD_FIXED_OUTPUT_DPI as i64;
  let dots = (i64::from(emu) + (EMU_PER_DOT - 1) / 2) / EMU_PER_DOT;
  (dots > 0).then(|| {
    (dots as f32 * crate::units::POINTS_PER_INCH / super::WORD_FIXED_OUTPUT_DPI)
      .max(super::WORD_LEGACY_OUTLINE_WIDTH_PT)
  })
}

fn edge_line(
  a: Point,
  b: Point,
  stroke: common::Stroke<'static>,
) -> Box<common::PathItem<'static>> {
  let edge = Rect::from_points(a, b);
  Box::new(common::PathItem {
    bounds: super::common_rect(
      edge.x0 as f32,
      edge.y0 as f32,
      edge.width() as f32,
      edge.height() as f32,
    ),
    points: vec![
      common_point(a.x as f32, a.y as f32),
      common_point(b.x as f32, b.y as f32),
    ],
    stroke: Some(stroke),
    ..Default::default()
  })
}

struct Wall {
  depth: f64,
  paint: Box<common::PathItem<'static>>,
  seam: Option<Box<common::PathItem<'static>>>,
}

fn projected_wall(
  [p, q, r, s]: [Vertex; 4],
  direction: kurbo::Vec2,
  view: &View,
  lighting: &Lighting,
  wall_color: common::Color,
  surface: &Surface<'_>,
) -> Option<Wall> {
  // The projected sign includes perspective and also handles holes.
  let area = (q.point - p.point).cross(s.point - p.point);
  let collapsed = area.abs() <= 1e-9;
  if collapsed {
    // A parallel, edge-on wall keeps the depth seam for the top/left
    // directed edges. Word emits a stroke without a filled quad here.
    if view.distance != 0.0
      || !matches!(surface, Surface::Shape(_))
      || (q.point - r.point).hypot2() <= 1e-12
      || !(direction.x > 0.0 || (direction.x == 0.0 && direction.y < 0.0))
    {
      return None;
    }
  } else if area > 0.0 {
    return None;
  }
  let color = lighting.shade(view.rotate(direction.y, -direction.x, 0.0), wall_color);
  let stroke = common::Stroke {
    width: common::Pt(super::WORD_LEGACY_OUTLINE_WIDTH_PT),
    color,
    join: Some(common::StrokeJoin::Round),
    ..common::Stroke::default()
  };
  let depth = p.depth + q.depth;
  if collapsed {
    return Some(Wall {
      depth,
      paint: edge_line(q.point, r.point, stroke),
      seam: None,
    });
  }
  let mut path = BezPath::new();
  path.move_to(p.point);
  path.line_to(q.point);
  path.line_to(r.point);
  path.line_to(s.point);
  path.close_path();
  let mut paint = path_item(path, common::Fill::Solid(color))?;
  // A solid shape seals the depth edge shared with the next wall.
  // Stroking the entire quadrilateral also thickens its silhouette.
  let seam = match surface {
    Surface::Text(_) => {
      paint.stroke = Some(stroke);
      None
    }
    Surface::Shape(_) => Some(edge_line(q.point, r.point, stroke)),
  };
  Some(Wall { depth, paint, seam })
}

fn project_outline(
  scene: &DocOfficeArtExtrusion,
  view: &View,
  mut outline: BezPath,
  surface: Surface<'_>,
) -> Option<Vec<PageItem>> {
  if outline.is_empty() {
    return None;
  }
  if outline.area() < 0.0 {
    outline = outline.reverse_subpaths();
  }
  let lighting = Lighting::new(scene);
  let front = f64::from(scene.forward.max(0)) / EMU;
  let back = -f64::from(scene.backward.max(0)) / EMU;
  let (mut fill, wall_color, face_z, rim) = match surface {
    Surface::Text(fill) => {
      let white = common::Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
      };
      (
        fill.clone(),
        extrusion_color(scene.color, white),
        Some(front),
        None,
      )
    }
    Surface::Shape(base) => {
      let front_rim = edge_on_front(scene.rotation_x, scene.rotation_y);
      let cap = visible_face(
        view.facing(front)?,
        view.facing(back)?,
        scene.parallel,
        front_rim,
      );
      let (face_z, rim_front) = match cap {
        Face::Front => (Some(front), Some(true)),
        Face::Back => (Some(back), Some(false)),
        Face::RimOnly { front } => (None, Some(front)),
        Face::Hidden => (None, None),
      };
      let lit = if scene.light_face && face_z.is_some() {
        let normal = if cap == Face::Front { 1.0 } else { -1.0 };
        lighting.shade(view.rotate(0.0, 0.0, normal), base)
      } else {
        base
      };
      let wall = extrusion_color(scene.color, base);
      let rim = rim_front
        .zip(edge_width(scene.edge_thickness))
        .map(|(near, width)| (base, width, near));
      (common::Fill::Solid(lit), wall, face_z, rim)
    }
  };
  let mut rim_lines = Vec::new();
  let mut edges = Vec::new();
  let mut face = BezPath::new();
  let mut lines = Vec::new();
  // Every segment can expand into a separate painted wall. Keep an
  // oversized outline on its usual flat paint path.
  const MAX_SEGMENTS: usize = 65_536;
  flatten(outline, 0.065, |el| {
    if lines.len() <= MAX_SEGMENTS {
      lines.push(el);
    }
  });
  if lines.len() > MAX_SEGMENTS {
    return None;
  }
  let mut start = Point::ZERO;
  let mut previous = Point::ZERO;
  for line in lines {
    let point = match line {
      PathEl::MoveTo(p) => {
        start = p;
        previous = p;
        if let Some(z) = face_z {
          face.move_to(view.project(p, z)?.point);
        }
        continue;
      }
      PathEl::LineTo(p) => p,
      PathEl::ClosePath => start,
      _ => return None,
    };
    let p = view.project(previous, front)?;
    let q = view.project(point, front)?;
    let r = if back < front {
      view.project(point, back)?
    } else {
      q
    };
    if let Some(z) = face_z {
      if matches!(line, PathEl::ClosePath) {
        face.close_path();
      } else {
        face.line_to(if z == front { q.point } else { r.point });
      }
    }
    if point != previous {
      let d = (point - previous).normalize();
      let s = if back < front {
        view.project(previous, back)?
      } else {
        p
      };
      if let Some((base, width, is_front)) = rim {
        let (a, b, z) = if is_front {
          (p.point, q.point, 1.0)
        } else {
          (s.point, r.point, -1.0)
        };
        let scale = std::f64::consts::FRAC_1_SQRT_2;
        let normal = view.rotate(d.y * scale, -d.x * scale, z * scale);
        let color = lighting.rim(normal, view.rotate(d.x, d.y, 0.0), base, wall_color);
        rim_lines.push(PageItem::Path(edge_line(
          a,
          b,
          common::Stroke {
            color,
            width: common::Pt(width),
            ..Default::default()
          },
        )));
      }
      if back < front
        && let Some(wall) = projected_wall([p, q, r, s], d, view, &lighting, wall_color, &surface)
      {
        edges.push(wall);
      }
    }
    previous = point;
  }
  edges.sort_unstable_by(|a, b| a.depth.total_cmp(&b.depth));
  let mut painted: Vec<_> = edges
    .into_iter()
    .flat_map(|wall| std::iter::once(wall.paint).chain(wall.seam))
    .map(PageItem::Path)
    .collect();
  if let common::Fill::Gradient(gradient) = &mut fill {
    let bounds = face.bounding_box();
    if bounds.width() <= 0.0 || bounds.height() <= 0.0 {
      return None;
    }
    let (s, c) = f64::from(gradient.angle_degrees.unwrap_or_default())
      .to_radians()
      .sin_cos();
    let axis = kurbo::Vec2::new(c / bounds.width(), s / bounds.height());
    let half = axis * ((s.abs() + c.abs()) / (2.0 * axis.hypot2()));
    let point = |p: Point| common_point(p.x as f32, p.y as f32);
    gradient.line = Some((point(bounds.center() - half), point(bounds.center() + half)));
  }
  if face_z.is_some() {
    painted.push(PageItem::Path(path_item(face, fill)?));
  }
  painted.extend(rim_lines.into_iter().rev());
  Some(painted)
}

fn bounds(items: &[PageItem]) -> Option<Rect> {
  items
    .iter()
    .filter_map(|item| {
      let PageItem::Path(path) = item else {
        return None;
      };
      let b = path.bounds;
      let x = f64::from(b.origin.x.0);
      let y = f64::from(b.origin.y.0);
      Some(Rect::new(
        x,
        y,
        x + f64::from(b.size.width.0),
        y + f64::from(b.size.height.0),
      ))
    })
    .reduce(|a, b| a.union(b))
}

pub(super) fn inline_metrics(
  items: &[PageItem],
  shape: &InlineShape,
) -> Option<VmlWordartInlineMetrics> {
  let ink = bounds(items)?;
  Some(VmlWordartInlineMetrics {
    frame_height_pt: shape.height_pt.max(ink.height() as f32),
    paint_shift_y_pt: 0.0,
    effect_left_pt: 0.0,
    effect_right_pt: (ink.width() as f32 - shape.width_pt).max(0.0),
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn view(x: f64, y: f64) -> View {
    View {
      pivot: Point::ZERO,
      center: [0.0; 3],
      skew: kurbo::Vec2::ZERO,
      camera: Point::ZERO,
      distance: 0.0,
      depth_offset: 0.0,
      x: x.to_radians().sin_cos(),
      y: y.to_radians().sin_cos(),
    }
  }

  #[test]
  fn extrusion_color_distinguishes_automatic_and_concrete_walls() {
    let face = common::Color {
      r: 153,
      g: 204,
      b: 0,
      a: 255,
    };
    assert_eq!(
      extrusion_color(DocOfficeArtColor::Other(0x1000_00f7), face),
      face
    );
    let red = DocOfficeArtColor::Rgb {
      red: 255,
      green: 0,
      blue: 0,
    };
    assert_eq!(
      extrusion_color(red, face),
      common::Color {
        r: 255,
        g: 0,
        b: 0,
        a: 255
      }
    );
  }

  #[test]
  fn bevel_thickness_rounds_half_down_on_printer_grid() {
    assert_eq!(edge_width(762), None);
    assert_eq!(edge_width(763), Some(0.14));
    assert_eq!(edge_width(2286), Some(0.14));
    assert_eq!(edge_width(2287), Some(0.24));
    assert_eq!(edge_width(12700), Some(0.96));
  }

  #[test]
  fn legacy_face_selection_follows_the_projected_plane() {
    assert!(view(0.0, 0.0).facing(0.0).unwrap() > 0.0);
    assert!(view(90.0, 0.0).facing(-72.0).unwrap().abs() < 1e-9);
    assert!(view(160.0, -15.0).facing(0.0).unwrap() < 0.0);
    for (angle, front) in [(90, true), (-90, false), (270, false), (-270, true)] {
      assert_eq!(edge_on_front(angle << 16, 0), front);
      assert_eq!(edge_on_front(0, angle << 16), front);
    }
    let mut oblique = view(90.0, 0.0);
    oblique.skew = kurbo::Vec2::new(0.0, 0.5);
    assert!((oblique.facing(-72.0).unwrap() - 0.5).abs() < 1e-9);
  }

  #[test]
  fn perspective_between_planes_hides_both_faces() {
    let mut camera = view(-90.0, 0.0);
    camera.distance = 9_000_000.0 / EMU;
    let visible = |v: &View, front_rim| {
      visible_face(
        v.facing(0.0).unwrap(),
        v.facing(-72.0).unwrap(),
        false,
        front_rim,
      )
    };
    camera.center[1] = 27.0;
    assert_eq!(visible(&camera, false), Face::Hidden);
    camera.camera.y = 27.0;
    assert_eq!(visible(&camera, false), Face::RimOnly { front: true });
    camera.x = 90.0_f64.to_radians().sin_cos();
    assert_eq!(visible(&camera, true), Face::Hidden);
    camera.camera.y += 72.0;
    assert_eq!(visible(&camera, true), Face::RimOnly { front: false });
  }

  #[test]
  fn word_lights_hard_and_soft_faces_in_256_bins() {
    let key = Light::new([40000, 1000, 30000], 65536, true);
    let [x, y, z] = key.direction;
    let mut light = Lighting {
      ambient: 0.0,
      diffuse: 1.0,
      specular: 1.0,
      metallic: false,
      key,
      fill: Light::new([-40000, 1000, 30000], 0, false),
      halfway: normalized([x, y, z + 1.0]),
      exponent: 32,
    };
    let base = common::Color {
      r: 110,
      g: 150,
      b: 200,
      a: 255,
    };
    let camera = view(-15.0, 30.0);
    let rgb = |light: &Lighting, x, y, z| {
      let c = light.shade(camera.rotate(x, y, z), base);
      [c.r, c.g, c.b]
    };
    assert_eq!(rgb(&light, 0., 0., 1.), [211, 247, 255]);
    assert_eq!(rgb(&light, 0., -1., 0.), [15, 20, 27]);
    assert_eq!(rgb(&light, -1., 0., 0.), [0, 0, 0]);
    // Separate the edge highlight from diffuse reflection with a black
    // base. The two perpendicular edge tangents must not give equal gloss.
    let black = common::Color {
      r: 0,
      g: 0,
      b: 0,
      a: 255,
    };
    let camera2 = view(0.0, -20.0);
    let h = std::f64::consts::FRAC_1_SQRT_2;
    let bright = light.rim(
      camera2.rotate(h, 0., h),
      camera2.rotate(0., 1., 0.),
      black,
      black,
    );
    let dim = light.rim(
      camera2.rotate(0., h, h),
      camera2.rotate(1., 0., 0.),
      black,
      black,
    );
    assert_eq!((bright.r, dim.r), (255, 0));
    light.metallic = true;
    assert_eq!(rgb(&light, 0., 0., 1.), [147, 201, 255]);
    light.specular = 0.0;
    light.key.harsh = false;
    assert_eq!(rgb(&light, -1., 0., 0.), [33, 45, 60]);
    let rim = |light: &Lighting| light.rim([0., 0., 1.], [0., 1., 0.], base, base);
    let no_ambient = rim(&light);
    light.ambient = 0.25;
    assert_eq!(rim(&light), no_ambient);
    light.metallic = false;
    assert!(rim(&light).r > no_ambient.r);
    light.diffuse = 0.;
    assert_eq!(rgb(&light, 0., 0., 1.), [0, 0, 0]);
  }
}
