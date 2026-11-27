//! A Word character border encloses adjacent equal-bordered runs on each
//! physical line. Its two sides consume line width even at zero border spacing.
use super::*;

pub(super) fn inset(border: Option<BorderStyle>) -> f32 {
  border.map_or(0.0, |b| b.width_pt + b.spacing_pt)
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
      inset: inset(border),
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
    if self.border.dash_pattern != BorderDashPattern::Solid {
      let half = self.border.spacing_pt + self.border.width_pt * 0.5;
      let (left, right) = (self.left - half, self.right + half);
      let (top, bottom) = (self.top - half, self.bottom + half);
      for (x1, y1, x2, y2) in [
        (left, top, right, top),
        (left, bottom, right, bottom),
        (left, top, left, bottom),
        (right, top, right, bottom),
      ] {
        push_styled_line(page, x1, y1, x2, y2, self.border);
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
        self.border,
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
