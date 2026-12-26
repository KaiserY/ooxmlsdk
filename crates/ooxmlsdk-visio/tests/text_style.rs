use ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::{
  Cell, PageContents, Shape, ShapeChoice, StyleSheet, VisioDocument,
};
use ooxmlsdk::sdk::SdkType;
use ooxmlsdk_visio::{
  CellAddress, RowAddress, SectionAddress, StyleSlot, TextRun, effective_cell, read_shape_text,
  shape_by_id, write_shape_text,
};

const VISIO: &str = "http://schemas.microsoft.com/office/visio/2012/main";

fn style_sheets(sheets: &str) -> Vec<StyleSheet> {
  let xml = format!(
    r#"<VisioDocument xmlns="{VISIO}"><StyleSheets>{sheets}</StyleSheets></VisioDocument>"#
  );
  VisioDocument::from_bytes(xml.as_bytes())
    .unwrap()
    .style_sheets
    .unwrap()
    .style_sheet
}

fn page_shape(shape: &str) -> Shape {
  let xml = format!(r#"<PageContents xmlns="{VISIO}"><Shapes>{shape}</Shapes></PageContents>"#);
  let page = PageContents::from_bytes(xml.as_bytes()).unwrap();
  shape_by_id(&page.shapes.unwrap(), 1).unwrap().clone()
}

fn value<'a>(
  shape: &'a Shape,
  master: Option<&'a Shape>,
  slot: StyleSlot,
  styles: &'a [StyleSheet],
  address: CellAddress<'_>,
) -> Option<&'a str> {
  effective_cell(shape, master, Some((slot, styles)), address).and_then(|cell| cell.value)
}

/// The usual shape of a drawing's style table: "No Style" at the root.
fn drawing_styles() -> Vec<StyleSheet> {
  style_sheets(
    r##"<StyleSheet ID="0" NameU="No Style">
         <Cell N="LineWeight" V="0.01"/>
         <Cell N="LineColor" V="0"/>
         <Cell N="FillForegnd" V="1"/>
         <Section N="Character"><Row IX="0"><Cell N="Color" V="#000000"/></Row></Section>
       </StyleSheet>
       <StyleSheet ID="3" NameU="Normal" LineStyle="0" FillStyle="0" TextStyle="0">
         <Cell N="LineColor" V="Themed" F="THEMEVAL()"/>
       </StyleSheet>
       <StyleSheet ID="7" NameU="Connector" LineStyle="3" FillStyle="3" TextStyle="3">
         <Cell N="FillForegnd" V="7"/>
       </StyleSheet>"##,
  )
}

const CHARACTER_COLOR: CellAddress<'static> = CellAddress::Section {
  section: SectionAddress {
    name: "Character",
    index: None,
  },
  row: Some(RowAddress {
    index: Some(0),
    name: None,
  }),
  cell: "Color",
};

#[test]
fn text_marks_round_trip_in_order() {
  let mut shape = Shape {
    id: 1,
    shape_choice: vec![ShapeChoice::Cell(Box::new(Cell {
      n: "PinX".to_string(),
      v: Some("1".to_string()),
      ..Default::default()
    }))],
    ..Default::default()
  };
  let runs = vec![
    TextRun::Character(0),
    TextRun::Paragraph(0),
    TextRun::Chars("Hello".to_string()),
    TextRun::Tabs(1),
    TextRun::Field {
      index: 2,
      text: Some("hello".to_string()),
    },
  ];
  write_shape_text(&mut shape, &runs);
  assert_eq!(read_shape_text(&shape), runs);
  assert!(matches!(
    shape.shape_choice.first(),
    Some(ShapeChoice::Cell(_))
  ));
}

#[test]
fn style_chain_follows_the_parents_of_each_slot() {
  let styles = drawing_styles();
  let shape = page_shape(r#"<Shape ID="1" LineStyle="7" FillStyle="7" TextStyle="7"/>"#);
  let line = |name| {
    value(
      &shape,
      None,
      StyleSlot::Line,
      &styles,
      CellAddress::Direct(name),
    )
  };

  assert_eq!(line("LineWeight"), Some("0.01"));
  let color = effective_cell(
    &shape,
    None,
    Some((StyleSlot::Line, styles.as_slice())),
    CellAddress::Direct("LineColor"),
  )
  .unwrap();
  assert_eq!(
    (color.value, color.formula),
    (Some("Themed"), Some("THEMEVAL()"))
  );
  assert_eq!(
    value(
      &shape,
      None,
      StyleSlot::Fill,
      &styles,
      CellAddress::Direct("FillForegnd")
    ),
    Some("7")
  );
  assert_eq!(
    value(&shape, None, StyleSlot::Text, &styles, CHARACTER_COLOR),
    Some("#000000")
  );
  assert_eq!(line("Rounding"), None);
  assert!(effective_cell(&shape, None, None, CellAddress::Direct("LineWeight")).is_none());
}

#[test]
fn style_id_falls_back_to_the_master_shape() {
  let styles = drawing_styles();
  let master = page_shape(r#"<Shape ID="1" FillStyle="7"/>"#);
  let fill = CellAddress::Direct("FillForegnd");

  let inherits = page_shape(r#"<Shape ID="1" Master="2"/>"#);
  assert_eq!(
    value(&inherits, Some(&master), StyleSlot::Fill, &styles, fill),
    Some("7")
  );
  let own = page_shape(r#"<Shape ID="1" Master="2" FillStyle="3"/>"#);
  assert_eq!(
    value(&own, Some(&master), StyleSlot::Fill, &styles, fill),
    Some("1")
  );
}

#[test]
fn local_and_master_cells_precede_the_style() {
  let styles = drawing_styles();
  let master = page_shape(r#"<Shape ID="1" LineStyle="7"><Cell N="LineWeight" V="0.5"/></Shape>"#);
  let shape = page_shape(r##"<Shape ID="1"><Cell N="LineColor" V="#ff0000"/></Shape>"##);
  let line = |name| {
    value(
      &shape,
      Some(&master),
      StyleSlot::Line,
      &styles,
      CellAddress::Direct(name),
    )
  };

  assert_eq!(line("LineColor"), Some("#ff0000"));
  assert_eq!(line("LineWeight"), Some("0.5"));

  let deleted = page_shape(
    r#"<Shape ID="1" TextStyle="7"><Section N="Character"><Row IX="0" Del="1"/></Section></Shape>"#,
  );
  assert_eq!(
    value(&deleted, None, StyleSlot::Text, &styles, CHARACTER_COLOR),
    None
  );
}

#[test]
fn style_parent_cycle_ends() {
  let styles = style_sheets(
    r#"<StyleSheet ID="1" LineStyle="2"/>
       <StyleSheet ID="2" LineStyle="1"><Cell N="LineWeight" V="0.2"/></StyleSheet>"#,
  );
  let shape = page_shape(r#"<Shape ID="1" LineStyle="1"/>"#);
  let line = |name| {
    value(
      &shape,
      None,
      StyleSlot::Line,
      &styles,
      CellAddress::Direct(name),
    )
  };

  assert_eq!(line("LineWeight"), Some("0.2"));
  assert_eq!(line("LineColor"), None);
}
