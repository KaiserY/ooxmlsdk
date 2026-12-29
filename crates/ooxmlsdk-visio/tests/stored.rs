use std::io::Cursor;

use ooxmlsdk::parts::visio_document::VisioDocument as VisioPackage;
use ooxmlsdk::parts::visio_master_part::VisioMasterPart;
use ooxmlsdk::parts::visio_masters_part::VisioMastersPart;
use ooxmlsdk::parts::visio_page_part::VisioPagePart;
use ooxmlsdk::parts::visio_pages_part::VisioPagesPart;
use ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::{
  FaceName, MasterChoice, MasterContents, Masters, PageContents, Shapes, VisioDocument,
};
use ooxmlsdk::sdk::{SdkPart, SdkType};
use ooxmlsdk_visio::{
  CellAddress, Ids, MasterShapes, RowAddress, SectionAddress, StyleSlot, add_color, add_face_name,
  add_master, add_style, append_shape, append_tab, effective_cell, master_shape, minimal_drawing,
  read_direct_cell, read_document_direct_cell, read_document_section_cell, read_page_direct_cell,
  read_section_cell, read_style_section_cell, set_master_instance, shape_by_id, shape_by_id_mut,
  write_actions, write_connection, write_control, write_direct_cell, write_document_direct_cell,
  write_document_section_cell, write_style_section_cell, write_user,
};

const PAGES: &str = "http://schemas.microsoft.com/visio/2010/relationships/pages";
const PAGE: &str = "http://schemas.microsoft.com/visio/2010/relationships/page";
const MASTERS: &str = "http://schemas.microsoft.com/visio/2010/relationships/masters";
const MASTER: &str = "http://schemas.microsoft.com/visio/2010/relationships/master";

fn part_bytes(part: &impl SdkPart, package: &impl ooxmlsdk::sdk::SdkPackage) -> Vec<u8> {
  let mut bytes = Vec::new();
  part.write_data_to(package, &mut bytes).unwrap();
  bytes
}

#[test]
fn master_value_fills_a_missing_instance_cell() {
  let mut ids = Ids::new();
  let mut package = minimal_drawing(&mut ids, "8.5", "11").unwrap();
  let master_id = add_master(&mut package, &mut ids, Some("Box"), "4", "3").unwrap();

  let document = package.visio_document_part().unwrap();
  let masters_part = document
    .child_part_by_relationship_type::<_, VisioMastersPart>(&package, MASTERS)
    .unwrap();
  let master_part = masters_part
    .child_part_by_relationship_type::<_, VisioMasterPart>(&package, MASTER)
    .unwrap();
  let mut master_contents = MasterContents::default();
  let shapes = master_contents.shapes.get_or_insert_with(Shapes::default);
  let master_shape_id = append_shape(shapes, &mut ids).unwrap();
  write_user(
    shape_by_id_mut(shapes, master_shape_id).unwrap(),
    "Cost",
    &[("Value", "12"), ("Prompt", "ask")],
  );
  master_part
    .set_data(&mut package, master_contents.to_xml().unwrap().into_bytes())
    .unwrap();

  let pages_part = document
    .child_part_by_relationship_type::<_, VisioPagesPart>(&package, PAGES)
    .unwrap();
  let page_parts: Vec<_> = pages_part
    .child_related_parts_by_relationship_type::<_, VisioPagePart>(&package, PAGE)
    .map(|related| related.part().clone())
    .collect();
  let page_part = page_parts
    .into_iter()
    .find(|part| {
      PageContents::from_bytes(&part_bytes(part, &package))
        .ok()
        .and_then(|contents| contents.shapes)
        .is_some()
    })
    .unwrap();
  let mut page = PageContents::from_bytes(&part_bytes(&page_part, &package)).unwrap();
  let shapes = page.shapes.as_mut().unwrap();
  let instance_id = append_shape(shapes, &mut ids).unwrap();
  set_master_instance(shape_by_id_mut(shapes, instance_id).unwrap(), master_id);
  page_part
    .set_data(&mut package, page.to_xml().unwrap().into_bytes())
    .unwrap();

  let saved = package.to_package_bytes().unwrap();
  let opened = ooxmlsdk::parts::visio_document::VisioDocument::new(Cursor::new(saved)).unwrap();
  let document = opened.visio_document_part().unwrap();
  let masters_part = document
    .child_part_by_relationship_type::<_, VisioMastersPart>(&opened, MASTERS)
    .unwrap();
  let master_part = masters_part
    .child_part_by_relationship_type::<_, VisioMasterPart>(&opened, MASTER)
    .unwrap();
  let master_contents = MasterContents::from_bytes(&part_bytes(&master_part, &opened)).unwrap();
  // Drawing files give every master a page sheet with its size.
  let listed = Masters::from_bytes(&part_bytes(&masters_part, &opened)).unwrap();
  let sheet = listed.master[0]
    .master_choice
    .iter()
    .find_map(|choice| match choice {
      MasterChoice::PageSheet(sheet) => Some(sheet),
      _ => None,
    })
    .expect("master page sheet");
  for (name, value) in [("PageWidth", "4"), ("PageHeight", "3")] {
    let cell = read_page_direct_cell(sheet, name).expect(name);
    assert_eq!(cell.value, Some(value));
  }
  let pages_part = document
    .child_part_by_relationship_type::<_, VisioPagesPart>(&opened, PAGES)
    .unwrap();
  let page_parts: Vec<_> = pages_part
    .child_related_parts_by_relationship_type::<_, VisioPagePart>(&opened, PAGE)
    .map(|related| related.part().clone())
    .collect();
  let page = page_parts
    .iter()
    .find_map(|part| {
      let contents = PageContents::from_bytes(&part_bytes(part, &opened)).unwrap();
      contents
        .shapes
        .as_ref()?
        .shape
        .iter()
        .any(|shape| shape.id == instance_id)
        .then_some(contents)
    })
    .unwrap();
  let instance = shape_by_id(page.shapes.as_ref().unwrap(), instance_id).unwrap();
  let masters = [MasterShapes {
    id: master_id,
    shapes: master_contents.shapes.as_ref().unwrap(),
  }];
  let inherited = master_shape(page.shapes.as_ref().unwrap(), instance_id, &masters);
  assert_eq!(inherited.unwrap().id, master_shape_id);
  let address = CellAddress::Section {
    section: SectionAddress {
      name: "User",
      index: None,
    },
    row: Some(RowAddress {
      index: None,
      name: Some("Cost"),
    }),
    cell: "Value",
  };
  let value = effective_cell(instance, inherited, None, address)
    .unwrap()
    .value;
  assert_eq!(value, Some("12"));
}

#[test]
fn sections_styles_document_fonts_and_colors_round_trip() {
  let mut shape = ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::Shape {
    id: 1,
    ..Default::default()
  };
  write_user(&mut shape, "Cost", &[("Value", "12")]);
  write_actions(&mut shape, "Go", &[("Menu", "Go"), ("Action", "1")]);
  write_connection(&mut shape, "C1", &[("X", "0"), ("Y", "1")]);
  write_control(&mut shape, "Handle", &[("X", "0.5")]);
  let tab_ix = append_tab(&mut shape, "0.5", "1");
  let page = PageContents::from_bytes(
    PageContents {
      shapes: Some(Shapes { shape: vec![shape] }),
      ..Default::default()
    }
    .to_xml()
    .unwrap()
    .as_bytes(),
  )
  .unwrap();
  let shape = shape_by_id(page.shapes.as_ref().unwrap(), 1).unwrap();
  assert_eq!(
    read_section_cell(
      shape,
      SectionAddress {
        name: "User",
        index: None
      },
      Some(RowAddress {
        index: None,
        name: Some("Cost")
      }),
      "Value"
    )
    .unwrap()
    .value,
    Some("12")
  );
  assert_eq!(
    read_section_cell(
      shape,
      SectionAddress {
        name: "Actions",
        index: None
      },
      Some(RowAddress {
        index: None,
        name: Some("Go")
      }),
      "Menu"
    )
    .unwrap()
    .value,
    Some("Go")
  );
  assert_eq!(
    read_section_cell(
      shape,
      SectionAddress {
        name: "Connection",
        index: None
      },
      Some(RowAddress {
        index: None,
        name: Some("C1")
      }),
      "Y"
    )
    .unwrap()
    .value,
    Some("1")
  );
  // A named row has no `IX`.
  for name in ["Actions", "Connection", "Control"] {
    let section = shape.shape_choice.iter().find_map(|choice| match choice {
      ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::ShapeChoice::Section(
        section,
      ) if section.n == name => Some(section),
      _ => None,
    });
    let rows: Vec<_> = section
      .unwrap()
      .section_choice
      .iter()
      .filter_map(|item| {
        match item {
        ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::SectionChoice::RowUnion(
          row,
        ) => Some((row.n.is_some(), row.ix)),
        _ => None,
      }
      })
      .collect();
    assert_eq!(rows, [(true, None)], "{name}");
  }
  let tabs = shape.shape_choice.iter().find_map(|choice| match choice {
    ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::ShapeChoice::Section(
      section,
    ) if section.n == "Tabs" => Some(section),
    _ => None,
  });
  let tab = tabs
    .unwrap()
    .section_choice
    .iter()
    .find_map(|item| {
      let ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::SectionChoice::RowUnion(
        row,
      ) = item
      else {
        return None;
      };
      row.row_union_choice.iter().find_map(|choice| {
        let ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::RowUnionChoice::Tab(
          tab,
        ) = choice
        else {
          return None;
        };
        (tab.ix == Some(tab_ix)).then_some(tab)
      })
    })
    .unwrap();
  assert_eq!(
    tab
      .cell
      .iter()
      .find(|cell| cell.n == "Position")
      .unwrap()
      .v
      .as_deref(),
    Some("0.5")
  );

  let mut ids = Ids::new();
  let mut package = minimal_drawing(&mut ids, "8.5", "11").unwrap();
  add_style(&mut package, 4, Some("Thin")).unwrap();
  add_face_name(&mut package, 3, "Calibri").unwrap();
  add_color(&mut package, 2, "#FF0000").unwrap();

  let document = package.visio_document_part().unwrap();
  let mut drawing = VisioDocument::from_bytes(&part_bytes(&document, &package)).unwrap();
  let style = drawing
    .style_sheets
    .as_mut()
    .unwrap()
    .style_sheet
    .iter_mut()
    .find(|style| style.id == 4)
    .unwrap();
  write_style_section_cell(
    style,
    SectionAddress {
      name: "Line",
      index: None,
    },
    None,
    "LineColor",
    "2",
    Some("THEMEVAL()"),
  );
  let sheet = drawing.document_sheet.get_or_insert_with(Default::default);
  write_document_direct_cell(sheet, "OutputFormat", "1", None);
  write_document_section_cell(
    sheet,
    SectionAddress {
      name: "User",
      index: None,
    },
    Some(RowAddress {
      index: None,
      name: Some("Doc"),
    }),
    "Value",
    "yes",
    None,
  );
  document
    .set_data(&mut package, drawing.to_xml().unwrap().into_bytes())
    .unwrap();

  let saved = package.to_package_bytes().unwrap();
  let opened = ooxmlsdk::parts::visio_document::VisioDocument::new(Cursor::new(saved)).unwrap();
  let document = opened.visio_document_part().unwrap();
  let drawing = VisioDocument::from_bytes(&part_bytes(&document, &opened)).unwrap();
  let style = drawing
    .style_sheets
    .as_ref()
    .unwrap()
    .style_sheet
    .iter()
    .find(|style| style.id == 4)
    .unwrap();
  assert_eq!(
    read_style_section_cell(
      style,
      SectionAddress {
        name: "Line",
        index: None
      },
      None,
      "LineColor"
    )
    .unwrap()
    .formula,
    Some("THEMEVAL()")
  );
  let instance = ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::Shape {
    id: 1,
    line_style: Some(4),
    ..Default::default()
  };
  assert_eq!(
    effective_cell(
      &instance,
      None,
      Some((StyleSlot::Line, std::slice::from_ref(style))),
      CellAddress::Section {
        section: SectionAddress {
          name: "Line",
          index: None
        },
        row: None,
        cell: "LineColor"
      }
    )
    .unwrap()
    .value,
    Some("2")
  );
  let sheet = drawing.document_sheet.as_ref().unwrap();
  assert_eq!(
    read_document_direct_cell(sheet, "OutputFormat")
      .unwrap()
      .value,
    Some("1")
  );
  assert_eq!(
    read_document_section_cell(
      sheet,
      SectionAddress {
        name: "User",
        index: None
      },
      Some(RowAddress {
        index: None,
        name: Some("Doc")
      }),
      "Value"
    )
    .unwrap()
    .value,
    Some("yes")
  );
  let face = &drawing.face_names.as_ref().unwrap().face_name[0];
  assert_eq!(face.id, Some(3));
  assert_eq!(face.name.as_deref(), Some("Calibri"));
  assert_eq!(face.name_u.as_deref(), Some("Calibri"));
  assert_eq!(
    drawing.colors.as_ref().unwrap().color_entry[0].rgb,
    "#FF0000"
  );
}

/// Some values, such as multi-line ones, are stored as text without `V`.
/// The `ID`, `Name` and `NameU` of each stored font.
fn stored_faces(package: &VisioPackage) -> Vec<(Option<u32>, Option<String>, Option<String>)> {
  let document = package.visio_document_part().unwrap();
  VisioDocument::from_bytes(&part_bytes(&document, package))
    .unwrap()
    .face_names
    .unwrap()
    .face_name
    .into_iter()
    .map(|face| (face.id, face.name, face.name_u))
    .collect()
}

// Drawing files give every font a `NameU`. Some tables have no `ID` or `Name`.
#[test]
fn an_added_font_has_name_u() {
  let calibri = Some("Calibri".to_string());
  let arial = Some("Arial".to_string());
  let mut package = minimal_drawing(&mut Ids::new(), "8.5", "11").unwrap();
  add_face_name(&mut package, 1, "Calibri").unwrap();
  add_face_name(&mut package, 2, "Arial").unwrap();
  assert_eq!(
    stored_faces(&package),
    [
      (Some(1), calibri.clone(), calibri.clone()),
      (Some(2), arial.clone(), arial.clone()),
    ]
  );

  let document = package.visio_document_part().unwrap();
  let drawing = document.root_element_mut(&mut package).unwrap();
  drawing.face_names.as_mut().unwrap().face_name = vec![FaceName {
    name_u: arial.clone(),
    ..Default::default()
  }];
  add_face_name(&mut package, 1, "Calibri").unwrap();
  assert_eq!(
    stored_faces(&package),
    [(None, None, arial), (None, None, calibri)]
  );
}

fn page_with_text_cell() -> PageContents {
  PageContents::from_bytes(
    b"<PageContents xmlns=\"http://schemas.microsoft.com/office/visio/2012/main\">\
      <Shapes><Shape ID=\"1\"><Cell N=\"Copyright\">line1\nline2</Cell></Shape></Shapes>\
      </PageContents>",
  )
  .unwrap()
}

#[test]
fn a_cell_without_v_reads_its_text() {
  let page = page_with_text_cell();
  let shape = shape_by_id(page.shapes.as_ref().unwrap(), 1).unwrap();
  assert_eq!(
    read_direct_cell(shape, "Copyright").unwrap().value,
    Some("line1\nline2")
  );
}

#[test]
fn writing_a_value_replaces_the_cell_text() {
  let mut page = page_with_text_cell();
  let shape = shape_by_id_mut(page.shapes.as_mut().unwrap(), 1).unwrap();
  write_direct_cell(shape, "Copyright", "new", None);
  assert_eq!(
    read_direct_cell(shape, "Copyright").unwrap().value,
    Some("new")
  );
  assert!(!page.to_xml().unwrap().contains("line1"));
}
