//! Project OPC declarations onto the same schema model used for Office parts.
//! Package properties reference Dublin Core elements, whose external schemas
//! are not bundled. Their XML names and the package's date annotation suffice.
use crate::Result;
use crate::{
  import::xsd::{ParsedComplexType, ParsedXsd, parse_xsd},
  metadata::open_xml::{
    OpenXmlSchema as Schema, OpenXmlSchemaEnum, OpenXmlSchemaEnumFacet, OpenXmlSchemaType as Type,
    OpenXmlSchemaTypeAttribute as Attribute, OpenXmlSchemaTypeChild as Child,
    OpenXmlSchemaTypeParticle as Particle, OpenXmlSchemaTypeParticleOccur as Occur,
  },
};
use heck::{ToSnakeCase, ToUpperCamelCase};
use std::path::Path;

pub(super) fn read(dir: &Path) -> Result<Vec<Schema>> {
  let mut schemas = Vec::new();
  for (file, project) in [
    (
      "opc-relationships.xsd",
      parse_opc_relationships_xsd as fn(&str) -> Result<Schema>,
    ),
    ("opc-contentTypes.xsd", parse_opc_content_types_xsd),
    ("opc-coreProperties.xsd", parse_opc_core_properties_xsd),
  ] {
    let source = std::fs::read_to_string(dir.join(file))?;
    schemas.push(project(&source).map_err(|e| format!("{file}: {e}"))?);
  }
  Ok(schemas)
}

fn ty(name: &str, class: &str, summary: &str, base: &str) -> Type {
  Type {
    name: name.into(),
    class_name: class.into(),
    summary: summary.into(),
    base_class: base.into(),
    version: Some("Office2007".into()),
    is_leaf_element: base == "OpenXmlLeafElement",
    is_leaf_text: base == "OpenXmlLeafTextElement",
    ..Default::default()
  }
}

fn complex<'a>(xsd: &'a ParsedXsd, name: &str) -> Result<&'a ParsedComplexType> {
  xsd
    .complex_types
    .get(name)
    .ok_or_else(|| format!("missing {name}").into())
}

/// Simple content attributes live on the derivation, not the complex type.
fn attributes(body: &ParsedComplexType) -> Vec<Attribute> {
  let simple = body
    .derivation
    .as_ref()
    .filter(|d| d.body.text_value_type.is_some());
  body
    .attributes
    .iter()
    .chain(simple.into_iter().flat_map(|d| &d.body.attributes))
    .map(|a| Attribute {
      q_name: a.q_name.clone(),
      property_name: a.field.clone(),
      r#type: a.r#type.clone(),
      property_comments: a.field.clone(),
      required: a.required.then_some(true),
      ..Default::default()
    })
    .collect()
}

fn child(ty: &mut Type, name: &str, property: &str, comment: &str, min: u64, max: u64) {
  ty.children.push(Child {
    extra: Default::default(),
    name: name.into(),
    property_name: property.into(),
    property_comments: Some(comment.into()),
  });
  let mut item = Particle {
    name: name.into(),
    ..Default::default()
  };
  if min != 1 || max != 1 {
    item.occurs.push(Occur {
      min: (min != 0).then_some(min),
      max: (max != u64::MAX).then_some(max),
      ..Default::default()
    });
  }
  ty.particle.items.push(item);
}

fn parse_opc_relationships_xsd(source: &str) -> Result<Schema> {
  let xsd = parse_xsd(source)?;
  let mut root = ty(
    "CT_Relationships/Relationships",
    "Relationships",
    "Relationships.",
    "OpenXmlPartRootElement",
  );
  root.particle.kind = "Sequence".into();
  let decl = complex(&xsd, "CT_Relationships")?
    .children
    .first()
    .ok_or("missing Relationship")?;
  let mut rel = ty(
    "CT_Relationship/Relationship",
    "Relationship",
    "Relationship.",
    "OpenXmlLeafElement",
  );
  child(
    &mut root,
    &rel.name,
    "relationship",
    "Relationship",
    decl.min_occurs,
    decl.max_occurs,
  );
  rel.attributes = attributes(complex(&xsd, "CT_Relationship")?);
  for a in &mut rel.attributes {
    a.property_comments = a.property_name.replace('_', " ").to_uppercase();
    if a.r#type == "ST_TargetMode" {
      a.r#type = "EnumValue<opc_relationships.TargetMode>".into()
    }
  }
  let facets = xsd
    .simple_types
    .get("ST_TargetMode")
    .ok_or("missing ST_TargetMode")?
    .iter()
    .map(|v| OpenXmlSchemaEnumFacet {
      name: v.clone(),
      value: v.clone(),
      ..Default::default()
    })
    .collect();
  Ok(Schema {
    extra: Default::default(),
    target_namespace: xsd.target_namespace,
    module_name: "opc_relationships".into(),
    typed_namespace: "opc_relationships".into(),
    alternate_content_choices: Vec::new(),
    types: vec![root, rel],
    enums: vec![OpenXmlSchemaEnum {
      name: "TargetMode".into(),
      r#type: "ST_TargetMode".into(),
      facets,
      version: Some("Office2007".into()),
      ..Default::default()
    }],
  })
}

fn parse_opc_content_types_xsd(source: &str) -> Result<Schema> {
  let xsd = parse_xsd(source)?;
  let mut root = ty(
    "pct:CT_Types/pct:Types",
    "Types",
    "Content Types.",
    "OpenXmlPartRootElement",
  );
  let particle = complex(&xsd, "CT_Types")?
    .top_level_particle
    .ok_or("missing CT_Types choice")?;
  root.composite_type = "OneChoice".into();
  root.particle.kind = "Choice".into();
  root.particle.occurs.push(Occur {
    min: (particle.min_occurs != 0).then_some(particle.min_occurs),
    max: (particle.max_occurs != u64::MAX).then_some(particle.max_occurs),
    ..Default::default()
  });
  let mut types = Vec::new();
  for item in &complex(&xsd, "CT_Types")?.children {
    let local = item.q_name.rsplit(':').next().unwrap();
    let name = format!("pct:CT_{local}/pct:{local}");
    let mut leaf = ty(
      &name,
      local,
      &format!("{local} content type."),
      "OpenXmlLeafElement",
    );
    leaf.attributes = attributes(complex(&xsd, &format!("CT_{local}"))?);
    child(&mut root, &name, "", "", item.min_occurs, item.max_occurs);
    types.push(leaf);
  }
  types.insert(0, root);
  Ok(Schema {
    target_namespace: xsd.target_namespace,
    module_name: "opc_content_types".into(),
    types,
    ..Default::default()
  })
}

fn core_property_qname(name: &str) -> String {
  if name.contains(':') {
    name.to_owned()
  } else {
    format!("cp:{name}")
  }
}

fn parse_opc_core_properties_xsd(source: &str) -> Result<Schema> {
  let xsd = parse_xsd(source)?;
  let mut root = ty(
    "cp:CT_CoreProperties/cp:coreProperties",
    "CoreProperties",
    "Core File Properties.",
    "OpenXmlPartRootElement",
  );
  root.composite_type = "OneAll".into();
  root.particle.kind = "All".into();
  let mut types = Vec::new();
  for item in &complex(&xsd, "CT_CoreProperties")?.children {
    let qname = core_property_qname(&item.q_name);
    let (prefix, local) = qname.split_once(':').unwrap();
    let class = local.to_upper_camel_case();
    let name = format!("{prefix}:CT_{class}/{}", qname);
    child(
      &mut root,
      &name,
      &local.to_snake_case(),
      &qname,
      item.min_occurs,
      item.max_occurs,
    );
    if qname == "cp:keywords" {
      continue;
    }
    let mut leaf = ty(&name, &class, &qname, "OpenXmlLeafTextElement");
    leaf.text_value_type = "StringValue".into();
    if matches!(qname.as_str(), "dcterms:created" | "dcterms:modified") {
      leaf.value_alias = true;
      leaf.attributes.push(Attribute {
        q_name: "xsi:type".into(),
        property_name: "xsi_type".into(),
        r#type: "EnumValue<opc_core_properties.XsiTypeValue>".into(),
        property_comments: "type".into(),
        ..Default::default()
      });
    }
    types.push(leaf);
  }
  types.insert(0, root);
  let mut keywords = ty(
    "cp:CT_Keywords/cp:keywords",
    "Keywords",
    "Keywords.",
    "OpenXmlCompositeElement",
  );
  let body = complex(&xsd, "CT_Keywords")?;
  keywords.attributes = attributes(body);
  keywords.text_value_type = "StringValue".into();
  keywords.particle.kind = "Sequence".into();
  let mut keyword = ty(
    "cp:CT_Keyword/cp:value",
    "Keyword",
    "Keyword.",
    "OpenXmlLeafTextElement",
  );
  keyword.attributes = attributes(complex(&xsd, "CT_Keyword")?);
  keyword.text_value_type = "StringValue".into();
  for value in &body.children {
    child(
      &mut keywords,
      &keyword.name,
      "value",
      &core_property_qname(&value.q_name),
      value.min_occurs,
      value.max_occurs,
    )
  }
  types.extend([keywords, keyword]);
  let annotation = OpenXmlSchemaEnumFacet {
    name: "DctermsW3cdtf".into(),
    value: "dcterms:W3CDTF".into(),
    ..Default::default()
  };
  Ok(Schema {
    extra: Default::default(),
    target_namespace: xsd.target_namespace,
    module_name: "opc_core_properties".into(),
    typed_namespace: "opc_core_properties".into(),
    alternate_content_choices: Vec::new(),
    types,
    enums: vec![OpenXmlSchemaEnum {
      name: "XsiTypeValue".into(),
      r#type: "ST_XsiTypeValue".into(),
      facets: vec![annotation],
      version: Some("Office2007".into()),
      ..Default::default()
    }],
  })
}

#[cfg(test)]
mod tests {
  use std::path::PathBuf;

  use super::{parse_opc_core_properties_xsd, parse_opc_relationships_xsd};

  fn schema_source(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
      .parent()
      .and_then(|path| path.parent())
      .expect("workspace root")
      .join("schemas/OpenPackagingConventions-XMLSchema")
      .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
  }

  #[test]
  fn relationship_keeps_simple_content_attributes() {
    let schema = parse_opc_relationships_xsd(&schema_source("opc-relationships.xsd"))
      .expect("parse relationships");
    let relationship = schema
      .types
      .iter()
      .find(|schema_type| schema_type.class_name == "Relationship")
      .expect("Relationship");
    let attributes: Vec<_> = relationship
      .attributes
      .iter()
      .map(|attribute| {
        (
          attribute.q_name.as_str(),
          attribute.required.unwrap_or_default(),
        )
      })
      .collect();
    assert_eq!(
      attributes,
      vec![
        ("TargetMode", false),
        ("Target", true),
        ("Type", true),
        ("Id", true),
      ]
    );
  }

  #[test]
  fn keyword_keeps_simple_content_lang() {
    let schema = parse_opc_core_properties_xsd(&schema_source("opc-coreProperties.xsd"))
      .expect("parse core properties");
    let keyword = schema
      .types
      .iter()
      .find(|schema_type| schema_type.class_name == "Keyword")
      .expect("Keyword");
    assert!(
      keyword
        .attributes
        .iter()
        .any(|attribute| attribute.q_name == "xml:lang" && !attribute.required.unwrap_or_default())
    );

    let keywords = schema
      .types
      .iter()
      .find(|schema_type| schema_type.class_name == "Keywords")
      .expect("Keywords");
    assert!(
      keywords
        .attributes
        .iter()
        .any(|attribute| attribute.q_name == "xml:lang")
    );
  }
}
