//! UTF-8 token boundaries shared by package parts and buffered input. Every
//! split is at ASCII punctuation. The full token remains available for raw XML.

use super::{PayloadEvent, SdkError, StartTag, escape, is_space, unexpected_eof};

#[derive(Clone, Copy)]
pub(super) enum Kind {
  Start(usize, bool),
  End,
  Text,
  CData,
  Misc,
  Eof,
}

#[derive(Clone, Copy)]
pub(super) struct Token<'a> {
  pub(super) kind: Kind,
  pub(super) raw: &'a str,
}

impl<'a> Token<'a> {
  pub(super) const EOF: Self = Self {
    kind: Kind::Eof,
    raw: "",
  };

  #[inline]
  pub(super) fn start(self, name_end: usize) -> StartTag<'a> {
    StartTag {
      raw: self.raw.into(),
      name_end,
    }
  }

  #[inline]
  pub(super) fn end_name(self) -> &'a str {
    self.raw[2..self.raw.len() - 1].trim_end_matches([' ', '\t', '\r', '\n'])
  }

  #[inline]
  pub(super) fn event(self) -> Result<Option<PayloadEvent<'a>>, SdkError> {
    Ok(Some(match self.kind {
      Kind::Start(end, empty) => PayloadEvent::Start(self.start(end), empty),
      Kind::End => PayloadEvent::End(self.end_name().into()),
      Kind::Text => PayloadEvent::Text(escape::text(self.raw)?),
      Kind::CData => PayloadEvent::Text(escape::cdata(&self.raw[9..self.raw.len() - 3])?),
      Kind::Misc => return Ok(None),
      Kind::Eof => PayloadEvent::Eof,
    }))
  }
}

#[derive(Default)]
pub(super) struct Markup {
  // Resume at the first unexamined byte when a stream block ends inside
  // a quoted value, processing instruction, CDATA section or comment.
  pos: usize,
  name_end: usize,
  quote: Option<u8>,
  subset: Subset,
}

#[derive(Default)]
enum Subset {
  #[default]
  Outside,
  Inside,
  Comment,
  Instruction,
}

impl Markup {
  // Stream calls end at a candidate '>'. The slice path may include the rest
  // of the document. Both use the same rules to decide which '>' closes it.
  #[inline]
  pub(super) fn scan(&mut self, bytes: &[u8]) -> Result<Option<(usize, Kind)>, SdkError> {
    match bytes {
      [b'<', b'/', ..] => {
        let end = memchr::memchr(b'>', bytes).ok_or_else(|| unexpected_eof("end tag"))?;
        if end <= 2 {
          return Err(SdkError::XmlError("missing end tag name"));
        }
        Ok(Some((end + 1, Kind::End)))
      }
      [b'<', b'!' | b'?', ..] => self.special(bytes),
      _ => {
        if self.name_end == 0 {
          let mut end = 1;
          while end < bytes.len() && !matches!(bytes[end], b'/' | b'>') && !is_space(bytes[end]) {
            end += 1;
          }
          if end == 1 || end == bytes.len() {
            return Err(SdkError::XmlError("missing element name"));
          }
          if bytes[end] == b'>' {
            return Ok(Some((end + 1, Kind::Start(end, false))));
          }
          if bytes[end] == b'/' && bytes.get(end + 1) == Some(&b'>') {
            return Ok(Some((end + 2, Kind::Start(end, true))));
          }
          self.name_end = end;
          self.pos = end;
        }
        Ok(
          self
            .find_end::<false>(bytes)
            .map(|pos| (pos + 1, Kind::Start(self.name_end, bytes[pos - 1] == b'/'))),
        )
      }
    }
  }

  #[inline]
  fn find_end<const DTD: bool>(&mut self, bytes: &[u8]) -> Option<usize> {
    if let Some(quote) = self.quote.take() {
      self.skip_quoted(bytes, quote)?;
    }
    while self.pos < bytes.len() {
      if DTD {
        let suffix: Option<&[u8]> = match self.subset {
          Subset::Comment => Some(b"-->"),
          Subset::Instruction => Some(b"?>"),
          _ => None,
        };
        if let Some(suffix) = suffix {
          self.pos = self.through(bytes, suffix)?;
          self.subset = Subset::Inside;
          continue;
        }
      }
      match bytes[self.pos] {
        b'>' if !DTD || matches!(self.subset, Subset::Outside) => return Some(self.pos),
        quote @ (b'"' | b'\'') => {
          self.pos += 1;
          self.skip_quoted(bytes, quote)?;
          continue;
        }
        b'[' if DTD => self.subset = Subset::Inside,
        b']' if DTD => self.subset = Subset::Outside,
        b'<' if DTD && bytes[self.pos..].starts_with(b"<!--") => {
          self.pos += 4;
          self.subset = Subset::Comment;
          continue;
        }
        b'<' if DTD && bytes[self.pos..].starts_with(b"<?") => {
          self.pos += 2;
          self.subset = Subset::Instruction;
          continue;
        }
        _ => {}
      }
      self.pos += 1;
    }
    None
  }

  #[inline]
  fn skip_quoted(&mut self, bytes: &[u8], quote: u8) -> Option<()> {
    let Some(len) = memchr::memchr(quote, &bytes[self.pos..]) else {
      self.pos = bytes.len();
      self.quote = Some(quote);
      return None;
    };
    self.pos += len + 1;
    Some(())
  }

  // Only '>' can end a partial block. It is always the last byte of
  // the delimiter, so the next search never needs to rescan old bytes.
  fn through(&mut self, bytes: &[u8], suffix: &[u8]) -> Option<usize> {
    let from = self.pos;
    self.pos = bytes.len();
    memchr::memmem::find(&bytes[from..], suffix).map(|len| from + len + suffix.len())
  }

  #[inline(never)]
  fn special(&mut self, bytes: &[u8]) -> Result<Option<(usize, Kind)>, SdkError> {
    let (prefix, suffix, kind): (usize, &[u8], _) = if bytes.starts_with(b"<?") {
      (2, b"?>", Kind::Misc)
    } else if bytes.starts_with(b"<!--") {
      (4, b"-->", Kind::Misc)
    } else if bytes.starts_with(b"<![CDATA[") {
      (9, b"]]>", Kind::CData)
    } else if bytes.starts_with(b"<!DOCTYPE") {
      // Skip the declaration only. DTD-defined entities are never expanded.
      if self.pos == 0 {
        let name = bytes[9..].iter().position(|&b| !is_space(b));
        let Some(pos) = name.filter(|&i| i != 0 && !matches!(bytes[9 + i], b'[' | b'>')) else {
          return Err(SdkError::XmlError("missing DOCTYPE name"));
        };
        self.pos = 9 + pos;
      }
      return Ok(
        self
          .find_end::<true>(bytes)
          .map(|pos| (pos + 1, Kind::Misc)),
      );
    } else {
      return Err(SdkError::XmlError("invalid XML declaration"));
    };
    self.pos = self.pos.max(prefix);
    Ok(self.through(bytes, suffix).map(|end| (end, kind)))
  }
}

// Match a complete text-only child without changing the open-element stack.
// An attribute, another token or a buffer boundary leaves it for next().
#[inline]
pub(super) fn plain_text_range(
  bytes: &[u8],
  open: &str,
  close: &str,
) -> Option<std::ops::Range<usize>> {
  let body = bytes.strip_prefix(open.as_bytes())?;
  let len = memchr::memchr(b'<', body)?;
  (len != 0 && body[len..].starts_with(close.as_bytes())).then_some(open.len()..open.len() + len)
}

pub(super) struct Scanner<'a> {
  rest: &'a str,
  open: Vec<&'a str>,
}

impl<'a> Scanner<'a> {
  pub(super) fn new(xml: &'a str) -> Self {
    Self {
      rest: xml.strip_prefix('\u{feff}').unwrap_or(xml),
      open: Vec::new(),
    }
  }

  pub(super) fn remaining(&self) -> usize {
    self.rest.len()
  }

  #[inline]
  pub(super) fn plain_text_child(&mut self, open: &str, close: &str) -> Option<&'a str> {
    let range = plain_text_range(self.rest.as_bytes(), open, close)?;
    let (element, rest) = self.rest.split_at(range.end + close.len());
    self.rest = rest;
    Some(&element[range])
  }

  #[inline]
  pub(super) fn next(&mut self) -> Result<Token<'a>, SdkError> {
    let bytes = self.rest.as_bytes();
    if bytes.is_empty() {
      return Ok(Token::EOF);
    }
    // The opening tag already supplies the length of the expected close.
    // Fall back to full scanning for whitespace or mismatches.
    if bytes.starts_with(b"</")
      && let Some(&name) = self.open.last()
    {
      let end = name.len() + 2;
      if bytes.get(end) == Some(&b'>') && &bytes[2..end] == name.as_bytes() {
        let (raw, rest) = self.rest.split_at(end + 1);
        self.open.pop();
        self.rest = rest;
        return Ok(Token {
          kind: Kind::End,
          raw,
        });
      }
    }
    let (len, kind) = if bytes[0] == b'<' {
      Markup::default()
        .scan(bytes)?
        .ok_or_else(|| unexpected_eof("XML markup"))?
    } else {
      (
        memchr::memchr(b'<', bytes).unwrap_or(bytes.len()),
        Kind::Text,
      )
    };
    let (raw, rest) = self.rest.split_at(len);
    self.rest = rest;
    let token = Token { kind, raw };
    match kind {
      Kind::Start(end, false) => self.open.push(&raw[1..end]),
      Kind::End => {
        let found = token.end_name();
        let expected = self.open.pop();
        if expected != Some(found) {
          return Err(mismatch(expected.unwrap_or_default(), found));
        }
      }
      _ => {}
    }
    Ok(token)
  }

  // Most text-only elements contain a single literal span and their end tag.
  // No cursor changes until the next complete tag is known to match.
  #[inline]
  pub(super) fn try_leaf(&mut self, end: &[u8]) -> Option<&'a str> {
    let pos = memchr::memchr(b'<', self.rest.as_bytes())?;
    if pos == 0 {
      return None;
    }
    let (value, tag) = self.rest.split_at(pos);
    let name = *self.open.last()?;
    if name.as_bytes() != end {
      return None;
    }
    self.rest = tag
      .strip_prefix("</")?
      .strip_prefix(name)?
      .strip_prefix('>')?;
    self.open.pop();
    Some(value)
  }

  pub(super) fn read_through_end(&mut self, end: &[u8]) -> Result<&'a str, SdkError> {
    let start = self.rest;
    let depth = self.open.len();
    loop {
      let token = self.next()?;
      match token.kind {
        Kind::End if self.open.len() + 1 == depth && token.end_name().as_bytes() == end => {
          return Ok(&start[..start.len() - self.rest.len()]);
        }
        Kind::Eof => return Err(unexpected_eof("raw element")),
        _ => {}
      }
    }
  }
}

#[cold]
pub(super) fn mismatch(expected: &str, found: &str) -> SdkError {
  SdkError::MismatchError {
    expected: expected.to_owned(),
    found: found.to_owned(),
  }
}
