//! Fit rows that share a panel height transferred from the first column.

use super::{
  Algorithm, C, DiagramConstraint, DiagramShapeNode, HashMap, LayoutAlgorithm, LinearDirection, Op,
  Properties, Scope, Slot, diagram_element_type_matches, direct_constraint_applies_to_node,
  expand_constraints_for_children, is_user_defined_constraint, layout_fit_scale,
  linear::is_horizontal, shape_rotation_degrees, solve_canvas,
};
use std::collections::HashSet;

pub(super) struct HeightTransfer<'a> {
  constraint: &'a DiagramConstraint,
  aspect_ratio: f32,
}

impl<'a> HeightTransfer<'a> {
  pub(super) fn find(node: &'a DiagramShapeNode, algorithm: &LayoutAlgorithm) -> Option<Self> {
    let [column] = node.children.as_slice() else {
      return None;
    };
    if !is_horizontal(algorithm) || !is_column(column) {
      return None;
    }
    let label = column.children.first()?;
    let constraint = column.direct_constraints.iter().find(|c| {
      is_user_defined_constraint(c.target)
        && c.relationship == Some(Scope::Descendant)
        && c.for_name.is_empty()
        && c.reference == C::Height
        && c.reference_relationship == Some(Scope::Child)
        && c.ref_for_name == label.internal_name
        && c.operator == Some(Op::Equal)
    })?;
    let aspect = column.direct_constraints.iter().find(|c| {
      c.target == C::Height
        && c.relationship == Some(Scope::Child)
        && c.for_name == label.internal_name
        && c.reference == C::Width
        && c.reference_relationship == Some(Scope::Child)
        && c.ref_for_name == label.internal_name
        && !c.has_value
        && c.factor > 0.0
        && c.factor.is_finite()
    })?;
    Some(Self {
      constraint,
      aspect_ratio: aspect.factor,
    })
  }

  pub(super) fn measure(
    self,
    node: &DiagramShapeNode,
    constraints: &[DiagramConstraint],
    properties: &Properties,
  ) -> Option<(Slot, [f32; 2])> {
    let column = node.children.first()?;
    let nominal_width = positive_property(properties, &column.internal_name, C::Width)?;
    // The first column uses the largest fitting scale strictly inside the
    // canvas. All enclosed rows keep their relative widths at that scale.
    let width = nominal_width * layout_fit_scale(node.width.next_down(), f64::from(nominal_width));
    let mut spacers = Spacers::new(constraints, properties);
    let column = Column::measure(
      column,
      nominal_width,
      width * self.aspect_ratio,
      self.constraint,
      properties,
      &mut spacers,
    )?;
    let scale = layout_fit_scale(node.height, column.height);
    if !scale.is_finite() || scale <= 0.0 {
      return None;
    }
    let slot = column.into_slot(width, &spacers);
    Some((
      Slot {
        size: slot.size,
        children: vec![slot],
        ..Slot::default()
      },
      [1.0, scale],
    ))
  }
}

struct Column<'a> {
  height: f64,
  label_height: f32,
  visual_label_height: f32,
  gap: f32,
  row: Option<Row<'a>>,
}

impl<'a> Column<'a> {
  fn measure(
    node: &'a DiagramShapeNode,
    width: f32,
    source_height: f32,
    transfer: &DiagramConstraint,
    properties: &Properties,
    spacers: &mut Spacers<'a>,
  ) -> Option<Self> {
    let [label, gap, row @ ..] = node.children.as_slice() else {
      return None;
    };
    if !is_column(node)
      || algorithm(label)?.kind != Algorithm::Text
      || !label.children.is_empty()
      || label.is_connector
      || shape_rotation_degrees(label) != 0.0
      || label.custom_scale.0 != 1.0
      || !is_space(gap)
    {
      return None;
    }
    let label_height = if label.internal_name == transfer.ref_for_name {
      source_height
    } else {
      if transfer
        .point_type
        .is_some_and(|kind| !diagram_element_type_matches(label.data_node_type, kind))
      {
        return None;
      }
      let reader = label.direct_constraints.iter().find(|c| {
        c.target == C::Height
          && c.reference == transfer.target
          && c.ref_for_name.is_empty()
          && !c.has_value
          && direct_constraint_applies_to_node(c, label)
      })?;
      source_height * transfer.factor * reader.factor
    };
    let visual_label_height = label_height * label.custom_scale.1;
    if !visual_label_height.is_finite() || visual_label_height <= 0.0 {
      return None;
    }
    let gap = *properties.get(&gap.internal_name)?.get(&C::Height)?;
    if !gap.is_finite() || gap < 0.0 {
      return None;
    }
    let row = match row {
      [] => None,
      [row] => Some(Row::measure(
        row,
        width,
        source_height,
        transfer,
        properties,
        spacers,
      )?),
      _ => return None,
    };
    // The transition remains part of the stack when the child row is empty.
    let height =
      f64::from(visual_label_height) + f64::from(gap) + row.as_ref().map_or(0.0, |r| r.height);
    Some(Self {
      height,
      label_height,
      visual_label_height,
      gap,
      row,
    })
  }

  fn into_slot(self, width: f32, spacers: &Spacers<'_>) -> Slot {
    let mut children = vec![
      Slot {
        size: [width, self.label_height],
        // Geometry applies the custom scale about this nominal frame's center.
        offset: [0.0, (self.visual_label_height - self.label_height) / 2.0],
        ..Slot::default()
      },
      Slot {
        size: [0.0, self.gap],
        offset: [0.0, self.visual_label_height],
        ..Slot::default()
      },
    ];
    if let Some(row) = self.row {
      let mut slot = row.into_slot(width, spacers);
      slot.offset[1] = self.visual_label_height + self.gap;
      children.push(slot);
    }
    Slot {
      size: [width, self.height as f32],
      children,
      ..Slot::default()
    }
  }
}

struct Row<'a> {
  width: f32,
  height: f64,
  fit: f32,
  right_to_left: bool,
  children: Vec<RowChild<'a>>,
}

enum RowChild<'a> {
  Column(f32, Column<'a>),
  Space(&'a str),
}

impl<'a> Row<'a> {
  fn measure(
    node: &'a DiagramShapeNode,
    width: f32,
    source_height: f32,
    transfer: &DiagramConstraint,
    properties: &Properties,
    spacers: &mut Spacers<'a>,
  ) -> Option<Self> {
    if node.has_geometry
      || node.custom_scale != (1.0, 1.0)
      || shape_rotation_degrees(node) != 0.0
      || node
        .rules
        .iter()
        .any(|rule| rule.target == C::Width && rule.value == f32::INFINITY)
    {
      return None;
    }
    let mut row = Self {
      width,
      height: 0.0,
      fit: 1.0,
      right_to_left: false,
      children: Vec::new(),
    };
    if node.is_empty_group() {
      return Some(row);
    }
    let algorithm = algorithm(node).filter(|a| a.kind == Algorithm::Linear && is_horizontal(a))?;
    row.right_to_left = algorithm.linear_direction == LinearDirection::Right;
    let widths = solve_canvas(
      &expand_constraints_for_children(node, &node.direct_constraints),
      [width, 0.0],
    );
    for (index, child) in node.children.iter().enumerate() {
      let item = if index % 2 == 0 {
        let child_width = positive_property(&widths, &child.internal_name, C::Width)?;
        let column = Column::measure(
          child,
          child_width,
          source_height,
          transfer,
          properties,
          spacers,
        )?;
        row.height = row.height.max(column.height);
        RowChild::Column(child_width, column)
      } else if is_space(child) {
        RowChild::Space(&child.internal_name)
      } else {
        return None;
      };
      row.children.push(item);
    }
    let mut preferred = 0.0;
    for child in &row.children {
      preferred += f64::from(match child {
        RowChild::Column(width, _) => *width,
        RowChild::Space(name) => spacers.width(name)?,
      });
    }
    // Child rows are measured first. Their shared spacers have already been
    // reduced by the time this row fits its columns.
    row.fit = layout_fit_scale(width, preferred);
    spacers.fit(&row.children, row.fit)?;
    Some(row)
  }

  fn into_slot(self, width: f32, spacers: &Spacers<'_>) -> Slot {
    let scale = width / self.width;
    let mut children: Vec<_> = self
      .children
      .into_iter()
      .map(|child| match child {
        RowChild::Column(nominal, column) => column.into_slot(nominal * self.fit * scale, spacers),
        RowChild::Space(name) => Slot {
          size: [spacers.widths[name] * scale, 0.0],
          ..Slot::default()
        },
      })
      .collect();
    let span: f32 = children.iter().map(|child| child.size[0]).sum();
    let mut x = (width - span) / 2.0;
    for child in &mut children {
      child.offset[0] = if self.right_to_left {
        width - x - child.size[0]
      } else {
        x
      };
      x += child.size[0];
    }
    Slot {
      size: [width, self.height as f32],
      children,
      ..Slot::default()
    }
  }
}

struct Spacers<'a> {
  widths: HashMap<&'a str, f32>,
  sources: HashMap<&'a str, &'a str>,
}

impl<'a> Spacers<'a> {
  fn new(constraints: &'a [DiagramConstraint], properties: &Properties) -> Self {
    let mut spacers = Self {
      widths: HashMap::new(),
      sources: HashMap::new(),
    };
    for c in constraints
      .iter()
      .filter(|c| c.target == C::Width && c.relationship == Some(Scope::Descendant))
    {
      if let Some(&width) = properties.get(&c.for_name).and_then(|p| p.get(&C::Width))
        && width.is_finite()
        && width >= 0.0
      {
        spacers.widths.insert(c.for_name.as_str(), width);
        if c.reference == C::Width
          && c.reference_relationship == Some(Scope::Descendant)
          && c.operator == Some(Op::Equal)
          && !c.ref_for_name.is_empty()
        {
          spacers
            .sources
            .insert(c.for_name.as_str(), c.ref_for_name.as_str());
        }
      }
    }
    spacers
  }

  fn width(&self, name: &str) -> Option<f32> {
    self.widths.get(name).copied()
  }

  fn fit(&mut self, children: &[RowChild<'a>], scale: f32) -> Option<()> {
    if scale < 1.0 {
      let mut updated = HashSet::new();
      for child in children {
        let RowChild::Space(mut name) = *child else {
          continue;
        };
        // A change to an equal-linked spacer also changes its source. Each
        // width is reduced once per fit, even if several gaps use it.
        while updated.insert(name) {
          *self.widths.get_mut(name)? *= scale;
          let Some(&source) = self.sources.get(name) else {
            break;
          };
          name = source;
        }
      }
    }
    Some(())
  }
}

fn positive_property(properties: &Properties, name: &str, axis: C) -> Option<f32> {
  let value = *properties.get(name)?.get(&axis)?;
  (value.is_finite() && value > 0.0).then_some(value)
}

fn is_column(node: &DiagramShapeNode) -> bool {
  !node.has_geometry
    && node.custom_scale == (1.0, 1.0)
    && shape_rotation_degrees(node) == 0.0
    && algorithm(node).is_some_and(|a| {
      a.kind == Algorithm::Linear && a.linear_direction == LinearDirection::Top && !is_horizontal(a)
    })
}

fn is_space(node: &DiagramShapeNode) -> bool {
  node.is_empty_group() && algorithm(node).is_some_and(|a| a.kind == Algorithm::Space)
}

fn algorithm(node: &DiagramShapeNode) -> Option<&LayoutAlgorithm> {
  let [algorithm] = node.algorithms.as_slice() else {
    return None;
  };
  Some(algorithm)
}
