//! The source changes how long an event can borrow its input. Generated
//! schema code sees one reader, including its namespace scope and lookahead.

use super::{
  Cow, PayloadEvent, ReadContext, SdkError, StartTag, escape,
  scanner::{Kind, Scanner},
  stream::{Buffered, Stream},
  unexpected_eof, unexpected_tag, xml_local_name,
};
use std::io::BufRead;

enum Source<'xml> {
  Part(Scanner<'xml>),
  Stream(Box<dyn Stream + 'xml>),
}

pub struct XmlReader<'xml> {
  source: Source<'xml>,
  pending: Option<PayloadEvent<'xml>>,
  pub(crate) context: ReadContext,
}

impl<'xml> XmlReader<'xml> {
  pub(crate) fn from_bytes(bytes: &'xml [u8]) -> Result<Self, SdkError> {
    Ok(Self::from_str(std::str::from_utf8(bytes)?))
  }

  #[inline]
  pub(crate) fn from_str(text: &'xml str) -> Self {
    Self::new(Source::Part(Scanner::new(text)))
  }

  // A Cursor or a small part in a BufReader can borrow the first buffer.
  // Commit only after a complete root, leaving any following bytes untouched.
  pub(crate) fn try_buffered<T>(
    bytes: &'xml [u8],
    root: &[u8],
    parse: impl FnOnce(&mut Self) -> Result<T, SdkError>,
  ) -> Option<(T, usize)> {
    let tail = bytes.trim_ascii_end().strip_suffix(b">")?.trim_ascii_end();
    if !tail.ends_with(root) && !tail.ends_with(b"/") {
      return None;
    }
    let mut reader = Self::from_bytes(bytes).ok()?;
    let value = parse(&mut reader).ok()?;
    let Source::Part(scanner) = reader.source else {
      return None;
    };
    Some((value, bytes.len() - scanner.remaining()))
  }

  pub(crate) fn from_reader(reader: impl BufRead + 'xml) -> Self {
    Self::new(Source::Stream(Box::new(Buffered::new(reader))))
  }

  fn new(source: Source<'xml>) -> Self {
    Self {
      source,
      pending: None,
      context: ReadContext::default(),
    }
  }

  pub(crate) fn root(
    &mut self,
    owner: &'static str,
    local_name: &'static [u8],
    preparse: bool,
  ) -> Result<(StartTag<'xml>, bool), SdkError> {
    let PayloadEvent::Start(start, empty) = self.next_tag_event()? else {
      return Err(unexpected_eof(owner));
    };
    if xml_local_name(start.name()) != local_name {
      return Err(unexpected_tag(owner, owner, start.name()));
    }
    if preparse {
      self.context.enter_root_scope(empty);
    } else {
      self.enter_root(&start, empty)?;
    }
    Ok((start, empty))
  }

  pub(crate) fn enter_root(&mut self, start: &StartTag<'_>, empty: bool) -> Result<(), SdkError> {
    self.context.enter_root(start, empty)
  }

  pub(crate) fn next(&mut self) -> Result<PayloadEvent<'xml>, SdkError> {
    if let Some(event) = self.pending.take() {
      return Ok(event);
    }
    match &mut self.source {
      Source::Part(scanner) => loop {
        if let Some(event) = scanner.next()?.event()? {
          return Ok(event);
        }
      },
      Source::Stream(stream) => loop {
        if let Some(event) = stream.next()?.event()? {
          return Ok(event.into_owned());
        }
      },
    }
  }

  pub(crate) fn next_tag_event(&mut self) -> Result<PayloadEvent<'xml>, SdkError> {
    if let Some(event @ (PayloadEvent::Start(_, _) | PayloadEvent::End(_) | PayloadEvent::Eof)) =
      self.pending.take()
    {
      return Ok(event);
    }
    match &mut self.source {
      Source::Part(scanner) => loop {
        let token = scanner.next()?;
        match token.kind {
          Kind::Start(end, empty) => return Ok(PayloadEvent::Start(token.start(end), empty)),
          Kind::End => return Ok(PayloadEvent::End(token.end_name().into())),
          Kind::Eof => return Ok(PayloadEvent::Eof),
          _ => {}
        }
      },
      Source::Stream(stream) => loop {
        let token = stream.next()?;
        match token.kind {
          Kind::Start(end, empty) => {
            return Ok(PayloadEvent::Start(token.start(end).into_owned(), empty));
          }
          Kind::End => return Ok(PayloadEvent::End(Cow::Owned(token.end_name().to_owned()))),
          Kind::Eof => return Ok(PayloadEvent::Eof),
          _ => {}
        }
      },
    }
  }

  #[inline]
  pub(crate) fn read_child<T: crate::sdk::SdkType>(
    &mut self,
    start: StartTag<'xml>,
    empty: bool,
  ) -> Result<T, SdkError> {
    T::read_inner(self, start, empty)
  }

  pub(crate) fn next_child(
    &mut self,
    end: &[u8],
    owner: &'static str,
  ) -> Result<Option<(StartTag<'xml>, bool)>, SdkError> {
    if let Some(event) = self.pending.take() {
      match event {
        PayloadEvent::Start(e, empty) => return Ok(Some((e, empty))),
        PayloadEvent::End(e) if e.as_bytes() == end => return Ok(None),
        PayloadEvent::Eof => return Err(unexpected_eof(owner)),
        _ => {}
      }
    }
    match &mut self.source {
      Source::Part(scanner) => loop {
        let token = scanner.next()?;
        match token.kind {
          Kind::Start(pos, empty) => return Ok(Some((token.start(pos), empty))),
          Kind::End if token.end_name().as_bytes() == end => return Ok(None),
          Kind::Eof => return Err(unexpected_eof(owner)),
          _ => {}
        }
      },
      Source::Stream(stream) => loop {
        let token = stream.next()?;
        match token.kind {
          Kind::Start(pos, empty) => return Ok(Some((token.start(pos).into_owned(), empty))),
          Kind::End if token.end_name().as_bytes() == end => return Ok(None),
          Kind::Eof => return Err(unexpected_eof(owner)),
          _ => {}
        }
      },
    }
  }

  pub(crate) fn unread(&mut self, event: PayloadEvent<'xml>) -> Result<(), SdkError> {
    if self.pending.is_some() {
      return Err(SdkError::XmlError("XML lookahead already occupied"));
    }
    self.pending = Some(event);
    Ok(())
  }

  // A mixed-content particle sees adjacent text, CDATA and references as
  // one value even when comments or processing instructions separate them.
  pub(crate) fn next_de_event(&mut self) -> Result<PayloadEvent<'xml>, SdkError> {
    let event = self.next()?;
    let PayloadEvent::Text(mut value) = event else {
      return Ok(event);
    };
    loop {
      match self.next()? {
        PayloadEvent::Text(more) => value.to_mut().push_str(&more),
        event => {
          self.unread(event)?;
          return Ok(PayloadEvent::Text(value));
        }
      }
    }
  }

  #[inline]
  pub(crate) fn plain_text_child(
    &mut self,
    open: &str,
    close: &str,
  ) -> Result<Option<String>, SdkError> {
    if self.pending.is_some() {
      return Ok(None);
    }
    match &mut self.source {
      Source::Part(scanner) => scanner
        .plain_text_child(open, close)
        .map(|text| escape::text(text).map(Cow::into_owned))
        .transpose(),
      Source::Stream(stream) => stream.plain_text_child(open, close),
    }
  }

  pub(crate) fn read_leaf_text(
    &mut self,
    end: &[u8],
    owner: &'static str,
  ) -> Result<Option<String>, SdkError> {
    Ok(self.text_value(end, owner, true)?.map(Cow::into_owned))
  }

  pub(crate) fn read_text(&mut self, end: &[u8], owner: &'static str) -> Result<String, SdkError> {
    Ok(
      self
        .text_value(end, owner, false)?
        .unwrap_or_default()
        .into_owned(),
    )
  }

  pub(super) fn text_value(
    &mut self,
    end: &[u8],
    owner: &'static str,
    skip_unknown: bool,
  ) -> Result<Option<Cow<'xml, str>>, SdkError> {
    if self.pending.is_none()
      && let Source::Part(scanner) = &mut self.source
      && let Some(text) = scanner.try_leaf(end)
    {
      return escape::text(text).map(Some);
    }
    let mut value: Option<Cow<'xml, str>> = None;
    loop {
      // The stream's buffer is stable until the next token. Compare an
      // end tag there instead of allocating a name for every text field.
      let event = if self.pending.is_none()
        && let Source::Stream(stream) = &mut self.source
      {
        match stream.next()?.event()? {
          Some(PayloadEvent::End(name)) if name.as_bytes() == end => return Ok(value),
          Some(event) => event.into_owned(),
          None => continue,
        }
      } else {
        self.next()?
      };
      match event {
        PayloadEvent::Text(text) => match &mut value {
          Some(s) => s.to_mut().push_str(&text),
          None => value = Some(text),
        },
        PayloadEvent::End(e) if e.as_bytes() == end => return Ok(value),
        PayloadEvent::Start(e, empty) if skip_unknown => {
          if !empty {
            self.skip_element(e.name())?;
          }
        }
        PayloadEvent::Start(e, _) => {
          return Err(unexpected_tag(
            owner,
            "text content",
            xml_local_name(e.name()),
          ));
        }
        PayloadEvent::Eof => return Err(unexpected_eof(owner)),
        _ => {}
      }
    }
  }

  fn through_end(&mut self, end: &[u8], start: Option<&str>) -> Result<String, SdkError> {
    let mut xml = String::new();
    match &mut self.source {
      Source::Part(scanner) => {
        let span = scanner.read_through_end(end)?;
        if let Some(start) = start {
          xml.reserve_exact(start.len() + span.len());
          xml.push_str(start);
          xml.push_str(span);
        }
      }
      Source::Stream(stream) => {
        if let Some(start) = start {
          xml.push_str(start);
        }
        let mut depth = 1;
        loop {
          let token = stream.next()?;
          if start.is_some() {
            xml.push_str(token.raw);
          }
          match token.kind {
            Kind::Start(_, false) => depth += 1,
            Kind::End => {
              depth -= 1;
              if depth == 0 {
                if token.end_name().as_bytes() != end {
                  return Err(SdkError::XmlError("unexpected raw element end"));
                }
                break;
              }
            }
            Kind::Eof => return Err(unexpected_eof("raw element")),
            _ => {}
          }
        }
      }
    }
    Ok(xml)
  }

  pub(crate) fn skip_element(&mut self, end: &[u8]) -> Result<(), SdkError> {
    self.through_end(end, None).map(drop)
  }

  pub(crate) fn skip_child(&mut self, start: &StartTag<'_>, empty: bool) -> Result<(), SdkError> {
    if !empty {
      self.skip_element(start.name())?;
    }
    Ok(())
  }

  pub(crate) fn raw_bytes(
    &mut self,
    start: StartTag<'xml>,
    empty: bool,
  ) -> Result<Box<[u8]>, SdkError> {
    Ok(
      self
        .raw_string(start, empty)?
        .into_bytes()
        .into_boxed_slice(),
    )
  }

  pub(crate) fn raw_string(
    &mut self,
    start: StartTag<'xml>,
    empty: bool,
  ) -> Result<String, SdkError> {
    if empty {
      return Ok(start.raw.into_owned());
    }
    self.through_end(start.name(), Some(&start.raw))
  }
}
