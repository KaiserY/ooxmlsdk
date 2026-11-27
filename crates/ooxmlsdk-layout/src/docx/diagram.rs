//! Import Word SmartArt frame paint and lay out diagrams without a persisted drawing.
//!
//! ECMA-376 DrawingML `relIds` identifies the data, layout, style and color
//! parts independently. The optional MS-ODRAWXML drawing records the last
//! successful layout; it is not a prerequisite for displaying the diagram.
//! Reuse the same model-to-shapes engine as PresentationML and LibreOffice's
//! SmartArtDiagram::createShapeHierarchyFromModel.

use super::*;
use crate::render::diagram as shared;
use ooxmlsdk::simple_type::CoordinateValue;

#[derive(Clone, Copy, Default)]
pub(super) struct ShapeText<'a> {
  pub fill: Option<RgbColor>,
  pub body: Option<&'a dgm::TextBody>,
}

pub(super) fn cached_text<'a>(
  ids: &dgm::RelationshipIds,
  data: &'a dgm::DataModelRoot,
  context: DrawingShapeImportContext<'a>,
) -> HashMap<&'a str, ShapeText<'a>> {
  let theme = &context.styles.theme_colors;
  let layout = context
    .images
    .diagram_layouts_by_relationship_id
    .get(ids.layout_part.as_str());
  let colors = context
    .images
    .diagram_colors_by_relationship_id
    .get(ids.color_part.as_str())
    .map(|definition| style_colors(definition, theme));
  let styles = context
    .images
    .diagram_styles_by_relationship_id
    .get(ids.style_part.as_str())
    .map(shared::DiagramStyleSource::from_definition);
  shared::cached_text_nodes(data, layout)
    .filter_map(|(id, node)| {
      let fill = colors
        .as_ref()
        .and_then(|palette| node.palette_fill(palette))
        .map(|(rgb, _)| rgb)
        .or_else(|| {
          let (style, _) = styles.as_ref()?.lookup(node.label?);
          let font = &style?.font_reference;
          drawingml_font_reference_color(font, theme).or(theme.dark1)
        });
      (fill.is_some() || node.body.is_some()).then_some((
        id,
        ShapeText {
          fill,
          body: node.body,
        },
      ))
    })
    .collect()
}

pub(super) fn runs_share_layout(cached: &a::Paragraph, authored: &a::Paragraph) -> bool {
  let cache = &cached.paragraph_choice;
  let source = &authored.paragraph_choice;
  // A single fitted run can host multiple authored color spans. With several
  // fitted runs, preserve their individual metrics only across matching slots.
  if matches!(cache.as_slice(), [a::ParagraphChoice::Run(_)]) {
    return source
      .iter()
      .all(|r| matches!(r, a::ParagraphChoice::Run(_)));
  }
  cache.len() == source.len()
    && cache.iter().zip(source).all(|(left, right)| {
      std::mem::discriminant(left) == std::mem::discriminant(right)
        && drawingml_text_run(left).map(|r| r.0) == drawingml_text_run(right).map(|r| r.0)
    })
}

pub(super) fn layout_shapes(
  ids: &dgm::RelationshipIds,
  resource: &super::package::DiagramResource<dgm::DataModelRoot>,
  placement: ImagePlacement,
  transform: DrawingMlGroupTransform,
  context: DrawingShapeImportContext<'_>,
  paint: WordprocessingCanvasBackgroundPaint,
) -> Option<Vec<InlineItem>> {
  let data = &resource.root;
  let layout = context
    .images
    .diagram_layouts_by_relationship_id
    .get(ids.layout_part.as_str())?;
  let (width, height) = transform.fallback_size?;
  let style_definition = context
    .images
    .diagram_styles_by_relationship_id
    .get(ids.style_part.as_str());
  let styles = style_definition.map(shared::DiagramStyleSource::from_definition);
  // ECMA-376 21.4.5.5: this scene positions the shapes together, around
  // the center of the diagram. A style label supplies its individual surface.
  let scene = style_definition
    .and_then(|style| style.scene3_d.as_deref())
    .filter(|scene| shared::nondefault_scene(scene))
    .map(shared::diagram_scene);
  let colors = context
    .images
    .diagram_colors_by_relationship_id
    .get(ids.color_part.as_str())
    .map(|colors| style_colors(colors, &context.styles.theme_colors));
  let node_context = DrawingShapeImportContext {
    // Node blips belong to the data model. The four diagram parts belong to the story.
    images: &resource.images,
    effect_extent: DrawingEffectExtent::default(),
    wordprocessing_canvas_has_background_paint: context.wordprocessing_canvas_has_background_paint
      || paint.fill_override.is_some()
      || paint.fill_image.is_some(),
    ..context
  };
  let mut metrics = None;
  let shapes = shared::layout_shapes_with_palette(
    data,
    Some(layout),
    styles.as_ref(),
    colors.as_ref().map(|p| p as &dyn shared::DiagramPalette),
    shared::DiagramBounds {
      x: 0.0,
      y: 0.0,
      width,
      height,
    },
    context.styles.theme_colors.accent1.unwrap_or(RgbColor {
      r: 0x4f,
      g: 0x81,
      b: 0xbd,
    }),
    &mut |label, request| {
      let shared::DiagramLabelMeasure::FitScale {
        shape_local_extents,
      } = request
      else {
        return None;
      };
      import_shape(label, shape_local_extents, None, node_context).map(|shape| {
        layout::diagram_label_fit(
          &shape,
          context.styles,
          metrics.get_or_insert_with(crate::text_metrics::TextMetrics::new),
        )
      })
    },
  );
  let mut nodes: Vec<_> = shapes
    .iter()
    .filter_map(|entry| {
      import_shape(
        &entry.shape,
        entry.shape_local_extents,
        scene.as_ref(),
        node_context,
      )
    })
    .collect();
  let projection = scene.as_ref().map(|scene| {
    let center = nodes
      .iter()
      .map(model_plane_bounds)
      .reduce(|a, b| a.union(b))
      .map(|rect| rect.center())
      .unwrap_or_default();
    let offset = [
      width * 0.5 - center.x as f32,
      height * 0.5 - center.y as f32,
    ];
    DiagramProjection {
      camera: common::drawingml_3d::fixed_output_shape_camera_projection(scene, 0.0, offset)
        .unwrap_or_else(|| common::drawingml_3d::camera_projection(scene, 0.0)),
      member_view: None,
      camera_window: None,
      shadow_plane_z_pt: match scene.backdrop.as_deref() {
        Some(plane) => common::drawingml_3d::horizontal_backdrop_z_pt(plane),
        // All members share the rearmost solid as their default effect plane.
        None => Some(
          shapes
            .iter()
            .map(|entry| &entry.shape)
            .filter(|shape| shape.draw_geometry)
            .filter_map(|shape| shape.shape_properties.as_deref()?.shape3_d_type.as_deref())
            .flat_map(common::drawingml_3d::model_depth_planes)
            .fold(0.0, f32::min),
        ),
      },
    }
  });
  if let Some(projection) = projection {
    for node in &mut nodes {
      let dx = node.offset_x_pt + (node.width_pt - width) * 0.5;
      let dy = node.offset_y_pt + (node.height_pt - height) * 0.5;
      if node.static3d.is_some() {
        let view = projection
          .camera
          .diagram_member_view([dx, dy], width, height);
        node.diagram_projection = Some(Box::new(DiagramProjection {
          camera: projection
            .camera
            .for_diagram_member(node.rotation_deg, view),
          member_view: Some(view),
          ..projection
        }));
      }
      let (x, y) =
        common::drawingml_3d::project_local(projection.camera, dx, dy, 0.0, width, height);
      node.offset_x_pt += x - dx;
      node.offset_y_pt += y - dy;
    }
  }
  let children: Vec<_> = nodes.into_iter().map(InlineItem::Shape).collect();
  if children.is_empty()
    && paint.fill_override.is_none()
    && paint.fill_image.is_none()
    && paint.stroke_override.is_none()
  {
    return None;
  }

  let frame_extent = match placement {
    ImagePlacement::Inline => frame_only_effect_extent(data, &children, width, height, &paint),
    ImagePlacement::Floating(_) => None,
  };
  let effect_extent = frame_extent.unwrap_or_else(|| {
    generated_effect_extent(
      &children,
      &layout.layout_node,
      width,
      height,
      context.effect_extent,
      &paint,
    )
  });
  // Only regenerated diagrams have a new recording enclosure. Cached drawings
  // already carry their own frame, and effects require their complete paint support.
  let measure_text = matches!(placement, ImagePlacement::Inline)
    && data
      .background
      .as_ref()
      .is_none_or(|bg| bg.background_choice2.is_none())
    && data
      .whole
      .as_ref()
      .is_none_or(|whole| whole.whole_choice.is_none())
    && children
      .iter()
      .any(|item| matches!(item, InlineItem::Shape(shape) if !shape.text_box_blocks.is_empty()))
    && (children
      .iter()
      .any(|item| matches!(item, InlineItem::Shape(shape) if shape.static3d.is_some()))
      || children.iter().all(|item| {
        matches!(item, InlineItem::Shape(shape)
      if shape.static3d.is_none() && !diagram_shape_has_effects(shape) && shape.fill_image.is_none()
        && shape.fill_pattern.is_none() && shape.text_warp.is_none())
      }));
  let mut host = diagram_host(children, width, height, placement, effect_extent, paint);
  host.diagram_projection = projection.map(Box::new);
  host.measure_diagram_text_extent = measure_text;
  Some(vec![InlineItem::Shape(host)])
}

/// The perspective eye is centered on the union of the group's unprojected
/// solids and effect support. A translated shadow can move that center even
/// when the authored frame and every shape position are unchanged.
fn model_plane_bounds(node: &InlineShape) -> kurbo::Rect {
  use common::drawingml_image_effects as effects;
  let (w, h) = (node.width_pt, node.height_pt);
  let face = kurbo::Rect::new(0.0, 0.0, w.into(), h.into());
  let resolved = match node.effects.as_ref() {
    Some(
      common::DrawingEffectSource::List { resolved, .. }
      | common::DrawingEffectSource::Dag { resolved, .. },
    ) => resolved.as_ref(),
    _ => None,
  };
  let source = effects::EffectOutputBounds {
    left_pt: 0.0,
    top_pt: 0.0,
    right_pt: w,
    bottom_pt: h,
  };
  let local = resolved
    .and_then(|effect| {
      effects::container_scene_bounds_with_sources(
        effect,
        source,
        source,
        source,
        source,
        Default::default(),
      )
    })
    .map_or(face, |b| {
      face.union(kurbo::Rect::new(
        b.left_pt.into(),
        b.top_pt.into(),
        b.right_pt.into(),
        b.bottom_pt.into(),
      ))
    });
  let transform = Affine::translate((f64::from(node.offset_x_pt), f64::from(node.offset_y_pt)))
    * Affine::translate(face.center().to_vec2())
    * Affine::rotate(f64::from(node.rotation_deg).to_radians())
    * Affine::scale_non_uniform(
      if node.flip_horizontal { -1.0 } else { 1.0 },
      if node.flip_vertical { -1.0 } else { 1.0 },
    )
    * Affine::translate(-face.center().to_vec2());
  transform.transform_rect_bbox(local)
}

fn diagram_shape_has_effects(shape: &InlineShape) -> bool {
  match shape.effects.as_ref() {
    None => false,
    Some(common::DrawingEffectSource::List {
      resolved: Some(effects),
      ..
    })
    | Some(common::DrawingEffectSource::Dag {
      resolved: Some(effects),
      ..
    }) => !effects.effects.is_empty(),
    _ => true,
  }
}

// Word's saved frame and text controls share this device grid. Convert the
// authored length back to EMU before rounding a far edge up to whole twips.
pub(super) const RECORDING_DPI: f32 = 48.0;
const RECORDING_PIXEL_EMU: i64 = sdk_units::EMUS_PER_INCH / RECORDING_DPI as i64;

pub(super) fn recording_path_bounds(bounds: kurbo::Rect, pen: Option<f32>) -> Option<kurbo::Rect> {
  let pixel = |pt: f64| {
    let emu = (pt * sdk_units::EMUS_PER_POINT as f64).round();
    (emu / RECORDING_PIXEL_EMU as f64).round()
  };
  let pen = pen.map_or(0, |pt| pixel(f64::from(pt)).max(1.0) as i64);
  // Fills exclude the far endpoint. Centered pens include it, with the
  // extra sample of an even pen on the near side.
  let near = (pen / 2) as f64;
  let far = (pen - 1).div_euclid(2) as f64;
  let rect = kurbo::Rect::new(
    pixel(bounds.x0) - near,
    pixel(bounds.y0) - near,
    pixel(bounds.x1) + far,
    pixel(bounds.y1) + far,
  );
  (rect.x0 <= rect.x1 && rect.y0 <= rect.y1).then_some(rect)
}

pub(super) fn recording_effect_extent(
  bounds: kurbo::Rect,
  width: f32,
  height: f32,
) -> DrawingEffectExtent {
  let outset = |pixels: f64, length: f32| {
    let emu = (f64::from(length) * sdk_units::EMUS_PER_POINT as f64).round();
    let overflow = (pixels * RECORDING_PIXEL_EMU as f64 - emu).max(0.0);
    units::twips_to_points((overflow / sdk_units::EMUS_PER_TWIP as f64).ceil() as f32)
  };
  DrawingEffectExtent {
    left_pt: outset(-bounds.x0, 0.0),
    top_pt: outset(-bounds.y0, 0.0),
    right_pt: outset(bounds.x1, width),
    bottom_pt: outset(bounds.y1, height),
  }
}

fn frame_only_effect_extent(
  data: &dgm::DataModelRoot,
  children: &[InlineItem],
  width: f32,
  height: f32,
  paint: &WordprocessingCanvasBackgroundPaint,
) -> Option<DrawingEffectExtent> {
  if !(width.is_finite() && width > 0.0 && height.is_finite() && height > 0.0)
    || data.background.as_ref()?.background_choice2.is_some()
    || data
      .whole
      .as_ref()
      .is_some_and(|whole| whole.whole_choice.is_some())
  {
    return None;
  }
  for child in children {
    let InlineItem::Shape(shape) = child else {
      return None;
    };
    if !matches!(
      shape.fill_override.as_deref(),
      None | Some(common::Fill::None)
    ) || shape.fill_color.is_some()
      || shape.fill_image.is_some()
      || shape.fill_pattern.is_some()
      || shape.stroke.is_some()
      || !shape.text_box_blocks.is_empty()
      || shape.static3d.is_some()
      || diagram_shape_has_effects(shape)
    {
      return None;
    }
  }
  // The frame clips its background, including stretched and tiled images.
  // Without a pen the recording ends inside the nominal inline extent.
  let Some(stroke) = &paint.stroke_override else {
    return Some(DrawingEffectExtent::default());
  };
  if stroke.pattern.is_some()
    || stroke.gradient.is_some()
    || stroke.resolved_dash().is_some()
    || !matches!(stroke.compound, None | Some(common::StrokeCompound::Single))
  {
    return None;
  }
  let bounds = kurbo::Rect::new(0.0, 0.0, width.into(), height.into());
  let allocation = recording_path_bounds(bounds, Some(stroke.width.0))?;
  let ink = match (stroke.color.a, stroke.alignment) {
    (255, Some(common::StrokeAlignment::Inside)) => {
      // An inset pen has a centered allocation. At 48 dpi its outer ink
      // reaches one leading pixel and its wrap polygon can add two more.
      // Trim both sides equally to preserve the far edge of an odd-width pen.
      let trim = (-allocation.x0 - 3.0).max(0.0);
      allocation.inflate(-trim, -trim)
    }
    (255, _) => allocation,
    (0, _) if paint.fill_image.is_none() => {
      let fill = paint.fill_override.as_ref().unwrap_or(&common::Fill::None);
      if common::drawingml_shape_raster::uniform_fill_opacity(fill)? < 2.0 / 255.0 {
        return Some(DrawingEffectExtent::default());
      }
      // A transparent pen still allocates its recording surface. The wrap
      // polygon can extend two samples beyond a filled rectangular edge.
      let Some(fill_pixels) = recording_path_bounds(bounds, None) else {
        return Some(DrawingEffectExtent::default());
      };
      fill_pixels.inflate(2.0, 2.0).intersect(allocation)
    }
    _ => return None,
  };
  Some(recording_effect_extent(ink, width, height))
}

fn generated_effect_extent(
  children: &[InlineItem],
  root: &dgm::LayoutNode,
  width: f32,
  height: f32,
  stored: DrawingEffectExtent,
  paint: &WordprocessingCanvasBackgroundPaint,
) -> DrawingEffectExtent {
  // wp:effectExtent can describe an older diagram layout. Word recomputes it
  // when rebuilding an explicitly constrained composite. The geometric
  // rectangle alone is not an enclosure contract for the flow algorithms:
  // native snake controls retain nonzero reserves with identical contained
  // children, independently of stored distances and placeholder text. Keep
  // their stored enclosure until that separate native owner is resolved.
  // Check the composite's serialized EMU grid rather than fitting an offset.
  // Persisted drawings keep their separate stored-frame path. Until their
  // actual effect support is resolved, retain the enclosure for external
  // paint, rotations, 3-D, and a separately authored whole-diagram outline.
  let explicit_composite = root.layout_node_choice.iter().find_map(|choice| {
    if let dgm::LayoutNodeChoice::Algorithm(algorithm) = choice {
      Some(algorithm.r#type)
    } else {
      None
    }
  }) == Some(dgm::AlgorithmValues::Composite);
  let emu = |value: f32| (f64::from(value) * 12_700.0).round() as i64;
  let contained = explicit_composite
    && width.is_finite()
    && height.is_finite()
    && width >= 0.0
    && height >= 0.0
    && paint.stroke_override.is_none()
    && children.iter().all(|item| {
      let InlineItem::Shape(shape) = item else {
        return false;
      };
      !diagram_shape_has_effects(shape)
        && shape.static3d.is_none()
        && shape.rotation_deg == 0.0
        && [
          shape.offset_x_pt,
          shape.offset_y_pt,
          shape.width_pt,
          shape.height_pt,
        ]
        .iter()
        .all(|value| value.is_finite())
        && shape.width_pt >= 0.0
        && shape.height_pt >= 0.0
        && emu(shape.offset_x_pt) >= 0
        && emu(shape.offset_y_pt) >= 0
        // Independent x/width and y/height rounding can put their sum one
        // serialized EMU beyond the parent's separately rounded endpoint.
        && emu(shape.offset_x_pt) + emu(shape.width_pt) <= emu(width) + 1
        && emu(shape.offset_y_pt) + emu(shape.height_pt) <= emu(height) + 1
    });
  if contained {
    DrawingEffectExtent::default()
  } else {
    stored
  }
}

pub(super) fn frame_paint(
  data: &dgm::DataModelRoot,
  styles: &StylesCatalog,
  images: &ImageCatalog,
) -> WordprocessingCanvasBackgroundPaint {
  let theme = &styles.theme_colors;
  let background = data
    .background
    .as_deref()
    .and_then(|background| background.background_choice1.as_ref());
  let mut fill_image = None;
  let fill_override = match background {
    Some(dgm::BackgroundChoice::BlipFill(fill)) => {
      fill_image = drawingml_blip_shape_image_fill_with_theme(fill, images, theme);
      None
    }
    Some(dgm::BackgroundChoice::SolidFill(fill)) => resolve_drawingml_solid_fill(fill, theme)
      .map(|color| common::Fill::Solid(common_rgb(color.color, color.opacity))),
    Some(dgm::BackgroundChoice::GradientFill(fill)) => drawingml_gradient_fill(fill, theme),
    Some(dgm::BackgroundChoice::PatternFill(fill)) => {
      drawingml_pattern_fill(fill, theme).map(common::Fill::Pattern)
    }
    _ => None,
  };
  let stroke_override = data
    .whole
    .as_deref()
    .and_then(|whole| whole.outline.as_deref())
    .and_then(|outline| {
      let mut stroke = drawingml_outline_common_stroke(outline, theme)?;
      if outline.width == Some(0) {
        stroke.width = common::Pt(units::emu_to_points(WORD_FIXED_OUTPUT_HAIRLINE_WIDTH_EMU));
      }
      // Native Word uses a round join for the whole-diagram rectangle when
      // no join is authored. Preserve an explicit join from a:ln.
      stroke.join.get_or_insert(common::StrokeJoin::Round);
      Some(stroke)
    });
  WordprocessingCanvasBackgroundPaint {
    fill_override,
    fill_image,
    stroke_override,
  }
}

pub(super) fn diagram_host(
  mut children: Vec<InlineItem>,
  width: f32,
  height: f32,
  placement: ImagePlacement,
  effect_extent: DrawingEffectExtent,
  paint: WordprocessingCanvasBackgroundPaint,
) -> InlineShape {
  // wp:extent belongs to the whole diagram. In particular an inline
  // diagram advances once, and an anchored diagram has one wrap owner.
  // Children use the established canvas coordinate-space formatter.
  let mut host = chart_shape(width, height, 0.0, placement, None);
  let effect_extent = if matches!(placement, ImagePlacement::Floating(_))
    && let Some(stroke) = paint.stroke_override.as_ref()
  {
    // The explicit whole-diagram outline owns this frame's outsets in Word.
    // Without that outline, retain the stored enclosure of the child paint
    // (ECMA-376 Part 1 §20.4.2.6), which can extend beyond wp:extent.
    let outset = if stroke.alignment == Some(common::StrokeAlignment::Inside) {
      0.0
    } else {
      stroke.width.0 / 2.0
    };
    DrawingEffectExtent {
      left_pt: outset,
      top_pt: outset,
      right_pt: outset,
      bottom_pt: outset,
    }
  } else {
    effect_extent
  };
  apply_drawing_effect_extent_to_shape(&mut host, effect_extent);
  // Like a WordprocessingCanvas, SmartArt has one DrawingML content origin
  // inside the inline effect frame (ECMA-376 Part 1 §20.4.2.6). The children
  // must start after the host's left/top outsets, not at the line-frame edge.
  host.wordprocessing_canvas_host = true;
  host.wordprocessing_diagram_host = true;
  let extent = Some((width, height));
  if (paint.fill_override.is_some() || paint.fill_image.is_some())
    && let Some(background) = wordprocessing_canvas_background_shape(
      ImagePlacement::Inline,
      extent,
      WordprocessingCanvasBackgroundPaint {
        fill_override: paint.fill_override,
        fill_image: paint.fill_image,
        stroke_override: None,
      },
    )
  {
    children.insert(0, InlineItem::Shape(background));
  }
  // dgm:whole owns the outline of the entire diagram. Paint it after the
  // children so their strokes can meet the edge without covering the frame.
  if paint.stroke_override.is_some()
    && let Some(outline) = wordprocessing_canvas_background_shape(
      ImagePlacement::Inline,
      extent,
      WordprocessingCanvasBackgroundPaint {
        fill_override: None,
        fill_image: None,
        stroke_override: paint.stroke_override,
      },
    )
  {
    children.push(InlineItem::Shape(outline));
  }
  host.canvas_children = Some(children);
  host
}

fn style_colors(
  definition: &dgm::ColorsDefinition,
  theme: &ThemeColors,
) -> shared::DiagramColorPalette {
  shared::DiagramColorPalette::from_definition(definition, |color| {
    resolved_docx_drawing_color(color, theme).map(|resolved| (resolved.color, resolved.opacity))
  })
}

fn rgb_color(color: RgbColor, opacity: f32) -> Box<a::RgbColorModelHex> {
  Box::new(a::RgbColorModelHex {
    val: format!("{:02X}{:02X}{:02X}", color.r, color.g, color.b),
    rgb_color_model_hex_choice: (opacity < 1.0)
      .then_some(a::RgbColorModelHexChoice::Alpha(a::Alpha {
        val: sdk_units::DrawingmlPercentageValue::Decimal(
          (opacity.clamp(0.0, 1.0) * 100_000.0).round() as i32,
        ),
      }))
      .into_iter()
      .collect(),
    ..Default::default()
  })
}

fn import_shape(
  source: &shared::DiagramShape,
  shape_local_extents: bool,
  scene: Option<&a::Scene3DType>,
  context: DrawingShapeImportContext<'_>,
) -> Option<InlineShape> {
  let mut properties = source
    .shape_properties
    .as_deref()
    .cloned()
    .map(shape_properties)
    .unwrap_or_default();
  if source.draw_geometry
    && let Some(scene) = scene
  {
    // Word lights the regenerated nodes in the diagram's scene. Changing a
    // node's flat rig leaves the grouped drawing unchanged, while rotating
    // the diagram rig changes the illumination on all its side walls.
    properties.scene3_d_type = Some(Box::new(scene.clone()));
  }
  // Layout atoms compute point coordinates. They replace data-model xfrm
  // bounds; authored geometry, paint and effects retain their typed values.
  let emu = |value: f32| CoordinateValue::Emu((f64::from(value) * 12_700.0).round() as i64);
  // DrawingML xfrm describes unrotated extents around the slot center.
  // A layout that still describes the slot in page axes needs conversion.
  let authored_rotation = properties
    .transform2_d
    .as_deref()
    .and_then(|t| t.rotation)
    .map_or(0.0, |angle| angle as f32 / 60_000.0);
  let quarter_turn = !shape_local_extents
    && !source.is_connector
    && (source.shape_rotation_deg - authored_rotation).rem_euclid(180.0) == 90.0;
  let (w, h) = if quarter_turn {
    (source.height, source.width)
  } else {
    (source.width, source.height)
  };
  let x = source.x + (source.width - w) / 2.0;
  let y = source.y + (source.height - h) / 2.0;
  properties.transform2_d = Some(Box::new(a::Transform2D {
    offset: Some(a::Offset {
      x: emu(x),
      y: emu(y),
    }),
    extents: Some(a::Extents {
      cx: emu(w),
      cy: emu(h),
    }),
    rotation: Some((source.shape_rotation_deg * 60_000.0).round() as i32),
    ..properties
      .transform2_d
      .as_deref()
      .cloned()
      .unwrap_or_default()
  }));
  if properties.shape_properties_choice1.is_none() {
    properties.shape_properties_choice1 = source
      .preset_geometry
      .clone()
      .map(dsp::ShapePropertiesChoice::PresetGeometry);
  }
  let connector = source.is_connector
    && source.connector_dimension == dgm::ConnectorDimensionValues::OneDimension;
  if !source.draw_geometry || connector {
    properties.shape_properties_choice2 =
      Some(dsp::ShapePropertiesChoice2::NoFill(a::NoFill::default()));
  } else if properties.shape_properties_choice2.is_none()
    && !source.style.as_deref().is_some_and(|style| {
      context
        .styles
        .theme_fills
        .get(style.fill_reference.index as usize)
        .is_some()
    })
  {
    properties.shape_properties_choice2 = Some(dsp::ShapePropertiesChoice2::SolidFill(Box::new(
      a::SolidFill {
        solid_fill_choice: Some(a::SolidFillChoice::RgbColorModelHex(rgb_color(
          source.fill,
          source.fill_opacity,
        ))),
        ..Default::default()
      },
    )));
  }
  if !source.draw_geometry {
    properties.outline = Some(Box::new(a::Outline {
      outline_choice1: Some(a::OutlineChoice::NoFill(a::NoFill::default())),
      ..Default::default()
    }));
  }
  let shape_style = source.style.as_deref().map(|style| {
    let mut style = dsp::ShapeStyle {
      line_reference: style.line_reference.clone(),
      fill_reference: style.fill_reference.clone(),
      effect_reference: style.effect_reference.clone(),
      font_reference: style.font_reference.clone(),
    };
    style.fill_reference.fill_reference_choice = Some(a::FillReferenceChoice::RgbColorModelHex(
      rgb_color(source.fill, source.fill_opacity),
    ));
    if let Some(color) = source.line_fill {
      style.line_reference.line_reference_choice = Some(a::LineReferenceChoice::RgbColorModelHex(
        rgb_color(color, source.line_opacity),
      ));
    }
    if let Some(color) = source.text_fill {
      style.font_reference.font_reference_choice = Some(a::FontReferenceChoice::RgbColorModelHex(
        rgb_color(color, 1.0),
      ));
    }
    Box::new(style)
  });
  let text_transform = (!source.text_body.is_empty())
    .then(|| {
      let width = f64::from(w) * 12_700.0;
      let height = f64::from(h) * 12_700.0;
      let text_rect = match properties.shape_properties_choice1.as_ref()? {
        dsp::ShapePropertiesChoice::PresetGeometry(preset) => {
          common::drawingml_preset_geometry::text_rectangle(preset, width, height)
        }
        dsp::ShapePropertiesChoice::CustomGeometry(custom) => {
          common::drawingml_custom_geometry::text_rectangle(custom, width, height)
        }
      }?;
      let center = kurbo::Point::new(width / 2.0, height / 2.0);
      let rotation = f64::from(source.shape_rotation_deg).to_radians();
      let reflection = shared::diagram_shape_reflection(properties.transform2_d.as_deref(), center);
      let text_center = Affine::rotate_about(rotation, center) * (reflection * text_rect.center());
      let relative_rotation = source.text_rotation_deg - source.shape_rotation_deg;
      let (tw, th) = if relative_rotation.rem_euclid(180.0) == 90.0 {
        (text_rect.height(), text_rect.width())
      } else {
        (text_rect.width(), text_rect.height())
      };
      Some(Box::new(dsp::Transform2D {
        offset: Some(a::Offset {
          x: emu(x + ((text_center.x - tw / 2.0) / 12_700.0) as f32),
          y: emu(y + ((text_center.y - th / 2.0) / 12_700.0) as f32),
        }),
        extents: Some(a::Extents {
          cx: CoordinateValue::Emu(tw.round() as i64),
          cy: CoordinateValue::Emu(th.round() as i64),
        }),
        rotation: Some((relative_rotation * 60_000.0).round() as i32),
        ..Default::default()
      }))
    })
    .flatten();
  let shape = dsp::Shape {
    model_id: "layout".into(),
    transform2_d: text_transform,
    shape_properties: Box::new(properties),
    shape_style,
    text_body: (!source.text_body.is_empty()).then(|| Box::new(text_body(source, scene))),
    ..Default::default()
  };
  let mut imported = drawingml_diagram_shape_shape(
    &shape,
    ShapeText {
      fill: source.text_fill,
      body: None,
    },
    ImagePlacement::Inline,
    DrawingMlGroupTransform::identity(),
    context,
  )?;
  // A diagram scene inherits the node's solid material on the side wall.
  // With zero extrusion Word leaves only the shadow at the same samples.
  if scene.is_some()
    && let Some(style) = imported.static3d.as_mut()
    && style.extrusion_color.is_none()
    && let Some(common::Fill::Solid(paint)) = imported.fill_override.as_deref()
  {
    style.extrusion_color = Some(common::drawingml_3d::Static3dColor {
      color: RgbColor {
        r: paint.r,
        g: paint.g,
        b: paint.b,
      },
      alpha: paint.a,
    });
  }
  if connector {
    // The imported shape still carries its xfrm rotation. Express its already
    // directed connector path in that local frame before the host draws it.
    let center = kurbo::Point::new(f64::from(w) / 2.0, f64::from(h) / 2.0);
    let local = Affine::rotate_about(-f64::from(imported.rotation_deg).to_radians(), center)
      * Affine::translate((-f64::from(source.x), -f64::from(source.y)));
    let commands =
      common::drawingml_geometry::transform_commands(source.connector_commands(), local);
    imported.geometry = InlineShapeGeometry::Path {
      paths: vec![common::DrawingPath {
        commands,
        fill_mode: common::DrawingPathFillMode::None,
        ..Default::default()
      }],
      outline: None,
      preset: None,
    };
    if let Some(stroke) = imported.stroke_override.as_deref_mut() {
      source.apply_connector_ends(stroke);
    }
  }
  if imported.text_box_blocks.is_empty() {
    return Some(imported);
  }
  if !source.text_body.auto_fit {
    for (block, paragraph) in imported
      .text_box_blocks
      .iter_mut()
      .zip(&source.text_body.paragraphs)
    {
      if let Block::Paragraph(target) = block {
        apply_generated_bullet_indents(
          target,
          paragraph.paragraph_properties.as_deref(),
          paragraph.synthesized_bullet_left_margin,
          paragraph.synthesized_bullet_indent,
        );
      }
    }
  }
  let grouped_insets =
    source.font_sync_group.is_some() && source.text_body.fitted_margins.iter().any(Option::is_some);
  if source.text_body.auto_fit || grouped_insets {
    let maximum_font_size_pt = imported
      .text_box_blocks
      .iter()
      .filter_map(|block| {
        if let Block::Paragraph(paragraph) = block {
          Some(paragraph.base_style.font_size_pt)
        } else {
          None
        }
      })
      .fold(0.0_f32, f32::max);
    let frame = imported.diagram_text_frame.get_or_insert_with(|| {
      Box::new(DiagramTextFrame {
        offset_x_pt: 0.0,
        offset_y_pt: 0.0,
        width_pt: imported.width_pt,
        height_pt: imported.height_pt,
        rotation_deg: source.text_rotation_deg,
        flip_vertical: false,
        auto_fit: None,
      })
    });
    frame.auto_fit = Some(DiagramTextAutoFit {
      fit_text: source.text_body.auto_fit,
      maximum_font_size_pt,
      minimum_font_size_pt: source.minimum_font_size_pt.unwrap_or(1.0),
      sync_group: source.font_sync_group.clone(),
      fitted_margins: source.text_body.fitted_margins,
      paragraphs: source
        .text_body
        .paragraphs
        .iter()
        .map(|paragraph| DiagramAutoFitParagraph {
          properties: paragraph.paragraph_properties.clone(),
          synthesized_bullet_left_margin: paragraph.synthesized_bullet_left_margin,
          synthesized_bullet_indent: paragraph.synthesized_bullet_indent,
        })
        .collect(),
    });
  }
  Some(imported)
}

pub(super) fn apply_generated_bullet_indents(
  paragraph: &mut Paragraph,
  properties: Option<&a::ParagraphProperties>,
  generated_margin: bool,
  generated_indent: bool,
) {
  let Some(properties) = properties.filter(|_| generated_margin || generated_indent) else {
    return;
  };
  // Word emits hanging indents in 1/16-inch steps at these font sizes.
  // Explicit DrawingML distances remain in points regardless of the fitted size.
  let size = paragraph.base_style.font_size_pt;
  let steps = [12.0, 16.0, 20.0, 28.0].partition_point(|threshold| size >= *threshold) + 1;
  let step = steps as f32 * 4.5;
  let left = properties.left_margin.unwrap_or_default();
  let margin = if generated_margin {
    step * (left / shared::SMARTART_TX_BULLET_INDENT_EMU) as f32
  } else {
    units::emu_to_points(i64::from(left))
  };
  let indent = if generated_indent {
    -step
  } else {
    units::emu_to_points(i64::from(properties.indent.unwrap_or_default()))
  };
  paragraph.format.indent_left_pt = margin.max(-indent);
  paragraph.format.first_line_indent_pt = indent;
}

fn shape_properties(source: dgm::ShapeProperties) -> dsp::ShapeProperties {
  dsp::ShapeProperties {
    black_white_mode: source.black_white_mode,
    transform2_d: source.transform2_d,
    shape_properties_choice1: source.shape_properties_choice1.map(|value| match value {
      dgm::ShapePropertiesChoice::CustomGeometry(value) => {
        dsp::ShapePropertiesChoice::CustomGeometry(value)
      }
      dgm::ShapePropertiesChoice::PresetGeometry(value) => {
        dsp::ShapePropertiesChoice::PresetGeometry(value)
      }
    }),
    shape_properties_choice2: source.shape_properties_choice2.map(|value| match value {
      dgm::ShapePropertiesChoice2::NoFill(value) => dsp::ShapePropertiesChoice2::NoFill(value),
      dgm::ShapePropertiesChoice2::SolidFill(value) => {
        dsp::ShapePropertiesChoice2::SolidFill(value)
      }
      dgm::ShapePropertiesChoice2::GradientFill(value) => {
        dsp::ShapePropertiesChoice2::GradientFill(value)
      }
      dgm::ShapePropertiesChoice2::BlipFill(value) => dsp::ShapePropertiesChoice2::BlipFill(value),
      dgm::ShapePropertiesChoice2::PatternFill(value) => {
        dsp::ShapePropertiesChoice2::PatternFill(value)
      }
      dgm::ShapePropertiesChoice2::GroupFill => dsp::ShapePropertiesChoice2::GroupFill,
    }),
    outline: source.outline,
    shape_properties_choice3: source.shape_properties_choice3.map(|value| match value {
      dgm::ShapePropertiesChoice3::EffectList(value) => {
        dsp::ShapePropertiesChoice3::EffectList(value)
      }
      dgm::ShapePropertiesChoice3::EffectDag(value) => {
        dsp::ShapePropertiesChoice3::EffectDag(value)
      }
    }),
    scene3_d_type: source.scene3_d_type,
    shape3_d_type: source.shape3_d_type,
    shape_properties_extension_list: source.shape_properties_extension_list,
  }
}

fn text_body(shape: &shared::DiagramShape, scene: Option<&a::Scene3DType>) -> dsp::TextBody {
  let mut body_properties = shape.text_body.body_properties.clone().unwrap_or_default();
  if let Some(scene) = scene
    && let Some(a::BodyPropertiesChoice2::Shape3DType(surface)) =
      &mut body_properties.body_properties_choice2
  {
    // The group camera projects the text with its panel. Word raises the
    // face from the panel's Z by the text depth. Changing the label's own
    // camera or Z leaves that face in place.
    body_properties.scene3_d_type = Some(Box::new(scene.clone()));
    surface.z = shape
      .shape_properties
      .as_deref()
      .and_then(|p| p.shape3_d_type.as_deref())
      .and_then(|s| s.z);
    common::drawingml_3d::anchor_text_shape_at_extrusion_base(surface);
  }
  dsp::TextBody {
    body_properties,
    list_style: shape.text_body.list_style.clone(),
    paragraph: shape
      .text_body
      .paragraphs
      .iter()
      .map(|paragraph| {
        let mut properties = paragraph.paragraph_properties.clone();
        // Word materializes an unformatted empty data paragraph at 36 pt.
        // The same mark survives changes to the canvas and the layout's
        // primary/secondary font limits. Explicit end marks override it.
        let default_size = if paragraph.runs.is_empty() {
          Some(36.0)
        } else {
          shape.font_size_pt
        };
        if let Some(size) = default_size {
          let properties = properties.get_or_insert_with(Default::default);
          properties
            .default_run_properties
            .get_or_insert_with(Default::default)
            .font_size
            .get_or_insert((size * 100.0).round() as i32);
        }
        a::Paragraph {
          paragraph_properties: properties,
          end_paragraph_run_properties: paragraph.end_paragraph_run_properties.clone(),
          paragraph_choice: paragraph
            .runs
            .iter()
            .map(|run| match run.kind {
              shared::DiagramTextRunKind::Break => a::ParagraphChoice::Break(Box::new(a::Break {
                run_properties: run.run_properties.clone(),
              })),
              shared::DiagramTextRunKind::Field => a::ParagraphChoice::Field(Box::new(a::Field {
                r#type: run.field_type.clone(),
                run_properties: run.run_properties.clone(),
                paragraph_properties: run.field_paragraph_properties.clone(),
                text: Some(run.text.clone()),
                ..Default::default()
              })),
              _ => a::ParagraphChoice::Run(Box::new(a::Run {
                run_properties: run.run_properties.clone(),
                text: run.text.clone(),
              })),
            })
            .collect(),
          ..Default::default()
        }
      })
      .collect(),
  }
}

pub(super) fn apply_paragraph_spacing(
  paragraph: &mut Paragraph,
  properties: &a::ParagraphProperties,
  first: bool,
  last: bool,
) {
  // ECMA-376 §21.1.2.2.5/10/11: percentage line spacing is relative to the
  // natural line; standard paragraph-spacing percentages refer to text size.
  // Word SmartArt retains the legacy 1.2em basis independently of lnSpc.
  // Native fixed-font controls also retain it with explicit compatLnSpc=false;
  // PowerPoint's standard/compatible switch therefore cannot be copied here.
  // The same legacy text-cell basis is documented by [MS-PPT] §2.2.20.
  // Reversing 12 pt and 24 pt runs preserves the paragraph gap in Word.
  let font_size_pt = paragraph
    .inlines
    .iter()
    .filter_map(|item| match item {
      InlineItem::Text(run) => Some(run.style.font_size_pt),
      _ => None,
    })
    .fold(paragraph.base_style.font_size_pt, f32::max);
  let paragraph_spacing_basis = font_size_pt * 1.2;
  let format = &mut paragraph.format;
  if let Some(spacing) = properties
    .line_spacing
    .as_ref()
    .and_then(|spacing| spacing.line_spacing_choice.as_ref())
  {
    let (value, rule) = match spacing {
      a::LineSpacingChoice::SpacingPercent(spacing) => {
        (spacing.val.as_ratio() as f32, LineHeightRule::Auto)
      }
      a::LineSpacingChoice::SpacingPoints(spacing) => (
        sdk_units::points100_to_points(spacing.val) as f32,
        LineHeightRule::Exact,
      ),
    };
    format.line_height_pt = Some(value);
    format.line_height_rule = rule;
    format.line_height_set = true;
  }
  // Word SmartArt suppresses the first paragraph's preceding space and the
  // last paragraph's following space, independently of vertical anchoring.
  if !first
    && let Some(spacing) = properties
      .space_before
      .as_ref()
      .and_then(|spacing| spacing.space_before_choice.as_ref())
  {
    format.spacing_before_pt = match spacing {
      a::SpaceBeforeChoice::SpacingPercent(spacing) => {
        paragraph_spacing_basis * spacing.val.as_ratio() as f32
      }
      a::SpaceBeforeChoice::SpacingPoints(spacing) => {
        sdk_units::points100_to_points(spacing.val) as f32
      }
    };
    format.spacing_before_set = true;
  }
  if !last
    && let Some(spacing) = properties
      .space_after
      .as_ref()
      .and_then(|spacing| spacing.space_after_choice.as_ref())
  {
    format.spacing_after_pt = match spacing {
      a::SpaceAfterChoice::SpacingPercent(spacing) => {
        paragraph_spacing_basis * spacing.val.as_ratio() as f32
      }
      a::SpaceAfterChoice::SpacingPoints(spacing) => {
        sdk_units::points100_to_points(spacing.val) as f32
      }
    };
    format.spacing_after_set = true;
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn frame_only_diagram_wraps_the_visible_background_and_inside_pen() {
    let data = dgm::DataModelRoot {
      background: Some(Default::default()),
      ..Default::default()
    };
    // These four sides come from Word re-saving the same 275.1 × 155.95 pt
    // inline diagram with a 9 pt left margin in the original effectExtent.
    for (width, inside, pen_alpha, fill_alpha, expected) in [
      (3.0, true, 255, 0, [1.5, 1.5, 0.0, 0.05]),
      (18.0, true, 255, 0, [4.5, 4.5, 2.4, 3.05]),
      (18.0, false, 0, 128, [3.0, 3.0, 0.9, 1.55]),
      (18.0, false, 0, 0, [0.0; 4]),
    ] {
      let paint = WordprocessingCanvasBackgroundPaint {
        fill_override: Some(common::Fill::Solid(common::Color {
          a: fill_alpha,
          ..Default::default()
        })),
        stroke_override: Some(common::Stroke {
          width: common::Pt(width),
          alignment: inside.then_some(common::StrokeAlignment::Inside),
          color: common::Color {
            a: pen_alpha,
            ..Default::default()
          },
          ..Default::default()
        }),
        ..Default::default()
      };
      let e = frame_only_effect_extent(&data, &[], 275.1, 155.95, &paint).unwrap();
      assert_eq!([e.left_pt, e.top_pt, e.right_pt, e.bottom_pt], expected);
    }
  }

  #[test]
  fn generated_diagram_effect_frame_keeps_unresolved_external_paint() {
    let stored = DrawingEffectExtent {
      left_pt: 3.0,
      top_pt: 5.0,
      right_pt: 7.0,
      bottom_pt: 9.0,
    };
    let paint = WordprocessingCanvasBackgroundPaint::default();
    let root = dgm::LayoutNode {
      layout_node_choice: vec![dgm::LayoutNodeChoice::Algorithm(Box::new(dgm::Algorithm {
        r#type: dgm::AlgorithmValues::Composite,
        ..Default::default()
      }))],
      ..Default::default()
    };
    let mut shape = chart_shape(100.0, 50.0, 0.0, ImagePlacement::Inline, None);
    shape.offset_x_pt = 20.0;
    shape.offset_y_pt = 10.0;
    let extent = |shape: &InlineShape| {
      generated_effect_extent(
        &[InlineItem::Shape(shape.clone())],
        &root,
        120.0,
        60.0,
        stored,
        &paint,
      )
    };
    assert_eq!(extent(&shape).left_pt, 0.0);
    shape.offset_x_pt = -1.0;
    assert_eq!(extent(&shape).left_pt, stored.left_pt);
    shape.offset_x_pt = 20.0;
    shape.rotation_deg = 30.0;
    assert_eq!(extent(&shape).top_pt, stored.top_pt);
    shape.rotation_deg = 0.0;
    shape.effects = Some(common::DrawingEffectSource::List {
      source: Box::new(a::EffectList::default()),
      resolved: None,
    });
    assert_eq!(extent(&shape).right_pt, stored.right_pt);
    shape.effects = Some(common::DrawingEffectSource::List {
      source: Box::new(a::EffectList::default()),
      resolved: Some(common::drawingml_image_effects::ImageEffectContainer {
        kind: common::drawingml_image_effects::ImageEffectContainerKind::Sibling,
        effects: Vec::new(),
      }),
    });
    assert_eq!(extent(&shape).bottom_pt, 0.0);
  }

  #[test]
  fn smartart_kerning_default_keeps_the_drawingml_cascade() {
    let styles = StylesCatalog {
      doc_default_run: TextStyle {
        kerning_minimum_size_pt: Some(f32::INFINITY),
        ..Default::default()
      },
      ..Default::default()
    };
    for (list, paragraph, run, expected) in [
      ("", "", "", 12.0),
      (
        "<a:lvl1pPr><a:defRPr kern=\"2400\"/></a:lvl1pPr>",
        "",
        "",
        24.0,
      ),
      (
        "<a:lvl1pPr><a:defRPr kern=\"2400\"/></a:lvl1pPr>",
        "<a:pPr><a:defRPr kern=\"3600\"/></a:pPr>",
        "",
        36.0,
      ),
      (
        "<a:lvl1pPr><a:defRPr kern=\"2400\"/></a:lvl1pPr>",
        "<a:pPr><a:defRPr kern=\"3600\"/></a:pPr>",
        "kern=\"0\"",
        f32::INFINITY,
      ),
    ] {
      let shape = dsp::Shape::from_bytes(format!(r#"<dsp:sp xmlns:dsp="http://schemas.microsoft.com/office/drawing/2008/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" modelId="1"><dsp:nvSpPr><dsp:cNvPr id="1" name="kerning"/><dsp:cNvSpPr/></dsp:nvSpPr><dsp:spPr/><dsp:txBody><a:bodyPr/><a:lstStyle>{list}</a:lstStyle><a:p>{paragraph}<a:r><a:rPr {run}/><a:t>AVATAR</a:t></a:r></a:p></dsp:txBody></dsp:sp>"#).as_bytes()).unwrap();
      let body = drawingml_diagram_shape_text_box(&shape, &styles, Default::default()).unwrap();
      let Block::Paragraph(paragraph) = &body.blocks[0] else {
        panic!("SmartArt paragraph");
      };
      assert_eq!(paragraph.base_style.kerning_minimum_size_pt, Some(expected));
      let InlineItem::Text(run) = &paragraph.inlines[0] else {
        panic!("SmartArt run");
      };
      assert_eq!(run.style.kerning_minimum_size_pt, Some(expected));
    }
  }

  #[test]
  fn smartart_line_default_preserves_explicit_and_inherited_widths() {
    let styles = StylesCatalog {
      theme_lines: ThemeLineStyles {
        outlines: vec![a::Outline::from_bytes(br#"<a:ln xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" w="25400"><a:solidFill><a:srgbClr val="000000"/></a:solidFill></a:ln>"#).unwrap()],
      },
      ..Default::default()
    };
    for (line, reference, expected) in [
      (
        "<a:ln><a:solidFill><a:srgbClr val=\"123456\"/></a:solidFill></a:ln>",
        0,
        Some(0.75),
      ),
      (
        "<a:ln w=\"0\"><a:solidFill><a:srgbClr val=\"123456\"/></a:solidFill></a:ln>",
        0,
        Some(0.0),
      ),
      (
        "<a:ln w=\"38100\"><a:solidFill><a:srgbClr val=\"123456\"/></a:solidFill></a:ln>",
        0,
        Some(3.0),
      ),
      (
        "<a:ln><a:solidFill><a:srgbClr val=\"123456\"/></a:solidFill></a:ln>",
        1,
        Some(2.0),
      ),
      ("<a:ln><a:noFill/></a:ln>", 1, None),
      ("", 0, None),
    ] {
      let shape = dsp::Shape::from_bytes(format!(r#"<dsp:sp xmlns:dsp="http://schemas.microsoft.com/office/drawing/2008/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" modelId="1"><dsp:nvSpPr><dsp:cNvPr id="1" name="outline"/><dsp:cNvSpPr/></dsp:nvSpPr><dsp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="914400"/></a:xfrm><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill>{line}</dsp:spPr><dsp:style><a:lnRef idx="{reference}"/><a:fillRef idx="0"/><a:effectRef idx="0"/><a:fontRef idx="minor"/></dsp:style></dsp:sp>"#).as_bytes()).unwrap();
      let imported = drawingml_diagram_shape_shape(
        &shape,
        Default::default(),
        ImagePlacement::Inline,
        DrawingMlGroupTransform::identity(),
        DrawingShapeImportContext {
          effect_extent: DrawingEffectExtent::default(),
          styles: &styles,
          images: &ImageCatalog::default(),
          hyperlinks: &HyperlinkCatalog::default(),
          wordprocessing_canvas_has_background_paint: false,
        },
      )
      .unwrap();
      assert_eq!(
        imported
          .stroke_override
          .as_ref()
          .map(|stroke| stroke.width.0),
        expected
      );
      assert_eq!(imported.stroke.map(|stroke| stroke.width_pt), expected);
    }
  }

  #[test]
  fn smartart_paragraph_spacing_keeps_percent_and_point_owners() {
    for (line, expected, rule) in [
      ("<a:spcPct val=\"90000\"/>", 0.9, LineHeightRule::Auto),
      ("<a:spcPts val=\"1800\"/>", 18.0, LineHeightRule::Exact),
    ] {
      let properties = a::ParagraphProperties::from_bytes(format!(r#"<a:pPr xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:lnSpc>{line}</a:lnSpc><a:spcBef><a:spcPct val="25000"/></a:spcBef><a:spcAft><a:spcPts val="300"/></a:spcAft></a:pPr>"#).as_bytes()).unwrap();
      for (first, last) in [(true, true), (false, false)] {
        let mut paragraph = text_paragraph(
          Vec::new(),
          TextStyle {
            font_size_pt: 9.0,
            ..Default::default()
          },
        );
        apply_paragraph_spacing(&mut paragraph, &properties, first, last);
        let format = &paragraph.format;
        assert_eq!(format.line_height_pt, Some(expected));
        assert_eq!(format.line_height_rule, rule);
        assert!((format.spacing_before_pt - if first { 0.0 } else { 2.7 }).abs() < 0.00001);
        assert_eq!(format.spacing_after_pt, if last { 0.0 } else { 3.0 });
      }
    }
  }

  #[test]
  fn smartart_theme_effect_reference_yields_to_direct_effect_lists() {
    let effect_styles = a::EffectStyleList::from_bytes(
      br#"<a:effectStyleLst xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:effectStyle><a:effectLst><a:outerShdw dist="12700"><a:schemeClr val="phClr"/></a:outerShdw></a:effectLst></a:effectStyle></a:effectStyleLst>"#,
    )
    .unwrap();
    let styles = StylesCatalog {
      theme_effects: ThemeEffectStyles {
        styles: effect_styles.effect_style,
      },
      ..Default::default()
    };
    for (direct, inherited) in [("", true), ("<a:effectLst/>", false)] {
      let xml = format!(
        r#"<dsp:sp xmlns:dsp="http://schemas.microsoft.com/office/drawing/2008/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" modelId="1"><dsp:nvSpPr><dsp:cNvPr id="1" name="effect test"/><dsp:cNvSpPr/></dsp:nvSpPr><dsp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="914400"/></a:xfrm><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill>{direct}</dsp:spPr><dsp:style><a:lnRef idx="0"/><a:fillRef idx="0"/><a:effectRef idx="1"><a:srgbClr val="123456"/></a:effectRef><a:fontRef idx="minor"/></dsp:style></dsp:sp>"#
      );
      let shape = dsp::Shape::from_bytes(xml.as_bytes()).unwrap();
      let imported = drawingml_diagram_shape_shape(
        &shape,
        Default::default(),
        ImagePlacement::Inline,
        DrawingMlGroupTransform::identity(),
        DrawingShapeImportContext {
          effect_extent: DrawingEffectExtent::default(),
          styles: &styles,
          images: &ImageCatalog::default(),
          hyperlinks: &HyperlinkCatalog::default(),
          wordprocessing_canvas_has_background_paint: false,
        },
      )
      .unwrap();
      let Some(common::DrawingEffectSource::List {
        resolved: Some(effects),
        ..
      }) = imported.effects
      else {
        panic!("resolved direct or inherited effect list");
      };
      assert_eq!(!effects.effects.is_empty(), inherited);
      if inherited {
        assert!(effects.effects.iter().any(|effect| matches!(
          effect,
          common::drawingml_image_effects::ImageEffect::OuterShadow { color, .. }
            if color.color == RgbColor { r: 0x12, g: 0x34, b: 0x56 }
        )));
      }
    }
  }

  fn diagram_catalog(count: usize) -> ImageCatalog {
    let mut points = String::from(
      r#"<dgm:pt modelId="0" type="doc"/><dgm:pt modelId="100" type="pres"><dgm:prSet presAssocID="0" presName="diagram"/></dgm:pt>"#,
    );
    let mut connections = String::from(
      r#"<dgm:cxn modelId="0" type="presOf" srcId="0" destId="100" srcOrd="0" destOrd="0"/>"#,
    );
    for i in 1..=count {
      let presentation = 100 + i;
      points.push_str(&format!(
        r#"<dgm:pt modelId="{i}"/><dgm:pt modelId="{presentation}" type="pres"><dgm:prSet presAssocID="{i}" presName="node" presStyleLbl="node0"/></dgm:pt>"#,
      ));
      connections.push_str(&format!(
        r#"<dgm:cxn modelId="{i}" type="parOf" srcId="0" destId="{i}" srcOrd="{i}" destOrd="0"/><dgm:cxn modelId="{presentation}" type="presOf" srcId="{i}" destId="{presentation}" srcOrd="0" destOrd="0"/><dgm:cxn modelId="{}" type="presParOf" srcId="100" destId="{presentation}" srcOrd="{i}" destOrd="0"/>"#,
        200 + i,
      ));
    }
    let data = dgm::DataModelRoot::from_bytes(format!(
      r#"<dgm:dataModel xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram"><dgm:ptLst>{points}</dgm:ptLst><dgm:cxnLst>{connections}</dgm:cxnLst></dgm:dataModel>"#,
    ).as_bytes()).expect("diagram data");
    let layout = dgm::LayoutDefinition::from_bytes(
      br#"
      <dgm:layoutDef xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram">
        <dgm:layoutNode name="diagram">
          <dgm:alg type="lin"><dgm:param type="linDir" val="fromL"/></dgm:alg>
          <dgm:shape/><dgm:presOf/>
          <dgm:forEach axis="ch" ptType="node"><dgm:layoutNode name="node">
            <dgm:alg type="tx"/><dgm:shape type="rect"/><dgm:presOf axis="self" ptType="node"/>
          </dgm:layoutNode></dgm:forEach>
        </dgm:layoutNode>
      </dgm:layoutDef>"#,
    )
    .expect("diagram layout");
    let colors = dgm::ColorsDefinition::from_bytes(br#"
      <dgm:colorsDef xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
        <dgm:styleLbl name="node0"><dgm:fillClrLst><a:srgbClr val="123456"><a:alpha val="50000"/></a:srgbClr></dgm:fillClrLst></dgm:styleLbl>
      </dgm:colorsDef>"#).expect("diagram colors");
    ImageCatalog {
      diagram_data_by_relationship_id: HashMap::from([(
        "data".into(),
        package::DiagramResource {
          root: data,
          images: ImageCatalog::default(),
        },
      )]),
      diagram_layouts_by_relationship_id: HashMap::from([("layout".into(), layout)]),
      diagram_colors_by_relationship_id: HashMap::from([("colors".into(), colors)]),
      ..Default::default()
    }
  }

  fn import(catalog: &ImageCatalog) -> Vec<InlineItem> {
    drawing_diagram_shapes(
      &dgm::RelationshipIds {
        data_part: "data".into(),
        layout_part: "layout".into(),
        color_part: "colors".into(),
        ..Default::default()
      },
      ImagePlacement::Inline,
      DrawingMlGroupTransform::identity().with_fallback_size(Some((120.0, 60.0))),
      DrawingShapeImportContext {
        effect_extent: DrawingEffectExtent {
          left_pt: 3.0,
          ..Default::default()
        },
        styles: &StylesCatalog::default(),
        images: catalog,
        hyperlinks: &HyperlinkCatalog::default(),
        wordprocessing_canvas_has_background_paint: false,
      },
    )
    .expect("diagram import")
  }

  #[test]
  fn smartart_without_persisted_drawing_imports_model_children_in_one_host() {
    for count in [2, 3] {
      let items = import(&diagram_catalog(count));
      let [InlineItem::Shape(host)] = items.as_slice() else {
        panic!("one host owns wp:extent");
      };
      assert_eq!(
        (host.width_pt, host.height_pt, host.effect_left_pt),
        (120.0, 60.0, 3.0),
        "a flow layout keeps its unresolved enclosure independently of child containment"
      );
      assert!(host.wordprocessing_canvas_host);
      let children = host.canvas_children.as_ref().expect("layout children");
      assert_eq!(children.len(), count);
      let mut prior_x = None;
      for child in children {
        let InlineItem::Shape(child) = child else {
          panic!("rectangle child");
        };
        assert!(child.width_pt > 0.0 && child.height_pt > 0.0);
        assert_eq!(
          child.effect_left_pt, 0.0,
          "wp effects apply only to the host"
        );
        assert_eq!(
          child.fill_color,
          Some(RgbColor {
            r: 0x12,
            g: 0x34,
            b: 0x56
          })
        );
        let Some(common::Fill::Solid(fill)) = child.fill_override.as_deref() else {
          panic!("resolved fill");
        };
        assert_eq!(fill.a, 128);
        if let Some(x) = prior_x {
          assert!(child.offset_x_pt > x);
        }
        prior_x = Some(child.offset_x_pt);
      }
    }
  }

  #[test]
  fn persisted_smartart_drawing_precedes_available_layout_model() {
    let mut catalog = diagram_catalog(3);
    let extension = dgm::DataModelExtensionList::from_bytes(br#"
      <dgm:extLst xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:dsp="http://schemas.microsoft.com/office/drawing/2008/diagram">
        <a:ext uri="{C3380CC4-5D6E-409C-BE32-E72D297353CC}"><dsp:dataModelExt relId="drawing"/></a:ext>
      </dgm:extLst>"#).expect("persisted drawing extension");
    catalog
      .diagram_data_by_relationship_id
      .get_mut("data")
      .expect("data")
      .root
      .data_model_extension_list = Some(extension);
    let drawing = dsp::Drawing::from_bytes(br#"
      <dsp:drawing xmlns:dsp="http://schemas.microsoft.com/office/drawing/2008/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
        <dsp:spTree><dsp:nvGrpSpPr><dsp:cNvPr id="0" name="diagram"/><dsp:cNvGrpSpPr/></dsp:nvGrpSpPr><dsp:grpSpPr/>
          <dsp:sp modelId="1"><dsp:nvSpPr><dsp:cNvPr id="1" name="persisted rectangle"/><dsp:cNvSpPr/></dsp:nvSpPr><dsp:spPr>
            <a:xfrm><a:off x="12700" y="25400"/><a:ext cx="152400" cy="101600"/></a:xfrm>
            <a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill>
          </dsp:spPr></dsp:sp>
        </dsp:spTree>
      </dsp:drawing>"#).expect("persisted drawing");
    catalog.diagram_drawings_by_relationship_id.insert(
      "drawing".into(),
      package::DiagramResource {
        root: drawing,
        images: ImageCatalog::default(),
      },
    );
    let items = import(&catalog);
    let [InlineItem::Shape(host)] = items.as_slice() else {
      panic!("one persisted diagram host");
    };
    assert_eq!(
      (host.width_pt, host.height_pt, host.effect_left_pt),
      (120.0, 60.0, 3.0)
    );
    let [InlineItem::Shape(shape)] = host.canvas_children.as_deref().unwrap() else {
      panic!("persisted shape, not the three regenerated model nodes");
    };
    assert_eq!(
      shape.effect_left_pt, 0.0,
      "effect extent belongs to the host"
    );
    assert_eq!((shape.width_pt, shape.height_pt), (12.0, 8.0));
    assert_eq!((shape.offset_x_pt, shape.offset_y_pt), (1.0, 2.0));
    assert_eq!(shape.fill_color, Some(RgbColor { r: 255, g: 0, b: 0 }));
  }

  #[test]
  fn persisted_smartart_images_resolve_in_the_drawing_part_only() {
    let mut catalog = diagram_catalog(3);
    let image = |bytes: &'static [u8]| crate::docx::package::ImageResource {
      data: Bytes::from_static(bytes),
      content_type: Some("image/png".into()),
    };
    catalog
      .by_relationship_id
      .insert("rId1".into(), image(b"main story image"));
    let data = catalog
      .diagram_data_by_relationship_id
      .get_mut("data")
      .unwrap();
    data.root.background = Some(Box::new(
      dgm::Background::from_bytes(
        br#"<dgm:bg xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram"
        xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
        xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <a:blipFill><a:blip r:embed="rId1"/><a:stretch><a:fillRect/></a:stretch></a:blipFill>
      </dgm:bg>"#,
      )
      .unwrap(),
    ));
    data
      .images
      .by_relationship_id
      .insert("rId1".into(), image(b"diagram background"));
    let drawing = dsp::Drawing::from_bytes(
      br#"<dsp:drawing xmlns:dsp="http://schemas.microsoft.com/office/drawing/2008/diagram"
        xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
        xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <dsp:spTree><dsp:nvGrpSpPr><dsp:cNvPr id="0" name="diagram"/>
          <dsp:cNvGrpSpPr/></dsp:nvGrpSpPr><dsp:grpSpPr/>
          <dsp:sp modelId="1"><dsp:nvSpPr><dsp:cNvPr id="1" name="picture"/>
            <dsp:cNvSpPr/></dsp:nvSpPr><dsp:spPr>
            <a:xfrm><a:off x="12700" y="25400"/><a:ext cx="152400" cy="101600"/></a:xfrm>
            <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
            <a:blipFill><a:blip r:embed="rId1"/><a:stretch><a:fillRect/></a:stretch></a:blipFill>
          </dsp:spPr></dsp:sp>
        </dsp:spTree>
      </dsp:drawing>"#,
    )
    .unwrap();
    for (id, bytes) in [
      ("first", Some(b"first drawing image".as_slice())),
      ("second", Some(b"second drawing image".as_slice())),
      ("missing", None),
    ] {
      let images = ImageCatalog {
        by_relationship_id: bytes
          .map(|bytes| ("rId1".into(), image(bytes)))
          .into_iter()
          .collect(),
        ..Default::default()
      };
      catalog.diagram_drawings_by_relationship_id.insert(
        id.into(),
        package::DiagramResource {
          root: drawing.clone(),
          images,
        },
      );
      catalog
        .diagram_data_by_relationship_id
        .get_mut("data")
        .unwrap()
        .root.data_model_extension_list = Some(
        dgm::DataModelExtensionList::from_bytes(format!(
          r#"<dgm:extLst xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:dsp="http://schemas.microsoft.com/office/drawing/2008/diagram">
            <a:ext uri="{{C3380CC4-5D6E-409C-BE32-E72D297353CC}}"><dsp:dataModelExt relId="{id}"/></a:ext>
          </dgm:extLst>"#,
        ).as_bytes()).unwrap(),
      );
      let items = import(&catalog);
      let [InlineItem::Shape(host)] = items.as_slice() else {
        panic!("one inline drawing owner");
      };
      let [InlineItem::Shape(background), children @ ..] = host.canvas_children.as_deref().unwrap()
      else {
        panic!("expected the diagram background before the drawing children");
      };
      assert_eq!(
        background.fill_image.as_ref().unwrap().data.as_ref(),
        b"diagram background"
      );
      if bytes.is_none() {
        assert!(
          children.is_empty(),
          "an unresolved, otherwise unpainted child must not borrow the main story image"
        );
        continue;
      }
      let [InlineItem::Shape(child)] = children else {
        panic!("persisted picture child: {id}");
      };
      assert_eq!(
        child.fill_image.as_ref().map(|fill| fill.data.as_ref()),
        bytes,
        "part-scoped relationship {id} must not alias another drawing or the main story"
      );
    }
  }
}
