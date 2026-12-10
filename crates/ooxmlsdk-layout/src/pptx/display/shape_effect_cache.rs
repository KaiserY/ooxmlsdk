//! A master, layout or slide can paint identical shapes on many pages of a
//! presentation. Reuse the finished vector leaf only after slide-dependent
//! fills, pens, effect colors, 3-D colors and shadow casters have been resolved.

use std::{cell::RefCell, collections::VecDeque};

use super::{PageItem, ShapeEffectRasterContext, ShapeEffectSource, ShapeEffectText, a, common};
use crate::common::drawingml_image_effects::ImageEffectContainer;
use crate::model::TextItem;
use crate::pptx::slide::SlideSize;
use common::drawingml_3d::Static3dColor;

#[derive(Default)]
pub(super) struct LeafEffectCache(RefCell<VecDeque<(LeafEffectKey, LeafEffectOutput)>>);

struct LeafEffectOutput {
  items: Vec<PageItem>,
  front_shadow_painted: bool,
}

#[derive(PartialEq)]
struct FrontLabelKey {
  compatible_line_spacing: bool,
  runs: Vec<TextItem>,
}

impl FrontLabelKey {
  fn new(label: &ShapeEffectText<'_>) -> Option<Self> {
    let runs = label
      .items
      .iter()
      .map(|item| {
        let PageItem::Text(text) = item else {
          return None;
        };
        let mut text = text.clone();
        // Links and the item's position in the source tree never paint in
        // the shadow. Keep the resolved metrics, paint and page position.
        text.hyperlink_url = None;
        text.source_path.clear();
        Some(text)
      })
      .collect::<Option<Vec<_>>>()?;
    Some(Self {
      compatible_line_spacing: label.compatible_line_spacing,
      runs,
    })
  }
}

#[derive(PartialEq)]
pub(super) struct LeafEffectKey {
  bounds: common::Rect,
  slide_size: SlideSize,
  rotation: f32,
  camera_rotation: f32,
  raster_dpi: f32,
  archival: bool,
  outlined_opaque_fill: Option<bool>,
  flat_shadow_clip: Option<common::Rect>,
  list: bool,
  effects: ImageEffectContainer,
  scene: Option<a::Scene3DType>,
  surface: Option<a::Shape3DType>,
  extrusion_color: Option<Static3dColor>,
  contour_color: Option<Static3dColor>,
  path: common::PathItem<'static>,
  front_label: Option<FrontLabelKey>,
}

impl LeafEffectKey {
  pub(super) fn new(
    source: &[PageItem],
    context: ShapeEffectRasterContext<'_>,
    effects: &ImageEffectContainer,
    extrusion_color: Option<Static3dColor>,
    contour_color: Option<Static3dColor>,
    label: &ShapeEffectText<'_>,
  ) -> Option<Self> {
    let [PageItem::Path(path)] = source else {
      return None;
    };
    if context.children_source
      || context.picture_path.is_some()
      || !matches!(context.source, None | Some(ShapeEffectSource::List(_)))
      || !label.diagram_labels.is_empty()
      || (!label.items.is_empty() && !label.front_shadow_only)
    {
      return None;
    }
    Some(Self {
      bounds: context.bounds,
      slide_size: context.page_size(),
      rotation: context.rotation_degrees,
      camera_rotation: context.camera_shape_rotation_degrees,
      raster_dpi: context.fixed_output.raster_dpi,
      archival: context.fixed_output.forbids_transparency,
      outlined_opaque_fill: context.outlined_opaque_fill,
      flat_shadow_clip: context.flat_shadow_clip,
      list: context.source.is_some(),
      effects: effects.clone(),
      scene: context.scene3d.cloned(),
      surface: context.shape3d.cloned(),
      extrusion_color,
      contour_color,
      path: path.clone(),
      front_label: if label.items.is_empty() {
        None
      } else {
        Some(FrontLabelKey::new(label)?)
      },
    })
  }
}

impl LeafEffectCache {
  pub(super) fn restore(
    &self,
    key: &LeafEffectKey,
    items: &mut Vec<PageItem>,
    start: usize,
    front_shadow_painted: &mut bool,
  ) -> bool {
    let entries = self.0.borrow();
    let Some((_, output)) = entries.iter().rev().find(|(candidate, _)| candidate == key) else {
      return false;
    };
    items.truncate(start);
    items.extend_from_slice(&output.items);
    *front_shadow_painted = output.front_shadow_painted;
    true
  }

  pub(super) fn store(&self, key: LeafEffectKey, output: &[PageItem], front_shadow_painted: bool) {
    let mut entries = self.0.borrow_mut();
    if entries.len() == 64 {
      entries.pop_front();
    }
    entries.push_back((
      key,
      LeafEffectOutput {
        items: output.to_vec(),
        front_shadow_painted,
      },
    ));
  }
}
