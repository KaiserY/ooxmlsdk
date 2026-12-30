//! On-disk Open XML metadata. Keep the field order and omission rules of the
//! upstream .NET writer so sync only changes files with real schema differences.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlPart {
  #[serde(skip_serializing_if = "String::is_empty")]
  pub root: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub base: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub content_type: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub relationship_type: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub target: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub extension: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub root_element: String,
  pub paths: OpenXmlPartPaths,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub version: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub children: Vec<OpenXmlPartChild>,
  #[serde(skip)]
  pub module_name: String,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlPartPaths {
  #[serde(skip_serializing_if = "String::is_empty")]
  pub general: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub word: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub excel: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub power_point: String,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlPartChild {
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub min_occurs_is_non_zero: bool,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub max_occurs_great_than_one: bool,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub is_data_part_reference: bool,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub api_name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub name: String,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub has_fixed_content: bool,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub is_special_embedded_part: bool,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlSchema {
  #[serde(skip_serializing_if = "String::is_empty")]
  pub target_namespace: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub typed_namespace: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub alternate_content_choices: Vec<String>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub types: Vec<OpenXmlSchemaType>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub enums: Vec<OpenXmlSchemaEnum>,
  #[serde(skip)]
  pub module_name: String,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlSchemaType {
  #[serde(skip_serializing_if = "String::is_empty")]
  pub name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub class_name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub summary: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub part: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub composite_type: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub base_class: String,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub is_derived: bool,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub is_abstract: bool,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub is_leaf_element: bool,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub is_leaf_text: bool,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub version: Option<String>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub attributes: Vec<OpenXmlSchemaTypeAttribute>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub validators: Vec<OpenXmlSchemaTypeAttributeValidator>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub additional_elements: Vec<String>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub children: Vec<OpenXmlSchemaTypeChild>,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub particle: OpenXmlSchemaTypeParticle,
  #[serde(skip_serializing_if = "String::is_empty")]
  /// Simple content of an XSD element independent of its attributes.
  pub text_value_type: String,
  /// Retain the simple value mapping on an annotated text element.
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub value_alias: bool,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub has_xmlns_fields: bool,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub extra_xmlns: Vec<String>,
  /// Sparse optional children stored out of line, identified by wire QName.
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub boxed_children: Vec<String>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub repeatable_group: Option<RepeatableGroup>,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub mce: MarkupCompatibility,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub binding: Option<ElementBinding>,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

impl OpenXmlSchemaType {
  pub fn is_part_root(&self) -> bool {
    !self.part.is_empty() || self.base_class == "OpenXmlPartRootElement"
  }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlSchemaTypeAttribute {
  #[serde(skip_serializing_if = "String::is_empty")]
  pub q_name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub property_name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub r#type: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub version: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub property_comments: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub validators: Vec<OpenXmlSchemaTypeAttributeValidator>,
  #[serde(skip_serializing_if = "Option::is_none")]
  /// A read-time requirement independent of versioned schema validators.
  pub required: Option<bool>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub read_aliases: Vec<String>,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub empty_as_none: bool,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlSchemaTypeAttributeValidator {
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub arguments: Vec<OpenXmlSchemaTypeAttributeValidatorArgument>,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub name: String,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub is_list: bool,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub r#type: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub version: String,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub union_id: Option<u64>,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub is_initial_version: bool,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlSchemaTypeAttributeValidatorArgument {
  #[serde(skip_serializing_if = "String::is_empty")]
  pub r#type: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub value: String,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlSchemaTypeChild {
  #[serde(skip_serializing_if = "String::is_empty")]
  pub name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub property_name: String,
  #[serde(skip_serializing_if = "Option::is_none")]
  /// Missing inherits the type summary. An explicit empty string suppresses it.
  pub property_comments: Option<String>,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlSchemaTypeParticle {
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub require_filter: bool,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub kind: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub namespace: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub occurs: Vec<OpenXmlSchemaTypeParticleOccur>,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub initial_version: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub items: Vec<OpenXmlSchemaTypeParticle>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  /// Discriminants from XSD alternatives that do not introduce another wire element.
  pub alternative_tests: Vec<String>,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlSchemaTypeParticleOccur {
  #[serde(skip_serializing_if = "Option::is_none")]
  pub min: Option<u64>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub max: Option<u64>,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub include_version: bool,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub version: String,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlSchemaEnum {
  #[serde(skip_serializing_if = "String::is_empty")]
  pub r#type: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub summary: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub facets: Vec<OpenXmlSchemaEnumFacet>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub version: Option<String>,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlSchemaEnumFacet {
  #[serde(skip_serializing_if = "String::is_empty")]
  pub comments: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub version: String,
  pub value: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub name: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub aliases: Vec<String>,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct OpenXmlNamespace {
  pub prefix: String,
  pub uri: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub version: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub read_aliases: Vec<String>,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub default_namespace: bool,
  #[serde(skip_serializing_if = "crate::utils::is_default")]
  pub supplemental: bool,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub wire_prefix: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub schema_prefix: String,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct TypedNamespace {
  #[serde(skip_serializing_if = "String::is_empty")]
  pub prefix: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub namespace: String,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct TypedSchema {
  #[serde(skip_serializing_if = "String::is_empty")]
  pub name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub class_name: String,
  #[serde(skip_serializing_if = "String::is_empty")]
  pub part_class_name: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub shared_parts: Vec<String>,
  #[serde(flatten)]
  pub extra: BTreeMap<String, serde_json::Value>,
}

/// A contiguous sequence of children that the XSD permits in any repeated order.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct RepeatableGroup {
  pub first: String,
  pub last: String,
  pub property_name: String,
  pub property_comments: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
pub struct MarkupCompatibility {
  #[serde(skip_serializing_if = "Option::is_none")]
  pub ignorable: Option<bool>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub preserve_attributes: Option<bool>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub preserve_elements: Option<bool>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub process_content: Option<bool>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub must_understand: Option<bool>,
}

/// Wire bindings which are not expressed by an ordinary schema particle.
/// Selectors are XML names relative to the containing element.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub enum ElementBinding {
  AlternateContent(Vec<AlternateContent>),
  NewChoice(Vec<ChoiceChild>),
  Choice(ChoiceBinding),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct AlternateContent {
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub before: String,
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub after: String,
  pub children: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct ChoiceBinding {
  pub contains: String,
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub add_children: Vec<ChoiceChild>,
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub any: Vec<String>,
  #[serde(default, skip_serializing_if = "crate::utils::is_default")]
  pub repeated: bool,
  #[serde(default, skip_serializing_if = "crate::utils::is_default")]
  pub mixed: bool,
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub positioned_child: String,
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub move_child: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct ChoiceChild {
  pub name: String,
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub q_name: String,
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub property_name: String,
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub property_comments: String,
}
