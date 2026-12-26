use ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::{
  MasterContents, PageContents, Shape, Shapes,
};
use ooxmlsdk::sdk::SdkType;
use ooxmlsdk_visio::{
  CellAddress, MasterShapes, RowAddress, SectionAddress, effective_cell, master_shape, shape_by_id,
};

const VISIO: &str = "http://schemas.microsoft.com/office/visio/2012/main";

fn page_shapes(shapes: &str) -> Shapes {
  let xml = format!(r#"<PageContents xmlns="{VISIO}"><Shapes>{shapes}</Shapes></PageContents>"#);
  PageContents::from_bytes(xml.as_bytes())
    .unwrap()
    .shapes
    .unwrap()
}

fn master_shapes(shapes: &str) -> Shapes {
  let xml =
    format!(r#"<MasterContents xmlns="{VISIO}"><Shapes>{shapes}</Shapes></MasterContents>"#);
  MasterContents::from_bytes(xml.as_bytes())
    .unwrap()
    .shapes
    .unwrap()
}

fn geometry_x(section: u32, row: u32) -> CellAddress<'static> {
  CellAddress::Section {
    section: SectionAddress {
      name: "Geometry",
      index: Some(section),
    },
    row: Some(RowAddress {
      index: Some(row),
      name: None,
    }),
    cell: "X",
  }
}

fn user_value(row: &'static str) -> CellAddress<'static> {
  CellAddress::Section {
    section: SectionAddress {
      name: "User",
      index: None,
    },
    row: Some(RowAddress {
      index: None,
      name: Some(row),
    }),
    cell: "Value",
  }
}

fn value<'a>(shape: &'a Shape, master: &'a Shape, address: CellAddress<'_>) -> Option<&'a str> {
  effective_cell(shape, Some(master), None, address).and_then(|cell| cell.value)
}

#[test]
fn master_shape_comes_from_the_nearest_master() {
  let group = master_shapes(
    r#"<Shape ID="5" Type="Group"><Shapes>
         <Shape ID="6" Type="Shape"/>
         <Shape ID="7" Type="Group"><Shapes><Shape ID="8" Type="Shape"/></Shapes></Shape>
       </Shapes></Shape>"#,
  );
  let pair = master_shapes(r#"<Shape ID="5"/><Shape ID="6"/>"#);
  let masters = [
    MasterShapes {
      id: 2,
      shapes: &group,
    },
    MasterShapes {
      id: 4,
      shapes: &pair,
    },
  ];
  let page = page_shapes(
    r#"<Shape ID="1" Type="Group" Master="2"><Shapes>
         <Shape ID="2" Type="Shape" MasterShape="6"/>
         <Shape ID="3" Type="Group" MasterShape="7"><Shapes>
           <Shape ID="4" Type="Shape" MasterShape="8"/>
         </Shapes></Shape>
         <Shape ID="9" Type="Shape"/>
       </Shapes></Shape>
       <Shape ID="10" Type="Group" Master="4"><Shapes>
         <Shape ID="11" Type="Shape" MasterShape="6"/>
       </Shapes></Shape>
       <Shape ID="12" Type="Group"><Shapes>
         <Shape ID="13" Type="Shape" Master="2" MasterShape="8"/>
         <Shape ID="14" Type="Shape" MasterShape="6"/>
       </Shapes></Shape>"#,
  );
  let found = |id| master_shape(&page, id, &masters).map(|shape| shape.id);

  assert_eq!(found(1), Some(5), "top-level instance");
  assert_eq!(found(2), Some(6), "group child");
  assert_eq!(found(4), Some(8), "nested group child");
  assert_eq!(found(9), None, "local child of an instance");
  assert_eq!(found(10), None, "master with several top-level shapes");
  assert_eq!(found(11), Some(6), "child matched in such a master");
  assert_eq!(found(13), Some(5), "Master overrides MasterShape");
  assert_eq!(found(14), None, "no ancestor has a master");
  assert_eq!(found(99), None);
}

#[test]
fn local_cells_override_the_master_shape() {
  let master = master_shapes(
    r#"<Shape ID="5">
         <Cell N="PinX" V="1"/>
         <Cell N="Width" V="2" F="GUARD(2)"/>
         <Cell N="FillForegnd" V="Themed" F="THEMEVAL()"/>
         <Section N="Geometry" IX="0">
           <Cell N="NoFill" V="1"/>
           <Row T="MoveTo" IX="1"><Cell N="X" V="0"/></Row>
           <Row T="LineTo" IX="2"><Cell N="X" V="2" F="Width*1"/></Row>
         </Section>
         <Section N="Geometry" IX="1">
           <Row T="LineTo" IX="2"><Cell N="X" V="3"/></Row>
         </Section>
       </Shape>"#,
  );
  let page = page_shapes(
    r#"<Shape ID="1" Master="2">
         <Cell N="PinX" V="4" F="Inh"/>
         <Section N="Geometry" IX="0">
           <Row T="MoveTo" IX="1"><Cell N="X" V="9"/></Row>
         </Section>
       </Shape>"#,
  );
  let master = shape_by_id(&master, 5).unwrap();
  let shape = shape_by_id(&page, 1).unwrap();
  let cell = |address| effective_cell(shape, Some(master), None, address);

  let pin = cell(CellAddress::Direct("PinX")).unwrap();
  assert_eq!((pin.value, pin.formula), (Some("4"), Some("Inh")));
  let width = cell(CellAddress::Direct("Width")).unwrap();
  assert_eq!((width.value, width.formula), (Some("2"), Some("GUARD(2)")));
  assert_eq!(
    cell(CellAddress::Direct("FillForegnd")).unwrap().value,
    Some("Themed")
  );
  assert_eq!(cell(CellAddress::Direct("Height")), None);

  assert_eq!(value(shape, master, geometry_x(0, 1)), Some("9"));
  assert_eq!(value(shape, master, geometry_x(0, 2)), Some("2"));
  assert_eq!(value(shape, master, geometry_x(1, 2)), Some("3"));
  let no_fill = CellAddress::Section {
    section: SectionAddress {
      name: "Geometry",
      index: Some(0),
    },
    row: None,
    cell: "NoFill",
  };
  assert_eq!(value(shape, master, no_fill), Some("1"));
}

#[test]
fn deleted_sections_and_rows_are_not_inherited() {
  let master = master_shapes(
    r#"<Shape ID="5">
         <Section N="Geometry" IX="0">
           <Row T="LineTo" IX="1"><Cell N="X" V="1"/></Row>
           <Row T="LineTo" IX="2"><Cell N="X" V="2"/></Row>
         </Section>
         <Section N="Geometry" IX="1">
           <Row T="LineTo" IX="1"><Cell N="X" V="3"/></Row>
         </Section>
         <Section N="User">
           <Row N="Kept"><Cell N="Value" V="kept"/></Row>
           <Row N="Gone"><Cell N="Value" V="gone"/></Row>
         </Section>
       </Shape>"#,
  );
  let page = page_shapes(
    r#"<Shape ID="1" Master="2">
         <Section N="Geometry" IX="0"><Row IX="2" Del="1"/></Section>
         <Section N="Geometry" IX="1" Del="1"/>
         <Section N="User"><Row N="Gone" Del="1"/></Section>
       </Shape>"#,
  );
  let master = shape_by_id(&master, 5).unwrap();
  let shape = shape_by_id(&page, 1).unwrap();

  assert_eq!(value(shape, master, geometry_x(0, 1)), Some("1"));
  assert_eq!(value(shape, master, geometry_x(0, 2)), None);
  assert_eq!(value(shape, master, geometry_x(1, 1)), None);
  assert_eq!(value(shape, master, user_value("Kept")), Some("kept"));
  assert_eq!(value(shape, master, user_value("Gone")), None);
}
