use emfsdk::EmfPlusArgb;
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

pub(super) fn points(data: &EmfPlusPointData) -> Vec<Point> {
  match data {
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
  }
}

pub(super) fn path(src: &EmfPlusPathObject) -> Option<BezPath> {
  let points = points(&src.points);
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

pub(super) fn stroke(mut line: BezPath, p: &EmfPlusPenObject) -> Option<DisplayItem<'static>> {
  let payload = p.parse_pen_payload().ok()?;
  let d = &payload.pen_data;
  let o = &d.optional_data;
  if d.pen_unit_kind() != Some(EmfPlusUnitType::World)
    || d.pen_width <= 0.0
    || o.transform_matrix.is_some()
    || o.pen_alignment.unwrap_or(0) != 0
    || o.line_style.unwrap_or(0) != 0
    || o.dash_offset.unwrap_or(0.0) != 0.0
    // A single [0, 1] compound band covers the full nominal stroke.
    || o.compound_line_data.as_ref().is_some_and(|bands| bands.compound_line_data != [0.0,1.0])
  {
    return None;
  }
  let EmfPlusBrushData::Solid(b) = payload.brush_object?.parse_brush_data().ok()? else {
    return None;
  };
  let mut caps = Vec::new();
  let mut start = o.start_cap.unwrap_or(0);
  let mut end = o.end_cap.unwrap_or(0);
  if o.custom_start_cap_data.is_some() || o.custom_end_cap_data.is_some() {
    let &[PathEl::MoveTo(mut a), PathEl::LineTo(mut b)] = line.elements() else {
      return None;
    };
    if let Some(data) = &o.custom_start_cap_data {
      let (base, fill) = custom_cap(
        &mut a,
        b,
        start,
        d.pen_width,
        data.parse_custom_start_cap().ok()?,
      )?;
      start = base;
      caps.push(fill);
    }
    if let Some(data) = &o.custom_end_cap_data {
      let (base, fill) = custom_cap(
        &mut b,
        a,
        end,
        d.pen_width,
        data.parse_custom_end_cap().ok()?,
      )?;
      end = base;
      caps.push(fill);
    }
    line = BezPath::new();
    line.move_to(a);
    line.line_to(b);
  }
  if start != end {
    return None;
  }
  let cap = match start {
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
  let mut stroke = common::Stroke {
    width: Pt(d.pen_width),
    color: color(b.solid_color),
    cap: Some(cap),
    join: Some(join),
    ..Default::default()
  };
  if let Some(data) = &o.dashed_line_data {
    let lengths = &data.dashed_line_data;
    // A single PDF line cap must describe both endpoints and internal
    // dashes. Word subtracts the entire width for round dash caps.
    if lengths.is_empty()
      || !lengths.len().is_multiple_of(2)
      || !matches!(
        (cap, o.dashed_line_cap_type.unwrap_or(0)),
        (common::StrokeCap::Flat, 0) | (common::StrokeCap::Round, 2)
      )
    {
      return None;
    }
    let dash = stroke.dash_lengths(lengths, 1.0);
    if dash
      .iter()
      .any(|length| !length.0.is_finite() || length.0 <= 0.0)
    {
      return None;
    }
    stroke.dash = Some(dash);
  }
  let color = stroke.color;
  let shaft = shape(line, Fill::None, Some(stroke));
  if caps.is_empty() {
    return Some(shaft);
  }
  let mut items = vec![shaft];
  items.extend(
    caps
      .into_iter()
      .map(|cap| shape(cap, Fill::Solid(color), None)),
  );
  Some(group(items, Affine::IDENTITY, None, 1.0))
}

/// MS-EMFPLUS custom fill caps use the endpoint as their origin and the
/// line direction as their positive Y axis. The base inset shortens the
/// shaft independently of the fill path.
fn custom_cap(
  tip: &mut Point,
  other: Point,
  kind: i32,
  width: f32,
  object: EmfPlusCustomLineCapObject,
) -> Option<(i32, BezPath)> {
  if kind != EmfPlusLineCapType::Custom.raw() {
    return None;
  }
  let EmfPlusCustomLineCapData::Default(cap) = object.parse_cap_data().ok()? else {
    return None;
  };
  if cap.flags() != EmfPlusCustomLineCapDataFlags::FILL_PATH
    || cap.width_scale <= 0.0
    || cap.fill_hot_spot.x != 0.0
    || cap.fill_hot_spot.y != 0.0
  {
    return None;
  }
  let data = cap.parse_optional_data().ok()?.fill_path?;
  let fill = path(data.path_data.path()?)?;
  let direction = *tip - other;
  let length = direction.hypot();
  let scale = f64::from(width) * f64::from(cap.width_scale);
  let inset = f64::from(cap.base_inset) * scale;
  if !inset.is_finite() || inset < 0.0 || length <= inset {
    return None;
  }
  let axis = direction / length;
  let matrix = Affine::new([
    axis.y * scale,
    -axis.x * scale,
    axis.x * scale,
    axis.y * scale,
    tip.x,
    tip.y,
  ]);
  *tip -= axis * inset;
  Some((cap.base_cap_kind()?.raw(), matrix * fill))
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

// GDI+ records the Office sigma ramp as individual factors. Verify the
// samples and their spacing before reusing the shared 10-bit gamma ramp.
fn sigma_stops(
  f: &EmfPlusBlendFactors,
  first: EmfPlusArgb,
  last: EmfPlusArgb,
) -> Option<Vec<(f32, EmfPlusArgb)>> {
  let n = f.factors.len();
  if !matches!(n, 256 | 511) || f.positions.len() != n || first.alpha != 255 || last.alpha != 255 {
    return None;
  }
  let reversed = f.factors.first() == Some(&1.0);
  for (i, (&position, &factor)) in f.positions.iter().zip(&f.factors).enumerate() {
    let step = i.min(510 - i) as u8;
    let t = common::office_sigma_blend(step);
    let expected = if reversed { 1.0 - t } else { t };
    if !factor.is_finite()
      || !position.is_finite()
      || (position - i as f32 / (n - 1) as f32).abs() > f32::EPSILON
      || (factor - expected).abs() > f32::EPSILON
    {
      return None;
    }
  }
  let (a, b) = if reversed {
    (last, first)
  } else {
    (first, last)
  };
  Some(if n == 511 {
    vec![(0.0, a), (0.5, b), (1.0, a)]
  } else {
    vec![(0.0, a), (1.0, b)]
  })
}

pub(super) fn linear_gradient(
  paint: BezPath,
  b: &EmfPlusLinearGradientBrushData,
  world: Affine,
) -> Option<DisplayItem<'static>> {
  let supported = EmfPlusBrushDataFlags::TRANSFORM
    | EmfPlusBrushDataFlags::PRESET_COLORS
    | EmfPlusBrushDataFlags::BLEND_FACTORS_H
    | EmfPlusBrushDataFlags::IS_GAMMA_CORRECTED;
  if !supported.contains(b.flags()) || b.rect.width <= 0.0 {
    return None;
  }
  let data = b.parse_optional_data().ok()?;
  let gamma = b
    .flags()
    .contains(EmfPlusBrushDataFlags::IS_GAMMA_CORRECTED);
  let (stops, interpolation) = match data.blend_pattern {
    None if !gamma => (
      vec![(0.0, b.start_color), (1.0, b.end_color)],
      common::GradientInterpolation::default(),
    ),
    Some(EmfPlusBlendPattern::Colors(colors)) if !gamma => (
      colors.positions.into_iter().zip(colors.colors).collect(),
      common::GradientInterpolation::default(),
    ),
    Some(EmfPlusBlendPattern::Factors(f))
      if gamma
        && matches!(
          b.wrap_mode_kind()?,
          EmfPlusWrapMode::TileFlipX | EmfPlusWrapMode::TileFlipXY
        ) =>
    {
      (
        sigma_stops(&f, b.start_color, b.end_color)?,
        common::GradientInterpolation::PowerPointGammaSigma,
      )
    }
    _ => return None,
  };
  let brush = world * data.transform_matrix.map_or(Affine::IDENTITY, affine);
  if !brush.is_finite() || brush.determinant().abs() < f64::EPSILON {
    return None;
  }
  // The brush varies along its local x-axis. Map the normal of each
  // constant-color line by the inverse transpose, including shear.
  let inverse = brush.inverse();
  if b.wrap_mode_kind()? != EmfPlusWrapMode::Clamp {
    let range = (inverse * &paint).bounding_box();
    let left = if gamma {
      b.rect.x - b.rect.width
    } else {
      b.rect.x
    };
    // Both the brush and the path were independently rounded to FLOAT.
    // Bound their accumulated error in brush coordinates.
    // A rotated brush can subtract a large translation from its input.
    // Include both terms in the error bound, even for a narrow gradient.
    let [a, _, c, _, tx, _] = inverse.as_coeffs();
    let bounds = paint.bounding_box();
    let extent = a.abs() * bounds.x0.abs().max(bounds.x1.abs())
      + c.abs() * bounds.y0.abs().max(bounds.y1.abs())
      + tx.abs();
    let epsilon = f64::from(8.0 * f32::EPSILON) * extent.max(f64::from(b.rect.width));
    if range.x0 < f64::from(left) - epsilon
      || range.x1 > f64::from(b.rect.x + b.rect.width) + epsilon
    {
      return None;
    }
  }
  let [a, _, c, ..] = inverse.as_coeffs();
  let start = brush * Point::new(b.rect.x.into(), f64::from(b.rect.y + b.rect.height * 0.5));
  let end = start + kurbo::Vec2::new(a, c) * (f64::from(b.rect.width) / (a * a + c * c));
  let gradient = common::GradientFill {
    interpolation,
    reflect_linear_tile_for_pdf: gamma,
    stops: stops
      .into_iter()
      .map(|(position, argb)| common::GradientStop {
        position,
        color: color(argb),
        scheme: None,
      })
      .collect(),
    line: Some((
      common_point(start.x as f32, start.y as f32),
      common_point(end.x as f32, end.y as f32),
    )),
    ..Default::default()
  };
  Some(shape(paint, Fill::Gradient(gradient), None))
}

pub(super) fn path_gradient(
  paint: BezPath,
  b: &EmfPlusPathGradientBrushData,
  world: Affine,
  dpi: [f64; 2],
) -> Option<DisplayItem<'static>> {
  let tail = b.parse_tail_data().ok()?;
  let EmfPlusBoundaryData::Path(boundary) = tail.boundary_data? else {
    return None;
  };
  let boundary = path(boundary.path_data.path()?)?;
  let Some(ellipse) = ellipse_frame(&boundary) else {
    return polygon_gradient(
      paint,
      b,
      world,
      dpi,
      boundary,
      tail.optional_data.blend_pattern,
    );
  };
  let supported = EmfPlusBrushDataFlags::PATH
    | EmfPlusBrushDataFlags::TRANSFORM
    | EmfPlusBrushDataFlags::PRESET_COLORS;
  if !supported.contains(b.flags()) || b.wrap_mode_kind() != Some(EmfPlusWrapMode::Clamp) {
    return None;
  }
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
    1.0,
  ))
}

/// Word rasterizes a non-circular path brush within the original path.
/// Convert the device coordinates to points for the shared raster sampler,
/// then return the result to the surrounding metafile coordinate system.
fn polygon_gradient(
  paint: BezPath,
  b: &EmfPlusPathGradientBrushData,
  world: Affine,
  dpi: [f64; 2],
  boundary: BezPath,
  blend: Option<EmfPlusBlendPattern>,
) -> Option<DisplayItem<'static>> {
  let &[edge] = b.surrounding_colors.as_slice() else {
    return None;
  };
  let flags = b.flags();
  let base = EmfPlusBrushDataFlags::PATH;
  let sigma =
    base | EmfPlusBrushDataFlags::BLEND_FACTORS_H | EmfPlusBrushDataFlags::IS_GAMMA_CORRECTED;
  let center = b.center_color;
  let interpolation = match blend {
    None if flags == base && b.wrap_mode_kind()? == EmfPlusWrapMode::Clamp => {
      common::GradientInterpolation::LinearSrgb
    }
    Some(EmfPlusBlendPattern::Factors(f))
      if flags == sigma && f.factors.len() == 256 && f.factors.first() == Some(&0.0) =>
    {
      sigma_stops(&f, edge, center)?;
      common::GradientInterpolation::PowerPointGammaSigma
    }
    _ => return None,
  };
  if dpi.iter().any(|v| !v.is_finite() || *v <= 0.0) || world.determinant().abs() < f64::EPSILON {
    return None;
  }
  let boundary_box = boundary.bounding_box();
  if boundary_box.area() <= 0.0 {
    return None;
  }
  let local = world.inverse() * &paint;
  let matches_rect = |path: &BezPath| {
    let bounds = path.bounding_box();
    // A four-sided path must fill its own bounds and match the brush
    // on all four edges, up to rounding of the original FLOATs.
    let tolerance = f64::from(8. * f32::EPSILON);
    path.elements().len() == 5
      && (path.area().abs() - bounds.area()).abs() <= bounds.area() * tolerance
      && bounds.union(boundary_box).area() - bounds.intersect(boundary_box).area()
        <= boundary_box.area() * tolerance
  };
  let kind = if world * &boundary == paint {
    common::GradientPathKind::Shape
  } else if matches_rect(&boundary) && matches_rect(&local) {
    common::GradientPathKind::Rectangle
  } else {
    return None;
  };
  let point_scale = Affine::scale_non_uniform(72.0 / dpi[0], 72.0 / dpi[1]);
  let point_path = point_scale * paint;
  let brush = point_scale
    * world
    * Affine::translate(boundary_box.origin().to_vec2())
    * Affine::scale_non_uniform(boundary_box.width(), boundary_box.height());
  if !brush.is_finite() || brush.determinant().abs() < f64::EPSILON {
    return None;
  }
  let [m11, m12, m21, m22, dx, dy] = brush.as_coeffs().map(|x| x as f32);
  let relative = |value: f32, start: f64, size: f64| {
    let p = ((f64::from(value) - start) / size) as f32;
    (-f32::EPSILON..=1. + f32::EPSILON)
      .contains(&p)
      .then(|| p.clamp(0., 1.))
  };
  let x = relative(b.center_point.x, boundary_box.x0, boundary_box.width())?;
  let y = relative(b.center_point.y, boundary_box.y0, boundary_box.height())?;
  let gradient = common::GradientFill {
    stops: [(0., center), (1., edge)]
      .into_iter()
      .map(|(position, c)| common::GradientStop {
        position,
        color: color(c),
        scheme: None,
      })
      .collect(),
    interpolation,
    path: Some(common::GradientPath {
      kind,
      context: common::GradientPathContext::DrawingObject,
      fill_to: common::RelativeRect {
        left: x,
        top: y,
        right: 1. - x,
        bottom: 1. - y,
      },
      transform: common::Transform {
        m11,
        m12,
        m21,
        m22,
        dx: Pt(dx),
        dy: Pt(dy),
      },
      mirror_tile: false,
    }),
    ..Default::default()
  };
  Some(group(
    vec![shape(point_path, Fill::Gradient(gradient), None)],
    point_scale.inverse(),
    None,
    1.,
  ))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn sigma_requires_both_sample_locations_and_values() {
    let black = EmfPlusArgb {
      red: 0,
      green: 0,
      blue: 0,
      alpha: 255,
    };
    let red = EmfPlusArgb { red: 255, ..black };
    let mut samples = EmfPlusBlendFactors {
      positions: (0..=255).map(|i| i as f32 / 255.).collect(),
      factors: (0..=255).map(common::office_sigma_blend).collect(),
      trailing_data: Vec::new(),
    };
    assert_eq!(
      sigma_stops(&samples, black, red).unwrap(),
      [(0., black), (1., red)]
    );
    samples.positions[1] = 0.;
    assert!(sigma_stops(&samples, black, red).is_none());
    samples.positions[1] = 1. / 255.;
    samples.factors[50] += 0.001;
    assert!(sigma_stops(&samples, black, red).is_none());
  }
}
