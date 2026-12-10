use std::collections::HashMap;
use std::sync::Arc;

use ooxmlsdk::parts::{
  font_part::FontPart, presentation_document::PresentationDocument,
  presentation_part::PresentationPart,
};
use ooxmlsdk::schemas::schemas_openxmlformats_org_presentationml_2006_main as p;
use ooxmlsdk::sdk::SdkPart;
use ooxmlsdk_fonts::FontRegistry;

use crate::fonts::{EmbeddedFontSet, EmbeddedFontSource, font_table_named_face};

pub(super) fn load(
  package: &PresentationDocument,
  part: &PresentationPart,
  presentation: &p::Presentation,
) -> Option<Arc<EmbeddedFontSet>> {
  let list = presentation.embedded_font_list.as_ref()?;
  let parts: HashMap<_, _> = part
    .related_parts_of_type::<_, FontPart>(package)
    .map(|related| (related.relationship_id().to_owned(), related.part().clone()))
    .collect();
  let mut system = FontRegistry::with_default_policy();
  let private = list.embedded_font.iter().filter(|font| {
    font
      .font
      .typeface
      .as_deref()
      .is_none_or(|family| font_table_named_face(&mut system, family).is_none())
  });
  let declared = private.flat_map(|font| {
    [
      font.regular_font.as_ref().map(|entry| entry.id.as_str()),
      font.bold_font.as_ref().map(|entry| entry.id.as_str()),
      font.italic_font.as_ref().map(|entry| entry.id.as_str()),
      font
        .bold_italic_font
        .as_ref()
        .map(|entry| entry.id.as_str()),
    ]
    .into_iter()
    .flatten()
  });
  // Installed families bypass private registration. Office attempts the
  // remaining registrations in declaration order, including unused entries.
  // A standalone fixed-output export starts at number one.
  EmbeddedFontSet::from_sources(declared.enumerate().filter_map(|(index, id)| {
    let data = parts.get(id)?.try_data_bytes(package).ok()?;
    // EOT's magic number is little-endian 0x504C, including versions that
    // store an uncompressed sfnt payload. A bare font part is not EOT.
    if data.get(34..36) != Some(&[0x4c, 0x50]) {
      return None;
    }
    let face = eotrs::decode(&data)?;
    Some(EmbeddedFontSource {
      name: id.to_owned(),
      data: face.data,
      powerpoint_pdf_alias: Some(index + 1),
    })
  }))
}
