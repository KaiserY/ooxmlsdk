use ooxmlsdk::schemas::x;
use ooxmlsdk::schemas::x14::{
  DisplayBlanksAsValues, SparklineAxisMinMaxValues, SparklineGroup, SparklineTypeValues,
};
use ooxmlsdk::simple_type::BooleanValue;

use crate::common;
use crate::common::drawingml_shape_raster::{
  PageToRasterMapping, RasterPrimitiveAntialiasing, fixed_output_effect_raster_size_fits,
  rasterize_vector_items_at_mapping, resize_premultiplied_rgba_area,
};
use crate::common::fixed_output_device::PageCoordinates;
use crate::model::{PageItem, PageSetup, RectItem, RgbColor, common_rect, common_rgb};
use crate::units::{OFFICE_FIXED_OUTPUT_DPI, POINTS_PER_INCH};
use crate::xlsx::sheet_conditions::sparkline_source;

use super::{
  CalcPrintPage, CalcSheet, CellAddress, CellRange, CellRect, DrawingAreaRenderLayout, ExcelImport,
  chart_reference_sheet_and_range, common_display_item, monochrome,
};

const PRINTER_DOT_PT: f32 = POINTS_PER_INCH / OFFICE_FIXED_OUTPUT_DPI;

pub(super) fn push_print_area(
  items: &mut Vec<PageItem>,
  import: &ExcelImport,
  page: &CalcPrintPage<'_>,
  layout: DrawingAreaRenderLayout,
  paper: PageSetup,
) {
  let Some(area) = layout.area else { return };
  let groups = &page
    .sheet
    .metrics
    .conditions
    .extension_conditions
    .sparkline_groups;
  if groups.is_empty() {
    return;
  }
  let transform = layout.fixed_output_drawing_page_transform(page, true);
  for group in groups {
    let samples =
      |formula: &str| read_samples(import, page.sheet, formula, enabled(group.display_hidden));
    let shared_extent =
      [group.min_axis_type, group.max_axis_type].contains(&Some(SparklineAxisMinMaxValues::Group));
    let mut plots = group
      .sparklines
      .sparkline
      .iter()
      .filter_map(|sparkline| {
        let (target, formula) = sparkline_source(sparkline)?;
        if !shared_extent && !area.contains(target) {
          return None;
        }
        let values = samples(formula)?;
        Some((target, values))
      })
      .collect::<Vec<_>>();
    let blank = group
      .display_empty_cells_as
      .unwrap_or(DisplayBlanksAsValues::Gap);
    let group_extent = if shared_extent {
      Extent::of(plots.iter().flat_map(|(_, values)| {
        values
          .iter()
          .filter_map(move |value| with_blank_value(*value, blank))
      }))
    } else {
      None
    };
    plots.retain(|(target, _)| area.contains(*target));
    if plots.is_empty() {
      continue;
    }
    let dates = group
      .formula
      .as_deref()
      .filter(|_| enabled(group.date_axis))
      .and_then(samples);
    let colors = Palette::resolve(import, group);
    for (target, values) in plots {
      let cell = transform.rect(page.sheet.fixed_output_cell_rect(target, layout.zoom_scale));
      let rect = CellRect {
        x_pt: cell.x_pt + PRINTER_DOT_PT,
        y_pt: cell.y_pt + PRINTER_DOT_PT,
        width_pt: cell.width_pt - PRINTER_DOT_PT,
        height_pt: cell.height_pt - PRINTER_DOT_PT,
      };
      let mut plot_items = Vec::new();
      Plot {
        rect,
        scale: layout.zoom_scale,
        group,
        colors,
        group_extent,
        dates: dates.as_deref().filter(|dates| dates.len() == values.len()),
      }
      .lower(&mut plot_items, &values);
      if page.page_settings.black_and_white {
        monochrome::paint_drawing(&mut plot_items, monochrome::Drawing::Chart);
      }
      if let Some(image) = bitmap(&plot_items, rect, paper, layout.raster_dpi) {
        items.push(PageItem::Image(image));
      } else {
        items.extend(plot_items);
      }
    }
  }
}

fn bitmap(
  items: &[PageItem],
  rect: CellRect,
  paper: PageSetup,
  raster_dpi: u32,
) -> Option<crate::model::ImageItem> {
  use crate::units::office_pdf_matrix_number;
  if items.is_empty() {
    return None;
  }
  let CellRect {
    x_pt: left,
    y_pt: top,
    width_pt: width,
    height_pt: height,
  } = rect;
  if width <= 0.0 || height <= 0.0 {
    return None;
  }
  let device = PageCoordinates::for_standard_size(paper.width_pt, paper.height_pt);
  let dots = |pt: f32| (pt / PRINTER_DOT_PT).round() as i64;
  // The cell bitmap enters the EMF at its integer printer rectangle. The
  // PDF exporter converts both edges to points in FLOAT before subtracting
  // them, so a 114-dot source can reserve either 37 or 38 samples at 200 DPI.
  let (output_left, output_top, output_width, output_height) = device
    .map_or((left, top, width, height), |device| {
      device.map_device_bitmap_rectangle((dots(left), dots(top), dots(width), dots(height)))
    });
  let density = raster_dpi.min(200) as f32 / POINTS_PER_INCH;
  let normalized_roundoff = if device.is_some() { 0.0 } else { 1.0e-4 };
  let width_px = (output_width * density + normalized_roundoff) as u32;
  let height_px = (output_height * density + normalized_roundoff) as u32;
  if width_px == 0 || height_px == 0 || u64::from(width_px) * u64::from(height_px) > 1_000_000 {
    return None;
  }
  let mapping = |width_px, height_px, scale_x, scale_y| PageToRasterMapping {
    width_px,
    height_px,
    scale_x,
    scale_y,
    translate_x: -left * scale_x,
    translate_y: -top * scale_y,
    text_hinting: None,
  };
  let display = items
    .iter()
    .cloned()
    .map(common_display_item)
    .collect::<Vec<_>>();
  let rasterize = |mapping| {
    rasterize_vector_items_at_mapping(&display, mapping, RasterPrimitiveAntialiasing::PerPrimitive)
  };
  let source_width = dots(width) as u32;
  let source_height = dots(height) as u32;
  // All three types paint on the 600-DPI printer grid before the PDF exporter
  // reduces the color and coverage planes to the final sample count.
  let mut pixels = if source_width > 0
    && source_height > 0
    && fixed_output_effect_raster_size_fits(source_width, source_height)
  {
    let printer_density = 1.0 / PRINTER_DOT_PT;
    let source = mapping(
      source_width,
      source_height,
      printer_density,
      printer_density,
    );
    resize_premultiplied_rgba_area(&rasterize(source)?, width_px, height_px)
  } else {
    rasterize(mapping(
      width_px,
      height_px,
      width_px as f32 / width,
      height_px as f32 / height,
    ))?
  };
  let bounds = common_rect(
    office_pdf_matrix_number(output_left),
    paper.height_pt - office_pdf_matrix_number(paper.height_pt - output_top),
    office_pdf_matrix_number(output_width),
    office_pdf_matrix_number(output_height),
  );
  // Office stores these rows bottom-up before trying its color codecs.
  image::imageops::flip_vertical_in_place(&mut pixels);
  let mut image = crate::pptx::chart::chart_raster_image(&pixels, bounds)?;
  image.flip_vertical = true;
  image.content_type = Some(common::EXCEL_SPARKLINE_BITMAP_CONTENT_TYPE.to_owned());
  Some(image)
}

fn enabled(value: Option<BooleanValue>) -> bool {
  value.is_some_and(|value| value.as_bool())
}

fn with_blank_value(value: Option<f64>, blank: DisplayBlanksAsValues) -> Option<f64> {
  value.or((blank == DisplayBlanksAsValues::Zero).then_some(0.0))
}

fn read_samples(
  import: &ExcelImport,
  active_sheet: &CalcSheet,
  formula: &str,
  include_hidden: bool,
) -> Option<Vec<Option<f64>>> {
  let (sheet, range) = if formula.contains('!') {
    chart_reference_sheet_and_range(import, formula)?
  } else {
    (active_sheet, CellRange::parse_a1_range(formula)?)
  };
  // MS-XLSX §2.6.8 restricts a sparkline source to one row or one column.
  if range.start.col != range.end.col && range.start.row != range.end.row {
    return None;
  }
  Some(
    (range.start.row..=range.end.row)
      .filter(|&row| include_hidden || sheet.row_height_pt(row) > 0.0)
      .flat_map(|row| (range.start.col..=range.end.col).map(move |col| CellAddress { col, row }))
      .filter(|address| include_hidden || sheet.column_width_pt(address.col) > 0.0)
      .map(|address| {
        let cell = sheet.cell_at(address)?;
        if cell
          .data_type
          .is_some_and(|kind| kind != x::CellValues::Number)
        {
          return None;
        }
        cell
          .cached_value
          .as_deref()?
          .parse::<f64>()
          .ok()
          .filter(|value| value.is_finite())
      })
      .collect(),
  )
}

#[derive(Clone, Copy)]
struct Extent {
  min: f64,
  max: f64,
}

impl Extent {
  fn of(mut values: impl Iterator<Item = f64>) -> Option<Self> {
    let first = values.next()?;
    Some(values.fold(
      Self {
        min: first,
        max: first,
      },
      |extent, value| Self {
        min: extent.min.min(value),
        max: extent.max.max(value),
      },
    ))
  }

  fn fraction(self, value: f64) -> f64 {
    if self.max > self.min {
      (value - self.min) / (self.max - self.min)
    } else {
      0.5
    }
  }
}

#[derive(Clone, Copy)]
struct Palette {
  series: RgbColor,
  negative: RgbColor,
  high: RgbColor,
  low: RgbColor,
  first: RgbColor,
  last: RgbColor,
  markers: RgbColor,
  axis: RgbColor,
}

impl Palette {
  fn resolve(import: &ExcelImport, group: &SparklineGroup) -> Self {
    macro_rules! color {
      ($field:ident, $fallback:expr) => {
        group
          .$field
          .as_ref()
          .and_then(|color| {
            import.styles.spreadsheet_color(&x::Color {
              auto: color.auto,
              indexed: color.indexed,
              rgb: color.rgb.clone(),
              theme: color.theme,
              tint: color.tint,
            })
          })
          .unwrap_or($fallback)
      };
    }
    let series = color!(
      series_color,
      import.styles.theme_color(4, 0.0).unwrap_or_default()
    );
    Self {
      series,
      negative: color!(negative_color, RgbColor { r: 255, g: 0, b: 0 }),
      high: color!(high_marker_color, series),
      low: color!(low_marker_color, series),
      first: color!(first_marker_color, series),
      last: color!(last_marker_color, series),
      markers: color!(markers_color, series),
      axis: color!(axis_color, RgbColor::default()),
    }
  }
}

struct Plot<'a> {
  rect: CellRect,
  scale: f32,
  group: &'a SparklineGroup,
  colors: Palette,
  group_extent: Option<Extent>,
  dates: Option<&'a [Option<f64>]>,
}

impl Plot<'_> {
  fn lower(&self, items: &mut Vec<PageItem>, values: &[Option<f64>]) {
    let blank = self
      .group
      .display_empty_cells_as
      .unwrap_or(DisplayBlanksAsValues::Gap);
    let value_at = |index: usize| with_blank_value(values[index], blank);
    let Some(local) = Extent::of((0..values.len()).filter_map(value_at)) else {
      return;
    };
    let family = self.group.r#type.unwrap_or_default();
    let limit = |mode, manual: Option<f64>, local: f64, group: f64| match mode {
      Some(SparklineAxisMinMaxValues::Custom) => {
        manual.filter(|value| value.is_finite()).unwrap_or(local)
      }
      Some(SparklineAxisMinMaxValues::Group) => group,
      _ => local,
    };
    let group_extent = self.group_extent.unwrap_or(local);
    let extent = if family == SparklineTypeValues::Stacked {
      Extent {
        min: -1.0,
        max: 1.0,
      }
    } else {
      Extent {
        min: limit(
          self.group.min_axis_type,
          self.group.manual_min,
          local.min,
          group_extent.min,
        ),
        max: limit(
          self.group.max_axis_type,
          self.group.manual_max,
          local.max,
          group_extent.max,
        ),
      }
    };
    let line = family == SparklineTypeValues::Line;
    let positive_columns = !line && extent.min > 0.0;
    let image = self.rect;
    let line_weight = self
      .group
      .line_weight
      .filter(|weight| weight.is_finite() && *weight > 0.0)
      .unwrap_or(0.75);
    let pen_dots = line_weight * f64::from(self.scale) * f64::from(OFFICE_FIXED_OUTPUT_DPI)
      / f64::from(POINTS_PER_INCH);
    // The nominal pen width selects the vertex phase. The realized stroke
    // takes the lower width at a half-dot tie, independently of that phase.
    let half_dot = pen_dots.round() % 2.0 == 1.0;
    let snap = |offset: f32| (offset / PRINTER_DOT_PT).round() * PRINTER_DOT_PT;
    let floor = |offset: f32| (offset / PRINTER_DOT_PT).floor() * PRINTER_DOT_PT;
    let vertex_y_dot = |offset: f32| {
      // Value-axis interpolation passes through the printer's 28.4
      // coordinates before the pen takes its integer ordinate.
      let fixed = (offset / PRINTER_DOT_PT * 16.0).round();
      ((fixed + 8.0) / 16.0).floor() * PRINTER_DOT_PT
    };
    let inset_x = 0.75 * self.scale;
    let line_inset_dots = (1.44 * self.scale / PRINTER_DOT_PT).round();
    let source_height_dots = (image.height_pt / PRINTER_DOT_PT).round();
    let center_dots = (source_height_dots * 0.5).floor();
    let inset_y = if line {
      line_inset_dots * PRINTER_DOT_PT
    } else {
      1.5 * self.scale
    };
    let left = image.x_pt + inset_x;
    let top = image.y_pt + inset_y;
    let width = image.width_pt - 2.0 * inset_x;
    let height = if line {
      2.0 * (center_dots - line_inset_dots) * PRINTER_DOT_PT
    } else {
      let height_dots = if positive_columns {
        2.0 * center_dots
      } else {
        source_height_dots
      };
      height_dots * PRINTER_DOT_PT - 2.0 * inset_y
    };
    if width <= 0.0 || height <= 0.0 || extent.max < extent.min {
      return;
    }
    let bottom = top + height;
    let y = |value| {
      let fraction = extent.fraction(value) as f32;
      let fraction = if line {
        fraction
      } else {
        fraction.clamp(0.0, 1.0)
      };
      bottom - fraction * height
    };
    let slot = width / values.len() as f32;
    // Above-zero columns interpolate on the centered plot but keep their
    // baseline at the inset lower edge of the printer bitmap.
    let baseline = if positive_columns {
      image.y_pt + source_height_dots * PRINTER_DOT_PT - inset_y
    } else {
      y(0.0)
    };
    let series_start = items.len();
    let draw_axis = enabled(self.group.display_x_axis) && extent.min <= 0.0 && extent.max >= 0.0;
    let axis = || {
      let first = snap(inset_x);
      let last = snap(inset_x + width);
      let offset = baseline - image.y_pt;
      let ordinate = if line { snap(offset) } else { floor(offset) };
      let pen = snap(self.scale).max(PRINTER_DOT_PT);
      CellRect {
        x_pt: image.x_pt + first,
        y_pt: image.y_pt + ordinate - pen * 0.5,
        width_pt: last - first,
        height_pt: pen,
      }
    };
    if line && draw_axis {
      push_rect(items, self.colors.axis, axis());
    }
    let dates = self.dates.and_then(|values| {
      Extent::of(values.iter().filter_map(|date| *date)).map(|extent| (values, extent))
    });
    let x = |index: usize| {
      let position = if let Some((dates, extent)) = dates {
        let inset = if line { 0.93 * self.scale } else { slot * 0.5 };
        inset + extent.fraction(dates[index]?) as f32 * (width - 2.0 * inset)
      } else {
        slot * (index as f32 + 0.5)
      };
      let offset = if enabled(self.group.right_to_left) {
        width - position
      } else {
        position
      };
      Some(left + offset)
    };
    let mut path = kurbo::BezPath::new();
    let mut markers = Vec::new();
    let mut connected = false;
    for index in 0..values.len() {
      let Some((value, x)) = value_at(index).zip(x(index)) else {
        connected &= blank == DisplayBlanksAsValues::Span;
        continue;
      };
      let special = self.special_color(local, index, values.len(), value);
      if line {
        let offset_x = x - image.x_pt;
        let offset_y = y(value) - image.y_pt;
        let marker_vertex = (
          image.x_pt + snap(offset_x),
          image.y_pt + vertex_y_dot(offset_y),
        );
        let mut marker_y = floor(offset_y);
        let point = if half_dot {
          let inset = f64::from(line_inset_dots) + 0.5;
          let span = 2.0 * (f64::from(center_dots) - inset);
          marker_y =
            (inset + (1.0 - extent.fraction(value)) * span).floor() as f32 * PRINTER_DOT_PT;
          let phase = PRINTER_DOT_PT * 0.5;
          (
            image.x_pt + floor(offset_x) + phase,
            image.y_pt + marker_y + phase,
          )
        } else {
          marker_vertex
        };
        if connected {
          path.line_to(point);
        } else {
          path.move_to(point);
        }
        connected = true;
        if let Some(color) =
          special.or_else(|| enabled(self.group.markers).then_some(self.colors.markers))
        {
          let center = if special.is_some() {
            // Special points paint a separate diamond on the truncated
            // printer rectangle. Ordinary cached markers use the vertex.
            (image.x_pt + floor(offset_x), image.y_pt + marker_y)
          } else {
            marker_vertex
          };
          markers.push((center, color));
        }
      } else {
        let half_width = slot * (5.0 / 14.0);
        let value = if family == SparklineTypeValues::Stacked && value != 0.0 {
          value.signum()
        } else {
          value
        };
        if value != 0.0 {
          let near = snap(x - image.x_pt - half_width);
          let far = snap(x - image.x_pt + half_width);
          let zero = floor(baseline - image.y_pt);
          let edge = floor(y(value) - image.y_pt);
          let height = (edge - zero).abs().max(PRINTER_DOT_PT);
          push_rect(
            items,
            special.unwrap_or(self.colors.series),
            CellRect {
              x_pt: image.x_pt + near,
              y_pt: image.y_pt + if value > 0.0 { zero - height } else { zero },
              width_pt: far - near,
              height_pt: height,
            },
          );
        }
      }
    }
    if !line && draw_axis {
      push_rect(items, self.colors.axis, axis());
    }
    let pen = (pen_dots - 0.5).ceil().max(1.0) as f32 * PRINTER_DOT_PT;
    push_path(items, &path, self.colors.series, Some(pen));
    if line && items.len() > series_start {
      // Excel applies an inner printer clip to the stroke and axis. The
      // diamond markers paint afterward against the full bitmap rectangle.
      let leading = floor(inset_x);
      let top = 2.0 * leading;
      let bottom = snap(inset_x);
      let series = items.split_off(series_start);
      let clip = common_rect(
        image.x_pt + leading,
        image.y_pt + top,
        (image.width_pt - leading).max(0.0),
        (image.height_pt - top - bottom).max(0.0),
      );
      items.push(PageItem::Group {
        mask: None,
        clip: Some(clip.into()),
        transform: None,
        blend_mode: common::BlendMode::Normal,
        opacity: 1.0,
        items: series,
      });
    }
    // The marker uses whole-point symbol sizes before both diameter edges
    // are realized around its integer printer origin.
    let diameter = if line_weight < 2.0 {
      (3.0 * line_weight).floor().max(3.0)
    } else {
      line_weight.floor() + 4.0
    };
    let radius =
      (0.5 * (diameter as f32 * self.scale / PRINTER_DOT_PT).round()).floor() * PRINTER_DOT_PT;
    for ((x, y), color) in markers {
      let mut marker = kurbo::BezPath::new();
      marker.move_to((x, y - radius));
      marker.line_to((x + radius, y));
      marker.line_to((x, y + radius));
      marker.line_to((x - radius, y));
      marker.close_path();
      push_path(items, &marker, color, None);
    }
  }

  fn special_color(
    &self,
    extent: Extent,
    index: usize,
    count: usize,
    value: f64,
  ) -> Option<RgbColor> {
    [
      (self.group.high, value == extent.max, self.colors.high),
      (self.group.low, value == extent.min, self.colors.low),
      (self.group.first, index == 0, self.colors.first),
      (self.group.last, index + 1 == count, self.colors.last),
      (self.group.negative, value < 0.0, self.colors.negative),
    ]
    .into_iter()
    .find_map(|(flag, matches, color)| (matches && enabled(flag)).then_some(color))
  }
}

fn push_rect(items: &mut Vec<PageItem>, color: RgbColor, rect: CellRect) {
  items.push(PageItem::Rect(RectItem {
    x_pt: rect.x_pt,
    y_pt: rect.y_pt,
    width_pt: rect.width_pt,
    height_pt: rect.height_pt,
    fill_color: Some(color),
    fill_opacity: 1.0,
    stroke: None,
    stroke_opacity: 0.0,
  }));
}

fn push_path(items: &mut Vec<PageItem>, path: &kurbo::BezPath, color: RgbColor, pen: Option<f32>) {
  use kurbo::Shape;
  if path.elements().len() < 2 {
    return;
  }
  let bounds = path.bounding_box();
  let color = common_rgb(color, 1.0);
  items.push(PageItem::Path(common::PathItem {
    bounds: common_rect(
      bounds.x0 as f32,
      bounds.y0 as f32,
      bounds.width() as f32,
      bounds.height() as f32,
    ),
    points: Vec::new(),
    commands: common::drawingml_geometry::path_elements_to_commands(
      path.elements().iter().copied(),
    ),
    closed: pen.is_none(),
    fill: if pen.is_some() {
      common::Fill::None
    } else {
      common::Fill::Solid(color)
    },
    stroke: pen.map(|width| common::Stroke {
      width: common::Pt(width),
      color,
      cap: Some(common::StrokeCap::Round),
      join: Some(common::StrokeJoin::Round),
      ..Default::default()
    }),
  }));
}
