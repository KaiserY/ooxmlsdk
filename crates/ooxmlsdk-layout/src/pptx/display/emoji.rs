//! PowerPoint fixed output paints pictographic emoji as individual bitmaps.

use super::{
  GraphemeClusterSegmenter, PageItem, PptxFixedOutputProfile, TextItem, TextMetrics, common,
  common_rect, common_text_run, powerpoint_padded_character_cell, powerpoint_sampled_image_bounds,
  powerpoint_text_effect_image, powerpoint_text_effect_run_advance,
  powerpoint_text_effect_source_bounds, powerpoint_text_shadow_sample_bounds,
  pptx_text_baseline_offset, shape_paint_bounds, shared_symbol, units,
};
use common::drawingml_image_effects::{
  EffectOutputBounds, ImageEffectContainer, ImageEffectContainerKind,
};
use common::drawingml_shape_raster as raster;
use icu_properties::{CodePointSetData, props::Emoji};
use std::ops::Range;

pub(super) fn materialize(
  items: &mut Vec<PageItem>,
  metrics: &mut TextMetrics,
  profile: PptxFixedOutputProfile,
) {
  let mut index = 0;
  while let Some(item) = items.get_mut(index) {
    match item {
      PageItem::Group { items, .. } => materialize(items, metrics, profile),
      PageItem::Text(text) if contains_bitmap_emoji(text) => {
        let replacement = split_portions(text, metrics, profile);
        let len = replacement.len();
        items.splice(index..=index, replacement);
        index += len;
        continue;
      }
      _ => {}
    }
    index += 1;
  }
}

pub(super) fn contains_bitmap_emoji(text: &TextItem) -> bool {
  !text.style.semantic_only
    && !text.style.hidden
    && !text.style.explicit_symbol_character
    // PowerPoint paints a character bullet with the marker font even
    // when its Unicode value also has the Emoji property.
    && !text.style.drawingml_character_bullet
    && text.text.chars().any(is_bitmap_emoji)
    && !text
      .style
      .font_family
      .as_deref()
      .is_some_and(shared_symbol::symbol_transport_font)
}

fn is_bitmap_emoji(character: char) -> bool {
  // This fixed-output switch uses the pictographic range of the Emoji
  // property, including default text-presentation characters. ASCII keycap
  // bases and the Latin-1 copyright and registered signs remain text.
  character >= '\u{2000}' && CodePointSetData::new::<Emoji>().contains(character)
}

struct TextPortion {
  bytes: Range<usize>,
  characters: Range<usize>,
  bitmap: bool,
}

fn split_portions(
  text: &TextItem,
  metrics: &mut TextMetrics,
  profile: PptxFixedOutputProfile,
) -> Vec<PageItem> {
  let mut portions: Vec<TextPortion> = Vec::new();
  let mut byte_start = 0;
  let mut char_start = 0;
  for byte_end in GraphemeClusterSegmenter::new()
    .segment_str(&text.text)
    .skip(1)
  {
    let cluster = &text.text[byte_start..byte_end];
    let char_end = char_start + cluster.chars().count();
    let bitmap = cluster.chars().next().is_some_and(is_bitmap_emoji);
    if !bitmap && let Some(previous) = portions.last_mut().filter(|portion| !portion.bitmap) {
      previous.bytes.end = byte_end;
      previous.characters.end = char_end;
    } else {
      portions.push(TextPortion {
        bytes: byte_start..byte_end,
        characters: char_start..char_end,
        bitmap,
      });
    }
    byte_start = byte_end;
    char_start = char_end;
  }
  if text
    .style
    .resolved_bidi_level
    .is_some_and(|level| level % 2 != 0)
  {
    portions.reverse();
  }
  let advances = text
    .style
    .semantic_character_advances_pt
    .as_deref()
    .filter(|advances| advances.len() == char_start);
  let mut prototype = text.clone();
  prototype.text.clear();
  if prototype.style.rotation_deg != 0.0 {
    prototype
      .rotation_center_pt
      .get_or_insert((text.x_pt, text.y_pt));
  }
  let mut x_pt = text.x_pt;
  portions
    .into_iter()
    .map(|portion| {
      let fragment = &text.text[portion.bytes];
      let cells = advances.map(|advances| &advances[portion.characters]);
      let mut item = prototype.clone();
      item.x_pt = x_pt;
      item.text.push_str(fragment);
      item.style.semantic_character_advances_pt = cells.map(Into::into);
      x_pt += cells.map_or_else(
        || metrics.measure_text(fragment, &item.style),
        |cells| cells.iter().sum(),
      );
      if portion.bitmap
        && let Some(image) = rasterize(&item, metrics, profile)
      {
        return PageItem::Image(image);
      }
      PageItem::Text(item)
    })
    .collect()
}

fn rasterize(
  text: &TextItem,
  metrics: &mut TextMetrics,
  profile: PptxFixedOutputProfile,
) -> Option<super::ImageItem> {
  let run = common_text_run(text.clone());
  let path = raster::text_effect_path(&run, metrics)?;
  let ink = path.bounds;
  let density = profile.pixels_per_point();
  if text.style.rotation_deg == 0.0
    && path.stroke.is_none()
    && matches!(path.fill, common::Fill::Solid(_))
  {
    // Solid pictographs use the same padded character cell as native
    // character effects. Its printer phase owns the glyph's bitmap samples.
    let cell = bitmap_source_cell(text, metrics);
    let sample =
      powerpoint_text_shadow_sample_bounds(common::Rect::default(), cell, 0.0, density, None);
    // The PDF keeps the full printer extent of the cell and the bitmap takes
    // the complete device pixels in that extent.
    let width_px = (sample.size.width.0 * density).floor().max(1.0) as u32;
    let height_px = (sample.size.height.0 * density).floor().max(1.0) as u32;
    if sample.origin.x.0 <= ink.origin.x.0
      && sample.origin.y.0 <= ink.origin.y.0
      && sample.origin.x.0 + sample.size.width.0 >= ink.origin.x.0 + ink.size.width.0
      && sample.origin.y.0 + sample.size.height.0 >= ink.origin.y.0 + ink.size.height.0
      && raster::fixed_output_effect_raster_size_fits(width_px, height_px)
    {
      let half_sample = 0.5 / density;
      let scale_x = width_px as f32 / (sample.size.width.0 + half_sample);
      let scale_y = height_px as f32 / (sample.size.height.0 + half_sample);
      let mapping = raster::PageToRasterMapping {
        width_px,
        height_px,
        scale_x,
        scale_y,
        translate_x: -sample.origin.x.0 * scale_x,
        translate_y: -sample.origin.y.0 * scale_y,
        text_hinting: None,
      };
      let bitmap =
        raster::rasterize_powerpoint_effect_paint(vec![common::DisplayItem::Path(path)], mapping)?;
      let bounds =
        powerpoint_sampled_image_bounds(sample, bitmap.width(), bitmap.height(), density);
      return powerpoint_text_effect_image(&bitmap, bounds, text);
    }
  }
  let source = [common::DisplayItem::Path(path)];
  let paint = shape_paint_bounds(&source, ink);
  let left = (((ink.origin.x.0 + paint.left_pt) * density).floor() - 1.0) / density;
  let top = (((ink.origin.y.0 + paint.top_pt) * density).floor() - 1.0) / density;
  let right = (((ink.origin.x.0 + paint.right_pt) * density).ceil() + 1.0) / density;
  let bottom = (((ink.origin.y.0 + paint.bottom_pt) * density).ceil() + 1.0) / density;
  let sample = common_rect(left, top, right - left, bottom - top);
  let raster = raster::rasterize_vector_items_for_effects_at_fixed_output_pixels_per_point(
    &source,
    sample,
    &ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: Vec::new(),
    },
    density,
  )?;
  let bounds = powerpoint_sampled_image_bounds(
    sample,
    raster.image.width(),
    raster.image.height(),
    raster.pixels_per_point,
  );
  powerpoint_text_effect_image(&raster.image, bounds, text)
}

fn bitmap_source_cell(text: &TextItem, metrics: &mut TextMetrics) -> EffectOutputBounds {
  if text
    .drawingml_text_effect_anchor
    .is_some_and(|anchor| !anchor.compatible_line_spacing)
  {
    let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
    let pixels_per_em = (text.style.font_size_pt / dot).round();
    if let Some(cell) = metrics.windows_cell_extents(&*text.style, Some(pixels_per_em), true) {
      return powerpoint_padded_character_cell(
        text.x_pt,
        text.y_pt + pptx_text_baseline_offset(text, metrics),
        powerpoint_text_effect_run_advance(text, metrics),
        cell.ascent * dot,
        (cell.ascent + cell.descent) * dot,
      );
    }
  }
  powerpoint_text_effect_source_bounds(text, 0.0, 0.0, metrics, None)
}
