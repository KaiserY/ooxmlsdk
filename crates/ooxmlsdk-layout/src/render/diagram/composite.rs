use std::collections::HashMap;

use super::{
  AxisAlignment, DiagramConstraint, DiagramShapeNode, GEOMETRY_TO_TEXT_MARGIN, dgm,
  is_user_defined_constraint, layout_property_value, linear, move_with_target,
};
use dgm::ConstraintValues as C;

pub(super) type Properties = HashMap<String, HashMap<C, f32>>;

pub(super) fn fit_aspect(width: f32, height: f32, ratio: Option<f32>) -> (f32, f32) {
  match ratio.filter(|ratio| ratio.is_finite() && *ratio > 0.0) {
    Some(ratio) => (width.min(height * ratio), height.min(width / ratio)),
    None => (width, height),
  }
}

pub(super) fn child_aspect(child: &DiagramShapeNode) -> Option<f32> {
  child
    .algorithms
    .iter()
    .rev()
    .find(|algorithm| algorithm.kind == dgm::AlgorithmValues::Composite)?
    .aspect_ratio
}

pub(super) fn constraint_aspect(name: &str, constraints: &[DiagramConstraint]) -> Option<f32> {
  constraints.iter().rev().find_map(|constraint| {
    if constraint.for_name != name
      || constraint.ref_for_name != name
      || constraint.operator != Some(dgm::BoolOperatorValues::Equal)
      || !constraint.factor.is_finite()
      || constraint.factor <= 0.0
    {
      return None;
    }
    match (constraint.target, constraint.reference) {
      (C::Width, C::Height) => Some(constraint.factor),
      (C::Height, C::Width) => Some(constraint.factor.recip()),
      _ => None,
    }
  })
}

pub(super) fn scale_move_with_labels(node: &mut DiagramShapeNode) {
  for index in 0..node.children.len() {
    if let Some(owner) = move_with_target(&node.children, index) {
      let (sx, sy) = node.children[owner].custom_scale;
      let label = &mut node.children[index];
      label.custom_scale.0 *= sx;
      label.custom_scale.1 *= sy;
    }
  }
}

pub(super) fn apply_resolved_text_insets(
  child: &mut DiagramShapeNode,
  constraints: &[DiagramConstraint],
  properties: &HashMap<C, f32>,
) {
  if child.text_body.is_empty() {
    return;
  }
  for inset in constraints.iter().rev().filter(|c| {
    c.for_name == child.internal_name
      && matches!(
        c.target,
        C::LeftMargin | C::TopMargin | C::RightMargin | C::BottomMargin
      )
      && (is_user_defined_constraint(c.reference)
        || (c.reference == C::None && c.has_value)
        || (matches!(c.reference, C::Width | C::Height)
          && !c.ref_for_name.is_empty()
          && c.ref_for_name != c.for_name))
  }) {
    if child
      .direct_constraints
      .iter()
      .any(|own| own.target == inset.target && own.for_name.is_empty())
    {
      continue;
    }
    let Some(&length) = properties.get(&inset.target) else {
      continue;
    };
    let mut source = inset;
    for _ in constraints {
      if !is_user_defined_constraint(source.reference) {
        break;
      }
      let Some(definition) = constraints
        .iter()
        .rev()
        .find(|c| c.target == source.reference && c.for_name == source.ref_for_name)
      else {
        break;
      };
      source = definition;
    }
    // A slot dimension is stored in layout points, and a literal margin was
    // promoted to layout units by the solver. A user scalar stays in points.
    let points = if inset.reference == C::None || matches!(source.reference, C::Width | C::Height) {
      length * GEOMETRY_TO_TEXT_MARGIN
    } else {
      length
    };
    child
      .text_body
      .set_missing_layout_inset(inset.target, points);
  }
}

pub(super) fn properties(
  node: &DiagramShapeNode,
  (width, height): (f32, f32),
  constraints: &[DiagramConstraint],
) -> Properties {
  let mut canvas = HashMap::from([
    (C::Width, width),
    (C::Height, height),
    (C::Left, 0.0),
    (C::Top, 0.0),
    (C::Right, width),
    (C::Bottom, height),
    (C::CenterHeight, width / 2.0),
    (C::CenterWidth, height / 2.0),
    (C::Diameter, width.min(height)),
  ]);
  canvas.extend(node.outer_user_values.iter().copied());
  let mut properties = HashMap::from([(String::new(), canvas)]);
  for child in &node.children {
    let width = if child.width > 0.0 {
      child.width
    } else {
      width
    };
    let height = if child.height > 0.0 {
      child.height
    } else {
      height
    };
    let mut slot = HashMap::from([(C::Width, width), (C::Height, height)]);
    // A slot with no position constraint starts at the canvas origin. Make
    // that origin available to siblings that read its center or far edge.
    for anchors in [
      [C::Left, C::Right, C::CenterHeight],
      [C::Top, C::Bottom, C::CenterWidth],
    ] {
      if !constraints.iter().any(|constraint| {
        constraint.for_name == child.internal_name && anchors.contains(&constraint.target)
      }) {
        slot.insert(anchors[0], 0.0);
      }
    }
    properties.insert(child.internal_name.clone(), slot);
  }
  properties
}

pub(super) fn scale_to_fit(
  node: &DiagramShapeNode,
  properties: &Properties,
  (width, height): (f32, f32),
) -> f32 {
  const EMU_PT: f32 = 1.0 / 12_700.0;
  let mut scale: f32 = 1.0;
  for child in &node.children {
    let Some(slot) = properties.get(&child.internal_name) else {
      continue;
    };
    let (Some(w), Some(h)) = (
      layout_property_value(slot, C::Width),
      layout_property_value(slot, C::Height),
    ) else {
      continue;
    };
    // Compare the child's fitted extent with the physical frame. When it
    // overflows, the aspect-constrained canvas supplies the limit for that axis.
    let (w, h) = fit_aspect(w, h, child_aspect(child));
    if w - node.width > EMU_PT {
      scale = scale.min(width / w);
    }
    if h - node.height > EMU_PT {
      scale = scale.min(height / h);
    }
  }
  scale
}

/// A root composite with a free aspect fits the joint horizontal extent.
/// Scale the anchors along with the widths so overlap survives the fit.
pub(super) fn fit_occupied_width(node: &mut DiagramShapeNode) {
  let (left, right) = node.children.iter().fold(
    (f32::INFINITY, f32::NEG_INFINITY),
    |(left, right), child| {
      let inset = child.width * (1.0 - child.customized_slot_scale(true)) * 0.5;
      (
        left.min(child.x + inset),
        right.max(child.x + child.width - inset),
      )
    },
  );
  let width = right - left;
  if width.is_finite() && width > node.width && node.width >= 0.0 {
    let scale = node.width / width;
    for child in &mut node.children {
      child.x *= scale;
      child.width *= scale;
    }
  }
}

pub(super) fn place_shape_labels(
  node: &mut DiagramShapeNode,
  constraints: &[DiagramConstraint],
  alignment: Option<AxisAlignment>,
) {
  let mut has_shape_label = false;
  for index in 0..node.children.len() {
    let label = &node.children[index];
    if !label.hidden_geometry || label.text_body.is_empty() || label.move_with.is_some() {
      continue;
    }
    let owner = label_frame_owner(&label.internal_name, constraints)
      .and_then(|name| {
        node
          .children
          .iter()
          .enumerate()
          .filter(|(_, child)| child.internal_name == name && child.draws_geometry())
          .min_by_key(|(position, _)| position.abs_diff(index))
          .map(|(_, child)| child)
      })
      .or_else(|| shared_frame_label_owner(node, label, constraints));
    let Some(owner) = owner else {
      continue;
    };
    // Fit the label in the owner's customized visual slot before measuring text.
    let center = (owner.x + owner.width / 2.0, owner.y + owner.height / 2.0);
    let (sx, sy) = owner.custom_scale;
    let name = owner.internal_name.clone();
    let label = &mut node.children[index];
    label.x = center.0 + (label.x - center.0) * sx;
    label.y = center.1 + (label.y - center.1) * sy;
    label.width *= sx;
    label.height *= sy;
    label.move_with = Some(name);
    has_shape_label = true;
  }
  if has_shape_label && alignment.is_none_or(|value| value == AxisAlignment::Center) {
    center_scaled_shapes(node);
  }
}

fn shared_frame_label_owner<'a>(
  node: &'a DiagramShapeNode,
  label: &DiagramShapeNode,
  constraints: &[DiagramConstraint],
) -> Option<&'a DiagramShapeNode> {
  let owner = &node.children[linear::composite_geometry(node)?];
  // A full-frame geometry and its hidden label can read their slots from
  // either the shared canvas or the geometry bound to the same data point.
  (label.text_order != usize::MAX
    && label.text_order == owner.text_order
    && !constraints.iter().any(|constraint| {
      constraint.for_name == label.internal_name
        && !constraint.ref_for_name.is_empty()
        && constraint.ref_for_name != owner.internal_name
        && matches!(
          constraint.target,
          C::Width
            | C::Height
            | C::Left
            | C::Right
            | C::Top
            | C::Bottom
            | C::CenterWidth
            | C::CenterHeight
        )
    }))
  .then_some(owner)
}

fn label_frame_owner<'a>(
  label_name: &str,
  constraints: &'a [DiagramConstraint],
) -> Option<&'a str> {
  let mut owner = None;
  let mut dimensions = [false; 4];
  for constraint in constraints.iter().filter(|c| c.for_name == label_name) {
    let axis = match constraint.target {
      C::Left | C::Right | C::CenterHeight => 0,
      C::Top | C::Bottom | C::CenterWidth => 1,
      C::Width => 2,
      C::Height => 3,
      _ => continue,
    };
    let reference = constraint.ref_for_name.as_str();
    if reference.is_empty()
      || reference == label_name
      || constraint.target != constraint.reference
      || (axis < 2 && constraint.factor != 1.0)
      || (constraint.has_value && constraint.value != 0.0)
      || !matches!(
        constraint.operator.unwrap_or_default(),
        dgm::BoolOperatorValues::None | dgm::BoolOperatorValues::Equal
      )
      || owner.is_some_and(|previous| previous != reference)
    {
      return None;
    }
    owner = Some(reference);
    dimensions[axis] = true;
  }
  owner.filter(|_| dimensions.into_iter().all(|present| present))
}

fn center_scaled_shapes(node: &mut DiagramShapeNode) {
  let mut nominal = (f32::INFINITY, f32::NEG_INFINITY);
  let mut scaled = nominal;
  for child in node
    .children
    .iter()
    .filter(|child| child.draws_geometry() && !child.is_connector)
  {
    let inset = child.width * (1.0 - child.custom_scale.0) / 2.0;
    nominal.0 = nominal.0.min(child.x);
    nominal.1 = nominal.1.max(child.x + child.width);
    scaled.0 = scaled.0.min(child.x + inset);
    scaled.1 = scaled.1.max(child.x + child.width - inset);
  }
  let shift = ((nominal.0 - scaled.0) + (nominal.1 - scaled.1)) / 2.0;
  if shift.is_finite() && shift != 0.0 {
    for child in &mut node.children {
      child.x += shift;
    }
  }
}

pub(super) fn center_customized_descendants(node: &mut DiagramShapeNode) {
  let Some(composite) = node
    .algorithms
    .iter()
    .rev()
    .find(|algorithm| algorithm.kind == dgm::AlgorithmValues::Composite)
  else {
    return;
  };
  if !composite
    .horizontal_alignment
    .is_none_or(|alignment| alignment == AxisAlignment::Center)
  {
    return;
  }
  let slot_bounds = node.children.iter().fold(
    (f32::INFINITY, f32::NEG_INFINITY),
    |(left, right), child| {
      let (width, _) = child.visual_size();
      let center = child.x + child.width / 2.0;
      (
        left.min(center - width / 2.0),
        right.max(center + width / 2.0),
      )
    },
  );
  let occupied = node.children.iter().fold(slot_bounds, |bounds, child| {
    expand_for_customized_widths(child, child.x, bounds)
  });
  // A scaled box can overflow its nested linear slot. PowerPoint centers
  // the enlarged occupied span before applying the authored position
  // overrides, including when the span is wider than the canvas.
  if occupied != slot_bounds {
    let offset = (node.width - occupied.0 - occupied.1) / 2.0;
    for child in &mut node.children {
      child.x += offset;
    }
  }
}

fn expand_for_customized_widths(
  node: &DiagramShapeNode,
  x: f32,
  mut bounds: (f32, f32),
) -> (f32, f32) {
  if node.custom_scale.0 > 1.0 && (node.draws_geometry() || !node.text_body.is_empty()) {
    let (width, _) = node.visual_size();
    let center = x + node.width / 2.0;
    bounds = (
      bounds.0.min(center - width / 2.0),
      bounds.1.max(center + width / 2.0),
    );
  }
  node.children.iter().fold(bounds, |bounds, child| {
    expand_for_customized_widths(child, x + child.x, bounds)
  })
}

pub(super) fn rotated_size(width: f32, height: f32, degrees: f32) -> (f32, f32) {
  let angle = f64::from(degrees).rem_euclid(180.0);
  if angle == 0.0 || !angle.is_finite() || width <= 0.0 || height <= 0.0 {
    return (width, height);
  }
  if angle == 90.0 {
    return (height, width);
  }

  // Maximize the local rectangle's area under the two bounds of its rotated
  // extent. If a single bound is active, each side contributes half of it.
  let (sin, cos) = angle.to_radians().sin_cos();
  let (s, c) = (sin.abs(), cos.abs());
  let (w, h) = (f64::from(width), f64::from(height));
  let from_width = (w / (2.0 * c), w / (2.0 * s));
  let from_height = (h / (2.0 * s), h / (2.0 * c));
  let size = if from_width.0 * s + from_width.1 * c <= h * (1.0 + f64::EPSILON) {
    from_width
  } else if from_height.0 * c + from_height.1 * s <= w * (1.0 + f64::EPSILON) {
    from_height
  } else {
    let determinant = c * c - s * s;
    ((c * w - s * h) / determinant, (c * h - s * w) / determinant)
  };
  (size.0 as f32, size.1 as f32)
}
