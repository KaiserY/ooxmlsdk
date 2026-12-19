use super::paint::PolylineItem;
use ooxmlsdk_layout::common;

pub(super) use common::StrokeMarkerGeometry;

pub(super) fn stroke_marker_geometries(
  polyline: &PolylineItem<'_>,
  stroke: &common::Stroke<'static>,
) -> [Option<StrokeMarkerGeometry>; 2] {
  common::stroke_marker_geometries(polyline.commands, polyline.points, polyline.closed, stroke)
}

pub(super) fn shortened_straight_polyline_points(
  polyline: &PolylineItem<'_>,
) -> Option<((f32, f32), (f32, f32))> {
  let (a, b) = common::shortened_straight_shaft(
    polyline.commands,
    polyline.points,
    polyline.closed,
    polyline.stroke?,
  )?;
  Some(((a.x.0, a.y.0), (b.x.0, b.y.0)))
}

#[cfg(test)]
mod tests {
  use super::*;
  use ooxmlsdk_layout::common::{Color, Fill, Point, Pt, Stroke, StrokeEnd, StrokeEndKind};

  fn geometry(kind: StrokeEndKind, line_width: f32) -> Option<StrokeMarkerGeometry> {
    let points = [
      Point {
        x: Pt(10.0),
        y: Pt(50.0),
      },
      Point {
        x: Pt(90.0),
        y: Pt(50.0),
      },
    ];
    let stroke = Stroke {
      width: Pt(line_width),
      color: Color {
        r: 10,
        g: 20,
        b: 30,
        a: 255,
      },
      head_end: Some(StrokeEnd {
        kind,
        width: common::StrokeEndSize::Medium,
        length: common::StrokeEndSize::Medium,
      }),
      ..Stroke::default()
    };
    let polyline = PolylineItem {
      x_pt: 10.0,
      y_pt: 50.0,
      width_pt: 80.0,
      height_pt: 0.0,
      points: &points,
      commands: &[],
      closed: false,
      fill: &Fill::None,
      stroke: Some(&stroke),
      separate_fill_and_stroke: false,
    };
    stroke_marker_geometries(&polyline, &stroke)[0].clone()
  }

  #[test]
  fn curved_open_arrow_keeps_two_solid_arms_on_a_thin_dashed_shaft() {
    let start = Point {
      x: Pt(0.0),
      y: Pt(0.0),
    };
    let end = Point {
      x: Pt(50.0),
      y: Pt(20.0),
    };
    let commands = [
      common::PathCommand::MoveTo(start),
      common::PathCommand::CubicTo {
        control1: start,
        control2: Point {
          x: Pt(50.0),
          y: Pt(10.0),
        },
        end,
      },
    ];
    let stroke = Stroke {
      width: Pt(1.0),
      dash: Some(vec![Pt(4.0), Pt(3.0)]),
      tail_end: Some(StrokeEnd {
        kind: StrokeEndKind::Arrow,
        width: common::StrokeEndSize::Large,
        length: common::StrokeEndSize::Large,
      }),
      ..Stroke::default()
    };
    let [
      None,
      Some(StrokeMarkerGeometry::StrokedOpen { points, width, .. }),
    ] = common::stroke_marker_geometries(&commands, &[], false, &stroke)
    else {
      panic!("expected an open cap")
    };
    assert_eq!(width, Pt(1.0));
    assert_eq!(points[1].x, end.x);
    assert_eq!((points[0].x.0 - points[2].x.0).abs(), 10.0);
    assert!(points[0].y.0 < points[1].y.0 && points[1].y.0 < end.y.0);
  }

  #[test]
  fn every_drawingml_marker_kind_has_a_distinct_complete_geometry() {
    let filled_point_counts = [
      (StrokeEndKind::Triangle, 3),
      (StrokeEndKind::Stealth, 4),
      (StrokeEndKind::Diamond, 4),
      (StrokeEndKind::Oval, 12),
      (StrokeEndKind::Arrow, 9),
    ];
    for (kind, count) in filled_point_counts {
      let Some(StrokeMarkerGeometry::Filled { points }) = geometry(kind, 0.75) else {
        panic!("{kind:?} must have filled marker geometry at the fixed minimum");
      };
      assert_eq!(points.len(), count, "{kind:?}");
      assert!(
        points
          .iter()
          .flat_map(|p| [p.x.0, p.y.0])
          .all(f32::is_finite)
      );
    }
    assert!(geometry(StrokeEndKind::None, 0.75).is_none());

    let Some(StrokeMarkerGeometry::StrokedOpen { points, width, .. }) =
      geometry(StrokeEndKind::Arrow, 2.0)
    else {
      panic!("authored-width open arrows must remain stroked centerlines");
    };
    assert_eq!(width, Pt(2.0));
    assert!(
      points
        .into_iter()
        .flat_map(|p| [p.x.0, p.y.0])
        .all(f32::is_finite)
    );
  }
}
