use emfsdk::render::{MetafileBitmapLayer, MetafileBitmapPicture, MetafileVectorDraw, stroke_font};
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
  let face = stroke_font::system_face(run.font_family.as_deref()?)?;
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
  Some(MetafileVectorDraw::Bitmap {
    picture: MetafileBitmapPicture {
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
    },
    clip,
  })
}
