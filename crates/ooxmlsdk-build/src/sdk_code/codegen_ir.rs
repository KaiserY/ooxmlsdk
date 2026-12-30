use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use heck::ToUpperCamelCase;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SchemaModuleDecl {
  pub module_name: String,
  pub target_namespace: String,
  pub prefix: String,
  pub default_namespace: bool,
  pub typed_namespace: String,
  pub enums: Vec<EnumDecl>,
  pub types: Vec<TypeDecl>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct EnumDecl {
  pub rust_name: String,
  pub docs: String,
  pub version: Option<String>,
  pub value_type: EnumValueType,
  pub variants: Vec<EnumVariantDecl>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EnumValueType {
  #[default]
  StringLike,
  NumericLike,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct EnumVariantDecl {
  pub rust_name: String,
  pub xml_value: String,
  pub aliases: Vec<String>,
  pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TypeDecl {
  pub rust_name: String,
  pub xml_qname: Option<String>,
  pub docs: String,
  pub version: Option<String>,
  pub is_abstract: bool,
  pub kind: TypeKind,
  pub element_kind: Option<ElementKind>,
  pub content_model: Option<ContentModelDecl>,
  pub base_rust_name: Option<String>,
  pub base_module_path: Option<String>,
  pub xml_content: Option<TypeRefDecl>,
  pub estimated_size: usize,
  pub support: SystemSupportDecl,
  pub members: Vec<MemberDecl>,
}

impl TypeDecl {
  pub fn fields(&self) -> impl Iterator<Item = &FieldDecl> {
    self.members.iter().filter_map(|member| match member {
      MemberDecl::Field(field) => Some(field),
      MemberDecl::Variant(_) => None,
    })
  }

  pub fn attributes(&self) -> impl Iterator<Item = &FieldDecl> {
    self
      .fields()
      .filter(|field| matches!(field.wire, FieldWireDecl::Attribute { .. }))
  }

  pub fn is_text_wrapper(&self) -> bool {
    self.kind == TypeKind::ElementStruct
      && self.element_kind == Some(ElementKind::Derived)
      && self.members.is_empty()
      && self.content_model.is_none()
      && self.xml_content.is_some()
  }

  pub fn wraps_text_base(&self, base: &Self) -> bool {
    self.is_text_wrapper()
      && base.kind == TypeKind::ElementStruct
      && base.element_kind == Some(ElementKind::LeafText)
      && self.support == base.support
  }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TypeKind {
  #[default]
  ElementStruct,
  ChoiceEnum,
  HelperStruct,
  LeafTextAlias,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ElementKind {
  #[default]
  LeafText,
  Leaf,
  Composite,
  Derived,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContentModelDecl {
  #[default]
  None,
  OneAllDirectChildren,
  DirectChildrenOnly,
  ChoiceOnly,
  OneChoiceSingle,
  MixedChoiceChildren,
  SequenceAnyOnly,
  SequenceSingleChoice,
  SequenceDirectChildren,
  OneSequenceFlatten,
  OneSequenceStructured,
  GenericChildrenFallback,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SystemSupportDecl {
  pub element_version_override: Option<String>,
  pub have_xmlns_fields: bool,
  pub has_xml_header: bool,
  pub have_mc_ignorable: bool,
  pub have_mc_preserve_attributes: bool,
  pub have_mc_preserve_elements: bool,
  pub have_mc_process_content: bool,
  pub have_mc_must_understand: bool,
  pub extra_xmlns: Vec<String>,
  pub boxed_children: BTreeSet<String>,
  pub alternate_content_children: BTreeMap<String, Vec<String>>,
  pub child_position: Option<ChildPositionDecl>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ChildPositionDecl {
  pub child: String,
  pub choice: String,
}

impl SystemSupportDecl {
  pub fn has_mce_attributes(&self) -> bool {
    self.have_mc_ignorable
      || self.have_mc_preserve_attributes
      || self.have_mc_preserve_elements
      || self.have_mc_process_content
      || self.have_mc_must_understand
  }

  pub fn has_extra_support_fields(&self) -> bool {
    self.have_xmlns_fields || self.has_mce_attributes() || !self.extra_xmlns.is_empty()
  }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MemberDecl {
  Field(FieldDecl),
  Variant(VariantDecl),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FieldDecl {
  pub rust_name: String,
  pub docs: String,
  pub version: String,
  pub wire: FieldWireDecl,
  pub cardinality: Cardinality,
  pub type_ref: TypeRefDecl,
  pub validators: Vec<ValidatorDecl>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum FieldWireDecl {
  Attribute {
    qname: String,
    list: bool,
    read_aliases: Vec<String>,
    empty_as_none: bool,
  },
  Child {
    qname: String,
  },
  TextChild {
    qname: String,
  },
  #[default]
  Choice,
  Any,
  Text,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct VariantDecl {
  pub rust_name: String,
  pub docs: String,
  pub version: String,
  pub wire: VariantWireDecl,
  pub payload: TypeRefDecl,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum VariantWireDecl {
  Child {
    qnames: Vec<String>,
  },
  Sequence {
    qnames: Vec<String>,
  },
  TextChild {
    qnames: Vec<String>,
  },
  Any {
    qnames: Vec<String>,
  },
  #[default]
  Text,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Cardinality {
  #[default]
  One,
  Optional,
  Many,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TypeRefDecl {
  pub rust_type: String,
  pub module_path: Option<String>,
}

const POINTER_SIZE: usize = 8;
const BOXED_SLICE_SIZE: usize = 16;
const VEC_SIZE: usize = 24;
const STRING_SIZE: usize = 24;
const OPTION_DISCRIMINANT_SIZE: usize = 8;
const ESTIMATED_TYPE_SIZE_CAP: usize = 512;

pub fn annotate_estimated_type_sizes(module: &mut SchemaModuleDecl) {
  let type_indexes: HashMap<String, usize> = module
    .types
    .iter()
    .enumerate()
    .map(|(index, ty)| (ty.rust_name.to_upper_camel_case(), index))
    .collect();
  let mut memo = HashMap::<String, usize>::new();

  for index in 0..module.types.len() {
    let mut visiting = HashSet::new();
    let size = estimate_type_decl_size(module, &type_indexes, index, &mut memo, &mut visiting);
    module.types[index].estimated_size = size;
  }
}

fn estimate_type_decl_size(
  module: &SchemaModuleDecl,
  type_indexes: &HashMap<String, usize>,
  index: usize,
  memo: &mut HashMap<String, usize>,
  visiting: &mut HashSet<String>,
) -> usize {
  let ty = &module.types[index];
  let key = ty.rust_name.to_upper_camel_case();
  if let Some(size) = memo.get(&key) {
    return *size;
  }
  if !visiting.insert(key.clone()) {
    return POINTER_SIZE;
  }

  // A generated tuple wrapper stores only its base, including the base's
  // text and namespace fields. Counting them twice can force an extra Box.
  let wraps_base = ty.base_module_path.is_none()
    && ty
      .base_rust_name
      .as_ref()
      .and_then(|name| type_indexes.get(name))
      .is_some_and(|&base| ty.wraps_text_base(&module.types[base]));
  let mut size = if wraps_base {
    0
  } else {
    estimate_support_size(&ty.support)
  };
  if let Some(base_rust_name) = &ty.base_rust_name
    && ty.base_module_path.is_none()
  {
    size = size.saturating_add(estimate_schema_type_ref_size_by_name(
      module,
      type_indexes,
      base_rust_name,
      memo,
      visiting,
    ));
  }
  if !wraps_base && let Some(xml_content) = &ty.xml_content {
    size = size.saturating_add(estimate_type_ref_size(
      module,
      type_indexes,
      xml_content,
      memo,
      visiting,
    ));
  }

  match ty.kind {
    TypeKind::ChoiceEnum => {
      let max_variant_size = ty
        .members
        .iter()
        .filter_map(|member| match member {
          MemberDecl::Variant(variant) => Some(estimate_type_ref_size(
            module,
            type_indexes,
            &variant.payload,
            memo,
            visiting,
          )),
          MemberDecl::Field(_) => None,
        })
        .max()
        .unwrap_or(0);
      size = size.saturating_add(max_variant_size + OPTION_DISCRIMINANT_SIZE);
    }
    TypeKind::ElementStruct | TypeKind::HelperStruct | TypeKind::LeafTextAlias => {
      for member in &ty.members {
        let MemberDecl::Field(field) = member else {
          continue;
        };
        if ty.support.boxed_children.contains(&field.rust_name) {
          size = size.saturating_add(POINTER_SIZE);
          continue;
        }
        size = size.saturating_add(estimate_field_size(
          module,
          type_indexes,
          field,
          memo,
          visiting,
        ));
      }
    }
  }

  visiting.remove(&key);
  size = size.min(ESTIMATED_TYPE_SIZE_CAP);
  memo.insert(key, size);
  size
}

fn estimate_support_size(support: &SystemSupportDecl) -> usize {
  let mut size = if support.child_position.is_some() {
    2 * POINTER_SIZE
  } else {
    0
  };
  size += VEC_SIZE
    * [
      support.have_xmlns_fields,
      support.have_mc_ignorable,
      support.have_mc_must_understand,
    ]
    .into_iter()
    .filter(|enabled| *enabled)
    .count();
  size += BOXED_SLICE_SIZE
    * [
      support.have_mc_preserve_attributes,
      support.have_mc_preserve_elements,
      support.have_mc_process_content,
    ]
    .into_iter()
    .filter(|enabled| *enabled)
    .count();
  size
}

fn estimate_field_size(
  module: &SchemaModuleDecl,
  type_indexes: &HashMap<String, usize>,
  field: &FieldDecl,
  memo: &mut HashMap<String, usize>,
  visiting: &mut HashSet<String>,
) -> usize {
  match field.cardinality {
    Cardinality::Many => VEC_SIZE,
    Cardinality::Optional => {
      estimate_type_ref_size(module, type_indexes, &field.type_ref, memo, visiting)
        .saturating_add(OPTION_DISCRIMINANT_SIZE)
    }
    Cardinality::One => {
      estimate_type_ref_size(module, type_indexes, &field.type_ref, memo, visiting)
    }
  }
}

fn estimate_type_ref_size(
  module: &SchemaModuleDecl,
  type_indexes: &HashMap<String, usize>,
  type_ref: &TypeRefDecl,
  memo: &mut HashMap<String, usize>,
  visiting: &mut HashSet<String>,
) -> usize {
  if type_ref.module_path.is_some() {
    return estimate_external_type_size(type_ref);
  }
  estimate_schema_type_ref_size_by_name(module, type_indexes, &type_ref.rust_type, memo, visiting)
}

fn estimate_schema_type_ref_size_by_name(
  module: &SchemaModuleDecl,
  type_indexes: &HashMap<String, usize>,
  rust_type: &str,
  memo: &mut HashMap<String, usize>,
  visiting: &mut HashSet<String>,
) -> usize {
  let rust_name = rust_type.to_upper_camel_case();
  if let Some(index) = type_indexes.get(&rust_name) {
    return estimate_type_decl_size(module, type_indexes, *index, memo, visiting);
  }
  estimate_named_rust_type_size(&rust_name)
}

fn estimate_external_type_size(type_ref: &TypeRefDecl) -> usize {
  match type_ref.module_path.as_deref() {
    Some("crate::simple_type") => estimate_named_rust_type_size(&type_ref.rust_type),
    Some(_) => POINTER_SIZE,
    None => estimate_named_rust_type_size(&type_ref.rust_type),
  }
}

fn estimate_named_rust_type_size(rust_type: &str) -> usize {
  match rust_type {
    "bool" | "BooleanValue" | "OnOffValue" => 1,
    "i8" | "u8" | "ByteValue" | "SByteValue" => 1,
    "i16" | "u16" | "Int16Value" | "UInt16Value" => 2,
    "i32" | "u32" | "Int32Value" | "UInt32Value" | "IntegerValue" | "EnumValue" => 4,
    "i64" | "u64" | "Int64Value" | "UInt64Value" | "DoubleValue" | "DateTimeValue" => 8,
    "f32" | "SingleValue" => 4,
    "f64" => 8,
    "String" | "StringValue" | "HexBinaryValue" | "Base64BinaryValue" => STRING_SIZE,
    _ if rust_type.starts_with("Vec<") => VEC_SIZE,
    _ if rust_type.starts_with("Option<") => POINTER_SIZE + OPTION_DISCRIMINANT_SIZE,
    _ if rust_type.starts_with("Box<") => POINTER_SIZE,
    _ => POINTER_SIZE,
  }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ValidatorDecl {
  pub version: String,
  pub source_id: u32,
  pub union_id: Option<u64>,
  pub kind: ValidatorKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StringFormatKind {
  #[default]
  Token,
  NcName,
  QName,
  Uri,
  Id,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NumberSignKind {
  #[default]
  NonNegative,
  Positive,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum ValidatorKind {
  Required,
  StringLength {
    min: Option<u32>,
    max: Option<u32>,
    exact: Option<u32>,
    type_name: Option<String>,
  },
  Pattern {
    regex: String,
  },
  StringFormat {
    kind: StringFormatKind,
  },
  NumberRange {
    min: Option<String>,
    max: Option<String>,
    min_inclusive: bool,
    max_inclusive: bool,
  },
  NumberType {
    type_name: String,
  },
  NumberSign {
    kind: NumberSignKind,
  },
  EnumRef {
    type_name: String,
    union_id: u64,
    is_list: bool,
  },
  StringSet {
    values: Vec<String>,
  },
  Unsupported {
    name: String,
  },
  #[default]
  Placeholder,
}
