use kurbo::{Rect, Size};

use super::{
  AxisAlignment, ContinueDirection, DiagramConstraint, DiagramShapeNode, GrowDirection,
  LayoutAlgorithm, composite, dgm, expand_constraints_for_children, layout_fit_scale,
  layout_property_value, linear, shape_rotation_degrees, solve_layout_constraints,
};
use dgm::{ConstraintRelationshipValues as Scope, ConstraintValues as C};

pub(super) fn layout_composite_slots(
  node: &mut DiagramShapeNode,
  algorithm: &LayoutAlgorithm,
  constraints: &[DiagramConstraint],
) -> Option<()> {
  let center_lines = algorithm.offset == dgm::OffsetValues::Center;
  if algorithm.breakpoint != dgm::BreakpointValues::EndCanvas
    || !center_alignment(algorithm.horizontal_alignment)
    || !center_alignment(algorithm.vertical_alignment)
    || (!center_lines && constraints.iter().any(|c| c.target == C::AlignmentOffset))
  {
    return None;
  }
  let mut cells = node.children.iter().filter(|child| !is_transition(child));
  let first = cells.next()?;
  let ratio = f64::from(composite::child_aspect(first)?);
  let spacer = node.children.iter().find(|child| is_transition(child));
  let canvas = Size::new(f64::from(node.width), f64::from(node.height));
  let constraints = expand_constraints_for_children(node, constraints);
  let find = |name: &str, target| {
    constraints
      .iter()
      .rfind(|c| c.for_name == name && c.target == target)
  };
  let cell_name = first.internal_name.as_str();
  let canvas_value = |c: &DiagramConstraint| {
    (c.ref_for_name.is_empty() && c.reference_relationship.unwrap_or_default() == Scope::_Self)
      .then(|| proportional_value(c, canvas))
      .flatten()
  };
  let width = canvas_value(find(cell_name, C::Width)?)?;
  let height_constraint = find(cell_name, C::Height);
  let height_factor = height_constraint
    .is_none()
    .then(|| cell_height_factor(first))
    .flatten();
  let proportional_height = height_factor.is_some();
  let height = if let Some(height) = height_constraint {
    canvas_value(height)?
  } else {
    width * height_factor?
  };
  let raw = Size::new(width, height);
  if width <= 0.0 || height <= 0.0 || !ratio.is_finite() || ratio <= 0.0 {
    return None;
  }
  let size = if proportional_height {
    // The cell already owns its height through a local h = w × factor
    // constraint. Its parent's width sets the scale on both axes.
    raw
  } else {
    if ratio < width / height {
      // Height-bound inputs can require a different fit for each cell.
      return None;
    }
    Size::new(width, width / ratio)
  };
  let bounds = composite_bounds(first, size, proportional_height)?;
  let cell_count = cells.try_fold(1usize, |count, cell| {
    (cell.internal_name == cell_name
      && composite::child_aspect(cell) == Some(ratio as f32)
      && (!proportional_height || cell_height_factor(cell) == height_factor)
      && composite_bounds(cell, size, proportional_height) == Some(bounds))
    .then_some(count + 1)
  })?;
  if constraints.iter().any(|c| {
    (c.for_name == cell_name || spacer.is_some_and(|spacer| c.for_name == spacer.internal_name))
      && is_geometry_property(c.target)
      && !matches!(c.target, C::Width | C::Height)
  }) {
    return None;
  }
  let transition = if let Some(spacer) = spacer {
    let spacer_name = spacer.internal_name.as_str();
    if node
      .children
      .iter()
      .any(|child| is_transition(child) && child.internal_name != spacer_name)
    {
      return None;
    }
    let along = find(spacer_name, C::Width)?;
    let source = match along.ref_for_name.as_str() {
      name if name == spacer_name && along.reference == C::Height => {
        let height = find(spacer_name, C::Height)?;
        (height.ref_for_name == cell_name).then_some(proportional_value(height, raw)?)?
      }
      name if name == cell_name => dimension(raw, along.reference)?,
      _ => return None,
    };
    let transition = source * proportion(along)?;
    if transition <= 0.0 {
      return None;
    }
    transition
  } else if cell_count == 1 && proportional_height {
    0.0
  } else {
    return None;
  };
  let spacing = find("", C::Spacing)?;
  let raw_spacing = proportional_value(spacing, raw)?;
  if spacing.ref_for_name != cell_name || raw_spacing <= 0.0 {
    return None;
  }

  let column_flow = algorithm.flow_direction == dgm::FlowDirectionValues::Column;
  let grid_size = |occupied: Size, count, lines, transition, spacing| {
    let span = |extent, gap, n: usize| extent * n as f64 + gap * n.saturating_sub(1) as f64;
    if column_flow {
      Size::new(
        span(occupied.width, spacing, lines),
        span(occupied.height, transition, count),
      )
    } else {
      Size::new(
        span(occupied.width, transition, count),
        span(occupied.height, spacing, lines),
      )
    }
  };
  let authored = bounds.authored.size();
  // Cells that derive their height from width consume their full horizontal
  // pitch when choosing a row break. An independent height allocation fits
  // the cells first and uses transition extents when scaling the chosen grid.
  let break_gap = if proportional_height { transition } else { 0.0 };
  let (per_line, lines, _) = (1..=cell_count)
    .map(|count| {
      let lines = cell_count.div_ceil(count);
      let grid = grid_size(authored, count, lines, break_gap, raw_spacing);
      let fit = (canvas.width / grid.width)
        .min(canvas.height / grid.height)
        .min(1.0);
      (count, lines, fit)
    })
    .max_by(|a, b| a.2.total_cmp(&b.2))?;
  let raw_grid = grid_size(authored, per_line, lines, transition, raw_spacing);
  let scale = f64::from(
    layout_fit_scale(node.width, raw_grid.width)
      .min(layout_fit_scale(node.height, raw_grid.height)),
  );
  if !scale.is_finite() || scale <= 0.0 {
    return None;
  }
  // A fitted grid refreshes sp from the drawn cell before its anchors move.
  // The transition retains its original reference, scaled with the grid.
  let occupied = bounds.positioned.size();
  let spacing = if scale < 1.0 {
    proportional_value(spacing, authored)?
  } else {
    raw_spacing
  };
  let grid = grid_size(occupied, per_line, lines, transition, spacing);
  let origin = (canvas.to_vec2() - grid.to_vec2() * scale) / 2.0;
  let rtl = matches!(
    algorithm.grow_direction,
    GrowDirection::TopRight | GrowDirection::BottomRight
  );
  let upward = matches!(
    algorithm.grow_direction,
    GrowDirection::BottomLeft | GrowDirection::BottomRight
  );
  node.children.retain(|child| !is_transition(child));
  for (line, children) in node.children.chunks_mut(per_line).enumerate() {
    let reverse = algorithm.continue_direction == ContinueDirection::ReverseDirection
      && !line.is_multiple_of(2);
    let spare = if center_lines {
      (per_line - children.len()) as f64 / 2.0
    } else {
      0.0
    };
    let count = children.len();
    for (index, child) in children.iter_mut().enumerate() {
      let index = if reverse { count - index - 1 } else { index };
      let main = index as f64 + spare;
      let cross = line as f64;
      let (x, y) = if column_flow {
        (
          cross * (occupied.width + spacing),
          main * (occupied.height + transition),
        )
      } else {
        (
          main * (occupied.width + transition),
          cross * (occupied.height + spacing),
        )
      };
      let x = origin.x + x * scale;
      let y = origin.y + y * scale;
      let x = if rtl {
        canvas.width - x - occupied.width * scale
      } else {
        x
      };
      let y = if upward {
        canvas.height - y - occupied.height * scale
      } else {
        y
      };
      child.x = (x - bounds.positioned.x0 * scale) as f32;
      child.y = (y - bounds.positioned.y0 * scale) as f32;
      child.width = (size.width * scale) as f32;
      child.height = (size.height * scale) as f32;
      child.size_constraints_applied = true;
      child.composite_anchor_scale = Some(bounds.anchor_scale as f32);
    }
  }
  Some(())
}

#[derive(Clone, Copy, PartialEq)]
struct CompositeBounds {
  authored: Rect,
  positioned: Rect,
  anchor_scale: f64,
}

fn composite_bounds(
  cell: &DiagramShapeNode,
  size: Size,
  proportional_height: bool,
) -> Option<CompositeBounds> {
  if cell.has_geometry
    || !has_fixed_coordinates(cell, proportional_height)
    || cell.children.is_empty()
  {
    return None;
  }
  let [algorithm] = cell.algorithms.as_slice() else {
    return None;
  };
  if algorithm.horizontal_alignment.is_some() || algorithm.vertical_alignment.is_some() {
    return None;
  }
  let constraints = expand_constraints_for_children(cell, &cell.constraints);
  let mut properties =
    composite::properties(cell, (size.width as f32, size.height as f32), &constraints);
  solve_layout_constraints(&constraints, &mut properties);
  let mut rectangles = Vec::with_capacity(cell.children.len());
  for child in &cell.children {
    if !has_fixed_coordinates(child, false) || !child.children.is_empty() || !child.draws_geometry()
    {
      return None;
    }
    let geometry = constraints
      .iter()
      .filter(|c| c.for_name == child.internal_name && is_geometry_property(c.target));
    if geometry
      .clone()
      .any(|c| !supported_cell_constraint(c, cell))
      || ![C::Width, C::Height]
        .into_iter()
        .all(|axis| geometry.clone().any(|c| c.target == axis))
    {
      return None;
    }
    let slot = properties.get(&child.internal_name)?;
    let value = |property| layout_property_value(slot, property).map(f64::from);
    let (x, y) = (
      value(C::Left).unwrap_or_default(),
      value(C::Top).unwrap_or_default(),
    );
    let (width, height) = (value(C::Width)?, value(C::Height)?);
    if width <= 0.0 || height <= 0.0 {
      return None;
    }
    rectangles.push(Rect::new(x, y, x + width, y + height));
  }
  let authored = rectangles.iter().copied().reduce(|a, b| a.union(b))?;
  // A cell drawing smaller than its aspect frame compresses anchor offsets
  // on both axes while the children's authored width and height stay fixed.
  let anchor_scale = (authored.width() / size.width)
    .min(authored.height() / size.height)
    .min(1.0);
  let positioned = if anchor_scale < 1.0 {
    rectangles
      .into_iter()
      .map(|rect| rect + rect.origin().to_vec2() * (anchor_scale - 1.0))
      .reduce(|a, b| a.union(b))?
  } else {
    authored
  };
  Some(CompositeBounds {
    authored,
    positioned,
    anchor_scale,
  })
}

fn supported_cell_constraint(constraint: &DiagramConstraint, cell: &DiagramShapeNode) -> bool {
  let position = matches!(constraint.target, C::Left | C::Top);
  if !position && !matches!(constraint.target, C::Width | C::Height) {
    return false;
  }
  match constraint.reference_relationship.unwrap_or_default() {
    Scope::_Self if constraint.ref_for_name.is_empty() => {
      matches!(constraint.reference, C::Width | C::Height) && proportion(constraint).is_some()
        || (position
          && constraint.reference == C::None
          && !constraint.has_value
          && constraint.operator.unwrap_or_default() == dgm::BoolOperatorValues::None)
    }
    Scope::Child if position => {
      matches!(
        constraint.reference,
        C::Left | C::Top | C::Right | C::Bottom
      ) && proportion(constraint).is_some()
        && cell
          .children
          .iter()
          .any(|child| child.internal_name == constraint.ref_for_name)
    }
    _ => false,
  }
}

fn center_alignment(alignment: Option<AxisAlignment>) -> bool {
  alignment.is_none_or(|alignment| alignment == AxisAlignment::Center)
}

fn is_transition(node: &DiagramShapeNode) -> bool {
  node.data_node_type == Some(dgm::ElementValues::SiblingTransition)
    && node.text_body.is_empty()
    && linear::is_invisible_space(node)
}

fn cell_height_factor(node: &DiagramShapeNode) -> Option<f64> {
  node.direct_constraints.iter().find_map(width_based_height)
}

fn width_based_height(constraint: &DiagramConstraint) -> Option<f64> {
  (constraint.target == C::Height
    && constraint.reference == C::Width
    && constraint.relationship.unwrap_or_default() == Scope::_Self
    && constraint.reference_relationship.unwrap_or_default() == Scope::_Self
    && constraint.for_name.is_empty()
    && constraint.ref_for_name.is_empty())
  .then(|| proportion(constraint))
  .flatten()
}

fn has_fixed_coordinates(node: &DiagramShapeNode, proportional_height: bool) -> bool {
  node.custom_scale == (1.0, 1.0)
    && node.neighbor_offset_fraction == (0.0, 0.0)
    && node.move_with.is_none()
    && !node.is_connector
    && shape_rotation_degrees(node).rem_euclid(360.0) == 0.0
    && !node.direct_constraints.iter().any(|c| {
      c.relationship.unwrap_or_default() == Scope::_Self
        && is_geometry_property(c.target)
        && !(proportional_height && width_based_height(c).is_some())
    })
}

fn is_geometry_property(property: C) -> bool {
  matches!(
    property,
    C::Left
      | C::LeftOffset
      | C::Top
      | C::TopOffset
      | C::Right
      | C::RightOffset
      | C::Bottom
      | C::BottomOffset
      | C::CenterHeight
      | C::CenterWidth
      | C::CenterXOffset
      | C::CenterYOffset
      | C::Width
      | C::Height
      | C::WidthOffset
      | C::HeightOffset
      | C::Diameter
  )
}

fn proportional_value(constraint: &DiagramConstraint, size: Size) -> Option<f64> {
  Some(dimension(size, constraint.reference)? * proportion(constraint)?)
}

fn proportion(constraint: &DiagramConstraint) -> Option<f64> {
  (!constraint.has_value
    && constraint.factor.is_finite()
    && matches!(
      constraint.operator.unwrap_or_default(),
      dgm::BoolOperatorValues::None | dgm::BoolOperatorValues::Equal
    ))
  .then_some(f64::from(constraint.factor))
}

fn dimension(size: Size, axis: C) -> Option<f64> {
  match axis {
    C::Width => Some(size.width),
    C::Height => Some(size.height),
    _ => None,
  }
}
