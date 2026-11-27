//! Linear groups whose child sizes depend on another child's descendants.
//!
//! ECMA-376 §21.4.2.8 resolves for/refFor in the declaring layout node.
//! A nested row or column consumes those dimensions in its own direction.

use super::{
  AxisAlignment, DiagramConstraint, DiagramLabelFit, DiagramNamedBounds, DiagramShapeNode,
  LayoutAlgorithm, LinearBounds, LinearDirection, align_children_in_parent,
  apply_constraint_to_layout, axis_alignment_offset, block_connector_geometry,
  child_cross_axis_offset, connector_properties, dgm, diagram_bounds_attachment,
  diagram_bounds_center, diagram_element_type_matches, direct_constraint_applies_to_node,
  expand_constraints_for_children, font_height, layout_fit_scale, millimeters_to_points,
  padded_connector_segment, solve_layout_constraints,
};
use dgm::ConstraintValues::{self as C, Height, Width};
use std::collections::HashMap;

type Properties = HashMap<String, HashMap<dgm::ConstraintValues, f32>>;

pub(super) fn is_horizontal(algorithm: &LayoutAlgorithm) -> bool {
  algorithm.child_direction.map_or_else(
    || {
      matches!(
        algorithm.linear_direction,
        LinearDirection::Left | LinearDirection::Right
      )
    },
    |direction| direction == dgm::ChildDirectionValues::Horizontal,
  )
}

pub(super) fn align_nested_rows(
  children: &mut [DiagramShapeNode],
  canvas_width: f32,
  algorithm: &LayoutAlgorithm,
) {
  let Some(row_alignment) = algorithm.node_horizontal_alignment else {
    return;
  };
  if is_horizontal(algorithm) {
    return;
  }
  let mut rows = children.iter().filter(|row| !row.is_empty_group());
  let Some(first) = rows.next() else { return };
  let row_name = &first.internal_name;
  let is_row = |row: &DiagramShapeNode| {
    row.internal_name == *row_name
      && !row.has_geometry
      && matches!(row.algorithms.as_slice(), [layout] if layout.kind == dgm::AlgorithmValues::Linear && is_horizontal(layout))
      && row.children.iter().all(|child| child.children.is_empty())
  };
  if !is_row(first) || !rows.all(is_row) {
    return;
  }
  // The column aligns the repeated row frames as a band. Its node alignment
  // then applies to what each row draws, including a row missing optional cells.
  let band = children
    .iter()
    .filter(|row| !row.is_empty_group())
    .map(|row| row.width)
    .fold(0.0, f32::max);
  let origin = axis_alignment_offset(
    canvas_width,
    band,
    algorithm
      .horizontal_alignment
      .unwrap_or(AxisAlignment::Center),
  );
  for row in children {
    let (left, right) = row
      .children
      .iter()
      .filter(|child| !child.is_empty_group())
      .fold(
        (f32::INFINITY, f32::NEG_INFINITY),
        |(left, right), child| {
          let (width, _) = child.visual_size();
          let x = child.x + (child.width - width) * 0.5;
          (left.min(x), right.max(x + width))
        },
      );
    if left < right {
      row.x = origin + axis_alignment_offset(band, right - left, row_alignment) - left;
    }
  }
}

#[derive(Clone, Debug)]
pub(super) struct NamedConnector {
  pub(super) constraints: Vec<DiagramConstraint>,
  pub(super) dimension: dgm::ConnectorDimensionValues,
  pub(super) end_arrow: bool,
}

// The same layout name can occur in every repeated group. Resolve each end
// inside its own branch after those groups have been placed.
pub(super) fn attach_named_connector(
  node: &mut DiagramShapeNode,
  before: &[DiagramShapeNode],
  after: &[DiagramShapeNode],
  origin: (f32, f32),
) -> bool {
  let Some(layout) = node.linear_connector.take() else {
    return false;
  };
  let (Some(source), Some(destination)) = (
    before.iter().rev().find_map(|branch| {
      named_branch_bounds(branch, node.connector_source_node.as_deref()?, origin)
    }),
    after.iter().find_map(|branch| {
      named_branch_bounds(branch, node.connector_destination_node.as_deref()?, origin)
    }),
  ) else {
    return false;
  };
  let start = diagram_bounds_attachment(
    &source,
    node.connector_begin_points.as_deref(),
    diagram_bounds_center(&destination),
    node.connector_route_shortest_distance,
  );
  let end = diagram_bounds_attachment(
    &destination,
    node.connector_end_points.as_deref(),
    diagram_bounds_center(&source),
    node.connector_route_shortest_distance,
  );
  let direction = (end.0 - start.0, end.1 - start.1);
  let gap = direction.0.hypot(direction.1);
  let resolved = connector_properties(node, &layout.constraints, Some(gap));
  let begin = resolved(C::BeginningPadding).unwrap_or_default().max(0.0);
  let finish = resolved(C::EndPadding).unwrap_or_default().max(0.0);
  let (start, end) = if gap > 0.0 && begin + finish > gap {
    // Office centers a collapsed connector between its two padded ends.
    let offset = 0.5 * (1.0 + (begin - finish) / gap);
    let center = (
      start.0 + direction.0 * offset,
      start.1 + direction.1 * offset,
    );
    (center, center)
  } else {
    padded_connector_segment(start, end, begin, finish)
  };
  let width = (end.0 - start.0).hypot(end.1 - start.1);
  let head = resolved(C::ArrowheadHeight).unwrap_or(node.height).max(0.0);
  let stem = resolved(C::StemThickness)
    .unwrap_or(0.6 * node.height)
    .max(0.0);
  let head_length = resolved(C::ArrowheadWidth)
    .unwrap_or(0.5 * node.height)
    .max(0.0);
  node.connector_dimension = layout.dimension;
  node.connector_end_arrow = layout.end_arrow;
  let height = block_connector_geometry(node, width, head, stem, head_length);
  node.connector_angle_deg = direction.1.atan2(direction.0).to_degrees();
  node.shape_rotation_deg = node.connector_angle_deg;
  node.x = (start.0 + end.0 - width) * 0.5 - origin.0;
  node.y = (start.1 + end.1 - height) * 0.5 - origin.1;
  let center_offset = ((width - node.width) * 0.5, (height - node.height) * 0.5);
  for child in &mut node.children {
    child.x += center_offset.0;
    child.y += center_offset.1;
  }
  (node.width, node.height) = (width, height);
  node.connector_beginning_padding = 0.0;
  node.connector_end_padding = 0.0;
  node.connector_start_override = Some((start.0 - origin.0 - node.x, start.1 - origin.1 - node.y));
  node.connector_end_override = Some((end.0 - origin.0 - node.x, end.1 - origin.1 - node.y));
  true
}

fn named_branch_bounds(
  node: &DiagramShapeNode,
  name: &str,
  origin: (f32, f32),
) -> Option<DiagramNamedBounds> {
  let (x, y) = (origin.0 + node.x, origin.1 + node.y);
  if node.internal_name == name && !node.is_connector {
    return Some(DiagramNamedBounds {
      name: node.internal_name.clone(),
      x,
      y,
      width: node.width,
      height: node.height,
    });
  }
  node
    .children
    .iter()
    .find_map(|child| named_branch_bounds(child, name, (x, y)))
}

fn solve_sizes(
  node: &DiagramShapeNode,
  constraints: &[DiagramConstraint],
  canvas: [f32; 2],
) -> Properties {
  let mut sizes = Properties::from([(
    String::new(),
    HashMap::from([(Width, canvas[0]), (Height, canvas[1])]),
  )]);
  let mut limits = Vec::new();
  for child in &node.children {
    if limits
      .iter()
      .any(|c: &DiagramConstraint| c.for_name == child.internal_name)
    {
      continue;
    }
    for constraint in &child.direct_constraints {
      if direct_constraint_applies_to_node(constraint, child)
        && matches!(constraint.target, Width | Height)
        && matches!(constraint.reference, Width | Height)
        && constraint.reference != constraint.target
      {
        let mut limit = constraint.clone();
        limit.for_name.clone_from(&child.internal_name);
        limit.ref_for_name.clone_from(&child.internal_name);
        limits.push(limit);
      }
    }
  }
  // Keep the self bounds of a child in force when a sibling reads its size.
  // An unconstrained proposal can otherwise escape the child's h <= f*w
  // between two passes of the general constraint solver.
  for _ in 0..=constraints.len() {
    let before = sizes.clone();
    for constraint in constraints {
      if !constraint.for_name.is_empty() && matches!(constraint.target, Width | Height) {
        apply_constraint_to_layout(constraint, &mut sizes);
        for limit in limits.iter().filter(|c| c.for_name == constraint.for_name) {
          apply_constraint_to_layout(limit, &mut sizes);
        }
      }
    }
    if sizes == before {
      break;
    }
  }
  sizes
}

fn extents(node: &DiagramShapeNode, sizes: &Properties) -> [f32; 2] {
  let size = sizes.get(&node.internal_name);
  [Width, Height].map(|axis| size.and_then(|p| p.get(&axis)).copied().unwrap_or_default())
}

// A full-size geometry child with dependent annotations owns the occupied
// rectangle of its composite. The parent linear fit uses its custom size
// even when the geometry shrinks.
fn composite_geometry(node: &DiagramShapeNode) -> Option<usize> {
  if !node
    .algorithms
    .iter()
    .any(|a| a.kind == dgm::AlgorithmValues::Composite)
  {
    return None;
  }
  let mut drawn = node
    .children
    .iter()
    .enumerate()
    .filter(|(_, child)| child.has_geometry && !child.hidden_geometry);
  let (index, shape) = drawn.next()?;
  if drawn.next().is_some() {
    return None;
  }
  [Width, Height]
    .iter()
    .all(|axis| {
      node.constraints.iter().any(|c| {
        c.for_name == shape.internal_name
          && c.ref_for_name.is_empty()
          && c.target == *axis
          && c.reference == *axis
          && c.factor == 1.0
      })
    })
    .then_some(index)
}

pub(super) fn assign_descendant_sizes(
  node: &mut DiagramShapeNode,
  constraints: &[DiagramConstraint],
  sizes: &Properties,
) {
  for child in &mut node.children {
    for (index, axis) in [Width, Height].into_iter().enumerate() {
      if constraints.iter().any(|c| {
        c.relationship == Some(dgm::ConstraintRelationshipValues::Descendant)
          && c.for_name == child.internal_name
          && c.target == axis
          && c
            .point_type
            .is_none_or(|kind| diagram_element_type_matches(child.data_node_type, kind))
      }) {
        child.outer_linear_size[index] = sizes
          .get(&child.internal_name)
          .and_then(|p| p.get(&axis))
          .copied();
      }
    }
    assign_descendant_sizes(child, constraints, sizes);
  }
}

pub(super) fn layout_linked_dimensions(
  node: &mut DiagramShapeNode,
  algorithm: &LayoutAlgorithm,
  horizontal: bool,
  reverse: bool,
  label_fit: &mut DiagramLabelFit<'_>,
) -> Option<LinearBounds> {
  let primary = usize::from(!horizontal);
  let cross = 1 - primary;
  let inherited = node
    .children
    .iter()
    .all(|child| child.outer_linear_size[primary].is_some());
  let linked = node.constraints.iter().any(|c| {
    matches!(c.target, Width | Height)
      && c.reference_relationship == Some(dgm::ConstraintRelationshipValues::Descendant)
      && !c.ref_for_name.is_empty()
      && node
        .children
        .iter()
        .any(|child| child.internal_name == c.for_name)
  });
  let font_column = !horizontal
    && !inherited
    && node
      .constraints
      .iter()
      .any(|c| c.target == Height && c.reference == C::PrimaryFontSize);
  if !inherited && !linked && !font_column {
    return None;
  }
  let constraints = expand_constraints_for_children(node, &node.constraints);
  let mut canvas = [node.width, node.height];
  let mut sizes = solve_sizes(node, &constraints, canvas);
  let fitted_font =
    font_column && fit_font_heights(node, &constraints, &mut sizes, label_fit).is_some();
  if !inherited && !linked && !fitted_font {
    return None;
  }
  let mut scales = Vec::with_capacity(node.children.len());
  let mut total = 0.0_f64;
  for child in &node.children {
    let geometry = composite_geometry(child);
    let (sx, sy) = geometry.map_or((1.0, 1.0), |i| child.children[i].custom_scale);
    let scale = [sx, sy];
    total += f64::from(child.outer_linear_size[primary].unwrap_or(extents(child, &sizes)[primary]))
      * f64::from(scale[primary]);
    scales.push((geometry, scale));
  }
  if total <= 0.0 {
    return None;
  }
  let available = canvas[primary];
  let fit = if fitted_font {
    1.0
  } else if inherited {
    // The enclosing group supplied relative child lengths. Together they
    // fill this assigned axis, including when it is taller than their sum.
    (f64::from(available) / total) as f32
  } else {
    layout_fit_scale(available, total)
  };
  if !inherited && !fitted_font {
    canvas[primary] *= fit;
    sizes = solve_sizes(node, &constraints, canvas);
    for child in &mut node.children {
      assign_descendant_sizes(child, &constraints, &sizes);
    }
  }
  let mut row = Vec::with_capacity(node.children.len());
  let mut cross_extent = 0.0_f32;
  for (child, (_, scale)) in node.children.iter().zip(&scales) {
    let mut size = extents(child, &sizes);
    for i in 0..2 {
      if let Some(extent) = child.outer_linear_size[i] {
        size[i] = if i == primary { extent * fit } else { extent };
      }
      size[i] *= scale[i];
    }
    cross_extent = cross_extent.max(size[cross]);
    row.push(size);
  }
  let mut cursor = if reverse { available } else { 0.0 };
  let mut span = f32::INFINITY..f32::NEG_INFINITY;
  for ((child, size), (geometry, scale)) in node.children.iter_mut().zip(row).zip(scales) {
    let advance = size[primary];
    let mut position = [0.0; 2];
    position[primary] = if reverse { cursor - advance } else { cursor };
    cursor += if reverse { -advance } else { advance };
    if advance >= 0.0 {
      span.start = span.start.min(position[primary]);
      span.end = span.end.max(position[primary] + advance);
    }
    position[cross] = child_cross_axis_offset(
      cross_extent,
      size[cross],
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
    if let Some(index) = geometry {
      child.children[index].linear_geometry_scale = (scale[0], scale[1]);
      child.children[index].custom_scale = (1.0, 1.0);
    }
    (child.x, child.y) = (position[0], position[1]);
    (child.width, child.height) = (size[0].max(0.0), size[1].max(0.0));
    child.size_constraints_applied = true;
  }
  // Cross-axis node alignment applies inside the occupied row. The row
  // itself is aligned on the canvas independently.
  align_children_in_parent(
    node,
    (!horizontal).then_some(super::AxisAlignment::Center),
    horizontal.then_some(super::AxisAlignment::Center),
    None,
    None,
  );
  Some(LinearBounds { horizontal, span })
}

/// Font-linked heights occupy physical lengths after the font rule fits
/// the signed column. An unbounded horizontal group takes its tallest leaf.
fn fit_font_heights(
  node: &mut DiagramShapeNode,
  constraints: &[DiagramConstraint],
  sizes: &mut Properties,
  label_fit: &mut DiagramLabelFit<'_>,
) -> Option<()> {
  use dgm::BoolOperatorValues as Op;
  let preferred_height = |c: &&DiagramConstraint| {
    c.target == Height
      && c.reference == C::PrimaryFontSize
      && c.factor.is_finite()
      && matches!(c.operator.unwrap_or_default(), Op::None | Op::Equal)
  };
  let source = constraints
    .iter()
    .filter(preferred_height)
    .find(|c| {
      !c.ref_for_name.is_empty()
        && node
          .children
          .iter()
          .any(|child| child.internal_name == c.for_name && is_invisible_space(child))
    })?
    .ref_for_name
    .as_str();
  let factors: HashMap<_, _> = constraints
    .iter()
    .filter(preferred_height)
    .filter(|c| c.ref_for_name == source)
    .map(|c| (c.for_name.as_str(), c.factor))
    .collect();
  let mut advances = Vec::with_capacity(node.children.len());
  for child in &node.children {
    let name = child.internal_name.as_str();
    let factor = match factors.get(name) {
      Some(&factor) if factor >= 0.0 || is_invisible_space(child) => factor,
      Some(_) => return None,
      None => content_height_factor(child, constraints, &factors)?,
    };
    advances.push((name, factor));
  }
  let occupied = occupied_height(advances.iter().map(|&(_, factor)| factor));
  if occupied <= 0.0 || !occupied.is_finite() {
    return None;
  }
  let (font, minimum) = font_height::fit_primary_font(
    node,
    constraints,
    source,
    (node.height + 1.0 / 12_700.0) / millimeters_to_points(occupied),
  )?;
  // The explicitly font-linked preferences resolve before same-axis
  // comparisons. A negative preferred spacer advances by that signed
  // amount even when it also carries comparisons to its neighbour's height.
  let margins = column_margins(constraints);
  let mut fonts = constraints.to_vec();
  append_local_font_constraints(node, &mut fonts);
  let mut evaluate = |font: f32| {
    let mut properties = sizes.clone();
    for (&name, &factor) in &factors {
      properties
        .entry(name.to_owned())
        .or_default()
        .insert(Height, millimeters_to_points(font.round() * factor));
    }
    for &(name, factor) in &advances {
      properties
        .entry(name.to_owned())
        .or_default()
        .insert(Height, millimeters_to_points(font.round() * factor));
    }
    for (name, values) in font_height::solve_fonts(&fonts, source, font) {
      properties.entry(name).or_default().extend(values);
    }
    solve_layout_constraints(&margins, &mut properties);
    let heights: Vec<_> = node
      .children
      .iter()
      .map(|child| {
        let values = &properties[&child.internal_name];
        let height = values[&Height];
        grow_text_height(child, values, constraints, &node.rules, label_fit).unwrap_or(height)
      })
      .collect();
    (properties, heights)
  };
  let (mut properties, mut heights) = evaluate(font);
  if occupied_height(heights.iter().copied()) > node.height + 1.0 / 12_700.0 && font > minimum {
    // The signed nominal column gives an upper limit. Find the largest
    // whole-point size that also fits panels grown to their text.
    let (mut low, mut high) = (minimum.ceil() as u32, font.floor() as u32);
    while low < high {
      let mid = low + (high - low).div_ceil(2);
      let (_, candidate) = evaluate(mid as f32);
      if occupied_height(candidate) <= node.height + 1.0 / 12_700.0 {
        low = mid;
      } else {
        high = mid - 1;
      }
    }
    (properties, heights) = evaluate(low as f32);
  }
  *sizes = properties;
  apply_font_layout_to_children(node, sizes);
  for (child, height) in node.children.iter_mut().zip(heights) {
    child.outer_linear_size[1] = Some(height);
  }
  Some(())
}

fn is_invisible_space(node: &DiagramShapeNode) -> bool {
  !node.draws_geometry()
    && node.children.is_empty()
    && node
      .algorithms
      .iter()
      .any(|alg| alg.kind == dgm::AlgorithmValues::Space)
}

fn occupied_height(advances: impl IntoIterator<Item = f32>) -> f32 {
  let mut cursor = 0.0_f32;
  let (mut start, mut end) = (f32::INFINITY, f32::NEG_INFINITY);
  for advance in advances {
    if advance > 0.0 {
      start = start.min(cursor);
      end = end.max(cursor + advance);
    }
    cursor += advance;
  }
  end - start
}

fn column_margins(constraints: &[DiagramConstraint]) -> Vec<DiagramConstraint> {
  use dgm::BoolOperatorValues as Op;
  let is_preference =
    |c: &DiagramConstraint| matches!(c.operator.unwrap_or_default(), Op::None | Op::Equal);
  constraints
    .iter()
    .filter(|c| {
      !c.for_name.is_empty()
        && matches!(
          c.target,
          C::LeftMargin | C::TopMargin | C::RightMargin | C::BottomMargin
        )
        && (is_preference(c)
          || !constraints.iter().any(|prior| {
            c.target == prior.target
              && c.for_name == prior.for_name
              && prior.reference == C::PrimaryFontSize
              && is_preference(prior)
          }))
    })
    .cloned()
    .map(|mut c| {
      // Geometric references read the layout length in millimetres. The
      // resulting margin, like font and margin references, is in points.
      if matches!(c.reference, Width | Height) {
        c.factor *= 25.4 / 72.0;
      }
      c
    })
    .collect()
}

fn append_local_font_constraints(node: &DiagramShapeNode, fonts: &mut Vec<DiagramConstraint>) {
  for child in &node.children {
    for constraint in child.direct_constraints.iter().filter(|c| {
      matches!(c.target, C::PrimaryFontSize | C::SecondaryFontSize)
        && direct_constraint_applies_to_node(c, child)
    }) {
      if fonts
        .iter()
        .any(|c| c.for_name == child.internal_name && c.target == constraint.target)
      {
        continue;
      }
      let mut constraint = constraint.clone();
      constraint.for_name.clone_from(&child.internal_name);
      if constraint.ref_for_name.is_empty() && constraint.reference != C::None {
        constraint.ref_for_name.clone_from(&child.internal_name);
      }
      fonts.push(constraint);
    }
    append_local_font_constraints(child, fonts);
  }
}

fn grow_text_height(
  child: &DiagramShapeNode,
  properties: &HashMap<C, f32>,
  constraints: &[DiagramConstraint],
  rules: &[super::DiagramRule],
  label_fit: &mut DiagramLabelFit<'_>,
) -> Option<f32> {
  if child.text_body.is_empty()
    || !child
      .rules
      .iter()
      .any(|r| r.target == Height && r.value.is_infinite())
  {
    return None;
  }
  let mut probe = child.clone();
  apply_text_insets(&mut probe, properties);
  font_height::measure_height(
    &probe,
    *properties.get(&Width)?,
    *properties.get(&Height)?,
    font_height::solved_fonts(properties)?,
    constraints,
    rules,
    label_fit,
  )
}

fn content_height_factor(
  row: &DiagramShapeNode,
  constraints: &[DiagramConstraint],
  factors: &HashMap<&str, f32>,
) -> Option<f32> {
  if !constraints.iter().any(|c| {
    c.for_name == row.internal_name
      && c.target == Height
      && c.reference == C::None
      && c.has_value
      && c.value == f32::INFINITY
  }) || !row.algorithms.iter().any(|alg| {
    alg.kind == dgm::AlgorithmValues::Linear
      && matches!(
        alg.linear_direction,
        LinearDirection::Left | LinearDirection::Right
      )
  }) {
    return None;
  }
  let mut height = 0.0_f32;
  for child in &row.children {
    if let Some(&factor) = factors.get(child.internal_name.as_str()) {
      height = height.max(factor);
    } else if !is_invisible_space(child) {
      return None;
    }
  }
  (height > 0.0).then_some(height)
}

fn apply_font_layout_to_children(node: &mut DiagramShapeNode, sizes: &Properties) {
  for child in &mut node.children {
    if let Some(properties) = sizes.get(&child.internal_name) {
      child.outer_linear_size[1] = properties.get(&Height).copied();
      if !child.text_body.is_empty() {
        if !child.text_body.custom_text && !child.text_body.has_direct_font_size() {
          child.resolved_layout_fonts = font_height::solved_fonts(properties);
        }
        apply_text_insets(child, properties);
      }
    }
    apply_font_layout_to_children(child, sizes);
  }
}

fn apply_text_insets(child: &mut DiagramShapeNode, properties: &HashMap<C, f32>) {
  for target in [C::LeftMargin, C::TopMargin, C::RightMargin, C::BottomMargin] {
    if let Some(&value) = properties.get(&target)
      && !child
        .direct_constraints
        .iter()
        .any(|c| c.target == target && direct_constraint_applies_to_node(c, child))
    {
      child.text_body.set_missing_layout_inset(target, value);
    }
  }
}

/// A moveWith annotation follows its owner's center; changing the owner's
/// scale resizes the annotation but preserves the pre-scale center offset.
pub(super) fn position_move_with_labels(node: &mut DiagramShapeNode) {
  for index in 0..node.children.len() {
    let child = &node.children[index];
    let Some(name) = child.move_with.as_deref() else {
      continue;
    };
    let Some(owner) = node
      .children
      .iter()
      .find(|owner| owner.internal_name == name && owner.linear_geometry_scale != (1.0, 1.0))
    else {
      continue;
    };
    let (sx, sy) = owner.linear_geometry_scale;
    let center_delta =
      |start: f32, extent: f32, owner_start: f32, owner_extent: f32, scale: f32| {
        if scale <= 0.0 {
          return 0.0;
        }
        (start - owner_start + (extent - owner_extent) * 0.5) * (scale.recip() - 1.0)
      };
    let dx = center_delta(child.x, child.width, owner.x, owner.width, sx);
    let dy = center_delta(child.y, child.height, owner.y, owner.height, sy);
    node.children[index].x += dx;
    node.children[index].y += dy;
  }
}
