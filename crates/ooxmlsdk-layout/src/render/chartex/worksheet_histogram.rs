use super::{
  Appearance, ChartExRenderOptions, ChartExTheme, PageItem, PlotRect, RgbColor, SeriesModel,
  TextMetrics, TextStyle, apply_chartex_text_properties, apply_style_text, axis_scale_with_profile,
  category_axis, cs, cx, format_chart_number, histogram_bin_labels_with, histogram_bins,
  nice_number_125, parse_axis_number, push_chart_axis_line, push_gradient_or_solid_rect,
  push_text_at_baseline, push_worksheet_chart_title, rect, resolve_axis_stroke,
  resolve_cs_axis_stroke, series_binning, series_color_override, value_axis,
  worksheet_chart_title_band, worksheet_series_legend_name, wrap_chart_text,
};
use crate::common::Stroke;
use crate::units::quantize_points_to_office_print_grid as snap;

const AXIS_FONT_SIZE: f32 = 8.0;
const LEGEND_FONT_SIZE: f32 = 9.0;
const LEGEND_KEY: f32 = 7.08;
const LEGEND_KEY_GAP: f32 = 3.84;
const PLOT_TOP: f32 = 10.08;
const PLOT_BOTTOM: f32 = 21.12;
const PLOT_RIGHT: f32 = 6.6;
const AXIS_TEXT_GAP: f32 = 6.6;

pub(super) fn lower(
  items: &mut Vec<PageItem>,
  frame: PlotRect,
  series: &SeriesModel<'_>,
  chart: &cx::ChartSpace,
  appearance: &Appearance,
  title: Option<&str>,
  options: &ChartExRenderOptions<'_>,
) -> bool {
  let Some(binning) = series_binning(series.source) else {
    return false;
  };
  let title_source = chart.chart.chart_title.as_deref();
  if title_source.is_some_and(|title| {
    title.pos.unwrap_or(cx::SidePos::T) != cx::SidePos::T
      || title.align.unwrap_or(cx::PosAlign::Ctr) != cx::PosAlign::Ctr
  }) {
    return false;
  }
  let category_axis = category_axis(chart);
  let value_axis = value_axis(chart);
  if [category_axis, value_axis]
    .into_iter()
    .flatten()
    .any(|axis| axis.axis_title.is_some())
  {
    return false;
  }
  let bins = histogram_bins(series.values.iter().copied().flatten(), Some(binning));
  if bins.is_empty() {
    return false;
  }

  let category_format = axis_format(category_axis);
  let tick_format = category_format
    .filter(|code| !crate::render::chart::is_general_chart_number_format(code))
    .or_else(|| axis_format(value_axis));
  let scale = axis_scale_with_profile(
    bins.iter().map(|bin| bin.count as f64),
    value_axis,
    10.0,
    nice_number_125,
  );
  let chart_style = options.resources.chart_styles.first();
  let (category_style, value_style) = axis_styles(appearance, chart_style);
  let default_axis = chart_style
    .and_then(|style| style.category_axis.shape_properties.as_deref())
    .and_then(|shape| resolve_cs_axis_stroke(shape, appearance.theme, None))
    .filter(|stroke| stroke.width.0 > 0.0);
  let (axis_pen_top, axis_pen_bottom) = if default_axis.is_some() {
    (0.24, 0.66)
  } else {
    (0.0, 0.0)
  };
  let title_band = worksheet_chart_title_band(title_source, appearance.title_style.font_size_pt);
  // The automatic plot bands follow the style's axis font sizes and the
  // default pen allowance. Direct stroke overrides retain those bands.
  let value_font_delta = value_style.font_size_pt - snap(AXIS_FONT_SIZE);
  let category_font_delta = category_style.font_size_pt - snap(AXIS_FONT_SIZE);
  let mut top = frame.y + PLOT_TOP + title_band + 0.60 * value_font_delta + axis_pen_top;
  let mut bottom =
    frame.y + frame.height - PLOT_BOTTOM - 1.25 * category_font_delta - axis_pen_bottom;
  let value_visible = axis_visible(value_axis);
  let category_visible = axis_visible(category_axis);
  let wants_value_labels =
    value_visible && value_axis.is_none_or(|axis| axis.tick_labels.is_some());
  let show_value_labels = wants_value_labels && bottom - top >= 6.0 * value_style.font_size_pt;
  if wants_value_labels && !show_value_labels {
    top -= 0.5 * value_style.font_size_pt;
  }
  let show_category_labels =
    category_visible && category_axis.is_none_or(|axis| axis.tick_labels.is_some());
  let mut metrics = TextMetrics::new();
  let ticks = (0..100)
    .map(|index| scale.minimum + index as f64 * scale.major)
    .take_while(|value| *value <= scale.maximum + scale.major * 0.001)
    .map(|value| {
      (
        value,
        format_chart_number(value / scale.divisor, tick_format),
      )
    })
    .collect::<Vec<_>>();
  let tick_width = if show_value_labels {
    ticks
      .iter()
      .map(|(_, label)| metrics.measure_text(label, &value_style))
      .fold(0.0, f32::max)
  } else {
    0.0
  };
  let legend = chart.chart.legend.as_deref().map(|legend| {
    HistogramLegend::measure(
      legend,
      series,
      frame.width,
      appearance,
      options.ui_language,
      &mut metrics,
    )
  });
  let mut left = frame.x + 12.0 + tick_width;
  let mut right = frame.x + frame.width - PLOT_RIGHT;
  if let Some(legend) = legend.as_ref().filter(|legend| !legend.overlay) {
    match legend.side {
      cx::SidePos::L => left += legend.band(),
      cx::SidePos::R => right -= legend.band(),
      cx::SidePos::T => top += legend.band(),
      cx::SidePos::B => bottom -= legend.band(),
    }
  }
  let (left, right, top, bottom) = (snap(left), snap(right), snap(top), snap(bottom));
  if right <= left || bottom <= top {
    return false;
  }
  let slot = (right - left) / bins.len() as f32;
  let category_lines = if show_category_labels {
    histogram_bin_labels_with(&bins, Some(binning), |_, value| {
      format_chart_number(value, category_format)
    })
    .into_iter()
    .map(|label| wrap_chart_text(&label, slot, &category_style, &mut metrics))
    .collect::<Vec<_>>()
  } else {
    Vec::new()
  };
  let category_advance = metrics
    .line_vertical_metrics_for_text("Mg", &category_style)
    .line_height_pt();
  let additional_lines = category_lines
    .iter()
    .map(Vec::len)
    .max()
    .unwrap_or(1)
    .saturating_sub(1);
  // Keep the ordinary label baseline and reserve room above it for wraps.
  let category_baseline = bottom + 14.11 + 0.93 * category_font_delta;
  let bottom = snap(bottom - additional_lines as f32 * category_advance);
  if bottom <= top {
    return false;
  }
  let plot = PlotRect {
    x: left,
    y: top,
    width: right - left,
    height: bottom - top,
  };

  if appearance.plot_fill.is_some() || appearance.plot_gradient.is_some() {
    push_gradient_or_solid_rect(
      items,
      plot,
      appearance.plot_fill.unwrap_or(appearance.chart_fill),
      appearance.plot_gradient.as_ref(),
      appearance.theme,
      None,
      crate::common::GradientInterpolation::PowerPointGammaSigma,
      None,
    );
  }
  let default_grid = chart_style
    .and_then(|style| style.gridline_major.shape_properties.as_deref())
    .and_then(|shape| resolve_cs_axis_stroke(shape, appearance.theme, None))
    .filter(|stroke| stroke.width.0 > 0.0);
  let grid = value_axis
    .filter(|_| value_visible)
    .and_then(|axis| axis.major_gridlines_gridlines.as_deref())
    .and_then(|grid| {
      axis_stroke(
        grid.shape_properties.as_deref(),
        default_grid.as_ref(),
        appearance.theme,
      )
    });
  if let Some(stroke) = grid.as_ref() {
    for (value, _) in ticks.iter().skip(1) {
      let y = scale.y(plot, *value);
      push_chart_axis_line(items, (left, y), (right, y), stroke);
    }
  }

  let primary_color = appearance.point_color(series.source_index, series.count());
  let zero = scale.y(plot, 0.0_f64.clamp(scale.minimum, scale.maximum));
  let half_gap = 0.5 * slot * gap_fraction(category_axis);
  for (index, bin) in bins.iter().enumerate() {
    let upper = scale.y(plot, (bin.count as f64).clamp(scale.minimum, scale.maximum));
    let start = snap(left + index as f32 * slot + half_gap);
    let margin = if half_gap == 0.0 && index + 1 < bins.len() {
      0.12
    } else {
      0.0
    };
    let end = snap(left + (index + 1) as f32 * slot - half_gap) - margin;
    if upper < zero && end > start {
      items.push(rect(
        start,
        upper,
        end - start,
        zero - upper,
        Some(series_color_override(
          series,
          index,
          appearance,
          primary_color,
        )),
        None,
      ));
    }
  }

  if let Some(stroke) = value_axis.filter(|_| value_visible).and_then(|axis| {
    axis_stroke(
      axis.shape_properties.as_deref(),
      default_axis.as_ref(),
      appearance.theme,
    )
  }) {
    push_chart_axis_line(items, (left, top), (left, bottom), &stroke);
  }
  if let Some(stroke) = category_axis.filter(|_| category_visible).and_then(|axis| {
    axis_stroke(
      axis.shape_properties.as_deref(),
      default_axis.as_ref(),
      appearance.theme,
    )
  }) {
    push_chart_axis_line(items, (left, zero), (right, zero), &stroke);
  }

  for (index, lines) in category_lines.into_iter().enumerate() {
    let center = left + (index as f32 + 0.5) * slot;
    let last = lines.len().saturating_sub(1);
    for (line_index, line) in lines.into_iter().enumerate() {
      let x = center - metrics.measure_text(&line, &category_style) * 0.5;
      let baseline = category_baseline - (last - line_index) as f32 * category_advance;
      push_text_at_baseline(items, (x, baseline), line, &category_style, &mut metrics);
    }
  }
  if show_value_labels {
    let baseline_offset = if default_axis.is_some() {
      value_style.font_size_pt / 3.0
    } else {
      3.0
    };
    for (value, label) in ticks {
      let x = left - AXIS_TEXT_GAP - metrics.measure_text(&label, &value_style);
      let baseline = scale.y(plot, value) + baseline_offset;
      push_text_at_baseline(items, (x, baseline), label, &value_style, &mut metrics);
    }
  }
  if let Some(title) = title.filter(|text| !text.is_empty()) {
    push_worksheet_chart_title(
      items,
      frame,
      None,
      title,
      &appearance.title_style,
      &mut metrics,
    );
  }
  if let Some(legend) = legend {
    legend.paint(items, frame, primary_color, &mut metrics);
  }
  true
}

fn axis_format(axis: Option<&cx::Axis>) -> Option<&str> {
  axis
    .and_then(|axis| axis.number_format.as_ref())
    .map(|format| format.format_code.as_str())
}

fn axis_visible(axis: Option<&cx::Axis>) -> bool {
  !axis
    .and_then(|axis| axis.hidden)
    .is_some_and(|hidden| hidden.as_bool())
}

fn axis_stroke(
  shape: Option<&cx::ShapeProperties>,
  inherited: Option<&Stroke<'static>>,
  theme: ChartExTheme,
) -> Option<Stroke<'static>> {
  match shape.and_then(|shape| shape.outline.as_deref()) {
    Some(outline) => {
      resolve_axis_stroke(outline, theme, None).filter(|stroke| stroke.width.0 > 0.0)
    }
    None => inherited.cloned(),
  }
}

fn axis_styles(appearance: &Appearance, style: Option<&cs::ChartStyle>) -> (TextStyle, TextStyle) {
  let mut category = appearance.label_style.clone();
  category.font_size_pt = AXIS_FONT_SIZE;
  let mut value = category.clone();
  if let Some(style) = style {
    apply_style_text(
      &mut category,
      style
        .category_axis
        .text_character_properties_type
        .as_deref(),
      &style.category_axis.font_reference,
      appearance.theme,
    );
    apply_style_text(
      &mut value,
      style.value_axis.text_character_properties_type.as_deref(),
      &style.value_axis.font_reference,
      appearance.theme,
    );
  }
  category.font_size_pt = snap(category.font_size_pt);
  value.font_size_pt = snap(value.font_size_pt);
  (category, value)
}

fn gap_fraction(axis: Option<&cx::Axis>) -> f32 {
  let Some(cx::AxisChoice::CategoryAxisScaling(scaling)) =
    axis.and_then(|axis| axis.axis_choice.as_ref())
  else {
    return 0.0;
  };
  scaling
    .gap_width
    .as_deref()
    .and_then(parse_axis_number)
    .filter(|ratio| ratio.is_finite() && *ratio >= 0.0)
    .map_or(0.0, |ratio| (ratio / (1.0 + ratio)) as f32)
}

struct HistogramLegend {
  side: cx::SidePos,
  overlay: bool,
  lines: Vec<String>,
  text_width: f32,
  style: TextStyle,
}

impl HistogramLegend {
  fn measure(
    legend: &cx::Legend,
    series: &SeriesModel<'_>,
    frame_width: f32,
    appearance: &Appearance,
    ui_language: Option<&str>,
    metrics: &mut TextMetrics,
  ) -> Self {
    let mut style = appearance.label_style.clone();
    apply_chartex_text_properties(
      &mut style,
      legend.tx_pr_text_body.as_deref(),
      appearance.theme,
    );
    style.font_size_pt = LEGEND_FONT_SIZE;
    let name = worksheet_series_legend_name(series, ui_language);
    let side = legend.pos.unwrap_or(cx::SidePos::R);
    let lines = if matches!(side, cx::SidePos::L | cx::SidePos::R) {
      wrap_chart_text(&name, frame_width / 5.0, &style, metrics)
    } else {
      vec![name]
    };
    let text_width = lines
      .iter()
      .map(|line| metrics.measure_text(line, &style))
      .fold(0.0, f32::max);
    Self {
      side,
      overlay: legend.overlay.is_some_and(|value| value.as_bool()),
      lines,
      text_width,
      style,
    }
  }

  fn band(&self) -> f32 {
    match self.side {
      cx::SidePos::L | cx::SidePos::R => self.text_width + 2.0 * LEGEND_KEY + 15.0,
      cx::SidePos::T | cx::SidePos::B => 28.8,
    }
  }

  fn paint(
    self,
    items: &mut Vec<PageItem>,
    frame: PlotRect,
    color: RgbColor,
    metrics: &mut TextMetrics,
  ) {
    let content_width = self.text_width + LEGEND_KEY + LEGEND_KEY_GAP;
    let center_x = frame.x + frame.width * 0.5;
    let center_y = frame.y + frame.height * 0.5;
    let (key_x, center_y) = match self.side {
      cx::SidePos::L => (frame.x + 14.52, center_y),
      cx::SidePos::R => (frame.x + frame.width - 10.92 - content_width, center_y),
      cx::SidePos::T => (center_x - content_width * 0.5 + 1.8, frame.y + 17.94),
      cx::SidePos::B => (
        center_x - content_width * 0.5 + 1.8,
        frame.y + frame.height - 17.94,
      ),
    };
    items.push(rect(
      snap(key_x),
      snap(center_y - LEGEND_KEY * 0.5),
      LEGEND_KEY,
      LEGEND_KEY,
      Some(color),
      None,
    ));
    let advance = metrics
      .line_vertical_metrics_for_text("Mg", &self.style)
      .line_height_pt();
    let center_line = self.lines.len().saturating_sub(1) as f32 * 0.5;
    for (index, line) in self.lines.into_iter().enumerate() {
      let line_width = metrics.measure_text(&line, &self.style);
      let x = key_x + LEGEND_KEY + LEGEND_KEY_GAP + (self.text_width - line_width) * 0.5;
      let baseline = center_y + 3.26 + (index as f32 - center_line) * advance;
      push_text_at_baseline(items, (x, baseline), line, &self.style, metrics);
    }
  }
}
