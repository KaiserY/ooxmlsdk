//! Excel reserves the same physical line boxes above and below a waterfall.
//! Keep their advances independent of the drawing anchor and title outline.
use super::{
  Appearance, AxisScale, OFFICE_FIXED_CHART_EDGE_GRID_PHASE_PT as HALF_DOT, PageItem, PlotRect,
  TextMetrics, TextStyle, WORKSHEET_PLOT_INSET, WORKSHEET_TEXT_INSET, WORKSHEET_TICK_GUTTER,
  WaterfallBar, axis_title, axis_title_offset_points, category_axis, cx, format_chart_number,
  push_centered_rotated_text, push_text_at_baseline, reserve_side, snap_office_chart_edge,
  value_axis, wrap_chart_text,
};
use crate::units::quantize_points_to_office_print_grid as snap;

pub(super) fn bands(
  mut frame: PlotRect,
  chart: &cx::ChartSpace,
  appearance: &Appearance,
) -> (PlotRect, Option<PlotRect>, Option<PlotRect>) {
  let title = chart.chart.chart_title.as_deref().map(|title| {
    let side = title.pos.unwrap_or(cx::SidePos::T);
    let width = match side {
      cx::SidePos::T | cx::SidePos::B => appearance.title_style.font_size_pt * 1.49,
      _ => frame.width * 0.14,
    };
    reserve_side(
      &mut frame,
      side,
      width,
      title.overlay.is_some_and(|o| o.as_bool()),
    )
  });
  let legend = chart.chart.legend.as_deref().map(|legend| {
    let side = legend.pos.unwrap_or(cx::SidePos::R);
    let size = appearance.label_style.font_size_pt;
    let width = if matches!(side, cx::SidePos::T | cx::SidePos::B) {
      size * 3.2
    } else {
      frame.width * 0.18
    };
    let mut slot = reserve_side(
      &mut frame,
      side,
      width,
      legend.overlay.is_some_and(|o| o.as_bool()),
    );
    // The legend's marker and text share an optical center inset from the outside edge.
    slot.y += match side {
      cx::SidePos::B => -size * 0.625,
      cx::SidePos::T => size * 0.30,
      _ => 0.0,
    };
    slot
  });
  (frame, title, legend)
}

pub(super) fn plot(
  items: &mut Vec<PageItem>,
  frame: PlotRect,
  scale: AxisScale,
  chart: &cx::ChartSpace,
  appearance: &Appearance,
  language: Option<&str>,
) -> PlotRect {
  let mut metrics = TextMetrics::new();
  let style = &appearance.label_style;
  let label_line = snap(
    metrics
      .vertical_metrics_for_text("Mg", style)
      .line_height_pt(),
  );
  let axis_style = &appearance.axis_title_style;
  let title_line = snap(
    metrics
      .vertical_metrics_for_text("Mg", axis_style)
      .line_height_pt(),
  );
  let axis = value_axis(chart);
  let category_title = category_axis(chart).is_some_and(|axis| axis.axis_title.is_some());
  let top =
    snap_office_chart_edge(frame.y + WORKSHEET_TEXT_INSET + label_line * 0.5 + 3.0 * HALF_DOT);
  let bottom = snap_office_chart_edge(
    frame.y + frame.height
      - 12.0
      - label_line
      - if category_title {
        title_line + WORKSHEET_PLOT_INSET - 2.0 * HALF_DOT
      } else {
        0.0
      },
  );
  let height = (bottom - top).max(1.0);
  let mut left = frame.x + WORKSHEET_TEXT_INSET;
  let visible = axis.is_none_or(|a| !a.hidden.is_some_and(|v| v.as_bool()));
  if visible && let Some(title) = axis_title(axis.and_then(|a| a.axis_title.as_deref()), language) {
    let (dx, dy) = axis_title_offset_points(axis.and_then(|a| a.axis_title.as_deref()));
    let mut style = axis_style.clone();
    style.rotation_deg = -90.0;
    let available = (height - 2.0 * WORKSHEET_PLOT_INSET).max(style.font_size_pt * 2.0);
    let lines = wrap_chart_text(&title, available, &style, &mut metrics);
    let count = lines.len();
    for (index, line) in lines.into_iter().enumerate() {
      let width = metrics.measure_text(&line, &style);
      push_centered_rotated_text(
        items,
        (
          left + WORKSHEET_PLOT_INSET + index as f32 * title_line + dx,
          top + height * 0.5 + dy,
        ),
        width,
        line,
        style.clone(),
        0.0,
      );
    }
    left += count as f32 * title_line + WORKSHEET_PLOT_INSET;
  }
  if visible && axis.is_none_or(|a| a.tick_labels.is_some()) {
    let format = axis
      .and_then(|a| a.number_format.as_ref())
      .map(|format| format.format_code.as_str());
    let widest = (0..100)
      .map(|index| scale.minimum + f64::from(index) * scale.major)
      .take_while(|value| *value <= scale.maximum + scale.major * 0.001)
      .map(|value| metrics.measure_text(&format_chart_number(value / scale.divisor, format), style))
      .fold(0.0, f32::max);
    left += WORKSHEET_TICK_GUTTER - WORKSHEET_TEXT_INSET + widest;
  }
  let x = snap_office_chart_edge(left);
  PlotRect {
    x,
    y: top,
    width: (frame.x + frame.width - WORKSHEET_PLOT_INSET - x).max(1.0),
    height,
  }
}

pub(super) fn category_labels(
  items: &mut Vec<PageItem>,
  plot: PlotRect,
  categories: &[String],
  axis: Option<&cx::Axis>,
  appearance: &Appearance,
  language: Option<&str>,
) {
  let mut metrics = TextMetrics::new();
  let style = &appearance.label_style;
  let mut baseline = plot.y + plot.height + WORKSHEET_PLOT_INSET + style.font_size_pt * 0.94;
  if axis.is_none_or(|a| a.tick_labels.is_some()) && !categories.is_empty() {
    let slot = plot.width / categories.len() as f32;
    for (index, category) in categories.iter().enumerate() {
      let x = plot.x + slot * (index as f32 + 0.5) - metrics.measure_text(category, style) * 0.5;
      push_text_at_baseline(items, (x, baseline), category.clone(), style, &mut metrics);
    }
    baseline += metrics
      .vertical_metrics_for_text("Mg", style)
      .line_height_pt()
      + WORKSHEET_PLOT_INSET
      - HALF_DOT;
  }
  let source = axis.and_then(|a| a.axis_title.as_deref());
  if let Some(title) = axis_title(source, language) {
    let (dx, dy) = axis_title_offset_points(source);
    let style = &appearance.axis_title_style;
    let x = plot.x + (plot.width - metrics.measure_text(&title, style)) * 0.5 + dx;
    push_text_at_baseline(items, (x, baseline + dy), title, style, &mut metrics);
  }
}

// The printer fills the interior of the pen rectangle. Adjacent points
// share an edge even when the authored gap is zero.
pub(super) fn fill_bounds(bounds: PlotRect) -> PlotRect {
  let x = snap(bounds.x + HALF_DOT);
  let y = snap(bounds.y + HALF_DOT);
  PlotRect {
    x,
    y,
    width: (snap(bounds.x + bounds.width - HALF_DOT) - x).max(2.0 * HALF_DOT),
    height: (snap(bounds.y + bounds.height - HALF_DOT) - y).max(2.0 * HALF_DOT),
  }
}

fn value_offset(scale: AxisScale, plot: PlotRect, value: f64) -> f32 {
  let fraction =
    ((scale.maximum - value) / (scale.maximum - scale.minimum).max(f64::EPSILON)) as f32;
  fraction * plot.height
}

pub(super) fn point_y(scale: AxisScale, plot: PlotRect, value: f64) -> f32 {
  let step = super::OFFICE_FIXED_CHART_EDGE_GRID_PT;
  let steps = value_offset(scale, plot, value) / step;
  plot.y + (steps + f32::EPSILON * steps.abs()).floor() * step
}

pub(super) fn outside_label(
  items: &mut Vec<PageItem>,
  (scale, data_plot): (AxisScale, PlotRect),
  bar: &WaterfallBar,
  center: f32,
  mut label: String,
  style: &TextStyle,
  metrics: &mut TextMetrics,
) {
  let font = style.font_size_pt;
  // Caption baselines follow the continuous value axis before the
  // bar edges are quantized to the fixed-output pen grid.
  let edge = data_plot.y + value_offset(scale, data_plot, bar.end);
  let baseline = if bar.end >= bar.start {
    edge - font * 0.28
  } else {
    (edge + font * 0.95).min(data_plot.y + data_plot.height - font * 0.16)
  };
  let mut origin = center - metrics.measure_text(&label, style) * 0.5;
  // Excel emits the sign as a distinct text run. Each run is
  // independently retained at the printable page boundary.

  if label.starts_with('-') && label.len() > 1 {
    push_text_at_baseline(items, (origin, baseline), "-".into(), style, metrics);
    origin += metrics.measure_text("-", style);
    label.remove(0);
  }
  push_text_at_baseline(items, (origin, baseline), label, style, metrics);
}
