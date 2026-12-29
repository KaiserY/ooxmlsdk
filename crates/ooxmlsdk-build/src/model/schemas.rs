use crate::metadata::open_xml::{
  OpenXmlSchemaType, OpenXmlSchemaTypeChild, OpenXmlSchemaTypeParticle, RepeatableGroup,
};
use crate::model::{
  context::Context,
  types::{
    Namespace, Schema, SchemaEnum, SchemaEnumFacet, SchemaType, SchemaTypeApiKind,
    SchemaTypeAttribute, SchemaTypeChild, SchemaTypeChildKind, SchemaTypeCompositeKind,
    SchemaTypeKind,
  },
};

use crate::Result;
use crate::sdk_code::versioning::effective_version;
use crate::simple_type::xsd_measure_value_type;
use heck::ToUpperCamelCase;
use std::collections::{HashMap, HashSet};

pub fn gen_namespaces(mut namespaces: Vec<Namespace>) -> Vec<Namespace> {
  namespaces.retain(|ns| !ns.uri.is_empty());
  // The original enum lists primary prefixes first, then the supplementary
  // entries in declaration order. Keep these discriminants stable.
  namespaces.sort_by(|a, b| match (a.supplemental, b.supplemental) {
    (true, true) => std::cmp::Ordering::Equal,
    (false, false) => a.prefix.cmp(&b.prefix),
    _ => a.supplemental.cmp(&b.supplemental),
  });
  namespaces
}

pub fn gen_schemas(gen_context: &Context) -> Result<Vec<Schema>> {
  let type_map: HashMap<&str, &OpenXmlSchemaType> = gen_context
    .schemas
    .iter()
    .flat_map(|schema| schema.types.iter())
    .filter(|ty| !ty.name.ends_with('/'))
    .map(|ty| (ty.name.as_str(), ty))
    .collect();

  gen_context
    .schemas
    .iter()
    .map(|schema| {
      let bases = schema
        .types
        .iter()
        .filter(|ty| ty.name.ends_with('/'))
        .map(|ty| (ty.name.as_str(), ty))
        .collect::<HashMap<_, _>>();
      let prefix = gen_context
        .namespace_uri_prefix_map
        .get(&schema.target_namespace)
        .cloned()
        .unwrap_or_default();
      Ok(Schema {
        target_namespace: schema.target_namespace.clone(),
        prefix,
        typed_namespace: if !schema.typed_namespace.is_empty() {
          schema.typed_namespace.clone()
        } else {
          gen_context
            .namespace_uri_prefix_map
            .get(&schema.target_namespace)
            .and_then(|prefix| gen_context.prefix_typed_namespace_map.get(prefix))
            .cloned()
            .unwrap_or_default()
        },
        module_name: schema.module_name.clone(),
        bindings: schema
          .types
          .iter()
          .filter_map(|ty| {
            ty.binding
              .as_ref()
              .map(|binding| (ty.name.clone(), binding.clone()))
          })
          .collect(),
        alternate_content_choices: schema.alternate_content_choices.clone(),
        types: schema
          .types
          .iter()
          .map(|ty| {
            let composite_kind = resolve_composite_kind(ty);
            let base = resolve_derived_base_type(ty, &bases);
            let kind = resolve_kind(ty, base);
            let raw_child_map: HashMap<&str, &OpenXmlSchemaTypeChild> = ty
              .children
              .iter()
              .map(|child| (child.name.as_str(), child))
              .collect();
            let mut children = Vec::new();
            if composite_kind == SchemaTypeCompositeKind::OneChoice {
              children.extend(gen_one_choice_children(ty, &raw_child_map, &type_map));
            } else if let Some(known_any_children) = gen_known_any_choice_children(ty, &type_map) {
              children.extend(known_any_children);
            } else if ty.particle.kind == "All" {
              children.extend(ty.children.iter().map(|child| SchemaTypeChild {
                particle_id: String::new(),
                name: child.name.clone(),
                property_name: child.property_name.clone(),
                property_comments: child.property_comments.clone().unwrap_or_default(),
                kind: resolve_child_kind(child.name.as_str(), &type_map),
                optional: false,
                repeated: false,
                initial_version: String::new(),
                children: Vec::new(),
              }));
            } else if ty.particle.kind.is_empty() {
              if !ty.additional_elements.is_empty() {
                let variants: Vec<SchemaTypeChild> = ty
                  .children
                  .iter()
                  .map(|child| SchemaTypeChild {
                    particle_id: String::new(),
                    name: child.name.clone(),
                    property_name: child.property_name.clone(),
                    property_comments: child.property_comments.clone().unwrap_or_default(),
                    kind: resolve_child_kind(child.name.as_str(), &type_map),
                    optional: false,
                    repeated: false,
                    initial_version: String::new(),
                    children: Vec::new(),
                  })
                  .collect();

                if !variants.is_empty() {
                  children.push(SchemaTypeChild {
                    particle_id: String::new(),
                    name: String::new(),
                    property_name: "children".to_string(),
                    property_comments: String::new(),
                    kind: SchemaTypeChildKind::Choice,
                    optional: false,
                    repeated: true,
                    initial_version: String::new(),
                    children: variants,
                  });
                }
              } else {
                children.extend(ty.children.iter().map(|child| SchemaTypeChild {
                  particle_id: String::new(),
                  name: child.name.clone(),
                  property_name: child.property_name.clone(),
                  property_comments: child.property_comments.clone().unwrap_or_default(),
                  kind: resolve_child_kind(child.name.as_str(), &type_map),
                  optional: false,
                  repeated: false,
                  initial_version: String::new(),
                  children: Vec::new(),
                }));
              }
            } else {
              collect_choice_children(
                &ty.particle,
                &raw_child_map,
                &type_map,
                &mut children,
                false,
                false,
                false,
              );
            }
            mark_sequence_collection_children_repeated(ty, &mut children);
            if let Some(group) = &ty.repeatable_group {
              group_children(&mut children, group)?;
            }
            let have_mc_ignorable = ty
              .mce
              .ignorable
              .unwrap_or_else(|| has_attribute(ty, "mc:Ignorable"));
            let have_mc_preserve_attributes = ty
              .mce
              .preserve_attributes
              .unwrap_or_else(|| has_attribute(ty, "mc:PreserveAttributes"));
            let have_mc_preserve_elements = ty
              .mce
              .preserve_elements
              .unwrap_or_else(|| has_attribute(ty, "mc:PreserveElements"));
            let have_mc_process_content = ty
              .mce
              .process_content
              .unwrap_or_else(|| has_attribute(ty, "mc:ProcessContent"));
            let have_mc_must_understand = ty
              .mce
              .must_understand
              .unwrap_or_else(|| has_attribute(ty, "mc:MustUnderstand"));
            let has_xml_header = ty.is_part_root();
            let have_xmlns_fields = ty.has_xmlns_fields || has_xml_header;
            assign_particle_ids(&mut children);

            let base_class = if let Some((prefix, class)) = ty.base_class.split_once(':') {
              let module = gen_context
                .schemas
                .iter()
                .find(|s| {
                  gen_context
                    .namespace_uri_prefix_map
                    .get(&s.target_namespace)
                    .is_some_and(|n| n == prefix)
                    && s.types.iter().any(|t| t.class_name == class)
                })
                .ok_or_else(|| format!("{} has unknown base {}", ty.name, ty.base_class))?;
              format!("crate::schemas::{}::{class}", module.module_name)
            } else {
              ty.base_class.clone()
            };
            Ok(SchemaType {
              name: ty.name.clone(),
              class_name: ty.class_name.clone(),
              summary: ty.summary.clone(),
              version: ty.version.clone(),
              base_class,
              kind,
              composite_kind,
              has_xml_header,
              is_abstract: ty.is_abstract,
              have_xmlns_fields,
              have_mc_ignorable,
              have_mc_preserve_attributes,
              have_mc_preserve_elements,
              have_mc_process_content,
              have_mc_must_understand,
              extra_xmlns: ty.extra_xmlns.clone(),
              text_value_type: text_value_type_from_sources(ty),
              api_kind: resolve_api_kind(ty, base),
              attributes: ty
                .attributes
                .iter()
                .filter(|attr| !is_mc_support_attribute(attr.q_name.as_str()))
                .map(|attr| SchemaTypeAttribute {
                  q_name: attr.q_name.clone(),
                  property_name: attr.property_name.clone(),
                  r#type: match attr.r#type.as_str() {
                    "ListValue<XmlNamespace>" => {
                      "ListValue<crate::common::XmlNamespace>".to_owned()
                    }
                    _ => attr.r#type.clone(),
                  },
                  read_aliases: attr.read_aliases.clone(),
                  empty_as_none: attr.empty_as_none,
                  property_comments: attr.property_comments.clone(),
                  version: attr.version.clone(),
                  required: attr.required.unwrap_or_else(|| {
                    attr
                      .validators
                      .iter()
                      .any(|validator| validator.name == "RequiredValidator")
                  }),
                  validators: attr
                    .validators
                    .iter()
                    .map(
                      |validator| crate::model::types::SchemaTypeAttributeValidator {
                        name: validator.name.clone(),
                        is_list: validator.is_list,
                        r#type: validator.r#type.clone(),
                        union_id: validator.union_id.unwrap_or_default(),
                        is_initial_version: validator.is_initial_version,
                        arguments: validator
                          .arguments
                          .iter()
                          .map(|argument| {
                            crate::model::types::SchemaTypeAttributeValidatorArgument {
                              name: argument.name.clone(),
                              value: argument.value.clone(),
                            }
                          })
                          .collect(),
                      },
                    )
                    .collect(),
                  ..Default::default()
                })
                .collect(),
              children,
            })
          })
          .collect::<Result<Vec<_>>>()?,
        enums: schema
          .enums
          .iter()
          .map(|schema_enum| SchemaEnum {
            name: schema_enum.name.clone(),
            r#type: schema_enum.r#type.clone(),
            version: schema_enum.version.clone(),
            facets: schema_enum
              .facets
              .iter()
              .map(|facet| SchemaEnumFacet {
                name: facet.name.clone(),
                value: facet.value.clone(),
                version: facet.version.clone(),
                aliases: facet.aliases.clone(),
              })
              .collect(),
          })
          .collect(),
      })
    })
    .collect()
}

fn has_attribute(ty: &OpenXmlSchemaType, q_name: &str) -> bool {
  ty.attributes.iter().any(|attr| attr.q_name == q_name)
}

fn is_mc_support_attribute(q_name: &str) -> bool {
  matches!(
    q_name,
    "mc:Ignorable"
      | "mc:PreserveAttributes"
      | "mc:PreserveElements"
      | "mc:ProcessContent"
      | "mc:MustUnderstand"
  )
}

fn text_value_type_from_sources(ty: &OpenXmlSchemaType) -> String {
  if let Some(value_type) = ty
    .validators
    .iter()
    .find(|validator| validator.is_list && !validator.r#type.is_empty())
    .map(|validator| format!("ListValue<{}>", validator.r#type))
  {
    return value_type;
  }

  if !ty.text_value_type.is_empty() {
    let mapped = crate::simple_type::simple_type_mapping(&ty.text_value_type);
    if mapped != ty.text_value_type || mapped.ends_with("Value") {
      return mapped.to_string();
    }
  }

  ty.name
    .split_once('/')
    .and_then(|(type_name, _)| xsd_measure_value_type(type_name))
    .unwrap_or_default()
    .to_string()
}

fn gen_one_choice_children(
  schema_type: &OpenXmlSchemaType,
  raw_child_map: &HashMap<&str, &OpenXmlSchemaTypeChild>,
  type_map: &HashMap<&str, &OpenXmlSchemaType>,
) -> Vec<SchemaTypeChild> {
  let mut variants = Vec::new();

  if schema_type.particle.kind.is_empty() {
    variants.extend(schema_type.children.iter().map(|child| SchemaTypeChild {
      particle_id: String::new(),
      name: child.name.clone(),
      property_name: child.property_name.clone(),
      property_comments: child.property_comments.clone().unwrap_or_default(),
      kind: resolve_child_kind(child.name.as_str(), type_map),
      optional: false,
      repeated: false,
      initial_version: String::new(),
      children: Vec::new(),
    }));
  } else {
    collect_one_choice_variants(
      &schema_type.particle,
      raw_child_map,
      type_map,
      &mut variants,
    );
  }

  if variants.is_empty() {
    return Vec::new();
  }

  let (optional, repeated, initial_version) = particle_cardinality(&schema_type.particle);

  vec![SchemaTypeChild {
    particle_id: String::new(),
    name: String::new(),
    property_name: "children".to_string(),
    property_comments: String::new(),
    kind: SchemaTypeChildKind::Choice,
    optional,
    repeated,
    initial_version,
    children: variants,
  }]
}

fn gen_known_any_choice_children(
  schema_type: &OpenXmlSchemaType,
  type_map: &HashMap<&str, &OpenXmlSchemaType>,
) -> Option<Vec<SchemaTypeChild>> {
  if schema_type.children.is_empty() || !is_any_only_particle(&schema_type.particle) {
    return None;
  }

  let (optional, repeated, initial_version) = any_only_particle_cardinality(&schema_type.particle);
  let mut variants: Vec<SchemaTypeChild> = schema_type
    .children
    .iter()
    .map(|child| SchemaTypeChild {
      particle_id: String::new(),
      name: child.name.clone(),
      property_name: child.property_name.clone(),
      property_comments: child.property_comments.clone().unwrap_or_default(),
      kind: resolve_child_kind(child.name.as_str(), type_map),
      optional: false,
      repeated: false,
      initial_version: String::new(),
      children: Vec::new(),
    })
    .collect();
  variants.push(SchemaTypeChild {
    particle_id: String::new(),
    name: String::new(),
    property_name: "UnknownXml".to_string(),
    property_comments: String::new(),
    kind: SchemaTypeChildKind::Any,
    optional: false,
    repeated: false,
    initial_version: String::new(),
    children: Vec::new(),
  });

  Some(vec![SchemaTypeChild {
    particle_id: String::new(),
    name: String::new(),
    property_name: "children".to_string(),
    property_comments: String::new(),
    kind: SchemaTypeChildKind::Choice,
    optional,
    repeated,
    initial_version,
    children: variants,
  }])
}

fn is_any_only_particle(particle: &OpenXmlSchemaTypeParticle) -> bool {
  match particle.kind.as_str() {
    "Any" => true,
    "Sequence" | "Group" => particle.items.len() == 1 && is_any_only_particle(&particle.items[0]),
    _ => false,
  }
}

fn any_only_particle_cardinality(particle: &OpenXmlSchemaTypeParticle) -> (bool, bool, String) {
  match particle.kind.as_str() {
    "Sequence" | "Group" if particle.items.len() == 1 => {
      any_only_particle_cardinality(&particle.items[0])
    }
    _ => particle_cardinality(particle),
  }
}

fn collect_one_choice_variants(
  particle: &OpenXmlSchemaTypeParticle,
  raw_child_map: &HashMap<&str, &OpenXmlSchemaTypeChild>,
  type_map: &HashMap<&str, &OpenXmlSchemaType>,
  out: &mut Vec<SchemaTypeChild>,
) {
  match particle.kind.as_str() {
    "Choice" => {
      for item in &particle.items {
        collect_choice_variant_children(item, raw_child_map, type_map, out, false, false, false);
      }
    }
    "Group" | "Sequence" => {
      for item in &particle.items {
        collect_one_choice_variants(item, raw_child_map, type_map, out);
      }
    }
    "Any" | "" => {
      collect_choice_variant_children(particle, raw_child_map, type_map, out, false, false, false);
    }
    _ => {}
  }
}

fn collect_choice_children(
  particle: &OpenXmlSchemaTypeParticle,
  raw_child_map: &HashMap<&str, &OpenXmlSchemaTypeChild>,
  type_map: &HashMap<&str, &OpenXmlSchemaType>,
  out: &mut Vec<SchemaTypeChild>,
  inherited_optional: bool,
  inherited_repeated: bool,
  preserve_nested_choice_wrappers: bool,
) {
  let (optional, repeated, initial_version) = particle_cardinality(particle);
  let optional = inherited_optional || optional;
  let repeated = inherited_repeated || repeated;

  match particle.kind.as_str() {
    "Any" => {
      out.push(SchemaTypeChild {
        particle_id: String::new(),
        name: String::new(),
        property_name: "UnknownXml".to_string(),
        property_comments: String::new(),
        kind: SchemaTypeChildKind::Any,
        optional,
        repeated,
        initial_version,
        children: Vec::new(),
      });
    }
    "" => {
      if let Some(child) = schema_child_from_particle(particle, raw_child_map, type_map) {
        out.push(SchemaTypeChild {
          particle_id: String::new(),
          optional: optional || child.optional,
          repeated: repeated || child.repeated,
          ..child
        });
      }
    }
    "Choice" => {
      let mut variants = Vec::new();
      for item in &particle.items {
        collect_choice_variant_children(
          item,
          raw_child_map,
          type_map,
          &mut variants,
          false,
          false,
          preserve_nested_choice_wrappers,
        );
      }
      if !variants.is_empty() {
        out.push(SchemaTypeChild {
          particle_id: String::new(),
          name: String::new(),
          property_name: "children".to_string(),
          property_comments: String::new(),
          kind: SchemaTypeChildKind::Choice,
          optional,
          repeated,
          initial_version,
          children: variants,
        });
      }
    }
    "Group" | "Sequence" => {
      if preserve_nested_choice_wrappers {
        let mut sequence_children = Vec::new();
        for item in &particle.items {
          collect_choice_variant_children(
            item,
            raw_child_map,
            type_map,
            &mut sequence_children,
            false,
            false,
            preserve_nested_choice_wrappers,
          );
        }
        if !sequence_children.is_empty() {
          out.push(SchemaTypeChild {
            particle_id: String::new(),
            name: String::new(),
            property_name: String::new(),
            property_comments: String::new(),
            kind: SchemaTypeChildKind::Sequence,
            optional,
            repeated,
            initial_version,
            children: sequence_children,
          });
        }
      } else {
        for item in &particle.items {
          collect_choice_children(
            item,
            raw_child_map,
            type_map,
            out,
            optional,
            repeated,
            preserve_nested_choice_wrappers,
          );
        }
      }
    }
    _ => {}
  }
}

fn collect_choice_variant_children(
  particle: &OpenXmlSchemaTypeParticle,
  raw_child_map: &HashMap<&str, &OpenXmlSchemaTypeChild>,
  type_map: &HashMap<&str, &OpenXmlSchemaType>,
  out: &mut Vec<SchemaTypeChild>,
  inherited_optional: bool,
  inherited_repeated: bool,
  preserve_nested_choice_wrappers: bool,
) {
  let (optional, repeated, initial_version) = particle_cardinality(particle);
  let optional = inherited_optional || optional;
  let repeated = inherited_repeated || repeated;

  match particle.kind.as_str() {
    "Any" => {
      out.push(SchemaTypeChild {
        particle_id: String::new(),
        name: String::new(),
        property_name: "UnknownXml".to_string(),
        property_comments: String::new(),
        kind: SchemaTypeChildKind::Any,
        optional,
        repeated,
        initial_version,
        children: Vec::new(),
      });
    }
    "" => {
      if let Some(child) = schema_child_from_particle(particle, raw_child_map, type_map) {
        out.push(SchemaTypeChild {
          particle_id: String::new(),
          optional: optional || child.optional,
          repeated: repeated || child.repeated,
          ..child
        });
      }
    }
    "Choice" => {
      let mut variants = Vec::new();
      for item in &particle.items {
        collect_choice_variant_children(
          item,
          raw_child_map,
          type_map,
          &mut variants,
          false,
          false,
          preserve_nested_choice_wrappers,
        );
      }
      normalize_choice_children(&mut variants, !preserve_nested_choice_wrappers);
      if !variants.is_empty() {
        out.push(SchemaTypeChild {
          particle_id: String::new(),
          name: String::new(),
          property_name: String::new(),
          property_comments: String::new(),
          kind: SchemaTypeChildKind::Choice,
          optional,
          repeated,
          initial_version,
          children: variants,
        });
      }
    }
    "Group" | "Sequence" => {
      let mut sequence_children = Vec::new();
      for item in &particle.items {
        collect_choice_variant_children(
          item,
          raw_child_map,
          type_map,
          &mut sequence_children,
          false,
          false,
          preserve_nested_choice_wrappers,
        );
      }
      if !sequence_children.is_empty() {
        if sequence_children.len() == 1 && sequence_children[0].kind == SchemaTypeChildKind::Choice
        {
          let mut child = sequence_children.remove(0);
          child.optional |= optional;
          child.repeated |= repeated;
          child.initial_version =
            effective_version(initial_version.as_str(), child.initial_version.as_str()).to_string();
          out.push(child);
          return;
        }
        out.push(SchemaTypeChild {
          particle_id: String::new(),
          name: String::new(),
          property_name: String::new(),
          property_comments: String::new(),
          kind: SchemaTypeChildKind::Sequence,
          optional,
          repeated,
          initial_version,
          children: sequence_children,
        });
      }
    }
    _ => {}
  }
}

fn normalize_choice_children(
  children: &mut Vec<SchemaTypeChild>,
  flatten_anonymous_choice_wrappers: bool,
) {
  for child in children.iter_mut() {
    normalize_choice_wrappers(child, flatten_anonymous_choice_wrappers);
  }

  if flatten_anonymous_choice_wrappers {
    flatten_anonymous_choice_children(children);
  }
}

fn normalize_choice_wrappers(child: &mut SchemaTypeChild, flatten_anonymous_choice_wrappers: bool) {
  match child.kind {
    SchemaTypeChildKind::Choice => {
      normalize_choice_children(&mut child.children, flatten_anonymous_choice_wrappers)
    }
    SchemaTypeChildKind::Sequence => {
      for nested in child.children.iter_mut() {
        normalize_choice_wrappers(nested, flatten_anonymous_choice_wrappers);
      }
      collapse_single_anonymous_sequence_child(child);
    }
    _ => {}
  }
}

fn flatten_anonymous_choice_children(children: &mut Vec<SchemaTypeChild>) {
  let mut flattened = Vec::with_capacity(children.len());
  let mut used_leaf_names = HashSet::new();
  let mut used_variant_names = HashSet::new();

  for child in children.drain(..) {
    let mut candidate_leafs = Vec::new();
    if collect_flattenable_choice_leafs(&child, &mut candidate_leafs)
      && choice_leaf_names_are_unique(&candidate_leafs, &used_leaf_names)
      && choice_variant_names_are_unique(&candidate_leafs, &used_variant_names)
    {
      for leaf in candidate_leafs {
        track_choice_leaf(&leaf, &mut used_leaf_names, &mut used_variant_names);
        flattened.push(leaf);
      }
    } else {
      track_choice_leaf(&child, &mut used_leaf_names, &mut used_variant_names);
      flattened.push(child);
    }
  }

  *children = flattened;
}

fn collect_flattenable_choice_leafs(
  child: &SchemaTypeChild,
  leafs: &mut Vec<SchemaTypeChild>,
) -> bool {
  if !is_flattenable_choice_wrapper(child) {
    return false;
  }

  let original_len = leafs.len();
  for nested in &child.children {
    if is_required_element_child(nested) {
      leafs.push(nested.clone());
    } else if !collect_flattenable_choice_leafs(nested, leafs) {
      leafs.truncate(original_len);
      return false;
    }
  }

  !child.children.is_empty()
}

fn is_flattenable_choice_wrapper(child: &SchemaTypeChild) -> bool {
  child.kind == SchemaTypeChildKind::Choice
    && child.name.is_empty()
    && child.property_name.is_empty()
    && !child.optional
    && !child.repeated
}

fn is_required_element_child(child: &SchemaTypeChild) -> bool {
  child.kind == SchemaTypeChildKind::Child
    && !child.name.is_empty()
    && !child.optional
    && !child.repeated
    && child.children.is_empty()
}

fn choice_leaf_names_are_unique(
  children: &[SchemaTypeChild],
  used_leaf_names: &HashSet<String>,
) -> bool {
  let mut names = used_leaf_names.clone();
  children
    .iter()
    .all(|child| names.insert(child.name.clone()))
}

fn choice_variant_names_are_unique(
  children: &[SchemaTypeChild],
  used_variant_names: &HashSet<String>,
) -> bool {
  let mut names = used_variant_names.clone();
  children
    .iter()
    .all(|child| names.insert(choice_child_variant_name(child)))
}

fn track_choice_leaf(
  child: &SchemaTypeChild,
  used_leaf_names: &mut HashSet<String>,
  used_variant_names: &mut HashSet<String>,
) {
  if is_required_element_child(child) {
    used_leaf_names.insert(child.name.clone());
    used_variant_names.insert(choice_child_variant_name(child));
  }
}

fn choice_child_variant_name(child: &SchemaTypeChild) -> String {
  if child.name.is_empty() {
    child.property_name.to_upper_camel_case()
  } else {
    let element_qname = child.name.split('/').nth(1).unwrap_or(child.name.as_str());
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
}

fn collapse_single_anonymous_sequence_child(child: &mut SchemaTypeChild) {
  if child.kind != SchemaTypeChildKind::Sequence || child.children.len() != 1 {
    return;
  }

  if !is_anonymous_wrapper(&child.children[0], SchemaTypeChildKind::Sequence) {
    return;
  }

  let mut nested = child.children.remove(0);
  child.optional |= nested.optional;
  child.repeated |= nested.repeated;
  child.initial_version = effective_version(
    child.initial_version.as_str(),
    nested.initial_version.as_str(),
  )
  .to_string();
  child.children = std::mem::take(&mut nested.children);
}

fn is_anonymous_wrapper(child: &SchemaTypeChild, kind: SchemaTypeChildKind) -> bool {
  child.kind == kind
    && child.name.is_empty()
    && child.property_name.is_empty()
    && child.property_comments.is_empty()
}

fn schema_child_from_particle(
  particle: &OpenXmlSchemaTypeParticle,
  raw_child_map: &HashMap<&str, &OpenXmlSchemaTypeChild>,
  type_map: &HashMap<&str, &OpenXmlSchemaType>,
) -> Option<SchemaTypeChild> {
  if particle.name.is_empty() {
    if particle.kind == "Any" {
      return Some(SchemaTypeChild {
        particle_id: String::new(),
        name: String::new(),
        property_name: "UnknownXml".to_string(),
        property_comments: String::new(),
        kind: SchemaTypeChildKind::Any,
        optional: false,
        repeated: false,
        initial_version: String::new(),
        children: Vec::new(),
      });
    }

    return None;
  }

  let kind = resolve_child_kind(particle.name.as_str(), type_map);

  let (property_name, mut property_comments) = raw_child_map
    .get(particle.name.as_str())
    .map(|child| {
      (
        child.property_name.clone(),
        child.property_comments.clone().unwrap_or_default(),
      )
    })
    .unwrap_or_else(|| {
      let fallback_name = type_map
        .get(particle.name.as_str())
        .map(|child_type| child_type.class_name.clone())
        .unwrap_or_else(|| {
          particle
            .name
            .split('/')
            .nth(1)
            .unwrap_or(particle.name.as_str())
            .to_string()
        });
      (fallback_name, String::new())
    });
  if property_comments.is_empty()
    && raw_child_map
      .get(particle.name.as_str())
      .is_none_or(|v| v.property_comments.is_none())
    && let Some(summary) = type_map
      .get(particle.name.as_str())
      .map(|child_type| child_type.summary.as_str())
      .filter(|summary| !summary.is_empty())
  {
    property_comments = summary.to_string();
  }
  let is_collection_wrapper = kind == SchemaTypeChildKind::Child
    && property_name.is_empty()
    && particle.kind == "Sequence"
    && particle.items.len() == 1;

  Some(SchemaTypeChild {
    particle_id: String::new(),
    name: particle.name.clone(),
    property_name,
    property_comments,
    kind,
    optional: particle
      .occurs
      .first()
      .is_some_and(|occur| occur.min.is_none() || occur.min == Some(0)),
    repeated: particle
      .occurs
      .first()
      .is_some_and(|occur| occur.max.is_none() || occur.max.is_some_and(|max| max > 1))
      || is_collection_wrapper,
    initial_version: particle.initial_version.clone(),
    children: Vec::new(),
  })
}

fn particle_cardinality(particle: &OpenXmlSchemaTypeParticle) -> (bool, bool, String) {
  let occurs = particle.occurs.first();
  (
    occurs.is_some_and(|occur| occur.min.is_none() || occur.min == Some(0)),
    occurs.is_some_and(|occur| occur.max.is_none() || occur.max.is_some_and(|max| max > 1)),
    particle.initial_version.clone(),
  )
}

fn mark_sequence_collection_children_repeated(
  schema_type: &OpenXmlSchemaType,
  children: &mut [SchemaTypeChild],
) {
  if schema_type.composite_type != "SdkSequence"
    || schema_type.children.len() != 1
    || children.len() != 1
    || !children[0].property_name.is_empty()
    || !matches!(
      children[0].kind,
      SchemaTypeChildKind::Child | SchemaTypeChildKind::TextChild
    )
  {
    return;
  }

  children[0].repeated = true;
}

fn group_children(children: &mut Vec<SchemaTypeChild>, group: &RepeatableGroup) -> Result<()> {
  let index = |name: &str| {
    children
      .iter()
      .position(|child| child.name == name)
      .ok_or_else(|| format!("missing {name} in {}", group.property_name))
  };
  let first = index(&group.first)?;
  let last = index(&group.last)?;
  if first >= last {
    return Err(format!("invalid {} range", group.property_name).into());
  }
  let variants = children
    .drain(first..=last)
    .map(|mut child| {
      child.repeated = false;
      child
    })
    .collect();
  children.insert(
    first,
    SchemaTypeChild {
      property_name: group.property_name.clone(),
      property_comments: group.property_comments.clone(),
      kind: SchemaTypeChildKind::Choice,
      optional: true,
      repeated: true,
      children: variants,
      ..Default::default()
    },
  );
  Ok(())
}

fn assign_particle_ids(children: &mut [SchemaTypeChild]) {
  assign_particle_ids_with_prefix(children, "");
}

fn assign_particle_ids_with_prefix(children: &mut [SchemaTypeChild], prefix: &str) {
  let mut child_index = 0;
  let mut text_child_index = 0;
  let mut any_index = 0;
  let mut choice_index = 0;
  let mut sequence_index = 0;

  for child in children {
    let segment = match child.kind {
      SchemaTypeChildKind::Child => {
        child_index += 1;
        format!("child_{child_index}")
      }
      SchemaTypeChildKind::TextChild => {
        text_child_index += 1;
        format!("text_child_{text_child_index}")
      }
      SchemaTypeChildKind::Any => {
        any_index += 1;
        format!("any_{any_index}")
      }
      SchemaTypeChildKind::Choice => {
        choice_index += 1;
        format!("choice_{choice_index}")
      }
      SchemaTypeChildKind::Sequence => {
        sequence_index += 1;
        format!("sequence_{sequence_index}")
      }
    };

    child.particle_id = if prefix.is_empty() {
      segment
    } else {
      format!("{prefix}/{segment}")
    };

    assign_particle_ids_with_prefix(&mut child.children, &child.particle_id);
  }
}

fn resolve_child_kind(
  child_name: &str,
  type_map: &HashMap<&str, &OpenXmlSchemaType>,
) -> SchemaTypeChildKind {
  let Some(schema_type) = type_map.get(child_name) else {
    return SchemaTypeChildKind::Child;
  };

  if schema_type.base_class == "OpenXmlLeafTextElement"
    && schema_type.attributes.is_empty()
    && !schema_type.has_xmlns_fields
  {
    SchemaTypeChildKind::TextChild
  } else {
    SchemaTypeChildKind::Child
  }
}

fn resolve_api_kind(
  schema_type: &OpenXmlSchemaType,
  base: Option<&OpenXmlSchemaType>,
) -> SchemaTypeApiKind {
  if (!schema_type.attributes.is_empty() && !schema_type.value_alias)
    || !schema_type.children.is_empty()
  {
    return SchemaTypeApiKind::Struct;
  }

  if schema_type.base_class == "OpenXmlLeafTextElement" {
    return SchemaTypeApiKind::LeafTextWrapper;
  }

  let Some(base_class_type) = base else {
    return SchemaTypeApiKind::Struct;
  };

  if base_class_type.base_class == "OpenXmlLeafTextElement"
    && base_class_type.attributes.is_empty()
    && base_class_type.children.is_empty()
  {
    SchemaTypeApiKind::LeafTextWrapper
  } else {
    SchemaTypeApiKind::Struct
  }
}

fn resolve_kind(
  schema_type: &OpenXmlSchemaType,
  base: Option<&OpenXmlSchemaType>,
) -> SchemaTypeKind {
  match schema_type.base_class.as_str() {
    "OpenXmlLeafTextElement" => SchemaTypeKind::LeafText,
    "OpenXmlLeafElement" => SchemaTypeKind::Leaf,
    "OpenXmlCompositeElement" | "CustomXmlElement" | "OpenXmlPartRootElement" | "SdtElement" => {
      SchemaTypeKind::Composite
    }
    _ if schema_type.is_derived || schema_type.base_class.contains(':') || base.is_some() => {
      SchemaTypeKind::Derived
    }
    _ => SchemaTypeKind::Struct,
  }
}

fn resolve_composite_kind(schema_type: &OpenXmlSchemaType) -> SchemaTypeCompositeKind {
  if schema_type.composite_type == "XsdRepeatableChoice" {
    SchemaTypeCompositeKind::XsdRepeatableChoice
  } else if schema_type.composite_type == "OneSequence" {
    SchemaTypeCompositeKind::OneSequence
  } else if schema_type.composite_type == "OneChoice" {
    SchemaTypeCompositeKind::OneChoice
  } else if schema_type.composite_type == "OneAll" {
    SchemaTypeCompositeKind::OneAll
  } else if schema_type.particle.kind == "Sequence" {
    SchemaTypeCompositeKind::SdkSequence
  } else {
    SchemaTypeCompositeKind::None
  }
}

fn resolve_derived_base_type<'a>(
  schema_type: &OpenXmlSchemaType,
  type_map: &HashMap<&'a str, &'a OpenXmlSchemaType>,
) -> Option<&'a OpenXmlSchemaType> {
  let base_class_type_name = schema_type
    .name
    .find('/')
    .map(|index| &schema_type.name[..index + 1])?;

  if base_class_type_name == schema_type.name {
    return None;
  }

  type_map.get(base_class_type_name).copied()
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::OnceLock;
  fn workspace_schemas() -> &'static [Schema] {
    static SCHEMAS: OnceLock<Vec<Schema>> = OnceLock::new();
    SCHEMAS.get_or_init(|| {
      gen_schemas(&Context::new(&crate::workspace().join("data")).unwrap()).unwrap()
    })
  }

  #[test]
  fn actual_repo_rule_matches_repeatable_choice_types() {
    let schemas = workspace_schemas();

    let matched: Vec<(String, String)> = schemas
      .iter()
      .flat_map(|schema| {
        schema
          .types
          .iter()
          .filter(|schema_type| {
            schema_type.composite_kind == SchemaTypeCompositeKind::XsdRepeatableChoice
          })
          .map(|schema_type| (schema.module_name.clone(), schema_type.name.clone()))
      })
      .collect();

    assert_eq!(
      matched,
      vec![
        (
          "schemas_openxmlformats_org_spreadsheetml_2006_main".to_string(),
          "x:CT_RPrElt/x:rPr".to_string(),
        ),
        (
          "schemas_openxmlformats_org_spreadsheetml_2006_main".to_string(),
          "x:CT_Font/x:font".to_string(),
        ),
      ],
    );

    let font = schemas
      .iter()
      .flat_map(|schema| schema.types.iter())
      .find(|schema_type| schema_type.name == "x:CT_Font/x:font")
      .expect("font");

    assert_eq!(font.kind, SchemaTypeKind::Composite);
  }

  #[test]
  fn backfills_word_run_properties_group_choice_from_xsd() {
    let schemas = workspace_schemas();
    let word_schema = schemas
      .iter()
      .find(|schema| schema.module_name == "schemas_openxmlformats_org_wordprocessingml_2006_main")
      .expect("word schema");
    let run_properties = word_schema
      .types
      .iter()
      .find(|schema_type| schema_type.class_name == "RunProperties")
      .expect("RunProperties");
    let run_properties_choice = run_properties
      .children
      .iter()
      .find(|child| child.property_name == "RunPropertiesChoice")
      .expect("RunPropertiesChoice");

    assert_eq!(run_properties_choice.kind, SchemaTypeChildKind::Choice);
    assert!(run_properties_choice.repeated);
    assert!(
      run_properties_choice
        .children
        .iter()
        .any(|child| child.name == "w:CT_HpsMeasure/w:sz")
    );
    assert!(
      run_properties_choice
        .children
        .iter()
        .any(|child| child.name == "w:CT_OnOff/w:b")
    );
    assert!(
      run_properties_choice
        .children
        .iter()
        .all(|child| !child.name.starts_with("w14:"))
    );

    let paragraph_mark_run_properties = word_schema
      .types
      .iter()
      .find(|schema_type| schema_type.class_name == "ParagraphMarkRunProperties")
      .expect("ParagraphMarkRunProperties");
    assert!(paragraph_mark_run_properties.children.iter().any(|child| {
      child.property_name == "RunPropertiesChoice"
        && child.kind == SchemaTypeChildKind::Choice
        && child.repeated
    }));
  }

  #[test]
  fn mixed_sequence_choice_preserves_direct_child_occurs() {
    let schemas = workspace_schemas();
    let schema_type = schemas
      .iter()
      .find(|schema| schema.module_name == "schemas_microsoft_com_office_powerpoint_2019_12_main")
      .and_then(|schema| {
        schema
          .types
          .iter()
          .find(|schema_type| schema_type.class_name == "TaskHistoryEvent")
      })
      .expect("TaskHistoryEvent");

    let atrbtn = schema_type
      .children
      .iter()
      .find(|child| child.name == "p1912:CT_TaskAssignUnassignUser/p1912:atrbtn")
      .expect("atrbtn child");
    assert_eq!(atrbtn.kind, SchemaTypeChildKind::Child);
    assert!(!atrbtn.optional);
    assert!(!atrbtn.repeated);

    let choice = schema_type
      .children
      .iter()
      .find(|child| child.kind == SchemaTypeChildKind::Choice)
      .expect("choice child");
    assert!(choice.optional);
    assert!(!choice.repeated);
  }

  #[test]
  fn actual_repo_upgrades_on_off_only_elements_from_xsd_except_style_hidden() {
    let schemas = workspace_schemas();

    let word_schema = schemas
      .iter()
      .find(|schema| schema.module_name == "schemas_openxmlformats_org_wordprocessingml_2006_main")
      .expect("word schema");

    let upgraded: HashSet<String> = word_schema
      .types
      .iter()
      .filter(|schema_type| schema_type.name.starts_with("w:CT_OnOff/"))
      .filter(|schema_type| schema_type.base_class == "OnOffType")
      .map(|schema_type| schema_type.class_name.clone())
      .collect();

    for expected in [
      "AutoRedefine",
      "BiDiVisual",
      "CantSplit",
      "FlatBorders",
      "HideMark",
      "LinkedToFile",
      "Locked",
      "NoBorder",
      "NoResizeAllowed",
      "NoWrap",
      "Personal",
      "PersonalCompose",
      "PersonalReply",
      "PrimaryStyle",
      "SemiHidden",
      "TableCellFitText",
      "TableHeader",
      "UnhideWhenUsed",
    ] {
      assert!(upgraded.contains(expected), "missing {expected}");
    }

    let style_hidden = word_schema
      .types
      .iter()
      .find(|schema_type| schema_type.class_name == "StyleHidden")
      .expect("StyleHidden");
    assert_eq!(style_hidden.name, "w:CT_OnOffOnly/w:hidden");
    assert_eq!(style_hidden.base_class, "OnOffOnlyType");
  }

  #[test]
  fn actual_repo_upgrades_measure_attrs_from_xsd_to_simple_union_types() {
    let schemas = workspace_schemas();
    let word_schema = schemas.iter().find(|s| s.prefix == "w").unwrap();
    assert!(
      word_schema
        .types
        .iter()
        .flat_map(|t| &t.attributes)
        .filter(|a| a.r#type.ends_with("MeasureValue"))
        .count()
        >= 19
    );
    let page_size = word_schema
      .types
      .iter()
      .find(|schema_type| schema_type.class_name == "PageSize")
      .expect("PageSize");
    assert_eq!(
      page_size
        .attributes
        .iter()
        .find(|attr| attr.property_name == "Code")
        .expect("PageSize.Code")
        .r#type,
      "UInt16Value"
    );

    let columns = word_schema
      .types
      .iter()
      .find(|schema_type| schema_type.class_name == "Columns")
      .expect("Columns");
    assert_eq!(
      columns
        .attributes
        .iter()
        .find(|attr| attr.property_name == "Space")
        .expect("Columns.Space")
        .r#type,
      "TwipsMeasureValue"
    );

    let drawing_schema = schemas
      .iter()
      .find(|schema| schema.module_name == "schemas_openxmlformats_org_drawingml_2006_main")
      .expect("drawing schema");
    for (class_name, property_name, expected_type) in [
      ("GradientStop", "Position", "PositiveFixedPercentageValue"),
      ("RelativeRectangleType", "Left", "DrawingmlPercentageValue"),
      (
        "NormalAutoFit",
        "FontScale",
        "TextFontScalePercentOrPercentStringValue",
      ),
      (
        "NormalAutoFit",
        "LineSpaceReduction",
        "TextSpacingPercentOrPercentStringValue",
      ),
      (
        "SpacingPercent",
        "Val",
        "TextSpacingPercentOrPercentStringValue",
      ),
    ] {
      let schema_type = drawing_schema
        .types
        .iter()
        .find(|schema_type| schema_type.class_name == class_name)
        .unwrap_or_else(|| panic!("missing drawing type {class_name}"));
      let attr = schema_type
        .attributes
        .iter()
        .find(|attr| attr.property_name == property_name)
        .unwrap_or_else(|| panic!("missing drawing attr {class_name}.{property_name}"));
      assert_eq!(attr.r#type, expected_type, "{class_name}.{property_name}");
    }
  }

  #[test]
  fn actual_repo_upgrades_uniquely_identified_twips_measure_elements_from_xsd() {
    let schemas = workspace_schemas();
    let word_schema = schemas
      .iter()
      .find(|schema| schema.module_name == "schemas_openxmlformats_org_wordprocessingml_2006_main")
      .expect("word schema");

    let default_tab_stop = word_schema
      .types
      .iter()
      .find(|schema_type| schema_type.class_name == "DefaultTabStop")
      .expect("DefaultTabStop");
    assert_eq!(default_tab_stop.name, "w:CT_TwipsMeasure/w:defaultTabStop");
    assert_eq!(default_tab_stop.base_class, "TwipsMeasureType");

    let character_scale = word_schema
      .types
      .iter()
      .find(|schema_type| schema_type.class_name == "CharacterScale")
      .expect("CharacterScale");
    assert_eq!(character_scale.name, "w:CT_TextScale/w:w");
  }

  #[test]
  fn actual_repo_upgrades_table_width_elements_from_xsd_parent_child_rules() {
    let schemas = workspace_schemas();
    let word_schema = schemas
      .iter()
      .find(|schema| schema.module_name == "schemas_openxmlformats_org_wordprocessingml_2006_main")
      .expect("word schema");

    for (class_name, expected_qname) in [
      ("TableCellLeftMargin", "w:CT_TblWidthDxaNil/w:left"),
      ("TableCellRightMargin", "w:CT_TblWidthDxaNil/w:right"),
      ("TableIndentation", "w:CT_TblWidth/w:tblInd"),
    ] {
      let schema_type = word_schema
        .types
        .iter()
        .find(|schema_type| schema_type.class_name == class_name)
        .unwrap_or_else(|| panic!("missing {class_name}"));
      assert_eq!(schema_type.name, expected_qname);
      assert_eq!(schema_type.base_class, "TableWidthType");
      assert_eq!(schema_type.kind, SchemaTypeKind::Derived);
      assert!(schema_type.attributes.is_empty());
    }
  }

  #[test]
  fn actual_repo_models_known_any_children_as_choice_with_any_fallback() {
    let schemas = workspace_schemas();

    let graphic_data = schemas
      .iter()
      .flat_map(|schema| schema.types.iter())
      .find(|schema_type| schema_type.name == "a:CT_GraphicalObjectData/a:graphicData")
      .expect("graphicData schema type");
    let choice = graphic_data
      .children
      .iter()
      .find(|child| child.kind == SchemaTypeChildKind::Choice)
      .expect("graphicData choice");

    assert!(choice.repeated);
    assert!(
      choice
        .children
        .iter()
        .any(|child| child.name == "a:CT_Table/a:tbl")
    );
    assert!(
      choice
        .children
        .iter()
        .any(|child| child.kind == SchemaTypeChildKind::Any)
    );

    let variant = schemas
      .iter()
      .flat_map(|schema| schema.types.iter())
      .find(|schema_type| schema_type.name == "vt:CT_Variant/vt:variant")
      .expect("variant schema type");
    let variant_choice = variant
      .children
      .iter()
      .find(|child| child.kind == SchemaTypeChildKind::Choice)
      .expect("variant choice");
    assert!(
      !variant_choice.repeated,
      "ordinary one-choice variants must not become known-any collections"
    );
  }
}
