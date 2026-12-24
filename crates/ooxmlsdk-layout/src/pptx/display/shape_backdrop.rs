//! PowerPoint locates a shape backdrop in its effect plane and fits its bitmap on the page.
use super::{
  PowerPoint3dViewport, PowerPointStatic3dRasterTarget, ShapeEffectRasterContext, ShapeEffectText,
  common, common_rect, units,
};
use common::drawingml_3d::{self, ProjectedBackdrop, Static3dOutputBounds, Static3dProjection};
use common::drawingml_image_effects as effects;
use common::drawingml_shape_raster as raster;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

use common::drawingml_stroke as stroke;
use kurbo::{Affine, BezPath, Shape as _};

enum FlatShapeInk<'a> {
  Connector(&'a common::PathItem<'static>),
  Outline(BezPath),
}

impl<'a> FlatShapeInk<'a> {
  fn from_items(items: &'a [super::PageItem]) -> Option<Self> {
    if let [super::PageItem::Path(path)] = items
      && path
        .stroke
        .as_ref()
        .is_some_and(|pen| pen.head_end.is_some() || pen.tail_end.is_some())
    {
      return Some(Self::Connector(path));
    }
    let mut ink = BezPath::new();
    for item in items {
      let super::PageItem::Path(path) = item else {
        return None;
      };
      if !matches!(path.fill, common::Fill::None) {
        ink.extend(stroke::path_kurbo_elements(path));
      }
      if let Some(pen) = &path.stroke {
        ink.extend(stroke::solid_path_pen(path, pen)?);
      }
    }
    (!ink.is_empty()).then_some(Self::Outline(ink))
  }

  fn bounds(&self, transform: Affine) -> Option<common::Rect> {
    match self {
      Self::Connector(path) => stroke::slide_connector_cap_bounds(path, transform, 2.0),
      Self::Outline(ink) => {
        let r = (transform * ink).bounding_box();
        Some(common_rect(
          r.x0 as f32,
          r.y0 as f32,
          r.width() as f32,
          r.height() as f32,
        ))
      }
    }
  }
}

pub(super) struct ShapeBackdrop {
  pub target: PowerPointStatic3dRasterTarget,
  pub projection: Static3dProjection,
  pub layer: Option<BackdropLayer>,
  pub casts_front_text: bool,
}

pub(super) struct BackdropLayer {
  plane: ProjectedBackdrop,
  graph: effects::ImageEffectContainer,
  paint: common::Rect,
  source_transform: kurbo::Affine,
  texture_density: Option<f32>,
}

pub(super) fn worksheet_picture_glow_radius(
  context: ShapeEffectRasterContext<'_>,
  graph: &effects::ImageEffectContainer,
) -> Option<f32> {
  context.worksheet_clip()?;
  context.picture_path?;
  match super::simple_shape_glow(graph)? {
    effects::ImageEffect::Glow { radius_px, .. } => Some(radius_px * units::POINTS_PER_CSS_PIXEL),
    _ => None,
  }
}

impl ShapeBackdrop {
  pub fn new(
    context: ShapeEffectRasterContext<'_>,
    scene: &a::Scene3DType,
    camera: Static3dProjection,
    paint: effects::EffectOutputBounds,
    graph: &effects::ImageEffectContainer,
    label: &ShapeEffectText<'_>,
    frontal_line: bool,
  ) -> Option<Self> {
    let shape = context.shape3d?;
    let backdrop = scene.backdrop.as_deref();
    let frame = context.bounds;
    let page_rect = |r: effects::EffectOutputBounds| {
      common_rect(
        frame.origin.x.0 + r.left_pt,
        frame.origin.y.0 + r.top_pt,
        r.right_pt - r.left_pt,
        r.bottom_pt - r.top_pt,
      )
    };
    let solid = drawingml_3d::projected_region_output_bounds(
      camera,
      shape,
      frame.size.width.0,
      frame.size.height.0,
      Static3dOutputBounds {
        left_pt: paint.left_pt,
        top_pt: paint.top_pt,
        right_pt: paint.right_pt,
        bottom_pt: paint.bottom_pt,
      },
    );
    let mut bounds = kurbo::Rect::new(
      f64::from(frame.origin.x.0 + solid.left_pt),
      f64::from(frame.origin.y.0 + solid.top_pt),
      f64::from(frame.origin.x.0 + solid.right_pt),
      f64::from(frame.origin.y.0 + solid.bottom_pt),
    );
    let identity = graph.effects.is_empty()
      || matches!(
        graph.effects.as_slice(), [effects::ImageEffect::Container(foreground)]
          if foreground.effects.as_slice() == [effects::ImageEffect::Identity]
      );
    let picture_glow = worksheet_picture_glow_radius(context, graph);
    let texture_density = picture_glow.map(|radius| {
      // The projected caster realizes the half-radius outset in its
      // texture before the assembled scene is sampled for the PDF.
      raster::office_simple_glow_pixels_per_point(context.fixed_output.raster_dpi, radius * 0.5)
    });
    // A frontal camera sees the implicit plane in the shape's own XY coordinates.
    // Oblique implicit planes retain their existing depth resolution.
    if backdrop.is_none()
      && ((!drawingml_3d::projection_preserves_source_plane_coverage(camera)
        && picture_glow.is_none())
        || (identity && !drawingml_3d::shape_has_authored_depth(shape)))
    {
      return None;
    }
    let mut casts_front_text = false;
    let layer = if identity {
      // Without a shape shadow only painted character effects expand
      // the surface. Plain text remains a separate vector layer.
      if backdrop.is_none() && label.front_shadow_only {
        for item in &label.items {
          if let Some((text, Some(_))) = super::shadow_text_run(item)
            && let Some(shadow) = super::recorded_character_shadow(text)
          {
            bounds = bounds.union(shadow);
          }
        }
      }
      None
    } else {
      let ordered = effects::shape_spatial_effect_list(graph);
      let mut graph = effects::unchanged_foreground_backdrop(ordered.as_ref().unwrap_or(graph))?
        .without_bitmap_allocation_guards();
      // PowerPoint's signed shadow scale transforms the complete caster, including glow.
      // The blur retains its physical size on both axes.
      effects::use_word_picture_shadow_profile(&mut graph);
      if let Some((radius, density)) = picture_glow.zip(texture_density) {
        effects::use_office_finite_glow_profile(&mut graph);
        if let [
          effects::ImageEffect::Glow {
            spread_ratio,
            spread_kernel,
            ..
          },
        ] = graph.effects.as_mut_slice()
        {
          // The final texel bounds the caster outline and contributes its
          // own coverage when the texture is projected.
          *spread_ratio = (*spread_ratio - 1.0 / (radius * density).max(1.0)).max(0.0);
          *spread_kernel = effects::GlowSpreadKernel::FractionalAlphaOutset;
        }
      }
      let mut caster = paint;
      // A frontal 3-D leaf records padded character cells on its shadow
      // plane. Its solid mesh and the separately painted glyphs use their
      // own geometry. The padded cells reserve space for the glyph shadow.
      if backdrop.is_none()
        && effects::simple_outer_shadow_translation(&graph).is_some()
        && let Some(text) = label.shadow_recording_bounds()
      {
        let x = frame.origin.x.0;
        let y = frame.origin.y.0;
        caster.left_pt = caster.left_pt.min(text.x0 as f32 - x);
        caster.top_pt = caster.top_pt.min(text.y0 as f32 - y);
        caster.right_pt = caster.right_pt.max(text.x1 as f32 - x);
        caster.bottom_pt = caster.bottom_pt.max(text.y1 as f32 - y);
        casts_front_text = true;
      }
      let source = effects::container_output_bounds_with_anchor(&graph, caster, paint)?;
      let layer = ProjectedBackdrop::new(backdrop, camera, frame, page_rect(source))?;
      bounds = bounds.union(layer.bounds);
      layer.visible.then_some(BackdropLayer {
        plane: layer,
        graph,
        paint: page_rect(caster),
        source_transform: kurbo::Affine::IDENTITY,
        texture_density,
      })
    };
    let density = context.fixed_output.pixels_per_point();
    let worksheet_clip = context.worksheet_clip();
    let worksheet_bevel =
      (backdrop.is_none() && identity && drawingml_3d::shape_has_bevel_height(shape))
        .then(|| context.worksheet_bevel_geometry())
        .flatten();
    let outline_bounds = bounds;
    // The foreground bitmap encloses overhanging diagram glyphs even
    // though the label itself remains searchable vector text.
    if identity
      && backdrop.is_none()
      && !label.diagram_labels.is_empty()
      && let Some((left, top, right, bottom)) = super::text_items_ink_bounds(
        label.diagram_labels.iter().map(|l| &l.item),
        &mut super::TextMetrics::for_powerpoint_text(label.compatible_line_spacing),
      )
    {
      bounds = bounds.union(kurbo::Rect::new(
        left.into(),
        top.into(),
        right.into(),
        bottom.into(),
      ));
    }
    if let Some((_, _, Some(ink))) = worksheet_bevel {
      // Excel records the complete object bounds when it allocates a frontal
      // bevel sprite. The glyphs still paint separately as searchable text.
      bounds = bounds.union(ink);
    }
    if bounds == outline_bounds
      && let Some((clip, zoom, _)) = worksheet_bevel
      && let Some(mut target) = worksheet_frontal_bevel_target(
        bounds,
        clip,
        zoom,
        context.fixed_output.raster_dpi,
        context.page_size().height_pt,
      )
    {
      // Widen the pen and evaluate the bevel in the uniform model plane.
      // The captured viewport stretches the completed mesh on each axis.
      let uniform = target.render_density(density) / zoom;
      let center_x = frame.origin.x.0 + frame.size.width.0 * 0.5;
      let center_y = frame.origin.y.0 + frame.size.height.0 * 0.5;
      let x_scale = target.mapping.scale_x;
      let y_scale = target.mapping.scale_y;
      target.mapping.translate_x += center_x * (x_scale - uniform);
      target.mapping.translate_y += center_y * (y_scale - uniform);
      target.mapping.scale_x = uniform;
      target.mapping.scale_y = uniform;
      target.geometry_mapping = target.mapping;
      return Some(Self {
        target,
        projection: camera
          .with_viewport_scale(x_scale / uniform, y_scale / uniform)
          .with_model_to_page_scale(zoom),
        layer,
        casts_front_text,
      });
    }
    let frontal_foreground = backdrop.is_none() && identity && worksheet_clip.is_none();
    let viewport = if backdrop.is_some() {
      PowerPoint3dViewport::Shape
    } else if frontal_line || frontal_foreground {
      // Small frontal foregrounds are realized on the printer lattice
      // before reduction in both Print and Screen.
      PowerPoint3dViewport::FrontalPlane
    } else {
      PowerPoint3dViewport::FrontalShape
    };
    let mut target = viewport.target(
      common_rect(
        bounds.x0 as f32,
        bounds.y0 as f32,
        bounds.width() as f32,
        bounds.height() as f32,
      ),
      None,
      density,
    )?;
    if backdrop.is_none()
      && identity
      && target.compact_output_size.is_none()
      && worksheet_clip.is_some()
    {
      // Excel realizes ordinary solids inside the printed cells, giving a
      // continuation its own bitmap. A compact Screen solid first paints
      // at printer density and then reduces the completed scene.
      target = super::fixed_output_camera_target(
        bounds,
        drawingml_3d::fixed_output_camera_guard_pt(camera),
        density,
        worksheet_clip,
        false,
      )?;
      if bounds != outline_bounds {
        // The sprite allocated for overhanging text ends at the far sample
        // center. Its geometry and bitmap allocation keep their full spans.
        target.display_bounds.size.width.0 *= 1.0 - 0.5 / target.mapping.width_px as f32;
        target.display_bounds.size.height.0 *= 1.0 - 0.5 / target.mapping.height_px as f32;
      }
    } else if backdrop.is_none() {
      // Excel crops the completed shadow bitmap on the worksheet printer
      // clip. It uses the full extent of the allocated viewport.
      let worksheet_shadow = layer.is_some() && worksheet_clip.is_some();
      target = target.with_fixed_output_matrix(
        context.fixed_output,
        context.page_size().height_pt,
        worksheet_shadow,
      );
    }
    // Ordinary frontal shapes stretch the projected bevel onto the allocated
    // output grid. Compact filled shapes use their printer grid to compose
    // the surface and label together before reduction.
    let frontal_solid = frontal_foreground && target.compact_output_size.is_none();
    let (target, projection) =
      if drawingml_3d::shape_has_bevel_height(shape) && (frontal_line || frontal_solid) {
        target.with_uniform_model(camera, frame, density, (0.0, 0.0))
      } else {
        (target, camera)
      };
    Some(Self {
      target,
      projection,
      layer,
      casts_front_text,
    })
  }
}

fn worksheet_frontal_bevel_target(
  paint: kurbo::Rect,
  clip: common::Rect,
  zoom: f32,
  raster_dpi: f32,
  page_height: f32,
) -> Option<PowerPointStatic3dRasterTarget> {
  let dot = f64::from(units::POINTS_PER_INCH) / f64::from(units::OFFICE_FIXED_OUTPUT_DPI);
  let zoom = f64::from(zoom);
  if !zoom.is_finite() || zoom <= 0.0 {
    return None;
  }
  let step = dot * zoom;
  let origin = [f64::from(clip.origin.x.0), f64::from(clip.origin.y.0)];
  let extent = [f64::from(clip.size.width.0), f64::from(clip.size.height.0)];
  let low = [paint.x0, paint.y0];
  let high = [paint.x1, paint.y1];
  let guard_dots = 2.0;
  // GFX encloses ink on the unscaled worksheet device, adds two guard dots,
  // then intersects that printer rectangle with the current sheet page.
  let near: [f64; 2] = std::array::from_fn(|i| ((low[i] - origin[i]) / step).floor() - guard_dots);
  let far: [f64; 2] = std::array::from_fn(|i| ((high[i] - origin[i]) / step).ceil() + guard_dots);
  if (0..2).any(|i| low[i] < origin[i] || high[i] > origin[i] + extent[i] || high[i] <= low[i]) {
    return None;
  }
  let near_guard = near.map(|v| (guard_dots + v.min(0.0)).max(0.0));
  let near = near.map(|v| v.max(0.0));
  let limit: [f64; 2] = std::array::from_fn(|i| (extent[i] / step).round());
  let far_guard: [f64; 2] =
    std::array::from_fn(|i| (guard_dots + (limit[i] - far[i]).min(0.0)).max(0.0));
  let far: [f64; 2] = std::array::from_fn(|i| far[i].min(limit[i]));
  let span: [f64; 2] = std::array::from_fn(|i| far[i] - near[i]);
  let ratio = f64::from(raster_dpi) / f64::from(units::OFFICE_FIXED_OUTPUT_DPI);
  // TileIterator's snap_outward_cast admits differences of 1/16 pixel.
  let raster_near = |dot: f64, scale: f64| (dot * scale + 1.0 / 16.0).floor();
  let raster_extent =
    |i: usize, scale: f64| (far[i] * scale - 1.0 / 16.0).ceil() - raster_near(near[i], scale);
  let compact = (0..2).any(|i| raster_extent(i, ratio) < 50.0);
  let render_ratio = if compact { zoom } else { ratio };
  let size = std::array::from_fn(|i| raster_extent(i, render_ratio));
  let [width, height] = size;
  if width < 1.0 || height < 1.0 || width * height > 16_777_216.0 {
    return None;
  }
  let model_density = (render_ratio / dot) as f32;
  // Fit the mesh inside the guards that survive page clipping. Its
  // subpixel coverage is independent of the fractional placement on the page.
  let scale =
    |i: usize| (size[i] - (near_guard[i] + far_guard[i]) * render_ratio) / (high[i] - low[i]);
  let translate = |i: usize| (near_guard[i] * render_ratio - low[i] * scale(i)) as f32;
  let mapping = raster::PageToRasterMapping {
    width_px: width as u32,
    height_px: height as u32,
    scale_x: scale(0) as f32,
    scale_y: scale(1) as f32,
    translate_x: translate(0),
    translate_y: translate(1),
    text_hinting: None,
  };
  let position: [f32; 2] = std::array::from_fn(|i| (origin[i] + near[i] * step) as f32);
  let surface = common_rect(
    position[0],
    position[1],
    (span[0] * step) as f32,
    (span[1] * step) as f32,
  );
  let display = if compact {
    span.map(|dots| (dots * zoom - 0.5).max(0.5) * dot)
  } else {
    std::array::from_fn(|i| span[i] * step * (1.0 - 0.5 / raster_extent(i, ratio)))
  };
  // Excel truncates the displayed span at the requested DPI. Rounding
  // the intermediate printer bitmap first can drop a row in Screen mode.
  let compact_output_size =
    compact.then(|| display.map(|pt| (pt * ratio / dot).floor().max(1.0) as u32));
  let [left, top, width, height] = units::office_image_matrix_bounds(
    page_height,
    position[0],
    page_height - position[1] - display[1] as f32,
    display[0] as f32,
    display[1] as f32,
  );
  Some(PowerPointStatic3dRasterTarget {
    surface_bounds: surface,
    display_bounds: common_rect(left, top, width, height),
    printer_size: span.map(|dots| dots as i64),
    compact_output_size,
    model_density: Some(model_density),
    page_mapping: mapping,
    mapping,
    geometry_mapping: raster::PageToRasterMapping {
      translate_x: mapping.translate_x - 0.5,
      translate_y: mapping.translate_y - 0.5,
      ..mapping
    },
  })
}

impl BackdropLayer {
  pub(super) fn connector_reflection(
    path: &common::PathItem<'_>,
    rotation: kurbo::Affine,
    graph: &effects::ImageEffectContainer,
  ) -> Option<(common::Rect, Self)> {
    Self::reflection(
      rotation,
      rotation,
      Self::reflection_graph(graph)?,
      |transform| common::drawingml_stroke::slide_connector_cap_bounds(path, transform, 0.0),
    )
  }

  fn reflection_graph(
    graph: &effects::ImageEffectContainer,
  ) -> Option<effects::ImageEffectContainer> {
    if !matches!(
      graph.effects.as_slice(),
      [effects::ImageEffect::Reflection(_), _]
    ) {
      return None;
    }
    Some(effects::unchanged_foreground_backdrop(graph)?.without_bitmap_allocation_guards())
  }

  fn reflection(
    rotation: kurbo::Affine,
    page_from_source: kurbo::Affine,
    mut graph: effects::ImageEffectContainer,
    paint_bounds: impl Fn(kurbo::Affine) -> Option<common::Rect>,
  ) -> Option<(common::Rect, Self)> {
    let radius =
      effects::simple_reflection_blur_radius(&graph)? * crate::units::POINTS_PER_CSS_PIXEL;
    let [effects::ImageEffect::Reflection(effect)] = graph.effects.as_slice() else {
      return None;
    };
    let plane_transform = if effect.rotate_with_shape {
      rotation
    } else {
      kurbo::Affine::IDENTITY
    };
    let source_transform = plane_transform.inverse() * page_from_source;
    let paint = paint_bounds(source_transform)?;
    let t = effects::powerpoint_reflection_transform(effect, paint)?;
    let transform = kurbo::Affine::new([t.m11, t.m12, t.m21, t.m22, t.dx.0, t.dy.0].map(f64::from))
      * source_transform;
    let expanded = |r: common::Rect| {
      common_rect(
        r.origin.x.0 - radius,
        r.origin.y.0 - radius,
        r.size.width.0 + 2.0 * radius,
        r.size.height.0 + 2.0 * radius,
      )
    };
    let page = expanded(paint_bounds(plane_transform * transform)?);
    let texture = expanded(paint_bounds(transform)?);
    effects::configure_powerpoint_reflection(&mut graph);
    Some((
      page,
      Self {
        plane: ProjectedBackdrop::in_page(texture, plane_transform),
        graph,
        paint,
        source_transform,
        texture_density: None,
      },
    ))
  }

  pub(super) fn composite(
    &self,
    solid: &mut image::RgbaImage,
    items: &[common::DisplayItem<'static>],
    mapping: raster::PageToRasterMapping,
    density: f32,
  ) -> Option<()> {
    let mut layer = self.render(items, mapping, density)?;
    effects::composite_source_over(&mut layer, solid);
    *solid = layer;
    Some(())
  }

  fn render(
    &self,
    items: &[common::DisplayItem<'static>],
    mapping: raster::PageToRasterMapping,
    density: f32,
  ) -> Option<image::RgbaImage> {
    let plan = self
      .plane
      .texture_plan(mapping, self.texture_density.unwrap_or(density))?;
    let (working, x, y) = plan.working_mapping(self.paint)?;
    if !raster::fixed_output_effect_raster_size_fits(working.width_px, working.height_px) {
      return None;
    }
    let mut texture = raster::rasterize_transformed_vector_items_at_mapping(
      items,
      working,
      if self.texture_density.is_some()
        && raster::fixed_output_effect_raster_size_fits(
          working.width_px.saturating_mul(8),
          working.height_px.saturating_mul(4),
        )
      {
        // Thin metafile strokes must contribute to the glow caster even
        // when none of the low-resolution texture centers land on them.
        raster::RasterPrimitiveAntialiasing::OfficeAntiAlias8x4
      } else {
        raster::RasterPrimitiveAntialiasing::PerPrimitive
      },
      self.source_transform,
    )?;
    self.apply(&self.graph, &mut texture, working)?;
    let cropped = image::imageops::crop_imm(
      &texture,
      x,
      y,
      plan.mapping.width_px,
      plan.mapping.height_px,
    )
    .to_image();
    plan.project(&cropped)
  }

  fn apply(
    &self,
    graph: &effects::ImageEffectContainer,
    image: &mut image::RgbaImage,
    mapping: raster::PageToRasterMapping,
  ) -> Option<()> {
    let css = crate::units::CSS_PIXELS_PER_INCH / crate::units::POINTS_PER_INCH;
    let bounds = effects::ImageEffectContentBounds {
      left_px: (self.paint.origin.x.0 + mapping.translate_x / mapping.scale_x) * css,
      top_px: (self.paint.origin.y.0 + mapping.translate_y / mapping.scale_y) * css,
      width_px: self.paint.size.width.0 * css,
      height_px: self.paint.size.height.0 * css,
    };
    let mut geometry = effects::ImageEffectSourceGeometry::from(bounds);
    if let [effects::ImageEffect::Reflection(effect)] = graph.effects.as_slice() {
      geometry.ramp_height_px += effect.powerpoint_ramp_extension_px();
    }
    effects::apply_container_to_padded_image_with_sources_on_raster(
      image,
      graph,
      geometry,
      Default::default(),
      effects::EffectRasterScale {
        x: mapping.scale_x / css,
        y: mapping.scale_y / css,
      },
    )
  }

  pub(super) fn flat_reflection(
    items: &[super::PageItem],
    label: &[super::PageItem],
    context: super::ShapeEffectRasterContext<'_>,
    graph: &effects::ImageEffectContainer,
  ) -> Option<super::PageItem> {
    let graph = Self::reflection_graph(graph)?;
    let rotation = super::shape_rotation_about_center(context.bounds, context.rotation_degrees);
    let ink = FlatShapeInk::from_items(items)?;
    let (bounds, layer) = Self::reflection(rotation, Affine::IDENTITY, graph, |t| ink.bounds(t))?;
    let source: Vec<_> = items
      .iter()
      .cloned()
      .chain(label.iter().filter_map(super::effect_copy_item))
      .map(super::common_display_item)
      .collect();
    layer.flat_image(bounds, &source, context)
  }

  /// Flat PowerPoint reflects only the paint visible on the slide. The page
  /// clips the printer-dot window before its terminal half sample is removed.
  fn flat_image(
    &self,
    bounds: common::Rect,
    items: &[common::DisplayItem<'static>],
    context: super::ShapeEffectRasterContext<'_>,
  ) -> Option<super::PageItem> {
    let blur = effects::simple_reflection_blur_radius(&self.graph)?;
    let density = context
      .fixed_output
      .simple_shape_shadow_pixels_per_point(blur);
    let (sample, mapping) = flat_effect_target(
      bounds,
      blur * crate::units::POINTS_PER_CSS_PIXEL,
      density,
      context.page_clip(),
    )?;
    let source_density = context.fixed_output.pixels_per_point();
    let direct = || {
      let [effects::ImageEffect::Reflection(effect)] = self.graph.effects.as_slice() else {
        return None;
      };
      if effect.rotate_with_shape && context.rotation_degrees.rem_euclid(360.0) != 0.0 {
        return None;
      }
      // Paint straight into the page-aligned reflection, including the label.
      // The distant source and the space between it and the mirror need no bitmap.
      let mut graph = self.graph.clone();
      let transform = effects::bake_powerpoint_reflection_source_transform(&mut graph, self.paint)?;
      let (mut reflected, _) = raster::rasterize_powerpoint_transformed_backdrop_source(
        items,
        sample,
        transform,
        source_density,
        density,
      )?;
      self.apply(&graph, &mut reflected.image, mapping)?;
      Some(reflected.image)
    };
    let image = direct().or_else(|| self.render(items, mapping, source_density))?;
    super::shape_effect_image(&image, sample, Vec::new(), "image/png")
  }
}

/// Enclose the complete ink on the printer grid, clip to the slide, and
/// place the last half sample inside that extent. The soft edge keeps this
/// same surface for every inset radius.
fn flat_effect_target(
  bounds: common::Rect,
  blur_pt: f32,
  density: f32,
  clip: common::Rect,
) -> Option<(common::Rect, raster::PageToRasterMapping)> {
  let output = effects::EffectOutputBounds {
    left_pt: 0.0,
    top_pt: 0.0,
    right_pt: bounds.size.width.0,
    bottom_pt: bounds.size.height.0,
  };
  let sample = raster::office_shape_shadow_bitmap_sample_bounds(bounds, output, blur_pt, density);
  let sample = raster::clip_fixed_output_effect_sample(sample, blur_pt, density, clip);
  if sample.size.width.0 <= 0.0 || sample.size.height.0 <= 0.0 {
    return None;
  }
  let half = 0.5 / density;
  let (width, height) = (sample.size.width.0 + half, sample.size.height.0 + half);
  let (left, top) = (sample.origin.x.0, sample.origin.y.0);
  let w = raster::raster_pixel_extent(sample.size.width.0, density);
  let h = raster::raster_pixel_extent(sample.size.height.0, density);
  if !raster::fixed_output_effect_raster_size_fits(w, h) {
    return None;
  }
  let sx = w as f32 / width;
  let sy = h as f32 / height;
  let mapping = raster::PageToRasterMapping {
    width_px: w,
    height_px: h,
    scale_x: sx,
    scale_y: sy,
    translate_x: -left * sx,
    translate_y: -top * sy,
    text_hinting: None,
  };
  Some((sample, mapping))
}

pub(super) fn outlined_rectangle_shadow_clip(
  bounds: common::Rect,
  page: super::super::slide::SlideSize,
) -> Option<common::Rect> {
  // An opaque outlined rectangle covering three slide edges leaves one
  // rectangular clip for its shadow. Coverage uses the authored edges.
  // PowerPoint rounds the remaining strip outward on the printer grid.
  let [left, top] = [bounds.origin.x.0, bounds.origin.y.0];
  let right = left + bounds.size.width.0;
  let bottom = top + bounds.size.height.0;
  let (width, height) = (page.width_pt, page.height_pt);
  let edge = super::powerpoint_printer_edge;
  let clip = match (left <= 0.0, top <= 0.0, right >= width, bottom >= height) {
    (true, true, true, false) if bottom > 0.0 => {
      let top = edge(bottom, f64::floor);
      common_rect(0.0, top, width, height - top)
    }
    (true, false, true, true) if top < height => common_rect(0.0, 0.0, width, edge(top, f64::ceil)),
    (true, true, false, true) if right > 0.0 => {
      let left = edge(right, f64::floor);
      common_rect(left, 0.0, width - left, height)
    }
    (false, true, true, true) if left < width => {
      common_rect(0.0, 0.0, edge(left, f64::ceil), height)
    }
    _ => return None,
  };
  (clip.size.width.0 > 0.0 && clip.size.height.0 > 0.0).then_some(clip)
}

pub(super) fn flat_shape_ink_bounds(items: &[super::PageItem]) -> Option<common::Rect> {
  FlatShapeInk::from_items(items)?.bounds(Affine::IDENTITY)
}

pub(super) fn flat_soft_edge(
  items: &[super::PageItem],
  context: super::ShapeEffectRasterContext<'_>,
  radius: f32,
) -> Option<super::PageItem> {
  let bounds = flat_shape_ink_bounds(items)?;
  let density = context.fixed_output.pixels_per_point();
  let (sample, mut mapping) = flat_effect_target(bounds, 0.0, density, context.page_clip())?;
  let (width, height) = (mapping.width_px, mapping.height_px);
  // A worksheet can clip across the middle of an inset soft edge. Paint
  // enough of the original shape beyond that window to preserve the kernel.
  let (pad_x, pad_y) = if context.worksheet_clip().is_some() {
    let radius_pt = radius * crate::units::POINTS_PER_CSS_PIXEL;
    (
      (2.0 * radius_pt * mapping.scale_x).ceil() as u32,
      (2.0 * radius_pt * mapping.scale_y).ceil() as u32,
    )
  } else {
    (0, 0)
  };
  mapping.width_px = width.checked_add(pad_x.checked_mul(2)?)?;
  mapping.height_px = height.checked_add(pad_y.checked_mul(2)?)?;
  if !raster::fixed_output_effect_raster_size_fits(mapping.width_px, mapping.height_px) {
    return None;
  }
  mapping.translate_x += pad_x as f32;
  mapping.translate_y += pad_y as f32;
  let mut source = items
    .iter()
    .cloned()
    .map(super::common_display_item)
    .collect::<Vec<_>>();
  raster::realize_flat_slide_effect_pens(
    &mut source,
    mapping.scale_x,
    mapping.scale_y,
    context.rotation_degrees.rem_euclid(90.0) == 0.0,
  )?;
  let mask = raster::rasterize_vector_items_at_mapping(
    &source,
    mapping,
    raster::RasterPrimitiveAntialiasing::GdiPlusAliased,
  )?;
  let mut paint = raster::rasterize_powerpoint_effect_paint(source, mapping)?;
  let pt = crate::units::POINTS_PER_CSS_PIXEL;
  effects::apply_vector_soft_edge_on_raster(
    &mut paint,
    &mask,
    radius,
    effects::EffectRasterScale {
      x: mapping.scale_x * pt,
      y: mapping.scale_y * pt,
    },
  )?;
  if pad_x != 0 || pad_y != 0 {
    paint = image::imageops::crop_imm(&paint, pad_x, pad_y, width, height).to_image();
  }
  let display = super::powerpoint_sampled_image_bounds(sample, width, height, density);
  super::shape_effect_image(&paint, display, Vec::new(), "image/png")
}
