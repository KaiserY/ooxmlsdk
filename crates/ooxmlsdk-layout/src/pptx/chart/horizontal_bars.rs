use super::excel_chart::{TickDefaults, category_minor_tick_slots, push_tick_path, tick_lines};
use super::*;
use crate::render::chart::LinearAxisScale;

pub(super) fn is_planar_bar_chart(chart: &ClusteredColumnChart<'_>) -> bool {
  chart.view_3d.is_none()
    && chart
      .series
      .iter()
      .all(|series| series.kind == ChartSeriesKind::Bar && !series.is_3d)
}

pub(super) fn empty_stack_value(
  host: crate::render::chart::ChartHostApplication,
  series: &crate::render::chart::ClusteredColumnSeries<'_>,
  category_index: usize,
) -> f64 {
  // PowerPoint reserves a one-based category value for an empty horizontal
  // bar series when stacking. Only actual numeric points paint segments.
  if host == crate::render::chart::ChartHostApplication::Presentation
    && series.kind == ChartSeriesKind::Bar
    && !series.is_3d
    && series.values.is_empty()
  {
    category_index as f64 + 1.0
  } else {
    0.0
  }
}

pub(super) fn automatic_layout(
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
) -> bool {
  style.layout_profile == ChartLayoutProfile::PowerPoint
    && automatic_cartesian_frame(chart)
    && chart.title_layout.is_none()
    && chart.title_rotation_deg.abs() <= f32::EPSILON
    && chart.legend_layout.is_none()
    && !chart.legend_overlay
    && matches!(
      chart.legend_position,
      None | Some(ChartLegendPosition::Right)
    )
    && chart.category_axis_shifted
    && chart.category_axis.is_some_and(|axis| {
      axis.axis_position.val == c::AxisPositionValues::Left
        && category_axis_text_rotation_degrees(axis.text_properties.as_deref()) == 0.0
        && axis.tick_label_position.as_ref().is_none_or(|position| {
          matches!(
            position.val,
            None | Some(c::TickLabelPositionValues::NextTo | c::TickLabelPositionValues::None)
          )
        })
    })
    && chart.value_axis.is_some_and(|axis| {
      axis.axis_position.val == c::AxisPositionValues::Bottom
        && category_axis_text_rotation_degrees(axis.text_properties.as_deref()) == 0.0
        && axis.tick_label_position.as_ref().is_none_or(|position| {
          matches!(
            position.val,
            None | Some(c::TickLabelPositionValues::NextTo | c::TickLabelPositionValues::None)
          )
        })
    })
    && chart
      .series
      .iter()
      .all(|series| series.kind == ChartSeriesKind::Bar && !series.is_3d)
}

pub(super) fn manual_inner_layout(
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
) -> bool {
  style.layout_profile == ChartLayoutProfile::PowerPoint
    && planar_cartesian_frame(chart)
    && chart
      .plot_layout
      .is_some_and(|layout| layout.targets_inner_plot)
    && chart.title.is_none()
    && chart.category_axis_shifted
    && chart.category_axis.is_some_and(|axis| {
      matches!(
        axis.axis_position.val,
        c::AxisPositionValues::Left | c::AxisPositionValues::Bottom
      ) && category_axis_text_rotation_degrees(axis.text_properties.as_deref()) == 0.0
    })
    && chart.value_axis.is_some_and(|axis| {
      matches!(
        axis.axis_position.val,
        c::AxisPositionValues::Bottom | c::AxisPositionValues::Left
      ) && category_axis_text_rotation_degrees(axis.text_properties.as_deref()) == 0.0
    })
    && chart
      .series
      .iter()
      .all(|series| series.kind == ChartSeriesKind::Bar && !series.is_3d)
}

#[derive(Clone, Copy)]
pub(super) struct CaptionBands {
  pub category_line: f32,
  pub value_line: f32,
}

impl CaptionBands {
  pub(super) fn measure(style: &ClusteredColumnStyle, metrics: &mut TextMetrics) -> Self {
    let line = |style: &TextStyle, metrics: &mut TextMetrics| {
      let design = chart_layout_text(style, true);
      word_chart_symbol_line_height(metrics.vertical_metrics_for_text("0", design.as_ref()))
    };
    Self {
      category_line: line(&style.category_label, metrics),
      value_line: line(&style.value_label, metrics),
    }
  }

  pub(super) fn category_label_gap(
    self,
    axis: Option<&c::CategoryAxis>,
    worksheet_device_scale: Option<f32>,
  ) -> f32 {
    let Some(device) = worksheet_device_scale else {
      return self.category_line * (0.51 + category_label_offset(axis) / 400.0);
    };
    excel_category_label_gap(axis, self.category_line, device, 0.76 * self.category_line)
  }

  pub(super) fn level_metrics(self, axis: Option<&c::CategoryAxis>, device: f32) -> (f32, f32) {
    (
      self.category_line,
      self.category_label_gap(axis, None) + LEVEL_INSET_PT * device,
    )
  }

  pub(super) fn worksheet_category_stride(
    self,
    axis: &c::CategoryAxis,
    pitch: f32,
    clearance: f32,
  ) -> usize {
    axis.tick_label_skip.as_ref().map_or_else(
      || ((self.category_line + clearance) / pitch).ceil().max(1.0) as usize,
      |skip| skip.val.max(1) as usize,
    )
  }
}

fn category_label_offset(axis: Option<&c::CategoryAxis>) -> f32 {
  axis
    .and_then(|axis| axis.label_offset.as_ref())
    .and_then(|offset| offset.val)
    .map_or(100.0, f32::from)
}

pub(super) fn excel_category_label_gap(
  axis: Option<&c::CategoryAxis>,
  line: f32,
  device: f32,
  default_gap: f32,
) -> f32 {
  let step = (line * 0.25).max(3.0 * device);
  (default_gap + (category_label_offset(axis) / 100.0 - 1.0) * step).max(0.0)
}

pub(super) fn resolve_manual_plot(
  frame: ChartFrame,
  requested: PlotRect,
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  bands: CaptionBands,
  tick_labels: &[(f64, String)],
  metrics: &mut TextMetrics,
) -> (PlotRect, f32) {
  let device = style.stroke_scale;
  let value_labels_visible = chart.value_axis.is_some_and(|axis| {
    value_axis_is_visible(axis)
      && axis
        .tick_label_position
        .as_ref()
        .is_none_or(|position| position.val != Some(c::TickLabelPositionValues::None))
  });
  let right_inset = if value_labels_visible {
    let design = chart_layout_text(&style.value_label, true);
    let last_half = tick_labels.last().map_or(0.0, |(_, label)| {
      word_chart_tick_label_width(label, &design, metrics) * 0.5
    });
    6.0 * device + last_half
  } else {
    0.0
  };
  let bottom_inset = if value_labels_visible {
    1.5 * device + bands.value_line * (1.05 + LABEL_GAP_IN_LINES)
  } else {
    0.0
  };
  let requested_right = requested.left + requested.width;
  let requested_bottom = requested.top + requested.height;
  let right = requested_right.min(frame.x_pt + frame.width_pt - right_inset);
  let bottom_limit = (frame.y_pt + frame.height_pt - bottom_inset).max(frame.y_pt);
  let mut left = (right - requested.width).max(frame.x_pt);
  let mut caption_top_extension = 0.0;
  let gap = bands.category_label_gap(chart.category_axis, None);
  let mut caption_width = (left - frame.x_pt - 1.5 * device - gap).max(0.0);
  if let Some(axis) = chart.category_axis.filter(|axis| {
    category_axis_is_visible(axis)
      && axis
        .tick_label_position
        .as_ref()
        .is_none_or(|position| position.val != Some(c::TickLabelPositionValues::None))
  }) {
    let nominal = chart_layout_text(&style.category_label, true);
    let longest = chart
      .categories
      .iter()
      .map(|category| word_chart_tick_label_width(category, &nominal, metrics))
      .fold(0.0, f32::max);
    let reflow = longest > caption_width
      && (requested_right > right
        || requested_bottom > bottom_limit
        || requested.width < caption_width
        || chart
          .categories
          .iter()
          .flat_map(|category| category.split_whitespace())
          .any(|word| word_chart_tick_label_width(word, &nominal, metrics) > caption_width));
    if reflow {
      // Allow both the categories and the plot half the constrained width.
      // The longest wrapped line determines the occupied caption band.
      let available = ((right - frame.x_pt - 9.0 * device) * 0.5).max(1.0);
      let mut occupied = 0.0_f32;
      let mut multiline = false;
      for category in &chart.categories {
        let lines = bar_category_caption_lines(category, axis, available, &nominal, metrics);
        multiline |= lines.len() > 1;
        for line in lines {
          occupied = occupied.max(word_chart_tick_label_width(&line, &nominal, metrics));
        }
      }
      left = (frame.x_pt + 1.5 * device + gap + occupied.min(available)).min(right);
      caption_width = available;
      if multiline {
        // Reflowing captions extends the vertical footprint by the excess
        // of one natural line over the measured chart clearance. Independent
        // Arial and Calibri font controls retain the same physical clearance.
        let line =
          word_chart_natural_line_height(metrics.vertical_metrics_for_text("Mg", nominal.as_ref()));
        caption_top_extension = (line - 12.04 * device).max(0.0);
      }
    }
  }
  let caption_bottom_extension = if value_labels_visible {
    0.0
  } else {
    caption_top_extension
  };
  let height = (requested.height + caption_top_extension + caption_bottom_extension)
    .min(bottom_limit - frame.y_pt);
  let top = (requested.top - caption_top_extension).clamp(frame.y_pt, bottom_limit - height);
  (
    PlotRect {
      left,
      top,
      width: right - left,
      height,
    },
    caption_width,
  )
}

// A grouped axis starts at the 5pt chart inset. Each separator encloses
// the caption, the axis gap and one extra half of a 1.5pt text inset.
pub(super) const LEVEL_INSET_PT: f32 = 0.75;

pub(super) struct Categories<'a> {
  pub count: usize,
  pub dates: Option<&'a [ChartCategoryTick]>,
  pub levels: &'a [VerticalCategoryLevelLayout],
}

#[derive(Clone, Copy)]
pub(super) struct Axes {
  pub(super) outer: PlotRect,
  category_band: f32,
  value_band: f32,
  pub bands: CaptionBands,
  value_labels_visible: bool,
  worksheet: bool,
}

impl Axes {
  pub(super) fn new(
    frame: ChartFrame,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    legend_reservation: (Option<ChartLegendPosition>, f32),
    value_labels_visible: bool,
    Categories {
      count: category_count,
      dates: date_ticks,
      levels,
    }: Categories,
    metrics: &mut TextMetrics,
  ) -> Self {
    let device = style.stroke_scale;
    let category_text = chart_layout_text(&style.category_label, true);
    let bands = CaptionBands::measure(style, metrics);
    let category_labels_visible = (chart.category_axis.is_some() || chart.date_axis.is_some())
      && horizontal_bar_captions_visible(chart);
    let worksheet = style.layout_profile == ChartLayoutProfile::Excel;
    let (position, reserved) = legend_reservation;
    let reserve = |side| {
      if position == Some(side) {
        reserved
      } else {
        0.0
      }
    };
    let parallel_sheet = style.chartsheet && chart.view_3d.is_some();
    let value_labels_on_top = worksheet && chart.category_axis_reversed;
    let bottom_band = if value_labels_visible {
      let reserve = if parallel_sheet {
        2.0 * excel_chart::axis_caption_gap(&style.value_label, metrics)
      } else {
        bands.value_line * (1.0 + LABEL_GAP_IN_LINES)
      };
      6.5 * device + reserve
    } else {
      11.0 * device
    };
    let category_end_band = if worksheet
      && style.excel_2007_chart_defaults
      && chart.view_3d.is_none()
      && category_labels_visible
    {
      // The legacy automatic viewport clears half the category label's
      // Windows line box at the end opposite the value captions. Native
      // 8–18pt label controls shift only this edge as the font grows.
      // Preserve the measured inset to a thousandth of a point. Rounding
      // it to a hundredth shifts individual bars across printer-dot ties.
      (7.644 * device + bands.category_line * 0.5).max(11.0 * device)
    } else {
      11.0 * device
    };
    let top = reserve(ChartLegendPosition::Top)
      + if value_labels_on_top {
        bottom_band
      } else {
        category_end_band
      };
    let bottom = reserve(ChartLegendPosition::Bottom)
      + if value_labels_on_top {
        category_end_band
      } else {
        bottom_band
      };
    let height = frame.height_pt - top - bottom;
    let category_band = if category_labels_visible {
      // The vertical bands determine which labels fit. Excel reserves
      // horizontal space for that same set of labels when sizing the plot.
      let stride = chart
        .category_axis
        .filter(|_| {
          worksheet
            && chart.view_3d.is_none()
            && chart.plot_layout.is_none()
            && chart.category_hierarchy.is_none()
            && date_ticks.is_none()
        })
        .map_or(1, |axis| {
          let clearance = if style.excel_2007_chart_defaults {
            0.5 * device
          } else {
            0.0
          };
          bands.worksheet_category_stride(axis, height / category_count.max(1) as f32, clearance)
        });
      let leaf_labels = chart
        .category_hierarchy
        .as_ref()
        .filter(|_| !levels.is_empty())
        .map(|hierarchy| hierarchy.expanded_level(0));
      let category_width = leaf_labels
        .as_deref()
        .unwrap_or(&chart.categories)
        .iter()
        .step_by(stride)
        .filter(|_| date_ticks.is_none())
        .chain(date_ticks.into_iter().flatten().map(|tick| &tick.text))
        .map(|label| word_chart_tick_label_width(label, &category_text, metrics))
        .fold(0.0, f32::max);
      let gap = if parallel_sheet {
        excel_category_label_gap(
          chart.category_axis,
          bands.category_line,
          device,
          excel_chart::axis_caption_gap(&style.category_label, metrics),
        )
      } else {
        bands.category_label_gap(chart.category_axis, worksheet.then_some(device))
      };
      if levels.is_empty() {
        6.5 * device + category_width + gap
      } else {
        (5.0 + LEVEL_INSET_PT) * device
          + category_width
          + gap
          + levels.iter().map(|level| level.band_width).sum::<f32>()
      }
    } else {
      11.0 * device
    };
    let left = 11.0 * device + reserve(ChartLegendPosition::Left);
    let right =
      11.0 * device + reserve(ChartLegendPosition::Right) + reserve(ChartLegendPosition::TopRight);
    Self {
      outer: PlotRect {
        left: frame.x_pt + left,
        top: frame.y_pt + top,
        width: frame.width_pt - left - right,
        height,
      },
      category_band: category_band - 11.0 * device,
      value_band: bottom_band - 11.0 * device,
      bands,
      value_labels_visible,
      worksheet,
    }
  }

  pub(super) fn with_side_value_labels(mut self, on_top: bool) -> Self {
    // Side captions need neither the bottom line box nor the half-width
    // of the first and last numeric captions at each end of the plot.
    if on_top {
      self.outer.top -= self.value_band;
    }
    self.outer.height += self.value_band;
    self.value_labels_visible = false;
    self
  }
  pub(super) fn increment_budget(self, value_text: &TextStyle) -> usize {
    // Native width and font controls place six intervals at 22.8 em on
    // the outer plot, before either category labels or numeric endpoints.
    let nominal = chart_layout_text(value_text, true);
    maximum_horizontal_numeric_intervals(self.outer.width, nominal.font_size_pt)
  }

  pub(super) fn fit_manual_plot(
    self,
    frame: ChartFrame,
    requested: PlotRect,
    automatic: PlotRect,
    chart: &ClusteredColumnChart<'_>,
    device: f32,
    scale: LinearAxisScale,
  ) -> (PlotRect, f32) {
    let inset = |caption: f32| {
      if self.value_labels_visible || caption > 0.0 {
        6.0 * device + caption
      } else {
        0.0
      }
    };
    let left = inset(automatic.left - self.outer.left);
    let right = inset(self.outer.left + self.outer.width - (automatic.left + automatic.width));
    let value_band = if self.value_labels_visible {
      1.5 * device + self.bands.value_line * (1.0 + LABEL_GAP_IN_LINES)
    } else {
      0.0
    };
    let (top, bottom) = if chart.category_axis_reversed {
      (value_band, 0.0)
    } else {
      (0.0, value_band)
    };

    // An authored category caption may straddle the chart edge. Excel
    // refits the plot with the whole caption band once its near end no
    // longer fits. The opposite numeric endpoint keeps its own clearance.
    let near = 1.5 * device
      + self
        .bands
        .category_label_gap(chart.category_axis, Some(device));
    let crossing = 0.0_f64.clamp(scale.minimum, scale.maximum);
    let category_at_start = crossing == scale.minimum;
    let at_edge = category_at_start || crossing == scale.maximum;
    let category_right = category_at_start == scale.reversed;
    let visible = at_edge && horizontal_bar_captions_visible(chart);
    let left_trigger = if visible && !category_right {
      left.min(near)
    } else {
      left
    };
    let right_trigger = if visible && category_right {
      right.min(near)
    } else {
      right
    };
    let x = requested.left - frame.x_pt;
    let y = requested.top - frame.y_pt;
    let horizontal_fits =
      x >= left_trigger && x + requested.width <= frame.width_pt - right_trigger;
    if horizontal_fits && y >= top && y + requested.height <= frame.height_pt - bottom {
      return (requested, 0.0);
    }
    // A vertical refit trims the authored horizontal edges to the caption
    // bands. A horizontal collision translates the full width when it fits.
    let width = if horizontal_fits {
      ((x + requested.width).min(frame.width_pt - right) - x.max(left)).max(0.0)
    } else {
      requested
        .width
        .min((frame.width_pt - left - right).max(0.0))
    };
    let height = requested
      .height
      .min((frame.height_pt - top - bottom).max(0.0));
    // On refit Excel chooses the unit on the outer rectangle, including
    // both end captions. A 9pt label can consequently gain five ticks
    // when only the authored vertical position changes.
    let plot = PlotRect {
      left: frame.x_pt + x.clamp(left, (frame.width_pt - width - right).max(left)),
      top: frame.y_pt + y.clamp(top, (frame.height_pt - height - bottom).max(top)),
      width,
      height,
    };
    (plot, left + right)
  }

  pub(super) fn plot(
    self,
    tick_labels: &[(f64, String)],
    scale: LinearAxisScale,
    value_text: &TextStyle,
    metrics: &mut TextMetrics,
  ) -> PlotRect {
    let text = chart_layout_text(value_text, true);
    let mut endpoint_width = |tick: Option<&(f64, String)>| {
      tick
        .filter(|_| self.value_labels_visible)
        .map_or(0.0, |(_, label)| {
          word_chart_tick_label_width(label, &text, metrics) * 0.5
        })
    };
    let first = endpoint_width(tick_labels.first());
    let last = endpoint_width(tick_labels.last());
    let (left_end, right_end) = if scale.reversed {
      (last, first)
    } else {
      (first, last)
    };
    let crossing = 0.0_f64.clamp(scale.minimum, scale.maximum);
    let (category_left, category_right) = if !self.worksheet {
      (self.category_band, 0.0)
    } else if crossing == scale.minimum {
      if scale.reversed {
        (0.0, self.category_band)
      } else {
        (self.category_band, 0.0)
      }
    } else if crossing == scale.maximum {
      if scale.reversed {
        (self.category_band, 0.0)
      } else {
        (0.0, self.category_band)
      }
    } else {
      (0.0, 0.0)
    };
    let left = self.outer.left + left_end.max(category_left);
    let right = self.outer.left + self.outer.width - right_end.max(category_right);
    PlotRect {
      left,
      width: right - left,
      ..self.outer
    }
  }
}

pub(super) const LABEL_GAP_IN_LINES: f32 = 0.52;

#[derive(Clone, Copy)]
pub(super) struct WorksheetAxes {
  pub plot: PlotRect,
  pub scale: LinearAxisScale,
  pub category_count: usize,
}

pub(super) struct AxisScene<'a> {
  pub items: &'a mut Vec<PageItem>,
  pub camera: Chart3DProjection,
  pub mesh: Option<&'a mut word_pie_scene::Scene>,
}

pub(super) struct AxisTicks<'a> {
  pub values: &'a [(f64, String)],
  pub dates: Option<&'a [ChartCategoryTick]>,
  pub date_increment_budget: usize,
}

impl WorksheetAxes {
  fn category_axis_x(self, chart: &ClusteredColumnChart<'_>) -> f32 {
    let crossing = word_horizontal_bar_category_axis_crossing_value(chart, self.scale);
    value_x(crossing, self.scale, self.plot)
  }

  fn category_boundary_y(self, slot: f32, reversed: bool) -> f32 {
    let fraction = slot / self.category_count.max(1) as f32;
    let position = if reversed { fraction } else { 1.0 - fraction };
    fixed_chart_data_edge(
      self.plot.top + self.plot.height * position,
      position > 0.0 && position < 1.0,
    )
  }

  fn value_tick_x(self, value: f64) -> f32 {
    fixed_chart_data_edge(
      value_x(value, self.scale, self.plot),
      value > self.scale.minimum && value < self.scale.maximum,
    )
  }

  fn axis_pen(style: &ClusteredColumnStyle, index: usize) -> ChartAxisPen<'_> {
    ChartAxisPen {
      stroke: Some(&style.planar_axis_strokes[index]),
      width_pt: 0.75 * style.stroke_scale,
      color: style.gridline_color,
    }
  }

  pub(super) fn lower_grid(
    self,
    items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    ticks: &[(f64, String)],
  ) {
    let plot = self.plot;
    let category_axis_paints = chart.category_axis.is_some_and(category_axis_is_visible)
      && style.planar_axis_strokes[0] != crate::common::ShapeStyleValue::NoPaint;
    let value_axis_paints = chart.value_axis.is_some_and(value_axis_is_visible)
      && style.planar_axis_strokes[1] != crate::common::ShapeStyleValue::NoPaint;
    if let Some(axis) = chart.value_axis {
      let crossing = category_axis_paints
        .then(|| word_horizontal_bar_category_axis_crossing_value(chart, self.scale));
      let x_line = |value| {
        let x = self.value_tick_x(value);
        (
          common_point(x, plot.top),
          common_point(x, plot.top + plot.height),
        )
      };
      if let Some(stroke) = &style.value_minor_gridline {
        let stroke = crate::common::ShapeStyleValue::Paint(stroke.clone());
        let pen = ChartAxisPen {
          stroke: Some(&stroke),
          ..Self::axis_pen(style, 1)
        };
        let minor = value_axis_minor_ticks(
          self.scale,
          axis.minor_unit.as_ref().map(|unit| unit.val),
          crossing,
        );
        let distinct = minor.into_iter().filter(|value| {
          axis.major_gridlines.is_none()
            || !ticks
              .iter()
              .any(|(major, _)| (value - major).abs() <= self.scale.major_unit.abs() * 1e-9)
        });
        push_tick_path(items, pen, distinct.map(x_line));
      }
      if axis.major_gridlines.is_some() {
        let pen = ChartAxisPen {
          stroke: Some(&style.value_major_gridline_stroke),
          ..Self::axis_pen(style, 1)
        };
        let major = ticks
          .iter()
          .map(|(value, _)| *value)
          .filter(|v| Some(*v) != crossing);
        push_tick_path(items, pen, major.map(x_line));
      }
    }
    if let Some(stroke) = &style.category_major_gridline_stroke
      && chart.category_axis.is_some_and(category_axis_is_visible)
    {
      let stroke = crate::common::ShapeStyleValue::Paint(stroke.clone());
      let pen = ChartAxisPen {
        stroke: Some(&stroke),
        ..Self::axis_pen(style, 0)
      };
      let lines = (0..=self.category_count).filter_map(|slot| {
        if value_axis_paints && slot == 0 {
          return None;
        }
        let y = self.category_boundary_y(slot as f32, chart.category_axis_reversed);
        Some((
          common_point(plot.left, y),
          common_point(plot.left + plot.width, y),
        ))
      });
      push_tick_path(items, pen, lines);
    }
  }

  pub(super) fn lower_lines(
    self,
    items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    ticks: AxisTicks<'_>,
    bands: CaptionBands,
    mut scene: Option<AxisScene<'_>>,
  ) {
    let defaults = TickDefaults::for_layout(style);
    let plot = self.plot;
    let camera = scene.as_ref().map(|s| s.camera);
    let project = |x, y| camera.map_or((x, y), |camera| camera.project(x, y, 0.0));
    let mut edge = |items: &mut Vec<PageItem>, index, points: &[(f32, f32, f32)]| {
      if let Some(scene) = &mut scene {
        if let crate::common::ShapeStyleValue::Paint(stroke) = &style.planar_axis_strokes[index] {
          if let Some(mesh) = scene.mesh.as_deref_mut() {
            word_parallel_lines::bar_axis(mesh, scene.camera, points, stroke, style.stroke_scale);
          } else {
            word_parallel_lines::lower_styled_axis(
              scene.items,
              scene.camera,
              points,
              stroke,
              style.stroke_scale,
            );
          }
        }
      } else {
        let [(x, y, _), (end_x, end_y, _), ..] = points else {
          return;
        };
        Self::axis_pen(style, index).draw(items, (*x, *y), (*end_x, *end_y));
      }
    };
    if let Some(axis) = chart.value_axis.filter(|axis| value_axis_is_visible(axis)) {
      let pen = Self::axis_pen(style, 1);
      // The authored value is a one-based category index. Explicit
      // crossings measure outward ticks toward increasing category indices.
      let crossing = category_slot_crossing(chart);
      let slot = crossing.map_or(0.0, |value| {
        (value - 1.0).clamp(0.0, self.category_count as f64) as f32
      });
      let mut y = self.category_boundary_y(slot, chart.category_axis_reversed);
      // The axes sit just outside the physical planes. A coincident
      // gridline or floor outline keeps its original model coordinates.
      if let Some(camera) = camera.filter(|p| p.right_angle_axes)
        && (y - (plot.top + plot.height)).abs() < 0.001
      {
        y += camera.parallel_floor_input_offset();
      }
      edge(
        items,
        1,
        &[(plot.left, y, 0.0), (plot.left + plot.width, y, 0.0)],
      );
      let sign = if chart.category_axis_reversed ^ crossing.is_some() {
        -1.0
      } else {
        1.0
      };
      let length = bands.value_line * 0.26;
      let major = major_tick_offsets(defaults.major(axis.major_tick_mark.as_ref()), sign, length);
      let minor = major_tick_offsets(
        defaults.minor(axis.minor_tick_mark.as_ref()),
        sign,
        length * 0.75,
      );
      let point = |x, offset| {
        let (x, y) = project(x, y);
        common_point(x, y + offset)
      };
      let major_x = ticks
        .values
        .iter()
        .map(|(value, _)| self.value_tick_x(*value));
      let minor_x = minor
        .into_iter()
        .flat_map(|_| {
          value_axis_minor_ticks(
            self.scale,
            axis.minor_unit.as_ref().map(|unit| unit.val),
            None,
          )
        })
        .map(|value| self.value_tick_x(value));
      push_tick_path(
        items,
        pen,
        tick_lines(minor_x, minor, point).chain(tick_lines(major_x, major, point)),
      );
    }
    let category = chart
      .category_axis
      .filter(|axis| category_axis_is_visible(axis))
      .map(|axis| {
        (
          axis.major_tick_mark.as_ref(),
          axis.minor_tick_mark.as_ref(),
          axis
            .tick_mark_skip
            .as_ref()
            .map_or(1, |skip| skip.val.max(1) as usize),
        )
      })
      .or_else(|| {
        chart
          .date_axis
          .filter(|axis| date_axis_is_visible(axis))
          .map(|axis| {
            (
              axis.major_tick_mark.as_ref(),
              axis.minor_tick_mark.as_ref(),
              1,
            )
          })
      });
    if let Some((major_mark, minor_mark, skip)) = category {
      let pen = Self::axis_pen(style, 0);
      let mut x = self.category_axis_x(chart);
      if let Some(camera) = camera.filter(|p| p.right_angle_axes)
        && (x - plot.left).abs() < 0.001
      {
        x -= 2.0 * camera.parallel_plane_guard() * camera.input.width / camera.model_width;
      }
      let top = plot.top;
      let bottom = plot.top + plot.height;
      // The wall outline owns the receding boundary of the scene.
      edge(items, 0, &[(x, top, 0.0), (x, bottom, 0.0)]);
      let sign = if self.scale.reversed { 1.0 } else { -1.0 };
      let length = bands.category_line * 0.26;
      let major = major_tick_offsets(defaults.major(major_mark), sign, length);
      let minor = major_tick_offsets(defaults.minor(minor_mark), sign, length * 0.75);
      let y_at = |slot| self.category_boundary_y(slot, chart.category_axis_reversed);
      let major_y = (0..=self.category_count)
        .step_by(skip)
        .map(|slot| y_at(slot as f32));
      let minor_y = category_minor_tick_slots(self.category_count, skip).map(y_at);
      let point = |y, offset| {
        let (x, y) = project(x, y);
        common_point(x + offset, y)
      };
      if let Some(dates) = ticks.dates {
        let y = |f: f64| {
          plot.top
            + (if chart.category_axis_reversed {
              f
            } else {
              1.0 - f
            }) as f32
              * plot.height
        };
        // A shifted axis has a closing mark only when the final
        // boundary falls on a major interval, even for explicit steps.
        let closing = chart.category_axis_shifted
          && match dates {
            [.., previous, last] => {
              (2.0 * last.gridline_position - previous.gridline_position - 1.0).abs() < 1e-9
            }
            [only] => (only.position - 0.5).abs() < 1e-9,
            [] => false,
          };
        let boundaries = dates
          .iter()
          .map(|tick| tick.gridline_position)
          .chain(closing.then_some(1.0));
        let positions = minor.and_then(|_| {
          date_axis_minor_tick_positions_with_maximum_auto_increment_count(
            chart,
            ticks.date_increment_budget,
          )
        });
        let minor_y = positions
          .into_iter()
          .flatten()
          .filter(|p| {
            dates
              .binary_search_by(|t| t.gridline_position.total_cmp(p))
              .is_err()
          })
          .map(y);
        push_tick_path(
          items,
          pen,
          tick_lines(minor_y, minor, point).chain(tick_lines(boundaries.map(y), major, point)),
        );
        return;
      }
      push_tick_path(
        items,
        pen,
        tick_lines(minor_y, minor, point).chain(tick_lines(major_y, major, point)),
      );
    }
  }
}

pub(super) fn category_slot_crossing(chart: &ClusteredColumnChart<'_>) -> Option<f64> {
  match chart.value_axis?.value_axis_choice.as_ref()? {
    c::ValueAxisChoice::CrossesAt(crossing) if crossing.val.is_finite() => Some(crossing.val),
    _ => None,
  }
}
