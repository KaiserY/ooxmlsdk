use std::sync::Arc;

use kurbo::Affine;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

use crate::common::{
  DrawingPath, Pt, Rect, TextFollowPath, TextWarp,
  drawingml_custom_geometry::ArcSubdivision,
  drawingml_geometry::transform_commands,
  drawingml_text_warp::{TextWarpLine, device_paths, set_text_warp},
  text_warp_projection::common_commands_to_bez_path,
};
use crate::model::PageItem;
use crate::text_metrics::POWERPOINT_TEXT_STEPS_PER_POINT;
use crate::units::{OFFICE_FIXED_OUTPUT_DPI, POINTS_PER_INCH};

const POINTS_PER_DOT: f64 = POINTS_PER_INCH as f64 / OFFICE_FIXED_OUTPUT_DPI as f64;

pub(super) fn supports_preset(preset: a::TextShapeValues) -> bool {
  matches!(
    preset,
    a::TextShapeValues::TextArchUp
      | a::TextShapeValues::TextArchDown
      | a::TextShapeValues::TextCircle
      | a::TextShapeValues::TextButton
  )
}

impl TextWarpLine {
  fn reference_y(&self) -> f64 {
    // GFX positions the 65% point of each layout cell on its curve.
    f64::from(self.bounds.origin.y.0) + f64::from(self.bounds.size.height.0) * 0.65
  }

  fn advance_width(&self) -> f64 {
    let steps = f64::from(POWERPOINT_TEXT_STEPS_PER_POINT);
    (f64::from(self.bounds.size.width.0) * steps).round() / steps
  }

  fn reference_gap_from(&self, line: &Self) -> f64 {
    let steps = f64::from(POWERPOINT_TEXT_STEPS_PER_POINT);
    let top = f64::from(self.bounds.origin.y.0) - f64::from(line.bounds.origin.y.0);
    let height = f64::from(self.bounds.size.height.0) - f64::from(line.bounds.size.height.0);
    (top * steps).round() / steps + height * 0.65
  }
}

#[derive(Clone, Copy)]
enum PathRowExpansion {
  Above,
  Below,
  Middle,
}

impl PathRowExpansion {
  fn offset_pt(self, line: &TextWarpLine, rows: &[TextWarpLine]) -> f64 {
    match self {
      Self::Above => rows[rows.len() - 1].reference_gap_from(line),
      Self::Below => line.reference_gap_from(&rows[0]),
      Self::Middle => {
        let center = &rows[rows.len() / 2];
        if rows.len().is_multiple_of(2) {
          line.reference_y() - f64::from(center.bounds.origin.y.0)
        } else {
          line.reference_gap_from(center)
        }
      }
    }
  }
}

pub(super) fn apply(
  lines: &[TextWarpLine],
  items: &mut [PageItem],
  preset: &a::PresetTextWarp,
  target: Rect,
  paint_bounds: Rect,
  shape_size_pt: Option<(f64, f64)>,
  from_word_art: bool,
) -> bool {
  if lines.is_empty() {
    return false;
  }
  let (width, height) = shape_size_pt.unwrap_or((
    f64::from(target.size.width.0),
    f64::from(target.size.height.0),
  ));
  let (width, height) = (width / POINTS_PER_DOT, height / POINTS_PER_DOT);
  if width <= 0.0 || height <= 0.0 {
    return false;
  }
  // GFX constructs the arc in unit circle coordinates and scales the result
  // to the shape's elliptical frame. The adjustment is a parameter angle.
  let Some(paths) = device_paths(
    preset,
    0.0,
    0.0,
    width,
    height,
    ArcSubdivision::PowerPointWordArt,
  ) else {
    return false;
  };
  let groups: Vec<(&[TextWarpLine], &DrawingPath, PathRowExpansion)> = match paths.as_slice() {
    [path] => {
      let expansion = if preset.preset == a::TextShapeValues::TextArchDown {
        PathRowExpansion::Below
      } else {
        PathRowExpansion::Above
      };
      vec![(lines, path, expansion)]
    }
    [upper, middle, lower] if preset.preset == a::TextShapeValues::TextButton => {
      // Button assigns rows in order across its upper arc, line and lower
      // arc. Extra rows go to the earlier paths.
      let [upper_count, middle_count] = [lines.len().div_ceil(3), (lines.len() + 1) / 3];
      let (upper_rows, remaining) = lines.split_at(upper_count);
      let (middle_rows, lower_rows) = remaining.split_at(middle_count);
      vec![
        (upper_rows, upper, PathRowExpansion::Above),
        (middle_rows, middle, PathRowExpansion::Middle),
        (lower_rows, lower, PathRowExpansion::Below),
      ]
    }
    _ => return false,
  };
  let mut scale = f64::INFINITY;
  let mut bases = Vec::with_capacity(groups.len());
  for (rows, geometry, expansion) in groups.into_iter().filter(|(rows, _, _)| !rows.is_empty()) {
    let Some(base) =
      TextFollowPath::from_device_path(1.0, &common_commands_to_bez_path(&geometry.commands))
    else {
      return false;
    };
    let maximum_advance = rows
      .iter()
      .map(TextWarpLine::advance_width)
      .fold(0.0_f64, f64::max);
    if maximum_advance > 0.0 {
      scale = scale.min(base.length_pt() / maximum_advance);
    }
    bases.push((rows, geometry, expansion, base));
  }
  if !scale.is_finite() || scale <= 0.0 {
    return false;
  }
  // Legacy WordArt fills the available path, including when it can enlarge
  // every glyph. Modern text keeps its authored size if it fits.
  if !from_word_art {
    scale = scale.min(1.0);
  }
  let to_page = Affine::scale(POINTS_PER_DOT)
    .then_translate((f64::from(target.origin.x.0), f64::from(target.origin.y.0)).into());
  let mut warps = Vec::with_capacity(lines.len());
  for (rows, geometry, expansion, mut base) in bases {
    base.scale = scale;
    for line in rows {
      let outset = expansion.offset_pt(line, rows) * scale / POINTS_PER_DOT;
      let (commands, mut path) = if outset == 0.0 {
        (geometry.commands.clone(), base.clone())
      } else {
        // PowerPoint transforms the completed FLOAT path and rebuilds its
        // distance lookup for each expanded row.
        let center = (width * 0.5, height * 0.5);
        let expanded = match expansion {
          PathRowExpansion::Above | PathRowExpansion::Below => {
            Affine::translate((-center.0, -center.1))
              .then_scale_non_uniform(1.0 + outset / center.0, 1.0 + outset / center.1)
              .then_translate(center.into())
          }
          PathRowExpansion::Middle => Affine::translate((0.0, outset)),
        };
        let commands = transform_commands(geometry.commands.iter().copied(), expanded);
        let Some(path) =
          TextFollowPath::from_device_path(scale, &common_commands_to_bez_path(&commands))
        else {
          return false;
        };
        (commands, path)
      };
      let alignment = match line.alignment {
        a::TextAlignmentTypeValues::Center => 0.5,
        a::TextAlignmentTypeValues::Right => 1.0,
        _ => 0.0,
      };
      let mut source = line.bounds;
      let remaining = (path.length_pt() / scale - line.advance_width()).max(0.0);
      source.origin.x = Pt(source.origin.x.0 - (remaining * alignment) as f32);
      path.source_reference_y_pt = Some(line.reference_y());
      path.translate(target.origin.x.0, target.origin.y.0);
      warps.push((
        line,
        Arc::new(TextWarp {
          source_bounds: source,
          paint_bounds,
          boundaries: vec![transform_commands(commands, to_page)],
          word_envelope: false,
          envelope_samples: None,
          follow_path: Some(path),
          vml_fit_path: None,
          vml_trim_band: None,
        }),
      ));
    }
  }
  for (line, path) in warps {
    set_text_warp(&mut items[line.items.clone()], &path);
  }
  true
}
