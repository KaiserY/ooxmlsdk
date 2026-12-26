#![cfg(feature = "parts")]

use std::io::Cursor;

use ooxmlsdk::parts::vba_project_part::VbaProjectPart;
use ooxmlsdk::parts::visio_comments_part::VisioCommentsPart;
use ooxmlsdk::parts::visio_connections_part::VisioConnectionsPart;
use ooxmlsdk::parts::visio_document::VisioDocument;
use ooxmlsdk::parts::visio_extensions_part::VisioExtensionsPart;
use ooxmlsdk::parts::visio_master_part::VisioMasterPart;
use ooxmlsdk::parts::visio_masters_part::VisioMastersPart;
use ooxmlsdk::parts::visio_page_part::VisioPagePart;
use ooxmlsdk::parts::visio_pages_part::VisioPagesPart;
use ooxmlsdk::parts::visio_recordsets_part::VisioRecordsetsPart;
use ooxmlsdk::sdk::{SdkPart, VisioDocumentType};

const VBA_BYTES: &[u8] = b"not a real vba project";
const PAGES_RELATIONSHIP: &str = "http://schemas.microsoft.com/visio/2010/relationships/pages";
const VBA_RELATIONSHIP: &str = "http://schemas.microsoft.com/office/2006/relationships/vbaProject";

fn round_trip(kind: VisioDocumentType) {
  let with_vba = matches!(
    kind,
    VisioDocumentType::MacroEnabledDrawing
      | VisioDocumentType::MacroEnabledStencil
      | VisioDocumentType::MacroEnabledTemplate
  );
  let mut document = VisioDocument::create(kind);
  let main = document.add_visio_document_part().expect("add main part");
  assert_eq!(main.content_type(&document), Some(kind.content_type()));
  if with_vba {
    let main = document
      .visio_document_part()
      .expect("main part on a new package");
    let vba = main
      .add_new_part_auto_id::<_, VbaProjectPart>(&mut document)
      .expect("add vba project");
    vba
      .set_data(&mut document, VBA_BYTES.to_vec())
      .expect("store vba bytes");
  }

  assert_eq!(document.document_type(), kind);
  assert_eq!(document.document_type().content_type(), kind.content_type());

  let bytes = document.to_package_bytes().expect("save package");
  let opened = VisioDocument::new(Cursor::new(bytes)).expect("open package");
  assert_eq!(opened.document_type(), kind);
  assert_eq!(opened.document_type().content_type(), kind.content_type());

  let main = opened.visio_document_part().expect("main part after open");
  assert!(
    main
      .child_part_by_relationship_type::<_, VisioPagesPart>(&opened, PAGES_RELATIONSHIP)
      .is_none(),
    "{kind:?} opens with no pages part"
  );

  let vba = main.child_part_by_relationship_type::<_, VbaProjectPart>(&opened, VBA_RELATIONSHIP);
  if with_vba {
    let vba = vba.expect("vba part");
    let mut stored = Vec::new();
    vba
      .write_data_to(&opened, &mut stored)
      .expect("read vba bytes");
    assert_eq!(stored, VBA_BYTES);
  } else {
    assert!(vba.is_none());
  }
}

fn paths<'a, T: SdkPart>(document: &'a VisioDocument, parts: &[T]) -> Vec<&'a str> {
  parts
    .iter()
    .map(|part| part.path(document).expect("part path"))
    .collect()
}

/// The parts sit where drawing files have them. The first page shares the master
/// that the masters part lists, and the second page adds its own.
fn assert_visio_locations(document: &VisioDocument) {
  let main = document.visio_document_part().expect("main part");
  let pages = main.visio_pages_part(document).expect("pages part");
  let masters = main.visio_masters_part(document).expect("masters part");
  let page_parts: Vec<_> = pages.visio_page_parts(document).collect();
  let master_parts: Vec<_> = masters.visio_master_parts(document).collect();
  let linked: Vec<_> = page_parts[0].visio_master_parts(document).collect();

  assert_eq!(pages.path(document), Some("visio/pages/pages.xml"));
  assert_eq!(
    paths(document, &page_parts),
    ["visio/pages/page1.xml", "visio/pages/page2.xml"]
  );
  assert_eq!(masters.path(document), Some("visio/masters/masters.xml"));
  assert_eq!(
    paths(document, &master_parts),
    ["visio/masters/master1.xml"]
  );
  assert_eq!(paths(document, &linked), ["visio/masters/master1.xml"]);
  let added: Vec<_> = page_parts[1].visio_master_parts(document).collect();
  assert_eq!(paths(document, &added), ["visio/masters/master2.xml"]);

  let comments = main.visio_comments_part(document).expect("comments part");
  assert_eq!(comments.path(document), Some("visio/comments.xml"));
  let extensions = main
    .visio_extensions_part(document)
    .expect("extensions part");
  assert_eq!(extensions.path(document), Some("visio/extensions.xml"));
  let connections = main
    .visio_connections_part(document)
    .expect("connections part");
  assert_eq!(
    connections.path(document),
    Some("visio/data/connections.xml")
  );
  let recordsets = main
    .visio_recordsets_part(document)
    .expect("recordsets part");
  assert_eq!(recordsets.path(document), Some("visio/data/recordsets.xml"));
}

#[test]
fn new_parts_take_the_locations_of_drawing_files() {
  let mut document = VisioDocument::create(VisioDocumentType::Drawing);
  document.add_visio_document_part().expect("add main part");
  let main = document.visio_document_part().expect("main part");
  let pages = main
    .add_new_part_auto_id::<_, VisioPagesPart>(&mut document)
    .expect("add pages");
  let page = pages
    .add_new_part_auto_id::<_, VisioPagePart>(&mut document)
    .expect("add first page");
  let second_page = pages
    .add_new_part_auto_id::<_, VisioPagePart>(&mut document)
    .expect("add second page");
  let masters = main
    .add_new_part_auto_id::<_, VisioMastersPart>(&mut document)
    .expect("add masters");
  let master = masters
    .add_new_part_auto_id::<_, VisioMasterPart>(&mut document)
    .expect("add master");
  page
    .add_part(&mut document, master)
    .expect("link the master from the page");
  second_page
    .add_new_part_auto_id::<_, VisioMasterPart>(&mut document)
    .expect("add a master from the page");
  main
    .add_new_part_auto_id::<_, VisioCommentsPart>(&mut document)
    .expect("add comments");
  main
    .add_new_part_auto_id::<_, VisioExtensionsPart>(&mut document)
    .expect("add extensions");
  main
    .add_new_part_auto_id::<_, VisioConnectionsPart>(&mut document)
    .expect("add connections");
  main
    .add_new_part_auto_id::<_, VisioRecordsetsPart>(&mut document)
    .expect("add recordsets");
  assert_visio_locations(&document);

  let bytes = document.to_package_bytes().expect("save package");
  let opened = VisioDocument::new(Cursor::new(bytes)).expect("open package");
  assert_visio_locations(&opened);
}

#[test]
fn six_content_types_round_trip_without_pages() {
  for kind in [
    VisioDocumentType::Drawing,
    VisioDocumentType::MacroEnabledDrawing,
    VisioDocumentType::Stencil,
    VisioDocumentType::MacroEnabledStencil,
    VisioDocumentType::Template,
    VisioDocumentType::MacroEnabledTemplate,
  ] {
    round_trip(kind);
  }
}
