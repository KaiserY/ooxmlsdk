//! Worksheet OfficeArt. Pictures reference workbook media, while groups
//! and their children share the worksheet's drawing order and anchor grid.
mod metro;

use std::collections::HashMap;

use olecfsdk::office_art::{
  OfficeArtAnchor, OfficeArtClientAnchor, OfficeArtRecord, OfficeArtRecordData as Art,
  OfficeArtRect, OfficeArtShapeFlags as Flags,
};
use olecfsdk::xls::{
  FormulaTokenData, ObjCommonFlags, ObjFormulaData, ObjListBoxData, ObjListBoxFlags,
  ObjPictureFlags, ObjScrollBarFlags, ObjSubrecordData, TxoRecord, XlsObjectRef,
  XlsPictureImageLink, XlsPictureRef, XlsWorkbookView,
};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_spreadsheet_drawing::EditAsValues;

use super::{StylesCatalog, shape};
use crate::common::{drawingml_preset_geometry, office_art_image::office_art_media};
use crate::model::ImageCrop;
use crate::pptx::drawingml::color::{
  Color, ColorTransformation, ColorTransformationKind, RgbHexColor,
};
use crate::xlsx::drawing::{
  BinaryLineStyle, BinaryPicturePreview, ChartResourceCatalog, DrawingAnchorKind,
  DrawingAnchorModel, DrawingGeometryModel, DrawingObjectKind, DrawingObjectModel,
  DrawingResourceCatalog, ImageResource, ListBoxModel,
};
use crate::xlsx::worksheet::{CalcSheet, HeaderFooterPicture};

fn image_resource(picture: XlsPictureRef<'_>) -> Option<ImageResource> {
  let XlsPictureImageLink::Resolved(blip) = picture.image() else {
    return None;
  };
  let image = picture
    .windows_preview(olecfsdk::limits::Limits::default().max_allocation)
    .unwrap_or_else(|| blip.into());
  let (content_type, data) = office_art_media(image)?;
  Some(ImageResource {
    data,
    content_type: Some(content_type.to_owned()),
  })
}

pub(super) fn attach(
  workbook: &XlsWorkbookView<'_>,
  sheets: &mut [CalcSheet],
  styles: &StylesCatalog,
) -> crate::Result<()> {
  let pictures = workbook
    .pictures()?
    .into_iter()
    .map(|picture| ((picture.sheet().id(), picture.shape().shape_id), picture))
    .collect::<HashMap<_, _>>();
  let mut header_images = HashMap::new();
  let mut sections = HashMap::new();
  workbook.visit_header_footer_pictures(|picture| {
    let (Some(name), Some(size_px)) = (picture.shape_name(), picture.header_footer_size_px())
    else {
      return;
    };
    let Some(image) = header_images
      .entry(picture.blip_identifier())
      .or_insert_with(|| image_resource(picture))
    else {
      return;
    };
    sections
      .entry(picture.sheet().id())
      .or_insert_with(Vec::new)
      .push(HeaderFooterPicture {
        name: String::from_utf16_lossy(name),
        size_px,
        image: image.clone(),
        crop: image_crop(picture),
      });
  })?;
  let mut images = HashMap::new();
  for sheet in sheets {
    let source = workbook.sheets()[sheet.workbook_index];
    if let Some(pictures) = sections.remove(&source.id()) {
      sheet.resources.header_footer_pictures = pictures;
    }
    let mut charts = super::chart::embedded(workbook, source);
    let mut drawing = DrawingResourceCatalog {
      binary_anchors: true,
      ..Default::default()
    };
    for shape in source.biff5_shapes() {
      let Some(object) = biff5_object(shape, styles, &mut drawing, &mut charts) else {
        continue;
      };
      let anchor = OfficeArtClientAnchor::Words18 {
        flags: 0,
        coordinates: shape.anchor,
      };
      if let Some(model) = anchor_model(sheet, anchor, object, None, &[]) {
        drawing.anchors.push(model);
      }
    }
    for layer in source.drawings() {
      let mut objects = layer.objects();
      let mut hosts = layer.host_records();
      // Match ClientData to Obj before filtering. Assemble from leaves to
      // roots, reversing siblings once to preserve OfficeArt paint order.
      let nodes = shape::nodes(&layer.value().data)
        .map(|(parent, entries)| {
          let host = if shape::has_object(entries) {
            objects.next()
          } else {
            None
          };
          let chart = host
            .and_then(|obj| obj.common())
            .filter(|obj| obj.object_type == 5)
            .and_then(|_| charts.next().flatten());
          let text = shape::take_textbox(entries, &mut hosts);
          (parent, entries, host, chart, text)
        })
        .collect::<Vec<_>>();
      let start = drawing.anchors.len();
      let mut groups = HashMap::<u32, Vec<DrawingObjectModel>>::new();
      for (parent, entries, host, chart, text) in nodes.into_iter().rev() {
        let options = host.and_then(|obj| obj.common()).map(|obj| obj.flags);
        let Some((kind, sp)) = shape::shape(entries) else {
          continue;
        };
        if sp.flags.intersects(Flags::DELETED | Flags::PATRIARCH) {
          continue;
        }
        let mut object = if let Some(chart) = chart {
          chart_object(&mut drawing, sp.shape_id, chart)
        } else if parent.is_none()
          && let Some(control) =
            host.and_then(|host| form_control(workbook, sheet, host, text, styles))
        {
          control
        } else if let Some(&picture) = pictures.get(&(source.id(), sp.shape_id)) {
          let id = picture.blip_identifier();
          if let Some(resource) = images.entry(id).or_insert_with(|| image_resource(picture)) {
            drawing
              .image_resources
              .entry(id.to_string())
              .or_insert_with(|| resource.clone());
          } else if !matches!(picture.image(),XlsPictureImageLink::Resolved(image) if image.format==olecfsdk::office_art::OfficeArtImageFormat::Pict)
          {
            continue;
          }
          // With no Windows preview Excel prints a missing-picture frame
          // at the original anchor. It still contributes to page breaks.
          let mut object = picture_object(picture);
          // FtPioGrbit distinguishes controls and icons from full document
          // presentations, which can span pages even when fOleShape is set.
          object.binary_preview = host.and_then(|obj| {
            let flags = obj.picture_flags()?;
            if flags.contains(ObjPictureFlags::CONTROL) {
              Some(control_preview(entries, styles))
            } else if flags.contains(ObjPictureFlags::ICON) {
              Some(BinaryPicturePreview::Icon)
            } else {
              sp.flags
                .contains(Flags::OLE_SHAPE)
                .then_some(BinaryPicturePreview::Document)
            }
          });
          apply_line(&mut object, entries, styles);
          object
        } else if kind == 75
          && host
            .and_then(|obj| obj.common())
            .is_some_and(|o| o.object_type == 8)
          && shape::properties(entries).any(|(id, value)| id == 0x106 && value & 8 != 0)
        {
          // MS-ODRAW pibFlags.msoblipflagLinkToFile. A linked picture
          // may have no stored BLIP. Keep its frame for the normal
          // localized missing-picture renderer without fetching the link.
          DrawingObjectModel {
            kind: DrawingObjectKind::Picture,
            no_line: true,
            ..Default::default()
          }
        } else if sp.flags.contains(Flags::GROUP) {
          let Some(mut children) = groups.remove(&sp.shape_id) else {
            continue;
          };
          let Some(rect) = entries.iter().find_map(|entry| match entry.data {
            Art::GroupShape(rect) => Some(rect),
            _ => None,
          }) else {
            continue;
          };
          let (offset, extent) = coords(rect);
          children.reverse();
          DrawingObjectModel {
            kind: DrawingObjectKind::GroupShape,
            group_child_offset_emu: Some(offset),
            group_child_extent_emu: Some(extent),
            child_objects: children.len(),
            children,
            ..Default::default()
          }
        } else if let Some(shape) = shape_object(
          workbook,
          kind,
          entries,
          styles,
          host.and_then(|h| h.common()).map(|obj| obj.object_type),
          text,
          parent.is_some(),
        ) {
          shape
        } else {
          continue;
        };
        object.id = Some(sp.shape_id);
        if let Some((_, angle)) = shape::properties(entries).find(|&(id, _)| id == 4) {
          object.rotation_deg = (angle as i32) as f32 / 65536.0;
        }
        object.flip_horizontal = sp.flags.contains(Flags::FLIP_HORIZONTAL);
        object.flip_vertical = sp.flags.contains(Flags::FLIP_VERTICAL);
        match (parent, OfficeArtAnchor::from_shape(entries)) {
          (Some(parent), Some(OfficeArtAnchor::Child(rect))) => {
            if options.is_some_and(|flags| !flags.contains(ObjCommonFlags::PRINTABLE)) {
              continue;
            }
            let (offset, extent) = coords(rect);
            object.transform_offset_emu = Some(offset);
            object.transform_extent_emu = Some(extent);
            groups.entry(parent).or_default().push(object);
          }
          (None, Some(OfficeArtAnchor::Client(anchor))) => {
            if let Some(anchor) = anchor_model(sheet, anchor, object, options, entries) {
              drawing.anchors.push(anchor);
            }
          }
          _ => {}
        }
      }
      drawing.anchors[start..].reverse();
    }
    if !drawing.anchors.is_empty() {
      drawing.images = drawing.image_resources.len();
      sheet.resources.drawings.push(drawing);
    }
  }
  Ok(())
}

fn form_control(
  workbook: &XlsWorkbookView<'_>,
  sheet: &CalcSheet,
  host: XlsObjectRef<'_>,
  text: Option<&TxoRecord>,
  styles: &StylesCatalog,
) -> Option<DrawingObjectModel> {
  // MS-XLS FtCmo.ot distinguishes the controls sharing FtCblsData
  // (checkbox/radio) and FtSbs (spin button/scroll bar).
  let object_type = host.common()?.object_type;
  let kind = if object_type == 0x07 {
    DrawingObjectKind::Button
  } else {
    host
      .value()
      .subrecords
      .iter()
      .find_map(|record| match (object_type, &record.data) {
        (0x0b, ObjSubrecordData::CheckBoxData(data)) => Some(DrawingObjectKind::CheckBox {
          state: data.checked,
        }),
        (0x0c, ObjSubrecordData::CheckBoxData(data)) => Some(DrawingObjectKind::OptionButton {
          checked: data.checked == 1,
          flat: data.flags & 1 != 0,
        }),
        (0x10, ObjSubrecordData::ScrollBar(scroll))
          if scroll.flags.contains(ObjScrollBarFlags::DRAW) =>
        {
          Some(DrawingObjectKind::SpinButton {
            flat: scroll.flags.contains(ObjScrollBarFlags::NO_3D),
          })
        }
        (0x12, ObjSubrecordData::ListBox(list)) => Some(DrawingObjectKind::ListBox(Box::new(
          list_box(workbook, sheet, host, list),
        ))),
        (0x13, ObjSubrecordData::GroupBox(data)) => Some(DrawingObjectKind::GroupBox {
          flat: data.flags & 1 != 0,
        }),
        _ => None,
      })?
  };
  let mut object = match (&kind, text) {
    (
      DrawingObjectKind::Button
      | DrawingObjectKind::GroupBox { .. }
      | DrawingObjectKind::OptionButton { .. }
      | DrawingObjectKind::CheckBox { .. },
      Some(txo),
    ) => caption(txo, styles),
    _ => DrawingObjectModel::default(),
  };
  object.kind = kind;
  object.no_line = true;
  Some(object)
}

fn list_box(
  workbook: &XlsWorkbookView<'_>,
  sheet: &CalcSheet,
  host: XlsObjectRef<'_>,
  list: &ObjListBoxData,
) -> ListBoxModel {
  // MS-XLS FtLbsData contains either an input range or cached list strings.
  // Defer resolving the cells until after workbook recalculation.
  let source = (|| {
    let ObjFormulaData::Parsed { tokens, .. } = &list.formula.data else {
      return None;
    };
    let [token] = tokens.tokens.as_slice() else {
      return None;
    };
    if !tokens.unparsed_tail.is_empty() {
      return None;
    }
    let sheet_index = match token.data {
      FormulaTokenData::Area { .. } | FormulaTokenData::Reference { .. } => sheet.workbook_index,
      _ => usize::from(super::local_sheet_index(workbook, &token.data)?),
    };
    Some((sheet_index, super::absolute_range(&token.data)?))
  })();
  let scroll = host
    .value()
    .subrecords
    .iter()
    .find_map(|record| match &record.data {
      ObjSubrecordData::ScrollBar(data) => Some(data),
      _ => None,
    });
  let selected = if list.selections.is_empty() {
    list
      .selected_index
      .checked_sub(1)
      .map(usize::from)
      .into_iter()
      .collect()
  } else {
    list
      .selections
      .iter()
      .enumerate()
      .filter_map(|(i, &value)| (value != 0).then_some(i))
      .collect()
  };
  ListBoxModel {
    source,
    lines: list
      .lines
      .iter()
      .map(|line| line.text.characters.decoded_text().unwrap_or_default())
      .collect(),
    selected,
    first: scroll.map_or(0, |s| {
      usize::from(s.value.max(s.minimum).abs_diff(s.minimum))
    }),
    visible: scroll.map_or(0, |s| s.page_increment.max(0) as usize),
    scroll_limit: scroll
      .filter(|s| s.flags.contains(ObjScrollBarFlags::DRAW))
      .map(|s| s.maximum.max(s.minimum).abs_diff(s.minimum)),
    flat: list.flags.contains(ObjListBoxFlags::NO_3D),
  }
}

fn coords(rect: OfficeArtRect) -> ((i64, i64), (i64, i64)) {
  let x = i64::from(rect.left);
  let y = i64::from(rect.top);
  (
    (x, y),
    (i64::from(rect.right) - x, i64::from(rect.bottom) - y),
  )
}

fn image_crop(picture: XlsPictureRef<'_>) -> ImageCrop {
  let crop = picture.crop();
  let fraction = |fixed: i32| fixed as f32 / 65536.;
  ImageCrop {
    top: fraction(crop.top()),
    right: fraction(crop.right()),
    bottom: fraction(crop.bottom()),
    left: fraction(crop.left()),
  }
}

fn control_preview(entries: &[OfficeArtRecord], styles: &StylesCatalog) -> BinaryPicturePreview {
  // MS-ODRAW 2.3.13. The offset shadow belongs to the host, outside
  // the saved picture. Its default translation is two points per axis.
  let mut kind = 0;
  let mut color = 0x0080_8080;
  let mut opacity = 1.0;
  let mut offset_emu = [25_400; 2];
  for (id, value) in shape::properties(entries) {
    match id {
      0x0200 => kind = value,
      0x0201 => color = value,
      0x0204 => opacity = (value as f32 / 65536.0).min(1.0),
      0x0205 => offset_emu[0] = value as i32,
      0x0206 => offset_emu[1] = value as i32,
      _ => {}
    }
  }
  if shape::shadow_enabled(entries)
    && kind == 0
    && let Some(color) = styles.binary_shape_color(color)
  {
    BinaryPicturePreview::ControlWithShadow {
      color,
      opacity,
      offset_emu,
    }
  } else {
    BinaryPicturePreview::Control
  }
}

fn picture_object(picture: XlsPictureRef<'_>) -> DrawingObjectModel {
  DrawingObjectModel {
    kind: DrawingObjectKind::Picture,
    relationship_id: Some(picture.blip_identifier().to_string()),
    no_line: true,
    image_rotate_with_shape: true,
    image_crop: image_crop(picture),
    ..Default::default()
  }
}

fn shape_color(color: crate::model::RgbColor) -> Color {
  Color::RgbHex(RgbHexColor {
    value: format!("{:02X}{:02X}{:02X}", color.r, color.g, color.b),
    transformations: Vec::new(),
  })
}

fn caption(txo: &TxoRecord, styles: &StylesCatalog) -> DrawingObjectModel {
  use a::{TextAlignmentTypeValues as Align, TextAnchoringTypeValues as Anchor};
  use olecfsdk::xls::TxoOptions;

  let runs = shape::text_runs(txo, styles);
  let text: String = runs.iter().map(|run| run.text.as_str()).collect();
  let horizontal = match (txo.options & TxoOptions::HORIZONTAL_ALIGNMENT).bits() >> 1 {
    2 => Align::Center,
    3 => Align::Right,
    4 => Align::Justified,
    7 => Align::Distributed,
    _ => Align::Left,
  };
  let vertical = match (txo.options & TxoOptions::VERTICAL_ALIGNMENT).bits() >> 4 {
    2 => Anchor::Center,
    3 => Anchor::Bottom,
    _ => Anchor::Top,
  };
  // Excel's BIFF text frame defaults depend on TxO alignment. A leading
  // caption has no trailing inset. Centered captions use both margins.
  DrawingObjectModel {
    text_len: text.len(),
    text,
    binary_text_runs: runs.into_boxed_slice(),
    text_alignment: Some(horizontal),
    text_anchor: Some(vertical),
    text_word_wrap: true,
    text_left_inset_emu: Some(if horizontal == Align::Right { 0 } else { 45720 }),
    text_right_inset_emu: Some(if horizontal == Align::Left { 0 } else { 45720 }),
    text_top_inset_emu: Some(if vertical == Anchor::Bottom { 0 } else { 36576 }),
    text_bottom_inset_emu: Some(if vertical == Anchor::Top { 0 } else { 36576 }),
    ..Default::default()
  }
}

fn shape_object(
  workbook: &XlsWorkbookView<'_>,
  kind: u16,
  entries: &[OfficeArtRecord],
  styles: &StylesCatalog,
  object_type: Option<u16>,
  text: Option<&TxoRecord>,
  grouped: bool,
) -> Option<DrawingObjectModel> {
  if drawingml_preset_geometry::office_art_straight_line(kind) {
    return line_object(kind, entries, styles);
  }
  // MS-XLS 2.5.143 FtCmo. A control or note may share the same Sp
  // preset. Ovals and polygons have their own hosts, and a polygon's
  // OfficeArt path can include cubic segments.
  if !matches!(object_type, Some(2 | 3 | 6 | 9 | 30)) {
    return None;
  }
  // Excel can store a complete polygon under a deprecated shape type.
  // Prefer the live OfficeArt vertices and segments when present.
  let geometry =
    if let Some(path) = olecfsdk::office_art::OfficeArtPathRef::from_shape(entries).ok()? {
      DrawingGeometryModel::OfficeArt(crate::common::office_art_geometry::shape_paths(
        kind, path, 1., 1.,
      )?)
    } else {
      let geometry = drawingml_preset_geometry::office_art_preset(kind, 1., 1., |index| {
        shape::properties(entries)
          .find(|&(id, _)| id == 0x146 + u16::from(index))
          .map(|(_, value)| value as i32)
      })?;
      if matches!(kind, 87 | 88) {
        // Printer columns can stretch the shape after import. Resolve
        // both brace handles in OfficeArt's square before that mapping.
        DrawingGeometryModel::OfficeArt(drawingml_preset_geometry::paths(
          Some(&geometry),
          0.,
          0.,
          1.,
          1.,
        )?)
      } else {
        DrawingGeometryModel::Preset {
          geometry: Box::new(geometry),
          outline: None,
        }
      }
    };
  let mut object = DrawingObjectModel {
    kind: DrawingObjectKind::Shape,
    text_box: kind == 202,
    geometry: Some(geometry),
    ..text.map(|txo| caption(txo, styles)).unwrap_or_default()
  };
  // MS-ODRAW Text Boolean Properties. Only fUsefAutoTextMargin with
  // fAutoTextMargin selects Excel's alignment-dependent TxO margins.
  // Explicit insets below override the OfficeArt rectangle defaults.
  if text.is_some() && (grouped || !shape::auto_text_margin(entries)) {
    object.text_left_inset_emu = Some(91440);
    object.text_right_inset_emu = Some(91440);
    object.text_top_inset_emu = Some(45720);
    object.text_bottom_inset_emu = Some(45720);
  }
  let mut fill_opacity = None;
  let mut filled = None;
  let mut fill_type = 0;
  let mut fill_blip = 0;
  let mut front = None;
  let mut back = 0x00ff_ffff;
  let mut back_opacity = 65_536;
  for (id, value) in shape::properties(entries) {
    let inset = Some(i64::from(value as i32));
    match id {
      0x81 => object.text_left_inset_emu = inset,
      0x82 => object.text_top_inset_emu = inset,
      0x83 => object.text_right_inset_emu = inset,
      0x84 => object.text_bottom_inset_emu = inset,
      0x85 => object.text_word_wrap = value != 2,
      0x180 => fill_type = value,
      0x181 => front = Some(value),
      0x182 => fill_opacity = Some(value),
      0x183 => back = value,
      0x184 => back_opacity = value,
      0x186 => fill_blip = value,
      0x1bf if value & 0x0010_0000 != 0 => filled = Some(value & 0x10 != 0),
      _ => {}
    }
  }
  object.no_fill = filled == Some(false);
  // MS-ODRAW fillColor defaults to white for an explicitly filled shape.
  let default_fill = filled == Some(true) || matches!(kind, 111 | 116) || fill_type == 1;
  let front = front
    .or(default_fill.then_some(0x00ff_ffff))
    .and_then(|value| styles.binary_shape_color(value));
  object.fill_color = front.map(shape_color);
  if fill_type == 1
    && !object.no_fill
    && let Some(foreground) = front
    && let Some(background) = styles.binary_shape_color(back)
  {
    use crate::model::common_rgb;
    object.fill_pattern = pattern_fill(
      workbook,
      fill_blip,
      common_rgb(foreground, fill_opacity.unwrap_or(65_536) as f32 / 65_536.),
      common_rgb(background, back_opacity as f32 / 65_536.),
    );
  }
  if let (Some(opacity), Some(Color::RgbHex(fill))) = (fill_opacity, &mut object.fill_color) {
    // MS-ODRAW fillOpacity is 16.16. Excel rounds to a byte before
    // painting. Preserve that byte through the shared alpha conversion.
    let alpha = (opacity.min(65_536) * 255 + 32_768) >> 16;
    fill.transformations.push(ColorTransformation {
      kind: ColorTransformationKind::Alpha,
      value: Some((alpha * 100_000).div_ceil(255) as i32),
    });
  }
  apply_line(&mut object, entries, styles);
  Some(object)
}

// MS-ODRAW 2.3.7.7. A pattern fill refers to a workbook BLIP even when
// the host is a rectangle. Excel recognizes the standard GDI+ masks.
fn pattern_fill(
  workbook: &XlsWorkbookView<'_>,
  blip: u32,
  foreground: crate::common::Color,
  background: crate::common::Color,
) -> Option<crate::common::PatternFill> {
  use crate::common::drawingml_pattern;
  let XlsPictureImageLink::Resolved(image) = workbook.drawing_blip(blip).ok()? else {
    return None;
  };
  let (_, data) = office_art_media(image.into())?;
  let rows = drawingml_pattern::office_pattern_rows(&data)?;
  Some(drawingml_pattern::office_art_pattern(
    rows, foreground, background,
  ))
}

fn chart_object(
  drawing: &mut DrawingResourceCatalog,
  id: u32,
  chart: super::chart::Chart,
) -> DrawingObjectModel {
  let relationship_id = Some(id.to_string());
  drawing.charts.push(ChartResourceCatalog {
    relationship_id: relationship_id.clone(),
    binary_chart: Some(Box::new(chart)),
    ..Default::default()
  });
  DrawingObjectModel {
    id: Some(id),
    kind: DrawingObjectKind::GraphicFrame,
    relationship_id,
    ..Default::default()
  }
}

fn biff5_object(
  shape: olecfsdk::xls::Biff5Shape,
  styles: &StylesCatalog,
  drawing: &mut DrawingResourceCatalog,
  charts: &mut impl Iterator<Item = Option<super::chart::Chart>>,
) -> Option<DrawingObjectModel> {
  use crate::common::{StrokeCap, StrokeDashPreset, StrokeJoin};
  use a::ShapeTypeValues as Preset;
  use olecfsdk::xls::Biff5Geometry;

  // Nonprinting hosts still own a chart substream.
  let mut chart = None;
  let (preset, fill, corner, arrows) = match shape.geometry {
    Biff5Geometry::Line {
      start_corner,
      arrows,
    } => (Preset::Line, None, start_corner, arrows),
    Biff5Geometry::Rectangle(fill) => (Preset::Rectangle, Some(fill), 0, 0),
    Biff5Geometry::Ellipse(fill) => (Preset::Ellipse, Some(fill), 0, 0),
    Biff5Geometry::Chart(fill) => {
      chart = Some(charts.next()??);
      (Preset::Rectangle, Some(fill), 0, 0)
    }
  };
  if !shape.printable {
    return None;
  }
  let indexed = |index: u8| styles.binary_shape_color(0x0100_0000 | u32::from(index));
  let fill_color = fill
    .filter(|f| f.automatic || f.pattern != 0)
    .and_then(|f| {
      indexed(if f.automatic || f.foreground == 65 {
        1
      } else {
        f.foreground
      })
    });
  let line_color = indexed(if shape.line_automatic {
    0
  } else {
    shape.line_color
  });
  // Excel's BIFF5 hairline, thin, medium and thick print at 3, 15,
  // 27 and 39 twips respectively.
  let weight = 3 + 12 * i32::from(shape.line_weight.min(3));
  if let Some(mut chart) = chart {
    chart.object_frame = Some(super::chart::ObjectFrame {
      fill: fill_color,
      stroke: line_color
        .filter(|_| shape.line_style != 255)
        .map(|color| (color, weight as f32 / 20.)),
    });
    return Some(chart_object(drawing, u32::from(shape.id), chart));
  }
  let mut object = DrawingObjectModel {
    id: Some(u32::from(shape.id)),
    kind: if fill.is_some() {
      DrawingObjectKind::Shape
    } else {
      DrawingObjectKind::ConnectionShape
    },
    geometry: Some(DrawingGeometryModel::Preset {
      geometry: Box::new(a::PresetGeometry {
        preset,
        ..Default::default()
      }),
      outline: None,
    }),
    flip_horizontal: matches!(corner, 1 | 2),
    flip_vertical: matches!(corner, 2 | 3),
    no_fill: fill_color.is_none(),
    fill_color: fill_color.map(shape_color),
    no_line: shape.line_style == 255,
    line_color: Some(shape_color(line_color.unwrap_or_default())),
    line_width_emu: Some(weight * 635),
    binary_line: Some(BinaryLineStyle {
      dash: match shape.line_style {
        1..=4 => StrokeDashPreset::from_office_art(u32::from(shape.line_style)),
        _ => None,
      },
      cap: StrokeCap::Flat,
      join: if preset == Preset::Rectangle {
        StrokeJoin::Miter { limit: Some(8.) }
      } else {
        StrokeJoin::Round
      },
    }),
    ..Default::default()
  };
  let ends = match arrows & 15 {
    1 => [0, 5],
    2 => [0, 1],
    3 => [5, 5],
    4 => [1, 1],
    _ => [0; 2],
  };
  apply_line_ends(
    &mut object,
    ends,
    [u32::from(arrows >> 4 & 15); 2],
    [u32::from(arrows >> 8 & 15); 2],
  );
  Some(object)
}

fn line_object(
  kind: u16,
  entries: &[OfficeArtRecord],
  styles: &StylesCatalog,
) -> Option<DrawingObjectModel> {
  let mut object = DrawingObjectModel {
    kind: DrawingObjectKind::ConnectionShape,
    no_fill: true,
    geometry: Some(DrawingGeometryModel::Preset {
      geometry: Box::new(drawingml_preset_geometry::office_art_preset(
        kind,
        1.,
        1.,
        |_| None,
      )?),
      outline: None,
    }),
    ..Default::default()
  };
  apply_line(&mut object, entries, styles);
  (!object.no_line).then_some(object)
}

fn apply_line(
  object: &mut DrawingObjectModel,
  entries: &[OfficeArtRecord],
  styles: &StylesCatalog,
) {
  let mut color = Default::default();
  // MS-ODRAW 2.3.8.26–27. A freeform defaults to round joins
  // and flat ends. The miter limit is a separate 16.16 ratio.
  let mut join = 2;
  let mut limit = 8.0;
  let mut dash = None;
  let mut cap = crate::common::StrokeCap::Flat;
  let mut ends = [0; 2];
  let mut widths = [1; 2];
  let mut lengths = [1; 2];
  for (id, value) in shape::properties(entries) {
    match id {
      0x01c0 => color = styles.binary_shape_color(value).unwrap_or_default(),
      0x01cb => object.line_width_emu = i32::try_from(value).ok(),
      0x01cc => limit = (value as i32) as f32 / 65536.,
      0x01ce => dash = crate::common::StrokeDashPreset::from_office_art(value),
      0x01d0..=0x01d1 => ends[usize::from(id - 0x01d0)] = value,
      0x01d2 | 0x01d4 => widths[usize::from((id - 0x01d2) / 2)] = value,
      0x01d3 | 0x01d5 => lengths[usize::from((id - 0x01d3) / 2)] = value,
      0x01d6 => join = value,
      0x01d7 => {
        cap = match value {
          0 => crate::common::StrokeCap::Round,
          1 => crate::common::StrokeCap::Square,
          _ => crate::common::StrokeCap::Flat,
        }
      }
      // MS-ODRAW Line Style Boolean Properties. Pictures default to
      // no line, connectors to a visible line unless fUsefLine is set.
      0x01ff if value & 0x0008_0000 != 0 => object.no_line = value & 8 == 0,
      _ => {}
    }
  }
  if object.no_line {
    return;
  }
  // Excel prints the corners of a rectangle as miters even for an
  // explicit round or bevel join. Freeform paths retain their joins.
  if matches!(&object.geometry, Some(DrawingGeometryModel::Preset { geometry, .. })
    if geometry.preset == a::ShapeTypeValues::Rectangle)
  {
    join = 1;
  }
  object.binary_line = Some(BinaryLineStyle {
    dash,
    cap,
    join: match join {
      0 => crate::common::StrokeJoin::Bevel,
      1 => crate::common::StrokeJoin::Miter {
        limit: Some(limit.max(1.0)),
      },
      _ => crate::common::StrokeJoin::Round,
    },
  });
  object.line_color = Some(shape_color(color));
  apply_line_ends(object, ends, widths, lengths);
}

fn apply_line_ends(
  object: &mut DrawingObjectModel,
  ends: [u32; 2],
  widths: [u32; 2],
  lengths: [u32; 2],
) {
  if ends != [0; 2]
    && let Some(DrawingGeometryModel::Preset { outline, .. }) = &mut object.geometry
  {
    *outline = drawingml_preset_geometry::office_art_line_ends(ends, widths, lengths);
  }
}

fn anchor_model(
  sheet: &CalcSheet,
  anchor: OfficeArtClientAnchor,
  object: DrawingObjectModel,
  options: Option<ObjCommonFlags>,
  entries: &[OfficeArtRecord],
) -> Option<DrawingAnchorModel> {
  let OfficeArtClientAnchor::Words18 {
    flags,
    coordinates: [col1, dx1, row1, dy1, col2, dx2, row2, dy2],
  } = anchor
  else {
    return None;
  };
  let from = sheet.binary_drawing_marker(col1, dx1, row1, dy1);
  let to = sheet.binary_drawing_marker(col2, dx2, row2, dy2);
  if object.kind == DrawingObjectKind::GraphicFrame {
    // Excel excludes collapsed charts from the print area even when
    // PrintObject is set. Compare the realized worksheet markers before
    // adding the inclusive end unit. A single screen pixel still prints.
    let (x1, y1) = sheet.marker_position_pt(&from);
    let (x2, y2) = sheet.marker_position_pt(&to);
    if x1 == x2 || y1 == y2 {
      return None;
    }
  }
  let mut model = DrawingAnchorModel {
    kind: DrawingAnchorKind::TwoCell,
    object,
    from: Some(from),
    to: Some(to),
    position: None,
    extent: None,
    edit_as: Some(match flags & 3 {
      3 => EditAsValues::Absolute,
      2 => EditAsValues::OneCell,
      _ => EditAsValues::TwoCell,
    }),
    lock_with_sheet: options.is_none_or(|f| f.contains(ObjCommonFlags::LOCKED)),
    print_with_sheet: options.is_none_or(|f| f.contains(ObjCommonFlags::PRINTABLE)),
  };
  metro::restore(
    sheet,
    entries,
    &mut model,
    [[col1, dx1, row1, dy1], [col2, dx2, row2, dy2]],
  );
  Some(model)
}
