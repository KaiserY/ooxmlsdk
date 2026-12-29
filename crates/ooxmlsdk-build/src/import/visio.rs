//! The Office Visio schema supplies the complete type graph. MS-VSDX describes
//! a few additional wire forms, notably mixed text. Keep these decisions on
//! the import side so generation needs no knowledge of the two XSD editions.
use crate::{
  Result,
  import::{
    xsd::{ParsedXsd, parse_xsd},
    xsd_schema_gen::{
      NamespaceGenConfig, build_open_xml_schema, load_imported_schemas, occur_list,
    },
  },
  metadata::open_xml::*,
  metadata::{self, Data},
};
use serde::Deserialize;
use std::{collections::HashMap, path::Path};

pub(crate) const MODULE: &str = "schemas_microsoft_com_office_visio_2012_main";

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Package {
  prefix: String,
  uri: String,
  namespace: String,
  after_prefix: String,
  #[serde(deserialize_with = "crate::metadata::declared")]
  root_attributes: Vec<OpenXmlSchemaTypeAttribute>,
  cell_extension: String,
  supplemental_elements: Vec<SupplementalElement>,
  #[serde(deserialize_with = "crate::metadata::declared")]
  parts: Vec<OpenXmlPart>,
}

/// A wire element missing in the Office XSD. Name the target parents
/// explicitly because there are many specialized bindings for visio:Row.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct SupplementalElement {
  name: String,
  parents: Vec<String>,
}

pub(super) fn project(data: &mut Data, schemas: &Path) -> Result<()> {
  let package: Package = metadata::read(&schemas.join("extensions/visio.json"))?;
  let dir = schemas.join("VisioXMLSchema");
  let main = parse_xsd(&std::fs::read_to_string(dir.join("visio-main.xsd"))?)?;
  let vsdx = parse_xsd(&std::fs::read_to_string(dir.join("ms-vsdx.xsd"))?)?;
  if main.target_namespace != vsdx.target_namespace {
    return Err("Visio source namespaces differ".into());
  }
  let prefix = &package.prefix;
  if data
    .namespaces
    .iter()
    .any(|n| n.prefix == *prefix || n.uri == package.uri)
    || data.typed_namespaces.iter().any(|n| n.prefix == *prefix)
  {
    return Err("Visio namespace already supplied by upstream".into());
  }
  let pos = data
    .namespaces
    .iter()
    .position(|n| n.prefix == package.after_prefix)
    .ok_or("missing Visio namespace anchor")?;
  data.namespaces.insert(
    pos + 1,
    OpenXmlNamespace {
      prefix: prefix.clone(),
      uri: package.uri.clone(),
      ..Default::default()
    },
  );
  let pos = data
    .typed_namespaces
    .iter()
    .position(|n| n.prefix == package.after_prefix)
    .ok_or("missing typed Visio anchor")?;
  data.typed_namespaces.insert(
    pos + 1,
    TypedNamespace {
      extra: Default::default(),
      prefix: prefix.clone(),
      namespace: package.namespace,
    },
  );
  let mut roots = HashMap::new();
  let mut typed = Vec::new();
  for part in package.parts {
    if !part.root_element.is_empty() {
      if roots
        .insert(part.root_element.clone(), part.name.clone())
        .is_some()
      {
        return Err(format!("duplicate root {}", part.root_element).into());
      }
      typed.push(TypedSchema {
        name: format!("{}/{prefix}:{}", part.root, part.root_element),
        class_name: part.root_element.clone(),
        part_class_name: part.name.clone(),
        ..Default::default()
      });
    }
    if data.parts.insert(part.name.clone(), part).is_some() {
      return Err("duplicate Visio part".into());
    }
  }

  let cfg = NamespaceGenConfig {
    prefix: prefix.clone(),
    emitted_target_namespace: Some(package.uri),
    part_root_elements: roots,
    namespace_prefixes: data
      .namespaces
      .iter()
      .map(|n| (n.uri.clone(), n.prefix.clone()))
      .collect(),
    schema_dir: Some(dir),
    ..Default::default()
  };
  let mut schema = build_open_xml_schema(&main, &load_imported_schemas(&main, &cfg)?, &cfg);
  schema.module_name = MODULE.to_owned();
  for root in &typed {
    // Comments occurs both as an embedded element and as a part root.
    let ty = element(&mut schema, &root.name)?;
    ty.part.clone_from(&root.part_class_name);
  }

  extend_cell(&mut schema, &main, &package.cell_extension, prefix)?;
  let mut supplement = build_open_xml_schema(&vsdx, &Default::default(), &cfg);
  for entry in package.supplemental_elements {
    entry.add(&mut schema, &mut supplement)?;
  }
  // Both Cell and Trigger allow mixed content. Only Cell uses character
  // data as a value when the V attribute is absent.
  if vsdx.complex_types.get("Cell_Type").is_some_and(|t| t.mixed) {
    element(&mut schema, "visio:Cell_Type/visio:Cell")?.text_value_type = "xsd:string".into();
  }
  if vsdx.complex_types.get("Text_Type").is_some_and(|t| t.mixed) {
    let text = element(&mut schema, "visio:Text_Type/visio:Text")?;
    text.binding = Some(ElementBinding::Choice(ChoiceBinding {
      contains: "visio:cp".into(),
      mixed: true,
      ..Default::default()
    }));
  }
  apply_rules(&mut schema, &schemas.join("extensions/schemas"))?;
  for ty in schema.types.iter_mut().filter(|t| !t.part.is_empty()) {
    for attr in &package.root_attributes {
      if !ty.attributes.iter().any(|a| a.q_name == attr.q_name) {
        ty.attributes.push(attr.clone())
      }
    }
  }
  if data.typed.insert(MODULE.into(), typed).is_some()
    || data.schemas.insert(MODULE.into(), schema).is_some()
  {
    return Err("upstream already supplies Visio".into());
  }
  Ok(())
}

impl SupplementalElement {
  fn add(self, schema: &mut OpenXmlSchema, source: &mut OpenXmlSchema) -> Result<()> {
    use super::extensions::{insert_child, slot};
    if self.parents.is_empty() || schema.types.iter().any(|ty| ty.name == self.name) {
      return Err(
        format!(
          "{} needs parents and must be absent from visio-main.xsd",
          self.name
        )
        .into(),
      );
    }
    let ty = element(source, &self.name)?.clone();
    for name in self.parents {
      let (_, tag) = name.split_once('/').ok_or("expected a Visio parent")?;
      let mut matches = source
        .types
        .iter_mut()
        .filter(|t| t.name.split_once('/').is_some_and(|(_, q)| q == tag));
      let parent = matches
        .next()
        .ok_or_else(|| format!("MS-VSDX has no {tag}"))?;
      if matches.next().is_some() {
        return Err(format!("ambiguous MS-VSDX parent {tag}").into());
      }
      let child = parent
        .children
        .iter()
        .find(|c| c.name == self.name)
        .ok_or_else(|| format!("missing {} under {}", self.name, parent.name))?;
      let (siblings, index) = slot(&mut parent.particle, &self.name)?;
      let anchor = siblings[..index]
        .last()
        .ok_or("expected a preceding element")?;
      insert_child(
        element(schema, &name)?,
        &anchor.name,
        1,
        child.clone(),
        siblings[index].clone(),
      )?;
    }
    schema.types.push(ty);
    Ok(())
  }
}

fn apply_rules(schema: &mut OpenXmlSchema, dir: &Path) -> Result<()> {
  let file = dir.join(format!("{MODULE}.json"));
  let rules: super::extensions::Extensions = metadata::read(&file)?;
  rules
    .apply(schema)
    .map_err(|e| format!("{}: {e}", file.display()).into())
}

fn element<'a>(schema: &'a mut OpenXmlSchema, name: &str) -> Result<&'a mut OpenXmlSchemaType> {
  schema
    .types
    .iter_mut()
    .find(|t| t.name == name)
    .ok_or_else(|| format!("missing {name}").into())
}

fn extend_cell(
  schema: &mut OpenXmlSchema,
  source: &ParsedXsd,
  extension: &str,
  prefix: &str,
) -> Result<()> {
  let derived = source
    .complex_types
    .get(extension)
    .and_then(|t| t.derivation.as_deref())
    .filter(|d| d.is_extension && d.base == "Cell_Type")
    .ok_or("expected a Cell_Type extension")?;
  let [child] = derived.body.children.as_slice() else {
    return Err(format!("{extension}: expected one child").into());
  };
  let local = child.q_name.rsplit(':').next().unwrap();
  let name = format!(
    "{prefix}:{}/{prefix}:{local}",
    child.r#type.rsplit(':').next().unwrap()
  );
  element(schema, &name)?;
  let cell = element(schema, "visio:Cell_Type/visio:Cell")?;
  if cell.particle.kind != "Sequence" || cell.children.iter().any(|c| c.name == name) {
    return Err("Cell has changed, review the extension".into());
  }
  cell.children.push(OpenXmlSchemaTypeChild {
    extra: Default::default(),
    name: name.clone(),
    property_name: "SolutionXml".into(),
    property_comments: Some(
      "Application-specific XML stored in an extendable ShapeSheet cell.".into(),
    ),
  });
  cell.particle.items.push(OpenXmlSchemaTypeParticle {
    name,
    occurs: occur_list(child.min_occurs, child.max_occurs),
    ..Default::default()
  });
  Ok(())
}

#[cfg(test)]
pub(crate) fn for_test(root: &Path) -> Result<OpenXmlSchema> {
  let dir = root.join("schemas");
  let mut data = Data {
    namespaces: vec![OpenXmlNamespace {
      prefix: "v".into(),
      ..Default::default()
    }],
    typed_namespaces: vec![TypedNamespace {
      prefix: "v".into(),
      ..Default::default()
    }],
    ..Default::default()
  };
  project(&mut data, &dir)?;
  Ok(data.schemas.remove(MODULE).unwrap())
}
