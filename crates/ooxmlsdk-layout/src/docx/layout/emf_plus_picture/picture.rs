use super::*;
use emfsdk::emfplus::{EmfPlusBitmapDataType, EmfPlusDrawImagePointsData, EmfPlusImageData};

/// A presentation can place a complete display-device EMF+ using three
/// destination corners. The embedded display owns its own pixel units.
pub(super) fn draw(scene: &mut Scene, d: &EmfPlusDrawImagePointsData) -> Option<()> {
  if d.apply_effect || d.src_unit_kind()? != EmfPlusUnitType::Pixel {
    return None;
  }
  let EmfPlusObjectData::Image(image) = scene.objects.get(&d.image_id)? else {
    return None;
  };
  if d.image_attributes_id != u32::MAX {
    let EmfPlusObjectData::ImageAttributes(attrs) = scene
      .objects
      .get(&u8::try_from(d.image_attributes_id).ok()?)?
    else {
      return None;
    };
    attrs.wrap_mode_kind()?;
  }
  let child = image.parse_image_data().ok()?;
  let source = d.src_rect;
  if source.width <= 0.0 || source.height <= 0.0 {
    return None;
  }
  let dest = geometry::points(&d.points);
  let [a, b, c] = dest.as_slice() else {
    return None;
  };
  let x = (*b - *a) / f64::from(source.width);
  let y = (*c - *a) / f64::from(source.height);
  let matrix = Affine::new([x.x, x.y, y.x, y.y, a.x, a.y]);
  if !matrix.is_finite() || matrix.determinant() == 0.0 {
    return None;
  }
  let child = match child {
    EmfPlusImageData::Bitmap(bitmap)
      if bitmap.bitmap_data_type_kind()? == EmfPlusBitmapDataType::Compressed =>
    {
      // A full-plane source rectangle starts at the first pixel's outer
      // edge. Keep the original samples for the Word Screen/Print policy.
      let data = bitmap.bitmap_data;
      let format = image::guess_format(&data).ok()?;
      let content_type = match format {
        image::ImageFormat::Png => "image/png",
        image::ImageFormat::Jpeg => "image/jpeg",
        _ => return None,
      };
      let (w, h) = image::ImageReader::with_format(std::io::Cursor::new(&data), format)
        .into_dimensions()
        .ok()?;
      let crop = bitmap_crop(source, w, h, scene.state.half_pixel)?;
      return push_bitmap(
        scene,
        matrix,
        source,
        data,
        content_type,
        (crop != common::ImageCrop::default()).then_some(crop),
      );
    }
    EmfPlusImageData::Metafile(child) if scene.allow_metafile => child,
    _ => return None,
  };
  if let Some(mask) = emfsdk::render::extract_word_emf_rop_mask(&child.metafile_data, source) {
    return push_bitmap(scene, matrix, source, mask, "image/png", None);
  }
  let nested = replay(&child.metafile_data, Presentation::Embedded)?;
  let origin = (
    nested.frame.x0 + f64::from(source.x),
    nested.frame.y0 + f64::from(source.y),
  );
  let source_rect = Rect::new(
    origin.0,
    origin.1,
    origin.0 + f64::from(source.width),
    origin.1 + f64::from(source.height),
  );
  // Cropped and tiled image draws need independent sampling at their edges.
  if (source_rect.x0 - nested.frame.x0).abs() > 0.5
    || (source_rect.y0 - nested.frame.y0).abs() > 0.5
    || (source_rect.x1 - nested.frame.x1).abs() > 0.5
    || (source_rect.y1 - nested.frame.y1).abs() > 0.5
  {
    return None;
  }
  let clip = Some(bounds(source_rect).into());
  let item = group(nested.items, Affine::IDENTITY, clip, 1.0);
  scene.push(
    item,
    scene.matrix() * matrix * Affine::translate((-origin.0, -origin.1)),
  );
  Some(())
}

fn push_bitmap(
  scene: &mut Scene,
  matrix: Affine,
  source: emfsdk::RectF,
  data: Vec<u8>,
  content_type: &'static str,
  crop: Option<common::ImageCrop>,
) -> Option<()> {
  let transform = scene.matrix() * matrix;
  let [sx, b, c, sy, dx, dy] = transform.as_coeffs();
  // Keep ordinary page-aligned pictures on the direct image path. For
  // a rotated or reflected parallelogram let the group carry both axes.
  let (placement, sx, sy, dx, dy) = if sx > 0. && sy > 0. && b == 0. && c == 0. {
    (Affine::IDENTITY, sx, sy, dx, dy)
  } else {
    (transform, 1., 1., 0., 0.)
  };
  let image = common::ImageItem {
    bounds: common_rect(
      dx as f32,
      dy as f32,
      (sx * f64::from(source.width)) as f32,
      (sy * f64::from(source.height)) as f32,
    ),
    crop,
    clip_path: vec![],
    rotation_degrees: 0.0,
    flip_horizontal: false,
    flip_vertical: false,
    content_type: content_type.into(),
    bytes: data.into(),
    blip_compression_state: Default::default(),
    metafile_monochrome_dib_palette_override: None,
    metafile_background_color: None,
    metafile_external_header: None,
    metafile_fixed_output_profile: Default::default(),
    relationship_id: None,
    alt_text: None,
    hyperlink_url: None,
    semantic_metafile_text: false,
    metafile_semantic_text_includes_raster_backdrop: false,
    signature_line: None,
    metafile_native_size: false,
    floating: false,
    behind_text: false,
  };
  scene.push(DisplayItem::Image(image), placement);
  Some(())
}

/// Source pixel edges are at half integers in PixelOffsetModeHalf.
/// Keep the original compressed source for the PDF writer, with cropping
/// applied in image space before any rotation or reflection of the group.
fn bitmap_crop(src: emfsdk::RectF, w: u32, h: u32, half_pixel: bool) -> Option<common::ImageCrop> {
  let axis = |start: f32, span: f32, total: u32| {
    let total = total as f32;
    let left = if half_pixel && start != 0. {
      start + 0.5
    } else {
      start
    };
    let right = total - (left + span);
    if !(left >= 0. && right >= 0. && span > 0.) {
      return None;
    }
    Some((left / total, right / total))
  };
  let (left, right) = axis(src.x, src.width, w)?;
  let (top, bottom) = axis(src.y, src.height, h)?;
  Some(common::ImageCrop {
    left,
    right,
    top,
    bottom,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn half_pixel_source_preserves_device_edges_before_rotation() {
    let mut source = emfsdk::RectF {
      x: -0.5,
      y: 39.4994,
      width: 79.9995,
      height: 48.0004,
    };
    let crop = bitmap_crop(source, 150, 140, true).unwrap();
    assert_eq!(crop.source_pixel_rect((150, 140)), [0, 40, 80, 48]);
    assert!(bitmap_crop(source, 150, 140, false).is_none());
    source.y = -0.5;
    source.width = 150.;
    source.height = 140.;
    assert_eq!(
      bitmap_crop(source, 150, 140, true),
      Some(common::ImageCrop::default())
    );
    source.height = 141.;
    assert!(bitmap_crop(source, 150, 140, true).is_none());
  }
}
