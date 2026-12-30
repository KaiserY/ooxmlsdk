use std::borrow::Cow;

use super::{SdkError, invalid_field_value, unexpected_eof, unexpected_tag};

use super::number::{
  parse_f32_bytes, parse_f64_bytes, parse_i8_bytes, parse_i16_bytes, parse_i32_bytes,
  parse_i64_bytes, parse_u8_bytes, parse_u16_bytes, parse_u32_bytes, parse_u64_bytes,
  write_integer_value,
};

mod attribute;
#[cfg(feature = "parts")]
mod compatibility;
#[cfg(feature = "parts")]
pub(crate) use compatibility::parse_root_part;
mod escape;
mod reader;
mod scanner;
mod stream;
mod table;
pub(crate) use table::{TableReadFrame, TableWriteFrame};

pub(crate) use attribute::Attribute;
pub use reader::XmlReader;

#[inline]
fn is_space(b: u8) -> bool {
  matches!(b, b' ' | b'\r' | b'\n' | b'\t')
}

#[derive(Debug)]
pub struct StartTag<'a> {
  raw: Cow<'a, str>,
  name_end: usize,
}

impl StartTag<'_> {
  #[inline]
  pub(crate) fn name(&self) -> &[u8] {
    &self.raw.as_bytes()[1..self.name_end]
  }

  #[inline]
  pub(crate) fn attributes_raw(&self) -> &str {
    let suffix = &self.raw[self.name_end..self.raw.len() - 1];
    suffix.strip_suffix('/').unwrap_or(suffix)
  }

  pub(crate) fn local_name(&self) -> &[u8] {
    xml_local_name(self.name())
  }

  // Keep the bounds checks and iterator setup out of generated readers.
  #[inline(never)]
  pub(crate) fn attributes(&self) -> attribute::Attributes<'_> {
    attribute::Attributes(self.attributes_raw())
  }

  #[inline(always)]
  fn namespace_declaration(&self, prefix: &[u8]) -> Result<Option<Attribute<'_>>, SdkError> {
    for attr in self.attributes() {
      let attr = attr?;
      let declares_prefix = if prefix.is_empty() {
        attr.key == b"xmlns"
      } else {
        attr.key.strip_prefix(b"xmlns:") == Some(prefix)
      };
      if declares_prefix {
        return Ok(Some(attr));
      }
    }
    Ok(None)
  }

  fn declared_namespace(
    &self,
    prefix: &[u8],
  ) -> Result<Option<ParsedXmlNamespaceUri<'_>>, SdkError> {
    self
      .namespace_declaration(prefix)?
      .map(|attr| parse_xml_namespace_uri(&attr, prefix))
      .transpose()
  }

  fn into_owned(self) -> StartTag<'static> {
    StartTag {
      raw: Cow::Owned(self.raw.into_owned()),
      name_end: self.name_end,
    }
  }
}

#[derive(Debug)]
pub(crate) enum PayloadEvent<'a> {
  Start(StartTag<'a>, bool),
  End(Cow<'a, str>),
  Text(Cow<'a, str>),
  Eof,
}

impl PayloadEvent<'_> {
  fn into_owned(self) -> PayloadEvent<'static> {
    match self {
      Self::Start(start, empty) => PayloadEvent::Start(start.into_owned(), empty),
      Self::End(name) => PayloadEvent::End(Cow::Owned(name.into_owned())),
      Self::Text(text) => PayloadEvent::Text(Cow::Owned(text.into_owned())),
      Self::Eof => PayloadEvent::Eof,
    }
  }
}

type ParsedXmlNamespaceUri<'xml> = (
  Cow<'xml, [u8]>,
  Option<crate::namespaces::XmlKnownNamespace>,
  bool,
);

#[inline(never)]
pub(crate) fn parse_xml_namespace_uri<'xml>(
  attr: &Attribute<'xml>,
  prefix: &[u8],
) -> Result<ParsedXmlNamespaceUri<'xml>, SdkError> {
  let raw = attr.value.as_bytes();
  if let Some(known) = crate::namespaces::XmlKnownNamespace::from_prefix_uri_bytes(prefix, raw) {
    let canonical = known.schema_namespace() == known && known.prefix_bytes() == prefix;
    return Ok((Cow::Borrowed(attr.value.as_bytes()), Some(known), canonical));
  }

  parse_xml_namespace_uri_slow(attr, prefix)
}

#[cold]
#[inline(never)]
fn parse_xml_namespace_uri_slow<'xml>(
  attr: &Attribute<'xml>,
  prefix: &[u8],
) -> Result<ParsedXmlNamespaceUri<'xml>, SdkError> {
  let uri = match attr.decode()? {
    // An unchanged value has already missed the static namespace table.
    Cow::Borrowed(raw) => return Ok((Cow::Borrowed(raw.as_bytes()), None, false)),
    Cow::Owned(uri) => uri.into_bytes(),
  };
  let known = crate::namespaces::XmlKnownNamespace::from_prefix_uri_bytes(prefix, &uri);
  let canonical = known.is_some_and(|namespace| {
    namespace.schema_namespace() == namespace && namespace.prefix_bytes() == prefix
  });
  Ok((Cow::Owned(uri), known, canonical))
}

/// State shared by the generated deserializers of one XML root.
///
/// Generated element dispatch is deliberately local-name based. Attribute
/// dispatch first uses its generated QName and consults this context only after
/// that exact match misses. OOXML producers conventionally declare shared
/// namespaces on the part root; a declaration on the attribute's own element
/// is handled directly by `resolve_attribute_key`.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct ReadContext {
  root_bindings: Vec<super::XmlNamespace>,
  root_namespaces_pending: bool,
  previous_row_cells: u8,
}

impl ReadContext {
  // A spreadsheet span covers a block of rows and can be very sparse.
  // Only the actual preceding row supplies a bounded capacity hint.
  #[inline]
  pub(crate) fn new_row_cells<T>(&self, empty: bool) -> Vec<T> {
    if empty {
      Vec::new()
    } else {
      Vec::with_capacity(usize::from(self.previous_row_cells))
    }
  }

  #[inline]
  pub(crate) fn finish_row(&mut self, count: usize) {
    self.previous_row_cells = u8::try_from(count).unwrap_or(0);
  }

  #[inline]
  pub(crate) fn enter_root(&mut self, start: &StartTag<'_>, _empty: bool) -> Result<(), SdkError> {
    for attr in start.attributes() {
      let attr = attr?;
      let key = attr.key;
      let prefix = if key == b"xmlns" {
        &[][..]
      } else if let Some(prefix) = key.strip_prefix(b"xmlns:") {
        prefix
      } else {
        continue;
      };
      let (uri, _, canonical) = parse_xml_namespace_uri(&attr, prefix)?;
      if !canonical {
        self.declare_namespace_alias(prefix, &uri);
      }
    }
    Ok(())
  }

  #[inline]
  pub(crate) fn enter_root_scope(&mut self, _empty: bool) {
    self.root_namespaces_pending = true;
  }

  #[inline(always)]
  pub(crate) fn take_root_namespaces_pending(&mut self) -> bool {
    if self.root_namespaces_pending {
      self.root_namespaces_pending = false;
      true
    } else {
      false
    }
  }

  #[cold]
  #[inline(never)]
  pub(super) fn declare_namespace_alias(&mut self, prefix: &[u8], uri: &[u8]) {
    self
      .root_bindings
      .retain(|binding| binding.parts().0 != prefix);
    self
      .root_bindings
      .push(super::XmlNamespace::raw(prefix, uri));
  }

  #[cfg(test)]
  #[inline]
  pub(crate) fn attribute_qname_has_namespace(&self, qname: &[u8], uri: &[u8]) -> bool {
    let Some(separator) = memchr::memchr(b':', qname) else {
      return false;
    };
    let actual = self.namespace_for_prefix(&qname[..separator]);
    namespace_uris_match(actual.parts().1, uri)
  }

  #[cold]
  #[inline(never)]
  pub(crate) fn resolve_attribute_key(
    &self,
    start: &StartTag<'_>,
    qname: &[u8],
    targets: &[(crate::namespaces::XmlKnownNamespace, &'static [u8])],
  ) -> Option<&'static [u8]> {
    let separator = memchr::memchr(b':', qname)?;
    let prefix = &qname[..separator];
    if prefix == b"xml" || prefix == b"xmlns" {
      return None;
    }
    let local_name = &qname[separator + 1..];
    // Attribute aliases need only the schema identity. The generator
    // checks that all prefixes sharing a URI map to the same schema.
    let namespace = match start.namespace_declaration(prefix).ok()? {
      Some(attr) => {
        crate::namespaces::XmlKnownNamespace::from_compatible_uri_bytes(attr.value.as_bytes())
          .or_else(|| parse_xml_namespace_uri_slow(&attr, prefix).ok()?.1)
      }
      None => self.known_namespace_for_prefix(prefix),
    }?
    .schema_namespace();
    // The generated table needs only the canonical QName. Split it on
    // the uncommon alias path instead of repeating each local name.
    targets.iter().find_map(|&(target, name)| {
      (target.schema_namespace() == namespace
        && xml_local_name(name) == local_name
        && name != qname)
        .then_some(name)
    })
  }

  #[inline]
  fn known_namespace_for_prefix(
    &self,
    prefix: &[u8],
  ) -> Option<crate::namespaces::XmlKnownNamespace> {
    if let Some(binding) = self
      .root_bindings
      .iter()
      .rev()
      .find(|binding| binding.parts().0 == prefix)
    {
      return crate::namespaces::XmlKnownNamespace::from_compatible_uri_bytes(binding.parts().1);
    }

    crate::namespaces::XmlKnownNamespace::from_prefix_bytes(prefix)
      .map(crate::namespaces::XmlKnownNamespace::schema_namespace)
  }

  #[cold]
  #[inline(never)]
  pub(crate) fn namespace_for_prefix_on(
    &self,
    start: &StartTag<'_>,
    prefix: &[u8],
  ) -> super::XmlNamespace {
    match start.declared_namespace(prefix) {
      Ok(Some((_, Some(known), _))) => super::XmlNamespace::Known(known),
      Ok(Some((uri, None, _))) => super::XmlNamespace::raw(prefix, uri),
      Ok(None) => self.namespace_for_prefix(prefix),
      // An invalid local declaration must not resolve to an outer binding.
      Err(_) => super::XmlNamespace::raw(prefix, b""),
    }
  }

  #[inline]
  pub(crate) fn namespace_for_prefix(&self, prefix: &[u8]) -> super::XmlNamespace {
    let Some(binding) = self
      .root_bindings
      .iter()
      .rev()
      .find(|binding| binding.parts().0 == prefix)
    else {
      return crate::namespaces::XmlKnownNamespace::from_prefix_bytes(prefix).map_or_else(
        || super::XmlNamespace::raw(prefix, b""),
        super::XmlNamespace::Known,
      );
    };
    crate::namespaces::XmlKnownNamespace::from_compatible_uri_bytes(binding.parts().1)
      .map_or_else(|| binding.clone(), super::XmlNamespace::Known)
  }
}

#[inline(always)]
pub(crate) fn xml_local_name(name: &[u8]) -> &[u8] {
  if name.len() > 2 && name[1] == b':' {
    &name[2..]
  } else {
    split_qname(name).1
  }
}

#[inline]
pub(crate) fn namespace_uris_match(left: &[u8], right: &[u8]) -> bool {
  if left == right {
    return true;
  }
  let Some(left) = crate::namespaces::XmlKnownNamespace::from_compatible_uri_bytes(left) else {
    return false;
  };
  crate::namespaces::XmlKnownNamespace::from_compatible_uri_bytes(right)
    .is_some_and(|right| left.schema_namespace() == right.schema_namespace())
}

pub(crate) fn alternate_content_contains_element(
  content: &crate::schemas::mc::AlternateContent,
  read_context: &ReadContext,
  elements: &[(&[u8], &[u8])],
) -> Result<bool, SdkError> {
  use crate::schemas::mc::AlternateContentChoice;

  fn declared_uri<'a>(declarations: &'a [super::XmlNamespace], prefix: &[u8]) -> Option<&'a [u8]> {
    declarations
      .iter()
      .map(super::XmlNamespace::parts)
      .find_map(|(declared, uri)| (declared == prefix).then_some(uri))
  }

  let contains =
    |xml: &[u8], branch_declarations: &[super::XmlNamespace]| -> Result<bool, SdkError> {
      let mut reader = XmlReader::from_bytes(xml)?;
      let PayloadEvent::Start(start, _) = reader.next_tag_event()? else {
        return Ok(false);
      };
      let (prefix, local_name) = split_qname(start.name());
      if !elements.iter().any(|(_, local)| *local == local_name) {
        return Ok(false);
      }
      let prefix = prefix.unwrap_or_default();
      // This probe only locates a raw branch among typed siblings. An
      // undecodable declaration shadows outer bindings, but should not
      // prevent a later branch from identifying the correct position.
      let own_uri = start.namespace_declaration(prefix)?.map(Attribute::decode);
      let root_namespace;
      let uri = match &own_uri {
        Some(Ok(uri)) => uri.as_bytes(),
        Some(Err(_)) => return Ok(false),
        None => match declared_uri(branch_declarations, prefix)
          .or_else(|| declared_uri(&content.xmlns, prefix))
        {
          Some(uri) => uri,
          None => {
            root_namespace = read_context.namespace_for_prefix(prefix);
            root_namespace.parts().1
          }
        },
      };
      Ok(
        elements
          .iter()
          .any(|(namespace, local)| *local == local_name && namespace_uris_match(uri, namespace)),
      )
    };

  for branch in &content.alternate_content_choice {
    let (children, declarations) = match branch {
      AlternateContentChoice::Choice(choice) => (&choice.xml_children, &choice.xmlns),
      AlternateContentChoice::Fallback(fallback) => (&fallback.xml_children, &fallback.xmlns),
    };
    for child in children {
      if contains(child, declarations)? {
        return Ok(true);
      }
    }
  }
  Ok(false)
}

fn push_zip_path(path: &mut String, suffix: &str) {
  for component in suffix.split('/') {
    match component {
      "" | "." => {}
      ".." => path.truncate(path.rfind('/').unwrap_or(0)),
      _ => {
        if !path.is_empty() {
          path.push('/');
        }
        path.push_str(component);
      }
    }
  }
}

pub fn resolve_zip_file_path(path: &str) -> String {
  let mut resolved = String::with_capacity(path.len());
  push_zip_path(&mut resolved, path);
  resolved
}

pub fn resolve_relationship_target_path(parent_path: &str, target: &str) -> String {
  if target.starts_with('/') || parent_path.is_empty() {
    return resolve_zip_file_path(target);
  }
  if !parent_path.ends_with('/') {
    return resolve_zip_file_path(&format!("{parent_path}{target}"));
  }
  let mut path = String::with_capacity(parent_path.len() + target.len());
  push_zip_path(&mut path, parent_path);
  push_zip_path(&mut path, target);
  path
}

// Flat OPC embeds just the root element, excluding the declaration and prolog.
#[cfg(feature = "parts")]
pub(super) fn root_xml_bytes(bytes: &[u8]) -> Result<&[u8], SdkError> {
  let mut scanner = scanner::Scanner::new(std::str::from_utf8(bytes)?);
  loop {
    let token = scanner.next()?;
    match token.kind {
      scanner::Kind::Start(end, empty) => {
        let start = bytes.len() - scanner.remaining() - token.raw.len();
        if !empty {
          scanner.read_through_end(token.start(end).name())?;
        }
        return Ok(&bytes[start..bytes.len() - scanner.remaining()]);
      }
      scanner::Kind::Eof => return Err(unexpected_eof("Flat OPC XML part")),
      _ => {}
    }
  }
}

#[cfg(feature = "parts")]
pub(crate) fn part_xml_bytes(bytes: &[u8]) -> Result<Cow<'_, [u8]>, SdkError> {
  let (endian, bytes) = match bytes {
    [0xFF, 0xFE, rest @ ..] => (Utf16Endian::Little, rest),
    [0xFE, 0xFF, rest @ ..] => (Utf16Endian::Big, rest),
    [b'<', 0, b'?', 0, ..] => (Utf16Endian::Little, bytes),
    [0, b'<', 0, b'?', ..] => (Utf16Endian::Big, bytes),
    _ => return Ok(Cow::Borrowed(bytes)),
  };

  if bytes.len() % 2 != 0 {
    return Err(SdkError::CommonError(
      "invalid UTF-16 XML byte length".to_string(),
    ));
  }

  let code_units = bytes.as_chunks::<2>().0.iter().map(|chunk| match endian {
    Utf16Endian::Little => u16::from_le_bytes(*chunk),
    Utf16Endian::Big => u16::from_be_bytes(*chunk),
  });
  let xml = std::char::decode_utf16(code_units)
    .collect::<Result<String, _>>()
    .map_err(|err| SdkError::CommonError(format!("invalid UTF-16 XML: {err}")))?;

  Ok(Cow::Owned(normalize_utf16_xml_decl(xml).into_bytes()))
}

#[derive(Clone, Copy)]
#[cfg(feature = "parts")]
enum Utf16Endian {
  Little,
  Big,
}

#[cfg(feature = "parts")]
fn normalize_utf16_xml_decl(mut xml: String) -> String {
  let Some(decl_end) = xml.find("?>").map(|end| end + 2) else {
    return xml;
  };
  if !xml[..decl_end].starts_with("<?xml") {
    return xml;
  }

  let Some(encoding_pos) = find_ascii_ignore_case(&xml[..decl_end], "encoding") else {
    return xml;
  };
  let bytes = xml.as_bytes();
  let mut pos = encoding_pos + "encoding".len();
  while pos < decl_end && bytes[pos].is_ascii_whitespace() {
    pos += 1;
  }
  if pos >= decl_end || bytes[pos] != b'=' {
    return xml;
  }
  pos += 1;
  while pos < decl_end && bytes[pos].is_ascii_whitespace() {
    pos += 1;
  }
  if pos >= decl_end || (bytes[pos] != b'"' && bytes[pos] != b'\'') {
    return xml;
  }

  let quote = bytes[pos];
  let value_start = pos + 1;
  let Some(value_end) = bytes[value_start..decl_end]
    .iter()
    .position(|&b| b == quote)
    .map(|offset| value_start + offset)
  else {
    return xml;
  };
  xml.replace_range(value_start..value_end, "UTF-8");
  xml
}

#[cfg(feature = "parts")]
fn find_ascii_ignore_case(haystack: &str, needle: &str) -> Option<usize> {
  haystack
    .as_bytes()
    .windows(needle.len())
    .position(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

#[inline(never)]
pub(crate) fn parse_twips_measure_attr(
  attr: &Attribute<'_>,
) -> Result<crate::simple_type::TwipsMeasureValue, SdkError> {
  if let Ok(value) = crate::simple_type::TwipsMeasureValue::from_bytes(attr.value.as_bytes()) {
    return Ok(value);
  }
  let value = attr.decode()?;
  parse_twips_measure_value(value.as_ref())
}

#[inline]
pub(crate) fn parse_twips_measure_value(
  value: impl AsRef<str>,
) -> Result<crate::simple_type::TwipsMeasureValue, SdkError> {
  let value = value.as_ref();
  match crate::simple_type::TwipsMeasureValue::from_bytes(value.as_bytes()) {
    Ok(value) => Ok(value),
    Err(_) => Err(invalid_field_value("TwipsMeasureValue", "value", value)),
  }
}

#[inline(never)]
pub(crate) fn parse_signed_twips_measure_attr(
  attr: &Attribute<'_>,
) -> Result<crate::simple_type::SignedTwipsMeasureValue, SdkError> {
  if let Ok(value) = crate::simple_type::SignedTwipsMeasureValue::from_bytes(attr.value.as_bytes())
  {
    return Ok(value);
  }
  let value = attr.decode()?;
  parse_signed_twips_measure_value(value.as_ref())
}

#[inline]
pub(crate) fn parse_signed_twips_measure_value(
  value: impl AsRef<str>,
) -> Result<crate::simple_type::SignedTwipsMeasureValue, SdkError> {
  let value = value.as_ref();
  match crate::simple_type::SignedTwipsMeasureValue::from_bytes(value.as_bytes()) {
    Ok(value) => Ok(value),
    Err(_) => Err(invalid_field_value(
      "SignedTwipsMeasureValue",
      "value",
      value,
    )),
  }
}

#[inline(never)]
pub(crate) fn parse_decimal_number_or_percent_attr(
  attr: &Attribute<'_>,
) -> Result<crate::simple_type::DecimalNumberOrPercentValue, SdkError> {
  if let Ok(value) =
    crate::simple_type::DecimalNumberOrPercentValue::from_bytes(attr.value.as_bytes())
  {
    return Ok(value);
  }
  let value = attr.decode()?;
  parse_decimal_number_or_percent_value(value.as_ref())
}

#[inline]
pub(crate) fn parse_decimal_number_or_percent_value(
  value: impl AsRef<str>,
) -> Result<crate::simple_type::DecimalNumberOrPercentValue, SdkError> {
  let value = value.as_ref();
  match crate::simple_type::DecimalNumberOrPercentValue::from_bytes(value.as_bytes()) {
    Ok(value) => Ok(value),
    Err(_) => Err(invalid_field_value(
      "DecimalNumberOrPercentValue",
      "value",
      value,
    )),
  }
}

#[inline(never)]
pub(crate) fn parse_measurement_or_percent_attr(
  attr: &Attribute<'_>,
) -> Result<crate::simple_type::MeasurementOrPercentValue, SdkError> {
  if let Ok(value) =
    crate::simple_type::MeasurementOrPercentValue::from_bytes(attr.value.as_bytes())
  {
    return Ok(value);
  }
  let value = attr.decode()?;
  parse_measurement_or_percent_value(value.as_ref())
}

#[inline]
pub(crate) fn parse_measurement_or_percent_value(
  value: impl AsRef<str>,
) -> Result<crate::simple_type::MeasurementOrPercentValue, SdkError> {
  let value = value.as_ref();
  match crate::simple_type::MeasurementOrPercentValue::from_bytes(value.as_bytes()) {
    Ok(value) => Ok(value),
    Err(_) => Err(invalid_field_value(
      "MeasurementOrPercentValue",
      "value",
      value,
    )),
  }
}

#[inline]
pub(crate) fn parse_value<T>(
  value: &str,
  ty: &'static str,
  field: &'static str,
) -> Result<T, SdkError>
where
  T: std::str::FromStr,
{
  match value.parse::<T>() {
    Ok(value) => Ok(value),
    Err(_) => Err(invalid_field_value(ty, field, value)),
  }
}

#[inline]
pub(crate) fn parse_text_child_value<T>(
  value: &str,
  ty: &'static str,
  field: &'static str,
) -> Result<T, SdkError>
where
  T: std::str::FromStr,
{
  match value.parse::<T>() {
    Ok(value) => Ok(value),
    Err(_) => {
      let trimmed = value.trim_matches([' ', '\t', '\n', '\r']);
      if trimmed.len() == value.len() {
        return Err(invalid_field_value(ty, field, value));
      }

      match trimmed.parse::<T>() {
        Ok(value) => Ok(value),
        Err(_) => Err(invalid_field_value(ty, field, value)),
      }
    }
  }
}

pub(crate) fn parse_list_attr<T>(
  attr: &Attribute<'_>,
  ty: &'static str,
  field: &'static str,
) -> Result<Vec<T>, SdkError>
where
  T: std::str::FromStr,
{
  let value = attr.decode()?;
  parse_list_value(value.as_ref(), ty, field)
}

#[inline]
pub(crate) fn parse_bytes_list_attr<T, Parse>(
  attr: &Attribute<'_>,
  ty: &'static str,
  field: &'static str,
  parse: Parse,
) -> Result<Vec<T>, SdkError>
where
  Parse: Fn(&[u8]) -> Option<T>,
{
  if let Some(value) = try_parse_bytes_list_value(attr.value.as_bytes(), &parse) {
    return Ok(value);
  }

  let value = attr.decode()?;
  try_parse_bytes_list_value(value.as_bytes(), &parse)
    .ok_or_else(|| invalid_field_value_bytes(ty, field, value.as_bytes()))
}

#[inline]
pub(crate) fn try_parse_bytes_list_value<T, Parse>(value: &[u8], parse: &Parse) -> Option<Vec<T>>
where
  Parse: Fn(&[u8]) -> Option<T>,
{
  value
    .split(|byte| byte.is_ascii_whitespace())
    .filter(|item| !item.is_empty())
    .map(parse)
    .collect()
}

#[inline]
pub(crate) fn parse_list_value<T>(
  value: &str,
  ty: &'static str,
  field: &'static str,
) -> Result<Vec<T>, SdkError>
where
  T: std::str::FromStr,
{
  value
    .split_whitespace()
    .map(|item| parse_value::<T>(item, ty, field))
    .collect()
}

#[inline]
fn invalid_field_value_bytes(ty: &'static str, field: &'static str, value: &[u8]) -> SdkError {
  invalid_field_value(ty, field, String::from_utf8_lossy(value).into_owned())
}

#[inline]
pub(crate) fn append_de_text_field(value: &mut Option<String>, text: Cow<'_, str>) {
  if let Some(value) = value {
    value.push_str(&text);
  } else {
    *value = Some(text.into_owned());
  }
}

#[inline]
pub(crate) fn read_text_child_value<T>(
  xml_reader: &mut XmlReader<'_>,
  end: &[u8],
  ty: &'static str,
  parse_raw: impl FnOnce(&[u8]) -> Option<T>,
  parse_text: impl FnOnce(&str) -> Result<T, SdkError>,
) -> Result<T, SdkError> {
  let text = xml_reader.text_value(end, ty, false)?.unwrap_or_default();
  match parse_raw(text.as_bytes()) {
    Some(value) => Ok(value),
    None => parse_text(&text),
  }
}

macro_rules! number_text_child_reader {
  ($name:ident, $parse_bytes:ident, $ty:ty) => {
    #[inline]
    pub(crate) fn $name<'xml>(
      xml_reader: &mut XmlReader<'xml>,
      end: &[u8],
      ty: &'static str,
      field: &'static str,
    ) -> Result<$ty, SdkError> {
      read_text_child_value(xml_reader, end, ty, $parse_bytes, |value| {
        parse_text_child_value::<$ty>(value, ty, field)
      })
    }
  };
}

number_text_child_reader!(read_u8_text_child_value, parse_u8_bytes, u8);
number_text_child_reader!(read_i8_text_child_value, parse_i8_bytes, i8);
number_text_child_reader!(read_u16_text_child_value, parse_u16_bytes, u16);
number_text_child_reader!(read_i16_text_child_value, parse_i16_bytes, i16);
number_text_child_reader!(read_u32_text_child_value, parse_u32_bytes, u32);
number_text_child_reader!(read_i32_text_child_value, parse_i32_bytes, i32);
number_text_child_reader!(read_u64_text_child_value, parse_u64_bytes, u64);
number_text_child_reader!(read_i64_text_child_value, parse_i64_bytes, i64);

number_text_child_reader!(read_f32_text_child_value, parse_f32_bytes, f32);
number_text_child_reader!(read_f64_text_child_value, parse_f64_bytes, f64);

#[inline]
pub(crate) fn read_enum_text_child_value<'xml, T>(
  xml_reader: &mut XmlReader<'xml>,
  end: &[u8],
  ty: &'static str,
) -> Result<T, SdkError>
where
  T: crate::sdk::SdkEnum,
{
  read_text_child_value(xml_reader, end, ty, T::try_from_xml_bytes, |value| {
    T::from_xml_bytes(value.as_bytes())
  })
}

#[cfg(feature = "parts")]
pub(crate) fn root_element_matches_namespace_local(
  bytes: &[u8],
  namespace_uri: &[u8],
  local_name: &[u8],
) -> Result<bool, SdkError> {
  let mut reader = XmlReader::from_bytes(bytes)?;
  let PayloadEvent::Start(start, _) = reader.next_tag_event()? else {
    return Ok(false);
  };
  let (prefix, root_local_name) = split_qname(start.name());
  Ok(
    root_local_name == local_name
      && start
        .declared_namespace(prefix.unwrap_or_default())?
        .is_some_and(|(uri, _, _)| uri.as_ref() == namespace_uri),
  )
}

fn split_qname(qname: &[u8]) -> (Option<&[u8]>, &[u8]) {
  if let Some(index) = qname.iter().position(|byte| *byte == b':') {
    (Some(&qname[..index]), &qname[index + 1..])
  } else {
    (None, qname)
  }
}

// Most attributes and short text runs are ordinary literals. Keep that
// path inline and share the replacement loop between generated writers.
const ATTR: u8 = 1;
const TEXT: u8 = 2;
static ESCAPE: [u8; 256] = {
  let mut flags = [0; 256];
  flags[b'<' as usize] = ATTR | TEXT;
  flags[b'&' as usize] = ATTR | TEXT;
  flags[b'\r' as usize] = ATTR | TEXT;
  flags[b'"' as usize] = ATTR;
  flags[b'\t' as usize] = ATTR;
  flags[b'\n' as usize] = ATTR;
  flags[b'>' as usize] = TEXT;
  flags
};

#[inline(always)]
fn write_literal<const N: usize>(
  writer: &mut impl std::io::Write,
  bytes: &[u8],
  mask: u8,
) -> Option<std::io::Result<()>> {
  let value: &[u8; N] = bytes.try_into().ok()?;
  let flags = value.iter().fold(0, |flags, &b| flags | ESCAPE[b as usize]);
  (flags & mask == 0).then(|| writer.write_all(value))
}

// XSD counts hexBinary in bytes. User-edited values can still have
// another width or require escaping, so the bound is only a hint.
#[inline(always)]
pub(crate) fn write_hex_attr<const N: usize>(
  writer: &mut impl std::io::Write,
  prefix: &[u8],
  value: Option<&str>,
) -> std::io::Result<()> {
  let Some(value) = value else { return Ok(()) };
  writer.write_all(prefix)?;
  let bytes = value.as_bytes();
  if let Some(result) = write_literal::<N>(writer, bytes, ATTR) {
    result?;
  } else {
    write_escaped_attribute(writer, bytes)?;
  }
  writer.write_all(b"\"")
}

// Repeated values in table cells are often only a few bytes. Let
// Vec copy these at a fixed width, with normal escaping for all others.
#[inline(never)]
pub(crate) fn write_cell_text(
  writer: &mut impl std::io::Write,
  value: &str,
) -> std::io::Result<()> {
  let bytes = value.as_bytes();
  let result = match bytes.len() {
    1 => write_literal::<1>(writer, bytes, TEXT),
    2 => write_literal::<2>(writer, bytes, TEXT),
    3 => write_literal::<3>(writer, bytes, TEXT),
    4 => write_literal::<4>(writer, bytes, TEXT),
    5 => write_literal::<5>(writer, bytes, TEXT),
    6 => write_literal::<6>(writer, bytes, TEXT),
    _ => None,
  };
  if let Some(result) = result {
    result
  } else {
    write_escaped_content_str(writer, value)
  }
}

// One- and three-byte cell values can share a single two- or four-byte
// write with the closing quote. Escape checks still cover every byte.
#[inline(always)]
pub(crate) fn write_cell_attr(
  writer: &mut impl std::io::Write,
  prefix: &[u8],
  value: Option<&str>,
) -> std::io::Result<()> {
  let Some(value) = value else { return Ok(()) };
  writer.write_all(prefix)?;
  let bytes = value.as_bytes();
  match *bytes {
    [a] if ESCAPE[a as usize] & ATTR == 0 => return writer.write_all(&[a, b'"']),
    [a, b, c] if (ESCAPE[a as usize] | ESCAPE[b as usize] | ESCAPE[c as usize]) & ATTR == 0 => {
      return writer.write_all(&[a, b, c, b'"']);
    }
    _ if plain_numeric_span(bytes) => writer.write_all(bytes)?,
    _ => write_escaped_attribute(writer, bytes)?,
  }
  writer.write_all(b"\"")
}

#[inline]
fn plain_attribute_block<const N: usize>(block: &[u8; N]) -> bool {
  // A fixed-size reduction lets LLVM test bytes in parallel. Control
  // characters take the ordinary path, which handles XML whitespace.
  !block.iter().fold(false, |hit, &b| {
    hit | (b < b' ') | (b == b'"') | (b == b'&') | (b == b'<')
  })
}

#[inline(always)]
pub(crate) fn write_bounded_attr(
  writer: &mut impl std::io::Write,
  prefix: &[u8],
  value: Option<&str>,
) -> std::io::Result<()> {
  let Some(value) = value else { return Ok(()) };
  writer.write_all(prefix)?;
  let bytes = value.as_bytes();
  // Two overlapping blocks cover 8–16 bytes, including spaces in font names.
  if (8..=16).contains(&bytes.len())
    && (plain_attribute_block(bytes.first_chunk::<8>().unwrap())
      & plain_attribute_block(bytes.last_chunk::<8>().unwrap()))
  {
    writer.write_all(bytes)?;
  } else {
    write_escaped_attribute(writer, bytes)?;
  }
  writer.write_all(b"\"")
}

#[inline]
pub(crate) fn write_escaped_str<W: std::io::Write>(
  writer: &mut W,
  value: &str,
) -> std::io::Result<()> {
  write_escaped_attribute(writer, value.as_bytes())
}

#[inline]
fn write_escaped_attribute(writer: &mut impl std::io::Write, bytes: &[u8]) -> std::io::Result<()> {
  if let Some(first) = bytes.iter().position(|&b| ESCAPE[b as usize] & ATTR != 0) {
    write_attribute_references(writer, bytes, first)
  } else {
    writer.write_all(bytes)
  }
}

#[inline(never)]
fn write_attribute_references(
  writer: &mut impl std::io::Write,
  mut bytes: &[u8],
  mut pos: usize,
) -> std::io::Result<()> {
  loop {
    if pos != 0 {
      writer.write_all(&bytes[..pos])?;
    }
    // Keep the size of each replacement visible to the writer.
    match bytes[pos] {
      b'<' => writer.write_all(b"&lt;"),
      b'&' => writer.write_all(b"&amp;"),
      b'"' => writer.write_all(b"&quot;"),
      b'\t' => writer.write_all(b"&#9;"),
      b'\n' => writer.write_all(b"&#10;"),
      _ => writer.write_all(b"&#13;"),
    }?;
    bytes = &bytes[pos + 1..];
    let Some(next) = bytes.iter().position(|&b| ESCAPE[b as usize] & ATTR != 0) else {
      return writer.write_all(bytes);
    };
    pos = next;
  }
}

#[inline]
pub(crate) fn write_escaped_content_str<W: std::io::Write>(
  writer: &mut W,
  value: &str,
) -> std::io::Result<()> {
  let bytes = value.as_bytes();
  if is_plain_text(bytes) {
    return writer.write_all(bytes);
  }
  write_content_references(writer, bytes)
}

#[inline]
fn is_plain_text(bytes: &[u8]) -> bool {
  if bytes.len() < 16 {
    bytes.iter().all(|&b| ESCAPE[b as usize] & TEXT == 0)
  } else {
    plain_numeric_span(bytes)
  }
}

// Cached spreadsheet values and ShapeSheet values often hold 17–21 bytes.
// The range '+' through '9' is safe in both content and attributes. Two
// overlapping blocks cover the whole span without reading any padding.
#[inline]
fn plain_numeric_span(bytes: &[u8]) -> bool {
  fn decimal_block(block: &[u8; 16]) -> bool {
    block.iter().map(|b| b.wrapping_sub(b'+')).fold(0, u8::max) <= b'9' - b'+'
  }

  (16..=32).contains(&bytes.len())
    && (decimal_block(bytes.first_chunk().unwrap()) & decimal_block(bytes.last_chunk().unwrap()))
}

#[inline(never)]
fn write_content_references(writer: &mut impl std::io::Write, bytes: &[u8]) -> std::io::Result<()> {
  // A literal CDATA terminator is forbidden even in ordinary character data.
  let mut start = 0;
  if bytes.len() >= 3 {
    for end in memchr::memchr_iter(b'>', bytes) {
      if end >= 2 && &bytes[end - 2..end] == b"]]" {
        write_escaped_content_bytes(writer, &bytes[start..end])?;
        writer.write_all(b"&gt;")?;
        start = end + 1;
      }
    }
  }
  write_escaped_content_bytes(writer, &bytes[start..])
}

#[inline(always)]
fn write_escaped_content_bytes<W: std::io::Write>(
  writer: &mut W,
  bytes: &[u8],
) -> std::io::Result<()> {
  let mut copied = 0;
  for index in memchr::memchr3_iter(b'<', b'&', b'\r', bytes) {
    if copied < index {
      writer.write_all(&bytes[copied..index])?;
    }
    // The other two replacements have the same length.
    match bytes[index] {
      b'<' => writer.write_all(b"&lt;"),
      byte => writer.write_all(if byte == b'&' { b"&amp;" } else { b"&#13;" }),
    }?;
    copied = index + 1;
  }
  writer.write_all(&bytes[copied..])
}

#[inline]
pub(crate) fn write_list_value_with<W, T, WriteValue>(
  writer: &mut W,
  values: &[T],
  mut write_value: WriteValue,
) -> std::io::Result<()>
where
  W: std::io::Write,
  WriteValue: FnMut(&mut W, &T) -> std::io::Result<()>,
{
  let mut values = values.iter();
  if let Some(value) = values.next() {
    write_value(writer, value)?;
    for value in values {
      writer.write_all(b" ")?;
      write_value(writer, value)?;
    }
  }
  Ok(())
}

#[inline]
pub(crate) fn write_list_str_value<W, T>(writer: &mut W, values: &[T]) -> std::io::Result<()>
where
  W: std::io::Write,
  T: AsRef<str>,
{
  let mut iter = values.iter();
  if let Some(first) = iter.next() {
    write_escaped_str(writer, first.as_ref())?;
    for value in iter {
      writer.write_all(b" ")?;
      write_escaped_str(writer, value.as_ref())?;
    }
  }
  Ok(())
}

#[inline]
pub(crate) fn write_list_content_str_value<W, T>(
  writer: &mut W,
  values: &[T],
) -> std::io::Result<()>
where
  W: std::io::Write,
  T: AsRef<str>,
{
  let mut iter = values.iter();
  if let Some(first) = iter.next() {
    write_escaped_content_str(writer, first.as_ref())?;
    for value in iter {
      writer.write_all(b" ")?;
      write_escaped_content_str(writer, value.as_ref())?;
    }
  }
  Ok(())
}

#[inline]
pub(crate) fn write_hyphenation_zone_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::simple_type::HyphenationZoneValue,
) -> std::io::Result<()> {
  use crate::simple_type::HyphenationZoneValue;
  match value {
    HyphenationZoneValue::Measure(value) => write_twips_measure_value(writer, value),
    HyphenationZoneValue::Empty => Ok(()),
    HyphenationZoneValue::Null => writer.write_all(b"null"),
  }
}

#[inline]
pub(crate) fn write_twips_measure_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::simple_type::TwipsMeasureValue,
) -> std::io::Result<()> {
  match value {
    crate::simple_type::TwipsMeasureValue::Twips(value) => write_integer_value(writer, *value),
    crate::simple_type::TwipsMeasureValue::UniversalMeasure(value) => {
      crate::units::write_universal_measure_lexical(writer, *value)
    }
  }
}

#[inline]
pub(crate) fn write_universal_measure_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::units::UniversalMeasureValue,
) -> std::io::Result<()> {
  crate::units::write_universal_measure_lexical(writer, *value)
}

#[inline]
pub(crate) fn write_hps_measure_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::units::HpsMeasureValue,
) -> std::io::Result<()> {
  match value {
    crate::units::HpsMeasureValue::HalfPoints(value) => write_integer_value(writer, *value),
    crate::units::HpsMeasureValue::UniversalMeasure(value) => {
      write_universal_measure_value(writer, value)
    }
  }
}

#[inline]
pub(crate) fn write_signed_hps_measure_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::units::SignedHpsMeasureValue,
) -> std::io::Result<()> {
  match value {
    crate::units::SignedHpsMeasureValue::HalfPoints(value) => write_integer_value(writer, *value),
    crate::units::SignedHpsMeasureValue::UniversalMeasure(value) => {
      write_universal_measure_value(writer, value)
    }
  }
}

#[inline]
pub(crate) fn write_coordinate_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::units::CoordinateValue,
) -> std::io::Result<()> {
  match value {
    crate::units::CoordinateValue::Emu(value) => write_integer_value(writer, *value),
    crate::units::CoordinateValue::UniversalMeasure(value) => {
      write_universal_measure_value(writer, value)
    }
  }
}

#[inline]
pub(crate) fn write_coordinate32_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::units::Coordinate32Value,
) -> std::io::Result<()> {
  match value {
    crate::units::Coordinate32Value::Emu(value) => write_integer_value(writer, *value),
    crate::units::Coordinate32Value::UniversalMeasure(value) => {
      write_universal_measure_value(writer, value)
    }
  }
}

#[inline]
pub(crate) fn write_drawingml_percentage_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::units::DrawingmlPercentageValue,
) -> std::io::Result<()> {
  match value {
    crate::units::DrawingmlPercentageValue::Decimal(value) => write_integer_value(writer, *value),
    crate::units::DrawingmlPercentageValue::PercentString(value) => {
      crate::units::write_percent_lexical(writer, *value)
    }
  }
}

#[inline]
pub(crate) fn write_text_point_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::units::TextPointValue,
) -> std::io::Result<()> {
  match value {
    crate::units::TextPointValue::Points100(value) => write_integer_value(writer, *value),
    crate::units::TextPointValue::UniversalMeasure(value) => {
      write_universal_measure_value(writer, value)
    }
  }
}

#[inline]
pub(crate) fn write_text_bullet_size_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::units::TextBulletSizeValue,
) -> std::io::Result<()> {
  match value {
    crate::units::TextBulletSizeValue::Decimal(value) => write_integer_value(writer, *value),
    crate::units::TextBulletSizeValue::PercentString(value) => {
      crate::units::write_percent_lexical(writer, *value)
    }
  }
}

#[inline]
pub(crate) fn write_signed_twips_measure_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::simple_type::SignedTwipsMeasureValue,
) -> std::io::Result<()> {
  match value {
    crate::simple_type::SignedTwipsMeasureValue::Twips(value) => {
      write_integer_value(writer, *value)
    }
    crate::simple_type::SignedTwipsMeasureValue::UniversalMeasure(value) => {
      crate::units::write_universal_measure_lexical(writer, *value)
    }
  }
}

#[inline]
pub(crate) fn write_decimal_number_or_percent_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::simple_type::DecimalNumberOrPercentValue,
) -> std::io::Result<()> {
  match value {
    crate::simple_type::DecimalNumberOrPercentValue::DecimalNumber(value) => {
      write_integer_value(writer, *value)
    }
    crate::simple_type::DecimalNumberOrPercentValue::Percent(value) => {
      crate::units::write_percent_lexical(writer, *value)
    }
  }
}

#[inline]
pub(crate) fn write_measurement_or_percent_value<W: std::io::Write>(
  writer: &mut W,
  value: &crate::simple_type::MeasurementOrPercentValue,
) -> std::io::Result<()> {
  match value {
    crate::simple_type::MeasurementOrPercentValue::DecimalNumberOrPercent(value) => {
      write_decimal_number_or_percent_value(writer, value)
    }
    crate::simple_type::MeasurementOrPercentValue::UniversalMeasure(value) => {
      crate::units::write_universal_measure_lexical(writer, *value)
    }
  }
}

#[inline]
pub(crate) fn write_xmlns_attrs<const N: usize>(
  writer: &mut impl std::io::Write,
  declarations: &[super::XmlNamespace],
  required: &[(&[u8], &[u8]); N],
) -> std::io::Result<()> {
  if N == 0 && declarations.is_empty() {
    return Ok(());
  }
  write_namespace_declarations(writer, declarations, required)
}

#[inline(never)]
fn write_namespace_declarations<const N: usize>(
  writer: &mut impl std::io::Write,
  declarations: &[super::XmlNamespace],
  required: &[(&[u8], &[u8]); N],
) -> std::io::Result<()> {
  // Explicit declarations take precedence. N is zero for most elements.
  let mut missing = [true; N];
  for declaration in declarations {
    let prefix = match declaration {
      super::XmlNamespace::Known(ns) => {
        writer.write_all(ns.declaration_bytes())?;
        ns.prefix_bytes()
      }
      super::XmlNamespace::Raw(_) => {
        let (prefix, uri) = declaration.parts();
        write_dynamic_xmlns(writer, prefix, uri)?;
        prefix
      }
    };
    for (missing, (key, _)) in missing.iter_mut().zip(required) {
      *missing &= prefix != *key;
    }
  }
  for (missing, (_, attr)) in missing.into_iter().zip(required) {
    if missing {
      writer.write_all(attr)?;
    }
  }
  Ok(())
}

fn write_dynamic_xmlns(
  writer: &mut impl std::io::Write,
  prefix: &[u8],
  uri: &[u8],
) -> std::io::Result<()> {
  if prefix.is_empty() {
    writer.write_all(b" xmlns=\"")?;
  } else {
    writer.write_all(b" xmlns:")?;
    writer.write_all(prefix)?;
    writer.write_all(b"=\"")?;
  }
  // Scan long URIs in whole blocks, overlapping the last one if needed.
  let (blocks, _) = uri.as_chunks::<16>();
  if blocks.is_empty()
    || !blocks.iter().all(plain_attribute_block)
    || !plain_attribute_block(uri.last_chunk::<16>().unwrap())
  {
    write_escaped_attribute(writer, uri)?;
  } else {
    writer.write_all(uri)?;
  }
  writer.write_all(b"\"")
}

#[cfg(test)]
mod tests {
  mod reader;

  use super::{
    PayloadEvent, XmlReader, parse_bytes_list_attr, parse_u32_bytes, write_escaped_content_str,
    write_escaped_str, write_xmlns_attrs,
  };
  use crate::common::XmlNamespace;
  use crate::namespaces::XmlKnownNamespace;

  #[test]
  fn required_namespaces_follow_explicit_declarations_without_rebinding_them() {
    let required: [(&[u8], &[u8]); 2] = [
      (b"", br#" xmlns="urn:default""#),
      (b"a", XmlKnownNamespace::A.declaration_bytes()),
    ];
    let mut output = Vec::new();
    write_xmlns_attrs(&mut output, &[], &required).unwrap();
    assert_eq!(
      output,
      br#" xmlns="urn:default" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main""#
    );
    output.clear();
    let declarations = [
      XmlNamespace::known(XmlKnownNamespace::A),
      XmlNamespace::raw("", "urn:replacement"),
      XmlNamespace::raw("link", "urn:other"),
    ];
    write_xmlns_attrs(&mut output, &declarations, &required).unwrap();
    assert_eq!(
      output,
      br#" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns="urn:replacement" xmlns:link="urn:other""#
    );
    output.clear();
    write_xmlns_attrs(&mut output, &[XmlNamespace::raw("a", "urn:alt")], &required).unwrap();
    assert_eq!(output, br#" xmlns:a="urn:alt" xmlns="urn:default""#);
  }

  #[test]
  fn dynamic_namespace_values_obey_attribute_escaping_at_every_offset() {
    let mut output = Vec::new();
    let mut expected = Vec::new();
    for len in [1, 15, 16, 17, 31, 32, 33, 64, 65, 129] {
      for c in ['<', '&', '"', '\t', '\r', '\n', ' ', '%', '>', '\'', '图'] {
        for at in 0..len {
          let uri = format!("{}{}{}", "a".repeat(at), c, "b".repeat(len - 1 - at));
          output.clear();
          expected.clear();
          expected.extend_from_slice(b" xmlns:q=\"");
          write_escaped_str(&mut expected, &uri).unwrap();
          expected.push(b'"');
          write_xmlns_attrs(&mut output, &[XmlNamespace::raw("q", uri)], &[]).unwrap();
          assert_eq!(output, expected, "{c:?} at {at} of {len}");
        }
      }
    }
  }

  fn parse_u32_list_attr(xml: &str) -> Vec<u32> {
    let mut reader = XmlReader::from_bytes(xml.as_bytes()).unwrap();
    let PayloadEvent::Start(event, true) = reader.next().expect("empty event") else {
      panic!("expected empty element");
    };
    let attr = event
      .attributes()
      .next()
      .expect("attribute")
      .expect("valid attribute");
    parse_bytes_list_attr(&attr, "Test", "a", parse_u32_bytes).expect("parsed list")
  }

  #[test]
  fn static_list_attr_parses_raw_and_escaped_values() {
    assert_eq!(parse_u32_list_attr("<x a=\"1 2 3\"/>"), vec![1, 2, 3]);
    assert_eq!(parse_u32_list_attr("<x a=\"1&#32;2 3\"/>"), vec![1, 2, 3]);
  }

  #[test]
  fn text_escaping_at_block_boundaries() {
    for len in [1, 15, 16, 17, 21, 31, 32, 33, 64] {
      let digits = "1".repeat(len);
      for pos in 0..len {
        for (raw, escaped) in [
          ("&", "&amp;"),
          ("<", "&lt;"),
          ("\r", "&#13;"),
          (">", ">"),
          ("]]>", "]]&gt;"),
          ("字", "字"),
        ] {
          let (before, after) = digits.split_at(pos);
          let after = &after[raw.len().min(after.len())..];
          let mut out = Vec::new();
          write_escaped_content_str(&mut out, &format!("{before}{raw}{after}")).unwrap();
          assert_eq!(out, format!("{before}{escaped}{after}").as_bytes());
        }
      }
    }
  }

  #[test]
  fn xml_writer_escapes_attributes_and_content() {
    let mut attr = Vec::new();
    write_escaped_str(&mut attr, r#"<tag attr="one&two">'text'</tag>"#).expect("write attr");
    assert_eq!(
      String::from_utf8(attr).expect("utf-8 attr"),
      "&lt;tag attr=&quot;one&amp;two&quot;>'text'&lt;/tag>"
    );

    let mut attr = Vec::new();
    write_escaped_str(&mut attr, "a\tb\nc\r\nd &#9;").expect("write attr");
    assert_eq!(
      String::from_utf8(attr).expect("utf-8 attr"),
      "a&#9;b&#10;c&#13;&#10;d &amp;#9;"
    );

    let mut content = Vec::new();
    write_escaped_content_str(&mut content, r#"<tag attr="one&two">'text'</tag>"#)
      .expect("write content");
    assert_eq!(
      String::from_utf8(content).expect("utf-8 content"),
      r#"&lt;tag attr="one&amp;two">'text'&lt;/tag>"#
    );

    let mut content = Vec::new();
    write_escaped_content_str(&mut content, "a\tb\nc\r\nd\re").expect("write content");
    assert_eq!(
      String::from_utf8(content).expect("utf-8 content"),
      "a\tb\nc&#13;\nd&#13;e"
    );
  }

  #[test]
  fn specialized_writers_use_the_same_escaping_at_every_byte_position() {
    type AttrWriter = fn(&mut Vec<u8>, &[u8], Option<&str>) -> std::io::Result<()>;
    let writers: [AttrWriter; 7] = [
      super::write_cell_attr,
      super::write_bounded_attr,
      super::write_hex_attr::<2>,
      super::write_hex_attr::<4>,
      super::write_hex_attr::<6>,
      super::write_hex_attr::<8>,
      super::write_hex_attr::<20>,
    ];
    let prefix = b" a=\"";
    for write in writers {
      let mut out = Vec::new();
      write(&mut out, prefix, None).unwrap();
      assert!(out.is_empty());
      write(&mut out, prefix, Some("")).unwrap();
      assert_eq!(out, b" a=\"\"");
    }
    for width in 1..=33 {
      for at in 0..width {
        for item in ["1", " ", "<", ">", "&", "\"", "\r", "\n", "\t", "字", "]]>"] {
          let value = format!("{}{item}{}", "3".repeat(at), "2".repeat(width - at - 1));
          let mut normal = prefix.to_vec();
          let mut short = Vec::new();
          write_escaped_str(&mut normal, &value).unwrap();
          normal.push(b'"');
          for write in writers {
            short.clear();
            write(&mut short, prefix, Some(&value)).unwrap();
            assert_eq!(short, normal, "attribute {value:?}");
          }
          normal.clear();
          short.clear();
          write_escaped_content_str(&mut normal, &value).unwrap();
          super::write_cell_text(&mut short, &value).unwrap();
          assert_eq!(short, normal, "text {value:?}");
        }
      }
    }
  }

  #[test]
  fn xml_writer_whitespace_round_trips_through_reader() {
    let value = " \t a  b \nc\r\nd\re &#9; ";

    let mut xml = b"<x a=\"".to_vec();
    write_escaped_str(&mut xml, value).expect("write attr");
    xml.extend_from_slice(b"\"/>");
    let mut reader = XmlReader::from_bytes(&xml).unwrap();
    let PayloadEvent::Start(event, true) = reader.next().expect("empty event") else {
      panic!("expected empty element");
    };
    let attr = event
      .attributes()
      .next()
      .expect("attribute")
      .expect("valid attribute");
    let read_back = attr.decode().expect("decode attr");
    assert_eq!(read_back, value);

    let mut xml = b"<t>".to_vec();
    write_escaped_content_str(&mut xml, value).expect("write content");
    xml.extend_from_slice(b"</t>");
    let mut reader = XmlReader::from_bytes(&xml).unwrap();
    let PayloadEvent::Start(start, false) = reader.next().expect("start event") else {
      panic!("expected start element");
    };
    let read_back = reader.read_text(start.name(), "T").expect("read text");
    assert_eq!(read_back, value);
  }
}
