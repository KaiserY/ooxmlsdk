//! Preserve integer textpath controls before preset normalization.

use super::{
  VmlFormulaValue, VmlPathGeometryOptions, VmlPathToken, vml_formula_integer,
  vml_geometry_environment, vml_path_tokens,
};
use crate::common::text_warp_projection::{VmlPathSource, vml_arc_cubics};

#[derive(Clone, Debug)]
pub(crate) enum Source {
  Single(VmlPathSource),
  Envelope {
    paths: [VmlPathSource; 2],
    adjustable_arch: bool,
  },
  Bands(Box<[[VmlPathSource; 2]; 3]>),
  Rows(Rows),
}

#[derive(Clone, Debug)]
pub(crate) struct Rows {
  pub paths: Vec<VmlPathSource>,
  pub lines: Vec<(usize, f32)>,
  pub best_fit: bool,
  pub alignment: u32,
}

impl Rows {
  pub(super) fn plain(text: &str, best_fit: bool, alignment: u32) -> Self {
    // Without Stretch, TextPlain uses its two edges as independent
    // baselines. A single row occupies only the upper edge.
    Self::new(text, [0, 21600].map(Self::horizontal), best_fit, alignment)
  }

  fn horizontal(y: i32) -> Vec<[i32; 2]> {
    vec![[0, y], [7200, y], [14400, y], [21600, y]]
  }

  // MS-ODRAW sptTextButtonCurve. Word's t147 shapetype specifies opposite
  // sweeps from the polar adjustment, with a diameter between the arcs.
  pub(super) fn button(
    text: &str,
    adjustment: Option<i32>,
    best_fit: bool,
    alignment: u32,
  ) -> Option<Self> {
    const HALF: i32 = 180 << 16;
    let angle = adjustment.unwrap_or(HALF).clamp(-HALF, HALF);
    let sweep = (2 * angle - HALF).rem_euclid(2 * HALF) - 2 * HALF;
    let arc = |start, sweep| vml_arc_cubics([10800, 10800, 10800, 10800, start, sweep]);
    let paths = [
      arc(-angle, sweep)?,
      Self::horizontal(10800),
      arc(angle, -sweep)?,
    ];
    Some(Self::new(text, paths, best_fit, alignment))
  }

  fn new<const N: usize>(
    text: &str,
    paths: [Vec<[i32; 2]>; N],
    best_fit: bool,
    alignment: u32,
  ) -> Self {
    let paths = paths
      .into_iter()
      .map(|points| VmlPathSource {
        points,
        origin: [0; 2],
        size: [21600; 2],
      })
      .collect();
    // Word assigns spare rows to the earlier paths. Blank lines still
    // consume their slot, including the common empty diameter.
    let mut text = text.split('\n');
    let count = text.clone().count();
    let mut lines = Vec::new();
    for index in 0..N {
      let rows = count / N + usize::from(index < count % N);
      for row in 0..rows {
        if text.next().is_some_and(|line| !line.is_empty()) {
          lines.push((index, row as f32 - (rows - 1) as f32 * 0.5));
        }
      }
    }
    Self {
      paths,
      lines,
      best_fit,
      alignment,
    }
  }
}

pub(super) fn source(path: &str, options: &VmlPathGeometryOptions<'_>) -> Option<Source> {
  let environment = vml_geometry_environment(options)?;
  // Limo stretches literals and guides by different rules. Its existing
  // geometry adapter remains the owner until integer textpath stretching is
  // established independently.
  if environment.limo.is_some() {
    return None;
  }
  let tokens = vml_path_tokens(path)?;
  let resolve = |value: VmlFormulaValue| match value {
    VmlFormulaValue::Number(value) => vml_formula_integer(value),
    VmlFormulaValue::Adjustment(index) => *environment.adjustments.get(index)?,
    VmlFormulaValue::Formula(index) => *environment.formula_values.get(index)?,
  };
  let mut index = 0;
  let mut points: Vec<[i32; 2]> = Vec::new();
  let mut edges = Vec::new();
  let mut has_guides = false;
  let mut straight = false;
  let mut adjustable_arch = false;
  while index < tokens.len() {
    let VmlPathToken::Command(command) = tokens[index] else {
      return None;
    };
    index += 1;
    let start = index;
    while index < tokens.len() && matches!(tokens[index], VmlPathToken::Value(_)) {
      index += 1;
    }
    let mut values = tokens[start..index]
      .iter()
      .map(|token| match token {
        VmlPathToken::Value(value) => resolve(*value),
        VmlPathToken::Command(_) => None,
      })
      .collect::<Option<Vec<_>>>()?;
    if matches!(command, "m" | "al") && !points.is_empty() {
      if edges.len() >= 5 {
        return None;
      }
      adjustable_arch = has_guides && !straight && points.len() == 4;
      edges.push(std::mem::take(&mut points));
    }
    has_guides |= tokens[start..index].iter().any(|value| {
      matches!(
        value,
        VmlPathToken::Value(VmlFormulaValue::Formula(_) | VmlFormulaValue::Adjustment(_))
      )
    });
    match command {
      "m" if values.len() <= 2 => {
        super::pad_vml_path_parameters(&mut values, 2, 2);
        points.push([values[0], values[1]]);
      }
      "l" | "r" if points.len() == 1 && values.len() <= 2 => {
        // An envelope may pair a curve with a straight edge. Preserve
        // polyline corners on the segmented path route. Only elevate a
        // line whose constant-speed controls are exact in integer space.
        super::pad_vml_path_parameters(&mut values, 2, 2);
        let [x, y] = points[0];
        let (dx, dy) = if command == "r" {
          (values[0], values[1])
        } else {
          (values[0].checked_sub(x)?, values[1].checked_sub(y)?)
        };
        if dx % 3 != 0 || dy % 3 != 0 {
          return None;
        }
        for i in 1..=3 {
          points.push([x.checked_add(dx / 3 * i)?, y.checked_add(dy / 3 * i)?]);
        }
        straight = true;
      }
      "qx" | "qy" if !points.is_empty() => {
        super::pad_vml_path_parameters(&mut values, 2, 2);
        let mut horizontal = command == "qx";
        for &end in values.as_chunks::<2>().0 {
          let start = *points.last()?;
          // OfficeArt stores integer control points before scaling each
          // axis. Rounding after projection changes the lookup endpoint.
          let controls = super::vml_quadrant_controls(
            (f64::from(start[0]), f64::from(start[1])),
            (f64::from(end[0]), f64::from(end[1])),
            horizontal,
          );
          points.extend(controls.map(|(x, y)| [x.round() as i32, y.round() as i32]));
          points.push(end);
          horizontal = !horizontal;
        }
      }
      "c" if !points.is_empty() && !values.is_empty() && values.len().is_multiple_of(6) => {
        points.extend(values.as_chunks::<2>().0.iter().copied());
      }
      "al" | "ae" if !values.is_empty() && values.len().is_multiple_of(6) => {
        for &arc in values.as_chunks::<6>().0 {
          let curve = vml_arc_cubics(arc)?;
          if points.is_empty() {
            points.extend(curve);
          } else if command == "ae" && points.last() == curve.first() {
            points.extend(curve.into_iter().skip(1));
          } else {
            // A disconnected subpath or connecting line requires another
            // sampler segment type. Keep the existing envelope route.
            return None;
          }
        }
      }
      "e" if values.is_empty() && index == tokens.len() => break,
      "nf" | "ns" if values.is_empty() => {}
      _ => return None,
    }
  }
  let path = |points: Vec<[i32; 2]>| {
    (points.len() >= 4 && (points.len() - 1).is_multiple_of(3)).then_some(VmlPathSource {
      points,
      origin: [
        environment.context.coordinate_origin_x,
        environment.context.coordinate_origin_y,
      ],
      size: [
        environment.context.coordinate_width,
        environment.context.coordinate_height,
      ],
    })
  };
  match edges.len() {
    0 if straight => None,
    0 => Some(Source::Single(path(points)?)),
    1 => Some(Source::Envelope {
      paths: [path(edges.pop()?)?, path(points)?],
      adjustable_arch: adjustable_arch && straight,
    }),
    5 => {
      let mut edges = edges.into_iter().chain([points]);
      let mut pair = || Some([path(edges.next()?)?, path(edges.next()?)?]);
      Some(Source::Bands(Box::new([pair()?, pair()?, pair()?])))
    }
    _ => None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use ooxmlsdk::{schemas::schemas_microsoft_com_vml as v, sdk::SdkType};

  #[test]
  fn button_preserves_empty_rows_and_centers_each_group_on_its_path() {
    let button = Rows::button("above\n\nbelow", None, true, 1).unwrap();
    assert_eq!(button.lines, [(0, 0.0), (2, 0.0)]);
    let button = Rows::button("one\ntwo\nthree\nfour\nfive", None, false, 1).unwrap();
    assert_eq!(
      button.lines,
      [(0, -0.5), (0, 0.5), (1, -0.5), (1, 0.5), (2, 0.0)]
    );
    let [upper, middle, lower] = [0, 1, 2].map(|i| {
      let source = &button.paths[i];
      let path = source.project(kurbo::Point::ZERO, [7200, 3600]).unwrap();
      let width = path.length_pt();
      let center = kurbo::Point::new(width * 0.5, 0.0);
      path.glyph_transform(0.0, width, center.x, 0.0).unwrap() * center
    });
    assert!(upper.y < 1.0);
    assert!((middle.y - 90.0).abs() < 0.01);
    assert!(lower.y > 179.0);
  }

  #[test]
  fn native_vml_textpath_keeps_integer_formula_arc_and_separate_envelope_edges() {
    let formulas = v::Formulas::from_bytes(
      br#"<v:formulas xmlns:v="urn:schemas-microsoft-com:vml"><v:f eqn="val #1"/><v:f eqn="sum 0 0 #0"/><v:f eqn="val @0"/></v:formulas>"#,
    ).unwrap();
    let options = VmlPathGeometryOptions {
      coordinate_origin: None,
      coordinate_size: None,
      width_pt: 286.45,
      height_pt: 134.8,
      adjustment: Some("11796480"),
      formulas: Some(&formulas),
      limo: None,
      filled: true,
      stroked: true,
      stroke_width_pt: 1.0,
      allow_fill: true,
      allow_stroke: true,
      allow_extrusion: true,
    };
    let Some(Source::Single(path)) = source("al10800,10800,10800,10800@1@1e", &options) else {
      panic!("single path")
    };
    assert_eq!(path.origin, [0, 0]);
    assert_eq!(path.size, [21600, 21600]);
    assert_eq!(
      path.points,
      [
        [0, 10800],
        [0, 4835],
        [4835, 0],
        [10800, 0],
        [16764, 0],
        [21599, 4835],
        [21599, 10799],
      ]
    );
    // Three bands with a common horizontal span. The middle pair has
    // two long curved edges, the outer pairs only one each.
    let Some(Source::Bands(bands)) = source(
      "m,l21600,m,6609c7200,-1652,14400,-1652,21600,6609m,7491c7200,-770,14400,-770,21600,7491m,14109c7200,22370,14400,22370,21600,14109m,14991c7200,23252,14400,23252,21600,14991m,21600r21600,e",
      &options,
    ) else {
      panic!("three pairs of edges")
    };
    let [top, middle, bottom] = bands.each_ref().map(|[upper, lower]| {
      upper
        .project_envelope(lower, kurbo::Point::ZERO, [2550, 1830])
        .unwrap()
        .length_pt()
    });
    assert!((top - bottom).abs() < 0.001);
    assert!((top / middle - 0.9534).abs() < 0.0001);
    assert!(source("m,l21600,m,6609r21600,m,7491r21600,e", &options).is_none());
    for base in ["r21600,", "l21600,21600"] {
      let Some(Source::Envelope {
        paths: [_, lower], ..
      }) = source(
        &format!("m0,3000c7200,-1000,14400,-1000,21600,3000m,21600{base}e"),
        &options,
      )
      else {
        panic!("paired curve and line")
      };
      assert_eq!(
        lower.points,
        [[0, 21600], [7200, 21600], [14400, 21600], [21600, 21600]]
      );
    }
    assert!(source("m0,0c1,2,3,4,5,6m0,1r7,0e", &options).is_none());
    let Some(Source::Envelope {
      paths: [upper, lower],
      ..
    }) = source(
      "m,qy10800,3086,21600,m0,18514qy10800,21600,21600,18514e",
      &options,
    )
    else {
      panic!("paired quarter ellipses")
    };
    assert_eq!(
      upper.points,
      [
        [0, 0],
        [0, 1704],
        [4835, 3086],
        [10800, 3086],
        [16765, 3086],
        [21600, 1704],
        [21600, 0]
      ]
    );
    for ([x, y], bottom) in upper.points.into_iter().zip(lower.points) {
      assert_eq!(bottom, [x, y + 18514]);
    }
    assert!(
      source(
        "m0,0c1,2,3,4,5,6m10,10c11,12,13,14,15,16m0,0c1,2,3,4,5,6e",
        &options
      )
      .is_none()
    );
    assert!(source("al10800,10800,10800,10800@0@1e", &options).is_none());
    assert!(source("al10800,10800,10800,10800@2@1e", &options).is_none());
  }
}
