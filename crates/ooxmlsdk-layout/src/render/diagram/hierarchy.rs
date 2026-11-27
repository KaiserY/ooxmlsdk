//! Measure panels along the sibling and generation axes before fitting the
//! hierarchy to its canvas. Descendant size equalities span entire levels.

use super::*;

mod linked_rows;
pub(super) use linked_rows::layout_composite_rows;

type Properties = HashMap<String, HashMap<dgm::ConstraintValues, f32>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParentSide {
  Top,
  Left,
  Right,
}

impl ParentSide {
  fn of(root: &DiagramShapeNode) -> Option<Self> {
    let alg = algorithm(root)?;
    if alg.kind != dgm::AlgorithmValues::HierarchyRoot {
      return None;
    }
    Some(match alg.hierarchy_alignment {
      Some(dgm::HierarchyAlignmentValues::LeftCenterChild) => Self::Left,
      Some(dgm::HierarchyAlignmentValues::RightCenterChildren) => Self::Right,
      Some(
        dgm::HierarchyAlignmentValues::TopLeft
        | dgm::HierarchyAlignmentValues::TopRight
        | dgm::HierarchyAlignmentValues::TopCenterChildren
        | dgm::HierarchyAlignmentValues::TopCenterDescendants,
      )
      | None => Self::Top,
      _ => return None,
    })
  }

  fn dimensions(self, breadth: f32, depth: f32) -> (f32, f32) {
    match self {
      Self::Top => (breadth, depth),
      Self::Left | Self::Right => (depth, breadth),
    }
  }

  fn point(self, breadth: f32, depth: f32, parent_depth: f32) -> (f32, f32) {
    self.dimensions(
      breadth,
      if self == Self::Right {
        parent_depth - depth
      } else {
        depth
      },
    )
  }

  fn attachments(self) -> (ConnectorPointSet, ConnectorPointSet) {
    use ConnectorPointSet::*;
    match self {
      Self::Top => (BottomCenter, TopCenter),
      Self::Left => (MiddleRight, MiddleLeft),
      Self::Right => (MiddleLeft, MiddleRight),
    }
  }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Connector {
  Bus { y: f32, gap: f32 },
  SideAttachment,
}

// During measurement x and width follow the sibling axis, y and height the generation axis.
struct Slot {
  index: usize,
  x: f32,
  y: f32,
  width: f32,
  height: f32,
  panel_center: f32,
  connector: Option<Connector>,
  parent_attachment: Option<(f32, f32)>,
  children: Vec<Slot>,
}

impl Slot {
  fn new(index: usize, width: f32, height: f32) -> Self {
    Self {
      index,
      x: 0.0,
      y: 0.0,
      width,
      height,
      panel_center: width * 0.5,
      connector: None,
      parent_attachment: None,
      children: Vec::new(),
    }
  }

  fn apply(
    &self,
    node: &mut DiagramShapeNode,
    scale: f32,
    side: ParentSide,
    parent_depth: f32,
    fitted_local_sizes: bool,
  ) {
    let (x, y) = side.point(self.x, self.y, parent_depth - self.height);
    let (width, height) = side.dimensions(self.width, self.height);
    node.x = x * scale;
    node.y = y * scale;
    node.width = width * scale;
    node.height = height * scale;
    if side == ParentSide::Top {
      node.hierarchy_connector = self.connector.map(|connector| match connector {
        Connector::Bus { y, gap } => Connector::Bus {
          y: y * scale,
          gap: gap * scale,
        },
        Connector::SideAttachment => Connector::SideAttachment,
      });
    }
    node.size_constraints_applied |= fitted_local_sizes;
    node.hierarchy_children_placed = !self.children.is_empty();
    for child in &self.children {
      let node = &mut node.children[child.index];
      child.apply(node, scale, side, self.height, fitted_local_sizes);
      // A parent transition without named terminals joins the two panels
      // across this generation gap. Its placement also locates the bend bus.
      if let Some(Connector::Bus { y: bus, gap }) = child.connector
        && let Some((parent_x, parent_y)) = self.parent_attachment
        && gap >= 0.0
        && let Some(algorithm) = algorithm(node)
        && (
          algorithm.connector_begin_points,
          algorithm.connector_end_points,
        ) == side.attachments()
      {
        let implicit_start = algorithm.connector_source_node.is_none();
        let implicit_end = algorithm.connector_destination_node.is_none();
        if implicit_start {
          let (x, y) = side.point(parent_x - child.x, parent_y - child.y, child.height);
          node.connector_start_override = Some((x * scale, y * scale));
        }
        if implicit_end {
          let (x, y) = side.point(child.width * 0.5, bus + gap * 0.5 - child.y, child.height);
          node.connector_end_override = Some((x * scale, y * scale));
        }
      }
    }
  }

  fn collect_panels(&self, x: f32, y: f32, panels: &mut Vec<PanelBounds>) {
    if self.connector.is_some() {
      return;
    }
    if self.children.is_empty() {
      panels.push(PanelBounds {
        left: x,
        right: x + self.width,
        top: y,
        bottom: y + self.height,
      });
    }
    for child in &self.children {
      child.collect_panels(x + child.x, y + child.y, panels);
    }
  }
}

struct PanelBounds {
  left: f32,
  right: f32,
  top: f32,
  bottom: f32,
}

#[derive(Default)]
struct HorizontalPacking {
  occupied: Vec<PanelBounds>,
  panels: Vec<PanelBounds>,
}

impl HorizontalPacking {
  fn place(&mut self, branch: &Slot, gap: f32) -> f32 {
    branch.collect_panels(0.0, 0.0, &mut self.panels);
    // Only panels at a shared depth need clearance. An offset parent can
    // protrude on its own row without widening the gap between its children.
    let x = self
      .panels
      .iter()
      .flat_map(|panel| {
        self
          .occupied
          .iter()
          .filter(|edge| panel.top < edge.bottom && edge.top < panel.bottom)
          .map(move |edge| edge.right - panel.left + gap)
      })
      .reduce(f32::max)
      .unwrap_or_default();
    for mut panel in self.panels.drain(..) {
      panel.right += x;
      if let Some(edge) = self
        .occupied
        .iter_mut()
        .find(|edge| edge.top == panel.top && edge.bottom == panel.bottom)
      {
        edge.right = edge.right.max(panel.right);
      } else {
        self.occupied.push(panel);
      }
    }
    x
  }
}

fn property(props: &Properties, name: &str, key: dgm::ConstraintValues) -> Option<f32> {
  props
    .get(name)?
    .get(&key)
    .copied()
    .filter(|v| v.is_finite())
}

fn spacing(props: &Properties, node: &DiagramShapeNode, key: dgm::ConstraintValues) -> Option<f32> {
  property(props, &node.internal_name, key).or_else(|| property(props, "", key))
}

fn algorithm(node: &DiagramShapeNode) -> Option<&LayoutAlgorithm> {
  match node.algorithms.as_slice() {
    [alg] => Some(alg),
    _ => None,
  }
}

fn across(alg: &LayoutAlgorithm) -> bool {
  matches!(
    alg.linear_direction,
    LinearDirection::Left | LinearDirection::Right
  )
}

fn branch_side(node: &DiagramShapeNode) -> Option<ParentSide> {
  node
    .children
    .iter()
    .find(|child| !child.is_empty_group() && !child.is_connector)
    .and_then(ParentSide::of)
}

fn place_paired_rows(
  branches: &mut [(Option<usize>, Slot)],
  reverse: bool,
  row_gap: f32,
  column_gap: f32,
) {
  // Each column aligns its branches to the same edge. The widest branch
  // in the left column determines where that column starts.
  let left_column = usize::from(reverse);
  let left_width = branches
    .iter()
    .skip(left_column)
    .step_by(2)
    .map(|(_, branch)| branch.width)
    .reduce(f32::max)
    .unwrap_or_default();
  let mut y = 0.0;
  for row in branches.chunks_mut(2) {
    let mut height = 0.0_f32;
    for (column, (_, branch)) in row.iter_mut().enumerate() {
      branch.x = if column == left_column {
        -left_width - column_gap * 0.5
      } else {
        column_gap * 0.5
      };
      branch.y = y;
      height = height.max(branch.height);
    }
    y += height + row_gap;
  }
}

fn branches(
  node: &DiagramShapeNode,
  index: usize,
  props: &Properties,
  incoming_gap: f32,
  side: ParentSide,
) -> Option<Slot> {
  let alg = algorithm(node)?;
  let across = across(alg);
  let hanging = side == ParentSide::Top && !across;
  let paired = across && alg.secondary_linear_direction == LinearDirection::Top;
  if alg.kind != dgm::AlgorithmValues::HierarchyChild
    || (across && side != ParentSide::Top)
    || alg.child_direction == Some(dgm::ChildDirectionValues::Vertical)
    || (alg.secondary_linear_direction != LinearDirection::Left && !paired)
  {
    return None;
  }
  let gap = spacing(props, node, dgm::ConstraintValues::SiblingSpacing)?;
  let mut pending_connector = None;
  let mut measured = Vec::new();
  for (i, child) in node
    .children
    .iter()
    .enumerate()
    .filter(|(_, n)| !n.is_empty_group())
  {
    if child.is_connector {
      if pending_connector.replace(i).is_some() {
        return None;
      }
      continue;
    }
    measured.push((
      pending_connector.take(),
      panel_and_children(child, i, props, side)?,
    ));
  }
  if pending_connector.is_some() || measured.is_empty() {
    return None;
  }
  let reverse = matches!(
    alg.linear_direction,
    LinearDirection::Right | LinearDirection::Bottom
  );
  let mut group = Slot::new(index, 0.0, 0.0);
  if paired {
    let column_gap =
      spacing(props, node, dgm::ConstraintValues::SecondarySiblingSpacing).unwrap_or(gap);
    place_paired_rows(&mut measured, reverse, gap, column_gap);
  } else {
    let has_descendants = measured.iter().any(|(_, branch)| branch.children.len() > 1);
    let mut packing =
      (side == ParentSide::Top && !hanging && has_descendants).then(HorizontalPacking::default);
    let mut cursor = 0.0;
    for order in 0..measured.len() {
      let i = if reverse {
        measured.len() - 1 - order
      } else {
        order
      };
      let (_, branch) = &mut measured[i];
      if hanging {
        branch.y = cursor;
        cursor += branch.height + gap;
      } else {
        branch.x = packing
          .as_mut()
          .map_or(cursor, |packing| packing.place(branch, gap));
        cursor = branch.x + branch.width + gap;
      }
    }
  }
  let (left, right, depth) = measured.iter().fold(
    (f32::INFINITY, f32::NEG_INFINITY, 0.0_f32),
    |(left, right, depth), (_, branch)| {
      (
        left.min(branch.x),
        right.max(branch.x + branch.width),
        depth.max(branch.y + branch.height),
      )
    },
  );
  group.width = right - left;
  group.height = depth;
  for (_, branch) in &mut measured {
    branch.x -= left;
    if hanging && alg.child_alignment == Some(ChildAlignment::Right) {
      branch.x = group.width - branch.width;
    }
  }
  group.panel_center = if paired {
    -left
  } else {
    let mut centers = measured
      .iter()
      .map(|(_, branch)| branch.x + branch.panel_center);
    let first = centers.next()?;
    (first + centers.next_back().unwrap_or(first)) * 0.5
  };
  for (incoming, branch) in measured {
    if let Some(connector_index) = incoming {
      let mut wire = Slot::new(connector_index, 1.0, 1.0);
      wire.x = branch.x + branch.panel_center - 0.5;
      let gap = if branch.y == 0.0 { incoming_gap } else { gap };
      let bus = branch.y - gap * 0.5;
      wire.y = bus - 0.5;
      let side_attachment = side == ParentSide::Top
        && algorithm(&node.children[connector_index]).is_some_and(|connector| {
          connector.connector_begin_points == ConnectorPointSet::BottomCenter
            && connector.connector_end_points == ConnectorPointSet::MiddleLeftOrRight
            && connector.connector_destination_node.is_none()
        });
      wire.connector = Some(if side_attachment {
        Connector::SideAttachment
      } else if hanging {
        return None;
      } else {
        Connector::Bus { y: bus, gap }
      });
      group.children.push(wire);
    }
    group.children.push(branch);
  }
  Some(group)
}

fn is_assistant_group(node: &DiagramShapeNode) -> bool {
  let mut members = node
    .children
    .iter()
    .filter(|child| !child.is_connector && !child.is_empty_group())
    .peekable();
  members.peek().is_some()
    && members.all(|child| child.data_node_type == Some(dgm::ElementValues::Assistant))
}

fn panel_and_children(
  node: &DiagramShapeNode,
  index: usize,
  props: &Properties,
  side: ParentSide,
) -> Option<Slot> {
  if ParentSide::of(node)? != side {
    return None;
  }
  let mut nodes = node
    .children
    .iter()
    .enumerate()
    .filter(|(_, n)| !n.is_empty_group());
  let (i, first) = nodes.next()?;
  if !matches!(
    algorithm(first)?.kind,
    dgm::AlgorithmValues::Composite | dgm::AlgorithmValues::Text
  ) {
    return None;
  }
  let w = property(props, &first.internal_name, dgm::ConstraintValues::Width)?;
  let h = property(props, &first.internal_name, dgm::ConstraintValues::Height)?;
  if w <= 0.0 || h <= 0.0 {
    return None;
  }
  let (w, h) = side.dimensions(w, h);
  let mut branch = Slot::new(index, w, h);
  let mut panel = Slot::new(i, w, h);
  let mut regular = None;
  let mut assistants = None;
  for (index, group) in nodes {
    let slot = if side == ParentSide::Top && is_assistant_group(group) {
      &mut assistants
    } else {
      &mut regular
    };
    if slot.replace((index, group)).is_some() {
      return None;
    }
  }
  if regular.is_none() && assistants.is_none() {
    branch.children.push(panel);
    return Some(branch);
  }
  let gap = spacing(props, node, dgm::ConstraintValues::Spacing)?;
  if let Some((child_index, child)) = assistants {
    let mut group = branches(child, child_index, props, gap, side)?;
    group.x = w * 0.5 - group.panel_center;
    group.y = h + gap;
    branch.height = group.y + group.height;
    branch.children.push(group);
  }
  if let Some((child_index, child)) = regular {
    let mut children = branches(child, child_index, props, gap, side)?;
    let panel_left = if side == ParentSide::Top && !across(algorithm(child)?) {
      let offset = node
        .direct_constraints
        .iter()
        .rev()
        .find(|c| {
          c.target == dgm::ConstraintValues::AlignmentOffset
            && c.reference == dgm::ConstraintValues::None
            && direct_constraint_applies_to_node(c, node)
        })
        .map(constraint_value_points)
        .filter(|offset| offset.is_finite())
        .unwrap_or_default()
        * w;
      match algorithm(node)?.hierarchy_alignment {
        Some(dgm::HierarchyAlignmentValues::TopLeft) => -offset,
        Some(dgm::HierarchyAlignmentValues::TopRight) => children.width - w + offset,
        _ => children.panel_center - w * 0.5,
      }
    } else {
      children.panel_center - w * 0.5
    };
    children.x = -panel_left;
    children.y = branch.height + gap;
    branch.height = children.y + children.height;
    branch.children.push(children);
  }
  // Both groups are measured about the manager's panel. Normalize their
  // common extent only after placing the assistants before the reports.
  let (left, right) = branch
    .children
    .iter()
    .fold((0.0_f32, w), |(left, right), group| {
      (left.min(group.x), right.max(group.x + group.width))
    });
  for group in &mut branch.children {
    group.parent_attachment = Some((w * 0.5 - group.x, h - group.y));
    group.x -= left;
  }
  panel.x = -left;
  branch.width = right - left;
  branch.panel_center = panel.x + w * 0.5;
  branch.children.push(panel);
  Some(branch)
}

fn panel_bounds(panel: &DiagramShapeNode, origin: (f32, f32)) -> DiagramNamedBounds {
  DiagramNamedBounds {
    name: String::new(),
    x: origin.0 + panel.x,
    y: origin.1 + panel.y,
    width: panel.width,
    height: panel.height,
  }
}

fn named_panel_bounds(
  panel: &DiagramShapeNode,
  origin: (f32, f32),
  name: &str,
) -> Option<DiagramNamedBounds> {
  let bounds = panel_bounds(panel, origin);
  if panel.internal_name == name {
    return Some(bounds);
  }
  panel
    .children
    .iter()
    .find_map(|child| named_panel_bounds(child, (bounds.x, bounds.y), name))
}

pub(super) fn attach_side_connectors(root: &mut DiagramShapeNode) {
  if !root.hierarchy_children_placed || ParentSide::of(root) != Some(ParentSide::Top) {
    return;
  }
  let Some((panel, groups)) = root.children.split_first_mut() else {
    return;
  };
  for group in groups {
    attach_group_side_connectors(panel, group);
  }
}

fn attach_group_side_connectors(panel: &DiagramShapeNode, group: &mut DiagramShapeNode) {
  for index in 1..group.children.len() {
    let (before, after) = group.children.split_at_mut(index);
    let wire = &mut before[index - 1];
    if !matches!(wire.hierarchy_connector, Some(Connector::SideAttachment)) {
      continue;
    }
    let branch = &after[0];
    let Some(child_panel) = branch.children.first() else {
      continue;
    };
    // The incoming transition and destination branch remain adjacent through
    // fitting, even when the visual order changes. Look up the source only
    // within the owning parent panel, where its repeated layout name is unique.
    let end = panel_bounds(child_panel, (branch.x, branch.y));
    let origin = (-group.x, -group.y);
    let source = match wire.connector_source_node.as_deref() {
      Some(name) => named_panel_bounds(panel, origin, name),
      None => Some(panel_bounds(panel, origin)),
    };
    // A missing name on a parent transition leaves the actual parent as its
    // source. A repeated name on a different branch cannot supply this end.
    let source = source.or_else(|| {
      (wire.data_node_type == Some(dgm::ElementValues::ParentTransition))
        .then(|| panel_bounds(panel, origin))
    });
    let start = source
      .map(|start| diagram_bounds_attachment(&start, Some("bCtr"), (0.0, 0.0), false))
      .or_else(|| {
        wire
          .connector_start_override
          .map(|(x, y)| (x + wire.x, y + wire.y))
      });
    let Some(start) = start else {
      continue;
    };
    let target = diagram_bounds_attachment(&end, Some("midL midR"), start, false);
    wire.connector_start_override = Some((start.0 - wire.x, start.1 - wire.y));
    wire.connector_end_override = Some((target.0 - wire.x, target.1 - wire.y));
    if wire.connector_route == DiagramConnectorRoute::Bend && wire.connector_bending_distance == 0.0
    {
      if (end.x..=end.x + end.width).contains(&start.0) {
        wire.connector_route = DiagramConnectorRoute::Straight;
      } else {
        wire.connector_bend_at_end = true;
      }
    }
  }
}

fn fitted_panel_width(initial: f32, limit: f32, mut fits: impl FnMut(f32) -> bool) -> f32 {
  if fits(initial) {
    return initial;
  }
  let mut low = initial;
  let mut high = low;
  while high < limit {
    high = (2.0 * high).min(limit);
    if !high.is_finite() {
      return initial;
    }
    if fits(high) {
      break;
    }
    low = high;
  }
  // Refine within one doubling interval. This exceeds the ten-bit precision
  // used by the subsequent whole-diagram fit.
  for _ in 0..16 {
    let middle = low.midpoint(high);
    if fits(middle) {
      high = middle;
    } else {
      low = middle;
    }
    if high - low <= 0.02 {
      break;
    }
  }
  high
}

// An unvalued descendant equality takes the largest intrinsic size in its
// selection. The local panel owns the design size and width growth rule.
fn measure_equal_panels(
  node: &DiagramShapeNode,
  selector: &DiagramConstraint,
  props: &mut Properties,
  panels: &mut Vec<(String, f32, f32)>,
  label_fit: &mut DiagramLabelFit<'_>,
) {
  use dgm::ConstraintValues as C;
  let local: Vec<_> = node
    .direct_constraints
    .iter()
    .filter(|c| {
      direct_constraint_applies_to_node(c, node)
        && matches!(c.target, C::Width | C::Height | C::Spacing)
        && c.ref_for_name.is_empty()
    })
    .cloned()
    .collect();
  let mut resolved = Properties::new();
  solve_layout_constraints(&local, &mut resolved);
  if let Some(gap) = property(&resolved, "", C::Spacing) {
    props
      .entry(node.internal_name.clone())
      .or_default()
      .entry(C::Spacing)
      .or_insert(gap);
  }
  if let Some(alg) = algorithm(node)
    && alg.kind == dgm::AlgorithmValues::Text
    && (selector.for_name.is_empty() || selector.for_name == node.internal_name)
    && selector
      .point_type
      .is_none_or(|kind| diagram_element_type_matches(node.data_node_type, kind))
    && let (Some(w), Some(h)) = (
      property(&resolved, "", C::Width),
      property(&resolved, "", C::Height),
    )
    && w > 0.0
    && h > 0.0
  {
    let aspect_height = local
      .iter()
      .rev()
      .find(|c| c.target == C::Height)
      .is_some_and(|c| c.reference == C::Width);
    let height_at = |width| if aspect_height { width * (h / w) } else { h };
    let width = node
      .rules
      .iter()
      .find(|r| {
        r.target == C::Width
          && r.value > 0.0
          && (r.for_name.is_empty() || r.for_name == node.internal_name)
          && r
            .point_type
            .is_none_or(|kind| diagram_element_type_matches(node.data_node_type, kind))
      })
      .and_then(|rule| {
        let cap = crate::units::millimeters_to_points(rule.value);
        if cap <= w {
          return None;
        }
        let mut label = design_label(node, alg, (w, h), &node.constraints, &node.rules)?;
        // We only need to know whether the requested font fits. Whole-point
        // hosts can stop their font search one step below the design size.
        label.minimum_font_size_pt = label.font_size_pt.map(|pt| (pt - 1.0).max(1.0));
        Some(fitted_panel_width(w, cap, |width| {
          label.width = width;
          label.height = height_at(width);
          label_fit(&label, node.fit_scale_request()).is_none_or(|fit| fit >= 1.0)
        }))
      })
      .unwrap_or(w);
    panels.push((node.internal_name.clone(), width, height_at(width)));
  }
  for child in &node.children {
    measure_equal_panels(child, selector, props, panels, label_fit);
  }
}

pub(super) fn fit(
  node: &mut DiagramShapeNode,
  constraints: &[DiagramConstraint],
  label_fit: &mut DiagramLabelFit<'_>,
) -> bool {
  use dgm::ConstraintValues as C;
  if node.width <= 0.0 || node.height <= 0.0 {
    return false;
  }
  let Some(side) = branch_side(node) else {
    return false;
  };
  if side == ParentSide::Top && algorithm(node).is_none_or(|alg| !across(alg)) {
    return false;
  }
  if !constraints.iter().any(|c| {
    c.relationship == Some(dgm::ConstraintRelationshipValues::Descendant)
      && (!c.for_name.is_empty() || c.point_type.is_some())
      && c.target == C::Width
  }) {
    return false;
  }
  let mut props = HashMap::from([(
    String::new(),
    HashMap::from([(C::Width, node.width), (C::Height, node.height)]),
  )]);
  if side == ParentSide::Top {
    solve_layout_constraints(constraints, &mut props);
  } else {
    let constraints = expand_constraints_for_children(node, &node.direct_constraints);
    solve_layout_constraints(&constraints, &mut props);
  }
  let mut panels = Vec::new();
  let equality = |c: &DiagramConstraint| {
    c.relationship == Some(dgm::ConstraintRelationshipValues::Descendant)
      && c.operator == Some(dgm::BoolOperatorValues::Equal)
      && !c.has_value
      && c.reference == C::None
  };
  if let Some(selector) = node
    .direct_constraints
    .iter()
    .find(|c| c.target == C::Width && equality(c))
    && node.direct_constraints.iter().any(|c| {
      c.target == C::Height
        && equality(c)
        && c.for_name == selector.for_name
        && c.point_type == selector.point_type
    })
  {
    measure_equal_panels(node, selector, &mut props, &mut panels, label_fit);
    let (w, h) = panels
      .iter()
      .fold((0.0_f32, 0.0_f32), |(w, h), (_, pw, ph)| {
        (w.max(*pw), h.max(*ph))
      });
    for (name, _, _) in &panels {
      let values = props.entry(name.clone()).or_default();
      values.insert(C::Width, w);
      values.insert(C::Height, h);
    }
  }
  let Some(layout) = branches(node, 0, &props, 0.0, side) else {
    return false;
  };
  if layout.width <= 0.0 || layout.height <= 0.0 {
    return false;
  }
  let (width, height) = side.dimensions(layout.width, layout.height);
  let scale =
    layout_fit_scale(node.width, width.into()).min(layout_fit_scale(node.height, height.into()));
  let left = (node.width - width * scale) * 0.5;
  let top = (node.height - height * scale) * 0.5;
  for slot in layout.children {
    let child = &mut node.children[slot.index];
    slot.apply(child, scale, side, layout.height, !panels.is_empty());
    child.x += left;
    child.y += top;
  }
  true
}
