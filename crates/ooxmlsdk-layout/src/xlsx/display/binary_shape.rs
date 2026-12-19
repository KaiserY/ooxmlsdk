//! The TxO in a worksheet note and a chart overlay uses the same font
//! runs. A worksheet note can also resize its frame on the print device.
use super::{
  BorderStyle, CalcPrintPage, CellRect, DrawingAreaRenderLayout, ExcelImport, LineItem,
  LineItemKind, PageItem, RectItem, RgbColor, TextMetrics, common, common_point, common_rect,
  common_rgb, monochrome, xlsx_rich_text_run_style,
};
use crate::pptx::chart::{ChartLabelWrapping, chart_text_line_ranges, push_chart_text_at_baseline};
use crate::units::quantize_points_to_office_print_grid as printer;
use crate::xlsx::workbook::SharedStringRun;

pub(super) enum Frame {
  Chart,
  Note { auto_size: bool },
}

pub(super) fn push_text(
  items: &mut Vec<PageItem>,
  metrics: &mut TextMetrics,
  import: &ExcelImport,
  runs: &[SharedStringRun],
  mut rect: CellRect,
  scale: f32,
  frame: Frame,
) -> CellRect {
  let auto_size = matches!(frame, Frame::Note { auto_size: true });
  let (inset, top_inset) = match frame {
    Frame::Chart => (3.6, 1.4),
    Frame::Note { .. } => (printer(3.6 * scale).max(1.8), 1.2),
  };
  let mut base = import.styles.default_font_text_style();
  base.font_size_pt *= scale;
  let mut text = String::new();
  let mut styles = Vec::new();
  for run in runs {
    let start = text.len();
    text.push_str(&run.text);
    let style = xlsx_rich_text_run_style(&base, run, scale);
    styles.push((start..text.len(), style));
  }
  // Wrap the complete paragraph before intersecting visual lines with
  // the original runs. A font change need not be a word boundary.
  let mut top = rect.y_pt + top_inset;
  let mut offset = 0;
  let mut width = 0.0_f32;
  for para in text.split('\n') {
    let fragments = |range: std::ops::Range<usize>| {
      styles.iter().filter_map(move |(run, style)| {
        let start = run.start.max(offset + range.start);
        let end = run.end.min(offset + range.end);
        (end > start).then_some((start..end, style))
      })
    };
    let (lines, _) = chart_text_line_ranges(
      para.trim_end_matches('\r'),
      if auto_size {
        f32::MAX
      } else {
        (rect.width_pt - inset).max(1.)
      },
      ChartLabelWrapping {
        preserve_split_whitespace: true,
        ..Default::default()
      },
      |range| {
        fragments(range)
          .map(|(r, s)| metrics.measure_text(&text[r], s))
          .sum()
      },
    );
    for range in lines {
      let size = fragments(range.clone())
        .map(|(_, s)| s.font_size_pt)
        .reduce(f32::max)
        .unwrap_or(base.font_size_pt);
      let mut left = rect.x_pt + inset;
      let baseline = match frame {
        Frame::Chart => top + 1.1 * size,
        Frame::Note { .. } => printer(top + size),
      };
      for (r, style) in fragments(range) {
        let span = &text[r];
        let device = match frame {
          Frame::Chart => None,
          Frame::Note { .. } => super::fixed_output_gdi_cell_text_style(span, style, metrics),
        };
        let (style, width) = device.as_ref().map_or_else(
          || (style, metrics.measure_text(span, style)),
          |(font, advance)| (font, *advance),
        );
        push_chart_text_at_baseline(items, (left, baseline), span, style, metrics);
        left += width;
      }
      width = width.max(left - rect.x_pt + inset);
      top += 1.3 * size;
    }
    offset += para.len() + 1;
  }
  if auto_size {
    rect.width_pt = printer(width);
    rect.height_pt = printer(top - rect.y_pt + top_inset);
  }
  rect
}

pub(super) fn push_notes(
  items: &mut Vec<PageItem>,
  import: &ExcelImport,
  page: &CalcPrintPage<'_>,
  setup: super::PageSetup,
  layout: DrawingAreaRenderLayout,
  metrics: &mut TextMetrics,
) {
  let sheet = page.sheet;
  if sheet.resources.binary_notes.is_empty() {
    return;
  }
  let scale = layout.zoom_scale;
  let device = super::PageCoordinates::for_standard_size(setup.width_pt, setup.height_pt);
  let transform = layout.fixed_output_drawing_page_transform(page, true);
  let position = |c: u16, dx: u16, r: u16, dy: u16| {
    let marker = sheet.binary_drawing_marker(c, dx, r, dy);
    let (x, y) = sheet.fixed_output_drawing_marker_position_pt(&marker, scale);
    (printer(x), printer(y))
  };
  for note in &sheet.resources.binary_notes {
    let [col1, dx1, row1, dy1, col2, dx2, row2, dy2] = note.anchor;
    let (x, y) = position(col1, dx1, row1, dy1);
    let (end_x, end_y) = position(col2, dx2, row2, dy2);
    let rect = transform.rect_from_xywh(x, y, end_x - x, end_y - y);
    let mut text = Vec::new();
    let frame = push_text(
      &mut text,
      metrics,
      import,
      &note.runs,
      rect,
      scale,
      Frame::Note {
        auto_size: note.auto_size,
      },
    );
    if frame.width_pt <= 0. || frame.height_pt <= 0. {
      continue;
    }
    let target = transform.rect_from_xywh(
      sheet.fixed_output_column_offset_pt(note.cell.col + 1, scale),
      sheet.fixed_output_row_offset_pt(note.cell.row, scale),
      0.,
      0.,
    );
    let x = target.x_pt.clamp(frame.x_pt, frame.x_pt + frame.width_pt);
    leader(
      items,
      (x, frame.y_pt),
      (target.x_pt, target.y_pt),
      scale,
      Leader::Note,
    );
    let mut box_item = RectItem {
      x_pt: frame.x_pt,
      y_pt: frame.y_pt,
      width_pt: frame.width_pt,
      height_pt: frame.height_pt,
      fill_color: Some(note.fill),
      fill_opacity: 1.,
      stroke: Some(BorderStyle {
        width_pt: 0.75 * scale,
        color: RgbColor::default(),
        ..Default::default()
      }),
      stroke_opacity: 1.,
    };
    if note.shadow {
      let offset = printer(2. * scale);
      items.push(PageItem::Rect(RectItem {
        x_pt: frame.x_pt + offset,
        y_pt: frame.y_pt + offset,
        fill_color: Some(RgbColor::default()),
        stroke: None,
        ..box_item
      }));
    }
    if page.page_settings.black_and_white {
      box_item.fill_color = Some(RgbColor {
        r: 255,
        g: 255,
        b: 255,
      });
      monochrome::paint_drawing(&mut text, monochrome::Drawing::Text);
    }
    items.push(PageItem::Rect(box_item));
    // The box is a drawing primitive. Its TxO baselines are GDI string
    // origins and replay through the same page viewport as cell labels.
    super::fixed_output_device::replay_cell_paint(&mut text, device, metrics);
    items.extend(text);
  }
}

pub(super) fn push_circular_trace(
  items: &mut Vec<PageItem>,
  page: &CalcPrintPage<'_>,
  layout: DrawingAreaRenderLayout,
) {
  let sheet = page.sheet;
  let trace = &sheet.resources.circular_trace;
  if trace.is_empty() {
    return;
  }
  let scale = layout.zoom_scale;
  let transform = layout.fixed_output_drawing_page_transform(page, true);
  let anchor = |&address| {
    let point = transform.rect(sheet.trace_anchor(address, scale));
    (printer(point.x_pt), printer(point.y_pt))
  };
  let color = if page.page_settings.black_and_white {
    RgbColor::default()
  } else {
    RgbColor { r: 0, g: 0, b: 255 }
  };
  // Each arrow runs from the formula to its precedent, closing the loop.
  for (a, b) in trace.iter().zip(trace.iter().cycle().skip(1)) {
    leader(items, anchor(a), anchor(b), scale, Leader::Trace(color));
  }
}

enum Leader {
  Note,
  Trace(RgbColor),
}

fn leader(
  items: &mut Vec<PageItem>,
  start: (f32, f32),
  (x, y): (f32, f32),
  scale: f32,
  kind: Leader,
) {
  let (dx, dy) = (start.0 - x, start.1 - y);
  let length = dx.hypot(dy);
  if length <= f32::EPSILON {
    return;
  }
  let size = (6. * scale).min(length);
  let (u, v) = (dx * size / length, dy * size / length);
  let (color, pen, aspect, trim) = match kind {
    Leader::Note => (RgbColor::default(), 0.3, 0.5, 0.),
    Leader::Trace(color) => {
      use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart::MarkerStyleValues;
      let g = crate::pptx::chart::chart_marker_geometry(
        MarkerStyleValues::Circle,
        start.0,
        start.1,
        4. * scale,
        true,
      );
      items.push(PageItem::Path(common::PathItem {
        bounds: g.bounds,
        points: g.points,
        commands: g.commands,
        closed: g.closed,
        fill: common::Fill::Solid(common_rgb(color, 1.)),
        stroke: None,
      }));
      (color, 0.75, 1. / 3., 5. / 6.)
    }
  };
  items.push(PageItem::Line(LineItem {
    x1_pt: start.0,
    y1_pt: start.1,
    x2_pt: x + trim * u,
    y2_pt: y + trim * v,
    color,
    width_pt: pen * scale,
    kind: LineItemKind::Stroke,
  }));
  items.push(PageItem::Path(common::PathItem {
    bounds: common_rect(x - size, y - size, size * 2., size * 2.),
    points: vec![
      common_point(x, y),
      common_point(x + u - v * aspect, y + v + u * aspect),
      common_point(x + u + v * aspect, y + v - u * aspect),
    ],
    commands: Vec::new(),
    closed: true,
    fill: common::Fill::Solid(common_rgb(color, 1.)),
    stroke: None,
  }));
}
