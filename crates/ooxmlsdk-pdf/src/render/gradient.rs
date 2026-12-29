use ooxmlsdk_layout::common;

pub(super) fn stops_for_pdf(
  gradient: &common::GradientFill<'static>,
) -> Vec<common::GradientStop<'static>> {
  let mut stops = common::resolve_gradient_stops(gradient);
  if gradient.opaque_for_pdf {
    for stop in &mut stops {
      stop.color.a = u8::MAX;
    }
  }
  stops
}

/// A radial brush uses one ramp. A linear brush adds a reflected copy whose
/// last sample and the visible interval’s first sample both carry its start color.
pub(super) fn powerpoint_sigma_stops(
  gradient: &common::GradientFill<'static>,
) -> Option<Vec<common::GradientStop<'static>>> {
  if gradient.interpolation != common::GradientInterpolation::PowerPointGammaSigma
    || gradient.stops.iter().any(|stop| stop.color.a != 255)
  {
    return None;
  }
  let (start, end, symmetric) = match gradient.stops.as_slice() {
    [a, b] if a.position == 0.0 && b.position == 1.0 => (a.color, b.color, false),
    [a, b, c]
      if gradient.path.is_none()
        && a.position == 0.0
        && b.position == 0.5
        && c.position == 1.0
        && a.color == c.color =>
    {
      (a.color, b.color, true)
    }
    _ => return None,
  };
  let sample =
    emfsdk_render::gamma_corrected_blend([start.r, start.g, start.b], [end.r, end.g, end.b]);
  let ramp: [common::Color; 256] = std::array::from_fn(|i| {
    let [r, g, b] = sample(common::office_sigma_blend(i as u8));
    common::Color { r, g, b, a: 255 }
  });
  if gradient.path.is_some() {
    return Some(
      ramp
        .into_iter()
        .enumerate()
        .map(|(i, color)| common::GradientStop {
          position: i as f32 / 255.0,
          color,
          scheme: None,
        })
        .collect(),
    );
  }
  // A symmetric three-stop brush has one shared middle sample, giving 511
  // colors in each interval. A simple two-stop brush has 256.
  let count = if symmetric { 511 } else { 256 };
  Some(
    (0..2 * count)
      .map(|i| {
        let j = if i < count { count - 1 - i } else { i - count };
        let index = if j > 255 { 510 - j } else { j };
        common::GradientStop {
          position: i as f32 / (2 * count - 1) as f32,
          color: ramp[index],
          scheme: None,
        }
      })
      .collect(),
  )
}

pub(super) fn linear_line(
  bounds: common::Rect,
  angle_degrees: Option<f32>,
  scaled: bool,
) -> (common::Point, common::Point) {
  let angle = angle_degrees.unwrap_or(0.0).to_radians();
  let mut direction_x = angle.cos();
  let mut direction_y = angle.sin();
  if scaled {
    direction_x *= bounds.size.width.0;
    direction_y *= bounds.size.height.0;
  }
  let length = direction_x.hypot(direction_y).max(f32::EPSILON);
  direction_x /= length;
  direction_y /= length;
  let half_span =
    (direction_x.abs() * bounds.size.width.0 + direction_y.abs() * bounds.size.height.0) / 2.0;
  let center_x = bounds.origin.x.0 + bounds.size.width.0 / 2.0;
  let center_y = bounds.origin.y.0 + bounds.size.height.0 / 2.0;
  (
    common::Point {
      x: common::Pt(center_x - direction_x * half_span),
      y: common::Pt(center_y - direction_y * half_span),
    },
    common::Point {
      x: common::Pt(center_x + direction_x * half_span),
      y: common::Pt(center_y + direction_y * half_span),
    },
  )
}
