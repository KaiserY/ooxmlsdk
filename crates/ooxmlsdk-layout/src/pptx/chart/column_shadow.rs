use crate::common::drawingml_geometry::{rectangle_path_commands, transform_rect_bounds};
use crate::common::drawingml_image_effects::{
  EffectOutputBounds, ImageEffect, ImageEffectContainer, blur_projected_shadow,
  blur_projected_shadow_xy, direct2d_balanced_blur_prescale_divisor, outer_shadow_caster_transform,
  simple_outer_shadow_translation, unchanged_foreground_backdrop, unchanged_foreground_overlay,
};
use crate::common::drawingml_shape_raster::{
  PageToRasterMapping, RasterPrimitiveAntialiasing, clip_fixed_output_effect_sample,
  fixed_output_effect_axis, fixed_output_effect_raster_size_fits, office_inner_shadow_overlay,
  office_printer_blur_dots, office_shape_shadow_bitmap_sample_bounds,
  rasterize_transformed_vector_items_at_mapping,
};
use crate::common::drawingml_stroke::path_paint_bounds;
use crate::common::{DisplayItem, PathItem, Rect, RectItem, ShapeStyle, ShapeStyleValue};
use crate::model::{ImageItem, PageItem, common_rect};
use crate::render::chart::{ChartSeriesKind, ChartShapeEffects};
use crate::units;

use super::{
  ChartLayoutProfile, ChartShapeEffectTarget, ClusteredColumnStyle, PlotRect,
  WorksheetCategoryLayout, chart_data_rectangle_path, chart_raster_image,
  resolved_chart_shape_effects,
};

pub(super) fn excel_gradient_shadow(
  rectangle: &RectItem<'static>,
  effects: &ImageEffectContainer,
) -> Option<ImageItem> {
  let backdrop = unchanged_foreground_backdrop(effects)?;
  let shadow = simple_outer_shadow_translation(&backdrop)?;
  if shadow.color.alpha == 0 || shadow.blur_radius_px <= f32::EPSILON {
    return None;
  }
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let radius = shadow.blur_radius_px * units::POINTS_PER_CSS_PIXEL;
  let guard = (office_printer_blur_dots(radius) + 1.0) * dot;
  let density = 1.0
    / (units::POINTS_PER_CSS_PIXEL
      * direct2d_balanced_blur_prescale_divisor(shadow.blur_radius_px) as f32);
  let shift =
    |pixels| units::quantize_points_to_office_print_grid(pixels * units::POINTS_PER_CSS_PIXEL);
  let bounds = to_kurbo(rectangle.bounds);
  let x = fixed_output_effect_axis(bounds.x0 as f32, bounds.x1 as f32, guard, density)?;
  let y = fixed_output_effect_axis(bounds.y0 as f32, bounds.y1 as f32, guard, density)?;
  if !fixed_output_effect_raster_size_fits(x.pixels.saturating_mul(8), y.pixels.saturating_mul(4)) {
    return None;
  }
  let mapping = PageToRasterMapping {
    width_px: x.pixels,
    height_px: y.pixels,
    scale_x: x.scale,
    scale_y: y.scale,
    translate_x: -x.near * x.scale,
    translate_y: -y.near * y.scale,
    text_hinting: None,
  };
  // Excel paints each gradient column on its own shadow surface. The blur
  // size selects a reduced 96dpi device grid. Each axis fits that surface
  // independently before the PDF bounds remove the terminal half-sample.
  let caster = rasterize_transformed_vector_items_at_mapping(
    &[DisplayItem::Rect(rectangle.clone())],
    mapping,
    RasterPrimitiveAntialiasing::OfficeAntiAlias8x4PixelOffsetHalf,
    kurbo::Affine::IDENTITY,
  )?;
  let pixels =
    blur_projected_shadow_xy(&caster, (radius * x.scale, radius * y.scale), shadow.color);
  let bounds = common_rect(
    x.near + shift(shadow.offset_x_px),
    y.near + shift(shadow.offset_y_px),
    x.display_span,
    y.display_span,
  );
  chart_raster_image(&pixels, bounds)
}

pub(super) struct InnerShadows<'a> {
  series: Option<ImageEffectContainer>,
  points: &'a [Option<ChartShapeEffects>],
  rectangles: Vec<RectItem<'static>>,
}

impl<'a> InnerShadows<'a> {
  pub(super) fn new(style: &'a ClusteredColumnStyle, series_index: usize) -> Self {
    Self {
      series: resolved_chart_shape_effects(
        style,
        series_index,
        None,
        ChartShapeEffectTarget::FilledPolygon,
      )
      .image_effects
      .and_then(unchanged_foreground_overlay),
      points: style
        .series_point_effect_styles
        .get(series_index)
        .map_or(&[], Vec::as_slice),
      rectangles: Vec::new(),
    }
  }

  pub(super) fn has_series_overlay(&self) -> bool {
    self.series.is_some()
  }

  pub(super) fn add(
    &mut self,
    point: usize,
    rectangle: &RectItem<'static>,
    style: &ClusteredColumnStyle,
  ) -> Option<ImageItem> {
    if let Some(effects) = self
      .points
      .get(point)
      .and_then(Option::as_ref)
      .and_then(|point| point.image_effects.as_ref())
    {
      return excel_inner_shadow(
        std::slice::from_ref(rectangle),
        &unchanged_foreground_overlay(effects)?,
        style,
      );
    }
    if self.series.is_some() {
      self.rectangles.push(rectangle.clone());
    }
    None
  }

  pub(super) fn finish(self, style: &ClusteredColumnStyle) -> Option<ImageItem> {
    excel_inner_shadow(&self.rectangles, &self.series?, style)
  }
}

pub(super) fn excel_inner_shadow(
  rectangles: &[RectItem<'static>],
  overlay: &ImageEffectContainer,
  style: &ClusteredColumnStyle,
) -> Option<ImageItem> {
  let bounds = rectangles
    .iter()
    .map(|rectangle| to_kurbo(rectangle.bounds))
    .reduce(|bounds, rectangle| bounds.union(rectangle))?;
  // Excel keeps the vector fills and renders one clipped inner-shadow
  // bitmap for the series. The same grid also fits individual legend keys.
  let source = rectangles
    .iter()
    .map(|rectangle| {
      DisplayItem::Rect(RectItem {
        stroke: None,
        ..rectangle.clone()
      })
    })
    .collect::<Vec<_>>();
  let (pixels, bounds) = office_inner_shadow_overlay(
    &source,
    bounds,
    overlay,
    style.fixed_output_raster_dpi / units::POINTS_PER_INCH,
    units::POINTS_PER_CSS_PIXEL * style.stroke_scale,
  )?;
  let mut image = chart_raster_image(&pixels, bounds)?;
  image.content_type = Some(crate::common::EXCEL_CHART_EFFECT_BITMAP_CONTENT_TYPE.to_owned());
  Some(image)
}

pub(super) struct SeriesShadows<'a> {
  effect: Option<&'a ImageEffect>,
  powerpoint: bool,
  point_styles: &'a [Option<ChartShapeEffects>],
  point_paint: &'a [Option<ShapeStyle<'static>>],
  series_casters: Vec<PathItem<'static>>,
  point_casters: Vec<(&'a ImageEffect, PathItem<'static>)>,
}

pub(super) fn powerpoint_theme_series_shadow(style: &ClusteredColumnStyle) -> bool {
  style.layout_profile == ChartLayoutProfile::PowerPoint
    && matches!(
      crate::render::chart::automatic_chart_data_point_effect_style_index(style.chart_style_id),
      Some(1 | 2)
    )
}

impl<'a> SeriesShadows<'a> {
  pub(super) fn new(
    style: &'a ClusteredColumnStyle,
    series_index: usize,
    include_theme: bool,
  ) -> Self {
    let effects = if include_theme {
      resolved_chart_shape_effects(
        style,
        series_index,
        None,
        ChartShapeEffectTarget::FilledPolygon,
      )
      .image_effects
    } else {
      style
        .series_effect_styles
        .get(series_index)
        .and_then(|series| series.image_effects.as_ref())
    };
    Self {
      effect: effects.and_then(outer_shadow),
      powerpoint: style.layout_profile == ChartLayoutProfile::PowerPoint,
      point_styles: style
        .series_point_effect_styles
        .get(series_index)
        .map_or(&[], Vec::as_slice),
      point_paint: style
        .series_point_styles
        .get(series_index)
        .map_or(&[], Vec::as_slice),
      series_casters: Vec::new(),
      point_casters: Vec::new(),
    }
  }

  pub(super) fn has_point_shape(&self, index: usize) -> bool {
    self.powerpoint && self.point_styles.get(index).is_some_and(Option::is_some)
  }

  pub(super) fn add(&mut self, point_index: usize, rectangle: &RectItem<'static>) {
    let direct = self.point_styles.get(point_index).and_then(Option::as_ref);
    if let Some(point_effects) = direct.and_then(|point| point.image_effects.as_ref()) {
      if let Some(effect) = outer_shadow(point_effects) {
        let mut point = rectangle.clone();
        // The independently painted point effect owns its direct outline.
        // The series outline is a separate paint on the completed series.
        if !self
          .point_paint
          .get(point_index)
          .and_then(Option::as_ref)
          .is_some_and(|paint| matches!(paint.stroke, ShapeStyleValue::Paint(_)))
        {
          point.stroke = None;
        }
        self
          .point_casters
          .push((effect, chart_data_rectangle_path(point)));
      }
    } else if self.effect.is_some() && !self.has_point_shape(point_index) {
      self
        .series_casters
        .push(chart_data_rectangle_path(rectangle.clone()));
    }
  }

  pub(super) fn lower(
    self,
    backdrops: &mut Vec<PageItem>,
    plot: PlotRect,
    style: &ClusteredColumnStyle,
    frame_x: f32,
  ) {
    if self.series_casters.is_empty() && self.point_casters.is_empty() {
      return;
    }
    let Some(output) = SeriesShadowOutput::new(plot, style, frame_x) else {
      return;
    };
    let series_image = self
      .effect
      .and_then(|effect| lower_shadow(self.series_casters, effect, output))
      .map(PageItem::Image);
    let points = self
      .point_casters
      .into_iter()
      .filter_map(|(effect, path)| lower_shadow(vec![path], effect, output).map(PageItem::Image));
    if self.powerpoint {
      backdrops.extend(points.chain(series_image));
    } else {
      backdrops.extend(series_image.into_iter().chain(points));
    }
  }
}

fn outer_shadow(effects: &ImageEffectContainer) -> Option<&ImageEffect> {
  effects
    .effects
    .iter()
    .find(|effect| matches!(effect, ImageEffect::OuterShadow { color, .. } if color.alpha > 0))
}

#[derive(Clone, Copy)]
struct SeriesShadowOutput {
  clip: kurbo::Rect,
  allocation_clip: kurbo::Rect,
  dpi: f32,
  print_scale: f32,
  pivot: bool,
  legacy_series: Option<ChartSeriesKind>,
  classic_columns: bool,
  chartsheet: bool,
  powerpoint_columns: bool,
  whole_pixel_stroke: bool,
}

pub(super) fn series_plot_clip(plot: PlotRect, style: &ClusteredColumnStyle, frame_x: f32) -> Rect {
  // The chart's output clip keeps one ordinary axis pen beyond the plot's
  // right and lower edges. The clip bounds the displayed shadow tile.
  let dot = f64::from(units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI);
  let [x, y] = style.series_grid_origin(frame_x);
  let snap = |edge: f32, origin: f32| {
    (f64::from(edge - origin) / dot + 0.0001).floor() * dot + f64::from(origin)
  };
  let pen = 0.75 * style.stroke_scale;
  to_common(kurbo::Rect::new(
    snap(plot.left, x),
    snap(plot.top, y),
    snap(plot.left + plot.width + pen, x),
    snap(plot.top + plot.height + pen, y),
  ))
}

impl SeriesShadowOutput {
  fn new(plot: PlotRect, style: &ClusteredColumnStyle, frame_x: f32) -> Option<Self> {
    let pivot_viewport = match style.worksheet_category_layout {
      Some(WorksheetCategoryLayout::PivotColumns { page_clip }) => Some(to_kurbo(page_clip)),
      _ => None,
    };
    let legacy_series = match style.worksheet_category_layout {
      Some(WorksheetCategoryLayout::Columns) => Some(ChartSeriesKind::Column),
      Some(WorksheetCategoryLayout::Bars { .. }) => Some(ChartSeriesKind::Bar),
      _ => None,
    }
    .filter(|_| style.excel_2007_chart_defaults);
    let mut clip = to_kurbo(series_plot_clip(plot, style, frame_x));
    // The horizontal worksheet chart allocates a shadow tile for the
    // visible part of each series, including on a continuation page.
    let allocation_clip = match style.worksheet_category_layout {
      Some(WorksheetCategoryLayout::Bars { page_clip }) => {
        let mut viewport = to_kurbo(page_clip);
        if legacy_series.is_some() {
          // The page edge belongs to the same even-odd path as the bar
          // cutouts. A separate rectangular clip rounds out to whole PDF
          // raster pixels and leaves a dark seam on continuation pages.
          clip = clip.intersect(viewport);
          // Excel keeps one physical printer dot inside the worksheet
          // scroll boundary before padding the series image for its blur.
          let dot =
            f64::from(units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI / style.print_scale);
          viewport.x0 += dot;
          viewport.x1 -= dot;
        }
        clip.intersect(viewport)
      }
      _ => clip,
    };
    let visible = pivot_viewport.map_or(allocation_clip, |viewport| viewport.intersect(clip));
    if visible.width() <= 0.0 || visible.height() <= 0.0 {
      return None;
    }
    let classic_columns = style.uses_classic_worksheet_columns();
    Some(Self {
      clip,
      allocation_clip,
      dpi: style.fixed_output_raster_dpi,
      print_scale: style.print_scale,
      pivot: pivot_viewport.is_some(),
      legacy_series,
      classic_columns,
      chartsheet: style.chartsheet,
      powerpoint_columns: style.layout_profile == ChartLayoutProfile::PowerPoint,
      whole_pixel_stroke: style.worksheet_category_layout
        == Some(WorksheetCategoryLayout::ClassicLine),
    })
  }
}

pub(crate) fn worksheet_area_shadow(
  path: &PathItem<'static>,
  effect: &ImageEffect,
  clip: Rect,
  dpi: f32,
  print_scale: f32,
) -> Option<ImageItem> {
  let clip = to_kurbo(clip);
  let output = SeriesShadowOutput {
    clip,
    allocation_clip: clip,
    dpi,
    print_scale,
    pivot: false,
    legacy_series: None,
    classic_columns: false,
    chartsheet: false,
    powerpoint_columns: false,
    whole_pixel_stroke: false,
  };
  lower_shadow(vec![path.clone()], effect, output)
}

pub(super) fn chartsheet_area_shadow(
  path: &PathItem<'static>,
  effects: &ImageEffectContainer,
  plot: PlotRect,
  style: &ClusteredColumnStyle,
) -> Option<ImageItem> {
  let output = SeriesShadowOutput::new(plot, style, 0.0)?;
  let effect = outer_shadow(effects)?;
  let mut caster = path.clone();
  if matches!(caster.fill, crate::common::Fill::None) {
    caster.fill = crate::common::Fill::Solid(crate::common::Color {
      a: 255,
      ..Default::default()
    });
  }
  lower_shadow(vec![caster], effect, output)
}

pub(super) fn worksheet_line_shadow(
  lines: &[PageItem],
  plot: PlotRect,
  style: &ClusteredColumnStyle,
  series_index: usize,
) -> Option<ImageItem> {
  let effects = style
    .series_effect_styles
    .get(series_index)?
    .image_effects
    .as_ref()?;
  let effect = outer_shadow(effects)?;
  let output = SeriesShadowOutput::new(plot, style, 0.0)?;
  let casters = lines
    .iter()
    .filter_map(|line| match line {
      PageItem::Path(path) => Some(path.clone()),
      _ => None,
    })
    .collect();
  lower_shadow(casters, effect, output)
}

fn shadow_projection(
  paths: &[PathItem<'_>],
  effect: &ImageEffect,
  powerpoint_columns: bool,
) -> Option<(kurbo::Affine, kurbo::Rect)> {
  // PowerPoint anchors the transform to the painted series. Excel uses
  // the logical shape and includes its outline only for the allocation.
  let anchor = paths
    .iter()
    .map(|path| {
      to_kurbo(if powerpoint_columns {
        path_paint_bounds(path)
      } else {
        path.bounds
      })
    })
    .reduce(|bounds, part| bounds.union(part))?;
  let transform = outer_shadow_caster_transform(effect, anchor)?;
  let [_, yx, xy, _, _, _] = transform.as_coeffs();
  if powerpoint_columns && xy == 0.0 && yx == 0.0 {
    return Some((transform, transform_rect_bounds(anchor, transform)));
  }
  let projected = paths
    .iter()
    .map(|path| {
      if powerpoint_columns {
        projected_column_bounds(path, transform)
      } else {
        transform_rect_bounds(to_kurbo(path_paint_bounds(path)), transform)
      }
    })
    .reduce(|bounds, part| bounds.union(part))?;
  Some((transform, projected))
}

fn projected_column_bounds(path: &PathItem<'_>, transform: kurbo::Affine) -> kurbo::Rect {
  // A shear moves a round or bevel join less than the corner of its
  // bounding box. Project the widened outline before taking its bounds.
  if let Some(pen) = path.stroke.as_ref()
    && (pen.color.a != 0 || pen.pattern.is_some() || pen.gradient.is_some())
    && let Some(outline) = crate::common::drawingml_stroke::solid_path_pen(path, pen)
  {
    use kurbo::Shape;
    return transform_rect_bounds(to_kurbo(path.bounds), transform)
      .union((transform * outline).bounding_box());
  }
  transform_rect_bounds(to_kurbo(path_paint_bounds(path)), transform)
}

fn lower_shadow(
  paths: Vec<PathItem<'static>>,
  effect: &ImageEffect,
  output: SeriesShadowOutput,
) -> Option<ImageItem> {
  let ImageEffect::OuterShadow {
    blur_radius_px,
    color,
    ..
  } = *effect
  else {
    return None;
  };
  let (transform, projected) = shadow_projection(&paths, effect, output.powerpoint_columns)?;
  let visible = projected.intersect(output.allocation_clip);
  if visible.width() <= 0.0 || visible.height() <= 0.0 {
    return None;
  }

  let radius_pt = blur_radius_px * units::POINTS_PER_CSS_PIXEL;
  let print_scale = output.print_scale;
  let divisor = direct2d_balanced_blur_prescale_divisor(blur_radius_px * print_scale);
  let physical_density = output.dpi / (units::POINTS_PER_INCH * divisor as f32);
  let scaled_radius = radius_pt * print_scale;
  let print_transform = kurbo::Affine::scale(f64::from(print_scale));
  let physical = print_transform.transform_rect_bbox(visible);
  // The columns use the scaled chart's vector grid. Excel allocates their
  // shadow images on the final sheet's printer grid.
  let sample = office_shape_shadow_bitmap_sample_bounds(
    to_common(physical),
    EffectOutputBounds {
      left_pt: -scaled_radius,
      top_pt: -scaled_radius,
      right_pt: physical.width() as f32 + scaled_radius,
      bottom_pt: physical.height() as f32 + scaled_radius,
    },
    scaled_radius,
    physical_density,
  );
  let sample = if output.classic_columns || output.powerpoint_columns {
    clip_fixed_output_effect_sample(
      sample,
      scaled_radius,
      physical_density,
      to_common(print_transform.transform_rect_bbox(output.allocation_clip)),
    )
  } else {
    sample
  };
  let density = physical_density * print_scale;
  let sample = if print_scale != 1.0 {
    let unscale = print_scale.recip();
    common_rect(
      sample.origin.x.0 * unscale,
      sample.origin.y.0 * unscale,
      sample.size.width.0 * unscale,
      sample.size.height.0 * unscale,
    )
  } else {
    sample
  };
  let span_x = sample.size.width.0 + 0.5 / density;
  let span_y = sample.size.height.0 + 0.5 / density;
  let pixel_count = |span: f32, clipped_end: bool| {
    let bars = output.legacy_series == Some(ChartSeriesKind::Bar);
    if output.classic_columns || bars {
      // The fixed-output tile rounds in printer dots. Retain the half-sample
      // ties when the shortened PDF matrix and the restored span use f32.
      let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
      let dots = (span * print_scale / dot).round();
      // A free bar edge includes its outer half-dot in the allocation
      // only. Excel's 48 dpi tiles round 1680 dots down and 1681 up,
      // while the worksheet boundary cuts the last dot at its center.
      let dots = if bars && !clipped_end {
        dots + 0.5
      } else {
        dots
      };
      let density_denominator = f64::from(units::OFFICE_FIXED_OUTPUT_DPI) * f64::from(divisor);
      (f64::from(dots) * f64::from(output.dpi) / density_denominator).round() as u32
    } else {
      (span * density).round() as u32
    }
  };
  let width_px = pixel_count(span_x, visible.x1 < projected.x1);
  let height_px = pixel_count(span_y, visible.y1 < projected.y1);
  // Blur samples outside the final allocation can affect the last visible
  // row. Keep one kernel of working padding before cropping the bitmap.
  let radius_px = radius_pt * density;
  let padding = if visible == projected {
    0
  } else {
    radius_px.ceil() as u32
  };
  let extra = padding.checked_mul(2)?;
  let work_width = width_px.checked_add(extra)?;
  let work_height = height_px.checked_add(extra)?;
  if width_px == 0
    || height_px == 0
    || !fixed_output_effect_raster_size_fits(work_width, work_height)
  {
    return None;
  }
  let scale_x = width_px as f32 / span_x;
  let scale_y = height_px as f32 / span_y;
  let mapping = PageToRasterMapping {
    width_px: work_width,
    height_px: work_height,
    scale_x,
    scale_y,
    translate_x: padding as f32 - sample.origin.x.0 * scale_x,
    translate_y: padding as f32 - sample.origin.y.0 * scale_y,
    text_hinting: None,
  };
  let antialiasing = if fixed_output_effect_raster_size_fits(
    work_width.saturating_mul(8),
    work_height.saturating_mul(4),
  ) {
    RasterPrimitiveAntialiasing::OfficeAntiAlias8x4PixelOffsetHalf
  } else {
    RasterPrimitiveAntialiasing::PerPrimitive
  };
  let mut clip_path = rectangle_path_commands(to_common(output.clip));
  // PowerPoint uses a rectangular plot clip for unoutlined fills and
  // cuts out the foreground of an outlined series in the same path.
  if output.pivot
    || output.legacy_series.is_some()
    || output.classic_columns
    || (output.powerpoint_columns && paths.iter().any(|path| path.stroke.is_some()))
  {
    // The series has an even-odd clip around its own foreground.
    // Other series can still receive this shadow before the vector paint.
    for path in &paths {
      let caster = to_kurbo(path.bounds).intersect(output.clip);
      if caster.width() > 0.0 && caster.height() > 0.0 {
        clip_path.extend(rectangle_path_commands(to_common(caster)));
      }
    }
  }
  if output.chartsheet {
    // Excel clips each series shadow to the plot outside that series. This
    // also preserves the holes in transparent area and stacked-column plots.
    use crate::common::PathCommand;
    for path in &paths {
      if let Some((first, rest)) = path.points.split_first() {
        clip_path.push(PathCommand::MoveTo(*first));
        clip_path.extend(rest.iter().copied().map(PathCommand::LineTo));
        clip_path.push(PathCommand::Close);
      }
    }
  }
  let mut items = paths
    .into_iter()
    .map(|mut path| {
      if output.whole_pixel_stroke
        && let Some(stroke) = &mut path.stroke
      {
        // The worksheet effect tile realizes its pen at bitmap resolution.
        // The authored stroke still supplies the vector and tile allocation.
        stroke.width.0 = (stroke.width.0 * density).round().max(1.0) / density;
      }
      if output.pivot || output.legacy_series.is_some() {
        printer_shadow_caster(path, density, output.legacy_series.is_some())
      } else {
        DisplayItem::Path(path)
      }
    })
    .collect::<Vec<_>>();
  if output.powerpoint_columns {
    // The shadow uses the completed caster-to-bitmap transform. Its actual
    // x density decides half-pixel ties, including on scaled and skewed bars.
    use crate::common::drawingml_device_stroke::{DeviceStrokeTransform, TransformPrecision};
    let device =
      kurbo::Affine::scale_non_uniform(f64::from(scale_x), f64::from(scale_y)) * transform;
    let [a, b, c, d, _, _] = device.as_coeffs();
    let pen = DeviceStrokeTransform::new([a, b, c, d], TransformPrecision::Paint)?;
    crate::common::drawingml_shape_raster::realize_powerpoint_effect_strokes(
      &mut items, pen, true,
    )?;
  }
  let pixels =
    rasterize_transformed_vector_items_at_mapping(&items, mapping, antialiasing, transform)?;
  let shadow = blur_projected_shadow(&pixels, radius_px, color);
  let shadow = if padding > 0 {
    image::imageops::crop_imm(&shadow, padding, padding, width_px, height_px).to_image()
  } else {
    shadow
  };
  let mut image = chart_raster_image(&shadow, sample)?;
  if output.legacy_series.is_some() || output.classic_columns {
    image.content_type = Some(crate::common::OFFICE_CHART_MARKER_BITMAP_CONTENT_TYPE.to_owned());
  }
  image.clip_path = clip_path;
  Some(image)
}

fn printer_shadow_caster(
  path: PathItem<'static>,
  density: f32,
  reserve_both_axes: bool,
) -> DisplayItem<'static> {
  let mut bounds = path.bounds;
  if let Some(stroke) = &path.stroke {
    // The vertical sides of a narrow column retain an effect-device pixel
    // of pen coverage. The horizontal edges keep the authored pen and the
    // original vector rectangle still owns allocation and the clip hole.
    let reserve = (density.recip() - stroke.width.0).max(0.0);
    bounds.origin.x.0 -= reserve * 0.5;
    bounds.size.width.0 += reserve;
    if reserve_both_axes {
      // Legacy worksheet bars and columns keep one effect-device pixel of
      // pen coverage on all four edges.
      bounds.origin.y.0 -= reserve * 0.5;
      bounds.size.height.0 += reserve;
    }
  }
  DisplayItem::Path(chart_data_rectangle_path(RectItem {
    bounds,
    fill: path.fill,
    stroke: path.stroke,
  }))
}

fn to_kurbo(rect: Rect) -> kurbo::Rect {
  let left = f64::from(rect.origin.x.0);
  let top = f64::from(rect.origin.y.0);
  kurbo::Rect::new(
    left,
    top,
    left + f64::from(rect.size.width.0),
    top + f64::from(rect.size.height.0),
  )
}

fn to_common(rect: kurbo::Rect) -> Rect {
  common_rect(
    rect.x0 as f32,
    rect.y0 as f32,
    rect.width() as f32,
    rect.height() as f32,
  )
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::common::{Color, Pt, Stroke, StrokeJoin};

  #[test]
  fn sheared_column_preserves_the_pen_join_in_the_shadow_bounds() {
    let transform = kurbo::Affine::new([1.0, 0.0, 0.75, 1.0, 0.0, 0.0]);
    // Projecting the corner adds the full (1 + 0.75) for a miter,
    // the radius of (1, 0.75) for a round join, and one for a bevel.
    for (join, edge) in [
      (StrokeJoin::Round, 2.5),
      (StrokeJoin::Bevel, 2.0),
      (StrokeJoin::Miter { limit: None }, 3.5),
    ] {
      let path = chart_data_rectangle_path(RectItem {
        bounds: common_rect(0.0, 0.0, 10.0, 10.0),
        stroke: Some(Stroke {
          width: Pt(4.0),
          color: Color {
            a: 255,
            ..Default::default()
          },
          join: Some(join),
          ..Default::default()
        }),
        ..Default::default()
      });
      let bounds = projected_column_bounds(&path, transform);
      assert!((bounds.x0 + edge).abs() < 0.01, "{join:?} {bounds:?}");
      assert!(
        (bounds.x1 - 17.5 - edge).abs() < 0.01,
        "{join:?} {bounds:?}"
      );
    }
  }
}
