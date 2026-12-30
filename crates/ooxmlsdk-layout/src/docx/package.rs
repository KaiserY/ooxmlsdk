use base64::Engine;
use bytes::Bytes;
use olecfsdk::{
  cfb::CompoundFile,
  forms::{CommandButtonControl, LabelControl, MorphDataControl, TextProps},
  ograph::OgraphFile,
};
use ooxmlsdk::common::RelationshipTargetKind;
use ooxmlsdk::parts::{
  alternative_format_import_part::AlternativeFormatImportPart, chart_part::ChartPart,
  diagram_colors_part::DiagramColorsPart, diagram_data_part::DiagramDataPart,
  diagram_layout_definition_part::DiagramLayoutDefinitionPart,
  diagram_persist_layout_part::DiagramPersistLayoutPart, diagram_style_part::DiagramStylePart,
  embedded_control_persistence_part::EmbeddedControlPersistencePart,
  embedded_object_part::EmbeddedObjectPart, endnotes_part::EndnotesPart,
  extended_chart_part::ExtendedChartPart, footer_part::FooterPart, footnotes_part::FootnotesPart,
  header_part::HeaderPart, image_part::ImagePart, main_document_part::MainDocumentPart,
  numbering_definitions_part::NumberingDefinitionsPart, theme_override_part::ThemeOverridePart,
  wordprocessing_document::WordprocessingDocument,
};
use ooxmlsdk::schemas::{
  schemas_microsoft_com_office_2006_active_x as ax,
  schemas_microsoft_com_office_drawing_2008_diagram as dsp,
  schemas_microsoft_com_office_drawing_2012_chart_style as cs,
  schemas_microsoft_com_office_drawing_2014_chartex as cx, schemas_microsoft_com_vml as v,
  schemas_openxmlformats_org_drawingml_2006_chart as c,
  schemas_openxmlformats_org_drawingml_2006_diagram as dgm,
  schemas_openxmlformats_org_drawingml_2006_main as a,
};
use ooxmlsdk::sdk::{RelatedPart, SdkPart, SdkType};
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;
use std::borrow::Cow;
use std::collections::HashMap;

const EXTENDED_CHART_NAMESPACE: &[u8] = b"http://schemas.microsoft.com/office/drawing/2014/chartex";

#[derive(Clone, Debug, Default)]
pub(super) struct ImageCatalog {
  pub(super) vml_shape_types: Vec<v::Shapetype>,
  pub(super) by_relationship_id: HashMap<String, ImageResource>,
  pub(super) signed_signature_line_images_by_id: HashMap<String, SignatureLineImages>,
  pub(super) active_x_text_style_by_relationship_id: HashMap<String, ActiveXTextStyle>,
  pub(super) math_type_by_relationship_id: HashMap<String, super::math_type::MathTypeEquation>,
  pub(super) legacy_excel_font_size_twips_by_relationship_id: HashMap<String, u16>,
  pub(super) legacy_excel_print_presentations_by_relationship_id: HashMap<String, WmfPresentation>,
  pub(super) enhanced_print_presentations_by_relationship_id: HashMap<String, Bytes>,
  pub(super) ograph_charts_by_relationship_id: HashMap<String, c::ChartSpace>,
  pub(super) charts_by_relationship_id: HashMap<String, ClassicChartResource>,
  pub(super) extended_charts_by_relationship_id: HashMap<String, ExtendedChartResource>,
  pub(super) diagram_colors_by_relationship_id: HashMap<String, dgm::ColorsDefinition>,
  pub(super) diagram_data_by_relationship_id: HashMap<String, DiagramResource<dgm::DataModelRoot>>,
  pub(super) diagram_layouts_by_relationship_id: HashMap<String, dgm::LayoutDefinition>,
  pub(super) diagram_styles_by_relationship_id: HashMap<String, dgm::StyleDefinition>,
  pub(super) diagram_drawings_by_relationship_id: HashMap<String, DiagramResource<dsp::Drawing>>,
}

#[derive(Clone, Debug)]
pub(super) struct DiagramResource<T> {
  pub(super) root: T,
  // A diagram data part and its persisted drawing each own their blip relationships.
  pub(super) images: ImageCatalog,
}

#[derive(Clone, Debug)]
pub(super) struct ClassicChartResource {
  pub(super) chart_space: c::ChartSpace,
  pub(super) user_shapes: Option<c::UserShapes>,
  pub(super) image_resources: HashMap<String, ImageResource>,
  pub(super) theme_override: Option<a::ThemeOverride>,
}

#[derive(Clone, Debug)]
pub(super) struct ActiveXTextStyle {
  /// An explicitly persisted Forms font. `None` means that the Forms
  /// TextProps record exists but leaves FontName at the host default.
  pub(super) font_family: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct ExtendedChartResource {
  pub(super) chart_space: cx::ChartSpace,
  pub(super) chart_styles: Vec<cs::ChartStyle>,
  pub(super) color_styles: Vec<cs::ColorStyle>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct HyperlinkCatalog {
  by_relationship_id: HashMap<String, String>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct AltChunkCatalog {
  pub(super) by_relationship_id: HashMap<String, AltChunkResource>,
}

#[derive(Clone, Debug)]
pub(super) struct WmfPresentation {
  pub(super) data: Bytes,
  pub(super) header: crate::render::emf_wmf::WmfExternalHeader,
}

struct LegacyExcelResources {
  font_size_twips: Option<u16>,
  print_presentation: Option<WmfPresentation>,
}

// MS-DOC §2.1.4.3. The enhanced print metafile precedes the display
// replacement in both ObjectPool storages and embedded OOXML parts.
pub(super) fn enhanced_print_presentation(
  compound: &CompoundFile,
  storage: &std::path::Path,
) -> Option<Bytes> {
  let emf = compound.stream(storage.join("\u{3}EPRINT"))?;
  if emfsdk::detect_format(emf) != Some(emfsdk::Format::Emf) {
    return None;
  }
  emfsdk::emf::EmfMetafileRef::from_bytes(emf).ok()?;
  Some(Bytes::copy_from_slice(emf))
}

fn legacy_excel_resources(compound: &CompoundFile) -> Option<LegacyExcelResources> {
  let workbook = compound
    .stream("Workbook")
    .or_else(|| compound.stream("Book"))?;
  Some(LegacyExcelResources {
    font_size_twips: biff_default_font_size_twips(workbook),
    print_presentation: compound
      .stream("\u{3}PRINT")
      .and_then(win16_wmf_presentation),
  })
}

pub(super) fn win16_wmf_presentation(data: &[u8]) -> Option<WmfPresentation> {
  // Excel PRINT and legacy Word META streams use a Win16 METAFILEPICT followed by its WMF.
  // Native independent substitutions distinguish this print presentation
  // from both screen caches and the workbook's editable/cached cell values.
  let word = |offset| {
    Some(i16::from_le_bytes(
      data.get(offset..offset + 2)?.try_into().ok()?,
    ))
  };
  let (mode, width, height) = (word(0)?, word(2)?, word(4)?);
  if mode != 8 || width <= 0 || height <= 0 {
    return None;
  }
  let metafile = data.get(8..)?;
  let parsed = emfsdk::wmf::WmfMetafileRef::from_bytes(metafile).ok()?;
  if parsed.placeable_header.is_some() {
    return None;
  }
  let size = usize::try_from(parsed.header.file_size_words)
    .ok()?
    .checked_mul(2)?;
  if size < 24 {
    return None;
  }
  Some(WmfPresentation {
    data: Bytes::copy_from_slice(metafile.get(..size)?),
    header: crate::render::emf_wmf::WmfExternalHeader {
      width_hundredths_mm: width as u32,
      height_hundredths_mm: height as u32,
      reference_device_dpi_x: crate::units::OFFICE_FIXED_OUTPUT_DPI as u32,
      reference_device_dpi_y: crate::units::OFFICE_FIXED_OUTPUT_DPI as u32,
    },
  })
}

fn biff_default_font_size_twips(workbook: &[u8]) -> Option<u16> {
  let mut offset = 0usize;
  while offset.checked_add(4)? <= workbook.len() {
    let record = u16::from_le_bytes(workbook.get(offset..offset + 2)?.try_into().ok()?);
    let length = usize::from(u16::from_le_bytes(
      workbook.get(offset + 2..offset + 4)?.try_into().ok()?,
    ));
    let body = workbook.get(offset + 4..offset.checked_add(4 + length)?)?;
    if record == 0x0031 && body.len() >= 2 {
      let twips = u16::from_le_bytes(body[..2].try_into().ok()?);
      return (40..=1440).contains(&twips).then_some(twips);
    }
    offset += 4 + length;
  }
  None
}

#[derive(Clone, Debug)]
pub(super) struct AltChunkResource {
  pub(super) data: Bytes,
  pub(super) content_type: Option<String>,
  pub(super) wordprocessing_depth: usize,
}

impl AltChunkCatalog {
  pub(super) fn load(package: &WordprocessingDocument, main: &MainDocumentPart) -> Self {
    Self::load_at_depth(package, main, 0)
  }

  pub(super) fn load_at_depth(
    package: &WordprocessingDocument,
    main: &MainDocumentPart,
    depth: usize,
  ) -> Self {
    let by_relationship_id = main
      .related_parts_of_type::<_, AlternativeFormatImportPart>(package)
      .filter_map(|related| {
        let relationship_id = related.relationship_id().to_string();
        let part = related.part();
        let data = part.try_data_bytes(package).ok()?;
        Some((
          relationship_id,
          AltChunkResource {
            data,
            content_type: part.content_type(package).map(str::to_string),
            wordprocessing_depth: depth,
          },
        ))
      })
      .collect();
    Self { by_relationship_id }
  }
}

impl HyperlinkCatalog {
  pub(super) fn load<P>(package: &WordprocessingDocument, part: &P) -> Self
  where
    P: SdkPart,
  {
    let by_relationship_id = part
      .hyperlink_relationships(package)
      .filter(|relationship| relationship.target_kind() == RelationshipTargetKind::External)
      .map(|relationship| {
        (
          relationship.id().to_string(),
          relationship.target().to_string(),
        )
      })
      .collect();
    Self { by_relationship_id }
  }

  pub(super) fn target(&self, relationship_id: &str) -> Option<&str> {
    self
      .by_relationship_id
      .get(relationship_id)
      .map(String::as_str)
  }
}

#[derive(Clone, Debug)]
pub(super) struct ImageResource {
  pub(super) data: Bytes,
  pub(super) content_type: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct SignatureLineImages {
  pub(super) valid: ImageResource,
  pub(super) invalid: Option<ImageResource>,
}

impl SignatureLineImages {
  pub(super) fn for_validity(&self, valid: bool) -> Option<&ImageResource> {
    if valid {
      Some(&self.valid)
    } else {
      self.invalid.as_ref()
    }
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SignatureImageObject {
  Valid,
  Invalid,
}

#[derive(Default)]
struct SignatureLineImagesBuilder {
  setup_id: String,
  valid_base64: String,
  invalid_base64: String,
  references_office_object: bool,
  references_valid_image: bool,
  references_invalid_image: bool,
  signature_value: String,
}

fn package_signature_line_images(
  package: &WordprocessingDocument,
) -> HashMap<String, SignatureLineImages> {
  let Some(origin) = package.digital_signature_origin_part() else {
    return HashMap::new();
  };
  origin
    .xml_signature_parts(package)
    .filter_map(|part| signature_line_images_from_xml(part.data(package)?))
    .collect()
}

fn signature_line_images_from_xml(xml: &[u8]) -> Option<(String, SignatureLineImages)> {
  let mut reader = quick_xml::Reader::from_reader(xml);
  reader.config_mut().trim_text(false);
  let mut builder = SignatureLineImagesBuilder::default();
  let mut object = None;
  let mut in_setup_id = false;
  let mut in_signature_value = false;

  loop {
    match reader.read_event() {
      Ok(Event::Start(event)) => match event.local_name().as_ref() {
        b"Reference" => collect_signature_reference(&event, &mut builder),
        b"Object" => object = signature_image_object(&event),
        b"SetupID" => in_setup_id = true,
        b"SignatureValue" => in_signature_value = true,
        _ => {}
      },
      Ok(Event::Empty(event)) if event.local_name().as_ref() == b"Reference" => {
        collect_signature_reference(&event, &mut builder)
      }
      Ok(Event::Text(text)) => {
        let Ok(text) = text.xml10_content() else {
          continue;
        };
        if in_setup_id {
          builder.setup_id.push_str(&text);
        } else if in_signature_value {
          builder.signature_value.push_str(&text);
        } else {
          match object {
            Some(SignatureImageObject::Valid) => builder.valid_base64.push_str(&text),
            Some(SignatureImageObject::Invalid) => builder.invalid_base64.push_str(&text),
            None => {}
          }
        }
      }
      Ok(Event::End(event)) => match event.local_name().as_ref() {
        b"Object" => object = None,
        b"SetupID" => in_setup_id = false,
        b"SignatureValue" => in_signature_value = false,
        _ => {}
      },
      Ok(Event::Eof) => break,
      Err(_) => return None,
      _ => {}
    }
  }

  let setup_id = builder.setup_id.trim();
  if setup_id.is_empty()
    || builder.signature_value.trim().is_empty()
    || !builder.references_office_object
    || !builder.references_valid_image
  {
    return None;
  }
  let valid = decode_signature_line_image(&builder.valid_base64)?;
  let invalid = builder
    .references_invalid_image
    .then(|| decode_signature_line_image(&builder.invalid_base64))
    .flatten();
  Some((
    setup_id.to_ascii_lowercase(),
    SignatureLineImages { valid, invalid },
  ))
}

fn collect_signature_reference(event: &BytesStart<'_>, builder: &mut SignatureLineImagesBuilder) {
  let Some(uri) = signature_xml_attribute(event, b"URI") else {
    return;
  };
  match uri.as_str() {
    "#idOfficeObject" => builder.references_office_object = true,
    "#idValidSigLnImg" => builder.references_valid_image = true,
    "#idInvalidSigLnImg" => builder.references_invalid_image = true,
    _ => {}
  }
}

fn signature_image_object(event: &BytesStart<'_>) -> Option<SignatureImageObject> {
  match signature_xml_attribute(event, b"Id")?.as_str() {
    "idValidSigLnImg" => Some(SignatureImageObject::Valid),
    "idInvalidSigLnImg" => Some(SignatureImageObject::Invalid),
    _ => None,
  }
}

fn signature_xml_attribute(event: &BytesStart<'_>, name: &[u8]) -> Option<String> {
  event.attributes().flatten().find_map(|attribute| {
    xml_local_name(attribute.key.as_ref())
      .eq(name)
      .then(|| String::from_utf8_lossy(attribute.value.as_ref()).into_owned())
  })
}

fn xml_local_name(name: &[u8]) -> &[u8] {
  name.rsplit(|byte| *byte == b':').next().unwrap_or(name)
}

fn decode_signature_line_image(encoded: &str) -> Option<ImageResource> {
  let compact = encoded
    .bytes()
    .filter(|byte| !byte.is_ascii_whitespace())
    .collect::<Vec<_>>();
  let data = base64::engine::general_purpose::STANDARD
    .decode(compact)
    .ok()?;
  let content_type = if data.len() >= 44 && &data[40..44] == b" EMF" {
    "image/x-emf"
  } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
    "image/png"
  } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
    "image/jpeg"
  } else {
    return None;
  };
  Some(ImageResource {
    data: data.into(),
    content_type: Some(content_type.to_string()),
  })
}

fn active_x_text_style(
  control: &ax::ActiveXControlData,
  binary: Option<&[u8]>,
) -> Option<ActiveXTextStyle> {
  if let Some(font_family) = active_x_property_bag_font(control) {
    return Some(ActiveXTextStyle {
      font_family: Some(font_family),
    });
  }

  let class_id = control.active_x_control_class_id.as_str();
  let persistence: Cow<'_, [u8]> = match control.persistence {
    ax::PersistenceValues::PersistPropertyBag => {
      // [MS-OI29500] stores explicitly authored font data in ax:ocxPr. A
      // Word-hosted TextBox without that property delegates the effective
      // preview font to its host. Other Forms controls retain the authored
      // preview font: [MS-OFORMS] gives absent TextProps::FontName its own
      // MS Sans Serif file-format default rather than a Word run default.
      return is_text_box_class(class_id).then_some(ActiveXTextStyle { font_family: None });
    }
    ax::PersistenceValues::PersistStorage => {
      let compound = CompoundFile::from_bytes(binary?).ok()?;
      Cow::Owned(
        compound
          .stream("contents")
          .or_else(|| compound.stream("Contents"))?
          .to_vec(),
      )
    }
    ax::PersistenceValues::PersistStream | ax::PersistenceValues::PersistStreamInit => {
      Cow::Borrowed(binary?)
    }
  };

  let font_family = if class_id.eq_ignore_ascii_case("{D7053240-CE69-11CD-A777-00DD01143C57}") {
    let control = CommandButtonControl::from_bytes(persistence.as_ref()).ok()?;
    text_props_font_family(&control.text_props)
  } else if class_id.eq_ignore_ascii_case("{978C9E23-D4B0-11CE-BF2D-00AA003F40D0}") {
    let control = LabelControl::from_bytes(persistence.as_ref()).ok()?;
    text_props_font_family(&control.text_props)
  } else if is_morph_data_class(class_id) {
    let control = MorphDataControl::from_bytes(persistence.as_ref()).ok()?;
    text_props_font_family(&control.text_props)
  } else {
    return None;
  };

  match font_family {
    Some(font_family) => Some(ActiveXTextStyle {
      font_family: Some(font_family),
    }),
    None if is_text_box_class(class_id) => Some(ActiveXTextStyle { font_family: None }),
    None => None,
  }
}

fn text_props_font_family(text_props: &TextProps) -> Option<String> {
  let descriptor = text_props.data_block.font_name.as_ref()?.value;
  let family = text_props
    .extra_data_block
    .font_name
    .as_ref()?
    .decode(descriptor)
    .ok()?;
  let family = family.trim_matches('\0').trim();
  (!family.is_empty()).then(|| family.to_string())
}

fn active_x_property_bag_font(control: &ax::ActiveXControlData) -> Option<String> {
  for property in &control.active_x_object_property {
    if property.name.as_str().eq_ignore_ascii_case("FontName")
      && let Some(value) = property.value.as_ref()
      && !value.as_str().trim().is_empty()
    {
      return Some(value.as_str().trim().to_string());
    }
    if let Some(ax::ActiveXObjectPropertyChoice::SharedComFont(font)) =
      property.active_x_object_property_choice.as_ref()
      && let Some(value) = font.active_x_object_property.iter().find_map(|property| {
        property
          .name
          .as_str()
          .eq_ignore_ascii_case("Name")
          .then_some(property.value.as_ref())
          .flatten()
      })
      && !value.as_str().trim().is_empty()
    {
      return Some(value.as_str().trim().to_string());
    }
  }
  None
}

fn is_morph_data_class(class_id: &str) -> bool {
  [
    "{8BD21D10-EC42-11CE-9E0D-00AA006002F3}",
    "{8BD21D20-EC42-11CE-9E0D-00AA006002F3}",
    "{8BD21D30-EC42-11CE-9E0D-00AA006002F3}",
    "{8BD21D40-EC42-11CE-9E0D-00AA006002F3}",
    "{8BD21D50-EC42-11CE-9E0D-00AA006002F3}",
    "{8BD21D60-EC42-11CE-9E0D-00AA006002F3}",
  ]
  .iter()
  .any(|known| class_id.eq_ignore_ascii_case(known))
}

fn is_text_box_class(class_id: &str) -> bool {
  class_id.eq_ignore_ascii_case("{8BD21D10-EC42-11CE-9E0D-00AA006002F3}")
}

impl ImageCatalog {
  pub(super) fn load(package: &WordprocessingDocument, main: &MainDocumentPart) -> Self {
    Self::load_from_part(package, main)
  }

  pub(super) fn load_from_theme(
    package: &WordprocessingDocument,
    theme: &ooxmlsdk::parts::theme_part::ThemePart,
  ) -> Self {
    Self::from_image_parts(package, theme.related_parts_of_type(package))
  }

  pub(super) fn load_from_header(package: &WordprocessingDocument, header: &HeaderPart) -> Self {
    Self::load_from_part(package, header)
  }

  pub(super) fn load_from_footer(package: &WordprocessingDocument, footer: &FooterPart) -> Self {
    Self::load_from_part(package, footer)
  }

  pub(super) fn load_from_footnotes(
    package: &WordprocessingDocument,
    footnotes: &FootnotesPart,
  ) -> Self {
    Self::load_from_part(package, footnotes)
  }

  pub(super) fn load_from_endnotes(
    package: &WordprocessingDocument,
    endnotes: &EndnotesPart,
  ) -> Self {
    Self::load_from_part(package, endnotes)
  }

  pub(super) fn load_from_numbering(
    package: &WordprocessingDocument,
    numbering: &NumberingDefinitionsPart,
  ) -> Self {
    Self::load_from_part(package, numbering)
  }

  fn load_from_part<P>(package: &WordprocessingDocument, part: &P) -> Self
  where
    P: SdkPart,
  {
    let mut catalog = Self::from_image_parts(package, part.related_parts_of_type(package));
    catalog.active_x_text_style_by_relationship_id = part
      .related_parts_of_type::<_, EmbeddedControlPersistencePart>(package)
      .filter_map(|related| {
        let relationship_id = related.relationship_id().to_string();
        let control_part = related.part();
        let control_xml = control_part.try_data_bytes(package).ok()?;
        let control = ax::ActiveXControlData::from_bytes(&control_xml).ok()?;
        let binary = control_part
          .embedded_control_persistence_binary_data_parts(package)
          .next()
          .and_then(|part| part.try_data_bytes(package).ok());
        let style = active_x_text_style(&control, binary.as_deref())?;
        Some((relationship_id, style))
      })
      .collect();
    catalog.math_type_by_relationship_id = part
      .related_parts_of_type::<_, EmbeddedObjectPart>(package)
      .filter_map(|related| {
        let data = related.part().try_data_bytes(package).ok()?;
        let equation = super::math_type::equation_native(&data)?;
        Some((related.relationship_id().to_string(), equation))
      })
      .collect();
    for related in part.related_parts_of_type::<_, EmbeddedObjectPart>(package) {
      let Ok(data) = related.part().try_data_bytes(package) else {
        continue;
      };
      let Ok(compound) = CompoundFile::from_bytes(&data) else {
        continue;
      };
      let id = related.relationship_id().to_string();
      if let Some(emf) = enhanced_print_presentation(&compound, std::path::Path::new("")) {
        catalog
          .enhanced_print_presentations_by_relationship_id
          .insert(id.clone(), emf);
      }
      let Some(resources) = legacy_excel_resources(&compound) else {
        continue;
      };
      if let Some(size) = resources.font_size_twips {
        catalog
          .legacy_excel_font_size_twips_by_relationship_id
          .insert(id.clone(), size);
      }
      if let Some(presentation) = resources.print_presentation {
        catalog
          .legacy_excel_print_presentations_by_relationship_id
          .insert(id, presentation);
      }
    }
    catalog.ograph_charts_by_relationship_id = part
      .related_parts_of_type::<_, EmbeddedObjectPart>(package)
      .filter_map(|related| {
        let data = related.part().try_data_bytes(package).ok()?;
        let file = OgraphFile::from_bytes(&data).ok()?;
        let chart = file.workbook.chart().ok()?;
        Some((
          related.relationship_id().to_string(),
          super::ograph::chart_space(&chart),
        ))
      })
      .collect();

    let chart_parts = part
      .related_parts_of_type::<_, ChartPart>(package)
      .map(|related| (related.relationship_id().to_string(), related.into_part()))
      .collect::<Vec<_>>();
    let (charts, extended_charts) = Self::chart_parts(package, chart_parts);
    catalog.charts_by_relationship_id = charts;
    catalog.extended_charts_by_relationship_id = extended_charts;

    let extended_chart_parts = part
      .related_parts_of_type::<_, ExtendedChartPart>(package)
      .map(|related| (related.relationship_id().to_string(), related.into_part()))
      .collect::<Vec<_>>();
    catalog
      .extended_charts_by_relationship_id
      .extend(Self::extended_chart_parts(package, extended_chart_parts));

    let diagram_color_parts = part
      .related_parts_of_type::<_, DiagramColorsPart>(package)
      .map(|related| (related.relationship_id().to_string(), related.into_part()))
      .collect::<Vec<_>>();
    catalog.diagram_colors_by_relationship_id =
      Self::diagram_color_parts(package, diagram_color_parts);

    let diagram_data_parts = part
      .related_parts_of_type::<_, DiagramDataPart>(package)
      .map(|related| (related.relationship_id().to_string(), related.into_part()))
      .collect::<Vec<_>>();
    catalog.diagram_data_by_relationship_id = Self::diagram_data_parts(package, diagram_data_parts);

    catalog.diagram_layouts_by_relationship_id = part
      .related_parts_of_type::<_, DiagramLayoutDefinitionPart>(package)
      .filter_map(|related| {
        Some((
          related.relationship_id().to_string(),
          related.part().root_element(package).ok()?.clone(),
        ))
      })
      .collect();
    catalog.diagram_styles_by_relationship_id = part
      .related_parts_of_type::<_, DiagramStylePart>(package)
      .filter_map(|related| {
        Some((
          related.relationship_id().to_string(),
          related.part().root_element(package).ok()?.clone(),
        ))
      })
      .collect();

    let diagram_drawing_parts = part
      .related_parts_of_type::<_, DiagramPersistLayoutPart>(package)
      .map(|related| (related.relationship_id().to_string(), related.into_part()))
      .collect::<Vec<_>>();
    catalog.diagram_drawings_by_relationship_id =
      Self::diagram_drawing_parts(package, diagram_drawing_parts);
    catalog.signed_signature_line_images_by_id = package_signature_line_images(package);
    catalog
  }

  fn from_image_parts<'a>(
    package: &WordprocessingDocument,
    image_parts: impl Iterator<Item = RelatedPart<'a, ImagePart>> + 'a,
  ) -> Self {
    let mut by_relationship_id = HashMap::new();
    for related_part in image_parts {
      let relationship_id = related_part.relationship_id();
      let image_part = related_part.part();
      let Ok(data) = image_part.try_data_bytes(package) else {
        continue;
      };
      by_relationship_id.insert(
        relationship_id.to_string(),
        ImageResource {
          data,
          content_type: image_part.content_type(package).map(str::to_string),
        },
      );
    }

    Self {
      vml_shape_types: Vec::new(),
      by_relationship_id,
      signed_signature_line_images_by_id: HashMap::new(),
      active_x_text_style_by_relationship_id: HashMap::new(),
      math_type_by_relationship_id: HashMap::new(),
      legacy_excel_font_size_twips_by_relationship_id: HashMap::new(),
      legacy_excel_print_presentations_by_relationship_id: HashMap::new(),
      enhanced_print_presentations_by_relationship_id: HashMap::new(),
      ograph_charts_by_relationship_id: HashMap::new(),
      charts_by_relationship_id: HashMap::new(),
      extended_charts_by_relationship_id: HashMap::new(),
      diagram_colors_by_relationship_id: HashMap::new(),
      diagram_data_by_relationship_id: HashMap::new(),
      diagram_layouts_by_relationship_id: HashMap::new(),
      diagram_styles_by_relationship_id: HashMap::new(),
      diagram_drawings_by_relationship_id: HashMap::new(),
    }
  }

  fn chart_parts<'a>(
    package: &WordprocessingDocument,
    chart_parts: impl IntoIterator<Item = (String, ChartPart)> + 'a,
  ) -> (
    HashMap<String, ClassicChartResource>,
    HashMap<String, ExtendedChartResource>,
  ) {
    let mut classic_by_relationship_id = HashMap::new();
    let mut extended_by_relationship_id = HashMap::new();
    for (relationship_id, chart_part) in chart_parts {
      if let Ok(data) = chart_part.try_data_bytes(package)
        && has_extended_chart_root(&data)
      {
        let Ok(chart_space) = cx::ChartSpace::from_bytes(&data) else {
          continue;
        };
        // Some Office producers keep the legacy chart relationship/content
        // type while storing a ChartEx root. The generated readers accept a
        // matching local root name across namespaces, so select the typed
        // root before asking ChartPart for its classic cached root.
        let chart_style_parts: Vec<_> = chart_part.chart_style_parts(package).collect();
        let chart_color_style_parts: Vec<_> = chart_part.chart_color_style_parts(package).collect();
        let chart_styles = chart_style_parts
          .iter()
          .filter_map(|part| part.root_element(package).ok().cloned())
          .collect();
        let color_styles = chart_color_style_parts
          .iter()
          .filter_map(|part| part.root_element(package).ok().cloned())
          .collect();
        extended_by_relationship_id.insert(
          relationship_id,
          ExtendedChartResource {
            chart_space,
            chart_styles,
            color_styles,
          },
        );
        continue;
      }
      if let Ok(chart_space) = chart_part.root_element(package) {
        let external_data_available =
          classic_chart_external_data_is_available(package, &chart_part, chart_space);
        if !external_data_available {
          continue;
        }
        let user_shapes = chart_space.user_shapes_reference.as_ref().and_then(|_| {
          chart_part
            .chart_drawing_part(package)
            .and_then(|part| part.root_element(package).ok().cloned())
        });
        let image_resources = chart_part
          .related_parts_of_type::<_, ImagePart>(package)
          .filter_map(|related| {
            Some((
              related.relationship_id().to_string(),
              ImageResource {
                data: related.part().try_data_bytes(package).ok()?,
                content_type: related.part().content_type(package).map(str::to_string),
              },
            ))
          })
          .collect();
        let theme_override = chart_part
          .related_parts_of_type::<_, ThemeOverridePart>(package)
          .next()
          .and_then(|related| related.part().root_element(package).ok().cloned());
        classic_by_relationship_id.insert(
          relationship_id,
          ClassicChartResource {
            chart_space: chart_space.clone(),
            user_shapes,
            image_resources,
            theme_override,
          },
        );
      }
    }
    (classic_by_relationship_id, extended_by_relationship_id)
  }

  fn extended_chart_parts<'a>(
    package: &WordprocessingDocument,
    chart_parts: impl IntoIterator<Item = (String, ExtendedChartPart)> + 'a,
  ) -> HashMap<String, ExtendedChartResource> {
    let mut by_relationship_id = HashMap::new();
    for (relationship_id, chart_part) in chart_parts {
      let Ok(chart_space) = chart_part.root_element(package) else {
        continue;
      };
      let chart_space = chart_space.clone();
      let chart_style_parts: Vec<_> = chart_part.chart_style_parts(package).collect();
      let chart_color_style_parts: Vec<_> = chart_part.chart_color_style_parts(package).collect();
      let chart_styles = chart_style_parts
        .iter()
        .filter_map(|part| part.root_element(package).ok().cloned())
        .collect();
      let color_styles = chart_color_style_parts
        .iter()
        .filter_map(|part| part.root_element(package).ok().cloned())
        .collect();
      by_relationship_id.insert(
        relationship_id,
        ExtendedChartResource {
          chart_space,
          chart_styles,
          color_styles,
        },
      );
    }
    by_relationship_id
  }

  fn diagram_color_parts<'a>(
    package: &WordprocessingDocument,
    parts: impl IntoIterator<Item = (String, DiagramColorsPart)> + 'a,
  ) -> HashMap<String, dgm::ColorsDefinition> {
    let mut by_relationship_id = HashMap::new();
    for (relationship_id, part) in parts {
      let Ok(root) = part.root_element(package) else {
        continue;
      };
      by_relationship_id.insert(relationship_id, root.clone());
    }
    by_relationship_id
  }

  fn diagram_data_parts<'a>(
    package: &WordprocessingDocument,
    parts: impl IntoIterator<Item = (String, DiagramDataPart)> + 'a,
  ) -> HashMap<String, DiagramResource<dgm::DataModelRoot>> {
    let mut by_relationship_id = HashMap::new();
    for (relationship_id, part) in parts {
      let Ok(root) = part.root_element(package) else {
        continue;
      };
      by_relationship_id.insert(
        relationship_id,
        DiagramResource {
          root: root.clone(),
          images: Self::from_image_parts(package, part.related_parts_of_type(package)),
        },
      );
    }
    by_relationship_id
  }

  fn diagram_drawing_parts<'a>(
    package: &WordprocessingDocument,
    parts: impl IntoIterator<Item = (String, DiagramPersistLayoutPart)> + 'a,
  ) -> HashMap<String, DiagramResource<dsp::Drawing>> {
    let mut by_relationship_id = HashMap::new();
    for (relationship_id, part) in parts {
      let Ok(root) = part.root_element(package) else {
        continue;
      };
      by_relationship_id.insert(
        relationship_id,
        DiagramResource {
          root: root.clone(),
          images: Self::from_image_parts(package, part.related_parts_of_type(package)),
        },
      );
    }
    by_relationship_id
  }
}

fn classic_chart_external_data_is_available(
  package: &WordprocessingDocument,
  chart_part: &ChartPart,
  chart_space: &c::ChartSpace,
) -> bool {
  let Some(external_data) = chart_space.external_data.as_ref() else {
    return true;
  };
  // ECMA-376 21.2.2.63 distinguishes cached-only charts from charts that
  // explicitly reference an embedded workbook or linked data. Word's repair
  // import removes a chart with an unresolved externalData relationship,
  // including its inline extent in a footnote. A cache alone cannot rescue
  // that reference. Linked workbooks remain valid without being fetched.
  let relationship_id = external_data.id.as_str();
  chart_part
    .get_external_relationship(package, relationship_id)
    .is_some()
    || chart_part
      .get_part_by_id(package, relationship_id)
      .is_some()
}

fn has_extended_chart_root(xml: &[u8]) -> bool {
  let mut reader = quick_xml::NsReader::from_reader(xml);
  loop {
    match reader.read_resolved_event() {
      Ok((namespace, Event::Start(root) | Event::Empty(root))) => {
        return root.local_name().as_ref() == b"chartSpace"
          && matches!(namespace, ResolveResult::Bound(uri)
            if uri.as_ref() == EXTENDED_CHART_NAMESPACE);
      }
      Ok((_, Event::Decl(_) | Event::Comment(_) | Event::PI(_) | Event::DocType(_))) => {}
      Ok((_, Event::Text(text))) if text.iter().all(u8::is_ascii_whitespace) => {}
      _ => return false,
    }
  }
}

#[cfg(test)]
mod tests {
  use base64::Engine;

  use super::{
    biff_default_font_size_twips, has_extended_chart_root, signature_line_images_from_xml,
  };

  #[test]
  fn classic_chart_external_data_requires_its_own_resolvable_relationship() {
    use ooxmlsdk::parts::wordprocessing_document::WordprocessingDocument;
    use ooxmlsdk::parts::{chart_part::ChartPart, embedded_package_part::EmbeddedPackagePart};
    use ooxmlsdk::sdk::WordprocessingDocumentType;

    for (external_id, embedded_id, linked_id, expected) in [
      (None, None, None, true),
      (Some("rIdData"), None, None, false),
      (Some("rIdData"), Some("rIdData"), None, true),
      (Some("rIdData"), Some("rIdOther"), None, false),
      (Some("rIdData"), None, Some("rIdData"), true),
      (Some("rIdData"), None, Some("rIdOther"), false),
    ] {
      let mut package = WordprocessingDocument::create(WordprocessingDocumentType::Document);
      let main = package.add_main_document_part().unwrap();
      let chart = main
        .add_new_part::<_, ChartPart>(&mut package, "rIdChart")
        .unwrap();
      let external = external_id.map_or(String::new(), |id| {
        format!(r#"<c:externalData r:id="{id}"/>"#)
      });
      chart.set_data(&mut package, format!(
        r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><c:chart><c:plotArea/></c:chart>{external}</c:chartSpace>"#,
      ).into_bytes()).unwrap();
      if let Some(id) = embedded_id {
        chart
          .add_new_part_with_content_type::<_, EmbeddedPackagePart>(
            &mut package,
            id,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
          )
          .unwrap();
      }
      if let Some(id) = linked_id {
        chart
          .add_external_relationship(
            &mut package,
            id,
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/oleObject",
            "file:///unavailable/chart-data.xlsx",
          )
          .unwrap();
      }
      let catalog = super::ImageCatalog::load(&package, &main);
      assert_eq!(
        catalog.charts_by_relationship_id.contains_key("rIdChart"),
        expected,
        "external={external_id:?}, embedded={embedded_id:?}, linked={linked_id:?}"
      );
    }
  }

  #[test]
  fn biff_default_font_size_reads_first_font_record_after_other_globals() {
    let records = [
      0x09, 0x08, 0x02, 0x00, 0x00, 0x06, // BOF
      0x31, 0x00, 0x04, 0x00, 0xc8, 0x00, 0x00, 0x00, // FONT, 200 twips
      0x31, 0x00, 0x02, 0x00, 0xa0, 0x00, // later FONT, 160 twips
    ];
    assert_eq!(biff_default_font_size_twips(&records), Some(200));
    assert_eq!(biff_default_font_size_twips(&records[..9]), None);
  }

  #[test]
  fn legacy_excel_print_cache_preserves_the_metafilepict_and_owned_stream() {
    let metafile = [
      1u8, 0, 9, 0, 0, 3, 12, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0,
    ];
    let mut stream = vec![8, 0, 0xec, 0x09, 0xf6, 0x04, 0, 0]; // MM_ANISOTROPIC,2540x1270mm100
    stream.extend_from_slice(&metafile);
    let presentation = super::win16_wmf_presentation(&stream).unwrap();
    assert_eq!(presentation.data.as_ref(), metafile);
    assert_eq!(presentation.header.width_hundredths_mm, 2540);
    assert_eq!(presentation.header.height_hundredths_mm, 1270);
    assert_eq!(presentation.header.reference_device_dpi_x, 600);
    assert_eq!(presentation.header.reference_device_dpi_y, 600);
    for prefix in 0..stream.len() {
      assert!(super::win16_wmf_presentation(&stream[..prefix]).is_none());
    }
    for (offset, value) in [(0, 7i16), (2, 0), (4, -1)] {
      let mut invalid = stream.clone();
      invalid[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
      assert!(super::win16_wmf_presentation(&invalid).is_none());
    }
    let mut compound = olecfsdk::cfb::CompoundFile::new(olecfsdk::cfb::Version::V3).unwrap();
    compound
      .create_stream("Workbook", vec![0x31, 0, 2, 0, 0xc8, 0])
      .unwrap();
    compound.create_stream("\u{3}PRINT", stream).unwrap();
    let resources = super::legacy_excel_resources(&compound).unwrap();
    assert_eq!(resources.font_size_twips, Some(200));
    assert_eq!(
      resources.print_presentation.unwrap().data.as_ref(),
      metafile
    );
    compound.replace_stream("\u{3}PRINT", vec![0; 8]).unwrap();
    let resources = super::legacy_excel_resources(&compound).unwrap();
    assert_eq!(resources.font_size_twips, Some(200));
    assert!(resources.print_presentation.is_none());
  }

  #[test]
  fn extended_chart_root_requires_the_chartex_namespace() {
    assert!(has_extended_chart_root(
      br#"<?xml version="1.0"?><cx:chartSpace xmlns:cx="http://schemas.microsoft.com/office/drawing/2014/chartex"/>"#
    ));
    assert!(has_extended_chart_root(
      br#"<chartSpace xmlns="http://schemas.microsoft.com/office/drawing/2014/chartex"/>"#
    ));
    assert!(!has_extended_chart_root(
      br#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"/>"#
    ));
  }

  #[test]
  fn signature_line_images_require_signed_references_and_match_the_setup_id() {
    let mut emf = vec![0u8; 44];
    emf[40..44].copy_from_slice(b" EMF");
    let encoded = base64::engine::general_purpose::STANDARD.encode(&emf);
    let xml = format!(
      r##"<Signature xmlns="http://www.w3.org/2000/09/xmldsig#">
        <SignedInfo>
          <Reference URI="#idOfficeObject"/>
          <Reference URI="#idValidSigLnImg"/>
          <Reference URI="#idInvalidSigLnImg"/>
        </SignedInfo>
        <SignatureValue>signed</SignatureValue>
        <Object Id="idOfficeObject"><SignatureInfoV1 xmlns="http://schemas.microsoft.com/office/2006/digsig"><SetupID>{{ABC}}</SetupID></SignatureInfoV1></Object>
        <Object Id="idValidSigLnImg">{encoded}</Object>
        <Object Id="idInvalidSigLnImg">{encoded}</Object>
      </Signature>"##
    );

    let (id, images) = signature_line_images_from_xml(xml.as_bytes()).expect("signed images");
    assert_eq!(id, "{abc}");
    assert_eq!(images.valid.data.as_ref(), emf);
    assert_eq!(
      images.invalid.as_ref().map(|image| image.data.as_ref()),
      Some(emf.as_slice())
    );

    let unsigned = xml.replace("<Reference URI=\"#idValidSigLnImg\"/>", "");
    assert!(signature_line_images_from_xml(unsigned.as_bytes()).is_none());
  }
}
