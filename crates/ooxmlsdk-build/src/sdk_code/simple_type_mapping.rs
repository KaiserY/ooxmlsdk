use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use heck::ToUpperCamelCase;
use proc_macro2::{Ident, Span, TokenStream};
use quote::quote;
use syn::{GenericArgument, PathArguments, Type, TypePath, parse_str};

use super::codegen_ir::{
  Cardinality, ElementKind, FieldWireDecl, MemberDecl, TypeDecl, TypeKind, TypeRefDecl,
  VariantWireDecl,
};
use super::schemas::schema_qname_element_name;
use super::{SchemaModuleDecl, write_generated_module};
use crate::Result;
use crate::utils::escape_upper_camel_case;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum ValueKind {
  String,
  Base64Binary,
  DateTime,
  Decimal,
  HexBinary,
  Enum,
  U8,
  I8,
  U16,
  I16,
  U32,
  I32,
  U64,
  I64,
  F32,
  F64,
  UniversalMeasure,
  HyphenationZone,
  TwipsMeasure,
  SignedTwipsMeasure,
  HpsMeasure,
  SignedHpsMeasure,
  Coordinate,
  Coordinate32,
  DecimalNumberOrPercent,
  DrawingmlPercentage,
  TextPoint,
  TextBulletSize,
  MeasurementOrPercent,
}

impl ValueKind {
  fn ident(self) -> Ident {
    Ident::new(
      match self {
        Self::String => "String",
        Self::Base64Binary => "Base64Binary",
        Self::DateTime => "DateTime",
        Self::Decimal => "Decimal",
        Self::HexBinary => "HexBinary",
        Self::Enum => "Enum",
        Self::U8 => "U8",
        Self::I8 => "I8",
        Self::U16 => "U16",
        Self::I16 => "I16",
        Self::U32 => "U32",
        Self::I32 => "I32",
        Self::U64 => "U64",
        Self::I64 => "I64",
        Self::F32 => "F32",
        Self::F64 => "F64",
        Self::UniversalMeasure => "UniversalMeasure",
        Self::HyphenationZone => "HyphenationZone",
        Self::TwipsMeasure => "TwipsMeasure",
        Self::SignedTwipsMeasure => "SignedTwipsMeasure",
        Self::HpsMeasure => "HpsMeasure",
        Self::SignedHpsMeasure => "SignedHpsMeasure",
        Self::Coordinate => "Coordinate",
        Self::Coordinate32 => "Coordinate32",
        Self::DecimalNumberOrPercent => "DecimalNumberOrPercent",
        Self::DrawingmlPercentage => "DrawingmlPercentage",
        Self::TextPoint => "TextPoint",
        Self::TextBulletSize => "TextBulletSize",
        Self::MeasurementOrPercent => "MeasurementOrPercent",
      },
      Span::call_site(),
    )
  }
}

struct MappingBuilder<'a> {
  schemas: HashMap<&'a str, &'a SchemaModuleDecl>,
  enums: HashSet<(String, String)>,
  aliases: HashMap<(String, String), &'a TypeRefDecl>,
  type_kinds: BTreeMap<String, BTreeSet<ValueKind>>,
  type_qname_kinds: BTreeMap<(String, String), BTreeSet<ValueKind>>,
  qname_kinds: BTreeMap<String, BTreeSet<ValueKind>>,
}

impl<'a> MappingBuilder<'a> {
  fn new(loaded_schemas: &'a [SchemaModuleDecl]) -> Self {
    let schemas = loaded_schemas
      .iter()
      .map(|schema| (schema.module_name.as_str(), schema))
      .collect();
    let mut enums = HashSet::new();
    let mut aliases = HashMap::new();
    for schema in loaded_schemas {
      let module = schema.module_name.as_str();
      for value in &schema.enums {
        enums.insert((module.to_string(), generated_type_name(&value.rust_name)));
      }
      for ty in &schema.types {
        if ty.kind == TypeKind::LeafTextAlias
          && let Some(xml_content) = &ty.xml_content
        {
          aliases.insert(
            (module.to_string(), generated_type_name(&ty.rust_name)),
            xml_content,
          );
        }
      }
    }
    Self {
      schemas,
      enums,
      aliases,
      type_kinds: BTreeMap::new(),
      type_qname_kinds: BTreeMap::new(),
      qname_kinds: BTreeMap::new(),
    }
  }

  fn collect(mut self) -> Result<Self> {
    for (name, kind) in builtin_value_kinds() {
      self.insert_type(name, *kind);
    }

    let enum_names = self
      .enums
      .iter()
      .map(|(_, name)| name.clone())
      .collect::<Vec<_>>();
    for name in enum_names {
      self.insert_type(&name, ValueKind::Enum);
    }

    let alias_keys = self.aliases.keys().cloned().collect::<Vec<_>>();
    for (module, name) in alias_keys {
      let mut visiting = HashSet::new();
      let kind = self
        .resolve_named(&module, &name, &mut visiting)?
        .ok_or_else(|| format!("unresolved simple-type alias {module}::{name}"))?;
      self.insert_type(&name, kind);
    }

    let modules = self.schemas.keys().copied().collect::<Vec<_>>();
    for module in modules {
      let schema = self.schemas[module];
      for ty in &schema.types {
        if let (Some(qname), Some(xml_content)) = (&ty.xml_qname, &ty.xml_content) {
          self.collect_usage(module, xml_content, qname, false)?;
        }
        for member in &ty.members {
          match member {
            MemberDecl::Field(field) => match &field.wire {
              FieldWireDecl::Attribute { qname, .. } | FieldWireDecl::TextChild { qname } => {
                self.collect_usage(module, &field.type_ref, qname, false)?;
              }
              _ => {}
            },
            MemberDecl::Variant(variant) => {
              if let VariantWireDecl::TextChild { qnames } = &variant.wire {
                for qname in qnames {
                  self.collect_usage(module, &variant.payload, qname, true)?;
                }
              }
            }
          }
        }
      }
    }
    for ((type_name, qname), kinds) in &self.type_qname_kinds {
      if kinds.len() > 1 {
        return Err(
          format!("ambiguous simple-type mapping for ({type_name}, {qname}): {kinds:?}").into(),
        );
      }
    }
    for (qname, kinds) in &self.qname_kinds {
      if kinds.len() > 1 {
        return Err(
          format!("ambiguous choice text simple-type mapping for {qname}: {kinds:?}").into(),
        );
      }
    }
    Ok(self)
  }

  fn collect_usage(
    &mut self,
    module: &str,
    type_ref: &TypeRefDecl,
    qname: &str,
    qname_fallback: bool,
  ) -> Result<()> {
    let type_path = innermost_type_path(&type_ref.rust_type)?;
    if is_xml_namespace_type(&type_path) {
      return Ok(());
    }
    let mut visiting = HashSet::new();
    let kind = self
      .resolve_type_ref(module, type_ref, &mut visiting)?
      .ok_or_else(|| {
        format!(
          "unresolved XML value type {} in {module} for {qname}",
          type_ref.rust_type
        )
      })?;
    let Some(type_name) = type_path.last().cloned() else {
      return Ok(());
    };
    self.insert_type(&type_name, kind);
    let qname = schema_qname_element_name(qname);
    self
      .type_qname_kinds
      .entry((type_name, qname.to_string()))
      .or_default()
      .insert(kind);
    if qname_fallback {
      self
        .qname_kinds
        .entry(qname.to_string())
        .or_default()
        .insert(kind);
    }
    Ok(())
  }

  fn insert_type(&mut self, name: &str, kind: ValueKind) {
    self
      .type_kinds
      .entry(name.to_string())
      .or_default()
      .insert(kind);
  }

  fn resolve_type_ref(
    &self,
    current_module: &str,
    type_ref: &TypeRefDecl,
    visiting: &mut HashSet<(String, String)>,
  ) -> Result<Option<ValueKind>> {
    let path = innermost_type_path(&type_ref.rust_type)?;
    let Some(name) = path.last() else {
      return Ok(None);
    };
    if let Some(kind) = builtin_value_kind(name) {
      return Ok(Some(kind));
    }

    let module_path = type_ref
      .module_path
      .as_deref()
      .map(str::to_string)
      .or_else(|| path_module_path(&path));
    let module = schema_module_from_path(module_path.as_deref()).unwrap_or(current_module);
    self.resolve_named(module, name, visiting)
  }

  fn resolve_named(
    &self,
    module: &str,
    name: &str,
    visiting: &mut HashSet<(String, String)>,
  ) -> Result<Option<ValueKind>> {
    if let Some(kind) = builtin_value_kind(name) {
      return Ok(Some(kind));
    }
    let key = (module.to_string(), generated_type_name(name));
    if self.enums.contains(&key) {
      return Ok(Some(ValueKind::Enum));
    }
    let Some(type_ref) = self.aliases.get(&key) else {
      return Ok(None);
    };
    let key = (module.to_string(), name.to_string());
    if !visiting.insert(key.clone()) {
      return Err(format!("cyclic simple-type alias {module}::{name}").into());
    }
    let kind = self.resolve_type_ref(module, type_ref, visiting)?;
    visiting.remove(&key);
    Ok(kind)
  }
}

fn generated_type_name(name: &str) -> String {
  escape_upper_camel_case(name.to_upper_camel_case())
}

fn innermost_type_path(value: &str) -> Result<Vec<String>> {
  fn visit(ty: &Type) -> Option<Vec<String>> {
    let Type::Path(TypePath { path, .. }) = ty else {
      return None;
    };
    let last = path.segments.last()?;
    if matches!(
      last.ident.to_string().as_str(),
      "Vec" | "Option" | "Box" | "ListValue"
    ) && let PathArguments::AngleBracketed(arguments) = &last.arguments
      && let Some(GenericArgument::Type(inner)) = arguments.args.first()
    {
      return visit(inner);
    }
    Some(
      path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect(),
    )
  }

  let ty: Type = parse_str(value)?;
  Ok(visit(&ty).unwrap_or_default())
}

fn path_module_path(path: &[String]) -> Option<String> {
  (path.len() > 1).then(|| path[..path.len() - 1].join("::"))
}

fn is_xml_namespace_type(path: &[String]) -> bool {
  path == ["crate", "common", "XmlNamespace"]
}

fn schema_module_from_path(path: Option<&str>) -> Option<&str> {
  path?.strip_prefix("crate::schemas::")
}

fn builtin_value_kinds() -> &'static [(&'static str, ValueKind)] {
  &[
    ("str", ValueKind::String),
    ("String", ValueKind::String),
    ("StringValue", ValueKind::String),
    ("Base64BinaryValue", ValueKind::Base64Binary),
    ("DateTimeValue", ValueKind::DateTime),
    ("DecimalValue", ValueKind::Decimal),
    ("HexBinaryValue", ValueKind::HexBinary),
    ("BooleanValue", ValueKind::Enum),
    ("OnOffValue", ValueKind::Enum),
    ("TrueFalseBlankValue", ValueKind::Enum),
    ("TrueFalseValue", ValueKind::Enum),
    ("ByteValue", ValueKind::U8),
    ("u8", ValueKind::U8),
    ("SByteValue", ValueKind::I8),
    ("i8", ValueKind::I8),
    ("UInt16Value", ValueKind::U16),
    ("u16", ValueKind::U16),
    ("Int16Value", ValueKind::I16),
    ("i16", ValueKind::I16),
    ("UInt32Value", ValueKind::U32),
    ("u32", ValueKind::U32),
    ("Int32Value", ValueKind::I32),
    ("i32", ValueKind::I32),
    ("UInt64Value", ValueKind::U64),
    ("u64", ValueKind::U64),
    ("Int64Value", ValueKind::I64),
    ("IntegerValue", ValueKind::I64),
    ("i64", ValueKind::I64),
    ("SingleValue", ValueKind::F32),
    ("f32", ValueKind::F32),
    ("DoubleValue", ValueKind::F64),
    ("f64", ValueKind::F64),
    ("EmuValue", ValueKind::I64),
    ("TwipsValue", ValueKind::I64),
    ("UnsignedDecimalValue", ValueKind::U64),
    ("DrawingmlPercentValue", ValueKind::I32),
    ("WordPercentValue", ValueKind::I64),
    ("DrawingmlAngleValue", ValueKind::I32),
    ("VmlFixedValue", ValueKind::I32),
    ("TextFontSizeValue", ValueKind::I32),
    ("TextSpacingPointValue", ValueKind::I32),
    ("UniversalMeasureValue", ValueKind::UniversalMeasure),
    ("PositiveUniversalMeasureValue", ValueKind::UniversalMeasure),
    ("HyphenationZoneValue", ValueKind::HyphenationZone),
    ("TwipsMeasureValue", ValueKind::TwipsMeasure),
    ("SignedTwipsMeasureValue", ValueKind::SignedTwipsMeasure),
    ("HpsMeasureValue", ValueKind::HpsMeasure),
    ("SignedHpsMeasureValue", ValueKind::SignedHpsMeasure),
    ("CoordinateValue", ValueKind::Coordinate),
    ("PositiveCoordinateValue", ValueKind::Coordinate),
    ("Coordinate32Value", ValueKind::Coordinate32),
    ("PositiveCoordinate32Value", ValueKind::Coordinate32),
    (
      "DecimalNumberOrPercentValue",
      ValueKind::DecimalNumberOrPercent,
    ),
    ("DrawingmlPercentageValue", ValueKind::DrawingmlPercentage),
    (
      "PositiveDrawingmlPercentageValue",
      ValueKind::DrawingmlPercentage,
    ),
    ("FixedPercentageValue", ValueKind::DrawingmlPercentage),
    (
      "PositiveFixedPercentageValue",
      ValueKind::DrawingmlPercentage,
    ),
    (
      "TextFontScalePercentOrPercentStringValue",
      ValueKind::DrawingmlPercentage,
    ),
    (
      "TextSpacingPercentOrPercentStringValue",
      ValueKind::DrawingmlPercentage,
    ),
    ("TextPointValue", ValueKind::TextPoint),
    ("TextBulletSizeValue", ValueKind::TextBulletSize),
    ("TextBulletSizePercentValue", ValueKind::I32),
    ("TextBulletSizeDecimalValue", ValueKind::I32),
    ("MeasurementOrPercentValue", ValueKind::MeasurementOrPercent),
  ]
}

fn builtin_value_kind(name: &str) -> Option<ValueKind> {
  builtin_value_kinds()
    .iter()
    .find_map(|(candidate, kind)| (*candidate == name).then_some(*kind))
}

fn unique_entries<K: Clone + Ord>(
  entries: &BTreeMap<K, BTreeSet<ValueKind>>,
) -> impl Iterator<Item = (K, ValueKind)> + '_ {
  entries
    .iter()
    .filter(|(_, kinds)| kinds.len() == 1)
    .map(|(key, kinds)| (key.clone(), *kinds.first().expect("one value kind")))
}

fn kind_tokens(kind: ValueKind) -> TokenStream {
  let ident = kind.ident();
  quote! { ValueKind::#ident }
}

// Match only complete, attribute-only leaves. A derived leaf can use its
// local base unchanged. Overriding fields and composite content stay local.
fn attribute_readers(schemas: &[SchemaModuleDecl]) -> BTreeMap<String, Vec<(&str, String)>> {
  let mut seen = HashSet::new();
  let mut ambiguous = HashSet::new();
  let mut candidates = Vec::new();
  for schema in schemas {
    let types = schema
      .types
      .iter()
      .map(|ty| (ty.rust_name.as_str(), ty))
      .collect::<HashMap<_, _>>();
    let mut groups = HashMap::new();
    for ty in &schema.types {
      let Some(tag) = ty.xml_qname.as_deref().map(schema_qname_element_name) else {
        continue;
      };
      let key = (tag, generated_type_name(&ty.rust_name));
      if !seen.insert(key.clone()) {
        ambiguous.insert(key.clone());
      }
      if ty.is_abstract
        || ty.kind != TypeKind::ElementStruct
        || ty.xml_content.is_some()
        || ty.support.has_extra_support_fields()
        || ty.support.has_xml_header
        || tag.is_empty()
        // Only page margins accept bare fractional twips.
        || tag == "w:pgMar"
      {
        continue;
      }
      let leaf = if ty.element_kind == Some(ElementKind::Derived)
        && ty.members.is_empty()
        && ty.base_module_path.is_none()
        && let Some(base) = ty
          .base_rust_name
          .as_deref()
          .and_then(|name| types.get(name))
      {
        *base
      } else {
        ty
      };
      if leaf.element_kind != Some(ElementKind::Leaf) || leaf.members.is_empty() {
        continue;
      }
      // Include aliases, list parsing, empty-value policy and the resolved
      // Rust type. Validators are emitted separately for each public type.
      let shape = leaf
        .members
        .iter()
        .map(|member| {
          let MemberDecl::Field(field) = member else {
            return None;
          };
          matches!(field.wire, FieldWireDecl::Attribute { .. }).then_some((
            &field.rust_name,
            &field.wire,
            field.cardinality,
            &field.type_ref,
          ))
        })
        .collect::<Option<Vec<_>>>();
      if let Some(shape) = shape {
        groups.entry(shape).or_insert_with(Vec::new).push(key);
      }
    }
    candidates.extend(groups.into_values().filter(|group| group.len() > 1));
  }

  // A derive can see the tag and type, but not the enclosing module.
  let mut readers = BTreeMap::<String, Vec<_>>::new();
  for mut group in candidates {
    group.retain(|key| !ambiguous.contains(key));
    if group.len() > 1 {
      readers.entry(group[0].1.clone()).or_default().extend(group);
    }
  }
  for keys in readers.values_mut() {
    keys.sort_unstable();
  }
  readers
}

// Resolve the hot table fields while the schema still distinguishes types
// sharing one tag, e.g. worksheet cells and calculation-chain entries.
fn table_hints(schemas: &[SchemaModuleDecl]) -> TokenStream {
  fn tag(ty: &TypeDecl) -> &str {
    schema_qname_element_name(ty.xml_qname.as_deref().unwrap_or_default())
  }

  fn children(ty: &TypeDecl, repeated: bool) -> impl Iterator<Item = &str> {
    ty.members.iter().filter_map(move |member| {
      let MemberDecl::Field(field) = member else {
        return None;
      };
      (matches!(field.wire, FieldWireDecl::Child { .. })
        && (field.cardinality == Cardinality::Many) == repeated
        && field.type_ref.module_path.is_none())
      .then_some(field.type_ref.rust_type.as_str())
    })
  }

  fn key(ty: &TypeDecl) -> (&str, String) {
    (tag(ty), generated_type_name(&ty.rust_name))
  }

  let mut hints = BTreeMap::new();
  for schema in schemas {
    if schema.prefix == "visio" {
      for cell in schema.types.iter().filter(|ty| tag(ty) == "visio:Cell") {
        hints.insert(key(cell), quote! { TableHint::Cell("V", None) });
      }
    }
    if schema.prefix != "x" {
      continue;
    }
    let types = schema
      .types
      .iter()
      .map(|ty| (generated_type_name(&ty.rust_name), ty))
      .collect::<HashMap<_, _>>();
    let lookup = |name: &str| types.get(name).copied();
    for row in schema.types.iter().filter(|ty| tag(ty) == "x:row") {
      // Both worksheets and external sheets have rows of cells. Follow the
      // cell's value to the shared text type behind its typed wrapper.
      for cell in children(row, true).filter_map(lookup) {
        let cell_tag = tag(cell);
        for value in children(cell, false).filter_map(lookup) {
          if tag(value) == "x:v"
            && value.base_module_path.is_none()
            && let Some(base) = value.base_rust_name.as_deref().and_then(lookup)
            && base
              .xml_content
              .as_ref()
              .is_some_and(|c| c.rust_type == "StringValue")
          {
            hints.insert(key(row), quote! { TableHint::Row(#cell_tag) });
            // A bare value can bypass the attribute loop only when omitting
            // every attribute gives exactly the default leaf.
            let text = if value.wraps_text_base(base)
              && !base.support.has_extra_support_fields()
              && base.members.iter().all(|member| {
                matches!(
                  member,
                  MemberDecl::Field(field) if field.cardinality == Cardinality::Optional
                    && matches!(field.wire, FieldWireDecl::Attribute { .. })
                )
              }) {
              let tag = tag(value);
              let inner = generated_type_name(&base.rust_name);
              quote! { Some((#tag, #inner)) }
            } else {
              quote! { None }
            };
            hints.insert(key(cell), quote! { TableHint::Cell("r", #text) });
            hints.insert(key(base), quote! { TableHint::Text });
          }
        }
      }
    }
  }
  let arms = hints.into_iter().map(|((tag, name), hint)| {
    quote! { #tag if ident == #name => #hint, }
  });
  quote! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum TableHint {
      None,
      Row(&'static str),
      Cell(&'static str, Option<(&'static str, &'static str)>),
      Text,
    }
    pub(crate) fn table_hint(qname: &str, ident: &syn::Ident) -> TableHint {
      match qname {
        #( #arms )*
        _ => TableHint::None,
      }
    }
  }
}

pub(super) fn write_simple_type_mapping(
  loaded_schemas: &[SchemaModuleDecl],
  out_dir: &Path,
) -> Result<()> {
  let mapping = MappingBuilder::new(loaded_schemas).collect()?;
  let table_hints = table_hints(loaded_schemas);
  let readers = attribute_readers(loaded_schemas)
    .into_iter()
    .map(|(owner, keys)| {
      let keys = keys
        .into_iter()
        .map(|(tag, ident)| quote! { (#tag, #ident) });
      quote! { #(#keys)|* => Some(#owner), }
    });
  // Text aliases are written inline by their parent. Keep the declaration
  // on the child so an absent optional value adds no namespace to the parent.
  let mut aliases = BTreeMap::new();
  for ty in loaded_schemas.iter().flat_map(|s| &s.types) {
    if ty.kind == TypeKind::LeafTextAlias
      && let Some(name) = &ty.xml_qname
    {
      let tag = schema_qname_element_name(name);
      let prefixes = &ty.support.extra_xmlns;
      if aliases
        .insert(tag, prefixes)
        .is_some_and(|old| old != prefixes)
      {
        return Err(format!("{tag}: conflicting text child namespaces").into());
      }
    }
  }
  let text_namespaces = aliases
    .into_iter()
    .filter(|(_, prefixes)| !prefixes.is_empty())
    .map(|(tag, prefixes)| quote! { #tag => &[#(#prefixes),*], });

  let type_arms = unique_entries(&mapping.type_kinds).map(|(name, kind)| {
    let kind = kind_tokens(kind);
    quote! { #name => Some(#kind), }
  });
  let ambiguous_types = mapping
    .type_kinds
    .iter()
    .filter_map(|(name, kinds)| (kinds.len() > 1).then_some(name.as_str()))
    .collect::<HashSet<_>>();
  let type_qname_arms = unique_entries(&mapping.type_qname_kinds)
    .filter(|((name, _), _)| ambiguous_types.contains(name.as_str()))
    .map(|((name, qname), kind)| {
      let kind = kind_tokens(kind);
      quote! { (#name, #qname) => Some(#kind), }
    });
  let qname_arms = unique_entries(&mapping.qname_kinds).map(|(qname, kind)| {
    let kind = kind_tokens(kind);
    quote! { #qname => Some(#kind), }
  });

  let tokens = quote! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum ValueKind {
      String,
      Base64Binary,
      DateTime,
      Decimal,
      HexBinary,
      Enum,
      U8,
      I8,
      U16,
      I16,
      U32,
      I32,
      U64,
      I64,
      F32,
      F64,
      UniversalMeasure,
      HyphenationZone,
      TwipsMeasure,
      SignedTwipsMeasure,
      HpsMeasure,
      SignedHpsMeasure,
      Coordinate,
      Coordinate32,
      DecimalNumberOrPercent,
      DrawingmlPercentage,
      TextPoint,
      TextBulletSize,
      MeasurementOrPercent,
    }

    impl ValueKind {
      pub(crate) const fn canonical_type_name(self) -> &'static str {
        match self {
          Self::String => "StringValue",
          Self::Base64Binary => "Base64BinaryValue",
          Self::DateTime => "DateTimeValue",
          Self::Decimal => "DecimalValue",
          Self::HexBinary => "HexBinaryValue",
          Self::Enum => "__SdkEnum",
          Self::U8 => "ByteValue",
          Self::I8 => "SByteValue",
          Self::U16 => "UInt16Value",
          Self::I16 => "Int16Value",
          Self::U32 => "UInt32Value",
          Self::I32 => "Int32Value",
          Self::U64 => "UInt64Value",
          Self::I64 => "Int64Value",
          Self::F32 => "SingleValue",
          Self::F64 => "DoubleValue",
          Self::UniversalMeasure => "UniversalMeasureValue",
          Self::HyphenationZone => "HyphenationZoneValue",
          Self::TwipsMeasure => "TwipsMeasureValue",
          Self::SignedTwipsMeasure => "SignedTwipsMeasureValue",
          Self::HpsMeasure => "HpsMeasureValue",
          Self::SignedHpsMeasure => "SignedHpsMeasureValue",
          Self::Coordinate => "CoordinateValue",
          Self::Coordinate32 => "Coordinate32Value",
          Self::DecimalNumberOrPercent => "DecimalNumberOrPercentValue",
          Self::DrawingmlPercentage => "DrawingmlPercentageValue",
          Self::TextPoint => "TextPointValue",
          Self::TextBulletSize => "TextBulletSizeValue",
          Self::MeasurementOrPercent => "MeasurementOrPercentValue",
        }
      }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) struct ValueShape {
      pub(crate) kind: ValueKind,
      pub(crate) list: bool,
    }

    fn kind_by_type_name(name: &str) -> Option<ValueKind> {
      match name {
        #( #type_arms )*
        _ => None,
      }
    }

    fn kind_by_type_and_qname(name: &str, qname: &str) -> Option<ValueKind> {
      match (name, qname) {
        #( #type_qname_arms )*
        _ => None,
      }
    }

    fn kind_by_qname(qname: &str) -> Option<ValueKind> {
      match qname {
        #( #qname_arms )*
        _ => None,
      }
    }

    #table_hints

    pub(crate) fn attribute_reader(qname: &str, ident: &syn::Ident) -> Option<&'static str> {
      match (qname, ident.to_string().as_str()) {
        #(#readers)*
        _ => None,
      }
    }

    pub(crate) fn text_child_xmlns(qname: &str) -> &'static [&'static str] {
      match qname {
        #(#text_namespaces)*
        _ => &[],
      }
    }

    pub(crate) fn resolve(
      type_name: Option<&str>,
      qname: &str,
      list: bool,
    ) -> Option<ValueShape> {
      let kind = type_name
        .and_then(|name| {
          kind_by_type_and_qname(name, qname).or_else(|| kind_by_type_name(name))
        })
        .or_else(|| kind_by_qname(qname))?;
      Some(ValueShape {
        kind,
        list,
      })
    }
  };

  write_generated_module(&out_dir.join("simple_type_mapping.rs"), tokens)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::sdk_code::codegen_ir::FieldDecl;

  #[test]
  fn shared_readers_require_the_same_wire_rules_and_an_unambiguous_type() {
    let leaf = |name: &str, optional: bool, aliases: Vec<String>| TypeDecl {
      rust_name: name.into(),
      xml_qname: Some(format!("t:Type/t:{name}")),
      element_kind: Some(ElementKind::Leaf),
      members: vec![MemberDecl::Field(FieldDecl {
        rust_name: "value".into(),
        wire: FieldWireDecl::Attribute {
          qname: ":value".into(),
          list: false,
          read_aliases: aliases,
          empty_as_none: false,
        },
        cardinality: if optional {
          Cardinality::Optional
        } else {
          Cardinality::One
        },
        ..Default::default()
      })],
      ..Default::default()
    };
    let first = SchemaModuleDecl {
      types: vec![
        leaf("Both", true, vec![]),
        leaf("First", true, vec![]),
        leaf("Second", true, vec![]),
        leaf("Required", false, vec![]),
        leaf("Alias", true, vec![":old".into()]),
      ],
      ..Default::default()
    };
    let second = SchemaModuleDecl {
      types: vec![leaf("Both", true, vec![]), leaf("Other", true, vec![])],
      ..Default::default()
    };
    let schemas = [first, second];
    let readers = attribute_readers(&schemas);
    assert_eq!(readers.len(), 1);
    assert_eq!(
      readers["First"],
      [("t:First", "First".into()), ("t:Second", "Second".into())]
    );
  }
}
