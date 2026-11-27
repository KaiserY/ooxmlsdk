use emfsdk::emfplus::*;
use kurbo::{PathEl, Point};

use super::*;

pub(super) fn rect(r: EmfPlusRect) -> Rect {
  let (x, y, w, h) = match r {
    EmfPlusRect::Compressed(r) => (
      f64::from(r.x),
      f64::from(r.y),
      f64::from(r.width),
      f64::from(r.height),
    ),
    EmfPlusRect::Float(r) => (
      f64::from(r.x),
      f64::from(r.y),
      f64::from(r.width),
      f64::from(r.height),
    ),
  };
  Rect::new(x, y, x + w, y + h)
}

pub(super) fn path(src: &EmfPlusPathObject) -> Option<BezPath> {
  let points: Vec<Point> = match &src.points {
    EmfPlusPointData::Float(p) => p
      .iter()
      .map(|p| Point::new(p.x.into(), p.y.into()))
      .collect(),
    EmfPlusPointData::Compressed(p) => p
      .iter()
      .map(|p| Point::new(p.x.into(), p.y.into()))
      .collect(),
    EmfPlusPointData::Relative(p) => {
      let mut origin = Point::ORIGIN;
      p.iter()
        .map(|p| {
          origin.x += f64::from(p.x);
          origin.y += f64::from(p.y);
          origin
        })
        .collect()
    }
  };
  let types = match &src.point_types {
    EmfPlusPathPointTypes::Values(types) => types.clone(),
    EmfPlusPathPointTypes::Rle(runs) => runs
      .iter()
      .flat_map(|r| std::iter::repeat_n(r.point_type, usize::from(r.run_count())))
      .collect(),
  };
  if types.len() != points.len() {
    return None;
  }
  let mut path = BezPath::new();
  let mut i = 0;
  while i < points.len() {
    match types[i].path_point_type()? {
      EmfPlusPathPointType::Start => path.move_to(points[i]),
      EmfPlusPathPointType::Line => path.line_to(points[i]),
      EmfPlusPathPointType::Bezier => {
        let end = *points.get(i + 2)?;
        if types[i + 1..=i + 2]
          .iter()
          .any(|t| t.path_point_type() != Some(EmfPlusPathPointType::Bezier))
        {
          return None;
        }
        path.curve_to(points[i], points[i + 1], end);
        i += 2;
      }
    }
    if types[i]
      .path_point_flags()
      .contains(EmfPlusPathPointTypeFlags::CLOSE_SUBPATH)
    {
      path.close_path();
    }
    i += 1;
  }
  path.is_finite().then_some(path)
}

pub(super) fn pen(p: &EmfPlusPenObject) -> Option<common::Stroke<'static>> {
  let payload = p.parse_pen_payload().ok()?;
  let d = &payload.pen_data;
  let o = &d.optional_data;
  if d.pen_unit_kind() != Some(EmfPlusUnitType::World)
    || d.pen_width <= 0.0
    || o.start_cap != o.end_cap
    || o.transform_matrix.is_some()
    || o.pen_alignment.unwrap_or(0) != 0
    || o.line_style.unwrap_or(0) != 0
    || o.dashed_line_data.is_some()
    || o.compound_line_data.is_some()
    || o.custom_start_cap_data.is_some()
    || o.custom_end_cap_data.is_some()
  {
    return None;
  }
  let EmfPlusBrushData::Solid(b) = payload.brush_object?.parse_brush_data().ok()? else {
    return None;
  };
  let cap = match o.start_cap.unwrap_or(0) {
    0 => common::StrokeCap::Flat,
    1 => common::StrokeCap::Square,
    2 => common::StrokeCap::Round,
    _ => return None,
  };
  let join = match o.join.unwrap_or(0) {
    0 => common::StrokeJoin::Miter {
      limit: o.miter_limit,
    },
    1 => common::StrokeJoin::Bevel,
    2 => common::StrokeJoin::Round,
    _ => return None,
  };
  Some(common::Stroke {
    width: Pt(d.pen_width),
    color: color(b.solid_color),
    cap: Some(cap),
    join: Some(join),
    ..Default::default()
  })
}

/// A four-cubic ellipse supplies an affine unit disk. Other path gradients
/// use their actual boundary and must stay with general metafile playback.
fn ellipse_frame(b: &BezPath) -> Option<Affine> {
  let [
    PathEl::MoveTo(start),
    PathEl::CurveTo(_, _, a),
    PathEl::CurveTo(_, _, b2),
    PathEl::CurveTo(_, _, c),
    PathEl::CurveTo(_, _, end),
    PathEl::ClosePath,
  ] = b.elements()
  else {
    return None;
  };
  let center = start.midpoint(*b2);
  let x = *start - center;
  let y = *a - center;
  let map = Affine::new([x.x, x.y, y.x, y.y, center.x, center.y]);
  if map.determinant().abs() < f64::EPSILON {
    return None;
  }
  let inv = map.inverse();
  // Validate endpoints and tangent controls in unit space. Independent
  // horizontal and vertical radii survive a rotated recording transform.
  if (inv * *c).distance(Point::new(0.0, -1.0)) > 0.0005
    || (inv * *end).distance(Point::new(1.0, 0.0)) > 0.0005
  {
    return None;
  }
  let k = 4.0 * (std::f64::consts::PI / 8.0).tan() / 3.0;
  for (i, e) in b.elements()[1..5].iter().enumerate() {
    let PathEl::CurveTo(c1, c2, _) = e else {
      return None;
    };
    let turn = Affine::rotate(i as f64 * std::f64::consts::FRAC_PI_2);
    if (inv * *c1).distance(turn * Point::new(1.0, k)) > 0.001
      || (inv * *c2).distance(turn * Point::new(k, 1.0)) > 0.001
    {
      return None;
    }
  }
  Some(map)
}

pub(super) fn path_gradient(
  paint: BezPath,
  b: &EmfPlusPathGradientBrushData,
  world: Affine,
) -> Option<DisplayItem<'static>> {
  let supported = EmfPlusBrushDataFlags::PATH
    | EmfPlusBrushDataFlags::TRANSFORM
    | EmfPlusBrushDataFlags::PRESET_COLORS;
  if !supported.contains(b.flags()) || b.wrap_mode_kind() != Some(EmfPlusWrapMode::Clamp) {
    return None;
  }
  let tail = b.parse_tail_data().ok()?;
  let EmfPlusBoundaryData::Path(boundary) = tail.boundary_data? else {
    return None;
  };
  let ellipse = ellipse_frame(&path(boundary.path_data.path()?)?)?;
  let focus = ellipse.inverse() * Point::new(b.center_point.x.into(), b.center_point.y.into());
  if focus.distance(Point::ORIGIN) > 0.0005 || tail.optional_data.focus_scale_data.is_some() {
    return None;
  }
  let colors = match tail.optional_data.blend_pattern {
    Some(EmfPlusBlendPattern::Colors(b)) => b
      .positions
      .into_iter()
      .zip(b.colors)
      .rev()
      .map(|(t, c)| common::GradientStop {
        position: 1.0 - t,
        color: color(c),
        scheme: None,
      })
      .collect(),
    None if b.surrounding_colors.len() == 1 => vec![
      common::GradientStop {
        position: 0.0,
        color: color(b.center_color),
        scheme: None,
      },
      common::GradientStop {
        position: 1.0,
        color: color(b.surrounding_colors[0]),
        scheme: None,
      },
    ],
    _ => return None,
  };
  let brush = world
    * tail
      .optional_data
      .transform_matrix
      .map_or(Affine::IDENTITY, affine)
    * ellipse;
  if brush.determinant().abs() < f64::EPSILON {
    return None;
  }
  // Keep the gradient circular in its own coordinates, then transform
  // both the native PDF shading and its clipping path into the picture.
  let normalized = brush.inverse() * paint;
  let gradient = common::GradientFill {
    stops: colors,
    definition_bounds: Some(common_rect(-1.0, -1.0, 2.0, 2.0)),
    path: Some(common::GradientPath {
      kind: common::GradientPathKind::Circle,
      context: common::GradientPathContext::DrawingObject,
      fill_to: common::RelativeRect {
        left: 0.5,
        top: 0.5,
        right: 0.5,
        bottom: 0.5,
      },
      transform: common::Transform {
        m11: 2.0,
        m22: 2.0,
        dx: Pt(-1.0),
        dy: Pt(-1.0),
        ..Default::default()
      },
      mirror_tile: false,
    }),
    ..Default::default()
  };
  Some(group(
    vec![shape(normalized, Fill::Gradient(gradient), None)],
    brush,
    None,
  ))
}
