use super::*;
use crate::render::chart::LinearAxisScale;

pub(crate) fn uses_automatic_layout(chart: &ClusteredColumnChart<'_>) -> bool {
  chart.plot_layout.is_none() && has_planar_date_axis(chart)
}

pub(crate) fn has_planar_date_axis(chart: &ClusteredColumnChart<'_>) -> bool {
  chart.view_3d.is_none()
    && chart.data_table.is_none()
    && chart.axis_sets.len() == 1
    && chart.legend_layout.is_none()
    && chart.date_axis.is_some_and(|axis| {
      date_axis_is_visible(axis) && axis.axis_position.val == c::AxisPositionValues::Bottom
    })
    && chart
      .value_axis
      .is_some_and(|axis| !value_axis_is_on_right(axis))
    && !chart.series.is_empty()
    && chart
      .series
      .iter()
      .all(|series| series.kind == ChartSeriesKind::Line)
}

pub(crate) fn uses_chartsheet_date_combo(chart: &ClusteredColumnChart<'_>) -> bool {
  let [primary, secondary] = chart.axis_sets.as_slice() else {
    return false;
  };
  let Some((date, hidden_date)) = primary.date_axis.zip(secondary.date_axis) else {
    return false;
  };
  let Some((value, secondary_value)) = primary
    .vertical_value_axis
    .zip(secondary.vertical_value_axis)
  else {
    return false;
  };
  date_axis_is_visible(date)
    && !date_axis_is_visible(hidden_date)
    && date.axis_position.val == c::AxisPositionValues::Bottom
    && excel_chart::automatic_axis_labels(date.tick_label_position.as_ref())
    && date.scaling == hidden_date.scaling
    && date.base_time_unit == hidden_date.base_time_unit
    && secondary_value
      .cross_between
      .as_ref()
      .is_none_or(|cross| cross.val == c::CrossBetweenValues::Between)
    && chart.plot_layout.is_none()
    && chart.legend_layout.is_none()
    && chart.view_3d.is_none()
    && chart.data_table.is_none()
    && excel_chart::automatic_dual_value_axis_bands(chart, value, secondary_value)
    && chart
      .series
      .iter()
      .any(|series| series.kind == ChartSeriesKind::Line)
    && chart
      .series
      .iter()
      .any(|series| series.kind == ChartSeriesKind::Column)
}

/// The native chart date band fits the calendar ticks before painting or
/// reducing their interval. The projected scene uses its visible edge
/// length and a different pitch from the planar plot.
pub(super) struct DateLabels {
  pub ticks: Vec<ChartCategoryTick>,
  pub increment_budget: usize,
  pub rotation: f32,
  pub band_height: f32,
  pub gap: f32,
}

impl DateLabels {
  pub(super) fn measure(
    chart: &ClusteredColumnChart<'_>,
    span: f32,
    natural_line: f32,
    style: &ClusteredColumnStyle,
    projected: bool,
    metrics: &mut TextMetrics,
  ) -> Option<Self> {
    let axis = chart.date_axis?;
    let text = &style.category_label;
    let device = style.stroke_scale;
    let every_date = date_axis_ticks(chart)?;
    let width = every_date
      .iter()
      .map(|tick| word_chart_tick_label_width(&tick.text, text, metrics))
      .fold(0.0, f32::max);
    let horizontal_pitch = width + 6.0 * device;
    let vertical_pitch = if projected {
      // With a perspective axis the vertical gutter scales with the
      // Windows font cell. A fixed gutter changes daily ticks at 8–12 pt.
      natural_line * (4.0 / 3.0)
    } else {
      natural_line + 3.0 * device
    };
    let diagonal_gutter = if projected {
      4.0
    } else {
      3.0 * crate::units::POINTS_PER_CSS_PIXEL
    };
    let diagonal_pitch = natural_line + diagonal_gutter * device;
    let initial_pitch = span / every_date.len() as f32;
    let vertical_only = vertical_pitch..diagonal_pitch * std::f32::consts::SQRT_2;
    let prefer_vertical = if projected {
      // The camera and the legend can leave just enough room for alternate
      // vertical dates, while the same two-slot pitch clips diagonal text.
      // With more space that interval becomes diagonal, then daily vertical.
      initial_pitch >= vertical_pitch || vertical_only.contains(&(2.0 * initial_pitch))
    } else {
      vertical_only.contains(&initial_pitch)
    };
    let rotation = axis
      .text_properties
      .as_deref()
      .filter(|properties| {
        properties
          .body_properties
          .rotation
          .is_some_and(|angle| (-5_400_000..=5_400_000).contains(&angle))
      })
      .map(|properties| category_axis_text_rotation_degrees(Some(properties)))
      .unwrap_or_else(|| {
        if initial_pitch >= horizontal_pitch {
          0.0
        } else if projected && axis.major_unit.is_some() {
          automatic_category_label_rotation(width, natural_line, initial_pitch)
        } else if prefer_vertical {
          -90.0
        } else {
          -45.0
        }
      });
    let bounds = DataLabelTextBox::from_unrotated_size(width, natural_line, rotation);
    let pitch = match rotation.abs() {
      0.0 => horizontal_pitch,
      90.0 => vertical_pitch,
      _ => diagonal_pitch / rotation.to_radians().sin().abs(),
    };
    let pitch = pitch.max(device);
    let capacity = if projected {
      // Turn the available caption cells into a calendar stride before
      // rounding to an Office interval. A partially fitting daily cadence
      // must advance to a two-day interval even when more than half fit.
      let stride = (pitch / initial_pitch).ceil() as usize;
      every_date.len() / stride.max(1)
    } else {
      (span / pitch).floor() as usize
    };
    let increment_budget =
      (capacity + usize::from(!chart.category_axis_shifted || projected)).clamp(2, 500);
    let ticks = date_axis_ticks_with_maximum_auto_increment_count(chart, increment_budget)?;
    let offset = axis
      .label_offset
      .as_ref()
      .and_then(|offset| offset.val)
      .unwrap_or(100);
    Some(Self {
      ticks,
      increment_budget,
      rotation,
      // The same outer padding survives the 0°, −45° and −90° controls.
      band_height: bounds.height + if projected { 1.5 } else { 1.75 } * device,
      gap: natural_line * (0.27 + f32::from(offset) / 400.0),
    })
  }

  pub(super) fn planar_caption_rows(&self, natural_line: f32) -> HorizontalCategoryLabels {
    HorizontalCategoryLabels {
      lines: self
        .ticks
        .iter()
        .map(|tick| vec![tick.text.clone()])
        .collect(),
      alignment_widths: Vec::new(),
      rotation: self.rotation,
      natural_line,
      label_gap: self.gap,
      band_height: self.band_height,
    }
  }
}

pub(super) struct PlotBands<'a> {
  pub frame: ChartFrame,
  pub title: f32,
  pub value_label_width: f32,
  pub value_label_line: f32,
  pub value_label_gap: f32,
  pub category_labels_visible: bool,
  pub side_legend: Option<&'a AutomaticVerticalLegend>,
  pub scale: LinearAxisScale,
}

pub(super) struct DateLineLayout {
  pub plot: PlotRect,
  pub value_band_left: f32,
  pub body: HorizontalCategoryLabels,
  pub ticks: Vec<ChartCategoryTick>,
  pub increment_budget: usize,
  pub bottom_title_inset: f32,
}

pub(super) fn layout(
  bands: PlotBands<'_>,
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  metrics: &mut TextMetrics,
) -> Option<DateLineLayout> {
  let axis = chart.date_axis?;
  let frame = bands.frame;
  let device = style.stroke_scale;
  let mut value_band_left = frame.x_pt
    + 6.5 * device
    + chart.value_axis_title.as_deref().map_or(0.0, |title| {
      word_chart_title_band(title, &style.value_axis_title, device, metrics)
    });
  let mut right = frame.x_pt + frame.width_pt - 11.0 * device;
  let mut top =
    frame.y_pt + bands.title + (11.0 * device).max(5.0 * device + bands.value_label_line * 0.5);
  let mut bottom_legend = 0.0;
  if !chart.legend_overlay {
    match chart.legend_position {
      Some(
        ChartLegendPosition::Left | ChartLegendPosition::Right | ChartLegendPosition::TopRight,
      ) => {
        if let Some(legend) = bands.side_legend {
          let reserve = legend.frame_width + 6.0 * device;
          if chart.legend_position == Some(ChartLegendPosition::Left) {
            value_band_left += reserve;
          } else {
            right -= reserve;
          }
          if chart.legend_position == Some(ChartLegendPosition::TopRight) {
            let count = cartesian_legend_entries(chart, style, bands.scale).len();
            top += legend.visible_rows_and_height(count).1;
            bottom_legend = 6.0 * device;
          }
        }
      }
      Some(ChartLegendPosition::Bottom | ChartLegendPosition::Top) => {
        let design = chart_layout_text(&style.legend, true);
        let slot =
          word_chart_symbol_line_height(metrics.vertical_metrics_for_text("Mg", design.as_ref()))
            * 0.99;
        let height =
          word_bottom_legend_reservation_with_slot(frame, chart, style, bands.scale, metrics, slot);
        if chart.legend_position == Some(ChartLegendPosition::Bottom) {
          bottom_legend = height;
        } else {
          top += height;
        }
      }
      None => {}
    }
  }
  let left = value_band_left + bands.value_label_width + bands.value_label_gap;
  let available_width = right - left;
  if available_width <= 0.0 {
    return None;
  }
  let mut ticks = date_axis_ticks(chart)?;
  let initial_count = ticks.len();
  let half_slot = ticks[0].position as f32;
  let text = chart_layout_text(&style.category_label, true);
  let vertical = metrics.vertical_metrics_for_text("0", text.as_ref());
  let mut body = HorizontalCategoryLabels {
    lines: Vec::new(),
    alignment_widths: Vec::new(),
    rotation: 0.0,
    natural_line: word_chart_natural_line_height(vertical),
    label_gap: 0.0,
    band_height: 0.0,
  };
  let mut increment_budget = 500;
  if bands.category_labels_visible {
    let maximum_advance = |caption: &str, metrics: &mut TextMetrics| {
      word_chart_tick_label_width(caption, &text, metrics)
    };
    let label_width = ticks
      .iter()
      .map(|tick| maximum_advance(&tick.text, metrics))
      .fold(0.0, f32::max);
    let rotation = category_axis_text_rotation_degrees_for_layout(
      ChartLayoutProfile::Excel,
      axis.text_properties.as_deref(),
      available_width,
      initial_count,
      label_width,
      text.font_size_pt,
    );
    let (sin, cos) = rotation.to_radians().sin_cos();
    let horizontal = rotation.abs() <= f32::EPSILON;
    let minimum_spacing = if horizontal {
      // Horizontal dates can wrap between complete field words. Their
      // largest word and the two opposing text insets set the tick pitch.
      ticks
        .iter()
        .flat_map(|tick| tick.text.split_whitespace())
        .map(|word| maximum_advance(word, metrics))
        .fold(0.0, f32::max)
        + 6.0 * device
    } else {
      (body.natural_line + 3.0 * device) / sin.abs().max(f32::EPSILON)
    };
    increment_budget = ((available_width / minimum_spacing.max(device)).floor() as usize
      + usize::from(!chart.category_axis_shifted))
    .clamp(2, 500);
    ticks = date_axis_ticks_with_maximum_auto_increment_count(chart, increment_budget)?;
    body.rotation = rotation;
    body.label_gap =
      excel_chart::category_caption_gap(vertical, axis.label_offset.as_ref(), device);
    let slot = ticks.get(1).map_or(available_width, |tick| {
      available_width * (tick.position - ticks[0].position) as f32
    });
    body.lines = ticks
      .iter()
      .map(|tick| {
        if horizontal {
          word_chart_text_lines(
            &tick.text,
            &text,
            (slot - 6.0 * device).max(device),
            metrics,
          )
        } else {
          vec![tick.text.clone()]
        }
      })
      .collect();
    body.band_height = body.label_gap
      + body
        .lines
        .iter()
        .map(|lines| {
          let width = lines
            .iter()
            .map(|line| maximum_advance(line, metrics))
            .fold(0.0, f32::max);
          width * sin.abs() + lines.len() as f32 * body.natural_line * cos.abs()
        })
        .fold(0.0, f32::max);
  }
  let padded_frame = ChartFrame {
    width_pt: right - frame.x_pt + 11.0 * device,
    ..frame
  };
  let (left, right) = body.endpoint_plot_bounds(
    padded_frame,
    (left, right),
    half_slot,
    &text,
    device,
    metrics,
  );
  let title_band = chart.category_axis_title.as_deref().map_or(0.0, |title| {
    word_chart_title_band(title, &style.category_axis_title, device, metrics)
  });
  let bottom_title_inset = bottom_legend + 11.0 * device;
  let bottom_inset = if bands.category_labels_visible {
    6.5 * device
  } else {
    8.0 * device
  };
  let bottom =
    frame.y_pt + frame.height_pt - bottom_legend - bottom_inset - title_band - body.band_height;
  Some(DateLineLayout {
    plot: PlotRect {
      left,
      top,
      width: right - left,
      height: bottom - top,
    },
    value_band_left: left - bands.value_label_width - bands.value_label_gap,
    body,
    ticks,
    increment_budget,
    bottom_title_inset,
  })
}

pub(super) fn lower_axis_titles(
  items: &mut Vec<PageItem>,
  frame: ChartFrame,
  plot: PlotRect,
  bottom_title_inset: f32,
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  metrics: &mut TextMetrics,
) {
  let device = style.stroke_scale;
  if let Some(title) = chart.value_axis_title.as_deref() {
    let paint = &style.value_axis_title;
    let line = word_chart_title_line_height(title, paint, metrics);
    let width = word_chart_tick_label_width(title, paint, metrics);
    let bounds = rotated_text_box_offsets(width, line, paint.rotation_deg);
    let automatic = PlotRect {
      left: frame.x_pt + 12.5 * device,
      top: plot.top + (plot.height - (bounds.3 - bounds.1)) * 0.5,
      width: bounds.2 - bounds.0,
      height: bounds.3 - bounds.1,
    };
    lower_fitted_axis_title(
      items,
      frame,
      automatic,
      (bounds.0, bounds.1),
      chart.value_axis_title_layout,
      title,
      paint,
    );
  }
  if let Some(title) = chart.category_axis_title.as_deref() {
    let paint = &style.category_axis_title;
    let line = word_chart_title_line_height(title, paint, metrics);
    let width = word_chart_tick_label_width(title, paint, metrics);
    let bounds = rotated_text_box_offsets(width, line, paint.rotation_deg);
    let automatic = PlotRect {
      left: plot.left + (plot.width - (bounds.2 - bounds.0)) * 0.5,
      top: frame.y_pt + frame.height_pt - bottom_title_inset - 1.5 * device - (bounds.3 - bounds.1),
      width: bounds.2 - bounds.0,
      height: bounds.3 - bounds.1,
    };
    lower_fitted_axis_title(
      items,
      frame,
      automatic,
      (bounds.0, bounds.1),
      chart.category_axis_title_layout,
      title,
      paint,
    );
  }
}
