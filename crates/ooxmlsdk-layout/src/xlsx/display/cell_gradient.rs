use kurbo::{Affine, Point, Vec2};

use crate::common;
use crate::model::common_point;
use crate::xlsx::styles::{CellGradientFill, CellGradientKind};

use super::{
  CellRect, XLSX_GRID_DOT_PT, cell_background_device_rect, clip_cell_rect,
  common_transform_from_affine,
};

pub(super) fn paint(
  fill: &CellGradientFill,
  cell: CellRect,
  page: CellRect,
  clip: CellRect,
  merged: bool,
  shear: Option<f32>,
) -> Option<(CellRect, common::Fill<'static>)> {
  let dot = XLSX_GRID_DOT_PT;
  // Excel begins an ordinary gradient one printer dot before its border
  // grid. The merged range uses the border grid directly. Both include the
  // final dot, as with the solid cell fills.
  let phase = if merged { 0.0 } else { dot };
  let mut bounds = cell_background_device_rect(cell, page);
  bounds.x_pt -= phase;
  bounds.y_pt -= phase;
  let inset = 4.0 * dot + phase;
  let paint_rect = clip_cell_rect(
    bounds,
    CellRect {
      x_pt: clip.x_pt - inset,
      y_pt: clip.y_pt - inset,
      width_pt: clip.width_pt + inset,
      height_pt: clip.height_pt + inset,
    },
  )?;

  let mut transform = Affine::translate((f64::from(bounds.x_pt), f64::from(bounds.y_pt)))
    * Affine::scale_non_uniform(f64::from(bounds.width_pt), f64::from(bounds.height_pt));
  if let Some(shear) = shear {
    let bottom = f64::from(cell.y_pt + cell.height_pt + 4.0 * dot);
    let shear = f64::from(shear);
    transform = Affine::new([1.0, 0.0, -shear, 1.0, bottom * shear, 0.0]) * transform;
  }
  let mut gradient = common::GradientFill {
    stops: fill.stops.to_vec(),
    ..common::GradientFill::default()
  };
  match fill.kind {
    CellGradientKind::Linear(degrees) => {
      let (dy, dx) = degrees.to_radians().sin_cos();
      // Excel angles describe a normal on the unit cell. Map the normal
      // through the inverse transpose so a 45 degree fill samples both
      // normalized axes equally, even for a wide or sheared cell.
      let [xx, yx, xy, yy, _, _] = transform.inverse().as_coeffs();
      let normal = Vec2::new(xx * dx + yx * dy, xy * dx + yy * dy);
      let half_span = (dx.abs() + dy.abs()) * 0.5;
      let extent = normal * (half_span / normal.hypot2());
      let center = transform * Point::new(0.5, 0.5);
      let point = |point: Point| common_point(point.x as f32, point.y as f32);
      gradient.line = Some((point(center - extent), point(center + extent)));
    }
    CellGradientKind::Path(fill_to) => {
      gradient.path = Some(common::GradientPath {
        kind: common::GradientPathKind::Rectangle,
        context: common::GradientPathContext::DrawingObject,
        fill_to,
        transform: common_transform_from_affine(transform),
        mirror_tile: false,
      });
    }
  }
  Some((paint_rect, common::Fill::Gradient(gradient)))
}
