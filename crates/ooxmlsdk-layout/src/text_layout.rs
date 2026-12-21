pub(crate) mod vertical;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::ops::Range;
use std::sync::Arc;

use parley::fontique::{Blob, FontInfoOverride};
use parley::layout::{BreakReason, PositionedLayoutItem};
use parley::{
  FontContext, FontFamily, FontFamilyName, FontStyle, FontWeight, InlineBox, Layout, LayoutContext,
  OverflowWrap, TextStyle,
};
use rustc_hash::FxHashMap as HashMap;

use crate::fonts::{FontFaceCacheKey, FontStyleRef};
use crate::text_metrics::TextMetrics;

thread_local! {
  /// Parley documents `FontContext` as an application- or thread-level
  /// resource. Keeping both contexts here also lets Fontique retain parsed font
  /// metadata and Parley retain its shaping scratch buffers across paragraphs.
  static PARLEY_TEXT_CONTEXT: RefCell<ParleyTextContext> =
    RefCell::new(ParleyTextContext::default());
}

#[derive(Default)]
struct ParleyTextContext {
  font_context: FontContext,
  layout_context: LayoutContext<()>,
  aliases: HashMap<FontFaceCacheKey, Arc<str>>,
  next_alias: usize,
}

pub(crate) struct StyledTextSpan<'a, S: ?Sized> {
  pub range: Range<usize>,
  pub style: &'a S,
}

pub(crate) fn is_drawingml_printer_dash(ch: char) -> bool {
  matches!(ch, '-' | '\u{2011}' | '–' | '—')
}

/// Office emits consecutive identical dashes as one text operator, independently
/// of word wrapping. Hosts differ in which characters use this printer path.
pub(crate) fn drawingml_printer_text_portions(
  mut text: &str,
  is_dash: impl Fn(char) -> bool,
) -> impl Iterator<Item = &str> {
  std::iter::from_fn(move || {
    let first = text.chars().next()?;
    let end = if is_dash(first) {
      text.find(|ch| ch != first)
    } else {
      text.find(&is_dash)
    }
    .unwrap_or(text.len());
    let (portion, rest) = text.split_at(end);
    text = rest;
    Some(portion)
  })
}

/// Uses Parley's Unicode paragraph analysis and line breaker while keeping
/// `ooxmlsdk-fonts` as the source of truth for font selection. The returned
/// ranges index the original UTF-8 text and are intended to be shaped and
/// painted by the existing Office-specific text pipeline. The overflow policy
/// controls emergency breaks within words.
pub(crate) fn break_text_lines_with_overflow<S: FontStyleRef + ?Sized>(
  text: &str,
  spans: &[StyledTextSpan<'_, S>],
  max_advance: Option<f32>,
  overflow_wrap: OverflowWrap,
  text_metrics: &mut TextMetrics,
) -> Option<Vec<Range<usize>>> {
  break_text_lines_with_indent(text, spans, max_advance, 0.0, overflow_wrap, text_metrics)
    .map(|lines| lines.into_iter().map(|(range, _)| range).collect())
}

pub(crate) fn break_text_lines_with_indent<S: FontStyleRef + ?Sized>(
  text: &str,
  spans: &[StyledTextSpan<'_, S>],
  max_advance: Option<f32>,
  first_line_indent: f32,
  overflow_wrap: OverflowWrap,
  text_metrics: &mut TextMetrics,
) -> Option<Vec<(Range<usize>, BreakReason)>> {
  if text.is_empty() || spans.is_empty() {
    return Some(vec![(0..0, BreakReason::None)]);
  }

  PARLEY_TEXT_CONTEXT.with_borrow_mut(|context| {
    let mut layout = paragraph_layout(text, spans, &[], overflow_wrap, text_metrics, context)?;
    layout.set_text_indent(
      first_line_indent,
      parley::layout::IndentOptions {
        each_line: true,
        ..Default::default()
      },
    );
    layout.break_all_lines(max_advance);
    Some(
      layout
        .lines()
        .map(|line| (line.text_range(), line.break_reason()))
        .collect(),
    )
  })
}

pub(crate) struct InlineTextLine {
  pub text_range: Range<usize>,
  pub inline_boxes: Vec<u64>,
}

pub(crate) fn break_text_lines_with_inline_boxes<S: FontStyleRef + ?Sized>(
  text: &str,
  spans: &[StyledTextSpan<'_, S>],
  boxes: &[InlineBox],
  maximum_width_pt: f32,
  text_metrics: &mut TextMetrics,
) -> Option<Vec<InlineTextLine>> {
  PARLEY_TEXT_CONTEXT.with_borrow_mut(|context| {
    let mut layout = paragraph_layout(
      text,
      spans,
      boxes,
      OverflowWrap::BreakWord,
      text_metrics,
      context,
    )?;
    layout.break_all_lines(Some(maximum_width_pt));
    Some(
      layout
        .lines()
        .map(|line| InlineTextLine {
          text_range: line.text_range(),
          inline_boxes: line
            .items()
            .filter_map(|item| match item {
              PositionedLayoutItem::InlineBox(inline_box) => Some(inline_box.id),
              PositionedLayoutItem::GlyphRun(_) => None,
            })
            .collect(),
        })
        .collect(),
    )
  })
}

fn paragraph_layout<S: FontStyleRef + ?Sized>(
  text: &str,
  spans: &[StyledTextSpan<'_, S>],
  boxes: &[InlineBox],
  overflow_wrap: OverflowWrap,
  text_metrics: &mut TextMetrics,
  context: &mut ParleyTextContext,
) -> Option<Layout<()>> {
  // Parley's style table assigns a u16 index to each span.
  if spans.len() > usize::from(u16::MAX) + 1 {
    return None;
  }
  let mut span_aliases = Vec::with_capacity(spans.len());
  for span in spans {
    let span_text = text.get(span.range.clone())?;
    let shaped = text_metrics.shape_text(span_text, span.style)?;
    let mut names = Vec::with_capacity(shaped.font_faces.len());
    for face in shaped.font_faces {
      let key = face.cache_key();
      let alias = match context.aliases.entry(key) {
        Entry::Occupied(entry) => entry.get().clone(),
        Entry::Vacant(entry) => {
          let alias: Arc<str> = format!("ooxmlsdk-font-{}", context.next_alias).into();
          context.next_alias += 1;
          let data: Arc<dyn AsRef<[u8]> + Send + Sync> = face.data.clone();
          context.font_context.collection.register_fonts(
            Blob::new(data),
            Some(FontInfoOverride {
              family_name: Some(alias.as_ref()),
              ..FontInfoOverride::default()
            }),
          );
          entry.insert(alias.clone());
          alias
        }
      };
      if !names.iter().any(|name| name == &alias) {
        names.push(alias);
      }
    }
    if names.is_empty() {
      return None;
    }
    span_aliases.push(names);
  }

  let ParleyTextContext {
    font_context,
    layout_context,
    ..
  } = context;
  let mut builder = layout_context.style_run_builder(font_context, 1.0, false);
  builder.reserve(spans.len(), spans.len());
  for (span, aliases) in spans.iter().zip(span_aliases) {
    let mut style = TextStyle::<()>::default();
    style.font_family = FontFamily::List(Cow::Owned(
      aliases
        .into_iter()
        .map(|alias| FontFamilyName::Named(Cow::Owned(alias.to_string())))
        .collect(),
    ));
    style.font_size = span.style.font_size_pt();
    style.font_weight = if span.style.bold() {
      FontWeight::BOLD
    } else {
      FontWeight::NORMAL
    };
    style.font_style = if span.style.italic() {
      FontStyle::Italic
    } else {
      FontStyle::Normal
    };
    style.letter_spacing = span.style.character_spacing_pt();
    style.overflow_wrap = overflow_wrap;
    let style_index = builder.push_style(style, None);
    builder.push_style_run(style_index, span.range.clone());
  }

  for inline_box in boxes {
    builder.push_inline_box(inline_box.clone());
  }
  Some(builder.build(text))
}
