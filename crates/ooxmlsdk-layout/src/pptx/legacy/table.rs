//! Promote an OfficeArt table group to the shared PowerPoint table layout.
//! Physical cell anchors describe the old grid. The row properties hold the
//! requested minima, so content may expand a row beyond its saved anchors.
use std::collections::HashMap;

use olecfsdk::office_art::{OfficeArtArrayData, OfficeArtPropertyValue};
use olecfsdk::ppt::{PptLiveShapeRef, PptLiveTableTrack};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

use super::{PropertyMap, Shape, master_to_emu};
use crate::pptx::drawingml::line::LineFill;
use crate::pptx::drawingml::table::{TableCell, TableCellBorders, TableProperties, TableRow};

pub(super) fn from_group(
  source: PptLiveShapeRef<'_>,
  properties: &PropertyMap<'_>,
  group: &Shape,
) -> Option<TableProperties> {
  // Preserve the original shapes for scaled, damaged or irregular grids.
  let OfficeArtPropertyValue::Array { value, .. } = &properties.get(&0x03a0)?.value else {
    return None;
  };
  let OfficeArtArrayData::TableRowHeights(minima) = &value.data else {
    return None;
  };
  let table = source.table().ok()??;
  let width = |col: &PptLiveTableTrack| i64::from(col.end) - i64::from(col.start);
  if table.rows.len() != minima.len()
    || table.rows.len().checked_mul(table.columns.len())? != table.cells.len()
    || master_to_emu(table.columns.iter().map(width).sum()) != group.size.cx
    || master_to_emu(table.rows.iter().map(width).sum()) != group.size.cy
  {
    return None;
  }
  let children: HashMap<_, _> = group
    .children
    .iter()
    .filter_map(|child| Some((child.id?, child)))
    .collect();
  let mut rows = minima
    .iter()
    .map(|&h| TableRow {
      height: master_to_emu(i64::from(h.max(0))),
      cells: Vec::with_capacity(table.columns.len()),
    })
    .collect::<Vec<_>>();
  for cell in &table.cells {
    let shape = children.get(&cell.shape.shape_id())?;
    let mut item = TableCell::empty();
    item.fill_properties.clone_from(&shape.fill_properties);
    item.text_body.clone_from(&shape.text_body);
    item.horizontal_overflow = a::TextHorizontalOverflowValues::Overflow;
    if let Some(body) = &item.text_body {
      item.vertical = body.display_properties.vertical;
      item.anchor = body.display_properties.anchor;
      item.anchor_center = body.display_properties.anchor_center;
      if let Some(properties) = body.body_properties.as_deref() {
        let margins = &mut item.margins;
        for (source, target) in [
          (properties.left_inset, &mut margins.left),
          (properties.right_inset, &mut margins.right),
          (properties.top_inset, &mut margins.top),
          (properties.bottom_inset, &mut margins.bottom),
        ] {
          if let Some(value) = source {
            *target = i32::try_from(value.to_emu()).ok()?;
          }
        }
      }
    }
    let line = shape.line_properties.clone();
    item.borders = TableCellBorders {
      top: line.clone(),
      left: line.clone(),
      right: line.clone(),
      bottom: line,
      ..Default::default()
    };
    rows[cell.row].cells.push(item);
  }
  // A single line can cover multiple cells. Assign it to the first
  // adjacent cell in painting order so a shared edge is stroked once.
  for border in table.borders {
    let area = border.anchor().ok()??;
    let shape = children.get(&border.shape_id())?;
    let mut line = shape.line_properties.clone()?;
    if !matches!(line.fill, LineFill::None) {
      line.width_emu.get_or_insert(9525);
    }
    let left = boundary(&table.columns, area.left)?;
    let right = boundary(&table.columns, area.right)?;
    let top = boundary(&table.rows, area.top)?;
    let bottom = boundary(&table.rows, area.bottom)?;
    if top == bottom {
      for cell in &mut rows[top.saturating_sub(1)].cells[left.min(right)..left.max(right)] {
        if top == 0 {
          cell.borders.top = Some(line.clone());
        } else {
          cell.borders.bottom = Some(line.clone());
        }
      }
    } else if left == right {
      for row in &mut rows[top.min(bottom)..top.max(bottom)] {
        let cell = &mut row.cells[left.saturating_sub(1)];
        if left == 0 {
          cell.borders.left = Some(line.clone());
        } else {
          cell.borders.right = Some(line.clone());
        }
      }
    } else {
      return None;
    }
  }
  Some(TableProperties {
    grid: table
      .columns
      .iter()
      .map(|col| master_to_emu(width(col)))
      .collect(),
    rows,
    ..Default::default()
  })
}

fn boundary(tracks: &[PptLiveTableTrack], position: i32) -> Option<usize> {
  if tracks.last()?.end == position {
    Some(tracks.len())
  } else {
    tracks
      .binary_search_by_key(&position, |track| track.start)
      .ok()
  }
}
