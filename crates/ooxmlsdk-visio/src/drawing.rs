use ooxmlsdk::common::SdkError;
use ooxmlsdk::parts::visio_document::VisioDocument as VisioPackage;
use ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::{
  PageContents, Shape, Shapes, VisioDocument,
};
use ooxmlsdk::sdk::{SdkType, VisioDocumentType};

use crate::cells::{GeometryRow, append_geometry_row, height, width, write_direct_cell};
use crate::ids::Ids;
use crate::package::add_page_with;

/// One drawing page of `page_width` by `page_height` and one shape. The shape
/// stores `PinX`, `Width`, `Height` and a Geometry line. Ids come from `ids`.
pub fn minimal_drawing(
  ids: &mut Ids,
  page_width: &str,
  page_height: &str,
) -> Result<VisioPackage, SdkError> {
  let mut package = VisioPackage::create(VisioDocumentType::Drawing);
  package.add_visio_document_part()?;
  let document_part = package.visio_document_part()?;
  // Apache POI's XDGF reader requires this element even with default settings.
  let document = VisioDocument {
    document_settings: Some(Default::default()),
    ..Default::default()
  };
  document_part.set_data(&mut package, document.to_xml()?.into_bytes())?;

  let mut next = ids.clone();
  let mut shape = Shape {
    id: next.shape()?,
    ..Default::default()
  };
  write_direct_cell(&mut shape, "PinX", "1", Some("Width*0.5"));
  width(&mut shape, "2");
  height(&mut shape, "2");
  for row in [
    GeometryRow::MoveTo {
      x: "0".to_string(),
      y: "0".to_string(),
    },
    GeometryRow::LineTo {
      x: "1".to_string(),
      y: "2".to_string(),
    },
  ] {
    append_geometry_row(&mut shape, None, &row);
  }
  let contents = PageContents {
    shapes: Some(Shapes { shape: vec![shape] }),
    ..Default::default()
  };
  add_page_with(
    &mut package,
    &mut next,
    Some("Page-1"),
    page_width,
    page_height,
    contents,
  )?;
  *ids = next;
  Ok(package)
}
