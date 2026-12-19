use crate::common;
use crate::common::drawingml_geometry::{
  rectangle_path_commands, transform_commands, transform_rect_bounds,
};
use crate::common::drawingml_image_crop::transform_image_data_to_png;
use crate::common::drawingml_image_tile::{natural_size_pt, raster_dimensions, tile_geometry};
use crate::model::{ImageCrop, PageItem, common_point, common_rect};
use crate::pptx::chart::{ChartFrame, lower_chart_area};
use crate::units;
use kurbo::Affine;
use ooxmlsdk::schemas::a;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart as c;

use super::super::drawing::{ChartResourceCatalog, drawingml_blip_crop};
use super::super::import::ExcelImport;
use super::{common_transform_from_affine, xlsx_chart_image_data, xlsx_chart_shape_style};

/// Excel centers the complete line but culls dash-delimited printer
/// portions independently on horizontal continuation pages.
pub(super) fn push_centered_line(
  items: &mut Vec<PageItem>,
  (center, baseline): (f32, f32),
  line: &str,
  style: &super::TextStyle,
  metrics: &mut super::TextMetrics,
) {
  use crate::pptx::chart::push_chart_text_at_baseline;
  use crate::text_layout::{drawingml_printer_text_portions, is_drawingml_printer_dash};
  let portions = drawingml_printer_text_portions(line, is_drawingml_printer_dash)
    .map(|portion| (portion, metrics.measure_text(portion, style)))
    .collect::<Vec<_>>();
  let width: f32 = portions.iter().map(|(_, width)| width).sum();
  let mut x = center - width / 2.0;
  for (portion, width) in portions {
    push_chart_text_at_baseline(items, (x, baseline), portion, style, metrics);
    x += width;
  }
}

pub(super) fn paint(
  items: &mut Vec<PageItem>,
  bounds: common::Rect,
  properties: &c::ChartShapeProperties,
  import: &ExcelImport,
  chart: &ChartResourceCatalog,
  print_scale: f32,
  rotation_deg: f32,
) {
  let mut style = xlsx_chart_shape_style(Some(properties), import, chart, Default::default());
  let rotation = (rotation_deg.abs() > f32::EPSILON).then(|| {
    Affine::rotate_about(
      f64::from(rotation_deg.to_radians()),
      (f64::from(bounds.origin.x.0), f64::from(bounds.origin.y.0)),
    )
  });
  if let common::ShapeStyleValue::Paint(common::Fill::Gradient(gradient)) = &mut style.fill
    && gradient.path.is_some()
    && gradient.stops.iter().any(|stop| stop.color.a != u8::MAX)
  {
    gradient.interpolation = common::GradientInterpolation::LinearSrgb;
  }
  if let Some(rotation) = rotation
    && matches!(
      &style.fill,
      common::ShapeStyleValue::Paint(common::Fill::Gradient(gradient))
        if gradient.rotate_with_shape == Some(false)
    )
  {
    let page = transform_rect_bounds(
      kurbo::Rect::from_origin_size(
        (f64::from(bounds.origin.x.0), f64::from(bounds.origin.y.0)),
        (
          f64::from(bounds.size.width.0),
          f64::from(bounds.size.height.0),
        ),
      ),
      rotation,
    );
    let page_bounds = common_rect(
      page.x0 as f32,
      page.y0 as f32,
      page.width() as f32,
      page.height() as f32,
    );
    let fill = std::mem::replace(&mut style.fill, common::ShapeStyleValue::NoPaint);
    items.push(PageItem::Group {
      mask: None,
      clip: Some(common::GroupClip::EvenOddPath(
        transform_commands(rectangle_path_commands(bounds), rotation).into(),
      )),
      transform: None,
      blend_mode: common::BlendMode::Normal,
      opacity: 1.0,
      items: lower_chart_area(
        frame(page_bounds),
        &common::ShapeStyle {
          fill,
          stroke: common::ShapeStyleValue::NoPaint,
        },
        false,
      ),
    });
  }
  let mut backdrop = Vec::new();
  if let Some(c::ChartShapePropertiesChoice2::BlipFill(fill)) =
    properties.chart_shape_properties_choice2.as_ref()
  {
    style.fill = common::ShapeStyleValue::NoPaint;
    if let Some((texture, bounds)) = image_texture(fill, bounds, import, chart, print_scale) {
      backdrop.extend(lower_chart_area(
        frame(bounds),
        &common::ShapeStyle {
          fill: common::ShapeStyleValue::Paint(common::Fill::Texture(Box::new(texture))),
          stroke: common::ShapeStyleValue::NoPaint,
        },
        false,
      ));
    }
  }
  backdrop.extend(lower_chart_area(frame(bounds), &style, false));
  if let Some(rotation) = rotation.filter(|_| !backdrop.is_empty()) {
    items.push(PageItem::Group {
      mask: None,
      clip: None,
      transform: Some(common_transform_from_affine(rotation)),
      blend_mode: common::BlendMode::Normal,
      opacity: 1.0,
      items: backdrop,
    });
  } else {
    items.extend(backdrop);
  }
}

fn image_texture(
  fill: &a::BlipFill,
  bounds: common::Rect,
  import: &ExcelImport,
  chart: &ChartResourceCatalog,
  print_scale: f32,
) -> Option<(common::TextureFill, common::Rect)> {
  let blip = fill.blip.as_deref()?;
  let resource = chart.image_resources.get(blip.embed.as_deref()?)?;
  let (mut bytes, mut content_type) = xlsx_chart_image_data(import, chart, blip, resource);
  let (x, y, width, height) = (
    bounds.origin.x.0,
    bounds.origin.y.0,
    bounds.size.width.0,
    bounds.size.height.0,
  );
  let default_tile = a::Tile::default();
  let (origin_x, origin_y, signed_width, signed_height, paint_bounds) = match &fill.blip_fill_choice
  {
    Some(a::BlipFillChoice::Stretch(stretch)) => {
      let target = stretch.fill_rectangle.as_ref().map_or(bounds, |rect| {
        let offset = |value: Option<ooxmlsdk::simple_type::DrawingmlPercentageValue>| {
          value.map_or(0.0, |value| value.as_ratio() as f32)
        };
        let left = offset(rect.left) * width;
        let top = offset(rect.top) * height;
        common_rect(
          x + left,
          y + top,
          width - left - offset(rect.right) * width,
          height - top - offset(rect.bottom) * height,
        )
      });
      let left = x.max(target.origin.x.0);
      let top = y.max(target.origin.y.0);
      let right = (x + width).min(target.origin.x.0 + target.size.width.0);
      let bottom = (y + height).min(target.origin.y.0 + target.size.height.0);
      (
        target.origin.x.0,
        target.origin.y.0,
        target.size.width.0,
        target.size.height.0,
        common_rect(left, top, right - left, bottom - top),
      )
    }
    mode => {
      let tile = match mode {
        Some(a::BlipFillChoice::Tile(tile)) => tile.as_ref(),
        _ => &default_tile,
      };
      // The chart brush repeats one cell, including titles with tile/@flip.
      // Source cropping changes the samples inside the cell and keeps its pitch.
      let natural = natural_size_pt(&resource.data).or_else(|| natural_size_pt(&bytes))?;
      let (x, y, w, h) = tile_geometry((x, y, width, height), natural, tile);
      (x, y, w, h, bounds)
    }
  };
  if paint_bounds.size.width.0 <= 0.0 || paint_bounds.size.height.0 <= 0.0 {
    return None;
  }
  let crop = drawingml_blip_crop(fill);
  let cropped = crop != ImageCrop::default();
  if cropped || signed_width < 0.0 || signed_height < 0.0 {
    bytes =
      transform_image_data_to_png(&bytes, crop, signed_width < 0.0, signed_height < 0.0)?.into();
    content_type = Some("image/png".into());
  }
  let width = signed_width.abs();
  let height = signed_height.abs();
  let (source_width, source_height) = raster_dimensions(&bytes)?;
  let default_dpi = f64::from(units::OFFICE_FIXED_OUTPUT_RASTER_DPI);
  let requested_dpi = fill
    .dpi
    .map(f64::from)
    .filter(|dpi| *dpi > 0.0 && *dpi < default_dpi);
  let tiled = !matches!(fill.blip_fill_choice, Some(a::BlipFillChoice::Stretch(_)));
  let points_per_inch = f64::from(units::POINTS_PER_INCH);
  let sample_axis = |source, points: f32| {
    if cropped {
      return (source, points);
    }
    let printed_extent = f64::from(points) * f64::from(print_scale);
    let samples_at = |dpi| printed_extent * dpi / points_per_inch;
    if let Some(dpi) = requested_dpi {
      let samples = (samples_at(dpi).round() as u32).clamp(1, source);
      let pitch = if tiled && samples < source {
        // An explicit reduced DPI fixes the device-pixel pitch. The
        // authored scale still determines which sample grid is selected.
        (f64::from(samples) * points_per_inch / (dpi * f64::from(print_scale))) as f32
      } else {
        points
      };
      (samples, pitch)
    } else {
      ((samples_at(default_dpi) as u32).clamp(1, source), points)
    }
  };
  let (sample_width, width) = sample_axis(source_width, width);
  let (sample_height, height) = sample_axis(source_height, height);
  Some((
    common::TextureFill {
      bytes,
      content_type,
      tile_size: common::Size {
        width: common::Pt(width),
        height: common::Pt(height),
      },
      raster_sample_size: Some((sample_width, sample_height)),
      origin: common_point(origin_x, origin_y),
      transform: Default::default(),
      alt_text: None,
      blip_compression_state: common::BlipCompressionState::NotApplicable,
    },
    paint_bounds,
  ))
}

fn frame(bounds: common::Rect) -> ChartFrame {
  ChartFrame {
    x_pt: bounds.origin.x.0,
    y_pt: bounds.origin.y.0,
    width_pt: bounds.size.width.0,
    height_pt: bounds.size.height.0,
  }
}
