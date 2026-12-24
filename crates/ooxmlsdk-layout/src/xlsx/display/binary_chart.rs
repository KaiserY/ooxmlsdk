//! Excel's legacy chart layout, including the data table band.
mod area;
mod cartesian;
mod classic;
mod error_bars;
mod pie;
mod volume;
use olecfsdk::xls::{ChartBarFlags, ChartDatFlags, ChartValueRangeFlags as ScaleFlags};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart::MarkerStyleValues;
pub(super) use pie::pie_3d_frame_style;
use std::collections::HashMap;

use super::{
  CellAddress, CellRect, ExcelImport, LineItem, LineItemKind, PageItem, RgbColor, TextMetrics,
  TextStyle, WORKSHEET_MINIMUM_LEADING_MARGIN_PT, common, common_rgb, shared_chart,
};
use crate::pptx::chart::{
  ExcelChartPrintSamples, WorksheetChartPrint, axis_value_ratio, chart_marker_geometry,
  push_chart_text_at_baseline,
};
use crate::render::chart::{ExcelAxisBounds, LinearAxisScale, format_chart_number};
use crate::units::quantize_points_to_office_print_grid as printer;
use crate::xlsx::legacy::chart::{Axis, Caption, Chart, GelFill, Overlay, Series};
use crate::xlsx::worksheet::CalcCell;

const MARKER_DOT_PT: f32 = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
const BLACK: RgbColor = RgbColor { r: 0, g: 0, b: 0 };

fn rgb(value: u32) -> RgbColor {
  let [r, g, b, _] = value.to_le_bytes();
  RgbColor { r, g, b }
}

fn series_color(
  import: &ExcelImport,
  series: &Series,
  automatic: Option<RgbColor>,
) -> Option<RgbColor> {
  if let Some(GelFill::Solid(rgb)) = series.style.fill
    && let Some(color) = import.styles.binary_shape_color(rgb)
  {
    return Some(color);
  }
  cartesian::fill(series.style.area, automatic)
}

fn frame_outline(chart: &Chart) -> Option<(RgbColor, f32)> {
  if chart.layout.is_some() {
    Some((super::XLSX_CLASSIC_CHART_BORDER, 0.75))
  } else {
    cartesian::outline(chart.frame, 0.5)
  }
}

fn line_weight(weight: i16) -> f32 {
  match weight {
    -1 => 0.25,
    0 => 1.,
    1 => 2.,
    _ => 3.,
  }
}

fn linked_cell<'a>(
  import: &'a ExcelImport,
  series: &Series,
  link: usize,
  point: u16,
) -> Option<Option<&'a CalcCell>> {
  linked_range_cell(import, series.links[link].source?, point)
}

fn linked_number_format<'a>(
  import: &'a ExcelImport,
  series: &Series,
  link: usize,
  point: u16,
  explicit: Option<u16>,
) -> Option<&'a str> {
  if let Some(id) = explicit.or(series.links[link].number_format) {
    return import.styles.number_format_code(id.into());
  }
  let cell = linked_cell(import, series, link, point)??;
  import.styles.binary_chart_source_format(cell.style_index)
}

fn linked_range_cell(
  import: &ExcelImport,
  (index, range): (u16, crate::xlsx::worksheet::CellRange),
  point: u16,
) -> Option<Option<&CalcCell>> {
  let sheet = import
    .sheets
    .iter()
    .find(|s| s.workbook_index == usize::from(index))?;
  let width = range.end.col - range.start.col + 1;
  let address = CellAddress {
    row: range.start.row + u32::from(point) / width,
    col: range.start.col + u32::from(point) % width,
  };
  (address.row <= range.end.row).then(|| sheet.cell_at(address))
}

fn numeric_cell(cell: Option<&CalcCell>) -> Option<f64> {
  cell?
    .cached_value
    .as_deref()?
    .parse()
    .ok()
    .filter(|v: &f64| v.is_finite())
}

fn value(import: &ExcelImport, series: &Series, point: u16) -> Option<f64> {
  if let Some(cell) = linked_cell(import, series, 1, point) {
    // An empty string from a formula still has a numeric observation in
    // SIIndex. A genuinely blank cell obeys the ShtProps missing-data mode.
    if cell.is_some_and(|c| c.cached_value.as_deref() == Some(""))
      && series.values.get(&point) == Some(&0.)
    {
      return Some(0.);
    }
    numeric_cell(cell)
  } else {
    series.values.get(&point).copied()
  }
}

fn scatter_x(import: &ExcelImport, series: &Series, point: u16) -> Option<f64> {
  if let Some(cell) = linked_cell(import, series, 2, point) {
    return numeric_cell(cell);
  }
  if series.categories.is_empty() {
    return Some(f64::from(point) + 1.);
  }
  series
    .categories
    .get(&point)?
    .parse()
    .ok()
    .filter(|v: &f64| v.is_finite())
}

struct ScatterAxis {
  scale: LinearAxisScale,
  ticks: Vec<f64>,
}

impl ScatterAxis {
  fn new(chart: &Chart, import: &ExcelImport, group: usize) -> Option<Self> {
    let axis = if group == 0 {
      &chart.horizontal
    } else {
      chart.secondary_horizontal.as_ref()?
    };
    let values = chart
      .series
      .iter()
      .filter(|s| s.scatter && s.axis == group)
      .flat_map(|s| (0..s.count).filter_map(move |point| scatter_x(import, s, point as u16)));
    let scale = scale(axis, values, true)?;
    Some(Self {
      scale,
      ticks: shared_chart::axis_tick_values(scale),
    })
  }

  fn categories(slots: usize) -> Self {
    Self {
      scale: LinearAxisScale {
        minimum: 0.5,
        maximum: slots as f64 + 0.5,
        major_unit: 1.,
        logarithmic_base: None,
        reversed: false,
      },
      ticks: Vec::new(),
    }
  }

  fn x(&self, plot: Plot, value: f64) -> f32 {
    plot.left + plot.width * self.ratio(value)
  }
  fn crossing(&self, axis: &Axis) -> f32 {
    let mut value = 0.;
    if let Some(range) = axis.scale {
      if range.flags.contains(ScaleFlags::MAXIMUM_CROSS) {
        value = self.scale.maximum;
      } else if !range.flags.contains(ScaleFlags::AUTO_CROSS)
        && f64::from_bits(range.cross_value_bits).is_finite()
      {
        value = f64::from_bits(range.cross_value_bits);
      }
    }
    self.ratio(value)
  }
  fn ratio(&self, value: f64) -> f32 {
    let fraction = axis_value_ratio(value, self.scale) as f32;
    if self.scale.reversed {
      1. - fraction
    } else {
      fraction
    }
  }
}

struct SecondaryScatter {
  axis: ScatterAxis,
  category_slots: usize,
  primary_crossing: f32,
}

impl SecondaryScatter {
  fn new(chart: &Chart, import: &ExcelImport) -> Option<Self> {
    let axis = chart.secondary_horizontal.as_ref()?;
    let count = chart
      .series
      .iter()
      .filter(|s| s.axis == 0)
      .map(|s| s.count)
      .max()?;
    if axis.ticks.is_none()
      && axis.line.is_some_and(|l| l.line_style == 5)
      && chart.between_categories()
    {
      // Without a visible secondary X axis Excel plots the XY points
      // on one-based category centers. Negative X still moves the zero
      // crossing of the primary axis, even outside the visible slots.
      let xs = chart
        .series
        .iter()
        .filter(|s| s.axis == 1 && s.scatter)
        .flat_map(|s| (0..s.count).filter_map(move |i| scatter_x(import, s, i as u16)));
      let (lo, hi) = shared_chart::linear_axis_source_extent(xs).unwrap_or_default();
      return Some(Self::on_categories(count, lo, hi));
    }
    Some(Self {
      axis: ScatterAxis::new(chart, import, 1)?,
      category_slots: count,
      primary_crossing: 0.,
    })
  }

  fn on_categories(count: usize, lo: f64, hi: f64) -> Self {
    // The inferred slots have the same 16-bit domain as Series.cCat.
    // A floating-point X coordinate must not determine an unbounded tick count.
    let slots = count.max(usize::from(hi.ceil() as u16)).max(1);
    let span = slots as f64;
    let before = (-lo).max(0.);
    Self {
      category_slots: slots,
      primary_crossing: (before / (before + span + 1.)) as f32,
      axis: ScatterAxis::categories(slots),
    }
  }
}

// Text categories and series names can look numeric. Parsing a label
// without checking its BIFF type would discard leading zeros.
fn label_number(cell: &CalcCell) -> Option<f64> {
  if matches!(cell.data_type, None | Some(super::x::CellValues::Number)) {
    cell.display_text.parse().ok()
  } else {
    None
  }
}

fn category(import: &ExcelImport, series: &Series, point: u16) -> String {
  let code = series.links[2]
    .number_format
    .and_then(|id| import.styles.number_format_code(id.into()));
  category_label(import, series, point, code)
}

fn category_labels(
  import: &ExcelImport,
  series: &Series,
  count: usize,
  code: Option<&str>,
) -> shared_chart::IndexedCategoryLabels {
  let Some(grid) = series.category_grid else {
    return shared_chart::IndexedCategoryLabels {
      flat: (0..count)
        .map(|point| category_label(import, series, point as u16, code))
        .collect(),
      hierarchy: None,
    };
  };
  // Format the source cells before combining sparse parent labels.
  let levels = (0..grid.levels)
    .rev()
    .map(|level| {
      let mut labels = (0..series.count)
        .map(|point| {
          let cell = grid.index(series.count, point, level);
          Some(category_label(import, series, cell, code))
        })
        .collect::<Vec<_>>();
      labels.resize(count, None);
      labels
    })
    .collect::<Vec<_>>();
  shared_chart::grouped_category_labels(&levels, count)
}

fn category_label(import: &ExcelImport, series: &Series, point: u16, code: Option<&str>) -> String {
  if let Some(cell) = linked_cell(import, series, 2, point) {
    let Some(cell) = cell else {
      return String::new();
    };
    if let Some(number) = label_number(cell) {
      return format_chart_number(
        number,
        code.or_else(|| import.styles.binary_chart_source_format(cell.style_index)),
      );
    }
    return cell.display_text.clone();
  }
  series.categories.get(&point).cloned().unwrap_or_else(|| {
    if series.links[2].source.is_some() {
      String::new()
    } else {
      (u32::from(point) + 1).to_string()
    }
  })
}

fn name<'a>(import: &'a ExcelImport, series: &'a Series) -> &'a str {
  let Some(cell) = linked_cell(import, series, 0, 0).flatten() else {
    return &series.name;
  };
  // A numeric name link can be a date serial. SerText holds the
  // formatted legend caption saved by Excel.
  if !series.name.is_empty() && label_number(cell).is_some() {
    &series.name
  } else {
    &cell.display_text
  }
}

fn table_label(value: f64, code: Option<&str>, step: f32, size: f32) -> String {
  let code = code.filter(|f| !shared_chart::is_general_chart_number_format(f));
  let mut label = format_chart_number(value, code);
  let characters = step / (size * 0.5);
  let capacity = (characters.floor() as usize).max(1);
  if code.is_none() && label.len() > capacity && value.abs() >= 1. {
    return format_chart_number(value, Some("0E+00"));
  }
  // Excel clips fixed-format strings at whole characters. The percent
  // glyph needs more room than an average digit even after the decimal.
  let max_chars = if label.ends_with('%') {
    (characters - 0.25).floor() as usize
  } else {
    capacity
  };
  if let Some((offset, _)) = label.char_indices().nth(max_chars) {
    label.truncate(offset);
  }
  label
}

fn axis_bounds(axis: &Axis) -> ExcelAxisBounds {
  axis
    .scale
    .map(|range| {
      let read = |flag, bits| {
        (!range.flags.contains(flag))
          .then_some(f64::from_bits(bits))
          .filter(|v| v.is_finite())
      };
      ExcelAxisBounds {
        minimum: read(ScaleFlags::AUTO_MINIMUM, range.minimum_bits),
        maximum: read(ScaleFlags::AUTO_MAXIMUM, range.maximum_bits),
        major_unit: read(ScaleFlags::AUTO_MAJOR, range.major_unit_bits),
        reversed: range.flags.contains(ScaleFlags::REVERSED),
      }
    })
    .unwrap_or_default()
}

// With one fixed bound and no observations Excel starts a unit interval
// at that bound. A positive lower bound instead supplies its own span.
fn empty_scale(bounds: ExcelAxisBounds) -> Option<LinearAxisScale> {
  let (values, padding) = match (bounds.minimum, bounds.maximum) {
    // At a span of one sixth or more Excel includes the origin.
    (None, Some(max)) if (1.0..=6.0).contains(&max) => ([0., max], 0.05),
    (None, Some(max)) => ([max - 1., max], 0.05),
    (Some(min), None) => ([min, min + if min > 0. { min } else { 1. }], 0.),
    (Some(min), Some(max)) => ([min, max], 0.),
    _ => return shared_chart::excel_linear_scale([], bounds, 10, 0.05, 0.),
  };
  shared_chart::excel_linear_scale(values, bounds, 10, padding, 0.5)
}

fn scale(axis: &Axis, series: impl Iterator<Item = f64>, scatter: bool) -> Option<LinearAxisScale> {
  let bounds = axis_bounds(axis);
  if !scatter {
    return shared_chart::excel_linear_scale(series, bounds, 10, 0.05, 0.5);
  }
  // Scatter padding applies to the observed span on both axes. A single
  // nonzero coordinate still spans to zero. Repeated zero uses a bare
  // unit interval with ten divisions, without endpoint padding.
  let Some((mut low, mut high)) = shared_chart::linear_axis_source_extent(series) else {
    return empty_scale(bounds);
  };
  let mut padding = 0.05;
  if low == high && bounds.minimum.is_none() && bounds.maximum.is_none() {
    if low == 0. {
      high = 1.;
      padding = 0.;
    } else {
      low = low.min(0.);
      high = high.max(0.);
    }
  }
  let mut scale = shared_chart::excel_linear_scale([low, high], bounds, 10, padding, 0.)?;
  // An authored upper endpoint anchors the tick lattice even when the
  // automatic lower endpoint would otherwise snap to zero.
  if scale.minimum == 0.
    && bounds.minimum.is_none()
    && let (Some(max), Some(step)) = (bounds.maximum, bounds.major_unit)
    && step > 0.
    && max > 0.
  {
    scale.minimum = max - (max / step).ceil() * step;
  }
  Some(scale)
}

fn axis_number_format<'a>(import: &'a ExcelImport, axis: &Axis, first: &Series) -> Option<&'a str> {
  // Excel takes the first source cell, even for a mixed-format series.
  linked_number_format(import, first, 1, 0, axis.number_format)
}

fn text_style(import: &ExcelImport, id: Option<u16>) -> TextStyle {
  let mut text = import.styles.indexed_text_style(id.map(u32::from));
  let theme = import.styles.default_drawing_text_style();
  // Charts resolve unavailable authored fonts through the drawing theme,
  // independently of worksheet GDI substitution.
  if id
    .and_then(|id| import.styles.font_records.get(usize::from(id)))
    .is_some_and(|f| f.binary_substitution.is_some())
  {
    text.font_family = theme.font_family;
  }
  text.east_asia_font_family = theme.east_asia_font_family;
  text.wordprocessingml_font_slots = true;
  text.spreadsheet_chart_east_asia_glyph_fallback = true;
  text
}

struct Paint<'a> {
  items: Vec<PageItem>,
  metrics: &'a mut TextMetrics,
}

impl Paint<'_> {
  fn caption(&mut self, import: &ExcelImport, caption: &Caption, x: f32, y: f32) {
    self.scaled_caption(import, caption, x, y, 1.);
  }

  fn scaled_caption(
    &mut self,
    import: &ExcelImport,
    caption: &Caption,
    x: f32,
    y: f32,
    scale: f32,
  ) {
    let runs = self.caption_runs(import, caption, scale);
    let left = x - runs.iter().map(|r| r.2).sum::<f32>() * 0.5;
    self.paint_caption_runs(runs, left, y);
  }

  fn caption_runs<'c>(
    &mut self,
    import: &ExcelImport,
    caption: &'c Caption,
    scale: f32,
  ) -> Vec<(&'c str, TextStyle, f32)> {
    caption
      .runs()
      .into_iter()
      .map(|(text, font)| {
        let mut style = text_style(import, font);
        let alignment = font
          .and_then(|id| import.styles.font_records.get(usize::from(id)))
          .and_then(|record| record.vertical_alignment);
        super::binary_drawing_escapement(&mut style, None, alignment);
        style.font_size_pt *= scale;
        style.baseline_shift_pt *= scale;
        let width = self.metrics.measure_text(text, &style);
        (text, style, width)
      })
      .collect()
  }

  fn paint_caption_runs(&mut self, runs: Vec<(&str, TextStyle, f32)>, mut left: f32, y: f32) {
    for (text, mut style, width) in runs {
      // This path positions each chart run by its absolute baseline.
      let shift = std::mem::take(&mut style.baseline_shift_pt);
      self.text(left, y - shift, 0., text, &style);
      left += width;
    }
  }
  fn overlay(&mut self, import: &ExcelImport, shape: &Overlay, rect: CellRect) {
    use common::drawingml_preset_geometry::{office_art_preset, paths};
    let CellRect {
      x_pt: x,
      y_pt: y,
      width_pt: w,
      height_pt: h,
    } = rect;
    if w <= 0. || h <= 0. {
      return;
    }
    let preset = office_art_preset(shape.kind, w.into(), h.into(), |i| {
      shape.adjustments.get(usize::from(i) - 1).copied().flatten()
    });
    for path in paths(preset.as_ref(), x, y, w, h).unwrap_or_default() {
      self.items.push(PageItem::Path(common::PathItem {
        bounds: super::common_rect(x, y, w, h),
        points: Vec::new(),
        commands: path.commands,
        closed: true,
        fill: common::Fill::Solid(common_rgb(rgb(0xffffff), 1.)),
        stroke: Some(common::Stroke {
          width: common::Pt(0.75),
          color: common_rgb(BLACK, 1.),
          ..Default::default()
        }),
      }));
    }
    super::binary_shape::push_text(
      &mut self.items,
      self.metrics,
      import,
      &shape.runs,
      rect,
      1.,
      super::binary_shape::Frame::Chart,
    );
  }

  fn text(&mut self, x: f32, y: f32, anchor: f32, text: &str, style: &TextStyle) {
    if text.is_empty() {
      return;
    }
    let width = self.metrics.measure_text(text, style);
    push_chart_text_at_baseline(
      &mut self.items,
      (x - width * anchor, y),
      text,
      style,
      self.metrics,
    );
  }

  fn line(&mut self, start: (f32, f32), end: (f32, f32), width_pt: f32, color: RgbColor) {
    self.items.push(PageItem::Line(LineItem {
      x1_pt: start.0,
      y1_pt: start.1,
      x2_pt: end.0,
      y2_pt: end.1,
      width_pt,
      color,
      kind: LineItemKind::Stroke,
    }));
  }

  fn draw_marker(
    &mut self,
    marker: Option<olecfsdk::xls::ChartMarkerFormatRecord>,
    center: (f32, f32),
    limit: f32,
    pen: f32,
    zoom: f32,
  ) {
    let Some(marker) = marker else { return };
    let symbol = match marker.marker_type {
      1 => MarkerStyleValues::Square,
      2 => MarkerStyleValues::Diamond,
      3 => MarkerStyleValues::Triangle,
      4 | 5 => MarkerStyleValues::X,
      6 => MarkerStyleValues::Dash,
      7 => MarkerStyleValues::Dot,
      8 => MarkerStyleValues::Circle,
      9 => MarkerStyleValues::Plus,
      _ => return,
    };
    let size = (marker.marker_size_twips as f32 / 20.)
      .clamp(2., 72.)
      .min(limit)
      * zoom;
    // BIFF markers have integral printer diameters. A rectangle or
    // ellipse keeps the odd dot on the leading edge. Paths drawn from
    // the center use equal integer radii, including the backing square.
    let dots = (size / MARKER_DOT_PT).round().max(1.);
    let (center, size) = if matches!(
      symbol,
      MarkerStyleValues::Square | MarkerStyleValues::Circle
    ) {
      let shift = (dots % 2.) * MARKER_DOT_PT * 0.5;
      ((center.0 - shift, center.1 - shift), dots * MARKER_DOT_PT)
    } else {
      (center, (dots * 0.5).floor().max(1.) * 2. * MARKER_DOT_PT)
    };
    // Excel draws the interior and outline of a plus or cross on a
    // square backing before stroking the two diagonals or stems.
    if matches!(marker.marker_type, 4 | 5 | 9)
      && !marker.flags.intersects(
        olecfsdk::xls::ChartMarkerFlags::HIDE_INTERIOR
          | olecfsdk::xls::ChartMarkerFlags::HIDE_BORDER,
      )
    {
      let mut background = marker;
      background.marker_type = 1;
      self.marker_at(
        background,
        MarkerStyleValues::Square,
        center,
        size,
        pen * zoom,
      );
    }
    // MS-XLS MarkerFormat.imk=5 is a three-stroke asterisk. Its two
    // diagonals are the same as imk=4.
    self.marker_at(marker, symbol, center, size, pen * zoom);
    if marker.marker_type == 5
      && !marker
        .flags
        .contains(olecfsdk::xls::ChartMarkerFlags::HIDE_BORDER)
    {
      self.line(
        (center.0, center.1 - size / 2.),
        (center.0, center.1 + size / 2.),
        pen * zoom,
        rgb(marker.foreground_rgb),
      );
    }
  }

  fn marker_at(
    &mut self,
    marker: olecfsdk::xls::ChartMarkerFormatRecord,
    symbol: MarkerStyleValues,
    center: (f32, f32),
    size: f32,
    pen: f32,
  ) {
    let geometry = chart_marker_geometry(symbol, center.0, center.1, size, true);
    let fill = if geometry.filled
      && !marker
        .flags
        .contains(olecfsdk::xls::ChartMarkerFlags::HIDE_INTERIOR)
    {
      common::Fill::Solid(common_rgb(rgb(marker.background_rgb), 1.))
    } else {
      common::Fill::None
    };
    let stroke = (!marker
      .flags
      .contains(olecfsdk::xls::ChartMarkerFlags::HIDE_BORDER))
    .then(|| common::Stroke {
      width: common::Pt(pen),
      color: common_rgb(rgb(marker.foreground_rgb), 1.),
      ..Default::default()
    });
    self.items.push(PageItem::Path(common::PathItem {
      bounds: geometry.bounds,
      points: geometry.points,
      commands: geometry.commands,
      closed: geometry.closed,
      fill,
      stroke,
    }));
  }
}

#[derive(Clone, Copy)]
struct Plot {
  left: f32,
  top: f32,
  bottom: f32,
  step: f32,
  width: f32,
}

impl Plot {
  // Excel snaps interior strokes to the printer grid. The plot frame
  // keeps its screen coordinates, including ticks on its two edges.
  fn tick_y(self, at: f32, snap: bool) -> f32 {
    if snap && self.top < at && at < self.bottom {
      printer(at)
    } else {
      at
    }
  }

  fn value_x(self, value: f64, scale: LinearAxisScale) -> f32 {
    let t = axis_value_ratio(value, scale) as f32;
    self.left + self.width * if scale.reversed { 1. - t } else { t }
  }

  fn bar_y(self, fraction: f32, chart: &Chart) -> f32 {
    let offset = (self.bottom - self.top) * fraction;
    if chart.category_range.is_some_and(|range| {
      range
        .flags
        .contains(olecfsdk::xls::ChartLabelRangeFlags::REVERSED)
    }) {
      self.top + offset
    } else {
      self.bottom - offset
    }
  }

  fn x(self, point: usize) -> f32 {
    self.left + (point as f32 + 0.5) * self.step
  }
  fn y(self, value: f64, scale: LinearAxisScale) -> f32 {
    let t = axis_value_ratio(value, scale) as f32;
    if scale.reversed {
      self.top + t * (self.bottom - self.top)
    } else {
      self.bottom - t * (self.bottom - self.top)
    }
  }
}

#[derive(Clone, Copy)]
struct TableBand {
  table_left: f32,
  row: f32,
  head: f32,
  end: f32,
}
impl TableBand {
  fn borders(self, paint: &mut Paint<'_>, chart: &Chart, plot: Plot, count: usize) {
    let Some(flags) = chart.table else { return };
    let Plot {
      left, bottom, step, ..
    } = plot;
    let right = left + step * count as f32;
    let TableBand {
      table_left,
      row,
      head,
      end,
    } = self;
    // Excel paints both adjacent side edges of data cells together in
    // one path per row. The category band only has a single divider.
    let mut columns = Vec::new();
    for j in 0..=count {
      if flags.contains(if j == 0 || j == count {
        ChartDatFlags::BORDER
      } else {
        ChartDatFlags::VERTICAL_BORDER
      }) {
        let at = printer(left + step * j as f32);
        let header_x = if j == 0 {
          left
        } else if j == count {
          right
        } else {
          at
        };
        paint.line((header_x, bottom), (header_x, bottom + head), 0.25, BLACK);
        columns.push(if j == count { right } else { at });
      }
    }
    for j in 0..chart.series.len() {
      let y = bottom + head + row * j as f32;
      let mut commands = Vec::new();
      let mut edge = |x1, y1, x2, y2| {
        let point = |x, y| common::Point {
          x: common::Pt(x),
          y: common::Pt(y),
        };
        commands.push(common::PathCommand::MoveTo(point(x1, y1)));
        commands.push(common::PathCommand::LineTo(point(x2, y2)));
      };
      if flags.contains(if j == 0 {
        ChartDatFlags::BORDER
      } else {
        ChartDatFlags::HORIZONTAL_BORDER
      }) {
        edge(table_left, y, right, y);
      }
      if flags.contains(ChartDatFlags::BORDER) {
        if j + 1 == chart.series.len() {
          edge(table_left, end, right, end)
        }
        edge(table_left, y, table_left, y + row);
      }
      for &at in &columns {
        edge(at, y, at, y + row);
        edge(at, y, at, y + row);
      }
      if !commands.is_empty() {
        paint.items.push(PageItem::Path(common::PathItem {
          bounds: super::common_rect(table_left, y, right - table_left, row),
          commands,
          points: Vec::new(),
          closed: false,
          fill: common::Fill::None,
          stroke: Some(common::Stroke {
            width: common::Pt(0.25),
            color: common_rgb(BLACK, 1.),
            ..Default::default()
          }),
        }));
      }
    }
  }
}

// Excel reduces the legacy key band when every marker is narrower
// than its reservation. The widest series wins, even if a later one
// supplies it. The 6pt and 8pt table fonts cap the reserve at 10 and
// 14 screen pixels respectively. Full-size text still needs its column.
fn table_key_reduction(chart: &Chart, keys: bool, font: f32) -> f32 {
  if !keys {
    return 0.;
  }
  let mut largest = 0;
  for series in &chart.series {
    let Some(marker) = series.style.marker else {
      return 0.;
    };
    if marker.flags.contains(olecfsdk::xls::ChartMarkerFlags::AUTO) || marker.marker_size_twips == 0
    {
      return 0.;
    }
    largest = largest.max(marker.marker_size_twips);
  }
  let pixel = cartesian::PIXEL;
  let reserve = (font * 2. / 3. / pixel).floor();
  let size = (crate::units::twips_to_points(largest as f32) / pixel).round();
  (reserve - size).max(0.) * pixel
}

fn screen(v: f32) -> f32 {
  (v / 0.375).round() * 0.375
}

// Each edge of the callout has its own anchor. An edge in an axis
// margin follows that margin as the chart changes size. Stretching the
// entire object with the plot moves the tip or the text outside the box.
fn remap_anchor(
  at: f32,
  old_start: f32,
  old_size: f32,
  frame: f32,
  size: f32,
  start: f32,
  span: f32,
) -> f32 {
  let old_end = old_start + old_size;
  if at < old_start && old_start > 0. {
    frame + (start - frame) * at / old_start
  } else if at > old_end && old_end < 4000. {
    start + span + (frame + size - start - span) * (at - old_end) / (4000. - old_end)
  } else {
    start + span * (at - old_start) / old_size
  }
}

// A stock plot may also have a secondary group of line traces. A data
// table or anchored OfficeArt still needs the separate sheet layout.
fn cartesian_sheet(chart: &Chart) -> bool {
  simple_chart_sheet(chart)
    || !chart.line_extras.is_empty() && chart.table.is_none() && chart.overlays.is_empty()
}

fn simple_chart_sheet(chart: &Chart) -> bool {
  chart.table.is_none() && chart.overlays.is_empty() && chart.series.iter().all(|s| s.axis == 0)
}

pub(super) fn lower(
  import: &ExcelImport,
  chart: &Chart,
  settings: &crate::xlsx::page_settings::CalcPageSettings,
  mut clip: CellRect,
  metrics: &mut TextMetrics,
) -> Vec<PageItem> {
  if chart.columns.is_some() || cartesian_sheet(chart) {
    // The paper transform translates the chart origin but the frame
    // remains sized to the requested paper, even for Letter on A4.
    let (w, h) = if settings.explicit_paper_size {
      settings.requested_page_size_pt()
    } else {
      settings.page_size_pt()
    };
    let extent = |size: f32, margins: f64| {
      // A twelve-pixel inset on each side and the far endpoint.
      (screen(size - margins as f32 * crate::units::POINTS_PER_INCH) - 25. * cartesian::PIXEL)
        .max(0.)
    };
    clip.width_pt = extent(w, settings.margin_left_in + settings.margin_right_in);
    clip.height_pt = extent(h, settings.margin_top_in + settings.margin_bottom_in);
    // Excel caps both dimensions independently in the saved-size mode
    // of these BIFF chart sheets. The screen rectangle loses an 11-dot
    // frame on either side before it is fitted to the paper.
    if chart.print_size == Some(1)
      && chart.layout.is_some()
      && let Some((w, h)) = chart.extent
    {
      let inside = |v: f32| (screen(v) - 22. * cartesian::PIXEL).max(0.);
      clip.width_pt = clip.width_pt.min(inside(w));
      clip.height_pt = clip.height_pt.min(inside(h));
    }
  }
  render(import, chart, clip, ChartHost::Sheet, metrics)
}

#[derive(Clone, Copy)]
enum ChartHost {
  Sheet,
  Embedded {
    screen_size: Option<[f32; 2]>,
    print: WorksheetChartPrint,
    raster_dpi: f32,
  },
}

impl ChartHost {
  fn output(self) -> (super::ChartPrintScale, f32, Option<[f32; 2]>) {
    match self {
      Self::Embedded {
        print,
        raster_dpi,
        screen_size,
      } => (super::ChartPrintScale(print.scale), raster_dpi, screen_size),
      Self::Sheet => (
        super::ChartPrintScale(1.),
        crate::units::OFFICE_FIXED_OUTPUT_RASTER_DPI,
        None,
      ),
    }
  }
}

fn worksheet_print(
  output: super::XlsxDrawingOutputProfile,
  transform: super::SheetPageTransform,
) -> WorksheetChartPrint {
  let clip = output.clip;
  let scale = output.zoom_scale;
  WorksheetChartPrint {
    page_size: [output.page_size.width.0, output.page_size.height.0],
    sheet_origin: super::ChartPrintScale(scale).sheet_origin(transform),
    scale,
    page_clip: Some(super::common_rect(
      clip.origin.x.0 / scale,
      clip.origin.y.0 / scale,
      clip.size.width.0 / scale,
      clip.size.height.0 / scale,
    )),
    samples: ExcelChartPrintSamples::Worksheet,
    lossless_scene: false,
  }
}

pub(super) fn embedded(
  import: &ExcelImport,
  chart: &Chart,
  clip: CellRect,
  screen_size: Option<[f32; 2]>,
  output: super::XlsxDrawingOutputProfile,
  transform: super::SheetPageTransform,
  metrics: &mut TextMetrics,
) -> Vec<PageItem> {
  render(
    import,
    chart,
    clip,
    ChartHost::Embedded {
      screen_size,
      print: worksheet_print(output, transform),
      raster_dpi: output.raster_dpi as f32,
    },
    metrics,
  )
}

fn render(
  import: &ExcelImport,
  chart: &Chart,
  clip: CellRect,
  host: ChartHost,
  metrics: &mut TextMetrics,
) -> Vec<PageItem> {
  let mut paint = Paint {
    items: Vec::new(),
    metrics,
  };
  let axis_font = if chart.layout.is_some() {
    chart.axes[0].font.or(chart.default_font)
  } else {
    chart.default_font
  };
  let axis_style = text_style(import, axis_font);
  let table = text_style(import, chart.table_font.or(chart.default_font));
  let count = chart.series.iter().map(|s| s.count).max().unwrap_or(0);
  if count == 0 {
    // An empty plot still paints its embedded chart area.
    if let ChartHost::Embedded { print, .. } = host {
      cartesian::embedded_frame(&mut paint, chart, clip, print.scale);
    }
    return paint.items;
  }
  // Each AxisParent owns its own horizontal scale. An XY overlay on
  // the secondary axes must not turn the column categories into ticks.
  // A scatter group sharing a CatSerRange with columns uses fractional
  // one-based category coordinates. Its X errors can extend that range,
  // but its X values do not supply the category captions.
  let primary_xy = chart.series.iter().any(|s| s.axis == 0 && s.scatter);
  let category_scatter = (primary_xy
    && chart.category_range.is_some()
    && chart.series.iter().any(|s| s.axis == 0 && !s.scatter))
  .then(|| {
    chart
      .series
      .iter()
      .filter(|s| s.axis == 0)
      .map(|s| {
        if s.scatter {
          error_bars::category_extent(import, s)
        } else {
          s.count
        }
      })
      .max()
      .unwrap_or(0)
      .max(1)
  });
  let count = category_scatter.unwrap_or(count);
  let primary = chart
    .series
    .iter()
    .find(|s| s.axis == 0 && !s.scatter)
    .unwrap_or(&chart.series[0]);
  let scatter = (primary_xy && category_scatter.is_none())
    .then(|| ScatterAxis::new(chart, import, 0))
    .flatten();
  let secondary_scatter = chart
    .series
    .iter()
    .any(|s| s.scatter && s.axis == 1)
    .then(|| SecondaryScatter::new(chart, import))
    .flatten();
  let shared_chart::IndexedCategoryLabels {
    flat: categories,
    hierarchy,
  } = if let Some(axis) = &scatter {
    let format = chart
      .series
      .iter()
      .find(|s| s.scatter && s.axis == 0)
      .and_then(|s| linked_number_format(import, s, 2, 0, chart.horizontal.number_format));
    shared_chart::IndexedCategoryLabels {
      flat: axis
        .ticks
        .iter()
        .map(|&v| shared_chart::format_chart_axis_number(v, format))
        .collect(),
      hierarchy: None,
    }
  } else {
    // A combined plot uses the primary axis captions of its longest
    // series. Shorter column series may carry unrelated annual labels.
    let primary = chart
      .series
      .iter()
      .filter(|s| s.axis == 0 && !s.scatter && s.links[2].source.is_some())
      .min_by_key(|s| std::cmp::Reverse(s.count))
      .unwrap_or(primary);
    let code = chart
      .horizontal
      .number_format
      .or(primary.links[2].number_format)
      .and_then(|id| import.styles.number_format_code(u32::from(id)));
    category_labels(import, primary, count, code)
  };
  let names = chart
    .series
    .iter()
    .map(|s| name(import, s))
    .collect::<Vec<_>>();
  let (title, localized_title) = if chart.automatic_title && chart.title.text.is_empty() {
    match names.as_slice() {
      [name] if !name.is_empty() => (*name, false),
      _ => (
        shared_chart::automatic_chart_title(Some(import.styles.output_ui_language())),
        true,
      ),
    }
  } else {
    (chart.title.text.as_str(), false)
  };
  let stacks = column_stacks(chart, import);
  let mut column_label_scale = None;
  let scales: [Option<LinearAxisScale>; 2] = std::array::from_fn(|i| {
    if !chart.series.iter().any(|series| series.axis == i) {
      return None;
    }
    let members = || chart.series.iter().enumerate().filter(|(_, s)| s.axis == i);
    let values = members().flat_map(|(index, s)| {
      let stack = stacks.get(&index);
      (0..s.count as u16).filter_map(move |point| match stack {
        Some(stack) => stack.spans.get(&point).map(|&(_, end)| end),
        None if s.scatter && scatter_x(import, s, point).is_none() => None,
        None => value(import, s, point),
      })
    });
    if members().any(|(j, _)| stacks.contains_key(&j)) {
      let percent = members().all(|(j, _)| stacks.get(&j).is_some_and(|s| s.percent));
      return stack_scale(&chart.axes[i], percent, values);
    }
    if chart.surface.is_some() {
      // Contours color the intervals between major ticks. Excel does
      // not add a headroom band above a maximum on a tick boundary.
      return shared_chart::excel_linear_scale(values, axis_bounds(&chart.axes[i]), 5, 0., 0.5);
    }
    // The column baseline participates in automatic bounds even when
    // every point is the same positive (or negative) value.
    let column = members().any(|(_, s)| s.columns.is_some());
    let values = values.chain(column.then_some(0.));
    if i == 0
      && column
      && hierarchy.is_none()
      && let Some([screen, print]) = cartesian::column_intervals(chart, import, host, paint.metrics)
    {
      // Preserve the original extrema for both passes. The rounded
      // endpoints of one scale are not input data for the other.
      let (low, high) = shared_chart::linear_axis_source_extent(values)?;
      let axis = |budget| {
        shared_chart::excel_linear_scale(
          [low, high],
          axis_bounds(&chart.axes[i]),
          budget,
          0.05,
          0.5,
        )
      };
      column_label_scale = axis(screen);
      return axis(print);
    }
    scale(&chart.axes[i], values, members().any(|(_, s)| s.scatter))
  });

  let stack_legend = !stacks.is_empty()
    && chart
      .series
      .iter()
      .enumerate()
      .all(|(i, s)| stacks.contains_key(&i) || (s.axis == 1 && s.scatter));
  let data = ChartData {
    chart,
    title,
    localized_title,
    stack_legend,
    days: if (matches!(host, ChartHost::Embedded { .. }) && chart.columns.is_some()
      || !chart.line_extras.is_empty())
      && !chart.horizontal_bars()
      && chart.view.is_none()
      && chart.layout.is_none()
      && scatter.is_none()
      && hierarchy.is_none()
    {
      cartesian::dates::DayAxis::new(chart, import, primary)
    } else {
      None
    },
    stacks,
    scales,
    column_label_scale,
    scatter,
    category_scatter: category_scatter.map(ScatterAxis::categories),
    secondary_scatter,
    axis_style,
    table,
    names,
    categories,
    hierarchy,
  };
  if let Some(pie) = chart.pie {
    pie::draw(&mut paint, import, &data, pie, clip, host);
  } else if let Some(flags) = chart.area {
    area::draw(&mut paint, import, &data, flags, clip, host);
  } else if let (
    Some(view),
    Some(bar),
    ChartHost::Embedded {
      print, raster_dpi, ..
    },
  ) = (chart.view, chart.columns, host)
    && view.flags.contains(olecfsdk::xls::Chart3DFlags::CLUSTERED)
    && !view
      .flags
      .contains(olecfsdk::xls::Chart3DFlags::PERSPECTIVE)
  {
    volume::draw(
      &mut paint,
      import,
      &data,
      (view, bar),
      clip,
      print,
      raster_dpi,
    );
  } else if let ChartHost::Embedded {
    print,
    raster_dpi,
    screen_size,
  } = host
    && (chart.layout.is_some() || chart.horizontal_bars())
    && (chart.view.is_none() || chart.surface.is_some())
    && chart.table.is_none()
    && chart.overlays.is_empty()
    && (chart.series.iter().all(|s| s.axis == 0)
      || data.category_scatter.is_some() && data.secondary_scatter.is_some())
  {
    let scale = super::ChartPrintScale(print.scale);
    let mut scene = Paint {
      items: Vec::new(),
      metrics: paint.metrics,
    };
    let frame = scale.frame(clip);
    if let Some(view) = chart.view {
      classic::contour(
        &mut scene,
        import,
        &data,
        view,
        frame,
        (print, raster_dpi),
        screen_size,
      );
    } else {
      classic::draw(&mut scene, import, &data, frame, screen_size);
    }
    paint.items.extend(scale.compose(scene.items, None));
  } else if matches!(host, ChartHost::Sheet)
    && (chart.horizontal_bars() || chart.layout.is_some() && data.scatter.is_some())
    && simple_chart_sheet(chart)
  {
    classic::draw(
      &mut paint,
      import,
      &data,
      super::ChartPrintScale(1.).frame(clip),
      None,
    );
  } else if data.scatter.is_some()
    || chart.columns.is_some()
    || matches!(host, ChartHost::Sheet) && cartesian_sheet(chart)
  {
    cartesian::draw(&mut paint, import, &data, clip, host);
  } else if let Some(layout) = SheetLayout::measure(&data, clip, paint.metrics) {
    layout.axes(&data, import, &mut paint);
    layout.header(&data, &mut paint);
    layout.series(&data, import, &mut paint);
    layout.overlays(chart, import, &mut paint);
  }
  paint.items
}

fn normalize_percent(values: &mut [f64]) {
  let total = values.iter().map(|v| v.abs()).sum::<f64>();
  if total > 0. {
    for value in values {
      *value /= total;
    }
  }
}

fn stack_scale(
  axis: &Axis,
  percent: bool,
  values: impl Iterator<Item = f64>,
) -> Option<LinearAxisScale> {
  let mut bounds = axis_bounds(axis);
  let mut values = values.peekable();
  if !percent && values.peek().is_none() && (bounds.minimum.is_some() || bounds.maximum.is_some()) {
    return empty_scale(bounds);
  }
  let values = values.chain([0.]);
  if !percent {
    return shared_chart::excel_linear_scale(values, bounds, 10, 0.05, 0.5);
  }
  let (lo, hi) = shared_chart::linear_axis_source_extent(values)?;
  let [zero, unit] = shared_chart::percent_stacked_axis_scale_values(None);
  bounds
    .minimum
    .get_or_insert(if lo < 0. { -unit } else { zero });
  bounds
    .maximum
    .get_or_insert(if hi > 0. || lo == 0. { unit } else { zero });
  shared_chart::excel_linear_scale([zero, unit], bounds, 10, 0., 0.)
}

#[derive(Default)]
struct ColumnStack {
  percent: bool,
  spans: HashMap<u16, (f64, f64)>,
}

fn column_stacks(chart: &Chart, import: &ExcelImport) -> HashMap<usize, ColumnStack> {
  let mut groups = HashMap::new();
  for (index, series) in chart.series.iter().enumerate() {
    if let Some(bar) = series
      .columns
      .filter(|b| b.flags.contains(ChartBarFlags::STACKED))
    {
      let percent = bar.flags.contains(ChartBarFlags::DISPLAY_AS_PERCENTAGE);
      groups
        .entry((series.axis, series.group, percent))
        .or_insert_with(Vec::new)
        .push(index);
    }
  }
  let mut stacks = HashMap::new();
  for ((_, _, percent), members) in groups {
    let count = members
      .iter()
      .map(|&j| chart.series[j].count)
      .max()
      .unwrap_or(0);
    let mut row = vec![0.; members.len()];
    let mut columns = members
      .iter()
      .map(|_| ColumnStack {
        percent,
        ..Default::default()
      })
      .collect::<Vec<_>>();
    for point in 0..count {
      for (v, &j) in row.iter_mut().zip(&members) {
        let series = &chart.series[j];
        *v = if point < series.count {
          value(import, series, point as u16).unwrap_or(0.)
        } else {
          0.
        };
      }
      if percent {
        normalize_percent(&mut row);
      }
      push_column_spans(&mut columns, point as u16, &row);
    }
    stacks.extend(members.into_iter().zip(columns));
  }
  stacks
}

fn push_column_spans(columns: &mut [ColumnStack], point: u16, row: &[f64]) {
  // Column stacks grow independently above and below the baseline.
  let mut sums = [0.; 2];
  for (&v, column) in row.iter().zip(columns) {
    if v != 0. {
      let sum = &mut sums[usize::from(v < 0.)];
      column.spans.insert(point, (*sum, *sum + v));
      *sum += v;
    }
  }
}

struct ChartData<'a> {
  title: &'a str,
  localized_title: bool,
  stack_legend: bool,
  stacks: HashMap<usize, ColumnStack>,
  chart: &'a Chart,
  scales: [Option<LinearAxisScale>; 2],
  column_label_scale: Option<LinearAxisScale>,
  scatter: Option<ScatterAxis>,
  category_scatter: Option<ScatterAxis>,
  secondary_scatter: Option<SecondaryScatter>,
  days: Option<cartesian::dates::DayAxis>,
  axis_style: TextStyle,
  table: TextStyle,
  names: Vec<&'a str>,
  categories: Vec<String>,
  hierarchy: Option<shared_chart::ChartCategoryHierarchy>,
}

impl ChartData<'_> {
  fn scatter_axis(&self, series: &Series) -> Option<&ScatterAxis> {
    if !series.scatter {
      return None;
    }
    if series.axis == 0 {
      self.scatter.as_ref().or(self.category_scatter.as_ref())
    } else {
      self.secondary_scatter.as_ref().map(|s| &s.axis)
    }
  }

  fn category_slot(&self, import: &ExcelImport, series: &Series, point: usize) -> Option<usize> {
    let Some(days) = self.days else {
      return Some(point);
    };
    // A line overlay may inherit the primary categories. Its values are
    // still indexed by observation, not by the number of elapsed days.
    let series = if series.links[2].source.is_none() && series.categories.is_empty() {
      self
        .chart
        .series
        .iter()
        .find(|s| s.axis == 0 && (s.links[2].source.is_some() || !s.categories.is_empty()))?
    } else {
      series
    };
    days.slot(import, series, point)
  }

  fn category_slots(&self) -> usize {
    if self.category_scatter.is_some() {
      return self.categories.len();
    }
    self.secondary_scatter.as_ref().map_or_else(
      || self.days.map_or(self.categories.len(), |axis| axis.count),
      |s| s.category_slots,
    )
  }

  // Excel lists a vertical column stack from the top down, even with
  // a reversed value axis. The series and their palette indices stay
  // in drawing order. A horizontal key retains that order.
  fn legend_slot(&self, series: usize, vertical: bool) -> usize {
    if vertical && self.stack_legend {
      self.chart.series.len() - 1 - series
    } else {
      series
    }
  }

  fn value_format<'a>(&self, import: &'a ExcelImport) -> Option<&'a str> {
    let axis = &self.chart.axes[0];
    let (i, primary) = self
      .chart
      .series
      .iter()
      .enumerate()
      .find(|(_, s)| s.axis == 0)?;
    if self.stacks.get(&i).is_some_and(|s| s.percent) && axis.number_format.is_none() {
      Some("0%")
    } else {
      axis_number_format(import, axis, primary)
    }
  }

  fn series_labels(&self, import: &ExcelImport) -> Vec<String> {
    let prefix =
      crate::localization::office_chart_series_prefix(Some(import.styles.output_ui_language()));
    self
      .names
      .iter()
      .enumerate()
      .map(|(index, name)| {
        if name.is_empty() {
          format!("{prefix}{}", index + 1)
        } else {
          name.to_string()
        }
      })
      .collect()
  }

  fn horizontal_ticks(
    &self,
    plot: Plot,
    slots: usize,
    snap: bool,
  ) -> impl ExactSizeIterator<Item = f32> {
    // A combination chart can have two XY axes. The secondary series
    // supplies category slots, but only the primary scale owns its ticks.
    let count = self
      .scatter
      .as_ref()
      .map_or(slots + 1, |axis| axis.ticks.len());
    (0..count).map(move |i| {
      let at = if let Some(axis) = &self.scatter {
        axis.x(plot, axis.ticks[i])
      } else {
        plot.left + plot.step * i as f32
      };
      if snap && i > 0 && i + 1 < count {
        printer(at)
      } else {
        at
      }
    })
  }

  fn label_x(&self, plot: Plot, index: usize) -> f32 {
    self
      .scatter
      .as_ref()
      .map_or_else(|| plot.x(index), |axis| axis.x(plot, axis.ticks[index]))
  }
}

struct SheetLayout {
  frame: CellRect,
  plot: Plot,
  right: f32,
  original_top: f32,
  reserve: f32,
  pitch: f32,
  keys: bool,
  multiline: bool,
  lines: Vec<Vec<std::ops::Range<usize>>>,
  n_lines: usize,
  band: TableBand,
}

impl SheetLayout {
  fn measure(data: &ChartData<'_>, clip: CellRect, metrics: &mut TextMetrics) -> Option<Self> {
    let ChartData {
      chart,
      scales,
      axis_style,
      table,
      names,
      categories,
      ..
    } = data;
    let count = categories.len();
    let x = clip.x_pt.max(WORKSHEET_MINIMUM_LEADING_MARGIN_PT);
    let y = printer(clip.y_pt);
    // Excel fits its chart frame to whole screen pixels inside the print body.
    let fit = |extent: f32| ((extent - 9.) / 0.75).floor() * 0.75;
    let w = fit(clip.width_pt + clip.x_pt - x);
    let h = fit(clip.height_pt);
    if w <= 0. || h <= 0. {
      return None;
    }
    let inset = 4.;
    let pos = chart.plot;
    let keys = chart
      .table
      .is_some_and(|t| t.contains(ChartDatFlags::SHOW_SERIES_KEY));
    // The BIFF key band is measured against the authored Chart extent.
    // Tick bands and the new frame use the printed width. Their insets
    // below are estimates from native line-chart size and Scl controls.
    let label_width = names
      .iter()
      .map(|name| metrics.measure_text(name, table))
      .fold(0., f32::max);
    let f = table.font_size_pt;
    let reserve = if chart.table.is_some() {
      label_width + if keys { 21. } else { 0. } + 6.
    } else {
      axis_style.font_size_pt * 5.
    };
    let unit_x = (w - 2. * inset) / 4000.;
    let unit_y = (h - 2. * inset - 13.) / 4000.;
    let zoom = chart.zoom.unwrap_or(1.).clamp(0.1, 4.);
    let saved = chart.extent.unwrap_or((w, h));
    let tick_width = scales[0].map_or(0., |v| {
      metrics.measure_text(
        &shared_chart::format_chart_axis_number(v.maximum, None),
        axis_style,
      )
    });
    let mixed = names
      .iter()
      .any(|name| name.contains(|c: char| c.is_ascii_alphabetic()));
    let left = x - table_key_reduction(chart, keys, f)
      + screen(
        inset
          + pos.map_or(0., |p| {
            let scale = (saved.0 - 2. * inset) / 4000.;
            let key_inset = if f < axis_style.font_size_pt * 0.7 {
              if tick_width < label_width {
                5.75 - tick_width / 18.
              } else {
                2.625
              }
            } else if mixed {
              label_width * 0.0625 - 0.625
            } else if chart.axes[0].title.text.is_empty() {
              1.75
            } else {
              2.375 + (label_width - 7. * f).abs() / 18.
            };
            p.x1 as f32 * scale - key_inset + (1. - zoom) * 1.5
          })
          + reserve,
      );
    let right = x
      + screen(
        inset + pos.map_or(w - 2. * inset, |p| (p.x1 as f32 + p.x2 as f32) * unit_x)
          - scales[1].map_or(0., |scale| {
            axis_style.font_size_pt * (if scale.maximum >= 1. { 4.54 } else { 3.9675 })
          }),
      );
    let step = (right - left) / count as f32;
    if step <= 0. {
      return None;
    }
    let pitch = (f * 1.716 * 100.).round() / 100.;
    let row = pitch + 3.375;
    let lines = categories
      .iter()
      .map(|label| {
        crate::pptx::chart::chart_guidance_line_ranges(label, (step - 2.25).max(1.), false, |r| {
          metrics.measure_text(&label[r], table)
        })
      })
      .collect::<Vec<_>>();
    let n_lines = lines.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let head = 3.018 + pitch * n_lines as f32;
    let rows = if chart.table.is_some() {
      chart.series.len() as f32
    } else {
      0.
    };
    let table_height = head + rows * row;
    // The BIFF plot is saved with the old data table included. Layout the
    // axes first, then keep the modern table inside the printable chart area.
    let original_top = y + inset + pos.map_or(42., |p| p.y1 as f32 * unit_y + 27.25);
    let multiline =
      n_lines > 1 && (rows > 3. || lines.iter().filter(|v| v.len() > 1).count() * 2 >= lines.len());
    let legacy_band = rows * (1.5 * f + 1.)
      + 1.875 * f
      + 8.25
      + if multiline {
        pitch - 2.85 - (8. - f) * 0.375
      } else {
        0.
      }
      + if mixed { 2.25 } else { 0. };
    let old_height = pos.map_or(y + h - table_height - original_top, |p| {
      p.y2 as f32 * unit_y - legacy_band
    });
    let limit = y + h - table_height;
    let (top, bottom) = if original_top + old_height - 0.45 > limit {
      let span = screen(old_height - (1. - zoom) * 0.625);
      (limit - span, limit)
    } else {
      let top = y + screen(original_top - y + (zoom - 0.875) * 3.);
      let bottom = y + screen(original_top + old_height - y - 0.45);
      (top, bottom.min(limit))
    };
    let end = bottom + table_height;
    if bottom <= top {
      return None;
    }
    let plot = Plot {
      left,
      top,
      bottom,
      step,
      width: right - left,
    };

    Some(Self {
      frame: CellRect {
        x_pt: x,
        y_pt: y,
        width_pt: w,
        height_pt: h,
      },
      plot,
      right,
      original_top,
      reserve,
      pitch,
      keys,
      multiline,
      lines,
      n_lines,
      band: TableBand {
        table_left: left - reserve,
        row,
        head,
        end,
      },
    })
  }

  fn axes(&self, data: &ChartData<'_>, import: &ExcelImport, paint: &mut Paint<'_>) {
    let ChartData {
      chart,
      scales,
      axis_style,
      ..
    } = data;
    let Self {
      frame,
      plot,
      right,
      original_top,
      reserve,
      multiline,
      ..
    } = *self;
    let CellRect {
      x_pt: x,
      y_pt: y,
      width_pt: w,
      ..
    } = frame;
    let Plot {
      left, top, bottom, ..
    } = plot;
    let height = bottom - top;
    // Excel draws gridlines behind a single closed plot frame. The axes
    // and tick marks then cover the frame, including the secondary scale.
    let tick_y = |tick, scale| {
      let at = plot.y(tick, scale);
      if at > top + 0.01 && at < bottom - 0.01 {
        printer(at)
      } else {
        at
      }
    };
    for (axis, scale) in chart.axes.iter().zip(scales) {
      if let (Some(grid), Some(scale)) = (axis.gridlines, *scale)
        && grid.line_style != 5
      {
        for tick in shared_chart::axis_tick_values(scale) {
          let at = tick_y(tick, scale);
          if at < bottom {
            paint.line(
              (left, at),
              (right, at),
              line_weight(grid.weight),
              rgb(grid.color_rgb),
            );
          }
        }
      }
    }
    if let Some(frame) = chart.plot_frame.filter(|f| f.line_style != 5) {
      cartesian::rectangle(
        paint,
        [left, top, right - left, height],
        None,
        Some((rgb(frame.color_rgb), line_weight(frame.weight))),
      );
    }

    if !chart.title.text.is_empty() {
      let style = text_style(import, chart.title.font);
      let legacy_shift = if !chart.title.text.is_ascii() {
        chart
          .title
          .text
          .chars()
          .map(|c| if c.is_ascii() { 0.042 } else { 0.008 })
          .sum::<f32>()
          * style.font_size_pt
      } else {
        0.
      };
      paint.caption(
        import,
        &chart.title,
        x + w * 0.5 - legacy_shift,
        y + style.font_size_pt * 1.9,
      );
    }
    for (i, axis) in chart.axes.iter().enumerate() {
      let Some(scale) = scales[i] else { continue };
      let Some(first) = chart.series.iter().find(|s| s.axis == i) else {
        continue;
      };
      let fmt = axis_number_format(import, axis, first);
      let side = if i == 0 { left } else { right };
      let sign = if i == 0 { -1. } else { 1. };
      paint.line((side, top), (side, bottom), 0.25, BLACK);
      for tick in shared_chart::axis_tick_values(scale) {
        let at = tick_y(tick, scale);
        paint.line((side, at), (side - sign * 3., at), 0.25, BLACK);
        let label = shared_chart::format_chart_axis_number(tick, fmt);
        paint.text(
          side + sign * 8.7,
          at + axis_style.font_size_pt * 0.32,
          if i == 0 { 1. } else { 0. },
          &label,
          axis_style,
        );
      }
      if let Some(pos) = axis.title.position {
        let style = text_style(import, axis.title.font);
        // Horizontal offsets are relative to the old plot frame including
        // the key and tick labels. The secondary axis runs inward from its
        // opposite edge (MS-XLS Pos, attached axis titles).
        let caption = paint.metrics.measure_text(&axis.title.text, &style);
        let tick_band = scales[1].map_or(0., |s| {
          axis_style.font_size_pt * if s.maximum >= 1. { 4.9625 } else { 4.4 }
        });
        let plot_width = right - left + reserve + 12. + tick_band;
        let dx = pos.x1 as f32 * plot_width / 1000.;
        let cx = if i == 0 {
          left - reserve - 3. - caption * 0.5 + dx
        } else {
          right + tick_band + 3.75 + caption * 0.5 - dx
        };
        let rise = if i == 0 && multiline {
          if style.font_family.as_deref() == Some("Arial") {
            2.625
          } else {
            1.125
          }
        } else {
          0.
        };
        let y = original_top + (0.5 - pos.y1 as f32 / 1000.) * height - 1.25 + rise;
        paint.caption(
          import,
          &axis.title,
          cx,
          screen(y) + style.font_size_pt * 0.41,
        );
      }
    }
    paint.line((left, bottom), (right, bottom), 0.25, BLACK);
  }
  fn header(&self, data: &ChartData<'_>, paint: &mut Paint<'_>) {
    let ChartData {
      chart,
      categories,
      table,
      ..
    } = data;
    let f = table.font_size_pt;
    let Self {
      plot,
      lines,
      pitch,
      n_lines,
      ..
    } = self;
    let bottom = plot.bottom;
    for (j, text) in categories.iter().enumerate() {
      let center = plot.x(j);
      let offset = (n_lines - lines[j].len()) as f32 * 0.5;
      for (k, r) in lines[j].iter().enumerate() {
        paint.text(
          center,
          bottom + 1.21 * f + 1.75 + pitch * (offset + k as f32),
          0.5,
          &text[r.clone()],
          table,
        );
      }
    }

    self.band.borders(paint, chart, *plot, categories.len());
  }
  fn series(&self, data: &ChartData<'_>, import: &ExcelImport, paint: &mut Paint<'_>) {
    let ChartData {
      chart,
      scales,
      axis_style,
      table,
      names,
      ..
    } = data;
    let Self {
      plot,
      band,
      keys,
      pitch,
      ..
    } = *self;
    let TableBand {
      table_left,
      row,
      end,
      ..
    } = band;
    let step = plot.step;
    let f = table.font_size_pt;
    for (index, series) in chart.series.iter().enumerate() {
      if scales[series.axis].is_none() {
        continue;
      }
      let trace = cartesian::TraceStyle::new(import, series, index);
      let row_top = end
        - (chart.series.len() - index) as f32 * (pitch + 3.378)
        - if end < self.frame.y_pt + self.frame.height_pt - 0.01 {
          0.018
        } else {
          0.
        };
      let line_y = row_top + row * 0.5;
      // Excel emits chart table text at 1/5 of the 600 dpi printer dot.
      let baseline = |offset: f32| ((row_top + offset) / 0.024).round() * 0.024;
      if chart.table.is_some() {
        if keys {
          let y = line_y - f / 3.;
          let x = table_left + 3.15;
          let length = 19.2;
          if let Some((color, width)) = trace.line {
            paint.line((x, y), (x + length, y), width, color);
          }
          paint.draw_marker(
            trace.marker,
            // Key centers truncate both coordinates. The data table
            // bounds the diameter at half its font size.
            (
              ((x + length * 0.5) / MARKER_DOT_PT).floor() * MARKER_DOT_PT,
              (y / MARKER_DOT_PT).floor() * MARKER_DOT_PT,
            ),
            f * 0.5,
            trace.marker_width,
            1.,
          );
        }
        paint.text(
          table_left + if keys { 24.25 } else { 3. },
          baseline(1.225 * f + 1.606),
          0.,
          names[index],
          table,
        );
        for point in 0..series.count {
          let Some(v) = value(import, series, point as u16) else {
            continue;
          };
          let code = linked_number_format(import, series, 1, point as u16, None);
          let label = table_label(v, code, step, f);
          paint.text(
            plot.x(point),
            baseline(1.175 * f + 1.754),
            0.5,
            &label,
            table,
          );
        }
      }
      cartesian::draw_trace(
        paint,
        import,
        data,
        plot,
        index,
        cartesian::TraceLabels::Axis(axis_style, 1.),
        trace,
      );
    }
  }
  fn overlays(&self, chart: &Chart, import: &ExcelImport, paint: &mut Paint<'_>) {
    let CellRect {
      x_pt: x,
      y_pt: y,
      width_pt: w,
      height_pt: h,
    } = self.frame;
    let Self {
      plot,
      right,
      original_top,
      ..
    } = *self;
    let left = plot.left;
    let height = plot.bottom - plot.top;
    for shape in &chart.overlays {
      // Excel relocates a chart's OfficeArt objects relative to the saved
      // inner axes, before shifting the data table into the printable frame.
      let [l, t, r, b] = shape.anchor.map(f32::from);
      let rect = if let Some([ox, oy, ow, oh]) = chart.saved_plot.filter(|v| v[2] > 0 && v[3] > 0) {
        let map_x = |at| remap_anchor(at, ox as f32, ow as f32, x, w, left, right - left);
        let map_y = |at| {
          remap_anchor(
            at,
            oy as f32,
            oh as f32,
            y,
            h,
            y + screen(original_top - y + 0.1875),
            height,
          )
        };
        CellRect {
          x_pt: map_x(l),
          y_pt: map_y(t),
          width_pt: map_x(r) - map_x(l),
          height_pt: map_y(b) - map_y(t),
        }
      } else {
        CellRect {
          x_pt: x + w * l / 4000.,
          y_pt: y + h * t / 4000.,
          width_pt: (r - l) * w / 4000.,
          height_pt: (b - t) * h / 4000.,
        }
      };
      paint.overlay(import, shape, rect);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn secondary_xy_points_use_category_centers_and_an_independent_crossing() {
    let mixed = SecondaryScatter::on_categories(52, -120., -69.);
    assert_eq!(mixed.category_slots, 52);
    assert!((mixed.primary_crossing - 120. / 173.).abs() < 1e-6);
    assert_eq!(mixed.axis.scale.minimum, 0.5);
    assert_eq!(mixed.axis.scale.maximum, 52.5);
    let later = SecondaryScatter::on_categories(52, 20., 71.);
    assert_eq!(later.category_slots, 71);
    assert_eq!(later.primary_crossing, 0.);
    assert_eq!(
      SecondaryScatter::on_categories(52, 0., f64::MAX).category_slots,
      usize::from(u16::MAX)
    );
  }

  #[test]
  fn one_sided_limits_anchor_blank_and_single_point_axes() {
    let upper = empty_scale(ExcelAxisBounds {
      maximum: Some(100.),
      ..Default::default()
    })
    .unwrap();
    assert!((upper.minimum - 98.4).abs() < 1e-7);
    assert_eq!(upper.major_unit, 0.2);
    let lower = empty_scale(ExcelAxisBounds {
      minimum: Some(5.),
      ..Default::default()
    })
    .unwrap();
    assert_eq!((lower.maximum, lower.major_unit), (10., 0.5));
    let axis = Axis {
      scale: Some(olecfsdk::xls::ChartValueRangeRecord {
        minimum_bits: 0,
        maximum_bits: 8f64.to_bits(),
        major_unit_bits: 5f64.to_bits(),
        minor_unit_bits: 0,
        cross_value_bits: 0,
        flags: ScaleFlags::AUTO_MINIMUM | ScaleFlags::AUTO_MINOR | ScaleFlags::AUTO_CROSS,
      }),
      ..Default::default()
    };
    let ticks = scale(&axis, [5.].into_iter(), true).unwrap();
    assert_eq!(shared_chart::axis_tick_values(ticks), vec![-2., 3., 8.]);
  }

  #[test]
  fn numeric_looking_chart_labels_retain_the_linked_type() {
    use super::super::x::CellValues;
    let label = |kind| {
      CalcCell::from_binary_value(
        CellAddress { col: 0, row: 0 },
        0,
        Some(kind),
        Some("000000000".into()),
      )
    };
    assert_eq!(label_number(&label(CellValues::Number)), Some(0.));
    assert_eq!(label_number(&label(CellValues::SharedString)), None);
    assert_eq!(label_number(&label(CellValues::String)), None);
  }

  #[test]
  fn signed_column_stacks_share_a_denominator_but_keep_separate_baselines() {
    let mut row = [2., -1., 1., -4., 0.];
    normalize_percent(&mut row);
    let mut columns = row.map(|_| ColumnStack::default());
    push_column_spans(&mut columns, 0, &row);
    assert_eq!(columns[0].spans[&0], (0., 0.25));
    assert_eq!(columns[1].spans[&0], (0., -0.125));
    assert_eq!(columns[2].spans[&0], (0.25, 0.375));
    assert_eq!(columns[3].spans[&0], (-0.125, -0.625));
    assert!(columns[4].spans.is_empty());
    let scale = stack_scale(&Axis::default(), true, std::iter::empty()).unwrap();
    assert_eq!(
      (scale.minimum, scale.maximum, scale.major_unit),
      (0., 1., 0.1)
    );
  }

  #[test]
  fn scatter_axes_fit_numeric_coordinates_including_constant_series() {
    let axis = Axis::default();
    for (values, expected) in [
      ([4., 5.], [0., 6., 1.]),
      ([4., 4.], [0., 4.5, 0.5]),
      ([0., 0.], [0., 1., 0.1]),
      ([-4., 3.], [-5., 4., 1.]),
      ([-4., -5.], [-6., 0., 1.]),
      ([24., 25.], [23.8, 25.2, 0.2]),
    ] {
      let scale = scale(&axis, values.into_iter(), true).unwrap();
      for (actual, reference) in [scale.minimum, scale.maximum, scale.major_unit]
        .into_iter()
        .zip(expected)
      {
        assert!((actual - reference).abs() < 1e-8, "{values:?}: {scale:?}");
      }
    }
  }

  #[test]
  fn data_table_fits_linked_formats_to_the_point_interval() {
    assert_eq!(table_label(0.7364, Some("0.00%"), 24.66, 8.), "73.64");
    assert_eq!(table_label(0.7364, Some("0.00%"), 25.88, 8.), "73.64%");
    assert_eq!(table_label(102514., Some("#,##0"), 25.88, 8.), "102,51");
    assert_eq!(table_label(102514., Some("#,##0_ "), 25.88, 8.), "102,51");
    assert_eq!(table_label(102514., None, 25.88, 8.), "102514");
    assert_eq!(table_label(6300000., None, 25.88, 8.), "6E+06");
  }

  #[test]
  fn chart_caption_runs_share_utf16_boundaries_with_the_string_table() {
    use olecfsdk::xls::FormatRun;
    let run = |character_index, font_index| FormatRun {
      character_index,
      font_index,
    };
    let caption = Caption {
      text: "軸🌐(x)".into(),
      font: Some(6),
      formats: vec![run(2, 7), run(3, 9), run(6, 0)],
      ..Default::default()
    };
    assert_eq!(caption.runs(), [("軸🌐", Some(6)), ("(x)", Some(9))]);
  }
}
