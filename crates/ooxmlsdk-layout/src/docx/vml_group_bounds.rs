//! Device enclosures of VML groups and pseudo-inline OfficeArt shapes.

use super::*;

pub(super) fn resolve(group: &v::Group, inlines: &[InlineItem]) -> Option<FloatingAlignmentExtent> {
  let style = vml_image_style(group.style.as_deref());
  let (width_pt, height_pt) = style.size_pt?;
  // A wholly absolute group locates its nominal content. Positioning either
  // axis by alignment or percentage makes the outer ink bounds own both axes.
  let uses_enclosure = style.horizontal_alignment.is_some()
    || style.vertical_alignment.is_some()
    || style.left_percent.is_some()
    || style.top_percent.is_some();
  if style.rotation_deg != 0.0
    || style.flip_horizontal
    || style.flip_vertical
    || style.relative_width_pct.is_some()
    || style.relative_height_pct.is_some()
    || !uses_enclosure
  {
    return None;
  }
  plain_path_group_extent(group, inlines, style, width_pt, height_pt).or_else(|| {
    let (InlineItem::Shape(frame), children) = inlines.split_last()? else {
      return None;
    };
    let ImagePlacement::Floating(root) = frame.placement else {
      return None;
    };
    let outsets = positioned_group_outsets(style, root, children, width_pt, height_pt)?;
    Some(group_extent(root, width_pt, height_pt, outsets))
  })
}

fn plain_path_group_extent(
  group: &v::Group,
  inlines: &[InlineItem],
  style: VmlImageStyle,
  width_pt: f32,
  height_pt: f32,
) -> Option<FloatingAlignmentExtent> {
  if !matches!(
    style.horizontal_alignment,
    None | Some(HorizontalImageAlignment::Center)
  ) || !matches!(
    style.vertical_alignment,
    None | Some(VerticalImageAlignment::Center)
  ) || (style.horizontal_alignment.is_none() && style.vertical_alignment.is_none())
  {
    return None;
  }
  let (frame, children) = inlines.split_last()?;
  let InlineItem::Shape(frame) = frame else {
    return None;
  };
  let ImagePlacement::Floating(root) = frame.placement else {
    return None;
  };
  if root.alignment_extent.is_some() || children.is_empty() {
    return None;
  }
  let types = vml_group_shape_types(group);
  let mut realized = children.iter();
  let mut bounds: Option<kurbo::Rect> = None;
  for choice in &group.group_choice {
    let source = match choice {
      v::GroupChoice::Shape(shape) => shape,
      v::GroupChoice::Shapetype(_) | v::GroupChoice::TextWrap(_) | v::GroupChoice::Lock(_) => {
        continue;
      }
      _ => return None,
    };
    let InlineItem::Shape(shape) = realized.next()? else {
      return None;
    };
    let ImagePlacement::Floating(placement) = shape.placement else {
      return None;
    };
    let InlineShapeGeometry::Path {
      paths,
      preset: None,
      ..
    } = &shape.geometry
    else {
      return None;
    };
    if shape.rotation_deg != 0.0
      || shape.flip_horizontal
      || shape.flip_vertical
      || shape.effects.is_some()
      || shape.static3d.is_some()
      || shape.text_warp.is_some()
      || shape.word_text_frame
      || !shape.text_box_blocks.is_empty()
      || shape.fill_image.is_some()
      || placement.alignment_extent.is_some()
      || placement.horizontal_alignment != root.horizontal_alignment
      || placement.vertical_alignment != root.vertical_alignment
      || shape.stroke_override.as_ref().is_some_and(|stroke| {
        !matches!(stroke.compound, None | Some(common::StrokeCompound::Single))
          || stroke.head_end.is_some()
          || stroke.tail_end.is_some()
      })
    {
      return None;
    }
    let pen = (shape.stroke?.width_pt / units::POINTS_PER_CSS_PIXEL).max(1.0);
    let inherited = vml_shape_type_for_reference(source, &types).and_then(vml_shapetype_stroke);
    let limit = vml_shape_stroke(source)
      .and_then(|stroke| stroke.miterlimit.as_deref())
      .or_else(|| inherited.and_then(|stroke| stroke.miterlimit.as_deref()))
      .and_then(|value| value.parse::<f32>().ok())
      .unwrap_or(8.0);
    if !limit.is_finite() || limit < 0.5 {
      return None;
    }
    let (x, y) = child_offset(shape, root, width_pt, height_pt);
    let transform = Affine::scale(1.0 / f64::from(units::POINTS_PER_CSS_PIXEL))
      * Affine::translate((
        f64::from(style.horizontal_offset_pt + x),
        f64::from(style.vertical_offset_pt + y),
      ));
    for path in paths {
      if !path.stroke || path.commands.is_empty() {
        return None;
      }
      if path
        .commands
        .iter()
        .any(|command| matches!(command, common::PathCommand::CubicTo { .. }))
      {
        return None;
      }
      let path = BezPath::from_vec(common::drawingml_geometry::mapped_path_elements(
        &path.commands,
        common::drawingml_geometry::kurbo_point,
      ));
      let measured = common::vml_path_bounds::stroked_bounds(&(transform * path), pen, limit)?;
      bounds = Some(bounds.map_or(measured, |bounds| bounds.union(measured)));
    }
  }
  if realized.next().is_some() {
    return None;
  }
  let bounds = bounds?;
  let grid = f64::from(units::POINTS_PER_CSS_PIXEL);
  let left = f64::from(style.horizontal_offset_pt);
  let top = f64::from(style.vertical_offset_pt);
  // The Word host compares the integral device bounds with the authored
  // rectangle, retaining only outward growth. Paint joins are independent.
  let outsets = [
    left - bounds.x0.floor() * grid,
    top - bounds.y0.floor() * grid,
    bounds.x1.ceil() * grid - left - f64::from(width_pt),
    bounds.y1.ceil() * grid - top - f64::from(height_pt),
  ]
  .map(|value| value.max(0.0) as f32);
  Some(group_extent(root, width_pt, height_pt, outsets))
}

// Absolute offsets, percentages and alignment address the outer OfficeArt
// enclosure. The authored offsets supply its 96-dpi measurement phase.
// A nested child's coordinates here are already in the root viewport.
fn positioned_group_outsets(
  style: VmlImageStyle,
  root: FloatingImagePlacement,
  children: &[InlineItem],
  width_pt: f32,
  height_pt: f32,
) -> Option<[f32; 4]> {
  let children = children.iter().map(|item| {
    let InlineItem::Shape(shape) = item else {
      return None;
    };
    let ImagePlacement::Floating(_) = shape.placement else {
      return None;
    };
    Some((shape, child_offset(shape, root, width_pt, height_pt)))
  });
  device_outsets(
    children,
    (style.horizontal_offset_pt, style.vertical_offset_pt),
    (width_pt, height_pt),
    style.absolute_position,
  )
}

/// A pseudo-inline OfficeArt freeform has a single child at the origin.
/// Its line frame must include the stroke and any controls outside the SPA.
pub(super) fn inline_shape_outsets(shape: &InlineShape) -> Option<[f32; 4]> {
  device_outsets(
    std::iter::once(Some((shape, (0.0, 0.0)))),
    (0.0, 0.0),
    (shape.width_pt, shape.height_pt),
    false,
  )
}

type PositionedShape<'a> = (&'a InlineShape, (f32, f32));

fn device_outsets<'a>(
  children: impl Iterator<Item = Option<PositionedShape<'a>>>,
  (origin_x, origin_y): (f32, f32),
  (width_pt, height_pt): (f32, f32),
  absolute_position: bool,
) -> Option<[f32; 4]> {
  let mut outsets = [0.0_f32; 4];
  for child in children {
    let (shape, (x, y)) = child?;
    if shape.rotation_deg != 0.0
      || shape.effects.is_some()
      || shape.static3d.is_some()
      || shape.flip_horizontal
      || shape.flip_vertical
      || shape.text_box_resizes_to_fit
      || shape.text_warp.is_some()
      || shape.fill_image.is_some()
      || (!matches!(shape.placement, ImagePlacement::Inline)
        && shape
          .stroke_override
          .as_ref()
          .is_some_and(|stroke| stroke.head_end.is_some() || stroke.tail_end.is_some()))
    {
      return None;
    }
    let pen = shape.stroke.map_or(0.0, |stroke| {
      stroke.width_pt.max(units::POINTS_PER_CSS_PIXEL)
    });
    let inline = matches!(shape.placement, ImagePlacement::Inline);
    let grid = f64::from(units::POINTS_PER_CSS_PIXEL);
    let transform = Affine::scale(1.0 / grid)
      * Affine::translate((f64::from(origin_x + x), f64::from(origin_y + y)));
    let mut include = |bounds: kurbo::Rect, stroked: bool| {
      let axis = |near: f64, far: f64| {
        let (near, far) = if stroked && inline {
          // A pseudo-inline path reserves the pixel containing the far
          // stroke edge even when it falls exactly on a device boundary.
          (near.floor(), far.floor() + 1.0)
        } else if stroked {
          (near.floor(), far.ceil())
        } else {
          let near = near.round();
          let far = far.round();
          // An unstroked inline group child occupies at least one device
          // pixel on each axis, even with both fill and stroke switched off.
          (
            near,
            if absolute_position {
              far
            } else {
              far.max(near + 1.0)
            },
          )
        };
        (near * grid, far * grid)
      };
      let (x0, x1) = axis(bounds.x0, bounds.x1);
      let (y0, y1) = axis(bounds.y0, bounds.y1);
      let left = f64::from(origin_x);
      let top = f64::from(origin_y);
      for (extent, candidate) in outsets.iter_mut().zip([
        left - x0,
        top - y0,
        x1 - left - f64::from(width_pt),
        y1 - top - f64::from(height_pt),
      ]) {
        *extent = extent.max(candidate as f32);
      }
    };
    // Curves and mitered joins can extend beyond the authored rectangle.
    if let InlineShapeGeometry::Path { paths, .. } = &shape.geometry {
      for path in paths {
        if inline
          && path
            .commands
            .iter()
            .all(|cmd| matches!(cmd, common::PathCommand::MoveTo(_)))
        {
          continue;
        }
        let path_geometry = BezPath::from_vec(common::drawingml_geometry::mapped_path_elements(
          &path.commands,
          common::drawingml_geometry::kurbo_point,
        ));
        let path_geometry = transform * path_geometry;
        let bounds = if path.stroke && pen > 0.0 {
          let limit = match shape
            .stroke_override
            .as_ref()
            .and_then(|stroke| stroke.join)
          {
            Some(common::StrokeJoin::Miter { limit: Some(limit) }) => limit,
            _ => 8.0,
          };
          common::vml_path_bounds::stroked_bounds(
            &path_geometry,
            pen / units::POINTS_PER_CSS_PIXEL,
            limit,
          )?
        } else {
          path_geometry.control_box()
        };
        include(bounds, path.stroke && pen > 0.0);
        if inline
          && path.stroke
          && let Some(stroke) = shape.stroke_override.as_deref()
          && let Some(markers) =
            common::drawingml_stroke::inline_marker_bounds(&path.commands, stroke)
        {
          include(transform.transform_rect_bbox(markers), true);
        }
      }
      continue;
    }
    if pen == 0.0 && !absolute_position {
      let rect = kurbo::Rect::new(
        0.0,
        0.0,
        f64::from(shape.width_pt),
        f64::from(shape.height_pt),
      );
      include(transform.transform_rect_bbox(rect), false);
      continue;
    }
    let pen = (pen > 0.0).then_some(pen);
    let (left, right) = vml_device_axis_outsets(origin_x + x, shape.width_pt, pen);
    let (top, bottom) = vml_device_axis_outsets(origin_y + y, shape.height_pt, pen);
    for (extent, candidate) in outsets.iter_mut().zip([
      left - x,
      top - y,
      x + shape.width_pt + right - width_pt,
      y + shape.height_pt + bottom - height_pt,
    ]) {
      *extent = extent.max(candidate);
    }
  }
  Some(outsets)
}

fn group_extent(
  root: FloatingImagePlacement,
  width_pt: f32,
  height_pt: f32,
  outsets: [f32; 4],
) -> FloatingAlignmentExtent {
  FloatingAlignmentExtent {
    vml_child_resize: Default::default(),
    width_pt,
    height_pt,
    vml_auto_fit_resolved: false,
    wordprocessing_effect_extent_pt: None,
    vml_path_effect_extent_pt: Some(outsets),
    relative_width_to: root.relative_width_to,
    relative_width_pct: root.relative_width_pct,
    relative_height_to: root.relative_height_to,
    relative_height_pct: root.relative_height_pct,
  }
}

pub(super) fn apply_inline(group: &v::Group, inlines: &mut [InlineItem]) {
  let Some((InlineItem::Shape(frame), children)) = inlines.split_last_mut() else {
    return;
  };
  if frame.vml_group_flow_frame.is_none() || children.is_empty() {
    return;
  }
  let style = vml_image_style(group.style.as_deref());
  let Some((width, height)) = style.size_pt else {
    return;
  };
  if style.rotation_deg != 0.0 || style.flip_horizontal || style.flip_vertical {
    return;
  }
  let mut root = style.floating_placement();
  let origin = (root.horizontal_offset_pt, root.vertical_offset_pt);
  // The import passes already added a leading inset for groups with children
  // whose bounds cannot be reconstructed (e.g. arrowheads). Recover their
  // authored coordinates before measuring the complete plain-shape group.
  root.horizontal_offset_pt += frame.width_pt - width;
  root.vertical_offset_pt += frame.height_pt - height;
  let Some(outsets) = positioned_group_outsets(style, root, children, width, height) else {
    return;
  };
  let [left, top, right, bottom] = outsets;
  let extent = group_extent(root, width, height, outsets);
  frame.width_pt = width + left + right;
  frame.height_pt = height + top + bottom;
  apply(children, root, extent, origin);
}

fn child_offset(
  shape: &InlineShape,
  root: FloatingImagePlacement,
  width: f32,
  height: f32,
) -> (f32, f32) {
  let ImagePlacement::Floating(placement) = shape.placement else {
    unreachable!("validated floating VML group child");
  };
  if placement.alignment_extent.is_some() {
    return (
      placement.group_child_offset_x_pt,
      placement.group_child_offset_y_pt,
    );
  }
  (
    placement.horizontal_offset_pt
      - root.horizontal_offset_pt
      - vml_group_aligned_child_offset(root.horizontal_alignment, width, 0.0, shape.width_pt),
    placement.vertical_offset_pt
      - root.vertical_offset_pt
      - vml_group_aligned_vertical_child_offset(
        root.vertical_alignment,
        height,
        0.0,
        shape.height_pt,
      ),
  )
}

pub(super) fn apply(
  inlines: &mut [InlineItem],
  root: FloatingImagePlacement,
  extent: FloatingAlignmentExtent,
  origin: (f32, f32),
) {
  for item in inlines {
    let InlineItem::Shape(shape) = item else {
      unreachable!("validated plain VML group");
    };
    let (x, y) = child_offset(shape, root, extent.width_pt, extent.height_pt);
    if let ImagePlacement::Floating(placement) = &mut shape.placement {
      placement.alignment_extent = Some(FloatingAlignmentExtent {
        vml_child_resize: placement
          .alignment_extent
          .map(|child| child.vml_child_resize)
          .unwrap_or_default(),
        ..extent
      });
      placement.horizontal_offset_pt = origin.0;
      placement.vertical_offset_pt = origin.1;
      placement.group_child_offset_x_pt = x;
      placement.group_child_offset_y_pt = y;
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn inline_group_sizes_the_stroked_enclosure_before_percentage_layout() {
    let picture = w::Picture::from_bytes(br##"<w:pict xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
      xmlns:v="urn:schemas-microsoft-com:vml">
      <v:group style="width:72pt;height:36pt;mso-width-percent:500;mso-width-relative:margin" coordsize="1440,720">
        <v:shape style="position:absolute;left:0;top:0;width:1440;height:0" coordsize="21600,21600"
          path="m,l21600,21600e" filled="f" strokeweight="3pt"/>
        <v:group style="position:absolute;left:720;top:360;width:720;height:360" coordsize="720,360">
          <v:shape style="position:absolute;left:0;top:360;width:720;height:0" coordsize="21600,21600"
            path="m,l21600,21600e" filled="f" strokeweight="6pt"/>
        </v:group>
      </v:group></w:pict>"##).unwrap();
    let w::PictureChoice::Group(group) = &picture.picture_choice[0] else {
      unreachable!()
    };
    let mut items = Vec::new();
    push_pict_shapes_impl(&picture, &mut items, &ImageCatalog::default());
    items.push(InlineItem::Shape(vml_inline_group_frame(group).unwrap()));
    finish_vml_picture_group(&picture, &mut items, 0);
    let [
      InlineItem::Shape(first),
      InlineItem::Shape(nested),
      InlineItem::Shape(frame),
    ] = &items[..]
    else {
      panic!("expected two connectors and their inline flow frame");
    };
    assert_eq!((frame.width_pt, frame.height_pt), (76.5, 40.5));
    assert_eq!(
      frame.vml_group_flow_frame.unwrap().width,
      Some((HorizontalImageReference::Margin, 0.5))
    );
    for (child, offset) in [(first, (0.0, 0.0)), (nested, (36.0, 36.0))] {
      let ImagePlacement::Floating(placement) = child.placement else {
        unreachable!()
      };
      let extent = placement.alignment_extent.unwrap();
      assert_eq!(extent.vml_path_effect_extent_pt, Some([1.5, 1.5, 3.0, 3.0]));
      assert_eq!(
        (
          placement.group_child_offset_x_pt,
          placement.group_child_offset_y_pt
        ),
        offset
      );
    }
  }

  #[test]
  fn native_path_groups_keep_conservative_bounds_separate_from_painted_joins() {
    for (path, pen, expected) in [
      ("m0,0l5760,0,5760,4320,0,4320xe", 0.75, [0.75; 4]),
      ("m0,0l5760,0,5760,4320,0,4320xe", 2.0, [1.5; 4]),
      ("m0,0l5760,0,2880,4320xe", 0.75, [1.5, 0.75, 1.5, 0.75]),
      ("m0,0l5760,0,2880,4320xe", 2.0, [3.0, 1.5, 3.0, 1.5]),
      ("m0,0l5760,216,0,4320xe", 0.75, [0.75, 1.5, 1.5, 1.5]),
      ("m0,0l5760,216,0,4320xe", 2.0, [1.5, 2.25, 4.5, 3.0]),
    ] {
      for join in ["round", "miter", "bevel"] {
        let xml = format!(
          r#"<v:group xmlns:v="urn:schemas-microsoft-com:vml" xmlns:o="urn:schemas-microsoft-com:office:office" coordsize="5760,4320"
          style="position:absolute;width:720pt;height:540pt;mso-position-horizontal:center;mso-position-vertical:center">
          <o:lock v:ext="edit" aspectratio="t"/>
          <v:shape coordsize="5760,4320" style="position:absolute;width:5760;height:4320"
          path="{path}" strokeweight="{pen}pt"><v:stroke joinstyle="{join}" miterlimit="10"/></v:shape></v:group>"#
        );
        let group = v::Group::from_bytes(xml.as_bytes()).unwrap();
        let v::GroupChoice::Shape(source) = &group.group_choice[1] else {
          unreachable!()
        };
        let transform = VmlGroupTransform::from_group(&group).unwrap();
        let child_style = transform
          .child_anchor_style(group.style.as_deref(), source.style.as_deref())
          .unwrap();
        let child =
          vml_shape_shape_with_style(source, Some(&child_style), &ImageCatalog::default(), &[])
            .unwrap();
        let frame = vml_inline_group_frame(&group).unwrap();
        let mut items = vec![InlineItem::Shape(child), InlineItem::Shape(frame)];
        let extent = resolve(&group, &items).unwrap();
        assert_eq!(
          extent.vml_path_effect_extent_pt,
          Some(expected),
          "{path} pen{pen} {join}"
        );
        let InlineItem::Shape(frame) = &items[1] else {
          unreachable!()
        };
        let ImagePlacement::Floating(root) = frame.placement else {
          unreachable!()
        };
        apply(
          &mut items,
          root,
          extent,
          (root.horizontal_offset_pt, root.vertical_offset_pt),
        );
        for item in items {
          let InlineItem::Shape(shape) = item else {
            unreachable!()
          };
          let ImagePlacement::Floating(placement) = shape.placement else {
            unreachable!()
          };
          assert_eq!(placement.alignment_extent, Some(extent));
          assert_eq!(
            (
              placement.group_child_offset_x_pt,
              placement.group_child_offset_y_pt
            ),
            (0.0, 0.0)
          );
        }
      }
    }
  }
}
