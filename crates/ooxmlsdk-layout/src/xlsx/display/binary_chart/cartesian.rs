//! BIFF charts with a single plot. Excel lays out the complete chart on the worksheet
//! screen grid, then maps it to the printed anchor before clipping each page.
pub(super) mod dates;
mod sheet;
mod stock;
mod trendline;
use olecfsdk::xls::{
  ChartAreaFlags, ChartAreaFormatRecord, ChartLineFlags, ChartLineFormatRecord, ChartMarkerFlags,
  ChartMarkerFormatRecord,
};

use super::{
  BLACK, CellRect, ChartData, ChartHost, ExcelImport, PageItem, Paint, Plot, RgbColor, Series,
  line_weight, rgb, shared_chart, value,
};
use crate::model::{BorderStyle, RectItem};
use crate::xlsx::worksheet::OFFICE_WORKSHEET_FONT_DPI;
use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::CellValues;

pub(super) const PIXEL: f32 = 72. / OFFICE_WORKSHEET_FONT_DPI;

pub(super) fn fill(
  area: Option<ChartAreaFormatRecord>,
  automatic: Option<RgbColor>,
) -> Option<RgbColor> {
  match area {
    Some(a) if !a.flags.contains(ChartAreaFlags::AUTO) => {
      (a.fill_pattern != 0).then(|| rgb(a.foreground_rgb))
    }
    _ => automatic,
  }
}

pub(super) fn outline(line: Option<ChartLineFormatRecord>, weight: f32) -> Option<(RgbColor, f32)> {
  match line {
    Some(l) => (l.line_style != 5).then(|| (rgb(l.color_rgb), line_weight(l.weight))),
    None => Some((BLACK, weight)),
  }
}

// A missing BIFF Frame leaves the underlying sheet visible. A present
// Frame can opt into automatic paint or specify an explicit empty fill.
pub(super) fn embedded_frame(
  paint: &mut Paint<'_>,
  chart: &super::Chart,
  frame: CellRect,
  zoom: f32,
) {
  let (background, stroke) = if chart.frame.is_some() || chart.frame_fill.is_some() {
    (
      fill(chart.frame_fill, Some(rgb(0xffffff))),
      if chart
        .frame
        .is_some_and(|line| line.flags.contains(ChartLineFlags::AUTO))
      {
        super::classic::line_pen(chart.frame, Some((BLACK, 0.25)))
      } else {
        super::frame_outline(chart)
      },
    )
  } else if let Some(host) = chart.object_frame {
    (host.fill, host.stroke)
  } else {
    return;
  };
  rectangle(
    paint,
    [frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt],
    background,
    stroke.map(|(c, w)| (c, w * zoom)),
  );
}

pub(super) fn rectangle(
  paint: &mut Paint<'_>,
  [x_pt, y_pt, width_pt, height_pt]: [f32; 4],
  fill_color: Option<RgbColor>,
  stroke: Option<(RgbColor, f32)>,
) {
  paint.items.push(PageItem::Rect(RectItem {
    x_pt,
    y_pt,
    width_pt,
    height_pt,
    fill_color,
    fill_opacity: 1.,
    stroke: stroke.map(|(color, width_pt)| BorderStyle {
      width_pt,
      color,
      ..Default::default()
    }),
    stroke_opacity: 1.,
  }));
}

// MS-XLS 2.4.109 Fbi. The screen chart area includes both edge
// pixels. Round its extent to whole twips before quarter-point scaling.
pub(super) fn scaled_size(
  basis: &olecfsdk::xls::ChartFontBasisRecord,
  growth: Option<olecfsdk::xls::ChartPlotGrowthRecord>,
  [w, h]: [f32; 2],
) -> f32 {
  let inset = (4. / PIXEL).round();
  let twips = |size: f32| ((size - 2. * inset + 1.) * PIXEL * 20.).round();
  let mut x = twips(w) / f32::from(basis.x_basis);
  let mut y = twips(h) / f32::from(basis.y_basis);
  if basis.scale == 1
    && let Some(growth) = growth
  {
    x *= growth.horizontal_growth as f32 / 65536.;
    y *= growth.vertical_growth as f32 / 65536.;
  }
  let mut quarters = (f32::from(basis.height_basis) * x.min(y) / 5.)
    .round()
    .max(2.);
  if (160..=240).contains(&basis.height_basis) && (24.0..=56.0).contains(&quarters) {
    quarters = quarters.clamp(32., 48.);
  }
  quarters.min(1636.) * 0.25
}

#[derive(Clone, Copy)]
pub(super) struct TraceStyle {
  pub(super) line: Option<(RgbColor, f32)>,
  pub(super) marker: Option<ChartMarkerFormatRecord>,
  pub(super) marker_width: f32,
}

impl TraceStyle {
  fn legend_sample(
    &self,
    left: f32,
    width: f32,
    label: f32,
    pixel: f32,
    zoom: f32,
  ) -> (f32, f32, f32) {
    let (length, offset) = if self.line.is_some() {
      (19.2, 1.)
    } else {
      (5., 4.)
    };
    let sample = length * zoom;
    let gap = 2. * zoom;
    let start = left + (width - label - sample - gap) * 0.5 + offset * pixel;
    (start, sample, gap)
  }

  pub(super) fn new(import: &ExcelImport, series: &Series, index: usize) -> Self {
    // MS-XLS DataFormat.iss selects the automatic palette entry and
    // marker, including when the series was reordered. The marker cycle
    // repeats independently of the palette.
    let order = series.plot_order.map_or(index, usize::from);
    let palette = 32 + (order % 32) as u16;
    let color = import
      .styles
      .binary_shape_color(0x0800_0000 | u32::from(palette))
      .unwrap_or(BLACK);
    let line = match series.style.line {
      Some(line) if line.line_style == 5 => None,
      Some(line) => {
        let color = if line
          .flags
          .intersects(ChartLineFlags::AUTO | ChartLineFlags::AUTO_COLOR)
        {
          color
        } else {
          rgb(line.color_rgb)
        };
        Some((color, line_weight(line.weight)))
      }
      None => Some((color, 1.)),
    };
    let marker = series
      .style
      .marker
      .filter(|marker| !marker.flags.contains(ChartMarkerFlags::AUTO))
      .unwrap_or_else(|| {
        const SYMBOLS: [u16; 9] = [2, 1, 3, 4, 5, 8, 9, 6, 7];
        let marker_type = SYMBOLS[order % SYMBOLS.len()];
        let filled = matches!(marker_type, 1..=3 | 8);
        let rgb = u32::from_le_bytes([color.r, color.g, color.b, 0]);
        ChartMarkerFormatRecord {
          foreground_rgb: rgb,
          background_rgb: if filled { rgb } else { 0xffffff },
          marker_type,
          flags: series
            .style
            .marker
            .map_or(ChartMarkerFlags::AUTO, |m| m.flags),
          foreground_color_index: palette,
          background_color_index: if filled { palette } else { 9 },
          marker_size_twips: series
            .style
            .marker
            .map(|m| m.marker_size_twips)
            .filter(|v| *v > 0)
            .unwrap_or(100),
        }
      });
    Self {
      line,
      marker: (marker.marker_type != 0).then_some(marker),
      marker_width: 1.,
    }
  }
}

pub(super) fn rotated(
  paint: &mut Paint<'_>,
  point: (f32, f32),
  angle: f32,
  anchor: f32,
  text: &str,
  style: &super::TextStyle,
) {
  if text.is_empty() {
    return;
  }
  paint.text(point.0, point.1, anchor, text, style);
  if let Some(PageItem::Text(item)) = paint.items.last_mut() {
    item.style.rotation_deg = angle;
    item.rotation_center_pt = Some(point);
  }
}

pub(super) enum TraceLabels<'a> {
  Chart(crate::pptx::chart::ChartFrame),
  Axis(&'a super::TextStyle, f32),
}

#[derive(Clone, Copy)]
struct TracePoint {
  anchor: (f32, f32),
  inside: bool,
}

impl TracePoint {
  // A scatter marker belongs to its data point. Only its connecting
  // segment can intersect the plot when a manual bound excludes it.
  fn scatter(
    plot: Plot,
    x: f64,
    y: f64,
    horizontal: super::LinearAxisScale,
    vertical: super::LinearAxisScale,
  ) -> Option<Self> {
    let u = Self::projection(x, horizontal);
    Self::at(plot, u, y, vertical)
  }

  fn projection(value: f64, scale: super::LinearAxisScale) -> f32 {
    let t = crate::pptx::chart::axis_value_ratio_unclamped(value, scale) as f32;
    if scale.reversed { 1. - t } else { t }
  }

  fn at(plot: Plot, u: f32, y: f64, scale: super::LinearAxisScale) -> Option<Self> {
    let v = Self::projection(y, scale);
    let anchor = (
      plot.left + u * plot.width,
      plot.bottom - v * (plot.bottom - plot.top),
    );
    (anchor.0.is_finite() && anchor.1.is_finite()).then_some(Self {
      anchor,
      inside: (0.0..=1.).contains(&u) && (0.0..=1.).contains(&v),
    })
  }

  fn segment(self, end: Self, plot: Plot) -> Option<((f32, f32), (f32, f32))> {
    if self.inside && end.inside {
      return Some((self.anchor, end.anchor));
    }
    crate::pptx::chart::clip_chart_line_segment_to_plot(
      self.anchor,
      end.anchor,
      crate::pptx::chart::PlotRect {
        left: plot.left,
        top: plot.top,
        width: plot.width,
        height: plot.bottom - plot.top,
      },
    )
  }
}

pub(super) fn draw_trace(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  plot: Plot,
  index: usize,
  labels: TraceLabels<'_>,
  style: TraceStyle,
) {
  let series = &data.chart.series[index];
  let zoom = match labels {
    TraceLabels::Chart(_) => 1.,
    TraceLabels::Axis(_, zoom) => zoom,
  };
  let Some(scale) = data.scales[series.axis] else {
    return;
  };
  super::error_bars::draw(paint, import, data, plot, series);
  let mut previous = None;
  let mut points = Vec::new();
  for point in 0..series.count {
    let v = match (value(import, series, point as u16), data.chart.empty_cells) {
      (Some(v), _) => v,
      // Excel joins the adjacent points across a missing observation.
      // ShtProps controls actual blank cells independently.
      (None, _)
        if super::linked_cell(import, series, 1, point as u16)
          .flatten()
          .is_some_and(|cell| {
            cell.data_type == Some(CellValues::Error)
              && cell.cached_value.as_deref() == Some("#N/A")
          }) =>
      {
        continue;
      }
      (None, 1) => 0.,
      (None, 2) => continue,
      _ => {
        previous = None;
        continue;
      }
    };
    let current = if let Some(axis) = data.scatter_axis(series) {
      let Some(p) = super::scatter_x(import, series, point as u16)
        .and_then(|x| TracePoint::scatter(plot, x, v, axis.scale, scale))
      else {
        previous = None;
        continue;
      };
      p
    } else {
      let Some(slot) = data.category_slot(import, series, point) else {
        continue;
      };
      let x = plot.x(slot);
      if v < scale.minimum || v > scale.maximum {
        // A moving average can begin below the displayed range. Intersect
        // the line with the plot instead of clamping the observation.
        let Some(p) = TracePoint::at(plot, (x - plot.left) / plot.width, v, scale) else {
          previous = None;
          continue;
        };
        p
      } else {
        TracePoint {
          anchor: (x, plot.y(v, scale)),
          inside: true,
        }
      }
    };
    // Snap the stroke and marker together. Labels use the continuous plot.
    let snap = |p: (f32, f32)| (super::printer(p.0), super::printer(p.1));
    if let (Some(last), Some((color, width))) = (previous.replace(current), style.line)
      && let Some((start, end)) = last.segment(current, plot)
    {
      if let Some(pen) = series.style.outline.as_deref() {
        super::classic::stroke(
          paint,
          snap(start),
          snap(end),
          color,
          width,
          pen,
          (
            last.inside && point == 1,
            current.inside && point + 1 == series.count,
          ),
        );
      } else {
        paint.line(snap(start), snap(end), width * zoom, color);
      }
    }
    if current.inside {
      points.push((point as u16, snap(current.anchor), current.anchor, v));
    }
  }
  // Markers cover the line joins, including at a gap in the source.
  for (point, at, anchor, v) in points {
    paint.draw_marker(style.marker, at, 72., style.marker_width, zoom);
    let format = series
      .points
      .get(&point)
      .filter(|f| f.label_fields.is_some())
      .unwrap_or(&series.style);
    if format.shows_value() {
      match labels {
        TraceLabels::Chart(frame) => super::classic::value_label(
          paint,
          import,
          frame,
          series,
          point,
          super::classic::LabelAnchor::Marker(anchor),
          v,
        ),
        TraceLabels::Axis(axis_style, _) => {
          let code = super::linked_number_format(import, series, 1, point, None);
          paint.text(
            at.0 + 10.,
            at.1 + 3.,
            0.,
            &super::format_chart_number(v, code),
            axis_style,
          );
        }
      }
    }
  }
  if !series.trendlines.is_empty() {
    trendline::draw(paint, import, data, plot, series, zoom);
  }
}

pub(super) fn chart_inset_pixels(chart: &super::Chart) -> f32 {
  // Excel's chart area inset includes half the frame stroke.
  let pen = outline(chart.frame, 0.).map_or(0., |(_, width)| width);
  ((4. + pen * 0.5) / PIXEL).round()
}

pub(super) struct EmbeddedTitle {
  lines: Vec<String>,
  style: super::TextStyle,
  center: f32,
  baseline: f32,
  line_height: f32,
  pub(super) reserve: f32,
}

impl EmbeddedTitle {
  pub(super) fn measure(
    paint: &mut Paint<'_>,
    import: &ExcelImport,
    data: &ChartData<'_>,
    frame: CellRect,
    [sw, sh]: [f32; 2],
    zoom: f32,
  ) -> Option<Self> {
    use crate::pptx::chart::{word_chart_natural_line_height, word_chart_text_lines};
    let title = data.title;
    if title.is_empty() {
      return None;
    }
    let chart = data.chart;
    let font = chart
      .title
      .font
      .or(chart.unscaled_font)
      .or(chart.default_font);
    let mut style = super::text_style(import, font);
    if let Some(basis) = chart.font_basis(font) {
      style.font_size_pt = if chart.title.font.is_none() && chart.unscaled_font.is_some() {
        f32::from(basis.height_basis) / 20.
      } else {
        scaled_size(basis, chart.plot_growth, [sw, sh])
      };
    }
    let sx = frame.width_pt / sw;
    let sy = frame.height_pt / sh;
    let em = style.font_size_pt / PIXEL;
    let metrics = paint.metrics.line_vertical_metrics(&style);
    let line = word_chart_natural_line_height(metrics);
    let inset = chart_inset_pixels(chart);
    let inner_width = (sw - 2. * inset).max(0.);
    let inner_height = (sh - 2. * inset).max(0.);
    let lines = word_chart_text_lines(title, &style, inner_width * PIXEL - 6., paint.metrics);
    let width = lines
      .iter()
      .map(|text| paint.metrics.measure_text(text, &style))
      .fold(0., f32::max);
    // BIFF lays out the plot on the screen before printing. Native size
    // sweeps give about 1.25 em per line, including the extra clearance.
    // The glyphs themselves use the face's natural line height on paper.
    let manual_scatter = data.scatter.is_some() && chart.plot.is_some();
    // Keep the external leading out of the screen cell. The chart
    // contributes its own clearance to each title line below.
    let cell = if manual_scatter {
      paint
        .metrics
        .gdi_printer_cell_metrics(title, &style, OFFICE_WORKSHEET_FONT_DPI)
        .map_or(line, |m| m.ascent_pt + m.descent_pt)
    } else {
      line
    };
    let pitch = (cell / PIXEL + 0.1 * em).round();
    // Changing the host height moves the title by 2% of the change
    // and the plot by twice that. The gap advances in four-dot steps.
    let gap = (em / 8.).ceil() * 4. - 2.;
    let margin = 0.04 * inner_height;
    let reserve = if manual_scatter {
      margin
    } else {
      margin.round()
    } + gap
      + pitch * lines.len() as f32;
    // MS-XLS Pos offsets a chart title from its default location without
    // changing the space reserved for it. Scale the label origin with the
    // chart and keep text extents at the printer's own scale.
    let (dx, dy) = chart
      .title
      .position
      .filter(|p| p.top_left_mode == 2 && p.bottom_right_mode == 2)
      .map_or((0., 0.), |p| (p.x1 as f32 / 4000., p.y1 as f32 / 4000.));
    let padding = if !chart.title.formats.is_empty() {
      // Excel positions the box for a formatted caption before placing
      // its individual runs, retaining the side bearing on the screen.
      (1. / PIXEL).round()
    } else if chart.title.font.is_none() && chart.unscaled_font.is_some() {
      (em / 8.).round()
    } else {
      0.
    };
    let left = if manual_scatter && chart.title.formats.is_empty() {
      // Excel centers the screen text box first. A long caption on
      // the printer can have a different advance even at 100% zoom.
      let advance = lines
        .iter()
        .map(|text| hinted_screen_width(paint, text, &style))
        .fold(0., f32::max);
      ((sw - advance / PIXEL) * 0.5).floor() + 1.5 / PIXEL
    } else {
      ((sw - width / PIXEL) * 0.5).floor() - 1. + padding
    };
    let center = frame.x_pt + (left + dx * inner_width) * sx + width * zoom * 0.5;
    let baseline = frame.y_pt
      + (inset + 1.5 / PIXEL + (0.02 + dy) * inner_height) * sy
      + (metrics.ascent_pt + metrics.line_gap_pt) * zoom;
    style.font_size_pt = super::printer(style.font_size_pt * zoom);
    Some(Self {
      lines,
      style,
      center,
      baseline,
      line_height: line * zoom,
      reserve,
    })
  }

  pub(super) fn draw(&self, paint: &mut Paint<'_>, import: &ExcelImport, caption: &super::Caption) {
    if !caption.formats.is_empty()
      && let [line] = self.lines.as_slice()
      && line == &caption.text
    {
      let nominal = super::text_style(import, caption.font).font_size_pt;
      paint.scaled_caption(
        import,
        caption,
        self.center,
        self.baseline,
        self.style.font_size_pt / nominal.max(1.),
      );
      return;
    }
    for (i, line) in self.lines.iter().enumerate() {
      super::super::chart_title::push_centered_line(
        &mut paint.items,
        (self.center, self.baseline + i as f32 * self.line_height),
        line,
        &self.style,
        paint.metrics,
      );
    }
  }
}

// MS-XLS Pos, MDPARENT/MDPARENT. The four edges are fractions of
// the chart interior. They include the tick captions, which keep their
// own screen font measurements as the outer plot changes size.
#[derive(Clone, Copy)]
pub(super) struct ManualPlot {
  edges: [f32; 4],
  screen: [f32; 2],
}

// In a scatter chart both scales are value axes. The Pos offset along
// each axis uses the tick interval. Its perpendicular offset uses the
// outer plot, including the tick labels (MS-XLS Pos, attached labels).
struct ScatterLayout {
  outer: [f32; 4],
  plot: ManualPlot,
}

impl ScatterLayout {
  // In old embedded charts Excel remaps Pos across the saved title
  // band when the worksheet anchor resizes. Only its height contributes.
  // The saved extent uses points and the title box uses 96 dpi dots.
  fn title_band(chart: &super::Chart, title: &EmbeddedTitle) -> Option<(f32, f32)> {
    let (_, height) = chart.extent?;
    let pos = chart.title.position?;
    if height <= 8. || pos.y2 < 0 || pos.top_left_mode != 2 || pos.bottom_right_mode != 2 {
      return None;
    }
    let padding = 6. / PIXEL;
    let saved = 0.04 + (pos.y2 as f32 + padding) * PIXEL / (height - 8.);
    (saved < 1.).then_some((saved * 4000., title.reserve + padding))
  }

  // Excel measures the endpoint clearance on the worksheet grid.
  // The second band adds the horizontal label and tick. GDI's hinted
  // descent can shrink as ppem increases, even for the same face.
  fn tick_bands(em: f32, descent: f32) -> [f32; 2] {
    let em = em.round();
    let endpoint = ((em + (em * 0.25).round()) * 0.5).floor() + descent;
    let label = 2. * ((em / 3.).floor() + descent) + (0.38 * em).round();
    [endpoint, label]
  }

  fn measure(
    data: &ChartData<'_>,
    screen: [f32; 2],
    em: f32,
    label_width: f32,
    endpoint: f32,
    descent: f32,
    title: Option<&EmbeddedTitle>,
  ) -> Option<Self> {
    let chart = data.chart;
    let axis = data.scatter.as_ref()?;
    let pos = chart
      .plot
      .filter(|p| p.top_left_mode == 2 && p.bottom_right_mode == 2)?;
    let inset = chart_inset_pixels(chart);
    let [w, h] = screen.map(|s| s - 2. * inset);
    let x = |value: i32| inset + (w * value as f32 / 4000.).round();
    let band = title
      .and_then(|t| Self::title_band(chart, t))
      .filter(|&(_, new)| new < h);
    let y = |value: i32| {
      let at = value as f32;
      let offset = band.map_or(h * at / 4000., |(old, new)| {
        super::remap_anchor(at, old, 4000. - old, 0., h, new, h - new)
      });
      inset + offset.round()
    };
    let x0 = x(pos.x1);
    let x1 = x(pos.x1.saturating_add(pos.x2));
    let y0 = y(pos.y1);
    let y1 = y(pos.y1.saturating_add(pos.y2));
    let gap = 1.5 / PIXEL;
    let side = if chart.horizontal.labels_visible() {
      (0.5 * endpoint).round() + gap + 1.
    } else {
      gap
    };
    let ticks = if chart.axes[0].labels_visible() {
      label_width + (0.875 * em).round()
    } else {
      0.
    };
    let crossing = axis.crossing(&chart.horizontal);
    let left = x0 + side.max(ticks - crossing * (x1 - x0));
    let right = x1 - side;
    let [upper, label] = Self::tick_bands(em, descent);
    let top = y0 + upper;
    let bottom = y1
      - upper
      - if chart.horizontal.labels_visible() {
        label
      } else {
        0.
      };
    (right > left && bottom > top).then_some(Self {
      outer: [x0, y0, x1, y1],
      plot: ManualPlot {
        edges: [left, top, right, bottom],
        screen,
      },
    })
  }

  fn caption(
    &self,
    frame: CellRect,
    horizontal: bool,
    pos: olecfsdk::xls::ChartPositionRecord,
    width: f32,
    size: f32,
  ) -> (f32, f32) {
    let [x0, y0, x1, y1] = self.outer;
    let [l, t, r, b] = self.plot.edges;
    let [sw, sh] = self.plot.screen;
    let sx = frame.width_pt / sw;
    let sy = frame.height_pt / sh;
    let dx = pos.x1 as f32 / 1000.;
    let dy = pos.y1 as f32 / 1000.;
    let (cx, baseline) = if horizontal {
      (
        (l + (0.5 + dy) * (r - l)) * sx + 2.,
        (y1 - dx * (y1 - y0)) * sy + 1.1 * size,
      )
    } else {
      (
        (x0 + dx * (x1 - x0)) * sx - 0.5 * width + 0.5,
        (t + (0.5 - dy) * (b - t)) * sy + 0.25 * size,
      )
    };
    let pad = 4. + 0.5 * width;
    (
      frame.x_pt + cx.min(frame.width_pt - pad).max(pad),
      frame.y_pt
        + baseline
          .min(frame.height_pt - 4. - 0.4 * size)
          .max(4. + 1.1 * size),
    )
  }
}

impl ManualPlot {
  // Chart sheets can carry both a cached inner layout and the outer
  // BIFF Pos rectangle. The latter includes the rotated tick bands,
  // measured on the 192 dpi grid after Excel fits the sheet to paper.
  pub(super) fn scatter_sheet(
    chart: &super::Chart,
    screen: [f32; 2],
    value_size: f32,
    category_size: f32,
    widest: f32,
    last: f32,
  ) -> Option<Self> {
    let pos = chart
      .plot
      .filter(|p| p.top_left_mode == 2 && p.bottom_right_mode == 2)?;
    let [w, h] = screen;
    let edge = |size: f32, offset: i32| (size * offset as f32 / 4000.).round();
    let mut left = edge(w, pos.x1);
    let mut top = edge(h, pos.y1);
    let mut right = edge(w, pos.x1.saturating_add(pos.x2));
    let mut bottom = edge(h, pos.y1.saturating_add(pos.y2));
    let axis = &chart.axes[0];
    // Reserve the label's projected line box beside the scale, and
    // half the endpoint label above it. The frame clearance is 1.5 pt.
    let gap = 1.5 / PIXEL;
    let value_em = value_size / PIXEL;
    let category_em = category_size / PIXEL;
    if axis.labels_visible() {
      let cell = (value_em * 1.3).ceil();
      let advance = (widest / PIXEL).round();
      let (sin, cos) = axis
        .label_rotation()
        .unwrap_or_default()
        .abs()
        .to_radians()
        .sin_cos();
      left += (cos * advance + sin * cell + value_em).round();
      top += ((sin * advance + cos * cell) * 0.5).round() + gap;
    } else {
      left += (value_em * 0.5).round() + gap;
    }
    if chart.horizontal.labels_visible() {
      right -= (last / (2. * PIXEL)).round() + gap;
      bottom -= category_em.round() + (category_em * 1.3).ceil() + 1.;
    }
    (left < right && top < bottom).then_some(Self {
      edges: [left, top, right, bottom],
      screen,
    })
  }

  pub(super) fn sheet_bounds(
    &self,
    frame: crate::pptx::chart::ChartFrame,
  ) -> crate::pptx::chart::PlotRect {
    let [left, top, right, bottom] = self.edges;
    crate::pptx::chart::PlotRect {
      left: frame.x_pt + left * PIXEL,
      top: frame.y_pt + top * PIXEL,
      width: (right - left) * PIXEL,
      height: (bottom - top) * PIXEL,
    }
  }

  // MS-XLS 2.2.3.17 and 2.4.201. Pos includes both caption bands.
  // Excel scales the vertical interval within the remaining height, but
  // keeps the value caption and tick widths fixed when Pos is resized.
  fn with_axis_titles(
    data: &ChartData<'_>,
    screen: [f32; 2],
    label_width: f32,
    em: f32,
  ) -> Option<Self> {
    let chart = data.chart;
    let pos = chart
      .plot
      .filter(|p| p.top_left_mode == 2 && p.bottom_right_mode == 2)?;
    let [w, h] = screen;
    let inset = chart_inset_pixels(chart);
    let pitch = (1.25 * em).round();
    let horizontal = if chart.horizontal.title.text.is_empty() {
      0.
    } else {
      pitch
    };
    let vertical = if chart.axes[0].title.text.is_empty() {
      0.
    } else {
      pitch
    };
    let x = |at: i32| inset + (w - 2. * inset) * at as f32 / 4000.;
    let y = |at: i32| inset + ((h - 2. * inset - horizontal) * at as f32 / 4000.).round();
    let mut left = x(pos.x1).round() + label_width + em.round() + vertical;
    let mut right = x(pos.x1.saturating_add(pos.x2)).ceil() + 1.;
    let turned = chart
      .horizontal
      .label_rotation()
      .is_some_and(|a| a.abs() == 90.);
    // With turned categories the tick bands lie inside Pos. A crossing
    // inside the plot leaves only the axis title at the left edge.
    if turned {
      let inside = data
        .secondary_scatter
        .as_ref()
        .is_some_and(|s| s.primary_crossing > 0.);
      left = x(pos.x1).round()
        + if inside {
          (vertical * 0.5).ceil() + 1.
        } else {
          (0.75 * em).round() + 2.
        };
      if data.scales[1].is_some() {
        right -= (2. * em).round()
          + 2.
          + if chart.axes[1].title.text.is_empty() {
            0.
          } else {
            em.round()
          };
      } else {
        right += 2.;
      }
    }
    let mut top = y(pos.y1) + (0.75 * em).round() + 3.;
    if !data.title.is_empty() {
      top += em.round() + 2.;
    }
    if turned {
      top -= if data.scales[1].is_some() { 3. } else { 1. };
    }
    let mut bottom = y(pos.y1.saturating_add(pos.y2)) + 3.;
    if data.categories.iter().any(|s| !s.is_empty()) {
      bottom -= (1.5 * em).round();
    }
    (left < right && top < bottom).then_some(Self {
      edges: [left, top, right, bottom],
      screen,
    })
  }

  pub(super) fn embedded(
    chart: &super::Chart,
    screen: [f32; 2],
    label_width: f32,
    em: f32,
  ) -> Option<Self> {
    // The embedded frame is a hairline. Round its half-width together
    // with the four-point inset before mapping SPRC coordinates.
    let inset = if chart.biff5 {
      (4. / PIXEL).floor()
    } else {
      ((4. + 0.25 * 0.5) / PIXEL).round()
    };
    Self::from_position(chart, screen, label_width, em, inset)
  }

  pub(super) fn from_position(
    chart: &super::Chart,
    screen: [f32; 2],
    label_width: f32,
    em: f32,
    inset: f32,
  ) -> Option<Self> {
    let pos = chart
      .plot
      .filter(|p| p.top_left_mode == 2 && p.bottom_right_mode == 2)?;
    let [sw, sh] = screen;
    let edge = |size: f32, at: f32| inset + ((size - 2. * inset) * at / 4000.).round();
    let (x, y) = (pos.x1 as f32, pos.y1 as f32);
    let mut left = edge(sw, x);
    let mut top = edge(sh, y);
    let mut right = edge(sw, x + pos.x2 as f32);
    let mut bottom = edge(sh, y + pos.y2 as f32);
    // A radial chart or overhead view has no front value scale.
    if chart.columns.is_some() && chart.view.is_none() && !chart.axes[0].labels_visible() {
      // Legacy Excel remaps the legend from the screen plot before
      // rebuilding the printed axes. A hidden value scale leaves its
      // entire band available to the plot.
      if chart.horizontal_bars() {
        top += 2.;
        if chart.horizontal.labels_visible() {
          left += label_width + em.round();
        }
      } else {
        top += 1.;
        if chart.horizontal.labels_visible() {
          bottom -= (1.5 * em).round();
        }
      }
    } else if chart.pie.is_none() && chart.surface.is_none() {
      let upper = (0.75 * em).round() + 3.;
      if chart.layout.is_some() && chart.series.iter().any(|s| s.scatter) {
        // A numeric X scale keeps a half-label at the right end. This
        // margin matters when mapping a saved legend, even when Excel
        // recomputes the visible plot from its automatic layout.
        left += label_width + upper;
        right -= (label_width * 0.5).round() + 1.;
      } else {
        left += label_width + em.round();
        if !chart.biff5 {
          right += 1.;
        }
      }
      if chart.area.is_some() {
        // When the last category sits on the plot edge Excel reserves
        // its half-cell before remapping the saved legend center. With
        // no labels or categories between ticks the right edge is free.
        let clearance = em.round() - 1.;
        top += clearance;
        bottom -= clearance;
        if chart.horizontal.labels_visible() {
          bottom -= (1.5 * em).round();
          if !chart.between_categories() {
            right -= (em * 0.375).round() + 1.;
          }
        }
      } else {
        top += upper;
        bottom -= upper;
        if chart.horizontal.labels_visible() {
          bottom -= (1.5 * em).round();
        }
      }
    }
    (left < right && top < bottom).then_some(Self {
      edges: [left, top, right, bottom],
      screen,
    })
  }

  pub(super) fn fixed_legend_origin(
    mut self,
    chart: &super::Chart,
    extent: [f32; 2],
    title: f32,
    inset: f32,
  ) -> Option<[f32; 2]> {
    let [w, h] = self.screen;
    self.edges[1] += title;
    if self.edges[3] <= self.edges[1] {
      return None;
    }
    if chart.pie.is_some() {
      // AxisParent is the fitted radial plot. Remap the legend from the
      // projected disc, including the wall, inside the saved outer Pos.
      let aspect = chart.view.map_or(1., |view| {
        super::pie::projected_aspect(super::classic::view_3d(chart, view))
      });
      let [left, top, right, bottom] = &mut self.edges;
      let width = (*right - *left).min((*bottom - *top) / aspect.max(f32::EPSILON));
      let dx = (*right - *left - width) * 0.5;
      let dy = (*bottom - *top - width * aspect) * 0.5;
      *left += dx;
      *right -= dx;
      *top += dy;
      *bottom -= dy;
    }
    for edge in &mut self.edges {
      *edge -= inset;
    }
    self.screen = [w - 2. * inset, h - 2. * inset];
    let center = self.legend_center(chart)?;
    Some(std::array::from_fn(|i| {
      (center[i] - (extent[i] * 0.5))
        .round()
        .clamp(0., (self.screen[i] - extent[i]).max(0.))
        + inset
    }))
  }

  fn legend_origin(&self, chart: &super::Chart, width: f32, height: f32) -> Option<[f32; 2]> {
    use olecfsdk::xls::ChartLegendFlags;
    chart
      .legend
      .filter(|l| !l.flags.contains(ChartLegendFlags::AUTO_POSITION))?;
    chart
      .legend_position
      .filter(|p| p.top_left_mode == 5 && p.bottom_right_mode == 2)?;
    let [cx, cy] = self.legend_center(chart)?;
    let origin = |center: f32, extent: f32, limit: f32| {
      (center.round() - (extent * 0.5).floor()).clamp(0., (limit - extent - 8.).max(0.))
    };
    Some([
      origin(cx, width, self.screen[0]),
      origin(cy, height, self.screen[1]),
    ])
  }

  fn legend_center(&self, chart: &super::Chart) -> Option<[f32; 2]> {
    let pos = chart.legend_position?;
    let legend = chart.legend?;
    let [ox, oy, ow, oh] = chart.saved_plot?;
    if ow == 0 || oh == 0 {
      return None;
    }
    let [left, top, right, bottom] = self.edges;
    let [sw, sh] = self.screen;
    // MDCHART anchors the center of the saved box. Each coordinate can
    // lie inside the plot or in one of the margins.
    let cx = super::remap_anchor(
      pos.x1 as f32 + (legend.width / 2) as f32,
      ox as f32,
      ow as f32,
      0.,
      sw,
      left,
      right - left,
    );
    let cy = super::remap_anchor(
      pos.y1 as f32 + (legend.height / 2) as f32,
      oy as f32,
      oh as f32,
      0.,
      sh,
      top,
      bottom - top,
    );
    Some([cx, cy])
  }
}

#[derive(Clone, Copy)]
pub(super) struct Bar {
  pub start: f32,
  pub end: f32,
  pub center: f32,
  pub thickness: f32,
}

impl Bar {
  pub(super) fn bounds(self, horizontal: bool, snap: bool) -> [f32; 4] {
    let quantize = |v| if snap { super::printer(v) } else { v };
    let low = quantize(self.center - self.thickness * 0.5);
    let high = quantize(self.center + self.thickness * 0.5);
    let end = quantize(self.end);
    let length = (end - self.start).abs();
    if horizontal {
      [self.start.min(end), low, length, high - low]
    } else {
      [low, self.start.min(end), high - low, length]
    }
  }
}

// Both orientations use the same category slots and signed stacking
// intervals. Only the final projection depends on the direction of Bar.
pub(super) fn for_each_bar(
  import: &ExcelImport,
  data: &ChartData<'_>,
  plot: Plot,
  i: usize,
  snap: bool,
  mut visit: impl FnMut(u16, Bar),
) {
  let chart = data.chart;
  let series = &chart.series[i];
  let Some(bar) = series.columns else { return };
  let Some(scale) = data.scales[series.axis] else {
    return;
  };
  let count = data.category_slots();
  let horizontal = chart.horizontal_bars();
  let length = if horizontal {
    plot.bottom - plot.top
  } else {
    plot.width
  };
  let project = |v| {
    if horizontal {
      plot.value_x(v, scale)
    } else {
      plot.y(v, scale)
    }
  };
  // Only columns in the same ChartFormat share a cluster. A line
  // superimposed on the bars must not take up a slot.
  let stack = data.stacks.get(&i);
  let (slot_index, slot_count) = if stack.is_some() {
    (0, 1)
  } else {
    let peers = |s: &&super::Series| s.group == series.group;
    (
      chart.series[..i].iter().filter(peers).count(),
      chart.series.iter().filter(peers).count(),
    )
  };
  for point in 0..series.count {
    let span = match stack {
      Some(stack) => stack.spans.get(&(point as u16)).copied(),
      None => value(import, series, point as u16).map(|v| (0., v)),
    };
    let Some((start, v)) = span else {
      continue;
    };
    let zero = project(start);
    let zero = if snap && start != 0. {
      super::printer(zero)
    } else {
      zero
    };
    let Some(index) = data.category_slot(import, series, point) else {
      continue;
    };
    let Some(slot) = shared_chart::clustered_column_slot(
      index,
      slot_index,
      count,
      slot_count,
      f64::from(bar.category_space),
      -f64::from(bar.bar_space),
    ) else {
      continue;
    };
    let end = project(v);
    if (end - zero).abs() < f32::EPSILON {
      continue;
    }
    visit(
      point as u16,
      Bar {
        center: if horizontal {
          plot.bar_y(slot.center as f32, chart)
        } else {
          plot.left + plot.width * slot.center as f32
        },
        thickness: length * slot.width as f32,
        start: zero,
        end,
      },
    );
  }
}

// Excel centers the key on the worksheet grid. The extra pixel belongs
// to the whole frame. Divide its height by the row count only at paint.
fn side_legend_band(plot: [f32; 2], pitch: f32, rows: f32) -> (f32, f32) {
  let height = pitch * rows + 1.;
  let [top, bottom] = plot.map(f32::round);
  (((top + bottom - height) * 0.5).round(), height)
}

fn hinted_screen_width(paint: &mut Paint<'_>, text: &str, style: &super::TextStyle) -> f32 {
  paint
    .metrics
    .gdi_printer_text_extents_pt(text, style, OFFICE_WORKSHEET_FONT_DPI)
    .map_or_else(
      || screen_text_width(paint, text, style),
      |extent| extent.unpositioned_width_pt,
    )
}

fn screen_text_width(paint: &mut Paint<'_>, text: &str, style: &super::TextStyle) -> f32 {
  paint
    .metrics
    .gdi_device_character_advances_pt(text, style, OFFICE_WORKSHEET_FONT_DPI)
    .map_or_else(
      || paint.metrics.measure_text(text, style),
      |adv| adv.iter().sum(),
    )
}

fn side_legend_inset_px(chart: &super::Chart, em: f32) -> f32 {
  let markers_only = chart
    .series
    .iter()
    .all(|s| s.style.line.is_some_and(|l| l.line_style == 5));
  let sample = if markers_only {
    (em * 0.625).round()
  } else if chart.columns.is_some() {
    em
  } else {
    2. * (em - 1.)
  };
  sample + em - 1.
}

// Embedded keys round each design advance to the nearest screen pixel.
// The upward rounding of worksheet GDI text adds a pixel to each Arial
// digit at 26 ppem, widening both the key and the reserved plot margin.
pub(super) fn legend_advance_px(
  paint: &mut Paint<'_>,
  text: &str,
  style: &super::TextStyle,
) -> f32 {
  if let Some(line) = paint.metrics.shape_text(text, style) {
    line
      .glyphs
      .iter()
      .map(|g| (g.x_advance_em * g.font_size_pt / PIXEL).round())
      .sum()
  } else {
    (paint.metrics.measure_text(text, style) / PIXEL).round()
  }
}

// A BIFF automatic side key is sized on the worksheet screen grid, then
// printed in the smaller legend font. At a 26-pixel axis em, the symbol
// and side padding occupy 42 pixels. Seven through thirteen Arial digits
// increase the band by exactly 14 pixels per digit.
fn date_legend_width(
  paint: &mut Paint<'_>,
  data: &ChartData<'_>,
  ui_language: &str,
  labels: &mut [String],
  axis: &super::TextStyle,
  key: &super::TextStyle,
) -> (f32, f32) {
  let em = (axis.font_size_pt / PIXEL).round();
  let width = labels
    .iter()
    .enumerate()
    .map(|(index, name)| {
      // German Excel measures an unnamed series as "Reihe1" but prints
      // "Datenreihen1". An authored "Datenreihen1" gets its full width.
      if data.names[index].is_empty() && ui_language == "de-DE" {
        legend_advance_px(paint, &format!("Reihe{}", index + 1), axis)
      } else {
        legend_advance_px(paint, name, axis)
      }
    })
    .fold(0., f32::max);
  let available = width * PIXEL + 0.3 * axis.font_size_pt;
  for name in labels {
    if paint.metrics.measure_text(name, key) > available {
      *name = crate::pptx::chart::ellipsize_chart_line_by_width(name, available, |s| {
        paint.metrics.measure_text(s, key)
      });
    }
  }
  (width + em + (em * 0.625).round(), width)
}

fn draw_category_levels(
  paint: &mut Paint<'_>,
  levels: &shared_chart::ChartCategoryHierarchy,
  plot: Plot,
  zero: f32,
  pitch: f32,
  style: &super::TextStyle,
  pen: Option<(RgbColor, f32)>,
) {
  if let Some((color, width)) = pen {
    let depths = crate::pptx::chart::category_hierarchy_boundary_depths(levels, levels.point_count);
    for (i, depth) in depths.into_iter().enumerate() {
      if let Some(level) = depth {
        let x = plot.left + plot.step * i as f32;
        paint.line(
          (x, zero),
          (x, zero + pitch * (level + 1) as f32),
          width,
          color,
        );
      }
    }
  }
  for (i, level) in levels.levels.iter().enumerate() {
    let baseline = zero + 1.5 * style.font_size_pt + i as f32 * pitch;
    for group in &level.groups {
      let center = group.start_index as f32 + 0.5 * group.span as f32;
      paint.text(
        plot.left + center * plot.step,
        baseline,
        0.5,
        &group.text,
        style,
      );
    }
  }
}

fn draw_secondary_axis(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  plot: Plot,
  frame: CellRect,
  zoom: f32,
) {
  let chart = data.chart;
  let right = plot.left + plot.width;
  let Plot { top, bottom, .. } = plot;
  let CellRect {
    y_pt: y,
    height_pt: h,
    ..
  } = frame;
  if let Some(scale) = data.scales[1]
    && let Some(first) = chart.series.iter().find(|s| s.axis == 1)
  {
    let axis = &chart.axes[1];
    let fmt = super::axis_number_format(import, axis, first);
    let mut style = super::text_style(import, axis.font.or(chart.default_font));
    style.font_size_pt = super::printer(style.font_size_pt * zoom);
    let mut widest = 0f32;
    paint.line((right, top), (right, bottom), 0.25 * zoom, BLACK);
    if axis.labels_visible() {
      for tick in shared_chart::axis_tick_values(scale) {
        let label = shared_chart::format_chart_axis_number(tick, fmt);
        let at = plot.y(tick, scale);
        widest = widest.max(paint.metrics.measure_text(&label, &style));
        let length = if data.days.is_some() && axis.ticks.is_none() {
          -0.3 * style.font_size_pt
        } else {
          3. * zoom
        };
        paint.line((right, at), (right + length, at), 0.25 * zoom, BLACK);
        paint.text(
          right + 0.86 * style.font_size_pt,
          at + 0.32 * style.font_size_pt,
          0.,
          &label,
          &style,
        );
      }
    }
    if !axis.title.text.is_empty() {
      let mut label = super::text_style(import, axis.title.font.or(chart.default_font));
      label.font_size_pt = super::printer(label.font_size_pt * zoom);
      let rotation = crate::xlsx::text::cell_text_rotation_degrees(u32::from(axis.title.rotation))
        .unwrap_or_default();
      rotated(
        paint,
        (
          right + widest + 1.75 * label.font_size_pt,
          chart.plot.map_or((top + bottom) * 0.5, |p| {
            y + h * (p.y1 as f32 + p.y2 as f32 * 0.5) / 4000.
          }),
        ),
        rotation,
        0.5,
        &axis.title.text,
        &label,
      );
    }
  }
}

fn embedded_axis_style(
  chart: &super::Chart,
  import: &ExcelImport,
  screen: [f32; 2],
) -> super::TextStyle {
  let font = chart.axes[0].font.or(chart.default_font);
  let mut style = super::text_style(import, font);
  if let Some(basis) = chart.font_basis(font) {
    style.font_size_pt = scaled_size(basis, chart.plot_growth, screen);
  }
  style
}

// Excel measures an automatic column plot on the worksheet grid before
// selecting the printed ticks. At 10 pt Arial, a chart 397..426 pixels
// high can print half-unit ticks while reserving space for whole numbers.
fn column_interval_budgets(height: f32, em: f32, line: f32) -> [usize; 2] {
  use crate::pptx::chart::maximum_natural_line_increment_count as intervals;
  // Screen type is realized at integer ppem, with a one-dot gap. The
  // printed scale retains the fractional line. The outer bands are in
  // worksheet pixels, measured across Excel's 8, 10, 12 and 14 pt sizes.
  let screen_line = (line * em.round() / em.max(1.)).round() + 1.;
  [
    intervals(height - 75., screen_line),
    intervals(height - 59., line),
  ]
}

pub(super) fn column_intervals(
  chart: &super::Chart,
  import: &ExcelImport,
  host: ChartHost,
  metrics: &mut super::TextMetrics,
) -> Option<[usize; 2]> {
  let ChartHost::Embedded {
    screen_size: Some(screen),
    ..
  } = host
  else {
    return None;
  };
  if chart.plot.is_some()
    || chart.legend.is_some()
    || chart.layout.is_some()
    || chart.view.is_some()
    || chart.horizontal_bars()
    || chart.automatic_title
    || !chart.title.text.is_empty()
    || !chart.axes[0].title.text.is_empty()
    || !chart.horizontal.title.text.is_empty()
    || chart
      .series
      .iter()
      .any(|s| s.axis != 0 || s.columns.is_none())
  {
    return None;
  }
  let style = embedded_axis_style(chart, import, screen);
  let line = crate::pptx::chart::word_chart_natural_line_height(
    metrics.vertical_metrics_for_text("0", &style),
  );
  Some(column_interval_budgets(
    screen[1],
    style.font_size_pt / PIXEL,
    line / PIXEL,
  ))
}

pub(super) fn draw(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  frame: CellRect,
  host: ChartHost,
) {
  let chart = data.chart;
  let sheet = matches!(host, ChartHost::Sheet);
  let (screen_size, zoom) = match host {
    ChartHost::Sheet => (None, 1.),
    ChartHost::Embedded {
      screen_size, print, ..
    } => (screen_size, print.scale),
  };
  let Some(scale) = data.scales[0] else { return };
  let CellRect {
    x_pt: x,
    y_pt: y,
    width_pt: w,
    height_pt: h,
  } = frame;
  let screen = screen_size.unwrap_or([w / PIXEL / zoom, h / PIXEL / zoom]);
  let [sw, sh] = screen;
  if sw <= 0. || sh <= 0. {
    return;
  }
  let sx = w / sw;
  let sy = h / sh;
  let mut axis_style = if sheet {
    let mut style = data.axis_style.clone();
    if let Some(basis) = chart.font_basis(chart.default_font) {
      style.font_size_pt = sheet::font_size(basis, frame);
    }
    style
  } else {
    embedded_axis_style(chart, import, screen)
  };
  let size = axis_style.font_size_pt;
  let em = size / PIXEL;
  let axis = &chart.axes[0];
  let fmt = data.value_format(import);
  let embedded_scatter = !sheet && data.scatter.is_some();
  let levels = data
    .hierarchy
    .as_ref()
    .filter(|_| !sheet && chart.horizontal.labels_visible());
  let ticks = shared_chart::axis_tick_values(scale)
    .into_iter()
    .map(|t| (t, shared_chart::format_chart_axis_number(t, fmt)))
    .collect::<Vec<_>>();
  let auto_plot = data.column_label_scale.is_some();
  let axis_titles = !axis.title.text.is_empty() || !chart.horizontal.title.text.is_empty();
  let titled_scatter =
    embedded_scatter && axis_titles && chart.columns.is_none() && chart.plot.is_some();
  let title = if sheet {
    None
  } else {
    EmbeddedTitle::measure(paint, import, data, frame, screen, zoom)
  };
  let mut measure = |label: &str| {
    let width = if titled_scatter {
      hinted_screen_width(paint, label, &axis_style)
    } else if auto_plot || embedded_scatter || levels.is_some() {
      screen_text_width(paint, label, &axis_style)
    } else {
      paint.metrics.measure_text(label, &axis_style)
    };
    (width / PIXEL).round()
  };
  let label_width = if let Some(screen) = data.column_label_scale.filter(|&s| s != scale) {
    shared_chart::axis_tick_values(screen)
      .into_iter()
      .map(|v| measure(&shared_chart::format_chart_axis_number(v, fmt)))
      .fold(0., f32::max)
  } else {
    ticks
      .iter()
      .map(|(_, label)| measure(label))
      .fold(0., f32::max)
  };
  let scatter_layout = if titled_scatter {
    let endpoint = [data.categories.first(), data.categories.last()]
      .into_iter()
      .flatten()
      .map(|label| measure(label))
      .fold(0., f32::max);
    let descent = paint
      .metrics
      .gdi_printer_line_metrics("0", &axis_style, OFFICE_WORKSHEET_FONT_DPI)
      .map_or_else(|| (0.2 * em).round(), |(_, d)| d / PIXEL);
    ScatterLayout::measure(
      data,
      screen,
      em,
      label_width,
      endpoint,
      descent,
      title.as_ref(),
    )
  } else {
    None
  };
  let mut manual = if let Some(layout) = &scatter_layout {
    Some(layout.plot)
  } else if !sheet && chart.columns.is_some() {
    if axis_titles {
      ManualPlot::with_axis_titles(data, screen, label_width, em)
    } else {
      ManualPlot::embedded(chart, screen, label_width, em)
    }
  } else if !sheet && let Some(axis) = &data.scatter {
    ManualPlot::embedded(chart, screen, label_width, em).map(|mut layout| {
      // The left margin already includes the Y labels. A positive
      // crossing can use that margin before it moves into the plot.
      let crossing = axis.crossing(&chart.horizontal);
      let dx = (layout.edges[2] - layout.edges[0]) * crossing;
      layout.edges[0] -= dx.min(label_width + em.round());
      if !chart.horizontal.labels_visible() {
        // An unlabelled numeric axis leaves only half an endpoint
        // label above and below the scale, plus the top frame gap.
        layout.edges[0] -= (em * 0.25).floor();
        layout.edges[1] -= 1.;
        layout.edges[3] += 3.;
      }
      layout
    })
  } else {
    None
  };
  let mut category_style = if sheet || chart.horizontal.font.is_none() {
    axis_style.clone()
  } else {
    super::text_style(import, chart.horizontal.font)
  };
  let angle = chart.horizontal.label_rotation().unwrap_or_default();
  let rotated_labels =
    angle != 0. && chart.horizontal.labels_visible() && data.days.is_none() && !sheet;
  let mut caption_gap = 1.5 * size * zoom;
  if rotated_labels {
    let longest = data
      .categories
      .iter()
      .map(|s| paint.metrics.measure_text(s, &category_style))
      .fold(0., f32::max);
    let (sin, cos) = angle.abs().to_radians().sin_cos();
    let band = (longest * sin + category_style.font_size_pt * 1.5 * cos) / PIXEL;
    if let Some(layout) = &mut manual {
      layout.edges[3] -= band.round() - (1.5 * em).round();
    }
    caption_gap = band * sy;
  }
  category_style.font_size_pt = super::printer(category_style.font_size_pt * zoom);
  let key_font = manual
    .as_ref()
    .and(chart.legend_font.or(chart.unscaled_font));
  let mut key_style = if key_font.is_some() {
    super::text_style(import, key_font)
  } else {
    axis_style.clone()
  };
  if let Some(basis) = chart.font_basis(key_font) {
    key_style.font_size_pt = scaled_size(basis, chart.plot_growth, screen);
  }
  key_style.font_size_pt = (key_style.font_size_pt * 0.92 * 20.).floor() / 20.;
  let mut labels = data.series_labels(import);
  let fixed_key = (!sheet)
    .then(|| {
      // The title was included in the fitted plot. Do not reserve
      // its height twice when remapping the saved legend.
      super::classic::legend_frame(
        chart,
        super::super::ChartPrintScale(1.).frame(frame),
        Some(screen),
        0.,
        label_width * PIXEL,
        size,
        manual,
      )
    })
    .flatten();
  let vertical = fixed_key
    .is_some_and(|r| r.height_pt > key_style.font_size_pt * zoom * labels.len() as f32)
    || chart
      .legend
      .is_some_and(|l| l.flags.contains(olecfsdk::xls::ChartLegendFlags::VERTICAL));
  let auto_columns = !sheet && vertical && chart.columns.is_some() && manual.is_none();
  let scatter_key = embedded_scatter && vertical && manual.is_none() && fixed_key.is_none();
  let level_key = levels.is_some() && auto_columns && fixed_key.is_none();
  let key_em = key_style.font_size_pt / PIXEL;
  let date_legend = data.days.is_some() && auto_columns;
  let mixed_key = auto_columns
    && fixed_key.is_none()
    && data.secondary_scatter.is_none()
    && chart.series.iter().any(|s| s.columns.is_none());
  let (key_width, label_width_px) = if mixed_key {
    // A mixed legend reserves a line sample even on column entries.
    let label = labels
      .iter()
      .map(|s| screen_text_width(paint, s, &axis_style) / PIXEL)
      .fold(0., f32::max);
    let printed = labels
      .iter()
      .map(|s| paint.metrics.measure_text(s, &key_style))
      .fold(0., f32::max);
    (label + 3. * (em.round() - 1.), printed * zoom / sx)
  } else if date_legend {
    date_legend_width(
      paint,
      data,
      import.styles.output_ui_language(),
      &mut labels,
      &axis_style,
      &key_style,
    )
  } else if scatter_key || level_key {
    // An automatic side key reserves the screen advance at the axis
    // font, before Excel reduces the font for the printed legend.
    let label = labels
      .iter()
      .map(|t| screen_text_width(paint, t, &axis_style) / PIXEL)
      .fold(0., f32::max);
    let inset = if level_key {
      (1.625 * em).round()
    } else {
      side_legend_inset_px(chart, em.round())
    };
    (label + inset, label)
  } else if scatter_layout.is_some() && chart.legend.is_some() {
    let label = labels
      .iter()
      .map(|name| legend_advance_px(paint, name, &key_style))
      .fold(0., f32::max);
    let sample = if chart
      .series
      .iter()
      .any(|s| s.style.line.is_none_or(|l| l.line_style != 5))
    {
      19.2
    } else {
      9.6
    };
    (
      label + ((sample + 2.) / PIXEL).round() + key_em.round() + 1.5 / PIXEL,
      label,
    )
  } else if !sheet && chart.legend.is_some() {
    let label = labels
      .iter()
      .map(|name| paint.metrics.measure_text(name, &key_style))
      .fold(0., f32::max);
    let measured = label / PIXEL + 2. * key_em;
    let width = if manual.is_some() {
      measured.floor()
    } else {
      measured.ceil() + 1.
    };
    (width, label / PIXEL)
  } else {
    (0., 0.)
  };
  let category_pitch = (1.5 * em).round();
  // Excel reserves a rounded screen band for each parent. The rules
  // and baselines inside the band retain their fractional pitch.
  let extra_levels = levels.map_or(0., |h| h.levels.len().saturating_sub(1) as f32);
  let level_pitch = 1.85 * em;
  let category_band = category_pitch + extra_levels * (2.05 * em).round();
  // The date plot has a fixed 35-pixel outer margin across screen
  // sizes and fonts. The legend occupies its own adjacent strip.
  let dates_right = key_width + 35.;
  let dates = dates::Labels::measure(paint, import, data, &axis_style, sw - dates_right, sheet);
  let sheet_layout = sheet.then(|| {
    let tick_width = if dates.is_some() {
      ticks
        .iter()
        .map(|(_, t)| paint.metrics.measure_text(t, &axis_style))
        .fold(0., f32::max)
    } else {
      label_width * PIXEL
    };
    sheet::Layout::measure(
      paint,
      data,
      frame,
      &axis_style,
      tick_width,
      &key_style,
      &labels,
    )
  });
  let [left, top, right, bottom] = if let Some(layout) = &sheet_layout {
    layout.plot
  } else if let Some(layout) = &manual {
    let [l, t, r, b] = layout.edges;
    [x + l * sx, y + t * sy, x + r * sx, y + b * sy]
  } else if let Some(dates) = &dates {
    let inset = 30. + (em * 0.75).floor();
    let left = (30. + dates.extent[0]).max(label_width + 2. * em);
    let reserve = title.as_ref().map_or(0., |t| t.reserve);
    let above = if dates.position == 2 {
      dates.extent[1]
    } else {
      0.
    };
    [
      x + left * sx,
      y + (inset + reserve + above) * sy,
      x + w - dates_right * sx,
      y + h - (inset + dates.extent[1] - above) * sy,
    ]
  } else if auto_plot {
    // With no side key the trailing edge is fixed. The value labels
    // occupy a screen em of clearance plus the widest measured tick.
    let left = if axis.labels_visible() {
      26. + em.round() + label_width
    } else {
      27.
    };
    let inset = (em * 0.75 + 30.).round();
    let top = if axis.labels_visible() { inset } else { 27. };
    let band = if chart.horizontal.labels_visible() {
      category_pitch
    } else {
      0.
    };
    [
      x + left * sx,
      y + top * sy,
      x + w - 26. * sx,
      y + h - (inset + band) * sy,
    ]
  } else {
    let inset = (em * 0.75 + 30.).round();
    let reserve = title.as_ref().map_or(0., |t| t.reserve);
    let trailing = if data.scatter.is_some()
      && let Some(last) = data.categories.last()
    {
      // A scatter tick is centered on the right endpoint of the plot.
      let half_label = screen_text_width(paint, last, &axis_style) / (2. * PIXEL);
      let key_gap = if scatter_key {
        (key_em / 3.).round()
      } else {
        0.
      };
      30. + half_label.floor() + key_gap
    } else if mixed_key
      && chart.axes[1].labels_visible()
      && let Some(scale) = data.scales[1]
      && let Some(first) = chart.series.iter().find(|s| s.axis == 1)
    {
      // The secondary value axis needs a separate gutter before the key.
      let fmt = super::axis_number_format(import, &chart.axes[1], first);
      let right = shared_chart::axis_tick_values(scale)
        .into_iter()
        .map(|v| {
          screen_text_width(
            paint,
            &shared_chart::format_chart_axis_number(v, fmt),
            &axis_style,
          ) / PIXEL
        })
        .fold(0., f32::max);
      34. + em.round() + right
    } else if level_key {
      // The side legend keeps 34 dots outside the plot across font sizes.
      34.
    } else {
      (1.3 * em).round()
    };
    [
      x + (label_width + (2. * em).round()) * sx,
      y + (inset + reserve) * sy,
      x + w - (key_width + trailing) * sx,
      y + h - (inset + category_band) * sy,
    ]
  };
  let count = data.category_slots();
  let width = right - left;
  if count == 0 || width <= 0. || bottom <= top {
    return;
  }
  let plot = Plot {
    left,
    top,
    bottom,
    step: width / count as f32,
    width,
  };
  let hairline = Some((BLACK, 0.25));
  let value_pen = super::classic::line_pen(axis.line, hairline);
  let category_pen = super::classic::line_pen(chart.horizontal.line, hairline);
  if !sheet {
    embedded_frame(paint, chart, frame, zoom);
  }
  if sheet && let Some(background) = fill(chart.frame_fill, None) {
    rectangle(
      paint,
      [x, y, w, h],
      Some(background),
      super::frame_outline(chart),
    );
  }
  let plot_rect = [left, top, width, bottom - top];
  let implicit_plot =
    chart.plot_frame.is_none() && chart.plot_fill.is_none() && chart.plot.is_some();
  if let Some(brush) = chart
    .plot_brush
    .as_ref()
    .and_then(|b| super::area::gel_fill(import, b))
  {
    let [x, y, w, h] = plot_rect;
    paint.items.push(PageItem::Path(super::common::PathItem {
      bounds: super::super::common_rect(x, y, w, h),
      points: [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
        .map(|(x, y)| super::super::common_point(x, y))
        .to_vec(),
      commands: Vec::new(),
      closed: true,
      fill: brush,
      stroke: None,
    }));
  } else {
    rectangle(
      paint,
      plot_rect,
      fill(chart.plot_fill, (!implicit_plot).then_some(rgb(0xc0c0c0))),
      None,
    );
  }
  let zero = plot.y(0., scale);
  let cross = left
    + width
      * data.scatter.as_ref().map_or_else(
        || {
          data
            .secondary_scatter
            .as_ref()
            .map_or(0., |s| s.primary_crossing)
        },
        |axis| axis.crossing(&chart.horizontal),
      );
  let reverse = data
    .scatter
    .as_ref()
    .is_some_and(|axis| axis.scale.reversed);
  let direction = if reverse { 1. } else { -1. };
  axis_style.font_size_pt *= zoom;
  let f = axis_style.font_size_pt;
  // With no Tick record the Excel 5 default is an inward tick.
  let tick_length = |axis: &super::Axis| {
    if (chart.biff5 || sheet && dates.is_some()) && axis.ticks.is_none() {
      -0.3 * f
    } else if scatter_layout.is_some() {
      0.3 * f
    } else {
      3. * zoom
    }
  };
  let snap_grid =
    mixed_key || sheet || auto_plot || manual.is_some() || dates.is_some() || levels.is_some();
  if snap_grid || data.scatter.is_some() {
    axis_style.font_size_pt = super::printer(f);
  }
  for (tick, label) in ticks {
    let at = plot.y(tick, scale);
    // Gridlines and ticks are snapped to the printer between the exact
    // endpoints of the plot. The crossing axis owns its own stroke.
    let at = if snap_grid && at > top && at < bottom {
      super::printer(at)
    } else {
      at
    };
    if at != zero
      && let Some(grid) = axis.gridlines.filter(|l| l.line_style != 5)
    {
      paint.line(
        (left, at),
        (right, at),
        line_weight(grid.weight) * zoom,
        rgb(grid.color_rgb),
      );
    }
    if let Some((color, weight)) = value_pen {
      paint.line(
        (cross, at),
        (cross + direction * tick_length(axis), at),
        weight * zoom,
        color,
      );
    }
    if axis.labels_visible() && !(sheet && data.scatter.is_some() && axis.deleted()) {
      paint.text(
        cross + direction * 0.86 * f,
        at + if dates.is_some() || scatter_layout.is_some() {
          0.33
        } else {
          0.32
        } * f,
        if reverse { 0. } else { 1. },
        &label,
        &axis_style,
      );
    }
  }
  if let Some((color, weight)) = outline(chart.plot_frame, 1.)
    && !implicit_plot
  {
    rectangle(paint, plot_rect, None, Some((color, weight * zoom)));
  }
  if let Some((color, weight)) = value_pen {
    paint.line((cross, top), (cross, bottom), weight * zoom, color);
  }
  if let Some((color, weight)) = category_pen {
    paint.line((left, zero), (right, zero), weight * zoom, color);
  }
  if let Some(dates) = &dates {
    dates.draw(paint, plot, zero, &axis_style, zoom);
  } else if let Some(levels) = levels {
    draw_category_levels(
      paint,
      levels,
      plot,
      zero,
      level_pitch * sy,
      &category_style,
      category_pen.map(|(c, w)| (c, w * zoom)),
    );
  } else {
    let ticks = data.horizontal_ticks(plot, count);
    let tick_count = ticks.len();
    for (j, at) in ticks.enumerate() {
      let at = if snap_grid && j > 0 && j + 1 < tick_count {
        super::printer(at)
      } else {
        at
      };
      if let Some((color, weight)) = category_pen {
        paint.line(
          (at, zero),
          (at, zero + tick_length(&chart.horizontal)),
          weight * zoom,
          color,
        );
      }
      if !sheet
        && chart.horizontal.labels_visible()
        && let Some(label) = data.categories.get(j)
      {
        let x = data.label_x(plot, j);
        if rotated_labels {
          let em = category_style.font_size_pt;
          rotated(
            paint,
            (x - angle.to_radians().sin() * 0.36 * em, zero + 0.67 * em),
            angle,
            if angle < 0. { 1. } else { 0. },
            label,
            &category_style,
          );
        } else {
          let offset = if scatter_layout.is_some() { 1.52 } else { 1.5 };
          paint.text(x, zero + offset * f, 0.5, label, &category_style);
        }
      }
    }
  }
  draw_secondary_axis(paint, import, data, plot, frame, zoom);
  if let Some(layout) = &sheet_layout {
    layout.captions(paint, import, data, plot, &axis_style);
  } else {
    if axis_titles {
      let labels = if data.categories.iter().any(|s| !s.is_empty()) {
        caption_gap
      } else {
        0.
      };
      let center = (left + right) * 0.5;
      let mid = (top + bottom) * 0.5;
      for (horizontal, caption, (cx, cy)) in [
        (
          false,
          &axis.title,
          (
            (left
              - if rotated_labels {
                3. * f
              } else {
                label_width * sx + 2.85 * f
              })
            .max(x + 1.45 * f),
            mid + 0.25 * f,
          ),
        ),
        (
          true,
          &chart.horizontal.title,
          (center + 0.125 * f, bottom + labels + 2.1 * f),
        ),
      ] {
        if caption.text.is_empty() {
          continue;
        }
        let mut style = axis_style.clone();
        if let Some(font) = caption.font {
          style = super::text_style(import, Some(font));
          if let Some(basis) = chart.font_basis(Some(font)) {
            style.font_size_pt = scaled_size(basis, chart.plot_growth, screen);
          }
          style.font_size_pt = super::printer(style.font_size_pt * zoom);
        }
        let angle = crate::xlsx::text::cell_text_rotation_degrees(u32::from(caption.rotation))
          .unwrap_or_default();
        let position = caption
          .position
          .filter(|p| p.top_left_mode == 2 && p.bottom_right_mode == 2);
        let point = match (position, &scatter_layout) {
          (Some(pos), Some(layout)) => layout.caption(
            frame,
            horizontal,
            pos,
            paint.metrics.measure_text(&caption.text, &style),
            style.font_size_pt,
          ),
          (Some(p), None) => (cx + p.x1 as f32 * w / 4000., cy + p.y1 as f32 * h / 4000.),
          _ => (cx, cy),
        };
        rotated(paint, point, angle, 0.5, &caption.text, &style);
      }
    }
    if let Some(title) = title {
      title.draw(paint, import, &chart.title);
    }
  }
  let rows = labels.len().max(1) as f32;
  let (key_y, key_h_px) = if auto_columns || scatter_key {
    let (top_px, height) =
      side_legend_band([(top - y) / sy, (bottom - y) / sy], category_pitch, rows);
    (y + top_px * sy, height)
  } else {
    let height = (if manual.is_some() { 5. / 3. } else { 1.8 } * key_em).round() * rows;
    ((top + bottom - height * sy) * 0.5, height)
  };
  let key_h = key_h_px * sy;
  let outer_gap = if scatter_key || level_key {
    10.
  } else {
    (0.5 * key_em).round()
  };
  let (key_x, key_y) = manual
    .as_ref()
    .and_then(|layout| layout.legend_origin(chart, key_width, key_h_px))
    .map_or((x + w - (key_width + outer_gap) * sx, key_y), |[l, t]| {
      (x + l * sx, y + t * sy)
    });
  let [key_x, key_y, key_w, key_h] = fixed_key.map_or([key_x, key_y, key_width * sx, key_h], |r| {
    [r.x_pt, r.y_pt, r.width_pt, r.height_pt]
  });
  let row = key_h / rows;
  let sample = if mixed_key {
    19.2
  } else if data.secondary_scatter.is_some() {
    2. * key_style.font_size_pt
  } else {
    0.5 * key_style.font_size_pt
  } * zoom;
  let fixed_start = (fixed_key.is_some() || mixed_key).then(|| {
    key_x
      + 0.5 * (key_w - label_width_px * sx - sample - 0.22 * key_style.font_size_pt * zoom).max(0.)
  });
  key_style.font_size_pt *= zoom;
  if manual.is_some() || auto_columns {
    key_style.font_size_pt = super::printer(key_style.font_size_pt);
  }
  if chart.legend.is_some() && !sheet {
    rectangle(
      paint,
      [key_x, key_y, key_w, key_h],
      fill(chart.legend_fill, Some(rgb(0xffffff))),
      super::classic::line_pen(chart.legend_frame, hairline).map(|(c, w)| (c, w * zoom)),
    );
  }
  stock::draw(paint, import, data, plot, zoom);
  // Excel paints columns before lines, with primary before secondary
  // within each family. The automatic key follows the same order.
  let order = mixed_key.then(|| {
    let mut indices: Vec<_> = (0..chart.series.len()).collect();
    indices.sort_by_key(|&i| {
      let s = &chart.series[i];
      (s.columns.is_none(), s.axis)
    });
    indices
  });
  for position in 0..chart.series.len() {
    let i = order.as_ref().map_or(position, |indices| indices[position]);
    let series = &chart.series[i];
    if series.columns.is_none() {
      let trace = TraceStyle::new(import, series, i);
      draw_trace(
        paint,
        import,
        data,
        plot,
        i,
        TraceLabels::Axis(&axis_style, zoom),
        trace,
      );
      if !sheet && chart.legend.is_some() {
        let mid = key_y + (data.legend_slot(position, vertical) as f32 + 0.5) * row;
        let (start, sample, gap) = if scatter_key || scatter_layout.is_some() {
          trace.legend_sample(key_x, key_w, label_width_px * sx, sx, zoom)
        } else if let Some(start) = fixed_start {
          (start, sample, 0.22 * key_style.font_size_pt)
        } else {
          (key_x + 5. * sx, key_style.font_size_pt, 2. * sx)
        };
        let end = start + sample;
        if let Some((color, weight)) = trace.line {
          paint.line((start, mid), (end, mid), weight * zoom, color);
        }
        paint.draw_marker(
          trace.marker,
          ((start + end) * 0.5, mid),
          if scatter_key || scatter_layout.is_some() || mixed_key {
            5.
          } else {
            4.
          },
          trace.marker_width,
          zoom,
        );
        paint.text(
          end + gap,
          mid + 0.32 * key_style.font_size_pt,
          0.,
          &labels[i],
          &key_style,
        );
      }
      continue;
    }
    let palette = import
      .styles
      .binary_shape_color(0x08000000 | (24 + series.plot_order.map_or(i as u32, u32::from) % 32));
    let color = fill(series.style.area, palette);
    let stroke = outline(series.style.line, 1.).map(|(color, width)| (color, width * zoom));
    for_each_bar(import, data, plot, i, snap_grid, |_, bar| {
      rectangle(
        paint,
        bar.bounds(chart.horizontal_bars(), snap_grid),
        color,
        stroke,
      );
    });
    if chart.legend.is_some() && !sheet {
      let center = key_y + (data.legend_slot(position, vertical) as f32 + 0.5) * row;
      let f = key_style.font_size_pt;
      let start = if let Some(start) = fixed_start {
        start
      } else if date_legend && labels[i].ends_with('…') {
        key_x + (key_em + 1.).round() * sx
      } else if auto_columns {
        key_x + ((key_width - label_width_px - 0.72 * key_em) * 0.5).round() * sx
      } else {
        key_x + 5. * sx + 0.63 * f
      };
      let sample = if fixed_start.is_some() {
        sample
      } else {
        0.5 * f
      };
      rectangle(
        paint,
        [start, center - 0.25 * f, sample, 0.5 * f],
        color,
        stroke,
      );
      paint.text(
        start + sample + 0.22 * f,
        center
          + if manual.is_some() || auto_columns {
            0.32
          } else {
            0.4
          } * f,
        0.,
        &labels[i],
        &key_style,
      );
    }
  }
  if chart.legend.is_some()
    && let Some(layout) = &sheet_layout
  {
    layout.legend(paint, import, data, key_style, &labels);
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn automatic_columns_measure_labels_before_rescaling_the_printed_axis() {
    for (points, print, screen) in [(8., 329., 350.), (10., 397., 427.), (12., 464., 493.)] {
      let em = points / PIXEL;
      let budgets = |height| column_interval_budgets(height, em, em * 2355. / 2048.);
      assert_eq!(budgets(print - 1.)[1], 8);
      assert_eq!(budgets(print)[1], 9);
      assert_eq!(budgets(screen - 1.)[0], 8);
      assert_eq!(budgets(screen)[0], 9);
    }
  }

  #[test]
  fn horizontal_stacks_share_an_edge_and_start_at_the_bottom() {
    let plot = Plot {
      left: 12.,
      top: 10.,
      bottom: 90.,
      width: 100.,
      step: 50.,
    };
    let chart = super::super::Chart::default();
    let center = plot.bar_y(0.25, &chart);
    assert_eq!(center, 70.);
    let first = Bar {
      center,
      start: 12.,
      end: 33.33,
      thickness: 20.,
    };
    let second = Bar {
      start: super::super::printer(first.end),
      end: 80.,
      ..first
    };
    let [x, y, w, h] = first.bounds(true, true);
    assert!((y - 60.).abs() < 0.07 && (h - 20.).abs() < 0.13);
    assert_eq!(x + w, second.bounds(true, true)[0]);
    assert_eq!(first.bounds(false, false), [60., 12., 20., first.end - 12.]);
  }

  #[test]
  fn scatter_tick_bands_follow_the_hinted_descent() {
    assert_eq!(ScatterLayout::tick_bands(24., 6.), [21., 37.]);
    assert_eq!(ScatterLayout::tick_bands(25., 5.), [20., 36.]);
    assert_eq!(ScatterLayout::tick_bands(32., 7.), [27., 46.]);
  }

  #[test]
  fn manual_scatter_bounds_clip_the_segment_without_pinning_markers() {
    let plot = Plot {
      left: 10.,
      top: 20.,
      width: 100.,
      bottom: 80.,
      step: 10.,
    };
    let scale = crate::render::chart::LinearAxisScale {
      minimum: 50.,
      maximum: 150.,
      major_unit: 10.,
      logarithmic_base: None,
      reversed: false,
    };
    let point = |y| TracePoint::scatter(plot, 100., y, scale, scale).unwrap();
    let low = point(0.);
    let high = point(200.);
    assert!(!low.inside && !high.inside);
    assert!(point(50.).inside && point(150.).inside);
    assert_eq!(low.segment(high, plot), Some(((60., 80.), (60., 20.))));
    assert_eq!(low.segment(point(20.), plot), None);
  }

  #[test]
  fn automatic_side_legend_rounds_its_frame_once() {
    assert_eq!(side_legend_band([50., 710.], 40., 3.), (320., 121.));
    assert_eq!(side_legend_band([49., 713.], 39., 3.), (322., 118.));
  }

  #[test]
  fn embedded_plot_keeps_tick_bands_and_remaps_the_legend_center() {
    use olecfsdk::xls::{ChartLegendFlags, ChartLegendRecord, ChartPositionRecord};
    // Excel exports of the same 1236 x 822 host with Pos and AxisParent
    // changed independently. Anchors remain in the unpaginated chart.
    let mut chart = super::super::Chart {
      plot: Some(ChartPositionRecord {
        top_left_mode: 2,
        bottom_right_mode: 2,
        x1: 263,
        y1: 99,
        x2: 3444,
        y2: 3802,
      }),
      saved_plot: Some([525, 209, 3179, 3383]),
      legend: Some(ChartLegendRecord {
        x: 3632,
        y: 1791,
        width: 289,
        height: 209,
        legend_type: 7,
        spacing: 1,
        flags: ChartLegendFlags::VERTICAL | ChartLegendFlags::AUTO_SERIES,
      }),
      legend_position: Some(ChartPositionRecord {
        top_left_mode: 5,
        bottom_right_mode: 2,
        x1: 3633,
        y1: 1790,
        x2: 0,
        y2: 0,
      }),
      ..Default::default()
    };
    let grid = |chart: &super::super::Chart| {
      ManualPlot::embedded(chart, [1236., 822.], 59., 10. / PIXEL).unwrap()
    };
    let layout = grid(&chart);
    assert_eq!(layout.edges, [177., 54., 1137., 728.]);
    assert_eq!(layout.legend_origin(&chart, 94., 41.), Some([1114., 370.]));
    chart.saved_plot.as_mut().unwrap()[2] -= 400;
    assert_eq!(grid(&chart).edges, layout.edges);
    assert_eq!(layout.legend_origin(&chart, 94., 41.), Some([1134., 370.]));
    let pos = chart.plot.as_mut().unwrap();
    pos.x1 = 0;
    pos.y1 = 0;
    pos.x2 = 4000;
    pos.y2 = 4000;
    assert_eq!(grid(&chart).edges, [97., 34., 1226., 748.]);
  }

  #[test]
  fn chart_font_scaling_rounds_the_inclusive_screen_extent_to_twips() {
    let mut basis = olecfsdk::xls::ChartFontBasisRecord {
      x_basis: 1000,
      y_basis: 5985,
      height_basis: 240,
      scale: 0,
      font_index: 0,
    };
    assert_eq!(scaled_size(&basis, None, [1235., 794.]), 11.75);
    basis.y_basis += 1;
    assert_eq!(scaled_size(&basis, None, [1235., 794.]), 11.5);
    basis.y_basis = 5981;
    assert_eq!(scaled_size(&basis, None, [1235., 810.]), 11.75);
    basis.y_basis -= 1;
    assert_eq!(scaled_size(&basis, None, [1235., 810.]), 12.);
  }

  #[test]
  fn font_basis_uses_both_dimensions_and_conditional_size_limits() {
    let mut basis = olecfsdk::xls::ChartFontBasisRecord {
      x_basis: 7020,
      y_basis: 4395,
      height_basis: 200,
      scale: 1,
      font_index: 6,
    };
    for (size, expected) in [
      ([956., 606.], 10.),
      ([796., 606.], 8.25),
      ([636., 606.], 8.),
      ([956., 538.], 8.75),
      ([1116., 708.], 11.75),
    ] {
      assert_eq!(scaled_size(&basis, None, size), expected);
    }
    let growth = Some(olecfsdk::xls::ChartPlotGrowthRecord {
      horizontal_growth: 32768,
      vertical_growth: 65536,
    });
    assert_eq!(scaled_size(&basis, growth, [956., 606.]), 5.);
    basis.scale = 0;
    assert_eq!(scaled_size(&basis, growth, [956., 606.]), 10.);
  }
}
