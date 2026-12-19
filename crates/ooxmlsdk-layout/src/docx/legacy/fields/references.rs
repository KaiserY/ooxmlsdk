use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::Arc;

use olecfsdk::doc::{
  DocBookmarks, DocContentTree, DocFile, FieldDocumentPart, FieldEndFlags, StyleKind,
};

use crate::docx::field_localization::{native_heading_names, native_style_ref_name_matches};
use crate::docx::{self, DynamicFieldKind, Paragraph};

const STYLE_REF: u8 = 0x0a;
const PAGE_REF: u8 = 0x25;

pub(super) struct Bookmark {
  name: String,
  part: FieldDocumentPart,
  range: Range<u32>,
}

impl Bookmark {
  pub(super) fn reference_text(
    &self,
    instruction: &str,
    part: FieldDocumentPart,
    begin: u32,
    language: Option<&str>,
    ui_language: Option<&str>,
  ) -> Option<String> {
    // A collapsed bookmark has no text to copy, but still has a position
    // and may identify a numbered paragraph. Keep rich and numbered results.
    if self.range.is_empty() && docx::toc::reference_copies_bookmark_text(instruction) {
      return Some(String::new());
    }
    // A reference inside its own bookmark can have a diagnostic result.
    if self.part != part || self.range.contains(&begin) {
      return None;
    }
    let mut relative = false;
    for token in docx::field_instruction_tokens(instruction) {
      if token.eq_ignore_ascii_case(r"\p") {
        relative = true;
      } else if token.starts_with('\\') && !token.eq_ignore_ascii_case(r"\h") {
        return None;
      }
    }
    if !relative {
      return None;
    }
    docx::field_localization::relative_reference(self.range.start < begin, language, ui_language)
      .map(str::to_owned)
  }
}

/// A reference can precede its target or be nested inside a TOC result.
/// Bind names before importing the main story so that only referenced
/// bookmarks split runs and only referenced styles retain paragraph text.
#[derive(Default)]
pub(in crate::docx::legacy) struct References {
  bookmarks: HashMap<String, Bookmark>,
  fields: BTreeMap<(FieldDocumentPart, u32), DynamicFieldKind>,
  styles: HashMap<u16, Vec<Arc<str>>>,
  anchors: BTreeMap<u32, Vec<String>>,
  style_text: HashMap<Arc<str>, Option<Arc<str>>>,
}

impl References {
  pub(super) fn new(
    file: &DocFile,
    tree: &DocContentTree<'_>,
    bookmarks: &DocBookmarks<'_>,
    ui_language: Option<&str>,
  ) -> Self {
    let mut references = Self::default();
    for bookmark in bookmarks.bookmarks() {
      let range = bookmark.text();
      let cp = range.local_cp_range();
      references.add_bookmark(
        String::from_utf16_lossy(bookmark.name()),
        range.document_part().part(),
        cp.start.value()..cp.end.value(),
      );
    }
    let heading_names = std::cell::OnceCell::new();
    for &part in tree.parts() {
      let mut pending: Vec<_> = part.fields().map(|field| field.source()).collect();
      while let Some(source) = pending.pop() {
        if source.end.flags.contains(FieldEndFlags::LOCKED) {
          continue;
        }
        pending.extend(&source.result_fields);
        if !matches!(source.begin.field_type, STYLE_REF | PAGE_REF) {
          continue;
        }
        let Some(separator) = source.separator else {
          continue;
        };
        let instruction = super::field_text(part, source.begin.position + 1..separator.position);
        let Some(mut field) = docx::dynamic_field_kind(&instruction) else {
          continue;
        };
        match &mut field {
          DynamicFieldKind::PageRef { bookmark_name, .. } => {
            let Some(target) = references
              .bookmarks
              .get(&bookmark_name.to_ascii_lowercase())
              .filter(|target| target.part == FieldDocumentPart::Main)
            else {
              continue;
            };
            let name = &target.name;
            *bookmark_name = Arc::from(name.as_str());
            let names = references.anchors.entry(target.range.start).or_default();
            if !names.contains(name) {
              names.push(name.clone());
            }
          }
          DynamicFieldKind::StyleRef {
            style_name,
            target_style_exists,
            ..
          } => {
            let Some(styles) = &file.table.styles else {
              continue;
            };
            let headings = *heading_names.get_or_init(|| native_heading_names(ui_language));
            let mut unsupported = false;
            let index = styles.value.styles.iter().position(|style| {
              let Some(definition) = &style.definition else {
                return false;
              };
              let matches = if definition.base.style_kind == StyleKind::Paragraph {
                heading_matches(definition.base.invariant_style_id, style_name, headings)
              } else {
                None
              }
              .unwrap_or_else(|| {
                native_style_ref_name_matches(
                  &String::from_utf16_lossy(&definition.name.characters),
                  style_name,
                )
              });
              if matches && definition.base.style_kind != StyleKind::Paragraph {
                unsupported = true;
                return false;
              }
              matches
            });
            if let Some(index) = index {
              *target_style_exists = true;
              let names = references.styles.entry(index as u16).or_default();
              if !names.contains(style_name) {
                names.push(style_name.clone());
              }
            } else if unsupported {
              continue;
            }
          }
          _ => continue,
        }
        references
          .fields
          .insert((part.part(), separator.position), field);
      }
    }
    references
  }

  pub(super) fn add_bookmark(&mut self, name: String, part: FieldDocumentPart, range: Range<u32>) {
    self
      .bookmarks
      .insert(name.to_ascii_lowercase(), Bookmark { name, part, range });
  }

  pub(super) fn bookmark(&self, name: &str) -> Option<&Bookmark> {
    self.bookmarks.get(&name.to_ascii_lowercase())
  }

  pub(super) fn field(&self, part: FieldDocumentPart, cp: u32) -> Option<&DynamicFieldKind> {
    self.fields.get(&(part, cp))
  }

  // Auto-sized header frames are measured before the page-specific field
  // pass. A unique body result supplies its true width even if the cache
  // contains tracked deletions. Keep ambiguous results for pagination.
  pub(super) fn initial_text(&self, field: &DynamicFieldKind) -> Option<&str> {
    let DynamicFieldKind::StyleRef {
      style_name,
      numbering_only: false,
      ..
    } = field
    else {
      return None;
    };
    self.style_text.get(style_name)?.as_deref()
  }

  pub(in crate::docx::legacy) fn anchors(
    &self,
    range: std::ops::Range<u32>,
  ) -> std::collections::VecDeque<(u32, String)> {
    self
      .anchors
      .range(range)
      .flat_map(|(&cp, names)| names.iter().map(move |name| (cp, name.clone())))
      .collect()
  }

  pub(in crate::docx::legacy) fn bind_paragraph(&mut self, paragraph: &mut Paragraph, index: u16) {
    let Some(names) = self.styles.get(&index) else {
      return;
    };
    paragraph.style_ref_text = docx::text::paragraph_style_ref_text(&paragraph.inlines);
    paragraph.style_ref_numbering_text = paragraph.list_label.as_deref().map(Arc::from);
    for name in names {
      paragraph.style_ref_keys.push(name.clone());
      paragraph.style_ref_keys.push(Arc::from(format!(
        "{}{name}",
        docx::CUSTOM_STYLE_REF_KEY_PREFIX
      )));
      if let Some(text) = &paragraph.style_ref_text {
        self
          .style_text
          .entry(name.clone())
          .and_modify(|prior| {
            if prior.as_ref() != Some(text) {
              *prior = None;
            }
          })
          .or_insert_with(|| Some(text.clone()));
      }
    }
  }
}

// MS-DOC sti 1..9 identifies a built-in heading even when its stored name
// comes from a different Office UI. Numeric references bypass translation.
fn heading_matches(sti: u16, requested: &str, names: Option<&[&str; 9]>) -> Option<bool> {
  if !(1..=9).contains(&sti) {
    return None;
  }
  if let [level @ b'1'..=b'9'] = requested.trim().as_bytes() {
    return Some(u16::from(*level - b'0') == sti);
  }
  Some(native_style_ref_name_matches(
    names?[usize::from(sti - 1)],
    requested,
  ))
}

#[cfg(test)]
mod tests {
  use super::{FieldDocumentPart, References, heading_matches, native_heading_names};

  #[test]
  fn collapsed_bookmarks_keep_position_and_numbering_separate_from_text() {
    let main = FieldDocumentPart::Main;
    let mut references = References::default();
    references.add_bookmark("Heading".into(), main, 20..20);
    let target = references.bookmark("HEADING").unwrap();
    let result =
      |code, begin, language| target.reference_text(code, main, begin, language, Some("fr-CA"));
    assert_eq!(
      result("REF Heading \\h \u{1}", 10, None).as_deref(),
      Some("")
    );
    assert_eq!(
      result(r"REF Heading \p \h", 10, None).as_deref(),
      Some("en dessous")
    );
    assert_eq!(
      result(r"REF Heading \p", 21, None).as_deref(),
      Some("au-dessus")
    );
    assert_eq!(
      result(r"REF Heading \p", 21, Some("fr-CA")).as_deref(),
      Some("ci-dessus")
    );
    assert_eq!(
      result(r"REF Heading \p", 10, Some("en-US")).as_deref(),
      Some("below")
    );
    for code in [
      r"REF Heading \r \h",
      r"REF Heading \n",
      r"REF Heading \w \p",
    ] {
      assert_eq!(result(code, 10, None), None);
    }
    assert!(
      target
        .reference_text(
          r"REF Heading \p",
          FieldDocumentPart::Header,
          10,
          None,
          Some("en-US")
        )
        .is_none()
    );
  }

  #[test]
  fn named_binary_headings_follow_the_ui_and_numbers_remain_invariant() {
    let ko = native_heading_names(Some("ko-KR"));
    let ja = native_heading_names(Some("ja-JP"));
    assert_eq!(heading_matches(1, "見出し 1", ja), Some(true));
    assert_eq!(heading_matches(1, "見出し 1", ko), Some(false));
    assert_eq!(heading_matches(1, "제목 1", ko), Some(true));
    assert_eq!(heading_matches(2, "2", ko), Some(true));
    assert_eq!(heading_matches(1, "2", None), Some(false));
    assert_eq!(heading_matches(4094, "見出し 1", ko), None);
  }
}
