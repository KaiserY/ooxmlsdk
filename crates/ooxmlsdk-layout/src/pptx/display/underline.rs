use super::*;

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
  column_width: f32,
) {
  for item in &mut items[start..] {
    if let PageItem::Group { items, .. } = item {
      materialize(items, 0, import, runtime, metrics, column_width);
    }
  }
  let Some(first) = items[start..]
    .iter()
    .position(|item| matches!(item, PageItem::Text(text) if text.style.underline))
  else {
    return;
  };
  // Keep the original text as a sibling. Wrapping a searchable run and its
  // decoration together places the text inside a PDF Form XObject.
  let mut row = UnderlineRow::default();
  for mut item in items.split_off(start + first) {
    if let PageItem::Text(text) = &mut item
      && text.style.underline
      && text.style.powerpoint_font_mode.is_shape_text()
      && text.style.rotation_deg == 0.0
      && text.paint_clip.is_none()
      && !needs_separate_paint(&text.style)
      && !text
        .style
        .drawingml_underline
        .is_some_and(common::DrawingmlUnderline::is_double)
    {
      let width = advance(text, metrics);
      let baseline = text.y_pt + pptx_text_baseline_offset(text, metrics);
      if row.bands.last().is_some_and(|last| {
        (last.x_pt + last.width_pt - text.x_pt).abs() >= 0.01
          || (row.baseline - baseline).abs() >= 0.01
      }) {
        row.flush(items, column_width);
      }
      if width > 0.0 {
        let style = &mut *text.style;
        let decoration = metrics.powerpoint_text_decoration_metrics(style, text.line_height_pt);
        row.baseline = baseline;
        row.offset += decoration.underline_offset_pt * width;
        row.thickness += decoration.underline_width_pt * width;
        row.length += width;
        let color = style.underline_color.unwrap_or(style.color);
        if let Some(last) = row.bands.last_mut()
          && last.fill_color == Some(color)
        {
          last.width_pt += width;
        } else {
          row.bands.push(RectItem {
            x_pt: text.x_pt,
            y_pt: 0.,
            width_pt: width,
            height_pt: 0.,
            fill_color: Some(color),
            fill_opacity: 1.,
            stroke: None,
            stroke_opacity: 1.,
          });
        }
        style.underline = false;
      }
      items.push(item);
      continue;
    }
    row.flush(items, column_width);
    let layers = match &mut item {
      PageItem::Text(text) if needs_separate_paint(&text.style) => {
        paint(text, import, runtime, metrics)
      }
      _ => Vec::new(),
    };
    items.push(item);
    items.extend(layers);
  }
  row.flush(items, column_width);
}

// PowerPoint measures a continuous underline across changes in size and
// face. Its vertical metrics are weighted by advance, then snapped once to
// the print grid. Only changes of ink start another band.
#[derive(Default)]
struct UnderlineRow {
  baseline: f32,
  length: f32,
  thickness: f32,
  offset: f32,
  bands: Vec<RectItem>,
}

impl UnderlineRow {
  fn flush(&mut self, items: &mut Vec<PageItem>, column_width: f32) {
    if self.bands.is_empty() {
      return;
    }
    let top =
      self.baseline + units::quantize_points_to_office_print_grid(self.offset / self.length);
    let height = units::quantize_points_to_office_print_grid(self.thickness / self.length);
    for mut band in self.bands.drain(..) {
      band.y_pt = top;
      band.height_pt = height;
      // Equal subdivisions span at most one quarter of the inner text
      // frame. Overflowing bands fall back to a rectangle. Keep collinear
      // vertices for the fractional edge coverage of a long, thin band.
      let width = band.width_pt;
      if width > column_width * 0.25
        && width <= column_width
        && let Some(color) = band.fill_color
      {
        use common::PathCommand::{Close, LineTo, MoveTo};
        let count = (4. * width / column_width).ceil() as usize;
        let x = |i| band.x_pt + width * i as f32 / count as f32;
        let mut commands = Vec::with_capacity(count * 2 + 3);
        commands.push(MoveTo(common_point(band.x_pt, top)));
        commands.extend((1..=count).map(|i| LineTo(common_point(x(i), top))));
        commands.extend(
          (0..=count)
            .rev()
            .map(|i| LineTo(common_point(x(i), top + height))),
        );
        commands.push(Close);
        items.push(PageItem::Path(common::PathItem {
          bounds: common_rect(band.x_pt, top, width, height),
          commands,
          closed: true,
          fill: common::Fill::Solid(common_rgb(color, 1.)),
          ..Default::default()
        }));
      } else {
        items.push(PageItem::Rect(band));
      }
    }
    self.length = 0.;
    self.offset = 0.;
    self.thickness = 0.;
  }
}

fn advance(text: &TextItem, metrics: &mut TextMetrics) -> f32 {
  let style = &text.style;
  if let Some(visible) = style
    .decoration_end
    .and_then(|end| text.text.get(..end.offset()))
  {
    metrics.measure_text(visible, style)
  } else {
    powerpoint_text_effect_run_advance(text, metrics)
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
  let width = advance(text, metrics);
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
