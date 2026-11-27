//! Per-grapheme orientation and OpenType alternates in mixed vertical writing.
use crate::{common, model::TextStyle, text_metrics::TextMetrics};
use icu_properties::{CodePointMapData, props::VerticalOrientation};
use icu_segmenter::GraphemeClusterSegmenter;
use ooxmlsdk_fonts::FeatureValue;
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VerticalGraphemeOrientation {
  Rotated,
  Upright(Option<common::OpenTypeVerticalFeature>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ShapeTextColumnSegment {
  pub(crate) byte_start: usize,
  pub(crate) byte_end: usize,
  pub(crate) character_start: usize,
  pub(crate) character_end: usize,
  pub(crate) orientation: VerticalGraphemeOrientation,
}

pub(crate) fn shape_text_column_segments(
  text: &str,
  style: &TextStyle,
  mixed: bool,
  text_metrics: &mut TextMetrics,
) -> Vec<ShapeTextColumnSegment> {
  // ECMA-376 Part 1 §20.1.10.83 assigns an orientation to each character,
  // but it does not split the shaping run. Word's fixed output keeps adjacent
  // rotated characters in one TJ operation, retaining kerning and one logical
  // searchable text run. Only an upright grapheme (and its optional vertical
  // OpenType alternate) requires an independent page-space placement.
  let mut segments = Vec::<ShapeTextColumnSegment>::new();
  let mut start = 0usize;
  let mut character_start = 0usize;
  for end in GraphemeClusterSegmenter::new().segment_str(text).skip(1) {
    let Some(cluster) = text.get(start..end) else {
      start = end;
      continue;
    };
    let cluster_character_count = cluster.chars().count();
    let character_end = character_start + cluster_character_count;
    let orientation = if mixed {
      mixed_vertical_grapheme_orientation(cluster, style, text_metrics)
    } else {
      VerticalGraphemeOrientation::Upright(None)
    };
    if orientation == VerticalGraphemeOrientation::Rotated
      && let Some(segment) = segments
        .last_mut()
        .filter(|segment| segment.orientation == VerticalGraphemeOrientation::Rotated)
    {
      segment.byte_end = end;
      segment.character_end = character_end;
    } else {
      segments.push(ShapeTextColumnSegment {
        byte_start: start,
        byte_end: end,
        character_start,
        character_end,
        orientation,
      });
    }
    character_start = character_end;
    start = end;
  }

  segments
}

fn mixed_vertical_grapheme_orientation(
  cluster: &str,
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
) -> VerticalGraphemeOrientation {
  let Some(character) = cluster.chars().next() else {
    return VerticalGraphemeOrientation::Rotated;
  };
  let orientation = if style
    .east_asia_language
    .as_deref()
    .and_then(|language| language.split(['-', '_']).next())
    .is_some_and(|language| language.eq_ignore_ascii_case("zh"))
    && matches!(
      u32::from(character),
      0xFF1A | 0xFF1B | 0x02CA | 0x02CB | 0x02C7 | 0x02D9
    ) {
    VerticalOrientation::TransformedUpright
  } else {
    CodePointMapData::<VerticalOrientation>::new().get(character)
  };

  if orientation == VerticalOrientation::Upright {
    VerticalGraphemeOrientation::Upright(None)
  } else if orientation == VerticalOrientation::TransformedUpright {
    VerticalGraphemeOrientation::Upright(vertical_glyph_feature(cluster, style, text_metrics))
  } else if orientation == VerticalOrientation::TransformedRotated {
    vertical_glyph_feature(cluster, style, text_metrics)
      .map_or(VerticalGraphemeOrientation::Rotated, |feature| {
        VerticalGraphemeOrientation::Upright(Some(feature))
      })
  } else {
    VerticalGraphemeOrientation::Rotated
  }
}

fn vertical_glyph_feature(
  cluster: &str,
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
) -> Option<common::OpenTypeVerticalFeature> {
  let ordinary = text_metrics.shape_text(cluster, style)?;
  [
    (
      common::OpenTypeVerticalFeature::VerticalAlternatesAndRotation,
      "vrt2",
    ),
    (common::OpenTypeVerticalFeature::VerticalAlternates, "vert"),
  ]
  .into_iter()
  .find_map(|(feature, tag)| {
    let features = [FeatureValue {
      tag: Cow::Borrowed(tag),
      value: 1,
    }];
    let vertical = text_metrics.shape_text_with_features(cluster, style, &features)?;
    (!shaped_text_uses_same_glyphs(&ordinary, &vertical)).then_some(feature)
  })
}

fn shaped_text_uses_same_glyphs(
  left: &crate::text_metrics::ShapedText,
  right: &crate::text_metrics::ShapedText,
) -> bool {
  left.glyphs.len() == right.glyphs.len()
    && left
      .glyphs
      .iter()
      .zip(&right.glyphs)
      .all(|(left, right)| left.font_index == right.font_index && left.glyph_id == right.glyph_id)
}
