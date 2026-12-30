//! In-memory schema analysis. Only the source model in open_xml is serialized.
pub use crate::metadata::open_xml::OpenXmlNamespace as Namespace;

#[derive(Clone, Debug, Default)]
pub struct Schema {
  pub target_namespace: String,
  pub prefix: String,
  pub typed_namespace: String,
  pub module_name: String,
  pub types: Vec<SchemaType>,
  pub enums: Vec<SchemaEnum>,
  pub bindings: Vec<(String, crate::metadata::open_xml::ElementBinding)>,
  pub alternate_content_choices: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SchemaType {
  pub name: String,
  pub class_name: String,
  pub summary: String,
  pub version: Option<String>,
  pub base_class: String,
  pub kind: SchemaTypeKind,
  pub composite_kind: SchemaTypeCompositeKind,
  pub has_xml_header: bool,
  pub is_abstract: bool,
  pub have_xmlns_fields: bool,
  pub have_mc_ignorable: bool,
  pub have_mc_preserve_attributes: bool,
  pub have_mc_preserve_elements: bool,
  pub have_mc_process_content: bool,
  pub have_mc_must_understand: bool,
  pub extra_xmlns: Vec<String>,
  pub boxed_children: Vec<String>,
  pub text_value_type: String,
  pub api_kind: SchemaTypeApiKind,
  pub attributes: Vec<SchemaTypeAttribute>,
  pub children: Vec<SchemaTypeChild>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SchemaTypeKind {
  #[default]
  Struct,
  LeafText,
  Leaf,
  Composite,
  Derived,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SchemaTypeCompositeKind {
  #[default]
  None,
  OneSequence,
  OneChoice,
  OneAll,
  SdkSequence,
  XsdRepeatableChoice,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SchemaTypeApiKind {
  #[default]
  Struct,
  LeafTextWrapper,
}

#[derive(Clone, Debug, Default)]
pub struct SchemaTypeAttribute {
  pub q_name: String,
  pub property_name: String,
  pub r#type: String,
  pub property_comments: String,
  pub version: String,
  pub required: bool,
  pub validators: Vec<SchemaTypeAttributeValidator>,
  pub read_aliases: Vec<String>,
  pub empty_as_none: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SchemaTypeAttributeValidator {
  pub name: String,
  pub is_list: bool,
  pub r#type: String,
  pub union_id: u64,
  pub is_initial_version: bool,
  pub arguments: Vec<SchemaTypeAttributeValidatorArgument>,
}

#[derive(Clone, Debug, Default)]
pub struct SchemaTypeAttributeValidatorArgument {
  pub name: String,
  pub value: String,
}

#[derive(Clone, Debug, Default)]
pub struct SchemaTypeChild {
  pub particle_id: String,
  pub name: String,
  pub property_name: String,
  pub property_comments: String,
  pub kind: SchemaTypeChildKind,
  pub optional: bool,
  pub repeated: bool,
  pub initial_version: String,
  pub children: Vec<SchemaTypeChild>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SchemaTypeChildKind {
  #[default]
  Child,
  TextChild,
  Choice,
  Sequence,
  Any,
}

#[derive(Clone, Debug, Default)]
pub struct SchemaEnum {
  pub name: String,
  pub r#type: String,
  pub facets: Vec<SchemaEnumFacet>,
  pub version: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SchemaEnumFacet {
  pub name: String,
  pub value: String,
  pub version: String,
  pub aliases: Vec<String>,
}
