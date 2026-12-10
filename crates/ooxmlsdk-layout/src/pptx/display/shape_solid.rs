//! A slide shape's extrudable paths define one physical region. The original
//! path list, including non-extrudable decoration, still paints its material.
use super::{
  PageItem, ShapeEffectRasterContext, a, common, projected_solid_target, shape_effect_image,
};
use common::{
  DisplayItem, Fill, PathCommand, PathItem, StrokeJoin, drawingml_3d, drawingml_geometry,
  drawingml_shape_raster, drawingml_stroke,
};
use kurbo::{BezPath, PathEl, PathSeg, Shape as _};
use linesweeper::{BinaryOp, FillRule, binary_op};

pub(super) struct CompoundFace {
  pub path: PathItem<'static>,
  pub pen_center: Option<PathItem<'static>>,
}

pub(super) fn roll_front_face(
  items: &mut [DisplayItem<'static>],
  frame: common::Rect,
  turn: kurbo::Affine,
  roll: f32,
) -> Option<common::Rect> {
  let [DisplayItem::Path(path)] = items else {
    return None;
  };
  if !path.closed
    || path
      .stroke
      .as_ref()
      .is_some_and(|stroke| stroke.gradient.is_some() || stroke.pattern.is_some())
    || !matches!(
      &path.fill,
      Fill::Solid(_) | Fill::Gradient(common::GradientFill { path: None, .. })
    )
  {
    return None;
  }
  if let Fill::Gradient(gradient) = &mut path.fill {
    let angle = gradient.angle_degrees.unwrap_or_default();
    let (start, end) = gradient.line.unwrap_or_else(|| {
      super::linear_gradient_line(
        gradient.definition_bounds.unwrap_or(path.bounds),
        angle,
        gradient.scaled,
      )
    });
    gradient.line = Some((
      drawingml_geometry::transform_point(start, turn),
      drawingml_geometry::transform_point(end, turn),
    ));
    gradient.angle_degrees = Some(angle + roll);
  }
  let rotated_bounds = |rect: common::Rect| {
    let bounds = kurbo::Rect::from_origin_size(
      (f64::from(rect.origin.x.0), f64::from(rect.origin.y.0)),
      (f64::from(rect.size.width.0), f64::from(rect.size.height.0)),
    );
    let b = drawingml_geometry::transform_rect_bounds(bounds, turn);
    super::common_rect(
      b.x0 as f32,
      b.y0 as f32,
      b.width() as f32,
      b.height() as f32,
    )
  };
  path.commands = drawingml_geometry::transform_commands(std::mem::take(&mut path.commands), turn);
  for point in &mut path.points {
    *point = drawingml_geometry::transform_point(*point, turn);
  }
  path.bounds = rotated_bounds(path.bounds);
  Some(rotated_bounds(frame))
}

/// A wireframe owns the solid perimeter and longitudinal edges even when
/// both 2-D paints are absent. Its bitmap contains no material texture.
pub(super) fn wireframe_image(
  items: &[DisplayItem<'static>],
  extrusion: &[bool],
  context: ShapeEffectRasterContext<'_>,
  scene: &a::Scene3DType,
  shape: &a::Shape3DType,
) -> Option<PageItem> {
  let [DisplayItem::Path(path)] = items else {
    return None;
  };
  if !path.closed
    || extrusion != [true]
    || path
      .commands
      .iter()
      .filter(|command| matches!(command, PathCommand::MoveTo(_)))
      .count()
      > 1
  {
    return None;
  }
  let mut source = path.clone();
  let (commands, bounds) = if let Some(pen) = &mut source.stroke {
    // GFX widens the physical source before submitting the black line list.
    // Its outline is continuous and mitered even for a dotted or round pen.
    pen.width.0 = pen.width.0.max(1.0);
    pen.join = Some(StrokeJoin::Miter { limit: Some(8.0) });
    pen.preset_dash = None;
    pen.dash = None;
    let filled = !matches!(source.fill, Fill::None);
    drawingml_stroke::closed_shape_pen_geometry(&source, filled)?
  } else {
    let perimeter = region_path(BezPath::from_vec(drawingml_stroke::path_kurbo_elements(
      path,
    )));
    (perimeter.commands, perimeter.bounds)
  };

  let frame = context.bounds;
  let density = context.fixed_output.pixels_per_point();
  let rotation = context.camera_shape_rotation_degrees;
  let camera = drawingml_3d::powerpoint_fixed_output_camera_projection(
    scene,
    rotation,
    frame.size.width.0,
    frame.size.height.0,
  );
  let (target, projection) = projected_solid_target(
    frame,
    bounds,
    None,
    camera,
    super::ProjectedSolidSource::Shape(rotation),
    shape,
    density,
  )?;
  let mapping = target.mapping;
  let geometry = drawingml_shape_raster::static_3d_shape_geometry_with_mapping(&commands, mapping)?;
  let model_surface = drawingml_3d::Static3dSurface {
    left_px: frame.origin.x.0 * mapping.scale_x + mapping.translate_x,
    top_px: frame.origin.y.0 * mapping.scale_y + mapping.translate_y,
    width_px: frame.size.width.0 * mapping.scale_x,
    height_px: frame.size.height.0 * mapping.scale_y,
  };
  let realization = drawingml_3d::TextSurfaceRealizationPlan::for_shape(
    &geometry,
    projection,
    shape,
    drawingml_3d::Static3dRenderOptions {
      extrusion_color: None,
      contour_color: None,
      pixels_per_point: density,
      model_surface: Some(model_surface),
    },
    density,
  );
  let physical = realization
    .and_then(|realization| geometry.realize_shape_mesh(&source, realization, density))
    .unwrap_or(geometry);
  let tiles = drawingml_3d::PictureTileGrid::powerpoint_mesh(
    target.printer_size,
    [mapping.width_px, mapping.height_px],
  );
  let mut image = image::RgbaImage::new(mapping.width_px, mapping.height_px);
  drawingml_3d::apply_plain_shape_wireframe(
    &mut image,
    &physical,
    projection,
    shape,
    model_surface,
    density,
    tiles.as_ref(),
  );
  shape_effect_image(
    &image,
    target.display_bounds,
    Vec::new(),
    "application/vnd.ooxmlsdk.powerpoint-static-3d+png",
  )
}

pub(super) fn compound_face(
  items: &[DisplayItem<'static>],
  extrusion: &[bool],
  beveled: bool,
) -> Option<CompoundFace> {
  if extrusion.is_empty() || extrusion.len() != items.len() {
    return None;
  }
  if let [DisplayItem::Path(path)] = items
    && path.closed
    && path
      .commands
      .iter()
      .filter(|command| matches!(command, PathCommand::MoveTo(_)))
      .count()
      <= 1
    && (!beveled
      || path.stroke.is_none()
      || path
        .commands
        .iter()
        .any(|p| matches!(p, PathCommand::CubicTo { .. })))
  {
    return None;
  }
  let mut fills = BezPath::new();
  let mut closed_pens: Vec<(&common::Stroke<'_>, BezPath)> = Vec::new();
  let mut pens = BezPath::new();
  for (item, allowed) in items.iter().zip(extrusion) {
    let DisplayItem::Path(path) = item else {
      return None;
    };
    if !allowed {
      continue;
    }
    let source = BezPath::from_vec(drawingml_stroke::path_kurbo_elements(path));
    if path.closed || !matches!(path.fill, Fill::None) {
      for subpath in source.subpaths() {
        fills.extend(subpath.iter().copied());
        if subpath.last() != Some(&kurbo::PathEl::ClosePath) {
          fills.close_path();
        }
      }
    }
    if let Some(stroke) = &path.stroke {
      if path.closed {
        if let Some((_, centers)) = closed_pens.iter_mut().find(|(pen, _)| *pen == stroke) {
          centers.extend(source);
        } else {
          closed_pens.push((stroke, source));
        }
      } else {
        pens.extend(drawingml_stroke::solid_path_pen(path, stroke)?);
      }
    }
  }
  let boundary = |path: &BezPath, rule| -> Option<BezPath> {
    Some(
      binary_op(path, &BezPath::new(), rule, BinaryOp::Union)
        .ok()?
        .into_contours()
        .flat_map(|c| c.path)
        .collect(),
    )
  };
  // The path collection cancels coincident contours before widening. At an
  // ordinary crossing the shared pen covers both arms, including the rim of a hole.
  let centered_bevel = beveled
    && closed_pens.len() == 1
    && pens.is_empty()
    && closed_pens[0].1.subpaths().nth(1).is_some()
    && uniform_pen_width(items, extrusion).is_some();
  let mut pen_center = None;
  for (stroke, centers) in closed_pens {
    let center = boundary(&centers, FillRule::EvenOdd)?;
    if center.is_empty() {
      continue;
    }
    let path = region_path(center);
    pens.extend(drawingml_stroke::solid_path_pen(&path, stroke)?);
    if centered_bevel {
      pen_center = Some(path);
    }
  }
  let fills = boundary(&fills, FillRule::EvenOdd)?;
  let geometry = binary_op(&fills, &pens, FillRule::NonZero, BinaryOp::Union)
    .ok()?
    .into_contours()
    .flat_map(|c| c.path)
    .collect();
  Some(CompoundFace {
    path: region_path(geometry),
    pen_center,
  })
}

/// The inset profile crosses the original centerline half a pen width inside
/// the perimeter. Decorations excluded from the mesh have no physical width.
pub(super) fn uniform_pen_width(
  items: &[DisplayItem<'_>],
  extrusion: &[bool],
) -> Option<common::Pt> {
  let mut paths = items
    .iter()
    .enumerate()
    .filter(|(index, _)| extrusion.get(*index).copied().unwrap_or(true))
    .map(|(_, item)| match item {
      DisplayItem::Path(path) => path.stroke.as_ref().map(|stroke| stroke.width),
      _ => None,
    });
  let width = paths.next()??;
  paths.all(|other| other == Some(width)).then_some(width)
}

/// The 3-D material brush fills and strokes a path offset outward by one
/// printer dot. The original path and pen still own the physical mesh.
pub(super) fn outset_material_path(path: &PathItem<'static>) -> Option<PathItem<'static>> {
  let mut outset = path.clone();
  if let Some(commands) = flatten_material_path(path) {
    outset.commands = commands;
  }
  let printer_dot = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
  outset.stroke.as_mut()?.width = common::Pt(2.0 * printer_dot);
  // The fill covers the outset region even when its paint is translucent.
  let filled = !matches!(path.fill, Fill::None);
  outset.commands =
    if let Some((commands, _)) = drawingml_stroke::closed_shape_pen_geometry(&outset, filled) {
      commands
    } else {
      // Widen the painted region around both the outer edge and its holes.
      compound_face(&[DisplayItem::Path(outset.clone())], &[true], false)?
        .path
        .commands
    };
  outset.points.clear();
  outset.stroke.clone_from(&path.stroke);
  Some(outset)
}

fn flatten_material_path(path: &PathItem<'_>) -> Option<Vec<PathCommand>> {
  let source = BezPath::from_vec(drawingml_stroke::path_kurbo_elements(path));
  if !source
    .elements()
    .iter()
    .any(|element| matches!(element, PathEl::QuadTo(..) | PathEl::CurveTo(..)))
  {
    return None;
  }
  // PowerPoint sends the same polygon to GDI+ for fill and stroke in both
  // Print and Screen. It offsets the chords after subdividing the authored
  // curves at 1/8 pt, independently of the mesh and texture pixel densities.
  let tolerance_pt = 0.125;
  let mut polygon = BezPath::new();
  for subpath in source.subpaths() {
    let Some(PathEl::MoveTo(start)) = subpath.first() else {
      continue;
    };
    polygon.move_to(*start);
    let closed = subpath.last() == Some(&PathEl::ClosePath);
    let elements = &subpath[..subpath.len() - usize::from(closed)];
    for segment in kurbo::segments(elements.iter().copied()) {
      let curve = match segment {
        PathSeg::Line(line) => {
          polygon.line_to(line.p1);
          continue;
        }
        PathSeg::Quad(quad) => quad.raise(),
        PathSeg::Cubic(cubic) => cubic,
      };
      let points = [curve.p0, curve.p1, curve.p2, curve.p3].map(|point| [point.x, point.y]);
      for parameter in common::drawingml_3d::flatten_cubic_profile_parameters(points, tolerance_pt)
        .into_iter()
        .skip(1)
      {
        let ([x, y], _) = common::drawingml_3d::sample_cubic_profile(points, f64::from(parameter));
        polygon.line_to((x, y));
      }
    }
    if closed {
      polygon.close_path();
    }
  }
  Some(drawingml_geometry::bez_path_commands(polygon))
}

/// A slide rotates the solid's model window, but fits an independent shadow
/// around the projected endpoints with page-aligned caps. The two ranges
/// differ for diagonal views; a quarter turn alone cannot distinguish them.
pub(super) fn projected_connector_shadow(
  path: &PathItem<'_>,
  rotation: kurbo::Affine,
  roll: f32,
  effects: &common::drawingml_image_effects::ImageEffectContainer,
) -> Option<(
  common::Rect,
  common::drawingml_image_effects::ImageEffectContainer,
)> {
  use common::drawingml_image_effects as fx;
  let page = drawingml_stroke::slide_connector_camera_bounds(path, rotation)?;
  let mut graph = effects.without_bitmap_allocation_guards();
  fx::rotate_container_with_shape(&mut graph, roll);
  fx::use_word_picture_shadow_profile(&mut graph);
  let shadow = fx::simple_outer_shadow_translation(&fx::unchanged_foreground_backdrop(&graph)?)?;
  let pt = crate::units::POINTS_PER_CSS_PIXEL;
  let radius = shadow.blur_radius_px * pt;
  Some((
    crate::model::common_rect(
      page.origin.x.0 + shadow.offset_x_px * pt - radius,
      page.origin.y.0 + shadow.offset_y_px * pt - radius,
      page.size.width.0 + 2.0 * radius,
      page.size.height.0 + 2.0 * radius,
    ),
    graph,
  ))
}

fn region_path(geometry: BezPath) -> PathItem<'static> {
  let b = geometry.bounding_box();
  PathItem {
    bounds: crate::model::common_rect(
      b.x0 as f32,
      b.y0 as f32,
      b.width() as f32,
      b.height() as f32,
    ),
    points: Vec::new(),
    commands: drawingml_geometry::bez_path_commands(geometry),
    closed: true,
    fill: Fill::Solid(common::Color {
      r: 0,
      g: 0,
      b: 0,
      a: 255,
    }),
    stroke: None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn overlapping_slide_paths_cancel_independently_of_winding_and_extrusion_flags() {
    let rectangle = |x, reverse| {
      let bounds = crate::model::common_rect(x, 0.0, 10.0, 10.0);
      let mut path = kurbo::Rect::new(f64::from(x), 0.0, f64::from(x) + 10.0, 10.0).to_path(0.1);
      if reverse {
        path = path.reverse_subpaths();
      }
      DisplayItem::Path(PathItem {
        bounds,
        points: Vec::new(),
        commands: drawingml_geometry::bez_path_commands(path),
        closed: true,
        fill: Fill::Solid(common::Color {
          r: 0,
          g: 0,
          b: 0,
          a: 255,
        }),
        stroke: None,
      })
    };
    let face = |items: [DisplayItem<'static>; 2], flags: [bool; 2]| {
      let shape = compound_face(&items, &flags, true).unwrap();
      BezPath::from_vec(drawingml_stroke::path_kurbo_elements(&shape.path))
    };
    for reversed in [true, false] {
      let items = [rectangle(0.0, false), rectangle(5.0, reversed)];
      let region = face(items.clone(), [true, true]);
      assert!(region.contains((2.0, 5.0).into()));
      assert!(!region.contains((7.0, 5.0).into()));
      assert!(region.contains((12.0, 5.0).into()));
      let single = face(items, [true, false]);
      assert!(single.contains((7.0, 5.0).into()));
      assert!(!single.contains((12.0, 5.0).into()));
      let empty = face(
        [rectangle(0.0, false), rectangle(0.0, reversed)],
        [true, true],
      );
      assert!(empty.is_empty());
    }
  }
}
