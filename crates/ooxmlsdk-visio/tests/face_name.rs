use ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::{FaceName, VisioDocument};
use ooxmlsdk::sdk::SdkType;
use ooxmlsdk_visio::{Ids, add_color, add_face_name, minimal_drawing};

const NAMESPACE: &str = "http://schemas.microsoft.com/office/visio/2012/main";

/// Store one `FaceName`, edit another table through the package API, and
/// return the faces read back from the rewritten document part.
fn faces_after_edit(face_name: &str) -> Vec<FaceName> {
  let mut package = minimal_drawing(&mut Ids::new()).unwrap();
  let part = package.visio_document_part().unwrap();
  let xml = format!(
    r#"<VisioDocument xmlns="{NAMESPACE}"><FaceNames>{face_name}</FaceNames></VisioDocument>"#
  );
  part.set_data(&mut package, xml.into_bytes()).unwrap();

  add_color(&mut package, 2, "#FF0000").unwrap();

  let part = package.visio_document_part().unwrap();
  let mut bytes = Vec::new();
  part.write_data_to(&package, &mut bytes).unwrap();
  let drawing = VisioDocument::from_bytes(&bytes).unwrap();
  assert_eq!(drawing.colors.unwrap().color_entry.len(), 1);
  drawing.face_names.unwrap().face_name
}

#[test]
fn name_u_face_keeps_its_attributes() {
  let faces = faces_after_edit(
    r#"<FaceName NameU="Calibri" UnicodeRanges="-536870145 1073786111 1 0" CharSets="536871327 0" Panos="2 15" Panose="2 15 5 2 2 2 4 3 2 4" Flags="261"/>"#,
  );
  assert_eq!(
    faces,
    [FaceName {
      name_u: Some("Calibri".to_string()),
      unicode_ranges: Some("-536870145 1073786111 1 0".to_string()),
      char_sets: Some("536871327 0".to_string()),
      panos: Some("2 15".to_string()),
      panose: Some("2 15 5 2 2 2 4 3 2 4".to_string()),
      flags: Some(261),
      ..Default::default()
    }]
  );
}

#[test]
fn face_with_only_id_and_name_still_opens() {
  let faces = faces_after_edit(r#"<FaceName ID="3" Name="Calibri"/>"#);
  assert_eq!(
    faces,
    [FaceName {
      id: Some(3),
      name: Some("Calibri".to_string()),
      ..Default::default()
    }]
  );
}

#[test]
fn added_face_follows_the_faces_of_an_existing_drawing() {
  let mut package = minimal_drawing(&mut Ids::new()).unwrap();
  let part = package.visio_document_part().unwrap();
  let xml = format!(
    r#"<VisioDocument xmlns="{NAMESPACE}"><FaceNames><FaceName NameU="Arial"/></FaceNames></VisioDocument>"#
  );
  part.set_data(&mut package, xml.into_bytes()).unwrap();

  add_face_name(&mut package, 3, "Calibri").unwrap();

  let part = package.visio_document_part().unwrap();
  let mut bytes = Vec::new();
  part.write_data_to(&package, &mut bytes).unwrap();
  let faces = VisioDocument::from_bytes(&bytes)
    .unwrap()
    .face_names
    .unwrap()
    .face_name;
  let names = faces
    .iter()
    .map(|face| (face.id, face.name_u.as_deref()))
    .collect::<Vec<_>>();
  assert_eq!(names, [(None, Some("Arial")), (Some(3), Some("Calibri"))]);
}
