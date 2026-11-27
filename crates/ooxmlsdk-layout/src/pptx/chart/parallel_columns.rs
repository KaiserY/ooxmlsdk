use super::*;

pub(super) fn applies(chart: &ClusteredColumnChart<'_>, style: &ClusteredColumnStyle) -> bool {
  style.layout_profile == ChartLayoutProfile::PowerPoint
    && chart.view_3d.is_some_and(|view| view.right_angle_axes)
    && chart.plot_layout.is_none()
    && chart.legend_layout.is_none()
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
pub(super) enum AxisPosition {
  Minimum,
  Maximum,
  At(f64),
}

impl AxisPosition {
  fn labels(self, position: Option<c::TickLabelPositionValues>) -> Self {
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
    let category = match chart
      .category_axis
      .and_then(|a| a.category_axis_choice.as_ref())
    {
      Some(c::CategoryAxisChoice::CrossesAt(v)) if v.val.is_finite() => AxisPosition::At(v.val),
      Some(c::CategoryAxisChoice::Crosses(v)) if v.val == c::CrossesValues::Maximum => {
        AxisPosition::Maximum
      }
      Some(c::CategoryAxisChoice::Crosses(v)) if v.val == c::CrossesValues::Minimum => {
        AxisPosition::Minimum
      }
      _ if scale.minimum >= 0.0 => AxisPosition::Minimum,
      _ if scale.maximum <= 0.0 => AxisPosition::Maximum,
      _ => AxisPosition::At(0.0),
    };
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
