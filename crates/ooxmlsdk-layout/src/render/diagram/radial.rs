//! Fit circular layouts and place their shapes and connectors.

use super::*;
use kurbo::{Point, Rect, Size, Vec2};

fn is_ellipse(shape: &DiagramShapeNode) -> bool {
  let preset = match shape
    .shape_properties
    .as_deref()
    .and_then(|p| p.shape_properties_choice1.as_ref())
  {
    Some(dgm::ShapePropertiesChoice::PresetGeometry(p)) => Some(p.preset),
    Some(dgm::ShapePropertiesChoice::CustomGeometry(_)) => None,
    None => shape.preset_geometry.as_deref().map(|p| p.preset),
  };
  preset == Some(a::ShapeTypeValues::Ellipse)
}

fn is_automatic_straight_connector(node: &DiagramShapeNode, kind: dgm::ElementValues) -> bool {
  node.is_connector
    && node.data_node_type == Some(kind)
    && node.algorithms.iter().any(|alg| {
      alg.kind == dgm::AlgorithmValues::Connector
        && alg.connector_route == DiagramConnectorRoute::Straight
        && alg.connector_begin_points == ConnectorPointSet::Auto
        && alg.connector_end_points == ConnectorPointSet::Auto
        && (kind != dgm::ElementValues::SiblingTransition
          || (alg.connector_source_node.is_none() && alg.connector_destination_node.is_none()))
    })
}

pub(super) fn has_radial_ellipses(node: &DiagramShapeNode) -> bool {
  node.children.len() >= 2
    && node
      .children
      .iter()
      .all(|child| child.draws_geometry() && !child.is_connector && is_ellipse(child))
}

pub(super) fn has_radial_spokes(node: &DiagramShapeNode) -> bool {
  let Some((center, orbit)) = node.children.split_first() else {
    return false;
  };
  let (spokes, remainder) = orbit.as_chunks::<2>();
  !spokes.is_empty()
    && remainder.is_empty()
    && is_ellipse(center)
    && spokes.iter().all(|[connector, shape]| {
      is_automatic_straight_connector(connector, dgm::ElementValues::ParentTransition)
        && is_ellipse(shape)
    })
}

/// Width rules let a label grow in its original slot. The reciprocal growth
/// becomes the shared cross-axis scale of the spokes when the cycle is fitted.
pub(super) fn radial_label_scale(
  node: &DiagramShapeNode,
  sizes: &[(f32, f32)],
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
  label_fit: &mut DiagramLabelFit<'_>,
) -> Option<f32> {
  node
    .children
    .iter()
    .zip(sizes)
    .filter_map(|(child, &(w, h))| {
      if child.text_body.is_empty() {
        return None;
      }
      let limit = child.rules.iter().find(|rule| {
        rule.target == dgm::ConstraintValues::Width
          && rule.value > 0.0
          && (rule.for_name.is_empty() || rule.for_name == child.internal_name)
      })?;
      let limit = crate::units::millimeters_to_points(limit.value);
      if limit <= w {
        return None;
      }
      // Apply the normal text algorithm in the design frame, before the parent
      // fits the orbit. The final printed font floor is independent of this fit.
      let alg = child
        .algorithms
        .iter()
        .find(|a| a.kind == dgm::AlgorithmValues::Text)?;
      let mut text_constraints = constraints.to_vec();
      text_constraints.extend_from_slice(&child.constraints);
      let label = design_label(child, alg, (w, h), &text_constraints, rules)?;
      Some(label_fit(&label, child.fit_scale_request()).map(|scale| scale.max(w / limit).min(1.0)))
    })
    .try_fold(1.0_f32, |fit, scale| Some(fit.min(scale?)))
}

fn direction(angle: f64) -> Vec2 {
  let (sin, cos) = angle.to_radians().sin_cos();
  Vec2::new(sin, -cos)
}

struct Ellipse {
  radii: Vec2,
  rotation: f64,
}

impl Ellipse {
  fn new((w, h): (f32, f32), rotation: f64) -> Self {
    Self {
      radii: Vec2::new(f64::from(w) / 2.0, f64::from(h) / 2.0),
      rotation,
    }
  }

  fn edge(&self, ray: Vec2) -> f64 {
    let (s, c) = self.rotation.to_radians().sin_cos();
    1.0 / ((ray.x * c + ray.y * s) / self.radii.x).hypot((ray.y * c - ray.x * s) / self.radii.y)
  }

  fn bounds_size(&self) -> Size {
    let (s, c) = self.rotation.to_radians().sin_cos();
    Size::new(
      2.0 * (self.radii.x * c).hypot(self.radii.y * s),
      2.0 * (self.radii.x * s).hypot(self.radii.y * c),
    )
  }
}

struct Spoke {
  ray: Vec2,
  angle: f64,
  ellipse: Ellipse,
  bounds_size: Size,
  center_edge: f64,
  satellite_edge: f64,
}

struct Orbit {
  frame: Size,
  center_size: Size,
  spokes: Vec<Spoke>,
  // Diameter required by the center-to-satellite and satellite-to-satellite gaps at unit scale.
  minimum: f64,
}

impl Orbit {
  fn from_nodes(
    node: &DiagramShapeNode,
    algorithm: &LayoutAlgorithm,
    sizes: &[(f32, f32)],
    properties: &HashMap<dgm::ConstraintValues, f32>,
    with_connectors: bool,
  ) -> Self {
    let clearance = |key| {
      let value = properties.get(&key).copied().unwrap_or_default();
      f64::from(if with_connectors {
        value.max(0.0)
      } else {
        value
      })
    };
    let spacing = clearance(dgm::ConstraintValues::Spacing);
    let sibling_spacing = clearance(dgm::ConstraintValues::SiblingSpacing);
    let square = f64::from(node.width.min(node.height));
    let frame = if with_connectors {
      Size::new(node.width.into(), node.height.into())
    } else {
      Size::new(square, square)
    };
    let center = algorithm
      .center_shape_mapping_first_node
      .then(|| Ellipse::new(sizes[0], node.children[0].shape_rotation_deg.into()));
    let satellites = node
      .children
      .iter()
      .zip(sizes)
      .skip(usize::from(center.is_some()))
      .filter(|(child, _)| !child.is_connector);
    let count = satellites.clone().count();
    let closed = closes_cycle(algorithm);
    let mut orbit = Self {
      frame,
      center_size: center.as_ref().map_or(Size::ZERO, Ellipse::bounds_size),
      spokes: Vec::with_capacity(count),
      minimum: 0.0,
    };
    for ((child, &size), angle) in satellites.zip(cycle_angles(algorithm, count)) {
      let ray = direction(angle);
      let ellipse = Ellipse::new(
        size,
        if algorithm.rotation_path_along_path {
          angle
        } else {
          child.shape_rotation_deg.into()
        },
      );
      let (center_edge, satellite_edge) = center.as_ref().map_or((0.0, 0.0), |center| {
        let center_edge = center.edge(ray);
        let satellite_edge = ellipse.edge(ray);
        orbit.minimum = orbit
          .minimum
          .max(2.0 * (center_edge + spacing + satellite_edge));
        (center_edge, satellite_edge)
      });
      orbit.spokes.push(Spoke {
        ray,
        angle,
        bounds_size: ellipse.bounds_size(),
        ellipse,
        center_edge,
        satellite_edge,
      });
    }
    for (a, b) in orbit
      .spokes
      .iter()
      .zip(orbit.spokes.iter().cycle().skip(1))
      .take(if closed { count } else { count - 1 })
    {
      let chord = b.ray - a.ray;
      let length = chord.hypot();
      if length > 0.0 {
        let ray = chord / length;
        let clearance = a.ellipse.edge(ray) + b.ellipse.edge(ray) + sibling_spacing;
        orbit.minimum = orbit.minimum.max(2.0 * clearance / length);
      }
    }
    orbit
  }

  fn bounds(&self, scale: f64, diameter: f64) -> Rect {
    self.spokes.iter().fold(
      Rect::from_center_size(Point::ORIGIN, self.center_size * scale),
      |bounds, s| {
        bounds.union(Rect::from_center_size(
          (s.ray * (diameter / 2.0)).to_point(),
          s.bounds_size * scale,
        ))
      },
    )
  }

  fn fits_frame(&self, scale: f64, diameter: f64) -> bool {
    let bounds = self.bounds(scale, diameter);
    bounds.width() <= self.frame.width && bounds.height() <= self.frame.height
  }

  fn fit(&self, preferred_scale: f64, upper: f64) -> Option<(f64, f64)> {
    fit_orbit(preferred_scale, upper, self.minimum, |scale, diameter| {
      self.fits_frame(scale, diameter)
    })
  }

  fn fit_cycle(
    &self,
    algorithm: &LayoutAlgorithm,
    cap: Option<f64>,
    label_scale: f32,
  ) -> Option<(f64, f64)> {
    let preferred = 1.0 / f64::from(label_scale);
    // Try the authored orbit first, including orbits wider than their frame.
    let span = f64::from(algorithm.span_angle);
    let intervals = self.spokes.len() - usize::from(span.abs() % 360.0 != 0.0);
    let upper = diameter_bound(self.frame, intervals, algorithm.start_angle.into(), span)
      .min(cap.unwrap_or(f64::INFINITY));
    if let Some(diameter) =
      cap.filter(|&d| d >= self.minimum * preferred && self.fits_frame(preferred, d))
    {
      return Some((preferred, diameter));
    }
    if !upper.is_finite() || upper <= 0.0 {
      return None;
    }
    let (scale, diameter) = self.fit(preferred, upper)?;
    // A label that grew beyond its preferred slot causes a final placement
    // of the fitted shapes. An authored diameter can be reused exactly.
    if label_scale < 1.0 && cap.is_none() {
      self.fit(scale, diameter)
    } else {
      Some((scale, diameter))
    }
  }
}

fn fit_orbit(
  preferred_scale: f64,
  upper: f64,
  minimum: f64,
  fits_frame: impl Fn(f64, f64) -> bool,
) -> Option<(f64, f64)> {
  let fit_diameter = |scale, mut high| {
    // Office bisects the diameter interval ten times. The upper endpoint
    // keeps one step of slack even for an entirely empty orbit.
    let mut low = 0.0;
    for _ in 0..10 {
      let mid = (low + high) / 2.0;
      if fits_frame(scale, mid) {
        low = mid;
      } else {
        high = mid;
      }
    }
    (low > 0.0 && low >= minimum * scale).then_some(low)
  };
  if let Some(diameter) = fit_diameter(preferred_scale, upper) {
    return Some((preferred_scale, diameter));
  }
  // A successful placement supplies the diameter ceiling for later trials.
  let mut diameter = upper;
  let mut low = 0.0;
  let mut high = preferred_scale;
  let mut steps = 10;
  let mut i = 0;
  while i < steps {
    let mid = (low + high) / 2.0;
    if let Some(next) = fit_diameter(mid, diameter) {
      low = mid;
      diameter = next;
    } else {
      high = mid;
      if low == 0.0 && steps < 18 {
        steps += 1;
      }
    }
    i += 1;
  }
  (low > 0.0).then_some((low, diameter))
}

pub(super) fn fit_sibling_boxes(
  node: &mut DiagramShapeNode,
  algorithm: &LayoutAlgorithm,
  sizes: &[(f32, f32)],
  center: Point,
  sibling_spacing: f32,
) -> bool {
  if node.children.len() < 3
    || !algorithm.rotation_path_along_path
    || !node.children.iter().all(is_cycle_box)
  {
    return false;
  }
  let Some(cycle) = fit_box_cycle(
    Rect::from_center_size(center, Size::new(node.width.into(), node.height.into())),
    algorithm,
    sizes.iter().copied(),
    node.children.len(),
    sibling_spacing,
    None,
  ) else {
    return false;
  };
  let angles = cycle_angles(algorithm, cycle.boxes.len());
  for ((child, bounds), angle) in node.children.iter_mut().zip(cycle.boxes).zip(angles) {
    place_box(child, bounds);
    child.shape_rotation_deg = angle as f32;
  }
  true
}

fn is_cycle_box(node: &DiagramShapeNode) -> bool {
  node.draws_geometry() && !node.is_connector && !is_ellipse(node)
}

struct BoxCycle {
  boxes: Vec<Rect>,
  origin: Point,
  scale: f64,
}

fn cycle_angles(algorithm: &LayoutAlgorithm, count: usize) -> impl Iterator<Item = f64> {
  let intervals = count
    .saturating_sub(usize::from(!closes_cycle(algorithm)))
    .max(1);
  let span = f64::from(algorithm.span_angle);
  let start = f64::from(algorithm.start_angle);
  (0..count).map(move |index| start + span * index as f64 / intervals as f64)
}

fn closes_cycle(algorithm: &LayoutAlgorithm) -> bool {
  algorithm.span_angle.abs() % 360.0 == 0.0
}

fn box_edge(size: Size, ray: Vec2) -> f64 {
  (size.width / (2.0 * ray.x.abs())).min(size.height / (2.0 * ray.y.abs()))
}

fn box_neighbor_diameter(slots: &[(Vec2, Size)], spacing: f64, closed: bool) -> f64 {
  let mut minimum = 0.0_f64;
  for (i, &(from, a)) in slots.iter().enumerate() {
    for (offset, &(to, b)) in slots[i + 1..].iter().enumerate() {
      let chord = to - from;
      let length = chord.hypot();
      let ray = chord / length;
      let closes_ring = closed && i == 0 && offset == slots.len() - 2;
      let mut clearance = if offset == 0 || closes_ring {
        spacing
      } else {
        0.0
      };
      // In a triangle the closing pair must also pass the overlap check.
      if closes_ring && slots.len() == 3 {
        clearance = clearance.max(0.0);
      }
      minimum = minimum.max(2.0 * (box_edge(a, ray) + box_edge(b, ray) + clearance) / length);
    }
  }
  minimum
}

fn box_orbit_bounds(center: Size, slots: &[(Vec2, Size)], scale: f64, diameter: f64) -> Rect {
  slots.iter().fold(
    Rect::from_center_size(Point::ORIGIN, center * scale),
    |bounds, &(ray, size)| {
      bounds.union(Rect::from_center_size(
        (ray * (diameter / 2.0)).to_point(),
        size * scale,
      ))
    },
  )
}

fn fit_box_cycle(
  frame: Rect,
  algorithm: &LayoutAlgorithm,
  sizes: impl Iterator<Item = (f32, f32)>,
  count: usize,
  sibling_spacing: f32,
  diameter_cap: Option<f64>,
) -> Option<BoxCycle> {
  if count < 2
    || algorithm.span_angle.abs() != 360.0
    || frame.width() <= 0.0
    || frame.height() <= 0.0
  {
    return None;
  }
  // The cycle solves spacing between the unrotated layout boxes. The
  // along-path turn changes the painted shapes after their positions are set.
  let slots: Vec<_> = cycle_angles(algorithm, count)
    .zip(sizes)
    .map(|(angle, (w, h))| (direction(angle), Size::new(w.into(), h.into())))
    .collect();
  if slots.iter().any(|(_, s)| s.width <= 0.0 || s.height <= 0.0) {
    return None;
  }
  let minimum = box_neighbor_diameter(&slots, sibling_spacing.into(), true);
  let bounds = |scale, diameter| box_orbit_bounds(Size::ZERO, &slots, scale, diameter);
  let upper = diameter_bound(
    frame.size(),
    count,
    algorithm.start_angle.into(),
    algorithm.span_angle.into(),
  )
  .min(diameter_cap.unwrap_or(f64::INFINITY));
  let (scale, diameter) = fit_orbit(1.0, upper, minimum, |scale, d| {
    let box_bounds = bounds(scale, d);
    box_bounds.width() <= frame.width() && box_bounds.height() <= frame.height()
  })?;
  let origin = frame.center() - bounds(scale, diameter).center().to_vec2();
  let boxes = slots
    .into_iter()
    .map(|(ray, size)| Rect::from_center_size(origin + ray * (diameter / 2.0), size * scale))
    .collect();
  Some(BoxCycle {
    boxes,
    origin,
    scale,
  })
}

fn place_box(child: &mut DiagramShapeNode, bounds: Rect) {
  let truncate_to_emu = |pt: f64| {
    let emus_per_point = ooxmlsdk::units::EMUS_PER_POINT as f64;
    ((pt * emus_per_point).trunc() / emus_per_point) as f32
  };
  child.width = truncate_to_emu(bounds.width());
  child.height = truncate_to_emu(bounds.height());
  child.x = truncate_to_emu(bounds.x0);
  child.y = truncate_to_emu(bounds.y0);
}

struct BoxTransition {
  center: Point,
  angle: f64,
  distance: f64,
}

fn radial_box_attachment(bounds: Rect, origin: Point, clockwise: bool) -> Option<Point> {
  let local = bounds - origin.to_vec2();
  let radial = local.center().to_vec2();
  let radius_squared = radial.length_squared();
  let above = radial.y < 0.0;
  let left = radial.x < 0.0;
  let x = if above != clockwise {
    local.x0
  } else {
    local.x1
  };
  let y = if left == clockwise {
    local.y0
  } else {
    local.y1
  };
  let inside = |x, y| x * x + y * y < radius_squared;
  // The selected edge must have one corner on each side of the orbit.
  // Even if an edge crosses the circle twice, it cannot supply this site.
  let point = if inside(x, local.y0) != inside(x, local.y1) {
    let distance = (radius_squared - x * x).sqrt();
    Vec2::new(x, if above { -distance } else { distance })
  } else if inside(local.x0, y) != inside(local.x1, y) {
    let distance = (radius_squared - y * y).sqrt();
    Vec2::new(if left { -distance } else { distance }, y)
  } else {
    return None;
  };
  Some(origin + point)
}

fn box_attachment(bounds: Rect, toward: Point, site: ConnectorPointSet) -> Point {
  match site {
    ConnectorPointSet::Auto => {
      let delta = toward - bounds.center();
      let direction = delta / delta.hypot();
      bounds.center() + direction * box_edge(bounds.size(), direction)
    }
    // If either side uses auto, Office resolves that route before attempting
    // radial attachment. A radial site alone has no fixed coordinate.
    ConnectorPointSet::Radial => Point::ORIGIN,
    _ => {
      let b = DiagramNamedBounds {
        name: String::new(),
        x: bounds.x0 as f32,
        y: bounds.y0 as f32,
        width: bounds.width() as f32,
        height: bounds.height() as f32,
      };
      let (x, y) = diagram_bounds_attachment(
        &b,
        connector_point_set_name(site).as_deref(),
        (toward.x as f32, toward.y as f32),
        false,
      );
      Point::new(x.into(), y.into())
    }
  }
}

fn straight_sibling_transition(connector: &DiagramShapeNode) -> Option<&LayoutAlgorithm> {
  if !connector.draws_geometry()
    || !connector.is_connector
    || connector.data_node_type != Some(dgm::ElementValues::SiblingTransition)
    || !has_generated_connector_geometry(connector)
  {
    return None;
  }
  connector
    .algorithms
    .iter()
    .rev()
    .find(|alg| alg.kind == dgm::AlgorithmValues::Connector)
    .filter(|layout| {
      layout.connector_route == DiagramConnectorRoute::Straight
        && layout.connector_source_node.is_none()
        && layout.connector_destination_node.is_none()
        && layout.connector_dimension != Some(dgm::ConnectorDimensionValues::Custom)
    })
}

fn box_transition(
  layout: &LayoutAlgorithm,
  from: Rect,
  to: Rect,
  origin: Point,
  clockwise: bool,
) -> BoxTransition {
  let begin = layout.connector_begin_points;
  let end = layout.connector_end_points;
  let (start, finish) = if begin != ConnectorPointSet::Auto
    && end != ConnectorPointSet::Auto
    && (begin == ConnectorPointSet::Radial || end == ConnectorPointSet::Radial)
  {
    // The begin and end sites are the forward and backward intersections of
    // the orbit circle with the two node boxes.
    radial_box_attachment(from, origin, clockwise)
      .zip(radial_box_attachment(to, origin, !clockwise))
      .unwrap_or_else(|| {
        (
          box_attachment(from, to.center(), ConnectorPointSet::Auto),
          box_attachment(to, from.center(), ConnectorPointSet::Auto),
        )
      })
  } else {
    (
      box_attachment(from, to.center(), begin),
      box_attachment(to, from.center(), end),
    )
  };
  let direction = finish - start;
  BoxTransition {
    center: start.midpoint(finish),
    angle: direction.atan2().to_degrees().rem_euclid(360.0),
    distance: direction.hypot(),
  }
}

pub(super) fn fit_box_transitions(
  node: &mut DiagramShapeNode,
  algorithm: &LayoutAlgorithm,
  sizes: &[(f32, f32)],
  frame: Rect,
  properties: &HashMap<String, HashMap<dgm::ConstraintValues, f32>>,
  has_diameter: bool,
  constraints: &[DiagramConstraint],
) -> bool {
  use dgm::{ConstraintRelationshipValues, ConstraintValues as C};

  let (pairs, remainder) = node.children.as_chunks::<2>();
  if !remainder.is_empty()
    || algorithm.span_angle.abs() != 360.0
    || !pairs.iter().all(|[shape, _]| is_cycle_box(shape))
  {
    return false;
  }
  let Some(layouts): Option<Vec<_>> = pairs
    .iter()
    .map(|[_, connector]| straight_sibling_transition(connector))
    .collect()
  else {
    return false;
  };
  let canvas = &properties[""];
  let Some(cycle) = fit_box_cycle(
    frame,
    algorithm,
    sizes.iter().step_by(2).copied(),
    pairs.len(),
    canvas[&C::SiblingSpacing],
    authored_diameter(canvas, has_diameter),
  ) else {
    return false;
  };
  let neighbors = cycle.boxes.iter().zip(cycle.boxes.iter().cycle().skip(1));
  let mut transitions: Vec<_> = layouts
    .into_iter()
    .zip(neighbors)
    .map(|(layout, (&from, &to))| {
      box_transition(layout, from, to, cycle.origin, algorithm.span_angle > 0.0)
    })
    .collect();

  for constraint in constraints.iter().filter(|c| {
    c.target == C::ConnectionDistance
      && c.reference == C::None
      && !c.has_value
      && c.relationship == Some(ConstraintRelationshipValues::Child)
      && c.operator == Some(dgm::BoolOperatorValues::Equal)
  }) {
    let applies = |connector: &DiagramShapeNode| {
      (constraint.for_name.is_empty() || constraint.for_name == connector.internal_name)
        && constraint.point_type.is_none_or(|point_type| {
          diagram_element_type_matches(connector.data_node_type, point_type)
        })
    };
    // The constraint equalizes uncropped lengths. Each connector retains its
    // own attachment midpoint and applies its own padding afterward.
    if let Some(shortest) = pairs
      .iter()
      .zip(&transitions)
      .filter(|([_, connector], _)| applies(connector))
      .map(|(_, transition)| transition.distance)
      .reduce(f64::min)
    {
      for ([_, connector], transition) in pairs.iter().zip(&mut transitions) {
        if applies(connector) {
          transition.distance = shortest;
        }
      }
    }
  }

  let angles = cycle_angles(algorithm, pairs.len());
  let (pairs, _) = node.children.as_chunks_mut::<2>();
  for ((([shape, connector], bounds), transition), (angle, &size)) in pairs
    .iter_mut()
    .zip(cycle.boxes)
    .zip(transitions)
    .zip(angles.zip(sizes.iter().skip(1).step_by(2)))
  {
    place_box(shape, bounds);
    shape.size_constraints_applied = true;
    if algorithm.rotation_path_along_path {
      shape.shape_rotation_deg = angle as f32;
    }
    connector.size_constraints_applied = true;
    if let Some(index) = connector_label_index(connector)
      && let Some(font) = properties
        .get(&connector.children[index].internal_name)
        .and_then(|p| p.get(&C::PrimaryFontSize))
        .copied()
        .filter(|font| *font > 0.0)
    {
      connector.children[index].font_size_pt = Some(font);
    }
    place_connector(
      connector,
      transition.center.to_vec2(),
      size,
      cycle.scale,
      transition.angle,
      RadialConnector::Fitted {
        label_scale: 1.0,
        connection_distance: transition.distance as f32,
      },
    );
  }
  true
}

fn diameter_bound(frame: Size, count: usize, start: f64, span: f64) -> f64 {
  match count {
    0 | 1 => 2.0 * (frame.width + frame.height),
    2 => frame.width + frame.height,
    _ => {
      let end = start + span;
      let mut arc = Rect::from_points(direction(start).to_point(), direction(end).to_point());
      for quadrant in 0..4 {
        let angle = 90.0 * f64::from(quadrant);
        if (angle - start.min(end)).rem_euclid(360.0) <= span.abs() {
          arc = arc.union_pt(direction(angle).to_point());
        }
      }
      2.0 * (frame.width / arc.width()).min(frame.height / arc.height())
    }
  }
}

fn authored_diameter(
  properties: &HashMap<dgm::ConstraintValues, f32>,
  has_diameter: bool,
) -> Option<f64> {
  properties
    .get(&dgm::ConstraintValues::Diameter)
    .copied()
    .filter(|d| has_diameter && *d > 0.0)
    .map(f64::from)
}

fn place_shape(child: &mut DiagramShapeNode, center: Vec2, size: (f32, f32), scale: f64) {
  child.width = size.0 * scale as f32;
  child.height = size.1 * scale as f32;
  child.x = center.x as f32 - child.width / 2.0;
  child.y = center.y as f32 - child.height / 2.0;
}

fn place_connector(
  node: &mut DiagramShapeNode,
  midpoint: Vec2,
  size: (f32, f32),
  scale: f64,
  angle: f64,
  connector: RadialConnector,
) {
  place_shape(node, midpoint, size, scale);
  node.connector_angle_deg = angle as f32;
  node.shape_rotation_deg = node.connector_angle_deg;
  node.radial_connector = Some(connector);
}

struct CompositeSlot {
  frame: Size,
  nominal: Size,
  customized: Rect,
}

impl CompositeSlot {
  fn measure(
    group: &DiagramShapeNode,
    (width, height): (f32, f32),
    constraints: &[DiagramConstraint],
    rules: &[DiagramRule],
  ) -> Option<Self> {
    let algorithm = group.algorithms.iter().rev().find(|algorithm| {
      algorithm.kind == dgm::AlgorithmValues::Composite && algorithm.aspect_ratio.is_none()
    })?;
    if group.has_geometry
      || group.children.is_empty()
      || group
        .children
        .iter()
        .any(|child| !child.children.is_empty())
      || width <= 0.0
      || height <= 0.0
    {
      return None;
    }
    let mut probe = group.clone();
    probe.width = width;
    // Width-relative circles can be taller than the provisional cycle slot.
    // Let their authored dimensions resolve before fitting the whole orbit.
    probe.height = height.max(width);
    probe.composite_anchor_scale = Some(1.0);
    composite::scale_move_with_labels(&mut probe);
    let mut inherited = constraints.to_vec();
    inherited.extend_from_slice(&group.constraints);
    composite_layout_tree(&mut probe, algorithm.clone(), &inherited, rules, None);
    let mut slots = probe.children.iter().map(|child| {
      let size = Size::new(child.width.into(), child.height.into());
      let rect = Rect::from_origin_size(Point::new(child.x.into(), child.y.into()), size);
      let (sx, sy) = child.custom_scale;
      let adjusted = Rect::from_center_size(
        rect.center(),
        Size::new(size.width * f64::from(sx), size.height * f64::from(sy)),
      );
      (rect, adjusted)
    });
    let (first, adjusted) = slots.next()?;
    let (nominal, customized) = slots.fold((first, adjusted), |(bounds, expanded), (a, b)| {
      (bounds.union(a), expanded.union(b))
    });
    (nominal.width() > 0.0 && nominal.height() > 0.0).then_some(Self {
      frame: Size::new(width.into(), probe.height.into()),
      nominal: nominal.size(),
      customized,
    })
  }

  fn place(self, group: &mut DiagramShapeNode, center: Point, scale: f64) {
    let origin = center - self.customized.center().to_vec2() * scale;
    place_box(group, Rect::from_origin_size(origin, self.frame * scale));
    group.composite_anchor_scale = Some(1.0);
    composite::scale_move_with_labels(group);
  }
}

fn has_named_group_spoke(
  center: &DiagramShapeNode,
  group: &DiagramShapeNode,
  connector: &DiagramShapeNode,
) -> bool {
  let has_ellipse = |node: &DiagramShapeNode, name: Option<&str>| {
    node
      .children
      .iter()
      .any(|child| Some(child.internal_name.as_str()) == name && is_ellipse(child))
  };
  is_automatic_straight_connector(connector, dgm::ElementValues::ParentTransition)
    && connector.algorithms.iter().any(|algorithm| {
      algorithm.kind == dgm::AlgorithmValues::Connector
        && algorithm.connector_dimension == Some(dgm::ConnectorDimensionValues::OneDimension)
        && has_ellipse(center, algorithm.connector_source_node.as_deref())
        && has_ellipse(group, algorithm.connector_destination_node.as_deref())
    })
}

pub(super) fn fit_grouped_spokes(
  node: &mut DiagramShapeNode,
  algorithm: &LayoutAlgorithm,
  size: impl Fn(&DiagramShapeNode) -> (f32, f32),
  properties: &HashMap<dgm::ConstraintValues, f32>,
  has_diameter: bool,
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
) -> bool {
  use dgm::ConstraintValues as C;
  let [center, ring @ ..] = node.children.as_slice() else {
    return false;
  };
  let (pairs, remaining) = ring.as_chunks::<2>();
  if pairs.is_empty()
    || !remaining.is_empty()
    || algorithm.rotation_path_along_path
    || node.width <= 0.0
    || node.height <= 0.0
    || !pairs.iter().all(|pair| {
      let group = usize::from(pair[0].is_connector);
      has_named_group_spoke(center, &pair[group], &pair[1 - group])
    })
  {
    return false;
  }
  let measure = |group| CompositeSlot::measure(group, size(group), constraints, rules);
  let Some(center_slot) = measure(center) else {
    return false;
  };
  let Some(satellites) = pairs
    .iter()
    .map(|pair| measure(&pair[usize::from(pair[0].is_connector)]))
    .collect::<Option<Vec<_>>>()
  else {
    return false;
  };
  let closed = closes_cycle(algorithm);
  let spacing = |key| f64::from(properties.get(&key).copied().unwrap_or_default());
  let slots: Vec<_> = cycle_angles(algorithm, pairs.len())
    .zip(&satellites)
    .map(|(angle, slot)| (direction(angle), slot.nominal))
    .collect();
  let mut minimum = box_neighbor_diameter(&slots, spacing(C::SiblingSpacing), closed);
  for &(ray, satellite) in &slots {
    let clearance =
      box_edge(center_slot.nominal, ray) + spacing(C::Spacing) + box_edge(satellite, ray);
    minimum = minimum.max(2.0 * clearance);
  }
  let frame = Size::new(node.width.into(), node.height.into());
  let cap = authored_diameter(properties, has_diameter);
  let upper = diameter_bound(
    frame,
    slots.len() - usize::from(!closed),
    algorithm.start_angle.into(),
    algorithm.span_angle.into(),
  )
  .min(cap.unwrap_or(f64::INFINITY));
  let fits = |scale, diameter| {
    let span = box_orbit_bounds(center_slot.nominal, &slots, scale, diameter);
    span.width() <= frame.width && span.height() <= frame.height
  };
  let Some((scale, diameter)) = cap
    .filter(|&diameter| diameter >= minimum && fits(1.0, diameter))
    .map(|diameter| (1.0, diameter))
    .or_else(|| fit_orbit(1.0, upper, minimum, fits))
  else {
    return false;
  };
  // Fit the untweaked groups first. Center the tweaked composite bounds
  // around the same orbit before applying the authored position offsets.
  let customized: Vec<_> = slots
    .iter()
    .zip(&satellites)
    .map(|(&(ray, _), slot)| (ray, slot.customized.size()))
    .collect();
  let bounds = box_orbit_bounds(center_slot.customized.size(), &customized, scale, diameter);
  let origin = Point::ORIGIN + frame.to_vec2() / 2.0 - bounds.center().to_vec2();
  let (center, ring) = node
    .children
    .split_first_mut()
    .expect("first node is the center");
  center_slot.place(center, origin, scale);
  let (pairs, _) = ring.as_chunks_mut::<2>();
  for (([first, second], slot), (ray, _)) in pairs.iter_mut().zip(satellites).zip(slots) {
    let (group, connector) = if first.is_connector {
      (second, first)
    } else {
      (first, second)
    };
    slot.place(group, origin + ray * (diameter / 2.0), scale);
    place_shape(
      connector,
      (origin + ray * (diameter / 4.0)).to_vec2(),
      size(connector),
      scale,
    );
    connector.radial_connector = Some(RadialConnector::BetweenGroups);
  }
  true
}

pub(super) fn attach_grouped_spokes(node: &mut DiagramShapeNode, x: f32, y: f32) {
  let Some((center, ring)) = node.children.split_first_mut() else {
    return;
  };
  let (pairs, _) = ring.as_chunks_mut::<2>();
  if !pairs.first().is_some_and(|pair| {
    pair
      .iter()
      .any(|child| matches!(child.radial_connector, Some(RadialConnector::BetweenGroups)))
  }) {
    return;
  }
  // Names are local to each group. A customized satellite can move past its
  // neighbors, so distance from the old connector cannot identify its owner.
  let bounds = |group: &DiagramShapeNode, name: Option<&str>| {
    let child = group
      .children
      .iter()
      .find(|child| Some(child.internal_name.as_str()) == name)?;
    Some((
      DiagramNamedBounds::at(child, x + group.x, y + group.y),
      shape_rotation_degrees(child),
    ))
  };
  for [first, second] in pairs {
    let (group, connector) = if first.is_connector {
      (second, first)
    } else {
      (first, second)
    };
    let (Some((from, _)), Some((to, rotation))) = (
      bounds(center, connector.connector_source_node.as_deref()),
      bounds(group, connector.connector_destination_node.as_deref()),
    ) else {
      continue;
    };
    let shortest = connector.connector_route_shortest_distance;
    let start = diagram_bounds_attachment(
      &from,
      connector.connector_begin_points.as_deref(),
      diagram_bounds_center(&to),
      shortest,
    );
    // The spoke leaves the source site's layout box and stops at the
    // destination ellipse. The source can paint an independent shape.
    let (source_x, source_y) = diagram_bounds_center(&from);
    let (end_x, end_y) = diagram_bounds_center(&to);
    let delta = Vec2::new((source_x - end_x).into(), (source_y - end_y).into());
    let distance = delta.hypot();
    let end = if distance > 0.0 {
      let ray = delta / distance;
      let inset = Ellipse::new((to.width, to.height), rotation.into()).edge(ray);
      (
        end_x + (ray.x * inset) as f32,
        end_y + (ray.y * inset) as f32,
      )
    } else {
      (end_x, end_y)
    };
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    connector.width = dx.hypot(dy);
    connector.x = start.0 - x + (dx - connector.width) * 0.5;
    connector.y = start.1 - y + (dy - connector.height) * 0.5;
    connector.connector_angle_deg = dy.atan2(dx).to_degrees();
    connector.connector_start_override =
      Some((start.0 - x - connector.x, start.1 - y - connector.y));
    connector.connector_end_override = Some((end.0 - x - connector.x, end.1 - y - connector.y));
  }
}

pub(super) fn fit_radial_ellipses(
  node: &mut DiagramShapeNode,
  algorithm: &LayoutAlgorithm,
  sizes: &[(f32, f32)],
  properties: &HashMap<dgm::ConstraintValues, f32>,
  has_diameter: bool,
) -> bool {
  if node.width <= 0.0 || node.height <= 0.0 || sizes.iter().any(|&(w, h)| w <= 0.0 || h <= 0.0) {
    return false;
  }
  let orbit = Orbit::from_nodes(node, algorithm, sizes, properties, false);
  let Some((scale, diameter)) =
    orbit.fit_cycle(algorithm, authored_diameter(properties, has_diameter), 1.0)
  else {
    return false;
  };
  let canvas = Vec2::new(node.width.into(), node.height.into());
  let origin = canvas / 2.0 - orbit.bounds(scale, diameter).center().to_vec2();
  place_shape(&mut node.children[0], origin, sizes[0], scale);
  for ((spoke, child), &size) in orbit
    .spokes
    .iter()
    .zip(&mut node.children[1..])
    .zip(&sizes[1..])
  {
    place_shape(child, origin + spoke.ray * (diameter / 2.0), size, scale);
    child.shape_rotation_deg = spoke.ellipse.rotation as f32;
  }
  true
}

pub(super) fn fit_radial_spokes(
  node: &mut DiagramShapeNode,
  algorithm: &LayoutAlgorithm,
  sizes: &[(f32, f32)],
  properties: &HashMap<dgm::ConstraintValues, f32>,
  has_diameter: bool,
  label_scale: f32,
) -> bool {
  if node.width <= 0.0
    || node.height <= 0.0
    || label_scale <= 0.0
    || sizes.iter().any(|&(w, h)| w <= 0.0 || h <= 0.0)
  {
    return false;
  }
  let orbit = Orbit::from_nodes(node, algorithm, sizes, properties, true);
  let Some((scale, diameter)) = orbit.fit_cycle(
    algorithm,
    authored_diameter(properties, has_diameter),
    label_scale,
  ) else {
    return false;
  };
  let origin = orbit.frame.to_vec2() / 2.0 - orbit.bounds(scale, diameter).center().to_vec2();
  place_shape(&mut node.children[0], origin, sizes[0], scale);
  let (pairs, _) = node.children[1..].as_chunks_mut::<2>();
  let (slots, _) = sizes[1..].as_chunks::<2>();
  for ((spoke, [connector, shape]), &[slot, shape_size]) in
    orbit.spokes.iter().zip(pairs).zip(slots)
  {
    place_shape(
      shape,
      origin + spoke.ray * (diameter / 2.0),
      shape_size,
      scale,
    );
    shape.shape_rotation_deg = spoke.ellipse.rotation as f32;
    let gap = diameter / 2.0 - (spoke.center_edge + spoke.satellite_edge) * scale;
    let midpoint = origin + spoke.ray * (spoke.center_edge * scale + gap / 2.0);
    place_connector(
      connector,
      midpoint,
      slot,
      scale,
      spoke.angle - 90.0,
      RadialConnector::Fitted {
        label_scale,
        connection_distance: gap as f32,
      },
    );
  }
  true
}

pub(super) fn fit_cycle_transitions(
  node: &mut DiagramShapeNode,
  algorithm: &LayoutAlgorithm,
  sizes: &[(f32, f32)],
  properties: &HashMap<dgm::ConstraintValues, f32>,
  has_diameter: bool,
) -> bool {
  let (pairs, remainder) = node.children.as_chunks::<2>();
  if node.width <= 0.0
    || node.height <= 0.0
    || pairs.len() < 3
    || !remainder.is_empty()
    || algorithm.span_angle.abs() != 360.0
    || sizes.iter().any(|&(w, h)| w <= 0.0 || h <= 0.0)
    || !pairs.iter().all(|[shape, connector]| {
      shape.draws_geometry()
        && !shape.is_connector
        && is_ellipse(shape)
        && is_automatic_straight_connector(connector, dgm::ElementValues::SiblingTransition)
    })
  {
    return false;
  }
  let orbit = Orbit::from_nodes(node, algorithm, sizes, properties, true);
  let Some((scale, diameter)) =
    orbit.fit_cycle(algorithm, authored_diameter(properties, has_diameter), 1.0)
  else {
    return false;
  };
  let origin = orbit.frame.to_vec2() / 2.0 - orbit.bounds(scale, diameter).center().to_vec2();
  let (pairs, _) = node.children.as_chunks_mut::<2>();
  let (slots, _) = sizes.as_chunks::<2>();
  let neighbors = orbit.spokes.iter().zip(orbit.spokes.iter().cycle().skip(1));
  for (((from, to), [shape, connector]), &[shape_size, connector_size]) in
    neighbors.zip(pairs).zip(slots)
  {
    let center = origin + from.ray * (diameter / 2.0);
    place_shape(shape, center, shape_size, scale);
    shape.shape_rotation_deg = from.ellipse.rotation as f32;
    let chord = (to.ray - from.ray) * (diameter / 2.0);
    let distance = chord.hypot();
    let direction = chord / distance;
    let start = from.ellipse.edge(direction) * scale;
    let end = to.ellipse.edge(direction) * scale;
    let gap = distance - start - end;
    let midpoint = center + direction * (start + gap / 2.0);
    place_connector(
      connector,
      midpoint,
      connector_size,
      scale,
      direction.atan2().to_degrees(),
      RadialConnector::Fitted {
        label_scale: 1.0,
        connection_distance: gap as f32,
      },
    );
  }
  true
}
