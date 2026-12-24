//! Native OfficeArt freeforms (MS-ODRAW 2.2.53–54, 2.3.6 and 2.4.30–31).

use olecfsdk::office_art::{OfficeArtPathRef, OfficeArtShapeFlags};

use super::text_warp_projection::vml_arc_cubics;
use super::{DrawingPath, DrawingPathFillMode, PathCommand, Point, Pt};

pub(crate) fn orientation(flags: OfficeArtShapeFlags, rotation: i32) -> (f64, bool, bool) {
  let flip_x = flags.contains(OfficeArtShapeFlags::FLIP_HORIZONTAL);
  let flip_y = flags.contains(OfficeArtShapeFlags::FLIP_VERTICAL);
  // OfficeArt reflects the rotated shape in the parent's axes. Moving a
  // single reflection before rotation reverses the angle.
  let angle = f64::from(rotation) / 65_536.0;
  (
    if flip_x != flip_y { -angle } else { angle },
    flip_x,
    flip_y,
  )
}

/// OfficeArt msosptBentArrow. The two handles locate the base of
/// the head and the top of the shaft in a 21600-unit coordinate space.
/// The bend is an ellipse even on a square host. Its two boundaries
/// have the same centre and different radii.
pub(crate) fn bent_arrow(
  width: f32,
  height: f32,
  head: Option<i32>,
  shaft: Option<i32>,
) -> DrawingPath {
  use PathCommand::{Close, CubicTo, LineTo, MoveTo};
  const EXTENT: i32 = 21600;
  const TURN_X: i32 = 12427;
  const TURN_Y: i32 = 12158;
  let head = head.unwrap_or(15126).clamp(TURN_X, EXTENT);
  let upper = shaft.unwrap_or(2912).clamp(0, TURN_Y / 2);
  let lower = TURN_Y - upper;
  // The preset uses a fixed-point aspect correction for the vertical arm.
  let stem = (lower - upper) * 32768 / 32059;
  let point = |x: i32, y: i32| Point {
    x: Pt::from_f64(f64::from(width) * f64::from(x) / f64::from(EXTENT)),
    y: Pt::from_f64(f64::from(height) * f64::from(y) / f64::from(EXTENT)),
  };
  let control = |radius: i32| (f64::from(radius) * 0.5522847498307935).round() as i32;
  DrawingPath {
    commands: vec![
      MoveTo(point(EXTENT, TURN_Y / 2)),
      LineTo(point(head, 0)),
      LineTo(point(head, upper)),
      LineTo(point(TURN_X, upper)),
      CubicTo {
        control1: point(TURN_X - control(TURN_X), upper),
        control2: point(0, TURN_Y - control(lower)),
        end: point(0, TURN_Y),
      },
      LineTo(point(0, EXTENT)),
      LineTo(point(stem, EXTENT)),
      LineTo(point(stem, TURN_Y)),
      CubicTo {
        control1: point(stem, TURN_Y - control(upper)),
        control2: point(TURN_X - control(TURN_X - stem), lower),
        end: point(TURN_X, lower),
      },
      LineTo(point(head, lower)),
      LineTo(point(head, TURN_Y)),
      Close,
    ],
    ..Default::default()
  }
}

/// The binary arc preset stores a stroke arc, a fill arc and the sector
/// vertex, in that order. They are independent even when the four points
/// happen to match. The anchor and geometry bounds describe the sector.
pub(crate) fn shape_paths(
  kind: u16,
  mut source: OfficeArtPathRef<'_>,
  width: f32,
  height: f32,
) -> Option<Vec<DrawingPath>> {
  let sector = kind == 19 && source.segments.is_empty();
  if sector {
    source.segments = &[
      0xa604, 0xaa00, 0x8000, 0xa604, 0xab00, 0x0001, 0x6001, 0x8000,
    ];
  }
  let bounds = source.bounds;
  let scale = |first: i32, last: i32, size: f32| {
    let extent = i64::from(last) - i64::from(first);
    (extent != 0 && size.is_finite()).then(|| f64::from(size) / extent as f64)
  };
  let sx = scale(bounds.left, bounds.right, width)?;
  let sy = scale(bounds.top, bounds.bottom, height)?;
  // Compact OfficeArt arcs can describe a full 43200-unit ellipse.
  // Recover the unsigned coordinate only when its signed value is
  // outside a nonnegative geometry box and the high bit belongs inside.
  let compact = sector
    && matches!(
      source.vertices,
      olecfsdk::office_art::OfficeArtPointsRef::I16(_)
    );
  let coord = |v: i64, first: i32, last: i32| {
    if compact && v < 0 && first >= 0 && (i64::from(first)..=i64::from(last)).contains(&(v + 65536))
    {
      v + 65536
    } else {
      v
    }
  };
  let mut points = (0..source.vertices.len()).map(|i| {
    let (x, y) = source.vertices.point(i)?;
    let (x, y) = (
      coord(x, bounds.left, bounds.right),
      coord(y, bounds.top, bounds.bottom),
    );
    // pVertices also admits pGuides references. Do not project an
    // unresolved guide index as a very large negative coordinate.
    let guide = i64::from(i32::MIN)..=i64::from(i32::MIN) + 127;
    if guide.contains(&x) || guide.contains(&y) {
      return None;
    }
    Some([i32::try_from(x).ok()?, i32::try_from(y).ok()?])
  });
  let project = |[x, y]: [i32; 2]| Point {
    x: Pt::from_f64((f64::from(x) - f64::from(bounds.left)) * sx),
    y: Pt::from_f64((f64::from(y) - f64::from(bounds.top)) * sy),
  };
  let cubic = |[control1, control2, end]: [[i32; 2]; 3]| PathCommand::CubicTo {
    control1: project(control1),
    control2: project(control2),
    end: project(end),
  };
  // A MoveTo after Close can start a hole or a disjoint contour
  // within one paint operation.
  let mut result = Vec::new();
  let mut path = DrawingPath::default();
  if source.segments.is_empty() {
    if source.shape_path > 3 || points.len() < 2 {
      return None;
    }
    path
      .commands
      .push(PathCommand::MoveTo(project(points.next()??)));
    while points.len() > 0 {
      path.commands.push(if source.shape_path < 2 {
        PathCommand::LineTo(project(points.next()??))
      } else {
        cubic(triple(&mut points)?)
      });
    }
    if matches!(source.shape_path, 1 | 3) {
      path.commands.push(PathCommand::Close);
    }
    return Some(vec![path]);
  }
  if source.segments.last() != Some(&0x8000) {
    return None;
  }
  for &segment in source.segments {
    let count = segment & 0x1fff;
    match segment >> 13 {
      op @ (0 | 1) if count != 0 && !path.commands.is_empty() => {
        for _ in 0..count {
          path.commands.push(if op == 0 {
            PathCommand::LineTo(project(points.next()??))
          } else {
            cubic(triple(&mut points)?)
          });
        }
      }
      2 if count == 0 => path
        .commands
        .push(PathCommand::MoveTo(project(points.next()??))),
      3 if count == 1 && !path.commands.is_empty() => path.commands.push(PathCommand::Close),
      4 if count == 0 && !path.commands.is_empty() => result.push(std::mem::take(&mut path)),
      5 if matches!(segment >> 8, 0xa1..=0xa6) => {
        // MSOPATHESCAPEINFO counts POINTs. A1/A2 take a center, radii
        // and signed 16.16 angles. A3–A6 take a box and two radial points.
        let op = segment >> 8;
        let count = segment & 0xff;
        let stride = if op <= 0xa2 { 3 } else { 4 };
        if count == 0 || !count.is_multiple_of(stride) {
          return None;
        }
        for _ in 0..count / stride {
          let arc = if op <= 0xa2 {
            let [[cx, cy], [rx, ry], [start, sweep]] = triple(&mut points)?;
            [cx, cy, rx, ry, start, sweep]
          } else {
            let [a, b, start] = triple(&mut points)?;
            radial_arc(a, b, start, points.next()??, op >= 0xa5)?
          };
          let curve = vml_arc_cubics(arc)?;
          let (first, controls) = curve.split_first()?;
          let first = project(*first);
          if op & 1 == 1 && !path.commands.is_empty() {
            path.commands.push(PathCommand::LineTo(first));
          } else {
            if matches!(path.commands.last(), Some(PathCommand::MoveTo(_))) {
              path.commands.pop();
            }
            path.commands.push(PathCommand::MoveTo(first));
          }
          path
            .commands
            .extend(controls.as_chunks::<3>().0.iter().copied().map(cubic));
        }
      }
      5 if segment & 0xff == 0 => match (segment >> 8) & 0x1f {
        0x0a => path.fill_mode = DrawingPathFillMode::None,
        0x0b => path.stroke = false,
        // Editing hints for the adjoining control points consume no vertices.
        0x0c..=0x14 => {}
        _ => return None,
      },
      _ => return None,
    }
  }
  if sector {
    // Paint the sector first, leaving the full stroke visible.
    result.reverse();
  }
  (points.len() == 0).then_some(result)
}

/// Normalize the rays in ellipse space before finding their angles. A pair
/// of coincident rays describes a full turn, including on a quadrant axis.
fn radial_arc(
  a: [i32; 2],
  b: [i32; 2],
  start: [i32; 2],
  end: [i32; 2],
  clockwise: bool,
) -> Option<[i32; 6]> {
  let axis = |lo: i32, hi: i32| {
    let (lo, hi) = (i64::from(lo), i64::from(hi));
    (((hi + lo) / 2) as i32, ((hi - lo).abs() / 2) as i32)
  };
  let (cx, rx) = axis(a[0], b[0]);
  let (cy, ry) = axis(a[1], b[1]);
  if rx == 0 || ry == 0 {
    return None;
  }
  const TURN: i32 = 360 << 16;
  let angle = |[x, y]: [i32; 2]| {
    let u = (f64::from(x) - f64::from(cx)) / f64::from(rx);
    let v = (f64::from(cy) - f64::from(y)) / f64::from(ry);
    (u != 0.0 || v != 0.0).then(|| (v.atan2(u).to_degrees() * 65536.0).round() as i32)
  };
  let start = angle(start)?;
  let delta = (angle(end)? - start).rem_euclid(TURN);
  let sweep = if clockwise {
    delta - TURN
  } else if delta == 0 {
    TURN
  } else {
    delta
  };
  Some([cx, cy, rx, ry, start, sweep])
}

fn triple(points: &mut impl Iterator<Item = Option<[i32; 2]>>) -> Option<[[i32; 2]; 3]> {
  Some([points.next()??, points.next()??, points.next()??])
}

#[cfg(test)]
mod tests {
  use olecfsdk::office_art::{
    OfficeArtPoint16, OfficeArtPoint32, OfficeArtPointsRef, OfficeArtRect,
  };

  use super::*;

  fn paths(source: OfficeArtPathRef<'_>, width: f32, height: f32) -> Option<Vec<DrawingPath>> {
    shape_paths(0, source, width, height)
  }

  #[test]
  fn compressed_arc_can_span_a_double_size_coordinate_system() {
    let coordinates = [
      (0, 0),
      (43200, 43200),
      (21600, 0),
      (21388, 1),
      (0, 0),
      (43200, 43200),
      (21600, 0),
      (21388, 1),
      (21600, 21600),
    ];
    let full = coordinates.map(|(x, y)| OfficeArtPoint32 { x, y });
    let points = coordinates.map(|(x, y)| OfficeArtPoint16 {
      x: x as i16,
      y: y as i16,
    });
    let mut shape = source(&points, &[]);
    shape.bounds = OfficeArtRect {
      left: 0,
      top: 0,
      right: 43200,
      bottom: 43200,
    };
    let layers = shape_paths(19, shape, 40., 20.).unwrap();
    // Compare both complete paths after integer arc quantization. The
    // radial start can round down by one unit before projection.
    shape.vertices = OfficeArtPointsRef::I32(&full);
    assert_eq!(layers, shape_paths(19, shape, 40., 20.).unwrap());
    assert_eq!(layers[1].commands.len(), 5);
    assert!(
      matches!(layers[1].commands[1], PathCommand::CubicTo { end, .. }
       if end.x == Pt::from_f64(40.) && end.y == Pt::from_f64(10.))
    );
  }

  fn source<'a>(points: &'a [OfficeArtPoint16], segments: &'a [u16]) -> OfficeArtPathRef<'a> {
    OfficeArtPathRef {
      bounds: OfficeArtRect {
        left: -10,
        top: 5,
        right: 10,
        bottom: 15,
      },
      vertices: OfficeArtPointsRef::I16(points),
      shape_path: 4,
      segments,
    }
  }

  #[test]
  fn subpaths_keep_their_shared_fill_and_end_resets_paint_flags() {
    let start = OfficeArtPoint16 { x: -10, y: 5 };
    let end = OfficeArtPoint16 { x: 10, y: 15 };
    let vertices = [start, end, start, end, start, end, start, end];
    let segments = [
      0x4000, 0xac00, 1, 0x6001, 0x4000, 0xaf00, 0x2001, 0x6001, 0xab00, 0x8000, 0x4000, 1, 0xaa00,
      0x8000,
    ];
    let paths = paths(source(&vertices, &segments), 50.0, 40.0).unwrap();
    assert_eq!(paths.len(), 2);
    let a = Point {
      x: Pt(0.0),
      y: Pt(0.0),
    };
    let b = Point {
      x: Pt(50.0),
      y: Pt(40.0),
    };
    assert_eq!(
      paths[0].commands,
      [
        PathCommand::MoveTo(a),
        PathCommand::LineTo(b),
        PathCommand::Close,
        PathCommand::MoveTo(a),
        PathCommand::CubicTo {
          control1: b,
          control2: a,
          end: b
        },
        PathCommand::Close,
      ]
    );
    assert!(!paths[0].stroke);
    assert_eq!(paths[0].fill_mode, DrawingPathFillMode::Normal);
    assert!(paths[1].stroke);
    assert_eq!(paths[1].fill_mode, DrawingPathFillMode::None);
  }

  #[test]
  fn angle_ellipse_projects_integer_controls_and_preserves_the_join_mode() {
    let mut vertices = [
      OfficeArtPoint32 { x: 750, y: 0 },
      OfficeArtPoint32 { x: 500, y: 0 },
      OfficeArtPoint32 { x: 500, y: 500 },
      OfficeArtPoint32 {
        x: 0,
        y: -180 << 16,
      },
    ];
    let draw = |vertices: &[OfficeArtPoint32], segment| {
      paths(
        OfficeArtPathRef {
          bounds: OfficeArtRect {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 500,
          },
          vertices: OfficeArtPointsRef::I32(vertices),
          shape_path: 4,
          segments: &[0x4000, segment, 0x8000],
        },
        100.0,
        50.0,
      )
    };
    let start = Point {
      x: Pt(100.0),
      y: Pt(0.0),
    };
    let disconnected = draw(&vertices, 0xa203).unwrap();
    let [
      PathCommand::MoveTo(first),
      PathCommand::CubicTo { end: bottom, .. },
      PathCommand::CubicTo { end, .. },
    ] = disconnected[0].commands.as_slice()
    else {
      panic!("expected a semicircle");
    };
    assert_eq!(*first, start);
    assert_eq!(
      *bottom,
      Point {
        x: Pt(50.0),
        y: Pt(50.0)
      }
    );
    assert_eq!(
      *end,
      Point {
        x: Pt(0.0),
        y: Pt(0.0)
      }
    );
    let connected = draw(&vertices, 0xa103).unwrap();
    assert_eq!(connected[0].commands[1], PathCommand::LineTo(start));
    assert_eq!(connected[0].commands[2..], disconnected[0].commands[1..]);
    assert!(draw(&vertices, 0xa202).is_none());
    assert!(draw(&vertices[..3], 0xa203).is_none());
    vertices[3] = OfficeArtPoint32 {
      x: 30 << 16,
      y: 440 << 16,
    };
    // Cross five axes and finish with a partial quadrant.
    assert_eq!(draw(&vertices, 0xa203).unwrap()[0].commands.len(), 7);
  }

  #[test]
  fn radial_point_arcs_scale_the_rays_and_preserve_direction() {
    let arc = |a, b, clockwise| radial_arc([100, 50], [900, 450], a, b, clockwise).unwrap();
    let top = [500, 0];
    let right = [900, 250];
    assert_eq!(
      arc(top, right, true),
      [500, 250, 400, 200, 90 << 16, -90 << 16]
    );
    assert_eq!(arc(top, right, false)[5], 270 << 16);
    assert_eq!(arc(right, right, false)[5], 360 << 16);
    assert_eq!(arc(right, right, true)[5], -360 << 16);
    let slope = arc([750, 0], [750, 500], true);
    assert!((f64::from(slope[4]) / 65536.0 - 63.43495).abs() < 0.0001);
    assert!(radial_arc([0, 0], [10, 5], [5, 2], [8, 1], true).is_none());
  }

  #[test]
  fn binary_arc_never_strokes_the_sides_of_the_filled_sector() {
    let points = [
      (-10, 5),
      (10, 15),
      (0, 5),
      (10, 10),
      (-10, 5),
      (10, 15),
      (10, 10),
      (0, 15),
      (0, 10),
    ]
    .map(|(x, y)| OfficeArtPoint16 { x, y });
    let paths = shape_paths(19, source(&points, &[]), 40.0, 20.0).unwrap();
    let [sector, arc] = paths.as_slice() else {
      panic!("separate fill and stroke")
    };
    assert!(!sector.stroke && arc.stroke);
    assert_eq!(arc.fill_mode, DrawingPathFillMode::None);
    assert!(matches!(
      sector.commands.as_slice(),
      [
        PathCommand::MoveTo(_),
        PathCommand::CubicTo { .. },
        PathCommand::LineTo(_),
        PathCommand::Close
      ]
    ));
    assert!(matches!(
      arc.commands.as_slice(),
      [PathCommand::MoveTo(_), PathCommand::CubicTo { .. }]
    ));
    assert_ne!(arc.commands[0], sector.commands[0]);
    assert!(shape_paths(19, source(&points[..8], &[]), 40.0, 20.0).is_none());
  }

  #[test]
  fn implicit_paths_and_incomplete_or_unresolved_geometry() {
    let vertices = [OfficeArtPoint16 { x: 0, y: 5 }; 4];
    let mut path = source(&vertices, &[]);
    assert!(paths(path, 5.0, 5.0).is_none());
    path.shape_path = 3;
    assert!(matches!(
      paths(path, 5.0, 5.0).unwrap()[0].commands.as_slice(),
      [
        PathCommand::MoveTo(_),
        PathCommand::CubicTo { .. },
        PathCommand::Close
      ]
    ));
    for segments in [
      &[0x4000, 0x2002, 0x8000][..],
      &[0x4000, 1, 0x8000],
      &[0x4000, 3],
    ] {
      assert!(paths(source(&vertices, segments), 5.0, 5.0).is_none());
    }
    path.vertices = OfficeArtPointsRef::I32(&[OfficeArtPoint32 { x: i32::MIN, y: 0 }; 4]);
    assert!(paths(path, 5.0, 5.0).is_none());
  }
}
