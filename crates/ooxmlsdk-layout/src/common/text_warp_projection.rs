//! Exact envelope sampling shared by text layout and direct PDF outlines.

use std::sync::Arc;

use kurbo::{BezPath, CubicBez, ParamCurve, ParamCurveArclen, PathEl, PathSeg, Point};

use super::{PathCommand, Point as LayoutPoint, Pt, TextWarp};

mod follow_path;
mod vml_path;
mod word_envelope;
pub use follow_path::{
  TextFollowPathFontCell, TextFollowPathSampler, text_follow_path_glyph_transform,
};
pub use vml_path::{VmlPathProjection, VmlPathSampler, VmlPathSource, vml_arc_cubics};
pub use word_envelope::append_word_envelope_outline;

const TEXT_WARP_ARCLEN_ACCURACY_PT: f64 = 0.0001;
const OFFICE_ENVELOPE_INTERVALS: usize = 49;

// Controlled Word PDF outlines retain this fitpath fraction across three
// typefaces, four strings, and 100/156/250 pt host widths. Keep it distinct
// from DrawingML envelope geometry and ordinary text scaling.
const VML_FIT_PATH_TEXT_SCALE: f64 = 0.9961;

pub fn vml_fit_path_centerline_offset(
  face: &skrifa::FontRef<'_>,
  units_per_em: f32,
  design_scale: f32,
  authored_path: bool,
) -> f64 {
  use skrifa::raw::TableProvider;
  if authored_path {
    // Native single-path glyph-affine observations for Arial Black, Arial,
    // Times New Roman and Calibri retain this font-wide design-space anchor.
    return face.os2().ok().map_or(0.0, |os2| {
      (f64::from(units_per_em) / 2.0 - f64::from(os2.us_win_descent())) * f64::from(design_scale)
    });
  }
  // VML fitpath places a font-wide vertical anchor on the path, rather than
  // the bottom of the glyphs actually present (which moves with `g`). The
  // typographic ascender relative to half the Windows ascent reproduces the
  // font-dependent offset observed in controlled Word PDF outlines. The
  // remaining centerline origin is 1/40 em below that metric: the same
  // offset is visible for Arial Black O/A/I/g across different path widths.
  face.os2().ok().map_or(0.0, |os2| {
    (f64::from(os2.s_typo_ascender()) - f64::from(os2.us_win_ascent()) / 2.0
      + f64::from(units_per_em) / 40.0)
      .max(0.0)
      * f64::from(design_scale)
  })
}

pub fn vml_fit_path_glyph_point(
  fit: &super::VmlFitPath,
  boundary: &TextWarpBoundary,
  glyph_center_x: f64,
  centerline_y: f64,
  point: kurbo::Point,
) -> kurbo::Point {
  let width = f64::from(fit.advance_width.0);
  if width <= f64::EPSILON || boundary.total <= f64::EPSILON {
    return point;
  }
  // fitpath measures the text by its logical advances. Each glyph is scaled
  // uniformly and rotated at its own advance center, rather than bending its
  // outline point-by-point like a DrawingML deformation envelope.
  let logical_u = ((glyph_center_x - f64::from(fit.start_x.0)) / width).clamp(0.0, 1.0);
  let u = 0.5 + (logical_u - 0.5) * VML_FIT_PATH_TEXT_SCALE;
  let center = boundary.sample(u);
  let tangent = boundary.sample((u + 0.001).min(1.0)) - boundary.sample((u - 0.001).max(0.0));
  let tangent_length = tangent.hypot();
  if tangent_length <= f64::EPSILON {
    return center;
  }
  let tangent = tangent / tangent_length;
  let normal = kurbo::Vec2::new(-tangent.y, tangent.x);
  let scale = boundary.total / width * VML_FIT_PATH_TEXT_SCALE;
  center
    + tangent * ((point.x - glyph_center_x) * scale)
    + normal * ((point.y - centerline_y) * scale)
}

pub fn common_commands_to_bez_path(commands: &[PathCommand]) -> BezPath {
  let mut path = BezPath::new();
  for command in commands {
    match *command {
      PathCommand::MoveTo(point) => {
        path.move_to(Point::new(f64::from(point.x.0), f64::from(point.y.0)))
      }
      PathCommand::LineTo(point) => {
        path.line_to(Point::new(f64::from(point.x.0), f64::from(point.y.0)))
      }
      PathCommand::CubicTo {
        control1,
        control2,
        end,
      } => path.curve_to(
        Point::new(f64::from(control1.x.0), f64::from(control1.y.0)),
        Point::new(f64::from(control2.x.0), f64::from(control2.y.0)),
        Point::new(f64::from(end.x.0), f64::from(end.y.0)),
      ),
      PathCommand::Close => path.close_path(),
    }
  }
  path
}

pub fn text_warp_source_seams(warp: &TextWarp, boundaries: &[TextWarpBoundary]) -> Vec<f64> {
  let mut seams = Vec::new();
  for boundary in boundaries {
    if boundary.total <= f64::EPSILON {
      continue;
    }
    for &end in &boundary.ends[..boundary.ends.len() - 1] {
      let fraction = end / boundary.total;
      if fraction > 0.0 && fraction < 1.0 {
        seams.push(
          f64::from(warp.source_bounds.origin.x.0)
            + fraction * f64::from(warp.source_bounds.size.width.0),
        );
      }
    }
  }
  seams.sort_by(f64::total_cmp);
  seams.dedup_by(|a, b| (*a - *b).abs() < TEXT_WARP_ARCLEN_ACCURACY_PT);
  seams
}

/// Office splits the original glyph geometry at the joins of an envelope's
/// boundary segments. Mapping one unsplit segment across that join replaces
/// the piecewise deformation with a different curve. Keep quadratics quadratic
/// until after the warp, and retain untouched outlines byte-for-byte.
pub fn split_outline_at_warp_seams(
  path: &BezPath,
  glyph_to_page: impl Fn(Point) -> Point,
  seams: &[f64],
) -> Option<BezPath> {
  if seams.is_empty() {
    return None;
  }
  let mut result = None;
  let mut current = Point::ZERO;
  let mut start = Point::ZERO;
  for (index, &element) in path.elements().iter().enumerate() {
    let segment = match element {
      PathEl::MoveTo(point) => {
        current = point;
        start = point;
        None
      }
      PathEl::LineTo(end) => Some(PathSeg::Line(kurbo::Line::new(current, end))),
      PathEl::QuadTo(control, end) => {
        Some(PathSeg::Quad(kurbo::QuadBez::new(current, control, end)))
      }
      PathEl::CurveTo(a, b, end) => Some(PathSeg::Cubic(CubicBez::new(current, a, b, end))),
      PathEl::ClosePath => Some(PathSeg::Line(kurbo::Line::new(current, start))),
    };
    let mut cuts = Vec::new();
    if let Some(segment) = segment {
      let x = |point| glyph_to_page(point).x;
      let (coefficients, min, max) = match segment {
        PathSeg::Line(line) => {
          let (a, b) = (x(line.p0), x(line.p1));
          ([a, b - a, 0.0, 0.0], a.min(b), a.max(b))
        }
        PathSeg::Quad(quad) => {
          let (a, b, c) = (x(quad.p0), x(quad.p1), x(quad.p2));
          (
            [a, 2.0 * (b - a), a - 2.0 * b + c, 0.0],
            a.min(b).min(c),
            a.max(b).max(c),
          )
        }
        PathSeg::Cubic(cubic) => {
          let (a, b, c, d) = (x(cubic.p0), x(cubic.p1), x(cubic.p2), x(cubic.p3));
          (
            [
              a,
              3.0 * (b - a),
              3.0 * (a - 2.0 * b + c),
              d - a + 3.0 * (b - c),
            ],
            a.min(b).min(c).min(d),
            a.max(b).max(c).max(d),
          )
        }
      };
      for &seam in seams {
        if seam <= min || seam >= max {
          continue;
        }
        cuts.extend(
          kurbo::common::solve_cubic(
            coefficients[0] - seam,
            coefficients[1],
            coefficients[2],
            coefficients[3],
          )
          .into_iter()
          .filter(|&t| t > 1e-9 && t < 1.0 - 1e-9),
        );
      }
      current = segment.end();
      cuts.sort_by(f64::total_cmp);
      cuts.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
      if !cuts.is_empty() {
        let result =
          result.get_or_insert_with(|| BezPath::from_vec(path.elements()[..index].to_vec()));
        let mut from = 0.0;
        for to in cuts.into_iter().chain(std::iter::once(1.0)) {
          result.push(segment.subsegment(from..to).as_path_el());
          from = to;
        }
        if element == PathEl::ClosePath {
          result.close_path();
        }
        continue;
      }
    }
    if let Some(result) = &mut result {
      result.push(element);
    }
  }
  result
}

/// A DrawingML envelope is sampled by distance along its original curves, not
/// along coarse chords. Keep segment lengths once per run; mapping each glyph
/// control point then needs only a segment lookup and inverse arc length.
pub struct TextWarpBoundary {
  segments: Vec<PathSeg>,
  ends: Vec<f64>,
  pub total: f64,
  envelope_samples: Option<Arc<EnvelopeSamples>>,
  vml_path: Option<Box<VmlPathProjection>>,
}

impl TextWarpBoundary {
  pub fn new(commands: &[PathCommand]) -> Result<Self, &'static str> {
    Self::from_commands(commands, false)
  }

  pub fn for_warp(commands: &[PathCommand], warp: &TextWarp) -> Result<Self, &'static str> {
    if let Some(pair) = &warp.envelope_samples
      && let [_, lower] = warp.boundaries.as_slice()
    {
      let samples = &pair[usize::from(lower == commands)];
      let segments = common_commands_to_bez_path(commands)
        .segments()
        .collect::<Vec<_>>();
      if samples.ends.len() == segments.len() {
        return Ok(Self::with_samples(segments, samples.clone()));
      }
    }
    let mut boundary = Self::from_commands(commands, warp.word_envelope)?;
    if let [_, lower] = warp.boundaries.as_slice()
      && let Some(path) = warp
        .vml_fit_path
        .as_ref()
        .and_then(|fit| fit.authored_path.as_ref())
      && let Some(path) = path.boundary(lower == commands)
    {
      boundary.vml_path = Some(Box::new(path));
    }
    Ok(boundary)
  }

  fn with_samples(segments: Vec<PathSeg>, samples: Arc<EnvelopeSamples>) -> Self {
    Self {
      segments,
      ends: samples.ends.clone(),
      total: samples.total,
      envelope_samples: Some(samples),
      vml_path: None,
    }
  }

  fn from_commands(commands: &[PathCommand], office_envelope: bool) -> Result<Self, &'static str> {
    let path = common_commands_to_bez_path(commands);
    if !path.is_finite() {
      return Err("outlined glyph text warp has an invalid boundary");
    }
    let segments: Vec<_> = path.segments().collect();
    if segments.is_empty() {
      return Err("outlined glyph text warp has no boundary segments");
    }
    if office_envelope
      && segments.len() == 1
      && let Some(samples) = EnvelopeSamples::new(&segments, None)
    {
      return Ok(Self::with_samples(segments, Arc::new(samples)));
    }
    let accuracy = TEXT_WARP_ARCLEN_ACCURACY_PT / segments.len() as f64;
    let mut total = 0.0;
    let ends = segments
      .iter()
      .map(|segment| {
        total += segment.arclen(accuracy);
        total
      })
      .collect();
    Ok(Self {
      segments,
      ends,
      total,
      envelope_samples: None,
      vml_path: None,
    })
  }

  fn envelope_parameter(&self, position: f64) -> Option<(usize, f64)> {
    let samples = &self.envelope_samples.as_ref()?.parameters;
    let index = position.clamp(0.0, 1.0) * (samples.len() - 1) as f64;
    let lo = (index as usize).min(samples.len() - 2);
    let t = samples[lo] + (samples[lo + 1] - samples[lo]) * (index - lo as f64);
    let segment = (t as usize).min(self.segments.len() - 1);
    Some((segment, t - segment as f64))
  }

  pub fn sample(&self, position: f64) -> Point {
    if let Some(point) = self.vml_path.as_ref().and_then(|path| path.point(position)) {
      return point;
    }
    if let Some((index, t)) = self.envelope_parameter(position) {
      return self.segments[index].eval(t);
    }
    if self.total <= f64::EPSILON || position <= 0.0 {
      return self.segments[0].start();
    }
    if position >= 1.0 {
      return self.segments.last().expect("validated boundary").end();
    }
    let target = position.clamp(0.0, 1.0) * self.total;
    let index = self
      .ends
      .partition_point(|&end| end < target)
      .min(self.segments.len() - 1);
    let start = if index == 0 {
      0.0
    } else {
      self.ends[index - 1]
    };
    let segment = &self.segments[index];
    segment.eval(segment.inv_arclen(target - start, TEXT_WARP_ARCLEN_ACCURACY_PT))
  }
}

/// GEL integrates ten midpoint speeds per cubic, then walks a single
/// distance grid across the whole boundary. Each entry is the segment
/// index plus the local Bezier parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct EnvelopeSamples {
  parameters: Vec<f64>,
  ends: Vec<f64>,
  total: f64,
}

impl EnvelopeSamples {
  pub(super) fn from_device_path(
    commands: &[PathCommand],
    points_per_dot: f64,
  ) -> Option<Arc<Self>> {
    let segments = common_commands_to_bez_path(commands)
      .segments()
      .collect::<Vec<_>>();
    Self::new(&segments, Some(points_per_dot)).map(Arc::new)
  }

  fn new(segments: &[PathSeg], device_scale: Option<f64>) -> Option<Self> {
    // Keep the order of coefficient evaluation and incremental midpoint
    // addition. At device precision a one-ulp change in length can put
    // sample 49 just beyond the final segment.
    let mut curves = Vec::with_capacity(segments.len());
    let mut total = 0.0;
    for segment in segments {
      let PathSeg::Cubic(c) = segment else {
        return None;
      };
      let first = c.p1 - c.p0;
      let second = c.p2 - c.p1;
      let last = c.p3 - c.p2;
      let a = first * 3.0;
      let b = (second - first) * 3.0;
      let d = last - second * 2.0 + first;
      let speed = move |t: f64| {
        let v = (d * 3.0 * t + b * 2.0) * t + a;
        (v.x * v.x + v.y * v.y).sqrt()
      };
      let mut midpoint = 0.05;
      let mut length = 0.0;
      for _ in 0..10 {
        length += speed(midpoint);
        midpoint += 0.1;
      }
      length /= 10.0;
      if !length.is_finite() || length <= f64::EPSILON {
        return None;
      }
      total += length;
      curves.push((length, speed));
    }
    let step = total / OFFICE_ENVELOPE_INTERVALS as f64;
    let mut parameters = Vec::with_capacity(OFFICE_ENVELOPE_INTERVALS + 1);
    let mut start = 0.0;
    for (index, (length, speed)) in curves.into_iter().enumerate() {
      let distance = parameters.len() as f64 * step - start;
      if distance > length {
        return None;
      }
      let mut parameter = if distance > 0.0 {
        distance / speed(distance * 0.5 / length)
      } else {
        0.0
      };
      while parameters.len() <= OFFICE_ENVELOPE_INTERVALS
        && (device_scale.is_none() || parameters.len() as f64 * step - start <= length)
      {
        parameter = parameter.min(1.0);
        parameters.push(index as f64 + parameter);
        if parameters.len() > OFFICE_ENVELOPE_INTERVALS {
          break;
        }
        let mut previous_speed = length;
        let mut midpoint_speed = speed((parameter + step * 0.5 / length).min(1.0));
        for _ in 1..32 {
          if (midpoint_speed - previous_speed).abs() * 64.0 <= midpoint_speed {
            break;
          }
          let sum = midpoint_speed + previous_speed;
          if sum <= f64::EPSILON {
            return None;
          }
          previous_speed = midpoint_speed;
          midpoint_speed = speed((parameter + step / sum).min(1.0));
        }
        if midpoint_speed <= f64::EPSILON {
          return None;
        }
        parameter += step / midpoint_speed;
      }
      start += length;
    }
    total *= device_scale.unwrap_or(1.0);
    let mut ends = Vec::with_capacity(segments.len());
    for i in 1..segments.len() {
      let n = parameters.partition_point(|&t| t < i as f64);
      let lo = *parameters.get(n.checked_sub(1)?)?;
      let hi = *parameters.get(n)?;
      let grid = (n - 1) as f64 + (i as f64 - lo) / (hi - lo);
      ends.push(total * grid / (parameters.len() - 1) as f64);
    }
    ends.push(total);
    Some(Self {
      parameters,
      ends,
      total,
    })
  }
}

pub fn text_warp_point(
  warp: &TextWarp,
  boundaries: &[TextWarpBoundary],
  point: kurbo::Point,
) -> kurbo::Point {
  let source = warp.source_bounds;
  let width = f64::from(source.size.width.0).max(f64::EPSILON);
  let height = f64::from(source.size.height.0).max(f64::EPSILON);
  let u = ((point.x - f64::from(source.origin.x.0)) / width).clamp(0.0, 1.0);
  let v = ((point.y - f64::from(source.origin.y.0)) / height).clamp(0.0, 1.0);
  if boundaries.len() >= 2 {
    let grid_position = if let Some(band) = warp.vml_trim_band {
      let line_height = f64::from(band.source_bottom.0 - band.source_top.0).max(f64::EPSILON);
      band.upper_boundary as f64
        + ((point.y - f64::from(band.source_top.0)) / line_height).clamp(0.0, 1.0)
    } else {
      v * (boundaries.len() - 1) as f64
    };
    let upper_index = (grid_position.floor() as usize).min(boundaries.len() - 2);
    let local_v = (grid_position - upper_index as f64).clamp(0.0, 1.0);
    let upper = boundaries[upper_index].sample(u);
    let lower = boundaries[upper_index + 1].sample(u);
    return upper + (lower - upper) * local_v;
  }

  let center = boundaries[0].sample(u);
  let before = boundaries[0].sample((u - 0.001).max(0.0));
  let after = boundaries[0].sample((u + 0.001).min(1.0));
  let tangent = after - before;
  let length = tangent.hypot();
  if length <= f64::EPSILON {
    return center;
  }
  let normal = kurbo::Vec2::new(-tangent.y / length, tangent.x / length);
  center + normal * ((v - 0.5) * height)
}

#[derive(Default)]
pub struct GlyphOutlinePath {
  pub path: BezPath,
}

impl skrifa::outline::OutlinePen for GlyphOutlinePath {
  fn move_to(&mut self, x: f32, y: f32) {
    self.path.move_to((f64::from(x), f64::from(y)));
  }

  fn line_to(&mut self, x: f32, y: f32) {
    self.path.line_to((f64::from(x), f64::from(y)));
  }

  fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
    self
      .path
      .quad_to((f64::from(x1), f64::from(y1)), (f64::from(x), f64::from(y)));
  }

  fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
    self.path.curve_to(
      (f64::from(x1), f64::from(y1)),
      (f64::from(x2), f64::from(y2)),
      (f64::from(x), f64::from(y)),
    );
  }

  fn close(&mut self) {
    self.path.close_path();
  }
}

pub fn append_mapped_outline(
  path: &BezPath,
  map: impl Fn(kurbo::Point) -> kurbo::Point,
  commands: &mut Vec<PathCommand>,
) -> Result<(), &'static str> {
  let mut current = None;
  for element in path.elements() {
    match *element {
      PathEl::MoveTo(point) => {
        let point = checked_point(map(point))?;
        commands.push(PathCommand::MoveTo(point));
        current = Some(point);
      }
      PathEl::LineTo(point) => {
        let point = checked_point(map(point))?;
        commands.push(PathCommand::LineTo(point));
        current = Some(point);
      }
      PathEl::QuadTo(control, end) => {
        let start = current.ok_or("outlined glyph quadratic segment has no current point")?;
        let control = checked_point(map(control))?;
        let end = checked_point(map(end))?;
        let control1 = LayoutPoint {
          x: Pt(start.x.0 + (control.x.0 - start.x.0) * (2.0 / 3.0)),
          y: Pt(start.y.0 + (control.y.0 - start.y.0) * (2.0 / 3.0)),
        };
        let control2 = LayoutPoint {
          x: Pt(end.x.0 + (control.x.0 - end.x.0) * (2.0 / 3.0)),
          y: Pt(end.y.0 + (control.y.0 - end.y.0) * (2.0 / 3.0)),
        };
        commands.push(PathCommand::CubicTo {
          control1,
          control2,
          end,
        });
        current = Some(end);
      }
      PathEl::CurveTo(control1, control2, end) => {
        let control1 = checked_point(map(control1))?;
        let control2 = checked_point(map(control2))?;
        let end = checked_point(map(end))?;
        commands.push(PathCommand::CubicTo {
          control1,
          control2,
          end,
        });
        current = Some(end);
      }
      PathEl::ClosePath => {
        commands.push(PathCommand::Close);
        current = None;
      }
    }
  }
  Ok(())
}

fn checked_point(point: kurbo::Point) -> Result<LayoutPoint, &'static str> {
  let x = point.x as f32;
  let y = point.y as f32;
  if !x.is_finite() || !y.is_finite() {
    return Err("outlined glyph path contains a non-finite coordinate");
  }
  Ok(LayoutPoint { x: Pt(x), y: Pt(y) })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn double_wave_uses_one_distance_grid_per_boundary() {
    use super::super::{drawingml_custom_geometry::ArcSubdivision, drawingml_text_warp};
    use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
    // The same native PowerPoint label has 50 upper and 49 lower samples.
    let paths = drawingml_text_warp::device_paths(
      &a::PresetTextWarp {
        preset: a::TextShapeValues::TextDoubleWave1,
        ..Default::default()
      },
      0.0,
      0.0,
      2_826_095.0 / 1_524.0,
      923_330.0 / 1_524.0,
      ArcSubdivision::PowerPointEnvelope,
    )
    .unwrap();
    assert_eq!(paths.len(), 2);
    for (path, (count, end)) in paths.iter().zip([(50, 1.9994013301), (49, 1.9604133288)]) {
      let samples = EnvelopeSamples::from_device_path(&path.commands, 0.12).unwrap();
      assert_eq!(samples.parameters.len(), count);
      assert!((samples.parameters[count - 1] - end).abs() < 1e-8);
      let seam = samples.ends[0] / samples.total;
      let boundary = TextWarpBoundary::with_samples(
        common_commands_to_bez_path(&path.commands)
          .segments()
          .collect(),
        samples,
      );
      assert!(boundary.sample(seam).distance(boundary.segments[0].end()) < 1e-8);
    }
  }

  #[test]
  fn office_envelope_preserves_native_cubic_sample_positions() {
    let point = |x, y| LayoutPoint { x: Pt(x), y: Pt(y) };
    // PowerPoint's curved upper boundary in the original textCurveDown control.
    let width = 4_320_000.0 / 12_700.0;
    let bend = 2_160_000.0 / 12_700.0 * 0.56338;
    let boundary = TextWarpBoundary::from_commands(
      &[
        PathCommand::MoveTo(point(0.0, 0.0)),
        PathCommand::CubicTo {
          control1: point(width / 3.0, bend * 0.75),
          control2: point(width * 2.0 / 3.0, bend * 1.25),
          end: point(width, bend),
        },
      ],
      true,
    )
    .unwrap();
    for (position, expected) in [
      (0.15205740431944528, Point::new(47.235067, 28.423720)),
      (0.5434170365333557, Point::new(176.645922, 85.868598)),
      (1.0, Point::new(340.101381, 95.831657)),
    ] {
      assert!(boundary.sample(position).distance(expected) < 0.002);
    }
  }
  use crate::common::{Point as CommonPoint, Rect, Size, TextFollowPath};

  #[test]
  fn text_follow_path_preserves_a_glyphs_affine_geometry() {
    let point = |x, y| CommonPoint { x: Pt(x), y: Pt(y) };
    let warp = TextWarp {
      source_bounds: Rect {
        origin: point(10.0, 20.0),
        size: Size {
          width: Pt(100.0),
          height: Pt(10.0),
        },
      },
      paint_bounds: Rect {
        origin: point(0.0, 0.0),
        size: Size {
          width: Pt(100.0),
          height: Pt(50.0),
        },
      },
      boundaries: vec![vec![
        PathCommand::MoveTo(point(0.0, 50.0)),
        PathCommand::CubicTo {
          control1: point(10.0, 0.0),
          control2: point(90.0, 0.0),
          end: point(100.0, 50.0),
        },
      ]],
      word_envelope: false,
      envelope_samples: None,
      follow_path: None,
      vml_fit_path: None,
      vml_trim_band: None,
    };
    let mut warp = warp;
    warp.follow_path = TextFollowPath::from_path(0.75, &warp.boundaries[0]);
    let mut metrics = crate::text_metrics::TextMetrics::new();
    let shaped = metrics
      .shape_text("A", &crate::model::TextStyle::default())
      .unwrap();
    let face = &shaped.font_faces[0];
    let font = skrifa::FontRef::from_index(face.data.as_ref(), face.index).unwrap();
    let cell = TextFollowPathFontCell::from_font(&font, 10.0).unwrap();
    for left in [10.0, 30.0, 70.0] {
      let transform =
        text_follow_path_glyph_transform(&warp, Point::new(left, 30.0), 8.0, cell).unwrap();
      let a = Point::new(left, 20.0);
      let b = Point::new(left + 8.0, 20.0);
      let c = Point::new(left, 30.0);
      assert!(((transform * b - transform * a).hypot() - 6.0).abs() < 1e-10);
      assert!(((transform * c - transform * a).hypot() - 7.5).abs() < 1e-10);
      assert!(
        (transform * (a.midpoint(b)) - (transform * a).midpoint(transform * b)).hypot() < 1e-10
      );
    }
    let mut envelope = warp;
    envelope.follow_path = None;
    assert!(
      text_follow_path_glyph_transform(&envelope, Point::new(10.0, 30.0), 8.0, cell).is_none()
    );
  }
}
