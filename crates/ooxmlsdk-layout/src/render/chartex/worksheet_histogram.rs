use super::{
  Appearance, ChartExRenderOptions, ChartExTheme, PageItem, PlotRect, RgbColor, SeriesModel,
  TextMetrics, TextStyle, WORKSHEET_PLOT_INSET, apply_chartex_text_properties, apply_style_text,
  axis_scale_with_profile, category_axis, category_gap_width, cs, cx, format_chart_number,
  histogram_bin_labels_with, histogram_bins, nice_number_125, push_chart_axis_line,
  push_gradient_or_solid_rect, push_measured_tick, push_text_at_baseline,
  push_worksheet_chart_title, rect, resolve_axis_stroke, resolve_cs_axis_stroke, series_binning,
  series_color_override, value_axis, value_labels_fit, worksheet_chart_title_band,
  worksheet_series_legend_name, worksheet_statistical_plot_edges, wrap_chart_text,
};
use crate::common::Stroke;
use crate::units::quantize_points_to_office_print_grid as snap;

const AXIS_FONT_SIZE: f32 = 8.0;
const LEGEND_FONT_SIZE: f32 = 9.0;
const LEGEND_KEY: f32 = 7.08;
const LEGEND_KEY_GAP: f32 = 3.84;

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
  let chart_style = options.resources.chart_styles.first();
  let label_style = axis_style(appearance, chart_style);
  let default_axis = chart_style
    .and_then(|style| style.category_axis.shape_properties.as_deref())
    .and_then(|shape| resolve_cs_axis_stroke(shape, appearance.theme, None))
    .filter(|stroke| stroke.width.0 > 0.0);
  let title_band = worksheet_chart_title_band(title_source, appearance.title_style.font_size_pt);
  // The automatic plot bands follow the shared axis font size and the
  // default pen allowance. Direct stroke overrides retain those bands.
  let font_delta = label_style.font_size_pt - snap(AXIS_FONT_SIZE);
  let (mut top, mut bottom) =
    worksheet_statistical_plot_edges(frame, title_band, font_delta, default_axis.is_some());
  let value_visible = axis_visible(value_axis);
  let category_visible = axis_visible(category_axis);
  let wants_value_labels =
    value_visible && value_axis.is_none_or(|axis| axis.tick_labels.is_some());
  let height = bottom - top;
  let font = label_style.font_size_pt;
  let scale = axis_scale_with_profile(
    bins.iter().map(|bin| bin.count as f64),
    value_axis,
    automatic_interval_count(height, font),
    nice_number_125,
  );
  // Excel can retain the denser grid while omitting the entire caption
  // column. Check the resulting pitch, including for an authored major unit.
  let show_value_labels = wants_value_labels && value_labels_fit(height, font, scale);
  if wants_value_labels && !show_value_labels {
    top -= 0.5 * font;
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
      .map(|(_, label)| metrics.measure_text(label, &label_style))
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
  let mut right = frame.x + frame.width - WORKSHEET_PLOT_INSET;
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
    .map(|label| wrap_chart_text(&label, slot, &label_style, &mut metrics))
    .collect::<Vec<_>>()
  } else {
    Vec::new()
  };
  let category_advance = metrics
    .line_vertical_metrics_for_text("Mg", &label_style)
    .line_height_pt();
  let additional_lines = category_lines
    .iter()
    .map(Vec::len)
    .max()
    .unwrap_or(1)
    .saturating_sub(1);
  // Keep the ordinary label baseline and reserve room above it for wraps.
  let category_baseline = bottom + 14.11 + 0.93 * font_delta;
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
      let x = center - metrics.measure_text(&line, &label_style) * 0.5;
      let baseline = category_baseline - (last - line_index) as f32 * category_advance;
      push_text_at_baseline(items, (x, baseline), line, &label_style, &mut metrics);
    }
  }
  if show_value_labels {
    let baseline_offset = if default_axis.is_some() {
      font / 3.0
    } else {
      3.0
    };
    for (value, label) in ticks {
      let baseline = scale.y(plot, value) + baseline_offset;
      push_measured_tick(items, (left, baseline), label, &label_style, &mut metrics);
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

fn automatic_interval_count(height: f32, font: f32) -> f64 {
  // Height sweeps with 8–10 pt labels and different bin counts place the
  // first and last marks one line apart per interval, with 1.2 pt of
  // clearance shared by the two ends. Keep the ten-interval ceiling.
  f64::from((((height + 1.2) / (font * 1.2)).floor() + 1.0).clamp(1.0, 10.0))
}

#[test]
fn histogram_grid_density_and_caption_visibility_have_separate_thresholds() {
  // Excel height sweeps with a four-count peak and 9 pt category font.
  // The grid densifies before there is room for all ten captions.
  for (height, major, visible) in [
    (85.18, 1.0, true),
    (85.42, 0.5, false),
    (95.26, 0.5, false),
    (95.74, 0.5, true),
  ] {
    let scale = axis_scale_with_profile(
      [4.0, 1.0],
      None,
      automatic_interval_count(height, 9.0),
      nice_number_125,
    );
    assert_eq!(scale.major, major);
    assert_eq!(value_labels_fit(height, 9.0, scale), visible);
  }
}

fn axis_style(appearance: &Appearance, style: Option<&cs::ChartStyle>) -> TextStyle {
  // In a worksheet histogram both sets of tick labels use the category
  // style. Changing just the value-axis font in the style part has no effect.
  let mut category = appearance.label_style.clone();
  category.font_size_pt = AXIS_FONT_SIZE;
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
  }
  category.font_size_pt = snap(category.font_size_pt);
  category
}

fn gap_fraction(axis: Option<&cx::Axis>) -> f32 {
  category_gap_width(axis)
    .filter(|ratio| *ratio >= 0.0)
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
