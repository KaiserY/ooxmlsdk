use super::*;

/// Preserve the finalized ideal width of a justified upright cell while
/// realizing its face's natural width on the printer. Interior punctuation
/// shares one contraction budget across all the formatting spans in a column.
pub(super) fn adjusted_metrics(
  text: &TextItem,
  start: usize,
  contractions: &mut Vec<(usize, i32)>,
  metrics: &mut TextMetrics,
) -> Option<Vec<(i32, i32)>> {
  let mut natural = text.style.clone();
  natural.cjk_punctuation_compression_ratio = 0.0;
  natural.wordprocessing_terminal_punctuation = None;
  natural.wordprocessing_justification_expansion_pt = None;
  let mut cells = metrics.word_printer_character_metrics(&text.text, &natural)?;
  let shaped = metrics.shape_text(&text.text, &text.style)?;
  if shaped.glyphs.len() != cells.len() {
    return None;
  }
  for (index, ((ideal, device), glyph)) in cells.iter_mut().zip(&shaped.glyphs).enumerate() {
    if glyph.x_offset_em != 0.0 || glyph.y_offset_em != 0.0 {
      return None;
    }
    let width = (glyph.x_advance_em * glyph.font_size_pt * 4096.0).round();
    if !(0.0..=common::wordprocessing_device::MAX_IDEAL_ADVANCE as f32).contains(&width) {
      return None;
    }
    let width = width as i32;
    let change = width - *ideal;
    let terminal = text
      .style
      .wordprocessing_terminal_punctuation
      .is_some_and(|(byte, _)| byte == glyph.text_range.start);
    if change < 0 && !terminal {
      contractions.push((start + index, -change));
    } else {
      *device += (f64::from(change) * 600.0 / (4096.0 * 72.0)).round() as i32;
    }
    *ideal = width;
  }
  Some(cells)
}

pub(super) fn realize_contractions(cells: &mut [(i32, i32)], contractions: &[(usize, i32)]) {
  if contractions.is_empty() {
    return;
  }
  let after: i64 = cells.iter().map(|cell| i64::from(cell.0)).sum();
  let loss: i64 = contractions.iter().map(|(_, loss)| i64::from(*loss)).sum();
  let dots =
    |ideal: i64| common::wordprocessing_device::source_coordinate_precise(ideal as f64 / 4096.0);
  let budget = dots(after + loss) - dots(after);
  // Convert both endpoints before sharing the difference. For example Word
  // removes 22 dots from three equal stops in a 418pt line on a 415.3pt
  // measure: 8, 7, 7. Independent per-stop rounding would remove 24.
  let mut shares: Vec<_> = contractions
    .iter()
    .map(|&(index, weight)| {
      let weighted = i128::from(budget) * i128::from(weight);
      (
        index,
        (weighted / i128::from(loss)) as i64,
        weighted % i128::from(loss),
      )
    })
    .collect();
  let remainder = budget - shares.iter().map(|share| share.1).sum::<i64>();
  shares.sort_by_key(|share| (std::cmp::Reverse(share.2), share.0));
  for (order, (index, share, _)) in shares.into_iter().enumerate() {
    cells[index].1 -= (share + i64::from((order as i64) < remainder)) as i32;
  }
}
