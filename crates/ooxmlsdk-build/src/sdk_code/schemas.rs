use heck::{ToSnakeCase, ToUpperCamelCase};
use proc_macro2::{Group, Ident as TokenIdent, Span, TokenStream, TokenTree};
use quote::quote;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use syn::{Ident, Type, Variant, parse_str, parse2};

use crate::Result;
use crate::model::types::{
  Namespace, Schema, SchemaEnum, SchemaType, SchemaTypeAttribute, SchemaTypeChild,
  SchemaTypeChildKind,
};
use crate::sdk_code::codegen_ir::{
  Cardinality, ContentModelDecl, ElementKind, EnumDecl, FieldDecl, FieldWireDecl, MemberDecl,
  SchemaModuleDecl, SystemSupportDecl, TypeDecl, TypeKind, TypeRefDecl, ValidatorKind, VariantDecl,
  VariantWireDecl,
};
use crate::sdk_code::helpers::{
  AttrTypeKind, StructuredChoice, StructuredChoiceVariant, StructuredParticleKind,
  classify_attr_type,
};
use crate::sdk_code::versioning::common_choice_version;
use crate::utils::{escape_snake_case, escape_upper_camel_case};

#[derive(Debug)]
pub struct CodegenContext<'a> {
  enums: HashMap<&'a str, (&'a str, &'a SchemaEnum)>,
  elements: HashMap<&'a str, (&'a str, &'a SchemaType)>,
  classes: HashMap<(&'a str, &'a str), &'a SchemaType>,
  namespaces: HashMap<&'a str, &'a Namespace>,
  enum_module_by_typed_namespace_and_name: HashMap<(&'a str, &'a str), &'a str>,
}

fn schema_version_rank(version: &str) -> u8 {
  match version {
    "" | "Office2007" => 0,
    "Office2010" => 1,
    "Office2013" => 2,
    "Office2016" => 3,
    "Office2019" => 4,
    "Office2021" => 5,
    "Microsoft365" => 6,
    _ => 0,
  }
}

#[derive(Debug)]
pub struct ResolvedOneSequenceChild<'a> {
  pub name: &'a str,
  pub field_name: Cow<'a, str>,
  pub variant_name: Cow<'a, str>,
  pub property_comments: Cow<'a, str>,
  pub version: &'a str,
  pub kind: SchemaTypeChildKind,
  pub optional: bool,
  pub repeated: bool,
}

#[derive(Debug)]
pub struct ResolvedOneSequenceChoice<'a> {
  pub field_name: String,
  pub enum_name: String,
  pub property_comments: String,
  pub variants: Vec<ResolvedOneSequenceChild<'a>>,
}

#[derive(Debug)]
pub struct ResolvedOneSequenceSequenceField<'a> {
  pub child: ResolvedOneSequenceChild<'a>,
  pub optional: bool,
  pub repeated: bool,
  pub initial_version: &'a str,
}

#[derive(Debug)]
pub struct ResolvedOneSequenceSequenceVariant<'a> {
  pub variant_name: String,
  pub struct_name: String,
  pub property_comments: String,
  pub fields: Vec<ResolvedOneSequenceSequenceField<'a>>,
}

#[derive(Debug)]
pub enum ResolvedOneSequenceChoiceVariant<'a> {
  Leaf(ResolvedOneSequenceChild<'a>),
  Sequence(ResolvedOneSequenceSequenceVariant<'a>),
}

#[derive(Debug)]
pub struct ResolvedOneSequenceStructuredChoice<'a> {
  pub field_name: String,
  pub enum_name: String,
  pub property_comments: String,
  pub variants: Vec<ResolvedOneSequenceChoiceVariant<'a>>,
}

#[derive(Debug)]
pub struct ResolvedCompositeChild<'a> {
  pub name: &'a str,
  pub variant_name: Cow<'a, str>,
  pub version: &'a str,
  pub kind: SchemaTypeChildKind,
  pub optional: bool,
  pub repeated: bool,
  pub children: Vec<ResolvedCompositeChild<'a>>,
}

#[derive(Debug)]
pub struct ResolvedOneChoice<'a> {
  pub field_name: String,
  pub enum_name: String,
  pub variants: Vec<ResolvedOneSequenceChild<'a>>,
}

#[derive(Debug, Default)]
pub(crate) struct TypeContainmentGraph {
  edges: HashMap<String, Vec<String>>,
  estimated_sizes: HashMap<String, usize>,
  enum_keys: HashSet<String>,
  empty_leaf_marker_ambiguous_rust_names: HashSet<String>,
  empty_leaf_marker_docs: HashMap<String, String>,
  empty_leaf_marker_docs_by_rust_name: HashMap<String, String>,
  any_children_alias_keys: HashSet<String>,
  leaf_text_alias_content: HashMap<String, TypeRefDecl>,
  leaf_text_alias_keys: HashSet<String>,
  module_alias_paths: HashMap<String, String>,
  no_prefix_only_keys: HashSet<String>,
  nodes: HashSet<String>,
  shallow_depths: HashMap<String, usize>,
  wrapped_base_keys: HashSet<String>,
}

impl TypeContainmentGraph {
  pub(crate) fn from_modules(modules: &[&SchemaModuleDecl]) -> Self {
    let mut graph = Self::default();
    let mut no_prefix_keys = HashSet::new();
    let mut type_decl_by_key = HashMap::<String, (&SchemaModuleDecl, &TypeDecl)>::new();

    for module in modules {
      if let Some(alias_path) = schema_prefix_alias_path(module) {
        graph
          .module_alias_paths
          .insert(module_type_namespace(&module.module_name), alias_path);
      }
      for schema_enum in &module.enums {
        graph
          .enum_keys
          .insert(local_type_key(module, &schema_enum.rust_name));
      }
      for type_decl in &module.types {
        let type_key = local_type_key(module, &type_decl.rust_name);
        graph.nodes.insert(type_key.clone());
        type_decl_by_key.insert(type_key.clone(), (*module, type_decl));
        if type_decl
          .xml_qname
          .as_deref()
          .is_some_and(|qname| type_uses_default_namespace(module, qname))
        {
          no_prefix_keys.insert(type_key.clone());
        }
        if type_decl.estimated_size > 0 {
          graph
            .estimated_sizes
            .insert(type_key.clone(), type_decl.estimated_size);
        }
        if type_decl.kind == TypeKind::LeafTextAlias {
          graph.leaf_text_alias_keys.insert(type_key.clone());
          if let Some(xml_content) = &type_decl.xml_content {
            graph
              .leaf_text_alias_content
              .insert(type_key.clone(), xml_content.clone());
          }
        }
        if is_empty_leaf_marker_type(type_decl) {
          graph
            .empty_leaf_marker_docs
            .insert(type_key.clone(), type_decl.docs.clone());
          let generated_rust_name = type_decl.rust_name.to_upper_camel_case();
          if graph
            .empty_leaf_marker_docs_by_rust_name
            .insert(generated_rust_name.clone(), type_decl.docs.clone())
            .is_some()
          {
            graph
              .empty_leaf_marker_ambiguous_rust_names
              .insert(generated_rust_name);
          }
        }
        if can_alias_any_children_wrapper_decl(type_decl, &[]) {
          graph.any_children_alias_keys.insert(type_key);
        }
      }
    }

    let mut needs_prefixed_write_keys = HashSet::new();
    for module in modules {
      for type_decl in &module.types {
        let owner_key = local_type_key(module, &type_decl.rust_name);
        if !no_prefix_keys.contains(&owner_key) {
          continue;
        }
        let Some(parent_prefix) = type_decl.xml_qname.as_deref().and_then(type_qname_prefix) else {
          continue;
        };
        collect_prefixed_write_requirements_from_members(
          module,
          type_decl.members.as_slice(),
          parent_prefix,
          &no_prefix_keys,
          &type_decl_by_key,
          &mut needs_prefixed_write_keys,
        );
      }
    }
    let mut changed = true;
    while changed {
      changed = false;
      for owner_key in needs_prefixed_write_keys
        .iter()
        .cloned()
        .collect::<Vec<_>>()
      {
        let Some((module, type_decl)) = type_decl_by_key.get(&owner_key).copied() else {
          continue;
        };
        let len_before = needs_prefixed_write_keys.len();
        collect_prefixed_write_descendants_from_members(
          module,
          type_decl.members.as_slice(),
          &no_prefix_keys,
          &type_decl_by_key,
          &mut needs_prefixed_write_keys,
        );
        changed |= needs_prefixed_write_keys.len() != len_before;
      }
    }
    graph.no_prefix_only_keys = no_prefix_keys
      .difference(&needs_prefixed_write_keys)
      .cloned()
      .collect();

    for module in modules {
      for type_decl in &module.types {
        let owner_key = local_type_key(module, &type_decl.rust_name);
        let mut owner_edges = Vec::new();
        if let Some(base_rust_name) = &type_decl.base_rust_name {
          if let Some(base_module_path) = &type_decl.base_module_path {
            graph.wrapped_base_keys.insert(format!(
              "{base_module_path}::{}",
              base_rust_name.to_upper_camel_case()
            ));
          } else if let Some(base_type_decl) = module
            .types
            .iter()
            .find(|base_type_decl| base_type_decl.rust_name == *base_rust_name)
            && type_decl.wraps_text_base(base_type_decl)
          {
            graph
              .wrapped_base_keys
              .insert(local_type_key(module, base_rust_name));
          }
        }

        for member in &type_decl.members {
          match member {
            MemberDecl::Field(field) => {
              let referenced_target = match &field.wire {
                FieldWireDecl::Child { .. } | FieldWireDecl::Any | FieldWireDecl::Choice => {
                  schema_type_key_from_ref(module, &field.type_ref)
                }
                FieldWireDecl::TextChild { .. } => {
                  if is_value_like_type_ref(module, &field.type_ref, &graph) {
                    None
                  } else {
                    schema_type_key_from_ref(module, &field.type_ref)
                  }
                }
                FieldWireDecl::Attribute { .. } | FieldWireDecl::Text => None,
              };
              if matches!(field.cardinality, Cardinality::Many) {
                continue;
              }

              if let Some(target) = referenced_target {
                owner_edges.push(target);
              }
            }
            MemberDecl::Variant(variant) => {
              let target = match &variant.wire {
                crate::sdk_code::codegen_ir::VariantWireDecl::Any { .. }
                | crate::sdk_code::codegen_ir::VariantWireDecl::Text => {
                  schema_type_key_from_ref(module, &variant.payload)
                }
                crate::sdk_code::codegen_ir::VariantWireDecl::TextChild { .. } => {
                  if is_value_like_type_ref(module, &variant.payload, &graph) {
                    None
                  } else {
                    schema_type_key_from_ref(module, &variant.payload)
                  }
                }
                crate::sdk_code::codegen_ir::VariantWireDecl::Child { .. }
                | crate::sdk_code::codegen_ir::VariantWireDecl::Sequence { .. } => None,
              };

              if let Some(target) = target {
                owner_edges.push(target);
              }
            }
          }
        }

        graph.edges.insert(owner_key, owner_edges);
      }
    }

    let missing_leaf_size_nodes = graph
      .nodes
      .iter()
      .filter(|node| {
        !graph.estimated_sizes.contains_key(*node) && !graph.has_outgoing_edges(node.as_str())
      })
      .cloned()
      .collect::<Vec<_>>();
    for node in missing_leaf_size_nodes {
      graph.estimated_sizes.insert(node, 32);
    }
    graph.shallow_depths = graph.compute_shallow_depths();
    graph
  }

  fn contains_node(&self, node: &str) -> bool {
    self.nodes.contains(node)
  }

  fn has_outgoing_edges(&self, node: &str) -> bool {
    self
      .edges
      .get(node)
      .is_some_and(|children| !children.is_empty())
  }

  fn estimated_size(&self, node: &str) -> Option<usize> {
    self.estimated_sizes.get(node).copied()
  }

  fn shallow_depth(&self, node: &str) -> Option<usize> {
    self.shallow_depths.get(node).copied()
  }

  fn compute_shallow_depths(&self) -> HashMap<String, usize> {
    let mut indegrees = HashMap::<&str, usize>::new();
    for node in &self.nodes {
      indegrees.entry(node.as_str()).or_insert(0);
    }
    for children in self.edges.values() {
      for child in children {
        *indegrees.entry(child.as_str()).or_insert(0) += 1;
      }
    }

    let mut queue = VecDeque::<(&str, usize)>::new();
    for (node, indegree) in indegrees {
      if indegree == 0 {
        queue.push_back((node, 0));
      }
    }

    let mut depths = HashMap::<String, usize>::new();
    while let Some((node, depth)) = queue.pop_front() {
      if depths.get(node).is_some_and(|existing| *existing <= depth) {
        continue;
      }
      depths.insert(node.to_string(), depth);
      if depth >= 8 {
        continue;
      }
      if let Some(children) = self.edges.get(node) {
        for child in children {
          queue.push_back((child.as_str(), depth + 1));
        }
      }
    }

    depths
  }

  fn is_any_children_alias(&self, node: &str) -> bool {
    self.any_children_alias_keys.contains(node)
  }

  fn is_enum(&self, node: &str) -> bool {
    self.enum_keys.contains(node)
  }

  fn is_leaf_text_alias(&self, node: &str) -> bool {
    self.leaf_text_alias_keys.contains(node)
  }

  fn leaf_text_alias_content(&self, node: &str) -> Option<&TypeRefDecl> {
    self.leaf_text_alias_content.get(node)
  }

  fn is_wrapped_base(&self, node: &str) -> bool {
    self.wrapped_base_keys.contains(node)
  }

  fn is_no_prefix_only(&self, node: &str) -> bool {
    self.no_prefix_only_keys.contains(node)
  }

  fn rendered_module_path<'a>(&'a self, module_path: &'a str) -> &'a str {
    self
      .module_alias_paths
      .get(module_path)
      .map(String::as_str)
      .unwrap_or(module_path)
  }

  fn empty_leaf_marker_doc(&self, node: &str) -> Option<&str> {
    self.empty_leaf_marker_docs.get(node).map(String::as_str)
  }

  fn empty_leaf_marker_doc_by_rust_name(&self, rust_name: &str) -> Option<&str> {
    if self
      .empty_leaf_marker_ambiguous_rust_names
      .contains(rust_name)
    {
      return None;
    }
    self
      .empty_leaf_marker_docs_by_rust_name
      .get(rust_name)
      .map(String::as_str)
  }

  fn can_reach(&self, start: &str, goal: &str) -> bool {
    if start == goal {
      return true;
    }

    let mut stack = vec![start];
    let mut visited = HashSet::new();

    while let Some(node) = stack.pop() {
      if !visited.insert(node) {
        continue;
      }

      if let Some(children) = self.edges.get(node) {
        for child in children {
          if child == goal {
            return true;
          }
          stack.push(child.as_str());
        }
      }
    }

    false
  }
}

fn top_level_content_children(schema_type: &SchemaType) -> &[SchemaTypeChild] {
  if schema_type.children.len() == 1
    && schema_type.children[0].kind == SchemaTypeChildKind::Sequence
  {
    schema_type.children[0].children.as_slice()
  } else {
    schema_type.children.as_slice()
  }
}

pub(crate) fn schema_qname_element_name(qname: &str) -> &str {
  qname.split('/').nth(1).unwrap_or(qname)
}

fn child_qname_field_rust_name(name: &str) -> String {
  schema_child_field_rust_name(schema_qname_element_name(name))
}

fn child_qname_prefix(name: &str) -> Option<&str> {
  schema_qname_element_name(name)
    .split_once(':')
    .map(|(prefix, _)| prefix)
}

fn child_preferred_field_rust_name(
  child: &SchemaTypeChild,
  context: &CodegenContext<'_>,
) -> String {
  if !child.property_name.is_empty() {
    return schema_child_field_rust_name(child.property_name.as_str());
  }

  context
    .type_by_name(child.name.as_str())
    .map(|child_type| schema_child_field_rust_name(child_type.class_name.as_str()))
    .unwrap_or_else(|| child_qname_field_rust_name(child.name.as_str()))
}

fn child_conflict_field_rust_name(child: &SchemaTypeChild, context: &CodegenContext<'_>) -> String {
  let Some(child_type) = context.type_by_name(child.name.as_str()) else {
    return child_qname_field_rust_name(child.name.as_str());
  };

  if let Some(prefix) = child_qname_prefix(child.name.as_str()) {
    schema_child_field_rust_name(format!("{prefix}_{}", child_type.class_name).as_str())
  } else {
    child_qname_field_rust_name(child.name.as_str())
  }
}

pub(crate) fn duplicate_preferred_child_field_names<'a>(
  children: impl IntoIterator<Item = &'a SchemaTypeChild>,
  context: &CodegenContext<'_>,
) -> HashSet<String> {
  let mut counts = HashMap::<String, usize>::new();

  for child in children {
    if matches!(
      child.kind,
      SchemaTypeChildKind::Child | SchemaTypeChildKind::TextChild
    ) {
      *counts
        .entry(child_preferred_field_rust_name(child, context))
        .or_insert(0) += 1;
    }
  }

  counts
    .into_iter()
    .filter_map(|(name, count)| (count > 1).then_some(name))
    .collect()
}

pub(crate) fn schema_attr_field_rust_name(attr: &SchemaTypeAttribute) -> String {
  if attr.property_name.is_empty() {
    escape_snake_case(attr.q_name.to_snake_case())
  } else {
    escape_snake_case(attr.property_name.to_snake_case())
  }
}

pub(crate) fn duplicate_preferred_child_field_names_with_attrs<'a>(
  attrs: impl IntoIterator<Item = &'a SchemaTypeAttribute>,
  children: impl IntoIterator<Item = &'a SchemaTypeChild>,
  context: &CodegenContext<'_>,
) -> HashSet<String> {
  let mut counts = HashMap::<String, usize>::new();

  for attr in attrs {
    *counts.entry(schema_attr_field_rust_name(attr)).or_insert(0) += 1;
  }

  for child in children {
    if matches!(
      child.kind,
      SchemaTypeChildKind::Child | SchemaTypeChildKind::TextChild
    ) {
      *counts
        .entry(child_preferred_field_rust_name(child, context))
        .or_insert(0) += 1;
    }
  }

  counts
    .into_iter()
    .filter_map(|(name, count)| (count > 1).then_some(name))
    .collect()
}

pub(crate) fn schema_child_field_rust_name_with_context(
  child: &SchemaTypeChild,
  context: &CodegenContext<'_>,
  duplicate_preferred_names: &HashSet<String>,
) -> String {
  let preferred_name = child_preferred_field_rust_name(child, context);
  if child.property_name.is_empty() && duplicate_preferred_names.contains(&preferred_name) {
    child_conflict_field_rust_name(child, context)
  } else {
    preferred_name
  }
}

pub(crate) fn schema_any_child_field_rust_name(child: &SchemaTypeChild) -> String {
  if child.property_name.is_empty() {
    "unknown_xml".to_string()
  } else {
    schema_child_property_field_rust_name(child)
  }
}

pub(crate) fn schema_child_property_field_rust_name(child: &SchemaTypeChild) -> String {
  schema_child_field_rust_name(child.property_name.as_str())
}

pub(crate) fn schema_child_override_field_rust_name(child: &SchemaTypeChild) -> Option<String> {
  (!child.property_name.is_empty()).then(|| schema_child_property_field_rust_name(child))
}

pub(crate) fn schema_empty_text_child_field_name(child: &SchemaTypeChild) -> &str {
  if child.property_name.is_empty() {
    "Text"
  } else {
    child.property_name.as_str()
  }
}

pub(crate) fn schema_composite_any_variant_name(child: &SchemaTypeChild) -> &str {
  if child.property_name.is_empty() {
    "UnknownXml"
  } else {
    child.property_name.as_str()
  }
}

pub(crate) fn schema_composite_child_variant_name(child: &SchemaTypeChild) -> Result<&str> {
  let element_name = schema_qname_element_name(child.name.as_str());
  if element_name.is_empty() {
    Err(child.name.clone().into())
  } else {
    Ok(element_name)
  }
}

pub(crate) fn schema_choice_variant_name_from_qname(qname: &str) -> String {
  let element_qname = schema_qname_element_name(qname);
  let mut parts = element_qname.split(':');
  match (parts.next(), parts.next()) {
    (Some(prefix), Some(local)) => {
      format!(
        "{}{}",
        prefix.to_upper_camel_case(),
        local.to_upper_camel_case()
      )
    }
    (Some(local), None) => local.to_upper_camel_case(),
    _ => element_qname.to_upper_camel_case(),
  }
}

fn type_qname_prefix(qname: &str) -> Option<&str> {
  schema_qname_element_name(qname)
    .split_once(':')
    .map(|(prefix, _)| prefix)
}

fn type_uses_default_namespace(module: &SchemaModuleDecl, qname: &str) -> bool {
  module.default_namespace && type_qname_prefix(qname) == Some(module.prefix.as_str())
}

fn child_uses_parent_default_namespace(parent_prefix: &str, qname: &str) -> bool {
  schema_qname_element_name(qname)
    .split_once(':')
    .is_some_and(|(prefix, _)| prefix == parent_prefix)
}

fn no_prefix_sdk_attr_from_qname(
  module: &SchemaModuleDecl,
  type_decl: &TypeDecl,
  type_graph: &TypeContainmentGraph,
) -> TokenStream {
  let Some(qname) = type_decl.xml_qname.as_deref() else {
    return quote! {};
  };
  if !type_uses_default_namespace(module, qname) {
    return quote! {};
  }
  let type_key = local_type_key(module, &type_decl.rust_name);
  if type_graph.is_no_prefix_only(&type_key) {
    quote! { no_prefix_only, }
  } else {
    quote! { no_prefix, }
  }
}

fn collect_prefixed_write_requirement_for_child(
  module: &SchemaModuleDecl,
  parent_prefix: &str,
  qname: &str,
  type_ref: &TypeRefDecl,
  no_prefix_keys: &HashSet<String>,
  needs_prefixed_write_keys: &mut HashSet<String>,
) {
  let Some(target_key) = schema_type_key_from_ref(module, type_ref) else {
    return;
  };
  if no_prefix_keys.contains(&target_key)
    && !child_uses_parent_default_namespace(parent_prefix, qname)
  {
    needs_prefixed_write_keys.insert(target_key);
  }
}

fn collect_prefixed_write_descendant_for_child(
  module: &SchemaModuleDecl,
  type_ref: &TypeRefDecl,
  no_prefix_keys: &HashSet<String>,
  needs_prefixed_write_keys: &mut HashSet<String>,
) {
  let Some(target_key) = schema_type_key_from_ref(module, type_ref) else {
    return;
  };
  if no_prefix_keys.contains(&target_key) {
    needs_prefixed_write_keys.insert(target_key);
  }
}

fn collect_prefixed_write_descendants_from_choice(
  choice_type_decl: &TypeDecl,
  choice_module: &SchemaModuleDecl,
  no_prefix_keys: &HashSet<String>,
  type_decl_by_key: &HashMap<String, (&SchemaModuleDecl, &TypeDecl)>,
  needs_prefixed_write_keys: &mut HashSet<String>,
) {
  for member in &choice_type_decl.members {
    let MemberDecl::Variant(variant) = member else {
      continue;
    };
    match &variant.wire {
      VariantWireDecl::Child { .. } => {
        collect_prefixed_write_descendant_for_child(
          choice_module,
          &variant.payload,
          no_prefix_keys,
          needs_prefixed_write_keys,
        );
      }
      VariantWireDecl::Sequence { .. } => {
        let Some(helper_key) = schema_type_key_from_ref(choice_module, &variant.payload) else {
          continue;
        };
        let Some((helper_module, helper_type_decl)) = type_decl_by_key.get(&helper_key).copied()
        else {
          continue;
        };
        collect_prefixed_write_descendants_from_members(
          helper_module,
          helper_type_decl.members.as_slice(),
          no_prefix_keys,
          type_decl_by_key,
          needs_prefixed_write_keys,
        );
      }
      VariantWireDecl::Any { .. } | VariantWireDecl::Text | VariantWireDecl::TextChild { .. } => {}
    }
  }
}

fn collect_prefixed_write_descendants_from_members(
  module: &SchemaModuleDecl,
  members: &[MemberDecl],
  no_prefix_keys: &HashSet<String>,
  type_decl_by_key: &HashMap<String, (&SchemaModuleDecl, &TypeDecl)>,
  needs_prefixed_write_keys: &mut HashSet<String>,
) {
  for member in members {
    let MemberDecl::Field(field) = member else {
      continue;
    };
    match &field.wire {
      FieldWireDecl::Child { .. } => {
        collect_prefixed_write_descendant_for_child(
          module,
          &field.type_ref,
          no_prefix_keys,
          needs_prefixed_write_keys,
        );
      }
      FieldWireDecl::Choice => {
        let Some(choice_key) = schema_type_key_from_ref(module, &field.type_ref) else {
          continue;
        };
        let Some((choice_module, choice_type_decl)) = type_decl_by_key.get(&choice_key).copied()
        else {
          continue;
        };
        collect_prefixed_write_descendants_from_choice(
          choice_type_decl,
          choice_module,
          no_prefix_keys,
          type_decl_by_key,
          needs_prefixed_write_keys,
        );
      }
      FieldWireDecl::Attribute { .. }
      | FieldWireDecl::Text
      | FieldWireDecl::TextChild { .. }
      | FieldWireDecl::Any => {}
    }
  }
}

fn collect_prefixed_write_requirements_from_choice(
  choice_type_decl: &TypeDecl,
  choice_module: &SchemaModuleDecl,
  parent_prefix: &str,
  no_prefix_keys: &HashSet<String>,
  type_decl_by_key: &HashMap<String, (&SchemaModuleDecl, &TypeDecl)>,
  needs_prefixed_write_keys: &mut HashSet<String>,
) {
  for member in &choice_type_decl.members {
    let MemberDecl::Variant(variant) = member else {
      continue;
    };
    match &variant.wire {
      VariantWireDecl::Child { qnames } => {
        for qname in qnames {
          collect_prefixed_write_requirement_for_child(
            choice_module,
            parent_prefix,
            qname,
            &variant.payload,
            no_prefix_keys,
            needs_prefixed_write_keys,
          );
        }
      }
      VariantWireDecl::Sequence { .. } => {
        let Some(helper_key) = schema_type_key_from_ref(choice_module, &variant.payload) else {
          continue;
        };
        let Some((helper_module, helper_type_decl)) = type_decl_by_key.get(&helper_key).copied()
        else {
          continue;
        };
        collect_prefixed_write_requirements_from_members(
          helper_module,
          helper_type_decl.members.as_slice(),
          parent_prefix,
          no_prefix_keys,
          type_decl_by_key,
          needs_prefixed_write_keys,
        );
      }
      VariantWireDecl::Any { .. } | VariantWireDecl::Text | VariantWireDecl::TextChild { .. } => {}
    }
  }
}

fn collect_prefixed_write_requirements_from_members(
  module: &SchemaModuleDecl,
  members: &[MemberDecl],
  parent_prefix: &str,
  no_prefix_keys: &HashSet<String>,
  type_decl_by_key: &HashMap<String, (&SchemaModuleDecl, &TypeDecl)>,
  needs_prefixed_write_keys: &mut HashSet<String>,
) {
  for member in members {
    let MemberDecl::Field(field) = member else {
      continue;
    };
    match &field.wire {
      FieldWireDecl::Child { qname } => collect_prefixed_write_requirement_for_child(
        module,
        parent_prefix,
        qname,
        &field.type_ref,
        no_prefix_keys,
        needs_prefixed_write_keys,
      ),
      FieldWireDecl::Choice => {
        let Some(choice_key) = schema_type_key_from_ref(module, &field.type_ref) else {
          continue;
        };
        let Some((choice_module, choice_type_decl)) = type_decl_by_key.get(&choice_key).copied()
        else {
          continue;
        };
        collect_prefixed_write_requirements_from_choice(
          choice_type_decl,
          choice_module,
          parent_prefix,
          no_prefix_keys,
          type_decl_by_key,
          needs_prefixed_write_keys,
        );
      }
      FieldWireDecl::Attribute { .. }
      | FieldWireDecl::Any
      | FieldWireDecl::Text
      | FieldWireDecl::TextChild { .. } => {}
    }
  }
}

pub(crate) fn schema_choice_variant_name_from_field_name(field_name: &str) -> String {
  field_name
    .strip_prefix("r#")
    .unwrap_or(field_name)
    .to_upper_camel_case()
}

pub(crate) fn schema_choice_variant_name_from_child(
  child: &SchemaTypeChild,
  context: &CodegenContext<'_>,
) -> String {
  if !child.property_name.is_empty() {
    return schema_choice_variant_name_from_field_name(child.property_name.as_str());
  }

  context
    .type_by_name(child.name.as_str())
    .map(|child_type| schema_choice_variant_name_from_field_name(child_type.class_name.as_str()))
    .unwrap_or_else(|| schema_choice_variant_name_from_qname(child.name.as_str()))
}

pub(crate) fn schema_choice_variant_conflict_name(prefix: &str, class_name: &str) -> String {
  format!(
    "{}{}",
    prefix.to_upper_camel_case(),
    class_name.to_upper_camel_case()
  )
}

pub(crate) fn schema_choice_variant_qname_prefix(qname: &str) -> Option<&str> {
  schema_qname_element_name(qname).split(':').next()
}

pub(crate) fn schema_recursive_choice_display_name(
  child: &SchemaTypeChild,
  child_index: usize,
) -> String {
  match child.kind {
    SchemaTypeChildKind::Child | SchemaTypeChildKind::TextChild => {
      schema_qname_element_name(child.name.as_str()).to_string()
    }
    SchemaTypeChildKind::Any => {
      if child.property_name.is_empty() {
        "any".to_string()
      } else {
        child.property_name.clone()
      }
    }
    SchemaTypeChildKind::Choice => {
      if child.property_name.is_empty() {
        format!("choice{}", child_index + 1)
      } else {
        child.property_name.clone()
      }
    }
    SchemaTypeChildKind::Sequence => {
      if child.property_name.is_empty() {
        format!("sequence{}", child_index + 1)
      } else {
        child.property_name.clone()
      }
    }
  }
}

pub(crate) fn schema_recursive_choice_variant_name(
  child: &SchemaTypeChild,
  child_index: usize,
  context: &CodegenContext<'_>,
) -> String {
  match child.kind {
    SchemaTypeChildKind::Choice | SchemaTypeChildKind::Sequence => {
      if child.property_name.is_empty() {
        format!(
          "{}{}",
          match child.kind {
            SchemaTypeChildKind::Choice => "Choice",
            SchemaTypeChildKind::Sequence => "Sequence",
            _ => unreachable!(),
          },
          child_index + 1
        )
      } else {
        child.property_name.to_upper_camel_case()
      }
    }
    _ => schema_choice_variant_name_from_child(child, context),
  }
}

pub(crate) fn schema_mixed_choice_leaf_field_rust_name(
  child: &ResolvedCompositeChild<'_>,
) -> String {
  schema_child_field_rust_name(child.variant_name.as_ref())
}

impl<'a> CodegenContext<'a> {
  #[cfg(test)]
  pub fn new(schemas: &'a [Schema]) -> Self {
    Self::new_with_namespaces(schemas, &[])
  }

  pub fn new_with_namespaces(schemas: &'a [Schema], namespaces: &'a [Namespace]) -> Self {
    let type_count = schemas.iter().map(|s| s.types.len()).sum();
    let mut enums = HashMap::new();
    let mut elements = HashMap::with_capacity(type_count);
    let mut classes = HashMap::with_capacity(type_count);
    let namespaces = namespaces
      .iter()
      .map(|namespace| (namespace.prefix.as_str(), namespace))
      .collect();
    let mut enum_module_by_typed_namespace_and_name = HashMap::new();

    for schema in schemas {
      let module = schema.module_name.as_str();
      for ty in &schema.types {
        // Only element IDs are global. Both abstract type IDs and SDK class
        // names can be shared by unrelated schemas.
        if !ty.name.ends_with('/') {
          elements.insert(ty.name.as_str(), (module, ty));
        }
        classes.insert((module, ty.class_name.as_str()), ty);
      }

      for item in &schema.enums {
        enums.insert(item.r#type.as_str(), (module, item));
        enum_module_by_typed_namespace_and_name.insert(
          (schema.typed_namespace.as_str(), item.name.as_str()),
          module,
        );
      }
    }

    Self {
      enums,
      elements,
      classes,
      namespaces,
      enum_module_by_typed_namespace_and_name,
    }
  }

  pub(crate) fn uses_default_namespace(&self, prefix: &str) -> bool {
    self
      .namespaces
      .get(prefix)
      .is_some_and(|n| n.default_namespace)
  }

  pub(crate) fn element_version_override(&self, schema_type: &'a SchemaType) -> Option<&'a str> {
    let qname = schema_type.name.rsplit('/').next()?;
    let (prefix, local_name) = qname.split_once(':')?;
    if local_name.is_empty() {
      return None;
    }
    let namespace_version = self
      .namespaces
      .get(prefix)
      .map_or("", |n| n.version.as_str());
    let type_version = schema_type.version.as_deref().unwrap_or("");
    (schema_version_rank(type_version) > schema_version_rank(namespace_version))
      .then_some(type_version)
      .filter(|version| !version.is_empty())
  }

  pub fn enum_by_type(&self, ty: &str) -> Option<(&'a str, &'a SchemaEnum)> {
    self.enums.get(ty).copied()
  }

  pub fn element(&self, name: &str) -> Option<(&'a str, &'a SchemaType)> {
    self.elements.get(name).copied()
  }

  pub fn type_by_name(&self, name: &str) -> Option<&'a SchemaType> {
    self.element(name).map(|(_, ty)| ty)
  }

  pub fn type_by_class_name(&self, module: &str, name: &str) -> Option<&'a SchemaType> {
    self.classes.get(&(module, name)).copied()
  }

  pub fn enum_module_by_typed_namespace_and_name(
    &self,
    typed_namespace: &str,
    enum_name: &str,
  ) -> Option<&'a str> {
    self
      .enum_module_by_typed_namespace_and_name
      .get(&(typed_namespace, enum_name))
      .copied()
  }

  pub fn resolve_one_sequence_child(
    &self,
    schema_type: &'a SchemaType,
    particle_name: &'a str,
  ) -> Result<ResolvedOneSequenceChild<'a>> {
    if let Some(child) = top_level_content_children(schema_type)
      .iter()
      .find(|child| child.name == particle_name)
    {
      if child.kind == SchemaTypeChildKind::Any {
        let field_name = Cow::Owned(schema_any_child_field_rust_name(child));
        let property_comments = if child.property_comments.is_empty() {
          Cow::Borrowed(" _")
        } else {
          Cow::Borrowed(child.property_comments.as_str())
        };

        return Ok(ResolvedOneSequenceChild {
          name: child.name.as_str(),
          field_name,
          variant_name: Cow::Borrowed("XmlAny"),
          property_comments,
          version: child.initial_version.as_str(),
          kind: child.kind,
          optional: child.optional,
          repeated: child.repeated,
        });
      }

      let child_type = self.type_by_name(child.name.as_str()).ok_or_else(|| {
        format!(
          "missing direct one-sequence child type for schema {} child {:?} kind {:?}",
          schema_type.name, child.name, child.kind
        )
      })?;
      let duplicate_preferred_names = duplicate_preferred_child_field_names_with_attrs(
        schema_type.attributes.iter(),
        top_level_content_children(schema_type).iter(),
        self,
      );
      let field_name = Cow::Owned(schema_child_field_rust_name_with_context(
        child,
        self,
        &duplicate_preferred_names,
      ));
      let property_comments = if child.property_comments.is_empty() {
        Cow::Borrowed(" _")
      } else {
        Cow::Borrowed(child.property_comments.as_str())
      };

      return Ok(ResolvedOneSequenceChild {
        name: child.name.as_str(),
        field_name,
        variant_name: Cow::Owned(schema_choice_variant_name_from_child(child, self)),
        property_comments,
        version: schema_item_version(child_type),
        kind: child.kind,
        optional: child.optional,
        repeated: child.repeated,
      });
    }

    let child_type = self.type_by_name(particle_name).ok_or_else(|| {
      format!(
        "missing nested one-sequence child type for schema {} particle {:?}",
        schema_type.name, particle_name
      )
    })?;

    Ok(ResolvedOneSequenceChild {
      name: particle_name,
      field_name: Cow::Owned(schema_child_field_rust_name(child_type.class_name.as_str())),
      variant_name: Cow::Owned(schema_choice_variant_name_from_field_name(
        child_type.class_name.as_str(),
      )),
      property_comments: if child_type.summary.is_empty() {
        Cow::Borrowed(" _")
      } else {
        Cow::Owned(child_type.summary.clone())
      },
      version: schema_item_version(child_type),
      kind: child_kind_for_schema_type(child_type),
      optional: false,
      repeated: false,
    })
  }

  pub fn resolve_one_sequence_choice(
    &self,
    schema_type: &'a SchemaType,
    choice_child: &'a SchemaTypeChild,
    choice_slot_count: usize,
    slot_index: usize,
  ) -> Result<ResolvedOneSequenceChoice<'a>> {
    let mut variants = Vec::new();

    for child in &choice_child.children {
      if child.kind == SchemaTypeChildKind::TextChild && child.name.is_empty() {
        variants.push(ResolvedOneSequenceChild {
          name: "",
          field_name: Cow::Borrowed(schema_empty_text_child_field_name(child)),
          variant_name: Cow::Borrowed(schema_empty_text_child_field_name(child)),
          property_comments: Cow::Borrowed(" _"),
          version: child.initial_version.as_str(),
          kind: child.kind,
          optional: child.optional,
          repeated: child.repeated,
        });
      } else if child.kind == SchemaTypeChildKind::Any {
        variants.push(ResolvedOneSequenceChild {
          name: "",
          field_name: Cow::Owned(schema_any_child_field_rust_name(child)),
          variant_name: Cow::Borrowed("XmlAny"),
          property_comments: if child.property_comments.is_empty() {
            Cow::Borrowed(" _")
          } else {
            Cow::Borrowed(child.property_comments.as_str())
          },
          version: child.initial_version.as_str(),
          kind: child.kind,
          optional: child.optional,
          repeated: child.repeated,
        });
      } else {
        let child_type = self.type_by_name(child.name.as_str()).ok_or_else(|| {
          format!(
            "missing direct one-sequence child type for schema {} child {:?} kind {:?}",
            schema_type.name, child.name, child.kind
          )
        })?;
        let duplicate_preferred_names =
          duplicate_preferred_child_field_names(choice_child.children.iter(), self);
        variants.push(ResolvedOneSequenceChild {
          name: child.name.as_str(),
          field_name: Cow::Owned(schema_child_field_rust_name_with_context(
            child,
            self,
            &duplicate_preferred_names,
          )),
          variant_name: Cow::Owned(schema_choice_variant_name_from_child(child, self)),
          property_comments: if child.property_comments.is_empty() {
            Cow::Borrowed(" _")
          } else {
            Cow::Borrowed(child.property_comments.as_str())
          },
          version: schema_item_version(child_type),
          kind: child.kind,
          optional: child.optional,
          repeated: child.repeated,
        });
      }
    }

    let field_name = one_sequence_choice_field_name(schema_type, choice_slot_count, slot_index);
    let enum_name = one_sequence_choice_enum_name(schema_type, choice_slot_count, slot_index);
    let property_comments = format!(
      "Choice of {}",
      variants
        .iter()
        .map(choice_child_display_name)
        .collect::<Vec<_>>()
        .join(", ")
    );

    Ok(ResolvedOneSequenceChoice {
      field_name,
      enum_name,
      property_comments,
      variants,
    })
  }

  pub fn resolve_one_sequence_structured_choice(
    &self,
    schema_type: &'a SchemaType,
    choice: &StructuredChoice<'a>,
    choice_slot_count: usize,
    slot_index: usize,
  ) -> Result<ResolvedOneSequenceStructuredChoice<'a>> {
    let field_name = one_sequence_choice_field_name(schema_type, choice_slot_count, slot_index);
    let enum_name = one_sequence_choice_enum_name(schema_type, choice_slot_count, slot_index);
    let mut variants = Vec::new();
    let mut property_comment_parts = Vec::new();

    for (variant_index, variant) in choice.variants.iter().enumerate() {
      match variant {
        StructuredChoiceVariant::Leaf(particle) => {
          let child = self.resolve_one_sequence_child(schema_type, particle.name.as_str())?;
          property_comment_parts.push(schema_qname_element_name(child.name).to_string());
          variants.push(ResolvedOneSequenceChoiceVariant::Leaf(child));
        }
        StructuredChoiceVariant::Sequence(sequence_particles) => {
          let struct_name = one_sequence_choice_sequence_struct_name(
            schema_type,
            choice_slot_count,
            slot_index,
            variant_index,
          );
          let variant_name = format!("Sequence{}", variant_index + 1);
          let mut fields = Vec::new();
          let mut field_parts = Vec::new();

          for particle in sequence_particles {
            let StructuredParticleKind::Leaf(leaf) = &particle.kind else {
              return Err(format!("{:?}", schema_type.name).into());
            };
            let child = self.resolve_one_sequence_child(schema_type, leaf.name.as_str())?;
            field_parts.push(schema_qname_element_name(child.name).to_string());
            fields.push(ResolvedOneSequenceSequenceField {
              child,
              optional: particle.optional,
              repeated: particle.repeated,
              initial_version: particle.initial_version,
            });
          }

          property_comment_parts.push(format!("sequence of {}", field_parts.join(", ")));
          variants.push(ResolvedOneSequenceChoiceVariant::Sequence(
            ResolvedOneSequenceSequenceVariant {
              variant_name,
              struct_name,
              property_comments: format!(" Sequence of {}", field_parts.join(", ")),
              fields,
            },
          ));
        }
      }
    }

    Ok(ResolvedOneSequenceStructuredChoice {
      field_name,
      enum_name,
      property_comments: format!("Choice of {}", property_comment_parts.join(", ")),
      variants,
    })
  }

  pub fn resolve_children(
    &self,
    schema_type: &'a SchemaType,
  ) -> Result<Vec<ResolvedCompositeChild<'a>>> {
    let mut resolved = Vec::new();
    let mut resolved_names = std::collections::HashSet::new();

    self.collect_resolved_children(
      &schema_type.children,
      &mut resolved,
      &mut resolved_names,
      false,
    )?;

    Ok(resolved)
  }

  pub fn resolve_one_choice(&self, schema_type: &'a SchemaType) -> Result<ResolvedOneChoice<'a>> {
    let choice_child = schema_type
      .children
      .first()
      .filter(|child| child.kind == SchemaTypeChildKind::Choice)
      .ok_or_else(|| format!("{:?}", schema_type.name))?;

    let mut variants = Vec::with_capacity(choice_child.children.len());

    for child in &choice_child.children {
      if !matches!(
        child.kind,
        SchemaTypeChildKind::Child | SchemaTypeChildKind::TextChild | SchemaTypeChildKind::Any
      ) {
        return Err(format!("{:?}", schema_type.name).into());
      }

      let mut variant = self.resolve_one_sequence_child(schema_type, child.name.as_str())?;
      variant.optional = child.optional;
      variant.repeated = child.repeated;
      variants.push(variant);
    }

    Ok(ResolvedOneChoice {
      field_name: one_sequence_choice_field_name(schema_type, 1, 0),
      enum_name: one_sequence_choice_enum_name(schema_type, 1, 0),
      variants,
    })
  }

  fn collect_resolved_children(
    &self,
    children: &'a [SchemaTypeChild],
    resolved: &mut Vec<ResolvedCompositeChild<'a>>,
    resolved_names: &mut HashSet<&'a str>,
    preserve_sequences: bool,
  ) -> Result<()> {
    for child in children {
      match child.kind {
        SchemaTypeChildKind::Child | SchemaTypeChildKind::TextChild | SchemaTypeChildKind::Any => {
          self.push_resolved_child(child, resolved, resolved_names)?;
        }
        SchemaTypeChildKind::Choice => {
          self.collect_resolved_children(&child.children, resolved, resolved_names, true)?;
        }
        SchemaTypeChildKind::Sequence => {
          if preserve_sequences {
            let mut sequence_children = Vec::new();
            let mut sequence_resolved_names = std::collections::HashSet::new();
            self.collect_resolved_children(
              &child.children,
              &mut sequence_children,
              &mut sequence_resolved_names,
              true,
            )?;

            let leaf_versions = sequence_leaves(&sequence_children);
            let sequence_version = common_choice_version(
              child.initial_version.as_str(),
              &leaf_versions
                .iter()
                .map(|field| field.version)
                .collect::<Vec<_>>(),
            );

            resolved.push(ResolvedCompositeChild {
              name: "",
              variant_name: Cow::Borrowed("Sequence"),
              version: sequence_version,
              kind: SchemaTypeChildKind::Sequence,
              optional: child.optional,
              repeated: child.repeated,
              children: sequence_children,
            });
          } else {
            self.collect_resolved_children(
              &child.children,
              resolved,
              resolved_names,
              preserve_sequences,
            )?;
          }
        }
      }
    }

    Ok(())
  }

  pub(super) fn push_resolved_child(
    &self,
    child: &'a SchemaTypeChild,
    resolved: &mut Vec<ResolvedCompositeChild<'a>>,
    resolved_names: &mut HashSet<&'a str>,
  ) -> Result<()> {
    if !child.name.is_empty() && !resolved_names.insert(&child.name) {
      return Ok(());
    }
    let (variant_name, version) =
      if child.kind == SchemaTypeChildKind::TextChild && child.name.is_empty() {
        (
          schema_empty_text_child_field_name(child),
          child.initial_version.as_str(),
        )
      } else {
        let variant = if child.kind == SchemaTypeChildKind::Any {
          schema_composite_any_variant_name(child)
        } else {
          schema_composite_child_variant_name(child)?
        };
        (
          variant,
          self
            .type_by_name(&child.name)
            .map(schema_item_version)
            .unwrap_or_default(),
        )
      };
    resolved.push(ResolvedCompositeChild {
      name: &child.name,
      variant_name: Cow::Borrowed(variant_name),
      version,
      kind: child.kind,
      optional: child.optional,
      repeated: child.repeated,
      children: Vec::new(),
    });
    Ok(())
  }

  pub fn resolve_attr_enum_module<'b>(&self, attr_type: &'b str) -> Result<(&'a str, &'b str)> {
    let AttrTypeKind::Enum {
      typed_namespace,
      enum_name,
    } = classify_attr_type(attr_type).ok_or_else(|| attr_type.to_string())?
    else {
      return Err(attr_type.to_string().into());
    };

    let enum_module_name = self
      .enum_module_by_typed_namespace_and_name(typed_namespace, enum_name)
      .ok_or_else(|| format!("{typed_namespace:?}:{enum_name:?}"))?;

    Ok((enum_module_name, enum_name))
  }

  pub fn resolve_enum_values(&self, attr_type: &str) -> Result<Vec<String>> {
    let (_, schema_enum) = self
      .enum_by_type(attr_type)
      .ok_or_else(|| format!("failed to resolve enum values for {attr_type}"))?;
    Ok(
      schema_enum
        .facets
        .iter()
        .flat_map(|facet| std::iter::once(facet.value.clone()).chain(facet.aliases.clone()))
        .collect(),
    )
  }
}

pub(crate) fn one_sequence_choice_field_name(
  schema_type: &SchemaType,
  choice_slot_count: usize,
  slot_index: usize,
) -> String {
  if choice_slot_count <= 1
    && let Some(property_name) = top_level_content_children(schema_type)
      .iter()
      .filter(|child| child.kind == SchemaTypeChildKind::Choice)
      .nth(slot_index)
      .map(|child| child.property_name.as_str())
      .filter(|property_name| !property_name.is_empty() && *property_name != "children")
  {
    return schema_child_field_rust_name(property_name);
  }

  if choice_slot_count <= 1 {
    format!("{}_choice", schema_type.class_name.to_snake_case())
  } else {
    format!(
      "{}_choice{}",
      schema_type.class_name.to_snake_case(),
      slot_index + 1
    )
  }
}

pub(crate) fn schema_child_field_rust_name(raw_name: &str) -> String {
  let rust_name = escape_snake_case(raw_name.to_snake_case());
  if rust_name == "children" {
    "xml_children".to_string()
  } else {
    rust_name
  }
}

pub(crate) fn one_sequence_choice_enum_name(
  schema_type: &SchemaType,
  choice_slot_count: usize,
  slot_index: usize,
) -> String {
  let stem = one_sequence_choice_type_stem(schema_type, choice_slot_count, slot_index);
  if choice_slot_count <= 1 {
    stem
  } else {
    stem.to_string()
  }
}

pub(crate) fn one_sequence_choice_sequence_struct_name(
  schema_type: &SchemaType,
  choice_slot_count: usize,
  slot_index: usize,
  variant_index: usize,
) -> String {
  let stem = one_sequence_choice_type_stem(schema_type, choice_slot_count, slot_index);
  format!("{stem}Sequence{}", variant_index + 1)
}

fn one_sequence_choice_type_stem(
  schema_type: &SchemaType,
  choice_slot_count: usize,
  slot_index: usize,
) -> String {
  if choice_slot_count <= 1 {
    format!("{}Choice", schema_type.class_name.to_upper_camel_case())
  } else {
    format!(
      "{}Choice{}",
      schema_type.class_name.to_upper_camel_case(),
      slot_index + 1
    )
  }
}

pub(crate) fn gen_schema_from_ir_with_type_graph(
  ir: &SchemaModuleDecl,
  type_graph: &TypeContainmentGraph,
) -> Result<TokenStream> {
  let mut token_stream_list: Vec<TokenStream> = vec![];
  let omitted_empty_leaf_marker_type_names = empty_leaf_marker_type_names_to_omit(ir);
  let omitted_abstract_helper_type_names = omitted_abstract_helper_type_names(ir);
  let type_decl_by_name: std::collections::HashMap<_, _> = ir
    .types
    .iter()
    .map(|ty| (ty.rust_name.as_str(), ty))
    .collect();
  let elements = ir
    .types
    .iter()
    .filter(|ty| matches!(ty.kind, TypeKind::ElementStruct | TypeKind::LeafTextAlias))
    .filter(|ty| !omitted_empty_leaf_marker_type_names.contains(ty.rust_name.as_str()))
    .filter(|ty| {
      should_emit_schema_type_decl(ty)
        || type_graph.is_wrapped_base(&local_type_key(ir, &ty.rust_name))
    })
    .collect::<Vec<_>>();
  let schema_type_names: HashSet<_> = elements.iter().map(|ty| ty.rust_name.as_str()).collect();

  let choices = ir
    .types
    .iter()
    .filter(|ty| ty.kind == TypeKind::ChoiceEnum)
    .map(|ty| Ok((ty.rust_name.as_str(), gen_choice(ty, ir, type_graph)?)))
    .collect::<Result<HashMap<_, _>>>()?;

  for schema_enum in &ir.enums {
    token_stream_list.push(
      gen_schema_enum_from_decl(schema_enum)
        .map_err(|err| format!("enum {}: {err}", schema_enum.rust_name))?,
    );
  }

  for type_decl in elements {
    let mut attr_fields: Vec<_> = type_decl.attributes().collect();
    let struct_name_ident: Ident = parse_str(&type_decl.rust_name.to_upper_camel_case())
      .map_err(|err| format!("type {} struct ident: {err}", type_decl.rust_name))?;
    let sdk_type_attrs = if let Some(raw_qname) = &type_decl.xml_qname {
      let qname = sdk_element_qname(raw_qname);
      let no_prefix = no_prefix_sdk_attr_from_qname(ir, type_decl, type_graph);
      let extra_xmlns = if type_decl.support.extra_xmlns.is_empty() {
        quote! {}
      } else {
        let prefixes = type_decl
          .support
          .extra_xmlns
          .iter()
          .map(|prefix| proc_macro2::Literal::string(prefix))
          .collect::<Vec<_>>();
        quote! { extra_xmlns(#(#prefixes),*), }
      };
      let xml_header = if type_decl.support.has_xml_header {
        quote! { xml_header, }
      } else {
        quote! {}
      };
      quote! {
        #[sdk(#no_prefix #extra_xmlns #xml_header qname = #qname)]
      }
    } else {
      quote! {}
    };
    let summary_doc = if type_decl.docs.trim().is_empty() {
      quote! {}
    } else {
      let docs = format!(" {}", type_decl.docs);
      quote! { #[doc = #docs] }
    };
    let sdk_type_derive = sdk_type_derive_tokens();

    if can_alias_leaf_text_wrapper_decl(type_decl, &attr_fields) {
      let xml_content_type = type_from_decl_ref(xml_content_type(type_decl)?, type_graph)?;
      token_stream_list.push(quote! {
        #summary_doc
        pub type #struct_name_ident = #xml_content_type;
      });
      continue;
    }

    if can_alias_any_children_wrapper_decl(type_decl, &attr_fields) {
      token_stream_list.push(quote! {
        #summary_doc
        pub type #struct_name_ident = Vec<String>;
      });

      continue;
    }

    let base = type_decl
      .base_rust_name
      .as_deref()
      .and_then(|base_name| type_decl_by_name.get(base_name).copied());
    let derived_base_type = if let Some(base_type_decl) = base
      && type_decl.wraps_text_base(base_type_decl)
    {
      Some(TypeRefDecl {
        rust_type: base_type_decl.rust_name.clone(),
        module_path: None,
      })
    } else if type_decl.base_module_path.is_some() && type_decl.is_text_wrapper() {
      Some(TypeRefDecl {
        rust_type: type_decl
          .base_rust_name
          .clone()
          .ok_or_else(|| format!("type {} missing IR base type", type_decl.rust_name))?,
        module_path: type_decl.base_module_path.clone(),
      })
    } else {
      None
    };

    if let Some(base_type) = derived_base_type {
      let base_type_ident = type_from_decl_ref(&base_type, type_graph)?;

      token_stream_list.push(quote! {
        #summary_doc
        #sdk_type_derive
        #sdk_type_attrs
        pub struct #struct_name_ident(pub #base_type_ident);
      });

      continue;
    }

    let kind = if type_decl.kind == TypeKind::LeafTextAlias {
      ElementKind::LeafText
    } else {
      type_decl
        .element_kind
        .ok_or_else(|| format!("missing element kind for {}", type_decl.rust_name))?
    };
    let base = if kind == ElementKind::Derived {
      let base = base.ok_or_else(|| format!("missing IR base for {}", type_decl.rust_name))?;
      inherit_attributes(&mut attr_fields, base);
      Some(base)
    } else {
      None
    };

    let mut fields = gen_support_fields(&type_decl.support);
    for attr in attr_fields {
      fields.push(gen_attr_from_decl(attr, type_graph).map_err(|err| {
        format!(
          "type {} attr {}: {err}",
          type_decl.rust_name, attr.rust_name
        )
      })?);
    }

    let needs_text = match kind {
      ElementKind::LeafText => true,
      ElementKind::Composite => type_decl.xml_content.is_some(),
      ElementKind::Leaf => false,
      ElementKind::Derived => {
        base.is_some_and(|ty| ty.element_kind == Some(ElementKind::LeafText))
          && !type_decl.fields().any(|field| {
            matches!(
              field.wire,
              FieldWireDecl::Child { .. } | FieldWireDecl::TextChild { .. } | FieldWireDecl::Choice
            )
          })
      }
    };
    if needs_text {
      let content = xml_content_type(type_decl)?;
      let ty = type_from_decl_ref(content, type_graph)
        .map_err(|err| format!("type {} xml content: {err}", type_decl.rust_name))?;
      let attribute = if is_list_type_ref(content) {
        quote! { #[sdk(text(list))] }
      } else {
        quote! { #[sdk(text)] }
      };
      fields.push(quote! {
        #attribute
        pub xml_content: Option<#ty>,
      });
    }

    if matches!(kind, ElementKind::Composite | ElementKind::Derived) {
      if type_decl.content_model == Some(ContentModelDecl::SequenceAnyOnly) {
        fields.push(gen_any_only_field(type_decl)?);
      } else {
        for field in content_fields(type_decl, base) {
          fields.push(gen_content_field(
            field, type_decl, ir, type_graph, &choices,
          )?);
        }
      }
    }

    if let Some(position) = &type_decl.support.child_position {
      let child: Ident = parse_str(&position.child)?;
      let choice: Ident = parse_str(&position.choice)?;
      let field = quote::format_ident!("{}_position", child);
      let doc = format!(" Number of `{choice}` entries before `{child}`. `None` writes it last.");
      fields.push(quote! {
        #[doc = #doc]
        #[sdk(child_position(#child, #choice))]
        pub #field: Option<usize>,
      });
    }

    token_stream_list.push(quote! {
      #summary_doc
      #sdk_type_derive
      #sdk_type_attrs
      pub struct #struct_name_ident {
        #( #fields )*
      }
    });
  }

  let mut helpers = Vec::new();
  for ty in &ir.types {
    let name = ty.rust_name.as_str();
    if schema_type_names.contains(name) {
      continue;
    }
    let tokens = match ty.kind {
      TypeKind::ChoiceEnum => choices[name].declaration.clone(),
      TypeKind::HelperStruct => gen_helper_struct_type_decl(ty, ir, type_graph, &choices)?,
      _ => continue,
    };
    helpers.push(GeneratedHelper {
      name,
      optional: anonymous_type_base_name(name).is_some()
        || omitted_abstract_helper_type_names.contains(name),
      tokens,
    });
  }

  retain_referenced_helpers(&token_stream_list, &mut helpers);
  let rename_map = anonymous_emitted_type_rename_map(&schema_type_names, &helpers);
  token_stream_list.extend(helpers.into_iter().map(|helper| helper.tokens));
  let tokens = quote! { #( #token_stream_list )* };
  Ok(if rename_map.is_empty() {
    tokens
  } else {
    rename_token_stream_idents(tokens, &rename_map)
  })
}

fn xml_content_type(ty: &TypeDecl) -> Result<&TypeRefDecl> {
  ty.xml_content
    .as_ref()
    .ok_or_else(|| format!("type {} missing IR xml content", ty.rust_name).into())
}

fn inherit_attributes<'a>(attrs: &mut Vec<&'a FieldDecl>, base: &'a TypeDecl) {
  // A derived declaration wins by either XML name or Rust field name.
  for attr in base.attributes() {
    let duplicate = attrs.iter().any(|own| {
      if !attr.rust_name.is_empty() && attr.rust_name == own.rust_name {
        return true;
      }
      matches!((&attr.wire, &own.wire),
        (FieldWireDecl::Attribute{qname: left,..}, FieldWireDecl::Attribute{qname: right,..})
        if !left.is_empty() && left == right)
    });
    if !duplicate {
      attrs.push(attr);
    }
  }
}

fn content_fields<'a>(ty: &'a TypeDecl, base: Option<&'a TypeDecl>) -> Vec<&'a FieldDecl> {
  let direct = |field: &&FieldDecl| {
    matches!(
      field.wire,
      FieldWireDecl::Child { .. } | FieldWireDecl::TextChild { .. }
    )
  };
  let choices = |field: &&FieldDecl| matches!(field.wire, FieldWireDecl::Choice);
  let direct_or_base = || {
    let fields: Vec<_> = ty.fields().filter(direct).collect();
    if fields.is_empty()
      && let Some(base) = base
    {
      base.fields().filter(direct).collect()
    } else {
      fields
    }
  };
  match ty.content_model.unwrap_or_default() {
    // These models interleave named children, choices and raw XML. Use the IR
    // order as-is, including multiple independent choices in a sequence.
    ContentModelDecl::MixedChoiceChildren
    | ContentModelDecl::OneSequenceFlatten
    | ContentModelDecl::OneSequenceStructured => ty
      .fields()
      .filter(|field| {
        matches!(
          field.wire,
          FieldWireDecl::Child { .. }
            | FieldWireDecl::TextChild { .. }
            | FieldWireDecl::Any
            | FieldWireDecl::Choice
        )
      })
      .collect(),
    ContentModelDecl::OneAllDirectChildren
    | ContentModelDecl::DirectChildrenOnly
    | ContentModelDecl::SequenceDirectChildren => direct_or_base(),
    ContentModelDecl::ChoiceOnly
    | ContentModelDecl::OneChoiceSingle
    | ContentModelDecl::SequenceSingleChoice
      if ty.fields().any(|field| direct(&field)) =>
    {
      direct_or_base()
    }
    ContentModelDecl::ChoiceOnly
    | ContentModelDecl::OneChoiceSingle
    | ContentModelDecl::SequenceSingleChoice
    | ContentModelDecl::GenericChildrenFallback => {
      let selected: Vec<_> = ty.fields().filter(choices).collect();
      if selected.is_empty() {
        direct_or_base()
      } else {
        selected
      }
    }
    ContentModelDecl::None => ty.fields().filter(choices).collect(),
    ContentModelDecl::SequenceAnyOnly => Vec::new(),
  }
}

fn sdk_type_derive_tokens() -> TokenStream {
  quote! {
    #[derive(
      Clone,
      Debug,
      Default,
      PartialEq,
      ooxmlsdk_derive::SdkType
    )]
  }
}

fn gen_schema_enum_from_decl(schema_enum: &EnumDecl) -> Result<TokenStream> {
  let enum_name_ident: Ident = parse_str(&schema_enum.rust_name.to_upper_camel_case())?;
  let default_facet = schema_enum.variants.first().expect("schema enum facet");

  let mut alias_map: HashMap<String, Vec<String>> = HashMap::new();
  for facet in &schema_enum.variants {
    for alias in &facet.aliases {
      alias_map
        .entry(facet.xml_value.clone())
        .or_default()
        .push(alias.clone());
    }
  }

  let variants = gen_schema_enum_decl_variants(
    &schema_enum.variants.iter().collect::<Vec<_>>(),
    default_facet,
    &alias_map,
  )?;

  Ok(quote! {
    #[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, ooxmlsdk_derive::SdkEnum)]
    pub enum #enum_name_ident {
      #( #variants, )*
    }
  })
}

// Emit the enum and its parser metadata from the same layout decision.
// In particular, a variant must not be boxed or renamed on just one side.
struct GeneratedChoice {
  declaration: TokenStream,
  attribute: TokenStream,
}

fn gen_choice(
  ty: &TypeDecl,
  module: &SchemaModuleDecl,
  graph: &TypeContainmentGraph,
) -> Result<GeneratedChoice> {
  let name: Ident = parse_str(&ty.rust_name.to_upper_camel_case())?;
  let names = anonymous_variant_render_name_map(ty);
  let mut variants = Vec::new();
  let mut fallback = Vec::new();
  let mut items = Vec::new();
  for member in &ty.members {
    let MemberDecl::Variant(variant) = member else {
      continue;
    };
    let rendered = names
      .get(variant.rust_name.as_str())
      .map_or(variant.rust_name.as_str(), String::as_str);
    let tokens =
      gen_choice_variant(variant, rendered, module, graph, &mut items).map_err(|err| {
        format!(
          "choice {} variant {}: {err}",
          ty.rust_name, variant.rust_name
        )
      })?;
    if matches!(variant.wire, VariantWireDecl::Any { .. }) {
      fallback.push(tokens);
    } else {
      variants.push(tokens);
    }
  }
  let attribute = if items.is_empty() {
    quote! { #[sdk(choice)] }
  } else {
    quote! { #[sdk(choice(#(#items),*))] }
  };
  Ok(GeneratedChoice {
    declaration: quote! {
      #[derive(Clone, Debug, PartialEq)]
      pub enum #name {
        #( #variants )*
        #( #fallback )*
      }
    },
    attribute,
  })
}

fn type_decl_for_ref<'a>(
  module: &'a SchemaModuleDecl,
  type_ref: &TypeRefDecl,
) -> Option<&'a TypeDecl> {
  if type_ref.module_path.is_some() {
    return None;
  }
  module
    .types
    .iter()
    .find(|type_decl| type_decl.rust_name == type_ref.rust_type)
}

fn is_empty_leaf_marker_type(type_decl: &TypeDecl) -> bool {
  let is_leaf_element_marker = type_decl.element_kind == Some(ElementKind::Leaf)
    && type_decl.base_rust_name.as_deref() == Some("OpenXmlLeafElement");
  let is_empty_element_marker = matches!(
    type_decl.base_rust_name.as_deref(),
    Some("OpenXmlEmptyElement" | "EmptyType")
  );

  type_decl.kind == TypeKind::ElementStruct
    && (is_leaf_element_marker || is_empty_element_marker)
    && !type_decl.is_abstract
    && type_decl.xml_content.is_none()
    && type_decl.members.is_empty()
    && !type_decl.support.have_xmlns_fields
    && !type_decl.support.has_xml_header
    && !type_decl.support.has_extra_support_fields()
}

fn is_abstract_empty_base_type(type_decl: &TypeDecl) -> bool {
  type_decl.kind == TypeKind::ElementStruct
    && type_decl.is_abstract
    && type_decl
      .xml_qname
      .as_deref()
      .is_some_and(|qname| qname.ends_with('/'))
    && type_decl.xml_content.is_none()
    && type_decl.members.is_empty()
    && !type_decl.support.have_xmlns_fields
    && !type_decl.support.has_xml_header
    && !type_decl.support.has_extra_support_fields()
}

fn empty_leaf_marker_doc_for_ref<'a>(
  module: &SchemaModuleDecl,
  type_ref: &TypeRefDecl,
  type_graph: &'a TypeContainmentGraph,
) -> Option<&'a str> {
  if let Some(target_key) = schema_type_key_from_ref(module, type_ref)
    && let Some(doc) = type_graph.empty_leaf_marker_doc(&target_key)
  {
    return Some(doc);
  }

  type_graph.empty_leaf_marker_doc_by_rust_name(&type_ref.rust_type)
}

fn is_empty_leaf_marker_ref_with_graph(
  module: &SchemaModuleDecl,
  type_ref: &TypeRefDecl,
  type_graph: &TypeContainmentGraph,
) -> bool {
  empty_leaf_marker_doc_for_ref(module, type_ref, type_graph).is_some()
}

fn meaningful_doc_text(doc: &str) -> Option<String> {
  let trimmed = doc.trim();
  if trimmed.is_empty() || trimmed == "_" {
    None
  } else {
    Some(format!(" {trimmed}"))
  }
}

fn choice_variant_doc_attrs(
  variant: &VariantDecl,
  module: &SchemaModuleDecl,
  type_graph: &TypeContainmentGraph,
  prefer_payload_docs: bool,
) -> TokenStream {
  let payload_doc_text = || {
    empty_leaf_marker_doc_for_ref(module, &variant.payload, type_graph)
      .and_then(meaningful_doc_text)
      .or_else(|| {
        type_decl_for_ref(module, &variant.payload)
          .and_then(|type_decl| meaningful_doc_text(&type_decl.docs))
      })
  };
  let doc_text = if variant.docs.is_empty() {
    None
  } else if prefer_payload_docs {
    payload_doc_text().or_else(|| meaningful_doc_text(&variant.docs))
  } else {
    meaningful_doc_text(&variant.docs).or_else(payload_doc_text)
  };

  if let Some(doc_text) = doc_text {
    quote! { #[doc = #doc_text] }
  } else {
    quote! {}
  }
}

fn empty_leaf_marker_type_names_to_omit(module: &SchemaModuleDecl) -> HashSet<&str> {
  module
    .types
    .iter()
    .filter(|type_decl| {
      is_empty_leaf_marker_type(type_decl) || is_abstract_empty_base_type(type_decl)
    })
    .map(|type_decl| type_decl.rust_name.as_str())
    .collect()
}

fn single_field_sequence_variant_can_inline(field: &FieldDecl) -> bool {
  matches!(field.cardinality, Cardinality::One | Cardinality::Optional)
    && matches!(
      field.wire,
      FieldWireDecl::Child { .. } | FieldWireDecl::TextChild { .. }
    )
}

fn inline_single_field_sequence_variant_tokens(
  module: &SchemaModuleDecl,
  type_graph: &TypeContainmentGraph,
  variant_ident: &Ident,
  field: &FieldDecl,
) -> Result<Option<TokenStream>> {
  if !single_field_sequence_variant_can_inline(field) {
    return Ok(None);
  }

  let payload_type = type_from_decl_ref(&field.type_ref, type_graph)?;
  let empty_leaf_marker_doc = empty_leaf_marker_doc_for_ref(module, &field.type_ref, type_graph);
  let empty_leaf_doc_attrs = if let Some(doc) = empty_leaf_marker_doc.and_then(meaningful_doc_text)
  {
    quote! { #[doc = #doc] }
  } else {
    quote! {}
  };

  match &field.wire {
    FieldWireDecl::Child { .. } => {
      if empty_leaf_marker_doc.is_some() {
        Ok(Some(quote! {
          #empty_leaf_doc_attrs
          #variant_ident,
        }))
      } else {
        Ok(Some(quote! {
          #variant_ident(std::boxed::Box<#payload_type>),
        }))
      }
    }
    FieldWireDecl::TextChild { .. } => Ok(Some(quote! {
      #variant_ident(#payload_type),
    })),
    _ => Ok(None),
  }
}

enum SequenceVariantShape<'a> {
  SingleField {
    variant_ident: Ident,
    field: &'a FieldDecl,
  },
  BoxedSequence {
    variant_ident: Ident,
    helper_fields: Vec<&'a FieldDecl>,
  },
}

fn sequence_variant_shape<'a>(
  variant: &VariantDecl,
  rendered_variant_name: &str,
  module: &'a SchemaModuleDecl,
) -> Result<SequenceVariantShape<'a>> {
  let variant_ident: Ident =
    parse_str(&escape_upper_camel_case(rendered_variant_name.to_string()))?;
  let Some(helper_type_decl) = sequence_payload_helper_type_decl(variant, module) else {
    return Ok(SequenceVariantShape::BoxedSequence {
      variant_ident,
      helper_fields: Vec::new(),
    });
  };
  let helper_fields: Vec<&FieldDecl> = helper_type_decl
    .members
    .iter()
    .filter_map(|member| match member {
      MemberDecl::Field(field) => Some(field),
      _ => None,
    })
    .collect();

  if helper_fields.len() == 1 && single_field_sequence_variant_can_inline(helper_fields[0]) {
    return Ok(SequenceVariantShape::SingleField {
      variant_ident: single_field_sequence_variant_ident(rendered_variant_name, helper_fields[0])?,
      field: helper_fields[0],
    });
  }

  Ok(SequenceVariantShape::BoxedSequence {
    variant_ident,
    helper_fields,
  })
}

fn single_field_sequence_variant_ident(
  rendered_variant_name: &str,
  field: &FieldDecl,
) -> Result<Ident> {
  if rendered_variant_name == "Sequence"
    || is_generated_anonymous_variant_name_of_kind(rendered_variant_name, "Sequence")
  {
    match &field.wire {
      FieldWireDecl::Child { .. } | FieldWireDecl::TextChild { .. } => {
        return Ok(parse_str(&escape_upper_camel_case(
          schema_choice_variant_name_from_field_name(field.rust_name.as_str()),
        ))?);
      }
      _ => {}
    }
  }

  Ok(parse_str(&escape_upper_camel_case(
    rendered_variant_name.to_string(),
  ))?)
}

fn gen_choice_variant(
  variant: &VariantDecl,
  rendered_name: &str,
  module: &SchemaModuleDecl,
  graph: &TypeContainmentGraph,
  items: &mut Vec<TokenStream>,
) -> Result<TokenStream> {
  let ident: Ident = parse_str(&escape_upper_camel_case(rendered_name.to_owned()))?;
  let mut boxed = false;
  match &variant.wire {
    VariantWireDecl::Any { qnames } if qnames.is_empty() => items.push(quote! { any }),
    VariantWireDecl::Any { qnames } => {
      items.push(quote! { any(qnames = [#(#qnames),*]) });
    }
    VariantWireDecl::Text => items.push(quote! { text }),
    VariantWireDecl::Child { qnames } | VariantWireDecl::TextChild { qnames } => {
      if qnames.is_empty() {
        return Err("missing child name".into());
      }
      let empty = matches!(variant.wire, VariantWireDecl::Child { .. })
        && is_empty_leaf_marker_ref_with_graph(module, &variant.payload, graph);
      let (kind, attrs) = if matches!(variant.wire, VariantWireDecl::TextChild { .. }) {
        let attrs = text_child_value_metadata_attrs_from_type_ref(module, &variant.payload, graph);
        (quote! { text_child }, attrs)
      } else if empty {
        (quote! { empty_child }, quote! {})
      } else if is_any_children_alias_type_ref(module, &variant.payload, graph) {
        (quote! { any_child }, quote! {})
      } else if choice_child_variant_can_inline(&variant.payload, module, graph) {
        (quote! { child }, quote! {})
      } else {
        boxed = true;
        (quote! { child }, quote! { boxed, })
      };
      for name in qnames {
        let qname = choice_metadata_qname(name);
        items.push(quote! { #kind(variant = #ident, #attrs qname = #qname) });
      }
      if empty {
        let doc = choice_variant_doc_attrs(variant, module, graph, true);
        return Ok(quote! { #doc #ident, });
      }
    }
    VariantWireDecl::Sequence { .. } => {
      return match sequence_variant_shape(variant, rendered_name, module)? {
        SequenceVariantShape::SingleField {
          variant_ident,
          field,
        } => {
          items.extend(choice_sequence_child_metadata_tokens(
            field,
            Some(&variant_ident),
            false,
            module,
            graph,
          )?);
          inline_single_field_sequence_variant_tokens(module, graph, &variant_ident, field)?
            .ok_or_else(|| format!("cannot inline sequence field {}", field.rust_name).into())
        }
        SequenceVariantShape::BoxedSequence {
          variant_ident,
          helper_fields,
        } => {
          let options = helper_fields.iter().all(|field| {
            field.cardinality == Cardinality::Optional
              && matches!(field.wire, FieldWireDecl::Child { .. })
          });
          let mut children = Vec::new();
          for field in helper_fields {
            children.extend(choice_sequence_child_metadata_tokens(
              field, None, options, module, graph,
            )?);
          }
          items.push(quote! { sequence(variant = #variant_ident #(, #children)*) });
          let doc = choice_variant_doc_attrs(variant, module, graph, false);
          let ty = type_from_decl_ref(&variant.payload, graph)?;
          Ok(quote! {
            #doc
            #variant_ident(std::boxed::Box<#ty>),
          })
        }
      };
    }
  }
  let doc = choice_variant_doc_attrs(variant, module, graph, false);
  let ty = type_from_decl_ref(&variant.payload, graph)?;
  if boxed {
    Ok(quote! { #doc #ident(std::boxed::Box<#ty>), })
  } else {
    Ok(quote! { #doc #ident(#ty), })
  }
}

fn sequence_payload_helper_type_decl<'a>(
  variant: &VariantDecl,
  module: &'a SchemaModuleDecl,
) -> Option<&'a TypeDecl> {
  if !matches!(
    variant.wire,
    crate::sdk_code::codegen_ir::VariantWireDecl::Sequence { .. }
  ) {
    return None;
  }

  if variant.payload.module_path.is_some() {
    return None;
  }

  module.types.iter().find(|type_decl| {
    type_decl.rust_name == variant.payload.rust_type && type_decl.kind == TypeKind::HelperStruct
  })
}

fn is_generated_anonymous_variant_name_of_kind(name: &str, kind: &str) -> bool {
  name
    .strip_prefix(kind)
    .is_some_and(|suffix| !suffix.is_empty() && suffix.chars().all(|ch| ch.is_ascii_digit()))
}

fn anonymous_variant_render_name_map(ty: &TypeDecl) -> HashMap<&str, String> {
  let names = ty.members.iter().filter_map(|member| match member {
    MemberDecl::Variant(variant) => Some(variant.rust_name.as_str()),
    _ => None,
  });
  let mut result = HashMap::new();
  for kind in ["Choice", "Sequence"] {
    let anonymous: Vec<_> = names
      .clone()
      .filter(|name| is_generated_anonymous_variant_name_of_kind(name, kind))
      .collect();
    // Only the unnumbered spelling can collide with a named variant.
    if anonymous.len() == 1 {
      if !names.clone().any(|name| name == kind) {
        result.insert(anonymous[0], kind.to_owned());
      }
    } else {
      for (index, name) in anonymous.into_iter().enumerate() {
        result.insert(name, format!("{kind}{}", index + 1));
      }
    }
  }
  result
}

struct GeneratedHelper<'a> {
  name: &'a str,
  optional: bool,
  tokens: TokenStream,
}

// Walk emitted Rust identifiers, not their string representation. A helper
// mentioned only by a doc comment or an unreachable cycle is not a dependency.
fn retain_referenced_helpers(roots: &[TokenStream], helpers: &mut Vec<GeneratedHelper<'_>>) {
  fn visit(tokens: &TokenStream, unseen: &mut HashMap<&str, usize>, queue: &mut Vec<usize>) {
    for token in tokens.clone() {
      if unseen.is_empty() {
        break;
      }
      match token {
        TokenTree::Group(group) => visit(&group.stream(), unseen, queue),
        TokenTree::Ident(ident) => {
          if let Some(index) = unseen.remove(ident.to_string().as_str()) {
            queue.push(index);
          }
        }
        _ => {}
      }
    }
  }

  let mut unseen: HashMap<_, _> = helpers
    .iter()
    .enumerate()
    .filter(|(_, helper)| helper.optional)
    .map(|(index, helper)| (helper.name, index))
    .collect();
  if unseen.is_empty() {
    return;
  }
  let mut queue = Vec::new();
  for tokens in roots
    .iter()
    .chain(helpers.iter().filter(|h| !h.optional).map(|h| &h.tokens))
  {
    visit(tokens, &mut unseen, &mut queue);
    if unseen.is_empty() {
      return;
    }
  }
  while let Some(index) = queue.pop() {
    visit(&helpers[index].tokens, &mut unseen, &mut queue);
  }
  helpers.retain(|helper| !unseen.contains_key(helper.name));
}

fn anonymous_emitted_type_rename_map<'a>(
  non_helper_type_names: &HashSet<&str>,
  helpers: &[GeneratedHelper<'a>],
) -> HashMap<&'a str, String> {
  let helper_names: HashSet<_> = helpers.iter().map(|helper| helper.name).collect();
  let mut groups: HashMap<&str, Vec<&str>> = HashMap::new();
  for helper in helpers {
    if let Some(base) = anonymous_type_base_name(helper.name) {
      groups.entry(base).or_default().push(helper.name);
    }
  }
  let mut rename_map = HashMap::new();
  for (base, mut names) in groups {
    if helper_names.contains(base) {
      names.insert(0, base);
    }
    let normalized: Vec<_> = std::iter::once(base.to_owned())
      .chain((2..=names.len()).map(|i| format!("{base}{i}")))
      .collect();
    if normalized.iter().any(|name| {
      non_helper_type_names.contains(name.as_str())
        || (helper_names.contains(name.as_str()) && !names.contains(&name.as_str()))
    }) {
      continue;
    }

    for (raw_name, name) in names.into_iter().zip(normalized) {
      if raw_name != name {
        rename_map.insert(raw_name, name);
      }
    }
  }
  rename_map
}

fn anonymous_type_base_name(name: &str) -> Option<&str> {
  let last_non_digit_idx = name.rfind(|ch: char| !ch.is_ascii_digit())?;
  if last_non_digit_idx + 1 >= name.len() {
    return None;
  }

  let base = &name[..=last_non_digit_idx];
  (base.ends_with("Choice") || base.ends_with("Sequence")).then_some(base)
}

fn rename_token_stream_idents(
  tokens: TokenStream,
  rename_map: &HashMap<&str, String>,
) -> TokenStream {
  tokens
    .into_iter()
    .map(|tree| match tree {
      TokenTree::Group(group) => {
        let mut new_group = Group::new(
          group.delimiter(),
          rename_token_stream_idents(group.stream(), rename_map),
        );
        new_group.set_span(group.span());
        TokenTree::Group(new_group)
      }
      TokenTree::Ident(ident) => rename_map
        .get(ident.to_string().as_str())
        .map(|renamed| TokenTree::Ident(TokenIdent::new(renamed, ident.span())))
        .unwrap_or(TokenTree::Ident(ident)),
      other => other,
    })
    .collect()
}

fn gen_helper_struct_type_decl(
  type_decl: &TypeDecl,
  module: &SchemaModuleDecl,
  type_graph: &TypeContainmentGraph,
  choices: &HashMap<&str, GeneratedChoice>,
) -> Result<TokenStream> {
  let struct_ident: Ident = parse_str(&type_decl.rust_name.to_upper_camel_case())?;
  let fields = type_decl
    .fields()
    .filter(|field| {
      matches!(
        field.wire,
        FieldWireDecl::Child { .. }
          | FieldWireDecl::TextChild { .. }
          | FieldWireDecl::Any
          | FieldWireDecl::Choice
      )
    })
    .map(|field| gen_content_field(field, type_decl, module, type_graph, choices))
    .collect::<Result<Vec<_>>>()?;
  let sdk_type_derive = sdk_type_derive_tokens();
  Ok(quote! {
    #sdk_type_derive
    pub struct #struct_ident {
      #( #fields )*
    }
  })
}

fn gen_schema_enum_decl_variants(
  facets: &[&crate::sdk_code::codegen_ir::EnumVariantDecl],
  default_facet: &crate::sdk_code::codegen_ir::EnumVariantDecl,
  alias_map: &HashMap<String, Vec<String>>,
) -> Result<Vec<Variant>> {
  let mut variants = Vec::with_capacity(facets.len());

  for facet in facets {
    let variant_ident: Ident = if facet.rust_name.is_empty() {
      parse_str(&escape_upper_camel_case(
        facet.xml_value.to_upper_camel_case(),
      ))?
    } else {
      parse_str(&escape_upper_camel_case(
        facet.rust_name.to_upper_camel_case(),
      ))?
    };
    let rename_attrs = {
      let value = &facet.xml_value;
      let aliases = alias_map.get(value);
      if let Some(aliases) = aliases {
        let alias_attrs = aliases.iter().map(|alias| quote! { alias = #alias });
        quote! {
          #[sdk(rename = #value, #(#alias_attrs),*)]
        }
      } else {
        quote! {
          #[sdk(rename = #value)]
        }
      }
    };
    let default_attr = if std::ptr::eq(*facet, default_facet) {
      quote! { #[default] }
    } else {
      quote! {}
    };

    variants.push(parse2(quote! {
      #rename_attrs
      #default_attr
      #variant_ident
    })?);
  }

  Ok(variants)
}

fn schema_item_version(schema_type: &SchemaType) -> &str {
  schema_type.version.as_deref().unwrap_or_default()
}

fn number_range_bound_tokens(value: &str, use_literal: bool) -> TokenStream {
  if use_literal
    && is_numeric_literal(value)
    && let Ok(value_tokens) = value.parse::<TokenStream>()
  {
    value_tokens
  } else {
    quote! { #value }
  }
}

fn number_range_attr(
  min: Option<&String>,
  max: Option<&String>,
  min_inclusive: bool,
  max_inclusive: bool,
) -> Option<TokenStream> {
  if !min_inclusive {
    return None;
  }
  let min = min.map(|min| number_range_bound_tokens(min, true));
  let max = max.map(|max| number_range_bound_tokens(max, true));
  Some(match (min, max, max_inclusive) {
    (Some(min), Some(max), true) => quote! { range = #min..=#max, },
    (Some(min), Some(max), false) => quote! { range = #min..#max, },
    (Some(min), None, _) => quote! { range = #min.., },
    (None, Some(max), true) => quote! { range = ..=#max, },
    (None, Some(max), false) => quote! { range = ..#max, },
    (None, None, _) => quote! {},
  })
}

fn number_range_limit_attr(name: &str, value: &str, use_literal: bool) -> TokenStream {
  let name_ident = TokenIdent::new(name, Span::call_site());
  if use_literal
    && is_numeric_literal(value)
    && let Ok(value_tokens) = value.parse::<TokenStream>()
  {
    quote! { #name_ident = #value_tokens, }
  } else {
    quote! { #name_ident = #value, }
  }
}

fn is_numeric_literal(value: &str) -> bool {
  let value = value.strip_prefix('-').unwrap_or(value);
  let mut parts = value.split('.');
  let Some(whole) = parts.next() else {
    return false;
  };
  if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit()) {
    return false;
  }
  match (parts.next(), parts.next()) {
    (None, None) => true,
    (Some(fraction), None) => {
      !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit())
    }
    _ => false,
  }
}

fn gen_attr_from_decl(attr: &FieldDecl, type_graph: &TypeContainmentGraph) -> Result<TokenStream> {
  let FieldWireDecl::Attribute {
    qname,
    list,
    read_aliases,
    empty_as_none,
  } = &attr.wire
  else {
    return Err(format!("expected attribute field, got {:?}", attr.wire).into());
  };
  let attr_name_ident: Ident = parse_str(&attr.rust_name)?;
  let type_ident = type_from_decl_ref(&attr.type_ref, type_graph)?;
  let list_attr = list.then_some(quote! { list, });
  let read_alias_attrs = read_aliases
    .iter()
    .map(|read_alias| quote! { read_alias = #read_alias, });
  let empty_as_none_attr = empty_as_none.then_some(quote! { empty_as_none, });
  let sdk_attr_attrs = quote! {
    #[sdk(attr(#list_attr #(#read_alias_attrs)* #empty_as_none_attr qname = #qname))]
  };
  let validator_attrs: Vec<TokenStream> = attr
    .validators
    .iter()
    .map(|validator| {
      let source_attr = validator
        .union_id
        .map(|_| {
          let source_id = validator.source_id;
          quote! { source = #source_id, }
        })
        .unwrap_or_default();
      let union_attr = validator
        .union_id
        .map(|union_id| quote! { union = #union_id, });
      let rule = match &validator.kind {
        ValidatorKind::Pattern { regex } => quote! {
          pattern(#source_attr #union_attr regex = #regex)
        },
        ValidatorKind::StringFormat { kind } => {
          let kind_lit = match kind {
            crate::sdk_code::codegen_ir::StringFormatKind::Token => "token",
            crate::sdk_code::codegen_ir::StringFormatKind::NcName => "ncname",
            crate::sdk_code::codegen_ir::StringFormatKind::QName => "qname",
            crate::sdk_code::codegen_ir::StringFormatKind::Uri => "uri",
            crate::sdk_code::codegen_ir::StringFormatKind::Id => "id",
          };
          quote! {
            string_format(#source_attr #union_attr kind = #kind_lit)
          }
        }
        ValidatorKind::StringLength {
          min,
          max,
          exact,
          type_name,
        } => {
          let effective_min = exact.or(*min);
          let effective_max = exact.or(*max);
          let min_attr = effective_min.map(|min| quote! { min = #min, });
          let max_attr = effective_max.map(|max| quote! { max = #max, });
          let type_name_attr = type_name
            .as_ref()
            .map(|type_name| quote! { type_name = #type_name, });
          quote! {
            string_length(#source_attr #union_attr #type_name_attr #min_attr #max_attr)
          }
        }
        ValidatorKind::NumberRange {
          min,
          max,
          min_inclusive,
          max_inclusive,
        } => {
          let use_range_attr = validator.union_id.is_none();
          let range_attr = use_range_attr
            .then(|| number_range_attr(min.as_ref(), max.as_ref(), *min_inclusive, *max_inclusive))
            .flatten();
          let use_limit_literal_bounds = validator.union_id.is_none();
          let min_attr = if range_attr.is_some() {
            None
          } else {
            min
              .as_ref()
              .map(|min| number_range_limit_attr("min", min, use_limit_literal_bounds))
          };
          let max_attr = if range_attr.is_some() {
            None
          } else {
            max
              .as_ref()
              .map(|max| number_range_limit_attr("max", max, use_limit_literal_bounds))
          };
          let min_inclusive_attr =
            if range_attr.is_some() || (validator.union_id.is_none() && *min_inclusive) {
              quote! {}
            } else {
              quote! { min_inclusive = #min_inclusive, }
            };
          let max_inclusive_attr =
            if range_attr.is_some() || (validator.union_id.is_none() && *max_inclusive) {
              quote! {}
            } else {
              quote! { max_inclusive = #max_inclusive, }
            };
          quote! {
            number_range(
              #source_attr
              #union_attr
              #range_attr
              #min_attr
              #max_attr
              #min_inclusive_attr
              #max_inclusive_attr
            )
          }
        }
        ValidatorKind::NumberType { type_name } => quote! {
          number_type(#source_attr #union_attr type_name = #type_name)
        },
        ValidatorKind::NumberSign { kind } => {
          let kind_lit = match kind {
            crate::sdk_code::codegen_ir::NumberSignKind::NonNegative => "non_negative",
            crate::sdk_code::codegen_ir::NumberSignKind::Positive => "positive",
          };
          quote! {
            number_sign(#source_attr #union_attr kind = #kind_lit)
          }
        }
        ValidatorKind::StringSet { values } => quote! {
          string_set(#source_attr #union_attr values = &[ #( #values ),* ])
        },
        ValidatorKind::Required
        | ValidatorKind::EnumRef { .. }
        | ValidatorKind::Unsupported { .. }
        | ValidatorKind::Placeholder => return quote! {},
      };
      if validator.union_id.is_some() {
        // Each union rule is a separate piece of derive metadata.
        quote! { #[sdk[#rule]] }
      } else {
        quote! { #[sdk(#rule)] }
      }
    })
    .collect();
  let property_comments_doc = if attr.docs.trim().is_empty() {
    quote! {}
  } else {
    let docs = format!(" {}", attr.docs);
    quote! { #[doc = #docs] }
  };

  Ok(match attr.cardinality {
    Cardinality::One => quote! {
      #property_comments_doc
      #sdk_attr_attrs
      #( #validator_attrs )*
      pub #attr_name_ident: #type_ident,
    },
    Cardinality::Optional => quote! {
      #property_comments_doc
      #sdk_attr_attrs
      #( #validator_attrs )*
      pub #attr_name_ident: Option<#type_ident>,
    },
    Cardinality::Many => {
      return Err(format!("attribute {} cannot have many cardinality", attr.rust_name).into());
    }
  })
}

fn type_from_decl_ref(type_ref: &TypeRefDecl, type_graph: &TypeContainmentGraph) -> Result<Type> {
  if type_ref.rust_type.contains('<') || type_ref.rust_type.contains("::") {
    if let Some(module_path) = &type_ref.module_path {
      let module_path = type_graph.rendered_module_path(module_path);
      return Ok(parse_str(&format!(
        "{module_path}::{}",
        type_ref.rust_type
      ))?);
    }

    return Ok(parse_str(&type_ref.rust_type)?);
  }

  if let Some(module_path) = &type_ref.module_path {
    let module_path = type_graph.rendered_module_path(module_path);
    Ok(parse_str(&format!(
      "{module_path}::{}",
      type_ref.rust_type.to_upper_camel_case()
    ))?)
  } else {
    Ok(parse_str(&type_ref.rust_type.to_upper_camel_case())?)
  }
}

fn is_value_like_type_ref(
  module: &SchemaModuleDecl,
  type_ref: &TypeRefDecl,
  type_graph: &TypeContainmentGraph,
) -> bool {
  if matches!(type_ref.module_path.as_deref(), Some("crate::simple_type")) {
    return true;
  }

  if module
    .enums
    .iter()
    .any(|schema_enum| schema_enum.rust_name == type_ref.rust_type)
  {
    return true;
  }

  let Some(type_key) = schema_type_key_from_ref(module, type_ref) else {
    return false;
  };

  type_graph.is_leaf_text_alias(&type_key)
}

fn is_sdk_enum_type_ref(
  module: &SchemaModuleDecl,
  type_ref: &TypeRefDecl,
  type_graph: &TypeContainmentGraph,
) -> bool {
  schema_type_key_from_ref(module, type_ref).is_some_and(|type_key| type_graph.is_enum(&type_key))
}

fn text_child_value_metadata_attrs_from_type_ref(
  module: &SchemaModuleDecl,
  type_ref: &TypeRefDecl,
  type_graph: &TypeContainmentGraph,
) -> TokenStream {
  if is_sdk_enum_type_ref(module, type_ref, type_graph) {
    return quote! { enum, };
  }

  let Some(type_key) = schema_type_key_from_ref(module, type_ref) else {
    return quote! {};
  };
  let Some(xml_content) = type_graph.leaf_text_alias_content(&type_key) else {
    return quote! {};
  };

  text_child_value_metadata_attrs_from_type_ref(module, xml_content, type_graph)
}

fn is_list_type_ref(type_ref: &TypeRefDecl) -> bool {
  type_ref.module_path.is_none() && type_ref.rust_type.starts_with("Vec<")
}

fn sdk_element_qname(qname: &str) -> String {
  schema_qname_element_name(qname).to_string()
}

fn module_type_namespace(module_name: &str) -> String {
  format!("crate::schemas::{module_name}")
}

fn schema_prefix_alias_path(module: &SchemaModuleDecl) -> Option<String> {
  let prefix = module.prefix.trim();
  if prefix.is_empty() {
    return None;
  }

  Some(format!(
    "crate::schemas::{}",
    escape_snake_case(prefix.to_snake_case())
  ))
}

fn local_type_key(module: &SchemaModuleDecl, rust_type: &str) -> String {
  format!(
    "{}::{rust_type}",
    module_type_namespace(&module.module_name),
    rust_type = rust_type.to_upper_camel_case()
  )
}

fn schema_type_key_from_ref(module: &SchemaModuleDecl, type_ref: &TypeRefDecl) -> Option<String> {
  let module_path = match type_ref.module_path.as_deref() {
    Some("crate::simple_type") => return None,
    Some(module_path) => module_path.to_string(),
    None => module_type_namespace(&module.module_name),
  };

  Some(format!(
    "{module_path}::{}",
    type_ref.rust_type.to_upper_camel_case()
  ))
}

const DIRECT_CHILD_INLINE_SIZE_LIMIT: usize = 64;
const DIRECT_CHILD_INLINE_DEPTH_LIMIT: usize = 2;
const CHOICE_CHILD_INLINE_SIZE_LIMIT: usize = 96;
const CHOICE_CHILD_INLINE_DEPTH_LIMIT: usize = 2;

fn type_graph_small_leaf_like(
  type_graph: &TypeContainmentGraph,
  target_key: &str,
  size_limit: usize,
) -> bool {
  type_graph.contains_node(target_key)
    && !type_graph.has_outgoing_edges(target_key)
    && type_graph
      .estimated_size(target_key)
      .is_some_and(|size| size <= size_limit)
}

fn direct_child_field_can_inline(
  owner_rust_name: &str,
  field: &FieldDecl,
  module: &SchemaModuleDecl,
  type_graph: &TypeContainmentGraph,
) -> bool {
  let Some(target_key) = schema_type_key_from_ref(module, &field.type_ref) else {
    return false;
  };
  let owner_key = local_type_key(module, owner_rust_name);
  if type_graph.can_reach(&target_key, &owner_key) {
    return false;
  }
  type_graph_small_leaf_like(type_graph, &target_key, DIRECT_CHILD_INLINE_SIZE_LIMIT)
    && type_graph
      .shallow_depth(&target_key)
      .is_some_and(|depth| depth <= DIRECT_CHILD_INLINE_DEPTH_LIMIT)
}

fn choice_child_variant_can_inline(
  payload: &TypeRefDecl,
  module: &SchemaModuleDecl,
  type_graph: &TypeContainmentGraph,
) -> bool {
  let Some(target_key) = schema_type_key_from_ref(module, payload) else {
    return false;
  };

  type_graph_small_leaf_like(type_graph, &target_key, CHOICE_CHILD_INLINE_SIZE_LIMIT)
    && type_graph
      .shallow_depth(&target_key)
      .is_some_and(|depth| depth <= CHOICE_CHILD_INLINE_DEPTH_LIMIT)
}

fn direct_child_field_needs_box(
  owner_rust_name: &str,
  field: &FieldDecl,
  module: &SchemaModuleDecl,
  type_graph: &TypeContainmentGraph,
  effective_cardinality: Cardinality,
) -> bool {
  match &field.wire {
    FieldWireDecl::Child { .. } => {}
    FieldWireDecl::TextChild { .. }
      if !is_value_like_type_ref(module, &field.type_ref, type_graph) => {}
    FieldWireDecl::TextChild { .. } => return false,
    _ => return false,
  }

  if matches!(effective_cardinality, Cardinality::Many) {
    return false;
  }

  // A wildcard wrapper with its own namespaces holds two variable-length
  // lists even though it has no typed child edges. Honor the inline limit.
  if matches!(effective_cardinality, Cardinality::One)
    || type_decl_for_ref(module, &field.type_ref).is_some_and(|ty| {
      ty.support.have_xmlns_fields && ty.content_model == Some(ContentModelDecl::SequenceAnyOnly)
    })
  {
    return !direct_child_field_can_inline(owner_rust_name, field, module, type_graph);
  }

  let Some(target_key) = schema_type_key_from_ref(module, &field.type_ref) else {
    return false;
  };

  if !type_graph.contains_node(&target_key) {
    return true;
  }

  if type_graph.has_outgoing_edges(&target_key) {
    return true;
  }

  let owner_key = local_type_key(module, owner_rust_name);
  type_graph.can_reach(&target_key, &owner_key)
}

fn gen_support_fields(support: &SystemSupportDecl) -> Vec<TokenStream> {
  let mut fields = Vec::new();

  if support.have_xmlns_fields {
    fields.push(quote! {
      pub xmlns: Vec<crate::common::XmlNamespace>,
    });
  }

  if support.have_mc_ignorable {
    fields.push(quote! {
      pub mc_ignorable: Option<Vec<crate::common::XmlNamespace>>,
    });
  }

  if support.have_mc_preserve_attributes {
    fields.push(quote! {
      pub mc_preserve_attributes: Option<std::boxed::Box<[u8]>>,
    });
  }

  if support.have_mc_preserve_elements {
    fields.push(quote! {
      pub mc_preserve_elements: Option<std::boxed::Box<[u8]>>,
    });
  }

  if support.have_mc_process_content {
    fields.push(quote! {
      pub mc_process_content: Option<std::boxed::Box<[u8]>>,
    });
  }

  if support.have_mc_must_understand {
    fields.push(quote! {
      pub mc_must_understand: Option<Vec<crate::common::XmlNamespace>>,
    });
  }

  fields
}

fn choice_metadata_qname(qname: &str) -> String {
  schema_qname_element_name(qname).to_string()
}

fn choice_sequence_child_metadata_tokens(
  field: &FieldDecl,
  variant_ident: Option<&Ident>,
  include_option_field: bool,
  module: &SchemaModuleDecl,
  type_graph: &TypeContainmentGraph,
) -> Result<Option<TokenStream>> {
  let variant_attr = variant_ident.map(|variant_ident| quote! { variant = #variant_ident, });
  let option_field_name = include_option_field.then(|| {
    let ident: Result<Ident> = parse_str(&field.rust_name).map_err(Into::into);
    ident
  });
  let option_field_name = option_field_name.transpose()?;
  let option_field_attr = option_field_name
    .as_ref()
    .map(|field_name| quote! { option_field = #field_name, });

  Ok(match &field.wire {
    FieldWireDecl::Child { qname } => {
      let qname = choice_metadata_qname(qname);
      if empty_leaf_marker_doc_for_ref(module, &field.type_ref, type_graph).is_some() {
        Some(quote! { empty_child(#variant_attr #option_field_attr qname = #qname) })
      } else if is_any_children_alias_type_ref(module, &field.type_ref, type_graph) {
        Some(quote! { any_child(#variant_attr #option_field_attr qname = #qname) })
      } else {
        Some(quote! { child(#variant_attr #option_field_attr qname = #qname) })
      }
    }
    FieldWireDecl::TextChild { qname } => {
      let metadata_attrs =
        text_child_value_metadata_attrs_from_type_ref(module, &field.type_ref, type_graph);
      let qname = choice_metadata_qname(qname);
      Some(quote! { text_child(#variant_attr #option_field_attr #metadata_attrs qname = #qname) })
    }
    _ => None,
  })
}

fn field_storage_type(cardinality: Cardinality, ty: impl quote::ToTokens) -> TokenStream {
  match cardinality {
    Cardinality::One => quote! { #ty },
    Cardinality::Optional => quote! { Option<#ty> },
    Cardinality::Many => quote! { Vec<#ty> },
  }
}

fn gen_content_field(
  field: &FieldDecl,
  owner: &TypeDecl,
  module: &SchemaModuleDecl,
  type_graph: &TypeContainmentGraph,
  choices: &HashMap<&str, GeneratedChoice>,
) -> Result<TokenStream> {
  let field_name_ident: Ident = parse_str(&field.rust_name)?;
  let field_type = type_from_decl_ref(&field.type_ref, type_graph)?;
  if matches!(field.wire, FieldWireDecl::Choice) {
    let choice = choices
      .get(field.type_ref.rust_type.as_str())
      .ok_or_else(|| {
        format!(
          "missing choice {} for field {}.{}",
          field.type_ref.rust_type, owner.rust_name, field.rust_name
        )
      })?;
    let attribute = &choice.attribute;
    let ty = field_storage_type(field.cardinality, field_type);
    return Ok(quote! {
      #attribute
      pub #field_name_ident: #ty,
    });
  }
  if matches!(field.wire, FieldWireDecl::Any) {
    let doc = field.docs.as_str();
    let ty = field_storage_type(field.cardinality, field_type);
    return Ok(quote! {
      #[doc = #doc]
      #[sdk(any)]
      pub #field_name_ident: #ty,
    });
  }

  let owner_rust_name = &owner.rust_name;
  let empty_leaf_marker_doc = empty_leaf_marker_doc_for_ref(module, &field.type_ref, type_graph);
  let property_comments_owned = empty_leaf_marker_doc
    .and_then(meaningful_doc_text)
    .or_else(|| meaningful_doc_text(&field.docs))
    .unwrap_or_else(|| " _".to_string());
  let property_comments = property_comments_owned.as_str();
  let is_any_children_alias = is_any_children_alias_type_ref(module, &field.type_ref, type_graph);
  let sdk_field_attrs = match &field.wire {
    FieldWireDecl::Child { qname } if empty_leaf_marker_doc.is_some() => {
      let qname = sdk_element_qname(qname);
      quote! { #[sdk(empty_child(qname = #qname))] }
    }
    FieldWireDecl::Child { qname } if is_any_children_alias => {
      let qname = sdk_element_qname(qname);
      quote! { #[sdk(any_child(qname = #qname))] }
    }
    FieldWireDecl::Child { qname } if qname == "mc:AlternateContent" => {
      let qname = sdk_element_qname(qname);
      let children = owner
        .support
        .alternate_content_children
        .get(&field.rust_name)
        .ok_or_else(|| {
          format!(
            "static MCE field {owner_rust_name}.{} must declare children",
            field.rust_name
          )
        })?
        .iter()
        .map(|child| parse_str::<Ident>(child))
        .collect::<syn::Result<Vec<_>>>()?;
      quote! { #[sdk(mce(qname = #qname, children = [#(#children),*]))] }
    }
    FieldWireDecl::Child { qname } => {
      let qname = sdk_element_qname(qname);
      if type_decl_for_ref(module, &field.type_ref)
        .is_some_and(|ty| ty.kind == TypeKind::HelperStruct)
      {
        quote! { #[sdk(sequence(qname = #qname))] }
      } else {
        quote! { #[sdk(child(qname = #qname))] }
      }
    }
    FieldWireDecl::TextChild { qname } => {
      let list_attr = is_list_type_ref(&field.type_ref).then_some(quote! { list, });
      let qname = sdk_element_qname(qname);
      quote! { #[sdk(text_child(#list_attr qname = #qname))] }
    }
    _ => return Err(format!("expected direct child field, got {:?}", field.wire).into()),
  };

  let field_type = if empty_leaf_marker_doc.is_some() {
    parse_str("()")?
  } else {
    field_type
  };
  let effective_cardinality = if owner.content_model == Some(ContentModelDecl::OneAllDirectChildren)
    && field.cardinality != Cardinality::Many
  {
    Cardinality::Optional
  } else {
    field.cardinality
  };

  let can_box =
    empty_leaf_marker_doc.is_none() && !is_any_children_alias && !is_list_type_ref(&field.type_ref);
  let needs_box = can_box
    && direct_child_field_needs_box(
      owner_rust_name,
      field,
      module,
      type_graph,
      effective_cardinality,
    );
  let requested = owner.support.boxed_children.contains(&field.rust_name);
  if requested && (!can_box || needs_box) {
    return Err(
      format!(
        "BoxedChildren no longer changes storage for {owner_rust_name}.{}",
        field.rust_name
      )
      .into(),
    );
  }
  let wrap_box = needs_box || requested;

  let ty = if wrap_box && effective_cardinality != Cardinality::Many {
    field_storage_type(
      effective_cardinality,
      quote! { std::boxed::Box<#field_type> },
    )
  } else {
    field_storage_type(effective_cardinality, field_type)
  };
  Ok(quote! {
    #[doc = #property_comments]
    #sdk_field_attrs
    pub #field_name_ident: #ty,
  })
}

fn gen_any_only_field(ty: &TypeDecl) -> Result<TokenStream> {
  let field = ty
    .fields()
    .find(|field| matches!(field.wire, FieldWireDecl::Any))
    .ok_or_else(|| format!("type {} missing IR any field", ty.rust_name))?;
  let field_type = field_storage_type(field.cardinality, quote! { std::boxed::Box<[u8]> });
  Ok(quote! {
    #[sdk(any)]
    pub xml_children: #field_type,
  })
}

pub(super) fn sequence_leaves<'a>(
  children: &'a [ResolvedCompositeChild<'a>],
) -> Vec<&'a ResolvedCompositeChild<'a>> {
  fn collect<'a>(
    children: &'a [ResolvedCompositeChild<'a>],
    out: &mut Vec<&'a ResolvedCompositeChild<'a>>,
  ) {
    for child in children {
      match child.kind {
        SchemaTypeChildKind::Child | SchemaTypeChildKind::TextChild | SchemaTypeChildKind::Any => {
          out.push(child)
        }
        SchemaTypeChildKind::Choice | SchemaTypeChildKind::Sequence => {
          collect(&child.children, out)
        }
      }
    }
  }
  let mut out = Vec::new();
  collect(children, &mut out);
  out
}

fn can_alias_leaf_text_wrapper_decl(type_decl: &TypeDecl, attr_fields: &[&FieldDecl]) -> bool {
  type_decl.kind == TypeKind::LeafTextAlias
    && attr_fields.is_empty()
    && !type_decl.support.have_xmlns_fields
    && !type_decl.support.has_mce_attributes()
    && !type_decl.support.has_xml_header
}

fn can_alias_any_children_wrapper_decl(type_decl: &TypeDecl, attr_fields: &[&FieldDecl]) -> bool {
  if type_decl.kind != TypeKind::ElementStruct
    || type_decl.content_model != Some(ContentModelDecl::SequenceAnyOnly)
    || !attr_fields.is_empty()
    || type_decl.xml_content.is_some()
    || type_decl.support.have_xmlns_fields
    || type_decl.support.has_extra_support_fields()
    || type_decl.support.has_xml_header
  {
    return false;
  }

  let [MemberDecl::Field(field)] = type_decl.members.as_slice() else {
    return false;
  };

  matches!(field.wire, FieldWireDecl::Any)
    && field.cardinality == Cardinality::Many
    && field.type_ref.module_path.is_none()
    && field.type_ref.rust_type == "std::boxed::Box<[u8]>"
}

fn should_emit_schema_type_decl(type_decl: &TypeDecl) -> bool {
  !type_decl.is_abstract
    || (type_decl.kind == TypeKind::ElementStruct
      && type_decl.element_kind == Some(ElementKind::LeafText)
      && type_decl.xml_content.is_some()
      && type_decl.support.has_mce_attributes())
}

fn is_any_children_alias_type_ref(
  module: &SchemaModuleDecl,
  type_ref: &TypeRefDecl,
  type_graph: &TypeContainmentGraph,
) -> bool {
  schema_type_key_from_ref(module, type_ref)
    .as_deref()
    .is_some_and(|key| type_graph.is_any_children_alias(key))
}

fn omitted_abstract_helper_type_names(ir: &SchemaModuleDecl) -> HashSet<&str> {
  let helper_type_names: HashSet<&str> = ir
    .types
    .iter()
    .filter(|type_decl| {
      matches!(
        type_decl.kind,
        TypeKind::ChoiceEnum | TypeKind::HelperStruct
      )
    })
    .map(|type_decl| type_decl.rust_name.as_str())
    .collect();

  ir.types
    .iter()
    .filter(|type_decl| type_decl.is_abstract)
    .flat_map(|type_decl| &type_decl.members)
    .filter_map(|member| match member {
      MemberDecl::Field(field) if field.type_ref.module_path.is_none() => {
        Some(field.type_ref.rust_type.as_str())
      }
      _ => None,
    })
    .filter(|rust_type| helper_type_names.contains(rust_type))
    .collect()
}

fn choice_child_display_name<'a>(child: &'a ResolvedOneSequenceChild<'a>) -> &'a str {
  if child.name.is_empty() {
    child.field_name.as_ref()
  } else {
    schema_qname_element_name(child.name)
  }
}

fn child_kind_for_schema_type(schema_type: &SchemaType) -> SchemaTypeChildKind {
  if schema_type.base_class == "OpenXmlLeafTextElement"
    && schema_type.attributes.is_empty()
    && !schema_type.have_xmlns_fields
    && !schema_type.have_mc_ignorable
    && !schema_type.have_mc_preserve_attributes
    && !schema_type.have_mc_preserve_elements
    && !schema_type.have_mc_process_content
    && !schema_type.have_mc_must_understand
  {
    SchemaTypeChildKind::TextChild
  } else {
    SchemaTypeChildKind::Child
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn helper_pruning_follows_identifiers_from_public_types() {
    let roots = [quote! {
      #[doc = "UnusedChoice1"]
      pub struct Root(Option<ActiveChoice1>);
    }];
    let mut helpers = vec![
      GeneratedHelper {
        name: "UnusedChoice1",
        optional: true,
        tokens: quote! { enum UnusedChoice1 { Again(Box<UnusedChoice1>) } },
      },
      GeneratedHelper {
        name: "ActiveChoice1",
        optional: true,
        tokens: quote! { enum ActiveChoice1 { Next(Box<InnerSequence2>) } },
      },
      GeneratedHelper {
        name: "InnerSequence2",
        optional: true,
        tokens: quote! { struct InnerSequence2; },
      },
      GeneratedHelper {
        name: "Named",
        optional: false,
        tokens: quote! { struct Named; },
      },
    ];
    retain_referenced_helpers(&roots, &mut helpers);
    assert_eq!(
      helpers.iter().map(|h| h.name).collect::<Vec<_>>(),
      ["ActiveChoice1", "InnerSequence2", "Named"]
    );
  }
  use crate::model::context::Context;
  use crate::model::schemas::{gen_namespaces, gen_schemas};
  use crate::model::types::{SchemaTypeApiKind, SchemaTypeCompositeKind, SchemaTypeKind};
  use crate::sdk_code::codegen_ir::SchemaModuleDecl;
  use crate::sdk_code::codegen_ir_builder::build_codegen_ir;

  #[test]
  fn schema_enum_empty_xml_value_keeps_explicit_rename() {
    let facet = crate::sdk_code::codegen_ir::EnumVariantDecl {
      rust_name: "Empty".to_string(),
      xml_value: String::new(),
      ..Default::default()
    };
    let variants = gen_schema_enum_decl_variants(&[&facet], &facet, &HashMap::new()).unwrap();
    let generated = quote! { #(#variants)* }.to_string();

    assert!(generated.contains("sdk (rename = \"\")"), "{generated}");
  }

  #[test]
  fn lowers_empty_leaf_marker_choice_variants_to_unit_variants() {
    let schema =
      workspace_schema("schemas_openxmlformats_org_office_document_2006_doc_props_v_types");
    let generated = gen_schema_from_ir(schema).unwrap().to_string();

    assert!(generated.contains("empty_child (variant = VtEmpty , qname = \"vt:empty\")"));
    assert!(generated.contains("empty_child (variant = VtNull , qname = \"vt:null\")"));
    assert!(generated.contains("text_child (variant = VtInt32 , qname = \"vt:i4\")"));
    assert!(generated.contains("text_child (variant = VtUnsignedInt32 , qname = \"vt:ui4\")"));
    assert!(generated.contains("text_child (variant = VtBlob , qname = \"vt:blob\")"));
    assert!(generated.contains("text_child (variant = Vtlpstr , qname = \"vt:lpstr\")"));
    assert!(!generated.contains("simple_type ="));
    assert!(generated.contains("VtEmpty ,"));
    assert!(generated.contains("VtNull ,"));
    assert!(!generated.contains("pub struct VtEmpty"));
    assert!(!generated.contains("pub struct VtNull"));
    assert!(!generated.contains("VtEmpty (std :: boxed :: Box < VtEmpty >)"));
    assert!(!generated.contains("VtNull (std :: boxed :: Box < VtNull >)"));
  }

  #[test]
  fn marks_choice_text_child_schema_enums() {
    let schema = workspace_schema("schemas_microsoft_com_office_excel");
    let generated = gen_schema_from_ir(schema).unwrap().to_string();

    assert!(
      generated.contains("text_child (variant = AutoFill , enum , qname = \"xvml:AutoFill\")")
    );
    assert!(generated.contains("text_child (variant = Anchor , qname = \"xvml:Anchor\")"));
    assert!(!generated.contains("simple_type ="));
  }

  #[test]
  fn lowers_openxml_empty_element_fields_to_unit_fields() {
    let generated =
      render_workspace_schema("schemas_microsoft_com_office_drawing_2013_main_command");

    assert!(generated.contains("# [sdk (empty_child (qname = \"oac:fill\"))]"));
    assert!(generated.contains("pub fill_empty : Option < () >"));
    assert!(!generated.contains("pub struct FillEmpty"));
    assert!(!generated.contains("pub fill_empty : Option < FillEmpty >"));
  }

  #[test]
  fn lowers_empty_type_derived_choice_variants_to_unit_variants() {
    let schema = workspace_schema("schemas_microsoft_com_office_word_2010_wordml");
    let generated = gen_schema_from_ir(schema).unwrap().to_string();

    assert!(generated.contains("empty_child (variant = NoFillEmpty , qname = \"w14:noFill\")"));
    assert!(generated.contains("NoFillEmpty ,"));
    assert!(!generated.contains("pub struct NoFillEmpty"));
    assert!(!generated.contains("NoFillEmpty (std :: boxed :: Box < NoFillEmpty >)"));
  }

  #[test]
  fn omits_abstract_empty_base_types_without_element_name() {
    let generated = render_workspace_schema("schemas_microsoft_com_office_powerpoint_2022_08_main");

    assert!(!generated.contains("pub struct EmptyType"));
    assert!(generated.contains("empty_child (variant = AddEmpty , qname = \"p228:add\")"));
    assert!(generated.contains("AddEmpty ,"));
  }

  #[test]
  fn omits_abstract_schema_base_structs_but_keeps_derived_support_fields() {
    let schema = workspace_schema("schemas_openxmlformats_org_drawingml_2006_main");
    let generated = gen_schema_from_ir(schema).unwrap().to_string();

    assert!(!generated.contains("pub struct StyleMatrixReferenceType"));
    assert!(!generated.contains("pub enum StyleMatrixReferenceTypeChoice"));
    assert!(generated.contains("pub struct FillReference"));
    assert!(generated.contains("pub xmlns : Vec < crate :: common :: XmlNamespace >"));
  }

  #[test]
  fn keeps_xsd_unit_aliases_without_emitting_simple_type_metadata() {
    let drawing =
      render_workspace_schema("schemas_microsoft_com_office_word_2010_wordprocessing_drawing");
    assert!(drawing.contains(
      "pub type PercentagePositionHeightOffset = crate :: simple_type :: DrawingmlPercentageValue"
    ));
    assert!(drawing.contains("text_child (qname = \"wp14:pctWidth\")"));
    assert!(!drawing.contains("simple_type ="));

    let math = render_workspace_schema("schemas_openxmlformats_org_office_document_2006_math");
    assert!(math.contains("pub val : crate :: simple_type :: TwipsMeasureValue"));
    assert!(!math.contains("simple_type ="));
  }

  fn workspace_model() -> &'static crate::model::Model {
    static MODEL: std::sync::OnceLock<crate::model::Model> = std::sync::OnceLock::new();
    MODEL.get_or_init(|| crate::model::load(crate::workspace()).expect("workspace model"))
  }

  fn workspace_schema(module: &str) -> &'static SchemaModuleDecl {
    workspace_model()
      .schemas
      .iter()
      .find(|ir| ir.module_name == module)
      .expect("schema module")
  }

  fn load_workspace_codegen_inputs() -> (&'static [Schema], CodegenContext<'static>) {
    use crate::model::types::Namespace;
    static INPUTS: std::sync::OnceLock<(Vec<Schema>, Vec<Namespace>)> = std::sync::OnceLock::new();
    let (schemas, namespaces) = INPUTS.get_or_init(|| {
      let context = Context::new(&crate::workspace().join("data")).expect("context");
      (
        gen_schemas(&context).unwrap(),
        gen_namespaces(context.namespaces),
      )
    });
    (
      schemas,
      CodegenContext::new_with_namespaces(schemas, namespaces),
    )
  }

  #[test]
  fn mce_element_version_overrides_are_exact_and_source_backed() {
    let (schemas, context) = load_workspace_codegen_inputs();
    let mut actual_count = 0usize;
    let mut expected_count = 0usize;
    for schema in schemas {
      let ir = build_codegen_ir(schema, &context).unwrap();
      let expected = schema
        .types
        .iter()
        .filter(|ty| ty.api_kind != SchemaTypeApiKind::LeafTextWrapper)
        .filter(|ty| context.element_version_override(ty).is_some())
        .map(|ty| ty.class_name.as_str())
        .collect::<HashSet<_>>();
      let actual = ir
        .types
        .iter()
        .filter(|ty| ty.support.element_version_override.is_some())
        .map(|ty| {
          assert_eq!(ty.kind, TypeKind::ElementStruct);
          ty.rust_name.as_str()
        })
        .collect::<HashSet<_>>();
      assert_eq!(actual, expected, "{}", schema.target_namespace);
      actual_count += actual.len();
      expected_count += expected.len();
      for ty in &ir.types {
        if let Some(version) = &ty.support.element_version_override {
          assert_eq!(ty.version.as_deref(), Some(version.as_str()));
        }
      }
    }
    assert_eq!(actual_count, expected_count);
    assert_eq!(actual_count, 22);
  }

  fn render_workspace_schema(module_name: &str) -> String {
    static GRAPH: std::sync::OnceLock<TypeContainmentGraph> = std::sync::OnceLock::new();
    let graph = GRAPH.get_or_init(|| {
      TypeContainmentGraph::from_modules(&workspace_model().schemas.iter().collect::<Vec<_>>())
    });
    gen_schema_from_ir_with_type_graph(workspace_schema(module_name), graph)
      .expect("render schema")
      .to_string()
  }

  #[test]
  fn generates_slide_moniker_list_as_flat_sequence_with_any_tail() {
    let schema = SchemaModuleDecl {
      module_name: "schemas_microsoft_com_office_powerpoint_2013_main_command".to_string(),
      target_namespace: "http://schemas.microsoft.com/office/powerpoint/2013/main/command"
        .to_string(),
      prefix: "pc".to_string(),
      typed_namespace: "Test.Command".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "CSlideMoniker".to_string(),
          xml_qname: Some("pc:CT_CSlideMoniker/pc:cSldMk".to_string()),
          version: Some("Office2013".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "SlideMoniker".to_string(),
          xml_qname: Some("pc:CT_SlideMoniker/pc:sldMk".to_string()),
          version: Some("Office2013".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "SlideMonikerList".to_string(),
          xml_qname: Some("pc:CT_SlideMonikerList/pc:sldMkLst".to_string()),
          version: Some("Office2013".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Composite),
          content_model: Some(ContentModelDecl::OneSequenceFlatten),
          estimated_size: 0,
          members: vec![
            MemberDecl::Field(FieldDecl {
              rust_name: "c_sld_moniker".to_string(),
              docs: " _".to_string(),
              version: "Office2013".to_string(),
              wire: FieldWireDecl::Child {
                qname: "pc:cSldMk".to_string(),
              },
              cardinality: Cardinality::Optional,
              type_ref: TypeRefDecl {
                rust_type: "CSlideMoniker".to_string(),
                module_path: None,
              },
              validators: vec![],
            }),
            MemberDecl::Field(FieldDecl {
              rust_name: "sld_moniker".to_string(),
              docs: " _".to_string(),
              version: "Office2013".to_string(),
              wire: FieldWireDecl::Child {
                qname: "pc:sldMk".to_string(),
              },
              cardinality: Cardinality::Optional,
              type_ref: TypeRefDecl {
                rust_type: "SlideMoniker".to_string(),
                module_path: None,
              },
              validators: vec![],
            }),
            MemberDecl::Field(FieldDecl {
              rust_name: "unknown_xml".to_string(),
              docs: " _".to_string(),
              version: "Office2013".to_string(),
              wire: FieldWireDecl::Any,
              cardinality: Cardinality::Many,
              type_ref: TypeRefDecl {
                rust_type: "std::boxed::Box<[u8]>".to_string(),
                module_path: None,
              },
              validators: vec![],
            }),
          ],
          ..Default::default()
        },
      ],
      ..Default::default()
    };
    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    let slide_moniker_list = schema
      .types
      .iter()
      .find(|item| item.rust_name == "SlideMonikerList")
      .unwrap();
    assert_eq!(
      slide_moniker_list.content_model,
      Some(ContentModelDecl::OneSequenceFlatten)
    );
    assert!(generated.contains("pub c_sld_moniker :"));
    assert!(generated.contains("pub sld_moniker :"));
    assert!(generated.contains("pub unknown_xml : Vec < std :: boxed :: Box < [u8] > >"));
  }

  #[test]
  fn any_only_fields_preserve_ir_cardinality() {
    for (cardinality, expected) in [
      (Cardinality::One, "std :: boxed :: Box < [u8] >"),
      (
        Cardinality::Optional,
        "Option < std :: boxed :: Box < [u8] > >",
      ),
      (Cardinality::Many, "Vec < std :: boxed :: Box < [u8] > >"),
    ] {
      for element_kind in [ElementKind::Composite, ElementKind::Derived] {
        let schema = SchemaModuleDecl {
          module_name: "test_module".to_string(),
          prefix: "t".to_string(),
          target_namespace: "urn:test".to_string(),
          types: vec![
            TypeDecl {
              rust_name: "Base".to_string(),
              kind: TypeKind::ElementStruct,
              element_kind: Some(ElementKind::Composite),
              ..Default::default()
            },
            TypeDecl {
              rust_name: "AnyHolder".to_string(),
              xml_qname: Some("t:CT_Any/t:any".to_string()),
              kind: TypeKind::ElementStruct,
              element_kind: Some(element_kind),
              base_rust_name: Some("Base".to_string()),
              content_model: Some(ContentModelDecl::SequenceAnyOnly),
              support: SystemSupportDecl {
                have_xmlns_fields: true,
                ..Default::default()
              },
              members: vec![MemberDecl::Field(FieldDecl {
                rust_name: "unknown_xml".to_string(),
                wire: FieldWireDecl::Any,
                cardinality,
                type_ref: TypeRefDecl {
                  rust_type: "std::boxed::Box<[u8]>".to_string(),
                  module_path: None,
                },
                ..Default::default()
              })],
              ..Default::default()
            },
          ],
          ..Default::default()
        };
        let generated = gen_schema_from_ir(&schema).unwrap().to_string();
        assert!(
          generated.contains(&format!("pub xml_children : {expected} ,")),
          "{element_kind:?} {cardinality:?}: {generated}"
        );
      }
    }
  }

  #[test]
  fn generates_any_only_choice_without_boxed_string_payload() {
    let schema = workspace_schema("schemas_microsoft_com_office_2006_metadata_content_type");
    let generated = gen_schema_from_ir(schema).unwrap().to_string();

    assert!(
      generated.contains("# [sdk (any)] pub xml_children : Vec < std :: boxed :: Box < [u8] > >")
    );
    assert!(!generated.contains("pub enum ContentTypeSchemaChoice"));
    assert!(!generated.contains("UnknownXml (String)"));
    assert!(!generated.contains("UnknownXml (std :: boxed :: Box < String >)"));
  }

  #[test]
  fn keeps_multi_field_sequence_helper_variants() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Second".to_string(),
          xml_qname: Some("t:CT_Second/t:second".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(
            crate::sdk_code::codegen_ir::VariantDecl {
              rust_name: "Sequence1".to_string(),
              docs: " Sequence of t:first, t:second".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Sequence {
                qnames: vec![
                  "t:CT_First/t:first".to_string(),
                  "t:CT_Second/t:second".to_string(),
                ],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoiceSequence1".to_string(),
                module_path: None,
              },
            },
          )],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoiceSequence1".to_string(),
          kind: TypeKind::HelperStruct,
          estimated_size: 0,
          members: vec![
            MemberDecl::Field(FieldDecl {
              rust_name: "first".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: FieldWireDecl::Child {
                qname: "t:CT_First/t:first".to_string(),
              },
              cardinality: Cardinality::Optional,
              type_ref: TypeRefDecl {
                rust_type: "First".to_string(),
                module_path: None,
              },
              validators: vec![],
            }),
            MemberDecl::Field(FieldDecl {
              rust_name: "second".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: FieldWireDecl::Child {
                qname: "t:CT_Second/t:second".to_string(),
              },
              cardinality: Cardinality::Optional,
              type_ref: TypeRefDecl {
                rust_type: "Second".to_string(),
                module_path: None,
              },
              validators: vec![],
            }),
          ],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("Sequence (std :: boxed :: Box < HolderChoiceSequence >)"));
    assert!(generated.contains("pub struct HolderChoiceSequence"));
  }

  #[test]
  fn collapses_single_field_sequence_variant_into_direct_child_variant_at_render_time() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(VariantDecl {
            rust_name: "EgThing".to_string(),
            docs: " Sequence of t:first".to_string(),
            version: String::new(),
            wire: crate::sdk_code::codegen_ir::VariantWireDecl::Sequence {
              qnames: vec!["t:CT_First/t:first".to_string()],
            },
            payload: TypeRefDecl {
              rust_type: "HolderChoiceSequence1".to_string(),
              module_path: None,
            },
          })],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoiceSequence1".to_string(),
          kind: TypeKind::HelperStruct,
          estimated_size: 0,
          members: vec![MemberDecl::Field(FieldDecl {
            rust_name: "first".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: FieldWireDecl::Child {
              qname: "t:CT_First/t:first".to_string(),
            },
            cardinality: Cardinality::Optional,
            type_ref: TypeRefDecl {
              rust_type: "First".to_string(),
              module_path: None,
            },
            validators: vec![],
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("EgThing (std :: boxed :: Box < First >)"));
    assert!(!generated.contains("# [sdk (sequence)] EgThing {"));
  }

  #[test]
  fn keeps_small_sequence_helper_variants_with_text_child() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "Formula".to_string(),
          xml_qname: Some("t:CT_Formula/t:f".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(
            crate::sdk_code::codegen_ir::VariantDecl {
              rust_name: "Sequence1".to_string(),
              docs: " Sequence of t:f, t:v".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Sequence {
                qnames: vec!["t:CT_Formula/t:f".to_string(), "xsd:string/t:v".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoiceSequence1".to_string(),
                module_path: None,
              },
            },
          )],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoiceSequence1".to_string(),
          kind: TypeKind::HelperStruct,
          estimated_size: 0,
          members: vec![
            MemberDecl::Field(FieldDecl {
              rust_name: "formula".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: FieldWireDecl::Child {
                qname: "t:CT_Formula/t:f".to_string(),
              },
              cardinality: Cardinality::One,
              type_ref: TypeRefDecl {
                rust_type: "Formula".to_string(),
                module_path: None,
              },
              validators: vec![],
            }),
            MemberDecl::Field(FieldDecl {
              rust_name: "value".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: FieldWireDecl::TextChild {
                qname: "xsd:string/t:v".to_string(),
              },
              cardinality: Cardinality::Optional,
              type_ref: TypeRefDecl {
                rust_type: "StringValue".to_string(),
                module_path: Some("crate::simple_type".to_string()),
              },
              validators: vec![],
            }),
          ],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("Sequence (std :: boxed :: Box < HolderChoiceSequence >)"));
    assert!(generated.contains("pub struct HolderChoiceSequence"));
    assert!(!generated.contains("Sequence { formula"));
  }

  #[test]
  fn inlines_nested_choice_helper_variants() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Second".to_string(),
          xml_qname: Some("t:CT_Second/t:second".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(VariantDecl {
            rust_name: "Choice1".to_string(),
            docs: " Choice wrapper".to_string(),
            version: String::new(),
            wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
              qnames: vec!["wrapper".to_string()],
            },
            payload: TypeRefDecl {
              rust_type: "HolderChoice1".to_string(),
              module_path: None,
            },
          })],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice1".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TFirst".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_First/t:first".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "First".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "TSecond".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_Second/t:second".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "Second".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("pub enum HolderChoice"));
    assert!(generated.contains("TFirst (First)"));
    assert!(generated.contains("TSecond (Second)"));
    assert!(!generated.contains("# [sdk (choice)] Choice1"));
    assert!(!generated.contains("pub enum HolderChoice1"));
  }

  #[test]
  fn keeps_nested_choice_helper_when_non_inline_reference_remains() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Second".to_string(),
          xml_qname: Some("t:CT_Second/t:second".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TFirst".to_string(),
              docs: " Direct child".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_First/t:first".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "First".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice1".to_string(),
              docs: " Choice wrapper".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["wrapper".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoice1".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice1".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TFirst".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_First/t:first".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "First".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "TSecond".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_Second/t:second".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "Second".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("pub enum HolderChoice"));
    assert!(generated.contains("Choice (HolderChoice2)"));
  }

  #[test]
  fn keeps_pure_choice_wrapper_variants_nested() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Second".to_string(),
          xml_qname: Some("t:CT_Second/t:second".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Third".to_string(),
          xml_qname: Some("t:CT_Third/t:third".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice1".to_string(),
              docs: " Wrapper 1".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["wrapper1".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoice1".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice2".to_string(),
              docs: " Wrapper 2".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["wrapper2".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoice2".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice1".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TFirst".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_First/t:first".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "First".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Sequence1".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Sequence {
                qnames: vec!["t:CT_Second/t:second".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoiceSequence1".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice2".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(VariantDecl {
            rust_name: "TThird".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
              qnames: vec!["t:CT_Third/t:third".to_string()],
            },
            payload: TypeRefDecl {
              rust_type: "Third".to_string(),
              module_path: None,
            },
          })],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoiceSequence1".to_string(),
          kind: TypeKind::HelperStruct,
          estimated_size: 0,
          members: vec![MemberDecl::Field(FieldDecl {
            rust_name: "second".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: FieldWireDecl::Child {
              qname: "t:CT_Second/t:second".to_string(),
            },
            cardinality: Cardinality::One,
            type_ref: TypeRefDecl {
              rust_type: "Second".to_string(),
              module_path: None,
            },
            validators: vec![],
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("pub enum HolderChoice"));
    assert!(generated.contains("Choice1 (HolderChoice2)"));
    assert!(generated.contains("Second (std :: boxed :: Box < Second >)"));
  }

  #[test]
  fn keeps_pure_choice_wrapper_when_helper_variants_collide() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice1".to_string(),
              docs: " Wrapper 1".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["wrapper1".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoice1".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice2".to_string(),
              docs: " Wrapper 2".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["wrapper2".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoice2".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice1".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(VariantDecl {
            rust_name: "TFirst".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
              qnames: vec!["t:CT_First/t:first".to_string()],
            },
            payload: TypeRefDecl {
              rust_type: "First".to_string(),
              module_path: None,
            },
          })],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice2".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(VariantDecl {
            rust_name: "TFirst".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
              qnames: vec!["t:CT_First/t:first".to_string()],
            },
            payload: TypeRefDecl {
              rust_type: "First".to_string(),
              module_path: None,
            },
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("pub enum HolderChoice2"));
    assert!(generated.contains("pub enum HolderChoice3"));
    assert!(generated.contains("Choice1 (HolderChoice2)"));
    assert!(generated.contains("Choice2 (HolderChoice3)"));
  }

  #[test]
  fn keeps_pure_choice_wrapper_payload_helpers_without_render_flattening() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Second".to_string(),
          xml_qname: Some("t:CT_Second/t:second".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice1".to_string(),
              docs: " Wrapper 1".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["wrapper1".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoice1".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice2".to_string(),
              docs: " Wrapper 2".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["wrapper2".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoice2".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice1".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(VariantDecl {
            rust_name: "TFirst".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
              qnames: vec!["t:CT_First/t:first".to_string()],
            },
            payload: TypeRefDecl {
              rust_type: "First".to_string(),
              module_path: None,
            },
          })],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice2".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(VariantDecl {
            rust_name: "TSecond".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
              qnames: vec!["t:CT_Second/t:second".to_string()],
            },
            payload: TypeRefDecl {
              rust_type: "Second".to_string(),
              module_path: None,
            },
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("pub enum HolderChoice"));
    assert!(generated.contains("Choice1 (HolderChoice2)"));
    assert!(generated.contains("Choice2 (HolderChoice3)"));
  }

  #[test]
  fn keeps_anonymous_choice_wrapper_even_when_parent_variant_name_matches_nested_choice() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "AltChunk".to_string(),
          xml_qname: Some("t:CT_AltChunk/t:altChunk".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "ProofErr".to_string(),
          xml_qname: Some("t:CT_ProofErr/t:proofErr".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "PermStart".to_string(),
          xml_qname: Some("t:CT_PermStart/t:permStart".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "RootChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "WAltChunk".to_string(),
              docs: " Direct".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_AltChunk/t:altChunk".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "AltChunk".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice2".to_string(),
              docs: " Wrapper".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["wrapper".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "RootChoice1".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "RootChoice1".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice1".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_ProofErr/t:proofErr".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "RootChoice2".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice2".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_PermStart/t:permStart".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "PermStart".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "RootChoice2".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(VariantDecl {
            rust_name: "WProofErr".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
              qnames: vec!["t:CT_ProofErr/t:proofErr".to_string()],
            },
            payload: TypeRefDecl {
              rust_type: "ProofErr".to_string(),
              module_path: None,
            },
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("pub enum RootChoice"));
    assert!(generated.contains("Choice (RootChoice2)"));
  }

  #[test]
  fn emits_choice_dispatch_marker_for_specific_choice_fields() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Second".to_string(),
          xml_qname: Some("t:CT_Second/t:second".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TFirst".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: VariantWireDecl::Child {
                qnames: vec!["t:CT_First/t:first".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "First".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "TSecond".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: VariantWireDecl::Sequence {
                qnames: vec!["t:CT_Second/t:second".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "Second".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Holder".to_string(),
          xml_qname: Some("t:CT_Holder/t:holder".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Composite),
          estimated_size: 0,
          members: vec![MemberDecl::Field(FieldDecl {
            rust_name: "holder_choice".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: FieldWireDecl::Choice,
            cardinality: Cardinality::Optional,
            type_ref: TypeRefDecl {
              rust_type: "HolderChoice".to_string(),
              module_path: None,
            },
            validators: vec![],
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("child (variant = TFirst"));
    assert!(generated.contains("qname = \"t:first\""));
  }

  #[test]
  fn includes_versioned_choice_qnames_in_parent_field_metadata() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "AlwaysHere".to_string(),
          xml_qname: Some("t:CT_Always/t:always".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "OfficeOnly".to_string(),
          xml_qname: Some("t14:CT_OfficeOnly/t14:officeOnly".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "Always".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: VariantWireDecl::Child {
                qnames: vec!["t:CT_Always/t:always".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "AlwaysHere".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Office".to_string(),
              docs: " _".to_string(),
              version: "Office2010".to_string(),
              wire: VariantWireDecl::Child {
                qnames: vec!["t14:CT_OfficeOnly/t14:officeOnly".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "OfficeOnly".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Holder".to_string(),
          xml_qname: Some("t:CT_Holder/t:holder".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Composite),
          estimated_size: 0,
          members: vec![MemberDecl::Field(FieldDecl {
            rust_name: "holder_choice".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: FieldWireDecl::Choice,
            cardinality: Cardinality::Optional,
            type_ref: TypeRefDecl {
              rust_type: "HolderChoice".to_string(),
              module_path: None,
            },
            validators: vec![],
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("# [sdk (choice ("));
    assert!(generated.contains("qname = \"t:always\""));
    assert!(generated.contains("qname = \"t14:officeOnly\""));
    assert!(!generated.contains("cfg_attr"));
  }

  #[test]
  fn keeps_multi_step_anonymous_choice_wrappers_inside_mixed_parent() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Second".to_string(),
          xml_qname: Some("t:CT_Second/t:second".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Third".to_string(),
          xml_qname: Some("t:CT_Third/t:third".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "RootChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice1".to_string(),
              docs: " Wrapper".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["wrapper".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "RootChoice1".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "TThird".to_string(),
              docs: " Direct".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_Third/t:third".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "Third".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "RootChoice1".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(VariantDecl {
            rust_name: "Choice1".to_string(),
            docs: " Nested wrapper".to_string(),
            version: String::new(),
            wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
              qnames: vec!["wrapper2".to_string()],
            },
            payload: TypeRefDecl {
              rust_type: "RootChoice2".to_string(),
              module_path: None,
            },
          })],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "RootChoice2".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TFirst".to_string(),
              docs: " First".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_First/t:first".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "First".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "TSecond".to_string(),
              docs: " Second".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_Second/t:second".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "Second".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("pub enum RootChoice"));
    assert!(generated.contains("TThird (Third)"));
    assert!(generated.contains("Choice (RootChoice2)"));
  }

  #[test]
  fn keeps_anonymous_wrapper_around_small_named_choice_helper() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "Direct".to_string(),
          xml_qname: Some("t:CT_Direct/t:direct".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Second".to_string(),
          xml_qname: Some("t:CT_Second/t:second".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "RootChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TDirect".to_string(),
              docs: " Direct".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_Direct/t:direct".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "Direct".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice2".to_string(),
              docs: " Wrapper".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["wrapper".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "RangeMarkupChoice".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "RangeMarkupChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TFirst".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_First/t:first".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "First".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "TSecond".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_Second/t:second".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "Second".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("pub enum RootChoice"));
    assert!(generated.contains("Choice (RangeMarkupChoice)"));
    assert!(generated.contains("pub enum RangeMarkupChoice"));
  }

  #[test]
  fn keeps_anonymous_wrapper_around_large_named_choice_helper() {
    let leaf = TypeDecl {
      rust_name: "Leaf".to_string(),
      xml_qname: Some("t:CT_Leaf/t:leaf".to_string()),
      kind: TypeKind::ElementStruct,
      element_kind: Some(ElementKind::Leaf),
      ..Default::default()
    };
    let direct = TypeDecl {
      rust_name: "Direct".to_string(),
      xml_qname: Some("t:CT_Direct/t:direct".to_string()),
      kind: TypeKind::ElementStruct,
      element_kind: Some(ElementKind::Leaf),
      ..Default::default()
    };
    let mut members = Vec::new();
    for idx in 1..=13 {
      members.push(MemberDecl::Variant(VariantDecl {
        rust_name: format!("TLeaf{idx}"),
        docs: " _".to_string(),
        version: String::new(),
        wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
          qnames: vec![format!("t:CT_Leaf/t:leaf{idx}")],
        },
        payload: TypeRefDecl {
          rust_type: "Leaf".to_string(),
          module_path: None,
        },
      }));
    }

    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        leaf,
        direct,
        TypeDecl {
          rust_name: "RootChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TDirect".to_string(),
              docs: " Direct".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_Direct/t:direct".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "Direct".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Choice2".to_string(),
              docs: " Wrapper".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["wrapper".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "RangeMarkupChoice".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "RangeMarkupChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          members,
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("pub enum RangeMarkupChoice"));
    assert!(generated.contains("Choice (RangeMarkupChoice)"));
  }

  #[test]
  fn renames_single_anonymous_sequence_variant_without_numeric_suffix() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Second".to_string(),
          xml_qname: Some("t:CT_Second/t:second".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TFirst".to_string(),
              docs: " Direct".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_First/t:first".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "First".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Sequence32".to_string(),
              docs: " Anonymous sequence".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Sequence {
                qnames: vec!["t:CT_Second/t:second".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoiceSequence32".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoiceSequence32".to_string(),
          kind: TypeKind::HelperStruct,
          estimated_size: 0,
          members: vec![MemberDecl::Field(FieldDecl {
            rust_name: "second".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: FieldWireDecl::Child {
              qname: "t:CT_Second/t:second".to_string(),
            },
            cardinality: Cardinality::One,
            type_ref: TypeRefDecl {
              rust_type: "Second".to_string(),
              module_path: None,
            },
            validators: vec![],
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("Second (std :: boxed :: Box < Second >)"));
    assert!(!generated.contains("Sequence32"));
  }

  #[test]
  fn renumbers_multiple_anonymous_sequence_variants_by_render_order() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Second".to_string(),
          xml_qname: Some("t:CT_Second/t:second".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "Sequence32".to_string(),
              docs: " first".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Sequence {
                qnames: vec!["t:CT_First/t:first".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoiceSequence32".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Sequence8".to_string(),
              docs: " second".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Sequence {
                qnames: vec!["t:CT_Second/t:second".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoiceSequence8".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoiceSequence32".to_string(),
          kind: TypeKind::HelperStruct,
          estimated_size: 0,
          members: vec![MemberDecl::Field(FieldDecl {
            rust_name: "first".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: FieldWireDecl::Child {
              qname: "t:CT_First/t:first".to_string(),
            },
            cardinality: Cardinality::One,
            type_ref: TypeRefDecl {
              rust_type: "First".to_string(),
              module_path: None,
            },
            validators: vec![],
          })],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoiceSequence8".to_string(),
          kind: TypeKind::HelperStruct,
          estimated_size: 0,
          members: vec![MemberDecl::Field(FieldDecl {
            rust_name: "second".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: FieldWireDecl::Child {
              qname: "t:CT_Second/t:second".to_string(),
            },
            cardinality: Cardinality::One,
            type_ref: TypeRefDecl {
              rust_type: "Second".to_string(),
              module_path: None,
            },
            validators: vec![],
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("First (std :: boxed :: Box < First >)"));
    assert!(generated.contains("Second (std :: boxed :: Box < Second >)"));
    assert!(!generated.contains("Sequence32"));
    assert!(!generated.contains("Sequence8"));
  }

  #[test]
  fn keeps_anonymous_sequence_suffix_when_plain_name_would_collide() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "First".to_string(),
          xml_qname: Some("t:CT_First/t:first".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Second".to_string(),
          xml_qname: Some("t:CT_Second/t:second".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "Sequence".to_string(),
              docs: " Named".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_First/t:first".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "First".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "Sequence32".to_string(),
              docs: " Anonymous".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Sequence {
                qnames: vec!["t:CT_Second/t:second".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "HolderChoiceSequence32".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "HolderChoiceSequence32".to_string(),
          kind: TypeKind::HelperStruct,
          estimated_size: 0,
          members: vec![MemberDecl::Field(FieldDecl {
            rust_name: "second".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: FieldWireDecl::Child {
              qname: "t:CT_Second/t:second".to_string(),
            },
            cardinality: Cardinality::One,
            type_ref: TypeRefDecl {
              rust_type: "Second".to_string(),
              module_path: None,
            },
            validators: vec![],
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("Sequence (First)"));
    assert!(generated.contains("Second (std :: boxed :: Box < Second >)"));
  }

  #[test]
  fn keeps_repeated_choice_segments_split_by_fixed_children() {
    let schema = SchemaModuleDecl {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "BookmarkStart".to_string(),
          xml_qname: Some("t:CT_Bookmark/t:bookmarkStart".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "BookmarkEnd".to_string(),
          xml_qname: Some("t:CT_MarkupRange/t:bookmarkEnd".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "TableProperties".to_string(),
          xml_qname: Some("t:CT_TblPr/t:tblPr".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "TableGrid".to_string(),
          xml_qname: Some("t:CT_TblGrid/t:tblGrid".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "TableRow".to_string(),
          xml_qname: Some("t:CT_Row/t:tr".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "BodyLike".to_string(),
          xml_qname: Some("t:CT_BodyLike/t:bodyLike".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Composite),
          content_model: Some(ContentModelDecl::MixedChoiceChildren),
          estimated_size: 0,
          members: vec![
            MemberDecl::Field(FieldDecl {
              rust_name: "before_choice".to_string(),
              docs: " before".to_string(),
              version: String::new(),
              wire: FieldWireDecl::Choice,
              cardinality: Cardinality::Many,
              type_ref: TypeRefDecl {
                rust_type: "BodyLikeChoice1".to_string(),
                module_path: None,
              },
              validators: vec![],
            }),
            MemberDecl::Field(FieldDecl {
              rust_name: "table_properties".to_string(),
              docs: " tblPr".to_string(),
              version: String::new(),
              wire: FieldWireDecl::Child {
                qname: "t:CT_TblPr/t:tblPr".to_string(),
              },
              cardinality: Cardinality::One,
              type_ref: TypeRefDecl {
                rust_type: "TableProperties".to_string(),
                module_path: None,
              },
              validators: vec![],
            }),
            MemberDecl::Field(FieldDecl {
              rust_name: "table_grid".to_string(),
              docs: " tblGrid".to_string(),
              version: String::new(),
              wire: FieldWireDecl::Child {
                qname: "t:CT_TblGrid/t:tblGrid".to_string(),
              },
              cardinality: Cardinality::One,
              type_ref: TypeRefDecl {
                rust_type: "TableGrid".to_string(),
                module_path: None,
              },
              validators: vec![],
            }),
            MemberDecl::Field(FieldDecl {
              rust_name: "after_choice".to_string(),
              docs: " after".to_string(),
              version: String::new(),
              wire: FieldWireDecl::Choice,
              cardinality: Cardinality::Many,
              type_ref: TypeRefDecl {
                rust_type: "BodyLikeChoice2".to_string(),
                module_path: None,
              },
              validators: vec![],
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "BodyLikeChoice1".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(VariantDecl {
            rust_name: "Choice1".to_string(),
            docs: " wrapper".to_string(),
            version: String::new(),
            wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
              qnames: vec!["wrapper".to_string()],
            },
            payload: TypeRefDecl {
              rust_type: "RangeMarkupChoice".to_string(),
              module_path: None,
            },
          })],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "RangeMarkupChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TBookmarkStart".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_Bookmark/t:bookmarkStart".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "BookmarkStart".to_string(),
                module_path: None,
              },
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "TBookmarkEnd".to_string(),
              docs: " _".to_string(),
              version: String::new(),
              wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
                qnames: vec!["t:CT_MarkupRange/t:bookmarkEnd".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "BookmarkEnd".to_string(),
                module_path: None,
              },
            }),
          ],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "BodyLikeChoice2".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![MemberDecl::Variant(VariantDecl {
            rust_name: "TRow".to_string(),
            docs: " _".to_string(),
            version: String::new(),
            wire: crate::sdk_code::codegen_ir::VariantWireDecl::Child {
              qnames: vec!["t:CT_Row/t:tr".to_string()],
            },
            payload: TypeRefDecl {
              rust_type: "TableRow".to_string(),
              module_path: None,
            },
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("pub struct BodyLike"));
    assert!(generated.contains("pub before_choice : Vec < BodyLikeChoice >"));
    assert!(generated.contains("pub table_properties : TableProperties"));
    assert!(generated.contains("pub table_grid : TableGrid"));
    assert!(generated.contains("pub after_choice : Vec < BodyLikeChoice2 >"));
    assert!(generated.contains("pub enum BodyLikeChoice"));
    assert!(generated.contains("TBookmarkStart (BookmarkStart)"));
    assert!(generated.contains("TBookmarkEnd (BookmarkEnd)"));

    let before_idx = generated
      .find("pub before_choice : Vec < BodyLikeChoice >")
      .unwrap();
    let tbl_pr_idx = generated
      .find("pub table_properties : TableProperties")
      .unwrap();
    let tbl_grid_idx = generated.find("pub table_grid : TableGrid").unwrap();
    let after_idx = generated
      .find("pub after_choice : Vec < BodyLikeChoice2 >")
      .unwrap();

    assert!(before_idx < tbl_pr_idx);
    assert!(tbl_pr_idx < tbl_grid_idx);
    assert!(tbl_grid_idx < after_idx);
  }

  fn gen_schema_from_ir(ir: &SchemaModuleDecl) -> Result<TokenStream> {
    let type_graph = TypeContainmentGraph::from_modules(&[ir]);
    gen_schema_from_ir_with_type_graph(ir, &type_graph)
  }

  fn gen_schema(schema: &Schema, context: &CodegenContext<'_>) -> Result<TokenStream> {
    gen_schema_from_ir(&build_codegen_ir(schema, context)?)
  }

  #[test]
  fn default_namespace_output_follows_the_declared_prefix() {
    let namespace = Namespace {
      prefix: "t".into(),
      uri: "urn:test".into(),
      default_namespace: true,
      ..Default::default()
    };
    let schema = Schema {
      prefix: "t".into(),
      ..Default::default()
    };
    let context = CodegenContext::new_with_namespaces(&[], std::slice::from_ref(&namespace));
    let ir = build_codegen_ir(&schema, &context).unwrap();
    assert!(type_uses_default_namespace(&ir, "t:Example/t:example"));
    assert!(!type_uses_default_namespace(&ir, "t:Example/other:example"));
    let without = build_codegen_ir(&schema, &CodegenContext::new(&[])).unwrap();
    assert!(!type_uses_default_namespace(
      &without,
      "t:Example/t:example"
    ));
  }

  #[test]
  fn generates_simple_one_choice_from_codegen_ir() {
    let schema = Schema {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        SchemaType {
          name: "t:CT_Leaf/t:leaf".to_string(),
          class_name: "Leaf".to_string(),
          version: Some("Office2010".to_string()),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_ChoiceHolder/t:holder".to_string(),
          class_name: "ChoiceHolder".to_string(),
          kind: SchemaTypeKind::Composite,
          composite_kind: SchemaTypeCompositeKind::OneChoice,
          children: vec![SchemaTypeChild {
            kind: SchemaTypeChildKind::Choice,
            initial_version: "Office2010".to_string(),
            children: vec![SchemaTypeChild {
              name: "t:CT_Leaf/t:leaf".to_string(),
              property_name: "LeafChild".to_string(),
              property_comments: "Leaf child".to_string(),
              kind: SchemaTypeChildKind::Child,
              initial_version: "Office2010".to_string(),
              ..Default::default()
            }],
            ..Default::default()
          }],
          ..Default::default()
        },
      ],
      ..Default::default()
    };
    let context = CodegenContext::new(std::slice::from_ref(&schema));

    let generated = gen_schema(&schema, &context).unwrap().to_string();

    assert!(generated.contains("qname = \"t:leaf\""));
    assert!(!generated.contains("pub enum ChoiceHolderChoice"));
  }

  #[test]
  fn renders_empty_leaf_marker_choice_variants_as_unit_variants() {
    let schema = SchemaModuleDecl {
      module_name: "test_empty_leaf_choice".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.EmptyLeafChoice".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "Marker".to_string(),
          xml_qname: Some("t:CT_Marker/t:marker".to_string()),
          docs: "Defines the Marker Class.".to_string(),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          base_rust_name: Some("OpenXmlLeafElement".to_string()),
          ..Default::default()
        },
        TypeDecl {
          rust_name: "AttributedMarker".to_string(),
          xml_qname: Some("t:CT_AttributedMarker/t:attributedMarker".to_string()),
          docs: "Defines the AttributedMarker Class.".to_string(),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Leaf),
          base_rust_name: Some("OpenXmlLeafElement".to_string()),
          estimated_size: 0,
          members: vec![MemberDecl::Field(FieldDecl {
            rust_name: "value".to_string(),
            docs: "Value".to_string(),
            wire: FieldWireDecl::Attribute {
              qname: ":val".to_string(),
              list: false,
              read_aliases: Vec::new(),
              empty_as_none: false,
            },
            type_ref: TypeRefDecl {
              rust_type: "StringValue".to_string(),
              module_path: Some("crate::simple_type".to_string()),
            },
            ..Default::default()
          })],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "MarkerChoice".to_string(),
          kind: TypeKind::ChoiceEnum,
          estimated_size: 0,
          members: vec![
            MemberDecl::Variant(VariantDecl {
              rust_name: "TMarker".to_string(),
              docs: " _".to_string(),
              wire: VariantWireDecl::Child {
                qnames: vec!["t:CT_Marker/t:marker".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "Marker".to_string(),
                module_path: None,
              },
              ..Default::default()
            }),
            MemberDecl::Variant(VariantDecl {
              rust_name: "TAttributedMarker".to_string(),
              wire: VariantWireDecl::Child {
                qnames: vec!["t:CT_AttributedMarker/t:attributedMarker".to_string()],
              },
              payload: TypeRefDecl {
                rust_type: "AttributedMarker".to_string(),
                module_path: None,
              },
              ..Default::default()
            }),
          ],
          ..Default::default()
        },
      ],
      ..Default::default()
    };
    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(!generated.contains("pub struct Marker"));
    assert!(generated.contains("pub struct AttributedMarker"));
    assert!(generated.contains("# [doc = \" Defines the Marker Class.\"]"));
    assert!(generated.contains("TMarker ,"));
    assert!(generated.contains("# [doc = \" Defines the AttributedMarker Class.\"]"));
    assert!(generated.contains("TAttributedMarker (AttributedMarker)"));
  }

  #[test]
  fn generates_flatten_one_sequence_from_codegen_ir() {
    let schema = Schema {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        SchemaType {
          name: "t:CT_Leaf/t:leaf".to_string(),
          class_name: "Leaf".to_string(),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_Text/t:text".to_string(),
          class_name: "TextLeaf".to_string(),
          base_class: "OpenXmlLeafTextElement".to_string(),
          api_kind: SchemaTypeApiKind::LeafTextWrapper,
          text_value_type: "StringValue".to_string(),
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_Seq/t:seq".to_string(),
          class_name: "SequenceHolder".to_string(),
          kind: SchemaTypeKind::Composite,
          composite_kind: SchemaTypeCompositeKind::OneSequence,
          children: vec![
            SchemaTypeChild {
              name: "t:CT_Leaf/t:leaf".to_string(),
              property_name: "LeafChild".to_string(),
              property_comments: "Leaf child".to_string(),
              kind: SchemaTypeChildKind::Child,
              ..Default::default()
            },
            SchemaTypeChild {
              name: "wrapper".to_string(),
              kind: SchemaTypeChildKind::Sequence,
              optional: true,
              children: vec![SchemaTypeChild {
                kind: SchemaTypeChildKind::Choice,
                children: vec![SchemaTypeChild {
                  name: "t:CT_Text/t:text".to_string(),
                  property_name: "TextChild".to_string(),
                  property_comments: "Text child".to_string(),
                  kind: SchemaTypeChildKind::TextChild,
                  ..Default::default()
                }],
                ..Default::default()
              }],
              ..Default::default()
            },
            SchemaTypeChild {
              kind: SchemaTypeChildKind::Any,
              property_name: "UnknownXml".to_string(),
              property_comments: "Unknown xml".to_string(),
              repeated: true,
              ..Default::default()
            },
          ],
          ..Default::default()
        },
      ],
      ..Default::default()
    };
    let context = CodegenContext::new(std::slice::from_ref(&schema));

    let generated = gen_schema(&schema, &context).unwrap().to_string();

    assert!(generated.contains("pub leaf_child : Leaf"));
    assert!(generated.contains("pub text_child : Option < TextLeaf >"));
    assert!(generated.contains("pub unknown_xml : Vec < std :: boxed :: Box < [u8] > >"));
    assert!(!generated.contains("pub enum SequenceHolderChoice"));
  }

  #[test]
  fn keeps_list_text_child_as_vec_in_generated_schema() {
    let schema = Schema {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        SchemaType {
          name: "t:CT_List/t:list".to_string(),
          class_name: "ListLeaf".to_string(),
          base_class: "OpenXmlLeafTextElement".to_string(),
          api_kind: SchemaTypeApiKind::LeafTextWrapper,
          text_value_type: "ListValue<StringValue>".to_string(),
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_Holder/t:holder".to_string(),
          class_name: "Holder".to_string(),
          kind: SchemaTypeKind::Composite,
          composite_kind: SchemaTypeCompositeKind::OneSequence,
          children: vec![SchemaTypeChild {
            name: "wrapper".to_string(),
            kind: SchemaTypeChildKind::Sequence,
            children: vec![SchemaTypeChild {
              kind: SchemaTypeChildKind::Choice,
              children: vec![SchemaTypeChild {
                name: "t:CT_List/t:list".to_string(),
                property_name: "ListChild".to_string(),
                property_comments: "List child".to_string(),
                kind: SchemaTypeChildKind::TextChild,
                ..Default::default()
              }],
              ..Default::default()
            }],
            ..Default::default()
          }],
          ..Default::default()
        },
      ],
      ..Default::default()
    };
    let context = CodegenContext::new(std::slice::from_ref(&schema));

    let generated = gen_schema(&schema, &context).unwrap().to_string();

    assert!(generated.contains("# [sdk (text_child (list , qname = \"t:list\"))]"));
    assert!(generated.contains("pub list_child : Vec < crate :: simple_type :: StringValue >"));
  }

  #[test]
  fn keeps_box_for_recursive_direct_child_fields() {
    let schema = SchemaModuleDecl {
      module_name: "test_recursive_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        TypeDecl {
          rust_name: "Node".to_string(),
          xml_qname: Some("t:CT_Node/t:node".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Composite),
          content_model: Some(ContentModelDecl::DirectChildrenOnly),
          estimated_size: 0,
          members: vec![MemberDecl::Field(FieldDecl {
            rust_name: "child".to_string(),
            docs: "Child".to_string(),
            version: String::new(),
            wire: FieldWireDecl::Child {
              qname: "t:node".to_string(),
            },
            cardinality: Cardinality::Optional,
            type_ref: TypeRefDecl {
              rust_type: "Node".to_string(),
              module_path: None,
            },
            validators: vec![],
          })],
          ..Default::default()
        },
        TypeDecl {
          rust_name: "Wrapper".to_string(),
          xml_qname: Some("t:CT_Wrapper/t:wrapper".to_string()),
          kind: TypeKind::ElementStruct,
          element_kind: Some(ElementKind::Composite),
          content_model: Some(ContentModelDecl::DirectChildrenOnly),
          estimated_size: 0,
          members: vec![MemberDecl::Field(FieldDecl {
            rust_name: "node".to_string(),
            docs: "Node".to_string(),
            version: String::new(),
            wire: FieldWireDecl::Child {
              qname: "t:node".to_string(),
            },
            cardinality: Cardinality::Optional,
            type_ref: TypeRefDecl {
              rust_type: "Node".to_string(),
              module_path: None,
            },
            validators: vec![],
          })],
          ..Default::default()
        },
      ],
      ..Default::default()
    };

    let generated = gen_schema_from_ir(&schema).unwrap().to_string();

    assert!(generated.contains("pub child : Option <"));
    assert!(generated.contains("std :: boxed :: Box < Node >"));
    assert!(!generated.contains("pub child : Option < Node >"));
    assert!(generated.contains("pub node : Option <"));
    assert!(generated.contains("std :: boxed :: Box < Node >"));
    assert!(!generated.contains("pub node : Option < Node >"));
  }

  #[test]
  fn keeps_cross_module_text_child_leaf_alias_unboxed() {
    let provider = SchemaModuleDecl {
      module_name: "provider".to_string(),
      target_namespace: "urn:provider".to_string(),
      prefix: "p".to_string(),
      typed_namespace: "Test.Provider".to_string(),
      types: vec![TypeDecl {
        rust_name: "SharedText".to_string(),
        docs: "Shared text".to_string(),
        kind: TypeKind::LeafTextAlias,
        xml_content: Some(TypeRefDecl {
          rust_type: "StringValue".to_string(),
          module_path: Some("crate::simple_type".to_string()),
        }),
        ..Default::default()
      }],
      ..Default::default()
    };
    let consumer = SchemaModuleDecl {
      module_name: "consumer".to_string(),
      target_namespace: "urn:consumer".to_string(),
      prefix: "c".to_string(),
      typed_namespace: "Test.Consumer".to_string(),
      types: vec![TypeDecl {
        rust_name: "Holder".to_string(),
        xml_qname: Some("c:CT_Holder/c:holder".to_string()),
        kind: TypeKind::ElementStruct,
        element_kind: Some(ElementKind::Composite),
        content_model: Some(ContentModelDecl::DirectChildrenOnly),
        estimated_size: 0,
        members: vec![MemberDecl::Field(FieldDecl {
          rust_name: "shared_text".to_string(),
          docs: "Shared text".to_string(),
          wire: FieldWireDecl::TextChild {
            qname: "p:CT_SharedText/p:sharedText".to_string(),
          },
          cardinality: Cardinality::One,
          type_ref: TypeRefDecl {
            rust_type: "SharedText".to_string(),
            module_path: Some("crate::schemas::provider".to_string()),
          },
          validators: vec![],
          ..Default::default()
        })],
        ..Default::default()
      }],
      ..Default::default()
    };

    let type_graph = TypeContainmentGraph::from_modules(&[&provider, &consumer]);
    let generated = gen_schema_from_ir_with_type_graph(&consumer, &type_graph)
      .unwrap()
      .to_string();

    assert!(generated.contains("pub shared_text : crate :: schemas :: p :: SharedText"));
    assert!(
      !generated
        .contains("pub shared_text : std :: boxed :: Box < crate :: schemas :: p :: SharedText >")
    );
  }

  #[test]
  fn generates_structured_one_sequence_from_codegen_ir() {
    let schema = Schema {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        SchemaType {
          name: "t:CT_A/t:a".to_string(),
          class_name: "LeafA".to_string(),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_B/t:b".to_string(),
          class_name: "LeafB".to_string(),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_C/t:c".to_string(),
          class_name: "LeafC".to_string(),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_D/t:d".to_string(),
          class_name: "LeafD".to_string(),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_Seq/t:seq".to_string(),
          class_name: "StructuredHolder".to_string(),
          kind: SchemaTypeKind::Composite,
          composite_kind: SchemaTypeCompositeKind::OneSequence,
          children: vec![SchemaTypeChild {
            name: "wrapper".to_string(),
            kind: SchemaTypeChildKind::Sequence,
            children: vec![
              SchemaTypeChild {
                name: "t:CT_A/t:a".to_string(),
                property_name: "LeafA".to_string(),
                property_comments: "Leaf A".to_string(),
                kind: SchemaTypeChildKind::Child,
                ..Default::default()
              },
              SchemaTypeChild {
                name: "choice_wrapper".to_string(),
                kind: SchemaTypeChildKind::Choice,
                children: vec![
                  SchemaTypeChild {
                    name: "t:CT_B/t:b".to_string(),
                    property_name: "LeafB".to_string(),
                    property_comments: "Leaf B".to_string(),
                    kind: SchemaTypeChildKind::Child,
                    ..Default::default()
                  },
                  SchemaTypeChild {
                    name: "seq_variant".to_string(),
                    kind: SchemaTypeChildKind::Sequence,
                    children: vec![
                      SchemaTypeChild {
                        name: "t:CT_C/t:c".to_string(),
                        property_name: "LeafC".to_string(),
                        property_comments: "Leaf C".to_string(),
                        kind: SchemaTypeChildKind::Child,
                        ..Default::default()
                      },
                      SchemaTypeChild {
                        name: "t:CT_D/t:d".to_string(),
                        property_name: "LeafD".to_string(),
                        property_comments: "Leaf D".to_string(),
                        kind: SchemaTypeChildKind::Child,
                        ..Default::default()
                      },
                    ],
                    ..Default::default()
                  },
                ],
                ..Default::default()
              },
            ],
            ..Default::default()
          }],
          ..Default::default()
        },
      ],
      ..Default::default()
    };
    let context = CodegenContext::new(std::slice::from_ref(&schema));

    let generated = gen_schema(&schema, &context).unwrap().to_string();

    assert!(generated.contains("pub leaf_a : LeafA"));
    assert!(generated.contains("pub structured_holder_choice : Option < StructuredHolderChoice >"));
    assert!(generated.contains("pub enum StructuredHolderChoice"));
    assert!(generated.contains("Sequence {"));
    assert!(generated.contains("leaf_c : LeafC"));
    assert!(generated.contains("leaf_d : LeafD"));
    assert!(!generated.contains("pub struct StructuredHolderChoiceSequence2"));
  }

  #[test]
  fn generates_mixed_choice_children_from_codegen_ir() {
    let schema = Schema {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        SchemaType {
          name: "t:CT_A/t:a".to_string(),
          class_name: "LeafA".to_string(),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_B/t:b".to_string(),
          class_name: "LeafB".to_string(),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_C/t:c".to_string(),
          class_name: "LeafC".to_string(),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_D/t:d".to_string(),
          class_name: "LeafD".to_string(),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_Mixed/t:mixed".to_string(),
          class_name: "MixedHolder".to_string(),
          kind: SchemaTypeKind::Composite,
          composite_kind: SchemaTypeCompositeKind::OneSequence,
          children: vec![
            SchemaTypeChild {
              name: "t:CT_A/t:a".to_string(),
              property_name: "LeafA".to_string(),
              property_comments: "Leaf A".to_string(),
              kind: SchemaTypeChildKind::Child,
              ..Default::default()
            },
            SchemaTypeChild {
              name: "choice_wrapper".to_string(),
              kind: SchemaTypeChildKind::Choice,
              children: vec![
                SchemaTypeChild {
                  name: "t:CT_B/t:b".to_string(),
                  property_name: "LeafB".to_string(),
                  property_comments: "Leaf B".to_string(),
                  kind: SchemaTypeChildKind::Child,
                  ..Default::default()
                },
                SchemaTypeChild {
                  name: "seq_variant".to_string(),
                  kind: SchemaTypeChildKind::Sequence,
                  children: vec![
                    SchemaTypeChild {
                      name: "t:CT_C/t:c".to_string(),
                      property_name: "LeafC".to_string(),
                      property_comments: "Leaf C".to_string(),
                      kind: SchemaTypeChildKind::Child,
                      ..Default::default()
                    },
                    SchemaTypeChild {
                      name: "t:CT_D/t:d".to_string(),
                      property_name: "LeafD".to_string(),
                      property_comments: "Leaf D".to_string(),
                      kind: SchemaTypeChildKind::Child,
                      ..Default::default()
                    },
                  ],
                  ..Default::default()
                },
              ],
              ..Default::default()
            },
            SchemaTypeChild {
              name: "t:CT_D/t:d".to_string(),
              property_name: "TrailingLeaf".to_string(),
              property_comments: "Trailing leaf".to_string(),
              kind: SchemaTypeChildKind::Child,
              ..Default::default()
            },
          ],
          ..Default::default()
        },
      ],
      ..Default::default()
    };
    let context = CodegenContext::new(std::slice::from_ref(&schema));

    let generated = gen_schema(&schema, &context).unwrap().to_string();

    assert!(generated.contains("pub leaf_a : LeafA"));
    assert!(generated.contains("pub mixed_holder_choice : Option < MixedHolderChoice >"));
    assert!(generated.contains("pub trailing_leaf : LeafD"));
    assert!(generated.contains("pub enum MixedHolderChoice"));
    assert!(generated.contains("B (LeafB)"));
    assert!(generated.contains("LeafC (LeafC)"));
    assert!(generated.contains("LeafD (LeafD)"));
  }

  #[test]
  fn generates_generic_children_fallback_from_codegen_ir() {
    let schema = Schema {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![
        SchemaType {
          name: "t:CT_A/t:a".to_string(),
          class_name: "LeafA".to_string(),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_B/t:b".to_string(),
          class_name: "LeafB".to_string(),
          kind: SchemaTypeKind::Leaf,
          ..Default::default()
        },
        SchemaType {
          name: "t:CT_Fallback/t:fb".to_string(),
          class_name: "FallbackHolder".to_string(),
          kind: SchemaTypeKind::Composite,
          children: vec![SchemaTypeChild {
            name: "wrapper".to_string(),
            kind: SchemaTypeChildKind::Sequence,
            children: vec![SchemaTypeChild {
              name: "choice".to_string(),
              kind: SchemaTypeChildKind::Choice,
              children: vec![
                SchemaTypeChild {
                  name: "t:CT_A/t:a".to_string(),
                  property_name: "LeafA".to_string(),
                  property_comments: "Leaf A".to_string(),
                  kind: SchemaTypeChildKind::Child,
                  ..Default::default()
                },
                SchemaTypeChild {
                  name: "inner".to_string(),
                  kind: SchemaTypeChildKind::Sequence,
                  children: vec![SchemaTypeChild {
                    name: "t:CT_B/t:b".to_string(),
                    property_name: "LeafB".to_string(),
                    property_comments: "Leaf B".to_string(),
                    kind: SchemaTypeChildKind::Child,
                    ..Default::default()
                  }],
                  ..Default::default()
                },
              ],
              ..Default::default()
            }],
            ..Default::default()
          }],
          ..Default::default()
        },
      ],
      ..Default::default()
    };
    let context = CodegenContext::new(std::slice::from_ref(&schema));

    let generated = gen_schema(&schema, &context).unwrap().to_string();

    assert!(generated.contains("pub fallback_holder_choice : Option < FallbackHolderChoice >"));
    assert!(generated.contains("pub enum FallbackHolderChoice"));
    assert!(generated.contains("A (LeafA)"));
    assert!(generated.contains("LeafB (std :: boxed :: Box < LeafB >)"));
    assert!(!generated.contains("pub struct FallbackHolderChoiceSequence2"));
    assert!(!generated.contains("leaf_b"));
  }

  #[test]
  fn emits_attribute_validator_attrs_from_codegen_ir() {
    let attr = FieldDecl {
      rust_name: "creation_id".to_string(),
      docs: String::new(),
      version: "Office2016".to_string(),
      wire: FieldWireDecl::Attribute {
        qname: ":creationId".to_string(),
        list: false,
        read_aliases: Vec::new(),
        empty_as_none: false,
      },
      cardinality: Cardinality::Optional,
      type_ref: TypeRefDecl {
        rust_type: "StringValue".to_string(),
        module_path: Some("crate::simple_type".to_string()),
      },
      validators: vec![
        crate::sdk_code::codegen_ir::ValidatorDecl {
          version: String::new(),
          source_id: 0,
          union_id: None,
          kind: ValidatorKind::Pattern {
            regex: "[A-Z]+".to_string(),
          },
        },
        crate::sdk_code::codegen_ir::ValidatorDecl {
          version: String::new(),
          source_id: 1,
          union_id: None,
          kind: ValidatorKind::StringFormat {
            kind: crate::sdk_code::codegen_ir::StringFormatKind::Token,
          },
        },
        crate::sdk_code::codegen_ir::ValidatorDecl {
          version: String::new(),
          source_id: 2,
          union_id: None,
          kind: ValidatorKind::StringLength {
            min: Some(2),
            max: Some(8),
            exact: None,
            type_name: None,
          },
        },
        crate::sdk_code::codegen_ir::ValidatorDecl {
          version: String::new(),
          source_id: 3,
          union_id: None,
          kind: ValidatorKind::NumberRange {
            min: Some("0".to_string()),
            max: Some("10".to_string()),
            min_inclusive: true,
            max_inclusive: false,
          },
        },
        crate::sdk_code::codegen_ir::ValidatorDecl {
          version: String::new(),
          source_id: 4,
          union_id: None,
          kind: ValidatorKind::NumberSign {
            kind: crate::sdk_code::codegen_ir::NumberSignKind::NonNegative,
          },
        },
      ],
    };

    let generated = gen_attr_from_decl(&attr, &TypeContainmentGraph::default())
      .unwrap()
      .to_string();

    assert!(generated.contains("# [sdk (attr (qname = \":creationId\"))]"));
    assert!(!generated.contains("# [doc"));
    assert!(generated.contains("# [sdk (pattern (regex = \"[A-Z]+\"))]"));
    assert!(generated.contains("# [sdk (string_format (kind = \"token\"))]"));
    assert!(generated.contains("# [sdk (string_length (min = 2u32 , max = 8u32 ,))]"));
    assert!(generated.contains("# [sdk (number_range (range = 0 .. 10 ,))]"));
    assert!(generated.contains("# [sdk (number_sign (kind = \"non_negative\"))]"));
  }

  #[test]
  fn emits_attribute_read_aliases_from_codegen_ir() {
    let attr = FieldDecl {
      rust_name: "left".to_string(),
      wire: FieldWireDecl::Attribute {
        qname: "w:left".to_string(),
        list: false,
        read_aliases: vec![":left".to_string(), "o:left".to_string()],
        empty_as_none: false,
      },
      cardinality: Cardinality::Optional,
      type_ref: TypeRefDecl {
        rust_type: "StringValue".to_string(),
        module_path: Some("crate::simple_type".to_string()),
      },
      ..Default::default()
    };

    let generated = gen_attr_from_decl(&attr, &TypeContainmentGraph::default())
      .unwrap()
      .to_string();

    assert!(generated.contains("read_alias = \":left\""));
    assert!(generated.contains("read_alias = \"o:left\""));
    assert!(generated.contains("qname = \"w:left\""));
  }

  #[test]
  fn generates_repeated_sequence_any_only_alias_without_source_composite_kind() {
    let schema = Schema {
      module_name: "test_module".to_string(),
      target_namespace: "urn:test".to_string(),
      prefix: "t".to_string(),
      typed_namespace: "Test.Namespace".to_string(),
      types: vec![SchemaType {
        name: "t:CT_Any/t:any".to_string(),
        class_name: "AnyHolder".to_string(),
        kind: SchemaTypeKind::Composite,
        children: vec![SchemaTypeChild {
          kind: SchemaTypeChildKind::Any,
          property_name: "UnknownXml".to_string(),
          repeated: true,
          ..Default::default()
        }],
        ..Default::default()
      }],
      ..Default::default()
    };
    let context = CodegenContext::new(std::slice::from_ref(&schema));

    let generated = gen_schema(&schema, &context).unwrap().to_string();

    assert!(generated.contains("pub type AnyHolder = Vec < String >"));
    assert!(
      !generated.contains("# [sdk (any)] pub xml_children : Vec < std :: boxed :: Box < [u8] > >")
    );
    assert!(!generated.contains("pub enum AnyHolderChoice"));
    assert!(!generated.contains("UnknownXml (String)"));
  }
}
