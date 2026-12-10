//! Fit linked labels and composite stacks in their assigned shapes.

use super::{
  DiagramConstraint, DiagramLabelFit, DiagramLabelMeasure, DiagramLayoutMeasurements, DiagramRule,
  DiagramShapeNode, DiagramTextParagraph, SecondaryFontSize, apply_constraint_to_layout,
  apply_text_algorithm, dgm, diagram_shape, direct_constraint_applies_to_node,
  layout_property_value, millimeters_to_points, solve_layout_constraints,
};
use dgm::{BoolOperatorValues as Op, ConstraintRelationshipValues as Scope, ConstraintValues as C};
use std::collections::{HashMap, HashSet};

type Properties = HashMap<String, HashMap<C, f32>>;

#[derive(Clone)]
pub(super) struct Layout {
  slot: (f32, f32),
  parts: Vec<Part>,
}

#[derive(Clone)]
struct Part {
  name: String,
  height: f32,
  fonts: Option<(f32, SecondaryFontSize)>,
}

impl Layout {
  pub(super) fn has_height(&self, name: &str) -> bool {
    self.parts.iter().any(|part| part.name == name)
  }
}

pub(super) fn layout(
  node: &mut DiagramShapeNode,
  constraints: &mut Vec<DiagramConstraint>,
  rules: &[DiagramRule],
  properties: &mut Properties,
  measurements: &mut DiagramLayoutMeasurements<'_, '_>,
) -> Option<Layout> {
  use dgm::BoolOperatorValues as Op;
  use dgm::ConstraintRelationshipValues as Relation;
  let transferred = |name: &str| {
    constraints.iter().any(|c| {
      c.for_name == name
        && c.target == C::Height
        && c.reference == C::None
        && !c.has_value
        && c.relationship == Some(Relation::Descendant)
        && c.operator == Some(Op::Equal)
    })
  };
  let height_links: Vec<_> = constraints
    .iter()
    .filter(|c| {
      c.target == C::Height
        && c.reference == C::PrimaryFontSize
        && c.relationship == Some(Relation::Descendant)
        && matches!(c.operator.unwrap_or_default(), Op::None | Op::Equal)
        && c.factor.is_finite()
        && c.factor > 0.0
    })
    .collect();
  let first = height_links.first()?;
  let source_name = &first.ref_for_name;
  if height_links.iter().any(|c| &c.ref_for_name != source_name) || !transferred(source_name) {
    return None;
  }
  let source = node
    .children
    .iter()
    .find(|child| &child.internal_name == source_name)?;
  let source_width = layout_property_value(properties.get(source_name)?, C::Width)?;
  let preferred_font = properties
    .get(source_name)?
    .get(&C::PrimaryFontSize)
    .copied()?;
  let minimum = rules
    .iter()
    .rev()
    .find(|rule| {
      rule.target == C::PrimaryFontSize
        && &rule.for_name == source_name
        && rule.point_type.is_none()
        && rule.value.is_finite()
        && rule.value > 0.0
    })?
    .value;
  let assigned_height = measurements.assigned_height;
  if source_width <= 0.0
    || assigned_height <= 0.0
    || preferred_font < minimum
    || source.text_body.custom_text
    || source.text_body.has_direct_font_size()
  {
    return None;
  }
  let source_cap = source
    .direct_constraints
    .iter()
    .filter(|c| {
      direct_constraint_applies_to_node(c, source)
        && c.target == C::Height
        && c.reference == C::Width
        && c.operator == Some(Op::LessThanOrEqualTo)
    })
    .map(|c| source_width * c.factor)
    .fold(assigned_height, f32::min);
  let height_factor = |name: &str| {
    height_links
      .iter()
      .rev()
      .find(|c| c.for_name == name)
      .map(|c| c.factor)
  };
  // The stack's physical budget includes the source's preferred height
  // before its local width limit. A top anchor later consumes the actual
  // occupied height.
  let stacked_factor = constraints
    .iter()
    .filter(|c| {
      c.target == C::Top
        && c.reference == C::Height
        && &c.ref_for_name == source_name
        && c.factor == 1.0
        && transferred(&c.for_name)
    })
    .filter_map(|c| height_factor(&c.for_name))
    .reduce(f32::max)?;
  let source_factor = height_factor(source_name);
  let names: Vec<_> = node
    .children
    .iter()
    .filter(|child| {
      transferred(&child.internal_name)
        && (&child.internal_name == source_name || height_factor(&child.internal_name).is_some())
    })
    .map(|child| child.internal_name.as_str())
    .collect();

  // The equal-height declarations use the first occurrence of a repeated
  // layout node. Keep its font and geometry for the remaining occurrences.
  let slot = (node.width, assigned_height);
  let previous = measurements
    .sibling_font_heights
    .get(&node.internal_name)
    .filter(|prior| {
      prior.slot == slot
        && prior
          .parts
          .iter()
          .map(|part| part.name.as_str())
          .eq(names.iter().copied())
    });
  let fitted = if let Some(previous) = previous {
    previous.clone()
  } else {
    let label_fit = &mut *measurements.label_fit;
    let font_budget = (assigned_height
      / millimeters_to_points(stacked_factor + source_factor.unwrap_or_default()))
    .floor()
    .clamp(minimum, preferred_font);
    let scale = measure_fit_scale(
      source,
      (source_width, source_cap),
      (font_budget, SecondaryFontSize::default()),
      constraints,
      rules,
      label_fit,
    )?;
    let font = (scale * font_budget).round().clamp(minimum, font_budget);
    let font_properties = solve_fonts(constraints, source_name, font);

    let mut parts = Vec::with_capacity(names.len());
    let mut source_grew = false;
    for child in &node.children {
      let name = child.internal_name.as_str();
      if !names.contains(&name) {
        continue;
      }
      let base = font_properties.get(name);
      let fonts = base
        .and_then(|props| props.get(&C::PrimaryFontSize))
        .filter(|size| size.is_finite() && **size > 0.0)
        .map(|size| {
          let secondary = base
            .and_then(|props| props.get(&C::SecondaryFontSize))
            .filter(|size| size.is_finite() && **size > 0.0)
            .map_or_else(SecondaryFontSize::default, |size| {
              SecondaryFontSize::Points(size.round())
            });
          (size.round(), secondary)
        });
      let natural =
        height_factor(name).map_or(source_cap, |factor| millimeters_to_points(factor * font));
      let may_grow = child
        .rules
        .iter()
        .any(|rule| rule.target == C::Height && rule.value.is_infinite());
      let width = layout_property_value(properties.get(name)?, C::Width)?;
      let measured = if may_grow && let Some(fonts) = fonts {
        measure_height(
          child,
          (width, natural),
          fonts,
          constraints,
          rules,
          false,
          label_fit,
        )?
      } else {
        natural
      };
      let mut height = natural.max(measured);
      if name == source_name {
        source_grew = measured > natural;
        height = height.min(source_cap);
      }
      parts.push(Part {
        name: name.to_owned(),
        height,
        fonts,
      });
    }
    if source_grew {
      // A text-driven expansion is propagated to height constraints on
      // linked shapes. An unexpanded part keeps its own preferred height.
      let mut heights: Properties = parts
        .iter()
        .map(|part| (part.name.clone(), HashMap::from([(C::Height, part.height)])))
        .collect();
      for constraint in constraints.iter().filter(|c| {
        c.target == C::Height
          && c.reference == C::Height
          && &c.ref_for_name == source_name
          && c.for_name != *source_name
          && names.contains(&c.for_name.as_str())
      }) {
        apply_constraint_to_layout(constraint, &mut heights);
      }
      for part in &mut parts {
        part.height = heights[&part.name][&C::Height];
      }
    }
    let fitted = Layout { slot, parts };
    measurements
      .sibling_font_heights
      .insert(node.internal_name.clone(), fitted.clone());
    fitted
  };
  for part in &fitted.parts {
    let child = node
      .children
      .iter_mut()
      .find(|child| child.internal_name == part.name)?;
    if !child.text_body.custom_text && !child.text_body.has_direct_font_size() {
      child.resolved_layout_fonts = part.fonts;
    }
    let dimensions = properties.get_mut(&part.name)?;
    dimensions.insert(C::Height, part.height);
    if let Some((primary, SecondaryFontSize::Points(secondary))) = part.fonts {
      dimensions.insert(C::SecondaryFontSize, secondary);
      dimensions.insert(C::PrimaryFontSize, primary);
    } else if let Some((primary, _)) = part.fonts {
      dimensions.insert(C::PrimaryFontSize, primary);
    }
  }
  constraints.retain(|c| {
    !fitted.parts.iter().any(|p| {
      c.for_name == p.name
        && (c.target == C::Height
          || c.target == C::PrimaryFontSize && p.fonts.is_some()
          || c.target == C::SecondaryFontSize
            && p
              .fonts
              .is_some_and(|(_, secondary)| matches!(secondary, SecondaryFontSize::Points(_))))
    })
  });
  Some(fitted)
}

pub(super) fn primary_font_bounds(
  node: &DiagramShapeNode,
  constraints: &[DiagramConstraint],
  source: &str,
) -> Option<(f32, f32)> {
  let preferred = constraints
    .iter()
    .rev()
    .find(|c| {
      c.for_name == source && c.target == C::PrimaryFontSize && c.has_value && c.value.is_finite()
    })?
    .value;
  let minimum = node
    .rules
    .iter()
    .find(|rule| rule.for_name == source && rule.target == C::PrimaryFontSize && rule.value > 0.0)?
    .value;
  (preferred >= minimum).then_some((minimum, preferred))
}

pub(super) fn solve_fonts(
  constraints: &[DiagramConstraint],
  source_name: &str,
  size: f32,
) -> Properties {
  let linked: HashSet<_> = constraints
    .iter()
    .filter(|c| {
      matches!(c.target, C::PrimaryFontSize | C::SecondaryFontSize)
        && c.reference == C::PrimaryFontSize
        && c.ref_for_name == source_name
        && c.for_name != source_name
        && matches!(c.operator.unwrap_or_default(), Op::None | Op::Equal)
    })
    .map(|c| (c.for_name.as_str(), c.target))
    .collect();
  let constraints: Vec<_> = constraints
    .iter()
    .filter(|c| {
      matches!(c.target, C::PrimaryFontSize | C::SecondaryFontSize)
        && !(c.for_name == source_name && c.target == C::PrimaryFontSize)
        // Remove the fallback before solving: a local primary font can
        // derive from the secondary variable that the outer equality owns.
        && !(c.reference == C::None && linked.contains(&(c.for_name.as_str(), c.target)))
    })
    .cloned()
    .collect();
  let mut properties = Properties::from([(
    source_name.to_owned(),
    HashMap::from([(C::PrimaryFontSize, size)]),
  )]);
  solve_layout_constraints(&constraints, &mut properties);
  properties
}

fn label(
  child: &DiagramShapeNode,
  size: (f32, f32),
  fonts: (f32, SecondaryFontSize),
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
) -> Option<super::DiagramShape> {
  let algorithm = child
    .algorithms
    .iter()
    .find(|a| a.kind == dgm::AlgorithmValues::Text)?;
  let mut probe = child.clone();
  (probe.width, probe.height) = size;
  probe.resolved_layout_fonts = Some(fonts);
  if probe.text_body.paragraphs.is_empty() {
    // An empty bound title keeps a paragraph mark on its measure pass.
    probe.text_body.paragraphs.push(DiagramTextParagraph {
      level: Some(0),
      ..Default::default()
    });
  }
  let mut scoped = constraints.to_vec();
  scoped.extend_from_slice(&child.constraints);
  apply_text_algorithm(&mut probe, algorithm.clone(), &scoped, rules, None);
  Some(diagram_shape(&probe, 0.0, 0.0))
}

pub(super) fn label_for_fit(
  child: &DiagramShapeNode,
  size: (f32, f32),
  fonts: (f32, SecondaryFontSize),
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
) -> Option<super::DiagramShape> {
  let mut label = label(child, size, fonts, constraints, rules)?;
  label.text_body.layout_font_fixed = false;
  Some(label)
}

pub(super) fn measure_fit_scale(
  child: &DiagramShapeNode,
  size: (f32, f32),
  fonts: (f32, SecondaryFontSize),
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
  label_fit: &mut DiagramLabelFit<'_>,
) -> Option<f32> {
  let label = label_for_fit(child, size, fonts, constraints, rules)?;
  label_fit(&label, child.fit_scale_request())
}

pub(super) fn fit_equal_height_labels(
  node: &mut DiagramShapeNode,
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
  label_fit: &mut DiagramLabelFit<'_>,
) -> Option<()> {
  let equal_group = |c: &DiagramConstraint, property| {
    c.target == property
      && c.relationship == Some(Scope::Child)
      && c.operator == Some(Op::Equal)
      && c.reference == C::None
      && !c.has_value
  };
  let name = &constraints
    .iter()
    .find(|c| {
      equal_group(c, C::Height)
        && constraints
          .iter()
          .any(|font| equal_group(font, C::PrimaryFontSize) && font.for_name == c.for_name)
    })?
    .for_name;
  let labels = || {
    node
      .children
      .iter()
      .filter(|child| child.internal_name == *name)
  };
  let first = labels().next()?;
  let width = first.width;
  let height_limit = node.height;
  let direct = |prop| {
    first
      .direct_constraints
      .iter()
      .rev()
      .find(|c| c.target == prop && direct_constraint_applies_to_node(c, first))
  };
  let aspect = direct(C::Height)
    .filter(|c| c.reference == C::Width)?
    .factor;
  let initial_font = direct(C::PrimaryFontSize)
    .filter(|c| c.reference == C::None && c.has_value)?
    .value;
  if width <= 0.0
    || height_limit <= 0.0
    || !aspect.is_finite()
    || aspect <= 0.0
    || !initial_font.is_finite()
    || initial_font <= 0.0
    || labels().any(|child| {
      !child.children.is_empty()
        || child.width != width
        || child.custom_scale != (1.0, 1.0)
        || (!child.text_body.is_empty() && !uses_layout_font(child))
    })
  {
    return None;
  }
  let nominal_height = (width * aspect).min(height_limit);
  let mut font = initial_font;
  let mut height = nominal_height;
  let mut full_height = height;
  let fonts = |size| (size, SecondaryFontSize::default());
  let mut fits = |font, height| {
    for label in labels().filter(|child| !child.text_body.is_empty()) {
      if measure_fit_scale(
        label,
        (width, height),
        fonts(font),
        constraints,
        rules,
        label_fit,
      )? < 1.0
      {
        return Some(false);
      }
    }
    Some(true)
  };
  // The layout's rule order controls which dimension to relax first.
  // A font floor that still overflows remains in force for the next rule.
  for rule in &first.rules {
    if fits(font, height)? {
      break;
    }
    match rule.target {
      C::PrimaryFontSize if rule.value.is_finite() && rule.value > 0.0 => {
        let floor = rule.value.round().min(font).max(1.0);
        let mut low = floor as u32;
        let mut high = font.round() as u32;
        while low < high {
          let mid = low + (high - low).div_ceil(2);
          if fits(mid as f32, height)? {
            low = mid;
          } else {
            high = mid - 1;
          }
        }
        font = low as f32;
      }
      C::Height => {
        let limit = rule
          .self_growth_factor
          .map(|factor| factor * width)
          .or_else(|| (rule.value == f32::INFINITY).then_some(height_limit));
        if let Some(limit) = limit.filter(|limit| *limit > height) {
          full_height = limit;
          height = limit.min(height_limit);
        }
      }
      _ => {}
    }
  }
  if height > nominal_height && fits(font, height)? {
    // Growing to the rule's cap selects the font. Keep the smallest of the
    // 32 height increments that fits it. The frame limit clips that grid.
    let step = (full_height - nominal_height) / 32.0;
    let mut low = 0;
    let mut high = 32;
    while low < high {
      let mid = low + (high - low) / 2;
      let height = (nominal_height + mid as f32 * step).min(height_limit);
      if fits(font, height)? {
        high = mid;
      } else {
        low = mid + 1;
      }
    }
    height = (nominal_height + low as f32 * step).min(height_limit);
  }
  for child in node
    .children
    .iter_mut()
    .filter(|child| child.internal_name == *name)
  {
    child.resize_about_center(width, height);
    child.size_constraints_applied = true;
    child.resolved_layout_fonts = Some(fonts(font));
  }
  Some(())
}

pub(super) fn is_font_limit(c: &DiagramConstraint) -> bool {
  matches!(c.target, C::PrimaryFontSize | C::SecondaryFontSize)
    && matches!(c.reference, C::PrimaryFontSize | C::SecondaryFontSize)
    && c.operator == Some(Op::LessThanOrEqualTo)
    && matches!(c.relationship, Some(Scope::Child | Scope::Descendant))
    && c.reference_relationship == c.relationship
    && c.factor.is_finite()
    && c.factor > 0.0
}

fn is_primary_font_limit(c: &DiagramConstraint) -> bool {
  c.target == C::PrimaryFontSize && c.reference == C::PrimaryFontSize && is_font_limit(c)
}

fn is_descendant_font_link(c: &DiagramConstraint) -> bool {
  matches!(c.target, C::PrimaryFontSize | C::SecondaryFontSize)
    && c.reference == c.target
    && c.operator == Some(Op::Equal)
    && c.relationship == Some(Scope::Descendant)
    && c.reference_relationship == c.relationship
    && c.point_type.is_none()
    && c.reference_point_type.is_none()
    && !c.has_value
    && !c.for_name.is_empty()
    && !c.ref_for_name.is_empty()
    && c.for_name != c.ref_for_name
    && c.factor.is_finite()
    && c.factor > 0.0
}

pub(super) fn preferred_primary_font_size<'a>(
  mut constraint: &'a DiagramConstraint,
  constraints: &'a [DiagramConstraint],
) -> Option<f32> {
  let mut factor = 1.0;
  // Follow only the active scope's named primary references. Bounding the
  // walk by the number of definitions also handles cyclic input.
  for _ in constraints {
    if constraint.value > 0.0 {
      return Some(constraint.value * factor);
    }
    if !is_descendant_font_link(constraint) {
      return None;
    }
    factor *= constraint.factor;
    if !factor.is_finite() || factor <= 0.0 {
      return None;
    }
    constraint = constraints.iter().rev().find(|source| {
      source.target == C::PrimaryFontSize
        && source.relationship == constraint.reference_relationship
        && source.point_type.is_none()
        && source.for_name == constraint.ref_for_name
        && !is_primary_font_limit(source)
    })?;
  }
  None
}

pub(super) fn fit_linked_label_fonts(
  node: &mut DiagramShapeNode,
  constraints: &[DiagramConstraint],
  properties: &Properties,
  inherited: &[DiagramConstraint],
  rules: &[DiagramRule],
  label_fit: &mut DiagramLabelFit<'_>,
  height_scale: f32,
) {
  let bounds: Vec<_> = constraints
    .iter()
    .filter(|c| is_primary_font_limit(c))
    .collect();
  if bounds.is_empty() {
    return;
  }
  let preferred = bounds
    .iter()
    .flat_map(|&bound| [&bound.for_name, &bound.ref_for_name])
    .filter_map(|name| Some((name.as_str(), solved_fonts(properties.get(name)?)?)))
    .collect();
  let mut fitted = Properties::new();
  measure_label_fonts(
    node,
    &preferred,
    inherited,
    rules,
    label_fit,
    height_scale,
    &mut fitted,
  );
  // Each repeated panel first fits its own content. Shared sizes use the
  // smallest fit, and font limits between levels read those fitted sizes.
  let bounds: Vec<_> = bounds
    .into_iter()
    .filter(|c| fitted.contains_key(&c.for_name) && fitted.contains_key(&c.ref_for_name))
    .cloned()
    .collect();
  solve_layout_constraints(&bounds, &mut fitted);
  apply_label_fonts(node, &preferred, &fitted);
}

/// Fit related labels once their frames are available. Equal font variables
/// transfer the smaller fit in both directions, with the authored ratio.
pub(super) fn limit_placed_labels(
  node: &mut DiagramShapeNode,
  linear_group: bool,
  label_fit: &mut DiagramLabelFit<'_>,
) {
  let placed_limit = |c: &DiagramConstraint| {
    (linear_group && is_primary_font_limit(c))
      || (c.target == C::SecondaryFontSize && is_font_limit(c))
  };
  if !node
    .direct_constraints
    .iter()
    .any(|c| placed_limit(c) || is_descendant_font_link(c))
  {
    return;
  }
  for scope in [Scope::Child, Scope::Descendant] {
    let mut limits = Vec::new();
    for constraint in node.direct_constraints.iter().filter(|c| {
      c.relationship == Some(scope)
        && !c.for_name.is_empty()
        && !c.ref_for_name.is_empty()
        && c.point_type.is_none()
        && c.reference_point_type.is_none()
    }) {
      if placed_limit(constraint) {
        limits.push(constraint.clone());
      } else if is_descendant_font_link(constraint) {
        let mut limit = constraint.clone();
        limit.operator = Some(Op::LessThanOrEqualTo);
        let mut inverse = limit.clone();
        std::mem::swap(&mut inverse.for_name, &mut inverse.ref_for_name);
        inverse.factor = limit.factor.recip();
        limits.push(limit);
        if inverse.factor.is_finite() {
          limits.push(inverse);
        }
      }
    }
    if limits.is_empty() {
      continue;
    }
    let names: HashSet<_> = limits
      .iter()
      .flat_map(|c| [c.for_name.as_str(), c.ref_for_name.as_str()])
      .collect();
    let descendants = scope == Scope::Descendant;
    let mut fitted = Properties::new();
    measure_placed_labels(&node.children, descendants, &names, label_fit, &mut fitted);
    let has_value = |name: &str, font| {
      fitted
        .get(name)
        .is_some_and(|props| props.contains_key(&font))
    };
    limits.retain(|c| has_value(&c.for_name, c.target) && has_value(&c.ref_for_name, c.reference));
    solve_layout_constraints(&limits, &mut fitted);
    let targets = limits
      .iter()
      .map(|c| (c.for_name.as_str(), c.target))
      .collect();
    cap_placed_labels(&mut node.children, descendants, &targets, &fitted);
  }
}

fn placed_font_variables(node: &DiagramShapeNode) -> [Option<C>; 2] {
  [
    Some(C::PrimaryFontSize),
    node
      .text_body
      .uses_secondary_font_size()
      .then_some(C::SecondaryFontSize),
  ]
}

fn measure_placed_labels(
  nodes: &[DiagramShapeNode],
  descendants: bool,
  names: &HashSet<&str>,
  label_fit: &mut DiagramLabelFit<'_>,
  fitted: &mut Properties,
) {
  for node in nodes {
    if names.contains(node.internal_name.as_str())
      && node.text_body.auto_fit
      && !node.text_body.is_empty()
      && let Some(size) = node.font_size_pt
      && let Some(scale) = label_fit(&diagram_shape(node, 0.0, 0.0), node.fit_scale_request())
      && scale.is_finite()
      && scale > 0.0
    {
      let points = size * scale.min(1.0);
      let values = fitted.entry(node.internal_name.clone()).or_default();
      for variable in placed_font_variables(node).into_iter().flatten() {
        values
          .entry(variable)
          .and_modify(|prior| *prior = prior.min(points))
          .or_insert(points);
      }
    }
    if descendants {
      measure_placed_labels(&node.children, true, names, label_fit, fitted);
    }
  }
}

fn cap_placed_labels(
  nodes: &mut [DiagramShapeNode],
  descendants: bool,
  targets: &HashSet<(&str, C)>,
  fitted: &Properties,
) {
  for node in nodes {
    if node.text_body.auto_fit
      && !node.text_body.layout_font_fixed
      && let Some(values) = fitted.get(&node.internal_name)
      && let Some(points) = placed_font_variables(node)
        .into_iter()
        .flatten()
        .filter(|&variable| targets.contains(&(node.internal_name.as_str(), variable)))
        .filter_map(|variable| values.get(&variable).copied())
        .reduce(f32::min)
    {
      let cap = &mut node.text_body.maximum_layout_font_size_pt;
      *cap = Some(cap.map_or(points, |prior| prior.min(points)));
    }
    if descendants {
      cap_placed_labels(&mut node.children, true, targets, fitted);
    }
  }
}

fn measure_label_fonts(
  node: &DiagramShapeNode,
  preferred: &HashMap<&str, (f32, SecondaryFontSize)>,
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
  label_fit: &mut DiagramLabelFit<'_>,
  height_scale: f32,
  fitted: &mut Properties,
) {
  for child in &node.children {
    let mut rules = rules.to_vec();
    rules.extend_from_slice(&child.rules);
    if !child.children.is_empty() {
      let mut constraints = constraints.to_vec();
      constraints.extend_from_slice(&child.constraints);
      measure_label_fonts(
        child,
        preferred,
        &constraints,
        &rules,
        label_fit,
        height_scale,
        fitted,
      );
    } else if let Some(&fonts) = preferred.get(child.internal_name.as_str())
      && uses_layout_font(child)
    {
      // Height transferred by the column fits independently of the canvas.
      // A later vertical fit can reduce that font further. For a rounded
      // panel the shorter frame may have a wider text rectangle.
      let size = [child.height / height_scale, child.height]
        .into_iter()
        .skip(usize::from(height_scale == 1.0))
        .try_fold(fonts.0, |primary, height| {
          let scale = measure_fit_scale(
            child,
            (child.width, height),
            (primary, fonts.1),
            constraints,
            &rules,
            label_fit,
          )?;
          (scale.is_finite() && scale > 0.0).then_some(primary * scale.min(1.0))
        });
      let Some(size) = size else {
        continue;
      };
      fitted
        .entry(child.internal_name.clone())
        .or_default()
        .entry(C::PrimaryFontSize)
        .and_modify(|prior| *prior = prior.min(size))
        .or_insert(size);
    }
  }
}

fn apply_label_fonts(
  node: &mut DiagramShapeNode,
  preferred: &HashMap<&str, (f32, SecondaryFontSize)>,
  fitted: &Properties,
) {
  if let Some(&(_, secondary)) = preferred.get(node.internal_name.as_str())
    && let Some(primary) = fitted
      .get(&node.internal_name)
      .and_then(|values| values.get(&C::PrimaryFontSize))
    && uses_layout_font(node)
  {
    node.resolved_layout_fonts = Some((*primary, secondary));
  }
  for child in &mut node.children {
    apply_label_fonts(child, preferred, fitted);
  }
}

fn uses_layout_font(node: &DiagramShapeNode) -> bool {
  !node.text_body.is_empty()
    && !node.text_body.custom_text
    && !node.text_body.has_direct_font_size()
    && !node.text_body.uses_secondary_font_size()
}

pub(super) fn solved_fonts(properties: &HashMap<C, f32>) -> Option<(f32, SecondaryFontSize)> {
  let primary = *properties.get(&C::PrimaryFontSize)?;
  let secondary = properties
    .get(&C::SecondaryFontSize)
    .copied()
    .map_or_else(SecondaryFontSize::default, SecondaryFontSize::Points);
  Some((primary, secondary))
}

pub(super) fn measure_height(
  child: &DiagramShapeNode,
  (width, natural): (f32, f32),
  fonts: (f32, SecondaryFontSize),
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
  font_linked: bool,
  label_fit: &mut DiagramLabelFit<'_>,
) -> Option<f32> {
  let step = font_linked.then(|| {
    // A font-linked box grows in steps of 1/32 of its stated height.
    let emus_per_point = ooxmlsdk::units::EMUS_PER_POINT as f32;
    (natural * emus_per_point / 32.0).floor().max(1.0) / emus_per_point
  });
  let mut height = natural;
  // Rounded shapes inset their text rectangle in proportion to the shape.
  // Recompute that rectangle if fitting the text increases the height.
  for _ in 0..4 {
    let probe = label(child, (width, height), fonts, constraints, rules)?;
    let measured = label_fit(&probe, DiagramLabelMeasure::RequiredHeight { font_linked })?;
    if measured <= height + 0.001 {
      return Some(height);
    }
    height = step.map_or(measured, |step| {
      natural + ((measured - natural) / step).ceil() * step
    });
  }
  Some(height)
}
