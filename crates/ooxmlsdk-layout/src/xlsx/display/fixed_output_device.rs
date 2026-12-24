use std::collections::BTreeMap;

use crate::common::fixed_output_device::PageCoordinates;
use crate::model::{BorderDashPattern, PageItem, RectItem, RgbColor, TextItem, common_rect};
use crate::text_metrics::TextMetrics;
use crate::{common, units};

use super::{CellBorderPaint, CellRect};

type BorderAxis = (bool, i64, [u8; 3]);
type BorderSegments = BTreeMap<BorderAxis, Vec<(i64, i64)>>;
type SolidBandSegments = BTreeMap<(bool, i64, i64), Vec<(i64, i64)>>;

/// The worksheet print device truncates the page offset independently of
/// sheet geometry, including cell paint and fractional picture anchors.
pub(super) fn printer_page_origin(x_pt: f32, y_pt: f32) -> (f32, f32) {
  (printer_page_offset_pt(x_pt), printer_page_offset_pt(y_pt))
}

pub(super) fn printer_page_offset_pt(point: f32) -> f32 {
  // Keep origins on an integral dot after FLOAT conversion or addition.
  // A 36pt margin and the 41.76pt centered offset can add to 77.759995pt.
  // Truncating that representation loses the final dot on GraphPaper.
  let dots = point * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH;
  let points = |dots| dots * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let boundary = points(dots.round());
  if (point - boundary).abs() <= point.abs() * f32::EPSILON {
    boundary
  } else {
    points(dots.floor())
  }
}

/// Native cell text and fills share the eight-pixel page paint phase.
pub(super) fn cell_paint_clip(page: CellRect) -> CellRect {
  let (x, y) = printer_page_origin(page.x_pt, page.y_pt);
  let inset = 8.0 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  CellRect {
    x_pt: x + inset,
    y_pt: y + inset,
    width_pt: units::quantize_points_to_office_print_grid(page.width_pt),
    height_pt: units::quantize_points_to_office_print_grid(page.height_pt),
  }
}

/// Excel emits a cosmetic GDI line for hair borders at every zoom and for
/// unscaled, solid thin borders. The fixed-output pen is 0.14pt, with square
/// caps and a half-source-pixel inset.
pub(super) fn render_cosmetic_cell_borders(
  items: &mut Vec<PageItem>,
  paints: &[CellBorderPaint],
  print_scale: f32,
  page: CellRect,
  device: Option<PageCoordinates>,
) {
  if print_scale != 1.0
    && !paints.iter().any(|paint| {
      paint
        .borders
        .sides()
        .into_iter()
        .flatten()
        .any(|border| border.width_pt == 0.5)
    })
  {
    return;
  }
  let Some(device) = device else {
    return;
  };
  // Keep producer coordinates integral while joining adjacent/duplicated
  // cell segments. A separate capped path per cell would darken each joint.
  let mut runs = BorderSegments::new();
  for paint in paints.iter().filter(|paint| paint.shear.is_none()) {
    let rect = super::cell_border_device_rect(paint.rect, page);
    for (border, vertical, band) in
      super::single_cell_border_bands(rect, paint.borders, print_scale)
    {
      let cosmetic_weight = border.width_pt == 0.5 || print_scale == 1.0 && border.width_pt == 1.0;
      if border.compound || !cosmetic_weight || border.dash_pattern != BorderDashPattern::Solid {
        continue;
      }
      let Some(band) = paint
        .clip
        .map_or(Some(band), |clip| super::clip_cell_rect(band, clip))
      else {
        continue;
      };
      let (coordinate, start, end) = if vertical {
        (band.x_pt, band.y_pt, band.y_pt + band.height_pt)
      } else {
        (band.y_pt, band.x_pt, band.x_pt + band.width_pt)
      };
      runs
        .entry((
          vertical,
          source_printer_coordinate(coordinate),
          [border.color.r, border.color.g, border.color.b],
        ))
        .or_default()
        .push((
          source_printer_coordinate(start),
          source_printer_coordinate(end),
        ));
    }
  }
  for ((vertical, coordinate, color), segments) in runs {
    coalesce_segments(segments, |start, end| {
      push_cosmetic_line(items, &device, vertical, coordinate, start, end, color);
    });
  }
}

fn coalesce_segments(mut segments: Vec<(i64, i64)>, mut emit: impl FnMut(i64, i64)) {
  segments.sort_unstable();
  let mut merged: Option<(i64, i64)> = None;
  for (start, end) in segments {
    if let Some((old_start, old_end)) = merged {
      if start <= old_end {
        merged = Some((old_start, old_end.max(end)));
        continue;
      }
      emit(old_start, old_end);
    }
    merged = Some((start, end));
  }
  if let Some((start, end)) = merged {
    emit(start, end);
  }
}

/// Join collinear opaque border bands while preserving the order of inks.
/// A shared edge supplied by both adjacent cells is one printer band.
pub(super) fn coalesce_solid_cell_borders(items: &mut Vec<PageItem>, start: usize) {
  let mut bands = SolidBandSegments::new();
  let mut ink = None;
  for item in items.split_off(start) {
    let opaque = match &item {
      PageItem::Rect(rect) if rect.fill_opacity == 1.0 && rect.stroke.is_none() => rect.fill_color,
      _ => None,
    };
    if opaque != ink {
      if let Some(color) = ink {
        emit_solid_band_segments(items, std::mem::take(&mut bands), color);
      }
      ink = opaque;
    }
    if let PageItem::Rect(rect) = item
      && opaque.is_some()
    {
      let left = source_printer_coordinate(rect.x_pt);
      let top = source_printer_coordinate(rect.y_pt);
      let right = source_printer_coordinate(rect.x_pt + rect.width_pt);
      let bottom = source_printer_coordinate(rect.y_pt + rect.height_pt);
      let (axis, span) = if bottom - top > right - left {
        ((true, left, right), (top, bottom))
      } else {
        ((false, top, bottom), (left, right))
      };
      bands.entry(axis).or_default().push(span);
    } else {
      items.push(item);
    }
  }
  if let Some(color) = ink {
    emit_solid_band_segments(items, bands, color);
  }
}

fn emit_solid_band_segments(items: &mut Vec<PageItem>, bands: SolidBandSegments, color: RgbColor) {
  let pt = |dots: i64| dots as f32 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  for ((vertical, cross, cross_end), segments) in bands {
    coalesce_segments(segments, |start, end| {
      let (x_pt, y_pt, width_pt, height_pt) = if vertical {
        (pt(cross), pt(start), pt(cross_end - cross), pt(end - start))
      } else {
        (pt(start), pt(cross), pt(end - start), pt(cross_end - cross))
      };
      items.push(PageItem::Rect(RectItem {
        x_pt,
        y_pt,
        width_pt,
        height_pt,
        fill_color: Some(color),
        fill_opacity: 1.0,
        stroke: None,
        stroke_opacity: 1.0,
      }));
    });
  }
}

fn push_cosmetic_line(
  items: &mut Vec<PageItem>,
  device: &PageCoordinates,
  vertical: bool,
  coordinate: i64,
  start: i64,
  end: i64,
  color: [u8; 3],
) {
  if end <= start {
    return;
  }
  let (x0, y0, x1, y1) = if vertical {
    let (x, top) = device.map_device_point(coordinate, start);
    let (_, bottom) = device.map_device_point(coordinate, end);
    (x, top, x, bottom)
  } else {
    let (left, y) = device.map_device_point(start, coordinate);
    let (right, _) = device.map_device_point(end, coordinate);
    (left, y, right, y)
  };
  // The GDI line follows the leading edge of the brush band. Its reference
  // covers pixel centres and excludes LineTo's final pixel, independently of
  // the frame transform used for the filled rectangle's exclusive endpoints.
  let half_dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI * 0.5;
  let first = common::Point {
    x: common::Pt(x0 + half_dot),
    y: common::Pt(y0 + half_dot),
  };
  let last = common::Point {
    x: common::Pt(x1 + if vertical { half_dot } else { -half_dot }),
    y: common::Pt(y1 + if vertical { -half_dot } else { half_dot }),
  };
  items.push(PageItem::Path(common::PathItem {
    bounds: common_rect(
      first.x.0,
      first.y.0,
      last.x.0 - first.x.0,
      last.y.0 - first.y.0,
    ),
    points: vec![first, last],
    commands: Vec::new(),
    closed: false,
    fill: common::Fill::None,
    stroke: Some(common::Stroke {
      width: common::Pt(0.14),
      color: common::Color {
        r: color[0],
        g: color[1],
        b: color[2],
        a: 255,
      },
      cap: Some(common::StrokeCap::Square),
      join: Some(common::StrokeJoin::Round),
      ..Default::default()
    }),
  }));
}

pub(super) fn push_print_grid_band(
  items: &mut Vec<PageItem>,
  device: Option<&PageCoordinates>,
  vertical: bool,
  coordinate: f32,
  start: f32,
  end: f32,
  thickness: f32,
) {
  if end <= start {
    return;
  }
  if let Some(device) = device {
    push_cosmetic_line(
      items,
      device,
      vertical,
      source_printer_coordinate(coordinate),
      source_printer_coordinate(start),
      source_printer_coordinate(end),
      [0; 3],
    );
  }
  let (x_pt, y_pt, width_pt, height_pt) = if vertical {
    (coordinate, start, thickness, end - start)
  } else {
    (start, coordinate, end - start, thickness)
  };
  items.push(PageItem::Rect(RectItem {
    x_pt,
    y_pt,
    width_pt,
    height_pt,
    fill_color: Some(RgbColor { r: 0, g: 0, b: 0 }),
    fill_opacity: 1.0,
    stroke: None,
    stroke_opacity: 1.0,
  }));
}

/// The print frame is painted over the clipped drawings. Its GDI line is
/// already in device coordinates. The filled band maps both printer edges
/// first, then Excel writes the four PDF rectangle operands independently.
/// E.g. a band starting at 423.792 pt is emitted at 423.79 pt, which can
/// move a whole column at a viewer's pixel snapping boundary.
pub(super) fn replay_grid_frame(
  items: &mut [PageItem],
  device: PageCoordinates,
  page_height_pt: f32,
) {
  for item in items {
    if let PageItem::Rect(rect) = item {
      let (x, y, w, h) =
        device.map_rectangle((rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt));
      [rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt] =
        units::office_image_matrix_bounds(page_height_pt, x, page_height_pt - y - h, w, h);
    }
  }
}

/// Replay ordinary cell paint after layout, border arbitration and clipping.
/// Excel's native PDF EMF uses the same exclusive frame as Word. Applying its
/// transform to row heights or widths instead would also change pagination.
pub(super) fn replay_cell_paint(
  items: &mut [PageItem],
  device: Option<PageCoordinates>,
  text_metrics: &mut TextMetrics,
) {
  let Some(device) = device else {
    return;
  };
  for item in items {
    match item {
      PageItem::Rect(rect) => {
        (rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt) =
          device.map_rectangle((rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt));
      }
      PageItem::Text(text)
        if text.style.rotation_deg == 0.0 && text.style.baseline_shift_pt == 0.0 =>
      {
        let baseline_offset = cell_text_baseline_offset(text, text_metrics);
        // GDI string references are integral printer coordinates. Quantize
        // the actual baseline, rather than the font-dependent line-box top;
        // retain the realized font size and character advances unchanged.
        let baseline = text.y_pt + baseline_offset;
        // A DEL suffix is a separate text operation, but its offset is
        // replayed relative to the original cell string's reference point.
        let origin = if text.text.starts_with('\x7f') && text.style.office_text_array {
          text.page_culling_bounds.map_or(text.x_pt, |r| r.origin.x.0)
        } else {
          text.x_pt
        };
        let (mut x, y) = device.map_device_point(
          source_printer_coordinate(origin),
          source_printer_coordinate(baseline),
        );
        if origin != text.x_pt {
          x += device
            .map_device_point(source_printer_coordinate(text.x_pt - origin), 0)
            .0;
        }
        text.x_pt = x;
        text.y_pt = y - baseline_offset;
        text.paint_clip = text.paint_clip.map(|clip| replay_clip(&device, clip));
        text.page_culling_bounds = text
          .page_culling_bounds
          .map(|bounds| replay_clip(&device, bounds));
      }
      // Rotated/edit-layout paths and DrawingML have separate producer
      // coordinates. This pass owns ordinary cell rectangles and strings.
      _ => {}
    }
  }
}

pub(super) fn continuation_text_background(
  text: &TextItem,
  text_metrics: &mut TextMetrics,
) -> Option<RectItem> {
  let dpi = units::OFFICE_FIXED_OUTPUT_DPI;
  let snap = units::quantize_points_to_office_print_grid;
  let metrics = text_metrics.gdi_printer_cell_metrics(&text.text, &text.style, dpi)?;
  let width = text
    .style
    .semantic_character_advances_pt
    .as_deref()
    .map(|advances| advances.iter().sum())
    .or_else(|| {
      text_metrics
        .gdi_printer_text_extents_pt(&text.text, &text.style, dpi)
        .map(|extent| extent.unpositioned_width_pt)
    })?;
  let baseline = snap(text.y_pt + cell_text_baseline_offset(text, text_metrics));
  // The continuation's opaque text box is anchored to the same source
  // pixel as the complete glyph run, with the Windows ascent and descent.
  let rect = super::intersect_cell_paint_rect(
    CellRect {
      x_pt: snap(text.x_pt),
      y_pt: baseline - metrics.ascent_pt,
      width_pt: width,
      height_pt: metrics.ascent_pt + metrics.descent_pt,
    },
    text.paint_clip?,
  );
  (rect.width_pt > 0.0 && rect.height_pt > 0.0).then_some(RectItem {
    x_pt: rect.x_pt,
    y_pt: rect.y_pt,
    width_pt: rect.width_pt,
    height_pt: rect.height_pt,
    fill_color: Some(RgbColor {
      r: 255,
      g: 255,
      b: 255,
    }),
    fill_opacity: 1.0,
    stroke: None,
    stroke_opacity: 1.0,
  })
}

pub(super) fn cell_text_baseline_offset(text: &TextItem, text_metrics: &mut TextMetrics) -> f32 {
  if text.style.use_windows_font_metrics {
    text_metrics.baseline_offset_in_line_with_windows_metrics_for_text(
      &text.text,
      &text.style,
      text.line_height_pt,
    )
  } else {
    text_metrics.baseline_offset_in_line_for_text(&text.text, &text.style, text.line_height_pt)
  }
}

pub(super) fn replay_cell_icon(bounds: CellRect, device: Option<PageCoordinates>) -> CellRect {
  let Some(device) = device else {
    return bounds;
  };
  // The bitmap's integral printer origin and size replay with the same page
  // frame as the cell fill. Each edge may land on a different PDF device dot.
  let (x_pt, y_pt, width_pt, height_pt) = device.map_device_bitmap_rectangle((
    source_printer_coordinate(bounds.x_pt),
    source_printer_coordinate(bounds.y_pt),
    source_printer_coordinate(bounds.width_pt),
    source_printer_coordinate(bounds.height_pt),
  ));
  CellRect {
    x_pt,
    y_pt,
    width_pt,
    height_pt,
  }
}

fn source_printer_coordinate(point: f32) -> i64 {
  (f64::from(point) * units::OFFICE_FIXED_OUTPUT_DPI as f64 / units::POINTS_PER_INCH as f64).round()
    as i64
}

pub(super) fn chart_text_clip(page: CellRect, device: Option<PageCoordinates>) -> CellRect {
  let clip = super::intersect_cell_paint_rect(
    cell_paint_clip(page),
    common_rect(page.x_pt, page.y_pt, page.width_pt, page.height_pt),
  );
  let Some(device) = device else { return clip };
  let (x_pt, y_pt, width_pt, height_pt) =
    device.map_rectangle((clip.x_pt, clip.y_pt, clip.width_pt, clip.height_pt));
  CellRect {
    x_pt,
    y_pt,
    width_pt,
    height_pt,
  }
}

fn replay_clip(device: &PageCoordinates, clip: common::Rect) -> common::Rect {
  let (x, y, width, height) = device.map_rectangle((
    clip.origin.x.0,
    clip.origin.y.0,
    clip.size.width.0,
    clip.size.height.0,
  ));
  common_rect(x, y, width, height)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::model::{PdfTextSegmentation, RectItem, TextItem, TextStyle};

  fn landscape_a4() -> CellRect {
    CellRect {
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 841.92,
      height_pt: 595.32,
    }
  }

  #[test]
  fn picture_page_margins_truncate_their_native_device_origin() {
    // Native EMR_BITBLT references from four page-margin controls. The
    // unchanged two-EMU worksheet origin cannot round the page margin up.
    for (phase, expected_x, expected_y) in [
      (0.03, 420.0, 600.0),
      (0.06, 420.0, 600.0),
      (0.09, 420.0, 600.0),
      (0.15, 421.0, 601.0),
    ] {
      let (x, y) = printer_page_origin(50.4 + phase, 72.0 + phase);
      assert!((x - expected_x * 0.12).abs() < 0.0001);
      assert!((y - expected_y * 0.12).abs() < 0.0001);
    }
    // Actual continuation-page FLOAT origins: the double-promotion path
    // incorrectly removed one complete printer pixel at these boundaries.
    for (phase, expected) in [(0.0, 780.0), (0.03, 780.0), (0.09, 780.0), (0.15, 781.0)] {
      let (_, y) = printer_page_origin(50.4, 93.6 + phase);
      assert!((y - expected * 0.12).abs() < 0.0001);
    }
    assert!((printer_page_origin(54.0, 111.6).1 - 111.6).abs() < 0.0001);
    assert_eq!(printer_page_origin(21.96, 54.0), (21.96, 54.0));
    assert_eq!(printer_page_origin(21.95, 54.0), (21.84, 54.0));
  }

  #[test]
  fn cosmetic_cell_border_matches_native_emf_lines_and_pdf_pen() {
    let page = landscape_a4();
    let device = PageCoordinates::for_standard_size(page.width_pt, page.height_pt).unwrap();
    for (vertical, coordinate, start, end, expected) in [
      (false, 1959, 271, 6756, [32.58, 235.19, 810.78, 235.19]),
      (true, 1642, 1845, 4457, [197.12, 221.51, 197.12, 534.876]),
    ] {
      let mut items = Vec::new();
      push_cosmetic_line(
        &mut items,
        &device,
        vertical,
        coordinate,
        start,
        end,
        [0, 0, 0],
      );
      let PageItem::Path(path) = &items[0] else {
        panic!("native cosmetic path");
      };
      let actual = [
        path.points[0].x.0,
        path.points[0].y.0,
        path.points[1].x.0,
        path.points[1].y.0,
      ];
      for (actual, expected) in actual.into_iter().zip(expected) {
        assert!((actual - expected).abs() < 0.005);
      }
      let stroke = path.stroke.as_ref().unwrap();
      assert_eq!(stroke.width, common::Pt(0.14));
      assert_eq!(stroke.cap, Some(common::StrokeCap::Square));
      assert_eq!(stroke.join, Some(common::StrokeJoin::Round));
    }
  }

  #[test]
  fn cosmetic_border_preserves_native_style_and_scale_counterexamples() {
    let page = landscape_a4();
    for (weight, pattern, compound, scale, expected) in [
      (1.0, BorderDashPattern::Solid, false, 1.0, 1),
      (1.0, BorderDashPattern::Solid, false, 0.95, 0),
      (1.0, BorderDashPattern::Solid, false, 0.45, 0),
      (1.0, BorderDashPattern::Solid, false, 1.5, 0),
      (2.0, BorderDashPattern::Solid, false, 1.0, 0),
      (3.0, BorderDashPattern::Solid, false, 1.0, 0),
      (1.0, BorderDashPattern::Dotted, false, 1.0, 0),
      (1.0, BorderDashPattern::Solid, true, 1.0, 0),
    ] {
      let border = crate::model::BorderStyle {
        width_pt: weight,
        dash_pattern: pattern,
        compound,
        ..Default::default()
      };
      // Native adjacent D:F cells have one continuous capped top line, even
      // when the owning border appears on multiple neighboring cells.
      let mut paints = (0..3)
        .map(|col| CellBorderPaint {
          rect: CellRect {
            x_pt: 24.0 + col as f32 * 24.0,
            y_pt: 60.0,
            width_pt: 24.0,
            height_pt: 12.0,
          },
          borders: super::super::super::styles::BorderRecord {
            top: Some(border),
            ..Default::default()
          },
          shear: None,
          clip: None,
        })
        .collect::<Vec<_>>();
      paints.push(paints[0]);
      let mut items = Vec::new();
      let device = PageCoordinates::for_standard_size(page.width_pt, page.height_pt);
      render_cosmetic_cell_borders(&mut items, &paints, scale, page, device);
      assert_eq!(
        items.len(),
        expected,
        "weight={weight} pattern={pattern:?} scale={scale}"
      );
    }
  }

  #[test]
  fn print_frame_rounds_pdf_operands_after_mapping_both_printer_edges() {
    let device = PageCoordinates::for_standard_size(595.32, 841.92).unwrap();
    let mut items = Vec::new();
    push_print_grid_band(&mut items, Some(&device), true, 423.72, 54.0, 713.76, 0.96);
    replay_grid_frame(&mut items, device, 841.92);
    let Some(PageItem::Rect(band)) = items.last() else {
      panic!("missing grid band")
    };
    assert_eq!(band.x_pt, 423.79);
    assert_eq!(band.width_pt, 0.96002);
    assert_eq!(band.height_pt, 659.86);
    assert!((841.92 - band.y_pt - band.height_pt - 128.06).abs() < 0.0001);
  }

  #[test]
  fn cell_border_replays_both_native_emf_endpoints() {
    // Native EMR_BITBLT: y=2589, height=8 printer dots. PDF playback gives
    // y=310.728 and height=0.984, independently of the authored border weight.
    let mut items = [PageItem::Rect(RectItem {
      x_pt: 32.52,
      y_pt: 310.68,
      width_pt: 778.32,
      height_pt: 0.96,
      fill_color: None,
      fill_opacity: 1.0,
      stroke: None,
      stroke_opacity: 1.0,
    })];
    let page = landscape_a4();
    let device = PageCoordinates::for_standard_size(page.width_pt, page.height_pt);
    replay_cell_paint(&mut items, device, &mut TextMetrics::new());
    let PageItem::Rect(rect) = &items[0] else {
      panic!("rectangle retained");
    };
    assert!((rect.y_pt - 310.728).abs() < 0.0001);
    assert!((rect.height_pt - 0.984).abs() < 0.0001);
  }

  #[test]
  fn cell_text_replays_printer_reference_without_scaling_the_font() {
    let style = TextStyle {
      font_family: Some("Arial".into()),
      font_size_pt: 9.0,
      bold: true,
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    let offset = metrics.baseline_offset_in_line_for_text("800", &style, 10.8);
    let mut items = [PageItem::Text(TextItem {
      x_pt: 353.212,
      y_pt: 232.2 - offset,
      line_height_pt: 10.8,
      drawingml_text_effect_anchor: None,
      paint_clip: None,
      page_culling_bounds: None,
      discard_if_horizontally_clipped: false,
      text: "800".into(),
      style: Box::new(style),
      rotation_center_pt: None,
      hyperlink_url: None,
      form_widget_id: None,
      paragraph_bidi: false,
      preserve_text_portion: false,
      pdf_text_segmentation: PdfTextSegmentation::Line,
      source_path: vec![7, 2],
    })];
    let page = landscape_a4();
    let device = PageCoordinates::for_standard_size(page.width_pt, page.height_pt);
    replay_cell_paint(&mut items, device, &mut metrics);
    let PageItem::Text(text) = &items[0] else {
      panic!("text retained");
    };
    assert!((text.x_pt - 353.208).abs() < 0.0001);
    assert!((text.y_pt + offset - 232.248).abs() < 0.0001);
    assert_eq!(text.style.font_size_pt, 9.0);
    assert_eq!(text.source_path, vec![7, 2]);
  }
}
