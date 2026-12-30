use quick_xml::events::{BytesStart, Event};
use quick_xml::name::QName;
use quick_xml::{Reader, escape::unescape};
use std::collections::{BTreeMap, BTreeSet};

use crate::Result;
use crate::simple_type::simple_type_mapping;

#[derive(Debug, Default)]
pub(crate) struct ParsedXsd {
  pub target_namespace: String,
  /// `attributeFormDefault="qualified"` on the schema element.
  pub attribute_form_qualified: bool,
  /// `xmlns:*` declarations from the schema element: prefix -> URI.
  pub prefixes: BTreeMap<String, String>,
  pub root_elements: BTreeMap<String, ParsedComplexType>,
  pub complex_types: BTreeMap<String, ParsedComplexType>,
  pub groups: BTreeMap<String, ParsedParticleNode>,
  pub simple_types: BTreeMap<String, Vec<String>>,
  pub imports: Vec<ParsedImport>,
  pub attribute_groups: BTreeMap<String, ParsedAttributeGroup>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedImport {
  pub namespace: String,
  pub schema_location: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedAttributeGroup {
  pub attributes: Vec<ParsedAttribute>,
  pub refs: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedComplexType {
  pub mixed: bool,
  pub top_level_particle: Option<ParsedParticle>,
  pub particle: Option<Box<ParsedParticleNode>>,
  pub children: Vec<ParsedChildElement>,
  pub attributes: Vec<ParsedAttribute>,
  /// For top-level `xs:element` declarations: the referenced type QName.
  pub element_type: String,
  pub is_abstract: bool,
  pub documentation: String,
  pub has_any_attribute: bool,
  pub attribute_group_refs: Vec<String>,
  /// For `xs:simpleContent` extension/restriction: the base QName.
  pub text_value_type: Option<String>,
  /// For `xs:complexContent`/`xs:simpleContent`: the derivation (base + body),
  /// kept separate from the direct `particle`/`children`/`attributes`.
  /// simpleContent attributes stay on `derivation.body`. `import::opc` appends
  /// those when it builds Relationship and Keyword.
  pub derivation: Option<Box<ParsedDerivation>>,
}

/// `xs:complexContent` / `xs:simpleContent` derivation: base QName plus the
/// `xs:extension`/`xs:restriction` body.
#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedDerivation {
  pub base: String,
  pub is_extension: bool,
  pub is_restriction: bool,
  pub body: ParsedComplexType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParsedParticleKind {
  Sequence,
  Choice,
  All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ParsedParticle {
  pub kind: ParsedParticleKind,
  pub min_occurs: u64,
  pub max_occurs: u64,
}

#[derive(Clone, Debug)]
pub(crate) enum ParsedParticleNode {
  Group {
    particle: ParsedParticle,
    children: Vec<ParsedParticleNode>,
  },
  Element(Box<ParsedChildElement>),
  GroupRef {
    _reference: String,
    _min_occurs: u64,
    _max_occurs: u64,
  },
  /// `xs:any` wildcard, including its occurrence bounds.
  Any {
    min_occurs: u64,
    max_occurs: u64,
  },
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedChildElement {
  pub q_name: String,
  /// Distinguishes `ref` from `name`, including unprefixed global references.
  pub is_reference: bool,
  /// Namespace prefix of the element: the `ref` prefix, or empty for a
  /// name-based (own-namespace) child. Unlike `q_name`, this is not rewritten
  /// for OPC consumers.
  pub element_prefix: String,
  pub r#type: String,
  pub min_occurs: u64,
  pub max_occurs: u64,
  pub complex_type: Option<ParsedComplexType>,
  pub documentation: String,
  /// `xsd:alternative` entries on this element (`test`, replacement type).
  pub alternatives: Vec<ParsedAlternative>,
}

/// One `xsd:alternative` on an element: the XPath-like `test` and the type it
/// selects. The parser records these and does not expand them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedAlternative {
  pub test: String,
  pub type_name: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedAttribute {
  pub field: String,
  pub q_name: String,
  pub r#type: String,
  pub xsd_type: String,
  pub required: bool,
  pub documentation: String,
}

pub(crate) fn parse_xsd(source: &str) -> Result<ParsedXsd> {
  fn declare<T>(map: &mut BTreeMap<String, T>, name: String, value: T) -> Result<()> {
    use std::collections::btree_map::Entry;
    match map.entry(name) {
      Entry::Vacant(slot) => {
        slot.insert(value);
        Ok(())
      }
      Entry::Occupied(slot) => Err(format!("duplicate XSD declaration {}", slot.key()).into()),
    }
  }

  let mut reader = Reader::from_str(source);
  reader.config_mut().trim_text(true);
  let mut parsed = ParsedXsd::default();
  let mut in_schema = false;
  loop {
    let event = reader.read_event()?;
    let empty = matches!(event, Event::Empty(_));
    let e = match event {
      Event::Start(e) | Event::Empty(e) => e,
      Event::End(e) if local_name(e.name().as_ref()) == b"schema" => {
        in_schema = false;
        continue;
      }
      Event::Eof if in_schema => return Err("unexpected EOF in schema".into()),
      Event::Eof if parsed.target_namespace.is_empty() => return Err("missing XSD schema".into()),
      Event::Eof => return Ok(parsed),
      _ => continue,
    };
    if !in_schema {
      if !parsed.target_namespace.is_empty() || local_name(e.name().as_ref()) != b"schema" {
        return Err("expected a single XSD schema root".into());
      }
      parsed.target_namespace = required_attr(&reader, &e, b"targetNamespace")?;
      parsed.attribute_form_qualified =
        optional_attr(&reader, &e, b"attributeFormDefault")?.as_deref() == Some("qualified");
      parsed.prefixes = collect_namespaces(&reader, &e)?;
      in_schema = !empty;
      continue;
    }

    match local_name(e.name().as_ref()) {
      b"element" => {
        let (name, value) = parse_element(&mut reader, e, empty)?;
        declare(&mut parsed.root_elements, name, value)?;
      }
      b"import" => {
        parsed.imports.push(ParsedImport {
          namespace: optional_attr(&reader, &e, b"namespace")?.unwrap_or_default(),
          schema_location: optional_attr(&reader, &e, b"schemaLocation")?.unwrap_or_default(),
        });
        if !empty {
          skip_element(&mut reader, e.name().as_ref())?;
        }
      }
      b"attributeGroup" => {
        let (name, group) = parse_attribute_group(&mut reader, e, empty)?;
        if !name.is_empty() {
          declare(&mut parsed.attribute_groups, name, group)?;
        }
      }
      b"complexType" => {
        let name = required_attr(&reader, &e, b"name")?;
        let body = parse_complex_type_body(&mut reader, e, empty)?;
        declare(&mut parsed.complex_types, name, body)?;
      }
      b"group" if !empty => {
        let (name, particle) = parse_group(&mut reader, e)?;
        declare(&mut parsed.groups, name, particle)?;
      }
      b"simpleType" => {
        let name = required_attr(&reader, &e, b"name")?;
        let values = if empty {
          vec![]
        } else {
          parse_simple_type(&mut reader, &name)?
        };
        declare(&mut parsed.simple_types, name, values)?;
      }
      _ if !empty => skip_element(&mut reader, e.name().as_ref())?,
      _ => {}
    }
  }
}

#[cfg(test)]
pub(crate) fn repeatable_choice_element_names(
  xsd: &ParsedXsd,
  complex_type_name: &str,
) -> BTreeSet<String> {
  let Some(complex_type) = xsd.complex_types.get(complex_type_name) else {
    return BTreeSet::new();
  };
  let Some(particle) = &complex_type.particle else {
    return BTreeSet::new();
  };

  let mut names = BTreeSet::new();
  let mut group_stack = BTreeSet::new();
  collect_repeatable_choice_element_names(
    xsd,
    particle.as_ref(),
    false,
    false,
    &mut group_stack,
    &mut names,
  );
  names
}

pub(crate) fn repeatable_group_choice_element_names(
  xsd: &ParsedXsd,
  complex_type_name: &str,
  group_name: &str,
) -> BTreeSet<String> {
  let Some(complex_type) = xsd.complex_types.get(complex_type_name) else {
    return BTreeSet::new();
  };
  let Some(particle) = &complex_type.particle else {
    return BTreeSet::new();
  };

  let mut names = BTreeSet::new();
  let mut group_stack = BTreeSet::new();
  collect_repeatable_group_choice_element_names(
    xsd,
    particle.as_ref(),
    group_name,
    &mut group_stack,
    &mut names,
  );
  names
}

fn collect_repeatable_group_choice_element_names(
  xsd: &ParsedXsd,
  node: &ParsedParticleNode,
  target_group_name: &str,
  group_stack: &mut BTreeSet<String>,
  names: &mut BTreeSet<String>,
) {
  match node {
    ParsedParticleNode::Group { children, .. } => {
      for child in children {
        collect_repeatable_group_choice_element_names(
          xsd,
          child,
          target_group_name,
          group_stack,
          names,
        );
      }
    }
    ParsedParticleNode::Element(_) => {}
    ParsedParticleNode::Any { .. } => {}
    ParsedParticleNode::GroupRef {
      _reference,
      _max_occurs,
      ..
    } => {
      let group_name = xsd_local_name(_reference);
      if group_name == target_group_name && *_max_occurs > 1 {
        collect_choice_group_element_names(xsd, group_name, group_stack, names);
        return;
      }

      if !group_stack.insert(group_name.to_string()) {
        return;
      }
      if let Some(group) = xsd.groups.get(group_name) {
        collect_repeatable_group_choice_element_names(
          xsd,
          group,
          target_group_name,
          group_stack,
          names,
        );
      }
      group_stack.remove(group_name);
    }
  }
}

fn collect_choice_group_element_names(
  xsd: &ParsedXsd,
  group_name: &str,
  group_stack: &mut BTreeSet<String>,
  names: &mut BTreeSet<String>,
) {
  if !group_stack.insert(group_name.to_string()) {
    return;
  }
  if let Some(ParsedParticleNode::Group { particle, children }) = xsd.groups.get(group_name)
    && particle.kind == ParsedParticleKind::Choice
  {
    for child in children {
      collect_group_element_names(xsd, child, group_stack, names);
    }
  }
  group_stack.remove(group_name);
}

fn collect_group_element_names(
  xsd: &ParsedXsd,
  node: &ParsedParticleNode,
  group_stack: &mut BTreeSet<String>,
  names: &mut BTreeSet<String>,
) {
  match node {
    ParsedParticleNode::Element(element) => {
      names.insert(xsd_local_name(element.q_name.as_str()).to_string());
    }
    ParsedParticleNode::Group { children, .. } => {
      for child in children {
        collect_group_element_names(xsd, child, group_stack, names);
      }
    }
    ParsedParticleNode::GroupRef { _reference, .. } => {
      let group_name = xsd_local_name(_reference);
      collect_choice_group_element_names(xsd, group_name, group_stack, names);
    }
    ParsedParticleNode::Any { .. } => {}
  }
}

#[cfg(test)]
fn collect_repeatable_choice_element_names(
  xsd: &ParsedXsd,
  node: &ParsedParticleNode,
  inherited_repeated: bool,
  inherited_choice: bool,
  group_stack: &mut BTreeSet<String>,
  names: &mut BTreeSet<String>,
) {
  match node {
    ParsedParticleNode::Group { particle, children } => {
      let repeated = inherited_repeated || particle.max_occurs > 1;
      let choice = inherited_choice || particle.kind == ParsedParticleKind::Choice;
      for child in children {
        collect_repeatable_choice_element_names(xsd, child, repeated, choice, group_stack, names);
      }
    }
    ParsedParticleNode::Element(element) => {
      if inherited_choice && (inherited_repeated || element.max_occurs > 1) {
        names.insert(xsd_local_name(element.q_name.as_str()).to_string());
      }
    }
    ParsedParticleNode::GroupRef {
      _reference,
      _max_occurs,
      ..
    } => {
      let group_name = xsd_local_name(_reference);
      if !group_stack.insert(group_name.to_string()) {
        return;
      }
      if let Some(group) = xsd.groups.get(group_name) {
        collect_repeatable_choice_element_names(
          xsd,
          group,
          inherited_repeated || *_max_occurs > 1,
          inherited_choice,
          group_stack,
          names,
        );
      }
      group_stack.remove(group_name);
    }
    ParsedParticleNode::Any { .. } => {}
  }
}

fn parse_complex_type_body(
  reader: &mut Reader<&[u8]>,
  start: BytesStart<'_>,
  empty: bool,
) -> Result<ParsedComplexType> {
  let mut complex_type = ParsedComplexType {
    mixed: optional_attr(reader, &start, b"mixed")?.as_deref() == Some("true"),
    is_abstract: optional_attr(reader, &start, b"abstract")?.as_deref() == Some("true"),
    ..ParsedComplexType::default()
  };
  if !empty {
    parse_type_content(reader, &mut complex_type, b"complexType", true)?;
  }
  Ok(complex_type)
}

/// Parse the content of a type body until `end_tag`. When `allow_derivation` is
/// set, `xs:complexContent`/`xs:simpleContent` are captured into
/// `complex_type.derivation` and kept off the direct particle, children, and
/// attributes. simpleContent attributes stay on the derivation body.
fn parse_type_content(
  reader: &mut Reader<&[u8]>,
  complex_type: &mut ParsedComplexType,
  end_tag: &[u8],
  allow_derivation: bool,
) -> Result<()> {
  loop {
    match reader.read_event()? {
      Event::Start(e) => match local_name(e.name().as_ref()) {
        b"annotation" => complex_type.documentation = parse_annotation(reader)?,
        b"sequence" | b"choice" | b"all" => {
          let node = parse_particle_node(reader, e, false)?;
          if complex_type.particle.is_none() {
            if let ParsedParticleNode::Group { particle, .. } = &node {
              complex_type.top_level_particle = Some(*particle);
            }
            collect_particle_elements(&node, &mut complex_type.children);
            complex_type.particle = Some(Box::new(node));
          }
        }
        b"complexContent" if allow_derivation => {
          complex_type.derivation = Some(Box::new(parse_complex_content(reader, false)?));
        }
        b"simpleContent" if allow_derivation => {
          complex_type.derivation = Some(Box::new(parse_complex_content(reader, true)?));
        }
        b"extension" | b"restriction" => {
          // Direct (unwrapped) derivation: preserve the pre-existing behaviour of
          // parsing its body into this type's direct fields.
          parse_type_content(reader, complex_type, local_name(e.name().as_ref()), false)?;
        }
        b"anyAttribute" => {
          complex_type.has_any_attribute = true;
          skip_element(reader, e.name().as_ref())?;
        }
        b"element" => complex_type
          .children
          .push(parse_child_element(reader, &e, false)?),
        b"attribute" => {
          if let Some(attribute) = parse_attribute(reader, &e)? {
            complex_type.attributes.push(attribute);
          }
          skip_element(reader, e.name().as_ref())?;
        }
        b"attributeGroup" => {
          if let Some(reference) = optional_attr(reader, &e, b"ref")? {
            complex_type.attribute_group_refs.push(reference);
          }
          skip_element(reader, e.name().as_ref())?;
        }
        b"group" => {
          if complex_type.particle.is_none() {
            complex_type.particle = Some(Box::new(parse_group_ref(reader, &e)?));
          }
          skip_element(reader, e.name().as_ref())?;
        }
        _ => skip_element(reader, e.name().as_ref())?,
      },
      Event::Empty(e) => match local_name(e.name().as_ref()) {
        b"sequence" | b"choice" | b"all" => {
          let node = parse_particle_node(reader, e, true)?;
          if complex_type.particle.is_none() {
            if let ParsedParticleNode::Group { particle, .. } = &node {
              complex_type.top_level_particle = Some(*particle);
            }
            complex_type.particle = Some(Box::new(node));
          }
        }
        b"anyAttribute" => complex_type.has_any_attribute = true,
        b"element" => complex_type
          .children
          .push(parse_child_element(reader, &e, true)?),
        b"attribute" => {
          if let Some(attribute) = parse_attribute(reader, &e)? {
            complex_type.attributes.push(attribute);
          }
        }
        b"attributeGroup" => {
          if let Some(reference) = optional_attr(reader, &e, b"ref")? {
            complex_type.attribute_group_refs.push(reference);
          }
        }
        b"group" if complex_type.particle.is_none() => {
          complex_type.particle = Some(Box::new(parse_group_ref(reader, &e)?));
        }
        _ => {}
      },
      Event::End(e) if local_name(e.name().as_ref()) == end_tag => break,
      Event::Text(_) | Event::Comment(_) => {}
      Event::Eof => return Err("unexpected EOF while parsing type content".into()),
      _ => {}
    }
  }

  Ok(())
}

/// Parse `xs:complexContent`/`xs:simpleContent` into a [`ParsedDerivation`].
fn parse_complex_content(reader: &mut Reader<&[u8]>, simple: bool) -> Result<ParsedDerivation> {
  let mut derivation = ParsedDerivation::default();

  loop {
    match reader.read_event()? {
      Event::Start(e) if matches!(local_name(e.name().as_ref()), b"extension" | b"restriction") => {
        derivation.base = optional_attr(reader, &e, b"base")?.unwrap_or_default();
        derivation.is_extension = local_name(e.name().as_ref()) == b"extension";
        derivation.is_restriction = local_name(e.name().as_ref()) == b"restriction";
        parse_type_content(
          reader,
          &mut derivation.body,
          local_name(e.name().as_ref()),
          false,
        )?;
      }
      Event::Empty(e) if matches!(local_name(e.name().as_ref()), b"extension" | b"restriction") => {
        derivation.base = optional_attr(reader, &e, b"base")?.unwrap_or_default();
        derivation.is_extension = local_name(e.name().as_ref()) == b"extension";
        derivation.is_restriction = local_name(e.name().as_ref()) == b"restriction";
      }
      Event::End(e)
        if matches!(
          local_name(e.name().as_ref()),
          b"complexContent" | b"simpleContent"
        ) =>
      {
        break;
      }
      Event::Text(_) | Event::Comment(_) => {}
      Event::Eof => break,
      _ => {}
    }
  }

  if simple {
    derivation.body.text_value_type = Some(derivation.base.clone());
  }

  Ok(derivation)
}

fn parse_group(
  reader: &mut Reader<&[u8]>,
  start: BytesStart<'_>,
) -> Result<(String, ParsedParticleNode)> {
  let name = required_attr(reader, &start, b"name")?;

  loop {
    match reader.read_event()? {
      Event::Start(e) if is_particle(e.name().as_ref()) => {
        let particle = parse_particle_node(reader, e, false)?;
        skip_element(reader, start.name().as_ref())?;
        return Ok((name, particle));
      }
      Event::Empty(e) if is_particle(e.name().as_ref()) => {
        let particle = parse_particle_node(reader, e, true)?;
        skip_element(reader, start.name().as_ref())?;
        return Ok((name, particle));
      }
      Event::End(e) if e.name().as_ref() == start.name().as_ref() => {
        return Err(format!("group {} does not contain a particle", name).into());
      }
      Event::Text(_) | Event::Comment(_) => {}
      Event::Eof => return Err(format!("unexpected EOF in group {}", name).into()),
      _ => {}
    }
  }
}

fn parse_attribute_group(
  reader: &mut Reader<&[u8]>,
  start: BytesStart<'_>,
  empty: bool,
) -> Result<(String, ParsedAttributeGroup)> {
  let name = optional_attr(reader, &start, b"name")?.unwrap_or_default();
  let mut group = ParsedAttributeGroup::default();
  if let Some(reference) = optional_attr(reader, &start, b"ref")? {
    group.refs.push(reference);
  }
  if empty {
    return Ok((name, group));
  }

  loop {
    match reader.read_event()? {
      Event::Start(e) if local_name(e.name().as_ref()) == b"attribute" => {
        if let Some(attribute) = parse_attribute(reader, &e)? {
          group.attributes.push(attribute);
        }
        skip_element(reader, e.name().as_ref())?;
      }
      Event::Empty(e) if local_name(e.name().as_ref()) == b"attribute" => {
        if let Some(attribute) = parse_attribute(reader, &e)? {
          group.attributes.push(attribute);
        }
      }
      Event::Start(e) if local_name(e.name().as_ref()) == b"attributeGroup" => {
        if let Some(reference) = optional_attr(reader, &e, b"ref")? {
          group.refs.push(reference);
        }
        skip_element(reader, e.name().as_ref())?;
      }
      Event::Empty(e) if local_name(e.name().as_ref()) == b"attributeGroup" => {
        if let Some(reference) = optional_attr(reader, &e, b"ref")? {
          group.refs.push(reference);
        }
      }
      Event::Start(e) => skip_element(reader, e.name().as_ref())?,
      Event::End(e) if e.name().as_ref() == start.name().as_ref() => break,
      Event::Text(_) | Event::Comment(_) => {}
      Event::Eof => return Err(format!("unexpected EOF in attributeGroup {name}").into()),
      _ => {}
    }
  }

  Ok((name, group))
}

fn parse_element(
  reader: &mut Reader<&[u8]>,
  start: BytesStart<'_>,
  empty: bool,
) -> Result<(String, ParsedComplexType)> {
  let name = required_attr(reader, &start, b"name")?;
  let mut complex_type = ParsedComplexType {
    element_type: optional_attr(reader, &start, b"type")?.unwrap_or_default(),
    is_abstract: optional_attr(reader, &start, b"abstract")?.as_deref() == Some("true"),
    ..ParsedComplexType::default()
  };

  if empty {
    return Ok((name, complex_type));
  }

  loop {
    match reader.read_event()? {
      Event::Start(e) if local_name(e.name().as_ref()) == b"complexType" => {
        let body = parse_complex_type_body(reader, e, false)?;
        let element_type = std::mem::take(&mut complex_type.element_type);
        let is_abstract = complex_type.is_abstract;
        let documentation = std::mem::take(&mut complex_type.documentation);
        complex_type = body;
        complex_type.element_type = element_type;
        complex_type.is_abstract = is_abstract;
        complex_type.documentation = documentation;
      }
      Event::Start(e) if local_name(e.name().as_ref()) == b"annotation" => {
        complex_type.documentation = parse_annotation(reader)?;
      }
      Event::Empty(e) if local_name(e.name().as_ref()) == b"complexType" => {}
      Event::End(e) if local_name(e.name().as_ref()) == b"element" => break,
      Event::Text(_) | Event::Comment(_) => {}
      Event::Eof => return Err(format!("unexpected EOF in element {}", name).into()),
      _ => {}
    }
  }

  Ok((name, complex_type))
}

fn parse_simple_type(reader: &mut Reader<&[u8]>, name: &str) -> Result<Vec<String>> {
  let mut values = vec![];

  loop {
    match reader.read_event()? {
      // An inline union member (e.g. ST_TextRotation) only restricts that member.
      Event::Start(e) if local_name(e.name().as_ref()) == b"simpleType" => {
        skip_element(reader, e.name().as_ref())?;
      }
      Event::Empty(e) if local_name(e.name().as_ref()) == b"enumeration" => {
        values.push(required_attr(reader, &e, b"value")?);
      }
      Event::Start(e) if local_name(e.name().as_ref()) == b"enumeration" => {
        values.push(required_attr(reader, &e, b"value")?);
        skip_element(reader, e.name().as_ref())?;
      }
      Event::End(e) if local_name(e.name().as_ref()) == b"simpleType" => break,
      Event::Text(_) | Event::Comment(_) => {}
      Event::Eof => return Err(format!("unexpected EOF in simpleType {}", name).into()),
      _ => {}
    }
  }

  Ok(values)
}

fn parse_child_element(
  reader: &mut Reader<&[u8]>,
  element: &BytesStart<'_>,
  empty: bool,
) -> Result<ParsedChildElement> {
  let reference = optional_attr(reader, element, b"ref")?;
  let is_reference = reference.is_some();
  let q_name = match reference {
    Some(name) => name,
    None => required_attr(reader, element, b"name")?,
  };
  let element_prefix = q_name
    .split_once(':')
    .map_or("", |(prefix, _)| prefix)
    .to_owned();
  let (min_occurs, max_occurs) = parse_occurs(reader, element)?;
  let mut complex_type = None;
  let mut documentation = String::new();
  let mut alternatives = Vec::new();
  if !empty {
    loop {
      match reader.read_event()? {
        Event::Start(e) if local_name(e.name().as_ref()) == b"complexType" => {
          complex_type = Some(parse_complex_type_body(reader, e, false)?);
        }
        Event::Start(e) if local_name(e.name().as_ref()) == b"annotation" => {
          documentation = parse_annotation(reader)?;
        }
        Event::Start(e) if local_name(e.name().as_ref()) == b"alternative" => {
          alternatives.push(parsed_alternative(reader, &e)?);
          skip_element(reader, e.name().as_ref())?;
        }
        Event::Empty(e) if local_name(e.name().as_ref()) == b"alternative" => {
          alternatives.push(parsed_alternative(reader, &e)?);
        }
        Event::Start(e) => skip_element(reader, e.name().as_ref())?,
        Event::Empty(e) if local_name(e.name().as_ref()) == b"complexType" => {
          complex_type = Some(ParsedComplexType::default());
        }
        Event::End(e) if e.name() == element.name() => break,
        Event::Text(_) | Event::Comment(_) => {}
        Event::Eof => return Err(format!("unexpected EOF in element {}", q_name).into()),
        _ => {}
      }
    }
  }
  Ok(ParsedChildElement {
    q_name,
    is_reference,
    element_prefix,
    r#type: optional_attr(reader, element, b"type")?.unwrap_or_default(),
    min_occurs,
    max_occurs,
    complex_type,
    documentation,
    alternatives,
  })
}

fn parsed_alternative(
  reader: &Reader<&[u8]>,
  element: &BytesStart<'_>,
) -> Result<ParsedAlternative> {
  Ok(ParsedAlternative {
    test: optional_attr(reader, element, b"test")?.unwrap_or_default(),
    type_name: optional_attr(reader, element, b"type")?.unwrap_or_default(),
  })
}

fn parse_particle_node(
  reader: &mut Reader<&[u8]>,
  element: BytesStart<'_>,
  empty: bool,
) -> Result<ParsedParticleNode> {
  let particle = parse_particle(reader, &element)?;
  let mut children = Vec::new();

  if !empty {
    loop {
      let event = reader.read_event()?;
      let empty = matches!(event, Event::Empty(_));
      match event {
        Event::Start(e) | Event::Empty(e) => match local_name(e.name().as_ref()) {
          b"sequence" | b"choice" | b"all" => children.push(parse_particle_node(reader, e, empty)?),
          b"element" => children.push(ParsedParticleNode::Element(Box::new(parse_child_element(
            reader, &e, empty,
          )?))),
          tag => {
            match tag {
              b"group" => children.push(parse_group_ref(reader, &e)?),
              b"any" => {
                let (min_occurs, max_occurs) = parse_occurs(reader, &e)?;
                children.push(ParsedParticleNode::Any {
                  min_occurs,
                  max_occurs,
                });
              }
              _ => {}
            }
            if !empty {
              skip_element(reader, e.name().as_ref())?;
            }
          }
        },
        Event::End(e) if e.name().as_ref() == element.name().as_ref() => break,
        Event::Text(_) | Event::Comment(_) => {}
        Event::Eof => {
          return Err(
            format!(
              "unexpected EOF in particle {}",
              String::from_utf8_lossy(element.name().as_ref())
            )
            .into(),
          );
        }
        _ => {}
      }
    }
  }

  Ok(ParsedParticleNode::Group { particle, children })
}

fn parse_group_ref(reader: &Reader<&[u8]>, element: &BytesStart<'_>) -> Result<ParsedParticleNode> {
  let (_min_occurs, _max_occurs) = parse_occurs(reader, element)?;
  Ok(ParsedParticleNode::GroupRef {
    _reference: required_attr(reader, element, b"ref")?,
    _min_occurs,
    _max_occurs,
  })
}

fn parse_particle(reader: &Reader<&[u8]>, element: &BytesStart<'_>) -> Result<ParsedParticle> {
  let kind = match local_name(element.name().as_ref()) {
    b"sequence" => ParsedParticleKind::Sequence,
    b"choice" => ParsedParticleKind::Choice,
    b"all" => ParsedParticleKind::All,
    other => {
      return Err(format!("unsupported particle {}", String::from_utf8_lossy(other)).into());
    }
  };

  let (min_occurs, max_occurs) = parse_occurs(reader, element)?;
  Ok(ParsedParticle {
    kind,
    min_occurs,
    max_occurs,
  })
}

fn collect_particle_elements(node: &ParsedParticleNode, children: &mut Vec<ParsedChildElement>) {
  match node {
    ParsedParticleNode::Group {
      children: particle_children,
      ..
    } => {
      for child in particle_children {
        collect_particle_elements(child, children);
      }
    }
    ParsedParticleNode::Element(element) => children.push((**element).clone()),
    ParsedParticleNode::GroupRef { .. } => {}
    ParsedParticleNode::Any { .. } => {}
  }
}

fn parse_occurs(reader: &Reader<&[u8]>, element: &BytesStart<'_>) -> Result<(u64, u64)> {
  let min = optional_attr(reader, element, b"minOccurs")?;
  let max = optional_attr(reader, element, b"maxOccurs")?;
  let count = |value: Option<&str>, field: &str| {
    let value = value.unwrap_or("1").trim();
    value
      .parse::<u64>()
      .map_err(|_| format!("invalid {field}={value:?}"))
  };
  let min = count(min.as_deref(), "minOccurs")?;
  let max = match max.as_deref().map(str::trim) {
    Some("unbounded") => u64::MAX,
    value => count(value, "maxOccurs")?,
  };
  if min > max {
    return Err(format!("minOccurs {min} exceeds maxOccurs {max}").into());
  }
  Ok((min, max))
}

fn parse_attribute(
  reader: &Reader<&[u8]>,
  element: &BytesStart<'_>,
) -> Result<Option<ParsedAttribute>> {
  if let Some(reference) = optional_attr(reader, element, b"ref")? {
    let q_name = reference;
    return Ok(Some(ParsedAttribute {
      field: attribute_field_name(&q_name),
      q_name,
      r#type: "StringValue".to_string(),
      xsd_type: String::new(),
      required: optional_attr(reader, element, b"use")?.as_deref() == Some("required"),
      documentation: String::new(),
    }));
  }

  let Some(name) = optional_attr(reader, element, b"name")? else {
    return Ok(None);
  };

  let xsd_type =
    optional_attr(reader, element, b"type")?.unwrap_or_else(|| "xsd:string".to_string());

  Ok(Some(ParsedAttribute {
    field: attribute_field_name(&name),
    q_name: name,
    r#type: map_xsd_type_to_schema_type(xsd_type.as_str()),
    xsd_type,
    required: optional_attr(reader, element, b"use")?.as_deref() == Some("required"),
    documentation: String::new(),
  }))
}

fn attribute_field_name(name: &str) -> String {
  match name {
    "TargetMode" => "target_mode",
    "Target" => "target",
    "Type" => "type",
    "Id" | "ID" => "id",
    "Extension" => "extension",
    "ContentType" => "content_type",
    "PartName" => "part_name",
    "SchemaRef" => "schema_reference",
    "SchemaLanguage" => "schema_language",
    "xml:lang" => "lang",
    _ => name,
  }
  .to_string()
}

fn map_xsd_type_to_schema_type(value: &str) -> String {
  match value {
    "ST_TargetMode" => "ST_TargetMode".to_string(),
    other => match simple_type_mapping(other) {
      mapped if mapped != other => mapped.to_string(),
      _ => "StringValue".to_string(),
    },
  }
}

fn required_attr(reader: &Reader<&[u8]>, start: &BytesStart<'_>, key: &[u8]) -> Result<String> {
  optional_attr(reader, start, key)?.ok_or_else(|| {
    format!(
      "missing attribute {} on {}",
      String::from_utf8_lossy(key),
      String::from_utf8_lossy(start.name().as_ref())
    )
    .into()
  })
}

fn optional_attr(
  reader: &Reader<&[u8]>,
  start: &BytesStart<'_>,
  key: &[u8],
) -> Result<Option<String>> {
  for attr in start.attributes().with_checks(false) {
    let attr = attr?;
    if attr.key == QName(key) {
      return Ok(Some(
        unescape(&reader.decoder().decode(attr.value.as_ref())?)?.into_owned(),
      ));
    }
  }

  Ok(None)
}

/// Collect `xmlns` / `xmlns:*` declarations from a schema element: prefix -> URI.
fn collect_namespaces(
  reader: &Reader<&[u8]>,
  start: &BytesStart<'_>,
) -> Result<BTreeMap<String, String>> {
  let mut namespaces = BTreeMap::new();

  for attr in start.attributes().with_checks(false) {
    let attr = attr?;
    let key = String::from_utf8_lossy(attr.key.as_ref()).to_string();
    let value = unescape(&reader.decoder().decode(attr.value.as_ref())?)?.into_owned();
    if key == "xmlns" {
      namespaces.insert(String::new(), value);
    } else if let Some(prefix) = key.strip_prefix("xmlns:") {
      namespaces.insert(prefix.to_string(), value);
    }
  }

  Ok(namespaces)
}

/// Consume an `xs:annotation` element and return its concatenated
/// `xs:documentation` text.
fn parse_annotation(reader: &mut Reader<&[u8]>) -> Result<String> {
  let mut documentation = String::new();

  loop {
    match reader.read_event()? {
      Event::Start(e) if local_name(e.name().as_ref()) == b"documentation" => loop {
        match reader.read_event()? {
          Event::Text(text) => {
            let decoded = reader.decoder().decode(text.as_ref())?;
            documentation.push_str(&unescape(&decoded)?);
          }
          Event::CData(data) => documentation.push_str(&String::from_utf8_lossy(data.as_ref())),
          Event::End(e) if local_name(e.name().as_ref()) == b"documentation" => break,
          Event::Eof => return Ok(documentation.trim().to_string()),
          _ => {}
        }
      },
      Event::End(e) if local_name(e.name().as_ref()) == b"annotation" => break,
      Event::Eof => break,
      _ => {}
    }
  }

  Ok(documentation.trim().to_string())
}

fn skip_element(reader: &mut Reader<&[u8]>, tag: &[u8]) -> Result<()> {
  reader.read_to_end(QName(tag))?;
  Ok(())
}

fn is_particle(name: &[u8]) -> bool {
  matches!(local_name(name), b"sequence" | b"choice" | b"all")
}

fn local_name(name: &[u8]) -> &[u8] {
  match name.iter().rposition(|byte| *byte == b':') {
    Some(index) => &name[index + 1..],
    None => name,
  }
}

fn xsd_local_name(value: &str) -> &str {
  match value.rsplit_once(':') {
    Some((_, suffix)) => suffix,
    None => value,
  }
}

#[cfg(test)]
mod tests {
  use super::repeatable_group_choice_element_names;
  use super::{ParsedParticleKind, ParsedParticleNode, parse_xsd, repeatable_choice_element_names};

  #[test]
  fn local_children_have_no_invented_prefix_and_inline_content_stays_local() {
    let schema = parse_xsd(
      r#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:r="urn:rel" targetNamespace="urn:test">
        <xs:complexType name="Page"><xs:sequence>
          <xs:element name="Title"><xs:simpleType><xs:restriction base="xs:string"/></xs:simpleType></xs:element>
          <xs:element name="Cell" type="xs:string"/>
          <xs:element ref="r:id"/>
        </xs:sequence></xs:complexType>
      </xs:schema>"#,
    ).unwrap();
    let names: Vec<_> = schema.complex_types["Page"]
      .children
      .iter()
      .map(|c| c.q_name.as_str())
      .collect();
    assert_eq!(names, ["Title", "Cell", "r:id"]);
  }

  #[test]
  fn anonymous_union_members_do_not_escape_the_named_type() {
    let schema = parse_xsd(
      r#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" targetNamespace="urn:test">
        <xs:simpleType name="Rotation"><xs:union>
          <xs:simpleType><xs:restriction base="xs:int"><xs:enumeration value="255"/></xs:restriction></xs:simpleType>
          <xs:simpleType><xs:restriction base="xs:int"><xs:maxInclusive value="180"/></xs:restriction></xs:simpleType>
        </xs:union></xs:simpleType>
        <xs:simpleType name="After"><xs:restriction base="xs:string"><xs:enumeration value="ok"/></xs:restriction></xs:simpleType>
      </xs:schema>"#,
    ).unwrap();
    assert!(schema.simple_types["Rotation"].is_empty());
    assert_eq!(schema.simple_types["After"], ["ok"]);
  }

  #[test]
  fn malformed_inputs_cannot_supply_default_schema_facts() {
    let open =
      r#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" targetNamespace="urn:test">"#;
    assert!(parse_xsd(open).is_err());
    for input in [
      r#"<xs:complexType name="X"/><xs:complexType name="X"/>"#,
      r#"<xs:element name="x"/><xs:element name="x"/>"#,
      r#"<xs:complexType name="X"><xs:sequence maxOccurs="zero"/></xs:complexType>"#,
      r#"<xs:complexType name="X"><xs:sequence><xs:element name="x" minOccurs="-1"/></xs:sequence></xs:complexType>"#,
      r#"<xs:complexType name="X"><xs:choice minOccurs="2" maxOccurs="1"/></xs:complexType>"#,
    ] {
      let xml = format!("{open}{input}</xs:schema>");
      assert!(parse_xsd(&xml).is_err(), "{input}");
    }
  }

  #[test]
  fn captures_top_level_choice_particle() {
    let xsd = parse_xsd(
      r#"
      <xsd:schema xmlns:xsd="http://www.w3.org/2001/XMLSchema" targetNamespace="urn:test">
        <xsd:complexType name="CT_Font">
          <xsd:choice maxOccurs="unbounded">
            <xsd:element name="name" type="xsd:string"/>
            <xsd:element name="sz" type="xsd:string"/>
          </xsd:choice>
        </xsd:complexType>
      </xsd:schema>
      "#,
    )
    .expect("parse xsd");

    let font = xsd.complex_types.get("CT_Font").expect("CT_Font");
    let particle = font.top_level_particle.expect("top level particle");

    assert_eq!(particle.kind, ParsedParticleKind::Choice);
    assert_eq!(particle.min_occurs, 1);
    assert_eq!(particle.max_occurs, u64::MAX);
  }

  #[test]
  fn reads_element_alternatives() {
    let xsd = parse_xsd(
      r#"
      <xsd:schema xmlns:xsd="http://www.w3.org/2001/XMLSchema" targetNamespace="urn:test">
        <xsd:complexType name="Sheet_Type">
          <xsd:sequence>
            <xsd:element name="Cell" type="Cell_Type">
              <xsd:alternative test="@N = 'PinX'" type="PinX_Type"/>
            </xsd:element>
          </xsd:sequence>
        </xsd:complexType>
      </xsd:schema>
      "#,
    )
    .expect("parse xsd");

    let sheet = xsd.complex_types.get("Sheet_Type").expect("Sheet_Type");
    let cell = sheet
      .children
      .iter()
      .find(|child| child.q_name == "Cell")
      .expect("Cell");
    assert_eq!(cell.alternatives.len(), 1);
    assert_eq!(cell.alternatives[0].test, "@N = 'PinX'");
    assert_eq!(cell.alternatives[0].type_name, "PinX_Type");
  }

  #[test]
  fn resolves_repeated_elements_through_group_refs() {
    let xsd = parse_xsd(
      r#"
      <xsd:schema xmlns:xsd="http://www.w3.org/2001/XMLSchema" targetNamespace="urn:test">
        <xsd:group name="EG_RPrBase">
          <xsd:choice>
            <xsd:element name="b" type="CT_OnOff"/>
            <xsd:element name="sz" type="CT_HpsMeasure"/>
          </xsd:choice>
        </xsd:group>
        <xsd:group name="EG_RPrContent">
          <xsd:sequence>
            <xsd:group ref="EG_RPrBase" minOccurs="0" maxOccurs="unbounded"/>
            <xsd:element name="rPrChange" type="CT_RPrChange" minOccurs="0"/>
          </xsd:sequence>
        </xsd:group>
        <xsd:complexType name="CT_RPr">
          <xsd:sequence>
            <xsd:group ref="EG_RPrContent" minOccurs="0"/>
          </xsd:sequence>
        </xsd:complexType>
      </xsd:schema>
      "#,
    )
    .expect("parse xsd");

    assert!(matches!(
      xsd.groups.get("EG_RPrBase"),
      Some(ParsedParticleNode::Group { .. })
    ));
    assert_eq!(
      repeatable_choice_element_names(&xsd, "CT_RPr")
        .into_iter()
        .collect::<Vec<_>>(),
      vec!["b".to_string(), "sz".to_string()],
    );
  }

  #[test]
  fn resolves_repeated_named_choice_group_elements() {
    let xsd = parse_xsd(
      r#"
      <xsd:schema xmlns:xsd="http://www.w3.org/2001/XMLSchema" targetNamespace="urn:test">
        <xsd:group name="EG_RPrBase">
          <xsd:choice>
            <xsd:element name="b" type="CT_OnOff"/>
            <xsd:element name="sz" type="CT_HpsMeasure"/>
          </xsd:choice>
        </xsd:group>
        <xsd:group name="EG_RPrContent">
          <xsd:sequence>
            <xsd:group ref="EG_RPrBase" minOccurs="0" maxOccurs="unbounded"/>
            <xsd:element name="rPrChange" type="CT_RPrChange" minOccurs="0"/>
          </xsd:sequence>
        </xsd:group>
        <xsd:complexType name="CT_RPr">
          <xsd:sequence>
            <xsd:group ref="EG_RPrContent" minOccurs="0"/>
          </xsd:sequence>
        </xsd:complexType>
      </xsd:schema>
      "#,
    )
    .expect("parse xsd");

    assert_eq!(
      repeatable_group_choice_element_names(&xsd, "CT_RPr", "EG_RPrBase")
        .into_iter()
        .collect::<Vec<_>>(),
      vec!["b".to_string(), "sz".to_string()],
    );
  }
}
