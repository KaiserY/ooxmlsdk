//! PowerPoint's mixed-orientation columns use the realized face for each glyph cell.
use super::{PageItem, TextItem, TextMetrics, pptx_text_baseline_offset, rotate_point};
use crate::text_layout::vertical::{VerticalGraphemeOrientation, shape_text_column_segments};
use skrifa::raw::{FontRef, TableProvider};

struct FontCell {
  turned_center_to_baseline: f32,
  upright_ascent_and_height: Option<(f32, f32)>,
}

impl FontCell {
  fn measure(item: &TextItem, metrics: &mut TextMetrics) -> Option<Self> {
    let shaped = metrics.shape_text(&item.text, &item.style)?;
    let glyph = shaped.glyphs.first()?;
    let face = shaped.font_faces.get(glyph.font_index)?;
    let font = FontRef::from_index(face.data.as_slice(), face.index).ok()?;
    let units = font.head().ok()?.units_per_em();
    if units == 0 {
      return None;
    }
    let scale = glyph.font_size_pt / f32::from(units);
    let os2 = font.os2().ok()?;
    let turned_center_to_baseline =
      (f32::from(os2.us_win_ascent()) - f32::from(os2.us_win_descent())) * scale / 2.0;
    // Calibri supplies ② but has no vertical metrics. PowerPoint keeps that
    // glyph sideways, while the same character from MS Gothic stays upright.
    let upright_ascent_and_height = font.vhea().ok().and_then(|_| {
      let hhea = font.hhea().ok()?;
      let ascent = f32::from(hhea.ascender().to_i16()) * scale;
      let descent = -f32::from(hhea.descender().to_i16()) * scale;
      Some((ascent, ascent + descent))
    });
    Some(Self {
      turned_center_to_baseline,
      upright_ascent_and_height,
    })
  }
}

fn position(
  piece: &mut TextItem,
  orientation: VerticalGraphemeOrientation,
  line_center: f32,
  metrics: &mut TextMetrics,
) {
  let Some(cell) = FontCell::measure(piece, metrics) else {
    return;
  };
  let center = line_center - piece.style.baseline_shift_pt;
  let baseline = if let VerticalGraphemeOrientation::Upright(feature) = orientation
    && let Some((ascent, height)) = cell.upright_ascent_and_height
  {
    piece.style.open_type_features.vertical_feature = feature;
    let origin = (piece.x_pt + ascent, center + height / 2.0);
    let pivot = piece.rotation_center_pt.unwrap_or((piece.x_pt, piece.y_pt));
    let origin = rotate_point(
      origin.0,
      origin.1,
      pivot.0,
      pivot.1,
      piece.style.rotation_deg.to_radians(),
    );
    piece.style.rotation_deg -= 90.0;
    piece.rotation_center_pt = Some(origin);
    piece.x_pt = origin.0;
    origin.1
  } else {
    center + cell.turned_center_to_baseline
  };
  piece.y_pt = baseline - pptx_text_baseline_offset(piece, metrics);
}

pub(super) fn place_line(
  items: &mut Vec<PageItem>,
  start: usize,
  line_y: f32,
  pitch: f32,
  metrics: &mut TextMetrics,
) {
  let center = line_y + pitch / 2.0;
  for item in items.split_off(start) {
    let PageItem::Text(mut source) = item else {
      items.push(item);
      continue;
    };
    if source.text.is_ascii() {
      position(
        &mut source,
        VerticalGraphemeOrientation::Rotated,
        center,
        metrics,
      );
      items.push(PageItem::Text(source));
      continue;
    }
    let segments = shape_text_column_segments(&source.text, &source.style, true, metrics);
    if let [only] = segments.as_slice() {
      position(&mut source, only.orientation, center, metrics);
      items.push(PageItem::Text(source));
      continue;
    }
    let mut x = source.x_pt;
    for segment in segments {
      let mut piece = source.clone();
      piece.text = source.text[segment.byte_start..segment.byte_end].to_owned();
      piece.style.semantic_character_advances_pt = source
        .style
        .semantic_character_advances_pt
        .as_deref()
        .and_then(|a| a.get(segment.character_start..segment.character_end))
        .map(Into::into);
      let width = piece
        .style
        .semantic_character_advances_pt
        .as_ref()
        .map_or_else(
          || metrics.measure_text(&piece.text, &piece.style),
          |advances| advances.iter().sum(),
        );
      piece.x_pt = x;
      position(&mut piece, segment.orientation, center, metrics);
      items.push(PageItem::Text(piece));
      x += width;
    }
  }
}
