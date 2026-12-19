//! Native MS-XLS chart records. Begin/End delimit ownership of
//! formatting records. SIIndex selects a separate sparse series cache.
use ooxmlsdk::sdk::SdkType;
use std::collections::HashMap;

use olecfsdk::xls::{
  BiffRecordData as Record, ChartAttachedLabelFlags, ChartDatFlags,
  ChartDataLabelExtContentsFlags as Fields, ChartLineFormatRecord, ChartMarkerFormatRecord,
  ChartPositionRecord, ChartValueRangeRecord, EmptyRecordKind, XlsSheetRef, XlsWorkbookView,
};

use super::{CellRange, SharedStringRun, StylesCatalog, binary_text, local_reference, shape};
use crate::model::RgbColor;
use crate::{LayoutError, Result};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::xlsx) struct ObjectFrame {
  pub fill: Option<RgbColor>,
  pub stroke: Option<(RgbColor, f32)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::xlsx) struct LineExtras {
  pub group: u16,
  pub high_low: Option<ChartLineFormatRecord>,
  pub bars: Vec<DropBar>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::xlsx) struct DropBar {
  pub gap_percent: i16,
  pub area: Option<olecfsdk::xls::ChartAreaFormatRecord>,
  pub line: Option<ChartLineFormatRecord>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::xlsx) struct Chart {
  pub biff5: bool,
  pub object_frame: Option<ObjectFrame>,
  pub style_id: Option<u8>,
  pub series: Vec<Series>,
  pub columns: Option<olecfsdk::xls::ChartBarRecord>,
  pub area: Option<olecfsdk::xls::ChartAreaRecordFlags>,
  pub category_range: Option<olecfsdk::xls::ChartLabelRangeRecord>,
  pub pie: Option<olecfsdk::xls::ChartPieRecord>,
  pub view: Option<olecfsdk::xls::Chart3DRecord>,
  pub surface: Option<olecfsdk::xls::ChartSurfFlags>,
  pub height_percent: Option<f64>,
  pub perspective: Option<i16>,
  pub category_options: Option<olecfsdk::xls::ChartAxisOptionsRecord>,
  pub vary_colors: bool,
  pub layout: Option<olecfsdk::xls::CrtLayout12ARecord>,
  pub frame: Option<ChartLineFormatRecord>,
  pub frame_outline: Option<Box<a::Outline>>,
  pub frame_drawing_fill: Option<a::ShapePropertiesChoice2>,
  pub print_size: Option<u16>,
  pub frame_fill: Option<olecfsdk::xls::ChartAreaFormatRecord>,
  pub legend_fill: Option<olecfsdk::xls::ChartAreaFormatRecord>,
  pub legend_frame: Option<ChartLineFormatRecord>,
  pub legend_font: Option<u16>,
  pub legend: Option<olecfsdk::xls::ChartLegendRecord>,
  pub legend_shadow: bool,
  pub line_extras: Vec<LineExtras>,
  pub legend_position: Option<ChartPositionRecord>,
  pub legend_layout: Option<olecfsdk::xls::CrtLayout12Record>,
  pub font_bases: Vec<olecfsdk::xls::ChartFontBasisRecord>,
  pub plot_growth: Option<olecfsdk::xls::ChartPlotGrowthRecord>,
  pub plot_fill: Option<olecfsdk::xls::ChartAreaFormatRecord>,
  pub plot_brush: Option<GelFill>,
  pub axes: [Axis; 2],
  pub horizontal: Axis,
  pub secondary_horizontal: Option<Axis>,
  pub depth: Axis,
  pub automatic_title: bool,
  pub title: Caption,
  pub plot: Option<ChartPositionRecord>,
  pub plot_frame: Option<ChartLineFormatRecord>,
  pub table: Option<ChartDatFlags>,
  pub table_font: Option<u16>,
  pub default_font: Option<u16>,
  pub unscaled_font: Option<u16>,
  pub empty_cells: u16,
  pub saved_plot: Option<[u32; 4]>,
  pub overlays: Vec<Overlay>,
  pub extent: Option<(f32, f32)>,
  pub zoom: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::xlsx) struct Overlay {
  pub kind: u16,
  pub anchor: [u16; 4],
  pub adjustments: [Option<i32>; 2],
  pub runs: Vec<SharedStringRun>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::xlsx) struct Series {
  pub columns: Option<olecfsdk::xls::ChartBarRecord>,
  pub name: String,
  pub group: u16,
  pub plot_order: Option<u16>,
  pub axis: usize,
  pub count: usize,
  pub category_grid: Option<CategoryGrid>,
  pub style: SeriesFormat,
  pub points: HashMap<u16, SeriesFormat>,
  pub labels: HashMap<u16, Caption>,
  pub scatter: bool,
  pub links: [SeriesLink; 3],
  pub values: HashMap<u16, f64>,
  pub categories: HashMap<u16, String>,
  pub error_bars: Vec<ErrorBar>,
  pub trendlines: Vec<Trendline>,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::xlsx) struct Trendline {
  pub options: olecfsdk::xls::ChartSeriesAuxTrendRecord,
  pub line: Option<ChartLineFormatRecord>,
  pub caption: Option<Caption>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::xlsx) struct SeriesLink {
  pub source: Option<(u16, CellRange)>,
  pub number_format: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::xlsx) struct CategoryGrid {
  pub levels: usize,
  points_in_rows: bool,
}

impl CategoryGrid {
  pub(in crate::xlsx) fn index(self, count: usize, point: usize, level: usize) -> u16 {
    let index = if self.points_in_rows {
      point * self.levels + level
    } else {
      level * count + point
    };
    // The checked product below is the 16-bit cValx.
    index as u16
  }

  // In a hierarchical source MS-XLS Series.cValx counts the cells in
  // BRAI, while cValy is the number of slots along the axis. The value
  // range disambiguates square category ranges.
  fn new(record: &olecfsdk::xls::ChartSeriesRecord, links: &[SeriesLink; 3]) -> Option<Self> {
    let (_, range) = links[2].source?;
    let columns = range.end.col - range.start.col + 1;
    let rows = range.end.row - range.start.row + 1;
    if columns <= 1 || rows <= 1 || rows.checked_mul(columns)? != u32::from(record.category_count) {
      return None;
    }
    let count = u32::from(record.value_count);
    let horizontal = links[1]
      .source
      .is_some_and(|(_, values)| values.start.row == values.end.row);
    let points_in_rows = rows == count && (columns != count || !horizontal);
    if !points_in_rows && columns != count {
      return None;
    }
    Some(Self {
      levels: if points_in_rows { columns } else { rows } as usize,
      points_in_rows,
    })
  }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::xlsx) struct ErrorBar {
  pub options: olecfsdk::xls::ChartSeriesAuxErrorBarRecord,
  pub outline: Option<Box<a::Outline>>,
  pub line: Option<ChartLineFormatRecord>,
  pub link: Option<(u16, CellRange)>,
  pub values: HashMap<u16, f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::xlsx) struct Axis {
  pub font: Option<u16>,
  pub outline: Option<Box<a::Outline>>,
  pub grid_outline: Option<Box<a::Outline>>,
  pub ticks: Option<olecfsdk::xls::ChartTickRecord>,
  pub line: Option<ChartLineFormatRecord>,
  pub title: Caption,
  pub scale: Option<ChartValueRangeRecord>,
  pub number_format: Option<u16>,
  pub gridlines: Option<ChartLineFormatRecord>,
  pub surface_outline: Option<ChartLineFormatRecord>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::xlsx) struct Caption {
  pub text: String,
  pub rotation: u16,
  pub font: Option<u16>,
  pub formats: Vec<olecfsdk::xls::FormatRun>,
  pub position: Option<ChartPositionRecord>,
  pub layout: Option<olecfsdk::xls::CrtLayout12Record>,
  pub number_format: Option<u16>,
  pub separator: Option<String>,
  pub label_fields: Option<Fields>,
}

impl Caption {
  pub(in crate::xlsx) fn runs(&self) -> Vec<(&str, Option<u16>)> {
    super::font_runs(&self.text, &self.formats, |text, id| {
      (text, id.or(self.font))
    })
  }
}

fn frame_style(
  records: &[&Record],
) -> (
  Option<olecfsdk::xls::ChartAreaFormatRecord>,
  Option<ChartLineFormatRecord>,
) {
  let fill = records.iter().find_map(|record| match record {
    Record::ChartAreaFormat(fill) => Some(*fill),
    _ => None,
  });
  let line = records.iter().find_map(|record| match record {
    Record::ChartLineFormat(line) => Some(*line),
    _ => None,
  });
  (fill, line)
}

// Yield direct children only. A block's contents stay borrowed and an
// unterminated block cannot run past its owning substream.
fn groups<'a>(
  mut records: &'a [&'a Record],
) -> impl Iterator<Item = (&'a Record, &'a [&'a Record])> {
  use EmptyRecordKind::{ChartBegin, ChartEnd};
  std::iter::from_fn(move || {
    let (head, rest) = records.split_first()?;
    records = rest;
    if !matches!(
      rest.first(),
      Some(Record::Empty {
        kind: ChartBegin,
        ..
      })
    ) {
      return Some((*head, &rest[..0]));
    }
    let mut depth = 1usize;
    for (index, record) in rest.iter().enumerate().skip(1) {
      match record {
        Record::Empty {
          kind: ChartBegin, ..
        } => depth += 1,
        Record::Empty { kind: ChartEnd, .. } => {
          depth -= 1;
          if depth == 0 {
            records = &rest[index + 1..];
            return Some((*head, &rest[1..index]));
          }
        }
        _ => {}
      }
    }
    records = &[];
    Some((*head, &rest[1..]))
  })
}

pub(super) fn read(
  workbook: &XlsWorkbookView<'_>,
  sheet: XlsSheetRef<'_>,
  styles: &StylesCatalog,
) -> Result<Chart> {
  let records = sheet
    .direct_records()
    .map(|record| &record.data)
    .collect::<Vec<_>>();
  let mut chart = read_records(workbook, &records)?;
  chart.overlays = read_overlays(sheet, styles);
  Ok(chart)
}

// In a worksheet each chart Obj owns a following BOF/EOF substream.
// Keep its SIIndex cache out of the host worksheet's cell records.
pub(super) fn embedded<'a>(
  workbook: &'a XlsWorkbookView<'_>,
  sheet: XlsSheetRef<'a>,
) -> impl Iterator<Item = Option<Chart>> + 'a {
  let parent = sheet.substream();
  parent
    .children
    .iter()
    .filter(|node| node.kind == olecfsdk::xls::BiffSubstreamKind::ChartSheet)
    .map(move |node| {
      let start = node
        .record_range
        .start
        .checked_sub(parent.record_range.start)?;
      let end = node
        .record_range
        .end
        .checked_sub(parent.record_range.start)?;
      let records = sheet
        .records()
        .get(start..end)?
        .iter()
        .map(|r| &r.data)
        .collect::<Vec<_>>();
      read_records(workbook, &records).ok()
    })
}

fn read_records(workbook: &XlsWorkbookView<'_>, records: &[&Record]) -> Result<Chart> {
  let biff5 = workbook.workbook().tree.stream.is_biff5();
  let mut chart = Chart {
    biff5,
    ..Chart::default()
  };
  let mut manual_plot = false;
  let mut chart_groups = HashMap::new();
  let mut auxiliary = Vec::new();
  let mut cache = 0;
  for (record, children) in groups(records) {
    match record {
      // MS-XLS XmlTkStyle belongs to the chart space, outside the
      // Chart/Begin group. A second token chain can follow the style.
      Record::CrtMlFrt(ext) if ext.chain.parent == 2 => {
        for token in &ext.chain.records {
          if let (3, olecfsdk::xls::XmlTkData::DWord(id @ 1..=48)) = (token.tag, &token.data) {
            chart.style_id = Some(*id as u8);
          }
        }
      }
      Record::FixedU16 {
        kind: olecfsdk::xls::FixedU16RecordKind::PrintSize,
        value,
      } => {
        chart.print_size.get_or_insert(*value);
      }
      Record::ChartFontBasis(basis) => chart.font_bases.push(*basis),
      Record::Chart(frame) => {
        if frame.width > 0 && frame.height > 0 {
          chart.extent = Some((frame.width as f32 / 65536., frame.height as f32 / 65536.));
        }
        let mut default_text = None;
        for (element, block) in groups(children) {
          match element {
            Record::ChartDefaultText(record) => default_text = Some(record.category_data_type),
            Record::CrtLayout12A(layout) => chart.layout = Some(*layout),
            Record::ChartFrame(_) => {
              if let Some(shape) = block.iter().find_map(|record| match record {
                Record::ShapePropsStream(props) if props.object_context == 0 => {
                  shape_properties(props)
                }
                _ => None,
              }) {
                chart.frame_outline = shape.outline;
                chart.frame_drawing_fill = shape.shape_properties_choice2;
              }
              (chart.frame_fill, chart.frame) = frame_style(block);
            }
            Record::ChartPlotGrowth(growth) => chart.plot_growth = Some(*growth),
            Record::Scl(s) if s.denominator != 0 && s.numerator != 0 => {
              chart.zoom = Some(s.numerator as f32 / s.denominator as f32);
            }

            Record::ChartSeries(s) | Record::ChartSeriesCompatibility { value: s, .. } => {
              if let Some(parent) = block.iter().find_map(|r| match r {
                Record::ChartSeriesParent(p) => Some(p.series_index),
                _ => None,
              }) {
                let options = block.iter().copied().find(|r| {
                  matches!(
                    r,
                    Record::ChartSeriesAuxErrorBar(_) | Record::ChartSeriesAuxTrend(_)
                  )
                });
                auxiliary.push((chart.series.len(), parent, options));
              }
              chart.series.push(read_series(workbook, block, s));
            }
            Record::ChartSheetProperties(p) => {
              chart.empty_cells = p.empty_cell_display_mode;
              // MS-XLS 2.4.261 ShtProps: fAlwaysAutoPlotArea selects
              // the stored Pos when set, despite its historical name.
              manual_plot = p
                .flags
                .contains(olecfsdk::xls::ChartSheetPropertyFlags::AUTO_PLOT_AREA);
            }
            Record::ChartAxisParent(parent) => {
              let index = usize::from(parent.axis_group);
              // Excel still uses the legacy inner rectangle to re-anchor
              // OfficeArt objects. These words do not set the new axes.
              if index == 0 && parent.unused3 > 0 && parent.unused4 > 0 {
                chart.saved_plot = Some([
                  parent.unused1,
                  parent.unused2,
                  parent.unused3,
                  parent.unused4,
                ]);
              }
              if index < chart.axes.len() {
                chart.read_axis_group(index, block, &mut chart_groups);
              }
            }
            Record::ChartDat(data) => {
              chart.table = Some(data.flags);
              chart.table_font = font_index(block);
            }
            Record::ChartText(text) => {
              let (caption, target) = read_text(block);
              // MS-XLS 2.4.88. An unscaled legend may inherit a different
              // FontX from the scaled axis labels in the following group.
              if default_text.take() == Some(2) {
                chart.unscaled_font = caption.font;
              }
              match target {
                Some(link)
                  if link.object_type == 1
                    && !text.flags.contains(olecfsdk::xls::ChartTextFlags::DELETED) =>
                {
                  chart.automatic_title = text
                    .flags
                    .contains(olecfsdk::xls::ChartTextFlags::AUTO_TEXT);
                  chart.title = caption;
                }
                Some(link) if link.object_type == 4 => {
                  let Some(series) = chart.series.get_mut(usize::from(link.series_index)) else {
                    continue;
                  };
                  let format = if link.category_index == u16::MAX {
                    &mut series.style
                  } else {
                    series.points.entry(link.category_index).or_default()
                  };
                  // MS-XLS Text.dlp occupies the low nibble of the word
                  // that also holds the reading direction.
                  format.label_position = Some((text.reading_order_flags & 0x0f) as u8);
                  if text.flags.contains(olecfsdk::xls::ChartTextFlags::DELETED) {
                    format.label_fields = Some(Fields::empty());
                  } else {
                    // DataLabExtContents supersedes the legacy AttachedLabel
                    // bits, and can specify a separator for each point.
                    format.label_fields = caption.label_fields.or(format.label_fields);
                    series.labels.insert(link.category_index, caption);
                  }
                }
                None => chart.default_font = caption.font.or(chart.default_font),
                _ => {}
              }
            }
            _ => {}
          }
        }
      }
      Record::ChartSeriesIndex(index) => cache = index.index,
      Record::Number(number) => {
        let Some(series) = chart.series.get_mut(usize::from(number.cell.column)) else {
          continue;
        };
        let value = f64::from_bits(number.value_bits);
        if value.is_finite() {
          match cache {
            // Excel 5/95 combines categories and values in one table.
            // Each series occupies a column, with the values below
            // the category slots. BIFF8 separates them with SIIndex.
            0 if biff5 => {
              let row = number.cell.row;
              if let Some(index) = row.checked_sub(series.count as u16) {
                series.values.insert(index, value);
              } else {
                series.categories.insert(row, value.to_string());
              }
            }
            1 => {
              series.values.insert(number.cell.row, value);
            }
            2 => {
              series.categories.insert(number.cell.row, value.to_string());
            }
            _ => {}
          }
        }
      }
      Record::Label(label) if cache == 2 || (biff5 && cache == 0) => {
        if let Some(series) = chart.series.get_mut(usize::from(label.cell.column)) {
          series
            .categories
            .insert(label.cell.row, binary_text(&label.text.characters));
        }
      }
      _ => {}
    }
  }
  // SerParent counts all Series from one, while SIIndex caches and
  // ObjectLink count from zero. Keep their slots through the last cache
  // record. Auxiliary series never supply chart groups or legend entries.
  if !auxiliary.is_empty() {
    for &(slot, parent, options) in &auxiliary {
      let Some((parent, options)) = parent.checked_sub(1).zip(options) else {
        continue;
      };
      let source = &mut chart.series[slot];
      let line = source.style.line;
      match options {
        Record::ChartSeriesAuxErrorBar(options) => {
          let bar = ErrorBar {
            options: *options,
            line,
            outline: source.style.outline.take(),
            link: source.links[1].source,
            values: std::mem::take(&mut source.values),
          };
          if let Some(series) = chart.series.get_mut(usize::from(parent)) {
            series.error_bars.push(bar);
          }
        }
        Record::ChartSeriesAuxTrend(options) => {
          // ObjectLink indexes the auxiliary series, not the parent.
          let caption = source.labels.remove(&u16::MAX);
          if let Some(series) = chart.series.get_mut(usize::from(parent)) {
            series.trendlines.push(Trendline {
              options: *options,
              line,
              caption,
            });
          }
        }
        _ => {}
      }
    }
    let mut slots = auxiliary.into_iter().map(|(i, _, _)| i).peekable();
    chart.series = chart
      .series
      .into_iter()
      .enumerate()
      .filter_map(|(i, s)| slots.next_if_eq(&i).is_none().then_some(s))
      .collect();
  }
  // Excel 5 combination charts retain a second AxisParent even when
  // its value axis is disabled. In that case Excel plots both groups
  // against the primary scale, independently of the category axis.
  let shared_scale = biff5
    && chart.axes[1].line.is_some_and(|line| line.line_style == 5)
    && chart.axes[1].ticks.is_none();
  for series in &mut chart.series {
    let group = chart_groups.get(&series.group).ok_or_else(|| {
      LayoutError::Unsupported(format!(
        "unsupported binary Excel chart group {}",
        series.group
      ))
    })?;
    series.axis = if shared_scale { 0 } else { group.axis };
    series.columns = group.columns;
    series.scatter = group.scatter;
    // MS-XLS 2.2.3.8. Missing series formatting inherits from its CRT.
    series.style.inherit(&group.style);
  }
  // BIFF5 Pos predates the ShtProps switch for automatic plot layout.
  if !biff5 && !manual_plot {
    chart.plot = None;
  }
  if biff5 {
    // Excel upgrades the old palette's light gray (index 47) to silver
    // in both plot and data fills. Indexed BIFF8 colors are unaffected.
    let fills = chart.series.iter_mut().flat_map(|s| {
      std::iter::once(&mut s.style)
        .chain(s.points.values_mut())
        .map(|style| &mut style.area)
    });
    for area in fills
      .chain([
        &mut chart.plot_fill,
        &mut chart.legend_fill,
        &mut chart.frame_fill,
      ])
      .flatten()
    {
      if area.foreground_rgb == 0xe3e3e3 {
        area.foreground_rgb = 0xc0c0c0;
      }
    }
  }
  Ok(chart)
}

fn read_overlays(sheet: XlsSheetRef<'_>, styles: &StylesCatalog) -> Vec<Overlay> {
  let mut overlays = Vec::new();
  for drawing in sheet.drawings() {
    let mut hosts = drawing.host_records();
    for children in shape::containers(&drawing.value().data) {
      let Some(txo) = shape::take_textbox(children, &mut hosts) else {
        continue;
      };
      let Some([left, _, top, _, right, _, bottom, _]) = shape::anchor(children) else {
        continue;
      };
      let kind = shape::shape(children).map_or(0, |(kind, _)| kind);
      let anchor = [left, top, right, bottom];
      let mut adjustments = [None; 2];
      for (id, value) in shape::properties(children) {
        if let 0x147..=0x148 = id {
          adjustments[usize::from(id - 0x147)] = Some(value as i32);
        }
      }
      let runs = shape::text_runs(txo, styles);
      overlays.push(Overlay {
        kind,
        anchor,
        adjustments,
        runs,
      });
    }
  }
  overlays
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::xlsx) struct LinearFill {
  pub stops: Vec<olecfsdk::office_art::OfficeArtShadeColor>,
  pub angle: f32,
  pub focus: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::xlsx) enum GelFill {
  Solid(u32),
  Linear(LinearFill),
}

impl GelFill {
  fn read(frame: &olecfsdk::office_art::OfficeArtStream) -> Option<Self> {
    use olecfsdk::office_art::{
      OfficeArtArrayData, OfficeArtPropertyValue, OfficeArtShadeColor, shape_properties,
    };
    // GelFrame contains an OfficeArtFOPT. Excel prefers fillShadeColors
    // to the two fallback colors, including for a two-stop gradient.
    let mut kind = 0;
    let mut front = None;
    let mut back = None;
    let mut angle = 0.;
    let mut focus = 0.;
    for (id, value) in shape::properties(&frame.records) {
      match id {
        0x180 => kind = value,
        0x181 => front = Some(value),
        0x183 => back = Some(value),
        0x18b => angle = value as i32 as f32 / 65536.,
        0x18c => focus = value as i32 as f32 / 100.,
        _ => {}
      }
    }
    if kind == 0 {
      // A solid OfficeArt brush preserves the original RGB even when
      // AreaFormat has been reduced to the nearest workbook palette slot.
      return front.map(Self::Solid);
    }
    if !matches!(kind, 4 | 7) {
      return None;
    }
    let colors = shape_properties(&frame.records)
      .rev()
      .find_map(|prop| match &prop.value {
        OfficeArtPropertyValue::Array { value, .. } if prop.property_id == 0x197 => {
          match &value.data {
            OfficeArtArrayData::ShadeColors(stops) if stops.len() >= 2 => Some(stops),
            _ => None,
          }
        }
        _ => None,
      });
    let stops = match colors {
      Some(stops) => stops.clone(),
      None => vec![
        OfficeArtShadeColor {
          color: front?,
          position: 0,
        },
        OfficeArtShadeColor {
          color: back?,
          position: 65536,
        },
      ],
    };
    Some(Self::Linear(LinearFill {
      stops,
      angle,
      focus,
    }))
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::xlsx) struct SeriesFormat {
  pub line: Option<ChartLineFormatRecord>,
  pub outline: Option<Box<a::Outline>>,
  pub drawing_fill: Option<a::ShapePropertiesChoice2>,
  pub effects: Option<a::ShapePropertiesChoice3>,
  pub area: Option<olecfsdk::xls::ChartAreaFormatRecord>,
  pub fill: Option<GelFill>,
  pub shadow: Option<bool>,
  pub marker_shape: Option<Box<a::ShapeProperties>>,
  pub marker: Option<ChartMarkerFormatRecord>,
  pub label_fields: Option<Fields>,
  pub label_position: Option<u8>,
  pub explosion: Option<i16>,
  pub automatic_fill: bool,
}

fn shape_properties(props: &olecfsdk::xls::ShapePropsStreamRecord) -> Option<a::ShapeProperties> {
  a::ShapeProperties::from_bytes(&props.xml).ok()
}

impl SeriesFormat {
  pub(in crate::xlsx) fn shows_value(&self) -> bool {
    self
      .label_fields
      .is_some_and(|flags| flags.contains(Fields::VALUE))
  }

  fn read(records: &[&Record]) -> Self {
    let mut style = Self::default();
    for (record, _) in groups(records) {
      match record {
        Record::ChartLineFormat(line) => style.line = Some(*line),
        Record::ChartAreaFormat(area) => style.area = Some(*area),
        Record::GelFrame(frame) => style.fill = GelFill::read(frame),
        Record::ChartSeriesFormat(format) => {
          style.shadow = Some(
            format
              .flags
              .contains(olecfsdk::xls::ChartSeriesFormatFlags::SHADOW),
          );
        }
        Record::ChartMarkerFormat(marker) => style.marker = Some(*marker),
        Record::ChartPieFormat(pie) => style.explosion = Some(pie.explode_percent),
        // The legacy AreaFormat is a fallback for old readers. An empty
        // Office 2007 shape style inherits the chart palette.
        // MS-XLS ShapePropsStream.wObjContext in SS identifies the series
        // and its markers independently. A marker stroke must never
        // enable a line between scatter points.
        Record::ShapePropsStream(props) if props.object_context == 1 => {
          style.marker_shape = shape_properties(props).map(Box::new);
        }
        Record::ShapePropsStream(props) if props.object_context == 0 => {
          if props.xml.is_empty() {
            style.automatic_fill = true;
          } else if let Some(shape) = shape_properties(props) {
            style.automatic_fill = shape.shape_properties_choice2.is_none();
            style.drawing_fill = shape.shape_properties_choice2;
            style.effects = shape.shape_properties_choice3;
            style.outline = shape.outline;
          }
        }
        Record::ChartAttachedLabel(label) => {
          use ChartAttachedLabelFlags as Old;
          let mut fields = Fields::empty();
          fields.set(Fields::VALUE, label.flags.contains(Old::SHOW_VALUE));
          fields.set(
            Fields::CATEGORY_NAME,
            label
              .flags
              .intersects(Old::SHOW_LABEL | Old::SHOW_LABEL_AND_PERCENT),
          );
          fields.set(
            Fields::PERCENT,
            label
              .flags
              .intersects(Old::SHOW_PERCENT | Old::SHOW_LABEL_AND_PERCENT),
          );
          fields.set(
            Fields::SERIES_NAME,
            label.flags.contains(Old::SHOW_SERIES_NAME),
          );
          style.label_fields = Some(fields);
        }
        _ => {}
      }
    }
    style
  }
  fn inherit(&mut self, group: &Self) {
    self.line = self.line.or(group.line);
    if self.outline.is_none() {
      self.outline.clone_from(&group.outline);
    }
    if self.area.is_none() && self.fill.is_none() {
      self.area = group.area;
      self.fill.clone_from(&group.fill);
      if self.drawing_fill.is_none() {
        self.drawing_fill.clone_from(&group.drawing_fill);
      }
    }
    if self.effects.is_none() {
      self.effects.clone_from(&group.effects);
    }
    self.shadow = self.shadow.or(group.shadow);
    self.marker = self.marker.or(group.marker);
    if self.marker_shape.is_none() {
      self.marker_shape.clone_from(&group.marker_shape);
    }
    self.label_fields = self.label_fields.or(group.label_fields);
    self.explosion = self.explosion.or(group.explosion);
  }
}

struct ChartGroup {
  columns: Option<olecfsdk::xls::ChartBarRecord>,
  axis: usize,
  scatter: bool,
  style: SeriesFormat,
}

impl Axis {
  // MS-XLS Tick.fAutoRot overrides both saved rotation fields.
  pub(in crate::xlsx) fn label_rotation(&self) -> Option<f32> {
    let tick = self.ticks?;
    if tick
      .flags
      .contains(olecfsdk::xls::ChartTickFlags::AUTO_ROTATION)
    {
      return None;
    }
    Some(
      crate::xlsx::text::cell_text_rotation_degrees(tick.text_rotation.into()).unwrap_or_default(),
    )
  }

  pub(in crate::xlsx) fn labels_visible(&self) -> bool {
    self.ticks.is_none_or(|ticks| ticks.label_position != 0)
  }

  pub(in crate::xlsx) fn deleted(&self) -> bool {
    self.line.is_some_and(|l| l.line_style == 5)
      && self.ticks.is_some_and(|t| t.label_position == 3)
  }

  fn read_scale(&mut self, contents: &[&Record]) {
    let mut line_kind = None;
    for (record, _) in groups(contents) {
      match record {
        Record::ChartTick(tick) => self.ticks = Some(*tick),
        Record::ChartFont(font) => self.font = Some(font.font_index),
        Record::ShapePropsStream(props) => {
          let (line, target) = match props.object_context {
            0 => (self.line.as_ref(), &mut self.outline),
            1 => (self.gridlines.as_ref(), &mut self.grid_outline),
            _ => continue,
          };
          if props.matches_axis_line(line) {
            // A valid empty stream inherits the chart theme. With no
            // stream or a stale checksum, LineFormat owns the stroke.
            *target = if props.xml.is_empty() {
              Some(Box::default())
            } else {
              shape_properties(props).map(|s| s.outline.unwrap_or_default())
            };
          }
        }
        Record::ChartValueRange(scale) => self.scale = Some(*scale),
        Record::ChartNumberFormatIndex(fmt) => self.number_format = Some(fmt.format_index),
        Record::ChartAxisLine(line) => line_kind = Some(line.line_kind),
        Record::ChartLineFormat(format) => match line_kind.take() {
          Some(0) => self.line = Some(*format),
          Some(1) => self.gridlines = Some(*format),
          // MS-XLS 2.2.3.6. The category axis owns the walls and
          // the value axis owns the floor.
          Some(3) => self.surface_outline = Some(*format),
          _ => {}
        },
        _ => {}
      }
    }
  }
}

impl Chart {
  pub(in crate::xlsx) fn horizontal_bars(&self) -> bool {
    self
      .columns
      .is_some_and(|bar| bar.flags.contains(olecfsdk::xls::ChartBarFlags::HORIZONTAL))
  }

  pub(in crate::xlsx) fn between_categories(&self) -> bool {
    self.category_range.is_some_and(|range| {
      range
        .flags
        .contains(olecfsdk::xls::ChartLabelRangeFlags::BETWEEN_CATEGORIES)
    })
  }

  pub(in crate::xlsx) fn font_basis(
    &self,
    id: Option<u16>,
  ) -> Option<&olecfsdk::xls::ChartFontBasisRecord> {
    let id = id?;
    self
      .font_bases
      .iter()
      .find(|b| b.font_index as u16 == id && b.x_basis > 0 && b.y_basis > 0 && b.height_basis > 0)
  }

  fn read_axis_group(
    &mut self,
    index: usize,
    block: &[&Record],
    chart_groups: &mut HashMap<u16, ChartGroup>,
  ) {
    let axis = &mut self.axes[index];
    for (item, contents) in groups(block) {
      match item {
        Record::ChartPosition(pos) if index == 0 && pos.x2 > 0 && pos.y2 > 0 => {
          self.plot = Some(*pos)
        }
        Record::ChartFrame(_) if index == 0 => {
          (self.plot_fill, self.plot_frame) = frame_style(contents);
          self.plot_brush = contents.iter().find_map(|r| match r {
            Record::GelFrame(frame) => GelFill::read(frame),
            _ => None,
          });
        }
        Record::ChartFormat(group) => {
          use olecfsdk::xls::ChartBarFlags;
          let mut columns = None;
          let mut scatter = None;
          let mut style = SeriesFormat::default();
          let mut default_text = None;
          let mut extras = LineExtras {
            group: group.drawing_order,
            ..Default::default()
          };
          let mut line_kind = None;
          for (item, children) in groups(contents) {
            match item {
              // Excel 5 stores the default axis font under ChartFormat.
              Record::ChartDefaultText(text) => default_text = Some(text.category_data_type),
              Record::ChartText(_) if self.biff5 && default_text.take() == Some(2) => {
                self.default_font = self.default_font.or_else(|| font_index(children));
              }
              Record::ChartPie(pie) => {
                self.pie = Some(*pie);
                self.vary_colors = group
                  .flags
                  .contains(olecfsdk::xls::ChartFormatFlags::VARIED);
                scatter = Some(false);
              }
              Record::Chart3D(view) => self.view = Some(*view),
              Record::ChartSurf(surface) => {
                if surface
                  .flags
                  .contains(olecfsdk::xls::ChartSurfFlags::FILL_SURFACE)
                  && contents.iter().any(|record| {
                    matches!(record, Record::Chart3D(view)
                      if view.elevation == 90 && view.rotation == 0 && view.field_of_view == 0)
                  })
                {
                  self.surface = Some(surface.flags);
                  scatter = Some(false);
                }
              }
              Record::CrtMlFrt(ext) if ext.chain.parent == 0x37 => {
                use olecfsdk::xls::XmlTkData;
                for token in &ext.chain.records {
                  match (token.tag, &token.data) {
                    // MS-XLS XmlTkPerspectiveFrt overrides Chart3d.pcDist.
                    (0x4d, XmlTkData::DWord(v)) if (0..=200).contains(v) => {
                      self.perspective = Some(*v as i16);
                    }
                    (0x65, XmlTkData::Double { value_bits, .. }) => {
                      let v = f64::from_bits(*value_bits);
                      self.height_percent = (v.is_finite() && v >= 5.).then_some(v);
                    }
                    _ => {}
                  }
                }
              }
              Record::ChartArea(area) => {
                self.area = Some(area.flags);
                scatter = Some(false);
              }
              Record::ChartLine(_) => {
                scatter = Some(false);
              }
              Record::ChartBar(bar)
                if !bar
                  .flags
                  .intersects(ChartBarFlags::HORIZONTAL | ChartBarFlags::STACKED)
                  || !contents.iter().any(|r| matches!(r, Record::Chart3D(_))) =>
              {
                columns = Some(*bar);
                self.columns = columns;
                scatter = Some(false);
              }
              Record::ChartScatter(s)
                if !s.flags.contains(olecfsdk::xls::ChartScatterFlags::BUBBLES) =>
              {
                scatter = Some(true)
              }
              Record::ChartDataFormat(_) => style = SeriesFormat::read(children),
              // MS-XLS 2.4.92 and 2.4.68. The first DropBar is for rising
              // values and the second for falling values. Each CrtLine
              // owns the LineFormat immediately after it in the group.
              Record::ChartDropBar(bar) if extras.bars.len() < 2 => {
                let (area, line) = frame_style(children);
                extras.bars.push(DropBar {
                  gap_percent: bar.gap_width_percent,
                  area,
                  line,
                });
              }
              Record::ChartCrtLine(kind) => line_kind = Some(kind.line_type),
              Record::ChartLineFormat(line) if line_kind.take() == Some(1) => {
                extras.high_low = Some(*line)
              }
              Record::ChartLegend(legend) => {
                self.legend = Some(*legend);
                self.legend_font = font_index(children);
                if let Some((flags, frame)) =
                  groups(children).find_map(|(record, contents)| match record {
                    Record::ChartFrame(frame) => Some((frame, contents)),
                    _ => None,
                  })
                {
                  self.legend_shadow = flags.border_type == 4;
                  (self.legend_fill, self.legend_frame) = frame_style(frame);
                }
                self.legend_layout = groups(children).find_map(|(record, _)| match record {
                  Record::CrtLayout12(layout) => Some(*layout),
                  _ => None,
                });
                self.legend_position = groups(children).find_map(|(record, _)| match record {
                  Record::ChartPosition(pos) => Some(*pos),
                  _ => None,
                });
              }
              _ => {}
            }
          }
          if extras.high_low.is_some() || extras.bars.len() == 2 {
            self.line_extras.push(extras);
          }
          if let Some(scatter) = scatter {
            // Automatic LineFormat and MarkerFormat in a scatter group's
            // defaults can cache stale weights and sizes. Leave these
            // unset so each series gets its own palette slot and symbol.
            if scatter {
              style.line = style
                .line
                .filter(|l| !l.flags.contains(olecfsdk::xls::ChartLineFlags::AUTO));
              style.marker = style
                .marker
                .filter(|m| !m.flags.contains(olecfsdk::xls::ChartMarkerFlags::AUTO));
            }
            chart_groups.insert(
              group.drawing_order,
              ChartGroup {
                columns,
                axis: index,
                scatter,
                style,
              },
            );
          }
        }
        Record::ChartText(text) if !text.flags.contains(olecfsdk::xls::ChartTextFlags::DELETED) => {
          let (mut label, target) = read_text(contents);
          label.rotation = text.rotation;
          match target.map(|link| link.object_type) {
            Some(2) => axis.title = label,
            Some(3) if index == 0 => self.horizontal.title = label,
            _ => {}
          }
        }
        Record::ChartAxis(info) if info.axis_type == 0 && index == 0 => {
          self.horizontal.read_scale(contents);
          self.category_range = contents.iter().find_map(|record| match record {
            Record::ChartLabelRange(range) => Some(*range),
            _ => None,
          });
          self.category_options = contents.iter().find_map(|record| match record {
            Record::ChartAxisOptions(opts) => Some(*opts),
            _ => None,
          });
        }
        Record::ChartAxis(info) if info.axis_type == 0 => {
          self
            .secondary_horizontal
            .get_or_insert_default()
            .read_scale(contents);
        }
        Record::ChartAxis(info) if info.axis_type == 1 => axis.read_scale(contents),
        Record::ChartAxis(info) if info.axis_type == 2 && index == 0 => {
          self.depth.read_scale(contents)
        }
        _ => {}
      }
    }
  }
}

fn read_series(
  workbook: &XlsWorkbookView<'_>,
  block: &[&Record],
  record: &olecfsdk::xls::ChartSeriesRecord,
) -> Series {
  let mut series = Series {
    count: usize::from(record.value_count),
    ..Series::default()
  };
  for (record, children) in groups(block) {
    match record {
      Record::ChartSeriesText(t) => series.name = binary_text(&t.text.characters),
      Record::ChartSeriesGroupIndex(g) => series.group = g.chart_group_index,
      Record::ChartLinkedData(data) => {
        let Some(link) = series.links.get_mut(usize::from(data.link_type)) else {
          continue;
        };
        // MS-XLS BRAI.fUnlinkedIfmt selects the record's ifmt. Otherwise
        // the referenced cells supply their own formats, even if ifmt is 0.
        link.number_format = data
          .flags
          .contains(olecfsdk::xls::ChartLinkedDataFlags::CUSTOM_NUMBER_FORMAT)
          .then_some(data.number_format_index);
        if data.reference_type == 2
          && data.formula.unparsed_tail.is_empty()
          && let [token] = data.formula.tokens.as_slice()
        {
          link.source = local_reference(workbook, &token.data);
        }
      }
      Record::ChartDataFormat(data) if data.point_index == u16::MAX => {
        series.plot_order = Some(data.series_number);
        series.style = SeriesFormat::read(children);
      }
      Record::ChartDataFormat(data) => {
        series
          .points
          .insert(data.point_index, SeriesFormat::read(children));
      }
      _ => {}
    }
  }
  series.category_grid = CategoryGrid::new(record, &series.links);
  // The number of observations is cValy. A category reference may
  // extend past the last value or span several levels. Keep cValx as a
  // fallback for charts with only a category cache.
  if record.value_count == 0 && series.category_grid.is_none() {
    series.count = usize::from(record.category_count);
  }
  series
}

fn font_index(records: &[&Record]) -> Option<u16> {
  records.iter().find_map(|r| match r {
    Record::ChartFont(font) => Some(font.font_index),
    _ => None,
  })
}

fn read_text(block: &[&Record]) -> (Caption, Option<olecfsdk::xls::ChartObjectLinkRecord>) {
  let mut caption = Caption {
    font: font_index(block),
    ..Caption::default()
  };
  let mut target = None;
  for record in block {
    match record {
      Record::ChartSeriesText(source) => caption.text = binary_text(&source.text.characters),
      Record::ChartObjectLink(link) => target = Some(*link),
      Record::ChartAlRuns(runs) => caption.formats.clone_from(&runs.runs),
      Record::ChartPosition(position) => caption.position = Some(*position),
      Record::CrtLayout12(layout) => caption.layout = Some(*layout),
      Record::ChartDataLabelExtContents(contents) => {
        caption.label_fields = Some(contents.flags);
        caption.separator = contents
          .separator
          .text
          .as_ref()
          .map(|t| binary_text(&t.characters));
      }
      Record::ChartLinkedData(link)
        if link
          .flags
          .contains(olecfsdk::xls::ChartLinkedDataFlags::CUSTOM_NUMBER_FORMAT) =>
      {
        caption.number_format = Some(link.number_format_index);
      }
      _ => {}
    }
  }
  (caption, target)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::xlsx::worksheet::CellAddress;

  #[test]
  fn square_category_grid_follows_the_value_range_orientation() {
    let range = |row, col| {
      Some((
        0,
        CellRange::new(CellAddress { row: 1, col: 1 }, CellAddress { row, col }),
      ))
    };
    let mut series = olecfsdk::xls::ChartSeriesRecord {
      category_count: 9,
      value_count: 3,
      category_data_type: 1,
      value_data_type: 1,
      bubble_count: 0,
      bubble_data_type: 1,
    };
    let mut links = [SeriesLink::default(); 3];
    links[2].source = range(3, 3);
    links[1].source = range(3, 1);
    let columns = CategoryGrid::new(&series, &links).unwrap();
    assert_eq!(columns.index(3, 0, 2), 2);
    links[1].source = range(1, 3);
    let rows = CategoryGrid::new(&series, &links).unwrap();
    assert_eq!(rows.index(3, 0, 2), 6);
    series.category_count = 3;
    assert!(CategoryGrid::new(&series, &links).is_none());
  }
}
