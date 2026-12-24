//! BIFF pie groups share Excel's radial layout, label fitting and 3-D
//! projection. The series values and formatting come from BIFF directly.
use super::cartesian::{EmbeddedTitle, PIXEL, chart_inset_pixels, legend_advance_px, scaled_size};
use super::classic::{classic_color, text_layout};
use super::{
  BLACK, CellRect, ChartData, ChartHost, ExcelImport, Paint, category, linked_number_format, rgb,
  text_style, value,
};
use crate::common::{self, drawingml_image_effects as fx};
use crate::pptx::chart::{
  ChartFrame, ChartLayoutProfile, RadialChartDecoration, RadialChartStyle,
  excel_chart::RadialLayoutHost, lower_radial_chart_with_overlays, solid_chart_shape_style,
};
use crate::render::chart::{
  self, Chart3DView, ChartLayoutMode, ChartLegendPosition, ChartManualLayout, ChartTitleText,
  ClusteredColumnDataLabel, PieChartModel, RadialChartKind,
};
use crate::xlsx::display::{self, a};
use crate::xlsx::drawing::ChartResourceCatalog;
use olecfsdk::xls::{
  ChartDataLabelExtContentsFlags as Fields, ChartPieFlags, ChartPieRecord, CrtLayout12AFlags,
};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart::DataLabelPositionValues as Position;

// Legend placement uses the continuous projection. A manual plot is
// fitted on the screen grid, including the wall depth before rotation.
fn projected_height(view: Chart3DView, diameter: f32, snap: impl Fn(f32) -> f32) -> f32 {
  let (sin, cos) = view.rotate_x_deg.clamp(0., 90.).to_radians().sin_cos();
  // The wall occupies one seventh of the diameter at 100% height.
  let wall = snap(diameter * view.height_percent / 700.);
  snap(diameter * sin) + snap(wall * cos)
}

pub(super) fn projected_aspect(view: Chart3DView) -> f32 {
  projected_height(view, 1., std::convert::identity)
}

// MS-XLS Pos uses 4000 SPRC across the chart. On import Excel maps the
// edges relative to the automatic pie and the two remaining margins,
// then fits the projected cylinder on the screen grid, before printing.
fn inner_pie_layout(
  model: &PieChartModel<'_>,
  style: &RadialChartStyle,
  source: &super::Chart,
  [w, h]: [f32; 2],
  metrics: &mut super::TextMetrics,
) -> Option<ChartManualLayout> {
  use crate::pptx::chart::{word_chart_natural_line_height, word_chart_text_lines};
  let layout = model.plot_layout.filter(|l| l.targets_inner_plot)?;
  let pos = source
    .plot
    .filter(|p| p.top_left_mode == 2 && p.bottom_right_mode == 2)?;
  let view = model.view_3d?;
  let [x, y, dx, dy] = [pos.x1, pos.y1, pos.x2, pos.y2].map(|v| v as f32 / 4000.);
  if x < 0. || y < 0. || x + dx > 1. || y + dy > 1. || w <= 0. || h <= 0. {
    return None;
  }
  let inset = super::cartesian::chart_inset_pixels(source);
  let inside = h - 2. * inset;
  if inside <= 0. || w <= 2. * inset {
    return None;
  }
  let title_line = if model.title.is_some() {
    word_chart_natural_line_height(metrics.line_vertical_metrics(&style.title)) / PIXEL
  } else {
    0.
  };
  let title = if title_line > 0. {
    (title_line + 3. / PIXEL).round()
  } else {
    0.
  };
  // The longest wrapped caption controls the vertical clearance. Like
  // the final label pass, cap the outer box at a fifth of chart width.
  let label_height = model
    .data_labels
    .iter()
    .enumerate()
    .map(|(i, label)| {
      let font = style
        .data_label_styles
        .get(i)
        .and_then(Option::as_ref)
        .unwrap_or(&style.data_label);
      let width = (w * PIXEL / 5. - 6.).max(1.);
      let lines = word_chart_text_lines(&label.text, font, width, metrics).len();
      (word_chart_natural_line_height(metrics.line_vertical_metrics(font)) * lines as f32 + 3.)
        / PIXEL
    })
    .fold(0.0_f32, f32::max);
  // The automatic plot stops shrinking at a quarter of the chart.
  // Approximate the change in usable height in title lines. Sweeping
  // Pos in single SPRC steps gives separate slopes for the minimum
  // and unconstrained plot. The old title offset uses Chart.dy, before
  // the worksheet anchor is resized.
  let band = (inside - 2. * title).max(0.);
  let fitted = (band - 2.75 * label_height) * 0.8;
  let minimum = inside * 0.25;
  let clamped = fitted <= minimum;
  let (span, allowance) = if clamped {
    // At the floor Excel measures an integer radius, not a diameter.
    (2. * ((inside + 1.) / 8.).floor(), 0.72)
  } else {
    (fitted.round(), 1.56)
  };
  let scale = (inside - allowance * title).round();
  if scale <= span || title * 2. + span >= inside {
    return None;
  }
  // The snapped minimum also shifts the title clearance. This is an
  // empirical screen-pixel correction from varying both row markers.
  let center = if clamped {
    (h * 0.5).floor() + title + 0.8 + 0.6 * (span - minimum)
  } else {
    (h + 1.) * 0.5 + title
  };
  let (old_width, old_height) = source
    .extent
    .map_or((w, h), |(x, y)| (x / PIXEL, y / PIXEL));
  let old_center = 0.5 + (2. / 3.) * title / old_height;
  let start = old_center - span * 0.5 / scale;
  let end = old_center + span * 0.5 / scale;
  if start <= 0. || end >= 1. {
    return None;
  }
  let vertical = |v: f32| {
    if v < start {
      inset + v / start * (center - span * 0.5 - inset)
    } else if v > end {
      h - inset - (1. - v) / (1. - end) * (h - inset - center - span * 0.5)
    } else {
      center + (v - old_center) * scale
    }
  };
  // The horizontal Pos scale changes with the worksheet anchor and
  // the saved Chart width, independently of changes in row height.
  // Approximate the two resize slopes measured with and without the
  // minimum plot. Keep each rounded edge: even a one-SPRC shift can
  // change the diameter without changing the authored extent.
  let across = w - 2. * inset;
  let horizontal_scale = if clamped {
    (w + old_width + inset) * 0.5
  } else {
    2. * across - old_width - 0.8 * title
  }
  .round();
  let horizontal = |v: f32| ((w + 1.) * 0.5 + (v - 0.5) * horizontal_scale).round();
  let (left, right) = (horizontal(x), horizontal(x + dx));
  let diameter = right - left;
  let top = vertical(y).round();
  let available = vertical(y + dy).round() - top;
  // Keep the authored layout if extrapolating a large resize would
  // invert the plot or put either edge outside the chart.
  if diameter <= 0. || available <= 0. || left < 0. || right > w {
    return None;
  }
  // Project before scaling down to fit. A continuous aspect ratio
  // loses several pixels on a shallow pie at adjacent marker positions.
  let projected = projected_height(view, diameter, f32::round);
  if projected <= 0. {
    return None;
  }
  let height = projected.min(available);
  let width = (diameter * height / projected).round();
  let x = Some(((left + right - width) * 0.5).floor() / w);
  let y = Some((top + ((available - height) * 0.5).floor()) / h);
  let width = Some(width / w);
  let height = Some(height / h);
  Some(ChartManualLayout {
    x,
    y,
    width,
    height,
    x_mode: ChartLayoutMode::Edge,
    y_mode: ChartLayoutMode::Edge,
    width_mode: ChartLayoutMode::Factor,
    height_mode: ChartLayoutMode::Factor,
    ..layout
  })
}

// Excel imports pre-CrtLayout12A pies on a half-pixel grid. The
// Legend rectangle is cached even when AUTO_POSITION is set. Like
// ShtProps with fAlwaysAutoPlotArea clear, it must be remeasured.
fn worksheet_pie_layout(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  model: &mut PieChartModel<'_>,
  frame: CellRect,
  [w, h]: [f32; 2],
) -> Option<(ChartFrame, Option<EmbeddedTitle>, super::TextStyle)> {
  use crate::xlsx::worksheet::OFFICE_WORKSHEET_FONT_DPI as DPI;
  use olecfsdk::xls::ChartLegendFlags as Flags;
  let chart = data.chart;
  let legend = chart.legend?;
  if model.kind != RadialChartKind::Pie
    || chart.layout.is_some()
    || chart.plot.is_some()
    || chart.legend_layout.is_some()
    || !model.data_labels.is_empty()
    || !legend
      .flags
      .contains(Flags::AUTO_POSITION | Flags::VERTICAL)
    || !matches!(legend.legend_type, 3 | 4)
    || w <= 0.
    || h <= 0.
  {
    return None;
  }
  let font = chart
    .legend_font
    .or(chart.unscaled_font)
    .or(chart.default_font);
  let mut key = text_style(import, font);
  let size = scaled_size(chart.font_basis(font)?, chart.plot_growth, [w, h]);
  // Measure the original FontX before Excel reduces the printed legend
  // to 92%. At 192 dpi a 10 pt Arial digit advances 15 device pixels.
  key.font_size_pt = size;
  let longest = model
    .categories
    .iter()
    .map(|label| {
      paint
        .metrics
        .gdi_printer_text_extents_pt(label, &key, DPI)
        .map(|m| m.unpositioned_width_pt / PIXEL)
        .unwrap_or_else(|| legend_advance_px(paint, label, &key))
    })
    .fold(0., f32::max);
  let em = key.font_size_pt / PIXEL;
  // The symbol and gap scale with the font, the frame padding stays
  // fixed. The row pitch follows the realized Windows cell height.
  let width = longest + (em * 1.2 + 4. / PIXEL).round();
  let pitch = paint
    .metrics
    .gdi_printer_cell_metrics("Mg", &key, DPI)
    .map_or(em * 1.5, |m| {
      (m.ascent_pt + m.descent_pt) / PIXEL + (3. / PIXEL).max(em * 0.25)
    });
  let rows = model.visible_legend_indices.len() as f32;
  let height = pitch.round() * rows + 1.;
  key.font_size_pt = (size * 0.92 * 20.).floor() / 20.;
  let title = EmbeddedTitle::measure(paint, import, data, frame, [w, h], 1.);
  // On the screen the side key and the circle have the same vertical
  // center. Reserve the key and its gap before fitting the circle. The
  // two radial margins grow by about 6% of the usable span apiece.
  let inset = chart_inset_pixels(chart) + (1. / PIXEL).round();
  let band = title.as_ref().map_or(0., |t| t.reserve + 1.);
  let left_key = legend.legend_type == 4;
  let gap = 3. / PIXEL;
  let across = w - 2. * inset - width - gap;
  let down = h - 2. * inset;
  let diameter = ((across * 0.88).min(down * 0.88 - band) - inset).round();
  if diameter <= 0. || height > down - band {
    return None;
  }
  let cx = inset + across * 0.5 + if left_key { width + gap } else { 0. };
  let cy = (h + band) * 0.5;
  let left = if left_key { inset } else { w - inset - width };
  model.plot_layout = Some(ChartManualLayout {
    targets_inner_plot: true,
    x: Some((cx - diameter * 0.5) / w),
    y: Some((cy - diameter * 0.5) / h),
    width: Some(diameter / w),
    height: Some(diameter / h),
    x_mode: ChartLayoutMode::Edge,
    y_mode: ChartLayoutMode::Edge,
    ..Default::default()
  });
  model.title = None;
  let sx = frame.width_pt / w;
  let sy = frame.height_pt / h;
  let key_frame = ChartFrame {
    // The printed frame and the entry grid start one chart pixel in.
    x_pt: frame.x_pt + left * sx + crate::units::POINTS_PER_CSS_PIXEL,
    y_pt: frame.y_pt + (cy - height * 0.5) * sy,
    width_pt: width * sx,
    height_pt: height * sy,
  };
  Some((key_frame, title, key))
}

// ShapePropsStream contains DrawingML inside the BIFF chart. Keep the
// legacy paint as fallback for a missing or unresolved fill or line.
fn shape_style(
  import: &ExcelImport,
  resources: &ChartResourceCatalog,
  fill: Option<&a::ShapePropertiesChoice2>,
  pen: Option<&a::Outline>,
  mut style: common::ShapeStyle<'static>,
) -> common::ShapeStyle<'static> {
  if let Some(fill) = fill.and_then(|f| drawing_fill(import, resources, f)) {
    style.fill = fill;
  }
  if let Some(pen) = pen {
    style.stroke = display::xlsx_chart_outline_style(pen, import, resources, style.stroke);
  }
  style
}

fn drawing_fill(
  import: &ExcelImport,
  resources: &ChartResourceCatalog,
  fill: &a::ShapePropertiesChoice2,
) -> Option<common::ShapeStyleValue<common::Fill<'static>>> {
  use a::ShapePropertiesChoice2 as Source;
  use common::ShapeStyleValue::{NoPaint, Paint};
  Some(match fill {
    Source::NoFill(_) => NoPaint,
    Source::SolidFill(f) => Paint(common::Fill::Solid(display::xlsx_chart_solid_paint(
      f, import, resources,
    )?)),
    Source::GradientFill(f) => Paint(display::xlsx_chart_gradient_fill(
      f, import, resources, None, false,
    )?),
    Source::PatternFill(f) => Paint(common::Fill::Pattern(display::xlsx_chart_pattern_fill(
      f, import, resources, None, false,
    ))),
    Source::BlipFill(_) | Source::GroupFill => return None,
  })
}

pub(in crate::xlsx::display) fn pie_3d_frame_style(
  import: &ExcelImport,
  source: &super::Chart,
) -> Option<common::ShapeStyle<'static>> {
  source.pie?;
  source.view?;
  if source.series.is_empty() {
    return None;
  }
  Some(chart_area_style(
    import,
    &ChartResourceCatalog::default(),
    source,
  ))
}

fn chart_area_style(
  import: &ExcelImport,
  resources: &ChartResourceCatalog,
  source: &super::Chart,
) -> common::ShapeStyle<'static> {
  shape_style(
    import,
    resources,
    source.frame_drawing_fill.as_ref(),
    source.frame_outline.as_deref(),
    solid_chart_shape_style(
      super::cartesian::fill(source.frame_fill, Some(rgb(0xffffff))),
      if source
        .layout
        .is_some_and(|l| l.flags.contains(CrtLayout12AFlags::LAYOUT_TARGET_INNER))
      {
        super::cartesian::outline(source.frame, 0.5)
      } else {
        super::frame_outline(source)
      },
    ),
  )
}

pub(super) fn draw(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  pie: ChartPieRecord,
  rect: CellRect,
  host: ChartHost,
) {
  let source = data.chart;
  let Some(series) = source.series.first() else {
    return;
  };
  let (print, dpi, screen_size) = host.output();
  let frame = print.frame(rect);
  let view = source
    .view
    .map(|view| super::classic::view_3d(source, view));
  let kind = if view.is_some() {
    RadialChartKind::Pie3D
  } else if pie.doughnut_hole_percent != 0 {
    RadialChartKind::Doughnut
  } else {
    RadialChartKind::Pie
  };
  let position = |dlp| match dlp {
    Some(1) => Position::OutsideEnd,
    Some(2) => Position::InsideEnd,
    Some(3) => Position::Center,
    _ if kind == RadialChartKind::Doughnut => Position::Center,
    _ => Position::BestFit,
  };
  let resources = ChartResourceCatalog::default();
  let resolver = display::XlsxImageEffectColorResolver {
    import,
    image_resources: &Default::default(),
    chart_resource: Some(&resources),
    placeholder_color: None,
  };
  let mut point_image_effects = Vec::new();
  let mut point_colors = Vec::new();
  let mut point_styles = Vec::new();
  let mut point_explosion_percent = Vec::new();
  let categories: Vec<_> = (0..series.count)
    .map(|i| category(import, series, i as u16))
    .collect();
  let values: Vec<_> = (0..series.count)
    .map(|i| value(import, series, i as u16))
    .collect();
  let total: f64 = values.iter().flatten().map(|v| v.abs()).sum();
  let mut whole = None;
  let mut data_label_styles = Vec::new();
  let default_label = series.labels.get(&u16::MAX);
  let mut data_labels = Vec::new();
  let palette = source.layout.is_none();
  for index in 0..series.count {
    let point = index as u16;
    let style = series.points.get(&point).unwrap_or(&series.style);
    let slot = if source.vary_colors { index } else { 0 };
    let slots = if source.vary_colors { series.count } else { 1 };
    let color = style
      .area
      .filter(|_| !style.automatic_fill)
      .map(|area| rgb(area.foreground_rgb))
      .or_else(|| {
        if palette {
          import.styles.binary_series_fill(slot)
        } else {
          classic_color(slot, slots)
        }
      })
      .unwrap_or(BLACK);
    point_colors.push(color);
    let line = style
      .line
      .or(series.style.line)
      .filter(|l| !l.flags.contains(olecfsdk::xls::ChartLineFlags::AUTO));
    let outline = if line.is_some() || palette {
      super::cartesian::outline(line, 1.)
    } else {
      None
    };
    point_styles.push(shape_style(
      import,
      &resources,
      style
        .drawing_fill
        .as_ref()
        .or(series.style.drawing_fill.as_ref()),
      style.outline.as_deref().or(series.style.outline.as_deref()),
      solid_chart_shape_style(Some(color), outline),
    ));
    let effect = style.effects.as_ref().or(series.style.effects.as_ref());
    point_image_effects.push(effect.map(|effect| match effect {
      a::ShapePropertiesChoice3::EffectList(list) => fx::from_effect_list(list, None, &resolver),
      a::ShapePropertiesChoice3::EffectDag(dag) => fx::from_effect_dag(dag, None, &resolver),
    }));
    point_explosion_percent.push(
      series
        .points
        .get(&point)
        .and_then(|s| s.explosion)
        .map(f64::from),
    );
    let Some(number) = values[index] else {
      continue;
    };
    let Some(fields) = style.label_fields.or(series.style.label_fields) else {
      continue;
    };
    let point_label = series.labels.get(&point);
    let label = point_label.or(default_label);
    let separator = point_label
      .and_then(|l| l.separator.as_deref())
      .or_else(|| default_label.and_then(|l| l.separator.as_deref()))
      .unwrap_or(if fields == Fields::CATEGORY_NAME | Fields::PERCENT {
        "\n"
      } else {
        ", "
      });
    let explicit = label
      .and_then(|l| l.number_format)
      .or(series.links[1].number_format);
    let code = linked_number_format(import, series, 1, point, explicit);
    let format = explicit.and(code);
    let mut components = Vec::new();
    let series_name_component_index = fields.contains(Fields::SERIES_NAME).then(|| {
      components.push(data.names[0].to_owned());
      0
    });
    if fields.contains(Fields::CATEGORY_NAME) {
      components.push(categories[index].clone());
    }
    let value_component_index = fields.contains(Fields::VALUE).then(|| {
      components.push(chart::format_chart_number(number, code));
      components.len() - 1
    });
    if fields.contains(Fields::PERCENT) && total > f64::EPSILON && total.is_finite() {
      let percentage = if format.is_some_and(chart::percentage_format_has_fractional_placeholder) {
        chart::format_chart_number(number.abs() / total, format)
      } else {
        let percentages =
          whole.get_or_insert_with(|| chart::worksheet_pie_percentages(&values, total));
        format!("{}%", percentages[index] as i32)
      };
      components.push(percentage);
    }
    if components.is_empty() {
      continue;
    }
    data_label_styles.push(
      label
        .and_then(|l| l.font)
        .map(|font| text_style(import, Some(font))),
    );
    data_labels.push(ClusteredColumnDataLabel {
      point_index: index,
      text: components.join(separator),
      text_components: components,
      value_component_index,
      series_name_component_index,
      value_format_code: code,
      value_format_source_linked: explicit.is_none(),
      separator,
      position: position(style.label_position.or(series.style.label_position)),
      position_explicit: style.label_position.is_some(),
      rich_text_runs: Vec::new(),
      layout: label.and_then(|l| l.layout).and_then(text_layout),
      text_frame_layout: None,
      text_properties: None,
      text_body_properties: None,
      shape_properties: None,
      preset_geometry: None,
      show_custom_leader_lines: false,
      leader_line_shape_properties: None,
      show_legend_key: false,
    });
  }
  if point_colors.is_empty() {
    return;
  }
  let mut model = PieChartModel {
    kind,
    view_3d: view,
    rounded_corners: false,
    title: (!data.title.is_empty()).then(|| {
      if source.title.text.is_empty() {
        ChartTitleText::Automatic
      } else {
        ChartTitleText::Explicit(source.title.text.clone())
      }
    }),
    title_overlay: false,
    title_layout: source.title.layout.and_then(text_layout),
    title_text_body_properties: None,
    title_rotation_deg: 0.,
    series_formatting_index: 0,
    maximum_series_formatting_index: 0,
    series_name: data.names[0].into(),
    has_nonempty_explicit_series_name: !data.names[0].is_empty(),
    categories,
    values,
    series_shape_properties: None,
    data_points: &[],
    series_solid_fill: None,
    data_point_fills: Vec::new(),
    first_slice_angle_deg: f64::from(pie.starting_angle),
    hole_size_percent: f64::from(pie.doughnut_hole_percent),
    series_explosion_percent: f64::from(series.style.explosion.unwrap_or(0)),
    point_explosion_percent,
    secondary_indices: Vec::new(),
    secondary_size_percent: 0.,
    secondary_gap_percent: 0.,
    split_series_lines: None,
    split_aggregate_value: None,
    vary_colors: source.vary_colors,
    legend_position: source.legend.map(|_| ChartLegendPosition::Right),
    legend_overlay: false,
    legend_vertical_anchor: None,
    legend_text_body_properties: None,
    visible_legend_indices: (0..series.count).collect(),
    legend_layout: source.legend_layout.and_then(text_layout),
    plot_layout: source.layout.and_then(super::classic::plot_layout),
    series_data_labels_deleted: false,
    data_label_layout_present: !data_labels.is_empty(),
    data_label_default_position: Some(position(series.style.label_position)),
    data_labels,
    deleted_point_label_count: 0,
    data_label_text_properties: None,
    show_leader_lines: pie.flags.contains(ChartPieFlags::SHOW_LEADER_LINES),
    leader_line_shape_properties: None,
  };

  let mut legend = text_style(import, source.legend_font.or(source.default_font));
  legend.font_size_pt = (legend.font_size_pt * 0.92 * 20.).round() / 20.;
  let mut style = RadialChartStyle {
    layout_profile: ChartLayoutProfile::Excel,
    excel_radial_layout: Some(if matches!(host, ChartHost::Sheet) {
      RadialLayoutHost::Chartsheet
    } else {
      RadialLayoutHost::Worksheet
    }),
    presentation_surface_page: None,
    fixed_output_raster_dpi: dpi,
    worksheet_pattern_offset: None,
    worksheet_print: match host {
      ChartHost::Embedded { print, .. } if view.is_some() => Some(print),
      _ => None,
    },
    title: text_style(import, source.title.font.or(source.default_font)),
    legend,
    data_label: data.axis_style.clone(),
    data_label_styles,
    data_label_rich_text_styles: Vec::new(),
    point_colors,
    point_styles,
    point_image_effects,
    point_3d_styles: vec![Default::default(); series.count],
    word_legend_key_strokes: Vec::new(),
    pie_3d_shadow_support: false,
    split_connector: None,
    data_label_fill_colors: Vec::new(),
    data_label_shape_styles: Vec::new(),
    data_label_image_effects: Vec::new(),
    leader_line_style: solid_chart_shape_style(
      None,
      Some((BLACK, if view.is_some() { 0.5 } else { 0.75 })),
    ),
    legend_frame_style: Default::default(),
    chart_area_style: chart_area_style(import, &resources, source),
    plot_area_style: Default::default(),
  };
  if let Some(layout) =
    screen_size.and_then(|size| inner_pie_layout(&model, &style, source, size, paint.metrics))
  {
    model.plot_layout = Some(layout);
  }
  let mut legend_frame = super::classic::legend_frame(
    source,
    frame,
    screen_size,
    if model.title.is_some() {
      style.title.font_size_pt
    } else {
      0.
    },
    0.,
    data.axis_style.font_size_pt,
    None,
  );
  let mut embedded_title = None;
  if let Some((bounds, title, legend)) = screen_size.and_then(|screen| {
    worksheet_pie_layout(
      paint,
      import,
      data,
      &mut model,
      print.chart_rect(rect),
      screen,
    )
  }) {
    legend_frame = Some(bounds);
    embedded_title = title;
    style.legend = legend;
    style.legend_frame_style =
      solid_chart_shape_style(Some(rgb(0xffffff)), Some((BLACK, 0.25))).into();
  }
  let decoration = RadialChartDecoration {
    legend_frame,
    ..Default::default()
  };
  let mut items =
    lower_radial_chart_with_overlays(frame, &model, data.title, &style, &[], &decoration);
  if let Some(title) = embedded_title {
    let mut scene = Paint {
      items,
      metrics: paint.metrics,
    };
    title.draw(&mut scene, import, &source.title);
    items = scene.items;
  }
  paint.items.extend(print.compose(items, None));
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn pie_wall_and_top_round_separately_on_the_worksheet_grid() {
    let view = Chart3DView {
      rotate_x_deg: 15.,
      height_percent: 100.,
      ..Default::default()
    };
    // Excel Chart.PlotArea at successive unconstrained screen widths.
    for (width, height) in [(577., 228.), (578., 230.), (583., 231.), (584., 231.)] {
      assert_eq!(projected_height(view, width, f32::round), height);
    }
  }
}
