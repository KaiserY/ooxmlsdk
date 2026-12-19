//! A Word character border encloses adjacent equal-bordered runs on each
//! physical line. Its two sides consume line width even at zero border spacing.
use super::*;

const DOT: f32 = units::POINTS_PER_INCH / WORD_FIXED_OUTPUT_DPI;

// Vertical line metrics retain the logical BRC extent. The horizontal
// brush, gap and shadow advance in whole 600 dpi printer dots.
fn brush_width(border: BorderStyle) -> f32 {
  if border.width_pt <= 0.0 {
    return 0.0;
  }
  crate::docx::border_bands::device_bands(border)
    .into_iter()
    .sum::<i64>() as f32
    * DOT
}

fn gap(border: BorderStyle) -> f32 {
  (border.spacing_pt / DOT).floor() * DOT
}

pub(super) fn inset(border: BorderStyle) -> f32 {
  gap(border) + brush_width(border) * if border.shadow { 2.0 } else { 1.0 }
}

pub(super) struct RunEdges {
  pub inset: f32,
  opens: bool,
  pub closes: bool,
}

impl RunEdges {
  pub fn new(inlines: &[InlineItem], index: usize, style: &TextStyle) -> Self {
    let border = style.word_run_border.flatten();
    let joins = |item: &InlineItem| match item {
      InlineItem::Text(run) if !run.text.is_empty() => {
        Some(run.style.word_run_border.flatten() == border)
      }
      InlineItem::Text(_)
      | InlineItem::BookmarkStart(_)
      | InlineItem::SequenceCounter(_)
      | InlineItem::FormWidgetStart(_)
      | InlineItem::FormWidgetEnd(_)
      | InlineItem::LastRenderedPageBreak => None,
      _ => Some(false),
    };
    Self {
      inset: border.map_or(0.0, inset),
      opens: border.is_some() && inlines[..index].iter().rev().find_map(joins) != Some(true),
      closes: border.is_some() && inlines[index + 1..].iter().find_map(joins) != Some(true),
    }
  }

  pub fn opening(&self, offset: usize, at_line_start: bool) -> f32 {
    if at_line_start || (offset == 0 && self.opens) {
      self.inset
    } else {
      0.0
    }
  }
}

struct Frame {
  border: BorderStyle,
  baseline: f32,
  left: f32,
  top: f32,
  right: f32,
  bottom: f32,
}

impl Frame {
  fn draw(self, page: &mut Page) {
    let width = brush_width(self.border);
    let gap = gap(self.border);
    let border = BorderStyle {
      width_pt: width,
      spacing_pt: gap,
      shadow: false,
      ..self.border
    };
    let (left, right) = (self.left - gap, self.right + gap);
    let (top, bottom) = (self.top - gap, self.bottom + gap);
    if self.border.shadow {
      // Word reserves both edges but paints the black shadow only on the
      // trailing and bottom sides, offset by one complete brush.
      push_border_fill(
        page,
        (right + width, top, right + 2.0 * width, bottom + width),
        RgbColor::default(),
      );
      push_border_fill(
        page,
        (
          left,
          bottom + width,
          right + 2.0 * width,
          bottom + 2.0 * width,
        ),
        RgbColor::default(),
      );
    }
    if border.dash_pattern != BorderDashPattern::Solid {
      // Each side starts a new dash pattern after its corner.
      let half = width * 0.5;
      for y in [top - half, bottom + half] {
        for (from, to) in [(left - width, left), (left, right), (right, right + width)] {
          push_styled_line(page, from, y, to, y, border);
        }
      }
      for x in [left - half, right + half] {
        push_styled_line(page, x, top, x, bottom, border);
      }
    } else {
      push_inline_object_run_border(
        &mut page.items,
        (
          self.left,
          self.top,
          self.right - self.left,
          self.bottom - self.top,
        ),
        border,
      );
    }
  }
}

pub(super) fn paint(page: &mut Page, start: usize, metrics: &mut TextMetrics) {
  let mut output = Vec::new();
  let mut active: Option<Frame> = None;
  for item in &page.items[start..] {
    if let PageItem::Text(text) = item
      && let Some(border) = text.style.word_run_border.flatten()
      && border.width_pt > 0.0
      && !text.text.is_empty()
    {
      let baseline = text
        .wordprocessing_line_metrics
        .and_then(|line| common::wordprocessing_device::line_baseline(line, text.y_pt))
        .unwrap_or_else(|| section_body_paint_baseline(text, metrics));
      let cell = metrics.line_vertical_metrics_for_text(&text.text, &text.style);
      let top = baseline - cell.directwrite_baseline_offset_pt;
      let bottom = top + cell.line_height_pt().max(cell.windows_line_height_pt());
      let width = metrics.measure_text(&text.text, &text.style)
        + text.word_spacing_pt * text.text.matches(' ').count() as f32;
      let right = text.x_pt + width;
      if let Some(frame) = &mut active
        && frame.border == border
        && (frame.baseline - baseline).abs() < LAYOUT_EPSILON_PT
      {
        frame.left = frame.left.min(text.x_pt);
        frame.right = frame.right.max(right);
        frame.top = frame.top.min(top);
        frame.bottom = frame.bottom.max(bottom);
        continue;
      }
      if let Some(frame) = active.take() {
        output.push(frame);
      }
      active = Some(Frame {
        border,
        baseline,
        left: text.x_pt,
        right,
        top,
        bottom,
      });
    } else if let Some(frame) = active.take() {
      output.push(frame);
    }
  }
  if let Some(frame) = active {
    output.push(frame);
  }
  for frame in output {
    frame.draw(page);
  }
}
