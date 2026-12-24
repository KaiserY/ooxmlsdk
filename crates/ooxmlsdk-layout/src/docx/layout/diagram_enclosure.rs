//! Project regenerated SmartArt paint onto Word's inline recording grid.

use super::*;

mod contour;
mod projected;

use super::super::diagram::{RECORDING_DPI, recording_effect_extent, recording_path_bounds};

#[derive(Default)]
struct Recording {
  geometry: Option<KurboRect>,
  ink: Option<KurboRect>,
  text: Option<KurboRect>,
}

fn include(bounds: &mut Option<KurboRect>, rect: KurboRect) {
  *bounds = Some(bounds.map_or(rect, |old| old.union(rect)));
}

fn pixel(pt: f32) -> f64 {
  (f64::from(pt) * f64::from(RECORDING_DPI) / 72.0).round()
}

fn baseline(run: &TextItem, metrics: &mut TextMetrics) -> f32 {
  let offset = if run.origin_is_baseline {
    0.0
  } else if run.style.use_windows_font_metrics {
    metrics.baseline_offset_in_line_with_windows_metrics_for_text(
      &run.text,
      &run.style,
      run.line_height_pt,
    )
  } else {
    metrics.baseline_offset_in_line_for_text(&run.text, &run.style, run.line_height_pt)
  };
  run.y_pt + offset
}

fn recorded_text_cell(run: &TextItem, metrics: &mut TextMetrics, dpi: f32) -> Option<common::Rect> {
  let cell = metrics.gdi_printer_cell_metrics(&run.text, &run.style, dpi)?;
  let height = cell.ascent_with_leading_pt + cell.descent_pt;
  let y = baseline(run, metrics);
  let width = metrics.measure_text(&run.text, &run.style);
  // Word's text recording adds half a cell on both horizontal edges, one
  // quarter above ascent (including leading), and half below descent.
  let top = y - cell.ascent_with_leading_pt - height / 4.0;
  let bottom = y + cell.descent_pt + height / 2.0;
  Some(common_rect(
    run.x_pt - height / 2.0,
    top,
    width + height,
    bottom - top,
  ))
}

pub(super) fn effect_text_bounds(
  items: &[PageItem],
  metrics: &mut TextMetrics,
) -> Option<common::Rect> {
  let mut bounds = None;
  for item in items {
    let rect = match item {
      PageItem::IndependentTextFrame(children)
      | PageItem::Group(children)
      | PageItem::FloatingDrawing {
        items: children, ..
      }
      | PageItem::InlineObjectGroup(children) => effect_text_bounds(children, metrics),
      PageItem::Text(run)
        if !run.style.semantic_only
          && !run.style.hidden
          && run.style.rotation_deg == 0.0
          && !run
            .text
            .chars()
            .all(|c| c.is_whitespace() || c == '\u{200b}') =>
      {
        Some(recorded_text_cell(
          run,
          metrics,
          units::OFFICE_FIXED_OUTPUT_DPI,
        )?)
      }
      _ => None,
    };
    if let Some(rect) = rect {
      bounds = Some(bounds.map_or(rect, |previous| union_common_rect(previous, rect)));
    }
  }
  bounds
}

impl Recording {
  fn path(&mut self, bounds: KurboRect, filled: bool, pen: Option<f32>) {
    if !filled && pen.is_none() {
      return;
    }
    if let Some(rect) = recording_path_bounds(bounds, pen) {
      include(&mut self.geometry, rect);
    }
  }

  fn run(&mut self, run: &TextItem, metrics: &mut TextMetrics) -> Option<()> {
    if run.style.semantic_only || run.style.hidden || run.text.chars().all(char::is_whitespace) {
      return Some(());
    }
    if run.style.rotation_deg != 0.0 {
      return None;
    }
    let baseline = baseline(run, metrics);
    if let Some((l, t, r, b)) = text_item_ink_bounds_with_paint_metrics(
      run,
      metrics,
      &run.style,
      std::convert::identity,
      Some(baseline),
      false,
      true,
    ) {
      include(
        &mut self.ink,
        KurboRect::new(pixel(l), pixel(t), pixel(r), pixel(b)),
      );
    }
    let cell = metrics.gdi_printer_cell_metrics(&run.text, &run.style, RECORDING_DPI)?;
    let height = pixel(cell.ascent_pt + cell.descent_pt);
    let radius = (height / 2.0).ceil();
    let width = metrics.measure_text(&run.text, &run.style);
    include(
      &mut self.text,
      KurboRect::new(
        pixel(run.x_pt) - radius,
        pixel(baseline) - height - 1.0,
        pixel(run.x_pt + width) + radius,
        pixel(baseline) + pixel(cell.descent_pt) + radius,
      ),
    );
    Some(())
  }

  fn items(&mut self, items: &[PageItem], metrics: &mut TextMetrics) -> Option<()> {
    for item in items {
      match item {
        PageItem::IndependentTextFrame(items)
        | PageItem::Group(items)
        | PageItem::InlineObjectGroup(items)
        | PageItem::FloatingDrawing { items, .. } => self.items(items, metrics)?,
        PageItem::Text(run) => self.run(run, metrics)?,
        PageItem::Rect(r) => self.path(
          KurboRect::new(
            r.x_pt.into(),
            r.y_pt.into(),
            (r.x_pt + r.width_pt).into(),
            (r.y_pt + r.height_pt).into(),
          ),
          r.fill_color.is_some() && r.fill_opacity > 0.0,
          r.stroke
            .filter(|_| r.stroke_opacity > 0.0)
            .map(|p| p.width_pt),
        ),
        PageItem::Path(p) => {
          let fill = match &p.fill {
            common::Fill::None => false,
            common::Fill::Solid(c) => c.a != 0,
            _ => return None,
          };
          let stroke = p.stroke.as_ref().filter(|s| s.color.a != 0);
          if stroke.is_some_and(|s| {
            s.resolved_dash().is_some()
              || s.pattern.is_some()
              || s.gradient.is_some()
              || s.alignment == Some(common::StrokeAlignment::Inside)
              || !matches!(s.compound, None | Some(common::StrokeCompound::Single))
              || s
                .head_end
                .is_some_and(|end| end.kind != common::StrokeEndKind::None)
              || s
                .tail_end
                .is_some_and(|end| end.kind != common::StrokeEndKind::None)
          }) {
            return None;
          }
          let bounds = if p.commands.is_empty() {
            common::drawingml_geometry::point_bounds(
              p.points
                .iter()
                .copied()
                .map(common::drawingml_geometry::kurbo_point),
            )?
          } else {
            BezPath::from_vec(common::drawingml_geometry::mapped_path_elements(
              &p.commands,
              common::drawingml_geometry::kurbo_point,
            ))
            .bounding_box()
          };
          self.path(bounds, fill, stroke.map(|s| s.width.0));
        }
        PageItem::Line(l) => self.path(
          KurboRect::from_points(
            (f64::from(l.x1_pt), f64::from(l.y1_pt)),
            (f64::from(l.x2_pt), f64::from(l.y2_pt)),
          ),
          false,
          Some(l.width_pt),
        ),
        PageItem::Image(img) if img.layout_only => {}
        _ => return None,
      }
    }
    Some(())
  }

  fn extent(&self, width: f32, height: f32) -> super::super::DrawingEffectExtent {
    let mut physical = self.geometry;
    if let Some(ink) = self.ink {
      include(&mut physical, ink);
    }
    let Some(physical) = physical else {
      return Default::default();
    };
    // The native text/background controls separate the recorded run cell
    // from the pixels that can actually contribute, including underlying
    // shapes on the other side of the diagram. The fringe has two samples.
    let mut bounds = physical;
    if let Some(record) = self.text {
      bounds = physical.union(record).intersect(physical.inflate(2.0, 2.0));
    }
    recording_effect_extent(bounds, width, height)
  }
}

fn picture_extent(
  items: &[PageItem],
  metrics: &mut TextMetrics,
  width: f32,
  height: f32,
) -> Option<super::super::DrawingEffectExtent> {
  use common::drawingml_shape_raster as raster;
  let (left, top, right, bottom) = page_items_bounds(items, metrics)?;
  let scale = RECORDING_DPI / 72.0;
  // Record the painted alpha, including transparent blips and transformed
  // shadows. The wrap scan needs two additional samples beyond the ink.
  let frame = (Affine::scale(f64::from(scale)).transform_rect_bbox(KurboRect::new(
    left.into(),
    top.into(),
    right.into(),
    bottom.into(),
  )))
  .expand()
  .inflate(2.0, 2.0)
  .union(KurboRect::new(0.0, 0.0, pixel(width), pixel(height)));
  if !frame.is_finite() || frame.x0.abs().max(frame.y0.abs()) > f64::from(i32::MAX / 2) {
    return None;
  }
  let (w, h) = (frame.width() as u32, frame.height() as u32);
  if !raster::fixed_output_effect_raster_size_fits(w, h) {
    return None;
  }
  let paint: Vec<_> = items.iter().cloned().map(into_common_page_item).collect();
  let rgba = raster::rasterize_vector_items_at_mapping(
    &paint,
    raster::PageToRasterMapping {
      width_px: w,
      height_px: h,
      scale_x: scale,
      scale_y: scale,
      translate_x: -frame.x0 as f32,
      translate_y: -frame.y0 as f32,
      text_hinting: None,
    },
    raster::RasterPrimitiveAntialiasing::PerPrimitive,
  )?;
  let alpha = image::GrayImage::from_fn(w, h, |x, y| image::Luma([rgba.get_pixel(x, y)[3]]));
  let bounds = contour::bounds(&alpha, (frame.x0 as i32, frame.y0 as i32))?;
  Some(recording_effect_extent(bounds, width, height))
}

pub(super) struct ResolvedDiagram {
  pub(super) shape: InlineShape,
  pub(super) items: Option<Vec<PageItem>>,
}

pub(super) fn resolve(
  shape: &InlineShape,
  paragraph: &super::super::Paragraph,
  flow: FlowContext,
  metrics: &mut TextMetrics,
) -> Option<ResolvedDiagram> {
  if !shape.measure_diagram_text_extent {
    return None;
  }
  let children = shape.canvas_children.as_ref()?;
  let layout = |metrics: &mut TextMetrics, dpi| {
    layout_wordprocessing_canvas_children(
      children,
      paragraph,
      FlowContext {
        fixed_output_raster_dpi: dpi,
        ..flow
      },
      metrics,
      (0.0, 0.0),
      shape.width_pt,
      None,
    )
  };
  let group_camera = shape.diagram_projection.is_some();
  let has_projected_picture = children.iter().any(
    |item| matches!(item, InlineItem::Shape(s) if s.fill_image.is_some() && s.static3d.is_some()),
  );
  let mut camera_window = None;
  let (extent, items) = if group_camera || has_projected_picture {
    // Word records the wrap polygon before page placement. Projected blips
    // and label meshes contribute their alpha at the recorder's resolution.
    let mut recording = layout(metrics, RECORDING_DPI);
    if group_camera {
      materialize_wordprocessing_text_effects_in_items(&mut recording, metrics, RECORDING_DPI);
      camera_window = diagram_scene::recorded_window(&recording);
    }
    let extent = picture_extent(&recording, metrics, shape.width_pt, shape.height_pt)?;
    // The device grid for each projected picture, or for the combined
    // scene, starts at the final page position including these outsets.
    (extent, None)
  } else if children
    .iter()
    .any(|item| matches!(item, InlineItem::Shape(s) if s.static3d.is_some()))
  {
    // Only the wrap contour belongs to the local recorder. Each beveled
    // member encloses its camera on the page's printer grid, then allocates
    // whole bitmap samples. Translating a cached raster loses both phases.
    let casters = projected::casters(children)?;
    let recording = layout(metrics, RECORDING_DPI);
    let extent = projected::extent(
      casters,
      &recording,
      metrics,
      shape.width_pt,
      shape.height_pt,
    )?;
    (extent, None)
  } else {
    let items = layout(metrics, flow.fixed_output_raster_dpi);
    let mut recording = Recording::default();
    recording.items(&items, metrics)?;
    let extent = recording.extent(shape.width_pt, shape.height_pt);
    (extent, Some(items))
  };
  let mut shape = shape.clone();
  if let Some(scene) = shape.diagram_projection.as_mut() {
    scene.camera_window = camera_window;
  }
  super::super::apply_drawing_effect_extent_to_shape(&mut shape, extent);
  Some(ResolvedDiagram { shape, items })
}
