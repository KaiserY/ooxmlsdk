use super::*;
use common::drawingml_3d as scene;
use common::drawingml_image_effects as effects;
use common::drawingml_shape_raster as raster;
use kurbo::Shape as _;
use std::ops::Range;

/// A text body with a common material is one solid in the
/// presentation scene. Its runs share the camera window and effect surface.
pub(super) fn render(
  items: &[PageItem],
  metrics: &mut TextMetrics,
  profile: PptxFixedOutputProfile,
) -> Option<(ImageItem, common::Rect)> {
  let PageItem::Text(first) = items.first()? else {
    return None;
  };
  let style = first.style.drawingml_text_static3d.as_ref()?;
  let projection = scene::camera_projection(&style.scene, 0.0);
  if (style.scene.camera.preset != a::PresetCameraValues::OrthographicFront
    && !projection.has_oblique_shear())
    || !text_3d_requires_surface(&style.scene, &style.shape)
  {
    return None;
  }
  let frontal = scene::projection_preserves_source_plane_coverage(projection);
  let printer_dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let mut graph =
    first
      .style
      .drawingml_text_effects
      .clone()
      .unwrap_or(effects::ImageEffectContainer {
        kind: effects::ImageEffectContainerKind::Sibling,
        effects: Vec::new(),
      });
  let reflection = items.iter().any(|item| {
    matches!(item, PageItem::Text(text) if text.style.drawingml_text_effects.as_ref().is_some_and(effects::contains_reflection))
  });
  // A transparent shadow contributes no padding to the camera or printer frame.
  if let [effects::ImageEffect::OuterShadow { color, .. }, _] = graph.effects.as_slice()
    && color.alpha == 0
    && effects::unchanged_foreground_backdrop(&graph).is_some()
  {
    graph.effects.clear();
  }
  let unadorned_front = frontal && graph.effects.is_empty() && !reflection;
  let mut commands = Vec::new();
  let mut sources = Vec::with_capacity(items.len());
  let mut portions: Vec<ReflectionPortion<'_>> = Vec::new();
  let mut solid_fill = true;
  for item in items {
    let PageItem::Text(text) = item else {
      return None;
    };
    let glyph_paint = text.style.pdf_glyph_outline_options.as_deref();
    if text.style.drawingml_text_static3d.as_ref() != Some(style)
      || (!reflection && text.style.drawingml_text_effects != first.style.drawingml_text_effects)
      || text.style.color != first.style.color
      || glyph_paint.is_some_and(|paint| {
        paint.fill.as_ref().is_some_and(|fill| !opaque_brush(fill))
          || paint.image_fill.is_some()
          || paint.outline_stroke.is_some()
          || paint.outline_fill.is_some()
          || paint.transform.is_some()
      })
      || (!reflection
        && !graph.effects.is_empty()
        && (text.line_height_pt != first.line_height_pt
          || text.style.font_family != first.style.font_family
          || text.style.bold != first.style.bold
          || text.style.italic != first.style.italic))
      || text.style.opacity != 1.0
      || text.style.rotation_deg != 0.0
      || (text.style.outline_color.is_some() && text.style.outline_width_pt > 0.0)
      || text.style.underline
      || text.style.strikethrough
      || text.hyperlink_url != first.hyperlink_url
      || pptx_text_preserves_semantic_overlay(text)
    {
      return None;
    }
    solid_fill &= glyph_paint.is_none_or(|paint| paint.fill.is_none());
    let mut run = common_text_run(text.clone());
    // In a frontal 3D text body the RTL recording origin of a Western run
    // is one printer dot to the right of its layout origin.
    if unadorned_front
      && text.paragraph_bidi
      && text
        .style
        .resolved_bidi_level
        .is_none_or(|level| level == 0)
    {
      run.origin.x.0 += printer_dot;
    }
    let start = commands.len();
    let source = if glyph_paint.is_some_and(|paint| paint.text_warp.is_some()) {
      if run.text.chars().all(char::is_whitespace) {
        continue;
      }
      // The envelope deforms the physical outline as well as its paint.
      // Build it once and give the same path to the material and the mesh.
      let path = raster::warped_text_effect_source(&run, metrics)?;
      commands.extend_from_slice(&path.commands);
      common::DisplayItem::Path(path)
    } else {
      commands.extend(raster::powerpoint_text_shadow_commands(&run, metrics)?);
      common::DisplayItem::Text(Box::new(run))
    };
    if reflection && start != commands.len() {
      if let Some(last) = portions.last_mut()
        && last.text.style.drawingml_text_effects == text.style.drawingml_text_effects
        && last.text.y_pt == text.y_pt
        && last.text.line_height_pt == text.line_height_pt
        && metrics.same_powerpoint_paint_font(&last.text.style, &text.style)
      {
        last.commands.end = commands.len();
      } else {
        portions.push(ReflectionPortion {
          text,
          commands: start..commands.len(),
        });
      }
    }
    sources.push(source);
  }
  if commands.is_empty() {
    return None;
  }
  let ink = glyph_bounds(&commands);
  let density = profile.pixels_per_point();
  // Unshadowed outlines at six sub-dot positions enclose the outward-rounded
  // glyph bounds in two additional printer dots on each edge.
  let guard = 2.0 * printer_dot;
  // PowerPoint rotates the complete ink rectangle about its center. The vertex
  // depths include the back face, so the extrusion can extend past either edge.
  let projected = scene::powerpoint_text_projected_bounds(
    projection,
    &style.shape,
    ink.size.width.0,
    ink.size.height.0,
    None,
  );
  let projected = effect_bounds(ink.origin, projected);
  let reflections = reflection_sources(
    &portions, &commands, ink, projected, projection, style, metrics,
  )?;
  let effects::EffectOutputBounds {
    left_pt: mut left,
    top_pt: mut top,
    right_pt: mut right,
    bottom_pt: mut bottom,
  } = projected;
  let shadow_backdrop = if reflection {
    for (_, reflection) in &reflections {
      if let Some(reflection) = reflection {
        left = left.min(reflection.output.left_pt);
        top = top.min(reflection.output.top_pt);
        right = right.max(reflection.output.right_pt);
        bottom = bottom.max(reflection.output.bottom_pt);
      }
    }
    graph.effects.clear();
    None
  } else if !graph.effects.is_empty() {
    normalize_character_shadow(&mut graph, first, metrics, true)?;
    let backdrop = effects::unchanged_foreground_backdrop(&graph)?;
    let shadow = effects::simple_outer_shadow_translation(&backdrop)?;
    let pt = units::POINTS_PER_CSS_PIXEL;
    let radius = shadow.blur_radius_px * pt;
    let dx = shadow.offset_x_px * pt;
    let dy = shadow.offset_y_px * pt;
    left += (dx - radius).min(0.0);
    top += (dy - radius).min(0.0);
    right += (dx + radius).max(0.0);
    bottom += (dy + radius).max(0.0);
    (frontal && !scene::material_has_opaque_alpha(style.shape.preset_material))
      .then_some((backdrop, dx, dy, radius))
  } else {
    None
  };
  // The camera retains the continuous padded ink rectangle. Only the PDF
  // placement, tile cuts and bitmap allocation enclose it on printer dots.
  let camera = common_rect(
    left - guard,
    top - guard,
    right - left + 2.0 * guard,
    bottom - top + 2.0 * guard,
  );
  // The frontal text recorder rounds the first row on the printer's
  // quarter-dot grid before enclosing it. The far edge rounds outward.
  let first_row = if unadorned_front {
    top + printer_dot / 8.0
  } else {
    top
  };
  let printer = [
    powerpoint_printer_edge(left, f64::floor) - guard,
    powerpoint_printer_edge(first_row, f64::floor) - guard,
    powerpoint_printer_edge(right, f64::ceil) + guard,
    powerpoint_printer_edge(bottom, f64::ceil) + guard,
  ];
  // The text device quantizes both edges to eighths of an output sample
  // before floor/ceil. Pitch, depth and sub-dot translations distinguish
  // this allocation from rounding the continuous camera span.
  let text_target = |density| {
    powerpoint_3d_target_from_window(
      camera,
      printer,
      density,
      super::PowerPoint3dRasterGrid::Subpixel,
    )
  };
  let target = text_target(density)?;
  // The fixed-output surface switches at 50 allocated samples on either
  // axis. A sub-dot translation alone can cross the boundary. The small
  // solid is painted on the 600-DPI printer before the PDF bitmap reduction.
  let (target, density) = if target.mapping.width_px.min(target.mapping.height_px) < 50 {
    let printer_density = units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH;
    (text_target(printer_density)?, printer_density)
  } else {
    (target, density)
  };
  // The tilted image window can lie inside the upright glyphs. Keep their
  // complete physical source until the camera has projected it. Its model
  // units are uniform even when the allocated image stretches the two axes.
  let rect = target.surface_bounds;
  let center = common_point(
    ink.origin.x.0 + 0.5 * ink.size.width.0,
    ink.origin.y.0 + 0.5 * ink.size.height.0,
  );
  let device_projection = target.project_uniform_model(projection, center, density, (0.0, 0.0));
  let pad = |pixels: f32| pixels.max(0.0).ceil() as u32;
  let pad_x = pad((rect.origin.x.0 - ink.origin.x.0) * density);
  let pad_y = pad((rect.origin.y.0 - ink.origin.y.0) * density);
  let pad_right = pad(
    (ink.origin.x.0 + ink.size.width.0 - rect.origin.x.0) * density
      - target.mapping.width_px as f32,
  );
  let pad_bottom = pad(
    (ink.origin.y.0 + ink.size.height.0 - rect.origin.y.0) * density
      - target.mapping.height_px as f32,
  );
  let device_mapping = raster::PageToRasterMapping {
    width_px: target
      .mapping
      .width_px
      .checked_add(pad_x)?
      .checked_add(pad_right)?,
    height_px: target
      .mapping
      .height_px
      .checked_add(pad_y)?
      .checked_add(pad_bottom)?,
    translate_x: target.mapping.translate_x + pad_x as f32,
    translate_y: target.mapping.translate_y + pad_y as f32,
    ..target.mapping
  };
  let mapping = raster::PageToRasterMapping {
    scale_x: density,
    scale_y: density,
    translate_x: -rect.origin.x.0 * density + pad_x as f32,
    translate_y: -rect.origin.y.0 * density + pad_y as f32,
    ..device_mapping
  };
  if u64::from(mapping.width_px) * u64::from(mapping.height_px) > 16_777_216 {
    return None;
  }
  let mut bitmap =
    raster::rasterize_vector_items_for_effects_with_mapping(&sources, &graph, density, mapping)?;
  let geometry = scene::Static3dTextGeometryPaths::from_page_path_with_mapping(&commands, mapping)?
    .with_uniform_paint_opacity(Some(1.0));
  let tiles = target.mesh_tiles().map(|grid| {
    grid.cropped(
      [-(pad_x as f32), -(pad_y as f32)],
      [device_mapping.width_px, device_mapping.height_px],
    )
  });
  let options = scene::Static3dRenderOptions {
    model_surface: Some(ink_surface(ink, mapping)),
    pixels_per_point: density,
    extrusion_color: style.extrusion_color,
    contour_color: style.contour_color,
  };
  let realization =
    scene::TextSurfaceRealizationPlan::new(&geometry, projection, &style.shape, options, density);
  let geometry = geometry.with_physical_realization(realization, density);
  let text_surface = scene::Static3dTextSurface {
    geometry: &geometry,
    front_fill_material: None,
    front_outline_material: None,
    front_outline_coverage: None,
    output: scene::Static3dTextOutput::MultisampleColor(tiles.as_ref()),
  };
  let needs_unlit_surface =
    reflection && !(solid_fill && uniform_reflection_paint(style, projection, first.style.color));
  let flat_face = !scene::powerpoint_text_has_solid_depth(&style.shape);
  let render_surface = |image: &mut image::RgbaImage, unlit| {
    let (mut unlit_scene, mut unlit_shape);
    let (camera_scene, shape) = if unlit {
      unlit_scene = (*style.scene).clone();
      unlit_shape = (*style.shape).clone();
      // Tilted flat text and reflection paint both retain their authored
      // colors. Only the physical foreground solid responds to the light rig.
      unlit_scene.light_rig.rig = a::LightRigValues::Flat;
      unlit_shape.preset_material = Some(a::PresetMaterialTypeValues::Matte);
      (&unlit_scene, &unlit_shape)
    } else {
      (&*style.scene, &*style.shape)
    };
    scene::apply_static_3d_text_with_outline_material(
      image,
      text_surface,
      camera_scene,
      device_projection,
      shape,
      options,
    );
  };
  let unlit = (needs_unlit_surface && !flat_face).then(|| {
    let mut image = bitmap.image.clone();
    render_surface(&mut image, true);
    image
  });
  let effect_scale = density * units::POINTS_PER_CSS_PIXEL;
  let surface = ink_surface(ink, device_mapping);
  render_surface(&mut bitmap.image, flat_face);
  if reflection {
    let paint = if needs_unlit_surface {
      ReflectionPaint::Raster(unlit.as_ref().unwrap_or(&bitmap.image))
    } else {
      ReflectionPaint::Solid(first.style.color)
    };
    bitmap.image = compose_reflections(
      &bitmap.image,
      paint,
      reflections,
      device_mapping,
      tiles.as_ref(),
    )?;
  } else if let Some((backdrop, dx, dy, radius)) = shadow_backdrop {
    let caster = common::PathItem {
      bounds: ink,
      commands,
      closed: true,
      fill: common::Fill::Solid(common_rgb(first.style.color, 1.0)),
      ..Default::default()
    };
    let mut shadow = frontal_shadow(caster, backdrop, (dx, dy), radius, device_mapping, density)?;
    effects::composite_source_over(&mut shadow, &bitmap.image);
    bitmap.image = shadow;
  } else if !graph.effects.is_empty() {
    effects::scale_container_pixel_lengths(&mut graph, effect_scale);
    effects::apply_container_to_padded_image_with_sources(
      &mut bitmap.image,
      &graph,
      surface.left_px,
      surface.top_px,
      surface.width_px,
      surface.height_px,
      Default::default(),
    );
  }
  if mapping.width_px != target.mapping.width_px || mapping.height_px != target.mapping.height_px {
    bitmap.image = image::imageops::crop_imm(
      &bitmap.image,
      pad_x,
      pad_y,
      target.mapping.width_px,
      target.mapping.height_px,
    )
    .to_image();
  }
  let mut png = Vec::new();
  PngEncoder::new(&mut png)
    .write_image(
      bitmap.image.as_raw(),
      bitmap.image.width(),
      bitmap.image.height(),
      ColorType::Rgba8.into(),
    )
    .ok()?;
  let image_bounds = powerpoint_sampled_image_bounds(
    target.display_bounds,
    target.mapping.width_px,
    target.mapping.height_px,
    density,
  );
  let mut item = png_image_item(png.into(), image_bounds);
  item.content_type = Some("application/vnd.ooxmlsdk.powerpoint-text-3d+png".into());
  item.blip_compression_state = common::BlipCompressionState::NotApplicable;
  item.hyperlink_url = first.hyperlink_url.clone();
  Some((item, rect))
}

/// A translucent solid casts its full glyph outline before lighting. The
/// shadow has its own texture, sized to the blurred ink. Translating it on
/// the page must not change the texel grid or filter the silhouette twice.
fn frontal_shadow(
  caster: common::PathItem<'static>,
  mut backdrop: effects::ImageEffectContainer,
  (dx, dy): (f32, f32),
  radius: f32,
  target: raster::PageToRasterMapping,
  density: f32,
) -> Option<image::RgbaImage> {
  let ink = caster.bounds;
  let source = common_rect(
    ink.origin.x.0 - radius,
    ink.origin.y.0 - radius,
    ink.size.width.0 + 2. * radius,
    ink.size.height.0 + 2. * radius,
  );
  let transform = kurbo::Affine::translate((f64::from(dx), f64::from(dy)));
  let plan = scene::ProjectedBackdrop::in_page(source, transform).texture_plan(target, density)?;
  let [effects::ImageEffect::OuterShadow { distance_px, .. }] = backdrop.effects.as_mut_slice()
  else {
    return None;
  };
  *distance_px = 0.;
  let mapping = plan.mapping;
  let mut shadow =
    raster::rasterize_powerpoint_effect_paint(vec![common::DisplayItem::Path(caster)], mapping)?;
  let css = units::CSS_PIXELS_PER_INCH / units::POINTS_PER_INCH;
  let bounds = effects::ImageEffectContentBounds {
    left_px: radius * css,
    top_px: radius * css,
    width_px: ink.size.width.0 * css,
    height_px: ink.size.height.0 * css,
  };
  effects::apply_container_to_padded_image_with_sources_on_raster(
    &mut shadow,
    &backdrop,
    bounds.into(),
    Default::default(),
    effects::EffectRasterScale {
      x: mapping.scale_x / css,
      y: mapping.scale_y / css,
    },
  )?;
  plan.project_multisampled(&shadow)
}

/// Excel draws a zero-depth text face, its pen and its character shadow
/// onto one texture. The camera projects that texture into the sheet clip.
pub(super) fn worksheet_plane(
  text: &TextItem,
  metrics: &mut TextMetrics,
  profile: PptxFixedOutputProfile,
  clip: common::Rect,
) -> Option<ImageItem> {
  let style = text.style.drawingml_text_static3d.as_ref()?;
  if scene::powerpoint_text_has_solid_depth(&style.shape) || text.style.rotation_deg != 0.0 {
    return None;
  }
  let run = common_text_run(text.clone());
  let path = raster::warped_text_effect_source(&run, metrics)
    .or_else(|| raster::text_effect_path(&run, metrics))?;
  let ink = path.bounds;
  let source = common::DisplayItem::Path(path);
  let pen = text.style.outline_width_pt;
  let outset = |distance: f32| {
    common_rect(
      ink.origin.x.0 - distance,
      ink.origin.y.0 - distance,
      ink.size.width.0 + 2.0 * distance,
      ink.size.height.0 + 2.0 * distance,
    )
  };
  // The paint boundary follows the centered pen. Excel reserves its full
  // width on each edge of the allocation (also for a pen without a shadow).
  let paint = outset(0.5 * pen);
  let face = outset(pen);
  let camera = scene::powerpoint_fixed_output_camera_projection(
    &style.scene,
    0.0,
    ink.size.width.0,
    ink.size.height.0,
  );
  let mut texture = face;
  let mut shadow_bounds = None;
  let mut graph = text.style.drawingml_text_effects.clone();
  if let Some(graph) = &mut graph {
    let backdrop = effects::unchanged_foreground_backdrop(graph)?;
    effects::simple_outer_shadow_translation(&backdrop)?;
    normalize_character_shadow(graph, text, metrics, false)?;
    let effect = picture_camera_paint_bounds(paint, graph)?;
    // The two drawables own distinct extents. Combining their rectangles
    // before a tilted projection would include otherwise empty corners.
    shadow_bounds = Some(effect);
    let left = texture.origin.x.0.min(effect.origin.x.0);
    let top = texture.origin.y.0.min(effect.origin.y.0);
    let right =
      (texture.origin.x.0 + texture.size.width.0).max(effect.origin.x.0 + effect.size.width.0);
    let bottom =
      (texture.origin.y.0 + texture.size.height.0).max(effect.origin.y.0 + effect.size.height.0);
    texture = common_rect(left, top, right - left, bottom - top);
  }
  let density = profile.pixels_per_point();
  // Place the expanded texture's center in camera space. Perspective then
  // divides local coordinates about that center. A shifted character shadow
  // changes this viewport even when neither glyphs nor camera have moved.
  let cx = texture.origin.x.0 - ink.origin.x.0 + (texture.size.width.0 - ink.size.width.0) * 0.5;
  let cy = texture.origin.y.0 - ink.origin.y.0 + (texture.size.height.0 - ink.size.height.0) * 0.5;
  let mut parallel = camera;
  parallel.parallel = true;
  let (px, py) = scene::project_local(parallel, cx, cy, 0.0, ink.size.width.0, ink.size.height.0);
  let shift = (px - cx, py - cy);
  let projected_shadow = shadow_bounds.map(|bounds| {
    project_paint_bounds(
      texture,
      bounds,
      camera.with_viewport_translation_px(shift.0, shift.1),
      &style.shape,
    )
  });
  let (target, camera) = projected_solid_target(
    texture,
    face,
    projected_shadow,
    camera,
    ProjectedSolidSource::Worksheet { clip, shift },
    &style.shape,
    density,
  )?;
  let plan = scene::BackdropTexturePlan::new(
    texture,
    target.mapping,
    ink_surface(texture, target.mapping),
    camera,
    style
      .shape
      .z
      .map_or(0.0, |v| units::emu_to_points(v.to_emu())),
    density,
  )?;
  let mapping = plan.mapping;
  let mut image = raster::rasterize_vector_items_at_mapping(
    &[source],
    mapping,
    raster::RasterPrimitiveAntialiasing::OfficeAntiAlias8x4PixelOffsetHalf,
  )?;
  if let Some(graph) = graph {
    let css = units::CSS_PIXELS_PER_INCH / units::POINTS_PER_INCH;
    let bounds = effects::ImageEffectContentBounds {
      left_px: (paint.origin.x.0 - texture.origin.x.0) * css,
      top_px: (paint.origin.y.0 - texture.origin.y.0) * css,
      width_px: paint.size.width.0 * css,
      height_px: paint.size.height.0 * css,
    };
    effects::apply_container_to_padded_image_with_sources_on_raster(
      &mut image,
      &graph,
      bounds.into(),
      Default::default(),
      effects::EffectRasterScale {
        x: mapping.scale_x / css,
        y: mapping.scale_y / css,
      },
    )?;
  }
  let mut image =
    powerpoint_text_effect_image(&plan.project(&image)?, target.display_bounds, text)?;
  image.alt_text = Some(text.text.clone());
  image.content_type = Some("application/vnd.ooxmlsdk.powerpoint-text-3d+png".into());
  Some(image)
}

fn opaque_brush(fill: &common::Fill<'_>) -> bool {
  match fill {
    common::Fill::Gradient(gradient) => {
      !gradient.stops.is_empty() && gradient.stops.iter().all(|stop| stop.color.a == u8::MAX)
    }
    // The mesh supplies its own coverage. A tiled JPEG has no alpha
    // plane to combine with that coverage.
    common::Fill::Texture(texture) => matches!(
      image::guess_format(&texture.bytes),
      Ok(image::ImageFormat::Jpeg)
    ),
    _ => false,
  }
}

fn uniform_reflection_paint(
  style: &scene::Static3dStyle,
  projection: scene::Static3dProjection,
  fill: RgbColor,
) -> bool {
  // On a front-facing opaque solid, the unlit fill can reuse the resolved
  // coverage when the contour and fill have the same paint.
  projection.page_roll_degrees().is_some()
    && scene::material_has_opaque_alpha(style.shape.preset_material)
    && style.shape.preset_material != Some(a::PresetMaterialTypeValues::LegacyWireframe)
    && (style
      .shape
      .contour_width
      .is_none_or(|width| width.to_emu() == 0)
      || style
        .contour_color
        .map_or(RgbColor { r: 0, g: 0, b: 0 }, |paint| paint.color)
        == fill)
}

struct ReflectionPortion<'a> {
  text: &'a TextItem,
  commands: Range<usize>,
}

struct Reflection {
  graph: effects::ImageEffectContainer,
  output: effects::EffectOutputBounds,
}

#[derive(Clone, Copy)]
enum ReflectionPaint<'a> {
  Solid(RgbColor),
  Raster(&'a image::RgbaImage),
}

fn normalize_character_shadow(
  graph: &mut effects::ImageEffectContainer,
  text: &TextItem,
  metrics: &mut TextMetrics,
  printer_ascent: bool,
) -> Option<()> {
  // The fixed-output character recorder normalizes blur and distance
  // independently. Each length retains its own printer-device intercept.
  let ascent = text.line_height_pt * metrics.windows_ascent_fraction(&*text.style, None)?;
  // PowerPoint records the formatter ascent in printer dots before
  // deriving the character effect scale. Excel retains the continuous ascent.
  let ascent = if printer_ascent {
    units::quantize_points_to_office_print_grid(ascent)
  } else {
    ascent
  };
  let scale = effects::text_geometry_render_scale(ascent);
  let effects::ImageEffect::OuterShadow {
    blur_radius_px,
    distance_px,
    ..
  } = graph.effects.first_mut()?
  else {
    return None;
  };
  *blur_radius_px *= effects::fixed_output_text_shadow_length_scale(*blur_radius_px, scale);
  *distance_px *= effects::fixed_output_text_shadow_length_scale(*distance_px, scale);
  Some(())
}

fn glyph_bounds(commands: &[common::PathCommand]) -> common::Rect {
  let bounds = common::text_warp_projection::common_commands_to_bez_path(commands).bounding_box();
  common_rect(
    bounds.x0 as f32,
    bounds.y0 as f32,
    bounds.width() as f32,
    bounds.height() as f32,
  )
}

fn ink_surface(ink: common::Rect, mapping: raster::PageToRasterMapping) -> scene::Static3dSurface {
  scene::Static3dSurface {
    left_px: ink.origin.x.0 * mapping.scale_x + mapping.translate_x,
    top_px: ink.origin.y.0 * mapping.scale_y + mapping.translate_y,
    width_px: ink.size.width.0 * mapping.scale_x,
    height_px: ink.size.height.0 * mapping.scale_y,
  }
}

fn effect_bounds(
  origin: common::Point,
  projected: scene::Static3dOutputBounds,
) -> effects::EffectOutputBounds {
  effects::EffectOutputBounds {
    left_pt: origin.x.0 + projected.left_pt,
    top_pt: origin.y.0 + projected.top_pt,
    right_pt: origin.x.0 + projected.right_pt,
    bottom_pt: origin.y.0 + projected.bottom_pt,
  }
}

fn reflection_sources(
  portions: &[ReflectionPortion<'_>],
  commands: &[common::PathCommand],
  ink: common::Rect,
  projected_body: effects::EffectOutputBounds,
  projection: scene::Static3dProjection,
  style: &scene::Static3dStyle,
  metrics: &mut TextMetrics,
) -> Option<Vec<(effects::EffectOutputBounds, Option<Reflection>)>> {
  portions
    .iter()
    .map(|portion| {
      let paint = if portions.len() == 1 {
        projected_body
      } else {
        let bounds = glyph_bounds(&commands[portion.commands.clone()]);
        let left = bounds.origin.x.0 - ink.origin.x.0;
        let top = bounds.origin.y.0 - ink.origin.y.0;
        let projected = scene::powerpoint_text_projected_bounds(
          projection,
          &style.shape,
          ink.size.width.0,
          ink.size.height.0,
          Some(scene::Static3dOutputBounds {
            left_pt: left,
            top_pt: top,
            right_pt: left + bounds.size.width.0,
            bottom_pt: top + bounds.size.height.0,
          }),
        );
        effect_bounds(ink.origin, projected)
      };
      let Some(graph) = portion
        .text
        .style
        .drawingml_text_effects
        .as_ref()
        .filter(|graph| !graph.effects.is_empty())
      else {
        return Some((paint, None));
      };
      let mut graph = effects::unchanged_foreground_backdrop(graph)?;
      // Each reflection uses its own physical baseline, including character
      // bullets whose font metrics differ from the adjacent line of text.
      configure_powerpoint_text_reflection(&mut graph, portion.text, metrics, paint.bottom_pt)?;
      match graph.effects.as_mut_slice() {
        [ImageEffect::Reflection(_)] => {}
        [
          shadow @ ImageEffect::OuterShadow { .. },
          ImageEffect::Reflection(reflection),
        ] => {
          let mut cast = effects::ImageEffectContainer {
            kind: effects::ImageEffectContainerKind::Sibling,
            effects: vec![shadow.clone()],
          };
          normalize_character_shadow(&mut cast, portion.text, metrics, true)?;
          effects::simple_outer_shadow_translation(&cast)?;
          let shadow = cast.effects.pop()?;
          // PowerPoint reflects the completed text and its caster. This
          // also includes the shadow's extent in the reflected window.
          graph.effects = vec![
            effects::reflect_effect_branches(
              vec![shadow.clone(), ImageEffect::Identity],
              *reflection,
            ),
            shadow,
          ];
        }
        _ => return None,
      }
      let output = effects::container_output_bounds_with_anchor(&graph, paint, paint)?;
      Some((paint, Some(Reflection { graph, output })))
    })
    .collect()
}

fn compose_reflections(
  foreground: &image::RgbaImage,
  reflection_paint: ReflectionPaint<'_>,
  sources: Vec<(effects::EffectOutputBounds, Option<Reflection>)>,
  mapping: raster::PageToRasterMapping,
  tiles: Option<&scene::PictureTileGrid>,
) -> Option<image::RgbaImage> {
  let map_point = |x, y| {
    (
      x * mapping.scale_x + mapping.translate_x,
      y * mapping.scale_y + mapping.translate_y,
    )
  };
  let ranges =
    |bounds: effects::EffectOutputBounds, tiles: Option<&scene::PictureTileGrid>, guard: f32| {
      let point = |x, y| {
        let point = map_point(x, y);
        tiles.map_or(point, |tiles| tiles.surface_to_raster(point))
      };
      let (left, top) = point(bounds.left_pt, bounds.top_pt);
      let (right, bottom) = point(bounds.right_pt, bounds.bottom_pt);
      let axis = |near: f32, far: f32, extent: u32| {
        (near - guard).floor() as u32..((far + guard).ceil() as u32).min(extent)
      };
      [
        axis(left, right, foreground.width()),
        axis(top, bottom, foreground.height()),
      ]
    };
  let source_ranges: Vec<_> = sources
    .iter()
    .map(|(paint, _)| ranges(*paint, tiles, 0.0))
    .collect();
  let mut output = image::RgbaImage::new(foreground.width(), foreground.height());
  for (index, (paint, reflection)) in sources.into_iter().enumerate() {
    let Some(Reflection {
      mut graph,
      output: effect_output,
    }) = reflection
    else {
      continue;
    };
    let [source_x, source_y] = &source_ranges[index];
    if source_x.is_empty() || source_y.is_empty() {
      continue;
    }
    if source_ranges.iter().enumerate().any(|(other, range)| {
      other != index
        && [source_x, source_y]
          .iter()
          .zip(range)
          .all(|(a, b)| a.start < b.end && b.start < a.end)
    }) {
      // Source pixels from overlapping portions cannot be separated after the
      // mesh resolve. Retain the individual render in that case.
      return None;
    }
    let [effect_x, effect_y] = ranges(effect_output, None, 2.0);
    let left = source_x.start.min(effect_x.start);
    let top = source_y.start.min(effect_y.start);
    let right = source_x.end.max(effect_x.end);
    let bottom = source_y.end.max(effect_y.end);
    let mut layer = image::RgbaImage::new(right - left, bottom - top);
    for y in source_y.clone() {
      for x in source_x.clone() {
        let pixel = match reflection_paint {
          ReflectionPaint::Solid(color) => {
            image::Rgba([color.r, color.g, color.b, foreground.get_pixel(x, y)[3]])
          }
          ReflectionPaint::Raster(image) => *image.get_pixel(x, y),
        };
        layer.put_pixel(x - left, y - top, pixel);
      }
    }
    effects::scale_container_pixel_lengths(
      &mut graph,
      mapping.scale_y * units::POINTS_PER_CSS_PIXEL,
    );
    let (paint_left, paint_top) = map_point(paint.left_pt, paint.top_pt);
    effects::apply_container_to_padded_image_with_sources(
      &mut layer,
      &graph,
      paint_left - left as f32,
      paint_top - top as f32,
      (paint.right_pt - paint.left_pt) * mapping.scale_x,
      (paint.bottom_pt - paint.top_pt) * mapping.scale_y,
      Default::default(),
    );
    for (x, y, pixel) in layer.enumerate_pixels() {
      effects::source_over(output.get_pixel_mut(x + left, y + top), pixel);
    }
  }
  effects::composite_source_over(&mut output, foreground);
  Some(output)
}
