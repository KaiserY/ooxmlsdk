use std::fmt::Debug;

use ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main as visio;
use ooxmlsdk::sdk::SdkType;

/// Write a parsed root and read it back. `stored` lists what the output keeps.
fn assert_rewrite_keeps<T: SdkType + PartialEq + Debug>(xml: &str, stored: &[&str]) {
  let parsed = T::from_bytes(xml.as_bytes()).unwrap();
  let written = parsed.to_xml().unwrap();
  // Drawing files name their elements without a prefix.
  assert!(
    !written.contains("<visio:"),
    "prefixed element in {written}"
  );
  for fragment in stored {
    assert!(written.contains(fragment), "no {fragment:?} in {written}");
  }
  assert_eq!(T::from_bytes(written.as_bytes()).unwrap(), parsed);
}

#[test]
fn cell_text_survives_rewriting() {
  assert_rewrite_keeps::<visio::PageContents>(
    "<PageContents xmlns=\"http://schemas.microsoft.com/office/visio/2012/main\" \
     xml:space=\"preserve\">\
     <Shapes><Shape ID=\"1\"><Cell N=\"Copyright\">  line1\nline2  </Cell></Shape></Shapes>\
     </PageContents>",
    &["xml:space=\"preserve\"", ">  line1\nline2  </"],
  );
}

/// Release 0.17.0 wrote the `visio:` prefix.
#[test]
fn prefixed_root_opens_and_is_written_without_the_prefix() {
  let parsed = visio::PageContents::from_bytes(
    b"<visio:PageContents xmlns:visio=\"http://schemas.microsoft.com/office/visio/2012/main\">\
      <visio:Shapes><visio:Shape ID=\"1\"/></visio:Shapes></visio:PageContents>",
  )
  .unwrap();
  let written = parsed.to_xml().unwrap();
  assert!(
    !written.contains("<visio:"),
    "prefixed element in {written}"
  );
  let default_namespace = " xmlns=\"http://schemas.microsoft.com/office/visio/2012/main\"";
  assert!(written.contains(default_namespace), "{written}");
  let reopened = visio::PageContents::from_bytes(written.as_bytes()).unwrap();
  assert_eq!(reopened.shapes, parsed.shapes);
  assert_eq!(parsed.shapes.unwrap().shape[0].id, 1);
}

#[test]
fn part_root_attributes_survive_rewriting() {
  assert_rewrite_keeps::<visio::MasterContents>(
    "<MasterContents xmlns=\"http://schemas.microsoft.com/office/visio/2012/main\" \
     xml:space=\"preserve\" ID=\"1\" NameU=\"Box.1\" Name=\"Box\">\
     <Shapes><Shape ID=\"5\"/></Shapes></MasterContents>",
    &[
      "xml:space=\"preserve\"",
      " ID=\"1\"",
      " NameU=\"Box.1\"",
      " Name=\"Box\"",
    ],
  );
}

#[test]
fn custom_prompt_flag_survives_rewriting() {
  assert_rewrite_keeps::<visio::Masters>(
    "<Masters xmlns=\"http://schemas.microsoft.com/office/visio/2012/main\">\
     <Master ID=\"2\" Prompt=\"Drag onto the page.\" IsCustomPrompt=\"1\"/></Masters>",
    &["IsCustomPrompt=\"1\""],
  );
}

#[test]
fn validation_properties_open_without_last_validated() {
  assert_rewrite_keeps::<visio::Validation>(
    "<Validation xmlns=\"http://schemas.microsoft.com/office/visio/2012/main\">\
     <ValidationProperties ShowIgnored=\"0\"/></Validation>",
    &["ShowIgnored=\"0\""],
  );
}

/// LibreOffice's Visio import applies `Del` only to an empty-element tag.
#[test]
fn element_without_content_is_written_as_an_empty_element_tag() {
  let mut row = visio::RowUnion {
    del: Some(true.into()),
    ix: Some(2),
    ..Default::default()
  };
  assert_eq!(row.to_xml().unwrap(), "<Row Del=\"1\" IX=\"2\" />");

  // An empty string is content the caller set.
  row.row_union_choice = vec![visio::RowUnionChoice::Cell(Box::new(visio::Cell {
    n: "X".to_string(),
    xml_content: Some(String::new()),
    ..Default::default()
  }))];
  assert_eq!(
    row.to_xml().unwrap(),
    "<Row Del=\"1\" IX=\"2\"><Cell N=\"X\"></Cell></Row>"
  );
}

/// Drawing files store this XML as text, not as child elements.
#[test]
fn cell_solution_xml_survives_rewriting() {
  for solution in [
    "<SolutionXML>'&lt;Layers>\n  &lt;Layer Index=''1'' />\n&lt;/Layers>'</SolutionXML>",
    "<SolutionXML><a:data xmlns:a=\"urn:a\">1</a:data></SolutionXML>",
  ] {
    assert_rewrite_keeps::<visio::PageContents>(
      &format!(
        "<PageContents xmlns=\"http://schemas.microsoft.com/office/visio/2012/main\">\
         <Shapes><Shape ID=\"1\"><Cell N=\"Value\">{solution}</Cell></Shape></Shapes>\
         </PageContents>"
      ),
      &[solution],
    );
  }
}
