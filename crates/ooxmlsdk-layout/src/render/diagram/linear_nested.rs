//! Fit nested rows and columns with dimensions transferred from a shared canvas.

use super::{
  AxisAlignment, DiagramConstraint, DiagramLabelFit, DiagramRule, DiagramShapeNode,
  LayoutAlgorithm, LinearDirection, axis_alignment_offset, child_cross_axis_offset, dgm,
  diagram_element_type_matches, direct_constraint_applies_to_node, expand_constraints_for_children,
  font_height, is_user_defined_constraint, layout_fit_scale, linear, shape_rotation_degrees,
  solve_layout_constraints,
};
use dgm::{
  AlgorithmValues as Algorithm, BoolOperatorValues as Op, ConstraintRelationshipValues as Scope,
  ConstraintValues as C,
};
use std::collections::HashMap;

mod linked_height;

type Properties = HashMap<String, HashMap<C, f32>>;

#[derive(Default)]
struct Slot {
  size: [f32; 2],
  offset: [f32; 2],
  grew_width: bool,
  children: Vec<Slot>,
}

pub(super) fn fit(
  node: &mut DiagramShapeNode,
  algorithm: &LayoutAlgorithm,
  inherited: &[DiagramConstraint],
  rules: &[DiagramRule],
  label_fit: &mut DiagramLabelFit<'_>,
) -> Option<()> {
  if node.algorithms.len() != 1 || node.width <= 0.0 || node.height <= 0.0 {
    return None;
  }
  let transfer = linked_height::HeightTransfer::find(node, algorithm);
  let shared = canvas_height_constraints(node);
  if transfer.is_none() && shared.is_none() {
    return None;
  }
  let canvas = [node.width, node.height];
  let constraints = expand_constraints_for_children(node, &node.constraints);
  let properties = solve_canvas(&constraints, canvas);
  let linked = transfer.and_then(|transfer| transfer.measure(node, &constraints, &properties));
  let font_height_scale = linked.as_ref().map_or(1.0, |(_, scale)| scale[1]);
  let (slot, scale) = linked.or_else(|| {
    let (equality, source) = shared?;
    Slot::measure_canvas(node, algorithm, &properties, canvas, equality, source)
  })?;
  let origin = [algorithm.horizontal_alignment, algorithm.vertical_alignment]
    .map(|alignment| alignment.unwrap_or(AxisAlignment::Center));
  let origin = [0, 1].map(|i| axis_alignment_offset(canvas[i], slot.size[i] * scale[i], origin[i]));
  for (child, placement) in node.children.iter_mut().zip(slot.children) {
    placement.place(child, scale);
    child.x += origin[0];
    child.y += origin[1];
  }
  node.linear_children_placed = true;
  font_height::fit_linked_label_fonts(
    node,
    &constraints,
    &properties,
    inherited,
    rules,
    label_fit,
    font_height_scale,
  );
  Some(())
}

fn canvas_height_constraints(
  node: &DiagramShapeNode,
) -> Option<(&DiagramConstraint, &DiagramConstraint)> {
  let equality = node.constraints.iter().find(|c| {
    c.target == C::Height
      && c.relationship == Some(Scope::Descendant)
      && c.operator == Some(Op::Equal)
      && !c.has_value
      && c.reference == C::None
  })?;
  let source = node.constraints.iter().find(|c| {
    c.relationship == Some(Scope::Descendant)
      && is_user_defined_constraint(c.target)
      && c.reference == C::Height
      && c.reference_relationship == Some(Scope::Descendant)
      && !c.ref_for_name.is_empty()
  })?;
  Some((equality, source))
}

fn solve_canvas(constraints: &[DiagramConstraint], [width, height]: [f32; 2]) -> Properties {
  let mut properties = Properties::from([(
    String::new(),
    HashMap::from([(C::Width, width), (C::Height, height)]),
  )]);
  solve_layout_constraints(constraints, &mut properties);
  properties
}

impl Slot {
  fn measure_canvas(
    node: &DiagramShapeNode,
    algorithm: &LayoutAlgorithm,
    properties: &Properties,
    canvas: [f32; 2],
    equality: &DiagramConstraint,
    source: &DiagramConstraint,
  ) -> Option<(Self, [f32; 2])> {
    let mut slot = Self::measure_group(node, algorithm, properties, None, true)?;
    if slot
      .size
      .iter()
      .any(|size| !size.is_finite() || *size <= 0.0)
    {
      return None;
    }
    let scale = [0, 1].map(|i| layout_fit_scale(canvas[i], f64::from(slot.size[i])));
    let (shortest, tallest) = slot.panel_height_range(node, equality);
    if shortest < tallest {
      // The source panel owns the equalized height. Spacing still uses the
      // fit of the original stack.
      let preferred = *properties.get(&source.ref_for_name)?.get(&C::Height)?;
      let height = if shortest < preferred {
        preferred * layout_fit_scale(shortest, f64::from(preferred))
      } else {
        shortest
      };
      slot = Self::measure_group(node, algorithm, properties, Some((equality, height)), true)?;
    }
    Some((slot, scale))
  }

  fn measure_child(
    node: &DiagramShapeNode,
    primary: usize,
    properties: &Properties,
    equal_height: Option<(&DiagramConstraint, f32)>,
  ) -> Option<Self> {
    if node.is_connector || node.custom_scale != (1.0, 1.0) || shape_rotation_degrees(node) != 0.0 {
      return None;
    }
    let [algorithm] = node.algorithms.as_slice() else {
      return node.is_empty_group().then(Self::default);
    };
    match algorithm.kind {
      Algorithm::Linear if !node.has_geometry => {
        Self::measure_group(node, algorithm, properties, equal_height, false)
      }
      Algorithm::Space if node.children.is_empty() && !node.has_geometry => {
        let mut size = [0.0; 2];
        let axis = [C::Width, C::Height][primary];
        size[primary] = *properties.get(&node.internal_name)?.get(&axis)?;
        Some(Self {
          size,
          ..Self::default()
        })
      }
      Algorithm::Text if node.children.is_empty() => {
        let mut size = panel_size(node, properties)?;
        if let Some((selector, height)) = equal_height
          && matches_panel(node, selector)
        {
          size[1] = height;
        }
        Some(Self {
          size,
          ..Self::default()
        })
      }
      _ => None,
    }
  }

  fn measure_group(
    node: &DiagramShapeNode,
    algorithm: &LayoutAlgorithm,
    properties: &Properties,
    equal_height: Option<(&DiagramConstraint, f32)>,
    root: bool,
  ) -> Option<Self> {
    let horizontal = linear::is_horizontal(algorithm);
    let primary = usize::from(!horizontal);
    let cross = 1 - primary;
    let mut children = node
      .children
      .iter()
      .map(|child| Self::measure_child(child, primary, properties, equal_height))
      .collect::<Option<Vec<_>>>()?;

    if !root {
      apply_child_width_bounds(node, &mut children)?;
    }
    let mut cursor = 0.0_f64;
    let (mut start, mut end) = (0.0_f64, 0.0_f64);
    let mut size = [0.0_f32; 2];
    for child in &mut children {
      let advance = child.size[primary];
      child.offset[primary] = cursor as f32;
      if advance > 0.0 {
        start = start.min(cursor);
        end = end.max(cursor + f64::from(advance));
      }
      cursor += f64::from(advance);
      size[cross] = size[cross].max(child.size[cross]);
    }
    size[primary] = (end - start) as f32;
    let reverse = matches!(
      algorithm.linear_direction,
      LinearDirection::Right | LinearDirection::Bottom
    );
    for child in &mut children {
      let position = child.offset[primary];
      child.offset[primary] = if reverse {
        end as f32 - position - child.size[primary]
      } else {
        position - start as f32
      };
      child.offset[cross] = child_cross_axis_offset(
        size[cross],
        child.size[cross],
        algorithm
          .child_alignment
          .or(algorithm.secondary_child_alignment),
        if horizontal {
          algorithm.node_vertical_alignment
        } else {
          algorithm.node_horizontal_alignment
        },
        horizontal,
      );
    }
    let grew_width = horizontal
      && !root
      && properties
        .get(&node.internal_name)
        .and_then(|values| values.get(&C::Width))
        .is_some_and(|&width| size[0] - width > 1.0 / 12_700.0);
    if grew_width
      && !node
        .rules
        .iter()
        .any(|rule| rule.target == C::Width && rule.value == f32::INFINITY)
    {
      return None;
    }
    Some(Self {
      size,
      grew_width,
      children,
      ..Self::default()
    })
  }

  fn panel_height_range(
    &self,
    node: &DiagramShapeNode,
    selector: &DiagramConstraint,
  ) -> (f32, f32) {
    if matches_panel(node, selector) {
      return (self.size[1], self.size[1]);
    }
    self
      .children
      .iter()
      .zip(&node.children)
      .map(|(slot, node)| slot.panel_height_range(node, selector))
      .fold((f32::INFINITY, 0.0_f32), |(low, high), (min, max)| {
        (low.min(min), high.max(max))
      })
  }

  fn place(self, node: &mut DiagramShapeNode, scale: [f32; 2]) {
    node.x = self.offset[0] * scale[0];
    node.y = self.offset[1] * scale[1];
    node.width = self.size[0].max(0.0) * scale[0];
    node.height = self.size[1].max(0.0) * scale[1];
    node.size_constraints_applied = true;
    node.linear_children_placed = true;
    for (child, placement) in node.children.iter_mut().zip(self.children) {
      placement.place(child, scale);
    }
  }
}

fn matches_panel(node: &DiagramShapeNode, selector: &DiagramConstraint) -> bool {
  node
    .algorithms
    .iter()
    .any(|algorithm| algorithm.kind == Algorithm::Text)
    && (selector.for_name.is_empty() || selector.for_name == node.internal_name)
    && selector
      .point_type
      .is_none_or(|kind| diagram_element_type_matches(node.data_node_type, kind))
}

fn panel_size(node: &DiagramShapeNode, properties: &Properties) -> Option<[f32; 2]> {
  let values = properties.get(&node.internal_name)?.clone();
  let constraints: Vec<_> = node
    .direct_constraints
    .iter()
    .filter(|c| {
      direct_constraint_applies_to_node(c, node)
        && (matches!(c.target, C::Width | C::Height) || is_user_defined_constraint(c.target))
    })
    .cloned()
    .map(|mut c| {
      c.for_name.clear();
      if c.ref_for_name == node.internal_name {
        c.ref_for_name.clear();
      }
      c
    })
    .collect();
  let mut local = Properties::from([(String::new(), values)]);
  solve_layout_constraints(&constraints, &mut local);
  let values = local.get("")?;
  let size = [*values.get(&C::Width)?, *values.get(&C::Height)?];
  size
    .iter()
    .all(|size| size.is_finite() && *size > 0.0)
    .then_some(size)
}

fn apply_child_width_bounds(node: &DiagramShapeNode, slots: &mut [Slot]) -> Option<()> {
  for c in node
    .direct_constraints
    .iter()
    .filter(|c| matches!(c.target, C::Width | C::Height))
  {
    if c.target != C::Width
      || c.reference != C::Width
      || c.operator != Some(Op::GreaterThanOrEqualTo)
      || c.relationship != Some(Scope::Child)
      || c.reference_relationship != Some(Scope::Child)
      || c.for_name.is_empty()
      || c.ref_for_name.is_empty()
      || !c.factor.is_finite()
    {
      return None;
    }
    let width = node
      .children
      .iter()
      .zip(slots.iter())
      .find(|(child, _)| {
        child.internal_name == c.ref_for_name
          && c
            .reference_point_type
            .is_none_or(|kind| diagram_element_type_matches(child.data_node_type, kind))
      })
      .filter(|(_, slot)| slot.grew_width)
      .map(|(_, slot)| slot.size[0] * c.factor);
    if let Some(width) = width {
      for (child, slot) in node.children.iter().zip(slots.iter_mut()) {
        if child.internal_name == c.for_name
          && slot.size[0] < width
          && c
            .point_type
            .is_none_or(|kind| diagram_element_type_matches(child.data_node_type, kind))
        {
          if !slot.children.is_empty() {
            return None;
          }
          slot.size[0] = slot.size[0].max(width);
        }
      }
    }
  }
  Some(())
}
