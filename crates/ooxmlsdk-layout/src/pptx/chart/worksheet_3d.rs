use super::*;
use crate::common::drawingml_shape_raster::{PageToRasterMapping, resize_premultiplied_rgba};

/// Excel's filled contour is an overhead view of the same surface used
/// for a free-rotating 3-D chart. Ticks sit on the projected floor.
pub(crate) struct Contour {
  camera: Chart3DProjection,
  rows: usize,
  columns: usize,
  outline: Option<RgbColor>,
  grid: Option<RgbColor>,
}

impl Contour {
  pub fn new(plot: PlotRect, view: Chart3DView, rows: usize, columns: usize) -> Self {
    let aspect = word_surface_model_aspect(rows, columns);
    let mut camera =
      Chart3DProjection::perspective_grid(view, plot, plot.height / plot.width, aspect);
    camera.model_pen_scale = Some(camera.scale * camera.model_width / plot.width);
    Self {
      camera,
      rows,
      columns,
      outline: None,
      grid: None,
    }
  }

  pub fn outline(&mut self, color: RgbColor) {
    self.outline = Some(color);
  }

  pub fn grid(&mut self, color: RgbColor) {
    self.grid = Some(color);
  }

  pub fn floor(&self, column: usize, row: usize) -> (f32, f32) {
    let plot = self.camera.input;
    self.camera.project(
      plot.left + plot.width * column as f32 / (self.columns - 1) as f32,
      plot.top + plot.height,
      row as f32 / (self.rows - 1) as f32,
    )
  }

  pub fn image(
    &self,
    scale: crate::render::chart::LinearAxisScale,
    value: impl Fn(usize, usize) -> Option<f64>,
    color: impl Fn(u32) -> RgbColor,
    print: WorksheetChartPrint,
    dpi: f32,
  ) -> Option<ImageItem> {
    let plot = self.camera.input;
    let cells = surface_grid(
      self.rows,
      self.columns,
      |column| plot.left + plot.width * column as f32 / (self.columns - 1) as f32,
      |row| row as f32 / (self.rows - 1) as f32,
      value,
    );
    let camera = self.camera;
    let mut mesh = cartesian_prism::PrismMesh::new(camera, ChartSpecular::None);
    mesh.scene = surface_mesh(camera, scale, cells, &[], color);
    // Coplanar edges and the band faces share the depth buffer and MSAA
    // samples. Compositing strokes afterward doubles the edge coverage.
    let radius = camera.pen_width(0.75, 1.) / (2. * camera.scale);
    let [w, h, d] =
      [camera.model_width, camera.model_height, camera.model_depth].map(|span| span * 0.5);
    if let Some(pen) = self.outline {
      mesh.stroke(
        &[[-w, h, -d], [-w, h, d], [w, h, d], [w, h, -d], [-w, h, -d]],
        camera.unlit_pen_color(pen),
        radius,
      );
    }
    if let Some(pen) = self.grid {
      for value in crate::render::chart::axis_tick_values(scale) {
        let ratio = axis_value_ratio(value, scale) as f32;
        let y = h * (1. - 2. * ratio) * if scale.reversed { -1. } else { 1. };
        mesh.stroke(
          &[[-w, y, -d], [-w, y, d], [w, y, d]],
          camera.unlit_pen_color(pen),
          radius,
        );
      }
    }
    chart_3d_scene_image(
      &[],
      Some(common_rect(plot.left, plot.top, plot.width, plot.height)),
      dpi,
      ChartLayoutProfile::Excel,
      Some(WorksheetChartPrint {
        lossless_scene: true,
        ..print
      }),
      word_scene_tiles::SceneLayers {
        mesh: Some(&mesh.scene),
        ..Default::default()
      },
    )
  }
}

/// A parallel category plot in worksheet coordinates. Fit the complete
/// volume before projecting boxes, grid lines, and label anchors.
pub(crate) struct ParallelColumns {
  camera: Chart3DProjection,
  viewport: crate::common::Rect,
  items: Vec<PageItem>,
}

impl ParallelColumns {
  pub fn new(plot: ChartFrame, view: Chart3DView, depth: f32) -> Self {
    let area = PlotRect {
      left: plot.x_pt,
      top: plot.y_pt,
      width: plot.width_pt,
      height: plot.height_pt,
    };
    let mut camera =
      Chart3DProjection::from_slot_grid(view, area, area.height / area.width, (1., depth));
    let viewport = camera.fit_word_parallel_volume(1.);
    Self {
      camera,
      viewport,
      items: Vec::new(),
    }
  }

  pub fn project(&self, x: f32, y: f32, depth: f32) -> (f32, f32) {
    self.camera.project(x, y, depth)
  }

  pub fn axis(&mut self, points: &[(f32, f32, f32)], pen: &crate::common::Stroke<'static>) {
    word_parallel_lines::lower_styled_axis(&mut self.items, self.camera, points, pen, 1.);
  }

  pub fn gridline(&mut self, height: f32, pen: &crate::common::Stroke<'static>) {
    word_parallel_lines::lower_grid(
      &mut self.items,
      self.camera,
      height,
      false,
      pen.width.0,
      1.,
      pen.color,
    );
  }

  pub fn floor(&mut self, pen: &crate::common::Stroke<'static>) {
    word_parallel_lines::lower_wall_outline(
      &mut self.items,
      self.camera,
      pen,
      1.,
      word_parallel_lines::Wall::Floor { occlude: false },
    );
  }

  pub fn box_marker(
    &mut self,
    left_top: (f32, f32),
    right_bottom: (f32, f32),
    gap: f32,
    color: RgbColor,
  ) {
    let inset = 0.5 * (1. - 1. / (1. + gap));
    lower_3d_box(
      &mut self.items,
      self.camera,
      left_top,
      right_bottom,
      MarkerDepth {
        front: inset,
        back: 1. - inset,
      },
      color,
      ChartSpecular::None,
    );
  }

  pub fn finish(self, print: WorksheetChartPrint, dpi: f32) -> Vec<PageItem> {
    if let Some(image) = chart_3d_scene_image(
      &self.items,
      Some(self.viewport),
      dpi,
      ChartLayoutProfile::Excel,
      Some(print),
      Default::default(),
    ) {
      vec![PageItem::Image(image)]
    } else {
      self.items
    }
  }
}

pub(crate) fn parallel_column_chartsheet(
  chart: &ClusteredColumnChart<'_>,
  chartsheet: bool,
) -> bool {
  chartsheet
    && chart.view_3d.is_some_and(|view| view.right_angle_axes)
    && chart
      .series
      .first()
      .is_some_and(|series| series.kind == ChartSeriesKind::Column)
}

pub(crate) fn category_scene_kind(
  chart: &ClusteredColumnChart<'_>,
  chartsheet: bool,
) -> Option<ChartSeriesKind> {
  let first = chart.series.first()?;
  let supported_caption = |text, position: Option<&c::TickLabelPosition>, allow_low: bool| {
    category_axis_text_rotation_degrees(text) == 0.0
      && position.is_none_or(|position| {
        matches!(
          position.val,
          None | Some(c::TickLabelPositionValues::NextTo | c::TickLabelPositionValues::None)
        ) || (allow_low && position.val == Some(c::TickLabelPositionValues::Low))
      })
  };
  let axes = chart.axis_sets.first()?;
  let hidden_depth_axis = axes.series_axis.is_none_or(|axis| {
    axis
      .delete
      .as_ref()
      .is_some_and(|deleted| deleted.val.is_none_or(|value| value.as_bool()))
  });
  let parallel_chartsheet_columns = parallel_column_chartsheet(chart, chartsheet);
  let supported_grouping = match (first.kind, first.grouping) {
    (ChartSeriesKind::Column, ChartSeriesGrouping::Standard) => {
      axes.series_axis.is_none_or(|axis| {
        supported_caption(
          axis.text_properties.as_deref(),
          axis.tick_label_position.as_ref(),
          false,
        )
      })
    }
    (
      ChartSeriesKind::Bar | ChartSeriesKind::Column,
      ChartSeriesGrouping::Clustered
      | ChartSeriesGrouping::Stacked
      | ChartSeriesGrouping::PercentStacked,
    ) => hidden_depth_axis,
    _ => false,
  };
  (chart.view_3d.is_some_and(|view| {
    view.right_angle_axes
      || (!chartsheet && first.kind == ChartSeriesKind::Bar)
      || (chartsheet
        && chart.series.len() == 1
        && first.kind == ChartSeriesKind::Column
        && first.grouping == ChartSeriesGrouping::Clustered)
  }) && chart.axis_sets.len() == 1
    && supported_grouping
    && chart.category_axis_shifted
    && chart.category_hierarchy.is_none()
    && match chart.plot_layout {
      None => chart.data_table.is_none(),
      Some(layout) => {
        layout.targets_inner_plot
          && match first.kind {
            ChartSeriesKind::Column => {
              !chart.category_axis_reversed
                && if chartsheet {
                  hidden_depth_axis
                } else {
                  chart.data_table.is_none()
                }
            }
            ChartSeriesKind::Bar => !chartsheet && hidden_depth_axis && chart.data_table.is_none(),
            _ => false,
          }
      }
    }
    && (chart.title_layout.is_none()
      || ((parallel_chartsheet_columns
        || (!chartsheet && (first.kind == ChartSeriesKind::Bar || chart.plot_layout.is_some())))
        && chart.title_rotation_deg.abs() <= f32::EPSILON))
    && (chart.category_axis_title.is_none()
      || (parallel_chartsheet_columns && chart.category_axis_title_layout.is_some()))
    && (chart.value_axis_title.is_none()
      || (parallel_chartsheet_columns && chart.value_axis_title_layout.is_some()))
    && chart.additional_axis_titles.is_empty()
    && (chart.legend_layout.is_none()
      || parallel_chartsheet_columns
      || matches!(
        chart.legend_position,
        Some(ChartLegendPosition::Left | ChartLegendPosition::Right)
      ))
    && !chart.legend_overlay
    && chart
      .category_axis
      .map(|axis| {
        (
          axis.text_properties.as_deref(),
          axis.tick_label_position.as_ref(),
        )
      })
      .or_else(|| {
        chart
          .date_axis
          .filter(|_| first.kind == ChartSeriesKind::Bar)
          .map(|axis| {
            (
              axis.text_properties.as_deref(),
              axis.tick_label_position.as_ref(),
            )
          })
      })
      .is_some_and(|(text, position)| supported_caption(text, position, true))
    && chart.value_axis.is_some_and(|axis| {
      supported_caption(
        axis.text_properties.as_deref(),
        axis.tick_label_position.as_ref(),
        false,
      )
    })
    && chart
      .series
      .iter()
      .all(|series| series.kind == first.kind && series.is_3d && series.grouping == first.grouping))
  .then_some(first.kind)
}

pub(super) fn page_scene_image(
  items: &[crate::common::DisplayItem<'static>],
  viewport: crate::common::Rect,
  print: WorksheetChartPrint,
  raster_dpi: f32,
  layers: word_scene_tiles::SceneLayers<'_>,
) -> Option<ImageItem> {
  let (image, bounds, target) =
    page_scene_bitmap(viewport, print, raster_dpi, |view, size, grid| {
      word_scene_tiles::rasterize(items, view, size, grid, layers)
    })?;
  if print.lossless_scene {
    return lossless_scene_image(image, bounds, target);
  }
  let mut image = chart_raster_image_with_target(&image, bounds, Some(target), None)?;
  image.content_type = Some("application/vnd.ooxmlsdk.wordprocessing-chart-3d+png".to_owned());
  Some(image)
}

pub(super) fn flat_chart_area_image(
  path: &crate::common::PathItem<'static>,
  effects: Option<&crate::common::drawingml_image_effects::ImageEffectContainer>,
  print: WorksheetChartPrint,
  raster_dpi: f32,
) -> Option<ImageItem> {
  use crate::common::{drawingml_image_effects as fx, drawingml_shape_raster as raster};
  if matches!(path.fill, crate::common::Fill::None) {
    return None;
  }
  let bounds = path.bounds;
  let (width, height) = (bounds.size.width.0, bounds.size.height.0);
  let effects = effects.filter(|container| !container.effects.is_empty());
  let region = if let Some(effects) = effects {
    let backdrop = fx::unchanged_foreground_backdrop(effects)?;
    fx::simple_outer_shadow_translation(&backdrop)?;
    fx::container_output_bounds(&backdrop, width, height)?
  } else {
    fx::EffectOutputBounds {
      left_pt: 0.0,
      top_pt: 0.0,
      right_pt: width,
      bottom_pt: height,
    }
  };
  // The fill and its translated blur share one scene canvas with two printer
  // guard dots on each edge. The vector outline owns no part of this surface.
  let guard = 2.0 * WORD_FIXED_CHART_DATA_EDGE_GRID_PT;
  let left = region.left_pt.min(0.0) - guard;
  let top = region.top_pt.min(0.0) - guard;
  let viewport = common_rect(
    bounds.origin.x.0 + left,
    bounds.origin.y.0 + top,
    region.right_pt.max(width) + guard - left,
    region.bottom_pt.max(height) + guard - top,
  );
  let mut fill = path.clone();
  fill.stroke = None;
  let source = [crate::common::DisplayItem::Path(fill)];
  let (pixels, bounds, target) =
    page_scene_bitmap(viewport, print, raster_dpi, |view, _, mapping| {
      let mut image = raster::rasterize_vector_items_at_mapping(
        &source,
        mapping,
        raster::RasterPrimitiveAntialiasing::PerPrimitive,
      )?;
      if let Some(effects) = effects {
        let pt_per_px = crate::units::POINTS_PER_CSS_PIXEL;
        fx::apply_container_to_padded_image_with_sources_on_raster(
          &mut image,
          effects,
          fx::ImageEffectContentBounds {
            left_px: (bounds.origin.x.0 - view.origin.x.0) / pt_per_px,
            top_px: (bounds.origin.y.0 - view.origin.y.0) / pt_per_px,
            width_px: width / pt_per_px,
            height_px: height / pt_per_px,
          }
          .into(),
          Default::default(),
          fx::EffectRasterScale {
            x: mapping.scale_x * pt_per_px,
            y: mapping.scale_y * pt_per_px,
          },
        )?;
      }
      Some(image)
    })?;
  lossless_scene_image(pixels, bounds, target)
}

fn lossless_scene_image(
  mut pixels: image::RgbaImage,
  bounds: crate::common::Rect,
  target: (u32, u32),
) -> Option<ImageItem> {
  if pixels.dimensions() != target {
    pixels = resize_premultiplied_rgba(
      &pixels,
      target.0,
      target.1,
      image::imageops::FilterType::Triangle,
    );
  }
  let mut image = chart_raster_image(&pixels, bounds)?;
  image.content_type = Some(crate::common::OFFICE_CHART_MARKER_BITMAP_CONTENT_TYPE.to_owned());
  Some(image)
}

fn page_scene_bitmap(
  viewport: crate::common::Rect,
  print: WorksheetChartPrint,
  raster_dpi: f32,
  rasterize: impl FnOnce(
    crate::common::Rect,
    (u32, u32),
    PageToRasterMapping,
  ) -> Option<image::RgbaImage>,
) -> Option<(image::RgbaImage, crate::common::Rect, (u32, u32))> {
  let grid = f64::from(WORD_FIXED_CHART_DATA_EDGE_GRID_PT);
  let nominal_ratio = f64::from(raster_dpi) / f64::from(crate::units::OFFICE_FIXED_OUTPUT_DPI);
  let tiled = matches!(print.samples, ExcelChartPrintSamples::WorksheetTiled);
  let dots_per_sample = f64::from(crate::units::OFFICE_FIXED_OUTPUT_DPI) / f64::from(raster_dpi);
  let enclose = |start: f32, extent: f32, origin: f64, tolerance: f64| {
    let dot = |point: f64| {
      let coordinate = (point - origin) / grid;
      let nearest = coordinate.round();
      if (coordinate - nearest).abs() < tolerance {
        nearest
      } else {
        coordinate
      }
    };
    let first = dot(f64::from(start)).floor();
    let last = dot(f64::from(start) + f64::from(extent)).ceil();
    (origin + first * grid, (last - first) * grid)
  };
  // Chart bitmaps retain the sheet's printer lattice through the page
  // translation. An origin at the page corner shifts the preview and
  // continuation samples when the worksheet has a non-integral scale. An
  // already aligned chart or clip edge keeps its dot after f32 conversion.
  let (left, width) = enclose(
    viewport.origin.x.0,
    viewport.size.width.0,
    print.sheet_origin[0],
    0.0001,
  );
  let (top, height) = enclose(
    viewport.origin.y.0,
    viewport.size.height.0,
    print.sheet_origin[1],
    0.0001,
  );
  let canvas = common_rect(left as f32, top as f32, width as f32, height as f32);
  let clipped = if let Some(clip) = print.page_clip {
    let (left, width) = enclose(
      clip.origin.x.0,
      clip.size.width.0,
      print.sheet_origin[0],
      0.001,
    );
    let (top, height) = enclose(
      clip.origin.y.0,
      clip.size.height.0,
      print.sheet_origin[1],
      0.001,
    );
    worksheet_scene_intersection(
      canvas,
      common_rect(left as f32, top as f32, width as f32, height as f32),
    )?
  } else {
    canvas
  };
  let axis = |start: f64,
              span: f64,
              visible_start: f32,
              visible_span: f32,
              logical_start: f32,
              logical_span: f32,
              origin: f64| {
    let first = ((f64::from(visible_start) - origin) / grid).round();
    let dots = (f64::from(visible_span) / grid).round();
    let start_offset = ((first * grid + origin - start) / grid).round();
    let full_dots = (span / grid).round();
    let logical_piece_start = logical_start + logical_span * (start_offset / full_dots) as f32;
    let logical_piece_span = logical_span * (dots / full_dots) as f32;
    // Print samples occupy a whole number of printer dots. Clipping keeps
    // that absolute phase on each page, including an exactly aligned end.
    let regular = if tiled {
      f64::from(chart_tile_axis_samples(first, first + dots, nominal_ratio))
    } else if start_offset > 0.0 && dots < full_dots && dots_per_sample.fract() != 0.0 {
      let offset = (f64::from(logical_piece_start) - (origin + first * grid)) / grid;
      // A continuation whose logical viewport starts in the first printer
      // dot includes that dot's sample at the clipped edge.
      let offset = if offset.abs() < 0.5 { 0.0 } else { offset };
      ((dots - offset) * nominal_ratio).floor() + 1.0
    } else {
      ((first + dots - 0.5) * nominal_ratio).floor() - (first * nominal_ratio).floor() + 1.0
    };
    (
      logical_piece_start,
      logical_piece_span,
      dots as u32,
      regular.max(1.0) as u32,
    )
  };
  let (x, w, printer_width, direct_width) = axis(
    left,
    width,
    clipped.origin.x.0,
    clipped.size.width.0,
    viewport.origin.x.0,
    viewport.size.width.0,
    print.sheet_origin[0],
  );
  let (y, h, printer_height, direct_height) = axis(
    top,
    height,
    clipped.origin.y.0,
    clipped.size.height.0,
    viewport.origin.y.0,
    viewport.size.height.0,
    print.sheet_origin[1],
  );
  let printer = (printer_width, printer_height);
  let thin = !tiled
    && direct_width.min(direct_height) < 50
    && u64::from(printer_width) * u64::from(printer_height) <= 16_000_000;
  let (width_px, height_px) = if thin {
    printer
  } else {
    (direct_width, direct_height)
  };
  if u64::from(width_px) * u64::from(height_px) > 16_000_000 {
    return None;
  }
  let scale_x = width_px as f32 / w;
  let scale_y = height_px as f32 / h;
  let image = rasterize(
    common_rect(x, y, w, h),
    printer,
    PageToRasterMapping {
      width_px,
      height_px,
      scale_x,
      scale_y,
      translate_x: -x * scale_x,
      translate_y: -y * scale_y,
      text_hinting: None,
    },
  )?;
  let bounds = common_rect(
    clipped.origin.x.0,
    clipped.origin.y.0,
    chart_bitmap_extent(f64::from(printer_width) * grid, width_px),
    chart_bitmap_extent(f64::from(printer_height) * grid, height_px),
  );
  let pixels = |dots: u32, direct: u32, extent| {
    if thin {
      // A narrow continuation paints on the printer grid before PDF image
      // reduction. Its final dot owns the half-dot placement boundary, and
      // only sample centers strictly before that boundary are exported.
      let count = (f64::from(dots) - 0.5) * nominal_ratio * f64::from(print.scale);
      (count.ceil() - 1.0).max(1.0) as u32
    } else {
      let trigger = if raster_dpi <= crate::units::CSS_PIXELS_PER_INCH {
        150.0
      } else {
        275.0
      };
      crate::units::office_fixed_output_reduce_bitmap_axis(
        direct,
        extent * print.scale,
        raster_dpi,
        trigger,
      )
    }
  };
  let target = (
    pixels(printer_width, width_px, bounds.size.width.0),
    pixels(printer_height, height_px, bounds.size.height.0),
  );
  let [left, top, width, height] = crate::units::office_image_matrix_bounds(
    print.page_size[1],
    bounds.origin.x.0 * print.scale,
    print.page_size[1] - (bounds.origin.y.0 + bounds.size.height.0) * print.scale,
    bounds.size.width.0 * print.scale,
    bounds.size.height.0 * print.scale,
  );
  let bounds = common_rect(
    left / print.scale,
    top / print.scale,
    width / print.scale,
    height / print.scale,
  );
  Some((image, bounds, target))
}
