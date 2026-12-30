//! Resolve bindings by XML name against a completed module. Choice names and
//! Rust field names are consequences of the particle layout, never selectors.
use super::types::Schema;
use crate::metadata::open_xml::*;
use crate::sdk_code::schemas::CodegenContext;
use crate::{Result, sdk_code::codegen_ir::*};
use heck::{ToSnakeCase, ToUpperCamelCase};

pub(super) fn apply(
  ctx: &CodegenContext<'_>,
  schema: &Schema,
  ir: &mut SchemaModuleDecl,
) -> Result<()> {
  for (name, binding) in &schema.bindings {
    let parent = ir
      .types
      .iter()
      .position(|t| t.xml_qname.as_ref() == Some(name))
      .ok_or_else(|| format!("missing binding target {name}"))?;
    match binding {
      ElementBinding::AlternateContent(slots) => place_alternates(&mut ir.types[parent], slots),
      ElementBinding::NewChoice(items) => add_choice(ctx, ir, parent, items),
      ElementBinding::Choice(edit) => edit_choice(ctx, ir, parent, edit),
    }
    .map_err(|e| format!("{}: {name}: {e}", schema.module_name))?;
  }
  for name in &schema.alternate_content_choices {
    let parent = ir
      .types
      .iter()
      .position(|ty| ty.xml_qname.as_ref() == Some(name))
      .ok_or_else(|| format!("missing MCE collection {name}"))?;
    promote(ir, parent).map_err(|e| format!("{name}: {e}"))?;
  }
  for source in schema
    .types
    .iter()
    .filter(|ty| !ty.boxed_children.is_empty())
  {
    let ty = ir
      .types
      .iter_mut()
      .find(|ty| ty.xml_qname.as_ref() == Some(&source.name))
      .ok_or_else(|| format!("missing storage target {}", source.name))?;
    for child in &source.boxed_children {
      box_optional_child(ty, child).map_err(|e| format!("{}: {e}", source.name))?;
    }
  }
  Ok(())
}

fn box_optional_child(ty: &mut TypeDecl, name: &str) -> Result<()> {
  let (_, field) = direct_child(&ty.members, name)?;
  if field.cardinality != Cardinality::Optional
    || !matches!(field.wire, FieldWireDecl::Child { .. })
    || !ty.support.boxed_children.insert(field.rust_name.clone())
  {
    return Err(format!("expected a single optional element for BoxedChildren {name}").into());
  }
  Ok(())
}

fn wire_name(name: &str) -> &str {
  name.rsplit('/').next().unwrap()
}

fn matches_variant(m: &MemberDecl, name: &str) -> bool {
  let MemberDecl::Variant(variant) = m else {
    return false;
  };
  variant_wire_qnames(&variant.wire)
    .is_some_and(|names| names.iter().any(|n| wire_name(n) == wire_name(name)))
}

fn edit_choice(
  ctx: &CodegenContext<'_>,
  ir: &mut SchemaModuleDecl,
  parent: usize,
  edit: &ChoiceBinding,
) -> Result<()> {
  let mut matches = ir.types[parent]
    .members
    .iter()
    .enumerate()
    .filter_map(|(i, m)| {
      let MemberDecl::Field(f) = m else { return None };
      if f.wire != FieldWireDecl::Choice {
        return None;
      }
      ir.types
        .iter()
        .position(|ty| {
          ty.kind == TypeKind::ChoiceEnum
            && ty.rust_name == f.type_ref.rust_type
            && ty
              .members
              .iter()
              .any(|m| matches_variant(m, &edit.contains))
        })
        .map(|choice| (i, choice))
    });
  let (Some((i, idx)), None) = (matches.next(), matches.next()) else {
    return Err(format!("expected one choice containing {}", edit.contains).into());
  };
  if !edit.positioned_child.is_empty() && !edit.move_child.is_empty() {
    return Err("PositionedChild and MoveChild are mutually exclusive".into());
  }
  let ty = &mut ir.types[parent];
  let MemberDecl::Field(choice) = &mut ty.members[i] else {
    unreachable!("selected a choice field")
  };
  if edit.repeated {
    if choice.cardinality == Cardinality::Many {
      return Err("choice is already repeated".into());
    }
    choice.cardinality = Cardinality::Many;
  }
  let repeated = choice.cardinality == Cardinality::Many;
  if !edit.positioned_child.is_empty() {
    let choice = choice.rust_name.clone();
    let (j, field) = direct_child(&ty.members, &edit.positioned_child)?;
    if j != i + 1
      || !repeated
      || field.cardinality == Cardinality::Many
      || !matches!(field.wire, FieldWireDecl::Child { .. })
    {
      return Err(
        format!(
          "{} must be a single child immediately following the repeated choice",
          edit.positioned_child
        )
        .into(),
      );
    }
    ty.support.child_position = Some(ChildPositionDecl {
      child: field.rust_name.clone(),
      choice,
    });
  } else if !edit.move_child.is_empty() {
    let (j, field) = direct_child(&ty.members, &edit.move_child)?;
    if j + 1 != i || field.cardinality != Cardinality::Optional || !repeated {
      return Err(
        format!(
          "{} must be an optional child directly before the repeated choice",
          edit.move_child
        )
        .into(),
      );
    }
    let variant = child_variant(field, field.rust_name.to_upper_camel_case())?;
    if ir.types[idx].members.iter().any(|m| {
      matches_variant(m, &edit.move_child)
        || matches!(m, MemberDecl::Variant(v) if v.rust_name == variant.rust_name)
    }) {
      return Err(format!("duplicate choice child {}", edit.move_child).into());
    }
    ir.types[parent].members.remove(j);
    ir.types[idx]
      .members
      .insert(0, MemberDecl::Variant(variant));
  }
  let choice = &mut ir.types[idx];
  add_variants(ctx, &ir.module_name, choice, &edit.add_children)?;
  if !edit.any.is_empty() {
    add_xml_any_choice_variant(choice, edit.any.clone())
  }
  if edit.mixed {
    if choice
      .members
      .iter()
      .any(|m| matches!(m,MemberDecl::Variant(v) if v.wire==VariantWireDecl::Text))
    {
      return Err("choice already contains text".into());
    }
    choice.members.push(MemberDecl::Variant(VariantDecl {
      rust_name: "Text".into(),
      docs: "Character data between text marks.".into(),
      wire: VariantWireDecl::Text,
      payload: TypeRefDecl {
        rust_type: "StringValue".into(),
        module_path: Some("crate::simple_type".into()),
      },
      ..Default::default()
    }));
  }
  Ok(())
}

fn add_variants(
  ctx: &CodegenContext<'_>,
  module: &str,
  choice: &mut TypeDecl,
  children: &[ChoiceChild],
) -> Result<()> {
  for child in children {
    let name = &child.name;
    let (target, source) = ctx
      .element(name)
      .ok_or_else(|| format!("missing declaration {name}"))?;
    let rust_name = if child.property_name.is_empty() {
      &source.class_name
    } else {
      &child.property_name
    };
    let qname = if child.q_name.is_empty() {
      name
    } else {
      &child.q_name
    };
    if choice.members.iter().any(|m| {
      matches!(m,MemberDecl::Variant(v) if v.rust_name==*rust_name) || matches_variant(m, qname)
    }) {
      return Err(format!("duplicate choice child {qname} ({rust_name})").into());
    }
    let pos = choice
      .members
      .iter()
      .position(|m| matches!(m,MemberDecl::Variant(v) if matches!(v.wire,VariantWireDecl::Any{..})))
      .unwrap_or(choice.members.len());
    choice.members.insert(
      pos,
      MemberDecl::Variant(VariantDecl {
        rust_name: rust_name.clone(),
        docs: child.property_comments.clone(),
        wire: VariantWireDecl::Child {
          qnames: vec![qname.clone()],
        },
        payload: TypeRefDecl {
          rust_type: source.class_name.clone(),
          module_path: (target != module).then(|| format!("crate::schemas::{target}")),
        },
        ..Default::default()
      }),
    );
  }
  Ok(())
}

fn choice_for(parent: &TypeDecl, docs: &str) -> TypeDecl {
  TypeDecl {
    rust_name: format!("{}Choice", parent.rust_name),
    kind: TypeKind::ChoiceEnum,
    docs: docs.into(),
    version: parent.version.clone(),
    ..Default::default()
  }
}

fn choice_field(choice: &TypeDecl, name: String) -> FieldDecl {
  FieldDecl {
    rust_name: name,
    docs: choice.docs.clone(),
    wire: FieldWireDecl::Choice,
    cardinality: Cardinality::Many,
    type_ref: TypeRefDecl {
      rust_type: choice.rust_name.clone(),
      module_path: None,
    },
    ..Default::default()
  }
}

fn element_field(m: &MemberDecl) -> Option<&FieldDecl> {
  match m {
    MemberDecl::Field(f)
      if matches!(
        f.wire,
        FieldWireDecl::Child { .. }
          | FieldWireDecl::TextChild { .. }
          | FieldWireDecl::Choice
          | FieldWireDecl::Any
      ) =>
    {
      Some(f)
    }
    _ => None,
  }
}

fn append_choice(ir: &mut SchemaModuleDecl, choice: TypeDecl) -> Result<()> {
  if ir.types.iter().any(|t| t.rust_name == choice.rust_name) {
    return Err(format!("duplicate {}", choice.rust_name).into());
  }
  ir.types.push(choice);
  Ok(())
}

fn add_choice(
  ctx: &CodegenContext<'_>,
  ir: &mut SchemaModuleDecl,
  parent: usize,
  children: &[ChoiceChild],
) -> Result<()> {
  let ty = &mut ir.types[parent];
  if children.is_empty() || ty.members.iter().filter_map(element_field).next().is_some() {
    return Err("new choice must add children to an element without typed children".into());
  }
  let mut choice = choice_for(ty, "Ordered typed XML children.");
  add_variants(ctx, &ir.module_name, &mut choice, children)?;
  let name = format!("{}_choice", ty.rust_name.to_snake_case());
  ty.members
    .push(MemberDecl::Field(choice_field(&choice, name)));
  ty.content_model = Some(ContentModelDecl::ChoiceOnly);
  ty.element_kind = Some(ElementKind::Composite);
  ty.base_rust_name = Some("OpenXmlCompositeElement".into());
  append_choice(ir, choice)
}

const ALTERNATE: &str = "mc:AlternateContent";
fn alternate_type() -> TypeRefDecl {
  TypeRefDecl {
    rust_type: "AlternateContent".into(),
    module_path: Some(
      "crate::schemas::schemas_openxmlformats_org_markup_compatibility_2006".into(),
    ),
  }
}

fn child_variant(field: &FieldDecl, rust_name: String) -> Result<VariantDecl> {
  let FieldWireDecl::Child { qname } = &field.wire else {
    return Err("child is not a typed element".into());
  };
  Ok(VariantDecl {
    rust_name,
    docs: field.docs.clone(),
    version: field.version.clone(),
    wire: VariantWireDecl::Child {
      qnames: vec![qname.clone()],
    },
    payload: field.type_ref.clone(),
  })
}

fn promote(ir: &mut SchemaModuleDecl, parent: usize) -> Result<()> {
  let ty = &mut ir.types[parent];
  let mut fields = ty
    .members
    .iter()
    .enumerate()
    .filter_map(|(index, m)| element_field(m).map(|f| (index, f)));
  let (Some((index, f)), None) = (fields.next(), fields.next()) else {
    return Err("expected one child field".into());
  };
  if f.cardinality != Cardinality::Many {
    return Err("expected repeated child".into());
  }
  let mut choice = choice_for(ty, &f.docs);
  choice.members = vec![
    MemberDecl::Variant(child_variant(
      f,
      f.rust_name.trim_end_matches('s').to_upper_camel_case(),
    )?),
    MemberDecl::Variant(VariantDecl {
      rust_name: "AlternateContent".into(),
      docs: "Markup Compatibility alternate content.".into(),
      wire: VariantWireDecl::Child {
        qnames: vec![ALTERNATE.into()],
      },
      payload: alternate_type(),
      ..Default::default()
    }),
  ];
  let field = FieldDecl {
    version: f.version.clone(),
    validators: f.validators.clone(),
    ..choice_field(&choice, "xml_children".into())
  };
  ty.members[index] = MemberDecl::Field(field);
  ty.content_model = Some(ContentModelDecl::ChoiceOnly);
  append_choice(ir, choice)
}

fn direct_child<'a>(members: &'a [MemberDecl], name: &str) -> Result<(usize, &'a FieldDecl)> {
  let mut matches = members.iter().enumerate().filter_map(|(i, m)| {
    let field = element_field(m)?;
    match &field.wire {
      FieldWireDecl::Child { qname } | FieldWireDecl::TextChild { qname }
        if wire_name(qname) == name =>
      {
        Some((i, field))
      }
      _ => None,
    }
  });
  match (matches.next(), matches.next()) {
    (Some(child), None) => Ok(child),
    _ => Err(format!("expected one direct child {name}").into()),
  }
}

fn place_alternates(ty: &mut TypeDecl, slots: &[AlternateContent]) -> Result<()> {
  if slots.is_empty() {
    return Err("missing alternate content positions".into());
  }
  for (slot, pos) in slots.iter().enumerate() {
    let index = match (pos.before.is_empty(), pos.after.is_empty()) {
      (false, true) => direct_child(&ty.members, &pos.before)?.0,
      (true, false) => direct_child(&ty.members, &pos.after)?.0 + 1,
      _ => return Err("expected one alternate content position".into()),
    };
    if pos.children.is_empty() {
      return Err("expected alternate content children".into());
    }
    let children = pos
      .children
      .iter()
      .map(|name| {
        let (_, field) = direct_child(&ty.members, name)?;
        Ok(field.rust_name.clone())
      })
      .collect::<Result<Vec<_>>>()?;
    let rust_name = if slots.len() == 1 {
      "alternate_content".into()
    } else {
      format!("alternate_content_{slot}")
    };
    ty.support
      .alternate_content_children
      .insert(rust_name.clone(), children);
    ty.members.insert(
      index,
      MemberDecl::Field(FieldDecl {
        rust_name,
        docs: "Markup Compatibility alternate content at this schema position.".into(),
        wire: FieldWireDecl::Child {
          qname: ALTERNATE.into(),
        },
        cardinality: Cardinality::Many,
        type_ref: alternate_type(),
        ..Default::default()
      }),
    );
  }
  // Each alternate immediately precedes a supported child. The supported
  // children form one contiguous group, possibly spanning other MCE slots.
  let fields: Vec<_> = ty
    .members
    .iter()
    .filter_map(element_field)
    .map(|f| &f.rust_name)
    .collect();
  let slots = &ty.support.alternate_content_children;
  for (idx, name) in fields.iter().enumerate() {
    let Some(children) = slots.get(*name) else {
      continue;
    };
    if !fields
      .get(idx + 1)
      .is_some_and(|next| children.contains(next))
    {
      return Err(format!("{name} must immediately precede one of {children:?}").into());
    }
    let mut group = fields
      .iter()
      .filter(|n| !slots.contains_key(**n))
      .skip_while(|n| !children.contains(*n));
    if group.by_ref().take_while(|n| children.contains(n)).count() != children.len() {
      return Err(format!("{name} needs consecutive children {children:?}").into());
    }
  }
  Ok(())
}
fn add_xml_any_choice_variant(
  type_decl: &mut crate::sdk_code::codegen_ir::TypeDecl,
  qnames: Vec<String>,
) {
  if let Some(existing) = type_decl.members.iter_mut().find_map(|member| {
    let MemberDecl::Variant(variant) = member else {
      return None;
    };
    (variant.rust_name == "XmlAny").then_some(variant)
  }) {
    existing.wire = VariantWireDecl::Any { qnames };
    return;
  }

  type_decl.members.push(MemberDecl::Variant(VariantDecl {
    rust_name: "XmlAny".to_string(),
    docs: "Unknown XML child.".to_string(),
    version: String::new(),
    wire: VariantWireDecl::Any { qnames },
    payload: TypeRefDecl {
      rust_type: "std::boxed::Box<[u8]>".to_string(),
      module_path: None,
    },
  }));
}

fn variant_wire_qnames(wire: &VariantWireDecl) -> Option<&[String]> {
  match wire {
    VariantWireDecl::Child { qnames }
    | VariantWireDecl::Sequence { qnames }
    | VariantWireDecl::TextChild { qnames } => Some(qnames),
    VariantWireDecl::Any { .. } | VariantWireDecl::Text => None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn child(name: &str) -> MemberDecl {
    MemberDecl::Field(FieldDecl {
      rust_name: name.to_owned(),
      wire: FieldWireDecl::Child {
        qname: format!("t:T/t:{name}"),
      },
      cardinality: Cardinality::Optional,
      ..Default::default()
    })
  }

  fn group() -> TypeDecl {
    TypeDecl {
      members: ["a", "b", "c"].map(child).to_vec(),
      ..Default::default()
    }
  }

  #[test]
  fn sparse_fields_must_identify_one_optional_child_after_binding() {
    let mut ty = group();
    let MemberDecl::Field(field) = &mut ty.members[0] else {
      unreachable!()
    };
    field.rust_name = "renamed".into();
    box_optional_child(&mut ty, "t:a").unwrap();
    assert!(ty.support.boxed_children.contains("renamed"));
    assert!(box_optional_child(&mut ty, "t:a").is_err());
    assert!(box_optional_child(&mut ty, "other:b").is_err());
    ty.members.push(child("b"));
    assert!(box_optional_child(&mut ty, "t:b").is_err());
    for cardinality in [Cardinality::One, Cardinality::Many] {
      let MemberDecl::Field(field) = &mut ty.members[2] else {
        unreachable!()
      };
      field.cardinality = cardinality;
      assert!(box_optional_child(&mut ty, "t:c").is_err());
    }
  }

  #[test]
  fn alternate_content_slots_must_be_anchored_to_a_contiguous_group() {
    let slot = |children: &[&str]| AlternateContent {
      before: "t:a".to_owned(),
      after: String::new(),
      children: children.iter().map(|s| s.to_string()).collect(),
    };
    let mut ty = group();
    place_alternates(&mut ty, &[slot(&["t:a", "t:b"])]).unwrap();
    assert_eq!(
      ty.support.alternate_content_children["alternate_content"],
      ["a", "b"]
    );
    for names in [
      &["t:b", "t:c"],
      &["t:a", "t:c"],
      &["t:a", "t:a"],
      &["t:a", "other:b"],
    ] {
      assert!(
        place_alternates(&mut group(), &[slot(names)]).is_err(),
        "{names:?}"
      );
    }
    let mut ty = group();
    ty.members.push(child("a"));
    assert!(direct_child(&ty.members, "t:a").is_err());
  }

  fn module() -> SchemaModuleDecl {
    let choice = TypeDecl {
      rust_name: "AutoName".into(),
      kind: TypeKind::ChoiceEnum,
      members: vec![MemberDecl::Variant(VariantDecl {
        rust_name: "Value".into(),
        wire: VariantWireDecl::Child {
          qnames: vec!["t:T/t:value".into()],
        },
        ..Default::default()
      })],
      ..Default::default()
    };
    let parent = TypeDecl {
      members: vec![
        MemberDecl::Field(choice_field(&choice, "items".into())),
        child("tail"),
      ],
      ..Default::default()
    };
    SchemaModuleDecl {
      types: vec![parent, choice],
      ..Default::default()
    }
  }

  #[test]
  fn move_child_transfers_the_existing_field_to_the_following_choice_once() {
    let ctx = CodegenContext::new(&[]);
    let rule = ChoiceBinding {
      contains: "t:value".into(),
      move_child: "t:tail".into(),
      ..Default::default()
    };
    let mut ir = module();
    assert!(edit_choice(&ctx, &mut ir, 0, &rule).is_err());
    ir.types[0].members.reverse();
    let conflict = ChoiceBinding {
      positioned_child: "t:tail".into(),
      ..rule.clone()
    };
    assert!(edit_choice(&ctx, &mut ir, 0, &conflict).is_err());
    edit_choice(&ctx, &mut ir, 0, &rule).unwrap();
    assert_eq!(ir.types[0].members.len(), 1);
    assert!(matches_variant(&ir.types[1].members[0], "t:tail"));
    assert!(edit_choice(&ctx, &mut ir, 0, &rule).is_err());
  }

  #[test]
  fn positioned_child_uses_wire_names_and_a_single_adjacent_collection() {
    let ctx = CodegenContext::new(&[]);
    let rule = ChoiceBinding {
      contains: "t:value".into(),
      positioned_child: "t:tail".into(),
      ..Default::default()
    };
    let mut ir = module();
    edit_choice(&ctx, &mut ir, 0, &rule).unwrap();
    let position = ir.types[0].support.child_position.as_ref().unwrap();
    assert_eq!(position.choice, "items");
    assert_eq!(position.child, "tail");

    let mut ir = module();
    ir.types[0].members.insert(1, child("extra"));
    assert!(edit_choice(&ctx, &mut ir, 0, &rule).is_err());
    let mut ir = module();
    let field = ir.types[0].members[0].clone();
    ir.types[0].members.push(field);
    assert!(edit_choice(&ctx, &mut ir, 0, &rule).is_err());
    let mut ir = module();
    let MemberDecl::Field(field) = &mut ir.types[0].members[0] else {
      unreachable!()
    };
    field.cardinality = Cardinality::One;
    assert!(edit_choice(&ctx, &mut ir, 0, &rule).is_err());
  }
}
