//! Exact horizontal crossings for the integer and half-integer Office sample grids.
//! As in kurbo's Bézier winding, the lower y endpoint participates and the upper
//! endpoint does not. Each monotone edge changes the winding at most once per row.

use image::GrayImage;
use kurbo::{
  BezPath, ParamCurve, ParamCurveExtrema, PathEl, PathSeg,
  common::{solve_cubic, solve_quadratic},
};

/// Determines which parts of a path are inside its filled outline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillRule {
  /// An area is inside when its winding number is nonzero.
  Winding,
  /// An area is inside when its winding number is odd.
  EvenOdd,
}

impl FillRule {
  pub(crate) fn contains(self, winding: i32) -> bool {
    match self {
      Self::Winding => winding != 0,
      Self::EvenOdd => winding.rem_euclid(2) != 0,
    }
  }
}

/// Fills a binary coverage mask on an integer grid or at pixel centers.
/// The coordinates of the first sample are `origin`.
pub fn point_sample_mask(
  path: &BezPath,
  width: u32,
  height: u32,
  rule: FillRule,
  origin: [f64; 2],
) -> Option<GrayImage> {
  sample_path(path, width, height, rule, origin, false).map(|(mask, _)| mask)
}

fn sample_path(
  path: &BezPath,
  width: u32,
  height: u32,
  rule: FillRule,
  origin: [f64; 2],
  printer: bool,
) -> Option<(GrayImage, ScanEdges)> {
  let [origin_x, origin_y] = origin;
  if !origin_x.is_finite() || !origin_y.is_finite() || !path.is_finite() {
    return None;
  }
  let mut closed = BezPath::new();
  let mut open = false;
  for &element in path.elements() {
    if matches!(element, PathEl::MoveTo(_)) && open {
      closed.close_path();
    }
    closed.push(element);
    open = !matches!(element, PathEl::ClosePath);
  }
  if open {
    closed.close_path();
  }

  let mut mask = empty_mask(width, height)?;
  let bounds = closed.control_box();
  let first = ((bounds.y0 - origin_y).floor() as u32).min(height);
  let last = ((bounds.y1 - origin_y).ceil() as u32).min(height);
  let edges = ScanEdges::new(&closed);
  let mut crossings = Vec::new();
  let stride = width as usize;
  for (y, row) in mask
    .chunks_exact_mut(stride)
    .enumerate()
    .take(last as usize)
    .skip(first as usize)
  {
    edges.crossings(
      y as f64 + origin_y,
      origin_x,
      stride,
      &mut crossings,
      printer,
    );
    let mut left = 0;
    let mut winding = 0;
    for &(right, change) in &crossings {
      if rule.contains(winding) {
        row[left..right].fill(255);
      }
      left = right;
      winding += change;
    }
    if rule.contains(winding) {
      row[left..].fill(255);
    }
  }
  Some((mask, edges))
}

/// TrueType scan conversion rule 1 includes pixel centers on the outline.
/// The usual half-open winding fill omits the far edge of a stem exactly
/// on a half pixel. Include those grid-aligned edges in monochrome glyphs.
/// Enable dropout control for the two-pass Excel printer bitmap scan.
pub fn truetype_glyph_mask(
  path: &BezPath,
  width: u32,
  height: u32,
  dropout_control: bool,
) -> Option<GrayImage> {
  let (mut mask, edges) = sample_path(
    path,
    width,
    height,
    FillRule::Winding,
    [0.5; 2],
    dropout_control,
  )?;
  let span = |a: f64, b: f64, limit: u32| {
    let start = (a.min(b) - 0.5).ceil() as u32;
    let end = ((a.max(b) + 0.5).floor() as u32).min(limit);
    start..end
  };
  for segment in path.segments() {
    let PathSeg::Line(line) = segment else {
      continue;
    };
    let (a, b) = (line.p0, line.p1);
    if a.x == b.x && a.x.fract() == 0.5 && a.x < f64::from(width) {
      for y in span(a.y, b.y, height) {
        mask[(a.x as u32, y)][0] = 255;
      }
    } else if a.y == b.y && a.y.fract() == 0.5 && a.y < f64::from(height) {
      for x in span(a.x, b.x, width) {
        mask[(x, a.y as u32)][0] = 255;
      }
    }
  }
  if dropout_control {
    // Collect both passes before painting. A recovered pixel must not
    // cause a neighboring stub to qualify as a broken stroke.
    let mut repairs = Vec::new();
    stroke_dropouts(&edges, &mask, false, &mut repairs);
    let upright = kurbo::Affine::new([0., 1., -1., 0., f64::from(height), 0.]) * path;
    stroke_dropouts(&ScanEdges::new(&upright), &mask, true, &mut repairs);
    for pixel in repairs {
      mask[pixel][0] = 255;
    }
  }
  Some(mask)
}

// TrueType dropout control. A narrow stroke can cross the interval
// between two unlit centers. Excel keeps the stroke when it continues
// on both neighboring scan lines, but leaves isolated tips alone.
fn stroke_dropouts(
  edges: &ScanEdges,
  mask: &GrayImage,
  vertical: bool,
  repairs: &mut Vec<(u32, u32)>,
) {
  let (width, height) = if vertical {
    (mask.height(), mask.width())
  } else {
    mask.dimensions()
  };
  let pixel = |x, y| if vertical { (y, width - 1 - x) } else { (x, y) };
  let mut repair = |row: u32, start: f64, end: f64, extends_before: bool, extends_after: bool| {
    let right = start.round() as u32;
    if right == 0 || right >= width {
      return;
    }
    let mid = f64::from(right);
    if start <= mid - 0.5 || end >= mid + 0.5 {
      return;
    }
    let lit = |r| mask[pixel(right - 1, r)][0] != 0 || mask[pixel(right, r)][0] != 0;
    if !lit(row) && (extends_before || lit(row - 1)) && (extends_after || lit(row + 1)) {
      // Choose the closer center on the 26.6 grid. Ties favor
      // the left (bottom for the rotated pass).
      let offset = ((start - mid) * 64.).floor() + ((end - mid) * 64.).floor();
      repairs.push(pixel(if offset > 0. { right } else { right - 1 }, row));
    }
  };
  let mut hits = Vec::new();
  let mut tips = Vec::new();
  for row in 1..height.saturating_sub(1) {
    let y = f64::from(row) + 0.5;
    hits.clear();
    tips.clear();
    for edge in edges.candidates(y) {
      let (a, b) = (edge.start(), edge.end());
      let (lo, hi) = if a.y < b.y { (a, b) } else { (b, a) };
      if y == hi.y {
        // Winding excludes the high endpoint. Two edges meeting there
        // can still bridge a gap exactly like a low-end tangent.
        tips.push(hi.x);
      } else if y >= lo.y && y < hi.y {
        let straight = matches!(edge, PathSeg::Line(_)) && a.x == b.x;
        hits.push((
          crossing_x(edge, y),
          if a.y < b.y { -1 } else { 1 },
          straight && lo.y <= y - 1.,
          straight && hi.y >= y + 1.,
        ));
      }
    }
    tips.sort_unstable_by(f64::total_cmp);
    for pair in tips.windows(2) {
      if pair[0] == pair[1] {
        repair(row, pair[0], pair[1], false, false);
      }
    }
    hits.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut winding = 0;
    let mut start = (0., false, false);
    for &(x, dir, before, after) in &hits {
      if winding == 0 {
        start = (x, before, after);
      }
      winding += dir;
      if winding == 0 {
        // A subpixel stem may cross several rows with neither adjacent
        // center lit. A straight side can continue through adjacent rows.
        repair(row, start.0, x, start.1 || before, start.2 || after);
      }
    }
  }
}

/// Grayscale text sample grids used by PowerPoint's fixed-output bitmaps.
#[derive(Clone, Copy)]
pub enum GlyphCoverage {
  /// High-resolution geometry on the printer surface.
  Printer,
  /// Four binary samples after resolving the 4×4 glyph surface. The
  /// alternating tie rule follows the glyph origin on the half-pixel grid.
  Downsampled { half_pixel: bool, levels: [u8; 5] },
}

fn quarter_coverage(bits: u64, flipped: bool) -> usize {
  let phase = u32::from(flipped);
  [
    (0x0033, 3 - phase),
    (0x00cc, 2 + phase),
    (0x3300, 2 + phase),
    (0xcc00, 3 - phase),
  ]
  .into_iter()
  .filter(|&(mask, min)| (bits & mask).count_ones() >= min)
  .count()
}

// Approximate the centre of the Direct2D geometry AA band. At a bend
// the half-pixel miter and the half-pixel unit bisector differ. Use
// their midpoint, clipping the extra reach at sharp cusps. On straight
// segments the endpoint displacements interpolate down to zero.
fn printer_outline(path: &BezPath) -> BezPath {
  use kurbo::{Point, Shape, Vec2};
  let direction = path.area().signum();
  let mut outline = BezPath::new();
  let mut points = Vec::<Point>::new();
  let mut close = |points: &mut Vec<Point>| {
    if points.len() > 1 && points.first() == points.last() {
      points.pop();
    }
    let len = points.len();
    if len >= 3 {
      let normal = |a: Point, b: Point| {
        let edge = (b - a).normalize();
        Vec2::new(edge.y, -edge.x)
      };
      let mut prev = normal(points[len - 1], points[0]);
      for (i, &p) in points.iter().enumerate() {
        let next = normal(p, points[(i + 1) % len]);
        let avg = (prev + next) * 0.5;
        let cos = avg.hypot().clamp(1e-6, 1.);
        let reach = ((1. - cos) / cos).min(2.) * 0.25;
        let q = p + avg * (direction * reach / cos);
        if i == 0 {
          outline.move_to(q);
        } else {
          outline.line_to(q);
        }
        prev = next;
      }
      outline.close_path();
    }
    points.clear();
  };
  kurbo::flatten(path, 1. / 64., |el| match el {
    PathEl::MoveTo(p) => {
      close(&mut points);
      points.push(p);
    }
    PathEl::LineTo(p) if points.last() != Some(&p) => points.push(p),
    PathEl::ClosePath => close(&mut points),
    _ => {}
  });
  close(&mut points);
  outline
}

/// Converts a closed, device-space glyph outline into an antialiased mask.
/// Keep Bézier crossings at their natural precision until the sample grid.
/// A single row of sample bits suffices even at printer resolution.
pub fn grayscale_glyph_mask(
  path: &BezPath,
  width: u32,
  height: u32,
  grid: GlyphCoverage,
) -> Option<GrayImage> {
  if !path.is_finite() {
    return None;
  }
  let adjusted;
  let path = if matches!(grid, GlyphCoverage::Printer) {
    adjusted = printer_outline(path);
    &adjusted
  } else {
    path
  };
  let mut mask = empty_mask(width, height)?;
  let n = match grid {
    GlyphCoverage::Printer => 8,
    GlyphCoverage::Downsampled { .. } => 4,
  };
  let stride = width as usize;
  let limit = stride.checked_mul(n)?;
  let mut bits = Vec::new();
  bits.try_reserve_exact(stride).ok()?;
  bits.resize(stride, 0_u64);
  let edges = ScanEdges::new(path);
  let mut spans = Vec::new();
  let bounds = path.control_box();
  for (iy, row) in mask
    .chunks_exact_mut(stride)
    .enumerate()
    .take(bounds.y1.ceil() as usize)
    .skip(bounds.y0.floor() as usize)
  {
    bits.fill(0);
    for sub in 0..n {
      let y = iy as f64 + (sub as f64 + 0.5) / n as f64;
      spans.clear();
      spans.extend(
        edges
          .at(y)
          .map(|(edge, delta)| (crossing_x(edge, y) * n as f64, delta)),
      );
      spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
      let mut winding = 0;
      let mut first = 0;
      for &(x, delta) in &spans {
        if winding == 0 {
          first = (x - 0.5).ceil() as usize;
        }
        winding += delta;
        if winding == 0 {
          // The downsampled TrueType mask includes both endpoints.
          let end = match grid {
            GlyphCoverage::Printer => (x - 0.5).ceil(),
            GlyphCoverage::Downsampled { .. } => (x + 0.5).floor(),
          } as usize;
          for i in first..end.min(limit) {
            bits[i / n] |= 1 << (sub * n + i % n);
          }
        }
      }
    }
    for (dst, &value) in row.iter_mut().zip(&bits) {
      *dst = match grid {
        GlyphCoverage::Printer => ((value.count_ones() * 255 + 32) / 64) as u8,
        GlyphCoverage::Downsampled { half_pixel, levels } => {
          levels[quarter_coverage(value, half_pixel)]
        }
      };
    }
  }
  Some(mask)
}

/// Allocates a cleared A8 surface with checked dimensions.
pub fn empty_mask(width: u32, height: u32) -> Option<GrayImage> {
  if width == 0 || height == 0 {
    return None;
  }
  let pixels = (width as usize).checked_mul(height as usize)?;
  let mut mask = Vec::new();
  mask.try_reserve_exact(pixels).ok()?;
  mask.resize(pixels, 0);
  GrayImage::from_raw(width, height, mask)
}

struct ScanEdges {
  edges: Vec<PathSeg>,
  buckets: Vec<Vec<usize>>,
  top: f64,
  scale: f64,
}

impl ScanEdges {
  fn new(path: &BezPath) -> Self {
    let edges: Vec<_> = path
      .segments()
      .flat_map(|segment| {
        segment
          .extrema_ranges()
          .into_iter()
          .map(move |range| segment.subsegment(range))
      })
      .filter(|edge| edge.start().y != edge.end().y)
      .collect();
    let bounds = path.control_box();
    let count = edges.len().div_ceil(16).clamp(1, 128);
    let mut scan = Self {
      edges,
      buckets: vec![Vec::new(); count],
      top: bounds.y0,
      scale: if bounds.height() > 0.0 {
        count as f64 / bounds.height()
      } else {
        0.0
      },
    };
    for (i, edge) in scan.edges.iter().enumerate() {
      let (a, b) = (edge.start().y, edge.end().y);
      let low = scan.bucket(a.min(b));
      let high = scan.bucket(a.max(b));
      for bucket in &mut scan.buckets[low..=high] {
        bucket.push(i);
      }
    }
    scan
  }

  fn bucket(&self, y: f64) -> usize {
    (((y - self.top) * self.scale) as usize).min(self.buckets.len() - 1)
  }

  fn candidates(&self, y: f64) -> impl Iterator<Item = PathSeg> + '_ {
    self.buckets[self.bucket(y)].iter().map(|&i| self.edges[i])
  }

  fn at(&self, y: f64) -> impl Iterator<Item = (PathSeg, i32)> + '_ {
    self.candidates(y).filter_map(move |edge| {
      let (a, b) = (edge.start(), edge.end());
      if y < a.y.min(b.y) || y >= a.y.max(b.y) {
        return None;
      }
      let sign = if b.y > a.y { -1 } else { 1 };
      Some((edge, sign))
    })
  }

  fn crossings(
    &self,
    y: f64,
    origin: f64,
    width: usize,
    out: &mut Vec<(usize, i32)>,
    printer: bool,
  ) {
    out.clear();
    for (edge, sign) in self.at(y) {
      let column = match edge {
        PathSeg::Line(line) => {
          let (a, b) = (line.p0, line.p1);
          // Dividing to find the crossing changes the decision for a sample
          // exactly on an almost horizontal line. Search the device columns
          // with the original implicit line equation and endpoint ties.
          let dx = a.x - b.x;
          let dy = b.y - a.y;
          let c = dy * a.x + dx * a.y;
          let min = a.x.min(b.x);
          let max = a.x.max(b.x);
          let mut low = first_column(min, origin, width);
          let mut high = first_column(max, origin, width);
          while low < high {
            let mid = low.midpoint(high);
            let x = origin + mid as f64;
            if x >= max || (x >= min && (dy * x + dx * y - c) * f64::from(sign) <= 0.0) {
              high = mid;
            } else {
              low = mid + 1;
            }
          }
          low
        }
        // Select crossings with the original endpoints. Rounding those
        // endpoints independently can open the contour for a full row.
        PathSeg::Quad(_) if printer => {
          first_column(crossing_x(printer_spline(edge), y), origin, width)
        }
        _ => first_column(crossing_x(edge, y), origin, width),
      };
      if column < width {
        out.push((column, sign));
      }
    }
    out.sort_unstable_by_key(|&(column, _)| column);
  }
}

// The GDI monochrome scan converter reduces the precision of long
// monotone splines. In this range of the control triangle's doubled
// area, measured in pixels squared, it works on a 1/32 pixel grid.
// Round the sample and both vectors away from the initial point in
// each ascending coordinate system. Keep the physical grid fixed by
// shifting the origin instead of rounding individual sample points.
fn printer_spline(edge: PathSeg) -> PathSeg {
  let PathSeg::Quad(q) = edge else { return edge };
  let u = q.p1 - q.p0;
  let v = q.p2 - q.p1;
  if u.x * v.x < 0. || u.y * v.y < 0. {
    return edge;
  }
  // GetGlyphOutlineW controls in 26.6 units show a second precision
  // boundary at a span of 1024 units (16 pixels). Keep larger curves
  // outside the measured range on the ordinary scan path.
  let span = q.p2 - q.p0;
  let extent = span.x.abs().max(span.y.abs());
  let min_area = if extent >= 16. { 32. } else { 64. };
  if extent >= 32. || !(min_area..256.).contains(&u.cross(v).abs()) {
    return edge;
  }
  let axis = |a: f64, b: f64, c: f64| {
    let scale = if a > c { -32. } else { 32. };
    let base = (a * scale).floor();
    let round = |x: f64| (base + ((x - a) * scale).ceil()) / scale;
    [base / scale, round(b), round(c)]
  };
  let x = axis(q.p0.x, q.p1.x, q.p2.x);
  let y = axis(q.p0.y, q.p1.y, q.p2.y);
  PathSeg::Quad(kurbo::QuadBez::new(
    (x[0], y[0]),
    (x[1], y[1]),
    (x[2], y[2]),
  ))
}

fn crossing_x(edge: PathSeg, y: f64) -> f64 {
  let (a, b) = (edge.start(), edge.end());
  // Retain kurbo's polynomial order and its nearest endpoint fallback when
  // the computed root lies just outside [0, 1]. The control hull also
  // supplies the inclusive far endpoint even at a rounding tie.
  let endpoint = || {
    if (a.y - y).abs() <= (b.y - y).abs() {
      0.0
    } else {
      1.0
    }
  };
  match edge {
    PathSeg::Line(_) => a.x + (b.x - a.x) * ((y - a.y) / (b.y - a.y)),
    PathSeg::Quad(q) => {
      let roots = solve_quadratic(a.y - y, 2.0 * (q.p1.y - a.y), b.y - 2.0 * q.p1.y + a.y);
      let t = roots
        .into_iter()
        .find(|t| (0.0..=1.0).contains(t))
        .unwrap_or_else(endpoint);
      q.eval(t)
        .x
        .clamp(a.x.min(b.x).min(q.p1.x), a.x.max(b.x).max(q.p1.x))
    }
    PathSeg::Cubic(c) => {
      let roots = solve_cubic(
        a.y - y,
        3.0 * (c.p1.y - a.y),
        3.0 * (c.p2.y - 2.0 * c.p1.y + a.y),
        b.y - 3.0 * c.p2.y + 3.0 * c.p1.y - a.y,
      );
      let t = roots
        .into_iter()
        .find(|t| (0.0..=1.0).contains(t))
        .unwrap_or_else(endpoint);
      c.eval(t).x.clamp(
        a.x.min(b.x).min(c.p1.x).min(c.p2.x),
        a.x.max(b.x).max(c.p1.x).max(c.p2.x),
      )
    }
  }
}

// Find the first sampled x >= crossing. Subtraction can round across a grid
// point, so check its immediate neighbor using the coordinates actually sampled.
fn first_column(x: f64, origin: f64, width: usize) -> usize {
  let column = ((x - origin).ceil() as usize).min(width);
  if column > 0 && origin + (column - 1) as f64 >= x {
    column - 1
  } else if column < width && origin + (column as f64) < x {
    column + 1
  } else {
    column
  }
}

#[cfg(test)]
mod tests {
  #[test]
  fn quarter_samples_alternate_half_coverage_ties() {
    // Native DirectWrite staircase with x,y >= 1/4 and x,y >= 1/2.
    assert_eq!(super::quarter_coverage(0xeee0, false), 3);
    assert_eq!(super::quarter_coverage(0xeee0, true), 1);
    assert_eq!(super::quarter_coverage(0xcc00, false), 1);
    assert_eq!(super::quarter_coverage(0xeeee, true), 3);
  }

  #[test]
  fn monochrome_stems_include_pixel_centers_on_both_edges() {
    use super::{FillRule, point_sample_mask, truetype_glyph_mask};
    use kurbo::{Rect, Shape};
    let path = Rect::new(0.5, 0.5, 1.5, 2.5).to_path(0.1);
    let glyph = truetype_glyph_mask(&path, 3, 3, true).unwrap();
    assert_eq!(glyph.as_raw(), &[255, 255, 0, 255, 255, 0, 255, 255, 0]);
    let shape = point_sample_mask(&path, 3, 3, FillRule::Winding, [0.5; 2]).unwrap();
    assert_eq!(shape.as_raw(), &[255, 0, 0, 255, 0, 0, 0, 0, 0]);
  }

  #[test]
  fn dropout_control_reconnects_thin_strokes_in_both_directions() {
    use kurbo::{Affine, BezPath, Rect, Shape};
    let mut path = BezPath::new();
    for rect in [
      Rect::new(0., 0., 2., 1.),
      Rect::new(0., 2., 2., 3.),
      Rect::new(0.6, 1., 1.1, 2.),
      Rect::new(2.6, 1., 3.1, 2.),
    ] {
      path.extend(rect.to_path(0.1));
    }
    let plain = super::truetype_glyph_mask(&path, 4, 4, false).unwrap();
    assert_eq!(plain[(0, 1)][0], 0);
    let mono = super::truetype_glyph_mask(&path, 4, 4, true).unwrap();
    assert_eq!(mono[(0, 1)][0], 255);
    assert_eq!(mono[(1, 1)][0], 0);
    assert_eq!(mono[(2, 1)][0], 0);
    let rotated = Affine::new([0., 1., 1., 0., 0., 0.]) * path;
    let mono = super::truetype_glyph_mask(&rotated, 4, 4, true).unwrap();
    assert_eq!(mono[(1, 0)][0], 255);
    assert_eq!(mono[(1, 2)][0], 0);
  }

  #[test]
  fn touching_scan_edges_can_bridge_a_stroke() {
    use kurbo::{BezPath, Rect, Shape};
    let mut path = BezPath::new();
    path.extend(Rect::new(0., 0., 1., 1.).to_path(0.1));
    path.move_to((1.25, 1.5));
    path.line_to((2., 3.));
    path.line_to((1., 3.));
    path.close_path();
    let reflected = kurbo::Affine::new([1., 0., 0., -1., 0., 3.]) * &path;
    for outline in [&path, &reflected] {
      let plain = super::truetype_glyph_mask(outline, 3, 3, false).unwrap();
      let mono = super::truetype_glyph_mask(outline, 3, 3, true).unwrap();
      assert_eq!(plain[(1, 1)][0], 0);
      assert_eq!(mono[(1, 1)][0], 255);
    }
  }

  #[test]
  fn printer_preserves_the_interior_of_a_subpixel_stem() {
    use kurbo::{Rect, Shape};
    let path = Rect::new(1., 0.625, 7., 1.25).to_path(0.1);
    let mask = super::truetype_glyph_mask(&path, 8, 3, true).unwrap();
    assert_eq!(mask[(3, 0)][0], 255);
    assert_eq!(mask[(3, 1)][0], 0);
  }

  #[test]
  fn printer_rounding_keeps_the_shared_endpoint_on_its_original_row() {
    let mut path = kurbo::BezPath::new();
    let top = 1.5 + 1. / 64.;
    path.move_to((1., top));
    path.quad_to((15., top + 5.), (20., top + 22.));
    path.line_to((24., top + 22.));
    path.line_to((24., top));
    path.close_path();
    let mask = super::truetype_glyph_mask(&path, 32, 32, true).unwrap();
    // Dropout control may preserve the thin upper-left corner. A
    // mismatched crossing fills even the space beyond the right edge.
    for x in 24..32 {
      assert_eq!(mask[(x, 1)][0], 0);
    }
  }

  #[test]
  fn printer_rounds_long_quadratics_relative_to_their_start() {
    // GDI monochrome control at 32 ppem in a 2048-unit em.
    let point = |(x, y): (i32, i32)| (f64::from(x) / 64., 32. - f64::from(y) / 64.);
    for (a, b, c, pixel, normal, printer) in [
      ((521, 246), (822, 617), (825, 1666), (11, 20), 0, 255),
      // Contours either side of the 16 pixel threshold.
      ((285, 1175), (871, 1122), (1308, 808), (15, 16), 0, 0),
      ((1341, 480), (939, 1189), (405, 1504), (15, 16), 255, 0),
    ] {
      let mut path = kurbo::BezPath::new();
      path.move_to(point(a));
      path.quad_to(point(b), point(c));
      path.line_to(point((1984, c.1)));
      path.line_to(point((1984, a.1)));
      path.close_path();
      let plain = super::truetype_glyph_mask(&path, 32, 32, false).unwrap();
      let mono = super::truetype_glyph_mask(&path, 32, 32, true).unwrap();
      assert_eq!(plain[pixel][0], normal);
      assert_eq!(mono[pixel][0], printer);
    }
  }

  #[test]
  fn curve_winding_index_preserves_open_closed_and_boundary_queries() {
    use kurbo::{BezPath, Point, Shape};
    let mut path = BezPath::new();
    for i in 0..40 {
      let x = f64::from(i % 5) * 7.0;
      let y = f64::from(i / 5) * 3.125;
      path.move_to((x, y));
      path.curve_to((x + 4.0, y - 5.0), (x - 3.0, y + 8.0), (x + 5.0, y + 2.0));
      path.quad_to((x - 5.0, y + 6.0), (x + 3.0, y));
      if i % 3 != 0 {
        path.close_path();
      }
    }
    let edges = super::ScanEdges::new(&path);
    let mut crossings = Vec::new();
    for y in -40..160 {
      let y = f64::from(y) / 4.0;
      for y in [y.next_down(), y, y.next_up()] {
        for origin in [-10.0, -9.75, -9.5, -9.25] {
          edges.crossings(y, origin, 55, &mut crossings, false);
          let mut next = 0;
          let mut winding = 0;
          for column in 0..55 {
            while next < crossings.len() && crossings[next].0 == column {
              winding += crossings[next].1;
              next += 1;
            }
            let point = Point::new(origin + column as f64, y);
            assert_eq!(winding, path.winding(point), "{point:?}");
          }
        }
      }
    }
  }
}
