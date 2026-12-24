use super::{
  CartesianAxisScales, ChartAxisPen, ChartFrame, ClusteredColumnChart, ClusteredColumnStyle,
  HorizontalAxisTickContext, PlotRect, TextMetrics, VerticalAxisTickContext, axis_tick_values,
  axis_value_ratio, cartesian_axis_outline_visible, cartesian_scale_values,
  centered_chart_caption_offset, chart_has_visible_line_legend_entry,
  excel_chart::SideAxisBands,
  excel_chart::{CategoryLabelFit, CategoryLabelSpace, worksheet_category_labels},
  lower_horizontal_axis_major_ticks, lower_vertical_axis_major_ticks, major_tick_offsets,
  maximum_natural_line_increment_count, measured_horizontal_legend_height,
  measured_scatter_vertical_insets, push_text, scale_tick_labels, scatter_axis_tick_labels,
  scatter_x_axis_values, value_axis_display_unit, value_axis_is_visible, value_axis_minor_ticks,
  value_x, value_y, vertical_axis_number_format_code, word_category_axis_crossing_value,
  word_chart_natural_line_height, word_chart_text_baseline_adjustment, word_chart_tick_label_width,
};
use crate::common::ShapeStyleValue;
use crate::model::{PageItem, RgbColor, TextStyle};
use crate::render::chart::{
  ChartLegendPosition, ChartSeriesKind, LinearAxisScale, excel_linear_value_axis_scale,
  excel_scatter_axis_scale,
};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart as c;
use std::borrow::Cow;

#[derive(Clone, Copy)]
pub(crate) struct CategoryScatterAxisSets {
  pub(crate) scatter: usize,
  category: usize,
}

impl CategoryScatterAxisSets {
  pub(crate) fn from_chart(chart: &ClusteredColumnChart<'_>) -> Option<Self> {
    if chart.axis_sets.len() != 2
      || chart.view_3d.is_some()
      || chart.series.iter().any(|series| {
        series.is_3d
          || !matches!(
            series.kind,
            ChartSeriesKind::Scatter
              | ChartSeriesKind::Area
              | ChartSeriesKind::Line
              | ChartSeriesKind::Column
          )
      })
    {
      return None;
    }
    let scatter = chart
      .axis_sets
      .iter()
      .position(|axes| axes.horizontal_value_axis.is_some())?;
    let category = chart
      .axis_sets
      .iter()
      .position(|axes| axes.category_axis.is_some())?;
    (scatter != category).then_some(Self { scatter, category })
  }

  pub(super) fn share_vertical_domain(
    self,
    chart: &ClusteredColumnChart<'_>,
    scales: &mut [CartesianAxisScales],
    category_count: usize,
    interval_budget: usize,
  ) {
    let Some((visible_numeric, category_axis)) = chart.axis_sets[self.scatter]
      .vertical_value_axis
      .zip(chart.axis_sets[self.category].vertical_value_axis)
      .filter(|(numeric, category)| {
        value_axis_is_visible(numeric) && !value_axis_is_visible(category)
      })
    else {
      return;
    };
    let category = scales[self.category].y;
    if category_axis.scaling.log_base.is_some() {
      return;
    }
    // Excel first scales the category series on their authored domain.
    // The surviving numeric axis then includes that complete extent
    // before applying its own padding and interval calculation.
    let values = cartesian_scale_values(chart, category_count, self.scatter);
    if let Some(shared) = excel_linear_value_axis_scale(
      values
        .into_iter()
        .chain([category.minimum, category.maximum]),
      visible_numeric,
      interval_budget,
    ) {
      scales[self.scatter].y = shared;
      scales[self.category].y = LinearAxisScale {
        major_unit: category.major_unit,
        ..shared
      };
    }
  }
}

pub(crate) fn uses_automatic_layout(chart: &ClusteredColumnChart<'_>) -> bool {
  let single_axes = chart.axis_sets.len() == 1;
  if chart.plot_layout.is_some()
    || chart
      .title_layout
      .is_some_and(|layout| !single_axes || layout.width.is_some() || layout.height.is_some())
    || chart.title_rotation_deg.abs() > f32::EPSILON
    || chart.legend_layout.is_some()
    || chart.view_3d.is_some()
    || chart.data_table.is_some()
    || !chart.series.iter().all(|series| {
      series.kind == ChartSeriesKind::Scatter
        || (single_axes && series.kind == ChartSeriesKind::Bubble)
    })
    || chart.horizontal_value_axis.is_none()
    || chart.value_axis.is_none()
  {
    return false;
  }
  match chart.axis_sets.as_slice() {
    [_] => {
      if chart.category_axis_title.is_some() || chart.value_axis_title.is_some() {
        has_titled_outer_axes(chart)
      } else {
        matches!(
          chart.legend_position,
          None | Some(ChartLegendPosition::Top | ChartLegendPosition::Bottom)
        ) || (chart.title.is_none()
          && chart
            .series
            .iter()
            .all(|series| series.kind == ChartSeriesKind::Scatter)
          && chart_has_visible_line_legend_entry(chart))
      }
    }
    [primary, secondary] => {
      let Some((primary_y, secondary_y)) = primary
        .vertical_value_axis
        .zip(secondary.vertical_value_axis)
      else {
        return false;
      };
      chart.category_axis_title.is_none()
        && matches!(
          chart.legend_position,
          None
            | Some(
              ChartLegendPosition::Left
                | ChartLegendPosition::Right
                | ChartLegendPosition::TopRight
            )
        )
        && primary
          .horizontal_value_axis
          .is_some_and(|x| x.scaling.log_base.is_none())
        && secondary
          .horizontal_value_axis
          .is_none_or(|x| !value_axis_is_visible(x))
        && primary_y.axis_position.val == c::AxisPositionValues::Left
        && secondary_y.axis_position.val == c::AxisPositionValues::Right
        && [primary_y, secondary_y].into_iter().all(|axis| {
          axis.scaling.log_base.is_none()
            && axis.display_units.is_none()
            && matches!(
              axis
                .tick_label_position
                .as_ref()
                .and_then(|label| label.val),
              None | Some(c::TickLabelPositionValues::NextTo | c::TickLabelPositionValues::None)
            )
        })
        && chart.value_axis_title_layout.is_none()
        && chart.additional_axis_titles.iter().all(|title| {
          title.layout.is_none()
            && secondary_y
              .title
              .as_deref()
              .is_some_and(|source| std::ptr::eq(source, title.source))
        })
    }
    _ => false,
  }
}

pub(crate) fn uses_manual_plot(chart: &ClusteredColumnChart<'_>) -> bool {
  chart.plot_layout.is_some()
    && chart.axis_sets.len() == 1
    && chart.horizontal_value_axis.is_some()
    && chart.value_axis.is_some()
    && chart
      .series
      .iter()
      .all(|series| series.kind == ChartSeriesKind::Scatter)
}

pub(crate) fn has_titled_outer_axes(chart: &ClusteredColumnChart<'_>) -> bool {
  chart.axis_sets.len() == 1
    && (chart.category_axis_title.is_some() || chart.value_axis_title.is_some())
    && chart.category_axis_title_layout.is_none()
    && chart.value_axis_title_layout.is_none()
    && chart.legend_position.is_none()
    && chart.horizontal_value_axis.is_some_and(|axis| {
      axis.axis_position.val == c::AxisPositionValues::Bottom && value_axis_is_visible(axis)
    })
    && chart.value_axis.is_some_and(|axis| {
      axis.axis_position.val == c::AxisPositionValues::Left && value_axis_is_visible(axis)
    })
}

pub(super) fn frame_inside_legend(
  frame: ChartFrame,
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  top_right_legend_height: Option<f32>,
  metrics: &mut TextMetrics,
) -> ChartFrame {
  let position = chart.legend_position.filter(|_| !chart.legend_overlay);
  if let Some(height) = top_right_legend_height {
    // The upper-right legend lifts the plot's top reservation by its row
    // height and leaves six points of clearance below the axis captions.
    return ChartFrame {
      y_pt: frame.y_pt + height,
      height_pt: (frame.height_pt - height - 6.0 * style.stroke_scale).max(0.0),
      ..frame
    };
  }
  let band = match position {
    Some(ChartLegendPosition::Top | ChartLegendPosition::Bottom) => {
      let natural_line =
        word_chart_natural_line_height(metrics.vertical_metrics_for_text("Mg", &style.legend));
      measured_horizontal_legend_height(natural_line, style.stroke_scale) + 6.0 * style.stroke_scale
    }
    Some(ChartLegendPosition::TopRight) => 6.0 * style.stroke_scale,
    _ => return frame,
  };
  ChartFrame {
    y_pt: if matches!(
      position,
      Some(ChartLegendPosition::Top | ChartLegendPosition::TopRight)
    ) {
      frame.y_pt + band
    } else {
      frame.y_pt
    },
    height_pt: (frame.height_pt - band).max(0.0),
    ..frame
  }
}

fn numeric_line(style: &TextStyle, metrics: &mut TextMetrics) -> f32 {
  word_chart_natural_line_height(metrics.vertical_metrics_for_text("0", style))
}

#[derive(Clone, Copy)]
struct AxisPlacement {
  crossing: f64,
  label_anchor: Option<(f32, bool)>,
}

impl AxisPlacement {
  fn new(
    axis: &c::ValueAxis,
    perpendicular: LinearAxisScale,
    labels_trailing: bool,
    bubble: bool,
  ) -> Self {
    let between_bubbles = bubble
      && perpendicular.logarithmic_base.is_none()
      && axis
        .cross_between
        .as_ref()
        .is_some_and(|between| between.val == c::CrossBetweenValues::Between);
    // A between-category crossing in Excel bubble charts is half a slot
    // before the authored value. Apply the shift before limiting it to the
    // axis range, including when the crossing defaults to zero.
    let crossing = match (between_bubbles, axis.value_axis_choice.as_ref()) {
      (
        true,
        None
        | Some(c::ValueAxisChoice::Crosses(c::Crosses {
          val: c::CrossesValues::AutoZero,
        })),
      ) => (-0.5_f64).clamp(perpendicular.minimum, perpendicular.maximum),
      (true, Some(c::ValueAxisChoice::CrossesAt(value))) if value.val.is_finite() => {
        (value.val - 0.5).clamp(perpendicular.minimum, perpendicular.maximum)
      }
      _ => word_category_axis_crossing_value(Some(axis), perpendicular),
    };
    let ratio = axis_value_ratio(crossing, perpendicular) as f32;
    let position = if perpendicular.reversed {
      1.0 - ratio
    } else {
      ratio
    };
    use c::TickLabelPositionValues as Label;
    let label_anchor = if value_axis_is_visible(axis) {
      match axis
        .tick_label_position
        .as_ref()
        .and_then(|position| position.val)
      {
        Some(Label::None) => None,
        Some(Label::High) => Some((1.0, true)),
        Some(Label::Low) => Some((0.0, false)),
        _ => Some((
          position,
          labels_trailing || (bubble && position >= 1.0 - f32::EPSILON),
        )),
      }
    } else {
      None
    };
    Self {
      crossing,
      label_anchor,
    }
  }
}

pub(super) struct CategoryScatterCaptions<'a> {
  plot: PlotRect,
  categories: Option<CategoryCaptions>,
  horizontal: NumericAxis<'a>,
  vertical: NumericAxis<'a>,
  horizontal_top: f32,
}

struct CategoryCaptions {
  labels: super::HorizontalCategoryLabels,
  anchor: f32,
  above: bool,
}

impl<'a> CategoryScatterCaptions<'a> {
  pub(super) fn measure(
    chart: &ClusteredColumnChart<'a>,
    frame: ChartFrame,
    plot: PlotRect,
    scales: &[CartesianAxisScales],
    style: &ClusteredColumnStyle,
    metrics: &mut TextMetrics,
  ) -> Option<Self> {
    let numeric_text = style.worksheet_scatter_x_label.as_ref()?;
    let sets = CategoryScatterAxisSets::from_chart(chart)?;
    let numeric = &chart.axis_sets[sets.scatter];
    let horizontal_model = numeric.horizontal_value_axis?;
    let vertical_model = numeric.vertical_value_axis?;
    let CartesianAxisScales { x, y } = scales[sets.scatter];
    let x = x?;
    let horizontal = NumericAxis {
      model: horizontal_model,
      scale: x,
      placement: AxisPlacement::new(horizontal_model, y, false, false),
      ticks: Cow::Owned(scatter_axis_tick_labels(chart, x)),
      line: numeric_line(numeric_text, metrics),
    };
    let vertical = NumericAxis {
      model: vertical_model,
      scale: y,
      placement: AxisPlacement::new(vertical_model, x, false, false),
      ticks: Cow::Owned(scale_tick_labels(
        y.minimum,
        y.maximum,
        y.major_unit,
        vertical_axis_number_format_code(chart, sets.scatter),
        y.logarithmic_base,
        value_axis_display_unit(vertical_model),
      )),
      line: numeric_line(&style.value_label, metrics),
    };
    let axis = chart.axis_sets[sets.category].category_axis?;
    let category_scale = scales[sets.category].y;
    use super::parallel_columns::AxisPosition;
    let crossing = AxisPosition::category_crossing(Some(axis), AxisPosition::At(0.0));
    let position = axis
      .tick_label_position
      .as_ref()
      .and_then(|position| position.val);
    let categories = (super::category_axis_is_visible(axis)
      && position != Some(c::TickLabelPositionValues::None))
    .then(|| {
      let label_crossing = crossing.labels(position);
      let anchor = value_y(
        label_crossing.value(category_scale),
        category_scale,
        plot.top,
        plot.height,
      );
      let above = label_crossing
        .edge(category_scale.reversed)
        .unwrap_or(axis.axis_position.val == c::AxisPositionValues::Top);
      let available = if above {
        anchor - frame.y_pt
      } else {
        frame.y_pt + frame.height_pt - anchor
      };
      let natural = numeric_line(&style.category_label, metrics);
      let count = chart.categories.len();
      let labels = worksheet_category_labels(
        axis,
        &chart.categories,
        CategoryLabelSpace {
          width: plot.width,
          height: (available - natural * 0.52).max(0.0),
          slot_count: count
            .saturating_sub(usize::from(!chart.category_axis_shifted))
            .max(1),
          fit: CategoryLabelFit::WholeSlots,
        },
        natural,
        &style.category_label,
        metrics,
      );
      CategoryCaptions {
        labels,
        anchor,
        above,
      }
    });
    let numeric_anchor = horizontal
      .placement
      .label_anchor
      .map_or(plot.top + plot.height, |(position, _)| {
        plot.top + (1.0 - position) * plot.height
      });
    let intervening_categories = categories.as_ref().map_or(0.0, |category| {
      if !category.above && (category.anchor - numeric_anchor).abs() <= f32::EPSILON {
        category.labels.band_height + category.labels.natural_line * 0.13
      } else {
        0.0
      }
    });
    let horizontal_top = numeric_anchor + intervening_categories;
    Some(Self {
      plot,
      categories,
      horizontal,
      vertical,
      horizontal_top,
    })
  }

  pub(super) fn title_band(&self) -> (f32, f32) {
    (
      self.horizontal_top + self.horizontal.line * 0.52,
      self.horizontal.line,
    )
  }

  pub(super) fn lower(
    &self,
    items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    metrics: &mut TextMetrics,
  ) {
    if let Some(category) = &self.categories {
      category.lower(items, chart, self.plot, &style.category_label, metrics);
    }
    self.vertical.lower_value_labels(
      items,
      self.plot,
      &style.value_label,
      AxisCaptionBaseline::NaturalAscent,
      metrics,
    );
    if let Some(numeric_text) = &style.worksheet_scatter_x_label {
      self.horizontal.lower_horizontal_labels(
        items,
        self.plot,
        (self.horizontal_top, 0.52),
        numeric_text,
        AxisCaptionBaseline::NaturalAscent,
        metrics,
      );
    }
  }
}

impl CategoryCaptions {
  fn lower(
    &self,
    items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    plot: PlotRect,
    text_style: &TextStyle,
    metrics: &mut TextMetrics,
  ) {
    let count = self.labels.lines.len();
    let mut paint = text_style.clone();
    paint.rotation_deg = self.labels.rotation;
    for (index, lines) in self.labels.lines.iter().enumerate() {
      let index = super::category_display_index(chart, index, count);
      let center = super::category_point_x(chart, index, count, plot);
      for (line_index, line) in lines.iter().enumerate() {
        let width = word_chart_tick_label_width(line, text_style, metrics);
        let (x, y, rotation_center) =
          self
            .labels
            .text_origin_on_side(center, self.anchor, width, line_index, self.above);
        let y = y + word_chart_text_baseline_adjustment(metrics, line, &paint);
        super::push_text_with_rotation_center(
          items,
          x,
          y,
          line.clone(),
          paint.clone(),
          rotation_center,
        );
      }
    }
  }
}

struct NumericAxis<'a> {
  model: &'a c::ValueAxis,
  scale: LinearAxisScale,
  placement: AxisPlacement,
  ticks: Cow<'a, [(f64, String)]>,
  line: f32,
}

#[derive(Clone, Copy)]
enum AxisCaptionBaseline {
  Printer,
  Centered,
  NaturalAscent,
}

impl AxisCaptionBaseline {
  fn text_offset(self, line: f32, style: &TextStyle, text: &str, metrics: &mut TextMetrics) -> f32 {
    match self {
      Self::Printer => word_chart_text_baseline_adjustment(metrics, text, style),
      Self::Centered => centered_chart_caption_offset(line, style, text, metrics) + line * 0.5,
      Self::NaturalAscent => {
        // The combined worksheet axes place captions with the natural
        // ascent. At 85% Times New Roman puts the baseline 2.68pt below
        // its value tick, independently of chart height and tick interval.
        let ascent = metrics.vertical_metrics_for_text(text, style).ascent_pt;
        super::chart_text_baseline_adjustment(ascent, metrics, text, style)
      }
    }
  }
}

impl NumericAxis<'_> {
  fn lower_horizontal_labels(
    &self,
    items: &mut Vec<PageItem>,
    plot: PlotRect,
    position: (f32, f32),
    style: &TextStyle,
    baseline: AxisCaptionBaseline,
    metrics: &mut TextMetrics,
  ) {
    let Some((_, above)) = self.placement.label_anchor else {
      return;
    };
    let (anchor, lower_gap) = position;
    let gap = self.line * if above { -1.565 } else { lower_gap };
    for (value, text) in self.ticks.iter() {
      let width = word_chart_tick_label_width(text, style, metrics);
      let x = value_x(*value, self.scale, plot) - width * 0.5;
      let y = anchor + gap + baseline.text_offset(self.line, style, text, metrics);
      push_text(items, x, y, text.clone(), style.clone());
    }
  }

  fn paints(&self) -> bool {
    value_axis_is_visible(self.model)
      && cartesian_axis_outline_visible(self.model.chart_shape_properties.as_deref())
  }

  fn has_grid(&self) -> bool {
    self
      .model
      .major_gridlines
      .as_deref()
      .is_some_and(|grid| cartesian_axis_outline_visible(grid.chart_shape_properties.as_deref()))
  }

  fn tick_band(&self, style: &TextStyle, metrics: &mut TextMetrics) -> f32 {
    self.line * 0.76
      + self
        .ticks
        .iter()
        .map(|(_, label)| word_chart_tick_label_width(label, style, metrics))
        .fold(0.0, f32::max)
  }

  fn endpoint_insets(&self, outer: f32, style: &TextStyle, metrics: &mut TextMetrics) -> [f32; 2] {
    if self.placement.label_anchor.is_none() {
      return [outer; 2];
    }
    let ends = if self.scale.reversed {
      [self.ticks.last(), self.ticks.first()]
    } else {
      [self.ticks.first(), self.ticks.last()]
    };
    ends.map(|tick| {
      outer
        + tick.map_or(0.0, |(_, text)| {
          word_chart_tick_label_width(text, style, metrics) * 0.5
        })
    })
  }

  fn minor_ticks(&self, outward: f32) -> Option<((f32, f32), Vec<f64>)> {
    let mark = self.model.minor_tick_mark.as_ref()?.val.unwrap_or_default();
    // Excel uses 2.15 pt at 9 pt Calibri and 2.86 pt at 12 pt. This follows
    // the axis label's measured line and includes the endpoints.
    let offsets = major_tick_offsets(mark, outward, self.line * 0.195)?;
    let unit = self.model.minor_unit.as_ref().map(|unit| unit.val);
    Some((offsets, value_axis_minor_ticks(self.scale, unit, None)))
  }

  fn lower_vertical(
    &self,
    items: &mut Vec<PageItem>,
    plot: PlotRect,
    x: f32,
    pen: ChartAxisPen<'_>,
    default_major_tick: Option<c::TickMarkValues>,
  ) {
    if self.paints() {
      let on_right = self.model.axis_position.val == c::AxisPositionValues::Right;
      pen.draw(items, (x, plot.top), (x, plot.top + plot.height));
      lower_vertical_axis_major_ticks(
        items,
        &self.ticks,
        VerticalAxisTickContext {
          axis: Some(self.model),
          default_tick_mark: default_major_tick,
          axis_x: x,
          tick_length_pt: self.line * 0.26,
          axis_on_right: on_right,
          scale: self.scale,
          plot_top: plot.top,
          plot_height: plot.height,
          pen,
        },
      );
      if let Some(((start, end), ticks)) = self.minor_ticks(if on_right { 1.0 } else { -1.0 }) {
        for value in ticks {
          let y = value_y(value, self.scale, plot.top, plot.height);
          pen.draw(items, (x + start, y), (x + end, y));
        }
      }
    }
  }

  fn lower_value_labels(
    &self,
    items: &mut Vec<PageItem>,
    plot: PlotRect,
    style: &TextStyle,
    baseline: AxisCaptionBaseline,
    metrics: &mut TextMetrics,
  ) {
    let Some((position, right)) = self.placement.label_anchor else {
      return;
    };
    let anchor = plot.left + position * plot.width;
    let gap = self.line * 0.76;
    for (value, text) in self.ticks.iter() {
      let width = word_chart_tick_label_width(text, style, metrics);
      let x = if right {
        anchor + gap
      } else {
        anchor - gap - width
      };
      let y = value_y(*value, self.scale, plot.top, plot.height)
        + baseline.text_offset(self.line, style, text, metrics)
        - self.line * 0.5;
      push_text(items, x, y, text.clone(), style.clone());
    }
  }
}

#[derive(Clone, Copy, Default)]
pub(super) struct PlotBands<'a> {
  pub(super) title: f32,
  pub(super) bottom_title: f32,
  pub(super) side: Option<&'a SideAxisBands>,
}

pub(super) struct Axes<'a> {
  pub(super) plot: PlotRect,
  horizontal: NumericAxis<'a>,
  vertical: NumericAxis<'a>,
  secondary: Option<NumericAxis<'a>>,
}

impl<'a> Axes<'a> {
  pub(super) fn measure(
    frame: ChartFrame,
    chart: &ClusteredColumnChart<'a>,
    style: &ClusteredColumnStyle,
    scales: CartesianAxisScales,
    vertical_ticks: &'a [(f64, String)],
    bands: PlotBands<'_>,
    metrics: &mut TextMetrics,
  ) -> Option<Self> {
    let mut axes = Self::for_plot(
      PlotRect::default(),
      chart,
      style,
      scales,
      vertical_ticks,
      metrics,
    )?;
    axes.plot = axes.measure_plot(frame, style, bands, metrics);
    Some(axes)
  }

  pub(super) fn for_plot(
    plot: PlotRect,
    chart: &ClusteredColumnChart<'a>,
    style: &ClusteredColumnStyle,
    scales: CartesianAxisScales,
    vertical_ticks: &'a [(f64, String)],
    metrics: &mut TextMetrics,
  ) -> Option<Self> {
    let x = scales.x?;
    let horizontal_axis = chart.horizontal_value_axis?;
    let vertical_axis = chart.value_axis?;
    let bubble = chart
      .series
      .iter()
      .all(|series| series.kind == ChartSeriesKind::Bubble);
    let horizontal = NumericAxis {
      model: horizontal_axis,
      placement: AxisPlacement::new(horizontal_axis, scales.y, false, bubble),
      scale: x,
      ticks: Cow::Owned(scatter_axis_tick_labels(chart, x)),
      line: numeric_line(&style.category_label, metrics),
    };
    let vertical = NumericAxis {
      model: vertical_axis,
      placement: AxisPlacement::new(vertical_axis, x, false, bubble),
      scale: scales.y,
      ticks: Cow::Borrowed(vertical_ticks),
      line: numeric_line(&style.value_label, metrics),
    };
    Some(Self {
      plot,
      horizontal,
      vertical,
      secondary: None,
    })
  }

  pub(super) fn measure_dual(
    frame: ChartFrame,
    chart: &ClusteredColumnChart<'a>,
    style: &ClusteredColumnStyle,
    bands: &SideAxisBands,
    title_band: f32,
    category_count: usize,
    metrics: &mut TextMetrics,
  ) -> Option<([CartesianAxisScales; 2], Self)> {
    let horizontal_model = chart.horizontal_value_axis?;
    let primary_y = chart.value_axis?;
    let secondary_y = chart.axis_sets.get(1)?.vertical_value_axis?;
    let secondary_style = style.secondary_value_axis.as_ref()?;
    let vertical_models = [primary_y, secondary_y];
    let vertical_styles = [&style.value_label, &secondary_style.label];
    let vertical_lines = vertical_styles.map(|style| numeric_line(style, metrics));
    let budget_height = frame.height_pt - title_band - 22.0 * style.stroke_scale;
    let value_data = |index| cartesian_scale_values(chart, category_count, index);
    let y_scale = |index, values| {
      excel_scatter_axis_scale(
        values,
        vertical_models[index],
        maximum_natural_line_increment_count(budget_height, vertical_lines[index]),
      )
    };
    let [y, y2] = match [
      value_axis_is_visible(primary_y),
      value_axis_is_visible(secondary_y),
    ] {
      [true, true] => [y_scale(0, value_data(0))?, y_scale(1, value_data(1))?],
      [_, visible] => {
        let mut merged = value_data(0);
        merged.extend(value_data(1));
        let scale = y_scale(usize::from(visible), merged)?;
        [scale; 2]
      }
    };
    // With just the primary horizontal axis visible, its automatic extent
    // includes both groups and its mapping is used by both series groups.
    // A hidden secondary horizontal axis keeps its authored bounds in the
    // package but does not supply the printed coordinate transform.
    let mut x_values = scatter_x_axis_values(chart, 0);
    x_values.extend(scatter_x_axis_values(chart, 1));
    let scale_x =
      |budget| excel_scatter_axis_scale(x_values.iter().copied(), horizontal_model, budget);
    let initial = scale_x(10)?;
    let make_axis = |index: usize, scale| {
      let model = vertical_models[index];
      NumericAxis {
        model,
        scale,
        placement: AxisPlacement::new(model, initial, index == 1, false),
        ticks: Cow::Owned(scale_tick_labels(
          scale.minimum,
          scale.maximum,
          scale.major_unit,
          vertical_axis_number_format_code(chart, index),
          scale.logarithmic_base,
          value_axis_display_unit(model),
        )),
        line: vertical_lines[index],
      }
    };
    let mut axes = Self {
      plot: PlotRect::default(),
      horizontal: NumericAxis {
        model: horizontal_model,
        scale: initial,
        placement: AxisPlacement::new(horizontal_model, y, false, false),
        ticks: Cow::Owned(scatter_axis_tick_labels(chart, initial)),
        line: numeric_line(&style.category_label, metrics),
      },
      vertical: make_axis(0, y),
      secondary: Some(make_axis(1, y2)),
    };
    let plot_bands = PlotBands {
      title: title_band,
      side: Some(bands),
      ..PlotBands::default()
    };
    let provisional = axes.measure_plot(frame, style, plot_bands, metrics);
    // Printed width, legend-caption and title controls vary the horizontal
    // tick capacity after the measured side reservations have been fitted.
    let budget = (provisional.width / (3.8 * style.category_label.font_size_pt).max(1.0))
      .round()
      .clamp(1.0, 10.0) as usize;
    let x = scale_x(budget)?;
    if x != initial {
      axes.horizontal.scale = x;
      axes.horizontal.ticks = Cow::Owned(scatter_axis_tick_labels(chart, x));
      axes.vertical.placement = AxisPlacement::new(primary_y, x, false, false);
      if let Some(axis) = &mut axes.secondary {
        axis.placement = AxisPlacement::new(secondary_y, x, true, false);
      }
    }
    axes.plot = axes.measure_plot(frame, style, plot_bands, metrics);
    Some((
      [
        CartesianAxisScales { x: Some(x), y },
        CartesianAxisScales { x: Some(x), y: y2 },
      ],
      axes,
    ))
  }

  fn measure_plot(
    &self,
    frame: ChartFrame,
    style: &ClusteredColumnStyle,
    bands: PlotBands<'_>,
    metrics: &mut TextMetrics,
  ) -> PlotRect {
    let device = style.stroke_scale;
    let outer = 11.0 * device;
    let end_insets = self
      .horizontal
      .endpoint_insets(outer, &style.category_label, metrics);
    let line = |axis: &NumericAxis| axis.placement.label_anchor.map_or(0.0, |_| axis.line);
    let (end_top, axis_bottom) = measured_scatter_vertical_insets(
      line(&self.vertical).max(self.secondary.as_ref().map_or(0.0, line)),
      self.horizontal.line,
      device,
    );
    let mut top = end_top + bands.title;
    let mut bottom = outer;
    if let Some((position, above)) = self.horizontal.placement.label_anchor {
      if above {
        top += (axis_bottom - outer).max(0.0);
      } else if position <= f32::EPSILON {
        bottom = axis_bottom;
      }
    }
    let [mut left, mut right] = end_insets;
    if let Some(side) = bands.side {
      let left_band = self
        .vertical
        .placement
        .label_anchor
        .filter(|(position, _)| *position <= f32::EPSILON)
        .map_or(0.0, |_| {
          self.vertical.tick_band(&style.value_label, metrics)
        });
      let right_band = self
        .secondary
        .as_ref()
        .zip(style.secondary_value_axis.as_ref())
        .filter(|(axis, _)| {
          axis
            .placement
            .label_anchor
            .is_some_and(|(position, _)| position >= 1.0 - f32::EPSILON)
        })
        .map_or(0.0, |(axis, style)| axis.tick_band(&style.label, metrics));
      [left, right] = side.plot_insets([left_band, right_band], 6.5 * device, end_insets);
      if self.secondary.is_some() && bottom == outer {
        bottom = end_top;
      }
    } else if let Some((position, on_right)) = self.vertical.placement.label_anchor {
      let inset = 6.5 * device + self.vertical.tick_band(&style.value_label, metrics);
      if on_right {
        right = right.max(inset);
      } else if position <= f32::EPSILON {
        left = left.max(inset);
      }
    }
    bottom += bands.bottom_title;
    PlotRect {
      left: frame.x_pt + left,
      top: frame.y_pt + top,
      width: (frame.width_pt - left - right).max(0.0),
      height: (frame.height_pt - top - bottom).max(0.0),
    }
  }

  pub(super) fn lower_axes(
    &self,
    items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
  ) {
    let plot = self.plot;
    let x = self.horizontal.scale;
    let x_pos = |value| value_x(value, x, plot);
    let right = plot.left + plot.width;
    let bottom = plot.top + plot.height;
    let axis_x = x_pos(self.vertical.placement.crossing);
    let axis_y = value_y(
      self.horizontal.placement.crossing,
      self.vertical.scale,
      plot.top,
      plot.height,
    );
    let horizontal_paints = self.horizontal.paints();
    let vertical_paints = self.vertical.paints();
    let default_major_tick = (self.secondary.is_none()
      && !style.modern_excel_profile
      && chart
        .series
        .iter()
        .all(|series| series.kind == ChartSeriesKind::Scatter))
    .then_some(c::TickMarkValues::Outside);
    let grid_pen = ChartAxisPen {
      stroke: (self.secondary.is_some() || uses_manual_plot(chart))
        .then_some(&style.value_major_gridline_stroke),
      width_pt: style
        .value_gridline_width_pt
        .unwrap_or(0.75 * style.stroke_scale),
      color: style.gridline_color,
    };
    let x_grid_stroke = style
      .category_major_gridline_stroke
      .clone()
      .map(ShapeStyleValue::Paint);
    let horizontal_grid = ChartAxisPen {
      stroke: x_grid_stroke.as_ref(),
      ..grid_pen
    };
    let secondary_grid = style
      .secondary_value_axis
      .as_ref()
      .map(|style| &style.major_grid);
    for (axis, pen) in
      std::iter::once((&self.vertical, grid_pen)).chain(self.secondary.as_ref().map(|axis| {
        (
          axis,
          ChartAxisPen {
            stroke: secondary_grid,
            ..grid_pen
          },
        )
      }))
    {
      if axis.has_grid() {
        for value in axis_tick_values(axis.scale) {
          let y = value_y(value, axis.scale, plot.top, plot.height);
          if !horizontal_paints || (y - axis_y).abs() >= 0.0001 {
            pen.draw(items, (plot.left, y), (right, y));
          }
        }
      }
    }
    if self.horizontal.has_grid() {
      for value in axis_tick_values(x) {
        let x = x_pos(value);
        if !vertical_paints || (x - axis_x).abs() >= 0.0001 {
          horizontal_grid.draw(items, (x, plot.top), (x, bottom));
        }
      }
    }
    let color = if self.secondary.is_some() {
      style.gridline_color
    } else {
      RgbColor {
        r: 191,
        g: 191,
        b: 191,
      }
    };
    let pen = |stroke| ChartAxisPen {
      stroke,
      width_pt: 0.75 * style.stroke_scale,
      color,
    };
    if let Some((axis, secondary_style)) = self
      .secondary
      .as_ref()
      .zip(style.secondary_value_axis.as_ref())
    {
      axis.lower_vertical(
        items,
        plot,
        x_pos(axis.placement.crossing),
        pen(Some(&secondary_style.outline)),
        None,
      );
    }
    self.vertical.lower_vertical(
      items,
      plot,
      axis_x,
      pen(Some(&style.planar_axis_strokes[1])),
      default_major_tick,
    );
    if horizontal_paints {
      let pen = pen(Some(&style.planar_axis_strokes[0]));
      pen.draw(items, (plot.left, axis_y), (right, axis_y));
      lower_horizontal_axis_major_ticks(
        items,
        chart,
        HorizontalAxisTickContext {
          default_tick_mark: default_major_tick,
          outward_up: None,
          plot,
          axis_y,
          x_scale: Some(x),
          date_ticks: None,
          category_count: 0,
          pen,
          tick_length_pt: self.horizontal.line * 0.26,
        },
      );
      if let Some(((start, end), ticks)) = self.horizontal.minor_ticks(1.0) {
        for value in ticks {
          let x = x_pos(value);
          pen.draw(items, (x, axis_y + start), (x, axis_y + end));
        }
      }
    }
  }

  pub(super) fn lower_labels(
    &self,
    items: &mut Vec<PageItem>,
    style: &ClusteredColumnStyle,
    metrics: &mut TextMetrics,
  ) {
    let dual = self.secondary.is_some();
    let baseline = if dual {
      AxisCaptionBaseline::Centered
    } else {
      AxisCaptionBaseline::Printer
    };
    if let Some((axis, secondary_style)) = self
      .secondary
      .as_ref()
      .zip(style.secondary_value_axis.as_ref())
    {
      axis.lower_value_labels(items, self.plot, &secondary_style.label, baseline, metrics);
    }
    self
      .vertical
      .lower_value_labels(items, self.plot, &style.value_label, baseline, metrics);
    if let Some((position, _)) = self.horizontal.placement.label_anchor {
      let anchor = self.plot.top + (1.0 - position) * self.plot.height;
      self.horizontal.lower_horizontal_labels(
        items,
        self.plot,
        (anchor, if dual { 0.52 } else { 0.565 }),
        &style.category_label,
        AxisCaptionBaseline::Printer,
        metrics,
      );
    }
  }
}
