//! Realize a regenerated diagram's shared DrawingML scene on a single bitmap.

use super::*;
use common::drawingml_shape_raster::{
  PageToRasterMapping, RasterPrimitiveAntialiasing, fixed_output_effect_raster_size_fits,
  rasterize_vector_items_at_mapping,
};

pub(super) fn target(
  window: common::Rect,
  pixels_per_point: f32,
) -> Option<WordprocessingPicture3dTarget> {
  let (x, y) = (window.origin.x.0, window.origin.y.0);
  wordprocessing_3d_camera_target(
    [x, y, x + window.size.width.0, y + window.size.height.0],
    pixels_per_point,
  )
}

/// Map an integer tile of the device raster back to the group's model window.
/// The compositor can then replay the tile without a second edge filter.
pub(super) fn model_bounds(
  target: WordprocessingPicture3dTarget,
  tile: common::Rect,
) -> common::Rect {
  let window = target.camera_window;
  let sample = target.sample_bounds;
  let sx = window.size.width.0 / sample.size.width.0;
  let sy = window.size.height.0 / sample.size.height.0;
  common_rect(
    window.origin.x.0 + (tile.origin.x.0 - sample.origin.x.0) * sx,
    window.origin.y.0 + (tile.origin.y.0 - sample.origin.y.0) * sy,
    tile.size.width.0 * sx,
    tile.size.height.0 * sy,
  )
}

/// Enclose a projected label on whole samples of the same device as its panel.
pub(super) fn label_grid(
  target: WordprocessingPicture3dTarget,
  source: common::Rect,
  geometry: &common::drawingml_3d::Static3dTextGeometryPaths,
) -> Option<(common::Rect, common::drawingml_3d::Static3dTextFinalGrid)> {
  let window = target.camera_window;
  let axis = |origin: f32, size: f32, start: f32, extent: f32, pixels: u32| {
    let step = extent / pixels as f32;
    let near = ((origin - start) / step).floor().clamp(0.0, pixels as f32);
    let far = ((origin + size - start) / step)
      .ceil()
      .clamp(near, pixels as f32);
    (
      start + near * step,
      (far - near) * step,
      (far - near) as u32,
    )
  };
  let (x, width, nx) = axis(
    source.origin.x.0,
    source.size.width.0,
    window.origin.x.0,
    window.size.width.0,
    target.width_px,
  );
  let (y, height, ny) = axis(
    source.origin.y.0,
    source.size.height.0,
    window.origin.y.0,
    window.size.height.0,
    target.height_px,
  );
  if !fixed_output_effect_raster_size_fits(nx, ny) {
    return None;
  }
  let tile = common_rect(x, y, width, height);
  Some((tile, geometry.physical_final_grid(tile, (nx, ny))?))
}

pub(super) fn recorded_window(items: &[PageItem]) -> Option<common::Rect> {
  visit_layers(items, &mut |_| {})
}

pub(super) fn composite(
  items: &[PageItem],
  metrics: &mut TextMetrics,
  dpi: f32,
  recorded: Option<common::Rect>,
) -> Option<ImageItem> {
  let mut source = items.to_vec();
  materialize_wordprocessing_text_effect_source_plane_with_native(
    &mut source,
    metrics,
    dpi,
    WordprocessingStatic3dSourcePlane::LocalEffectColor,
    None,
    None,
    recorded.and_then(|window| target(window, dpi / units::POINTS_PER_INCH)),
  );
  let mut display = Vec::new();
  let window = visit_layers(&source, &mut |image| {
    display.push(common::DisplayItem::Image(into_common_image_item(
      image.clone(),
    )));
  })?;
  let pixels_per_point = dpi / units::POINTS_PER_INCH;
  let window = recorded.map_or(window, |recorded| union_common_rect(window, recorded));
  let target = target(window, pixels_per_point)?;
  let (width_px, height_px) = (target.width_px, target.height_px);
  if !fixed_output_effect_raster_size_fits(width_px, height_px) {
    return None;
  }
  let mut bounds = target.display_bounds;
  let half_sample = 0.5 / pixels_per_point;
  bounds.size.width.0 = (bounds.size.width.0 - half_sample).max(0.0);
  bounds.size.height.0 = (bounds.size.height.0 - half_sample).max(0.0);
  if bounds.size.width.0 <= 0.0 || bounds.size.height.0 <= 0.0 {
    return None;
  }
  let sampling_window = if recorded.is_some() { window } else { bounds };
  let scale_x = width_px as f32 / sampling_window.size.width.0;
  let scale_y = height_px as f32 / sampling_window.size.height.0;
  let image = rasterize_vector_items_at_mapping(
    &display,
    PageToRasterMapping {
      width_px,
      height_px,
      scale_x,
      scale_y,
      translate_x: -sampling_window.origin.x.0 * scale_x,
      translate_y: -sampling_window.origin.y.0 * scale_y,
      text_hinting: None,
    },
    RasterPrimitiveAntialiasing::PerPrimitive,
  )?;
  let data = encode_wordprocessing_effect_bitmap_png(&image)?;
  Some(ImageItem::paint_bitmap(
    bounds,
    data.into(),
    WORD_STATIC_3D_BITMAP_CONTENT_TYPE,
  ))
}

fn visit_layers(items: &[PageItem], visit: &mut impl FnMut(&ImageItem)) -> Option<common::Rect> {
  let mut bounds = None;
  visit_items(items, visit, &mut bounds)?;
  bounds
}

fn visit_items(
  items: &[PageItem],
  visit: &mut impl FnMut(&ImageItem),
  window: &mut Option<common::Rect>,
) -> Option<()> {
  for item in items {
    match item {
      PageItem::Group(children)
      | PageItem::InlineObjectGroup(children)
      | PageItem::IndependentTextFrame(children)
      | PageItem::FloatingDrawing {
        items: children, ..
      } => visit_items(children, visit, window)?,
      PageItem::Image(image) if image.layout_only => {}
      PageItem::Image(image)
        if image.hyperlink_url.is_none()
          && image.pending_picture_3d.is_none()
          && image.content_type.as_deref() == Some(WORD_STATIC_3D_BITMAP_CONTENT_TYPE) =>
      {
        let bounds = common_rect(image.x_pt, image.y_pt, image.width_pt, image.height_pt);
        let model = image.logical_effect_bounds.map_or(bounds, |logical| {
          let (l, t, r, b) = logical.in_rect(bounds);
          common_rect(l, t, r - l, b - t)
        });
        *window = Some(window.map_or(model, |previous| union_common_rect(previous, model)));
        visit(image);
      }
      _ => return None,
    }
  }
  Some(())
}
