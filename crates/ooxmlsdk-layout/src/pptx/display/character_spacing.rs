//! PowerPoint character advances for wrapping and fixed-output text.

use std::{borrow::Cow, ops::Range, sync::Arc};

use icu_segmenter::options::{LineBreakOptions, LineBreakWordOption};
use icu_segmenter::{GraphemeClusterSegmenter, LineSegmenter};
use unicode_script::{Script, UnicodeScript};

use crate::fonts::FontStyleRef;
use crate::model::TextStyle;

use super::{
  PreparedTextRun, TextLine, TextLineLayoutContext, TextLineRun, TextLineRunKind, TextMetrics,
  drawingml_hard_lines, is_breakable_wrap_space, text_line_from_range,
};

/// Keep the kerning between a space and the following Latin word when
/// measuring the word for wrapping. The line break discards this adjustment.
pub(super) fn wrap_space_kerning(
  (left, left_style): (&str, &TextStyle),
  (right, right_style): (&str, &TextStyle),
  metrics: &mut TextMetrics,
) -> f32 {
  let Some(&first) = right.as_bytes().first() else {
    return 0.0;
  };
  if !left.ends_with(' ')
    || !first.is_ascii_alphanumeric()
    || !right_style.kerning_enabled()
    || !metrics.same_powerpoint_paint_font(left_style, right_style)
  {
    return 0.0;
  }
  let pair = [b' ', first];
  let pair = std::str::from_utf8(&pair).expect("ASCII pair");
  let (left, right) = pair.split_at(1);
  metrics.powerpoint_wrap_width_pt(pair, right_style)
    - metrics.powerpoint_wrap_width_pt(left, right_style)
    - metrics.powerpoint_wrap_width_pt(right, right_style)
}

/// Realize the word origins and their printer glyph cells before aligning the line.
pub(super) fn realize_paint_advances(
  line: &mut TextLine<'_>,
  metrics: &mut TextMetrics,
) -> Option<i64> {
  let mut cursor = crate::text_metrics::PowerPointTextAdvanceCursor::default();
  let mut master_width_steps = Some(0);
  let mut remaining = line.runs.as_mut_slice();
  while let Some(first) = remaining.first() {
    // Proofing, color and underline boundaries retain separate paint and
    // shadow operations, but PowerPoint kerns across them with the same font.
    let count = if can_realize_advances(first) {
      1 + remaining
        .windows(2)
        .take_while(|pair| {
          pair[0].trailing_spaces == 0
            && can_realize_advances(&pair[1])
            && metrics.same_powerpoint_paint_font(&first.style, &pair[1].style)
        })
        .count()
    } else {
      1
    };
    let (group, rest) = remaining.split_at_mut(count);
    remaining = rest;
    if group.len() > 1
      && let Some(steps) = realize_group(group, metrics, &mut cursor, &mut line.width_pt)
    {
      if let Some(width) = &mut master_width_steps {
        *width += steps;
      }
      continue;
    }
    // When a combined shape uses a ligature or a fallback face, individual
    // runs may still support the one-glyph-per-character printer model.
    for run in group {
      if can_realize_advances(run)
        && let Some(steps) = realize_group(
          std::slice::from_mut(run),
          metrics,
          &mut cursor,
          &mut line.width_pt,
        )
      {
        if let Some(width) = &mut master_width_steps {
          *width += steps;
        }
      } else {
        cursor = Default::default();
        master_width_steps = None;
      }
    }
  }
  master_width_steps
}

fn can_realize_advances(run: &TextLineRun<'_>) -> bool {
  !run.text.is_empty()
    && run.kind == TextLineRunKind::Text
    && run.math.is_none()
    && run.style.symbol_font_family.is_none()
    && run.style.semantic_character_advances_pt.is_none()
    && (run.text.is_ascii()
      || run
        .text
        .chars()
        .all(|c| matches!(c.script(), Script::Latin | Script::Common)))
}

fn realize_group(
  runs: &mut [TextLineRun<'_>],
  metrics: &mut TextMetrics,
  cursor: &mut crate::text_metrics::PowerPointTextAdvanceCursor,
  line_width: &mut f32,
) -> Option<i64> {
  let (first, rest) = runs.split_first()?;
  let mut text = Cow::Borrowed(first.text.as_str());
  for run in rest {
    text.to_mut().push_str(&run.text);
  }
  let trailing_spaces = runs.last()?.trailing_spaces;
  if trailing_spaces > 0 {
    text
      .to_mut()
      .extend(std::iter::repeat_n(' ', trailing_spaces));
  }
  let paint = metrics.powerpoint_text_portion_advances_pt(
    &text,
    trailing_spaces,
    &first.style,
    cursor,
    runs.iter().map(|run| run.text.as_str()),
  )?;
  let advances = paint.printer_advances_pt;
  if let [run] = runs {
    *line_width += set_paint_advances(run, advances);
  } else {
    let mut remaining = advances.as_ref();
    for run in runs {
      let (cells, next) = remaining.split_at(run.text.chars().count() + run.trailing_spaces);
      *line_width += set_paint_advances(run, cells.into());
      remaining = next;
    }
  }
  Some(paint.master_width_steps)
}

fn set_paint_advances(run: &mut TextLineRun<'_>, advances: Arc<[f32]>) -> f32 {
  let width = advances[..advances.len() - run.trailing_spaces]
    .iter()
    .sum();
  let delta = width - run.width_pt;
  run.width_pt = width;
  run.style.semantic_character_advances_pt = Some(advances);
  run.style.office_text_array = true;
  delta
}

/// Parley applies uniform letter spacing. Once a glyph reaches zero advance,
/// the physical positions no longer follow that spacing. PowerPoint also
/// skips a soft break immediately before a collapsed character, even if the
/// preceding space belongs to a different run.
pub(super) fn wrap_collapsed_cells<'a>(
  text: &str,
  runs: &[PreparedTextRun<'a>],
  context: TextLineLayoutContext<'_>,
  emergency: bool,
  metrics: &mut TextMetrics,
) -> Option<Vec<TextLine<'a>>> {
  if !runs.iter().any(|run| run.style.character_spacing_pt < 0.0) {
    return None;
  }
  let edges: Vec<_> = GraphemeClusterSegmenter::new().segment_str(text).collect();
  // Accumulate advances in logical grapheme order. RTL glyphs may arrive in
  // reverse order, and multiple positioned glyphs can occupy the same cell.
  let mut positions = vec![0.0_f64; edges.len()];
  let mut collapsed = vec![false; edges.len().checked_sub(1)?];
  for run in runs {
    let shaped = metrics.shape_text(&run.text, &run.style)?;
    for glyph in shaped.glyphs {
      let byte = run.range.start + glyph.text_range.start;
      let end = edges.partition_point(|&edge| edge <= byte);
      *positions.get_mut(end)? += f64::from(glyph.x_advance_em * glyph.font_size_pt);
      collapsed[end - 1] |= run.style.character_spacing_pt < 0.0;
    }
  }
  let mut pen = 0.0;
  for (width, tracked) in positions.iter_mut().skip(1).zip(&mut collapsed) {
    if !width.is_finite() || *width < 0.0 {
      return None;
    }
    *tracked &= *width == 0.0;
    pen += *width;
    *width = pen;
  }
  if !collapsed.contains(&true) {
    return None;
  }

  let mut options = LineBreakOptions::default();
  if !context.east_asian_line_break {
    options.word_option = Some(LineBreakWordOption::KeepAll);
  }
  let segmenter = LineSegmenter::new_auto(options);
  let mut lines = Vec::new();
  let mut offset = 0;
  for (paragraph, hard_break) in drawingml_hard_lines(text) {
    let mut line_start = edges.binary_search(&offset).ok()?;
    let mut word_start = line_start;
    let mut line_width = f64::from(context.line_boxes.first.width_pt);
    let render = |range: Range<usize>, metrics: &mut TextMetrics| {
      text_line_from_range(text, edges[range.start]..edges[range.end], runs, metrics)
    };
    for end in segmenter.segment_str(paragraph).skip(1) {
      // An ICU opportunity within a shaped grapheme cannot split that cell.
      let Ok(word_end) = edges.binary_search(&(offset + end)) else {
        continue;
      };
      if end < paragraph.len()
        && (collapsed[word_end]
          || context.hanging_punctuation
            && paragraph[end..].starts_with(super::is_hanging_punctuation))
      {
        continue;
      }
      let word = &text[edges[word_start]..edges[word_end]];
      let trimmed = word.trim_end_matches(is_breakable_wrap_space);
      let fit = edges.partition_point(|&b| b <= edges[word_start] + trimmed.len()) - 1;
      if word_start > line_start && positions[fit] - positions[line_start] > line_width + 0.01 {
        lines.push(render(line_start..word_start, metrics));
        line_start = word_start;
        line_width = f64::from(context.line_boxes.following.width_pt);
      }
      // Move a whole word to a fresh line before breaking an overlong word.
      // Its final fragment can still share its line with the following word.
      while emergency
        && fit > line_start + 1
        && positions[fit] - positions[line_start] > line_width + 0.01
      {
        let count = positions[line_start + 1..=fit]
          .partition_point(|&p| p - positions[line_start] <= line_width + 0.01);
        let next = line_start + count.max(1);
        lines.push(render(line_start..next, metrics));
        line_start = next;
        line_width = f64::from(context.line_boxes.following.width_pt);
      }
      word_start = word_end;
    }
    lines.push(render(line_start..word_start, metrics));
    offset += paragraph.len();
    if hard_break {
      // Keep CRLF together, as on the regular DrawingML token path.
      offset += if text[offset..].starts_with("\r\n") {
        2
      } else {
        text[offset..].chars().next()?.len_utf8()
      };
    }
  }
  if text.ends_with(['\r', '\n', '\u{2028}', '\u{2029}']) {
    lines.push(text_line_from_range(
      text,
      text.len()..text.len(),
      runs,
      metrics,
    ));
  }
  Some(lines)
}
