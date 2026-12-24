//! PowerPoint fixed-output layers for saved and regenerated diagram drawings.

use super::{
  DiagramDrawingTextItem, ImageItem, PageItem, common, common_display_item, png_image_item,
};
use crate::render::diagram::DiagramBounds;
use bytes::Bytes;
use common::drawingml_3d::{self, Static3dOutputBounds, Static3dProjection, Static3dSurface};
use common::drawingml_shape_raster::{self, PageToRasterMapping, RasterPrimitiveAntialiasing};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

pub(super) struct DiagramScene<'a> {
  scene: &'a a::Scene3DType,
  members: Option<Vec<SceneMember>>,
  window: Option<super::KurboRect>,
  frame: DiagramBounds,
  projection: Static3dProjection,
}

struct SceneMember {
  items: Vec<PageItem>,
  material: a::Shape3DType,
  placeholder: Option<super::Color>,
  effects: Option<common::drawingml_image_effects::ImageEffectContainer>,
  bounds: common::Rect,
  rotation_degrees: f32,
  face: super::KurboRect,
  backdrop: Option<ImageItem>,
}

#[derive(Clone, Copy)]
pub(super) struct MemberProjection {
  pub(super) camera: Static3dProjection,
  target: super::PowerPointStatic3dRasterTarget,
  shift: (f32, f32),
}

impl MemberProjection {
  // Keep a uniform model and texture grid. Align integer crops of the
  // shared camera bitmap before the mesh is sampled, so compositing never
  // filters a projected edge a second time.
  pub(super) fn fit(
    self,
    frame: common::Rect,
    origin: common::Point,
    density: f32,
    size: (u32, u32),
  ) -> (
    Static3dProjection,
    common::Rect,
    Option<drawingml_3d::PictureTileGrid>,
  ) {
    let m = self.target.mapping;
    let axis = |center: f32, start: f32, shift: f32, scale: f32, translate: f32| {
      let projected = (center + shift).mul_add(scale, translate);
      let local = (center - start) * density;
      let offset = projected - local;
      let pixel = offset.round();
      (offset - pixel, (pixel - translate) / scale - shift, pixel)
    };
    let (dx, x, left) = axis(
      frame.origin.x.0 + frame.size.width.0 * 0.5,
      origin.x.0,
      self.shift.0,
      m.scale_x,
      m.translate_x,
    );
    let (dy, y, top) = axis(
      frame.origin.y.0 + frame.size.height.0 * 0.5,
      origin.y.0,
      self.shift.1,
      m.scale_y,
      m.translate_y,
    );
    (
      self
        .camera
        .with_viewport_scale(m.scale_x / density, m.scale_y / density)
        .with_viewport_translation_px(dx, dy),
      super::common_rect(x, y, size.0 as f32 / m.scale_x, size.1 as f32 / m.scale_y),
      self
        .target
        .mesh_tiles()
        .map(|grid| grid.cropped([left, top], [size.0, size.1])),
    )
  }
}

struct SceneLayer {
  image: ImageItem,
  // Ordered along the model Z axis towards the viewer.
  back: f32,
  front: f32,
  face: super::KurboRect,
  backdrop: bool,
}

impl SceneLayer {
  fn image_bounds(&self) -> super::KurboRect {
    let i = &self.image;
    super::KurboRect::new(
      i.x_pt.into(),
      i.y_pt.into(),
      (i.x_pt + i.width_pt).into(),
      (i.y_pt + i.height_pt).into(),
    )
  }

  fn insert(self, layers: &mut Vec<Self>, parallel: bool) {
    let mut position = layers.len();
    if parallel {
      let bounds = self.image_bounds();
      // A material whose nearest plane is behind an earlier member must
      // paint first on their shared pixels. Where the volumes intersect
      // or their coplanar faces overlap, retain DrawingML submission order.
      for (i, previous) in layers.iter().enumerate().rev() {
        if bounds.intersect(previous.image_bounds()).is_zero_area() {
          continue;
        }
        let separated = self.front < previous.back
          || self.front == previous.back
            && (self.backdrop && !previous.backdrop
              || self.back < previous.front && self.face.intersect(previous.face).is_zero_area());
        if !separated {
          break;
        }
        position = i;
      }
    }
    layers.insert(position, self);
  }
}

pub(super) struct DiagramLayers<'a> {
  pub(super) shapes: Vec<PageItem>,
  pub(super) labels: Vec<DiagramDrawingTextItem>,
  scene: Option<DiagramScene<'a>>,
  flat: Vec<FlatLabel>,
}

impl<'a> DiagramLayers<'a> {
  pub(super) fn new(data: &'a super::dgm::DataModelRoot, frame: DiagramBounds) -> Self {
    Self {
      shapes: Vec::new(),
      labels: Vec::new(),
      flat: Vec::new(),
      scene: crate::render::diagram::diagram_root_scene(data)
        .and_then(|scene| DiagramScene::new(scene, frame)),
    }
  }

  pub(super) fn has_scene(&self) -> bool {
    self.scene.is_some()
  }

  pub(super) fn uses_local_camera(&self, local: Option<&a::Scene3DType>) -> bool {
    local.is_some_and(|local| self.scene.as_ref().is_none_or(|group| group.scene != local))
  }

  pub(super) fn shape_effects(
    &mut self,
    start: usize,
    context: super::ShapeEffectRasterContext<'_>,
    label_start: usize,
    path_extrusions: &[bool],
    compatible_line_spacing: bool,
  ) {
    let local_camera = self.uses_local_camera(context.scene3d);
    if let Some(scene) = &mut self.scene {
      let raw = self.shapes[start..].to_vec();
      let mut flat = context;
      if !local_camera {
        // A saved drawing can repeat the diagram's camera on each shape.
        // Realize the pre-projection paint for both regenerated and saved art.
        flat.scene3d = None;
        flat.shape3d = None;
      }
      if flat.source.is_some() || flat.scene3d.is_some() && flat.shape3d.is_some() {
        super::finish_shape_effect_raster(&mut self.shapes, start, flat);
      }
      scene.collect_member(context, raw, &self.shapes[start..]);
    } else if context.source.is_some() || context.scene3d.is_some() && context.shape3d.is_some() {
      // PDF/A replays the node's vector paint for each backdrop. Labels
      // remain above the diagram's shape layer in reading order.
      if super::append_archival_shape_effects(&mut self.shapes, start, context, &[]) {
        return;
      }
      // A pure vector source can preserve every path's extrusion flag.
      // Image-filled composites use their own texture geometry.
      let path_extrusions = if path_extrusions.len() == self.shapes.len() - start {
        path_extrusions
      } else {
        &[]
      };
      let foreground_end = self.shapes.len();
      let rendered = super::render_shape_effect_raster(
        &mut self.shapes,
        start,
        context,
        None,
        None,
        path_extrusions,
        &mut super::ShapeEffectText {
          diagram_labels: &self.labels[label_start..],
          compatible_line_spacing,
          ..Default::default()
        },
      );
      if let Some(image) = flat_label_shadow(
        context,
        &self.labels[label_start..],
        compatible_line_spacing,
      ) {
        // A translated shadow preserves the foreground and inserts its
        // shape mask at `start`. The label mask follows that mask and is
        // occluded by the node's fill and line, just like the shape mask.
        let shape_mask = rendered && self.shapes.len() > foreground_end;
        self
          .shapes
          .insert(start + usize::from(shape_mask), PageItem::Image(image));
      }
    }
  }

  pub(super) fn flat_label(&mut self, start: usize, body: &super::TextBody, center: (f32, f32)) {
    if self.scene.is_some()
      && let Some(a::BodyPropertiesChoice2::FlatText(flat)) = body
        .body_properties
        .as_deref()
        .and_then(|p| p.body_properties_choice2.as_ref())
    {
      self.flat.push((
        start..self.labels.len(),
        center,
        flat
          .z
          .map_or(0.0, |z| super::units::emu_to_points(z.to_emu())),
      ));
    }
  }

  pub(super) fn finish(
    mut self,
    items: &mut Vec<PageItem>,
    context: super::PptxLoweringContext<'_>,
  ) {
    if let Some(mut scene) = self.scene
      && let Some(mut image) = scene.render(&self.shapes, &self.labels, &self.flat, context)
    {
      image.content_type = Some("application/vnd.ooxmlsdk.powerpoint-scene+png".to_owned());
      items.push(PageItem::Image(image));
      let mut overlays = Vec::new();
      for (range, center, z) in self.flat {
        let projected = scene.point(center, z);
        let shift = common::Transform {
          dx: common::Pt(projected.0 - center.0),
          dy: common::Pt(projected.1 - center.1),
          ..Default::default()
        };
        for label in &self.labels[range] {
          let mut item = label.item.clone();
          if let PageItem::Text(text) = &mut item {
            text.x_pt += shift.dx.0;
            text.y_pt += shift.dy.0;
            if let Some((x, y)) = &mut text.rotation_center_pt {
              *x += shift.dx.0;
              *y += shift.dy.0;
            }
          } else {
            item = PageItem::Group {
              mask: None,
              clip: None,
              transform: Some(shift),
              blend_mode: common::BlendMode::Normal,
              opacity: 1.0,
              items: vec![item],
            };
          }
          overlays.push((label.paragraph_order, label.order, item));
        }
      }
      overlays.sort_by_key(|(paragraph, shape, _)| (*paragraph, *shape));
      items.extend(overlays.into_iter().map(|(_, _, i)| i));
    } else {
      self.labels.sort_by_key(|l| (l.paragraph_order, l.order));
      items.extend(self.shapes);
      items.extend(self.labels.into_iter().map(|l| l.item));
    }
  }
}

fn flat_label_shadow(
  context: super::ShapeEffectRasterContext<'_>,
  labels: &[DiagramDrawingTextItem],
  compatible_line_spacing: bool,
) -> Option<ImageItem> {
  use super::ShapeEffectSource;
  use common::drawingml_image_effects::{
    simple_outer_shadow_translation, unchanged_foreground_backdrop,
  };

  if context.fixed_output.forbids_transparency
    || context.scene3d.is_some()
    || context.shape3d.is_some()
  {
    return None;
  }
  let ShapeEffectSource::List(list) = context.source? else {
    return None;
  };
  list.outer_shadow.as_ref()?;
  let resolved = super::resolved_shape_effects(context, context.color_resolver().as_ref());
  simple_outer_shadow_translation(&unchanged_foreground_backdrop(&resolved)?)?;
  let items = labels.iter().map(|label| &label.item);
  let bounds =
    super::powerpoint_text_shadow_recording_bounds(items.clone(), compatible_line_spacing)?;
  let source = items
    .filter(|item| matches!(item, PageItem::Text(text) if !text.style.semantic_only))
    .filter_map(super::effect_copy_item)
    .collect();
  // The shape and its text are separate shadow casters on the same backdrop.
  super::render_shape_text_shadow_source(
    source,
    super::ShapeEffectRasterContext {
      source: Some(ShapeEffectSource::Resolved(&resolved)),
      bounds: super::common_rect(
        bounds.x0 as f32,
        bounds.y0 as f32,
        bounds.width() as f32,
        bounds.height() as f32,
      ),
      ..context
    },
  )
}

pub(super) type FlatLabel = (std::ops::Range<usize>, (f32, f32), f32);

impl<'a> DiagramScene<'a> {
  pub(super) fn new(scene: &'a a::Scene3DType, frame: DiagramBounds) -> Option<Self> {
    let projection = drawingml_3d::camera_projection(scene, 0.0);
    (!drawingml_3d::projection_preserves_source_plane_coverage(projection)
      && frame.width > 0.0
      && frame.height > 0.0)
      .then_some(Self {
        frame,
        projection,
        scene,
        members: Some(Vec::new()),
        window: None,
      })
  }

  pub(super) fn point(&self, point: (f32, f32), z: f32) -> (f32, f32) {
    let b = self.frame;
    let (cx, cy) = (b.x + b.width * 0.5, b.y + b.height * 0.5);
    let (x, y) = drawingml_3d::project_local(
      self.projection,
      point.0 - cx,
      point.1 - cy,
      z,
      b.width,
      b.height,
    );
    (cx + x, cy + y)
  }

  fn backdrop_z(&self, shape: &a::Shape3DType) -> f32 {
    self
      .scene
      .backdrop
      .as_deref()
      .and_then(drawingml_3d::horizontal_backdrop_z_pt)
      .unwrap_or_else(|| drawingml_3d::model_depth_planes(shape)[3])
  }

  fn page_rect(frame: DiagramBounds, r: Static3dOutputBounds) -> super::KurboRect {
    super::KurboRect::new(
      f64::from(frame.x + r.left_pt),
      f64::from(frame.y + r.top_pt),
      f64::from(frame.x + r.right_pt),
      f64::from(frame.y + r.bottom_pt),
    )
  }

  fn record_window(
    &mut self,
    bounds: common::Rect,
    items: &[PageItem],
    shape: &a::Shape3DType,
    effects: Option<&common::drawingml_image_effects::ImageEffectContainer>,
  ) -> super::KurboRect {
    use common::drawingml_image_effects::{self, EffectOutputBounds};
    let frame = self.frame;
    let display: Vec<_> = items.iter().cloned().map(common_display_item).collect();
    let paint = super::shape_paint_bounds(&display, bounds);
    let region = |r: EffectOutputBounds| {
      let x = bounds.origin.x.0 - frame.x;
      let y = bounds.origin.y.0 - frame.y;
      Static3dOutputBounds {
        left_pt: x + r.left_pt,
        top_pt: y + r.top_pt,
        right_pt: x + r.right_pt,
        bottom_pt: y + r.bottom_pt,
      }
    };
    let rect = |r| Self::page_rect(frame, r);
    let mut member = rect(drawingml_3d::projected_region_output_bounds(
      self.projection,
      shape,
      frame.width,
      frame.height,
      region(paint),
    ));
    if let Some(effects) = effects {
      let anchor = EffectOutputBounds {
        left_pt: 0.0,
        top_pt: 0.0,
        right_pt: bounds.size.width.0,
        bottom_pt: bounds.size.height.0,
      };
      if let Some(backdrop) = drawingml_image_effects::unchanged_foreground_backdrop(effects)
        && let Some(output) =
          drawingml_image_effects::container_output_bounds_with_anchor(&backdrop, paint, anchor)
      {
        let back = self.backdrop_z(shape);
        member = member.union(rect(drawingml_3d::projected_plane_region_output_bounds(
          self.projection,
          back,
          frame.width,
          frame.height,
          region(output),
        )));
      }
    }
    self.window = Some(self.window.map_or(member, |r| r.union(member)));
    rect(region(paint))
  }

  pub(super) fn collect_member(
    &mut self,
    context: super::ShapeEffectRasterContext<'_>,
    items: Vec<PageItem>,
    flat: &[PageItem],
  ) {
    if self.members.is_none() || items.is_empty() {
      return;
    }
    if context.scene3d.is_some_and(|s| s != self.scene) {
      self.members = None;
      return;
    }
    let material = context.shape3d.cloned().unwrap_or_default();
    let effects = context.source.map(|_| {
      let context = super::ShapeEffectRasterContext {
        scene3d: Some(self.scene),
        shape3d: Some(&material),
        ..context
      };
      super::resolved_shape_effects(context, context.color_resolver().as_ref())
    });
    let face = self.record_window(context.bounds, &items, &material, effects.as_ref());
    // A sibling shadow is painted in model space onto the rear plane.
    // The flat renderer retains this layer independently of the foreground.
    let backdrop = if context.source.is_some()
      && flat.len() == items.len() + 1
      && let Some(PageItem::Image(shadow)) = flat.first()
    {
      let mut shadow = shadow.clone();
      // The mesh at its own depth owns occlusion after camera projection.
      shadow.clip_path.clear();
      self.plane(
        &[common_display_item(PageItem::Image(shadow))],
        context.fixed_output.pixels_per_point(),
        self.backdrop_z(&material),
      )
    } else {
      None
    };
    if let Some(members) = &mut self.members {
      members.push(SceneMember {
        items,
        material,
        placeholder: context.placeholder.cloned(),
        effects: effects.filter(|_| backdrop.is_none()),
        bounds: context.bounds,
        rotation_degrees: context.rotation_degrees,
        face,
        backdrop,
      });
    }
  }

  fn render_member(
    &self,
    member: SceneMember,
    context: super::PptxLoweringContext<'_>,
    target: super::PowerPointStatic3dRasterTarget,
    layers: &mut Vec<SceneLayer>,
  ) -> Option<()> {
    let b = member.bounds;
    let material = &member.material;
    let face = member.face;
    let frame = self.frame;
    let center = (
      b.origin.x.0 + b.size.width.0 * 0.5,
      b.origin.y.0 + b.size.height.0 * 0.5,
    );
    let offset = [
      center.0 - frame.x - frame.width * 0.5,
      center.1 - frame.y - frame.height * 0.5,
    ];
    // Paths and texture already carry the member's 2-D rotation. Apply the
    // shared camera to these page axes and keep the rig in diagram space.
    let view = self
      .projection
      .diagram_member_view(offset, frame.width, frame.height);
    let projection = self.projection.for_diagram_member(0.0, view);
    let projected = self.point(center, 0.0);
    let shift = (projected.0 - center.0, projected.1 - center.1);
    let mut source = member.items;
    let raster = super::ShapeEffectRasterContext {
      resources: super::ShapeEffectResources::Slide {
        import: context.import,
        slide: context.slide,
      },
      fixed_output: context.fixed_output,
      scene3d: Some(self.scene),
      shape3d: Some(material),
      source: member
        .effects
        .as_ref()
        .map(super::ShapeEffectSource::Resolved),
      placeholder: member.placeholder.as_ref(),
      bounds: b,
      rotation_degrees: member.rotation_degrees,
      camera_shape_rotation_degrees: 0.0,
      outlined_opaque_fill: None,
      flat_shadow_clip: None,
      children_source: false,
      picture_path: None,
    };
    if !super::finish_shape_effect_raster_with_projection(
      &mut source,
      0,
      raster,
      Some(MemberProjection {
        camera: projection,
        target,
        shift,
      }),
    ) {
      return None;
    }
    let PageItem::Image(mut image) = source.pop()? else {
      return None;
    };
    image.x_pt += shift.0;
    image.y_pt += shift.1;
    let [front, _, _, back] = drawingml_3d::model_depth_planes(material);
    let origin = self.point((frame.x, frame.y), 0.0);
    let x = self.point((frame.x + frame.width, frame.y), 0.0);
    let y = self.point((frame.x, frame.y + frame.height), 0.0);
    let facing =
      ((x.0 - origin.0) * (y.1 - origin.1) - (x.1 - origin.1) * (y.0 - origin.0)).signum();
    let projected_back = self.backdrop_z(material) * facing;
    if let Some(image) = member.backdrop {
      SceneLayer {
        image,
        front: projected_back,
        back: projected_back,
        face,
        backdrop: true,
      }
      .insert(layers, self.projection.parallel && facing != 0.0);
    }
    let (z1, z2) = (front * facing, back * facing);
    SceneLayer {
      image,
      front: z1.max(z2),
      back: z1.min(z2),
      face,
      backdrop: false,
    }
    .insert(layers, self.projection.parallel && facing != 0.0);
    Some(())
  }

  pub(super) fn render(
    &mut self,
    shapes: &[PageItem],
    labels: &[DiagramDrawingTextItem],
    flat_labels: &[FlatLabel],
    context: super::PptxLoweringContext<'_>,
  ) -> Option<ImageItem> {
    let density = context.fixed_output.pixels_per_point();
    let label_items: Vec<_> = labels
      .iter()
      .enumerate()
      .filter(|(index, _)| {
        !flat_labels
          .iter()
          .any(|(range, _, _)| range.contains(index))
      })
      .map(|(_, label)| common_display_item(label.item.clone()))
      .collect();
    if let Some(members) = self.members.take()
      && let Some(image) = self.render_members(members, &label_items, context)
    {
      return Some(image);
    }
    let mut display: Vec<_> = shapes.iter().cloned().map(common_display_item).collect();
    display.extend(label_items);
    self.plane(&display, density, 0.0)
  }

  fn render_members(
    &self,
    members: Vec<SceneMember>,
    label_items: &[common::DisplayItem<'static>],
    context: super::PptxLoweringContext<'_>,
  ) -> Option<ImageItem> {
    let density = context.fixed_output.pixels_per_point();
    let mut overlay = None;
    let mut window = self.window;
    if !label_items.is_empty() {
      let layer = self.plane_source(label_items, density, 0.0)?;
      // Measure the painted rows in model space. The empty corners of
      // the combined label rectangle can project beyond every member.
      // Render the glyphs only once on the final camera grid.
      for (y, mut row) in layer.source.rows().enumerate() {
        let Some(left) = row.clone().position(|p| p[3] != 0) else {
          continue;
        };
        let right = row.rposition(|p| p[3] != 0)? + 1;
        let bounds = drawingml_3d::projected_plane_region_output_bounds(
          self.projection,
          0.0,
          self.frame.width,
          self.frame.height,
          Static3dOutputBounds {
            left_pt: (left as f32 - layer.surface.left_px) / density,
            right_pt: (right as f32 - layer.surface.left_px) / density,
            top_pt: (y as f32 - layer.surface.top_px) / density,
            bottom_pt: (y as f32 + 1.0 - layer.surface.top_px) / density,
          },
        );
        let rect = Self::page_rect(self.frame, bounds);
        window = Some(window.map_or(rect, |r| r.union(rect)));
      }
      overlay = Some(layer);
    }
    let window = window?;
    let target = super::PowerPoint3dViewport::Shape.target(
      super::common_rect(
        window.x0 as f32,
        window.y0 as f32,
        window.width() as f32,
        window.height() as f32,
      ),
      None,
      density,
    )?;
    let mut layers = Vec::with_capacity(members.len());
    for member in members {
      self.render_member(member, context, target, &mut layers)?;
    }
    let display: Vec<_> = layers
      .into_iter()
      .map(|layer| layer.image)
      .map(|i| common_display_item(PageItem::Image(i)))
      .collect();
    let mut raster = drawingml_shape_raster::rasterize_vector_items_at_mapping(
      &display,
      target.mapping,
      RasterPrimitiveAntialiasing::Direct2dStandard4,
    )?;
    if let Some(layer) = overlay {
      let m = target.mapping;
      let b = self.frame;
      let cx = b.x + b.width * 0.5;
      let cy = b.y + b.height * 0.5;
      let projection = self
        .projection
        .with_viewport_scale(m.scale_x / density, m.scale_y / density)
        .with_viewport_translation_px(
          cx.mul_add(m.scale_x, m.translate_x) - (cx * density - layer.left),
          cy.mul_add(m.scale_y, m.translate_y) - (cy * density - layer.top),
        );
      let tiles = target.mesh_tiles();
      drawingml_3d::composite_projected_plane(
        &mut raster,
        &layer.source,
        projection,
        layer.surface,
        density,
        tiles.as_ref(),
      );
    }
    encoded_image(&raster, target.display_bounds)
  }

  fn plane(
    &self,
    display: &[common::DisplayItem<'static>],
    density: f32,
    z: f32,
  ) -> Option<ImageItem> {
    self
      .plane_source(display, density, z)?
      .project(self.projection, z)
  }

  fn plane_source(
    &self,
    display: &[common::DisplayItem<'static>],
    density: f32,
    z: f32,
  ) -> Option<ScenePlane> {
    let b = self.frame;
    let paint = super::shape_paint_bounds(display, super::common_rect(b.x, b.y, b.width, b.height));
    let source = Static3dOutputBounds {
      left_pt: paint.left_pt,
      top_pt: paint.top_pt,
      right_pt: paint.right_pt,
      bottom_pt: paint.bottom_pt,
    };
    let target = drawingml_3d::projected_plane_region_output_bounds(
      self.projection,
      z,
      b.width,
      b.height,
      source,
    );
    let left = ((b.x + source.left_pt.min(target.left_pt)) * density).floor() - 1.0;
    let top = ((b.y + source.top_pt.min(target.top_pt)) * density).floor() - 1.0;
    let width =
      (((b.x + source.right_pt.max(target.right_pt)) * density).ceil() + 1.0 - left) as u32;
    let height =
      (((b.y + source.bottom_pt.max(target.bottom_pt)) * density).ceil() + 1.0 - top) as u32;
    if !drawingml_shape_raster::fixed_output_effect_raster_size_fits(width, height) {
      return None;
    }
    let source = drawingml_shape_raster::rasterize_vector_items_at_mapping(
      display,
      PageToRasterMapping {
        width_px: width,
        height_px: height,
        scale_x: density,
        scale_y: density,
        translate_x: -left,
        translate_y: -top,
        text_hinting: None,
      },
      RasterPrimitiveAntialiasing::Direct2dStandard4,
    )?;
    Some(ScenePlane {
      source,
      density,
      left,
      top,
      surface: Static3dSurface {
        left_px: b.x * density - left,
        top_px: b.y * density - top,
        width_px: b.width * density,
        height_px: b.height * density,
      },
    })
  }
}

struct ScenePlane {
  source: image::RgbaImage,
  density: f32,
  left: f32,
  top: f32,
  surface: Static3dSurface,
}

impl ScenePlane {
  fn project(&self, projection: Static3dProjection, z: f32) -> Option<ImageItem> {
    let projected = drawingml_3d::project_static_3d_plane(
      &self.source,
      projection,
      z,
      self.density,
      Some(self.surface),
    );
    cropped_image(&projected, self.left, self.top, self.density)
  }
}

fn cropped_image(
  projected: &image::RgbaImage,
  left: f32,
  top: f32,
  density: f32,
) -> Option<ImageItem> {
  let (x, y, right, bottom) = drawingml_3d::alpha_bounds(projected)?;
  let (width, height) = ((right - x + 1) as u32, (bottom - y + 1) as u32);
  let crop = image::imageops::crop_imm(projected, x as u32, y as u32, width, height).to_image();
  encoded_image(
    &crop,
    super::common_rect(
      (left + x as f32) / density,
      (top + y as f32) / density,
      width as f32 / density,
      height as f32 / density,
    ),
  )
}

fn encoded_image(raster: &image::RgbaImage, bounds: common::Rect) -> Option<ImageItem> {
  let mut png = std::io::Cursor::new(Vec::new());
  raster.write_to(&mut png, image::ImageFormat::Png).ok()?;
  Some(png_image_item(Bytes::from(png.into_inner()), bounds))
}
