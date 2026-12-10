use std::ops::Range;

use ooxmlsdk::schemas::x;

use super::text::decode_excel_escaped_text;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct PhoneticText {
  pub(super) font_id: Option<u32>,
  pub(super) alignment: x::PhoneticAlignmentValues,
  pub(super) runs: Vec<PhoneticRun>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PhoneticRun {
  pub(super) base: Range<usize>,
  pub(super) text: String,
}

impl PhoneticText {
  pub(super) fn from_string(
    text: &str,
    runs: &[x::PhoneticRun],
    properties: Option<&x::PhoneticProperties>,
  ) -> Option<Self> {
    if runs.is_empty() && properties.is_none() {
      return None;
    }
    // SpreadsheetML indexes the UTF-16 source string. Keep byte ranges only
    // after validating both endpoints against complete Unicode characters.
    let mut boundaries = Vec::new();
    if !runs.is_empty() {
      for (byte, ch) in text.char_indices() {
        boundaries.push(Some(byte));
        if ch.len_utf16() == 2 {
          boundaries.push(None);
        }
      }
      boundaries.push(Some(text.len()));
    }
    let mut runs = runs
      .iter()
      .filter_map(|run| {
        let start = *boundaries
          .get(run.base_text_start_index as usize)?
          .as_ref()?;
        let end = *boundaries.get(run.ending_base_index as usize)?.as_ref()?;
        let text = decode_excel_escaped_text(run.text.xml_content.as_deref()?);
        (start < end && !text.is_empty()).then_some(PhoneticRun {
          base: start..end,
          text,
        })
      })
      .collect::<Vec<_>>();
    runs.sort_by_key(|run| run.base.start);
    Some(Self {
      font_id: properties.map(|properties| properties.font_id),
      alignment: properties
        .and_then(|properties| properties.alignment)
        .unwrap_or_default(),
      runs,
    })
  }
}
