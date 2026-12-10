use std::sync::Arc;

use kurbo::{Affine, Shape};

use super::{
  ImageCrop, ImageFillPlacement, ImageResource, PageItem, PowerPointImport, SlidePersist, TextBody,
  TextFrame, TextLoweringRuntime, TextMetrics, a, bitmap_tile, blip_fill_image_items_from_resource,
  common, common_image_item, common_rect, common_text_run, effective_text_3d, frame_transform,
  image_data_with_blip_effects, positive_tile_scale, powerpoint_natural_tile_size,
  resolved_bitmap_texture, warped_text_ink_bounds,
};

type PictureTextBrush = (
  common::Fill<'static>,
  Option<Arc<Vec<common::ImageItem<'static>>>>,
);

pub(super) fn bind(
  items: &mut [PageItem],
  import: &PowerPointImport,
  runtime: TextLoweringRuntime<'_>,
  target_frame: TextFrame,
  rotation_deg: f32,
  text_body: &TextBody,
  text_metrics: &mut TextMetrics,
) {
  let Some(slide) = runtime.slide else { return };
  let resources = runtime.image_resources.unwrap_or(&slide.image_resources);
  if !items.iter().any(|item| {
    matches!(item, PageItem::Text(text) if text.style.powerpoint_text_picture_fill.is_some())
  }) {
    return;
  }
  let warp_bounds = warped_text_ink_bounds(items, text_metrics);
  let no_shape =
    text_body.display_properties.preset_text_warp == Some(a::TextShapeValues::TextNoShape);
  let body_3d = text_body
    .body_properties
    .as_deref()
    .is_some_and(effective_text_3d);
  let transform = frame_transform(target_frame, rotation_deg, false, false);
  let mut previous = None;
  for item in items {
    let PageItem::Text(text) = item else { continue };
    let Some(source) = text.style.powerpoint_text_picture_fill.take() else {
      continue;
    };
    let Some(resource) = source
      .blip
      .as_ref()
      .and_then(|blip| resources.get(blip.embed.as_deref()?))
    else {
      continue;
    };
    // The explicit No Shape transform suppresses picture text in fixed output.
    if no_shape {
      text.style.opacity = 0.0;
      continue;
    }
    // A warped body shares one brush rectangle. Ordinary text starts each
    // brush at the ink of the run that owns it.
    let Some(ink) = warp_bounds.or_else(|| {
      let commands = common::drawingml_shape_raster::text_geometry_commands(
        &common_text_run(text.clone()),
        text_metrics,
      )?;
      (!commands.is_empty()).then(|| {
        common::text_warp_projection::common_commands_to_bez_path(&commands).bounding_box()
      })
    }) else {
      continue;
    };
    let bounds = common_rect(
      ink.x0 as f32,
      ink.y0 as f32,
      ink.width() as f32,
      ink.height() as f32,
    );
    if previous
      .as_ref()
      .is_none_or(|(prior, prior_bounds, _)| *prior != source || *prior_bounds != bounds)
    {
      let brush = resolve_brush(import, slide, resource, &source, bounds, transform);
      previous = Some((source, bounds, brush));
    }
    if let Some((_, _, Some((fill, images)))) = &previous {
      text.style.set_searchable_glyph_fill(fill.clone());
      if let Some(options) = &mut text.style.pdf_glyph_outline_options {
        let options = Arc::make_mut(options);
        options.image_fill = images.clone();
        if !body_3d && text.style.drawingml_text_static3d.is_none() {
          options.semantic_text_overlay = true;
        }
      }
    }
  }
}

fn resolve_brush(
  import: &PowerPointImport,
  slide: &SlidePersist,
  resource: &ImageResource,
  source: &a::BlipFill,
  bounds: common::Rect,
  transform: Affine,
) -> Option<PictureTextBrush> {
  let blip = source.blip.as_ref()?;
  if let Some(tile) = bitmap_tile(source, &a::Tile::default()) {
    if !positive_tile_scale(tile) {
      return None;
    }
    let natural = powerpoint_natural_tile_size(&resource.data)?;
    let image =
      image_data_with_blip_effects(import, slide, resource, &blip.blip_choice, None, None, None);
    // PowerPoint's glyph brush uses the entire tile sample and a single
    // repeating cell, even when a tile rectangle or flip flag is authored.
    let mut texture = resolved_bitmap_texture(
      image,
      tile,
      natural,
      bounds,
      ImageCrop::default(),
      blip.compression_state,
    )?;
    texture.transform = crate::xlsx::common_transform_from_affine(transform);
    return Some((common::Fill::Texture(Box::new(texture)), None));
  }
  let images = blip_fill_image_items_from_resource(
    import,
    slide,
    source,
    blip,
    resource,
    None,
    ImageFillPlacement {
      frame: TextFrame {
        x_pt: bounds.origin.x.0,
        y_pt: bounds.origin.y.0,
        width_pt: bounds.size.width.0,
        height_pt: bounds.size.height.0,
      },
      rotation_deg: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      crop_bitmap: false,
      clip_path: Vec::new(),
      alt_text: None,
      hyperlink_url: None,
    },
  );
  Some((
    common::Fill::None,
    Some(Arc::new(
      images.into_iter().map(common_image_item).collect(),
    )),
  ))
}
