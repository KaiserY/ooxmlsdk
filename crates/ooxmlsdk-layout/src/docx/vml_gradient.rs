//! Word legacy shape brushes, transformed color planes and native sigma samples.
use super::common;
use crate::common::drawingml_gradient;

pub(super) fn page_aligned_line(
  angle: Option<f32>,
  bounds: kurbo::Rect,
) -> Option<(common::Point, common::Point)> {
  transformed_line(
    angle,
    kurbo::Affine::scale_non_uniform(bounds.width(), bounds.height())
      .then_translate((bounds.x0, bounds.y0).into()),
  )
}

pub(super) fn transformed_line(
  angle: Option<f32>,
  transform: kurbo::Affine,
) -> Option<(common::Point, common::Point)> {
  if !transform.determinant().is_finite() || transform.determinant().abs() < f64::EPSILON {
    return None;
  }
  let (sin, cos) = f64::from(angle.unwrap_or_default()).to_radians().sin_cos();
  let [a, b, c, d, _, _] = transform.inverse().as_coeffs();
  // A scalar linear color field transforms by the inverse transpose.
  let normal = kurbo::Vec2::new(a * cos + b * sin, c * cos + d * sin);
  let magnitude = normal.hypot();
  if magnitude <= f64::EPSILON {
    return None;
  }
  let direction = normal / magnitude;
  let [a, b, c, d, _, _] = transform.as_coeffs();
  let span = (direction.dot(kurbo::Vec2::new(a, b)).abs()
    + direction.dot(kurbo::Vec2::new(c, d)).abs())
    * 0.5;
  let center = transform * kurbo::Point::new(0.5, 0.5);
  let point = |p: kurbo::Point| common::Point {
    x: common::Pt(p.x as f32),
    y: common::Pt(p.y as f32),
  };
  Some((
    point(center - direction * span),
    point(center + direction * span),
  ))
}

pub(super) fn resolve_radial_endpoints(
  gradient: &mut common::GradientFill<'static>,
  method: Option<super::v::FillMethodValues>,
) {
  use super::v::FillMethodValues;
  let [start, end] = gradient.stops.as_slice() else {
    return;
  };
  let linear = method == Some(FillMethodValues::Linear);
  if !linear
    && (matches!(
      method,
      Some(FillMethodValues::None | FillMethodValues::Sigma)
    ) || start.color.a == end.color.a)
  {
    return;
  }
  // The GDI+ shape brush gamma-corrects the transparency channel together
  // with RGB. Keep this distinct from DrawingML's linear alpha ramp.
  let (start, end) = (start.color, end.color);
  gradient.stops = (0..=64)
    .map(|i| {
      let t = i as f32 / 64.0;
      let blend = if linear {
        t
      } else {
        drawingml_gradient::office_sigma_blend((t * 255.0).round() as u8)
      };
      let mut color = drawingml_gradient::gamma_correct_color(start, end, blend);
      color.a = drawingml_gradient::gamma_correct_channel(start.a, end.a, blend);
      common::GradientStop {
        position: t,
        color,
        scheme: None,
      }
    })
    .collect();
  gradient.interpolation = common::GradientInterpolation::LinearSrgb;
}

pub(super) fn resolve_sigma_profile(gradient: &mut common::GradientFill<'static>) {
  let gamma = match gradient.interpolation {
    common::GradientInterpolation::PowerPointGammaSigma => true,
    common::GradientInterpolation::SigmaSrgb => false,
    _ => return,
  };
  if gradient.stops.len() < 2 {
    return;
  }
  let mut resolved = Vec::with_capacity((gradient.stops.len() - 1) * 255 + 1);
  for pair in gradient.stops.windows(2) {
    for step in 0..255 {
      let blend = drawingml_gradient::office_sigma_blend(step);
      let color = if gamma {
        drawingml_gradient::gamma_correct_color(pair[0].color, pair[1].color, blend)
      } else {
        drawingml_gradient::sample(
          &[
            common::GradientStop {
              position: 0.0,
              color: pair[0].color,
              scheme: None,
            },
            common::GradientStop {
              position: 1.0,
              color: pair[1].color,
              scheme: None,
            },
          ],
          blend,
        )
      };
      resolved.push(common::GradientStop {
        position: pair[0].position + (pair[1].position - pair[0].position) * step as f32 / 255.0,
        color,
        scheme: None,
      });
    }
  }
  resolved.push(gradient.stops.last().unwrap().clone());
  gradient.stops = resolved;
  gradient.interpolation = common::GradientInterpolation::LinearSrgb;
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn vml_sigma_keeps_precision_until_final_channels() {
    let red = common::Color {
      r: 255,
      g: 0,
      b: 0,
      a: 255,
    };
    let green = common::Color {
      r: 0,
      g: 128,
      b: 0,
      a: 255,
    };
    let mut gradient = common::GradientFill {
      stops: vec![
        common::GradientStop {
          position: 0.0,
          color: red,
          scheme: None,
        },
        common::GradientStop {
          position: 1.0,
          color: green,
          scheme: None,
        },
      ],
      interpolation: common::GradientInterpolation::PowerPointGammaSigma,
      ..common::GradientFill::default()
    };
    resolve_sigma_profile(&mut gradient);
    assert_eq!(gradient.stops.len(), 256);
    for (index, rgb) in [
      (0, [255, 0, 0]),
      (63, [238, 52, 0]),
      (127, [187, 93, 0]),
      (128, [186, 94, 0]),
      (255, [0, 128, 0]),
    ] {
      let color = gradient.stops[index].color;
      for (actual, expected) in [color.r, color.g, color.b].into_iter().zip(rgb) {
        assert!(actual.abs_diff(expected) <= 1);
      }
    }
    assert_eq!(
      gradient.interpolation,
      common::GradientInterpolation::LinearSrgb
    );
  }

  #[test]
  fn vml_linear_color_planes_follow_nonsquare_hosts() {
    for (width, height, angle, expected) in [
      (204.0, 155.8, 60.0, [148.139, 30.526, 238.861, 236.274]),
      (204.0, 155.8, 45.0, [118.347, 35.003, 268.653, 231.803]),
      (408.0, 155.8, 60.0, [269.671, 16.219, 321.329, 250.581]),
      (123.0, 92.28, 45.0, [108.702, 42.595, 197.298, 160.685]),
    ] {
      let transform =
        kurbo::Affine::scale_non_uniform(width, height).then_translate((91.5, 55.5).into());
      let (a, b) = transformed_line(Some(angle), transform).unwrap();
      for (actual, expected) in [a.x.0, a.y.0, b.x.0, b.y.0].into_iter().zip(expected) {
        assert!(
          (actual - expected).abs() < 0.02,
          "{width}x{height}: {actual} != {expected}"
        );
      }
    }
  }
}
