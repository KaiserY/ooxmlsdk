//! Reconnect the textured glyph mesh across inset events.
use std::collections::HashMap;

use super::{
  Static3dTextGeometry, TextBevelMaterialEndpoint, TextBevelMeshCell, TextBevelProfileStrip,
  TextSurfaceVertex, contour_outward,
};

type InsetPoint = [u32; 3];

// The inset graph emits the same point at the end and start of adjoining
// cells. Never merge nearby but distinct vertices across a narrow stroke.
fn inset_point((x, y): (f32, f32), inset: f32) -> InsetPoint {
  [x.to_bits(), y.to_bits(), inset.to_bits()]
}

pub(super) struct BevelSweep {
  continuation: HashMap<usize, (usize, usize)>,
  carried: HashMap<usize, (usize, TextSurfaceVertex)>,
  through_normals: HashMap<InsetPoint, [f32; 2]>,
}

impl BevelSweep {
  pub(super) fn new(cells: &[TextBevelMeshCell]) -> Self {
    let mut continuation = HashMap::new();
    let mut through_normals = HashMap::new();
    let mut previous = HashMap::new();
    let mut normals = HashMap::new();
    for (i, cell) in cells.iter().enumerate() {
      // An event on the opposite edge can split just one trajectory.
      // Keep the other side connected across this strip.
      let edge = (
        cell.contour_index,
        cell.edge_index,
        cell.profile_strip_index,
      );
      let boundary =
        |points: [(f32, f32); 2]| (edge, points.map(|(x, y)| [x.to_bits(), y.to_bits()]));
      if let Some(j) = previous.remove(&boundary(cell.outer_points)) {
        let prior: &TextBevelMeshCell = &cells[j];
        let [left, right] = std::array::from_fn(|k| prior.trajectories[k] == cell.trajectories[k]);
        if left != right {
          continuation.insert(j, (i, usize::from(right)));
        }
      }
      previous.insert(boundary(cell.inner_points), i);

      // Where a ridge ends at a smooth join, use the normal shared by
      // the two outgoing faces for its terminal vertex as well.
      for (point, normal) in cell
        .outer_points
        .into_iter()
        .zip([cell.normals.0, cell.normals.1])
      {
        let key = inset_point(point, cell.outer_profile.inset);
        if let Some(other) = normals.insert(key, normal)
          && other[0] * normal[0] + other[1] * normal[1] > 0.99999
        {
          through_normals.insert(key, normal);
        }
      }
    }
    Self {
      continuation,
      carried: HashMap::new(),
      through_normals,
    }
  }

  pub(super) fn adjust_normals(
    &self,
    cell: &TextBevelMeshCell,
    geometry: &Static3dTextGeometry,
    strip: TextBevelProfileStrip,
    outer: &mut [TextBevelMaterialEndpoint; 2],
    inner: &mut [TextBevelMaterialEndpoint; 2],
  ) {
    let points = &geometry.contours[cell.contour_index].points;
    let start = cell.edge_index;
    let face = contour_outward(
      points[start],
      points[(start + 1) % points.len()],
      geometry.solid_on_right,
    );
    // Only the original corners of the profile strip inherit the
    // smoothed contour normals. New vertices lie on the source face.
    for k in 0..2 {
      if !cell.source_corners[k] || cell.outer_profile.inset != strip.outer.inset {
        outer[k].outward = face;
      }
      if !cell.source_corners[k] || cell.inner_profile.inset != strip.inner.inset {
        inner[k].outward = face;
      }
      let key = inset_point(cell.inner_points[k], cell.inner_profile.inset);
      if let Some(&normal) = self.through_normals.get(&key) {
        inner[k].outward = normal;
      }
    }
  }

  pub(super) fn connect(
    &mut self,
    index: usize,
    outer: &mut [TextSurfaceVertex; 2],
    inner: &mut [TextSurfaceVertex; 2],
  ) {
    if let Some((side, vertex)) = self.carried.remove(&index) {
      outer[side] = vertex;
    }
    if let Some(&(next, side)) = self.continuation.get(&index) {
      // Collapse this edge of the quad and carry its last lit endpoint
      // into the next cell without introducing an intermediate highlight.
      inner[side] = outer[side];
      self.carried.insert(next, (side, outer[side]));
    }
  }
}
