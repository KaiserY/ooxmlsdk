//! Attribute names and values borrow the validated start tag. Only values
//! containing a reference or XML whitespace need a normalization buffer.

use super::{
  SdkError, escape, invalid_field_value, is_space, parse_f32_bytes, parse_f64_bytes,
  parse_i8_bytes, parse_i16_bytes, parse_i32_bytes, parse_i64_bytes, parse_u8_bytes,
  parse_u16_bytes, parse_u32_bytes, parse_u64_bytes,
};

#[derive(Clone, Copy)]
pub(crate) struct Attribute<'a> {
  pub(crate) key: &'a [u8],
  pub(crate) value: &'a str,
}

impl<'a> Attribute<'a> {
  #[inline]
  pub(crate) fn decode(self) -> Result<std::borrow::Cow<'a, str>, SdkError> {
    escape::attribute(self.value)
  }
}

macro_rules! number_attr_parser {
  ($attr_name:ident, $bytes_name:ident, $ty:ty) => {
    #[inline(never)]
    pub(crate) fn $attr_name(
      &self,
      ty: &'static str,
      field: &'static str,
    ) -> Result<$ty, SdkError> {
      if let Some(value) = $bytes_name(self.value.as_bytes()) {
        return Ok(value);
      }

      let value = self.decode()?;
      $bytes_name(value.as_bytes()).ok_or_else(|| invalid_field_value(ty, field, value))
    }
  };
}

impl Attribute<'_> {
  #[inline(never)]
  pub(crate) fn string(&self) -> Result<String, SdkError> {
    Ok(self.decode()?.into_owned())
  }

  number_attr_parser!(parse_u8, parse_u8_bytes, u8);
  number_attr_parser!(parse_i8, parse_i8_bytes, i8);
  number_attr_parser!(parse_u16, parse_u16_bytes, u16);
  number_attr_parser!(parse_i16, parse_i16_bytes, i16);
  number_attr_parser!(parse_u32, parse_u32_bytes, u32);
  number_attr_parser!(parse_i32, parse_i32_bytes, i32);
  number_attr_parser!(parse_u64, parse_u64_bytes, u64);
  number_attr_parser!(parse_i64, parse_i64_bytes, i64);
  number_attr_parser!(parse_f32, parse_f32_bytes, f32);
  number_attr_parser!(parse_f64, parse_f64_bytes, f64);

  #[inline(never)]
  pub(crate) fn parse_enum<T>(&self) -> Result<T, SdkError>
  where
    T: crate::sdk::SdkEnum,
  {
    if let Some(value) = T::try_from_xml_bytes(self.value.as_bytes()) {
      return Ok(value);
    }

    let value = self.decode()?;
    T::from_xml_bytes(value.as_bytes())
  }

  #[inline(never)]
  pub(crate) fn parse_with<T, E>(
    &self,
    ty: &'static str,
    field: &'static str,
    parse: impl Fn(&[u8]) -> Result<T, E>,
  ) -> Result<T, SdkError> {
    if let Ok(value) = parse(self.value.as_bytes()) {
      return Ok(value);
    }
    let value = self.decode()?;
    parse(value.as_bytes()).map_err(|_| invalid_field_value(ty, field, value))
  }
}

pub(crate) struct Attributes<'a>(pub(super) &'a str);

impl<'a> Iterator for Attributes<'a> {
  type Item = Result<Attribute<'a>, SdkError>;

  // This loop is shared by thousands of schema types.
  #[inline(never)]
  fn next(&mut self) -> Option<Self::Item> {
    let input = self.0;
    if input.is_empty() {
      return None;
    }
    self.0 = "";
    let bytes = input.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() && is_space(bytes[pos]) {
      pos += 1;
    }
    if pos == bytes.len() {
      return None;
    }
    if pos == 0 {
      return Some(Err(SdkError::XmlError("expected space before attribute")));
    }
    let first = pos;
    while pos < bytes.len() && bytes[pos] != b'=' && !is_space(bytes[pos]) {
      pos += 1;
    }
    let key = &bytes[first..pos];
    while pos < bytes.len() && is_space(bytes[pos]) {
      pos += 1;
    }
    if key.is_empty() || bytes.get(pos) != Some(&b'=') {
      return Some(Err(SdkError::XmlError("expected attribute name and '='")));
    }
    pos += 1;
    while pos < bytes.len() && is_space(bytes[pos]) {
      pos += 1;
    }
    let Some(quote @ (b'"' | b'\'')) = bytes.get(pos).copied() else {
      return Some(Err(SdkError::XmlError("expected quoted attribute value")));
    };
    pos += 1;
    let Some(len) = memchr::memchr(quote, &bytes[pos..]) else {
      return Some(Err(SdkError::XmlError("unclosed attribute value")));
    };
    let value = &input[pos..pos + len];
    self.0 = &input[pos + len + 1..];
    Some(Ok(Attribute { key, value }))
  }
}
