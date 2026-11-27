//! Fixed SmartArt text fitting uses Word's text formatter, before canvas paint.

use super::*;

fn fit_metadata(shape: &crate::docx::InlineShape) -> Option<&crate::docx::DiagramTextAutoFit> {
  shape.diagram_text_frame.as_ref()?.auto_fit.as_ref()
}

pub(in crate::docx) fn diagram_label_fit(
  shape: &crate::docx::InlineShape,
  styles: &crate::docx::StylesCatalog,
  metrics: &mut TextMetrics,
) -> f32 {
  let Some(metadata) = fit_metadata(shape) else {
    return 1.0;
  };
  let maximum = metadata.maximum_font_size_pt;
  if maximum <= 0.0 || !metadata.fit_text {
    return 1.0;
  }
  let mut flow = flow_context(
    PageSetup::default(),
    0,
    SectionColumns::default(),
    0,
    0,
    styles.default_tab_stop_pt.unwrap_or(DEFAULT_TAB_STOP_PT),
  );
  flow.compatibility_mode = styles.import_settings.compatibility_mode;
  fitted_size(shape, flow, metrics, maximum, false) / maximum
}

pub(super) fn fit_children(
  children: &mut [InlineItem],
  flow: FlowContext,
  text_metrics: &mut TextMetrics,
) {
  let mut sizes = Vec::new();
  let mut groups: HashMap<String, f32> = HashMap::default();
  // Directly formatted labels keep their glyph sizes. Their layout-defined
  // margins follow the group's width fit before its height limit is applied.
  let mut width_groups: HashMap<String, f32> = children
    .iter()
    .filter_map(|item| {
      let InlineItem::Shape(shape) = item else {
        return None;
      };
      let metadata = fit_metadata(shape)?;
      let group = metadata.sync_group.as_ref()?;
      (!metadata.fit_text).then(|| (group.clone(), f32::INFINITY))
    })
    .collect();
  for (index, item) in children.iter().enumerate() {
    let InlineItem::Shape(shape) = item else {
      continue;
    };
    let Some(metadata) = fit_metadata(shape) else {
      continue;
    };
    if !metadata.fit_text {
      sizes.push((index, None));
      continue;
    }
    let mut maximum = metadata.maximum_font_size_pt;
    if let Some(width_size) = metadata
      .sync_group
      .as_ref()
      .and_then(|g| width_groups.get_mut(g))
    {
      maximum = fitted_size(shape, flow, text_metrics, maximum, true);
      *width_size = width_size.min(maximum);
    }
    let size = fitted_size(shape, flow, text_metrics, maximum, false);
    if let Some(group) = &metadata.sync_group {
      groups
        .entry(group.clone())
        .and_modify(|current| *current = (*current).min(size))
        .or_insert(size);
    }
    sizes.push((index, Some(size)));
  }
  for (index, size) in sizes {
    let InlineItem::Shape(shape) = &mut children[index] else {
      unreachable!("fitted shape index");
    };
    let metadata = fit_metadata(shape).unwrap();
    let group = metadata.sync_group.as_ref();
    if let Some(size) = size {
      let size = group.and_then(|g| groups.get(g)).copied().unwrap_or(size);
      apply_size(shape, size);
    } else if let Some(&size) = group.and_then(|g| width_groups.get(g))
      && size.is_finite()
    {
      apply_insets(shape, metadata.fitted_margins, size);
    }
  }
}

fn fitted_size(
  source: &crate::docx::InlineShape,
  flow: FlowContext,
  text_metrics: &mut TextMetrics,
  maximum: f32,
  width_only: bool,
) -> f32 {
  let metadata = fit_metadata(source).unwrap();
  let minimum = metadata.minimum_font_size_pt.max(1.0).min(maximum);
  if !maximum.is_finite() || maximum <= 0.0 {
    return maximum;
  }
  // Reuse one scratch shape; no document reload, font collection or shared
  // cache is created for the candidate sizes. The canvas already owns the
  // real children, and only its generated, automatically fitted text is tagged.
  let mut probe = source.clone();
  let mut fits = |size| {
    probe.clone_from(source);
    apply_size(&mut probe, size);
    let frame = probe.diagram_text_frame.as_ref().unwrap();
    let content = shape_text_box_content_rect(
      &probe,
      ShapeTextBoxRect {
        x: 0.0,
        y: 0.0,
        width: frame.width_pt,
        height: frame.height_pt,
      },
      textbox_content_border_inset(&probe),
    );
    if content.width <= 0.0 {
      return false;
    }
    if !width_only {
      let height =
        shape_text_box_measured_content_height(flow, &probe, content.width, text_metrics);
      if content.height <= 0.0 || height > content.height + LAYOUT_EPSILON_PT {
        return false;
      }
    }
    // Word shrinks a SmartArt label before splitting an unbreakable word.
    // Wrappable text can still use more than one line between words.
    let widths = shape_text_box_content_width_range(flow, &probe, content.width, text_metrics);
    let required = if probe.text_box_word_wrap {
      widths.minimum_pt
    } else {
      widths.maximum_pt
    };
    required <= content.width + LAYOUT_EPSILON_PT
  };
  if fits(maximum) {
    return maximum;
  }
  // Native tx fitting chooses whole-point sizes below the requested upper.
  // Text height/line capacity is monotone over this bounded size range. Keep
  // the authored minimum even if it cannot fit, rather than dropping text or
  // making the physical shape grow. Each trial uses the actual Word formatter.
  let mut lower = minimum.ceil() as i32;
  let mut upper = maximum.floor() as i32;
  let mut best = minimum;
  while lower <= upper {
    let middle = lower + (upper - lower) / 2;
    if fits(middle as f32) {
      best = middle as f32;
      lower = middle + 1;
    } else {
      upper = middle - 1;
    }
  }
  best
}

fn round_font_size(style: &mut TextStyle) {
  style.font_size_pt = style.font_size_pt.round().max(1.0);
  if let Some(size) = &mut style.complex_font_size_pt {
    *size = size.round().max(1.0);
  }
}

fn apply_size(shape: &mut crate::docx::InlineShape, size: f32) {
  let metadata = shape
    .diagram_text_frame
    .as_ref()
    .and_then(|frame| frame.auto_fit.as_ref())
    .unwrap();
  let scale = size / metadata.maximum_font_size_pt;
  if !scale.is_finite() || scale <= 0.0 {
    return;
  }
  super::super::scale_drawingml_textbox_blocks(&mut shape.text_box_blocks, scale, scale, false);
  let count = shape.text_box_blocks.len();
  for (index, (block, source)) in shape
    .text_box_blocks
    .iter_mut()
    .zip(&metadata.paragraphs)
    .enumerate()
  {
    let Block::Paragraph(paragraph) = block else {
      continue;
    };
    round_font_size(&mut paragraph.base_style);
    round_font_size(&mut paragraph.list_label_style);
    for inline in &mut paragraph.inlines {
      if let InlineItem::Text(run) = inline {
        round_font_size(&mut run.style);
      }
    }
    if let Some(properties) = source.properties.as_deref() {
      super::super::diagram::apply_paragraph_spacing(
        paragraph,
        properties,
        index == 0,
        index + 1 == count,
      );
      super::super::diagram::apply_generated_bullet_indents(
        paragraph,
        Some(properties),
        source.synthesized_bullet_left_margin,
        source.synthesized_bullet_indent,
      );
    }
  }
  apply_insets(shape, metadata.fitted_margins, size);
}

fn apply_insets(
  shape: &mut crate::docx::InlineShape,
  margins: [Option<crate::render::diagram::DiagramFontMargin>; 4],
  size: f32,
) {
  for (margin, inset) in margins.into_iter().zip([
    &mut shape.text_inset_left_pt,
    &mut shape.text_inset_top_pt,
    &mut shape.text_inset_right_pt,
    &mut shape.text_inset_bottom_pt,
  ]) {
    if let Some(margin) = margin {
      *inset = margin.points(size);
    }
  }
}
