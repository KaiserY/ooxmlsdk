//! MS-ODRAW §2.3.4.41. PowerPoint can retain additional shape properties
//! in a metroBlob. The binary shape owns its anchor, text and actions.
use kurbo::{Affine, Point, Rect, Vec2};
use olecfsdk::office_art::{OfficeArtPropertyValue, OfficeArtRect};
use ooxmlsdk::schemas::{a, p};

use super::{PropertyMap, Shape};
use crate::common::drawingml_geometry::group_child_affine;
use crate::common::office_art::{EmbeddedPackage, embedded_xml};
use crate::pptx::display::GroupPlacement;
use crate::pptx::import::ThemeFragmentRecord;
use olecfsdk::ppt::{PptRecord, PptRecordData};

pub(super) fn theme(record: &PptRecord) -> Option<ThemeFragmentRecord> {
  let PptRecordData::RoundTripTheme12(atom) = &record.data else {
    return None;
  };
  let xml = embedded_xml(&atom.package.physical_bytes, "theme/theme/theme1.xml")?;
  let path = format!("PowerPoint Document#{}", record.offset);
  Some(ThemeFragmentRecord::from_dml(path, &xml.parse().ok()?))
}

/// PowerPoint restores styled effects on the master-unit grid. Keep that
/// frame beside the ordinary group transform so sibling pictures retain
/// their original sub-unit placement.
#[derive(Default)]
pub(super) struct Group {
  placement: GroupPlacement,
  grid: Affine,
  center: Point,
}

fn bounds(anchor: OfficeArtRect) -> Rect {
  Rect::new(
    f64::from(anchor.left),
    f64::from(anchor.top),
    f64::from(anchor.right),
    f64::from(anchor.bottom),
  )
}

impl Group {
  fn frame(&self, anchor: OfficeArtRect, rotation: f64) -> Rect {
    // Round both edges before rotating the center about the parent's
    // snapped center. Each group starts a new integer coordinate space.
    let edges = self.grid.transform_rect_bbox(bounds(anchor)).round();
    let center = self.center + self.placement.orient(edges.center() - self.center);
    let mut size = edges.size();
    if (45.0..135.0).contains(&rotation.rem_euclid(180.0)) {
      std::mem::swap(&mut size.width, &mut size.height);
    }
    let origin = (center - size.to_vec2() * 0.5 + Vec2::new(1e-7, 1e-7)).floor();
    Rect::from_origin_size(origin, size)
  }

  pub(super) fn child(&self, shape: &Shape, anchor: OfficeArtRect, space: OfficeArtRect) -> Self {
    let frame = self.frame(anchor, shape.rotation);
    let space = bounds(space);
    Self {
      placement: self.placement.child(shape),
      grid: group_child_affine(
        frame.origin(),
        frame.size().to_vec2(),
        space.origin(),
        space.size().to_vec2(),
      ),
      center: frame.center(),
    }
  }

  pub(super) fn restore_frame(&self, shape: &mut Shape, anchor: OfficeArtRect) {
    let snapped = self.frame(anchor, shape.rotation);
    let slide = Affine::scale(3175.0 / 2.0).transform_rect_bbox(snapped);
    let local = self.placement.local_frame(shape, slide);
    if local.is_finite() && local.width() > 0.0 && local.height() > 0.0 {
      shape.position.x = local.x0.round() as i64;
      shape.position.y = local.y0.round() as i64;
      shape.size.cx = local.width().round() as i64;
      shape.size.cy = local.height().round() as i64;
    }
  }
}

fn package_bytes<'a>(properties: &'a PropertyMap<'_>) -> Option<&'a [u8]> {
  let OfficeArtPropertyValue::MetroBlob { value, .. } = &properties.get(&0x03a9)?.value else {
    return None;
  };
  Some(&value.package_bytes)
}

pub(super) fn shape(properties: &PropertyMap<'_>) -> Option<p::Shape> {
  embedded_xml(package_bytes(properties)?, "drs/shapexml.xml")?
    .parse()
    .ok()
}

pub(super) fn restore_picture(properties: &PropertyMap<'_>, shape: &mut Shape) -> Option<()> {
  let mut package = EmbeddedPackage::open(package_bytes(properties)?)?;
  if let Some(xml) = package.xml("drs/shapexml.xml") {
    return restore_text_shape(shape, &xml, &package.xml("drs/downrev.xml")?);
  }
  restore_diagram(&mut package, shape)
}

// A fully rasterized fallback stores the editable text in the package.
// Hybrid pictures and masked style copies depend on a separate text box.
fn restore_text_shape(shape: &mut Shape, xml: &str, storage: &str) -> Option<()> {
  use crate::pptx::drawingml::shape::ShapeService;
  use crate::pptx::drawingml::text_body::TextBody;
  use crate::pptx::shape_group_context::apply_shape_properties;

  let doc = roxmltree::Document::parse(storage).ok()?;
  let root = doc.root_element();
  if !root.has_tag_name("downRevStg")
    || root.attribute("textCheckSum") != Some("")
    || root.attribute("fHybridRaster") != Some("0")
    || roxmltree::Document::parse(xml)
      .ok()?
      .descendants()
      .any(|node| {
        node.has_tag_name("blip")
          || node.has_tag_name("hlinkClick")
          || node.has_tag_name("hlinkHover")
      })
  {
    return None;
  }
  let saved: p::Shape = xml.parse().ok()?;
  let body = saved.text_body.as_deref()?;
  if !body.paragraph.iter().flat_map(|p| &p.paragraph_choice).any(|run| {
    matches!(run, a::ParagraphChoice::Run(run) if run.text.chars().any(|c| c != '_' && !c.is_whitespace()))
  }) {
    return None;
  }
  restore_effect_frame(shape, root)?;
  shape.service_name = ShapeService::Custom;
  shape.sub_type = saved
    .non_visual_shape_properties
    .application_non_visual_drawing_properties
    .placeholder_shape
    .as_ref()
    .and_then(|ph| ph.r#type);
  apply_shape_properties(shape, &saved.shape_properties);
  if let Some(style) = &saved.shape_style {
    shape.set_shape_style_refs(style);
  }
  shape.set_text_body(TextBody::from_pml(body));
  shape.apply_text_styles();
  Some(())
}

fn restore_diagram(package: &mut EmbeddedPackage<'_>, shape: &mut Shape) -> Option<()> {
  use crate::pptx::drawingml::graphical_object_frame_context::DML_DIAGRAM_URI;
  use crate::pptx::drawingml::shape::{GraphicDataKind, GraphicDataRecord};
  use crate::pptx::slide::{
    DiagramColorResource, DiagramDataResource, DiagramDrawingResource, DiagramLayoutResource,
    DiagramStyleResource,
  };
  use ooxmlsdk::schemas::opc_relationships::{Relationships, TargetMode};

  let frame = package.xml("drs/e2oDoc.xml")?;
  let document = roxmltree::Document::parse(&frame).ok()?;
  let root = document.root_element();
  if !root.has_tag_name("E2oFrame") {
    return None;
  }
  let graphic = root.children().find(|node| node.has_tag_name("graphic"))?;
  let graphic: a::Graphic = frame.get(graphic.range())?.parse().ok()?;
  if graphic.graphic_data.uri != DML_DIAGRAM_URI {
    return None;
  }
  let ids = graphic
    .graphic_data
    .graphic_data_choice
    .into_iter()
    .find_map(|item| {
      if let a::GraphicDataChoice::RelationshipIds(ids) = item {
        Some(ids)
      } else {
        None
      }
    })?;
  let relationships: Relationships = package.xml("drs/_rels/e2oDoc.xml.rels")?.parse().ok()?;
  let path = |id: &str, kind: &str| {
    let rel = relationships.relationship.iter().find(|rel| {
      rel.id == id
        && rel.target_mode != Some(TargetMode::External)
        && rel.r#type.rsplit('/').next() == Some(kind)
    })?;
    Some(ooxmlsdk::common::resolve_relationship_target_path(
      "drs/",
      &rel.target,
    ))
  };
  let data = path(&ids.data_part, "diagramData")?;
  let layout = path(&ids.layout_part, "diagramLayout")?;
  let style = path(&ids.style_part, "diagramQuickStyle")?;
  let colors = path(&ids.color_part, "diagramColors")?;
  // A picture diagram needs a separate image relationship scope.
  // Keep its complete preview until those resources can be bound.
  let mut part = |name: &str| {
    let xml = package.xml(name)?;
    if xml.contains("blip")
      && roxmltree::Document::parse(&xml)
        .ok()?
        .descendants()
        .any(|n| n.has_tag_name("blip"))
    {
      return None;
    }
    Some(xml)
  };
  let model = part(&data)?.parse().ok()?;
  let drawing =
    DiagramDataResource::drawing_ids(&model).find_map(|id| path(id, "diagramDrawing"))?;
  let drawing = DiagramDrawingResource {
    drawing: part(&drawing)?.parse().ok()?,
    path: Some(drawing),
    image_resources: Default::default(),
  };
  if drawing.drawing.shape_tree.shape_tree_choice.is_empty() {
    return None;
  }
  let record = GraphicDataRecord {
    uri: DML_DIAGRAM_URI.to_owned(),
    kind: GraphicDataKind::Diagram,
    diagram_relationship_ids: Some(ids),
    diagram_data_resource: Some(DiagramDataResource {
      model: DiagramDataResource::presentation_model(model),
      path: Some(data),
      drawing: Some(std::rc::Rc::new(drawing)),
      image_resources: Default::default(),
    }),
    diagram_layout_resource: Some(DiagramLayoutResource {
      layout: package.xml(&layout)?.parse().ok()?,
      path: Some(layout),
    }),
    diagram_style_resource: Some(DiagramStyleResource {
      style: package.xml(&style)?.parse().ok()?,
      path: Some(style),
    }),
    diagram_color_resource: Some(DiagramColorResource {
      colors: package.xml(&colors)?.parse().ok()?,
      path: Some(colors),
    }),
    ..Default::default()
  };
  if let Some(storage) = package.xml("drs/downrev.xml")
    && let Ok(doc) = roxmltree::Document::parse(&storage)
  {
    let _ = restore_effect_frame(shape, doc.root_element());
  }
  shape.set_diagram_type();
  shape.set_graphic_data_record(record);
  Some(())
}

// The saved fractions are relative to the original shape. Its live
// picture anchor includes the effect margins and may since have moved
// or been resized. Invert the expansion in the parent group's axes.
fn restore_effect_frame(shape: &mut Shape, storage: roxmltree::Node<'_, '_>) -> Option<()> {
  let offsets = storage
    .children()
    .find(|n| n.has_tag_name("preciseEffectOffsets"))?;
  let fraction = |tag: &str| {
    let node = offsets.children().find(|node| node.has_tag_name(tag))?;
    let n = node.attribute("n")?.parse::<i32>().ok()?;
    let d = node.attribute("d")?.parse::<i32>().ok()?;
    (d > 0).then(|| f64::from(n) / f64::from(d))
  };
  let axis = |origin: i64, extent: i64, start, end| {
    let near = fraction(start)?;
    let far = fraction(end)?;
    let size = extent as f64 / (1.0 + far - near);
    let origin = origin as f64 - size * near;
    if size < 1.0 || size >= i64::MAX as f64 || origin.abs() >= i64::MAX as f64 {
      return None;
    }
    Some((origin.round() as i64, size.round() as i64))
  };
  let (x, w) = axis(shape.position.x, shape.size.cx, "l", "r")?;
  let (y, h) = axis(shape.position.y, shape.size.cy, "t", "b")?;
  (shape.position.x, shape.position.y) = (x, y);
  (shape.size.cx, shape.size.cy) = (w, h);
  Some(())
}

/// An unstyled shape with no pen or brush is transparent. A style
/// reference instead requires the owning theme, so keep the binary paint.
pub(super) fn unstyled_paint(shape: &p::Shape) -> Option<&p::ShapeProperties> {
  if shape.shape_style.is_some() || shape.use_background_fill.is_some_and(|v| v.as_bool()) {
    return None;
  }
  Some(&shape.shape_properties)
}

/// Theme slots such as +mj-lt belong to the saved theme. The binary
/// master supplies the actual face when the mark has no explicit override.
pub(super) fn has_explicit_face(mark: &a::EndParagraphRunProperties) -> bool {
  mark
    .latin_font
    .as_ref()
    .and_then(|font| font.typeface.as_deref())
    .is_some_and(|face| !face.is_empty() && !face.starts_with('+'))
}

/// Saved text may be masked with spaces and underscores. Accept its run
/// boundaries only if the lengths and breaks agree with the live UTF-16 text.
pub(super) fn run_ranges<'a>(
  body: &'a p::TextBody,
  units: &[u16],
) -> Option<Vec<(usize, Option<&'a a::RunProperties>)>> {
  let mut ranges = Vec::new();
  let mut end = 0;
  for (index, paragraph) in body.paragraph.iter().enumerate() {
    if index > 0 {
      if units.get(end) != Some(&13) {
        return None;
      }
      end += 1;
    }
    for choice in &paragraph.paragraph_choice {
      let (count, properties) = match choice {
        a::ParagraphChoice::Run(run) => {
          let count = run.text.encode_utf16().count();
          // The masked copy can represent a soft break as a space
          // inside a run. Keep the live break and its character format.
          let live = units.get(end..end + count)?;
          if live
            .iter()
            .zip(run.text.encode_utf16())
            .any(|(&unit, saved)| unit == 13 || (unit == 11 && saved != u16::from(b' ')))
          {
            return None;
          }
          (count, run.run_properties.as_deref())
        }
        a::ParagraphChoice::Break(br) if units.get(end) == Some(&11) => {
          (1, br.run_properties.as_deref())
        }
        _ => return None,
      };
      end += count;
      if (0xdc00..=0xdfff).contains(units.get(end).unwrap_or(&0)) {
        return None;
      }
      ranges.push((end, properties));
    }
  }
  (end == units.len()).then_some(ranges)
}

#[cfg(test)]
mod group_tests {
  use super::super::{ShapeService, rectangle, shape_rectangle};
  use super::*;

  #[test]
  fn diagram_removes_effect_margins_after_group_resize() {
    let mut shape = Shape::new(ShapeService::GraphicObject);
    shape.position.x = 120;
    shape.position.y = 310;
    shape.size.cx = 460;
    shape.size.cy = 200;
    let storage = r#"<downRevStg><preciseEffectOffsets>
      <l n="-10" d="100"/><r n="5" d="100"/>
      <t n="1" d="20"/><b n="1" d="20"/>
    </preciseEffectOffsets></downRevStg>"#;
    let doc = roxmltree::Document::parse(storage).unwrap();
    restore_effect_frame(&mut shape, doc.root_element()).unwrap();
    assert_eq!((shape.position.x, shape.position.y), (160, 300));
    assert_eq!((shape.size.cx, shape.size.cy), (400, 200));
  }

  #[test]
  fn nested_effect_uses_each_groups_master_grid() {
    let rect = |left, top, right, bottom| OfficeArtRect {
      left,
      top,
      right,
      bottom,
    };
    let group = |parent: Group, anchor, space, rotation| {
      let mut shape = Shape::new(ShapeService::Group);
      shape.rotation = rotation;
      (shape.position, shape.size) = shape_rectangle(anchor, rotation);
      (shape.child_position, shape.child_size) = rectangle(space);
      parent.child(&shape, anchor, space)
    };
    let outer = group(
      Group::default(),
      rect(3600, 1890, 5112, 3566),
      rect(5715376, 3000987, 8115743, 5660414),
      12.5986,
    );
    let inner = group(
      outer,
      rect(7211404, 3000987, 8115743, 5660414),
      rect(4876800, 3956050, 9918700, 5670550),
      -46.79635,
    );
    let frame = inner.frame(rect(4876800, 3956050, 9918700, 5568950), 0.);
    assert_eq!(frame, Rect::new(3967., 2547., 5643., 3083.));
  }
}
