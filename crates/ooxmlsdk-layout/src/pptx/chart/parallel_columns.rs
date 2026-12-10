use super::*;

pub(super) fn applies(chart: &ClusteredColumnChart<'_>, style: &ClusteredColumnStyle) -> bool {
  style.layout_profile == ChartLayoutProfile::PowerPoint
    && chart.view_3d.is_some_and(|view| view.right_angle_axes)
    && chart
      .plot_layout
      .is_none_or(|layout| layout.targets_inner_plot)
    && (chart.legend_layout.is_none() || chart.plot_layout.is_some())
    && matches!(
      chart.legend_position,
      None | Some(ChartLegendPosition::Right)
    )
    && chart.axis_sets.len() == 1
    && chart.category_hierarchy.is_none()
    && chart.data_table.is_none()
    && chart.series.iter().all(|s| {
      s.kind == ChartSeriesKind::Column && s.grouping == ChartSeriesGrouping::Clustered && s.is_3d
    })
}

#[derive(Clone, Copy)]
pub(super) struct ManualValueAxis {
  pub increment_budget: usize,
  initial_caption_width: f32,
  caption_clearance: Option<f32>,
}

impl ManualValueAxis {
  pub fn reflows_plot(self) -> bool {
    self.caption_clearance.is_some()
  }

  pub fn fit_plot(self, frame: ChartFrame, mut plot: PlotRect, caption_width: f32) -> PlotRect {
    if let Some(clearance) = self.caption_clearance {
      plot.left = frame.x_pt + caption_width + clearance;
      plot.width = (plot.width + self.initial_caption_width - caption_width)
        .min((frame.x_pt + frame.width_pt - plot.left).max(0.0));
    }
    plot
  }
}

pub(super) fn manual_value_axis(
  frame: ChartFrame,
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  categories: usize,
  metrics: &mut TextMetrics,
) -> Option<ManualValueAxis> {
  use crate::render::chart::ChartLayoutMode;

  let layout = chart.plot_layout?;
  let axis = chart.value_axis?;
  if layout.x_mode != ChartLayoutMode::Edge
    || layout.y_mode != ChartLayoutMode::Edge
    || [layout.x, layout.y, layout.width, layout.height].contains(&None)
    || !value_axis_is_visible(axis)
    || axis.scaling.log_base.is_some()
    || chart.value_axis_title.is_some()
    || chart.category_axis_title.is_some()
    || axis.display_units.is_some()
    || axis
      .tick_label_position
      .as_ref()
      .is_some_and(|position| position.val == Some(c::TickLabelPositionValues::None))
    || category_axis_text_rotation_degrees(axis.text_properties.as_deref()).abs() > f32::EPSILON
  {
    return None;
  }
  let viewport = apply_manual_layout(
    frame,
    PlotRect {
      left: frame.x_pt,
      top: frame.y_pt,
      width: frame.width_pt,
      height: frame.height_pt,
    },
    layout,
  );
  if viewport.width <= 0.0 || viewport.height <= 0.0 {
    return None;
  }
  let mut camera = Chart3DProjection::from_slot_grid(
    chart.view_3d?,
    viewport,
    viewport.height / viewport.width,
    (1.0, word_category_slot_model_depth(chart, categories)),
  );
  camera.fit_word_parallel_volume(style.stroke_scale);
  let text = chart_layout_text(&style.value_label, true);
  let vertical = metrics.vertical_metrics_for_text("0", text.as_ref());
  let line = word_chart_natural_line_height(vertical);
  let initial_budget = maximum_auto_main_increment_count(
    style.layout_profile,
    camera.vertical_axis_length(viewport, false),
    line,
  );
  let scale = cartesian_axis_scales(
    chart,
    style.layout_profile,
    categories,
    initial_budget,
    10,
    None,
  )
  .first()?
  .y;
  if Axes::new(chart, categories, scale)
    .value_labels
    .edge(chart.category_axis_reversed)
    != Some(false)
  {
    return None;
  }
  let initial_caption_width = scale_tick_labels(
    scale.minimum,
    scale.maximum,
    scale.major_unit,
    vertical_axis_number_format_code(chart, 0),
    scale.logarithmic_base,
    1.0,
  )
  .iter()
  .map(|(_, label)| word_chart_tick_label_width(label, &text, metrics))
  .fold(0.0_f32, f32::max);
  let clearance = powerpoint_major_tick_length(vertical)
    + word_chart_symbol_line_height(vertical) * 0.5
    + 1.5 * style.stroke_scale;
  // The authored inner rectangle first reserves captions using the projected
  // axis. If the outer bounds touch the chart's left edge, PowerPoint fits
  // the ticks and captions again in the equivalent unprojected rectangle.
  // The narrowed caption band then returns its width to the inside plot.
  let reflow = viewport.left - frame.x_pt < initial_caption_width + clearance;
  let increment_budget = if reflow {
    (viewport.height / line.max(f32::EPSILON))
      .floor()
      .clamp(1.0, 10.0) as usize
  } else {
    initial_budget
  };
  Some(ManualValueAxis {
    increment_budget,
    initial_caption_width,
    caption_clearance: reflow.then_some(clearance),
  })
}

#[derive(Clone, Copy)]
pub(super) enum AxisPosition {
  Minimum,
  Maximum,
  At(f64),
}

impl AxisPosition {
  pub(super) fn category_crossing(axis: Option<&c::CategoryAxis>, automatic: Self) -> Self {
    // The category axis specifies its own crossing in value-axis units.
    match axis.and_then(|axis| axis.category_axis_choice.as_ref()) {
      Some(c::CategoryAxisChoice::CrossesAt(v)) if v.val.is_finite() => Self::At(v.val),
      Some(c::CategoryAxisChoice::Crosses(v)) => Self::crosses(v.val, automatic),
      _ => automatic,
    }
  }

  pub(super) fn date_crossing(axis: &c::DateAxis, automatic: Self) -> Self {
    match axis.date_axis_choice.as_ref() {
      Some(c::DateAxisChoice::CrossesAt(v)) if v.val.is_finite() => Self::At(v.val),
      Some(c::DateAxisChoice::Crosses(v)) => Self::crosses(v.val, automatic),
      _ => automatic,
    }
  }

  fn crosses(value: c::CrossesValues, automatic: Self) -> Self {
    match value {
      c::CrossesValues::Minimum => Self::Minimum,
      c::CrossesValues::Maximum => Self::Maximum,
      c::CrossesValues::AutoZero => automatic,
    }
  }

  pub(super) fn labels(self, position: Option<c::TickLabelPositionValues>) -> Self {
    match position {
      Some(c::TickLabelPositionValues::High) => Self::Maximum,
      Some(c::TickLabelPositionValues::Low) => Self::Minimum,
      _ => self,
    }
  }

  pub fn edge(self, reversed: bool) -> Option<bool> {
    match self {
      Self::Minimum => Some(reversed),
      Self::Maximum => Some(!reversed),
      Self::At(_) => None,
    }
  }

  pub fn value(self, scale: crate::render::chart::LinearAxisScale) -> f64 {
    match self {
      Self::Minimum => scale.minimum,
      Self::Maximum => scale.maximum,
      Self::At(v) => v.clamp(scale.minimum, scale.maximum),
    }
  }

  pub fn value_axis(self, plot: PlotRect, category_reversed: bool, rotation: f32) -> (f32, f32) {
    // At 180 degrees the front and back edges coincide in screen X. PowerPoint
    // changes depth precisely at the half-turn. Comparing projected X loses
    // this distinction and shifts every label by the projected depth in Y.
    let mirrored = rotation.rem_euclid(360.0) >= 180.0;
    let (fraction, far_edge) = match self {
      Self::Minimum => (0.0, false),
      Self::Maximum => (1.0, true),
      Self::At(fraction) => (fraction, false),
    };
    let fraction = if category_reversed {
      1.0 - fraction
    } else {
      fraction
    };
    let rear = far_edge ^ category_reversed ^ mirrored;
    (
      plot.left + plot.width * fraction as f32,
      if rear { 1.0 } else { 0.0 },
    )
  }
}

#[derive(Clone, Copy)]
pub(super) struct Axes {
  pub value: AxisPosition,
  pub value_labels: AxisPosition,
  pub category: AxisPosition,
  pub category_labels: AxisPosition,
}

impl Axes {
  pub fn new(
    chart: &ClusteredColumnChart<'_>,
    categories: usize,
    scale: crate::render::chart::LinearAxisScale,
  ) -> Self {
    // Each c:crosses/c:crossesAt belongs to the axis which is being positioned.
    // A numeric category crossing is a one-based category boundary. Explicit
    // interior positions keep their labels in the plot. High/low labels can
    // reserve an edge independently of the authored tick and marker baseline.
    let value = match chart.value_axis.and_then(|a| a.value_axis_choice.as_ref()) {
      Some(c::ValueAxisChoice::CrossesAt(v)) if v.val > 1.0 => {
        AxisPosition::At(((v.val - 1.0) / categories as f64).clamp(0.0, 1.0))
      }
      Some(c::ValueAxisChoice::Crosses(v)) if v.val == c::CrossesValues::Maximum => {
        AxisPosition::Maximum
      }
      _ if chart.value_axis.is_some_and(value_axis_is_on_right) => AxisPosition::Maximum,
      _ => AxisPosition::Minimum,
    };
    let automatic = if scale.minimum >= 0.0 {
      AxisPosition::Minimum
    } else if scale.maximum <= 0.0 {
      AxisPosition::Maximum
    } else {
      AxisPosition::At(0.0)
    };
    let category = AxisPosition::category_crossing(chart.category_axis, automatic);
    Self {
      value,
      category,
      value_labels: value.labels(
        chart
          .value_axis
          .and_then(|a| a.tick_label_position.as_ref()?.val),
      ),
      category_labels: category.labels(
        chart
          .category_axis
          .and_then(|a| a.tick_label_position.as_ref()?.val),
      ),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn powerpoint_value_axis_retains_its_depth_at_the_half_turn() {
    let plot = PlotRect {
      left: 10.0,
      top: 20.0,
      width: 300.0,
      height: 150.0,
    };
    for (rotation, depth) in [(179.0, 0.0), (180.0, 1.0), (181.0, 1.0)] {
      assert_eq!(
        AxisPosition::Minimum.value_axis(plot, false, rotation),
        (10.0, depth)
      );
      assert_eq!(
        AxisPosition::Minimum.value_axis(plot, true, rotation),
        (310.0, 1.0 - depth)
      );
      assert_eq!(
        AxisPosition::At(1.0 / 3.0).value_axis(plot, false, rotation),
        (110.0, depth)
      );
    }
  }
}
