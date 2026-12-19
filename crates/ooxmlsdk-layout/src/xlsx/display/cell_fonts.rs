use std::ops::Range;
use std::sync::Arc;

use icu_segmenter::GraphemeClusterSegmenter;
use ooxmlsdk_fonts::FontCoverage;

use crate::{model::TextStyle, text_metrics::TextMetrics};

pub(super) struct FontPortion {
  pub(super) range: Range<usize>,
  pub(super) fallback: Option<&'static str>,
}

impl FontPortion {
  pub(super) fn apply(&self, style: &mut TextStyle) {
    if let Some(family) = self.fallback {
      style.font_family = Some(Arc::from(family));
      style.east_asia_font_family = None;
      style.complex_font_family = None;
      style.font_charset = None;
    }
  }
}

pub(super) fn measure_linked_portions(
  text: &str,
  style: &TextStyle,
  metrics: &mut TextMetrics,
  mut measure: impl FnMut(&str, &TextStyle, &mut TextMetrics) -> f32,
) -> Option<f32> {
  Some(
    linked_portions(text, style, metrics)?
      .into_iter()
      .map(|portion| {
        let mut style = style.clone();
        portion.apply(&mut style);
        style.semantic_character_advances_pt = None;
        measure(&text[portion.range], &style, metrics)
      })
      .sum(),
  )
}

pub(super) fn linked_portions(
  text: &str,
  style: &TextStyle,
  metrics: &mut TextMetrics,
) -> Option<Vec<FontPortion>> {
  if text.is_ascii() {
    return None;
  }
  let family = style.font_family.as_deref()?;
  let (primary, western) = if family.eq_ignore_ascii_case("DengXian") || family == "等线" {
    ("DengXian", Some("Times New Roman"))
  } else if family.eq_ignore_ascii_case("SimSun") || family == "宋体" {
    ("SimSun", Some("Times New Roman"))
  } else if family.eq_ignore_ascii_case("SimHei") || family == "黑体" {
    ("SimHei", Some("Courier New"))
  } else if text.contains(['\u{2010}', '\u{2011}']) {
    let primary = if super::super::styles::arial_alias_charset(family).is_some() {
      "Arial"
    } else {
      ["Arial", "Calibri", "Courier New", "Verdana"]
        .into_iter()
        .find(|face| family.eq_ignore_ascii_case(face))?
    };
    (primary, None)
  } else {
    return None;
  };
  if !text
    .chars()
    .any(|character| fallback_family(character, western).is_some())
  {
    return None;
  }
  let coverage = metrics.auxiliary_font_coverage(primary)?;
  let segmenter = GraphemeClusterSegmenter::new();
  let mut portions = Vec::<FontPortion>::new();
  let mut linked: Option<(&'static str, Arc<FontCoverage>)> = None;
  let mut has_fallback = false;
  let mut start = 0;
  for end in segmenter.segment_str(text).skip(1) {
    let cluster = &text[start..end];
    if covers(&coverage, cluster) {
      linked = None;
    } else if !linked
      .as_ref()
      .is_some_and(|(_, face)| covers(face, cluster))
    {
      // Keep a working fallback across adjacent missing glyphs, including
      // across scripts. A covered space starts the next lookup afresh.
      linked = cluster
        .chars()
        .find_map(|character| fallback_family(character, western))
        .and_then(|family| Some((family, metrics.auxiliary_font_coverage(family)?)))
        .filter(|(_, face)| covers(face, cluster));
    }
    let fallback = linked.as_ref().map(|(family, _)| *family);
    has_fallback |= fallback.is_some();
    if let Some(previous) = portions
      .last_mut()
      .filter(|previous| previous.fallback == fallback)
    {
      previous.range.end = end;
    } else {
      portions.push(FontPortion {
        range: start..end,
        fallback,
      });
    }
    start = end;
  }
  has_fallback.then_some(portions)
}

fn covers(coverage: &FontCoverage, text: &str) -> bool {
  text
    .chars()
    .all(|character| coverage.contains_char(character))
}

fn fallback_family(character: char, western: Option<&'static str>) -> Option<&'static str> {
  match character {
    // Excel links uncovered hyphens and nonbreaking hyphens to the
    // same math face, including in bold runs.
    '\u{2010}' | '\u{2011}' => Some("Cambria Math"),
    '\u{2012}' => western,
    _ if western.is_none() => None,
    '\u{0250}'..='\u{02af}'
    | '\u{0600}'..='\u{08ff}'
    | '\u{1d00}'..='\u{1dbf}'
    | '\u{fb50}'..='\u{fdff}'
    | '\u{fe70}'..='\u{feff}' => western,
    '\u{0100}'..='\u{024f}' | '\u{0400}'..='\u{052f}' | '\u{1e00}'..='\u{1eff}' => Some("Cambria"),
    _ => None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn excel_preserves_covered_hyphens_and_links_missing_ones() {
    let mut metrics = TextMetrics::new();
    for (family, text, expected) in [
      ("Arial", "A‐Z", Some("Cambria Math")),
      ("Arial Cyr", "A‑Z", Some("Cambria Math")),
      ("Calibri", "A‐Z", None),
      ("Calibri", "A‑Z", Some("Cambria Math")),
      ("Times New Roman", "A‑Z", None),
      ("SimSun", "A‒Z", Some("Times New Roman")),
    ] {
      let style = TextStyle {
        font_family: Some(family.into()),
        ..Default::default()
      };
      let portions = linked_portions(text, &style, &mut metrics);
      assert_eq!(
        portions.and_then(|runs| runs[1].fallback),
        expected,
        "{family} {text}"
      );
    }
  }
}
