use std::fmt::Debug;

use ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main as visio;
use ooxmlsdk::sdk::SdkType;

/// Write a parsed root and read it back. `stored` lists what the output keeps.
fn assert_rewrite_keeps<T: SdkType + PartialEq + Debug>(xml: &str, stored: &[&str]) {
  let parsed = T::from_bytes(xml.as_bytes()).unwrap();
  let written = parsed.to_xml().unwrap();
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
