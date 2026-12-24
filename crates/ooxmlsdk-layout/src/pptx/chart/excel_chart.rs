use super::{
  AxisTitleTextLayout, CartesianLegendEntry, CartesianLegendKeyKind, ChartAxisPen, ChartFrame,
  ChartLabelWrapping, ChartLayoutProfile, ChartMarkerGeometry, ChartShapePaint, ChartTitleLayout,
  ClusteredColumnChart, ClusteredColumnStyle, HorizontalAxisTickContext, HorizontalCategoryLabels,
  ImageItem, PlotRect, VerticalLegendGeometry, automatic_category_label_rotation,
  automatic_chart_title_layout, automatic_vertical_legend, axis_title_text_layout,
  category_axis_is_visible, category_axis_text_rotation_degrees, category_group_center_x,
  category_group_center_y, category_label_gap, category_label_origin,
  centered_chart_caption_offset, chart_device_advances, chart_text_as_outlines,
  chart_text_line_ranges, chart_text_lines_with_overflow, data_label_run_baseline_offset,
  fit_category_label_width, fixed_chart_data_edge, hierarchical_cartesian_category_axis,
  horizontal_bars, lower_horizontal_axis_major_ticks, lower_vertical_legend, major_tick_offsets,
  printer_chart_backdrop, push_cartesian_legend_key, push_chart_area_rect, push_chart_box,
  push_text, push_text_with_rotation_center, rotated_text_box_offsets, value_axis_is_visible,
  value_axis_minor_ticks, value_y, word_chart_natural_line_height, word_chart_symbol_line_height,
  word_chart_text_baseline_adjustment, word_chart_text_lines, word_chart_tick_label_width,
  word_cjk_title_baseline_adjustment,
};
use crate::common::drawingml_geometry::{
  append_transformed_word_shape_arc, path_elements_to_commands, rectangle_path_commands,
};
use crate::common::{Fill, PathCommand, Point, ShapeStyleValue};
use crate::model::{PageItem, TextStyle, common_point, common_rect};
use crate::render::chart::{
  ChartCategoryGroup, ChartCategoryHierarchy, ChartCategoryTick, ChartLegendPosition,
  ChartSeriesGrouping, ChartSeriesKind, LinearAxisScale, PieChartModel, RadialChartKind,
  date_axis_is_visible,
};
use crate::text_metrics::TextMetrics;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart as c;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

pub(crate) fn uses_automatic_radial_layout(
  chart: &PieChartModel<'_>,
  combined: bool,
  host: RadialLayoutHost,
) -> bool {
  matches!(chart.kind, RadialChartKind::Pie | RadialChartKind::Doughnut)
    && chart.plot_layout.is_none()
    && chart.legend_layout.is_none()
    && chart.legend_position != Some(ChartLegendPosition::TopRight)
    && chart.title_rotation_deg.abs() <= f32::EPSILON
    && (combined || host == RadialLayoutHost::Worksheet || !reserves_radial_label_space(chart))
}

pub(crate) fn reserves_radial_label_space(chart: &PieChartModel<'_>) -> bool {
  chart.data_labels.iter().any(|label| {
    matches!(
      label.position,
      c::DataLabelPositionValues::BestFit | c::DataLabelPositionValues::OutsideEnd
    )
  })
}

pub(crate) fn uses_manual_planar_pie_layout(chart: &PieChartModel<'_>, combined: bool) -> bool {
  chart.kind == RadialChartKind::Pie && !combined && chart.plot_layout.is_some()
}

pub(crate) fn uses_pie_3d_layout(chart: &PieChartModel<'_>) -> bool {
  chart.kind == RadialChartKind::Pie3D
    && chart
      .plot_layout
      .is_none_or(|layout| layout.targets_inner_plot)
    && chart
      .legend_layout
      .is_none_or(|layout| layout.width.is_none() && layout.height.is_none())
    && matches!(
      chart.legend_position,
      None
        | Some(
          ChartLegendPosition::Right
            | ChartLegendPosition::Left
            | ChartLegendPosition::Bottom
            | ChartLegendPosition::Top
        )
    )
    && !chart.legend_overlay
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RadialLayoutHost {
  Chartsheet,
  Worksheet,
}

pub(crate) fn lower_automatic_title(
  items: &mut Vec<PageItem>,
  frame: ChartFrame,
  title: &str,
  style: &TextStyle,
  metrics: &mut TextMetrics,
) -> f32 {
  let title = automatic_title(frame, title, style, None, 1., metrics);
  super::lower_measured_chart_title(items, &title, Some(metrics));
  title.bounds.height + 6.
}

pub(super) fn automatic_title(
  frame: ChartFrame,
  title: &str,
  style: &TextStyle,
  body: Option<&a::BodyProperties>,
  scale: f32,
  metrics: &mut TextMetrics,
) -> ChartTitleLayout {
  // Excel uses the chart title's native margins of 3pt horizontally and
  // 1.5pt vertically, including when the authored body advertises others.
  let body = body.map(|body| a::BodyProperties {
    wrap: body.wrap,
    ..Default::default()
  });
  let mut layout =
    automatic_chart_title_layout(frame, title, style, body.as_ref(), scale, None, metrics);
  crate::docx::quantize_word_fixed_output_text_style(&mut layout.style);
  layout
}

pub(super) fn radial_sector(
  center: (f32, f32),
  radii: (f32, f32),
  hole_ratio: f32,
  (start, sweep): (f32, f32),
) -> kurbo::BezPath {
  let quadrant = std::f64::consts::FRAC_PI_2;
  let sweep = f64::from(sweep);
  let complete_quadrants = (sweep / quadrant).round() * quadrant;
  let sweep = if (sweep - complete_quadrants).abs() <= 1.0e-6 {
    complete_quadrants
  } else {
    sweep
  };
  let arc = kurbo::Arc::new(
    (f64::from(center.0), f64::from(center.1)),
    (f64::from(radii.0), f64::from(radii.1)),
    f64::from(start) - quadrant,
    sweep,
    0.0,
  );
  let point = |arc: kurbo::Arc| {
    let (sin, cos) = arc.start_angle.sin_cos();
    arc.center + kurbo::Vec2::new(arc.radii.x * cos, arc.radii.y * sin)
  };
  let mut path = kurbo::BezPath::new();
  path.move_to(point(arc));
  append_transformed_word_shape_arc(&mut path, arc, kurbo::Affine::IDENTITY);
  let full_circle = sweep.abs() >= std::f64::consts::TAU;
  if hole_ratio > f32::EPSILON {
    let inner = kurbo::Arc {
      radii: arc.radii * f64::from(hole_ratio),
      ..arc.reversed()
    };
    if full_circle {
      path.close_path();
      path.move_to(point(inner));
    } else {
      path.line_to(point(inner));
    }
    append_transformed_word_shape_arc(&mut path, inner, kurbo::Affine::IDENTITY);
  } else if !full_circle {
    path.line_to(arc.center);
  }
  path.close_path();
  path
}

pub(super) fn outside_best_fit_pie_label(
  center: (f32, f32),
  radii: (f32, f32),
  angle: f32,
  (width, height): (f32, f32),
) -> (f32, f32) {
  let (x, cosine) = angle.sin_cos();
  let y = -cosine;
  // Excel aligns an outside best-fit label with the outward ray. The
  // dominant direction selects the edge of its text box nearest the sector.
  let (left, top) = if y.abs() >= x.abs() {
    (
      center.0 + x * (radii.0 + 4.5) - width * 0.5,
      center.1 + y * radii.1 + if y < 0.0 { -2.5 - height } else { 2.5 },
    )
  } else {
    (
      center.0 + x * radii.0 + if x < 0.0 { -2.0 - width } else { 2.0 },
      center.1 + y * (radii.1 + 2.0) - height * 0.5,
    )
  };
  (left, top + crate::units::POINTS_PER_INCH / 96.0)
}

pub(crate) fn has_column_axes(chart: &ClusteredColumnChart<'_>) -> bool {
  chart.view_3d.is_none()
    && chart.axis_sets.len() == 1
    && chart.category_axis.is_some()
    && chart.value_axis.is_some()
    && chart
      .series
      .iter()
      .all(|series| series.kind == ChartSeriesKind::Column && !series.is_3d)
}

pub(super) fn has_clustered_columns(chart: &ClusteredColumnChart<'_>) -> bool {
  chart.series.iter().all(|series| {
    series.kind == ChartSeriesKind::Column && series.grouping == ChartSeriesGrouping::Clustered
  })
}

pub(crate) fn has_manual_planar_category_axes(chart: &ClusteredColumnChart<'_>) -> bool {
  chart
    .plot_layout
    .is_some_and(|layout| layout.targets_inner_plot)
    && chart.view_3d.is_none()
    && chart.category_axis.is_some()
    && chart.value_axis.is_some()
    && chart.series.iter().all(|series| {
      !series.is_3d
        && matches!(
          series.kind,
          ChartSeriesKind::Line | ChartSeriesKind::Area | ChartSeriesKind::Column
        )
    })
}

pub(crate) fn manual_major_tick_length(metrics: super::TextVerticalMetrics) -> f32 {
  // Excel's manual category plots use one third of the Windows ascent.
  // Courier New and Calibri separate this metric from natural line height.
  super::word_chart_layout_metric(metrics.baseline_offset_pt) / 3.0
}

pub(crate) fn manual_value_label_gap(metrics: super::TextVerticalMetrics) -> f32 {
  // Both value axes retain the major-tick clearance plus half the font cell,
  // even when the tick pen is hidden.
  manual_major_tick_length(metrics) + super::word_chart_symbol_line_height(metrics) * 0.5
}

pub(super) fn axis_caption_gap(text: &TextStyle, metrics: &mut TextMetrics) -> f32 {
  let design = super::chart_layout_text(text, true);
  manual_value_label_gap(metrics.vertical_metrics_for_text("0", design.as_ref()))
}

pub(super) fn anchor_worksheet_pattern(
  fill: &mut Fill<'_>,
  near: Point,
  print_offset: Option<Point>,
) -> bool {
  let (Fill::Pattern(pattern), Some(print_offset)) = (fill, print_offset) else {
    return false;
  };
  // Apply the worksheet translation before selecting a tile. A chart
  // crossing a page break can start on the negative side of the grid.
  pattern.anchor_to_tile_grid(near, print_offset);
  true
}

pub(crate) fn has_manual_inner_bar_layout(chart: &ClusteredColumnChart<'_>) -> bool {
  chart
    .plot_layout
    .is_some_and(|layout| layout.targets_inner_plot)
    && horizontal_bars::is_planar_bar_chart(chart)
}

pub(crate) fn has_manual_inner_category_layout(chart: &ClusteredColumnChart<'_>) -> bool {
  has_manual_planar_category_axes(chart)
    && chart.axis_sets.len() == 1
    && (chart
      .series
      .iter()
      .all(|series| series.kind == ChartSeriesKind::Column)
      || chart.series.iter().all(|series| {
        series.kind == ChartSeriesKind::Line && series.grouping == ChartSeriesGrouping::Standard
      }))
    && chart.data_table.is_none()
    && chart.category_hierarchy.is_none()
    && chart.pivot_source.is_none()
    && chart
      .category_axis
      .is_some_and(|axis| axis.axis_position.val == c::AxisPositionValues::Bottom)
    && chart
      .value_axis
      .is_some_and(|axis| axis.axis_position.val == c::AxisPositionValues::Left)
}

pub(crate) fn has_automatic_rich_title(chart: &ClusteredColumnChart<'_>) -> bool {
  chart.title_rich_text.is_some()
    && chart.title_layout.is_none()
    && chart.title_rotation_deg.abs() <= f32::EPSILON
    && (has_manual_inner_category_layout(chart)
      || (chart.plot_layout.is_none() && has_column_axes(chart)))
}

pub(super) fn uses_legacy_inner_category_layout(
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
) -> bool {
  style.layout_profile == super::ChartLayoutProfile::Excel
    && style.excel_2007_chart_defaults
    && !style.chartsheet
    && has_manual_inner_category_layout(chart)
}

struct ManualLegendCaption<'a> {
  entry: &'a CartesianLegendEntry<'a>,
  style: &'a TextStyle,
  lines: Vec<String>,
  symbol_line: f32,
  natural_line: f32,
}

pub(crate) fn filled_legend_key_gap(key_width: f32, device: f32) -> f32 {
  (key_width * 0.5 - device / 3.0).max(0.0)
}

pub(super) fn radial_shadow(
  path: &crate::common::PathItem<'static>,
  effects: &crate::common::drawingml_image_effects::ImageEffectContainer,
  dpi: f32,
  scale: f32,
) -> Option<ImageItem> {
  use crate::common::drawingml_geometry::{transform_commands, transform_rect_bounds};
  use crate::common::drawingml_image_effects as fx;

  if scale <= 0.0 || !scale.is_finite() {
    return None;
  }
  if scale == 1.0 && fx::simple_outer_shadow_translation(effects).is_some() {
    return printer_chart_backdrop(path, effects, dpi, None);
  }
  // Excel projects a scaled chart-area caster before applying the balanced
  // blur. A 92% shadow keeps the same physical blur radius as a 100% shadow.
  let [effect @ fx::ImageEffect::OuterShadow { .. }] = effects.effects.as_slice() else {
    return printer_chart_backdrop(path, effects, dpi, None);
  };
  let bounds = kurbo::Rect::from_origin_size(
    (
      f64::from(path.bounds.origin.x.0),
      f64::from(path.bounds.origin.y.0),
    ),
    (
      f64::from(path.bounds.size.width.0),
      f64::from(path.bounds.size.height.0),
    ),
  );
  // The chart is still in worksheet coordinates. A separate shadow
  // bitmap uses page points for both the printer grid and blur tier.
  let transform =
    kurbo::Affine::scale(f64::from(scale)) * fx::outer_shadow_caster_transform(effect, bounds)?;
  let bounds = transform_rect_bounds(bounds, transform);
  let mut caster = path.clone();
  caster.bounds = common_rect(
    bounds.x0 as f32,
    bounds.y0 as f32,
    bounds.width() as f32,
    bounds.height() as f32,
  );
  caster.commands = transform_commands(path.commands.iter().copied(), transform);
  for point in &mut caster.points {
    let moved = transform * kurbo::Point::new(f64::from(point.x.0), f64::from(point.y.0));
    *point = common_point(moved.x as f32, moved.y as f32);
  }
  if matches!(caster.fill, crate::common::Fill::None) {
    if let Some(stroke) = &mut caster.stroke {
      stroke.width.0 *= transform.determinant().abs().sqrt() as f32;
    }
  } else {
    caster.stroke = None;
  }
  let mut effects = effects.clone();
  if let fx::ImageEffect::OuterShadow {
    transform,
    distance_px,
    ..
  } = &mut effects.effects[0]
  {
    *transform = fx::ImageEffectTransform::IDENTITY;
    *distance_px = 0.0;
  }
  fx::scale_container_pixel_lengths(&mut effects, scale);
  let shadow = fx::simple_outer_shadow_translation(&effects)?;
  let divisor = fx::direct2d_balanced_blur_prescale_divisor(shadow.blur_radius_px);
  let mut image = super::sampled_chart_backdrop(
    &caster,
    &effects,
    shadow,
    dpi / (72.0 * divisor as f32),
    None,
    super::ShadowAllocation::WorksheetRadial,
  )?;
  image.x_pt /= scale;
  image.y_pt /= scale;
  image.width_pt /= scale;
  image.height_pt /= scale;
  Some(image)
}

pub(super) fn lower_manual_filled_legend(
  items: &mut Vec<PageItem>,
  bounds: PlotRect,
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  entries: &[CartesianLegendEntry<'_>],
) {
  if bounds.width <= 0.0 || bounds.height <= 0.0 {
    return;
  }
  let mut metrics = TextMetrics::new();
  let mut captions = entries
    .iter()
    .map(|entry| {
      let style = entry.caption_style(style);
      let vertical = metrics.vertical_metrics_for_text("Mg", style);
      ManualLegendCaption {
        entry,
        style,
        lines: Vec::new(),
        symbol_line: word_chart_symbol_line_height(vertical),
        natural_line: word_chart_natural_line_height(vertical),
      }
    })
    .collect::<Vec<_>>();
  let symbol_line = captions
    .iter()
    .map(|caption| caption.symbol_line)
    .fold(0.0_f32, f32::max);
  let key_width = symbol_line * 0.45;
  let maximum_width = (bounds.width - 2.0 * (key_width + style.stroke_scale)).max(0.0);
  for caption in &mut captions {
    caption.lines = word_chart_text_lines(
      caption.entry.label.as_ref(),
      caption.style,
      maximum_width,
      &mut metrics,
    );
  }
  // The full legend shares one key width and one first-line offset, even
  // when only some captions wrap. The authored rectangle sets the row pitch.
  let max_lines = captions
    .iter()
    .map(|caption| caption.lines.len())
    .max()
    .unwrap_or(1);
  let line_box = (symbol_line * 0.99).max(f32::EPSILON);
  let first_line_offset = max_lines.saturating_sub(1) as f32 * line_box * 0.5;
  let row_center = |index, count| {
    bounds.top + (index as f32 + 0.5) * bounds.height / count as f32 - first_line_offset
  };
  let initial_count = ((bounds.height / line_box).floor() as usize).clamp(1, captions.len());
  let count = captions
    .iter()
    .take(initial_count)
    .enumerate()
    .take_while(|(index, caption)| {
      // Excel discards whole entries when their final line no longer fits.
      let last = row_center(*index, initial_count)
        + caption.lines.len().saturating_sub(1) as f32 * caption.natural_line;
      let dot = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
      last + caption.symbol_line * 0.375 <= bounds.top + bounds.height + dot
    })
    .count()
    .max(1);
  let maximum_caption = captions
    .iter()
    .take(count)
    .flat_map(|caption| caption.lines.iter().map(move |line| (line, caption.style)))
    .map(|(line, style)| word_chart_tick_label_width(line, style, &mut metrics))
    .fold(0.0_f32, f32::max);
  // The content column centers the key and measured advance. The caption
  // gap is applied after centering and remains independent of the label.
  let single_entry_inset = if count == 1 {
    1.5 * style.stroke_scale
  } else {
    0.0
  };
  let key_x = bounds.left
    + ((bounds.width - key_width - maximum_caption) * 0.5).max(0.0)
    + single_entry_inset;
  let gap = filled_legend_key_gap(key_width, style.stroke_scale);
  push_chart_box(items, bounds, &style.legend_frame_style, style.stroke_scale);
  for (index, caption) in captions.into_iter().take(count).enumerate() {
    let center = row_center(index, count);
    push_cartesian_legend_key(
      items,
      chart,
      (key_x, center - key_width * 0.5),
      (key_width, key_width),
      CartesianLegendKeyKind::Filled,
      caption.entry,
      style,
    );
    let mut paint = caption.style.clone();
    crate::docx::quantize_word_fixed_output_text_style(&mut paint);
    for (line_index, line) in caption.lines.into_iter().enumerate() {
      let y = center
        + line_index as f32 * caption.natural_line
        + centered_chart_caption_offset(
          caption.symbol_line * 0.99,
          caption.style,
          &line,
          &mut metrics,
        );
      push_text(items, key_x + key_width + gap, y, line, paint.clone());
    }
  }
}

pub(super) fn fit_legacy_manual_column_plot(
  frame: ChartFrame,
  plot: PlotRect,
  labels: &HorizontalCategoryLabels,
  text: &TextStyle,
  shifted: bool,
  device: f32,
  metrics: &mut TextMetrics,
) -> PlotRect {
  let count = labels.lines.len();
  let Some((first_width, last_width)) = labels.endpoint_caption_widths(text, metrics) else {
    return plot;
  };
  if count < 2 {
    return plot;
  }
  let face = metrics.vertical_metrics_for_text("0", text);
  let projection = std::f32::consts::FRAC_1_SQRT_2;
  let center_to_baseline =
    face.directwrite_baseline_offset_pt - word_chart_natural_line_height(face) * 0.5;
  let caption_inset = 5.625 * device - center_to_baseline * projection;
  let line = word_chart_symbol_line_height(face);
  let (start, end) = if labels.rotation < 0.0 {
    (first_width, line)
  } else {
    (line, last_width)
  };
  let left_band = (start * projection + caption_inset).max(0.0);
  let right_band = (end * projection + caption_inset).max(0.0);
  let count = count as f32;
  let gap_count = count - 1.0;
  let half_slot_ratio = if shifted { 0.5 / (count + 1.0) } else { 0.0 };
  let bands = |width: f32| {
    let half_slot = width * half_slot_ratio;
    (
      (left_band - half_slot).max(0.0),
      (right_band - half_slot).max(0.0),
    )
  };
  // For automatic diagonal captions, Excel distributes the two remaining
  // endpoint bands over the spaces between categories. Solve each possible
  // active band to retain the same layout at the point one band vanishes.
  let width_for =
    |band, sides| (plot.width + band / gap_count) / (1.0 + sides * half_slot_ratio / gap_count);
  let expanded = plot
    .width
    .max(width_for(left_band, 1.0))
    .max(width_for(right_band, 1.0))
    .max(width_for(left_band + right_band, 2.0));
  let centered_left = plot.left - (expanded - plot.width) * 0.5;
  let (left, right) = bands(expanded);
  if centered_left - left >= frame.x_pt
    && centered_left + expanded + right <= frame.x_pt + frame.width_pt
  {
    return plot;
  }
  // Preserve the authored inner rectangle while its outer caption box fits.
  // If it crosses the chart edge, fit the expanded width and translate the
  // new rectangle together with its endpoint bands.
  let available_for = |band, sides| (frame.width_pt - band) / (1.0 - sides * half_slot_ratio);
  let width = expanded
    .min(frame.width_pt)
    .min(available_for(left_band, 1.0))
    .min(available_for(right_band, 1.0))
    .min(available_for(left_band + right_band, 2.0));
  if width <= device {
    return plot;
  }
  let (left, right) = bands(width);
  let minimum = frame.x_pt + left;
  let maximum = (frame.x_pt + frame.width_pt - width - right).max(minimum);
  PlotRect {
    left: centered_left.clamp(minimum, maximum),
    width,
    ..plot
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum WorksheetCategoryLayout {
  Line,
  ClassicLine,
  LineDataTable,
  ColumnDataTable,
  Columns,
  Bars { page_clip: crate::common::Rect },
  DualValueAxes,
  Area { page_clip: crate::common::Rect },
  PivotColumns { page_clip: crate::common::Rect },
  PivotBars { page_clip: crate::common::Rect },
}

impl WorksheetCategoryLayout {
  pub(crate) fn has_data_table_bands(self) -> bool {
    matches!(self, Self::LineDataTable | Self::ColumnDataTable)
  }

  pub(crate) fn measures_line_markers(self) -> bool {
    matches!(
      self,
      Self::Line | Self::ClassicLine | Self::LineDataTable | Self::Columns | Self::DualValueAxes
    )
  }

  pub(crate) fn measures_line_bands(self, chart: &ClusteredColumnChart<'_>) -> bool {
    self == Self::Line
      && (chart.title.is_some()
        || chart.category_axis_title.is_some()
        || chart.value_axis_title.is_some()
        || chart.plot_layout.is_some()
        || chart.legend_layout.is_some())
  }
}

pub(crate) struct AxisTitleBox {
  text: AxisTitleText,
  size: (f32, f32),
  pub(crate) rotated_box: PlotRect,
  pub(super) overlay: bool,
}

enum AxisTitleText {
  Lines(AxisTitleTextLayout),
  Stacked(StackedAxisTitle),
}

struct StackedAxisTitle {
  columns: Vec<String>,
  style: TextStyle,
  pitch: f32,
  height: f32,
  rtl: bool,
  ellipsis: bool,
}

impl StackedAxisTitle {
  fn measure(
    text: &str,
    body: &a::BodyProperties,
    style: &TextStyle,
    (outer_width, outer_height): (f32, f32),
    device: f32,
    metrics: &mut TextMetrics,
  ) -> Self {
    use icu_segmenter::GraphemeClusterSegmenter;

    let mut style = style.clone();
    style.ligatures.get_or_insert_with(Default::default);
    let pitch = metrics
      .vertical_metrics_for_text(text, &style)
      .drawingml_stacked_cell_pt()
      .max(f32::EPSILON);
    // The generated title retains the quarter-turn padding. The 80% bound
    // applies along the writing direction and the 20% bound limits columns.
    let measure = |column: &str| {
      GraphemeClusterSegmenter::new()
        .segment_str(column)
        .count()
        .saturating_sub(1) as f32
        * pitch
    };
    let mut columns = Vec::new();
    for paragraph in text.split('\n') {
      let paragraph = paragraph.trim_end_matches('\r');
      if body.wrap == Some(a::TextWrappingValues::None) || paragraph.is_empty() {
        columns.push(paragraph.to_owned());
      } else {
        let (ranges, _) = chart_text_line_ranges(
          paragraph,
          (outer_height - 6.0 * device).max(0.0),
          ChartLabelWrapping::default(),
          |range| measure(&paragraph[range]),
        );
        columns.extend(ranges.into_iter().map(|range| paragraph[range].to_owned()));
      }
    }
    let overflow = body
      .vertical_overflow
      .unwrap_or(a::TextVerticalOverflowValues::Overflow);
    let fitting_columns = ((outer_width - 6.0 * device) / pitch).floor().max(1.0) as usize;
    let truncated =
      overflow != a::TextVerticalOverflowValues::Overflow && columns.len() > fitting_columns;
    if truncated {
      columns.truncate(fitting_columns);
    }
    let ellipsis = truncated && overflow == a::TextVerticalOverflowValues::Ellipsis;
    let height = columns
      .iter()
      .enumerate()
      .map(|(index, column)| {
        measure(column)
          + if ellipsis && index + 1 == columns.len() {
            0.5 * word_chart_tick_label_width("…", &style, metrics)
          } else {
            0.0
          }
      })
      .fold(0.0, f32::max);
    Self {
      columns,
      style,
      pitch,
      height: (height + 6.0 * device).min(outer_height),
      rtl: body.vertical == Some(a::TextVerticalValues::WordArtLeftToRight),
      ellipsis,
    }
  }
}

pub(crate) fn axis_title_body(title: &c::Title) -> Option<&a::BodyProperties> {
  // Excel uses c:tx/c:rich as the body owner when the title includes it.
  // Generated and linked captions use the formatting template in c:txPr.
  crate::render::chart::chart_title_rich_text(Some(title))
    .map(|rich| rich.body_properties.as_ref())
    .or_else(|| {
      title
        .text_properties
        .as_deref()
        .map(|text| text.body_properties.as_ref())
    })
}

impl AxisTitleBox {
  pub(super) fn measure(
    source: &c::Title,
    caption: Option<&str>,
    style: &TextStyle,
    maximum_size: (f32, f32),
    device: f32,
    metrics: &mut TextMetrics,
  ) -> Option<Self> {
    use crate::render::chart::{chart_title_rich_text, chart_title_with_line_breaks};

    let rich = chart_title_rich_text(Some(source));
    let rich_caption = rich.and_then(chart_title_with_line_breaks);
    // An authored empty rich title still has a paragraph box in Excel. Its
    // padding and line height reserve the same band as a one-line caption.
    let caption = rich_caption
      .as_deref()
      .or(caption)
      .or_else(|| rich.map(|_| ""))?;
    let overlay = source
      .overlay
      .as_ref()
      .is_some_and(|flag| flag.val.is_none_or(|value| value.as_bool()));
    Some(Self::from_text(
      caption,
      axis_title_body(source),
      style,
      maximum_size,
      device,
      overlay,
      metrics,
    ))
  }

  pub(crate) fn from_text(
    caption: &str,
    body: Option<&a::BodyProperties>,
    style: &TextStyle,
    maximum_size: (f32, f32),
    device: f32,
    overlay: bool,
    metrics: &mut TextMetrics,
  ) -> Self {
    let (text, width, height) = if let Some(body) = body.filter(|body| {
      matches!(
        body.vertical,
        Some(a::TextVerticalValues::WordArtVertical | a::TextVerticalValues::WordArtLeftToRight)
      )
    }) {
      let layout = StackedAxisTitle::measure(caption, body, style, maximum_size, device, metrics);
      let width = (layout.columns.len() as f32 * layout.pitch + 3.0 * device).min(maximum_size.0);
      let height = layout.height;
      (AxisTitleText::Stacked(layout), width, height)
    } else {
      let layout = axis_title_text_layout(
        caption,
        body,
        style,
        maximum_size,
        device,
        ChartLayoutProfile::Excel,
        metrics,
      );
      let (width, height) = (layout.width, layout.height);
      (AxisTitleText::Lines(layout), width, height)
    };
    let (left, top, right, bottom) = rotated_text_box_offsets(width, height, style.rotation_deg);
    Self {
      text,
      size: (width, height),
      rotated_box: PlotRect {
        left,
        top,
        width: right - left,
        height: bottom - top,
      },
      overlay,
    }
  }

  pub(crate) fn side_maximum_size(frame: ChartFrame, rotation_deg: f32) -> (f32, f32) {
    let (sin, cos) = rotation_deg.to_radians().sin_cos();
    let (sin, cos) = (sin.abs(), cos.abs());
    if cos <= f32::EPSILON {
      return (frame.height_pt * 0.8, frame.width_pt * 0.2);
    }
    let horizontal_width = frame.width_pt * 0.2;
    // A shallow oblique title fits in the side band after projecting the
    // vertical allowance, down to half that band. At a quarter turn the
    // axis length is the horizontal wrapping span of the title.
    let width = if sin <= cos {
      (horizontal_width - frame.height_pt * 0.75 * sin).max(horizontal_width * 0.5) / cos
    } else {
      horizontal_width
    };
    (width, frame.height_pt * 0.8)
  }

  pub(super) fn bottom(
    frame: ChartFrame,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    horizontal_bars: bool,
    metrics: &mut TextMetrics,
  ) -> Option<Self> {
    let (source, caption, text_style) = if horizontal_bars {
      (
        chart.value_axis?.title.as_deref()?,
        chart.value_axis_title.as_deref(),
        &style.value_axis_title,
      )
    } else {
      (
        chart
          .category_axis
          .and_then(|axis| axis.title.as_deref())
          .or_else(|| chart.horizontal_value_axis?.title.as_deref())?,
        chart.category_axis_title.as_deref(),
        &style.category_axis_title,
      )
    };
    Self::measure(
      source,
      caption,
      text_style,
      (frame.width_pt * 0.8, frame.height_pt * 0.2),
      style.stroke_scale,
      metrics,
    )
  }

  pub(crate) fn bottom_band(&self, device: f32) -> f32 {
    if self.overlay {
      0.0
    } else {
      self.rotated_box.height + 6.0 * device
    }
  }

  pub(crate) fn lower_bottom(
    &self,
    items: &mut Vec<PageItem>,
    frame: ChartFrame,
    plot: PlotRect,
    legend_band: f32,
    device: f32,
    metrics: &mut TextMetrics,
  ) {
    let left = plot.left + (plot.width - self.rotated_box.width) * 0.5;
    let top = frame.y_pt + frame.height_pt - 11.0 * device - legend_band - self.rotated_box.height;
    self.lower(items, (left, top), device, metrics);
  }

  pub(crate) fn lower(
    &self,
    items: &mut Vec<PageItem>,
    (left, top): (f32, f32),
    device: f32,
    metrics: &mut TextMetrics,
  ) {
    let style = self.text_style();
    let (sin, cos) = style.rotation_deg.to_radians().sin_cos();
    let mut paint = style.clone();
    crate::docx::quantize_word_fixed_output_text_style(&mut paint);
    if sin.abs() > f32::EPSILON && cos.abs() > f32::EPSILON {
      chart_text_as_outlines(&mut paint);
    }
    let origin = |x, y| {
      (
        left + x * cos - y * sin - self.rotated_box.left,
        top + x * sin + y * cos - self.rotated_box.top,
      )
    };
    let layout = match &self.text {
      AxisTitleText::Lines(layout) => layout,
      AxisTitleText::Stacked(layout) => {
        layout.lower(items, &paint, origin, device, metrics);
        return;
      }
    };
    for (index, (line, width)) in layout.lines.iter().zip(&layout.widths).enumerate() {
      if line.is_empty() {
        continue;
      }
      let x = 3.0 * device + (layout.text_width - width) * 0.5;
      let y = 1.5 * device
        + index as f32 * layout.natural_line
        + word_cjk_title_baseline_adjustment(line, &paint, metrics)
          .unwrap_or_else(|| word_chart_text_baseline_adjustment(metrics, line, &paint));
      let origin = origin(x, y);
      push_text_with_rotation_center(
        items,
        origin.0,
        origin.1,
        line.clone(),
        paint.clone(),
        Some(origin),
      );
    }
  }

  fn text_style(&self) -> &TextStyle {
    match &self.text {
      AxisTitleText::Lines(layout) => &layout.style,
      AxisTitleText::Stacked(layout) => &layout.style,
    }
  }

  pub(super) fn backdrop(&self, (left, top): (f32, f32)) -> (crate::common::Rect, f32) {
    (
      common_rect(
        left - self.rotated_box.left,
        top - self.rotated_box.top,
        self.size.0,
        self.size.1,
      ),
      self.text_style().rotation_deg,
    )
  }
}

impl StackedAxisTitle {
  fn lower(
    &self,
    items: &mut Vec<PageItem>,
    paint: &TextStyle,
    origin: impl Fn(f32, f32) -> (f32, f32),
    device: f32,
    metrics: &mut TextMetrics,
  ) {
    let segmenter = icu_segmenter::GraphemeClusterSegmenter::new();
    for (index, column) in self.columns.iter().enumerate() {
      let edge = segmenter.segment_str(column).collect::<Vec<_>>();
      let ellipsis = self.ellipsis && index + 1 == self.columns.len();
      let mark = if ellipsis {
        word_chart_tick_label_width("…", &self.style, metrics) * 0.5
      } else {
        0.0
      };
      let length = edge.len().saturating_sub(1) as f32 * self.pitch + mark;
      let top_padding = 3.0 * device;
      let top = top_padding + (self.height - 2.0 * top_padding - length).max(0.0) * 0.5;
      let across = if self.rtl {
        self.columns.len() - 1 - index
      } else {
        index
      };
      let center = 1.5 * device + (across as f32 + 0.5) * self.pitch;
      let leading = self.pitch
        - metrics
          .vertical_metrics_for_text(column, &self.style)
          .windows_line_height_pt;
      for (index, range) in edge.windows(2).enumerate() {
        let glyph = &column[range[0]..range[1]];
        if glyph.chars().all(char::is_whitespace) {
          continue;
        }
        let width = word_chart_tick_label_width(glyph, &self.style, metrics);
        let baseline = word_chart_text_baseline_adjustment(metrics, glyph, paint);
        let at = origin(
          center - width * 0.5,
          top + index as f32 * self.pitch + leading + baseline,
        );
        push_text_with_rotation_center(
          items,
          at.0,
          at.1,
          glyph.to_owned(),
          paint.clone(),
          Some(at),
        );
      }
      if ellipsis {
        let mut mark_style = paint.clone();
        mark_style.rotation_deg += 90.0;
        let at = origin(center, top + length - mark);
        push_text_with_rotation_center(items, at.0, at.1, "…".into(), mark_style, Some(at));
      }
    }
  }
}

pub(super) struct SideAxisBands {
  titles: [Option<AxisTitleBox>; 2],
  legend_insets: [f32; 2],
  device: f32,
  horizontal_bars: bool,
}

impl SideAxisBands {
  pub(super) fn measure(
    frame: ChartFrame,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    side_legend_width: f32,
    horizontal_bars: bool,
    metrics: &mut TextMetrics,
  ) -> Self {
    let device = style.stroke_scale;
    let mut titles = [None, None];
    let mut measure = |on_right, source, caption, style: &TextStyle| {
      if let Some(title) = AxisTitleBox::measure(
        source,
        caption,
        style,
        AxisTitleBox::side_maximum_size(frame, style.rotation_deg),
        device,
        metrics,
      ) {
        titles[usize::from(on_right)] = Some(title);
      }
    };
    if horizontal_bars {
      if let Some(source) = chart.category_axis.and_then(|axis| axis.title.as_deref()) {
        measure(
          false,
          source,
          chart.category_axis_title.as_deref(),
          &style.category_axis_title,
        );
      }
    } else if let Some(axis) = chart.value_axis
      && let Some(source) = axis.title.as_deref()
    {
      measure(
        axis.axis_position.val == c::AxisPositionValues::Right,
        source,
        chart.value_axis_title.as_deref(),
        &style.value_axis_title,
      );
    }
    if let Some((title, style)) = chart
      .additional_axis_titles
      .first()
      .zip(style.additional_axis_titles.first())
    {
      measure(
        title.position == c::AxisPositionValues::Right,
        title.source,
        Some(&title.text),
        style,
      );
    }
    let mut legend_insets = [0.0; 2];
    if side_legend_width > 0.0 {
      let on_right = chart.legend_position != Some(ChartLegendPosition::Left);
      legend_insets[usize::from(on_right)] = side_legend_width + 6.0 * device;
    }
    Self {
      titles,
      legend_insets,
      device,
      horizontal_bars,
    }
  }

  pub(super) fn has_titles(&self) -> bool {
    self.titles.iter().any(Option::is_some)
  }

  pub(super) fn title_insets(&self) -> [f32; 2] {
    self.titles.each_ref().map(|title| {
      title
        .as_ref()
        .filter(|title| !title.overlay)
        .map_or(0.0, |title| title.rotated_box.width + 6.0 * self.device)
    })
  }

  pub(super) fn plot_insets(
    &self,
    tick_bands: [f32; 2],
    tick_inset: f32,
    end_insets: [f32; 2],
  ) -> [f32; 2] {
    let title_insets = self.title_insets();
    std::array::from_fn(|side| {
      // The automatic axis-title box belongs between its axis labels and the
      // docked legend. Excel keeps the title anchored when it overlays the plot.
      let axis_inset = if tick_bands[side] > 0.0 {
        tick_inset + tick_bands[side]
      } else if title_insets[side] > 0.0 {
        5.0 * self.device
      } else {
        end_insets[side]
      };
      self.legend_insets[side] + axis_inset + title_insets[side]
    })
  }

  pub(super) fn lower_titles(
    &self,
    items: &mut Vec<PageItem>,
    frame: ChartFrame,
    plot: PlotRect,
    metrics: &mut TextMetrics,
  ) {
    for (side, title) in self.titles.iter().enumerate() {
      let Some(title) = title else { continue };
      let outer_inset = 11.0 * self.device + self.legend_insets[side];
      let left = if side == 0 {
        frame.x_pt + outer_inset
      } else {
        frame.x_pt + frame.width_pt - outer_inset - title.rotated_box.width
      };
      let clearance = plot.height - title.rotated_box.height;
      // A long bar category title begins at the plot's top edge. It
      // centers along the axis once the complete title fits.
      let clearance = if self.horizontal_bars {
        clearance.max(0.0)
      } else {
        clearance
      };
      let top = plot.top + clearance * 0.5;
      title.lower(items, (left, top), self.device, metrics);
    }
  }
}

pub(super) fn plot_marker_cell(
  symbol: c::MarkerStyleValues,
  frame: ChartFrame,
  x: f32,
  y: f32,
  size: f32,
) -> (f32, f32, f32) {
  use c::MarkerStyleValues::{Diamond, Square, Triangle};
  let dot = super::WORD_FIXED_CHART_DATA_EDGE_GRID_PT;
  let dots = (size / dot).round();
  let (side, shift) = match symbol {
    // The square is a rectangle with a rounded origin and extent. The
    // polygon vertices use whole, symmetric radii around the data point.
    Square => (dots * dot, (dots * 0.5 - (size * 0.5 / dot).round()) * dot),
    Diamond | Triangle => ((dots * 0.5).floor() * 2.0 * dot, 0.0),
    _ => return (x, y, size),
  };
  // The point and chart origin enter the printer grid independently. The
  // page then places the recorded path relative to the exact chart frame.
  let center = |point: f32, origin: f32| {
    origin + ((point / dot).round() - (origin / dot).round()) * dot + shift
  };
  (center(x, frame.x_pt), center(y, frame.y_pt), side)
}

pub(super) fn line_marker_geometry(
  symbol: c::MarkerStyleValues,
  x: f32,
  y: f32,
  size: f32,
) -> Option<ChartMarkerGeometry> {
  let radius = size * 0.5;
  let cell = common_rect(x - radius, y - radius, size, size);
  let (bounds, commands, closed) = match symbol {
    c::MarkerStyleValues::Star => {
      // Excel's star is an asterisk made from the two diagonals and a
      // vertical stroke. A fill has no area on these open subpaths.
      let commands = [
        ((x - radius, y - radius), (x + radius, y + radius)),
        ((x, y - radius), (x, y + radius)),
        ((x - radius, y + radius), (x + radius, y - radius)),
      ]
      .into_iter()
      .flat_map(|((x1, y1), (x2, y2))| {
        [
          PathCommand::MoveTo(common_point(x1, y1)),
          PathCommand::LineTo(common_point(x2, y2)),
        ]
      })
      .collect();
      (cell, commands, false)
    }
    c::MarkerStyleValues::Dot | c::MarkerStyleValues::Dash => {
      // Both marks are 20% of the cell height. The dot starts at the
      // center and occupies the right half of the cell.
      let (left, width) = if symbol == c::MarkerStyleValues::Dot {
        (x, radius)
      } else {
        (x - radius, size)
      };
      let bounds = common_rect(left, y - size * 0.1, width, size * 0.2);
      (bounds, rectangle_path_commands(bounds), true)
    }
    c::MarkerStyleValues::Circle => {
      let arc = kurbo::Arc::new(
        (f64::from(x), f64::from(y)),
        (f64::from(radius), f64::from(radius)),
        0.0,
        std::f64::consts::TAU,
        0.0,
      );
      let mut path = kurbo::BezPath::new();
      path.move_to((f64::from(x + radius), f64::from(y)));
      append_transformed_word_shape_arc(&mut path, arc, kurbo::Affine::IDENTITY);
      path.close_path();
      (
        cell,
        path_elements_to_commands(path.elements().iter().copied()),
        true,
      )
    }
    _ => return None,
  };
  Some(ChartMarkerGeometry {
    bounds,
    commands,
    points: Vec::new(),
    closed,
    filled: closed,
  })
}

pub(super) fn automatic_axis_labels(labels: Option<&c::TickLabelPosition>) -> bool {
  matches!(
    labels.and_then(|labels| labels.val),
    None | Some(c::TickLabelPositionValues::NextTo | c::TickLabelPositionValues::None)
  )
}

pub(super) fn automatic_dual_value_axis_bands(
  chart: &ClusteredColumnChart<'_>,
  value: &c::ValueAxis,
  secondary_value: &c::ValueAxis,
) -> bool {
  chart.title_layout.is_none()
    && chart.category_axis_title.is_none()
    && chart.title_rotation_deg.abs() <= f32::EPSILON
    && chart.category_hierarchy.is_none()
    && chart.category_axis_shifted
    && chart.value_axis_title_layout.is_none()
    && chart.additional_axis_titles.iter().all(|title| {
      title.layout.is_none()
        && secondary_value
          .title
          .as_deref()
          .is_some_and(|source| std::ptr::eq(title.source, source))
    })
    && (matches!(
      chart.legend_position,
      None | Some(ChartLegendPosition::Top | ChartLegendPosition::Bottom)
    ) || (!chart.legend_overlay
      && matches!(
        chart.legend_position,
        Some(ChartLegendPosition::Left | ChartLegendPosition::Right)
      )
      && chart
        .series
        .iter()
        .all(|series| series.kind == ChartSeriesKind::Line)))
    && [value, secondary_value].iter().all(|axis| {
      automatic_axis_labels(axis.tick_label_position.as_ref())
        && axis.scaling.log_base.is_none()
        && matches!(
          axis.axis_position.val,
          c::AxisPositionValues::Left | c::AxisPositionValues::Right
        )
    })
    && value.axis_position.val != secondary_value.axis_position.val
    && chart.series.iter().all(|series| {
      !series.is_3d
        && matches!(series.kind, ChartSeriesKind::Line | ChartSeriesKind::Column)
        && series.grouping != ChartSeriesGrouping::PercentStacked
    })
}

pub(crate) fn worksheet_category_layout(
  chart: &ClusteredColumnChart<'_>,
  page_clip: crate::common::Rect,
  classic_default_style: bool,
) -> Option<WorksheetCategoryLayout> {
  let (category, value) = chart.category_axis.zip(chart.value_axis)?;
  if chart.data_table.is_some()
    && chart.plot_layout.is_none()
    && chart.legend_layout.is_none()
    && chart.title.is_none()
    && chart.category_axis_title.is_none()
    && chart.value_axis_title.is_none()
    && chart.category_axis_shifted
    && !chart.category_axis_reversed
    && chart.view_3d.is_none()
    && chart.axis_sets.len() == 1
    && !chart.legend_overlay
    && category.axis_position.val == c::AxisPositionValues::Bottom
    && value.axis_position.val == c::AxisPositionValues::Left
    && value.scaling.log_base.is_none()
    && category_axis_text_rotation_degrees(value.text_properties.as_deref()) == 0.0
  {
    if matches!(
      chart.legend_position,
      None | Some(ChartLegendPosition::Bottom)
    ) && chart.series.iter().all(|series| {
      series.kind == ChartSeriesKind::Line && series.grouping == ChartSeriesGrouping::Standard
    }) {
      return Some(WorksheetCategoryLayout::LineDataTable);
    }
    if matches!(
      chart.legend_position,
      None | Some(ChartLegendPosition::Left | ChartLegendPosition::Right)
    ) && chart.series.len() == 1
      && has_clustered_columns(chart)
    {
      return Some(WorksheetCategoryLayout::ColumnDataTable);
    }
  }
  let standard_lines = chart.series.iter().all(|series| {
    series.kind == ChartSeriesKind::Line
      && series.grouping == ChartSeriesGrouping::Standard
      && !series.is_3d
  });
  let automatic_axis_titles =
    chart.category_axis_title_layout.is_none() && chart.value_axis_title_layout.is_none();
  let no_axis_titles = chart.category_axis_title.is_none() && chart.value_axis_title.is_none();
  let classic_lines = classic_default_style
    && chart.category_hierarchy.is_none()
    && chart.pivot_source.is_none()
    && chart.title_rotation_deg.abs() <= f32::EPSILON
    && automatic_axis_titles
    && matches!(
      chart.legend_position,
      None | Some(ChartLegendPosition::Left | ChartLegendPosition::Right)
    )
    && standard_lines
    && chart.legend_layout.is_none();
  let manual_inner_layout = has_manual_inner_category_layout(chart);
  // Moving the legend or the inner plot preserves the automatic axis capacity
  // and docking bands. The worksheet line layout measures those separately.
  let worksheet_line_bands = standard_lines
    && chart.category_axis_shifted
    && (chart.plot_layout.is_none() || manual_inner_layout && no_axis_titles)
    && chart.title_layout.is_none()
    && chart.title_rotation_deg.abs() <= f32::EPSILON
    && automatic_axis_titles;
  let manual_line = manual_inner_layout && (classic_lines || worksheet_line_bands);
  let measured_line_category_captions = worksheet_line_bands
    && chart.axis_sets.len() == 1
    && matches!(category.axis_position.val, c::AxisPositionValues::Bottom)
    && matches!(value.axis_position.val, c::AxisPositionValues::Left);
  let flat_pivot_columns = chart.pivot_source.is_some()
    && chart.axis_sets.len() == 1
    && chart.category_hierarchy.is_none()
    && chart
      .series
      .first()
      .is_some_and(|series| series.kind == ChartSeriesKind::Column)
    && chart.series.iter().all(|series| {
      !series.is_3d && matches!(series.kind, ChartSeriesKind::Column | ChartSeriesKind::Line)
    });
  // For a normally oriented positive column scale, both Low and NextTo
  // place the category labels at the base of the plot. The same worksheet
  // bands apply even when the category labels happen to be empty.
  let category_labels_at_base = category
    .tick_label_position
    .as_ref()
    .is_some_and(|labels| labels.val == Some(c::TickLabelPositionValues::Low))
    && has_column_axes(chart)
    && value
      .scaling
      .orientation
      .as_ref()
      .and_then(|orientation| orientation.val)
      != Some(c::OrientationValues::MaxMin)
    && value
      .scaling
      .min_axis_value
      .as_ref()
      .is_none_or(|minimum| minimum.val >= 0.0)
    && chart
      .series
      .iter()
      .flat_map(|series| series.values.iter().flatten())
      .all(|value| *value >= 0.0);
  if (chart.plot_layout.is_some() && !manual_line && !has_manual_inner_bar_layout(chart))
    || (chart.legend_layout.is_some()
      && !worksheet_line_bands
      && !(flat_pivot_columns && chart.legend_position == Some(ChartLegendPosition::Right)))
    || chart.view_3d.is_some()
    || chart.data_table.is_some()
    || (!automatic_axis_labels(category.tick_label_position.as_ref())
      && !category_labels_at_base
      && !measured_line_category_captions)
    || !automatic_axis_labels(value.tick_label_position.as_ref())
  {
    return None;
  }
  let clustered_columns = has_clustered_columns(chart);
  if let [primary, secondary] = chart.axis_sets.as_slice()
    && let Some(secondary_value) = secondary.vertical_value_axis
    && primary.category_axis.is_some()
    && secondary.category_axis.is_some()
    && automatic_dual_value_axis_bands(chart, value, secondary_value)
    && (chart
      .series
      .iter()
      .any(|series| series.kind == ChartSeriesKind::Line)
      || (clustered_columns
        && secondary
          .category_axis
          .is_some_and(|axis| !category_axis_is_visible(axis))))
  {
    return Some(WorksheetCategoryLayout::DualValueAxes);
  }
  let automatic_value_axis_crossing = value.value_axis_choice.as_ref().is_none_or(|choice| {
    matches!(
      choice,
      c::ValueAxisChoice::Crosses(c::Crosses {
        val: c::CrossesValues::AutoZero
      })
    )
  });
  let automatic_category_axis_crossing = chart.axis_sets.len() == 1
    && category.category_axis_choice.as_ref().is_none_or(|choice| {
      matches!(
        choice,
        c::CategoryAxisChoice::Crosses(c::Crosses {
          val: c::CrossesValues::AutoZero
        })
      )
    });
  let automatic_crossings = automatic_category_axis_crossing && automatic_value_axis_crossing;
  if automatic_category_axis_crossing
    && (automatic_value_axis_crossing || horizontal_bars::category_slot_crossing(chart).is_some())
    && horizontal_bars::is_planar_bar_chart(chart)
    && chart.title_rotation_deg.abs() <= f32::EPSILON
    && (chart.category_axis_title.is_none() && chart.value_axis_title.is_none()
      || (chart.plot_layout.is_none()
        && chart.category_axis_title_layout.is_none()
        && chart.value_axis_title_layout.is_none()
        && !chart.category_axis_reversed
        && value
          .scaling
          .orientation
          .as_ref()
          .and_then(|orientation| orientation.val)
          != Some(c::OrientationValues::MaxMin)))
    && chart.pivot_source.is_none()
    && chart.category_hierarchy.is_none()
    && chart.category_axis_shifted
    && value.scaling.log_base.is_none()
    && [
      category.text_properties.as_deref(),
      value.text_properties.as_deref(),
    ]
    .into_iter()
    .all(|text| category_axis_text_rotation_degrees(text) == 0.0)
  {
    // Excel places the two axes from their bar direction and crossing.
    return Some(WorksheetCategoryLayout::Bars { page_clip });
  }
  // A written category crossing moves the horizontal axis and its labels
  // within the existing worksheet line-chart bands.
  if !(automatic_crossings || measured_line_category_captions && automatic_value_axis_crossing)
    || chart.category_axis_reversed
  {
    return None;
  }
  let bottom_category_axis = category.axis_position.val == c::AxisPositionValues::Bottom;
  let left_value_axis = value.axis_position.val == c::AxisPositionValues::Left;
  if classic_lines && bottom_category_axis && left_value_axis {
    return Some(WorksheetCategoryLayout::ClassicLine);
  }
  if chart.plot_layout.is_some() {
    return manual_line.then_some(WorksheetCategoryLayout::Line);
  }
  let kind = chart.series.first()?.kind;
  if category.axis_position.val == c::AxisPositionValues::Left
    && value.axis_position.val == c::AxisPositionValues::Bottom
    && chart.title.is_none()
    && chart.category_axis_title.is_none()
    && chart.value_axis_title.is_none()
    && !chart.legend_overlay
    && matches!(
      chart.legend_position,
      None | Some(ChartLegendPosition::Right)
    )
    && chart.pivot_source.is_some()
    && chart.category_axis_shifted
    && category_axis_is_visible(category)
    && !category
      .tick_label_position
      .as_ref()
      .is_some_and(|position| position.val == Some(c::TickLabelPositionValues::None))
    && chart
      .series
      .iter()
      .all(|series| series.kind == ChartSeriesKind::Bar && !series.is_3d)
    && hierarchical_cartesian_category_axis(chart, false, false).is_some()
  {
    return Some(WorksheetCategoryLayout::PivotBars { page_clip });
  }
  if bottom_category_axis
    && left_value_axis
    && kind == ChartSeriesKind::Column
    && chart.pivot_source.is_some()
    && chart.category_axis_title.is_none()
    && chart.value_axis_title.is_none()
    && chart.category_axis_shifted
    && has_column_axes(chart)
    && hierarchical_cartesian_category_axis(chart, false, false).is_some()
  {
    return Some(WorksheetCategoryLayout::PivotColumns { page_clip });
  }
  // For columns Excel treats a category axis authored on either side as
  // horizontal. Changing that position to bottom preserves the print layout.
  let stacked_columns = chart.series.iter().all(|series| {
    series.kind == ChartSeriesKind::Column
      && matches!(
        series.grouping,
        ChartSeriesGrouping::Stacked | ChartSeriesGrouping::PercentStacked
      )
  });
  // A planar area and clustered column combination on the same shifted
  // axes uses the same automatic caption bands as either standalone plot.
  // Excel's area-only and column-only controls retain every band with the
  // same scale, including the shared plot across the worksheet page break.
  let area_column_combo = chart.category_axis_shifted
    && chart
      .series
      .iter()
      .any(|series| series.kind == ChartSeriesKind::Area)
    && chart
      .series
      .iter()
      .any(|series| series.kind == ChartSeriesKind::Column)
    && chart.series.iter().all(|series| {
      !series.is_3d
        && matches!(
          (series.kind, series.grouping),
          (ChartSeriesKind::Area, ChartSeriesGrouping::Standard)
            | (ChartSeriesKind::Column, ChartSeriesGrouping::Clustered)
        )
    });
  if category.axis_position.val != c::AxisPositionValues::Top
    && left_value_axis
    && chart.category_axis_title_layout.is_none()
    && chart.value_axis_title_layout.is_none()
    && (matches!(chart.legend_position, None | Some(ChartLegendPosition::Top))
      || ((clustered_columns || stacked_columns || flat_pivot_columns)
        && chart.category_axis_shifted
        && matches!(
          chart.legend_position,
          Some(
            ChartLegendPosition::Bottom | ChartLegendPosition::Left | ChartLegendPosition::Right
          )
        )))
    && chart.category_hierarchy.is_none()
    && (flat_pivot_columns
      || chart.pivot_source.is_none() && (has_column_axes(chart) || area_column_combo))
  {
    return Some(WorksheetCategoryLayout::Columns);
  }
  if !bottom_category_axis || !left_value_axis {
    return None;
  }
  match kind {
    ChartSeriesKind::Line
      if standard_lines && (worksheet_line_bands || chart.title.is_none() && no_axis_titles) =>
    {
      Some(WorksheetCategoryLayout::Line)
    }
    ChartSeriesKind::Area
      if no_axis_titles
        && chart.title_rotation_deg.abs() <= f32::EPSILON
        && chart.series.iter().all(|series| {
          series.kind == ChartSeriesKind::Area
            && series.grouping == ChartSeriesGrouping::Standard
            && !series.is_3d
        }) =>
    {
      Some(WorksheetCategoryLayout::Area { page_clip })
    }
    _ => None,
  }
}

pub(super) fn category_value_axis_scales(
  chart: &ClusteredColumnChart<'_>,
  category_count: usize,
  height: f32,
  legacy_chartsheet: bool,
  label_lines: impl IntoIterator<Item = f32>,
) -> Option<Vec<super::CartesianAxisScales>> {
  let mut label_lines = label_lines.into_iter();
  chart
    .axis_sets
    .iter()
    .enumerate()
    .map(|(index, set)| {
      let values = super::cartesian_scale_values(chart, category_count, index);
      let budget = super::maximum_natural_line_increment_count(height, label_lines.next()?);
      let axis = set.vertical_value_axis?;
      let y = if legacy_chartsheet {
        // The chartsheet shares the measured caption capacity with worksheet
        // axes. Its legacy range uses the cartesian padding and retains each
        // tick even when adjacent labels format to the same decimal.
        crate::render::chart::linear_axis_scale(values, Some(axis), budget)
      } else {
        crate::render::chart::excel_linear_value_axis_scale(values, axis, budget)
      }?;
      Some(super::CartesianAxisScales { x: None, y })
    })
    .collect()
}

pub(super) fn dual_value_axis_category_crossing(
  chart: &ClusteredColumnChart<'_>,
  scales: &[super::CartesianAxisScales],
) -> (LinearAxisScale, f64) {
  let crossing_id = chart
    .category_axis
    .map(|axis| axis.crossing_axis.val)
    .or_else(|| chart.date_axis.map(|axis| axis.crossing_axis.val));
  let scale = crossing_id
    .and_then(|id| {
      chart
        .axis_sets
        .iter()
        .zip(scales)
        .find_map(|(set, scale)| (set.vertical_value_axis?.axis_id.val == id).then_some(scale.y))
    })
    .unwrap_or(scales[0].y);
  use super::parallel_columns::AxisPosition;
  let automatic = AxisPosition::At(0.0);
  let crossing = if let Some(axis) = chart.date_axis {
    AxisPosition::date_crossing(axis, automatic)
  } else {
    AxisPosition::category_crossing(chart.category_axis, automatic)
  };
  (scale, crossing.value(scale))
}

pub(super) fn measure_category_label_band(
  labels: &mut HorizontalCategoryLabels,
  axis: &c::CategoryAxis,
  vertical: super::TextVerticalMetrics,
  device: f32,
) {
  // Horizontal worksheet captions reserve the Windows font cell and two
  // major-tick lengths, including when the tick points inward or is hidden.
  // lblOffset changes the gap by a quarter cell per 100%, with a 3pt minimum
  // step. The natural font line still spaces additional wrapped lines.
  let cell = word_chart_symbol_line_height(vertical);
  let gap = category_caption_gap(vertical, axis.label_offset.as_ref(), device);
  labels.band_height += cell - labels.natural_line + gap - labels.label_gap;
  labels.label_gap = gap;
}

/// A sheet category is aligned with its fitted, unkerned width. Excel
/// rounds cumulative origins and glyph size separately on the printer.
pub(crate) fn push_oblique_category(
  items: &mut Vec<PageItem>,
  metrics: &mut TextMetrics,
  (center, axis_y): (f32, f32),
  angle: f32,
  text: &str,
  design: &TextStyle,
) {
  if text.is_empty() {
    return;
  }
  let face = metrics.vertical_metrics_for_text(text, design);
  let mut paint = design.clone();
  crate::docx::quantize_word_fixed_output_text_style(&mut paint);
  paint.rotation_deg = angle;
  let width = if let Some((width, advances)) = chart_device_advances(text, design, metrics) {
    paint.semantic_character_advances_pt = Some(advances);
    width
  } else {
    metrics.measure_text(text, design)
  };
  let (x, y, pivot) = category_label_origin(
    center,
    axis_y + category_caption_gap(face, None, 1.),
    width,
    word_chart_symbol_line_height(face),
    angle,
  );
  let baseline =
    super::excel_chart_text_baseline_adjustment(face.baseline_offset_pt, metrics, text, &paint);
  push_text_with_rotation_center(items, x, y + baseline, text.to_owned(), paint, pivot);
}

pub(super) fn category_caption_gap(
  vertical: super::TextVerticalMetrics,
  offset: Option<&c::LabelOffset>,
  device: f32,
) -> f32 {
  let offset = offset.and_then(|offset| offset.val).unwrap_or(100);
  let cell = word_chart_symbol_line_height(vertical);
  2.0 * manual_major_tick_length(vertical)
    + (f32::from(offset) / 100.0 - 1.0) * (cell * 0.25).max(3.0 * device)
}

#[derive(Clone, Debug)]
pub(crate) struct WorksheetValueTicks {
  pub device: Option<crate::common::fixed_output_device::PageCoordinates>,
  pub linked_format: Option<String>,
}

/// The worksheet first records the tick at 600 DPI, then replays its
/// scaled font vector and advances on the page device. Adjacent ticks
/// can gain or lose one output dot even at the same nominal font size.
pub(super) fn replay_value_tick(
  device: crate::common::fixed_output_device::PageCoordinates,
  scale: f32,
  (x, y): (f32, f32),
  text: &str,
  style: &mut TextStyle,
  metrics: &mut TextMetrics,
) -> (f32, f32) {
  let baseline = (y + super::chart_caption_baseline_offset(metrics, text, style)) * scale;
  let mut paint = super::worksheet_scene_caption_style(text, style, metrics);
  let height = device.map_font_height_at_baseline(baseline, paint.font_size_pt * scale);
  if height <= 0.0 || scale <= 0.0 {
    return (x, y);
  }
  if let Some(advances) = &mut paint.semantic_character_advances_pt {
    let origin = device.horizontal_text_origin(x * scale);
    for advance in std::sync::Arc::make_mut(advances) {
      *advance = origin.glyph_advance(*advance * scale) / scale;
    }
  }
  paint.font_size_pt = height / scale;
  let (left, base) = device.map_point(x * scale, baseline);
  *style = paint;
  (
    left / scale,
    base / scale - super::chart_caption_baseline_offset(metrics, text, style),
  )
}

pub(super) enum CategoryLabelFit {
  Automatic,
  WholeSlots,
  Manual { device: f32 },
}

pub(super) struct CategoryLabelSpace {
  pub(super) width: f32,
  pub(super) height: f32,
  pub(super) slot_count: usize,
  pub(super) fit: CategoryLabelFit,
}

pub(super) fn worksheet_category_labels(
  axis: &c::CategoryAxis,
  categories: &[String],
  space: CategoryLabelSpace,
  natural_line: f32,
  style: &TextStyle,
  metrics: &mut TextMetrics,
) -> HorizontalCategoryLabels {
  let CategoryLabelSpace {
    width: plot_width,
    height: available_height,
    slot_count,
    fit,
  } = space;
  let authored_skip = axis
    .tick_label_skip
    .as_ref()
    .map(|skip| skip.val.max(1) as usize);
  let authored_rotation = axis
    .text_properties
    .as_deref()
    .and_then(|text| text.body_properties.rotation)
    // Excel stores the automatic setting outside the supported rotation range.
    .filter(|angle| (-5_400_000..=5_400_000).contains(angle));
  let (maximum_width, maximum_word) = categories.iter().step_by(authored_skip.unwrap_or(1)).fold(
    (0.0_f32, 0.0_f32),
    |(maximum_width, maximum_word), text| {
      let width = word_chart_tick_label_width(text, style, metrics);
      let word = if text.contains(char::is_whitespace) {
        text
          .split_whitespace()
          .map(|word| word_chart_tick_label_width(word, style, metrics))
          .fold(0.0_f32, f32::max)
      } else {
        width
      };
      (maximum_width.max(width), maximum_word.max(word))
    },
  );
  let slot_width = plot_width / slot_count as f32;
  // Office divides the axis into a whole number of available label
  // positions before distributing the source categories among them.
  let automatic_skip = |pitch: f32| {
    if matches!(fit, CategoryLabelFit::WholeSlots) {
      return (pitch / slot_width.max(f32::EPSILON)).ceil().max(1.0) as usize;
    }
    let capacity = (plot_width / pitch.max(f32::EPSILON)).floor() as usize;
    categories.len().div_ceil(capacity.max(1)).max(1)
  };
  let rotation = authored_rotation.map_or_else(
    || {
      // Rotation is chosen before the labels are placed between or on the
      // endpoint ticks. The initial caption cells divide the full length.
      let spacing = plot_width / categories.len().max(1) as f32 * authored_skip.unwrap_or(1) as f32;
      let angle = automatic_category_label_rotation(maximum_word, natural_line, spacing);
      if angle == -90.0
        && authored_skip.is_none()
        && automatic_skip(maximum_width) <= automatic_skip(natural_line)
      {
        // Prefer horizontal captions if a quarter turn cannot display
        // more labels.
        0.0
      } else {
        angle
      }
    },
    |angle| angle as f32 / 60_000.0,
  );
  let skip = authored_skip.unwrap_or_else(|| {
    if rotation.abs() <= f32::EPSILON {
      if maximum_word <= slot_width {
        1
      } else {
        automatic_skip(maximum_width)
      }
    } else if rotation.abs() == 90.0 {
      automatic_skip(natural_line)
    } else {
      1
    }
  });
  let wrap = axis
    .text_properties
    .as_deref()
    .and_then(|text| text.body_properties.wrap);
  let wrap_horizontal = wrap.map_or(authored_rotation.is_none(), |wrap| {
    wrap != a::TextWrappingValues::None
  });
  // In a manual inner plot the two-tick gap and Windows cell locate
  // rotated captions. At a quarter turn explicit wrapping turns lines
  // into columns, spaced by the font's natural line height.
  let (natural_line, label_gap, column_width) = if let CategoryLabelFit::Manual { device } = fit
    && rotation.abs() > f32::EPSILON
  {
    let face = metrics.vertical_metrics_for_text("0", style);
    let gap = category_caption_gap(face, axis.label_offset.as_ref(), device);
    if rotation.abs() == 90.0
      && authored_rotation.is_some()
      && wrap != Some(a::TextWrappingValues::None)
    {
      (natural_line, gap, Some((available_height - gap).max(0.0)))
    } else {
      (word_chart_symbol_line_height(face), gap, None)
    }
  } else {
    (natural_line, category_label_gap(axis, natural_line), None)
  };
  let lines = categories
    .iter()
    .enumerate()
    .map(|(index, text)| {
      if index % skip != 0 || text.is_empty() {
        Vec::new()
      } else if let Some(width) = column_width {
        word_chart_text_lines(text, style, width, metrics)
      } else if rotation.abs() <= f32::EPSILON
        && wrap_horizontal
        && maximum_width > slot_width * skip as f32
      {
        word_chart_text_lines(text, style, slot_width * skip as f32, metrics)
      } else {
        vec![text.clone()]
      }
    })
    .collect::<Vec<_>>();
  let mut labels = HorizontalCategoryLabels {
    natural_line,
    label_gap,
    rotation,
    lines,
    alignment_widths: Vec::new(),
    band_height: 0.0,
  };
  let extent = if rotation.abs() <= f32::EPSILON {
    let line_count = labels.lines.iter().map(Vec::len).max().unwrap_or(0) as f32;
    natural_line * line_count
  } else {
    let (sin, cos) = rotation.to_radians().sin_cos();
    let sin = sin.abs();
    let cross_extent = natural_line * cos.abs();
    // The aligned prefix owns the band and the generated ellipsis can hang
    // past the tick.
    let width_limit = ((available_height - cross_extent) / sin).max(0.0);
    if column_width.is_none() {
      fit_category_label_width(
        &mut labels,
        a::TextVerticalOverflowValues::Ellipsis,
        width_limit,
        style,
        metrics,
      );
    }
    let width = (0..labels.lines.len())
      .step_by(skip)
      .map(|index| labels.alignment_width(index, style, metrics))
      .fold(0.0_f32, f32::max);
    width * sin + cross_extent
  };
  labels.band_height = extent + labels.label_gap;
  labels
}

pub(super) struct InteriorCategoryLabels {
  pub(super) rotation: f32,
  spacing: f32,
  natural_line: f32,
  label_gap: f32,
  authored_skip: Option<usize>,
}

impl InteriorCategoryLabels {
  pub(super) fn new(
    axis: &c::CategoryAxis,
    slot_width: f32,
    maximum_width: f32,
    natural_line: f32,
  ) -> Self {
    let authored_skip = axis
      .tick_label_skip
      .as_ref()
      .map(|skip| skip.val.max(1) as usize);
    let authored_rotation = axis
      .text_properties
      .as_deref()
      .and_then(|text| text.body_properties.rotation);
    let rotation = if let Some(value) = authored_rotation {
      value as f32 / 60_000.0
    } else if maximum_width > natural_line
      && maximum_width > slot_width * authored_skip.unwrap_or(1) as f32
    {
      -90.0
    } else {
      0.0
    };
    // Vertical captions consume one natural line along the category axis.
    // Native width, font-size and point-count controls choose the smallest
    // fitting integer stride. Authored label and tick spacing are independent.
    let spacing = if rotation.abs() > f32::EPSILON {
      natural_line
    } else {
      maximum_width
    };
    Self {
      rotation,
      spacing,
      natural_line,
      label_gap: category_label_gap(axis, natural_line),
      authored_skip,
    }
  }

  pub(super) fn right_inset(&self, slot_width: f32) -> f32 {
    if self.rotation.abs() < 90.0 {
      ((self.spacing - slot_width) * 0.5).max(0.0)
    } else {
      0.0
    }
  }

  pub(super) fn skip(&self, slot_width: f32) -> usize {
    self
      .authored_skip
      .unwrap_or_else(|| (self.spacing / slot_width).ceil().max(1.0) as usize)
  }

  pub(super) fn text_origin(
    &self,
    center: f32,
    axis_y: f32,
    width: f32,
    line_index: usize,
  ) -> (f32, f32, Option<(f32, f32)>) {
    category_label_origin(
      center,
      axis_y + self.label_gap + line_index as f32 * self.natural_line,
      width,
      self.natural_line,
      self.rotation,
    )
  }
}

pub(super) struct PivotCategoryBands<'a> {
  leaf: InteriorCategoryLabels,
  leaf_texts: Vec<String>,
  stride: usize,
  leaf_height: f32,
  parents: Vec<PivotCategoryBand<'a>>,
}

struct PivotCategoryBand<'a> {
  captions: Vec<(&'a ChartCategoryGroup, Vec<String>)>,
  boundaries: Vec<usize>,
  height: f32,
}

impl<'a> PivotCategoryBands<'a> {
  pub(super) fn measure(
    axis: &c::CategoryAxis,
    hierarchy: &'a ChartCategoryHierarchy,
    plot_width: f32,
    natural_line: f32,
    style: &ClusteredColumnStyle,
    metrics: &mut TextMetrics,
  ) -> Self {
    let text_style = &style.category_label;
    let slot_width = plot_width / hierarchy.point_count as f32;
    let leaf_texts = hierarchy.expanded_level(0);
    let maximum_width = leaf_texts
      .iter()
      .map(|text| word_chart_tick_label_width(text, text_style, metrics))
      .fold(0.0, f32::max);
    let leaf = InteriorCategoryLabels::new(axis, slot_width, maximum_width, natural_line);
    let device_dot = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
    let slot_on_device = (slot_width / device_dot).floor().max(1.0) * device_dot;
    let stride = leaf.skip(slot_on_device);
    let angle = leaf.rotation.to_radians();
    let band_clearance = leaf.label_gap + 0.75 * style.stroke_scale;
    let leaf_height =
      band_clearance + maximum_width * angle.sin().abs() + natural_line * angle.cos().abs();
    // Across the width controls, each parent wraps at five category slots
    // per covered point. A larger authored label interval widens that label.
    let parent_width_factor = leaf.authored_skip.unwrap_or(1).max(5) as f32;
    let parents = hierarchy
      .levels
      .iter()
      .skip(1)
      .map(|level| {
        let mut boundaries = Vec::with_capacity(level.groups.len() + 1);
        for group in &level.groups {
          boundaries.push(group.start_index);
          boundaries.push(group.start_index.saturating_add(group.span));
        }
        boundaries.sort_unstable();
        boundaries.dedup();
        let captions: Vec<_> = level
          .groups
          .iter()
          .filter(|group| {
            !group.text.is_empty()
              && leaf
                .authored_skip
                .is_none_or(|skip| group.start_index.is_multiple_of(skip))
          })
          .map(|group| {
            let width = slot_width * group.span as f32 * parent_width_factor;
            // Excel allows a break after a hyphen in postal codes.
            let (lines, _) = chart_text_lines_with_overflow(
              &group.text,
              text_style,
              width.max(0.01),
              ChartLabelWrapping {
                break_at_hyphen: true,
                ..Default::default()
              },
              metrics,
            );
            (group, lines)
          })
          .collect();
        let line_count = captions
          .iter()
          .map(|(_, lines)| lines.len())
          .max()
          .unwrap_or(1);
        PivotCategoryBand {
          captions,
          boundaries,
          height: natural_line * line_count as f32 + band_clearance,
        }
      })
      .collect();
    Self {
      leaf,
      leaf_texts,
      stride,
      leaf_height,
      parents,
    }
  }

  pub(super) fn height(&self) -> f32 {
    self.leaf_height + self.parents.iter().map(|band| band.height).sum::<f32>()
  }

  pub(super) fn leaf_height(&self) -> f32 {
    self.leaf_height
  }

  pub(super) fn lower(
    &self,
    items: &mut Vec<PageItem>,
    frame: ChartFrame,
    plot: PlotRect,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    metrics: &mut TextMetrics,
  ) {
    let mut axis_items = Vec::new();
    let point_count = self.leaf_texts.len();
    let slot_width = plot.width / point_count as f32;
    let axis_y = plot.top + plot.height;
    let mut y = axis_y + self.leaf_height;
    let bottom = frame.y_pt + frame.height_pt;
    let pen = ChartAxisPen {
      stroke: Some(&style.planar_axis_strokes[0]),
      width_pt: 0.5 * style.stroke_scale,
      color: style.gridline_color,
    };
    let boundary_x =
      |slot: usize| category_boundary_x(plot, slot as f32 / point_count as f32, frame.x_pt);
    let mut leaf_style = style.category_label.clone();
    leaf_style.rotation_deg = self.leaf.rotation;
    for (index, text) in self.leaf_texts.iter().enumerate().step_by(self.stride) {
      let center = plot.left + (index as f32 + 0.5) * slot_width;
      let width = word_chart_tick_label_width(text, &leaf_style, metrics);
      let (x, y, anchor) = self.leaf.text_origin(center, axis_y, width, 0);
      let y = y + word_chart_text_baseline_adjustment(metrics, text, &leaf_style);
      push_text_with_rotation_center(
        &mut axis_items,
        x,
        y,
        text.clone(),
        leaf_style.clone(),
        anchor,
      );
    }
    for band in &self.parents {
      if y >= bottom {
        break;
      }
      let separators = band.boundaries.iter().map(|&boundary| {
        let x = boundary_x(boundary.min(point_count));
        (common_point(x, y), common_point(x, y + band.height))
      });
      push_tick_path(&mut axis_items, pen, separators);
      for (group, lines) in &band.captions {
        let center =
          category_group_center_x(chart, group.start_index, group.span, point_count, plot);
        for (index, text) in lines.iter().enumerate() {
          let top = y + self.leaf.label_gap + self.leaf.natural_line * index as f32;
          if top >= bottom {
            break;
          }
          let x = center - word_chart_tick_label_width(text, &style.category_label, metrics) * 0.5;
          let top = top + word_chart_text_baseline_adjustment(metrics, text, &style.category_label);
          push_text_with_rotation_center(
            &mut axis_items,
            x,
            top,
            text.clone(),
            style.category_label.clone(),
            None,
          );
        }
      }
      y += band.height;
    }
    items.push(PageItem::Group {
      mask: None,
      clip: Some(common_rect(frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt).into()),
      transform: None,
      blend_mode: crate::common::BlendMode::Normal,
      opacity: 1.0,
      items: axis_items,
    });
  }
}

struct RotatedPivotBand<'a> {
  left: f32,
  right: f32,
  line_limit: usize,
  captions: Vec<(&'a ChartCategoryGroup, Vec<std::ops::Range<usize>>)>,
}

fn pivot_bar_label_lines(
  text: &str,
  span_height: f32,
  style: &TextStyle,
  metrics: &mut TextMetrics,
) -> Vec<std::ops::Range<usize>> {
  chart_text_line_ranges(
    text,
    span_height + 0.1,
    ChartLabelWrapping {
      break_at_hyphen: true,
      preserve_split_whitespace: true,
      ..Default::default()
    },
    |range| word_chart_tick_label_width(&text[range], style, metrics),
  )
  .0
}

pub(super) fn lower_collapsed_pivot_bars(
  frame: ChartFrame,
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  scale: LinearAxisScale,
  metrics: &mut TextMetrics,
) -> Option<Vec<PageItem>> {
  let Some(WorksheetCategoryLayout::PivotBars { page_clip }) = style.worksheet_category_layout
  else {
    return None;
  };
  let hierarchy = hierarchical_cartesian_category_axis(chart, false, false)?;
  let axis = chart.category_axis?;
  let legend = automatic_vertical_legend(frame, chart, style, scale, None, false, metrics);
  let device = style.stroke_scale;
  let available_width = frame.width_pt
    - 22.0 * device
    - legend
      .as_ref()
      .map_or(0.0, |legend| legend.frame_width + 6.0 * device);
  if available_width <= 0.0 {
    return None;
  }

  let category_style = &style.category_label;
  let vertical = metrics.vertical_metrics_for_text("Mg", category_style);
  let line_height = vertical.line_height_pt();
  let value_height =
    word_chart_natural_line_height(metrics.vertical_metrics_for_text("0", &style.value_label));
  let top = frame.y_pt + 11.0 * device + 0.475 * line_height;
  let bottom = frame.y_pt + frame.height_pt - 6.5 * device - 1.52 * value_height;
  if bottom <= top || line_height <= f32::EPSILON {
    return None;
  }
  let count = hierarchy.point_count;
  let plot = PlotRect {
    left: frame.x_pt,
    top,
    width: 0.0,
    height: bottom - top,
  };
  let slot = plot.height / count as f32;
  let authored_skip = axis
    .tick_label_skip
    .as_ref()
    .map(|skip| skip.val.max(1) as usize);
  let gap = category_style.font_size_pt;
  let clip_left = frame.x_pt.max(page_clip.origin.x.0);
  let clip_right = (frame.x_pt + frame.width_pt).min(page_clip.origin.x.0 + page_clip.size.width.0);
  let last_band_edge = (frame.x_pt + available_width).max(clip_right + gap);
  // Office lays out each rotated level in half the outer plot width. The
  // inset and integral line count belong to the level, independently of
  // whether the sum of all the levels leaves room for the series.
  let cap = ((available_width * 0.5 - gap) / line_height)
    .floor()
    .max(1.0) as usize;
  let mut left = frame.x_pt;
  let mut bands = Vec::with_capacity(hierarchy.levels.len().saturating_sub(1));
  for level in hierarchy.levels.iter().skip(1).rev() {
    if left >= last_band_edge {
      // These levels can no longer leave room for the plot or reach the PDF
      // text clip. Avoid wrapping hundreds of labels on each printed slice.
      break;
    }
    let captions: Vec<_> = level
      .groups
      .iter()
      .map(|group| {
        let lines = pivot_bar_label_lines(
          &group.text,
          slot * group.span as f32,
          category_style,
          metrics,
        );
        (group, lines)
      })
      .collect();
    let line_limit = captions
      .iter()
      .map(|(_, lines)| lines.len())
      .max()
      .unwrap_or(0)
      .min(cap);
    let right = left + line_limit as f32 * line_height + gap;
    bands.push(RotatedPivotBand {
      left,
      right,
      line_limit,
      captions,
    });
    left = right;
  }
  let leaves = if left < last_band_edge {
    hierarchy.expanded_level(0)
  } else {
    Vec::new()
  };
  let leaf_width = leaves
    .iter()
    .map(|text| word_chart_tick_label_width(text, category_style, metrics))
    .fold(0.0_f32, f32::max)
    .min(available_width * 0.5);
  if left - frame.x_pt + leaf_width + gap < available_width {
    return None;
  }

  let frame_bounds = PlotRect {
    left: frame.x_pt,
    top: frame.y_pt,
    width: frame.width_pt,
    height: frame.height_pt,
  };
  let frame_clip = common_rect(frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt);
  let mut items = Vec::new();
  push_chart_area_rect(
    &mut items,
    frame_bounds,
    chart.rounded_corners,
    ChartShapePaint {
      fill: Some(&style.chart_area_style.fill),
      stroke: None,
      fallback_fill_color: None,
      stroke_width_scale: 1.0,
    },
  );

  let mut axis_items = Vec::new();
  let pen = ChartAxisPen {
    stroke: Some(&style.planar_axis_strokes[0]),
    width_pt: 0.5 * device,
    color: style.gridline_color,
  };
  let snap = crate::units::quantize_points_to_office_print_grid;
  for band in bands
    .iter()
    .rev()
    .filter(|band| band.right > clip_left && band.left < clip_right)
  {
    let left = frame.x_pt + snap(band.left - frame.x_pt);
    let right = frame.x_pt + snap(band.right - frame.x_pt);
    let boundaries = band
      .captions
      .iter()
      .map(|(group, _)| group.start_index)
      .chain([count]);
    let separators = boundaries.map(|index| {
      let y = frame.y_pt + snap(plot.top - frame.y_pt + (count - index) as f32 * slot);
      (common_point(left, y), common_point(right, y))
    });
    push_tick_path(&mut axis_items, pen, separators);
  }

  let label_x = left + leaf_width;
  let leaf_stride = authored_skip.unwrap_or_else(|| {
    let slots = (plot.height / line_height).floor().max(1.0) as usize;
    count.div_ceil(slots)
  });
  if left < clip_right + gap && label_x >= clip_left - gap {
    for (index, label) in leaves.into_iter().enumerate().step_by(leaf_stride) {
      let width = word_chart_tick_label_width(&label, category_style, metrics);
      let center = category_group_center_y(chart, index, 1, count, plot);
      let top = center - line_height * 0.5
        + word_chart_text_baseline_adjustment(metrics, &label, category_style);
      push_text(
        &mut axis_items,
        label_x - width,
        top,
        label,
        category_style.clone(),
      );
    }
  }

  let mut rotated_style = category_style.clone();
  rotated_style.rotation_deg = -90.0;
  rotated_style.office_text_array = true;
  crate::docx::quantize_word_fixed_output_text_style(&mut rotated_style);
  let baseline_inset = snap(vertical.directwrite_baseline_offset_pt) + 0.768 * device;
  for band in bands.into_iter().rev() {
    let first_x = band.left + baseline_inset;
    if first_x > clip_right + gap || band.right < clip_left - gap {
      continue;
    }
    for (group, mut lines) in band.captions {
      if let Some(skip) = authored_skip {
        if !group.start_index.is_multiple_of(skip) {
          continue;
        }
        lines = pivot_bar_label_lines(
          &group.text,
          slot * group.span as f32 * skip as f32,
          category_style,
          metrics,
        );
      }
      let visible_lines = band.line_limit.min(lines.len());
      let alignment = band.line_limit - visible_lines;
      let center =
        category_group_center_y(chart, group.start_index, group.span, count, plot) + 0.04 * device;
      for (index, range) in lines.iter().take(visible_lines).enumerate() {
        let x = first_x + (alignment + index) as f32 * line_height;
        if range.is_empty() || x < clip_left - gap || x > clip_right + gap {
          continue;
        }
        let prefix = &group.text[range.clone()];
        let y = center + word_chart_tick_label_width(prefix, category_style, metrics) * 0.5;
        let mut text = prefix.to_string();
        if index + 1 == visible_lines && lines[visible_lines..].iter().any(|line| !line.is_empty())
        {
          text.push('…');
        }
        let mut paint = rotated_style.clone();
        if text.chars().nth(1).is_some() {
          paint.semantic_character_advances_pt =
            chart_device_advances(&text, category_style, metrics).map(|(_, advances)| advances);
        }
        let baseline = data_label_run_baseline_offset(metrics, &text, &paint);
        push_text_with_rotation_center(&mut axis_items, x, y - baseline, text, paint, Some((x, y)));
      }
    }
  }

  if let Some(legend) = legend.as_ref() {
    lower_vertical_legend(
      &mut axis_items,
      frame.x_pt,
      VerticalLegendGeometry {
        frame,
        measured_title_band: None,
        legend: Some(legend),
      },
      chart,
      style,
      scale,
    );
  }
  items.push(PageItem::Group {
    mask: None,
    clip: Some(frame_clip.into()),
    transform: None,
    blend_mode: crate::common::BlendMode::Normal,
    opacity: 1.0,
    items: axis_items,
  });
  push_chart_area_rect(
    &mut items,
    frame_bounds,
    chart.rounded_corners,
    ChartShapePaint {
      fill: None,
      stroke: Some(&style.chart_area_style.stroke),
      fallback_fill_color: None,
      stroke_width_scale: 1.0,
    },
  );
  Some(items)
}

#[derive(Clone, Copy)]
pub(super) struct CategoryAxes {
  pub(super) plot: PlotRect,
  pub(super) scale: LinearAxisScale,
  pub(super) horizontal_y: f32,
  pub(super) vertical_x: f32,
  pub(super) x_grid_origin: f32,
  pub(super) y_grid_origin: f32,
  pub(super) category_count: usize,
  pub(super) snap_value_ticks: bool,
  pub(super) horizontal_tick_length: f32,
  pub(super) vertical_tick_length: f32,
}

#[derive(Clone, Copy)]
pub(super) struct TickDefaults {
  major: c::TickMarkValues,
  empty_major: c::TickMarkValues,
  minor: c::TickMarkValues,
}

impl TickDefaults {
  pub(super) fn for_layout(style: &ClusteredColumnStyle) -> Self {
    use c::TickMarkValues::{Cross, None, Outside};
    if style.worksheet_category_layout.is_none() {
      return Self {
        major: Outside,
        empty_major: Cross,
        minor: None,
      };
    }
    if style.excel_2007_chart_defaults
      || (style.chart_style_id <= 32
        && matches!(
          style.worksheet_category_layout,
          Some(WorksheetCategoryLayout::Columns | WorksheetCategoryLayout::Bars { .. })
        ))
    {
      Self {
        major: Outside,
        empty_major: Outside,
        minor: None,
      }
    } else {
      Self {
        major: Cross,
        empty_major: Cross,
        minor: Cross,
      }
    }
  }

  pub(super) fn major(self, source: Option<&c::MajorTickMark>) -> c::TickMarkValues {
    source.map_or(self.major, |tick| tick.val.unwrap_or(self.empty_major))
  }

  pub(super) fn minor(self, source: Option<&c::MinorTickMark>) -> c::TickMarkValues {
    source.and_then(|tick| tick.val).unwrap_or(self.minor)
  }
}

impl CategoryAxes {
  pub(super) fn lower_grid(
    &self,
    items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    ticks: &[(f64, String)],
  ) {
    if let Some(stroke) = &style.category_minor_gridline_stroke
      && chart.category_axis.is_some_and(category_axis_is_visible)
    {
      let stroke = ShapeStyleValue::Paint(stroke.clone());
      let pen = ChartAxisPen {
        stroke: Some(&stroke),
        width_pt: 0.75 * style.stroke_scale,
        color: style.gridline_color,
      };
      let divisions = self
        .category_count
        .saturating_sub(usize::from(!chart.category_axis_shifted));
      let major = style.category_major_gridline_stroke.is_some();
      let columns = discrete_axis_grid_positions(divisions, !major, true).filter_map(|slot| {
        let x = category_boundary_x(self.plot, slot, self.x_grid_origin);
        // The value-axis pen owns the coincident boundary.
        if (x - self.vertical_x).abs() <= f32::EPSILON
          && style.planar_axis_strokes[1] != ShapeStyleValue::NoPaint
        {
          return None;
        }
        Some((
          common_point(x, self.plot.top),
          common_point(x, self.plot.top + self.plot.height),
        ))
      });
      push_tick_path(items, pen, columns);
    }
    if let Some(stroke) = &style.category_major_gridline_stroke
      && chart.category_axis.is_some_and(category_axis_is_visible)
    {
      let stroke = ShapeStyleValue::Paint(stroke.clone());
      let pen = ChartAxisPen {
        stroke: Some(&stroke),
        width_pt: 0.75 * style.stroke_scale,
        color: style.gridline_color,
      };
      let divisions = self
        .category_count
        .saturating_sub(usize::from(!chart.category_axis_shifted));
      let columns = (0..=divisions).map(|slot| {
        let x = category_boundary_x(
          self.plot,
          slot as f32 / divisions.max(1) as f32,
          self.x_grid_origin,
        );
        (
          common_point(x, self.plot.top),
          common_point(x, self.plot.top + self.plot.height),
        )
      });
      push_tick_path(items, pen, columns);
    }
    if !chart
      .value_axis
      .is_some_and(|axis| axis.major_gridlines.is_some())
    {
      return;
    }
    let horizontal_axis_paints = chart
      .category_axis
      .map(category_axis_is_visible)
      .or_else(|| chart.date_axis.map(date_axis_is_visible))
      .unwrap_or(false)
      && style.planar_axis_strokes[0] != ShapeStyleValue::NoPaint;
    let pen = ChartAxisPen {
      stroke: Some(&style.value_major_gridline_stroke),
      width_pt: 0.75 * style.stroke_scale,
      color: style.gridline_color,
    };
    self.lower_value_grid(items, chart, ticks, pen, horizontal_axis_paints, style);
  }

  pub(super) fn lower_value_grid(
    &self,
    items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    ticks: &[(f64, String)],
    pen: ChartAxisPen<'_>,
    horizontal_axis_paints: bool,
    style: &ClusteredColumnStyle,
  ) {
    let manual_chartsheet = style.chartsheet && has_manual_planar_category_axes(chart);
    let classic_worksheet_columns = style.uses_classic_worksheet_columns();
    let gridlines = ticks.iter().filter_map(|(value, _)| {
      let y = value_y(*value, self.scale, self.plot.top, self.plot.height);
      // Office gives the category axis the coincident interval. Hiding its
      // pen leaves the gridline at that ordinate visible.
      if horizontal_axis_paints && (y - self.horizontal_y).abs() < 0.0001 {
        return None;
      }
      // The outer plot keeps its measured edges. Area and PivotChart grid
      // strokes inside the plot share the printer grid with the series.
      let y = if (manual_chartsheet
        || classic_worksheet_columns
        || chart.pivot_source.is_some()
        || matches!(
          style.worksheet_category_layout,
          Some(WorksheetCategoryLayout::Area { .. } | WorksheetCategoryLayout::DualValueAxes)
        ))
        && *value > self.scale.minimum
        && *value < self.scale.maximum
      {
        self.y_grid_origin + fixed_chart_data_edge(y - self.y_grid_origin, true)
      } else {
        y
      };
      Some((
        common_point(self.plot.left, y),
        common_point(self.plot.left + self.plot.width, y),
      ))
    });
    if manual_chartsheet
      || classic_worksheet_columns
      || matches!(
        style.worksheet_category_layout,
        Some(WorksheetCategoryLayout::PivotColumns { .. } | WorksheetCategoryLayout::DualValueAxes)
      )
    {
      push_tick_path(items, pen, gridlines);
    } else {
      for (start, end) in gridlines {
        pen.draw(items, (start.x.0, start.y.0), (end.x.0, end.y.0));
      }
    }
  }

  pub(super) fn lower_axes(
    &self,
    items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    style: &ClusteredColumnStyle,
    ticks: &[(f64, String)],
    pivot_leaf_height: Option<f32>,
    date_ticks: Option<&[ChartCategoryTick]>,
  ) {
    let pen = |index: usize| ChartAxisPen {
      stroke: Some(&style.planar_axis_strokes[index]),
      width_pt: 0.75 * style.stroke_scale,
      color: style.gridline_color,
    };
    let defaults = TickDefaults::for_layout(style);
    if let Some(axis) = chart
      .category_axis
      .filter(|axis| category_axis_is_visible(axis))
    {
      let pen = pen(0);
      pen.draw(
        items,
        (self.plot.left, self.horizontal_y),
        (self.plot.left + self.plot.width, self.horizontal_y),
      );
      self.lower_category_ticks(items, chart, axis, defaults, pen, pivot_leaf_height);
    } else if let Some(axis) = chart.date_axis.filter(|axis| date_axis_is_visible(axis)) {
      let pen = pen(0);
      pen.draw(
        items,
        (self.plot.left, self.horizontal_y),
        (self.plot.left + self.plot.width, self.horizontal_y),
      );
      lower_horizontal_axis_major_ticks(
        items,
        chart,
        HorizontalAxisTickContext {
          default_tick_mark: Some(defaults.major(axis.major_tick_mark.as_ref())),
          outward_up: None,
          plot: self.plot,
          axis_y: self.horizontal_y,
          x_scale: None,
          date_ticks,
          category_count: self.category_count,
          pen,
          tick_length_pt: self.horizontal_tick_length,
        },
      );
    }
    if let Some(axis) = chart.value_axis.filter(|axis| value_axis_is_visible(axis)) {
      self.lower_value_axis(items, axis, ticks, pen(1), style);
    }
  }

  pub(super) fn lower_value_axis(
    &self,
    items: &mut Vec<PageItem>,
    axis: &c::ValueAxis,
    ticks: &[(f64, String)],
    pen: ChartAxisPen<'_>,
    style: &ClusteredColumnStyle,
  ) {
    pen.draw(
      items,
      (self.vertical_x, self.plot.top),
      (self.vertical_x, self.plot.top + self.plot.height),
    );
    self.lower_value_ticks(
      items,
      axis,
      ticks,
      TickDefaults::for_layout(style),
      pen,
      self.snap_value_ticks,
    );
  }

  fn lower_category_ticks(
    &self,
    items: &mut Vec<PageItem>,
    chart: &ClusteredColumnChart<'_>,
    axis: &c::CategoryAxis,
    defaults: TickDefaults,
    pen: ChartAxisPen<'_>,
    leaf_height: Option<f32>,
  ) {
    let outward = if axis.axis_position.val == c::AxisPositionValues::Top {
      -1.0
    } else {
      1.0
    };
    let major_length = self.horizontal_tick_length;
    let major_offsets = major_tick_offsets(
      defaults.major(axis.major_tick_mark.as_ref()),
      outward,
      major_length,
    );
    let minor_offsets = major_tick_offsets(
      defaults.minor(axis.minor_tick_mark.as_ref()),
      outward,
      major_length * 0.75,
    );
    let divisions = if chart.category_axis_shifted {
      self.category_count
    } else {
      self.category_count.saturating_sub(1)
    };
    let skip = axis
      .tick_mark_skip
      .as_ref()
      .map_or(1, |skip| skip.val.max(1) as usize);
    let x_at = |slot: f32| {
      let fraction = slot / divisions.max(1) as f32;
      let position = if chart.category_axis_reversed {
        1.0 - fraction
      } else {
        fraction
      };
      category_boundary_x(self.plot, position, self.x_grid_origin)
    };
    let point = |x, offset| common_point(x, self.horizontal_y + offset);
    let major = (0..=divisions).step_by(skip).map(|slot| x_at(slot as f32));
    let minor = category_minor_tick_slots(divisions, skip).map(x_at);
    let minor_lines = tick_lines(minor, minor_offsets, point);
    if let Some(height) = leaf_height {
      // Each leaf separator shares its exact boundary and paint operation
      // with the ordinary category tick at that boundary.
      let leaf_lines = (0..=divisions).flat_map(|slot| {
        let x = x_at(slot as f32);
        let tick = major_offsets
          .filter(|_| slot.is_multiple_of(skip))
          .map(|(start, end)| (point(x, start), point(x, end)));
        tick
          .into_iter()
          .chain(std::iter::once((point(x, 0.0), point(x, height))))
      });
      push_tick_path(items, pen, minor_lines.chain(leaf_lines));
    } else {
      push_tick_path(
        items,
        pen,
        minor_lines.chain(tick_lines(major, major_offsets, point)),
      );
    }
  }

  fn lower_value_ticks(
    &self,
    items: &mut Vec<PageItem>,
    axis: &c::ValueAxis,
    ticks: &[(f64, String)],
    defaults: TickDefaults,
    pen: ChartAxisPen<'_>,
    snap: bool,
  ) {
    let outward = if axis.axis_position.val == c::AxisPositionValues::Right {
      1.0
    } else {
      -1.0
    };
    let major_length = self.vertical_tick_length;
    let major_offsets = major_tick_offsets(
      defaults.major(axis.major_tick_mark.as_ref()),
      outward,
      major_length,
    );
    let minor_offsets = major_tick_offsets(
      defaults.minor(axis.minor_tick_mark.as_ref()),
      outward,
      major_length * 0.75,
    );
    let y_at = |value| {
      let y = value_y(value, self.scale, self.plot.top, self.plot.height);
      fixed_chart_data_edge(
        y,
        snap && value > self.scale.minimum && value < self.scale.maximum,
      )
    };
    let point = |y, offset| common_point(self.vertical_x + offset, y);
    let major = ticks.iter().map(|(value, _)| y_at(*value));
    // Excel starts at the actual minimum and keeps minor marks at major
    // tick values. Both sequences use the same pen and paint in one pass.
    let minor = minor_offsets
      .map(|_| {
        value_axis_minor_ticks(
          self.scale,
          axis.minor_unit.as_ref().map(|unit| unit.val),
          None,
        )
      })
      .into_iter()
      .flatten()
      .map(y_at);
    push_tick_path(
      items,
      pen,
      tick_lines(minor, minor_offsets, point).chain(tick_lines(major, major_offsets, point)),
    );
  }
}

pub(crate) fn area_shadow_bounds(
  plot: crate::common::Rect,
  stroke_scale: f32,
) -> crate::common::Rect {
  let snap = crate::units::quantize_points_to_office_print_grid;
  let left = snap(plot.origin.x.0);
  let top = snap(plot.origin.y.0);
  let guard = snap(0.75 * stroke_scale);
  let right = snap(plot.origin.x.0 + plot.size.width.0) + guard;
  let bottom = snap(plot.origin.y.0 + plot.size.height.0) + guard;
  common_rect(left, top, right - left, bottom - top)
}

pub(super) fn visible_area_shadow_clip(
  plot: PlotRect,
  stroke_scale: f32,
  page_clip: crate::common::Rect,
) -> Option<crate::common::Rect> {
  let bounds = area_shadow_bounds(
    common_rect(plot.left, plot.top, plot.width, plot.height),
    stroke_scale,
  );
  let left = bounds.origin.x.0;
  let top = bounds.origin.y.0;
  let right = left + bounds.size.width.0;
  let bottom = top + bounds.size.height.0;
  let page_left = page_clip.origin.x.0;
  let page_top = page_clip.origin.y.0;
  // A chart can continue on another worksheet page with only its legend.
  // Cull the complete shadow clip before allocating any series bitmaps.
  (right > page_left
    && bottom > page_top
    && left < page_left + page_clip.size.width.0
    && top < page_top + page_clip.size.height.0)
    .then_some(bounds)
}

pub(super) fn category_minor_tick_slots(
  divisions: usize,
  skip: usize,
) -> impl Iterator<Item = f32> {
  // Minor ticks bisect the marked intervals and include the closing edge
  // when a full interval ends there.
  let end = (divisions > 0 && divisions.is_multiple_of(skip)).then_some(divisions as f32);
  (0..divisions)
    .step_by(skip)
    .map(move |slot| slot as f32 + skip as f32 * 0.5)
    .take_while(move |&slot| slot <= divisions as f32)
    .chain(end)
}

pub(super) fn discrete_axis_grid_positions(
  divisions: usize,
  boundaries: bool,
  midpoints: bool,
) -> impl Iterator<Item = f32> {
  (0..=divisions.saturating_mul(2))
    .filter(move |slot| if slot % 2 == 0 { boundaries } else { midpoints })
    .map(move |slot| slot as f32 / (2.0 * divisions.max(1) as f32))
}

pub(super) fn tick_lines(
  positions: impl Iterator<Item = f32>,
  offsets: Option<(f32, f32)>,
  point: impl Fn(f32, f32) -> Point,
) -> impl Iterator<Item = (Point, Point)> {
  offsets
    .map(|(start, end)| {
      positions.map(move |coordinate| (point(coordinate, start), point(coordinate, end)))
    })
    .into_iter()
    .flatten()
}

fn category_boundary_x(plot: PlotRect, position: f32, grid_origin: f32) -> f32 {
  let x = plot.left + position * plot.width;
  if position > 0.0 && position < 1.0 {
    grid_origin + fixed_chart_data_edge(x - grid_origin, true)
  } else {
    x
  }
}

pub(super) fn push_tick_path(
  items: &mut Vec<PageItem>,
  pen: ChartAxisPen<'_>,
  ticks: impl Iterator<Item = (Point, Point)>,
) {
  super::push_chart_line_segments(items, pen, ticks, 1.0, false);
}
