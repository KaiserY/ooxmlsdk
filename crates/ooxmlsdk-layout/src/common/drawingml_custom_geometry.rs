use std::collections::HashMap;

use kurbo::{Affine, Arc, BezPath, ParamCurve};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

#[cfg(test)]
use crate::common::PathCommand;
use crate::common::{DrawingPath, DrawingPathFillMode};

use super::drawingml_geometry::{
  append_transformed_arc, append_transformed_quadrant_arc, append_transformed_word_art_arc,
  append_transformed_word_shape_arc, bez_path_commands,
};

#[derive(Clone, Copy)]
pub(crate) enum ArcSubdivision {
  Adaptive,
  EqualQuadrants,
  CompleteQuarterTurns,
  PowerPointWordArt,
  PowerPointEnvelope,
}

/// ECMA-376 Part 1 §20.1.9.22: the text rectangle uses the shape's EMU
/// coordinate system, independently of any individual path's viewport.
pub(crate) fn text_rectangle(
  geometry: &a::CustomGeometry,
  width_emu: f64,
  height_emu: f64,
) -> Option<kurbo::Rect> {
  let rect = geometry.rectangle.as_ref()?;
  if width_emu <= 0.0 || height_emu <= 0.0 || !width_emu.is_finite() || !height_emu.is_finite() {
    return None;
  }
  let guides = evaluate_guides(geometry, width_emu, height_emu)?;
  let [left, top, right, bottom] = [&rect.left, &rect.top, &rect.right, &rect.bottom]
    .map(|value| coordinate(value, &guides, width_emu, height_emu));
  let rect = kurbo::Rect::new(left?, top?, right?, bottom?);
  (rect.is_finite() && rect.x1 >= rect.x0 && rect.y1 >= rect.y0).then_some(rect)
}

/// Lowers DrawingML custom-geometry paths into page-space commands.
///
/// ECMA-376 gives each `a:path` its own coordinate space through `w` and `h`.
/// Guides are evaluated in that space, then points are scaled into the shape
/// frame. Unsupported commands reject the custom path as a unit so callers can
/// retain their existing conservative fallback.
pub(crate) fn paths(
  geometry: &a::CustomGeometry,
  left: f32,
  top: f32,
  width: f32,
  height: f32,
) -> Option<Vec<DrawingPath>> {
  paths_with_source_viewport(geometry, left, top, width, height, None)
}

/// Use the original shape frame when the path omits an independent viewport.
pub(crate) fn paths_with_source_viewport(
  geometry: &a::CustomGeometry,
  left: f32,
  top: f32,
  width: f32,
  height: f32,
  source_viewport: Option<(f64, f64)>,
) -> Option<Vec<DrawingPath>> {
  paths_with_arc_subdivision(
    geometry,
    f64::from(left),
    f64::from(top),
    f64::from(width),
    f64::from(height),
    ArcSubdivision::Adaptive,
    source_viewport,
  )
}

/// Office shapes and circular SmartArt connectors use complete quarter turns followed by the remainder.
pub(crate) fn paths_with_quarter_turn_arcs(
  geometry: &a::CustomGeometry,
  left: f32,
  top: f32,
  width: f32,
  height: f32,
) -> Option<Vec<DrawingPath>> {
  paths_with_arc_subdivision(
    geometry,
    f64::from(left),
    f64::from(top),
    f64::from(width),
    f64::from(height),
    ArcSubdivision::CompleteQuarterTurns,
    None,
  )
}

pub(super) fn paths_with_arc_subdivision(
  geometry: &a::CustomGeometry,
  left: f64,
  top: f64,
  width: f64,
  height: f64,
  arc_subdivision: ArcSubdivision,
  source_viewport: Option<(f64, f64)>,
) -> Option<Vec<DrawingPath>> {
  let mut paths = Vec::with_capacity(geometry.path_list.path.len());
  let envelope = matches!(arc_subdivision, ArcSubdivision::PowerPointEnvelope);
  let word_art = envelope || matches!(arc_subdivision, ArcSubdivision::PowerPointWordArt);
  let (source_width, source_height) = if word_art {
    (65_536.0, 65_536.0)
  } else {
    source_viewport.unwrap_or((width, height))
  };
  for path in &geometry.path_list.path {
    let mut output = BezPath::new();
    let viewport_width = path
      .width
      .map(|value| value.to_emu() as f64)
      .filter(|value| *value > 0.0)
      .unwrap_or(source_width);
    let viewport_height = path
      .height
      .map(|value| value.to_emu() as f64)
      .filter(|value| *value > 0.0)
      .unwrap_or(source_height);
    if viewport_width < 0.0
      || viewport_height < 0.0
      || !viewport_width.is_finite()
      || !viewport_height.is_finite()
    {
      return None;
    }
    let guides = evaluate_guides(geometry, viewport_width, viewport_height)?;
    // With no independent path viewport, coordinates already inhabit the
    // shape frame. A horizontal/vertical connector legally has a zero extent
    // on one axis; its identity mapping must not become 0/0 or reject the
    // entire path. An explicit positive viewport still scales to zero when
    // its destination axis collapses. Do not invent a nonzero guide extent.
    let map_coordinates = Affine::new([
      if viewport_width == 0.0 {
        1.0
      } else {
        width / viewport_width
      },
      0.0,
      0.0,
      if viewport_height == 0.0 {
        1.0
      } else {
        height / viewport_height
      },
      left,
      top,
    ]);
    let point_coordinates = |point: &a::Point| -> Option<(f64, f64)> {
      let x = coordinate(&point.x, &guides, viewport_width, viewport_height)?;
      let y = coordinate(&point.y, &guides, viewport_width, viewport_height)?;
      Some(if envelope {
        (x.round(), y.round())
      } else {
        (x, y)
      })
    };
    let mut current = None::<(f64, f64)>;
    for choice in &path.path_choice {
      match choice {
        a::PathChoice::CloseShapePath => {
          // Office ends the subpath at close. A following segment must start
          // with moveTo, or the host omits this custom geometry.
          current.take()?;
          output.close_path();
        }
        a::PathChoice::MoveTo(move_to) => {
          let point = point_coordinates(&move_to.point)?;
          let point = if word_art {
            (point.0.round(), point.1.round())
          } else {
            point
          };
          output.move_to(map_coordinates * kurbo::Point::new(point.0, point.1));
          current = Some(point);
        }
        a::PathChoice::LineTo(line_to) => {
          current?;
          let point = point_coordinates(&line_to.point)?;
          output.line_to(map_coordinates * kurbo::Point::new(point.0, point.1));
          current = Some(point);
        }
        a::PathChoice::QuadraticBezierCurveTo(curve) => {
          let [control, end] = curve.point.as_slice() else {
            return None;
          };
          let control = point_coordinates(control)?;
          let end = point_coordinates(end)?;
          current?;
          output.quad_to(
            map_coordinates * kurbo::Point::new(control.0, control.1),
            map_coordinates * kurbo::Point::new(end.0, end.1),
          );
          current = Some(end);
        }
        a::PathChoice::CubicBezierCurveTo(curve) => {
          let [control1, control2, end] = curve.point.as_slice() else {
            return None;
          };
          let control1 = point_coordinates(control1)?;
          let control2 = point_coordinates(control2)?;
          let end = point_coordinates(end)?;
          current?;
          output.curve_to(
            map_coordinates * kurbo::Point::new(control1.0, control1.1),
            map_coordinates * kurbo::Point::new(control2.0, control2.1),
            map_coordinates * kurbo::Point::new(end.0, end.1),
          );
          current = Some(end);
        }
        a::PathChoice::ArcTo(arc) => {
          let start = current?;
          let radius_x = coordinate(&arc.width_radius, &guides, viewport_width, viewport_height)?;
          let radius_y = coordinate(&arc.height_radius, &guides, viewport_width, viewport_height)?;
          let start_angle = coordinate(&arc.start_angle, &guides, viewport_width, viewport_height)?;
          let sweep_angle = coordinate(&arc.swing_angle, &guides, viewport_width, viewport_height)?;
          if radius_x < 0.0
            || radius_y < 0.0
            || !radius_x.is_finite()
            || !radius_y.is_finite()
            || !start_angle.is_finite()
            || !sweep_angle.is_finite()
          {
            return None;
          }
          if radius_x == 0.0 || radius_y == 0.0 {
            // Preset adjustments may legally pin an arc radius to zero. The
            // arc then degenerates to its analytically derived endpoint;
            // rejecting it would discard the complete surrounding shape.
            let end = drawingml_arc_endpoint(start, radius_x, radius_y, start_angle, sweep_angle);
            if end != start {
              output.line_to(map_coordinates * kurbo::Point::new(end.0, end.1));
            }
            current = Some(end);
            continue;
          }
          if word_art {
            let end = if envelope {
              append_envelope_arc(
                &mut output,
                start.into(),
                kurbo::Vec2::new(radius_x.round(), radius_y.round()),
                angle_radians(start_angle),
                angle_radians(sweep_angle),
                map_coordinates,
              )?
            } else {
              append_transformed_word_art_arc(
                &mut output,
                start.into(),
                kurbo::Vec2::new(radius_x, radius_y),
                angle_radians(start_angle),
                angle_radians(sweep_angle),
                map_coordinates,
              )
            };
            current = Some((end.x, end.y));
            continue;
          }
          let arc = drawingml_arc(start, radius_x, radius_y, start_angle, sweep_angle)?;
          let end = arc.eval(1.0);
          match arc_subdivision {
            ArcSubdivision::Adaptive => append_transformed_arc(&mut output, arc, map_coordinates),
            ArcSubdivision::EqualQuadrants => {
              append_transformed_quadrant_arc(&mut output, arc, map_coordinates);
            }
            ArcSubdivision::CompleteQuarterTurns => {
              append_transformed_word_shape_arc(&mut output, arc, map_coordinates);
            }
            ArcSubdivision::PowerPointWordArt | ArcSubdivision::PowerPointEnvelope => {
              unreachable!()
            }
          }
          current = Some((end.x, end.y));
        }
      }
    }
    if !output.is_empty() {
      paths.push(DrawingPath {
        commands: bez_path_commands(output),
        fill_mode: path
          .fill
          .map(drawing_path_fill_mode)
          .unwrap_or(DrawingPathFillMode::Normal),
        stroke: path.stroke.as_ref().is_none_or(|value| value.as_bool()),
        extrusion_allowed: path
          .extrusion_ok
          .as_ref()
          .is_none_or(|value| value.as_bool()),
      });
    }
  }
  (!paths.is_empty()).then_some(paths)
}

/// Compatibility adapter for hosts that still paint one flattened geometry.
///
/// Historically those hosts ignored `fill="none"` paths, so retain that
/// behavior until they migrate to [`paths`] and can apply per-path paint.
#[cfg(test)]
fn path_commands(
  geometry: &a::CustomGeometry,
  left: f32,
  top: f32,
  width: f32,
  height: f32,
) -> Option<Vec<PathCommand>> {
  let commands = paths(geometry, left, top, width, height)?
    .into_iter()
    .filter(|path| path.fill_mode != DrawingPathFillMode::None)
    .flat_map(|path| path.commands)
    .collect::<Vec<_>>();
  (!commands.is_empty()).then_some(commands)
}

fn drawing_path_fill_mode(value: a::PathFillModeValues) -> DrawingPathFillMode {
  match value {
    a::PathFillModeValues::None => DrawingPathFillMode::None,
    a::PathFillModeValues::Norm => DrawingPathFillMode::Normal,
    a::PathFillModeValues::Lighten => DrawingPathFillMode::Lighten,
    a::PathFillModeValues::LightenLess => DrawingPathFillMode::LightenLess,
    a::PathFillModeValues::Darken => DrawingPathFillMode::Darken,
    a::PathFillModeValues::DarkenLess => DrawingPathFillMode::DarkenLess,
  }
}

/// ECMA-376 Part 1 §20.1.9.4 anchors the ellipse at the current pen position
/// and measures both ray angles clockwise in 60,000ths of a degree. A ray
/// angle is not the parametric angle of a non-circular ellipse: convert both
/// ends before handing the analytical arc to Kurbo's cubic approximation.
// GEL constructs each cubic around the angular midpoint of the arc and
// starts the next one at its FLOAT endpoint in the 65536-unit viewport.
// The final few bits affect the number of distance samples in a closed ring.
fn append_envelope_arc(
  path: &mut BezPath,
  mut current: kurbo::Point,
  radii: kurbo::Vec2,
  start: f64,
  sweep: f64,
  transform: Affine,
) -> Option<kurbo::Point> {
  use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, FRAC_PI_4, TAU};
  if radii.x <= 0.0 || radii.y <= 0.0 {
    return None;
  }
  let parameter = |a: f64| drawingml_ellipse_parameter_angle(a.rem_euclid(TAU), radii.x, radii.y);
  let mut angle = parameter(start);
  let direction = sweep.signum();
  let mut remaining = if sweep.abs() >= TAU {
    TAU
  } else {
    ((parameter(start + sweep) - angle) * direction).rem_euclid(TAU)
  };
  let float = |p: kurbo::Point| kurbo::Point::new(f64::from(p.x as f32), f64::from(p.y as f32));
  for _ in 0..4 {
    if remaining <= 1e-12 {
      break;
    }
    let step = remaining.min(FRAC_PI_2);
    let half = step * 0.5;
    let mid = angle + direction * half;
    let (s, c) = if mid.abs() == FRAC_PI_4 {
      (FRAC_1_SQRT_2.copysign(mid), FRAC_1_SQRT_2)
    } else {
      mid.sin_cos()
    };
    let radial = kurbo::Vec2::new(c * radii.x, s * radii.y);
    let tangent = kurbo::Vec2::new(-s * radii.x, c * radii.y) * direction;
    // Use the exact diagonal for quarter turns. Direct sine avoids
    // cancellation in the half-angle identity for short residual arcs.
    let (sin, cos) = if step == FRAC_PI_2 {
      (FRAC_1_SQRT_2, FRAC_1_SQRT_2)
    } else if step > FRAC_PI_4 {
      (((1.0 - step.cos()) * 0.5).sqrt(), half.cos())
    } else {
      half.sin_cos()
    };
    let center = current - (radial * cos - tangent * sin);
    let along = (4.0 - cos) / 3.0;
    let across = (3.0 - cos) * sin / (3.0 * cos + 3.0);
    let first = float(center + (radial * along - tangent * across));
    let second = float(center + (radial * along + tangent * across));
    current = float(center + (radial * cos + tangent * sin));
    path.curve_to(transform * first, transform * second, transform * current);
    angle += direction * FRAC_PI_2;
    remaining -= step;
  }
  Some(current)
}

fn drawingml_arc(
  start: (f64, f64),
  radius_x: f64,
  radius_y: f64,
  start_angle: f64,
  sweep_angle: f64,
) -> Option<Arc> {
  if radius_x <= 0.0
    || radius_y <= 0.0
    || !radius_x.is_finite()
    || !radius_y.is_finite()
    || !start_angle.is_finite()
    || !sweep_angle.is_finite()
  {
    return None;
  }

  let start_radians = angle_radians(start_angle);
  let sweep_radians = angle_radians(sweep_angle);
  let start_parameter = drawingml_ellipse_parameter_angle(start_radians, radius_x, radius_y);
  let parameter_sweep =
    drawingml_ellipse_parameter_sweep(start_radians, sweep_radians, radius_x, radius_y);
  Some(Arc::new(
    (
      start.0 - radius_x * start_parameter.cos(),
      start.1 - radius_y * start_parameter.sin(),
    ),
    (radius_x, radius_y),
    start_parameter,
    parameter_sweep,
    0.0,
  ))
}

fn drawingml_ellipse_parameter_angle(view_angle: f64, radius_x: f64, radius_y: f64) -> f64 {
  (radius_x * view_angle.sin()).atan2(radius_y * view_angle.cos())
}

fn drawingml_ellipse_parameter_sweep(
  start_view_angle: f64,
  view_sweep: f64,
  radius_x: f64,
  radius_y: f64,
) -> f64 {
  let full_turns = (view_sweep / std::f64::consts::TAU).trunc();
  let remainder = view_sweep - full_turns * std::f64::consts::TAU;
  if remainder == 0.0 {
    return full_turns * std::f64::consts::TAU;
  }

  let start = drawingml_ellipse_parameter_angle(start_view_angle, radius_x, radius_y);
  let end = drawingml_ellipse_parameter_angle(start_view_angle + remainder, radius_x, radius_y);
  let delta = if remainder > 0.0 {
    (end - start).rem_euclid(std::f64::consts::TAU)
  } else {
    -((start - end).rem_euclid(std::f64::consts::TAU))
  };
  full_turns * std::f64::consts::TAU + delta
}

fn drawingml_arc_endpoint(
  start: (f64, f64),
  radius_x: f64,
  radius_y: f64,
  start_angle: f64,
  sweep_angle: f64,
) -> (f64, f64) {
  let start_radians = angle_radians(start_angle);
  let end_radians = start_radians + angle_radians(sweep_angle);
  let center_x = start.0 - radius_x * start_radians.cos();
  let center_y = start.1 - radius_y * start_radians.sin();
  (
    center_x + radius_x * end_radians.cos(),
    center_y + radius_y * end_radians.sin(),
  )
}

fn evaluate_guides(
  geometry: &a::CustomGeometry,
  width: f64,
  height: f64,
) -> Option<HashMap<String, f64>> {
  let mut guides = HashMap::new();
  for guide in geometry
    .adjust_value_list
    .iter()
    .flat_map(|list| &list.shape_guide)
    .chain(
      geometry
        .shape_guide_list
        .iter()
        .flat_map(|list| &list.shape_guide),
    )
  {
    let value = formula(&guide.formula, &guides, width, height)?;
    guides.insert(guide.name.clone(), value);
  }
  Some(guides)
}

fn formula(formula: &str, guides: &HashMap<String, f64>, width: f64, height: f64) -> Option<f64> {
  let tokens = formula.split_ascii_whitespace().collect::<Vec<_>>();
  let value = |index: usize| coordinate(tokens.get(index)?, guides, width, height);
  match *tokens.first()? {
    "val" => value(1),
    "*/" => safe_div(value(1)? * value(2)?, value(3)?),
    "+-" => Some(value(1)? + value(2)? - value(3)?),
    "+/" => safe_div(value(1)? + value(2)?, value(3)?),
    "?:" => Some(if value(1)? > 0.0 {
      value(2)?
    } else {
      value(3)?
    }),
    "abs" => Some(value(1)?.abs()),
    "at2" => Some(value(2)?.atan2(value(1)?).to_degrees() * 60_000.0),
    "cat2" => Some(value(1)? * value(3)?.atan2(value(2)?).cos()),
    "cos" => Some(value(1)? * angle_radians(value(2)?).cos()),
    "max" => Some(value(1)?.max(value(2)?)),
    "min" => Some(value(1)?.min(value(2)?)),
    "mod" => Some((value(1)?.powi(2) + value(2)?.powi(2) + value(3)?.powi(2)).sqrt()),
    "pin" => {
      let minimum = value(1)?;
      let maximum = value(3)?;
      Some(value(2)?.clamp(minimum.min(maximum), minimum.max(maximum)))
    }
    "sat2" => Some(value(1)? * value(3)?.atan2(value(2)?).sin()),
    "sin" => Some(value(1)? * angle_radians(value(2)?).sin()),
    "sqrt" => Some(value(1)?.max(0.0).sqrt()),
    "tan" => Some(value(1)? * angle_radians(value(2)?).tan()),
    _ => None,
  }
}

fn safe_div(numerator: f64, denominator: f64) -> Option<f64> {
  (denominator.abs() > f64::EPSILON).then_some(numerator / denominator)
}

fn angle_radians(value: f64) -> f64 {
  (value / 60_000.0).to_radians()
}

fn coordinate(value: &str, guides: &HashMap<String, f64>, width: f64, height: f64) -> Option<f64> {
  if let Ok(value) = value.parse::<f64>() {
    return Some(value);
  }
  if let Some(value) = guides.get(value) {
    return Some(*value);
  }
  let short_side = width.min(height);
  let long_side = width.max(height);
  match value {
    "l" | "t" => Some(0.0),
    "r" | "w" => Some(width),
    "b" | "h" => Some(height),
    "hc" => Some(width / 2.0),
    "vc" => Some(height / 2.0),
    "ss" => Some(short_side),
    "ls" => Some(long_side),
    "cd2" => Some(10_800_000.0),
    "cd3" => Some(7_200_000.0),
    "cd4" => Some(5_400_000.0),
    "cd8" => Some(2_700_000.0),
    "3cd4" => Some(16_200_000.0),
    "3cd8" => Some(8_100_000.0),
    "5cd8" => Some(13_500_000.0),
    "7cd8" => Some(18_900_000.0),
    _ => divided_builtin(value, "wd", width)
      .or_else(|| divided_builtin(value, "hd", height))
      .or_else(|| divided_builtin(value, "ssd", short_side)),
  }
}

fn divided_builtin(value: &str, prefix: &str, base: f64) -> Option<f64> {
  let divisor = value.strip_prefix(prefix)?.parse::<f64>().ok()?;
  safe_div(base, divisor)
}

#[cfg(test)]
mod tests {
  use std::collections::HashMap;

  use kurbo::ParamCurve;
  use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

  use super::{
    drawingml_arc, formula, path_commands, paths, paths_with_source_viewport, text_rectangle,
  };
  use crate::common::{DrawingPathFillMode, PathCommand, Point, Pt};

  #[test]
  fn text_rectangle_uses_shape_extents_and_absolute_emu_not_path_viewport() {
    let mut geometry: a::CustomGeometry = r#"<a:custGeom xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:gdLst><a:gd name="edge" fmla="*/ w 3 4"/></a:gdLst><a:rect l="12700" t="hd4" r="edge" b="h"/><a:pathLst><a:path w="10" h="20"/></a:pathLst></a:custGeom>"#.parse().unwrap();
    assert_eq!(
      text_rectangle(&geometry, 127000.0, 254000.0),
      Some(kurbo::Rect::new(12700.0, 63500.0, 95250.0, 254000.0))
    );
    geometry.path_list.path.clear();
    assert_eq!(
      text_rectangle(&geometry, 254000.0, 508000.0),
      Some(kurbo::Rect::new(12700.0, 127000.0, 190500.0, 508000.0))
    );
    for (w, h) in [(0.0, 100.0), (100.0, 0.0), (-1.0, 100.0), (f64::NAN, 100.0)] {
      assert!(text_rectangle(&geometry, w, h).is_none());
    }
    geometry.rectangle.as_mut().unwrap().left = "missingGuide".into();
    assert!(text_rectangle(&geometry, 127000.0, 254000.0).is_none());
    assert!(text_rectangle(&a::CustomGeometry::default(), 100.0, 200.0).is_none());
  }

  #[test]
  fn scales_custom_path_coordinates_into_the_shape_frame() {
    let geometry = a::CustomGeometry {
      path_list: a::PathList {
        path: vec![a::Path {
          width: Some("200".parse().unwrap()),
          height: Some("100".parse().unwrap()),
          path_choice: vec![
            a::PathChoice::MoveTo(Box::new(a::MoveTo {
              point: a::Point {
                x: "0".into(),
                y: "0".into(),
              },
            })),
            a::PathChoice::LineTo(Box::new(a::LineTo {
              point: a::Point {
                x: "200".into(),
                y: "50".into(),
              },
            })),
            a::PathChoice::CloseShapePath,
          ],
          ..Default::default()
        }],
      },
      ..Default::default()
    };

    assert_eq!(
      path_commands(&geometry, 10.0, 20.0, 100.0, 200.0).unwrap(),
      [
        PathCommand::MoveTo(Point {
          x: Pt(10.0),
          y: Pt(20.0)
        }),
        PathCommand::LineTo(Point {
          x: Pt(110.0),
          y: Pt(120.0)
        }),
        PathCommand::Close,
      ]
    );
  }

  #[test]
  fn maps_implicit_path_viewport_from_original_shape_extents() {
    let geometry = a::CustomGeometry {
      path_list: a::PathList {
        path: vec![a::Path {
          width: Some("100".parse().unwrap()),
          path_choice: vec![
            a::PathChoice::MoveTo(Box::new(a::MoveTo {
              point: a::Point {
                x: "0".into(),
                y: "12700".into(),
              },
            })),
            a::PathChoice::LineTo(Box::new(a::LineTo {
              point: a::Point {
                x: "100".into(),
                y: "h".into(),
              },
            })),
          ],
          ..Default::default()
        }],
      },
      ..Default::default()
    };
    let paths = paths_with_source_viewport(
      &geometry,
      10.0,
      20.0,
      40.0,
      30.0,
      Some((254000.0, 190500.0)),
    )
    .unwrap();
    assert_eq!(
      paths[0].commands,
      [
        PathCommand::MoveTo(Point {
          x: Pt(10.0),
          y: Pt(22.0),
        }),
        PathCommand::LineTo(Point {
          x: Pt(50.0),
          y: Pt(50.0),
        }),
      ]
    );
  }

  #[test]
  fn zero_axis_path_distinguishes_implicit_coordinates_from_explicit_scaling() {
    let mut geometry = a::CustomGeometry {
      path_list: a::PathList {
        path: vec![a::Path {
          path_choice: vec![
            a::PathChoice::MoveTo(Box::new(a::MoveTo {
              point: a::Point {
                x: "l".into(),
                y: "t".into(),
              },
            })),
            a::PathChoice::LineTo(Box::new(a::LineTo {
              point: a::Point {
                x: "r".into(),
                y: "7".into(),
              },
            })),
          ],
          ..Default::default()
        }],
      },
      ..Default::default()
    };
    assert_eq!(
      paths(&geometry, 10.0, 20.0, 100.0, 0.0).unwrap()[0].commands[1],
      PathCommand::LineTo(Point {
        x: Pt(110.0),
        y: Pt(27.0)
      })
    );
    geometry.path_list.path[0].height = Some("100".parse().unwrap());
    assert_eq!(
      paths(&geometry, 10.0, 20.0, 100.0, 0.0).unwrap()[0].commands[1],
      PathCommand::LineTo(Point {
        x: Pt(110.0),
        y: Pt(20.0)
      })
    );
    geometry.path_list.path[0].height = None;
    for height in [-1.0, f32::NAN, f32::INFINITY] {
      assert!(paths(&geometry, 10.0, 20.0, 100.0, height).is_none());
    }
  }

  #[test]
  fn preserves_per_path_fill_stroke_and_extrusion_semantics() {
    let make_path =
      |fill: Option<a::PathFillModeValues>, stroke: bool, extrusion_allowed: bool, y: &str| {
        a::Path {
          width: Some("100".parse().unwrap()),
          height: Some("100".parse().unwrap()),
          fill,
          stroke: Some(stroke.into()),
          extrusion_ok: Some(extrusion_allowed.into()),
          path_choice: vec![
            a::PathChoice::MoveTo(Box::new(a::MoveTo {
              point: a::Point {
                x: "0".into(),
                y: y.into(),
              },
            })),
            a::PathChoice::LineTo(Box::new(a::LineTo {
              point: a::Point {
                x: "100".into(),
                y: y.into(),
              },
            })),
          ],
        }
      };
    let geometry = a::CustomGeometry {
      path_list: a::PathList {
        path: vec![
          make_path(Some(a::PathFillModeValues::None), true, false, "25"),
          make_path(Some(a::PathFillModeValues::DarkenLess), false, true, "75"),
        ],
      },
      ..Default::default()
    };

    let paths = paths(&geometry, 10.0, 20.0, 100.0, 200.0).unwrap();
    assert_eq!(paths.len(), 2);
    assert_eq!(paths[0].fill_mode, DrawingPathFillMode::None);
    assert!(paths[0].stroke);
    assert!(!paths[0].extrusion_allowed);
    assert_eq!(paths[1].fill_mode, DrawingPathFillMode::DarkenLess);
    assert!(!paths[1].stroke);
    assert!(paths[1].extrusion_allowed);
    assert_eq!(
      paths[0].commands,
      [
        PathCommand::MoveTo(Point {
          x: Pt(10.0),
          y: Pt(70.0)
        }),
        PathCommand::LineTo(Point {
          x: Pt(110.0),
          y: Pt(70.0)
        }),
      ]
    );
    assert_eq!(
      paths[1].commands,
      [
        PathCommand::MoveTo(Point {
          x: Pt(10.0),
          y: Pt(170.0)
        }),
        PathCommand::LineTo(Point {
          x: Pt(110.0),
          y: Pt(170.0)
        }),
      ]
    );
  }

  #[test]
  fn evaluates_drawingml_guide_operators_in_path_coordinates() {
    let guides = HashMap::new();
    assert_eq!(formula("*/ w 1 2", &guides, 200.0, 100.0), Some(100.0));
    assert_eq!(formula("+- h 30 10", &guides, 200.0, 100.0), Some(120.0));
    assert_eq!(formula("pin 10 25 20", &guides, 200.0, 100.0), Some(20.0));
  }

  #[test]
  fn converts_clockwise_drawingml_arcs_from_the_current_pen_position() {
    let geometry = a::CustomGeometry {
      path_list: a::PathList {
        path: vec![a::Path {
          width: Some("200".parse().unwrap()),
          height: Some("100".parse().unwrap()),
          path_choice: vec![
            a::PathChoice::MoveTo(Box::new(a::MoveTo {
              point: a::Point {
                x: "200".into(),
                y: "50".into(),
              },
            })),
            a::PathChoice::ArcTo(Box::new(a::ArcTo {
              width_radius: "100".into(),
              height_radius: "50".into(),
              start_angle: "0".into(),
              swing_angle: "cd2".into(),
            })),
            a::PathChoice::CloseShapePath,
          ],
          ..Default::default()
        }],
      },
      ..Default::default()
    };

    let commands = path_commands(&geometry, 10.0, 20.0, 100.0, 200.0).unwrap();
    assert_eq!(commands.len(), 4);
    let PathCommand::CubicTo { end, .. } = commands[2] else {
      panic!("a half turn must end with a cubic segment");
    };
    assert!((end.x.0 - 10.0).abs() < 0.001);
    assert!((end.y.0 - 120.0).abs() < 0.001);
    assert_eq!(commands[3], PathCommand::Close);
  }

  #[test]
  fn converts_non_cardinal_ray_angles_to_ellipse_parameters() {
    let radius_x = 100.0;
    let radius_y = 50.0;
    let diagonal = std::f64::consts::FRAC_1_SQRT_2;
    let ray_distance = 1.0 / ((diagonal / radius_x).powi(2) + (diagonal / radius_y).powi(2)).sqrt();
    let offset = ray_distance * diagonal;
    let arc = drawingml_arc(
      (100.0 + offset, 50.0 + offset),
      radius_x,
      radius_y,
      45.0 * 60_000.0,
      90.0 * 60_000.0,
    )
    .expect("non-degenerate DrawingML arc");

    assert!((arc.center.x - 100.0).abs() < 1e-9);
    assert!((arc.center.y - 50.0).abs() < 1e-9);
    let end = arc.eval(1.0);
    assert!((end.x - (100.0 - offset)).abs() < 1e-9);
    assert!((end.y - (50.0 + offset)).abs() < 1e-9);
  }

  #[test]
  fn preserves_ray_angle_sweep_direction_across_a_full_turn() {
    let radius_x = 100.0;
    let radius_y = 50.0;
    let start_view = 300.0_f64.to_radians();
    let start_parameter = (radius_x * start_view.sin()).atan2(radius_y * start_view.cos());
    let start = (
      100.0 + radius_x * start_parameter.cos(),
      50.0 + radius_y * start_parameter.sin(),
    );
    let arc = drawingml_arc(
      start,
      radius_x,
      radius_y,
      300.0 * 60_000.0,
      150.0 * 60_000.0,
    )
    .expect("non-degenerate DrawingML arc");

    assert!(arc.sweep_angle > 0.0);
    let end = arc.eval(1.0);
    assert!((end.x - 100.0).abs() < 1e-9);
    assert!((end.y - 100.0).abs() < 1e-9);
  }
}
