use super::{
  CartesianAxisScales, ChartFrame, ChartLayoutProfile, ChartSeriesKind, ChartTitleLayout,
  ClusteredColumnChart, ClusteredColumnStyle, PageItem, PlotRect, TextMetrics, TextStyle,
  apply_manual_text_layout, c, common_rect, fit_measured_cartesian_caption,
  lower_measured_chart_title, value_axis_is_visible,
};
use crate::render::chart::{
  ChartManualLayout, chart_title_rich_text, chart_title_with_line_breaks, title_body_properties,
};

pub(super) struct AxisTitles {
  x: Option<AxisTitle>,
  y: Option<AxisTitle>,
}

struct AxisTitle {
  text: ChartTitleLayout,
  manual: Option<ChartManualLayout>,
}

impl AxisTitle {
  fn fit(
    frame: ChartFrame,
    caption: &str,
    source: Option<&c::Title>,
    style: &TextStyle,
    manual: Option<ChartManualLayout>,
    device: f32,
    metrics: &mut TextMetrics,
  ) -> Self {
    let explicit_lines = chart_title_rich_text(source).and_then(chart_title_with_line_breaks);
    let text = fit_measured_cartesian_caption(
      frame,
      explicit_lines.as_deref().unwrap_or(caption),
      style,
      source.and_then(title_body_properties),
      device,
      metrics,
    );
    Self { text, manual }
  }

  fn size(&self) -> (f32, f32) {
    let bounds = self.text.bounds;
    if self.text.style.rotation_deg.abs() <= f32::EPSILON {
      (bounds.width, bounds.height)
    } else {
      (bounds.height, bounds.width)
    }
  }

  fn lower(mut self, items: &mut Vec<PageItem>, frame: ChartFrame, bounds: PlotRect) {
    let bounds = self.manual.map_or(bounds, |manual| {
      apply_manual_text_layout(frame, bounds, manual)
    });
    let center = (
      bounds.left + bounds.width * 0.5,
      bounds.top + bounds.height * 0.5,
    );
    self.text.bounds.left = center.0 - self.text.bounds.width * 0.5;
    self.text.bounds.top = center.1 - self.text.bounds.height * 0.5;
    self.text.rotation_center = Some(center);
    self.text.paint_clip = Some(common_rect(
      frame.x_pt,
      frame.y_pt,
      frame.width_pt,
      frame.height_pt,
    ));
    lower_measured_chart_title(items, &self.text, None);
  }
}

impl AxisTitles {
  pub(super) fn automatic(
    frame: ChartFrame,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    scales: CartesianAxisScales,
    metrics: &mut TextMetrics,
  ) -> Option<Self> {
    if style.layout_profile != ChartLayoutProfile::PowerPoint
      || chart.title_rotation_deg.abs() > f32::EPSILON
      || style.title.rotation_deg.abs() > f32::EPSILON
      || chart.legend_position.is_some()
      || chart.plot_layout.is_some()
      || chart.view_3d.is_some()
      || chart.data_table.is_some()
      || chart.axis_sets.len() != 1
      || chart
        .series
        .iter()
        .any(|series| series.kind != ChartSeriesKind::Scatter)
    {
      return None;
    }
    let x_axis = chart.horizontal_value_axis?;
    let y_axis = chart.value_axis?;
    if x_axis.axis_position.val != c::AxisPositionValues::Bottom
      || y_axis.axis_position.val != c::AxisPositionValues::Left
      || ![scales.x?, scales.y]
        .into_iter()
        .all(|scale| scale.minimum >= 0.0 && !scale.reversed && scale.logarithmic_base.is_none())
      || ![x_axis, y_axis].into_iter().all(has_outer_labels)
      || (chart.category_axis_title.is_some() && style.category_axis_title.rotation_deg != 0.0)
      || (chart.value_axis_title.is_some()
        && !matches!(style.value_axis_title.rotation_deg, 0.0 | -90.0))
    {
      return None;
    }
    let device = style.stroke_scale;
    let x = chart.category_axis_title.as_deref().map(|text| {
      AxisTitle::fit(
        frame,
        text,
        x_axis.title.as_deref(),
        &style.category_axis_title,
        chart.category_axis_title_layout,
        device,
        metrics,
      )
    });
    let y = chart.value_axis_title.as_deref().map(|text| {
      let fit_frame = if style.value_axis_title.rotation_deg == 0.0 {
        // The common fitter caps the title at 80% of its fitting frame.
        // A horizontal left title wraps within 20% of the chart width.
        ChartFrame {
          width_pt: frame.width_pt * 0.25,
          ..frame
        }
      } else {
        ChartFrame {
          width_pt: frame.height_pt,
          height_pt: frame.width_pt,
          ..frame
        }
      };
      AxisTitle::fit(
        fit_frame,
        text,
        y_axis.title.as_deref(),
        &style.value_axis_title,
        chart.value_axis_title_layout,
        device,
        metrics,
      )
    });
    Some(Self { x, y })
  }

  pub(super) fn bands(&self, device: f32) -> (f32, f32) {
    (
      self
        .y
        .as_ref()
        .map_or(0.0, |title| title.size().0 + 6.0 * device),
      self
        .x
        .as_ref()
        .map_or(0.0, |title| title.size().1 + 6.0 * device),
    )
  }

  pub(super) fn lower(
    self,
    items: &mut Vec<PageItem>,
    frame: ChartFrame,
    plot: PlotRect,
    device: f32,
  ) {
    // Manual positioning changes the painted title, leaving the automatic
    // plot reservations in place. Position a rotated title by its outer box.
    if let Some(y) = self.y {
      let (width, height) = y.size();
      y.lower(
        items,
        frame,
        PlotRect {
          left: frame.x_pt + 11.0 * device,
          top: plot.top + (plot.height - height) * 0.5,
          width,
          height,
        },
      );
    }
    if let Some(x) = self.x {
      let (width, height) = x.size();
      x.lower(
        items,
        frame,
        PlotRect {
          left: plot.left + (plot.width - width) * 0.5,
          top: frame.y_pt + frame.height_pt - 11.0 * device - height,
          width,
          height,
        },
      );
    }
  }
}

fn has_outer_labels(axis: &c::ValueAxis) -> bool {
  value_axis_is_visible(axis)
    && axis.tick_label_position.as_ref().is_none_or(|position| {
      position.val.is_none_or(|value| value == c::TickLabelPositionValues::NextTo)
    })
    && axis.value_axis_choice.as_ref().is_none_or(|crossing| {
      matches!(crossing, c::ValueAxisChoice::Crosses(value) if value.val == c::CrossesValues::AutoZero)
    })
    && super::category_axis_text_rotation_degrees(axis.text_properties.as_deref()).abs() <= f32::EPSILON
}
