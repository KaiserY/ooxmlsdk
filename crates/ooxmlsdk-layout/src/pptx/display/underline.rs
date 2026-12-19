use super::*;

/// a:uLn and a:ln use CT_LineProperties with different element names.
/// Normalize at import so both paints use the same theme and pen resolution.
pub(super) fn outline(line: &a::Underline) -> a::Outline {
  a::Outline {
    width: line.width,
    cap_type: line.cap_type,
    compound_line_type: line.compound_line_type,
    alignment: line.alignment,
    outline_choice1: line.underline_choice1.clone().map(|fill| match fill {
      a::UnderlineChoice::NoFill(v) => a::OutlineChoice::NoFill(v),
      a::UnderlineChoice::SolidFill(v) => a::OutlineChoice::SolidFill(v),
      a::UnderlineChoice::GradientFill(v) => a::OutlineChoice::GradientFill(v),
      a::UnderlineChoice::PatternFill(v) => a::OutlineChoice::PatternFill(v),
    }),
    outline_choice2: line.underline_choice2.clone().map(|dash| match dash {
      a::UnderlineChoice2::PresetDash(v) => a::OutlineChoice2::PresetDash(v),
      a::UnderlineChoice2::CustomDash(v) => a::OutlineChoice2::CustomDash(v),
    }),
    outline_choice3: line.underline_choice3.clone().map(|join| match join {
      a::UnderlineChoice3::Round => a::OutlineChoice3::Round,
      a::UnderlineChoice3::LineJoinBevel => a::OutlineChoice3::LineJoinBevel,
      a::UnderlineChoice3::Miter(v) => a::OutlineChoice3::Miter(v),
    }),
    head_end: line.head_end.clone(),
    tail_end: line.tail_end.clone(),
    line_properties_extension_list: line.line_properties_extension_list.clone(),
    ..Default::default()
  }
}

fn needs_separate_paint(style: &TextStyle) -> bool {
  style.underline
    && (style.drawingml_underline_outline.is_some()
      || style.drawingml_underline_fill.is_some()
      || style.drawingml_text_effects.is_some()
      || style
        .pdf_glyph_outline_options
        .as_ref()
        .is_some_and(|glyph| glyph.fill.is_some() || glyph.outline_stroke.is_some())
      || (style.underline_color.is_none() && style.opacity < 1.0))
}

pub(super) fn materialize(
  items: &mut Vec<PageItem>,
  start: usize,
  import: &PowerPointImport,
  runtime: TextLoweringRuntime<'_>,
  metrics: &mut TextMetrics,
) {
  for item in &mut items[start..] {
    if let PageItem::Group { items, .. } = item {
      materialize(items, 0, import, runtime, metrics);
    }
  }
  let Some(first) = items[start..]
    .iter()
    .position(|item| matches!(item, PageItem::Text(text) if needs_separate_paint(&text.style)))
  else {
    return;
  };
  // Keep the original text as a sibling. Wrapping a searchable run and its
  // decoration together places the text inside a PDF Form XObject.
  for mut item in items.split_off(start + first) {
    let layers = match &mut item {
      PageItem::Text(text) if needs_separate_paint(&text.style) => {
        paint(text, import, runtime, metrics)
      }
      _ => Vec::new(),
    };
    items.push(item);
    items.extend(layers);
  }
}

fn paint(
  text: &mut TextItem,
  import: &PowerPointImport,
  runtime: TextLoweringRuntime<'_>,
  metrics: &mut TextMetrics,
) -> Vec<PageItem> {
  let style = &text.style;
  let glyph = style.pdf_glyph_outline_options.as_deref();
  let glyph_fill = glyph.and_then(|options| options.fill.as_ref());
  let glyph_stroke = glyph.and_then(|options| options.outline_stroke.as_ref());
  let width = if let Some(visible) = style
    .decoration_end
    .and_then(|end| text.text.get(..end.offset()))
  {
    metrics.measure_text(visible, style)
  } else {
    powerpoint_text_effect_run_advance(text, metrics)
  };
  if width <= 0.0 {
    return Vec::new();
  }
  let mut stroke = match style.drawingml_underline_outline.as_deref() {
    None => glyph_stroke.cloned(),
    Some(line) => {
      let mut pen = (**style).clone();
      apply_text_outline(import, runtime.slide, line, &mut pen);
      pen
        .pdf_glyph_outline_options
        .as_ref()
        .and_then(|options| options.outline_stroke.clone())
    }
  };
  let mut fill = style
    .drawingml_underline_fill
    .as_deref()
    .cloned()
    .or_else(|| {
      style
        .underline_color
        .map(|color| common::Fill::Solid(common_rgb(color, 1.0)))
    })
    .or_else(|| glyph_fill.cloned())
    .unwrap_or_else(|| common::Fill::Solid(common_rgb(style.color, style.opacity)));
  let decoration = metrics.powerpoint_text_decoration_metrics(&**style, text.line_height_pt);
  let baseline = text.y_pt + pptx_text_baseline_offset(text, metrics);
  let top = baseline + units::quantize_points_to_office_print_grid(decoration.underline_offset_pt);
  let mut bounds = common_rect(text.x_pt, top, width, decoration.underline_width_pt);
  let mut commands = common::drawingml_geometry::rectangle_path_commands(bounds);
  let (x, y) = text.rotation_center_pt.unwrap_or((text.x_pt, baseline));
  let transform = Affine::rotate_about(
    f64::from(style.rotation_deg).to_radians(),
    (f64::from(x), f64::from(y)),
  );
  if let common::Fill::Gradient(gradient) = &mut fill {
    bind_character_gradient(gradient, bounds, transform);
  }
  if let Some(gradient) = stroke.as_mut().and_then(|pen| pen.gradient.as_mut()) {
    bind_character_gradient(gradient, bounds, transform);
  }
  if style.rotation_deg != 0.0 {
    commands = transform_commands(commands, transform);
    let rect = transform_rect_bounds(
      KurboRect::new(
        text.x_pt.into(),
        top.into(),
        (text.x_pt + width).into(),
        (top + decoration.underline_width_pt).into(),
      ),
      transform,
    );
    bounds = common_rect(
      rect.x0 as f32,
      rect.y0 as f32,
      rect.width() as f32,
      rect.height() as f32,
    );
  }
  let path = common::PathItem {
    bounds,
    commands,
    closed: true,
    fill,
    stroke,
    ..Default::default()
  };
  let mut layers = vec![PageItem::Path(path)];
  if let (Some(effects), Some(slide)) = (&style.drawingml_text_effects, runtime.slide) {
    // The underline is a separate path, but its shadow is still a
    // character effect. Scale both blur and displacement with the line.
    let mut effects = effects.clone();
    prepare_run_effect_raster(&mut effects, text, metrics);
    finish_shape_effect_raster(
      &mut layers,
      0,
      ShapeEffectRasterContext {
        resources: super::ShapeEffectResources::Slide { import, slide },
        fixed_output: runtime.fixed_output,
        source: Some(ShapeEffectSource::Resolved(&effects)),
        bounds,
        rotation_degrees: style.rotation_deg,
        camera_shape_rotation_degrees: 0.0,
        placeholder: None,
        scene3d: None,
        shape3d: None,
        outlined_opaque_fill: None,
        flat_shadow_clip: None,
        children_source: false,
        picture_path: None,
      },
    );
  }
  text.style.underline = false;
  if let Some(clip) = text.paint_clip {
    vec![PageItem::Group {
      items: layers,
      mask: None,
      clip: Some(clip.into()),
      transform: None,
      blend_mode: common::BlendMode::Normal,
      opacity: 1.0,
    }]
  } else {
    layers
  }
}
