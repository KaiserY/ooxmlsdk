//! Fit horizontal hierarchies and the columns that reference their fitted panels.

use super::{ParentSide, Properties, Slot, across, algorithm, branch_side, branches, property};
use crate::render::diagram::{
  AxisAlignment, DiagramConstraint, DiagramShapeNode, LayoutAlgorithm, LinearDirection,
  axis_alignment_offset, dgm, expand_constraints_for_children, is_user_defined_constraint,
  layout_fit_scale, layout_property_value, solve_layout_constraints,
};
use dgm::{AlgorithmValues as Algorithm, ConstraintValues as C};
use std::collections::{HashMap, HashSet};

pub(in crate::render::diagram) fn layout_composite_rows(
  node: &mut DiagramShapeNode,
  constraints: &[DiagramConstraint],
  properties: &Properties,
  left: f32,
  width: f32,
) {
  let Some((front_index, front)) = node
    .children
    .iter()
    .enumerate()
    .find_map(|(index, row)| HierarchyRow::measure(row, properties).map(|plan| (index, plan)))
  else {
    return;
  };
  let front_width = front.fitted_width();
  if node
    .children
    .iter()
    .enumerate()
    .all(|(index, child)| index == front_index || child.is_empty_group())
  {
    // An empty label-column flow leaves the complete canvas to the tree.
    let x = left + (width - front_width) * 0.5;
    front.place(&mut node.children[front_index], x);
    return;
  }
  if !constraints.iter().any(|bound| {
    is_user_defined_constraint(bound.target)
      && matches!(bound.reference, C::Width | C::Height)
      && !bound.ref_for_name.is_empty()
  }) {
    return;
  }

  // User variables owned by the composite refer to the fitted leaf bounds.
  // Re-evaluate their dependencies against those bounds, including a gap
  // derived from a panel, before resolving the sibling row.
  let mut fitted_panels = HashMap::new();
  let source = &node.children[front_index];
  for slot in &front.slots {
    record_panel_sizes(
      slot,
      &source.children[slot.index],
      front.scale,
      &mut fitted_panels,
    );
  }
  let linked_variables: HashSet<_> = constraints
    .iter()
    .filter(|bound| {
      is_user_defined_constraint(bound.target)
        && matches!(bound.reference, C::Width | C::Height)
        && fitted_panels.contains_key(&bound.ref_for_name)
    })
    .map(|bound| (bound.for_name.as_str(), bound.target))
    .collect();
  if linked_variables.is_empty() {
    return;
  }
  let mut values = properties.clone();
  for (name, (width, height)) in &fitted_panels {
    values
      .entry(name.clone())
      .or_default()
      .extend([(C::Width, *width), (C::Height, *height)]);
  }
  let dependencies: Vec<_> = constraints
    .iter()
    .filter(|bound| {
      !matches!(bound.target, C::Width | C::Height) || !fitted_panels.contains_key(&bound.for_name)
    })
    .cloned()
    .collect();
  solve_layout_constraints(&dependencies, &mut values);

  let backgrounds: Vec<_> = node
    .children
    .iter()
    .enumerate()
    .filter_map(|(index, row)| {
      if index == front_index {
        return None;
      }
      ColumnRow::measure(row, front.side, &values, &linked_variables).map(|plan| (index, plan))
    })
    .collect();
  if backgrounds.is_empty() {
    return;
  }
  let span = backgrounds
    .iter()
    .fold(front_width, |span, (_, row)| span.max(row.width));
  let origin = |row_width| {
    left
      + (width - span) * 0.5
      + if front.side == ParentSide::Right {
        span - row_width
      } else {
        0.0
      }
  };
  let front_x = origin(front_width);
  for (index, row) in backgrounds {
    let x = origin(row.width);
    row.place(&mut node.children[index], x, front.side);
  }
  front.place(&mut node.children[front_index], front_x);
}

fn linear_side(row: &DiagramShapeNode) -> Option<(&LayoutAlgorithm, ParentSide)> {
  let alg = algorithm(row)?;
  if alg.kind != Algorithm::Linear
    || !across(alg)
    || row.has_geometry
    || row.width <= 0.0
    || row.height <= 0.0
    || row.custom_scale != (1.0, 1.0)
  {
    return None;
  }
  let side = if alg.linear_direction == LinearDirection::Left {
    ParentSide::Left
  } else {
    ParentSide::Right
  };
  Some((alg, side))
}

struct HierarchyRow {
  side: ParentSide,
  width: f32,
  scale: f32,
  top: f32,
  slots: Vec<Slot>,
}

impl HierarchyRow {
  fn measure(row: &DiagramShapeNode, properties: &Properties) -> Option<Self> {
    let (alg, side) = linear_side(row)?;
    let mut slots = Vec::with_capacity(row.children.len());
    let mut width = 0.0_f64;
    let mut height = 0.0_f32;
    for (index, part) in row.children.iter().enumerate() {
      let mut slot = if branch_side(part) == Some(side) {
        branches(part, index, properties, 0.0, side)?
      } else if part.is_empty_group() && algorithm(part)?.kind == Algorithm::Space {
        Slot::new(
          index,
          0.0,
          property(properties, &part.internal_name, C::Width)?,
        )
      } else {
        return None;
      };
      slot.y = width as f32;
      width += f64::from(slot.height);
      height = height.max(slot.width);
      slots.push(slot);
    }
    if width <= 0.0 || height <= 0.0 {
      return None;
    }
    let scale =
      layout_fit_scale(row.width, width).min(layout_fit_scale(row.height, f64::from(height)));
    let top = axis_alignment_offset(
      row.height,
      height * scale,
      alg.vertical_alignment.unwrap_or(AxisAlignment::Center),
    );
    for slot in &mut slots {
      slot.x = axis_alignment_offset(
        height,
        slot.width,
        alg.node_vertical_alignment.unwrap_or(AxisAlignment::Center),
      );
    }
    Some(Self {
      side,
      width: width as f32,
      scale,
      top,
      slots,
    })
  }

  fn fitted_width(&self) -> f32 {
    self.width * self.scale
  }

  fn place(self, row: &mut DiagramShapeNode, x: f32) {
    row.x = x;
    row.width = self.fitted_width();
    row.linear_children_placed = true;
    for slot in self.slots {
      let part = &mut row.children[slot.index];
      slot.apply(part, self.scale, self.side, self.width, true);
      part.y += self.top;
    }
  }
}

fn record_panel_sizes(
  slot: &Slot,
  node: &DiagramShapeNode,
  scale: f32,
  fitted: &mut HashMap<String, (f32, f32)>,
) {
  if slot.children.is_empty() && slot.connector.is_none() && slot.width > 0.0 {
    fitted.insert(
      node.internal_name.clone(),
      (slot.height * scale, slot.width * scale),
    );
  }
  for child in &slot.children {
    record_panel_sizes(child, &node.children[child.index], scale, fitted);
  }
}

struct ColumnRow {
  width: f32,
  slots: Vec<ColumnSlot>,
}

struct ColumnSlot {
  width: f32,
  spacer: bool,
  variables: Vec<(C, f32)>,
}

impl ColumnRow {
  fn measure(
    row: &DiagramShapeNode,
    side: ParentSide,
    properties: &Properties,
    linked: &HashSet<(&str, C)>,
  ) -> Option<Self> {
    if linear_side(row)?.1 != side {
      return None;
    }
    let mut depends_on_fit = false;
    let mut columns = 0.0_f64;
    let mut gaps = 0.0_f64;
    let mut slots = Vec::with_capacity(row.children.len());
    for part in &row.children {
      if part.has_geometry
        || algorithm(part)?.kind != Algorithm::Composite
        || part.children.is_empty()
      {
        return None;
      }
      let variables: Vec<_> = properties
        .get(&part.internal_name)?
        .iter()
        .filter_map(|(&key, &value)| is_user_defined_constraint(key).then_some((key, value)))
        .collect();
      let measurements: Vec<_> = expand_constraints_for_children(part, &part.constraints)
        .into_iter()
        .filter(|bound| matches!(bound.target, C::Width | C::WidthOffset | C::Left))
        .collect();
      depends_on_fit |= measurements.iter().any(|bound| {
        bound.ref_for_name.is_empty()
          && linked.contains(&(part.internal_name.as_str(), bound.reference))
      });
      let mut values = Properties::from([(
        String::new(),
        HashMap::from([(C::Width, row.width), (C::Height, row.height)]),
      )]);
      values.get_mut("")?.extend(variables.iter().copied());
      solve_layout_constraints(&measurements, &mut values);
      let spacer = part.children.iter().all(|child| {
        child.is_empty_group() && algorithm(child).is_some_and(|alg| alg.kind == Algorithm::Space)
      });
      let width = part
        .children
        .iter()
        .map(|child| {
          let slot = values.get(&child.internal_name)?;
          let extent = layout_property_value(slot, C::Width)?;
          Some(layout_property_value(slot, C::Left).unwrap_or_default() + extent)
        })
        .try_fold(f32::NEG_INFINITY, |width, extent| Some(width.max(extent?)))?;
      // A composite spacer contributes its occupied span, including when
      // the authored width offset extends it in the negative direction.
      let width = if spacer { width.abs() } else { width.max(0.0) };
      if spacer {
        gaps += f64::from(width);
      } else {
        columns += f64::from(width);
      }
      slots.push(ColumnSlot {
        width,
        spacer,
        variables,
      });
    }
    if !depends_on_fit || gaps > f64::from(row.width) {
      return None;
    }
    // Keep the measured space widths while fitting the drawn columns in
    // the remaining canvas.
    let scale = layout_fit_scale((f64::from(row.width) - gaps) as f32, columns);
    let width = slots
      .iter_mut()
      .map(|slot| {
        if !slot.spacer {
          slot.width *= scale;
        }
        f64::from(slot.width)
      })
      .sum::<f64>() as f32;
    (width.is_finite() && width >= 0.0).then_some(Self { width, slots })
  }

  fn place(self, row: &mut DiagramShapeNode, x: f32, side: ParentSide) {
    row.x = x;
    row.width = self.width;
    row.linear_children_placed = true;
    let mut cursor = 0.0;
    for (part, slot) in row.children.iter_mut().zip(self.slots) {
      part.x = if side == ParentSide::Right {
        self.width - cursor - slot.width
      } else {
        cursor
      };
      part.y = 0.0;
      part.width = slot.width;
      part.height = row.height;
      part.outer_user_values = slot.variables;
      cursor += slot.width;
    }
  }
}
