use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder};

use super::{self as common, Fill, PathCommand, PathItem, Pt, Rect, Stroke};
use crate::model::{
  ImageCrop, ImageItem, PageItem, PdfTextSegmentation, RgbColor, TextItem, TextStyle, common_rect,
  common_rgb,
};
use crate::text_metrics::TextMetrics;

const BORDER_WIDTH_PT: f32 = 0.14;
const BORDER_INSET_PT: f32 = 0.06;
const ICON_OFFSET_PT: f32 = 0.84;
const ICON_WIDTH_PT: f32 = 1.68;
const ICON_HEIGHT_PT: f32 = 1.92;

pub(crate) struct MissingPicture<'a> {
  pub(crate) frame: Rect,
  pub(crate) rotation_deg: f32,
  pub(crate) flip_horizontal: bool,
  pub(crate) flip_vertical: bool,
  pub(crate) screen: bool,
  pub(crate) message: &'a str,
  pub(crate) font_family: &'a str,
  pub(crate) alt_text: Option<String>,
  pub(crate) hyperlink_url: Option<String>,
}

impl MissingPicture<'_> {
  pub(crate) fn paint(
    self,
    items: &mut Vec<PageItem>,
    geometry: impl Fn(Rect) -> (Rect, Vec<PathCommand>),
  ) {
    let frame = self.frame;
    let (x, y, width, height) = (
      frame.origin.x.0,
      frame.origin.y.0,
      frame.size.width.0,
      frame.size.height.0,
    );
    let (bounds, commands) = geometry(frame);
    items.push(PageItem::Path(PathItem {
      bounds,
      points: Vec::new(),
      commands,
      closed: true,
      fill: Fill::Solid(common_rgb(
        RgbColor {
          r: 255,
          g: 255,
          b: 255,
        },
        1.0,
      )),
      stroke: None,
    }));
    let inset = BORDER_INSET_PT.min(width / 2.0).min(height / 2.0);
    let border_width = (width - 2.0 * inset).max(0.0);
    let border_height = (height - 2.0 * inset).max(0.0);
    if border_width > 0.0 && border_height > 0.0 {
      let (bounds, commands) = geometry(common_rect(
        x + inset,
        y + inset,
        border_width,
        border_height,
      ));
      items.push(PageItem::Path(PathItem {
        bounds,
        points: Vec::new(),
        commands,
        closed: true,
        fill: Fill::None,
        stroke: Some(Stroke {
          width: Pt(BORDER_WIDTH_PT),
          color: common_rgb(RgbColor { r: 0, g: 0, b: 0 }, 1.0),
          ..Default::default()
        }),
      }));
    }

    let mut icon_center_x = x + ICON_OFFSET_PT + ICON_WIDTH_PT / 2.0;
    let mut icon_center_y = y + ICON_OFFSET_PT + ICON_HEIGHT_PT / 2.0;
    let frame_center_x = x + width / 2.0;
    let frame_center_y = y + height / 2.0;
    if self.flip_horizontal {
      icon_center_x = 2.0 * frame_center_x - icon_center_x;
    }
    if self.flip_vertical {
      icon_center_y = 2.0 * frame_center_y - icon_center_y;
    }
    let angle = self.rotation_deg.to_radians();
    let cos = angle.cos();
    let sin = angle.sin();
    let relative_x = icon_center_x - frame_center_x;
    let relative_y = icon_center_y - frame_center_y;
    icon_center_x = frame_center_x + relative_x * cos - relative_y * sin;
    icon_center_y = frame_center_y + relative_x * sin + relative_y * cos;

    items.push(PageItem::Image(ImageItem {
      x_pt: icon_center_x - ICON_WIDTH_PT / 2.0,
      y_pt: icon_center_y - ICON_HEIGHT_PT / 2.0,
      width_pt: ICON_WIDTH_PT,
      height_pt: ICON_HEIGHT_PT,
      crop: ImageCrop::default(),
      clip_path: Vec::new(),
      rotation_deg: self.rotation_deg,
      flip_horizontal: self.flip_horizontal,
      flip_vertical: self.flip_vertical,
      data: missing_picture_icon_png(self.screen),
      content_type: Some("image/png".to_string()),
      blip_compression_state: common::BlipCompressionState::NotApplicable,
      metafile_monochrome_dib_palette_override: None,
      metafile_background_color: None,
      metafile_external_header: None,
      metafile_fixed_output_profile: common::MetafileFixedOutputProfile::Default,
      metafile_semantic_text_includes_raster_backdrop: false,
      alt_text: self.alt_text,
      hyperlink_url: self.hyperlink_url,
      floating: false,
      behind_text: false,
    }));

    let family: Arc<str> = Arc::from(self.font_family);
    let style = TextStyle {
      font_family: Some(Arc::clone(&family)),
      east_asia_font_family: Some(family),
      font_size_pt: 1.32,
      line_vertical_alignment: common::LineVerticalAlignment::Top,
      use_windows_font_metrics: true,
      wordprocessingml_font_slots: true,
      pdf_glyph_outlines: true,
      rotation_deg: self.rotation_deg,
      color: RgbColor { r: 0, g: 0, b: 0 },
      opacity: 1.0,
      outline_opacity: 1.0,
      ..TextStyle::default()
    };
    let max_width_pt = (width - 5.0).max(0.0);
    if max_width_pt <= f32::EPSILON {
      return;
    }
    let mut metrics = TextMetrics::new();
    let mut lines = Vec::new();
    let mut line = String::new();
    for character in self.message.chars() {
      line.push(character);
      if line.chars().count() > 1 && metrics.measure_text(&line, &style) > max_width_pt {
        line.pop();
        lines.push(std::mem::take(&mut line));
        line.push(character);
      }
    }
    if !line.is_empty() {
      lines.push(line);
    }
    let rotation_center_pt =
      (self.rotation_deg.abs() > f32::EPSILON).then_some((frame_center_x, frame_center_y));
    for (line_index, text) in lines.into_iter().enumerate() {
      items.push(PageItem::Text(TextItem {
        x_pt: x + 3.5,
        y_pt: y + 0.84 + line_index as f32 * 1.2,
        line_height_pt: 1.2,
        drawingml_text_effect_anchor: None,
        paint_clip: Some(frame),
        page_culling_bounds: None,
        discard_if_horizontally_clipped: false,
        text,
        style: Box::new(style.clone()),
        rotation_center_pt,
        hyperlink_url: None,
        form_widget_id: None,
        paragraph_bidi: false,
        preserve_text_portion: false,
        pdf_text_segmentation: PdfTextSegmentation::Line,
        source_path: Vec::new(),
      }));
    }
  }
}

fn missing_picture_icon_png(screen: bool) -> Bytes {
  static PRINT: OnceLock<Bytes> = OnceLock::new();
  static SCREEN: OnceLock<Bytes> = OnceLock::new();
  let cache = if screen { &SCREEN } else { &PRINT };
  cache
    .get_or_init(|| {
      let (width, height, pixels) = common::office_missing_picture_icon_samples(screen);
      let mut png = Vec::new();
      PngEncoder::new(&mut png)
        .write_image(pixels, width, height, ColorType::Rgb8.into())
        .expect("encoding the fixed missing-picture icon cannot fail");
      Bytes::from(png)
    })
    .clone()
}

#[cfg(test)]
mod tests {
  use super::*;
  use image::GenericImageView;

  #[test]
  fn missing_picture_icon_matches_office_fixed_output_pixels() {
    let image = image::load_from_memory(&missing_picture_icon_png(false)).unwrap();
    assert_eq!(image.dimensions(), (4, 5));
    let rgb = image.to_rgb8();
    assert_eq!(rgb.get_pixel(0, 0).0, [128, 128, 128]);
    assert_eq!(rgb.get_pixel(2, 2).0, [255, 0, 0]);
    assert_eq!(rgb.get_pixel(1, 3).0, [255, 204, 204]);
    assert_eq!(rgb.get_pixel(3, 4).0, [255, 255, 255]);
  }
}
