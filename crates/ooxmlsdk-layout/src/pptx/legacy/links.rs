//! MS-PPT §2.13.14. PowerPoint click actions on text and whole shapes.
use std::borrow::Cow;
use std::collections::BTreeMap;

use olecfsdk::ppt::{
  EXTERNAL_OBJECT_LIST_CONTAINER, InteractiveInfoAtom, PptRecord, PptRecordData,
};

use crate::common;

const NEXT: &str = "ooxmlsdk-pdf:bookmark:ppt-slide-next";
const PREVIOUS: &str = "ooxmlsdk-pdf:bookmark:ppt-slide-previous";
const FIRST: &str = "ooxmlsdk-pdf:bookmark:ppt-slide-first";
const LAST: &str = "ooxmlsdk-pdf:bookmark:ppt-slide-last";

pub(super) fn hyperlinks(
  document: &PptRecord,
  shared: &olecfsdk::shared_content::OfficeSharedContent,
) -> BTreeMap<u32, String> {
  use olecfsdk::shared_content::OfficePropertySetKind;
  let entries = document
    .children()
    .iter()
    .filter(|r| r.header.record_type == EXTERNAL_OBJECT_LIST_CONTAINER)
    .flat_map(PptRecord::children)
    .filter(|r| r.header.record_type == 0x0fd7) // ExHyperlinkContainer
    .collect::<Vec<_>>();
  // PowerPoint may store the target only in DocumentSummaryInformation.
  // Its parallel list uses container order, not the sparse ExHyperlink IDs.
  if entries.is_empty() {
    return BTreeMap::new();
  }
  let summary = shared
    .property_set(OfficePropertySetKind::DocumentSummaryInformation)
    .and_then(|stream| stream.property_sets.get(1))
    .and_then(|set| set.hyperlinks().ok())
    .filter(|links| links.len() == entries.len());
  entries
    .into_iter()
    .enumerate()
    .filter_map(|(index, container)| {
      let records = container.children();
      let id = records.iter().find_map(|r| match &r.data {
        PptRecordData::ExternalHyperlinkId(atom) => Some(atom.id),
        _ => None,
      })?;
      // MS-PPT TargetAtom, distinct from the friendly name and location.
      records
        .iter()
        .find_map(|r| match &r.data {
          PptRecordData::CString(target) if r.header.instance == 1 && !target.is_empty() => {
            Some(target.as_str())
          }
          _ => None,
        })
        .or_else(|| {
          let link = summary.as_ref()?.get(index)?;
          (link.shape_id == 0 && !link.target.is_empty()).then_some(link.target.as_str())
        })
        .map(str::to_owned)
        .or_else(|| {
          records.iter().find_map(|r| match &r.data {
            // ExHyperlinkSubAddressAtom stores slide ID, number and title.
            // Only the first remains stable when a slide moves.
            PptRecordData::CString(location) if r.header.instance == 3 => {
              let (id, _) = location.split_once(',')?;
              let id = id.parse::<u32>().ok()?;
              Some(format!("ooxmlsdk-pdf:bookmark:ppt-slide-{id}"))
            }
            _ => None,
          })
        })
        .map(|url| (id, url))
    })
    .collect()
}

// A valid text action styles its range even when its target is absent.
// Ignore mouse-over actions, sounds and embedded-object verbs.
fn click(record: &PptRecord) -> Option<&InteractiveInfoAtom> {
  if record.header.record_type != 0x0ff2 || record.header.instance != 0 {
    return None;
  }
  record.children().iter().find_map(|r| match &r.data {
    PptRecordData::InteractiveInfo(info) if matches!(info.action, 3 | 4) => Some(info),
    _ => None,
  })
}

fn target<'a>(info: &InteractiveInfoAtom, targets: &'a BTreeMap<u32, String>) -> Option<&'a str> {
  // InteractiveInfoJumpEnum starts at one, LinkToEnum at zero.
  let jump = match info.action {
    3 => info.jump,
    4 if info.hyperlink_type <= 3 => info.hyperlink_type + 1,
    4 if matches!(info.hyperlink_type, 7..=10) => {
      return targets
        .get(&info.external_hyperlink_id_ref)
        .map(String::as_str);
    }
    _ => return None,
  };
  match jump {
    1 => Some(NEXT),
    2 => Some(PREVIOUS),
    3 => Some(FIRST),
    4 => Some(LAST),
    _ => None,
  }
}

pub(super) fn shape_link(shape: &PptRecord, targets: &BTreeMap<u32, String>) -> Option<String> {
  // Only a direct ClientData child owns the shape action. A Textbox
  // container can contain separate text ranges and different targets.
  shape
    .children()
    .iter()
    .filter(|r| r.header.record_type == 0xf011)
    .flat_map(PptRecord::children)
    .find_map(|r| target(click(r)?, targets))
    .map(str::to_owned)
}

pub(super) struct TextLink<'a> {
  pub(super) begin: usize,
  pub(super) end: usize,
  pub(super) url: Option<&'a str>,
}

pub(super) fn text_links<'a>(
  records: &[PptRecord],
  units: &[u16],
  targets: &'a BTreeMap<u32, String>,
) -> Vec<TextLink<'a>> {
  // A click action is followed by its half-open UTF-16 TextRange. The range
  // can span several character exceptions and paragraph marks.
  let mut links = Vec::new();
  for pair in records.windows(2) {
    let [action, anchor] = pair else { continue };
    if anchor.header.instance != 0 {
      continue;
    }
    let PptRecordData::TextInteractiveInfo(range) = &anchor.data else {
      continue;
    };
    let Some(info) = click(action) else {
      continue;
    };
    // MS-PPT §2.10.16 makes TargetAtom optional. The action still
    // styles its text range, but a friendly name is not a PDF URI.
    let url = target(info, targets);
    let begin = range.begin as usize;
    let end = range.end as usize;
    if begin < end
      && end <= units.len() + 1
      && ![begin, end]
        .iter()
        .any(|&index| matches!(units.get(index), Some(0xdc00..=0xdfff)))
    {
      links.push(TextLink { begin, end, url });
    }
  }
  links.sort_by_key(|link| link.begin);
  links
}

pub(super) fn resolve_slides(doc: &mut common::LayoutDocument<'static>, ids: Vec<u32>) {
  let anchors: Vec<_> = ids
    .into_iter()
    .enumerate()
    .map(|(page_index, id)| common::AnchorPage {
      name: Cow::Owned(format!("ppt-slide-{id}")),
      page_index,
      section_index: 0,
      section_page_index: page_index,
      physical_page_number: page_index + 1,
      virtual_page_number: page_index + 1,
    })
    .collect();
  for (page, slide) in doc.pages.iter_mut().enumerate() {
    resolve_slide_jumps(&mut slide.items, page, &anchors);
  }
  doc.anchor_pages = anchors;
}

// Relative actions on shared master shapes are relative to the displaying
// slide. Resolve them after hidden slides have been filtered. The PDF page
// selection can then remap each internal bookmark as usual.
fn resolve_slide_jumps(
  items: &mut [common::DisplayItem<'static>],
  page: usize,
  slides: &[common::AnchorPage<'_>],
) {
  for item in items {
    let url = match item {
      common::DisplayItem::LinkArea(link) => Some(&mut link.target),
      common::DisplayItem::Text(text) => text.hyperlink_url.as_mut(),
      common::DisplayItem::Image(image) => image.hyperlink_url.as_mut(),
      common::DisplayItem::Group(group) => {
        resolve_slide_jumps(&mut group.items, page, slides);
        continue;
      }
      _ => continue,
    };
    let Some(url) = url else { continue };
    let dest = match url.as_ref() {
      NEXT => slides.get(page + 1),
      PREVIOUS => page.checked_sub(1).and_then(|i| slides.get(i)),
      FIRST => slides.first(),
      LAST => slides.last(),
      _ => continue,
    };
    if let Some(dest) = dest {
      *url = Cow::Owned(format!("ooxmlsdk-pdf:bookmark:{}", dest.name));
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn slide_jump_on_a_repeated_master_resolves_at_the_displaying_page() {
    let master = common::DisplayPage {
      items: vec![common::DisplayItem::LinkArea(common::LinkArea {
        bounds: Default::default(),
        target: Cow::Borrowed(NEXT),
      })],
      ..Default::default()
    };
    let mut doc = common::LayoutDocument {
      pages: vec![master; 3],
      ..Default::default()
    };
    resolve_slides(&mut doc, vec![260, 513, 258]);
    let targets = doc
      .pages
      .iter()
      .map(|slide| {
        let common::DisplayItem::LinkArea(link) = &slide.items[0] else {
          panic!()
        };
        link.target.as_ref()
      })
      .collect::<Vec<_>>();
    // The final jump has no matching anchor and is omitted on export.
    assert_eq!(
      targets,
      [
        "ooxmlsdk-pdf:bookmark:ppt-slide-513",
        "ooxmlsdk-pdf:bookmark:ppt-slide-258",
        NEXT
      ]
    );
    assert_eq!(doc.anchor_pages[1].name, "ppt-slide-513");
    assert_eq!(doc.anchor_pages[1].page_index, 1);
  }
}
