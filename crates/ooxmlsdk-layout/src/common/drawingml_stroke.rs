use kurbo::{
  BezPath, Cap as KurboCap, Join as KurboJoin, Shape as KurboShape, Stroke as KurboStroke,
  StrokeOpts, stroke as widen_path,
};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

use crate::common::{
  DisplayItem, PathCommand, PathItem, Point, Pt, Rect, Size, Stroke, StrokeAlignment, StrokeCap,
  StrokeCompound, StrokeDashPreset, StrokeEnd, StrokeEndKind, StrokeEndSize, StrokeJoin,
};

const MIN_MARKER_BASE_PT: f32 = 70.0 * 72.0 / 2_540.0;
const MIN_TRIANGLE_BASE_PT: f32 = 2.0;
// Match the path-flattening accuracy used by the DrawingML effect masks.  This
// is intentionally expressed in page points: the widened bounds are a logical
// image boundary and must not change when Direct2D/Word pre-scales a blur.
const STROKE_BOUNDS_FLATTENING_TOLERANCE_PT: f64 = 0.01;

/// Resolves DrawingML line properties at their authored field granularity.
///
/// LibreOffice's `LineProperties::assignUsed()` applies reference, theme, and
/// direct line properties in that order, replacing only fields which are
/// present in the later source.  In particular, an `a:ln` which changes only
/// its fill must retain the width, dash, joins, and line ends supplied by its
/// `a:lnRef` theme style.  Keeping the merged schema node also delays custom
/// dash expansion until the final inherited width is known.
pub(crate) fn merge_outlines(
  base: Option<&a::Outline>,
  direct: Option<&a::Outline>,
) -> Option<a::Outline> {
  match (base, direct) {
    (Some(base), Some(direct)) => {
      let mut merged = base.clone();
      merge_outline_into(&mut merged, direct);
      Some(merged)
    }
    (Some(base), None) => Some(base.clone()),
    (None, Some(direct)) => Some(direct.clone()),
    (None, None) => None,
  }
}

fn merge_outline_into(target: &mut a::Outline, source: &a::Outline) {
  if source.width.is_some() {
    target.width = source.width;
  }
  if source.cap_type.is_some() {
    target.cap_type = source.cap_type;
  }
  if source.compound_line_type.is_some() {
    target.compound_line_type = source.compound_line_type;
  }
  if source.alignment.is_some() {
    target.alignment = source.alignment;
  }
  if let Some(source_fill) = source.outline_choice1.as_ref() {
    merge_outline_fill(&mut target.outline_choice1, source_fill);
  }
  if let Some(source_dash) = source.outline_choice2.as_ref() {
    let empty_custom_dash =
      matches!(source_dash, a::OutlineChoice2::CustomDash(dash) if dash.dash_stop.is_empty());
    if !empty_custom_dash {
      target.outline_choice2 = Some(source_dash.clone());
    }
  }
  if source.outline_choice3.is_some() {
    target.outline_choice3 = source.outline_choice3.clone();
  }
  if let Some(source_end) = source.head_end.as_ref() {
    merge_head_end(&mut target.head_end, source_end);
  }
  if let Some(source_end) = source.tail_end.as_ref() {
    merge_tail_end(&mut target.tail_end, source_end);
  }
  if source.line_properties_extension_list.is_some() {
    target.line_properties_extension_list = source.line_properties_extension_list.clone();
  }
}

fn merge_outline_fill(target: &mut Option<a::OutlineChoice>, source: &a::OutlineChoice) {
  match (target.as_mut(), source) {
    (Some(a::OutlineChoice::SolidFill(target)), a::OutlineChoice::SolidFill(source)) => {
      if source.solid_fill_choice.is_some() {
        target.solid_fill_choice = source.solid_fill_choice.clone();
      }
    }
    (Some(a::OutlineChoice::GradientFill(target)), a::OutlineChoice::GradientFill(source)) => {
      merge_gradient_fill(target, source);
    }
    (Some(a::OutlineChoice::PatternFill(target)), a::OutlineChoice::PatternFill(source)) => {
      merge_pattern_fill(target, source);
    }
    _ => *target = Some(source.clone()),
  }
}

fn merge_gradient_fill(target: &mut a::GradientFill, source: &a::GradientFill) {
  if source.flip.is_some() {
    target.flip = source.flip;
  }
  if source.rotate_with_shape.is_some() {
    target.rotate_with_shape = source.rotate_with_shape;
  }
  if source
    .gradient_stop_list
    .as_ref()
    .is_some_and(|list| !list.gradient_stop.is_empty())
  {
    target.gradient_stop_list = source.gradient_stop_list.clone();
  }
  if let Some(source_kind) = source.gradient_fill_choice.as_ref() {
    match (target.gradient_fill_choice.as_mut(), source_kind) {
      (
        Some(a::GradientFillChoice::LinearGradientFill(target)),
        a::GradientFillChoice::LinearGradientFill(source),
      ) => {
        if source.angle.is_some() {
          target.angle = source.angle;
        }
        if source.scaled.is_some() {
          target.scaled = source.scaled;
        }
      }
      (
        Some(a::GradientFillChoice::PathGradientFill(target)),
        a::GradientFillChoice::PathGradientFill(source),
      ) => {
        if source.path.is_some() {
          target.path = source.path;
        }
        if source.fill_to_rectangle.is_some() {
          target.fill_to_rectangle = source.fill_to_rectangle.clone();
        }
      }
      _ => target.gradient_fill_choice = Some(source_kind.clone()),
    }
  }
  if source.tile_rectangle.is_some() {
    target.tile_rectangle = source.tile_rectangle.clone();
  }
}

fn merge_pattern_fill(target: &mut a::PatternFill, source: &a::PatternFill) {
  if source.preset.is_some() {
    target.preset = source.preset;
  }
  if source
    .foreground_color
    .as_ref()
    .is_some_and(|color| color.foreground_color_choice.is_some())
  {
    target.foreground_color = source.foreground_color.clone();
  }
  if source
    .background_color
    .as_ref()
    .is_some_and(|color| color.background_color_choice.is_some())
  {
    target.background_color = source.background_color.clone();
  }
}

fn merge_head_end(target: &mut Option<a::HeadEnd>, source: &a::HeadEnd) {
  let target = target.get_or_insert_with(a::HeadEnd::default);
  if source.r#type.is_some() {
    target.r#type = source.r#type;
  }
  if source.width.is_some() {
    target.width = source.width;
  }
  if source.length.is_some() {
    target.length = source.length;
  }
}

fn merge_tail_end(target: &mut Option<a::TailEnd>, source: &a::TailEnd) {
  let target = target.get_or_insert_with(a::TailEnd::default);
  if source.r#type.is_some() {
    target.r#type = source.r#type;
  }
  if source.width.is_some() {
    target.width = source.width;
  }
  if source.length.is_some() {
    target.length = source.length;
  }
}

pub(crate) fn apply_outline_style(stroke: &mut Stroke<'_>, outline: &a::Outline) {
  stroke.cap = outline.cap_type.map(line_cap);
  stroke.compound = outline.compound_line_type.map(compound);
  stroke.alignment = outline.alignment.map(alignment);
  match outline.outline_choice2.as_ref() {
    Some(a::OutlineChoice2::PresetDash(dash)) => {
      stroke.preset_dash = dash.val.map(preset_dash);
      stroke.dash = None;
    }
    Some(a::OutlineChoice2::CustomDash(dash)) => {
      stroke.preset_dash = None;
      stroke.dash = Some(
        dash
          .dash_stop
          .iter()
          .flat_map(|stop| {
            [
              Pt(stroke.width.0 * stop.dash_length.as_ratio() as f32),
              Pt(stroke.width.0 * stop.space_length.as_ratio() as f32),
            ]
          })
          .collect(),
      );
    }
    None => {}
  }
  stroke.join = match outline.outline_choice3.as_ref() {
    Some(a::OutlineChoice3::Round) => Some(StrokeJoin::Round),
    Some(a::OutlineChoice3::LineJoinBevel) => Some(StrokeJoin::Bevel),
    Some(a::OutlineChoice3::Miter(miter)) => Some(StrokeJoin::Miter {
      limit: miter.limit.map(|limit| limit.as_ratio() as f32),
    }),
    // DrawingML's absent join is an application default, not the generic
    // renderer's miter default. Word's omitted control emits a round PDF join,
    // and LibreOffice's OOXML importer independently returns LineJoint_ROUND
    // for an unrecognized/absent join token. Resolve that host default here so
    // non-DrawingML callers may continue to use `Stroke::join == None`.
    None => Some(StrokeJoin::Round),
  };
  stroke.head_end = outline.head_end.as_ref().map(|end| StrokeEnd {
    kind: end.r#type.map(line_end).unwrap_or(StrokeEndKind::None),
    width: end.width.map(end_width).unwrap_or(StrokeEndSize::Medium),
    length: end.length.map(end_length).unwrap_or(StrokeEndSize::Medium),
  });
  stroke.tail_end = outline.tail_end.as_ref().map(|end| StrokeEnd {
    kind: end.r#type.map(line_end).unwrap_or(StrokeEndKind::None),
    width: end.width.map(end_width).unwrap_or(StrokeEndSize::Medium),
    length: end.length.map(end_length).unwrap_or(StrokeEndSize::Medium),
  });
}

/// Applies Office's preset-shape exception to DrawingML round joins.
///
/// ECMA-376 Part 1 §20.1.8.52 defines `a:round` as a round line join, while
/// [MS-OE376] Part 4 §5.1.10.52 lists the preset shapes for which Office uses
/// a mitered join even when round is authored. The same Office default table
/// gives an omitted miter limit as 800% of the line width. Keep this at the
/// resolved-stroke boundary so foreground paint, effect-source rasterization,
/// and widened logical bounds consume one identical join.
pub(crate) fn apply_office_preset_shape_round_join_exception(
  stroke: &mut Stroke<'_>,
  preset: Option<a::ShapeTypeValues>,
) {
  if stroke.join == Some(StrokeJoin::Round)
    && preset.is_some_and(office_preset_shape_uses_miter_for_round_join)
  {
    stroke.join = Some(StrokeJoin::Miter { limit: Some(8.0) });
  }
}

fn office_preset_shape_uses_miter_for_round_join(preset: a::ShapeTypeValues) -> bool {
  matches!(
    preset,
    a::ShapeTypeValues::Cube
      | a::ShapeTypeValues::Moon
      | a::ShapeTypeValues::Chevron
      | a::ShapeTypeValues::EllipseRibbon
      | a::ShapeTypeValues::EllipseRibbon2
      | a::ShapeTypeValues::Plus
      | a::ShapeTypeValues::RightArrow
      | a::ShapeTypeValues::StripedRightArrow
      | a::ShapeTypeValues::NotchedRightArrow
      | a::ShapeTypeValues::LeftArrowCallout
      | a::ShapeTypeValues::LeftRightArrowCallout
      | a::ShapeTypeValues::UpDownArrowCallout
      | a::ShapeTypeValues::QuadArrowCallout
      | a::ShapeTypeValues::Star4
      | a::ShapeTypeValues::Star5
      | a::ShapeTypeValues::Star8
      | a::ShapeTypeValues::Star10
      | a::ShapeTypeValues::Star12
      | a::ShapeTypeValues::Star16
      | a::ShapeTypeValues::Star24
      | a::ShapeTypeValues::Star32
      | a::ShapeTypeValues::UpArrow
      | a::ShapeTypeValues::DownArrow
      | a::ShapeTypeValues::UpDownArrow
      | a::ShapeTypeValues::LeftUpArrow
      | a::ShapeTypeValues::BentUpArrow
      | a::ShapeTypeValues::MathPlus
      | a::ShapeTypeValues::MathMinus
      | a::ShapeTypeValues::MathMultiply
      | a::ShapeTypeValues::MathEqual
      | a::ShapeTypeValues::MathNotEqual
  )
}

/// Applies only line-style fields explicitly present on `outline` over an
/// already resolved inherited stroke.
///
/// `apply_outline_style` is the terminal conversion for a complete outline
/// and therefore clears omitted cap/join/end fields. Chart markers also allow
/// a partial direct `a:ln` over a themed line; at that cascade boundary an
/// omitted field must retain its inherited value instead.
pub(crate) fn apply_outline_style_over_inherited(stroke: &mut Stroke<'_>, outline: &a::Outline) {
  let mut direct = stroke.clone();
  apply_outline_style(&mut direct, outline);
  if outline.cap_type.is_some() {
    stroke.cap = direct.cap;
  }
  if outline.compound_line_type.is_some() {
    stroke.compound = direct.compound;
  }
  if outline.alignment.is_some() {
    stroke.alignment = direct.alignment;
  }
  if outline.outline_choice2.as_ref().is_some_and(
    |choice| !matches!(choice, a::OutlineChoice2::CustomDash(dash) if dash.dash_stop.is_empty()),
  ) {
    stroke.preset_dash = direct.preset_dash;
    stroke.dash = direct.dash;
  }
  if outline.outline_choice3.is_some() {
    stroke.join = direct.join;
  }
  if outline.head_end.is_some() {
    stroke.head_end = direct.head_end;
  }
  if outline.tail_end.is_some() {
    stroke.tail_end = direct.tail_end;
  }
}

fn line_cap(value: a::LineCapValues) -> StrokeCap {
  match value {
    a::LineCapValues::Round => StrokeCap::Round,
    a::LineCapValues::Square => StrokeCap::Square,
    a::LineCapValues::Flat => StrokeCap::Flat,
  }
}

fn compound(value: a::CompoundLineValues) -> StrokeCompound {
  match value {
    a::CompoundLineValues::Single => StrokeCompound::Single,
    a::CompoundLineValues::Double => StrokeCompound::Double,
    a::CompoundLineValues::ThickThin => StrokeCompound::ThickThin,
    a::CompoundLineValues::ThinThick => StrokeCompound::ThinThick,
    a::CompoundLineValues::Triple => StrokeCompound::Triple,
  }
}

fn alignment(value: a::PenAlignmentValues) -> StrokeAlignment {
  match value {
    a::PenAlignmentValues::Center => StrokeAlignment::Center,
    a::PenAlignmentValues::Insert => StrokeAlignment::Inside,
  }
}

/// MS-ODRAW §2.4.15 uses the same repeating units as DrawingML.
pub(crate) fn office_art_dash(value: u32) -> Option<a::PresetLineDashValues> {
  Some(match value {
    0 => a::PresetLineDashValues::Solid,
    1 => a::PresetLineDashValues::SystemDash,
    2 => a::PresetLineDashValues::SystemDot,
    3 => a::PresetLineDashValues::SystemDashDot,
    4 => a::PresetLineDashValues::SystemDashDotDot,
    5 => a::PresetLineDashValues::Dot,
    6 => a::PresetLineDashValues::Dash,
    7 => a::PresetLineDashValues::LargeDash,
    8 => a::PresetLineDashValues::DashDot,
    9 => a::PresetLineDashValues::LargeDashDot,
    10 => a::PresetLineDashValues::LargeDashDotDot,
    _ => return None,
  })
}

impl StrokeDashPreset {
  pub(crate) fn from_office_art(value: u32) -> Option<Self> {
    office_art_dash(value).map(preset_dash)
  }
}

fn preset_dash(value: a::PresetLineDashValues) -> StrokeDashPreset {
  match value {
    a::PresetLineDashValues::Solid => StrokeDashPreset::Solid,
    a::PresetLineDashValues::Dot => StrokeDashPreset::Dot,
    a::PresetLineDashValues::Dash => StrokeDashPreset::Dash,
    a::PresetLineDashValues::LargeDash => StrokeDashPreset::LargeDash,
    a::PresetLineDashValues::DashDot => StrokeDashPreset::DashDot,
    a::PresetLineDashValues::LargeDashDot => StrokeDashPreset::LargeDashDot,
    a::PresetLineDashValues::LargeDashDotDot => StrokeDashPreset::LargeDashDotDot,
    a::PresetLineDashValues::SystemDash => StrokeDashPreset::SystemDash,
    a::PresetLineDashValues::SystemDot => StrokeDashPreset::SystemDot,
    a::PresetLineDashValues::SystemDashDot => StrokeDashPreset::SystemDashDot,
    a::PresetLineDashValues::SystemDashDotDot => StrokeDashPreset::SystemDashDotDot,
  }
}

fn line_end(value: a::LineEndValues) -> StrokeEndKind {
  match value {
    a::LineEndValues::None => StrokeEndKind::None,
    a::LineEndValues::Triangle => StrokeEndKind::Triangle,
    a::LineEndValues::Stealth => StrokeEndKind::Stealth,
    a::LineEndValues::Diamond => StrokeEndKind::Diamond,
    a::LineEndValues::Oval => StrokeEndKind::Oval,
    a::LineEndValues::Arrow => StrokeEndKind::Arrow,
  }
}

fn end_width(value: a::LineEndWidthValues) -> StrokeEndSize {
  match value {
    a::LineEndWidthValues::Small => StrokeEndSize::Small,
    a::LineEndWidthValues::Medium => StrokeEndSize::Medium,
    a::LineEndWidthValues::Large => StrokeEndSize::Large,
  }
}

fn end_length(value: a::LineEndLengthValues) -> StrokeEndSize {
  match value {
    a::LineEndLengthValues::Small => StrokeEndSize::Small,
    a::LineEndLengthValues::Medium => StrokeEndSize::Medium,
    a::LineEndLengthValues::Large => StrokeEndSize::Large,
  }
}

/// A line-end decoration in page coordinates, independent of the shaft dash.
#[derive(Clone, Debug, PartialEq)]
pub enum StrokeMarkerGeometry {
  Filled {
    points: Vec<Point>,
  },
  StrokedOpen {
    points: [Point; 3],
    width: Pt,
    bounds: Rect,
  },
}

/// Resolve the head and tail of an open path for fixed-output painting.
pub fn stroke_marker_geometries(
  commands: &[PathCommand],
  points: &[Point],
  closed: bool,
  stroke: &Stroke<'_>,
) -> [Option<StrokeMarkerGeometry>; 2] {
  if stroke.head_end.is_none() && stroke.tail_end.is_none() {
    return [None, None];
  }
  let Some(ends) = open_endpoints(commands, points, closed) else {
    return [None, None];
  };
  let marker = |end: Option<StrokeEnd>, position, outward, curved| {
    let end = end?;
    // Word paints a curved open cap as two solid arms, including with a
    // thin dashed shaft. A fixed-minimum filled arrow would add a spur.
    let scale = if end.kind == StrokeEndKind::Arrow && curved {
      MarkerScale::CurvedArrow
    } else {
      MarkerScale::FixedOutput
    };
    if let Some(points) = marker_polygon(end, position, outward, stroke, scale) {
      Some(StrokeMarkerGeometry::Filled { points })
    } else {
      let cap = stroked_open_arrow(end, position, outward, stroke, scale)?;
      Some(StrokeMarkerGeometry::StrokedOpen {
        points: cap.points,
        width: cap.width,
        bounds: cap.bounds,
      })
    }
  };
  [
    marker(
      stroke.head_end,
      ends.start,
      ends.start_outward,
      ends.start_curved,
    ),
    marker(stroke.tail_end, ends.end, ends.end_outward, ends.end_curved),
  ]
}

pub(crate) fn path_markers(
  path: &PathItem<'_>,
  stroke: &Stroke<'_>,
) -> [Option<StrokeMarkerGeometry>; 2] {
  stroke_marker_geometries(&path.commands, &path.points, path.closed, stroke)
}

struct StrokedOpenArrowMarker {
  points: [Point; 3],
  width: Pt,
  bounds: Rect,
}

/// Distances removed from either end of a straight shaft before painting open caps.
fn stroke_end_shaft_insets(stroke: &Stroke<'_>) -> (f32, f32) {
  (
    stroke
      .head_end
      .filter(|marker| uses_stroked_open_arrow(*marker, stroke.width.0))
      .map(|_| stroke.width.0)
      .unwrap_or_default(),
    stroke
      .tail_end
      .filter(|marker| uses_stroked_open_arrow(*marker, stroke.width.0))
      .map(|_| stroke.width.0)
      .unwrap_or_default(),
  )
}

/// Realizes a solid, straight DrawingML triangle-ended line as one filled path.
///
/// Word and PowerPoint fixed output consume the shaft up to half a marker
/// baseline inside each triangle's base. They fill the shaft and decorations
/// together with nonzero winding, applying opacity once to their overlap.
/// Square caps extend only undecorated ends; round caps remain round at the
/// consumed shaft endpoints. Unsupported stroke/path forms retain their own
/// realization by returning `None`.
pub fn drawingml_triangle_stroke_outline(
  commands: &[PathCommand],
  points: &[Point],
  closed: bool,
  stroke: &Stroke<'_>,
) -> Option<Vec<PathCommand>> {
  triangle_stroke_outline(commands, points, closed, stroke, MarkerScale::FixedOutput)
}

fn triangle_stroke_outline(
  commands: &[PathCommand],
  points: &[Point],
  closed: bool,
  stroke: &Stroke<'_>,
  scale: MarkerScale,
) -> Option<Vec<PathCommand>> {
  if closed
    || !stroke.width.0.is_finite()
    || stroke.width.0 <= 0.0
    || stroke.gradient.is_some()
    || stroke.pattern.is_some()
    || stroke
      .compound
      .is_some_and(|value| value != StrokeCompound::Single)
    || stroke.alignment == Some(StrokeAlignment::Inside)
  {
    return None;
  }
  let ends = [stroke.head_end, stroke.tail_end];
  if ends
    .iter()
    .flatten()
    .any(|marker| !matches!(marker.kind, StrokeEndKind::None | StrokeEndKind::Triangle))
    || !ends
      .iter()
      .flatten()
      .any(|marker| marker.kind == StrokeEndKind::Triangle)
  {
    return None;
  }
  if stroke.resolved_dash().is_some() {
    return None;
  }
  let (start, end) = if commands.is_empty() {
    let [start, end] = points else { return None };
    (*start, *end)
  } else {
    let [PathCommand::MoveTo(start), PathCommand::LineTo(end)] = commands else {
      return None;
    };
    (*start, *end)
  };
  if ![start.x.0, start.y.0, end.x.0, end.y.0]
    .into_iter()
    .all(f32::is_finite)
  {
    return None;
  }
  let dx = f64::from(end.x.0) - f64::from(start.x.0);
  let dy = f64::from(end.y.0) - f64::from(start.y.0);
  let length = dx.hypot(dy);
  let insets = ends.map(|marker| {
    marker
      .filter(|marker| marker.kind == StrokeEndKind::Triangle)
      .map_or(0.0, |marker| {
        f64::from(
          marker_dimensions(marker, stroke.width.0, scale).1
            - scale.baseline(marker, stroke.width.0) / 2.0,
        )
      })
  });
  if length <= insets[0] + insets[1] || !length.is_finite() {
    return None;
  }
  let radius = f64::from(stroke.width.0) / 2.0;
  let mut left = insets[0];
  let mut right = length - insets[1];
  if stroke.cap == Some(StrokeCap::Square) {
    if insets[0] == 0.0 {
      left -= radius;
    }
    if insets[1] == 0.0 {
      right += radius;
    }
  }
  let mut outline = BezPath::new();
  outline.move_to((left, -radius));
  outline.line_to((right, -radius));
  if stroke.cap == Some(StrokeCap::Round) {
    // Standard quarter-circle cubic, also used for Office's round line caps.
    let tangent = radius * 4.0 * (2.0_f64.sqrt() - 1.0) / 3.0;
    outline.curve_to(
      (right + tangent, -radius),
      (right + radius, -tangent),
      (right + radius, 0.0),
    );
    outline.curve_to(
      (right + radius, tangent),
      (right + tangent, radius),
      (right, radius),
    );
    outline.line_to((left, radius));
    outline.curve_to(
      (left - tangent, radius),
      (left - radius, tangent),
      (left - radius, 0.0),
    );
    outline.curve_to(
      (left - radius, -tangent),
      (left - tangent, -radius),
      (left, -radius),
    );
  } else {
    outline.line_to((right, radius));
    outline.line_to((left, radius));
  }
  outline.close_path();
  for (index, marker) in ends.into_iter().enumerate() {
    let Some(marker) = marker.filter(|marker| marker.kind == StrokeEndKind::Triangle) else {
      continue;
    };
    let (width, marker_length) = marker_dimensions(marker, stroke.width.0, scale);
    let half_width = f64::from(width) / 2.0;
    let marker_length = f64::from(marker_length);
    // All contours have the same orientation, including the reversed head.
    if index == 0 {
      outline.move_to((0.0, 0.0));
      outline.line_to((marker_length, -half_width));
      outline.line_to((marker_length, half_width));
    } else {
      outline.move_to((length, 0.0));
      outline.line_to((length - marker_length, half_width));
      outline.line_to((length - marker_length, -half_width));
    }
    outline.close_path();
  }
  let direction = (dx / length, dy / length);
  let transform = kurbo::Affine::new([
    direction.0,
    direction.1,
    -direction.1,
    direction.0,
    f64::from(start.x.0),
    f64::from(start.y.0),
  ]);
  Some(super::drawingml_geometry::bez_path_commands(
    transform * outline,
  ))
}

pub(crate) fn stroke_end_marker_bounds(path: &PathItem<'_>, stroke: &Stroke<'_>) -> Option<Rect> {
  let mut bounds = None;
  for marker in path_markers(path, stroke).into_iter().flatten() {
    let range = match marker {
      StrokeMarkerGeometry::Filled { points } => points_bounds(&points),
      StrokeMarkerGeometry::StrokedOpen { bounds, .. } => Some(bounds),
    };
    bounds = union_optional_rect(bounds, range);
  }
  bounds
}

/// Conservative custom-cap range used to fit the legacy OfficeArt canvas.
/// This is separate from the marker's painted geometry. Word's GFX range
/// visitor reserves an axis-aligned box at each decorated endpoint, using the
/// realized pen and the cap constructor's conservative radius. Native captures
/// of five cap types, three sizes and three widths confirm both the f64 bounds
/// transform and the f32 cap arithmetic (GFX 16.0.20527.20112).
pub(crate) fn officeart_stroke_end_bounds(
  path: &PathItem<'_>,
  stroke: &Stroke<'_>,
  dpi: f64,
) -> Option<Rect> {
  use super::drawingml_device_stroke::{DeviceStrokeTransform, TransformPrecision};

  if ![stroke.head_end, stroke.tail_end]
    .into_iter()
    .flatten()
    .any(|marker| marker.kind != StrokeEndKind::None)
  {
    return None;
  }
  let source = stroke.drawingml_device.as_ref()?;
  let transform = DeviceStrokeTransform::new(
    source.emu_to_points.map(|value| value * (dpi / 72.0)),
    TransformPrecision::Bounds,
  )?;
  let width = transform.realize_width(source.width_emu as f64, source.snap, 1.0, false)?;
  officeart_cap_bounds(path, stroke, source, width)
}

/// WPS allocates the shadow using the unsnapped physical pen. Each end cap
/// gets a conservative square before the separate bitmap pen is realized.
pub(crate) fn word_shadow_cap_bounds(
  path: &PathItem<'_>,
  source: &super::DrawingMlDeviceStroke,
) -> Option<Rect> {
  let stroke = path.stroke.as_ref()?;
  if path.closed
    || source.width_emu <= 0
    || ![stroke.head_end, stroke.tail_end]
      .into_iter()
      .flatten()
      .any(|m| m.kind != StrokeEndKind::None)
  {
    return None;
  }
  officeart_cap_bounds(path, stroke, source, source.width_emu as f64)
}

fn officeart_cap_bounds(
  path: &PathItem<'_>,
  stroke: &Stroke<'_>,
  source: &super::DrawingMlDeviceStroke,
  width: f64,
) -> Option<Rect> {
  let endpoints = path_endpoints(path)?;
  let [a, b, c, d] = source.emu_to_points;
  let radius_x = width * (a * a + c * c).sqrt() * 0.5;
  let radius_y = width * (b * b + d * d).sqrt() * 0.5;
  // Native IPen retains a two-point minimum in its local EMU frame, before
  // the group/device transform. It scales the cap, not the painted shaft.
  let scale = (25_400.0_f32 / width as f32).max(1.0);
  let mut bounds = None;
  for (marker, endpoint) in [
    (stroke.head_end, endpoints.start),
    (stroke.tail_end, endpoints.end),
  ] {
    let Some(marker) = marker.filter(|marker| marker.kind != StrokeEndKind::None) else {
      continue;
    };
    let factor = f64::from(officeart_cap_range_factor(marker, scale));
    let x = f64::from(endpoint.0);
    let y = f64::from(endpoint.1);
    bounds = union_optional_rect(
      bounds,
      kurbo_rect(kurbo::Rect::new(
        x - radius_x * factor,
        y - radius_y * factor,
        x + radius_x * factor,
        y + radius_y * factor,
      )),
    );
  }
  bounds
}

fn marker_size_index(size: StrokeEndSize) -> usize {
  match size {
    StrokeEndSize::Small => 0,
    StrokeEndSize::Medium => 1,
    StrokeEndSize::Large => 2,
  }
}

/// Word measures a pseudo-inline decoration in its endpoint coordinate
/// system. Reserve a device pixel around the local marker rectangle before
/// rotating it onto the tangent, then include the shaft's half-pen.
pub(crate) fn inline_marker_bounds(
  commands: &[PathCommand],
  stroke: &Stroke<'_>,
) -> Option<kurbo::Rect> {
  if stroke.head_end.is_none() && stroke.tail_end.is_none() {
    return None;
  }
  let ends = open_endpoints(commands, &[], false)?;
  let pixel = f64::from(crate::units::POINTS_PER_CSS_PIXEL);
  let pen = f64::from(stroke.width.0).max(pixel);
  let base = pen.max(2.0);
  let mut bounds: Option<kurbo::Rect> = None;
  for (marker, (x, y), (dx, dy)) in [
    (stroke.head_end, ends.start, ends.start_outward),
    (stroke.tail_end, ends.end, ends.end_outward),
  ] {
    let Some(end) = marker.filter(|end| end.kind != StrokeEndKind::None) else {
      continue;
    };
    // Only the outward end face contributes to the line frame. Increasing
    // the length of a backward-pointing arm does not lift a short arc.
    let half = |size| f64::from(marker_size_factor(size, false)) * base * 0.5;
    let (across, front) = match end.kind {
      StrokeEndKind::Arrow => {
        let arrow = OfficeArtOpenArrow::from_marker(end);
        ((f64::from(arrow.half_width) + 0.5) * base, 0.0)
      }
      StrokeEndKind::Diamond | StrokeEndKind::Oval => (half(end.width), half(end.length)),
      _ => (half(end.width), 0.0),
    };
    let tangent = kurbo::Affine::new([
      f64::from(dx),
      f64::from(dy),
      -f64::from(dy),
      f64::from(dx),
      f64::from(x),
      f64::from(y),
    ]);
    let local = kurbo::Rect::new(0.0, -across, front, across).inflate(pixel, pixel);
    let rect = tangent
      .transform_rect_bbox(local)
      .inflate(pen / 2.0, pen / 2.0);
    bounds = Some(bounds.map_or(rect, |bounds| bounds.union(rect)));
  }
  bounds
}

struct OfficeArtOpenArrow {
  half_width: f32,
  length: f32,
  tip: f32,
}

impl OfficeArtOpenArrow {
  fn from_marker(marker: StrokeEnd) -> Self {
    let w = marker_size_index(marker.width);
    let l = marker_size_index(marker.length);
    // GFX's open-cap dimensions and tip inset in pen units.
    let tip = [[0.94, 1.30, 1.87], [0.76, 0.99, 1.38], [0.64, 0.78, 1.03]][w][l];
    Self {
      half_width: [2.5, 3.5, 5.0][w] * 0.5,
      length: [2.0, 3.0, 4.5][l],
      tip,
    }
  }
}

fn officeart_cap_range_factor(marker: StrokeEnd, scale: f32) -> f32 {
  let w = marker_size_index(marker.width);
  let l = marker_size_index(marker.length);
  match marker.kind {
    StrokeEndKind::None => 1.0,
    StrokeEndKind::Diamond | StrokeEndKind::Oval => {
      (scale * [2.0, 3.0, 5.0][w]).max(scale * [2.0, 3.0, 5.0][l])
    }
    StrokeEndKind::Triangle | StrokeEndKind::Stealth => {
      let x = f64::from(scale * [2.0, 3.0, 5.0][w] * 0.5);
      let y = f64::from(scale * [2.0, 3.0, 5.0][l]);
      ((x * x + y * y).sqrt() * 1.8) as f32
    }
    StrokeEndKind::Arrow => {
      let arrow = OfficeArtOpenArrow::from_marker(marker);
      let x = f64::from(scale * arrow.half_width);
      let y = f64::from(scale * arrow.length + arrow.tip);
      ((x * x + y * y).sqrt() + f64::from(arrow.tip) * 4.6) as f32
    }
  }
}

/// Returns the authored widened geometry of a DrawingML path stroke,
/// including line-end markers. Paint opacity is deliberately not consulted.
///
/// Direct2D's `ID2D1Geometry::GetWidenedBounds` is the reference contract for
/// allocating a vector effect surface. Microsoft's `GeometryRealizationSample`
/// likewise separates the widened allocation bounds from the opacity mask
/// drawn into that allocation. Word's simple-WPG-glow controls make that split
/// observable: a zero-opacity 2pt line adds no glow alpha, but reserves the
/// same effect surface as every positive-opacity control.
pub(crate) fn path_stroke_geometry_bounds(
  path: &PathItem<'_>,
  stroke: &Stroke<'_>,
) -> Option<Rect> {
  if stroke.width.0 <= 0.0 {
    return None;
  }

  let elements = path_kurbo_elements(path);
  let mut bounds = if elements.is_empty() {
    None
  } else {
    let centerline = BezPath::from_vec(elements.clone());
    let outline = widen_path(
      elements,
      &kurbo_stroke_style(stroke, 1.0),
      &StrokeOpts::default(),
      STROKE_BOUNDS_FLATTENING_TOLERANCE_PT,
    );
    let mut outline_bounds = outline.bounding_box();

    // DrawingML `algn="in"` is an inset pen.  For a closed path its visible
    // ink cannot escape the fill geometry.  Intersecting the centered widened
    // outline with the geometry bounds supplies the tight axis-aligned range
    // while retaining cap/join/dash handling for the default centered pen.
    if path.closed && stroke.alignment == Some(StrokeAlignment::Inside) {
      let geometry_bounds = centerline.bounding_box();
      outline_bounds = kurbo::Rect::new(
        outline_bounds.x0.max(geometry_bounds.x0),
        outline_bounds.y0.max(geometry_bounds.y0),
        outline_bounds.x1.min(geometry_bounds.x1),
        outline_bounds.y1.min(geometry_bounds.y1),
      );
    }
    kurbo_rect(outline_bounds)
  };

  bounds = union_optional_rect(bounds, stroke_end_marker_bounds(path, stroke));
  bounds
}

/// Returns the painted bounds of a DrawingML path stroke. Unlike
/// [`path_stroke_geometry_bounds`], a fully unpainted stroke has no visible
/// bounds and contributes no effect-source alpha.
pub(crate) fn path_stroke_bounds(path: &PathItem<'_>, stroke: &Stroke<'_>) -> Option<Rect> {
  if stroke.color.a == 0 && stroke.pattern.is_none() && stroke.gradient.is_none() {
    return None;
  }
  path_stroke_geometry_bounds(path, stroke)
}

pub(crate) fn path_paint_bounds(path: &PathItem<'_>) -> Rect {
  let stroke_bounds = path
    .stroke
    .as_ref()
    .and_then(|stroke| path_stroke_bounds(path, stroke));
  union_optional_rect(Some(path.bounds), stroke_bounds).unwrap_or(path.bounds)
}

/// Continuous outline occupied by a vector pen in a compound shape mesh.
pub(crate) fn solid_path_pen(path: &PathItem<'_>, stroke: &Stroke<'_>) -> Option<BezPath> {
  path_pen_geometry(path, stroke, MarkerScale::SlideSolid)
}

/// Widen a flat connector and its markers together so their overlap
/// paints once. A straight V keeps round ends even below the minimum
/// cap size. Bent and curved shafts set the angle of their filled triangles.
pub(crate) fn realize_flat_arrow(path: &mut PathItem<'_>) -> Option<()> {
  let stroke = path.stroke.as_ref()?;
  if path.closed
    || !matches!(path.fill, super::Fill::None)
    || stroke.gradient.is_some()
    || stroke.pattern.is_some()
  {
    return None;
  }
  let ends = [stroke.head_end, stroke.tail_end];
  let kind = if straight_endpoints(path).is_some() {
    StrokeEndKind::Arrow
  } else {
    StrokeEndKind::Triangle
  };
  if !ends.iter().flatten().any(|m| m.kind == kind)
    || ends
      .iter()
      .flatten()
      .any(|m| m.kind != kind && m.kind != StrokeEndKind::None)
  {
    return None;
  }
  let pen = path_pen_geometry(path, stroke, MarkerScale::Flat)?;
  path.bounds = kurbo_rect(pen.bounding_box())?;
  path.commands = super::drawingml_geometry::bez_path_commands(pen);
  path.points.clear();
  path.closed = true;
  path.fill = super::Fill::Solid(stroke.color);
  path.stroke = None;
  Some(())
}

// PowerPoint orients the cap along the chord to the shaft one marker length
// away. The chord can cross a bend when the final segment is short.
fn slide_triangle_shaft(
  path: &PathItem<'_>,
  stroke: &Stroke<'_>,
  ends: &mut PathEndpoints,
) -> Option<BezPath> {
  let elements = path_kurbo_elements(path);
  let [kurbo::PathEl::MoveTo(first), rest @ ..] = elements.as_slice() else {
    return None;
  };
  if rest
    .iter()
    .any(|el| matches!(el, kurbo::PathEl::MoveTo(_) | kurbo::PathEl::ClosePath))
  {
    return None;
  }
  let mut points = vec![*first];
  kurbo::flatten(elements, STROKE_BOUNDS_FLATTENING_TOLERANCE_PT, |el| {
    if let kurbo::PathEl::LineTo(p) = el {
      points.push(p);
    }
  });
  for (marker, outward) in [
    (stroke.tail_end, &mut ends.end_outward),
    (stroke.head_end, &mut ends.start_outward),
  ] {
    if let Some(marker) = marker.filter(|m| m.kind == StrokeEndKind::Triangle) {
      let scale = MarkerScale::Flat;
      let length = f64::from(marker_dimensions(marker, stroke.width.0, scale).1);
      let tip = *points.last()?;
      let i = points.iter().rposition(|p| p.distance(tip) >= length)?;
      let delta = points[i + 1] - tip;
      let along = (points[i] - points[i + 1]).normalize();
      let normal = delta.cross(along);
      // Intersect this segment with the circle centered at the tip.
      let step = (length * length - normal * normal).max(0.0).sqrt() - delta.dot(along);
      let chord = (delta + along * step) / length;
      *outward = (-chord.x as f32, -chord.y as f32);
      points.truncate(i + 1);
      // Bury the shaft half a marker baseline inside the triangle.
      let inset = length - f64::from(scale.baseline(marker, stroke.width.0)) * 0.5;
      points.push(tip + chord * inset);
    }
    points.reverse();
  }
  let mut shaft = BezPath::new();
  shaft.move_to(points[0]);
  for p in &points[1..] {
    shaft.line_to(*p);
  }
  Some(shaft)
}

fn path_pen_geometry(
  path: &PathItem<'_>,
  stroke: &Stroke<'_>,
  scale: MarkerScale,
) -> Option<BezPath> {
  if stroke.width.0 <= 0.0
    || !stroke.width.0.is_finite()
    || stroke.resolved_dash().is_some()
    || stroke.compound.is_some_and(|c| c != StrokeCompound::Single)
    || stroke.alignment == Some(StrokeAlignment::Inside)
  {
    return None;
  }
  if let Some(commands) =
    triangle_stroke_outline(&path.commands, &path.points, path.closed, stroke, scale)
  {
    return Some(BezPath::from_vec(
      super::drawingml_geometry::mapped_path_elements(
        &commands,
        super::drawingml_geometry::kurbo_point,
      ),
    ));
  }
  let widen = |src: BezPath, style: KurboStroke| {
    widen_path(
      src,
      &style,
      &StrokeOpts::default(),
      STROKE_BOUNDS_FLATTENING_TOLERANCE_PT,
    )
  };
  let arrow_inset = |end: Option<StrokeEnd>| {
    end
      .filter(|m| m.kind == StrokeEndKind::Arrow)
      .map_or(0.0, |m| match scale {
        MarkerScale::Flat => OfficeArtOpenArrow::from_marker(m).tip * stroke.width.0,
        _ => stroke.width.0,
      })
  };
  let mut ends = path_endpoints(path);
  let segment = straight_endpoints(path);
  let shaft = if matches!(scale, MarkerScale::Flat) && segment.is_none() {
    slide_triangle_shaft(path, stroke, ends.as_mut()?)?
  } else {
    segment
      .and_then(|ends| {
        inset_straight_shaft(
          ends,
          arrow_inset(stroke.head_end),
          arrow_inset(stroke.tail_end),
        )
      })
      .map(|(a, b)| {
        let mut p = BezPath::new();
        p.move_to(super::drawingml_geometry::kurbo_point(a));
        p.line_to(super::drawingml_geometry::kurbo_point(b));
        p
      })
      .unwrap_or_else(|| BezPath::from_vec(path_kurbo_elements(path)))
  };
  let mut region = widen(shaft, kurbo_stroke_style(stroke, 1.0));
  let mut merge = |marker: BezPath| -> Option<()> {
    region = linesweeper::binary_op(
      &region,
      &marker,
      linesweeper::FillRule::NonZero,
      linesweeper::BinaryOp::Union,
    )
    .ok()?
    .into_contours()
    .flat_map(|c| c.path)
    .collect();
    Some(())
  };
  let Some(ends) = ends else {
    return Some(region);
  };
  for (end, tip, direction) in [
    (stroke.head_end, ends.start, ends.start_outward),
    (stroke.tail_end, ends.end, ends.end_outward),
  ] {
    let Some(end) = end else {
      continue;
    };
    if let Some(polygon) = marker_polygon(end, tip, direction, stroke, scale) {
      let (first, rest) = polygon.split_first()?;
      let mut p = BezPath::new();
      p.move_to(super::drawingml_geometry::kurbo_point(*first));
      for point in rest {
        p.line_to(super::drawingml_geometry::kurbo_point(*point));
      }
      p.close_path();
      merge(p)?;
    } else if let Some(marker) = stroked_open_arrow(end, tip, direction, stroke, scale) {
      let [a, b, c] = marker.points.map(super::drawingml_geometry::kurbo_point);
      let mut p = BezPath::new();
      p.move_to(a);
      p.line_to(b);
      p.line_to(c);
      let style = KurboStroke::new(f64::from(marker.width.0))
        .with_caps(KurboCap::Round)
        .with_join(KurboJoin::Miter);
      merge(widen(p, style))?;
    }
  }
  Some(region)
}

/// The slide camera projects the pen's bounding rectangle including its custom caps.
pub(crate) fn slide_connector_camera_bounds(
  path: &PathItem<'_>,
  transform: kurbo::Affine,
) -> Option<Rect> {
  slide_connector_cap_bounds(path, transform, 0.0)
}

pub(crate) fn slide_connector_cap_bounds(
  path: &PathItem<'_>,
  transform: kurbo::Affine,
  minimum_cap_width_pt: f32,
) -> Option<Rect> {
  let (a, b) = straight_endpoints(path)?;
  // A cap contributes a disk at each endpoint. Its projected radius along
  // each page axis is the length of the corresponding affine matrix row.
  let [xx, yx, xy, yy, _, _] = transform.as_coeffs();
  let (sx, sy) = (xx.hypot(xy), yx.hypot(yy));
  let pen = path.stroke.as_ref()?;
  if pen.width.0 <= 0.0 {
    return None;
  }
  let cap_scale = (minimum_cap_width_pt / pen.width.0).max(1.0);
  let bounds = |point: Point, end: Option<StrokeEnd>| {
    let radius =
      0.5 * pen.width.0 * end.map_or(1.0, |marker| officeart_cap_range_factor(marker, cap_scale));
    kurbo::Rect::from_center_size(
      transform * super::drawingml_geometry::kurbo_point(point),
      (f64::from(2.0 * radius) * sx, f64::from(2.0 * radius) * sy),
    )
  };
  kurbo_rect(bounds(a, pen.head_end).union(bounds(b, pen.tail_end)))
}

fn straight_endpoints(path: &PathItem<'_>) -> Option<(Point, Point)> {
  straight_segment(&path.commands, &path.points, path.closed)
}

fn straight_segment(
  commands: &[PathCommand],
  points: &[Point],
  closed: bool,
) -> Option<(Point, Point)> {
  if closed {
    return None;
  }
  match (commands, points) {
    ([PathCommand::MoveTo(a), PathCommand::LineTo(b)], _) | ([], [a, b]) => Some((*a, *b)),
    _ => None,
  }
}

/// Clip a straight shaft for the open caps used in fixed output.
pub fn shortened_straight_shaft(
  commands: &[PathCommand],
  points: &[Point],
  closed: bool,
  stroke: &Stroke<'_>,
) -> Option<(Point, Point)> {
  let (head, tail) = stroke_end_shaft_insets(stroke);
  inset_straight_shaft(straight_segment(commands, points, closed)?, head, tail)
}

fn inset_straight_shaft(
  (start, end): (Point, Point),
  head: f32,
  tail: f32,
) -> Option<(Point, Point)> {
  if head <= 0.0 && tail <= 0.0 {
    return None;
  }
  let dx = end.x.0 - start.x.0;
  let dy = end.y.0 - start.y.0;
  let length = dx.hypot(dy);
  if length <= head + tail || length <= f32::EPSILON {
    return None;
  }
  let (ux, uy) = (dx / length, dy / length);
  Some((
    Point {
      x: Pt(start.x.0 + ux * head),
      y: Pt(start.y.0 + uy * head),
    },
    Point {
      x: Pt(end.x.0 - ux * tail),
      y: Pt(end.y.0 - uy * tail),
    },
  ))
}

/// Physical boundary of a closed shape with an opaque continuous outline.
/// Word's 0/1/4pt outline controls enlarge the 3-D solid by the centered pen.
/// A filled primitive absorbs the inner stroke boundary; a noFill primitive
/// retains both boundaries, as its native wireframe makes directly visible.
pub(crate) fn closed_shape_solid_geometry(path: &PathItem<'_>) -> Option<(Vec<PathCommand>, Rect)> {
  let filled = match &path.fill {
    super::Fill::None => false,
    super::Fill::Solid(color) if color.a == 255 => true,
    _ => return None,
  };
  closed_shape_pen_geometry(path, filled)
}

pub(crate) fn closed_shape_pen_geometry(
  path: &PathItem<'_>,
  filled: bool,
) -> Option<(Vec<PathCommand>, Rect)> {
  if !closed_shape_has_solid_pen(path) {
    return None;
  }
  let stroke = path.stroke.as_ref()?;
  closed_pen_contour(path, &kurbo_stroke_style(stroke, 1.0), filled)
}

pub(crate) fn closed_shape_has_solid_pen(path: &PathItem<'_>) -> bool {
  closed_shape_has_opaque_pen(path)
    && path.stroke.as_ref().is_some_and(|stroke| {
      stroke
        .compound
        .is_none_or(|compound| compound == StrokeCompound::Single)
    })
}

/// The bevel's mesh encloses the outer pen. The picture material retains
/// the individual compound bands, including the transparent gaps.
pub(crate) fn beveled_picture_pen_geometry(
  path: &PathItem<'_>,
) -> Option<(Vec<PathCommand>, Rect)> {
  if !closed_shape_has_opaque_pen(path) {
    return None;
  }
  let stroke = path.stroke.as_ref()?;
  closed_pen_contour(path, &kurbo_stroke_style(stroke, 1.0), true)
}

fn closed_shape_has_opaque_pen(path: &PathItem<'_>) -> bool {
  path.closed
    && path.stroke.as_ref().is_some_and(|stroke| {
      stroke.width.0 > 0.0
        && stroke.color.a == 255
        && stroke.gradient.as_ref().is_none_or(|gradient| {
          !gradient.stops.is_empty() && gradient.stops.iter().all(|stop| stop.color.a == 255)
        })
        && stroke.pattern.is_none()
        && stroke.resolved_dash().is_none()
        && stroke.alignment != Some(StrokeAlignment::Inside)
    })
}

/// The centerline of a flat picture outline lies half a pen width outside
/// the image clip. PowerPoint offsets the continuous contour before applying
/// the pen's visible dash, compound style, alpha and joins.
pub(crate) fn place_picture_outline(path: &mut PathItem<'_>) {
  let Some(width) = path.stroke.as_ref().map(|s| s.width.0) else {
    return;
  };
  if !path.closed || width <= 0.0 {
    return;
  }
  let mut pen = KurboStroke::new(f64::from(width));
  pen.join = KurboJoin::Miter;
  if let Some((commands, bounds)) = closed_pen_contour(path, &pen, true) {
    path.commands = commands;
    path.points.clear();
    path.bounds = bounds;
    if let Some(stroke) = &mut path.stroke {
      stroke.alignment = Some(StrokeAlignment::Center);
    }
  }
}

fn closed_pen_contour(
  path: &PathItem<'_>,
  pen: &KurboStroke,
  filled: bool,
) -> Option<(Vec<PathCommand>, Rect)> {
  let mut source = BezPath::from_vec(path_kurbo_elements(path));
  if source.subpaths().count() != 1 || source.area().abs() <= f64::EPSILON {
    return None;
  }
  if source.elements().last() != Some(&kurbo::PathEl::ClosePath) {
    source.close_path();
  }
  let widened = widen_path(
    source.iter(),
    pen,
    &StrokeOpts::default(),
    STROKE_BOUNDS_FLATTENING_TOLERANCE_PT,
  );
  let geometry = if filled {
    // The two contours of this closed pen are its outer and inner edges.
    // Compound/multipart paths need a full region union and retain their
    // existing owner instead of silently discarding additional contours.
    if widened.subpaths().count() != 2 {
      return None;
    }
    let mut outer = widened
      .subpaths()
      .map(|elements| BezPath::from_vec(elements.to_vec()))
      .max_by(|left, right| left.area().abs().total_cmp(&right.area().abs()))?;
    if outer.area().is_sign_positive() != source.area().is_sign_positive() {
      outer = outer.reverse_subpaths();
    }
    outer
  } else {
    widened
  };
  let bounds = kurbo_rect(geometry.bounding_box())?;
  Some((
    super::drawingml_geometry::bez_path_commands(geometry),
    bounds,
  ))
}

#[derive(Clone, Copy)]
enum DisplayStrokeBoundsKind {
  Painted,
  AuthoredGeometry,
}

fn selected_path_stroke_bounds(
  path: &PathItem<'_>,
  stroke: &Stroke<'_>,
  kind: DisplayStrokeBoundsKind,
) -> Option<Rect> {
  match kind {
    DisplayStrokeBoundsKind::Painted => path_stroke_bounds(path, stroke),
    DisplayStrokeBoundsKind::AuthoredGeometry => path_stroke_geometry_bounds(path, stroke),
  }
}

/// Collects widened stroke bounds for every vector item in an effect source.
/// This deliberately excludes text outline measurement: Word text effects
/// have a separate glyph-ink boundary, while DrawingML shape/group effects
/// feed Path/Rect/Line primitives through this vector source.
fn display_items_stroke_bounds_with_kind(
  items: &[DisplayItem<'_>],
  kind: DisplayStrokeBoundsKind,
) -> Option<Rect> {
  let mut bounds = None;
  for item in items {
    let item_bounds = match item {
      DisplayItem::Path(path) => path
        .stroke
        .as_ref()
        .and_then(|stroke| selected_path_stroke_bounds(path, stroke, kind)),
      DisplayItem::Rect(rect) => rect
        .stroke
        .as_ref()
        .and_then(|stroke| selected_path_stroke_bounds(&rectangle_path(rect.bounds), stroke, kind)),
      DisplayItem::Line(line) => {
        selected_path_stroke_bounds(&line_path(line.start, line.end), &line.stroke, kind)
      }
      DisplayItem::Group(group) => display_items_stroke_bounds_with_kind(&group.items, kind),
      DisplayItem::Text(_)
      | DisplayItem::Glyphs(_)
      | DisplayItem::Image(_)
      | DisplayItem::LinkArea(_)
      | DisplayItem::AnnotationHint(_)
      | DisplayItem::Clip(_)
      | DisplayItem::Transform(_) => None,
    };
    bounds = union_optional_rect(bounds, item_bounds);
  }
  bounds
}

pub(crate) fn display_items_stroke_bounds(items: &[DisplayItem<'_>]) -> Option<Rect> {
  display_items_stroke_bounds_with_kind(items, DisplayStrokeBoundsKind::Painted)
}

/// Collects authored widened stroke geometry for effect-surface allocation.
/// Fully transparent lines are included here even though they remain excluded
/// from [`display_items_stroke_bounds`] and from the raster source's alpha.
pub(crate) fn display_items_stroke_geometry_bounds(items: &[DisplayItem<'_>]) -> Option<Rect> {
  display_items_stroke_bounds_with_kind(items, DisplayStrokeBoundsKind::AuthoredGeometry)
}

fn rectangle_path(bounds: Rect) -> PathItem<'static> {
  let left = bounds.origin.x.0;
  let top = bounds.origin.y.0;
  let right = left + bounds.size.width.0;
  let bottom = top + bounds.size.height.0;
  PathItem {
    bounds,
    commands: vec![
      PathCommand::MoveTo(Point {
        x: Pt(left),
        y: Pt(top),
      }),
      PathCommand::LineTo(Point {
        x: Pt(right),
        y: Pt(top),
      }),
      PathCommand::LineTo(Point {
        x: Pt(right),
        y: Pt(bottom),
      }),
      PathCommand::LineTo(Point {
        x: Pt(left),
        y: Pt(bottom),
      }),
      PathCommand::Close,
    ],
    closed: true,
    ..PathItem::default()
  }
}

fn line_path(start: Point, end: Point) -> PathItem<'static> {
  PathItem {
    bounds: Rect {
      origin: Point {
        x: Pt(start.x.0.min(end.x.0)),
        y: Pt(start.y.0.min(end.y.0)),
      },
      size: Size {
        width: Pt((end.x.0 - start.x.0).abs()),
        height: Pt((end.y.0 - start.y.0).abs()),
      },
    },
    commands: vec![PathCommand::MoveTo(start), PathCommand::LineTo(end)],
    closed: false,
    ..PathItem::default()
  }
}

pub(crate) fn kurbo_stroke_style(stroke: &Stroke<'_>, coordinate_scale: f32) -> KurboStroke {
  let mut style = KurboStroke::new(f64::from(stroke.width.0 * coordinate_scale));
  style.join = match stroke.join {
    Some(StrokeJoin::Round) => KurboJoin::Round,
    Some(StrokeJoin::Bevel) => KurboJoin::Bevel,
    Some(StrokeJoin::Miter { .. }) | None => KurboJoin::Miter,
  };
  style.miter_limit = match stroke.join {
    Some(StrokeJoin::Miter { limit: Some(limit) }) => f64::from(limit),
    _ => KurboStroke::default().miter_limit,
  };
  let cap = match stroke.cap {
    Some(StrokeCap::Round) => KurboCap::Round,
    Some(StrokeCap::Square) => KurboCap::Square,
    Some(StrokeCap::Flat) | None => KurboCap::Butt,
  };
  style.start_cap = cap;
  style.end_cap = cap;
  if let Some(dash) = stroke.resolved_dash() {
    style = style.with_dashes(
      f64::from(stroke.dash_offset.0 * coordinate_scale),
      dash
        .iter()
        .map(|length| f64::from(length.0 * coordinate_scale)),
    );
  }
  style
}

pub(crate) fn path_kurbo_elements(path: &PathItem<'_>) -> Vec<kurbo::PathEl> {
  if !path.commands.is_empty() {
    return super::drawingml_geometry::mapped_path_elements(
      &path.commands,
      super::drawingml_geometry::kurbo_point,
    );
  }
  let Some(first) = path.points.first() else {
    return Vec::new();
  };
  let mut output = BezPath::new();
  output.move_to((f64::from(first.x.0), f64::from(first.y.0)));
  for point in &path.points[1..] {
    output.line_to((f64::from(point.x.0), f64::from(point.y.0)));
  }
  if path.closed {
    output.close_path();
  }
  output.into_elements()
}

fn kurbo_rect(bounds: kurbo::Rect) -> Option<Rect> {
  if !bounds.x0.is_finite()
    || !bounds.y0.is_finite()
    || !bounds.x1.is_finite()
    || !bounds.y1.is_finite()
    || bounds.x0 > bounds.x1
    || bounds.y0 > bounds.y1
  {
    return None;
  }
  Some(Rect {
    origin: Point {
      x: Pt(bounds.x0 as f32),
      y: Pt(bounds.y0 as f32),
    },
    size: Size {
      width: Pt(bounds.width() as f32),
      height: Pt(bounds.height() as f32),
    },
  })
}

fn points_bounds(points: &[Point]) -> Option<Rect> {
  let first = points.first()?;
  let (mut left, mut top, mut right, mut bottom) = (first.x.0, first.y.0, first.x.0, first.y.0);
  for point in &points[1..] {
    left = left.min(point.x.0);
    top = top.min(point.y.0);
    right = right.max(point.x.0);
    bottom = bottom.max(point.y.0);
  }
  Some(Rect {
    origin: Point {
      x: Pt(left),
      y: Pt(top),
    },
    size: Size {
      width: Pt(right - left),
      height: Pt(bottom - top),
    },
  })
}

pub(crate) fn union_optional_rect(first: Option<Rect>, second: Option<Rect>) -> Option<Rect> {
  match (first, second) {
    (None, other) | (other, None) => other,
    (Some(first), Some(second)) => {
      let left = first.origin.x.0.min(second.origin.x.0);
      let top = first.origin.y.0.min(second.origin.y.0);
      let right =
        (first.origin.x.0 + first.size.width.0).max(second.origin.x.0 + second.size.width.0);
      let bottom =
        (first.origin.y.0 + first.size.height.0).max(second.origin.y.0 + second.size.height.0);
      Some(Rect {
        origin: Point {
          x: Pt(left),
          y: Pt(top),
        },
        size: Size {
          width: Pt(right - left),
          height: Pt(bottom - top),
        },
      })
    }
  }
}

struct PathEndpoints {
  start: (f32, f32),
  start_outward: (f32, f32),
  start_curved: bool,
  end: (f32, f32),
  end_outward: (f32, f32),
  end_curved: bool,
}

fn path_endpoints(path: &PathItem<'_>) -> Option<PathEndpoints> {
  open_endpoints(&path.commands, &path.points, path.closed)
}

fn open_endpoints(
  commands: &[PathCommand],
  points: &[Point],
  closed: bool,
) -> Option<PathEndpoints> {
  if closed {
    return None;
  }
  if commands.is_empty() {
    let [first, ..] = points else {
      return None;
    };
    let last = points[points.len() - 1];
    let second = points.iter().find(|point| *point != first)?;
    let penultimate = points.iter().rev().find(|point| **point != last)?;
    return Some(PathEndpoints {
      start: (first.x.0, first.y.0),
      start_curved: false,
      end_curved: false,
      start_outward: normalized_direction(second.x.0, second.y.0, first.x.0, first.y.0)?,
      end: (last.x.0, last.y.0),
      end_outward: normalized_direction(penultimate.x.0, penultimate.y.0, last.x.0, last.y.0)?,
    });
  }
  let mut first = None;
  let mut first_tangent = None;
  let mut current = None;
  let mut last_tangent = None;
  for command in commands {
    match *command {
      PathCommand::MoveTo(point) => {
        current = Some((point.x.0, point.y.0));
        first.get_or_insert((point.x.0, point.y.0));
      }
      PathCommand::LineTo(point) => {
        let start = current?;
        let end = (point.x.0, point.y.0);
        // A collapsed connector segment does not replace the adjacent
        // nonzero tangent used by the endpoint decoration.
        if start != end {
          first_tangent.get_or_insert((start, end, false));
          last_tangent = Some((start, end, false));
        }
        current = Some(end);
      }
      PathCommand::CubicTo {
        control1,
        control2,
        end,
      } => {
        let start = current?;
        let control1 = (control1.x.0, control1.y.0);
        let control2 = (control2.x.0, control2.y.0);
        let end = (end.x.0, end.y.0);
        if let Some(next) = [control1, control2, end].into_iter().find(|p| *p != start) {
          first_tangent.get_or_insert((start, next, true));
        }
        if let Some(prev) = [control2, control1, start].into_iter().find(|p| *p != end) {
          last_tangent = Some((prev, end, true));
        }
        current = Some(end);
      }
      PathCommand::Close => return None,
    }
  }
  let first = first?;
  let (first_from, first_to, start_curved) = first_tangent?;
  let (last_from, last, end_curved) = last_tangent?;
  Some(PathEndpoints {
    start: first,
    start_curved,
    end_curved,
    start_outward: normalized_direction(first_to.0, first_to.1, first_from.0, first_from.1)?,
    end: last,
    end_outward: normalized_direction(last_from.0, last_from.1, last.0, last.1)?,
  })
}

fn normalized_direction(from_x: f32, from_y: f32, to_x: f32, to_y: f32) -> Option<(f32, f32)> {
  let dx = to_x - from_x;
  let dy = to_y - from_y;
  let length = dx.hypot(dy);
  (length > f32::EPSILON).then_some((dx / length, dy / length))
}

#[derive(Clone, Copy)]
enum MarkerScale {
  FixedOutput,
  Flat,
  SlideSolid,
  CurvedArrow,
}
impl MarkerScale {
  fn baseline(self, marker: StrokeEnd, width: f32) -> f32 {
    match self {
      Self::SlideSolid => width,
      Self::Flat | Self::CurvedArrow => width.max(2.0),
      Self::FixedOutput if marker.kind == StrokeEndKind::Triangle => {
        width.max(MIN_TRIANGLE_BASE_PT)
      }
      Self::FixedOutput => width.max(MIN_MARKER_BASE_PT),
    }
  }
}
fn marker_dimensions(marker: StrokeEnd, line_width: f32, scale: MarkerScale) -> (f32, f32) {
  let is_open_arrow = marker.kind == StrokeEndKind::Arrow;
  let baseline = scale.baseline(marker, line_width);
  if marker.kind == StrokeEndKind::Arrow
    && marker.width == StrokeEndSize::Medium
    && marker.length == StrokeEndSize::Medium
    && line_width < baseline
  {
    return (
      3.5 * baseline + (3.0_f32.sqrt() / 2.0) * line_width,
      3.0 * baseline + 0.75 * line_width,
    );
  }
  (
    marker_size_factor(marker.width, is_open_arrow) * baseline,
    marker_size_factor(marker.length, is_open_arrow) * baseline,
  )
}

fn marker_size_factor(size: StrokeEndSize, is_open_arrow: bool) -> f32 {
  match (size, is_open_arrow) {
    (StrokeEndSize::Small, false) => 2.0,
    (StrokeEndSize::Medium, false) => 3.0,
    (StrokeEndSize::Large, false) => 5.0,
    (StrokeEndSize::Small, true) => 2.5,
    (StrokeEndSize::Medium, true) => 3.5,
    (StrokeEndSize::Large, true) => 5.5,
  }
}

fn uses_stroked_open_arrow(marker: StrokeEnd, line_width: f32) -> bool {
  // Once the authored line width drives the marker scale, Word fixed output
  // paints an open arrow as a round-capped V and ends the shaft one line width
  // before its tip. Keep the fixed-minimum LibreOffice polygon below this
  // boundary; thin and hairline Office goldens exercise that distinct shape.
  marker.kind == StrokeEndKind::Arrow && line_width >= MIN_MARKER_BASE_PT
}

fn stroked_open_arrow(
  marker: StrokeEnd,
  endpoint: (f32, f32),
  outward: (f32, f32),
  stroke: &Stroke<'_>,
  scale: MarkerScale,
) -> Option<StrokedOpenArrowMarker> {
  if marker.kind != StrokeEndKind::Arrow {
    return None;
  }
  let baseline = scale.baseline(marker, stroke.width.0);
  let radius = stroke.width.0 / 2.0;
  let (half_width, base_offset, miter_inset) =
    if matches!(scale, MarkerScale::Flat | MarkerScale::CurvedArrow) {
      let arrow = OfficeArtOpenArrow::from_marker(marker);
      let inset = arrow.tip
        * if matches!(scale, MarkerScale::CurvedArrow) {
          baseline
        } else {
          stroke.width.0
        };
      (
        arrow.half_width * baseline,
        arrow.length * baseline + inset,
        inset,
      )
    } else {
      if stroke.width.0 < baseline {
        return None;
      }
      let marker_width = marker_size_factor(marker.width, true) * baseline;
      let marker_length = marker_size_factor(marker.length, true) * baseline;
      let half_width = marker_width / 2.0;
      let base_offset = marker_length + radius;
      let coefficient = half_width * half_width - radius * radius;
      let linear = 2.0 * radius * radius * base_offset;
      let constant = -radius * radius * (half_width * half_width + base_offset * base_offset);
      let discriminant = linear * linear - 4.0 * coefficient * constant;
      let miter_inset = if coefficient > f32::EPSILON && discriminant >= 0.0 {
        (-linear + discriminant.sqrt()) / (2.0 * coefficient)
      } else {
        radius
      };
      (half_width, base_offset, miter_inset)
    };
  let perpendicular = (-outward.1, outward.0);
  let point = |back: f32, across: f32| Point {
    x: Pt(endpoint.0 - outward.0 * back + perpendicular.0 * across),
    y: Pt(endpoint.1 - outward.1 * back + perpendicular.1 * across),
  };
  let left = point(base_offset, -half_width);
  let apex = point(miter_inset, 0.0);
  let right = point(base_offset, half_width);
  let cap_bounds = |point: Point| Rect {
    origin: Point {
      x: Pt(point.x.0 - radius),
      y: Pt(point.y.0 - radius),
    },
    size: Size {
      width: Pt(stroke.width.0),
      height: Pt(stroke.width.0),
    },
  };
  let tip_bounds = Rect {
    origin: Point {
      x: Pt(endpoint.0),
      y: Pt(endpoint.1),
    },
    size: Size::default(),
  };
  let bounds = union_optional_rect(
    union_optional_rect(Some(cap_bounds(left)), Some(cap_bounds(right))),
    Some(tip_bounds),
  )?;
  Some(StrokedOpenArrowMarker {
    points: [left, apex, right],
    width: stroke.width,
    bounds,
  })
}

fn marker_polygon(
  marker: StrokeEnd,
  endpoint: (f32, f32),
  outward: (f32, f32),
  stroke: &Stroke<'_>,
  scale: MarkerScale,
) -> Option<Vec<Point>> {
  if marker.kind == StrokeEndKind::None
    || marker.kind == StrokeEndKind::Arrow
      && (matches!(scale, MarkerScale::Flat | MarkerScale::CurvedArrow)
        || stroke.width.0 >= scale.baseline(marker, stroke.width.0))
  {
    return None;
  }
  let (width, length) = marker_dimensions(marker, stroke.width.0, scale);
  let centered = matches!(marker.kind, StrokeEndKind::Diamond | StrokeEndKind::Oval);
  let line_half_width = (50.0 * stroke.width.0 / width).max(1.0);
  let points: &[(f32, f32)] = match marker.kind {
    StrokeEndKind::Triangle => &[(50.0, 0.0), (100.0, 100.0), (0.0, 100.0)],
    StrokeEndKind::Stealth => &[(50.0, 0.0), (100.0, 100.0), (50.0, 60.0), (0.0, 100.0)],
    StrokeEndKind::Diamond => &[(50.0, 0.0), (100.0, 50.0), (50.0, 100.0), (0.0, 50.0)],
    StrokeEndKind::Oval => &[
      (50.0, 0.0),
      (75.0, 7.0),
      (93.0, 25.0),
      (100.0, 50.0),
      (93.0, 75.0),
      (75.0, 93.0),
      (50.0, 100.0),
      (25.0, 93.0),
      (7.0, 75.0),
      (0.0, 50.0),
      (7.0, 25.0),
      (25.0, 7.0),
    ],
    StrokeEndKind::Arrow => &[
      (50.0, 0.0),
      (100.0, 100.0 - line_half_width * 1.5),
      (100.0 - line_half_width * 1.5, 100.0),
      (50.0 + line_half_width, 5.5 * line_half_width),
      (50.0 + line_half_width, 100.0),
      (50.0 - line_half_width, 100.0),
      (50.0 - line_half_width, 5.5 * line_half_width),
      (line_half_width * 1.5, 100.0),
      (0.0, 100.0 - line_half_width * 1.5),
    ],
    StrokeEndKind::None => return None,
  };
  let perpendicular = (-outward.1, outward.0);
  Some(
    points
      .iter()
      .map(|&(x, y)| {
        let across = (x / 100.0 - 0.5) * width;
        let back = (y / 100.0 - if centered { 0.5 } else { 0.0 }) * length;
        Point {
          x: Pt(endpoint.0 - outward.0 * back + perpendicular.0 * across),
          y: Pt(endpoint.1 - outward.1 * back + perpendicular.1 * across),
        }
      })
      .collect(),
  )
}

#[cfg(test)]
mod tests {
  use super::*;
  use ooxmlsdk::sdk::SdkType;

  #[test]
  fn slide_triangle_follows_the_chord_across_a_tight_bend() {
    let point = |x, y| Point { x: Pt(x), y: Pt(y) };
    let marker = Some(StrokeEnd {
      kind: StrokeEndKind::Triangle,
      width: StrokeEndSize::Medium,
      length: StrokeEndSize::Medium,
    });
    let stroke = Stroke {
      width: Pt(1.5),
      tail_end: marker,
      ..Default::default()
    };
    let path = PathItem {
      commands: vec![
        PathCommand::MoveTo(point(185., 17.875)),
        PathCommand::CubicTo {
          control1: point(92.5, 17.875),
          control2: point(0., 8.9375),
          end: point(0., 0.),
        },
      ],
      ..Default::default()
    };
    let mut ends = path_endpoints(&path).unwrap();
    let shaft = slide_triangle_shaft(&path, &stroke, &mut ends).unwrap();
    let (x, y) = ends.end_outward;
    // Native fixed output places the base midpoint 6 pt from the tip.
    assert!((6. * x + 4.82).abs() < 0.03);
    assert!((6. * y + 3.58).abs() < 0.03);
    let kurbo::PathEl::LineTo(last) = shaft.elements().last().unwrap() else {
      panic!()
    };
    assert!((last.distance(kurbo::Point::ORIGIN) - 5.).abs() < 0.001);
  }

  #[test]
  fn slide_solid_caps_scale_with_a_one_point_pen() {
    for kind in [
      StrokeEndKind::Arrow,
      StrokeEndKind::Triangle,
      StrokeEndKind::Oval,
    ] {
      let make = |scale| {
        let start = Point {
          x: Pt(0.0),
          y: Pt(0.0),
        };
        let end = Point {
          x: Pt(40.0 * scale),
          y: Pt(0.0),
        };
        let stroke = Stroke {
          width: Pt(scale),
          tail_end: Some(StrokeEnd {
            kind,
            width: StrokeEndSize::Medium,
            length: StrokeEndSize::Medium,
          }),
          ..Default::default()
        };
        let path = PathItem {
          bounds: crate::model::common_rect(0.0, 0.0, end.x.0, 0.0),
          points: vec![start, end],
          commands: Vec::new(),
          closed: false,
          fill: crate::common::Fill::None,
          stroke: Some(stroke.clone()),
        };
        let cap = solid_path_pen(&path, &stroke).unwrap().bounding_box();
        let window = slide_connector_camera_bounds(&path, kurbo::Affine::IDENTITY).unwrap();
        (
          cap.width(),
          cap.height(),
          window.size.width.0,
          window.size.height.0,
        )
      };
      let one = make(1.0);
      let two = make(2.0);
      assert!((two.0 - 2.0 * one.0).abs() < 0.01);
      assert!((two.1 - 2.0 * one.1).abs() < 0.01);
      assert!((two.2 - 2.0 * one.2).abs() < 0.001);
      assert!((two.3 - 2.0 * one.3).abs() < 0.001);
    }
  }

  #[test]
  fn triangle_stroke_consumes_shaft_and_preserves_marker_winding() {
    let point = |x, y| Point { x: Pt(x), y: Pt(y) };
    let triangle = StrokeEnd {
      kind: StrokeEndKind::Triangle,
      width: StrokeEndSize::Medium,
      length: StrokeEndSize::Medium,
    };
    for width in [1.0, 2.0, 6.0, 12.0] {
      for cap in [StrokeCap::Flat, StrokeCap::Square, StrokeCap::Round] {
        for ends in [(true, false), (false, true), (true, true)] {
          let stroke = Stroke {
            width: Pt(width),
            cap: Some(cap),
            head_end: ends.0.then_some(triangle),
            tail_end: ends.1.then_some(triangle),
            ..Stroke::default()
          };
          let commands = drawingml_triangle_stroke_outline(
            &[],
            &[point(0.0, 0.0), point(120.0, 0.0)],
            false,
            &stroke,
          )
          .unwrap();
          let path = BezPath::from_vec(super::super::drawingml_geometry::mapped_path_elements(
            &commands,
            |point| kurbo::Point::new(f64::from(point.x.0), f64::from(point.y.0)),
          ));
          assert_ne!(path.winding(kurbo::Point::new(60.0, 0.0)), 0);
          let marker_length = f64::from(width.max(2.0) * 3.0);
          for (head, enabled) in [(true, ends.0), (false, ends.1)] {
            if !enabled {
              continue;
            }
            let x = if head {
              marker_length - 0.25
            } else {
              120.0 - marker_length + 0.25
            };
            assert_eq!(
              path.winding(kurbo::Point::new(x, 0.0)),
              2,
              "same winding in shaft/marker overlap"
            );
            let x = if head { 0.1 } else { 119.9 };
            assert_eq!(
              path.winding(kurbo::Point::new(x, f64::from(width) * 0.4)),
              0,
              "shaft must not leave a square corner at the triangle tip"
            );
          }
        }
      }
    }
  }

  #[test]
  fn triangle_stroke_retains_rotation_and_unsupported_stroke_owners() {
    let point = |x, y| Point { x: Pt(x), y: Pt(y) };
    let mut stroke = Stroke {
      width: Pt(1.0),
      tail_end: Some(StrokeEnd {
        kind: StrokeEndKind::Triangle,
        width: StrokeEndSize::Medium,
        length: StrokeEndSize::Small,
      }),
      ..Stroke::default()
    };
    let input = [
      PathCommand::MoveTo(point(30.0, 20.0)),
      PathCommand::LineTo(point(30.0, 140.0)),
    ];
    let commands = drawingml_triangle_stroke_outline(&input, &[], false, &stroke).unwrap();
    let path = BezPath::from_vec(super::super::drawingml_geometry::mapped_path_elements(
      &commands,
      |point| kurbo::Point::new(f64::from(point.x.0), f64::from(point.y.0)),
    ));
    let bounds = path.bounding_box();
    assert_eq!(bounds, kurbo::Rect::new(27.0, 20.0, 33.0, 140.0));
    stroke.preset_dash = Some(StrokeDashPreset::Dash);
    assert!(drawingml_triangle_stroke_outline(&input, &[], false, &stroke).is_none());
    stroke.preset_dash = None;
    assert!(drawingml_triangle_stroke_outline(&input, &[], true, &stroke).is_none());
    stroke.head_end = Some(StrokeEnd {
      kind: StrokeEndKind::Arrow,
      ..stroke.tail_end.unwrap()
    });
    assert!(drawingml_triangle_stroke_outline(&input, &[], false, &stroke).is_none());
  }

  #[test]
  fn marker_endpoint_directions_ignore_repeated_vertices() {
    let start = Point {
      x: Pt(0.0),
      y: Pt(0.0),
    };
    let corner = Point {
      x: Pt(10.0),
      y: Pt(0.0),
    };
    let end = Point {
      x: Pt(10.0),
      y: Pt(10.0),
    };
    for leading in 1..=3 {
      for trailing in 1..=3 {
        let mut points = vec![start; leading];
        points.push(corner);
        points.extend(std::iter::repeat_n(end, trailing));
        let mut path = PathItem {
          bounds: Rect::default(),
          points: points.clone(),
          commands: Vec::new(),
          closed: false,
          fill: crate::common::Fill::None,
          stroke: None,
        };
        let check = |path: &PathItem<'_>| {
          let endpoints = path_endpoints(path).expect("nondegenerate path");
          assert_eq!(endpoints.start, (0.0, 0.0));
          assert_eq!(endpoints.end, (10.0, 10.0));
          assert_eq!(endpoints.start_outward, (-1.0, 0.0));
          assert_eq!(endpoints.end_outward, (0.0, 1.0));
        };
        check(&path);
        let commands = std::iter::once(PathCommand::MoveTo(start))
          .chain(points.iter().skip(1).copied().map(PathCommand::LineTo))
          .collect::<Vec<_>>();
        path.commands = commands;
        check(&path);
        path.closed = true;
        assert!(path_endpoints(&path).is_none());
      }
    }
  }

  #[test]
  fn actual_outline_merge_preserves_unmodified_theme_fields() {
    let themed = a::Outline::from_bytes(
      br##"<a:ln xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
          w="25400" cap="flat" cmpd="dbl" algn="in">
        <a:solidFill><a:schemeClr val="phClr"/></a:solidFill>
        <a:prstDash val="dash"/><a:miter lim="400000"/>
        <a:headEnd type="triangle" w="lg" len="lg"/>
        <a:tailEnd type="diamond" w="med" len="sm"/>
      </a:ln>"##,
    )
    .expect("theme outline");
    let direct = a::Outline::from_bytes(
      br##"<a:ln xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" cap="rnd">
        <a:solidFill><a:srgbClr val="112233"/></a:solidFill>
        <a:headEnd w="sm"/>
      </a:ln>"##,
    )
    .expect("direct outline");

    let merged = merge_outlines(Some(&themed), Some(&direct)).expect("actual outline");

    assert_eq!(merged.width.map(i64::from), Some(25_400));
    assert_eq!(merged.cap_type, Some(a::LineCapValues::Round));
    assert_eq!(
      merged.compound_line_type,
      Some(a::CompoundLineValues::Double)
    );
    assert_eq!(merged.alignment, Some(a::PenAlignmentValues::Insert));
    assert!(matches!(
      merged.outline_choice1,
      Some(a::OutlineChoice::SolidFill(ref fill))
        if matches!(fill.solid_fill_choice, Some(a::SolidFillChoice::RgbColorModelHex(_)))
    ));
    assert!(matches!(
      merged.outline_choice2,
      Some(a::OutlineChoice2::PresetDash(ref dash))
        if dash.val == Some(a::PresetLineDashValues::Dash)
    ));
    assert!(matches!(
      merged.outline_choice3,
      Some(a::OutlineChoice3::Miter(_))
    ));
    let head = merged.head_end.expect("merged head end");
    assert_eq!(head.r#type, Some(a::LineEndValues::Triangle));
    assert_eq!(head.width, Some(a::LineEndWidthValues::Small));
    assert_eq!(head.length, Some(a::LineEndLengthValues::Large));
    let tail = merged.tail_end.expect("inherited tail end");
    assert_eq!(tail.r#type, Some(a::LineEndValues::Diamond));
    assert_eq!(tail.width, Some(a::LineEndWidthValues::Medium));
    assert_eq!(tail.length, Some(a::LineEndLengthValues::Small));
  }

  #[test]
  fn actual_outline_merge_honors_no_fill_and_nested_fill_inheritance() {
    let themed = a::Outline::from_bytes(
      br##"<a:ln xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" w="25400">
        <a:solidFill><a:schemeClr val="phClr"/></a:solidFill>
      </a:ln>"##,
    )
    .expect("theme outline");
    let colorless_direct = a::Outline::from_bytes(
      br#"<a:ln xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:solidFill/></a:ln>"#,
    )
    .expect("colorless direct outline");
    let inherited_color =
      merge_outlines(Some(&themed), Some(&colorless_direct)).expect("actual outline");
    assert!(matches!(
      inherited_color.outline_choice1,
      Some(a::OutlineChoice::SolidFill(ref fill))
        if matches!(fill.solid_fill_choice, Some(a::SolidFillChoice::SchemeColor(_)))
    ));

    let no_fill = a::Outline::from_bytes(
      br#"<a:ln xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:noFill/></a:ln>"#,
    )
    .expect("no-fill direct outline");
    let suppressed = merge_outlines(Some(&themed), Some(&no_fill)).expect("actual outline");
    assert!(matches!(
      suppressed.outline_choice1,
      Some(a::OutlineChoice::NoFill(_))
    ));
    assert_eq!(suppressed.width.map(i64::from), Some(25_400));
  }

  #[test]
  fn complete_drawingml_outline_uses_round_join_when_omitted() {
    let outline = a::Outline::default();
    let mut complete = Stroke::default();
    apply_outline_style(&mut complete, &outline);
    assert_eq!(complete.join, Some(StrokeJoin::Round));

    // A partial direct outline has no authority to erase an inherited join.
    // This path deliberately remains distinct from terminal outline
    // conversion above.
    let mut inherited = Stroke {
      join: Some(StrokeJoin::Miter { limit: Some(8.0) }),
      ..Stroke::default()
    };
    apply_outline_style_over_inherited(&mut inherited, &outline);
    assert_eq!(inherited.join, Some(StrokeJoin::Miter { limit: Some(8.0) }));
  }

  #[test]
  fn office_preset_round_join_exception_matches_the_documented_shape_set() {
    let documented = [
      a::ShapeTypeValues::Cube,
      a::ShapeTypeValues::Moon,
      a::ShapeTypeValues::Chevron,
      a::ShapeTypeValues::EllipseRibbon,
      a::ShapeTypeValues::EllipseRibbon2,
      a::ShapeTypeValues::Plus,
      a::ShapeTypeValues::RightArrow,
      a::ShapeTypeValues::StripedRightArrow,
      a::ShapeTypeValues::NotchedRightArrow,
      a::ShapeTypeValues::LeftArrowCallout,
      a::ShapeTypeValues::LeftRightArrowCallout,
      a::ShapeTypeValues::UpDownArrowCallout,
      a::ShapeTypeValues::QuadArrowCallout,
      a::ShapeTypeValues::Star4,
      a::ShapeTypeValues::Star5,
      a::ShapeTypeValues::Star8,
      a::ShapeTypeValues::Star10,
      a::ShapeTypeValues::Star12,
      a::ShapeTypeValues::Star16,
      a::ShapeTypeValues::Star24,
      a::ShapeTypeValues::Star32,
      a::ShapeTypeValues::UpArrow,
      a::ShapeTypeValues::DownArrow,
      a::ShapeTypeValues::UpDownArrow,
      a::ShapeTypeValues::LeftUpArrow,
      a::ShapeTypeValues::BentUpArrow,
      a::ShapeTypeValues::MathPlus,
      a::ShapeTypeValues::MathMinus,
      a::ShapeTypeValues::MathMultiply,
      a::ShapeTypeValues::MathEqual,
      a::ShapeTypeValues::MathNotEqual,
    ];
    for preset in documented {
      let mut stroke = Stroke {
        join: Some(StrokeJoin::Round),
        ..Stroke::default()
      };
      apply_office_preset_shape_round_join_exception(&mut stroke, Some(preset));
      assert_eq!(
        stroke.join,
        Some(StrokeJoin::Miter { limit: Some(8.0) }),
        "{preset:?}"
      );
    }

    for preset in [
      a::ShapeTypeValues::RoundRectangle,
      a::ShapeTypeValues::Ellipse,
      a::ShapeTypeValues::Triangle,
      a::ShapeTypeValues::Frame,
      a::ShapeTypeValues::Star6,
      a::ShapeTypeValues::Star7,
    ] {
      let mut stroke = Stroke {
        join: Some(StrokeJoin::Round),
        ..Stroke::default()
      };
      apply_office_preset_shape_round_join_exception(&mut stroke, Some(preset));
      assert_eq!(stroke.join, Some(StrokeJoin::Round), "{preset:?}");
    }

    for join in [StrokeJoin::Bevel, StrokeJoin::Miter { limit: Some(3.0) }] {
      let mut stroke = Stroke {
        join: Some(join),
        ..Stroke::default()
      };
      apply_office_preset_shape_round_join_exception(&mut stroke, Some(a::ShapeTypeValues::Star5));
      assert_eq!(stroke.join, Some(join));
    }
  }

  use crate::common::{Color, Fill};

  fn rectangle_path() -> PathItem<'static> {
    PathItem {
      bounds: Rect {
        origin: Point {
          x: Pt(10.0),
          y: Pt(20.0),
        },
        size: Size {
          width: Pt(20.0),
          height: Pt(20.0),
        },
      },
      commands: vec![
        PathCommand::MoveTo(Point {
          x: Pt(10.0),
          y: Pt(20.0),
        }),
        PathCommand::LineTo(Point {
          x: Pt(30.0),
          y: Pt(20.0),
        }),
        PathCommand::LineTo(Point {
          x: Pt(30.0),
          y: Pt(40.0),
        }),
        PathCommand::LineTo(Point {
          x: Pt(10.0),
          y: Pt(40.0),
        }),
        PathCommand::Close,
      ],
      closed: true,
      fill: Fill::None,
      ..PathItem::default()
    }
  }

  fn visible_stroke(width: f32) -> Stroke<'static> {
    Stroke {
      width: Pt(width),
      color: Color {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
      },
      cap: Some(StrokeCap::Flat),
      join: Some(StrokeJoin::Miter { limit: Some(10.0) }),
      ..Stroke::default()
    }
  }

  fn assert_rect_close(actual: Rect, expected: Rect) {
    assert!((actual.origin.x.0 - expected.origin.x.0).abs() < 0.001);
    assert!((actual.origin.y.0 - expected.origin.y.0).abs() < 0.001);
    assert!((actual.size.width.0 - expected.size.width.0).abs() < 0.001);
    assert!((actual.size.height.0 - expected.size.height.0).abs() < 0.001);
  }

  #[test]
  fn closed_shape_solid_geometry_keeps_fill_and_hollow_outline_distinct() {
    for curve in [false, true] {
      for reverse in [false, true] {
        for width in [1.0, 2.0, 4.0] {
          let mut path = rectangle_path();
          if curve {
            path.commands = super::super::drawingml_geometry::bez_path_commands(
              kurbo::Ellipse::new((20.0, 30.0), (10.0, 10.0), 0.0).to_path(0.00001),
            );
          }
          if reverse {
            path.commands = super::super::drawingml_geometry::bez_path_commands(
              BezPath::from_vec(path_kurbo_elements(&path)).reverse_subpaths(),
            );
          }
          path.stroke = Some(visible_stroke(width));
          for filled in [false, true] {
            path.fill = if filled {
              Fill::Solid(Color {
                r: 1,
                g: 2,
                b: 3,
                a: 255,
              })
            } else {
              Fill::None
            };
            let (commands, bounds) = closed_shape_solid_geometry(&path).unwrap();
            let geometry =
              BezPath::from_vec(super::super::drawingml_geometry::mapped_path_elements(
                &commands,
                super::super::drawingml_geometry::kurbo_point,
              ));
            assert_eq!(geometry.winding(kurbo::Point::new(20.0, 30.0)) != 0, filled);
            assert_ne!(
              geometry.winding(kurbo::Point::new(10.0 - f64::from(width) * 0.25, 30.0)),
              0
            );
            assert_eq!(
              geometry.winding(kurbo::Point::new(10.0 - f64::from(width), 30.0)),
              0
            );
            assert_rect_close(
              bounds,
              Rect {
                origin: Point {
                  x: Pt(10.0 - width * 0.5),
                  y: Pt(20.0 - width * 0.5),
                },
                size: Size {
                  width: Pt(20.0 + width),
                  height: Pt(20.0 + width),
                },
              },
            );
          }
        }
      }
    }
  }

  #[test]
  fn closed_shape_solid_geometry_preserves_other_paint_and_path_owners() {
    let mut path = rectangle_path();
    path.stroke = Some(visible_stroke(2.0));
    path.fill = Fill::Solid(Color {
      r: 0,
      g: 0,
      b: 0,
      a: 128,
    });
    assert!(closed_shape_solid_geometry(&path).is_none());
    path.fill = Fill::None;
    for stroke in [
      Stroke {
        color: Color {
          r: 0,
          g: 0,
          b: 0,
          a: 128,
        },
        ..visible_stroke(2.0)
      },
      Stroke {
        alignment: Some(StrokeAlignment::Inside),
        ..visible_stroke(2.0)
      },
      Stroke {
        compound: Some(StrokeCompound::Double),
        ..visible_stroke(2.0)
      },
      Stroke {
        preset_dash: Some(StrokeDashPreset::Dash),
        ..visible_stroke(2.0)
      },
    ] {
      path.stroke = Some(stroke);
      assert!(closed_shape_solid_geometry(&path).is_none());
    }
    path.stroke = Some(visible_stroke(2.0));
    path.closed = false;
    assert!(closed_shape_solid_geometry(&path).is_none());
    path.closed = true;
    path.commands.extend(rectangle_path().commands);
    assert!(closed_shape_solid_geometry(&path).is_none());
  }

  #[test]
  fn centered_path_stroke_bounds_use_the_widened_geometry() {
    let bounds =
      path_stroke_bounds(&rectangle_path(), &visible_stroke(2.0)).expect("centered stroke bounds");

    assert_rect_close(
      bounds,
      Rect {
        origin: Point {
          x: Pt(9.0),
          y: Pt(19.0),
        },
        size: Size {
          width: Pt(22.0),
          height: Pt(22.0),
        },
      },
    );
  }

  #[test]
  fn square_cap_is_part_of_open_path_stroke_bounds() {
    let path = PathItem {
      bounds: Rect {
        origin: Point {
          x: Pt(10.0),
          y: Pt(20.0),
        },
        size: Size {
          width: Pt(20.0),
          height: Pt(0.0),
        },
      },
      commands: vec![
        PathCommand::MoveTo(Point {
          x: Pt(10.0),
          y: Pt(20.0),
        }),
        PathCommand::LineTo(Point {
          x: Pt(30.0),
          y: Pt(20.0),
        }),
      ],
      closed: false,
      fill: Fill::None,
      ..PathItem::default()
    };
    let mut stroke = visible_stroke(4.0);
    stroke.cap = Some(StrokeCap::Square);

    let bounds = path_stroke_bounds(&path, &stroke).expect("square-cap stroke bounds");

    assert_rect_close(
      bounds,
      Rect {
        origin: Point {
          x: Pt(8.0),
          y: Pt(18.0),
        },
        size: Size {
          width: Pt(24.0),
          height: Pt(4.0),
        },
      },
    );
  }

  #[test]
  fn inset_and_transparent_strokes_do_not_expand_effect_source_bounds() {
    let path = rectangle_path();
    let mut inset = visible_stroke(4.0);
    inset.alignment = Some(StrokeAlignment::Inside);
    assert_rect_close(
      path_stroke_bounds(&path, &inset).expect("inset stroke bounds"),
      path.bounds,
    );

    let mut transparent = visible_stroke(4.0);
    transparent.color.a = 0;
    assert!(path_stroke_bounds(&path, &transparent).is_none());
  }

  #[test]
  fn transparent_stroke_geometry_still_allocates_the_authored_widened_bounds() {
    let path = rectangle_path();
    let visible = visible_stroke(4.0);
    let mut transparent = visible.clone();
    transparent.color.a = 0;

    let expected = path_stroke_geometry_bounds(&path, &visible).expect("visible geometry bounds");
    assert_rect_close(
      path_stroke_geometry_bounds(&path, &transparent)
        .expect("transparent authored geometry bounds"),
      expected,
    );
    assert!(path_stroke_bounds(&path, &transparent).is_none());
  }

  #[test]
  fn officeart_canvas_caps_match_observed_native_ranges() {
    use StrokeEndKind::{Arrow, Diamond, Oval, Stealth, Triangle};
    use StrokeEndSize::{Large, Medium, Small};

    // Actual GFX endpoint range at 600 DPI, in device pixels. These controls
    // independently vary the authored width, cap kind and size. In particular,
    // 1.5pt realizes to 13 pixels for bounds, versus 12 for device paint.
    for (kind, size, width_emu, radius_px) in [
      (Arrow, Medium, 9_525, 45.205_533_027_648_926),
      (Arrow, Medium, 19_050, 64.254_038_810_729_98),
      (Arrow, Medium, 38_100, 111.386_287_212_371_83),
      (Arrow, Large, 9_525, 59.838_289_260_864_26),
      (Arrow, Small, 9_525, 35.068_087_577_819_824),
      (Triangle, Medium, 9_525, 50.311_529_159_545_9),
      (Stealth, Medium, 9_525, 50.311_529_159_545_9),
      (Diamond, Medium, 9_525, 24.999_999_046_325_684),
      (Oval, Medium, 9_525, 24.999_999_046_325_684),
    ] {
      let mut path = PathItem {
        points: vec![
          Point::default(),
          Point {
            x: Pt(73.2),
            y: Pt(56.28),
          },
        ],
        ..PathItem::default()
      };
      let mut stroke = Stroke {
        width: Pt(width_emu as f32 / 12_700.0),
        drawingml_device: Some(Box::new(super::super::DrawingMlDeviceStroke {
          width_emu,
          emu_to_points: [1.0 / 12_700.0, 0.0, 0.0, 1.0 / 12_700.0],
          snap: true,
          realized_width_emu: None,
        })),
        tail_end: Some(StrokeEnd {
          kind,
          width: size,
          length: size,
        }),
        ..Stroke::default()
      };
      let radius_pt = radius_px as f32 * 72.0 / 600.0;
      for at_head in [false, true] {
        if at_head {
          path.points.reverse();
          stroke.head_end = stroke.tail_end.take();
        }
        let bounds = officeart_stroke_end_bounds(&path, &stroke, 600.0).unwrap();
        assert!((bounds.origin.x.0 - (73.2 - radius_pt)).abs() < 0.000_02);
        assert!((bounds.origin.y.0 - (56.28 - radius_pt)).abs() < 0.000_02);
        assert!((bounds.size.width.0 - 2.0 * radius_pt).abs() < 0.000_02);
        assert!((bounds.size.height.0 - 2.0 * radius_pt).abs() < 0.000_02);
      }
      path.closed = true;
      assert!(officeart_stroke_end_bounds(&path, &stroke, 600.0).is_none());
      path.closed = false;
      stroke.head_end = None;
      assert!(officeart_stroke_end_bounds(&path, &stroke, 600.0).is_none());
    }
  }

  #[test]
  fn medium_open_arrow_bounds_include_the_stroked_arm_envelope() {
    let path = PathItem {
      bounds: Rect {
        origin: Point::default(),
        size: Size {
          width: Pt(0.0),
          height: Pt(100.0),
        },
      },
      points: vec![
        Point::default(),
        Point {
          x: Pt(0.0),
          y: Pt(100.0),
        },
      ],
      commands: Vec::new(),
      closed: false,
      fill: Fill::None,
      stroke: None,
    };
    let stroke = Stroke {
      width: Pt(2.0),
      color: Color {
        r: 0,
        g: 0,
        b: 255,
        a: 255,
      },
      tail_end: Some(StrokeEnd {
        kind: StrokeEndKind::Arrow,
        width: StrokeEndSize::Medium,
        length: StrokeEndSize::Medium,
      }),
      ..Stroke::default()
    };

    let bounds = stroke_end_marker_bounds(&path, &stroke).expect("tail marker bounds");

    assert_eq!(bounds.origin.x.0, -4.5);
    assert_eq!(bounds.size.width.0, 9.0);
    assert_eq!(bounds.origin.y.0, 91.0);
    assert_eq!(bounds.size.height.0, 9.0);

    let [None, Some(StrokeMarkerGeometry::StrokedOpen { points, .. })] =
      path_markers(&path, &stroke)
    else {
      panic!("one open tail")
    };
    assert!((points[1].y.0 - 98.012_35).abs() < 0.000_1);
  }

  #[test]
  fn inline_arrow_uses_local_device_padding_before_rotation() {
    let commands = [
      PathCommand::MoveTo(Point {
        x: Pt(0.0),
        y: Pt(40.0),
      }),
      PathCommand::LineTo(Point::default()),
    ];
    let stroke = Stroke {
      width: Pt(1.0),
      tail_end: Some(StrokeEnd {
        kind: StrokeEndKind::Arrow,
        width: StrokeEndSize::Large,
        length: StrokeEndSize::Small,
      }),
      ..Stroke::default()
    };
    let bounds = inline_marker_bounds(&commands, &stroke).unwrap();
    assert_eq!((bounds.x0, bounds.x1), (-7.25, 7.25));
    assert_eq!((bounds.y0, bounds.y1), (-1.25, 1.25));
    let oval = Stroke {
      width: Pt(6.0),
      tail_end: Some(StrokeEnd {
        kind: StrokeEndKind::Oval,
        width: StrokeEndSize::Small,
        length: StrokeEndSize::Large,
      }),
      ..Stroke::default()
    };
    let bounds = inline_marker_bounds(&commands, &oval).unwrap();
    assert_eq!((bounds.y0, bounds.y1), (-18.75, 3.75));
  }
}
