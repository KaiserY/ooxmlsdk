use ooxmlsdk::schemas::{
  schemas_openxmlformats_org_drawingml_2006_main as a,
  schemas_openxmlformats_org_presentationml_2006_main as p,
};

use super::fill::{FillKind, FillProperties};
use super::line::{LineFill, LineProperties};
use super::shape_properties::EffectProperties;
use super::table::TableProperties;
use super::text_body::TextBody;
use super::text_list_style::TextListStyle;
use super::theme::ThemeFormatScheme;
use crate::docx::ImageCrop;
use crate::pptx::slide::{
  BinaryResource, ChartResource, DiagramColorResource, DiagramDataResource, DiagramLayoutResource,
  DiagramStyleResource, ExtendedChartResource, ImageResource, MediaResource, ShapeLocation,
};

#[derive(Clone, Debug)]
pub(crate) struct Shape {
  pub(crate) service_name: ShapeService,
  pub(crate) shape_location: Option<ShapeLocation>,
  pub(crate) id: Option<u32>,
  pub(crate) name: Option<String>,
  pub(crate) description: Option<String>,
  pub(crate) title: Option<String>,
  pub(crate) hidden: bool,
  pub(crate) hidden_master_shape: bool,
  pub(crate) user_drawn: bool,
  pub(crate) locked: bool,
  pub(crate) sub_type: Option<p::PlaceholderValues>,
  pub(crate) sub_type_index: Option<u32>,
  pub(crate) position: Point,
  pub(crate) size: Size,
  pub(crate) child_position: Point,
  pub(crate) child_size: Size,
  pub(crate) rotation: f64,
  pub(crate) flip_h: bool,
  pub(crate) flip_v: bool,
  pub(crate) children: Vec<Shape>,
  pub(crate) referenced: bool,
  pub(crate) placeholder: Option<Box<Shape>>,
  pub(crate) hyperlink_url: Option<String>,
  pub(crate) line_properties: Option<LineProperties>,
  pub(crate) fill_properties: Option<FillProperties>,
  pub(crate) custom_shape_properties: CustomShapeProperties,
  pub(crate) legacy_vml_geometry: Option<LegacyVmlGeometry>,
  pub(crate) legacy_vml_fill: Option<crate::common::Fill<'static>>,
  pub(crate) legacy_vml_stroke: Option<crate::common::Stroke<'static>>,
  pub(crate) legacy_vml_fill_image: Option<LegacyVmlFillImage>,
  pub(crate) table_properties: Option<TableProperties>,
  pub(crate) picture: Option<PictureRecord>,
  pub(crate) media: Option<MediaRecord>,
  pub(crate) content_part: Option<ContentPartRecord>,
  pub(crate) effect_properties: Option<EffectProperties>,
  pub(crate) scene3d: Option<a::Scene3DType>,
  pub(crate) shape3d: Option<a::Shape3DType>,
  pub(crate) text_body: Option<TextBody>,
  pub(crate) master_text_list_style: Option<TextListStyle>,
  pub(crate) shape_ref_line_properties: Option<LineProperties>,
  pub(crate) shape_ref_fill_properties: Option<FillProperties>,
  pub(crate) shape_ref_effect_properties: Option<EffectProperties>,
  pub(crate) actual_line_properties: Option<LineProperties>,
  pub(crate) actual_fill_properties: Option<FillProperties>,
  pub(crate) actual_effect_properties: Option<EffectProperties>,
  pub(crate) shape_style_refs: Option<ShapeStyleRefs>,
  pub(crate) connector_shape_properties: Vec<ConnectorShapeProperties>,
  pub(crate) frame_type: FrameType,
  pub(crate) graphic_data: Option<GraphicDataRecord>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Point {
  pub(crate) x: i64,
  pub(crate) y: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Size {
  pub(crate) cx: i64,
  pub(crate) cy: i64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ShapeService {
  #[default]
  Custom,
  GraphicObject,
  Group,
  Line,
  Connector,
  Ole2,
  TitleText,
  Subtitle,
  Outliner,
  DateTime,
  Header,
  Footer,
  SlideNumber,
  Chart,
  Table,
  Media,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FrameType {
  #[default]
  Generic,
  Chart,
  Table,
  Diagram,
  Ole,
  Media,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GraphicDataRecord {
  pub(crate) uri: String,
  pub(crate) kind: GraphicDataKind,
  /// Full camera viewport, distinct from the cached raster's visible frame.
  pub(crate) model3d_object_viewport_emu: Option<i64>,
  pub(crate) chart_relationship_id: Option<String>,
  pub(crate) chart_resource: Option<ChartResource>,
  pub(crate) extended_chart_resource: Option<ExtendedChartResource>,
  pub(crate) has_inline_chart_space: bool,
  pub(crate) diagram_relationship_ids: Option<DiagramRelationshipIds>,
  pub(crate) diagram_data_resource: Option<DiagramDataResource>,
  pub(crate) diagram_layout_resource: Option<DiagramLayoutResource>,
  pub(crate) diagram_style_resource: Option<DiagramStyleResource>,
  pub(crate) diagram_color_resource: Option<DiagramColorResource>,
  pub(crate) legacy_drawing_shape_id: Option<String>,
  pub(crate) ole_object: Option<OleObjectRecord>,
  pub(crate) ole_binary_resource: Option<BinaryResource>,
  pub(crate) embedded_package_resource: Option<BinaryResource>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DiagramRelationshipIds {
  pub(crate) data_part: String,
  pub(crate) layout_part: String,
  pub(crate) style_part: String,
  pub(crate) color_part: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OleObjectRecord {
  pub(crate) shape_id: Option<String>,
  pub(crate) relationship_id: Option<String>,
  pub(crate) name: Option<String>,
  pub(crate) prog_id: Option<String>,
  pub(crate) image_width: Option<i32>,
  pub(crate) image_height: Option<i32>,
  pub(crate) show_as_icon: bool,
  pub(crate) drawingml_preview: bool,
  pub(crate) ole_object_choice: Option<p::OleObjectChoice>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PictureRecord {
  pub(crate) embed_relationship_id: Option<String>,
  pub(crate) link_relationship_id: Option<String>,
  pub(crate) compression_state: Option<a::BlipCompressionValues>,
  pub(crate) crop: ImageCrop,
  pub(crate) blip_choices: Vec<a::BlipChoice>,
  pub(crate) image_resource: Option<ImageResource>,
  pub(crate) empty_blip_fill: bool,
  pub(crate) null_embed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MediaRecord {
  pub(crate) kind: MediaKind,
  pub(crate) embed_relationship_id: Option<String>,
  pub(crate) link_relationship_id: Option<String>,
  pub(crate) resource: Option<MediaResource>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MediaKind {
  Audio,
  Video,
  #[default]
  Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ContentPartRecord {
  pub(crate) relationship_id: String,
  pub(crate) resource: Option<MediaResource>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CustomShapeProperties {
  pub(crate) geometry: Option<CustomShapeGeometry>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CustomShapeGeometry {
  Custom(std::boxed::Box<a::CustomGeometry>),
  Preset(std::boxed::Box<a::PresetGeometry>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShapeStyleRefs {
  pub(crate) line_reference: ShapeStyleReference,
  pub(crate) fill_reference: ShapeStyleReference,
  pub(crate) effect_reference: ShapeStyleReference,
  pub(crate) font_reference: FontStyleReference,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ShapeStyleReference {
  pub(crate) index: u32,
  pub(crate) placeholder_color: Option<super::color::Color>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FontStyleReference {
  pub(crate) index: a::FontCollectionIndexValues,
  pub(crate) placeholder_color: Option<super::color::Color>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ConnectorShapeProperties {
  pub(crate) start_shape: bool,
  pub(crate) destination_shape_id: u32,
  pub(crate) destination_glue_id: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ShapeMapEntry {
  pub(crate) id: u32,
  pub(crate) service_name: ShapeService,
  pub(crate) name: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum GraphicDataKind {
  Ole,
  Diagram,
  Chart,
  ChartEx,
  Table,
  Model3D,
  #[default]
  Unsupported,
}

impl Shape {
  pub(crate) fn new(service_name: ShapeService) -> Self {
    Self {
      service_name,
      shape_location: None,
      id: None,
      name: None,
      description: None,
      title: None,
      hidden: false,
      hidden_master_shape: false,
      user_drawn: false,
      locked: false,
      sub_type: None,
      sub_type_index: None,
      position: Point::default(),
      size: Size::default(),
      child_position: Point::default(),
      child_size: Size::default(),
      rotation: 0.0,
      flip_h: false,
      flip_v: false,
      children: Vec::new(),
      referenced: false,
      placeholder: None,
      hyperlink_url: None,
      line_properties: None,
      fill_properties: None,
      custom_shape_properties: CustomShapeProperties::default(),
      legacy_vml_geometry: None,
      legacy_vml_fill: None,
      legacy_vml_stroke: None,
      legacy_vml_fill_image: None,
      table_properties: None,
      picture: None,
      media: None,
      content_part: None,
      effect_properties: None,
      scene3d: None,
      shape3d: None,
      text_body: None,
      master_text_list_style: None,
      shape_ref_line_properties: None,
      shape_ref_fill_properties: None,
      shape_ref_effect_properties: None,
      actual_line_properties: None,
      actual_fill_properties: None,
      actual_effect_properties: None,
      shape_style_refs: None,
      connector_shape_properties: Vec::new(),
      frame_type: FrameType::Generic,
      graphic_data: None,
    }
  }

  pub(crate) fn apply_shape_reference_with_text(&mut self, reference: &Shape, use_text: bool) {
    // applyShapeReference copies inherited properties while keeping direct
    // shape properties authoritative. LibreOffice inherits getActual*()
    // results from placeholders, not just the placeholder's direct properties.
    self.shape_ref_line_properties = reference
      .actual_line_properties
      .clone()
      .or_else(|| reference.line_properties.clone());
    self.shape_ref_fill_properties = reference
      .actual_fill_properties
      .as_ref()
      .or(reference.fill_properties.as_ref())
      // useBgFill belongs to the shape that authored it. A slide
      // placeholder inherits the layout frame without acquiring this flag.
      .filter(|fill| !matches!(fill.kind, FillKind::SlideBackground))
      .cloned();
    self.shape_ref_effect_properties = reference
      .actual_effect_properties
      .clone()
      .or_else(|| reference.effect_properties.clone());
    self.custom_shape_properties = reference.custom_shape_properties.clone();
    self.scene3d = reference.scene3d.clone();
    self.shape3d = reference.shape3d.clone();
    if use_text {
      self.text_body = reference.text_body.clone();
    } else {
      self.text_body = None;
    }
    self.table_properties = reference.table_properties.clone();
    self.master_text_list_style = reference.master_text_list_style.clone();
    self.position = reference.position;
    self.size = reference.size;
    self.rotation = reference.rotation;
    self.flip_h = reference.flip_h;
    self.flip_v = reference.flip_v;
    self.hidden = reference.hidden;
    self.locked = reference.locked;
  }

  pub(crate) fn set_placeholder(&mut self, placeholder: Shape) {
    self.placeholder = Some(Box::new(placeholder));
  }

  pub(crate) fn set_referenced(&mut self, referenced: bool) {
    self.referenced = referenced;
  }

  pub(crate) fn hide_as_master_shape(&mut self) {
    self.hidden_master_shape = true;
    for child in &mut self.children {
      child.hide_as_master_shape();
    }
  }

  pub(crate) fn create_and_insert(&mut self, theme: Option<&ThemeFormatScheme>) {
    self.create_and_insert_with_parent_fill(theme, None);
  }

  fn create_and_insert_with_parent_fill(
    &mut self,
    theme: Option<&ThemeFormatScheme>,
    parent_fill: Option<&FillProperties>,
  ) {
    self.finalize_service_name();
    self.actual_fill_properties = self.get_actual_fill_properties(theme, parent_fill);
    self.actual_line_properties = self.get_actual_line_properties(theme);
    self.actual_effect_properties = self.get_actual_effect_properties(theme);
    self.finalize_x_shape();

    let child_parent_fill = self
      .actual_fill_properties
      .clone()
      .or_else(|| parent_fill.cloned());
    for child in &mut self.children {
      child.create_and_insert_with_parent_fill(theme, child_parent_fill.as_ref());
    }
  }

  pub(crate) fn collect_shape_maps(
    &self,
    shape_map: &mut Vec<ShapeMapEntry>,
    connector_shape_map: &mut Vec<ShapeMapEntry>,
  ) {
    if let Some(id) = self.id {
      let entry = ShapeMapEntry {
        id,
        service_name: self.service_name,
        name: self.name.clone(),
      };
      shape_map.push(entry.clone());
      if self.service_name == ShapeService::Connector {
        connector_shape_map.push(entry);
      }
    }
    for child in &self.children {
      child.collect_shape_maps(shape_map, connector_shape_map);
    }
  }

  pub(crate) fn finalize_service_name(&mut self) {
    // A p:ph describes the placeholder occupied by a graphic frame; it does
    // not change the kind of graphical object stored in a:graphicData.
    // ECMA-376 Part 1 §19.3.1.21 keeps graphicFrame content separate from
    // the non-visual placeholder metadata, and LibreOffice's PPTShape::addShape
    // likewise preserves the frame service selected by setChartType(),
    // setTableType(), setDiagramType(), or media/OLE import.
    if self.frame_type != FrameType::Generic {
      return;
    }
    if let Some(service_name) = self.placeholder_service_name() {
      self.service_name = service_name;
    }
  }

  fn placeholder_service_name(&self) -> Option<ShapeService> {
    match self.sub_type? {
      p::PlaceholderValues::Title | p::PlaceholderValues::CenteredTitle => {
        Some(ShapeService::TitleText)
      }
      p::PlaceholderValues::SubTitle => Some(ShapeService::Subtitle),
      p::PlaceholderValues::Body | p::PlaceholderValues::Object => Some(ShapeService::Outliner),
      p::PlaceholderValues::DateAndTime => Some(ShapeService::DateTime),
      p::PlaceholderValues::SlideNumber => Some(ShapeService::SlideNumber),
      p::PlaceholderValues::Footer => Some(ShapeService::Footer),
      p::PlaceholderValues::Header => Some(ShapeService::Header),
      p::PlaceholderValues::Chart => Some(ShapeService::Chart),
      p::PlaceholderValues::Table => Some(ShapeService::Table),
      p::PlaceholderValues::Media => Some(ShapeService::Media),
      p::PlaceholderValues::ClipArt
      | p::PlaceholderValues::Diagram
      | p::PlaceholderValues::SlideImage
      | p::PlaceholderValues::Picture => None,
    }
  }

  pub(crate) fn finalize_x_shape(&mut self) {
    // expands undersized rows to the graphical frame height, while still using
    // the DrawingML grid/row dimensions when they exceed the frame.
    if self.service_name == ShapeService::Table
      && let Some(table) = &self.table_properties
    {
      let width = table.grid.iter().copied().sum::<i64>();
      let height = table.rows.iter().map(|row| row.height).sum::<i64>();
      if width > self.size.cx {
        self.size.cx = width;
      }
      if height > self.size.cy {
        self.size.cy = height;
      }
    }
  }

  fn get_actual_fill_properties(
    &self,
    theme: Option<&ThemeFormatScheme>,
    parent_fill: Option<&FillProperties>,
  ) -> Option<FillProperties> {
    // getActualFillProperties applies reference/theme/direct properties, then
    // replaces direct grpFill with the parent group fill when one exists.
    let mut actual = self.shape_ref_fill_properties.clone();
    if let Some(style_refs) = &self.shape_style_refs
      && let Some(fill) =
        theme.and_then(|theme| theme.get_fill_style(style_refs.fill_reference.index))
    {
      let fill_ref = fill
        .clone()
        .with_placeholder_color(style_refs.fill_reference.placeholder_color.clone());
      actual = Some(inherit_fill_properties(fill_ref, actual.as_ref()));
    }
    if let Some(fill) = &self.fill_properties {
      actual = Some(match (&fill.kind, parent_fill) {
        (FillKind::Group, Some(parent)) => parent.clone(),
        _ => inherit_fill_properties(fill.clone(), actual.as_ref()),
      });
    }
    actual
  }

  fn get_actual_line_properties(
    &self,
    theme: Option<&ThemeFormatScheme>,
  ) -> Option<LineProperties> {
    let themed = self.shape_style_refs.as_ref().and_then(|refs| {
      theme?
        .get_line_style(refs.line_reference.index)
        .cloned()
        .map(|line| line.with_placeholder_color(refs.line_reference.placeholder_color.clone()))
    });
    let inherited = merge_line_properties(self.shape_ref_line_properties.clone(), themed);
    merge_line_properties(inherited, self.line_properties.clone())
  }

  fn get_actual_effect_properties(
    &self,
    theme: Option<&ThemeFormatScheme>,
  ) -> Option<EffectProperties> {
    let themed = self
      .shape_style_refs
      .as_ref()
      .and_then(|refs| theme?.get_effect_style(refs.effect_reference.index))
      .cloned();
    let inherited = merge_effect_properties(self.shape_ref_effect_properties.clone(), themed);
    merge_effect_properties(inherited, self.effect_properties.clone())
  }

  pub(crate) fn set_text_body(&mut self, text_body: TextBody) {
    self.text_body = Some(text_body);
  }

  pub(crate) fn set_master_text_list_style(&mut self, style: TextListStyle) {
    self.master_text_list_style = Some(style);
  }

  pub(crate) fn apply_text_styles(&mut self) {
    let placeholder_text_body = self
      .placeholder
      .as_deref()
      .and_then(|placeholder| placeholder.text_body.as_ref());
    if let Some(text_body) = &mut self.text_body {
      text_body.apply_text_styles(self.master_text_list_style.as_ref(), placeholder_text_body);
    }
    for child in &mut self.children {
      child.apply_text_styles();
    }
  }

  pub(crate) fn set_chart_type(&mut self) {
    self.frame_type = FrameType::Chart;
    self.service_name = ShapeService::Chart;
  }

  pub(crate) fn set_chart_ex_type(&mut self) {
    self.set_chart_type();
  }

  pub(crate) fn set_table_type(&mut self) {
    self.frame_type = FrameType::Table;
    self.service_name = ShapeService::Table;
  }

  pub(crate) fn set_diagram_type(&mut self) {
    self.frame_type = FrameType::Diagram;
    self.service_name = ShapeService::Group;
  }

  pub(crate) fn set_ole_object_type(&mut self) {
    self.frame_type = FrameType::Ole;
    self.service_name = ShapeService::Ole2;
  }

  pub(crate) fn set_graphic_data_record(&mut self, record: GraphicDataRecord) {
    self.graphic_data = Some(record);
  }

  pub(crate) fn set_custom_shape_geometry(&mut self, geometry: CustomShapeGeometry) {
    if let CustomShapeGeometry::Preset(preset) = &geometry
      && preset.preset == a::ShapeTypeValues::Line
      && self.service_name != ShapeService::Connector
    {
      self.service_name = ShapeService::Line;
    }
    self.custom_shape_properties.geometry = Some(geometry);
  }

  pub(crate) fn set_shape_style_refs(&mut self, style: &p::ShapeStyle) {
    self.set_dml_style_references(
      &style.line_reference,
      &style.fill_reference,
      &style.effect_reference,
      &style.font_reference,
    );
  }

  pub(crate) fn set_dml_style_references(
    &mut self,
    line: &a::LineReference,
    fill: &a::FillReference,
    effect: &a::EffectReference,
    font: &a::FontReference,
  ) {
    self.shape_style_refs = Some(ShapeStyleRefs {
      line_reference: ShapeStyleReference {
        index: line.index,
        placeholder_color: line
          .line_reference_choice
          .as_ref()
          .and_then(super::color::Color::from_line_reference_choice),
      },
      fill_reference: ShapeStyleReference {
        index: fill.index,
        placeholder_color: fill
          .fill_reference_choice
          .as_ref()
          .and_then(super::color::Color::from_fill_reference_choice),
      },
      effect_reference: ShapeStyleReference {
        index: effect.index,
        placeholder_color: effect
          .effect_reference_choice
          .as_ref()
          .and_then(super::color::Color::from_effect_reference_choice),
      },
      font_reference: FontStyleReference {
        index: font.index,
        placeholder_color: font
          .font_reference_choice
          .as_ref()
          .and_then(super::color::Color::from_font_reference_choice)
          .or_else(|| {
            Some(super::color::Color::Scheme(super::color::SchemeColor {
              value: a::SchemeColorValues::Text1,
              transformations: Vec::new(),
            }))
          }),
      },
    });
  }

  pub(crate) fn set_picture(
    &mut self,
    embed_relationship_id: Option<String>,
    link_relationship_id: Option<String>,
    compression_state: Option<a::BlipCompressionValues>,
    crop: ImageCrop,
    blip_choices: Vec<a::BlipChoice>,
    image_resource: Option<ImageResource>,
  ) {
    let empty_blip_fill =
      embed_relationship_id.is_none() && link_relationship_id.is_none() && image_resource.is_none();
    self.picture = Some(PictureRecord {
      embed_relationship_id,
      link_relationship_id,
      compression_state,
      crop,
      blip_choices,
      image_resource,
      empty_blip_fill,
      null_embed: false,
    });
  }

  pub(crate) fn set_empty_picture_fill(&mut self) {
    self.picture = Some(PictureRecord {
      embed_relationship_id: None,
      link_relationship_id: None,
      compression_state: None,
      crop: ImageCrop::default(),
      blip_choices: Vec::new(),
      image_resource: None,
      empty_blip_fill: true,
      null_embed: false,
    });
  }

  pub(crate) fn set_content_part(&mut self, relationship_id: String) {
    self.content_part = Some(ContentPartRecord {
      relationship_id,
      resource: None,
    });
    self.frame_type = FrameType::Media;
    self.service_name = ShapeService::Media;
  }

  pub(crate) fn set_content_part_resource(&mut self, resource: Option<MediaResource>) {
    if let Some(content_part) = &mut self.content_part {
      content_part.resource = resource;
    }
  }

  pub(crate) fn set_media(
    &mut self,
    kind: MediaKind,
    embed_relationship_id: Option<String>,
    link_relationship_id: Option<String>,
    resource: Option<MediaResource>,
  ) {
    self.media = Some(MediaRecord {
      kind,
      embed_relationship_id,
      link_relationship_id,
      resource,
    });
    self.frame_type = FrameType::Media;
    self.service_name = ShapeService::Media;
  }

  pub(crate) fn add_connector_shape_properties(
    &mut self,
    start_shape: bool,
    destination_shape_id: u32,
    destination_glue_id: u32,
  ) {
    self
      .connector_shape_properties
      .push(ConnectorShapeProperties {
        start_shape,
        destination_shape_id,
        destination_glue_id,
      });
  }

  pub(crate) fn keep_diagram_drawing(&mut self) {
    self.frame_type = FrameType::Diagram;
  }
}

fn inherit_fill_properties(
  mut direct: FillProperties,
  inherited: Option<&FillProperties>,
) -> FillProperties {
  let (
    FillKind::Gradient(gradient),
    Some(FillProperties {
      kind: FillKind::Gradient(inherited),
      placeholder_color,
    }),
  ) = (&mut direct.kind, inherited)
  else {
    return direct;
  };
  // Keep the importer's recovery for an empty stop list from older files.
  if gradient
    .gradient_stop_list
    .as_ref()
    .is_some_and(|list| list.gradient_stop.is_empty())
    && inherited
      .gradient_stop_list
      .as_ref()
      .is_some_and(|list| !list.gradient_stop.is_empty())
  {
    gradient.gradient_stop_list = None;
  }
  if gradient.gradient_stop_list.is_none() && direct.placeholder_color.is_none() {
    direct.placeholder_color = placeholder_color.clone();
  }
  crate::common::drawingml_gradient::inherit_missing_properties(gradient, inherited);
  direct
}

#[derive(Clone, Debug)]
pub(crate) enum LegacyVmlGeometry {
  Paths {
    paths: Vec<crate::common::DrawingPath>,
    diagram_connector: bool,
  },
  DiagramPrimitive {
    preset: Box<a::PresetGeometry>,
    offset_from_group: (f32, f32),
  },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LegacyVmlFillImage {
  pub(crate) resource: ImageResource,
  pub(crate) fill_type: Option<ooxmlsdk::schemas::schemas_microsoft_com_vml::FillTypeValues>,
  pub(crate) aspect: Option<ooxmlsdk::schemas::schemas_microsoft_com_vml::ImageAspectValues>,
  pub(crate) size: Option<String>,
  pub(crate) origin: Option<String>,
  pub(crate) position: Option<String>,
  pub(crate) rotate_with_shape: bool,
}

fn merge_line_properties(
  base: Option<LineProperties>,
  direct: Option<LineProperties>,
) -> Option<LineProperties> {
  match (base, direct) {
    (Some(mut base), Some(direct)) => {
      base.source_outline = crate::common::drawingml_stroke::merge_outlines(
        base.source_outline.as_deref(),
        direct.source_outline.as_deref(),
      )
      .map(Box::new);
      if direct.fill != LineFill::Unspecified {
        base.fill = direct.fill;
        base.placeholder_color = direct.placeholder_color;
      }
      if direct.width_emu.is_some() {
        base.width_emu = direct.width_emu;
      }
      Some(base)
    }
    (Some(base), None) => Some(base),
    (None, Some(direct)) => Some(direct),
    (None, None) => None,
  }
}

fn merge_effect_properties(
  base: Option<EffectProperties>,
  direct: Option<EffectProperties>,
) -> Option<EffectProperties> {
  match (base, direct) {
    (Some(mut base), Some(direct)) => {
      if direct.clears_inherited {
        return Some(direct);
      }
      if direct.has_effect() {
        base.merge_from(&direct);
      }
      Some(base)
    }
    (Some(base), None) => Some(base),
    (None, Some(direct)) => Some(direct),
    (None, None) => None,
  }
}

#[cfg(test)]
mod tests {
  use super::super::color::{Color, SchemeColor};
  use super::*;
  use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
  use ooxmlsdk::sdk::SdkType;

  #[test]
  fn direct_gradient_without_stops_inherits_theme_stops_and_keeps_geometry() {
    let inherited = a::GradientFill::from_bytes(
      br#"<a:gradFill xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
        <a:gsLst>
          <a:gs pos="0"><a:schemeClr val="phClr"/></a:gs>
          <a:gs pos="100000"><a:schemeClr val="phClr"><a:shade val="78000"/></a:schemeClr></a:gs>
        </a:gsLst>
        <a:lin ang="5400000" scaled="0"/>
      </a:gradFill>"#,
    )
    .unwrap();
    let direct = a::GradientFill::from_bytes(
      br#"<a:gradFill xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
        <a:lin ang="2700000" scaled="1"/><a:tileRect/>
      </a:gradFill>"#,
    )
    .unwrap();
    let theme_color = Color::Scheme(SchemeColor {
      value: a::SchemeColorValues::Accent3,
      transformations: Vec::new(),
    });
    let actual = inherit_fill_properties(
      FillProperties {
        kind: FillKind::Gradient(Box::new(direct)),
        placeholder_color: None,
      },
      Some(&FillProperties {
        kind: FillKind::Gradient(Box::new(inherited)),
        placeholder_color: Some(theme_color.clone()),
      }),
    );
    assert_eq!(actual.placeholder_color, Some(theme_color));
    let FillKind::Gradient(gradient) = actual.kind else {
      panic!("expected merged gradient");
    };
    assert_eq!(
      gradient
        .gradient_stop_list
        .as_ref()
        .unwrap()
        .gradient_stop
        .len(),
      2
    );
    let Some(a::GradientFillChoice::LinearGradientFill(linear)) =
      gradient.gradient_fill_choice.as_ref()
    else {
      panic!("expected direct linear gradient geometry");
    };
    assert_eq!(linear.angle, Some(2_700_000));
    assert!(linear.scaled.as_ref().is_some_and(|value| value.as_bool()));
    assert!(gradient.tile_rectangle.is_some());
  }

  #[test]
  fn gradient_with_local_stops_inherits_only_missing_theme_properties() {
    let themed = a::GradientFill::from_bytes(
      br#"<a:gradFill xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
        <a:lin ang="5400000" scaled="0"/>
      </a:gradFill>"#,
    )
    .unwrap();
    let local = a::GradientFill::from_bytes(
      br#"<a:gradFill xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
        <a:gsLst>
          <a:gs pos="0"><a:schemeClr val="phClr"/></a:gs>
          <a:gs pos="100000"><a:srgbClr val="FFFFD5"/></a:gs>
        </a:gsLst>
      </a:gradFill>"#,
    )
    .unwrap();
    let actual = inherit_fill_properties(
      FillProperties {
        kind: FillKind::Gradient(Box::new(local.clone())),
        placeholder_color: None,
      },
      Some(&FillProperties {
        kind: FillKind::Gradient(Box::new(themed.clone())),
        placeholder_color: Some(Color::Scheme(SchemeColor {
          value: a::SchemeColorValues::Accent3,
          transformations: Vec::new(),
        })),
      }),
    );
    assert_eq!(actual.placeholder_color, None);
    let FillKind::Gradient(actual) = actual.kind else {
      panic!("expected merged gradient");
    };
    assert_eq!(actual.gradient_stop_list, local.gradient_stop_list);
    assert_eq!(actual.gradient_fill_choice, themed.gradient_fill_choice);
  }

  #[test]
  fn pptx_line_style_only_overrides_survive_import_and_inheritance() {
    let theme = a::Outline::from_bytes(
      br#"<a:ln xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" w="6350" cap="flat">
        <a:solidFill><a:schemeClr val="phClr"/></a:solidFill>
        <a:prstDash val="solid"/><a:miter lim="800000"/>
        <a:tailEnd type="triangle" w="lg" len="sm"/>
      </a:ln>"#,
    ).unwrap();
    for (attributes, children) in [
      ("cap=\"rnd\"", ""),
      ("cmpd=\"dbl\"", ""),
      ("algn=\"in\"", ""),
      ("", "<a:prstDash val=\"dash\"/>"),
      (
        "",
        "<a:custDash><a:ds d=\"200000\" sp=\"100000\"/></a:custDash>",
      ),
      ("", "<a:round/>"),
      ("", "<a:headEnd type=\"triangle\"/>"),
      ("", "<a:tailEnd type=\"diamond\"/>"),
      ("", "<a:tailEnd type=\"none\"/>"),
      ("", "<a:tailEnd w=\"med\"/>"),
    ] {
      let xml = format!(
        "<a:ln xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" {attributes}>{children}</a:ln>"
      );
      let direct = a::Outline::from_bytes(xml.as_bytes()).unwrap();
      let imported = LineProperties::from_dml_outline(&direct).expect("style-only line");
      assert_eq!(imported.fill, LineFill::Unspecified);
      assert_eq!(imported.width_emu, None);
      let inherited = LineProperties::from_dml_outline(&theme).unwrap();
      let expected_fill = inherited.fill.clone();
      let merged = merge_line_properties(Some(inherited), Some(imported)).unwrap();
      assert_eq!(merged.fill, expected_fill);
      assert_eq!(merged.width_emu, Some(6350));
      assert_eq!(
        merged.source_outline.as_deref(),
        crate::common::drawingml_stroke::merge_outlines(Some(&theme), Some(&direct)).as_ref(),
        "{xml}"
      );
    }
    assert!(LineProperties::from_dml_outline(&a::Outline::default()).is_none());
  }
}
