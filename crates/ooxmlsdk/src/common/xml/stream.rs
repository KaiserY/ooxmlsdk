//! Incremental input. Keep one token and the open names, regardless of document
//! size. Never consume bytes past the requested token or the end of the root.

use std::io::BufRead;

use super::{
  SdkError, escape,
  scanner::{Kind, Markup, Token, mismatch, plain_text_range},
  unexpected_eof,
};

// Erase the reader type at the token boundary, so BufRead calls can inline
// without specializing any of the generated schema parsers.
pub(super) trait Stream {
  fn next(&mut self) -> Result<Token<'_>, SdkError>;
  fn plain_text_child(&mut self, open: &str, close: &str) -> Result<Option<String>, SdkError>;
}

pub(super) struct Buffered<R> {
  reader: R,
  buffer: Vec<u8>,
  names: String,
  offsets: Vec<usize>,
  first: bool,
}

impl<R: BufRead> Buffered<R> {
  pub(super) fn new(reader: R) -> Self {
    Self {
      reader,
      buffer: Vec::new(),
      names: String::new(),
      offsets: Vec::new(),
      first: true,
    }
  }

  fn read_markup(&mut self) -> Result<Kind, SdkError> {
    let mut markup = Markup::default();
    loop {
      if self.reader.read_until(b'>', &mut self.buffer)? == 0 || self.buffer.last() != Some(&b'>') {
        return Err(unexpected_eof("XML markup"));
      }
      if let Some((_, kind)) = markup.scan(&self.buffer)? {
        return Ok(kind);
      }
    }
  }

  fn read_text(&mut self) -> Result<(), SdkError> {
    loop {
      let chunk = self.reader.fill_buf()?;
      if chunk.is_empty() {
        return Ok(());
      }
      if let Some(end) = memchr::memchr(b'<', chunk) {
        self.buffer.extend_from_slice(&chunk[..end]);
        self.reader.consume(end);
        return Ok(());
      }
      self.buffer.extend_from_slice(chunk);
      let len = chunk.len();
      self.reader.consume(len);
    }
  }
}

impl<R: BufRead> Stream for Buffered<R> {
  fn plain_text_child(&mut self, open: &str, close: &str) -> Result<Option<String>, SdkError> {
    let chunk = self.reader.fill_buf()?;
    let Some(range) = plain_text_range(chunk, open, close) else {
      return Ok(None);
    };
    let consumed = range.end + close.len();
    let value = escape::text(std::str::from_utf8(&chunk[range])?)?.into_owned();
    self.reader.consume(consumed);
    Ok(Some(value))
  }

  fn next(&mut self) -> Result<Token<'_>, SdkError> {
    self.buffer.clear();
    let first = std::mem::take(&mut self.first);
    let chunk = self.reader.fill_buf()?;
    let Some(&byte) = chunk.first() else {
      return Ok(Token::EOF);
    };
    // Most tokens fit in the current block. Scan them once, falling back
    // to the incremental path for split tokens and incomplete prefixes.
    let complete = if byte == b'<' {
      Markup::default().scan(chunk).ok().flatten()
    } else {
      memchr::memchr(b'<', chunk).map(|len| (len, Kind::Text))
    };
    let kind = if let Some((len, kind)) = complete {
      self.buffer.extend_from_slice(&chunk[..len]);
      self.reader.consume(len);
      kind
    } else if byte == b'<' {
      self.read_markup()?
    } else {
      self.read_text()?;
      Kind::Text
    };
    let raw = std::str::from_utf8(&self.buffer)?;
    let raw = if first {
      raw.strip_prefix('\u{feff}').unwrap_or(raw)
    } else {
      raw
    };
    let token = Token { raw, kind };
    match kind {
      Kind::Start(end, false) => {
        self.offsets.push(self.names.len());
        self.names.push_str(&raw[1..end]);
      }
      Kind::End => {
        let name = token.end_name();
        let Some(start) = self.offsets.pop() else {
          return Err(mismatch("", name));
        };
        let expected = &self.names[start..];
        if expected != name {
          return Err(mismatch(expected, name));
        }
        self.names.truncate(start);
      }
      _ => {}
    }
    Ok(token)
  }
}
