use olecfsdk::doc::{
  DocOfficeArtColor, DocOfficeArtFill, DocOfficeArtLine, DocOfficeArtLineCompound,
  DocOfficeArtLineEnd, DocOfficeArtShapeRef, DocTextboxStoryRef, DocTextboxes, ShapeAnchor,
};
use olecfsdk::office_art::{OfficeArtRect, OfficeArtShapeFlags};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

use crate::{
  Result, common,
  model::{common_rgb, common_stroke_from_border},
  units,
};

use super::super::model::{
  Block, BorderStyle, FloatingImagePlacement, FloatingPaintOrder, HorizontalImageAlignment,
  HorizontalImageReference, ImagePlacement, ImageWrapMode, ImageWrapSide, InlineItem, InlineShape,
  InlineShapeGeometry, InlineShapeImageFillMode, RgbColor, TextBoxWritingMode,
  VerticalImageAlignment, VerticalImageReference, VmlTextBox,
};
use super::super::{DrawingMlGroupTransform, DrawingMlGroupXfrm};
use super::{StoryImporter, picture};

#[derive(Clone)]
pub(super) struct AnchoredDrawing {
  pub(super) cp: u32,
  item: InlineItem,
  contour: Option<super::super::layout::FrameBounds>,
}

// An unframed bitmap has a whole-pixel enclosure centred on the saved
// SPA rectangle. Word rounds the extent first, then the enclosure origin.
// Only the part outside the bitmap adds space to its alignment frame.
fn bitmap_alignment_outsets(offset: f32, extent: f32) -> (f32, f32) {
  let pixel = units::POINTS_PER_CSS_PIXEL * units::TWIPS_PER_POINT;
  let start = (offset * units::TWIPS_PER_POINT).round();
  let size = (extent * units::TWIPS_PER_POINT).round();
  let span = (size / pixel).round() * pixel;
  let origin = ((start + (size - span) * 0.5) / pixel + 0.5).floor() * pixel;
  (
    units::twips_to_points((start - origin).max(0.0)),
    units::twips_to_points((origin + span - start - size).max(0.0)),
  )
}

impl AnchoredDrawing {
  fn new(cp: u32, item: InlineItem) -> Self {
    Self {
      cp,
      item,
      contour: None,
    }
  }

  pub(super) fn item_for_paragraph(&self, in_table: bool) -> InlineItem {
    let mut item = self.item.clone();
    if in_table
      && let InlineItem::Image(image) = &mut item
      && let ImagePlacement::Floating(frame) = &mut image.placement
      && frame.alignment_extent.is_none()
      && image.rotation_deg == 0.0
    {
      // An aligned OfficeArt picture keeps the signed SPA edge remainders
      // on the offset axis as well. Unaligned offsets place the bitmap
      // directly, but its outline still excludes the table from that space.
      let aligned = frame.horizontal_alignment.is_some() || frame.vertical_alignment.is_some();
      let axis = |axis_aligned, offset, extent, start, end| {
        if aligned && start == 0.0 && end == 0.0 {
          bitmap_alignment_outsets(offset, extent)
        } else if axis_aligned || start <= 0.0 {
          (start, end)
        } else {
          super::super::vml_picture::office_art_picture_outsets(offset, extent, start)
        }
      };
      let (mut left, mut right) = axis(
        frame.horizontal_alignment.is_some(),
        frame.horizontal_offset_pt,
        image.width_pt,
        image.effect_left_pt,
        image.effect_right_pt,
      );
      let (mut top, mut bottom) = axis(
        frame.vertical_alignment.is_some(),
        frame.vertical_offset_pt,
        image.height_pt,
        image.effect_top_pt,
        image.effect_bottom_pt,
      );
      if aligned {
        (image.effect_left_pt, image.effect_right_pt) = (left, right);
        (image.effect_top_pt, image.effect_bottom_pt) = (top, bottom);
      }
      if matches!(
        image.contour_owned_wrap.unwrap_or(frame.wrap),
        ImageWrapMode::None | ImageWrapMode::Inline
      ) {
        return item;
      }
      // A Tight/Through contour can extend past the stroke. Keep its
      // envelope even if Largest cannot use the polygon for line breaking.
      if let Some(bounds) = self.contour {
        left = left.max(-bounds.x_pt);
        top = top.max(-bounds.y_pt);
        right = right.max(bounds.x_pt + bounds.width_pt - image.width_pt);
        bottom = bottom.max(bounds.y_pt + bounds.height_pt - image.height_pt);
      }
      frame.margin_left_pt += left;
      frame.margin_top_pt += top;
      frame.margin_right_pt += right;
      frame.margin_bottom_pt += bottom;
    }
    item
  }
}

pub(super) fn page_background(source: &DocTextboxes<'_>) -> Option<RgbColor> {
  // MS-ODRAW OfficeArtFSP.fBackground identifies the document background.
  // It has no text anchor. Dop2003.fDispBkSpSaved controls the print layout
  // view, but Word exports the color with either setting.
  let shape = source.shapes().iter().find(|shape| {
    shape
      .shape()
      .flags
      .contains(OfficeArtShapeFlags::BACKGROUND)
      && !shape.hidden()
  })?;
  match shape.fill() {
    DocOfficeArtFill::Solid(color) if shape.fill_opacity() == 1.0 => rgb(color),
    _ => None,
  }
}

pub(super) fn import(
  importer: &mut StoryImporter<'_>,
  source: &DocTextboxes<'_>,
) -> Result<Vec<AnchoredDrawing>> {
  let mut drawings = Vec::new();
  for &anchor in source.anchors() {
    let Some(shape) = anchor.shape() else {
      continue;
    };
    let cp = anchor.anchor_cp().value();
    // Word resolves cell alignment from the anchor even for a hidden shape.
    if shape.layout_in_cell() && !shape.pseudo_inline() && anchor.anchor_character() == Some(8) {
      let start = anchor.anchor_document().global_cp_range().start.value();
      importer.cell_floating_anchors.push(start + cp);
    }
    if shape.hidden() {
      continue;
    }
    let Some((width, height, mut placement)) = anchor_placement(shape, anchor.source()) else {
      continue;
    };
    let mut contour_wrap = None;
    let mut contour_bounds = None;
    if let ImagePlacement::Floating(frame) = &mut placement
      && matches!(frame.wrap, ImageWrapMode::Tight | ImageWrapMode::Through)
      && let Some(contour) = wrap_contour(shape, width, height, *frame)
    {
      contour_bounds =
        super::super::layout::floating_wrap_polygon_bounds(&contour, 0.0, 0.0, width, height);
      if super::super::layout::has_authored_wrap_contour(&contour) {
        // Let the contour own the exclusion once, including for a group.
        drawings.push(AnchoredDrawing::new(cp, InlineItem::Shape(contour)));
        contour_wrap = Some(frame.wrap);
        frame.wrap = ImageWrapMode::None;
      }
    }
    if shape.group_coordinates().is_some() {
      let placement =
        super::super::drawingml_group_child_placement(placement, Some((width, height)));
      let transform = DrawingMlGroupTransform::identity().within_legacy_locked_canvas();
      let children = import_group(
        importer,
        source,
        shape,
        (0.0, 0.0, width, height),
        placement,
        transform,
      )?;
      if matches!(placement, ImagePlacement::Inline) {
        // A pseudo-inline drawing canvas owns one character slot. Its
        // children share its origin and never advance the line separately.
        let mut host = super::super::chart_shape(width, height, 0.0, placement, None);
        host.canvas_children = Some(children);
        drawings.push(AnchoredDrawing::new(cp, InlineItem::Shape(host)));
        continue;
      }
      let (rotation, _, _) = shape_orientation(shape);
      drawings.extend(
        super::super::wordprocessing_group_items(children, None, rotation, placement)
          .into_iter()
          .map(|item| AnchoredDrawing::new(cp, item)),
      );
    } else if let Some(mut item) =
      import_shape(importer, source, shape, (width, height), placement)?
    {
      match &mut item {
        InlineItem::Image(image) => image.contour_owned_wrap = contour_wrap,
        InlineItem::Shape(shape) => shape.contour_owned_wrap = contour_wrap,
        _ => {}
      }
      drawings.push(AnchoredDrawing {
        cp,
        item,
        contour: contour_bounds,
      });
    }
  }
  drawings.sort_by_key(|drawing| drawing.cp);
  Ok(drawings)
}

fn wrap_contour(
  shape: DocOfficeArtShapeRef<'_>,
  width: f32,
  height: f32,
  placement: FloatingImagePlacement,
) -> Option<InlineShape> {
  let rotation = shape_orientation(shape).0;
  let points = if let Some(polygon) = shape.wrap_polygon().ok()? {
    let (left, top, extent_x, extent_y) = positive_rect(shape.geometry_bounds())?;
    (0..polygon.len())
      .filter_map(|index| polygon.point(index))
      .map(|(x, y)| {
        (
          (x as f32 - left) / extent_x * width,
          (y as f32 - top) / extent_y * height,
        )
      })
      .collect()
  } else if shape.shape_type() == 75 && rotation != 0.0 {
    // A rotated picture frame without pWrapPolygon still has four sloping
    // edges. Tight and Through follow those edges over each complete line.
    vec![(0.0, 0.0), (width, 0.0), (width, height), (0.0, height)]
  } else {
    return None;
  };
  let mut contour = super::super::plain_shape_frame(
    width,
    height,
    super::super::wrap_polygon_geometry(points)?,
    ImagePlacement::Floating(placement),
  );
  super::super::rotate_wrap_contour(&mut contour, rotation);
  Some(contour)
}

fn import_group(
  importer: &mut StoryImporter<'_>,
  source: &DocTextboxes<'_>,
  shape: DocOfficeArtShapeRef<'_>,
  (offset_x_pt, offset_y_pt, width_pt, height_pt): (f32, f32, f32, f32),
  placement: ImagePlacement,
  transform: DrawingMlGroupTransform,
) -> Result<Vec<InlineItem>> {
  let Some((child_offset_x, child_offset_y, child_width, child_height)) =
    shape.group_coordinates().and_then(positive_rect)
  else {
    return Ok(Vec::new());
  };
  let (rotation_deg, flip_horizontal, flip_vertical) = shape_orientation(shape);
  let transform = transform.child(DrawingMlGroupXfrm {
    rotation_deg,
    flip_horizontal,
    flip_vertical,
    offset_x_pt,
    offset_y_pt,
    width_pt,
    height_pt,
    child_offset_x,
    child_offset_y,
    child_width,
    child_height,
    ..DrawingMlGroupXfrm::default()
  });
  let mut items = Vec::new();
  for child in source.group_children(shape).filter(|child| !child.hidden()) {
    let Some(bounds) = child
      .child_anchor()
      .and_then(|rect| shape_rect(rect, child.shape_type()))
    else {
      continue;
    };
    if child.group_coordinates().is_some() {
      items.extend(import_group(
        importer, source, child, bounds, placement, transform,
      )?);
      continue;
    }

    let mut mapped = transform.map_rect(bounds, shape_orientation(child));
    // Word resolves the child edges in the group's final twip space.
    // Rounding the extent alone can move the opposite edge by one twip.
    if mapped.rotation_deg == 0.0 {
      let twips = |value: f32| (value * 20.0).round() / 20.0;
      let right = twips(mapped.x_pt + mapped.width_pt);
      let bottom = twips(mapped.y_pt + mapped.height_pt);
      mapped.x_pt = twips(mapped.x_pt);
      mapped.y_pt = twips(mapped.y_pt);
      mapped.width_pt = right - mapped.x_pt;
      mapped.height_pt = bottom - mapped.y_pt;
    }
    let mut child_placement = placement;
    if let ImagePlacement::Floating(placement) = &mut child_placement {
      placement.group_child_offset_x_pt = mapped.x_pt;
      placement.group_child_offset_y_pt = mapped.y_pt;
    }
    if let Some(mut item) = import_shape(
      importer,
      source,
      child,
      (mapped.width_pt, mapped.height_pt),
      child_placement,
    )? {
      match &mut item {
        InlineItem::Shape(shape) => {
          if matches!(placement, ImagePlacement::Inline) {
            shape.offset_x_pt += mapped.x_pt;
            shape.offset_y_pt += mapped.y_pt;
          }
          shape.rotation_deg = mapped.rotation_deg;
          shape.flip_horizontal = mapped.flip_horizontal;
          shape.flip_vertical = mapped.flip_vertical;
        }
        InlineItem::Image(image) => {
          if matches!(placement, ImagePlacement::Inline) {
            image.inline_offset_x_pt += mapped.x_pt;
            image.inline_offset_y_pt += mapped.y_pt;
          }
          image.rotation_deg = mapped.rotation_deg;
          image.flip_horizontal = mapped.flip_horizontal;
          image.flip_vertical = mapped.flip_vertical;
        }
        _ => {}
      }
      items.push(item);
    }
  }
  Ok(items)
}

fn shape_geometry(
  preset: &a::PresetGeometry,
  width: f32,
  height: f32,
) -> Option<InlineShapeGeometry> {
  use a::ShapeTypeValues as Shape;
  match preset.preset {
    Shape::Rectangle => return Some(InlineShapeGeometry::Rectangle),
    Shape::Line | Shape::StraightConnector1 => return Some(InlineShapeGeometry::Line),
    _ => {}
  }
  let mut paths = common::drawingml_preset_geometry::paths_with_quarter_turn_arcs(
    preset, 0.0, 0.0, width, height,
  )?;
  let transform = match preset.preset {
    // The legacy trapezoid has its wider base at the top.
    Shape::Trapezoid => Some(kurbo::Affine::FLIP_Y.then_translate((0.0, f64::from(height)).into())),
    // A binary seal starts at the right tip. The starting point matters
    // when the two halves of an edge-on rim paint over each other.
    shape if common::drawingml_preset_geometry::office_art_seal(shape) => {
      Some(kurbo::Affine::scale(-1.0).then_translate((f64::from(width), f64::from(height)).into()))
    }
    _ => None,
  };
  if let Some(transform) = transform {
    for path in &mut paths {
      path.commands = common::drawingml_geometry::transform_commands(
        std::mem::take(&mut path.commands),
        transform,
      );
    }
  }
  Some(InlineShapeGeometry::Path {
    paths,
    outline: None,
    preset: Some(preset.preset),
  })
}

fn stroke_end(end: DocOfficeArtLineEnd) -> Option<common::StrokeEnd> {
  let size = |value| match value {
    0 => common::StrokeEndSize::Small,
    2 => common::StrokeEndSize::Large,
    _ => common::StrokeEndSize::Medium,
  };
  Some(common::StrokeEnd {
    kind: match end.kind {
      1 => common::StrokeEndKind::Triangle,
      2 => common::StrokeEndKind::Stealth,
      3 => common::StrokeEndKind::Diamond,
      4 => common::StrokeEndKind::Oval,
      5 => common::StrokeEndKind::Arrow,
      _ => return None,
    },
    width: size(end.width),
    length: size(end.length),
  })
}

fn apply_shape_fill(
  drawing: &mut InlineShape,
  shape: DocOfficeArtShapeRef<'_>,
  file: &olecfsdk::doc::DocFile,
) {
  let fill = match shape.fill() {
    DocOfficeArtFill::None => return,
    DocOfficeArtFill::Solid(color) => {
      if let Some(color) = rgb(color) {
        let opacity = shape.fill_opacity();
        if opacity == 1.0 {
          drawing.fill_color = Some(color);
        } else if opacity > 0.0 {
          drawing.fill_override = Some(Box::new(common::Fill::Solid(common_rgb(color, opacity))));
        }
      }
      return;
    }
    DocOfficeArtFill::Other { fill_type } => fill_type,
  };
  // A fillBlip is a brush inside the original shape. Its stroke and text
  // story still belong to that shape, even for a full-frame picture.
  if matches!(fill, 2 | 3) {
    if let Some((content_type, data)) = picture::fill_media(file, shape) {
      if fill == 3 {
        // Word paints a solid backing behind the stretched image, visible
        // through the alpha channel of a picture brush.
        drawing.fill_color = rgb(shape.fill_colors()[0]);
      }
      let mode = if fill == 2 {
        InlineShapeImageFillMode::Tile {
          size: None,
          origin: None,
          position: None,
        }
      } else {
        InlineShapeImageFillMode::Stretch
      };
      drawing.fill_image = Some(super::super::word_shape_image_fill(
        data,
        Some(content_type.to_owned()),
        mode,
        false,
        shape.fill_opacity(),
      ));
    }
    return;
  }
  let [Some(front), Some(back)] = shape.fill_colors().map(rgb) else {
    return;
  };
  let front = common_rgb(front, shape.fill_opacity());
  let back = common_rgb(back, shape.fill_back_opacity());
  match fill {
    1 => {
      if let Some((_, data)) = picture::fill_media(file, shape)
        && let Some(mut pattern) =
          common::drawingml_pattern::vml_historical_pattern_fill(&data, front, back)
      {
        // The pattern matrix starts at the page origin. Even an integral
        // tile translation changes its phase at a fractional print scale.
        pattern.page_origin = true;
        drawing.fill_pattern = Some(pattern);
      }
    }
    4 | 7 => {
      let (angle, focus) = shape.fill_angle_and_focus();
      let angle = angle as f32 / 65536.0;
      let mut gradient = common::GradientFill {
        stops: common::drawingml_gradient::legacy_linear_stops(
          front,
          back,
          angle,
          focus as f32 / 100.0,
        ),
        angle_degrees: Some((90.0 - angle).rem_euclid(360.0)),
        transform_as_normal: true,
        rotate_with_shape: Some(false),
        interpolation: common::GradientInterpolation::PowerPointGammaSigma,
        ..Default::default()
      };
      super::super::vml_gradient::resolve_sigma_profile(&mut gradient);
      drawing.fill_override = Some(Box::new(common::Fill::Gradient(gradient)));
    }
    _ => {}
  }
}

fn apply_shape_stroke(drawing: &mut InlineShape, shape: DocOfficeArtShapeRef<'_>) {
  if let DocOfficeArtLine::Solid {
    color,
    width_emu,
    compound,
  } = shape.line_paint()
    && let Some(color) = rgb(color)
    && let Some(dash) = common::StrokeDashPreset::from_office_art(shape.line_dashing())
  {
    let border = BorderStyle {
      width_pt: units::emu_to_points(i64::from(width_emu)),
      color,
      ..BorderStyle::default()
    };
    drawing.stroke = Some(border);
    let compound = match compound {
      DocOfficeArtLineCompound::Single => None,
      DocOfficeArtLineCompound::Double => Some(common::StrokeCompound::Double),
      DocOfficeArtLineCompound::ThickThin => Some(common::StrokeCompound::ThickThin),
      DocOfficeArtLineCompound::ThinThick => Some(common::StrokeCompound::ThinThick),
      DocOfficeArtLineCompound::Triple => Some(common::StrokeCompound::Triple),
    };
    let cap = match shape.line_end_cap() {
      0 => Some(common::StrokeCap::Round),
      1 => Some(common::StrokeCap::Square),
      _ => None,
    };
    let mut ends = shape.line_ends();
    if (41..=52).contains(&shape.shape_type()) {
      // The preset leader runs in the opposite direction to OfficeArt.
      ends.reverse();
    }
    let [head, tail] = ends.map(|end| end.and_then(stroke_end));
    if border.width_pt < units::OFFICE_VML_HAIRLINE_WIDTH_PT
      || compound.is_some()
      || dash != common::StrokeDashPreset::Solid
      || cap.is_some()
      || head.is_some()
      || tail.is_some()
    {
      let mut stroke = common_stroke_from_border(border, 1.0);
      // Word paints a hairline for a zero-width pen. The textbox and its
      // insets still use the authored width stored on the border.
      stroke.width.0 = stroke.width.0.max(units::OFFICE_VML_HAIRLINE_WIDTH_PT);
      stroke.compound = compound;
      stroke.cap = cap;
      stroke.head_end = head;
      stroke.tail_end = tail;
      // Word subtracts the entire cap from each OfficeArt dash. A round
      // or square system dot is just the two caps at a single point.
      stroke.dash = stroke.preset_dash_lengths(dash, 1.0);
      drawing.stroke_override = Some(Box::new(stroke));
    }
  }
}

fn offset_shadow(
  shape: DocOfficeArtShapeRef<'_>,
  picture: Option<&[u8]>,
) -> Option<common::DrawingEffectSource> {
  let shadow = shape
    .offset_shadow()
    .filter(|shadow| shadow.opacity > 0.0)?;
  let bitmap = picture.is_some_and(|data| image::guess_format(data).is_ok());
  if bitmap && shadow.offset_x_emu == 0 && shadow.offset_y_emu == 0 {
    return None;
  }
  let offset = |emu: i32| {
    let mut emu = i64::from(emu);
    if bitmap {
      // Word floors each signed bitmap offset to a printer dot before
      // translating the original samples. Vector shadows retain full EMUs.
      const DOT: i64 = ooxmlsdk::units::EMUS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI as i64;
      emu = emu.div_euclid(DOT) * DOT;
    }
    units::emu_to_points(emu)
  };
  Some(super::super::word_shape_shadow(
    (offset(shadow.offset_x_emu), offset(shadow.offset_y_emu)),
    common_rgb(rgb(shadow.color)?, shadow.opacity),
    None,
    shadow.obscured,
  ))
}

fn import_shape(
  importer: &mut StoryImporter<'_>,
  source: &DocTextboxes<'_>,
  shape: DocOfficeArtShapeRef<'_>,
  (width, height): (f32, f32),
  placement: ImagePlacement,
) -> Result<Option<InlineItem>> {
  if let Some(path) = shape.text_path()
    && let Some(item) = super::wordart::import(path, width, height, placement)
  {
    return Ok(Some(item));
  }
  if let Some(mut image) = picture::import_office_art(
    importer.file,
    &mut importer.pictures,
    shape,
    width,
    height,
    placement,
  ) {
    (
      image.rotation_deg,
      image.flip_horizontal,
      image.flip_vertical,
    ) = shape_orientation(shape);
    image.effects = offset_shadow(shape, Some(&image.data));
    if shape.shape_type() == 75
      && matches!(placement, ImagePlacement::Floating(p) if p.alignment_extent.is_none())
      && image.rotation_deg == 0.0
      && !image.flip_horizontal
      && !image.flip_vertical
      && (!matches!(shape.line_paint(), DocOfficeArtLine::None)
        || !matches!(shape.fill(), DocOfficeArtFill::None))
    {
      let mut frame =
        super::super::plain_shape_frame(width, height, InlineShapeGeometry::Rectangle, placement);
      apply_shape_fill(&mut frame, shape, importer.file);
      apply_shape_stroke(&mut frame, shape);
      super::super::vml_picture::apply_office_art_picture_frame(&mut image, &mut frame);
      super::super::attach_vml_image_host(&mut image, Some(frame));
    }
    return Ok(Some(InlineItem::Image(image)));
  }
  let preset = common::drawingml_preset_geometry::office_art_preset(
    shape.shape_type(),
    f64::from(width),
    f64::from(height),
    |index| shape.geometry_adjustment(index),
  );
  let geometry = if let Some(preset) = &preset {
    shape_geometry(preset, width, height)
  } else {
    shape
      .geometry_path()
      .ok()
      .flatten()
      .and_then(|path| {
        common::office_art_geometry::shape_paths(shape.shape_type(), path, width, height)
      })
      .map(|paths| InlineShapeGeometry::Path {
        paths,
        outline: None,
        preset: None,
      })
  };
  let Some(geometry) = geometry else {
    return Ok(None);
  };
  let mut drawing = super::super::plain_shape_frame(width, height, geometry, placement);
  drawing.allow_outside_page = true;
  drawing.office_art_extrusion = shape.extrusion().map(Box::new);
  drawing.effects = offset_shadow(shape, None);
  (
    drawing.rotation_deg,
    drawing.flip_horizontal,
    drawing.flip_vertical,
  ) = shape_orientation(shape);
  apply_shape_fill(&mut drawing, shape, importer.file);
  apply_shape_stroke(&mut drawing, shape);
  if matches!(drawing.geometry, InlineShapeGeometry::Line) && drawing.stroke.is_none() {
    return Ok(None);
  }
  if let Some(story) = shape
    .textbox_link()
    .and_then(|link| link.story_index().checked_sub(1))
    .and_then(|index| source.story(usize::from(index)))
  {
    let insets = shape.text_insets();
    let insets = [insets.left(), insets.top(), insets.right(), insets.bottom()]
      .map(|inset| units::emu_to_points(i64::from(inset)));
    [
      drawing.text_inset_left_pt,
      drawing.text_inset_top_pt,
      drawing.text_inset_right_pt,
      drawing.text_inset_bottom_pt,
    ] = insets;
    drawing.vml_text_box = Some(VmlTextBox {
      insets_pt: insets,
      inscribed_ellipse: false,
    });
    if preset
      .as_ref()
      .is_some_and(|value| value.preset == a::ShapeTypeValues::Ellipse)
    {
      super::super::apply_vml_oval_textbox_rectangle(&mut drawing);
    } else if let Some(preset) = &preset
      && matches!(drawing.geometry, InlineShapeGeometry::Path { .. })
    {
      super::super::apply_word_vml_preset_textbox_rectangle(&mut drawing, preset);
    }
    drawing.word_text_frame = true;
    drawing.text_box_resizes_to_fit = shape.fit_shape_to_text();
    drawing.text_upright = true;
    drawing.text_box_writing_mode = match shape.text_flow() {
      1 | 3 => TextBoxWritingMode::TopToBottomRightToLeft,
      2 => TextBoxWritingMode::BottomToTopLeftToRight,
      5 => TextBoxWritingMode::EastAsianVerticalRightToLeft,
      _ => TextBoxWritingMode::Horizontal,
    };
    // Word lays out the binary text story from its first inset, independent
    // of the anchorText setting in horizontal and vertical controls.
    drawing.text_box_blocks = import_textbox(importer, story)?;
    if shape.shape_type() == 202
      && let ImagePlacement::Floating(frame) = drawing.placement
      && matches!(frame.wrap, ImageWrapMode::Tight | ImageWrapMode::Through)
      && frame.vertical_relative_to == VerticalImageReference::Line
    {
      // Authored polygons already own a separate exclusion. For a plain
      // textbox Word wraps both contour styles around the rectangle. The
      // pen expands the side lanes but leaves the lower edge open.
      let extent = super::super::vml_textbox_frame_outsets(&drawing).unwrap_or_default();
      drawing.placement = ImagePlacement::Floating(FloatingImagePlacement {
        wrap: ImageWrapMode::Tight,
        margin_left_pt: frame.margin_left_pt + extent.left_pt,
        margin_right_pt: frame.margin_right_pt + extent.right_pt,
        ..frame
      });
    }
  }
  if matches!(placement, ImagePlacement::Inline)
    && matches!(
      drawing.geometry,
      InlineShapeGeometry::Path { preset: None, .. }
    )
  {
    let [left, top, right, bottom] =
      super::super::vml_group_bounds::inline_shape_outsets(&drawing).unwrap_or_default();
    drawing.offset_x_pt += left;
    drawing.offset_y_pt += top;
    drawing.inline_frame_size_pt = Some((width + left + right, height + top + bottom));
  }
  Ok(Some(InlineItem::Shape(drawing)))
}

fn shape_orientation(shape: DocOfficeArtShapeRef<'_>) -> (f32, bool, bool) {
  orientation(shape.shape().flags, shape.rotation())
}

pub(super) fn orientation(flags: OfficeArtShapeFlags, rotation: i32) -> (f32, bool, bool) {
  let (degrees, horizontal, vertical) = common::office_art_geometry::orientation(flags, rotation);
  (degrees as f32, horizontal, vertical)
}

fn positive_rect(rect: OfficeArtRect) -> Option<(f32, f32, f32, f32)> {
  shape_rect(rect, 0)
}

fn shape_rect(rect: OfficeArtRect, shape_type: u16) -> Option<(f32, f32, f32, f32)> {
  let width = rect.right.checked_sub(rect.left)?;
  let height = rect.bottom.checked_sub(rect.top)?;
  valid_shape_size(width, height, shape_type).then_some((
    rect.left as f32,
    rect.top as f32,
    width as f32,
    height as f32,
  ))
}

fn valid_shape_size(width: i32, height: i32, shape_type: u16) -> bool {
  // A horizontal or vertical line has one zero extent in both FSPA and
  // OfficeArtChildAnchor. Group coordinate spaces still need both axes.
  match (width, height) {
    (1.., 1..) => true,
    (0, 1..) | (1.., 0) => common::drawingml_preset_geometry::office_art_straight_line(shape_type),
    _ => false,
  }
}

fn import_textbox(
  importer: &mut StoryImporter<'_>,
  story: &DocTextboxStoryRef<'_>,
) -> Result<Vec<Block>> {
  let text = story.text();
  let range = text.local_cp_range();
  let part = text.document_part();
  let tables = part.tables()?;
  let blocks = part.blocks_with_tables(&tables)?;
  let blocks = blocks.blocks();
  let start = blocks.partition_point(|block| block.local_cp_range().end <= range.start);
  // The final carriage return separates FTXBXS stories. A preceding paragraph
  // mark remains part of the frame, including when it ends an empty line.
  let story_end = if range.end > range.start
    && part.character_at(olecfsdk::doc::DocCp::new(range.end.value() - 1)) == Some(0x0d)
  {
    range.end.value() - 1
  } else {
    range.end.value()
  };
  let end = blocks.partition_point(|block| block.local_cp_range().start.value() < story_end);
  let mut content = Vec::new();
  importer.fields.clear();
  importer.counters = Default::default();
  importer.import_story(&blocks[start..end], &tables, None, None, &mut content)?;
  importer.fields.clear();
  importer.counters = Default::default();
  super::super::prepare_word_text_frame_story(&mut content);
  Ok(content)
}

fn anchor_placement(
  shape: DocOfficeArtShapeRef<'_>,
  source: &ShapeAnchor,
) -> Option<(f32, f32, ImagePlacement)> {
  let rect = source.rectangle;
  let width = rect.right.checked_sub(rect.left)?;
  let height = rect.bottom.checked_sub(rect.top)?;
  if !valid_shape_size(width, height, shape.shape_type()) {
    return None;
  }
  let (width, height) = (twips_to_points(width), twips_to_points(height));
  // Pseudo-inline shapes use an SPA record but occupy a character slot.
  if shape.pseudo_inline() {
    return Some((width, height, ImagePlacement::Inline));
  }
  // The floating SPA stores the frame after the nearest quarter turn.
  // Restore its local axes about the same center before applying the full
  // rotation. Reduce the 16.16 angle first so 315° minus one unit stays
  // on the correct side of the axis exchange even in single precision.
  let angle = shape.rotation().rem_euclid(180 << 16) as f32 / 65_536.0;
  let (width, height, shift) = if super::super::office_art_rotation_exchanges_axes(angle) {
    (height, width, (width - height) * 0.5)
  } else {
    (width, height, 0.0)
  };
  // OfficeArt overrides the SPA origins. Even on aligned axes the cached
  // SPA offsets determine the 96-DPI phase of the stroked outline.
  let (horizontal_offset, vertical_offset) = shape.relative_offsets();
  // A percentage position uses the print area unless OfficeArt names
  // the page or a specific margin. FSPA origins apply to fixed positions.
  let reference = |explicit: Option<u32>, offset: Option<i32>, origin: u8| match (explicit, offset)
  {
    (None | Some(2 | 3), Some(_)) => 0,
    // For a text box Word uses the OfficeArt text defaults (column,
    // paragraph) even when the cached SPA rectangle names a different base.
    (None, None) if shape.shape_type() == 202 => 2,
    // [MS-DOC] Spa.bx/by only define origins 0 through 2. Word treats
    // reserved 3 like 2, while explicit OfficeArt references can name
    // the character or line independently.
    _ => explicit.unwrap_or(u32::from(origin.min(2))),
  };
  let horizontal_relative_to = match reference(
    shape.horizontal_position_reference(),
    horizontal_offset,
    source.horizontal_origin,
  ) {
    0 => HorizontalImageReference::Margin,
    1 => HorizontalImageReference::Page,
    2 => HorizontalImageReference::Column,
    3 => HorizontalImageReference::Character,
    4 => HorizontalImageReference::LeftMargin,
    5 => HorizontalImageReference::RightMargin,
    6 => HorizontalImageReference::OutsideMargin,
    7 => HorizontalImageReference::InsideMargin,
    _ => return None,
  };
  let vertical_relative_to = match reference(
    shape.vertical_position_reference(),
    vertical_offset,
    source.vertical_origin,
  ) {
    0 => VerticalImageReference::Margin,
    1 => VerticalImageReference::Page,
    2 => VerticalImageReference::Paragraph,
    3 => VerticalImageReference::Line,
    // Both inside and outside percentage controls use the upper margin
    // in Word's binary import, even with distinct COM reference values.
    6 | 7 if vertical_offset.is_some() => VerticalImageReference::TopMargin,
    4 => VerticalImageReference::TopMargin,
    5 => VerticalImageReference::BottomMargin,
    6 => VerticalImageReference::OutsideMargin,
    7 => VerticalImageReference::InsideMargin,
    _ => return None,
  };
  let wrap = match source.wrap_style {
    0 | 2 => ImageWrapMode::Square,
    1 => ImageWrapMode::TopBottom,
    3 => ImageWrapMode::None,
    4 => ImageWrapMode::Tight,
    5 => ImageWrapMode::Through,
    _ => return None,
  };
  let wrap_side = match (wrap, source.wrap_side) {
    (ImageWrapMode::TopBottom | ImageWrapMode::None, _) | (_, 0) => ImageWrapSide::BothSides,
    (_, 1) => ImageWrapSide::Left,
    (_, 2) => ImageWrapSide::Right,
    (_, 3) => ImageWrapSide::Largest,
    _ => return None,
  };
  let distance = shape.wrap_distances();
  // A negative OfficeArt textbox distance leaves the outline in the
  // exclusion. It cannot pull the text into the pen enclosure.
  let wrap_gap = |value: i32| {
    let value = if shape.shape_type() == 202 {
      value.max(0)
    } else {
      value
    };
    units::emu_to_points(i64::from(value))
  };
  let (horizontal, vertical) = shape.alignment();
  let horizontal_alignment = match horizontal {
    _ if horizontal_offset.is_some() => None,
    1 => Some(HorizontalImageAlignment::Left),
    2 => Some(HorizontalImageAlignment::Center),
    3 => Some(HorizontalImageAlignment::Right),
    4 => Some(HorizontalImageAlignment::Inside),
    5 => Some(HorizontalImageAlignment::Outside),
    _ => None,
  };
  let vertical_alignment = match vertical {
    _ if vertical_offset.is_some() => None,
    1 => Some(VerticalImageAlignment::Top),
    2 => Some(VerticalImageAlignment::Center),
    3 => Some(VerticalImageAlignment::Bottom),
    4 => Some(VerticalImageAlignment::Inside),
    5 => Some(VerticalImageAlignment::Outside),
    _ => None,
  };
  let relative_width = shape.relative_width().map(|(amount, reference)| {
    use HorizontalImageReference as H;
    let reference = match reference {
      1 => H::Page,
      2 => H::LeftMargin,
      3 => H::RightMargin,
      4 => H::InsideMargin,
      5 => H::OutsideMargin,
      _ => H::Margin,
    };
    (reference, amount as f32 / 1000.0)
  });
  let relative_height = shape.relative_height().map(|(amount, reference)| {
    use VerticalImageReference as V;
    let reference = match reference {
      1 => V::Page,
      2 => V::TopMargin,
      3 => V::BottomMargin,
      4 => V::InsideMargin,
      5 => V::OutsideMargin,
      _ => V::Margin,
    };
    (reference, amount as f32 / 1000.0)
  });
  let (relative_width_to, relative_width_pct) = relative_width.unzip();
  let (relative_height_to, relative_height_pct) = relative_height.unzip();
  let mut placement = FloatingImagePlacement {
    horizontal_relative_to,
    vertical_relative_to,
    horizontal_alignment,
    vertical_alignment,
    alignment_extent: None,
    group_child_offset_x_pt: 0.0,
    group_child_offset_y_pt: 0.0,
    horizontal_offset_pt: twips_to_points(rect.left) + shift,
    vertical_offset_pt: twips_to_points(rect.top) - shift,
    horizontal_offset_pct: horizontal_offset.map(|value| value as f32 / 1000.0),
    vertical_offset_pct: vertical_offset.map(|value| value as f32 / 1000.0),
    wrap,
    wrap_side,
    // Word paints the root OfficeArt layer for all wrap modes. Even for
    // wr=3, changing FSPA.fBelowText alone leaves that layer unchanged.
    behind_text: shape.behind_document(),
    layout_in_cell: shape.layout_in_cell(),
    layout_in_cell_forced: false,
    allow_overlap: shape.allow_overlap(),
    paint_order: FloatingPaintOrder::office_art_z_order(u32::try_from(shape.z_order()).ok()?),
    relative_width_to,
    relative_width_pct,
    relative_height_to,
    relative_height_pct,
    margin_top_pt: wrap_gap(distance.top()),
    margin_right_pt: wrap_gap(distance.right()),
    margin_bottom_pt: wrap_gap(distance.bottom()),
    margin_left_pt: wrap_gap(distance.left()),
  };
  if shape.shape_type() == 75
    && matches!(wrap, ImageWrapMode::Square | ImageWrapMode::TopBottom)
    && shape.rotation() != 0
  {
    // Square wrapping measures the rotated bounds around the same pivot.
    let (dx, dy) = if angle == 90.0 {
      ((height - width) * 0.5, (width - height) * 0.5)
    } else {
      // Word expands oblique edges out to display pixels before applying
      // the text distances. Keep the fractional calculation until then.
      let (sin, cos) = angle.to_radians().sin_cos();
      let outset = |along: f32, across: f32| {
        let delta = (along * (cos.abs() - 1.0) + across * sin.abs()) * 0.5;
        (delta / units::POINTS_PER_CSS_PIXEL).ceil() * units::POINTS_PER_CSS_PIXEL
      };
      (outset(width, height), outset(height, width))
    };
    placement.margin_left_pt += dx;
    placement.margin_right_pt += dx;
    placement.margin_top_pt += dy;
    placement.margin_bottom_pt += dy;
  }
  Some((width, height, ImagePlacement::Floating(placement)))
}

pub(in crate::docx) fn rgb(color: DocOfficeArtColor) -> Option<RgbColor> {
  match color {
    DocOfficeArtColor::Rgb { red, green, blue } => Some(RgbColor {
      r: red,
      g: green,
      b: blue,
    }),
    DocOfficeArtColor::Other(value) if value >> 28 == 0xd => {
      // Word's packed theme colors use the DrawingML slot followed by
      // a reserved byte, a shade byte and a tint byte. The legacy drawing
      // stream may omit the resolved RGB entirely.
      let [tint, shade, _, slot] = value.to_le_bytes();
      let rgb = *crate::common::color_math::OFFICE_THEME_RGB.get(usize::from(slot & 15))?;
      let [_, r, g, b] = rgb.to_be_bytes();
      let base = RgbColor { r, g, b };
      let mut hsl = super::super::hsl_color(base);
      if tint != u8::MAX {
        hsl.apply_tint(1.0 - f32::from(tint) / 255.0);
      } else if shade != u8::MAX {
        hsl.apply_shade(f32::from(shade) / 255.0);
      } else {
        return Some(base);
      }
      Some(super::super::rgb_color(hsl))
    }
    DocOfficeArtColor::Other(_) => None,
  }
}

fn twips_to_points(twips: i32) -> f32 {
  twips as f32 / 20.0
}
