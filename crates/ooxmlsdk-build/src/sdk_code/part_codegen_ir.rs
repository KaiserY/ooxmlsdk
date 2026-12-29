//! Resolve the package graph and root bindings once. PartHandle stores the
//! package state, so generated specifications need only roots and child markers.
use crate::{
  Result,
  metadata::Data,
  metadata::open_xml::{OpenXmlPart, OpenXmlPartChild},
};
use heck::{ToSnakeCase, ToUpperCamelCase};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Default)]
pub struct PartModuleDecl {
  pub module_name: String,
  pub struct_name: String,
  pub content_type: String,
  pub relationship_type: String,
  pub path_prefix: String,
  pub target_name: String,
  pub extension: String,
  pub is_package: bool,
  pub main_part_accessor_name: Option<String>,
  pub root_element_type: Option<String>,
  pub fields: Vec<PartFieldDecl>,
}

#[derive(Debug)]
pub struct PartFieldDecl {
  pub rust_name: String,
  pub rust_type: String,
  pub cardinality: PartChildCardinality,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartChildCardinality {
  Optional,
  Required,
  Repeated,
  RequiredRepeated,
}

impl From<&OpenXmlPartChild> for PartChildCardinality {
  fn from(child: &OpenXmlPartChild) -> Self {
    match (
      child.min_occurs_is_non_zero,
      child.max_occurs_great_than_one,
    ) {
      (false, false) => Self::Optional,
      (true, false) => Self::Required,
      (false, true) => Self::Repeated,
      (true, true) => Self::RequiredRepeated,
    }
  }
}

pub(crate) fn build_parts(data: &Data) -> Result<Vec<PartModuleDecl>> {
  // Abstract names (for example a:CT_Color/) occur in several schemas.
  // A typed file owns declarations in its own module, including when the
  // upstream filename uses a hyphen and the XSD projection an underscore.
  let mut modules: HashMap<_, _> = data
    .schemas
    .values()
    .map(|schema| (schema.module_name.as_str(), schema))
    .collect();
  let mut roots = HashMap::new();
  for (file, entries) in &data.typed {
    let schema = modules
      .remove(file.to_snake_case().as_str())
      .ok_or_else(|| format!("typed/{file}.json: missing or repeated schema module"))?;
    let mut types: HashMap<_, _> = schema
      .types
      .iter()
      .map(|ty| (ty.name.as_str(), ty))
      .collect();
    for entry in entries {
      let ty = types.remove(entry.name.as_str()).ok_or_else(|| {
        format!(
          "typed/{file}.json: unknown or duplicate element {}",
          entry.name
        )
      })?;
      if ty.class_name != entry.class_name {
        return Err(
          format!(
            "{}: expected {}, found {}",
            entry.name, ty.class_name, entry.class_name
          )
          .into(),
        );
      }
      if !ty.part.is_empty() && ty.part != entry.part_class_name {
        return Err(
          format!(
            "{}: declared part {} disagrees with typed binding {}",
            ty.name, ty.part, entry.part_class_name
          )
          .into(),
        );
      }
      let names = if entry.part_class_name.is_empty() {
        entry.shared_parts.as_slice()
      } else if entry.shared_parts.is_empty() {
        std::slice::from_ref(&entry.part_class_name)
      } else {
        return Err(format!("{}: conflicting single and shared part bindings", ty.name).into());
      };
      for name in names {
        let part = data
          .parts
          .get(name)
          .ok_or_else(|| format!("{}: missing part {name}", ty.name))?;
        let Some((base, element)) = ty.name.split_once('/') else {
          return Err(format!("{name}: invalid root {}", ty.name).into());
        };
        // Explicit roots must agree in all three files. Inferred roots
        // such as w:styles inherit the XML header from OpenXmlPartRootElement.
        if !ty.is_part_root()
          || part.root.is_empty() != ty.part.is_empty()
          || (!part.root.is_empty() && base != part.root)
          || element.rsplit(':').next() != Some(&part.root_element)
          || element.is_empty()
        {
          return Err(format!("{name}: inconsistent root {} ({})", ty.name, ty.class_name).into());
        }
        let rust_type = format!(
          "crate::schemas::{}::{}",
          schema.module_name,
          ty.class_name.to_upper_camel_case()
        );
        if roots.insert(name.as_str(), rust_type).is_some() {
          return Err(format!("duplicate root for {name}").into());
        }
      }
    }
  }
  let mut parts = Vec::with_capacity(data.parts.len());
  for part in data.parts.values() {
    let root = roots.remove(part.name.as_str());
    if root.is_none() && !part.root.is_empty() {
      return Err(format!("{}: no typed binding for {}", part.name, part.root).into());
    }
    parts.push(build_part(part, data, root)?);
  }
  parts.sort_by(|a, b| a.module_name.cmp(&b.module_name));
  Ok(parts)
}

fn build_part(part: &OpenXmlPart, data: &Data, root: Option<String>) -> Result<PartModuleDecl> {
  let is_package = part.base == "OpenXmlPackage";
  if is_package != part.relationship_type.is_empty() {
    return Err(format!("{}: inconsistent package and relationship type", part.name).into());
  }
  let mut main = None;
  let mut fields = Vec::with_capacity(part.children.len());
  let mut names = HashSet::new();
  for child in &part.children {
    // Data-part relationships use the shared media API, not part handles.
    if child.is_data_part_reference {
      if !matches!(
        child.name.as_str(),
        "AudioReferenceRelationship" | "MediaReferenceRelationship" | "VideoReferenceRelationship"
      ) {
        return Err(format!("{}: unknown data reference {}", part.name, child.name).into());
      }
      continue;
    }
    let target = data
      .parts
      .get(&child.name)
      .filter(|p| !p.relationship_type.is_empty())
      .ok_or_else(|| format!("{}: missing child part {}", part.name, child.name))?;
    let rust_name = child.api_name.to_snake_case();
    if rust_name.is_empty() || !names.insert(rust_name.clone()) {
      return Err(format!("{}: empty or duplicate child field {rust_name}", part.name).into());
    }
    if is_package && child.min_occurs_is_non_zero && main.replace(rust_name.clone()).is_some() {
      return Err(format!("{}: ambiguous package main part", part.name).into());
    }
    fields.push(PartFieldDecl {
      rust_name,
      rust_type: format!("crate::parts::{}::{}", target.module_name, target.name),
      cardinality: child.into(),
    })
  }
  if is_package && main.is_none() {
    return Err(format!("{}: missing package main part", part.name).into());
  }
  Ok(PartModuleDecl {
    module_name: part.module_name.clone(),
    struct_name: part.name.clone(),
    content_type: part.content_type.clone(),
    relationship_type: part.relationship_type.clone(),
    path_prefix: part.paths.general.clone(),
    target_name: part.target.clone(),
    extension: part.extension.clone(),
    is_package,
    main_part_accessor_name: main,
    root_element_type: root,
    fields,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn typed_entries_are_scoped_to_their_schema_module() {
    use crate::metadata::open_xml::{OpenXmlSchema, OpenXmlSchemaType, TypedSchema};
    let mut data = Data::default();
    for (file, class) in [("a-first", "First"), ("z-last", "Last")] {
      data.schemas.insert(
        file.to_owned(),
        OpenXmlSchema {
          module_name: file.to_snake_case(),
          types: vec![OpenXmlSchemaType {
            name: "a:CT_Color/".into(),
            class_name: class.into(),
            ..Default::default()
          }],
          ..Default::default()
        },
      );
    }
    let entry = TypedSchema {
      name: "a:CT_Color/".into(),
      class_name: "First".into(),
      ..Default::default()
    };
    data.typed.insert("a_first".into(), vec![entry.clone()]);
    assert!(build_parts(&data).is_ok());
    data.typed.insert("z_last".into(), vec![entry]);
    assert!(build_parts(&data).is_err());
    data.typed.get_mut("z_last").unwrap()[0].class_name = "Last".into();
    assert!(build_parts(&data).is_ok());
  }

  #[test]
  fn explicit_root_requires_matching_part_schema_and_typed_record() {
    let mut data = Data::read(&crate::workspace().join("data")).unwrap();
    let module = "schemas_openxmlformats_org_spreadsheetml_2006_main";
    let index = data.schemas[module]
      .types
      .iter()
      .position(|t| t.part == "WorksheetPart")
      .unwrap();
    for part in ["WorkbookPart", ""] {
      data.schemas.get_mut(module).unwrap().types[index].part = part.into();
      let err = build_parts(&data).unwrap_err().to_string();
      assert!(err.contains("WorksheetPart"), "{err}");
    }
    data.schemas.get_mut(module).unwrap().types[index].part = "WorksheetPart".into();
    data.parts.get_mut("WorksheetPart").unwrap().root.clear();
    assert!(build_parts(&data).is_err());
  }

  #[test]
  fn roots_and_child_constraints_follow_the_checked_in_graph() {
    let data = Data::read(&crate::workspace().join("data")).unwrap();
    let parts = build_parts(&data).unwrap();
    let get = |name: &str| parts.iter().find(|p| p.struct_name == name).unwrap();
    let main = get("MainDocumentPart");
    assert_eq!(main.path_prefix, "word");
    assert!(
      main
        .root_element_type
        .as_deref()
        .unwrap()
        .ends_with("::Document")
    );
    assert!(
      main
        .fields
        .iter()
        .any(|f| f.rust_name == "theme_part" && f.cardinality == PartChildCardinality::Optional)
    );
    assert!(get("PresentationPart").content_type.is_empty());
    assert_eq!(
      get("StyleDefinitionsPart").root_element_type,
      get("StylesWithEffectsPart").root_element_type
    );
    assert!(
      get("CoreFilePropertiesPart")
        .root_element_type
        .as_deref()
        .unwrap()
        .ends_with("::CoreProperties")
    );
    assert!(get("VisioSolutionPart").root_element_type.is_none());
    assert!(get("VisioSolutionsPart").root_element_type.is_some());
  }

  #[test]
  fn missing_targets_and_ambiguous_main_parts_are_errors() {
    let mut data = Data::default();
    let mut package = OpenXmlPart {
      name: "Package".into(),
      base: "OpenXmlPackage".into(),
      children: vec![OpenXmlPartChild {
        name: "Main".into(),
        api_name: "Main".into(),
        min_occurs_is_non_zero: true,
        max_occurs_great_than_one: true,
        ..Default::default()
      }],
      ..Default::default()
    };
    assert!(build_part(&package, &data, None).is_err());
    data.parts.insert(
      "Main".into(),
      OpenXmlPart {
        name: "Main".into(),
        relationship_type: "urn:main".into(),
        ..Default::default()
      },
    );
    let part = build_part(&package, &data, None).unwrap();
    assert_eq!(
      part.fields[0].cardinality,
      PartChildCardinality::RequiredRepeated
    );
    package.children.push(OpenXmlPartChild {
      api_name: "Other".into(),
      ..package.children[0].clone()
    });
    assert!(build_part(&package, &data, None).is_err());
  }
}
