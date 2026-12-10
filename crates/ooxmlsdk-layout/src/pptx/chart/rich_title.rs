use super::*;
use crate::pptx::display::{
  ParagraphLineSpacing, paragraph_line_spacing, paragraph_space_after, paragraph_space_before,
  powerpoint_line_ascent_with_explicit_spacing,
};

pub(super) struct Layout<'a> {
  pub bounds: PlotRect,
  insets: ChartTextBodyInsets,
  content_width: f32,
  alignment: a::TextAlignmentTypeValues,
  lines: Vec<Line<'a>>,
  paint_clip: Option<crate::common::Rect>,
  worksheet_title: bool,
}

struct Line<'a> {
  runs: Vec<Run<'a>>,
  width: f32,
  top: f32,
  ascent: f32,
  descent: f32,
}

struct Run<'a> {
  text: &'a str,
  style: &'a TextStyle,
  width: f32,
}

pub(super) fn layout<'a>(
  frame: ChartFrame,
  rich: &'a c::RichText,
  styles: &'a ChartTitleRichStyle,
  device: f32,
  worksheet_title: bool,
  metrics: &mut TextMetrics,
) -> Layout<'a> {
  // An automatic worksheet title uses fixed margins, including when the
  // plot is positioned independently and the rich body carries insets.
  let inset_properties = (!worksheet_title).then_some(rich.body_properties.as_ref());
  let insets = chart_data_label_insets_with_fallback(inset_properties, None, true);
  let maximum_width = (frame.width_pt * 0.8 - insets.left - insets.right).max(0.0);
  let wrap_width =
    (rich.body_properties.wrap != Some(a::TextWrappingValues::None)).then_some(maximum_width);
  let properties = rich.paragraph[0].paragraph_properties.as_deref();
  let alignment = properties
    .and_then(|properties| properties.alignment)
    .unwrap_or(a::TextAlignmentTypeValues::Center);
  let default_spacing = properties
    .and_then(|properties| properties.line_spacing.as_deref())
    .map_or(ParagraphLineSpacing::Default, paragraph_line_spacing);
  let default_before = properties
    .and_then(|properties| properties.space_before.as_deref())
    .map(paragraph_space_before);
  let default_after = properties
    .and_then(|properties| properties.space_after.as_deref())
    .map(paragraph_space_after);
  let space_before_first = rich
    .body_properties
    .use_paragraph_spacing
    .as_ref()
    .is_none_or(|value| value.as_bool());
  let mut lines = Vec::new();
  let mut height = 0.0;
  let mut width = 0.0_f32;
  for (index, (paragraph, paragraph_style)) in
    rich.paragraph.iter().zip(&styles.paragraphs).enumerate()
  {
    let properties = paragraph.paragraph_properties.as_deref();
    let spacing = properties
      .and_then(|properties| properties.line_spacing.as_deref())
      .map_or(default_spacing, paragraph_line_spacing);
    let before = properties
      .and_then(|properties| properties.space_before.as_deref())
      .map(paragraph_space_before)
      .or(default_before);
    let after = properties
      .and_then(|properties| properties.space_after.as_deref())
      .map(paragraph_space_after)
      .or(default_after);
    let mut paragraph_lines = paragraph_lines(
      paragraph,
      paragraph_style,
      &styles.default,
      wrap_width,
      metrics,
    );
    if (index > 0 || space_before_first)
      && let Some(before) = before
      && let Some(line) = paragraph_lines.first()
    {
      height += before.points(line.ascent + line.descent);
    }
    // The generated title retains the last paragraph's after-spacing in
    // its fitted bounds. spcFirstLastPara only changes the opening gap.
    let trailing = after
      .zip(paragraph_lines.last())
      .map_or(0.0, |(gap, line)| gap.points(line.ascent + line.descent));
    for line in &mut paragraph_lines {
      let natural = line.ascent + line.descent;
      let advance = match spacing {
        ParagraphLineSpacing::Default => natural,
        ParagraphLineSpacing::Percent(ratio) => natural * ratio,
        ParagraphLineSpacing::Points(points) => points,
      };
      if !matches!(
        spacing,
        ParagraphLineSpacing::Default | ParagraphLineSpacing::Percent(1.0)
      ) {
        let descent = (advance <= natural).then_some(line.descent);
        line.ascent = powerpoint_line_ascent_with_explicit_spacing(advance, descent);
      }
      line.top = height;
      width = width.max(line.width);
      height += advance;
    }
    height += trailing;
    lines.append(&mut paragraph_lines);
  }

  // No-wrap text aligns within its natural width. The title frame itself
  // still has the 80% cap, and paint can extend to the chart edge.
  let content_width = width;
  let frame_width = content_width.min(maximum_width) + insets.left + insets.right;
  let bounds = PlotRect {
    left: frame.x_pt + (frame.width_pt - frame_width) * 0.5,
    top: frame.y_pt + 6.0 * device,
    width: frame_width,
    height: height + insets.top + insets.bottom,
  };
  let paint_clip = (content_width > maximum_width
    || bounds.top + bounds.height > frame.y_pt + frame.height_pt)
    .then(|| common_rect(frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt));
  Layout {
    bounds,
    insets,
    content_width,
    alignment,
    lines,
    paint_clip,
    worksheet_title,
  }
}

fn paragraph_lines<'a>(
  paragraph: &'a a::Paragraph,
  styles: &'a ChartTitleParagraphStyle,
  default: &'a TextStyle,
  wrap_width: Option<f32>,
  metrics: &mut TextMetrics,
) -> Vec<Line<'a>> {
  let mut lines = Vec::new();
  let mut fragments = Vec::new();
  for (run_index, choice) in paragraph.paragraph_choice.iter().enumerate() {
    let text = match choice {
      a::ParagraphChoice::Run(run) => run.text.as_str(),
      a::ParagraphChoice::Field(field) => field.text.as_deref().unwrap_or_default(),
      a::ParagraphChoice::Break(_) => {
        append_lines(
          &mut lines,
          std::mem::take(&mut fragments),
          styles,
          default,
          Some(styles.choices[run_index].as_ref().unwrap_or(default)),
          wrap_width,
          metrics,
        );
        continue;
      }
      _ => continue,
    };
    for (index, part) in text.split('\n').enumerate() {
      if index > 0 {
        append_lines(
          &mut lines,
          std::mem::take(&mut fragments),
          styles,
          default,
          Some(styles.choices[run_index].as_ref().unwrap_or(default)),
          wrap_width,
          metrics,
        );
      }
      let part = part.trim_end_matches('\r');
      if !part.is_empty() {
        fragments.push(ChartTextFragment {
          run_index,
          text: part,
        });
      }
    }
  }
  append_lines(
    &mut lines,
    fragments,
    styles,
    default,
    styles.end.as_ref(),
    wrap_width,
    metrics,
  );
  lines
}

fn append_lines<'a>(
  lines: &mut Vec<Line<'a>>,
  fragments: Vec<ChartTextFragment<'a>>,
  styles: &'a ChartTitleParagraphStyle,
  default: &'a TextStyle,
  end_style: Option<&'a TextStyle>,
  wrap_width: Option<f32>,
  metrics: &mut TextMetrics,
) {
  let source = ChartTextFragments::new(fragments);
  let style_for = |index: usize| styles.choices[index].as_ref().unwrap_or(default);
  // Measure the full logical line so a title can wrap within styled text
  // without introducing additional break opportunities at run boundaries.
  let end = source.text.len();
  let ranges = if let Some(limit) = wrap_width.filter(|width| *width > 0.0 && end > 0) {
    chart_text_line_ranges(
      &source.text,
      limit,
      ChartLabelWrapping::default(),
      |range| {
        source
          .in_range(range.start, range.end)
          .map(|fragment| {
            let style = chart_layout_text(style_for(fragment.run_index), true);
            word_chart_tick_label_width(fragment.text, &style, metrics)
          })
          .sum()
      },
    )
    .0
  } else {
    std::iter::once(0..end).collect()
  };
  let count = ranges.len();
  for (index, range) in ranges.into_iter().enumerate() {
    let mut line = Line {
      runs: Vec::new(),
      width: 0.0,
      top: 0.0,
      ascent: 0.0,
      descent: 0.0,
    };
    for fragment in source.in_range(range.start, range.end) {
      let style = style_for(fragment.run_index);
      let design = chart_layout_text(style, true);
      let width = word_chart_tick_label_width(fragment.text, &design, metrics);
      line.width += width;
      line.runs.push(Run {
        text: fragment.text,
        style,
        width,
      });
      line.include_cell(fragment.text, &design, metrics);
    }
    if let Some(last) = line.runs.last() {
      if index + 1 == count && end_style.is_some() {
        // On a visible line Office includes the break/paragraph mark in
        // the title's default face at the size of the preceding run.
        // The mark's own size supplies the cell only for an empty line.
        let mut mark = default.clone();
        mark.font_size_pt = last
          .style
          .automatic_escapement_font_size_pt
          .or(last.style.drawingml_nominal_font_size_pt)
          .unwrap_or(last.style.font_size_pt);
        mark.automatic_escapement_font_size_pt = None;
        line.include_cell("Mg", &mark, metrics);
      }
    } else {
      line.include_cell(
        "Mg",
        &chart_layout_text(end_style.unwrap_or(default), true),
        metrics,
      );
    }
    lines.push(line);
  }
}

impl Line<'_> {
  fn include_cell(&mut self, text: &str, style: &TextStyle, metrics: &mut TextMetrics) {
    let mut style = Cow::Borrowed(style);
    if let Some(size) = style.automatic_escapement_font_size_pt {
      style.to_mut().font_size_pt = size;
    }
    let vertical = metrics.vertical_metrics_for_text(text, style.as_ref());
    let height = word_chart_natural_line_height(vertical);
    let ascent = vertical.directwrite_baseline_offset_pt;
    self.ascent = self.ascent.max(ascent);
    self.descent = self.descent.max(height - ascent);
  }
}

impl Layout<'_> {
  pub(super) fn lower(&self, items: &mut Vec<PageItem>, metrics: &mut TextMetrics) {
    for line in &self.lines {
      let room = (self.content_width - line.width).max(0.0);
      let offset = match self.alignment {
        a::TextAlignmentTypeValues::Left => 0.0,
        a::TextAlignmentTypeValues::Right => room,
        _ => room * 0.5,
      };
      let mut x = self.bounds.left + self.insets.left + offset;
      let top = self.bounds.top + self.insets.top + line.top;
      let mut runs = line.runs.iter().peekable();
      while let Some(run) = runs.next() {
        let mut text = run.text.to_owned();
        let mut width = run.width;
        if self.worksheet_title {
          // Excel retains a complete same-style portion at the page clip.
          while let Some(next) = runs.next_if(|next| next.style == run.style) {
            text.push_str(next.text);
            width += next.width;
          }
        }
        let mut style = run.style.clone();
        if self.worksheet_title {
          // The fitted line already used the nominal em. Pass the reduced
          // paint size and authored baseline displacement to the PDF writer.
          style.automatic_escapement_font_size_pt = None;
          style.automatic_escapement_complex_font_size_pt = None;
        }
        let y = top + chart_text_baseline_adjustment(line.ascent, metrics, &text, &style);
        push_text_with_paint_clip(items, x, y, text, style, self.paint_clip);
        if self.worksheet_title
          && let Some(PageItem::Text(item)) = items.last_mut()
        {
          item.preserve_text_portion = false;
        }
        x += width;
      }
    }
  }
}
