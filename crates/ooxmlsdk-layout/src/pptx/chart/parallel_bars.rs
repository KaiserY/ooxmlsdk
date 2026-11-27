use super::*;

pub(super) fn applies(chart: &ClusteredColumnChart<'_>, profile: ChartLayoutProfile) -> bool {
  profile == ChartLayoutProfile::PowerPoint
    && chart.view_3d.is_some_and(|view| view.right_angle_axes)
    && chart.data_table.is_none()
    && chart.axis_sets.len() == 1
    && chart.series.iter().all(|series| {
      series.kind == ChartSeriesKind::Bar
        && series.is_3d
        && series.grouping == ChartSeriesGrouping::Clustered
    })
    && match chart.plot_layout {
      Some(layout) => layout.targets_inner_plot,
      None => {
        chart
          .category_axis
          .is_some_and(|axis| !category_axis_is_visible(axis))
          && chart
            .value_axis
            .is_some_and(|axis| !value_axis_is_visible(axis))
          && chart.category_axis_title.is_none()
          && chart.value_axis_title.is_none()
          && chart.legend_layout.is_none()
          && matches!(
            chart.legend_position,
            None | Some(ChartLegendPosition::Bottom | ChartLegendPosition::Top)
          )
      }
    }
}

pub(super) fn automatic_plot(
  frame: ChartFrame,
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  scale: crate::render::chart::LinearAxisScale,
  metrics: &mut TextMetrics,
) -> PlotRect {
  // With both axes deleted, PowerPoint's Inside rectangle has an 11pt border.
  // Title and legend independently reserve their measured bands at the edge.
  let margin = 11.0 * style.stroke_scale;
  let legend = if chart.legend_overlay || chart.legend_position.is_none() {
    0.0
  } else {
    let slot =
      word_chart_symbol_line_height(metrics.vertical_metrics_for_text("Mg", &style.legend)) * 0.9;
    word_bottom_legend_reservation_with_slot(frame, chart, style, scale, metrics, slot)
  };
  let top = margin
    + word_scatter_title_band(chart, style, metrics)
    + if chart.legend_position == Some(ChartLegendPosition::Top) {
      legend
    } else {
      0.0
    };
  let bottom = margin
    + if chart.legend_position == Some(ChartLegendPosition::Bottom) {
      legend
    } else {
      0.0
    };
  PlotRect {
    left: frame.x_pt + margin,
    top: frame.y_pt + top,
    width: frame.width_pt - 2.0 * margin,
    height: frame.height_pt - top - bottom,
  }
}

pub(super) fn manual_plot(
  frame: ChartFrame,
  automatic: PlotRect,
  layout: crate::render::chart::ChartManualLayout,
  style: &ClusteredColumnStyle,
  metrics: &mut TextMetrics,
) -> (PlotRect, f32) {
  let mut inside = resolved_manual_layout(frame, automatic, layout);
  let nominal = chart_axis_layout_text(&style.category_label, true);
  // Even a deleted category axis contributes its label clearance to the outer
  // manual rectangle. Confine that rectangle before locating the inner scene.
  let inset = (0.26
    * word_chart_natural_line_height(metrics.vertical_metrics_for_text("0", nominal.as_ref())))
  .min(frame.width_pt);
  let first = frame.x_pt + inset;
  let extra = if inside.left < first { inset } else { 0.0 };
  inside.width = inside.width.min(frame.width_pt - inset);
  inside.left = inside.left.clamp(
    first,
    (frame.x_pt + frame.width_pt - inside.width).max(first),
  );
  inside.height = inside.height.min(frame.height_pt);
  inside.top = inside.top.clamp(
    frame.y_pt,
    (frame.y_pt + frame.height_pt - inside.height).max(frame.y_pt),
  );
  (inside, extra)
}

pub(super) fn increment_budget(
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  final_projection: Chart3DProjection,
  category_count: usize,
  extra_width: f32,
  metrics: &mut TextMetrics,
) -> usize {
  let mut plot = final_projection.input;
  let view = chart.view_3d.expect("parallel bars have a camera");
  let mut projection = final_projection;
  if chart.plot_layout.is_none() || extra_width > 0.0 {
    // PowerPoint selects the unit before the automatic plot loses its 6pt
    // endpoint margins. A clamped manual origin instead uses the outer width.
    plot.width += extra_width;
    let margin = if chart.plot_layout.is_none() {
      12.0 * style.stroke_scale
    } else {
      0.0
    };
    let height = model_height(view, (plot.height + margin) / (plot.width + margin));
    let depth = word_category_slot_model_depth(chart, category_count) * height;
    projection = Chart3DProjection::from_slot_model(view, plot, height, depth);
    projection.fit_word_parallel_volume(style.stroke_scale);
  }
  // Width thresholds at three different nice units track the design width
  // of 7.5 digits across Noto Sans, Arial, Times New Roman and Courier New.
  let nominal = chart_axis_layout_text(&style.value_label, true);
  let pitch = 7.5 * word_chart_tick_label_width("0", &nominal, metrics);
  (projection.scale * projection.model_width / pitch.max(1.0))
    .floor()
    .clamp(1.0, 10.0) as usize
}

pub(super) fn model_height(view: Chart3DView, automatic_aspect: f32) -> f32 {
  if view.height_percent_is_explicit {
    // barDir swaps the physical axes. PowerPoint stores the reciprocal as a
    // whole percentage: 70 becomes 142%, and 10 becomes 1000%.
    (10_000.0 / view.height_percent.clamp(5.0, 500.0)).floor() / 100.0
  } else {
    automatic_aspect
  }
}
