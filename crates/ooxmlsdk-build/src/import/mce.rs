use std::fs;
use std::path::Path;

use crate::Result;
use crate::import::xsd::{ParsedAttribute, ParsedXsd, parse_xsd};
use crate::metadata::open_xml::{
  OpenXmlSchema, OpenXmlSchemaType, OpenXmlSchemaTypeAttribute,
  OpenXmlSchemaTypeAttributeValidator, OpenXmlSchemaTypeChild, OpenXmlSchemaTypeParticle,
};

const MC_TARGET_NAMESPACE: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";
const MC_PREFIX: &str = "mc";

pub fn gen_mc_schema_from_xsd(schemas_dir: &Path) -> Result<OpenXmlSchema> {
  let source = fs::read_to_string(schemas_dir.join("mc.xsd"))?;
  let xsd = parse_xsd(&source).map_err(
    |err| -> Box<dyn std::error::Error + Send + Sync + 'static> { format!("mc.xsd: {err}").into() },
  )?;
  gen_mc_schema(&xsd)
}

pub(crate) fn gen_mc_schema(xsd: &ParsedXsd) -> Result<OpenXmlSchema> {
  let alternate_content = xsd
    .root_elements
    .get("AlternateContent")
    .or_else(|| {
      xsd.root_elements.iter().find_map(|(name, complex_type)| {
        matches_local_name(name, "AlternateContent").then_some(complex_type)
      })
    })
    .ok_or("missing AlternateContent")?;
  let choice = alternate_content
    .children
    .iter()
    .find(|child| matches_local_name(&child.q_name, "Choice"))
    .ok_or("missing Choice")?;
  let fallback = alternate_content
    .children
    .iter()
    .find(|child| matches_local_name(&child.q_name, "Fallback"))
    .ok_or("missing Fallback")?;

  let choice_type = choice
    .complex_type
    .as_ref()
    .ok_or("missing Choice complexType")?;
  let fallback_type = fallback
    .complex_type
    .as_ref()
    .ok_or("missing Fallback complexType")?;

  Ok(OpenXmlSchema {
    extra: Default::default(),
    target_namespace: MC_TARGET_NAMESPACE.to_string(),
    types: vec![
      gen_alternate_content_type(&alternate_content.attributes),
      gen_choice_type(&choice_type.attributes),
      gen_fallback_type(&fallback_type.attributes),
    ],
    typed_namespace: String::new(),
    alternate_content_choices: Vec::new(),
    enums: vec![],
    module_name: "schemas_openxmlformats_org_markup_compatibility_2006".to_string(),
  })
}

fn gen_alternate_content_type(attributes: &[ParsedAttribute]) -> OpenXmlSchemaType {
  OpenXmlSchemaType {
    name: format!("{MC_PREFIX}:CT_AlternateContent/{MC_PREFIX}:AlternateContent"),
    class_name: "AlternateContent".to_string(),
    summary: "Defines the AlternateContent Class.".to_string(),
    version: Some("Office2007".to_string()),
    part: String::new(),
    composite_type: String::new(),
    base_class: "OpenXmlCompositeElement".to_string(),
    is_leaf_text: false,
    is_leaf_element: false,
    is_derived: false,
    is_abstract: false,
    has_xmlns_fields: true,
    additional_elements: vec![],
    validators: vec![],
    attributes: schema_attributes(attributes),
    children: vec![
      OpenXmlSchemaTypeChild {
        extra: Default::default(),
        name: format!("{MC_PREFIX}:CT_Choice/{MC_PREFIX}:Choice"),
        property_name: String::new(),
        property_comments: None,
      },
      OpenXmlSchemaTypeChild {
        extra: Default::default(),
        name: format!("{MC_PREFIX}:CT_Fallback/{MC_PREFIX}:Fallback"),
        property_name: String::new(),
        property_comments: None,
      },
    ],
    particle: OpenXmlSchemaTypeParticle::default(),
    text_value_type: String::new(),
    ..Default::default()
  }
}

fn gen_choice_type(attributes: &[ParsedAttribute]) -> OpenXmlSchemaType {
  OpenXmlSchemaType {
    name: format!("{MC_PREFIX}:CT_Choice/{MC_PREFIX}:Choice"),
    class_name: "Choice".to_string(),
    summary: "Defines the Choice Class.".to_string(),
    version: Some("Office2007".to_string()),
    part: String::new(),
    composite_type: String::new(),
    base_class: "OpenXmlCompositeElement".to_string(),
    is_leaf_text: false,
    is_leaf_element: false,
    is_derived: false,
    is_abstract: false,
    has_xmlns_fields: true,
    additional_elements: vec![],
    validators: vec![],
    attributes: schema_attributes(attributes),
    children: vec![],
    particle: any_particle(),
    text_value_type: String::new(),
    ..Default::default()
  }
}

fn gen_fallback_type(attributes: &[ParsedAttribute]) -> OpenXmlSchemaType {
  OpenXmlSchemaType {
    name: format!("{MC_PREFIX}:CT_Fallback/{MC_PREFIX}:Fallback"),
    class_name: "Fallback".to_string(),
    summary: "Defines the Fallback Class.".to_string(),
    version: Some("Office2007".to_string()),
    part: String::new(),
    composite_type: String::new(),
    base_class: "OpenXmlCompositeElement".to_string(),
    is_leaf_text: false,
    is_leaf_element: false,
    is_derived: false,
    is_abstract: false,
    has_xmlns_fields: true,
    additional_elements: vec![],
    validators: vec![],
    attributes: schema_attributes(attributes),
    children: vec![],
    particle: any_particle(),
    text_value_type: String::new(),
    ..Default::default()
  }
}

fn schema_attributes(attributes: &[ParsedAttribute]) -> Vec<OpenXmlSchemaTypeAttribute> {
  attributes
    .iter()
    .map(|attribute| OpenXmlSchemaTypeAttribute {
      q_name: attribute.q_name.clone(),
      property_name: attribute.field.clone(),
      r#type: attribute.r#type.clone(),
      property_comments: attribute.field.clone(),
      validators: attribute
        .required
        .then(|| OpenXmlSchemaTypeAttributeValidator {
          name: "RequiredValidator".to_string(),
          ..Default::default()
        })
        .into_iter()
        .collect(),
      ..Default::default()
    })
    .collect()
}

fn any_particle() -> OpenXmlSchemaTypeParticle {
  OpenXmlSchemaTypeParticle {
    extra: Default::default(),
    kind: "Sequence".to_string(),
    name: String::new(),
    occurs: vec![],
    items: vec![OpenXmlSchemaTypeParticle {
      extra: Default::default(),
      kind: "Any".to_string(),
      name: String::new(),
      // Choice and Fallback contain zero or more elements (schemas/mce/mc.xsd).
      occurs: vec![Default::default()],
      items: vec![],
      initial_version: "Office2007".to_string(),
      require_filter: false,
      namespace: String::new(),
      alternative_tests: Vec::new(),
    }],
    initial_version: String::new(),
    require_filter: false,
    namespace: String::new(),
    alternative_tests: Vec::new(),
  }
}

fn matches_local_name(value: &str, expected: &str) -> bool {
  value
    .rsplit_once(':')
    .map(|(_, local)| local)
    .unwrap_or(value)
    == expected
}

#[cfg(test)]
mod tests {
  use super::{gen_mc_schema, parse_xsd};

  #[test]
  fn preserves_mce_xsd_attributes_and_required_choice_requires() {
    let xsd = parse_xsd(include_str!("../../../../schemas/mce/mc.xsd")).expect("parse mc.xsd");
    let schema = gen_mc_schema(&xsd).unwrap();

    let alternate_content = schema
      .types
      .iter()
      .find(|ty| ty.class_name == "AlternateContent")
      .expect("AlternateContent");
    assert!(
      alternate_content
        .attributes
        .iter()
        .any(|attribute| attribute.q_name == "mc:Ignorable")
    );

    let choice = schema
      .types
      .iter()
      .find(|ty| ty.class_name == "Choice")
      .expect("Choice");
    let requires = choice
      .attributes
      .iter()
      .find(|attribute| attribute.q_name == "Requires")
      .expect("Choice.Requires");
    assert!(
      requires
        .validators
        .iter()
        .any(|validator| validator.name == "RequiredValidator")
    );
    assert!(
      choice
        .attributes
        .iter()
        .any(|attribute| attribute.q_name == "mc:Ignorable")
    );

    let fallback = schema
      .types
      .iter()
      .find(|ty| ty.class_name == "Fallback")
      .expect("Fallback");
    assert!(
      fallback
        .attributes
        .iter()
        .any(|attribute| attribute.q_name == "mc:ProcessContent")
    );
    for ty in [choice, fallback] {
      let wildcard = &ty.particle.items[0];
      assert_eq!(wildcard.kind, "Any");
      assert_eq!(wildcard.occurs.len(), 1);
      assert_eq!(wildcard.occurs[0].min, None);
      assert_eq!(wildcard.occurs[0].max, None);
    }
  }
}
