//! PowerPoint locates a shape backdrop in its effect plane and fits its bitmap on the page.
use super::{
  PowerPoint3dViewport, PowerPointStatic3dRasterTarget, ShapeEffectRasterContext, ShapeEffectText,
  common, common_rect,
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
  pub layer: Option<BackdropLayer>,
  pub casts_front_text: bool,
}

pub(super) struct BackdropLayer {
  plane: ProjectedBackdrop,
  graph: effects::ImageEffectContainer,
  paint: common::Rect,
  source_transform: kurbo::Affine,
}

impl ShapeBackdrop {
  pub fn new(
    context: ShapeEffectRasterContext<'_>,
    scene: &a::Scene3DType,
    shape: &a::Shape3DType,
    camera: Static3dProjection,
    paint: effects::EffectOutputBounds,
    graph: &effects::ImageEffectContainer,
    label: &ShapeEffectText<'_>,
  ) -> Option<Self> {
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
    // A frontal camera sees the implicit plane in the shape's own XY coordinates.
    // Oblique implicit planes retain their existing depth resolution.
    if backdrop.is_none()
      && (!drawingml_3d::projection_preserves_source_plane_coverage(camera)
        || (identity && !drawingml_3d::shape_has_authored_depth(shape)))
    {
      return None;
    }
    let mut casts_front_text = false;
    let layer = if identity {
      None
    } else {
      let ordered = effects::shape_spatial_effect_list(graph);
      let mut graph = effects::unchanged_foreground_backdrop(ordered.as_ref().unwrap_or(graph))?
        .without_bitmap_allocation_guards();
      // PowerPoint's signed shadow scale transforms the complete caster, including glow.
      // The blur retains its physical size on both axes.
      effects::use_word_picture_shadow_profile(&mut graph);
      let mut caster = paint;
      // A frontal 3-D leaf records padded character cells on its shadow
      // plane. Its solid mesh and the separately painted glyphs use their
      // own geometry. The padded cells reserve space for the glyph shadow.
      if backdrop.is_none()
        && drawingml_3d::shape_has_physical_surface(shape)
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
      })
    };
    let density = context.fixed_output.pixels_per_point();
    let viewport = if backdrop.is_none() {
      PowerPoint3dViewport::FrontalShape
    } else {
      PowerPoint3dViewport::Shape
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
    if backdrop.is_none() {
      target = target.with_fixed_output_matrix(context.fixed_output, context.slide.size.height_pt);
    }
    Some(Self {
      target,
      layer,
      casts_front_text,
    })
  }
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
    let plan = self.plane.texture_plan(mapping, density)?;
    let (working, x, y) = plan.working_mapping(self.paint)?;
    if !raster::fixed_output_effect_raster_size_fits(working.width_px, working.height_px) {
      return None;
    }
    let mut texture = raster::rasterize_transformed_vector_items_at_mapping(
      items,
      working,
      raster::RasterPrimitiveAntialiasing::PerPrimitive,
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
      context.slide.size,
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
  page: super::super::slide::SlideSize,
) -> Option<(common::Rect, raster::PageToRasterMapping)> {
  let output = effects::EffectOutputBounds {
    left_pt: 0.0,
    top_pt: 0.0,
    right_pt: bounds.size.width.0,
    bottom_pt: bounds.size.height.0,
  };
  let sample = raster::office_shape_shadow_bitmap_sample_bounds(bounds, output, blur_pt, density);
  let sample = clip_flat_effect_sample(sample, blur_pt, density, page);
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

/// Office clips the translated surface to the slide plus its blur margin,
/// then places the far sample half a pixel inside the resulting window.
pub(super) fn clip_flat_effect_sample(
  sample: common::Rect,
  blur_pt: f32,
  density: f32,
  page: super::super::slide::SlideSize,
) -> common::Rect {
  let dot = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
  let margin = raster::office_printer_blur_dots(blur_pt) * dot;
  let half = 0.5 / density;
  let axis = |origin: f32, extent: f32, page_extent: f32| {
    let left = origin.max(-margin);
    let far_limit = page_extent + margin - half;
    let trimmed = (origin + extent - far_limit).max(0.0);
    (left, (extent - (left - origin) - trimmed).max(0.0))
  };
  let (left, width) = axis(sample.origin.x.0, sample.size.width.0, page.width_pt);
  let (top, height) = axis(sample.origin.y.0, sample.size.height.0, page.height_pt);
  common_rect(left, top, width, height)
}

pub(super) fn flat_soft_edge(
  items: &[super::PageItem],
  context: super::ShapeEffectRasterContext<'_>,
  radius: f32,
) -> Option<super::PageItem> {
  let bounds = FlatShapeInk::from_items(items)?.bounds(Affine::IDENTITY)?;
  let density = context.fixed_output.pixels_per_point();
  let (sample, mapping) = flat_effect_target(bounds, 0.0, density, context.slide.size)?;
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
    raster::RasterPrimitiveAntialiasing::ExactAliasedFill,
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
  let display =
    super::powerpoint_sampled_image_bounds(sample, paint.width(), paint.height(), density);
  super::shape_effect_image(&paint, display, Vec::new(), "image/png")
}
