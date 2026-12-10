use super::{CellRect, XlsxDrawingOutputProfile, monochrome, rect_intersects_clip};
use crate::common;
use crate::model::{ImageCrop, ImageItem, PageItem, RectItem, RgbColor};
use crate::units::quantize_points_to_office_print_grid;
use crate::xlsx::drawing::{DrawingObjectModel, DrawingResourceCatalog};
use crate::xlsx::office_web_extension_assets::content_add_in_placeholder_png;

pub(super) fn push_page_items(
  items: &mut Vec<PageItem>,
  drawing: &DrawingResourceCatalog,
  object: &DrawingObjectModel,
  rect: CellRect,
  profile: XlsxDrawingOutputProfile,
) {
  let snap = quantize_points_to_office_print_grid;
  let x_pt = snap(rect.x_pt);
  let y_pt = snap(rect.y_pt);
  let canvas = CellRect {
    x_pt,
    y_pt,
    width_pt: snap(rect.x_pt + rect.width_pt) - x_pt,
    height_pt: snap(rect.y_pt + rect.height_pt) - y_pt,
  };
  if canvas.width_pt <= 0.0 || canvas.height_pt <= 0.0 {
    return;
  }
  items.push(PageItem::Rect(RectItem {
    x_pt,
    y_pt,
    width_pt: canvas.width_pt,
    height_pt: canvas.height_pt,
    fill_color: Some(RgbColor {
      r: 255,
      g: 255,
      b: 255,
    }),
    fill_opacity: 1.0,
    stroke: None,
    stroke_opacity: 1.0,
  }));

  let snapshot = object
    .relationship_id
    .as_deref()
    .and_then(|id| drawing.web_extension_snapshots.get(id));
  let (bounds, data, content_type) = if let Some(snapshot) = snapshot {
    (canvas, snapshot.data.clone(), snapshot.content_type.clone())
  } else {
    // Excel centers its stock icon on the projected anchor before the
    // printer converts the canvas edges and the image origin to device dots.
    let size = snap(11.52 * profile.zoom_scale);
    let bounds = CellRect {
      x_pt: snap(rect.x_pt + (rect.width_pt - size) / 2.0),
      y_pt: snap(rect.y_pt + (rect.height_pt - size) / 2.0),
      width_pt: size,
      height_pt: size,
    };
    (
      bounds,
      content_add_in_placeholder_png(profile.raster_dpi == 96),
      Some(common::OFFICE_BLACK_MATTED_PNG_CONTENT_TYPE.to_owned()),
    )
  };
  let clip = CellRect {
    x_pt: profile.clip.origin.x.0,
    y_pt: profile.clip.origin.y.0,
    width_pt: profile.clip.size.width.0,
    height_pt: profile.clip.size.height.0,
  };
  if !rect_intersects_clip(
    bounds.x_pt,
    bounds.y_pt,
    bounds.x_pt + bounds.width_pt,
    bounds.y_pt + bounds.height_pt,
    clip,
  ) {
    return;
  }
  let image = ImageItem {
    x_pt: bounds.x_pt,
    y_pt: bounds.y_pt,
    width_pt: bounds.width_pt,
    height_pt: bounds.height_pt,
    crop: ImageCrop::default(),
    clip_path: Vec::new(),
    rotation_deg: 0.0,
    flip_horizontal: false,
    flip_vertical: false,
    data,
    content_type,
    blip_compression_state: common::BlipCompressionState::NotApplicable,
    metafile_monochrome_dib_palette_override: None,
    metafile_background_color: None,
    metafile_external_header: None,
    metafile_fixed_output_profile: common::MetafileFixedOutputProfile::Default,
    metafile_semantic_text_includes_raster_backdrop: false,
    alt_text: object.description.clone().or_else(|| object.name.clone()),
    hyperlink_url: None,
    floating: false,
    behind_text: false,
  };
  // The fixed-output device composites both occurrences, including the
  // partially covered samples around the stock icon.
  let start = items.len();
  items.push(PageItem::Image(image.clone()));
  items.push(PageItem::Image(image));
  if profile.black_and_white {
    monochrome::paint_drawing(&mut items[start..], monochrome::Drawing::Picture);
  }
}
