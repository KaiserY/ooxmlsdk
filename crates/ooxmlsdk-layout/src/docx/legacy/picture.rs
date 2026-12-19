use bytes::Bytes;
use olecfsdk::doc::{
  DocCp, DocDataNodeValue, DocDocumentPartRef, DocFile, DocOfficeArtFill, DocOfficeArtImageLink,
  DocOfficeArtPictureProperties, DocOfficeArtShapeRef, DocSpecialContentRef,
  OleObjectPersist1Flags, Picmid,
};
use olecfsdk::office_art::{
  OfficeArtImage, OfficeArtImageRef, OfficeArtRecord, OfficeArtRecordData, OfficeArtShapeFlags,
};

use crate::common::drawingml_image_effects::{self, ImageEffectColorSpace};
use crate::common::office_art_image::office_art_media;
use crate::common::{MetafileFixedOutputProfile, WORD_CROPPED_JPEG_CONTENT_TYPE};

use super::super::model::{
  ImageCrop, ImagePlacement, InlineHorizontalRule, InlineHorizontalRuleAlignment,
  InlineHorizontalRuleWidth, InlineImage, InlineItem, InlineShapeGeometry,
};

// Repeated PICFs carry separate copies of one BLIP. Let the PDF bitmap
// planner see a single source for all uncropped displays of the same pixels.
#[derive(Default)]
pub(super) struct PictureSources(std::collections::HashSet<Bytes>);

impl PictureSources {
  fn share(&mut self, image: &mut InlineImage) {
    if image.crop != ImageCrop::default()
      || !matches!(
        image.content_type.as_deref(),
        Some("image/png" | "image/jpeg" | "image/bmp")
      )
    {
      return;
    }
    if let Some(source) = self.0.get(&image.data) {
      image.data = source.clone();
    } else {
      self.0.insert(image.data.clone());
    }
  }
}

pub(super) fn import(
  file: &DocFile,
  pictures: &mut PictureSources,
  source: DocDocumentPartRef<'_>,
  position: u32,
) -> Option<InlineItem> {
  let data_node = match source.special_content_at(DocCp::new(position)) {
    Ok(Some(DocSpecialContentRef::Picture { data_node, .. })) => data_node,
    Err(_) => return object_preview(file, source, position).map(InlineItem::Image),
    _ => return None,
  };
  let DocDataNodeValue::Picture(picture) = &data_node.value else {
    return None;
  };
  let size = &picture.picf.picture;
  let width = scaled_points(size.goal_width_twips, size.horizontal_scale_tenths_percent);
  let height = scaled_points(size.goal_height_twips, size.vertical_scale_tenths_percent);
  if let Some(rule) = picture.horizontal_rule() {
    // The host resolves percentage widths against its enclosing column,
    // independently of the scaled PICF rectangle and any nested cells.
    let dimension = |twips, fallback| {
      if twips > 0 {
        twips as f32 / 20.0
      } else {
        fallback
      }
    };
    let mut shape = super::super::plain_shape_frame(
      dimension(rule.width_twips, width),
      dimension(rule.height_twips, height),
      InlineShapeGeometry::Rectangle,
      ImagePlacement::Inline,
    );
    if let DocOfficeArtFill::Solid(color) = rule.fill {
      shape.fill_color = super::drawing::rgb(color);
    }
    shape.horizontal_rule = Some(InlineHorizontalRule {
      width: InlineHorizontalRuleWidth::from_tenths_percent(rule.width_tenths_percent as f32),
      alignment: match rule.alignment {
        1 => InlineHorizontalRuleAlignment::Center,
        2 => InlineHorizontalRuleAlignment::Right,
        _ => InlineHorizontalRuleAlignment::Left,
      },
      standard: rule.standard,
      no_shade: rule.no_shade,
      run_background: None,
    });
    return Some(InlineItem::Shape(shape));
  }
  if width <= 0.0 || height <= 0.0 {
    return None;
  }

  if let Some(path) = picture.text_path()
    && let Some(item) = super::wordart::import(path, width, height, ImagePlacement::Inline)
  {
    return Some(item);
  }
  let legacy_crop = picmid_crop(size);
  let (width, height) = match legacy_crop {
    Some(crop) => (
      width * (1.0 - crop.left - crop.right),
      height * (1.0 - crop.top - crop.bottom),
    ),
    None => (width, height),
  };
  let frame_width = (width * 20.0).round() / 20.0;
  let frame_height = (height * 20.0).round() / 20.0;
  let mut image = if let Some(media) = find_picture(&picture.picture.records) {
    office_art_picture(
      media.into(),
      frame_width,
      frame_height,
      ImagePlacement::Inline,
    )?
  } else {
    // A linked PICF still reserves its character box without a cached
    // preview. Use the missing-picture paint path without opening the link.
    picture.shape_file_name.as_ref()?;
    InlineImage::plain(
      Bytes::new(),
      Some(crate::common::MISSING_DOC_PICTURE_CONTENT_TYPE.into()),
      frame_width,
      frame_height,
      ImagePlacement::Inline,
    )
  };
  image.picture_paint_size_pt = Some((width, height));
  apply_picture_properties(&mut image, picture.picture_properties(), legacy_crop);
  let object_field = source.fields().find(|field| {
    let field = field.source();
    matches!(field.begin.field_type, 0x38 | 0x3a | 0x57)
      && field
        .separator
        .is_some_and(|separator| separator.position < position)
      && position < field.end.position
  });
  image.embedded_object = object_field.is_some();
  image.metafile_fixed_output_profile = MetafileFixedOutputProfile::WordInlineVmlPicture;
  if !image.embedded_object {
    if inline_emf_plus_text(&image) {
      image.semantic_metafile_text = true;
      image.metafile_semantic_text_includes_raster_backdrop = true;
    } else {
      super::super::enable_word_picture_metafile_text(&mut image);
    }
  } else if let Some(field) = object_field.map(|field| field.source())
    && let Some(separator) = field.separator
  {
    if let Ok(Some(DocSpecialContentRef::OleObject { object, .. })) =
      source.special_content_at(DocCp::new(separator.position))
      && !object
        .descriptor
        .persist1
        .contains(OleObjectPersist1Flags::ICON)
    {
      if let Some(print) = super::super::package::enhanced_print_presentation(
        file.source_compound_file(),
        &object.path,
      ) {
        image.data = print;
        image.content_type = Some("image/x-emf".into());
        image.metafile_external_header = None;
      }
      let instruction =
        super::fields::field_text(source, field.begin.position + 1..separator.position);
      image.metafile_semantic_text_includes_raster_backdrop =
        instruction.split_whitespace().nth(1).is_some_and(|class| {
          super::super::is_document_ole_class(class, image.content_type.as_deref())
        });
    }
    image.semantic_metafile_text =
      crate::render::emf_wmf::supports_semantic_text(image.content_type.as_deref());
    // Static OLE previews use the recording's own text transform, including
    // EMF equations. The shared picture importer checks composition safety.
    if !image.metafile_semantic_text_includes_raster_backdrop {
      super::super::enable_word_object_metafile_text(&mut image, Some((width, height)));
    }
  }
  let inline_bitmap = match image.content_type.as_deref() {
    // The PICF frame is snapped before extracting the JPEG source window,
    // including when the remaining edges extend outside that window.
    Some(WORD_CROPPED_JPEG_CONTENT_TYPE) => true,
    Some(
      "image/png"
      | "image/gif"
      | "image/jpeg"
      | "image/bmp"
      | super::super::SOURCE_RECTANGLE_CROP_BITMAP_CONTENT_TYPE,
    ) => image.crop == ImageCrop::default(),
    _ => false,
  };
  if !image.embedded_object && inline_bitmap {
    image.height_pt = (height * 20.0).round_ties_even() / 20.0;
    image.metafile_fixed_output_profile = MetafileFixedOutputProfile::WordInlinePicfBitmap;
  }
  // PICMID carries the per-side brushes. The picture shape can override
  // their palette colors without specifying a drawing outline.
  let [top, left, bottom, right] = picture.picture_border_colors();
  let side = |brc, color: Option<olecfsdk::doc::DocOfficeArtColor>| {
    let mut border = super::table::border80(brc)?;
    if let Some(rgb) = color.and_then(super::drawing::rgb) {
      border.color = rgb;
    }
    Some(border)
  };
  super::super::vml_picture_borders::attach(
    &mut image,
    super::super::ParagraphBordersModel {
      top: side(size.top_border, top),
      left: side(size.left_border, left),
      bottom: side(size.bottom_border, bottom),
      right: side(size.right_border, right),
      ..Default::default()
    },
  );
  pictures.share(&mut image);
  Some(InlineItem::Image(image))
}

// Older Word EMBED results can repeat the separator's ObjectPool id on
// the picture character. Resolve the field through its separator (including
// the zombie flag) and read the cached presentation without opening the OLE.
fn object_preview(
  file: &DocFile,
  source: DocDocumentPartRef<'_>,
  position: u32,
) -> Option<InlineImage> {
  let DocSpecialContentRef::OleObject { object, .. } = source
    .special_content_at(DocCp::new(position.checked_sub(1)?))
    .ok()??
  else {
    return None;
  };
  let compound = file.source_compound_file();
  let pic = compound.stream(object.path.join("\u{3}PIC"))?;
  // The legacy PIC stream has 32-bit twip goals, per-mille scales and
  // signed twip crops (ww8par4.cxx, SwWw8ReadScaling).
  let read =
    |offset| Some(i32::from_le_bytes(pic.get(offset..offset + 4)?.try_into().ok()?) as f32);
  let axis = |goal: f32, scale: f32, near: f32, far: f32| {
    let length = (goal - near - far) * scale / 20_000.0;
    (goal > 0.0 && (10.0..=65_536.0).contains(&scale) && length > 0.0 && length <= 31_680.0)
      .then_some((length, near / goal, far / goal))
  };
  let (width, left, right) = axis(read(20)?, read(44)?, read(52)?, read(60)?)?;
  let (height, top, bottom) = axis(read(24)?, read(48)?, read(56)?, read(64)?)?;
  let presentation =
    super::super::package::win16_wmf_presentation(compound.stream(object.path.join("\u{3}META"))?)?;
  let mut image = InlineImage::plain(
    presentation.data,
    Some("image/x-wmf".into()),
    width,
    height,
    ImagePlacement::Inline,
  );
  image.metafile_external_header = Some(presentation.header);
  image.crop = ImageCrop {
    left,
    top,
    right,
    bottom,
  };
  image.embedded_object = true;
  image.semantic_metafile_text = true;
  image.metafile_semantic_text_includes_raster_backdrop = true;
  image.picture_paint_size_pt = Some((width, height));
  image.metafile_fixed_output_profile = MetafileFixedOutputProfile::WordInlineWmfObject;
  Some(image)
}

// A PICF can contain a dual EMF+ print presentation without an EMBED
// field. Keep its classic text on the same path as a document preview.
fn inline_emf_plus_text(image: &InlineImage) -> bool {
  use emfsdk::emf::{EmfMetafileRef, EmfRecordType};
  if image.content_type.as_deref() != Some("image/x-emf") || image.crop != ImageCrop::default() {
    return false;
  }
  let Ok(file) = EmfMetafileRef::from_bytes(&image.data) else {
    return false;
  };
  let mut plus = false;
  for record in file.records() {
    plus |= record.emf_plus_payload().is_some();
    if plus
      && matches!(
        record.record_kind(),
        Some(EmfRecordType::ExtTextOutW | EmfRecordType::ExtTextOutA)
      )
    {
      return true;
    }
  }
  false
}

pub(super) fn import_office_art(
  file: &DocFile,
  pictures: &mut PictureSources,
  shape: DocOfficeArtShapeRef<'_>,
  width: f32,
  height: f32,
  placement: ImagePlacement,
) -> Option<InlineImage> {
  let identifier = shape.primary_blip_identifier().ok()??;
  let DocOfficeArtImageLink::Resolved(media) = file.office_art_image_link(identifier).ok()?? else {
    return None;
  };
  let mut image = office_art_picture(media, width, height, placement)?;
  apply_picture_properties(&mut image, shape.picture_properties(), None);
  image.metafile_fixed_output_profile = match placement {
    ImagePlacement::Inline => MetafileFixedOutputProfile::WordInlineVmlPicture,
    ImagePlacement::Floating(_) => MetafileFixedOutputProfile::WordFloatingVmlPicture,
  };
  image.embedded_object = shape.shape().flags.contains(OfficeArtShapeFlags::OLE_SHAPE);
  super::super::enable_word_picture_metafile_text(&mut image);
  pictures.share(&mut image);
  Some(image)
}

// Older writers stored signed crop distances in the four now-reserved
// PICMID fields. Word converts those distances to 16.16 source fractions
// and sizes the line box from the visible area. A standalone OfficeArt
// crop, by contrast, changes only the source rectangle.
fn picmid_crop(size: &Picmid) -> Option<ImageCrop> {
  let axis = |near: i16, far: i16, goal: i16| {
    let fraction =
      |distance| (f64::from(distance) * 65_536.0 / f64::from(goal)).round() as f32 / 65_536.0;
    (fraction(near), fraction(far))
  };
  let (left, right) = axis(
    size.reserved_width1,
    size.reserved_width2,
    size.goal_width_twips,
  );
  let (top, bottom) = axis(
    size.reserved_height1,
    size.reserved_height2,
    size.goal_height_twips,
  );
  let crop = ImageCrop {
    left,
    top,
    right,
    bottom,
  };
  (crop != ImageCrop::default() && left + right < 1.0 && top + bottom < 1.0).then_some(crop)
}

// Binary Word skips a crop if the source rectangle still names the full
// bitmap. PICMID outsets still contribute to the host size above. Word
// rounds the leading inset but truncates the combined signed extent.
fn full_bitmap_axis(pixels: u32, near: f32, far: f32) -> bool {
  let extent = f64::from(pixels) * (1.0 - f64::from(near) - f64::from(far));
  extent.floor() == f64::from(pixels)
    && crate::common::drawingml_image_crop::source_interval(pixels, near, far).0 == 0
}

fn apply_picture_properties(
  image: &mut InlineImage,
  properties: DocOfficeArtPictureProperties,
  legacy_crop: Option<ImageCrop>,
) {
  use drawingml_image_effects::ImageEffect;
  let crop = properties.crop;
  image.crop = legacy_crop.unwrap_or(ImageCrop {
    top: fixed_fraction(crop.top()),
    bottom: fixed_fraction(crop.bottom()),
    left: fixed_fraction(crop.left()),
    right: fixed_fraction(crop.right()),
  });
  if [
    image.crop.left,
    image.crop.right,
    image.crop.top,
    image.crop.bottom,
  ]
  .into_iter()
  .any(|edge| edge < 0.0)
    && let Some((width, height)) =
      crate::common::drawingml_image_tile::raster_dimensions(&image.data)
    && full_bitmap_axis(width, image.crop.left, image.crop.right)
    && full_bitmap_axis(height, image.crop.top, image.crop.bottom)
  {
    image.crop = ImageCrop::default();
  }
  let level = super::super::legacy_picture_luminance_effect(
    properties.contrast.map(fixed_fraction),
    properties.brightness.map(fixed_fraction),
  );
  // Word can set both flags. Apply the rounded grayscale sample before
  // thresholding when fPictureGray and fPictureBiLevel are both present.
  let effects: Vec<_> = level
    .into_iter()
    .chain(properties.grayscale.then_some(ImageEffect::Grayscale))
    .chain(properties.bilevel.then_some(ImageEffect::BiLevel(128)))
    .collect();
  if !effects.is_empty()
    && let Some(data) = drawingml_image_effects::apply(
      &image.data,
      image.content_type.as_deref(),
      &effects,
      ImageEffectColorSpace::SourceSamples,
    )
  {
    image.data = data.into();
    image.content_type = Some("image/png".into());
  }
  if ![
    image.crop.left,
    image.crop.top,
    image.crop.right,
    image.crop.bottom,
  ]
  .into_iter()
  .any(|v| v > 0.0)
  {
    return;
  }
  if image.content_type.as_deref() == Some("image/jpeg") {
    // Retain the original component model and JPEG sampling policy. The
    // PDF writer can apply the crop during its single GDI+ decode.
    image.content_type = Some(WORD_CROPPED_JPEG_CONTENT_TYPE.into());
  } else if matches!(
    image.content_type.as_deref(),
    Some("image/png" | "image/gif")
  ) {
    let (cropped, remaining) = super::super::materialize_source_rectangle_crop(
      super::super::ImportedImageData {
        data: std::mem::take(&mut image.data),
        content_type: image.content_type.take(),
      },
      image.crop,
      true,
    );
    image.data = cropped.data;
    image.content_type = cropped.content_type;
    image.crop = remaining;
  }
}

pub(super) fn fill_media(
  file: &DocFile,
  shape: DocOfficeArtShapeRef<'_>,
) -> Option<(&'static str, Bytes)> {
  let id = shape.fill_blip_identifier().ok()??;
  let DocOfficeArtImageLink::Resolved(media) = file.office_art_image_link(id).ok()?? else {
    return None;
  };
  office_art_media(media)
}

fn office_art_picture(
  media: OfficeArtImage<'_>,
  width: f32,
  height: f32,
  placement: ImagePlacement,
) -> Option<InlineImage> {
  let (content_type, data) = office_art_media(media)?;
  let mut image = InlineImage::plain(
    data,
    Some(content_type.to_string()),
    width,
    height,
    placement,
  );
  if content_type == "image/gif" {
    // Word exports the BLIP with associated RGB and a black PDF matte.
    // An ordinary VML GIF has a different transparent palette policy.
    image.blip_compression_state = crate::common::BlipCompressionState::Unspecified;
  }
  Some(image)
}

fn scaled_points(goal_twips: i16, scale_tenths_percent: u16) -> f32 {
  f32::from(goal_twips) * f32::from(scale_tenths_percent) / 20_000.0
}

fn fixed_fraction(value: i32) -> f32 {
  value as f32 / 65_536.0
}

fn find_picture(records: &[OfficeArtRecord]) -> Option<OfficeArtImageRef<'_>> {
  for record in records {
    if let Some(image) = record.image_ref() {
      return Some(image);
    }
    match &record.data {
      OfficeArtRecordData::Container(children)
      | OfficeArtRecordData::CompatibilityContainer(children) => {
        if let Some(image) = find_picture(children) {
          return Some(image);
        }
      }
      OfficeArtRecordData::Fbse(store) => {
        if let Some(image) = store
          .embedded_blip
          .as_deref()
          .and_then(OfficeArtRecord::image_ref)
        {
          return Some(image);
        }
      }
      _ => {}
    }
  }
  None
}

#[cfg(test)]
mod tests {
  #[test]
  fn office_art_outsets_use_source_pixels_and_the_combined_extent() {
    let full = |pixels, near, far| {
      super::full_bitmap_axis(
        pixels,
        super::fixed_fraction(near),
        super::fixed_fraction(far),
      )
    };
    assert!(full(80, 0, -819));
    assert!(!full(80, 0, -820));
    assert!(full(137, -478, 0));
    assert!(!full(137, -479, 0));
    assert!(full(80, -410, -409));
    assert!(!full(80, -410, -410));
    assert!(full(80, -524, 410));
    assert!(!full(80, 410, -524));
  }
}
