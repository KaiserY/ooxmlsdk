use std::io::Cursor;

use ooxmlsdk::parts::visio_document::VisioDocument;
use ooxmlsdk::simple_type::BooleanValue;
use ooxmlsdk_visio::{
  AuthorRecord, CommentRecord, Ids, add_author, add_color, add_comment, add_master, add_page,
  list_authors, list_comments, minimal_drawing,
};

fn author(id: u32) -> AuthorRecord {
  AuthorRecord {
    id,
    name: None,
    initials: None,
    sip: None,
    smtp: None,
    resolution_id: None,
  }
}

fn comment(id: u32) -> CommentRecord {
  CommentRecord {
    author_id: 1,
    page_id: 1,
    comment_id: id,
    date: "2026-01-01T00:00:00".to_string(),
    text: None,
    shape_id: None,
    edit_date: None,
    done: None,
    auto_comment_type: None,
  }
}

#[test]
fn add_helpers_keep_edits_made_through_typed_roots() {
  let mut ids = Ids::new();
  let mut package = minimal_drawing(&mut ids, "8.5", "11").unwrap();
  add_master(&mut package, &mut ids, Some("First"), "4", "3").unwrap();
  add_author(&mut package, author(1)).unwrap();
  add_comment(&mut package, comment(1)).unwrap();

  let document = package.visio_document_part().unwrap();
  let pages = document.visio_pages_part(&package).unwrap();
  let masters = document.visio_masters_part(&package).unwrap();
  let comments = document.visio_comments_part(&package).unwrap();
  document.root_element_mut(&mut package).unwrap().key = Some("kept".to_string());
  pages.root_element_mut(&mut package).unwrap().page[0].name = Some("Renamed".to_string());
  masters.root_element_mut(&mut package).unwrap().master[0].name = Some("Renamed".to_string());
  comments
    .root_element_mut(&mut package)
    .unwrap()
    .show_comment_tags = Some(BooleanValue::One);

  add_color(&mut package, 1, "#000000").unwrap();
  add_page(&mut package, &mut ids, Some("Second"), "8", "10").unwrap();
  add_master(&mut package, &mut ids, Some("Second"), "4", "3").unwrap();
  add_author(&mut package, author(2)).unwrap();
  add_comment(&mut package, comment(2)).unwrap();
  assert_eq!(list_authors(&package).unwrap().len(), 2);
  assert_eq!(list_comments(&package).unwrap().len(), 2);

  let saved = package.to_package_bytes().unwrap();
  let opened = VisioDocument::new(Cursor::new(saved)).unwrap();
  let document = opened.visio_document_part().unwrap();
  let drawing = document.root_element(&opened).unwrap();
  assert_eq!(drawing.key.as_deref(), Some("kept"));
  assert_eq!(drawing.colors.as_ref().unwrap().color_entry.len(), 1);

  let pages = document.visio_pages_part(&opened).unwrap();
  let names: Vec<_> = pages
    .root_element(&opened)
    .unwrap()
    .page
    .iter()
    .map(|page| page.name.as_deref())
    .collect();
  assert_eq!(names, [Some("Renamed"), Some("Second")]);
  let masters = document.visio_masters_part(&opened).unwrap();
  let names: Vec<_> = masters
    .root_element(&opened)
    .unwrap()
    .master
    .iter()
    .map(|master| master.name.as_deref())
    .collect();
  assert_eq!(names, [Some("Renamed"), Some("Second")]);
  let comments = document.visio_comments_part(&opened).unwrap();
  assert_eq!(
    comments.root_element(&opened).unwrap().show_comment_tags,
    Some(BooleanValue::One)
  );
}
