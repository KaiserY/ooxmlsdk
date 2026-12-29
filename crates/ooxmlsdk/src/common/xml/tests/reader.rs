use std::borrow::Cow;
use std::io::{BufReader, Read};

use super::super::{PayloadEvent, SdkError, XmlReader};

// Force the incremental path even if the entire input fits in the first buffer.
// Each two-block split is independent of UTF-8, markup and reference boundaries.
fn each_source(xml: &str, check: impl Fn(XmlReader<'_>)) {
  let bytes = xml.as_bytes();
  check(XmlReader::from_str(xml));
  check(XmlReader::from_reader(BufReader::with_capacity(1, bytes)));
  for at in 0..=bytes.len() {
    check(XmlReader::from_reader(bytes[..at].chain(&bytes[at..])));
  }
}

#[test]
fn mixed_text_and_lookahead_stop_at_the_next_tag() {
  let xml = concat!(
    "\u{feff}<?xml version='1.0'?><!-- > --><页:根 名 = '甲>乙=\"丙\"' \t id=\"&#x31;\" >",
    "汉\r\n<!-- x > y -->&#x1f600;<![CDATA[&amp;<>]]><?pi ?>字<x/>",
    "尾</页:根 \n><next/>"
  );
  each_source(xml, |mut reader| {
    let (root, empty) = reader.root("Root", "根".as_bytes(), false).unwrap();
    assert!(!empty);
    assert_eq!(root.name(), "页:根".as_bytes());
    let mut attrs = root.attributes();
    let first = attrs.next().unwrap().unwrap();
    assert_eq!(first.key, "名".as_bytes());
    assert_eq!(first.decode().unwrap(), "甲>乙=\"丙\"");
    assert_eq!(
      attrs
        .next()
        .unwrap()
        .unwrap()
        .parse_u32("Root", "id")
        .unwrap(),
      1
    );
    assert!(attrs.next().is_none());

    assert!(
      matches!(reader.next_de_event().unwrap(), PayloadEvent::Text(t) if t == "汉\n😀&amp;<>字")
    );
    assert!(reader.unread(PayloadEvent::Eof).is_err());
    let (child, true) = reader.next_child(root.name(), "Root").unwrap().unwrap() else {
      panic!("missing empty child");
    };
    assert_eq!(child.name(), b"x");
    assert!(matches!(reader.next_de_event().unwrap(), PayloadEvent::Text(t) if t == "尾"));
    assert!(reader.next_child(root.name(), "Root").unwrap().is_none());
    assert!(
      matches!(reader.next_tag_event().unwrap(), PayloadEvent::Start(e, true) if e.name() == b"next")
    );
    for _ in 0..2 {
      assert!(matches!(reader.next().unwrap(), PayloadEvent::Eof));
    }
  });
}

#[test]
fn leaf_text_consumes_lookahead_and_skips_nested_extensions() {
  let xml = "<t>甲&amp;<ext><t>hidden</t></ext><![CDATA[乙]]><br/>丙</t><after/>";
  each_source(xml, |mut reader| {
    let (root, _) = reader.root("Text", b"t", false).unwrap();
    let first = reader.next().unwrap();
    reader.unread(first).unwrap();
    let text = reader.read_leaf_text(root.name(), "Text").unwrap();
    assert_eq!(text.as_deref(), Some("甲&乙丙"));
    assert!(matches!(
      reader.next().unwrap(), PayloadEvent::Start(tag, true) if tag.name() == b"after"
    ));
  });
}

#[test]
fn switching_between_mixed_and_tag_only_reads_preserves_lookahead() {
  each_source("<r>甲<one/>乙<two/>丙</r>", |mut reader| {
    let PayloadEvent::Start(root, false) = reader.next_de_event().unwrap() else {
      panic!("missing root");
    };
    assert!(matches!(reader.next_de_event().unwrap(), PayloadEvent::Text(s) if s == "甲"));
    assert!(
      matches!(reader.next_tag_event().unwrap(), PayloadEvent::Start(e, true) if e.name() == b"one")
    );
    let text = reader.next().unwrap();
    reader.unread(text).unwrap();
    let (two, empty) = reader.next_child(root.name(), "Root").unwrap().unwrap();
    assert!(empty);
    assert_eq!(two.name(), b"two");
    assert!(matches!(reader.next_tag_event().unwrap(), PayloadEvent::End(s) if s == "r"));
    assert!(matches!(reader.next().unwrap(), PayloadEvent::Eof));
  });
}

#[test]
fn incomplete_children_are_errors_even_after_text_lookahead() {
  each_source("<other/>", |mut reader| {
    assert!(matches!(
      reader.root("Root", b"r", true),
      Err(SdkError::UnexpectedTag { .. })
    ));
  });
  each_source("<r>text<!--end-->", |mut reader| {
    reader.root("Root", b"r", true).unwrap();
    assert!(reader.next_child(b"r", "Root").is_err());
  });
  each_source("<r>text", |mut reader| {
    reader.root("Root", b"r", true).unwrap();
    assert!(matches!(reader.next_de_event().unwrap(), PayloadEvent::Text(s) if s == "text"));
    assert!(reader.next_child(b"r", "Root").is_err());
  });
}

#[test]
fn raw_and_skipped_subtrees_end_after_the_matching_close() {
  let raw = "<a k='x>y'><a>甲&#13;\r\n&amp;😀</a><a/><!--</a>--><![CDATA[</a>]]><?t </a>?></a >";
  let xml = format!("<r>{raw}{raw}<a k=\"x\" /></r><after/>");
  each_source(&xml, |mut reader| {
    let (root, _) = reader.root("Root", b"r", false).unwrap();
    let (a, empty) = reader.next_child(root.name(), "Root").unwrap().unwrap();
    assert_eq!(reader.raw_string(a, empty).unwrap(), raw);
    let (a, empty) = reader.next_child(root.name(), "Root").unwrap().unwrap();
    reader.skip_child(&a, empty).unwrap();
    let (a, empty) = reader.next_child(root.name(), "Root").unwrap().unwrap();
    assert_eq!(
      reader.raw_bytes(a, empty).unwrap().as_ref(),
      b"<a k=\"x\" />"
    );
    assert!(reader.next_child(root.name(), "Root").unwrap().is_none());
    assert!(matches!(reader.next().unwrap(), PayloadEvent::Start(e, true) if e.name() == b"after"));
  });
}

#[test]
fn raw_elements_use_an_iterative_stack_and_check_inner_names() {
  let xml = format!("{}{}<last/>", "<名>".repeat(5000), "</名>".repeat(5000));
  for mut reader in [
    XmlReader::from_str(&xml),
    XmlReader::from_reader(BufReader::with_capacity(7, xml.as_bytes())),
  ] {
    let (root, _) = reader.root("Root", "名".as_bytes(), false).unwrap();
    reader.skip_element(root.name()).unwrap();
    assert!(matches!(reader.next().unwrap(), PayloadEvent::Start(e, true) if e.name() == b"last"));
  }
  for xml in [
    "<a><b></a>",
    "<a><b></b>",
    "<a>tail",
    "<a><b/>",
    "<a><a></a>",
  ] {
    each_source(xml, |mut reader| {
      let (root, empty) = reader.root("Root", b"a", false).unwrap();
      assert!(reader.raw_string(root, empty).is_err(), "{xml}");
    });
  }
}

#[test]
fn mismatch_reports_the_complete_lexical_names() {
  for (xml, expected, found) in [
    ("</a>", "", "a"),
    ("<p:x></q:x>", "p:x", "q:x"),
    ("<a><b/></A>", "a", "A"),
    ("<字></y \t>", "字", "y"),
    ("<x></汉字>", "x", "汉字"),
  ] {
    each_source(xml, |mut reader| {
      loop {
        match reader.next() {
          Ok(PayloadEvent::Start(..)) => {}
          Err(SdkError::MismatchError {
            expected: open,
            found: close,
          }) => {
            assert_eq!((open.as_str(), close.as_str()), (expected, found), "{xml}");
            break;
          }
          event => panic!("{xml}: {event:?}"),
        }
      }
    });
  }
}

#[test]
fn borrowed_leaf_and_streaming_fallback_agree_on_empty_and_nested_text() {
  for (body, wanted) in [
    ("", None),
    ("<!--x--><?p?>", None),
    ("<![CDATA[]]>", Some("")),
    ("前<other>ignored</other>后", Some("前后")),
    ("a&amp;b<![CDATA[\r]]>&#13;", Some("a&b\n\r")),
  ] {
    let xml = format!("<a>{body}</a>");
    each_source(&xml, |mut reader| {
      reader.root("Leaf", b"a", false).unwrap();
      assert_eq!(
        reader.read_leaf_text(b"a", "Leaf").unwrap().as_deref(),
        wanted
      );
      assert!(matches!(reader.next().unwrap(), PayloadEvent::Eof));
    });
  }
  each_source("<a>text<ext/></a>", |mut reader| {
    reader.root("Leaf", b"a", false).unwrap();
    assert!(matches!(
      reader.read_text(b"a", "Leaf"),
      Err(SdkError::UnexpectedTag { .. })
    ));
  });
}

#[test]
fn unchanged_slice_tokens_and_leaf_values_borrow_the_input() {
  let mut reader = XmlReader::from_str("<t a='é'>汉😀</t><t>&amp;</t>");
  let (tag, _) = reader.root("T", b"t", false).unwrap();
  assert!(matches!(tag.raw, Cow::Borrowed(_)));
  assert!(matches!(
    tag.attributes().next().unwrap().unwrap().decode().unwrap(),
    Cow::Borrowed("é")
  ));
  assert!(matches!(
    reader.text_value(b"t", "T", false).unwrap(),
    Some(Cow::Borrowed("汉😀"))
  ));
  reader.root("T", b"t", false).unwrap();
  assert!(
    matches!(reader.text_value(b"t", "T", false).unwrap(), Some(Cow::Owned(text)) if text == "&")
  );
}

#[test]
fn attribute_iteration_keeps_quotes_and_reports_the_first_empty_or_incomplete_field() {
  use super::super::attribute::Attributes;

  for ws in [" ", "\r", "\n", "\t", " \r\n\t "] {
    for (quote, inner) in [('\'', "a>\"=/>"), ('"', "b'==>")] {
      let input = format!("{ws}键{ws}={ws}{quote}{inner}{quote}{ws}b=''{ws}");
      let mut attrs = Attributes(&input);
      let first = attrs.next().unwrap().unwrap();
      assert_eq!(first.key, "键".as_bytes());
      assert_eq!(first.value, inner);
      assert_eq!(attrs.next().unwrap().unwrap().value, "");
      assert!(attrs.next().is_none());
    }
  }
  for bad in [
    "other='b'",
    " missing",
    " =\"\"",
    " a=",
    " a =  ",
    " a=foo",
    " a = \"'",
    " a = '\"",
    "\u{a0}a='b'",
  ] {
    let xml = format!(" ok='first'{bad}");
    let mut attrs = Attributes(&xml);
    assert_eq!(attrs.next().unwrap().unwrap().value, "first");
    assert!(
      matches!(attrs.next(), Some(Err(SdkError::XmlError(_)))),
      "{bad:?}"
    );
    assert!(attrs.next().is_none(), "{bad:?}");
  }
}

#[test]
fn compact_and_spaced_attributes_agree_across_short_value_boundaries() {
  use super::super::attribute::Attributes;

  for n in 0..=32 {
    let value = "a".repeat(n);
    for (before, separator, quote) in [(" ", "=", '"'), (" ", "=", '\''), ("\t", " =\n", '"')] {
      let input = format!("{before}前{separator}{quote}字{quote} x={quote}{value}{quote}");
      let mut attrs = Attributes(&input);
      let first = attrs.next().unwrap().unwrap();
      assert_eq!(first.key, "前".as_bytes());
      assert_eq!(first.value, "字");
      let second = attrs.next().unwrap().unwrap();
      assert_eq!(second.key, b"x");
      assert_eq!(second.value, value);
      assert!(attrs.next().is_none());

      let mut truncated = Attributes(&input[..input.len() - 1]);
      assert!(truncated.next().unwrap().is_ok());
      assert!(truncated.next().unwrap().is_err());
      assert!(truncated.next().is_none());
    }
  }
}

#[test]
fn bad_references_are_rejected_in_decoded_values_but_literal_in_cdata() {
  use super::super::escape;

  for value in [
    "&",
    "&;",
    "&lt",
    "&&amp;",
    "&unknown;",
    "&AMP;",
    "&#;",
    "&#x;",
    "&#X41;",
    "&# 65;",
    "&#1_0;",
    "&#+65;",
    "&#-1;",
    "&#x+41;",
    "&#x-1;",
    "&#xgg;",
    "&#0;",
    "&#x0;",
    "&#xD800;",
    "&#xDFFF;",
    "&#1114112;",
    "&#x110000;",
    "&#4294967296;",
    "&#x100000000;",
  ] {
    let input = format!("汉{value}");
    assert!(escape::text(&input).is_err(), "{value}");
    assert!(escape::attribute(&input).is_err(), "{value}");
    assert!(matches!(escape::cdata(&input), Ok(Cow::Borrowed(s)) if s == input));
  }
  let value = format!("&#x{}10FFFF;&#1114111;&#xD7FF;&#xE000;", "0".repeat(4096));
  let expected = "\u{10ffff}\u{10ffff}\u{d7ff}\u{e000}";
  assert_eq!(escape::text(&value).unwrap(), expected);
  assert_eq!(escape::attribute(&value).unwrap(), expected);
}

#[test]
fn malformed_markup_cannot_hide_a_missing_terminator() {
  for xml in [
    "<",
    "<>",
    "</>",
    "< a/>",
    "<a x='>",
    "<a x=\">",
    "</",
    "<!",
    "<!bad>",
    "<!-->",
    "<!--->",
    "<!-- x ->",
    "<![CDATA[>",
    "<![CDATA[]>",
    "<?pi >",
    "<!DOCTYPE>",
    "<!DOCTYPE \t\n >",
    "<!DOCTYPE []>",
    "<!DOCTYPE r SYSTEM '>",
    "<!DOCTYPE r [<!ELEMENT r ANY>>",
    "<!DOCTYPE r [<!-- ]>",
    "<!DOCTYPE r [<?x ]>",
  ] {
    each_source(xml, |mut reader| {
      assert!(reader.next().is_err(), "{xml:?}");
    });
  }
}

#[test]
fn local_namespace_list_shadows_but_does_not_replace_a_root_binding() {
  let mut context = super::super::ReadContext::default();
  context.declare_namespace_alias(b"ext", b"urn:outer");
  for (xml, expected) in [
    ("<t xmlns:ext='urn:a&amp;b'/>", "urn:a&b"),
    ("<t xmlns:ext='&bad;'/>", ""),
    ("<t xmlns:extra='urn:other'/>", "urn:outer"),
  ] {
    each_source(xml, |mut reader| {
      let PayloadEvent::Start(start, _) = reader.next_tag_event().unwrap() else {
        panic!("missing start tag");
      };
      let list = crate::common::parse_xml_namespace_list_on(&context, &start, b"ext");
      assert_eq!(list[0].parts().1, expected.as_bytes(), "{xml}");
    });
    assert_eq!(context.namespace_for_prefix(b"ext").parts().1, b"urn:outer");
  }
}

#[cfg(feature = "parts")]
#[test]
fn root_probe_matches_the_decoded_declaration_for_the_actual_prefix() {
  use super::super::root_element_matches_namespace_local;

  for (xml, expected) in [
    ("<t xmlns='urn:a&amp;b'/>", true),
    ("<p:t xmlns:p='urn:a&#38;b'/>", true),
    ("<t xmlns:p='urn:a&amp;b'/>", false),
    ("<p:t xmlns='urn:a&amp;b' xmlns:p='urn:other'/>", false),
    ("<p:x xmlns:p='urn:a&amp;b'/>", false),
    ("<!--empty-->", false),
  ] {
    assert_eq!(
      root_element_matches_namespace_local(xml.as_bytes(), b"urn:a&b", b"t").unwrap(),
      expected,
      "{xml}"
    );
  }
  assert!(root_element_matches_namespace_local(b"<t xmlns='&bad;'/>", b"urn:a&b", b"t").is_err());
}
