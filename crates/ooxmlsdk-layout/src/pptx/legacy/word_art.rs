//! OfficeArt geometry text shares PowerPoint's glyph warp and surface painter.
use std::collections::HashMap;

use olecfsdk::office_art::OfficeArtPropertyValue;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

use super::{
  FillKind, ImageResource, LineFill, PropertyMap, Shape, SlideContext, number, on_off_property,
};
use crate::pptx::drawingml::text_body::{
  TextBody, TextBodyDisplayProperties, TextParagraph, TextRun,
};

fn string(properties: &PropertyMap<'_>, id: u16) -> Option<String> {
  let OfficeArtPropertyValue::Utf16String { code_units, .. } = &properties.get(&id)?.value else {
    return None;
  };
  let end = code_units
    .iter()
    .position(|unit| *unit == 0)
    .unwrap_or(code_units.len());
  (end > 0).then(|| String::from_utf16_lossy(&code_units[..end]))
}

pub(super) fn import(
  shape: &mut Shape,
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
  images: &mut HashMap<String, ImageResource>,
) {
  let Some(text) = string(properties, 0x00c0) else {
    return;
  };
  let flag = |bit| on_off_property(properties, 0x00ff, bit);
  if flag(0x4000) == Some(false) {
    return;
  }
  let mut body = a::BodyProperties {
    wrap: Some(a::TextWrappingValues::None),
    from_word_art: Some(true.into()),
    preset_text_warp: Some(Box::new(a::PresetTextWarp {
      preset: a::TextShapeValues::TextPlain,
      ..Default::default()
    })),
    ..Default::default()
  };
  if let Some((scene, surface)) = super::paint::extrusion(properties, context) {
    body.scene3_d_type = Some(Box::new(scene));
    body.body_properties_choice2 = Some(a::BodyPropertiesChoice2::Shape3DType(Box::new(surface)));
  }

  // The shape's fill and stroke belong to the letter outlines. Painting
  // either on the host rectangle would obscure the slide background.
  let fill = shape.fill_properties.as_mut().and_then(|fill| {
    match std::mem::replace(&mut fill.kind, FillKind::None) {
      FillKind::Blip(bitmap) => {
        let id = format!("WordArt#{}", shape.id.unwrap_or_default());
        let image = bitmap.image(images)?.clone();
        let mut source = bitmap.source;
        source.blip.as_mut()?.embed = Some(id.clone());
        images.insert(id, image);
        Some(a::RunPropertiesChoice::BlipFill(Box::new(source)))
      }
      FillKind::Gradient(value) => Some(a::RunPropertiesChoice::GradientFill(value)),
      FillKind::Solid(Some(super::Color::RgbHex(rgb))) => {
        let color = rgb.value?;
        Some(a::RunPropertiesChoice::SolidFill(Box::new(a::SolidFill {
          solid_fill_choice: Some(a::SolidFillChoice::RgbColorModelHex(Box::new(
            a::RgbColorModelHex {
              val: format!("{:02X}{:02X}{:02X}", color.r, color.g, color.b),
              ..Default::default()
            },
          ))),
          ..Default::default()
        })))
      }
      _ => None,
    }
  });
  let outline = shape.line_properties.take().and_then(|line| {
    (!matches!(line.fill, LineFill::None)).then(|| line.source_outline.unwrap_or_default())
  });
  let size = number(properties, 0x00c3).unwrap_or(36 << 16);
  let format = a::RunProperties {
    font_size: Some(((i64::from(size) * 100 + 32768) >> 16) as i32),
    latin_font: string(properties, 0x00c5).map(|name| a::LatinFont {
      typeface: Some(name),
      ..Default::default()
    }),
    bold: flag(0x20).map(Into::into),
    italic: flag(0x10).map(Into::into),
    kerning: flag(0x1000).filter(|enabled| *enabled).map(|_| 10),
    outline,
    run_properties_choice1: fill,
    ..Default::default()
  };
  let alignment = match number(properties, 0x00c2) {
    Some(2) => a::TextAlignmentTypeValues::Left,
    Some(3) => a::TextAlignmentTypeValues::Right,
    _ => a::TextAlignmentTypeValues::Center,
  };
  shape.text_body = Some(TextBody {
    has_body_properties: true,
    has_noninherited_body_properties: true,
    display_properties: TextBodyDisplayProperties::from_body_properties(&body),
    body_properties: Some(Box::new(body)),
    paragraphs: text
      .split('\r')
      .map(|line| TextParagraph {
        paragraph_properties: Some(Box::new(a::ParagraphProperties {
          alignment: Some(alignment),
          ..Default::default()
        })),
        runs: vec![TextRun {
          text: line.to_owned(),
          run_properties: Some(Box::new(format.clone())),
          ..Default::default()
        }],
        ..Default::default()
      })
      .collect(),
    ..Default::default()
  });
}
