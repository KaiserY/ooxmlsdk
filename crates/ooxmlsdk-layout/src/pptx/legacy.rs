mod footer;
mod links;
mod media;
mod metro;
mod paint;
mod table;
mod text;
mod word_art;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use olecfsdk::office_art::{
  OfficeArtPathRef, OfficeArtProperty, OfficeArtPropertyValue, OfficeArtRecordData, OfficeArtRect,
  OfficeArtShapeFlags,
};
use olecfsdk::ppt::{
  DOCUMENT_TEXT_INFO_CONTAINER, PptFile, PptLiveMasterLink, PptLivePersistObject, PptLiveShapeRef,
  PptRecord, PptRecordData, PptTextType, TextMasterStyle9Atom, TextMasterStyleAtom,
  TextMasterStyleLevel,
};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

use crate::{LayoutError, LayoutOptions, Result, common};

use super::PresentationLayout;
use super::drawingml::color::{Color, RgbHexColor};
use super::drawingml::fill::{FillKind, FillProperties};
use super::drawingml::line::{LineFill, LineProperties};
use super::drawingml::shape::{
  CustomShapeGeometry, LegacyGeometry, Point, Shape, ShapeService, Size,
};
use super::import::PowerPointImport;
use super::slide::{BackgroundKind, BackgroundProperties, ImageResource, SlidePersist, SlideSize};
use media::Picture;
use text::import_text;

const DEFAULT_COLORS: [u32; 8] = [
  0x00ff_ffff,
  0,
  0x0080_8080,
  0,
  0x0099_cc00,
  0x00cc_3333,
  0x00ff_cccc,
  0x00b2_b2b2,
];

/// Lay out the live slides of a PowerPoint 97–2003 presentation.
pub fn layout_binary_presentation(
  file: &PptFile,
  options: &LayoutOptions,
) -> Result<common::LayoutDocument<'static>> {
  let presentation = file.live_presentation_compatible()?.value;
  let dimensions = presentation.document_atom.slide_size;
  if dimensions.x <= 0 || dimensions.y <= 0 {
    return Err(LayoutError::InvalidInput("PPT slide size is empty".into()));
  }
  let size = SlideSize {
    width_pt: dimensions.x as f32 / 8.0,
    height_pt: dimensions.y as f32 / 8.0,
  };
  let store = presentation.image_store(file.pictures.as_deref())?;
  let pictures: Vec<_> = store
    .entries
    .iter()
    .map(|&link| Picture::new(&store, link))
    .collect();
  let text_info = presentation
    .document
    .record
    .children()
    .iter()
    .find(|record| record.header.record_type == DOCUMENT_TEXT_INFO_CONTAINER)
    .map_or(&[][..], PptRecord::children);
  // MS-PPT FontIndexRef belongs to DocumentTextInfo's FontCollection.
  // The separate FontCollection10 in the program tags starts over at zero.
  let fonts = text_info
    .iter()
    .filter(|record| record.header.record_type == olecfsdk::ppt::FONT_COLLECTION_CONTAINER)
    .flat_map(PptRecord::children)
    .filter_map(presentation_font)
    .collect();
  let document_text_style = text_info.iter().find_map(text_style);
  let languages = text_info.iter().find_map(|record| match &record.data {
    PptRecordData::TextSiException(info) => Some(info),
    _ => None,
  });
  let language = languages
    .and_then(|info| info.language_id)
    .and_then(ooxmlsdk_formula::calc::number_format::windows_language_tag);
  let alternate_language = languages
    .and_then(|info| info.alternate_language_id)
    .and_then(ooxmlsdk_formula::calc::number_format::windows_language_tag)
    .or(options.default_document_language.as_deref())
    .or(options.ui_language.as_deref());
  let bullet_images = media::bullet_images(presentation.document.record);
  let outline_styles = media::outline_styles(presentation.document.record);
  let hyperlinks = links::hyperlinks(presentation.document.record, &file.shared);
  let mut slide_ids = Vec::new();
  let footer = footer::Footer::document(presentation.document.record);
  let mut import = PowerPointImport {
    first_slide_number: i32::from(presentation.document_atom.first_slide_number),
    ..PowerPointImport::default()
  };
  let mut masters = BTreeMap::new();
  let default_styles = MasterStyles::default();
  for slide in presentation.slides_compatible()? {
    let master = match slide.master {
      PptLiveMasterLink::Resolved(master) => Some(*master),
      _ => None,
    };
    let master_colors = colors_for(master, DEFAULT_COLORS)?;
    let colors = if slide.slide_atom.slide_flags & 2 != 0 {
      master_colors
    } else {
      colors_for(Some(*slide.object), master_colors)?
    };

    let path = format!("PowerPoint Document#{}", slide.object.record.offset);
    let mut page = SlidePersist::new_slide(path, String::new(), size);
    page.visible = slide
      .transition()?
      .is_none_or(|transition| transition.value.flags & 4 == 0);
    if !page.visible && !options.include_hidden_slides {
      if !pictures.is_empty()
        && let Ok(shapes) = slide.object.shapes()
      {
        media::finish_drawing(&pictures, &shapes);
      }
      import.draw_pages.push(page);
      continue;
    }
    page.show_master_shapes = slide.slide_atom.slide_flags & 1 != 0;
    slide_ids.push(slide.persist.slide_id);
    page.background_color = Some(rgb_hex(colors[0]));
    page.legacy_hyperlink_color = Some(rgb_hex(colors[6]));
    page.image_resources.clone_from(&bullet_images);
    let mut context = SlideContext {
      language,
      alternate_language,
      hyperlinks: &hyperlinks,
      bullet_images: &bullet_images,
      outline_styles: &outline_styles,
      slide_id: slide.persist.slide_id,
      fonts: &fonts,
      pictures: &pictures,
      background_rgb: None,
      colors,
      document_text_style,
      master: &default_styles,
    };
    let mut fields = footer;
    if let Some(master) = master {
      fields = fields.overlay(master.record, Some(0));
      let entry = masters.entry(master.record.offset);
      let (index, styles, background_rgb) = match entry {
        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::btree_map::Entry::Vacant(entry) => {
          let styles = MasterStyles::new(master, &presentation.master_slides)?;
          let mut master_page = SlidePersist::new_master(
            format!("PowerPoint Document#{}", master.record.offset),
            size,
          );
          master_page.background_color = Some(rgb_hex(master_colors[0]));
          if let Some(theme) = master.record.children().iter().find_map(metro::theme) {
            master_page.theme_path = Some(theme.path.clone());
            import.themes.push(theme);
          }
          master_page.legacy_hyperlink_color = Some(rgb_hex(master_colors[6]));
          let mut master_context = SlideContext {
            colors: master_colors,
            master: &styles,
            ..context
          };
          import_shapes(&mut master_page, master, &mut master_context)?;
          let background_rgb = master_context.background_rgb.unwrap_or(master_colors[0]);
          let index = import.master_pages.len();
          import.master_pages.push(master_page);
          entry.insert((index, styles, background_rgb))
        }
      };
      let index = *index;
      context.master = styles;
      page.master_page_index = Some(index);
      page
        .theme_path
        .clone_from(&import.master_pages[index].theme_path);
      if slide.slide_atom.slide_flags & 4 != 0 {
        context.background_rgb = Some(*background_rgb);
        page.background_color = import.master_pages[index].background_color.clone();
        page.background_properties = import.master_pages[index].background_properties.clone();
      }
      if page.show_master_shapes {
        page.shapes.clone_from(&import.master_pages[index].shapes);
        page
          .image_resources
          .extend(import.master_pages[index].image_resources.clone());
      }
    }
    import_shapes(&mut page, *slide.object, &mut context)?;
    let omit =
      slide.slide_atom.geometry == 0 && presentation.document_atom.omit_title_placeholders != 0;
    // A direct slide child already identifies the scope. PowerPoint
    // accepts writers that omit the instance reset required by §2.5.16.
    let fields = fields.overlay(slide.object.record, None);
    page.shapes.retain_mut(|shape| {
      let clock = if shape.shape_location == Some(super::slide::ShapeLocation::Master) {
        options.field_update_datetime
      } else {
        options
          .field_open_datetime
          .or(options.field_update_datetime)
      };
      fields.instantiate(shape, omit, clock)
    });
    if page.background_properties.is_none() {
      page.background_properties = Some(background(FillKind::Solid(page.background_color.clone())));
    }
    page.create_x_shapes(&import);
    import.draw_pages.push(page);
  }
  let mut document = PresentationLayout::from_import(import, options).layout_pages(|_| true);
  links::resolve_slides(&mut document, slide_ids);
  Ok(document)
}

struct SlideContext<'a> {
  bullet_images: &'a HashMap<String, ImageResource>,
  outline_styles: &'a media::OutlineStyles<'a>,
  slide_id: u32,
  hyperlinks: &'a BTreeMap<u32, String>,
  pictures: &'a [Picture<'a>],
  fonts: &'a BTreeMap<u16, PresentationFont>,
  background_rgb: Option<u32>,
  colors: [u32; 8],
  document_text_style: Option<&'a TextMasterStyleAtom>,
  language: Option<&'a str>,
  alternate_language: Option<&'a str>,
  master: &'a MasterStyles<'a>,
}

type PropertyMap<'a> = BTreeMap<u16, Cow<'a, OfficeArtProperty>>;

#[derive(Default)]
struct MasterStyles<'a> {
  bullet_styles: BTreeMap<PptTextType, &'a TextMasterStyle9Atom>,
  text_styles: BTreeMap<PptTextType, &'a TextMasterStyleAtom>,
  shapes: BTreeMap<u32, (u16, PropertyMap<'a>)>,
}

impl<'a> MasterStyles<'a> {
  fn new(master: PptLivePersistObject<'a>, masters: &[PptLivePersistObject<'a>]) -> Result<Self> {
    // A title master is a SlideContainer. Its placeholders and background
    // belong to that slide, but the text styles live on its main master.
    let main = master.slide_atom()?.and_then(|(_, atom)| {
      masters.iter().find(|m| {
        m.record.header.record_type == olecfsdk::ppt::MAIN_MASTER_CONTAINER
          && m
            .slide_persist()
            .is_some_and(|id| id.slide_id == atom.master_id_ref)
      })
    });
    let text_styles = main
      .into_iter()
      .chain([&master])
      .flat_map(|m| m.record.children())
      .filter_map(text_style)
      .map(|style| (PptTextType::from_raw(u32::from(style.text_type)), style))
      .collect();
    let shapes = master
      .shapes()?
      .into_iter()
      .map(|shape| {
        (
          shape.shape_id(),
          (shape.shape_type(), shape_properties(shape)),
        )
      })
      .collect();
    Ok(Self {
      bullet_styles: media::bullet_styles(main.unwrap_or(&master).record),
      text_styles,
      shapes,
    })
  }
}

impl<'a> SlideContext<'a> {
  fn master_bullet(
    &self,
    text_type: PptTextType,
    level: u16,
  ) -> Option<olecfsdk::ppt::TextParagraphException9> {
    self
      .master
      .bullet_styles
      .get(&text_type)?
      .levels
      .get(usize::from(level))
      .map(|style| style.paragraph)
  }

  fn bullet_picture(&self, index: u16) -> Option<String> {
    if index == u16::MAX {
      return None;
    }
    let key = format!("bullet-{index}");
    self.bullet_images.contains_key(&key).then_some(key)
  }

  fn text_levels(
    &self,
    text_type: PptTextType,
    level: u16,
  ) -> impl Iterator<Item = &'a TextMasterStyleLevel> {
    let base_type = match text_type {
      PptTextType::CenterTitle => Some(PptTextType::Title),
      PptTextType::CenterBody | PptTextType::HalfBody | PptTextType::QuarterBody => {
        Some(PptTextType::Body)
      }
      _ => None,
    };
    // An ordinary text box uses the document's Tx_TYPE_OTHER. A second
    // copy in the slide master can still carry a template's bullet and
    // font overrides. PowerPoint only uses that copy as a fallback.
    let style = match (text_type, self.document_text_style) {
      (PptTextType::Other, Some(_)) => None,
      _ => self.master.text_styles.get(&text_type).copied(),
    };
    [
      self.document_text_style,
      base_type.and_then(|kind| self.master.text_styles.get(&kind).copied()),
      style,
    ]
    .into_iter()
    .flatten()
    .flat_map(move |style| {
      style
        .levels
        .iter()
        .enumerate()
        .filter_map(move |(index, properties)| {
          let applies = properties
            .level
            .map_or(index <= usize::from(level), |own| own == level);
          applies.then_some(properties)
        })
    })
  }

  fn text_color(&self, value: u32) -> Option<u32> {
    match value.to_le_bytes()[3] {
      index @ 0..=7 => Some(self.colors[usize::from(index)]),
      0xfe => Some(value),
      _ => None,
    }
  }

  fn shape_rgb(&self, value: u32) -> Option<u32> {
    let [index, _, _, flags] = value.to_le_bytes();
    if flags & 8 != 0 {
      self.colors.get(usize::from(index)).copied()
    } else if flags & 0x11 == 0 {
      Some(value)
    } else {
      None
    }
  }
}

fn text_style(record: &PptRecord) -> Option<&TextMasterStyleAtom> {
  match &record.data {
    PptRecordData::TextMasterStyle(style) => Some(style),
    _ => None,
  }
}

fn colors_for(source: Option<PptLivePersistObject<'_>>, fallback: [u32; 8]) -> Result<[u32; 8]> {
  let Some(source) = source else {
    return Ok(fallback);
  };
  Ok(
    source
      .color_scheme()?
      .map_or(fallback, |scheme| scheme.value.colors),
  )
}

struct PresentationFont {
  family: String,
  character_set: u8,
}

fn presentation_font(record: &PptRecord) -> Option<(u16, PresentationFont)> {
  let PptRecordData::FontEntity(font) = &record.data else {
    return None;
  };
  let end = font
    .face_name
    .iter()
    .position(|&unit| unit == 0)
    .unwrap_or(font.face_name.len());
  let mut family = String::from_utf16_lossy(&font.face_name[..end]);
  // PowerPoint recognizes the standard printer families in old names
  // such as Helvetica_Light-Normal. Other families can contain a literal
  // underscore. Leave the weight and slant to TextCFException.
  if let Some((base, _)) = family.split_once('_')
    && let Some((_, face)) = [
      ("Helvetica", "Arial"),
      ("Arial", "Arial"),
      ("Times", "Times New Roman"),
      ("Times New Roman", "Times New Roman"),
      ("Courier New", "Courier New"),
    ]
    .into_iter()
    .find(|(name, _)| base.eq_ignore_ascii_case(name))
  {
    face.clone_into(&mut family);
  }
  common::resolve_office_art_font(&mut family);
  Some((
    record.header.instance,
    PresentationFont {
      family,
      character_set: font.character_set,
    },
  ))
}

fn background(kind: FillKind) -> BackgroundProperties {
  BackgroundProperties {
    kind: BackgroundKind::Properties {
      fill: FillProperties {
        kind,
        placeholder_color: None,
      },
      shade_to_title: false,
    },
  }
}

fn import_shapes(
  page: &mut SlidePersist,
  source: PptLivePersistObject<'_>,
  context: &mut SlideContext<'_>,
) -> Result<()> {
  let shapes = source.shapes()?;
  // The background record can follow the text boxes that use its fillColor
  // for shadow contrast. Resolve it first unless the master supplies it.
  if context.background_rgb.is_none()
    && let Some(&shape) = shapes.iter().rev().find(|shape| {
      let flags = shape.shape.flags;
      flags.contains(OfficeArtShapeFlags::BACKGROUND)
        && !flags.intersects(OfficeArtShapeFlags::DELETED | OfficeArtShapeFlags::PATRIARCH)
        && !shape.is_nested_group_child()
    })
  {
    let properties = shape_properties(shape);
    context.background_rgb = paint::fill_rgb(&properties, context);
    if let Some(color) = paint::solid_fill(&properties, context) {
      page.background_color = Some(color);
    }
    page.background_properties =
      paint::brush(&properties, context, Point::default(), None).map(background);
  }
  for &shape in &shapes {
    let flags = shape.shape.flags;
    if flags.intersects(
      OfficeArtShapeFlags::PATRIARCH
        | OfficeArtShapeFlags::DELETED
        | OfficeArtShapeFlags::BACKGROUND,
    ) || shape.is_nested_group_child()
    {
      continue;
    }
    let field = if page.is_master
      && let Some(placeholder) = shape.placeholder
    {
      let Some(field) = footer::placeholder(placeholder.placement_id) else {
        continue;
      };
      Some(field)
    } else {
      None
    };
    if let Some(mut shape) = import_shape(
      shape,
      context,
      &metro::Group::default(),
      None,
      &mut page.image_resources,
    )? {
      shape.sub_type = field;
      shape.shape_location = Some(page.shape_location);
      page.shapes.push(shape);
    }
  }
  media::finish_drawing(context.pictures, &shapes);
  Ok(())
}

fn import_shape(
  source: PptLiveShapeRef<'_>,
  context: &SlideContext<'_>,
  parent: &metro::Group,
  table_origin: Option<Point>,
  images: &mut HashMap<String, ImageResource>,
) -> Result<Option<Shape>> {
  if source.shape.flags.contains(OfficeArtShapeFlags::DELETED) {
    return Ok(None);
  }
  let Some(anchor) = source.anchor()? else {
    return Ok(None);
  };
  let flags = source.shape.flags;
  let group = flags.contains(OfficeArtShapeFlags::GROUP);
  let mut properties = shape_properties(source);
  // MS-ODRAW hspMaster selects a shape, not a placeholder ordinal.
  // The fill and line boolean groups have a separate use bit per flag.
  // An authored sibling bit must not hide the master's fFilled/fLine.
  let master = number(&properties, 0x0301).and_then(|id| context.master.shapes.get(&id));
  // A linked text placeholder can retain the old slide's rounded rectangle
  // after applying a new design. Its master owns the text rectangle too.
  let kind = match master {
    Some((kind, _)) if source.outline_text.is_some() => *kind,
    _ => source.shape_type(),
  };
  let inherited = master.map(|(_, properties)| properties);
  if let Some(base) = inherited {
    for (&id, property) in base
      .range(0x0081..=0x008f)
      .chain(base.range(0x0180..=0x01ff))
    {
      properties.entry(id).or_insert_with(|| property.clone());
    }
  }
  let flag = |id, mask| {
    on_off_property(&properties, id, mask)
      .or_else(|| inherited.and_then(|base| on_off_property(base, id, mask)))
  };
  let image = media::blip(&properties, 0x0104, context.pictures);
  let picture_frame =
    image.is_some() || (kind == 75 && number(&properties, 0x0104).is_some_and(|id| id != 0));
  let mut shape = Shape::new(if group {
    ShapeService::Group
  } else if picture_frame {
    ShapeService::GraphicObject
  } else if matches!(kind, 32..=40) {
    ShapeService::Connector
  } else if common::drawingml_preset_geometry::office_art_straight_line(kind) {
    ShapeService::Line
  } else {
    ShapeService::Custom
  });
  shape.id = Some(source.shape_id());
  shape.hyperlink_url = links::shape_link(source.source_record, context.hyperlinks);
  let rotation = number(&properties, 4).unwrap_or_default() as i32;
  (shape.rotation, shape.flip_h, shape.flip_v) =
    common::office_art_geometry::orientation(flags, rotation);
  (shape.position, shape.size) = if picture_frame {
    picture_rectangle(anchor, shape.rotation)
  } else if (!flags.contains(OfficeArtShapeFlags::CHILD)
    || shape.service_name == ShapeService::Connector)
    && (45.0..135.0).contains(&shape.rotation.rem_euclid(180.0))
  {
    // A client anchor preserves its exact center, including half a master
    // unit when just one extent is odd. Group children round before scaling,
    // except connectors which preserve their endpoints.
    let (mut position, mut size) = rectangle(anchor);
    let shift = (size.cx - size.cy) / 2;
    position.x += shift;
    position.y -= shift;
    std::mem::swap(&mut size.cx, &mut size.cy);
    (position, size)
  } else if number(&properties, 0x0180) == Some(6) {
    // The shade-shape bitmap uses the rounded picture edges, including
    // a half-EMU origin, after the client anchor orientation is resolved.
    picture_rectangle(anchor, shape.rotation)
  } else {
    shape_rectangle(anchor, shape.rotation)
  };
  // The OfficeArt trapezoid has its wide edge on top. PowerPoint also
  // insets all four sides of its text frame by the same fraction, unlike
  // the asymmetric rectangle of the DrawingML trapezoid preset.
  let invert_preset = kind == 8;
  if invert_preset {
    shape.flip_v = !shape.flip_v;
    let handle = (number(&properties, 0x0147).unwrap_or(5400) as i32).clamp(0, 10800);
    let inset = (1800. + f64::from(handle) * 0.5) / 21600.;
    let (width, height) = (shape.size.cx as f64, shape.size.cy as f64);
    shape.legacy_text_rectangle = Some(kurbo::Rect::new(
      width * inset,
      height * inset,
      width * (1. - inset),
      height * (1. - inset),
    ));
  }
  if group {
    let coordinate_space = source
      .source_record
      .children()
      .iter()
      .find_map(|record| {
        let PptRecordData::OfficeArt(record) = &record.data else {
          return None;
        };
        if let OfficeArtRecordData::GroupShape(bounds) = record.data {
          Some(bounds)
        } else {
          None
        }
      })
      .unwrap_or(anchor);
    (shape.child_position, shape.child_size) = rectangle(coordinate_space);
    // Some table writers store the last occupied master unit in FSPGR
    // but use exclusive ends for the client and cell anchors. Preserve
    // the shared tile origin when both axes describe an unscaled table.
    if source.is_table()
      && coordinate_space.left == anchor.left
      && coordinate_space.top == anchor.top
      && coordinate_space.right.checked_add(1) == Some(anchor.right)
      && coordinate_space.bottom.checked_add(1) == Some(anchor.bottom)
    {
      shape.child_size = shape.size;
    }
    let origin = source.is_table().then_some(shape.child_position);
    let nested = parent.child(&shape, anchor, coordinate_space);
    for child in source.child_shapes() {
      if let Some(child) = import_shape(child, context, &nested, origin, images)? {
        shape.children.push(child);
      }
    }
    if source.is_table()
      && let Some(table) = table::from_group(source, &properties, &shape)
    {
      shape.set_table_type();
      shape.table_properties = Some(table);
      shape.children.clear();
    }
    return Ok(Some(shape));
  }
  // Keep the preview if the saved object is incomplete or the binary
  // frame has its own live text.
  if kind == 75
    && properties.contains_key(&0x03a9)
    && source.outline_text.is_none()
    && source.text_bodies().is_empty()
    && metro::restore_picture(&properties, &mut shape).is_some()
  {
    return Ok(Some(shape));
  }
  let preset = match kind {
    0 | 75 => Some(a::PresetGeometry {
      preset: a::ShapeTypeValues::Rectangle,
      ..Default::default()
    }),
    _ => common::drawingml_preset_geometry::office_art_preset(
      kind,
      shape.size.cx as f64,
      shape.size.cy as f64,
      |index| number(&properties, 0x0147 + u16::from(index - 1)).map(|value| value as i32),
    ),
  };
  let width = crate::units::emu_to_points(shape.size.cx);
  let height = crate::units::emu_to_points(shape.size.cy);
  let path = if invert_preset {
    // The slant is defined relative to the child's width. Resolve the
    // preset before a nonuniform group transform changes the short side.
    common::drawingml_preset_geometry::paths(preset.as_ref(), 0., 0., width, height)
  } else if kind == 91 {
    let handle = |index| number(&properties, index).map(|n| n as i32);
    Some(vec![common::office_art_geometry::bent_arrow(
      width,
      height,
      handle(0x0147),
      handle(0x0148),
    )])
  } else if matches!(kind, 0 | 19) || preset.is_none() {
    // An unsupported preset can still supply its complete OfficeArt path.
    // PowerPoint uses this for custom group children such as pyramid tiers.
    OfficeArtPathRef::from_properties(|id| properties.get(&id).map(Cow::as_ref))
      .ok()
      .flatten()
      .and_then(|path| common::office_art_geometry::shape_paths(kind, path, width, height))
  } else {
    None
  };
  if let Some(paths) = path {
    shape.legacy_geometry = Some(LegacyGeometry::Paths {
      paths,
      diagram_connector: false,
    });
  } else if let Some(preset) = preset {
    shape.custom_shape_properties.geometry = Some(CustomShapeGeometry::Preset(Box::new(preset)));
  }
  // An OLE object may use a rectangle with a host pictureId (MS-ODRAW
  // §2.3.23.13) but no preview BLIP. Retain the frame for the same
  // localized missing-picture notice as an empty picture fill.
  let ole = flags.contains(OfficeArtShapeFlags::OLE_SHAPE);
  let ole_preview =
    ole && (image.is_some() || number(&properties, 0x010b).is_some_and(|id| id != 0));
  if ole_preview {
    shape.set_ole_object_type();
  }
  if let Some(image) = image {
    media::import_picture(&mut shape, image, &properties);
  } else if ole_preview || picture_frame {
    // A picture frame can reference a Mac PICT without a Windows
    // companion. PowerPoint keeps the frame and paints its error notice.
    shape.set_empty_picture_fill();
  }
  let picture = shape.picture.is_some() || kind == 75;
  // Keep authored OfficeArt paint and master overrides. A separate use
  // bit controls each fallback, even when a sibling flag is present.
  let fill = flag(0x01bf, 0x10);
  let line = flag(0x01ff, 8);
  if flag(0x023f, 2) == Some(true) {
    shape.effect_properties = paint::offset_shadow(&properties, context);
  }
  let saved = metro::shape(&properties);
  if source.is_nested_group_child()
    && table_origin.is_none()
    && shape.effect_properties.is_some()
    && saved
      .as_ref()
      .is_some_and(|saved| saved.shape_style.is_some())
  {
    parent.restore_frame(&mut shape, anchor);
  }
  let saved_paint = saved.as_ref().and_then(metro::unstyled_paint);
  let saved_fill =
    saved_paint.filter(|_| fill.is_none() && properties.range(0x180..0x1bf).next().is_none());
  let saved_line =
    saved_paint.filter(|_| line.is_none() && properties.range(0x1c0..0x1ff).next().is_none());
  let filled = fill.unwrap_or(!picture && !matches!(kind, 0 | 202));
  // MS-ODRAW §2.3.8.38 defaults fLine to true for text boxes and
  // freeforms too. A non-primitive without a path has nothing to stroke.
  let lined = line.unwrap_or(!picture && (kind != 0 || shape.legacy_geometry.is_some()));
  shape.fill_properties = Some(FillProperties {
    // A line or connector can retain a brush from a previous shape. Its
    // open path has no interior, even when fFilled is explicitly set.
    kind: if matches!(kind, 20 | 32..=40) {
      FillKind::None
    } else if let Some(saved) = saved_fill {
      saved
        .shape_properties_choice2
        .as_ref()
        .map_or(FillKind::None, |fill| {
          FillProperties::from_pml_shape_fill(fill).kind
        })
    } else if filled && number(&properties, 0x0180) == Some(9) {
      FillKind::SlideBackground
    } else if !filled {
      FillKind::None
    } else {
      paint::brush(&properties, context, shape.position, table_origin)
        .unwrap_or_else(|| FillKind::Solid(paint::solid_fill(&properties, context)))
    },
    placeholder_color: None,
  });
  shape.line_properties = Some(
    saved_line
      .and_then(|saved| {
        saved
          .outline
          .as_deref()
          .and_then(LineProperties::from_dml_outline)
      })
      .unwrap_or_else(|| LineProperties {
        fill: if !lined || saved_line.is_some() {
          LineFill::None
        } else if number(&properties, 0x01c4) == Some(1)
          && let Some(pattern) = paint::line_pattern(&properties, context)
        {
          LineFill::ResolvedPattern(Box::new(pattern))
        } else {
          LineFill::Solid(paint::solid_line(&properties, context))
        },
        width_emu: number(&properties, 0x01cb).map(i64::from),
        placeholder_color: None,
        source_outline: paint::outline(&properties),
      }),
  );
  let saved_body = saved.as_ref().and_then(|saved| saved.text_body.as_deref());
  let text_background = shape
    .fill_properties
    .as_ref()
    .filter(|fill| matches!(fill.kind, FillKind::Solid(Some(_))))
    .and_then(|_| paint::fill_rgb(&properties, context))
    .or(context.background_rgb)
    .unwrap_or(context.colors[0]);
  shape.text_body = import_text(
    source,
    &properties,
    context,
    saved_body,
    text_background,
    table_origin.is_some(),
    invert_preset,
  );
  if kind == 136 && shape.text_body.is_none() {
    word_art::import(&mut shape, &properties, context, images);
  } else if shape.scene3d.is_none()
    && let Some((scene, surface)) = paint::shape_extrusion(&properties, context)
  {
    shape.scene3d = Some(scene);
    shape.shape3d = Some(surface);
    // PowerPoint drops the shape pen when converting a filled OfficeArt
    // solid. The bevel and the wall inherit the face color.
    if filled && let Some(line) = shape.line_properties.as_mut() {
      line.fill = LineFill::None;
      line.source_outline = None;
    }
  }
  Ok(Some(shape))
}

fn master_frame(anchor: OfficeArtRect, rotation: f64) -> [i64; 4] {
  // An OfficeArt anchor already includes the nearest quarter turn.
  // PowerPoint recenters in integer master units before group scaling.
  let width = (i64::from(anchor.right) - i64::from(anchor.left)).max(0);
  let height = (i64::from(anchor.bottom) - i64::from(anchor.top)).max(0);
  if !(45.0..135.0).contains(&rotation.rem_euclid(180.0)) {
    return [i64::from(anchor.left), i64::from(anchor.top), width, height];
  }
  // PowerPoint rounds the two half-extents separately. Swapping the
  // axes must negate the displacement even when just one extent is odd.
  let shift = (width + 1) / 2 - (height + 1) / 2;
  let left = i64::from(anchor.left) + shift;
  let top = i64::from(anchor.top) - shift;
  [left, top, height, width]
}

fn rectangle(anchor: OfficeArtRect) -> (Point, Size) {
  shape_rectangle(anchor, 0.)
}

fn shape_rectangle(anchor: OfficeArtRect, rotation: f64) -> (Point, Size) {
  let [x, y, cx, cy] = master_frame(anchor, rotation).map(master_to_emu);
  (Point { x, y }, Size { cx, cy })
}

fn picture_rectangle(anchor: OfficeArtRect, rotation: f64) -> (Point, Size) {
  // Picture placement rounds each edge independently. An odd master unit
  // is exactly half an EMU from either integer, even off the page.
  let [left, top, width, height] = master_frame(anchor, rotation);
  let edge = |v: i64| master_to_emu(v) + v % 2;
  let x = edge(left);
  let y = edge(top);
  (
    Point { x, y },
    Size {
      cx: edge(left + width) - x,
      cy: edge(top + height) - y,
    },
  )
}

fn master_to_emu(value: i64) -> i64 {
  // MS-PPT master units are 1/576 inch.
  value * 3175 / 2
}

fn raw_properties(source: PptLiveShapeRef<'_>) -> impl Iterator<Item = &OfficeArtProperty> {
  source
    .source_record
    .children()
    .iter()
    .filter_map(|child| {
      if let PptRecordData::OfficeArt(record) = &child.data
        && let OfficeArtRecordData::PropertyTable(table) = &record.data
      {
        Some(&table.properties)
      } else {
        None
      }
    })
    .flatten()
}

fn shape_properties(source: PptLiveShapeRef<'_>) -> PropertyMap<'_> {
  let mut properties = PropertyMap::new();
  for property in raw_properties(source) {
    let id = property.property_id;
    // An OfficeArt boolean group can be split across FOPT tables.
    // For example the tertiary fill flags can set the anchor without
    // overriding fFilled from the primary table.
    if id & 0x3f == 0x3f
      && let OfficeArtPropertyValue::Simple(value) = property.value
      && let Some(previous) = properties.get_mut(&id)
      && let OfficeArtPropertyValue::Simple(old) = previous.value
    {
      let mask = value >> 16;
      previous.to_mut().value =
        OfficeArtPropertyValue::Simple((old & !mask) | (value & (0xffff_0000 | mask)));
    } else {
      properties.insert(id, Cow::Borrowed(property));
    }
  }
  properties
}

fn number(properties: &PropertyMap<'_>, id: u16) -> Option<u32> {
  let OfficeArtPropertyValue::Simple(value) = properties.get(&id)?.value else {
    return None;
  };
  Some(value)
}

fn on_off_property(properties: &PropertyMap<'_>, id: u16, mask: u32) -> Option<bool> {
  let value = number(properties, id)?;
  (value & (mask << 16) != 0).then_some(value & mask != 0)
}

fn rgb_hex(value: u32) -> Color {
  Color::RgbHex(RgbHexColor {
    value: rgb_string(value),
    transformations: Vec::new(),
  })
}

fn rgb_string(value: u32) -> String {
  let [r, g, b, _] = value.to_le_bytes();
  format!("{r:02X}{g:02X}{b:02X}")
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn picture_rounds_each_edge_away_from_zero_at_half_an_emu() {
    let (origin, extent) = picture_rectangle(
      OfficeArtRect {
        left: 213,
        top: -101,
        right: 1848,
        bottom: 1534,
      },
      0.,
    );
    assert_eq!((origin.x, origin.y), (338138, -160338));
    assert_eq!((extent.cx, extent.cy), (2595562, 2595563));
  }

  #[test]
  fn rotated_child_keeps_the_binary_anchor_center_before_group_scaling() {
    let anchor = OfficeArtRect {
      left: 4059,
      top: 2035,
      right: 4136,
      bottom: 2155,
    };
    let (position, size) = shape_rectangle(anchor, 90.0);
    assert_eq!(position.x, master_to_emu(4038));
    assert_eq!(position.y, master_to_emu(2056));
    assert_eq!(size.cx, master_to_emu(120));
    assert_eq!(size.cy, master_to_emu(77));
    assert_eq!(shape_rectangle(anchor, 135.0), rectangle(anchor));
    assert_eq!(shape_rectangle(anchor, -90.0), (position, size));
    let swapped = OfficeArtRect {
      right: anchor.left + 120,
      bottom: anchor.top + 77,
      ..anchor
    };
    let (position, _) = shape_rectangle(swapped, 46.);
    assert_eq!(position.x, master_to_emu(4080));
    assert_eq!(position.y, master_to_emu(2014));
    let wide = OfficeArtRect {
      left: 48,
      top: 111,
      right: 5557,
      bottom: 149,
    };
    let (position, _) = shape_rectangle(wide, -90.);
    assert_eq!(position.x, master_to_emu(2784));
    assert_eq!(position.y, master_to_emu(-2625));
  }
}
