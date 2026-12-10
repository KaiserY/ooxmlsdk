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
    edges.crossings(y as f64 + origin_y, origin_x, stride, &mut crossings);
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

  fn crossings(&self, y: f64, origin: f64, width: usize, out: &mut Vec<(usize, i32)>) {
    out.clear();
    for &index in &self.buckets[self.bucket(y)] {
      let edge = self.edges[index];
      let (a, b) = (edge.start(), edge.end());
      if y < a.y.min(b.y) || y >= a.y.max(b.y) {
        continue;
      }
      let sign = if b.y > a.y { -1 } else { 1 };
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
      let column = match edge {
        PathSeg::Line(_) => {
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
        PathSeg::Quad(q) => {
          let roots = solve_quadratic(a.y - y, 2.0 * (q.p1.y - a.y), b.y - 2.0 * q.p1.y + a.y);
          let t = roots
            .into_iter()
            .find(|t| (0.0..=1.0).contains(t))
            .unwrap_or_else(endpoint);
          let x = q
            .eval(t)
            .x
            .clamp(a.x.min(b.x).min(q.p1.x), a.x.max(b.x).max(q.p1.x));
          first_column(x, origin, width)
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
          let x = c.eval(t).x.clamp(
            a.x.min(b.x).min(c.p1.x).min(c.p2.x),
            a.x.max(b.x).max(c.p1.x).max(c.p2.x),
          );
          first_column(x, origin, width)
        }
      };
      if column < width {
        out.push((column, sign));
      }
    }
    out.sort_unstable_by_key(|&(column, _)| column);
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
          edges.crossings(y, origin, 55, &mut crossings);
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
