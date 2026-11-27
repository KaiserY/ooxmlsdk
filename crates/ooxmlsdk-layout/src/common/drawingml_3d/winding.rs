//! Exact winding queries over the edges of an inset cap.
//!
//! As in WPF's geometry scanner, only edges active at the query height can
//! contribute to winding. Queries here need not arrive in scan order (the cap
//! can be projected), so retain bounded height buckets instead of a mutable
//! sweep list. Buckets select candidates only: no vertex, crossing predicate,
//! sample location or fill convention is quantized.

type Edge = [(f32, f32); 2];

pub(super) struct BoundaryWinding {
  edges: Vec<Edge>,
  buckets: Option<AxisBuckets>,
}

/// A bounded index of intervals along one axis. Its bins select candidates
/// without modifying coordinates or crossing predicates.
pub(super) struct AxisBuckets {
  buckets: Vec<Vec<usize>>,
  origin: f64,
  scale: f64,
}

impl AxisBuckets {
  pub(super) fn new(
    count: usize,
    intervals: impl Iterator<Item = (usize, f32, f32)> + Clone,
  ) -> Option<Self> {
    if count < 2 {
      return None;
    }
    let (near, far) = intervals.clone().try_fold(
      (f64::INFINITY, f64::NEG_INFINITY),
      |(near, far), (_, first, last)| {
        (first.is_finite() && last.is_finite())
          .then_some((near.min(f64::from(first)), far.max(f64::from(last))))
      },
    )?;
    if far <= near {
      return None;
    }
    let mut result = Self {
      buckets: vec![Vec::new(); count],
      origin: near,
      scale: count as f64 / (far - near),
    };
    for (index, first, last) in intervals {
      let first_bucket = result.bucket(first);
      let last_bucket = result.bucket(last);
      // Include both endpoints' buckets. The monotone mapping then contains
      // every intermediate query coordinate, including bucket boundaries.
      for bucket in &mut result.buckets[first_bucket..=last_bucket] {
        bucket.push(index);
      }
    }
    Some(result)
  }

  fn bucket(&self, coordinate: f32) -> usize {
    (((f64::from(coordinate) - self.origin) * self.scale) as usize).min(self.buckets.len() - 1)
  }

  pub(super) fn candidates(&self, coordinate: f32) -> Option<&[usize]> {
    coordinate
      .is_finite()
      .then(|| self.buckets[self.bucket(coordinate)].as_slice())
  }
}

impl BoundaryWinding {
  pub(super) fn new(edges: Vec<Edge>) -> Self {
    let buckets = (edges.len() >= 32
      && edges
        .iter()
        .flatten()
        .all(|&(x, y)| x.is_finite() && y.is_finite()))
    .then(|| {
      AxisBuckets::new(
        edges.len().div_ceil(16).min(128),
        edges
          .iter()
          .enumerate()
          .filter_map(|(index, &[first, second])| {
            (first.1 != second.1).then_some((index, first.1.min(second.1), first.1.max(second.1)))
          }),
      )
    })
    .flatten();
    Self { edges, buckets }
  }

  pub(super) fn contains(&self, point: (f32, f32)) -> bool {
    self.winding(point) != 0
  }

  pub(super) fn winding(&self, point: (f32, f32)) -> i32 {
    if let Some(candidates) = self
      .buckets
      .as_ref()
      .and_then(|bins| bins.candidates(point.1))
    {
      candidates
        .iter()
        .map(|&index| edge_winding(&self.edges[index], point))
        .sum()
    } else {
      self
        .edges
        .iter()
        .map(|edge| edge_winding(edge, point))
        .sum()
    }
  }
}

fn edge_winding(&[first, second]: &Edge, point: (f32, f32)) -> i32 {
  if first.1 <= point.1 {
    if second.1 > point.1 && super::text_surface_edge(first, second, point) > 0.0 {
      return 1;
    }
  } else if second.1 <= point.1 && super::text_surface_edge(first, second, point) < 0.0 {
    return -1;
  }
  0
}

#[cfg(test)]
mod tests {
  use super::{BoundaryWinding, Edge, edge_winding};

  fn check(edges: Vec<Edge>, points: impl IntoIterator<Item = (f32, f32)>) {
    let boundary = BoundaryWinding::new(edges);
    for point in points {
      let expected = boundary
        .edges
        .iter()
        .map(|edge| edge_winding(edge, point))
        .sum::<i32>()
        != 0;
      assert_eq!(boundary.contains(point), expected, "point={point:?}");
    }
  }

  #[test]
  fn buckets_preserve_winding_at_vertices_holes_and_adjacent_floats() {
    let mut edges = Vec::new();
    for index in 0..64 {
      let x = index as f32 * 3.125 - 100.0;
      let y = (index % 7) as f32 * 0.375 - 1.0;
      for (inset, reverse) in [(0.0, false), (0.25, true)] {
        let mut points = [
          (x + inset, y + inset),
          (x + 2.0 - inset, y + inset),
          (x + 1.25, y + 3.0 - inset),
          (x + inset, y + 3.0 - inset),
        ];
        if reverse {
          points.reverse();
        }
        edges.extend((0..4).map(|i| [points[i], points[(i + 1) % 4]]));
      }
    }
    let mut queries = Vec::new();
    for &[a, b] in &edges {
      for point in [a, b, ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5)] {
        for x in [point.0.next_down(), point.0, point.0.next_up()] {
          for y in [point.1.next_down(), point.1, point.1.next_up()] {
            queries.push((x, y));
          }
        }
      }
    }
    queries.extend((-100..101).flat_map(|x| (-30..81).map(move |y| (x as f32, y as f32 / 10.0))));
    check(edges, queries);
  }

  #[test]
  fn buckets_preserve_degenerate_and_nonfinite_queries() {
    for edges in [
      Vec::new(),
      vec![[(0.0, 1.0), (2.0, 1.0)]; 64],
      vec![[(0.0, -f32::MAX), (1.0, f32::MAX)]; 64],
      vec![[(0.0, f32::NAN), (1.0, f32::INFINITY)]; 64],
    ] {
      check(
        edges,
        [
          (0.0, 0.0),
          (1.0, 1.0),
          (0.0, f32::NAN),
          (0.0, f32::INFINITY),
          (0.0, f32::NEG_INFINITY),
        ],
      );
    }
  }
}
