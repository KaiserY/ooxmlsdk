//! Excel 2007 chart formatting carried by BIFF future records.
use super::super::{XLSX_CLASSIC_CHART_BORDER as AXIS, common_point, common_rect};
use super::{
  ChartData, ExcelImport, PageItem, Paint, Plot, RgbColor, Series, TextStyle, cartesian, common,
  common_rgb, frame_outline, printer, rgb, text_style,
};
use crate::pptx::chart::{
  AutomaticVerticalLegend, ChartFrame, PlotRect, apply_manual_layout, filled_legend_metrics,
  fixed_line_legend_metrics, word_chart_natural_line_height, word_chart_tick_label_width,
};
use crate::render::chart::{
  self, AutomaticChartColorRange, Chart3DView, ChartLayoutMode, ChartManualLayout,
};
use olecfsdk::xls::{Chart3DFlags, CrtLayout12AFlags, CrtLayout12ARecord, CrtLayout12Record};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

pub(super) fn view_3d(source: &super::Chart, view: olecfsdk::xls::Chart3DRecord) -> Chart3DView {
  Chart3DView {
    rotate_x_deg: f32::from(view.elevation),
    rotate_y_deg: f32::from(view.rotation),
    height_percent: source
      .height_percent
      .map_or(f32::from(view.height_percent), |height| height as f32),
    height_percent_is_explicit: !view.flags.contains(Chart3DFlags::AUTO_SCALING),
    depth_percent: f32::from(view.depth_percent),
    depth_percent_is_explicit: true,
    right_angle_axes: false,
    perspective_half_degrees: f32::from(
      source
        .perspective
        .unwrap_or(view.field_of_view)
        .clamp(0, 200),
    ),
  }
}

// MS-XLS CrtLayout12Mode. Auto ignores the stored number, factor
// offsets the default rectangle and edge measures from the chart origin.
fn manual_layout(modes: [u16; 4], bits: [u64; 4]) -> Option<ChartManualLayout> {
  let [x, y, width, height] = std::array::from_fn(|i| {
    let v = f64::from_bits(bits[i]);
    let min = if i < 2 && modes[i] == 1 { -1. } else { 0. };
    (matches!(modes[i], 1 | 2) && (min..=1.).contains(&v)).then_some(v as f32)
  });
  let [x_mode, y_mode, width_mode, height_mode] = modes.map(|m| {
    if m == 2 {
      ChartLayoutMode::Edge
    } else {
      ChartLayoutMode::Factor
    }
  });
  [x, y, width, height]
    .iter()
    .any(Option::is_some)
    .then_some(ChartManualLayout {
      x,
      y,
      width,
      height,
      x_mode,
      y_mode,
      width_mode,
      height_mode,
      ..Default::default()
    })
}

pub(super) fn text_layout(layout: CrtLayout12Record) -> Option<ChartManualLayout> {
  manual_layout(
    [
      layout.x_mode,
      layout.y_mode,
      layout.width_mode,
      layout.height_mode,
    ],
    [
      layout.x_bits,
      layout.y_bits,
      layout.width_bits,
      layout.height_bits,
    ],
  )
}

pub(super) fn plot_layout(l: CrtLayout12ARecord) -> Option<ChartManualLayout> {
  let mut layout = manual_layout(
    [l.x_mode, l.y_mode, l.width_mode, l.height_mode],
    [l.x_bits, l.y_bits, l.width_bits, l.height_bits],
  )?;
  layout.targets_inner_plot = l.flags.contains(CrtLayout12AFlags::LAYOUT_TARGET_INNER);
  Some(layout)
}

// The classic Office 2007 theme is retained by XLS charts even on
// machines using a newer default workbook theme.
pub(super) fn classic_color(index: usize, slots: usize) -> Option<RgbColor> {
  theme_color(index, slots, false)
}

fn theme_color(index: usize, slots: usize, line: bool) -> Option<RgbColor> {
  const ACCENTS: [u32; 6] = [0xbd814f, 0x4d50c0, 0x59bb9b, 0xa26480, 0xc6ac4b, 0x4696f7];
  chart::automatic_chart_series_color(
    2,
    index,
    AutomaticChartColorRange::WorksheetFormattingSlots(slots),
    |scheme| {
      let mapped = chart::scheme_color_token(None, scheme)?;
      let id = super::super::xlsx_chart_theme_color_index(mapped).checked_sub(4)?;
      let color = rgb(*ACCENTS.get(id as usize)?);
      if !line {
        return Some(color);
      }
      // The Office 2007 theme's subtle line reduces HSL lightness before
      // the chart applies the cycle's shade or tint in linear RGB.
      let mut hsl = common::color_math::HslColor::from_srgb8([color.r, color.g, color.b]);
      hsl.lightness *= 0.975;
      let [r, g, b] = hsl.to_srgb8();
      Some(RgbColor { r, g, b })
    },
  )
}

// Automatic Excel plots share the chart area's fixed physical margins and
// the axis font's natural line box, even for a projected column chart.
pub(super) fn plot_bounds(
  frame: ChartFrame,
  widest: f32,
  line: f32,
  title: f32,
  key: f32,
) -> PlotRect {
  let left = 11.0_f32.max(6.5 + widest + line * 0.76);
  let top = 11.0_f32.max(5. + line * 0.5) + title;
  let bottom = 11.0_f32.max(6.5 + line * 1.52);
  PlotRect {
    left: frame.x_pt + left,
    top: frame.y_pt + top,
    width: frame.width_pt - left - 11. - key,
    height: frame.height_pt - top - bottom,
  }
}

pub(super) fn stroke(
  paint: &mut Paint<'_>,
  a: (f32, f32),
  b: (f32, f32),
  color: RgbColor,
  width: f32,
  outline: &a::Outline,
  ends: (bool, bool),
) {
  let mut pen = common::Stroke {
    width: common::Pt(width),
    color: common_rgb(color, 1.),
    ..Default::default()
  };
  common::drawingml_stroke::apply_outline_style(&mut pen, outline);
  if !ends.0 {
    pen.head_end = None
  }
  if !ends.1 {
    pen.tail_end = None
  }
  stroke_path(paint, a, b, pen);
}

fn stroke_path(paint: &mut Paint<'_>, a: (f32, f32), b: (f32, f32), pen: common::Stroke<'static>) {
  paint.items.push(PageItem::Path(common::PathItem {
    bounds: common_rect(
      a.0.min(b.0),
      a.1.min(b.1),
      (a.0 - b.0).abs(),
      (a.1 - b.1).abs(),
    ),
    points: vec![common_point(a.0, a.1), common_point(b.0, b.1)],
    commands: Vec::new(),
    closed: false,
    fill: common::Fill::None,
    stroke: Some(pen),
  }));
}

// BIFF LineFormat precedes the optional DrawingML pen. Preserve the
// explicit hairline and the dash sequence when the newer pen is absent.
pub(super) fn line_pen(
  line: Option<olecfsdk::xls::ChartLineFormatRecord>,
  default: Option<(RgbColor, f32)>,
) -> Option<(RgbColor, f32)> {
  match line {
    Some(l) if l.line_style == 5 => None,
    Some(l) if !l.flags.contains(olecfsdk::xls::ChartLineFlags::AUTO) => {
      cartesian::outline(Some(l), 0.75)
    }
    _ => default,
  }
}

fn grid_line(
  paint: &mut Paint<'_>,
  axis: &super::Axis,
  start: (f32, f32),
  end: (f32, f32),
  color: RgbColor,
  width: f32,
) {
  use common::StrokeDashPreset as Dash;
  let dash = match axis
    .gridlines
    .filter(|_| axis.grid_outline.is_none())
    .map(|l| l.line_style)
  {
    Some(1) => Dash::LargeDash,
    Some(2) => Dash::SystemDash,
    Some(3) => Dash::LargeDashDot,
    Some(4) => Dash::LargeDashDotDot,
    _ => return paint.line(start, end, width, color),
  };
  let pen = common::Stroke {
    width: common::Pt(width),
    color: common_rgb(color, 1.),
    preset_dash: Some(dash),
    ..Default::default()
  };
  stroke_path(paint, start, end, pen);
}

pub(super) fn axis_pen(import: &ExcelImport, axis: &super::Axis) -> Option<(RgbColor, f32)> {
  let default = Some((AXIS, 0.75));
  match axis.outline.as_deref() {
    Some(pen) => stroke_style(import, Some(pen), default),
    None => line_pen(axis.line, default),
  }
}

pub(super) fn grid_pen(import: &ExcelImport, axis: &super::Axis) -> Option<(RgbColor, f32)> {
  let visible = axis.gridlines.is_some_and(|line| line.line_style != 5);
  let default = visible.then_some((AXIS, 0.75));
  match axis.grid_outline.as_deref() {
    Some(pen) => stroke_style(import, Some(pen), default),
    None => line_pen(axis.gridlines, default),
  }
}

pub(super) fn stroke_style(
  import: &ExcelImport,
  outline: Option<&a::Outline>,
  fallback: Option<(RgbColor, f32)>,
) -> Option<(RgbColor, f32)> {
  let Some(pen) = outline else { return fallback };
  let color = match &pen.outline_choice1 {
    Some(a::OutlineChoice::NoFill(_)) => return None,
    Some(a::OutlineChoice::SolidFill(fill)) => {
      super::super::xlsx_chart_text_solid_fill_color(fill, import)
    }
    _ => None,
  }
  .or_else(|| fallback.map(|s| s.0))?;
  let width = pen
    .width
    .map(|w| crate::units::emu_to_points(w.into()))
    .or_else(|| fallback.map(|s| s.1))
    .unwrap_or(0.75);
  Some((color, width))
}

fn marker_shape(
  import: &ExcelImport,
  marker: &mut olecfsdk::xls::ChartMarkerFormatRecord,
  shape: &a::ShapeProperties,
  width: &mut f32,
) {
  use olecfsdk::xls::ChartMarkerFlags as Flags;
  let code = |c: RgbColor| u32::from_le_bytes([c.r, c.g, c.b, 0]);
  match &shape.shape_properties_choice2 {
    Some(a::ShapePropertiesChoice2::NoFill(_)) => marker.flags.insert(Flags::HIDE_INTERIOR),
    Some(a::ShapePropertiesChoice2::SolidFill(fill)) => {
      if let Some(c) = super::super::xlsx_chart_text_solid_fill_color(fill, import) {
        marker.flags.remove(Flags::HIDE_INTERIOR);
        marker.background_rgb = code(c);
      }
    }
    _ => {}
  }
  if let Some(pen) = shape.outline.as_deref() {
    let fallback =
      (!marker.flags.contains(Flags::HIDE_BORDER)).then(|| (rgb(marker.foreground_rgb), *width));
    let stroke = stroke_style(import, Some(pen), fallback);
    marker.flags.set(Flags::HIDE_BORDER, stroke.is_none());
    if let Some((color, weight)) = stroke {
      *width = weight;
      marker.foreground_rgb = code(color);
    }
  }
}

fn trace(
  import: &ExcelImport,
  series: &Series,
  index: usize,
  slots: usize,
) -> cartesian::TraceStyle {
  let mut style = cartesian::TraceStyle::new(import, series, index);
  let slot = series.plot_order.map_or(index, usize::from);
  let color = theme_color(slot, slots, true).unwrap_or(AXIS);
  if series.style.automatic_fill {
    if let Some((c, w)) = style.line.as_mut() {
      *c = color;
      *w = 2.25;
    }
    if let Some(marker) = style.marker.as_mut() {
      let code = |c: RgbColor| u32::from_le_bytes([c.r, c.g, c.b, 0]);
      marker.foreground_rgb = code(color);
      marker.background_rgb = code(classic_color(slot, slots).unwrap_or(color));
    }
  }
  style.line = stroke_style(import, series.style.outline.as_deref(), style.line);
  style.marker_width = 0.75;
  if let (Some(marker), Some(shape)) = (style.marker.as_mut(), series.style.marker_shape.as_deref())
  {
    marker_shape(import, marker, shape, &mut style.marker_width);
  }
  style
}

pub(super) fn legend_frame(
  source: &super::Chart,
  frame: ChartFrame,
  screen_size: Option<[f32; 2]>,
  title: f32,
  label_width: f32,
  em: f32,
  sheet_grid: Option<cartesian::ManualPlot>,
) -> Option<ChartFrame> {
  use cartesian::PIXEL;
  source
    .legend_position
    .filter(|p| p.top_left_mode == 5 && p.bottom_right_mode == 1 && p.x2 > 0 && p.y2 > 0)
    .map(|p| {
      // Pos mode 1 stores points on the screen chart. The vertical
      // extent includes the last screen row. Excel scales both extents
      // with the host anchor before fitting the legend on the print grid.
      let [sx, sy] = screen_size
        .filter(|s| s[0] > 0. && s[1] > 0.)
        .map(|[w, h]| {
          [
            frame.width_pt / (w * super::cartesian::PIXEL),
            frame.height_pt / (h * super::cartesian::PIXEL),
          ]
        })
        .unwrap_or([1., 1.]);
      let width_pt = super::screen(p.x2 as f32) * sx;
      let height_pt = if source.columns.is_some() && source.view.is_none() {
        super::screen(p.y2 as f32)
      } else {
        super::screen(p.y2 as f32) + super::cartesian::PIXEL
      } * sy;
      // A chart sheet already has the inset removed from its printable
      // extent. Embedded charts retain it in their screen coordinates.
      let inset = if screen_size.is_some() {
        cartesian::chart_inset_pixels(source)
      } else {
        0.
      };
      let screen_size = screen_size.or_else(|| {
        source
          .series
          .iter()
          .any(|s| s.scatter)
          .then_some([frame.width_pt / PIXEL, frame.height_pt / PIXEL])
      });
      let grid = sheet_grid.or_else(|| {
        let screen = screen_size.filter(|_| {
          source
            .layout
            .is_some_and(|l| !l.flags.contains(CrtLayout12AFlags::LAYOUT_TARGET_INNER))
            || source.pie.is_none()
        })?;
        cartesian::ManualPlot::from_position(
          source,
          screen,
          (label_width / PIXEL).round(),
          em / PIXEL,
          inset,
        )
      });
      if let Some(grid) = grid
        && let Some([x, y]) = grid.fixed_legend_origin(
          source,
          [width_pt / (PIXEL * sx), height_pt / (PIXEL * sy)],
          (title / PIXEL).round(),
          inset,
        )
      {
        return ChartFrame {
          x_pt: frame.x_pt + x * PIXEL * sx,
          y_pt: frame.y_pt + y * PIXEL * sy,
          width_pt,
          height_pt,
        };
      }
      let at = |origin: f32, length: f32, offset: i32, extent: f32| {
        origin
          + (length * offset as f32 / 4000.)
            .min(length - extent - 8.)
            .max(0.)
      };
      ChartFrame {
        x_pt: at(frame.x_pt, frame.width_pt, p.x1, width_pt),
        y_pt: at(frame.y_pt, frame.height_pt, p.y1, height_pt),
        width_pt,
        height_pt,
      }
    })
}

pub(super) fn worksheet_legend_frame(
  import: &ExcelImport,
  data: &ChartData<'_>,
  frame: ChartFrame,
  screen: Option<[f32; 2]>,
  widest: f32,
  sheet_grid: Option<cartesian::ManualPlot>,
) -> Option<ChartFrame> {
  let chart = data.chart;
  let title_size = if data.title.is_empty() {
    0.
  } else {
    text_style(import, chart.title.font.or(chart.default_font)).font_size_pt
  };
  legend_frame(
    chart,
    frame,
    screen,
    title_size,
    widest,
    data.axis_style.font_size_pt,
    sheet_grid,
  )
}

pub(super) struct Legend {
  layout: AutomaticVerticalLegend,
  line_row: bool,
  style: TextStyle,
  labels: Vec<String>,
  manual: Option<ChartManualLayout>,
}

impl Legend {
  pub(super) fn measure(
    paint: &mut Paint<'_>,
    import: &ExcelImport,
    data: &ChartData<'_>,
    labels: Vec<String>,
    lines: bool,
  ) -> Option<Self> {
    let chart = data.chart;
    chart.legend?;
    let mut style = text_style(import, chart.legend_font.or(chart.default_font));
    if chart.columns.is_some() {
      style.ligatures = Some(common::OpenTypeLigatures::default());
    }
    style.font_size_pt = (style.font_size_pt * 0.92 * 20.).round() / 20.;
    let captions = labels.iter().map(String::as_str);
    let layout = if lines {
      fixed_line_legend_metrics(captions, &style, 1., false, paint.metrics)
    } else {
      filled_legend_metrics(captions, &style, 1., paint.metrics)
    };
    let manual = chart.legend_layout.and_then(text_layout);
    Some(Self {
      layout,
      line_row: lines
        && chart.legend.is_some_and(|legend| {
          !legend
            .flags
            .contains(olecfsdk::xls::ChartLegendFlags::VERTICAL)
        }),
      style,
      labels,
      manual,
    })
  }
  // A dragged row keeps its screen dimensions from Pos when present. WLegend
  // distributes spare space around the captions, retaining trailing blanks.
  fn manual_row(
    &self,
    paint: &mut Paint<'_>,
    frame: ChartFrame,
    fixed: Option<ChartFrame>,
    mut draw_key: impl FnMut(&mut Paint<'_>, usize, f32, f32, f32),
  ) -> bool {
    use crate::pptx::chart::{
      excel_chart, manual_legend_row_geometry, word_chart_metric_emu as emu,
      word_chart_symbol_line_height,
    };
    use crate::units::emu_to_points as points;
    let Some(layout) = self
      .manual
      .filter(|m| m.width.is_some() && m.height.is_some())
    else {
      return false;
    };
    let bounds = if let Some(rect) = fixed {
      PlotRect {
        left: rect.x_pt + crate::units::POINTS_PER_CSS_PIXEL,
        top: rect.y_pt,
        width: rect.width_pt,
        height: rect.height_pt,
      }
    } else {
      apply_manual_layout(
        frame,
        PlotRect {
          left: frame.x_pt,
          top: frame.y_pt,
          width: frame.width_pt,
          height: frame.height_pt,
        },
        layout,
      )
    };
    let vertical = paint.metrics.vertical_metrics_for_text("Mg", &self.style);
    let widths = self
      .labels
      .iter()
      .map(|label| {
        emu(word_chart_tick_label_width(
          label,
          &self.style,
          paint.metrics,
        ))
      })
      .collect::<Vec<_>>();
    let Some(row) = manual_legend_row_geometry(
      emu(bounds.width),
      emu(bounds.height),
      emu(word_chart_symbol_line_height(vertical)),
      &widths,
      None,
    ) else {
      return false;
    };
    let key = points((row.key_metric + 1) / 2);
    let gap = excel_chart::filled_legend_key_gap(key, 1.);
    let mut style = self.style.clone();
    style.font_size_pt = printer(style.font_size_pt);
    for (i, (x, y)) in row.positions.into_iter().enumerate() {
      let left = bounds.left + points(x) + points(row.key_metric / 4);
      let mid = bounds.top + points(y) + points(row.key_metric) * 0.55;
      draw_key(paint, i, left, mid, key);
      paint.text(
        left + key + gap,
        mid + printer(points(row.key_metric) * 0.82) - points(row.key_metric) * 0.55,
        0.,
        self.labels[i].trim_end(),
        &style,
      );
    }
    true
  }

  pub(super) fn reserve(&self) -> f32 {
    if self.manual.is_some() {
      0.
    } else {
      self.layout.frame_width + 6.
    }
  }
  fn position(&self, frame: ChartFrame, title: f32, fixed: Option<ChartFrame>) -> (f32, f32, f32) {
    let key = &self.layout;
    let h = key.row_height * self.labels.len() as f32;
    let automatic = PlotRect {
      left: frame.x_pt + frame.width_pt - 6. - key.frame_width,
      top: frame.y_pt + (frame.height_pt + title - h) * 0.5,
      width: key.frame_width,
      height: h,
    };
    let bounds = self.manual.map_or(automatic, |layout| {
      apply_manual_layout(frame, automatic, layout)
    });
    if let Some(b) = fixed {
      let row = b.height_pt / self.labels.len() as f32;
      // WLegend gives a single caption the two half-clearances on
      // both sides of the key. In a column the keys share the inset.
      let gap = crate::units::POINTS_PER_CSS_PIXEL;
      let x = b.x_pt
        + (b.width_pt - key.frame_width) * 0.5
        + key.key_left
        + gap * if self.labels.len() == 1 { 3. } else { 1. };
      let y = b.y_pt + b.height_pt * 0.5;
      return (x, y, row);
    }
    let mid = bounds.top + bounds.height * 0.5;
    (
      bounds.left + (bounds.width - key.frame_width) * 0.5 + key.key_left,
      mid,
      key.row_height,
    )
  }
  pub(super) fn draw(
    &self,
    paint: &mut Paint<'_>,
    frame: ChartFrame,
    title: f32,
    fixed: Option<ChartFrame>,
    mut draw_key: impl FnMut(&mut Paint<'_>, usize, f32, f32, f32),
  ) {
    let (x, y, row) = self.position(frame, title, fixed);
    let width = self.layout.key_width;
    let mut style = self.style.clone();
    style.font_size_pt = printer(style.font_size_pt);
    let metrics = paint.metrics.vertical_metrics_for_text("Mg", &self.style);
    let dy =
      metrics.directwrite_baseline_offset_pt - word_chart_natural_line_height(metrics) * 0.55;
    if self.line_row
      && let Some(rect) = fixed
    {
      // A dragged horizontal key retains the plot reservation of the
      // original side key. Lay out the samples within its saved Pos.
      let widths = self
        .labels
        .iter()
        .map(|name| {
          word_chart_tick_label_width(name, &self.style, paint.metrics)
            + self.layout.caption_padding
        })
        .collect::<Vec<_>>();
      let used = widths.iter().sum::<f32>();
      if used <= rect.width_pt {
        let mut left =
          rect.x_pt + (rect.width_pt - used) * 0.5 + self.layout.key_left + self.layout.key_gap;
        for (index, (label, advance)) in self.labels.iter().zip(widths).enumerate() {
          draw_key(paint, index, left, y, width);
          paint.text(
            left + width + self.layout.key_gap,
            y + dy,
            0.,
            label,
            &style,
          );
          left += advance;
        }
        return;
      }
    }
    for (index, name) in self.labels.iter().enumerate() {
      let mid = y + (index as f32 + 0.5 - self.labels.len() as f32 * 0.5) * row;
      draw_key(paint, index, x, mid, width);
      paint.text(x + width + self.layout.key_gap, mid + dy, 0., name, &style);
    }
  }
}

pub(super) fn title(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  frame: ChartFrame,
) -> f32 {
  let title = data.title;
  if title.is_empty() {
    return 0.;
  }
  let caption = &data.chart.title;
  let mut default = text_style(import, caption.font.or(data.chart.default_font));
  if data.localized_title {
    // Excel inserts the localized label without an authored text run.
    // Use FontX and its normal print glyph links for the generated text.
    default.east_asia_font_family = None;
    return crate::pptx::chart::excel_chart::lower_automatic_title(
      &mut paint.items,
      frame,
      title,
      &default,
      paint.metrics,
    );
  }
  let runs = if caption.formats.is_empty() {
    Vec::new()
  } else {
    paint.caption_runs(import, caption, 1.)
  };
  let style = runs
    .iter()
    .max_by(|a, b| a.1.font_size_pt.total_cmp(&b.1.font_size_pt))
    .map_or(&default, |r| &r.1);
  let metrics = paint.metrics.vertical_metrics_for_text(title, style);
  let height = word_chart_natural_line_height(metrics) + 3.;
  let width = if runs.is_empty() {
    word_chart_tick_label_width(title, style, paint.metrics)
  } else {
    runs.iter().map(|r| r.2).sum()
  } + 6.;
  let bounds = crate::pptx::chart::apply_manual_text_layout(
    frame,
    PlotRect {
      left: frame.x_pt + (frame.width_pt - width) * 0.5,
      top: frame.y_pt + 6.,
      width,
      height,
    },
    caption.layout.and_then(text_layout).unwrap_or_default(),
  );
  let baseline = bounds.top + 1.5 + metrics.directwrite_baseline_offset_pt;
  if runs.is_empty() {
    paint.text(bounds.left + 3., baseline, 0., title, style);
  } else {
    paint.paint_caption_runs(runs, bounds.left + 3., baseline);
  }
  height + 6.
}

// Excel first resolves an inner rectangle unchanged. Where the endpoint
// captions cross the frame the fitted category slots also include their
// share of the value-axis band. Measure the last half slot before moving
// the plot; the printed labels still use the final, translated centers.
fn fit_category_plot(
  frame: ChartFrame,
  bounds: PlotRect,
  count: usize,
  left_band: f32,
  last_band: f32,
) -> PlotRect {
  let half_slot = 0.5 / count.max(1) as f32;
  let x = bounds.left.max(frame.x_pt + left_band);
  let right_band = (last_band - bounds.width * half_slot).max(0.);
  let expanded = bounds.width + (left_band + right_band) * half_slot;
  let left = frame.x_pt + left_band;
  let right = frame.x_pt + frame.width_pt - right_band;
  let width = if x + (bounds.width + expanded) * 0.5 > right {
    expanded
  } else {
    bounds.width
  }
  .min(right - left);
  PlotRect {
    left: x.min(right - width),
    width,
    ..bounds
  }
}

pub(super) enum LabelAnchor {
  Marker((f32, f32)),
  Bar(cartesian::Bar),
}

pub(super) fn value_label(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  frame: ChartFrame,
  series: &Series,
  point: u16,
  anchor: LabelAnchor,
  value: f64,
) {
  use crate::pptx::chart::{apply_manual_text_layout, point_data_label_origin};
  use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart::DataLabelPositionValues as Position;
  let caption = series
    .labels
    .get(&point)
    .or_else(|| series.labels.get(&u16::MAX));
  let style = text_style(import, caption.and_then(|c| c.font));
  let code = super::linked_number_format(
    import,
    series,
    1,
    point,
    caption.and_then(|c| c.number_format),
  );
  let text = match anchor {
    LabelAnchor::Bar(_) => chart::format_chart_number(value, code),
    LabelAnchor::Marker(_) => chart::format_chart_axis_number(value, code),
  };
  let metrics = paint.metrics.vertical_metrics_for_text(&text, &style);
  let width = word_chart_tick_label_width(&text, &style, paint.metrics) + 6.;
  let height = word_chart_natural_line_height(metrics) + 3.;
  let point_format = series.points.get(&point);
  let marker = point_format
    .and_then(|p| p.marker)
    .or(series.style.marker)
    .filter(|m| m.marker_type != 0)
    .map_or(5., |m| (m.marker_size_twips as f32 / 20.).clamp(2., 72.));
  // MS-XLS Text.dlp. Line and scatter default to the right of the point.
  let dlp = point_format
    .and_then(|p| p.label_position)
    .or(series.style.label_position);
  let (position, point, gap) = match anchor {
    LabelAnchor::Marker(at) => {
      let position = match dlp {
        Some(3) => Position::Center,
        Some(5) => Position::Top,
        Some(6) => Position::Bottom,
        Some(7) => Position::Left,
        _ => Position::Right,
      };
      (position, at, marker * 0.5 + 3.)
    }
    LabelAnchor::Bar(bar) => {
      use olecfsdk::xls::ChartBarFlags;
      let flags = series.columns.map_or(ChartBarFlags::empty(), |b| b.flags);
      let horizontal = flags.contains(ChartBarFlags::HORIZONTAL);
      // MS-XLS Text.dlp 0xA offsets the group's automatic origin. Stacks
      // center on the segment, clustered bars default to outside the end.
      let centered = match dlp {
        Some(1 | 2 | 4) => false,
        Some(3) => true,
        _ => flags.contains(ChartBarFlags::STACKED),
      };
      let end = if centered {
        (bar.start + bar.end) * 0.5
      } else if dlp == Some(4) {
        bar.start
      } else {
        bar.end
      };
      let positive = (bar.end > bar.start) ^ (dlp == Some(2));
      let position = match (centered, horizontal, positive) {
        (true, ..) => Position::Center,
        (_, true, true) => Position::Right,
        (_, true, false) => Position::Left,
        (_, false, true) => Position::Bottom,
        (_, false, false) => Position::Top,
      };
      (
        position,
        if horizontal {
          (end, bar.center)
        } else {
          (bar.center, end)
        },
        3.,
      )
    }
  };
  let (left, top) = point_data_label_origin(position, point, (width, height), gap);
  let bounds = apply_manual_text_layout(
    frame,
    PlotRect {
      left,
      top,
      width,
      height,
    },
    caption
      .and_then(|c| c.layout)
      .and_then(text_layout)
      .unwrap_or_default(),
  );
  let mut style = style;
  if matches!(anchor, LabelAnchor::Bar(_)) {
    style.font_size_pt = printer(style.font_size_pt);
  }
  paint.text(
    bounds.left + 3.,
    bounds.top + printer(1.5) + printer(metrics.directwrite_baseline_offset_pt),
    0.,
    &text,
    &style,
  );
}

fn square(paint: &mut Paint<'_>, x: f32, y: f32, size: f32, color: RgbColor) {
  cartesian::rectangle(paint, [x, y - size / 2., size, size], Some(color), None);
}

fn screen_category_width(
  paint: &mut Paint<'_>,
  data: &ChartData<'_>,
  screen_size: Option<[f32; 2]>,
  horizontal: &TextStyle,
) -> f32 {
  let chart = data.chart;
  // The old chart engine wraps category captions in the axis band.
  // Only the widest remaining line participates in the legend map.
  let limit = screen_size
    .zip(chart.plot)
    .map_or(f32::INFINITY, |([width, _], pos)| {
      (width - 2. * cartesian::chart_inset_pixels(chart)) * pos.x2 as f32 / 4000. * 0.25
    });
  let mut design = horizontal.clone();
  design.font_size_pt = (design.font_size_pt / cartesian::PIXEL).round() * cartesian::PIXEL;
  data
    .categories
    .iter()
    .map(|s| {
      let w = cartesian::legend_advance_px(paint, s, &design);
      if w <= limit {
        w
      } else {
        s.split_whitespace()
          .map(|word| cartesian::legend_advance_px(paint, word, &design))
          .fold(0., f32::max)
      }
    })
    .fold(0., f32::max)
    * cartesian::PIXEL
}

fn horizontal_axes(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  plot: Plot,
  ticks: Vec<(f64, String)>,
  style: &TextStyle,
  horizontal: &TextStyle,
) {
  let Some(scale) = data.scales[0] else { return };
  let chart = data.chart;
  let axis = &chart.axes[0];
  let right = plot.left + plot.width;
  let x_pen = axis_pen(import, &chart.horizontal);
  let y_pen = axis_pen(import, axis);
  let major_y = grid_pen(import, axis);
  let vertical = paint
    .metrics
    .vertical_metrics_for_text("0", &data.axis_style);
  let tick = crate::pptx::chart::excel_chart::manual_major_tick_length(vertical);
  let line = word_chart_natural_line_height(vertical);
  let h_vertical = paint.metrics.vertical_metrics_for_text("0", horizontal);
  let h_line = word_chart_natural_line_height(h_vertical);

  let tick_label_gap = crate::pptx::chart::excel_chart::manual_value_label_gap(h_vertical);

  if let Some((color, width)) = x_pen {
    paint.line(
      (plot.left, plot.top),
      (plot.left, plot.bottom),
      width,
      color,
    );
  }
  if let Some((color, width)) = y_pen {
    paint.line((plot.left, plot.bottom), (right, plot.bottom), width, color);
  }
  if chart.horizontal.labels_visible() {
    let offset = h_vertical.directwrite_baseline_offset_pt - h_line * 0.55;
    let mut label_style = horizontal.clone();
    label_style.font_size_pt = printer(horizontal.font_size_pt);
    label_style.kerning_minimum_size_pt = Some(f32::INFINITY);
    for (i, label) in data.categories.iter().enumerate() {
      let y = plot.bar_y((i as f32 + 0.5) / data.categories.len() as f32, chart);
      let width = word_chart_tick_label_width(label, horizontal, paint.metrics);
      paint.text(
        plot.left - tick_label_gap - width,
        y + offset,
        0.,
        label,
        &label_style,
      );
    }
  }
  for (v, label) in ticks {
    let x = plot.value_x(v, scale);
    if let Some((color, w)) = major_y {
      grid_line(paint, axis, (x, plot.top), (x, plot.bottom), color, w);
    }
    if axis.labels_visible() {
      paint.text(x, plot.bottom + line + tick + 0.5, 0.5, &label, style);
    }
  }
}

fn axis_title(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  frame: ChartFrame,
  axis: &super::Axis,
  side: bool,
) -> Option<crate::pptx::chart::excel_chart::AxisTitleBox> {
  use crate::pptx::chart::excel_chart::AxisTitleBox;
  let caption = &axis.title;
  if caption.text.is_empty() {
    return None;
  }
  let mut style = text_style(import, caption.font.or(axis.font));
  style.rotation_deg =
    crate::xlsx::text::cell_text_rotation_degrees(u32::from(caption.rotation)).unwrap_or_default();
  let maximum = if side {
    AxisTitleBox::side_maximum_size(frame, style.rotation_deg)
  } else {
    (frame.width_pt * 0.8, frame.height_pt * 0.2)
  };
  Some(AxisTitleBox::from_text(
    &caption.text,
    None,
    &style,
    maximum,
    1.,
    false,
    paint.metrics,
  ))
}

// An AxisParent keeps its own scale, labels and crossing. The visible
// labels and the grid may belong to different parents in a combination.
struct ValueAxis<'a> {
  axis: &'a super::Axis,
  secondary: bool,
  scale: super::LinearAxisScale,
  crossing: f32,
  ticks: Vec<(f64, String)>,
  style: TextStyle,
}

impl<'a> ValueAxis<'a> {
  fn new(data: &ChartData<'a>, import: &ExcelImport, group: usize) -> Option<Self> {
    let axis = &data.chart.axes[group];
    let scale = data.scales[group]?;
    let (crossing, style, format) = if group == 0 {
      let crossing = if let Some(scatter) = &data.scatter {
        scatter.crossing(&data.chart.horizontal)
      } else if data.chart.category_range.is_some_and(|range| {
        range
          .flags
          .contains(olecfsdk::xls::ChartLabelRangeFlags::MAXIMUM_CROSS)
      }) {
        1.
      } else {
        0.
      };
      (crossing, data.axis_style.clone(), data.value_format(import))
    } else {
      let horizontal = data.chart.secondary_horizontal.as_ref()?;
      let crossing = data.secondary_scatter.as_ref()?.axis.crossing(horizontal);
      let series = data.chart.series.iter().find(|s| s.axis == group)?;
      (
        crossing,
        text_style(import, axis.font.or(data.chart.default_font)),
        super::axis_number_format(import, axis, series),
      )
    };
    let ticks = chart::axis_tick_values(scale)
      .into_iter()
      .map(|v| (v, chart::format_chart_axis_number(v, format)))
      .collect();
    Some(Self {
      axis,
      secondary: group == 1,
      scale,
      crossing,
      ticks,
      style,
    })
  }

  fn widest(&self, paint: &mut Paint<'_>) -> f32 {
    self
      .ticks
      .iter()
      .map(|(_, label)| word_chart_tick_label_width(label, &self.style, paint.metrics))
      .fold(0., f32::max)
  }

  fn x(&self, plot: Plot) -> f32 {
    plot.left + plot.width * self.crossing
  }

  fn draw_ticks(&self, paint: &mut Paint<'_>, import: &ExcelImport, plot: Plot, snap: bool) {
    let axis = self.axis;
    let cross = self.x(plot);
    let right = plot.left + plot.width;
    let zero = plot.y(0., self.scale);
    let metrics = paint.metrics.vertical_metrics_for_text("0", &self.style);
    let line = word_chart_natural_line_height(metrics);
    let offset = if self.secondary {
      metrics.directwrite_baseline_offset_pt - line * 0.55
    } else {
      metrics.baseline_offset_pt - line * 0.5
    };
    let tick = crate::pptx::chart::excel_chart::manual_major_tick_length(metrics);
    let gap = crate::pptx::chart::excel_chart::manual_value_label_gap(metrics);
    let angle = axis.label_rotation().unwrap_or_default();
    let y_pen = axis_pen(import, axis);
    let major_y = grid_pen(import, axis);
    let mut style = self.style.clone();
    style.font_size_pt = printer(style.font_size_pt);
    let direction = if self.crossing >= 1. { 1. } else { -1. };
    for (value, label) in &self.ticks {
      let center = plot.y(*value, self.scale);
      let at = plot.tick_y(center, snap);
      if at != zero
        && let Some((color, width)) = major_y
      {
        grid_line(paint, axis, (plot.left, at), (right, at), color, width);
      }
      if axis.ticks.is_none_or(|t| t.major_tick_type != 0)
        && let Some((color, pen)) = y_pen
      {
        paint.line((cross + direction * tick, at), (cross, at), pen, color);
      }
      if axis.labels_visible() {
        if angle == 0. {
          paint.text(
            cross + direction * gap,
            center + offset,
            if direction > 0. { 0. } else { 1. },
            label,
            &style,
          );
        } else {
          let (sin, cos) = angle.to_radians().sin_cos();
          let width = paint.metrics.measure_text(label, &style);
          let cx = cross + direction * (gap + (width * cos.abs() + line * sin.abs()) * 0.5);
          cartesian::rotated(
            paint,
            (cx - offset * sin, center + offset * cos),
            angle,
            0.5,
            label,
            &style,
          );
        }
      }
    }
  }

  fn draw_line(&self, paint: &mut Paint<'_>, import: &ExcelImport, plot: Plot) {
    if let Some((color, width)) = axis_pen(import, self.axis) {
      let cross = self.x(plot);
      paint.line((cross, plot.top), (cross, plot.bottom), width, color);
    }
  }
}

pub(super) fn draw(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  frame: ChartFrame,
  screen_size: Option<[f32; 2]>,
) {
  let chart = data.chart;
  let count = data.categories.len();
  if count == 0 {
    return;
  }
  let axis = &chart.axes[0];
  let axis_style = &data.axis_style;
  let Some(primary) = ValueAxis::new(data, import, 0) else {
    return;
  };
  let scale = primary.scale;
  let secondary = ValueAxis::new(data, import, 1);
  let visible = secondary
    .as_ref()
    .filter(|s| !axis.labels_visible() && s.axis.labels_visible())
    .unwrap_or(&primary);
  let widest = visible.widest(paint);
  let vertical = paint.metrics.vertical_metrics_for_text("0", &visible.style);
  let line = word_chart_natural_line_height(vertical);
  let mut horizontal = chart
    .horizontal
    .font
    .map_or_else(|| axis_style.clone(), |id| text_style(import, Some(id)));
  let h_vertical = paint.metrics.vertical_metrics_for_text("0", &horizontal);
  let h_line = word_chart_natural_line_height(h_vertical);
  let h_tick = crate::pptx::chart::excel_chart::manual_major_tick_length(h_vertical);
  let x_pen = axis_pen(import, &chart.horizontal);
  let major_x = grid_pen(import, &chart.horizontal);
  let slot_count = chart.series.len();
  let traces = chart
    .series
    .iter()
    .enumerate()
    .map(|(i, s)| trace(import, s, i, slot_count))
    .collect::<Vec<_>>();
  let columns = chart.columns.is_some();
  let horizontal_bars = chart.horizontal_bars();
  let mut labels = data.series_labels(import);
  let mut order = (0..slot_count).collect::<Vec<_>>();
  let mixed = columns && chart.series.iter().any(|s| s.columns.is_none());
  if mixed
    && chart
      .legend
      .is_some_and(|l| l.flags.contains(olecfsdk::xls::ChartLegendFlags::VERTICAL))
  {
    // Reverse each stacked group within the key. Later XY entries
    // retain their drawing order and their original color slots.
    for block in order.chunk_by_mut(|a, b| chart.series[*a].group == chart.series[*b].group) {
      if data.stacks.contains_key(&block[0]) {
        labels[block[0]..=block[block.len() - 1]].reverse();
        block.reverse();
      }
    }
  }
  let legend = Legend::measure(
    paint,
    import,
    data,
    labels,
    mixed || !columns && traces.iter().any(|t| t.line.is_some()),
  );
  cartesian::rectangle(
    paint,
    [frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt],
    cartesian::fill(chart.frame_fill, Some(rgb(0xffffff))),
    if screen_size.is_none() && chart.frame.is_none() {
      None
    } else {
      stroke_style(
        import,
        chart.frame_outline.as_deref(),
        if columns && !mixed {
          line_pen(chart.frame, frame_outline(chart))
        } else {
          frame_outline(chart)
        },
      )
    },
  );
  let title = title(paint, import, data, frame);
  // CrtLayout12.autolayouttype retains the original side reservation
  // even if a floating row of keys was moved above the chart.
  let key = legend.as_ref().map_or(0., |key| {
    if columns
      && chart
        .legend_layout
        .is_some_and(|layout| (layout.layout_flags >> 1) & 15 == 3)
    {
      key.layout.frame_width + 6.
    } else {
      key.reserve()
    }
  });
  let mut bounds = if horizontal_bars {
    let width = if chart.horizontal.labels_visible() {
      data
        .categories
        .iter()
        .map(|label| word_chart_tick_label_width(label, &horizontal, paint.metrics))
        .fold(0., f32::max)
    } else {
      0.
    };
    let left = if width > 0. {
      6.5 + width + crate::pptx::chart::excel_chart::manual_value_label_gap(h_vertical)
    } else {
      11.
    };
    let bottom = if axis.labels_visible() {
      6.5 + line * 1.52
    } else {
      11.
    };
    PlotRect {
      left: frame.x_pt + left,
      top: frame.y_pt + title + 11.,
      width: frame.width_pt - left - 11. - key,
      height: frame.height_pt - title - 11. - bottom,
    }
  } else if columns && !visible.axis.labels_visible() {
    let mut bounds = plot_bounds(frame, 0., line, title, key);
    bounds.left = frame.x_pt + 11.;
    bounds.width = frame.width_pt - 22. - key;
    bounds.height += bounds.top - frame.y_pt - title - 11.;
    bounds.top = frame.y_pt + title + 11.;
    bounds
  } else {
    plot_bounds(frame, widest, line, title, key)
  };
  if !horizontal_bars && visible.axis.labels_visible() && visible.crossing >= 1. {
    bounds.left = frame.x_pt + 11.;
  }
  if data.scatter.is_some()
    && let Some(label) = data.categories.last()
  {
    bounds.width -= word_chart_tick_label_width(label, axis_style, paint.metrics) * 0.5;
  }
  let (side, bottom) = if horizontal_bars {
    (&chart.horizontal, axis)
  } else {
    (axis, &chart.horizontal)
  };
  let side_title = axis_title(paint, import, frame, side, true);
  let bottom_title = axis_title(paint, import, frame, bottom, false);
  if let Some(title) = &side_title {
    let band = title.rotated_box.width + 6.;
    bounds.left += band;
    bounds.width -= band;
  }
  if let Some(title) = &bottom_title {
    bounds.height -= title.bottom_band(1.);
  }
  if let Some(layout) = chart
    .layout
    .and_then(plot_layout)
    .filter(|layout| layout.targets_inner_plot)
  {
    bounds = apply_manual_layout(frame, bounds, layout);
    if !columns
      && data.scatter.is_none()
      && chart.between_categories()
      && axis.labels_visible()
      && chart.horizontal.labels_visible()
    {
      let last =
        word_chart_tick_label_width(&data.categories[count - 1], axis_style, paint.metrics);
      let left = 1.5 + widest + crate::pptx::chart::excel_chart::manual_value_label_gap(vertical);
      let last_band = (last + crate::pptx::chart::word_chart_symbol_line_height(vertical)) * 0.5;
      bounds = fit_category_plot(frame, bounds, count, left, last_band);
    }
  }
  let sheet_grid = if screen_size.is_none()
    && data.scatter.is_some()
    && chart
      .layout
      .is_some_and(|l| l.flags.contains(CrtLayout12AFlags::LAYOUT_TARGET_INNER))
  {
    cartesian::ManualPlot::scatter_sheet(
      chart,
      [
        frame.width_pt / cartesian::PIXEL,
        frame.height_pt / cartesian::PIXEL,
      ],
      axis_style.font_size_pt,
      horizontal.font_size_pt,
      widest,
      word_chart_tick_label_width(&data.categories[count - 1], &horizontal, paint.metrics),
    )
  } else {
    None
  };
  if let Some(grid) = &sheet_grid {
    bounds = grid.sheet_bounds(frame);
  }
  if bounds.width <= 0. || bounds.height <= 0. {
    return;
  }
  let plot = Plot {
    left: bounds.left,
    top: bounds.top,
    width: bounds.width,
    bottom: bounds.top + bounds.height,
    step: bounds.width / count as f32,
  };
  let right = plot.left + plot.width;
  let cross = primary.x(plot);
  let zero = plot.y(0., scale);
  let rect = [bounds.left, bounds.top, bounds.width, bounds.height];
  if let Some(color) = cartesian::fill(chart.plot_fill, None) {
    cartesian::rectangle(paint, rect, Some(color), None);
  }
  let mut style = axis_style.clone();
  style.font_size_pt = printer(style.font_size_pt);
  if horizontal_bars {
    horizontal_axes(
      paint,
      import,
      data,
      plot,
      primary.ticks,
      &style,
      &horizontal,
    );
  } else {
    primary.draw_ticks(paint, import, plot, sheet_grid.is_some());
    if let Some(secondary) = &secondary {
      secondary.draw_ticks(paint, import, plot, sheet_grid.is_some());
    }
    if data.scatter.is_some()
      && let Some((color, width)) = major_x
    {
      for at in data.horizontal_ticks(plot, count, sheet_grid.is_some()) {
        if at != cross {
          grid_line(
            paint,
            &chart.horizontal,
            (at, plot.top),
            (at, plot.bottom),
            color,
            width,
          );
        }
      }
    }
    if let Some(line) = line_pen(chart.plot_frame, None) {
      cartesian::rectangle(paint, rect, None, Some(line));
    }
    // Grid lines and the plot frame lie behind both axis strokes.
    primary.draw_line(paint, import, plot);
    if let Some(secondary) = secondary
      && let Some(horizontal) = chart.secondary_horizontal.as_ref()
    {
      secondary.draw_line(paint, import, plot);
      if let Some((color, width)) = axis_pen(import, horizontal) {
        let at = if secondary
          .axis
          .scale
          .is_some_and(|s| s.flags.contains(super::ScaleFlags::MAXIMUM_CROSS))
        {
          plot.top
        } else {
          plot.y(0., secondary.scale)
        };
        paint.line((plot.left, at), (right, at), width, color);
      }
    }
    if let Some((color, width)) = x_pen {
      paint.line((plot.left, zero), (right, zero), width, color);
    }
    if chart
      .horizontal
      .ticks
      .is_none_or(|t| t.major_tick_type != 0)
      && let Some((color, pen)) = x_pen
    {
      for x in data.horizontal_ticks(plot, count, sheet_grid.is_some()) {
        paint.line((x, zero), (x, zero + h_tick), pen, color);
      }
    }
    let category_design = horizontal.clone();
    if columns {
      horizontal.kerning_minimum_size_pt = Some(f32::INFINITY);
    }
    horizontal.font_size_pt = printer(horizontal.font_size_pt);
    if chart.horizontal.labels_visible() {
      for (i, label) in data.categories.iter().enumerate() {
        let x = data.label_x(plot, i);
        let (x, anchor) = if columns {
          let width = word_chart_tick_label_width(label, &category_design, paint.metrics);
          (x - width * 0.5, 0.)
        } else {
          (x, 0.5)
        };
        paint.text(x, zero + h_line + h_tick + 0.5, anchor, label, &horizontal);
      }
    }
  }
  let fill = |i: usize| {
    let s = &chart.series[i];
    let auto = classic_color(s.plot_order.map_or(i, usize::from), slot_count);
    if s.style.automatic_fill {
      auto
    } else {
      super::series_color(import, s, auto)
    }
  };
  let bar_stroke = |i: usize| {
    let style = &chart.series[i].style;
    stroke_style(import, style.outline.as_deref(), line_pen(style.line, None))
  };
  let mut labels = Vec::new();
  for (i, trace) in traces.iter().enumerate() {
    if chart.series[i].columns.is_some() {
      let series = &chart.series[i];
      let (color, pen) = (fill(i), bar_stroke(i));
      cartesian::for_each_bar(import, data, plot, i, true, |point, bar| {
        cartesian::rectangle(paint, bar.bounds(horizontal_bars, true), color, pen);
        let style = series
          .points
          .get(&point)
          .filter(|p| p.label_fields.is_some())
          .unwrap_or(&series.style);
        if style.shows_value()
          && let Some(value) = super::value(import, series, point)
        {
          labels.push((series, point, bar, value));
        }
      });
    } else {
      cartesian::draw_trace(
        paint,
        import,
        data,
        plot,
        i,
        cartesian::TraceLabels::Chart(frame),
        *trace,
      );
    }
  }
  for (series, point, bar, value) in labels {
    value_label(
      paint,
      import,
      frame,
      series,
      point,
      LabelAnchor::Bar(bar),
      value,
    );
  }
  if let Some(title) = side_title {
    let rect = title.rotated_box;
    let at = crate::pptx::chart::apply_manual_text_layout(
      frame,
      PlotRect {
        left: frame.x_pt + 11.,
        top: bounds.top + (bounds.height - rect.height) * 0.5,
        ..rect
      },
      side.title.layout.and_then(text_layout).unwrap_or_default(),
    );
    title.lower(&mut paint.items, (at.left, at.top), 1., paint.metrics);
  }
  if let Some(title) = bottom_title {
    title.lower_bottom(&mut paint.items, frame, bounds, 0., 1., paint.metrics);
  }
  if let Some(legend) = legend {
    let draw_bar_key = |paint: &mut Paint<'_>, i, x, y, width: f32| {
      cartesian::rectangle(
        paint,
        [x, y - width * 0.5, width, width],
        fill(i),
        bar_stroke(i),
      );
    };
    let screen_label = if horizontal_bars {
      screen_category_width(paint, data, screen_size, &horizontal)
    } else {
      widest
    };
    let fixed = worksheet_legend_frame(import, data, frame, screen_size, screen_label, sheet_grid);
    if columns && !mixed && legend.manual_row(paint, frame, fixed, draw_bar_key) {
      return;
    }
    if let Some(b) = fixed
      && (chart.legend_fill.is_some() || chart.legend_frame.is_some())
    {
      cartesian::rectangle(
        paint,
        [b.x_pt, b.y_pt, b.width_pt, b.height_pt],
        cartesian::fill(chart.legend_fill, None),
        line_pen(chart.legend_frame, None),
      );
    }
    legend.draw(paint, frame, title, fixed, |paint, i, x, y, width| {
      let i = order[i];
      if chart.series[i].columns.is_some() {
        if mixed {
          let h = legend.style.font_size_pt * 0.55;
          cartesian::rectangle(paint, [x, y - h * 0.5, width, h], fill(i), bar_stroke(i));
        } else {
          draw_bar_key(paint, i, x, y, width);
        }
      } else {
        let trace = traces[i];
        if let Some((color, w)) = trace.line {
          if let Some(outline) = chart.series[i].style.outline.as_deref() {
            stroke(
              paint,
              (x, y),
              (x + width, y),
              color,
              w.min(3.5),
              outline,
              (true, true),
            );
          } else {
            paint.line((x, y), (x + width, y), w, color);
          }
        }
        paint.draw_marker(
          trace.marker,
          (x + width / 2., y),
          if chart.series[i].scatter {
            width.min(if mixed { 5. } else { 4. })
          } else {
            width
          },
          trace.marker_width,
          1.,
        );
      }
    });
  }
}

pub(super) fn contour(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  view: olecfsdk::xls::Chart3DRecord,
  frame: ChartFrame,
  (print, dpi): (super::WorksheetChartPrint, f32),
  screen_size: Option<[f32; 2]>,
) {
  use crate::pptx::chart::worksheet_3d::Contour;
  let chart = data.chart;
  let Some(scale) = data.scales[0] else { return };
  let rows = chart.series.len();
  let columns = data.categories.len();
  if rows < 2 || columns < 2 {
    return;
  }
  let fmt = super::axis_number_format(import, &chart.axes[0], &chart.series[0]);
  let values = chart::axis_tick_values(scale);
  if values.len() < 2 || (scale.maximum - scale.minimum) / scale.major_unit > 1000. {
    return;
  }
  // Excel counts both limits when choosing a palette cycle. Five bands
  // already occupy six formatting slots, although only five keys print.
  let band_color = |band: u32| classic_color(band as usize, values.len()).unwrap_or(AXIS);
  let captions = values
    .windows(2)
    .rev()
    .map(|pair| {
      format!(
        "{}-{}",
        chart::format_chart_axis_number(pair[0], fmt),
        chart::format_chart_axis_number(pair[1], fmt)
      )
    })
    .collect();
  let legend = Legend::measure(paint, import, data, captions, false);
  cartesian::rectangle(
    paint,
    [frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt],
    Some(rgb(0xffffff)),
    frame_outline(chart),
  );
  let title = title(paint, import, data, frame);
  let names = data.series_labels(import);
  let style = &data.axis_style;
  let widest = names
    .iter()
    .map(|s| word_chart_tick_label_width(s, style, paint.metrics))
    .fold(0., f32::max);
  let vertical = paint.metrics.vertical_metrics_for_text("Mg", style);
  let line = word_chart_natural_line_height(vertical);
  let half = word_chart_tick_label_width(&data.categories[0], style, paint.metrics) * 0.5;
  let key = legend.as_ref().map_or(0., Legend::reserve);
  let mut plot = plot_bounds(frame, 0., line, title, key);
  let left = frame.x_pt + 11. + half;
  // Depth labels start half a line from the projected axis and use
  // the same outer text margin as a front-facing value scale.
  plot.width = frame.x_pt + frame.width_pt - left - key - 6.5 - line * 0.5 - widest;
  plot.left = left;
  plot.top = frame.y_pt + 11. + title;
  plot.height += ((5. + line * 0.5) - 11.).max(0.);
  if plot.width <= 0. || plot.height <= 0. {
    return;
  }
  let camera = view_3d(chart, view);
  let mut scene = Contour::new(plot, camera, rows, columns);
  let axis = &chart.axes[0];
  if axis.surface_outline.is_some_and(|l| l.line_style != 5) {
    scene.outline(AXIS);
  }
  if axis.gridlines.is_some_and(|l| l.line_style != 5) {
    scene.grid(AXIS);
  }
  if let Some(image) = scene.image(
    scale,
    |row, col| {
      let series = &chart.series[row];
      if col >= series.count {
        return None;
      }
      super::value(import, series, col as u16)
    },
    band_color,
    print,
    dpi,
  ) {
    paint.items.push(PageItem::Image(image));
  }
  let mut style = style.clone();
  style.font_size_pt = printer(style.font_size_pt);
  let tick = line * 0.26;
  let depth_pen = cartesian::outline(chart.depth.line, 0.25);
  // The projected frame already owns both axis lines. Only ticks and
  // captions are drawn as vectors above the rasterized surface.
  for (col, label) in data.categories.iter().enumerate() {
    let (x, y) = scene.floor(col, 0);
    let x = if col == 0 || col + 1 == columns {
      x
    } else {
      printer(x)
    };
    if chart
      .horizontal
      .ticks
      .is_none_or(|t| t.major_tick_type != 0)
    {
      paint.line((x, y), (x, y + tick), 0.75, AXIS);
    }
    if chart.horizontal.labels_visible() {
      paint.text(x, y + line + tick + 0.5, 0.5, label, &style);
    }
  }
  for (row, label) in names.iter().enumerate() {
    let (x, y) = scene.floor(columns - 1, row);
    if chart.depth.ticks.is_none_or(|t| t.major_tick_type != 0)
      && let Some((pen, weight)) = depth_pen
    {
      paint.line((x, y), (x + tick, y), weight, pen);
    }
    if !chart.depth.labels_visible() {
      continue;
    }
    paint.text(
      x + line * 0.5,
      y + vertical.directwrite_baseline_offset_pt - line * 0.5,
      0.,
      label,
      &style,
    );
  }
  if let Some(legend) = legend {
    let fixed = legend_frame(
      chart,
      frame,
      screen_size,
      0.,
      0.,
      data.axis_style.font_size_pt,
      None,
    );
    legend.draw(paint, frame, title, fixed, |paint, i, x, y, width| {
      square(
        paint,
        x,
        y,
        width,
        band_color((values.len() - 2 - i) as u32),
      );
    });
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn classic_style_uses_themes_before_advancing_the_palette_cycle() {
    // Excel controls with two through six series or surface intervals.
    assert_eq!(theme_color(0, 2, true), Some(rgb(0xbb7e4a)));
    assert_eq!(theme_color(1, 2, true), Some(rgb(0x484bbe)));
    assert_eq!(classic_color(0, 5), Some(rgb(0xbd814f)));
    assert_eq!(classic_color(0, 6), Some(rgb(0xa77245)));
    assert_eq!(classic_color(4, 6), Some(rgb(0xaf9841)));
  }
}
