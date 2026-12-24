//! DrawingML preset-shape geometry.
//!
//! The checked-in Rust tables cover all 187 schema values. LibreOffice's
//! `presetShapeDefinitions.xml` is the extraction reference; ECMA-376,
//! MS-OI29500, and Microsoft Office golden output govern reviewed differences.
//! Preset and authored custom geometry deliberately share one guide evaluator
//! and Kurbo lowering path.

use kurbo::{Rect, Shape};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

use crate::common::DrawingPath;
#[cfg(test)]
use crate::common::{DrawingPathFillMode, PathCommand};

use super::{
  drawingml_custom_geometry, drawingml_geometry::bez_path_commands, drawingml_preset_data,
};

/// Both OfficeArt lines and straight connectors can have a single zero extent.
pub(crate) fn office_art_straight_line(kind: u16) -> bool {
  matches!(kind, 20 | 32)
}

/// OfficeArt seals share an inset handle and a path starting at the right tip.
pub(crate) fn office_art_seal(preset: a::ShapeTypeValues) -> bool {
  use a::ShapeTypeValues as Shape;
  matches!(
    preset,
    Shape::Star4 | Shape::Star8 | Shape::Star16 | Shape::Star24 | Shape::Star32
  )
}

/// MS-ODRAW line ends use separate properties for type, width and length.
pub(crate) fn office_art_line_ends(
  ends: [u32; 2],
  widths: [u32; 2],
  lengths: [u32; 2],
) -> Option<Box<a::Outline>> {
  if ends == [0; 2] {
    return None;
  }
  use a::{LineEndLengthValues as Length, LineEndValues as End, LineEndWidthValues as Width};
  let [head, tail] = ends.map(|end| match end {
    1 => Some(End::Triangle),
    2 => Some(End::Stealth),
    3 => Some(End::Diamond),
    4 => Some(End::Oval),
    5 => Some(End::Arrow),
    _ => None,
  });
  let [w1, w2] = widths.map(|v| {
    Some(match v {
      0 => Width::Small,
      2 => Width::Large,
      _ => Width::Medium,
    })
  });
  let [l1, l2] = lengths.map(|v| {
    Some(match v {
      0 => Length::Small,
      2 => Length::Large,
      _ => Length::Medium,
    })
  });
  Some(Box::new(a::Outline {
    head_end: head.map(|kind| a::HeadEnd {
      r#type: Some(kind),
      width: w1,
      length: l1,
    }),
    tail_end: tail.map(|kind| a::TailEnd {
      r#type: Some(kind),
      width: w2,
      length: l2,
    }),
    ..Default::default()
  }))
}

/// Map OfficeArt shape types and 21600-unit handles to the shared preset
/// geometry. Both dimensions must be in the same units.
pub(crate) fn office_art_preset(
  kind: u16,
  width: f64,
  height: f64,
  adjustment: impl Fn(u8) -> Option<i32>,
) -> Option<a::PresetGeometry> {
  use a::ShapeTypeValues as Shape;
  let mut preset = match kind {
    1 | 202 => Shape::Rectangle,
    2 => Shape::RoundRectangle,
    3 => Shape::Ellipse,
    4 => Shape::Diamond,
    5 => Shape::Triangle,
    6 => Shape::RightTriangle,
    7 => Shape::Parallelogram,
    8 => Shape::Trapezoid,
    9 => Shape::Hexagon,
    10 => Shape::Octagon,
    12 => Shape::Star5,
    13 => Shape::RightArrow,
    15 => Shape::HomePlate,
    16 => Shape::Cube,
    20 => Shape::Line,
    22 => Shape::Can,
    32 => Shape::StraightConnector1,
    33 => Shape::BentConnector2,
    34 => Shape::BentConnector3,
    35 => Shape::BentConnector4,
    36 => Shape::BentConnector5,
    37 => Shape::CurvedConnector2,
    38 => Shape::CurvedConnector3,
    39 => Shape::CurvedConnector4,
    40 => Shape::CurvedConnector5,
    41 => Shape::Callout1,
    42 => Shape::Callout2,
    43 => Shape::Callout3,
    44 => Shape::AccentCallout1,
    45 => Shape::AccentCallout2,
    46 => Shape::AccentCallout3,
    47 => Shape::BorderCallout1,
    48 => Shape::BorderCallout2,
    49 => Shape::BorderCallout3,
    50 => Shape::AccentBorderCallout1,
    51 => Shape::AccentBorderCallout2,
    52 => Shape::AccentBorderCallout3,
    55 => Shape::Chevron,
    58 => Shape::Star8,
    59 => Shape::Star16,
    60 => Shape::Star32,
    61 => Shape::WedgeRectangleCallout,
    62 => Shape::WedgeRoundRectangleCallout,
    65 => Shape::FoldedCorner,
    67 => Shape::DownArrow,
    69 => Shape::LeftRightArrow,
    70 => Shape::UpDownArrow,
    79 => Shape::UpArrowCallout,
    84 => Shape::Bevel,
    87 => Shape::LeftBrace,
    88 => Shape::RightBrace,
    91 => Shape::BentArrow,
    92 => Shape::Star24,
    93 => Shape::StripedRightArrow,
    96 => Shape::SmileyFace,
    102 => Shape::CurvedRightArrow,
    103 => Shape::CurvedLeftArrow,
    104 => Shape::CurvedUpArrow,
    105 => Shape::CurvedDownArrow,
    106 => Shape::CloudCallout,
    111 => Shape::FlowChartInputOutput,
    113 => Shape::FlowChartInternalStorage,
    115 => Shape::FlowChartMultidocument,
    116 => Shape::FlowChartTerminator,
    125 => Shape::FlowChartCollate,
    132 => Shape::FlowChartMagneticDisk,
    183 => Shape::Sun,
    184 => Shape::Moon,
    187 => Shape::Star4,
    _ => return None,
  };
  if !office_art_straight_line(kind) && (width <= 0.0 || height <= 0.0) {
    return None;
  }
  let mut guides = Vec::new();
  let mut set = |index, value| {
    if let Some(guide) = drawingml_preset_data::normalized_adjustment(preset, index, value) {
      guides.push(guide);
    }
  };
  // OfficeArt handles use a 21600-unit drawing square. The slanted sides
  // and arrowhead measure along the full width, while preset guides use
  // the shorter side. A zero handle is distinct from the default.
  let ratio = |index| adjustment(index).map(|v| f64::from(v) / 21_600.0);
  let horizontal = || width / width.min(height);
  match preset {
    Shape::HomePlate | Shape::Chevron => {
      // OfficeArt stores the shoulder's x coordinate. DrawingML takes
      // the distance from that shoulder to the right tip.
      set(1, (1. - ratio(1).unwrap_or(0.75)) * horizontal());
    }
    Shape::FoldedCorner => {
      // The OfficeArt handle is the start of the fold on the bottom edge.
      set(1, 1. - ratio(1).unwrap_or(0.875));
    }
    Shape::UpArrowCallout => {
      // OfficeArt stores the box top, head left, shoulder and shaft left.
      // DrawingML uses shaft width, half the head span, head height and
      // box height. Only the last guide is relative to the full height.
      let shaft = ratio(4).unwrap_or(0.375);
      let head = ratio(2).unwrap_or(0.25);
      set(1, (1. - 2. * shaft) * horizontal());
      set(2, (0.5 - head) * horizontal());
      set(3, ratio(3).unwrap_or(1. / 6.) * height / width.min(height));
      set(4, 1. - ratio(1).unwrap_or(1. / 3.));
    }
    Shape::WedgeRectangleCallout | Shape::WedgeRoundRectangleCallout | Shape::CloudCallout => {
      // OfficeArt measures the pointer from the upper-left corner.
      // The corresponding preset measures it from the rectangle center.
      for index in 1..=2 {
        if let Some(value) = ratio(index) {
          set(usize::from(index), value - 0.5);
        }
      }
    }
    // MS-ODRAW line callouts store (x,y) from the tip toward the text.
    // DrawingML starts at the text and names the y coordinate first.
    // Reverse the scalar list, including omitted legacy defaults.
    _ if (41..=52).contains(&kind) => {
      let defaults: &[i32] = match (kind - 41) % 3 {
        0 => &[-8300, 24500, -1800, 4000],
        1 => &[-10000, 24500, -3600, 4000, -1800, 4000],
        _ => &[23400, 24500, 25200, 21600, 25200, 4000, 23400, 4000],
      };
      for (i, &default) in defaults.iter().enumerate() {
        let value = adjustment((i + 1) as u8).unwrap_or(default);
        set(defaults.len() - i, f64::from(value) / 21_600.0);
      }
    }
    Shape::BentConnector3
    | Shape::BentConnector4
    | Shape::BentConnector5
    | Shape::CurvedConnector3
    | Shape::CurvedConnector4
    | Shape::CurvedConnector5 => {
      // A connector may retain unused adjustments after a change of
      // routing. Only the named handles of the current preset apply.
      for index in 1..=3 {
        if let Some(value) = ratio(index) {
          set(usize::from(index), value);
        }
      }
    }
    Shape::RoundRectangle | Shape::Triangle | Shape::Octagon | Shape::Bevel | Shape::Cube => {
      if let Some(value) = ratio(1) {
        set(1, value);
      }
    }
    Shape::SmileyFace => {
      // OfficeArt stores the mouth handle's absolute ordinate. DrawingML
      // measures from the flat mouth and clamps the result in its guides.
      if let Some(y) = adjustment(1) {
        set(1, (f64::from(y) - 16_515.) / 21_600.);
      }
    }
    // Word emits a rectangle primitive when the sides have no slant.
    // This also avoids the parallelogram's undefined h * hc / x2 guide.
    Shape::Parallelogram | Shape::Trapezoid if ratio(1) == Some(0.0) => {
      preset = Shape::Rectangle;
    }
    Shape::Parallelogram | Shape::Trapezoid | Shape::Hexagon => {
      set(1, ratio(1).unwrap_or(0.25) * horizontal());
    }
    shape if office_art_seal(shape) => {
      // The OfficeArt seal handle measures an inset from the outside.
      // DrawingML uses the remaining inner radius. An explicit zero makes
      // all vertices equidistant and still yields distinct extrusion walls.
      // Eight points use a 38.25% inner radius when the handle is absent.
      let inset = ratio(1).or((preset == Shape::Star8).then_some(2538.0 / 21_600.0));
      if let Some(inset) = inset {
        set(1, 0.5 - inset);
      }
    }
    Shape::Can => {
      // OfficeArt stores the top ellipse's radius relative to height.
      set(
        1,
        2.0 * ratio(1).unwrap_or(0.125) * height / width.min(height),
      );
    }
    Shape::LeftBrace | Shape::RightBrace => {
      // The OfficeArt radius and waist are both fractions of height.
      // DrawingML measures the radius on the shorter side.
      set(1, ratio(1).unwrap_or(1. / 12.) * height / width.min(height));
      set(2, ratio(2).unwrap_or(0.5));
    }
    Shape::LeftRightArrow | Shape::UpDownArrow => {
      // OfficeArt locates the upper-left shoulder. DrawingML wants the
      // shaft fraction and the tip length in units of the shorter side.
      let (along, across, length) = if preset == Shape::LeftRightArrow {
        (1, 2, width)
      } else {
        (2, 1, height)
      };
      set(1, 1. - 2. * ratio(across).unwrap_or(0.25));
      set(2, ratio(along).unwrap_or(0.2) * length / width.min(height));
    }
    Shape::RightArrow | Shape::StripedRightArrow | Shape::DownArrow => {
      // The source point is the upper corner of the shaft. The preset
      // takes shaft thickness and arrowhead length in the opposite order.
      if let Some(y) = ratio(2) {
        set(1, 1.0 - 2.0 * y);
      }
      let length = if preset == Shape::DownArrow {
        height
      } else {
        width
      };
      set(
        2,
        (1.0 - ratio(1).unwrap_or(0.75)) * length / width.min(height),
      );
    }
    Shape::CurvedRightArrow
    | Shape::CurvedLeftArrow
    | Shape::CurvedUpArrow
    | Shape::CurvedDownArrow => {
      // The two transverse handles locate the head and inner arc in the
      // OfficeArt square. The shared preset takes shaft thickness, head
      // width and head length, all relative to the shorter side.
      let head = ratio(1).unwrap_or(0.6);
      let arc = ratio(2).unwrap_or(0.9);
      let (along, across) = if matches!(preset, Shape::CurvedUpArrow | Shape::CurvedDownArrow) {
        (height, width)
      } else {
        (width, height)
      };
      let short = width.min(height);
      set(1, (2.0 * arc - 1.0 - head) * across / short);
      set(2, (1.0 - head) * across / short);
      let length = if matches!(preset, Shape::CurvedLeftArrow | Shape::CurvedUpArrow) {
        ratio(3).unwrap_or(1.0 / 3.0)
      } else {
        1.0 - ratio(3).unwrap_or(2.0 / 3.0)
      };
      set(3, length * along / short);
    }
    _ => {}
  }
  Some(a::PresetGeometry {
    preset,
    adjust_value_list: (!guides.is_empty()).then_some(a::AdjustValueList {
      shape_guide: guides,
    }),
    ..Default::default()
  })
}

pub(crate) fn paths(
  preset: Option<&a::PresetGeometry>,
  left: f32,
  top: f32,
  width: f32,
  height: f32,
) -> Option<Vec<DrawingPath>> {
  let Some(preset) = preset else {
    return Some(vec![rectangle_path(left, top, width, height)]);
  };
  let geometry = drawingml_preset_data::geometry(preset);
  drawingml_custom_geometry::paths(&geometry, left, top, width, height)
}

pub(crate) fn text_rectangle(
  preset: &a::PresetGeometry,
  width_emu: f64,
  height_emu: f64,
) -> Option<Rect> {
  drawingml_custom_geometry::text_rectangle(
    &drawingml_preset_data::text_geometry(preset),
    width_emu,
    height_emu,
  )
}

pub(crate) fn paths_with_quarter_turn_arcs(
  preset: &a::PresetGeometry,
  left: f32,
  top: f32,
  width: f32,
  height: f32,
) -> Option<Vec<DrawingPath>> {
  let geometry = drawingml_preset_data::geometry(preset);
  drawingml_custom_geometry::paths_with_quarter_turn_arcs(&geometry, left, top, width, height)
}

/// Compatibility adapter for hosts that have not migrated to per-path paint.
///
/// A missing preset is the DrawingML rectangle default. Invalid preset data
/// returns no commands rather than silently substituting a rectangle.
#[cfg(test)]
fn path_commands(
  preset: Option<&a::PresetGeometry>,
  left: f32,
  top: f32,
  width: f32,
  height: f32,
) -> Vec<PathCommand> {
  paths(preset, left, top, width, height)
    .unwrap_or_default()
    .into_iter()
    .filter(|path| path.fill_mode != DrawingPathFillMode::None)
    .flat_map(|path| path.commands)
    .collect()
}

fn rectangle_path(left: f32, top: f32, width: f32, height: f32) -> DrawingPath {
  DrawingPath {
    commands: bez_path_commands(
      Rect::new(
        f64::from(left),
        f64::from(top),
        f64::from(left + width),
        f64::from(top + height),
      )
      .to_path(0.1),
    ),
    ..DrawingPath::default()
  }
}

#[cfg(test)]
mod tests {
  use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

  use super::{path_commands, paths, text_rectangle};
  use crate::common::{DrawingPathFillMode, PathCommand};

  fn preset(value: &str) -> a::PresetGeometry {
    a::PresetGeometry {
      preset: value.parse().unwrap(),
      ..Default::default()
    }
  }

  #[test]
  fn office_art_arrow_shoulders_measure_in_the_full_width() {
    use a::ShapeTypeValues as Shape;
    for (kind, preset) in [(15, Shape::HomePlate), (55, Shape::Chevron)] {
      for (width, handle, value) in [
        (48., None, 25000),
        (120., None, 50000),
        (120., Some(18900), 25000),
      ] {
        let shape = super::office_art_preset(kind, width, 60., |_| handle).unwrap();
        assert_eq!(shape.preset, preset);
        let guides = shape.adjust_value_list.unwrap().shape_guide;
        assert_eq!(guides[0].formula, format!("val {value}"));
      }
    }
  }

  #[test]
  fn office_art_smile_handle_is_relative_to_the_flat_mouth() {
    for (y, value) in [(15_510, -4653), (16_515, 0), (17_520, 4653)] {
      let shape = super::office_art_preset(96, 106., 64., |_| Some(y)).unwrap();
      assert_eq!(shape.preset, a::ShapeTypeValues::SmileyFace);
      let guides = shape.adjust_value_list.unwrap().shape_guide;
      assert_eq!(guides[0].formula, format!("val {value}"));
    }
  }

  #[test]
  fn office_art_connectors_keep_flat_anchors_and_signed_route_handles() {
    use a::ShapeTypeValues as Shape;

    for (width, height) in [(0.0, 22.6), (57.15, 0.0)] {
      let line = super::office_art_preset(32, width, height, |_| None).unwrap();
      assert_eq!(line.preset, Shape::StraightConnector1);
      assert!(super::office_art_preset(1, width, height, |_| None).is_none());
    }
    let connector = |kind| {
      super::office_art_preset(kind, 28.65, 12.85, |n| {
        Some([7934, -226420, -95802][usize::from(n - 1)])
      })
      .unwrap()
    };
    let bent = connector(34);
    let path = paths(Some(&bent), 0.0, 0.0, 28.65, 12.85).unwrap();
    assert_eq!(path[0].fill_mode, DrawingPathFillMode::None);
    assert!(matches!(path[0].commands[1], PathCommand::LineTo(p) if (p.x.0 - 10.52).abs() < 0.01));
    assert_eq!(bent.adjust_value_list.unwrap().shape_guide.len(), 1);
    let curved = connector(40);
    let guides = curved.adjust_value_list.unwrap().shape_guide;
    assert_eq!(guides.len(), 3);
    assert_eq!(guides[1].formula, "val -1048241");
  }

  #[test]
  fn double_arrow_shoulders_follow_the_office_art_axes() {
    for (kind, w, h, handles) in [(69, 80., 20., [1620, 8100]), (70, 20., 80., [8100, 1620])] {
      let guides = |explicit: bool| {
        let shape = super::office_art_preset(kind, w, h, |index| {
          explicit.then(|| handles[usize::from(index) - 1])
        })
        .unwrap();
        shape
          .adjust_value_list
          .unwrap()
          .shape_guide
          .into_iter()
          .map(|guide| guide.formula)
          .collect::<Vec<_>>()
      };
      assert_eq!(guides(false), ["val 50000", "val 80000"]);
      assert_eq!(guides(true), ["val 25000", "val 30000"]);
    }
  }

  #[test]
  fn office_art_callout_leaders_run_from_the_box_to_the_tip() {
    for kind in 41..=52 {
      let count = usize::from((kind - 41) % 3) + 2;
      let preset = super::office_art_preset(kind, 72.0, 22.0, |index| match index {
        1 => Some(40_125),
        2 => Some(27_491),
        _ => None,
      })
      .unwrap();
      let paths = paths(Some(&preset), 0.0, 0.0, 72.0, 22.0).unwrap();
      let leader = paths.last().unwrap();
      assert_eq!(leader.fill_mode, DrawingPathFillMode::None);
      assert_eq!(leader.commands.len(), count);
      assert!(matches!(leader.commands[count - 1], PathCommand::LineTo(p)
        if (p.x.0 - 133.75).abs() < 0.01 && (p.y.0 - 28.0).abs() < 0.01));
    }
  }

  #[test]
  fn office_art_seal_converts_inset_to_inner_radius() {
    for kind in [187, 58, 59, 92, 60] {
      let make = |value| super::office_art_preset(kind, 60.0, 40.0, |_| value).unwrap();
      let formula = |value| {
        make(Some(value)).adjust_value_list.unwrap().shape_guide[0]
          .formula
          .to_string()
      };
      assert_eq!(formula(0), "val 50000");
      assert_eq!(formula(5400), "val 25000");
      if kind == 58 {
        assert_eq!(make(None), make(Some(2538)));
      } else {
        assert!(make(None).adjust_value_list.is_none());
      }
    }
  }

  #[test]
  fn office_art_callout_converts_shaft_head_and_box_in_local_axes() {
    let handles = [4897, 0, 4125, 1996];
    let callout = super::office_art_preset(79, 262.75, 229.25, |index| {
      Some(handles[usize::from(index - 1)])
    })
    .unwrap();
    let guides = callout.adjust_value_list.unwrap().shape_guide;
    assert_eq!(
      guides
        .iter()
        .map(|g| g.formula.as_str())
        .collect::<Vec<_>>(),
      ["val 93431", "val 57306", "val 19097", "val 77329"]
    );
    let fold = super::office_art_preset(65, 80., 110., |_| None).unwrap();
    assert_eq!(
      fold.adjust_value_list.unwrap().shape_guide[0].formula,
      "val 12500"
    );
  }

  #[test]
  fn office_art_braces_keep_vertical_handles_on_tall_anchors() {
    for kind in [87, 88] {
      let brace = super::office_art_preset(kind, 6., 36., |_| None).unwrap();
      let guides = brace.adjust_value_list.unwrap().shape_guide;
      assert_eq!(guides[0].formula, "val 50000");
      assert_eq!(guides[1].formula, "val 50000");
      let brace = super::office_art_preset(kind, 6., 36., |index| {
        Some(if index == 1 { 900 } else { 5400 })
      })
      .unwrap();
      let guides = brace.adjust_value_list.unwrap().shape_guide;
      assert_eq!(guides[0].formula, "val 25000");
      assert_eq!(guides[1].formula, "val 25000");
    }
  }

  #[test]
  fn office_art_curved_arrow_keeps_head_and_fold_on_non_square_anchors() {
    for (width, height) in [(24.0, 45.875), (48.0, 24.0)] {
      // Transposing the frame preserves all three guides. The handles
      // toward the top and left measure from the opposite end.
      let guides = |kind, w, h, end| {
        super::office_art_preset(kind, w, h, |n| {
          Some([12470, 19211, end][usize::from(n - 1)])
        })
        .unwrap()
        .adjust_value_list
        .unwrap()
      };
      let right = guides(102, width, height, 16200);
      assert_eq!(guides(103, width, height, 5400), right);
      assert_eq!(guides(104, height, width, 5400), right);
      assert_eq!(guides(105, height, width, 16200), right);
      let default = super::office_art_preset(102, width, height, |_| None).unwrap();
      let authored = super::office_art_preset(102, width, height, |n| {
        Some([12960, 19440, 14400][usize::from(n - 1)])
      })
      .unwrap();
      assert_eq!(default, authored);
      let (w, h) = (width as f32, height as f32);
      let paths = super::paths_with_quarter_turn_arcs(&default, 0.0, 0.0, w, h).unwrap();
      assert_eq!(paths.len(), 3);
      assert_eq!(paths[1].fill_mode, DrawingPathFillMode::DarkenLess);
      assert_eq!(paths[2].fill_mode, DrawingPathFillMode::None);
      assert!(paths[0].commands.iter().any(|command| {
        matches!(command, PathCommand::LineTo(p)
          if (p.x.0 - w).abs() < 0.001 && (p.y.0 - 0.8 * h).abs() < 0.001)
      }));
    }
  }

  #[test]
  fn word_shape_arcs_match_native_adjusted_ellipses() {
    // Word fixed-format PDF controls: three moon adjustments, both aspect
    // ratios, 45-degree rotation, no glow or wrapping. Coordinates retain
    // native two-decimal serialization; the tolerance only accounts for it.
    let cases = [
      (
        25000,
        90.0,
        45.0,
        &[
          [(236.51, 199.78), (215.14, 164.17), (223.93, 155.38)],
          [(232.72, 146.59), (268.33, 167.96), (303.48, 203.11)],
          [(265.77, 170.53), (236.39, 159.54), (237.85, 178.58)],
          [(238.76, 190.36), (251.51, 211.61), (271.66, 234.93)],
        ][..],
      ),
      (
        25000,
        45.0,
        90.0,
        &[
          [(199.77, 239.86), (199.77, 211.36), (217.34, 193.79)],
          [(234.91, 176.22), (263.41, 176.22), (280.98, 193.79)],
          [(258.28, 181.34), (229.79, 189.65), (217.34, 212.35)],
          [(209.64, 226.39), (209.64, 243.39), (217.34, 257.43)],
        ][..],
      ),
      (
        50000,
        90.0,
        45.0,
        &[
          [(236.51, 199.78), (215.14, 164.17), (223.93, 155.38)],
          [(232.72, 146.59), (268.33, 167.96), (303.48, 203.11)],
          [(261.74, 174.55), (242.15, 179.90), (259.73, 215.04)],
          [(262.74, 221.07), (266.76, 227.77), (271.66, 234.93)],
        ][..],
      ),
      (
        50000,
        45.0,
        90.0,
        &[
          [(199.77, 239.86), (199.77, 211.36), (217.34, 193.79)],
          [(234.91, 176.22), (263.41, 176.22), (280.98, 193.79)],
          [(250.23, 189.40), (221.73, 210.77), (217.34, 241.52)],
          [(216.59, 246.80), (216.59, 252.15), (217.34, 257.43)],
        ][..],
      ),
      (
        75000,
        90.0,
        45.0,
        &[
          [(236.51, 199.78), (215.14, 164.17), (223.93, 155.38)],
          [(232.72, 146.59), (268.33, 167.96), (303.48, 203.11)],
          [(272.32, 191.84), (260.39, 203.77), (271.66, 234.93)],
        ][..],
      ),
      (
        75000,
        45.0,
        90.0,
        &[
          [(199.77, 239.86), (199.77, 211.36), (217.34, 193.79)],
          [(234.91, 176.22), (263.41, 176.22), (280.98, 193.79)],
          [(250.49, 203.07), (226.62, 226.94), (217.34, 257.43)],
        ][..],
      ),
    ];
    for (adjustment, width, height, expected) in cases {
      let mut shape = preset("moon");
      shape.adjust_value_list = Some(a::AdjustValueList {
        shape_guide: vec![a::ShapeGuide {
          name: "adj".into(),
          formula: format!("val {adjustment}"),
        }],
      });
      let paths = super::paths_with_quarter_turn_arcs(&shape, 0.0, 0.0, width, height)
        .expect("valid moon geometry");
      let center = kurbo::Vec2::new(f64::from(width) / 2.0, f64::from(height) / 2.0);
      let transform = kurbo::Affine::translate((210.75, 164.7))
        * kurbo::Affine::translate(center)
        * kurbo::Affine::rotate(std::f64::consts::FRAC_PI_4)
        * kurbo::Affine::translate(-center);
      let curves: Vec<_> = paths
        .iter()
        .flat_map(|path| &path.commands)
        .filter_map(|command| {
          if let PathCommand::CubicTo {
            control1,
            control2,
            end,
          } = command
          {
            Some(
              [control1, control2, end]
                .map(|p| transform * kurbo::Point::new(f64::from(p.x.0), f64::from(p.y.0))),
            )
          } else {
            None
          }
        })
        .collect();
      assert_eq!(
        curves.len(),
        expected.len(),
        "{adjustment}/{width}/{height}"
      );
      for (actual, expected) in curves.iter().zip(expected) {
        for (actual, &(x, y)) in actual.iter().zip(expected) {
          assert!(
            (actual.x - x).abs() <= 0.006 && (actual.y - y).abs() <= 0.006,
            "{adjustment}/{width}/{height}: {actual:?} != ({x}, {y})"
          );
        }
      }
    }
  }

  #[test]
  fn preset_text_rectangle_preserves_adjustments_and_rectangle_default() {
    assert_eq!(
      text_rectangle(&preset("rect"), 200.0, 300.0),
      Some(kurbo::Rect::new(0.0, 0.0, 200.0, 300.0))
    );
    let mut arrow = preset("downArrow");
    assert_eq!(
      text_rectangle(&arrow, 200.0, 300.0),
      Some(kurbo::Rect::new(50.0, 0.0, 150.0, 250.0))
    );
    arrow.adjust_value_list = Some(a::AdjustValueList {
      shape_guide: vec![a::ShapeGuide {
        name: "adj1".into(),
        formula: "val 100000".into(),
      }],
    });
    assert_eq!(
      text_rectangle(&arrow, 200.0, 300.0),
      Some(kurbo::Rect::new(0.0, 0.0, 200.0, 200.0))
    );
    assert!(text_rectangle(&arrow, 0.0, 300.0).is_none());
  }

  #[test]
  fn lowers_source_backed_multi_path_preset_with_independent_paint() {
    let paths = paths(Some(&preset("cube")), 10.0, 20.0, 100.0, 200.0).unwrap();
    assert!(paths.len() > 1);
    assert!(paths.iter().any(|path| !path.stroke));
    assert!(
      paths
        .iter()
        .any(|path| path.fill_mode != DrawingPathFillMode::Normal)
    );
    assert!(
      paths
        .iter()
        .all(|path| !path.commands.is_empty() && path.commands[0].is_move_to())
    );
  }

  #[test]
  fn applies_authored_adjustment_over_definition_default() {
    let mut preset = preset("triangle");
    preset.adjust_value_list = Some(a::AdjustValueList {
      shape_guide: vec![a::ShapeGuide {
        name: "adj".into(),
        formula: "val 0".into(),
      }],
    });
    let commands = path_commands(Some(&preset), 0.0, 0.0, 100.0, 100.0);
    assert_eq!(
      commands.get(1),
      Some(&PathCommand::LineTo(crate::common::Point {
        x: crate::common::Pt(0.0),
        y: crate::common::Pt(0.0),
      }))
    );
  }

  #[test]
  fn zero_axis_connectors_preserve_their_stroked_paths() {
    for name in [
      "line",
      "straightConnector1",
      "bentConnector2",
      "bentConnector3",
      "curvedConnector2",
      "curvedConnector3",
    ] {
      for (width, height) in [(510.0, 0.0), (0.0, 510.0), (510.0, 1.0), (1.0, 510.0)] {
        let paths = paths(Some(&preset(name)), 96.0, 252.0, width, height)
          .expect("a zero shape axis does not erase a connector");
        assert!(
          paths
            .iter()
            .any(|path| path.stroke && path.commands.len() >= 2),
          "{name}: {width}x{height}"
        );
        let last = paths.last().unwrap().commands.last().unwrap();
        let expected = crate::common::Point {
          x: crate::common::Pt(96.0 + width),
          y: crate::common::Pt(252.0 + height),
        };
        let endpoint = match last {
          PathCommand::LineTo(end) | PathCommand::CubicTo { end, .. } => *end,
          _ => panic!("unexpected connector endpoint {last:?}"),
        };
        assert_eq!(endpoint, expected, "{name}: {width}x{height}");
      }
    }
  }

  #[test]
  fn zero_radius_preset_arc_keeps_the_surrounding_shape_path() {
    let mut preset = preset("snipRoundRect");
    preset.adjust_value_list = Some(a::AdjustValueList {
      shape_guide: vec![
        a::ShapeGuide {
          name: "adj1".into(),
          formula: "val 0".into(),
        },
        a::ShapeGuide {
          name: "adj2".into(),
          formula: "val 50000".into(),
        },
      ],
    });

    let paths = paths(Some(&preset), 0.0, 0.0, 100.0, 20.0)
      .expect("a legal zero-radius corner must not discard the preset shape");
    assert_eq!(paths.len(), 1);
    assert!(
      paths[0]
        .commands
        .iter()
        .any(|command| matches!(command, PathCommand::Close))
    );
  }

  trait PathCommandExt {
    fn is_move_to(&self) -> bool;
  }

  impl PathCommandExt for PathCommand {
    fn is_move_to(&self) -> bool {
      matches!(self, Self::MoveTo(_))
    }
  }
}
