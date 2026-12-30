//! Resolve indices for the checked-in model. This module does not consult
//! upstream files, schema extensions, XSDs or previous generator output.
use crate::metadata::open_xml::{OpenXmlNamespace, OpenXmlSchema, OpenXmlSchemaTypeParticle};
use crate::{
  Result,
  metadata::Data,
  sdk_code::part_codegen_ir::{PartModuleDecl, build_parts},
};
use std::{
  collections::{HashMap, HashSet},
  path::Path,
};

#[derive(Debug, Default)]
pub struct Context {
  pub parts: Vec<PartModuleDecl>,
  pub schemas: Vec<OpenXmlSchema>,
  pub namespaces: Vec<OpenXmlNamespace>,
  pub namespace_uri_prefix_map: HashMap<String, String>,
  pub prefix_typed_namespace_map: HashMap<String, String>,
}

impl Context {
  pub fn new(data_dir: &Path) -> Result<Self> {
    let data = Data::read(data_dir)?;
    Self::from_data(data)
  }

  fn from_data(data: Data) -> Result<Self> {
    let namespace_uri_prefix_map = check_namespaces(&data.namespaces)?;
    unique(
      "typed prefix",
      data.typed_namespaces.iter().map(|n| n.prefix.as_str()),
    )?;
    unique(
      "part module",
      data.parts.values().map(|p| p.module_name.as_str()),
    )?;
    unique(
      "schema module",
      data.schemas.values().map(|s| s.module_name.as_str()),
    )?;
    unique(
      "schema namespace",
      data.schemas.values().map(|s| s.target_namespace.as_str()),
    )?;
    for ns in &data.typed_namespaces {
      if !data.namespaces.iter().any(|n| n.prefix == ns.prefix) {
        return Err(format!("unregistered typed prefix {}", ns.prefix).into());
      }
    }
    let parts = build_parts(&data)?;
    let mut schemas: Vec<_> = data.schemas.into_values().collect();
    schemas.sort_by(|a, b| a.module_name.cmp(&b.module_name));
    unique(
      "enum type",
      schemas
        .iter()
        .flat_map(|s| s.enums.iter().map(|e| e.r#type.as_str())),
    )?;
    let mut declared = HashMap::with_capacity(schemas.iter().map(|s| s.types.len()).sum());
    for schema in &schemas {
      let module = &schema.module_name;
      if schema.typed_namespace.is_empty()
        && !namespace_uri_prefix_map.contains_key(&schema.target_namespace)
      {
        return Err(
          format!(
            "{module}: unregistered namespace {}",
            schema.target_namespace
          )
          .into(),
        );
      }
      unique(module, schema.types.iter().map(|t| t.name.as_str()))?;
      unique(
        module,
        schema
          .types
          .iter()
          .map(|t| t.class_name.as_str())
          .chain(schema.enums.iter().map(|e| e.name.as_str())),
      )?;
      for ty in &schema.types {
        // Abstract bases such as w:CT_OnOff/ also occur in extension schemas.
        // Only concrete elements may be referenced as children or particles.
        if !ty.name.ends_with('/')
          && let Some(old) = declared.insert(ty.name.as_str(), module.as_str())
        {
          return Err(format!("duplicate type {} in {old} and {module}", ty.name).into());
        }
      }
    }
    for ty in schemas.iter().flat_map(|s| &s.types) {
      unique(
        &ty.name,
        ty.attributes
          .iter()
          .flat_map(|a| std::iter::once(&a.q_name).chain(&a.read_aliases))
          .map(String::as_str),
      )?;
      unique(&ty.name, ty.children.iter().map(|c| c.name.as_str()))?;
      for child in &ty.children {
        if !declared.contains_key(child.name.as_str()) {
          return Err(format!("{}: unknown child {}", ty.name, child.name).into());
        }
      }
      check_particle(&ty.particle, &ty.name, &declared)?;
    }
    Ok(Self {
      parts,
      schemas,
      namespace_uri_prefix_map,
      prefix_typed_namespace_map: data
        .typed_namespaces
        .into_iter()
        .map(|n| (n.prefix, n.namespace))
        .collect(),
      namespaces: data.namespaces,
    })
  }
}

fn check_namespaces(items: &[OpenXmlNamespace]) -> Result<HashMap<String, String>> {
  unique("namespace prefix", items.iter().map(|n| n.prefix.as_str()))?;
  let mut canonical = HashMap::new();
  let mut names = HashSet::new();
  for n in items {
    if n.prefix.is_empty() != n.uri.is_empty() || (n.supplemental && n.uri.is_empty()) {
      return Err(format!("incomplete namespace {:?}", n.prefix).into());
    }
    if n.schema_prefix.is_empty() {
      if !n.wire_prefix.is_empty() || !names.insert(n.uri.as_str()) {
        return Err(format!("duplicate or ambiguous namespace URI {}", n.uri).into());
      }
      canonical.insert(n.uri.clone(), n.prefix.clone());
    }
  }
  for n in items {
    if !n.schema_prefix.is_empty() {
      let base = items
        .iter()
        .find(|e| e.prefix == n.schema_prefix && !e.supplemental)
        .ok_or_else(|| format!("{}: unknown base namespace {}", n.prefix, n.schema_prefix))?;
      if !n.supplemental
        || n.version != base.version && !(n.version == "Office2007" && base.version.is_empty())
        || (!n.wire_prefix.is_empty() && n.wire_prefix != base.prefix)
        || (n.uri != base.uri && !names.insert(n.uri.as_str()))
      {
        return Err(format!("{}: inconsistent variant of {}", n.prefix, base.prefix).into());
      }
    }
    for alias in &n.read_aliases {
      if alias.is_empty() || !names.insert(alias.as_str()) {
        return Err(format!("{}: duplicate namespace alias {alias}", n.prefix).into());
      }
    }
  }
  Ok(canonical)
}

fn unique<'a>(owner: &str, names: impl Iterator<Item = &'a str>) -> Result<()> {
  let mut seen = HashSet::with_capacity(names.size_hint().0);
  for name in names {
    if !seen.insert(name) {
      return Err(format!("{owner}: duplicate {name:?}").into());
    }
  }
  Ok(())
}

fn check_particle(
  particle: &OpenXmlSchemaTypeParticle,
  parent: &str,
  types: &HashMap<&str, &str>,
) -> Result<()> {
  if !particle.name.is_empty() && !types.contains_key(particle.name.as_str()) {
    return Err(format!("{parent}: unknown particle {}", particle.name).into());
  }
  for child in &particle.items {
    check_particle(child, parent, types)?;
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::metadata::open_xml::*;

  #[test]
  fn variants_share_a_schema_without_redefining_its_prefix_or_uri() {
    let ns = |prefix: &str, uri: &str| OpenXmlNamespace {
      prefix: prefix.into(),
      uri: uri.into(),
      ..Default::default()
    };
    let mut entries = [
      ns("v", "urn:v"),
      OpenXmlNamespace {
        supplemental: true,
        schema_prefix: "v".into(),
        ..ns("vAlternate", "urn:v")
      },
      OpenXmlNamespace {
        supplemental: true,
        schema_prefix: "v".into(),
        wire_prefix: "v".into(),
        ..ns("vPreview", "urn:preview")
      },
    ];
    let canonical = check_namespaces(&entries).unwrap();
    assert_eq!(canonical["urn:v"], "v");
    assert!(!canonical.contains_key("urn:preview"));
    entries[0].read_aliases.push("urn:preview".into());
    assert!(check_namespaces(&entries).is_err());
    entries[0].read_aliases.clear();
    entries[1].schema_prefix = "missing".into();
    assert!(check_namespaces(&entries).is_err());
  }

  #[test]
  fn names_are_checked_before_rust_generation() {
    let data = Data {
      namespaces: vec![
        OpenXmlNamespace {
          prefix: "a".into(),
          uri: "urn:1".into(),
          ..Default::default()
        },
        OpenXmlNamespace {
          prefix: "a".into(),
          uri: "urn:2".into(),
          ..Default::default()
        },
      ],
      ..Default::default()
    };
    assert!(
      Context::from_data(data)
        .unwrap_err()
        .to_string()
        .contains("namespace prefix")
    );
  }

  #[test]
  fn check_the_keys_used_by_the_codegen_indices() {
    let mut schema = OpenXmlSchema {
      module_name: "a".into(),
      typed_namespace: "test".into(),
      types: vec![OpenXmlSchemaType {
        name: "a:CT_Base/".into(),
        class_name: "Base".into(),
        ..Default::default()
      }],
      enums: vec![OpenXmlSchemaEnum {
        name: "Kind".into(),
        r#type: "a:ST_Kind".into(),
        ..Default::default()
      }],
      ..Default::default()
    };
    let check = |s: &OpenXmlSchema| {
      let mut data = Data::default();
      data.schemas.insert(s.module_name.clone(), s.clone());
      Context::from_data(data)
    };
    check(&schema).unwrap();
    schema.enums[0].name = "Base".into();
    assert!(check(&schema).unwrap_err().to_string().contains("Base"));
    schema.enums[0].name = "Kind".into();
    schema.enums.push(OpenXmlSchemaEnum {
      name: "Other".into(),
      ..schema.enums[0].clone()
    });
    assert!(
      check(&schema)
        .unwrap_err()
        .to_string()
        .contains("a:ST_Kind")
    );
    schema.enums.pop();
    schema.types[0].children.push(OpenXmlSchemaTypeChild {
      name: "a:CT_Base/".into(),
      ..Default::default()
    });
    assert!(
      check(&schema)
        .unwrap_err()
        .to_string()
        .contains("unknown child")
    );
  }

  #[test]
  fn local_name_coincidences_do_not_resolve_unknown_particles() {
    let mut data = Data::default();
    data.schemas.insert(
      "a".into(),
      OpenXmlSchema {
        module_name: "a".into(),
        typed_namespace: "test".into(),
        types: vec![OpenXmlSchemaType {
          name: "a:CT_Entry/a:entry".into(),
          class_name: "Entry".into(),
          particle: OpenXmlSchemaTypeParticle {
            kind: "Sequence".into(),
            items: vec![OpenXmlSchemaTypeParticle {
              name: "b:CT_Entry/b:entry".into(),
              ..Default::default()
            }],
            ..Default::default()
          },
          ..Default::default()
        }],
        ..Default::default()
      },
    );
    let err = Context::from_data(data).unwrap_err().to_string();
    assert!(
      err.contains("a:CT_Entry/a:entry") && err.contains("b:CT_Entry/b:entry"),
      "{err}"
    );
  }
}
