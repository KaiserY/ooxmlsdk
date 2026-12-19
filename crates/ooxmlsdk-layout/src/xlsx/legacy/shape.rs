//! OfficeArt worksheet captions and shape traversal shared with chart sheets.
use std::collections::HashMap;

use olecfsdk::office_art::{
  OfficeArtClientAnchor, OfficeArtClientMarker, OfficeArtIncompleteRecordData,
  OfficeArtPartialRecord, OfficeArtPropertyValue, OfficeArtRecord, OfficeArtRecordData as Art,
  OfficeArtShape, OfficeArtShapeFlags, shape_boolean_or,
};
use olecfsdk::xls::{
  MsoDrawingData, MsoDrawingHostData, NoteFlags, ObjCommonFlags, TxoRecord, XlsSheetRef,
};

use super::{CellAddress, SharedStringRun, StylesCatalog, rich_string};
use crate::model::RgbColor;

// Descend drawing and group containers in wire order. Only SpContainers
// with a ClientData marker consume an Obj, including non-caption shapes.
pub(super) fn containers(stream: &MsoDrawingData) -> impl Iterator<Item = &[OfficeArtRecord]> {
  nodes(stream).map(|(_, entries)| entries)
}

fn children(record: &OfficeArtRecord) -> Option<&[OfficeArtRecord]> {
  match &record.data {
    Art::Container(records) | Art::CompatibilityContainer(records) => Some(records),
    _ => None,
  }
}

pub(super) fn shape(entries: &[OfficeArtRecord]) -> Option<(u16, OfficeArtShape)> {
  entries.iter().find_map(|entry| match entry.data {
    Art::Shape(shape) => Some((entry.header.instance, shape)),
    _ => None,
  })
}

// MS-ODRAW SpgrContainer begins with the group's own SpContainer.
// The patriarch owns the sheet coordinate system and has no Obj record.
pub(super) fn nodes(
  stream: &MsoDrawingData,
) -> impl Iterator<Item = (Option<u32>, &[OfficeArtRecord])> {
  let mut stack = Vec::new();
  match stream {
    MsoDrawingData::Complete(data) => {
      stack.extend(data.records.iter().rev().map(|entry| (None, entry)));
    }
    MsoDrawingData::Partial(data) => {
      // A chart BOF can interrupt the sheet's DgContainer between two
      // complete SpContainers. Keep the first shape and its Obj paired
      // before traversing the continuation after the chart's EOF.
      let mut pending = data.sequence.records.iter().collect::<Vec<_>>();
      while let Some(entry) = pending.pop() {
        match entry {
          OfficeArtPartialRecord::Complete(record) => stack.push((None, record)),
          OfficeArtPartialRecord::Incomplete(record) => {
            if let OfficeArtIncompleteRecordData::Container(children) = &record.data {
              pending.extend(&children.records);
            }
          }
        }
      }
    }
    MsoDrawingData::Incomplete { .. } => {}
  }
  let mut shapes = Vec::new();
  while let Some((parent, record)) = stack.pop() {
    let Some(entries) = children(record) else {
      continue;
    };
    match record.header.record_type {
      0xf004 => {
        // The reader preserves property tables recovered from a damaged
        // record type. Excel discards the entire drawing in that case,
        // including earlier shapes. Other drawings remain independent.
        if entries.iter().any(|entry| {
          matches!(entry.data, Art::PropertyTable(_)) && !entry.header.is_property_table()
        }) {
          return Vec::new().into_iter();
        }
        shapes.push((parent, entries));
      }
      0xf003 => {
        let Some((head, rest)) = entries.split_first() else {
          continue;
        };
        let group = children(head)
          .and_then(shape)
          .filter(|(_, shape)| !shape.flags.contains(OfficeArtShapeFlags::PATRIARCH))
          .map(|(_, shape)| shape.shape_id);
        stack.extend(rest.iter().rev().map(|entry| (group, entry)));
        stack.push((parent, head));
      }
      _ => stack.extend(entries.iter().rev().map(|entry| (parent, entry))),
    }
  }
  shapes.into_iter()
}

pub(super) fn has_object(entries: &[OfficeArtRecord]) -> bool {
  entries
    .iter()
    .any(|entry| matches!(entry.data, Art::ClientMarker(OfficeArtClientMarker::Data)))
}

pub(super) fn shadow_enabled(entries: &[OfficeArtRecord]) -> bool {
  shape_boolean_or(entries, 0x023e, false)
}

pub(super) fn fit_shape_to_text(entries: &[OfficeArtRecord]) -> bool {
  shape_boolean_or(entries, 0x00be, false)
}

pub(super) fn auto_text_margin(entries: &[OfficeArtRecord]) -> bool {
  shape_boolean_or(entries, 0x00bc, false)
}

pub(super) fn properties(
  entries: &[OfficeArtRecord],
) -> impl DoubleEndedIterator<Item = (u16, u32)> {
  olecfsdk::office_art::shape_properties(entries).filter_map(|property| match property.value {
    OfficeArtPropertyValue::Simple(value) => Some((property.property_id, value)),
    _ => None,
  })
}

pub(super) fn anchor(entries: &[OfficeArtRecord]) -> Option<[u16; 8]> {
  entries.iter().find_map(|entry| match entry.data {
    Art::ClientAnchor(OfficeArtClientAnchor::Words18 { coordinates, .. }) => Some(coordinates),
    _ => None,
  })
}

// ClientTextbox consumes a TxO independently of ClientData/Obj, including
// captions on controls and hidden notes. Match before filtering by kind.
pub(super) fn take_textbox<'a>(
  entries: &[OfficeArtRecord],
  hosts: &mut impl Iterator<Item = &'a olecfsdk::xls::MsoDrawingHostRecord>,
) -> Option<&'a TxoRecord> {
  entries
    .iter()
    .any(|entry| {
      matches!(
        entry.data,
        Art::ClientMarker(OfficeArtClientMarker::Textbox)
      )
    })
    .then(|| {
      hosts.find_map(|host| match &host.data {
        MsoDrawingHostData::Txo(text) => Some(text),
        _ => None,
      })
    })
    .flatten()
}

pub(super) fn text_runs(txo: &TxoRecord, styles: &StylesCatalog) -> Vec<SharedStringRun> {
  let text = txo
    .text_chunks
    .iter()
    .map(|s| super::binary_text(&s.characters))
    .collect::<String>();
  let formats = txo.runs.iter().map(|run| run.format).collect::<Vec<_>>();
  let mut runs = rich_string(&text, &formats, styles);
  for family in runs.iter_mut().filter_map(|run| run.font_family.as_mut()) {
    crate::common::resolve_office_art_font(family);
  }
  runs
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::xlsx) struct Note {
  pub cell: CellAddress,
  pub anchor: [u16; 8],
  pub auto_size: bool,
  pub shadow: bool,
  pub fill: RgbColor,
  pub runs: Vec<SharedStringRun>,
}

pub(super) fn notes(sheet: XlsSheetRef<'_>, styles: &StylesCatalog) -> crate::Result<Vec<Note>> {
  let mut comments = sheet
    .comments()?
    .into_iter()
    .filter(|comment| comment.note().flags.contains(NoteFlags::SHOW))
    .map(|comment| (comment.note().object_id, comment))
    .collect::<HashMap<_, _>>();
  let mut notes = Vec::new();
  for drawing in sheet.drawings() {
    let mut objects = drawing.objects();
    for children in containers(&drawing.value().data) {
      if !has_object(children) {
        continue;
      }
      let Some(object) = objects.next().and_then(|v| v.common()) else {
        continue;
      };
      let Some(comment) = comments.remove(&object.object_id) else {
        continue;
      };
      if !object.flags.contains(ObjCommonFlags::PRINTABLE) {
        continue;
      }
      let Some(anchor) = anchor(children) else {
        continue;
      };
      let fill = properties(children)
        .filter(|(id, _)| *id == 0x0181)
        .filter_map(|(_, value)| styles.binary_shape_color(value))
        .next_back()
        .unwrap_or(RgbColor {
          r: 255,
          g: 255,
          b: 225,
        });
      let formats = comment
        .text_object()
        .runs
        .iter()
        .map(|r| r.format)
        .collect::<Vec<_>>();
      notes.push(Note {
        cell: CellAddress {
          row: u32::from(comment.note().row) + 1,
          col: u32::from(comment.note().column) + 1,
        },
        anchor,
        auto_size: fit_shape_to_text(children),
        shadow: shadow_enabled(children),
        fill,
        runs: rich_string(&comment.content, &formats, styles),
      });
    }
  }
  Ok(notes)
}
