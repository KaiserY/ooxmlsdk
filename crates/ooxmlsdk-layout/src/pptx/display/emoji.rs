//! PowerPoint fixed output paints pictographic emoji as individual bitmaps.

pub(super) mod grayscale;

use super::{
  GraphemeClusterSegmenter, PageItem, PptxFixedOutputProfile, TextItem, TextMetrics, common,
  common_rect, common_text_run, powerpoint_padded_character_cell, powerpoint_sampled_image_bounds,
  powerpoint_text_effect_image, powerpoint_text_effect_run_advance,
  powerpoint_text_effect_source_bounds, pptx_text_baseline_offset, shape_paint_bounds,
  shared_symbol, units,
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

pub(super) fn is_bitmap_emoji(character: char) -> bool {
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
    && let common::Fill::Solid(color) = path.fill
  {
    // The printer surface includes both endpoints of the character cell.
    // Its PDF rectangle ends at the centre of the final printer pixel.
    let cell = bitmap_source_cell(text, metrics);
    let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
    let dots = |v: f32| (v / dot).floor();
    let left = dots(cell.left_pt);
    let top = dots(cell.top_pt);
    let width_px = (dots(cell.right_pt) - left + 1.0) as u32;
    let height_px = (dots(cell.bottom_pt) - top + 1.0) as u32;
    let bounds = common_rect(
      left * dot,
      top * dot,
      (width_px as f32 - 0.5) * dot,
      (height_px as f32 - 0.5) * dot,
    );
    if bounds.origin.x.0 <= ink.origin.x.0
      && bounds.origin.y.0 <= ink.origin.y.0
      && bounds.origin.x.0 + bounds.size.width.0 >= ink.origin.x.0 + ink.size.width.0
      && bounds.origin.y.0 + bounds.size.height.0 >= ink.origin.y.0 + ink.size.height.0
      && raster::fixed_output_effect_raster_size_fits(width_px, height_px)
    {
      let baseline = text.y_pt + pptx_text_baseline_offset(text, metrics);
      // Over the bitmap glyph limit Direct2D draws the unhinted
      // outline directly. Snap only the baseline, retaining horizontal phase.
      let scale = f64::from(dot).recip();
      let transform = kurbo::Affine::new([
        scale,
        0.,
        0.,
        scale,
        -f64::from(left),
        f64::from(-top + (baseline / dot).round() - baseline / dot),
      ]);
      let outline =
        transform * common::text_warp_projection::common_commands_to_bez_path(&path.commands);
      let coverage = ooxmlsdk_render::coverage::grayscale_glyph_mask(
        &outline,
        width_px,
        height_px,
        ooxmlsdk_render::coverage::GlyphCoverage::Printer,
      )?;
      let printer = image::RgbaImage::from_fn(width_px, height_px, |x, y| {
        let alpha = (u16::from(coverage[(x, y)][0]) * u16::from(color.a) + 127) / 255;
        image::Rgba([color.r, color.g, color.b, alpha as u8])
      });
      let output = |pixels: u32| {
        (pixels as f32 * (profile.raster_dpi / units::OFFICE_FIXED_OUTPUT_DPI).min(1.0))
          .floor()
          .max(1.0) as u32
      };
      let size = (output(width_px), output(height_px));
      let mut bitmap = raster::resize_printer_bitmap(printer, size);
      if width_px.max(height_px) >= ooxmlsdk_render::gdiplus_resample::GDIPLUS_BITMAP_AREA_THRESHOLD
      {
        // Match the Q15 reciprocal used when GDI+ exposes a PARGB
        // printer surface as straight RGB. The bilinear path already does so.
        for pixel in bitmap.pixels_mut() {
          let [r, g, b, a] = pixel.0;
          let associated = [r, g, b].map(|v| ((u16::from(v) * u16::from(a) + 127) / 255) as u8);
          let [r, g, b] = ooxmlsdk_render::gdiplus_resample::gdiplus_unassociate_rgb(associated, a);
          *pixel = image::Rgba([r, g, b, a]);
        }
      }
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
