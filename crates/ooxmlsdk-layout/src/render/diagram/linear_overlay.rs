//! Horizontal linear layouts that step back before drawing a background.

use super::{
  DiagramConstraint, DiagramShapeNode, LinearBounds, LinearDirection, SecondaryFontSize, dgm,
  expand_constraints_for_children, font_height, is_user_defined_constraint, layout_fit_scale,
  millimeters_to_points, solve_layout_constraints,
};
use dgm::ConstraintValues as C;
use std::collections::HashMap;

type Properties = HashMap<String, HashMap<C, f32>>;

pub(super) fn layout(node: &mut DiagramShapeNode) -> Option<LinearBounds> {
  let [foreground @ .., retreat, background] = node.children.as_slice() else {
    return None;
  };
  if foreground.is_empty() || !retreat.is_empty_group() || !background.draws_geometry() {
    return None;
  }
  let constraints = expand_constraints_for_children(node, &node.constraints);
  let widths = row_widths(node, &constraints);
  let width = |part: &DiagramShapeNode| widths.get(&part.internal_name)?.get(&C::Width).copied();
  let retreat_width = width(retreat)?;
  let background_width = width(background)?;
  if retreat_width >= 0.0
    || retreat_width < -node.width
    || background_width <= 0.0
    || background_width > node.width
  {
    return None;
  }
  let font_link = constraints.iter().find(|c| {
    c.for_name == background.internal_name
      && c.target == C::Height
      && c.reference == C::PrimaryFontSize
      && !c.ref_for_name.is_empty()
      && c.factor.is_finite()
      && c.factor > 0.0
  })?;
  let source = &font_link.ref_for_name;
  let font_bound = node.height / millimeters_to_points(font_link.factor);
  let (minimum, preferred) = font_height::primary_font_bounds(node, &constraints, source)?;
  let font_size = font_bound.floor().clamp(minimum, preferred);
  let mut heights = font_height::solve_fonts(&constraints, source, font_size);
  let height_constraints: Vec<_> = constraints
    .iter()
    .filter(|c| c.target == C::Height)
    .cloned()
    .collect();
  solve_layout_constraints(&height_constraints, &mut heights);
  let background_height = *heights.get(&background.internal_name)?.get(&C::Height)?;

  let mut fixed = 0.0_f64;
  let mut flexible = 0.0_f64;
  let mut slots = Vec::with_capacity(foreground.len());
  for child in foreground {
    let preferred_width = width(child)?.max(0.0);
    let column = if child.is_empty_group() {
      None
    } else {
      Some(Column::plan(child, &heights)?)
    };
    let scale = column.as_ref().map_or(1.0, |column| column.width_scale);
    let shrinks = child_shrinks(node, child, &constraints);
    let occupied = f64::from(preferred_width) * f64::from(scale);
    if shrinks {
      flexible += occupied;
    } else {
      fixed += occupied;
    }
    slots.push((preferred_width, scale, shrinks, column));
  }
  // The background and its signed retreat keep their authored widths. The
  // ordinary row also has to fit when those two widths cancel one another.
  let row_width = node
    .width
    .min(node.width - retreat_width - background_width);
  if flexible <= 0.0 || f64::from(row_width) <= fixed {
    return None;
  }
  let fit = layout_fit_scale((f64::from(row_width) - fixed) as f32, flexible);
  let row_height = slots
    .iter()
    .filter_map(|slot| slot.3.as_ref().map(|column| column.height))
    .fold(background_height, f32::max);
  let top = (node.height - row_height).max(0.0) * 0.5;
  let mut cursor = 0.0;
  for (child, (preferred_width, scale, shrinks, column)) in node.children.iter_mut().zip(slots) {
    let base_width = preferred_width * if shrinks { fit } else { 1.0 };
    let occupied = base_width * scale;
    child.x = cursor + (occupied - base_width) * 0.5;
    child.y = top;
    child.width = base_width;
    if let Some(column) = column {
      column.place(child);
    }
    cursor += occupied;
  }
  let row_end = cursor;
  cursor += retreat_width;
  let [.., retreat, background] = node.children.as_mut_slice() else {
    unreachable!("overlay children were checked above");
  };
  (retreat.x, retreat.y, retreat.width, retreat.height) = (cursor, top, 0.0, 0.0);
  (
    background.x,
    background.y,
    background.width,
    background.height,
  ) = (cursor, top, background_width, background_height);
  Some(LinearBounds {
    horizontal: true,
    span: 0.0_f32.min(cursor)..row_end.max(cursor + background_width),
  })
}

fn row_widths(node: &DiagramShapeNode, constraints: &[DiagramConstraint]) -> Properties {
  let mut canvas = HashMap::from([(C::Width, node.width), (C::Height, node.height)]);
  canvas.extend(node.outer_user_values.iter().copied());
  let authored: Vec<_> = constraints
    .iter()
    .filter(|c| c.target == C::Width || is_user_defined_constraint(c.target))
    .cloned()
    .collect();
  let mut properties = Properties::from([(String::new(), canvas)]);
  solve_layout_constraints(&authored, &mut properties);
  properties
}

fn child_shrinks(
  node: &DiagramShapeNode,
  child: &DiagramShapeNode,
  constraints: &[DiagramConstraint],
) -> bool {
  let rule_allows = |name: &str| {
    node
      .rules
      .iter()
      .any(|rule| rule.target == C::Width && !rule.for_name.is_empty() && rule.for_name == name)
  };
  rule_allows(&child.internal_name)
    || constraints.iter().any(|c| {
      c.for_name == child.internal_name
        && c.target == C::Width
        && c.reference == C::Width
        && rule_allows(&c.ref_for_name)
    })
}

struct Column {
  parts: Vec<(f32, Option<(f32, SecondaryFontSize)>)>,
  height: f32,
  width_scale: f32,
}

impl Column {
  fn plan(node: &DiagramShapeNode, heights: &Properties) -> Option<Self> {
    if node.children.is_empty()
      || node.custom_scale != (1.0, 1.0)
      || !node.algorithms.iter().any(|a| {
        a.kind == dgm::AlgorithmValues::Linear && a.linear_direction == LinearDirection::Top
      })
    {
      return None;
    }
    let mut height = 0.0_f32;
    let mut cursor = 0.0;
    let mut width_scale = 1.0_f32;
    let mut parts = Vec::with_capacity(node.children.len());
    for part in &node.children {
      if !part.children.is_empty()
        || !node.constraints.iter().any(|c| {
          c.for_name == part.internal_name
            && c.target == C::Width
            && c.reference == C::Width
            && c.ref_for_name.is_empty()
            && c.factor == 1.0
        })
      {
        return None;
      }
      let properties = heights.get(&part.internal_name)?;
      let extent = *properties.get(&C::Height)?;
      let fonts = properties.get(&C::PrimaryFontSize).map(|font| {
        (
          *font,
          properties
            .get(&C::SecondaryFontSize)
            .copied()
            .map_or_else(SecondaryFontSize::default, SecondaryFontSize::Points),
        )
      });
      cursor += extent;
      height = height.max(cursor);
      width_scale = width_scale.max(part.custom_scale.0);
      parts.push((extent, fonts));
    }
    Some(Self {
      parts,
      height,
      width_scale,
    })
  }

  fn place(self, column: &mut DiagramShapeNode) {
    column.height = self.height;
    column.linear_children_placed = true;
    let mut cursor = 0.0;
    for (part, (height, fonts)) in column.children.iter_mut().zip(self.parts) {
      part.x = 0.0;
      part.y = cursor;
      part.width = column.width;
      part.height = height.max(0.0);
      if !part.text_body.custom_text && !part.text_body.has_direct_font_size() {
        part.resolved_layout_fonts = fonts;
      }
      cursor += height;
    }
  }
}
