use std::io::Cursor;

use ooxmlsdk::parts::visio_page_part::VisioPagePart;
use ooxmlsdk::parts::visio_pages_part::VisioPagesPart;
use ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::{
  PageChoice, PageContents, Pages, ShapeChoice,
};
use ooxmlsdk::sdk::{SdkPart, SdkType};
use ooxmlsdk_visio::{
  Ids, geometry_rows, minimal_drawing, read_direct_cell, read_page_direct_cell, shape_by_id,
};

const PAGES: &str = "http://schemas.microsoft.com/visio/2010/relationships/pages";
const PAGE: &str = "http://schemas.microsoft.com/visio/2010/relationships/page";

#[test]
fn ids_increase_inside_each_sequence() -> Result<(), ooxmlsdk::common::SdkError> {
  let mut ids = Ids::new();
  assert_eq!((ids.page()?, ids.page()?, ids.page()?), (1, 2, 3));
  assert_eq!((ids.master()?, ids.master()?), (1, 2));
  assert_eq!((ids.shape()?, ids.shape()?), (1, 2));
  Ok(())
}

#[test]
fn minimal_drawing_round_trip_keeps_pin_and_line() {
  let mut ids = Ids::new();
  let package = minimal_drawing(&mut ids, "8.5", "11").expect("build drawing");
  let bytes = package.to_package_bytes().expect("save drawing");
  let opened =
    ooxmlsdk::parts::visio_document::VisioDocument::new(Cursor::new(bytes)).expect("open drawing");
  let document = opened.visio_document_part().expect("document part");
  let root = document.root_element(&opened).expect("document XML");
  assert!(root.document_settings.is_some());
  let pages_part = document
    .child_part_by_relationship_type::<_, VisioPagesPart>(&opened, PAGES)
    .expect("pages part");
  let mut pages_bytes = Vec::new();
  pages_part
    .write_data_to(&opened, &mut pages_bytes)
    .expect("read pages");
  let pages = Pages::from_bytes(&pages_bytes).expect("parse pages");
  assert_eq!(pages.page.len(), 1);
  assert_eq!(pages.page[0].id, 1);
  let sheet = pages.page[0]
    .page_choice
    .iter()
    .find_map(|choice| match choice {
      PageChoice::PageSheet(sheet) => Some(sheet),
      _ => None,
    })
    .expect("page sheet");
  for (name, value) in [("PageWidth", "8.5"), ("PageHeight", "11")] {
    let cell = read_page_direct_cell(sheet, name).expect(name);
    assert_eq!(cell.value, Some(value));
  }

  let page_part = pages_part
    .child_part_by_relationship_type::<_, VisioPagePart>(&opened, PAGE)
    .expect("page part");
  let mut page_bytes = Vec::new();
  page_part
    .write_data_to(&opened, &mut page_bytes)
    .expect("read page");
  let contents = PageContents::from_bytes(&page_bytes).expect("parse page");

  let mut document_bytes = Vec::new();
  document
    .write_data_to(&opened, &mut document_bytes)
    .expect("read document");
  for bytes in [&document_bytes, &pages_bytes, &page_bytes] {
    let xml = std::str::from_utf8(bytes).expect("UTF-8");
    assert!(!xml.contains("<visio:"), "prefixed element in {xml}");
    assert!(!xml.contains("xmlns:visio"), "unused declaration in {xml}");
  }
  // `r:id` on `Rel` keeps its declaration.
  assert!(String::from_utf8_lossy(&pages_bytes).contains(" xmlns:r="));
  let shapes = contents.shapes.as_ref().expect("shapes");
  let shape = shape_by_id(shapes, 1).expect("shape");
  let pin = shape
    .shape_choice
    .iter()
    .find_map(|choice| match choice {
      ShapeChoice::Cell(cell) if cell.n == "PinX" => Some(cell),
      _ => None,
    })
    .expect("PinX");
  assert_eq!(pin.v.as_deref(), Some("1"));
  assert_eq!(pin.f.as_deref(), Some("Width*0.5"));
  // The box that `PinX` and the line refer to.
  for name in ["Width", "Height"] {
    let cell = read_direct_cell(shape, name).expect(name);
    assert_eq!(cell.value, Some("2"));
  }
  let rows = geometry_rows(shape, None);
  let kinds: Vec<_> = rows.iter().map(|row| row.kind.as_deref()).collect();
  assert_eq!(kinds, [Some("MoveTo"), Some("LineTo")]);
  let point = |x: &str, y: &str| {
    [("X", x), ("Y", y)].map(|(name, value)| (name.to_string(), Some(value.to_string())))
  };
  assert_eq!(rows[0].cells, point("0", "0"));
  assert_eq!(rows[1].cells, point("1", "2"));
  let sections: Vec<_> = shape
    .shape_choice
    .iter()
    .filter_map(|choice| match choice {
      ShapeChoice::Section(section) => Some((section.n.as_str(), section.ix)),
      _ => None,
    })
    .collect();
  assert_eq!(sections, [("Geometry", Some(0))]);
}
