//! XML 1.0 normalizes literal line endings before expanding references. A
//! character produced by a reference must never be normalized a second time.

use super::{Cow, SdkError};

#[inline]
pub(super) fn text(input: &str) -> Result<Cow<'_, str>, SdkError> {
  match memchr::memchr2(b'&', b'\r', input.as_bytes()) {
    None => Ok(Cow::Borrowed(input)),
    Some(first) => expand::<false, true>(input, first),
  }
}

#[inline]
pub(super) fn cdata(input: &str) -> Result<Cow<'_, str>, SdkError> {
  match memchr::memchr(b'\r', input.as_bytes()) {
    None => Ok(Cow::Borrowed(input)),
    Some(first) => expand::<false, false>(input, first),
  }
}

#[inline]
pub(crate) fn attribute(input: &str) -> Result<Cow<'_, str>, SdkError> {
  match input
    .as_bytes()
    .iter()
    .position(|b| matches!(b, b'&' | b'\r' | b'\n' | b'\t'))
  {
    None => Ok(Cow::Borrowed(input)),
    Some(first) => expand::<true, true>(input, first),
  }
}

#[inline(never)]
fn expand<const ATTR: bool, const REFS: bool>(
  input: &str,
  first: usize,
) -> Result<Cow<'_, str>, SdkError> {
  let mut out = String::with_capacity(input.len());
  let bytes = input.as_bytes();
  let mut start = 0;
  let mut pos = first;
  while pos < bytes.len() {
    match bytes[pos] {
      b'&' if REFS => {
        out.push_str(&input[start..pos]);
        pos += 1;
        let end = memchr::memchr(b';', &bytes[pos..])
          .ok_or(SdkError::XmlError("unclosed entity reference"))?
          + pos;
        out.push(reference(&input[pos..end])?);
        pos = end + 1;
      }
      b'\r' => {
        out.push_str(&input[start..pos]);
        out.push(if ATTR { ' ' } else { '\n' });
        pos += 1 + usize::from(bytes.get(pos + 1) == Some(&b'\n'));
      }
      b'\n' | b'\t' if ATTR => {
        out.push_str(&input[start..pos]);
        out.push(' ');
        pos += 1;
      }
      _ => {
        pos += 1;
        continue;
      }
    }
    start = pos;
  }
  out.push_str(&input[start..]);
  Ok(Cow::Owned(out))
}

fn reference(name: &str) -> Result<char, SdkError> {
  match name {
    "amp" => Ok('&'),
    "lt" => Ok('<'),
    "gt" => Ok('>'),
    "apos" => Ok('\''),
    "quot" => Ok('"'),
    _ => {
      let (digits, radix) = if let Some(hex) = name.strip_prefix("#x") {
        (hex, 16)
      } else if let Some(decimal) = name.strip_prefix('#') {
        (decimal, 10)
      } else {
        return Err(SdkError::XmlError("unknown XML entity"));
      };
      if !digits.starts_with(['+', '-'])
        && let Ok(n) = u32::from_str_radix(digits, radix)
        && n != 0
        && let Some(c) = char::from_u32(n)
      {
        return Ok(c);
      }
      Err(SdkError::XmlError("invalid character reference"))
    }
  }
}
