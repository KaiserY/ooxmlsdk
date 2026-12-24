//! Word VML shadow casters retain their own fill, pen and projective transform.

use super::*;

fn set_geometry(path: &mut common::PathItem<'static>, outline: BezPath) {
  path.commands = common::drawingml_geometry::bez_path_commands(outline);
  path.points.clear();
  path.bounds = drawing_path_bounds(&path.commands).unwrap_or_default();
}

fn polygon(path: &BezPath) -> Option<Vec<kurbo::Point>> {
  let [
    kurbo::PathEl::MoveTo(start),
    edges @ ..,
    kurbo::PathEl::ClosePath,
  ] = path.elements()
  else {
    return None;
  };
  let mut points = vec![*start];
  for edge in edges {
    let kurbo::PathEl::LineTo(point) = edge else {
      return None;
    };
    if points.last() != Some(point) {
      points.push(*point);
    }
  }
  if points.last() == points.first() {
    points.pop();
  }
  (points.len() >= 3).then_some(points)
}

fn edges(points: &[kurbo::Point]) -> impl Iterator<Item = (kurbo::Point, kurbo::Point)> + '_ {
  points
    .iter()
    .copied()
    .zip(points.iter().copied().cycle().skip(1))
}

fn convex(points: &[kurbo::Point], direction: f64) -> bool {
  // A consistently turning closed polygon is simple and convex when its
  // edge direction visits the upper and lower half planes exactly once.
  let mut previous = points[0] - points[points.len() - 1];
  let upper = |v: kurbo::Vec2| v.y > 0.0 || (v.y == 0.0 && v.x >= 0.0);
  let mut crossings = 0;
  for (p, q) in edges(points) {
    let edge = q - p;
    if previous.cross(edge) * direction < -1e-9 {
      return false;
    }
    crossings += usize::from(upper(previous) != upper(edge));
    previous = edge;
  }
  direction != 0.0 && crossings == 2
}

fn translucent_polygon(face: &BezPath, pen: &common::Stroke<'_>) -> Option<BezPath> {
  let points = polygon(face)?;
  let area = face.area();
  if !convex(&points, area.signum()) || pen.resolved_dash().is_some() {
    return None;
  }
  let stroke = common::drawingml_stroke::kurbo_stroke_style(pen, 1.0);
  let outline = kurbo::stroke(face.iter(), &stroke, &kurbo::StrokeOpts::default(), 0.01);
  let mut loops = outline
    .elements()
    .split_inclusive(|el| matches!(el, kurbo::PathEl::ClosePath));
  let first = BezPath::from_vec(loops.next()?.to_vec());
  let second = BezPath::from_vec(loops.next()?.to_vec());
  if loops.next().is_some() {
    return None;
  }
  // Word fills the widened pen and two face contours in one nonzero fill.
  // A reversed face crosses zero winding at the centerline and leaves a
  // fine antialiased seam. A forward face paints continuously across it.
  let mut result = if first.area().abs() > second.area().abs() {
    first
  } else {
    second
  };
  if area < 0.0 {
    result.extend(face.iter());
    result.extend(face.iter());
  }
  Some(result)
}

fn obscured_polygon(shadow: &BezPath, original: &BezPath) -> Option<BezPath> {
  let clip = polygon(original)?;
  let mut intersection = polygon(shadow)?;
  let direction = original.area().signum();
  if !convex(&clip, direction) || !convex(&intersection, shadow.area().signum()) {
    return None;
  }
  // An obscured hollow caster paints only the part of its projected face
  // outside the original face. Clip the overlap against each convex edge,
  // then use it as a hole in the projected fill.
  for (a, b) in edges(&clip) {
    let input = std::mem::take(&mut intersection);
    for (p, q) in edges(&input) {
      let side = |x: kurbo::Point| (b - a).cross(x - a) * direction;
      let (p_side, q_side) = (side(p), side(q));
      if (p_side >= 0.0) != (q_side >= 0.0) {
        intersection.push(p.lerp(q, p_side / (p_side - q_side)));
      }
      if q_side >= 0.0 {
        intersection.push(q);
      }
    }
  }
  let mut result = shadow.clone();
  if let [first, rest @ ..] = intersection.as_slice()
    && rest.len() >= 2
  {
    result.move_to(*first);
    for point in rest {
      result.line_to(*point);
    }
    result.close_path();
  }
  Some(result)
}

pub(super) fn backdrop(
  items: &[PageItem],
  effects: &common::drawingml_image_effects::ImageEffectContainer,
  obscured: bool,
  projection: Option<&common::VmlShadowLayer>,
  bounds: common::Rect,
) -> Option<Vec<PageItem>> {
  use common::drawingml_image_effects::{ImageEffect, ImageEffectColorSpace};
  let backdrop = common::drawingml_image_effects::unchanged_foreground_backdrop(effects)?;
  let translation = common::drawingml_image_effects::simple_outer_shadow_translation(&backdrop)?;
  if translation.blur_radius_px != 0.0 {
    return None;
  }
  let dx = translation.offset_x_px * units::POINTS_PER_CSS_PIXEL;
  let dy = translation.offset_y_px * units::POINTS_PER_CSS_PIXEL;
  let color = translation.color;
  if let [PageItem::Image(image)] = items
    && projection.is_none()
    && image.clip_path.is_empty()
    && image::guess_format(&image.data).is_ok()
  {
    // A sharp picture shadow uses the source alpha at its original
    // resolution. The foreground retains its own compression and links.
    let data = common::drawingml_image_effects::apply(
      &image.data,
      image.content_type.as_deref(),
      &[
        ImageEffect::ColorReplacement(color.color),
        ImageEffect::AlphaModulateFixed(f32::from(color.alpha) / 255.0),
      ],
      ImageEffectColorSpace::SourceSamples,
    )?;
    let mut shadow = ImageItem::paint_bitmap(
      common_rect(
        image.x_pt + dx,
        image.y_pt + dy,
        image.width_pt,
        image.height_pt,
      ),
      data.into(),
      "image/png",
    );
    shadow.crop = image.crop;
    shadow.rotation_deg = image.rotation_deg;
    shadow.flip_horizontal = image.flip_horizontal;
    shadow.flip_vertical = image.flip_vertical;
    shadow.floating = image.floating;
    shadow.behind_text = image.behind_text;
    return Some(vec![PageItem::Image(shadow)]);
  }
  let color = common::Color {
    r: color.color.r,
    g: color.color.g,
    b: color.color.b,
    a: color.alpha,
  };
  let mut paths = Vec::<common::PathItem<'static>>::new();
  let has_geometric_fill = items.iter().any(|item| {
    matches!(item, PageItem::Path(path) if path.closed && !matches!(path.fill, common::Fill::None))
  });
  for item in items {
    if has_geometric_fill
      && (matches!(item, PageItem::Image(_))
        || matches!(item, PageItem::Path(path) if !path.closed && path.stroke.as_ref().is_some_and(|stroke| stroke.width.0 <= units::emu_to_points(16_384))))
    {
      // A VML image brush paints inside the retained geometric fill. That
      // geometry owns the shadow, independently of bitmap alpha and thin
      // internal face outlines, just as in native opaque/transparent controls.
      continue;
    }
    // Open VML arcs and lines cast their pen directly. Closing the path
    // would introduce a chord across the arc.
    if let PageItem::Path(path) = item
      && !path.closed
      && path.stroke.is_some()
      && matches!(path.fill, common::Fill::None)
    {
      paths.push((**path).clone());
    } else {
      collect_shape_shadow_silhouettes(into_common_page_item(item.clone()), &mut paths)?;
    }
  }
  if paths.is_empty() {
    return None;
  }
  for path in &mut paths {
    let filled = !matches!(path.fill, common::Fill::None);
    let caster = || BezPath::from_vec(common::drawingml_stroke::path_kurbo_elements(path));
    let original = (obscured && !filled).then(caster);
    if let Some(layer) = projection {
      // Word projects the page-space path around the frame, then realizes
      // the pen at its original point width. In homogeneous coordinates the
      // authored offset is in the numerator, so it scales with depth too.
      let (x, y) = (
        bounds.origin.x.0 + bounds.size.width.0 * (0.5 + layer.origin.0),
        bounds.origin.y.0 + bounds.size.height.0 * (0.5 + layer.origin.1),
      );
      let mut layer = *layer;
      let [px, py] = layer.perspective_per_pt();
      // The common paint step translates after division. Subtract the
      // offset times the denominator's linear part to compensate.
      layer.matrix[0] -= dx * px;
      layer.matrix[1] -= dx * py;
      layer.matrix[2] -= dy * px;
      layer.matrix[3] -= dy * py;
      let projected = layer.at(x, y, 0.0, 0.0).project_path(&caster())?;
      set_geometry(path, projected);
    }
    if let Some(original) = original {
      let original = Affine::translate((-f64::from(dx), -f64::from(dy))) * original;
      let shadow = BezPath::from_vec(common::drawingml_stroke::path_kurbo_elements(path));
      let cut = obscured_polygon(&shadow, &original)?;
      set_geometry(path, cut);
      path.fill = common::Fill::Solid(color);
      path.stroke = None;
      continue;
    }
    if filled {
      path.fill = common::Fill::Solid(color);
      // Office controls resolve this boundary at adjacent integer EMUs,
      // independently of print/screen density and for star/rect/triangle.
      // Obscured filled shadows exclude the outline at every width.
      if obscured
        || path
          .stroke
          .as_ref()
          .is_some_and(|stroke| stroke.width.0 <= units::emu_to_points(16_384))
      {
        path.stroke = None;
      }
    }
    if filled
      && color.a < u8::MAX
      && let Some(stroke) = path.stroke.as_ref()
      && let Some(outline) = translucent_polygon(
        &BezPath::from_vec(common::drawingml_stroke::path_kurbo_elements(path)),
        stroke,
      )
    {
      set_geometry(path, outline);
      path.stroke = None;
    }
    if let Some(stroke) = path.stroke.as_mut() {
      stroke.color = color;
      stroke.pattern = None;
      stroke.gradient = None;
    }
  }
  Some(translated_shadow_paths(paths, color, dx, dy))
}
