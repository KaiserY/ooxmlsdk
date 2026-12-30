//! Merge sparse compatibility rules into a schema *before* code generation.
//! Every selector must have the stated cardinality. Upstream changes that
//! invalidate an edit should surface during sync, not silently change the SDK.
use serde::Deserialize;

use crate::{Result, metadata::open_xml::*};
use std::collections::HashSet;

type Attribute = OpenXmlSchemaTypeAttribute;
type Particle = OpenXmlSchemaTypeParticle;
type Occur = OpenXmlSchemaTypeParticleOccur;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
pub(super) struct Extensions {
  enums: Vec<EnumEdit>,
  add_types: Vec<NewType>,
  xmlns: Vec<String>,
  alternate_content_choices: Vec<String>,
  types: Vec<TypeEdit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct EnumEdit {
  name: String,
  #[serde(deserialize_with = "crate::metadata::declared")]
  add_facets: Vec<OpenXmlSchemaEnumFacet>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct NewType {
  name: String,
  class_name: String,
  summary: String,
  base_class: String,
  version: Option<String>,
  #[serde(default)]
  text_value_type: String,
  #[serde(default)]
  #[serde(deserialize_with = "crate::metadata::declared")]
  attributes: Vec<Attribute>,
  #[serde(default)]
  children: Vec<NewChild>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
struct TypeEdit {
  name: String,
  derived_from: String,
  count: Option<usize>,
  base_class: Option<String>,
  mce: Option<MarkupCompatibility>,
  binding: Option<ElementBinding>,
  text_value_type: Option<String>,
  extra_xmlns: Vec<String>,
  boxed_children: Vec<String>,
  attributes: Vec<AttributeEdit>,
  #[serde(deserialize_with = "crate::metadata::declared")]
  add_attributes: Vec<Attribute>,
  children: Vec<ChildEdit>,
  add_children: Vec<NewChild>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct AttributeEdit {
  q_name: String,
  override_q_name: Option<String>,
  from_type: Option<String>,
  r#type: Option<String>,
  required: Option<bool>,
  #[serde(default)]
  remove_required_validator: bool,
  #[serde(default)]
  read_aliases: Vec<String>,
  #[serde(default)]
  empty_as_none: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct ChildEdit {
  name: String,
  override_name: Option<String>,
  optional: Option<bool>,
  repeated: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct NewChild {
  name: String,
  property_name: String,
  #[serde(default)]
  property_comments: String,
  #[serde(default)]
  optional: bool,
  #[serde(default)]
  repeated: bool,
  #[serde(default)]
  initial_version: String,
  after: Option<String>,
  before: Option<String>,
}

fn unique<'a, T>(items: &'a mut [T], key: impl Fn(&T) -> &str, name: &str) -> Result<&'a mut T> {
  let mut matches = items.iter_mut().filter(|item| key(item) == name);
  match (matches.next(), matches.next()) {
    (Some(value), None) => Ok(value),
    (None, _) => Err(format!("missing {name}").into()),
    _ => Err(format!("ambiguous {name}").into()),
  }
}

fn distinct<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<()> {
  let mut seen = HashSet::new();
  for name in names {
    if name.is_empty() || !seen.insert(name) {
      return Err(format!("empty or duplicate name: {name:?}").into());
    }
  }
  Ok(())
}

impl Extensions {
  pub(super) fn apply(self, schema: &mut OpenXmlSchema) -> Result<()> {
    for edit in self.enums {
      let item = unique(&mut schema.enums, |e| &e.name, &edit.name)?;
      for facet in edit.add_facets {
        if let Some(current) = item
          .facets
          .iter_mut()
          .find(|f| f.value == facet.value && f.version == facet.version)
        {
          if current.name != facet.name || facet.aliases.is_empty() {
            return Err(
              format!(
                "{}: existing facet {:?} conflicts with addition",
                item.name, facet.value
              )
              .into(),
            );
          }
          current.aliases.extend(facet.aliases);
          distinct(current.aliases.iter().map(String::as_str))?;
        } else {
          if !facet.aliases.is_empty() {
            return Err(format!("{}: missing facet {:?} for alias", item.name, facet.value).into());
          }
          item.facets.push(facet);
        }
      }
    }
    for add in self.add_types {
      if schema
        .types
        .iter()
        .any(|t| t.name == add.name || t.class_name == add.class_name)
      {
        return Err(format!("type {} ({}) already present", add.name, add.class_name).into());
      }
      schema.types.push(add.into_type()?);
    }
    distinct(
      schema
        .alternate_content_choices
        .iter()
        .chain(&self.alternate_content_choices)
        .map(String::as_str),
    )?;
    for name in self.alternate_content_choices {
      unique(&mut schema.types, |t| &t.name, &name)?;
      schema.alternate_content_choices.push(name);
    }
    for name in self.xmlns {
      let ty = unique(&mut schema.types, |t| &t.name, &name)?;
      if ty.has_xmlns_fields {
        return Err(format!("{name} already declares namespace fields").into());
      }
      ty.has_xmlns_fields = true;
    }
    let mut edited = HashSet::new();
    for edit in self.types {
      let (target, expected) = match (
        edit.name.is_empty(),
        edit.derived_from.is_empty(),
        edit.count,
      ) {
        (false, true, None) => (&edit.name, 1),
        (true, false, Some(n)) if n > 0 => (&edit.derived_from, n),
        _ => return Err("expected either Name or DerivedFrom with a positive Count".into()),
      };
      if !edited.insert(target.clone()) {
        return Err(format!("multiple edits to {target}").into());
      }
      let mut hits = 0;
      for ty in &mut schema.types {
        if ty.name != edit.name
          && (edit.derived_from.is_empty() || ty.base_class != edit.derived_from)
        {
          continue;
        }
        edit.apply(ty).map_err(|e| format!("{}: {e}", ty.name))?;
        hits += 1;
      }
      if hits != expected {
        return Err(format!("expected {expected} matches for {target}, found {hits}").into());
      }
    }
    Ok(())
  }
}

impl NewType {
  fn into_type(self) -> Result<OpenXmlSchemaType> {
    let mut ty = OpenXmlSchemaType {
      name: self.name,
      class_name: self.class_name,
      summary: self.summary,
      version: self.version,
      base_class: self.base_class,
      text_value_type: self.text_value_type,
      attributes: self.attributes,
      ..Default::default()
    };
    distinct(ty.attributes.iter().map(|a| a.q_name.as_str()))?;
    match ty.base_class.as_str() {
      "OpenXmlCompositeElement" => {
        ty.composite_type = "OneSequence".into();
        ty.particle.kind = "Sequence".into();
      }
      "OpenXmlLeafTextElement" => ty.is_leaf_text = true,
      "OpenXmlLeafElement" => ty.is_leaf_element = true,
      _ if !ty.attributes.is_empty() => ty.is_leaf_element = true,
      _ => ty.is_derived = true,
    }
    for child in self.children {
      if ty.particle.kind.is_empty() || child.before.is_some() || child.after.is_some() {
        return Err(
          format!(
            "{}: expected unanchored children on a composite type",
            ty.name
          )
          .into(),
        );
      }
      ty.children.push(child.declaration());
      ty.particle.items.push(child.particle());
    }
    distinct(ty.children.iter().map(|c| c.name.as_str()))?;
    Ok(ty)
  }
}

impl TypeEdit {
  fn apply(&self, ty: &mut OpenXmlSchemaType) -> Result<()> {
    if let Some(base) = &self.base_class {
      if ty.base_class == *base {
        return Err(format!("already derives from {base}").into());
      }
      ty.base_class.clone_from(base);
      ty.is_leaf_element = base == "OpenXmlLeafElement";
      ty.is_leaf_text = base == "OpenXmlLeafTextElement";
      ty.is_derived = !base.starts_with("OpenXml");
    }
    if let Some(mce) = &self.mce {
      if mce == &MarkupCompatibility::default() || ty.mce != MarkupCompatibility::default() {
        return Err("empty or redundant markup compatibility rule".into());
      }
      ty.mce = mce.clone()
    }
    if let Some(binding) = &self.binding {
      if ty.binding.is_some() {
        return Err("binding already present".into());
      }
      ty.binding = Some(binding.clone());
    }
    if let Some(text) = &self.text_value_type {
      if !ty.text_value_type.is_empty() {
        return Err(format!("already has {} text", ty.text_value_type).into());
      }
      ty.text_value_type.clone_from(text);
    }
    ty.extra_xmlns.extend_from_slice(&self.extra_xmlns);
    distinct(ty.extra_xmlns.iter().map(String::as_str))?;
    ty.boxed_children.extend_from_slice(&self.boxed_children);
    distinct(ty.boxed_children.iter().map(String::as_str))?;
    distinct(self.attributes.iter().map(|a| a.q_name.as_str()))?;
    for edit in &self.attributes {
      let attr = unique(&mut ty.attributes, |a| &a.q_name, &edit.q_name)?;
      edit
        .apply(attr)
        .map_err(|err| format!("@{}: {err}", edit.q_name))?;
    }
    if ty.base_class == "OpenXmlLeafTextElement"
      && ty.attributes.is_empty()
      && !self.add_attributes.is_empty()
    {
      ty.value_alias = true;
    }
    ty.attributes.extend_from_slice(&self.add_attributes);
    if !self.add_attributes.is_empty() || !self.attributes.is_empty() {
      distinct(
        ty.attributes
          .iter()
          .flat_map(|a| std::iter::once(&a.q_name).chain(&a.read_aliases))
          .map(String::as_str),
      )?;
    }
    distinct(self.children.iter().map(|child| child.name.as_str()))?;
    for edit in &self.children {
      edit.apply(ty)?
    }
    for child in &self.add_children {
      child.insert(ty)?
    }
    Ok(())
  }
}

impl AttributeEdit {
  fn apply(&self, attr: &mut Attribute) -> Result<()> {
    match (&self.from_type, &self.r#type) {
      (Some(old), Some(new)) if attr.r#type == *old && new != old => attr.r#type.clone_from(new),
      (Some(old), Some(_)) => return Err(format!("expected {old}, found {}", attr.r#type).into()),
      (None, None) => {}
      _ => return Err("both FromType and Type are required for a type change".into()),
    }
    if let Some(name) = &self.override_q_name {
      if name == &attr.q_name || name.is_empty() {
        return Err("unchanged or empty replacement QName".into());
      }
      attr.q_name.clone_from(name)
    }
    if self.remove_required_validator {
      let n = attr.validators.len();
      attr.validators.retain(|v| v.name != "RequiredValidator");
      if n == attr.validators.len() {
        return Err("no RequiredValidator to remove".into());
      }
    }
    if let Some(required) = self.required {
      let was_required = attr
        .validators
        .iter()
        .any(|v| v.name == "RequiredValidator");
      if attr.required.unwrap_or(was_required) == required {
        return Err(format!("already has Required={required}").into());
      }
      attr.required = Some(required);
    }
    attr.read_aliases.extend_from_slice(&self.read_aliases);
    if self.empty_as_none && attr.empty_as_none {
      return Err("already has EmptyAsNone".into());
    }
    attr.empty_as_none |= self.empty_as_none;
    Ok(())
  }
}

/// Find the parent sequence as well as the slot. A name that occurs in two
/// different branches cannot be used as an unqualified insertion point.
pub(super) fn slot<'a>(
  particle: &'a mut Particle,
  name: &str,
) -> Result<(&'a mut Vec<Particle>, usize)> {
  fn find<'a>(items: &'a mut Vec<Particle>, name: &str) -> Option<(&'a mut Vec<Particle>, usize)> {
    if let Some(i) = items.iter().position(|p| p.name == name) {
      return Some((items, i));
    }
    items
      .iter_mut()
      .find_map(|item| find(&mut item.items, name))
  }
  match particle.count(name) {
    0 => Err(format!("missing particle {name}").into()),
    1 if !name.is_empty() => {
      find(&mut particle.items, name).ok_or_else(|| format!("missing parent for {name}").into())
    }
    _ => Err(format!("ambiguous particle {name}").into()),
  }
}

impl Particle {
  fn count(&self, name: &str) -> usize {
    usize::from(self.name == name) + self.items.iter().map(|p| p.count(name)).sum::<usize>()
  }
}

fn occurs(optional: bool, repeated: bool) -> Vec<Occur> {
  if !optional && !repeated {
    return Vec::new();
  }
  vec![Occur {
    min: (!optional).then_some(1),
    max: (!repeated).then_some(1),
    ..Default::default()
  }]
}

impl ChildEdit {
  fn apply(&self, ty: &mut OpenXmlSchemaType) -> Result<()> {
    let (siblings, i) = slot(&mut ty.particle, &self.name)?;
    let p = &mut siblings[i];
    let original = p.clone();
    if let Some(new) = &self.override_name {
      p.name.clone_from(new);
      unique(&mut ty.children, |c| &c.name, &self.name)?
        .name
        .clone_from(new);
    }
    if self.optional.is_some() || self.repeated.is_some() {
      if p.occurs.len() > 1 {
        return Err(format!("{} has versioned cardinality", self.name).into());
      }
      if p.occurs.is_empty() {
        p.occurs = occurs(
          self.optional.unwrap_or(false),
          self.repeated.unwrap_or(false),
        )
      } else {
        if let Some(value) = self.optional {
          p.occurs[0].min = (!value).then_some(1)
        }
        if let Some(value) = self.repeated {
          p.occurs[0].max = (!value).then_some(1)
        }
      }
    }
    if *p == original {
      return Err(format!("{}: child edit no longer changes its particle", self.name).into());
    }
    Ok(())
  }
}

impl NewChild {
  fn declaration(&self) -> OpenXmlSchemaTypeChild {
    OpenXmlSchemaTypeChild {
      extra: Default::default(),
      name: self.name.clone(),
      property_name: self.property_name.clone(),
      property_comments: Some(self.property_comments.clone()),
    }
  }
  fn particle(&self) -> Particle {
    Particle {
      name: self.name.clone(),
      occurs: occurs(self.optional, self.repeated),
      initial_version: self.initial_version.clone(),
      ..Default::default()
    }
  }
  fn insert(&self, ty: &mut OpenXmlSchemaType) -> Result<()> {
    let (anchor, offset) = match (&self.before, &self.after) {
      (Some(name), None) => (name, 0),
      (None, Some(name)) => (name, 1),
      _ => return Err(format!("{} needs one Before or After anchor", self.name).into()),
    };
    insert_child(ty, anchor, offset, self.declaration(), self.particle())
  }
}

pub(super) fn insert_child(
  ty: &mut OpenXmlSchemaType,
  anchor: &str,
  offset: usize,
  child: OpenXmlSchemaTypeChild,
  particle: Particle,
) -> Result<()> {
  if ty.children.iter().any(|c| c.name == child.name) || ty.particle.count(&child.name) != 0 {
    return Err(format!("{}: child {} already present", ty.name, child.name).into());
  }
  let (siblings, i) = slot(&mut ty.particle, anchor)?;
  siblings.insert(i + offset, particle);
  // Only the particle controls order. Inherited anchors (for example
  // w:customXmlPr) do not necessarily have a local property declaration.
  let index = ty
    .children
    .iter()
    .position(|c| c.name == anchor)
    .map_or(ty.children.len(), |i| i + offset);
  ty.children.insert(index, child);
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn schema() -> OpenXmlSchema {
    serde_json::from_str(
      r#"{
      "Types":[{"Name":"x:T/x:node","BaseClass":"Base",
        "Attributes":[{"QName":":id","Type":"UInt32Value"}],
        "Children":[{"Name":"x:A/x:a"}],
        "Particle":{"Kind":"Sequence","Items":[
          {"Kind":"Choice","Items":[{"Name":"x:A/x:a"}]}
        ]}
      }]
    }"#,
    )
    .unwrap()
  }

  fn apply(source: &str, schema: &mut OpenXmlSchema) -> Result<()> {
    serde_json::from_str::<Extensions>(source)?.apply(schema)
  }

  #[test]
  fn local_typos_are_errors_even_inside_shared_metadata() {
    for source in [
      r#"{"Typess":[]}"#,
      r#"{"Types":[{"Name":"x:T/x:node","AddAttributes":[{"QName":":v","Tye":"Int32Value"}]}]}"#,
      r#"{"Types":[{"Name":"x:T/x:node","AddAttributes":[{"QName":":v","Validators":[{"Name":"V","Arguments":[{"Nm":"v"}]}]}]}]}"#,
    ] {
      assert!(
        serde_json::from_str::<Extensions>(source).is_err(),
        "{source}"
      );
    }
  }

  #[test]
  fn edits_are_guarded_by_original_type_and_scope() {
    let mut data = schema();
    let edit = r#"{"Types":[{"Name":"x:T/x:node","Attributes":[{"QName":":id","FromType":"UInt32Value","Type":"Int64Value"}]}]}"#;
    apply(edit, &mut data).unwrap();
    assert!(
      apply(edit, &mut data)
        .unwrap_err()
        .to_string()
        .contains("expected UInt32Value")
    );
    for source in [
      r#"{"Types":[{"DerivedFrom":"Base","Count":2}]}"#,
      r#"{"Types":[{"DerivedFrom":"Base"}]}"#,
      r#"{"Types":[{"Name":"x:T/x:node"},{"Name":"x:T/x:node"}]}"#,
      r#"{"Types":[{"Name":"x:T/x:unknown"}]}"#,
      r#"{"Types":[{"Name":"x:T/x:node","AddAttributes":[{"QName":":id","Type":"StringValue"}]}]}"#,
    ] {
      assert!(apply(source, &mut schema()).is_err(), "{source}");
    }
  }

  #[test]
  fn child_order_and_unbounded_occurs_are_in_the_final_particle() {
    let mut data = schema();
    let edit = r#"{"Types":[{"Name":"x:T/x:node","AddChildren":[
      {"After":"x:A/x:a","Name":"x:B/x:b","PropertyName":"B","Optional":true,"Repeated":true}
    ]}]}"#;
    apply(edit, &mut data).unwrap();
    let ty = &data.types[0];
    let items = &ty.particle.items[0].items;
    assert_eq!(items[1].name, "x:B/x:b");
    assert_eq!(ty.children[1].name, items[1].name);
    assert_eq!(
      serde_json::to_value(&items[1].occurs).unwrap(),
      serde_json::json!([{}])
    );
    assert!(apply(edit, &mut data).is_err());
  }

  #[test]
  fn repeated_anchors_and_obsolete_edits_are_rejected() {
    let edit =
      r#"{"Types":[{"Name":"x:T/x:node","Children":[{"Name":"x:A/x:a","Optional":true}]}]}"#;
    let mut data = schema();
    apply(edit, &mut data).unwrap();
    assert!(
      apply(edit, &mut data)
        .unwrap_err()
        .to_string()
        .contains("no longer changes")
    );
    let text = r#"{"Types":[{"Name":"x:T/x:node","TextValueType":"StringValue"}]}"#;
    apply(text, &mut data).unwrap();
    assert!(
      apply(text, &mut data)
        .unwrap_err()
        .to_string()
        .contains("already has StringValue text")
    );
    let siblings = &mut data.types[0].particle.items;
    siblings.push(siblings[0].clone());
    assert!(
      apply(edit, &mut data)
        .unwrap_err()
        .to_string()
        .contains("ambiguous")
    );
  }
}
