//! Excel saves the original shape and text frame and a second, downlevel
//! anchor inside the OfficeArt MetroBlob. The BIFF markers remain editable.
use olecfsdk::office_art::{OfficeArtPropertyValue, OfficeArtRecord, shape_properties};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_spreadsheet_drawing as xdr;
use roxmltree::{Document, Node};

use super::{
  CalcSheet, DrawingAnchorKind, DrawingAnchorModel, DrawingGeometryModel, DrawingObjectKind, a,
  shape,
};
use crate::common::office_art::embedded_xml;
use crate::xlsx::drawing::DrawingMarkerModel;

fn marker(node: Node<'_, '_>) -> Option<DrawingMarkerModel> {
  Some(DrawingMarkerModel {
    row: node.attribute("row")?.parse::<u16>().ok()?.into(),
    column: node.attribute("col")?.parse::<u8>().ok()?.into(),
    row_offset_emu: node.attribute("rowOffset")?.parse().ok()?,
    column_offset_emu: node.attribute("colOffset")?.parse().ok()?,
  })
}

// ClientAnchor records the downlevel position at integral screen pixels.
// Carry the residual from the original frame onto the current worksheet
// grid. Row/column resizing and edits to either endpoint stay effective.
fn restore_offset(
  target: &mut DrawingMarkerModel,
  current: &DrawingMarkerModel,
  saved: &DrawingMarkerModel,
) -> Option<()> {
  let offset = |value: i64, now: i64, before: i64| now.checked_add(value.checked_sub(before)?);
  target.column = current.column;
  target.row = current.row;
  target.column_offset_emu = offset(
    target.column_offset_emu,
    current.column_offset_emu,
    saved.column_offset_emu,
  )?;
  target.row_offset_emu = offset(
    target.row_offset_emu,
    current.row_offset_emu,
    saved.row_offset_emu,
  )?;
  Some(())
}

fn saved_anchor(
  drawing: &str,
  node: Node<'_, '_>,
  storage: Node<'_, '_>,
) -> Option<DrawingAnchorModel> {
  let xml = &drawing[node.range()];
  let anchor = match node.tag_name().name() {
    "twoCellAnchor" => xdr::WorksheetDrawingChoice::TwoCellAnchor(Box::new(xml.parse().ok()?)),
    "oneCellAnchor" => xdr::WorksheetDrawingChoice::OneCellAnchor(Box::new(xml.parse().ok()?)),
    _ => return None,
  };

  let restored = DrawingAnchorModel::from_choice(&anchor);
  (restored.object.id? == storage.attribute("shapeId")?.parse::<u32>().ok()?).then_some(restored)
}

// Excel saves unwrapped one-cell frames with fFitShapeToText. For a
// wrapped frame it uses the adjacent legacy bit (reserved in MS-ODRAW).
// This is only a compatibility check for the saved spAutoFit fragment.
// With the legacy bit and automatic margins Excel uses the live frame.
fn saved_autofit_wrap(entries: &[OfficeArtRecord]) -> Option<&'static str> {
  let legacy = olecfsdk::office_art::shape_boolean_or(entries, 0x00bd, false);
  if legacy && shape::auto_text_margin(entries) {
    return None;
  }
  if shape::fit_shape_to_text(entries) {
    Some("none")
  } else {
    legacy.then_some("square")
  }
}

fn matches_text(saved: &DrawingAnchorModel, live: &str) -> bool {
  if saved.object.text == live {
    return true;
  }
  if saved.object.text_paragraphs.is_empty() {
    return false;
  }
  // TxO retains empty paragraphs, including a final paragraph mark.
  // The normal searchable shape text omits them. Compare all runs before
  // accepting the richer paragraph formatting and insets.
  let mut remaining = live;
  for (index, paragraph) in saved.object.text_paragraphs.iter().enumerate() {
    if index != 0 {
      let Some(tail) = remaining.strip_prefix('\n') else {
        return false;
      };
      remaining = tail;
    }
    for run in &paragraph.runs {
      let Some(tail) = remaining.strip_prefix(&run.text) else {
        return false;
      };
      remaining = tail;
    }
  }
  remaining.is_empty()
}

pub(super) fn restore(
  sheet: &CalcSheet,
  entries: &[OfficeArtRecord],
  model: &mut DrawingAnchorModel,
  coordinates: [[u16; 4]; 2],
) -> Option<()> {
  let (kind, _) = shape::shape(entries)?;
  let picture = kind == 75
    && model.object.kind == DrawingObjectKind::Picture
    && model.object.binary_preview.is_none();
  let freeform = matches!(
    model.object.geometry,
    Some(DrawingGeometryModel::OfficeArt(_))
  );
  let contour = (freeform || kind == 3) && model.object.kind == DrawingObjectKind::Shape;
  if !picture && !contour && model.object.binary_text_runs.is_empty() {
    return None;
  }
  let autofit = (model.edit_as == Some(xdr::EditAsValues::OneCell))
    .then(|| saved_autofit_wrap(entries))
    .flatten();
  if !picture && !contour && !matches!(kind, 2 | 202) && autofit.is_none() {
    return None;
  }
  if picture && !shape::shadow_enabled(entries) {
    return None;
  }
  let package = shape_properties(entries).find_map(|p| match &p.value {
    OfficeArtPropertyValue::MetroBlob { value, .. } => Some(&value.package_bytes),
    _ => None,
  })?;
  let downrev = embedded_xml(package, "drs/downrev.xml")?;
  let downrev = Document::parse(&downrev).ok()?;
  let storage = downrev.root_element();
  let saved = storage.children().find(|n| n.has_tag_name("xlAnchor"))?;
  let drawing = embedded_xml(
    package,
    if picture {
      "drs/picturexml.xml"
    } else {
      "drs/shapexml.xml"
    },
  )?;
  let document = Document::parse(&drawing).ok()?;
  let node = document.root_element().first_element_child()?;
  if picture {
    // The picture's live BLIP and crop belong to BIFF. Only restore the
    // shadow graph when the legacy shadow is still present.
    let restored = saved_anchor(&drawing, node, storage)?;
    if restored.object.kind == model.object.kind
      && node.descendants().any(|n| n.has_tag_name("outerShdw"))
    {
      model.object.shape_effects = restored.object.shape_effects;
    }
    return Some(());
  }
  let from = marker(saved.children().find(|n| n.has_tag_name("from"))?)?;
  let to = marker(saved.children().find(|n| n.has_tag_name("to"))?)?;
  let resized = |(w, h): (i64, i64)| {
    let original = sheet.drawing_screen_span_px(&from, &to)?;
    let current = sheet.drawing_screen_extent_px(model)?;
    let scale = |value: i64, i: usize| {
      let value = f64::from(u32::try_from(value).ok()?);
      let emu = (value * f64::from(current[i]) / f64::from(original[i])).round() as i64;
      (emu > 0).then_some(emu)
    };
    Some((scale(w, 0)?, scale(h, 1)?))
  };
  // A fixed frame may omit noAutofit. A saved paragraph pitch has no
  // equivalent in TxO, even when the legacy insets are explicit.
  let fixed_text_box = kind == 202
    && autofit.is_none()
    && node
      .descendants()
      .find(|n| n.has_tag_name("bodyPr"))
      .is_some_and(|body| {
        body.children().any(|n| n.has_tag_name("noAutofit"))
          || ((shape::auto_text_margin(entries)
            || node.descendants().any(|n| n.has_tag_name("lnSpc")))
            && !body
              .children()
              .any(|n| n.has_tag_name("spAutoFit") || n.has_tag_name("normAutofit")))
      });
  if contour || kind == 2 || fixed_text_box {
    // Excel keeps bevels, theme references and the original fractional
    // endpoints in the native drawing fragment. TxO and ClientAnchor can
    // have been edited independently by an older application.
    let mut restored = saved_anchor(&drawing, node, storage)?;
    use a::ShapeTypeValues as Preset;
    let matches_geometry = match &restored.object.geometry {
      Some(DrawingGeometryModel::Custom { .. }) => freeform,
      Some(DrawingGeometryModel::Preset { geometry, .. }) => matches!(
        (kind, &geometry.preset),
        (2, Preset::RoundRectangle) | (3, Preset::Ellipse) | (202, Preset::Rectangle)
      ),
      _ => false,
    };
    if restored.object.kind != model.object.kind
      || !matches_text(&restored, &model.object.text)
      || !matches_geometry
    {
      return None;
    }
    let start = restored.from.as_mut()?;
    match restored.kind {
      DrawingAnchorKind::TwoCell => {
        // Excel quantizes the live span once, independently of the start.
        // Recover the ratio between authored and saved extents before
        // applying it to that span. Rounding both ends here makes
        // even unedited bevels a full worksheet pixel too high or low.
        let end = restored.to.as_mut()?;
        // Identical markers have no residual. The BIFF frame already
        // includes the independently rounded screen offsets.
        if contour && *start == from && *end == to {
          return Some(());
        }
        let current = model.to.as_ref()?;
        let grid = sheet.drawing_origin_span_px(model.from.as_ref()?, current)?;
        let saved = sheet.bounded_drawing_span_px(&from, &to)?.map(f64::round);
        let authored = sheet.bounded_drawing_span_px(start, end)?;
        let [a, b] = coordinates.map(|m| sheet.binary_marker_offsets_px(m));
        let offset = |i: usize| {
          let live = (grid[i] + b[i] - a[i]).round_ties_even();
          (saved[i] > 0. && authored[i] > 0. && live > 0.).then(|| {
            crate::xlsx::worksheet::drawing_screen_emu(live * authored[i] / saved[i] - grid[i])
          })
        };
        let dx = offset(0)?;
        let dy = offset(1)?;
        restore_offset(start, model.from.as_ref()?, &from)?;
        end.column = current.column;
        end.row = current.row;
        end.column_offset_emu = start.column_offset_emu.checked_add(dx)?;
        end.row_offset_emu = start.row_offset_emu.checked_add(dy)?;
      }
      DrawingAnchorKind::OneCell if saved.attribute("fResize") == Some("1") => {
        restore_offset(start, model.from.as_ref()?, &from)?;
        restored.extent = Some(resized(restored.extent?)?);
      }
      _ => return None,
    }
    if contour {
      // Keep the live BIFF vertices, fill and stroke. Only the frame needs
      // the subpixel remainder lost in the downlevel anchor.
      model.from = restored.from;
      model.to = restored.to;
      model.kind = restored.kind;
      model.edit_as = restored.edit_as;
      model.extent = restored.extent;
      return Some(());
    }
    restored.object.id = model.object.id;
    // The built-in theme in an Excel 12 workbook has no explicit
    // format scheme. OfficeArt still carries its resolved line weight.
    restored.object.line_width_emu = restored
      .object
      .line_width_emu
      .or(model.object.line_width_emu);
    restored.lock_with_sheet = model.lock_with_sheet;
    restored.print_with_sheet = model.print_with_sheet;
    *model = restored;
    return Some(());
  }
  let wrap = autofit?;
  if saved.attribute("fResize")? != "1" {
    return None;
  }
  let anchor = document
    .descendants()
    .find(|n| n.has_tag_name("oneCellAnchor"))?;
  let find = |name: &str| anchor.descendants().find(|n| n.has_tag_name(name));
  let body = find("bodyPr")?;
  // Fall back to TxO when an older editor replaced the shape or its text.
  if find("cNvPr")?.attribute("id")? != storage.attribute("shapeId")?
    || body.attribute("wrap").unwrap_or("square") != wrap
    || !body.children().any(|n| n.has_tag_name("spAutoFit"))
    || find("txBody")?
      .descendants()
      .filter(|n| n.has_tag_name("t"))
      .filter_map(|n| n.text())
      .collect::<String>()
      != model.object.text
  {
    return None;
  }
  let inset = |name, default: i64| {
    body
      .attribute(name)
      .and_then(|v| v.parse().ok())
      .unwrap_or(default)
  };
  let (left, right) = (inset("lIns", 91440), inset("rIns", 91440));
  let (top, bottom) = (inset("tIns", 45720), inset("bIns", 45720));
  let extent = |parent: Node<'_, '_>| {
    let ext = parent.children().find(|n| n.has_tag_name("ext"))?;
    let axis = |name| {
      ext
        .attribute(name)?
        .parse::<u32>()
        .ok()
        .filter(|&v| v > 0)
        .map(i64::from)
    };
    Some((axis("cx")?, axis("cy")?))
  };
  let size = if wrap == "none" {
    // An unwrapped box grows from its leading edge to the text transform's
    // size. The live markers still determine where the margins fit.
    let size = find("xfrm").and_then(extent).or_else(|| extent(anchor))?;
    model.from =
      Some(sheet.autofit_text_origin(model, [left.checked_add(right)?, top.checked_add(bottom)?])?);
    size
  } else {
    // Wrapped text uses the ratio of live and saved spans on today's grid.
    resized(extent(anchor)?)?
  };
  model.extent = Some(size);
  model.kind = DrawingAnchorKind::OneCell;
  model.edit_as = None;
  model.to = None;
  model.object.text_word_wrap = wrap != "none";
  model.object.text_left_inset_emu = Some(left);
  model.object.text_right_inset_emu = Some(right);
  model.object.text_top_inset_emu = Some(top);
  model.object.text_bottom_inset_emu = Some(bottom);
  Some(())
}
