use std::ops::Range;
use std::sync::Arc;

use ooxmlsdk::schemas::x::PhoneticAlignmentValues;

use crate::model::{PageItem, TextItem, TextStyle};
use crate::text_metrics::TextMetrics;

use super::super::phonetics::PhoneticText;
use super::{XLSX_GRID_DOT_PT, fixed_output_device, fixed_output_gdi_cell_text_style};

struct BasePortion {
  item: usize,
  source: Range<usize>,
}

struct Reading {
  end_item: usize,
  source: Range<usize>,
  note: TextItem,
}

pub(super) fn add_readings(
  items: &mut Vec<PageItem>,
  source: &str,
  phonetics: &PhoneticText,
  style: &TextStyle,
  metrics: &mut TextMetrics,
) {
  let mut cursor = 0;
  let portions = items
    .iter()
    .enumerate()
    .filter_map(|(item, portion)| {
      let PageItem::Text(portion) = portion else {
        return None;
      };
      if portion.style.rotation_deg != 0.0 || portion.text.is_empty() {
        return None;
      }
      let start = cursor + source.get(cursor..)?.find(&portion.text)?;
      cursor = start + portion.text.len();
      Some(BasePortion {
        item,
        source: start..cursor,
      })
    })
    .collect::<Vec<_>>();
  let portion_at = |offset| {
    let index = portions.partition_point(|part| part.source.end <= offset);
    portions
      .get(index)
      .filter(|part| part.source.contains(&offset))
  };
  let mut readings = Vec::new();
  for run in &phonetics.runs {
    let Some(first) = portion_at(run.base.start) else {
      continue;
    };
    let Some(last) = portion_at(run.base.end - 1) else {
      continue;
    };
    let (PageItem::Text(first_text), PageItem::Text(last_text)) =
      (&items[first.item], &items[last.item])
    else {
      continue;
    };
    let baseline =
      first_text.y_pt + fixed_output_device::cell_text_baseline_offset(first_text, metrics);
    let end_baseline =
      last_text.y_pt + fixed_output_device::cell_text_baseline_offset(last_text, metrics);
    if (baseline - end_baseline).abs() > XLSX_GRID_DOT_PT {
      continue;
    }
    let x =
      first_text.x_pt + prefix_width(first_text, run.base.start - first.source.start, metrics);
    let right = last_text.x_pt + prefix_width(last_text, run.base.end - last.source.start, metrics);
    let base_width = (right - x).max(0.0);
    let (mut style, width) = fixed_output_gdi_cell_text_style(&run.text, style, metrics)
      .unwrap_or_else(|| (style.clone(), metrics.measure_text(&run.text, style)));
    let extra_width = (base_width - width).max(0.0);
    let align = phonetics.alignment;
    let centered_inset =
      ((extra_width / XLSX_GRID_DOT_PT).round() * 0.5).floor() * XLSX_GRID_DOT_PT;
    let mut note_x = x;
    if align == PhoneticAlignmentValues::Center {
      note_x += centered_inset;
    } else if align == PhoneticAlignmentValues::Distributed {
      if let Some(advances) = &mut style.semantic_character_advances_pt
        && let Some((_, preceding)) = Arc::make_mut(advances).split_last_mut()
        && !preceding.is_empty()
      {
        let gap = extra_width / preceding.len() as f32;
        let gap = (gap / XLSX_GRID_DOT_PT).round() * XLSX_GRID_DOT_PT;
        for advance in preceding {
          *advance += gap;
        }
      } else {
        note_x += centered_inset;
      }
    }
    let mut note = first_text.clone();
    note.text = run.text.clone();
    note.x_pt = note_x;
    note.style = Box::new(style);
    note.line_height_pt = metrics.vertical_metrics(&note.style).line_height_pt();
    // The base's authored printer ascent is the separation between its
    // baseline and the reading baseline, independent of the reading size.
    let ascent =
      super::super::worksheet::printer_font_vertical_metrics(&first_text.style, 0, metrics)
        .map_or_else(
          || metrics.vertical_metrics(&first_text.style).ascent_pt,
          |font| font.ascent_px * XLSX_GRID_DOT_PT,
        );
    note.y_pt = baseline - ascent - fixed_output_device::cell_text_baseline_offset(&note, metrics);
    readings.push(Reading {
      end_item: last.item,
      source: run.base.clone(),
      note,
    });
  }
  if readings.is_empty() {
    return;
  }
  readings.sort_by_key(|reading| (reading.end_item, reading.source.end));
  let mut readings = readings.into_iter().peekable();
  let mut portions = portions.into_iter().peekable();
  for (index, item) in std::mem::take(items).into_iter().enumerate() {
    let PageItem::Text(text) = item else {
      items.push(item);
      continue;
    };
    if !portions.peek().is_some_and(|part| part.item == index) {
      items.push(PageItem::Text(text));
      continue;
    }
    let portion = portions.next().expect("matched text portion");
    let mut start = 0;
    while let Some(reading) = readings.next_if(|reading| reading.end_item == index) {
      let edge = reading.source.start.saturating_sub(portion.source.start);
      let end = reading.source.end - portion.source.start;
      push_base(items, &text, start..edge, metrics);
      push_base(items, &text, edge.max(start)..end, metrics);
      start = start.max(end);
      items.push(PageItem::Text(reading.note));
    }
    if start == 0 {
      items.push(PageItem::Text(text));
    } else {
      push_base(items, &text, start..text.text.len(), metrics);
    }
  }
}

fn prefix_width(text: &TextItem, end: usize, metrics: &mut TextMetrics) -> f32 {
  let prefix = &text.text[..end];
  if let Some(advances) = &text.style.semantic_character_advances_pt
    && advances.len() == text.text.chars().count()
  {
    return advances[..prefix.chars().count()].iter().sum();
  }
  super::fixed_output_cell_portion_width(prefix, &text.style, metrics)
}

fn push_base(
  items: &mut Vec<PageItem>,
  text: &TextItem,
  range: Range<usize>,
  metrics: &mut TextMetrics,
) {
  if range.is_empty() {
    return;
  }
  let mut part = text.clone();
  part.x_pt += prefix_width(text, range.start, metrics);
  part.text = text.text[range.clone()].to_owned();
  if let Some(advances) = &text.style.semantic_character_advances_pt {
    let start = text.text[..range.start].chars().count();
    let end = start + part.text.chars().count();
    part.style.semantic_character_advances_pt = advances.get(start..end).map(Arc::from);
  }
  part.y_pt += fixed_output_device::cell_text_baseline_offset(text, metrics)
    - fixed_output_device::cell_text_baseline_offset(&part, metrics);
  items.push(PageItem::Text(part));
}
