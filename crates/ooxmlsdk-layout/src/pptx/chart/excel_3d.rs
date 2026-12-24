use super::excel_chart::{AxisTitleBox, discrete_axis_grid_positions};
use super::excel_date_line::DateLabels;
use super::*;
use crate::common::{ShapeStyleValue, Stroke};

#[derive(Clone, Debug)]
pub(crate) struct SeriesAxisPens {
  pub series_outline: ShapeStyleValue<Stroke<'static>>,
  pub series_major_grid: Option<Stroke<'static>>,
  pub series_minor_grid: Option<Stroke<'static>>,
}

pub(crate) fn uses_automatic_layout(chart: &ClusteredColumnChart<'_>) -> bool {
  chart.plot_layout.is_none()
    && (supports_depth_layout(chart, ChartSeriesKind::Column)
      || supports_depth_layout(chart, ChartSeriesKind::Line)
      || supports_depth_layout(chart, ChartSeriesKind::Area))
}

pub(crate) fn uses_chartsheet_date_line_layout(chart: &ClusteredColumnChart<'_>) -> bool {
  chart.plot_layout.is_none()
    && chart.date_axis.is_some()
    && supports_depth_layout(chart, ChartSeriesKind::Line)
}

pub(crate) fn uses_chartsheet_layout(chart: &ClusteredColumnChart<'_>) -> bool {
  match chart.plot_layout {
    Some(layout) => {
      layout.targets_inner_plot && supports_depth_layout(chart, ChartSeriesKind::Column)
    }
    None => {
      supports_depth_layout(chart, ChartSeriesKind::Area) || uses_chartsheet_date_line_layout(chart)
    }
  }
}

fn supports_depth_layout(chart: &ClusteredColumnChart<'_>, kind: ChartSeriesKind) -> bool {
  let date_line = kind == ChartSeriesKind::Line && chart.date_axis.is_some();
  chart
    .view_3d
    .is_some_and(|view| !view.right_angle_axes || date_line)
    && chart.axis_sets.len() == 1
    && chart.axis_sets[0].series_axis.is_some()
    && (chart.category_axis.is_some() || date_line)
    && chart.value_axis.is_some()
    && chart.category_hierarchy.is_none()
    && chart.data_table.is_none()
    && chart.title_layout.is_none()
    && chart.category_axis_title_layout.is_none()
    && chart.value_axis_title_layout.is_none()
    && chart
      .additional_axis_titles
      .iter()
      .all(|title| title.layout.is_none())
    && chart.title_rotation_deg.abs() <= f32::EPSILON
    && chart.series.iter().all(|series| {
      series.is_3d && series.kind == kind && series.grouping == ChartSeriesGrouping::Standard
    })
}

type ModelPoint = (f32, f32, f32);

#[derive(Clone, Copy)]
struct AxisEdge([ModelPoint; 2]);

impl AxisEdge {
  fn project(self, camera: Chart3DProjection) -> [(f32, f32); 2] {
    self.0.map(|(x, y, z)| camera.project(x, y, z))
  }

  fn point(self, camera: Chart3DProjection, fraction: f32) -> (f32, f32) {
    let [(x, y, z), (end_x, end_y, end_z)] = self.0;
    camera.project(
      x + (end_x - x) * fraction,
      y + (end_y - y) * fraction,
      z + (end_z - z) * fraction,
    )
  }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Dock {
  Left,
  Bottom,
  Right,
}

pub(super) fn caption_stride(extent: f32, span: f32, count: usize) -> usize {
  (extent * count as f32 / span.max(1.0)).ceil().max(1.0) as usize
}

pub(super) fn sloping_bottom_gap(width: f32, line: f32, [a, b]: [(f32, f32); 2]) -> f32 {
  let (dx, dy) = ((b.0 - a.0).abs(), (b.1 - a.1).abs());
  if dx <= f32::EPSILON {
    return line * 0.5;
  }
  // A horizontal caption clears the projected edge at its downhill
  // corner. The tick clearance projects on the vertical axis.
  width * 0.5 * dy / dx + line * 0.53 * dx / dx.hypot(dy)
}

impl Dock {
  fn for_edge(edge: AxisEdge, camera: Chart3DProjection) -> Self {
    Self::for_projection(edge.project(camera), camera)
  }
  pub(super) fn for_projection(edge: [(f32, f32); 2], camera: Chart3DProjection) -> Self {
    Self::projected(edge, camera, 2.0 / 3.0)
  }

  fn projected([a, b]: [(f32, f32); 2], camera: Chart3DProjection, side_slope: f32) -> Self {
    // Test the edge before the final caption reservation, as in the surface renderer.
    if (a.1 - b.1).abs() < (a.0 - b.0).abs() * side_slope {
      Self::Bottom
    } else if a.0 + b.0 < 2.0 * camera.input.left + camera.input.width {
      Self::Left
    } else {
      Self::Right
    }
  }

  pub(super) fn sloping_side_gap(self, line: f32, [a, b]: [(f32, f32); 2], x: f32) -> f32 {
    // The horizontal caption clears the tilted edge over its full line
    // height. At an endpoint only the part inside the plot contributes.
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let half = line * 0.5;
    if dy.abs() <= f32::EPSILON {
      return half;
    }
    let end_x = if self == Dock::Right {
      a.0.max(b.0)
    } else {
      a.0.min(b.0)
    };
    (half * (dx / dy).abs()).min((end_x - x).abs()) + half * dy.abs() / dx.hypot(dy)
  }

  fn normal(self) -> (f32, f32) {
    match self {
      Self::Left => (-1.0, 0.0),
      Self::Bottom => (0.0, 1.0),
      Self::Right => (1.0, 0.0),
    }
  }

  fn index(self) -> usize {
    match self {
      Self::Left => 0,
      Self::Bottom => 1,
      Self::Right => 2,
    }
  }
}

#[derive(Clone, Copy)]
struct Axes {
  category: AxisEdge,
  value: AxisEdge,
  series: AxisEdge,
  wall_x: f32,
  back: f32,
}

impl Axes {
  fn new(camera: Chart3DProjection, category_axis_reversed: bool) -> Self {
    let plot = camera.input;
    let right = plot.left + plot.width;
    let bottom = plot.top + plot.height;
    let (wall_x, back) = camera.perspective_wall_edges().unwrap_or_else(|| {
      let wall = if camera.depth_vector().0 < 0.0 {
        right
      } else {
        plot.left
      };
      (wall, 1.0)
    });
    let front = 1.0 - back;
    // The value axis follows the first category's model edge as the chart
    // turns. When that edge is opposite the side wall it joins the back
    // plane. Selecting the outermost screen edge moves it at 90° and 180°.
    let value_x = if category_axis_reversed {
      right
    } else {
      plot.left
    };
    let value_depth = if value_x == wall_x { front } else { back };
    let series_x = plot.left + right - wall_x;
    Self {
      category: AxisEdge([(plot.left, bottom, front), (right, bottom, front)]),
      value: AxisEdge([
        (value_x, plot.top, value_depth),
        (value_x, bottom, value_depth),
      ]),
      series: AxisEdge([(series_x, bottom, front), (series_x, bottom, back)]),
      wall_x,
      back,
    }
  }
}

struct AxisBox {
  dock: Dock,
  title: Option<AxisTitleBox>,
  line: f32,
  side_gap_in_lines: f32,
  width: f32,
  labels: bool,
  inset: f32,
}

impl AxisBox {
  fn title_band(&self, device: f32) -> f32 {
    self
      .title
      .as_ref()
      .filter(|title| !title.overlay)
      .map_or(0.0, |title| {
        if self.dock == Dock::Bottom {
          title.bottom_band(device)
        } else {
          title.rotated_box.width + 6.0 * device
        }
      })
  }

  fn reserve(&self, insets: &mut [f32; 3], device: f32) {
    let inset = &mut insets[self.dock.index()];
    *inset = inset.max(self.inset + self.title_band(device));
  }
}

fn caption_metrics<'a>(
  style: &TextStyle,
  captions: impl Iterator<Item = &'a str>,
  visible: bool,
  line_height: fn(TextVerticalMetrics) -> f32,
  metrics: &mut TextMetrics,
) -> (f32, f32) {
  let line = line_height(metrics.vertical_metrics_for_text("0", style));
  let width = caption_width(style, captions, visible, metrics);
  (line, width)
}

fn caption_width<'a>(
  style: &TextStyle,
  captions: impl Iterator<Item = &'a str>,
  visible: bool,
  metrics: &mut TextMetrics,
) -> f32 {
  if visible {
    captions
      .map(|caption| word_chart_tick_label_width(caption, style, metrics))
      .fold(0.0, f32::max)
  } else {
    0.0
  }
}

#[derive(Clone, Copy)]
struct ParallelCategoryLabels {
  skip: usize,
  rotation: f32,
  endpoint_widths: [f32; 2],
}

impl ParallelCategoryLabels {
  fn measure(
    axis: &c::CategoryAxis,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    camera: Chart3DProjection,
    count: usize,
    line: f32,
    metrics: &mut TextMetrics,
  ) -> Self {
    let count = count.max(1);
    let text = &style.category_label;
    let area = camera.input;
    // Allocate whole caption cells across the manual inner width before
    // projecting the tick locations. The chart leaves a screen pixel on
    // each side of a font cell.
    let capacity = (area.width
      / (line + 2.0 * crate::units::POINTS_PER_CSS_PIXEL * style.stroke_scale))
      .floor() as usize;
    let skip = axis.tick_label_skip.as_ref().map_or_else(
      || count.div_ceil(capacity.max(1)),
      |skip| skip.val.max(1) as usize,
    );
    let [start, end] = Axes::new(camera, chart.category_axis_reversed)
      .category
      .project(camera);
    let pitch = (end.0 - start.0).abs() * skip as f32 / count as f32;
    let rotation = projected_category_label_rotation(
      axis,
      &chart.categories,
      skip,
      pitch - text.font_size_pt * 0.25,
      line,
      text,
      metrics,
    );
    let width = |s: Option<&String>, metrics: &mut TextMetrics| {
      s.map_or(0.0, |s| word_chart_tick_label_width(s, text, metrics))
    };
    let first = width(chart.categories.first(), metrics);
    let last = width(chart.categories.iter().step_by(skip).next_back(), metrics);
    Self {
      skip,
      rotation,
      endpoint_widths: Self::caption_extents([first, last], rotation, line, style.stroke_scale),
    }
  }

  fn caption_extents([first, last]: [f32; 2], rotation: f32, line: f32, device: f32) -> [f32; 2] {
    let edge = if rotation == 0.0 {
      [first * 0.5, last * 0.5]
    } else {
      let cos = rotation.to_radians().cos().abs();
      if rotation < 0.0 {
        [
          first * cos + if rotation == -90.0 { line } else { 0.0 },
          line * cos,
        ]
      } else {
        [
          line * cos,
          last * cos + if rotation == 90.0 { line } else { 0.0 },
        ]
      }
    };
    edge.map(|width| width + 6.0 * device)
  }

  fn fit_horizontal(
    endpoint_widths: [f32; 2],
    frame: ChartFrame,
    requested: PlotRect,
    numeric: [f32; 2],
    count: usize,
  ) -> ((f32, f32), Option<PlotRect>) {
    let bands = |span| Self::caption_insets(span, endpoint_widths, numeric, count);
    let [left, right] = bands(requested.width);
    let outer_width = (left + requested.width + right).min(frame.width_pt);
    let outer_left = requested.left - left;
    let x = outer_left.clamp(frame.x_pt, frame.x_pt + (frame.width_pt - outer_width));
    if x == outer_left && left + requested.width + right <= frame.width_pt {
      return ((requested.left, requested.width), None);
    }
    // Excel encloses the requested inner plot and its end captions. If an
    // edge hits the chart it fixes the outer box, then redistributes its
    // full width across the category slots to reclaim their end margins.
    let [left, right] = bands(outer_width);
    (
      (x + left, (outer_width - left - right).max(0.0)),
      Some(PlotRect {
        left: x,
        width: outer_width,
        ..requested
      }),
    )
  }

  fn caption_insets(span: f32, extents: [f32; 2], other: [f32; 2], count: usize) -> [f32; 2] {
    let half_slot = span / (2.0 * count.max(1) as f32);
    [
      other[0].max(extents[0] - half_slot),
      other[1].max(extents[1] - half_slot),
    ]
  }
}

pub(super) struct Layout {
  pub plot: PlotRect,
  pub camera: Chart3DProjection,
  axes: Axes,
  category: AxisBox,
  value: AxisBox,
  series: Option<AxisBox>,
  series_rotation: f32,
  raster_bounds: crate::common::Rect,
  insets: [f32; 3],
  parallel_category_labels: Option<ParallelCategoryLabels>,
  worksheet_category_labels: Option<HorizontalCategoryLabels>,
  date_labels: Option<DateLabels>,
  category_count: usize,
  pub(super) value_increment_budget: usize,
  pub(super) table: Option<(PlotRect, DataTableLayout)>,
}

impl Layout {
  pub(super) fn measure(
    frame: ChartFrame,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    ticks: &[(f64, String)],
    legend_insets: [f32; 4],
    title_band: f32,
    metrics: &mut TextMetrics,
  ) -> Option<Self> {
    if chart.view_3d.is_some_and(|view| view.right_angle_axes) && chart.date_axis.is_none() {
      Self::measure_parallel(
        frame,
        chart,
        style,
        ticks,
        legend_insets,
        title_band,
        metrics,
      )
    } else {
      Self::measure_perspective(
        frame,
        chart,
        style,
        ticks,
        legend_insets,
        title_band,
        metrics,
      )
    }
  }

  fn measure_perspective(
    frame: ChartFrame,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    ticks: &[(f64, String)],
    legend_insets: [f32; 4],
    title_band: f32,
    metrics: &mut TextMetrics,
  ) -> Option<Self> {
    use c::TickLabelPositionValues;

    let value_axis = chart.value_axis?;
    let (category_visible, category_position, category_title) = chart
      .category_axis
      .map(|axis| {
        (
          category_axis_is_visible(axis),
          axis.tick_label_position.as_ref(),
          axis.title.as_deref(),
        )
      })
      .or_else(|| {
        chart.date_axis.map(|axis| {
          (
            date_axis_is_visible(axis),
            axis.tick_label_position.as_ref(),
            axis.title.as_deref(),
          )
        })
      })?;
    let series_axis = chart.axis_sets.first()?.series_axis;
    let mut view = chart.view_3d?;
    let manual_layout = chart.plot_layout.filter(|_| style.chartsheet);
    // Excel stores the field of view in whole degrees, in the OOXML field
    // for twice that angle. The 15 and 45 controls become 14 and 44 in COM.
    view.perspective_half_degrees = 2.0 * (view.perspective_half_degrees * 0.5).floor();
    let category_count = chart
      .series
      .iter()
      .map(|series| series.values.len())
      .chain(std::iter::once(chart.categories.len()))
      .max()?
      .max(1);
    let area = chart.series.first()?.kind == ChartSeriesKind::Area;
    let worksheet_area = area && !style.chartsheet;
    let device = style.stroke_scale;
    let category_labels = category_visible
      && category_position.is_none_or(|p| p.val != Some(TickLabelPositionValues::None));
    let value_labels = value_axis_is_visible(value_axis)
      && value_axis
        .tick_label_position
        .as_ref()
        .is_none_or(|p| p.val != Some(TickLabelPositionValues::None));
    let series_labels = cartesian_3d_series_axis_labels_visible(chart);
    // For automatic chartsheets the side and bottom reservations use the
    // Windows font cell. Turning the same captions horizontal reserves one
    // additional cell, which also accounts for the 8 and 14 pt controls.
    let line_height = if style.chartsheet && manual_layout.is_none() {
      word_chart_symbol_line_height
    } else {
      word_chart_natural_line_height
    };
    let (value_line, value_width) = caption_metrics(
      &style.value_label,
      ticks.iter().map(|(_, text)| text.as_str()),
      value_labels,
      line_height,
      metrics,
    );
    let (category_line, category_width) = caption_metrics(
      &style.category_label,
      chart.categories.iter().map(String::as_str),
      category_labels,
      line_height,
      metrics,
    );
    let (series_line, series_width) = caption_metrics(
      &style.series_label,
      chart.series.iter().map(|s| s.name.as_str()),
      series_labels,
      line_height,
      metrics,
    );

    let value_on_right =
      (90.0..270.0).contains(&view.rotate_y_deg.rem_euclid(360.0)) ^ chart.category_axis_reversed;
    let value = AxisBox {
      dock: if value_on_right {
        Dock::Right
      } else {
        Dock::Left
      },
      title: value_axis.title.as_deref().and_then(|source| {
        AxisTitleBox::measure(
          source,
          chart.value_axis_title.as_deref(),
          &style.value_axis_title,
          AxisTitleBox::side_maximum_size(frame, style.value_axis_title.rotation_deg),
          device,
          metrics,
        )
      }),
      line: value_line,
      side_gap_in_lines: 0.76,
      width: value_width,
      labels: value_labels,
      inset: if value_labels {
        crate::units::emu_to_points(82_600) * device + 0.76 * value_line + value_width
      } else {
        5.0 * device
      },
    };
    let top = (11.0 * device).max(5.0 * device + value_line * 0.5) + title_band;
    let viewport = |[left, bottom, right]: [f32; 3]| {
      let [legend_left, legend_top, legend_right, legend_bottom] = legend_insets;
      let automatic = PlotRect {
        left: frame.x_pt + left + legend_left,
        top: frame.y_pt + top + legend_top,
        width: frame.width_pt - left - right - legend_left - legend_right,
        height: frame.height_pt - top - bottom - legend_top - legend_bottom,
      };
      // The manual inner rectangle is the projected scene's viewport.
      // Its authored edges are chart-relative. PDF placement encloses
      // that rectangle on the printer grid separately.
      let plot = manual_layout.map_or(automatic, |layout| {
        apply_manual_layout(frame, automatic, layout)
      });
      (plot.width > 0.0 && plot.height > 0.0).then_some(plot)
    };
    let model = if area {
      word_area_3d::slot_model(chart, category_count)?
    } else if chart.series[0].grouping == ChartSeriesGrouping::Clustered {
      (1.0, word_category_slot_model_depth(chart, category_count))
    } else {
      deep_cartesian::model(chart, category_count)
    };
    let project = |plot: PlotRect, aspect| {
      if view.right_angle_axes {
        let mut camera = Chart3DProjection::from_slot_grid(view, plot, aspect, model);
        camera.fit_word_parallel_volume(device);
        camera
      } else {
        Chart3DProjection::perspective_grid(view, plot, aspect, model)
      }
    };
    let initial_plot = viewport([11.0 * device; 3])?;
    let initial_aspect = initial_plot.height / initial_plot.width;
    let initial = project(initial_plot, initial_aspect);
    let initial_axes = Axes::new(initial, chart.category_axis_reversed);
    let category_dock = Dock::for_edge(initial_axes.category, initial);
    let series_edge = initial_axes.series.project(initial);
    let series_span = (series_edge[0].0 - series_edge[1].0).abs();
    // Embedded areas use side labels even at a projected slope of 0.656
    // (level camera, ten degrees of yaw). Approximate their switch at 30°.
    let side_slope = if worksheet_area {
      30_f32.to_radians().tan()
    } else {
      2.0 / 3.0
    };
    let series_dock = Dock::projected(series_edge, initial, side_slope);
    let title_size = |dock, rotation| {
      if dock == Dock::Bottom {
        (frame.width_pt * 0.8, frame.height_pt * 0.2)
      } else {
        AxisTitleBox::side_maximum_size(frame, rotation)
      }
    };
    let category = AxisBox {
      dock: category_dock,
      title: category_title.and_then(|source| {
        AxisTitleBox::measure(
          source,
          chart.category_axis_title.as_deref(),
          &style.category_axis_title,
          title_size(category_dock, style.category_axis_title.rotation_deg),
          device,
          metrics,
        )
      }),
      line: category_line,
      side_gap_in_lines: 0.76,
      width: category_width,
      labels: category_labels,
      inset: if category_dock == Dock::Bottom {
        // With captions the bottom band ends at the realized label row.
        // On a worksheet, the 3-D area tile ends one twip lower in the
        // reserved band. This also changes the continuation tile's height.
        if chart.date_axis.is_some() && category_labels {
          // Reserve the actual date band after fitting its calendar interval.
          5.0 * device
        } else if chart.date_axis.is_some() {
          5.0 * device + 0.5 * category_line
        } else if category_width > 0.0 {
          let outer = if worksheet_area { 6.7 } else { 6.75 };
          outer * device + 1.5 * category_line
        } else {
          7.01 * device + 0.5 * category_line
        }
      } else {
        11.0 * device + category_line * 0.5 + category_width
      },
    };
    let properties = series_axis.and_then(|axis| axis.text_properties.as_deref());
    let series_rotation = if worksheet_area
      && series_labels
      && series_dock == Dock::Bottom
      && properties.is_none_or(|p| p.body_properties.rotation == Some(-60_000_000))
    {
      series_label_rotation(series_width, series_line, series_span, chart.series.len()).0
    } else {
      category_axis_text_rotation_degrees(properties)
    };
    let caption_height =
      DataLabelTextBox::from_unrotated_size(series_width, series_line, series_rotation).height;
    let series = AxisBox {
      dock: series_dock,
      title: series_axis
        .and_then(|axis| axis.title.as_deref())
        .and_then(|source| {
          let (title, text_style) = chart
            .additional_axis_titles
            .iter()
            .zip(&style.additional_axis_titles)
            .find(|(title, _)| std::ptr::eq(title.source, source))?;
          AxisTitleBox::measure(
            source,
            Some(&title.text),
            text_style,
            title_size(series_dock, text_style.rotation_deg),
            device,
            metrics,
          )
        }),
      line: series_line,
      side_gap_in_lines: if manual_layout.is_some() { 0.5 } else { 0.76 },
      width: series_width,
      labels: series_labels,
      inset: if !series_labels {
        0.0
      } else if series_dock == Dock::Bottom {
        6.5 * device + 0.5 * series_line + caption_height
      } else {
        deep_cartesian::side_caption_inset(series_width, series_line, device)
      },
    };
    // Side captions share the wider reservation when two projected axes
    // dock on the same side. Two lower titles likewise share one row.
    let mut insets = [11.0 * device; 3];
    // An area starts and ends on category ticks. Keep both end captions
    // inside the frame even when the depth axis is hidden or docks below.
    // A wider value or series axis can take over the same space.
    if worksheet_area && category_labels && category_dock == Dock::Bottom {
      [insets[0], insets[2]] =
        word_area_3d::category_end_insets(chart, style, frame, category_count, metrics);
    }
    for axis in [&category, &series] {
      axis.reserve(&mut insets, device);
    }
    if !value_on_right && !chart.category_axis_reversed {
      value.reserve(&mut insets, device);
    } else {
      // When the visible value axis turns away from the leading category
      // edge, Excel fits its labels inside the projected plot. The title
      // extends the ordinary endpoint inset by its own rotated width.
      let title_width = value
        .title
        .as_ref()
        .filter(|title| !title.overlay)
        .map_or(0.0, |title| title.rotated_box.width);
      let side = &mut insets[value.dock.index()];
      *side = side.max(11.0 * device + title_width);
    }
    // Excel fits dates to the chart area inside its five-point frame.
    // The final plot has additional space for axis labels on each side.
    let date_width = frame.width_pt - legend_insets[0] - legend_insets[2] - 10.0 * device;
    let date_labels = chart
      .date_axis
      .filter(|_| category_labels && date_width > 0.0)
      .and_then(|_| {
        let provisional = viewport(insets)?;
        let height =
          frame.height_pt - legend_insets[1] - legend_insets[3] - title_band - 10.0 * device;
        let camera = project(provisional, height / date_width);
        let [a, b] = Axes::new(camera, chart.category_axis_reversed)
          .category
          .project(camera);
        let span = (a.0 - b.0).hypot(a.1 - b.1);
        DateLabels::measure(chart, span, category_line, style, true, metrics)
      });
    if let Some(labels) = &date_labels {
      let inset = &mut insets[category_dock.index()];
      *inset =
        inset.max(category.inset + category.title_band(device) + labels.band_height + labels.gap);
      if category_dock == Dock::Bottom
        && let (Some(first), Some(last)) = (labels.ticks.first(), labels.ticks.last())
      {
        let half_slot = first.position as f32 * date_width;
        let mut widths = [first, last]
          .map(|tick| word_chart_tick_label_width(&tick.text, &style.category_label, metrics));
        if chart.category_axis_reversed {
          widths.reverse();
        }
        let extents = category_endpoint_extents(widths.into(), labels.rotation, category_line);
        let [left, right] = category_endpoint_overhangs(extents, half_slot);
        insets[0] = insets[0].max(11.0 * device + left);
        insets[2] = insets[2].max(11.0 * device + right);
      }
    }
    let worksheet_category_labels = chart
      .category_axis
      .filter(|_| {
        style.chartsheet
          && category_labels
          && category_dock == Dock::Bottom
          && chart.series[0].grouping == ChartSeriesGrouping::Clustered
      })
      .and_then(|axis| {
        let provisional = viewport(insets)?;
        let camera = project(provisional, provisional.height / provisional.width);
        let edge = Axes::new(camera, chart.category_axis_reversed).category;
        let slot_width = |index: usize, stride: usize| {
          let center = index as f32 + 0.5;
          let half_stride = stride as f32 * 0.5;
          let [start, end] = [center - half_stride, center + half_stride].map(|slot| {
            let fraction = slot / category_count as f32;
            let fraction = if chart.category_axis_reversed {
              1.0 - fraction
            } else {
              fraction
            };
            edge.point(camera, fraction).0
          });
          (end - start).abs()
        };
        let mut labels = word_horizontal_category_label_layout_for_slots(
          axis,
          &chart.categories,
          slot_width,
          Some(style.category_label.font_size_pt * 0.6),
          None,
          &style.category_label,
          metrics,
        );
        let text_inset = labels.natural_line * 0.25;
        labels.label_gap += text_inset;
        labels.band_height += text_inset;
        Some(labels)
      });
    if let Some(labels) = &worksheet_category_labels {
      // The category band already reserves the first line. Increase it by
      // the measured wrapped height before fitting the camera to the plot.
      insets[1] += (labels.band_height - labels.natural_line - labels.label_gap).max(0.0);
    }
    let plot = viewport(insets)?;
    // Embedded areas count intervals on the fitted edge, after any
    // rotation of the depth captions. Other charts keep the initial
    // aspect when fitting their provisional value scale.
    let mut camera = project(plot, plot.height / plot.width);
    let scale_camera = if worksheet_area {
      camera
    } else {
      project(plot, initial_aspect)
    };
    let [a, b] = Axes::new(scale_camera, chart.category_axis_reversed)
      .value
      .project(scale_camera);
    let projected_intervals = (a.1 - b.1).abs() / value_line.max(f32::EPSILON);
    let category_ribbon = !style.chartsheet
      && chart.category_axis.is_some()
      && chart.series[0].kind == ChartSeriesKind::Line;
    // Embedded category ribbons reserve more room per intermediate caption
    // on a short value edge. The wide height and small-font controls use the
    // full lattice once all ten natural caption intervals fit.
    let capacity = if worksheet_area {
      // Perspective area controls count the endpoint caption against the
      // projected value-axis slots before choosing the automatic interval.
      projected_intervals - 1.0
    } else if category_ribbon && projected_intervals < 10.0 {
      projected_intervals * 0.75
    } else {
      projected_intervals
    };
    let value_increment_budget = capacity.floor().clamp(1.0, 10.0) as usize;
    if chart.date_axis.is_some() {
      // The side-legend controls leave the ribbon pen in the logical width
      // measured before the legend. The final viewport still fits the walls.
      let width_before_legend = plot.width + legend_insets[0] + legend_insets[2];
      camera.ribbon_stroke_scale = plot.width / width_before_legend;
    }
    Some(Self {
      plot,
      camera,
      axes: Axes::new(camera, chart.category_axis_reversed),
      category,
      value,
      parallel_category_labels: None,
      worksheet_category_labels,
      date_labels,
      series: Some(series),
      series_rotation,
      table: None,
      raster_bounds: common_rect(plot.left, plot.top, plot.width, plot.height),
      insets,
      category_count,
      value_increment_budget,
    })
  }

  fn measure_parallel(
    frame: ChartFrame,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    ticks: &[(f64, String)],
    legend_insets: [f32; 4],
    title_band: f32,
    metrics: &mut TextMetrics,
  ) -> Option<Self> {
    use c::TickLabelPositionValues::None as NoTickLabels;

    let view = chart.view_3d?;
    let (category_axis, value_axis) = chart.category_axis.zip(chart.value_axis)?;
    let category_count = chart
      .series
      .iter()
      .map(|series| series.values.len())
      .chain(std::iter::once(chart.categories.len()))
      .max()?;
    let category_labels = category_axis_is_visible(category_axis)
      && category_axis
        .tick_label_position
        .as_ref()
        .is_none_or(|position| position.val != Some(NoTickLabels));
    let value_labels = value_axis_is_visible(value_axis)
      && value_axis
        .tick_label_position
        .as_ref()
        .is_none_or(|position| position.val != Some(NoTickLabels));
    let device = style.stroke_scale;
    let bands = horizontal_bars::CaptionBands::measure(style, metrics);
    let value_design = chart_layout_text(&style.value_label, true);
    let value_width = caption_width(
      &value_design,
      ticks.iter().map(|(_, text)| text.as_str()),
      value_labels,
      metrics,
    );
    let end_margin = (11.0 * device).max(5.0 * device + bands.value_line * 0.5);
    let value_inset = if value_labels {
      6.5 * device + excel_chart::axis_caption_gap(&style.value_label, metrics) + value_width
    } else {
      11.0 * device
    };
    let category_inset = if category_labels {
      6.5 * device + 2.0 * excel_chart::axis_caption_gap(&style.category_label, metrics)
    } else {
      end_margin
    };
    let value_on_right = chart.category_axis_reversed ^ value_axis_is_on_right(value_axis);
    let mut insets = if value_on_right {
      [11.0 * device, category_inset, value_inset]
    } else {
      [value_inset, category_inset, 11.0 * device]
    };
    let [legend_left, legend_top, legend_right, legend_bottom] = legend_insets;
    let top = end_margin + title_band + legend_top;
    let viewport = |[left, bottom, right]: [f32; 3]| {
      let plot = PlotRect {
        left: frame.x_pt + left + legend_left,
        top: frame.y_pt + top,
        width: frame.width_pt - left - right - legend_left - legend_right,
        height: frame.height_pt - top - bottom - legend_bottom,
      };
      (plot.width > 0.0 && plot.height > 0.0).then_some(plot)
    };
    let model = if chart.series[0].grouping == ChartSeriesGrouping::Standard {
      deep_cartesian::model(chart, category_count)
    } else {
      (1.0, word_category_slot_model_depth(chart, category_count))
    };
    let project = |plot: PlotRect| {
      Chart3DProjection::from_slot_grid(view, plot, plot.height / plot.width, model)
    };
    let provisional = viewport(insets)?;
    let series = chart.axis_sets[0].series_axis.map(|_| {
      let camera = project(provisional);
      let edge = Axes::new(camera, chart.category_axis_reversed).series;
      let dock = Dock::for_edge(edge, camera);
      let labels = cartesian_3d_series_axis_labels_visible(chart);
      let nominal = chart_layout_text(&style.series_label, true);
      let line =
        word_chart_symbol_line_height(metrics.vertical_metrics_for_text("0", nominal.as_ref()));
      let width = caption_width(
        &nominal,
        chart.series.iter().map(|series| series.name.as_str()),
        labels,
        metrics,
      );
      // A shallow depth edge shares the bottom caption band. On the sides
      // the depth labels reserve the same box as the native deep columns.
      let inset = if labels && dock != Dock::Bottom {
        deep_cartesian::side_caption_inset(width, line, device)
      } else {
        0.0
      };
      insets[dock.index()] = insets[dock.index()].max(inset);
      AxisBox {
        dock,
        title: None,
        line,
        side_gap_in_lines: 0.96,
        width,
        labels,
        inset,
      }
    });
    let mut plot = viewport(insets)?;
    let table = measure_word_3d_data_table(frame, chart, style, false, metrics);
    let manual = chart
      .plot_layout
      .map(|layout| resolved_manual_layout(frame, plot, layout));
    let parallel_category_labels =
      (style.chartsheet && category_labels && table.is_none()).then(|| {
        let mut camera = project(manual.unwrap_or(plot));
        camera.fit_word_parallel_volume(device);
        ParallelCategoryLabels::measure(
          category_axis,
          chart,
          style,
          camera,
          category_count,
          bands.category_line,
          metrics,
        )
      });
    let measure_worksheet_captions =
      |camera: Chart3DProjection, height_limit: f32, metrics: &mut TextMetrics| {
        let [start, end] = Axes::new(camera, chart.category_axis_reversed)
          .category
          .project(camera);
        let width = (end.0 - start.0).abs();
        let caption_line = bands.category_line;
        let gap = category_label_gap(category_axis, caption_line);
        let free_height = frame.y_pt + frame.height_pt - camera.input.top - camera.input.height;
        excel_chart::worksheet_category_labels(
          category_axis,
          &chart.categories,
          excel_chart::CategoryLabelSpace {
            width: (width - 2.0 * device * category_count as f32).max(0.0),
            height: (free_height - 11.0 * device - gap).clamp(0.0, height_limit),
            slot_count: category_count,
            fit: excel_chart::CategoryLabelFit::Automatic,
          },
          caption_line,
          &style.category_label,
          metrics,
        )
      };
    let mut worksheet_scale_volume = None;
    let mut reflowed_captions = None;
    if let Some(requested) = manual {
      let names = table.map_or(0.0, |t| t.series_column_width + 12.0 * device);
      let numeric = (value_inset - 5.0 * device).max(0.0);
      let left = names.max(if value_on_right { 0.0 } else { numeric });
      let right = if value_on_right { numeric } else { 0.0 };
      let top = bands.value_line * 0.5;
      let bottom = table.map_or(category_inset - 5.0 * device, |t| {
        t.height(chart.series.len())
      });
      // Excel limits the outside plot before reclaiming the header and rows.
      // A short requested plot initially contributes at most its own height
      // to that reservation. Independent height and font sweeps exhibit both
      // breakpoints, then the chart frame limits the completed outer shape.
      let width = requested
        .width
        .min((frame.width_pt - left - right).max(0.0));
      let outer = (top + requested.height + requested.height.min(bottom)).min(frame.height_pt);
      let height = (outer - top - bottom).max(top).min(frame.height_pt);
      let min_x = frame.x_pt + left;
      let min_y = frame.y_pt + top;
      plot = PlotRect {
        left: requested.left.clamp(
          min_x,
          (frame.x_pt + frame.width_pt - width - right).max(min_x),
        ),
        top: requested.top.clamp(
          min_y,
          (frame.y_pt + frame.height_pt - height - bottom).max(min_y),
        ),
        width,
        height,
      };
      if let Some(labels) = parallel_category_labels {
        ((plot.left, plot.width), _) = ParallelCategoryLabels::fit_horizontal(
          labels.endpoint_widths,
          frame,
          requested,
          [left, right],
          category_count,
        );
      } else if !style.chartsheet && category_labels {
        let mut provisional = project(plot);
        provisional.fit_word_parallel_volume(device);
        let labels = measure_worksheet_captions(provisional, f32::INFINITY, metrics);
        if let Some((first, last)) = labels.endpoint_caption_widths(&style.category_label, metrics)
        {
          let endpoints = ParallelCategoryLabels::caption_extents(
            [first, last],
            labels.rotation,
            labels.natural_line,
            device,
          );
          let depth_caption = |dock| {
            series
              .as_ref()
              .filter(|axis| axis.dock == dock)
              .map_or(0.0, |axis| (axis.inset - 5.0 * device).max(0.0))
          };
          let sides = [
            left.max(depth_caption(Dock::Left)),
            right.max(depth_caption(Dock::Right)),
          ];
          let outer;
          ((plot.left, plot.width), outer) = ParallelCategoryLabels::fit_horizontal(
            endpoints,
            frame,
            requested,
            sides,
            category_count,
          );
          // Excel selects the increments from the expanded plot when its
          // caption bounds hit the chart edge. The final scene keeps the
          // smaller viewport inside that same caption frame.
          worksheet_scale_volume = outer.map(|outer| PlotRect {
            height: (plot.height + labels.band_height + top).min(frame.height_pt),
            ..outer
          });
          if let Some(outer) = worksheet_scale_volume.filter(|outer| outer.left == frame.x_pt)
            && labels.rotation == -45.0
            && value_labels
            && bands.value_line + 2.0 * crate::units::POINTS_PER_CSS_PIXEL * device
              >= labels.natural_line
            && plot.height + top < labels.band_height
          {
            // A shallow plot retains its outer height when the left edge
            // reaches the chart frame. Refit the diagonal caption against
            // the numeric band plus the first half-slot and give back the
            // released height to the inner scene.
            let half_slot = outer.width / (2.0 * category_count as f32);
            let available = (sides[0] + half_slot - 6.0 * device).max(0.0);
            let diagonal = std::f32::consts::FRAC_1_SQRT_2;
            let limit = available + labels.natural_line * diagonal;
            let fitted = measure_worksheet_captions(provisional, limit, metrics);
            if fitted.band_height < labels.band_height
              && let Some((first, last)) =
                fitted.endpoint_caption_widths(&style.category_label, metrics)
            {
              let extents = ParallelCategoryLabels::caption_extents(
                [first, last],
                fitted.rotation,
                fitted.natural_line,
                device,
              );
              let [left, right] =
                ParallelCategoryLabels::caption_insets(outer.width, extents, sides, category_count);
              plot.left = outer.left + left;
              plot.width = outer.width - left - right;
              plot.height += labels.band_height - fitted.band_height;
              reflowed_captions = Some(fitted);
            }
          }
        }
      }
      if plot.width <= 0.0 || plot.height <= 0.0 {
        return None;
      }
    }
    let mut camera = project(plot);
    let raster_bounds = camera.fit_word_parallel_volume(device);
    let axes = Axes::new(camera, chart.category_axis_reversed);
    let worksheet_inner_plot = !style.chartsheet && manual.is_some();
    let worksheet_category_labels = reflowed_captions.or_else(|| {
      (worksheet_inner_plot && category_labels)
        .then(|| measure_worksheet_captions(camera, f32::INFINITY, metrics))
    });
    let table = table.map(|mut table| {
      let bottom = plot.top + plot.height;
      let edges = [plot.left, plot.left + plot.width].map(|x| camera.project(x, bottom, 0.0));
      let left = edges[0].0.min(edges[1].0);
      table.outer_left = left - table.series_column_width;
      (
        PlotRect {
          left,
          // The table meets the outer floor surface. The category ticks
          // share its center plane. Height and depth controls resolve the
          // difference to two model-space plane guards at the fitted scale.
          top: edges[0].1 + camera.parallel_floor_surface_offset(),
          width: (edges[1].0 - edges[0].0).abs(),
          height: table.height(chart.series.len()),
        },
        table,
      )
    });
    // Width and category-font controls keep the same early projection as
    // Word and PowerPoint. Reserving the painted captions would feed their
    // size back into the interval selection.
    let initial = PlotRect {
      left: frame.x_pt + 5.0 * device + legend_left,
      top: frame.y_pt + 5.0 * device + legend_top + title_band,
      width: (frame.width_pt - 10.0 * device - legend_left - legend_right).max(1.0),
      height: (frame.height_pt - 10.0 * device - legend_top - legend_bottom - title_band).max(1.0),
    };
    let mut capacity_view = view;
    if model.0 != 1.0 {
      capacity_view.height_percent = model.0
        * if view.height_percent_is_explicit {
          view.height_percent
        } else {
          100.0 * initial.height / initial.width
        };
      capacity_view.height_percent_is_explicit = true;
    }
    let length = if worksheet_inner_plot {
      let capacity = worksheet_scale_volume.map_or(camera, |volume| {
        let mut capacity = project(volume);
        capacity.fit_word_parallel_volume(device);
        capacity
      });
      let [start, end] = Axes::new(capacity, chart.category_axis_reversed)
        .value
        .project(capacity);
      (end.1 - start.1).abs()
    } else {
      parallel_value_axis_capacity_length(capacity_view, initial, (0.0, 0.0), model.1, device)
    };
    let value_increment_budget = maximum_natural_line_increment_count(length, bands.value_line);
    Some(Self {
      plot,
      camera,
      axes,
      category: AxisBox {
        dock: Dock::Bottom,
        title: None,
        line: bands.category_line,
        side_gap_in_lines: 0.76,
        width: 0.0,
        labels: category_labels,
        inset: category_inset,
      },
      value: AxisBox {
        dock: if value_on_right {
          Dock::Right
        } else {
          Dock::Left
        },
        title: None,
        line: bands.value_line,
        side_gap_in_lines: 0.76,
        width: value_width,
        labels: value_labels,
        inset: value_inset,
      },
      series,
      series_rotation: category_axis_text_rotation_degrees(
        chart.axis_sets[0]
          .series_axis
          .and_then(|axis| axis.text_properties.as_deref()),
      ),
      table,
      insets,
      parallel_category_labels,
      worksheet_category_labels,
      date_labels: None,
      raster_bounds,
      category_count,
      value_increment_budget,
    })
  }

  pub(super) fn needs_value_caption_reflow(
    &self,
    ticks: &[(f64, String)],
    style: &TextStyle,
    metrics: &mut TextMetrics,
  ) -> bool {
    let style = chart_layout_text(style, self.camera.right_angle_axes);
    self.value.labels
      && (self.value.width
        - caption_width(
          &style,
          ticks.iter().map(|(_, text)| text.as_str()),
          true,
          metrics,
        ))
      .abs()
        > f32::EPSILON
  }

  pub(super) fn raster_bounds(&self) -> crate::common::Rect {
    self.raster_bounds
  }

  fn axis_edges(
    &self,
    chart: &ClusteredColumnChart<'_>,
    scale: crate::render::chart::LinearAxisScale,
    captions: bool,
  ) -> Axes {
    let mut edges = self.axes;
    if self.camera.right_angle_axes {
      let axes = parallel_columns::Axes::new(chart, self.category_count, scale);
      let rotation = chart.view_3d.map_or(0.0, |view| view.rotate_y_deg);
      let value = if captions {
        axes.value_labels
      } else {
        axes.value
      };
      let category = if captions {
        axes.category_labels
      } else {
        axes.category
      };
      let (x, depth) = value.value_axis(self.plot, chart.category_axis_reversed, rotation);
      let y = value_y(
        category.value(scale),
        scale,
        self.plot.top,
        self.plot.height,
      );
      // The category axis and its captions lie on the outer face of the
      // floor. Convert its model-space thickness to plot coordinates once.
      let y = if self.parallel_category_labels.is_some()
        && self.category.dock == Dock::Bottom
        && (y - (self.plot.top + self.plot.height)).abs() < 0.001
      {
        y + self.camera.parallel_floor_input_offset()
      } else {
        y
      };
      for (edge_x, _, edge_depth) in &mut edges.value.0 {
        *edge_x = x;
        *edge_depth = depth;
      }
      for (_, edge_y, _) in &mut edges.category.0 {
        *edge_y = y;
      }
    }
    edges
  }

  pub(super) fn lower_grid(
    &self,
    (items, mut grid_mesh): (&mut Vec<PageItem>, Option<&mut cartesian_prism::PrismMesh>),
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    scale: crate::render::chart::LinearAxisScale,
    ticks: &[(f64, String)],
    floor_visible: bool,
  ) {
    let series_pens = style.worksheet_series_axis.as_ref();
    let plot = self.plot;
    let back = self.axes.back;
    let front = 1.0 - back;
    let bottom = plot.top + plot.height;
    let opposite_x = plot.left * 2.0 + plot.width - self.axes.wall_x;
    let device = style.stroke_scale;
    let category_divisions = self
      .category_count
      .saturating_sub(usize::from(!chart.category_axis_shifted));
    for (divisions, major, minor, for_category) in [
      (
        category_divisions,
        style.category_major_gridline_stroke.as_ref(),
        style.category_minor_gridline_stroke.as_ref(),
        true,
      ),
      (
        chart.series.len(),
        series_pens.and_then(|pens| pens.series_major_grid.as_ref()),
        series_pens.and_then(|pens| pens.series_minor_grid.as_ref()),
        false,
      ),
    ] {
      for (at_boundaries, at_midpoints, pen) in
        [(major.is_none(), true, minor), (true, false, major)]
      {
        let Some(pen) = pen else { continue };
        for fraction in discrete_axis_grid_positions(divisions, at_boundaries, at_midpoints) {
          let [a, b, c] = if for_category {
            let x = plot.left + fraction * plot.width;
            [(x, plot.top, back), (x, bottom, back), (x, bottom, front)]
          } else {
            let z = front + (back - front) * fraction;
            [
              (self.axes.wall_x, plot.top, z),
              (self.axes.wall_x, bottom, z),
              (opposite_x, bottom, z),
            ]
          };
          lower_scene_line(items, self.camera, AxisEdge([a, b]), pen, device);
          lower_scene_line(items, self.camera, AxisEdge([b, c]), pen, device);
        }
      }
    }
    let Some(axis) = chart.value_axis else { return };
    let major = axis
      .major_gridlines
      .as_ref()
      .and(match &style.value_major_gridline_stroke {
        ShapeStyleValue::Paint(stroke) => Some(stroke),
        _ => None,
      });
    let occlude_with_floor =
      floor_visible && chart_floor_occludes_parallel_lines(style, self.camera);
    let mut paint_value = |value, pen: &Stroke<'static>| {
      let y = value_y(value, scale, plot.top, plot.height);
      if self.camera.right_angle_axes {
        let rendered = if occlude_with_floor {
          word_parallel_lines::lower_grid_over_floor(items, self.camera, y, pen, device)
        } else {
          word_parallel_lines::lower_styled_grid(items, self.camera, y, false, pen, device)
        };
        if !rendered {
          lower_styled_scene_line(
            items,
            self.camera,
            &self.camera.value_grid_points(y),
            pen,
            device,
          );
        }
      } else if let Some(mesh) = grid_mesh
        .as_deref_mut()
        .filter(|_| word_parallel_lines::solid_opaque_pen(pen))
      {
        // Resolve the bent grid and ribbons in the same depth samples.
        // Compositing two antialiased images darkens shared silhouettes.
        mesh.pen_path(
          [
            (self.axes.wall_x, y, front),
            (self.axes.wall_x, y, back),
            (opposite_x, y, back),
          ],
          chart_common_color(pen.color),
          pen.width.0,
          device,
        );
      } else if word_parallel_lines::solid_opaque_pen(pen) {
        lower_perspective_value_grid(
          items,
          self.camera,
          y,
          pen.width.0,
          device,
          self.camera.unlit_pen_color(chart_common_color(pen.color)),
        );
      } else {
        let points = self.camera.value_grid_points(y);
        lower_styled_scene_line(items, self.camera, &points, pen, device);
      }
    };
    if let Some(pen) = &style.value_minor_gridline {
      let unit = axis.minor_unit.as_ref().map(|unit| unit.val);
      for value in value_axis_minor_ticks(scale, unit, None) {
        if major.is_none() || !ticks.iter().any(|(major, _)| (major - value).abs() < 1e-9) {
          paint_value(value, pen);
        }
      }
    }
    if let Some(pen) = major {
      for (value, _) in ticks {
        paint_value(*value, pen);
      }
    }
  }

  pub(super) fn lower_axes(
    &self,
    mut axis_mesh: Option<&mut cartesian_prism::PrismMesh>,
    tick_items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    scale: crate::render::chart::LinearAxisScale,
    ticks: &[(f64, String)],
  ) -> Vec<PageItem> {
    let mut items = Vec::new();
    let mut edges = self.axis_edges(chart, scale, false);
    let mut value_tick_dock = self.value.dock;
    if chart.series[0].kind == ChartSeriesKind::Area {
      // Excel keeps the physical axis at the authored category crossing.
      // Its captions follow the visible category edge as the camera turns.
      let axes = parallel_columns::Axes::new(chart, self.category_count, scale);
      let rotation = chart.view_3d.map_or(0.0, |view| view.rotate_y_deg);
      let (x, depth) = axes
        .value
        .value_axis(self.plot, chart.category_axis_reversed, rotation);
      for vertex in &mut edges.value.0 {
        vertex.0 = x;
        vertex.2 = depth;
      }
      value_tick_dock = Dock::for_edge(edges.value, self.camera);
    }
    let defaults = excel_chart::TickDefaults::for_layout(style);
    let device = style.stroke_scale;
    let mut axis = |edge: AxisEdge,
                    band: &AxisBox,
                    dock: Dock,
                    stroke: &ShapeStyleValue<Stroke<'static>>,
                    major,
                    minor,
                    major_positions: Vec<f32>,
                    minor_positions: Vec<f32>| {
      let ShapeStyleValue::Paint(pen) = stroke else {
        return;
      };
      // A depth axis can pass behind one series and follow the exposed
      // lower edge of another. Test its solid pen against the same faces.
      if let Some(mesh) = axis_mesh
        .as_deref_mut()
        .filter(|_| word_parallel_lines::solid_opaque_pen(pen))
      {
        mesh.axis(edge.0, pen, device);
      } else if self.camera.right_angle_axes && self.series.is_none() && band.dock == Dock::Bottom {
        let [a, b] = edge.0;
        let (start, end) = if self.camera.depth_vector().0 >= 0.0 {
          (a, b)
        } else {
          (b, a)
        };
        let (x, y, front) = end;
        word_parallel_lines::lower_styled_axis(
          &mut items,
          self.camera,
          &[start, end, (x, y, 1.0 - front)],
          pen,
          device,
        );
      } else {
        lower_scene_line(&mut items, self.camera, edge, pen, device);
      }
      let (dx, dy) = dock.normal();
      for (positions, mark, length) in [
        (major_positions, major, band.line * 0.26),
        (minor_positions, minor, band.line * 0.195),
      ] {
        if mark == c::TickMarkValues::None {
          continue;
        }
        let (start, end) = chartsheet_tick_offsets(Some(mark), length);
        for position in positions {
          let (x, y) = edge.point(self.camera, position);
          let points = [
            (x + dx * start, y + dy * start),
            (x + dx * end, y + dy * end),
          ];
          // The axis lines belong to the scene. Excel draws the projected
          // tick marks on top at their physical pen width.
          push_chart_styled_polyline(
            tick_items,
            &points,
            Some(stroke),
            chart_common_color(pen.color),
            pen.width.0,
            1.0,
            false,
          );
        }
      }
    };
    if let Some(a) = chart.value_axis.filter(|axis| value_axis_is_visible(axis)) {
      let minor = defaults.minor(a.minor_tick_mark.as_ref());
      let position = |value| {
        (value_y(value, scale, self.plot.top, self.plot.height) - self.plot.top) / self.plot.height
      };
      axis(
        edges.value,
        &self.value,
        value_tick_dock,
        &style.planar_axis_strokes[1],
        defaults.major(a.major_tick_mark.as_ref()),
        minor,
        ticks.iter().map(|(v, _)| position(*v)).collect(),
        if minor == c::TickMarkValues::None {
          Vec::new()
        } else {
          value_axis_minor_ticks(scale, a.minor_unit.as_ref().map(|unit| unit.val), None)
            .into_iter()
            .map(position)
            .collect()
        },
      );
    }
    if let Some(a) = chart
      .category_axis
      .filter(|axis| category_axis_is_visible(axis))
    {
      let divisions = self
        .category_count
        .saturating_sub(usize::from(!chart.category_axis_shifted));
      axis(
        edges.category,
        &self.category,
        self.category.dock,
        &style.planar_axis_strokes[0],
        defaults.major(a.major_tick_mark.as_ref()),
        defaults.minor(a.minor_tick_mark.as_ref()),
        discrete_axis_grid_positions(divisions, true, false)
          .step_by(
            a.tick_mark_skip
              .as_ref()
              .map_or(1, |skip| skip.val.max(1) as usize),
          )
          .collect(),
        discrete_axis_grid_positions(divisions, false, true).collect(),
      );
    } else if let Some(a) = chart.date_axis.filter(|axis| date_axis_is_visible(axis)) {
      let budget = self
        .date_labels
        .as_ref()
        .map_or(500, |labels| labels.increment_budget);
      let major = defaults.major(a.major_tick_mark.as_ref());
      let minor = defaults.minor(a.minor_tick_mark.as_ref());
      axis(
        edges.category,
        &self.category,
        self.category.dock,
        &style.planar_axis_strokes[0],
        major,
        minor,
        if major == c::TickMarkValues::None {
          Vec::new()
        } else {
          date_axis_ticks_with_maximum_auto_increment_count(chart, budget)
            .unwrap_or_default()
            .into_iter()
            .map(|tick| tick.gridline_position as f32)
            .collect()
        },
        if minor == c::TickMarkValues::None {
          Vec::new()
        } else {
          date_axis_minor_tick_positions_with_maximum_auto_increment_count(chart, budget)
            .unwrap_or_default()
            .into_iter()
            .map(|position| position as f32)
            .collect()
        },
      );
    }
    if let Some(((a, band), pens)) = chart.axis_sets[0]
      .series_axis
      .filter(|axis| {
        !axis
          .delete
          .as_ref()
          .is_some_and(|flag| flag.val.is_none_or(|value| value.as_bool()))
      })
      .zip(self.series.as_ref())
      .zip(style.worksheet_series_axis.as_ref())
    {
      let divisions = chart.series.len();
      axis(
        self.axes.series,
        band,
        band.dock,
        &pens.series_outline,
        defaults.major(a.major_tick_mark.as_ref()),
        defaults.minor(a.minor_tick_mark.as_ref()),
        discrete_axis_grid_positions(divisions, true, false)
          .step_by(
            a.tick_mark_skip
              .as_ref()
              .map_or(1, |skip| skip.val.max(1) as usize),
          )
          .collect(),
        discrete_axis_grid_positions(divisions, false, true).collect(),
      );
    }
    items
  }

  pub(super) fn lower_captions(
    &self,
    items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    scale: crate::render::chart::LinearAxisScale,
    ticks: &[(f64, String)],
    metrics: &mut TextMetrics,
  ) {
    let edges = self.axis_edges(chart, scale, true);
    let worksheet_area = !style.chartsheet && chart.series[0].kind == ChartSeriesKind::Area;
    let bottom_gap = if self.camera.right_angle_axes {
      horizontal_bars::LABEL_GAP_IN_LINES
    } else {
      0.56
    };
    if self.value.labels {
      let (x, _, depth) = edges.value.0[0];
      for (value, text) in ticks {
        let y = value_y(*value, scale, self.plot.top, self.plot.height);
        let point = self.camera.project(x, y, depth);
        if self.table.is_some() && self.value.dock != Dock::Bottom {
          // Excel centers the nominal Windows font cell on the tick,
          // then realizes the run on the same grid as the table body.
          let label = &style.value_label;
          let font = metrics.vertical_metrics_for_text(text, label);
          let gap = self.value.caption_gap(bottom_gap);
          let left = if self.value.dock == Dock::Left {
            point.0 - gap - word_chart_tick_label_width(text, label, metrics)
          } else {
            point.0 + gap
          };
          let paint = worksheet_scene_caption_style(text, label, metrics);
          let baseline = point.1 - self.value.line * 0.5 + font.baseline_offset_pt;
          let top = baseline - chart_caption_baseline_offset(metrics, text, &paint);
          push_text_with_rotation_center(items, left, top, text.clone(), paint, None);
          continue;
        }
        self.value.lower_text(
          items,
          point,
          text,
          &style.value_label,
          self.value.caption_gap(bottom_gap),
          metrics,
        );
      }
    }
    if let Some(labels) = &self.date_labels {
      let mut text_style = style.category_label.clone();
      text_style.rotation_deg = labels.rotation;
      let angle = labels.rotation.abs();
      if angle > f32::EPSILON && (angle - 90.0).abs() > f32::EPSILON {
        outline_chart_caption(&mut text_style);
      }
      for tick in &labels.ticks {
        let position = edges.category.point(self.camera, tick.position as f32);
        self.category.lower_text(
          items,
          position,
          &tick.text,
          &text_style,
          labels.gap,
          metrics,
        );
      }
    } else if self.category.labels && self.table.is_none() && chart.date_axis.is_none() {
      let skip = self.parallel_category_labels.map_or_else(
        || {
          chart
            .category_axis
            .and_then(|axis| axis.tick_label_skip.as_ref())
            .map_or(1, |skip| skip.val.max(1) as usize)
        },
        |labels| labels.skip,
      );
      let shifted = chart.category_axis_shifted;
      let divisions = self
        .category_count
        .saturating_sub(usize::from(!shifted))
        .max(1);
      let category_gap = chart
        .category_axis
        .filter(|_| style.chartsheet)
        .map_or(self.category.line * bottom_gap, |axis| {
          category_label_gap(axis, self.category.line)
        });
      let side_edge = (chart.series[0].kind == ChartSeriesKind::Area
        && (worksheet_area || self.category.dock != Dock::Bottom))
        .then(|| edges.category.project(self.camera));
      let mut category_style = style.category_label.clone();
      if let Some(labels) = self.parallel_category_labels {
        category_style.rotation_deg = labels.rotation;
        if category_style.rotation_deg.abs() == 45.0 {
          outline_chart_caption(&mut category_style);
        }
      }
      if let Some(labels) = &self.worksheet_category_labels {
        category_style.rotation_deg = labels.rotation;
        if labels.rotation.abs() > f32::EPSILON {
          outline_chart_caption(&mut category_style);
        }
      }
      for (slot, text) in chart.categories.iter().enumerate().step_by(skip) {
        let fraction = (slot as f32 + if shifted { 0.5 } else { 0.0 }) / divisions as f32;
        let fraction = if chart.category_axis_reversed {
          1.0 - fraction
        } else {
          fraction
        };
        let point = edges.category.point(self.camera, fraction);
        if let Some(labels) = &self.worksheet_category_labels {
          for (line_index, line) in labels.lines[slot].iter().enumerate() {
            let width = if labels.rotation == 0.0 {
              word_chart_tick_label_width(line, &category_style, metrics)
            } else {
              labels.alignment_width(slot, &category_style, metrics)
            };
            let (x, y, center) = labels.text_origin(point.0, point.1, width, line_index);
            let baseline = word_chart_text_baseline_adjustment(metrics, line, &category_style);
            push_text_with_rotation_center(
              items,
              x,
              y + baseline,
              line.clone(),
              worksheet_scene_caption_style(line, &category_style, metrics),
              center,
            );
          }
          continue;
        }
        let gap = match (self.category.dock, side_edge) {
          (Dock::Bottom, Some(edge)) => {
            sloping_bottom_gap(self.category.width, self.category.line, edge)
          }
          (Dock::Bottom, _) => category_gap,
          (_, Some(edge)) => self
            .category
            .dock
            .sloping_side_gap(self.category.line, edge, point.0),
          _ => self.category.caption_gap(bottom_gap),
        };
        self
          .category
          .lower_text(items, point, text, &category_style, gap, metrics);
      }
    }
    if let Some(band) = self.series.as_ref().filter(|band| band.labels) {
      let edge = self.axes.series.project(self.camera);
      let skip = chart.axis_sets[0]
        .series_axis
        .and_then(|axis| axis.tick_label_skip.as_ref())
        .map_or_else(
          || {
            if worksheet_area {
              band.caption_stride(edge, self.series_rotation, chart.series.len())
            } else {
              1
            }
          },
          |skip| skip.val.max(1) as usize,
        );
      let reversed = series_axis_reversed(chart, 0);
      let mut label_style = style.series_label.clone();
      let mut gap = band.caption_gap(bottom_gap);
      if band.dock == Dock::Bottom {
        label_style.rotation_deg = self.series_rotation;
        if label_style.rotation_deg.abs() > f32::EPSILON {
          if worksheet_area {
            outline_chart_caption(&mut label_style);
          }
          gap = band.line * 0.5;
        }
      }
      for (slot, series) in chart.series.iter().enumerate().step_by(skip) {
        let fraction = (slot as f32 + 0.5) / chart.series.len() as f32;
        let fraction = if reversed { 1.0 - fraction } else { fraction };
        let (x, y, _) = self.axes.series.0[0];
        let point = self.camera.project(x, y, fraction);
        let gap = if worksheet_area && label_style.rotation_deg.abs() <= f32::EPSILON {
          if band.dock == Dock::Bottom {
            sloping_bottom_gap(band.width, band.line, edge)
          } else {
            band.dock.sloping_side_gap(band.line, edge, point.0)
          }
        } else {
          gap
        };
        // When depth recedes to the left, Excel anchors rotated captions
        // by their leading end above the edge instead of below the tick.
        let point = if worksheet_area && label_style.rotation_deg < 0.0 && edge[1].0 < edge[0].0 {
          let width = word_chart_tick_label_width(&series.name, &label_style, metrics);
          let (sin, cos) = label_style.rotation_deg.to_radians().sin_cos();
          (
            point.0 + width * cos,
            point.1 - 2.0 * gap + width * sin - band.line * cos,
          )
        } else {
          point
        };
        band.lower_text(items, point, &series.name, &label_style, gap, metrics);
      }
    }
  }

  pub(super) fn lower_titles(
    &self,
    items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    device: f32,
    paint_title: &ChartTitlePainter<'_>,
    metrics: &mut TextMetrics,
  ) {
    let [cat_start, cat_end] = self.axes.category.project(self.camera);
    let [series_start, series_end] = self.axes.series.project(self.camera);
    let floor_end = cat_start
      .1
      .max(cat_end.1)
      .max(series_start.1)
      .max(series_end.1);
    let both_below = self
      .series
      .as_ref()
      .is_some_and(|series| series.dock == Dock::Bottom);
    for (axis, edge, side_gap, source) in [
      (
        self.series.as_ref(),
        self.axes.series,
        Some(6.5),
        chart.axis_sets[0]
          .series_axis
          .and_then(|axis| axis.title.as_deref()),
      ),
      (
        Some(&self.value),
        self.axes.value,
        None,
        chart.value_axis.and_then(|axis| axis.title.as_deref()),
      ),
      (
        Some(&self.category),
        self.axes.category,
        Some(11.0),
        chart
          .category_axis
          .and_then(|axis| axis.title.as_deref())
          .or_else(|| chart.date_axis.and_then(|axis| axis.title.as_deref())),
      ),
    ] {
      let Some(axis) = axis else { continue };
      let Some(title) = &axis.title else { continue };
      let [a, b] = edge.project(self.camera);
      let width = title.rotated_box.width;
      let height = title.rotated_box.height;
      // The title's clearance includes the caption row's outer padding.
      // Independent major-tick controls leave this padding unchanged.
      let caption_line = if axis.width > 0.0 { axis.line } else { 0.0 };
      let anchor = if axis.dock == Dock::Bottom {
        let caption_band = caption_line * 1.09;
        (
          (a.0 + b.0 - width) * 0.5,
          floor_end + if both_below { 16.0 } else { 7.0 } * device + caption_band,
        )
      } else {
        let gap = if let Some(side_gap) = side_gap {
          side_gap * device + caption_line * 0.10
        } else {
          let own_inset = axis.inset + axis.title_band(device);
          let shared_space = self.insets[axis.dock.index()] - own_inset;
          let label_gap = if axis.labels {
            0.76 * axis.line + 1.5 * device
          } else {
            0.0
          };
          label_gap + shared_space
        } + axis.width;
        let left = if axis.dock == Dock::Left {
          a.0.min(b.0) - gap - width
        } else {
          a.0.max(b.0) + gap
        };
        let top = self.plot.top;
        let last_top = (top + self.plot.height - height).max(top);
        (left, ((a.1 + b.1 - height) * 0.5).clamp(top, last_top))
      };
      if let Some(source) = source.filter(|source| source.chart_shape_properties.is_some()) {
        let (bounds, rotation) = title.backdrop(anchor);
        paint_title(items, bounds, Some((source, rotation)));
      }
      title.lower(items, anchor, device, metrics);
    }
  }
}

fn lower_scene_line(
  items: &mut Vec<PageItem>,
  camera: Chart3DProjection,
  edge: AxisEdge,
  pen: &Stroke<'static>,
  device: f32,
) {
  if camera.right_angle_axes {
    word_parallel_lines::lower_styled_axis(items, camera, &edge.0, pen, device);
  } else if word_parallel_lines::solid_opaque_pen(pen) {
    let color = camera.unlit_pen_color(chart_common_color(pen.color));
    lower_perspective_axis(items, camera, edge.0, pen.width.0.max(device), color);
  } else {
    lower_styled_scene_line(items, camera, &edge.project(camera), pen, device);
  }
}

fn lower_styled_scene_line(
  items: &mut Vec<PageItem>,
  camera: Chart3DProjection,
  points: &[(f32, f32)],
  stroke: &Stroke<'static>,
  device: f32,
) {
  let mut pen = stroke.clone();
  pen.width.0 = pen.width.0.max(device) * camera.scale * camera.model_width / camera.input.width;
  push_chart_styled_polyline(
    items,
    points,
    Some(&ShapeStyleValue::Paint(pen)),
    chart_common_color(stroke.color),
    stroke.width.0,
    1.0,
    false,
  );
}

impl AxisBox {
  fn caption_gap(&self, bottom_gap_in_lines: f32) -> f32 {
    self.line
      * if self.dock == Dock::Bottom {
        bottom_gap_in_lines
      } else {
        self.side_gap_in_lines
      }
  }

  fn caption_stride(&self, [a, b]: [(f32, f32); 2], rotation: f32, count: usize) -> usize {
    let (span, extent) = if self.dock == Dock::Bottom {
      let extent = if rotation.abs() > f32::EPSILON {
        self.line / rotation.to_radians().sin().abs()
      } else {
        self.width
      };
      ((b.0 - a.0).abs(), extent)
    } else {
      ((b.1 - a.1).abs(), self.line)
    };
    caption_stride(extent, span, count)
  }

  fn lower_text(
    &self,
    items: &mut Vec<PageItem>,
    (x, y): (f32, f32),
    text: &str,
    style: &TextStyle,
    gap: f32,
    metrics: &mut TextMetrics,
  ) {
    if text.is_empty() {
      return;
    }
    let width = word_chart_tick_label_width(text, style, metrics);
    let baseline = word_chart_text_baseline_adjustment(metrics, text, style);
    let (left, top, center) = match self.dock {
      Dock::Left => (x - width - gap, y - self.line * 0.5, None),
      Dock::Bottom => category_label_origin(x, y + gap, width, self.line, style.rotation_deg),
      Dock::Right => (x + gap, y - self.line * 0.5, None),
    };
    push_text_with_rotation_center(
      items,
      left,
      top + baseline,
      text.to_owned(),
      worksheet_scene_caption_style(text, style, metrics),
      center,
    );
  }
}
