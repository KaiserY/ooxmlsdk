//! Static pictures saved alongside the VML choice for an embedded object.
use std::collections::HashMap;

use ooxmlsdk::schemas::schemas_openxmlformats_org_presentationml_2006_main as p;
use ooxmlsdk::sdk::SdkType;
use quick_xml::{
  NsReader, Writer,
  events::{BytesStart, Event},
  name::{PrefixDeclaration, ResolveResult},
};

pub(super) fn fallback_objects(xml: &[u8]) -> HashMap<u32, p::OleObject> {
  let mut objects = HashMap::new();
  if !xml.windows(6).any(|s| s == b"oleObj") || !xml.windows(8).any(|s| s == b"Fallback") {
    return objects;
  }
  let mut reader = NsReader::from_reader(xml);
  let mut frame = None;
  let mut frame_id = None;
  let mut ole_data = None;
  let mut alternate = None;
  let mut fallback = None;
  while let Ok(event) = reader.read_event() {
    let depth = reader.resolver().level();
    match event {
      Event::Start(ref start) | Event::Empty(ref start) => {
        let (uri, name) = reader.resolver().resolve_element(start.name());
        let ResolveResult::Bound(uri) = uri else {
          continue;
        };
        let presentation = matches!(
          uri.as_ref(),
          b"http://schemas.openxmlformats.org/presentationml/2006/main"
            | b"http://purl.oclc.org/ooxml/presentationml/main"
        );
        let container = matches!(event, Event::Start(_));
        match name.as_ref() {
          b"graphicFrame" if presentation && container => {
            frame = Some(depth);
            frame_id = None;
          }
          b"cNvPr" if presentation && frame.is_some_and(|d| depth == d + 2) => {
            frame_id = start
              .try_get_attribute("id")
              .ok()
              .flatten()
              .and_then(|attr| std::str::from_utf8(&attr.value).ok()?.parse().ok());
          }
          b"graphicData"
            if container
              && frame.is_some_and(|d| depth == d + 2)
              && matches!(
                uri.as_ref(),
                b"http://schemas.openxmlformats.org/drawingml/2006/main"
                  | b"http://purl.oclc.org/ooxml/drawingml/main"
              )
              && start
                .try_get_attribute("uri")
                .ok()
                .flatten()
                .is_some_and(|attr| {
                  matches!(
                    attr.value.as_ref(),
                    b"http://schemas.openxmlformats.org/presentationml/2006/ole"
                      | b"http://purl.oclc.org/ooxml/presentationml/ole"
                  )
                }) =>
          {
            ole_data = Some(depth);
          }
          b"AlternateContent"
            if container
              && uri.as_ref() == b"http://schemas.openxmlformats.org/markup-compatibility/2006"
              && ole_data.is_some_and(|d| depth == d + 1) =>
          {
            alternate = Some(depth);
          }
          b"Fallback"
            if container
              && uri.as_ref() == b"http://schemas.openxmlformats.org/markup-compatibility/2006"
              && alternate.is_some_and(|d| depth == d + 1) =>
          {
            fallback = Some(depth);
          }
          b"oleObj" if presentation && fallback.is_some_and(|d| depth == d + 1) && container => {
            if let Some(id) = frame_id
              && let Some(object) = read_object(&mut reader, xml, start)
              && object.picture.is_some()
            {
              objects.insert(id, object);
            }
          }
          _ => {}
        }
      }
      Event::End(_) => {
        if fallback == Some(depth) {
          fallback = None;
        }
        if alternate == Some(depth) {
          alternate = None;
        }
        if ole_data == Some(depth) {
          ole_data = None;
        }
        if frame == Some(depth) {
          frame = None;
          frame_id = None;
        }
      }
      Event::Eof => break,
      _ => {}
    }
  }
  objects
}

fn read_object(
  reader: &mut NsReader<&[u8]>,
  xml: &[u8],
  start: &BytesStart<'_>,
) -> Option<p::OleObject> {
  // The typed decoder needs the namespaces inherited from the slide and
  // compatibility branch, including producers' noncanonical prefixes.
  let mut root = start.to_owned();
  for (prefix, namespace) in reader.resolver().bindings() {
    let key = match prefix {
      PrefixDeclaration::Default => b"xmlns".to_vec(),
      PrefixDeclaration::Named(prefix) => [b"xmlns:".as_slice(), prefix].concat(),
    };
    if start.try_get_attribute(&key).ok()?.is_none() {
      root.push_attribute((key.as_slice(), namespace.as_ref()));
    }
  }
  let content_start = reader.buffer_position() as usize;
  reader.read_to_end(start.name()).ok()?;
  let mut writer = Writer::new(Vec::new());
  writer.write_event(Event::Start(root)).ok()?;
  let mut object = writer.into_inner();
  object.extend_from_slice(&xml[content_start..reader.buffer_position() as usize]);
  p::OleObject::from_bytes(&object).ok()
}
