use kurbo::{Affine, Arc, BezPath, PathEl, QuadBez, Shape};

use crate::common::{PathCommand, Point, Pt, Rect};

// Kurbo's SVG arc lowering uses the same 0.1-unit tolerance when converting
// analytical arcs to cubic Béziers. DrawingML page coordinates are points, so
// keep that library-established curve tolerance here.
pub(crate) const CURVE_APPROXIMATION_TOLERANCE_PT: f64 = 0.1;

pub(crate) fn rectangle_path_commands(bounds: Rect) -> Vec<PathCommand> {
  let left = bounds.origin.x;
  let top = bounds.origin.y;
  let right = Pt(bounds.origin.x.0 + bounds.size.width.0);
  let bottom = Pt(bounds.origin.y.0 + bounds.size.height.0);
  vec![
    PathCommand::MoveTo(Point { x: left, y: top }),
    PathCommand::LineTo(Point { x: right, y: top }),
    PathCommand::LineTo(Point {
      x: right,
      y: bottom,
    }),
    PathCommand::LineTo(Point { x: left, y: bottom }),
    PathCommand::Close,
  ]
}

pub(crate) fn axis_aligned_rectangle_path_bounds(commands: &[PathCommand]) -> Option<Rect> {
  use PathCommand::{Close, LineTo, MoveTo};
  let [
    MoveTo(first),
    LineTo(second),
    LineTo(third),
    LineTo(fourth),
    closing @ ..,
  ] = commands
  else {
    return None;
  };
  if (closing != [Close] && closing != [LineTo(*first), Close])
    || first.x == third.x
    || first.y == third.y
  {
    return None;
  }
  let horizontal_first =
    first.y == second.y && second.x == third.x && third.y == fourth.y && fourth.x == first.x;
  let vertical_first =
    first.x == second.x && second.y == third.y && third.x == fourth.x && fourth.y == first.y;
  (horizontal_first || vertical_first).then(|| Rect {
    origin: Point {
      x: Pt(first.x.0.min(third.x.0)),
      y: Pt(first.y.0.min(third.y.0)),
    },
    size: super::Size {
      width: Pt((first.x.0 - third.x.0).abs()),
      height: Pt((first.y.0 - third.y.0).abs()),
    },
  })
}

pub(crate) fn append_transformed_arc(path: &mut BezPath, arc: Arc, transform: Affine) {
  arc.to_cubic_beziers(
    CURVE_APPROXIMATION_TOLERANCE_PT,
    |control1, control2, end| {
      path.curve_to(transform * control1, transform * control2, transform * end);
    },
  );
}

/// The WordArt pathing-line renderer keeps one cubic per quadrant, including
/// when its input coordinates are printer dots rather than page points.
/// Kurbo's radius-sized tolerance selects that subdivision and its standard
/// `4/3 * tan(sweep/4)` controls independently of the coordinate scale.
pub(crate) fn append_transformed_quadrant_arc(path: &mut BezPath, arc: Arc, transform: Affine) {
  arc.to_cubic_beziers(arc.radii.x.max(arc.radii.y), |control1, control2, end| {
    path.curve_to(transform * control1, transform * control2, transform * end);
  });
}

/// Word shapes consume full quarter turns from the start, then the remainder.
/// Native adjusted, non-circular moon paths distinguish this from distributing
/// the sweep evenly over the same number of cubics. Keep Kurbo's standard
/// tangent controls, but give each complete quarter turn its own segment.
pub(crate) fn append_transformed_word_shape_arc(path: &mut BezPath, arc: Arc, transform: Affine) {
  let quadrant = std::f64::consts::FRAC_PI_2;
  let sweep = arc.sweep_angle.abs();
  let direction = arc.sweep_angle.signum();
  for index in 0..(sweep / quadrant).ceil() as usize {
    let start = index as f64 * quadrant;
    let end = ((index + 1) as f64 * quadrant).min(sweep);
    append_transformed_quadrant_arc(
      path,
      Arc {
        start_angle: arc.start_angle + direction * start,
        sweep_angle: direction * (end - start),
        ..arc
      },
      transform,
    );
  }
}

/// Builds the WordArt arc in its square viewport before scaling it into the
/// elliptical shape frame. GFX keeps the FLOAT end of each cubic as the next
/// segment's starting point. The resulting device points feed its path lookup.
pub(super) fn append_transformed_word_art_arc(
  path: &mut BezPath,
  start: kurbo::Point,
  radius: kurbo::Vec2,
  mut angle: f64,
  sweep: f64,
  transform: Affine,
) -> kurbo::Point {
  let quarter = std::f64::consts::FRAC_PI_2;
  let direction = sweep.signum();
  let mut remaining = sweep.abs().min(std::f64::consts::TAU);
  let full_turn = remaining == std::f64::consts::TAU;
  let mut current = start;
  let float_point =
    |point: kurbo::Point| kurbo::Point::new(f64::from(point.x as f32), f64::from(point.y as f32));
  for _ in 0..4 {
    if remaining <= 0.0 {
      break;
    }
    let step = remaining.min(quarter);
    remaining -= step;
    let (sin, cos) = angle.sin_cos();
    let center = current - kurbo::Vec2::new(cos * radius.x, sin * radius.y);
    let arc = Arc::new(center, radius, angle, direction * step, 0.0);
    arc.to_cubic_beziers(radius.x.max(radius.y), |first, second, end| {
      current = if full_turn && remaining <= 0.0 {
        start
      } else {
        float_point(end)
      };
      path.curve_to(
        transform * float_point(first),
        transform * float_point(second),
        transform * current,
      );
    });
    angle += direction * quarter;
  }
  current
}

pub(crate) fn bez_path_commands(path: BezPath) -> Vec<PathCommand> {
  path_elements_to_commands(path.into_elements())
}

pub(crate) fn path_elements_to_commands(
  elements: impl IntoIterator<Item = PathEl>,
) -> Vec<PathCommand> {
  let mut commands = Vec::new();
  let mut current = None;
  let mut subpath_start = None;
  for element in elements {
    match element {
      PathEl::MoveTo(point) => {
        commands.push(PathCommand::MoveTo(common_point(point)));
        current = Some(point);
        subpath_start = Some(point);
      }
      PathEl::LineTo(point) => {
        commands.push(PathCommand::LineTo(common_point(point)));
        current = Some(point);
      }
      PathEl::QuadTo(control, end) => {
        let Some(start) = current else {
          continue;
        };
        let cubic = QuadBez::new(start, control, end).raise();
        commands.push(PathCommand::CubicTo {
          control1: common_point(cubic.p1),
          control2: common_point(cubic.p2),
          end: common_point(cubic.p3),
        });
        current = Some(end);
      }
      PathEl::CurveTo(control1, control2, end) => {
        commands.push(PathCommand::CubicTo {
          control1: common_point(control1),
          control2: common_point(control2),
          end: common_point(end),
        });
        current = Some(end);
      }
      PathEl::ClosePath => {
        commands.push(PathCommand::Close);
        current = subpath_start;
      }
    }
  }
  commands
}

pub(crate) fn mapped_path_elements(
  commands: &[PathCommand],
  map: impl Fn(Point) -> kurbo::Point,
) -> Vec<PathEl> {
  commands
    .iter()
    .map(|command| match *command {
      PathCommand::MoveTo(point) => PathEl::MoveTo(map(point)),
      PathCommand::LineTo(point) => PathEl::LineTo(map(point)),
      PathCommand::CubicTo {
        control1,
        control2,
        end,
      } => PathEl::CurveTo(map(control1), map(control2), map(end)),
      PathCommand::Close => PathEl::ClosePath,
    })
    .collect()
}

pub(crate) fn transform_commands(
  commands: impl IntoIterator<Item = PathCommand>,
  transform: Affine,
) -> Vec<PathCommand> {
  let elements = commands.into_iter().map(|command| match command {
    PathCommand::MoveTo(point) => PathEl::MoveTo(transform * kurbo_point(point)),
    PathCommand::LineTo(point) => PathEl::LineTo(transform * kurbo_point(point)),
    PathCommand::CubicTo {
      control1,
      control2,
      end,
    } => PathEl::CurveTo(
      transform * kurbo_point(control1),
      transform * kurbo_point(control2),
      transform * kurbo_point(end),
    ),
    PathCommand::Close => PathEl::ClosePath,
  });
  path_elements_to_commands(elements)
}

pub(crate) fn transform_point(point: Point, transform: Affine) -> Point {
  common_point(transform * kurbo_point(point))
}

pub(crate) fn transform_rect_bounds(rect: kurbo::Rect, transform: Affine) -> kurbo::Rect {
  (transform * rect.to_path(0.0)).bounding_box()
}

pub(crate) fn transform_vector(vector: kurbo::Vec2, transform: Affine) -> kurbo::Vec2 {
  let [m11, m12, m21, m22, _, _] = transform.as_coeffs();
  kurbo::Vec2::new(
    m11 * vector.x + m21 * vector.y,
    m12 * vector.x + m22 * vector.y,
  )
}

pub(crate) fn group_child_affine(
  offset: kurbo::Point,
  extents: kurbo::Vec2,
  child_offset: kurbo::Point,
  child_extents: kurbo::Vec2,
) -> Affine {
  group_child_affine_with_unit_scale(offset, extents, child_offset, child_extents, 1.0)
}

/// An unspecified child-axis scale retains its coordinate units. Some import
/// adapters already express the parent frame in points while children remain
/// in EMU; their unscaled axis still needs that unit conversion.
pub(crate) fn group_child_affine_with_unit_scale(
  offset: kurbo::Point,
  extents: kurbo::Vec2,
  child_offset: kurbo::Point,
  child_extents: kurbo::Vec2,
  unit_scale: f64,
) -> Affine {
  let scale_x = if child_extents.x != 0.0 {
    extents.x / child_extents.x
  } else {
    unit_scale
  };
  let scale_y = if child_extents.y != 0.0 {
    extents.y / child_extents.y
  } else {
    unit_scale
  };
  Affine::translate((-child_offset.x, -child_offset.y))
    .then_scale_non_uniform(scale_x, scale_y)
    .then_translate(offset.to_vec2())
}

pub(crate) fn point_bounds(points: impl IntoIterator<Item = kurbo::Point>) -> Option<kurbo::Rect> {
  let mut points = points.into_iter();
  let first = points.next()?;
  Some(points.fold(
    kurbo::Rect::new(first.x, first.y, first.x, first.y),
    |bounds, point| bounds.union_pt(point),
  ))
}

pub(crate) fn kurbo_point(point: Point) -> kurbo::Point {
  kurbo::Point::new(f64::from(point.x), f64::from(point.y))
}

fn common_point(point: kurbo::Point) -> Point {
  Point {
    x: Pt::from_f64(point.x),
    y: Pt::from_f64(point.y),
  }
}

#[cfg(test)]
mod tests {
  use kurbo::{Affine, Point, Rect, Vec2};

  use super::{group_child_affine, transform_rect_bounds, transform_vector};

  #[test]
  fn group_child_affine_maps_declared_child_space_to_parent_extents() {
    let transform = group_child_affine(
      Point::new(10.0, 20.0),
      Vec2::new(200.0, 100.0),
      Point::new(1_000.0, 2_000.0),
      Vec2::new(4_000.0, 2_000.0),
    );
    let bounds = transform_rect_bounds(Rect::new(1_000.0, 2_000.0, 5_000.0, 4_000.0), transform);

    assert_eq!(bounds, Rect::new(10.0, 20.0, 210.0, 120.0));
  }

  #[test]
  fn vector_transform_uses_only_the_affine_linear_terms() {
    let transform = Affine::scale_non_uniform(2.0, 3.0).then_translate(Vec2::new(10.0, 20.0));

    assert_eq!(
      transform_vector(Vec2::new(4.0, 5.0), transform),
      Vec2::new(8.0, 15.0)
    );
  }
}
