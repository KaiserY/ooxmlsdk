use super::*;

pub(super) fn applies(chart: &ClusteredColumnChart<'_>, style: &ClusteredColumnStyle) -> bool {
  style.layout_profile == ChartLayoutProfile::PowerPoint
    && chart.view_3d.is_some_and(|v| {
      !v.right_angle_axes && (0.0..90.0).contains(&v.rotate_y_deg) && v.rotate_x_deg >= 0.0
    })
    && chart.axis_sets.len() == 1
    && chart.plot_layout.is_none()
    && chart.legend_layout.is_none()
    && chart.category_axis_title.is_none()
    && chart.value_axis_title.is_none()
    && chart.data_table.is_none()
    && matches!(
      chart.legend_position,
      None | Some(ChartLegendPosition::Right)
    )
    && chart.series.iter().all(|s| {
      s.kind == ChartSeriesKind::Column && s.grouping == ChartSeriesGrouping::Standard && s.is_3d
    })
}

pub(super) fn model(chart: &ClusteredColumnChart<'_>, categories: usize) -> (f32, f32) {
  // Each depth row and category occupies a logical slot. Height is the
  // integer mean of the two counts, including for authored HeightPercent.
  let series = chart.series.len();
  (
    ((series + categories) / 2) as f32 / categories as f32,
    series as f32 / categories as f32,
  )
}

pub(super) fn value_budget(
  frame: ChartFrame,
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  categories: usize,
  metrics: &mut TextMetrics,
) -> usize {
  let device = style.stroke_scale;
  let legend = if !chart.legend_overlay && chart.legend_position.is_some() {
    word_filled_legend_metrics(
      chart.series.iter().map(|s| s.name.as_str()),
      &style.legend,
      device,
      metrics,
    )
    .frame_width
      + 6.0 * device
  } else {
    0.0
  };
  let title = word_scatter_title_band(chart, style, metrics);
  let plot = PlotRect {
    left: 0.0,
    top: 0.0,
    width: (frame.width_pt - 22.0 * device - legend).max(device),
    height: (frame.height_pt - 22.0 * device - title).max(device),
  };
  let camera = Chart3DProjection::perspective_grid(
    chart.view_3d.unwrap(),
    plot,
    plot.height / plot.width,
    model(chart, categories),
  );
  maximum_word_initial_increment_count(
    camera.vertical_axis_length(plot, false),
    word_chart_natural_line_height(metrics.vertical_metrics_for_text("0", &style.value_label)),
  )
}

pub(super) struct Layout {
  pub plot: PlotRect,
  pub category: Option<WordHorizontalCategoryLabels>,
  pub series: SeriesAxisLayout,
}

pub(super) fn layout(
  frame: ChartFrame,
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  categories: usize,
  legend_width: f32,
  ticks: &[(f64, String)],
  metrics: &mut TextMetrics,
) -> Layout {
  let device = style.stroke_scale;
  let value_line =
    word_chart_natural_line_height(metrics.vertical_metrics_for_text("0", &style.value_label));
  let natural_line =
    word_chart_natural_line_height(metrics.vertical_metrics_for_text("0", &style.series_label));
  let value_labels = chart.value_axis.is_some_and(|axis| {
    value_axis_is_visible(axis)
      && axis
        .tick_label_position
        .as_ref()
        .is_none_or(|v| v.val != Some(c::TickLabelPositionValues::None))
  });
  let endpoint = if value_labels {
    (11.0 * device).max(5.0 * device + value_line * 0.5)
  } else {
    11.0 * device
  };
  let left = if value_labels {
    let width = ticks
      .iter()
      .map(|(_, text)| word_chart_tick_label_width(text, &style.value_label, metrics))
      .fold(0.0_f32, f32::max);
    6.5 * device + width + 0.76 * value_line
  } else {
    11.0 * device
  };
  let right = if cartesian_3d_series_axis_labels_visible(chart) {
    let width = chart
      .series
      .iter()
      .map(|s| word_chart_tick_label_width(&s.name, &style.series_label, metrics))
      .fold(0.0_f32, f32::max);
    6.5 * device + width + 0.5 * natural_line
  } else {
    11.0 * device
  };
  let reserve = if chart.legend_position.is_some() && !chart.legend_overlay {
    legend_width + 6.0 * device
  } else {
    0.0
  };
  let top = endpoint + word_scatter_title_band(chart, style, metrics);
  let mut plot = PlotRect {
    left: frame.x_pt + left,
    top: frame.y_pt + top,
    width: (frame.width_pt - left - right - reserve).max(device),
    height: (frame.height_pt - top - endpoint).max(device),
  };
  let category = chart
    .category_axis
    .filter(|axis| {
      category_axis_is_visible(axis)
        && axis
          .tick_label_position
          .as_ref()
          .is_none_or(|v| v.val != Some(c::TickLabelPositionValues::None))
    })
    .map(|axis| {
      let camera = Chart3DProjection::perspective_grid(
        chart.view_3d.unwrap(),
        plot,
        plot.height / plot.width,
        model(chart, categories),
      );
      // Admission uses the full projected category-axis span. At zero
      // perspective the first slot widens while the average slot narrows.
      // Office wraps the same caption there and at increased DepthPercent.
      let y = plot.top + plot.height;
      let front = camera.project(plot.left, y, 0.0);
      let end = camera.project(plot.left + plot.width, y, 0.0);
      let pitch = (end.0 - front.0).abs() / categories as f32;
      let padding = style.category_label.font_size_pt * 0.6;
      let rotation = axis
        .text_properties
        .as_deref()
        .and_then(|p| p.body_properties.rotation)
        .filter(|angle| *angle != -60_000_000)
        .map(|_| category_axis_text_rotation_degrees(axis.text_properties.as_deref()))
        .unwrap_or_else(|| {
          let width = chart
            .categories
            .iter()
            .flat_map(|label| label.split_whitespace())
            .map(|word| word_chart_tick_label_width(word, &style.category_label, metrics))
            .fold(0.0_f32, f32::max);
          let line = word_chart_natural_line_height(
            metrics.vertical_metrics_for_text("0", &style.category_label),
          );
          word_automatic_category_label_rotation(width, line, pitch - padding)
        });
      let labels = word_horizontal_category_label_layout_with_padding(
        axis,
        &chart.categories,
        pitch,
        Some(padding),
        Some(rotation),
        &style.category_label,
        metrics,
      );
      plot.height = (frame.height_pt - top - 6.5 * device - labels.band_height).max(device);
      labels
    });
  Layout {
    plot,
    category,
    series: SeriesAxisLayout {
      side: true,
      side_on_left: false,
      natural_line,
      label_rhythm: None,
    },
  }
}
