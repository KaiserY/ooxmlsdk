use std::cell::{Cell, OnceCell};
use std::collections::{BTreeMap, HashMap};

use olecfsdk::office_art::{OfficeArtImage, OfficeArtPropertyValue, image_ref_from_record_bytes};
use olecfsdk::ppt::{
  PptLiveImageLink, PptLiveImageStore, PptRecord, PptRecordData, PptTextType, StyleTextProp9Atom,
  TextMasterStyle9Atom,
};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk::simple_type::{CoordinateValue, DrawingmlPercentageValue};

use crate::common::office_art_image::office_art_media;
use crate::model::ImageCrop;
use crate::pptx::drawingml::fill::FillKind;
use crate::pptx::drawingml::shape::{Point, Shape};
use crate::pptx::slide::ImageResource;

use super::{PropertyMap, number};

fn resource(image: OfficeArtImage<'_>) -> Option<ImageResource> {
  let (mime, data) = office_art_media(image)?;
  Some(ImageResource {
    data,
    content_type: Some(mime.into()),
    monochrome_dib_palette_override: None,
    metafile_external_header: None,
    metafile_semantic_text_includes_raster_backdrop: false,
  })
}

pub(super) fn blip(
  properties: &PropertyMap<'_>,
  id: u16,
  pictures: &[Picture<'_>],
) -> Option<ImageResource> {
  match &properties.get(&id)?.value {
    OfficeArtPropertyValue::Simple(index) => {
      pictures.get(index.checked_sub(1)? as usize)?.resource()
    }
    OfficeArtPropertyValue::Complex { data, .. } => {
      resource(image_ref_from_record_bytes(data).ok()??.into())
    }
    _ => None,
  }
}

pub(super) fn bitmap_fill(
  properties: &PropertyMap<'_>,
  pictures: &[Picture<'_>],
  position: Point,
  table_origin: Option<Point>,
) -> Option<FillKind> {
  let mode = match number(properties, 0x0180)? {
    // MS-ODRAW fillTexture repeats at the image's physical size. A table
    // shares the pattern origin across cells, each with its own clip.
    2 => {
      let origin = table_origin.unwrap_or(position);
      a::BlipFillChoice::Tile(Box::new(a::Tile {
        alignment: Some(a::RectangleAlignmentValues::TopLeft),
        horizontal_offset: Some(CoordinateValue::Emu(origin.x - position.x)),
        vertical_offset: Some(CoordinateValue::Emu(origin.y - position.y)),
        ..Default::default()
      }))
    }
    3 => a::BlipFillChoice::Stretch(Box::default()),
    _ => return None,
  };
  let image = blip(properties, 0x0186, pictures);
  Some(FillKind::resolved_bitmap(
    a::BlipFill {
      blip: Some(Box::default()),
      rotate_with_shape: Some(
        super::on_off_property(properties, 0x01bf, 0x20)
          .unwrap_or(false)
          .into(),
      ),
      blip_fill_choice: Some(mode),
      ..Default::default()
    },
    image,
  ))
}

// MS-PPT stores BLIPs once per document. Masters and ordinary slides share
// the same one-based indices, including gaps left by unresolved entries.
pub(super) struct Picture<'a> {
  store: &'a PptLiveImageStore<'a>,
  link: PptLiveImageLink<'a>,
  remaining: Cell<Option<u32>>,
  resource: OnceCell<Option<ImageResource>>,
}

impl<'a> Picture<'a> {
  pub(super) fn new(store: &'a PptLiveImageStore<'a>, link: PptLiveImageLink<'a>) -> Self {
    Self {
      store,
      link,
      remaining: Cell::new(match link {
        PptLiveImageLink::Resolved(source) => source.reference_count,
        PptLiveImageLink::Unresolved { .. } => None,
      }),
      resource: OnceCell::new(),
    }
  }
  fn resource(&self) -> Option<ImageResource> {
    if self.remaining.get() == Some(0) {
      return None;
    }
    self
      .resource
      .get_or_init(|| {
        let (id, primary) = match self.link {
          PptLiveImageLink::Resolved(source) => (source.blip_identifier, Some(source.image)),
          PptLiveImageLink::Unresolved {
            blip_identifier, ..
          } => (blip_identifier, None),
        };
        let image = self
          .store
          .windows_preview(id, olecfsdk::limits::Limits::default().max_allocation)
          .or_else(|| primary.map(Into::into))?;
        resource(image)
      })
      .clone()
  }
}

// PowerPoint resolves an entire drawing against the same BStore snapshot.
// Retire each file reference once after import, including group children.
// A short cRef can therefore affect a later slide, never a sibling shape.
pub(super) fn finish_drawing(
  pictures: &[Picture<'_>],
  shapes: &[olecfsdk::ppt::PptLiveShapeRef<'_>],
) {
  if pictures.is_empty() {
    return;
  }
  for property in shapes.iter().copied().flat_map(super::raw_properties) {
    if property.is_blip_id
      && let OfficeArtPropertyValue::Simple(index) = property.value
      && let Some(picture) = index.checked_sub(1).and_then(|i| pictures.get(i as usize))
      && let Some(count) = picture.remaining.get()
    {
      picture.remaining.set(Some(count.saturating_sub(1)));
    }
  }
}

pub(super) fn import_picture(
  shape: &mut Shape,
  image: ImageResource,
  properties: &PropertyMap<'_>,
) {
  let crop = |id| number(properties, id).unwrap_or_default() as i32 as f32 / 65_536.0;
  // MS-ODRAW pictureContrast is a gain. PowerPoint stores positive
  // contrast on the reciprocal branch and brightness about half scale.
  let gain = number(properties, 0x0108).unwrap_or(65_536) as f64 / 65_536.;
  let level = f64::from(number(properties, 0x0109).unwrap_or(0) as i32) / 32_768.;
  let contrast = if gain > 1. {
    1. - gain.recip()
  } else {
    gain - 1.
  };
  let percent = |value: f64| {
    DrawingmlPercentageValue::Decimal((value.clamp(-1., 1.) * 100.).round() as i32 * 1000)
  };
  let mut effects = Vec::new();
  if let Some(key) = number(properties, 0x0107).filter(|rgb| *rgb <= 0x00ff_ffff) {
    let from = a::RgbColorModelHex {
      val: super::rgb_string(key),
      ..Default::default()
    };
    let to = a::RgbColorModelHex {
      rgb_color_model_hex_choice: vec![a::RgbColorModelHexChoice::Alpha(a::Alpha {
        val: DrawingmlPercentageValue::Decimal(0),
      })],
      ..from.clone()
    };
    effects.push(a::BlipChoice::ColorChange(Box::new(a::ColorChange {
      color_from: Box::new(a::ColorFrom {
        color_from_choice: Some(a::ColorFromChoice::RgbColorModelHex(Box::new(from))),
      }),
      color_to: Box::new(a::ColorTo {
        color_to_choice: Some(a::ColorToChoice::RgbColorModelHex(Box::new(to))),
      }),
      use_alpha: Some(true.into()),
    })));
  }
  if gain != 1. || level != 0. {
    effects.push(a::BlipChoice::LuminanceEffect(a::LuminanceEffect {
      brightness: Some(percent(level)),
      contrast: Some(percent(contrast)),
    }));
  }
  shape.set_picture(
    None,
    None,
    None,
    ImageCrop {
      top: crop(0x0100),
      bottom: crop(0x0101),
      left: crop(0x0102),
      right: crop(0x0103),
    },
    effects,
    Some(image),
  );
}

// BlipRef is zero-based into the PP9 document collection. Other extensions
// can carry chart previews and unrelated BLIPs with their own numbering.
fn pp9(parent: &PptRecord) -> impl Iterator<Item = &PptRecord> {
  use olecfsdk::ppt::{BinaryTagData, ProgrammableTagKind};
  parent
    .children()
    .iter()
    .filter(|r| matches!(r.data, PptRecordData::ProgTags(_)))
    .flat_map(PptRecord::children)
    .filter_map(|r| match &r.data {
      PptRecordData::ProgBinaryTag(tag) if tag.tag_kind() == Some(ProgrammableTagKind::Ppt9) => {
        match tag.binary_tag_data()? {
          BinaryTagData::Records(records) => Some(records.records.as_slice()),
          _ => None,
        }
      }
      _ => None,
    })
    .flatten()
}

const BLIP_COLLECTION9: u16 = 0x07f8;
const OUTLINE_TEXT_PROPS9: u16 = 0x0fae;

fn document_pp9(document: &PptRecord) -> impl Iterator<Item = &PptRecord> {
  document
    .children()
    .iter()
    .filter(|r| r.header.record_type == olecfsdk::ppt::DOCUMENT_INFO_LIST_CONTAINER)
    .flat_map(pp9)
}

pub(super) type OutlineStyles<'a> = HashMap<(u32, u32), &'a StyleTextProp9Atom>;

pub(super) fn outline_styles(document: &PptRecord) -> OutlineStyles<'_> {
  // MS-PPT OutlineTextPropsHeaderExAtom uses the SlidePersistAtom's
  // slideId and the TextHeaderAtom index within that slide.
  document_pp9(document)
    .filter(|r| r.header.record_type == OUTLINE_TEXT_PROPS9)
    .flat_map(|r| r.children().windows(2))
    .filter_map(|pair| {
      let (PptRecordData::OutlineTextPropsHeader9(header), PptRecordData::StyleTextProp9(style)) =
        (&pair[0].data, &pair[1].data)
      else {
        return None;
      };
      Some((
        (header.slide_id_ref, u32::from(pair[0].header.instance)),
        style,
      ))
    })
    .collect()
}

pub(super) fn shape_style9(shape: &PptRecord) -> Option<&StyleTextProp9Atom> {
  shape
    .children()
    .iter()
    .flat_map(pp9)
    .find_map(|record| match &record.data {
      PptRecordData::StyleTextProp9(style) => Some(style),
      _ => None,
    })
}

pub(super) fn bullet_images(document: &PptRecord) -> HashMap<String, ImageResource> {
  document_pp9(document)
    .filter(|r| r.header.record_type == BLIP_COLLECTION9)
    .flat_map(PptRecord::children)
    .enumerate()
    .filter_map(|(index, item)| {
      let PptRecordData::BlipEntity9(entry) = &item.data else {
        return None;
      };
      Some((
        format!("bullet-{index}"),
        resource(entry.blip.image_ref()?.into())?,
      ))
    })
    .collect()
}

pub(super) fn bullet_styles(master: &PptRecord) -> BTreeMap<PptTextType, &TextMasterStyle9Atom> {
  pp9(master)
    .filter_map(|r| {
      let PptRecordData::TextMasterStyle9(style) = &r.data else {
        return None;
      };
      Some((PptTextType::from_raw(u32::from(style.text_type)), style))
    })
    .collect()
}
