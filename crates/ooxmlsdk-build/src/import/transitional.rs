//! Refine only the unambiguous relationships between a Transitional XSD
//! and the upstream model. Resolve references before applying local edits.
use crate::simple_type::xsd_measure_value_type;
use crate::{Result, metadata};
use crate::{
  import::xsd::{ParsedParticleKind, ParsedXsd, parse_xsd, repeatable_group_choice_element_names},
  metadata::open_xml::*,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub(super) fn load(dir: &Path) -> Result<HashMap<String, ParsedXsd>> {
  let mut files = HashMap::new();
  let mut sources = HashMap::new();
  for path in metadata::files(dir, "xsd")? {
    let xsd = parse_xsd(&std::fs::read_to_string(&path)?)
      .map_err(|e| format!("{}: {e}", path.display()))?;
    if files.contains_key(&xsd.target_namespace) {
      return Err(format!("duplicate XSD namespace at {}", path.display()).into());
    }
    sources.insert(path, xsd.target_namespace.clone());
    files.insert(xsd.target_namespace.clone(), xsd);
  }
  // Resolve only the checked-in collection. Locationless imports (xml:*)
  // intentionally have no local XSD.
  for xsd in files.values() {
    for import in &xsd.imports {
      if !import.schema_location.is_empty()
        && sources.get(&dir.join(&import.schema_location)) != Some(&import.namespace)
      {
        return Err(
          format!(
            "{}: expected {} to declare {}",
            xsd.target_namespace, import.schema_location, import.namespace
          )
          .into(),
        );
      }
    }
  }
  Ok(files)
}

type Names = HashMap<String, String>;

pub(super) fn refine(
  schema: &mut OpenXmlSchema,
  prefix: &str,
  xsd: &ParsedXsd,
  names: &mut Names,
) -> Result<()> {
  let replacements = element_types(prefix, xsd, &schema.types);
  // Replacing local measure attributes with an inherited declaration is
  // safe only while that base still covers them (currently w:tblInd).
  for ty in &schema.types {
    if let Some((_, base)) = replacements.get(&ty.name)
      && *base != "OnOffType"
      && !ty.attributes.is_empty()
    {
      let parent = schema
        .types
        .iter()
        .find(|t| t.class_name == *base)
        .ok_or_else(|| format!("{}: missing measure base {base}", ty.name))?;
      for attr in &ty.attributes {
        if !attr.extra.is_empty()
          || !attr.validators.is_empty()
          || !parent.attributes.iter().any(|a| a.q_name == attr.q_name)
        {
          return Err(
            format!(
              "{}: {base} would discard metadata on {}",
              ty.name, attr.q_name
            )
            .into(),
          );
        }
      }
    }
  }
  // Two public classes can share the same XSD type and wire element
  // (the default and exception forms of w:left / w:right). Keep distinct
  // upstream IDs and bind the child references explicitly in that case.
  let declarations: HashSet<_> = schema.types.iter().map(|t| t.name.clone()).collect();
  let mut children = Names::new();
  for ty in &mut schema.types {
    if let Some((name, base)) = replacements.get(&ty.name) {
      if declarations.contains(name) {
        children.insert(name.clone(), ty.name.clone());
      } else {
        names.insert(ty.name.clone(), name.clone());
        ty.name.clone_from(name);
      }
      ty.base_class = (*base).into();
      // The scalar on/off leaf already inherits all its attributes.
      if *base != "OnOffType" {
        ty.is_derived = true;
        ty.is_leaf_element = false;
        ty.attributes.clear();
      }
    }
    let Some(complex) = complex_name(&ty.name) else {
      continue;
    };
    let Some(source) = xsd.complex_types.get(complex) else {
      continue;
    };
    if (ty.composite_type == "OneSequence"
      || (ty.composite_type.is_empty() && ty.particle.kind == "Sequence"))
      && source
        .top_level_particle
        .is_some_and(|p| p.kind == ParsedParticleKind::Choice && p.max_occurs == u64::MAX)
    {
      ty.composite_type = "XsdRepeatableChoice".into();
    }
    for attr in &mut ty.attributes {
      if is_measure_override_candidate_type(&attr.r#type)
        && let Some(value) = source
          .attributes
          .iter()
          .find(|a| local(&a.q_name) == local(&attr.q_name))
          .and_then(|a| xsd_measure_value_type(&a.xsd_type))
      {
        attr.r#type = value.into();
      }
    }
    let group = repeatable_group_choice_element_names(xsd, complex, "EG_RPrBase");
    if !group.is_empty() {
      let matches = |child: &OpenXmlSchemaTypeChild| {
        child
          .name
          .rsplit_once('/')
          .and_then(|(_, e)| e.split_once(':'))
          .is_some_and(|(p, n)| p == prefix && group.contains(n))
      };
      if let Some(first) = ty.children.iter().position(matches) {
        let len = ty.children[first..]
          .iter()
          .take_while(|v| matches(v))
          .count();
        // Office extensions split off w:oMath on CT_ParaRPr. An isolated
        // element remains a direct child and does not belong to this run.
        if ty.children[first + len..]
          .windows(2)
          .any(|v| v.iter().all(matches))
        {
          return Err(format!("{}: multiple EG_RPrBase runs", ty.name).into());
        }
        if len > 1 {
          ty.repeatable_group = Some(RepeatableGroup {
            first: ty.children[first].name.clone(),
            last: ty.children[first + len - 1].name.clone(),
            property_name: "RunPropertiesChoice".into(),
            property_comments: "Run properties choice.".into(),
          });
        }
      }
    }
  }
  if !children.is_empty() {
    resolve(schema, &children);
  }
  Ok(())
}

pub(super) fn rename(name: &mut String, names: &Names) {
  if let Some(new) = names.get(name) {
    name.clone_from(new)
  }
}

pub(super) fn resolve(schema: &mut OpenXmlSchema, names: &Names) {
  fn walk(p: &mut OpenXmlSchemaTypeParticle, names: &Names) {
    rename(&mut p.name, names);
    for item in &mut p.items {
      walk(item, names)
    }
  }
  for ty in &mut schema.types {
    for child in &mut ty.children {
      rename(&mut child.name, names)
    }
    for extra in &mut ty.additional_elements {
      rename(extra, names)
    }
    if let Some(group) = &mut ty.repeatable_group {
      rename(&mut group.first, names);
      rename(&mut group.last, names);
    }
    walk(&mut ty.particle, names);
  }
}
fn local(qname: &str) -> &str {
  qname.rsplit_once(':').map_or(qname, |(_, name)| name)
}

fn complex_name(name: &str) -> Option<&str> {
  Some(local(name.split_once('/')?.0))
}

fn element_name(name: &str) -> Option<&str> {
  let element = name.split_once('/')?.1;
  (!element.is_empty()).then(|| local(element))
}

/// A wire name may describe several distinct public types. Use a global
/// refinement only if both the XSD and the upstream class are unambiguous.
/// Table widths are resolved in their parent instead (e.g. w:left).
fn element_types(
  prefix: &str,
  xsd: &ParsedXsd,
  types: &[OpenXmlSchemaType],
) -> HashMap<String, (String, &'static str)> {
  let mut result = HashMap::new();
  if prefix.is_empty() {
    return result;
  }

  let mut by_element = HashMap::<_, HashSet<_>>::new();
  for parent in xsd.complex_types.values().chain(xsd.root_elements.values()) {
    for child in &parent.children {
      if !child.r#type.is_empty() {
        by_element
          .entry(local(&child.q_name))
          .or_default()
          .insert(local(&child.r#type));
      }
    }
  }
  let mut counts = HashMap::new();
  for name in types.iter().filter_map(|ty| element_name(&ty.name)) {
    *counts.entry(name).or_insert(0usize) += 1;
  }

  for ty in types {
    let Some(complex) = complex_name(&ty.name) else {
      continue;
    };
    if let Some(element) = element_name(&ty.name)
      && counts[element] == 1
      && let Some(candidates) = by_element.get(element)
      && candidates.len() == 1
    {
      let base = match *candidates.iter().next().unwrap() {
        "CT_OnOff" if complex == "CT_OnOffOnly" && ty.base_class == "OnOffOnlyType" => {
          Some(("CT_OnOff", "OnOffType"))
        }
        "CT_TwipsMeasure" if complex != "CT_TwipsMeasure" => {
          Some(("CT_TwipsMeasure", "TwipsMeasureType"))
        }
        "CT_SignedTwipsMeasure" if complex != "CT_SignedTwipsMeasure" => {
          Some(("CT_SignedTwipsMeasure", "SignedTwipsMeasureType"))
        }
        _ => None,
      };
      if let Some((target, class)) = base {
        result.insert(
          ty.name.clone(),
          (format!("{prefix}:{target}/{prefix}:{element}"), class),
        );
      }
    }

    let Some(parent) = xsd.complex_types.get(complex) else {
      continue;
    };
    for child in &ty.children {
      if let Some(name) = element_name(&child.name)
        && complex_name(&child.name) != Some("CT_TblWidth")
        && parent
          .children
          .iter()
          .any(|c| local(&c.r#type) == "CT_TblWidth" && local(&c.q_name) == name)
      {
        result.insert(
          child.name.clone(),
          (
            format!("{prefix}:CT_TblWidth/{prefix}:{name}"),
            "TableWidthType",
          ),
        );
      }
    }
  }
  result
}

fn is_integer_value_type(type_name: &str) -> bool {
  matches!(
    type_name,
    "SByteValue"
      | "ByteValue"
      | "Int16Value"
      | "UInt16Value"
      | "Int32Value"
      | "UInt32Value"
      | "Int64Value"
      | "UInt64Value"
      | "IntegerValue"
  )
}

fn is_measure_override_candidate_type(type_name: &str) -> bool {
  is_integer_value_type(type_name) || type_name == "StringValue"
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn transitional_imports_require_the_named_file_and_namespace() -> Result<()> {
    let stage = crate::output::Stage::new()?;
    let dir = &stage.0;
    std::fs::write(
      dir.join("a.xsd"),
      r#"<schema targetNamespace="urn:a">
      <import namespace="urn:b" schemaLocation="b.xsd"/>
      <import namespace="http://www.w3.org/XML/1998/namespace"/>
    </schema>"#,
    )?;
    assert!(load(dir).unwrap_err().to_string().contains("b.xsd"));
    std::fs::write(dir.join("b.xsd"), r#"<schema targetNamespace="urn:c"/>"#)?;
    assert!(load(dir).unwrap_err().to_string().contains("urn:b"));
    std::fs::write(dir.join("b.xsd"), r#"<schema targetNamespace="urn:b"/>"#)?;
    assert_eq!(load(dir)?.len(), 2);
    Ok(())
  }

  #[test]
  fn upgrades_only_unbounded_choices_from_both_sdk_sequence_forms() {
    let xsd = parse_xsd(
      r#"<xsd:schema xmlns:xsd="http://www.w3.org/2001/XMLSchema" targetNamespace="urn:test">
        <xsd:complexType name="CT_Font">
          <xsd:choice maxOccurs="unbounded">
            <xsd:element name="name" type="xsd:string"/>
            <xsd:element name="sz" type="xsd:string"/>
          </xsd:choice>
        </xsd:complexType>
        <xsd:complexType name="CT_Other">
          <xsd:sequence><xsd:element name="name" type="xsd:string"/></xsd:sequence>
        </xsd:complexType>
      </xsd:schema>"#,
    )
    .unwrap();
    let mut schema: OpenXmlSchema = serde_json::from_str(
      r#"{"Types":[
      {"Name":"x:CT_Font/x:font","CompositeType":"OneSequence"},
      {"Name":"x:CT_Font/x:rPr","Particle":{"Kind":"Sequence"}},
      {"Name":"x:CT_Other/x:other","CompositeType":"OneSequence"}
    ]}"#,
    )
    .unwrap();
    refine(&mut schema, "x", &xsd, &mut Names::new()).unwrap();
    assert_eq!(schema.types[0].composite_type, "XsdRepeatableChoice");
    assert_eq!(schema.types[1].composite_type, "XsdRepeatableChoice");
    assert_eq!(schema.types[2].composite_type, "OneSequence");
  }

  #[test]
  fn on_off_refinements_respect_both_sources_of_ambiguity() {
    // w:hidden has two public bindings. The spelling has no special meaning.
    let xsd = parse_xsd(
      r#"<xsd:schema xmlns:xsd="http://www.w3.org/2001/XMLSchema" targetNamespace="urn:test">
        <xsd:complexType name="CT_Style">
          <xsd:sequence>
            <xsd:element name="sameName" type="CT_OnOff"/>
            <xsd:element name="conflict" type="CT_OnOff"/>
            <xsd:element name="hidden" type="CT_OnOff"/>
          </xsd:sequence>
        </xsd:complexType>
        <xsd:complexType name="CT_Unrelated">
          <xsd:sequence><xsd:element name="conflict" type="xsd:string"/></xsd:sequence>
        </xsd:complexType>
      </xsd:schema>"#,
    )
    .unwrap();
    let mut schema: OpenXmlSchema = serde_json::from_str(
      r#"{"Types":[
      {"Name":"w:CT_OnOffOnly/w:sameName","BaseClass":"OnOffOnlyType"},
      {"Name":"w:CT_OnOff/w:sameName","BaseClass":"OnOffType"},
      {"Name":"w:CT_OnOffOnly/w:conflict","BaseClass":"OnOffOnlyType"},
      {"Name":"w:CT_OnOffOnly/w:hidden","BaseClass":"OnOffOnlyType"}
    ]}"#,
    )
    .unwrap();
    let mut changed = Names::new();
    refine(&mut schema, "w", &xsd, &mut changed).unwrap();
    assert_eq!(
      changed,
      Names::from([(
        "w:CT_OnOffOnly/w:hidden".into(),
        "w:CT_OnOff/w:hidden".into()
      )])
    );
    assert_eq!(schema.types[3].base_class, "OnOffType");
  }
}
