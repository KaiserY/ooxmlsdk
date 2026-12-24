//! Source-backed DrawingML preset text-warp envelopes.
//!
//! Each preset defines one or more paths. A single path is a text centerline;
//! multiple paths form an ordered vertical deformation grid and are
//! interpolated piecewise. The checked-in data is generated from LibreOffice's
//! reviewed preset definitions; ECMA-376, MS-OI29500, and Office fixed output
//! remain the compatibility authority.

use std::{ops::Range, sync::Arc};

use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

use crate::model::PageItem;
use crate::text_metrics::TextMetrics;

use super::{
  DrawingPath, Rect, TextWarp, drawingml_custom_geometry, drawingml_preset_data::Definition,
  drawingml_text_warp_data_generated as generated, text_warp_projection::TextWarpBoundary,
};

const _: () = {
  assert!(generated::DEFINITION_COUNT == 40);
  assert!(generated::PATH_COUNT == 88);
};

pub(crate) fn paths(
  preset: &a::PresetTextWarp,
  left: f32,
  top: f32,
  width: f32,
  height: f32,
) -> Option<Vec<DrawingPath>> {
  let definition = generated::definition(preset.preset)?;
  let geometry = geometry(definition, preset.adjust_value_list.as_ref());
  drawingml_custom_geometry::paths(&geometry, left, top, width, height)
}

pub(crate) fn device_paths(
  preset: &a::PresetTextWarp,
  left: f64,
  top: f64,
  width: f64,
  height: f64,
  arc_subdivision: drawingml_custom_geometry::ArcSubdivision,
) -> Option<Vec<DrawingPath>> {
  let definition = generated::definition(preset.preset)?;
  let geometry = geometry(definition, preset.adjust_value_list.as_ref());
  drawingml_custom_geometry::paths_with_arc_subdivision(
    &geometry,
    left,
    top,
    width,
    height,
    arc_subdivision,
    None,
  )
}

pub(crate) fn apply_to_text_items(
  items: &mut [PageItem],
  preset: &a::PresetTextWarp,
  target: Rect,
  paint_bounds: Rect,
  text_metrics: &mut TextMetrics,
  shape_size_pt: Option<(f64, f64)>,
  trailing_edge: Option<f32>,
) -> bool {
  let Some((left, top, right, bottom)) =
    text_items_ink_bounds(items, text_metrics, shape_size_pt.is_some())
  else {
    return false;
  };
  let source_width = right - left;
  let source_height = bottom - top;
  if source_width <= f32::EPSILON || source_height <= f32::EPSILON {
    return false;
  }
  let source_bounds = Rect {
    origin: super::Point {
      x: super::Pt(left),
      y: super::Pt(top),
    },
    size: super::Size {
      width: super::Pt(source_width),
      height: super::Pt(source_height),
    },
  };
  let Some(mut text_warp) = text_warp(preset, source_bounds, target, paint_bounds) else {
    return false;
  };
  if text_warp.boundaries.len() >= 2 {
    let warp = Arc::make_mut(&mut text_warp);
    if let Some(size) = shape_size_pt
      && warp.boundaries.len() == 2
    {
      warp.word_envelope = true;
      apply_device_envelope(warp, preset, target, size);
    }
    if let Some(edge) = trailing_edge {
      warp.source_bounds.size.width.0 = right.max(edge) - left;
    }
  }
  set_text_warp(items, &text_warp);
  true
}

// Keep the original EMU-derived frame until the local device curves have
// been sampled. Translating them to page points first changes the last cell.
fn apply_device_envelope(
  warp: &mut TextWarp,
  preset: &a::PresetTextWarp,
  target: Rect,
  size: (f64, f64),
) -> Option<()> {
  use super::text_warp_projection::EnvelopeSamples;
  use crate::units::{OFFICE_FIXED_OUTPUT_DPI, POINTS_PER_INCH};
  const SCALE: f64 = POINTS_PER_INCH as f64 / OFFICE_FIXED_OUTPUT_DPI as f64;
  let paths = device_paths(
    preset,
    0.0,
    0.0,
    size.0 / SCALE,
    size.1 / SCALE,
    drawingml_custom_geometry::ArcSubdivision::PowerPointEnvelope,
  )?;
  let [upper, lower] = paths.as_slice() else {
    return None;
  };
  let samples = [
    EnvelopeSamples::from_device_path(&upper.commands, SCALE)?,
    EnvelopeSamples::from_device_path(&lower.commands, SCALE)?,
  ];
  let to_page = kurbo::Affine::scale(SCALE)
    .then_translate((f64::from(target.origin.x.0), f64::from(target.origin.y.0)).into());
  warp.boundaries = paths
    .into_iter()
    .map(|path| super::drawingml_geometry::transform_commands(path.commands, to_page))
    .collect();
  warp.envelope_samples = Some(samples);
  Some(())
}

pub(crate) struct TextWarpLine {
  pub items: Range<usize>,
  pub bounds: Rect,
  pub alignment: a::TextAlignmentTypeValues,
  pub trailing_edge: Option<f32>,
}

pub(crate) fn has_multiple_bands(preset: a::TextShapeValues) -> bool {
  generated::definition(preset)
    .is_some_and(|def| def.paths.len() > 2 && def.paths.len().is_multiple_of(2))
}

pub(crate) fn apply_banded_to_text_items(
  items: &mut [PageItem],
  lines: &[TextWarpLine],
  preset: &a::PresetTextWarp,
  target: Rect,
  paint_bounds: Rect,
  text_metrics: &mut TextMetrics,
) -> bool {
  let Some(paths) = paths(
    preset,
    target.origin.x.0,
    target.origin.y.0,
    target.size.width.0,
    target.size.height.0,
  ) else {
    return false;
  };
  let (path_pairs, remainder) = paths.as_chunks::<2>();
  let band_count = path_pairs.len();
  if band_count < 2 || !remainder.is_empty() || lines.is_empty() {
    return false;
  }
  let mut bands = Vec::with_capacity(band_count.min(lines.len()));
  let mut widest_ratio = 0.0_f64;
  let mut tallest = 0.0_f32;
  let mut start = 0;
  for (index, pair) in path_pairs.iter().enumerate() {
    // The first remainder bands receive one extra formatted line. Empty
    // lines still occupy a slot, and unused pairs stay empty.
    let count = lines.len() / band_count + usize::from(index < lines.len() % band_count);
    if count == 0 {
      break;
    }
    let band_lines = &lines[start..start + count];
    start += count;
    let range = band_lines[0].items.start..band_lines[count - 1].items.end;
    let Some(length) = average_boundary_length(pair) else {
      return false;
    };
    let bounds = band_lines
      .iter()
      .map(|line| warp_line_bounds(&items[line.items.clone()], line, text_metrics))
      .reduce(|all, line| all.union(line))
      .expect("nonempty warp band");
    widest_ratio = widest_ratio.max(bounds.width() / length);
    tallest = tallest.max(bounds.height() as f32);
    bands.push((range, bounds, pair, length, band_lines[0].alignment));
  }
  if widest_ratio <= f64::EPSILON || tallest <= f32::EPSILON {
    return false;
  }
  for (range, bounds, pair, length, alignment) in bands {
    let width = (length * widest_ratio).max(bounds.width());
    let alignment = match alignment {
      a::TextAlignmentTypeValues::Center => 0.5,
      a::TextAlignmentTypeValues::Right => 1.0,
      _ => 0.0,
    };
    let left = bounds.x0 - (width - bounds.width()) * alignment;
    let top = bounds.center().y - f64::from(tallest) * 0.5;
    let warp = Arc::new(TextWarp {
      source_bounds: crate::model::common_rect(left as f32, top as f32, width as f32, tallest),
      paint_bounds,
      boundaries: pair.iter().map(|path| path.commands.clone()).collect(),
      word_envelope: true,
      envelope_samples: None,
      follow_path: None,
      vml_fit_path: None,
      vml_trim_band: None,
    });
    set_text_warp(&mut items[range], &warp);
  }
  true
}

fn average_boundary_length(pair: &[DrawingPath]) -> Option<f64> {
  let upper = TextWarpBoundary::new(&pair[0].commands).ok()?.total;
  let lower = TextWarpBoundary::new(&pair[1].commands).ok()?.total;
  let length = (upper + lower) * 0.5;
  (length > f64::EPSILON).then_some(length)
}

fn warp_line_bounds(
  items: &[PageItem],
  line: &TextWarpLine,
  text_metrics: &mut TextMetrics,
) -> kurbo::Rect {
  let (left, top, right, bottom) =
    text_items_ink_bounds(items, text_metrics, true).unwrap_or_else(|| {
      let bounds = line.bounds;
      let x = bounds.origin.x.0;
      let y = bounds.origin.y.0;
      (x, y, x + bounds.size.width.0, y + bounds.size.height.0)
    });
  kurbo::Rect::new(
    f64::from(left),
    f64::from(top),
    f64::from(line.trailing_edge.map_or(right, |edge| right.max(edge))),
    f64::from(bottom),
  )
}

pub(crate) fn set_text_warp(items: &mut [PageItem], warp: &Arc<TextWarp>) {
  for item in items {
    let PageItem::Text(text) = item else {
      continue;
    };
    text.style.pdf_glyph_outlines = true;
    let options = text
      .style
      .pdf_glyph_outline_options
      .get_or_insert_with(Arc::default);
    // Preserve the host decision: ordinary Office WordArt retains an
    // invisible text layer, while scene3d WordArt is outline-only.
    let options = Arc::make_mut(options);
    options.transform = None;
    options.text_warp = Some(warp.clone());
  }
}

pub(crate) fn text_warp(
  preset: &a::PresetTextWarp,
  source_bounds: Rect,
  target: Rect,
  paint_bounds: Rect,
) -> Option<Arc<TextWarp>> {
  if source_bounds.size.width.0 <= f32::EPSILON || source_bounds.size.height.0 <= f32::EPSILON {
    return None;
  }
  let paths = paths(
    preset,
    target.origin.x.0,
    target.origin.y.0,
    target.size.width.0,
    target.size.height.0,
  )?;
  let boundaries = paths
    .into_iter()
    .map(|path| path.commands)
    .filter(|commands| !commands.is_empty())
    .collect::<Vec<_>>();
  if boundaries.is_empty() {
    return None;
  }
  Some(Arc::new(TextWarp {
    source_bounds,
    paint_bounds,
    boundaries,
    word_envelope: false,
    envelope_samples: None,
    follow_path: None,
    vml_fit_path: None,
    vml_trim_band: None,
  }))
}

fn text_items_ink_bounds(
  items: &[PageItem],
  text_metrics: &mut TextMetrics,
  use_print_advances: bool,
) -> Option<(f32, f32, f32, f32)> {
  let mut bounds: Option<(f32, f32, f32, f32)> = None;
  for item in items {
    let PageItem::Text(text) = item else {
      continue;
    };
    let baseline_offset = if text.style.use_windows_font_metrics {
      text_metrics.baseline_offset_in_line_with_windows_metrics_for_text(
        &text.text,
        &text.style,
        text.line_height_pt,
      )
    } else {
      text_metrics.baseline_offset_in_line_for_text(&text.text, &text.style, text.line_height_pt)
    };
    let baseline = text.y_pt + baseline_offset;
    let mut glyph_x = text.x_pt;
    let Some(mut shaped) = text_metrics.shape_text(&text.text, &text.style) else {
      continue;
    };
    if use_print_advances {
      // The envelope and the glyph outline use the same completed printer
      // cells. An advance correction can move the far edge of the ink.
      super::drawingml_shape_raster::apply_explicit_character_advances(
        &mut shaped,
        &text.text,
        text.style.semantic_character_advances_pt.as_deref(),
      )?;
    }
    for glyph in shaped.glyphs {
      let font_size = glyph.font_size_pt;
      if let Some(glyph_bounds) = glyph.bounds_em {
        let glyph_left = glyph_x + (glyph.x_offset_em + glyph_bounds.x_min_em) * font_size;
        let glyph_right = glyph_x + (glyph.x_offset_em + glyph_bounds.x_max_em) * font_size;
        let glyph_top = baseline - (glyph.y_offset_em + glyph_bounds.y_max_em) * font_size;
        let glyph_bottom = baseline - (glyph.y_offset_em + glyph_bounds.y_min_em) * font_size;
        bounds = Some(match bounds {
          Some((old_left, old_top, old_right, old_bottom)) => (
            old_left.min(glyph_left),
            old_top.min(glyph_top),
            old_right.max(glyph_right),
            old_bottom.max(glyph_bottom),
          ),
          None => (glyph_left, glyph_top, glyph_right, glyph_bottom),
        });
      }
      glyph_x += glyph.x_advance_em * font_size;
    }
  }
  bounds
}

fn geometry(definition: &Definition, overrides: Option<&a::AdjustValueList>) -> a::CustomGeometry {
  let mut adjustments = definition
    .adjustments
    .iter()
    .map(shape_guide)
    .collect::<Vec<_>>();
  if let Some(overrides) = overrides {
    for adjustment in &overrides.shape_guide {
      if let Some(default) = adjustments
        .iter_mut()
        .find(|default| default.name == adjustment.name)
      {
        default.formula.clone_from(&adjustment.formula);
      } else {
        adjustments.push(adjustment.clone());
      }
    }
  }
  a::CustomGeometry {
    adjust_value_list: Some(a::AdjustValueList {
      shape_guide: adjustments,
    }),
    shape_guide_list: Some(a::ShapeGuideList {
      shape_guide: definition.guides.iter().map(shape_guide).collect(),
    }),
    path_list: a::PathList {
      path: definition.paths.iter().map(schema_path).collect(),
    },
    ..a::CustomGeometry::default()
  }
}

fn shape_guide(guide: &super::drawingml_preset_data::GuideDef) -> a::ShapeGuide {
  a::ShapeGuide {
    name: guide.name.into(),
    formula: guide.formula.into(),
  }
}

fn schema_path(path: &super::drawingml_preset_data::PathDef) -> a::Path {
  use super::drawingml_preset_data::PathCommandDef;

  let command = |command: &PathCommandDef| match command {
    PathCommandDef::Close => a::PathChoice::CloseShapePath,
    PathCommandDef::MoveTo(point) => a::PathChoice::MoveTo(Box::new(a::MoveTo {
      point: schema_point(point),
    })),
    PathCommandDef::LineTo(point) => a::PathChoice::LineTo(Box::new(a::LineTo {
      point: schema_point(point),
    })),
    PathCommandDef::ArcTo {
      width_radius,
      height_radius,
      start_angle,
      sweep_angle,
    } => a::PathChoice::ArcTo(Box::new(a::ArcTo {
      width_radius: (*width_radius).into(),
      height_radius: (*height_radius).into(),
      start_angle: (*start_angle).into(),
      swing_angle: (*sweep_angle).into(),
    })),
    PathCommandDef::QuadraticTo(points) => {
      a::PathChoice::QuadraticBezierCurveTo(a::QuadraticBezierCurveTo {
        point: points.iter().map(schema_point).collect(),
      })
    }
    PathCommandDef::CubicTo(points) => a::PathChoice::CubicBezierCurveTo(a::CubicBezierCurveTo {
      point: points.iter().map(schema_point).collect(),
    }),
  };
  a::Path {
    width: path
      .width
      .map(|value| value.parse().expect("generated width")),
    height: path
      .height
      .map(|value| value.parse().expect("generated height")),
    fill: path.fill,
    stroke: path.stroke.map(Into::into),
    extrusion_ok: path.extrusion_allowed.map(Into::into),
    path_choice: path.commands.iter().map(command).collect(),
  }
}

fn schema_point(point: &super::drawingml_preset_data::PointDef) -> a::Point {
  a::Point {
    x: point.x.into(),
    y: point.y.into(),
  }
}

#[cfg(test)]
mod tests {
  use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

  use super::{device_paths, generated, paths};

  #[test]
  fn printer_centerline_preserves_native_quadrant_controls() {
    use crate::common::PathCommand;
    use crate::common::drawingml_custom_geometry::ArcSubdivision;

    let preset = a::PresetTextWarp {
      preset: a::TextShapeValues::TextArchUp,
      ..Default::default()
    };
    // IPathingLine factory readbacks in 600-dpi device coordinates. The
    // wider path would acquire a third cubic with a fixed 0.1-dot tolerance.
    for (x, y, width, height, first_control_y, midpoint_x) in [
      (141.0, 166.0, 970.0, 97.0, 187.7141876220703, 626.0),
      (305.0, 80.0, 575.0, 73.0, 96.34160614013672, 592.5),
    ] {
      let paths = device_paths(
        &preset,
        f64::from(x),
        f64::from(y),
        f64::from(width),
        f64::from(height),
        ArcSubdivision::EqualQuadrants,
      )
      .unwrap();
      let [path] = paths.as_slice() else {
        panic!("expected one centerline");
      };
      let [
        PathCommand::MoveTo(start),
        PathCommand::CubicTo {
          control1,
          control2,
          end: midpoint,
        },
        PathCommand::CubicTo { end, .. },
      ] = path.commands.as_slice()
      else {
        panic!("expected two quadrant cubics: {:?}", path.commands);
      };
      assert_eq!(start.x.0, x);
      assert_eq!(start.y.0, y + height * 0.5);
      assert_eq!(control1.x.0, x);
      assert_eq!(control1.y.0, first_control_y as f32);
      assert_eq!(control2.y.0, y);
      assert_eq!(midpoint.x.0, midpoint_x);
      assert_eq!(midpoint.y.0, y);
      assert_eq!(end.x.0, x + width);
      assert_eq!(end.y.0, start.y.0);
    }
  }

  #[test]
  fn generated_text_warp_inventory_is_complete() {
    assert_eq!(generated::DEFINITION_COUNT, 40);
    assert_eq!(generated::PATH_COUNT, 88);
  }

  #[test]
  fn every_warp_preset_has_source_backed_boundary_paths() {
    for preset in [
      "textPlain",
      "textArchUp",
      "textCirclePour",
      "textDoubleWave1",
      "textCascadeDown",
    ] {
      let preset = a::PresetTextWarp {
        preset: preset.parse().unwrap(),
        ..a::PresetTextWarp::default()
      };
      assert!(paths(&preset, 10.0, 20.0, 200.0, 100.0).is_some());
    }
  }
}
