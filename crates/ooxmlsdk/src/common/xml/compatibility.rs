//! Apply markup compatibility before schema dispatch. A selected branch can
//! contain another AlternateContent, or a child that only its grandparent
//! knows how to read. Keep the original XML until the first actual edit.
use super::{
  Cow, SdkError,
  attribute::Attributes,
  namespace_uris_match,
  scanner::{Kind, Scanner},
  unexpected_eof,
};
use crate::sdk::{
  FileFormatVersion, MarkupCompatibilityProcessMode, MarkupCompatibilityProcessSettings,
  OpenSettings, SdkType,
};

use memchr::memmem::Finder;
use std::sync::LazyLock;

static IGNORABLE: LazyLock<Finder<'static>> = LazyLock::new(|| Finder::new(b"Ignorable"));
static MUST_UNDERSTAND: LazyLock<Finder<'static>> =
  LazyLock::new(|| Finder::new(b"MustUnderstand"));
static ALTERNATE: LazyLock<Finder<'static>> = LazyLock::new(|| Finder::new(b"AlternateContent"));

const MC: &[u8] = b"http://schemas.openxmlformats.org/markup-compatibility/2006";

pub(crate) fn parse_root_part<T: SdkType>(
  bytes: &[u8],
  settings: &OpenSettings,
) -> Result<T, SdkError> {
  let settings = &settings.markup_compatibility_process_settings;
  if settings.process_mode == MarkupCompatibilityProcessMode::NoProcess {
    return T::from_bytes(bytes);
  }
  crate::sdk::parse_sdk_type(&project(std::str::from_utf8(bytes)?, settings)?)
}

struct Binding<'a> {
  prefix: &'a [u8],
  uri: Cow<'a, str>,
  declaration: &'a str,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Directive {
  Ignore,
  KeepAttribute,
  KeepElement,
  ProcessContent,
}

struct Rule {
  directive: Directive,
  binding: Option<usize>,
  name: Box<str>,
}

#[derive(Clone, Copy)]
enum Action {
  Keep,
  Promote,
  Alternate { selected: bool },
  Skip,
}

struct Frame<'a> {
  name: &'a [u8],
  action: Action,
  bindings: usize,
  rules: usize,
  // Bindings introduced since the nearest retained element must follow
  // each promoted child. Otherwise a removed Choice can unbind its prefix.
  inherited: usize,
}

struct Scope<'a> {
  target: FileFormatVersion,
  bindings: Vec<Binding<'a>>,
  rules: Vec<Rule>,
}

fn parts(name: &[u8]) -> (&[u8], &[u8]) {
  match memchr::memchr(b':', name) {
    Some(i) => (&name[..i], &name[i + 1..]),
    None => (&[], name),
  }
}

fn words(value: &str) -> impl Iterator<Item = &str> {
  value
    .split([' ', '\t', '\r', '\n'])
    .filter(|s| !s.is_empty())
}

impl<'a> Scope<'a> {
  fn resolve(&self, prefix: &[u8]) -> Option<usize> {
    self.bindings.iter().rposition(|b| b.prefix == prefix)
  }

  fn uri(&self, prefix: &[u8]) -> &[u8] {
    self
      .resolve(prefix)
      .map_or(&[], |i| self.bindings[i].uri.as_bytes())
  }

  fn supported(&self, prefix: &[u8]) -> bool {
    namespace_supported(self.uri(prefix), self.target)
  }

  fn declare_namespaces(&mut self, attrs: &'a str) -> Result<(), SdkError> {
    if !attrs.contains("xmlns") {
      return Ok(());
    }
    let mut iter = Attributes(attrs);
    loop {
      let before = iter.0;
      let Some(attr) = iter.next() else {
        break;
      };
      let attr = attr?;
      let prefix = match attr.key {
        b"xmlns" => &[][..],
        key => match key.strip_prefix(b"xmlns:") {
          Some(prefix) => prefix,
          None => continue,
        },
      };
      self.bindings.push(Binding {
        prefix,
        uri: attr.decode()?,
        declaration: &before[..before.len() - iter.0.len()],
      });
    }
    Ok(())
  }

  fn choose(&self, attrs: &str) -> Result<bool, SdkError> {
    for attr in Attributes(attrs) {
      let attr = attr?;
      if attr.key == b"Requires" {
        let value = attr.decode()?;
        let mut names = words(&value).peekable();
        return Ok(names.peek().is_some() && names.all(|name| self.supported(name.as_bytes())));
      }
    }
    Ok(false)
  }

  // Some producers put Fallback before Choice. Look only at siblings, and
  // never apply directives from an unselected branch.
  fn later_choice(&mut self, siblings: &'a str, parent_bindings: usize) -> Result<bool, SdkError> {
    let mut scan = Scanner::new(siblings);
    let first = scan.next()?;
    if let Kind::Start(end, false) = first.kind {
      scan.read_through_end(&first.raw.as_bytes()[1..end])?;
    }
    if siblings[siblings.len() - scan.remaining()..]
      .trim_start()
      .starts_with("</")
    {
      return Ok(false);
    }
    let fallback_bindings = self.bindings.split_off(parent_bindings);
    let supported = loop {
      if siblings[siblings.len() - scan.remaining()..].starts_with("</") {
        break false;
      }
      let token = scan.next()?;
      match token.kind {
        Kind::Start(end, empty) => {
          let (prefix, local) = parts(&token.raw.as_bytes()[1..end]);
          if local == b"Choice" {
            let attrs = &token.raw[end..token.raw.len() - 1 - usize::from(empty)];
            self.declare_namespaces(attrs)?;
            let selected = self.uri(prefix) == MC && self.choose(attrs)?;
            self.bindings.truncate(parent_bindings);
            if selected {
              break true;
            }
          }
          if !empty {
            scan.read_through_end(&token.raw.as_bytes()[1..end])?;
          }
        }
        Kind::Eof => break false,
        _ => {}
      }
    };
    self.bindings.extend(fallback_bindings);
    Ok(supported)
  }

  fn directives(&mut self, attrs: &str) -> Result<(), SdkError> {
    if !attrs.contains(':') {
      return Ok(());
    }
    for attr in Attributes(attrs) {
      let attr = attr?;
      let (prefix, local) = parts(attr.key);
      let directive = match local {
        b"Ignorable" => Some(Directive::Ignore),
        b"PreserveElements" => Some(Directive::KeepElement),
        b"PreserveAttributes" => Some(Directive::KeepAttribute),
        b"ProcessContent" => Some(Directive::ProcessContent),
        b"MustUnderstand" => None,
        _ => continue,
      };
      if prefix.is_empty() || self.uri(prefix) != MC {
        continue;
      }
      let value = attr.decode()?;
      let Some(directive) = directive else {
        for word in words(&value) {
          if !self.supported(word.as_bytes()) {
            let uri = String::from_utf8_lossy(self.uri(word.as_bytes()));
            return Err(SdkError::CommonError(format!(
              "MCE MustUnderstand prefix `{word}` ({uri}) is undeclared or unsupported for {:?}",
              self.target
            )));
          }
        }
        continue;
      };
      for word in words(&value) {
        let (prefix, name) = match directive {
          Directive::Ignore
            if self.target == FileFormatVersion::Microsoft365
              && self.supported(word.as_bytes()) =>
          {
            continue;
          }
          Directive::Ignore => (word, "*"),
          _ if word == "*" => ("", "*"),
          _ => match word.split_once(':') {
            Some((p, n)) if !p.is_empty() && !n.is_empty() => (p, n),
            _ => continue,
          },
        };
        let binding = if prefix.is_empty() {
          None
        } else {
          let Some(i) = self.resolve(prefix.as_bytes()) else {
            continue;
          };
          Some(i)
        };
        self.rules.push(Rule {
          directive,
          binding,
          name: name.into(),
        });
      }
    }
    Ok(())
  }

  fn matches(&self, directive: Directive, uri: &[u8], local: &[u8]) -> bool {
    self.rules.iter().any(|rule| {
      rule.directive == directive
        && (rule.name.as_ref() == "*" || rule.name.as_bytes() == local)
        && rule
          .binding
          .is_none_or(|i| namespace_uris_match(self.bindings[i].uri.as_bytes(), uri))
    })
  }

  fn element_supported(&self, uri: &[u8], local: &[u8], stack: &[Frame<'_>]) -> bool {
    use crate::namespaces::{XmlKnownNamespace, element_version_override};
    if !namespace_supported(uri, self.target) {
      return false;
    }
    let Some(ns) = XmlKnownNamespace::from_compatible_uri_bytes(uri) else {
      return true;
    };
    let version = element_version_override(ns.prefix(), local, |depth, (namespace, name)| {
      let Some(parent) = stack
        .iter()
        .rev()
        .filter(|f| matches!(f.action, Action::Keep))
        .nth(depth)
      else {
        return false;
      };
      let (prefix, local) = parts(parent.name);
      // A promoted wrapper or the child itself may have rebound the prefix.
      local == name
        && self.bindings[..parent.inherited]
          .iter()
          .rev()
          .find(|b| b.prefix == prefix)
          .and_then(|b| XmlKnownNamespace::from_compatible_uri_bytes(b.uri.as_bytes()))
          .is_some_and(|ns| ns.prefix() == namespace)
    });
    version.is_none_or(|v| v as u8 <= self.target as u8)
  }

  fn action(&self, name: &[u8], stack: &[Frame<'_>]) -> Action {
    let (prefix, local) = parts(name);
    if local == b"AlternateContent" && self.uri(prefix) == MC {
      return Action::Alternate { selected: false };
    }
    if !self.rules.is_empty() {
      let uri = self.uri(prefix);
      if self.matches(Directive::Ignore, uri, local)
        && !self.element_supported(uri, local, stack)
        && !self.matches(Directive::KeepElement, uri, local)
      {
        return if self.matches(Directive::ProcessContent, uri, local) {
          Action::Promote
        } else {
          Action::Skip
        };
      }
    }
    Action::Keep
  }

  fn keep_attribute(&self, key: &[u8]) -> bool {
    let (prefix, local) = parts(key);
    if prefix.is_empty() || prefix == b"xmlns" {
      return true;
    }
    let uri = self.uri(prefix);
    !self.matches(Directive::Ignore, uri, local)
      || namespace_supported(uri, self.target)
      || self.matches(Directive::KeepAttribute, uri, local)
  }
}

struct Edits<'a> {
  input: &'a str,
  copied: usize,
  output: String,
}

impl<'a> Edits<'a> {
  fn replace(&mut self, start: usize, end: usize, replacement: &str) {
    if self.output.capacity() == 0 {
      self.output.reserve(self.input.len());
    }
    self.output.push_str(&self.input[self.copied..start]);
    self.output.push_str(replacement);
    self.copied = end;
  }

  fn finish(mut self) -> Cow<'a, str> {
    if self.copied == 0 {
      return Cow::Borrowed(self.input);
    }
    self.output.push_str(&self.input[self.copied..]);
    Cow::Owned(self.output)
  }
}

fn project<'a>(
  xml: &'a str,
  settings: &MarkupCompatibilityProcessSettings,
) -> Result<Cow<'a, str>, SdkError> {
  // Attribute and element local names are literal, even with namespace
  // aliases and character references in the namespace URI or attribute value.
  let bytes = xml.as_bytes();
  if IGNORABLE.find(bytes).is_none()
    && ALTERNATE.find(bytes).is_none()
    && MUST_UNDERSTAND.find(bytes).is_none()
  {
    return Ok(Cow::Borrowed(xml));
  }
  scan(xml, settings.target_file_format_version, true)
}

fn contains(bytes: &[u8], needle: &[u8]) -> bool {
  memchr::memmem::find(bytes, needle).is_some()
}

// Large documents often contain only a few AlternateContent blocks. When
// no directives apply, only namespace declarations on the path to a block
// can affect it. If we cannot prove the root scope suffices, scan normally.
// The typed reader still checks the enclosing XML, including all end tags.
fn alternate_start(before: &[u8]) -> Option<usize> {
  let pos = memchr::memrchr(b'<', before)?;
  let name = &before[pos + 1..];
  let skipped = &before[..pos];
  if (!name.is_empty() && !name.ends_with(b":"))
    || name.iter().any(|b| {
      matches!(
        b,
        b'/' | b'!' | b'?' | b'>' | b'=' | b' ' | b'\t' | b'\n' | b'\r'
      )
    })
    || contains(skipped, b"xmlns")
    || contains(skipped, b"<!")
    || contains(skipped, b"<?")
  {
    return None;
  }
  Some(pos)
}

fn scan(xml: &str, target: FileFormatVersion, allow_skip: bool) -> Result<Cow<'_, str>, SdkError> {
  let mut skip_to_alternate = false;
  let mut edits = Edits {
    input: xml,
    copied: 0,
    output: String::new(),
  };
  let mut scanner = Scanner::new(xml);
  let mut scope = Scope {
    target,
    bindings: Vec::new(),
    rules: Vec::new(),
  };
  let mut stack = Vec::<Frame>::new();
  loop {
    if skip_to_alternate && stack.len() == 1 {
      let rest = &xml[xml.len() - scanner.remaining()..];
      let Some(pos) = ALTERNATE.find(rest.as_bytes()) else {
        return Ok(edits.finish());
      };
      let Some(offset) = alternate_start(&rest.as_bytes()[..pos]) else {
        return scan(xml, target, false);
      };
      scanner = Scanner::new(&rest[offset..]);
    }
    let start = xml.len() - scanner.remaining();
    let token = scanner.next()?;
    let end = start + token.raw.len();
    let frame = match token.kind {
      Kind::Start(name_end, empty) => {
        let name = &token.raw.as_bytes()[1..name_end];
        let attrs = &token.raw[name_end..token.raw.len() - 1 - usize::from(empty)];
        let bindings = scope.bindings.len();
        let rules = scope.rules.len();
        let inherited = stack.last().map_or(0, |f| f.inherited);
        scope.declare_namespaces(attrs)?;
        let action = if let Some(Frame {
          action: Action::Alternate { selected },
          ..
        }) = stack.last_mut()
        {
          let (prefix, local) = parts(name);
          if !*selected
            && scope.uri(prefix) == MC
            && ((local == b"Fallback" && !scope.later_choice(&xml[start..], bindings)?)
              || (local == b"Choice" && scope.choose(attrs)?))
          {
            *selected = true;
            scope.directives(attrs)?;
            Action::Promote
          } else {
            Action::Skip
          }
        } else {
          scope.directives(attrs)?;
          if stack.is_empty() && scope.rules.is_empty() {
            let body = &xml.as_bytes()[end..];
            if IGNORABLE.find(body).is_none() && MUST_UNDERSTAND.find(body).is_none() {
              if ALTERNATE.find(body).is_none() {
                return Ok(Cow::Borrowed(xml));
              }
              skip_to_alternate = allow_skip;
            }
          }
          // The package declares the root type. Only its children can be
          // promoted or ignored, even if the root names its own namespace.
          if stack.is_empty() {
            Action::Keep
          } else {
            scope.action(name, &stack)
          }
        };
        let mut frame = Frame {
          name,
          bindings,
          rules,
          action,
          inherited,
        };
        match action {
          Action::Skip => {
            if !empty {
              scanner.read_through_end(name)?;
            }
            edits.replace(start, xml.len() - scanner.remaining(), "");
          }
          Action::Keep => {
            for i in inherited..bindings {
              let binding = &scope.bindings[i];
              if scope.resolve(binding.prefix) == Some(i) {
                edits.replace(start + name_end, start + name_end, binding.declaration);
              }
            }
            frame.inherited = scope.bindings.len();
            if !scope.rules.is_empty() && attrs.contains(':') {
              let mut iter = Attributes(attrs);
              let attr_end = start + name_end + attrs.len();
              loop {
                let offset = attr_end - iter.0.len();
                let Some(attr) = iter.next() else {
                  break;
                };
                if !scope.keep_attribute(attr?.key) {
                  edits.replace(offset, attr_end - iter.0.len(), "");
                }
              }
            }
          }
          _ => edits.replace(start, end, ""),
        }
        if !empty && !matches!(action, Action::Skip) {
          stack.push(frame);
          continue;
        }
        frame
      }
      Kind::End => {
        let Some(frame) = stack.pop() else {
          return Err(SdkError::XmlError("unexpected MCE end tag"));
        };
        if !matches!(frame.action, Action::Keep) {
          edits.replace(start, end, "");
        }
        frame
      }
      Kind::Eof if !stack.is_empty() => return Err(unexpected_eof("MCE element")),
      Kind::Eof => return Ok(edits.finish()),
      _ => continue,
    };
    scope.bindings.truncate(frame.bindings);
    scope.rules.truncate(frame.rules);
  }
}

fn namespace_supported(uri: &[u8], target: FileFormatVersion) -> bool {
  crate::namespaces::minimum_version_by_uri(uri).is_some_and(|min| min as u8 <= target as u8)
}

#[cfg(test)]
mod tests {
  use super::{FileFormatVersion, scan};

  #[test]
  fn availability_uses_the_declared_element_in_its_retained_parent() {
    let xml = r#"<d xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"
      xmlns:t="http://schemas.openxmlformats.org/wordprocessingml/2006/main" mc:Ignorable="t">
      <t:lvl><t:start/></t:lvl>
      <t:tcMar><mc:AlternateContent><mc:Choice Requires="t"><t:start/></mc:Choice></mc:AlternateContent></t:tcMar>
      <t:tblPr><t:tblCaption/><t:tblDescription/></t:tblPr></d>"#;
    let old = scan(xml, FileFormatVersion::Office2007, true).unwrap();
    assert!(old.contains("<t:lvl><t:start/></t:lvl>"));
    assert!(old.contains("<t:tcMar></t:tcMar>"));
    assert!(old.contains("<t:tblPr></t:tblPr>"));
    let new = scan(xml, FileFormatVersion::Office2010, true).unwrap();
    assert_eq!(new.matches("<t:start/>").count(), 2);
    assert!(new.contains("<t:tblCaption/><t:tblDescription/>"));
  }

  #[test]
  fn sparse_selection_matches_full_scan_across_scope_changes_and_literal_text() {
    let choice = r#"<c:AlternateContent><c:Choice Requires="a"><one/></c:Choice><c:Fallback><two/></c:Fallback></c:AlternateContent>"#;
    for (before, after, expected) in [
      ("<p>", "</p>", "<one/>"),
      ("<p xmlns:a='urn:future'>", "</p>", "<two/>"),
      ("<!-- <c:AlternateContent> -->", "", "<one/>"),
      ("<![CDATA[<c:AlternateContent>]]>", "", "<one/>"),
      ("<?field AlternateContent?>", "", "<one/>"),
      ("<p value='AlternateContent'/>", "", "<one/>"),
    ] {
      let open = r#"<d xmlns:c="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:a="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#;
      let xml = format!("{open}{choice}{before}{choice}{after}</d>");
      let fast = scan(&xml, FileFormatVersion::Microsoft365, true).unwrap();
      assert_eq!(fast, format!("{open}<one/>{before}{expected}{after}</d>"));
      assert_eq!(
        fast,
        scan(&xml, FileFormatVersion::Microsoft365, false).unwrap()
      );
    }
  }

  fn split_mce_prefix_list(value: &[u8]) -> Vec<Vec<u8>> {
    let raw = std::str::from_utf8(value).unwrap();
    super::words(&super::super::escape::attribute(raw).unwrap())
      .map(|s| s.as_bytes().to_vec())
      .collect()
  }

  #[test]
  fn mce_prefix_list_splits_raw_and_entity_whitespace() {
    assert_eq!(
      split_mce_prefix_list(b"w14 wp14"),
      [b"w14".to_vec(), b"wp14".to_vec()]
    );
    assert_eq!(
      split_mce_prefix_list(b"w14\twp14"),
      [b"w14".to_vec(), b"wp14".to_vec()]
    );
    assert_eq!(
      split_mce_prefix_list(b"w14&#x9;wp14"),
      [b"w14".to_vec(), b"wp14".to_vec()]
    );
    assert_eq!(
      split_mce_prefix_list(b"w14&#9;wp14&#10;w15&#13;w16"),
      [
        b"w14".to_vec(),
        b"wp14".to_vec(),
        b"w15".to_vec(),
        b"w16".to_vec()
      ]
    );
    assert!(split_mce_prefix_list(b"  &#x9;&#xA;&#xD; ").is_empty());
    assert_eq!(
      split_mce_prefix_list(b"w14\x0Bwp14"),
      [b"w14\x0Bwp14".to_vec()]
    );
  }
}
