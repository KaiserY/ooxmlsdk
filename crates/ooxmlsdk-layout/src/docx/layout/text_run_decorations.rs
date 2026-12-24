//! Word paints the decorations of a relief run across the original span,
//! even when its raised and recessed text is emitted one cluster at a time.
use super::*;

const DOT: f32 = units::POINTS_PER_INCH / WORD_FIXED_OUTPUT_DPI;

fn span_strike(style: &TextStyle) -> bool {
  style.strikethrough
    && (style.wordprocessing_double_strike || style.legacy_relief != LegacyTextRelief::None)
}

fn double_wave(style: &TextStyle) -> bool {
  style.underline && style.wordprocessing_underline == w::UnderlineValues::WavyDouble
}

pub(super) fn requires_span(style: &TextStyle) -> bool {
  span_strike(style) || double_wave(style)
}

pub(super) fn take_span(
  text: &mut TextItem,
  next: Option<&PageItem>,
  metrics: &mut TextMetrics,
) -> Vec<PageItem> {
  let mut items = Vec::new();
  if !requires_span(&text.style) || text.style.rotation_deg != 0.0 || text.style.semantic_only {
    return items;
  }
  let left = text.decoration_span_start_x_pt.unwrap_or(text.x_pt);
  // Keep the expanded blank at a run boundary. Only line-final justification
  // discards its last blank from the painted span.
  let continues = matches!(next, Some(PageItem::Text(run))
    if run.y_pt == text.y_pt && run.x_pt > text.x_pt);
  let visible = if text.word_spacing_pt > 0.0 && !continues {
    text.text.trim_end_matches(' ')
  } else {
    &text.text
  };
  let width = text.x_pt - left
    + metrics.measure_text(visible, &text.style)
    + visible.matches(' ').count() as f32 * text.word_spacing_pt;
  if !width.is_finite() || width <= 0.0 {
    return items;
  }
  let baseline = text
    .wordprocessing_line_metrics
    .and_then(|line| common::wordprocessing_device::line_baseline(line, text.y_pt))
    .map(|y| y - text.style.baseline_shift_pt)
    .unwrap_or_else(|| section_body_paint_baseline(text, metrics));
  let realized = word_fixed_output_common_text_style(text.style.clone());
  let pen = metrics.text_decoration_metrics(&realized);
  let style = &mut text.style;
  // Avoid expanding an unbounded imported advance into a path. The original
  // underline remains on the text when the span exceeds the device range.
  if double_wave(style) && width / DOT <= u16::MAX as f32 {
    // Word uses two 2-dot pens with a 10-dot half period. The amplitude
    // grows with the realized em. Each relief layer has its own wave.
    let em = realized.font_size.0;
    let height = word_fixed_output_nearest_printer_grid_pt(em / 50.0).max(DOT);
    let gap = word_fixed_output_nearest_printer_grid_pt(pen.underline_width_pt / 2.0)
      .max(2.0 * DOT)
      + 2.0 * DOT;
    let top = baseline + word_fixed_output_nearest_printer_grid_pt(em / 16.0);
    let color = style.underline_color.unwrap_or(style.color);
    for y in [top, top + gap] {
      let mut paint = |offset: f32, ink| {
        items.push(wave(left + offset, y + offset, width, height, ink));
      };
      if let Some((down, up, _)) = legacy_relief_layers(style.legacy_relief) {
        // Unlike glyphs, waves are centered on the unshifted run.
        paint(WORD_LEGACY_RELIEF_OFFSET_PT, down);
        paint(-WORD_LEGACY_RELIEF_OFFSET_PT, up);
      }
      paint(0.0, color);
    }
    style.underline = false;
  }
  if span_strike(style) {
    // As for note separators, OS/2 yStrikeoutPosition owns the top edge.
    // Double strike moves two bands by one thickness either side of it.
    let top = baseline - word_fixed_output_nearest_printer_grid_pt(pen.strikethrough_offset_pt);
    let thickness = word_fixed_output_nearest_printer_grid_pt(pen.strikethrough_width_pt).max(DOT);
    let color = strike_color(style);
    let mut band = |y_pt| {
      items.push(PageItem::Fill(FillItem {
        x_pt: left,
        y_pt,
        width_pt: width,
        height_pt: thickness,
        paint: ShadingPaint::Solid(color),
      }));
    };
    if style.wordprocessing_double_strike {
      band(top + thickness);
      band(top - thickness);
    } else {
      band(top);
    }
    style.strikethrough = false;
  }
  items
}

fn strike_color(style: &TextStyle) -> RgbColor {
  // Native white, near-white and colored controls distinguish the exact
  // white relief fallback from automatic contrast or a luminance threshold.
  if style.legacy_relief != LegacyTextRelief::None
    && matches!(
      style.color,
      RgbColor {
        r: 255,
        g: 255,
        b: 255
      }
    )
  {
    WORD_LEGACY_EFFECT_BLACK
  } else {
    style.color
  }
}

fn wave(left: f32, top: f32, width: f32, height: f32, color: RgbColor) -> PageItem {
  let step = 10.0 * DOT;
  let mut commands = vec![common::PathCommand::MoveTo(common_point(
    left,
    top + height,
  ))];
  let mut x = left;
  let mut y = top + height;
  for index in 0..(width / step).ceil() as usize {
    let end = left + ((index + 1) as f32 * step).min(width);
    let mid = (x + end) / 2.0;
    let next = if index % 2 == 0 { top } else { top + height };
    commands.push(common::PathCommand::CubicTo {
      control1: common_point(mid, y),
      control2: common_point(mid, next),
      end: common_point(end, next),
    });
    x = end;
    y = next;
  }
  PageItem::Path(Box::new(common::PathItem {
    bounds: common_rect(left, top, width, height),
    commands,
    stroke: Some(common::Stroke {
      width: common::Pt(2.0 * DOT),
      color: common_rgb(color, 1.0),
      ..Default::default()
    }),
    ..Default::default()
  }))
}
