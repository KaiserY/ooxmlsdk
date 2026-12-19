//! Preserve integer textpath controls before preset normalization.

use super::{
  VmlFormulaValue, VmlPathGeometryOptions, VmlPathToken, vml_formula_integer,
  vml_geometry_environment, vml_path_tokens,
};
use crate::common::text_warp_projection::{VmlPathSource, vml_arc_cubics};

#[derive(Clone, Debug)]
pub(crate) enum Source {
  Single(VmlPathSource),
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

pub(super) fn source(path: &str, options: &VmlPathGeometryOptions<'_>) -> Option<VmlPathSource> {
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
  let mut points = Vec::new();
  while index < tokens.len() {
    let VmlPathToken::Command(command) = tokens[index] else {
      return None;
    };
    index += 1;
    let start = index;
    while index < tokens.len() && matches!(tokens[index], VmlPathToken::Value(_)) {
      index += 1;
    }
    let values = tokens[start..index]
      .iter()
      .map(|token| match token {
        VmlPathToken::Value(value) => resolve(*value),
        VmlPathToken::Command(_) => None,
      })
      .collect::<Option<Vec<_>>>()?;
    match command {
      "m" if points.is_empty() && values.len() == 2 => points.push([values[0], values[1]]),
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
  if points.len() < 4 || !(points.len() - 1).is_multiple_of(3) {
    return None;
  }
  Some(VmlPathSource {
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
  fn native_vml_textpath_keeps_integer_formula_arc_and_rejects_disconnected_bands() {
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
    let path = source("al10800,10800,10800,10800@1@1e", &options).unwrap();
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
    assert!(source("m0,0c1,2,3,4,5,6m10,10c11,12,13,14,15,16e", &options).is_none());
    assert!(source("al10800,10800,10800,10800@0@1e", &options).is_none());
    assert!(source("al10800,10800,10800,10800@2@1e", &options).is_none());
  }
}
