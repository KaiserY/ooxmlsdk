//! Linear groups whose child sizes depend on another child's descendants.
//!
//! ECMA-376 §21.4.2.8 resolves for/refFor in the declaring layout node.
//! A nested row or column consumes those dimensions in its own direction.

use super::{
  AxisAlignment, ConnectorPointSet, DiagramConnectorRoute, DiagramConstraint, DiagramLabelFit,
  DiagramLabelMeasure, DiagramNamedBounds, DiagramRule, DiagramShape, DiagramShapeNode,
  LayoutAlgorithm, LinearBounds, LinearCompositeMeasure, LinearDirection, SecondaryFontSize,
  align_children_in_parent, apply_constraint_to_layout, axis_alignment_offset,
  block_connector_geometry, child_cross_axis_offset, circular_connector, connector_properties,
  content_sized_composite, dgm, diagram_bounds_attachment, diagram_bounds_center,
  diagram_element_type_matches, direct_constraint_applies_to_node, expand_constraints_for_children,
  font_height, has_generated_connector_geometry, is_layout_space, layout_fit_scale,
  millimeters_to_points, padded_connector_segment, solve_layout_constraints,
};
use dgm::ConstraintValues::{self as C, Height, Width};
use std::collections::{HashMap, HashSet};

type Properties = HashMap<String, HashMap<dgm::ConstraintValues, f32>>;

pub(super) fn has_equal_literal_extent(
  child: &DiagramShapeNode,
  constraints: &[DiagramConstraint],
  axis: C,
) -> bool {
  use dgm::{BoolOperatorValues as Op, ConstraintRelationshipValues as Scope};
  if !child.draws_geometry() || child.is_connector || !child.children.is_empty() {
    return false;
  }
  let mut sizes = child
    .direct_constraints
    .iter()
    .filter(|c| matches!(c.target, Width | Height) && direct_constraint_applies_to_node(c, child));
  sizes.next().is_some_and(|size| {
    size.target == axis
      && size.reference == C::None
      && size.has_value
      && size.value.is_finite()
      && size.value > 0.0
      && matches!(size.operator.unwrap_or_default(), Op::None | Op::Equal)
  }) && sizes.next().is_none()
    && constraints.iter().any(|equality| {
      equality.for_name == child.internal_name
        && equality.target == axis
        && equality.relationship == Some(Scope::Child)
        && equality.operator == Some(Op::Equal)
        && equality.reference == C::None
        && !equality.has_value
    })
}

pub(super) fn has_proportional_connector_slot(
  child: &DiagramShapeNode,
  constraints: &[DiagramConstraint],
) -> bool {
  use dgm::{BoolOperatorValues as Op, ConstraintRelationshipValues as Scope};
  child.is_connector
    && child.draws_geometry()
    && child.data_node_type == Some(dgm::ElementValues::SiblingTransition)
    && has_generated_connector_geometry(child)
    && child.algorithms.iter().any(|algorithm| {
      algorithm.kind == dgm::AlgorithmValues::Connector
        && algorithm.connector_route == DiagramConnectorRoute::Straight
        && algorithm.connector_begin_points == ConnectorPointSet::Auto
        && algorithm.connector_end_points == ConnectorPointSet::Auto
        && algorithm.connector_source_node.is_none()
        && algorithm.connector_destination_node.is_none()
        && algorithm.connector_dimension != Some(dgm::ConnectorDimensionValues::Custom)
    })
    && constraints.iter().any(|c| {
      c.target == Width
        && c.reference == Width
        && c.relationship == Some(Scope::Child)
        && c.reference_relationship == Some(Scope::Child)
        && c.for_name == child.internal_name
        && !c.ref_for_name.is_empty()
        && c.ref_for_name != c.for_name
        && c.operator == Some(Op::Equal)
        && c.factor.is_finite()
        && c.factor >= 0.0
    })
}

pub(super) struct EqualTextWidths<'a> {
  pub(super) name: &'a str,
  pub(super) preferred: f32,
  initial: f32,
  height: f32,
  fonts: (f32, SecondaryFontSize),
}

impl EqualTextWidths<'_> {
  pub(super) fn restore_width(
    &self,
    node: &DiagramShapeNode,
    scale: f32,
    constraints: &[DiagramConstraint],
    label_fit: &mut DiagramLabelFit<'_>,
  ) -> Option<f32> {
    let fitted = self.preferred * scale;
    if scale >= 1.0 || fitted <= self.initial {
      return None;
    }
    let labels = || {
      node
        .children
        .iter()
        .filter(|child| child.internal_name == self.name && !child.text_body.is_empty())
    };
    let mut fonts = self.fonts;
    for child in labels() {
      fonts.0 *= font_height::measure_fit_scale(
        child,
        (fitted, self.height),
        fonts,
        constraints,
        &child.rules,
        label_fit,
      )?;
    }
    // Keep the shortened spacing from the row fit. The equal cards can
    // return to the authored width if it accommodates the shared font.
    for child in labels() {
      let label = font_height::label_for_fit(
        child,
        (self.initial, self.height),
        fonts,
        constraints,
        &child.rules,
      )?;
      if !fits_label_width(label_fit, &label)?
        || label_fit(&label, child.fit_scale_request())? < 1.0
      {
        return None;
      }
    }
    Some(self.initial)
  }
}

fn fits_label_width(label_fit: &mut DiagramLabelFit<'_>, label: &DiagramShape) -> Option<bool> {
  label_fit(label, DiagramLabelMeasure::WidthFitScale { wrap: true }).map(|scale| scale >= 1.0)
}

pub(super) fn preferred_equal_text_width<'a>(
  node: &DiagramShapeNode,
  constraints: &'a [DiagramConstraint],
  properties: &Properties,
  label_fit: &mut DiagramLabelFit<'_>,
) -> Option<EqualTextWidths<'a>> {
  use dgm::{BoolOperatorValues as Op, ConstraintRelationshipValues as Scope};
  let equality = constraints.iter().find(|c| {
    c.target == Width
      && c.relationship == Some(Scope::Child)
      && c.operator == Some(Op::Equal)
      && c.reference == C::None
      && !c.has_value
  })?;
  let name = equality.for_name.as_str();
  if !constraints.iter().any(|c| {
    c.for_name == name
      && c.target == C::PrimaryFontSize
      && c.relationship == Some(Scope::Child)
      && c.operator == Some(Op::Equal)
  }) {
    return None;
  }
  let dimensions = properties.get(name)?;
  let initial = *dimensions.get(&Width)?;
  let height = *dimensions.get(&Height)?;
  let mut fonts = font_height::solved_fonts(dimensions)?;
  if !(0.0 < initial && initial < node.width && height > 0.0 && fonts.0 > 0.0)
    || !fonts.0.is_finite()
  {
    return None;
  }
  let mut width = initial;
  for child in node
    .children
    .iter()
    .filter(|child| child.internal_name == name)
  {
    let applies = |rule: &&DiagramRule| {
      (rule.for_name.is_empty() || rule.for_name == name)
        && rule
          .point_type
          .is_none_or(|point_type| diagram_element_type_matches(child.data_node_type, point_type))
    };
    let mut rules = child.rules.iter().filter(applies);
    if child.outer_linear_size[0].is_some()
      || child.custom_scale != (1.0, 1.0)
      || child.text_body.custom_text
      || child.text_body.has_direct_font_size()
      || child.text_body.uses_secondary_font_size()
      || !child.children.is_empty()
      || !rules
        .next()
        .is_some_and(|rule| rule.target == Width && rule.self_growth_factor == Some(1.0))
      || !rules
        .next()
        .is_some_and(|rule| rule.target == C::PrimaryFontSize && rule.value > 0.0)
    {
      return None;
    }
    if child.text_body.is_empty() {
      continue;
    }
    let make_label =
      |width| font_height::label_for_fit(child, (width, height), fonts, constraints, &child.rules);
    let request = child.fit_scale_request();
    if label_fit(&make_label(width)?, request)? >= 1.0 {
      continue;
    }

    // Widening can remove wrapped lines and resolve vertical overflow too.
    // If the full canvas still overflows, fit the width before the font rule.
    let can_fit_height = label_fit(&make_label(node.width)?, request)? >= 1.0;
    let (mut low, mut high) = (width, node.width);
    for _ in 0..5 {
      let mid = (low + high) * 0.5;
      let probe = make_label(mid)?;
      let fits = if can_fit_height {
        label_fit(&probe, request)? >= 1.0
      } else {
        fits_label_width(label_fit, &probe)?
      };
      if fits {
        high = mid;
      } else {
        low = mid;
      }
    }
    width = high;
    fonts.0 *= label_fit(&make_label(width)?, request)?;
  }
  (width > initial).then_some(EqualTextWidths {
    name,
    preferred: width,
    initial,
    height,
    fonts,
  })
}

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

pub(super) fn neighbor_position_size(
  node: &DiagramShapeNode,
  index: usize,
  algorithm: &LayoutAlgorithm,
) -> (f32, f32) {
  let next = node.children.get(index + 1);
  if let Some(space) = next.filter(|next| is_layout_space(next)) {
    return space.visual_size();
  }
  let child = &node.children[index];
  let horizontal = is_horizontal(algorithm);
  let fraction = if horizontal {
    child.neighbor_offset_fraction.0
  } else {
    child.neighbor_offset_fraction.1
  };
  let reverse = matches!(
    algorithm.linear_direction,
    LinearDirection::Right | LinearDirection::Bottom
  );
  let neighbor = if (fraction > 0.0) != reverse {
    next
  } else {
    index.checked_sub(1).map(|index| &node.children[index])
  };
  let (width, height) = child.position_reference_size;
  // Only the motion along the row or column reaches another geometry slot.
  match neighbor.map(|neighbor| neighbor.position_reference_size) {
    Some((neighbor_width, _)) if horizontal => (neighbor_width, height),
    Some((_, neighbor_height)) => (width, neighbor_height),
    None => (width, height),
  }
}

pub(super) fn align_nested_rows(
  children: &mut [DiagramShapeNode],
  canvas_width: f32,
  algorithm: &LayoutAlgorithm,
) {
  if is_horizontal(algorithm) {
    return;
  }
  let mut rows = children.iter().filter(|row| !row.is_empty_group());
  let Some(first) = rows.next() else { return };
  let row_name = &first.internal_name;
  let bounded = |row: &DiagramShapeNode| {
    matches!(
      content_sized_composite(row, false),
      Some(LinearCompositeMeasure::BoundedAspect(_))
    )
  };
  let is_row = |row: &DiagramShapeNode| {
    row.internal_name == *row_name
      && !row.has_geometry
      && (matches!(row.algorithms.as_slice(), [layout] if layout.kind == dgm::AlgorithmValues::Linear && is_horizontal(layout))
        || bounded(row))
      && row.children.iter().all(|child| child.children.is_empty())
  };
  let Some(row_alignment) = algorithm.node_horizontal_alignment.or_else(|| {
    bounded(first).then_some(
      algorithm
        .horizontal_alignment
        .unwrap_or(AxisAlignment::Center),
    )
  }) else {
    return;
  };
  if !is_row(first) || !rows.all(is_row) {
    return;
  }
  // Optional cells and capped composites can leave unused slot space.
  // Align the band of realized spans, then place each row within that band.
  let spans: Vec<_> = children
    .iter_mut()
    .filter_map(|row| {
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
      (left < right).then_some((row, left, right - left))
    })
    .collect();
  let band = spans.iter().map(|(_, _, width)| *width).fold(0.0, f32::max);
  let origin = axis_alignment_offset(
    canvas_width,
    band,
    algorithm
      .horizontal_alignment
      .unwrap_or(AxisAlignment::Center),
  );
  for (row, left, width) in spans {
    row.x = origin + axis_alignment_offset(band, width, row_alignment) - left;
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
  if matches!(
    node.connector_route,
    DiagramConnectorRoute::Curve | DiagramConnectorRoute::LongCurve
  ) {
    let Some(dimensions) = circular_connector::Dimensions::from_lengths(resolved) else {
      return false;
    };
    node.connector_beginning_padding = begin;
    node.connector_end_padding = finish;
    node.connector_start_override =
      Some((start.0 - origin.0 - node.x, start.1 - origin.1 - node.y));
    node.connector_end_override = Some((end.0 - origin.0 - node.x, end.1 - origin.1 - node.y));
    dimensions.place(node);
    return node.preset_geometry.is_some();
  }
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

pub(super) fn customized_cross_scale(
  node: &DiagramShapeNode,
  canvas: [f32; 2],
  horizontal: bool,
) -> Option<f32> {
  let algorithm = node
    .algorithms
    .iter()
    .rev()
    .find(|a| a.kind == dgm::AlgorithmValues::Linear)?;
  let axis = usize::from(!horizontal);
  if is_horizontal(algorithm) == horizontal || canvas[axis] <= 0.0 {
    return None;
  }
  let mut leaves = node.children.iter().filter(|child| child.draws_geometry());
  if !leaves
    .clone()
    .any(|child| child.custom_scale_along(horizontal) != 1.0)
    || node
      .children
      .iter()
      .any(|child| !child.children.is_empty() || child.is_connector)
  {
    return None;
  }
  // A perpendicular row reserves the cross extent of its customized leaves.
  // The nested size constraints supply their unscaled visual slot dimensions.
  let constraints = expand_constraints_for_children(node, &node.constraints);
  let sizes = solve_sizes(node, &constraints, canvas);
  let extent = leaves.try_fold(0.0_f32, |extent, child| {
    let size = extents(child, &sizes)[axis];
    (size > 0.0).then_some(extent.max(size * child.custom_scale_along(horizontal)))
  })?;
  Some(extent * node.custom_scale_along(horizontal) / canvas[axis])
}

// A full-size geometry child with dependent annotations owns the occupied
// rectangle of its composite. The parent linear fit uses its custom size
// even when the geometry shrinks.
pub(super) fn composite_geometry(node: &DiagramShapeNode) -> Option<usize> {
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

pub(super) fn is_negative_space_preference(constraint: &DiagramConstraint, name: &str) -> bool {
  constraint.for_name == name
    && matches!(constraint.target, Width | Height)
    && constraint.reference == C::None
    && constraint.value < 0.0
    && matches!(
      constraint.operator.unwrap_or_default(),
      dgm::BoolOperatorValues::None | dgm::BoolOperatorValues::Equal
    )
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
      && node.children.iter().any(|child| {
        child.internal_name == c.for_name
          // A literal overlap gives this slot its own advance. A comparison
          // alone cannot switch the column to fitting descendant lengths.
          && !(is_layout_space(child)
            && matches!(
              c.operator.unwrap_or_default(),
              dgm::BoolOperatorValues::GreaterThanOrEqualTo
                | dgm::BoolOperatorValues::LessThanOrEqualTo
            )
            && node.constraints.iter().any(|preference| {
              preference.target == c.target && is_negative_space_preference(preference, &c.for_name)
            }))
      })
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
    if child.outer_linear_size[cross].is_none()
      && sizes
        .get(&child.internal_name)
        .is_none_or(|properties| !properties.contains_key(&[Width, Height][cross]))
      && child.algorithms.iter().any(|algorithm| {
        algorithm.kind == dgm::AlgorithmValues::Linear && is_horizontal(algorithm) != horizontal
      })
      && let Some(advances) = child
        .children
        .iter()
        .map(|leaf| {
          leaf.outer_linear_size[cross].map(|size| size * leaf.custom_scale_along(!horizontal))
        })
        .collect::<Option<Vec<_>>>()
    {
      // An enclosing row can assign the lengths of every cell in a nested
      // column without stating the column's height.
      size[cross] = occupied_extent(advances);
    }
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
  let source = constraints.iter().filter(preferred_height).find_map(|c| {
    let name = c.ref_for_name.as_str();
    if name.is_empty() {
      return None;
    }
    let bounds = font_height::primary_font_bounds(node, constraints, name)?;
    Some((name, bounds))
  })?;
  let (source, (minimum, preferred)) = source;
  let factors: HashMap<_, _> = constraints
    .iter()
    .filter(preferred_height)
    .filter(|c| c.ref_for_name == source)
    .map(|c| (c.for_name.as_str(), c.factor))
    .collect();
  let mut advances = Vec::with_capacity(node.children.len());
  let mut rows = Vec::with_capacity(node.children.len());
  let mut unwrapped_labels = Vec::new();
  for child in &node.children {
    let name = child.internal_name.as_str();
    if let Some(&factor) = factors.get(name) {
      if factor < 0.0 && !is_invisible_space(child) {
        return None;
      }
      advances.push(factor);
      rows.push(None);
    } else {
      advances.push(content_height_factor(child, &factors)?);
      let unbounded = constraints.iter().any(|c| {
        c.for_name == name
          && c.target == Height
          && c.reference == C::None
          && c.value == f32::INFINITY
      });
      rows.push(if unbounded {
        unwrapped_labels.extend(
          child
            .children
            .iter()
            .filter(|part| part.internal_name == source && !part.text_body.is_empty()),
        );
        None
      } else {
        Some(FontLinkedRow::new(child, extents(child, sizes))?)
      });
    }
  }
  let occupied = occupied_extent(advances.iter().copied());
  if occupied <= 0.0 || !occupied.is_finite() {
    return None;
  }
  let font_budget = (node.height + 1.0 / 12_700.0) / millimeters_to_points(occupied);
  let maximum = if rows.iter().any(Option::is_some) {
    preferred
  } else {
    preferred.round()
  };
  let font = font_budget.floor().clamp(minimum, maximum.max(minimum));
  // The explicitly font-linked preferences resolve before same-axis
  // comparisons. A negative preferred spacer advances by that signed
  // amount even when it also carries comparisons to its neighbour's height.
  let margins = column_margins(constraints);
  let equal_heights: HashSet<_> = constraints
    .iter()
    .filter(|c| {
      c.target == Height
        && c.reference == C::None
        && c.ref_for_name.is_empty()
        && !c.has_value
        && c.operator == Some(Op::Equal)
    })
    .map(|c| c.for_name.as_str())
    .collect();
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
    for (name, values) in font_height::solve_fonts(&fonts, source, font) {
      properties.entry(name).or_default().extend(values);
    }
    solve_layout_constraints(&margins, &mut properties);
    let mut row_heights = Vec::with_capacity(rows.len());
    // A row with an unbounded height keeps the font-linked shape size.
    // Fit its shared primary font against authored lines before wrapping.
    let mut widths_fit = unwrapped_labels.iter().all(|label| {
      // PowerPoint tests the preferred size even for authored labels. If
      // that fails, lowering the layout font cannot shrink fixed-size runs.
      if font < maximum && (label.text_body.custom_text || label.text_body.has_direct_font_size()) {
        return true;
      }
      measure_unwrapped_label(label, &properties, constraints, &node.rules, label_fit)
        .is_none_or(|scale| scale >= 1.0)
    });
    let mut heights: Vec<_> = node
      .children
      .iter()
      .zip(&advances)
      .zip(&rows)
      .map(|((child, &factor), row)| {
        if let Some(row) = row {
          let (parts, fits) =
            row.measure(child, &mut properties, constraints, &node.rules, label_fit);
          let height = parts.iter().flatten().copied().fold(0.0_f32, f32::max);
          row_heights.push(parts);
          widths_fit &= fits;
          return height;
        }
        row_heights.push(Vec::new());
        let height = millimeters_to_points(font.round() * factor);
        properties
          .get(&child.internal_name)
          .and_then(|values| {
            grow_text_height(child, values, height, constraints, &node.rules, label_fit)
          })
          .unwrap_or(height)
      })
      .collect();
    // Repeated slots with an unqualified height equality take the tallest
    // measured instance before the column tests its available height.
    let mut tallest = HashMap::<_, f32>::new();
    for (child, &height) in node.children.iter().zip(&heights) {
      let name = child.internal_name.as_str();
      if equal_heights.contains(name) {
        tallest
          .entry(name)
          .and_modify(|maximum| *maximum = maximum.max(height))
          .or_insert(height);
      }
    }
    for (child, height) in node.children.iter().zip(&mut heights) {
      if let Some(&maximum) = tallest.get(child.internal_name.as_str()) {
        *height = maximum;
      }
    }
    FontColumnFit {
      properties,
      heights,
      row_heights,
      widths_fit,
    }
  };
  let mut measured = evaluate(font);
  if !measured.fits(node.height) && font > minimum {
    // The signed nominal column gives an upper limit. Find the largest
    // whole-point size that also fits panels grown to their text.
    let (mut low, mut high) = (minimum.ceil() as u32, font.floor() as u32);
    while low < high {
      let mid = low + (high - low).div_ceil(2);
      if evaluate(mid as f32).fits(node.height) {
        low = mid;
      } else {
        high = mid - 1;
      }
    }
    measured = evaluate(low as f32);
  }
  *sizes = measured.properties;
  apply_font_layout_to_children(node, sizes);
  for ((child, height), parts) in node
    .children
    .iter_mut()
    .zip(measured.heights)
    .zip(measured.row_heights)
  {
    child.outer_linear_size[1] = Some(height);
    for (part, height) in child.children.iter_mut().zip(parts) {
      part.outer_linear_size[1] = height;
    }
  }
  Some(())
}

fn measure_unwrapped_label(
  label: &DiagramShapeNode,
  properties: &Properties,
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
  label_fit: &mut DiagramLabelFit<'_>,
) -> Option<f32> {
  let values = properties.get(&label.internal_name)?;
  let width = *values.get(&Width)?;
  let height = *values.get(&Height)?;
  let mut label = label.clone();
  apply_text_insets(&mut label, values);
  let fonts = font_height::solved_fonts(values)?;
  let probe = font_height::label_for_fit(&label, (width, height), fonts, constraints, rules)?;
  label_fit(&probe, DiagramLabelMeasure::WidthFitScale { wrap: false })
}

struct FontColumnFit {
  properties: Properties,
  heights: Vec<f32>,
  row_heights: Vec<Vec<Option<f32>>>,
  widths_fit: bool,
}

impl FontColumnFit {
  fn fits(&self, height: f32) -> bool {
    self.widths_fit && occupied_extent(self.heights.iter().copied()) <= height + 1.0 / 12_700.0
  }
}

struct FontLinkedRow {
  widths: Vec<f32>,
  height_bounds: Vec<DiagramConstraint>,
}

impl FontLinkedRow {
  fn new(row: &DiagramShapeNode, canvas: [f32; 2]) -> Option<Self> {
    use dgm::{BoolOperatorValues as Op, ConstraintRelationshipValues as Scope};

    if canvas[0] <= 0.0
      || row.draws_geometry()
      || row.custom_scale != (1.0, 1.0)
      || row.children.iter().any(|leaf| {
        leaf.is_connector || !leaf.children.is_empty() || leaf.custom_scale != (1.0, 1.0)
      })
    {
      return None;
    }
    let constraints = expand_constraints_for_children(row, &row.constraints);
    let height_bounds = constraints
      .iter()
      .filter(|c| c.target == Height)
      .map(|c| {
        (c.reference == Height
          && c.relationship == Some(Scope::Child)
          && c.reference_relationship == Some(Scope::Child)
          && matches!(
            c.operator,
            Some(Op::GreaterThanOrEqualTo | Op::LessThanOrEqualTo)
          ))
        .then(|| c.clone())
      })
      .collect::<Option<Vec<_>>>()?;
    let sizes = solve_sizes(row, &constraints, canvas);
    let mut widths = row
      .children
      .iter()
      .map(|child| {
        let width = extents(child, &sizes)[0];
        (width > 0.0 || is_invisible_space(child)).then_some(width)
      })
      .collect::<Option<Vec<_>>>()?;
    let scale = layout_fit_scale(
      canvas[0],
      widths.iter().map(|&width| f64::from(width)).sum(),
    );
    for width in &mut widths {
      *width *= scale;
    }
    Some(Self {
      widths,
      height_bounds,
    })
  }

  fn measure(
    &self,
    row: &DiagramShapeNode,
    properties: &mut Properties,
    constraints: &[DiagramConstraint],
    rules: &[DiagramRule],
    label_fit: &mut DiagramLabelFit<'_>,
  ) -> (Vec<Option<f32>>, bool) {
    let mut measured = Properties::new();
    let mut widths_fit = true;
    for (child, &width) in row.children.iter().zip(&self.widths) {
      let Some(values) = properties.get_mut(&child.internal_name) else {
        continue;
      };
      let Some(&nominal) = values.get(&Height) else {
        continue;
      };
      if !child.text_body.is_empty() {
        // A row label with its own font group starts at 36 pt. Named
        // references read the source and round their derived primary size.
        let primary = *values.entry(C::PrimaryFontSize).or_insert(36.0);
        let resolved = if constraints.iter().any(|c| {
          c.for_name == child.internal_name
            && c.target == C::PrimaryFontSize
            && c.reference == C::PrimaryFontSize
            && !c.ref_for_name.is_empty()
            && c.ref_for_name != c.for_name
        }) {
          values.insert(C::PrimaryFontSize, primary.round());
          primary.round()
        } else {
          primary
        };
        if let Some(relative) = child.direct_constraints.iter().rev().find(|c| {
          c.target == C::SecondaryFontSize
            && c.reference == C::PrimaryFontSize
            && (c.ref_for_name.is_empty() || c.ref_for_name == child.internal_name)
            && direct_constraint_applies_to_node(c, child)
        }) {
          let secondary = values
            .entry(C::SecondaryFontSize)
            .or_insert(primary * relative.factor);
          if (*secondary - primary * relative.factor).abs() <= f32::EPSILON {
            *secondary = resolved * relative.factor;
          }
        }
      }
      let mut probe = values.clone();
      probe.insert(Width, width);
      let height =
        grow_text_height(child, &probe, nominal, constraints, rules, label_fit).unwrap_or(nominal);
      if !child.text_body.is_empty()
        && let Some(fonts) = font_height::solved_fonts(&probe)
        && let Some(scale) = font_height::measure_fit_scale(
          child,
          (width, 16_384.0),
          fonts,
          constraints,
          rules,
          label_fit,
        )
      {
        // Measure the longest unbreakable span independently of height.
        widths_fit &= scale >= 1.0;
      }
      measured.insert(
        child.internal_name.clone(),
        HashMap::from([(Height, height)]),
      );
    }
    // A sibling comparison reads the final grown height of the text box.
    solve_layout_constraints(&self.height_bounds, &mut measured);
    let heights = row
      .children
      .iter()
      .map(|child| measured.get(&child.internal_name)?.get(&Height).copied())
      .collect();
    (heights, widths_fit)
  }
}

pub(super) fn is_invisible_space(node: &DiagramShapeNode) -> bool {
  !node.draws_geometry()
    && node.children.is_empty()
    && node
      .algorithms
      .iter()
      .any(|alg| alg.kind == dgm::AlgorithmValues::Space)
}

fn occupied_extent(advances: impl IntoIterator<Item = f32>) -> f32 {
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
  height: f32,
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
    (*properties.get(&Width)?, height),
    font_height::solved_fonts(properties)?,
    constraints,
    rules,
    true,
    label_fit,
  )
}

fn content_height_factor(row: &DiagramShapeNode, factors: &HashMap<&str, f32>) -> Option<f32> {
  if !row
    .algorithms
    .iter()
    .any(|alg| alg.kind == dgm::AlgorithmValues::Linear && is_horizontal(alg))
  {
    return None;
  }
  let mut height = 0.0_f32;
  for child in &row.children {
    if let Some(&factor) = factors.get(child.internal_name.as_str()) {
      // The column fits the visible cross extent of each row. Repeated rows
      // share the design font but can have different customized heights.
      height = height.max(factor * child.custom_scale_along(false));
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
