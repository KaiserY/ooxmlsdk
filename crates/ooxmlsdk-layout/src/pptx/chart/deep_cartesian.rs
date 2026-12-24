use super::*;

pub(super) fn applies(chart: &ClusteredColumnChart<'_>, style: &ClusteredColumnStyle) -> bool {
  let Some(kind) = chart.series.first().map(|series| series.kind) else {
    return false;
  };
  style.layout_profile == ChartLayoutProfile::PowerPoint
    && matches!(kind, ChartSeriesKind::Column | ChartSeriesKind::Line)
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
    && chart
      .series
      .iter()
      .all(|s| s.kind == kind && s.grouping == ChartSeriesGrouping::Standard && s.is_3d)
}

pub(super) fn model(chart: &ClusteredColumnChart<'_>, categories: usize) -> (f32, f32) {
  slot_model(chart.series.len(), categories, categories)
}

pub(super) fn slot_model(series: usize, categories: usize, intervals: usize) -> (f32, f32) {
  // Each depth row and category occupies a logical slot. Height is the
  // integer mean of the two counts, including for authored HeightPercent.
  (
    ((series + intervals) / 2) as f32 / categories as f32,
    series as f32 / categories as f32,
  )
}

pub(super) fn side_caption_inset(width: f32, line: f32, device: f32) -> f32 {
  6.5 * device + width + 0.5 * line
}

// Before reserving room for the tick captions.
fn initial_plot(frame: ChartFrame, device: f32, legend: f32, title: f32) -> PlotRect {
  PlotRect {
    left: 0.0,
    top: 0.0,
    width: (frame.width_pt - 22.0 * device - legend).max(device),
    height: (frame.height_pt - 22.0 * device - title).max(device),
  }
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
    filled_legend_metrics(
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
  let plot = initial_plot(frame, device, legend, title);
  let line =
    word_chart_natural_line_height(metrics.vertical_metrics_for_text("0", &style.value_label));
  projected_value_budget(
    chart.view_3d.unwrap(),
    plot,
    model(chart, categories),
    device,
    line,
  )
}

fn projected_value_budget(
  view: Chart3DView,
  plot: PlotRect,
  model: (f32, f32),
  device: f32,
  line: f32,
) -> usize {
  // Auto-height is established inside the five-point chart margin.
  // The first tick budget uses that aspect after reserving another
  // six points per side. Count vertical caption space, not diagonal
  // distance along the perspective edge.
  let aspect = (plot.height + 12.0 * device) / (plot.width + 12.0 * device);
  let camera = Chart3DProjection::perspective_grid(view, plot, aspect, model);
  let (x, depth) = camera.vertical_edge_for_visual_side(plot, false);
  let y = [plot.top, plot.top + plot.height].map(|y| camera.project(x, y, depth).1);
  maximum_natural_line_increment_count((y[1] - y[0]).abs(), line)
}

pub(super) struct Layout {
  pub plot: PlotRect,
  pub category: Option<HorizontalCategoryLabels>,
  pub series: SeriesAxisLayout,
  pub category_on_side: bool,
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
  let reserve = if chart.legend_position.is_some() && !chart.legend_overlay {
    legend_width + 6.0 * device
  } else {
    0.0
  };
  let title = word_scatter_title_band(chart, style, metrics);
  let initial = initial_plot(frame, device, reserve, title);
  let camera = Chart3DProjection::perspective_grid(
    chart.view_3d.unwrap(),
    initial,
    initial.height / initial.width,
    model(chart, categories),
  );
  let category_edge =
    [0.0, camera.input.width].map(|x| camera.project(x, camera.input.height, 0.0));
  let category_on_side =
    excel_3d::Dock::for_projection(category_edge, camera) != excel_3d::Dock::Bottom;
  let edge = [0.0, 1.0].map(|z| camera.project(camera.input.width, camera.input.height, z));
  let side = excel_3d::Dock::for_projection(edge, camera) != excel_3d::Dock::Bottom;
  let right = if side && cartesian_3d_series_axis_labels_visible(chart) {
    let width = chart
      .series
      .iter()
      .map(|s| word_chart_tick_label_width(&s.name, &style.series_label, metrics))
      .fold(0.0_f32, f32::max);
    side_caption_inset(width, natural_line, device)
  } else {
    11.0 * device
  };
  let top = endpoint + title;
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
      let line = word_chart_natural_line_height(
        metrics.vertical_metrics_for_text("0", &style.category_label),
      );
      if category_on_side {
        let width = chart
          .categories
          .iter()
          .map(|text| word_chart_tick_label_width(text, &style.category_label, metrics))
          .fold(0.0_f32, f32::max);
        let band = (11.0 * device + width + 0.5 * line).max(left);
        plot.left = frame.x_pt + band;
        plot.width = (frame.width_pt - band - right - reserve).max(device);
        let bottom = if side || !cartesian_3d_series_axis_labels_visible(chart) {
          endpoint
        } else {
          6.5 * device + natural_line * 1.5
        };
        plot.height = (frame.height_pt - top - bottom).max(device);
        return word_horizontal_category_label_layout_with_padding(
          axis,
          &chart.categories,
          width + padding,
          Some(padding),
          Some(0.0),
          &style.category_label,
          metrics,
        );
      }
      let rotation = projected_category_label_rotation(
        axis,
        &chart.categories,
        1,
        pitch - padding,
        line,
        &style.category_label,
        metrics,
      );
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
    category_on_side,
    series: SeriesAxisLayout {
      side,
      side_on_left: false,
      natural_line,
      label_rhythm: None,
    },
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn perspective_value_ticks_use_the_vertical_span_after_insets() {
    // With two series and four categories, PowerPoint switches from
    // five whole steps to nine half steps at each of these boundaries.
    let model = slot_model(2, 4, 4);
    for (width, height, pitch, budget) in [
      (648., 356.375, 7., 9),
      (648., 356.375, 8., 8),
      (528., 362., 10., 8),
      (528., 363., 10., 9),
      (648., 371., 15., 8),
      (648., 372., 15., 9),
    ] {
      let frame = ChartFrame {
        x_pt: 0.,
        y_pt: 0.,
        width_pt: width,
        height_pt: height,
      };
      let plot = initial_plot(frame, 1., 70.9775, 0.);
      let view = Chart3DView {
        rotate_x_deg: pitch,
        rotate_y_deg: 0.,
        right_angle_axes: false,
        perspective_half_degrees: 30.,
        ..Default::default()
      };
      assert_eq!(
        projected_value_budget(view, plot, model, 1., 21.975),
        budget
      );
    }
  }
}
