use std::borrow::Cow;

use kurbo::{PathEl, Point as KurboPoint, flatten};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk::simple_type::DrawingmlPercentageValue;

use super::{
  Color, GradientFill, GradientInterpolation, GradientPath, GradientPathKind, GradientStop,
  PathCommand, Rect, RelativeRect, Transform,
};

const PATH_GRADIENT_BINARY_STEPS: usize = 10;
const OFFICE_DEFAULT_PATH_FOCUS: RelativeRect = RelativeRect {
  left: 0.5,
  top: 0.5,
  right: 0.5,
  bottom: 0.5,
};

/// OfficeArt and VML endpoint fills select an axial preset around either
/// half-focus. Word uses the midpoint throughout each axial interval.
pub(crate) fn legacy_linear_stops(
  primary: Color,
  secondary: Color,
  angle: f32,
  focus: f32,
) -> Vec<GradientStop<'static>> {
  let stop = |position, color| GradientStop {
    position,
    color,
    scheme: None,
  };
  legacy_linear_ramp(vec![stop(0., primary), stop(1., secondary)], angle, focus)
}

/// Orient the complete OfficeArt color table before reflecting an axial fill.
pub(crate) fn legacy_linear_ramp(
  mut stops: Vec<GradientStop<'static>>,
  angle: f32,
  focus: f32,
) -> Vec<GradientStop<'static>> {
  let axial = (0.25..=0.75).contains(&focus.abs());
  let primary_first = if axial {
    focus > 0.0
  } else {
    focus.abs() > 0.5
  };
  if primary_first == (angle < 0.) {
    stops.reverse();
    for stop in &mut stops {
      stop.position = 1. - stop.position;
    }
  }
  if axial {
    for stop in &mut stops {
      stop.position *= 0.5;
    }
    stops.reserve(stops.len().saturating_sub(1));
    for i in (1..stops.len()).rev() {
      let mut stop = stops[i - 1].clone();
      stop.position = 1. - stop.position;
      stops.push(stop);
    }
  }
  stops
}

/// Office paints a stop list without shade geometry as a horizontal gradient.
pub(crate) fn gradient_geometry(fill: &a::GradientFill) -> &a::GradientFillChoice {
  const HORIZONTAL: a::GradientFillChoice =
    a::GradientFillChoice::LinearGradientFill(a::LinearGradientFill {
      angle: None,
      scaled: None,
    });
  fill.gradient_fill_choice.as_ref().unwrap_or(&HORIZONTAL)
}

/// The Office fixed-output linear brush centers an opaque mirrored ramp.
/// Moving only its middle stop yields the same sampled PDF function in both
/// PowerPoint and Excel. An asymmetric or translucent list retains its stops.
pub(crate) fn normalize_mirrored_linear_stops(stops: &mut [GradientStop<'_>]) -> bool {
  if let [first, middle, last] = stops
    && first.position == 0.0
    && last.position == 1.0
    && first.color == last.color
    && first.color.a == u8::MAX
    && middle.color.a == u8::MAX
    && middle.position > 0.0
    && middle.position < 1.0
  {
    middle.position = 0.5;
    true
  } else {
    false
  }
}

pub(crate) fn transformed_linear_line(
  angle: Option<f32>,
  transform: kurbo::Affine,
  scaled: bool,
) -> Option<(super::Point, super::Point)> {
  if !transform.determinant().is_finite() || transform.determinant().abs() < f64::EPSILON {
    return None;
  }
  let (sin, cos) = f64::from(angle.unwrap_or_default()).to_radians().sin_cos();
  // For a:lin/@scaled (ECMA-376 §20.1.8.41), Word's PDF axis is normal
  // to the transformed constant-color lines. The unscaled angle is physical
  // before rotation and reflection. Express it in the unit rectangle first.
  let (cos, sin) = if scaled {
    (cos, sin)
  } else {
    let [a, b, c, d, _, _] = transform.as_coeffs();
    (cos * a.hypot(b), sin * c.hypot(d))
  };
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
  let point = |p: kurbo::Point| super::Point {
    x: super::Pt(p.x as f32),
    y: super::Pt(p.y as f32),
  };
  Some((
    point(center - direction * span),
    point(center + direction * span),
  ))
}

pub(crate) fn linear_gradient_line(
  bounds: Rect,
  angle_degrees: f32,
  scaled: bool,
) -> (super::Point, super::Point) {
  let angle = angle_degrees.to_radians();
  let mut direction_x = angle.cos();
  let mut direction_y = angle.sin();
  if scaled {
    // The angle is the normal of the color field in the unit rectangle.
    // Apply the inverse transpose of the shape scale. The common width ×
    // height factor cancels on normalization and avoids division by zero.
    direction_x *= bounds.size.height.0;
    direction_y *= bounds.size.width.0;
  }
  let length = direction_x.hypot(direction_y).max(f32::EPSILON);
  direction_x /= length;
  direction_y /= length;
  let half_span =
    (direction_x.abs() * bounds.size.width.0 + direction_y.abs() * bounds.size.height.0) / 2.0;
  let center_x = bounds.origin.x.0 + bounds.size.width.0 / 2.0;
  let center_y = bounds.origin.y.0 + bounds.size.height.0 / 2.0;
  (
    crate::model::common_point(
      center_x - direction_x * half_span,
      center_y - direction_y * half_span,
    ),
    crate::model::common_point(
      center_x + direction_x * half_span,
      center_y + direction_y * half_span,
    ),
  )
}

/// Resolves the style-link pass of MS-OI29500 2.1.1284. Gradient properties
/// merge only with another gradient. Stop lists and present relative rectangles
/// replace their inherited counterparts as whole elements; shade attributes
/// inherit only when their linear/path kinds agree.
pub(crate) fn inherit_properties<'a>(
  direct: &'a a::GradientFill,
  inherited: Option<&a::GradientFill>,
) -> Cow<'a, a::GradientFill> {
  let Some(inherited) = inherited else {
    return Cow::Borrowed(direct);
  };
  let mut actual = direct.clone();
  inherit_missing_properties(&mut actual, inherited);
  Cow::Owned(actual)
}

pub(crate) fn inherit_missing_properties(
  actual: &mut a::GradientFill,
  inherited: &a::GradientFill,
) {
  actual.flip = actual.flip.or(inherited.flip);
  if actual.rotate_with_shape.is_none() {
    actual.rotate_with_shape = inherited.rotate_with_shape;
  }
  if actual.gradient_stop_list.is_none() {
    actual.gradient_stop_list = inherited.gradient_stop_list.clone();
  }
  if actual.tile_rectangle.is_none() {
    actual.tile_rectangle = inherited.tile_rectangle.clone();
  }
  if actual.gradient_fill_choice.is_none() {
    actual.gradient_fill_choice = inherited.gradient_fill_choice.clone();
  } else {
    match (
      actual.gradient_fill_choice.as_mut(),
      inherited.gradient_fill_choice.as_ref(),
    ) {
      (
        Some(a::GradientFillChoice::LinearGradientFill(direct)),
        Some(a::GradientFillChoice::LinearGradientFill(parent)),
      ) => {
        direct.angle = direct.angle.or(parent.angle);
        if direct.scaled.is_none() {
          direct.scaled = parent.scaled;
        }
      }
      (
        Some(a::GradientFillChoice::PathGradientFill(direct)),
        Some(a::GradientFillChoice::PathGradientFill(parent)),
      ) => {
        direct.path = direct.path.or(parent.path);
        if direct.fill_to_rectangle.is_none() {
          direct.fill_to_rectangle = parent.fill_to_rectangle.clone();
        }
      }
      _ => {}
    }
  }
}

/// Resolves shared DrawingML path-gradient defaults and tile geometry.
///
/// ISO/IEC 29500 gives each attribute on a present `CT_RelativeRect` a
/// schema default of zero. Office's shape-property merge defaults are a
/// separate layer: when `fillToRect` itself is absent, all four focus insets
/// are 50%. Keeping those cases distinct is observable in presets such as
/// "From Top Left Corner", which writes only `r` and `b`.
pub(crate) fn resolve_path_gradient(
  source: &a::GradientFill,
  path: &a::PathGradientFill,
  shape_transform: Transform,
) -> GradientPath {
  let fill_to_shape = normalize_focus_rect(
    path
      .fill_to_rectangle
      .as_ref()
      .map(|rect| {
        drawingml_relative_rect(
          rect.left.as_ref(),
          rect.top.as_ref(),
          rect.right.as_ref(),
          rect.bottom.as_ref(),
        )
      })
      .unwrap_or(OFFICE_DEFAULT_PATH_FOCUS),
  );
  let tile = source.tile_rectangle.as_ref().map(|rect| {
    drawingml_relative_rect(
      rect.left.as_ref(),
      rect.top.as_ref(),
      rect.right.as_ref(),
      rect.bottom.as_ref(),
    )
  });
  let kind = match path.path.unwrap_or(a::PathShadeValues::Shape) {
    a::PathShadeValues::Shape => GradientPathKind::Shape,
    a::PathShadeValues::Circle => GradientPathKind::Circle,
    a::PathShadeValues::Rectangle => GradientPathKind::Rectangle,
  };
  let (fill_to, transform, mirror_tile) =
    resolve_path_gradient_tile(fill_to_shape, tile, shape_transform);
  GradientPath {
    kind,
    context: super::GradientPathContext::DrawingObject,
    fill_to,
    transform,
    mirror_tile,
  }
}

/// Binds a path-gradient transform expressed in owning-shape unit space to
/// final page bounds. This composes rather than replaces the transform so an
/// authored `tileRect` remains observable after deferred host layout.
pub fn bind_path_transform_to_bounds(normalized: Transform, bounds: Rect) -> Transform {
  Transform {
    m11: bounds.size.width.0 * normalized.m11,
    m12: bounds.size.height.0 * normalized.m12,
    m21: bounds.size.width.0 * normalized.m21,
    m22: bounds.size.height.0 * normalized.m22,
    dx: super::Pt(bounds.origin.x.0 + bounds.size.width.0 * normalized.dx.0),
    dy: super::Pt(bounds.origin.y.0 + bounds.size.height.0 * normalized.dy.0),
  }
}

fn drawingml_relative_rect(
  left: Option<&DrawingmlPercentageValue>,
  top: Option<&DrawingmlPercentageValue>,
  right: Option<&DrawingmlPercentageValue>,
  bottom: Option<&DrawingmlPercentageValue>,
) -> RelativeRect {
  let ratio = |value: Option<&DrawingmlPercentageValue>| {
    value.map(|value| value.as_ratio() as f32).unwrap_or(0.0)
  };
  RelativeRect {
    left: ratio(left),
    top: ratio(top),
    right: ratio(right),
    bottom: ratio(bottom),
  }
}

/// Converts the two authored edge positions into geometric focus bounds.
///
/// ISO/IEC 29500-1 §20.1.8.31 defines `fillToRect` as a rectangle whose
/// edges are offsets from the corresponding shape edges. Office-authored
/// content can place the nominal left edge to the right of the nominal right
/// edge. The equivalent VML represents that case with a negative `focussize`;
/// its fixed-output behavior clamps the negative extent to zero at the
/// authored `focusposition`. Preserve valid outsets, but collapse an inverted
/// axis at its leading edge instead of reflecting it across that edge.
pub(crate) fn normalize_focus_rect(rect: RelativeRect) -> RelativeRect {
  let authored_left = rect.left;
  let authored_top = rect.top;
  let authored_right = 1.0 - rect.right;
  let authored_bottom = 1.0 - rect.bottom;
  let right = authored_right.max(authored_left);
  let bottom = authored_bottom.max(authored_top);
  RelativeRect {
    left: authored_left,
    top: authored_top,
    right: 1.0 - right,
    bottom: 1.0 - bottom,
  }
}

fn resolve_path_gradient_tile(
  fill_to_shape: RelativeRect,
  tile: Option<RelativeRect>,
  shape_transform: Transform,
) -> (RelativeRect, Transform, bool) {
  let Some(tile) = tile else {
    return (fill_to_shape, shape_transform, false);
  };
  let tile_width = 1.0 - tile.left - tile.right;
  let tile_height = 1.0 - tile.top - tile.bottom;
  if tile_width.abs() <= f32::EPSILON || tile_height.abs() <= f32::EPSILON {
    return (fill_to_shape, shape_transform, false);
  }

  // ISO/IEC 29500-1 §20.1.8.59 maps the gradient to tileRect. Office keeps
  // fillToRect anchored to the owning shape, so convert the focus rectangle
  // to tile-unit coordinates before handing it to the common path sampler.
  let fill_to = RelativeRect {
    left: (fill_to_shape.left - tile.left) / tile_width,
    top: (fill_to_shape.top - tile.top) / tile_height,
    right: (fill_to_shape.right - tile.right) / tile_width,
    bottom: (fill_to_shape.bottom - tile.bottom) / tile_height,
  };
  let transform = Transform {
    m11: shape_transform.m11 * tile_width,
    m12: shape_transform.m12 * tile_width,
    m21: shape_transform.m21 * tile_height,
    m22: shape_transform.m22 * tile_height,
    dx: super::Pt(
      shape_transform.dx.0 + shape_transform.m11 * tile.left + shape_transform.m21 * tile.top,
    ),
    dy: super::Pt(
      shape_transform.dy.0 + shape_transform.m12 * tile.left + shape_transform.m22 * tile.top,
    ),
  };
  let mirror_tile = tile.left > 0.0 || tile.top > 0.0 || tile.right > 0.0 || tile.bottom > 0.0;
  (fill_to, transform, mirror_tile)
}

// GDI+ SetSigmaBellShape(1,1), 256 positions i/255. Retain the full
// floating-point blend before gamma correction; byte-quantizing the blend
// changes dark channels. Symmetric half-table of native API observations.
// The normalized Gaussian CDF over +/-2 sigma is an independent check
// (Wine gdiplus/brush.c); no source implementation is copied.
const SIGMA_HALF: [f32; 128] = [
  0.000000000,
  0.000900269,
  0.001831055,
  0.002_777_1,
  0.003768921,
  0.004_791_26,
  0.005844116,
  0.006_927_49,
  0.008041382,
  0.009185791,
  0.010375977,
  0.011581421,
  0.012832642,
  0.014129639,
  0.015457153,
  0.016815186,
  0.018218994,
  0.019_653_32,
  0.021133423,
  0.022659302,
  0.024215698,
  0.025817871,
  0.027_465_82,
  0.029159546,
  0.030883789,
  0.032669067,
  0.034484863,
  0.036361694,
  0.038269043,
  0.040237427,
  0.042251587,
  0.044311523,
  0.046417236,
  0.048568726,
  0.050_781_25,
  0.053_054_81,
  0.055358887,
  0.057_724,
  0.060150146,
  0.062_622_07,
  0.065_155_03,
  0.067733765,
  0.070373535,
  0.073_074_34,
  0.075_820_92,
  0.078_628_54,
  0.081_497_19,
  0.084_426_88,
  0.087402344,
  0.090_454_1,
  0.093551636,
  0.096710205,
  0.099_929_81,
  0.103_210_45,
  0.106552124,
  0.109954834,
  0.113_433_84,
  0.116_958_62,
  0.120_544_43,
  0.124191284,
  0.127_899_17,
  0.131_683_35,
  0.135_513_3,
  0.139_404_3,
  0.143_371_58,
  0.147_399_9,
  0.151_474,
  0.155_624_39,
  0.159_835_82,
  0.164_108_28,
  0.168_441_77,
  0.172_836_3,
  0.177_291_87,
  0.181_823_73,
  0.186_401_37,
  0.191_040_04,
  0.195_739_75,
  0.200_500_49,
  0.205_322_27,
  0.210_205_08,
  0.215_133_67,
  0.220_138_55,
  0.225_189_21,
  0.230_300_9,
  0.235_458_37,
  0.240_692_14,
  0.245_956_42,
  0.251_297,
  0.256_683_35,
  0.262_115_48,
  0.267_608_64,
  0.273_147_58,
  0.278_732_3,
  0.284_378_05,
  0.290_054_32,
  0.295_791_63,
  0.301_574_7,
  0.307_403_56,
  0.313_262_94,
  0.319_183_35,
  0.325_134_28,
  0.331_130_98,
  0.337_158_2,
  0.343_231_2,
  0.349_334_72,
  0.355_484,
  0.361_663_82,
  0.367_874_15,
  0.374_115,
  0.380_386_35,
  0.386_688_23,
  0.393_005_37,
  0.399_368_3,
  0.405_746_46,
  0.412_139_9,
  0.418_563_84,
  0.425_003_05,
  0.431_457_52,
  0.437_942_5,
  0.444_427_5,
  0.450_927_73,
  0.457_443_24,
  0.463_974,
  0.470_520_02,
  0.477_050_78,
  0.483_612_06,
  0.490_158_08,
  0.496_719_36,
];

pub fn office_sigma_blend(step: u8) -> f32 {
  let step = usize::from(step);
  if step < 128 {
    SIGMA_HALF[step]
  } else {
    1.0 - SIGMA_HALF[255 - step]
  }
}

pub fn resolved_stops(gradient: &GradientFill<'static>) -> Vec<GradientStop<'static>> {
  if gradient.interpolation == GradientInterpolation::PowerPointPreset {
    return powerpoint_preset_stops(&gradient.stops);
  }
  if gradient.interpolation == GradientInterpolation::OfficeArtPerChannelGamma {
    return office_art_resolved_stops(&gradient.stops);
  }
  if !matches!(
    gradient.interpolation,
    GradientInterpolation::PowerPointGammaSigma | GradientInterpolation::SigmaSrgb
  ) || gradient.stops.len() < 2
  {
    return gradient.stops.clone();
  }

  // Windows GDI+ SetSigmaBellShape(1, 1), retained as fixed samples so the
  // vector PDF and bounded effect raster use the same deterministic curve.
  const SIGMA_BLEND_U8: [u8; 33] = [
    0, 2, 5, 8, 12, 17, 22, 29, 36, 45, 54, 65, 76, 88, 101, 114, 128, 141, 154, 167, 179, 190,
    201, 210, 219, 226, 233, 238, 243, 247, 250, 253, 255,
  ];
  let mut stops = Vec::with_capacity((gradient.stops.len() - 1) * 32 + 1);
  for pair in gradient.stops.windows(2) {
    let start = &pair[0];
    let end = &pair[1];
    for (step, blend) in SIGMA_BLEND_U8[..32].iter().enumerate() {
      let position_ratio = step as f32 / 32.0;
      let blend = f32::from(*blend) / 255.0;
      stops.push(GradientStop {
        position: start.position + (end.position - start.position) * position_ratio,
        color: if gradient.interpolation == GradientInterpolation::SigmaSrgb {
          linear_color(start.color, end.color, blend)
        } else {
          gamma_correct_color(start.color, end.color, blend)
        },
        scheme: None,
      });
    }
  }
  stops.push(gradient.stops.last().expect("two gradient stops").clone());
  stops
}

fn powerpoint_preset_stops(stops: &[GradientStop<'static>]) -> Vec<GradientStop<'static>> {
  let Some(last) = stops.last() else {
    return Vec::new();
  };
  let mut resolved = Vec::with_capacity((stops.len() - 1) * 3 + 1);
  for pair in stops.windows(2) {
    let [start, end] = [&pair[0], &pair[1]];
    resolved.push(start.clone());
    if start.position == end.position {
      continue;
    }
    for ratio in [1.0_f32 / 3.0, 2.0 / 3.0] {
      // The brush blends normalized channels in single precision and truncates
      // to a byte. Interpolating the byte values directly changes exact thirds.
      let channel = |a: u8, b: u8| {
        let a = f32::from(a) / 255.0;
        let b = f32::from(b) / 255.0;
        ((a * (1.0 - ratio) + b * ratio) * 255.0) as u8
      };
      resolved.push(GradientStop {
        position: start.position + (end.position - start.position) * ratio,
        color: Color {
          r: channel(start.color.r, end.color.r),
          g: channel(start.color.g, end.color.g),
          b: channel(start.color.b, end.color.b),
          a: channel(start.color.a, end.color.a),
        },
        scheme: None,
      });
    }
  }
  resolved.push(last.clone());
  resolved
}

/// Office Open Specifications' two-color and mirrored three-color rules.
/// Word's legacy locked canvas uses this policy; other export owners select
/// their interpolation independently.
pub(crate) fn office_art_interpolation(stops: &[GradientStop<'_>]) -> GradientInterpolation {
  let full_range = stops.first().is_some_and(|stop| stop.position == 0.0)
    && stops.last().is_some_and(|stop| stop.position == 1.0);
  let symmetric_three = stops.len() == 3
    && stops[0].color == stops[2].color
    && stops[1].position > 0.0
    && stops[1].position < 1.0;
  if full_range && (stops.len() == 2 || symmetric_three) {
    GradientInterpolation::OfficeArtPerChannelGamma
  } else {
    GradientInterpolation::LinearSrgb
  }
}

fn office_art_resolved_stops(stops: &[GradientStop<'static>]) -> Vec<GradientStop<'static>> {
  // Microsoft Open Specifications, Mike Bowen, 2025-04-17:
  // https://learn.microsoft.com/en-us/answers/questions/2248059/
  // Apply the directional power to the channel's interpolation ratio, not
  // to the absolute endpoint colors. Fixed subdivisions avoid per-pixel pow
  // calls and share the same resolved colors with vector and raster output.
  if stops.len() < 2 {
    return stops.to_vec();
  }
  const STEPS: usize = 32;
  let mut resolved = Vec::with_capacity((stops.len() - 1) * STEPS + 1);
  for pair in stops.windows(2) {
    let (start, end) = (&pair[0], &pair[1]);
    for step in 0..STEPS {
      let t = step as f32 / STEPS as f32;
      let darker = t.powf(1.875);
      let lighter = 1.0 - (1.0 - t).powf(1.875);
      let channel = |a: u8, b: u8| {
        let ratio = if b > a { lighter } else { darker };
        (f32::from(a) + (f32::from(b) - f32::from(a)) * ratio)
          .round()
          .clamp(0.0, 255.0) as u8
      };
      resolved.push(GradientStop {
        position: start.position + (end.position - start.position) * t,
        color: Color {
          r: channel(start.color.r, end.color.r),
          g: channel(start.color.g, end.color.g),
          b: channel(start.color.b, end.color.b),
          a: linear_color(start.color, end.color, t).a,
        },
        scheme: None,
      });
    }
  }
  resolved.push(stops.last().expect("two gradient stops").clone());
  resolved
}

pub(crate) fn sample(stops: &[GradientStop<'static>], position: f32) -> Color {
  let Some(first) = stops.first() else {
    return Color::default();
  };
  if position <= first.position {
    return first.color;
  }
  for pair in stops.windows(2) {
    let start = &pair[0];
    let end = &pair[1];
    if position <= end.position {
      let span = end.position - start.position;
      let ratio = if span.abs() <= f32::EPSILON {
        1.0
      } else {
        ((position - start.position) / span).clamp(0.0, 1.0)
      };
      return linear_color(start.color, end.color, ratio);
    }
  }
  stops.last().map_or(first.color, |stop| stop.color)
}

pub(crate) fn inverse_point(transform: Transform, page_x: f64, page_y: f64) -> Option<KurboPoint> {
  let m11 = f64::from(transform.m11);
  let m12 = f64::from(transform.m12);
  let m21 = f64::from(transform.m21);
  let m22 = f64::from(transform.m22);
  let determinant = m11 * m22 - m12 * m21;
  if !determinant.is_finite() || determinant.abs() <= f64::from(f32::EPSILON) {
    return None;
  }
  let x = page_x - f64::from(transform.dx.0);
  let y = page_y - f64::from(transform.dy.0);
  Some(KurboPoint::new(
    (m22 * x - m21 * y) / determinant,
    (-m12 * x + m11 * y) / determinant,
  ))
}

/// Binary search visits only these dyadic gradient levels. Resolve their
/// focus rectangles and colors once per paint, retaining the exact sample
/// positions for off-center, mirrored and custom-shape gradients.
pub(super) struct PathGradientRamp {
  levels: Vec<PathGradientLevel>,
  kind: GradientPathKind,
  mirror_tile: bool,
}

struct PathGradientLevel {
  scale: (f64, f64),
  offset: KurboPoint,
  color: Color,
}

impl PathGradientRamp {
  pub(super) fn new(path: GradientPath, stops: &[GradientStop<'static>]) -> Self {
    let focus = normalize_focus_rect(path.fill_to);
    let width = 1.0 - f64::from(focus.left) - f64::from(focus.right);
    let height = 1.0 - f64::from(focus.top) - f64::from(focus.bottom);
    let count = 1 << PATH_GRADIENT_BINARY_STEPS;
    let levels = (0..=count)
      .map(|n| {
        let t = f64::from(n) / f64::from(count);
        PathGradientLevel {
          scale: (width + (1.0 - width) * t, height + (1.0 - height) * t),
          offset: KurboPoint::new(
            f64::from(focus.left) * (1.0 - t),
            f64::from(focus.top) * (1.0 - t),
          ),
          color: sample(stops, t as f32),
        }
      })
      .collect();
    Self {
      levels,
      kind: path.kind,
      mirror_tile: path.mirror_tile,
    }
  }

  pub(super) fn color_at(&self, mut point: KurboPoint, shape: &[Vec<KurboPoint>]) -> Color {
    if self.mirror_tile {
      point.x = mirrored_tile_coordinate(point.x);
      point.y = mirrored_tile_coordinate(point.y);
    }
    let mut outside = 0;
    let mut inside = self.levels.len() - 1;
    if !self.levels[inside].contains(self.kind, point, shape) {
      return self.levels[inside].color;
    }
    if self.levels[0].contains(self.kind, point, shape) {
      return self.levels[0].color;
    }
    while inside - outside > 1 {
      let middle = outside.midpoint(inside);
      if self.levels[middle].contains(self.kind, point, shape) {
        inside = middle;
      } else {
        outside = middle;
      }
    }
    self.levels[inside].color
  }
}

fn mirrored_tile_coordinate(value: f64) -> f64 {
  let tile = value.floor();
  let fraction = value - tile;
  if tile.rem_euclid(2.0) < 1.0 {
    fraction
  } else {
    1.0 - fraction
  }
}

pub(crate) fn shape_polygons(
  commands: &[PathCommand],
  transform: Transform,
) -> Option<Vec<Vec<KurboPoint>>> {
  let mut elements = Vec::with_capacity(commands.len());
  for command in commands {
    match *command {
      PathCommand::MoveTo(point) => elements.push(PathEl::MoveTo(inverse_point(
        transform,
        f64::from(point.x.0),
        f64::from(point.y.0),
      )?)),
      PathCommand::LineTo(point) => elements.push(PathEl::LineTo(inverse_point(
        transform,
        f64::from(point.x.0),
        f64::from(point.y.0),
      )?)),
      PathCommand::CubicTo {
        control1,
        control2,
        end,
      } => elements.push(PathEl::CurveTo(
        inverse_point(transform, f64::from(control1.x.0), f64::from(control1.y.0))?,
        inverse_point(transform, f64::from(control2.x.0), f64::from(control2.y.0))?,
        inverse_point(transform, f64::from(end.x.0), f64::from(end.y.0))?,
      )),
      PathCommand::Close => elements.push(PathEl::ClosePath),
    }
  }
  let mut polygons = Vec::new();
  let mut polygon = Vec::new();
  flatten(elements, 0.0005, |element| match element {
    PathEl::MoveTo(point) => {
      finish_polygon(&mut polygons, &mut polygon);
      polygon.push(point);
    }
    PathEl::LineTo(point) => polygon.push(point),
    PathEl::ClosePath => finish_polygon(&mut polygons, &mut polygon),
    PathEl::QuadTo(_, _) | PathEl::CurveTo(_, _, _) => {
      unreachable!("kurbo::flatten emits only lines")
    }
  });
  finish_polygon(&mut polygons, &mut polygon);
  (!polygons.is_empty()).then_some(polygons)
}

impl PathGradientLevel {
  fn contains(&self, kind: GradientPathKind, point: KurboPoint, shape: &[Vec<KurboPoint>]) -> bool {
    let (sx, sy) = self.scale;
    let delta = point - self.offset;
    if sx.abs() <= f64::EPSILON || sy.abs() <= f64::EPSILON {
      return delta.x.abs() <= f64::EPSILON && delta.y.abs() <= f64::EPSILON;
    }
    let base = KurboPoint::new(delta.x / sx, delta.y / sy);
    match kind {
      GradientPathKind::Circle => {
        let x = (base.x - 0.5) * 2.0;
        let y = (base.y - 0.5) * 2.0;
        x.mul_add(x, y * y) <= 1.0
      }
      GradientPathKind::Rectangle => (0.0..=1.0).contains(&base.x) && (0.0..=1.0).contains(&base.y),
      GradientPathKind::Shape => point_in_polygons(base, shape),
    }
  }
}

fn finish_polygon(polygons: &mut Vec<Vec<KurboPoint>>, polygon: &mut Vec<KurboPoint>) {
  if polygon.len() >= 3 {
    if polygon.first() != polygon.last() {
      polygon.push(polygon[0]);
    }
    polygons.push(std::mem::take(polygon));
  } else {
    polygon.clear();
  }
}

fn point_in_polygons(point: KurboPoint, polygons: &[Vec<KurboPoint>]) -> bool {
  let mut inside = false;
  for polygon in polygons {
    for edge in polygon.windows(2) {
      let (x1, y1) = (edge[0].x, edge[0].y);
      let (x2, y2) = (edge[1].x, edge[1].y);
      if (y1 > point.y) != (y2 > point.y) && point.x < (x2 - x1) * (point.y - y1) / (y2 - y1) + x1 {
        inside = !inside;
      }
    }
  }
  inside
}

fn linear_color(start: Color, end: Color, blend: f32) -> Color {
  let channel = |start: u8, end: u8| {
    (f32::from(start) + (f32::from(end) - f32::from(start)) * blend)
      .round()
      .clamp(0.0, 255.0) as u8
  };
  Color {
    r: channel(start.r, end.r),
    g: channel(start.g, end.g),
    b: channel(start.b, end.b),
    a: channel(start.a, end.a),
  }
}

pub(crate) fn gamma_correct_channel(start: u8, end: u8, blend: f32) -> u8 {
  let start = (f32::from(start) / 255.0).powf(2.2);
  let end = (f32::from(end) / 255.0).powf(2.2);
  ((start + (end - start) * blend).powf(1.0 / 2.2) * 255.0)
    .round()
    .clamp(0.0, 255.0) as u8
}

pub(crate) fn gamma_correct_color(start: Color, end: Color, blend: f32) -> Color {
  Color {
    r: gamma_correct_channel(start.r, end.r, blend),
    g: gamma_correct_channel(start.g, end.g, blend),
    b: gamma_correct_channel(start.b, end.b, blend),
    a: (f32::from(start.a) + (f32::from(end.a) - f32::from(start.a)) * blend)
      .round()
      .clamp(0.0, 255.0) as u8,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn word_linear_gradient_measures_the_color_planes_before_rotation() {
    let transform = kurbo::Affine::scale_non_uniform(315.0, 174.0)
      .then_translate((-157.5, -87.0).into())
      .then_rotate(37f64.to_radians())
      .then_translate((290.85, 315.85).into());
    // Configured Word repeats each end of this rectangle's brush once.
    // Compare the central third of the PDF shading in page coordinates.
    for (scaled, expected) in [
      (false, [266.79, 144.64, 314.91, 487.06]),
      (true, [312.27, 165.06, 269.43, 466.64]),
    ] {
      let (a, b) = transformed_linear_line(Some(45.0), transform, scaled).unwrap();
      for (actual, want) in [a.x.0, a.y.0, b.x.0, b.y.0].into_iter().zip(expected) {
        assert!((actual - want).abs() < 0.01, "{actual} vs {want}");
      }
    }
  }

  #[test]
  fn legacy_ramp_reflects_interior_stops_with_their_colors() {
    let stops = [(0., 1), (0.25, 2), (1., 3)].map(|(position, r)| GradientStop {
      position,
      color: Color {
        r,
        g: 0,
        b: 0,
        a: 255,
      },
      scheme: None,
    });
    let ramp = legacy_linear_ramp(stops.to_vec(), 0., -0.5);
    assert_eq!(
      ramp
        .iter()
        .map(|s| (s.position, s.color.r))
        .collect::<Vec<_>>(),
      [(0., 3), (0.375, 2), (0.5, 1), (0.625, 2), (1., 3)]
    );
  }

  #[test]
  fn legacy_linear_focus_selects_the_native_endpoint_and_axial_presets() {
    let yellow = Color {
      r: 255,
      g: 255,
      b: 0,
      a: 255,
    };
    let green = Color {
      r: 0,
      g: 176,
      b: 80,
      a: 255,
    };
    let samples = |focus| {
      legacy_linear_stops(yellow, green, 0.0, focus)
        .into_iter()
        .map(|s| (s.position, s.color))
        .collect::<Vec<_>>()
    };
    assert_eq!(samples(0.0), [(0.0, green), (1.0, yellow)]);
    for focus in [1.0, -1.0] {
      assert_eq!(samples(focus), [(0.0, yellow), (1.0, green)]);
    }
    for focus in [0.25, 0.5, 0.75] {
      assert_eq!(samples(focus), [(0.0, yellow), (0.5, green), (1.0, yellow)]);
      assert_eq!(samples(-focus), [(0.0, green), (0.5, yellow), (1.0, green)]);
    }
  }

  #[test]
  fn office_art_gradient_uses_directional_channel_ratios_and_authored_boundaries() {
    let rgb = |r, g, b| Color { r, g, b, a: 255 };
    let stop = |position, color| GradientStop {
      position,
      color,
      scheme: None,
    };
    let white = rgb(255, 255, 255);
    let gray = rgb(221, 221, 221);
    let dark = rgb(64, 64, 64);
    let mut stops = vec![stop(0.0, white), stop(1.0, gray)];
    assert_eq!(
      office_art_interpolation(&stops),
      GradientInterpolation::OfficeArtPerChannelGamma
    );
    let resolved = office_art_resolved_stops(&stops);
    // Native plain OfficeArt ramps, independent of geometry/text/effects:
    // white-to-gray midpoint is about 246, not the GDI+ brush's 239.
    assert_eq!(resolved[16].color, rgb(246, 246, 246));
    stops[0].color = rgb(128, 64, 32);
    stops[1].color = rgb(32, 160, 224);
    assert_eq!(
      office_art_resolved_stops(&stops)[16].color,
      rgb(102, 134, 172)
    );
    stops[0].color.a = 128;
    stops[1].color.a = 0;
    assert_eq!(
      office_art_interpolation(&stops),
      GradientInterpolation::OfficeArtPerChannelGamma
    );
    assert_eq!(office_art_resolved_stops(&stops)[16].color.a, 64);
    for (first, last) in [(0.0, 0.99999), (0.01, 1.0), (0.2, 0.8)] {
      stops[0].position = first;
      stops[1].position = last;
      assert_eq!(
        office_art_interpolation(&stops),
        GradientInterpolation::LinearSrgb
      );
    }
    for middle in [0.25, 0.5, 0.75] {
      let mut mirrored = vec![stop(0.0, white), stop(middle, dark), stop(1.0, white)];
      assert_eq!(
        office_art_interpolation(&mirrored),
        GradientInterpolation::OfficeArtPerChannelGamma
      );
      let resolved = office_art_resolved_stops(&mirrored);
      assert_eq!(resolved[32].position, middle);
      assert_eq!(resolved[32].color, dark);
      assert_eq!(resolved[16].color, resolved[48].color);
      mirrored[2].color = gray;
      assert_eq!(
        office_art_interpolation(&mirrored),
        GradientInterpolation::LinearSrgb
      );
    }
  }

  #[test]
  fn present_relative_rect_uses_schema_defaults_before_tile_mapping() {
    let source = a::GradientFill {
      tile_rectangle: Some(a::TileRectangle {
        left: Some(DrawingmlPercentageValue::Decimal(-100_000)),
        top: Some(DrawingmlPercentageValue::Decimal(-100_000)),
        ..Default::default()
      }),
      ..Default::default()
    };
    let path = a::PathGradientFill {
      path: Some(a::PathShadeValues::Circle),
      fill_to_rectangle: Some(a::FillToRectangle {
        right: Some(DrawingmlPercentageValue::Decimal(100_000)),
        bottom: Some(DrawingmlPercentageValue::Decimal(100_000)),
        ..Default::default()
      }),
    };

    let resolved = resolve_path_gradient(&source, &path, Transform::default());

    assert_eq!(
      resolved.fill_to,
      RelativeRect {
        left: 0.5,
        top: 0.5,
        right: 0.5,
        bottom: 0.5,
      }
    );
    assert_eq!(resolved.transform.m11, 2.0);
    assert_eq!(resolved.transform.m22, 2.0);
    assert_eq!(resolved.transform.dx.0, -1.0);
    assert_eq!(resolved.transform.dy.0, -1.0);
    assert!(!resolved.mirror_tile);
  }

  #[test]
  fn absent_fill_to_rect_uses_office_shape_property_default() {
    let resolved = resolve_path_gradient(
      &a::GradientFill::default(),
      &a::PathGradientFill::default(),
      Transform::default(),
    );

    assert_eq!(resolved.fill_to, OFFICE_DEFAULT_PATH_FOCUS);
  }

  #[test]
  fn inverted_authored_edges_collapse_at_the_vml_focus_position() {
    let source = a::GradientFill::default();
    let path = a::PathGradientFill {
      path: Some(a::PathShadeValues::Circle),
      fill_to_rectangle: Some(a::FillToRectangle {
        left: Some(DrawingmlPercentageValue::Decimal(20_000)),
        top: Some(DrawingmlPercentageValue::Decimal(50_000)),
        right: Some(DrawingmlPercentageValue::Decimal(100_000)),
        bottom: Some(DrawingmlPercentageValue::Decimal(50_000)),
      }),
    };

    let resolved = resolve_path_gradient(&source, &path, Transform::default());

    assert_eq!(
      resolved.fill_to,
      RelativeRect {
        left: 0.2,
        top: 0.5,
        right: 0.8,
        bottom: 0.5,
      }
    );
  }
}
