use ooxmlsdk::schemas::schemas_microsoft_com_office_drawing_2008_diagram as dsp;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_diagram as dgm;

use crate::render::diagram as shared_diagram;
use crate::xlsx::drawing;

use super::*;

pub(super) fn push_page_drawing_anchor_diagram_items(
  import: &ExcelImport,
  drawing: &drawing::DrawingResourceCatalog,
  items: &mut Vec<PageItem>,
  anchor: &drawing::DrawingAnchorModel,
  rect: CellRect,
  output: XlsxDrawingOutputProfile,
) {
  let Some(relationships) = anchor.object.diagram_relationships.as_deref() else {
    return;
  };
  let Some(data) = drawing
    .diagrams
    .data_parts
    .iter()
    .find(|part| part.relationship_id.as_deref() == Some(relationships.data_part.as_str()))
  else {
    return;
  };
  let Some(data_model) = data.data_model.as_deref() else {
    return;
  };
  let bounds = shared_diagram::DiagramBounds {
    x: rect.x_pt,
    y: rect.y_pt,
    width: rect.width_pt,
    height: rect.height_pt,
  };
  let layout = drawing
    .diagrams
    .layout_parts
    .iter()
    .find(|part| part.relationship_id.as_deref() == Some(relationships.layout_part.as_str()))
    .and_then(|part| part.layout.as_deref());
  let style = drawing
    .diagrams
    .style_parts
    .iter()
    .find(|part| part.relationship_id.as_deref() == Some(relationships.style_part.as_str()))
    .and_then(|part| part.style.as_deref())
    .map(shared_diagram::DiagramStyleSource::from_definition);
  let palette = drawing
    .diagrams
    .color_parts
    .iter()
    .find(|part| part.relationship_id.as_deref() == Some(relationships.color_part.as_str()))
    .and_then(|part| part.colors.as_deref())
    .map(|definition| {
      shared_diagram::DiagramColorPalette::from_definition(definition, |color| {
        let color = xlsx_drawing_text_paint(color, import)?;
        Some((
          RgbColor {
            r: color.r,
            g: color.g,
            b: color.b,
          },
          f32::from(color.a) / 255.0,
        ))
      })
    });
  let accent = xlsx_scheme_color_index(a::SchemeColorValues::Accent1)
    .and_then(|index| import.styles.theme_color(index, 0.0))
    .unwrap_or(RgbColor {
      r: 0x4f,
      g: 0x81,
      b: 0xbd,
    });
  // The worksheet frame can be resized independently of the stored drawing.
  // Excel lays out the data again in the printable frame.
  let generated = shared_diagram::layout_shapes_with_palette(
    data_model,
    layout,
    style.as_ref(),
    palette
      .as_ref()
      .map(|colors| colors as &dyn shared_diagram::DiagramPalette),
    bounds,
    accent,
    &mut |_, _| None,
  );
  push_worksheet_diagram_background(import, items, data, data_model, rect);
  let initial_len = items.len();
  let mut metrics = TextMetrics::new();
  let mut font_sizes = HashMap::<&str, f32>::new();
  let labels = generated
    .iter()
    .map(|placed| {
      let label = worksheet_diagram_label(import, &placed.shape, &mut metrics)?;
      if let Some(group) = label.font_sync_group {
        font_sizes
          .entry(group)
          .and_modify(|size| *size = size.min(label.style.font_size_pt))
          .or_insert(label.style.font_size_pt);
      }
      Some(label)
    })
    .collect::<Vec<_>>();
  let page = CellRect {
    width_pt: output.page_size.width.0,
    height_pt: output.page_size.height.0,
    ..CellRect::default()
  };
  let clip = CellRect {
    x_pt: output.clip.origin.x.0,
    y_pt: output.clip.origin.y.0,
    width_pt: output.clip.size.width.0,
    height_pt: output.clip.size.height.0,
  };
  let mut label_items = Vec::new();
  for (placed, label) in generated.iter().zip(labels) {
    let shape = &placed.shape;
    push_diagram_shape_items(import, items, data, shape);
    if let Some(mut label) = label {
      if let Some(size) = label
        .font_sync_group
        .and_then(|group| font_sizes.get(group))
      {
        label.style.font_size_pt = *size;
      }
      lower_worksheet_diagram_label(&mut label_items, shape, label);
      items.extend(label_items.drain(..).filter(|item| {
        if let PageItem::Text(text) = item {
          drawing_text_run_belongs_to_print_page(text, page, clip, &mut metrics)
        } else {
          true
        }
      }));
    }
  }
  if items.len() == initial_len
    && let Some(persisted) = persisted_diagram_drawing(&drawing.diagrams, data_model)
  {
    push_persisted_diagram_items(items, persisted, bounds);
  }
}

fn push_worksheet_diagram_background(
  import: &ExcelImport,
  items: &mut Vec<PageItem>,
  data: &drawing::DiagramDataCatalog,
  model: &dgm::DataModelRoot,
  rect: CellRect,
) {
  let Some(background) = model
    .background
    .as_deref()
    .and_then(|background| background.background_choice1.as_ref())
  else {
    return;
  };
  let bounds = common_rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt);
  let fill = match background {
    dgm::BackgroundChoice::SolidFill(fill) => fill
      .solid_fill_choice
      .as_ref()
      .and_then(Color::from_solid_fill_choice)
      .and_then(|color| xlsx_drawing_color(color, import))
      .map(common::Fill::Solid),
    dgm::BackgroundChoice::GradientFill(fill) => {
      drawing_object_gradient_fill(import, fill, rect, Affine::IDENTITY)
    }
    dgm::BackgroundChoice::PatternFill(fill) => {
      drawing_object_pattern_fill(import, fill, None).map(common::Fill::Pattern)
    }
    dgm::BackgroundChoice::BlipFill(fill) => {
      push_worksheet_diagram_blip(items, data, fill, rect, Vec::new(), None);
      None
    }
    _ => None,
  };
  if let Some(fill) = fill {
    items.push(PageItem::Path(common::PathItem {
      bounds,
      points: Vec::new(),
      commands: common::drawingml_geometry::rectangle_path_commands(bounds),
      closed: true,
      fill,
      stroke: None,
    }));
  }
}

fn diagram_emf_aspect(bytes: &[u8]) -> Option<f32> {
  use emfsdk::emf::{EmfMetafileRef, EmfRecordData};

  let [_, _, width, height] = emfsdk::render::metafile_image_bounds(bytes)?.pixels;
  let emf = EmfMetafileRef::from_bytes(bytes).ok()?;
  let aspect = width as f32 / height as f32;
  // A text-bearing EMF uses the square-pixel playback surface. For a vector
  // picture Excel applies the recording device's integer DPI on each axis.
  if crate::render::emf_wmf::classic_emf_has_text(emf) {
    return Some(aspect);
  }
  let EmfRecordData::Header(header) = emf.header().parse_data().ok()? else {
    return None;
  };
  let dpi = |pixels: i32, mm: i32| (pixels as f32 * 25.4 / mm as f32).round().max(1.0);
  let dx = dpi(header.device.cx, header.millimeters.cx);
  let dy = dpi(header.device.cy, header.millimeters.cy);
  Some(aspect * dy / dx)
}

fn diagram_picture_rect(fill: &a::BlipFill, bytes: &[u8], rect: CellRect) -> CellRect {
  let Some(a::BlipFillChoice::Stretch(stretch)) = &fill.blip_fill_choice else {
    return rect;
  };
  let Some(edges) = stretch.fill_rectangle.as_ref() else {
    return rect;
  };
  let mut inset = drawing::drawingml_fill_insets(edges);
  // SmartArt materializes an empty fillRect as symmetric, whole-percent
  // outsets. Only the image grows. The node's path remains its clip.
  if inset == ImageCrop::default()
    && fill.source_rectangle.is_none()
    && rect.width_pt > 0.0
    && rect.height_pt > 0.0
    && let Some(aspect) = diagram_emf_aspect(bytes)
  {
    let ratio = aspect * rect.height_pt / rect.width_pt;
    let outset = |scale: f32| -((scale - 1.0).max(0.0) * 50.0).round() / 100.0;
    inset.left = outset(ratio);
    inset.right = inset.left;
    inset.top = outset(ratio.recip());
    inset.bottom = inset.top;
  }
  CellRect {
    x_pt: rect.x_pt + inset.left * rect.width_pt,
    y_pt: rect.y_pt + inset.top * rect.height_pt,
    width_pt: rect.width_pt * (1.0 - inset.left - inset.right),
    height_pt: rect.height_pt * (1.0 - inset.top - inset.bottom),
  }
}

fn push_worksheet_diagram_blip(
  items: &mut Vec<PageItem>,
  data: &drawing::DiagramDataCatalog,
  fill: &a::BlipFill,
  rect: CellRect,
  clip_path: Vec<common::PathCommand>,
  transform: Option<&a::Transform2D>,
) -> bool {
  let Some(resource) = fill
    .blip
    .as_ref()
    .and_then(|blip| blip.embed.as_deref())
    .and_then(|id| data.image_resources.get(id))
  else {
    return false;
  };
  let tile = drawing::shape_blip_tile(fill);
  let rect = if clip_path.is_empty() {
    rect
  } else {
    diagram_picture_rect(fill, &resource.data, rect)
  };
  let items_before = items.len();
  items.extend(drawingml_blip_fill_items(
    drawing::drawingml_blip_crop(fill),
    tile.as_deref(),
    fill.rotate_with_shape.is_some_and(bool::from),
    DrawingMlImageFillInput {
      binary_preview: None,
      rect,
      clip_path,
      authored_rotation_deg: transform.and_then(|t| t.rotation).unwrap_or_default() as f32
        / 60_000.0,
      authored_flip_horizontal: transform
        .and_then(|t| t.horizontal_flip)
        .is_some_and(bool::from),
      authored_flip_vertical: transform
        .and_then(|t| t.vertical_flip)
        .is_some_and(bool::from),
      data: resource.data.clone(),
      content_type: resource.content_type.clone(),
      alt_text: None,
      hyperlink_url: None,
    },
  ));
  items.len() > items_before
}

fn persisted_diagram_drawing<'a>(
  diagrams: &'a drawing::DiagramResourceCatalog,
  data: &dgm::DataModelRoot,
) -> Option<&'a dsp::Drawing> {
  let relationship_id = data
    .data_model_extension_list
    .as_ref()?
    .data_model_extension
    .iter()
    .find_map(
      |extension| match extension.data_model_extension_choice.as_ref()? {
        a::DataModelExtensionChoice::DataModelExtensionBlock(block) => block.rel_id.as_deref(),
        _ => None,
      },
    )?;
  diagrams
    .drawing_parts
    .iter()
    .find(|drawing| drawing.relationship_id.as_deref() == Some(relationship_id))
    .and_then(|drawing| drawing.drawing.as_deref())
}

fn push_persisted_diagram_items(
  items: &mut Vec<PageItem>,
  drawing: &dsp::Drawing,
  bounds: shared_diagram::DiagramBounds,
) {
  let content_bounds = persisted_diagram_content_bounds(drawing);
  for choice in &drawing.shape_tree.shape_tree_choice {
    match choice {
      dsp::ShapeTreeChoice::Shape(shape) => {
        push_persisted_diagram_shape(items, shape, bounds, content_bounds);
      }
      dsp::ShapeTreeChoice::GroupShape(group) => {
        push_persisted_diagram_group(items, group, bounds, content_bounds);
      }
    }
  }
}

fn push_persisted_diagram_group(
  items: &mut Vec<PageItem>,
  group: &dsp::GroupShape,
  bounds: shared_diagram::DiagramBounds,
  content_bounds: Option<(i64, i64, i64, i64)>,
) {
  for choice in &group.group_shape_choice {
    match choice {
      dsp::GroupShapeChoice::Shape(shape) => {
        push_persisted_diagram_shape(items, shape, bounds, content_bounds);
      }
      dsp::GroupShapeChoice::GroupShape(group) => {
        push_persisted_diagram_group(items, group, bounds, content_bounds);
      }
    }
  }
}

fn push_persisted_diagram_shape(
  items: &mut Vec<PageItem>,
  shape: &dsp::Shape,
  bounds: shared_diagram::DiagramBounds,
  content_bounds: Option<(i64, i64, i64, i64)>,
) {
  let Some((x, y, width, height)) = transform_bounds_pt(
    shape.shape_properties.transform2_d.as_deref(),
    bounds,
    content_bounds,
  ) else {
    return;
  };
  let shape_bounds = shared_diagram::DiagramBounds {
    x,
    y,
    width,
    height,
  };
  if let Some(paths) = shared_diagram::drawing_shape_paths(&shape.shape_properties, shape_bounds) {
    for path in paths {
      let closed = path
        .commands
        .iter()
        .any(|command| matches!(command, common::PathCommand::Close));
      let mut stroke = common_stroke_from_border(BorderStyle::default(), 1.0);
      if let Some(outline) = shape.shape_properties.outline.as_deref() {
        common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
      }
      items.push(PageItem::Path(common::PathItem {
        bounds: common_rect(x, y, width, height),
        points: Vec::new(),
        commands: path.commands,
        closed,
        fill: path.fill_mode.apply_to_fill(common::Fill::Solid(common_rgb(
          RgbColor {
            r: 0x4f,
            g: 0x81,
            b: 0xbd,
          },
          1.0,
        ))),
        stroke: path.stroke.then_some(stroke),
      }));
    }
  }
  let Some(text_body) = shape.text_body.as_deref() else {
    return;
  };
  let text = dml_paragraph_texts(&text_body.paragraph);
  if text.trim().is_empty() {
    return;
  }
  let (text_x, text_y, text_width, text_height) =
    transform_bounds_pt_dsp(shape.transform2_d.as_deref(), bounds, content_bounds)
      .unwrap_or((x, y, width, height));
  render_drawing_text(
    items,
    &text,
    CellRect {
      x_pt: text_x,
      y_pt: text_y,
      width_pt: text_width,
      height_pt: text_height,
    },
    persisted_diagram_text_style(text_body),
    None,
    text_body.body_properties.preset_text_warp.as_deref(),
    None,
  );
}

fn persisted_diagram_text_style(text_body: &dsp::TextBody) -> Option<TextStyle> {
  let mut style = TextStyle::default();
  let mut changed = false;
  for choice in text_body
    .paragraph
    .iter()
    .flat_map(|paragraph| paragraph.paragraph_choice.iter())
  {
    if let a::ParagraphChoice::Run(run) = choice
      && let Some(properties) = run.run_properties.as_deref()
    {
      if let Some(font_size) = properties.font_size {
        style.font_size_pt = font_size as f32 / 100.0;
        changed = true;
      }
      break;
    }
  }
  changed.then_some(style)
}

fn dml_paragraph_texts(paragraphs: &[a::Paragraph]) -> String {
  paragraphs
    .iter()
    .map(|paragraph| {
      paragraph
        .paragraph_choice
        .iter()
        .filter_map(|choice| match choice {
          a::ParagraphChoice::Run(run) => Some(run.text.as_str()),
          a::ParagraphChoice::Field(field) => field.text.as_deref(),
          _ => None,
        })
        .collect::<String>()
    })
    .filter(|line| !line.trim().is_empty())
    .collect::<Vec<_>>()
    .join("\n")
}

fn transform_bounds_pt(
  transform: Option<&a::Transform2D>,
  bounds: shared_diagram::DiagramBounds,
  content_bounds: Option<(i64, i64, i64, i64)>,
) -> Option<(f32, f32, f32, f32)> {
  let transform = transform?;
  let offset = transform.offset.as_ref()?;
  let extents = transform.extents.as_ref()?;
  transform_bounds_from_emu(
    offset.x.to_emu(),
    offset.y.to_emu(),
    extents.cx.to_emu(),
    extents.cy.to_emu(),
    bounds,
    content_bounds,
  )
}

fn transform_bounds_pt_dsp(
  transform: Option<&dsp::Transform2D>,
  bounds: shared_diagram::DiagramBounds,
  content_bounds: Option<(i64, i64, i64, i64)>,
) -> Option<(f32, f32, f32, f32)> {
  let transform = transform?;
  let offset = transform.offset.as_ref()?;
  let extents = transform.extents.as_ref()?;
  transform_bounds_from_emu(
    offset.x.to_emu(),
    offset.y.to_emu(),
    extents.cx.to_emu(),
    extents.cy.to_emu(),
    bounds,
    content_bounds,
  )
}

fn transform_bounds_from_emu(
  x_emu: i64,
  y_emu: i64,
  width_emu: i64,
  height_emu: i64,
  bounds: shared_diagram::DiagramBounds,
  content_bounds: Option<(i64, i64, i64, i64)>,
) -> Option<(f32, f32, f32, f32)> {
  let (min_x, min_y, max_x, max_y) =
    content_bounds.unwrap_or((x_emu, y_emu, x_emu + width_emu, y_emu + height_emu));
  let transform = common::drawingml_geometry::group_child_affine(
    kurbo::Point::new(f64::from(bounds.x), f64::from(bounds.y)),
    kurbo::Vec2::new(f64::from(bounds.width), f64::from(bounds.height)),
    kurbo::Point::new(min_x as f64, min_y as f64),
    kurbo::Vec2::new((max_x - min_x).max(1) as f64, (max_y - min_y).max(1) as f64),
  );
  let transformed = common::drawingml_geometry::transform_rect_bounds(
    kurbo::Rect::new(
      x_emu as f64,
      y_emu as f64,
      x_emu as f64 + width_emu as f64,
      y_emu as f64 + height_emu as f64,
    ),
    transform,
  );
  Some((
    transformed.x0 as f32,
    transformed.y0 as f32,
    transformed.width() as f32,
    transformed.height() as f32,
  ))
}

fn persisted_diagram_content_bounds(drawing: &dsp::Drawing) -> Option<(i64, i64, i64, i64)> {
  let mut bounds = None;
  for choice in &drawing.shape_tree.shape_tree_choice {
    collect_persisted_diagram_bounds(choice, &mut bounds);
  }
  bounds
}

fn collect_persisted_diagram_bounds(
  choice: &dsp::ShapeTreeChoice,
  bounds: &mut Option<(i64, i64, i64, i64)>,
) {
  match choice {
    dsp::ShapeTreeChoice::Shape(shape) => include_persisted_shape_bounds(shape, bounds),
    dsp::ShapeTreeChoice::GroupShape(group) => collect_persisted_group_bounds(group, bounds),
  }
}

fn collect_persisted_group_bounds(
  group: &dsp::GroupShape,
  bounds: &mut Option<(i64, i64, i64, i64)>,
) {
  for child in &group.group_shape_choice {
    match child {
      dsp::GroupShapeChoice::Shape(shape) => include_persisted_shape_bounds(shape, bounds),
      dsp::GroupShapeChoice::GroupShape(group) => collect_persisted_group_bounds(group, bounds),
    }
  }
}

fn include_persisted_shape_bounds(shape: &dsp::Shape, bounds: &mut Option<(i64, i64, i64, i64)>) {
  let Some((offset, extents)) = shape
    .shape_properties
    .transform2_d
    .as_deref()
    .and_then(|transform| Some((transform.offset.as_ref()?, transform.extents.as_ref()?)))
  else {
    return;
  };
  let x = offset.x.to_emu();
  let y = offset.y.to_emu();
  let right = x + extents.cx.to_emu();
  let bottom = y + extents.cy.to_emu();
  *bounds = Some(match *bounds {
    Some((min_x, min_y, max_x, max_y)) => (
      min_x.min(x),
      min_y.min(y),
      max_x.max(right),
      max_y.max(bottom),
    ),
    None => (x, y, right, bottom),
  });
}

fn push_diagram_shape_items(
  import: &ExcelImport,
  items: &mut Vec<PageItem>,
  data: &drawing::DiagramDataCatalog,
  shape: &shared_diagram::DiagramShape,
) {
  if shape.draw_geometry {
    if shape.is_connector
      && shape.connector_dimension == dgm::ConnectorDimensionValues::OneDimension
    {
      let mut stroke = common_stroke_from_border(
        BorderStyle {
          color: shape.line_fill.unwrap_or_default(),
          ..BorderStyle::default()
        },
        1.0,
      );
      if let Some(outline) = shape
        .shape_properties
        .as_deref()
        .and_then(|properties| properties.outline.as_deref())
      {
        common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
      }
      shape.apply_connector_ends(&mut stroke);
      items.push(PageItem::Path(common::PathItem {
        bounds: common_rect(shape.x, shape.y, shape.width, shape.height),
        points: Vec::new(),
        commands: shape.connector_commands(),
        closed: false,
        fill: common::Fill::None,
        stroke: Some(stroke),
      }));
    } else if let Some(paths) = shape.drawing_paths() {
      let rect = CellRect {
        x_pt: shape.x,
        y_pt: shape.y,
        width_pt: shape.width,
        height_pt: shape.height,
      };
      let image_fill = shape.shape_properties.as_deref().is_some_and(|properties| {
        let Some(dgm::ShapePropertiesChoice2::BlipFill(fill)) =
          properties.shape_properties_choice2.as_ref()
        else {
          return false;
        };
        let clip = paths
          .iter()
          .filter(|path| path.fill_mode != common::DrawingPathFillMode::None)
          .flat_map(|path| path.commands.iter().cloned())
          .collect::<Vec<_>>();
        !clip.is_empty()
          && push_worksheet_diagram_blip(
            items,
            data,
            fill,
            rect,
            clip,
            properties.transform2_d.as_deref(),
          )
      });
      let fill = if image_fill {
        common::Fill::None
      } else {
        common::Fill::Solid(common_rgb(shape.fill, shape.fill_opacity))
      };
      for path in paths {
        let closed = path
          .commands
          .iter()
          .any(|command| matches!(command, common::PathCommand::Close));
        items.push(PageItem::Path(common::PathItem {
          bounds: common_rect(shape.x, shape.y, shape.width, shape.height),
          points: Vec::new(),
          commands: path.commands,
          closed,
          fill: path.fill_mode.apply_to_fill(fill.clone()),
          stroke: path
            .stroke
            .then(|| worksheet_diagram_stroke(import, shape))
            .flatten(),
        }));
      }
    } else {
      items.push(PageItem::Rect(RectItem {
        x_pt: shape.x,
        y_pt: shape.y,
        width_pt: shape.width,
        height_pt: shape.height,
        fill_color: Some(shape.fill),
        fill_opacity: shape.fill_opacity,
        stroke: Some(BorderStyle::default()),
        stroke_opacity: 1.0,
      }));
    }
  }
}

fn worksheet_diagram_stroke(
  import: &ExcelImport,
  shape: &shared_diagram::DiagramShape,
) -> Option<common::Stroke<'static>> {
  let theme = shape
    .style
    .as_deref()
    .and_then(|style| import.styles.theme_line_style(style.line_reference.index));
  let direct = shape
    .shape_properties
    .as_deref()
    .and_then(|properties| properties.outline.as_deref());
  let outline = common::drawingml_stroke::merge_outlines(
    theme.and_then(|line| line.source_outline.as_deref()),
    direct,
  );
  if outline
    .as_ref()
    .is_some_and(|outline| matches!(outline.outline_choice1, Some(a::OutlineChoice::NoFill(_))))
  {
    return None;
  }
  let color = shape.line_fill.or_else(|| {
    let Some(a::OutlineChoice::SolidFill(fill)) = outline.as_ref()?.outline_choice1.as_ref() else {
      return None;
    };
    let color = Color::from_solid_fill_choice(fill.solid_fill_choice.as_ref()?)?;
    xlsx_drawing_text_color(color, import)
  })?;
  let width_pt = xlsx_outline_width_pt(outline.as_ref()).unwrap_or(0.5);
  let mut stroke = common_stroke_from_border(
    BorderStyle {
      color,
      width_pt,
      ..BorderStyle::default()
    },
    shape.line_opacity,
  );
  if let Some(outline) = &outline {
    common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
  }
  Some(stroke)
}

struct WorksheetDiagramLabel<'a> {
  text: String,
  rect: CellRect,
  style: TextStyle,
  layout: DrawingTextLayout,
  font_sync_group: Option<&'a str>,
}

fn worksheet_diagram_label<'a>(
  import: &ExcelImport,
  shape: &'a shared_diagram::DiagramShape,
  metrics: &mut TextMetrics,
) -> Option<WorksheetDiagramLabel<'a>> {
  let body = &shape.text_body;
  let text = diagram_text_body_text(body);
  if text.trim().is_empty() {
    return None;
  }
  let rect = worksheet_diagram_label_rect(shape);
  let properties = body.body_properties.as_deref();
  let paragraph = body
    .paragraphs
    .first()
    .and_then(|paragraph| paragraph.paragraph_properties.as_deref());
  let mut style = import.styles.default_drawing_text_style();
  let font = shape.style.as_deref().map(|style| &style.font_reference);
  if font.is_some_and(|font| font.index == a::FontCollectionIndexValues::Major) {
    style.font_family = Some(Arc::from(
      import.styles.resolve_drawingml_theme_font("+mj-lt"),
    ));
  }
  if let Some(color) = shape.text_fill.or_else(|| {
    font
      .and_then(|font| font.font_reference_choice.as_ref())
      .and_then(Color::from_font_reference_choice)
      .and_then(|color| xlsx_drawing_text_color(color, import))
  }) {
    style.color = color;
  }
  if let Some(run_properties) = body
    .paragraphs
    .first()
    .and_then(|paragraph| paragraph.runs.first())
    .and_then(|run| run.run_properties.as_deref())
  {
    apply_xlsx_drawing_run_properties(&mut style, run_properties, import);
  }
  let line_spacing_scale = paragraph
    .and_then(|p| p.line_spacing.as_deref())
    .and_then(|spacing| match spacing.line_spacing_choice.as_ref() {
      Some(a::LineSpacingChoice::SpacingPercent(percent)) => Some(percent.val.as_ratio() as f32),
      _ => None,
    })
    .unwrap_or(0.9);
  let fit_text = body.auto_fit && !body.layout_font_fixed;
  if fit_text {
    let preferred = style.font_size_pt;
    let minimum = shape.minimum_font_size_pt.unwrap_or(1.0).min(preferred);
    let [left, top, right, bottom] = worksheet_diagram_insets(body, preferred);
    let height = metrics
      .vertical_metrics_for_text(&text, &style)
      .windows_line_height_pt()
      * line_spacing_scale
      * text.lines().count() as f32
      + top
      + bottom;
    let width = metrics.measure_text(&text, &style) + left + right;
    let scale = (rect.height_pt / height).min(rect.width_pt / width);
    style.font_size_pt = (preferred * scale.min(1.0)).floor().max(minimum);
  }
  let layout = DrawingTextLayout {
    alignment: paragraph
      .and_then(|p| p.alignment)
      .unwrap_or(a::TextAlignmentTypeValues::Center),
    anchor: properties
      .and_then(|p| p.anchor)
      .unwrap_or(a::TextAnchoringTypeValues::Center),
    anchor_center: properties
      .and_then(|p| p.anchor_center)
      .is_some_and(bool::from),
    vertical: properties.and_then(|p| p.vertical),
    word_wrap: properties
      .and_then(|p| p.wrap)
      .is_none_or(|wrap| wrap == a::TextWrappingValues::Square),
    text_rotation_deg: shape.text_rotation_deg,
    line_spacing_scale,
    clip_vertical_overflow: matches!(
      properties.and_then(|body| body.vertical_overflow),
      Some(a::TextVerticalOverflowValues::Clip | a::TextVerticalOverflowValues::Ellipsis)
    ),
    ..DrawingTextLayout::default()
  };
  Some(WorksheetDiagramLabel {
    text,
    rect,
    style,
    layout,
    font_sync_group: shape.font_sync_group.as_deref().filter(|_| fit_text),
  })
}

fn worksheet_diagram_label_rect(shape: &shared_diagram::DiagramShape) -> CellRect {
  let rect = CellRect {
    x_pt: shape.x,
    y_pt: shape.y,
    width_pt: shape.width,
    height_pt: shape.height,
  };
  if !shape.draw_geometry {
    return rect;
  }
  let geometry = shape
    .shape_properties
    .as_deref()
    .and_then(|properties| properties.shape_properties_choice1.as_ref());
  worksheet_geometry_text_rect(rect, |width_emu, height_emu| {
    let preset = match geometry {
      Some(dgm::ShapePropertiesChoice::CustomGeometry(geometry)) => {
        return common::drawingml_custom_geometry::text_rectangle(geometry, width_emu, height_emu);
      }
      Some(dgm::ShapePropertiesChoice::PresetGeometry(preset)) => preset.as_ref(),
      None => shape.preset_geometry.as_deref()?,
    };
    common::drawingml_preset_geometry::text_rectangle(preset, width_emu, height_emu)
  })
}

fn lower_worksheet_diagram_label(
  items: &mut Vec<PageItem>,
  shape: &shared_diagram::DiagramShape,
  mut label: WorksheetDiagramLabel<'_>,
) {
  let body = &shape.text_body;
  [
    label.layout.left_inset_pt,
    label.layout.top_inset_pt,
    label.layout.right_inset_pt,
    label.layout.bottom_inset_pt,
  ] = worksheet_diagram_insets(body, label.style.font_size_pt);
  render_drawing_text(
    items,
    &label.text,
    label.rect,
    Some(label.style),
    Some(label.layout),
    body
      .body_properties
      .as_deref()
      .and_then(|properties| properties.preset_text_warp.as_deref()),
    None,
  );
}

fn worksheet_diagram_insets(body: &shared_diagram::DiagramTextBody, size: f32) -> [f32; 4] {
  let authored_insets = body.body_properties.as_deref().map_or([None; 4], |p| {
    [p.left_inset, p.top_inset, p.right_inset, p.bottom_inset]
  });
  std::array::from_fn(|i| {
    body.fitted_margins[i].map_or_else(
      || {
        authored_insets[i].map_or(XLSX_CELL_TEXT_INSET_PT, |value| {
          units::emu_to_points(value.to_emu())
        })
      },
      |margin| margin.points(size),
    )
  })
}

fn diagram_text_body_text(text_body: &shared_diagram::DiagramTextBody) -> String {
  text_body
    .paragraphs
    .iter()
    .map(|paragraph| {
      paragraph
        .runs
        .iter()
        .map(|run| run.text.as_str())
        .collect::<String>()
    })
    .filter(|line| !line.trim().is_empty())
    .collect::<Vec<_>>()
    .join("\n")
}
