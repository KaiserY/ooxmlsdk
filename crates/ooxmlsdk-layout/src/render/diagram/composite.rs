use std::collections::HashMap;

use super::{DiagramShapeNode, dgm, layout_property_value};
use dgm::ConstraintValues as C;

pub(super) type Properties = HashMap<String, HashMap<C, f32>>;

pub(super) fn fit_aspect(width: f32, height: f32, ratio: Option<f32>) -> (f32, f32) {
  match ratio.filter(|ratio| ratio.is_finite() && *ratio > 0.0) {
    Some(ratio) => (width.min(height * ratio), height.min(width / ratio)),
    None => (width, height),
  }
}

pub(super) fn child_aspect(child: &DiagramShapeNode) -> Option<f32> {
  child
    .algorithms
    .iter()
    .rev()
    .find(|algorithm| algorithm.kind == dgm::AlgorithmValues::Composite)?
    .aspect_ratio
}

pub(super) fn properties(node: &DiagramShapeNode, (width, height): (f32, f32)) -> Properties {
  let mut canvas = HashMap::from([
    (C::Width, width),
    (C::Height, height),
    (C::Left, 0.0),
    (C::Top, 0.0),
    (C::Right, width),
    (C::Bottom, height),
    (C::CenterHeight, width / 2.0),
    (C::CenterWidth, height / 2.0),
    (C::Diameter, width.min(height)),
  ]);
  canvas.extend(node.outer_user_values.iter().copied());
  let mut properties = HashMap::from([(String::new(), canvas)]);
  for child in &node.children {
    let width = if child.width > 0.0 {
      child.width
    } else {
      width
    };
    let height = if child.height > 0.0 {
      child.height
    } else {
      height
    };
    properties.insert(
      child.internal_name.clone(),
      HashMap::from([(C::Width, width), (C::Height, height)]),
    );
  }
  properties
}

pub(super) fn scale_to_fit(
  node: &DiagramShapeNode,
  properties: &Properties,
  (width, height): (f32, f32),
) -> f32 {
  const EMU_PT: f32 = 1.0 / 12_700.0;
  let mut scale: f32 = 1.0;
  for child in &node.children {
    let Some(slot) = properties.get(&child.internal_name) else {
      continue;
    };
    let (Some(w), Some(h)) = (
      layout_property_value(slot, C::Width),
      layout_property_value(slot, C::Height),
    ) else {
      continue;
    };
    // Compare the child's fitted extent with the physical frame. When it
    // overflows, the aspect-constrained canvas supplies the limit for that axis.
    let (w, h) = fit_aspect(w, h, child_aspect(child));
    if w - node.width > EMU_PT {
      scale = scale.min(width / w);
    }
    if h - node.height > EMU_PT {
      scale = scale.min(height / h);
    }
  }
  scale
}

/// A root composite with a free aspect fits the joint horizontal extent.
/// Scale the anchors along with the widths so overlap survives the fit.
pub(super) fn fit_occupied_width(node: &mut DiagramShapeNode) {
  let (left, right) = node.children.iter().fold(
    (f32::INFINITY, f32::NEG_INFINITY),
    |(left, right), child| {
      let inset = child.width * (1.0 - child.customized_slot_scale(true)) * 0.5;
      (
        left.min(child.x + inset),
        right.max(child.x + child.width - inset),
      )
    },
  );
  let width = right - left;
  if width.is_finite() && width > node.width && node.width >= 0.0 {
    let scale = node.width / width;
    for child in &mut node.children {
      child.x *= scale;
      child.width *= scale;
    }
  }
}

pub(super) fn rotated_size(width: f32, height: f32, degrees: f32) -> (f32, f32) {
  let angle = f64::from(degrees).rem_euclid(180.0);
  if angle == 0.0 || !angle.is_finite() || width <= 0.0 || height <= 0.0 {
    return (width, height);
  }
  if angle == 90.0 {
    return (height, width);
  }

  // Maximize the local rectangle's area under the two bounds of its rotated
  // extent. If a single bound is active, each side contributes half of it.
  let (sin, cos) = angle.to_radians().sin_cos();
  let (s, c) = (sin.abs(), cos.abs());
  let (w, h) = (f64::from(width), f64::from(height));
  let from_width = (w / (2.0 * c), w / (2.0 * s));
  let from_height = (h / (2.0 * s), h / (2.0 * c));
  let size = if from_width.0 * s + from_width.1 * c <= h * (1.0 + f64::EPSILON) {
    from_width
  } else if from_height.0 * c + from_height.1 * s <= w * (1.0 + f64::EPSILON) {
    from_height
  } else {
    let determinant = c * c - s * s;
    ((c * w - s * h) / determinant, (c * h - s * w) / determinant)
  };
  (size.0 as f32, size.1 as f32)
}
