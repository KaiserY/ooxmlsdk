//! Interleave drawing spans, printer masks and text on each recording's own grid.

use super::super::metafile::{DrawingForm, EmfDrawingForm, Recording};
use super::{
  Arc, ImageItem, MetafileDrawingLayer, PageItem, RectFill, RectItem, RgbColor, common, stroke_font,
};
use emfsdk_render::{MetafileTextDrawing, MetafileVectorDraw as Draw, MetafileVectorDrawing};
use ooxmlsdk_layout::render::emf_wmf::MetafileTextRun;

pub(super) type Masks = Vec<(usize, ImageItem<'static>)>;
pub(super) fn prepare(
  form: &mut EmfDrawingForm,
  drawing: &MetafileTextDrawing,
  runs: &[emfsdk_render::MetafileTextRun],
  remaining: &mut usize,
) -> Masks {
  form.recorded_gdi = drawing.text.iter().all(|item| {
    !matches!(
      item.source,
      emfsdk_render::MetafileTextSource::DriverString { .. }
    )
  });
  form.outer_clip = form.recording_clip(drawing);
  // All child recordings share the parent picture's mask budget.
  runs
    .iter()
    .zip(&drawing.text)
    .enumerate()
    .filter_map(|(index, (run, placement))| {
      stroke_font::recorded_mask(run, placement, form, remaining).map(|mask| (index, mask))
    })
    .collect()
}

pub(super) struct Text<'doc> {
  pub runs: Vec<PageItem<'doc>>,
  pub masks: Masks,
  pub strokes: Vec<(usize, Draw)>,
}

pub(super) struct Picture<'doc> {
  pub image: ImageItem<'doc>,
  pub form: Option<Recording>,
  pub fractional_clip: bool,
  pub display_size_pt: Option<(f32, f32)>,
  pub transform: Option<common::Transform>,
  pub clip: Option<common::GroupClip>,
}

impl<'doc> Picture<'doc> {
  fn flush(&mut self, items: &mut Vec<PageItem<'doc>>, operations: Vec<Draw>) {
    if operations.is_empty() {
      return;
    }
    let mut layer = self.image.clone();
    layer.metafile_drawing = Some(Box::new(MetafileDrawingLayer {
      form: self.form.clone().map(DrawingForm::Group),
      fractional_clip: self.fractional_clip,
      drawing: MetafileVectorDrawing { operations },
      display_size_pt: self.display_size_pt,
    }));
    items.push(PageItem::Image(layer));
    self.image.alt_text = None;
    self.image.hyperlink_url = None;
  }

  fn child(&self, parent: &EmfDrawingForm, form: Arc<EmfDrawingForm>, bounds: [f32; 4]) -> Self {
    let mut image = self.image.clone();
    [image.width_pt, image.height_pt] = form.frame.size_pt();
    let [x, y, w, h] = bounds;
    let [width, height] = parent.frame.size_pt();
    let transform = common::Transform {
      m11: w * width / image.width_pt,
      m22: h * height / image.height_pt,
      dx: common::Pt(x * width),
      dy: common::Pt(y * height),
      ..Default::default()
    };
    Self {
      image,
      form: Some(Recording::Emf(form)),
      fractional_clip: false,
      display_size_pt: None,
      clip: None,
      transform: Some(transform),
    }
  }

  pub(super) fn group<F>(
    mut self,
    ordered: MetafileTextDrawing,
    text: Text<'doc>,
    paint: &F,
    remaining: &mut usize,
  ) -> PageItem<'doc>
  where
    F: Fn(
      &ImageItem<'doc>,
      Option<&Arc<EmfDrawingForm>>,
      Option<&MetafileTextDrawing>,
      Vec<MetafileTextRun>,
      Masks,
    ) -> Text<'doc>,
  {
    let image = &mut self.image;
    let mut items = Vec::new();
    // The VML host's solid background belongs beneath the complete
    // presentation, including in the gaps between EMF+ and GetDC intervals.
    if let Some([r, g, b]) = image.metafile_background_color.take() {
      items.push(PageItem::Rect(RectItem {
        x_pt: image.x_pt,
        y_pt: image.y_pt,
        width_pt: image.width_pt,
        height_pt: image.height_pt,
        fill: Some(RectFill::Solid {
          color: RgbColor { r, g, b },
          opacity: 1.0,
        }),
        stroke: None,
        stroke_opacity: 1.0,
      }));
    }

    let mut ops = ordered.drawing.operations.into_iter();
    let mut preceding = 0;
    let mut masks_iter = text.masks.into_iter().peekable();
    let mut strokes = text.strokes.into_iter().peekable();
    let mut runs = ordered.text.into_iter().zip(text.runs).enumerate();
    loop {
      let next = runs.next();
      let count = next.as_ref().map_or(ops.len(), |(_, (placement, _))| {
        placement.preceding_operations - preceding
      });
      let mut span = Vec::new();
      for op in ops.by_ref().take(count) {
        if let Some(Recording::Emf(parent)) = &self.form
          && let Draw::Embedded(embedded) = op
        {
          let parent = parent.clone();
          self.flush(&mut items, std::mem::take(&mut span));
          let mut form = parent.child(&embedded);
          let masks = prepare(
            &mut form,
            &embedded.recording.drawing,
            &embedded.recording.runs,
            remaining,
          );
          let form = Arc::new(form);
          let child = self.child(&parent, form.clone(), embedded.bounds);
          let runs = embedded
            .recording
            .runs
            .into_iter()
            .map(Into::into)
            .collect();
          let text = paint(
            &child.image,
            Some(&form),
            Some(&embedded.recording.drawing),
            runs,
            masks,
          );
          items.push(child.group(embedded.recording.drawing, text, paint, remaining));
        } else {
          span.push(op);
        }
      }
      let Some((index, (placement, run))) = next else {
        self.flush(&mut items, span);
        break;
      };
      preceding = placement.preceding_operations;
      if let Some((_, stroke)) = strokes.next_if(|(i, _)| *i == index) {
        span.push(stroke);
      }
      self.flush(&mut items, span);
      if let Some((_, mask)) = masks_iter.next_if(|(i, _)| *i == index) {
        items.push(PageItem::Image(mask));
      }
      items.push(run);
    }
    PageItem::Group {
      recording: self.form,
      mask: None,
      clip: self.clip,
      transform: self.transform,
      blend_mode: common::BlendMode::Normal,
      opacity: 1.,
      flatten_identity: false,
      inherit_text_line_owner: false,
      items,
    }
  }
}
