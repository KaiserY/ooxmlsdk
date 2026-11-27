//! PowerPoint VML diagram labels link to binary MS-PPT text and style records.
use std::collections::HashMap;

use olecfsdk::ppt::{
  PowerPointDocument, PptRecordData, StyleTextPropAtom, TextCharacterException,
  TextMasterStyleAtom, TextParagraphException,
};
use ooxmlsdk::{
  parts::{
    legacy_diagram_text_info_part::LegacyDiagramTextInfoPart,
    legacy_diagram_text_part::LegacyDiagramTextPart, presentation_document::PresentationDocument,
  },
  schemas::schemas_openxmlformats_org_drawingml_2006_main as a,
  sdk::SdkPart,
  simple_type::Coordinate32Value,
};

use super::{
  drawingml::text_body::TextBody,
  slide::{vml_measure_to_points, vml_style_value},
};
use crate::xlsx::object_resources::VmlShapeModel;

#[derive(Default)]
pub(super) struct DiagramTextParts {
  labels: HashMap<String, PowerPointDocument>,
  fonts: HashMap<u16, String>,
  masters: HashMap<u16, TextMasterStyleAtom>,
  default_character: Option<TextCharacterException>,
  default_paragraph: Option<TextParagraphException>,
}

impl DiagramTextParts {
  pub(super) fn load(
    package: &PresentationDocument,
    drawing: &impl SdkPart,
    models: &[VmlShapeModel],
  ) -> Self {
    let mut parts = Self::default();
    if !models
      .iter()
      .any(|m| m.diagram_text_relationship_id.is_some())
    {
      return parts;
    }
    for part in drawing.related_parts_of_type::<_, LegacyDiagramTextPart>(package) {
      if let Ok(bytes) = part.try_data_bytes(package)
        && let Ok(label) = PowerPointDocument::from_bytes(&bytes)
      {
        parts
          .labels
          .insert(part.relationship_id().to_owned(), label);
      }
    }
    if let Ok(presentation) = package.presentation_part()
      && let Some(part) = presentation.related_part_of_type::<_, LegacyDiagramTextInfoPart>(package)
      && let Ok(bytes) = part.try_data_bytes(package)
      && let Ok(info) = PowerPointDocument::from_bytes(&bytes)
    {
      info.records.visit(&mut |record| match &record.data {
        PptRecordData::FontEntity(font) => {
          let end = font
            .face_name
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(font.face_name.len());
          parts.fonts.insert(
            record.header.instance,
            String::from_utf16_lossy(&font.face_name[..end]),
          );
        }
        PptRecordData::TextMasterStyle(style) => {
          parts.masters.insert(style.text_type, style.clone());
        }
        PptRecordData::TextCfException(style) => parts.default_character = Some(style.clone()),
        PptRecordData::TextPfException(style) => {
          parts.default_paragraph = Some(style.paragraph.clone())
        }
        _ => {}
      });
    }
    parts
  }

  pub(super) fn body(&self, model: &VmlShapeModel) -> Option<TextBody> {
    let label = self
      .labels
      .get(model.diagram_text_relationship_id.as_deref()?)?;
    let outer = label.records.records.first()?;
    let PptRecordData::Container(children) = &outer.data else {
      return None;
    };
    let mut units = Vec::new();
    let mut style = None;
    let mut master = None;
    for record in &children.records {
      match &record.data {
        PptRecordData::TextHeader(header) => {
          master = u16::try_from(header.text_type.raw())
            .ok()
            .and_then(|role| self.masters.get(&role));
        }
        PptRecordData::TextChars(text) | PptRecordData::TextBytes(text) => {
          units.extend(text.encode_utf16())
        }
        PptRecordData::CompatibilityTextChars(text) => units.extend_from_slice(text),
        PptRecordData::StyleTextProp(props) => style = Some(props),
        _ => {}
      }
    }
    if units.is_empty() {
      return None;
    }
    Some(TextBody::from_dml(&a::TextBody {
      body_properties: Box::new(diagram_body_properties(model)),
      paragraph: self.paragraphs(&units, style, master),
      list_style: None,
    }))
  }

  fn paragraphs(
    &self,
    units: &[u16],
    style: Option<&StyleTextPropAtom>,
    master: Option<&TextMasterStyleAtom>,
  ) -> Vec<a::Paragraph> {
    // Both binary run arrays count UTF-16 units, including paragraph marks.
    // Their boundaries are independent. A character run can span paragraphs.
    let pr = style.map_or(&[][..], |style| style.paragraph_runs.as_slice());
    let cr = style.map_or(&[][..], |style| style.character_runs.as_slice());
    let paragraphs = run_ends(pr, |r| r.character_count);
    let characters = run_ends(cr, |r| r.character_count);
    let mut offset = 0;
    units
      .split(|u| *u == 13)
      .map(|line| {
        let mut para = a::ParagraphProperties::default();
        let pr = pr.get(paragraphs.partition_point(|end| *end <= offset));
        let level = usize::from(pr.map_or(0, |run| run.indent_level));
        let inherited = master.and_then(|m| m.levels.get(level).or_else(|| m.levels.last()));
        for props in [
          self.default_paragraph.as_ref(),
          inherited.map(|v| &v.paragraph),
          pr.map(|v| &v.properties),
        ]
        .into_iter()
        .flatten()
        {
          if let Some(a) = props.text_alignment.and_then(alignment) {
            para.alignment = Some(a);
          }
        }
        let end = offset + line.len();
        let mut runs = Vec::new();
        while offset < end {
          let index = characters.partition_point(|stop| *stop <= offset);
          let stop = characters.get(index).copied().unwrap_or(end).min(end);
          let mut rp = a::RunProperties::default();
          for props in [
            self.default_character.as_ref(),
            inherited.map(|v| &v.character),
          ]
          .into_iter()
          .flatten()
          {
            self.apply_character(&mut rp, props, false);
          }
          if let Some(run) = cr.get(index) {
            self.apply_character(&mut rp, &run.properties, true);
          }
          for (i, chunk) in units[offset..stop].split(|u| *u == 11).enumerate() {
            if i > 0 {
              runs.push(a::ParagraphChoice::Break(Box::new(a::Break {
                run_properties: Some(Box::new(rp.clone())),
              })));
            }
            if !chunk.is_empty() {
              runs.push(a::ParagraphChoice::Run(Box::new(a::Run {
                run_properties: Some(Box::new(rp.clone())),
                text: String::from_utf16_lossy(chunk),
              })));
            }
          }
          offset = stop;
        }
        offset = end + 1;
        a::Paragraph {
          paragraph_properties: Some(Box::new(para)),
          paragraph_choice: runs,
          ..Default::default()
        }
      })
      .collect()
  }

  fn apply_character(
    &self,
    run: &mut a::RunProperties,
    props: &TextCharacterException,
    explicit: bool,
  ) {
    if let Some(style) = props.font_style {
      // In a diagram label's StyleTextPropAtom, PowerPoint selects bold and
      // italic from the presence mask even when the style word is zero.
      let flags = if explicit { props.mask as u16 } else { style };
      if props.mask & 1 != 0 {
        run.bold = Some((flags & 1 != 0).into());
      }
      if props.mask & 2 != 0 {
        run.italic = Some((flags & 2 != 0).into());
      }
      if props.mask & 4 != 0 {
        run.underline = Some(if style & 4 != 0 {
          a::TextUnderlineValues::Single
        } else {
          a::TextUnderlineValues::None
        });
      }
    }
    if let Some(size) = props.font_size.filter(|size| *size > 0) {
      run.font_size = Some(i32::from(size) * 100);
    }
    if let Some(face) = props.font_ref.and_then(|id| self.fonts.get(&id)) {
      run.latin_font = Some(a::LatinFont {
        typeface: Some(face.clone()),
        ..Default::default()
      });
    }
    if let Some(color) = props.color.and_then(text_color) {
      run.run_properties_choice1 =
        Some(a::RunPropertiesChoice::SolidFill(Box::new(a::SolidFill {
          solid_fill_choice: Some(color),
          ..Default::default()
        })));
    }
  }
}

fn run_ends<T>(runs: &[T], count: impl Fn(&T) -> u32) -> Vec<usize> {
  runs
    .iter()
    .scan(0usize, |end, r| {
      *end = end.saturating_add(count(r) as usize);
      Some(*end)
    })
    .collect()
}

fn alignment(value: u16) -> Option<a::TextAlignmentTypeValues> {
  use a::TextAlignmentTypeValues::*;
  [
    Left,
    Center,
    Right,
    Justified,
    Distributed,
    ThaiDistributed,
    JustifiedLow,
  ]
  .get(usize::from(value))
  .copied()
}

fn text_color(value: u32) -> Option<a::SolidFillChoice> {
  use a::SchemeColorValues as C;
  let [r, g, b, index] = value.to_le_bytes();
  if index == 0xfe {
    return Some(a::SolidFillChoice::RgbColorModelHex(Box::new(
      a::RgbColorModelHex {
        val: format!("{r:02X}{g:02X}{b:02X}"),
        ..Default::default()
      },
    )));
  }
  let val = *[
    C::Background1,
    C::Text1,
    C::Background2,
    C::Text2,
    C::Accent1,
    C::Accent2,
    C::Hyperlink,
    C::FollowedHyperlink,
  ]
  .get(usize::from(index))?;
  Some(a::SolidFillChoice::SchemeColor(a::SchemeColor {
    val,
    ..Default::default()
  }))
}

fn diagram_body_properties(model: &VmlShapeModel) -> a::BodyProperties {
  let property = |key| model.style.as_deref().and_then(|s| vml_style_value(s, key));
  let anchor = match property("v-text-anchor") {
    Some("middle" | "middle-center") => a::TextAnchoringTypeValues::Center,
    Some("bottom" | "bottom-center") => a::TextAnchoringTypeValues::Bottom,
    _ => a::TextAnchoringTypeValues::Top,
  };
  let mut insets = model
    .textbox_inset
    .as_deref()
    .unwrap_or_default()
    .split(',')
    .map(|v| {
      vml_measure_to_points(v).map(|pt| Coordinate32Value::Emu((pt * 12_700.0).round() as i32))
    });
  a::BodyProperties {
    anchor: Some(anchor),
    wrap: property("mso-wrap-style").map(|v| {
      if v == "none" {
        a::TextWrappingValues::None
      } else {
        a::TextWrappingValues::Square
      }
    }),
    left_inset: insets.next().flatten(),
    top_inset: insets.next().flatten(),
    right_inset: insets.next().flatten(),
    bottom_inset: insets.next().flatten(),
    ..Default::default()
  }
}
