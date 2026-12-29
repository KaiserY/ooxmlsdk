use emfsdk_render::{MetafileBitmapLayer, MetafileBitmapPicture, MetafileVectorDraw, device_font};
use ooxmlsdk_layout::render::emf_wmf::MetafileTextRun;

use super::{super::metafile::EmfForm, ImageItem};

// The vector driver applies lfOrientation inside each cell, then PowerPoint
// turns the clipped surface by lfEscapement. The searchable run has its
// own outline face and does not paint the strokes.
pub(super) fn turned_strokes(
  run: &MetafileTextRun,
  image: &ImageItem<'_>,
  form: EmfForm,
  size_pt: f32,
  clip: Option<[f32; 4]>,
) -> Option<MetafileVectorDraw> {
  if (run.rotation_degrees + 90.0).abs() > 0.01 {
    return None;
  }
  let face = device_font::system_face(run.font_family.as_deref()?)?;
  let (w, h) = (image.width_pt, image.height_pt);
  let [dx, dy] = form.printer_dot();
  let advances = run
    .advances
    .as_ref()?
    .iter()
    .map(|a| a * w / dx)
    .collect::<Vec<_>>();
  let (data, source_size) = face.upward_glyphs(&run.text, &advances, size_pt / dx, run.color)?;
  let width = source_size[0] as f32 * dx / w;
  let height = source_size[1] as f32 * dy / h;
  let top = face.ink_ascent() * size_pt;
  Some(MetafileVectorDraw::bitmap(
    MetafileBitmapPicture {
      bitmap: MetafileBitmapLayer {
        data,
        content_type: "image/png",
        x: run.x - top / w,
        y: run.y - height,
        width,
        height,
        flip_horizontal: false,
        flip_vertical: false,
      },
      source_size,
      half_pixel_offset: false,
      samples: emfsdk_render::MetafileBitmapSamples::Encoded,
    },
    clip,
  ))
}

pub(super) fn recorded_mask(
  run: &emfsdk_render::MetafileTextRun,
  placement: &emfsdk_render::MetafileTextPlacement,
  form: &super::super::metafile::EmfDrawingForm,
  remaining: &mut usize,
) -> Option<ImageItem<'static>> {
  let [width, form_height_pt] = form.frame.size_pt();
  let clip = placement
    .clip
    .map(|[l, t, r, b]| {
      let [x0, y0] = form.frame.point_pt([l, t]);
      let [x1, y1] = form.frame.point_pt([r, b]);
      [x0, form_height_pt - y1, x1 - x0, y1 - y0]
    })
    .filter(|[x, y, w, h]| *x > 0. || *y > 0. || x + w < width || y + h < form_height_pt);
  if clip.is_some_and(|[_, _, w, h]| w <= 0. || h <= 0.) {
    return None;
  }
  let mask = device_font::recorded_mask(&form.frame, run, placement.source, *remaining)?;
  *remaining -= mask.alpha.len();
  let [x, y] = mask.origin_pt;
  let [w, h] = mask.size_pt;
  let bounds = if mask.upward {
    [x, y - w, h, w]
  } else {
    [x, y, w, h]
  };
  let bitmap = super::super::image::PreparedRasterImage::font_bitmap(
    mask.size[0],
    mask.size[1],
    run.color,
    mask.alpha,
  );
  Some(ImageItem::from_font_bitmap(
    super::FontBitmap::Emf {
      bitmap,
      form_height_pt,
      upward: mask.upward,
      clip,
    },
    bounds,
  ))
}
