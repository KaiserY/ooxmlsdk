//! Generate a composite layout's circular connector from its diameter and attachment sites.

use super::{DiagramConnectorRoute, DiagramShapeNode, HashMap, a, dgm, drawingml_preset_data};
use dgm::ConstraintValues as C;
use kurbo::{Point, Vec2};

#[derive(Clone, Copy, Debug)]
pub(super) struct Dimensions {
  diameter: f32,
  stem: f32,
  head_height: f32,
  head_length: f32,
}

impl Dimensions {
  pub(super) fn from_properties(properties: &HashMap<C, f32>) -> Option<Self> {
    if properties
      .get(&C::Height)
      .is_some_and(|height| *height <= 0.0)
    {
      return None;
    }
    Self::from_lengths(|target| properties.get(&target).copied())
  }

  pub(super) fn from_lengths(get: impl Fn(C) -> Option<f32>) -> Option<Self> {
    let diameter = get(C::Diameter)?;
    let height = get(C::Height)?;
    (diameter.is_finite() && diameter != 0.0 && height.is_finite() && height >= 0.0).then(|| Self {
      diameter,
      stem: get(C::StemThickness).unwrap_or(0.6 * height).max(0.0),
      head_height: get(C::ArrowheadHeight).unwrap_or(height).max(0.0),
      head_length: get(C::ArrowheadWidth).unwrap_or(0.5 * height).max(0.0),
    })
  }

  pub(super) fn place(self, node: &mut DiagramShapeNode) {
    if !matches!(
      node.connector_route,
      DiagramConnectorRoute::Curve | DiagramConnectorRoute::LongCurve
    ) || node.preset_geometry.is_some()
      || node
        .shape_properties
        .as_deref()
        .is_some_and(|p| p.shape_properties_choice1.is_some())
    {
      return;
    }
    let (Some((sx, sy)), Some((ex, ey))) =
      (node.connector_start_override, node.connector_end_override)
    else {
      return;
    };
    let start = Point::new(f64::from(sx), f64::from(sy));
    let end = Point::new(f64::from(ex), f64::from(ey));
    let chord = end - start;
    let distance = chord.hypot();
    if distance <= f64::from(f32::EPSILON) {
      return;
    }
    let radius = distance.max(f64::from(self.diameter.abs())) / 2.0;
    let offset = (radius * radius - distance * distance * 0.25)
      .max(0.0)
      .sqrt();
    let side = f64::from(self.diameter.signum());
    let center = start.midpoint(end) + Vec2::new(-chord.y, chord.x) * (side * offset / distance);
    let mut turn = if node.connector_route == DiagramConnectorRoute::LongCurve {
      -side
    } else {
      side
    };
    let padding = |target, absolute| {
      // connDist is the distance between the selected sites, available only
      // after their neighbors have received their final positions.
      node
        .direct_constraints
        .iter()
        .rev()
        .find(|c| {
          c.target == target && c.reference == C::ConnectionDistance && c.for_name.is_empty()
        })
        .map_or(f64::from(absolute), |c| f64::from(c.factor) * distance)
        .max(0.0)
        / radius
    };
    let mut first = (start - center).atan2()
      + turn * padding(C::BeginningPadding, node.connector_beginning_padding);
    let mut last =
      (end - center).atan2() - turn * padding(C::EndPadding, node.connector_end_padding);
    let angle = |radians: f64| radians.to_degrees().rem_euclid(360.0);
    // The curved 2D body can be placed only after both named sites resolve.
    let Some(algorithm) = node
      .algorithms
      .iter()
      .rev()
      .find(|alg| alg.kind == dgm::AlgorithmValues::Connector)
    else {
      return;
    };
    node.connector_dimension = algorithm
      .connector_dimension
      .unwrap_or(dgm::ConnectorDimensionValues::TwoDimension);
    node.connector_end_arrow = algorithm.connector_end_arrow.unwrap_or(true);
    let line = node.connector_dimension == dgm::ConnectorDimensionValues::OneDimension;
    let has_head = node.connector_begin_arrow || node.connector_end_arrow;
    let stem = f64::from(self.stem);
    let head = f64::from(self.head_height);
    let (preset, width, guides) = if line || !has_head {
      if turn < 0.0 {
        std::mem::swap(&mut first, &mut last);
        std::mem::swap(
          &mut node.connector_begin_arrow,
          &mut node.connector_end_arrow,
        );
      }
      let mut guides = vec![angle(first), angle(last)];
      if line {
        (a::ShapeTypeValues::Arc, 2.0 * radius, guides)
      } else {
        let width = 2.0 * radius + stem * 0.5;
        guides.push(stem / width);
        (a::ShapeTypeValues::BlockArc, width, guides)
      }
    } else {
      let both = node.connector_begin_arrow && node.connector_end_arrow;
      if (node.connector_begin_arrow && !both) || (both && turn < 0.0) {
        std::mem::swap(&mut first, &mut last);
        turn = -turn;
      }
      // The head length is a chord, while the pads are distances along the
      // arc. PowerPoint's saved circularArrow guides keep that distinction.
      let head_length = f64::from(self.head_length);
      // A zero-width transition still draws the minimum 0.1 mm arrow.
      // The guides use that limit while the outer box retains its diameter.
      let minimum = if stem == 0.0 && head == 0.0 && head_length == 0.0 {
        0.1 * 72.0 / 25.4
      } else {
        0.0
      };
      let tip = 2.0 * (head_length.max(minimum) / (2.0 * radius)).min(1.0).asin();
      let preset = if both {
        first += turn * tip;
        a::ShapeTypeValues::LeftRightCircularArrow
      } else if turn < 0.0 {
        a::ShapeTypeValues::LeftCircularArrow
      } else {
        a::ShapeTypeValues::CircularArrow
      };
      let width = 2.0 * radius + head + stem * 0.5;
      (
        preset,
        width,
        vec![
          stem.max(minimum) / width,
          tip.to_degrees(),
          angle(last - turn * tip),
          angle(first),
          (head.max(minimum) - stem.max(minimum) * 0.5).max(0.0) / width,
        ],
      )
    };
    node.x += (center.x - width * 0.5) as f32;
    node.y += (center.y - width * 0.5) as f32;
    node.width = width as f32;
    node.height = width as f32;
    node.shape_rotation_deg = 0.0;
    node.preset_geometry = Some(Box::new(a::PresetGeometry {
      preset,
      adjust_value_list: Some(a::AdjustValueList {
        shape_guide: guides
          .into_iter()
          .enumerate()
          .filter_map(|(i, val)| drawingml_preset_data::normalized_adjustment(preset, i + 1, val))
          .collect(),
      }),
      ..Default::default()
    }));
  }
}
