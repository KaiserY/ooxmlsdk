use heck::{ToSnakeCase, ToUpperCamelCase};
use proc_macro2::TokenStream;
use quote::quote;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use syn::{Ident, ItemMod, parse_str, parse2};

use crate::Result;
use crate::model::types::Namespace;
use crate::sdk_code::codegen_ir::SchemaModuleDecl;
use crate::sdk_code::part_codegen_ir::PartModuleDecl;
use crate::sdk_code::parts::{gen_part_module, gen_parts_mod};
use crate::sdk_code::schemas::{TypeContainmentGraph, gen_schema_from_ir_with_type_graph};
use crate::utils::{escape_snake_case, escape_upper_camel_case};

pub mod codegen_ir;
pub mod codegen_ir_builder;
pub mod helpers;
pub mod part_codegen_ir;
pub mod parts;
pub mod schemas;
pub mod simple_type_mapping;
pub mod versioning;

pub(crate) const FILE_HEADER: &str = r#"//
// -----------------------------------------------------------------------------
//  THIS FILE WAS @generated AUTOMATICALLY. DO NOT MODIFY THIS FILE MANUALLY.
// -----------------------------------------------------------------------------
//
"#;

pub(crate) fn write(model: &crate::model::Model, runtime: &Path, derive: &Path) -> Result<()> {
  write_schemas(&model.schemas, runtime)?;
  write_parts(&model.parts, runtime)?;
  write_namespaces(&model.namespaces, &model.schemas, runtime, derive)?;
  simple_type_mapping::write_simple_type_mapping(&model.schemas, derive)
}

fn write_schemas(schemas: &[SchemaModuleDecl], out_dir_path: &Path) -> Result<()> {
  let out_schemas_dir_path = out_dir_path.join("schemas");
  fs::create_dir_all(&out_schemas_dir_path)?;
  let schema_graph = TypeContainmentGraph::from_modules(&schemas.iter().collect::<Vec<_>>());

  let mut schemas_mod_list: Vec<ItemMod> = vec![];
  let mut schema_alias_mod_list: Vec<ItemMod> = vec![];
  let module_names = schemas
    .iter()
    .map(|loaded| loaded.module_name.as_str())
    .collect::<HashSet<_>>();
  let mut alias_names = HashSet::new();

  for schema in schemas {
    let schema_path = out_schemas_dir_path.join(format!("{}.rs", schema.module_name));
    let schema_tokens = gen_schema_from_ir_with_type_graph(schema, &schema_graph)
      .map_err(|err| format!("failed to generate schema {}: {err:?}", schema.module_name))?;
    let syntax = parse_module(&schema_path, schema_tokens)?;
    let schema_has_public_items = generated_schema_has_public_items(&syntax);
    write_module(&schema_path, &syntax)?;

    push_module_decl(&mut schemas_mod_list, &schema.module_name)?;

    if let Some(alias_name) = schema_prefix_alias_name(schema) {
      if module_names.contains(alias_name.as_str()) || !alias_names.insert(alias_name.clone()) {
        return Err(
          format!(
            "schema prefix alias {alias_name} for module {} collides with an existing schema module or alias",
            schema.module_name
          )
          .into(),
        );
      }
      push_schema_alias_decl(
        &mut schema_alias_mod_list,
        &alias_name,
        &schema.module_name,
        schema_has_public_items,
      )?;
    }
  }

  let token_stream: TokenStream = quote! {
    #( #schemas_mod_list )*
    #( #schema_alias_mod_list )*
  };
  let schemas_mod_path = out_dir_path.join("schemas.rs");
  write_generated_module(&schemas_mod_path, token_stream)?;

  Ok(())
}

fn write_parts(parts: &[PartModuleDecl], out_dir_path: &Path) -> Result<()> {
  let out_parts_dir_path = out_dir_path.join("parts");
  fs::create_dir_all(&out_parts_dir_path)?;

  for part in parts {
    let part_path = out_parts_dir_path.join(format!("{}.rs", part.module_name));
    write_generated_module(
      &part_path,
      gen_part_module(part)
        .map_err(|err| format!("failed to generate part {}: {err}", part.module_name))?,
    )?;
  }
  write_generated_module(
    &out_parts_dir_path.join("extended_part.rs"),
    quote! {
      #[derive(Clone, Debug, Eq, Hash, PartialEq)]
        pub struct ExtendedPart {
          pub(crate) key: crate::common::PartKey,
        }
      impl crate::sdk::SdkPartDescriptor for ExtendedPart {
        const KIND: crate::parts::PartKind = crate::parts::PartKind::ExtendedPart;
        const RELATIONSHIP_TYPE: &'static str = "";
        const PATH_PREFIX: &'static str = "";
        const CONTENT_TYPE: &'static str = "";
        const TARGET_NAME: &'static str = "extendedPart";
        const EXTENSION: &'static str = "";
      }

      impl crate::private::SdkPartHandle for ExtendedPart {
        #[inline]
        fn from_part_key(part_key: crate::common::PartKey) -> Self {
          Self { key: part_key }
        }

        #[inline]
        fn part_key(&self) -> crate::common::PartKey {
          self.key
        }
      }

      impl crate::sdk::SdkPart for ExtendedPart {
        const CHILD_PART_CONSTRAINTS: &'static [crate::sdk::PartConstraint] = &[];
        const ALLOWS_ANY_CHILD_PART: bool = true;

        #[inline]
        fn child_part_constraint(
          _kind: crate::parts::PartKind,
        ) -> Option<crate::sdk::PartConstraint> {
          None
        }
      }
    },
  )?;

  write_generated_module(&out_dir_path.join("parts.rs"), gen_parts_mod(parts)?)?;

  Ok(())
}

// Most element versions come from their namespace. A few elements were
// added later. Resolve shared names (e.g. w:start under w:lvl vs w:tcMar)
// using the schema's direct child edges, before typed child dispatch.
fn element_versions(schemas: &[SchemaModuleDecl]) -> Result<TokenStream> {
  use codegen_ir::{FieldWireDecl, MemberDecl, TypeKind};
  use schemas::schema_qname_element_name as element;
  use std::collections::{BTreeMap, BTreeSet};
  fn name(qname: &str) -> Result<TokenStream> {
    let (prefix, local) = element(qname)
      .split_once(':')
      .ok_or_else(|| format!("missing prefix in {qname}"))?;
    let bytes = syn::LitByteStr::new(local.as_bytes(), proc_macro2::Span::call_site());
    Ok(quote! {(#prefix,#bytes)})
  }
  let mut types = BTreeMap::<_, BTreeSet<_>>::new();
  let mut parents = BTreeMap::<_, BTreeSet<_>>::new();
  let mut versions = BTreeMap::new();
  for ty in schemas.iter().flat_map(|s| &s.types) {
    let Some(qname) = ty
      .xml_qname
      .as_deref()
      .filter(|_| ty.kind == TypeKind::ElementStruct)
    else {
      continue;
    };
    types.entry(element(qname)).or_default().insert(qname);
    if let Some(version) = ty.support.element_version_override.as_deref() {
      if Some(version) != ty.version.as_deref() {
        return Err(format!("inconsistent element version for {qname}").into());
      }
      versions.insert(qname, version);
    }
    for member in &ty.members {
      if let MemberDecl::Field(field) = member
        && let FieldWireDecl::Child { qname: child } = &field.wire
      {
        parents.entry(child.as_str()).or_default().insert(qname);
      }
    }
  }
  let mut arms = Vec::new();
  for (qname, version) in versions {
    let key = name(qname)?;
    let version: Ident = parse_str(version)?;
    let value = quote! {Some(crate::sdk::FileFormatVersion::#version)};
    if types[element(qname)].len() == 1 {
      arms.push(quote! {#key=>#value,});
      continue;
    }
    // An unreferenced type cannot identify an occurrence of a shared name.
    for parent in parents.get(qname).into_iter().flatten() {
      let p = name(parent)?;
      if types[element(parent)].len() == 1 {
        arms.push(quote! {#key if ancestor(0,#p)=>#value,});
      } else {
        for grandparent in parents.get(parent).into_iter().flatten() {
          let gp = name(grandparent)?;
          arms.push(quote! {#key if ancestor(0,#p)&&ancestor(1,#gp)=>#value,});
        }
      }
    }
  }
  Ok(quote! {
    #[cfg(feature="parts")]
    pub(crate) fn element_version_override(prefix:&str,local:&[u8],ancestor:impl Fn(usize,(&str,&[u8]))->bool)->Option<crate::sdk::FileFormatVersion>{
      match (prefix,local) {
        #(#arms)*
        _=>None,
      }
    }
  })
}

fn write_namespaces(
  namespaces: &[Namespace],
  schemas: &[SchemaModuleDecl],
  runtime: &Path,
  derive: &Path,
) -> Result<()> {
  let mut prefix_arms = Vec::new();
  let mut versions = std::collections::BTreeMap::<_, Vec<_>>::new();
  let mut known_namespace_variants = Vec::new();
  let mut schema_namespace_arms = Vec::new();
  let mut seen = HashSet::new();
  for namespace in namespaces {
    let prefix = if namespace.wire_prefix.is_empty() {
      &namespace.prefix
    } else {
      &namespace.wire_prefix
    };
    let uri = &namespace.uri;
    let aliases = &namespace.read_aliases;
    let variant = namespace_variant_name(&namespace.prefix);
    if !seen.insert(variant.clone()) {
      return Err(format!("ambiguous namespace name {variant}").into());
    }
    let ident: Ident = parse_str(&variant)?;
    known_namespace_variants.push(quote! {
      #[sdk(#prefix, #uri)]
      #( #[sdk_alias(#aliases)] )*
      #ident,
    });
    if !namespace.schema_prefix.is_empty() {
      let target: Ident = parse_str(&namespace_variant_name(&namespace.schema_prefix))?;
      schema_namespace_arms.push(quote! { Self::#ident => Self::#target, });
    }
    // A preview may use the finalized prefix on the wire. Resolve that
    // prefix to the primary URI, while retaining the preview URI on read.
    if namespace.wire_prefix.is_empty() {
      prefix_arms.push(quote! { #prefix => (#uri, #variant), });
    }
    let version = if namespace.version.is_empty() {
      "Office2007"
    } else {
      namespace.version.as_str()
    };
    versions.entry(version).or_default().push(ident);
  }

  let overrides = element_versions(schemas)?;
  let mut version_arms = Vec::new();
  for (version, variants) in versions {
    let version: Ident = parse_str(version)?;
    version_arms.push(quote! {
      #(XmlKnownNamespace::#variants)|* => crate::sdk::FileFormatVersion::#version,
    });
  }
  write_generated_module(
    &runtime.join("namespaces.rs"),
    quote! {
      #[repr(u16)]
      #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, ooxmlsdk_derive::SdkXmlNamespace)]
      pub enum XmlKnownNamespace {
        #( #known_namespace_variants )*
      }

      impl Default for XmlKnownNamespace {
        #[inline]
        fn default() -> Self {
          Self::A
        }
      }

      impl XmlKnownNamespace {
        #[inline]
        pub(crate) const fn schema_namespace(self) -> Self {
          match self {
            #( #schema_namespace_arms )*
            namespace => namespace,
          }
        }
      }

      #overrides
      #[cfg(feature = "parts")]
      pub(crate) fn minimum_version_by_uri(
        uri: &[u8],
      ) -> Option<crate::sdk::FileFormatVersion> {
        Some(match XmlKnownNamespace::from_compatible_uri_bytes(uri)? {
          #(#version_arms)*
        })
      }
    },
  )?;
  write_generated_module(
    &derive.join("namespaces.rs"),
    quote! {
      pub(crate) struct Namespace {
        pub(crate) uri: &'static str,
        pub(crate) variant: &'static str,
      }

      pub(crate) fn by_prefix(prefix: &str) -> Option<Namespace> {
        let (uri, variant) = match prefix {
          #( #prefix_arms )*
          _ => return None,
        };
        Some(Namespace { uri, variant })
      }
    },
  )
}

fn namespace_variant_name(prefix: &str) -> String {
  let mut name = prefix.to_upper_camel_case();
  if name.is_empty() {
    name.push_str("Default");
  }
  escape_upper_camel_case(name)
}

fn write_generated_module(path: &Path, token_stream: TokenStream) -> Result<()> {
  write_module(path, &parse_module(path, token_stream)?)
}

fn parse_module(path: &Path, tokens: TokenStream) -> Result<syn::File> {
  parse2(tokens)
    .map_err(|err| format!("failed to parse generated module {}: {err}", path.display()).into())
}

fn write_module(path: &Path, syntax_tree: &syn::File) -> Result<()> {
  let formatted = prettyplease::unparse(syntax_tree);
  fs::write(path, format!("{FILE_HEADER}\n{formatted}"))?;
  Ok(())
}

fn push_module_decl(mod_list: &mut Vec<ItemMod>, module_name: &str) -> Result<()> {
  let module_ident: Ident = parse_str(module_name)?;
  mod_list.push(parse2(quote! {
    pub mod #module_ident;
  })?);
  Ok(())
}

fn push_schema_alias_decl(
  mod_list: &mut Vec<ItemMod>,
  alias_name: &str,
  module_name: &str,
  has_public_items: bool,
) -> Result<()> {
  let alias_ident: Ident = parse_str(alias_name)?;
  let module_ident: Ident = parse_str(module_name)?;
  let reexport = if has_public_items {
    quote! {
      pub use super::#module_ident::*;
    }
  } else {
    quote! {}
  };
  mod_list.push(parse2(quote! {
    pub mod #alias_ident {
      #reexport
    }
  })?);
  Ok(())
}

fn generated_schema_has_public_items(syntax_tree: &syn::File) -> bool {
  syntax_tree.items.iter().any(|item| match item {
    syn::Item::Const(item) => matches!(item.vis, syn::Visibility::Public(_)),
    syn::Item::Enum(item) => matches!(item.vis, syn::Visibility::Public(_)),
    syn::Item::Fn(item) => matches!(item.vis, syn::Visibility::Public(_)),
    syn::Item::Mod(item) => matches!(item.vis, syn::Visibility::Public(_)),
    syn::Item::Static(item) => matches!(item.vis, syn::Visibility::Public(_)),
    syn::Item::Struct(item) => matches!(item.vis, syn::Visibility::Public(_)),
    syn::Item::Trait(item) => matches!(item.vis, syn::Visibility::Public(_)),
    syn::Item::TraitAlias(item) => matches!(item.vis, syn::Visibility::Public(_)),
    syn::Item::Type(item) => matches!(item.vis, syn::Visibility::Public(_)),
    syn::Item::Union(item) => matches!(item.vis, syn::Visibility::Public(_)),
    syn::Item::Use(item) => matches!(item.vis, syn::Visibility::Public(_)),
    _ => false,
  })
}

fn schema_prefix_alias_name(schema: &SchemaModuleDecl) -> Option<String> {
  let prefix = schema.prefix.trim();
  if prefix.is_empty() {
    return None;
  }

  Some(escape_snake_case(prefix.to_snake_case()))
}
