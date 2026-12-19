//! Right-angle clustered columns in an embedded BIFF chart.
use super::super::ChartPrintScale;
use super::{
  CellRect, ChartData, ExcelImport, LineItem, LineItemKind, PageItem, Paint, RgbColor,
  axis_number_format, cartesian, classic, frame_outline, linked_number_format, rgb, value,
};
use crate::pptx::chart::{
  ChartFrame, axis_value_ratio, word_chart_tick_label_width, worksheet_3d::ParallelColumns,
};
use crate::render::chart::{
  Chart3DView, axis_tick_values, format_chart_axis_number, format_chart_number,
};
use olecfsdk::xls::{Chart3DFlags, Chart3DRecord, ChartAxisOptionFlags, ChartBarRecord};

fn line(a: (f32, f32), b: (f32, f32), color: RgbColor, width_pt: f32) -> PageItem {
  PageItem::Line(LineItem {
    x1_pt: a.0,
    y1_pt: a.1,
    x2_pt: b.0,
    y2_pt: b.1,
    width_pt,
    color,
    kind: LineItemKind::Stroke,
  })
}

pub(super) fn draw(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  (view, bar): (Chart3DRecord, ChartBarRecord),
  rect: CellRect,
  worksheet: super::WorksheetChartPrint,
  raster_dpi: f32,
) {
  let chart = data.chart;
  let Some(scale) = data.scales[0] else { return };
  let print = ChartPrintScale(worksheet.scale);
  let frame = print.frame(rect);
  let count = data.categories.len();
  let style = &data.axis_style;
  let axis = &chart.axes[0];
  let code = axis_number_format(import, axis, &chart.series[0]);
  let ticks = axis_tick_values(scale)
    .into_iter()
    .map(|v| (v, format_chart_axis_number(v, code)))
    .collect::<Vec<_>>();
  let widest = ticks
    .iter()
    .map(|(_, t)| word_chart_tick_label_width(t, style, paint.metrics))
    .fold(0., f32::max);
  let metrics = paint.metrics.vertical_metrics_for_text("Mg", style);
  let line_height = crate::pptx::chart::word_chart_natural_line_height(metrics);
  // Excel reserves the axis text on the unprojected plot. The parallel
  // camera fits the entire box, including the rear wall, into that space.
  let tick_gap = line_height * 0.76;
  let bounds = classic::plot_bounds(frame, widest, line_height, 0., 0.);
  let plot = ChartFrame {
    x_pt: bounds.left,
    y_pt: bounds.top,
    width_pt: bounds.width,
    height_pt: bounds.height,
  };
  if plot.width_pt <= 0. || plot.height_pt <= 0. || count == 0 {
    return;
  }
  let ratio = f32::from(view.height_percent);
  let auto = view.flags.contains(Chart3DFlags::AUTO_SCALING)
    || chart.height_percent == Some(f64::from(ratio));
  let camera = Chart3DView {
    rotate_x_deg: f32::from(view.elevation),
    rotate_y_deg: f32::from(view.rotation),
    right_angle_axes: true,
    height_percent: ratio,
    height_percent_is_explicit: !auto,
    depth_percent: f32::from(view.depth_percent),
    depth_percent_is_explicit: true,
    ..Default::default()
  };
  let n = chart.series.len() as f32;
  let gap = f32::from(view.gap_percent).clamp(0., 500.) / 100.;
  let span = n + f32::from(bar.category_space).clamp(0., 500.) / 100.;
  let mut volume = ParallelColumns::new(plot, camera, (1. + gap) / span / count as f32);
  let x = plot.x_pt;
  let y = plot.y_pt;
  let w = plot.width_pt;
  let h = plot.height_pt;
  let pitch = w / count as f32;
  let at = |v| {
    let t = axis_value_ratio(v, scale) as f32;
    y + h * if scale.reversed { t } else { 1. - t }
  };
  let base = volume.project(x, y + h, 0.);
  let axis_color = super::super::XLSX_CLASSIC_CHART_BORDER;
  let pen = |line: Option<olecfsdk::xls::ChartLineFormatRecord>| {
    let (color, width) = if chart.layout.is_some() {
      (axis_color, 0.75)
    } else {
      cartesian::outline(line, 0.75).unwrap_or((axis_color, 0.75))
    };
    crate::common::Stroke {
      width: crate::common::Pt(width),
      color: super::super::common_rgb(color, 1.),
      ..Default::default()
    }
  };
  let axes = pen(None);
  let center_offset = metrics.directwrite_baseline_offset_pt - line_height * 0.5;
  let mut layer = Paint {
    items: Vec::new(),
    metrics: paint.metrics,
  };
  cartesian::rectangle(
    &mut layer,
    [frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt],
    Some(rgb(0xffffff)),
    frame_outline(chart),
  );
  let mut captions = Paint {
    items: Vec::new(),
    metrics: layer.metrics,
  };
  if let Some(line) = axis.surface_outline.filter(|f| f.line_style != 5) {
    volume.floor(&pen(Some(line)));
  }
  for (v, text) in ticks {
    let height = at(v);
    let a = volume.project(x, height, 0.);
    if let Some(line) = axis.gridlines.filter(|line| line.line_style != 5) {
      volume.gridline(height, &pen(Some(line)));
    }
    captions.text(a.0 - tick_gap, a.1 + center_offset, 1., &text, style);
  }
  let every = chart
    .category_options
    .filter(|a| a.flags.contains(ChartAxisOptionFlags::IS_DATE))
    .map_or(1, |a| a.major_unit_value.max(1) as usize);
  let zero = at(0.);
  volume.axis(&[(x, zero, 1.), (x + w, zero, 1.)], &axes);
  if let Some(ticks) = chart.horizontal.ticks {
    for index in 0..=count {
      let major = index % every == 0;
      let (kind, length) = if major && ticks.major_tick_type != 0 {
        (ticks.major_tick_type, 0.26 * line_height)
      } else {
        (ticks.minor_tick_type, 0.20 * line_height)
      };
      if kind != 0 {
        let (mut x, y) = volume.project(x + pitch * index as f32, zero, 0.);
        if index > 0 && index < count {
          x = super::printer(x)
        }
        captions.items.push(line(
          (x, if kind & 1 != 0 { y - length } else { y }),
          (x, if kind & 2 != 0 { y + length } else { y }),
          axis_color,
          0.75,
        ));
      }
    }
  }
  let front = 0.5 * gap / (gap + 1.);
  let width = pitch / span;
  let baseline = base.1 + line_height + 3.75;
  for (index, category) in data.categories.iter().enumerate() {
    let center = x + pitch * (index as f32 + 0.5);
    if index % every == 0 {
      captions.text(
        volume.project(center, y, 0.).0,
        baseline,
        0.5,
        category,
        style,
      );
    }
    for (slot, series) in chart.series.iter().enumerate() {
      let point = index as u16;
      let Some(v) = value(import, series, point) else {
        continue;
      };
      let x = center + width * (slot as f32 - n * 0.5);
      let end = at(v);
      let color = classic::classic_color(slot, chart.series.len()).unwrap_or(axis_color);
      if end != zero {
        volume.box_marker((x, zero), (x + width, end), gap, color)
      }
      if series.style.shows_value() {
        let code = linked_number_format(import, series, 1, point, None);
        let label = format_chart_number(v, code);
        let (lx, ly) = volume.project(x + width * 0.5, end, front);
        let distance = line_height * 0.5 + 4.5;
        let offset = if end <= zero { -distance } else { distance };
        captions.text(lx, ly + offset + center_offset, 0.5, &label, style);
      }
    }
  }
  // The projected columns occlude the rear axis. The front axis in
  // turn occludes the columns where the values cross zero.
  volume.axis(&[(x, y, 0.), (x, y + h, 0.)], &axes);
  volume.axis(&[(x, zero, 0.), (x + w, zero, 0.)], &axes);
  layer.items.extend(volume.finish(worksheet, raster_dpi));
  layer.items.extend(captions.items);
  paint.items.extend(print.compose(layer.items, None));
}
