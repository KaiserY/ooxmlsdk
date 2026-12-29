use ooxmlsdk::common::SdkError;
use ooxmlsdk::parts::visio_document::VisioDocument;
use ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::MasterShortcut;
use ooxmlsdk::sdk::VisioDocumentType;
use ooxmlsdk_visio::{Ids, add_master, minimal_drawing};

const VISIO: &str = "http://schemas.microsoft.com/office/visio/2012/main";

fn contents(root: &str, shapes: &str) -> Vec<u8> {
  format!(r#"<{root} xmlns="{VISIO}"><Shapes>{shapes}</Shapes></{root}>"#).into_bytes()
}

#[test]
fn from_package_continues_after_stored_ids() -> Result<(), SdkError> {
  let mut ids = Ids::new();
  let mut package = minimal_drawing(&mut ids, "8.5", "11").unwrap();
  add_master(&mut package, &mut ids, None, "4", "3").unwrap();
  let document = package.visio_document_part().unwrap();
  let pages = document.visio_pages_part(&package).unwrap();
  let masters = document.visio_masters_part(&package).unwrap();
  pages.root_element_mut(&mut package).unwrap().page[0].id = 7;
  let root = masters.root_element_mut(&mut package).unwrap();
  root.master[0].id = 11;
  root.master_shortcut.push(MasterShortcut {
    id: 14,
    ..Default::default()
  });
  let page = pages.visio_page_parts(&package).next().unwrap();
  let master = masters.visio_master_parts(&package).next().unwrap();
  // Drawing files store deleted instances with the largest id.
  page
    .set_data(
      &mut package,
      contents(
        "PageContents",
        r#"<Shape ID="20" Type="Group"><Shapes><Shape ID="35"/></Shapes></Shape>
           <Shape ID="4294967295" Del="1"/>"#,
      ),
    )
    .unwrap();
  master
    .set_data(
      &mut package,
      contents("MasterContents", r#"<Shape ID="30"/>"#),
    )
    .unwrap();

  let mut next = Ids::from_package(&package)?;
  assert_eq!((next.page()?, next.master()?, next.shape()?), (8, 15, 36));
  assert!(!page.is_root_element_loaded(&package));
  assert!(!master.is_root_element_loaded(&package));

  master
    .set_data(
      &mut package,
      contents(
        "MasterContents",
        r#"<Shape ID="40"><Shapes><Shape ID="50"/></Shapes></Shape>"#,
      ),
    )
    .unwrap();
  assert_eq!(Ids::from_package(&package)?.shape()?, 51);

  master
    .set_data(
      &mut package,
      contents("MasterContents", r#"<Shape ID="4294967295"/>"#),
    )
    .unwrap();
  assert!(matches!(
    Ids::from_package(&package),
    Err(SdkError::CommonError(_))
  ));
  Ok(())
}

#[test]
fn from_package_starts_at_one_without_pages_or_masters() -> Result<(), SdkError> {
  let mut package = VisioDocument::create(VisioDocumentType::Drawing);
  package.add_visio_document_part().unwrap();
  let mut ids = Ids::from_package(&package)?;
  assert_eq!((ids.page()?, ids.master()?, ids.shape()?), (1, 1, 1));
  Ok(())
}
