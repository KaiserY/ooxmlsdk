mod character_spacing;
mod chart_user_shapes;
mod diagram_scene;
mod emoji;
mod mixed_vertical_text;
mod picture_text;
mod shape_backdrop;
mod shape_effect_cache;
mod shape_solid;
use shape_effect_cache::LeafEffectCache;
mod stacked_text;
mod static_text;
mod table_borders;
mod text_on_path;
mod underline;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use crate::common::drawingml_geometry::{
  group_child_affine, transform_commands, transform_point, transform_rect_bounds, transform_vector,
};
use crate::common::drawingml_gradient::{gradient_geometry, linear_gradient_line};
use crate::common::drawingml_image_crop::transform_image_data_to_png;
use crate::common::drawingml_image_effects::{
  ColorChangeEffect, ImageEffect, ImageEffectColorResolver, ResolvedEffectColor,
};
use crate::common::drawingml_text_warp::{self, TextWarpLine};
use crate::common::{self, DebugProperty, DebugRecord, DebugShape, DebugValue, Point, Rect, Size};
use crate::common::{
  drawingml_custom_geometry as custom_geometry, drawingml_preset_geometry as preset_geometry,
};
use crate::docx::{DrawingmlMathLayout, drawingml_math_layout};
use crate::field_datetime;
use crate::fonts::powerpoint_default_complex_font;
use crate::localization::OfficeLocaleContext;
use crate::model::{
  BorderStyle, DrawingmlTextEffectAnchor, DrawingmlTextEffectBounds, ImageCrop, ImageItem,
  LineItem, LineItemKind, LinkAreaItem, PageItem, PageSetup, PdfTextSegmentation, RectItem,
  RgbColor, RgbColor as LayoutRgbColor, TextItem, TextStyle, common_page_setup, common_point,
  common_rect, common_rgb, common_stroke_from_border, common_text_style,
  drawingml_kerning_minimum_size_pt,
};
use crate::options::{FieldUpdateDateTime, LayoutOptions};
use crate::render::chart as shared_chart;
use crate::render::diagram as shared_diagram;
use crate::render::symbol as shared_symbol;
use crate::text_layout::{StyledTextSpan, break_text_lines_with_indent};
use crate::text_metrics::{PowerPointAdvanceGrid, TextMetrics};
use crate::units;
use bytes::Bytes;
use icu_segmenter::GraphemeClusterSegmenter;
use image::codecs::png::PngEncoder;
use image::{ColorType, GenericImageView, ImageEncoder};
use kurbo::{Affine, Rect as KurboRect};
use ooxmlsdk::schemas::schemas_microsoft_com_office_drawing_2008_diagram as dsp;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart as c;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_diagram as dgm;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk::schemas::schemas_openxmlformats_org_presentationml_2006_main as p;
use ooxmlsdk::units as sdk_units;
use ooxmlsdk::units::DrawingmlPercentageValue;
use ooxmlsdk_fonts::TextScript;
use unicode_bidi::{BidiClass, BidiInfo, Level, bidi_class};
use unicode_script::{Script, UnicodeScript};

use super::chart::{
  CartesianChartGroupDecorationStyle, ChartFrame, ChartLayoutProfile, ChartTitleParagraphStyle,
  ChartTitleRichStyle, ClusteredColumnStyle, RadialChartStyle, lower_chart_area,
  lower_clustered_column_chart, lower_radial_chart_with_overlays,
};
use super::drawingml::color::{
  Color, ColorTransformation, ColorTransformationKind, ResolvedColor, RgbPercentColor, SchemeColor,
};
use super::drawingml::fill::{FillKind, FillProperties};
use super::drawingml::line::{LineFill, LineProperties, ToOutline};
use super::drawingml::shape::{
  CustomShapeGeometry, FontStyleReference, GraphicDataKind, GraphicDataRecord, LegacyGeometry,
  Shape, ShapeService,
};
use super::drawingml::table::{
  TableCell, TableCellBorders, TableProperties, TableStyle, TableStylePart,
  TableStyleTextProperties, predefined_table_style,
};
pub(super) use super::drawingml::text_body::{ParagraphLineSpacing, paragraph_line_spacing};
use super::drawingml::text_body::{
  TextAutoFit, TextBody, TextBodyDisplayProperties, TextParagraph, TextRun, TextRunKind,
  has_noninherited_body_properties,
};
use super::drawingml::text_list_style::{
  TextListLevelParagraphProperties, TextListParagraphStyle, TextListParagraphStyleRef,
  TextListStyle,
};
use super::drawingml::theme::{ThemeColorScheme, ThemeFontScheme, ThemeFormatScheme};
use super::gradient::{
  powerpoint_fixed_output_linear_gradient_interpolation, powerpoint_gradient_interpolation,
};
use super::import::{PowerPointImport, ThemeFragmentRecord};
use super::shadow::{
  ShadowFrame, ShadowShape, glow_image_item, inner_shadow_image_item, outer_shadow_image_item,
  reflection_mask_image_item, shadow_alignment, soft_edge_mask_image_item,
};
use super::slide::{BackgroundKind, ChartResource, ImageResource, SlidePersist};
use super::{
  PptxBulletParagraphSummary, PptxDrawShapeSummary, PptxLayoutSummary,
  PptxSmartArtTextShapeSummary, PptxTextShapeSummary,
};

const DEFAULT_TEXT_FONT_SIZE_PT: f32 = 18.0;
const MINIMUM_TEXT_FONT_SIZE_PT: f32 = 1.0;
const DEFAULT_TEXT_LINE_HEIGHT_SCALE: f32 = 1.2;
#[derive(Clone, Copy, Debug)]
struct PptxFixedOutputProfile {
  raster_dpi: f32,
  forbids_transparency: bool,
}

impl PptxFixedOutputProfile {
  fn from_layout_options(options: &LayoutOptions) -> Self {
    Self {
      raster_dpi: options
        .fixed_output_raster_dpi
        .filter(|dpi| *dpi > 0)
        .unwrap_or(units::OFFICE_FIXED_OUTPUT_RASTER_DPI as u32) as f32,
      forbids_transparency: options.fixed_output_forbids_transparency,
    }
  }

  fn pixels_per_point(self) -> f32 {
    self.raster_dpi / units::POINTS_PER_INCH
  }

  fn simple_shape_glow_pixels_per_point(self, radius_pt: f32) -> f32 {
    // Office selects the shape-glow raster tier against a 200-DPI reference
    // surface, independently of whether the final fixed-output intent is
    // Print (200 DPI) or Screen (96 DPI). Exact-config interpolation places
    // the tier edges at 5.76 and 11.52pt: each tier keeps the authored radius
    // at or below 16 reference pixels. The selected divisor is then applied
    // to the configured output density (11pt => 100/48 DPI respectively).
    common::drawingml_shape_raster::office_simple_glow_pixels_per_point(self.raster_dpi, radius_pt)
  }

  fn simple_shape_shadow_pixels_per_point(self, public_radius_px: f32) -> f32 {
    // PowerPoint's fixed-output shadow uses the shared balanced-blur tiers,
    // not the separate, twice-as-wide simple-glow tier. Both orientations
    // and pen widths retain exact 36576/73152 EMU in the preceding tier.
    self.pixels_per_point()
      / common::drawingml_image_effects::direct2d_balanced_blur_prescale_divisor(public_radius_px)
        as f32
  }
}

impl Default for PptxFixedOutputProfile {
  fn default() -> Self {
    Self {
      raster_dpi: units::OFFICE_FIXED_OUTPUT_RASTER_DPI,
      forbids_transparency: false,
    }
  }
}

// Microsoft Office fixed-output evidence:
// - smartart-missing-bullet.pptx scales the synthesized 22.5 pt indent with
//   the SmartArt font scale;
// - smartart-autofit-sync.pptx stops that spacing scale at 20% while its font
//   continues shrinking.
const POWERPOINT_SMARTART_MINIMUM_AUTOFIT_SPACING_SCALE: f32 = 0.2;
// The explicitly sized C branch in smartart-autofit-sync.pptx disables font
// autofit, but Office still emits the tx-generated 22.5 pt hanging indent at
// 40% (9 pt). This is separate from document-authored paragraph indentation.
const POWERPOINT_SMARTART_EXPLICIT_FONT_SPACING_SCALE: f32 = 0.4;

pub(super) fn lower_to_layout_document(
  presentation: &super::PresentationLayout<'_>,
  include: impl Fn(usize) -> bool,
) -> common::LayoutDocument<'static> {
  let import = &presentation.import;
  let options = presentation.options;
  let locales = OfficeLocaleContext::new(
    options.ui_language.as_deref(),
    options.format_locale.as_deref(),
    options.default_document_language.as_deref(),
  );
  let fixed_output = PptxFixedOutputProfile::from_layout_options(options);
  let cache = PptxDisplayCache::default();
  let mut pages: Vec<_> = presentation
    .slides()
    .enumerate()
    .map(|(output_index, (page_index, slide))| {
      if !include(output_index) {
        return common_display_page(slide.size.to_page_setup(), Vec::new());
      }
      let mut items = Vec::new();
      if let Some(background) = resolved_slide_background(import, slide) {
        lower_page_background(
          import,
          slide,
          &background,
          &locales,
          fixed_output,
          &mut items,
        );
      }
      let body = lower_slide_items_with_summary(
        import,
        slide,
        page_index,
        &locales,
        fixed_output,
        &cache,
        None,
      );
      items.extend(body.into_iter().map(common_display_item));
      common_display_page(slide.size.to_page_setup(), items)
    })
    .collect();
  if pages.is_empty() {
    pages.push(common_display_page(PageSetup::default(), Vec::new()));
  }
  common::LayoutDocument {
    engine_kind: common::LayoutEngineKind::Pptx,
    options: common::LayoutOptions {
      collect_debug: options.diagnostics.collect_debug_records,
      approximate_unsupported: false,
      preserve_source_links: options.diagnostics.preserve_source_links,
    },
    pages,
    ..Default::default()
  }
}

fn common_display_page(
  setup: PageSetup,
  items: Vec<common::DisplayItem<'static>>,
) -> common::DisplayPage<'static> {
  let common_setup = common_page_setup(setup);
  common::DisplayPage {
    section_index: 0,
    section_page_index: 0,
    bounds: common_rect(0.0, 0.0, setup.width_pt, setup.height_pt),
    background: setup
      .background
      .map(|color| common::Fill::Solid(common_rgb(color, 1.0))),
    setup: common_setup,
    items,
    ..Default::default()
  }
}

fn common_display_item(item: PageItem) -> common::DisplayItem<'static> {
  match item {
    PageItem::Text(item) => common::DisplayItem::Text(Box::new(common_text_run(item))),
    PageItem::Image(item) => common::DisplayItem::Image(common_image_item(item)),
    PageItem::Group {
      mask,
      clip,
      transform,
      blend_mode,
      opacity,
      items,
    } => common::DisplayItem::Group(common::CompositingGroup {
      // A clip-only wrapper paints its children in the page stream. Office
      // uses this for chart drawing text and for clipped shape effects.
      flatten_identity: clip.is_some() && mask.is_none(),
      mask: mask.map(common_image_item),
      clip,
      transform,
      blend_mode,
      opacity,
      inherit_text_line_owner: true,
      items: items.into_iter().map(common_display_item).collect(),
    }),
    PageItem::LinkArea(item) => common::DisplayItem::LinkArea(common::LinkArea {
      bounds: common_rect(item.x_pt, item.y_pt, item.width_pt, item.height_pt),
      target: Cow::Owned(item.hyperlink_url),
    }),
    PageItem::Path(item) => common::DisplayItem::Path(item),
    PageItem::Rect(item) => common::DisplayItem::Rect(common_rect_item(item)),
    PageItem::Line(item) => common::DisplayItem::Line(common_line_item(item)),
  }
}

fn common_text_run(item: TextItem) -> common::TextRun<'static> {
  let color = common_rgb(item.style.color, item.style.opacity);
  common::TextRun {
    text: Cow::Owned(item.text),
    origin: common_point(item.x_pt, item.y_pt),
    line_height: common::Pt(item.line_height_pt),
    wordprocessing_line_metrics: None,
    origin_is_baseline: false,
    line_metrics_participant: true,
    paint_clip: item.paint_clip,
    page_culling_bounds: item.page_culling_bounds,
    style: common_text_style(*item.style),
    font_id: None,
    color,
    rotation_center: item.rotation_center_pt.map(|(x, y)| common_point(x, y)),
    hyperlink_url: item.hyperlink_url.map(Cow::Owned),
    dynamic_field: None,
    form_widget_id: item.form_widget_id,
    paragraph_bidi: item.paragraph_bidi,
    word_spacing_pt: 0.0,
    preserve_text_portion: item.preserve_text_portion,
    decoration_span_start_x: None,
    pdf_text_segmentation: match item.pdf_text_segmentation {
      PdfTextSegmentation::Line => common::PdfTextSegmentation::Line,
      PdfTextSegmentation::WordLine => common::PdfTextSegmentation::WordLine,
      PdfTextSegmentation::Portion => common::PdfTextSegmentation::Portion,
    },
    source: (!item.source_path.is_empty()).then_some(common::DisplaySource {
      engine: common::LayoutEngineKind::Pptx,
      path: item.source_path,
      relationship_id: None,
    }),
  }
}

fn common_image_item(item: ImageItem) -> common::ImageItem<'static> {
  let semantic_metafile_text = supports_semantic_metafile_text(
    item.content_type.as_deref(),
    item.metafile_semantic_text_includes_raster_backdrop,
  );
  let profile = if item.metafile_fixed_output_profile == common::MetafileFixedOutputProfile::Default
    && emfsdk::wmf::looks_like_wmf(&item.data)
  {
    common::MetafileFixedOutputProfile::PowerPointWmfPicture
  } else {
    item.metafile_fixed_output_profile
  };
  common::ImageItem {
    bounds: common_rect(item.x_pt, item.y_pt, item.width_pt, item.height_pt),
    crop: Some(common::ImageCrop {
      left: item.crop.left,
      top: item.crop.top,
      right: item.crop.right,
      bottom: item.crop.bottom,
    }),
    clip_path: item.clip_path,
    rotation_degrees: item.rotation_deg,
    flip_horizontal: item.flip_horizontal,
    flip_vertical: item.flip_vertical,
    content_type: item
      .content_type
      .map(Cow::Owned)
      .unwrap_or(Cow::Borrowed("application/octet-stream")),
    bytes: item.data,
    blip_compression_state: item.blip_compression_state,
    metafile_monochrome_dib_palette_override: item.metafile_monochrome_dib_palette_override,
    metafile_background_color: item.metafile_background_color,
    metafile_external_header: item.metafile_external_header,
    metafile_fixed_output_profile: profile,
    relationship_id: None,
    alt_text: item.alt_text.map(Cow::Owned),
    hyperlink_url: item.hyperlink_url.map(Cow::Owned),
    semantic_metafile_text,
    metafile_semantic_text_includes_raster_backdrop: item
      .metafile_semantic_text_includes_raster_backdrop,
    signature_line: None,
    metafile_native_size: false,
    floating: item.floating,
    behind_text: item.behind_text,
  }
}

fn supports_semantic_metafile_text(
  content_type: Option<&str>,
  metafile_semantic_text_includes_raster_backdrop: bool,
) -> bool {
  let Some(content_type) = content_type else {
    return false;
  };
  match content_type.to_ascii_lowercase().as_str() {
    "image/emf" | "image/x-emf" | "application/emf" | "application/x-emf" => true,
    // ActiveX thumbnails can retain PDF text over a raster backdrop. The PDF
    // writer separately recognizes pictures with a complete native text
    // drawing from their host profile and WMF records.
    "image/wmf" | "image/x-wmf" | "application/wmf" | "application/x-wmf" => {
      metafile_semantic_text_includes_raster_backdrop
    }
    _ => false,
  }
}

fn common_rect_item(item: RectItem) -> common::RectItem<'static> {
  common::RectItem {
    bounds: common_rect(item.x_pt, item.y_pt, item.width_pt, item.height_pt),
    fill: item
      .fill_color
      .map(|color| common::Fill::Solid(common_rgb(color, item.fill_opacity)))
      .unwrap_or(common::Fill::None),
    stroke: item
      .stroke
      .map(|stroke| common_stroke_from_border(stroke, item.stroke_opacity)),
  }
}

fn common_line_item(item: LineItem) -> common::LineItem<'static> {
  common::LineItem {
    start: common_point(item.x1_pt, item.y1_pt),
    end: common_point(item.x2_pt, item.y2_pt),
    stroke: common::Stroke {
      width: common::Pt(item.width_pt),
      color: common_rgb(item.color, 1.0),
      dash: None,
      source_style_id: None,
      ..Default::default()
    },
    kind: match item.kind {
      LineItemKind::Stroke => common::LineKind::Stroke,
    },
  }
}

pub(crate) fn inspect_layout_summary(import: &PowerPointImport) -> PptxLayoutSummary {
  let mut summary = PptxLayoutSummary {
    is_endless: import.is_endless,
    is_automatic: import.is_automatic,
    first_page_name: import.first_page_name.clone(),
    custom_show_name: import.custom_show_name.clone(),
    embed_true_type_fonts: import.embed_true_type_fonts,
    save_subset_fonts: import.save_subset_fonts,
    embedded_font_typefaces: import.embedded_font_typefaces.clone(),
    notes_page_shape_counts: import
      .notes_pages
      .iter()
      .map(notes_page_shape_count)
      .collect(),
    draw_page_shape_counts: import
      .draw_pages
      .iter()
      .map(draw_page_shape_count)
      .collect(),
    ..PptxLayoutSummary::default()
  };
  collect_draw_shape_summaries(import, &mut summary);
  collect_master_text_shapes(import, &mut summary);
  let locales = OfficeLocaleContext::default();
  let cache = PptxDisplayCache::default();
  for (page_index, slide) in import.draw_pages.iter().enumerate() {
    let _ = lower_slide_items_with_summary(
      import,
      slide,
      page_index,
      &locales,
      PptxFixedOutputProfile::default(),
      &cache,
      Some(&mut summary),
    );
  }
  summary
}

pub(crate) fn debug_records(import: &PowerPointImport) -> Vec<DebugRecord<'static>> {
  let summary = inspect_layout_summary(import);
  let mut records = Vec::new();
  if let Some(first_page_name) = summary.first_page_name {
    records.push(debug_shape(
      0,
      Vec::new(),
      "pptx_first_page",
      Rect::default(),
      vec![debug_text("name", first_page_name)],
    ));
  }
  for (page_index, count) in summary.notes_page_shape_counts.into_iter().enumerate() {
    for shape_index in 0..count {
      records.push(debug_shape(
        page_index,
        vec![shape_index],
        "pptx_notes_shape",
        Rect::default(),
        Vec::new(),
      ));
    }
  }
  for shape in summary.draw_shapes {
    records.push(debug_record_from_draw_shape(shape));
  }
  for shape in summary.master_text_shapes {
    records.push(debug_shape(
      shape.master_page_index,
      vec![shape.shape_index],
      "pptx_master_text_shape",
      Rect::default(),
      vec![debug_text("text", shape.text)],
    ));
  }
  for shape in summary.smartart_text_shapes {
    records.push(debug_shape(
      shape.page_index,
      Vec::new(),
      "pptx_smartart_text_shape",
      rect_100mm(
        shape.text_anchor_left_100mm,
        shape.text_anchor_top_100mm,
        shape.text_anchor_right_100mm,
        shape.text_anchor_bottom_100mm,
      ),
      vec![
        debug_text("text", shape.text),
        debug_i32("text_left_distance_100mm", shape.text_left_distance_100mm),
        debug_i32("text_upper_distance_100mm", shape.text_upper_distance_100mm),
        debug_i32("text_anchor_left_100mm", shape.text_anchor_left_100mm),
        debug_i32("text_anchor_top_100mm", shape.text_anchor_top_100mm),
        debug_i32("text_anchor_right_100mm", shape.text_anchor_right_100mm),
        debug_i32("text_anchor_bottom_100mm", shape.text_anchor_bottom_100mm),
      ],
    ));
  }
  for paragraph in summary.bullet_paragraphs {
    let mut metadata = vec![
      debug_i32("paragraph_index", paragraph.paragraph_index as i32),
      debug_text("text", paragraph.text),
    ];
    if let Some(character) = paragraph.character {
      metadata.push(debug_text("character", character));
    }
    if let Some(font) = paragraph.font {
      metadata.push(debug_text("font", font));
    }
    metadata.push(debug_i32("left_margin_100mm", paragraph.left_margin_100mm));
    metadata.push(debug_i32("indent_100mm", paragraph.indent_100mm));
    if let Some(width) = paragraph.graphic_width_100mm {
      metadata.push(debug_i32("graphic_width_100mm", width));
    }
    if let Some(height) = paragraph.graphic_height_100mm {
      metadata.push(debug_i32("graphic_height_100mm", height));
    }
    records.push(debug_shape(
      paragraph.page_index,
      Vec::new(),
      "pptx_bullet_paragraph",
      Rect::default(),
      metadata,
    ));
  }
  records
}

fn debug_record_from_draw_shape(shape: PptxDrawShapeSummary) -> DebugRecord<'static> {
  let mut metadata = vec![
    debug_text("service_name", shape.service_name),
    debug_text("text", shape.text),
    debug_i32("left_100mm", shape.left_100mm),
    debug_i32("top_100mm", shape.top_100mm),
    debug_i32("right_100mm", shape.right_100mm),
    debug_i32("bottom_100mm", shape.bottom_100mm),
    debug_i32("width_100mm", shape.width_100mm),
    debug_i32("height_100mm", shape.height_100mm),
    debug_text("fill_style", shape.fill_style),
    debug_bool(
      "fill_uses_slide_background",
      shape.fill_uses_slide_background,
    ),
  ];
  if let Some(geometry) = shape.geometry {
    metadata.push(debug_text("geometry", geometry));
  }
  if let Some(gradient_style) = shape.gradient_style {
    metadata.push(debug_text("gradient_style", gradient_style));
  }
  if let Some(gradient_angle) = shape.gradient_angle {
    metadata.push(debug_i32("gradient_angle", i32::from(gradient_angle)));
  }
  if let Some(value) = shape.text_left_distance_100mm {
    metadata.push(debug_i32("text_left_distance_100mm", value));
  }
  if let Some(value) = shape.text_upper_distance_100mm {
    metadata.push(debug_i32("text_upper_distance_100mm", value));
  }
  if let Some(value) = shape.text_right_distance_100mm {
    metadata.push(debug_i32("text_right_distance_100mm", value));
  }
  if let Some(value) = shape.text_lower_distance_100mm {
    metadata.push(debug_i32("text_lower_distance_100mm", value));
  }
  debug_shape(
    shape.page_index,
    shape.shape_path,
    "pptx_draw_shape",
    rect_100mm(
      shape.left_100mm,
      shape.top_100mm,
      shape.right_100mm,
      shape.bottom_100mm,
    ),
    metadata,
  )
}

fn debug_shape(
  page_index: usize,
  path: Vec<usize>,
  kind: &'static str,
  bounds: Rect,
  metadata: Vec<DebugProperty<'static>>,
) -> DebugRecord<'static> {
  DebugRecord::Shape(DebugShape {
    page_index,
    path,
    kind: kind.into(),
    bounds,
    metadata,
  })
}

fn debug_bool(name: &'static str, value: bool) -> DebugProperty<'static> {
  DebugProperty {
    name: name.into(),
    value: DebugValue::Bool(value),
  }
}

fn debug_i32(name: &'static str, value: i32) -> DebugProperty<'static> {
  DebugProperty {
    name: name.into(),
    value: DebugValue::Integer(i64::from(value)),
  }
}

fn debug_text(name: &'static str, value: String) -> DebugProperty<'static> {
  DebugProperty {
    name: name.into(),
    value: DebugValue::Text(value.into()),
  }
}

fn rect_100mm(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
  Rect {
    origin: Point {
      x: crate::common::Pt(points_from_100mm(left)),
      y: crate::common::Pt(points_from_100mm(top)),
    },
    size: Size {
      width: crate::common::Pt(points_from_100mm(right - left)),
      height: crate::common::Pt(points_from_100mm(bottom - top)),
    },
  }
}

fn points_from_100mm(value: i32) -> f32 {
  value as f32 * 72.0 / 2540.0
}

fn notes_page_shape_count(slide: &SlidePersist) -> usize {
  slide.shapes.iter().map(notes_shape_count).sum()
}

fn draw_page_shape_count(slide: &SlidePersist) -> usize {
  slide
    .shapes
    .iter()
    .filter(|shape| shape.shape_location == Some(super::slide::ShapeLocation::Slide))
    .count()
}

fn collect_draw_shape_summaries(import: &PowerPointImport, summary: &mut PptxLayoutSummary) {
  for (page_index, slide) in import.draw_pages.iter().enumerate() {
    for (shape_index, shape) in slide.shapes.iter().enumerate() {
      if shape.shape_location != Some(super::slide::ShapeLocation::Slide) {
        continue;
      }
      collect_shape_summary(
        summary,
        page_index,
        shape,
        GroupPlacement::default(),
        vec![shape_index],
      );
    }
  }
}

fn collect_shape_summary(
  summary: &mut PptxLayoutSummary,
  page_index: usize,
  shape: &Shape,
  transform: GroupPlacement,
  shape_path: Vec<usize>,
) {
  if shape.hidden
    || shape.hidden_master_shape
    || shape.referenced
    || is_uninstantiated_placeholder(shape)
  {
    return;
  }

  let offset = transform.shape_offset(shape);
  let x_pt = offset.x_pt(shape.position.x);
  let y_pt = offset.y_pt(shape.position.y);
  let width_pt = offset.width_pt(shape.size.cx);
  let height_pt = offset.height_pt(shape.size.cy);
  let visible_rotation = transform.angle(f64::from(shape_visual_rotation_degrees(shape))) as f32;
  let (geo_x_pt, geo_y_pt) =
    rotated_shape_geo_top_left(x_pt, y_pt, width_pt, height_pt, visible_rotation);
  summary
    .draw_shapes
    .push(draw_shape_summary_from_parts(DrawShapeSummaryParts {
      page_index,
      shape_path: shape_path.clone(),
      service_name: format!("{:?}", shape.service_name),
      geometry: shape_geometry_name(shape.custom_shape_properties.geometry.as_ref()),
      text: shape_text(shape.text_body.as_ref()),
      frame: TextFrame {
        x_pt: geo_x_pt,
        y_pt: geo_y_pt,
        width_pt,
        height_pt,
      },
      fill: shape.actual_fill_properties.as_ref(),
      rotation_deg: visible_rotation,
      flip_h: transform.flip_h ^ shape.flip_h,
      flip_v: transform.flip_v ^ shape.flip_v,
      text_distances: shape.text_body.as_ref().map(|text_body| {
        let frame = text_body_frame(x_pt, y_pt, width_pt, height_pt, text_body);
        text_distances_from_frame(x_pt, y_pt, width_pt, height_pt, frame)
      }),
    }));

  if !shape.children.is_empty() {
    let child_transform = transform.child(shape);
    for (child_index, child) in shape.children.iter().enumerate() {
      let mut child_path = shape_path.clone();
      child_path.push(child_index);
      collect_shape_summary(summary, page_index, child, child_transform, child_path);
    }
  }
}

fn notes_shape_count(shape: &Shape) -> usize {
  let own = usize::from(shape.shape_location == Some(super::slide::ShapeLocation::Slide));
  own + shape.children.iter().map(notes_shape_count).sum::<usize>()
}

fn collect_master_text_shapes(import: &PowerPointImport, summary: &mut PptxLayoutSummary) {
  for (master_page_index, master) in import.master_pages.iter().enumerate() {
    let mut shape_index = 0;
    collect_text_shapes_from_shape_list(
      master_page_index,
      &master.shapes,
      &mut shape_index,
      &mut summary.master_text_shapes,
    );
  }
}

fn collect_text_shapes_from_shape_list(
  master_page_index: usize,
  shapes: &[Shape],
  shape_index: &mut usize,
  summary: &mut Vec<PptxTextShapeSummary>,
) {
  for shape in shapes {
    if let Some(text_body) = &shape.text_body {
      let text = text_body_plain_text(text_body);
      if !text.trim().is_empty() {
        summary.push(PptxTextShapeSummary {
          master_page_index,
          shape_index: *shape_index,
          text,
        });
      }
    }
    *shape_index += 1;
    collect_text_shapes_from_shape_list(master_page_index, &shape.children, shape_index, summary);
  }
}

fn lower_slide_items_with_summary(
  import: &PowerPointImport,
  slide: &SlidePersist,
  page_index: usize,
  locales: &OfficeLocaleContext,
  fixed_output: PptxFixedOutputProfile,
  cache: &PptxDisplayCache,
  summary: Option<&mut PptxLayoutSummary>,
) -> Vec<PageItem> {
  let mut items = Vec::new();
  let _has_structured_comment_identity = slide.comments.iter().any(|comment| comment.has_payload())
    || slide
      .comment_authors
      .iter()
      .any(|author| author.has_payload());
  lower_shapes(
    PptxLoweringContext {
      import,
      slide,
      page_index,
      locales,
      inherited_scene3d: None,
      cache,
      fixed_output,
    },
    &slide.shapes,
    &mut items,
    summary,
  );
  // Chart text can enter the slide directly, outside a text body.
  if fixed_output.forbids_transparency {
    omit_archival_character_effects(&mut items);
  }
  let mut text_metrics = TextMetrics::new();
  materialize_drawingml_text_effects(
    &mut items,
    &mut text_metrics,
    fixed_output,
    Some(slide.size),
  );
  // Separate the backdrop before a pictographic foreground turns into
  // another image. An isolated transparency group changes the composite.
  flatten_pptx_text_effect_groups(&mut items);
  emoji::materialize(&mut items, &mut text_metrics, fixed_output);
  items
}

fn lower_page_background(
  import: &PowerPointImport,
  slide: &SlidePersist,
  background: &ResolvedSlideBackground,
  locales: &OfficeLocaleContext,
  fixed_output: PptxFixedOutputProfile,
  items: &mut Vec<common::DisplayItem<'static>>,
) {
  let fill = &background.fill;
  if let FillKind::Blip(bitmap) = &fill.kind {
    let bounds = common_rect(0.0, 0.0, slide.size.width_pt, slide.size.height_pt);
    // An empty picture fill retains the page-sized picture frame, even
    // when the original used a tile. The icon and message appear once.
    if bitmap.image(&slide.image_resources).is_none()
      && bitmap
        .source
        .blip
        .as_ref()
        .is_some_and(|b| b.embed.is_none() && b.link.is_none())
    {
      let (message, font_family) =
        crate::localization::drawingml_missing_picture_message(locales.ui_language(), None);
      let mut placeholder = Vec::new();
      common::drawingml_missing_picture::MissingPicture {
        frame: bounds,
        rotation_deg: 0.,
        flip_horizontal: false,
        flip_vertical: false,
        screen: fixed_output.raster_dpi == units::CSS_PIXELS_PER_INCH,
        message: &message,
        font_family,
        alt_text: None,
        hyperlink_url: None,
      }
      .paint(&mut placeholder, |bounds| {
        (
          bounds,
          common::drawingml_geometry::rectangle_path_commands(bounds),
        )
      });
      items.extend(placeholder.into_iter().map(common_display_item));
      return;
    }
    let default_tile = a::Tile::default();
    if let Some(tile) = bitmap_tile(&bitmap.source, &default_tile) {
      if !positive_tile_scale(tile) {
        return;
      }
      if let Some(texture) = bitmap_texture(
        import,
        slide,
        bitmap,
        tile,
        fill.placeholder_color.as_ref(),
        bounds,
      ) {
        items.push(common::DisplayItem::Rect(common::RectItem {
          bounds,
          fill: common::Fill::Texture(Box::new(texture)),
          ..Default::default()
        }));
        return;
      }
    }
  }
  let mut page_items = Vec::new();
  lower_background(import, slide, background, &mut page_items);
  items.extend(page_items.into_iter().map(common_display_item));
}

fn bitmap_tile<'a>(fill: &'a a::BlipFill, default: &'a a::Tile) -> Option<&'a a::Tile> {
  match &fill.blip_fill_choice {
    Some(a::BlipFillChoice::Tile(tile)) => Some(tile),
    Some(a::BlipFillChoice::Stretch(_)) => None,
    None => Some(default),
  }
}

fn positive_tile_scale(tile: &a::Tile) -> bool {
  [&tile.horizontal_ratio, &tile.vertical_ratio]
    .into_iter()
    .flatten()
    .all(|ratio| ratio.as_ratio() > 0.0)
}

fn bitmap_texture(
  import: &PowerPointImport,
  slide: &SlidePersist,
  bitmap: &super::drawingml::fill::BitmapFill,
  tile: &a::Tile,
  placeholder: Option<&super::drawingml::color::Color>,
  bounds: common::Rect,
) -> Option<common::TextureFill> {
  let resource = bitmap.image(&slide.image_resources)?;
  let blip = bitmap.source.blip.as_ref()?;
  let natural = common::drawingml_image_tile::source_size_pt(&resource.data)?;
  let image = image_data_with_blip_effects(
    import,
    slide,
    resource,
    &blip.blip_choice,
    placeholder,
    None,
  );
  resolved_bitmap_texture(
    image,
    tile,
    natural,
    bounds,
    blip_source_crop(&bitmap.source),
    blip.compression_state,
  )
}

fn resolved_bitmap_texture(
  mut image: ImportedImageData,
  tile: &a::Tile,
  natural: (f32, f32),
  bounds: common::Rect,
  crop: ImageCrop,
  compression_state: Option<a::BlipCompressionValues>,
) -> Option<common::TextureFill> {
  // PowerPoint preserves the full tile pitch when srcRect crops the image.
  // Both shape and background brushes repeat a single cell even with tile/@flip.
  let (x, y, w, h) = common::drawingml_image_tile::tile_geometry(
    (
      bounds.origin.x.0,
      bounds.origin.y.0,
      bounds.size.width.0,
      bounds.size.height.0,
    ),
    natural,
    tile,
  );
  if crop != ImageCrop::default() {
    image.data = transform_image_data_to_png(&image.data, crop, false, false)?.into();
    image.content_type = Some("image/png".into());
  }
  Some(common::TextureFill {
    transform: Default::default(),
    alt_text: None,
    bytes: image.data,
    content_type: image.content_type,
    tile_size: common::Size {
      width: common::Pt(w),
      height: common::Pt(h),
    },
    raster_sample_size: None,
    origin: common_point(x, y),
    blip_compression_state: drawingml_blip_compression_state(compression_state),
  })
}

fn lower_background(
  import: &PowerPointImport,
  slide: &SlidePersist,
  background: &ResolvedSlideBackground,
  items: &mut Vec<PageItem>,
) {
  let fill_properties = &background.fill;
  let bounds = shared_diagram::DiagramBounds {
    x: 0.0,
    y: 0.0,
    width: slide.size.width_pt,
    height: slide.size.height_pt,
  };
  let common_fill = match &fill_properties.kind {
    FillKind::Gradient(gradient) if background.shade_to_title => {
      let path = title_shading_path(slide, gradient);
      bounded_gradient_fill(gradient, bounds, path, |color| {
        display_paint_for_gradient_stop(
          import,
          Some(slide),
          color,
          fill_properties.placeholder_color.as_ref(),
        )
      })
    }
    _ => bounded_fill_for_slide(import, slide, fill_properties, bounds),
  };
  if let Some(fill) = common_fill {
    match fill {
      common::Fill::Solid(color)
        if is_default_white_page_background(DisplayPaint {
          color: RgbColor {
            r: color.r,
            g: color.g,
            b: color.b,
          },
          opacity: opacity_from_common_color(color),
        }) => {}
      common::Fill::Solid(color) => items.push(PageItem::Rect(RectItem {
        x_pt: 0.0,
        y_pt: 0.0,
        width_pt: slide.size.width_pt,
        height_pt: slide.size.height_pt,
        fill_color: Some(RgbColor {
          r: color.r,
          g: color.g,
          b: color.b,
        }),
        fill_opacity: opacity_from_common_color(color),
        stroke: None,
        stroke_opacity: 1.0,
      })),
      common::Fill::Pattern(_) | common::Fill::Texture(_) | common::Fill::Gradient(_) => {
        push_pattern_rect(
          items,
          0.0,
          0.0,
          slide.size.width_pt,
          slide.size.height_pt,
          fill,
        )
      }
      _ => {}
    }
  } else {
    items.extend(
      background_bitmap_images(import, slide, fill_properties)
        .into_iter()
        .map(PageItem::Image),
    );
  }
}

fn background_bitmap_images(
  import: &PowerPointImport,
  slide: &SlidePersist,
  fill: &FillProperties,
) -> Vec<ImageItem> {
  let mut images = blip_fill_image_items(
    import,
    slide,
    fill,
    ImageFillPlacement {
      frame: TextFrame {
        x_pt: 0.0,
        y_pt: 0.0,
        width_pt: slide.size.width_pt,
        height_pt: slide.size.height_pt,
      },
      rotation_deg: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      crop_bitmap: false,
      clip_path: Vec::new(),
      alt_text: None,
      hyperlink_url: None,
    },
  );
  if matches!(
    &fill.kind,
    FillKind::Blip(bitmap) if matches!(bitmap.source.blip_fill_choice, Some(a::BlipFillChoice::Stretch(_)))
  ) {
    for image in &mut images {
      if image.crop == ImageCrop::default() {
        position_stretched_bitmap(image, slide.size.height_pt, None);
      }
    }
  }
  images
}

fn title_shading_path(
  slide: &SlidePersist,
  gradient: &a::GradientFill,
) -> Option<common::GradientPath> {
  if matches!(gradient_geometry(gradient), a::GradientFillChoice::PathGradientFill(path)
    if path.path == Some(a::PathShadeValues::Circle))
  {
    return None;
  }
  // An empty title still supplies its inherited frame. A layout or master
  // prompt without a corresponding slide placeholder leaves the brush alone.
  let title = super::presentation::find_title_shape(&slide.shapes)?;
  let frame = transformed_shape_bounds(
    TextFrame {
      x_pt: units::emu_to_points_f32(title.position.x as f32),
      y_pt: units::emu_to_points_f32(title.position.y as f32),
      width_pt: units::emu_to_points_f32(title.size.cx as f32),
      height_pt: units::emu_to_points_f32(title.size.cy as f32),
    },
    title,
  );
  let tile = gradient.tile_rectangle.as_ref();
  let x = title_shading_axis(
    frame.origin.x.0,
    frame.size.width.0,
    slide.size.width_pt,
    tile.and_then(|tile| tile.left),
    tile.and_then(|tile| tile.right),
  );
  let y = title_shading_axis(
    frame.origin.y.0,
    frame.size.height.0,
    slide.size.height_pt,
    tile.and_then(|tile| tile.top),
    tile.and_then(|tile| tile.bottom),
  );
  Some(common::GradientPath {
    kind: common::GradientPathKind::Rectangle,
    context: common::GradientPathContext::DrawingObject,
    fill_to: common::RelativeRect {
      left: x,
      top: y,
      right: 1.0 - x,
      bottom: 1.0 - y,
    },
    transform: common::Transform {
      m11: slide.size.width_pt,
      m22: slide.size.height_pt,
      ..Default::default()
    },
    mirror_tile: false,
  })
}

fn title_shading_axis(
  near: f32,
  title_extent: f32,
  page_extent: f32,
  tile_near: Option<ooxmlsdk::simple_type::DrawingmlPercentageValue>,
  tile_far: Option<ooxmlsdk::simple_type::DrawingmlPercentageValue>,
) -> f32 {
  let inset = |value: ooxmlsdk::simple_type::DrawingmlPercentageValue| value.as_ratio() as f32;
  let tile_start = tile_near.map_or(0.0, inset) * page_extent;
  let tile_extent = page_extent * (1.0 - tile_far.map_or(0.0, inset)) - tile_start;
  // PowerPoint positions the focus in the tile according to the title's
  // share of the space left around it. The painted gradient covers the page.
  let remaining = tile_extent - title_extent;
  let focus = if remaining.abs() < f32::EPSILON {
    near
  } else {
    tile_start + (near - tile_start) / remaining * tile_extent
  };
  (focus / page_extent).clamp(0.0, 1.0)
}

// PowerPoint realizes a stretched background in master units (1/8 pt), then
// exports the GDI+ image span. The independent rounding of the height and
// bottom ordinate is visible on fine stripes when the PDF is rasterized.
fn position_stretched_bitmap(
  image: &mut ImageItem,
  page_height: f32,
  picture_frame: Option<[f64; 4]>,
) {
  let Some((width, height)) = common::drawingml_image_tile::raster_dimensions(&image.data) else {
    return;
  };
  if width == 0 || height == 0 {
    return;
  }
  let samples = [width, height];
  let bounds = if let Some([x, y, w, h]) = picture_frame {
    let origin = [x, y];
    let extent = [w, h];
    // The picture codec tests its source density on the printer span. PDF
    // coefficient rounding can otherwise move a picture across the trigger.
    let [left, bottom, width, height] =
      units::powerpoint_raster_image_transform(page_height, origin, extent, samples);
    let paper = units::quantize_points_to_office_print_grid(page_height);
    [left, paper - bottom - height, width, height]
  } else {
    let source_pt = |n: f32| {
      let points = f64::from(n);
      // The stretch fillRect is evaluated after the background frame. Its
      // clipped edges can lie between master units.
      if image.clip_path.is_empty() {
        (points * 8.0).round() / 8.0
      } else {
        points
      }
    };
    let extent = [source_pt(image.width_pt), source_pt(image.height_pt)];
    let origin = [source_pt(image.x_pt), source_pt(image.y_pt)];
    units::powerpoint_raster_image_bounds(page_height, origin, extent, samples)
  };
  [image.x_pt, image.y_pt, image.width_pt, image.height_pt] = bounds;
}

struct ResolvedSlideBackground {
  fill: FillProperties,
  shade_to_title: bool,
}

fn resolved_slide_background(
  import: &PowerPointImport,
  slide: &SlidePersist,
) -> Option<ResolvedSlideBackground> {
  let master_page = slide
    .master_page_index
    .and_then(|master_page_index| import.master_pages.get(master_page_index));
  let Some(background) = slide
    .background_properties
    .as_ref()
    .or_else(|| master_page.and_then(|master_page| master_page.background_properties.as_ref()))
  else {
    // An implicit background follows the effective bg1 mapping. An
    // explicit noFill remains a background property and uses paper white.
    let color = import
      .get_scheme_color_record_for_slide(slide, a::SchemeColorValues::Background1)?
      .clone();
    return Some(ResolvedSlideBackground {
      fill: FillProperties {
        kind: FillKind::Solid(Some(color)),
        placeholder_color: None,
      },
      shade_to_title: false,
    });
  };
  match &background.kind {
    BackgroundKind::Properties {
      fill,
      shade_to_title,
    } => Some(ResolvedSlideBackground {
      fill: fill
        .clone()
        .with_placeholder_color(slide.background_color.clone()),
      shade_to_title: *shade_to_title,
    }),
    BackgroundKind::StyleReference {
      style_index,
      placeholder_color,
    } => import
      .get_theme_for_slide(Some(slide))?
      .format_scheme
      .get_fill_style(*style_index)
      .cloned()
      .map(|fill| ResolvedSlideBackground {
        fill: fill.with_placeholder_color(
          placeholder_color
            .clone()
            .or_else(|| slide.background_color.clone()),
        ),
        shade_to_title: false,
      }),
  }
}

fn is_default_white_page_background(paint: DisplayPaint) -> bool {
  paint.opacity >= 1.0 && paint.color.r == 255 && paint.color.g == 255 && paint.color.b == 255
}

fn lower_shapes(
  context: PptxLoweringContext<'_>,
  shapes: &[Shape],
  items: &mut Vec<PageItem>,
  mut summary: Option<&mut PptxLayoutSummary>,
) {
  for (shape_index, shape) in shapes.iter().enumerate() {
    lower_shape(
      context,
      shape,
      GroupPlacement::default(),
      &[shape_index],
      items,
      summary.as_deref_mut(),
    );
  }
}

#[derive(Clone, Copy, Debug)]
struct DisplayOffset(Affine);

impl Default for DisplayOffset {
  fn default() -> Self {
    Self(Affine::IDENTITY)
  }
}

impl DisplayOffset {
  // Resolve grouped pictures to whole slide EMUs before the printer
  // transform. A round trip through f32 points can move the PDF image
  // matrix across a decimal tie and shift an entire column of samples.
  fn picture_frame(self, shape: &Shape) -> [f64; 4] {
    let point = self.0 * kurbo::Point::new(shape.position.x as f64, shape.position.y as f64);
    let size = transform_vector(
      kurbo::Vec2::new(shape.size.cx as f64, shape.size.cy as f64),
      self.0,
    );
    [point.x, point.y, size.x, size.y].map(|emu| emu.round() / sdk_units::EMUS_PER_POINT as f64)
  }

  fn x_pt(self, x_emu: i64) -> f32 {
    let point = self.0 * kurbo::Point::new(x_emu as f64, 0.0);
    units::emu_to_points_f32(point.x as f32)
  }

  fn y_pt(self, y_emu: i64) -> f32 {
    let point = self.0 * kurbo::Point::new(0.0, y_emu as f64);
    units::emu_to_points_f32(point.y as f32)
  }

  fn width_pt(self, width_emu: i64) -> f32 {
    let vector = transform_vector(kurbo::Vec2::new(width_emu as f64, 0.0), self.0);
    units::emu_to_points_f32(vector.x as f32)
  }

  fn height_pt(self, height_emu: i64) -> f32 {
    let vector = transform_vector(kurbo::Vec2::new(0.0, height_emu as f64), self.0);
    units::emu_to_points_f32(vector.y as f32)
  }

  fn scale_x(self) -> f32 {
    self.0.as_coeffs()[0] as f32
  }

  fn scale_y(self) -> f32 {
    self.0.as_coeffs()[3] as f32
  }
}

/// PowerPoint lays out children at the group's scale and then transforms
/// their centers and orientations. Keep positive dimensions for text layout
/// and compose the ancestor reflections independently of each leaf's xfrm.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct GroupPlacement {
  layout: DisplayOffset,
  orientation: Affine,
  rotation: f64,
  flip_h: bool,
  flip_v: bool,
}

impl GroupPlacement {
  fn center(self, shape: &Shape) -> kurbo::Point {
    self.layout.0
      * kurbo::Point::new(
        shape.position.x as f64 + shape.size.cx as f64 * 0.5,
        shape.position.y as f64 + shape.size.cy as f64 * 0.5,
      )
  }

  fn angle(self, angle: f64) -> f64 {
    self.rotation
      + if self.flip_h ^ self.flip_v {
        -angle
      } else {
        angle
      }
  }

  fn shape_layout(self, shape: &Shape) -> DisplayOffset {
    let [sx, _, _, sy, _, _] = self.layout.0.as_coeffs();
    // PowerPoint scales the near-vertical shape's local width on the
    // parent's Y axis, keeping its center on the original coordinate map.
    if sx == sy || !(45.0..135.0).contains(&shape.rotation.rem_euclid(180.0)) {
      return self.layout;
    }
    let cx = shape.position.x as f64 + shape.size.cx as f64 * 0.5;
    let cy = shape.position.y as f64 + shape.size.cy as f64 * 0.5;
    let center = self.layout.0 * kurbo::Point::new(cx, cy);
    DisplayOffset(Affine::new([
      sy,
      0.0,
      0.0,
      sx,
      center.x - cx * sy,
      center.y - cy * sx,
    ]))
  }

  fn shape_offset(self, shape: &Shape) -> DisplayOffset {
    let layout = self.shape_layout(shape);
    if self.orientation == Affine::IDENTITY {
      return layout;
    }
    let center = self.center(shape);
    DisplayOffset(Affine::translate(self.orientation * center - center) * layout.0)
  }

  pub(super) fn orient(self, delta: kurbo::Vec2) -> kurbo::Vec2 {
    transform_vector(delta, self.orientation)
  }

  /// Invert the separate center and extent maps for an unrotated slide frame.
  pub(super) fn local_frame(self, shape: &Shape, frame: kurbo::Rect) -> kurbo::Rect {
    let center = self.layout.0.inverse() * (self.orientation.inverse() * frame.center());
    let size = transform_vector(frame.size().to_vec2(), self.shape_layout(shape).0.inverse());
    kurbo::Rect::from_center_size(center, (size.x, size.y))
  }

  pub(super) fn child(self, group: &Shape) -> Self {
    let layout = child_display_offset(group, self.shape_layout(group));
    if !group.flip_h && !group.flip_v && group.rotation == 0.0 {
      return Self { layout, ..self };
    }
    let center = self.center(group).to_vec2();
    let transform = Affine::translate(-center)
      .then_scale_non_uniform(
        if group.flip_h { -1.0 } else { 1.0 },
        if group.flip_v { -1.0 } else { 1.0 },
      )
      .then_rotate(group.rotation.to_radians())
      .then_translate(center);
    Self {
      layout,
      orientation: self.orientation * transform,
      rotation: self.angle(group.rotation),
      flip_h: self.flip_h ^ group.flip_h,
      flip_v: self.flip_v ^ group.flip_v,
    }
  }
}

fn lower_shape(
  context: PptxLoweringContext<'_>,
  source_shape: &Shape,
  placement: GroupPlacement,
  source_path: &[usize],
  items: &mut Vec<PageItem>,
  mut summary: Option<&mut PptxLayoutSummary>,
) {
  // Theme styles on the shape and its placeholder chain supply the camera
  // and the surface independently. Direct spPr children take precedence.
  let mut theme_effects =
    std::iter::successors(Some(source_shape), |shape| shape.placeholder.as_deref()).filter_map(
      |shape| {
        let reference = &shape.shape_style_refs.as_ref()?.effect_reference;
        theme_effect_style(context, reference.index)
      },
    );
  let theme_scene = theme_effects
    .clone()
    .find_map(|effect| effect.scene3_d_type.as_deref());
  let theme_surface = theme_effects.find_map(|effect| effect.shape3_d_type.as_deref());
  let mut shape = Cow::Borrowed(source_shape);
  if shape.shape3d.is_none()
    && (shape.scene3d.is_some() || theme_scene.is_some() || context.inherited_scene3d.is_some())
  {
    if let Some(surface) = theme_surface {
      shape.to_mut().shape3d = Some(surface.clone());
    } else if theme_scene.is_some()
      || shape.scene3d.is_some()
        && (shape.picture.is_some() || shape.custom_shape_properties.geometry.is_some())
    {
      // A directly authored camera gives painted geometry the same flat
      // material as an explicit empty sp3d.
      shape.to_mut().shape3d = Some(a::Shape3DType::default());
    }
  }
  if shape.scene3d.is_none()
    && let Some(scene) = theme_scene.or(
      context
        .inherited_scene3d
        .filter(|_| shape.shape3d.is_some()),
    )
  {
    shape.to_mut().scene3d = Some(scene.clone());
  }
  let offset = placement.shape_offset(source_shape);
  if (placement.flip_h || placement.flip_v || placement.rotation != 0.0)
    && (source_shape.service_name != ShapeService::Group
      || source_shape.actual_effect_properties.is_some())
  {
    let shape = shape.to_mut();
    shape.rotation = placement.angle(shape.rotation);
    shape.flip_h ^= placement.flip_h;
    shape.flip_v ^= placement.flip_v;
  }
  let shape = shape.as_ref();
  let PptxLoweringContext {
    import,
    slide,
    fixed_output,
    ..
  } = context;
  let enabled_slide_number_field = inherited_slide_number_field_is_enabled(slide, shape);
  if shape.hidden
    || shape.hidden_master_shape
    || (!enabled_slide_number_field && shape.referenced)
    || is_uninstantiated_placeholder(shape)
    || is_disabled_header_footer_placeholder(slide, shape)
  {
    return;
  }

  let own_item_start = items.len();
  lower_legacy_vml_fill_image(shape, offset, items);
  let shape_visual_start = items.len();
  // A camera with its own turn paints the label on the shape. The shape's
  // frontal surface also contains the rasterized text solid when bodyPr
  // supplies extrusion or bevel geometry.
  let label_scene = shape
    .scene3d
    .as_ref()
    .filter(|_| shape.shape3d.is_some() && shape.picture.is_none());
  let frontal_solid_label = label_scene.is_some_and(camera_keeps_front_text_plane)
    && shape.text_body.as_ref().is_some_and(|body| {
      matches!(
        body.body_properties.as_deref().and_then(|p| p.body_properties_choice2.as_ref()),
        Some(a::BodyPropertiesChoice2::Shape3DType(solid)) if text_shape_has_surface(solid)
      )
    });
  let project_label = frontal_solid_label
    || (label_scene.is_some_and(|scene| !camera_keeps_front_text_plane(scene))
      && !shape.text_body.as_ref().is_some_and(has_flat_text));
  let effect_list = shape
    .actual_effect_properties
    .as_ref()
    .and_then(|p| p.effect_list.as_ref());
  let archival_outer_shadow = fixed_output.forbids_transparency
    && shape.scene3d.is_none()
    && shape.shape3d.is_none()
    && shape
      .actual_effect_properties
      .as_ref()
      .is_some_and(|properties| properties.effect_dag.is_none())
    && effect_list.is_some_and(|list| list.outer_shadow.is_some());
  let reflect_label = effect_list.is_some_and(|list| list.reflection.is_some());
  let record_front_label = label_scene
    .is_some_and(|scene| scene.backdrop.is_none() && camera_keeps_front_text_plane(scene))
    && (effect_list.is_some_and(|list| list.outer_shadow.is_some())
      || shape
        .shape3d
        .as_ref()
        .is_some_and(common::drawingml_3d::shape_has_authored_depth));
  let mut effect_text = shape
    .text_body
    .as_ref()
    .filter(|_| project_label || reflect_label || record_front_label)
    .map(|body| {
      let mut text = Vec::new();
      let solid_label_bounds = lower_text_body(
        context,
        shape,
        offset,
        source_path,
        body,
        &mut text,
        summary.as_deref_mut(),
      );
      ShapeEffectText {
        items: text,
        project: project_label,
        frontal_solid_label,
        solid_label_bounds,
        front_shadow_only: !project_label && !reflect_label,
        compatible_line_spacing: body.display_properties.compatible_line_spacing,
        ..ShapeEffectText::default()
      }
    });
  let picture_start = if shape.picture.is_some() {
    // ECMA-376's picture double-fill example places the p:spPr fill behind
    // the default p:blipFill, with the outline in front. Stage the bitmap
    // here; lower_shape_bounds reorders the complete surface before applying
    // effects and static 3-D.
    lower_picture(context, shape, offset, items);
    Some(shape_visual_start)
  } else {
    None
  };
  let shadow_clip = lower_shape_bounds(
    context,
    shape,
    offset,
    picture_start,
    effect_text
      .as_mut()
      .unwrap_or(&mut ShapeEffectText::default()),
    items,
  );
  if shape.service_name == ShapeService::Connector
    && shape.scene3d.is_none()
    && context.inherited_scene3d.is_none()
  {
    for item in &mut items[shape_visual_start..] {
      if let PageItem::Path(path) = item {
        common::drawingml_stroke::realize_flat_arrow(path);
      }
    }
  }
  let shape_link = lower_shape_hyperlink(shape, offset, items);
  let _has_structured_media_identity = shape.media.as_ref().is_some_and(|media| {
    !matches!(media.kind, super::drawingml::shape::MediaKind::Unknown)
      || media.embed_relationship_id.is_some()
      || media.link_relationship_id.is_some()
      || media
        .resource
        .as_ref()
        .is_some_and(|resource| resource.has_payload())
  });
  let _has_structured_content_part_identity =
    shape.content_part.as_ref().is_some_and(|content_part| {
      !content_part.relationship_id.is_empty()
        || content_part
          .resource
          .as_ref()
          .is_some_and(|resource| resource.has_payload())
    });
  let _has_structured_graphic_identity = shape
    .graphic_data
    .as_ref()
    .is_some_and(graphic_data_has_structured_identity);

  if let Some(table) = &shape.table_properties
    && shape.service_name == ShapeService::Table
  {
    lower_table(context, shape, offset, table, items);
  }

  if shape.service_name == ShapeService::Chart
    && let Some(record) = &shape.graphic_data
  {
    lower_chart(context, shape, offset, record, items);
    if let Some(drawing) = record
      .chart_resource
      .as_ref()
      .and_then(|chart| chart.drawing.as_ref())
    {
      chart_user_shapes::lower(context, shape, offset, drawing, source_path, items);
    }
  }

  if shape.frame_type == super::drawingml::shape::FrameType::Diagram
    && let Some(record) = &shape.graphic_data
  {
    lower_diagram(
      context,
      shape,
      offset,
      record,
      items,
      summary.as_deref_mut(),
    );
  }

  if let Some(text_body) = &shape.text_body {
    let text_start = items.len();
    let text_shadow_painted = effect_text
      .as_ref()
      .is_some_and(|text| text.front_shadow_painted);
    if let Some(text) = effect_text {
      items.extend(text.items);
    } else {
      lower_text_body(
        context,
        shape,
        offset,
        source_path,
        text_body,
        items,
        summary.as_deref_mut(),
      );
    }
    if !text_shadow_painted {
      lower_shape_text_shadow(
        context,
        shape,
        offset,
        text_body.display_properties.compatible_line_spacing,
        own_item_start..text_start,
        shadow_clip,
        items,
      );
    }
    if archival_outer_shadow && shape.service_name != ShapeService::Group {
      replay_archival_text(items, text_start, Some(shape_visual_start));
    }
  }
  for item in &mut items[own_item_start..] {
    // PowerPoint emits one annotation for a shape click. Do not
    // duplicate it on every text run or picture that inherited it.
    // A run with an independent destination remains clickable.
    if let Some(url) = shape_link {
      match item {
        PageItem::Text(text) if text.hyperlink_url.as_deref() == Some(url) => {
          text.hyperlink_url = None
        }
        PageItem::Image(image) if image.hyperlink_url.as_deref() == Some(url) => {
          image.hyperlink_url = None
        }
        _ => {}
      }
    }
    if let PageItem::Text(text) = item
      && text.source_path.is_empty()
    {
      text.source_path = source_path.to_vec();
    }
  }

  if !shape.children.is_empty() {
    let child_placement = placement.child(source_shape);
    let child_context = PptxLoweringContext {
      inherited_scene3d: shape.scene3d.as_ref().or(context.inherited_scene3d),
      ..context
    };
    let mut archival_group_replay =
      (archival_outer_shadow && shape.service_name == ShapeService::Group).then(Vec::new);
    for (child_index, child) in shape.children.iter().enumerate() {
      let child_start = items.len();
      let mut child_source_path = source_path.to_vec();
      child_source_path.push(child_index);
      lower_shape(
        child_context,
        child,
        child_placement,
        &child_source_path,
        items,
        summary.as_deref_mut(),
      );
      if let Some(replay) = &mut archival_group_replay {
        // The archival shadow pass paints each child's text twice. After
        // that pass, the complete group is painted once as the foreground.
        replay.extend(effect_copy_items(&items[child_start..]));
        replay_archival_text(items, child_start, None);
      }
    }
    if let Some(replay) = archival_group_replay {
      items.extend(replay);
    }
  }
  if shape.service_name == ShapeService::Group
    && shape.size.cx > 0
    && shape.size.cy > 0
    && let Some(properties) = shape.actual_effect_properties.as_ref()
    && let Some(source) = properties
      .effect_dag
      .as_ref()
      .map(ShapeEffectSource::Dag)
      .or_else(|| properties.effect_list.as_ref().map(ShapeEffectSource::List))
  {
    let frame = TextFrame {
      x_pt: offset.x_pt(shape.position.x),
      y_pt: offset.y_pt(shape.position.y),
      width_pt: offset.width_pt(shape.size.cx),
      height_pt: offset.height_pt(shape.size.cy),
    };
    let bounds = transformed_shape_bounds(frame, shape);
    finish_shape_effect_raster(
      items,
      own_item_start,
      ShapeEffectRasterContext {
        resources: ShapeEffectResources::Slide { import, slide },
        fixed_output,
        source: Some(source),
        scene3d: shape.scene3d.as_ref(),
        shape3d: shape.shape3d.as_ref(),
        bounds,
        rotation_degrees: shape_visual_rotation_degrees(shape),
        camera_shape_rotation_degrees: shape.rotation as f32,
        placeholder: None,
        outlined_opaque_fill: None,
        flat_shadow_clip: None,
        children_source: true,
        picture_path: None,
      },
    );
  }
}

fn replay_archival_text(items: &mut Vec<PageItem>, start: usize, shape_start: Option<usize>) {
  // The PDF/A shadow pass replays both geometry and text under the same
  // exclusion clip. A second foreground pass would darken the glyphs.
  if let Some(first) = shape_start {
    let (shape, text) = items.split_at_mut(start);
    if let Some(PageItem::Group {
      clip: Some(common::GroupClip::EvenOddPath(_)),
      items: backdrop,
      ..
    }) = shape.get_mut(first)
    {
      backdrop.extend(
        text
          .iter()
          .filter(|item| matches!(item, PageItem::Text(_)))
          .filter_map(effect_copy_item),
      );
      return;
    }
  }
  for index in start..items.len() {
    if matches!(items[index], PageItem::Text(_))
      && let Some(copy) = effect_copy_item(&items[index])
    {
      items.push(copy);
    }
  }
}

/// Shape shadows consume decorated text as well as the shape's fill/line.
/// This is not character-style inheritance: an empty rPr effect list cannot
/// suppress it, and a character shadow/glow is itself part of this source.
/// Keep the resulting backdrop behind the shape foreground, independently of
/// the character effects which lower_text_body has already materialized.
fn lower_shape_text_shadow(
  context: PptxLoweringContext<'_>,
  shape: &Shape,
  offset: DisplayOffset,
  compatible_line_spacing: bool,
  foreground_range: std::ops::Range<usize>,
  shadow_clip: Option<common::Rect>,
  items: &mut Vec<PageItem>,
) {
  if context.fixed_output.forbids_transparency || shape.service_name == ShapeService::Group {
    return;
  }
  let Some(shadow) = shape
    .actual_effect_properties
    .as_ref()
    .filter(|properties| properties.effect_dag.is_none())
    .and_then(|properties| properties.effect_list.as_ref())
    .and_then(|effects| effects.outer_shadow.as_ref())
  else {
    return;
  };
  let source = effect_copy_items(&items[foreground_range.end..]);
  if source.is_empty() {
    return;
  }
  let effects = a::EffectList {
    outer_shadow: Some(shadow.clone()),
    ..Default::default()
  };
  let frame = TextFrame {
    x_pt: offset.x_pt(shape.position.x),
    y_pt: offset.y_pt(shape.position.y),
    width_pt: offset.width_pt(shape.size.cx),
    height_pt: offset.height_pt(shape.size.cy),
  };
  let mut raster = ShapeEffectRasterContext {
    resources: ShapeEffectResources::Slide {
      import: context.import,
      slide: context.slide,
    },
    fixed_output: context.fixed_output,
    source: Some(ShapeEffectSource::List(&effects)),
    scene3d: None,
    shape3d: None,
    bounds: transformed_shape_bounds(frame, shape),
    rotation_degrees: shape_visual_rotation_degrees(shape),
    camera_shape_rotation_degrees: shape.rotation as f32,
    placeholder: None,
    outlined_opaque_fill: None,
    flat_shadow_clip: shadow_clip,
    children_source: false,
    picture_path: None,
  };
  let resolved = resolved_shape_effects(raster, raster.color_resolver().as_ref());
  raster.source = Some(ShapeEffectSource::Resolved(&resolved));
  let separate_text_shadow = raster.rotation_degrees == 0.0
    && source.iter().all(|item| {
      shadow_text_run(item)
        .is_some_and(|(text, _)| text.style.rotation_deg == 0.0 && text.paint_clip.is_none())
    })
    && common::drawingml_image_effects::unchanged_foreground_backdrop(&resolved)
      .as_ref()
      .and_then(common::drawingml_image_effects::simple_outer_shadow_translation)
      .is_some();
  if separate_text_shadow
    && let Some(bounds) =
      powerpoint_text_shadow_recording_bounds(source.iter(), compatible_line_spacing)
  {
    // PowerPoint records a translated text caster in its padded glyph cells.
    raster.bounds = common_rect(
      bounds.x0 as f32,
      bounds.y0 as f32,
      bounds.width() as f32,
      bounds.height() as f32,
    );
  }
  let Some(mut backdrop) = render_shape_text_shadow_source(source, raster) else {
    return;
  };
  if !separate_text_shadow && backdrop.clip_path.is_empty() {
    // A separate text shadow remains visible through a translucent fill.
    // A whole-frame recording excludes the foreground silhouette.
    let foreground = items[foreground_range.clone()]
      .iter()
      .filter(|item| matches!(item, PageItem::Path(_) | PageItem::Rect(_)))
      .cloned()
      .map(common_display_item)
      .collect::<Vec<_>>();
    backdrop.clip_path = simple_shape_glow_exclusion_clip_path(
      &foreground,
      common_rect(
        backdrop.x_pt,
        backdrop.y_pt,
        backdrop.width_pt,
        backdrop.height_pt,
      ),
    );
  }
  let mut index = foreground_range.start;
  if separate_text_shadow
    && index < foreground_range.end
    && matches!(items[index], PageItem::Image(_))
  {
    // Paint the text shadow after the shape shadow and before the fill.
    index += 1;
  }
  items.insert(index, PageItem::Image(backdrop));
}

fn render_shape_text_shadow_source(
  mut source: Vec<PageItem>,
  raster: ShapeEffectRasterContext<'_>,
) -> Option<ImageItem> {
  let source_count = source.len();
  if finish_shape_effect_raster(&mut source, 0, raster)
    && source.len() == source_count + 1
    && let Some(PageItem::Image(backdrop)) = source.into_iter().next()
  {
    Some(backdrop)
  } else {
    None
  }
}

fn is_uninstantiated_placeholder(shape: &Shape) -> bool {
  shape.sub_type.is_some()
    && shape
      .shape_location
      .is_some_and(|location| location != super::slide::ShapeLocation::Slide)
}

fn is_disabled_header_footer_placeholder(slide: &SlidePersist, shape: &Shape) -> bool {
  if shape.shape_location != Some(super::slide::ShapeLocation::Slide) {
    return is_disabled_inherited_slide_number_field(slide.header_footer.slide_number, shape);
  }
  // The instance in the slide tree records the slide's footer selection.
  // Notes pages use the visibility flags inherited from their notes master.
  if !slide.is_notes {
    return false;
  }
  match shape.sub_type {
    Some(p::PlaceholderValues::SlideNumber) => !slide.header_footer.slide_number,
    Some(p::PlaceholderValues::Header) => !slide.header_footer.header,
    Some(p::PlaceholderValues::Footer) => !slide.header_footer.footer,
    Some(p::PlaceholderValues::DateAndTime) => !slide.header_footer.date_time,
    _ => false,
  }
}

fn is_disabled_inherited_slide_number_field(slide_number_enabled: bool, shape: &Shape) -> bool {
  // Legacy layouts can carry a generated "Slide Number Placeholder" with an
  // empty p:nvPr instead of p:ph, while retaining an a:fld type="slidenum".
  // It is still controlled by p:hf@sldNum. An explicit userDrawn marker makes
  // the same field an ordinary inherited text box instead.
  !slide_number_enabled && !shape.user_drawn && is_legacy_slide_number_placeholder(shape)
}

fn inherited_slide_number_field_is_enabled(slide: &SlidePersist, shape: &Shape) -> bool {
  slide.header_footer.slide_number
    // ECMA-376 Part 1 §19.3.1.33 distinguishes a user-drawn object from a
    // presentation placeholder. A master placeholder still requires a
    // matching layout/slide instance; an explicitly user-drawn master text
    // box remains ordinary inherited slide content.
    && shape.user_drawn
    && has_inherited_slide_number_field(shape)
}

fn is_legacy_slide_number_placeholder(shape: &Shape) -> bool {
  has_inherited_slide_number_field(shape)
    && shape
      .name
      .as_deref()
      .is_some_and(|name| name.starts_with("Slide Number Placeholder"))
}

fn has_inherited_slide_number_field(shape: &Shape) -> bool {
  shape.sub_type.is_none()
    && shape
      .shape_location
      .is_some_and(|location| location != super::slide::ShapeLocation::Slide)
    && shape.text_body.as_ref().is_some_and(|text_body| {
      text_body.paragraphs.iter().any(|paragraph| {
        paragraph.runs.iter().any(|run| {
          run.kind == TextRunKind::Field
            && run
              .field_type
              .as_deref()
              .is_some_and(|field_type| field_type.eq_ignore_ascii_case("slidenum"))
        })
      })
    })
}

fn graphic_data_has_structured_identity(record: &GraphicDataRecord) -> bool {
  !record.uri.is_empty()
    || !matches!(record.kind, GraphicDataKind::Unsupported)
    || record.chart_relationship_id.is_some()
    || record
      .chart_resource
      .as_ref()
      .is_some_and(|resource| resource.has_payload())
    || record
      .extended_chart_resource
      .as_ref()
      .is_some_and(|resource| resource.has_payload())
    || record.has_inline_chart_space
    || record.diagram_relationship_ids.as_ref().is_some_and(|ids| {
      !ids.data_part.is_empty()
        || !ids.layout_part.is_empty()
        || !ids.style_part.is_empty()
        || !ids.color_part.is_empty()
    })
    || record
      .diagram_data_resource
      .as_ref()
      .is_some_and(|resource| resource.has_payload())
    || record
      .diagram_layout_resource
      .as_ref()
      .is_some_and(|resource| resource.has_payload())
    || record
      .diagram_style_resource
      .as_ref()
      .is_some_and(|resource| resource.has_payload())
    || record
      .diagram_color_resource
      .as_ref()
      .is_some_and(|resource| resource.has_payload())
    || record.ole_object.as_ref().is_some_and(|ole| {
      ole.shape_id.is_some()
        || ole.relationship_id.is_some()
        || ole.name.is_some()
        || ole.prog_id.is_some()
        || ole.image_width.is_some()
        || ole.image_height.is_some()
        || ole.show_as_icon
        || ole.ole_object_choice.is_some()
    })
    || record
      .ole_binary_resource
      .as_ref()
      .is_some_and(|resource| resource.has_payload())
    || record
      .embedded_package_resource
      .as_ref()
      .is_some_and(|resource| resource.has_payload())
}

fn lower_chart(
  context: PptxLoweringContext<'_>,
  shape: &Shape,
  offset: DisplayOffset,
  record: &GraphicDataRecord,
  items: &mut Vec<PageItem>,
) {
  let PptxLoweringContext {
    import,
    slide,
    locales,
    fixed_output,
    ..
  } = context;
  let ui_language = locales.ui_language();
  let default_document_language = locales.default_document_language();
  if shape.size.cx <= 0 || shape.size.cy <= 0 {
    return;
  }
  if let Some(chart_resource) = &record.extended_chart_resource {
    lower_extended_chart(import, slide, chart_resource, shape, offset, locales, items);
    return;
  }
  let Some(chart_resource) = &record.chart_resource else {
    return;
  };
  let x = offset.x_pt(shape.position.x);
  let y = offset.y_pt(shape.position.y);
  let width = offset.width_pt(shape.size.cx);
  let height = offset.height_pt(shape.size.cy);
  let chart_style_id = shared_chart::chart_style_id(&chart_resource.chart_space).unwrap_or(2);
  let chart_area_style =
    || powerpoint_chart_area_style(import, slide, chart_resource, chart_style_id);
  let automatic_title = shared_chart::automatic_chart_title(ui_language);
  let chart_text_context = ChartTextStyleContext {
    import,
    slide,
    // Chart-space text properties supply the defaults for individual parts.
    default_properties: chart_resource.chart_space.text_properties.as_deref(),
    font_override: chart_resource
      .theme_override
      .as_ref()
      .and_then(|theme| theme.font_scheme.as_ref()),
    theme_language: default_document_language,
    generated_title: false,
  };

  let radial_options = shared_chart::ChartModelOptions::new(
    shared_chart::ChartHostApplication::Presentation,
    ui_language,
    None,
  );
  if let Some(chart) =
    shared_chart::pie_chart_model_with_options(&chart_resource.chart_space, radial_options)
  {
    let title = chart_resource.chart_space.chart.title.as_deref();
    let legend_properties = chart_resource
      .chart_space
      .chart
      .legend
      .as_deref()
      .and_then(|legend| legend.text_properties.as_deref());
    let series_style = |chart: &shared_chart::PieChartModel<'_>| {
      let data_label_properties = chart.data_label_text_properties;
      // ECMA-376 Part 1 §21.2.3.46 Table 5 leaves these planar data-point
      // outlines unpainted. A saved point or series line still takes priority.
      let automatic_point_stroke = match (chart.kind, chart_style_id) {
        (
          shared_chart::RadialChartKind::Pie | shared_chart::RadialChartKind::Doughnut,
          1..=8 | 17..=32 | 41..=48,
        ) => common::ShapeStyleValue::NoPaint,
        _ => common::ShapeStyleValue::Unspecified,
      };
      let formatting_range = |index| {
        if chart.vary_colors {
          (index, chart.values.len().saturating_sub(1))
        } else {
          (
            chart.series_formatting_index,
            chart.maximum_series_formatting_index,
          )
        }
      };
      let planar = matches!(
        chart.kind,
        shared_chart::RadialChartKind::Pie | shared_chart::RadialChartKind::Doughnut
      );
      let series_shape =
        pptx_chart_shape_style(import, slide, chart_resource, chart.series_shape_properties);
      let empty = common::ShapeStyle::default();
      let mut properties = vec![None; chart.values.len()];
      for point in chart.data_points {
        if let Some(entry) = properties.get_mut(point.index.val as usize) {
          *entry = entry.or(point.chart_shape_properties.as_deref());
        }
      }
      let (point_colors, point_styles) = properties
        .into_iter()
        .enumerate()
        .map(|(index, point_properties)| {
          // On a planar sector, a point's spPr replaces the series spPr as a
          // whole. Missing paint then comes from the chart style, even if the
          // point overrides only the line or only the fill.
          let replaces_series = planar && point_properties.is_some();
          let inherited_point_style = if replaces_series {
            &empty
          } else {
            &series_shape
          };
          let color = point_properties
            .and_then(shared_chart::chart_shape_solid_fill)
            .or(chart.series_solid_fill.filter(|_| !replaces_series))
            .and_then(|fill| display_paint_for_chart(import, slide, chart_resource, fill))
            .map(|paint| paint.color)
            .or_else(|| {
              let (formatting_index, maximum_formatting_index) = formatting_range(index);
              display_color_for_chart_series(
                import,
                slide,
                chart_resource,
                chart_style_id,
                formatting_index,
                maximum_formatting_index,
              )
            })
            .unwrap_or_default();
          let automatic_fill = pptx_automatic_chart_fill_style(
            import,
            slide,
            chart_resource,
            chart_style_id,
            chart.kind == shared_chart::RadialChartKind::Pie3D,
            color,
          );
          let inherited_fill = inherited_point_style.fill.resolve_over(&automatic_fill);
          let point_style = pptx_chart_shape_style(import, slide, chart_resource, point_properties);
          let mut fill = point_style.fill.resolve_over(inherited_fill).clone();
          if chart.kind == shared_chart::RadialChartKind::Pie3D
            && let common::ShapeStyleValue::Paint(common::Fill::Gradient(gradient)) = &mut fill
            && gradient.path.is_none()
          {
            // PowerPoint uses the same fixed-output brush on the sector's
            // texture and its legend key. Face lighting is applied afterward.
            gradient.interpolation =
              powerpoint_fixed_output_linear_gradient_interpolation(&mut gradient.stops);
          }
          let stroke = if chart.kind == shared_chart::RadialChartKind::Pie3D {
            // The classic point palette supplies the same outline to the
            // legend and the depth-tested tubes, independently of the fill.
            let automatic =
              powerpoint_point_stroke_color(chart_style_id, formatting_range(index).0)
                .map(|color| pptx_chart_subtle_stroke(import, slide, chart_resource, color))
                .unwrap_or_default();
            let inherited = pptx_chart_stroke_over_base(
              &automatic,
              inherited_point_style.stroke.clone(),
              chart
                .series_shape_properties
                .and_then(|pr| pr.outline.as_deref()),
            );
            pptx_chart_stroke_over_base(
              &inherited,
              point_style.stroke,
              point_properties.and_then(|pr| pr.outline.as_deref()),
            )
          } else {
            point_style
              .stroke
              .resolve_over(&inherited_point_style.stroke)
              .resolve_over(&automatic_point_stroke)
              .clone()
          };
          (color, common::ShapeStyle { fill, stroke })
        })
        .unzip();
      let chart_effect_resolver = PptxImageEffectColorResolver {
        import,
        slide: Some(slide),
        chart_resource: Some(chart_resource),
        placeholder_color: Some(&Color::Scheme(SchemeColor {
          value: a::SchemeColorValues::Dark1,
          transformations: Vec::new(),
        })),
      };
      let theme_effects = shared_chart::chart_shape_effects_from_theme_style(
        shared_chart::automatic_chart_data_point_effect_style_index(chart_style_id).and_then(
          |index| {
            chart_format_scheme(import, slide, chart_resource)?.get_effect_style_source(index)
          },
        ),
        &chart_effect_resolver,
      );
      let effects = shared_chart::radial_chart_effects(
        chart,
        theme_effects,
        &chart_effect_resolver,
        shared_chart::ChartHostApplication::Presentation,
      );
      let data_label_style = chart_text_style(
        chart_text_context,
        data_label_properties,
        POWERPOINT_CHART_LABEL_FALLBACK,
        None,
      );
      let (data_label_styles, data_label_rich_text_styles) =
        chart_data_label_host_styles(chart_text_context, &chart.data_labels, &data_label_style);
      RadialChartStyle {
        layout_profile: ChartLayoutProfile::PowerPoint,
        excel_radial_layout: None,
        presentation_surface_page: (chart.kind == shared_chart::RadialChartKind::Pie).then_some(
          common::Size {
            width: common::Pt(slide.size.width_pt),
            height: common::Pt(slide.size.height_pt),
          },
        ),
        fixed_output_raster_dpi: fixed_output.raster_dpi,
        worksheet_pattern_offset: None,
        worksheet_print: None,
        title: powerpoint_chart_title_style(
          chart_text_context,
          title,
          chart.title.as_ref(),
          automatic_title,
        ),
        legend: chart_text_style(
          chart_text_context,
          legend_properties,
          POWERPOINT_CHART_LABEL_FALLBACK,
          None,
        ),
        data_label: data_label_style,
        data_label_styles,
        data_label_rich_text_styles,
        point_colors,
        point_styles,
        point_image_effects: effects.point_images,
        point_3d_styles: effects.point_3d_styles,
        word_legend_key_strokes: Vec::new(),
        pie_3d_shadow_support: effects.shadow_support,
        split_connector: None,
        data_label_fill_colors: chart
          .data_labels
          .iter()
          .map(|label| {
            label
              .shape_properties
              .and_then(shared_chart::chart_shape_solid_fill)
              .and_then(|fill| {
                display_paint_for_chart(import, slide, chart_resource, fill)
                  .map(|paint| paint.color)
              })
          })
          .collect(),
        data_label_shape_styles: Vec::new(),
        data_label_image_effects: Vec::new(),
        leader_line_style: pptx_chart_shape_style(
          import,
          slide,
          chart_resource,
          chart.leader_line_shape_properties,
        ),
        legend_frame_style: pptx_chart_shape_style(
          import,
          slide,
          chart_resource,
          chart_resource
            .chart_space
            .chart
            .legend
            .as_deref()
            .and_then(|legend| legend.chart_shape_properties.as_deref()),
        )
        .into(),
        chart_area_style: chart_area_style(),
        plot_area_style: pptx_chart_area_shape_style(
          import,
          slide,
          chart_resource,
          chart_resource
            .chart_space
            .chart
            .plot_area
            .shape_properties
            .as_deref(),
        ),
      }
    };
    let style = series_style(&chart);
    let overlays: Vec<_> =
      shared_chart::radial_overlays(&chart_resource.chart_space, radial_options)
        .map(|ring| {
          let style = series_style(&ring);
          (ring, style)
        })
        .collect();
    let mut chart_items = lower_radial_chart_with_overlays(
      ChartFrame {
        x_pt: x,
        y_pt: y,
        width_pt: width,
        height_pt: height,
      },
      &chart,
      automatic_title,
      &style,
      &overlays,
      &Default::default(),
    );
    if !chart_items.is_empty() {
      resolve_chart_background_blip_fill(import, slide, chart_resource, &mut chart_items);
      if let (Some(fill), Some(shared_chart::ChartTitleText::Explicit(title))) = (
        chart_resource
          .chart_space
          .chart
          .title
          .as_deref()
          .and_then(|title| title.chart_shape_properties.as_deref())
          .and_then(
            |properties| match properties.chart_shape_properties_choice2.as_ref() {
              Some(c::ChartShapePropertiesChoice2::BlipFill(fill)) => Some(fill.as_ref()),
              _ => None,
            },
          ),
        chart.title.as_ref(),
      ) {
        insert_chart_title_blip_fill(import, slide, chart_resource, fill, title, &mut chart_items);
      }
      items.extend(chart_items);
      return;
    }
  }

  if let Some((chart, plot_groups)) = shared_chart::cartesian_chart_with_plot_groups(
    &chart_resource.chart_space,
    shared_chart::ChartModelOptions::new(
      shared_chart::ChartHostApplication::Presentation,
      ui_language,
      locales.format_locale(),
    ),
  ) {
    let maximum_series_formatting_index = chart
      .series
      .iter()
      .map(|series| series.formatting_index)
      .max()
      .unwrap_or(0);
    let series_colors = chart
      .series
      .iter()
      .map(|series| {
        series
          .solid_fill
          .and_then(|fill| display_paint_for_chart(import, slide, chart_resource, fill))
          .map(|paint| paint.color)
          .or_else(|| {
            display_color_for_chart_series(
              import,
              slide,
              chart_resource,
              chart_style_id,
              series.formatting_index,
              maximum_series_formatting_index,
            )
          })
          .unwrap_or_default()
      })
      .collect::<Vec<_>>();
    let automatic_line_width_pt = powerpoint_chart_automatic_line_width_pt(
      import,
      slide,
      chart_resource,
      &chart_resource.chart_space,
    );
    let is_planar_bar = |series: &shared_chart::ClusteredColumnSeries<'_>| {
      !series.is_3d
        && matches!(
          series.kind,
          shared_chart::ChartSeriesKind::Column | shared_chart::ChartSeriesKind::Bar
        )
    };
    let bar_stroke = |index| {
      powerpoint_point_stroke_color(chart_style_id, index)
        .map(|color| pptx_chart_subtle_stroke(import, slide, chart_resource, color))
    };
    let automatic_series_marker_strokes = series_colors
      .iter()
      .copied()
      .map(|color| {
        pptx_chart_subtle_stroke(import, slide, chart_resource, diagram_rgb_color(color, 1.0))
      })
      .collect::<Vec<_>>();
    let vary_color_by_category = chart.vary_colors_by_point && chart.series.len() == 1;
    let series_styles = chart
      .series
      .iter()
      .zip(series_colors.iter().zip(&automatic_series_marker_strokes))
      .map(|(series, (&color, subtle_stroke))| {
        let outline = series
          .shape_properties
          .and_then(|properties| properties.outline.as_deref());
        let mut paint =
          pptx_chart_shape_style(import, slide, chart_resource, series.shape_properties);
        if series.kind == shared_chart::ChartSeriesKind::Line && !series.is_3d {
          // The plot and legend use the theme's subtle paint at the series
          // width. Markers retain the theme pen's own width.
          let mut default = match subtle_stroke {
            common::ShapeStyleValue::Unspecified => {
              common::ShapeStyleValue::Paint(common::Stroke {
                color: common_rgb(color, 1.0),
                ..Default::default()
              })
            }
            stroke => stroke.clone(),
          };
          if let common::ShapeStyleValue::Paint(pen) = &mut default {
            pen.width = common::Pt(automatic_line_width_pt);
            pen.cap = Some(common::StrokeCap::Round);
            pen.join = Some(common::StrokeJoin::Round);
          }
          paint.stroke = pptx_chart_stroke_over_base(&default, paint.stroke, outline);
        } else if is_planar_bar(series)
          && let Some(default) = bar_stroke(series.formatting_index)
        {
          paint.stroke = pptx_chart_stroke_over_base(&default, paint.stroke, outline);
        }
        paint
      })
      .collect::<Vec<_>>();
    let series_marker_styles = chart
      .series
      .iter()
      .enumerate()
      .map(|(series_index, series)| {
        let style = pptx_chart_shape_style(
          import,
          slide,
          chart_resource,
          series
            .marker
            .and_then(|marker| marker.chart_shape_properties.as_deref()),
        );
        crate::pptx::chart::normalize_chart_marker_shape_style(
          series.marker,
          style,
          automatic_series_marker_strokes.get(series_index),
        )
      })
      .collect::<Vec<_>>();
    let automatic_series_fills = chart
      .series
      .iter()
      .enumerate()
      .map(|(series_index, series)| {
        pptx_automatic_chart_fill_style(
          import,
          slide,
          chart_resource,
          chart_style_id,
          series.is_3d,
          series_colors.get(series_index).copied().unwrap_or_default(),
        )
      })
      .collect::<Vec<_>>();
    let chart_effect_resolver = PptxImageEffectColorResolver {
      import,
      slide: Some(slide),
      chart_resource: Some(chart_resource),
      placeholder_color: Some(&Color::Scheme(SchemeColor {
        value: a::SchemeColorValues::Dark1,
        transformations: Vec::new(),
      })),
    };
    let chart_format_scheme = chart_format_scheme(import, slide, chart_resource);
    let data_point_effect_style = shared_chart::chart_shape_effects_from_theme_style(
      shared_chart::automatic_chart_data_point_effect_style_index(chart_style_id)
        .and_then(|index| chart_format_scheme?.get_effect_style_source(index)),
      &chart_effect_resolver,
    );
    let series_effect_styles = chart
      .series
      .iter()
      .map(|series| {
        shared_chart::chart_shape_effects_from_properties(
          series.shape_properties,
          &chart_effect_resolver,
        )
      })
      .collect::<Vec<_>>();
    let series_marker_effect_styles = chart
      .series
      .iter()
      .map(|series| {
        shared_chart::chart_shape_effects_from_properties(
          series
            .marker
            .and_then(|marker| marker.chart_shape_properties.as_deref()),
          &chart_effect_resolver,
        )
      })
      .collect::<Vec<_>>();
    let count = chart.series.len();
    let mut series_point_styles = Vec::with_capacity(count);
    let mut series_point_marker_styles = Vec::with_capacity(count);
    let mut series_point_effect_styles = Vec::with_capacity(count);
    let mut series_point_marker_effect_styles = Vec::with_capacity(count);
    for ((series, series_paint), marker_paint) in chart
      .series
      .iter()
      .zip(&series_styles)
      .zip(&series_marker_styles)
    {
      let inherits_bar_stroke = is_planar_bar(series) && matches!(chart_style_id, 9..=16 | 33..=40);
      let varies_stroke_by_point =
        inherits_bar_stroke && chart_style_id == 34 && vary_color_by_category;
      let series_outline = series
        .shape_properties
        .and_then(|properties| properties.outline.as_deref());
      // Resolve sparse dPt indices once for shape, marker and effect paint.
      // The last entry for each valid index wins.
      let size = series.values.len();
      let mut indexed = vec![None; size];
      for point in series.data_points {
        if let Ok(index) = usize::try_from(point.index.val)
          && let Some(slot) = indexed.get_mut(index)
        {
          *slot = Some(point);
        }
      }
      let mut points = Vec::with_capacity(size);
      let mut markers = Vec::with_capacity(size);
      let mut effects = Vec::with_capacity(size);
      let mut marker_effects = Vec::with_capacity(size);
      for (point_index, point) in indexed.into_iter().enumerate() {
        let properties = point.and_then(|point| point.chart_shape_properties.as_deref());
        let marker = point.and_then(|point| point.marker.as_deref());
        let paint = (point.is_some() || varies_stroke_by_point).then(|| {
          let mut paint = pptx_chart_shape_style(import, slide, chart_resource, properties);
          let outline = properties.and_then(|properties| properties.outline.as_deref());
          if properties.is_some()
            && !series.is_3d
            && series.kind == shared_chart::ChartSeriesKind::Column
          {
            // An explicit point shape, even an empty spPr, starts from
            // the chart style rather than the series' direct formatting.
            let (index, last) = if vary_color_by_category {
              (point_index, series.values.len().saturating_sub(1))
            } else {
              (series.formatting_index, maximum_series_formatting_index)
            };
            if matches!(paint.fill, common::ShapeStyleValue::Unspecified)
              && let Some(color) = display_color_for_chart_series(
                import,
                slide,
                chart_resource,
                chart_style_id,
                index,
                last,
              )
            {
              paint.fill = pptx_automatic_chart_fill_style(
                import,
                slide,
                chart_resource,
                chart_style_id,
                false,
                color,
              );
            }
            let base = bar_stroke(index).unwrap_or(common::ShapeStyleValue::NoPaint);
            paint.stroke = pptx_chart_stroke_over_base(&base, paint.stroke, outline);
          } else if varies_stroke_by_point && let Some(base) = bar_stroke(point_index) {
            let inherited =
              pptx_chart_axis_stroke(import, slide, chart_resource, series_outline, &base);
            paint.stroke = pptx_chart_stroke_over_base(&inherited, paint.stroke, outline);
          } else if inherits_bar_stroke && outline.is_some() {
            paint.stroke = pptx_chart_stroke_over_base(&series_paint.stroke, paint.stroke, outline);
          }
          paint
        });
        markers.push(marker.map(|marker| {
          let style = pptx_chart_shape_style(
            import,
            slide,
            chart_resource,
            marker.chart_shape_properties.as_deref(),
          );
          crate::pptx::chart::normalize_chart_marker_shape_style(
            Some(marker),
            style,
            Some(
              paint
                .as_ref()
                .map(|point| &point.stroke)
                .filter(|stroke| !matches!(stroke, common::ShapeStyleValue::Unspecified))
                .unwrap_or(&marker_paint.stroke),
            ),
          )
        }));
        points.push(paint);
        effects.push(properties.map(|properties| {
          shared_chart::chart_shape_effects_from_properties(
            Some(properties),
            &chart_effect_resolver,
          )
        }));
        marker_effects.push(marker.map(|marker| {
          shared_chart::chart_shape_effects_from_properties(
            marker.chart_shape_properties.as_deref(),
            &chart_effect_resolver,
          )
        }));
      }
      series_point_styles.push(points);
      series_point_marker_styles.push(markers);
      series_point_effect_styles.push(effects);
      series_point_marker_effect_styles.push(marker_effects);
    }
    let series_point_colors = chart
      .series
      .iter()
      .map(|series| {
        if !vary_color_by_category {
          return vec![None; series.values.len()];
        }
        let maximum_point_index = series.values.len().saturating_sub(1);
        (0..series.values.len())
          .map(|point_index| {
            display_color_for_chart_series(
              import,
              slide,
              chart_resource,
              chart_style_id,
              point_index,
              maximum_point_index,
            )
          })
          .collect()
      })
      .collect::<Vec<_>>();
    let automatic_series_point_fills = chart
      .series
      .iter()
      .enumerate()
      .map(|(series_index, series)| {
        series_point_colors
          .get(series_index)
          .map(|colors| {
            colors
              .iter()
              .map(|color| {
                color.map(|color| {
                  pptx_automatic_chart_fill_style(
                    import,
                    slide,
                    chart_resource,
                    chart_style_id,
                    series.is_3d,
                    color,
                  )
                })
              })
              .collect()
          })
          .unwrap_or_default()
      })
      .collect::<Vec<_>>();
    let automatic_series_point_marker_strokes = series_point_colors
      .iter()
      .map(|colors| {
        colors
          .iter()
          .map(|color| {
            color.map(|color| {
              pptx_chart_subtle_stroke(import, slide, chart_resource, diagram_rgb_color(color, 1.0))
            })
          })
          .collect()
      })
      .collect::<Vec<_>>();
    let scatter_decoration_stroke = chart
      .series
      .iter()
      .any(|series| {
        series.kind == shared_chart::ChartSeriesKind::Scatter
          && (!series.trendlines.is_empty() || !series.error_bars.is_empty())
      })
      .then(|| {
        let color = Color::Scheme(SchemeColor {
          value: a::SchemeColorValues::Text1,
          transformations: Vec::new(),
        });
        let color = display_paint_for_chart_color(import, slide, chart_resource, &color)
          .map_or(common_rgb(RgbColor::default(), 1.0), |paint| {
            common_rgb(paint.color, paint.opacity)
          });
        common::ShapeStyleValue::Paint(common::Stroke {
          width: common::Pt(0.75),
          color,
          ..Default::default()
        })
      });
    let decoration_style = |properties: Option<&c::ChartShapeProperties>, use_scatter_stroke| {
      let mut style = pptx_chart_shape_style(import, slide, chart_resource, properties);
      if let Some(base) = scatter_decoration_stroke
        .as_ref()
        .filter(|_| use_scatter_stroke)
      {
        style.stroke = pptx_chart_stroke_over_base(
          base,
          style.stroke,
          properties.and_then(|properties| properties.outline.as_deref()),
        );
      }
      style
    };
    let trendline_styles = chart
      .series
      .iter()
      .map(|series| {
        series
          .trendlines
          .iter()
          .map(|trendline| {
            decoration_style(
              trendline.chart_shape_properties.as_deref(),
              series.kind == shared_chart::ChartSeriesKind::Scatter
                && trendline
                  .trendline_type
                  .val
                  .unwrap_or(c::TrendlineValues::Linear)
                  == c::TrendlineValues::Linear,
            )
          })
          .collect()
      })
      .collect::<Vec<_>>();
    let trendline_label_styles = chart
      .series
      .iter()
      .map(|series| {
        series
          .trendlines
          .iter()
          .map(|trendline| {
            (series.kind == shared_chart::ChartSeriesKind::Scatter
              && trendline
                .trendline_type
                .val
                .unwrap_or(c::TrendlineValues::Linear)
                == c::TrendlineValues::Linear
              && super::chart::trendline_label::is_displayed(trendline, None))
            .then(|| {
              chart_text_style(
                chart_text_context,
                trendline
                  .trendline_label
                  .as_deref()
                  .and_then(|label| label.text_properties.as_deref()),
                POWERPOINT_CHART_LABEL_FALLBACK,
                None,
              )
            })
          })
          .collect()
      })
      .collect();
    let error_bar_styles = chart
      .series
      .iter()
      .map(|series| {
        series
          .error_bars
          .iter()
          .map(|error_bars| {
            decoration_style(
              error_bars.shape_properties,
              series.kind == shared_chart::ChartSeriesKind::Scatter,
            )
          })
          .collect()
      })
      .collect::<Vec<_>>();
    let group_decoration_styles = chart
      .group_decorations
      .iter()
      .map(|group| {
        CartesianChartGroupDecorationStyle::from_group(group, |properties| {
          pptx_chart_shape_style(import, slide, chart_resource, properties)
        })
      })
      .collect::<Vec<_>>();
    let surface_band_colors = chart
      .surface_groups
      .iter()
      .map(|group| {
        group
          .band_fills
          .iter()
          .filter_map(|fill| {
            display_paint_for_chart(import, slide, chart_resource, fill.fill)
              .map(|paint| (fill.index, paint.color))
          })
          .collect()
      })
      .collect();
    if series_colors.len() == chart.series.len() {
      let title_properties = chart_resource
        .chart_space
        .chart
        .title
        .as_deref()
        .and_then(|title| title.text_properties.as_deref());
      let title = chart_resource.chart_space.chart.title.as_deref();
      let title_shape_properties = chart_resource
        .chart_space
        .chart
        .title
        .as_deref()
        .and_then(|title| title.chart_shape_properties.as_deref());
      let mut title_frame_style =
        pptx_chart_shape_style(import, slide, chart_resource, title_shape_properties);
      let title_blip_fill = title_shape_properties.and_then(|properties| {
        match properties.chart_shape_properties_choice2.as_ref() {
          Some(c::ChartShapePropertiesChoice2::BlipFill(fill)) => {
            // Image placement uses the final text position below.
            title_frame_style.fill = common::ShapeStyleValue::NoPaint;
            Some(fill.as_ref())
          }
          _ => None,
        }
      });
      let value_label_properties = chart
        .value_axis
        .and_then(|axis| axis.text_properties.as_deref());
      let category_label_properties = chart
        .category_axis
        .and_then(|axis| axis.text_properties.as_deref())
        .or_else(|| {
          chart
            .date_axis
            .and_then(|axis| axis.text_properties.as_deref())
        })
        .or_else(|| {
          chart
            .horizontal_value_axis
            .and_then(|axis| axis.text_properties.as_deref())
        });
      let label_properties = value_label_properties.or(category_label_properties);
      let legend_properties = chart_resource
        .chart_space
        .chart
        .legend
        .as_deref()
        .and_then(|legend| legend.text_properties.as_deref());
      let data_label_properties = chart.data_label_text_properties;
      let series_label_properties = chart
        .axis_sets
        .iter()
        .find_map(|axes| axes.series_axis?.text_properties.as_deref())
        .or(label_properties);
      let category_axis_title_style = powerpoint_chart_axis_title_style(
        chart_text_context,
        shared_chart::category_axis_title_source(&chart),
      );
      let value_axis_title_style = powerpoint_chart_axis_title_style(
        chart_text_context,
        shared_chart::value_axis_title_source(&chart),
      );
      let additional_axis_title_styles = chart
        .additional_axis_titles
        .iter()
        .map(|title| {
          powerpoint_chart_axis_title_style(
            chart_text_context,
            Some((title.source, title.automatic_rotation_deg)),
          )
        })
        .collect();
      let data_label_style = chart_text_style(
        chart_text_context,
        data_label_properties,
        POWERPOINT_CHART_LABEL_FALLBACK,
        None,
      );
      let (data_label_styles, data_label_rich_text_styles): (Vec<_>, Vec<_>) = chart
        .series
        .iter()
        .map(|series| {
          chart_data_label_host_styles(chart_text_context, &series.data_labels, &data_label_style)
        })
        .unzip();
      let value_gridline_properties = chart
        .value_axis
        .and_then(|axis| axis.major_gridlines.as_deref())
        .and_then(|gridlines| gridlines.chart_shape_properties.as_deref());
      // The Office 2010 style extension retains the shaded axis pen even
      // when the package uses the modern defaults for omitted switches.
      let shaded_axis_pen = chart_resource.legacy_defaults
        || matches!(
          chart_resource.chart_space.chart_space_choice.as_ref(),
          Some(c::ChartSpaceChoice::C14Style(_))
        );
      let axis_theme_stroke = pptx_chart_subtle_stroke(
        import,
        slide,
        chart_resource,
        Color::Scheme(SchemeColor {
          value: if chart_style_id <= 32 {
            a::SchemeColorValues::Text1
          } else {
            a::SchemeColorValues::Dark1
          },
          transformations: if shaded_axis_pen {
            vec![ColorTransformation {
              kind: ColorTransformationKind::Tint,
              value: Some(75000),
            }]
          } else {
            Vec::new()
          },
        }),
      );
      let axis_theme_pen = match &axis_theme_stroke {
        common::ShapeStyleValue::Paint(pen) => Some(pen),
        _ => None,
      };
      let automatic_gridline_pen =
        axis_theme_pen.filter(|_| chart.series.iter().all(is_planar_bar));
      let gridline_color = value_gridline_properties
        .and_then(shared_chart::chart_shape_outline_solid_fill)
        .and_then(|fill| display_paint_for_chart(import, slide, chart_resource, fill))
        .map(|paint| paint.color)
        .or(automatic_gridline_pen.map(|pen| RgbColor {
          r: pen.color.r,
          g: pen.color.g,
          b: pen.color.b,
        }))
        .unwrap_or(RgbColor {
          r: 134,
          g: 134,
          b: 134,
        });
      let value_gridline_width_pt = value_gridline_properties
        .and_then(|properties| properties.outline.as_deref())
        .and_then(|outline| {
          outline
            .width
            .map(pptx_chart_outline_width_pt)
            .or(axis_theme_pen.map(|pen| pen.width.0))
        })
        .or(automatic_gridline_pen.map(|pen| pen.width.0));
      let horizontal_axis = chart
        .category_axis
        .and_then(|axis| axis.chart_shape_properties.as_deref())
        .or_else(|| {
          chart
            .date_axis
            .and_then(|axis| axis.chart_shape_properties.as_deref())
        })
        .or_else(|| {
          chart
            .horizontal_value_axis
            .and_then(|axis| axis.chart_shape_properties.as_deref())
        });
      let planar_axis_strokes = [
        horizontal_axis,
        chart
          .value_axis
          .and_then(|axis| axis.chart_shape_properties.as_deref()),
      ]
      .map(|properties| {
        pptx_chart_axis_stroke(
          import,
          slide,
          chart_resource,
          properties.and_then(|pr| pr.outline.as_deref()),
          &axis_theme_stroke,
        )
      });
      let mut chart_items = lower_clustered_column_chart(
        ChartFrame {
          x_pt: x,
          y_pt: y,
          width_pt: width,
          height_pt: height,
        },
        &chart,
        automatic_title,
        &ClusteredColumnStyle {
          print_scale: 1.0,
          layout_profile: ChartLayoutProfile::PowerPoint,
          plot_groups,
          fixed_output_raster_dpi: fixed_output.raster_dpi,
          chartsheet: false,
          worksheet_category_layout: None,
          pivot_field_buttons: None,
          worksheet_pattern_offset: None,
          excel_2007_chart_defaults: false,
          chart_style_id: shared_chart::chart_style_id(&chart_resource.chart_space).unwrap_or(2),
          modern_excel_profile: false,
          stroke_scale: 1.0,
          automatic_line_width_pt,
          has_explicit_title: chart_resource
            .chart_space
            .chart
            .title
            .as_deref()
            .is_some_and(|title| title.chart_text.is_some()),
          title_top_adjustment_ratio: 0.0,
          title: powerpoint_chart_title_style(
            chart_text_context,
            title,
            chart.title.as_ref(),
            automatic_title,
          ),
          title_rich_style: chart
            .title_rich_text
            .and_then(|rich| chart_title_rich_style(chart_text_context, title_properties, rich)),
          title_frame_style: title_frame_style.into(),
          table_border: None,
          table_label_fill: None,
          table_label: chart
            .data_table
            .and_then(|table| table.text_properties.as_deref())
            .map(|properties| {
              let mut label = chart_text_style(
                chart_text_context,
                Some(properties),
                POWERPOINT_CHART_LABEL_FALLBACK,
                None,
              );
              // Generated table captions use glyph advances without kerning
              // unless their DrawingML run properties request it.
              label.kerning_minimum_size_pt.get_or_insert(f32::INFINITY);
              Arc::new(label)
            }),
          label: chart_text_style(
            chart_text_context,
            label_properties,
            POWERPOINT_CHART_LABEL_FALLBACK,
            None,
          ),
          legend: chart_text_style(
            chart_text_context,
            legend_properties,
            POWERPOINT_CHART_LABEL_FALLBACK,
            None,
          ),
          legend_entry_styles: Default::default(),
          category_axis_title: category_axis_title_style,
          value_axis_title: value_axis_title_style,
          additional_axis_titles: additional_axis_title_styles,
          category_label: chart_text_style(
            chart_text_context,
            category_label_properties,
            POWERPOINT_CHART_LABEL_FALLBACK,
            None,
          ),
          worksheet_scatter_x_label: None,
          value_label: chart_text_style(
            chart_text_context,
            value_label_properties,
            POWERPOINT_CHART_LABEL_FALLBACK,
            None,
          ),
          secondary_value_axis: None,
          series_label: chart_text_style(
            chart_text_context,
            series_label_properties,
            POWERPOINT_CHART_LABEL_FALLBACK,
            None,
          ),
          data_label: data_label_style,
          data_label_styles,
          data_label_rich_text_styles,
          data_label_leader_line_styles: chart
            .series
            .iter()
            .map(|series| {
              series
                .data_labels
                .iter()
                .map(|label| {
                  pptx_chart_shape_style(
                    import,
                    slide,
                    chart_resource,
                    label.leader_line_shape_properties,
                  )
                })
                .collect()
            })
            .collect(),
          gridline_color,
          value_gridline_width_pt,
          value_major_gridline_stroke: pptx_chart_shape_style(
            import,
            slide,
            chart_resource,
            value_gridline_properties,
          )
          .stroke,
          planar_axis_strokes,
          axis_line_width_pt: None,
          category_axis_line_color: None,
          value_axis_line_color: None,
          category_major_gridline: None,
          category_minor_gridline: None,
          value_minor_gridline: None,
          category_major_gridline_stroke: None,
          category_minor_gridline_stroke: None,
          worksheet_3d_print: None,
          worksheet_ticks: None,
          worksheet_plot_surface: None,
          worksheet_series_axis: None,
          series_axis_strokes: chart
            .axis_sets
            .iter()
            .map(|axes| {
              let outline = axes
                .series_axis
                .and_then(|axis| axis.chart_shape_properties.as_deref())
                .and_then(|pr| pr.outline.as_deref());
              match pptx_chart_axis_stroke(
                import,
                slide,
                chart_resource,
                outline,
                &axis_theme_stroke,
              ) {
                common::ShapeStyleValue::Paint(pen) => Some(pen),
                common::ShapeStyleValue::NoPaint => None,
                common::ShapeStyleValue::Unspecified => Some(common::Stroke {
                  width: common::Pt(0.75),
                  color: crate::model::common_rgb(gridline_color, 1.0),
                  ..Default::default()
                }),
              }
            })
            .collect(),
          series_colors,
          series_point_colors,
          series_styles,
          series_marker_styles,
          series_point_marker_styles,
          automatic_series_marker_strokes,
          automatic_series_fills,
          automatic_series_point_fills,
          automatic_series_point_marker_strokes,
          data_point_effect_style,
          series_effect_styles,
          series_marker_effect_styles,
          series_point_effect_styles,
          series_point_marker_effect_styles,
          trendline_styles,
          trendline_label_styles,
          error_bar_styles,
          group_decoration_styles,
          series_point_styles,
          surface_band_colors,
          surface_band_styles: Vec::new(),
          data_label_fill_colors: Vec::new(),
          data_label_shape_styles: chart
            .series
            .iter()
            .map(|series| {
              series
                .data_labels
                .iter()
                .map(|label| {
                  label.shape_properties.map(|properties| {
                    Box::new(pptx_chart_shape_style(
                      import,
                      slide,
                      chart_resource,
                      Some(properties),
                    ))
                  })
                })
                .collect()
            })
            .collect(),
          legend_frame_style: pptx_chart_shape_style(
            import,
            slide,
            chart_resource,
            chart_resource
              .chart_space
              .chart
              .legend
              .as_deref()
              .and_then(|legend| legend.chart_shape_properties.as_deref()),
          )
          .into(),
          chart_area_style: chart_area_style(),
          plot_area_style: powerpoint_plot_area_style(
            import,
            slide,
            chart_resource,
            chart_style_id,
            chart.view_3d.is_none() && chart.series.iter().all(|series| !series.is_3d),
          ),
          floor_style: pptx_chart_area_shape_style(
            import,
            slide,
            chart_resource,
            chart_resource
              .chart_space
              .chart
              .floor
              .as_deref()
              .and_then(|floor| floor.shape_properties.as_deref()),
          ),
          side_wall_style: pptx_chart_area_shape_style(
            import,
            slide,
            chart_resource,
            chart_resource
              .chart_space
              .chart
              .side_wall
              .as_deref()
              .and_then(|wall| wall.shape_properties.as_deref()),
          ),
          back_wall_style: pptx_chart_area_shape_style(
            import,
            slide,
            chart_resource,
            chart_resource
              .chart_space
              .chart
              .back_wall
              .as_deref()
              .and_then(|wall| wall.shape_properties.as_deref()),
          ),
        },
      );
      if !chart_items.is_empty() {
        resolve_chart_background_blip_fill(import, slide, chart_resource, &mut chart_items);
        if let (Some(fill), Some(shared_chart::ChartTitleText::Explicit(title))) =
          (title_blip_fill, chart.title.as_ref())
        {
          insert_chart_title_blip_fill(
            import,
            slide,
            chart_resource,
            fill,
            title,
            &mut chart_items,
          );
        }
        items.extend(chart_items);
        return;
      }
    }
  }

  if shared_chart::powerpoint_cartesian_series_all_uncached(&chart_resource.chart_space) {
    let mut area = lower_chart_area(
      ChartFrame {
        x_pt: x,
        y_pt: y,
        width_pt: width,
        height_pt: height,
      },
      &chart_area_style(),
      shared_chart::chart_has_rounded_corners(
        &chart_resource.chart_space,
        shared_chart::ChartHostApplication::Presentation,
      ),
    );
    resolve_chart_background_blip_fill(import, slide, chart_resource, &mut area);
    items.extend(area);
    return;
  }
  let paints = chart_data_point_paints(import, slide, chart_resource);
  let texts =
    shared_chart::fixed_output_texts_for_ui_language(&chart_resource.chart_space, ui_language);
  if paints.is_empty() && texts.is_empty() {
    return;
  }

  let plot_x = x + width * 0.12;
  let plot_y = y + height * 0.12;
  let plot_width = width * 0.76;
  let plot_height = height * 0.76;
  if !paints.is_empty() {
    let point_count = paints.len().max(1) as f32;
    let gap = (plot_width * 0.02).min(6.0);
    let item_width = ((plot_width - gap * (point_count - 1.0)) / point_count).max(1.0);
    // Chart data point fills resolve against c:clrMapOvr, so bg1 maps through
    // the chart color map instead of the slide p:clrMapOvr.
    for (index, paint) in paints.iter().enumerate() {
      items.push(PageItem::Rect(RectItem {
        x_pt: plot_x + index as f32 * (item_width + gap),
        y_pt: plot_y,
        width_pt: item_width,
        height_pt: plot_height,
        fill_color: Some(paint.color),
        fill_opacity: paint.opacity,
        stroke: None,
        stroke_opacity: 1.0,
      }));
    }
  }

  lower_chart_texts(x, y, width, height, texts, items);
}

fn lower_extended_chart(
  import: &PowerPointImport,
  slide: &SlidePersist,
  resource: &super::slide::ExtendedChartResource,
  shape: &Shape,
  offset: DisplayOffset,
  locales: &OfficeLocaleContext,
  items: &mut Vec<PageItem>,
) {
  let ui_language = locales.ui_language();
  let default_document_language = locales.default_document_language();
  let frame = ChartFrame {
    x_pt: offset.x_pt(shape.position.x),
    y_pt: offset.y_pt(shape.position.y),
    width_pt: offset.width_pt(shape.size.cx),
    height_pt: offset.height_pt(shape.size.cy),
  };
  // A missing ChartEx title is an application-generated UI resource. Its
  // fallback face follows that resource language; cached labels and values
  // remain document content and use the authoring-language theme fallback.
  let theme = slide_theme(import, slide);
  let resolve_font = |placeholder, language| {
    theme
      .and_then(|theme| {
        theme
          .font_scheme
          .resolve_font_for_language(placeholder, language)
      })
      .or_else(|| import.resolve_theme_font_for_language(placeholder, language))
  };
  let title_language = ui_language.or(default_document_language);
  let title_font = resolve_font("+mn-lt", title_language).unwrap_or("Liberation Sans");
  let label_font = resolve_font("+mn-lt", default_document_language).unwrap_or("Liberation Sans");
  let title_east_asia_font = resolve_font("+mn-ea", title_language);
  let label_east_asia_font = resolve_font("+mn-ea", default_document_language);
  let title_style = TextStyle {
    font_family: Some(Arc::from(title_font)),
    east_asia_font_family: title_east_asia_font.map(Arc::from),
    font_size_pt: 14.0,
    bold: true,
    ..TextStyle::default()
  };
  let label_style = TextStyle {
    font_family: Some(Arc::from(label_font)),
    east_asia_font_family: label_east_asia_font.map(Arc::from),
    font_size_pt: 9.0,
    ..TextStyle::default()
  };
  let chart_styles = resource
    .style_resources
    .iter()
    .map(|resource| resource.style.clone())
    .collect::<Vec<_>>();
  let color_styles = resource
    .color_style_resources
    .iter()
    .map(|resource| resource.colors.clone())
    .collect::<Vec<_>>();
  items.extend(crate::render::chartex::lower_extended_chart(
    &resource.chart_space,
    crate::render::chartex::ChartExRenderOptions {
      host: crate::render::chartex::ChartExHost::PowerPoint,
      frame,
      title_style,
      label_style,
      ui_language,
      theme: pptx_chartex_theme(import, slide),
      resources: crate::render::chartex::ChartExStyleResources {
        chart_styles: &chart_styles,
        color_styles: &color_styles,
      },
    },
    None,
  ));
}

fn resolve_chart_background_blip_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  items: &mut Vec<PageItem>,
) {
  let Some(c::ShapePropertiesChoice2::BlipFill(fill)) = chart_resource
    .chart_space
    .shape_properties
    .as_deref()
    .and_then(|properties| properties.shape_properties_choice2.as_ref())
  else {
    return;
  };
  let Some(blip) = fill.blip.as_deref() else {
    return;
  };
  let Some(resource) = blip
    .embed
    .as_deref()
    .and_then(|id| chart_resource.image_resources.get(id))
  else {
    return;
  };
  // Both chart lowerers emit the chart-area fill first. Its resolved bounds
  // own the image frame, while the authored blip owns crop, stretch and tile
  // settings. Keep a separate outline in place above the resolved image.
  let Some(PageItem::Path(path)) = items.first() else {
    return;
  };
  if !matches!(path.fill, common::Fill::Image { .. }) {
    return;
  }
  let images = blip_fill_image_items_from_resource(
    import,
    slide,
    fill,
    blip,
    resource,
    None,
    ImageFillPlacement {
      frame: TextFrame {
        x_pt: path.bounds.origin.x.0,
        y_pt: path.bounds.origin.y.0,
        width_pt: path.bounds.size.width.0,
        height_pt: path.bounds.size.height.0,
      },
      rotation_deg: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      crop_bitmap: false,
      clip_path: path.commands.clone(),
      alt_text: None,
      hyperlink_url: None,
    },
  );
  if images.is_empty() {
    return;
  }
  if let PageItem::Path(path) = &mut items[0] {
    path.fill = common::Fill::None;
  }
  items.splice(0..0, images.into_iter().map(PageItem::Image));
}

fn insert_chart_title_blip_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  fill: &a::BlipFill,
  title: &str,
  items: &mut Vec<PageItem>,
) {
  let Some(blip) = fill.blip.as_deref() else {
    return;
  };
  let Some(relationship_id) = blip.embed.as_deref() else {
    return;
  };
  let Some(resource) = chart_resource.image_resources.get(relationship_id) else {
    return;
  };
  let Some((title_index, text)) = items
    .iter()
    .enumerate()
    .find_map(|(index, item)| match item {
      PageItem::Text(text) if text.text == title => Some((index, text)),
      _ => None,
    })
  else {
    return;
  };
  let mut metrics = TextMetrics::new();
  let text_width = metrics.measure_text(&text.text, &text.style);
  let horizontal_padding = text.style.font_size_pt * 0.162;
  let vertical_padding = text.style.font_size_pt * 0.092;
  let frame = TextFrame {
    x_pt: text.x_pt - horizontal_padding,
    y_pt: text.y_pt - vertical_padding,
    width_pt: text_width + horizontal_padding * 2.0,
    height_pt: text.line_height_pt + vertical_padding * 2.0,
  };
  let images = blip_fill_image_items_from_resource(
    import,
    slide,
    fill,
    blip,
    resource,
    None,
    ImageFillPlacement {
      frame,
      rotation_deg: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      crop_bitmap: false,
      clip_path: Vec::new(),
      alt_text: None,
      hyperlink_url: None,
    },
  )
  .into_iter()
  .map(PageItem::Image);
  items.splice(title_index..title_index, images);
}

#[derive(Clone, Copy)]
struct ChartTextStyleContext<'a> {
  import: &'a PowerPointImport,
  slide: &'a SlidePersist,
  default_properties: Option<&'a c::TextProperties>,
  font_override: Option<&'a ThemeFontScheme>,
  theme_language: Option<&'a str>,
  generated_title: bool,
}

impl ChartTextStyleContext<'_> {
  fn theme_font(&self, typeface: &str) -> Option<&str> {
    if self.generated_title {
      let slide_fonts = self
        .import
        .get_theme_for_slide(Some(self.slide))
        .map(|theme| &theme.font_scheme);
      return [self.font_override, slide_fonts]
        .into_iter()
        .flatten()
        .find_map(|fonts| {
          fonts
            .supplemental_font_for_language(typeface, self.theme_language)
            .or_else(|| fonts.resolve_font(typeface))
        });
    }
    resolve_theme_font_face(
      self.import,
      Some(self.slide),
      self.font_override,
      typeface,
      self.theme_language,
    )
  }
}

fn powerpoint_chart_title_style(
  mut context: ChartTextStyleContext<'_>,
  source: Option<&c::Title>,
  title: Option<&shared_chart::ChartTitleText>,
  automatic_text: &str,
) -> TextStyle {
  context.generated_title = matches!(title, Some(shared_chart::ChartTitleText::Automatic));
  // The localized placeholder materializes a Japanese or Korean run when
  // it contains kana or Hangul. Han-only titles retain the authoring script.
  let language = context
    .generated_title
    .then(|| {
      automatic_text.chars().find_map(|ch| match ch.script() {
        Script::Hiragana | Script::Katakana => Some("ja-JP"),
        Script::Hangul => Some("ko-KR"),
        _ => None,
      })
    })
    .flatten();
  context.theme_language = language.or(context.theme_language);
  let rich = source.and_then(chart_title_rich_text);
  let (context, properties, fallback) = powerpoint_chart_title_defaults(
    context,
    source.and_then(|title| title.text_properties.as_deref()),
    rich,
  );
  let mut style = chart_text_style(context, properties, fallback, source);
  if let Some(language) = language {
    style.language = Some(Arc::from(language));
  }
  style
}

#[derive(Clone, Copy)]
struct ChartTextFallback {
  font_family: Option<&'static str>,
  size_pt: f32,
  bold: bool,
  automatic_title_scale: bool,
}

const POWERPOINT_CHART_TITLE_FALLBACK: ChartTextFallback = ChartTextFallback {
  font_family: None,
  size_pt: 18.0,
  bold: true,
  automatic_title_scale: true,
};
const POWERPOINT_UNSTYLED_RICH_TITLE_FALLBACK: ChartTextFallback = ChartTextFallback {
  font_family: Some("Arial"),
  size_pt: 18.0,
  bold: false,
  automatic_title_scale: false,
};
const POWERPOINT_CHART_LABEL_FALLBACK: ChartTextFallback = ChartTextFallback {
  // PowerPoint's built-in chart styles use 10 pt for unformatted labels.
  // Chart-space and element text properties override this default.
  font_family: None,
  size_pt: 10.0,
  bold: false,
  automatic_title_scale: false,
};
const POWERPOINT_CHART_AXIS_TITLE_FALLBACK: ChartTextFallback = ChartTextFallback {
  font_family: None,
  size_pt: 12.0,
  bold: true,
  automatic_title_scale: false,
};
const POWERPOINT_AUTOMATIC_CHART_TITLE_SCALE: f32 = 1.2;

fn chart_title_rich_text(title: &c::Title) -> Option<&c::RichText> {
  match title.chart_text.as_deref()?.chart_text_choice.as_ref()? {
    c::ChartTextChoice::RichText(rich) => Some(rich),
    _ => None,
  }
}

fn chart_title_rich_defaults(rich: &c::RichText) -> impl Iterator<Item = &a::DefaultRunProperties> {
  let list = rich.list_style.as_deref();
  [
    list.and_then(|style| {
      style
        .default_paragraph_properties
        .as_deref()?
        .default_run_properties
        .as_deref()
    }),
    list.and_then(|style| {
      style
        .level1_paragraph_properties
        .as_deref()?
        .default_run_properties
        .as_deref()
    }),
    rich.paragraph.first().and_then(|paragraph| {
      paragraph
        .paragraph_properties
        .as_deref()?
        .default_run_properties
        .as_deref()
    }),
  ]
  .into_iter()
  .flatten()
}

fn powerpoint_chart_title_defaults<'a>(
  mut context: ChartTextStyleContext<'a>,
  properties: Option<&'a c::TextProperties>,
  rich: Option<&c::RichText>,
) -> (
  ChartTextStyleContext<'a>,
  Option<&'a c::TextProperties>,
  ChartTextFallback,
) {
  if rich.is_some_and(|rich| chart_title_rich_defaults(rich).next().is_none()) {
    // A rich title without a paragraph default starts with the Office text
    // body's Arial/18pt style. A direct run can format that text. Even an
    // empty defRPr enables the chart's automatic title style and txPr.
    context.default_properties = None;
    (context, None, POWERPOINT_UNSTYLED_RICH_TITLE_FALLBACK)
  } else {
    (context, properties, POWERPOINT_CHART_TITLE_FALLBACK)
  }
}

fn chart_text_style(
  context: ChartTextStyleContext<'_>,
  properties: Option<&c::TextProperties>,
  fallback: ChartTextFallback,
  rich_title: Option<&c::Title>,
) -> TextStyle {
  fn east_asian_typeface(font: Option<&a::EastAsianFont>) -> Option<&str> {
    font
      .and_then(|font| font.typeface.as_deref())
      .filter(|name| !name.is_empty())
  }

  let rich = rich_title.and_then(chart_title_rich_text);
  let title_has_explicit_size = properties.is_some_and(|properties| {
    properties
      .paragraph
      .iter()
      .filter_map(|paragraph| paragraph.paragraph_properties.as_deref())
      .filter_map(|paragraph| paragraph.default_run_properties.as_deref())
      .any(|properties| properties.font_size.is_some())
  }) || rich
    .is_some_and(|rich| chart_title_rich_defaults(rich).any(|p| p.font_size.is_some()))
    || rich
      .and_then(|rich| rich.paragraph.first())
      .is_some_and(|paragraph| {
        paragraph
          .paragraph_choice
          .iter()
          .any(|choice| match choice {
            a::ParagraphChoice::Run(run) => run
              .run_properties
              .as_deref()
              .is_some_and(|properties| properties.font_size.is_some()),
            a::ParagraphChoice::Field(field) => field
              .run_properties
              .as_deref()
              .is_some_and(|properties| properties.font_size.is_some()),
            _ => false,
          })
      });
  let mut style = TextStyle {
    embedded_fonts: context.import.embedded_fonts.clone(),
    font_family: Some(Arc::from(
      fallback
        .font_family
        .or_else(|| context.theme_font("+mn-lt"))
        .unwrap_or("Liberation Sans"),
    )),
    font_size_pt: fallback.size_pt,
    bold: fallback.bold,
    use_windows_font_metrics: true,
    ..TextStyle::default()
  };
  let mut east_asian_font = None;
  for text_properties in [context.default_properties, properties]
    .into_iter()
    .flatten()
  {
    if let Some(default_run_properties) = text_properties
      .paragraph
      .iter()
      .filter_map(|paragraph| paragraph.paragraph_properties.as_deref())
      .find_map(|paragraph| paragraph.default_run_properties.as_deref())
    {
      apply_default_run_properties(
        context.import,
        Some(context.slide),
        context.font_override,
        default_run_properties,
        &mut style,
      );
      east_asian_font =
        east_asian_typeface(default_run_properties.east_asian_font.as_ref()).or(east_asian_font);
    }
  }
  if let Some(rich) = rich
    && let Some(paragraph) = rich.paragraph.first()
  {
    for properties in chart_title_rich_defaults(rich) {
      apply_default_run_properties(
        context.import,
        Some(context.slide),
        context.font_override,
        properties,
        &mut style,
      );
      east_asian_font =
        east_asian_typeface(properties.east_asian_font.as_ref()).or(east_asian_font);
    }
    if let Some(properties) = paragraph
      .paragraph_choice
      .iter()
      .find_map(|choice| match choice {
        a::ParagraphChoice::Run(run) => run.run_properties.as_deref(),
        a::ParagraphChoice::Field(field) => field.run_properties.as_deref(),
        a::ParagraphChoice::Break(_)
        | a::ParagraphChoice::TextMath(_)
        | a::ParagraphChoice::AlternateContent(_) => None,
      })
    {
      apply_run_common(
        context.import,
        Some(context.slide),
        context.font_override,
        RunCommon {
          language: properties.language.as_deref(),
          font_size: properties.font_size,
          kerning: properties.kerning,
          bold: properties.bold.as_ref().map(|value| value.as_bool()),
          italic: properties.italic.as_ref().map(|value| value.as_bool()),
          underline: properties.underline,
          strike: properties.strike,
          capital: properties.capital,
          spacing: properties.spacing,
          baseline: properties.baseline,
          latin_font: properties.latin_font.as_ref(),
          east_asian_font: properties.east_asian_font.as_ref(),
          complex_script_font: properties.complex_script_font.as_ref(),
          symbol_font: properties.symbol_font.as_ref(),
        },
        &mut style,
      );
      east_asian_font =
        east_asian_typeface(properties.east_asian_font.as_ref()).or(east_asian_font);
      if let Some(fill) = properties.run_properties_choice1.as_ref() {
        apply_text_fill(context.import, Some(context.slide), fill, &mut style);
      }
      if let Some(effect) = properties.run_properties_choice2.as_ref() {
        style.drawingml_text_effects =
          drawingml_run_effects(context.import, Some(context.slide), effect);
      }
    }
  }
  if let Some(typeface) = context.theme_font(east_asian_font.unwrap_or("+mn-ea")) {
    style.east_asia_font_family = Some(Arc::from(typeface));
  }
  if style.complex_font_family.is_none() && fallback.font_family.is_none() {
    let complex_context = ChartTextStyleContext {
      theme_language: style.language.as_deref().or(context.theme_language),
      ..context
    };
    style.complex_font_family = complex_context.theme_font("+mn-cs").map(Arc::from);
  }
  if fallback.automatic_title_scale
    && !title_has_explicit_size
    && let Some(effect_font_size_pt) = &mut style.drawingml_nominal_font_size_pt
  {
    // PowerPoint's automatic chart-title style promotes the chart-space text
    // default by 120%. A direct title txPr or rich run size replaces that
    // automatic style size rather than being scaled again.
    style.font_size_pt *= POWERPOINT_AUTOMATIC_CHART_TITLE_SCALE;
    *effect_font_size_pt *= POWERPOINT_AUTOMATIC_CHART_TITLE_SCALE;
  }
  style.drawingml_nominal_font_size_pt = Some(style.font_size_pt);
  style.font_size_pt = units::quantize_points_to_office_print_grid(style.font_size_pt);
  style
}

fn powerpoint_chart_axis_title_style(
  context: ChartTextStyleContext<'_>,
  source: Option<(&c::Title, f32)>,
) -> TextStyle {
  let Some((title, automatic_rotation_deg)) = source else {
    return chart_text_style(context, None, POWERPOINT_CHART_AXIS_TITLE_FALLBACK, None);
  };
  let mut style = chart_text_style(
    context,
    title.text_properties.as_deref(),
    POWERPOINT_CHART_AXIS_TITLE_FALLBACK,
    Some(title),
  );
  style.rotation_deg =
    shared_chart::title_rotation_degrees(title).unwrap_or(automatic_rotation_deg);
  style
}

fn chart_title_rich_style(
  context: ChartTextStyleContext<'_>,
  title_properties: Option<&c::TextProperties>,
  rich: &c::RichText,
) -> Option<ChartTitleRichStyle> {
  let first = rich.paragraph.first()?;
  let has_paragraph_layout = first
    .paragraph_properties
    .as_deref()
    .is_some_and(|properties| {
      properties.alignment.is_some()
        || properties.line_spacing.is_some()
        || properties.space_before.is_some()
        || properties.space_after.is_some()
    });
  if rich.paragraph.len() == 1 && !has_paragraph_layout && first.paragraph_choice.len() <= 1 {
    return None;
  }
  if rich
    .paragraph
    .iter()
    .flat_map(|paragraph| &paragraph.paragraph_choice)
    .any(|choice| matches!(choice, a::ParagraphChoice::TextMath(_)))
  {
    return None;
  }
  let (context, title_properties, fallback) =
    powerpoint_chart_title_defaults(context, title_properties, Some(rich));
  let mut base = chart_text_style(context, title_properties, fallback, None);
  base.font_size_pt = base
    .drawingml_nominal_font_size_pt
    .unwrap_or(base.font_size_pt);
  // PowerPoint's chart title uses the first paragraph's defaults throughout
  // the body. Direct run properties still apply to their own text.
  for properties in chart_title_rich_defaults(rich) {
    apply_default_run_properties(
      context.import,
      Some(context.slide),
      context.font_override,
      properties,
      &mut base,
    );
  }
  base.kerning_minimum_size_pt.get_or_insert(12.0);
  base.ligatures.get_or_insert_with(Default::default);
  let finish = |mut style: TextStyle| {
    style.drawingml_nominal_font_size_pt = Some(style.font_size_pt);
    style.font_size_pt = units::quantize_points_to_office_print_grid(style.font_size_pt);
    style.apply_drawingml_automatic_escapement(false);
    style
  };
  let paragraphs = rich
    .paragraph
    .iter()
    .map(|paragraph| {
      let choices = paragraph
        .paragraph_choice
        .iter()
        .map(|choice| {
          let properties = match choice {
            a::ParagraphChoice::Run(run) => run.run_properties.as_deref(),
            a::ParagraphChoice::Field(field) => field.run_properties.as_deref(),
            a::ParagraphChoice::Break(line_break) => line_break.run_properties.as_deref(),
            _ => None,
          }?;
          let mut style = base.clone();
          apply_drawingml_run_properties(
            context.import,
            Some(context.slide),
            context.font_override,
            properties,
            &mut style,
          );
          Some(finish(style))
        })
        .collect();
      let end = paragraph
        .end_paragraph_run_properties
        .as_deref()
        .map(|properties| {
          let mut style = base.clone();
          apply_run_common(
            context.import,
            Some(context.slide),
            context.font_override,
            RunCommon {
              language: properties.language.as_deref(),
              font_size: properties.font_size,
              bold: properties.bold.as_ref().map(|value| value.as_bool()),
              italic: properties.italic.as_ref().map(|value| value.as_bool()),
              latin_font: properties.latin_font.as_ref(),
              east_asian_font: properties.east_asian_font.as_ref(),
              complex_script_font: properties.complex_script_font.as_ref(),
              ..RunCommon::default()
            },
            &mut style,
          );
          finish(style)
        });
      ChartTitleParagraphStyle { choices, end }
    })
    .collect();
  Some(ChartTitleRichStyle {
    default: finish(base),
    paragraphs,
  })
}

fn chart_data_label_host_styles(
  context: ChartTextStyleContext<'_>,
  labels: &[shared_chart::ClusteredColumnDataLabel<'_>],
  base_style: &TextStyle,
) -> (Vec<Option<TextStyle>>, Vec<Vec<TextStyle>>) {
  let mut label_styles = Vec::with_capacity(labels.len());
  let mut rich_text_styles = Vec::with_capacity(labels.len());
  for label in labels {
    let label_style = label.text_properties.map_or_else(
      || base_style.clone(),
      |properties| {
        chart_text_style(
          context,
          Some(properties),
          POWERPOINT_CHART_LABEL_FALLBACK,
          None,
        )
      },
    );
    label_styles.push(label.text_properties.is_some().then(|| label_style.clone()));
    rich_text_styles.push(
      label
        .rich_text_runs
        .iter()
        .map(|run| {
          let mut style = label_style.clone();
          if let Some(properties) = run.paragraph_default_run_properties {
            apply_default_run_properties(
              context.import,
              Some(context.slide),
              context.font_override,
              properties,
              &mut style,
            );
          }
          if let Some(properties) = run.run_properties {
            apply_drawingml_run_properties(
              context.import,
              Some(context.slide),
              context.font_override,
              properties,
              &mut style,
            );
          }
          style.font_size_pt = units::quantize_points_to_office_print_grid(style.font_size_pt);
          style
        })
        .collect(),
    );
  }
  (label_styles, rich_text_styles)
}

fn display_color_for_chart_series(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  chart_style_id: u8,
  formatting_index: usize,
  maximum_formatting_index: usize,
) -> Option<RgbColor> {
  let color_scheme = chart_color_scheme(import, slide, chart_resource);
  let color_map = chart_resource.chart_space.color_map_override.as_deref();
  shared_chart::automatic_chart_series_color(
    chart_style_id,
    formatting_index,
    shared_chart::AutomaticChartColorRange::IndicesThrough(maximum_formatting_index),
    |token| {
      let mapped = shared_chart::scheme_color_token(color_map, token)?;
      color_scheme
        .and_then(|color_scheme| {
          let color = color_scheme.get_color(mapped)?.clone();
          let mut scheme_resolver = |nested| {
            let mapped = shared_chart::scheme_color_token(color_map, nested)?;
            color_scheme.get_color(mapped).cloned()
          };
          let resolved = color.resolve_rgb(&mut scheme_resolver, None)?;
          Some(RgbColor {
            r: resolved.r,
            g: resolved.g,
            b: resolved.b,
          })
        })
        .or_else(|| powerpoint_default_chart_theme_color(mapped))
    },
  )
}

fn powerpoint_default_chart_theme_color(token: a::ColorSchemeIndexValues) -> Option<RgbColor> {
  match token {
    a::ColorSchemeIndexValues::Dark1 => Some(RgbColor { r: 0, g: 0, b: 0 }),
    a::ColorSchemeIndexValues::Light1 => Some(RgbColor {
      r: 0xff,
      g: 0xff,
      b: 0xff,
    }),
    a::ColorSchemeIndexValues::Dark2 => Some(RgbColor {
      r: 0x44,
      g: 0x54,
      b: 0x6a,
    }),
    a::ColorSchemeIndexValues::Light2 => Some(RgbColor {
      r: 0xe7,
      g: 0xe6,
      b: 0xe6,
    }),
    a::ColorSchemeIndexValues::Accent1 => Some(RgbColor {
      r: 0x44,
      g: 0x72,
      b: 0xc4,
    }),
    a::ColorSchemeIndexValues::Accent2 => Some(RgbColor {
      r: 0xed,
      g: 0x7d,
      b: 0x31,
    }),
    a::ColorSchemeIndexValues::Accent3 => Some(RgbColor {
      r: 0xa5,
      g: 0xa5,
      b: 0xa5,
    }),
    a::ColorSchemeIndexValues::Accent4 => Some(RgbColor {
      r: 0xff,
      g: 0xc0,
      b: 0x00,
    }),
    a::ColorSchemeIndexValues::Accent5 => Some(RgbColor {
      r: 0x5b,
      g: 0x9b,
      b: 0xd5,
    }),
    a::ColorSchemeIndexValues::Accent6 => Some(RgbColor {
      r: 0x70,
      g: 0xad,
      b: 0x47,
    }),
    a::ColorSchemeIndexValues::Hyperlink => Some(RgbColor {
      r: 0x05,
      g: 0x63,
      b: 0xc1,
    }),
    a::ColorSchemeIndexValues::FollowedHyperlink => Some(RgbColor {
      r: 0x95,
      g: 0x4f,
      b: 0x72,
    }),
  }
}

fn lower_chart_texts(
  x: f32,
  y: f32,
  width: f32,
  height: f32,
  texts: Vec<String>,
  items: &mut Vec<PageItem>,
) {
  let style = TextStyle {
    font_size_pt: 11.0,
    ..TextStyle::default()
  };
  let line_step = 13.2;
  let start_x = x + width * 0.12;
  let mut text_y = y + height * 0.12;
  let max_y = y + height * 0.9;

  for text in texts {
    if text_y > max_y {
      break;
    }
    push_text_item(
      items,
      TextItemPlacement {
        x_pt: start_x,
        y_pt: text_y,
        line_height_pt: line_height(&style, 1.0),
        rotation_center_pt: None,
        paragraph_bidi: false,
      },
      text,
      style.clone(),
      None,
    );
    text_y += line_step;
  }
}

fn chart_data_point_paints(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
) -> Vec<DisplayPaint> {
  shared_chart::data_point_solid_fills(&chart_resource.chart_space)
    .into_iter()
    .filter_map(|fill| display_paint_for_chart(import, slide, chart_resource, fill.fill))
    .collect()
}

fn display_paint_for_chart(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  fill: &a::SolidFill,
) -> Option<DisplayPaint> {
  let color = fill
    .solid_fill_choice
    .as_ref()
    .and_then(Color::from_solid_fill_choice)?;
  display_paint_for_chart_color(import, slide, chart_resource, &color)
}

fn display_paint_for_chart_color(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  color: &Color,
) -> Option<DisplayPaint> {
  display_paint_for_chart_color_with_placeholder(import, slide, chart_resource, color, None)
}

fn display_paint_for_chart_color_with_placeholder(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  color: &Color,
  placeholder_color: Option<&Color>,
) -> Option<DisplayPaint> {
  display_paint_for_chart_color_with_placeholder_policy(
    import,
    slide,
    chart_resource,
    color,
    placeholder_color,
    false,
  )
}

fn display_paint_for_chart_color_with_placeholder_policy(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  color: &Color,
  placeholder_color: Option<&Color>,
  preserve_saturation_overflow: bool,
) -> Option<DisplayPaint> {
  let color_scheme = chart_color_scheme(import, slide, chart_resource)?;
  let color_map = chart_resource.chart_space.color_map_override.as_deref();
  let mut scheme_resolver = |token| {
    let mapped = shared_chart::scheme_color_token(color_map, token)?;
    color_scheme.get_color(mapped).cloned()
  };
  let color = if preserve_saturation_overflow {
    color
      .clone()
      .resolve_rgb_preserving_transform_precision(&mut scheme_resolver, placeholder_color)?
  } else {
    color
      .clone()
      .resolve_rgb(&mut scheme_resolver, placeholder_color)?
  };
  Some(color.into())
}

fn pptx_chart_shape_style(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  properties: Option<&c::ChartShapeProperties>,
) -> common::ShapeStyle<'static> {
  let Some(properties) = properties else {
    return common::ShapeStyle::default();
  };
  let fill = match properties.chart_shape_properties_choice2.as_ref() {
    None => common::ShapeStyleValue::Unspecified,
    Some(c::ChartShapePropertiesChoice2::NoFill(_)) => common::ShapeStyleValue::NoPaint,
    Some(c::ChartShapePropertiesChoice2::SolidFill(fill)) => display_paint_for_chart(
      import,
      slide,
      chart_resource,
      fill,
    )
    .map_or(common::ShapeStyleValue::Unspecified, |paint| {
      common::ShapeStyleValue::Paint(common::Fill::Solid(common_rgb(paint.color, paint.opacity)))
    }),
    Some(c::ChartShapePropertiesChoice2::GradientFill(fill)) => {
      pptx_chart_gradient_fill(import, slide, chart_resource, fill).map_or(
        common::ShapeStyleValue::Unspecified,
        common::ShapeStyleValue::Paint,
      )
    }
    Some(c::ChartShapePropertiesChoice2::PatternFill(fill)) => {
      pptx_chart_pattern_fill(import, slide, chart_resource, fill)
        .map_or(common::ShapeStyleValue::Unspecified, |fill| {
          common::ShapeStyleValue::Paint(common::Fill::Pattern(fill))
        })
    }
    Some(c::ChartShapePropertiesChoice2::BlipFill(fill)) => {
      common::ShapeStyleValue::Paint(pptx_chart_blip_fill(fill))
    }
  };
  common::ShapeStyle {
    fill,
    stroke: pptx_chart_outline_style(import, slide, chart_resource, properties.outline.as_deref()),
  }
}

fn pptx_chart_area_shape_style(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  properties: Option<&c::ShapeProperties>,
) -> common::ShapeStyle<'static> {
  let Some(properties) = properties else {
    return common::ShapeStyle::default();
  };
  let fill = match properties.shape_properties_choice2.as_ref() {
    None | Some(c::ShapePropertiesChoice2::GroupFill) => common::ShapeStyleValue::Unspecified,
    Some(c::ShapePropertiesChoice2::NoFill(_)) => common::ShapeStyleValue::NoPaint,
    Some(c::ShapePropertiesChoice2::SolidFill(fill)) => display_paint_for_chart(
      import,
      slide,
      chart_resource,
      fill,
    )
    .map_or(common::ShapeStyleValue::Unspecified, |paint| {
      common::ShapeStyleValue::Paint(common::Fill::Solid(common_rgb(paint.color, paint.opacity)))
    }),
    Some(c::ShapePropertiesChoice2::GradientFill(fill)) => {
      pptx_chart_gradient_fill(import, slide, chart_resource, fill).map_or(
        common::ShapeStyleValue::Unspecified,
        common::ShapeStyleValue::Paint,
      )
    }
    Some(c::ShapePropertiesChoice2::PatternFill(fill)) => {
      pptx_chart_pattern_fill(import, slide, chart_resource, fill)
        .map_or(common::ShapeStyleValue::Unspecified, |fill| {
          common::ShapeStyleValue::Paint(common::Fill::Pattern(fill))
        })
    }
    Some(c::ShapePropertiesChoice2::BlipFill(fill)) => {
      common::ShapeStyleValue::Paint(pptx_chart_blip_fill(fill))
    }
  };
  common::ShapeStyle {
    fill,
    stroke: pptx_chart_outline_style(import, slide, chart_resource, properties.outline.as_deref()),
  }
}

fn powerpoint_chart_area_style(
  import: &PowerPointImport,
  slide: &SlidePersist,
  resource: &ChartResource,
  style_id: u8,
) -> common::ShapeStyle<'static> {
  let properties = resource.chart_space.shape_properties.as_deref();
  let mut style = pptx_chart_area_shape_style(import, slide, resource, properties);
  let value = match style_id {
    33..=40 => a::SchemeColorValues::Light1,
    41..=48 => a::SchemeColorValues::Dark1,
    _ => return style,
  };
  if matches!(style.fill, common::ShapeStyleValue::Unspecified) {
    style.fill =
      pptx_chart_theme_fill(import, slide, resource, 1, &chart_scheme_color(value, None));
  }
  if style_id <= 40 && !matches!(style.stroke, common::ShapeStyleValue::NoPaint) {
    let base = pptx_chart_subtle_stroke(
      import,
      slide,
      resource,
      chart_scheme_color(a::SchemeColorValues::Dark1, Some(75_000)),
    );
    style.stroke = pptx_chart_stroke_over_base(
      &base,
      style.stroke,
      properties.and_then(|properties| properties.outline.as_deref()),
    );
  }
  style
}

fn powerpoint_plot_area_style(
  import: &PowerPointImport,
  slide: &SlidePersist,
  resource: &ChartResource,
  style_id: u8,
  planar: bool,
) -> common::ShapeStyle<'static> {
  use a::SchemeColorValues::*;

  let chart_space = &resource.chart_space;
  let properties = chart_space.chart.plot_area.shape_properties.as_deref();
  let mut style = pptx_chart_area_shape_style(import, slide, resource, properties);
  if !planar || !matches!(style.fill, common::ShapeStyleValue::Unspecified) {
    return style;
  }
  // ECMA-376 Part 1 §21.2.3.46 Table 3 selects the placeholder for the
  // theme's subtle fill. PowerPoint leaves styles 1–32 transparent and
  // suppresses the automatic rectangular fill for pie and 3-D plots.
  let (value, tint) = match style_id {
    33..=34 => (Dark1, Some(20_000)),
    35..=40 => {
      let accent =
        [Accent1, Accent2, Accent3, Accent4, Accent5, Accent6][usize::from(style_id - 35)];
      // MS-ODRAWXML ST_Style applies a tint to the c14 palette only.
      let tint = matches!(
        chart_space.chart_space_choice,
        Some(c::ChartSpaceChoice::C14Style(_))
      )
      .then_some(20_000);
      (accent, tint)
    }
    41..=48 => (Dark1, Some(95_000)),
    _ => return style,
  };
  style.fill = pptx_chart_theme_fill(import, slide, resource, 1, &chart_scheme_color(value, tint));
  style
}

fn chart_scheme_color(value: a::SchemeColorValues, tint: Option<i32>) -> Color {
  Color::Scheme(SchemeColor {
    value,
    transformations: tint
      .map(|value| ColorTransformation {
        kind: ColorTransformationKind::Tint,
        value: Some(value),
      })
      .into_iter()
      .collect(),
  })
}

fn powerpoint_point_stroke_color(style: u8, index: usize) -> Option<Color> {
  use a::SchemeColorValues::{Dark1, Light1};

  // ECMA-376 Part 1 §21.2.3.46 Tables 5 and 6 select the placeholder
  // independently of direct fills. Office uses the Dark1 tint for style 33.
  let accent = match style {
    9..=16 => return Some(chart_scheme_color(Light1, None)),
    33 => return Some(chart_scheme_color(Dark1, Some(92_000))),
    34 => shared_chart::chart_accent_scheme_color(index),
    35..=40 => shared_chart::chart_accent_scheme_color(usize::from(style - 35)),
    _ => return None,
  };
  Some(Color::Scheme(SchemeColor {
    value: accent,
    transformations: vec![ColorTransformation {
      kind: ColorTransformationKind::Shade,
      value: Some(50_000),
    }],
  }))
}

fn powerpoint_chart_automatic_line_width_pt(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  chart_space: &c::ChartSpace,
) -> f32 {
  let subtle_theme_width = chart_format_scheme(import, slide, chart_resource)
    .and_then(|scheme| {
      scheme.get_line_style(shared_chart::AUTOMATIC_CHART_DATA_POINT_LINE_STYLE_INDEX)
    })
    .and_then(|line| line.width_emu)
    .map(units::emu_to_points)
    .unwrap_or(0.75);
  subtle_theme_width * shared_chart::automatic_linear_series_line_width_scale(chart_space)
}

fn pptx_chart_outline_width_pt(width_emu: i32) -> f32 {
  // Painted chart pens keep their authored width above the fixed-output
  // minimum. An omitted width is resolved separately from the style.
  units::emu_to_points(i64::from(width_emu)).max(units::OFFICE_FIXED_OUTPUT_HAIRLINE_PT)
}

fn pptx_chart_outline_style(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  outline: Option<&a::Outline>,
) -> common::ShapeStyleValue<common::Stroke<'static>> {
  let Some(outline) = outline else {
    return common::ShapeStyleValue::Unspecified;
  };
  let (color, pattern, gradient) = match outline.outline_choice1.as_ref() {
    Some(a::OutlineChoice::NoFill(_)) => return common::ShapeStyleValue::NoPaint,
    Some(a::OutlineChoice::SolidFill(fill)) => {
      let Some(paint) = display_paint_for_chart(import, slide, chart_resource, fill) else {
        return common::ShapeStyleValue::Unspecified;
      };
      (common_rgb(paint.color, paint.opacity), None, None)
    }
    Some(a::OutlineChoice::PatternFill(fill)) => {
      let Some(pattern) = pptx_chart_pattern_fill(import, slide, chart_resource, fill) else {
        return common::ShapeStyleValue::Unspecified;
      };
      (pattern.foreground, Some(pattern), None)
    }
    Some(a::OutlineChoice::GradientFill(fill)) => {
      let Some(common::Fill::Gradient(gradient)) =
        pptx_chart_gradient_fill(import, slide, chart_resource, fill)
      else {
        return common::ShapeStyleValue::Unspecified;
      };
      let color = gradient
        .stops
        .first()
        .map(|stop| stop.color)
        .unwrap_or_default();
      (color, None, Some(gradient))
    }
    None => return common::ShapeStyleValue::Unspecified,
  };
  let mut stroke = common::Stroke {
    width: common::Pt(
      outline
        .width
        .map(pptx_chart_outline_width_pt)
        .unwrap_or(0.75),
    ),
    color,
    pattern,
    gradient,
    ..Default::default()
  };
  common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
  common::ShapeStyleValue::Paint(stroke)
}

fn pptx_chart_gradient_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  fill: &a::GradientFill,
) -> Option<common::Fill<'static>> {
  pptx_chart_gradient_fill_with_placeholder(import, slide, chart_resource, fill, None, false)
}

fn pptx_chart_gradient_fill_with_placeholder(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  fill: &a::GradientFill,
  placeholder_color: Option<&Color>,
  preserve_saturation_overflow: bool,
) -> Option<common::Fill<'static>> {
  let mut stops = fill
    .gradient_stop_list
    .as_ref()?
    .gradient_stop
    .iter()
    .filter_map(|stop| {
      let color = Color::from_gradient_stop_choice(stop.gradient_stop_choice.as_ref()?)?;
      let paint = display_paint_for_chart_color_with_placeholder_policy(
        import,
        slide,
        chart_resource,
        &color,
        placeholder_color,
        preserve_saturation_overflow,
      )?;
      Some(common::GradientStop {
        position: stop.position.as_ratio() as f32,
        color: common_rgb(paint.color, paint.opacity),
        scheme: None,
      })
    })
    .collect::<Vec<_>>();
  super::gradient::normalize_powerpoint_gradient_stops(
    &mut stops,
    matches!(
      gradient_geometry(fill),
      a::GradientFillChoice::LinearGradientFill(_)
    ),
  );
  if stops.is_empty() {
    return None;
  }
  let (angle_degrees, scaled, path) = match gradient_geometry(fill) {
    a::GradientFillChoice::LinearGradientFill(linear) => (
      Some(linear.angle.unwrap_or_default() as f32 / 60_000.0),
      linear.scaled.as_ref().is_some_and(|value| value.as_bool()),
      None,
    ),
    a::GradientFillChoice::PathGradientFill(path) => (
      None,
      false,
      Some(common::drawingml_gradient::resolve_path_gradient(
        fill,
        path,
        common::Transform::default(),
      )),
    ),
  };
  Some(common::Fill::Gradient(common::GradientFill {
    reflect_linear_tile_for_pdf: false,
    transform_as_normal: false,
    opaque_for_pdf: false,
    stops,
    angle_degrees,
    definition_bounds: None,
    line: None,
    interpolation: common::GradientInterpolation::LinearSrgb,
    scaled,
    rotate_with_shape: fill.rotate_with_shape.as_ref().map(|value| value.as_bool()),
    path,
  }))
}

fn pptx_chart_pattern_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  fill: &a::PatternFill,
) -> Option<common::PatternFill> {
  pptx_chart_pattern_fill_with_placeholder(import, slide, chart_resource, fill, None, false)
}

fn pptx_chart_pattern_fill_with_placeholder(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  fill: &a::PatternFill,
  placeholder_color: Option<&Color>,
  preserve_saturation_overflow: bool,
) -> Option<common::PatternFill> {
  let foreground = fill
    .foreground_color
    .as_ref()
    .and_then(|color| color.foreground_color_choice.as_ref())
    .and_then(Color::from_foreground_color_choice)
    .and_then(|color| {
      display_paint_for_chart_color_with_placeholder_policy(
        import,
        slide,
        chart_resource,
        &color,
        placeholder_color,
        preserve_saturation_overflow,
      )
    })
    .map(|paint| common_rgb(paint.color, paint.opacity))
    .unwrap_or(common::Color {
      r: 0,
      g: 0,
      b: 0,
      a: u8::MAX,
    });
  let background = fill
    .background_color
    .as_ref()
    .and_then(|color| color.background_color_choice.as_ref())
    .and_then(Color::from_background_color_choice)
    .and_then(|color| {
      display_paint_for_chart_color_with_placeholder_policy(
        import,
        slide,
        chart_resource,
        &color,
        placeholder_color,
        preserve_saturation_overflow,
      )
    })
    .map(|paint| common_rgb(paint.color, paint.opacity))
    .unwrap_or(common::Color {
      r: u8::MAX,
      g: u8::MAX,
      b: u8::MAX,
      a: u8::MAX,
    });
  Some(common::PatternFill::drawingml(
    common::drawingml_pattern::hatch_style(fill.preset),
    foreground,
    background,
  ))
}

fn pptx_chart_blip_fill(fill: &a::BlipFill) -> common::Fill<'static> {
  let relationship_id = fill.blip.as_deref().and_then(|blip| {
    blip
      .embed
      .as_deref()
      .or(blip.link.as_deref())
      .map(|id| Cow::Owned(id.to_string()))
  });
  common::Fill::Image {
    relationship_id,
    tile: matches!(fill.blip_fill_choice, Some(a::BlipFillChoice::Tile(_))),
  }
}

fn pptx_automatic_chart_fill_style(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  chart_style_id: u8,
  is_3d: bool,
  placeholder: RgbColor,
) -> common::ShapeStyleValue<common::Fill<'static>> {
  let index = shared_chart::automatic_chart_data_point_fill_style_index(chart_style_id, is_3d);
  pptx_chart_theme_fill(
    import,
    slide,
    chart_resource,
    index,
    &diagram_rgb_color(placeholder, 1.0),
  )
}

fn pptx_chart_theme_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  index: u32,
  placeholder: &Color,
) -> common::ShapeStyleValue<common::Fill<'static>> {
  let Some(fill) = chart_format_scheme(import, slide, chart_resource)
    .and_then(|scheme| scheme.get_fill_style(index))
  else {
    return common::ShapeStyleValue::Unspecified;
  };
  let resolved = match &fill.kind {
    FillKind::None => Some(common::Fill::None),
    FillKind::Solid(color) => display_paint_for_chart_color_with_placeholder_policy(
      import,
      slide,
      chart_resource,
      color.as_ref().unwrap_or(placeholder),
      Some(placeholder),
      true,
    )
    .map(|paint| common::Fill::Solid(common_rgb(paint.color, paint.opacity))),
    FillKind::Gradient(gradient) => pptx_chart_gradient_fill_with_placeholder(
      import,
      slide,
      chart_resource,
      gradient,
      Some(placeholder),
      true,
    ),
    FillKind::ResolvedBrush(fill) => Some((**fill).clone()),
    FillKind::Pattern(pattern) => pptx_chart_pattern_fill_with_placeholder(
      import,
      slide,
      chart_resource,
      pattern,
      Some(placeholder),
      true,
    )
    .map(common::Fill::Pattern),
    FillKind::Blip(blip) => Some(pptx_chart_blip_fill(&blip.source)),
    FillKind::SlideBackground | FillKind::Group => None,
  };
  resolved.map_or(
    common::ShapeStyleValue::Unspecified,
    common::ShapeStyleValue::Paint,
  )
}

fn pptx_chart_axis_stroke(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  outline: Option<&a::Outline>,
  theme: &common::ShapeStyleValue<common::Stroke<'static>>,
) -> common::ShapeStyleValue<common::Stroke<'static>> {
  let direct = pptx_chart_outline_style(import, slide, chart_resource, outline);
  pptx_chart_stroke_over_base(theme, direct, outline)
}

fn pptx_chart_stroke_over_base(
  base: &common::ShapeStyleValue<common::Stroke<'static>>,
  direct: common::ShapeStyleValue<common::Stroke<'static>>,
  outline: Option<&a::Outline>,
) -> common::ShapeStyleValue<common::Stroke<'static>> {
  use common::ShapeStyleValue::*;
  let Some(outline) = outline else {
    return base.clone();
  };
  let mut pen = match (base, &direct) {
    (_, NoPaint) => return NoPaint,
    (Paint(base), _) => base.clone(),
    (_, Paint(pen)) => pen.clone(),
    _ => return direct.resolve_over(base).clone(),
  };
  if let Paint(paint) = direct {
    pen.color = paint.color;
    pen.gradient = paint.gradient;
    pen.pattern = paint.pattern;
  }
  if let Some(width) = outline.width {
    pen.width = common::Pt(pptx_chart_outline_width_pt(width));
  }
  common::drawingml_stroke::apply_outline_style_over_inherited(&mut pen, outline);
  Paint(pen)
}

fn pptx_chart_subtle_stroke(
  import: &PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &ChartResource,
  placeholder: Color,
) -> common::ShapeStyleValue<common::Stroke<'static>> {
  let Some(line) = chart_format_scheme(import, slide, chart_resource)
    .and_then(|scheme| {
      scheme.get_line_style(shared_chart::AUTOMATIC_CHART_DATA_POINT_LINE_STYLE_INDEX)
    })
    .cloned()
  else {
    return common::ShapeStyleValue::Unspecified;
  };
  let line = line.with_placeholder_color(Some(placeholder));
  let (color, pattern, gradient) = match &line.fill {
    LineFill::None => return common::ShapeStyleValue::NoPaint,
    LineFill::Unspecified => return common::ShapeStyleValue::Unspecified,
    LineFill::Solid(color) => {
      let Some(paint) = color
        .as_ref()
        .or(line.placeholder_color.as_ref())
        .and_then(|color| {
          display_paint_for_chart_color_with_placeholder_policy(
            import,
            slide,
            chart_resource,
            color,
            line.placeholder_color.as_ref(),
            true,
          )
        })
      else {
        return common::ShapeStyleValue::Unspecified;
      };
      (common_rgb(paint.color, paint.opacity), None, None)
    }
    LineFill::ResolvedPattern(pattern) => (pattern.foreground, Some(**pattern), None),
    LineFill::Pattern(fill) => {
      let Some(pattern) = pptx_chart_pattern_fill_with_placeholder(
        import,
        slide,
        chart_resource,
        fill,
        line.placeholder_color.as_ref(),
        true,
      ) else {
        return common::ShapeStyleValue::Unspecified;
      };
      (pattern.foreground, Some(pattern), None)
    }
    LineFill::Gradient(fill) => {
      let Some(common::Fill::Gradient(gradient)) = pptx_chart_gradient_fill_with_placeholder(
        import,
        slide,
        chart_resource,
        fill,
        line.placeholder_color.as_ref(),
        true,
      ) else {
        return common::ShapeStyleValue::Unspecified;
      };
      let color = gradient
        .stops
        .first()
        .map(|stop| stop.color)
        .unwrap_or_default();
      (color, None, Some(gradient))
    }
  };
  let mut stroke = common::Stroke {
    width: common::Pt(line.width_emu.map(units::emu_to_points).unwrap_or(0.75)),
    color,
    pattern,
    gradient,
    ..Default::default()
  };
  if let Some(outline) = line.source_outline.as_deref() {
    common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
  }
  common::ShapeStyleValue::Paint(stroke)
}

fn slide_theme<'a>(
  import: &'a PowerPointImport,
  slide: &SlidePersist,
) -> Option<&'a ThemeFragmentRecord> {
  slide
    .theme_path
    .as_deref()
    .and_then(|path| import.get_theme(path))
    .or_else(|| import.get_current_theme_ptr())
}

fn chart_color_scheme<'a>(
  import: &'a PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &'a ChartResource,
) -> Option<&'a ThemeColorScheme> {
  chart_resource
    .theme_override
    .as_ref()
    .and_then(|override_resource| override_resource.color_scheme.as_ref())
    .or_else(|| slide_theme(import, slide).map(|theme| &theme.color_scheme))
}

fn chart_format_scheme<'a>(
  import: &'a PowerPointImport,
  slide: &SlidePersist,
  chart_resource: &'a ChartResource,
) -> Option<&'a ThemeFormatScheme> {
  chart_resource
    .theme_override
    .as_ref()
    .and_then(|override_resource| override_resource.format_scheme.as_ref())
    .or_else(|| slide_theme(import, slide).map(|theme| &theme.format_scheme))
}

fn pptx_chartex_theme(
  import: &PowerPointImport,
  slide: &SlidePersist,
) -> crate::render::chartex::ChartExTheme {
  let defaults = crate::render::chartex::ChartExTheme::default();
  let Some(theme) = slide_theme(import, slide) else {
    return defaults;
  };
  let resolve = |token: a::SchemeColorValues| {
    let mapped = shared_chart::scheme_color_token(None, token)?;
    let color = theme.color_scheme.get_color(mapped)?.clone();
    let mut resolver = |nested| {
      let mapped = shared_chart::scheme_color_token(None, nested)?;
      theme.color_scheme.get_color(mapped).cloned()
    };
    let color = color.resolve_rgb(&mut resolver, None)?;
    Some(RgbColor {
      r: color.r,
      g: color.g,
      b: color.b,
    })
  };
  crate::render::chartex::ChartExTheme {
    dark1: resolve(a::SchemeColorValues::Dark1).unwrap_or(defaults.dark1),
    light1: resolve(a::SchemeColorValues::Light1).unwrap_or(defaults.light1),
    dark2: resolve(a::SchemeColorValues::Dark2).unwrap_or(defaults.dark2),
    light2: resolve(a::SchemeColorValues::Light2).unwrap_or(defaults.light2),
    accents: [
      resolve(a::SchemeColorValues::Accent1).unwrap_or(defaults.accents[0]),
      resolve(a::SchemeColorValues::Accent2).unwrap_or(defaults.accents[1]),
      resolve(a::SchemeColorValues::Accent3).unwrap_or(defaults.accents[2]),
      resolve(a::SchemeColorValues::Accent4).unwrap_or(defaults.accents[3]),
      resolve(a::SchemeColorValues::Accent5).unwrap_or(defaults.accents[4]),
      resolve(a::SchemeColorValues::Accent6).unwrap_or(defaults.accents[5]),
    ],
    hyperlink: resolve(a::SchemeColorValues::Hyperlink).unwrap_or(defaults.hyperlink),
    followed_hyperlink: resolve(a::SchemeColorValues::FollowedHyperlink)
      .unwrap_or(defaults.followed_hyperlink),
  }
}

#[derive(Default)]
struct PptxDisplayCache {
  leaf_effects: LeafEffectCache,
  pictures: RefCell<HashMap<Bytes, Vec<(PictureOperation, Bytes)>>>,
}

#[derive(PartialEq)]
enum PictureOperation {
  Crop(ImageCrop),
  ColorKeyCrop(ImageCrop, ColorChangeEffect),
  MetafileEffects {
    raster: PowerPointMetafileEffectRaster,
    content_type: Option<String>,
    effects: Vec<ImageEffect>,
  },
  BlipEffects {
    content_type: Option<String>,
    effects: Vec<ImageEffect>,
  },
}

impl PictureOperation {
  fn prepare(&self, data: &[u8]) -> Option<Bytes> {
    let bytes = match self {
      Self::Crop(crop) => transform_image_data_to_png(data, *crop, false, false),
      Self::ColorKeyCrop(crop, change) => {
        common::drawingml_image_effects::color_key_crop(data, *crop, *change)
      }
      Self::MetafileEffects {
        raster,
        content_type,
        effects,
      } => raster.0.render(data, content_type.as_deref(), |image| {
        common::drawingml_image_effects::apply_to_image(image, effects);
      }),
      Self::BlipEffects {
        content_type,
        effects,
      } => common::drawingml_image_effects::apply(
        data,
        content_type.as_deref(),
        effects,
        common::drawingml_image_effects::ImageEffectColorSpace::EmbeddedIcc,
      ),
    }?;
    Some(bytes.into())
  }
}

impl PptxDisplayCache {
  fn picture(&self, data: &Bytes, operation: PictureOperation) -> Option<Bytes> {
    // Keep the authored crop or resolved effects in the source identity.
    // Repeated placements can then share the encoded bitmap and PDF sampling.
    let mut pictures = self.pictures.borrow_mut();
    let versions = pictures.entry(data.clone()).or_default();
    if let Some((_, bytes)) = versions.iter().find(|(cached, _)| *cached == operation) {
      return Some(bytes.clone());
    }
    let bytes = operation.prepare(data)?;
    versions.push((operation, bytes.clone()));
    Some(bytes)
  }
}

#[derive(Clone, Copy)]
struct PptxLoweringContext<'a> {
  cache: &'a PptxDisplayCache,
  import: &'a PowerPointImport,
  slide: &'a SlidePersist,
  page_index: usize,
  locales: &'a OfficeLocaleContext,
  inherited_scene3d: Option<&'a a::Scene3DType>,
  fixed_output: PptxFixedOutputProfile,
}

fn lower_diagram(
  context: PptxLoweringContext<'_>,
  shape: &Shape,
  offset: DisplayOffset,
  record: &GraphicDataRecord,
  items: &mut Vec<PageItem>,
  summary: Option<&mut PptxLayoutSummary>,
) {
  let border = record
    .diagram_data_resource
    .as_ref()
    .and_then(|data| data.model.whole.as_deref())
    .and_then(|whole| whole.outline.as_deref())
    .and_then(|outline| {
      let bounds = shared_diagram::DiagramBounds {
        x: offset.x_pt(shape.position.x),
        y: offset.y_pt(shape.position.y),
        width: offset.width_pt(shape.size.cx),
        height: offset.height_pt(shape.size.cy),
      };
      let mut stroke = diagram_outline(context.import, context.slide, outline, bounds)?;
      if outline.width.is_none() {
        stroke.width = common::Pt(0.75);
      }
      Some(diagram_fallback_rectangle_path(
        bounds,
        common::Fill::None,
        Some(stroke),
      ))
    });
  lower_diagram_contents(context, shape, offset, record, items, summary);
  // CT_WholeE2oFormatting applies to the entire diagram, independently of
  // its cached drawing. Office paints this frame after the diagram content.
  if let Some(border) = border {
    items.push(PageItem::Path(border));
  }
}

fn lower_diagram_contents(
  context: PptxLoweringContext<'_>,
  shape: &Shape,
  offset: DisplayOffset,
  record: &GraphicDataRecord,
  items: &mut Vec<PageItem>,
  mut summary: Option<&mut PptxLayoutSummary>,
) {
  let Some(data_resource) = record.diagram_data_resource.as_ref() else {
    return;
  };
  let x_pt = offset.x_pt(shape.position.x);
  let y_pt = offset.y_pt(shape.position.y);
  let width_pt = offset.width_pt(shape.size.cx);
  let height_pt = offset.height_pt(shape.size.cy);
  let diagram_bounds = shared_diagram::DiagramBounds {
    x: x_pt,
    y: y_pt,
    width: width_pt,
    height: height_pt,
  };
  lower_diagram_background(context, data_resource, diagram_bounds, items);
  let colors = diagram_style_colors(context.import, context.slide, record);
  if lower_diagram_drawing(
    context,
    data_resource,
    record,
    colors.as_ref(),
    TextFrame {
      x_pt,
      y_pt,
      width_pt,
      height_pt,
    },
    items,
    summary.as_deref_mut(),
  ) {
    return;
  }
  let fill = layout_rgb_color(diagram_accent_fill(context.import, context.slide));
  let styles = record
    .diagram_style_resource
    .as_ref()
    .map(|resource| shared_diagram::DiagramStyleSource::from_definition(&resource.style));
  let shapes = shared_diagram::layout_shapes_with_palette(
    &data_resource.model,
    record
      .diagram_layout_resource
      .as_ref()
      .map(|resource| &resource.layout),
    styles.as_ref(),
    colors
      .as_ref()
      .map(|p| p as &dyn shared_diagram::DiagramPalette),
    diagram_bounds,
    fill,
    &mut |shape, request| {
      let mut body = diagram_text_body(shape);
      if matches!(
        request,
        shared_diagram::DiagramLabelMeasure::WidthFitScale { wrap: false }
      ) {
        body.display_properties.word_wrap = false;
      }
      let frame = diagram_label_frame(shape);
      let font = diagram_label_font(shape);
      let measure = |content| {
        diagram_text_required_size(
          DiagramTextMeasurement {
            context,
            frame: content,
            text_body: &body,
            font_reference: font.as_ref(),
            base_font_size_pt: shape.font_size_pt,
          },
          1.0,
          1.0,
        )
      };
      match request {
        shared_diagram::DiagramLabelMeasure::FitScale { .. } => {
          Some(diagram_label_scales(context, shape, &body, frame, font.as_ref()).0)
        }
        shared_diagram::DiagramLabelMeasure::WidthFitScale { .. } => {
          let content = frame.content(&body, shape.font_size_pt);
          let (width, _) = measure(content)?;
          Some(content.width_pt / width)
        }
        shared_diagram::DiagramLabelMeasure::RequiredHeight { font_linked } => {
          let insets = frame.insets(&body, shape.font_size_pt);
          let vertical_padding = shape.height - frame.outer.height_pt + insets[1] + insets[3];
          let mut content = frame.content(&body, shape.font_size_pt);
          content.height_pt = content.height_pt.max(16_384.0);
          let (_, mut height) = measure(content)?;
          if font_linked
            && let [paragraph] = body.paragraphs.as_slice()
            && let Some(spacing) = paragraph
              .paragraph_properties
              .as_deref()
              .and_then(|properties| properties.line_spacing.as_deref())
            && matches!(
              paragraph_line_spacing(spacing),
              ParagraphLineSpacing::Percent(0.9)
            )
          {
            // At the default SmartArt spacing, height growth reserves at
            // least 1.1 em of the paragraph's own font. A descendant can
            // draw in the secondary font even when margins read the primary.
            let font_size = paragraph
              .runs
              .iter()
              .filter_map(|run| run.run_properties.as_deref()?.font_size)
              .max()
              .or_else(|| paragraph.end_paragraph_run_properties.as_deref()?.font_size)
              .map(|size| size as f32 / 100.0)
              .or(shape.font_size_pt);
            if let Some(font_size) = font_size {
              height = height.max(1.1 * font_size);
            }
          }
          Some(vertical_padding + height)
        }
      }
    },
  );
  let mut layers = diagram_scene::DiagramLayers::new(&data_resource.model, diagram_bounds);
  let mut font_sync_scales: HashMap<String, (f32, f32)> = HashMap::new();
  let mut interleave = false;
  let text_items = shapes
    .iter()
    .map(|placed| {
      let shape = &placed.shape;
      if shape.text_body.is_empty() {
        return None;
      }
      interleave |= !layers.has_scene() && is_generated_connector_label(shape);
      let text_body = diagram_text_body(shape);
      let frame = diagram_label_frame(shape);
      record_smartart_text_shape(
        summary.as_deref_mut(),
        context.page_index,
        &text_body,
        shape.x,
        shape.y,
        frame.outer,
      );
      let font_reference = diagram_label_font(shape);
      let sync_auto_fit = text_body.display_properties.auto_fit == TextAutoFit::Shape;
      let (font_scale, line_scale) =
        diagram_label_scales(context, shape, &text_body, frame, font_reference.as_ref());
      if sync_auto_fit && let Some(group) = shape.font_sync_group.as_deref() {
        font_sync_scales
          .entry(group.to_string())
          .and_modify(|scale| {
            if font_scale < scale.0 || (font_scale == scale.0 && line_scale < scale.1) {
              *scale = (font_scale, line_scale);
            }
          })
          .or_insert((font_scale, line_scale));
      }
      Some(DiagramLabel {
        frame,
        text_body,
        font_reference,
        sync_auto_fit,
        font_scale,
        line_scale,
      })
    })
    .collect::<Vec<_>>();
  for (
    shared_diagram::PlacedDiagramShape {
      shape: diagram_shape,
      has_palette_fill,
      palette_effect_color,
      ..
    },
    label,
  ) in shapes.into_iter().zip(text_items)
  {
    let properties = diagram_shape.shape_properties.as_deref();
    let reference = diagram_shape
      .style
      .as_deref()
      .map(|style| style.effect_reference.as_ref());
    let theme_effect = reference.and_then(|reference| theme_effect_style(context, reference.index));
    let source = properties
      .and_then(diagram_model_effect_source)
      .or_else(|| theme_effect.and_then(effect_style_source));
    // SmartArt's quick style and effect matrix contribute the scene and
    // surface independently, including when only one is set on the node.
    let scene = properties
      .and_then(|p| p.scene3_d_type.as_deref())
      .or_else(|| theme_effect?.scene3_d_type.as_deref());
    let surface = properties
      .and_then(|p| p.shape3_d_type.as_deref())
      .or_else(|| theme_effect?.shape3_d_type.as_deref());
    let label_start = layers.labels.len();
    if let Some(label) = &label {
      let (font_scale, line_scale) = diagram_shape
        .font_sync_group
        .as_deref()
        .filter(|_| label.sync_auto_fit)
        .and_then(|group| font_sync_scales.get(group).copied())
        .unwrap_or((label.font_scale, label.line_scale));
      lower_diagram_text_body_at_with_style_and_scale(
        context,
        label.frame.content(
          &label.text_body,
          diagram_shape.font_size_pt.map(|s| s * font_scale),
        ),
        &label.text_body,
        DiagramTextLoweringStyle {
          font_reference: label.font_reference.as_ref(),
          table_text_style: None,
          shape_hyperlink_url: None,
          base_font_size_pt: diagram_shape.font_size_pt,
          font_scale,
          line_scale,
          measure_only: false,
          shape_order: diagram_shape.text_order,
          shape_rotation_deg: diagram_shape.text_rotation_deg,
          rotation_center: Some(label.frame.center()),
        },
        summary.as_deref_mut(),
        &mut layers.labels,
      );
      layers.flat_label(label_start, &label.text_body, label.frame.center());
    }
    if diagram_shape.draw_geometry {
      let shape_content_start = layers.shapes.len();
      let shape_bounds = shared_diagram::DiagramBounds {
        x: diagram_shape.x,
        y: diagram_shape.y,
        width: diagram_shape.width,
        height: diagram_shape.height,
      };
      let has_fill_area = shape_bounds.width > 0.0 && shape_bounds.height > 0.0;
      let fill_images = diagram_shape
        .shape_properties
        .as_deref()
        .map(
          |properties| match properties.shape_properties_choice2.as_ref() {
            Some(dgm::ShapePropertiesChoice2::BlipFill(fill)) => diagram_data_blip_items(
              context,
              data_resource,
              fill,
              properties.transform2_d.as_deref(),
              shape_bounds,
            ),
            _ => Vec::new(),
          },
        )
        .unwrap_or_default();
      if fill_images.is_empty()
        && diagram_shape.is_blip_placeholder
        // A vacant picture slot still has its styled shape as a 3-D face.
        // A synthetic image would turn that face into a raster composite
        // and drop the vector contour and independent material texture.
        && !properties.is_some_and(|p| {
          (layers.has_scene() || p.scene3_d_type.is_some())
            && p.shape3_d_type.as_deref().is_some_and(common::drawingml_3d::shape_has_physical_surface)
        })
        && let Some(item) = diagram_blip_placeholder_image_item(shape_bounds)
      {
        layers.shapes.push(PageItem::Image(item));
      }
      layers
        .shapes
        .extend(fill_images.into_iter().map(PageItem::Image));
      let explicit_fill = diagram_shape
        .shape_properties
        .as_deref()
        .and_then(|properties| {
          diagram_model_shape_common_fill(context.import, context.slide, properties, shape_bounds)
        });
      let suppress_fill = diagram_shape
        .shape_properties
        .as_deref()
        .is_some_and(diagram_model_shape_suppresses_fill);
      let line_connector = diagram_shape.is_connector
        && diagram_shape.connector_dimension == dgm::ConnectorDimensionValues::OneDimension;
      let mut path_rotation = diagram_shape.shape_rotation_deg;
      let stroke = diagram_shape_stroke(context, &diagram_shape, shape_bounds).or_else(|| {
        (diagram_shape.style.is_none()
          && (line_connector || !suppress_fill)
          && diagram_shape
            .shape_properties
            .as_deref()
            .is_none_or(|p| p.outline.is_none()))
        .then(|| common_stroke_from_border(BorderStyle::default(), 1.0))
      });
      let mut path_extrusions = Vec::new();
      if line_connector {
        if let Some(mut stroke) = stroke {
          diagram_shape.apply_connector_ends(&mut stroke);
          path_extrusions.push(true);
          layers.shapes.push(PageItem::Path(common::PathItem {
            bounds: common_rect(
              diagram_shape.x,
              diagram_shape.y,
              diagram_shape.width,
              diagram_shape.height,
            ),
            points: Vec::new(),
            commands: diagram_shape.connector_commands(),
            closed: false,
            fill: common::Fill::None,
            stroke: Some(stroke),
          }));
        }
      } else if has_fill_area || stroke.is_some() {
        let quick_style_fill = explicit_fill.is_none();
        // A collapsed shape can still own an outline. Its fill has no area,
        // and emitting the degenerate fill path can display a PDF hairline.
        let fill = if suppress_fill || !has_fill_area {
          common::Fill::None
        } else {
          explicit_fill.unwrap_or_else(|| {
            diagram_quick_style_fill(context, &diagram_shape, has_palette_fill, shape_bounds)
          })
        };
        // A local camera consumes the authored turn of a solid model. The
        // page path and the camera must use the same model orientation.
        let frontal_quick_style_gradient = quick_style_fill
          && scene.is_some_and(is_orthographic_front_plane)
          && matches!(&fill, common::Fill::Gradient(gradient) if gradient.path.is_none());
        let camera_owns_rotation = layers.uses_local_camera(scene)
          && surface.is_some()
          && !diagram_shape.is_connector
          && (matches!(&fill, common::Fill::Solid(_)) || frontal_quick_style_gradient);
        if camera_owns_rotation {
          path_rotation = 0.0;
        }
        if let Some((paths, extrusion)) = diagram_model_shape_path_items(
          &diagram_shape,
          fill.clone(),
          stroke.clone(),
          quick_style_fill,
          camera_owns_rotation,
        ) {
          layers.shapes.extend(paths.into_iter().map(PageItem::Path));
          path_extrusions = extrusion;
        } else {
          layers
            .shapes
            .push(PageItem::Path(diagram_fallback_rectangle_path(
              shape_bounds,
              fill,
              stroke,
            )));
        }
      }
      let placeholder = if source.is_some() || surface.is_some() {
        // SmartArt's effect palette binds phClr, falling back to its fill
        // palette before the quick style's effect reference color.
        palette_effect_color
          .or_else(|| has_palette_fill.then_some((diagram_shape.fill, diagram_shape.fill_opacity)))
          .map(|(color, opacity)| diagram_rgb_color(pdf_rgb_color(color), opacity))
          .or_else(|| {
            Color::from_effect_reference_choice(reference?.effect_reference_choice.as_ref()?)
          })
      } else {
        None
      };
      layers.shape_effects(
        shape_content_start,
        ShapeEffectRasterContext {
          resources: ShapeEffectResources::Slide {
            import: context.import,
            slide: context.slide,
          },
          fixed_output: context.fixed_output,
          source,
          scene3d: scene,
          shape3d: surface,
          bounds: common_rect(
            shape_bounds.x,
            shape_bounds.y,
            shape_bounds.width,
            shape_bounds.height,
          ),
          rotation_degrees: path_rotation,
          camera_shape_rotation_degrees: diagram_shape.shape_rotation_deg,
          placeholder: placeholder.as_ref(),
          outlined_opaque_fill: None,
          flat_shadow_clip: None,
          children_source: false,
          picture_path: None,
        },
        label_start,
        &path_extrusions,
        label
          .as_ref()
          .is_some_and(|label| diagram_uses_compatible_line_spacing(&label.text_body)),
      );
    }
    if interleave {
      // Another arrow can cover a connector's label, so paint it with the arrow.
      items.append(&mut layers.shapes);
      items.extend(layers.labels.drain(label_start..).map(|label| label.item));
    }
  }
  if !interleave {
    layers.finish(items, context);
  }
}

fn lower_diagram_drawing(
  context: PptxLoweringContext<'_>,
  data_resource: &super::slide::DiagramDataResource,
  record: &GraphicDataRecord,
  colors: Option<&shared_diagram::DiagramColorPalette>,
  frame: TextFrame,
  items: &mut Vec<PageItem>,
  mut summary: Option<&mut PptxLayoutSummary>,
) -> bool {
  let data = &data_resource.model;
  let Some(drawing_resource) = data_resource.drawing.as_deref() else {
    return false;
  };
  let transform = DiagramDrawingTransform::root(
    frame.x_pt,
    frame.y_pt,
    frame.width_pt,
    frame.height_pt,
    drawing_resource
      .drawing
      .shape_tree
      .group_shape_properties
      .transform_group
      .as_deref(),
  );
  let text_orders = shared_diagram::presentation_point_list_orders(data);
  let layout = record.diagram_layout_resource.as_ref().map(|r| &r.layout);
  let text_nodes: HashMap<_, _> = shared_diagram::cached_text_nodes(data, layout).collect();
  // A custom scale on a text algorithm changes its geometry and the fitted
  // font together. The saved drawing can retain both from an earlier fit.
  if layout.is_some_and(|layout| {
    text_nodes
      .values()
      .any(|node| node.needs_scaled_text_layout(layout))
  }) {
    return false;
  }
  let styles = record
    .diagram_style_resource
    .as_ref()
    .map(|resource| shared_diagram::DiagramStyleSource::from_definition(&resource.style));
  let drawing_context = DiagramDrawingLoweringContext {
    import: context.import,
    slide: context.slide,
    drawing_resource,
    text_orders: &text_orders,
    text_nodes: &text_nodes,
    colors,
    styles: styles.as_ref(),
    page_index: context.page_index,
    fixed_output: context.fixed_output,
  };
  let drawing_bounds = shared_diagram::DiagramBounds {
    x: frame.x_pt,
    y: frame.y_pt,
    width: frame.width_pt,
    height: frame.height_pt,
  };
  let root_group_fill = diagram_group_common_fill(
    context.import,
    context.slide,
    &drawing_resource.drawing.shape_tree.group_shape_properties,
    drawing_bounds,
    None,
  );
  let mut layers = diagram_scene::DiagramLayers::new(data, drawing_bounds);
  for choice in &drawing_resource.drawing.shape_tree.shape_tree_choice {
    match choice {
      dsp::ShapeTreeChoice::Shape(shape) => lower_diagram_drawing_shape(
        drawing_context,
        shape,
        transform,
        root_group_fill.as_ref(),
        &mut layers,
        summary.as_deref_mut(),
      ),
      dsp::ShapeTreeChoice::GroupShape(group) => lower_diagram_drawing_group(
        drawing_context,
        group,
        transform,
        root_group_fill.as_ref(),
        &mut layers,
        summary.as_deref_mut(),
      ),
    }
  }
  if layers.shapes.is_empty() && layers.labels.is_empty() {
    return false;
  }
  layers.finish(items, context);
  true
}

#[derive(Clone, Copy)]
struct DiagramDrawingLoweringContext<'a> {
  import: &'a PowerPointImport,
  slide: &'a SlidePersist,
  drawing_resource: &'a super::slide::DiagramDrawingResource,
  text_orders: &'a HashMap<String, usize>,
  text_nodes: &'a HashMap<&'a str, shared_diagram::CachedTextNode<'a>>,
  colors: Option<&'a shared_diagram::DiagramColorPalette>,
  styles: Option<&'a shared_diagram::DiagramStyleSource<'a>>,
  page_index: usize,
  fixed_output: PptxFixedOutputProfile,
}

fn lower_diagram_drawing_group(
  context: DiagramDrawingLoweringContext<'_>,
  group: &dsp::GroupShape,
  parent_transform: DiagramDrawingTransform,
  inherited_group_fill: Option<&common::Fill<'static>>,
  layers: &mut diagram_scene::DiagramLayers<'_>,
  mut summary: Option<&mut PptxLayoutSummary>,
) {
  let group_bounds = diagram_group_bounds(&group.group_shape_properties, parent_transform);
  let group_fill = group_bounds
    .and_then(|bounds| {
      diagram_group_common_fill(
        context.import,
        context.slide,
        &group.group_shape_properties,
        bounds,
        inherited_group_fill,
      )
    })
    .or_else(|| {
      matches!(
        group
          .group_shape_properties
          .group_shape_properties_choice1
          .as_ref(),
        Some(dsp::GroupShapePropertiesChoice::GroupFill)
      )
      .then(|| inherited_group_fill.cloned())
      .flatten()
    });
  let transform =
    parent_transform.for_group(group.group_shape_properties.transform_group.as_deref());
  for choice in &group.group_shape_choice {
    match choice {
      dsp::GroupShapeChoice::Shape(shape) => lower_diagram_drawing_shape(
        context,
        shape,
        transform,
        group_fill.as_ref(),
        layers,
        summary.as_deref_mut(),
      ),
      dsp::GroupShapeChoice::GroupShape(group) => lower_diagram_drawing_group(
        context,
        group,
        transform,
        group_fill.as_ref(),
        layers,
        summary.as_deref_mut(),
      ),
    }
  }
}

fn lower_diagram_drawing_shape(
  context: DiagramDrawingLoweringContext<'_>,
  shape: &dsp::Shape,
  transform: DiagramDrawingTransform,
  group_fill: Option<&common::Fill<'static>>,
  layers: &mut diagram_scene::DiagramLayers<'_>,
  mut summary: Option<&mut PptxLayoutSummary>,
) {
  let Some(bounds) = diagram_shape_bounds(&shape.shape_properties, transform) else {
    return;
  };
  let properties = &shape.shape_properties;
  let style = shape.shape_style.as_deref();
  let geometry_properties = context
    .text_nodes
    .get(shape.model_id.as_str())
    .map(shared_diagram::CachedTextNode::geometry_properties);
  let style_label = geometry_properties.and_then(|p| p.presentation_style_label.as_deref());
  let palette_paint = |channel| {
    let (color, opacity) = shared_diagram::DiagramPalette::paint(
      context.colors?,
      channel,
      style_label?,
      geometry_properties,
      0,
    );
    color.map(|color| DisplayPaint {
      color: pdf_rgb_color(color),
      opacity,
    })
  };
  let palette_fill = palette_paint(shared_diagram::DiagramPaintChannel::Fill);
  let format_scheme = slide_theme(context.import, context.slide).map(|theme| &theme.format_scheme);
  let quick_style = context
    .styles
    .zip(style_label)
    .and_then(|(styles, label)| styles.lookup(label).0);
  let effect_reference = style.map(|style| style.effect_reference.as_ref());
  let theme_effect =
    effect_reference.and_then(|reference| format_scheme?.get_effect_style_source(reference.index));
  let source = diagram_drawing_effect_source(properties)
    .or_else(|| theme_effect.and_then(effect_style_source));
  let effect_placeholder = palette_paint(shared_diagram::DiagramPaintChannel::Effect)
    .or(palette_fill)
    .map(|paint| diagram_rgb_color(paint.color, paint.opacity))
    .or_else(|| {
      Color::from_effect_reference_choice(effect_reference?.effect_reference_choice.as_ref()?)
    });
  let rotation = diagram_drawing_shape_rotation(properties);
  let authored_roll = rotation as f32 / 60_000.0;
  let scene = properties
    .scene3_d_type
    .as_deref()
    .or_else(|| theme_effect?.scene3_d_type.as_deref());
  let surface = properties
    .shape3_d_type
    .as_deref()
    .or_else(|| theme_effect?.shape3_d_type.as_deref());
  let camera_owns_rotation = surface.is_some()
    && layers.uses_local_camera(scene)
    && !diagram_shape_has_blip_fill(properties);
  let path_rotation = if camera_owns_rotation { 0 } else { rotation };
  let front_brush_roll = scene
    .filter(|scene| camera_owns_rotation && is_orthographic_front_plane(scene))
    .map(|_| authored_roll);
  let shape_content_start = layers.shapes.len();
  if let Some(summary) = summary.as_deref_mut() {
    record_diagram_draw_shape_summary(summary, context.page_index, shape, bounds, transform);
  }
  let explicit_fill = diagram_shape_common_fill(
    context.import,
    context.slide,
    &shape.shape_properties,
    bounds,
    group_fill,
  );
  let geometry = if camera_owns_rotation {
    shared_diagram::drawing_shape_model_paths(properties, bounds)
  } else {
    shared_diagram::drawing_shape_paths(properties, bounds)
  };
  let fill_images = diagram_shape_blip_fill_image_items(
    context.import,
    context.slide,
    context.drawing_resource,
    &shape.shape_properties,
    bounds,
    geometry.as_deref(),
  );
  layers
    .shapes
    .extend(fill_images.into_iter().map(PageItem::Image));
  let fill = explicit_fill
    .or_else(|| {
      if properties.shape_properties_choice2.is_some() {
        return None;
      }
      let reference = style?.fill_reference.as_ref();
      if matches!(reference.index, 0 | 1000) {
        return None;
      }
      let format = format_scheme?;
      let matrix_fill = format
        .get_fill_style(reference.index)
        .or_else(|| format.get_fill_style(quick_style?.fill_reference.index))?;
      let placeholder = palette_fill
        .map(|paint| diagram_rgb_color(paint.color, paint.opacity))
        .or_else(|| Color::from_fill_reference_choice(reference.fill_reference_choice.as_ref()?));
      diagram_format_matrix_fill(
        context.import,
        context.slide,
        matrix_fill,
        placeholder.as_ref(),
        palette_fill,
        bounds,
      )
    })
    .unwrap_or(common::Fill::None);
  let line_reference = style.map(|style| style.line_reference.as_ref());
  let themed_outline = line_reference
    .and_then(|reference| format_scheme?.get_line_style(reference.index))
    .and_then(|line| line.source_outline.as_deref());
  let direct_outline = properties.outline.as_deref();
  let stroke =
    common::drawingml_stroke::merge_outlines(themed_outline, direct_outline).and_then(|outline| {
      let placeholder = line_reference.and_then(|reference| {
        Color::from_line_reference_choice(reference.line_reference_choice.as_ref()?)
      });
      let paint = if direct_outline.is_none_or(|outline| outline.outline_choice1.is_none())
        && let Some(paint) = palette_paint(shared_diagram::DiagramPaintChannel::Line)
      {
        DiagramLinePaint::Palette(common_rgb(paint.color, paint.opacity))
      } else {
        DiagramLinePaint::Outline(placeholder.as_ref())
      };
      diagram_outline_stroke(context.import, context.slide, &outline, bounds, paint)
    });
  let has_shape_paint = layers.shapes.len() > shape_content_start
    || !matches!(fill, common::Fill::None)
    || stroke.is_some();
  let path_extrusions = if let Some(geometry) = geometry {
    let (paths, extrusion) = diagram_drawing_shape_path_items(
      properties,
      bounds,
      geometry,
      fill,
      stroke,
      path_rotation,
      front_brush_roll,
    );
    layers.shapes.extend(paths.into_iter().map(PageItem::Path));
    extrusion
  } else {
    layers
      .shapes
      .push(PageItem::Path(diagram_drawing_fallback_rectangle_path(
        path_rotation,
        bounds,
        fill,
        stroke,
      )));
    Vec::new()
  };
  let label_start = layers.labels.len();
  let compatible_line_spacing =
    lower_diagram_drawing_label(context, shape, bounds, transform, layers, summary);
  // A fill reference of zero can leave a geometry with no painted source.
  // Its shadow needs a painted label or a visible shape.
  if !has_shape_paint
    && layers.labels.len() == label_start
    && surface.is_none()
    && scene.is_none()
    && !layers.has_scene()
  {
    return;
  }
  layers.shape_effects(
    shape_content_start,
    ShapeEffectRasterContext {
      resources: ShapeEffectResources::Slide {
        import: context.import,
        slide: context.slide,
      },
      fixed_output: context.fixed_output,
      source,
      scene3d: scene,
      shape3d: surface,
      bounds: common_rect(bounds.x, bounds.y, bounds.width, bounds.height),
      rotation_degrees: path_rotation as f32 / 60_000.0,
      camera_shape_rotation_degrees: authored_roll,
      placeholder: effect_placeholder.as_ref(),
      outlined_opaque_fill: None,
      flat_shadow_clip: None,
      children_source: false,
      picture_path: None,
    },
    label_start,
    &path_extrusions,
    compatible_line_spacing,
  );
}

fn lower_diagram_drawing_label(
  context: DiagramDrawingLoweringContext<'_>,
  shape: &dsp::Shape,
  bounds: shared_diagram::DiagramBounds,
  transform: DiagramDrawingTransform,
  layers: &mut diagram_scene::DiagramLayers<'_>,
  summary: Option<&mut PptxLayoutSummary>,
) -> bool {
  let Some(text_body) = shape.text_body.as_deref() else {
    return false;
  };
  let mut text_body = TextBody::from_diagram_drawing(text_body);
  let text_node = context.text_nodes.get(shape.model_id.as_str());
  if let Some(node) = text_node {
    text_body.inherit_diagram_text(node);
  }
  if diagram_text_body_is_symbol_only(&text_body)
    && let Some(scene3_d) = shape.shape_properties.scene3_d_type.as_deref()
  {
    text_body
      .body_properties
      .get_or_insert_with(|| Box::new(a::BodyProperties::default()))
      .scene3_d_type = Some(Box::new(scene3_d.clone()));
    text_body.has_body_properties = true;
  }
  if text_body
    .paragraphs
    .iter()
    .flat_map(|paragraph| &paragraph.runs)
    .all(|run| run.text.trim().is_empty())
  {
    return false;
  }
  let text_frame = diagram_drawing_text_frame(shape, bounds, transform, &text_body);
  record_smartart_text_shape(
    summary,
    context.page_index,
    &text_body,
    text_frame.text_area_x_pt,
    text_frame.text_area_y_pt,
    text_frame.frame,
  );
  let font_reference = diagram_drawing_font(context, shape, text_node);
  let mut lowered_text_items = Vec::new();
  lower_text_body_at_with_style(
    context.import,
    text_frame.frame,
    &text_body,
    TextStyleLoweringInputs {
      font_reference: font_reference.as_ref(),
      cached_diagram_rotation_deg: Some(text_frame.rotation_deg),
      rotation_center_pt: text_frame.rotation_center_pt,
      ..TextStyleLoweringInputs::default()
    },
    TextLoweringRuntime {
      slide: Some(context.slide),
      fixed_output: context.fixed_output,
      ..TextLoweringRuntime::default()
    },
    None,
    &mut lowered_text_items,
  );
  for item in &mut lowered_text_items {
    if let PageItem::Text(text) = item {
      text.preserve_text_portion = true;
    }
  }
  if let Some(center) = text_frame.rotation_center_pt {
    rotate_text_items_about(&mut lowered_text_items, center, text_frame.rotation_deg);
  }
  let order = context
    .text_orders
    .get(shape.model_id.as_str())
    .copied()
    .unwrap_or(usize::MAX);
  let start = layers.labels.len();
  layers.labels.extend(
    lowered_text_items
      .into_iter()
      .map(|item| DiagramDrawingTextItem {
        order,
        paragraph_order: 0,
        item,
      }),
  );
  if layers.has_scene() {
    let b = shape
      .transform2_d
      .as_deref()
      .and_then(|t| diagram_text_transform_bounds(t, transform))
      .unwrap_or(bounds);
    layers.flat_label(
      start,
      &text_body,
      (b.x + b.width * 0.5, b.y + b.height * 0.5),
    );
  }
  diagram_uses_compatible_line_spacing(&text_body)
}
struct DiagramDrawingTextItem {
  order: usize,
  paragraph_order: usize,
  item: PageItem,
}

struct DiagramTextLoweringStyle<'a> {
  rotation_center: Option<(f32, f32)>,
  font_reference: Option<&'a FontStyleReference>,
  table_text_style: Option<&'a TableStyleTextProperties>,
  shape_hyperlink_url: Option<&'a str>,
  base_font_size_pt: Option<f32>,
  font_scale: f32,
  line_scale: f32,
  measure_only: bool,
  shape_order: usize,
  shape_rotation_deg: f32,
}

fn lower_diagram_text_body_at_with_style_and_scale(
  context: PptxLoweringContext<'_>,
  frame: TextFrame,
  text_body: &TextBody,
  style_inputs: DiagramTextLoweringStyle<'_>,
  mut summary: Option<&mut PptxLayoutSummary>,
  items: &mut Vec<DiagramDrawingTextItem>,
) -> f32 {
  let PptxLoweringContext {
    import,
    slide,
    page_index,
    ..
  } = context;
  let frame = frame.on_writing_axes(text_body.display_properties.vertical);
  let mut options = TextLoweringOptions::from_text_body(text_body);
  options.set_diagram_font_cell(text_body);
  options.fit_whole_words = options.auto_fit == TextAutoFit::Shape;
  options.font_scale = style_inputs.font_scale;
  options.line_scale = style_inputs.line_scale;
  options.use_nominal_font_size = style_inputs.measure_only;
  options.rotation_center_pt = rotated_text_area_center(frame, options.rotation_deg);
  let mut base_style = text_base_style(
    import,
    Some(slide),
    text_body,
    style_inputs.table_text_style,
    style_inputs.base_font_size_pt,
    style_inputs.shape_rotation_deg,
    None,
  );
  // Regenerated SmartArt text uses its own 12 pt kerning threshold.
  // Paragraph and run formatting can still override it.
  base_style.kerning_minimum_size_pt = Some(12.0);
  let mut text_metrics = TextMetrics::for_powerpoint_text(options.compatible_line_spacing);
  let paragraphs = text_body.layout_paragraphs();
  let layout_context = TextBodyLayoutContext {
    import,
    slide: Some(slide),
    image_resources: None,
    frame,
    base_style: &base_style,
    font_reference: style_inputs.font_reference,
    table_text_style: style_inputs.table_text_style,
    options: &options,
    slide_number: 1,
  };
  let prepared_body = prepare_text_body(
    layout_context,
    &paragraphs,
    text_body.display_properties.anchor,
    &mut text_metrics,
    PowerPointAdvanceGrid::Printer,
  );
  let estimated_height = prepared_body.height_pt;
  let y_pt = match text_body.display_properties.anchor {
    a::TextAnchoringTypeValues::Center
    | a::TextAnchoringTypeValues::Justified
    | a::TextAnchoringTypeValues::Distributed => {
      frame.y_pt + (frame.height_pt - estimated_height) / 2.0
    }
    a::TextAnchoringTypeValues::Bottom => frame.y_pt + frame.height_pt - estimated_height,
    a::TextAnchoringTypeValues::Top => frame.y_pt,
  };

  let (mut cursor, anchor_offset_pt) = TextCursor::anchored(frame, y_pt, &options);
  let mut auto_numbering = AutoNumberingState::default();
  for (paragraph_index, (paragraph, prepared)) in
    paragraphs.iter().zip(prepared_body.paragraphs).enumerate()
  {
    let mut paragraph_items = Vec::new();
    let clipped = lower_paragraph(
      ParagraphLoweringContext {
        import,
        slide: Some(slide),
        options: &options,
        frame,
        shape_hyperlink_url: style_inputs.shape_hyperlink_url,
        image_resources: None,
        page_index,
        paragraph_count: paragraphs.len(),
        center_offset_pt: prepared_body.center_offset_pt,
        anchored_block: prepared_body.anchored_block,
        anchor_offset_pt,
        block_y_pt: y_pt,
      },
      paragraph,
      paragraph_index,
      prepared,
      ParagraphLoweringOutput {
        summary: summary.as_deref_mut(),
        cursor: &mut cursor,
        items: &mut paragraph_items,
        text_metrics: &mut text_metrics,
        auto_numbering: &mut auto_numbering,
        stacked: None,
        word_art: None,
      },
    );
    let order = paragraph
      .diagram_source_order
      .unwrap_or(style_inputs.shape_order);
    items.extend(paragraph_items.into_iter().map(|mut item| {
      if let PageItem::Text(text_item) = &mut item {
        text_item.preserve_text_portion = true;
        if style_inputs.shape_rotation_deg.abs() > f32::EPSILON {
          text_item.style.rotation_deg += style_inputs.shape_rotation_deg;
          text_item.rotation_center_pt = style_inputs.rotation_center;
        }
      }
      DiagramDrawingTextItem {
        order: style_inputs.shape_order,
        paragraph_order: order,
        item,
      }
    }));
    if clipped {
      break;
    }
  }
  if estimated_height == 0.0
    && !paragraphs.is_empty()
    && !paragraphs.iter().any(paragraph_has_printable_run)
  {
    estimate_wrapped_text_body_height(layout_context, &paragraphs, &mut text_metrics)
  } else {
    estimated_height
  }
}

struct DiagramLabel {
  frame: DiagramLabelFrame,
  text_body: TextBody,
  font_reference: Option<FontStyleReference>,
  sync_auto_fit: bool,
  font_scale: f32,
  line_scale: f32,
}

#[derive(Clone, Copy)]
struct DiagramTextMeasurement<'a> {
  context: PptxLoweringContext<'a>,
  frame: TextFrame,
  text_body: &'a TextBody,
  font_reference: Option<&'a FontStyleReference>,
  base_font_size_pt: Option<f32>,
}

#[derive(Clone, Copy)]
struct DiagramLabelFrame {
  outer: TextFrame,
  relative_margins: [Option<shared_diagram::DiagramFontMargin>; 4],
}

impl DiagramLabelFrame {
  fn insets(self, body: &TextBody, size: Option<f32>) -> [f32; 4] {
    let mut insets = text_body_insets_pt(body);
    if let Some(size) = size {
      for (inset, margin) in insets.iter_mut().zip(self.relative_margins) {
        if let Some(margin) = margin {
          *inset = margin.points(size);
        }
      }
    }
    insets
  }

  fn content(self, body: &TextBody, size: Option<f32>) -> TextFrame {
    inset_text_frame(
      self.outer,
      TextDistances::default(),
      self.insets(body, size),
    )
  }

  fn center(self) -> (f32, f32) {
    (
      self.outer.x_pt + self.outer.width_pt * 0.5,
      self.outer.y_pt + self.outer.height_pt * 0.5,
    )
  }
}

fn is_generated_connector_label(shape: &shared_diagram::DiagramShape) -> bool {
  !shape.draw_geometry
    && shape.is_connector
    && shape.connector_dimension == dgm::ConnectorDimensionValues::TwoDimension
    && shape.preset_geometry.is_some()
}

fn diagram_label_frame(shape: &shared_diagram::DiagramShape) -> DiagramLabelFrame {
  let bounds = shared_diagram::DiagramBounds {
    x: shape.x,
    y: shape.y,
    width: shape.width,
    height: shape.height,
  };
  let preset =
    diagram_model_shape_preset(shape).and_then(|preset| preset_text_rectangle(preset, bounds));
  let b = preset.unwrap_or(bounds);
  let mut center = (b.x + b.width * 0.5, b.y + b.height * 0.5);
  let follows_preset = shape.draw_geometry || is_generated_connector_label(shape);
  let rotation = if follows_preset && preset.is_some() {
    // A preset text rectangle follows reflection and rotation of the shape.
    // Only the separate text pre-rotation changes the dimensions of its
    // layout frame.
    let shape_center = (shape.x + shape.width * 0.5, shape.y + shape.height * 0.5);
    let reflection = shared_diagram::diagram_shape_reflection(
      shape
        .shape_properties
        .as_deref()
        .and_then(|properties| properties.transform2_d.as_deref()),
      kurbo::Point::new(f64::from(shape_center.0), f64::from(shape_center.1)),
    );
    let reflected = reflection * kurbo::Point::new(f64::from(center.0), f64::from(center.1));
    center = rotate_point(
      reflected.x as f32,
      reflected.y as f32,
      shape_center.0,
      shape_center.1,
      shape.shape_rotation_deg.to_radians(),
    );
    shape.text_rotation_deg - shape.shape_rotation_deg
  } else {
    shape.text_rotation_deg
  };
  let (mut width, mut height) = (b.width, b.height);
  if (rotation.abs() % 180.0 - 90.0).abs() < 0.001 {
    std::mem::swap(&mut width, &mut height);
  }
  DiagramLabelFrame {
    outer: TextFrame {
      x_pt: center.0 - width * 0.5,
      y_pt: center.1 - height * 0.5,
      width_pt: width,
      height_pt: height,
    },
    relative_margins: shape.text_body.fitted_margins,
  }
}

fn diagram_label_font(diagram_shape: &shared_diagram::DiagramShape) -> Option<FontStyleReference> {
  diagram_shape.style.as_deref().map(|style| {
    diagram_font_style_reference(
      &style.font_reference,
      diagram_shape
        .text_fill
        .map(|color| diagram_rgb_color(pdf_rgb_color(color), 1.0)),
    )
  })
}

fn diagram_label_scales(
  context: PptxLoweringContext<'_>,
  diagram_shape: &shared_diagram::DiagramShape,
  text_body: &TextBody,
  text_frame: DiagramLabelFrame,
  font_reference: Option<&FontStyleReference>,
) -> (f32, f32) {
  let options = TextLoweringOptions::from_text_body(text_body);
  let sync_auto_fit = text_body.display_properties.auto_fit == TextAutoFit::Shape;
  if sync_auto_fit {
    let (initial, line_scale) = text_auto_fit_scales(&options);
    if diagram_shape.text_body.layout_font_fixed {
      return (1.0, line_scale);
    }
    let base = diagram_shape.font_size_pt.unwrap_or_default();
    let initial = diagram_shape
      .text_body
      .maximum_layout_font_size_pt
      .filter(|_| base > f32::EPSILON)
      .map_or(initial, |limit| initial.min(limit / base));
    let measure = |scale| {
      let frame = text_frame.content(text_body, diagram_shape.font_size_pt.map(|s| s * scale));
      let measurement = DiagramTextMeasurement {
        context,
        frame,
        text_body,
        font_reference,
        base_font_size_pt: diagram_shape.font_size_pt,
      };
      diagram_text_required_size(measurement, scale, line_scale).map_or((1.0, 1.0), |(w, h)| {
        (frame.width_pt / w, frame.height_pt / h)
      })
    };
    let (w, h) = measure(initial);
    if w >= 1.0 && h >= 1.0 {
      return (initial, line_scale);
    }
    if base <= f32::EPSILON {
      return (initial * w.min(h).min(1.0), line_scale);
    }
    let min = diagram_shape
      .minimum_font_size_pt
      .unwrap_or(MINIMUM_TEXT_FONT_SIZE_PT)
      .max(MINIMUM_TEXT_FONT_SIZE_PT);
    let mut low = min.min(base * initial).ceil() as u32;
    let mut high = (base * initial).floor() as u32;
    // PowerPoint chooses the largest fitting whole-point size. Recompute
    // the font-relative DrawingML margins for each candidate and for the
    // synchronized minimum that will finally be painted.
    while low < high {
      let mid = low + (high - low).div_ceil(2);
      let (w, h) = measure(mid as f32 / base);
      if w >= 1.0 && h >= 1.0 {
        low = mid;
      } else {
        high = mid - 1;
      }
    }
    ((low as f32 / base).min(initial), line_scale)
  } else {
    text_auto_fit_scales(&options)
  }
}

fn diagram_text_required_size(
  measurement: DiagramTextMeasurement<'_>,
  font_scale: f32,
  line_scale: f32,
) -> Option<(f32, f32)> {
  let mut probe_items = Vec::new();
  let estimated_height = lower_diagram_text_body_at_with_style_and_scale(
    measurement.context,
    measurement.frame,
    measurement.text_body,
    DiagramTextLoweringStyle {
      font_reference: measurement.font_reference,
      table_text_style: None,
      shape_hyperlink_url: None,
      base_font_size_pt: measurement.base_font_size_pt,
      font_scale,
      line_scale,
      measure_only: true,
      shape_order: 0,
      shape_rotation_deg: 0.0,
      rotation_center: None,
    },
    None,
    &mut probe_items,
  );
  let mut text_metrics = TextMetrics::new();
  let mut left = f32::INFINITY;
  let mut top = f32::INFINITY;
  let mut right = f32::NEG_INFINITY;
  let mut bottom = f32::NEG_INFINITY;
  for probe in &probe_items {
    let PageItem::Text(text) = &probe.item else {
      continue;
    };
    // A space retained at a soft line break has no ink at the fitted edge.
    // Following runs already start after any inter-run whitespace.
    let width = text_metrics.measure_text(
      text.text.trim_end_matches(is_breakable_wrap_space),
      &text.style,
    );
    left = left.min(text.x_pt);
    top = top.min(text.y_pt);
    right = right.max(text.x_pt + width);
    bottom = bottom.max(text.y_pt + text.line_height_pt);
  }
  if !left.is_finite() || !top.is_finite() || !right.is_finite() || !bottom.is_finite() {
    return (estimated_height > 0.0).then_some((f32::EPSILON, estimated_height));
  }
  Some((
    (right - left).max(f32::EPSILON),
    estimated_height.max(bottom - top).max(f32::EPSILON),
  ))
}

fn diagram_model_shape_path_items(
  shape: &shared_diagram::DiagramShape,
  mut fill: common::Fill<'static>,
  stroke: Option<common::Stroke<'static>>,
  quick_style_fill: bool,
  camera_owns_rotation: bool,
) -> Option<(Vec<common::PathItem<'static>>, Vec<bool>)> {
  let bounds = shared_diagram::DiagramBounds {
    x: shape.x,
    y: shape.y,
    width: shape.width,
    height: shape.height,
  };
  let paths = if camera_owns_rotation {
    shape.model_drawing_paths()?
  } else {
    shape.drawing_paths()?
  };
  if quick_style_fill && let common::Fill::Gradient(gradient) = &mut fill {
    fit_diagram_page_fixed_gradient(
      gradient,
      &paths,
      bounds,
      camera_owns_rotation.then_some(shape.shape_rotation_deg),
      shape.shape_rotation_deg != 0.0 && !camera_owns_rotation,
    );
  }
  Some(diagram_path_items(bounds, paths, fill, stroke))
}

fn diagram_model_shape_preset(shape: &shared_diagram::DiagramShape) -> Option<&a::PresetGeometry> {
  match shape
    .shape_properties
    .as_deref()
    .and_then(|properties| properties.shape_properties_choice1.as_ref())
  {
    Some(dgm::ShapePropertiesChoice::PresetGeometry(preset)) => Some(preset),
    Some(dgm::ShapePropertiesChoice::CustomGeometry(_)) => None,
    None => shape.preset_geometry.as_deref(),
  }
}

pub(super) fn png_image_item(data: Bytes, raster_bounds: common::Rect) -> ImageItem {
  ImageItem {
    x_pt: raster_bounds.origin.x.0,
    y_pt: raster_bounds.origin.y.0,
    width_pt: raster_bounds.size.width.0,
    height_pt: raster_bounds.size.height.0,
    crop: ImageCrop::default(),
    clip_path: Vec::new(),
    rotation_deg: 0.0,
    flip_horizontal: false,
    flip_vertical: false,
    data,
    content_type: Some("image/png".to_string()),
    blip_compression_state: crate::common::BlipCompressionState::Unspecified,
    metafile_monochrome_dib_palette_override: None,
    metafile_background_color: None,
    metafile_external_header: None,
    metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
    metafile_semantic_text_includes_raster_backdrop: false,
    alt_text: None,
    hyperlink_url: None,
    floating: false,
    behind_text: false,
  }
}

fn diagram_blip_placeholder_image_item(bounds: shared_diagram::DiagramBounds) -> Option<ImageItem> {
  if bounds.width <= f32::EPSILON || bounds.height <= f32::EPSILON {
    return None;
  }
  Some(ImageItem {
    x_pt: bounds.x,
    y_pt: bounds.y,
    width_pt: bounds.width,
    height_pt: bounds.height,
    crop: ImageCrop::default(),
    clip_path: Vec::new(),
    rotation_deg: 0.0,
    flip_horizontal: false,
    flip_vertical: false,
    data: transparent_png_1x1()?,
    content_type: Some("image/png".to_string()),
    blip_compression_state: common::BlipCompressionState::NotApplicable,
    metafile_monochrome_dib_palette_override: None,
    metafile_background_color: None,
    metafile_external_header: None,
    metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
    metafile_semantic_text_includes_raster_backdrop: false,
    alt_text: None,
    hyperlink_url: None,
    floating: false,
    behind_text: false,
  })
}

fn diagram_text_body(shape: &shared_diagram::DiagramShape) -> TextBody {
  let source = &shape.text_body;
  let theme_font = shape
    .style
    .as_deref()
    .is_some_and(|style| style.font_reference.index != a::FontCollectionIndexValues::None);
  let mut display_properties = source
    .body_properties
    .as_deref()
    .map(TextBodyDisplayProperties::from_body_properties)
    .unwrap_or_default();
  if source.auto_fit {
    // A regenerated SmartArt label fits words inside the layout slot even
    // when the data point retains wrap="none" from its source text body.
    display_properties.word_wrap = true;
    display_properties.auto_fit = TextAutoFit::Shape;
  }
  TextBody {
    has_body_properties: source.body_properties.is_some(),
    has_noninherited_body_properties: source
      .body_properties
      .as_deref()
      .is_some_and(has_noninherited_body_properties),
    body_properties: source.body_properties.clone(),
    display_properties,
    has_list_style: source.list_style.is_some(),
    list_style: source
      .list_style
      .as_deref()
      .map(TextListStyle::from_dml_list_style),
    paragraphs: source
      .paragraphs
      .iter()
      .map(|paragraph| TextParagraph {
        diagram_source_order: paragraph.source_order,
        diagram_font_based_bullet_indent: source.uses_font_based_bullet_indent(paragraph),
        // The shared layout has already resolved these indents when it owns
        // the final font sizes.
        diagram_synthesized_bullet_left_margin: paragraph.synthesized_bullet_left_margin
          && !source.layout_font_fixed,
        diagram_synthesized_bullet_indent: paragraph.synthesized_bullet_indent
          && !source.layout_font_fixed,
        level: paragraph.level,
        default_left_margin_emu: 0,
        placeholder_paragraph_properties: None,
        paragraph_properties: paragraph.paragraph_properties.clone(),
        end_paragraph_run_properties: paragraph.end_paragraph_run_properties.clone(),
        master_paragraph_style: None,
        text_paragraph_style: None,
        runs: paragraph
          .runs
          .iter()
          .map(|run| TextRun {
            text: run.text.clone(),
            kind: match run.kind {
              shared_diagram::DiagramTextRunKind::Run => TextRunKind::Run,
              shared_diagram::DiagramTextRunKind::Break => TextRunKind::Break,
              shared_diagram::DiagramTextRunKind::Field => TextRunKind::Field,
              shared_diagram::DiagramTextRunKind::Math => TextRunKind::Math,
            },
            hyperlink_url: None,
            field_type: run.field_type.clone(),
            // The quick style selects the face for the visible text. Keep
            // direct emphasis and the insertion mark's own font slots.
            run_properties: run.run_properties.clone().map(|mut properties| {
              if theme_font {
                properties.latin_font = None;
                properties.complex_script_font = None;
              }
              properties
            }),
            math_source: None,
            field_paragraph_properties: run.field_paragraph_properties.clone(),
          })
          .collect(),
      })
      .collect(),
  }
}

fn diagram_text_body_is_symbol_only(text_body: &TextBody) -> bool {
  let mut saw_symbol = false;
  for character in text_body
    .paragraphs
    .iter()
    .flat_map(|paragraph| paragraph.runs.iter())
    .flat_map(|run| run.text.chars())
  {
    if character.is_whitespace() {
      continue;
    }
    if character.is_alphanumeric() || (character as u32) < 0x2000 {
      return false;
    }
    saw_symbol = true;
  }
  saw_symbol
}

fn diagram_model_shape_common_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  properties: &dgm::ShapeProperties,
  bounds: shared_diagram::DiagramBounds,
) -> Option<common::Fill<'static>> {
  match properties.shape_properties_choice2.as_ref()? {
    dgm::ShapePropertiesChoice2::SolidFill(fill) => {
      diagram_solid_fill(import, slide, fill.as_ref())
    }
    dgm::ShapePropertiesChoice2::GradientFill(fill) => {
      diagram_gradient_fill(import, slide, fill.as_ref(), bounds)
    }
    dgm::ShapePropertiesChoice2::PatternFill(fill) => Some(common::Fill::Pattern(
      pattern_fill_for_optional_slide(import, Some(slide), fill.as_ref(), None),
    )),
    dgm::ShapePropertiesChoice2::NoFill(_)
    | dgm::ShapePropertiesChoice2::BlipFill(_)
    | dgm::ShapePropertiesChoice2::GroupFill => None,
  }
}

fn diagram_quick_style_fill(
  context: PptxLoweringContext<'_>,
  shape: &shared_diagram::DiagramShape,
  has_palette_fill: bool,
  bounds: shared_diagram::DiagramBounds,
) -> common::Fill<'static> {
  let color = pdf_rgb_color(shape.fill);
  let opacity = shape.fill_opacity;
  let fallback = common::Fill::Solid(common_rgb(color, opacity));
  let Some(reference) = shape.style.as_deref().map(|style| &style.fill_reference) else {
    return fallback;
  };
  if matches!(reference.index, 0 | 1000) {
    return common::Fill::None;
  }
  let Some(fill) = slide_theme(context.import, context.slide)
    .and_then(|theme| theme.format_scheme.get_fill_style(reference.index))
  else {
    return fallback;
  };
  let placeholder = if has_palette_fill {
    Some(diagram_rgb_color(color, opacity))
  } else {
    reference
      .fill_reference_choice
      .as_ref()
      .and_then(Color::from_fill_reference_choice)
  };
  diagram_format_matrix_fill(
    context.import,
    context.slide,
    fill,
    placeholder.as_ref(),
    has_palette_fill.then_some(DisplayPaint { color, opacity }),
    bounds,
  )
  .unwrap_or(fallback)
}

fn diagram_format_matrix_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  fill: &FillProperties,
  placeholder: Option<&Color>,
  palette: Option<DisplayPaint>,
  bounds: shared_diagram::DiagramBounds,
) -> Option<common::Fill<'static>> {
  let paint = |source: &Color| {
    // Fixed gradient stops take the palette color. A placeholder stop
    // retains its transforms when the palette provides its base color.
    if palette.is_some()
      && !matches!(source, Color::Scheme(scheme) if scheme.value == a::SchemeColorValues::PhColor)
    {
      return palette;
    }
    display_paint_for_optional_slide_with_transform_precision(
      import,
      Some(slide),
      source,
      placeholder,
    )
  };
  match &fill.kind {
    FillKind::None => Some(common::Fill::None),
    // A palette supplies the entire solid paint, including its transforms
    // and opacity. The format-matrix color resolves only without a palette.
    FillKind::Solid(source) => palette
      .or_else(|| source.as_ref().and_then(paint))
      .map(|p| common::Fill::Solid(common_rgb(p.color, p.opacity))),
    FillKind::Gradient(gradient) => bounded_gradient_fill(gradient, bounds, None, paint),
    FillKind::ResolvedBrush(fill) => Some((**fill).clone()),
    FillKind::Pattern(pattern) => Some(common::Fill::Pattern(pattern_fill_for_optional_slide(
      import,
      Some(slide),
      pattern,
      placeholder,
    ))),
    _ => None,
  }
}

fn diagram_solid_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  fill: &a::SolidFill,
) -> Option<common::Fill<'static>> {
  let color = Color::from_solid_fill_choice(fill.solid_fill_choice.as_ref()?)?;
  let paint = display_paint_for_slide(import, slide, &color, None)?;
  Some(common::Fill::Solid(common_rgb(paint.color, paint.opacity)))
}

fn diagram_gradient_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  fill: &a::GradientFill,
  bounds: shared_diagram::DiagramBounds,
) -> Option<common::Fill<'static>> {
  gradient_fill_for_optional_slide(import, Some(slide), fill, None, bounds)
}

fn powerpoint_path_gradient(
  fill: &a::GradientFill,
  path: &a::PathGradientFill,
  transform: common::Transform,
  stops: &[common::GradientStop<'_>],
) -> (common::GradientPath, common::GradientInterpolation) {
  let mut path = common::drawingml_gradient::resolve_path_gradient(fill, path, transform);
  // PowerPoint uses the same color ramp for all three path contours.
  let interpolation = powerpoint_gradient_interpolation(stops);
  if path.kind == common::GradientPathKind::Circle {
    let frame = path.transform;
    let circle = common::office_circle_gradient_transform(frame);
    let width = circle.m11.hypot(circle.m12);
    let height = circle.m21.hypot(circle.m22);
    if !path.mirror_tile && width > f32::EPSILON && height > f32::EPSILON {
      // The outer circle encloses the frame. The material's focal rectangle
      // keeps its authored position and size in that original frame.
      let x = frame.m11.hypot(frame.m12) / width;
      let y = frame.m21.hypot(frame.m22) / height;
      path.fill_to = scale_gradient_focus(path.fill_to, x, y);
    }
    path.transform = circle;
  }
  (path, interpolation)
}

fn scale_gradient_focus(focus: common::RelativeRect, x: f32, y: f32) -> common::RelativeRect {
  let rebase = |inset: f32, scale| 0.5 + (inset - 0.5) * scale;
  common::RelativeRect {
    left: rebase(focus.left, x),
    top: rebase(focus.top, y),
    right: rebase(focus.right, x),
    bottom: rebase(focus.bottom, y),
  }
}

fn axis_aligned_gradient_transform(bounds: common::Rect) -> common::Transform {
  common::Transform {
    m11: bounds.size.width.0,
    m12: 0.0,
    m21: 0.0,
    m22: bounds.size.height.0,
    dx: bounds.origin.x,
    dy: bounds.origin.y,
  }
}

fn bounded_fill_for_slide(
  import: &PowerPointImport,
  slide: &SlidePersist,
  fill: &FillProperties,
  bounds: shared_diagram::DiagramBounds,
) -> Option<common::Fill<'static>> {
  match &fill.kind {
    FillKind::Gradient(gradient) => gradient_fill_for_optional_slide(
      import,
      Some(slide),
      gradient,
      fill.placeholder_color.as_ref(),
      bounds,
    ),
    _ => common_fill_for_optional_slide(import, Some(slide), fill),
  }
}

fn gradient_fill_for_optional_slide(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  fill: &a::GradientFill,
  placeholder: Option<&Color>,
  bounds: shared_diagram::DiagramBounds,
) -> Option<common::Fill<'static>> {
  bounded_gradient_fill(fill, bounds, None, |color| {
    display_paint_for_gradient_stop(import, slide, color, placeholder)
  })
}

fn bounded_gradient_fill(
  fill: &a::GradientFill,
  bounds: shared_diagram::DiagramBounds,
  title_shading_path: Option<common::GradientPath>,
  mut paint_for: impl FnMut(&Color) -> Option<DisplayPaint>,
) -> Option<common::Fill<'static>> {
  let mut stops = fill
    .gradient_stop_list
    .as_ref()?
    .gradient_stop
    .iter()
    .filter_map(|stop| {
      let color = stop
        .gradient_stop_choice
        .as_ref()
        .and_then(Color::from_gradient_stop_choice)?;
      let paint = paint_for(&color)?;
      Some(common::GradientStop {
        position: stop.position.as_ratio() as f32,
        color: common_rgb(paint.color, paint.opacity),
        scheme: None,
      })
    })
    .collect::<Vec<_>>();
  super::gradient::normalize_powerpoint_gradient_stops(
    &mut stops,
    title_shading_path.is_none()
      && matches!(
        gradient_geometry(fill),
        a::GradientFillChoice::LinearGradientFill(_)
      ),
  );
  if stops.is_empty() {
    return None;
  }
  let definition_bounds = common_rect(bounds.x, bounds.y, bounds.width, bounds.height);
  let (angle_degrees, scaled, path, interpolation) = if let Some(path) = title_shading_path {
    (
      None,
      false,
      Some(path),
      powerpoint_gradient_interpolation(&stops),
    )
  } else {
    match gradient_geometry(fill) {
      a::GradientFillChoice::LinearGradientFill(linear) => (
        Some(linear.angle.unwrap_or_default() as f32 / 60_000.0),
        linear.scaled.as_ref().is_some_and(|value| value.as_bool()),
        None,
        powerpoint_fixed_output_linear_gradient_interpolation(&mut stops),
      ),
      a::GradientFillChoice::PathGradientFill(path) => {
        let (path, interpolation) = powerpoint_path_gradient(
          fill,
          path,
          axis_aligned_gradient_transform(definition_bounds),
          &stops,
        );
        (None, false, Some(path), interpolation)
      }
    }
  };
  Some(common::Fill::Gradient(common::GradientFill {
    reflect_linear_tile_for_pdf: false,
    transform_as_normal: false,
    opaque_for_pdf: false,
    stops,
    angle_degrees,
    definition_bounds: Some(definition_bounds),
    line: angle_degrees
      .filter(|_| scaled)
      .map(|angle| linear_gradient_line(definition_bounds, angle, true)),
    interpolation,
    scaled,
    rotate_with_shape: None,
    path,
  }))
}

fn diagram_fallback_rectangle_path(
  bounds: shared_diagram::DiagramBounds,
  fill: common::Fill<'static>,
  stroke: Option<common::Stroke<'static>>,
) -> common::PathItem<'static> {
  common::PathItem {
    bounds: common_rect(bounds.x, bounds.y, bounds.width, bounds.height),
    points: Vec::new(),
    commands: vec![
      common::PathCommand::MoveTo(common_point(bounds.x, bounds.y)),
      common::PathCommand::LineTo(common_point(bounds.x + bounds.width, bounds.y)),
      common::PathCommand::LineTo(common_point(
        bounds.x + bounds.width,
        bounds.y + bounds.height,
      )),
      common::PathCommand::LineTo(common_point(bounds.x, bounds.y + bounds.height)),
      common::PathCommand::Close,
    ],
    closed: true,
    fill,
    stroke,
  }
}

fn diagram_model_shape_suppresses_fill(properties: &dgm::ShapeProperties) -> bool {
  matches!(
    properties.shape_properties_choice2.as_ref(),
    Some(
      dgm::ShapePropertiesChoice2::NoFill(_)
        | dgm::ShapePropertiesChoice2::BlipFill(_)
        | dgm::ShapePropertiesChoice2::GroupFill
    )
  )
}

fn theme_effect_style(context: PptxLoweringContext<'_>, index: u32) -> Option<&a::EffectStyle> {
  slide_theme(context.import, context.slide)?
    .format_scheme
    .get_effect_style_source(index)
}

fn effect_style_source(style: &a::EffectStyle) -> Option<ShapeEffectSource<'_>> {
  Some(match style.effect_style_choice.as_ref()? {
    a::EffectStyleChoice::EffectList(list) => ShapeEffectSource::List(list),
    a::EffectStyleChoice::EffectDag(dag) => ShapeEffectSource::Dag(dag),
  })
}

fn diagram_model_effect_source(properties: &dgm::ShapeProperties) -> Option<ShapeEffectSource<'_>> {
  match properties.shape_properties_choice3.as_ref() {
    Some(dgm::ShapePropertiesChoice3::EffectList(list)) => {
      Some(ShapeEffectSource::List(list.as_ref()))
    }
    Some(dgm::ShapePropertiesChoice3::EffectDag(dag)) => Some(ShapeEffectSource::Dag(dag.as_ref())),
    None => None,
  }
}

fn diagram_outline(
  import: &PowerPointImport,
  slide: &SlidePersist,
  outline: &a::Outline,
  bounds: shared_diagram::DiagramBounds,
) -> Option<common::Stroke<'static>> {
  diagram_outline_stroke(
    import,
    slide,
    outline,
    bounds,
    DiagramLinePaint::Outline(None),
  )
}

enum DiagramLinePaint<'a> {
  Outline(Option<&'a Color>),
  Palette(common::Color),
}

fn diagram_outline_stroke(
  import: &PowerPointImport,
  slide: &SlidePersist,
  outline: &a::Outline,
  bounds: shared_diagram::DiagramBounds,
  paint: DiagramLinePaint<'_>,
) -> Option<common::Stroke<'static>> {
  let (color, pattern, gradient) = match (outline.outline_choice1.as_ref()?, paint) {
    (a::OutlineChoice::NoFill(_), _) => return None,
    (_, DiagramLinePaint::Palette(color)) => (color, None, None),
    (a::OutlineChoice::SolidFill(fill), DiagramLinePaint::Outline(placeholder)) => {
      let color = Color::from_solid_fill_choice(fill.solid_fill_choice.as_ref()?)?;
      let paint = display_paint_for_slide(import, slide, &color, placeholder)?;
      (common_rgb(paint.color, paint.opacity), None, None)
    }
    (a::OutlineChoice::PatternFill(fill), DiagramLinePaint::Outline(placeholder)) => {
      let pattern =
        pattern_fill_for_optional_slide(import, Some(slide), fill.as_ref(), placeholder);
      (pattern.foreground, Some(pattern), None)
    }
    (a::OutlineChoice::GradientFill(fill), DiagramLinePaint::Outline(_)) => {
      let common::Fill::Gradient(gradient) =
        diagram_gradient_fill(import, slide, fill.as_ref(), bounds)?
      else {
        return None;
      };
      let color = gradient
        .stops
        .first()
        .map(|stop| stop.color)
        .unwrap_or_default();
      (color, None, Some(gradient))
    }
  };
  let mut stroke = common::Stroke {
    width: common::Pt(
      outline
        .width
        .map(|width| units::emu_to_points(i64::from(width)))
        .unwrap_or(0.5),
    ),
    color,
    pattern,
    gradient,
    ..Default::default()
  };
  common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
  Some(stroke)
}

fn diagram_drawing_shape_path_items(
  properties: &dsp::ShapeProperties,
  bounds: shared_diagram::DiagramBounds,
  paths: Vec<common::DrawingPath>,
  mut fill: common::Fill<'static>,
  stroke: Option<common::Stroke<'static>>,
  rotation: i32,
  front_brush_roll: Option<f32>,
) -> (Vec<common::PathItem<'static>>, Vec<bool>) {
  if let common::Fill::Gradient(gradient) = &mut fill {
    let follows_shape = matches!(
      properties.shape_properties_choice2.as_ref(),
      Some(dsp::ShapePropertiesChoice2::GradientFill(source))
        if source.rotate_with_shape.as_ref().is_none_or(|value| value.as_bool())
    );
    // An inherited SmartArt brush uses the page axes and the visible path.
    if follows_shape {
      if rotation != 0 && gradient.path.is_none() {
        let transform = Affine::rotate_about(
          (f64::from(rotation) / 60_000.0).to_radians(),
          (
            f64::from(bounds.x + bounds.width / 2.0),
            f64::from(bounds.y + bounds.height / 2.0),
          ),
        );
        let (start, end) = linear_gradient_line(
          common_rect(bounds.x, bounds.y, bounds.width, bounds.height),
          gradient.angle_degrees.unwrap_or_default(),
          gradient.scaled,
        );
        gradient.line = Some((
          transform_point(start, transform),
          transform_point(end, transform),
        ));
      }
    } else {
      fit_diagram_page_fixed_gradient(gradient, &paths, bounds, front_brush_roll, rotation != 0);
    }
  }
  diagram_path_items(bounds, paths, fill, stroke)
}

fn diagram_path_items(
  bounds: shared_diagram::DiagramBounds,
  paths: Vec<common::DrawingPath>,
  fill: common::Fill<'static>,
  stroke: Option<common::Stroke<'static>>,
) -> (Vec<common::PathItem<'static>>, Vec<bool>) {
  paths
    .into_iter()
    .map(|path| {
      let closed = path
        .commands
        .iter()
        .any(|command| matches!(command, common::PathCommand::Close));
      let item = common::PathItem {
        bounds: common_rect(bounds.x, bounds.y, bounds.width, bounds.height),
        points: Vec::new(),
        commands: path.commands,
        closed,
        fill: path.fill_mode.apply_to_fill(fill.clone()),
        stroke: if path.stroke { stroke.clone() } else { None },
      };
      (item, path.extrusion_allowed)
    })
    .unzip()
}

fn fit_diagram_page_fixed_gradient(
  gradient: &mut common::GradientFill<'_>,
  paths: &[common::DrawingPath],
  bounds: shared_diagram::DiagramBounds,
  front_brush_roll: Option<f32>,
  rotated_on_page: bool,
) {
  let frame = common_rect(bounds.x, bounds.y, bounds.width, bounds.height);
  if let Some(path) = &mut gradient.path {
    if rotated_on_page
      && path.kind == common::GradientPathKind::Circle
      && !path.mirror_tile
      && path.transform
        == common::office_circle_gradient_transform(axis_aligned_gradient_transform(frame))
      && bounds.width > f32::EPSILON
      && bounds.height > f32::EPSILON
      && let Some(ink) = drawing_paths_bounds(paths, Affine::IDENTITY)
      && ink.size.width.0 > f32::EPSILON
      && ink.size.height.0 > f32::EPSILON
    {
      // SmartArt holds the focus in page axes. Rebase the resolved circle
      // onto the rotated outline's bounding rectangle and retain its
      // authored focus in that rectangle.
      let fitted = common::office_circle_gradient_transform(axis_aligned_gradient_transform(ink));
      let x = path.transform.m11 / bounds.width * (ink.size.width.0 / fitted.m11);
      let y = path.transform.m22 / bounds.height * (ink.size.height.0 / fitted.m22);
      path.fill_to = scale_gradient_focus(path.fill_to, x, y);
      path.transform = fitted;
      gradient.definition_bounds = Some(ink);
    }
    return;
  }
  let angle = gradient.angle_degrees.unwrap_or_default();
  if let Some(roll) = front_brush_roll.filter(|roll| *roll != 0.0) {
    let (brush_bounds, to_model) = page_fixed_brush_frame(frame, paths, roll);
    let (start, end) = linear_gradient_line(brush_bounds, angle, gradient.scaled);
    gradient.angle_degrees = Some(angle - roll);
    gradient.definition_bounds = Some(brush_bounds);
    gradient.line = Some((
      transform_point(start, to_model),
      transform_point(end, to_model),
    ));
  } else if let Some(bounds) = drawing_paths_bounds(paths, Affine::IDENTITY) {
    // An unrotated pie sector can occupy only part of its preset frame.
    // PowerPoint fits a page-fixed SmartArt brush to that visible path.
    gradient.definition_bounds = Some(bounds);
    gradient.line = gradient
      .scaled
      .then(|| linear_gradient_line(bounds, angle, true));
  }
}

fn diagram_drawing_shape_rotation(properties: &dsp::ShapeProperties) -> i32 {
  properties
    .transform2_d
    .as_deref()
    .and_then(|transform| transform.rotation)
    .unwrap_or_default()
}

fn diagram_drawing_fallback_rectangle_path(
  rotation: i32,
  bounds: shared_diagram::DiagramBounds,
  fill: common::Fill<'static>,
  stroke: Option<common::Stroke<'static>>,
) -> common::PathItem<'static> {
  let mut path = diagram_fallback_rectangle_path(bounds, fill, stroke);
  let rotation = f64::from(rotation) / 60_000.0;
  if rotation.abs() <= f64::EPSILON {
    return path;
  }
  let transform = Affine::rotate_about(
    rotation.to_radians(),
    (
      f64::from(bounds.x + bounds.width / 2.0),
      f64::from(bounds.y + bounds.height / 2.0),
    ),
  );
  path.commands = transform_commands(path.commands, transform);
  let visible_bounds = transform_rect_bounds(
    KurboRect::new(
      f64::from(bounds.x),
      f64::from(bounds.y),
      f64::from(bounds.x + bounds.width),
      f64::from(bounds.y + bounds.height),
    ),
    transform,
  );
  path.bounds = common_rect(
    visible_bounds.x0 as f32,
    visible_bounds.y0 as f32,
    visible_bounds.width() as f32,
    visible_bounds.height() as f32,
  );
  path
}

fn diagram_shape_stroke(
  context: PptxLoweringContext<'_>,
  shape: &shared_diagram::DiagramShape,
  bounds: shared_diagram::DiagramBounds,
) -> Option<common::Stroke<'static>> {
  let reference = shape.style.as_deref().map(|style| &style.line_reference);
  let theme = reference.and_then(|reference| {
    context
      .import
      .get_current_theme_ptr()?
      .format_scheme
      .get_line_style(reference.index)
  });
  let direct = shape
    .shape_properties
    .as_deref()
    .and_then(|p| p.outline.as_deref());
  let merged = common::drawingml_stroke::merge_outlines(
    theme.and_then(|line| line.source_outline.as_deref()),
    direct,
  )?;
  // On an unmodified node, linClrLst replaces the theme's visible line paint.
  // A node outline instead inherits unassigned properties from the quick style.
  let placeholder = if direct.is_some_and(|line| line.outline_choice1.is_some()) {
    Some(diagram_rgb_color(RgbColor::default(), 1.0))
  } else {
    reference
      .and_then(|r| r.line_reference_choice.as_ref())
      .and_then(Color::from_line_reference_choice)
  };
  let paint = match (direct, shape.line_fill) {
    (None, Some(color)) => {
      DiagramLinePaint::Palette(common_rgb(pdf_rgb_color(color), shape.line_opacity))
    }
    _ => DiagramLinePaint::Outline(placeholder.as_ref()),
  };
  diagram_outline_stroke(context.import, context.slide, &merged, bounds, paint)
}

fn diagram_data_blip_items(
  context: PptxLoweringContext<'_>,
  data_resource: &super::slide::DiagramDataResource,
  blip_fill: &a::BlipFill,
  transform: Option<&a::Transform2D>,
  bounds: shared_diagram::DiagramBounds,
) -> Vec<ImageItem> {
  let Some(blip) = blip_fill.blip.as_ref() else {
    return Vec::new();
  };
  let Some(relationship_id) = blip.embed.as_deref() else {
    return Vec::new();
  };
  let Some(resource) = data_resource.image_resources.get(relationship_id) else {
    return Vec::new();
  };
  let rotation_deg = transform
    .and_then(|transform| transform.rotation)
    .map(|rotation| rotation as f32 / 60000.0)
    .unwrap_or_default();
  let flip_horizontal = transform
    .and_then(|transform| transform.horizontal_flip)
    .map(bool::from)
    .unwrap_or(false);
  let flip_vertical = transform
    .and_then(|transform| transform.vertical_flip)
    .map(bool::from)
    .unwrap_or(false);
  blip_fill_image_items_from_resource(
    context.import,
    context.slide,
    blip_fill,
    blip,
    resource,
    None,
    ImageFillPlacement {
      frame: TextFrame {
        x_pt: bounds.x,
        y_pt: bounds.y,
        width_pt: bounds.width,
        height_pt: bounds.height,
      },
      rotation_deg,
      flip_horizontal,
      flip_vertical,
      crop_bitmap: false,
      clip_path: Vec::new(),
      alt_text: None,
      hyperlink_url: None,
    },
  )
}

#[derive(Clone, Copy, Debug)]
struct DiagramDrawingTransform(Affine);

impl DiagramDrawingTransform {
  fn root(
    x_pt: f32,
    y_pt: f32,
    width_pt: f32,
    height_pt: f32,
    transform: Option<&a::TransformGroup>,
  ) -> Self {
    let mut root = Self(Affine::translate((f64::from(x_pt), f64::from(y_pt))));
    root = root.for_group_transform(transform, width_pt, height_pt);
    root
  }

  fn for_group(self, transform: Option<&a::TransformGroup>) -> Self {
    self.for_group_transform(transform, None, None)
  }

  fn for_group_transform(
    self,
    transform: Option<&a::TransformGroup>,
    width_pt: impl Into<Option<f32>>,
    height_pt: impl Into<Option<f32>>,
  ) -> Self {
    let Some(transform) = transform else {
      return self;
    };
    let off_x = transform
      .offset
      .as_ref()
      .map(|offset| units::emu_to_points(offset.x.to_emu()))
      .unwrap_or_default();
    let off_y = transform
      .offset
      .as_ref()
      .map(|offset| units::emu_to_points(offset.y.to_emu()))
      .unwrap_or_default();
    let ext_width = transform
      .extents
      .as_ref()
      .map(|extents| units::emu_to_points(extents.cx.to_emu()))
      .or_else(|| width_pt.into())
      .unwrap_or_default();
    let ext_height = transform
      .extents
      .as_ref()
      .map(|extents| units::emu_to_points(extents.cy.to_emu()))
      .or_else(|| height_pt.into())
      .unwrap_or_default();
    let child_x = transform
      .child_offset
      .as_ref()
      .map(|offset| units::emu_to_points(offset.x.to_emu()))
      .unwrap_or_default();
    let child_y = transform
      .child_offset
      .as_ref()
      .map(|offset| units::emu_to_points(offset.y.to_emu()))
      .unwrap_or_default();
    let child_width = transform
      .child_extents
      .as_ref()
      .map(|extents| units::emu_to_points(extents.cx.to_emu()))
      .unwrap_or(ext_width);
    let child_height = transform
      .child_extents
      .as_ref()
      .map(|extents| units::emu_to_points(extents.cy.to_emu()))
      .unwrap_or(ext_height);
    let group = Self(group_child_affine(
      kurbo::Point::new(f64::from(off_x), f64::from(off_y)),
      kurbo::Vec2::new(f64::from(ext_width), f64::from(ext_height)),
      kurbo::Point::new(f64::from(child_x), f64::from(child_y)),
      kurbo::Vec2::new(f64::from(child_width), f64::from(child_height)),
    ));
    self.concat(group)
  }

  fn concat(self, child: Self) -> Self {
    Self(self.0 * child.0)
  }

  fn apply_bounds(self, x: f32, y: f32, width: f32, height: f32) -> shared_diagram::DiagramBounds {
    let bounds = transform_rect_bounds(
      KurboRect::new(
        f64::from(x),
        f64::from(y),
        f64::from(x + width),
        f64::from(y + height),
      ),
      self.0,
    );
    shared_diagram::DiagramBounds {
      x: bounds.x0 as f32,
      y: bounds.y0 as f32,
      width: bounds.width() as f32,
      height: bounds.height() as f32,
    }
  }
}

fn diagram_group_bounds(
  properties: &dsp::GroupShapeProperties,
  parent_transform: DiagramDrawingTransform,
) -> Option<shared_diagram::DiagramBounds> {
  let transform = properties.transform_group.as_deref()?;
  let offset = transform.offset.as_ref()?;
  let extents = transform.extents.as_ref()?;
  Some(parent_transform.apply_bounds(
    units::emu_to_points(offset.x.to_emu()),
    units::emu_to_points(offset.y.to_emu()),
    units::emu_to_points(extents.cx.to_emu()),
    units::emu_to_points(extents.cy.to_emu()),
  ))
}

fn diagram_group_common_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  properties: &dsp::GroupShapeProperties,
  bounds: shared_diagram::DiagramBounds,
  inherited: Option<&common::Fill<'static>>,
) -> Option<common::Fill<'static>> {
  match properties.group_shape_properties_choice1.as_ref()? {
    dsp::GroupShapePropertiesChoice::SolidFill(fill) => {
      diagram_solid_fill(import, slide, fill.as_ref())
    }
    dsp::GroupShapePropertiesChoice::GradientFill(fill) => {
      diagram_gradient_fill(import, slide, fill.as_ref(), bounds)
    }
    dsp::GroupShapePropertiesChoice::PatternFill(fill) => Some(common::Fill::Pattern(
      pattern_fill_for_optional_slide(import, Some(slide), fill.as_ref(), None),
    )),
    dsp::GroupShapePropertiesChoice::GroupFill => inherited.cloned(),
    dsp::GroupShapePropertiesChoice::NoFill(_) | dsp::GroupShapePropertiesChoice::BlipFill(_) => {
      None
    }
  }
}

fn diagram_shape_bounds(
  properties: &dsp::ShapeProperties,
  parent_transform: DiagramDrawingTransform,
) -> Option<shared_diagram::DiagramBounds> {
  let shape_transform = properties.transform2_d.as_deref()?;
  let offset = shape_transform.offset.as_ref()?;
  let extents = shape_transform.extents.as_ref()?;
  Some(parent_transform.apply_bounds(
    units::emu_to_points(offset.x.to_emu()),
    units::emu_to_points(offset.y.to_emu()),
    units::emu_to_points(extents.cx.to_emu()),
    units::emu_to_points(extents.cy.to_emu()),
  ))
}

fn diagram_text_transform_bounds(
  transform: &dsp::Transform2D,
  parent_transform: DiagramDrawingTransform,
) -> Option<shared_diagram::DiagramBounds> {
  let offset = transform.offset.as_ref()?;
  let extents = transform.extents.as_ref()?;
  // dsp:txXfrm supplies the text rectangle in the diagram's coordinates.
  // Its rotation is composed around that rectangle's center later. Moving
  // its top-left around the owning shape center applies rotation twice.
  Some(parent_transform.apply_bounds(
    units::emu_to_points(offset.x.to_emu()),
    units::emu_to_points(offset.y.to_emu()),
    units::emu_to_points(extents.cx.to_emu()),
    units::emu_to_points(extents.cy.to_emu()),
  ))
}

fn diagram_unrotated_text_transform_bounds(
  shape: &dsp::Shape,
  transform: &dsp::Transform2D,
) -> Option<(
  shared_diagram::DiagramBounds,
  shared_diagram::DiagramBounds,
  shared_diagram::DiagramBounds,
)> {
  let offset = transform.offset.as_ref()?;
  let extents = transform.extents.as_ref()?;
  let shape_transform = shape.shape_properties.transform2_d.as_deref()?;
  let shape_offset = shape_transform.offset.as_ref()?;
  let shape_extents = shape_transform.extents.as_ref()?;
  let shape_bounds = shared_diagram::DiagramBounds {
    x: units::emu_to_points(shape_offset.x.to_emu()),
    y: units::emu_to_points(shape_offset.y.to_emu()),
    width: units::emu_to_points(shape_extents.cx.to_emu()),
    height: units::emu_to_points(shape_extents.cy.to_emu()),
  };
  let preset_bounds = diagram_preset_text_rectangle(shape, shape_bounds)?;
  let mut text_bounds = shared_diagram::DiagramBounds {
    x: units::emu_to_points(offset.x.to_emu()),
    y: units::emu_to_points(offset.y.to_emu()),
    width: units::emu_to_points(extents.cx.to_emu()),
    height: units::emu_to_points(extents.cy.to_emu()),
  };

  // LibreOffice Transform2DContext::onCreateContext() first compensates a
  // txXfrm rotation that is not cancelled by the owning shape rotation. The
  // resulting text rectangle is then positioned in the rotated shape's
  // coordinate system. Keep its width/height unrotated: those are the text
  // frame dimensions, not the axis-aligned bounds of a rotated rectangle.
  let shape_rotation = shape_transform.rotation.unwrap_or_default() as f32 / 60_000.0;
  let text_rotation = transform.rotation.unwrap_or_default() as f32 / 60_000.0;
  let angle_difference = (shape_rotation + text_rotation).rem_euclid(360.0);
  if angle_difference.abs() > f32::EPSILON {
    let preset_center = (
      preset_bounds.x + preset_bounds.width / 2.0,
      preset_bounds.y + preset_bounds.height / 2.0,
    );
    let text_center = (
      text_bounds.x + text_bounds.width / 2.0,
      text_bounds.y + text_bounds.height / 2.0,
    );
    let rotated = rotate_diagram_point(text_center, preset_center, -angle_difference);
    text_bounds.x += rotated.0 - text_center.0;
    text_bounds.y += rotated.1 - text_center.1;
  }
  Some((shape_bounds, preset_bounds, text_bounds))
}

fn rotate_diagram_point(point: (f32, f32), center: (f32, f32), angle_degrees: f32) -> (f32, f32) {
  let angle = angle_degrees.to_radians();
  let (sin, cos) = angle.sin_cos();
  let x = point.0 - center.0;
  let y = point.1 - center.1;
  (center.0 + x * cos - y * sin, center.1 + x * sin + y * cos)
}

fn diagram_drawing_text_frame(
  shape: &dsp::Shape,
  shape_bounds: shared_diagram::DiagramBounds,
  parent_transform: DiagramDrawingTransform,
  text_body: &TextBody,
) -> DiagramDrawingTextFrame {
  let apply_insets = |bounds: shared_diagram::DiagramBounds| {
    DiagramDrawingTextFrame::new(
      text_body_frame(bounds.x, bounds.y, bounds.width, bounds.height, text_body),
      bounds.x,
      bounds.y,
    )
  };
  let Some(text_transform) = shape.transform2_d.as_deref() else {
    return apply_insets(shape_bounds);
  };
  let Some(text_bounds) = diagram_text_transform_bounds(text_transform, parent_transform) else {
    return apply_insets(shape_bounds);
  };
  if let Some(bounds) =
    diagram_counter_rotated_home_plate_bounds(shape, text_transform, parent_transform)
  {
    return apply_insets(bounds);
  }
  let Some(preset_bounds) = diagram_preset_text_rectangle(shape, shape_bounds) else {
    return apply_insets(shape_bounds);
  };

  let offsets = TextDistances {
    left: text_bounds.x - preset_bounds.x,
    top: text_bounds.y - preset_bounds.y,
    right: preset_bounds.width - text_bounds.width - (text_bounds.x - preset_bounds.x),
    bottom: preset_bounds.height - text_bounds.height - (text_bounds.y - preset_bounds.y),
  };
  let frame = text_body_frame_with_distances(
    preset_bounds.x,
    preset_bounds.y,
    preset_bounds.width,
    preset_bounds.height,
    text_body,
    offsets,
  );
  let text_distances_100mm = diagram_unrotated_text_transform_bounds(shape, text_transform).map(
    |(_shape_bounds, unrotated_preset_bounds, unrotated_text_bounds)| {
      let unrotated_offsets = TextDistances {
        left: unrotated_text_bounds.x - unrotated_preset_bounds.x,
        top: unrotated_text_bounds.y - unrotated_preset_bounds.y,
        right: unrotated_preset_bounds.width
          - unrotated_text_bounds.width
          - (unrotated_text_bounds.x - unrotated_preset_bounds.x),
        bottom: unrotated_preset_bounds.height
          - unrotated_text_bounds.height
          - (unrotated_text_bounds.y - unrotated_preset_bounds.y),
      };
      let unrotated_frame = text_body_frame_with_distances(
        unrotated_preset_bounds.x,
        unrotated_preset_bounds.y,
        unrotated_preset_bounds.width,
        unrotated_preset_bounds.height,
        text_body,
        unrotated_offsets,
      );
      text_distances_from_frame(
        unrotated_preset_bounds.x,
        unrotated_preset_bounds.y,
        unrotated_preset_bounds.width,
        unrotated_preset_bounds.height,
        unrotated_frame,
      )
    },
  );
  let shape_rotation = shape
    .shape_properties
    .transform2_d
    .as_deref()
    .and_then(|transform| transform.rotation)
    .unwrap_or_default() as f32
    / 60_000.0;
  let rotation_deg = shape_rotation + text_transform.rotation.unwrap_or_default() as f32 / 60_000.0;
  DiagramDrawingTextFrame {
    frame,
    text_area_x_pt: preset_bounds.x,
    text_area_y_pt: preset_bounds.y,
    rotation_center_pt: (rotation_deg.abs() > f32::EPSILON).then(|| {
      (
        text_bounds.x + text_bounds.width / 2.0,
        text_bounds.y + text_bounds.height / 2.0,
      )
    }),
    rotation_deg,
    text_distances_100mm,
  }
}

fn diagram_counter_rotated_home_plate_bounds(
  shape: &dsp::Shape,
  text_transform: &dsp::Transform2D,
  parent_transform: DiagramDrawingTransform,
) -> Option<shared_diagram::DiagramBounds> {
  let shape_transform = shape.shape_properties.transform2_d.as_deref()?;
  let is_half_turn = |rotation: i32| rotation.rem_euclid(360 * 60_000) == 180 * 60_000;
  if !is_half_turn(shape_transform.rotation?)
    || !is_half_turn(text_transform.rotation?)
    || shape_transform.offset != text_transform.offset
    || shape_transform.extents != text_transform.extents
    || shape_transform.horizontal_flip != text_transform.horizontal_flip
    || shape_transform.vertical_flip != text_transform.vertical_flip
    || !matches!(
      shape.shape_properties.shape_properties_choice1.as_ref(),
      Some(dsp::ShapePropertiesChoice::PresetGeometry(preset))
        if preset.preset == a::ShapeTypeValues::HomePlate
    )
  {
    return None;
  }
  // A coincident half-turn txXfrm keeps the label upright, inside the
  // rotated preset's text rectangle. An independent txXfrm owns its edges.
  let outer =
    diagram_text_transform_bounds(text_transform, DiagramDrawingTransform(Affine::IDENTITY))?;
  let inner = diagram_preset_text_rectangle(shape, outer)?;
  let x = if shape_transform.horizontal_flip.is_some_and(bool::from) {
    inner.x
  } else {
    outer.x + outer.width - (inner.x - outer.x) - inner.width
  };
  Some(parent_transform.apply_bounds(x, inner.y, inner.width, inner.height))
}

#[derive(Clone, Copy, Debug)]
struct DiagramDrawingTextFrame {
  frame: TextFrame,
  text_area_x_pt: f32,
  text_area_y_pt: f32,
  rotation_center_pt: Option<(f32, f32)>,
  rotation_deg: f32,
  text_distances_100mm: Option<ShapeTextDistances100mm>,
}

impl DiagramDrawingTextFrame {
  fn new(frame: TextFrame, text_area_x_pt: f32, text_area_y_pt: f32) -> Self {
    Self {
      frame,
      text_area_x_pt,
      text_area_y_pt,
      rotation_center_pt: None,
      rotation_deg: 0.0,
      text_distances_100mm: Some(text_distances_from_frame(
        text_area_x_pt,
        text_area_y_pt,
        frame.width_pt,
        frame.height_pt,
        frame,
      )),
    }
  }
}

fn diagram_preset_text_rectangle(
  shape: &dsp::Shape,
  bounds: shared_diagram::DiagramBounds,
) -> Option<shared_diagram::DiagramBounds> {
  let preset = match shape.shape_properties.shape_properties_choice1.as_ref()? {
    dsp::ShapePropertiesChoice::PresetGeometry(preset) => preset.as_ref(),
    dsp::ShapePropertiesChoice::CustomGeometry(_) => return None,
  };
  preset_text_rectangle(preset, bounds)
}

fn preset_text_rectangle(
  preset: &a::PresetGeometry,
  bounds: shared_diagram::DiagramBounds,
) -> Option<shared_diagram::DiagramBounds> {
  let guide = |index: usize, default: f32| {
    preset
      .adjust_value_list
      .as_ref()
      .and_then(|list| list.shape_guide.get(index))
      .and_then(|guide| guide_value(guide.formula.as_str()))
      .unwrap_or(default)
  };
  match preset.preset {
    a::ShapeTypeValues::Ellipse => {
      let factor = (1.0 - std::f32::consts::FRAC_1_SQRT_2) / 2.0;
      Some(shared_diagram::DiagramBounds {
        x: bounds.x + bounds.width * factor,
        y: bounds.y + bounds.height * factor,
        width: bounds.width * std::f32::consts::FRAC_1_SQRT_2,
        height: bounds.height * std::f32::consts::FRAC_1_SQRT_2,
      })
    }
    a::ShapeTypeValues::RoundRectangle | a::ShapeTypeValues::Round2SameRectangle => {
      let min_size = bounds.width.min(bounds.height);
      if min_size <= 0.0 {
        return None;
      }
      let max_adj = 50_000.0 * bounds.width / min_size;
      let adj = guide(0, 16_667.0).clamp(0.0, max_adj);
      let text_left = min_size * adj / 100_000.0 * 0.29289;
      let height_factor = if preset.preset == a::ShapeTypeValues::RoundRectangle {
        2.0
      } else {
        1.0
      };
      Some(shared_diagram::DiagramBounds {
        x: bounds.x + text_left,
        y: bounds.y + text_left,
        width: bounds.width - 2.0 * text_left,
        height: bounds.height - height_factor * text_left,
      })
    }
    a::ShapeTypeValues::Trapezoid => {
      let min_size = bounds.width.min(bounds.height);
      if min_size <= 0.0 {
        return None;
      }
      let max_adj = 50_000.0 * bounds.width / min_size;
      let adj = guide(0, 25_000.0).clamp(0.0, max_adj);
      let text_left = bounds.width / 3.0 * adj / max_adj;
      let text_top = bounds.height / 3.0 * adj / max_adj;
      Some(shared_diagram::DiagramBounds {
        x: bounds.x + text_left,
        y: bounds.y + text_top,
        width: bounds.width - 2.0 * text_left,
        height: bounds.height - 2.0 * text_top,
      })
    }
    a::ShapeTypeValues::FlowChartManualOperation => {
      let text_left = bounds.width / 5.0;
      Some(shared_diagram::DiagramBounds {
        x: bounds.x + text_left,
        y: bounds.y,
        width: bounds.width - 2.0 * text_left,
        height: bounds.height,
      })
    }
    a::ShapeTypeValues::Chevron
    | a::ShapeTypeValues::HomePlate
    | a::ShapeTypeValues::PieWedge
    | a::ShapeTypeValues::UpArrow
    | a::ShapeTypeValues::DownArrow
    | a::ShapeTypeValues::UpArrowCallout
    | a::ShapeTypeValues::DownArrowCallout
    | a::ShapeTypeValues::LeftArrow
    | a::ShapeTypeValues::LeftRightArrow => {
      let emus_per_point = sdk_units::EMUS_PER_POINT as f64;
      let rect = common::drawingml_preset_geometry::text_rectangle(
        preset,
        f64::from(bounds.width) * emus_per_point,
        f64::from(bounds.height) * emus_per_point,
      )?;
      Some(shared_diagram::DiagramBounds {
        x: bounds.x + (rect.x0 / emus_per_point) as f32,
        y: bounds.y + (rect.y0 / emus_per_point) as f32,
        width: (rect.width() / emus_per_point) as f32,
        height: (rect.height() / emus_per_point) as f32,
      })
    }
    a::ShapeTypeValues::Pie
    | a::ShapeTypeValues::Rectangle
    | a::ShapeTypeValues::WedgeRectangleCallout => Some(bounds),
    a::ShapeTypeValues::Hexagon => {
      let min_size = bounds.width.min(bounds.height);
      if min_size <= 0.0 {
        return None;
      }
      let max_adj = 50_000.0 * bounds.width / min_size;
      let adj = guide(0, 25_000.0).clamp(0.0, max_adj);
      let factor = adj / max_adj / 6.0 + 1.0 / 12.0;
      let text_left = bounds.width * factor;
      let text_top = bounds.height * factor;
      Some(shared_diagram::DiagramBounds {
        x: bounds.x + text_left,
        y: bounds.y + text_top,
        width: bounds.width - 2.0 * text_left,
        height: bounds.height - 2.0 * text_top,
      })
    }
    a::ShapeTypeValues::Gear6 => {
      if bounds.width <= 0.0 || bounds.height <= 0.0 {
        return None;
      }
      let mut a1 = guide(0, 15_000.0);
      let mut a2 = guide(1, 3_526.0);
      if preset
        .adjust_value_list
        .as_ref()
        .is_some_and(|list| list.shape_guide.len() == 2)
      {
        a1 = a1.clamp(0.0, 20_000.0);
        a2 = a2.clamp(0.0, 5_358.0);
      }
      let min_size = bounds.width.min(bounds.height);
      let tooth_height = min_size * a1 / 100_000.0;
      let half_land = min_size * a2 / 100_000.0 / 2.0;
      let diagonal = tooth_height / 2.0 + half_land;
      let radius_height = bounds.height / 2.0 - tooth_height;
      let radius_width = bounds.width / 2.0 - tooth_height;
      let max_radius = radius_width.min(radius_height);
      let ha = diagonal.atan2(max_radius);
      let angle = 330.0_f32.to_radians() - ha;
      let ta11 = radius_width * angle.cos();
      let ta12 = radius_height * angle.sin();
      let b_angle = ta12.atan2(ta11);
      let cta1 = radius_height * b_angle.cos();
      let sta1 = radius_width * b_angle.sin();
      let ma1 = cta1.hypot(sta1);
      if ma1 == 0.0 {
        return None;
      }
      let na1 = radius_width * radius_height / ma1;
      let dxa1 = na1 * b_angle.cos();
      let dya1 = na1 * b_angle.sin();
      let right = bounds.width / 2.0 + dxa1;
      let top = bounds.height / 2.0 + dya1;
      let bottom = bounds.height - top;
      let left = bounds.width - right;
      Some(shared_diagram::DiagramBounds {
        x: bounds.x + left,
        y: bounds.y + top,
        width: right - left,
        height: bottom - top,
      })
    }
    a::ShapeTypeValues::Round1Rectangle => {
      let min_size = bounds.width.min(bounds.height);
      if min_size <= 0.0 {
        return None;
      }
      let adj = guide(0, 16_667.0).clamp(0.0, 50_000.0);
      let dx = min_size * adj / 100_000.0 * 0.29289;
      Some(shared_diagram::DiagramBounds {
        x: bounds.x,
        y: bounds.y,
        width: bounds.width - dx,
        height: bounds.height,
      })
    }
    a::ShapeTypeValues::RightArrow => {
      let min_size = bounds.width.min(bounds.height);
      if min_size <= 0.0 || bounds.height <= 0.0 {
        return None;
      }
      let a1 = guide(0, 50_000.0).clamp(0.0, 100_000.0);
      let a2 = guide(1, 50_000.0).clamp(0.0, 100_000.0 * bounds.width / min_size);
      let dx1 = min_size * a2 / 100_000.0;
      let x1 = bounds.width - dx1;
      let dy1 = bounds.height * a1 / 200_000.0;
      let y1 = bounds.height / 2.0 - dy1;
      let y2 = bounds.height / 2.0 + dy1;
      let dx2 = y1 * dx1 / (bounds.height / 2.0);
      Some(shared_diagram::DiagramBounds {
        x: bounds.x,
        y: bounds.y + y1,
        width: x1 + dx2,
        height: y2 - y1,
      })
    }
    _ => None,
  }
}

fn guide_value(formula: &str) -> Option<f32> {
  formula
    .strip_prefix("val ")
    .unwrap_or(formula)
    .parse::<f32>()
    .ok()
}

fn diagram_shape_common_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  properties: &dsp::ShapeProperties,
  bounds: shared_diagram::DiagramBounds,
  _group_fill: Option<&common::Fill<'static>>,
) -> Option<common::Fill<'static>> {
  match properties.shape_properties_choice2.as_ref()? {
    dsp::ShapePropertiesChoice2::SolidFill(fill) => {
      diagram_solid_fill(import, slide, fill.as_ref())
    }
    dsp::ShapePropertiesChoice2::GradientFill(fill) => {
      diagram_gradient_fill(import, slide, fill.as_ref(), bounds)
    }
    dsp::ShapePropertiesChoice2::PatternFill(fill) => Some(common::Fill::Pattern(
      pattern_fill_for_optional_slide(import, Some(slide), fill.as_ref(), None),
    )),
    dsp::ShapePropertiesChoice2::NoFill(_)
    | dsp::ShapePropertiesChoice2::BlipFill(_)
    | dsp::ShapePropertiesChoice2::GroupFill => None,
  }
}

fn diagram_shape_has_blip_fill(properties: &dsp::ShapeProperties) -> bool {
  matches!(
    properties.shape_properties_choice2.as_ref(),
    Some(dsp::ShapePropertiesChoice2::BlipFill(_))
  )
}

fn diagram_drawing_effect_source(
  properties: &dsp::ShapeProperties,
) -> Option<ShapeEffectSource<'_>> {
  match properties.shape_properties_choice3.as_ref() {
    Some(dsp::ShapePropertiesChoice3::EffectList(list))
      if list.as_ref() != &a::EffectList::default() =>
    {
      Some(ShapeEffectSource::List(list.as_ref()))
    }
    Some(dsp::ShapePropertiesChoice3::EffectDag(dag)) => Some(ShapeEffectSource::Dag(dag.as_ref())),
    _ => None,
  }
}

fn diagram_shape_blip_fill_image_items(
  import: &PowerPointImport,
  slide: &SlidePersist,
  drawing_resource: &super::slide::DiagramDrawingResource,
  properties: &dsp::ShapeProperties,
  bounds: shared_diagram::DiagramBounds,
  geometry: Option<&[common::DrawingPath]>,
) -> Vec<ImageItem> {
  let Some(dsp::ShapePropertiesChoice2::BlipFill(blip_fill)) =
    properties.shape_properties_choice2.as_ref()
  else {
    return Vec::new();
  };
  let Some(blip) = blip_fill.blip.as_ref() else {
    return Vec::new();
  };
  let Some(relationship_id) = blip.embed.as_deref() else {
    return Vec::new();
  };
  let Some(resource) = drawing_resource
    .image_resources
    .get(relationship_id)
    .or_else(|| slide.image_resources.get(relationship_id))
  else {
    return Vec::new();
  };
  // The clip is already in slide coordinates. rotWithShape only controls
  // the bitmap transform, so a page-aligned picture still has the shape's
  // rotated outline.
  let clip_path = if let Some(geometry) = geometry {
    geometry
      .iter()
      .filter(|path| path.fill_mode != common::DrawingPathFillMode::None)
      .flat_map(|path| path.commands.iter().copied())
      .collect()
  } else {
    diagram_drawing_fallback_rectangle_path(
      diagram_drawing_shape_rotation(properties),
      bounds,
      common::Fill::None,
      None,
    )
    .commands
  };
  if clip_path.is_empty() {
    return Vec::new();
  }
  let rotation_deg = properties
    .transform2_d
    .as_deref()
    .and_then(|transform| transform.rotation)
    .map(|rotation| rotation as f32 / 60000.0)
    .unwrap_or_default();
  let flip_horizontal = properties
    .transform2_d
    .as_deref()
    .and_then(|transform| transform.horizontal_flip)
    .map(bool::from)
    .unwrap_or(false);
  let flip_vertical = properties
    .transform2_d
    .as_deref()
    .and_then(|transform| transform.vertical_flip)
    .map(bool::from)
    .unwrap_or(false);
  blip_fill_image_items_from_resource(
    import,
    slide,
    blip_fill,
    blip,
    resource,
    None,
    ImageFillPlacement {
      frame: TextFrame {
        x_pt: bounds.x,
        y_pt: bounds.y,
        width_pt: bounds.width,
        height_pt: bounds.height,
      },
      rotation_deg,
      flip_horizontal,
      flip_vertical,
      crop_bitmap: false,
      clip_path,
      alt_text: None,
      hyperlink_url: None,
    },
  )
}

fn lower_diagram_background(
  context: PptxLoweringContext<'_>,
  data: &super::slide::DiagramDataResource,
  bounds: shared_diagram::DiagramBounds,
  items: &mut Vec<PageItem>,
) {
  let Some(background) = data.model.background.as_deref() else {
    return;
  };
  let start = items.len();
  let fill = match background.background_choice1.as_ref() {
    Some(dgm::BackgroundChoice::SolidFill(fill)) => {
      diagram_solid_fill(context.import, context.slide, fill)
    }
    Some(dgm::BackgroundChoice::GradientFill(fill)) => {
      diagram_gradient_fill(context.import, context.slide, fill, bounds)
    }
    Some(dgm::BackgroundChoice::PatternFill(fill)) => Some(common::Fill::Pattern(
      pattern_fill_for_optional_slide(context.import, Some(context.slide), fill, None),
    )),
    Some(dgm::BackgroundChoice::BlipFill(fill)) => {
      items.extend(
        diagram_data_blip_items(context, data, fill, None, bounds)
          .into_iter()
          .map(PageItem::Image),
      );
      None
    }
    _ => return,
  };
  if let Some(fill) = fill {
    items.push(PageItem::Path(diagram_fallback_rectangle_path(
      bounds, fill, None,
    )));
  }
  if start == items.len() {
    return;
  }
  let source = match background.background_choice2.as_ref() {
    Some(dgm::BackgroundChoice2::EffectList(list)) => ShapeEffectSource::List(list),
    Some(dgm::BackgroundChoice2::EffectDag(dag)) => ShapeEffectSource::Dag(dag),
    None => return,
  };
  // The background is a separate compositing surface beneath the diagram's
  // scene. Its shadow uses the alpha of its own fill.
  finish_shape_effect_raster(
    items,
    start,
    ShapeEffectRasterContext {
      resources: ShapeEffectResources::Slide {
        import: context.import,
        slide: context.slide,
      },
      fixed_output: context.fixed_output,
      source: Some(source),
      scene3d: None,
      shape3d: None,
      bounds: common_rect(bounds.x, bounds.y, bounds.width, bounds.height),
      rotation_degrees: 0.0,
      camera_shape_rotation_degrees: 0.0,
      placeholder: None,
      outlined_opaque_fill: None,
      flat_shadow_clip: None,
      children_source: false,
      picture_path: None,
    },
  );
}

fn diagram_style_colors(
  import: &PowerPointImport,
  slide: &SlidePersist,
  record: &GraphicDataRecord,
) -> Option<shared_diagram::DiagramColorPalette> {
  let color_resource = record.diagram_color_resource.as_ref()?;
  Some(shared_diagram::DiagramColorPalette::from_definition(
    &color_resource.colors,
    |color| {
      let resolved = import.resolve_color_for_slide(slide, &color, None)?;
      Some((
        LayoutRgbColor {
          r: resolved.r,
          g: resolved.g,
          b: resolved.b,
        },
        color_opacity(resolved.alpha),
      ))
    },
  ))
}

fn diagram_font_style_reference(
  reference: &a::FontReference,
  text_fill: Option<Color>,
) -> FontStyleReference {
  FontStyleReference {
    index: reference.index,
    placeholder_color: text_fill.or_else(|| {
      reference
        .font_reference_choice
        .as_ref()
        .and_then(Color::from_font_reference_choice)
    }),
  }
}

fn diagram_drawing_font(
  context: DiagramDrawingLoweringContext<'_>,
  shape: &dsp::Shape,
  node: Option<&shared_diagram::CachedTextNode<'_>>,
) -> Option<FontStyleReference> {
  let cached = shape
    .shape_style
    .as_deref()
    .map(|style| &style.font_reference);
  let quick_style = node.and_then(|node| {
    let geometry = node.separate_geometry?;
    let styles = context.styles?;
    node
      .label
      .and_then(|label| styles.lookup(label).0)
      .or_else(|| {
        styles
          .lookup(geometry.presentation_style_label.as_deref()?)
          .0
      })
  });
  // A dedicated text node supplies its palette and quick style. A missing
  // text quick style falls back to the geometry's quick style. A quick
  // font with an omitted color gives the text engine's default black.
  let quick = quick_style.map(|style| &style.font_reference);
  let fill = node
    .zip(context.colors)
    .and_then(|(node, palette)| node.palette_fill(palette))
    .map(|(color, opacity)| diagram_rgb_color(color, opacity))
    .or_else(|| {
      let font = quick?;
      Some(
        font
          .font_reference_choice
          .as_ref()
          .and_then(Color::from_font_reference_choice)
          .unwrap_or_else(|| diagram_rgb_color(pdf_rgb_color(TextStyle::default().color), 1.0)),
      )
    });
  match (cached.or(quick), fill) {
    (Some(reference), fill) => Some(diagram_font_style_reference(reference, fill)),
    (None, Some(fill)) => Some(FontStyleReference {
      index: a::FontCollectionIndexValues::None,
      placeholder_color: Some(fill),
    }),
    (None, None) => None,
  }
}

fn layout_rgb_color(color: RgbColor) -> LayoutRgbColor {
  LayoutRgbColor {
    r: color.r,
    g: color.g,
    b: color.b,
  }
}

fn diagram_rgb_color(color: RgbColor, opacity: f32) -> Color {
  Color::RgbHex(super::drawingml::color::RgbHexColor {
    value: format!("{:02X}{:02X}{:02X}", color.r, color.g, color.b),
    transformations: (opacity < 1.0)
      .then_some(ColorTransformation {
        kind: ColorTransformationKind::Alpha,
        value: Some((opacity.clamp(0.0, 1.0) * 100_000.0).round() as i32),
      })
      .into_iter()
      .collect(),
  })
}

fn pdf_rgb_color(color: LayoutRgbColor) -> RgbColor {
  RgbColor {
    r: color.r,
    g: color.g,
    b: color.b,
  }
}

fn diagram_accent_fill(import: &PowerPointImport, slide: &SlidePersist) -> RgbColor {
  slide_theme(import, slide)
    .and_then(|theme| {
      theme
        .color_scheme
        .get_color(a::ColorSchemeIndexValues::Accent1)
    })
    .and_then(|color| import.resolve_color_for_slide(slide, color, None))
    .map(|color| RgbColor {
      r: color.r,
      g: color.g,
      b: color.b,
    })
    .unwrap_or(RgbColor {
      r: 0x4f,
      g: 0x81,
      b: 0xbd,
    })
}

fn lower_legacy_vml_fill_image(shape: &Shape, offset: DisplayOffset, items: &mut Vec<PageItem>) {
  let Some(fill) = shape.legacy_vml_fill_image.as_ref() else {
    return;
  };
  if shape.size.cx <= 0 || shape.size.cy <= 0 {
    return;
  }
  let frame = TextFrame {
    x_pt: offset.x_pt(shape.position.x),
    y_pt: offset.y_pt(shape.position.y),
    width_pt: offset.width_pt(shape.size.cx),
    height_pt: offset.height_pt(shape.size.cy),
  };
  let clip_path = shape_path_commands(shape, frame);
  let image_dimensions = image::load_from_memory(&fill.resource.data)
    .ok()
    .map(|image| image.dimensions());
  let make_item = |frame: TextFrame, crop: ImageCrop| {
    PageItem::Image(ImageItem {
      x_pt: frame.x_pt,
      y_pt: frame.y_pt,
      width_pt: frame.width_pt,
      height_pt: frame.height_pt,
      crop,
      clip_path: clip_path.clone(),
      rotation_deg: if fill.rotate_with_shape {
        shape_visual_rotation_degrees(shape)
      } else {
        0.0
      },
      flip_horizontal: fill.rotate_with_shape && shape.flip_h,
      flip_vertical: fill.rotate_with_shape && shape.flip_v,
      data: fill.resource.data.clone(),
      content_type: fill.resource.content_type.clone(),
      blip_compression_state: common::BlipCompressionState::NotApplicable,
      metafile_monochrome_dib_palette_override: fill.resource.monochrome_dib_palette_override,
      metafile_background_color: None,
      metafile_external_header: None,
      metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
      metafile_semantic_text_includes_raster_backdrop: false,
      alt_text: shape
        .description
        .clone()
        .or_else(|| shape.title.clone())
        .or_else(|| shape.name.clone()),
      hyperlink_url: shape.hyperlink_url.clone(),
      floating: false,
      behind_text: false,
    })
  };
  if matches!(
    fill.fill_type,
    Some(
      ooxmlsdk::schemas::schemas_microsoft_com_vml::FillTypeValues::Tile
        | ooxmlsdk::schemas::schemas_microsoft_com_vml::FillTypeValues::Pattern
    )
  ) {
    let (natural_width, natural_height) = image_dimensions
      .map(|(width, height)| (width as f32 * 0.75, height as f32 * 0.75))
      .unwrap_or((frame.width_pt, frame.height_pt));
    let (tile_width, tile_height) = fill
      .size
      .as_deref()
      .and_then(|value| vml_fill_size_points(value, frame))
      .unwrap_or((natural_width, natural_height));
    if tile_width <= f32::EPSILON || tile_height <= f32::EPSILON {
      return;
    }
    let (phase_x, phase_y) = crate::xlsx::vml_tile_phase(
      fill.origin.as_deref(),
      fill.position.as_deref(),
      frame.width_pt,
      frame.height_pt,
      tile_width,
      tile_height,
    );
    let start_x = frame.x_pt + phase_x.rem_euclid(tile_width) - tile_width;
    let start_y = frame.y_pt + phase_y.rem_euclid(tile_height) - tile_height;
    let columns = ((frame.x_pt + frame.width_pt - start_x) / tile_width)
      .ceil()
      .max(1.0) as usize;
    let rows = ((frame.y_pt + frame.height_pt - start_y) / tile_height)
      .ceil()
      .max(1.0) as usize;
    let mut emitted = 0usize;
    for row in 0..rows {
      for column in 0..columns {
        if emitted == 1024 {
          return;
        }
        items.push(make_item(
          TextFrame {
            x_pt: start_x + column as f32 * tile_width,
            y_pt: start_y + row as f32 * tile_height,
            width_pt: tile_width,
            height_pt: tile_height,
          },
          ImageCrop::default(),
        ));
        emitted += 1;
      }
    }
    return;
  }
  let Some((pixel_width, pixel_height)) = image_dimensions else {
    items.push(make_item(frame, ImageCrop::default()));
    return;
  };
  let image_aspect = pixel_width as f32 / pixel_height.max(1) as f32;
  let frame_aspect = frame.width_pt / frame.height_pt.max(f32::EPSILON);
  use ooxmlsdk::schemas::schemas_microsoft_com_vml::ImageAspectValues as Aspect;
  match fill.aspect.unwrap_or_default() {
    Aspect::Ignore => items.push(make_item(frame, ImageCrop::default())),
    Aspect::AtMost => {
      let (width_pt, height_pt) = if image_aspect > frame_aspect {
        (frame.width_pt, frame.width_pt / image_aspect)
      } else {
        (frame.height_pt * image_aspect, frame.height_pt)
      };
      items.push(make_item(
        TextFrame {
          x_pt: frame.x_pt + (frame.width_pt - width_pt) / 2.0,
          y_pt: frame.y_pt + (frame.height_pt - height_pt) / 2.0,
          width_pt,
          height_pt,
        },
        ImageCrop::default(),
      ));
    }
    Aspect::AtLeast => {
      let crop = if image_aspect > frame_aspect {
        let visible = frame_aspect / image_aspect;
        ImageCrop {
          left: (1.0 - visible) / 2.0,
          right: (1.0 - visible) / 2.0,
          ..ImageCrop::default()
        }
      } else {
        let visible = image_aspect / frame_aspect;
        ImageCrop {
          top: (1.0 - visible) / 2.0,
          bottom: (1.0 - visible) / 2.0,
          ..ImageCrop::default()
        }
      };
      items.push(make_item(frame, crop));
    }
  }
}

fn vml_fill_size_points(value: &str, frame: TextFrame) -> Option<(f32, f32)> {
  let mut values = value.split(',').map(str::trim);
  let parse = |value: &str, reference: f32| {
    value
      .strip_suffix('%')
      .and_then(|value| value.trim().parse::<f32>().ok())
      .map(|value| reference * value / 100.0)
      .or_else(|| super::slide::vml_measure_to_points(value))
  };
  Some((
    parse(values.next()?, frame.width_pt)?,
    parse(values.next()?, frame.height_pt)?,
  ))
}

/// A negative srcRect edge adds transparent space beside the source bitmap.
/// The picture outline, clipping path and rotation center stay on the shape.
fn picture_bitmap_frame(
  frame: TextFrame,
  source: ImageCrop,
  shape: &Shape,
) -> Option<(TextFrame, ImageCrop)> {
  let crop = ImageCrop {
    left: source.left.max(0.0),
    top: source.top.max(0.0),
    right: source.right.max(0.0),
    bottom: source.bottom.max(0.0),
  };
  let visible_x = 1.0 - crop.left - crop.right;
  let visible_y = 1.0 - crop.top - crop.bottom;
  if visible_x <= 0.0 || visible_y <= 0.0 {
    return None;
  }
  if crop == source {
    return Some((frame, crop));
  }
  let scale_x = frame.width_pt / (1.0 - source.left - source.right);
  let scale_y = frame.height_pt / (1.0 - source.top - source.bottom);
  let width_pt = visible_x * scale_x;
  let height_pt = visible_y * scale_y;
  let cx = frame.x_pt - source.left.min(0.0) * scale_x + width_pt / 2.0;
  let cy = frame.y_pt - source.top.min(0.0) * scale_y + height_pt / 2.0;
  let center = shape_path_transform(frame, shape) * kurbo::Point::new(f64::from(cx), f64::from(cy));
  Some((
    TextFrame {
      x_pt: center.x as f32 - width_pt / 2.0,
      y_pt: center.y as f32 - height_pt / 2.0,
      width_pt,
      height_pt,
    },
    crop,
  ))
}

fn lower_picture(
  context: PptxLoweringContext<'_>,
  shape: &Shape,
  offset: DisplayOffset,
  items: &mut Vec<PageItem>,
) {
  let PptxLoweringContext {
    import,
    slide,
    locales,
    fixed_output,
    ..
  } = context;
  let Some(picture) = &shape.picture else {
    return;
  };
  if shape.size.cx <= 0 || shape.size.cy <= 0 {
    return;
  }
  let Some(resource) = picture.image_resource.as_ref() else {
    let linked = picture.embed_relationship_id.is_none() && picture.link_relationship_id.is_some();
    if shape.graphic_data.is_none() || picture.empty_blip_fill || linked {
      let (message, family) = if linked {
        let resource = crate::localization::office_powerpoint_blocked_linked_image_resource(
          locales.ui_language(),
        );
        (Cow::Borrowed(resource.text), resource.font_family)
      } else {
        let missing_part_id = picture
          .embed_relationship_id
          .as_deref()
          .filter(|_| picture.null_embed);
        crate::localization::drawingml_missing_picture_message(
          locales.ui_language(),
          missing_part_id,
        )
      };
      lower_missing_picture_placeholder(shape, offset, fixed_output, &message, family, items);
    }
    return;
  };
  let frame = TextFrame {
    x_pt: offset.x_pt(shape.position.x),
    y_pt: offset.y_pt(shape.position.y),
    width_pt: offset.width_pt(shape.size.cx),
    height_pt: offset.height_pt(shape.size.cy),
  };
  let Some((mut image_frame, mut crop)) = picture_bitmap_frame(frame, picture.crop, shape) else {
    return;
  };
  if crop != ImageCrop::default()
    && let Some((width, height)) = common::drawingml_image_tile::raster_dimensions(&resource.data)
    && (common::drawingml_image_crop::source_interval(width, crop.left, crop.right).1 == 0
      || common::drawingml_image_crop::source_interval(height, crop.top, crop.bottom).1 == 0)
  {
    return;
  }
  let custom_geometry = shape.custom_shape_properties.geometry.is_some();
  let rectangular = match &shape.custom_shape_properties.geometry {
    None => true,
    Some(CustomShapeGeometry::Preset(preset)) => preset.preset == a::ShapeTypeValues::Rectangle,
    Some(CustomShapeGeometry::Custom(_)) => false,
  };
  let simple_bitmap = rectangular
    && shape.scene3d.is_none()
    && picture.crop == ImageCrop::default()
    && shape_visual_rotation_degrees(shape) == 0.0
    && !shape.flip_h
    && !shape.flip_v
    && shape.graphic_data.is_none();
  let metafile_raster = (simple_bitmap && emfsdk::wmf::looks_like_wmf(&resource.data))
    .then(|| PowerPointMetafileEffectRaster::new(image_frame, fixed_output))
    .flatten();
  let image_data = image_data_with_blip_effects(
    import,
    slide,
    resource,
    &picture.blip_choices,
    None,
    Some(PictureEffectTarget {
      cache: context.cache,
      metafile_raster,
      crop: (custom_geometry && rectangular).then_some(&mut crop),
    }),
  );
  let mut data = image_data.data;
  let mut content_type = image_data
    .content_type
    .or_else(|| resource.content_type.clone());
  // Crop the source pixels before applying xfrm flips to the PDF image matrix.
  if custom_geometry && crop != ImageCrop::default() {
    let deferred_crop = if rectangular
      && matches!(
        fixed_output.raster_dpi,
        96.0 | units::OFFICE_FIXED_OUTPUT_RASTER_DPI
      )
      && shape.scene3d.is_none()
      && shape.graphic_data.is_none()
    {
      match image::guess_format(&data) {
        Ok(image::ImageFormat::Jpeg) => Some(common::POWERPOINT_CROPPED_JPEG_CONTENT_TYPE),
        Ok(image::ImageFormat::Png)
          if fixed_output.raster_dpi == 96.0 && picture.blip_choices.is_empty() =>
        {
          Some(common::POWERPOINT_CROPPED_PNG_CONTENT_TYPE)
        }
        _ => None,
      }
    } else {
      None
    };
    if let Some(source_type) = deferred_crop {
      // The PDF image policy owns the source window and the sampling grid.
      content_type = Some(source_type.into());
    } else if let Some(cropped) = context.cache.picture(&data, PictureOperation::Crop(crop)) {
      data = cropped;
      content_type = Some("image/png".into());
      crop = ImageCrop::default();
    }
  }
  if !custom_geometry
    && picture.crop == ImageCrop::default()
    && let Some(viewport_emu) = shape
      .graphic_data
      .as_ref()
      .and_then(|graphic| graphic.model3d_object_viewport_emu)
      .filter(|size| *size > 0)
  {
    let viewport = [
      offset.width_pt(viewport_emu),
      offset.height_pt(viewport_emu),
    ];
    let scale = [offset.scale_x(), offset.scale_y()];
    if let Some(raster) = super::model3d::realize_object_preview(
      &data,
      &resource.data,
      viewport.map(f64::from),
      scale.map(f64::from),
      f64::from(fixed_output.raster_dpi),
    ) {
      image_frame.x_pt += (image_frame.width_pt - viewport[0]) / 2.0;
      image_frame.y_pt += (image_frame.height_pt - viewport[1]) / 2.0;
      image_frame.width_pt = viewport[0];
      image_frame.height_pt = viewport[1];
      data = raster;
      content_type = Some(super::model3d::BITMAP_CONTENT_TYPE.to_string());
    }
  }
  let mut image = ImageItem {
    x_pt: image_frame.x_pt,
    y_pt: image_frame.y_pt,
    width_pt: image_frame.width_pt,
    height_pt: image_frame.height_pt,
    crop,
    clip_path: if custom_geometry {
      shape_path_commands(shape, frame)
    } else {
      Default::default()
    },
    rotation_deg: shape_visual_rotation_degrees(shape),
    flip_horizontal: shape.flip_h,
    flip_vertical: shape.flip_v,
    data,
    content_type,
    blip_compression_state: drawingml_blip_compression_state(picture.compression_state),
    metafile_monochrome_dib_palette_override: resource.monochrome_dib_palette_override,
    metafile_background_color: None,
    metafile_external_header: resource.metafile_external_header,
    metafile_fixed_output_profile: match shape
      .graphic_data
      .as_ref()
      .and_then(|data| data.ole_object.as_ref())
    {
      Some(ole) if ole.drawingml_preview => {
        common::MetafileFixedOutputProfile::PowerPointDrawingMlOlePreview
      }
      Some(_) => common::MetafileFixedOutputProfile::PowerPointOlePreview,
      // A binary OLE shape has a BLIP preview without an XML graphic frame.
      None if shape.frame_type == super::drawingml::shape::FrameType::Ole => {
        common::MetafileFixedOutputProfile::PowerPointOlePreview
      }
      None => common::MetafileFixedOutputProfile::Default,
    },
    metafile_semantic_text_includes_raster_backdrop: resource
      .metafile_semantic_text_includes_raster_backdrop,
    alt_text: shape
      .description
      .clone()
      .or_else(|| shape.title.clone())
      .or_else(|| shape.name.clone()),
    hyperlink_url: shape.hyperlink_url.clone(),
    floating: false,
    behind_text: false,
  };
  // A 2-D bitmap sent directly to PDF uses the GDI+ span. A picture material
  // keeps its authored frame until the camera encloses it on the printer.
  if simple_bitmap {
    if let Some(raster) = metafile_raster
      && image.content_type.as_deref() == Some(common::OFFICE_BLACK_MATTED_PNG_CONTENT_TYPE)
    {
      raster.position(&mut image, slide.size.height_pt);
    } else {
      position_stretched_bitmap(
        &mut image,
        slide.size.height_pt,
        Some(offset.picture_frame(shape)),
      );
    }
  }
  items.push(PageItem::Image(image));
}

fn lower_missing_picture_placeholder(
  shape: &Shape,
  offset: DisplayOffset,
  fixed_output: PptxFixedOutputProfile,
  message: &str,
  font_family: &str,
  items: &mut Vec<PageItem>,
) {
  common::drawingml_missing_picture::MissingPicture {
    frame: common_rect(
      offset.x_pt(shape.position.x),
      offset.y_pt(shape.position.y),
      offset.width_pt(shape.size.cx),
      offset.height_pt(shape.size.cy),
    ),
    rotation_deg: shape_visual_rotation_degrees(shape),
    flip_horizontal: shape.flip_h,
    flip_vertical: shape.flip_v,
    screen: fixed_output.raster_dpi == units::CSS_PIXELS_PER_INCH,
    message,
    font_family,
    alt_text: shape
      .description
      .clone()
      .or_else(|| shape.title.clone())
      .or_else(|| shape.name.clone()),
    hyperlink_url: shape.hyperlink_url.clone(),
  }
  .paint(items, |bounds| {
    let frame = TextFrame {
      x_pt: bounds.origin.x.0,
      y_pt: bounds.origin.y.0,
      width_pt: bounds.size.width.0,
      height_pt: bounds.size.height.0,
    };
    (
      transformed_shape_bounds(frame, shape),
      shape_path_commands(shape, frame),
    )
  });
}

fn lower_shape_hyperlink<'a>(
  shape: &'a Shape,
  offset: DisplayOffset,
  items: &mut Vec<PageItem>,
) -> Option<&'a str> {
  let hyperlink_url = shape.hyperlink_url.as_ref()?;
  if shape.service_name == ShapeService::Group || shape.size.cx <= 0 || shape.size.cy <= 0 {
    return None;
  }
  items.push(PageItem::LinkArea(LinkAreaItem {
    x_pt: offset.x_pt(shape.position.x),
    y_pt: offset.y_pt(shape.position.y),
    width_pt: offset.width_pt(shape.size.cx),
    height_pt: offset.height_pt(shape.size.cy),
    hyperlink_url: hyperlink_url.clone(),
  }));
  Some(hyperlink_url)
}

fn lower_table(
  context: PptxLoweringContext<'_>,
  shape: &Shape,
  offset: DisplayOffset,
  table: &TableProperties,
  items: &mut Vec<PageItem>,
) {
  let import = context.import;
  // PowerPoint persists desired row heights, then expands each row to hold
  // its cell content. The resulting grid, rather than a proportional stretch
  // to graphicFrame/xfrm, is the visible TableShape size.
  let x0 = offset.x_pt(shape.position.x);
  let y0 = offset.y_pt(shape.position.y);
  let table_width = offset.width_pt(table.grid.iter().copied().sum::<i64>());
  if table_width <= 0.0 || table.rows.is_empty() {
    return;
  }

  let package_table_style = table.inline_style.as_ref().or_else(|| {
    table
      .style_id
      .as_deref()
      .filter(|style_id| !style_id.is_empty())
      .and_then(|style_id| import.get_table_style(Some(style_id)))
  });
  let predefined_table_style = if package_table_style.is_none() {
    predefined_table_style(table.style_id.as_deref())
  } else {
    None
  };
  // ECMA-376 §20.1.4.2.27: tblStyleLst/@def is available when inserting a
  // new table, not an implicit style for an existing unstyled table.
  // [MS-OI29500] §21.1.3.12 likewise leaves invalid references unstyled.
  // Keep explicit package/inline styles and recognized built-in references.
  let table_style = package_table_style.or(predefined_table_style.as_ref());
  let empty_cell = TableCell::empty();
  let row_heights = table_display_row_heights(context, table, table_style, offset, &empty_cell);
  let table_height = row_heights.iter().sum::<f32>();
  if table_height <= 0.0 {
    return;
  }
  let table_start = items.len();
  // An authored tblPr fill, including noFill, owns the background slot.
  // Cells paint their independently resolved fills over this layer.
  let styled_background = if table.background_fill.is_none() {
    table_style.and_then(|style| table_style_part_fill(context, &style.table_background))
  } else {
    None
  };
  if let Some(fill) = table
    .background_fill
    .as_ref()
    .or(styled_background.as_ref())
  {
    push_table_fill(
      context,
      TextFrame {
        x_pt: x0,
        y_pt: y0,
        width_pt: table_width,
        height_pt: table_height,
      },
      fill,
      items,
    );
  }
  // An omitted edge in authored XML has the automatic black pen.
  // The built-in style constructors omit their noFill edges.
  let default_edge = table_borders::default_edge(predefined_table_style.is_none());
  let mut grid_borders = table_borders::GridBorders::new(table.rows.len());
  let mut text_items = Vec::new();
  let column_count = table.grid.len();
  let mut xs = Vec::with_capacity(column_count + 1);
  xs.push(x0);
  for physical_column in 0..column_count {
    let logical_column = if table.right_to_left {
      column_count - 1 - physical_column
    } else {
      physical_column
    };
    xs.push(xs[physical_column] + offset.width_pt(table.grid[logical_column]));
  }
  let mut ys = vec![y0];
  let mut y = y0;
  for (row_index, row) in table.rows.iter().enumerate() {
    let row_height = row_heights[row_index];
    for (columns, cell) in row.grid_cells(column_count, &empty_cell) {
      let cell_width = offset.width_pt(table.grid[columns.clone()].iter().sum());
      if !cell.vertical_merge {
        let end_row = row_index
          .saturating_add(table_cell_row_span(cell))
          .min(table.rows.len());
        let style_part = table_style.map(|style| {
          table_cell_style_part(context, table, style, columns.clone(), row_index..end_row)
        });
        let physical_columns = if table.right_to_left {
          column_count - columns.end..column_count - columns.start
        } else {
          columns
        };
        let x = xs[physical_columns.start];
        let frame = TextFrame {
          x_pt: x,
          y_pt: y,
          width_pt: cell_width,
          height_pt: row_heights[row_index..end_row].iter().sum(),
        };
        if cell_width > 0.0 && frame.height_pt > 0.0 {
          let styled_borders = style_part.as_ref().map(|part| &part.borders);
          grid_borders.cell(
            row_index..end_row,
            physical_columns,
            table.right_to_left,
            &cell.borders,
            styled_borders,
            &default_edge,
          );
          lower_table_cell(
            context,
            cell,
            style_part.as_ref(),
            frame,
            items,
            &mut text_items,
          );
          push_table_border_line(
            context,
            cell.borders.top_left_to_bottom_right.as_ref().or_else(|| {
              styled_borders.and_then(|styled| styled.top_left_to_bottom_right.as_ref())
            }),
            x,
            y,
            x + cell_width,
            y + frame.height_pt,
            items,
          );
          push_table_border_line(
            context,
            cell.borders.bottom_left_to_top_right.as_ref().or_else(|| {
              styled_borders.and_then(|styled| styled.bottom_left_to_top_right.as_ref())
            }),
            x,
            y + frame.height_pt,
            x + cell_width,
            y,
            items,
          );
        }
      }
    }
    y += row_height;
    ys.push(y);
  }
  grid_borders.paint(context, &xs, &ys, items);
  let effect_context = ShapeEffectRasterContext {
    resources: ShapeEffectResources::Slide {
      import,
      slide: context.slide,
    },
    fixed_output: context.fixed_output,
    source: None,
    placeholder: None,
    bounds: common_rect(x0, y0, table_width, table_height),
    rotation_degrees: shape_visual_rotation_degrees(shape),
    camera_shape_rotation_degrees: shape.rotation as f32,
    outlined_opaque_fill: None,
    flat_shadow_clip: None,
    children_source: true,
    scene3d: None,
    shape3d: None,
    picture_path: None,
  };
  if let Some(effect) = &table.effects {
    // The table's fill and grid paint cast its backdrop. Cell text remains
    // vector content in front of that backdrop.
    finish_shape_effect_raster(
      items,
      table_start,
      ShapeEffectRasterContext {
        source: Some(ShapeEffectSource::Table(effect)),
        outlined_opaque_fill: Some(false),
        children_source: false,
        ..effect_context
      },
    );
  }
  items.extend(text_items);
  if let Some(effect) = table_style.and_then(|s| s.background_effect.as_ref()) {
    let (source, placeholder) = match effect {
      a::TableBackgroundChoice2::EffectReference(reference) => (
        theme_effect_style(context, reference.index).and_then(effect_style_source),
        reference
          .effect_reference_choice
          .as_ref()
          .and_then(Color::from_effect_reference_choice),
      ),
      a::TableBackgroundChoice2::EffectPropertiesType(effect) => (
        effect
          .effect_properties_type_choice
          .as_ref()
          .map(|source| match source {
            a::EffectPropertiesTypeChoice::EffectList(list) => ShapeEffectSource::List(list),
            a::EffectPropertiesTypeChoice::EffectDag(dag) => ShapeEffectSource::Dag(dag),
          }),
        None,
      ),
    };
    if source.is_some() {
      finish_shape_effect_raster(
        items,
        table_start,
        ShapeEffectRasterContext {
          source,
          placeholder: placeholder.as_ref(),
          ..effect_context
        },
      );
    }
  }
}

fn table_display_row_heights(
  context: PptxLoweringContext<'_>,
  table: &TableProperties,
  table_style: Option<&TableStyle>,
  offset: DisplayOffset,
  empty_cell: &TableCell,
) -> Vec<f32> {
  // ECMA-376 §21.1.3.18 stores a desired row height. PowerPoint expands a
  // positive height when its cells need more room; h=0 starts at the Office
  // minimum described by MS-OI29500 §21.1.3.18. Apache POI's XSLF table
  // layout independently follows the same max(authored, content) rule.
  let mut heights = table
    .rows
    .iter()
    .map(|row| offset.height_pt(row.height.max(0)))
    .collect::<Vec<_>>();
  let mut merged_requirements = Vec::new();
  let mut text_metrics = TextMetrics::new();
  for (row_index, row) in table.rows.iter().enumerate() {
    for (columns, cell) in row.grid_cells(table.grid.len(), empty_cell) {
      let end_row = table
        .rows
        .len()
        .min(row_index.saturating_add(table_cell_row_span(cell)));
      if !cell.vertical_merge {
        let margins =
          units::emu_to_points(i64::from(cell.margins.top) + i64::from(cell.margins.bottom));
        let text_height = if matches!(
          cell.vertical,
          None | Some(a::TextVerticalValues::Horizontal)
        ) && let Some(body) = table_cell_text_body(context, cell)
        {
          let style = table_style.map(|style| {
            let mut text = TableStyleTextProperties::default();
            visit_table_style_regions(
              table,
              style,
              columns.clone(),
              row_index..end_row,
              |region| {
                if !region.borders_only {
                  text.merge_from(&region.part.text);
                }
              },
            );
            text
          });
          let width = offset.width_pt(table.grid[columns].iter().sum());
          let horizontal_margins =
            units::emu_to_points(i64::from(cell.margins.left) + i64::from(cell.margins.right));
          let frame = TextFrame {
            x_pt: 0.0,
            y_pt: 0.0,
            width_pt: (width - horizontal_margins).max(0.0),
            height_pt: 0.0,
          };
          let options = TextLoweringOptions {
            table_cell: true,
            ..TextLoweringOptions::from_text_body(&body)
          };
          let table_text_style = style.as_ref();
          let base_style = text_base_style(
            context.import,
            Some(context.slide),
            &body,
            table_text_style,
            None,
            0.0,
            None,
          );
          estimate_wrapped_text_body_height(
            TextBodyLayoutContext {
              import: context.import,
              slide: Some(context.slide),
              image_resources: Some(&context.slide.image_resources),
              frame,
              base_style: &base_style,
              font_reference: None,
              table_text_style,
              options: &options,
              slide_number: presentation_slide_number(context.import, context.page_index),
            },
            &body.layout_paragraphs(),
            &mut text_metrics,
          )
        } else {
          // PowerPoint flows vertical text through the allocated height. Its
          // minimum height contribution is the cell's physical margin floor.
          0.0
        };
        // MS-OI29500 §21.1.3.18: Office's minimum cell height holds its top
        // and bottom margins plus two points, even when there is no text.
        let required_height = margins + text_height.max(2.0);
        if end_row == row_index + 1 {
          heights[row_index] = heights[row_index].max(required_height);
        } else if table.rows[row_index..end_row]
          .iter()
          .any(|row| row.height <= 0)
        {
          merged_requirements.push((row_index, end_row, required_height));
        }
      }
    }
  }
  // A spanning cell constrains the sum of its rows. Charge any remaining
  // height only once, to its final automatic row, preserving fixed rows and
  // the hMerge/vMerge continuation ownership used during painting.
  for (start, end, required) in merged_requirements {
    let remaining = (required - heights[start..end].iter().sum::<f32>()).max(0.0);
    if let Some(index) = (start..end)
      .rev()
      .find(|&index| table.rows[index].height <= 0)
    {
      heights[index] += remaining;
    }
  }
  heights
}

fn table_cell_text_body(context: PptxLoweringContext<'_>, cell: &TableCell) -> Option<TextBody> {
  let mut body = cell.text_body.clone()?;
  body.apply_text_styles(
    context
      .slide
      .other_text_style
      .as_ref()
      .or(context.slide.default_text_style.as_ref()),
    None,
  );
  body.display_properties.vertical = cell.vertical;
  body.display_properties.anchor = cell.anchor;
  body.display_properties.anchor_center = cell.anchor_center;
  body.display_properties.horizontal_overflow = Some(cell.horizontal_overflow);
  Some(body)
}

#[derive(Default)]
struct TableCellStyle {
  fill_properties: Option<FillProperties>,
  text: TableStyleTextProperties,
  borders: table_borders::StyledBorders,
}

fn table_cell_style_part(
  context: PptxLoweringContext<'_>,
  table: &TableProperties,
  style: &TableStyle,
  columns: Range<usize>,
  rows: Range<usize>,
) -> TableCellStyle {
  let mut result = TableCellStyle::default();
  visit_table_style_regions(table, style, columns, rows, |region| {
    if !region.borders_only {
      if let Some(fill) = table_style_part_fill(context, region.part) {
        result.fill_properties = Some(fill);
      }
      result.text.merge_from(&region.part.text);
    }
    result.borders.merge(context, region);
  });
  result
}

struct TableStyleRegion<'a> {
  part: &'a TableStylePart,
  edges: TableStyleRegionEdges,
  layer: table_borders::Layer,
  borders_only: bool,
}

fn visit_table_style_regions(
  table: &TableProperties,
  style: &TableStyle,
  columns: Range<usize>,
  rows: Range<usize>,
  mut visit: impl FnMut(TableStyleRegion<'_>),
) {
  use table_borders::Layer;

  let column = columns.start;
  let row = rows.start;
  let cell_edges = TableStyleRegionEdges {
    left: column == 0,
    right: columns.end == table.grid.len(),
    top: row == 0,
    bottom: rows.end == table.rows.len(),
  };
  // Each style region has its own perimeter and interior. A one-row header
  // has a bottom border but no insideH, even in a table with many body rows.
  let row_region = TableStyleRegionEdges {
    top: true,
    bottom: true,
    ..cell_edges
  };
  let col_region = TableStyleRegionEdges {
    left: true,
    right: true,
    ..cell_edges
  };
  let corner = TableStyleRegionEdges {
    left: true,
    right: true,
    ..row_region
  };
  let first_row = table.first_row && cell_edges.top;
  let last_row = table.last_row && cell_edges.bottom;
  let first_column = table.first_column && cell_edges.left;
  let last_column = table.last_column && cell_edges.right;
  let region = |part, edges, layer| TableStyleRegion {
    part,
    edges,
    layer,
    borders_only: false,
  };
  visit(region(&style.whole_table, cell_edges, Layer::Whole));
  // A band extends its borders through the perpendicular edge regions
  // even when those regions provide their own cell fill and text.
  if table.band_row && !first_row && !last_row {
    let mut band = if (row + usize::from(table.first_row)) & 1 == 1 {
      region(&style.band2_horizontal, row_region, Layer::Band2Horizontal)
    } else {
      region(&style.band1_horizontal, row_region, Layer::Band1Horizontal)
    };
    band.borders_only = (first_column && table_style_part_has_fill(&style.first_column))
      || (last_column && table_style_part_has_fill(&style.last_column));
    visit(band);
  }
  if table.band_column && !first_column && !last_column {
    let mut band = if (column + usize::from(table.first_column)) & 1 == 1 {
      region(&style.band2_vertical, col_region, Layer::Band2Vertical)
    } else {
      region(&style.band1_vertical, col_region, Layer::Band1Vertical)
    };
    band.borders_only = first_row || last_row;
    visit(band);
  }
  if last_column {
    visit(region(&style.last_column, col_region, Layer::LastColumn));
  }
  if first_column {
    visit(region(&style.first_column, col_region, Layer::FirstColumn));
  }
  if last_row {
    visit(region(&style.last_row, row_region, Layer::LastRow));
  }
  if first_row {
    visit(region(&style.first_row, row_region, Layer::FirstRow));
  }
  if cell_edges.top && cell_edges.left {
    visit(region(&style.northwest_cell, corner, Layer::Corner));
  }
  if cell_edges.bottom && cell_edges.left {
    visit(region(&style.southwest_cell, corner, Layer::Corner));
  }
  if cell_edges.top && cell_edges.right {
    visit(region(&style.northeast_cell, corner, Layer::Corner));
  }
  if cell_edges.bottom && cell_edges.right {
    visit(region(&style.southeast_cell, corner, Layer::Corner));
  }
}

#[derive(Clone, Copy)]
struct TableStyleRegionEdges {
  left: bool,
  right: bool,
  top: bool,
  bottom: bool,
}

fn table_style_part_has_fill(part: &TableStylePart) -> bool {
  part.fill_properties.is_some() || part.fill_reference.is_some()
}

fn table_style_part_fill(
  context: PptxLoweringContext<'_>,
  part: &TableStylePart,
) -> Option<FillProperties> {
  part.fill_properties.clone().or_else(|| {
    part.fill_reference.as_ref().and_then(|reference| {
      slide_theme(context.import, context.slide)?
        .format_scheme
        .get_fill_style(reference.index)
        .cloned()
        .map(|fill| fill.with_placeholder_color(reference.placeholder_color.clone()))
    })
  })
}

fn lower_table_cell(
  context: PptxLoweringContext<'_>,
  cell: &TableCell,
  style_part: Option<&TableCellStyle>,
  frame: TextFrame,
  items: &mut Vec<PageItem>,
  text_items: &mut Vec<PageItem>,
) {
  if let Some(fill) = cell
    .fill_properties
    .as_ref()
    .or_else(|| style_part.and_then(|style| style.fill_properties.as_ref()))
  {
    push_table_fill(context, frame, fill, items);
  }
  if let Some(text_body) = table_cell_text_body(context, cell) {
    let x = frame.x_pt + units::emu_to_points(i64::from(cell.margins.left));
    let y = frame.y_pt + units::emu_to_points(i64::from(cell.margins.top));
    lower_text_body_at_with_table_style(
      context,
      TextFrame {
        x_pt: x,
        y_pt: y,
        width_pt: (frame.width_pt
          - units::emu_to_points(i64::from(cell.margins.left + cell.margins.right)))
        .max(0.0),
        height_pt: (frame.height_pt
          - units::emu_to_points(i64::from(cell.margins.top + cell.margins.bottom)))
        .max(0.0),
      },
      &text_body,
      style_part.map(|style| &style.text),
      text_items,
    );
  }
}

fn push_table_fill(
  context: PptxLoweringContext<'_>,
  frame: TextFrame,
  fill: &FillProperties,
  items: &mut Vec<PageItem>,
) {
  let import = context.import;
  let slide = context.slide;
  if let FillKind::Blip(bitmap) = &fill.kind {
    let default_tile = a::Tile::default();
    if let Some(tile) = bitmap_tile(&bitmap.source, &default_tile) {
      if !positive_tile_scale(tile) {
        return;
      }
      let bounds = common_rect(frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt);
      if let Some(texture) = bitmap_texture(
        import,
        slide,
        bitmap,
        tile,
        fill.placeholder_color.as_ref(),
        bounds,
      ) {
        push_pattern_rect(
          items,
          frame.x_pt,
          frame.y_pt,
          frame.width_pt,
          frame.height_pt,
          common::Fill::Texture(Box::new(texture)),
        );
        return;
      }
    }
    items.extend(
      blip_fill_image_items(
        import,
        slide,
        fill,
        ImageFillPlacement {
          frame,
          rotation_deg: 0.0,
          flip_horizontal: false,
          flip_vertical: false,
          crop_bitmap: true,
          clip_path: Vec::new(),
          alt_text: None,
          hyperlink_url: None,
        },
      )
      .into_iter()
      .map(PageItem::Image),
    );
    return;
  }
  let Some(fill) = bounded_fill_for_slide(
    import,
    slide,
    fill,
    shared_diagram::DiagramBounds {
      x: frame.x_pt,
      y: frame.y_pt,
      width: frame.width_pt,
      height: frame.height_pt,
    },
  ) else {
    return;
  };
  match fill {
    common::Fill::Solid(color) => items.push(PageItem::Rect(RectItem {
      x_pt: frame.x_pt,
      y_pt: frame.y_pt,
      width_pt: frame.width_pt,
      height_pt: frame.height_pt,
      fill_color: Some(RgbColor {
        r: color.r,
        g: color.g,
        b: color.b,
      }),
      fill_opacity: opacity_from_common_color(color),
      stroke: None,
      stroke_opacity: 1.0,
    })),
    common::Fill::Pattern(_) | common::Fill::Gradient(_) => push_pattern_rect(
      items,
      frame.x_pt,
      frame.y_pt,
      frame.width_pt,
      frame.height_pt,
      fill,
    ),
    _ => {}
  }
}

fn push_pattern_rect(
  items: &mut Vec<PageItem>,
  x: f32,
  y: f32,
  width: f32,
  height: f32,
  fill: common::Fill<'static>,
) {
  items.push(PageItem::Path(common::PathItem {
    bounds: common_rect(x, y, width, height),
    points: Vec::new(),
    commands: vec![
      common::PathCommand::MoveTo(common_point(x, y)),
      common::PathCommand::LineTo(common_point(x + width, y)),
      common::PathCommand::LineTo(common_point(x + width, y + height)),
      common::PathCommand::LineTo(common_point(x, y + height)),
      common::PathCommand::Close,
    ],
    closed: true,
    fill,
    stroke: None,
  }));
}

fn push_table_border_line(
  context: PptxLoweringContext<'_>,
  line: Option<&LineProperties>,
  x1_pt: f32,
  y1_pt: f32,
  x2_pt: f32,
  y2_pt: f32,
  items: &mut Vec<PageItem>,
) {
  let Some(line) = line else { return };
  let Some(mut stroke) = line_stroke(context.import, Some(context.slide), line) else {
    return;
  };
  if let LineFill::Gradient(gradient) = &line.fill {
    stroke.common.gradient = gradient_fill_for_optional_slide(
      context.import,
      Some(context.slide),
      gradient,
      line.placeholder_color.as_ref(),
      shared_diagram::DiagramBounds {
        x: x1_pt.min(x2_pt),
        y: y1_pt.min(y2_pt),
        width: (x2_pt - x1_pt).abs(),
        height: (y2_pt - y1_pt).abs(),
      },
    )
    .and_then(|fill| match fill {
      common::Fill::Gradient(gradient) => Some(gradient),
      _ => None,
    });
  }
  if has_slide_dashes(&stroke.common)
    || matches!(
      stroke.common.cap,
      Some(common::StrokeCap::Round | common::StrokeCap::Square)
    )
    || stroke.common.pattern.is_some()
    || stroke.common.gradient.is_some()
    || stroke.common.color.a != 255
    || stroke
      .common
      .compound
      .is_some_and(|kind| kind != common::StrokeCompound::Single)
  {
    let mut path = common::PathItem {
      bounds: common_rect(
        x1_pt.min(x2_pt),
        y1_pt.min(y2_pt),
        (x2_pt - x1_pt).abs(),
        (y2_pt - y1_pt).abs(),
      ),
      points: Vec::new(),
      commands: vec![
        common::PathCommand::MoveTo(common_point(x1_pt, y1_pt)),
        common::PathCommand::LineTo(common_point(x2_pt, y2_pt)),
      ],
      closed: false,
      fill: common::Fill::None,
      stroke: Some(stroke.common),
    };
    realize_slide_dashes(&mut path);
    items.push(PageItem::Path(path));
    return;
  }
  items.push(PageItem::Line(LineItem {
    x1_pt,
    y1_pt,
    x2_pt,
    y2_pt,
    width_pt: stroke.style.width_pt,
    color: stroke.style.color,
    kind: LineItemKind::Stroke,
  }));
}

fn table_cell_row_span(cell: &TableCell) -> usize {
  cell
    .row_span
    .and_then(|span| usize::try_from(span).ok())
    .filter(|span| *span > 0)
    .unwrap_or(1)
}

#[derive(Default)]
struct ShapeEffectText<'a> {
  items: Vec<PageItem>,
  project: bool,
  frontal_solid_label: bool,
  solid_label_bounds: Option<common::Rect>,
  front_shadow_only: bool,
  front_shadow_painted: bool,
  compatible_line_spacing: bool,
  diagram_labels: &'a [DiagramDrawingTextItem],
}

impl ShapeEffectText<'_> {
  fn backdrop_items(&self, include_front: bool) -> impl Iterator<Item = &PageItem> {
    let ordinary = if self.front_shadow_only && !include_front {
      &[]
    } else {
      self.items.as_slice()
    };
    let diagram = if include_front {
      self.diagram_labels
    } else {
      &[]
    };
    ordinary
      .iter()
      .chain(diagram.iter().map(|label| &label.item))
  }

  fn shadow_recording_bounds(&self) -> Option<KurboRect> {
    powerpoint_text_shadow_recording_bounds(self.backdrop_items(true), self.compatible_line_spacing)
  }
}

// A run with a character shadow also casts the shape's shadow. Use the
// same run and effect bounds for both the eligibility check and recording.
fn shadow_text_run(item: &PageItem) -> Option<(&TextItem, Option<&ImageItem>)> {
  match item {
    PageItem::Text(text) => Some((text, None)),
    PageItem::Group {
      mask: None,
      clip: None,
      transform: None,
      blend_mode: common::BlendMode::Normal,
      opacity: 1.0,
      items,
    } => {
      let [PageItem::Image(backdrop), PageItem::Text(text)] = items.as_slice() else {
        return None;
      };
      Some((text, Some(backdrop)))
    }
    _ => None,
  }
}

fn recorded_character_shadow(text: &TextItem) -> Option<KurboRect> {
  let DrawingmlTextEffectBounds::Shadow(effect) = text.drawingml_text_effect_anchor?.bounds else {
    return None;
  };
  Some(KurboRect::from_origin_size(
    (f64::from(effect.origin.x.0), f64::from(effect.origin.y.0)),
    (
      f64::from(effect.size.width.0),
      f64::from(effect.size.height.0),
    ),
  ))
}

fn powerpoint_text_shadow_recording_bounds<'a>(
  items: impl Iterator<Item = &'a PageItem>,
  compatible_line_spacing: bool,
) -> Option<KurboRect> {
  let mut metrics = TextMetrics::new();
  items
    .filter_map(|item| {
      let (text, backdrop) = shadow_text_run(item)?;
      // Bidi reordering can detach a decorated separator from its word.
      // The painted band still contributes to the shadow recording.
      let decorated = text.style.underline || text.style.strikethrough;
      if text.style.semantic_only || (text.text.trim().is_empty() && !decorated) {
        return None;
      }
      let mut bounds =
        powerpoint_padded_run_bounds(text, compatible_line_spacing, &mut metrics, None);
      let style = &text.style;
      if compatible_line_spacing
        && !text.paragraph_bidi
        && uses_arabic_printer_cell(style)
        && style.semantic_character_advances_pt.is_none()
        && style.character_spacing_pt == 0.0
        && style.horizontal_scale.unwrap_or(1.0) == 1.0
      {
        // The recorder encloses an RTL run in an LTR paragraph on the
        // printer grid. The visible span ends at the inner printer edge;
        // a hanging delimiter extends to the outer edge of the full span.
        let visible = text.text.trim_end_matches(' ');
        let visible_advance = metrics.measure_text(visible, style);
        let printer_advance =
          powerpoint_printer_edge(metrics.powerpoint_wrap_width_pt(visible, style), f64::floor);
        bounds.right_pt += printer_advance - visible_advance;
        if visible.len() != text.text.len() {
          let full_advance = metrics.measure_text(&text.text, style);
          let printer_full = powerpoint_printer_edge(
            metrics.powerpoint_wrap_width_pt(&text.text, style),
            f64::ceil,
          );
          bounds.left_pt += (full_advance - visible_advance) - (printer_full - printer_advance);
        }
      }
      let bounds = KurboRect::new(
        bounds.left_pt.into(),
        bounds.top_pt.into(),
        bounds.right_pt.into(),
        bounds.bottom_pt.into(),
      );
      let center = text.rotation_center_pt.unwrap_or((text.x_pt, text.y_pt));
      let rotation = Affine::rotate_about(
        f64::from(text.style.rotation_deg).to_radians(),
        (f64::from(center.0), f64::from(center.1)),
      );
      let bounds = rotation.transform_rect_bbox(bounds);
      Some(backdrop.map_or(bounds, |image| {
        bounds.union(recorded_character_shadow(text).unwrap_or_else(|| {
          KurboRect::from_origin_size(
            (f64::from(image.x_pt), f64::from(image.y_pt)),
            (f64::from(image.width_pt), f64::from(image.height_pt)),
          )
        }))
      }))
    })
    .reduce(|bounds, next| bounds.union(next))
}

fn lower_shape_bounds(
  lowering: PptxLoweringContext<'_>,
  shape: &Shape,
  offset: DisplayOffset,
  content_start_override: Option<usize>,
  label: &mut ShapeEffectText<'_>,
  items: &mut Vec<PageItem>,
) -> Option<common::Rect> {
  let PptxLoweringContext {
    import,
    slide,
    fixed_output,
    ..
  } = lowering;
  let empty = match shape.service_name {
    ShapeService::Group => true,
    ShapeService::Line | ShapeService::Connector => shape.size.cx == 0 && shape.size.cy == 0,
    _ => shape.size.cx == 0 || shape.size.cy == 0,
  };
  if empty || shape.size.cx < 0 || shape.size.cy < 0 {
    return None;
  }

  let x_pt = offset.x_pt(shape.position.x);
  let y_pt = offset.y_pt(shape.position.y);
  let width_pt = offset.width_pt(shape.size.cx);
  let height_pt = offset.height_pt(shape.size.cy);
  let frame = TextFrame {
    x_pt,
    y_pt,
    width_pt,
    height_pt,
  };
  let mut shape_fill = shape.legacy_vml_fill.clone().or_else(|| {
    shape
      .actual_fill_properties
      .as_ref()
      .and_then(|fill| shape_common_fill(import, slide, shape, fill, frame))
  });
  if shape_fill.is_none()
    && shape.scene3d.is_some()
    && shape
      .shape3d
      .as_ref()
      .is_some_and(|surface| !common::drawingml_3d::shape_has_physical_surface(surface))
    && shape.custom_shape_properties.geometry.is_some()
    && shape.picture.is_none()
  {
    // A transparent shape still supplies the plane for its text.
    shape_fill = Some(common::Fill::None);
  }
  let mut picture_foreground = content_start_override
    .map(|start| items.drain(start..).collect::<Vec<_>>())
    .unwrap_or_default();
  let has_picture_foreground = !picture_foreground.is_empty();
  if let Some(common::Fill::Gradient(gradient)) = shape_fill.as_mut()
    && let Some(path) = gradient.path.as_mut()
  {
    path.transform = crate::xlsx::common_transform_from_affine(
      shape_path_transform(frame, shape)
        * Affine::scale_non_uniform(f64::from(width_pt), f64::from(height_pt))
          .then_translate((f64::from(x_pt), f64::from(y_pt)).into()),
    );
  }
  let shape_path = shape_path_commands(shape, frame);
  let fill_images = shape
    .actual_fill_properties
    .as_ref()
    .map(|fill| {
      shape_bitmap_fill_items(
        import,
        slide,
        shape,
        fill,
        ImageFillPlacement {
          frame,
          rotation_deg: shape_visual_rotation_degrees(shape),
          flip_horizontal: shape.flip_h,
          flip_vertical: shape.flip_v,
          crop_bitmap: shape.custom_shape_properties.geometry.is_some(),
          clip_path: shape_path.clone(),
          alt_text: shape
            .description
            .clone()
            .or_else(|| shape.title.clone())
            .or_else(|| shape.name.clone()),
          hyperlink_url: shape.hyperlink_url.clone(),
        },
      )
    })
    .unwrap_or_default();
  let line = shape
    .actual_line_properties
    .as_ref()
    .and_then(|line| shape_line_stroke(import, slide, shape, line, frame));
  let common_stroke = shape
    .legacy_vml_stroke
    .clone()
    .or_else(|| line.as_ref().map(|line| line.common.clone()));
  let gradient_path = shape.actual_fill_properties.as_ref().and_then(|fill| {
    shape_gradient_paths(
      import,
      slide,
      shape,
      fill,
      frame,
      (!has_picture_foreground).then_some(line.as_ref()).flatten(),
    )
  });
  let has_fill_image = !fill_images.is_empty();
  let has_fill_overlay = shape
    .actual_effect_properties
    .as_ref()
    .and_then(|effects| effects.fill_overlay.as_ref())
    .and_then(|effect| effect.fill.as_ref())
    .is_some();
  let wireframe_source = !has_picture_foreground
    && shape.scene3d.is_some()
    && shape
      .shape3d
      .as_ref()
      .is_some_and(common::drawingml_3d::shape_uses_plain_wireframe);
  if shape_fill.is_none()
    && !has_fill_image
    && common_stroke.is_none()
    && gradient_path.is_none()
    && !has_fill_overlay
    && !wireframe_source
    && content_start_override.is_none()
  {
    return None;
  }
  let stroke = line.as_ref().map(|line| line.style);
  let effect_dag = shape
    .actual_effect_properties
    .as_ref()
    .and_then(|effects| effects.effect_dag.as_ref());
  let effect_list = shape
    .actual_effect_properties
    .as_ref()
    .and_then(|effects| effects.effect_list.as_ref());
  let fill_overlay = shape
    .actual_effect_properties
    .as_ref()
    .and_then(|effects| effects.fill_overlay.as_ref())
    .and_then(|effect| {
      let fill = effect.fill.as_ref()?;
      let overlay_items = shape_effect_fill_items(import, slide, shape, fill, frame, &shape_path);
      (!overlay_items.is_empty())
        .then_some((drawingml_blend_mode(effect.blend_mode), overlay_items))
    });
  let reflection_frame = ShadowFrame {
    x_pt,
    y_pt,
    width_pt,
    height_pt,
    stroke_width_pt: stroke.map_or(0.0, |stroke| stroke.width_pt),
  };
  let effect_bounds = transformed_shape_bounds(frame, shape);
  let effect_frame = ShadowFrame {
    x_pt: effect_bounds.origin.x.0,
    y_pt: effect_bounds.origin.y.0,
    width_pt: effect_bounds.size.width.0,
    height_pt: effect_bounds.size.height.0,
    stroke_width_pt: reflection_frame.stroke_width_pt,
  };
  let shape_content_start = content_start_override.unwrap_or(items.len());
  let effect_source = effect_dag
    .map(ShapeEffectSource::Dag)
    .or_else(|| effect_list.map(ShapeEffectSource::List));
  let rotation_degrees = shape_visual_rotation_degrees(shape);
  let outlined_opaque_fill = common_stroke.is_some()
    && effect_list.is_some_and(|list| list.glow.is_some() || list.outer_shadow.is_some())
    && shape
      .actual_fill_properties
      .as_ref()
      .is_some_and(|fill| shape_fill_is_opaque(import, slide, fill));
  let shadow_clip = (outlined_opaque_fill
    && effect_dag.is_none()
    && effect_list
      .and_then(|list| list.outer_shadow.as_ref())
      .and_then(|shadow| shadow.blur_radius)
      .is_some_and(|radius| radius.to_emu() > 0)
    && shape.scene3d.is_none()
    && shape.shape3d.is_none()
    && rotation_degrees == 0.0
    && matches!(shape.custom_shape_properties.geometry.as_ref(),
      Some(CustomShapeGeometry::Preset(geometry)) if geometry.preset == a::ShapeTypeValues::Rectangle))
  .then(|| shape_backdrop::outlined_rectangle_shadow_clip(effect_bounds, slide.size))
  .flatten();
  let effect_context = (effect_source.is_some()
    || shape.scene3d.is_some() && shape.shape3d.is_some())
  .then(|| ShapeEffectRasterContext {
    resources: ShapeEffectResources::Slide { import, slide },
    fixed_output,
    source: effect_source,
    scene3d: shape.scene3d.as_ref(),
    shape3d: shape.shape3d.as_ref(),
    bounds: effect_bounds,
    rotation_degrees,
    camera_shape_rotation_degrees: shape.rotation as f32,
    placeholder: None,
    outlined_opaque_fill: Some(outlined_opaque_fill),
    flat_shadow_clip: shadow_clip,
    children_source: false,
    picture_path: has_picture_foreground.then_some(shape_path.as_slice()),
  });
  let mut path_extrusions = Vec::new();
  let static_3d = effect_context.is_some_and(|ctx| ctx.scene3d.is_some() && ctx.shape3d.is_some());
  let has_gradient_path = gradient_path.is_some();
  items.extend(fill_images);
  let path_start = items.len();
  if let Some(paths) = gradient_path {
    for path in paths {
      if static_3d {
        path_extrusions.push(path.extrusion_allowed);
      }
      items.push(PageItem::Path(path.paint));
    }
  } else if (shape_fill.is_some() || common_stroke.is_some())
    && shape.service_name == ShapeService::Connector
  {
    items.push(PageItem::Path(common::PathItem {
      bounds: effect_bounds,
      points: Vec::new(),
      commands: shape_stroke_path_commands(shape, frame),
      closed: false,
      fill: common::Fill::None,
      stroke: common_stroke.clone(),
    }));
  } else if (shape_fill.is_some() || common_stroke.is_some() || wireframe_source)
    && let Some(paths) = shape_drawing_paths(shape, frame)
  {
    for path in paths {
      if static_3d {
        path_extrusions.push(path.extrusion_allowed);
      }
      let closed = path
        .commands
        .iter()
        .any(|command| matches!(command, common::PathCommand::Close));
      items.push(PageItem::Path(common::PathItem {
        bounds: effect_bounds,
        points: Vec::new(),
        commands: path.commands,
        closed,
        fill: path
          .fill_mode
          .apply_to_fill(shape_fill.clone().unwrap_or(common::Fill::None)),
        stroke: if path.stroke && !has_picture_foreground {
          common_stroke.clone()
        } else {
          None
        },
      }));
    }
  }

  if !static_3d {
    paint_flat_shape_outlines_after_fills(items, path_start);
  }
  append_picture_foreground(
    items,
    &mut picture_foreground,
    shape,
    frame,
    common_stroke.as_ref(),
  );
  if shape.legacy_vml_stroke.is_none()
    && let Some(pen) = common_stroke.as_ref()
    && (pen.dash.is_some() || pen.preset_dash.is_some())
  {
    for item in &mut items[path_start..] {
      if let PageItem::Path(path) = item {
        realize_slide_dashes(path);
      }
    }
  }
  if let Some(context) = effect_context {
    if append_archival_shape_effects(items, shape_content_start, context, &shape_path) {
      return None;
    }
    if render_shape_effect_raster(
      items,
      shape_content_start,
      context,
      None,
      Some(&lowering.cache.leaf_effects),
      &path_extrusions,
      label,
    ) {
      return shadow_clip;
    }
  }
  let soft_edge_mask = shape
    .scene3d
    .is_none()
    .then_some(shape.actual_effect_properties.as_ref())
    .flatten()
    .filter(|_| shape.shape3d.is_none() && !fixed_output.forbids_transparency)
    .and_then(|effects| effects.soft_edge.as_ref())
    .and_then(|effect| {
      soft_edge_mask_image_item(
        effect,
        effect_frame,
        &shape_path,
        shape_fill.is_some() || has_fill_image || has_gradient_path || fill_overlay.is_some(),
        common_stroke.as_ref(),
      )
    });
  let reflection = shape
    .actual_effect_properties
    .as_ref()
    .and_then(|effects| effects.reflection.as_ref())
    .and_then(|effect| {
      let mask = reflection_mask_image_item(
        effect,
        reflection_frame,
        shape_visual_rotation_degrees(shape),
        shape.flip_h,
        shape.flip_v,
      )?;
      Some((mask, reflection_transform(effect, frame, shape)))
    });
  let outer_shadow = shape
    .actual_effect_properties
    .as_ref()
    .and_then(|effects| effects.outer_shadow.as_ref())
    .and_then(|shadow| {
      let paint = shadow
        .color
        .as_ref()
        .and_then(|color| display_paint_for_slide(import, slide, color, None))?;
      outer_shadow_image_item(
        shadow,
        effect_frame,
        ShadowShape {
          path: &shape_path,
          has_fill: shape_fill.is_some()
            || has_fill_image
            || has_gradient_path
            || fill_overlay.is_some(),
          stroke_style: common_stroke.as_ref(),
        },
        outer_shadow_transform(shadow, frame, shape),
        paint.color,
        paint.opacity,
      )
    });

  let inner_shadow = shape
    .actual_effect_properties
    .as_ref()
    .and_then(|effects| effects.inner_shadow.as_ref())
    .and_then(|shadow| {
      let paint = shadow
        .color
        .as_ref()
        .and_then(|color| display_paint_for_slide(import, slide, color, None))?;
      inner_shadow_image_item(
        shadow,
        effect_frame,
        &shape_path,
        shape_fill.is_some() || has_fill_image || has_gradient_path || fill_overlay.is_some(),
        common_stroke.as_ref(),
        paint.color,
        paint.opacity,
      )
    });

  let mut legacy_behind_effects = Vec::new();
  if effect_dag.is_none() {
    if let Some(glow) = shape
      .actual_effect_properties
      .as_ref()
      .and_then(|effects| effects.glow.as_ref())
      && let Some(paint) = glow
        .color
        .as_ref()
        .and_then(|color| display_paint_for_slide(import, slide, color, None))
      && let Some(image) = glow_image_item(
        glow,
        effect_frame,
        &shape_path,
        shape_fill.is_some() || has_fill_image || has_gradient_path || fill_overlay.is_some(),
        common_stroke.as_ref(),
        paint.color,
        paint.opacity,
      )
    {
      legacy_behind_effects.push(PageItem::Image(image));
    }
    // CT_EffectList fixes glow before outerShdw. Keeping that order here is
    // observable where their translucent rasters overlap.
    if let Some(image) = outer_shadow {
      legacy_behind_effects.push(PageItem::Image(image));
    }
  }

  finish_shape_effects(
    items,
    shape_content_start,
    (fill_overlay, inner_shadow, soft_edge_mask),
    reflection,
    legacy_behind_effects,
  );
  None
}

fn append_picture_foreground(
  items: &mut Vec<PageItem>,
  picture_foreground: &mut Vec<PageItem>,
  shape: &Shape,
  frame: TextFrame,
  stroke: Option<&common::Stroke<'static>>,
) {
  if picture_foreground.is_empty() {
    return;
  }
  items.append(picture_foreground);
  let Some(stroke) = stroke else {
    return;
  };
  let Some(paths) = shape_drawing_paths(shape, frame) else {
    return;
  };
  for path in paths.into_iter().filter(|path| path.stroke) {
    let closed = path
      .commands
      .iter()
      .any(|command| matches!(command, common::PathCommand::Close));
    let mut outline = common::PathItem {
      bounds: transformed_shape_bounds(frame, shape),
      points: Vec::new(),
      commands: path.commands,
      closed,
      fill: common::Fill::None,
      stroke: Some(stroke.clone()),
    };
    if shape.scene3d.is_none() || shape.shape3d.is_none() {
      common::drawingml_stroke::place_picture_outline(&mut outline);
    }
    items.push(PageItem::Path(outline));
  }
}

#[derive(Clone, Copy)]
enum ShapeEffectSource<'a> {
  List(&'a a::EffectList),
  Dag(&'a a::EffectDag),
  Table(&'a a::TablePropertiesChoice2),
  Resolved(&'a common::drawingml_image_effects::ImageEffectContainer),
}

#[derive(Clone, Copy)]
struct ShapeEffectRasterContext<'a> {
  resources: ShapeEffectResources<'a>,
  fixed_output: PptxFixedOutputProfile,
  source: Option<ShapeEffectSource<'a>>,
  placeholder: Option<&'a Color>,
  scene3d: Option<&'a a::Scene3DType>,
  shape3d: Option<&'a a::Shape3DType>,
  bounds: common::Rect,
  rotation_degrees: f32,
  camera_shape_rotation_degrees: f32,
  // Source alpha before quantization is available for ordinary authored shapes.
  outlined_opaque_fill: Option<bool>,
  flat_shadow_clip: Option<common::Rect>,
  children_source: bool,
  picture_path: Option<&'a [common::PathCommand]>,
}

#[derive(Clone, Copy)]
enum ShapeEffectResources<'a> {
  Slide {
    import: &'a PowerPointImport,
    slide: &'a SlidePersist,
  },
  Page {
    size: super::slide::SlideSize,
    target: DrawingmlFixedOutputTarget,
    extrusion: Option<common::drawingml_3d::Static3dColor>,
    contour: Option<common::drawingml_3d::Static3dColor>,
  },
}

impl<'a> ShapeEffectRasterContext<'a> {
  fn color_resolver(self) -> Option<PptxImageEffectColorResolver<'a>> {
    let ShapeEffectResources::Slide { import, slide } = self.resources else {
      return None;
    };
    Some(PptxImageEffectColorResolver {
      import,
      slide: Some(slide),
      chart_resource: None,
      placeholder_color: self.placeholder,
    })
  }

  fn page_size(self) -> super::slide::SlideSize {
    match self.resources {
      ShapeEffectResources::Slide { slide, .. } => slide.size,
      ShapeEffectResources::Page { size, .. } => size,
    }
  }

  fn worksheet_clip(self) -> Option<common::Rect> {
    if let ShapeEffectResources::Page {
      target: DrawingmlFixedOutputTarget::Worksheet { clip, .. },
      ..
    } = self.resources
    {
      Some(clip)
    } else {
      None
    }
  }

  fn worksheet_bevel_geometry(self) -> Option<(common::Rect, f32, Option<KurboRect>)> {
    if let ShapeEffectResources::Page {
      target:
        DrawingmlFixedOutputTarget::Worksheet {
          clip,
          zoom,
          text_ink,
        },
      ..
    } = self.resources
    {
      Some((clip, zoom, text_ink))
    } else {
      None
    }
  }

  fn page_clip(self) -> common::Rect {
    self.worksheet_clip().unwrap_or_else(|| {
      let size = self.page_size();
      common_rect(0.0, 0.0, size.width_pt, size.height_pt)
    })
  }
}

type ShapeEffectOverlays = (
  Option<(common::BlendMode, Vec<PageItem>)>,
  Option<ImageItem>,
  Option<ImageItem>,
);

#[derive(Clone, Copy, Debug)]
struct PowerPointStatic3dRasterTarget {
  surface_bounds: common::Rect,
  display_bounds: common::Rect,
  printer_size: [i64; 2],
  /// Small scenes can render at printer density before fixed-output reduction.
  compact_output_size: Option<[u32; 2]>,
  model_density: Option<f32>,
  /// Final page-to-image transform, also used by the flat effect plane.
  page_mapping: common::drawingml_shape_raster::PageToRasterMapping,
  /// Paint, alpha and effect-source coordinates, with pixel-edge origins.
  mapping: common::drawingml_shape_raster::PageToRasterMapping,
  /// Physical mesh coordinates, with Direct3D 9 integer-pixel centers.
  geometry_mapping: common::drawingml_shape_raster::PageToRasterMapping,
}

impl PowerPointStatic3dRasterTarget {
  fn mesh_tiles(&self) -> Option<common::drawingml_3d::PictureTileGrid> {
    common::drawingml_3d::PictureTileGrid::powerpoint_mesh(
      self.printer_size,
      [self.mapping.width_px, self.mapping.height_px],
    )
  }

  fn with_fixed_output_matrix(
    mut self,
    profile: PptxFixedOutputProfile,
    slide_height: f32,
    keep_full_extent: bool,
  ) -> Self {
    let dpi = profile.raster_dpi;
    if dpi != units::OFFICE_FIXED_OUTPUT_RASTER_DPI && dpi != units::CSS_PIXELS_PER_INCH {
      return self;
    }
    // An ordinary tile ends half an allocated sample inside the printer
    // rectangle. The compact scene already carries its half printer dot.
    let display = if keep_full_extent {
      let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
      common_rect(
        self.display_bounds.origin.x.0,
        self.display_bounds.origin.y.0,
        self.printer_size[0] as f32 * dot,
        self.printer_size[1] as f32 * dot,
      )
    } else if self.compact_output_size.is_some() {
      self.display_bounds
    } else {
      powerpoint_sampled_image_bounds(
        self.display_bounds,
        self.mapping.width_px,
        self.mapping.height_px,
        profile.pixels_per_point(),
      )
    };
    let page_height = units::quantize_points_to_office_print_grid(slide_height);
    let [x, y, width, height] = units::office_image_matrix_bounds(
      page_height,
      display.origin.x.0,
      page_height - display.origin.y.0 - display.size.height.0,
      display.size.width.0,
      display.size.height.0,
    );
    self.display_bounds = common_rect(x, y, width, height);
    self
  }

  fn render_density(self, output_density: f32) -> f32 {
    if let Some(density) = self.model_density {
      return density;
    }
    if self.compact_output_size.is_some() {
      units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH
    } else {
      output_density
    }
  }

  /// Stretch the projected model onto the allocated bitmap after the camera
  /// has transformed its uniformly scaled physical coordinates.
  fn project_uniform_model(
    &self,
    camera: common::drawingml_3d::Static3dProjection,
    center: common::Point,
    density: f32,
    shift: (f32, f32),
  ) -> common::drawingml_3d::Static3dProjection {
    let sx = self.mapping.scale_x;
    let sy = self.mapping.scale_y;
    let cx = center.x.0 - self.surface_bounds.origin.x.0;
    let cy = center.y.0 - self.surface_bounds.origin.y.0;
    camera
      .with_viewport_scale(sx / density, sy / density)
      .with_viewport_translation_px(
        cx * (sx - density) + shift.0 * sx,
        cy * (sy - density) + shift.1 * sy,
      )
  }

  fn with_uniform_model(
    mut self,
    camera: common::drawingml_3d::Static3dProjection,
    frame: common::Rect,
    output_density: f32,
    shift: (f32, f32),
  ) -> (Self, common::drawingml_3d::Static3dProjection) {
    let density = self.render_density(output_density);
    let origin = self.surface_bounds.origin;
    let center = common_point(
      frame.origin.x.0 + frame.size.width.0 * 0.5,
      frame.origin.y.0 + frame.size.height.0 * 0.5,
    );
    let projection = self.project_uniform_model(camera, center, density, shift);
    self.mapping.scale_x = density;
    self.mapping.scale_y = density;
    self.mapping.translate_x = -origin.x.0 * density;
    self.mapping.translate_y = -origin.y.0 * density;
    self.geometry_mapping = self.mapping;
    (self, projection)
  }
}

#[derive(Clone, Copy)]
enum PowerPoint3dViewport {
  PrinterAligned,
  Shape,
  FrontalShape,
  FrontalPlane,
  Picture,
}

#[derive(Clone, Copy)]
enum PowerPoint3dRasterGrid {
  Worksheet(common::Point),
  Printer,
  Subpixel,
  FrontalShape,
  FrontalPlane,
}

enum ProjectedVectorSurface {
  Outline(Vec<common::PathCommand>),
  Solid(RgbColor),
}

impl PowerPoint3dViewport {
  fn target(
    self,
    source: common::Rect,
    effects: Option<&common::drawingml_image_effects::ImageEffectContainer>,
    density: f32,
  ) -> Option<PowerPointStatic3dRasterTarget> {
    if source.size.width.0 <= 0.0 || source.size.height.0 <= 0.0 {
      return None;
    }
    let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
    // The shape and picture cameras enclose the continuous paint and its
    // backdrop with two printer dots on each side. A translated shape has
    // the same mesh coverage even when its PDF placement gains a printer dot.
    let mut left = source.origin.x.0 - 2.0 * dot;
    let mut top = source.origin.y.0 - 2.0 * dot;
    let mut right = source.origin.x.0 + source.size.width.0 + 2.0 * dot;
    let mut bottom = source.origin.y.0 + source.size.height.0 + 2.0 * dot;
    if let Some(effects) = effects.filter(|e| !e.effects.is_empty()) {
      let backdrop = common::drawingml_image_effects::unchanged_foreground_backdrop(effects)?;
      let shadow = common::drawingml_image_effects::simple_outer_shadow_translation(&backdrop)?;
      let points = units::POINTS_PER_CSS_PIXEL;
      left += ((shadow.offset_x_px - shadow.blur_radius_px) * points).min(0.0);
      top += ((shadow.offset_y_px - shadow.blur_radius_px) * points).min(0.0);
      right += ((shadow.offset_x_px + shadow.blur_radius_px) * points).max(0.0);
      bottom += ((shadow.offset_y_px + shadow.blur_radius_px) * points).max(0.0);
    }
    let printer = match self {
      Self::Picture => [
        (left / dot).floor(),
        (top / dot).floor(),
        (right / dot).ceil(),
        (bottom / dot).ceil(),
      ]
      .map(|n| n * dot),
      // PowerPoint takes the inner printer edges of a three-dot guard around
      // vector scenes. Preserve the boundary rule at exact printer coordinates.
      Self::PrinterAligned | Self::Shape | Self::FrontalShape | Self::FrontalPlane => [
        powerpoint_printer_edge(left - dot, f64::ceil),
        powerpoint_printer_edge(top - dot, f64::ceil),
        powerpoint_printer_edge(right + dot, f64::floor),
        powerpoint_printer_edge(bottom + dot, f64::floor),
      ],
    };
    let [l, t, r, b] = match self {
      Self::PrinterAligned => printer,
      Self::Shape | Self::FrontalShape | Self::FrontalPlane | Self::Picture => {
        [left, top, right, bottom]
      }
    };
    powerpoint_3d_target_from_window(
      common_rect(l, t, r - l, b - t),
      printer,
      density,
      match self {
        Self::Shape | Self::Picture => PowerPoint3dRasterGrid::Subpixel,
        Self::FrontalShape => PowerPoint3dRasterGrid::FrontalShape,
        Self::FrontalPlane => PowerPoint3dRasterGrid::FrontalPlane,
        Self::PrinterAligned => PowerPoint3dRasterGrid::Printer,
      },
    )
  }
}

/// A picture camera fits its source-plane effects before projection.
fn picture_camera_paint_bounds(
  bounds: common::Rect,
  effects: &common::drawingml_image_effects::ImageEffectContainer,
) -> Option<common::Rect> {
  if effects.effects.is_empty() || effects.is_identity() {
    return Some(bounds);
  }
  let backdrop = common::drawingml_image_effects::unchanged_foreground_backdrop(effects)?;
  if !matches!(backdrop.effects.as_slice(), [ImageEffect::Glow { .. }])
    && common::drawingml_image_effects::simple_outer_shadow_translation(&backdrop).is_none()
  {
    return None;
  }
  let window = common::drawingml_image_effects::container_output_bounds(
    effects,
    bounds.size.width.0,
    bounds.size.height.0,
  )?;
  Some(common_rect(
    bounds.origin.x.0 + window.left_pt,
    bounds.origin.y.0 + window.top_pt,
    window.right_pt - window.left_pt,
    window.bottom_pt - window.top_pt,
  ))
}

#[derive(Clone, Copy)]
enum ProjectedSolidSource {
  Shape(f32),
  FrontalLine(f32),
  SlidePicture,
  Worksheet {
    clip: common::Rect,
    shift: (f32, f32),
  },
}

fn project_paint_bounds(
  frame: common::Rect,
  paint: common::Rect,
  camera: common::drawingml_3d::Static3dProjection,
  shape: &a::Shape3DType,
) -> kurbo::Rect {
  let l = paint.origin.x.0 - frame.origin.x.0;
  let t = paint.origin.y.0 - frame.origin.y.0;
  let bounds = common::drawingml_3d::projected_region_output_bounds(
    camera,
    shape,
    frame.size.width.0,
    frame.size.height.0,
    common::drawingml_3d::Static3dOutputBounds {
      left_pt: l,
      top_pt: t,
      right_pt: l + paint.size.width.0,
      bottom_pt: t + paint.size.height.0,
    },
  );
  kurbo::Rect::new(
    f64::from(frame.origin.x.0 + bounds.left_pt),
    f64::from(frame.origin.y.0 + bounds.top_pt),
    f64::from(frame.origin.x.0 + bounds.right_pt),
    f64::from(frame.origin.y.0 + bounds.bottom_pt),
  )
}

/// A projected solid keeps its physical mesh and its bitmap allocation in
/// different coordinate systems. Enclose the projected paint on the printer,
/// project the uniformly scaled model, then stretch the result onto that grid.
fn projected_solid_target(
  frame: common::Rect,
  paint: common::Rect,
  backdrop: Option<kurbo::Rect>,
  camera: common::drawingml_3d::Static3dProjection,
  source: ProjectedSolidSource,
  shape: &a::Shape3DType,
  density: f32,
) -> Option<(
  PowerPointStatic3dRasterTarget,
  common::drawingml_3d::Static3dProjection,
)> {
  let l = paint.origin.x.0 - frame.origin.x.0;
  let t = paint.origin.y.0 - frame.origin.y.0;
  // Orient the painted primitive about its center, then place that center
  // with the shape transform. An asymmetric cloud or one-ended arrow exposes
  // the offset between this center and the logical xfrm center.
  let shift = match source {
    ProjectedSolidSource::Shape(angle) | ProjectedSolidSource::FrontalLine(angle)
      if camera.parallel =>
    {
      let x = l + 0.5 * (paint.size.width.0 - frame.size.width.0);
      let y = t + 0.5 * (paint.size.height.0 - frame.size.height.0);
      let (px, py) = common::drawingml_3d::project_local(
        camera,
        x,
        y,
        0.0,
        frame.size.width.0,
        frame.size.height.0,
      );
      let (sin, cos) = angle.to_radians().sin_cos();
      (x * cos - y * sin - px, x * sin + y * cos - py)
    }
    ProjectedSolidSource::Worksheet { shift, .. } => shift,
    _ => (0.0, 0.0),
  };
  let mut projected = project_paint_bounds(
    frame,
    paint,
    camera.with_viewport_translation_px(shift.0, shift.1),
    shape,
  );
  let guard = common::drawingml_3d::fixed_output_camera_guard_pt(camera);
  if let Some(bounds) = backdrop {
    projected = projected.union(bounds);
  }
  let worksheet_clip = match source {
    ProjectedSolidSource::Worksheet { clip, .. } => Some(clip),
    _ => None,
  };
  let target = fixed_output_camera_target(
    projected,
    guard,
    density,
    worksheet_clip,
    matches!(source, ProjectedSolidSource::FrontalLine(_)),
  )?;
  Some(target.with_uniform_model(camera, frame, density, shift))
}

fn fixed_output_camera_target(
  projected: kurbo::Rect,
  guard: f32,
  density: f32,
  worksheet_clip: Option<common::Rect>,
  frontal_line: bool,
) -> Option<PowerPointStatic3dRasterTarget> {
  let left = projected.x0 as f32 - guard;
  let top = projected.y0 as f32 - guard;
  let right = projected.x1 as f32 + guard;
  let bottom = projected.y1 as f32 + guard;
  let mut printer = [
    powerpoint_printer_edge(left, f64::floor),
    powerpoint_printer_edge(top, f64::floor),
    powerpoint_printer_edge(right, f64::ceil),
    powerpoint_printer_edge(bottom, f64::ceil),
  ];
  let (left, top, right, bottom, grid) = if let Some(clip) = worksheet_clip {
    // Cell edges and the trailing band are already on the printer grid.
    // Adding them as floats can put an exact edge just beyond its last dot.
    let x = clip.origin.x.0;
    let y = clip.origin.y.0;
    let r = x + clip.size.width.0;
    let b = y + clip.size.height.0;
    printer[0] = printer[0].max(units::quantize_points_to_office_print_grid(x));
    printer[1] = printer[1].max(units::quantize_points_to_office_print_grid(y));
    printer[2] = printer[2].min(units::quantize_points_to_office_print_grid(r));
    printer[3] = printer[3].min(units::quantize_points_to_office_print_grid(b));
    (
      left.max(x),
      top.max(y),
      right.min(r),
      bottom.min(b),
      PowerPoint3dRasterGrid::Worksheet(clip.origin),
    )
  } else {
    let grid = if frontal_line {
      PowerPoint3dRasterGrid::FrontalShape
    } else {
      PowerPoint3dRasterGrid::Subpixel
    };
    (left, top, right, bottom, grid)
  };
  powerpoint_3d_target_from_window(
    common_rect(left, top, right - left, bottom - top),
    printer,
    density,
    grid,
  )
}

// The fixed-output device resolves world edges on eighths of a pixel
// before allocating the enclosing raster.
fn powerpoint_subpixel_edge(edge: f64) -> f64 {
  (edge * 8.0).round() / 8.0
}

fn powerpoint_printer_edge(value: f32, rounding: fn(f64) -> f64) -> f32 {
  let printer_dot = f64::from(units::POINTS_PER_INCH) / f64::from(units::OFFICE_FIXED_OUTPUT_DPI);
  (rounding(f64::from(value) / printer_dot) * printer_dot) as f32
}

fn powerpoint_bitmap_overlay_target(
  bounds: common::Rect,
  page: super::slide::SlideSize,
  density: f32,
) -> Option<(
  common::Rect,
  common::Rect,
  common::drawingml_shape_raster::PageToRasterMapping,
)> {
  use common::drawingml_shape_raster::PageToRasterMapping;

  // Native flat overlays round all edges on the printer grid, add one
  // guard dot and intersect the slide before allocating the bitmap.
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let left = (powerpoint_printer_edge(bounds.origin.x.0, f64::round) - dot).max(0.0);
  let top = (powerpoint_printer_edge(bounds.origin.y.0, f64::round) - dot).max(0.0);
  let right = (powerpoint_printer_edge(bounds.origin.x.0 + bounds.size.width.0, f64::round) + dot)
    .min(page.width_pt);
  let bottom = (powerpoint_printer_edge(bounds.origin.y.0 + bounds.size.height.0, f64::round)
    + dot)
    .min(page.height_pt);
  let width = right - left;
  let height = bottom - top;
  let width_px = (width * density).round() as u32;
  let height_px = (height * density).round() as u32;
  if width_px == 0 || height_px == 0 || u64::from(width_px) * u64::from(height_px) > 16_777_216 {
    return None;
  }
  let scale_x = width_px as f32 / width;
  let scale_y = height_px as f32 / height;
  Some((
    common_rect(left, top, width, height),
    common_rect(
      left,
      top,
      super::chart::chart_bitmap_extent(f64::from(width), width_px),
      super::chart::chart_bitmap_extent(f64::from(height), height_px),
    ),
    PageToRasterMapping {
      width_px,
      height_px,
      scale_x,
      scale_y,
      translate_x: -left * scale_x,
      translate_y: -top * scale_y,
      text_hinting: None,
    },
  ))
}

fn powerpoint_texture_overlay(
  items: &[PageItem],
  context: ShapeEffectRasterContext<'_>,
  effect: &ImageEffect,
) -> Option<PageItem> {
  let [PageItem::Path(path)] = items else {
    return None;
  };
  let (_, bounds, mapping) = powerpoint_bitmap_overlay_target(
    context.bounds,
    context.page_size(),
    context.fixed_output.pixels_per_point(),
  )?;
  let image = common::drawingml_shape_raster::rasterize_powerpoint_texture_overlay(
    path,
    context.bounds,
    effect,
    mapping,
  )?;
  shape_effect_image(
    &image,
    bounds,
    Vec::new(),
    common::POWERPOINT_SHAPE_OVERLAY_BITMAP_CONTENT_TYPE,
  )
}

fn powerpoint_3d_target_from_window(
  surface_bounds: common::Rect,
  [left, top, right, bottom]: [f32; 4],
  pixels_per_point: f32,
  grid: PowerPoint3dRasterGrid,
) -> Option<PowerPointStatic3dRasterTarget> {
  let printer_dot = f64::from(units::POINTS_PER_INCH) / f64::from(units::OFFICE_FIXED_OUTPUT_DPI);
  let scale = f64::from(pixels_per_point);
  if !scale.is_finite() || scale <= 0.0 || right <= left || bottom <= top {
    return None;
  }
  // Allocate the two world edges, not ceil(width*dpi). Translating an
  // otherwise identical shape can add or remove a destination sample.
  // Both devices use integral DPI. Keep a printer edge which also falls on
  // an output pixel exact through floor/ceil (e.g. 119.16 pt is pixel 331
  // at 200 DPI), including for negative page coordinates.
  let dpi = (scale * f64::from(units::POINTS_PER_INCH)).round();
  let dots = |pt: f32| (f64::from(pt) / printer_dot).round();
  let device_edge = |pt: f32, origin: f32| {
    let edge = (dots(pt) - dots(origin)) * dpi / f64::from(units::OFFICE_FIXED_OUTPUT_DPI);
    match grid {
      PowerPoint3dRasterGrid::Worksheet(_) | PowerPoint3dRasterGrid::Printer => edge,
      PowerPoint3dRasterGrid::Subpixel
      | PowerPoint3dRasterGrid::FrontalShape
      | PowerPoint3dRasterGrid::FrontalPlane => powerpoint_subpixel_edge(edge),
    }
  };
  let origin = match grid {
    PowerPoint3dRasterGrid::Worksheet(origin) => origin,
    _ => common_point(0.0, 0.0),
  };
  let mut width = device_edge(right, origin.x.0).ceil() - device_edge(left, origin.x.0).floor();
  let mut height = device_edge(bottom, origin.y.0).ceil() - device_edge(top, origin.y.0).floor();
  let printer_size = [dots(right) - dots(left), dots(bottom) - dots(top)];
  let compact = width.min(height) < 50.0
    && match grid {
      PowerPoint3dRasterGrid::FrontalShape => dpi == f64::from(units::CSS_PIXELS_PER_INCH),
      PowerPoint3dRasterGrid::FrontalPlane => {
        dpi == f64::from(units::CSS_PIXELS_PER_INCH)
          || dpi == f64::from(units::OFFICE_FIXED_OUTPUT_RASTER_DPI)
      }
      _ => false,
    };
  let (inset, compact_output_size) = if compact {
    // GFX realizes the half-dot printer rectangle first, then reduces it
    // to whole output samples. Print contours cross this branch at 50 pixels.
    let output = printer_size.map(|dots| {
      ((dots - 0.5) * dpi / f64::from(units::OFFICE_FIXED_OUTPUT_DPI))
        .floor()
        .max(1.0) as u32
    });
    [width, height] = printer_size;
    ((printer_dot * 0.5) as f32, Some(output))
  } else if matches!(grid, PowerPoint3dRasterGrid::Worksheet(_)) {
    (0.0, None)
  } else {
    (0.5 / pixels_per_point, None)
  };
  if !width.is_finite()
    || !height.is_finite()
    || width < 1.0
    || height < 1.0
    || width * height > 16_777_216.0
  {
    return None;
  }
  let display_bounds = crate::model::common_rect(
    left,
    top,
    (right - left - inset).max(inset),
    (bottom - top - inset).max(inset),
  );
  let scale_x = width as f32 / surface_bounds.size.width.0;
  let scale_y = height as f32 / surface_bounds.size.height.0;
  let mapping = common::drawingml_shape_raster::PageToRasterMapping {
    width_px: width as u32,
    height_px: height as u32,
    scale_x,
    scale_y,
    translate_x: -surface_bounds.origin.x.0 * scale_x,
    translate_y: -surface_bounds.origin.y.0 * scale_y,
    text_hinting: None,
  };
  Some(PowerPointStatic3dRasterTarget {
    surface_bounds,
    display_bounds,
    compact_output_size,
    model_density: None,
    printer_size: printer_size.map(|dots| dots as i64),
    page_mapping: mapping,
    mapping,
    // As in Static3dTextGeometry::from_page_path_for_direct3d9, physical
    // vertices address integer pixel centers. The paint/alpha raster keeps
    // its independent half-integer centers; never move that mask with them.
    geometry_mapping: common::drawingml_shape_raster::PageToRasterMapping {
      translate_x: mapping.translate_x - 0.5,
      translate_y: mapping.translate_y - 0.5,
      ..mapping
    },
  })
}

fn shape_fill_is_opaque(
  import: &PowerPointImport,
  slide: &SlidePersist,
  fill: &FillProperties,
) -> bool {
  // Test the authored alpha before conversion to an eight-bit PDF color.
  // Even 99.999% opacity disables the outline exclusion in PowerPoint.
  let opaque = |color: &Color| {
    display_paint_for_slide(import, slide, color, fill.placeholder_color.as_ref())
      .is_some_and(|paint| paint.opacity == 1.0)
  };
  match &fill.kind {
    FillKind::Solid(Some(color)) => opaque(color),
    FillKind::Gradient(gradient) => gradient.gradient_stop_list.as_ref().is_some_and(|list| {
      !list.gradient_stop.is_empty()
        && list.gradient_stop.iter().all(|stop| {
          stop
            .gradient_stop_choice
            .as_ref()
            .and_then(Color::from_gradient_stop_choice)
            .is_some_and(|color| opaque(&color))
        })
    }),
    _ => false,
  }
}

fn append_archival_shape_effects(
  items: &mut Vec<PageItem>,
  start: usize,
  context: ShapeEffectRasterContext<'_>,
  contour: &[common::PathCommand],
) -> bool {
  let Some(ShapeEffectSource::List(list)) = context.source else {
    return false;
  };
  if !context.fixed_output.forbids_transparency
    || context.scene3d.is_some()
    || context.shape3d.is_some()
    || list.preset_shadow.is_some()
    || list.fill_overlay.is_some()
  {
    return false;
  }
  let backdrops = usize::from(list.glow.is_some()) + usize::from(list.outer_shadow.is_some());
  if backdrops == 0 && list.inner_shadow.is_none() && list.reflection.is_none() {
    return false;
  }
  // Inner shadow paints another fill before the source outline. Blur then
  // consumes that complete foreground. Reflection contributes no archival paint.
  let mut foreground = if list.blur.is_some() {
    // Keep the source for the general effect renderer if this blur cannot be sampled.
    items[start..].to_vec()
  } else {
    items.split_off(start)
  };
  if list.inner_shadow.is_some() {
    let fill = foreground
      .iter()
      .filter_map(|item| {
        let mut copy = effect_copy_item(item)?;
        match &mut copy {
          PageItem::Path(path) if !matches!(path.fill, common::Fill::None) => path.stroke = None,
          PageItem::Rect(rect) if rect.fill_color.is_some() => rect.stroke = None,
          PageItem::Image(_) => {}
          _ => return None,
        }
        Some(copy)
      })
      .collect::<Vec<_>>();
    foreground.splice(..0, fill);
  }
  if let Some(blur) = &list.blur {
    let blur_only = a::EffectList {
      blur: Some(blur.clone()),
      ..Default::default()
    };
    if !finish_shape_effect_raster(
      &mut foreground,
      0,
      ShapeEffectRasterContext {
        source: Some(ShapeEffectSource::List(&blur_only)),
        ..context
      },
    ) {
      return false;
    }
    items.truncate(start);
  }
  let clip = (backdrops != 0
    && context.outlined_opaque_fill == Some(true)
    && list.blur.is_none()
    && list.soft_edge.is_none()
    && !contour.is_empty())
  .then(|| {
    let page = context.page_size();
    let mut commands = common::drawingml_geometry::rectangle_path_commands(common_rect(
      0.0,
      0.0,
      page.width_pt,
      page.height_pt,
    ));
    commands.extend_from_slice(contour);
    common::GroupClip::EvenOddPath(commands.into())
  });
  // ECMA-376 §20.1.8.26 applies shadow to both the foreground and its glow.
  // Each archival stage replays its input, giving 1, 2, or 4 source paints.
  for _ in 1..(1 << backdrops) {
    let copy = effect_copy_items(&foreground);
    if let Some(clip) = &clip {
      items.push(PageItem::Group {
        mask: None,
        clip: Some(clip.clone()),
        transform: None,
        blend_mode: common::BlendMode::Normal,
        opacity: 1.0,
        items: copy,
      });
    } else {
      items.extend(copy);
    }
  }
  items.extend(foreground);
  true
}

fn finish_shape_effects(
  items: &mut Vec<PageItem>,
  content_start: usize,
  overlays: ShapeEffectOverlays,
  reflection: Option<(ImageItem, common::Transform)>,
  legacy_behind_effects: Vec<PageItem>,
) {
  let (fill_overlay, inner_shadow, soft_edge_mask) = overlays;
  let behind_count = legacy_behind_effects.len();
  items.splice(content_start..content_start, legacy_behind_effects);
  let content_start = content_start + behind_count;
  let has_fill_overlay = fill_overlay.is_some();
  if let Some((blend_mode, overlay_items)) = fill_overlay {
    items.push(PageItem::Group {
      mask: None,
      clip: None,
      transform: None,
      blend_mode,
      opacity: 1.0,
      items: overlay_items,
    });
  }
  if let Some(inner_shadow) = inner_shadow {
    items.push(PageItem::Image(inner_shadow));
  }
  if items.len() <= content_start {
    return;
  }
  let mut content = items.drain(content_start..).collect::<Vec<_>>();
  if soft_edge_mask.is_some() || has_fill_overlay {
    content = vec![PageItem::Group {
      mask: soft_edge_mask,
      clip: None,
      transform: None,
      blend_mode: common::BlendMode::Normal,
      opacity: 1.0,
      items: content,
    }];
  }
  if let Some((mask, transform)) = reflection {
    let reflected_items = effect_copy_items(&content);
    if !reflected_items.is_empty() {
      items.push(PageItem::Group {
        mask: Some(mask),
        clip: None,
        transform: Some(transform),
        blend_mode: common::BlendMode::Normal,
        opacity: 1.0,
        items: reflected_items,
      });
    }
  }
  items.extend(content);
}

fn finish_shape_effect_raster(
  items: &mut Vec<PageItem>,
  content_start: usize,
  context: ShapeEffectRasterContext<'_>,
) -> bool {
  finish_shape_effect_raster_with_projection(items, content_start, context, None)
}

fn resolved_shape_effects(
  context: ShapeEffectRasterContext<'_>,
  resolver: Option<&PptxImageEffectColorResolver<'_>>,
) -> common::drawingml_image_effects::ImageEffectContainer {
  let mut effects = match (context.source, resolver) {
    (Some(ShapeEffectSource::Resolved(effects)), _) => effects.clone(),
    (Some(ShapeEffectSource::List(list)), Some(resolver)) => {
      common::drawingml_image_effects::from_effect_list(list, None, resolver)
    }
    (Some(ShapeEffectSource::Dag(dag)), Some(resolver)) => {
      common::drawingml_image_effects::from_effect_dag(dag, None, resolver)
    }
    (Some(ShapeEffectSource::Table(effect)), Some(resolver)) => match effect {
      a::TablePropertiesChoice2::EffectList(list) => {
        common::drawingml_image_effects::from_effect_list(list, None, resolver)
      }
      a::TablePropertiesChoice2::EffectDag(dag) => {
        common::drawingml_image_effects::from_effect_dag(dag, None, resolver)
      }
    },
    _ => common::drawingml_image_effects::ImageEffectContainer {
      kind: common::drawingml_image_effects::ImageEffectContainerKind::Sibling,
      effects: Vec::new(),
    },
  };
  if context.fixed_output.forbids_transparency {
    apply_powerpoint_archival_effects(
      &mut effects,
      context.scene3d.is_none() && context.shape3d.is_none(),
    );
  }
  effects
}

fn finish_shape_effect_raster_with_projection(
  items: &mut Vec<PageItem>,
  content_start: usize,
  context: ShapeEffectRasterContext<'_>,
  member_projection: Option<diagram_scene::MemberProjection>,
) -> bool {
  render_shape_effect_raster(
    items,
    content_start,
    context,
    member_projection,
    None,
    &[],
    &mut ShapeEffectText::default(),
  )
}

#[derive(Clone, Copy)]
pub(crate) enum DrawingmlFixedOutputTarget {
  Worksheet {
    clip: common::Rect,
    zoom: f32,
    text_ink: Option<KurboRect>,
  },
  PresentationChart,
}

pub(crate) struct DrawingmlFixedOutputShape<'a> {
  pub(crate) size: common::Size,
  pub(crate) target: DrawingmlFixedOutputTarget,
  pub(crate) bounds: common::Rect,
  pub(crate) raster_dpi: u32,
  pub(crate) rotation_degrees: f32,
  pub(crate) camera_shape_rotation_degrees: f32,
  pub(crate) picture_path: Option<&'a [common::PathCommand]>,
  pub(crate) scene: Option<(&'a a::Scene3DType, &'a a::Shape3DType)>,
  pub(crate) effects: &'a common::drawingml_image_effects::ImageEffectContainer,
  pub(crate) extrusion: Option<common::drawingml_3d::Static3dColor>,
  pub(crate) contour: Option<common::drawingml_3d::Static3dColor>,
}

pub(crate) fn render_drawingml_fixed_output_shape(
  items: &mut Vec<PageItem>,
  content_start: usize,
  shape: DrawingmlFixedOutputShape<'_>,
) -> bool {
  let context = ShapeEffectRasterContext {
    resources: ShapeEffectResources::Page {
      size: super::slide::SlideSize {
        width_pt: shape.size.width.0,
        height_pt: shape.size.height.0,
      },
      target: shape.target,
      extrusion: shape.extrusion,
      contour: shape.contour,
    },
    fixed_output: PptxFixedOutputProfile {
      raster_dpi: shape.raster_dpi as f32,
      forbids_transparency: false,
    },
    source: (!shape.effects.effects.is_empty())
      .then_some(ShapeEffectSource::Resolved(shape.effects)),
    scene3d: shape.scene.map(|(scene, _)| scene),
    shape3d: shape.scene.map(|(_, solid)| solid),
    bounds: shape.bounds,
    rotation_degrees: shape.rotation_degrees,
    camera_shape_rotation_degrees: shape.camera_shape_rotation_degrees,
    placeholder: None,
    outlined_opaque_fill: None,
    flat_shadow_clip: None,
    children_source: false,
    picture_path: shape.picture_path,
  };
  finish_shape_effect_raster_with_projection(items, content_start, context, None)
}

fn render_shape_effect_raster(
  items: &mut Vec<PageItem>,
  content_start: usize,
  context: ShapeEffectRasterContext<'_>,
  member_projection: Option<diagram_scene::MemberProjection>,
  cache: Option<&LeafEffectCache>,
  path_extrusions: &[bool],
  label: &mut ShapeEffectText<'_>,
) -> bool {
  let default_shape = a::Shape3DType::default();
  let leaf_scene = context.scene3d.filter(|_| {
    !context.children_source
      && member_projection.is_none()
      && !matches!(context.source, Some(ShapeEffectSource::Dag(_)))
  });
  let context = ShapeEffectRasterContext {
    shape3d: if !path_extrusions.is_empty() && !path_extrusions.iter().any(|allowed| *allowed) {
      Some(&default_shape)
    } else {
      context.shape3d.or_else(|| {
        leaf_scene
          .and_then(|scene| scene.backdrop.as_ref())
          .map(|_| &default_shape)
      })
    },
    ..context
  };
  if items.len() <= content_start {
    return false;
  }
  let fixed_effect_list = match context.source {
    Some(
      ShapeEffectSource::List(_)
      | ShapeEffectSource::Table(a::TablePropertiesChoice2::EffectList(_)),
    ) => true,
    Some(ShapeEffectSource::Resolved(effects)) => {
      effects.kind == common::drawingml_image_effects::ImageEffectContainerKind::Sibling
    }
    _ => false,
  };
  let flat_leaf_effect_list = fixed_effect_list
    && !context.children_source
    && context.scene3d.is_none()
    && context.shape3d.is_none();
  let resolver = context.color_resolver();
  let mut effects = resolved_shape_effects(context, resolver.as_ref());
  if context.fixed_output.forbids_transparency
    && context.scene3d.is_none()
    && context.shape3d.is_none()
    && effects.is_identity()
  {
    // Keep the original clip, samples, text and tags for an unchanged source.
    return true;
  }
  // A camera on a flat surface preserves the soft edge. A bevel with
  // nonzero height, extrusion, contour or wireframe replaces the 2D edge.
  if context.scene3d.is_some()
    && context
      .shape3d
      .is_some_and(common::drawingml_3d::shape_has_physical_surface)
  {
    common::drawingml_image_effects::suppress_soft_edge(&mut effects);
  }
  if effects.effects.is_empty() && (context.scene3d.is_none() || context.shape3d.is_none()) {
    return false;
  }
  if flat_leaf_effect_list
    && let Some(image) = shape_backdrop::BackdropLayer::flat_reflection(
      &items[content_start..],
      &label.items,
      context,
      &effects,
    )
  {
    items.insert(content_start, image);
    return true;
  }
  let extrusion_color = context
    .shape3d
    .and_then(|shape| shape.extrusion_color.as_deref())
    .and_then(|color| color.extrusion_color_choice.as_ref())
    .and_then(Color::from_extrusion_color_choice)
    .and_then(|color| resolver.as_ref()?.resolve(Some(color)))
    .map(|color| common::drawingml_3d::Static3dColor {
      color: color.color,
      alpha: color.alpha,
    });
  let contour_color = context
    .shape3d
    .and_then(|shape| shape.contour_color.as_deref())
    .and_then(|color| color.contour_color_choice.as_ref())
    .and_then(Color::from_contour_color_choice)
    .and_then(|color| resolver.as_ref()?.resolve(Some(color)))
    .map(|color| common::drawingml_3d::Static3dColor {
      color: color.color,
      alpha: color.alpha,
    });
  let (extrusion_color, contour_color) = match context.resources {
    ShapeEffectResources::Page {
      extrusion, contour, ..
    } => (extrusion, contour),
    ShapeEffectResources::Slide { .. } => (extrusion_color, contour_color),
  };
  let cache_key = cache.and_then(|_| {
    shape_effect_cache::LeafEffectKey::new(
      &items[content_start..],
      context,
      &effects,
      extrusion_color,
      contour_color,
      label,
    )
  });
  if let (Some(cache), Some(key)) = (cache, &cache_key)
    && cache.restore(key, items, content_start, &mut label.front_shadow_painted)
  {
    return true;
  }
  if flat_leaf_effect_list
    && render_double_preset_shadow(items, content_start, context, &effects, label)
  {
    if let (Some(cache), Some(key)) = (cache, cache_key) {
      cache.store(key, &items[content_start..], label.front_shadow_painted);
    }
    return true;
  }
  if flat_leaf_effect_list
    && let Some(effect) = common::drawingml_image_effects::standalone_shape_effect(&effects)
    && let Some(image) = match effect {
      ImageEffect::SoftEdge(radius) if *radius > 0.0 => {
        shape_backdrop::flat_soft_edge(&items[content_start..], context, *radius)
      }
      ImageEffect::FillOverlay { .. } => {
        powerpoint_texture_overlay(&items[content_start..], context, effect)
      }
      _ => None,
    }
  {
    items.truncate(content_start);
    items.push(image);
    if let (Some(cache), Some(key)) = (cache, cache_key) {
      cache.store(key, &items[content_start..], false);
    }
    return true;
  }
  common::drawingml_image_effects::rotate_container_with_shape(
    &mut effects,
    context.rotation_degrees,
  );
  let simple_glow =
    simple_shape_glow(&effects).filter(|_| context.scene3d.is_none() && context.shape3d.is_none());
  let mut behind_effects = fixed_effect_list
    .then(|| shape_behind_effects(&effects))
    .flatten()
    .filter(|_| context.scene3d.is_none() && context.shape3d.is_none());
  let simple_shadow_pixels_per_point = behind_effects
    .as_ref()
    .and_then(common::drawingml_image_effects::simple_outer_shadow_translation)
    .map(|shadow| {
      context
        .fixed_output
        .simple_shape_shadow_pixels_per_point(shadow.blur_radius_px)
    });
  let simple_reflection_radius = behind_effects
    .as_ref()
    .and_then(common::drawingml_image_effects::simple_reflection_blur_radius);
  // Reflection and shadow use the same balanced Gaussian density tiers.
  // The configured Screen/Print source density must not fall back to the
  // generic preview budget just because this backdrop also retains RGB.
  let simple_backdrop_pixels_per_point = simple_shadow_pixels_per_point.or_else(|| {
    simple_reflection_radius.map(|radius| {
      context
        .fixed_output
        .simple_shape_shadow_pixels_per_point(radius)
    })
  });
  let preserve_vector_source = behind_effects.is_some();
  let mut display_items = items[content_start..]
    .iter()
    .cloned()
    .map(common_display_item)
    .collect::<Vec<_>>();
  let bitmap_overlay_clip = if context.scene3d.is_none()
    && context.shape3d.is_none()
    && !context.children_source
    && matches!(
      common::drawingml_image_effects::standalone_shape_effect(&effects),
      Some(ImageEffect::FillOverlay { .. })
    ) {
    // The original bitmap and its overlay share the shape silhouette. A
    // zero-opacity tile still receives the overlay inside this boundary.
    match display_items.as_slice() {
      [common::DisplayItem::Path(path)]
        if path.closed
          && path.stroke.is_none()
          && matches!(path.fill, common::Fill::Texture(_)) =>
      {
        Some(path.commands.clone())
      }
      [common::DisplayItem::Image(first), rest @ ..]
        if !first.clip_path.is_empty()
          && rest.iter().all(|item| {
            matches!(item, common::DisplayItem::Image(tile) if tile.clip_path == first.clip_path)
          }) =>
      {
        Some(first.clip_path.clone())
      }
      _ => None,
    }
  } else {
    None
  };
  if let Some(glow) = simple_glow.as_ref().filter(|_| !context.children_source) {
    let pen = simple_glow_pen_allowance_pt(&display_items);
    let paint = common_rect(
      context.bounds.origin.x.0 - pen,
      context.bounds.origin.y.0 - pen,
      context.bounds.size.width.0 + 2.0 * pen,
      context.bounds.size.height.0 + 2.0 * pen,
    );
    let Some((bitmap, bounds)) =
      powerpoint_glow_bitmap(&display_items, paint, context.fixed_output, glow.clone())
    else {
      return false;
    };
    let clip = simple_shape_glow_exclusion_clip_path(&display_items, bounds);
    let Some(backdrop) = shape_effect_image(&bitmap, bounds, clip, "image/png") else {
      return false;
    };
    items.insert(content_start, backdrop);
    if let (Some(cache), Some(key)) = (cache, cache_key) {
      cache.store(key, &items[content_start..], false);
    }
    return true;
  }
  let authored_camera = |scene: &a::Scene3DType| {
    member_projection
      .map(|member| member.camera)
      .unwrap_or_else(|| {
        common::drawingml_3d::camera_projection(scene, context.camera_shape_rotation_degrees)
      })
  };
  // A pure front-camera roll changes the face's outline on the page but
  // preserves the front material. Realize that turn on the painted path to
  // retain the frontal bevel and the tight printer-aligned surface.
  let identity_effects = effects.effects.is_empty() || effects.is_identity();
  let chart_surface = matches!(
    context.resources,
    ShapeEffectResources::Page {
      target: DrawingmlFixedOutputTarget::PresentationChart,
      ..
    }
  );
  let rolled_face = leaf_scene.zip(context.shape3d).and_then(|(scene, shape)| {
    if scene.backdrop.is_some() || context.picture_path.is_some() || context.rotation_degrees != 0.0
    {
      return None;
    }
    let (roll, projection) = authored_camera(scene).split_page_roll()?;
    if roll.abs() <= 1.0e-5 {
      return None;
    }
    let has_bevel = common::drawingml_3d::shape_has_bevel_height(shape);
    let bare_bevel = identity_effects && has_bevel;
    let beveled_face = has_bevel
      && shape
        .extrusion_height
        .is_none_or(|depth| depth.to_emu() == 0)
      && common::drawingml_3d::contour_width_pt(shape) == 0.0;
    let front_face_with_page_shadow = (beveled_face
      || !common::drawingml_3d::shape_has_physical_surface(shape))
      && fixed_effect_list
      && common::drawingml_image_effects::unchanged_foreground_backdrop(&effects).is_some_and(
        |backdrop| {
          matches!(
            backdrop.effects.as_slice(),
            [ImageEffect::OuterShadow {
              rotate_with_shape: false,
              ..
            }]
          ) && common::drawingml_image_effects::simple_outer_shadow_translation(&backdrop).is_some()
        },
      );
    if !bare_bevel && !front_face_with_page_shadow {
      return None;
    }
    let turn = shape_rotation_about_center(context.bounds, roll);
    let bounds = shape_solid::roll_front_face(&mut display_items, context.bounds, turn, roll)?;
    Some((bounds, projection, turn))
  });
  let camera = |scene: &a::Scene3DType| {
    rolled_face.map_or_else(|| authored_camera(scene), |(_, projection, _)| projection)
  };
  let context = ShapeEffectRasterContext {
    bounds: rolled_face.map_or(context.bounds, |(bounds, _, _)| bounds),
    ..context
  };
  // A standalone inner shadow is clipped to fill alpha. PowerPoint paints
  // the outline over this image; including the pen in the caster darkens it.
  let mut inner_shadow_layer = false;
  if fixed_effect_list
    && !context.children_source
    && context.scene3d.is_none()
    && context.shape3d.is_none()
    && let [common::DisplayItem::Path(path)] = display_items.as_mut_slice()
    && let Some(overlay) = common::drawingml_image_effects::unchanged_foreground_overlay(&effects)
  {
    if matches!(path.fill, common::Fill::None) {
      return true;
    }
    path.stroke = None;
    effects = overlay;
    inner_shadow_layer = true;
  }
  if !context.children_source
    && context.scene3d.is_some()
    && context
      .shape3d
      .is_some_and(common::drawingml_3d::shape_has_authored_depth)
  {
    let zoom = context
      .worksheet_bevel_geometry()
      .map_or(1.0, |(_, zoom, _)| zoom);
    realize_powerpoint_solid_source_strokes(&mut display_items, zoom);
  }
  if let Some((scene, shape)) = leaf_scene.zip(context.shape3d)
    && scene.backdrop.is_none()
    && context.picture_path.is_none()
    && common::drawingml_3d::shape_uses_plain_wireframe(shape)
    && (effects.effects.is_empty() || effects.is_identity())
    && (!label.project || label.items.is_empty())
    && let Some(image) =
      shape_solid::wireframe_image(&display_items, path_extrusions, context, scene, shape)
  {
    let mut overlays = Vec::new();
    collect_pptx_semantic_text_overlays(
      &items[content_start..],
      &mut overlays,
      &mut TextMetrics::new(),
    );
    items.truncate(content_start);
    items.push(image);
    items.extend(overlays);
    if let (Some(cache), Some(key)) = (cache, cache_key) {
      cache.store(key, &items[content_start..], false);
    }
    return true;
  }
  if context.picture_path.is_some()
    && !context.children_source
    && context.scene3d.is_some()
    && let Some(shape) = context.shape3d
  {
    common::drawingml_shape_raster::realize_flat_slide_picture_outline(&mut display_items, shape);
  }
  let anchor_bounds = common::drawingml_image_effects::EffectOutputBounds {
    left_pt: 0.0,
    top_pt: 0.0,
    right_pt: context.bounds.size.width.0,
    bottom_pt: context.bounds.size.height.0,
  };
  let static_3d_leaf_source =
    context.scene3d.is_some() && context.shape3d.is_some() && !context.children_source;
  // Backdrops and 3-D sources consume the complete painted primitive,
  // including its widened stroke. Clipping a centered line to the logical
  // frame before projection loses its outer half and miter tips, and changes
  // the boundary coverage used by the extruded side surfaces.
  // Its logical shape rectangle still owns alignment, scale and reflection
  // ramps. Simple glow has an independently realized fill/outset path above.
  let frontal_line_window = if static_3d_leaf_source
    && context.picture_path.is_none()
    && matches!(context.resources, ShapeEffectResources::Slide { .. })
    && leaf_scene
      .is_some_and(|scene| scene.backdrop.is_none() && is_orthographic_front_plane(scene))
    && identity_effects
  {
    powerpoint_line_surface_bounds(&display_items, context.bounds).map(|bounds| {
      common_rect(
        context.bounds.origin.x.0 + bounds.left_pt,
        context.bounds.origin.y.0 + bounds.top_pt,
        bounds.right_pt - bounds.left_pt,
        bounds.bottom_pt - bounds.top_pt,
      )
    })
  } else {
    None
  };
  let connector_window = frontal_line_window.or_else(|| {
    if static_3d_leaf_source && let [common::DisplayItem::Path(path)] = display_items.as_slice() {
      common::drawingml_stroke::slide_connector_camera_bounds(path, Affine::IDENTITY)
    } else {
      None
    }
  });
  let beveled = context
    .shape3d
    .is_some_and(common::drawingml_3d::shape_has_bevel_height);
  let flat_shape = static_3d_leaf_source
    && context.picture_path.is_none()
    && !path_extrusions.is_empty()
    && context
      .shape3d
      .is_some_and(|surface| !common::drawingml_3d::shape_has_physical_surface(surface))
    && context
      .scene3d
      .is_some_and(|scene| scene.backdrop.is_none());
  let compound_face = if static_3d_leaf_source
    && (flat_shape
      || connector_window.is_some()
      || context
        .shape3d
        .is_some_and(common::drawingml_3d::shape_has_physical_surface))
  {
    shape_solid::compound_face(
      &display_items,
      if connector_window.is_some() && path_extrusions.is_empty() {
        &[true]
      } else {
        path_extrusions
      },
      beveled,
    )
  } else {
    None
  };
  if compound_face
    .as_ref()
    .is_some_and(|face| face.path.commands.is_empty())
  {
    items.truncate(content_start);
    return true;
  }
  let table_shadow_bounds = if simple_shadow_pixels_per_point.is_some()
    && matches!(context.source, Some(ShapeEffectSource::Table(_)))
  {
    table_borders::shadow_bounds(&display_items, context.bounds)
  } else {
    None
  };
  let frontal_fill_window = || {
    let [common::DisplayItem::Path(path)] = display_items.as_slice() else {
      return None;
    };
    if !static_3d_leaf_source
      || !beveled
      || !path.closed
      || path.stroke.is_some()
      || matches!(path.fill, common::Fill::None)
      || !context.scene3d.is_some_and(|scene| {
        common::drawingml_3d::projection_preserves_source_plane_coverage(camera(scene))
      })
    {
      return None;
    }
    // The front viewport encloses the painted path. Its brush and model
    // center still use the logical shape frame, including unpainted sectors.
    let path = kurbo::BezPath::from_vec(common::drawingml_stroke::path_kurbo_elements(path));
    let ink = kurbo::Shape::bounding_box(&path);
    (!ink.is_zero_area()).then(|| {
      common_rect(
        ink.x0 as f32,
        ink.y0 as f32,
        ink.width() as f32,
        ink.height() as f32,
      )
    })
  };
  let rotated_shadow_ink = || {
    if !flat_leaf_effect_list
      || context.rotation_degrees.rem_euclid(360.0) == 0.0
      || simple_shadow_pixels_per_point.is_none()
      || !matches!(
        behind_effects.as_ref()?.effects.as_slice(),
        [ImageEffect::OuterShadow {
          rotate_with_shape: false,
          ..
        }]
      )
    {
      return None;
    }
    // A page-fixed shadow samples the rotated silhouette. The local shape
    // frame still owns the brush and effect anchor.
    shape_backdrop::flat_shape_ink_bounds(&items[content_start..])
  };
  let paint_bounds = if let Some(bounds) = table_shadow_bounds {
    bounds
  } else if let Some(window) = connector_window
    .or_else(|| compound_face.as_ref().map(|face| face.path.bounds))
    .or_else(frontal_fill_window)
    .or_else(rotated_shadow_ink)
  {
    common::drawingml_image_effects::EffectOutputBounds {
      left_pt: window.origin.x.0 - context.bounds.origin.x.0,
      top_pt: window.origin.y.0 - context.bounds.origin.y.0,
      right_pt: window.origin.x.0 + window.size.width.0 - context.bounds.origin.x.0,
      bottom_pt: window.origin.y.0 + window.size.height.0 - context.bounds.origin.y.0,
    }
  } else if (behind_effects.is_some() || static_3d_leaf_source) && simple_glow.is_none() {
    shape_paint_bounds(&display_items, context.bounds)
  } else {
    anchor_bounds
  };
  let line_surface_bounds = behind_effects
    .as_ref()
    .and_then(common::drawingml_image_effects::simple_outer_shadow_translation)
    .filter(|_| !context.children_source)
    .and_then(|shadow| {
      if let [common::DisplayItem::Path(path)] = display_items.as_slice()
        && path
          .stroke
          .as_ref()
          .is_some_and(|s| s.head_end.is_some() || s.tail_end.is_some())
        && let Some(range) =
          common::drawingml_stroke::slide_connector_cap_bounds(path, Affine::IDENTITY, 2.0)
      {
        // The flat effect surface reserves the OfficeArt cap range at each
        // endpoint, including the minimum 2 pt marker size on thin pens.
        return Some(common::drawingml_image_effects::EffectOutputBounds {
          left_pt: range.origin.x.0 - context.bounds.origin.x.0,
          top_pt: range.origin.y.0 - context.bounds.origin.y.0,
          right_pt: range.origin.x.0 + range.size.width.0 - context.bounds.origin.x.0,
          bottom_pt: range.origin.y.0 + range.size.height.0 - context.bounds.origin.y.0,
        });
      }
      (shadow.blur_radius_px > 0.0)
        .then(|| powerpoint_line_surface_bounds(&display_items, context.bounds))
        .flatten()
    });
  let line_source = line_surface_bounds.and_then(|_| {
    let (start, end, stroke) =
      common::drawingml_shape_raster::powerpoint_shadow_line(&display_items)?;
    (stroke.gradient.is_none()
      && stroke.pattern.is_none()
      && (start.x == end.x || start.y == end.y))
      .then_some(())
  });
  let transformed_vector_source =
    common::drawingml_shape_raster::supports_powerpoint_blurred_vector_source(&display_items);
  let shape_paint = || match &compound_face {
    Some(face) => Some(
      common::drawingml_shape_raster::ShapeSurfacePaint::from_painted_paths(
        &face.path,
        &display_items,
      ),
    ),
    None => common::drawingml_shape_raster::ShapeSurfacePaint::from_items(&display_items),
  };
  let picture_paint = context
    .picture_path
    .filter(|_| static_3d_leaf_source)
    .and_then(|_| common::drawingml_shape_raster::PictureSurfacePaint::from_items(&display_items));
  let picture_face = picture_paint
    .zip(context.picture_path)
    .zip(context.shape3d)
    .and_then(|((paint, path), shape)| paint.slide_face(path, shape));
  // CT_EffectList casts its backdrop from the softened flat picture. Keep the
  // remaining branches intact so they can consume the projected material.
  let rotated_connector = context
    .scene3d
    .filter(|scene| {
      connector_window.is_some()
        && compound_face.is_some()
        && fixed_effect_list
        && scene.backdrop.is_none()
        && member_projection.is_none()
    })
    .and_then(|scene| {
      let roll = camera(scene).page_roll_degrees()?;
      if roll.abs() <= 1.0e-5 {
        return None;
      }
      let [common::DisplayItem::Path(path)] = display_items.as_slice() else {
        return None;
      };
      Some((
        path,
        roll,
        shape_rotation_about_center(context.bounds, roll),
      ))
    });
  let connector_shadow = rotated_connector.and_then(|(path, roll, rotation)| {
    shape_solid::projected_connector_shadow(path, rotation, roll, &effects)
  });
  let connector_reflection = rotated_connector.and_then(|(path, _, rotation)| {
    shape_backdrop::BackdropLayer::connector_reflection(path, rotation, &effects)
  });
  if let Some((_, graph)) = &connector_shadow {
    effects = graph.clone();
  }
  let picture_soft_edge = picture_paint
    .filter(|paint| {
      paint.supports_material_texture() && picture_face.is_some() && fixed_effect_list
    })
    .and_then(|_| {
      let ImageEffect::Container(main) = effects.effects.last()? else {
        return None;
      };
      let [ImageEffect::SoftEdge(radius)] = main.effects.as_slice() else {
        return None;
      };
      let mut remaining = effects.clone();
      common::drawingml_image_effects::suppress_soft_edge(&mut remaining);
      Some((*radius * units::POINTS_PER_CSS_PIXEL, remaining))
    });
  let viewport_effects = picture_soft_edge
    .as_ref()
    .map_or(&effects, |(_, remaining)| remaining);
  let picture_window = picture_face
    .as_ref()
    .and_then(|(_, bounds)| picture_camera_paint_bounds(*bounds, viewport_effects));
  let shape_window = (flat_shape
    && (effects.effects.is_empty() || effects.is_identity())
    && shape_paint().is_some())
  .then(|| {
    common_rect(
      context.bounds.origin.x.0 + paint_bounds.left_pt,
      context.bounds.origin.y.0 + paint_bounds.top_pt,
      paint_bounds.right_pt - paint_bounds.left_pt,
      paint_bounds.bottom_pt - paint_bounds.top_pt,
    )
  });
  // The viewport fits both depth planes of the source window. A parallel
  // camera encloses the widened pen, including the inner contour of a
  // shape with no fill. An unoutlined solid uses the logical frame.
  // The path still supplies the mesh, including cut corners in that frame.
  let projected_vector = leaf_scene.zip(context.shape3d).and_then(|(scene, shape)| {
    let [common::DisplayItem::Path(path)] = display_items.as_slice() else {
      return None;
    };
    let fill = match path.fill {
      common::Fill::Solid(color) if color.a == 255 => Some(color),
      common::Fill::None => None,
      _ => return None,
    };
    let projection = camera(scene);
    if scene.backdrop.is_some()
      || common::drawingml_3d::projection_preserves_source_plane_coverage(projection)
      || !matches!(path_extrusions, [true])
      // A bevel on an unoutlined oblique solid shares the two-plane
      // projection. Shear must include the tilted face's camera depth.
      || (beveled && (path.stroke.is_some() || !projection.has_oblique_shear()))
      || shape.contour_width.is_some_and(|width| width.to_emu() > 0)
      || (!beveled && shape
        .extrusion_height
        .is_none_or(|depth| depth.to_emu() <= 0))
      || shape.preset_material == Some(a::PresetMaterialTypeValues::LegacyWireframe)
      || !(effects.effects.is_empty() || effects.is_identity())
    {
      return None;
    }
    if projection.parallel && path.stroke.is_some() {
      let (outline, bounds) = if let Some(face) = &compound_face {
        if !common::drawingml_stroke::closed_shape_has_solid_pen(path) {
          return None;
        }
        (face.path.commands.clone(), face.path.bounds)
      } else {
        common::drawingml_stroke::closed_shape_solid_geometry(path)?
      };
      Some((bounds, ProjectedVectorSurface::Outline(outline)))
    } else {
      let color = fill?;
      ((!projection.parallel || projection.has_oblique_shear())
        && path.closed
        && path.stroke.is_none()
        && (!label.project || label.items.is_empty()))
      .then_some((
        context.bounds,
        ProjectedVectorSurface::Solid(RgbColor {
          r: color.r,
          g: color.g,
          b: color.b,
        }),
      ))
    }
  });
  let projected_solid = context
    .scene3d
    .zip(context.shape3d)
    .zip(
      picture_window
        .or(connector_window.filter(|_| compound_face.is_some()))
        .or(shape_window)
        .or(projected_vector.as_ref().map(|(bounds, _)| *bounds)),
    )
    .filter(|((scene, _), _)| {
      member_projection.is_none()
        && scene.backdrop.is_none()
        && (shape_window.is_some()
          || connector_window.is_some()
          || projected_vector.is_some()
          || picture_paint.is_some_and(|paint| paint.supports_material_texture()))
        && !common::drawingml_3d::projection_preserves_source_plane_coverage(camera(scene))
    })
    .and_then(|((scene, shape), bounds)| {
      let projection = common::drawingml_3d::powerpoint_fixed_output_camera_projection(
        scene,
        context.camera_shape_rotation_degrees,
        context.bounds.size.width.0,
        context.bounds.size.height.0,
      );
      projected_solid_target(
        context.bounds,
        bounds,
        connector_shadow
          .as_ref()
          .map(|(bounds, _)| *bounds)
          .or_else(|| connector_reflection.as_ref().map(|(bounds, _)| *bounds))
          .map(|r| {
            kurbo::Rect::from_origin_size(
              (f64::from(r.origin.x.0), f64::from(r.origin.y.0)),
              (f64::from(r.size.width.0), f64::from(r.size.height.0)),
            )
          }),
        projection,
        match (context.picture_path, context.worksheet_clip()) {
          (Some(_), Some(clip)) => ProjectedSolidSource::Worksheet {
            clip,
            shift: (0.0, 0.0),
          },
          (Some(_), _) => ProjectedSolidSource::SlidePicture,
          (None, _) if frontal_line_window.is_some() => {
            ProjectedSolidSource::FrontalLine(context.camera_shape_rotation_degrees)
          }
          (None, _) => ProjectedSolidSource::Shape(context.camera_shape_rotation_degrees),
        },
        shape,
        context.fixed_output.pixels_per_point(),
      )
      .map(|(target, projection)| {
        let target = if matches!(context.resources, ShapeEffectResources::Slide { .. })
          && (frontal_line_window.is_some()
            || shape_window.is_some()
            || matches!(
              projected_vector.as_ref(),
              Some((_, ProjectedVectorSurface::Outline(_)))
            )) {
          // The rotated outline uses the same terminal sample center as the
          // frontal shape. Its printer span need not be an integral sample grid.
          target.with_fixed_output_matrix(
            context.fixed_output,
            context.page_size().height_pt,
            false,
          )
        } else {
          target
        };
        (target, projection)
      })
    });
  let frontal_rectangle = leaf_scene.zip(context.shape3d).and_then(|(scene, shape)| {
    let [common::DisplayItem::Path(path)] = display_items.as_slice() else {
      return None;
    };
    let common::Fill::Solid(fill) = path.fill else {
      return None;
    };
    if !identity_effects
      || context.picture_path.is_some()
      || !is_orthographic_front_plane(scene)
      || !common::drawingml_3d::projection_preserves_source_plane_coverage(camera(scene))
      || shape.bevel_top.is_some()
      || shape.bevel_bottom.is_some()
      || shape
        .extrusion_height
        .is_some_and(|height| height.to_emu() != 0)
      || common::drawingml_3d::shape_uses_plain_wireframe(shape)
      || !path.closed
      || path.stroke.is_some()
    {
      return None;
    }
    common::drawingml_geometry::axis_aligned_rectangle_path_bounds(&path.commands)
      .map(|bounds| (bounds, fill))
  });
  let simple_target = context.scene3d.zip(context.shape3d).and_then(|(scene, shape)| {
    if context.children_source
      || !common::drawingml_3d::projection_preserves_source_plane_coverage(camera(scene))
    {
      return None;
    }
    // The 3-D contour is centered on the silhouette and extends the viewport
    // before its printer edges are snapped.
    let with_contour = |bounds: common::Rect| {
      let radius = common::drawingml_3d::contour_width_pt(shape) * 0.5;
      common_rect(
        bounds.origin.x.0 - radius,
        bounds.origin.y.0 - radius,
        bounds.size.width.0 + 2.0 * radius,
        bounds.size.height.0 + 2.0 * radius,
      )
    };
    if picture_face.is_some() {
      return PowerPoint3dViewport::Picture.target(
        with_contour(picture_window?),
        None,
        context.fixed_output.pixels_per_point(),
      );
    }
    if let Some((bounds, _)) = frontal_rectangle {
      return PowerPoint3dViewport::FrontalPlane
        .target(with_contour(bounds), None, context.fixed_output.pixels_per_point())
        .map(|target| {
          target.with_fixed_output_matrix(context.fixed_output, context.page_size().height_pt, false)
        });
    }
    let flat_line_window = frontal_line_window.filter(|_| {
      !common::drawingml_3d::shape_has_physical_surface(shape) && compound_face.is_some()
    });
    if let Some(bounds) = flat_line_window.or(shape_window) {
      let viewport = if flat_line_window.is_some() {
        PowerPoint3dViewport::FrontalPlane
      } else {
        PowerPoint3dViewport::Shape
      };
      return viewport
        .target(bounds, None, context.fixed_output.pixels_per_point())
        .map(|target| {
          target.with_fixed_output_matrix(context.fixed_output, context.page_size().height_pt, false)
        });
    }
    if beveled || !matches!(display_items.as_slice(), [common::DisplayItem::Path(path)]
        if path.closed && path.stroke.is_none() && !matches!(path.fill, common::Fill::None)
          && (matches!(path.fill, common::Fill::Solid(_)) || !common::drawingml_3d::shape_has_authored_depth(shape)))
    {
      return None;
    }
    // An unstroked solid uses the source-antialiased face. A textured
    // bevel uses its own paint surface and continuous camera below.
    PowerPoint3dViewport::PrinterAligned.target(
      context.bounds,
      Some(&effects),
      context.fixed_output.pixels_per_point(),
    )
  });
  let worksheet_picture_glow = picture_paint.is_some()
    && shape_backdrop::worksheet_picture_glow_radius(context, &effects).is_some();
  let scene_backdrop = leaf_scene
    .filter(|scene| {
      scene.backdrop.is_some()
        || worksheet_picture_glow
        // A frontal camera with a flat material still casts the shape and
        // its text together. The simple target handles only the shape.
        || ((simple_target.is_none() || (label.front_shadow_only && !label.items.is_empty()))
          && (fixed_effect_list || context.source.is_none())
          && shape_paint().is_some())
    })
    .and_then(|scene| {
      shape_backdrop::ShapeBackdrop::new(
        context,
        scene,
        camera(scene),
        paint_bounds,
        &effects,
        label,
        frontal_line_window.is_some(),
      )
    });
  let projected_reflection = projected_solid
    .zip(connector_reflection.as_ref())
    .map(|((target, _), (_, layer))| (layer, target.page_mapping));
  let completed_scene = scene_backdrop.is_some() || projected_reflection.is_some();
  if completed_scene {
    effects.effects.clear();
  }
  let static_target = scene_backdrop
    .as_ref()
    .map(|scene| scene.target)
    .or(simple_target)
    .or(projected_solid.map(|(target, _)| target));
  // Allocation bounds are not necessarily the tight ink bounds. Keep the
  // latter for effect paint/ramp ownership and the former for the surface.
  let surface_bounds = line_surface_bounds.unwrap_or(paint_bounds);
  let output_bounds = if effects.effects.is_empty() {
    // Static 3-D is independent from a:effectLst/a:effectDag. Most authored
    // scene3d shapes have no effect container at all, so the synthetic empty
    // sibling container must act as an identity for bounds and painting
    // rather than suppressing the 3-D raster and falling back to the flat
    // source vector.
    common::drawingml_image_effects::EffectOutputBounds {
      left_pt: 0.0,
      top_pt: 0.0,
      right_pt: context.bounds.size.width.0,
      bottom_pt: context.bounds.size.height.0,
    }
  } else {
    let Some(output_bounds) = common::drawingml_image_effects::container_output_bounds_with_anchor(
      &effects,
      surface_bounds,
      anchor_bounds,
    ) else {
      return false;
    };
    output_bounds
  };
  let flat_shadow_clip = context
    .flat_shadow_clip
    .filter(|_| simple_shadow_pixels_per_point.is_some());
  let backdrop_sample_bounds = simple_backdrop_pixels_per_point
    .zip(behind_effects.as_ref())
    .and_then(|(pixels_per_point, backdrop)| {
      let radius_px = common::drawingml_image_effects::simple_outer_shadow_translation(backdrop)
        .map(|shadow| shadow.blur_radius_px)
        .or(simple_reflection_radius)?;
      // PowerPoint also rasterizes a zero-radius shadow. It retains the
      // printer guard and far sample inset; only Word's vector-only zero-
      // radius route bypasses this shared output-range calculation.
      if context.children_source {
        return None;
      }
      let output = common::drawingml_image_effects::container_output_bounds_with_anchor(
        backdrop,
        surface_bounds,
        anchor_bounds,
      )?;
      let blur_pt = radius_px * units::POINTS_PER_CSS_PIXEL;
      let sample = common::drawingml_shape_raster::office_shape_shadow_bitmap_sample_bounds(
        context.bounds,
        output,
        blur_pt,
        pixels_per_point,
      );
      let page = context.page_size();
      Some(
        common::drawingml_shape_raster::clip_fixed_output_effect_sample(
          sample,
          blur_pt,
          pixels_per_point,
          flat_shadow_clip.unwrap_or_else(|| common_rect(0.0, 0.0, page.width_pt, page.height_pt)),
        ),
      )
    });
  if backdrop_sample_bounds.is_some_and(|s| s.size.width.0 <= 0.0 || s.size.height.0 <= 0.0) {
    // This backdrop is off the slide. The foreground remains in its vector layer.
    return true;
  }
  let reflection_source_transform = (!context.children_source)
    .then_some(behind_effects.as_mut())
    .flatten()
    .and_then(|backdrop| {
      common::drawingml_image_effects::bake_powerpoint_reflection_source_transform(
        backdrop,
        context.bounds,
      )
    });
  let static_padding = context
    .scene3d
    .zip(context.shape3d)
    .map(|(scene, shape)| {
      common::drawingml_3d::output_padding(
        camera(scene),
        shape,
        context.bounds.size.width.0,
        context.bounds.size.height.0,
      )
    })
    .unwrap_or_default();
  let mut relative_left = output_bounds.left_pt.min(paint_bounds.left_pt) - static_padding.left_pt;
  let mut relative_top = output_bounds.top_pt.min(paint_bounds.top_pt) - static_padding.top_pt;
  let mut relative_right =
    output_bounds.right_pt.max(paint_bounds.right_pt) + static_padding.right_pt;
  let mut relative_bottom =
    output_bounds.bottom_pt.max(paint_bounds.bottom_pt) + static_padding.bottom_pt;
  if let Some(sample) = backdrop_sample_bounds {
    relative_left = relative_left.min(sample.origin.x.0 - context.bounds.origin.x.0);
    relative_top = relative_top.min(sample.origin.y.0 - context.bounds.origin.y.0);
    relative_right =
      relative_right.max(sample.origin.x.0 + sample.size.width.0 - context.bounds.origin.x.0);
    relative_bottom =
      relative_bottom.max(sample.origin.y.0 + sample.size.height.0 - context.bounds.origin.y.0);
    if let Some(shadow) = behind_effects
      .as_ref()
      .and_then(common::drawingml_image_effects::simple_outer_shadow_translation)
    {
      // Shadow blurs the source before applying its output translation.
      // The untranslated blur is an intermediate image: enclosing only the
      // painted source and final shadow clips that image before it can move.
      let radius_pt = shadow.blur_radius_px * units::POINTS_PER_INCH / units::CSS_PIXELS_PER_INCH;
      relative_left = relative_left.min(paint_bounds.left_pt - radius_pt);
      relative_top = relative_top.min(paint_bounds.top_pt - radius_pt);
      relative_right = relative_right.max(paint_bounds.right_pt + radius_pt);
      relative_bottom = relative_bottom.max(paint_bounds.bottom_pt + radius_pt);
    }
  }
  let mut raster_bounds = common::Rect {
    origin: common::Point {
      x: common::Pt(context.bounds.origin.x.0 + relative_left),
      y: common::Pt(context.bounds.origin.y.0 + relative_top),
    },
    size: common::Size {
      width: common::Pt(relative_right - relative_left),
      height: common::Pt(relative_bottom - relative_top),
    },
  };
  let density = context.fixed_output.pixels_per_point();
  let mapped_source = static_target
    .map(|target| {
      (
        target.surface_bounds,
        target.display_bounds,
        target.mapping,
        target.render_density(density),
      )
    })
    .or_else(|| {
      bitmap_overlay_clip.as_ref()?;
      let (surface, display, mapping) =
        powerpoint_bitmap_overlay_target(context.bounds, context.page_size(), density)?;
      Some((surface, display, mapping, density))
    });
  if let Some((surface, _, _, _)) = mapped_source {
    raster_bounds = surface;
    relative_left = raster_bounds.origin.x.0 - context.bounds.origin.x.0;
    relative_top = raster_bounds.origin.y.0 - context.bounds.origin.y.0;
  }
  if let Some((sample, pixels_per_point)) =
    backdrop_sample_bounds.zip(simple_backdrop_pixels_per_point)
  {
    // Extra working padding must add whole pixels on the output lattice.
    // Otherwise extending the canvas changes input coverage and the final
    // integer crop silently selects a different physical source position.
    let sharp = behind_effects
      .as_ref()
      .and_then(common::drawingml_image_effects::simple_outer_shadow_translation)
      .is_some_and(|shadow| shadow.blur_radius_px == 0.0);
    raster_bounds = if sharp
      || reflection_source_transform.is_some()
      || simple_shadow_pixels_per_point.is_some()
        && (line_source.is_some() || transformed_vector_source)
    {
      sample
    } else {
      common::drawingml_shape_raster::office_shape_shadow_working_bounds(
        raster_bounds,
        sample,
        pixels_per_point,
      )
    };
    relative_left = raster_bounds.origin.x.0 - context.bounds.origin.x.0;
    relative_top = raster_bounds.origin.y.0 - context.bounds.origin.y.0;
  }
  let opaque_shadow_fill = simple_shadow_pixels_per_point.is_some()
    && context.outlined_opaque_fill.unwrap_or_else(|| {
      display_items.iter().any(|item| match item {
        common::DisplayItem::Path(path) => {
          matches!(path.fill, common::Fill::Solid(color) if color.a == 255)
        }
        common::DisplayItem::Rect(rect) => {
          matches!(rect.fill, common::Fill::Solid(color) if color.a == 255)
        }
        _ => false,
      })
    });
  let shadow_exclusion_clip = if let Some(clip) = flat_shadow_clip {
    common::drawingml_geometry::rectangle_path_commands(clip)
  } else if opaque_shadow_fill && !context.children_source {
    // Sharp shadows can retain alpha at the terminal bitmap sample.
    // The page-sized complement preserves coverage at the bitmap edge.
    shape_shadow_exclusion_clip_path(&display_items, context.page_size())
  } else {
    Vec::new()
  };
  let mut semantic_overlays = Vec::new();
  collect_pptx_semantic_text_overlays(
    &items[content_start..],
    &mut semantic_overlays,
    &mut TextMetrics::new(),
  );
  let automatic_extrusion_color =
    common::drawingml_3d::automatic_extrusion_color_from_items(&display_items);
  let sharp_shadow_translation = behind_effects
    .as_ref()
    .and_then(common::drawingml_image_effects::simple_outer_shadow_translation)
    .filter(|shadow| shadow.blur_radius_px == 0.0 && !context.children_source);
  let line_shadow_translation = line_source
    .and(behind_effects.as_ref())
    .and_then(common::drawingml_image_effects::simple_outer_shadow_translation);
  let transformed_shadow_translation = behind_effects
    .as_ref()
    .and_then(common::drawingml_image_effects::simple_outer_shadow_translation)
    .filter(|shadow| {
      shadow.blur_radius_px > 0.0
        && !context.children_source
        && line_source.is_none()
        && transformed_vector_source
    });
  let positioned_vector_shadow =
    line_shadow_translation.is_some() || transformed_shadow_translation.is_some();
  let mut reflection_raster_scale = common::drawingml_image_effects::EffectRasterScale::default();
  let mut uniform_static_raster_grid = false;
  let mut member_bounds = None;
  let raster = if let Some((_, _, mapping, render_density)) = mapped_source {
    reflection_raster_scale = common::drawingml_image_effects::EffectRasterScale {
      x: mapping.scale_x / density,
      y: mapping.scale_y / density,
    };
    common::drawingml_shape_raster::rasterize_vector_items_for_effects_with_mapping(
      &display_items,
      &effects,
      render_density,
      mapping,
    )
  } else if let Some(shadow) = line_shadow_translation.as_ref() {
    let points_per_css_pixel = units::POINTS_PER_INCH / units::CSS_PIXELS_PER_INCH;
    common::drawingml_shape_raster::rasterize_powerpoint_blurred_line_source(
      &display_items,
      raster_bounds,
      (
        shadow.offset_x_px * points_per_css_pixel,
        shadow.offset_y_px * points_per_css_pixel,
      ),
      simple_backdrop_pixels_per_point.unwrap_or(context.fixed_output.pixels_per_point()),
    )
    .map(|(raster, scale)| {
      reflection_raster_scale = scale;
      raster
    })
  } else if let Some(shadow) = transformed_shadow_translation.as_ref() {
    use common::drawingml_shape_raster::PowerPointShadowSnap;
    let snap = if context.rotation_degrees.rem_euclid(90.0) != 0.0 {
      PowerPointShadowSnap::None
    } else if behind_effects.as_ref().is_some_and(|graph| {
      matches!(
        graph.effects.as_slice(),
        [ImageEffect::OuterShadow {
          blur_kernel: common::drawingml_image_effects::ShadowBlurKernel::PowerPointTextGaussian,
          ..
        }]
      )
    }) {
      PowerPointShadowSnap::Underline
    } else {
      PowerPointShadowSnap::Pen
    };
    common::drawingml_shape_raster::rasterize_powerpoint_blurred_vector_source(
      &display_items,
      raster_bounds,
      (
        shadow.offset_x_px * units::POINTS_PER_CSS_PIXEL,
        shadow.offset_y_px * units::POINTS_PER_CSS_PIXEL,
      ),
      simple_backdrop_pixels_per_point.unwrap_or(context.fixed_output.pixels_per_point()),
      snap,
    )
    .map(|(raster, scale)| {
      reflection_raster_scale = scale;
      raster
    })
  } else if let Some(transform) = reflection_source_transform {
    let mut reflected = Cow::Borrowed(display_items.as_slice());
    if !label.items.is_empty() {
      reflected.to_mut().extend(
        label
          .items
          .iter()
          .filter_map(effect_copy_item)
          .map(common_display_item),
      );
    }
    common::drawingml_shape_raster::rasterize_powerpoint_transformed_backdrop_source(
      &reflected,
      raster_bounds,
      transform,
      context.fixed_output.pixels_per_point(),
      simple_backdrop_pixels_per_point.unwrap_or(context.fixed_output.pixels_per_point()),
    )
    .map(|(raster, scale)| {
      reflection_raster_scale = scale;
      raster
    })
  } else if let Some(shadow) = sharp_shadow_translation.as_ref() {
    let points_per_css_pixel = units::POINTS_PER_INCH / units::CSS_PIXELS_PER_INCH;
    common::drawingml_shape_raster::rasterize_powerpoint_sharp_shadow_source(
      &display_items,
      raster_bounds,
      (
        shadow.offset_x_px * points_per_css_pixel,
        shadow.offset_y_px * points_per_css_pixel,
      ),
      context.fixed_output.pixels_per_point(),
      context.rotation_degrees.rem_euclid(90.0) == 0.0,
    )
  } else if let Some(pixels_per_point) = simple_backdrop_pixels_per_point
    && !context.children_source
  {
    // Resolve the configured-density source into the balanced-blur tier.
    // Repainting directly at that lower density changes primitive coverage
    // before the Gaussian has received its input.
    common::drawingml_shape_raster::rasterize_vector_items_for_effects_via_dpi_compensated_source_surface(
      &display_items,
      raster_bounds,
      &effects,
      context.fixed_output.pixels_per_point(),
      pixels_per_point,
      common::drawingml_shape_raster::RasterSourceExtent::Outward,
      common::drawingml_shape_raster::RasterPrimitiveAntialiasing::PerPrimitive,
    )
  } else if static_3d_leaf_source || inner_shadow_layer || bitmap_overlay_clip.is_some() {
    // Fixed output retains its configured density above the preview budget:
    // Scene3d_isometricRightUp has a 741x684, 200-DPI Office RGB/alpha surface.
    // The 250,000-pixel preview cap reduced its source to about 125 DPI before
    // projection. The fixed-output rasterizer retains its allocation guard.
    uniform_static_raster_grid = true;
    common::drawingml_shape_raster::rasterize_vector_items_for_effects_at_fixed_output_pixels_per_point(
      &display_items,
      raster_bounds,
      &effects,
      context.fixed_output.pixels_per_point(),
    )
  } else if context.children_source {
    common::drawingml_shape_raster::rasterize_group_items_for_effects(
      &display_items,
      raster_bounds,
      &effects,
    )
  } else {
    common::drawingml_shape_raster::rasterize_vector_items_for_effects(
      &display_items,
      raster_bounds,
      &effects,
    )
  };
  let Some(mut raster) = raster else {
    return false;
  };
  if let Some(glow) = simple_glow {
    // PowerPoint fixed output keeps a simple shape glow in a tiered-density
    // image behind the original vector shape. The tier divisor is shared by
    // otherwise-identical Print and Screen exports, while the base density
    // follows the configured fixed-output intent.
    let mut glow = glow;
    configure_powerpoint_radial_glow(&mut glow);
    effects = common::drawingml_image_effects::ImageEffectContainer {
      kind: common::drawingml_image_effects::ImageEffectContainerKind::Sibling,
      effects: vec![glow],
    };
  } else if let Some(behind_effects) = behind_effects {
    effects = behind_effects;
    common::drawingml_image_effects::configure_powerpoint_reflection(&mut effects);
    if (sharp_shadow_translation.is_some() || positioned_vector_shadow)
      && let [ImageEffect::OuterShadow { distance_px, .. }] = effects.effects.as_mut_slice()
    {
      *distance_px = 0.0;
    }
  }
  let mut painted_label = false;
  if let Some((scene, shape)) = context.scene3d.zip(context.shape3d) {
    let projected_vector = projected_vector.filter(|_| projected_solid.is_some());
    let has_projected_vector = projected_vector.is_some();
    let (projected_outline, projected_color) = match projected_vector.map(|(_, surface)| surface) {
      Some(ProjectedVectorSurface::Outline(outline)) => (Some(outline), None),
      Some(ProjectedVectorSurface::Solid(color)) => (None, Some(color)),
      None => (None, None),
    };
    let has_projected_outline = projected_outline.is_some();
    // Front-facing pictures also split large scenes. The printer split and
    // the bitmap split round independently, even for an orthographic camera.
    let mesh_tiles = projected_solid
      .filter(|_| has_projected_vector)
      .map(|(target, _)| target)
      .or(simple_target.filter(|_| picture_face.is_some() && scene_backdrop.is_none()))
      // The backdrop sets the extent of the entire printer surface,
      // including when its normal hides the effect. Foreground solids
      // share the tile boundaries of that surface.
      .or_else(|| {
        scene_backdrop
          .as_ref()
          .filter(|_| scene.backdrop.is_some() && beveled)
          .map(|scene| scene.target)
      })
      .and_then(|target| target.mesh_tiles());
    // The multisample grid covers [n, n+1]. Its physical vertices and model pivot
    // use the same image-space origin, independently of the material texture.
    let mesh_in_image_space = picture_paint.is_some()
      || shape_window.is_some()
      || has_projected_vector
      || beveled && (scene_backdrop.is_some() || projected_solid.is_some());
    let mesh_mapping = |target: PowerPointStatic3dRasterTarget| {
      if mesh_in_image_space {
        target.mapping
      } else {
        target.geometry_mapping
      }
    };
    let options = common::drawingml_3d::Static3dRenderOptions {
      extrusion_color: extrusion_color.or(automatic_extrusion_color),
      contour_color,
      pixels_per_point: raster.pixels_per_point,
      model_surface: Some(static_target.map_or_else(
        || common::drawingml_3d::Static3dSurface {
          left_px: (context.bounds.origin.x.0 - raster_bounds.origin.x.0) * raster.pixels_per_point,
          top_px: (context.bounds.origin.y.0 - raster_bounds.origin.y.0) * raster.pixels_per_point,
          width_px: context.bounds.size.width.0 * raster.pixels_per_point,
          height_px: context.bounds.size.height.0 * raster.pixels_per_point,
        },
        |target| common::drawingml_3d::Static3dSurface {
          left_px: context.bounds.origin.x.0 * mesh_mapping(target).scale_x
            + mesh_mapping(target).translate_x,
          top_px: context.bounds.origin.y.0 * mesh_mapping(target).scale_y
            + mesh_mapping(target).translate_y,
          width_px: context.bounds.size.width.0 * target.mapping.scale_x,
          height_px: context.bounds.size.height.0 * target.mapping.scale_y,
        },
      )),
    };
    // The common scene submits every painted member as a mesh. A flat
    // outlined shape retains its physical silhouette and lit material too.
    let member_paint = (flat_shape
      || member_projection.is_some()
      || scene_backdrop.is_some()
      || compound_face.is_some()
      || has_projected_vector)
      .then(shape_paint)
      .flatten();
    let member_outline = projected_outline.or_else(|| {
      member_paint.and_then(|paint| {
        let path = paint.mesh_path();
        // A transparent authored fill still joins the shape and its pen into
        // one solid. Only noFill supplies the inner contour of a hollow stroke.
        let filled = match &path.fill {
          common::Fill::Solid(_) => true,
          common::Fill::Gradient(gradient) if !gradient.stops.is_empty() => true,
          common::Fill::None => false,
          _ => return None,
        };
        common::drawingml_stroke::closed_shape_pen_geometry(&path, filled)
          .map(|(commands, _)| commands)
      })
    });
    // With no bevel or depth the material alpha supplies the silhouette,
    // including the small overlapping parts of a compound path.
    let plane = shape_window.map(common::drawingml_geometry::rectangle_path_commands);
    let geometry = static_target
      .and_then(|target| {
        let commands = if let Some(plane) = &plane {
          plane.as_slice()
        } else if let Some((commands, _)) = &picture_face {
          commands.as_slice()
        } else if let Some(face) = &compound_face {
          face.path.commands.as_slice()
        } else if let [common::DisplayItem::Path(path)] = display_items.as_slice() {
          member_outline.as_deref().unwrap_or(&path.commands)
        } else {
          return None;
        };
        let geometry = common::drawingml_shape_raster::static_3d_shape_geometry_with_mapping(
          commands,
          mesh_mapping(target),
        )?;
        let material = common::drawingml_shape_raster::static_3d_shape_geometry_with_mapping(
          commands,
          target.mapping,
        )?;
        Some((geometry, material))
      })
      .or_else(|| {
        // Preserve an authored vector face through projection and depth
        // ownership, including a picture's extruded preset/custom clip.
        // A flat clipped picture is different: the Office zero-depth control
        // retains its image-mask coverage rather than an extruded mesh.
        if context.children_source {
          return None;
        }
        let commands = if let Some(outline) = &member_outline {
          outline
        } else if let Some(face) = &compound_face {
          &face.path.commands
        } else {
          match display_items.as_slice() {
            [common::DisplayItem::Path(path)]
              if path.closed
                && (member_paint.is_some() || path.stroke.is_none())
                && !matches!(path.fill, common::Fill::None) =>
            {
              &path.commands
            }
            [common::DisplayItem::Image(image)]
              if !image.clip_path.is_empty()
                && shape
                  .extrusion_height
                  .is_some_and(|height| height.to_emu() > 0) =>
            {
              &image.clip_path
            }
            _ => return None,
          }
        };
        let geometry = common::drawingml_shape_raster::static_3d_shape_geometry(
          commands,
          raster_bounds,
          raster.pixels_per_point,
        )?;
        let material = geometry.clone();
        Some((geometry, material))
      });
    let projection = projected_solid.map_or_else(
      || {
        scene_backdrop
          .as_ref()
          .map_or_else(|| camera(scene), |backdrop| backdrop.projection)
      },
      |(_, projection)| projection,
    );
    let (projection, mesh_tiles) = if let Some(member) = member_projection
      && member.camera.parallel
      && static_target.is_none()
      && geometry.is_some()
    {
      let (projection, bounds, tiles) = member.fit(
        context.bounds,
        raster_bounds.origin,
        raster.pixels_per_point,
        raster.image.dimensions(),
      );
      member_bounds = Some(bounds);
      (projection, tiles)
    } else {
      (projection, mesh_tiles)
    };
    if let Some((geometry, material)) = geometry.as_ref() {
      let printer_label = if label.frontal_solid_label
        && rolled_face.is_none()
        && common::drawingml_3d::projection_preserves_source_plane_coverage(projection)
        && let Some(target) = static_target.filter(|target| target.compact_output_size.is_some())
        && let Some(bounds) = label.solid_label_bounds
        && let [PageItem::Image(image)] = label.items.as_slice()
      {
        image::load_from_memory(&image.data)
          .ok()
          .map(|image| (image.into_rgba8(), bounds, target.mapping))
      } else {
        None
      };
      // The bevel sweeps the outside of the painted pen. Its material comes
      // from the original fill and outline, sampled on their own texture.
      let member_surface = member_paint.and_then(|paint| {
        // The material brush sees the model camera before the independent
        // fixed-output viewport stretches its projection.
        let frontal_bevel = beveled
          && common::drawingml_3d::projection_preserves_source_plane_coverage(camera(scene));
        let realization = common::drawingml_3d::TextSurfaceRealizationPlan::for_shape(
          material,
          projection,
          shape,
          options,
          raster.pixels_per_point,
        )?;
        let path = paint.mesh_path();
        let decoration = if label.project && printer_label.is_none() {
          label
            .items
            .iter()
            .filter_map(effect_copy_item)
            .map(common_display_item)
            .collect::<Vec<_>>()
        } else {
          Vec::new()
        };
        // The label is still in model coordinates. Compose the camera's
        // planar turn with its paint transform when baking the face.
        let label_to_page = rolled_face.map_or(Affine::IDENTITY, |(_, _, turn)| turn);
        let mut texture = if let Some(color) = projected_color.filter(|_| decoration.is_empty()) {
          // The plain solid uses uniform paint. Its extruded edge has the
          // same opacity as the front, regardless of its source path slant.
          common::drawingml_3d::TextMaterialTexture::from_opaque_color(color)
        } else {
          let plan = common::drawingml_3d::TextMaterialTexturePlan::from_shape_realization(
            material,
            realization,
          )?;
          let material_path = match display_items.as_slice() {
            [common::DisplayItem::Path(path)]
              if has_projected_outline
                || ((frontal_bevel || member_projection.is_some())
                  && common::drawingml_stroke::closed_shape_has_solid_pen(path)
                  && !matches!(path.fill, common::Fill::None)) =>
            {
              // PowerPoint offsets the fill and the pen center before painting
              // the material. The widened pen alone grows the inner edge.
              shape_solid::outset_material_path(path)
            }
            _ => None,
          };
          let material_paint = material_path.as_ref().map_or(
            paint,
            common::drawingml_shape_raster::ShapeSurfacePaint::from_path,
          );
          let material_paint = material_paint.with_slide_label(
            &decoration,
            label_to_page,
            plane.is_some(),
            label.frontal_solid_label,
          );
          if chart_surface && frontal_bevel {
            // The chart's mesh owns coverage at the edge of the bevel.
            common::drawingml_shape_raster::chart_fill_material_texture(&path, plan)?
          } else {
            (beveled && scene_backdrop.is_some() && scene.backdrop.is_none())
              .then(|| material_paint.unclipped_bevel_material_texture(plan))
              .flatten()
              .or_else(|| {
                common::drawingml_shape_raster::rasterize_shape_surface_material_texture(
                  material_paint,
                  plan,
                )
              })?
          }
        };
        painted_label = !decoration.is_empty();
        if beveled {
          texture.prepare_shape_material(shape);
          // A separate backdrop leaves the opaque face on the same fixed
          // lighting lattice as the solid without effects.
          if (identity_effects || scene_backdrop.is_some())
            && (decoration.is_empty() || plane.is_some())
            && shape.contour_width.is_none_or(|width| width.to_emu() == 0)
            && frontal_bevel
            && let [common::DisplayItem::Path(path)] = display_items.as_slice()
            && path.closed
            && path.stroke.is_none()
            && let common::Fill::Solid(color) = path.fill
            && color.a == 255
          {
            texture.set_powerpoint_fixed_solid_face(RgbColor {
              r: color.r,
              g: color.g,
              b: color.b,
            });
          }
        }
        if plane.is_some() {
          return Some((geometry.clone(), texture));
        }
        let mut physical = geometry
          .realize_shape_mesh(&path, realization, raster.pixels_per_point)
          .unwrap_or_else(|| geometry.clone())
          .with_shape_profile_realization(realization, raster.pixels_per_point);
        let pen_width = if compound_face.is_some() {
          shape_solid::uniform_pen_width(&display_items, path_extrusions)
        } else if member_outline.is_some() {
          path.stroke.as_ref().map(|pen| pen.width)
        } else {
          None
        };
        let pen_density = static_target
          .filter(|_| context.worksheet_bevel_geometry().is_some())
          .map_or(raster.pixels_per_point, |t| mesh_mapping(t).scale_x);
        physical.bevel_pen_radius_px = pen_width.map(|w| w.0 * pen_density * 0.5);
        physical.bevel_has_stroked_fill = pen_width.is_some()
          && display_items.iter().enumerate().any(|(index, item)| {
            path_extrusions.get(index).copied().unwrap_or(true)
              && matches!(item, common::DisplayItem::Path(path)
                if path.closed && !matches!(path.fill, common::Fill::None))
          });
        if let Some(center) = compound_face
          .as_ref()
          .and_then(|face| face.pen_center.as_ref())
        {
          physical.set_bevel_pen_center(&center.commands, realization, raster.pixels_per_point);
        }
        Some((physical, texture))
      });
      let picture_surface =
        picture_paint
          .zip(picture_face.as_ref())
          .and_then(|(paint, (_, bounds))| {
            let realization = common::drawingml_3d::TextSurfaceRealizationPlan::for_picture(
              material,
              *bounds,
              projection,
              shape,
              options,
              raster.pixels_per_point,
            )?;
            let plan = common::drawingml_3d::TextMaterialTexturePlan::from_shape_realization(
              material,
              realization,
            )?;
            let mut texture = paint.slide_texture(plan, shape)?;
            if let Some((radius, remaining)) = picture_soft_edge {
              texture.soften_picture_edges(radius, plan);
              effects = remaining;
            }
            let bevel_geometry = common::drawingml_3d::shape_has_bevel_height(shape).then(|| {
              geometry
                .clone()
                .with_shape_profile_realization(realization, raster.pixels_per_point)
            });
            Some((bevel_geometry, texture))
          });
      let surface =
        picture_surface.or_else(|| member_surface.map(|(mesh, paint)| (Some(mesh), paint)));
      let physical = surface.as_ref().and_then(|(mesh, _)| mesh.as_ref());
      common::drawingml_3d::apply_static_3d_shape_geometry(
        &mut raster.image,
        common::drawingml_3d::Static3dShapeSurface {
          material_texture: surface.as_ref().map(|(_, texture)| texture),
          lighting: if physical.is_some() {
            common::drawingml_3d::Static3dGeometryLighting::PowerPointShape
          } else {
            common::drawingml_3d::Static3dGeometryLighting::Shape
          },
          two_sided_extrusion: picture_paint.is_some()
            || matches!(display_items.as_slice(), [common::DisplayItem::Image(_)]),
          geometry: physical.unwrap_or(geometry),
          material_geometry: material,
          uniform_paint_opacity: projected_color.map(|_| 1.0).or_else(|| {
            match display_items.as_slice() {
              [common::DisplayItem::Path(path)] if static_target.is_none() => match path.fill {
                common::Fill::Solid(color) => Some(f32::from(color.a) / 255.0),
                _ => None,
              },
              [common::DisplayItem::Image(image)] => image::load_from_memory(&image.bytes)
                .ok()
                .and_then(|source| uniform_image_paint_opacity(&source)),
              _ => None,
            }
          }),
          // Fixed-output tiles resolve the mesh on their own eight-sample
          // targets and sample from the independently realized material.
          rasterization: if let Some(tiles) = &mesh_tiles {
            common::drawingml_3d::Static3dShapeRasterization::TiledMesh(tiles)
          } else if let Some((_, fill)) = frontal_rectangle.filter(|_| static_target.is_some()) {
            common::drawingml_3d::Static3dShapeRasterization::FrontalRectangle(fill)
          } else if plane.is_some() && physical.is_some() {
            common::drawingml_3d::Static3dShapeRasterization::Multisample8MaterialAlpha
          } else if static_target.is_some() && scene_backdrop.is_none() && !mesh_in_image_space {
            common::drawingml_3d::Static3dShapeRasterization::SourceAntialias
          } else {
            common::drawingml_3d::Static3dShapeRasterization::Multisample8
          },
        },
        scene,
        projection,
        shape,
        options,
      );
      if let Some((image, bounds, mapping)) = printer_label {
        // Both solids already have printer-density coverage. The text uses
        // its continuous camera rectangle on the shape grid. Sampling the
        // independently enclosed PDF rectangle through the shape material
        // texture shifts and filters the glyph edges a second time.
        common::drawingml_shape_raster::composite_label_on_raster(
          &mut raster.image,
          &image,
          bounds,
          mapping,
        );
        painted_label = true;
      }
    } else {
      let source_boundary = common::drawingml_shape_raster::static_3d_raster_source_boundary(
        &display_items,
        raster_bounds,
        raster.pixels_per_point,
      );
      common::drawingml_3d::apply_static_3d_raster(
        &mut raster.image,
        scene,
        // The source bitmap uses pixel-edge coordinates; PowerPoint's
        // projected 3-D viewport uses Direct3D 9 integer pixel centers.
        // Retained meshes select that convention through their sample grid
        // or geometry_mapping above. The raster fallback needs the same
        // conversion after projection, without shifting texture coordinates,
        // normals, camera angles, or the physical source rectangle.
        projection.with_viewport_translation_px(-0.5, -0.5),
        shape,
        options,
        source_boundary.as_ref(),
        common::drawingml_3d::Static3dGeometryLighting::Shape,
      );
    }
  }
  let backdrop_layer = scene_backdrop
    .as_ref()
    .and_then(|scene| {
      scene
        .layer
        .as_ref()
        .map(|layer| (layer, scene.target.page_mapping))
    })
    .or(projected_reflection);
  let casts_front_text = scene_backdrop
    .as_ref()
    .is_some_and(|scene| scene.casts_front_text);
  let monochrome_picture_glow = worksheet_picture_glow
    && context
      .worksheet_clip()
      .zip(backdrop_layer)
      .is_some_and(|(clip, (_, mapping))| {
        let x = clip.origin.x.0;
        let y = clip.origin.y.0;
        let col = |pt: f32| {
          (pt.mul_add(mapping.scale_x, mapping.translate_x).round() as u32)
            .min(raster.image.width())
        };
        let row = |pt: f32| {
          (pt.mul_add(mapping.scale_y, mapping.translate_y).round() as u32)
            .min(raster.image.height())
        };
        let left = col(x);
        let top = row(y);
        let width = col(x + clip.size.width.0).saturating_sub(left);
        let height = row(y + clip.size.height.0).saturating_sub(top);
        use image::GenericImageView as _;
        raster
          .image
          .view(left, top, width, height)
          .pixels()
          .all(|(_, _, pixel)| {
            let [r, g, b, a] = pixel.0;
            a == 0 || (r == g && g == b)
          })
      });
  if let Some((layer, mapping)) = backdrop_layer {
    display_items.extend(
      label
        .backdrop_items(casts_front_text)
        .filter_map(effect_copy_item)
        .map(common_display_item),
    );
    if layer
      .composite(
        &mut raster.image,
        &display_items,
        mapping,
        raster.pixels_per_point,
      )
      .is_none()
    {
      return false;
    }
  }
  if !effects.effects.is_empty() {
    common::drawingml_image_effects::scale_container_pixel_lengths(
      &mut effects,
      raster.pixels_per_point / (96.0 / 72.0),
    );
    if common::drawingml_image_effects::apply_container_to_padded_image_with_sources_on_raster(
      &mut raster.image,
      &effects,
      common::drawingml_image_effects::ImageEffectSourceGeometry {
        paint_left_px: (paint_bounds.left_pt - relative_left) * raster.pixels_per_point,
        paint_top_px: (paint_bounds.top_pt - relative_top) * raster.pixels_per_point,
        paint_width_px: (paint_bounds.right_pt - paint_bounds.left_pt) * raster.pixels_per_point,
        paint_height_px: (paint_bounds.bottom_pt - paint_bounds.top_pt) * raster.pixels_per_point,
        shadow_anchor_left_px: -relative_left * raster.pixels_per_point,
        shadow_anchor_top_px: -relative_top * raster.pixels_per_point,
        shadow_anchor_width_px: context.bounds.size.width.0 * raster.pixels_per_point,
        shadow_anchor_height_px: context.bounds.size.height.0 * raster.pixels_per_point,
        anchor_left_px: -relative_left * raster.pixels_per_point,
        anchor_top_px: -relative_top * raster.pixels_per_point,
        anchor_width_px: context.bounds.size.width.0 * raster.pixels_per_point,
        anchor_height_px: context.bounds.size.height.0 * raster.pixels_per_point,
        ramp_left_px: -relative_left * raster.pixels_per_point,
        ramp_top_px: -relative_top * raster.pixels_per_point,
        ramp_width_px: context.bounds.size.width.0 * raster.pixels_per_point,
        ramp_height_px: context.bounds.size.height.0 * raster.pixels_per_point,
      },
      common::drawingml_image_effects::ImageEffectSourceImages {
        fill: raster.fill_image.as_ref(),
        line: raster.line_image.as_ref(),
        fill_line: raster.fill_line_image.as_ref(),
        children: raster.children_image.as_ref(),
        effect_mask: None,
        reflection_paint: None,
        bounds: Default::default(),
      },
      reflection_raster_scale,
    )
    .is_none()
    {
      return false;
    }
  }
  if let Some([width, height]) = static_target.and_then(|target| target.compact_output_size) {
    raster.image =
      common::drawingml_shape_raster::resize_printer_bitmap(raster.image, (width, height));
  }
  let mut image_bounds = if let Some(bounds) = member_bounds {
    bounds
  } else if let Some((_, display, _, _)) = mapped_source {
    display
  } else if uniform_static_raster_grid {
    // This source is painted/projected at a uniform density, then allocated
    // with outward integer extents. Compressing it back into the fractional
    // requested extent changes every projected coordinate. Preserve the
    // actual sample spacing; explicitly mapped targets above own their own
    // independent display transform.
    raster.bounds_at_pixel_density(raster_bounds.origin)
  } else {
    raster_bounds
  };
  // Vector shadows sampled in place already use the full printer span.
  // The PDF rectangle ends at the center of the terminal sample.
  if let Some(sample) = backdrop_sample_bounds
    && ((static_target.is_none() && positioned_vector_shadow)
      || raster.crop_to_office_sample(sample, raster_bounds))
  {
    image_bounds = sample;
    if simple_shadow_pixels_per_point.is_some() {
      image_bounds = powerpoint_sampled_image_bounds(
        sample,
        raster.image.width(),
        raster.image.height(),
        raster.pixels_per_point,
      );
    }
  }
  if let Some(clip) = context.worksheet_clip()
    && scene_backdrop
      .as_ref()
      .is_some_and(|scene| scene.layer.is_some())
  {
    image_bounds = crop_shape_effect_bitmap_to_page(
      &mut raster.image,
      image_bounds,
      clip,
      worksheet_picture_glow && !monochrome_picture_glow,
    );
  }
  let content_type = if worksheet_picture_glow && scene_backdrop.is_some() {
    let half_sample = 0.5 / context.fixed_output.pixels_per_point();
    image_bounds.size.width.0 -= half_sample;
    image_bounds.size.height.0 -= half_sample;
    common::drawingml_shape_raster::associate_effect_rgb_with_black_matte(&mut raster.image);
    if monochrome_picture_glow {
      common::OFFICE_BLACK_MATTED_PNG_CONTENT_TYPE
    } else {
      common::EXCEL_METAFILE_SCENE_BITMAP_CONTENT_TYPE
    }
  } else if completed_scene || (frontal_rectangle.is_some() && simple_target.is_some()) {
    "application/vnd.ooxmlsdk.powerpoint-scene+png"
  } else if context.scene3d.is_some() && context.shape3d.is_some() {
    "application/vnd.ooxmlsdk.powerpoint-static-3d+png"
  } else {
    "image/png"
  };
  let Some(effect_image) = shape_effect_image(
    &raster.image,
    image_bounds,
    bitmap_overlay_clip.unwrap_or(shadow_exclusion_clip),
    content_type,
  ) else {
    return false;
  };
  if inner_shadow_layer && let PageItem::Path(fill) = &mut items[content_start] {
    let outline = fill.stroke.take().map(|stroke| common::PathItem {
      fill: common::Fill::None,
      stroke: Some(stroke),
      ..fill.clone()
    });
    items.push(effect_image);
    items.extend(outline.map(PageItem::Path));
  } else if preserve_vector_source {
    items.insert(content_start, effect_image);
  } else {
    items.truncate(content_start);
    items.push(effect_image);
    items.extend(semantic_overlays);
  }
  if painted_label {
    label.items.clear();
  }
  label.front_shadow_painted = backdrop_layer.is_some() && casts_front_text;
  if let (Some(cache), Some(key)) = (cache, cache_key) {
    cache.store(key, &items[content_start..], label.front_shadow_painted);
  }
  true
}

fn render_double_preset_shadow(
  items: &mut Vec<PageItem>,
  start: usize,
  context: ShapeEffectRasterContext<'_>,
  effects: &common::drawingml_image_effects::ImageEffectContainer,
  label: &mut ShapeEffectText<'_>,
) -> bool {
  use common::drawingml_image_effects::{ImageEffectContainer, ImageEffectContainerKind};

  let Some((index, pair)) = effects
    .effects
    .iter()
    .enumerate()
    .find_map(|(index, effect)| {
      let ImageEffect::Container(shadows) = effect else {
        return None;
      };
      if shadows.kind != ImageEffectContainerKind::Sibling {
        return None;
      }
      match shadows.effects.as_slice() {
        [
          near @ ImageEffect::OuterShadow { .. },
          far @ ImageEffect::OuterShadow { .. },
        ] => Some((index, [far, near])),
        _ => None,
      }
    })
  else {
    return false;
  };
  let mut foreground_effects = effects.clone();
  foreground_effects.effects.remove(index);
  let unchanged_foreground = foreground_effects.is_identity();
  if context.fixed_output.forbids_transparency {
    if !unchanged_foreground {
      return false;
    }
    // The archival writer drops both shadow masks and replays the shape.
    let copy = effect_copy_items(&items[start..]);
    items.splice(start..start, copy);
    return true;
  }
  // Each shadow casts the same source on its own printer grid. Paint the
  // distant layer first and keep the unshadowed foreground as vector paint.
  let caster_bounds =
    shape_backdrop::flat_shape_ink_bounds(&items[start..]).unwrap_or(context.bounds);
  let mut backdrops = Vec::with_capacity(pair.len());
  for shadow in pair {
    let layer = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: vec![
        shadow.clone(),
        ImageEffect::Container(ImageEffectContainer {
          kind: ImageEffectContainerKind::Tree,
          effects: vec![ImageEffect::Identity],
        }),
      ],
    };
    let mut source = effect_copy_items(&items[start..]);
    let source_count = source.len();
    if !finish_shape_effect_raster(
      &mut source,
      0,
      ShapeEffectRasterContext {
        source: Some(ShapeEffectSource::Resolved(&layer)),
        bounds: caster_bounds,
        outlined_opaque_fill: Some(false),
        flat_shadow_clip: None,
        ..context
      },
    ) {
      return false;
    }
    if source.len() == source_count + 1 && matches!(source[0], PageItem::Image(_)) {
      backdrops.push(source.swap_remove(0));
    } else if source.len() != source_count {
      return false;
    }
  }
  if unchanged_foreground {
    items.splice(start..start, backdrops);
    return true;
  }
  let mut foreground = items[start..].to_vec();
  if !render_shape_effect_raster(
    &mut foreground,
    0,
    ShapeEffectRasterContext {
      source: Some(ShapeEffectSource::Resolved(&foreground_effects)),
      ..context
    },
    None,
    None,
    &[],
    label,
  ) {
    return false;
  }
  items.splice(start.., backdrops.into_iter().chain(foreground));
  true
}

fn shape_rotation_about_center(frame: common::Rect, roll: f32) -> Affine {
  let center = (
    f64::from(frame.origin.x.0 + frame.size.width.0 * 0.5),
    f64::from(frame.origin.y.0 + frame.size.height.0 * 0.5),
  );
  Affine::rotate_about(f64::from(roll).to_radians(), center)
}

fn is_orthographic_front_plane(scene: &a::Scene3DType) -> bool {
  scene.camera.preset == a::PresetCameraValues::OrthographicFront
    && scene.camera.rotation.as_ref().is_none_or(|rotation| {
      rotation.latitude.rem_euclid(21_600_000) == 0
        && rotation.longitude.rem_euclid(21_600_000) == 0
    })
}

fn page_fixed_brush_frame(
  bounds: common::Rect,
  paths: &[common::DrawingPath],
  roll: f32,
) -> (common::Rect, Affine) {
  let model_to_brush = shape_rotation_about_center(bounds, roll);
  (
    drawing_paths_bounds(paths, model_to_brush).unwrap_or(bounds),
    model_to_brush.inverse(),
  )
}

fn shape_effect_image(
  image: &image::RgbaImage,
  image_bounds: common::Rect,
  clip_path: Vec<common::PathCommand>,
  content_type: &str,
) -> Option<PageItem> {
  let mut png = Cursor::new(Vec::new());
  if PngEncoder::new(&mut png)
    .write_image(
      image.as_raw(),
      image.width(),
      image.height(),
      ColorType::Rgba8.into(),
    )
    .is_err()
  {
    return None;
  }
  Some(PageItem::Image(ImageItem {
    x_pt: image_bounds.origin.x.0,
    y_pt: image_bounds.origin.y.0,
    width_pt: image_bounds.size.width.0,
    height_pt: image_bounds.size.height.0,
    crop: ImageCrop::default(),
    clip_path,
    rotation_deg: 0.0,
    flip_horizontal: false,
    flip_vertical: false,
    data: Bytes::from(png.into_inner()),
    content_type: Some(content_type.to_owned()),
    blip_compression_state: common::BlipCompressionState::NotApplicable,
    metafile_monochrome_dib_palette_override: None,
    metafile_background_color: None,
    metafile_external_header: None,
    metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
    metafile_semantic_text_includes_raster_backdrop: false,
    alt_text: None,
    hyperlink_url: None,
    floating: false,
    behind_text: false,
  }))
}

fn realize_powerpoint_solid_source_strokes(
  items: &mut [common::DisplayItem<'_>],
  print_scale: f32,
) {
  // A physical bevel, extrusion or contour uses at least a one-point pen,
  // including a painted zero-width hairline. A flat face and a zero-height
  // bevel retain the authored width. The same pen owns the mesh and caster.
  for stroke in items.iter_mut().filter_map(common::DisplayItem::stroke_mut) {
    stroke.width.0 = stroke.width.0.max(print_scale);
  }
}

fn uniform_image_paint_opacity(image: &image::DynamicImage) -> Option<f32> {
  if !image.color().has_alpha() {
    return Some(1.0);
  }
  let mut pixels = image.pixels();
  let alpha = pixels.next()?.2[3];
  pixels
    .all(|(_, _, pixel)| pixel[3] == alpha)
    .then_some(f32::from(alpha) / 255.0)
}

fn shape_behind_effects(
  effects: &common::drawingml_image_effects::ImageEffectContainer,
) -> Option<common::drawingml_image_effects::ImageEffectContainer> {
  use common::drawingml_image_effects::{
    ImageEffect, ImageEffectContainer, ImageEffectContainerKind,
  };
  if effects.kind != ImageEffectContainerKind::Sibling {
    return None;
  }
  let mut behind = Vec::new();
  let mut has_unchanged_source = false;
  for effect in &effects.effects {
    match effect {
      ImageEffect::Glow { .. } | ImageEffect::OuterShadow { .. } | ImageEffect::Reflection(_) => {
        behind.push(effect.clone())
      }
      ImageEffect::Container(main)
        if main.kind == ImageEffectContainerKind::Tree
          && main.effects.as_slice() == [ImageEffect::Identity] =>
      {
        has_unchanged_source = true;
      }
      _ => return None,
    }
  }
  if !has_unchanged_source || behind.is_empty() {
    return None;
  }
  Some(ImageEffectContainer {
    kind: ImageEffectContainerKind::Sibling,
    effects: behind,
  })
}

fn simple_shape_glow(
  effects: &common::drawingml_image_effects::ImageEffectContainer,
) -> Option<common::drawingml_image_effects::ImageEffect> {
  use common::drawingml_image_effects::{ImageEffect, ImageEffectContainerKind};
  if effects.kind != ImageEffectContainerKind::Sibling || effects.effects.len() != 2 {
    return None;
  }
  let glow = effects.effects.first()?;
  let ImageEffect::Container(main) = effects.effects.get(1)? else {
    return None;
  };
  if main.kind != ImageEffectContainerKind::Tree
    || main.effects.as_slice() != [ImageEffect::Identity]
    || !matches!(glow, ImageEffect::Glow { .. })
  {
    return None;
  }
  Some(glow.clone())
}

fn configure_powerpoint_radial_glow(effect: &mut ImageEffect) {
  use common::drawingml_image_effects::{GlowSpreadKernel, GlowSpreadRadiusRounding};
  if let ImageEffect::Glow {
    spread_ratio,
    spread_kernel,
    spread_radius_rounding,
    ..
  } = effect
  {
    *spread_ratio = 0.5;
    // Fixed-output ellipse, rectangle and rounded-rectangle controls expose
    // radial spread with inward rounding on the effect bitmap.
    *spread_kernel = GlowSpreadKernel::Disk;
    *spread_radius_rounding = GlowSpreadRadiusRounding::Inward;
  }
}

fn powerpoint_glow_bitmap(
  items: &[common::DisplayItem<'static>],
  paint: common::Rect,
  profile: PptxFixedOutputProfile,
  glow: ImageEffect,
) -> Option<(image::RgbaImage, common::Rect)> {
  use common::{drawingml_image_effects as effects, drawingml_shape_raster as raster};

  let ImageEffect::Glow { radius_px, .. } = glow else {
    return None;
  };
  let radius_pt = radius_px * units::POINTS_PER_CSS_PIXEL;
  if !radius_pt.is_finite() || radius_pt <= 0.0 {
    return None;
  }
  let density = profile.simple_shape_glow_pixels_per_point(radius_pt);
  // The two half-radius stages round independently when allocating the
  // printer span. The filter still takes its continuous authored radius.
  let printer_dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let allocation_radius = 2.0 * raster::office_printer_blur_dots(radius_pt * 0.5) * printer_dot;
  let sample = raster::office_shape_shadow_bitmap_sample_bounds(
    paint,
    effects::EffectOutputBounds {
      left_pt: -allocation_radius,
      top_pt: -allocation_radius,
      right_pt: paint.size.width.0 + allocation_radius,
      bottom_pt: paint.size.height.0 + allocation_radius,
    },
    allocation_radius,
    density,
  );
  let mapping = raster::powerpoint_effect_sample_mapping(sample, (0.0, 0.0), density)?;
  let mut bitmap = raster::rasterize_powerpoint_glow_source(items, mapping)?;
  let mut graph = effects::ImageEffectContainer {
    kind: effects::ImageEffectContainerKind::Tree,
    effects: vec![glow],
  };
  effects::use_office_finite_glow_profile(&mut graph);
  effects::scale_container_pixel_lengths(&mut graph, density * units::POINTS_PER_CSS_PIXEL);
  effects::apply_container_to_padded_image_with_sources_on_raster(
    &mut bitmap,
    &graph,
    effects::ImageEffectContentBounds {
      left_px: 0.0,
      top_px: 0.0,
      width_px: mapping.width_px as f32,
      height_px: mapping.height_px as f32,
    }
    .into(),
    Default::default(),
    effects::EffectRasterScale {
      x: mapping.scale_x / density,
      y: mapping.scale_y / density,
    },
  )?;
  let bounds =
    powerpoint_sampled_image_bounds(sample, mapping.width_px, mapping.height_px, density);
  Some((bitmap, bounds))
}

fn simple_glow_pen_allowance_pt(items: &[common::DisplayItem<'_>]) -> f32 {
  // The sample range reserves half an authored pen even for inside alignment.
  // The source raster follows the pen's actual alignment.
  let half_pen = |stroke: &common::Stroke<'_>| stroke.width.0.max(0.0) * 0.5;
  items.iter().fold(0.0_f32, |outset, item| {
    let item_outset = match item {
      common::DisplayItem::Path(path) => path.stroke.as_ref().map_or(0.0, half_pen),
      common::DisplayItem::Rect(rect) => rect.stroke.as_ref().map_or(0.0, half_pen),
      common::DisplayItem::Line(line) => half_pen(&line.stroke),
      common::DisplayItem::Group(group) => simple_glow_pen_allowance_pt(&group.items),
      _ => 0.0,
    };
    outset.max(item_outset)
  })
}

fn shape_paint_bounds(
  items: &[common::DisplayItem<'_>],
  frame: common::Rect,
) -> common::drawingml_image_effects::EffectOutputBounds {
  let mut bounds = common::drawingml_image_effects::EffectOutputBounds {
    left_pt: 0.0,
    top_pt: 0.0,
    right_pt: frame.size.width.0,
    bottom_pt: frame.size.height.0,
  };
  if let Some(stroke) = common::drawingml_stroke::display_items_stroke_bounds(items) {
    bounds.left_pt = bounds.left_pt.min(stroke.origin.x.0 - frame.origin.x.0);
    bounds.top_pt = bounds.top_pt.min(stroke.origin.y.0 - frame.origin.y.0);
    bounds.right_pt = bounds
      .right_pt
      .max(stroke.origin.x.0 + stroke.size.width.0 - frame.origin.x.0);
    bounds.bottom_pt = bounds
      .bottom_pt
      .max(stroke.origin.y.0 + stroke.size.height.0 - frame.origin.y.0);
  }
  bounds
}

/// PowerPoint's straight-line surface reserves conservative cap bounds,
/// independently of the visible stroke. Flat caps retain the terminal pen disk;
/// square caps reserve their circumscribed disk at both ends. The terminal disk
/// follows path direction, including flips, rather than a page-right outset.
/// Same-options Office width/cap/flip/H/V and 15/30/45/60-degree controls establish
/// this allocation contract. It must not change foreground caps or widened ink.
fn powerpoint_line_surface_bounds(
  items: &[common::DisplayItem<'_>],
  frame: common::Rect,
) -> Option<common::drawingml_image_effects::EffectOutputBounds> {
  let (start, end, stroke) = common::drawingml_shape_raster::powerpoint_shadow_line(items)?;
  let dx = end.x.0 - start.x.0;
  let dy = end.y.0 - start.y.0;
  let length = dx.hypot(dy);
  if !length.is_finite() || length <= f32::EPSILON {
    return None;
  }
  let half_width = stroke.width.0 * 0.5;
  let nx = -dy / length * half_width;
  let ny = dx / length * half_width;
  let mut bounds = common::drawingml_image_effects::EffectOutputBounds {
    left_pt: f32::INFINITY,
    top_pt: f32::INFINITY,
    right_pt: f32::NEG_INFINITY,
    bottom_pt: f32::NEG_INFINITY,
  };
  let mut include = |x: f32, y: f32| {
    bounds.left_pt = bounds.left_pt.min(x - frame.origin.x.0);
    bounds.top_pt = bounds.top_pt.min(y - frame.origin.y.0);
    bounds.right_pt = bounds.right_pt.max(x - frame.origin.x.0);
    bounds.bottom_pt = bounds.bottom_pt.max(y - frame.origin.y.0);
  };
  for point in [start, end] {
    include(point.x.0 - nx, point.y.0 - ny);
    include(point.x.0 + nx, point.y.0 + ny);
  }
  let cap = stroke.cap.unwrap_or(common::StrokeCap::Flat);
  let radius = if cap == common::StrokeCap::Square {
    half_width * std::f32::consts::SQRT_2
  } else {
    half_width
  };
  for point in [Some(end), (cap != common::StrokeCap::Flat).then_some(start)]
    .into_iter()
    .flatten()
  {
    include(point.x.0 - radius, point.y.0 - radius);
    include(point.x.0 + radius, point.y.0 + radius);
  }
  Some(bounds)
}

/// The placed image stops half an *actual* sample before the source range's
/// far edge. Integer allocation can make that step differ from nominal DPI.
fn crop_shape_effect_bitmap_to_page(
  image: &mut image::RgbaImage,
  bounds: common::Rect,
  clip: common::Rect,
  color_picture_glow: bool,
) -> common::Rect {
  let left = bounds.origin.x.0.max(clip.origin.x.0);
  let top = bounds.origin.y.0.max(clip.origin.y.0);
  let right = (bounds.origin.x.0 + bounds.size.width.0).min(clip.origin.x.0 + clip.size.width.0);
  let bottom = (bounds.origin.y.0 + bounds.size.height.0).min(clip.origin.y.0 + clip.size.height.0);
  if right <= left || bottom <= top {
    return bounds;
  }
  let clipped = common_rect(left, top, right - left, bottom - top);
  if clipped == bounds {
    return bounds;
  }
  let px_per_pt = image.width() as f32 / bounds.size.width.0;
  let py_per_pt = image.height() as f32 / bounds.size.height.0;
  let origin_x = (left - bounds.origin.x.0) * px_per_pt;
  let origin_y = (top - bounds.origin.y.0) * py_per_pt;
  let span_x = clipped.size.width.0 * px_per_pt;
  let span_y = clipped.size.height.0 * py_per_pt;
  let width = ((origin_x + span_x).round() - origin_x.round()) as u32;
  let height = ((origin_y + span_y).round() - origin_y.round()) as u32;
  if width == 0 || height == 0 {
    return bounds;
  }
  // Excel clips the color glow plane on its existing pixel grid. Its visible
  // interval starts at the center of the first cut sample. Rescaling the
  // whole plane here would also shift the picture inside the glow.
  let sampling = |origin: f32, span: f32, count: u32| {
    if color_picture_glow {
      ((origin.round() - 0.5).max(0.0), 1.0)
    } else {
      (origin, span / count as f32)
    }
  };
  let (origin_x, scale_x) = sampling(origin_x, span_x, width);
  let (origin_y, scale_y) = sampling(origin_y, span_y, height);
  *image = image::RgbaImage::from_fn(width, height, |x, y| {
    let sx = (x as f32 + 0.5).mul_add(scale_x, origin_x - 0.5);
    let sy = (y as f32 + 0.5).mul_add(scale_y, origin_y - 0.5);
    common::drawingml_image_effects::bilinear_sample_premultiplied_hard(image, sx, sy)
  });
  clipped
}

fn powerpoint_sampled_image_bounds(
  sample: common::Rect,
  width: u32,
  height: u32,
  pixels_per_point: f32,
) -> common::Rect {
  let half_nominal_sample = 0.5 / pixels_per_point;
  common_rect(
    sample.origin.x.0,
    sample.origin.y.0,
    (sample.size.width.0 + half_nominal_sample) * (1.0 - 0.5 / width as f32),
    (sample.size.height.0 + half_nominal_sample) * (1.0 - 0.5 / height as f32),
  )
}

fn shape_shadow_exclusion_clip_path(
  items: &[common::DisplayItem<'_>],
  page: super::slide::SlideSize,
) -> Vec<common::PathCommand> {
  simple_shape_glow_exclusion_clip_path(items, common_rect(0.0, 0.0, page.width_pt, page.height_pt))
}

fn simple_shape_glow_exclusion_clip_path(
  items: &[common::DisplayItem<'_>],
  raster_bounds: common::Rect,
) -> Vec<common::PathCommand> {
  let mut fill_contour = None;
  for item in items {
    let commands = match item {
      common::DisplayItem::Path(path) if !matches!(path.fill, common::Fill::None) => {
        Some(path.commands.clone())
      }
      common::DisplayItem::Rect(rect) if !matches!(rect.fill, common::Fill::None) => Some(
        common::drawingml_geometry::rectangle_path_commands(rect.bounds),
      ),
      common::DisplayItem::Image(image) => Some(if image.clip_path.is_empty() {
        common::drawingml_geometry::rectangle_path_commands(image.bounds)
      } else {
        image.clip_path.clone()
      }),
      _ => None,
    };
    let Some(commands) = commands.filter(|commands| !commands.is_empty()) else {
      continue;
    };
    // One leaf shape has one independently painted fill geometry. Refuse to
    // XOR unrelated overlapping fills; those require a future union model.
    if fill_contour.replace(commands).is_some() {
      return Vec::new();
    }
  }
  let Some(fill_contour) = fill_contour else {
    return Vec::new();
  };

  // PowerPoint fixed output paints the glow bitmap through an even-odd clip
  // made from the bitmap extent and the shape's actual fill contour. A
  // no-fill shape deliberately has no inner contour, so its stroked glow is
  // not erased from the interior.
  let mut clip = common::drawingml_geometry::rectangle_path_commands(raster_bounds);
  clip.extend(fill_contour);
  clip
}

fn effect_copy_items(items: &[PageItem]) -> Vec<PageItem> {
  items.iter().filter_map(effect_copy_item).collect()
}

fn effect_copy_item(item: &PageItem) -> Option<PageItem> {
  Some(match item {
    PageItem::Text(text) => {
      let mut text = text.clone();
      text.hyperlink_url = None;
      PageItem::Text(text)
    }
    PageItem::Image(image) => {
      let mut image = image.clone();
      image.alt_text = None;
      image.hyperlink_url = None;
      PageItem::Image(image)
    }
    PageItem::Group {
      mask,
      clip,
      transform,
      blend_mode,
      opacity,
      items,
    } => PageItem::Group {
      mask: mask.clone(),
      clip: clip.clone(),
      transform: *transform,
      blend_mode: *blend_mode,
      opacity: *opacity,
      items: effect_copy_items(items),
    },
    PageItem::LinkArea(_) => return None,
    PageItem::Path(path) => PageItem::Path(path.clone()),
    PageItem::Rect(rect) => PageItem::Rect(*rect),
    PageItem::Line(line) => PageItem::Line(*line),
  })
}

fn reflection_transform(
  effect: &super::drawingml::shape_properties::EffectReflectionProperties,
  frame: TextFrame,
  shape: &Shape,
) -> common::Transform {
  drawingml_effect_transform(
    frame,
    shape,
    EffectTransformParameters {
      scale_x: effect.scale_x,
      scale_y: effect.scale_y,
      horizontal_skew: effect.horizontal_skew,
      vertical_skew: effect.vertical_skew,
      alignment: effect.alignment,
      distance_emu: effect.distance_emu,
      direction: effect.direction,
      rotate_with_shape: effect.rotate_with_shape.unwrap_or(true),
    },
  )
}

fn outer_shadow_transform(
  effect: &super::drawingml::shape_properties::EffectShadowProperties,
  frame: TextFrame,
  shape: &Shape,
) -> common::Transform {
  drawingml_effect_transform(
    frame,
    shape,
    EffectTransformParameters {
      scale_x: effect.scale_x,
      scale_y: effect.scale_y,
      horizontal_skew: effect.horizontal_skew,
      vertical_skew: effect.vertical_skew,
      alignment: effect.alignment,
      distance_emu: effect.distance_emu,
      direction: effect.direction,
      rotate_with_shape: effect.rotate_with_shape.unwrap_or(true),
    },
  )
}

#[derive(Clone, Copy)]
struct EffectTransformParameters {
  scale_x: Option<i32>,
  scale_y: Option<i32>,
  horizontal_skew: Option<i32>,
  vertical_skew: Option<i32>,
  alignment: Option<a::RectangleAlignmentValues>,
  distance_emu: Option<i64>,
  direction: Option<i32>,
  rotate_with_shape: bool,
}

fn drawingml_effect_transform(
  frame: TextFrame,
  shape: &Shape,
  parameters: EffectTransformParameters,
) -> common::Transform {
  let scale_x = parameters.scale_x.unwrap_or(100_000) as f64 / 100_000.0;
  let scale_y = parameters.scale_y.unwrap_or(100_000) as f64 / 100_000.0;
  let skew_x = (parameters.horizontal_skew.unwrap_or_default() as f64 / 60_000.0)
    .to_radians()
    .tan();
  let skew_y = (parameters.vertical_skew.unwrap_or_default() as f64 / 60_000.0)
    .to_radians()
    .tan();
  let (alignment_x, alignment_y) = shadow_alignment(parameters.alignment);
  let anchor_x = f64::from(frame.x_pt + alignment_x * frame.width_pt);
  let anchor_y = f64::from(frame.y_pt + alignment_y * frame.height_pt);
  let distance = f64::from(units::emu_to_points(
    parameters.distance_emu.unwrap_or_default(),
  ));
  let direction = (parameters.direction.unwrap_or_default() as f64 / 60_000.0).to_radians();
  let offset_x = direction.cos() * distance;
  let offset_y = direction.sin() * distance;

  // ECMA-376 Part 1 §20.1.8.61 gives the authored matrix directly as
  // [sx tan(kx) tx; tan(ky) sy ty]. Reflection alignment establishes the
  // origin for that scale/skew/offset matrix.
  let effect_transform = Affine::new([
    scale_x,
    skew_y,
    skew_x,
    scale_y,
    anchor_x + offset_x - scale_x * anchor_x - skew_x * anchor_y,
    anchor_y + offset_y - skew_y * anchor_x - scale_y * anchor_y,
  ]);
  let effect_transform = if parameters.rotate_with_shape {
    let shape_transform = shape_path_transform(frame, shape);
    shape_transform * effect_transform * shape_transform.inverse()
  } else {
    effect_transform
  };
  let [m11, m12, m21, m22, dx, dy] = effect_transform.as_coeffs();
  common::Transform {
    m11: m11 as f32,
    m12: m12 as f32,
    m21: m21 as f32,
    m22: m22 as f32,
    dx: common::Pt(dx as f32),
    dy: common::Pt(dy as f32),
  }
}

fn shape_effect_fill_items(
  import: &PowerPointImport,
  slide: &SlidePersist,
  shape: &Shape,
  fill: &FillProperties,
  frame: TextFrame,
  shape_path: &[common::PathCommand],
) -> Vec<PageItem> {
  let mut items = shape_bitmap_fill_items(
    import,
    slide,
    shape,
    fill,
    ImageFillPlacement {
      frame,
      rotation_deg: shape_visual_rotation_degrees(shape),
      flip_horizontal: shape.flip_h,
      flip_vertical: shape.flip_v,
      crop_bitmap: shape.custom_shape_properties.geometry.is_some(),
      clip_path: shape_path.to_vec(),
      alt_text: None,
      hyperlink_url: None,
    },
  );
  if let Some(paths) = shape_gradient_paths(import, slide, shape, fill, frame, None) {
    items.extend(paths.into_iter().map(|path| PageItem::Path(path.paint)));
    return items;
  }
  let Some(fill) = shape_common_fill(import, slide, shape, fill, frame) else {
    return items;
  };
  let Some(paths) = shape_drawing_paths(shape, frame) else {
    return items;
  };
  for path in paths {
    let closed = path
      .commands
      .iter()
      .any(|command| matches!(command, common::PathCommand::Close));
    items.push(PageItem::Path(common::PathItem {
      bounds: transformed_shape_bounds(frame, shape),
      points: Vec::new(),
      commands: path.commands,
      closed,
      fill: path.fill_mode.apply_to_fill(fill.clone()),
      stroke: None,
    }));
  }
  items
}

fn drawingml_blend_mode(mode: a::BlendModeValues) -> common::BlendMode {
  match mode {
    // DrawingML token `over` is source-over compositing, not the PDF
    // artistic "Overlay" blend mode.
    a::BlendModeValues::Overlay => common::BlendMode::Normal,
    a::BlendModeValues::Multiply => common::BlendMode::Multiply,
    a::BlendModeValues::Screen => common::BlendMode::Screen,
    a::BlendModeValues::Darken => common::BlendMode::Darken,
    a::BlendModeValues::Lighten => common::BlendMode::Lighten,
  }
}

fn has_slide_dashes(stroke: &common::Stroke<'_>) -> bool {
  stroke.dash.is_some()
    || !matches!(
      stroke.preset_dash,
      None | Some(common::StrokeDashPreset::Solid)
    )
}

// PowerPoint includes projecting caps in each dash length. Closed paths
// keep round caps, but use flat dashes for a square cap. Resolve this after
// geometry expansion since one custom shape may have open and closed paths.
fn realize_slide_dashes(path: &mut common::PathItem<'_>) {
  use common::StrokeCap;
  let Some(stroke) = &mut path.stroke else {
    return;
  };
  if !has_slide_dashes(stroke) {
    return;
  }
  // PowerPoint emits a PDF rectangle from the lower left towards the
  // right even after a flip. Rotated shapes keep their original start.
  if let Some(mut rect) =
    common::drawingml_geometry::axis_aligned_rectangle_path_bounds(&path.commands)
  {
    rect.origin.y.0 += rect.size.height.0;
    rect.size.height.0 = -rect.size.height.0;
    path.commands = common::drawingml_geometry::rectangle_path_commands(rect);
  }
  if path.closed && stroke.cap == Some(StrokeCap::Square) {
    stroke.cap = Some(StrokeCap::Flat);
  }
  if !matches!(stroke.cap, Some(StrokeCap::Round | StrokeCap::Square)) {
    return;
  }
  if let Some(dash) = &mut stroke.dash {
    for [mark, gap] in dash.as_chunks_mut::<2>().0 {
      // A mark shorter than the cap becomes a dot. PDF dash lengths
      // must stay nonnegative even when Office exports a negative value.
      mark.0 = (mark.0 - stroke.width.0).max(0.0);
      gap.0 += stroke.width.0;
    }
  } else if let Some(preset) = stroke.preset_dash {
    stroke.dash = stroke.preset_dash_lengths(preset, 1.0);
  }
}

fn shape_line_stroke(
  import: &PowerPointImport,
  slide: &SlidePersist,
  shape: &Shape,
  line: &LineProperties,
  frame: TextFrame,
) -> Option<DisplayStroke> {
  let mut stroke = line_stroke(import, Some(slide), line)?;
  if shape.scene3d.is_some()
    && shape
      .shape3d
      .as_ref()
      .is_some_and(|surface| !common::drawingml_3d::shape_has_authored_depth(surface))
  {
    // PowerPoint's flat 3-D material and silhouette use the same authored
    // join. Its omitted join matches round on the 32-point star.
    stroke.common.join.get_or_insert(common::StrokeJoin::Round);
  } else if let Some(CustomShapeGeometry::Preset(preset)) = &shape.custom_shape_properties.geometry
  {
    common::drawingml_stroke::apply_office_preset_shape_round_join_exception(
      &mut stroke.common,
      Some(preset.preset),
    );
  }
  let LineFill::Gradient(gradient) = &line.fill else {
    return Some(stroke);
  };
  let fill = FillProperties {
    kind: FillKind::Gradient(gradient.clone()),
    placeholder_color: line.placeholder_color.clone(),
  };
  stroke.common.gradient =
    shape_gradient_paths(import, slide, shape, &fill, frame, None).and_then(|paths| {
      paths.into_iter().find_map(|path| match path.paint.fill {
        common::Fill::Gradient(gradient) => Some(gradient),
        _ => None,
      })
    });
  Some(stroke)
}

/// PowerPoint draws every filled region of a flat custom geometry before its
/// pens. A later path's fill must leave an overlapping earlier outline visible.
fn paint_flat_shape_outlines_after_fills(items: &mut Vec<PageItem>, start: usize) {
  let paths = &items[start..];
  let Some(last_fill) = paths
    .iter()
    .rposition(|item| matches!(item, PageItem::Path(p) if !matches!(p.fill, common::Fill::None)))
  else {
    return;
  };
  if !paths[..last_fill]
    .iter()
    .any(|item| matches!(item, PageItem::Path(p) if p.stroke.is_some()))
  {
    return;
  }
  let mut outlines = Vec::new();
  for item in items.split_off(start) {
    let PageItem::Path(mut path) = item else {
      items.push(item);
      continue;
    };
    let filled = !matches!(path.fill, common::Fill::None);
    if filled && let Some(pen) = path.stroke.take() {
      outlines.push(PageItem::Path(common::PathItem {
        fill: common::Fill::None,
        stroke: Some(pen),
        ..path.clone()
      }));
    }
    if filled {
      items.push(PageItem::Path(path));
    } else if path.stroke.is_some() {
      outlines.push(PageItem::Path(path));
    }
  }
  items.extend(outlines);
}

fn drawing_paths_bounds(paths: &[common::DrawingPath], transform: Affine) -> Option<common::Rect> {
  // Page-fixed gradients and pictures fit the transformed geometry. A
  // chevron or folded corner can omit an extremum of the rotated frame.
  let bounds = paths
    .iter()
    .filter(|path| !path.commands.is_empty())
    .map(|path| {
      let path = kurbo::BezPath::from_vec(common::drawingml_geometry::mapped_path_elements(
        &path.commands,
        |point| transform * kurbo::Point::new(f64::from(point.x.0), f64::from(point.y.0)),
      ));
      kurbo::Shape::bounding_box(&path)
    })
    .reduce(|a, b| a.union(b))?;
  Some(common_rect(
    bounds.x0 as f32,
    bounds.y0 as f32,
    bounds.width() as f32,
    bounds.height() as f32,
  ))
}

struct GradientShapePath {
  paint: common::PathItem<'static>,
  extrusion_allowed: bool,
}

fn shape_gradient_paths(
  import: &PowerPointImport,
  slide: &SlidePersist,
  shape: &Shape,
  fill: &FillProperties,
  frame: TextFrame,
  line: Option<&DisplayStroke>,
) -> Option<Vec<GradientShapePath>> {
  let resolved_background;
  let (effective_fill, mut definition_bounds) = if matches!(fill.kind, FillKind::SlideBackground) {
    resolved_background = resolved_slide_background(import, slide)?.fill;
    (
      &resolved_background,
      common_rect(0.0, 0.0, slide.size.width_pt, slide.size.height_pt),
    )
  } else {
    (
      fill,
      common_rect(frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt),
    )
  };
  let FillKind::Gradient(gradient) = &effective_fill.kind else {
    return None;
  };
  let stops = gradient
    .gradient_stop_list
    .as_ref()?
    .gradient_stop
    .iter()
    .filter_map(|stop| {
      let color = stop
        .gradient_stop_choice
        .as_ref()
        .and_then(Color::from_gradient_stop_choice)?;
      let paint = display_paint_for_gradient_stop(
        import,
        Some(slide),
        &color,
        effective_fill.placeholder_color.as_ref(),
      )?;
      Some(common::GradientStop {
        position: stop.position.as_ratio() as f32,
        color: common_rgb(paint.color, paint.opacity),
        scheme: None,
      })
    })
    .collect::<Vec<_>>();
  let mut stops = stops;
  super::gradient::normalize_powerpoint_gradient_stops(
    &mut stops,
    matches!(
      gradient_geometry(gradient),
      a::GradientFillChoice::LinearGradientFill(_)
    ),
  );
  if stops.is_empty() {
    return None;
  }
  let rotate_with_shape = gradient
    .rotate_with_shape
    .as_ref()
    .is_none_or(|value| value.as_bool());
  let has_shape_transform =
    shape_visual_rotation_degrees(shape).abs() > f32::EPSILON || shape.flip_h || shape.flip_v;
  // The camera rotates the complete painted face. rotWithShape controls
  // how its brush is defined in the object's 2-D transform before projection.
  let slide_background = matches!(fill.kind, FillKind::SlideBackground);
  let follows_shape_transform =
    (rotate_with_shape || shape.scene3d.is_some()) && has_shape_transform && !slide_background;
  let paths = shape_drawing_paths(shape, frame)?;
  let (angle_degrees, gradient_line, scaled, path, interpolation) = match gradient_geometry(
    gradient,
  ) {
    a::GradientFillChoice::LinearGradientFill(linear) => {
      let scaled = linear.scaled.as_ref().is_some_and(|value| value.as_bool());
      let local_angle_degrees = linear.angle.unwrap_or_default() as f32 / 60_000.0;
      let authored_roll = shape.rotation.rem_euclid(360.0) as f32;
      let frontal_surface = shape.shape3d.as_ref().filter(|_| {
        !slide_background
          && shape
            .scene3d
            .as_ref()
            .is_some_and(is_orthographic_front_plane)
      });
      let (angle_degrees, brush_to_model) = if !rotate_with_shape
        && frontal_surface.is_some()
        && (authored_roll != 0.0 || shape.flip_h || shape.flip_v)
      {
        // The mesh retains authored flips and defers shape roll to the
        // camera. Fit the page-fixed brush in the rolled shape's bounds,
        // then bring its endpoints back to the mesh's coordinates.
        let (brush_bounds, to_model) =
          page_fixed_brush_frame(definition_bounds, &paths, authored_roll);
        definition_bounds = brush_bounds;
        (local_angle_degrees - authored_roll, Some(to_model))
      } else if follows_shape_transform {
        (
          transformed_gradient_angle(local_angle_degrees, shape),
          Some(shape_path_transform(frame, shape)),
        )
      } else {
        // An untransformed frontal bevel fits its gradient to the visible
        // path for either setting of rotWithShape.
        let frontal_bevel =
          frontal_surface.is_some_and(common::drawingml_3d::shape_has_bevel_height);
        if (has_shape_transform && !slide_background) || frontal_bevel {
          definition_bounds =
            drawing_paths_bounds(&paths, Affine::IDENTITY).unwrap_or(definition_bounds);
        }
        (local_angle_degrees, None)
      };
      let gradient_line = (brush_to_model.is_some() || scaled).then(|| {
        let (start, end) = linear_gradient_line(definition_bounds, local_angle_degrees, scaled);
        brush_to_model.map_or((start, end), |transform| {
          (
            transform_point(start, transform),
            transform_point(end, transform),
          )
        })
      });
      (
        Some(angle_degrees),
        gradient_line,
        scaled,
        None,
        powerpoint_fixed_output_linear_gradient_interpolation(&mut stops),
      )
    }
    a::GradientFillChoice::PathGradientFill(path) => {
      // An outline gradient follows the contour into its local raster
      // even when PowerPoint stores rotWithShape=false.
      let outline = path.path.unwrap_or(a::PathShadeValues::Shape) == a::PathShadeValues::Shape;
      let transform = if follows_shape_transform || (outline && !slide_background) {
        path_gradient_transform(frame, shape)
      } else {
        // Page-fixed path brushes fit the rotated contour. Their focus
        // remains relative to the page axes even on a quarter turn.
        if has_shape_transform && !slide_background {
          definition_bounds =
            drawing_paths_bounds(&paths, Affine::IDENTITY).unwrap_or(definition_bounds);
        }
        common::drawingml_gradient::bind_path_transform_to_bounds(
          common::Transform::default(),
          definition_bounds,
        )
      };
      let (mut path, interpolation) = powerpoint_path_gradient(gradient, path, transform, &stops);
      // An ellipse's shape contour is a radial brush stretched to the
      // frame. Unlike a circle fill it does not enclose the corners.
      if path.kind == common::GradientPathKind::Shape
        && !slide_background
        && matches!(&shape.custom_shape_properties.geometry, Some(CustomShapeGeometry::Preset(preset))
            if preset.preset == a::ShapeTypeValues::Ellipse)
      {
        path.kind = common::GradientPathKind::Circle;
        path.transform = path_gradient_transform(frame, shape);
      }
      (None, None, false, Some(path), interpolation)
    }
  };
  let fill = common::Fill::Gradient(common::GradientFill {
    reflect_linear_tile_for_pdf: false,
    transform_as_normal: false,
    opaque_for_pdf: false,
    stops,
    angle_degrees,
    definition_bounds: Some(definition_bounds),
    line: gradient_line,
    interpolation,
    scaled,
    rotate_with_shape: None,
    path,
  });
  let bounds = transformed_shape_bounds(frame, shape);
  Some(
    paths
      .into_iter()
      .map(|path| {
        let closed = path
          .commands
          .iter()
          .any(|command| matches!(command, common::PathCommand::Close));
        GradientShapePath {
          paint: common::PathItem {
            bounds,
            points: Vec::new(),
            commands: path.commands,
            closed,
            fill: path.fill_mode.apply_to_fill(fill.clone()),
            stroke: path
              .stroke
              .then(|| line.map(|line| line.common.clone()))
              .flatten(),
          },
          extrusion_allowed: path.extrusion_allowed,
        }
      })
      .collect(),
  )
}

fn path_gradient_transform(frame: TextFrame, shape: &Shape) -> common::Transform {
  let top_left = transform_shape_point(common_point(frame.x_pt, frame.y_pt), frame, shape);
  let top_right = transform_shape_point(
    common_point(frame.x_pt + frame.width_pt, frame.y_pt),
    frame,
    shape,
  );
  let bottom_left = transform_shape_point(
    common_point(frame.x_pt, frame.y_pt + frame.height_pt),
    frame,
    shape,
  );
  common::Transform {
    m11: top_right.x.0 - top_left.x.0,
    m12: top_right.y.0 - top_left.y.0,
    m21: bottom_left.x.0 - top_left.x.0,
    m22: bottom_left.y.0 - top_left.y.0,
    dx: top_left.x,
    dy: top_left.y,
  }
}

fn shape_path_commands(shape: &Shape, frame: TextFrame) -> Vec<common::PathCommand> {
  shape_drawing_paths(shape, frame)
    .unwrap_or_default()
    .into_iter()
    .filter(|path| path.fill_mode != common::DrawingPathFillMode::None)
    .flat_map(|path| path.commands)
    .collect()
}

fn shape_stroke_path_commands(shape: &Shape, frame: TextFrame) -> Vec<common::PathCommand> {
  shape_drawing_paths(shape, frame)
    .unwrap_or_default()
    .into_iter()
    .filter(|path| path.stroke)
    .flat_map(|path| path.commands)
    .collect()
}

fn shape_drawing_paths(shape: &Shape, frame: TextFrame) -> Option<Vec<common::DrawingPath>> {
  let mut transform = shape_path_transform(frame, shape);
  let mut connector_pen = None;
  let mut paths = if let Some(geometry) = &shape.legacy_geometry {
    let scale = |extent, displayed: f32| {
      if extent == 0 {
        1.0
      } else {
        displayed / units::emu_to_points(extent)
      }
    };
    let sx = scale(shape.size.cx, frame.width_pt);
    let sy = scale(shape.size.cy, frame.height_pt);
    match geometry {
      LegacyGeometry::Paths {
        paths,
        diagram_connector,
      } => {
        if *diagram_connector {
          connector_pen = shape.legacy_vml_stroke.as_ref();
        }
        transform = transform
          * Affine::translate((f64::from(frame.x_pt), f64::from(frame.y_pt)))
          * Affine::scale_non_uniform(f64::from(sx), f64::from(sy));
        paths.clone()
      }
      LegacyGeometry::DiagramPrimitive {
        preset,
        offset_from_group,
      } => {
        // PowerPoint rounds the child's edges in diagram master units
        // (1/8 pt), then adds the graphicFrame's page translation.
        let axis = |position, extent, relative| {
          let origin = position - relative;
          let snap = |point: f32| (point * 8.0).round() / 8.0;
          (origin + snap(relative), origin + snap(relative + extent))
        };
        let (x0, x1) = axis(frame.x_pt, frame.width_pt, offset_from_group.0 * sx);
        let (y0, y1) = axis(frame.y_pt, frame.height_pt, offset_from_group.1 * sy);
        let primitive = |outset: f32| {
          preset_geometry::paths(
            Some(preset),
            x0 - outset,
            y0 - outset,
            x1 - x0 + 2.0 * outset,
            y1 - y0 + 2.0 * outset,
          )
        };
        let mut paths = primitive(0.0)?;
        for path in &mut paths {
          path.stroke = false;
        }
        if let Some(stroke) = &shape.legacy_vml_stroke {
          // The inner edge of the pen touches the fill even when the
          // diagram is resized. The pen width stays in page points.
          paths.extend(
            primitive(stroke.width.0 * 0.5)?
              .into_iter()
              .map(|mut path| {
                path.fill_mode = common::DrawingPathFillMode::None;
                path
              }),
          );
        }
        paths
      }
    }
  } else {
    match shape.custom_shape_properties.geometry.as_ref() {
      Some(CustomShapeGeometry::Custom(geometry)) => custom_geometry::paths(
        geometry,
        frame.x_pt,
        frame.y_pt,
        frame.width_pt,
        frame.height_pt,
      )?,
      Some(CustomShapeGeometry::Preset(preset)) => preset_geometry::paths_with_quarter_turn_arcs(
        preset,
        frame.x_pt,
        frame.y_pt,
        frame.width_pt,
        frame.height_pt,
      )?,
      None => preset_geometry::paths(
        None,
        frame.x_pt,
        frame.y_pt,
        frame.width_pt,
        frame.height_pt,
      )?,
    }
  };
  for path in &mut paths {
    path.commands = transform_commands(std::mem::take(&mut path.commands), transform);
    if let Some(pen) = connector_pen.filter(|pen| path.stroke && pen.width.0 > 0.0) {
      // PowerPoint strokes the perimeter of the connector's widened shaft.
      // Widen after placement so a stretched group keeps the authored pen width.
      let centerline = common::text_warp_projection::common_commands_to_bez_path(&path.commands);
      let mut style = common::drawingml_stroke::kurbo_stroke_style(pen, 1.0);
      style.dash_pattern.clear();
      path.commands = common::drawingml_geometry::bez_path_commands(kurbo::stroke(
        centerline.iter(),
        &style,
        &kurbo::StrokeOpts::default(),
        0.01,
      ));
      path.fill_mode = common::DrawingPathFillMode::None;
    }
  }
  Some(paths)
}

fn transform_shape_point(point: common::Point, frame: TextFrame, shape: &Shape) -> common::Point {
  transform_point(point, shape_path_transform(frame, shape))
}

fn shape_visual_rotation_degrees(shape: &Shape) -> f32 {
  match (shape.scene3d.as_ref(), shape.shape3d.as_ref()) {
    // A scene without sp3d still rotates the painted 2-D face. There is no
    // static-3D raster stage to consume that camera revolution, so retain its
    // resolved face rotation in the ordinary display transform.
    (Some(scene), None) => {
      -common::drawingml_3d::camera_projection(scene, shape.rotation as f32).face_rotation_degrees
    }
    // A complete static-3D style owns the camera and authored shape rotation;
    // keep its raster source in unrotated model coordinates.
    (Some(_), Some(_)) => 0.0,
    (None, _) => shape.rotation as f32,
  }
}

fn shape_path_transform(frame: TextFrame, shape: &Shape) -> Affine {
  frame_transform(
    frame,
    shape_visual_rotation_degrees(shape),
    shape.flip_h,
    shape.flip_v,
  )
}

fn frame_transform(frame: TextFrame, rotation_deg: f32, flip_h: bool, flip_v: bool) -> Affine {
  let center_x = frame.x_pt + frame.width_pt / 2.0;
  let center_y = frame.y_pt + frame.height_pt / 2.0;
  Affine::translate((-f64::from(center_x), -f64::from(center_y)))
    .then_scale_non_uniform(
      if flip_h { -1.0 } else { 1.0 },
      if flip_v { -1.0 } else { 1.0 },
    )
    .then_rotate(f64::from(rotation_deg.to_radians()))
    .then_translate((f64::from(center_x), f64::from(center_y)).into())
}

fn transformed_shape_bounds(frame: TextFrame, shape: &Shape) -> common::Rect {
  // Sum in the transform's precision. Rounding the far corner to f32
  // first can change the local extent on translation and push a projected
  // backdrop across a printer boundary.
  let bounds = shape_path_transform(frame, shape).transform_rect_bbox(KurboRect::from_origin_size(
    (f64::from(frame.x_pt), f64::from(frame.y_pt)),
    (f64::from(frame.width_pt), f64::from(frame.height_pt)),
  ));
  common_rect(
    bounds.x0 as f32,
    bounds.y0 as f32,
    bounds.width() as f32,
    bounds.height() as f32,
  )
}

fn transformed_gradient_angle(local_angle_degrees: f32, shape: &Shape) -> f32 {
  let mut angle = local_angle_degrees;
  if shape.flip_h {
    angle = 180.0 - angle;
  }
  if shape.flip_v {
    angle = -angle;
  }
  angle + shape_visual_rotation_degrees(shape)
}

fn child_display_offset(shape: &Shape, offset: DisplayOffset) -> DisplayOffset {
  let child_width = if shape.child_size.cx != 0 {
    shape.child_size.cx
  } else {
    shape.size.cx
  };
  let child_height = if shape.child_size.cy != 0 {
    shape.child_size.cy
  } else {
    shape.size.cy
  };
  DisplayOffset(
    offset.0
      * group_child_affine(
        kurbo::Point::new(shape.position.x as f64, shape.position.y as f64),
        kurbo::Vec2::new(shape.size.cx as f64, shape.size.cy as f64),
        kurbo::Point::new(shape.child_position.x as f64, shape.child_position.y as f64),
        kurbo::Vec2::new(child_width as f64, child_height as f64),
      ),
  )
}

#[derive(Clone, Debug)]
struct ImageFillPlacement {
  frame: TextFrame,
  rotation_deg: f32,
  flip_horizontal: bool,
  flip_vertical: bool,
  crop_bitmap: bool,
  clip_path: Vec<common::PathCommand>,
  alt_text: Option<String>,
  hyperlink_url: Option<String>,
}

impl ImageFillPlacement {
  fn stretch_to(&mut self, rectangle: &a::FillRectangle) -> Option<()> {
    let frame = self.frame;
    let (mut destination, outsets) = stretch_fill_rectangle_frame(rectangle, frame)?;
    let transform = frame_transform(
      frame,
      self.rotation_deg,
      self.flip_horizontal,
      self.flip_vertical,
    );
    if transform != Affine::IDENTITY {
      let center = transform_point(
        common_point(
          destination.x_pt + destination.width_pt / 2.0,
          destination.y_pt + destination.height_pt / 2.0,
        ),
        transform,
      );
      destination.x_pt = center.x.0 - destination.width_pt / 2.0;
      destination.y_pt = center.y.0 - destination.height_pt / 2.0;
    }
    if outsets && self.clip_path.is_empty() {
      self.clip_path = transform_commands(
        common::drawingml_geometry::rectangle_path_commands(common_rect(
          frame.x_pt,
          frame.y_pt,
          frame.width_pt,
          frame.height_pt,
        )),
        transform,
      );
    }
    self.frame = destination;
    Some(())
  }
}

fn shape_bitmap_fill_items(
  import: &PowerPointImport,
  slide: &SlidePersist,
  shape: &Shape,
  fill: &FillProperties,
  mut placement: ImageFillPlacement,
) -> Vec<PageItem> {
  let background = matches!(fill.kind, FillKind::SlideBackground)
    .then(|| resolved_slide_background(import, slide))
    .flatten();
  let fill = background.as_ref().map_or(fill, |resolved| &resolved.fill);
  let FillKind::Blip(bitmap) = &fill.kind else {
    return Vec::new();
  };
  if background.is_some() && placement.clip_path.is_empty() {
    return Vec::new();
  }
  let frame = placement.frame;
  let default_tile = a::Tile::default();
  if let Some(tile) = bitmap_tile(&bitmap.source, &default_tile) {
    if !positive_tile_scale(tile) {
      return Vec::new();
    }
    let shape_bounds = transformed_shape_bounds(frame, shape);
    let rotates = background.is_none()
      && bitmap
        .source
        .rotate_with_shape
        .as_ref()
        .is_none_or(|value| value.as_bool());
    let brush_bounds = if background.is_some() {
      // A background tile keeps the page axes and aligns to the actual
      // painted path. A rotated ellipse can be narrower than its frame.
      let path = common::text_warp_projection::common_commands_to_bez_path(&placement.clip_path);
      let bounds = kurbo::Shape::bounding_box(&path);
      common_rect(
        bounds.x0 as f32,
        bounds.y0 as f32,
        bounds.width() as f32,
        bounds.height() as f32,
      )
    } else if rotates {
      common_rect(frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt)
    } else {
      shape_bounds
    };
    if let Some(mut texture) = bitmap_texture(
      import,
      slide,
      bitmap,
      tile,
      fill.placeholder_color.as_ref(),
      brush_bounds,
    ) {
      if rotates {
        texture.transform =
          crate::xlsx::common_transform_from_affine(shape_path_transform(frame, shape));
      }
      texture.alt_text = placement.alt_text;
      let fill = common::Fill::Texture(Box::new(texture));
      let mut path = common::PathItem {
        bounds: shape_bounds,
        commands: placement.clip_path,
        closed: true,
        fill,
        ..Default::default()
      };
      if path.commands.is_empty() {
        path.commands = transform_commands(
          common::drawingml_geometry::rectangle_path_commands(common_rect(
            frame.x_pt,
            frame.y_pt,
            frame.width_pt,
            frame.height_pt,
          )),
          shape_path_transform(frame, shape),
        );
      }
      return vec![PageItem::Path(path)];
    }
    if background.is_some() {
      placement.frame = TextFrame {
        x_pt: brush_bounds.origin.x.0,
        y_pt: brush_bounds.origin.y.0,
        width_pt: brush_bounds.size.width.0,
        height_pt: brush_bounds.size.height.0,
      };
      placement.rotation_deg = 0.0;
      placement.flip_horizontal = false;
      placement.flip_vertical = false;
    }
  } else if background.is_some() {
    // Stretch fills replay the page bitmap through the shape's contour.
    // Keep the page placement and image sampling from the backdrop.
    return background_bitmap_images(import, slide, fill)
      .into_iter()
      .map(|mut image| {
        image.clip_path = placement.clip_path.clone();
        image.alt_text = placement.alt_text.take();
        image.hyperlink_url = placement.hyperlink_url.take();
        PageItem::Image(image)
      })
      .collect();
  }
  let paths = matches!(
    bitmap.source.blip_fill_choice,
    Some(a::BlipFillChoice::Stretch(_))
  )
  .then(|| shape_drawing_paths(shape, frame))
  .flatten();
  if placement.rotation_deg != 0.
    && bitmap
      .source
      .rotate_with_shape
      .as_ref()
      .is_some_and(|value| !value.as_bool())
  {
    let bounds = paths
      .as_deref()
      .and_then(|paths| drawing_paths_bounds(paths, Affine::IDENTITY))
      .unwrap_or_else(|| transformed_shape_bounds(frame, shape));
    placement.frame = TextFrame {
      x_pt: bounds.origin.x.0,
      y_pt: bounds.origin.y.0,
      width_pt: bounds.size.width.0,
      height_pt: bounds.size.height.0,
    };
  }
  let images = blip_fill_image_items(import, slide, fill, placement);
  if let [image] = images.as_slice()
    && let Some(paths) = paths
    && paths.iter().any(|path| {
      !matches!(
        path.fill_mode,
        common::DrawingPathFillMode::None | common::DrawingPathFillMode::Normal
      )
    })
  {
    // Each shaded path owns its own clip, while the bitmap retains the
    // shape-wide stretch and crop. A can's top, for example, is a separate
    // lighter copy of the same bitmap as its body.
    return paths
      .into_iter()
      .filter(|path| path.fill_mode != common::DrawingPathFillMode::None)
      .enumerate()
      .map(|(index, path)| {
        let mut image = image.clone();
        image.clip_path = path.commands;
        if path.fill_mode != common::DrawingPathFillMode::Normal
          && let Some(shaded) = common::drawingml_image_effects::shade_bitmap_fill(
            &image.data,
            image.content_type.as_deref(),
            path.fill_mode,
          )
        {
          image.data = shaded.into();
          image.content_type = Some("image/png".into());
        }
        if index > 0 {
          image.alt_text = None;
          image.hyperlink_url = None;
        }
        PageItem::Image(image)
      })
      .collect();
  }
  images.into_iter().map(PageItem::Image).collect()
}

fn blip_fill_image_items(
  import: &PowerPointImport,
  slide: &SlidePersist,
  fill: &FillProperties,
  placement: ImageFillPlacement,
) -> Vec<ImageItem> {
  let FillKind::Blip(blip_fill) = &fill.kind else {
    return Vec::new();
  };
  let Some(blip) = blip_fill.source.blip.as_ref() else {
    return Vec::new();
  };
  let Some(resource) = blip_fill.image(&slide.image_resources) else {
    return Vec::new();
  };
  blip_fill_image_items_from_resource(
    import,
    slide,
    &blip_fill.source,
    blip,
    resource,
    fill.placeholder_color.as_ref(),
    placement,
  )
}

fn blip_fill_image_items_from_resource(
  import: &PowerPointImport,
  slide: &SlidePersist,
  blip_fill: &a::BlipFill,
  blip: &a::Blip,
  resource: &ImageResource,
  placeholder_color: Option<&Color>,
  mut placement: ImageFillPlacement,
) -> Vec<ImageItem> {
  if !blip_fill
    .rotate_with_shape
    .as_ref()
    .is_some_and(|value| value.as_bool())
  {
    placement.rotation_deg = 0.0;
    placement.flip_horizontal = false;
    placement.flip_vertical = false;
  }
  let image_data = image_data_with_blip_effects(
    import,
    slide,
    resource,
    &blip.blip_choice,
    placeholder_color,
    None,
  );
  let content_type = image_data
    .content_type
    .clone()
    .or_else(|| resource.content_type.clone());

  let crop = blip_source_crop(blip_fill);
  // A missing bitmap mode uses the same defaults as an empty tile element.
  if let Some(tile) = bitmap_tile(blip_fill, &a::Tile::default()) {
    let natural_size = common::drawingml_image_tile::source_size_pt(&resource.data)
      .or_else(|| common::drawingml_image_tile::source_size_pt(&image_data.data))
      .unwrap_or((placement.frame.width_pt, placement.frame.height_pt));
    return tiled_blip_fill_image_items(
      image_data.data,
      content_type,
      tile,
      natural_size,
      crop,
      drawingml_blip_compression_state(blip.compression_state),
      placement,
    );
  }
  // Source selection and destination placement are independent. Signed
  // fillRect offsets stretch the cropped source before the owner clips it.
  if let Some(a::BlipFillChoice::Stretch(stretch)) = &blip_fill.blip_fill_choice
    && let Some(rectangle) = &stretch.fill_rectangle
    && placement.stretch_to(rectangle).is_none()
  {
    return Vec::new();
  }

  let (data, content_type, crop, flip_horizontal, flip_vertical) = if placement.crop_bitmap
    && ((blip_fill.source_rectangle.is_some() && crop != ImageCrop::default())
      || placement.flip_horizontal
      || placement.flip_vertical)
  {
    transform_image_data_to_png(
      &image_data.data,
      crop,
      placement.flip_horizontal,
      placement.flip_vertical,
    )
    .map(|data| {
      (
        data.into(),
        Some("image/png".into()),
        ImageCrop::default(),
        false,
        false,
      )
    })
    .unwrap_or((
      image_data.data,
      content_type,
      crop,
      placement.flip_horizontal,
      placement.flip_vertical,
    ))
  } else {
    (
      image_data.data,
      content_type,
      crop,
      placement.flip_horizontal,
      placement.flip_vertical,
    )
  };

  vec![ImageItem {
    x_pt: placement.frame.x_pt,
    y_pt: placement.frame.y_pt,
    width_pt: placement.frame.width_pt,
    height_pt: placement.frame.height_pt,
    crop,
    clip_path: placement.clip_path,
    rotation_deg: placement.rotation_deg,
    flip_horizontal,
    flip_vertical,
    data,
    content_type,
    blip_compression_state: drawingml_blip_compression_state(blip.compression_state),
    metafile_monochrome_dib_palette_override: None,
    metafile_background_color: None,
    metafile_external_header: None,
    metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
    metafile_semantic_text_includes_raster_backdrop: false,
    alt_text: placement.alt_text,
    hyperlink_url: placement.hyperlink_url,
    floating: false,
    behind_text: false,
  }]
}

fn tiled_blip_fill_image_items(
  data: Bytes,
  content_type: Option<String>,
  tile: &a::Tile,
  natural_size: (f32, f32),
  source_crop: ImageCrop,
  blip_compression_state: common::BlipCompressionState,
  placement: ImageFillPlacement,
) -> Vec<ImageItem> {
  common::drawingml_image_tile::placements(
    (
      placement.frame.x_pt,
      placement.frame.y_pt,
      placement.frame.width_pt,
      placement.frame.height_pt,
    ),
    natural_size,
    tile,
    source_crop,
    1024,
  )
  .into_iter()
  .map(|tile| {
    let tile = common::drawingml_image_tile::rotate_placement_about_frame(
      tile,
      (
        placement.frame.x_pt,
        placement.frame.y_pt,
        placement.frame.width_pt,
        placement.frame.height_pt,
      ),
      placement.rotation_deg,
    );
    ImageItem {
      x_pt: tile.x_pt,
      y_pt: tile.y_pt,
      width_pt: tile.width_pt,
      height_pt: tile.height_pt,
      crop: tile.crop,
      clip_path: placement.clip_path.clone(),
      rotation_deg: placement.rotation_deg,
      flip_horizontal: placement.flip_horizontal ^ tile.flip_horizontal,
      flip_vertical: placement.flip_vertical ^ tile.flip_vertical,
      data: data.clone(),
      content_type: content_type.clone(),
      blip_compression_state,
      metafile_monochrome_dib_palette_override: None,
      metafile_background_color: None,
      metafile_external_header: None,
      metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
      metafile_semantic_text_includes_raster_backdrop: false,
      alt_text: placement.alt_text.clone(),
      hyperlink_url: placement.hyperlink_url.clone(),
      floating: false,
      behind_text: false,
    }
  })
  .collect()
}

fn drawingml_blip_compression_state(
  value: Option<a::BlipCompressionValues>,
) -> common::BlipCompressionState {
  match value {
    None => common::BlipCompressionState::Unspecified,
    Some(a::BlipCompressionValues::Email) => common::BlipCompressionState::Email,
    Some(a::BlipCompressionValues::Screen) => common::BlipCompressionState::Screen,
    Some(a::BlipCompressionValues::Print) => common::BlipCompressionState::Print,
    Some(a::BlipCompressionValues::HighQualityPrint) => {
      common::BlipCompressionState::HighQualityPrint
    }
    Some(a::BlipCompressionValues::None) => common::BlipCompressionState::None,
  }
}

struct ImportedImageData {
  data: Bytes,
  content_type: Option<String>,
}

struct PptxImageEffectColorResolver<'a> {
  import: &'a PowerPointImport,
  slide: Option<&'a SlidePersist>,
  chart_resource: Option<&'a ChartResource>,
  placeholder_color: Option<&'a Color>,
}

impl PptxImageEffectColorResolver<'_> {
  fn resolve(&self, color: Option<Color>) -> Option<ResolvedEffectColor> {
    let color = color?;
    let paint = match (self.slide, self.chart_resource) {
      (Some(slide), Some(chart_resource)) => display_paint_for_chart_color_with_placeholder_policy(
        self.import,
        slide,
        chart_resource,
        &color,
        self.placeholder_color,
        true,
      ),
      _ => display_paint_for_optional_slide_with_transform_precision(
        self.import,
        self.slide,
        &color,
        self.placeholder_color,
      ),
    }?;
    Some(ResolvedEffectColor {
      color: paint.color,
      alpha: (paint.opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
    })
  }
}

impl ImageEffectColorResolver for PptxImageEffectColorResolver<'_> {
  fn blip_fixed_alpha(&self, effect: &a::AlphaModulationFixed) -> ImageEffect {
    let ratio = effect
      .amount
      .map(common::drawingml_image_effects::office_alpha_modulate_amount)
      .unwrap_or(1.0);
    // The bitmap opacity is realized to A8 before it modulates the source.
    // The downward FLOAT conversion distinguishes the 10%, 50% and 70% ties.
    let opacity = f64::from(units::gdiplus_round_down_f32(ratio)) * 255.0;
    ImageEffect::PowerPointBlipAlphaModulate((ratio < 1.0).then_some(opacity.round() as u8))
  }

  fn alpha_inverse(&self, choice: &a::AlphaInverseChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_alpha_inverse_choice(choice))
  }

  fn color_from(&self, choice: &a::ColorFromChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_color_from_choice(choice))
  }

  fn color_to(&self, choice: &a::ColorToChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_color_to_choice(choice))
  }

  fn color_replacement(&self, choice: &a::ColorReplacementChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_color_replacement_choice(choice))
  }

  fn duotone(&self, choice: &a::DuotoneChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_duotone_choice(choice))
  }

  fn solid_fill(&self, choice: &a::SolidFillChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_solid_fill_choice(choice))
  }

  fn gradient_stop(&self, choice: &a::GradientStopChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_gradient_stop_choice(choice))
  }

  fn foreground(&self, choice: &a::ForegroundColorChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_foreground_color_choice(choice))
  }

  fn background(&self, choice: &a::BackgroundColorChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_background_color_choice(choice))
  }

  fn glow(&self, choice: &a::GlowChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_glow_choice(choice))
  }

  fn inner_shadow(&self, choice: &a::InnerShadowChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_inner_shadow_choice(choice))
  }

  fn outer_shadow(&self, choice: &a::OuterShadowChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_outer_shadow_choice(choice))
  }

  fn preset_shadow(&self, choice: &a::PresetShadowChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_preset_shadow_choice(choice))
  }

  fn extrusion_color(&self, choice: &a::ExtrusionColorChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_extrusion_color_choice(choice))
  }

  fn contour_color(&self, choice: &a::ContourColorChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_contour_color_choice(choice))
  }

  fn blip_fill(
    &self,
    fill: &a::BlipFill,
  ) -> Option<common::drawingml_image_effects::ImageEffectFill> {
    let blip = fill.blip.as_ref()?;
    let relationship_id = blip.embed.as_deref()?;
    let resource = self
      .chart_resource
      .and_then(|chart| chart.image_resources.get(relationship_id))
      .or_else(|| self.slide?.image_resources.get(relationship_id))?;
    let effects = common::drawingml_image_effects::from_blip_choices(
      &blip.blip_choice,
      resource.content_type.as_deref(),
      self,
    );
    common::drawingml_image_effects::raster_fill_image(
      &resource.data,
      resource.content_type.as_deref(),
      &effects,
      common::drawingml_image_effects::ImageEffectColorSpace::EmbeddedIcc,
    )
  }
}

// Picture placements share the slide cache and may consume their source
// rectangle during effect processing. Tile and shape fills own their crops.
struct PictureEffectTarget<'a> {
  cache: &'a PptxDisplayCache,
  metafile_raster: Option<PowerPointMetafileEffectRaster>,
  crop: Option<&'a mut ImageCrop>,
}

fn image_data_with_blip_effects(
  import: &PowerPointImport,
  slide: &SlidePersist,
  resource: &ImageResource,
  blip_choices: &[a::BlipChoice],
  placeholder_color: Option<&Color>,
  mut target: Option<PictureEffectTarget<'_>>,
) -> ImportedImageData {
  let content_type = resource.content_type.as_deref();
  let effects = common::drawingml_image_effects::from_blip_choices(
    blip_choices,
    content_type,
    &PptxImageEffectColorResolver {
      import,
      slide: Some(slide),
      chart_resource: None,
      placeholder_color,
    },
  );
  // A blip with only neutral luminance retains its source representation,
  // including JPEG compression. Rasterize when another effect needs pixels.
  if effects.iter().any(|effect| {
    !matches!(
      effect,
      ImageEffect::Luminance {
        brightness: None | Some(0),
        contrast: None | Some(0),
      }
    )
  }) {
    // A master can replay the same metafile on every slide. The printer
    // extent and raster scale belong to the cache key, the origin does not.
    if let Some(target) = target.as_ref()
      && let Some(raster) = target.metafile_raster
      && let Some(data) = target.cache.picture(
        &resource.data,
        PictureOperation::MetafileEffects {
          raster,
          content_type: resource.content_type.clone(),
          effects: effects.clone(),
        },
      )
    {
      return ImportedImageData {
        data,
        content_type: Some(common::OFFICE_BLACK_MATTED_PNG_CONTENT_TYPE.into()),
      };
    }
    let prepare = |operation: PictureOperation| match &target {
      Some(target) => target.cache.picture(&resource.data, operation),
      None => operation.prepare(&resource.data),
    };
    let jpeg = matches!(content_type, Some("image/jpeg" | "image/jpg"));
    let crop = target
      .as_ref()
      .and_then(|target| target.crop.as_deref())
      .copied()
      .unwrap_or_default();
    if (jpeg || crop != ImageCrop::default())
      && let [ImageEffect::ColorChange(change)] = effects.as_slice()
      && change.use_alpha
      && change.to_alpha == 0
    {
      let mut change = *change;
      if jpeg {
        // PowerPoint includes both endpoints of the ±16 interval
        // when making a JPEG color key transparent.
        change.tolerance = 16;
      }
      if let Some(data) = prepare(PictureOperation::ColorKeyCrop(crop, change)) {
        if let Some(crop) = target.as_mut().and_then(|t| t.crop.as_deref_mut()) {
          *crop = ImageCrop::default();
        }
        return ImportedImageData {
          data,
          content_type: Some("image/png".into()),
        };
      }
    }
    // A metafile needs rasterization before effects. Keep its original
    // crop when the bitmap-only key operation could not consume it.
    if let Some(data) = prepare(PictureOperation::BlipEffects {
      content_type: resource.content_type.clone(),
      effects,
    }) {
      return ImportedImageData {
        data,
        content_type: Some("image/png".into()),
      };
    }
  }
  ImportedImageData {
    data: resource.data.clone(),
    content_type: resource.content_type.clone(),
  }
}

#[derive(Clone, Copy, PartialEq)]
struct PowerPointMetafileEffectRaster(
  common::drawingml_shape_raster::FixedOutputMetafileEffectRaster,
);

impl PowerPointMetafileEffectRaster {
  fn new(frame: TextFrame, profile: PptxFixedOutputProfile) -> Option<Self> {
    common::drawingml_shape_raster::FixedOutputMetafileEffectRaster::from_printer_size(
      [frame.width_pt, frame.height_pt].map(units::gdiplus_printer_extent),
      profile.raster_dpi,
    )
    .map(Self)
  }

  fn position(self, image: &mut ImageItem, page_height: f32) {
    let [width, height] = self
      .0
      .printer_size
      .map(|dots| dots as f32 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI);
    [image.x_pt, image.y_pt, image.width_pt, image.height_pt] = units::office_image_matrix_bounds(
      page_height,
      image.x_pt,
      page_height - image.y_pt - height,
      width,
      height,
    );
  }
}

#[cfg(test)]
fn office_alpha_modulate_amount(value: DrawingmlPercentageValue) -> f64 {
  common::drawingml_image_effects::office_alpha_modulate_amount(value)
}

#[cfg(test)]
fn duotone_component(luminance: u8, first: u8, second: u8) -> u8 {
  common::drawingml_image_effects::duotone_component(luminance, first, second)
}

fn blip_source_crop(blip_fill: &a::BlipFill) -> ImageCrop {
  blip_fill
    .source_rectangle
    .as_ref()
    .map(image_crop_from_source_rectangle)
    .unwrap_or_default()
}

fn stretch_fill_rectangle_frame(
  rect: &a::FillRectangle,
  frame: TextFrame,
) -> Option<(TextFrame, bool)> {
  let left = drawingml_percent_ratio(rect.left.as_ref());
  let top = drawingml_percent_ratio(rect.top.as_ref());
  let right = drawingml_percent_ratio(rect.right.as_ref());
  let bottom = drawingml_percent_ratio(rect.bottom.as_ref());
  let width_ratio = 1.0 - left - right;
  let height_ratio = 1.0 - top - bottom;
  if width_ratio <= f32::EPSILON || height_ratio <= f32::EPSILON {
    return None;
  }
  Some((
    TextFrame {
      x_pt: frame.x_pt + frame.width_pt * left,
      y_pt: frame.y_pt + frame.height_pt * top,
      width_pt: frame.width_pt * width_ratio,
      height_pt: frame.height_pt * height_ratio,
    },
    [left, top, right, bottom]
      .into_iter()
      .any(|edge| edge < 0.0),
  ))
}

fn image_crop_from_source_rectangle(rect: &a::SourceRectangle) -> ImageCrop {
  // CropQuotientsFromSrcRect clamps negative srcRect edges to zero before
  // deriving crop quotients.
  let left = drawingml_percent_ratio(rect.left.as_ref()).max(0.0);
  let top = drawingml_percent_ratio(rect.top.as_ref()).max(0.0);
  let right = drawingml_percent_ratio(rect.right.as_ref()).max(0.0);
  let bottom = drawingml_percent_ratio(rect.bottom.as_ref()).max(0.0);
  if left + right >= 1.0 || top + bottom >= 1.0 {
    return ImageCrop::default();
  }
  ImageCrop {
    left,
    top,
    right,
    bottom,
  }
}

fn drawingml_percent_ratio(value: Option<&DrawingmlPercentageValue>) -> f32 {
  value.map(|value| value.as_ratio() as f32).unwrap_or(0.0)
}

fn has_flat_text(body: &TextBody) -> bool {
  matches!(
    body
      .body_properties
      .as_deref()
      .and_then(|p| p.body_properties_choice2.as_ref()),
    Some(a::BodyPropertiesChoice2::FlatText(_))
  )
}

fn camera_keeps_front_text_plane(scene: &a::Scene3DType) -> bool {
  common::drawingml_3d::projection_preserves_source_plane_coverage(
    common::drawingml_3d::camera_projection(scene, 0.0),
  )
}

/// PowerPoint projects the center of the preset text rectangle before
/// applying body insets. The label itself follows only the shape's page roll.
/// Varying flatTx@z leaves this slide text plane at the same depth.
fn flat_text_offset(shape: &Shape, frame: TextFrame, text_rect: TextFrame) -> Option<(f32, f32)> {
  use kurbo::Shape as _;
  let scene = shape.scene3d.as_ref()?;
  let path =
    common::text_warp_projection::common_commands_to_bez_path(&shape_path_commands(shape, frame));
  if path.is_empty() {
    return None;
  }
  let center = path.bounding_box().center();
  let dx = text_rect.x_pt + text_rect.width_pt * 0.5 - center.x as f32;
  let dy = text_rect.y_pt + text_rect.height_pt * 0.5 - center.y as f32;
  let angle = shape.rotation as f32;
  let camera = common::drawingml_3d::camera_projection(scene, angle);
  let (px, py) =
    common::drawingml_3d::project_local(camera, dx, dy, 0.0, frame.width_pt, frame.height_pt);
  let (sin, cos) = angle.to_radians().sin_cos();
  Some((px - (dx * cos - dy * sin), py - (dx * sin + dy * cos)))
}

fn lower_text_body(
  context: PptxLoweringContext<'_>,
  shape: &Shape,
  offset: DisplayOffset,
  source_path: &[usize],
  text_body: &TextBody,
  items: &mut Vec<PageItem>,
  summary: Option<&mut PptxLayoutSummary>,
) -> Option<common::Rect> {
  let item_start = items.len();
  // Mirroring the vertical axis reverses the reading baseline. PowerPoint
  // turns the text through half a revolution and keeps glyphs readable.
  let flat_text = shape.scene3d.is_some() && has_flat_text(text_body);
  let frontal_camera = shape.shape3d.is_some()
    && shape
      .scene3d
      .as_ref()
      .is_some_and(camera_keeps_front_text_plane);
  let visible_shape_rotation = if flat_text || frontal_camera {
    shape.rotation as f32
  } else {
    shape_visual_rotation_degrees(shape)
  } + if shape.flip_v { 180.0 } else { 0.0 };
  let text_rect = shape_text_rectangle(shape, offset);
  // A preset text warp is shape geometry, so its paths use the outer shape
  // coordinate space. The bodyPr insets still constrain ordinary paragraph
  // layout before ECMA-376 Part 1 §20.1.9.19 computes the tight source
  // rectangle, but they must not inset the destination paths. LibreOffice's
  // FontWork renderer likewise fits outlines to the custom-shape geometry and
  // explicitly excludes text-frame margins from FontWork geometry.
  let mut word_art_target_frame = TextFrame {
    x_pt: offset.x_pt(shape.position.x),
    y_pt: offset.y_pt(shape.position.y),
    width_pt: offset.width_pt(shape.size.cx),
    height_pt: offset.height_pt(shape.size.cy),
  };
  let layout_rect = if text_body.display_properties.upright {
    upright_text_rectangle(text_rect, word_art_target_frame, shape)
  } else {
    text_rect
  };
  let mut text_box = text_body_frame(
    layout_rect.x_pt,
    layout_rect.y_pt,
    layout_rect.width_pt,
    layout_rect.height_pt,
    text_body,
  );
  let word_art_size_pt = text_body
    .display_properties
    .preset_text_warp
    .is_some()
    .then(|| {
      let [scale_x, _, _, scale_y, _, _] = offset.0.as_coeffs();
      (
        shape.size.cx as f64 * scale_x / sdk_units::EMUS_PER_POINT as f64,
        shape.size.cy as f64 * scale_y / sdk_units::EMUS_PER_POINT as f64,
      )
    });
  if flat_text && let Some((dx, dy)) = flat_text_offset(shape, word_art_target_frame, text_rect) {
    text_box.x_pt += dx;
    text_box.y_pt += dy;
    word_art_target_frame.x_pt += dx;
    word_art_target_frame.y_pt += dy;
  }
  let static_text_bounds = lower_text_body_at_with_style(
    context.import,
    text_box,
    text_body,
    TextStyleLoweringInputs {
      font_reference: shape
        .shape_style_refs
        .as_ref()
        .map(|style| &style.font_reference),
      shape_hyperlink_url: shape.hyperlink_url.as_deref(),
      base_latin_font: context.slide.shape_base_latin_font(shape.sub_type),
      word_art_target_frame: Some(word_art_target_frame),
      word_art_size_pt,
      // ECMA-376 §21.1.2.1.1: ordinary shape xfrm also rotates its text;
      // only bodyPr@upright opts out. Camera rotation is an additional pivot.
      shape_text_rotation_deg: (!text_body.display_properties.upright)
        .then_some(visible_shape_rotation),
      frontal_shape_scene: frontal_camera.then_some(shape.scene3d.as_ref()).flatten(),
      ..TextStyleLoweringInputs::default()
    },
    TextLoweringRuntime {
      slide: Some(context.slide),
      image_resources: Some(&context.slide.image_resources),
      page_index: context.page_index,
      fixed_output: context.fixed_output,
    },
    summary,
    items,
  );
  for item in &mut items[item_start..] {
    if let PageItem::Text(text) = item {
      text.source_path = source_path.to_vec();
      // PowerPoint keeps ordinary text on its owning slide, including
      // off-slide indents. PDF export checks brush-painted glyph contours
      // separately before emitting their accompanying text.
      text.page_culling_bounds = Some(common_rect(
        0.0,
        0.0,
        context.slide.size.width_pt,
        context.slide.size.height_pt,
      ));
    }
  }
  static_text_bounds
}

fn lower_text_body_at_with_table_style(
  context: PptxLoweringContext<'_>,
  frame: TextFrame,
  text_body: &TextBody,
  table_text_style: Option<&TableStyleTextProperties>,
  items: &mut Vec<PageItem>,
) {
  lower_text_body_at_with_style(
    context.import,
    frame,
    text_body,
    TextStyleLoweringInputs {
      table_text_style,
      table_cell: true,
      ..TextStyleLoweringInputs::default()
    },
    TextLoweringRuntime {
      slide: Some(context.slide),
      page_index: context.page_index,
      fixed_output: context.fixed_output,
      ..TextLoweringRuntime::default()
    },
    None,
    items,
  );
}

#[derive(Clone, Copy, Default)]
struct TextStyleLoweringInputs<'a> {
  cached_diagram_rotation_deg: Option<f32>,
  font_reference: Option<&'a FontStyleReference>,
  table_text_style: Option<&'a TableStyleTextProperties>,
  table_cell: bool,
  shape_hyperlink_url: Option<&'a str>,
  base_latin_font: Option<&'a str>,
  base_font_size_pt: Option<f32>,
  auto_fit_font_scale: Option<f32>,
  rotation_center_pt: Option<(f32, f32)>,
  word_art_target_frame: Option<TextFrame>,
  word_art_size_pt: Option<(f64, f64)>,
  shape_text_rotation_deg: Option<f32>,
  frontal_shape_scene: Option<&'a a::Scene3DType>,
}

#[derive(Clone, Copy, Default)]
struct TextLoweringRuntime<'a> {
  image_resources: Option<&'a HashMap<String, ImageResource>>,
  page_index: usize,
  slide: Option<&'a SlidePersist>,
  fixed_output: PptxFixedOutputProfile,
}

struct WordArtLayout {
  first_item: usize,
  lines: Option<Vec<TextWarpLine>>,
  follow_path: bool,
  path_size_pt: Option<(f64, f64)>,
  trailing_edge: Option<f32>,
}

fn lower_text_body_at_with_style(
  import: &PowerPointImport,
  frame: TextFrame,
  text_body: &TextBody,
  style_inputs: TextStyleLoweringInputs<'_>,
  runtime: TextLoweringRuntime<'_>,
  summary: Option<&mut PptxLayoutSummary>,
  items: &mut Vec<PageItem>,
) -> Option<common::Rect> {
  lower_text_body_at_with_style_and_scale(
    import,
    frame,
    text_body,
    style_inputs,
    runtime,
    summary,
    items,
  )
}

fn lower_text_body_at_with_style_and_scale(
  import: &PowerPointImport,
  frame: TextFrame,
  text_body: &TextBody,
  style_inputs: TextStyleLoweringInputs<'_>,
  runtime: TextLoweringRuntime<'_>,
  mut summary: Option<&mut PptxLayoutSummary>,
  items: &mut Vec<PageItem>,
) -> Option<common::Rect> {
  let frame = frame.on_writing_axes(text_body.display_properties.vertical);
  let mut options = TextLoweringOptions::from_text_body(text_body);
  options.table_cell = style_inputs.table_cell;
  // A collapsed text frame still paints complete lines from its inset origin.
  options.word_wrap &= frame.width_pt > 0.0;
  if style_inputs.cached_diagram_rotation_deg.is_some() {
    options.set_diagram_font_cell(text_body);
  }
  options.rotation_center_pt = style_inputs
    .rotation_center_pt
    .or_else(|| rotated_text_area_center(frame, options.rotation_deg));
  let mut stacked = stacked_text::StackedText::from_body(text_body);
  let follow_path = text_body
    .display_properties
    .preset_text_warp
    .is_some_and(text_on_path::supports_preset)
    && matches!(
      options.vertical,
      None | Some(a::TextVerticalValues::Horizontal)
    )
    && options.rotation_deg.rem_euclid(360.0) == 0.0
    && text_body.display_properties.camera_z_rotation_degrees() == 0.0;
  let mut base_style = text_base_style(
    import,
    runtime.slide,
    text_body,
    style_inputs.table_text_style,
    style_inputs.base_font_size_pt,
    // Cached SmartArt applies its text transform after lowering. Use that
    // eventual angle to select the PDF text carrier alongside ordinary shapes.
    style_inputs
      .shape_text_rotation_deg
      .or(style_inputs.cached_diagram_rotation_deg)
      .unwrap_or_default(),
    style_inputs.frontal_shape_scene,
  );
  if let Some(family) = style_inputs.base_latin_font {
    base_style.font_family = Some(Arc::from(family));
  }
  let mut text_metrics = TextMetrics::for_powerpoint_text(options.compatible_line_spacing);
  let (font_scale, line_scale) = style_inputs.auto_fit_font_scale.map_or_else(
    || text_auto_fit_scales(&options),
    |font_scale| (font_scale, options.line_scale),
  );
  options.font_scale = font_scale;
  options.line_scale = line_scale;

  if stacked.is_some() || follow_path {
    // These formatters consume complete logical lines and fit them in their
    // own coordinate systems after run formatting.
    options.word_wrap = false;
    options.clip_vertical_overflow = false;
  }
  let paragraphs = text_body.layout_paragraphs();
  let prepared_body = prepare_text_body(
    TextBodyLayoutContext {
      import,
      slide: runtime.slide,
      image_resources: runtime.image_resources,
      frame,
      base_style: &base_style,
      font_reference: style_inputs.font_reference,
      table_text_style: style_inputs.table_text_style,
      options: &options,
      slide_number: presentation_slide_number(import, runtime.page_index),
    },
    &paragraphs,
    text_body.display_properties.anchor,
    &mut text_metrics,
    if follow_path {
      PowerPointAdvanceGrid::Master
    } else {
      PowerPointAdvanceGrid::Printer
    },
  );
  let estimated_height = prepared_body.height_pt;
  let y_pt = if stacked.is_some() {
    frame.y_pt
  } else {
    // DrawingML shapes and table cells expose the same anchor tokens, but
    // LibreOffice intentionally imports `just` and `dist` differently: regular
    // shapes use centered vertical adjustment while table cells keep top.
    match text_body.display_properties.anchor {
      a::TextAnchoringTypeValues::Center => frame.y_pt + (frame.height_pt - estimated_height) / 2.0,
      a::TextAnchoringTypeValues::Justified | a::TextAnchoringTypeValues::Distributed
        if !style_inputs.table_cell =>
      {
        frame.y_pt + (frame.height_pt - estimated_height) / 2.0
      }
      a::TextAnchoringTypeValues::Bottom => frame.y_pt + frame.height_pt - estimated_height,
      a::TextAnchoringTypeValues::Top
      | a::TextAnchoringTypeValues::Justified
      | a::TextAnchoringTypeValues::Distributed => frame.y_pt,
    }
  };

  let (mut cursor, anchor_offset_pt) = TextCursor::anchored(frame, y_pt, &options);
  let item_start = items.len();
  let mut word_art = WordArtLayout {
    first_item: item_start,
    lines: (follow_path
      || text_body
        .display_properties
        .preset_text_warp
        .is_some_and(drawingml_text_warp::has_multiple_bands))
    .then(Vec::new),
    follow_path,
    path_size_pt: style_inputs.word_art_size_pt,
    trailing_edge: None,
  };
  let mut auto_numbering = AutoNumberingState::default();
  for (paragraph_index, (paragraph, prepared)) in
    paragraphs.iter().zip(prepared_body.paragraphs).enumerate()
  {
    let clipped = lower_paragraph(
      ParagraphLoweringContext {
        import,
        slide: runtime.slide,
        options: &options,
        frame,
        shape_hyperlink_url: style_inputs.shape_hyperlink_url,
        image_resources: runtime.image_resources,
        page_index: runtime.page_index,
        paragraph_count: paragraphs.len(),
        center_offset_pt: prepared_body.center_offset_pt,
        anchored_block: prepared_body.anchored_block,
        anchor_offset_pt,
        block_y_pt: y_pt,
      },
      paragraph,
      paragraph_index,
      prepared,
      ParagraphLoweringOutput {
        summary: summary.as_deref_mut(),
        cursor: &mut cursor,
        items,
        text_metrics: &mut text_metrics,
        auto_numbering: &mut auto_numbering,
        stacked: stacked.as_mut(),
        word_art: Some(&mut word_art),
      },
    );
    if clipped {
      break;
    }
  }
  if let Some(stacked) = stacked {
    stacked.paint(
      frame,
      text_body.display_properties.anchor,
      options.compatible_line_spacing,
      &mut text_metrics,
      items,
    );
  }
  if runtime.fixed_output.forbids_transparency {
    omit_archival_character_effects(&mut items[item_start..]);
  }
  let target_frame = style_inputs.word_art_target_frame.unwrap_or(frame);
  apply_word_art_transform(
    &mut items[item_start..],
    target_frame,
    frame,
    text_body,
    &mut text_metrics,
    &word_art,
  );
  picture_text::bind(
    &mut items[item_start..],
    import,
    runtime,
    target_frame,
    style_inputs.shape_text_rotation_deg.unwrap_or_default(),
    text_body,
    &mut text_metrics,
  );
  // The solid renderer applies the camera revolution to the complete mesh.
  // The flat fallback below realizes camera rotation directly on glyph runs.
  if style_inputs
    .shape_text_rotation_deg
    .unwrap_or_default()
    .rem_euclid(360.0)
    == 0.0
    && let Some((image, camera_bounds)) = static_text::render(
      &items[item_start..],
      &mut text_metrics,
      runtime.fixed_output,
    )
  {
    items.truncate(item_start);
    items.push(PageItem::Image(image));
    return Some(camera_bounds);
  }
  apply_text_camera_z_rotation(
    &mut items[item_start..],
    text_body.display_properties.camera_z_rotation_degrees(),
    &mut text_metrics,
  );
  if let Some(rotation_deg) = style_inputs.shape_text_rotation_deg {
    let shape_frame = style_inputs.word_art_target_frame.unwrap_or(frame);
    // The owning xfrm rotates laid-out text about the outer shape center,
    // independently of bodyPr and camera rotations. Replacing either inner
    // pivot with this one loses the translation between coordinate systems.
    rotate_text_items_about(
      &mut items[item_start..],
      (
        shape_frame.x_pt + shape_frame.width_pt / 2.0,
        shape_frame.y_pt + shape_frame.height_pt / 2.0,
      ),
      rotation_deg,
    );
  }
  underline::materialize(
    items,
    item_start,
    import,
    runtime,
    &mut text_metrics,
    options.column_width(frame),
  );
  // Materialize character effects before the owning shape's effect graph is
  // evaluated. This preserves DrawingML's inner-text-then-outer-shape
  // composition order; the slide-wide pass also catches chart text produced
  // outside this text-body lowerer.
  materialize_drawingml_text_effects(
    &mut items[item_start..],
    &mut text_metrics,
    runtime.fixed_output,
    runtime.slide.map(|slide| slide.size),
  );
  None
}

fn apply_word_art_transform(
  items: &mut [PageItem],
  target_frame: TextFrame,
  paint_frame: TextFrame,
  text_body: &TextBody,
  text_metrics: &mut TextMetrics,
  word_art: &WordArtLayout,
) {
  let Some(preset) = text_body
    .display_properties
    .preset_text_warp_geometry
    .as_deref()
    .filter(|preset| preset.preset != a::TextShapeValues::TextNoShape)
  else {
    return;
  };
  let target = common_rect(
    target_frame.x_pt,
    target_frame.y_pt,
    target_frame.width_pt,
    target_frame.height_pt,
  );
  let paint = common_rect(
    paint_frame.x_pt,
    paint_frame.y_pt,
    paint_frame.width_pt,
    paint_frame.height_pt,
  );
  let legacy = text_body.display_properties.from_word_art;
  let followed_lines = word_art.lines.as_ref().filter(|lines| {
    word_art.follow_path
      && text_on_path::apply(
        lines,
        items,
        preset,
        target,
        paint,
        word_art.path_size_pt,
        legacy,
      )
  });
  let applied = followed_lines.is_some()
    || word_art.lines.as_ref().is_some_and(|lines| {
      !word_art.follow_path
        && drawingml_text_warp::apply_banded_to_text_items(
          items,
          lines,
          preset,
          target,
          paint,
          text_metrics,
        )
    })
    || drawingml_text_warp::apply_to_text_items(
      items,
      preset,
      target,
      paint,
      text_metrics,
      Some(word_art.path_size_pt.unwrap_or((
        f64::from(target.size.width.0),
        f64::from(target.size.height.0),
      ))),
      word_art.trailing_edge,
    );
  if !applied {
    return;
  }
  // PowerPoint paints the entire deformed label with one brush, including
  // runs whose formatting differs. Legacy text on a path fits each row.
  if let Some(lines) = followed_lines {
    if legacy {
      for line in lines {
        bind_warped_gradient(&mut items[line.items.clone()], paint, text_metrics);
      }
    } else {
      bind_character_linear_gradients(items, paint);
    }
  } else {
    bind_warped_gradient(items, paint, text_metrics);
  }
}

fn bind_warped_gradient(
  items: &mut [PageItem],
  fallback: common::Rect,
  text_metrics: &mut TextMetrics,
) {
  if !items.iter().any(|item| {
    matches!(item, PageItem::Text(text) if text.style.pdf_glyph_outline_options.as_deref()
      .is_some_and(has_linear_character_gradient))
  }) {
    return;
  }
  let bounds = warped_text_ink_bounds(items, text_metrics).map_or(fallback, |ink| {
    common_rect(
      ink.x0 as f32,
      ink.y0 as f32,
      ink.width() as f32,
      ink.height() as f32,
    )
  });
  bind_character_linear_gradients(items, bounds);
}

fn apply_text_camera_z_rotation(
  items: &mut [PageItem],
  rotation_deg: f32,
  text_metrics: &mut TextMetrics,
) {
  if rotation_deg.abs() <= f32::EPSILON {
    return;
  }
  // LibreOffice's SdrTest::test3DRotatedText and
  // CustomshapesTest::testTdf126060_3D_Z_Rotation rotate scene3d text around
  // the tight, laid-out text bounds rather than the owning shape or its line
  // box. Use the same glyph bounds already consumed by character effects;
  // TextItem::y_pt is the line-box top, not a baseline coordinate.
  let Some((left, top, right, bottom)) = text_items_ink_bounds(items.iter(), text_metrics) else {
    return;
  };
  let center_x = (left + right) / 2.0;
  let center_y = (top + bottom) / 2.0;
  for item in items {
    let PageItem::Text(text) = item else {
      continue;
    };
    text.style.rotation_deg += rotation_deg;
    text.rotation_center_pt = Some((center_x, center_y));
  }
}

fn rotate_text_items_about(items: &mut [PageItem], center: (f32, f32), rotation_deg: f32) {
  if rotation_deg.rem_euclid(360.0).abs() <= f32::EPSILON {
    return;
  }
  for item in items {
    if let PageItem::Image(image) = item {
      // Native math is a vector-backed inline image. It follows the same
      // owning shape transform as the surrounding searchable text.
      let old_center = (
        image.x_pt + image.width_pt / 2.0,
        image.y_pt + image.height_pt / 2.0,
      );
      let new_center = rotate_point(
        old_center.0,
        old_center.1,
        center.0,
        center.1,
        rotation_deg.to_radians(),
      );
      image.x_pt += new_center.0 - old_center.0;
      image.y_pt += new_center.1 - old_center.1;
      image.rotation_deg += rotation_deg;
      continue;
    }
    let PageItem::Text(text) = item else {
      continue;
    };
    if text.style.rotation_deg.rem_euclid(360.0) == 0.0
      && text
        .style
        .pdf_glyph_outline_options
        .as_ref()
        .is_some_and(|options| options.text_warp.is_some() || options.image_fill.is_some())
    {
      // Rotate the fitted outlines and their paint together. Moving the
      // source glyph origin first would feed shifted points into the warp.
      text.rotation_center_pt = Some(center);
      text.style.rotation_deg = rotation_deg;
      continue;
    }
    let old_center = text.rotation_center_pt.unwrap_or((text.x_pt, text.y_pt));
    let new_center = rotate_point(
      old_center.0,
      old_center.1,
      center.0,
      center.1,
      rotation_deg.to_radians(),
    );
    text.x_pt += new_center.0 - old_center.0;
    text.y_pt += new_center.1 - old_center.1;
    text.rotation_center_pt = Some(new_center);
    text.style.rotation_deg += rotation_deg;
  }
}

/// PowerPoint's archival export uses each run's original fill and outline.
/// Remove its character graph before producing glyphs, underlines or a 3-D
/// body surface. The body camera and material remain on the source text.
fn omit_archival_character_effects(items: &mut [PageItem]) {
  for item in items {
    match item {
      PageItem::Group { items, .. } => omit_archival_character_effects(items),
      PageItem::Text(text) if text.style.drawingml_text_effects.is_some() => {
        text.style.drawingml_text_effects = None;
      }
      _ => {}
    }
  }
}

pub(crate) fn render_drawingml_text_camera(
  item: &mut PageItem,
  metrics: &mut TextMetrics,
  clip: common::Rect,
  raster_dpi: u32,
) {
  let profile = PptxFixedOutputProfile {
    raster_dpi: raster_dpi as f32,
    forbids_transparency: false,
  };
  if let PageItem::Text(text) = item
    && let Some(image) = static_text::worksheet_plane(text, metrics, profile, clip)
  {
    *item = PageItem::Image(image);
    return;
  }
  materialize_drawingml_text_effects(std::slice::from_mut(item), metrics, profile, None);
}

fn materialize_drawingml_text_effects(
  items: &mut [PageItem],
  text_metrics: &mut TextMetrics,
  fixed_output: PptxFixedOutputProfile,
  slide_size: Option<super::slide::SlideSize>,
) {
  for item in items {
    if let PageItem::Group { items, .. } = item {
      materialize_drawingml_text_effects(items, text_metrics, fixed_output, slide_size);
      continue;
    }
    let PageItem::Text(text) = item else {
      continue;
    };
    let mut effects = text.style.drawingml_text_effects.clone().unwrap_or(
      common::drawingml_image_effects::ImageEffectContainer {
        kind: common::drawingml_image_effects::ImageEffectContainerKind::Sibling,
        effects: Vec::new(),
      },
    );
    let static3d = text
      .style
      .drawingml_text_static3d
      .as_ref()
      .filter(|style| text_3d_requires_surface(&style.scene, &style.shape))
      .cloned();
    if effects.effects.is_empty() && static3d.is_none() {
      continue;
    }
    // An envelope can stretch a WordArt run well beyond its font metrics.
    // Size the surface from the same outlines that the rasterizer paints.
    let mut source_text = text.clone();
    let mut source_run = common_text_run(source_text.clone());
    // The visible run can use the PDF text stroke for simulated bold.
    // Its bitmap effects use the synthesized glyph silhouette instead.
    if source_run.style.bold {
      Arc::make_mut(
        source_run
          .style
          .pdf_glyph_outline_options
          .get_or_insert_default(),
      )
      .gdi_synthetic_bold = true;
    }
    let ink = static3d
      .as_ref()
      .and_then(|_| {
        common::drawingml_shape_raster::warped_text_glyph_bounds(&source_run, text_metrics)
      })
      .map(|r| (r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32))
      .or_else(|| pptx_text_item_ink_bounds(text, text_metrics));
    let Some((ink_left, ink_top, ink_right, ink_bottom)) = ink else {
      continue;
    };
    let ink_width = (ink_right - ink_left).max(f32::EPSILON);
    let ink_height = (ink_bottom - ink_top).max(f32::EPSILON);
    // The scaled-shadow restriction belongs to ordinary `spPr/effectLst`.
    // PowerPoint applies the authored scale/skew on character `rPr/effectLst`
    // shadows (for example Text_withShadow_100chars.pptx).
    common::drawingml_image_effects::rotate_container_with_shape(
      &mut effects,
      text.style.rotation_deg,
    );
    if static3d.is_none()
      && let Some(overlay) = common::drawingml_image_effects::unchanged_foreground_overlay(&effects)
      && let Some(image) =
        powerpoint_outlined_text_inner_shadow(text, text_metrics, fixed_output, &overlay)
    {
      // PowerPoint keeps the foreground glyph fill, pen and search text in
      // the vector route. The separately masked inner shadow follows them.
      text.style.drawingml_text_effects = None;
      *item = PageItem::Group {
        mask: None,
        clip: None,
        transform: None,
        blend_mode: common::BlendMode::Normal,
        opacity: 1.0,
        items: vec![PageItem::Text(text.clone()), PageItem::Image(image)],
      };
      continue;
    }
    let simple_text_glow = simple_shape_glow(&effects).filter(|_| static3d.is_none());
    if matches!(
      simple_text_glow,
      Some(ImageEffect::Glow { radius_px: 0.0, .. })
    ) {
      text.style.drawingml_text_effects = None;
      continue;
    }
    if let Some(glow) = simple_text_glow
      && let Some(image) = render_powerpoint_text_glow(text, text_metrics, fixed_output, glow)
    {
      *item = powerpoint_text_with_backdrop(PageItem::Image(image), text.clone());
      continue;
    }
    // ECMA-376 Part 1 section 20.1.8.26 makes the unchanged main shape the
    // last sibling of an effectLst. PowerPoint exports that foreground as
    // searchable vector text and emits only the preceding effect branches as
    // the image XObject. Keep an effectDag or static-3-D text body flattened:
    // neither has an independently unchanged foreground branch.
    let separable_backdrop = static3d
      .is_none()
      .then(|| common::drawingml_image_effects::unchanged_foreground_backdrop(&effects))
      .flatten();
    let preserve_visible_text = separable_backdrop.is_some();
    let crops_to_effect_output = separable_backdrop.is_some();
    let mut raster_effects = separable_backdrop.unwrap_or_else(|| effects.clone());
    let static_padding = static3d
      .as_ref()
      .map(|style| {
        common::drawingml_3d::output_padding(
          common::drawingml_3d::camera_projection(&style.scene, text.style.rotation_deg),
          &style.shape,
          ink_width,
          ink_height,
        )
      })
      .unwrap_or_default();
    let paint_source_bounds = common::drawingml_image_effects::EffectOutputBounds {
      left_pt: -static_padding.left_pt,
      top_pt: -static_padding.top_pt,
      right_pt: ink_width + static_padding.right_pt,
      bottom_pt: ink_height + static_padding.bottom_pt,
    };
    let anchor = text
      .drawingml_text_effect_anchor
      .and_then(|anchor| match anchor.bounds {
        DrawingmlTextEffectBounds::Line(line) => Some(line),
        DrawingmlTextEffectBounds::Shadow(_) => None,
      })
      .unwrap_or_else(|| {
        let baseline = text.y_pt + pptx_text_baseline_offset(text, text_metrics);
        let advance_width_pt = powerpoint_text_effect_run_advance(text, text_metrics);
        common::Rect {
          origin: common::Point {
            x: common::Pt(text.x_pt),
            y: common::Pt(baseline - text.line_height_pt),
          },
          size: common::Size {
            width: common::Pt(advance_width_pt.max(f32::EPSILON)),
            height: common::Pt(text.line_height_pt.max(f32::EPSILON)),
          },
        }
      });
    let anchor_bounds = common::drawingml_image_effects::EffectOutputBounds {
      left_pt: anchor.origin.x.0 - ink_left,
      top_pt: anchor.origin.y.0 - ink_top,
      right_pt: anchor.origin.x.0 + anchor.size.width.0 - ink_left,
      bottom_pt: anchor.origin.y.0 + anchor.size.height.0 - ink_top,
    };
    if raster_effects
      .effects
      .iter()
      .any(|effect| matches!(effect, ImageEffect::Reflection(_)))
    {
      // The line cell remains the alignment rectangle for a sibling shadow.
      configure_powerpoint_text_reflection(
        &mut raster_effects,
        text,
        text_metrics,
        anchor.origin.y.0 + anchor.size.height.0,
      );
    }
    let raster_divisor = if crops_to_effect_output {
      prepare_run_effect_raster(&mut raster_effects, text, text_metrics)
    } else {
      1.0
    };
    let effect_pixels_per_point = fixed_output.pixels_per_point() / raster_divisor;
    let shadow = crops_to_effect_output
      .then(|| common::drawingml_image_effects::simple_outer_shadow_translation(&raster_effects))
      .flatten();
    if crops_to_effect_output
      && (shadow.is_none()
        || source_run
          .style
          .pdf_glyph_outline_options
          .as_ref()
          .is_some_and(|options| {
            matches!(
              options.fill,
              Some(common::Fill::Gradient(_) | common::Fill::Pattern(_))
            )
          }))
      && let Some(image) = render_powerpoint_transformed_text_shadow(
        text,
        &source_run,
        text_metrics,
        fixed_output,
        slide_size,
        anchor,
        &raster_effects,
      )
    {
      *item = powerpoint_text_with_backdrop(PageItem::Image(image), source_text);
      continue;
    }
    let outlined_source = shadow.and_then(|_| {
      common::drawingml_shape_raster::outlined_text_effect_source(&source_run, text_metrics)
    });
    let effect_source_bounds = if let Some(path) = &outlined_source {
      let bounds = common::drawingml_stroke::path_paint_bounds(path);
      common::drawingml_image_effects::EffectOutputBounds {
        left_pt: bounds.origin.x.0 - ink_left,
        top_pt: bounds.origin.y.0 - ink_top,
        right_pt: bounds.origin.x.0 + bounds.size.width.0 - ink_left,
        bottom_pt: bounds.origin.y.0 + bounds.size.height.0 - ink_top,
      }
    } else if crops_to_effect_output {
      powerpoint_text_effect_source_bounds(text, ink_left, ink_top, text_metrics, None)
    } else {
      paint_source_bounds
    };
    let output_bounds = if static3d.is_some() && raster_effects.effects.is_empty() {
      effect_source_bounds
    } else if let Some(bounds) =
      common::drawingml_image_effects::container_output_bounds_with_anchor(
        &raster_effects,
        effect_source_bounds,
        anchor_bounds,
      )
    {
      bounds
    } else {
      continue;
    };
    let mut shadow_path = shadow.and_then(|shadow| {
      let opacity = common::drawingml_shape_raster::uniform_unstroked_text_opacity(&source_run)?;
      if source_run
        .style
        .pdf_glyph_outline_options
        .as_deref()
        .is_some_and(|o| o.text_warp.is_some() || o.image_fill.is_some() || o.transform.is_some())
      {
        return None;
      }
      let commands =
        common::drawingml_shape_raster::powerpoint_text_shadow_commands(&source_run, text_metrics)?;
      let path = common::PathItem {
        bounds: common_rect(ink_left, ink_top, ink_width, ink_height),
        commands,
        closed: true,
        fill: common::Fill::Solid(common_rgb(shadow.color.color, opacity)),
        ..Default::default()
      };
      Some((shadow, path, opacity))
    });
    // A run containing only spacing can position the following word without
    // contributing any glyphs to the shadow. Transparent painted glyphs
    // retain their outline and PowerPoint emits their alpha plane.
    if shadow_path
      .as_ref()
      .is_some_and(|(_, path, _)| path.commands.is_empty())
      && text.text.bytes().all(|byte| byte == b' ')
      && !text.style.underline
      && !text.style.strikethrough
      && text.style.highlight.is_none()
    {
      text.style.drawingml_text_effects = None;
      continue;
    }
    if let Some((shadow, mut path, _)) = shadow_path.take_if(|(shadow, _, opacity)| {
      shadow.blur_radius_px == 0.0 && *opacity == 1.0 && shadow.color.alpha == u8::MAX
    }) {
      let dx = shadow.offset_x_px * units::POINTS_PER_CSS_PIXEL;
      let dy = shadow.offset_y_px * units::POINTS_PER_CSS_PIXEL;
      path.commands = transform_commands(
        path.commands,
        kurbo::Affine::translate((f64::from(dx), f64::from(dy))),
      );
      let bounds = kurbo::Shape::bounding_box(
        &common::text_warp_projection::common_commands_to_bez_path(&path.commands),
      );
      path.bounds = common_rect(
        bounds.x0 as f32,
        bounds.y0 as f32,
        bounds.width() as f32,
        bounds.height() as f32,
      );
      *item = powerpoint_text_with_backdrop(PageItem::Path(path), source_text);
      continue;
    }
    let shadow_sample = shadow
      .filter(|s| s.blur_radius_px > 0.0 || shadow_path.is_some() || outlined_source.is_some())
      .map(|shadow| {
        powerpoint_text_shadow_sample_bounds(
          common_rect(ink_left, ink_top, ink_width, ink_height),
          output_bounds,
          shadow.blur_radius_px * units::POINTS_PER_CSS_PIXEL,
          effect_pixels_per_point,
          slide_size,
        )
      });
    if shadow_sample.is_some_and(|s| s.size.width.0 <= 0.0 || s.size.height.0 <= 0.0) {
      text.style.drawingml_text_effects = None;
      continue;
    }
    // Small-radius native text masks have precisely the 33 coverage levels
    // of GDI+ AntiAlias8x4. Paint the translated outline on the final surface
    // before blurring it, so a later bitmap translation cannot filter it again.
    let glyph_caster = shadow_path.is_some();
    let sampled = shadow_path
      .map(|(shadow, path, _)| (shadow, path))
      .or(shadow.zip(outlined_source))
      .zip(shadow_sample)
      .and_then(|((shadow, path), sample)| {
        use common::drawingml_shape_raster as raster;
        let offset = (
          shadow.offset_x_px * units::POINTS_PER_CSS_PIXEL,
          shadow.offset_y_px * units::POINTS_PER_CSS_PIXEL,
        );
        if glyph_caster
          && emoji::contains_bitmap_emoji(text)
          && let Some(mapping) =
            raster::powerpoint_effect_sample_mapping(sample, offset, effect_pixels_per_point)
          && let Some(image) = emoji::grayscale::shadow(text, &source_run, text_metrics, mapping)
        {
          return Some(raster::powerpoint_shadow_raster(
            image,
            mapping,
            effect_pixels_per_point,
          ));
        }
        raster::rasterize_powerpoint_blurred_vector_source(
          &[common::DisplayItem::Path(path)],
          sample,
          offset,
          effect_pixels_per_point,
          if glyph_caster {
            common::drawingml_shape_raster::PowerPointShadowSnap::Glyph
          } else {
            common::drawingml_shape_raster::PowerPointShadowSnap::None
          },
        )
      });
    let positioned = sampled.is_some();
    let (final_relative_left, final_relative_top, final_relative_right, final_relative_bottom) =
      if crops_to_effect_output {
        (
          output_bounds.left_pt,
          output_bounds.top_pt,
          output_bounds.right_pt,
          output_bounds.bottom_pt,
        )
      } else {
        (
          output_bounds.left_pt.min(effect_source_bounds.left_pt),
          output_bounds.top_pt.min(effect_source_bounds.top_pt),
          output_bounds.right_pt.max(effect_source_bounds.right_pt),
          output_bounds.bottom_pt.max(effect_source_bounds.bottom_pt),
        )
      };
    // The source must remain on the working surface even when the exported
    // XObject is cropped to a disjoint transformed shadow.
    let relative_left = final_relative_left
      .min(effect_source_bounds.left_pt)
      .min(0.0);
    let relative_top = final_relative_top.min(effect_source_bounds.top_pt).min(0.0);
    let relative_right = final_relative_right
      .max(effect_source_bounds.right_pt)
      .max(ink_width);
    let relative_bottom = final_relative_bottom
      .max(effect_source_bounds.bottom_pt)
      .max(ink_height);
    let raster_bounds = common::Rect {
      origin: common::Point {
        x: common::Pt(ink_left + relative_left),
        y: common::Pt(ink_top + relative_top),
      },
      size: common::Size {
        width: common::Pt(relative_right - relative_left),
        height: common::Pt(relative_bottom - relative_top),
      },
    };
    let raster_bounds = shadow_sample.map_or(raster_bounds, |sample| {
      if positioned {
        sample
      } else {
        common::drawingml_shape_raster::office_shape_shadow_working_bounds(
          raster_bounds,
          sample,
          effect_pixels_per_point,
        )
      }
    });
    let relative_left = raster_bounds.origin.x.0 - ink_left;
    let relative_top = raster_bounds.origin.y.0 - ink_top;
    let source_item = common::DisplayItem::Text(Box::new(source_run));
    let automatic_extrusion_color = common::drawingml_3d::automatic_extrusion_color_from_items(
      std::slice::from_ref(&source_item),
    );
    let (mut raster, raster_scale) = if let Some(sampled) = sampled {
      if let [ImageEffect::OuterShadow { distance_px, .. }] = raster_effects.effects.as_mut_slice()
      {
        *distance_px = 0.0;
      }
      sampled
    } else {
      let Some(raster) =
        common::drawingml_shape_raster::rasterize_vector_items_for_effects_at_pixels_per_point(
          std::slice::from_ref(&source_item),
          raster_bounds,
          &raster_effects,
          effect_pixels_per_point,
        )
      else {
        continue;
      };
      (
        raster,
        common::drawingml_image_effects::EffectRasterScale::default(),
      )
    };
    // PowerPoint applies the ExportAsFixedFormat intent to character effects:
    // Print and Screen start at 200 and 96 DPI respectively, after which the
    // authored blur selects the shared raster divisor above. Keep this at the
    // layout/effect boundary so PDF image policy does not reinterpret an
    // already evaluated effect graph.
    if let Some(style) = static3d.as_ref() {
      let projection =
        common::drawingml_3d::camera_projection(&style.scene, text.style.rotation_deg);
      let options = common::drawingml_3d::Static3dRenderOptions {
        extrusion_color: style.extrusion_color.or(automatic_extrusion_color),
        contour_color: style.contour_color,
        pixels_per_point: raster.pixels_per_point,
        model_surface: Some(common::drawingml_3d::Static3dSurface {
          left_px: (ink_left - raster_bounds.origin.x.0) * raster.pixels_per_point,
          top_px: (ink_top - raster_bounds.origin.y.0) * raster.pixels_per_point,
          width_px: ink_width * raster.pixels_per_point,
          height_px: ink_height * raster.pixels_per_point,
        }),
      };
      // A run reaching this path has already been painted with its individual
      // fill, stroke and effects. Use that paint as the bevel source. Rebuilding
      // an unpainted glyph mesh here loses the run's material and repeats the
      // inset calculation across runs; whole-body solids own their mesh.
      common::drawingml_3d::apply_static_3d_raster(
        &mut raster.image,
        &style.scene,
        projection.with_viewport_translation_px(-0.5, -0.5),
        &style.shape,
        options,
        None,
        common::drawingml_3d::Static3dGeometryLighting::PowerPointText,
      );
    }
    // PowerPoint reserves the full authored character-glow radius in the
    // effect bitmap but paints only the inner third as the glow filter. This
    // leaves transparent padding visible in its fixed-output image box.
    common::drawingml_image_effects::scale_glow_filter_radius(&mut raster_effects, 1.0 / 3.0);
    common::drawingml_image_effects::scale_container_pixel_lengths(
      &mut raster_effects,
      raster.pixels_per_point / (96.0 / 72.0),
    );
    if !raster_effects.effects.is_empty()
      && common::drawingml_image_effects::apply_container_to_padded_image_with_sources_on_raster(
        &mut raster.image,
        &raster_effects,
        common::drawingml_image_effects::ImageEffectSourceGeometry {
          paint_left_px: -relative_left * raster.pixels_per_point,
          paint_top_px: -relative_top * raster.pixels_per_point,
          paint_width_px: ink_width * raster.pixels_per_point,
          paint_height_px: ink_height * raster.pixels_per_point,
          shadow_anchor_left_px: (anchor.origin.x.0 - raster_bounds.origin.x.0)
            * raster.pixels_per_point,
          shadow_anchor_top_px: (anchor.origin.y.0 - raster_bounds.origin.y.0)
            * raster.pixels_per_point,
          shadow_anchor_width_px: anchor.size.width.0 * raster.pixels_per_point,
          shadow_anchor_height_px: anchor.size.height.0 * raster.pixels_per_point,
          anchor_left_px: (anchor.origin.x.0 - raster_bounds.origin.x.0) * raster.pixels_per_point,
          anchor_top_px: (anchor.origin.y.0 - raster_bounds.origin.y.0) * raster.pixels_per_point,
          anchor_width_px: anchor.size.width.0 * raster.pixels_per_point,
          anchor_height_px: anchor.size.height.0 * raster.pixels_per_point,
          ramp_left_px: (anchor.origin.x.0 - raster_bounds.origin.x.0) * raster.pixels_per_point,
          ramp_top_px: (anchor.origin.y.0 - raster_bounds.origin.y.0) * raster.pixels_per_point,
          ramp_width_px: anchor.size.width.0 * raster.pixels_per_point,
          ramp_height_px: anchor.size.height.0 * raster.pixels_per_point,
        },
        common::drawingml_image_effects::ImageEffectSourceImages {
          fill: raster.fill_image.as_ref(),
          line: raster.line_image.as_ref(),
          fill_line: raster.fill_line_image.as_ref(),
          children: raster.children_image.as_ref(),
          effect_mask: None,
          reflection_paint: None,
          bounds: Default::default(),
        },
        raster_scale,
      )
      .is_none()
    {
      continue;
    }
    let mut image_bounds = raster_bounds;
    if let Some(sample) = shadow_sample {
      if positioned || raster.crop_to_office_sample(sample, raster_bounds) {
        image_bounds = powerpoint_sampled_image_bounds(
          sample,
          raster.image.width(),
          raster.image.height(),
          effect_pixels_per_point,
        );
      }
    } else if crops_to_effect_output {
      let output_bounds = common::drawingml_image_effects::EffectOutputBounds {
        left_pt: final_relative_left,
        top_pt: final_relative_top,
        right_pt: final_relative_right,
        bottom_pt: final_relative_bottom,
      };
      let working_bounds = common::drawingml_image_effects::EffectOutputBounds {
        left_pt: relative_left,
        top_pt: relative_top,
        right_pt: relative_right,
        bottom_pt: relative_bottom,
      };
      if let Some(target) = common::drawingml_image_effects::effect_bitmap_target_with_rounding(
        output_bounds,
        working_bounds,
        raster.pixels_per_point,
        raster.image.width(),
        raster.image.height(),
        common::drawingml_image_effects::EffectBitmapExtentRounding::Ceil,
      ) {
        if target.left_px != 0
          || target.top_px != 0
          || target.width_px != raster.image.width()
          || target.height_px != raster.image.height()
        {
          raster.image = image::imageops::crop_imm(
            &raster.image,
            target.left_px,
            target.top_px,
            target.width_px,
            target.height_px,
          )
          .to_image();
        }
        image_bounds.origin.x.0 = ink_left + final_relative_left;
        image_bounds.origin.y.0 = ink_top + final_relative_top;
        // PowerPoint allocates the tiered bitmap with an outward pixel extent,
        // but places it with the independent continuous effect rectangle.
        // Deriving the PDF size back from pixels makes Print and Screen drift.
        image_bounds.size.width.0 = final_relative_right - final_relative_left;
        image_bounds.size.height.0 = final_relative_bottom - final_relative_top;
      }
    }
    if positioned {
      // PowerPoint reads the translated glyph shadow from a PARGB bitmap.
      // Keep its A8 mask intact. PDF applies the black matte separately.
      for pixel in raster.image.pixels_mut() {
        let [r, g, b, alpha] = pixel.0;
        if alpha != 0 && alpha != u8::MAX {
          let rgb = common::drawingml_image_effects::gdiplus_bitmap_rgb([r, g, b], alpha);
          pixel.0[..3].copy_from_slice(&rgb);
        }
      }
    }
    let Some(image) = powerpoint_text_effect_image(&raster.image, image_bounds, text) else {
      continue;
    };
    let backdrop = PageItem::Image(image);
    if preserve_visible_text {
      if shadow.is_some()
        && let Some(anchor) = &mut source_text.drawingml_text_effect_anchor
      {
        // The parent scene records the continuous shadow. The PDF image
        // separately includes a printer guard and a half-sample inset.
        anchor.bounds = DrawingmlTextEffectBounds::Shadow(common_rect(
          ink_left + output_bounds.left_pt,
          ink_top + output_bounds.top_pt,
          output_bounds.right_pt - output_bounds.left_pt,
          output_bounds.bottom_pt - output_bounds.top_pt,
        ));
      }
      *item = powerpoint_text_with_backdrop(backdrop, source_text);
      continue;
    }
    let mut group_items = vec![backdrop];
    let preserve_semantic_overlay = pptx_text_preserves_semantic_overlay(&source_text);
    let mut semantic_text = source_text;
    semantic_text.y_pt += pptx_text_baseline_offset(&semantic_text, text_metrics);
    prepare_pptx_semantic_overlay_style(&mut semantic_text.style);
    if preserve_semantic_overlay {
      group_items.push(PageItem::Text(semantic_text));
    }
    *item = PageItem::Group {
      mask: None,
      clip: None,
      transform: None,
      blend_mode: common::BlendMode::Normal,
      opacity: 1.0,
      items: group_items,
    };
  }
}

fn powerpoint_outlined_text_inner_shadow(
  text: &TextItem,
  metrics: &mut TextMetrics,
  profile: PptxFixedOutputProfile,
  overlay: &common::drawingml_image_effects::ImageEffectContainer,
) -> Option<ImageItem> {
  if profile.forbids_transparency
    || text.style.rotation_deg != 0.0
    || text.paint_clip.is_some()
    || text.style.underline
    || text.style.strikethrough
  {
    return None;
  }
  let run = common_text_run(text.clone());
  let path = common::drawingml_shape_raster::outlined_text_effect_source(&run, metrics)?;
  let bounds = common::drawingml_stroke::path_paint_bounds(&path);
  let left = f64::from(bounds.origin.x.0);
  let top = f64::from(bounds.origin.y.0);
  let bounds = kurbo::Rect::new(
    left,
    top,
    left + f64::from(bounds.size.width.0),
    top + f64::from(bounds.size.height.0),
  );
  // The outlined-character inner shadow scales both lengths with the run's
  // nominal em. The 22/44/66/88 pt controls and independent length sweeps
  // match a 112.5 pt reference em on the fixed-output surface.
  const REFERENCE_FONT_SIZE_PT: f32 = 112.5;
  let font_size_pt = text
    .style
    .drawingml_nominal_font_size_pt
    .unwrap_or(text.style.font_size_pt);
  let mut overlay = overlay.clone();
  common::drawingml_image_effects::scale_container_pixel_lengths(
    &mut overlay,
    font_size_pt / REFERENCE_FONT_SIZE_PT,
  );
  // For text, both fill and pen contribute to the caster. The PDF soft
  // mask carries its own alpha over the original vector foreground.
  let (bitmap, bounds) = common::drawingml_shape_raster::office_inner_shadow_overlay(
    &[common::DisplayItem::Path(path)],
    bounds,
    &overlay,
    profile.pixels_per_point(),
    units::POINTS_PER_CSS_PIXEL,
  )?;
  let mut image = powerpoint_text_effect_image(&bitmap, bounds, text)?;
  image.content_type = Some(common::OFFICE_BLACK_MATTED_PNG_CONTENT_TYPE.to_owned());
  Some(image)
}

fn powerpoint_text_shadow_sample_bounds(
  source: common::Rect,
  mut output: common::drawingml_image_effects::EffectOutputBounds,
  blur_pt: f32,
  pixels_per_point: f32,
  slide_size: Option<super::slide::SlideSize>,
) -> common::Rect {
  if let Some(slide) = slide_size {
    // Office retains the blur beyond the slide. Inset the source clip by one
    // printer dot to account for the guard added by the sample calculation.
    let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
    let x = source.origin.x.0;
    let y = source.origin.y.0;
    output.left_pt = output.left_pt.max(dot - x - blur_pt);
    output.top_pt = output.top_pt.max(dot - y - blur_pt);
    output.right_pt = output.right_pt.min(slide.width_pt - dot - x + blur_pt);
    output.bottom_pt = output.bottom_pt.min(slide.height_pt - dot - y + blur_pt);
  }
  common::drawingml_shape_raster::office_shape_shadow_bitmap_sample_bounds(
    source,
    output,
    blur_pt,
    pixels_per_point,
  )
}

fn render_powerpoint_transformed_text_shadow(
  text: &TextItem,
  run: &common::TextRun<'static>,
  metrics: &mut TextMetrics,
  profile: PptxFixedOutputProfile,
  slide_size: Option<super::slide::SlideSize>,
  anchor: common::Rect,
  graph: &common::drawingml_image_effects::ImageEffectContainer,
) -> Option<ImageItem> {
  use common::drawingml_image_effects as effects;
  use common::drawingml_shape_raster as raster;
  use kurbo::Shape as _;

  if !matches!(graph.effects.as_slice(), [ImageEffect::OuterShadow { .. }])
    || text.style.rotation_deg != 0.0
    || text.paint_clip.is_some()
  {
    return None;
  }
  let mut graph = graph.clone();
  let (affine, radius_px) = effects::position_powerpoint_text_shadow(&mut graph, anchor)?;
  let path = raster::text_effect_path(run, metrics)?;
  // Gradient and pen paint is submitted as glyph outlines. Solid text uses
  // the padded character cell for allocation even though only glyphs cast.
  let source =
    if matches!(path.fill, common::Fill::Solid(_) | common::Fill::None) && path.stroke.is_none() {
      let cell = powerpoint_text_effect_source_bounds(text, 0.0, 0.0, metrics, None);
      common::drawingml_geometry::transform_rect_bounds(
        kurbo::Rect::new(
          cell.left_pt.into(),
          cell.top_pt.into(),
          cell.right_pt.into(),
          cell.bottom_pt.into(),
        ),
        affine,
      )
    } else {
      let outline = common::text_warp_projection::common_commands_to_bez_path(&path.commands);
      let ink = (affine * outline).bounding_box();
      path.stroke.as_ref().map_or(ink, |stroke| {
        if let Some(pen) = common::drawingml_stroke::solid_path_pen(&path, stroke) {
          ink.union((affine * pen).bounding_box())
        } else if let Some(pen) = common::drawingml_stroke::path_stroke_bounds(&path, stroke) {
          let x = f64::from(pen.origin.x.0);
          let y = f64::from(pen.origin.y.0);
          ink.union(common::drawingml_geometry::transform_rect_bounds(
            kurbo::Rect::new(
              x,
              y,
              x + f64::from(pen.size.width.0),
              y + f64::from(pen.size.height.0),
            ),
            affine,
          ))
        } else {
          ink
        }
      })
    };
  let blur_pt = radius_px * units::POINTS_PER_CSS_PIXEL;
  let density = profile.simple_shape_shadow_pixels_per_point(radius_px);
  let output = source.inflate(f64::from(blur_pt), f64::from(blur_pt));
  let sample = powerpoint_text_shadow_sample_bounds(
    common::Rect::default(),
    effects::EffectOutputBounds {
      left_pt: output.x0 as f32,
      top_pt: output.y0 as f32,
      right_pt: output.x1 as f32,
      bottom_pt: output.y1 as f32,
    },
    blur_pt,
    density,
    slide_size,
  );
  let (mut shadow, raster_scale) =
    raster::rasterize_powerpoint_text_shadow_source(path, affine, sample, density)?;
  let (width, height) = shadow.image.dimensions();
  effects::scale_container_pixel_lengths(&mut graph, density * units::POINTS_PER_CSS_PIXEL);
  effects::apply_container_to_padded_image_with_sources_on_raster(
    &mut shadow.image,
    &graph,
    effects::ImageEffectContentBounds {
      left_px: 0.0,
      top_px: 0.0,
      width_px: width as f32,
      height_px: height as f32,
    }
    .into(),
    Default::default(),
    raster_scale,
  )?;
  let bounds = powerpoint_sampled_image_bounds(sample, width, height, density);
  powerpoint_text_effect_image(&shadow.image, bounds, text)
}

fn powerpoint_text_effect_image(
  bitmap: &image::RgbaImage,
  bounds: common::Rect,
  text: &TextItem,
) -> Option<ImageItem> {
  let mut png = Vec::new();
  PngEncoder::new(&mut png)
    .write_image(
      bitmap.as_raw(),
      bitmap.width(),
      bitmap.height(),
      ColorType::Rgba8.into(),
    )
    .ok()?;
  Some(ImageItem {
    blip_compression_state: common::BlipCompressionState::NotApplicable,
    hyperlink_url: text.hyperlink_url.clone(),
    ..png_image_item(png.into(), bounds)
  })
}

fn render_powerpoint_text_glow(
  text: &TextItem,
  metrics: &mut TextMetrics,
  profile: PptxFixedOutputProfile,
  mut glow: ImageEffect,
) -> Option<ImageItem> {
  use common::drawingml_image_effects as effects;
  use common::drawingml_shape_raster as raster;

  if text.style.rotation_deg != 0.0
    || text.paint_clip.is_some()
    || text.style.underline
    || text.style.strikethrough
    || text
      .style
      .pdf_glyph_outline_options
      .as_ref()
      .is_some_and(|options| {
        options.text_warp.is_some() || options.transform.is_some() || options.image_fill.is_some()
      })
  {
    return None;
  }
  let ImageEffect::Glow { radius_px, .. } = &mut glow else {
    return None;
  };
  let compatible = text
    .drawingml_text_effect_anchor
    .is_none_or(|anchor| anchor.compatible_line_spacing);
  let run_ascent = powerpoint_text_glow_ascent(&text.style, compatible, metrics);
  let line_ascent = text
    .drawingml_text_effect_anchor
    .filter(|anchor| anchor.glow_ascent_pt > 0.0)
    .map_or(run_ascent, |anchor| anchor.glow_ascent_pt);
  let length_scale = effects::text_geometry_render_scale(line_ascent);
  *radius_px *= effects::fixed_output_text_glow_length_scale(*radius_px, length_scale);
  let run = common_text_run(text.clone());
  let (paint, source) = if let Some(path) = raster::outlined_text_effect_source(&run, metrics) {
    (
      common::drawingml_stroke::path_paint_bounds(&path),
      common::DisplayItem::Path(path),
    )
  } else {
    // Office submits outline paint with tight bounds, while a solid text
    // primitive keeps the same padded character cell as its shadow.
    let cell = powerpoint_text_effect_source_bounds(text, 0.0, 0.0, metrics, Some(run_ascent));
    (
      common_rect(
        cell.left_pt,
        cell.top_pt,
        cell.right_pt - cell.left_pt,
        cell.bottom_pt - cell.top_pt,
      ),
      common::DisplayItem::Text(Box::new(run)),
    )
  };
  let (bitmap, bounds) = powerpoint_glow_bitmap(&[source], paint, profile, glow)?;
  powerpoint_text_effect_image(&bitmap, bounds, text)
}

fn powerpoint_text_with_backdrop(backdrop: PageItem, mut foreground: TextItem) -> PageItem {
  foreground.style.drawingml_text_effects = None;
  foreground.style.drawingml_text_static3d = None;
  PageItem::Group {
    mask: None,
    clip: None,
    transform: None,
    blend_mode: common::BlendMode::Normal,
    opacity: 1.0,
    items: vec![backdrop, PageItem::Text(foreground)],
  }
}

fn apply_powerpoint_archival_effects(
  effects: &mut common::drawingml_image_effects::ImageEffectContainer,
  flat_source: bool,
) {
  if flat_source {
    common::drawingml_image_effects::resolve_soft_edges(
      effects,
      common::drawingml_image_effects::SoftEdgeOutput::PreserveInput,
    );
  }
  // PowerPoint drops top-level outer shadows before sizing both 2D and 3D
  // shape layers. An authored tree has its own composition.
  if effects.kind != common::drawingml_image_effects::ImageEffectContainerKind::Sibling {
    return;
  }
  effects
    .effects
    .retain(|effect| !matches!(effect, ImageEffect::OuterShadow { .. }));
}

fn prepare_pptx_semantic_overlay_style(style: &mut TextStyle) {
  // PowerPoint keeps the authored foreground color on searchable text whose
  // visible character effects are painted separately. The Office PDF for
  // 45541_Footer retains distinct yellow, cyan, red, and black text colors
  // across the same outer-shadow path. The clip makes this copy semantic-only;
  // replacing its color with black loses producer-visible style information.
  style.semantic_only = true;
  style.drawingml_text_effects = None;
  style.drawingml_text_static3d = None;
  style.outline_color = None;
  style.outline_width_pt = 0.0;
  style.pdf_glyph_outlines = false;
  style.pdf_glyph_outline_options = None;
}

fn pptx_text_baseline_offset(text: &TextItem, text_metrics: &mut TextMetrics) -> f32 {
  pptx_run_baseline_offset(&text.text, &text.style, text.line_height_pt, text_metrics)
}

fn pptx_run_baseline_offset(
  text: &str,
  style: &TextStyle,
  line_height_pt: f32,
  text_metrics: &mut TextMetrics,
) -> f32 {
  if style.use_windows_font_metrics {
    text_metrics.baseline_offset_in_line_with_windows_metrics_for_text(text, style, line_height_pt)
  } else {
    text_metrics.baseline_offset_in_line_for_text(text, style, line_height_pt)
  }
}

fn configure_powerpoint_text_reflection(
  effects: &mut common::drawingml_image_effects::ImageEffectContainer,
  text: &TextItem,
  text_metrics: &mut TextMetrics,
  anchor_bottom_pt: f32,
) -> Option<()> {
  let dots_per_point = units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH;
  let pixels_per_em = (text.style.font_size_pt * dots_per_point).round();
  let cell = text_metrics.windows_cell_extents(&*text.style, Some(pixels_per_em), false)?;
  let baseline = text.y_pt + pptx_text_baseline_offset(text, text_metrics);
  let (ascent_pt, descent_pt, axis_pt) = if !text.style.drawingml_character_bullet
    && text
      .drawingml_text_effect_anchor
      .is_some_and(|anchor| anchor.compatible_line_spacing)
  {
    // GEL receives the compatible layout rectangle and its effect metrics
    // separately. The layout places its top using the design ascent. The
    // filter fits the printer-realized descent into the same cell, then
    // subtracts it from the layout rectangle's bottom for alignment.
    let height_pt = powerpoint_text_cell_height(&text.style, true, text_metrics);
    let layout_fraction =
      text_metrics.powerpoint_single_line_ascent_fraction(&*text.style, None)?;
    let layout_ascent_pt = printer_ascent(height_pt * layout_fraction);
    let descent_pt = units::quantize_points_to_office_print_grid(
      height_pt * cell.descent / (cell.ascent + cell.descent),
    );
    let ascent_pt = height_pt - descent_pt;
    (
      ascent_pt,
      descent_pt,
      baseline + ascent_pt - layout_ascent_pt,
    )
  } else {
    (
      cell.ascent / dots_per_point,
      cell.descent / dots_per_point,
      baseline,
    )
  };
  common::drawingml_image_effects::configure_baseline_text_reflection(
    effects,
    ascent_pt,
    descent_pt,
    axis_pt - anchor_bottom_pt,
  );
  Some(())
}

const POWERPOINT_TEXT_EFFECT_REFERENCE_FONT_PPEM: f32 = 43.0;
const POWERPOINT_TEXT_EFFECT_TIER_LINEAR_PT: f32 = 5.175;
const POWERPOINT_TEXT_EFFECT_TIER_QUADRATIC_PT: f32 = 0.075;

fn powerpoint_text_effect_run_advance(text: &TextItem, text_metrics: &mut TextMetrics) -> f32 {
  // The shadow and its alignment cell use the completed run's printer
  // advances, including kerning and word-origin corrections from line layout.
  text
    .style
    .semantic_character_advances_pt
    .as_deref()
    .filter(|advances| advances.len() == text.text.chars().count())
    .map_or_else(
      || text_metrics.measure_text(&text.text, &text.style),
      |advances| advances.iter().sum(),
    )
}

fn powerpoint_text_effect_source_bounds(
  text: &TextItem,
  ink_left: f32,
  ink_top: f32,
  text_metrics: &mut TextMetrics,
  ascent: Option<f32>,
) -> common::drawingml_image_effects::EffectOutputBounds {
  // A period, an accented capital and a descender all have the same shadow
  // height in Office. The transparent source encloses the run's natural cell
  // with half a cell on each side, a quarter above and half a cell below.
  // Paragraph spacing moves the baseline independently of this cell.
  let compatible = text
    .drawingml_text_effect_anchor
    .is_none_or(|anchor| anchor.compatible_line_spacing);
  if text.style.drawingml_character_bullet {
    const DOT: f32 = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
    let em = text.style.font_size_pt;
    let ppem = (em / DOT).round();
    if let Some(cell) = text_metrics.windows_cell_extents(&*text.style, Some(ppem), !compatible) {
      // The character bullet has its own device cell. PowerPoint divides the
      // integer height, leaving the odd dot on the far side. Applying this
      // before the page transform keeps both edges in phase as the box moves.
      let height = (cell.ascent + cell.descent) as u32;
      let near = (height / 2) as f32;
      let far = height as f32 - near;
      let above = ((height + 1) / 4) as f32;
      let baseline = text.y_pt + pptx_text_baseline_offset(text, text_metrics);
      let advance_width_pt = powerpoint_text_effect_run_advance(text, text_metrics);
      // buSzPct scales the logical advance before it is measured in master
      // units (1/8 pt). Half a printer dot at the end of the cell rounds down.
      let nominal = text.style.drawingml_nominal_font_size_pt.unwrap_or(em);
      let master_width = (advance_width_pt * nominal / em * 8.0).round();
      let width = (master_width * units::OFFICE_FIXED_OUTPUT_DPI / (8.0 * units::POINTS_PER_INCH)
        - 0.5)
        .ceil();
      return common::drawingml_image_effects::EffectOutputBounds {
        left_pt: text.x_pt - near * DOT - ink_left,
        top_pt: baseline - (cell.ascent + above) * DOT - ink_top,
        right_pt: text.x_pt + (width + far) * DOT - ink_left,
        bottom_pt: baseline + (cell.descent + far) * DOT - ink_top,
      };
    }
  }
  let cell = powerpoint_padded_run_bounds(text, compatible, text_metrics, ascent);
  common::drawingml_image_effects::EffectOutputBounds {
    left_pt: cell.left_pt - ink_left,
    top_pt: cell.top_pt - ink_top,
    right_pt: cell.right_pt - ink_left,
    bottom_pt: cell.bottom_pt - ink_top,
  }
}

fn powerpoint_padded_run_bounds(
  text: &TextItem,
  compatible: bool,
  text_metrics: &mut TextMetrics,
  ascent: Option<f32>,
) -> common::drawingml_image_effects::EffectOutputBounds {
  let baseline = text.y_pt + pptx_text_baseline_offset(text, text_metrics);
  let advance = powerpoint_text_effect_run_advance(text, text_metrics);
  // The recorder pads the realized natural cell. Round ascent, external
  // leading and descent separately before halving the full printer height.
  const DOT: f32 = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  if !compatible
    && ascent.is_none()
    && let Some(cell) = text_metrics.windows_cell_extents(
      &*text.style,
      Some((text.style.font_size_pt / DOT).round()),
      true,
    )
  {
    return powerpoint_padded_character_cell(
      text.x_pt,
      baseline,
      advance,
      cell.ascent * DOT,
      (cell.ascent + cell.descent) * DOT,
    );
  }
  let cell_height = powerpoint_text_effect_cell_height(text, compatible, text_metrics);
  let ascent =
    ascent.unwrap_or_else(|| powerpoint_text_cell_ascent(text, compatible, text_metrics));
  powerpoint_padded_character_cell(text.x_pt, baseline, advance, ascent, cell_height)
}

fn powerpoint_padded_character_cell(
  x: f32,
  baseline: f32,
  advance: f32,
  ascent: f32,
  cell_height: f32,
) -> common::drawingml_image_effects::EffectOutputBounds {
  let half_cell = cell_height * 0.5;
  let cell_top = baseline - ascent;
  common::drawingml_image_effects::EffectOutputBounds {
    left_pt: x - half_cell,
    top_pt: cell_top - 0.25 * cell_height,
    right_pt: x + advance + half_cell,
    bottom_pt: cell_top + cell_height + half_cell,
  }
}

fn prepare_run_effect_raster(
  container: &mut common::drawingml_image_effects::ImageEffectContainer,
  text: &TextItem,
  metrics: &mut TextMetrics,
) -> f32 {
  let ascent = text
    .drawingml_text_effect_anchor
    .filter(|anchor| anchor.ascent_pt > 0.0)
    .map_or_else(
      || powerpoint_text_cell_ascent(text, true, metrics),
      |anchor| anchor.ascent_pt,
    );
  prepare_powerpoint_text_effect_raster(
    container,
    ascent,
    text
      .style
      .drawingml_nominal_font_size_pt
      .unwrap_or(text.style.font_size_pt),
  )
}

fn prepare_powerpoint_text_effect_raster(
  container: &mut common::drawingml_image_effects::ImageEffectContainer,
  line_ascent_pt: f32,
  effect_font_size_pt: f32,
) -> f32 {
  fn prepare(
    container: &mut common::drawingml_image_effects::ImageEffectContainer,
    maximum_authored_blur_pt: &mut f32,
    length_scale: f32,
  ) {
    for effect in &mut container.effects {
      match effect {
        ImageEffect::OuterShadow {
          blur_radius_px,
          distance_px,
          raster_length_scale,
          distance_length_scale,
          bounds_radius_scale,
          blur_kernel,
          ..
        } => {
          *blur_kernel = common::drawingml_image_effects::ShadowBlurKernel::PowerPointTextGaussian;
          // Distances and blur on a character effect are normalized to the
          // largest font ascent on the line. PowerPoint retains differences
          // between sub-half-point blur values on its printer grid.
          let blur_pt = *blur_radius_px * units::POINTS_PER_CSS_PIXEL;
          *maximum_authored_blur_pt = maximum_authored_blur_pt.max(blur_pt);
          // The 0.4-printer-dot floor applies separately to each authored
          // length. At 609 EMU the displacement or blur is zero; at 610
          // EMU the nonzero length includes the device intercept.
          let normalize = common::drawingml_image_effects::fixed_output_text_shadow_length_scale;
          let blur_scale = normalize(*blur_radius_px, length_scale);
          *raster_length_scale *= blur_scale;
          *bounds_radius_scale *= blur_scale;
          *distance_length_scale *= normalize(*distance_px, length_scale);
        }
        ImageEffect::AlphaModulate(nested)
        | ImageEffect::Blend {
          container: nested, ..
        }
        | ImageEffect::Container(nested) => prepare(nested, maximum_authored_blur_pt, length_scale),
        _ => {}
      }
    }
  }

  let mut maximum_authored_blur_pt = 0.0_f32;
  prepare(
    container,
    &mut maximum_authored_blur_pt,
    common::drawingml_image_effects::text_geometry_render_scale(line_ascent_pt),
  );

  // Direct2D's balanced Gaussian blur may pre-scale its input, while WPF's
  // BlurEffect first applies the element scale to an integer local kernel.
  // PowerPoint exposes the corresponding character-effect scale in fixed
  // output. Exact-config controls keep the tier unchanged when only the run
  // width or line suffix changes, but cross it at 14/15pt for a 9pt blur,
  // 26.6/26.7pt for 6pt, and 40/41pt for 4.5pt. Those boundaries share the
  // authored em after it is rounded to a 96-DPI ppem; the 600-DPI font size
  // used for glyph layout is a later, independent quantity. The 32pt controls
  // place the first three cumulative blur boundaries at 5.25, 10.65, and
  // 16.20pt, i.e. an arithmetic 0.15pt growth in successive tier widths.
  // Keep Print/Screen selection outside this rule: intent supplies the base
  // DPI and this divisor selects the same intermediate-surface tier.
  let effect_ppem = (effect_font_size_pt.max(f32::EPSILON) * units::CSS_PIXELS_PER_INCH
    / units::POINTS_PER_INCH)
    .round()
    .max(1.0);
  let em_scale = (effect_ppem / POWERPOINT_TEXT_EFFECT_REFERENCE_FONT_PPEM)
    .cbrt()
    .powi(2);
  let scaled_blur_pt = maximum_authored_blur_pt * em_scale;
  let linear = POWERPOINT_TEXT_EFFECT_TIER_LINEAR_PT;
  let quadratic = POWERPOINT_TEXT_EFFECT_TIER_QUADRATIC_PT;
  let positive_root =
    (-linear + (linear * linear + 4.0 * quadratic * scaled_blur_pt).sqrt()) / (2.0 * quadratic);
  positive_root.ceil().max(1.0)
}

fn powerpoint_compatible_cell_font_size(style: &TextStyle) -> f32 {
  style
    .automatic_escapement_font_size_pt
    .or(style.drawingml_nominal_font_size_pt)
    .unwrap_or(style.font_size_pt)
}

fn diagram_text_step(pt: f32) -> f32 {
  let scale = crate::text_metrics::POWERPOINT_TEXT_STEPS_PER_POINT;
  (pt * scale).round() / scale
}

#[derive(Clone, Copy)]
struct DiagramFontCell {
  height: f32,
  ascent: f32,
}

impl DiagramFontCell {
  fn new(style: &TextStyle, metrics: &mut TextMetrics) -> Self {
    // Measure the nominal em in 1/200 pt, before the printer rounds the
    // visible font. The line advance and block anchor share this cell.
    let vertical = metrics.line_vertical_metrics(style);
    let natural = vertical.line_height_pt();
    // The natural DirectWrite alignment cell adds external leading above
    // the baseline. A different insertion face can still extend its descent.
    let baseline = if vertical.directwrite_baseline_offset_pt > 0.0 {
      vertical.directwrite_baseline_offset_pt
    } else {
      raw_baseline_offset(style, natural, metrics) + style.baseline_shift_pt
    };
    let scale = if style.font_size_pt > 0.0 {
      powerpoint_compatible_cell_font_size(style) / style.font_size_pt
    } else {
      1.0
    };
    let ascent = diagram_text_step(baseline * scale);
    let below = vertical.windows_line_height_pt - vertical.baseline_offset_pt;
    let descent = diagram_text_step(
      if below > 0.0 {
        below
      } else {
        natural - baseline
      } * scale,
    );
    Self {
      height: ascent + descent,
      ascent,
    }
  }

  fn union(self, other: Self) -> Self {
    let ascent = self.ascent.max(other.ascent);
    let descent = (self.height - self.ascent).max(other.height - other.ascent);
    Self {
      height: ascent + descent,
      ascent,
    }
  }

  fn baseline(self, advance: f32) -> f32 {
    // Compression preserves the descent until three quarters of the
    // advance are needed above the baseline. Keep deeper natural descents.
    let offset = if advance < self.height {
      (self.ascent - 0.75 * self.height).min(0.0)
    } else {
      0.0
    };
    (self.ascent + (advance - self.height).min(0.0)).max(0.75 * advance + offset)
  }
}

fn powerpoint_text_cell_height(
  style: &TextStyle,
  compatible: bool,
  metrics: &mut TextMetrics,
) -> f32 {
  if compatible {
    // The text cell is sized before the glyph font is realized on the
    // printer grid. A 32 pt run emits a 32.04 pt font while its compatible
    // 90% lines still advance by 34.56 pt on every line.
    powerpoint_compatible_cell_font_size(style) * DEFAULT_TEXT_LINE_HEIGHT_SCALE
  } else {
    metrics.line_vertical_metrics(style).line_height_pt()
  }
}

fn powerpoint_text_effect_cell_height(
  text: &TextItem,
  compatible: bool,
  metrics: &mut TextMetrics,
) -> f32 {
  // With compatLnSpc, ordinary text uses the logical 1.2-em cell. An
  // explicit bullet face keeps its Windows cell, including for buSzPct.
  if compatible && text.style.drawingml_character_bullet {
    metrics
      .vertical_metrics(&*text.style)
      .windows_line_height_pt()
  } else {
    powerpoint_text_cell_height(&text.style, compatible, metrics)
  }
}

fn powerpoint_text_cell_ascent(
  text: &TextItem,
  compatible: bool,
  metrics: &mut TextMetrics,
) -> f32 {
  let ppem =
    (text.style.font_size_pt * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round();
  if let Some(fraction) = metrics.windows_ascent_fraction(&*text.style, Some(ppem)) {
    // The character-effect formatter fits the printer-rounded design metrics
    // into the run cell. The 16 pt Times and Arial controls distinguish these
    // from the VDMX hinted ascent and descent of the printer glyph.
    let height = powerpoint_text_effect_cell_height(text, compatible, metrics);
    units::quantize_points_to_office_print_grid(height * fraction)
  } else {
    metrics.line_vertical_metrics(&*text.style).ascent_pt
  }
}

fn powerpoint_text_glow_ascent(
  style: &TextStyle,
  compatible: bool,
  metrics: &mut TextMetrics,
) -> f32 {
  let ppem = (style.font_size_pt * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round();
  if let Some(fraction) = metrics.powerpoint_single_line_ascent_fraction(style, Some(ppem)) {
    let height = powerpoint_text_cell_height(style, compatible, metrics);
    units::quantize_points_to_office_print_grid(height * fraction)
  } else {
    metrics.line_vertical_metrics(style).ascent_pt
  }
}

fn assign_drawingml_text_effect_line_anchor(
  items: &mut [PageItem],
  text_metrics: &mut TextMetrics,
  compatible_line_spacing: bool,
  paragraph_mark: Option<&TextStyle>,
) {
  // ECMA-376 Part 1 section 20.1.8.45 defines `algn` as the origin for
  // shadow scale, skew, and offset, but does not select the character-level
  // rectangle. An exact PowerPoint fixed-output matrix supplies that missing
  // boundary: changing only the text-frame width leaves the shadow unchanged,
  // extending a no-effect suffix on the same physical line moves it, and text
  // after either a soft break or paragraph break does not. Absent `algn`
  // matches explicit `b`, while explicit `ctr` is the opposite-state control.
  // The anchor is therefore the union of the complete physical line's
  // character cells, independently of each effect run's tight glyph ink.
  if !items.iter().any(|item| {
    matches!(item, PageItem::Text(text)
      if text.style.drawingml_text_effects.is_some() || emoji::contains_bitmap_emoji(text))
  }) {
    return;
  }
  let body_runs = items.iter().filter_map(|item| match item {
    PageItem::Text(text) if !text.style.drawingml_character_bullet => Some(text),
    _ => None,
  });
  let has_glow = items.iter().any(|item| {
    matches!(item, PageItem::Text(text)
      if text.style.drawingml_text_effects.as_ref()
        .is_some_and(common::drawingml_image_effects::contains_glow))
  });
  // The bitmap padding belongs to the glyph run. Glow radius uses the
  // largest printer-aligned ascent on the physical line.
  let glow_ascent_pt = if has_glow {
    body_runs
      .clone()
      .map(|text| &*text.style)
      .chain(paragraph_mark)
      .map(|style| powerpoint_text_glow_ascent(style, compatible_line_spacing, text_metrics))
      .fold(0.0_f32, f32::max)
  } else {
    0.0
  };
  let ascent_pt = if compatible_line_spacing {
    // The line reserves the largest descent across its faces, including the
    // paragraph mark. Either the design cell or its printer realization can
    // require that descent. The mark inherits the final run's point size.
    let mut height = 0.0_f32;
    let mut descent = 0.0_f32;
    for style in body_runs.map(|text| &*text.style).chain(paragraph_mark) {
      let run_height = powerpoint_text_cell_height(style, true, text_metrics);
      let ppem =
        (style.font_size_pt * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round();
      let run_descent =
        if let Some(cell) = text_metrics.windows_cell_extents(style, Some(ppem), false) {
          run_height
            * cell
              .design_descent_fraction
              .max(cell.descent / (cell.ascent + cell.descent))
        } else {
          run_height - text_metrics.line_vertical_metrics(style).ascent_pt
        };
      height = height.max(run_height);
      descent = descent.max(run_descent);
    }
    units::quantize_points_to_office_print_grid((height - descent).max(0.0))
  } else {
    body_runs
      .map(|text| powerpoint_text_cell_ascent(text, false, text_metrics))
      .fold(0.0_f32, f32::max)
  };
  let mut bounds: Option<(f32, f32, f32, f32)> = None;
  for item in items.iter() {
    let PageItem::Text(text) = item else {
      continue;
    };
    let advance_width_pt = powerpoint_text_effect_run_advance(text, text_metrics);
    let baseline = text.y_pt + pptx_text_baseline_offset(text, text_metrics);
    // Win32 TEXTMETRIC defines a text cell as ascent above and descent below
    // the baseline. PowerPoint retains the laid-out DrawingML line height but
    // places that cell below the baseline by the selected face's descent. A
    // 16/24/32/40/48pt transform matrix independently pins this translation:
    // it moves bottom and center alignment by the same font-relative amount.
    let descent = text_metrics
      .line_vertical_metrics_for_text(&text.text, &text.style)
      .descent_pt;
    let logical = (
      text.x_pt,
      baseline - text.line_height_pt + descent,
      text.x_pt + advance_width_pt,
      baseline + descent,
    );
    bounds = Some(match bounds {
      Some((left, top, right, bottom)) => (
        left.min(logical.0),
        top.min(logical.1),
        right.max(logical.2),
        bottom.max(logical.3),
      ),
      None => logical,
    });
  }
  let Some((left, top, right, bottom)) = bounds else {
    return;
  };
  let anchor = common::Rect {
    origin: common::Point {
      x: common::Pt(left),
      y: common::Pt(top),
    },
    size: common::Size {
      width: common::Pt((right - left).max(f32::EPSILON)),
      height: common::Pt((bottom - top).max(f32::EPSILON)),
    },
  };
  for item in items {
    if let PageItem::Text(text) = item {
      text.drawingml_text_effect_anchor = Some(DrawingmlTextEffectAnchor {
        bounds: DrawingmlTextEffectBounds::Line(anchor),
        ascent_pt,
        glow_ascent_pt,
        compatible_line_spacing,
      });
    }
  }
}

fn collect_pptx_semantic_text_overlays(
  items: &[PageItem],
  output: &mut Vec<PageItem>,
  text_metrics: &mut TextMetrics,
) {
  for item in items {
    match item {
      PageItem::Text(text) => {
        if !pptx_text_preserves_semantic_overlay(text) {
          continue;
        }
        let mut text = text.clone();
        if !text.style.semantic_only {
          text.y_pt += pptx_text_baseline_offset(&text, text_metrics);
          text.style.semantic_only = true;
        }
        text.style.drawingml_text_effects = None;
        text.style.drawingml_text_static3d = None;
        output.push(PageItem::Text(text));
      }
      PageItem::Group { items, .. } => {
        collect_pptx_semantic_text_overlays(items, output, text_metrics);
      }
      PageItem::Image(_)
      | PageItem::LinkArea(_)
      | PageItem::Path(_)
      | PageItem::Rect(_)
      | PageItem::Line(_) => {}
    }
  }
}

fn pptx_text_preserves_semantic_overlay(text: &TextItem) -> bool {
  text
    .style
    .pdf_glyph_outline_options
    .as_ref()
    .is_none_or(|options| options.semantic_text_overlay)
}

fn flatten_pptx_text_effect_groups(items: &mut Vec<PageItem>) {
  let source = std::mem::take(items);
  for mut item in source {
    let lift = if let PageItem::Group {
      mask,
      clip,
      transform,
      blend_mode,
      opacity,
      items: children,
    } = &mut item
    {
      flatten_pptx_text_effect_groups(children);
      let separate_paint = match children.as_slice() {
        [PageItem::Image(_) | PageItem::Path(_), PageItem::Text(_)] => true,
        [PageItem::Text(text), PageItem::Image(image)] => {
          text.style.pdf_glyph_outlines
            && image.content_type.as_deref() == Some(common::OFFICE_BLACK_MATTED_PNG_CONTENT_TYPE)
        }
        _ => false,
      };
      mask.is_none()
        && clip.is_none()
        && transform.is_none()
        && *blend_mode == common::BlendMode::Normal
        && (*opacity - 1.0).abs() <= f32::EPSILON
        && separate_paint
    } else {
      false
    };
    if lift
      && let PageItem::Group {
        items: children, ..
      } = item
    {
      items.extend(children);
    } else {
      items.push(item);
    }
  }
}

fn pptx_text_item_ink_bounds(
  text: &TextItem,
  text_metrics: &mut TextMetrics,
) -> Option<(f32, f32, f32, f32)> {
  let baseline = text.y_pt + pptx_text_baseline_offset(text, text_metrics);
  let mut glyph_x = text.x_pt;
  let mut bounds: Option<(f32, f32, f32, f32)> = None;
  let shaped = text_metrics.shape_text(&text.text, &text.style)?;
  for glyph in shaped.glyphs {
    let font_size = glyph.font_size_pt;
    if let Some(glyph_bounds) = glyph.bounds_em {
      let glyph_left = glyph_x + (glyph.x_offset_em + glyph_bounds.x_min_em) * font_size;
      let glyph_right = glyph_x + (glyph.x_offset_em + glyph_bounds.x_max_em) * font_size;
      let glyph_top = baseline - (glyph.y_offset_em + glyph_bounds.y_max_em) * font_size;
      let glyph_bottom = baseline - (glyph.y_offset_em + glyph_bounds.y_min_em) * font_size;
      bounds = Some(match bounds {
        Some((old_left, old_top, old_right, old_bottom)) => (
          old_left.min(glyph_left),
          old_top.min(glyph_top),
          old_right.max(glyph_right),
          old_bottom.max(glyph_bottom),
        ),
        None => (glyph_left, glyph_top, glyph_right, glyph_bottom),
      });
    }
    glyph_x += glyph.x_advance_em * font_size;
  }
  bounds
}

pub(crate) fn text_items_ink_bounds<'a>(
  items: impl IntoIterator<Item = &'a PageItem>,
  text_metrics: &mut TextMetrics,
) -> Option<(f32, f32, f32, f32)> {
  let mut bounds: Option<(f32, f32, f32, f32)> = None;
  for item in items {
    let PageItem::Text(text) = item else {
      continue;
    };
    let Some((left, top, right, bottom)) = pptx_text_item_ink_bounds(text, text_metrics) else {
      continue;
    };
    bounds = Some(match bounds {
      Some((old_left, old_top, old_right, old_bottom)) => (
        old_left.min(left),
        old_top.min(top),
        old_right.max(right),
        old_bottom.max(bottom),
      ),
      None => (left, top, right, bottom),
    });
  }
  bounds
}

fn text_base_style(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  text_body: &TextBody,
  table_text_style: Option<&TableStyleTextProperties>,
  base_font_size_pt: Option<f32>,
  shape_rotation_deg: f32,
  frontal_shape_scene: Option<&a::Scene3DType>,
) -> TextStyle {
  let options = TextLoweringOptions::from_text_body(text_body);
  let base_font_size_pt = base_font_size_pt.unwrap_or(DEFAULT_TEXT_FONT_SIZE_PT);
  let drawingml_text_static3d = drawingml_text_static3d(
    import,
    slide,
    text_body.body_properties.as_deref(),
    frontal_shape_scene,
  );
  let has_effective_text_3d = drawingml_text_static3d.is_some()
    || text_body
      .body_properties
      .as_deref()
      .is_some_and(effective_text_3d);
  // At angles other than a quarter turn, ordinary text becomes contours.
  // Two-dimensional WordArt also keeps a transparent searchable copy.
  let outline_rotation = (options.rotation_deg + shape_rotation_deg) % 90.0 != 0.0;
  let warped = text_body
    .display_properties
    .preset_text_warp
    .is_some_and(|preset| preset != a::TextShapeValues::TextNoShape);
  let vectorize_without_semantic_overlay = has_effective_text_3d || (outline_rotation && !warped);
  let pdf_glyph_outlines =
    vectorize_without_semantic_overlay || warped || text_body.display_properties.from_word_art;
  // DrawingML shape creation seeds all three script families from the
  // current theme's minor font collection before paragraph/run formatting is
  // applied. LibreOffice does this in oox/source/drawingml/shape.cxx; direct
  // a:latin/a:ea/a:cs values below still override these inherited defaults.
  let theme_latin = import
    .resolve_theme_font_for_slide(slide, "+mn-lt")
    .unwrap_or("Liberation Sans");
  let mut base_style = TextStyle {
    embedded_fonts: import.embedded_fonts.clone(),
    font_family: Some(Arc::from(theme_latin)),
    // The theme selects the initial face. Native visible-glyph and paragraph
    // mark controls with different slide themes keep Calibri as the fallback
    // for an unknown Latin family. Named substitutions remain font mappings.
    fallback_font_family: Some(Arc::from("Calibri")),
    font_size_pt: base_font_size_pt,
    drawingml_nominal_font_size_pt: Some(base_font_size_pt),
    // MS-OI29500 §21.1.2.3.9. An absent kern leaves ordinary shape text
    // unkerned until a master, paragraph or run supplies a minimum size.
    kerning_minimum_size_pt: Some(f32::INFINITY),
    use_windows_font_metrics: true,
    rotation_deg: options.rotation_deg,
    pdf_glyph_outlines,
    pdf_glyph_outline_options: pdf_glyph_outlines.then(|| {
      Arc::new(common::PdfGlyphOutlineOptions {
        vml_fitted_text: false,
        semantic_text_overlay: !vectorize_without_semantic_overlay,
        wordprocessing_outline: false,
        gdi_synthetic_bold: true,
        wordprocessing_unscaled_linear_fill: false,
        definition_width_basis: common::PdfGlyphDefinitionWidthBasis::AtLeastFontSize,
        definition_trailing_advance: common::Pt(0.0),
        fill: None,
        image_fill: None,
        fill_has_authored_transparency: false,
        outline_fill: None,
        outline_stroke: None,
        outline_has_authored_transparency: false,
        transform: None,
        text_warp: None,
        vml_text_shadow: None,
        vml_text_shadow_secondary: None,
      })
    }),
    ..TextStyle::default()
  };
  base_style.east_asia_font_family = import
    .resolve_theme_font_for_slide(slide, "+mn-ea")
    .map(Arc::from);
  base_style.complex_font_family = import
    .resolve_theme_font_for_slide(slide, "+mn-cs")
    .map(Arc::from);
  if let Some(table_text_style) = table_text_style {
    apply_table_text_style(import, slide, table_text_style, &mut base_style);
  }
  base_style.drawingml_text_static3d = drawingml_text_static3d;
  base_style
}

fn drawingml_text_static3d(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  properties: Option<&a::BodyProperties>,
  frontal_shape_scene: Option<&a::Scene3DType>,
) -> Option<common::drawingml_3d::Static3dStyle> {
  let properties = properties?;
  let scene = properties
    .scene3_d_type
    .as_deref()
    .or(frontal_shape_scene)?;
  let shape = match properties.body_properties_choice2.as_ref()? {
    a::BodyPropertiesChoice2::Shape3DType(shape) => shape,
    a::BodyPropertiesChoice2::FlatText(_) => return None,
  };
  if !effective_text_static3d(scene, shape) {
    return None;
  }
  let resolver = PptxImageEffectColorResolver {
    import,
    slide,
    chart_resource: None,
    placeholder_color: None,
  };
  Some(resolved_text_camera_style(scene, shape, |color| {
    resolver.resolve(color)
  }))
}

pub(crate) fn resolved_text_camera_style(
  scene: &a::Scene3DType,
  shape: &a::Shape3DType,
  resolve: impl Fn(Option<Color>) -> Option<ResolvedEffectColor>,
) -> common::drawingml_3d::Static3dStyle {
  let extrusion_color = shape
    .extrusion_color
    .as_deref()
    .and_then(|color| color.extrusion_color_choice.as_ref())
    .and_then(Color::from_extrusion_color_choice)
    .and_then(|color| resolve(Some(color)))
    .map(|color| common::drawingml_3d::Static3dColor {
      color: color.color,
      alpha: color.alpha,
    });
  let contour_color = shape
    .contour_color
    .as_deref()
    .and_then(|color| color.contour_color_choice.as_ref())
    .and_then(Color::from_contour_color_choice)
    .and_then(|color| resolve(Some(color)))
    .map(|color| common::drawingml_3d::Static3dColor {
      color: color.color,
      alpha: color.alpha,
    });
  common::drawingml_3d::Static3dStyle {
    scene: Box::new(scene.clone()),
    shape: Box::new(shape.clone()),
    extrusion_color,
    contour_color,
    wordprocessing_effect_plane_z_pt: None,
  }
}

fn effective_text_static3d(scene: &a::Scene3DType, shape: &a::Shape3DType) -> bool {
  // A contour on an otherwise flat, front-facing glyph produces vector
  // outlines using the same printer advances as a projected text body.
  text_3d_requires_surface(scene, shape) || shape.contour_width.is_some_and(|v| v.to_emu() != 0)
}

fn text_3d_requires_surface(scene: &a::Scene3DType, shape: &a::Shape3DType) -> bool {
  effective_text_scene3d(scene) || text_shape_has_surface(shape)
}

fn text_shape_has_surface(shape: &a::Shape3DType) -> bool {
  shape.extrusion_height.is_some_and(|v| v.to_emu() != 0)
    || common::drawingml_3d::shape_has_bevel_height(shape)
}

pub(crate) fn effective_text_3d(properties: &a::BodyProperties) -> bool {
  let scene = properties.scene3_d_type.as_deref();
  match properties.body_properties_choice2.as_ref() {
    // A text solid without a scene keeps its glyph outlines in fixed output.
    Some(a::BodyPropertiesChoice2::Shape3DType(shape)) => scene.map_or_else(
      || text_shape_has_surface(shape),
      |scene| effective_text_static3d(scene, shape),
    ),
    Some(a::BodyPropertiesChoice2::FlatText(flat)) => {
      scene.is_some_and(|scene| effective_text_scene3d(scene) || flat.z.is_some())
    }
    None => scene.is_some_and(effective_text_scene3d),
  }
}

fn effective_text_scene3d(scene: &a::Scene3DType) -> bool {
  // PowerPoint templates commonly retain a front-facing scene plus an empty
  // sp3d on title placeholders. That container carries no visible 3-D state:
  // Office exports the inherited title as ordinary searchable text. Scene
  // camera and backdrop state can activate an otherwise flat body.
  // Rotating the lights alone has no surface to shade in this view.
  scene.camera.preset != a::PresetCameraValues::OrthographicFront
    || scene.camera.field_of_view.is_some()
    || scene.camera.zoom.is_some()
    || scene.camera.rotation.as_ref().is_some_and(|rotation| {
      [rotation.latitude, rotation.longitude, rotation.revolution]
        .into_iter()
        .any(|angle| angle.rem_euclid(21_600_000) != 0)
    })
    || scene.backdrop.is_some()
}

fn text_auto_fit_scales(options: &TextLoweringOptions) -> (f32, f32) {
  // a:spAutoFit grows the containing shape; it does not shrink the text or
  // reduce its line spacing. a:normAutofit is the text-scaling mode and its
  // explicit fontScale/lnSpcReduction values are already carried by options.
  (options.font_scale, options.line_scale)
}

fn apply_font_reference_text_style(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  reference: &FontStyleReference,
  style: &mut TextStyle,
) {
  if let Some(typeface) = import.get_theme_latin_font(slide, reference.index) {
    style.font_family = Some(Arc::from(typeface));
  }
  let complex_slot = match reference.index {
    a::FontCollectionIndexValues::Major => Some("+mj-cs"),
    a::FontCollectionIndexValues::Minor => Some("+mn-cs"),
    a::FontCollectionIndexValues::None => None,
  };
  if let Some(slot) = complex_slot {
    style.complex_font_family = Some(Arc::from(
      import
        .resolve_theme_font_for_slide(slide, slot)
        .unwrap_or(slot),
    ));
  }
  if let Some(paint) = reference
    .placeholder_color
    .as_ref()
    .and_then(|color| display_text_paint(import, slide, color))
  {
    style.color = paint.color;
    style.opacity = paint.opacity;
  }
}

fn apply_table_text_style(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  properties: &TableStyleTextProperties,
  style: &mut TextStyle,
) {
  if let Some(font_reference) = &properties.font_reference {
    apply_font_reference_text_style(import, slide, font_reference, style);
  }
  if let Some(typeface) = properties.fonts.latin.as_deref() {
    style.font_family = Some(Arc::from(typeface));
  }
  if let Some(bold) = properties.bold.and_then(boolean_style_value) {
    style.bold = bold;
  }
  if let Some(italic) = properties.italic.and_then(boolean_style_value) {
    style.italic = italic;
  }
  if let Some(paint) = properties
    .color
    .as_ref()
    .and_then(|color| display_text_paint(import, slide, color))
  {
    style.color = paint.color;
    style.opacity = paint.opacity;
  }
}

fn boolean_style_value(value: a::BooleanStyleValues) -> Option<bool> {
  match value {
    a::BooleanStyleValues::On => Some(true),
    a::BooleanStyleValues::Off => Some(false),
    a::BooleanStyleValues::Default => None,
  }
}

#[derive(Clone, Copy, Debug)]
struct TextFrame {
  x_pt: f32,
  y_pt: f32,
  width_pt: f32,
  height_pt: f32,
}

impl TextFrame {
  fn on_writing_axes(self, vertical: Option<a::TextVerticalValues>) -> Self {
    use a::TextVerticalValues::*;
    if matches!(
      vertical,
      Some(Vertical | Vertical270 | EastAsianVetical | MongolianVertical)
    ) {
      // Rotate the content rectangle around its center into the formatter's
      // horizontal axes. The PDF run transform sends the baseline back to the slide.
      self.with_swapped_axes()
    } else {
      self
    }
  }

  fn with_swapped_axes(self) -> Self {
    let offset = (self.width_pt - self.height_pt) * 0.5;
    Self {
      x_pt: self.x_pt + offset,
      y_pt: self.y_pt - offset,
      width_pt: self.height_pt,
      height_pt: self.width_pt,
    }
  }
}

#[derive(Clone, Copy, Debug)]
struct ShapeTextDistances100mm {
  left: i32,
  top: i32,
  right: i32,
  bottom: i32,
}

struct DrawShapeSummaryParts<'a> {
  page_index: usize,
  shape_path: Vec<usize>,
  service_name: String,
  geometry: Option<String>,
  text: String,
  frame: TextFrame,
  fill: Option<&'a FillProperties>,
  rotation_deg: f32,
  flip_h: bool,
  flip_v: bool,
  text_distances: Option<ShapeTextDistances100mm>,
}

fn draw_shape_summary_from_parts(parts: DrawShapeSummaryParts<'_>) -> PptxDrawShapeSummary {
  let (fill_style, gradient_style, gradient_angle) =
    fill_summary(parts.fill, parts.rotation_deg, parts.flip_h, parts.flip_v);
  PptxDrawShapeSummary {
    page_index: parts.page_index,
    shape_path: parts.shape_path,
    service_name: parts.service_name,
    geometry: parts.geometry,
    text: parts.text,
    left_100mm: points_to_100mm(parts.frame.x_pt),
    top_100mm: points_to_100mm(parts.frame.y_pt),
    right_100mm: points_to_100mm(parts.frame.x_pt + parts.frame.width_pt),
    bottom_100mm: points_to_100mm(parts.frame.y_pt + parts.frame.height_pt),
    width_100mm: points_to_100mm(parts.frame.width_pt),
    height_100mm: points_to_100mm(parts.frame.height_pt),
    fill_style,
    fill_uses_slide_background: false,
    gradient_style,
    gradient_angle,
    text_left_distance_100mm: parts.text_distances.map(|distances| distances.left),
    text_upper_distance_100mm: parts.text_distances.map(|distances| distances.top),
    text_right_distance_100mm: parts.text_distances.map(|distances| distances.right),
    text_lower_distance_100mm: parts.text_distances.map(|distances| distances.bottom),
  }
}

fn text_distances_from_frame(
  x_pt: f32,
  y_pt: f32,
  width_pt: f32,
  height_pt: f32,
  frame: TextFrame,
) -> ShapeTextDistances100mm {
  ShapeTextDistances100mm {
    left: points_to_100mm(frame.x_pt - x_pt),
    top: points_to_100mm(frame.y_pt - y_pt),
    right: points_to_100mm(x_pt + width_pt - frame.x_pt - frame.width_pt),
    bottom: points_to_100mm(y_pt + height_pt - frame.y_pt - frame.height_pt),
  }
}

fn shape_geometry_name(geometry: Option<&CustomShapeGeometry>) -> Option<String> {
  match geometry {
    Some(CustomShapeGeometry::Preset(preset)) => Some(format!("ooxml-{:?}", preset.preset)),
    Some(CustomShapeGeometry::Custom(_)) => Some("custom".to_string()),
    None => None,
  }
}

fn diagram_geometry_name(properties: &dsp::ShapeProperties) -> Option<String> {
  match properties.shape_properties_choice1.as_ref() {
    Some(dsp::ShapePropertiesChoice::PresetGeometry(preset)) => {
      Some(format!("ooxml-{:?}", preset.preset))
    }
    Some(dsp::ShapePropertiesChoice::CustomGeometry(_)) => Some("custom".to_string()),
    None => None,
  }
}

fn shape_text(text_body: Option<&TextBody>) -> String {
  text_body.map(text_body_plain_text).unwrap_or_default()
}

fn rotated_shape_geo_top_left(
  x_pt: f32,
  y_pt: f32,
  width_pt: f32,
  height_pt: f32,
  rotation_deg: f32,
) -> (f32, f32) {
  if rotation_deg.abs() <= f32::EPSILON {
    return (x_pt, y_pt);
  }
  let center_x = x_pt + width_pt / 2.0;
  let center_y = y_pt + height_pt / 2.0;
  rotate_point(x_pt, y_pt, center_x, center_y, rotation_deg.to_radians())
}

fn fill_summary(
  fill: Option<&FillProperties>,
  rotation_deg: f32,
  flip_h: bool,
  flip_v: bool,
) -> (String, Option<String>, Option<i16>) {
  match fill.map(|fill| &fill.kind) {
    Some(FillKind::None) => ("None".to_string(), None, None),
    Some(FillKind::SlideBackground) => ("SlideBackground".to_string(), None, None),
    Some(FillKind::Solid(_)) => ("Solid".to_string(), None, None),
    Some(FillKind::Group) => ("Group".to_string(), None, None),
    Some(FillKind::Blip(_)) => ("Bitmap".to_string(), None, None),
    Some(FillKind::Pattern(_) | FillKind::ResolvedBrush(_)) => ("Pattern".to_string(), None, None),
    Some(FillKind::Gradient(gradient)) => (
      "Gradient".to_string(),
      Some(gradient_style(gradient)),
      gradient_angle(gradient, rotation_deg, flip_h, flip_v),
    ),
    None => ("Default".to_string(), None, None),
  }
}

fn gradient_style(gradient: &a::GradientFill) -> String {
  match gradient_geometry(gradient) {
    a::GradientFillChoice::LinearGradientFill(_) => "Linear".to_string(),
    a::GradientFillChoice::PathGradientFill(path) => match path.path {
      Some(a::PathShadeValues::Circle) => "Radial".to_string(),
      Some(a::PathShadeValues::Rectangle | a::PathShadeValues::Shape) | None => {
        "Rectangle".to_string()
      }
    },
  }
}

fn gradient_angle(
  gradient: &a::GradientFill,
  rotation_deg: f32,
  flip_h: bool,
  flip_v: bool,
) -> Option<i16> {
  let a::GradientFillChoice::LinearGradientFill(linear) = gradient_geometry(gradient) else {
    return None;
  };
  let mut shade_angle = linear.angle.unwrap_or_default();
  if flip_h {
    shade_angle = 180 * 60_000 - shade_angle;
  }
  if flip_v {
    shade_angle = -shade_angle;
  }
  let shape_rotation = (rotation_deg * 60_000.0).round() as i32;
  let dml_angle = shade_angle + shape_rotation;
  Some((8100 - dml_angle / 6_000).rem_euclid(3600) as i16)
}

fn record_diagram_draw_shape_summary(
  summary: &mut PptxLayoutSummary,
  page_index: usize,
  shape: &dsp::Shape,
  bounds: shared_diagram::DiagramBounds,
  transform: DiagramDrawingTransform,
) {
  let fill = diagram_fill_properties(&shape.shape_properties);
  let text_body = shape
    .text_body
    .as_deref()
    .map(TextBody::from_diagram_drawing);
  let text_distances = text_body.as_ref().map(|text_body| {
    let frame = diagram_drawing_text_frame(shape, bounds, transform, text_body);
    frame.text_distances_100mm.unwrap_or_else(|| {
      text_distances_from_frame(bounds.x, bounds.y, bounds.width, bounds.height, frame.frame)
    })
  });
  let rotation_deg = shape
    .shape_properties
    .transform2_d
    .as_deref()
    .and_then(|transform| transform.rotation)
    .map(|rotation| rotation as f32 / 60_000.0)
    .unwrap_or_default();
  summary
    .draw_shapes
    .push(draw_shape_summary_from_parts(DrawShapeSummaryParts {
      page_index,
      shape_path: Vec::new(),
      service_name: "DiagramShape".to_string(),
      geometry: diagram_geometry_name(&shape.shape_properties),
      text: text_body
        .as_ref()
        .map(text_body_plain_text)
        .unwrap_or_default(),
      frame: TextFrame {
        x_pt: bounds.x,
        y_pt: bounds.y,
        width_pt: bounds.width,
        height_pt: bounds.height,
      },
      fill: fill.as_ref(),
      rotation_deg,
      flip_h: shape
        .shape_properties
        .transform2_d
        .as_deref()
        .and_then(|transform| transform.horizontal_flip)
        .is_some_and(|value| value.as_bool()),
      flip_v: shape
        .shape_properties
        .transform2_d
        .as_deref()
        .and_then(|transform| transform.vertical_flip)
        .is_some_and(|value| value.as_bool()),
      text_distances,
    }));
}

fn diagram_fill_properties(properties: &dsp::ShapeProperties) -> Option<FillProperties> {
  Some(match properties.shape_properties_choice2.as_ref()? {
    dsp::ShapePropertiesChoice2::NoFill(_) => FillProperties {
      kind: FillKind::None,
      placeholder_color: None,
    },
    dsp::ShapePropertiesChoice2::SolidFill(fill) => FillProperties {
      kind: FillKind::Solid(
        fill
          .solid_fill_choice
          .as_ref()
          .and_then(Color::from_solid_fill_choice),
      ),
      placeholder_color: None,
    },
    dsp::ShapePropertiesChoice2::GradientFill(fill) => FillProperties {
      kind: FillKind::Gradient(fill.clone()),
      placeholder_color: None,
    },
    dsp::ShapePropertiesChoice2::BlipFill(fill) => FillProperties {
      kind: FillKind::bitmap(fill),
      placeholder_color: None,
    },
    dsp::ShapePropertiesChoice2::PatternFill(fill) => FillProperties {
      kind: FillKind::Pattern(fill.clone()),
      placeholder_color: None,
    },
    dsp::ShapePropertiesChoice2::GroupFill => FillProperties {
      kind: FillKind::Group,
      placeholder_color: None,
    },
  })
}

fn record_smartart_text_shape(
  summary: Option<&mut PptxLayoutSummary>,
  page_index: usize,
  text_body: &TextBody,
  text_area_x_pt: f32,
  text_area_y_pt: f32,
  frame: TextFrame,
) {
  let Some(summary) = summary else {
    return;
  };
  let text = text_body_plain_text(text_body);
  if text.trim().is_empty() {
    return;
  }
  summary
    .smartart_text_shapes
    .push(PptxSmartArtTextShapeSummary {
      page_index,
      text,
      text_left_distance_100mm: points_to_100mm(frame.x_pt - text_area_x_pt),
      text_upper_distance_100mm: points_to_100mm(frame.y_pt - text_area_y_pt),
      text_anchor_left_100mm: points_to_100mm(frame.x_pt),
      text_anchor_top_100mm: points_to_100mm(frame.y_pt),
      text_anchor_right_100mm: points_to_100mm(frame.x_pt + frame.width_pt),
      text_anchor_bottom_100mm: points_to_100mm(frame.y_pt + frame.height_pt),
    });
}

fn text_body_plain_text(text_body: &TextBody) -> String {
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
    .collect::<Vec<_>>()
    .join("\n")
}

fn points_to_100mm(value: f32) -> i32 {
  (value * 2540.0 / 72.0).round() as i32
}

fn rotate_point(x: f32, y: f32, center_x: f32, center_y: f32, angle: f32) -> (f32, f32) {
  let point = Affine::rotate_about(f64::from(angle), (f64::from(center_x), f64::from(center_y)))
    * kurbo::Point::new(f64::from(x), f64::from(y));
  (point.x as f32, point.y as f32)
}

#[derive(Clone, Copy, Debug, Default)]
struct TextDistances {
  left: f32,
  top: f32,
  right: f32,
  bottom: f32,
}

#[derive(Clone, Copy, Debug)]
struct TextCursor {
  x_pt: f32,
  y_pt: f32,
  column_index: usize,
}

impl TextCursor {
  fn anchored(frame: TextFrame, y_pt: f32, options: &TextLoweringOptions) -> (Self, f32) {
    // A clipped column advances against the unanchored frame. Apply the
    // alignment offset to painting after the visible text height is known.
    let flow_y = if options.clip_vertical_overflow {
      frame.y_pt
    } else {
      y_pt
    };
    (
      Self {
        x_pt: frame.x_pt,
        y_pt: flow_y,
        column_index: 0,
      },
      y_pt - flow_y,
    )
  }

  fn place_line(
    &mut self,
    frame: TextFrame,
    options: TextLoweringOptions,
    height_pt: f32,
    first: bool,
  ) -> bool {
    advance_text_column_if_needed(self, frame, options, height_pt);
    // PowerPoint retains the first line even in an undersized frame.
    !options.clip_vertical_overflow
      || first
      || self.y_pt + height_pt <= frame.y_pt + frame.height_pt + 0.01
  }
}

#[derive(Clone)]
struct TextLineRun<'a> {
  run: &'a TextRun,
  text: String,
  trailing_spaces: usize,
  width_pt: f32,
  style: TextStyle,
  kind: TextLineRunKind,
  math: Option<Rc<DrawingmlMathLayout>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TextLineRunKind {
  Text,
  Tab { target_pt: f32 },
}

impl TextLineRunKind {
  fn is_tab(self) -> bool {
    matches!(self, Self::Tab { .. })
  }
}

#[derive(Default)]
struct TextLine<'a> {
  runs: Vec<TextLineRun<'a>>,
  diagram_mark_cell: Option<DiagramFontCell>,
  empty_style: Option<Box<TextStyle>>,
  width_pt: f32,
  after_hard_break: bool,
  detached_trailing_spaces_pt: [f32; 2],
}

#[derive(Clone, Copy, Debug)]
struct TextLoweringOptions {
  font_scale: f32,
  line_scale: f32,
  use_nominal_font_size: bool,
  use_first_last_paragraph_spacing: bool,
  compatible_line_spacing: bool,
  table_cell: bool,
  diagram_font_cell: bool,
  auto_fit: TextAutoFit,
  vertical: Option<a::TextVerticalValues>,
  rotation_deg: f32,
  rotation_center_pt: Option<(f32, f32)>,
  font_mode: common::PowerPointFontMode,
  column_count: usize,
  column_spacing_pt: f32,
  right_to_left_columns: bool,
  word_wrap: bool,
  preserve_warp_trailing_spaces: bool,
  fit_whole_words: bool,
  clip_vertical_overflow: bool,
  anchor_center: bool,
}

fn diagram_uses_compatible_line_spacing(text_body: &TextBody) -> bool {
  text_body
    .body_properties
    .as_deref()
    .and_then(|properties| properties.compatible_line_spacing)
    .is_some_and(bool::from)
}

fn shape_text_font_mode(text_body: &TextBody) -> common::PowerPointFontMode {
  use icu_properties::{CodePointMapData, props::Script};

  let horizontal = matches!(
    text_body.display_properties.vertical,
    None | Some(a::TextVerticalValues::Horizontal)
  );
  let script = CodePointMapData::<Script>::new();
  // A combining sequence or a complex script in another paragraph can
  // switch the whole text body to OpenType positioning. Qualify the source
  // body before wrapping splits it into individually shaped portions.
  let western = text_body
    .paragraphs
    .iter()
    .flat_map(|paragraph| &paragraph.runs)
    .all(|run| {
      run.math_source.is_none()
        && run.text.chars().all(|character| {
          character.is_ascii()
            || matches!(character, '\u{00a0}'..='\u{017f}')
            || script.get(character) == Script::Latin
        })
    });
  if horizontal && western {
    common::PowerPointFontMode::SimpleShapeText
  } else {
    common::PowerPointFontMode::ShapeText
  }
}

impl TextLoweringOptions {
  fn centers_text_block(&self) -> bool {
    self.anchor_center && self.column_count == 1
  }

  fn set_diagram_font_cell(&mut self, text_body: &TextBody) {
    self.compatible_line_spacing = diagram_uses_compatible_line_spacing(text_body);
    self.diagram_font_cell = !self.compatible_line_spacing;
  }

  fn from_text_body(text_body: &TextBody) -> Self {
    Self {
      font_scale: text_body.display_properties.font_scale(),
      line_scale: text_body.display_properties.line_height_scale(),
      use_nominal_font_size: false,
      use_first_last_paragraph_spacing: text_body
        .display_properties
        .use_first_last_paragraph_spacing,
      compatible_line_spacing: text_body.display_properties.compatible_line_spacing,
      table_cell: false,
      diagram_font_cell: false,
      auto_fit: text_body.display_properties.auto_fit,
      vertical: text_body.display_properties.vertical,
      rotation_deg: text_body.display_properties.rotation_degrees(),
      rotation_center_pt: None,
      font_mode: shape_text_font_mode(text_body),
      column_count: text_body.display_properties.column_count.max(1),
      column_spacing_pt: units::emu_to_points(text_body.display_properties.column_spacing_emu),
      right_to_left_columns: text_body.display_properties.right_to_left_columns,
      word_wrap: text_body.display_properties.word_wrap,
      preserve_warp_trailing_spaces: !text_body.display_properties.word_wrap
        && text_body
          .display_properties
          .preset_text_warp
          .is_some_and(|preset| {
            !matches!(
              preset,
              a::TextShapeValues::TextNoShape | a::TextShapeValues::TextCircle
            )
          }),
      fit_whole_words: false,
      // ECMA-376 §21.1.2.1.1: omitted vertOverflow permits text outside
      // the frame, including when noAutofit fixes the authored font size.
      clip_vertical_overflow: matches!(
        text_body.display_properties.vertical_overflow,
        Some(a::TextVerticalOverflowValues::Clip | a::TextVerticalOverflowValues::Ellipsis)
      ),
      anchor_center: text_body.display_properties.anchor_center,
    }
  }

  fn fitted_font_size(&self, nominal: f32) -> f32 {
    let scaled = nominal * self.font_scale;
    // ECMA-376 §21.1.2.1.3 applies fontScale to each run's original size.
    // PowerPoint rounds a reduced normal-autofit size to whole points.
    // Unreduced text retains its authored hundredths until printer rounding.
    let round_to_points = matches!(self.auto_fit, TextAutoFit::Normal { .. })
      || (self.diagram_font_cell && self.auto_fit == TextAutoFit::Shape);
    if self.font_scale < 1.0 && round_to_points {
      scaled.round().max(MINIMUM_TEXT_FONT_SIZE_PT)
    } else {
      scaled.max(MINIMUM_TEXT_FONT_SIZE_PT)
    }
  }

  fn fitted_character_spacing(&self, points: f32) -> f32 {
    // DrawingML spc is an absolute point adjustment. Normal autofit fits the
    // glyph size while retaining the authored tracking. Generated diagrams
    // may also supply a geometry-derived scale through this path.
    if matches!(self.auto_fit, TextAutoFit::Normal { .. }) {
      points
    } else {
      points * self.font_scale
    }
  }

  fn fitted_line_spacing(&self, spacing: ParagraphLineSpacing) -> (ParagraphLineSpacing, f32) {
    if !matches!(self.auto_fit, TextAutoFit::Normal { .. }) {
      return (spacing, self.line_scale);
    }
    let ratio = match spacing {
      ParagraphLineSpacing::Default => 1.0,
      ParagraphLineSpacing::Percent(ratio) => ratio,
      ParagraphLineSpacing::Points(points) => {
        return (ParagraphLineSpacing::Points(points.round()), 1.0);
      }
    };
    // Normal autofit subtracts percentage points before realizing the whole
    // percent, with a 1% minimum. Recover the authored thousandths before
    // rounding so the binary ratios cannot displace an exact half percent.
    let authored = (ratio * 100_000.0).round();
    let reduction = ((1.0 - self.line_scale) * 100_000.0).round();
    let percent = ((authored - reduction) / 1000.0).round().max(1.0);
    (ParagraphLineSpacing::Percent(percent / 100.0), 1.0)
  }

  fn column_width(self, frame: TextFrame) -> f32 {
    if self.column_count <= 1 {
      frame.width_pt
    } else {
      let total_spacing = self.column_spacing_pt * (self.column_count - 1) as f32;
      ((frame.width_pt - total_spacing) / self.column_count as f32).max(0.0)
    }
  }
}

fn rotated_text_area_center(frame: TextFrame, rotation_deg: f32) -> Option<(f32, f32)> {
  (rotation_deg.abs() > f32::EPSILON).then_some((
    frame.x_pt + frame.width_pt / 2.0,
    frame.y_pt + frame.height_pt / 2.0,
  ))
}

fn shape_text_rectangle(shape: &Shape, offset: DisplayOffset) -> TextFrame {
  // PowerPoint evaluates DrawingML guides (including the short side "ss")
  // in the scaled shape, before rotation. An OfficeArt rectangle is already
  // resolved in child coordinates, so scale its edges instead.
  let [sx, _, _, sy, _, _] = offset.0.as_coeffs();
  let width = shape.size.cx as f64 * sx;
  let height = shape.size.cy as f64 * sy;
  let rectangle = shape
    .legacy_text_rectangle
    .map(|rect| Affine::scale_non_uniform(sx, sy).transform_rect_bbox(rect))
    .or_else(|| match shape.custom_shape_properties.geometry.as_ref() {
      Some(CustomShapeGeometry::Custom(geometry)) => {
        custom_geometry::text_rectangle(geometry, width, height)
      }
      Some(CustomShapeGeometry::Preset(preset)) => {
        preset_geometry::text_rectangle(preset, width, height)
      }
      None => match &shape.legacy_geometry {
        Some(LegacyGeometry::DiagramPrimitive { preset, .. }) => {
          preset_geometry::text_rectangle(preset, width, height)
        }
        _ => None,
      },
    });
  let shape_left = offset.x_pt(shape.position.x);
  let shape_top = offset.y_pt(shape.position.y);
  let shape_width = offset.width_pt(shape.size.cx);
  let shape_height = offset.height_pt(shape.size.cy);
  let (left, top, text_width, text_height) =
    rectangle.map_or((shape_left, shape_top, shape_width, shape_height), |rect| {
      (
        shape_left + shape_width * (rect.x0 / width) as f32,
        shape_top + shape_height * (rect.y0 / height) as f32,
        shape_width * (rect.width() / width) as f32,
        shape_height * (rect.height() / height) as f32,
      )
    });
  TextFrame {
    x_pt: left,
    y_pt: top,
    width_pt: text_width,
    height_pt: text_height,
  }
}

fn upright_text_rectangle(mut frame: TextFrame, owner: TextFrame, shape: &Shape) -> TextFrame {
  // The text remains upright around the transformed center of its preset
  // rectangle. Near a quarter turn PowerPoint exchanges its layout axes
  // before applying the body insets and the independent writing direction.
  if (45.0..135.0).contains(&shape.rotation.rem_euclid(180.0)) {
    frame = frame.with_swapped_axes();
  }
  let center = frame_transform(owner, shape.rotation as f32, shape.flip_h, shape.flip_v)
    * kurbo::Point::new(
      f64::from(frame.x_pt + frame.width_pt * 0.5),
      f64::from(frame.y_pt + frame.height_pt * 0.5),
    );
  frame.x_pt = center.x as f32 - frame.width_pt * 0.5;
  frame.y_pt = center.y as f32 - frame.height_pt * 0.5;
  frame
}

fn text_body_frame(
  x_pt: f32,
  y_pt: f32,
  width_pt: f32,
  height_pt: f32,
  text_body: &TextBody,
) -> TextFrame {
  text_body_frame_with_distances(
    x_pt,
    y_pt,
    width_pt,
    height_pt,
    text_body,
    TextDistances::default(),
  )
}

fn text_body_frame_with_distances(
  x_pt: f32,
  y_pt: f32,
  width_pt: f32,
  height_pt: f32,
  text_body: &TextBody,
  offsets: TextDistances,
) -> TextFrame {
  inset_text_frame(
    TextFrame {
      x_pt,
      y_pt,
      width_pt,
      height_pt,
    },
    offsets,
    text_body_insets_pt(text_body),
  )
}

fn text_body_insets_pt(text_body: &TextBody) -> [f32; 4] {
  // ECMA-376, Part 1, 20.1.7.1 defines the DrawingML text-body inset
  // defaults as 0.1 in horizontally and 0.05 in vertically. LibreOffice
  // seeds the same values in Shape::setDefaults before applying bodyPr.
  const DEFAULT_HORIZONTAL_INSET_EMU: i64 = 91_440;
  const DEFAULT_VERTICAL_INSET_EMU: i64 = 45_720;
  let body_properties = text_body.body_properties.as_deref();
  [
    body_properties
      .and_then(|properties| properties.left_inset)
      .map(|value| units::emu_to_points(value.to_emu()))
      .unwrap_or_else(|| units::emu_to_points(DEFAULT_HORIZONTAL_INSET_EMU)),
    body_properties
      .and_then(|properties| properties.top_inset)
      .map(|value| units::emu_to_points(value.to_emu()))
      .unwrap_or_else(|| units::emu_to_points(DEFAULT_VERTICAL_INSET_EMU)),
    body_properties
      .and_then(|properties| properties.right_inset)
      .map(|value| units::emu_to_points(value.to_emu()))
      .unwrap_or_else(|| units::emu_to_points(DEFAULT_HORIZONTAL_INSET_EMU)),
    body_properties
      .and_then(|properties| properties.bottom_inset)
      .map(|value| units::emu_to_points(value.to_emu()))
      .unwrap_or_else(|| units::emu_to_points(DEFAULT_VERTICAL_INSET_EMU)),
  ]
}

fn inset_text_frame(outer: TextFrame, offsets: TextDistances, insets: [f32; 4]) -> TextFrame {
  let TextFrame {
    x_pt,
    y_pt,
    width_pt,
    height_pt,
  } = outer;
  // DrawingML insets name physical edges, including in vertical writing.
  let mut distances = [
    offsets.left + insets[0],
    offsets.top + insets[1],
    offsets.right + insets[2],
    offsets.bottom + insets[3],
  ];
  // Even a zero extent keeps the midpoint between its two authored insets.
  for (near, far, extent) in [(0, 2, width_pt), (1, 3, height_pt)] {
    let reserved = distances[near] + distances[far];
    if extent >= 0.0 && reserved >= extent {
      let excess = (reserved - extent) * 0.5;
      distances[near] -= excess;
      distances[far] -= excess;
    }
  }

  TextFrame {
    x_pt: x_pt + distances[0],
    y_pt: y_pt + distances[1],
    width_pt: (width_pt - distances[0] - distances[2]).max(0.0),
    height_pt: (height_pt - distances[1] - distances[3]).max(0.0),
  }
}

#[derive(Clone, Copy)]
struct ParagraphLoweringContext<'a> {
  import: &'a PowerPointImport,
  slide: Option<&'a SlidePersist>,
  options: &'a TextLoweringOptions,
  frame: TextFrame,
  shape_hyperlink_url: Option<&'a str>,
  image_resources: Option<&'a HashMap<String, ImageResource>>,
  page_index: usize,
  paragraph_count: usize,
  center_offset_pt: f32,
  anchored_block: Option<AnchoredTextBlock>,
  anchor_offset_pt: f32,
  block_y_pt: f32,
}

#[derive(Clone, Copy)]
struct AnchoredTextBlock {
  offset_pt: f32,
  width_pt: f32,
}

struct ParagraphLoweringOutput<'a> {
  summary: Option<&'a mut PptxLayoutSummary>,
  cursor: &'a mut TextCursor,
  items: &'a mut Vec<PageItem>,
  text_metrics: &'a mut TextMetrics,
  auto_numbering: &'a mut AutoNumberingState,
  stacked: Option<&'a mut stacked_text::StackedText>,
  word_art: Option<&'a mut WordArtLayout>,
}

fn paragraph_bullet_style(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  options: &TextLoweringOptions,
  runs: &[TextRun],
  inherited_style: &TextStyle,
  paragraph_base_style: &TextStyle,
  bullet: &BulletDisplay,
) -> TextStyle {
  let bullet_font = bullet
    .font
    .as_deref()
    .filter(|_| bullet.auto_number.is_none());
  // A generated marker resolves its family's empty theme slots before it
  // enters shaping. Ordinary shape text keeps those slots for its separate
  // East Asian symbol fallback.
  let marker_options = TextLoweringOptions {
    font_mode: if bullet.auto_number.is_some() {
      common::PowerPointFontMode::AutomaticNumber
    } else {
      common::PowerPointFontMode::Default
    },
    ..*options
  };
  let mut bullet_style = runs
    .iter()
    .find(|run| {
      matches!(
        run.kind,
        TextRunKind::Run | TextRunKind::Field | TextRunKind::Math
      ) && (!run.text.is_empty() || presentation_field_may_generate_text(import, run))
    })
    .map(|run| {
      // buClrTx uses the run formatting before the hyperlink style.
      // Explicit run fills still participate in the bullet paint.
      let mut bullet_run = run.clone();
      if let Some(properties) = bullet_run.run_properties.as_mut() {
        properties.hyperlink_on_click = None;
        properties.hyperlink_on_mouse_over = None;
      }
      styled_text_run(import, slide, inherited_style, &marker_options, &bullet_run)
    })
    .unwrap_or_else(|| {
      let mut style = paragraph_base_style.clone();
      style.powerpoint_font_mode = marker_options.font_mode;
      resolve_powerpoint_run_font_slots(&mut style, import, slide, inherited_style);
      style
    });
  // Character bullets use the regular face and its natural advance.
  // Automatic numbers retain the first character's weight and slant.
  if bullet.is_character() {
    bullet_style.bold = false;
    bullet_style.italic = false;
    bullet_style.character_spacing_pt = 0.0;
  }
  bullet_style.underline = false;
  if let Some(font) = bullet_font {
    let family = resolve_theme_font(import, font);
    bullet_style.font_family = Some(Arc::from(
      import.shape_font_substitute(family).unwrap_or(family),
    ));
    // A private-use character with an explicit bullet face selects the
    // symbol slot just like a:sym. Retain the presentation's fallback
    // face when the requested symbol font is unavailable.
    if bullet.is_character()
      && bullet
        .label
        .as_deref()
        .is_some_and(|text| text.contains(is_drawingml_symbol_char))
    {
      bullet_style
        .symbol_font_family
        .clone_from(&bullet_style.font_family);
    }
  }
  if let Some(paint) = bullet
    .color
    .as_ref()
    .and_then(|color| display_text_paint(import, slide, color))
  {
    bullet_style.clear_searchable_glyph_fill();
    bullet_style.color = paint.color;
    bullet_style.opacity = paint.opacity;
  }
  // The marker inherits the first character's paint. PowerPoint
  // emits gradient, patterned and stroked markers as paths, including
  // automatic numbers. A buClr override can restore ordinary text.
  if let Some(options) = &mut bullet_style.pdf_glyph_outline_options
    && (matches!(
      options.fill,
      Some(common::Fill::Gradient(_) | common::Fill::Pattern(_) | common::Fill::None)
    ) || (bullet_style.outline_width_pt > f32::EPSILON && bullet_style.outline_color.is_some()))
  {
    Arc::make_mut(options).semantic_text_overlay = false;
  }
  bullet_style.drawingml_character_bullet = bullet.is_character();
  apply_character_bullet_size(&mut bullet_style, bullet.size);
  bullet_style.office_text_array = true;
  bullet_style
}

fn lower_paragraph(
  context: ParagraphLoweringContext<'_>,
  paragraph: &TextParagraph,
  paragraph_index: usize,
  prepared: PreparedParagraph<'_>,
  output: ParagraphLoweringOutput<'_>,
) -> bool {
  let [space_before, space_after] = prepared.edge_spacing(
    paragraph_index,
    context.paragraph_count,
    context.options,
    output.text_metrics,
  );
  let ParagraphLoweringOutput {
    summary,
    cursor,
    items,
    text_metrics,
    auto_numbering,
    mut stacked,
    mut word_art,
  } = output;
  let PreparedParagraph {
    paragraph_style,
    inherited_style,
    paragraph_base_style,
    mut bullet,
    mut character_bullet,
    line_boxes,
    text_segments,
  } = prepared;
  let column_width = context.options.column_width(context.frame);
  let alignment_width = context
    .anchored_block
    .map_or(column_width, |block| block.width_pt);
  if let Some(spacing) = space_before {
    cursor.y_pt += spacing;
    advance_text_column_if_needed(cursor, context.frame, *context.options, 0.0);
  }
  auto_numbering.resolve(paragraph, &mut bullet);
  record_bullet_paragraph(
    summary,
    context.page_index,
    paragraph_index,
    paragraph,
    &paragraph_style,
    &bullet,
  );
  for (segment_index, segment) in text_segments.iter().enumerate() {
    let segment_start = segment.start;
    let segment_end = segment.end;
    let text_lines = &segment.lines;
    let alignment = if context.options.anchor_center && !context.options.centers_text_block() {
      a::TextAlignmentTypeValues::Center
    } else {
      paragraph_style.alignment
    };

    for (line_index, text_line) in text_lines.iter().enumerate() {
      let first_line = segment_index == 0 && line_index == 0;
      let line_box = line_boxes.for_line(first_line, text_line.after_hard_break);
      let line_item_start = items.len();
      let math_alignment = math_line_alignment(text_line);
      let alignment = math_alignment.unwrap_or(alignment);
      let available_width_pt = paragraph_style.available_width(
        alignment_width,
        line_box.leading_pt
          + if first_line && paragraph_style.right_to_left {
            line_boxes.first_bullet_advance_pt
          } else {
            0.0
          },
      );
      let line_adjustment = if stacked.is_some() {
        ParagraphLineAdjustment::None
      } else {
        paragraph_line_adjustment(
          alignment,
          line_index + 1 == text_lines.len(),
          paragraph_style.right_to_left,
          text_line,
          available_width_pt,
        )
      };
      let alignment = if paragraph_style.right_to_left
        && matches!(
          alignment,
          a::TextAlignmentTypeValues::Justified | a::TextAlignmentTypeValues::JustifiedLow
        )
        && matches!(line_adjustment, ParagraphLineAdjustment::None)
      {
        a::TextAlignmentTypeValues::Right
      } else {
        alignment
      };
      let mut remaining_gaps = match line_adjustment {
        ParagraphLineAdjustment::Grapheme { count, .. }
        | ParagraphLineAdjustment::Word { count, .. } => count,
        ParagraphLineAdjustment::None => 0,
      };
      let base_line_style = text_line
        .empty_style
        .as_deref()
        .unwrap_or(&paragraph_base_style);
      let max_line_height = text_line_height(
        text_line,
        &paragraph_style,
        &paragraph_base_style,
        context.options,
        text_metrics,
      );
      if !cursor.place_line(
        context.frame,
        *context.options,
        max_line_height,
        paragraph_index == 0 && first_line,
      ) {
        return true;
      }
      let logical_column_index = cursor
        .column_index
        .min(context.options.column_count.saturating_sub(1));
      let visual_column_index = if context.options.right_to_left_columns {
        context.options.column_count - logical_column_index - 1
      } else {
        logical_column_index
      };
      cursor.x_pt = context.frame.x_pt
        + visual_column_index as f32 * (column_width + context.options.column_spacing_pt)
        + context.anchored_block.map_or(0.0, |block| block.offset_pt);
      let margins = if paragraph_style.right_to_left {
        [paragraph_style.right_margin_pt, line_box.leading_pt]
      } else {
        [line_box.leading_pt, paragraph_style.right_margin_pt]
      };
      let authored_line_end = text_lines
        .get(line_index + 1)
        .is_none_or(|next| next.after_hard_break);
      let [left_edge_space, mut right_edge_space] =
        if authored_line_end && (!paragraph_style.right_to_left || !context.options.word_wrap) {
          use a::TextAlignmentTypeValues::{Center, Left, Right};
          let mut edges = text_line.detached_trailing_spaces_pt;
          if matches!(alignment, Left | Center)
            && let Some(run) = text_line.runs.first()
            && run
              .style
              .resolved_bidi_level
              .is_some_and(|level| level % 2 == 1)
          {
            edges[0] += text_line_trailing_space_width(run, text_metrics);
          }
          if !context.options.word_wrap
            && !paragraph_style.right_to_left
            && matches!(alignment, Center | Right)
          {
            edges[1] += text_line_ltr_tail_width(text_line, text_metrics);
          }
          match alignment {
            Left => [edges[0], 0.0],
            Center => edges,
            Right => [0.0, edges[1]],
            _ => [0.0; 2],
          }
        } else {
          [0.0; 2]
        };
      // A Western first line in an RTL paragraph retains the blank after
      // its text at an authored ending or before a bullet on the right.
      // At a soft wrap this also controls the marker's advance.
      let rtl_first_line_tail = if first_line
        && paragraph_style.right_to_left
        && context.options.word_wrap
        && matches!(line_adjustment, ParagraphLineAdjustment::None)
        && (authored_line_end || bullet.label.is_some())
        && text_line.runs.iter().all(|run| {
          run.text.is_empty() || run.style.resolved_bidi_level.is_none_or(|level| level == 0)
        }) {
        text_line_ltr_tail_width(text_line, text_metrics)
      } else {
        0.0
      };
      if matches!(
        alignment,
        a::TextAlignmentTypeValues::Center | a::TextAlignmentTypeValues::Right
      ) {
        right_edge_space += rtl_first_line_tail;
      }
      let mut run_x = cursor.x_pt
        + paragraph_alignment_offset(
          alignment_width,
          margins,
          text_line.width_pt + left_edge_space + right_edge_space,
          context.center_offset_pt,
          context.options.diagram_font_cell,
          alignment,
          context.options.word_wrap,
        )
        + left_edge_space;
      // Native m:jc centers only the available slack. An oversized equation
      // starts at the host's left edge even when bodyPr disables wrapping.
      if math_alignment.is_some()
        && !text_line
          .runs
          .iter()
          .any(|run| run.math.as_ref().is_some_and(|math| math.wrapped))
      {
        run_x = run_x.max(cursor.x_pt + units::quantize_points_to_office_print_grid(margins[0]));
      }
      // A soft break also terminates a line. Its typeface contributes
      // descent at the preceding run's size, even for a smaller break.
      // A final symbol without an explicit mark retains the Latin face
      // of its run at the insertion point.
      let end_properties = if line_index + 1 != text_lines.len() {
        None
      } else if let Some(line_break) = paragraph.runs.get(segment.end) {
        line_break.run_properties.as_deref().map(RunCommon::from)
      } else {
        paragraph
          .end_paragraph_run_properties
          .as_deref()
          .map(RunCommon::from)
          .or_else(|| {
            text_line
              .runs
              .last()
              // A font slot selected by the last glyph does not also
              // select the insertion mark's face. Its Latin slot can
              // contribute a larger descent to the compatible line.
              .filter(|last| {
                last.style.explicit_symbol_character
                  || (last.style.east_asia_font_family.is_some()
                    && !last.text.is_empty()
                    && last.text.chars().all(east_asian_line_break_script))
              })
              .and_then(|last| last.run.run_properties.as_deref())
              .map(RunCommon::from)
          })
      };
      let paragraph_mark = end_properties
        .filter(|_| context.options.compatible_line_spacing)
        .and_then(|properties| {
          paragraph_mark_style(
            context.import,
            context.slide,
            properties,
            &inherited_style,
            text_line,
          )
        });
      let bottom_descent =
        paragraph_style.bottom_alignment_descent(text_line, context.options, text_metrics);
      let common_baseline_offset = paragraph_style.common_baseline_offset(
        context,
        paragraph_mark.as_ref(),
        text_line,
        max_line_height,
        bottom_descent.is_some(),
        text_metrics,
      );

      let text_y = cursor.y_pt + context.anchor_offset_pt;
      let line_y = if context.options.vertical == Some(a::TextVerticalValues::MongolianVertical) {
        // The glyph direction stays top-down while successive columns move right.
        context.frame.y_pt + context.frame.height_pt
          - (text_y - context.frame.y_pt)
          - max_line_height
      } else {
        text_y
      };

      if first_line && let Some(label) = bullet.label.as_deref() {
        // PowerPoint includes the marker in the first character's click
        // target, but keeps its color independent of the link appearance.
        let bullet_url = paragraph
          .runs
          .first()
          .and_then(|run| run.hyperlink_url.as_deref())
          .or(context.shape_hyperlink_url);
        // RTL markers follow the right edge after the word gaps expand.
        let marker_line_width_pt = if matches!(line_adjustment, ParagraphLineAdjustment::None) {
          text_line.width_pt + rtl_first_line_tail
        } else {
          available_width_pt
        };
        // Office uses the first text run's font for automatic numbering.
        // buFont selects character bullets (ECMA-376 §21.1.2.4.6); applying
        // it to numbers can also turn their letters into symbol selectors.
        let bullet_font = bullet
          .font
          .as_deref()
          .filter(|_| bullet.auto_number.is_none());
        let label = shared_symbol::font_symbol_transport_text(bullet_font, label);
        // DrawingML's follow-text bullet properties use the first character
        // in the paragraph. `line_run.style` already includes inheritance and
        // auto-fit scaling, so it is also the correct base for explicit bullet
        // font/color/size overrides.
        let (mut bullet_style, measured_width) = match character_bullet.take() {
          Some((style, width)) => (style, Some(width)),
          None => (
            paragraph_bullet_style(
              context.import,
              context.slide,
              context.options,
              &paragraph.runs[segment_start..segment_end],
              &inherited_style,
              &paragraph_base_style,
              &bullet,
            ),
            None,
          ),
        };
        let bullet_line_height =
          paragraph_style.line_height(&bullet_style, context.options, text_metrics);
        // The bullet is positioned relative to the paragraph baseline, but
        // its buSzPct/buSzPts size does not participate in the line's text
        // height. PowerPoint keeps the line spacing based on the paragraph
        // runs even when the bullet is 120% or 130% of the text size.
        let text_baseline_offset = common_baseline_offset.unwrap_or_else(|| {
          paragraph_style.baseline_offset(
            base_line_style,
            max_line_height,
            text_metrics,
            context.options,
          )
        });
        let bullet_baseline_offset =
          raw_baseline_offset(&bullet_style, bullet_line_height, text_metrics);
        let bullet_y_pt = line_y + text_baseline_offset - bullet_baseline_offset;
        if let Some((width, height)) = bullet.graphic_size_pt() {
          let leading = line_box.leading_pt;
          // The image uses the authored margin even when the text uses the
          // printer-rounded margin. Recover the marker from the fitted text
          // origin so centered lists and RTL lists keep their alignment.
          let subpixel = leading - units::quantize_points_to_office_print_grid(leading);
          let rtl = paragraph_style.right_to_left;
          let marker_leading = paragraph_style.bullet_leading_pt();
          let origin = if rtl && alignment == a::TextAlignmentTypeValues::Right {
            cursor.x_pt + alignment_width - marker_leading - width
          } else {
            paragraph_bullet_x(
              run_x + if rtl { -subpixel } else { subpixel },
              marker_line_width_pt,
              marker_leading - leading,
              width,
              rtl,
            )
          };
          // Compatible spacing aligns a picture bullet to the painted text
          // baseline. A line with only the picture uses the line's ink box.
          let aligns_to_baseline = context.options.compatible_line_spacing
            && text_line.runs.iter().any(|run| {
              run.math.is_some() || (run.kind == TextLineRunKind::Text && !run.text.is_empty())
            });
          let (origin, y, width, height) = if aligns_to_baseline && height >= 1.0 {
            // The marker's nominal advances still belong to line fitting.
            // Paint its bitmap centered in the scaled bullet font's Windows
            // cell. The actual baseline belongs to the unscaled text.
            let design_height = height.floor();
            let paint_width = units::quantize_points_to_office_print_grid(
              (design_height * width / height).round().max(1.0),
            );
            let paint_height = units::quantize_points_to_office_print_grid(height);
            let overhang = picture_bullet_overhang(&bullet_style, paint_height, text_metrics);
            let origin = if !rtl && alignment == a::TextAlignmentTypeValues::Left {
              cursor.x_pt
                + powerpoint_printer_edge(origin - cursor.x_pt, |dots| (dots + 1.0e-3).floor())
            } else {
              origin
            };
            (
              origin,
              line_y + text_baseline_offset + overhang - paint_height,
              paint_width,
              paint_height,
            )
          } else {
            let bullet_text_height = text_metrics.vertical_metrics(&bullet_style).ink_height_pt();
            (
              origin,
              picture_bullet_y_pt(bullet_y_pt, bullet_line_height, bullet_text_height, height),
              width,
              height,
            )
          };
          if let Some(graphic) = bullet_graphic_item(
            &bullet,
            context.image_resources,
            (origin, y),
            (width, height),
            bullet_url,
          ) {
            items.push(PageItem::Image(graphic));
          }
        } else {
          let bullet_width_pt = measured_width
            .unwrap_or_else(|| text_metrics.measure_text(label.as_ref(), &bullet_style));
          if paragraph_style.right_to_left {
            bullet_style.resolved_bidi_level = Some(1);
          }
          let rtl = paragraph_style.right_to_left;
          let bullet_indent = if bullet.is_character() {
            let gap = paragraph_style.indent_pt.abs();
            if !rtl && alignment == a::TextAlignmentTypeValues::Left {
              let text_leading = line_box.leading_pt;
              // Both origins occupy their own printer dot.
              powerpoint_printer_edge(text_leading - gap, f64::round)
                - powerpoint_printer_edge(text_leading, f64::round)
            } else {
              -gap
            }
          } else {
            paragraph_style.indent_pt
          };
          let reserve = if bullet.is_character() {
            line_boxes.first_bullet_advance_pt
          } else if rtl {
            0.0
          } else {
            (bullet_indent + bullet_width_pt).max(0.0)
          };
          let advance = if rtl { -reserve } else { reserve };
          let bullet_offset = match alignment {
            a::TextAlignmentTypeValues::Center => advance / 2.0,
            a::TextAlignmentTypeValues::Right if !rtl => advance,
            _ if rtl && alignment != a::TextAlignmentTypeValues::Right => advance,
            _ => 0.0,
          };
          run_x -= bullet_offset;
          let label = if bullet.is_character() {
            shared_symbol::powerpoint_symbol_bullet_paint(
              bullet_style.font_family.as_deref(),
              label,
            )
          } else {
            label
          };
          push_text_item(
            items,
            TextItemPlacement {
              x_pt: paragraph_bullet_x(
                run_x,
                marker_line_width_pt,
                bullet_indent,
                bullet_width_pt,
                paragraph_style.right_to_left,
              ),
              y_pt: bullet_y_pt,
              line_height_pt: bullet_line_height,
              rotation_center_pt: context.options.rotation_center_pt,
              paragraph_bidi: paragraph_style.right_to_left,
            },
            label.into_owned(),
            bullet_style,
            bullet_url.map(ToString::to_string),
          );
          // The minimum gap is the width of the bullet glyph itself.
          run_x += advance;
        }
      }

      let line_text_left = run_x;
      for (run_index, line_run) in text_line.runs.iter().enumerate() {
        let style = &line_run.style;
        let run_line_height =
          line_run_height(line_run, &paragraph_style, context.options, text_metrics);
        // SmartArt compresses the line advance, but the underline still
        // occupies the natural font's descent. Give the writer that cell
        // without enlarging the block measured by the fitting pass.
        let paint_height = if context.options.diagram_font_cell
          && style.underline
          && !context.options.use_nominal_font_size
        {
          run_line_height.max(text_metrics.line_vertical_metrics(style).line_height_pt())
        } else {
          run_line_height
        };
        // The PDF writer uses the realized run's metrics for complex text.
        // Subtract the same offset here so script-specific digits share the
        // baseline selected for the paragraph, including mixed-font lines.
        let raw_baseline_offset = if style.powerpoint_arabic_digits {
          pptx_run_baseline_offset(&line_run.text, style, paint_height, text_metrics)
        } else {
          raw_baseline_offset(style, paint_height, text_metrics)
        };
        let baseline_offset = if let Some(baseline) = common_baseline_offset {
          let adjustment = bottom_descent
            .and_then(|descent| {
              let run_descent = compatible_font_descent(style, run_line_height, text_metrics)?;
              // Bottom-aligned runs use half the difference in the font
              // descents. The compatible line and the script shift each
              // resolve on the printer grid.
              let padding =
                powerpoint_printer_edge((descent - run_descent).max(0.0) / 2.0, f64::ceil);
              let shift = powerpoint_printer_edge(style.baseline_shift_pt, |dots| {
                (dots + 0.5 + 1.0e-5).floor()
              });
              Some(padding - shift)
            })
            .unwrap_or(-style.baseline_shift_pt);
          baseline + adjustment
        } else {
          paragraph_style.baseline_offset(style, run_line_height, text_metrics, context.options)
        };
        // SmartArt anchors the block in design units, then realizes each
        // cumulative baseline from that origin on the 600 dpi printer.
        let baseline = if context.options.diagram_font_cell
          && matches!(
            context.options.vertical,
            None | Some(a::TextVerticalValues::Horizontal)
          ) {
          let origin = context.block_y_pt;
          origin
            + units::quantize_points_to_office_print_grid(diagram_text_step(
              line_y - origin + baseline_offset,
            ))
        } else {
          line_y + baseline_offset
        };
        let run_y_pt = baseline - raw_baseline_offset;
        if let Some(math) = &line_run.math {
          push_office_math_item(
            items,
            math,
            run_x,
            line_y + common_baseline_offset.unwrap_or(math.ascent_pt),
            context.options,
            line_run
              .run
              .hyperlink_url
              .as_deref()
              .or(context.shape_hyperlink_url),
          );
          run_x += line_run.width_pt;
          continue;
        }
        if line_run.kind == TextLineRunKind::Text
          && !line_run.text.is_empty()
          && line_run.run.kind == TextRunKind::Math
        {
          push_math_ole_preview_item(items, run_x, run_y_pt, line_run.width_pt, run_line_height);
        }
        let adjusted_run_right = if line_run.kind == TextLineRunKind::Text
          && !line_run.text.is_empty()
        {
          let hyperlink_url = line_run
            .run
            .hyperlink_url
            .clone()
            .or_else(|| context.shape_hyperlink_url.map(ToString::to_string));
          let placement = TextItemPlacement {
            x_pt: run_x,
            y_pt: run_y_pt,
            line_height_pt: paint_height,
            rotation_center_pt: context.options.rotation_center_pt,
            paragraph_bidi: paragraph_style.right_to_left,
          };
          let adjustment = match line_adjustment {
            ParagraphLineAdjustment::Word { first_run, .. } if run_index < first_run => {
              ParagraphLineAdjustment::None
            }
            adjustment => adjustment,
          };
          match adjustment {
            ParagraphLineAdjustment::None => {
              let mut placement = placement;
              let mut paint_text = Cow::Borrowed(line_run.text.as_str());
              if line_run.trailing_spaces > 0 {
                paint_text
                  .to_mut()
                  .extend(std::iter::repeat_n(' ', line_run.trailing_spaces));
                if style
                  .resolved_bidi_level
                  .is_some_and(|level| level % 2 == 1)
                {
                  // A logical line-ending space is painted before the
                  // visible RTL glyphs. Its advance belongs outside the
                  // measured line, so it must stay left of the run origin.
                  let paint_width = text_metrics.measure_text(&paint_text, style);
                  placement.x_pt -= (paint_width - line_run.width_pt).max(0.0);
                }
              }
              if line_run.trailing_spaces > 0 && (style.underline || style.strikethrough) {
                // A wrapped RTL SmartArt separator is outside the measured
                // line, but still belongs to the leading decoration band.
                let mut decorated = style.clone();
                let hanging =
                  context.options.diagram_font_cell && !authored_line_end && placement.x_pt < run_x;
                if !hanging {
                  decorated.decoration_end = Some(common::TextDecorationEnd::UnderlineAndStrike(
                    line_run.text.len(),
                  ));
                }
                push_text_item(
                  items,
                  placement,
                  paint_text.into_owned(),
                  decorated,
                  hyperlink_url,
                );
              } else {
                push_printer_text_portions(items, placement, &paint_text, style, hyperlink_url);
              }
              None
            }
            ParagraphLineAdjustment::Word {
              extra_per_space, ..
            } => Some(push_word_spaced_text_items(
              items,
              placement,
              &line_run.text,
              style,
              hyperlink_url,
              LineGapDistribution {
                extra_per_gap: extra_per_space,
                remaining: &mut remaining_gaps,
              },
              text_metrics,
            )),
            ParagraphLineAdjustment::Grapheme { extra_per_gap, .. } => {
              Some(push_grapheme_distributed_text_items(
                items,
                placement,
                &line_run.text,
                style,
                hyperlink_url,
                LineGapDistribution {
                  extra_per_gap,
                  remaining: &mut remaining_gaps,
                },
                text_metrics,
              ))
            }
          }
        } else {
          None
        };
        run_x = adjusted_run_right.unwrap_or(run_x + line_run.width_pt);
      }

      if let Some(flow) = stacked.as_deref_mut() {
        flow.collect_line(
          items.drain(line_item_start..),
          context.frame,
          &paragraph_style,
          base_line_style,
          text_metrics,
        );
      } else {
        if matches!(
          context.options.vertical,
          Some(a::TextVerticalValues::EastAsianVetical | a::TextVerticalValues::MongolianVertical)
        ) {
          mixed_vertical_text::place_line(
            items,
            line_item_start,
            line_y,
            max_line_height,
            text_metrics,
          );
        }
        bind_character_linear_gradients(
          &mut items[line_item_start..],
          common_rect(
            line_text_left,
            line_y,
            run_x - line_text_left,
            max_line_height,
          ),
        );
        assign_drawingml_text_effect_line_anchor(
          &mut items[line_item_start..],
          text_metrics,
          context.options.compatible_line_spacing,
          paragraph_mark.as_ref(),
        );
      }
      if let Some(word_art) = word_art.as_deref_mut() {
        let mut trailing_edge = None;
        if context.options.preserve_warp_trailing_spaces {
          let tail = text_line_ltr_tail_width(text_line, text_metrics);
          let ends_with_blank = text_line
            .runs
            .iter()
            .rev()
            .find_map(|run| run.text.chars().next_back())
            .is_some_and(char::is_whitespace);
          if tail > 0.0 || ends_with_blank {
            let end = run_x + tail;
            trailing_edge = Some(end);
            word_art.trailing_edge = Some(
              word_art
                .trailing_edge
                .map_or(end, |earlier| earlier.max(end)),
            );
          }
        }
        if let Some(lines) = &mut word_art.lines {
          let first = word_art.first_item;
          lines.push(TextWarpLine {
            items: (line_item_start - first)..(items.len() - first),
            bounds: common_rect(line_text_left, line_y, text_line.width_pt, max_line_height),
            alignment,
            trailing_edge,
          });
        }
      }
      cursor.y_pt += max_line_height;
      advance_text_column_if_needed(cursor, context.frame, *context.options, 0.0);
    }
  }
  if let Some(spacing) = space_after {
    cursor.y_pt += spacing;
    advance_text_column_if_needed(cursor, context.frame, *context.options, 0.0);
  }
  false
}

#[derive(Clone, Copy)]
struct ParagraphLineBox {
  leading_pt: f32,
  wrap_width_pt: f32,
}

#[derive(Clone, Copy)]
struct ParagraphLineBoxes {
  first: ParagraphLineBox,
  following: ParagraphLineBox,
  first_bullet_advance_pt: f32,
}

impl ParagraphLineBoxes {
  fn for_line(self, first: bool, after_hard_break: bool) -> ParagraphLineBox {
    let mut slot = if first || after_hard_break {
      self.first
    } else {
      self.following
    };
    if first {
      slot.wrap_width_pt = (slot.wrap_width_pt - self.first_bullet_advance_pt).max(0.0);
    }
    slot
  }
}

#[derive(Clone, Copy)]
struct TextLineLayoutContext<'a> {
  import: &'a PowerPointImport,
  slide: Option<&'a SlidePersist>,
  base_style: &'a TextStyle,
  options: &'a TextLoweringOptions,
  line_boxes: ParagraphLineBoxes,
  slide_number: i32,
  east_asian_line_break: bool,
  latin_line_break: bool,
  default_tab_size_pt: f32,
  tab_stops: &'a [ParagraphTabStop],
  hanging_punctuation: bool,
  paragraph_right_to_left: bool,
}

struct TextLineSegment<'a> {
  start: usize,
  end: usize,
  lines: Vec<TextLine<'a>>,
}

#[derive(Clone, Copy)]
struct ParagraphEdgeSpacingSizes {
  first_pt: f32,
  last_pt: f32,
}

fn layout_paragraph_text_segments<'a>(
  mut context: TextLineLayoutContext<'_>,
  paragraph: &'a TextParagraph,
  text_metrics: &mut TextMetrics,
) -> Vec<TextLineSegment<'a>> {
  let mut segments = Vec::new();
  let mut start = 0usize;
  loop {
    let end = paragraph.runs[start..]
      .iter()
      .position(|run| run.kind == TextRunKind::Break)
      .map(|offset| start + offset)
      .unwrap_or(paragraph.runs.len());
    let mut lines = layout_text_lines(context, &paragraph.runs[start..end], text_metrics);
    if let [line] = lines.as_mut_slice()
      && line.runs.is_empty()
    {
      line.empty_style = empty_segment_style(context, paragraph, start, end).map(Box::new);
    }
    if context.options.compatible_line_spacing
      && !context.options.diagram_font_cell
      && let Some((last, wrapped)) = lines.split_last_mut()
    {
      // Compatible lines size scripts at their reduced em. An unshifted
      // break or paragraph mark retains the preceding run's nominal cell.
      // The mark's own authored size is used only on an empty line.
      let mark_baseline = if let Some(line_break) = paragraph.runs.get(end) {
        Some(
          line_break
            .run_properties
            .as_ref()
            .and_then(|properties| properties.baseline),
        )
      } else {
        paragraph
          .end_paragraph_run_properties
          .as_deref()
          .map(|properties| properties.baseline)
      };
      let unshifted_mark = mark_baseline
        .is_some_and(|baseline| baseline.is_none_or(|value| value.as_drawingml_percent() == 0));
      let reduced_runs = last.runs.len().saturating_sub(usize::from(unshifted_mark));
      for run in wrapped
        .iter_mut()
        .flat_map(|line| &mut line.runs)
        .chain(&mut last.runs[..reduced_runs])
      {
        if run.math.is_none() {
          run.style.automatic_escapement_font_size_pt = None;
        }
      }
    }
    segments.push(TextLineSegment { start, end, lines });
    if end == paragraph.runs.len() {
      break;
    }
    start = end + 1;
    context.line_boxes.first = context.line_boxes.following;
    context.line_boxes.first_bullet_advance_pt = 0.0;
  }
  segments
}

fn empty_segment_style(
  context: TextLineLayoutContext<'_>,
  paragraph: &TextParagraph,
  start: usize,
  end: usize,
) -> Option<TextStyle> {
  // PowerPoint measures a blank line from the soft break that ends it.
  // Beyond the final break, endParaRPr replaces the break's style when
  // present. Resolve both against the inherited paragraph defaults.
  if end == paragraph.runs.len()
    && start > 0
    && let Some(mark) = paragraph.end_paragraph_run_properties.as_deref()
  {
    let mut style = context.base_style.clone();
    style.powerpoint_font_mode = context.options.font_mode;
    apply_run_common(
      context.import,
      context.slide,
      None,
      RunCommon::from(mark),
      &mut style,
    );
    return Some(fit_run_style(
      style,
      context.import,
      context.slide,
      context.options,
      context.base_style,
    ));
  }
  let line_break = paragraph.runs.get(end).or_else(|| {
    start
      .checked_sub(1)
      .and_then(|previous| paragraph.runs.get(previous))
  })?;
  line_break.run_properties.as_ref()?;
  Some(styled_text_run(
    context.import,
    context.slide,
    context.base_style,
    context.options,
    line_break,
  ))
}

fn paragraph_edge_spacing_sizes(
  segments: &[TextLineSegment<'_>],
  fallback: &TextStyle,
  options: &TextLoweringOptions,
  metrics: &mut TextMetrics,
) -> ParagraphEdgeSpacingSizes {
  // The diagram formatter resolves spcBef/spcAft against the natural
  // font cell, independently of the percentage used for line advance.
  let mut size = |style: &TextStyle| {
    if options.diagram_font_cell {
      DiagramFontCell::new(style, metrics).height
    } else if options.compatible_line_spacing {
      // Percentage paragraph gaps use the same nominal cell as line spacing,
      // before the visible font is rounded on the 600-DPI printer.
      powerpoint_compatible_cell_font_size(style)
    } else {
      style
        .automatic_escapement_font_size_pt
        .unwrap_or(style.font_size_pt)
    }
  };
  let fallback_pt = size(fallback);
  let mut line_size = |line: &TextLine<'_>| {
    line
      .runs
      .iter()
      .map(|run| size(&run.style))
      .reduce(f32::max)
      .unwrap_or_else(|| line.empty_style.as_deref().map_or(fallback_pt, &mut size))
  };
  let first_pt = segments
    .first()
    .and_then(|s| s.lines.first())
    .map(&mut line_size)
    .unwrap_or(fallback_pt);
  let last_pt = segments
    .last()
    .and_then(|s| s.lines.last())
    .map(line_size)
    .unwrap_or(fallback_pt);
  ParagraphEdgeSpacingSizes { first_pt, last_pt }
}

fn layout_text_lines<'a>(
  mut context: TextLineLayoutContext<'_>,
  runs: &'a [TextRun],
  text_metrics: &mut TextMetrics,
) -> Vec<TextLine<'a>> {
  let mut prepared_runs = Vec::new();
  for run in runs.iter().filter(|run| {
    matches!(
      run.kind,
      TextRunKind::Run | TextRunKind::Field | TextRunKind::Math
    ) && (!run.text.is_empty() || presentation_field_may_generate_text(context.import, run))
  }) {
    let style = styled_text_run(
      context.import,
      context.slide,
      context.base_style,
      context.options,
      run,
    );
    let field_text = presentation_field_text(
      run,
      context.slide_number,
      context.import.field_update_datetime,
      context.import.field_format_locale.as_deref(),
      style.language.as_deref(),
    );
    let text = if style.uppercase {
      Cow::Owned(field_text.to_uppercase())
    } else {
      field_text
    };
    prepare_font_runs(&mut prepared_runs, run, text, style, text_metrics);
  }
  if prepared_runs.is_empty() {
    return vec![TextLine::default()];
  }
  let has_east_asian_text = prepared_runs
    .iter()
    .any(|run| run.text.chars().any(east_asian_line_break_script));
  // PowerPoint applies East Asian punctuation rules to Latin text with
  // an East Asian altLang in body placeholders as well as table cells.
  context.hanging_punctuation &= has_east_asian_text
    || runs
      .iter()
      .filter_map(|run| {
        run
          .run_properties
          .as_deref()?
          .alternative_language
          .as_deref()
      })
      .any(|language| {
        matches!(
          crate::localization::drawingml_theme_script(language).as_deref(),
          Some("Hans" | "Hant" | "Jpan" | "Hang")
        )
      });

  // Tabs carry explicit stop geometry and inline math has its own width.
  if !context.options.word_wrap
    || prepared_runs
      .iter()
      .any(|run| run.text.contains('\t') || run.run.math_source.is_some())
  {
    return layout_text_lines_legacy(context, &prepared_runs, text_metrics);
  }

  let mut text = String::new();
  for run in &mut prepared_runs {
    let start = text.len();
    text.push_str(&run.text);
    run.range = start..text.len();
  }
  let has_dictionary_or_east_asian_text = has_east_asian_text
    || text.chars().any(|ch| {
      matches!(
        ch.script(),
        Script::Thai | Script::Lao | Script::Khmer | Script::Myanmar
      )
    });
  let latin_text = text.chars().all(|ch| {
    matches!(
      ch.script(),
      Script::Latin | Script::Common | Script::Inherited
    )
  });
  // eaLnBrk=true permits the East Asian word to wrap without inserting a
  // hyphen; false keeps that word intact.
  // Do not invert the East Asian flag here: Parley's normal Unicode break
  // opportunities are the enabled behavior, while the legacy whole-token
  // path preserves a disabled East Asian word.
  // PowerPoint still fits an overlong Latin token to the wrapped text box
  // when latinLnBrk is false (font-scale.pptx). Keep this fallback separate
  // from dictionary/East Asian breaking and preserve grapheme clusters.
  let needs_emergency_breaking = context.latin_line_break
    || (context.east_asian_line_break && has_east_asian_text)
    || (!context.options.fit_whole_words && latin_text);
  if let Some(lines) = character_spacing::wrap_cells(
    &text,
    &prepared_runs,
    context,
    needs_emergency_breaking,
    has_east_asian_text,
    text_metrics,
  ) {
    return lines;
  }
  if context.latin_line_break
    && (latin_text || context.options.fit_whole_words)
    && !has_dictionary_or_east_asian_text
  {
    // latinLnBrk allows the next word to fill the remaining line even when
    // there is an earlier word boundary.
    return wrap_latin_text(&text, &prepared_runs, context, text_metrics);
  }
  let legacy_lines = layout_text_lines_legacy(context, &prepared_runs, text_metrics);
  // A formatting change within a word matters only if a proposed line
  // boundary cuts that word. Other runs in the paragraph can keep their
  // ordinary word breaks, including words containing a slash.
  let joins_word_across_run = legacy_lines.windows(2).any(|pair| {
    let (Some(left), Some(right)) = (pair[0].runs.last(), pair[1].runs.first()) else {
      return false;
    };
    !pair[1].after_hard_break
      && !std::ptr::eq(left.run, right.run)
      && left.trailing_spaces == 0
      && text_spans_join_without_break(
        &left.run.text,
        &right.text,
        pair[0]
          .runs
          .iter()
          .rev()
          .skip(1)
          .map(|run| run.text.as_str()),
      )
  });
  let legacy_overflows = legacy_lines.iter().enumerate().any(|(index, line)| {
    let width = context
      .line_boxes
      .for_line(index == 0, line.after_hard_break)
      .wrap_width_pt
      + 0.01;
    // Compare the logical fit on the master grid. A line that fits with its
    // permitted punctuation overhang can keep the existing break.
    line.width_pt > width
      && text_line_fit_width(line, context.hanging_punctuation, text_metrics) > width
  });
  if latin_text && needs_emergency_breaking && legacy_overflows {
    // Move the oversized word before splitting it at a grapheme boundary.
    // Slashes stay inside the Western word.
    return wrap_latin_text(&text, &prepared_runs, context, text_metrics);
  }
  let needs_span_aware_breaking = (joins_word_across_run
    && (context.east_asian_line_break || !has_east_asian_text))
    || (has_dictionary_or_east_asian_text
      && (context.east_asian_line_break || !has_east_asian_text)
      && legacy_overflows)
    || (needs_emergency_breaking && legacy_overflows);
  if !needs_span_aware_breaking {
    return legacy_lines;
  }
  let spans = prepared_runs
    .iter()
    .map(|run| StyledTextSpan {
      range: run.range.clone(),
      style: &run.style,
    })
    .collect::<Vec<_>>();
  let first_width = context.line_boxes.for_line(true, false).wrap_width_pt;
  let following_width = context.line_boxes.following.wrap_width_pt;
  let overflow = if needs_emergency_breaking {
    parley::style::OverflowWrap::Anywhere
  } else {
    parley::style::OverflowWrap::Normal
  };
  let Some(breaks) = break_text_lines_with_indent(
    &text,
    &spans,
    Some(following_width),
    following_width - first_width,
    overflow,
    text_metrics,
  ) else {
    return legacy_lines;
  };
  if breaks.is_empty() {
    return vec![TextLine::default()];
  }
  let mut line_ranges = Vec::<Range<usize>>::with_capacity(breaks.len());
  let mut previous_break = parley::layout::BreakReason::None;
  for (mut range, reason) in breaks {
    // Only a regular Unicode break admits hanging punctuation. Emergency
    // breaks already position the rest of the word on the next line.
    if context.hanging_punctuation
      && previous_break == parley::layout::BreakReason::Regular
      && let Some(previous) = line_ranges.last_mut()
      && previous.end == range.start
      && !range.is_empty()
    {
      let remaining = text[range.clone()].trim_start_matches(is_hanging_punctuation);
      range.start = range.end - remaining.len();
      previous.end = range.start;
      if range.is_empty() {
        previous_break = reason;
        continue;
      }
    }
    line_ranges.push(range);
    previous_break = reason;
  }
  if needs_emergency_breaking {
    line_ranges = emergency_break_text_ranges(
      &text,
      line_ranges,
      &prepared_runs,
      context.line_boxes,
      context.latin_line_break,
      text_metrics,
    );
  }

  let parley_lines = line_ranges
    .iter()
    .map(|range| text_line_from_range(&text, range.clone(), &prepared_runs, text_metrics))
    .collect::<Vec<_>>();
  if parley_lines.iter().enumerate().any(|(index, line)| {
    let width = context
      .line_boxes
      .for_line(index == 0, line.after_hard_break)
      .wrap_width_pt;
    text_line_fit_width(line, context.hanging_punctuation, text_metrics) > width + 0.01
      && GraphemeClusterSegmenter::new()
        .segment_str(text[line_ranges[index].clone()].trim_end_matches(is_breakable_wrap_space))
        .count()
        != 2
  }) {
    legacy_lines
  } else {
    parley_lines
  }
}

fn wrap_latin_text<'a>(
  text: &str,
  runs: &[PreparedTextRun<'a>],
  context: TextLineLayoutContext<'_>,
  metrics: &mut TextMetrics,
) -> Vec<TextLine<'a>> {
  let mut lines = Vec::new();
  for (range, _) in drawingml_hard_lines(text) {
    let mut boxes = ParagraphLineBoxes {
      first: context.line_boxes.for_line(lines.is_empty(), true),
      first_bullet_advance_pt: 0.0,
      ..context.line_boxes
    };
    if context.latin_line_break {
      lines.extend(
        emergency_break_text_ranges(text, std::iter::once(range), runs, boxes, true, metrics)
          .into_iter()
          .map(|span| text_line_from_range(text, span, runs, metrics)),
      );
      continue;
    }
    let mut line_start = range.start;
    let mut word_start = range.start;
    for word in text_wrap_tokens(&text[range.clone()], None) {
      let end = word_start + word.len();
      let line = text_line_from_range(text, line_start..end, runs, metrics);
      if text_line_fit_width(&line, context.hanging_punctuation, metrics)
        > boxes.first.wrap_width_pt + 0.01
      {
        // Move an intact word before looking for a grapheme break. Run
        // boundaries and slash-separated URL segments can share one word.
        if word_start > line_start {
          lines.push(text_line_from_range(
            text,
            line_start..word_start,
            runs,
            metrics,
          ));
          boxes.first = boxes.following;
        }
        // Moving the word does not change PowerPoint's master-unit
        // advances. Fit each grapheme prefix on the same grid as the word.
        let mut pieces = emergency_break_text_ranges(
          text,
          std::iter::once(word_start..end),
          runs,
          boxes,
          true,
          metrics,
        );
        line_start = pieces.pop().map_or(end, |last| last.start);
        if !pieces.is_empty() {
          boxes.first = boxes.following;
          lines.extend(
            pieces
              .into_iter()
              .map(|span| text_line_from_range(text, span, runs, metrics)),
          );
        }
      }
      word_start = end;
    }
    lines.push(text_line_from_range(
      text,
      line_start..range.end,
      runs,
      metrics,
    ));
  }
  lines
}

fn emergency_break_text_ranges(
  text: &str,
  ranges: impl IntoIterator<Item = Range<usize>>,
  runs: &[PreparedTextRun<'_>],
  line_boxes: ParagraphLineBoxes,
  use_master_advances: bool,
  text_metrics: &mut TextMetrics,
) -> Vec<Range<usize>> {
  let fit_width = |line: &TextLine<'_>, metrics: &mut TextMetrics| {
    if use_master_advances {
      text_line_fit_width(line, false, metrics)
    } else {
      line.width_pt
    }
  };
  let mut output = Vec::new();
  for range in ranges {
    let measured = text_line_from_range(text, range.clone(), runs, text_metrics);
    if fit_width(&measured, text_metrics)
      <= line_boxes.for_line(output.is_empty(), false).wrap_width_pt + 0.01
      || range.is_empty()
    {
      output.push(range);
      continue;
    }
    let Some(line_text) = text.get(range.clone()) else {
      output.push(range);
      continue;
    };
    let mut line_start = range.start;
    let mut previous_end = range.start;
    for relative_end in GraphemeClusterSegmenter::new()
      .segment_str(line_text)
      .skip(1)
    {
      let end = range.start + relative_end;
      let candidate = text_line_from_range(text, line_start..end, runs, text_metrics);
      if fit_width(&candidate, text_metrics)
        > line_boxes.for_line(output.is_empty(), false).wrap_width_pt + 0.01
        && previous_end > line_start
        && !text[previous_end..end].chars().all(is_breakable_wrap_space)
      {
        output.push(line_start..previous_end);
        line_start = previous_end;
      }
      previous_end = end;
    }
    if previous_end > line_start {
      output.push(line_start..previous_end);
    }
  }
  output
}

fn east_asian_line_break_script(ch: char) -> bool {
  matches!(
    ch.script(),
    Script::Han
      | Script::Hiragana
      | Script::Katakana
      | Script::Hangul
      | Script::Bopomofo
      | Script::Yi
  )
}

fn text_spans_join_without_break<'a>(
  left: &'a str,
  right: &str,
  before_left: impl Iterator<Item = &'a str>,
) -> bool {
  let (Some(last), Some(first)) = (left.chars().next_back(), right.chars().next()) else {
    return false;
  };
  (is_nonbreaking_wrap_space(first)
    || (!is_breakable_wrap_space(last) && !is_breakable_wrap_space(first)))
    && !break_before_wide_punctuation(left, first)
    && !break_after_drawingml_dash(last, right, || {
      std::iter::once(left)
        .chain(before_left)
        .find_map(last_non_hyphen_character)
    })
}

struct PreparedTextRun<'a> {
  run: &'a TextRun,
  text: Cow<'a, str>,
  style: TextStyle,
  range: Range<usize>,
}

fn prepare_font_runs<'a>(
  prepared: &mut Vec<PreparedTextRun<'a>>,
  run: &'a TextRun,
  text: Cow<'a, str>,
  style: TextStyle,
  metrics: &mut TextMetrics,
) {
  // PowerPoint uses the selected slot for the alignment cell and printer
  // advances as well as the final glyphs. Keep combining marks with their base.
  #[derive(Clone, Copy, PartialEq)]
  enum Slot {
    Default,
    Symbol,
    EastAsian,
    Pictograph,
    NonbreakingSpace,
  }

  let mut slot = Slot::Default;
  let mut start = 0;
  let mut push =
    |runs: &mut Vec<PreparedTextRun<'a>>, text: Cow<'a, str>, mut style: TextStyle, slot| {
      match slot {
        Slot::Symbol => {
          style.font_family.clone_from(&style.symbol_font_family);
          style.explicit_symbol_character = true;
        }
        Slot::EastAsian => {
          // An empty theme slot separates portions but lets the Latin face
          // select its glyph link. Keep the resulting face for the cell.
          if style
            .east_asia_font_family
            .as_deref()
            .is_some_and(crate::fonts::is_drawingml_east_asia_theme_font)
          {
            if text.starts_with(east_asian_line_break_script)
              && let Some(family) = metrics.powerpoint_linked_family(&text, &style)
            {
              style.font_family = Some(family);
            }
          } else {
            style.font_family.clone_from(&style.east_asia_font_family);
          }
        }
        _ => {}
      }
      runs.push(PreparedTextRun {
        run,
        text,
        style,
        range: 0..0,
      });
    };
  let east_asian = style
    .east_asia_font_family
    .as_ref()
    .is_some_and(|face| !face.is_empty());
  let symbol = style.symbol_font_family.is_some();
  if run.math_source.is_none() && !text.is_ascii() {
    // Script=Common includes halfwidth kana voicing marks. Splitting at
    // that code point would paint the mark with the Latin fallback face.
    for end in GraphemeClusterSegmenter::new().segment_str(&text) {
      let Some(ch) = text[end..].chars().next() else {
        break;
      };
      let next = if symbol && is_drawingml_symbol_char(ch) {
        Slot::Symbol
      } else if ch == '\u{a0}' {
        Slot::NonbreakingSpace
      } else if emoji::is_bitmap_emoji(ch) {
        Slot::Pictograph
      } else if east_asian
        && (east_asian_line_break_script(ch) || ooxmlsdk_fonts::is_drawingml_east_asian_symbol(ch))
      {
        Slot::EastAsian
      } else {
        Slot::Default
      };
      if next != slot {
        if start < end {
          push(
            prepared,
            text_portion(&text, start..end),
            style.clone(),
            slot,
          );
        }
        start = end;
        slot = next;
      }
    }
  }
  let last = if start == 0 {
    text
  } else {
    text_portion(&text, start..text.len())
  };
  push(prepared, last, style, slot);
}

fn text_portion<'a>(text: &Cow<'a, str>, range: Range<usize>) -> Cow<'a, str> {
  match text {
    Cow::Borrowed(value) => Cow::Borrowed(&value[range]),
    Cow::Owned(value) => Cow::Owned(value[range].to_owned()),
  }
}

fn text_line_from_range<'a>(
  text: &str,
  range: Range<usize>,
  runs: &[PreparedTextRun<'a>],
  text_metrics: &mut TextMetrics,
) -> TextLine<'a> {
  let mut line = TextLine {
    after_hard_break: text[..range.start].ends_with(['\r', '\n', '\u{2028}', '\u{2029}']),
    ..Default::default()
  };
  for run in runs {
    let start = range.start.max(run.range.start);
    let end = range.end.min(run.range.end);
    if start >= end {
      continue;
    }
    let Some(run_text) = text.get(start..end) else {
      continue;
    };
    let width_pt = text_metrics.measure_text(run_text, &run.style);
    push_text_line_token(&mut line, run.run, run_text, width_pt, &run.style, false);
  }
  trim_text_line_end(&mut line, text_metrics);
  line
}

fn reorder_text_line_bidi(
  line: &mut TextLine<'_>,
  paragraph_right_to_left: bool,
  text_metrics: &mut TextMetrics,
) {
  let mut logical_text = String::new();
  let mut run_starts = Vec::with_capacity(line.runs.len());
  let mut logical_run_by_byte = Vec::new();
  for (run_index, run) in line.runs.iter().enumerate() {
    run_starts.push(logical_text.len());
    logical_text.push_str(&run.text);
    logical_run_by_byte.extend(std::iter::repeat_n(run_index, run.text.len()));
  }
  if logical_text.is_empty() {
    return;
  }

  // UAX #9 applies L1/L2 visual reordering after line breaking.
  // DrawingML a:rtl is also a directional override for weak and neutral
  // characters, not merely a complex-font selector (ECMA-376
  // §21.1.2.2.8). Resolve that Office layer on an analysis string, then
  // project UAX #9 levels back to the authored UTF-8 text.
  let logical_chars = logical_text.char_indices().collect::<Vec<_>>();
  let has_arabic_text = logical_chars
    .iter()
    .any(|&(_, ch)| bidi_class(ch) == BidiClass::AL);
  let has_hebrew_text = logical_chars
    .iter()
    .any(|&(_, ch)| ch.script() == Script::Hebrew);
  let leading_arabic_content = has_arabic_text
    && !paragraph_right_to_left
    && logical_text.starts_with(' ')
    && logical_chars
      .iter()
      .enumerate()
      .find(|(_, entry)| entry.1 != ' ')
      .is_some_and(|(index, &(byte, _))| {
        let style = &line.runs[logical_run_by_byte[byte]].style;
        style.powerpoint_arabic_digits
          && bidi_class(drawingml_bidi_analysis_char(
            &logical_chars,
            index,
            true,
            false,
            style,
          )) == BidiClass::AL
      });
  let left_to_right_text = |text: &str| {
    !text.chars().any(|ch| {
      matches!(
        bidi_class(ch),
        BidiClass::R
          | BidiClass::AL
          | BidiClass::AN
          | BidiClass::RLE
          | BidiClass::RLO
          | BidiClass::RLI
      )
    }) && text.chars().any(|ch| bidi_class(ch) == BidiClass::L)
  };
  let arabic_blank_prefix_len: usize = line
    .runs
    .iter()
    .take_while(|run| drawingml_empty_or_arabic_blank(run))
    .map(|run| run.text.len())
    .sum();
  let arabic_blank_prefix_len = if arabic_blank_prefix_len > 0 && left_to_right_text(&logical_text)
  {
    arabic_blank_prefix_len
  } else {
    0
  };
  // An Arabic blank run in an RTL paragraph sits to the right of the
  // left-to-right text. The latter keeps its own punctuation and direction.
  let isolate_ltr_text = paragraph_right_to_left && arabic_blank_prefix_len > 0;
  let mut analysis_text = String::new();
  let mut analysis_byte_starts = Vec::with_capacity(logical_chars.len());
  for (char_index, &(logical_byte_start, character)) in logical_chars.iter().enumerate() {
    if isolate_ltr_text && logical_byte_start == arabic_blank_prefix_len {
      analysis_text.push('\u{2066}');
    }
    analysis_byte_starts.push(analysis_text.len());
    if logical_byte_start < arabic_blank_prefix_len {
      analysis_text.push('\u{0627}');
      continue;
    }
    let run_index = logical_run_by_byte[logical_byte_start];
    let run = &line.runs[run_index];
    let space_direction = if has_arabic_text && !paragraph_right_to_left && character == ' ' {
      drawingml_arabic_space_direction(
        &line.runs,
        run_index,
        logical_byte_start - run_starts[run_index],
        leading_arabic_content,
      )
    } else {
      None
    };
    analysis_text.push(space_direction.unwrap_or_else(|| {
      drawingml_bidi_analysis_char(
        &logical_chars,
        char_index,
        has_arabic_text,
        has_hebrew_text,
        &run.style,
      )
    }));
  }
  if isolate_ltr_text {
    analysis_text.push('\u{2069}');
  }
  // PowerPoint retains the punctuation of an entirely left-to-right line,
  // even when the paragraph's margins and bullets start on the right.
  let base_level = if paragraph_right_to_left && !left_to_right_text(&analysis_text) {
    Level::rtl()
  } else {
    Level::ltr()
  };
  let bidi = BidiInfo::new(&analysis_text, Some(base_level));
  let mut logical_levels = vec![base_level; logical_text.len()];
  for (char_index, &(logical_byte_start, character)) in logical_chars.iter().enumerate() {
    let level = bidi.levels[analysis_byte_starts[char_index]];
    logical_levels[logical_byte_start..logical_byte_start + character.len_utf8()].fill(level);
  }
  let mut logical_segments = Vec::new();
  let mut segment_levels = Vec::new();
  let mut empty_runs = Vec::new();

  for (run_index, run) in line.runs.iter().enumerate() {
    let mut characters = run.text.char_indices();
    let Some((_, first)) = characters.next() else {
      empty_runs.push(run.clone());
      continue;
    };
    let global_start = run_starts[run_index];
    let western_dash_font = |character, after_dash| {
      run.style.powerpoint_arabic_digits
        && run.style.symbol_font_family.is_none()
        && (matches!(character, '‐' | '‑' | '–' | '—' | '−') || (character == ' ' && after_dash))
    };
    let mut segment_start = 0usize;
    let mut segment_level = logical_levels[global_start];
    let mut segment_western_dash = western_dash_font(first, false);
    for (offset, character) in characters {
      let level = logical_levels[global_start + offset];
      let western_dash = western_dash_font(character, segment_western_dash);
      if level == segment_level && western_dash == segment_western_dash {
        continue;
      }
      push_bidi_text_line_segment(
        &mut logical_segments,
        &mut segment_levels,
        run,
        segment_start..offset,
        segment_level,
        segment_western_dash,
        text_metrics,
      );
      segment_start = offset;
      segment_level = level;
      segment_western_dash = western_dash;
    }
    push_bidi_text_line_segment(
      &mut logical_segments,
      &mut segment_levels,
      run,
      segment_start..run.text.len(),
      segment_level,
      segment_western_dash,
      text_metrics,
    );
  }
  if logical_segments.is_empty() {
    return;
  }

  for index in 1..logical_segments.len() {
    let (before, after) = logical_segments.split_at_mut(index);
    let left = &mut before[index - 1];
    let right = &mut after[0];
    if segment_levels[index].is_rtl() && segment_levels[index - 1] == segment_levels[index] {
      set_drawingml_arabic_join(
        (&left.text, &mut left.style),
        (&right.text, &mut right.style),
      );
    }
  }
  for run in &mut logical_segments {
    if run.style.shaping_context.is_some() {
      run.width_pt = text_metrics.measure_text(&run.text, &run.style);
    }
  }
  let visual_order = BidiInfo::reorder_visual(&segment_levels);
  let last_logical = logical_segments.len() - 1;
  let ends_rtl = segment_levels[last_logical].is_rtl();
  let visual_edge = if ends_rtl {
    visual_order.first()
  } else {
    visual_order.last()
  };
  if visual_edge == Some(&last_logical) {
    // A detached Arabic blank takes its advance at the preceding text's
    // logical end. Keep this separate from the width used to wrap the line.
    line.detached_trailing_spaces_pt[usize::from(!ends_rtl)] = empty_runs
      .iter()
      .filter(|run| run.trailing_spaces > 0 && run.style.powerpoint_arabic_digits)
      .map(|run| {
        let mut style = run.style.clone();
        if let Some(family) = drawingml_complex_portion_font(" ", run.run, &style) {
          style.font_family = Some(family);
        }
        text_metrics.measure_text(" ", &style) * run.trailing_spaces as f32
      })
      .sum();
  }
  line.runs = visual_order
    .into_iter()
    .map(|index| logical_segments[index].clone())
    .chain(empty_runs)
    .collect();
  line.width_pt = line.runs.iter().map(|run| run.width_pt).sum();
}

fn set_drawingml_arabic_join(
  (left, left_style): (&str, &mut TextStyle),
  (right, right_style): (&str, &mut TextStyle),
) {
  if crate::fonts::arabic_text_runs_join((left, left_style), (right, right_style)) {
    Arc::make_mut(left_style.shaping_context.get_or_insert_default()).after = Arc::from(right);
    Arc::make_mut(right_style.shaping_context.get_or_insert_default()).before = Arc::from(left);
  }
}

fn drawingml_bidi_analysis_char(
  logical_chars: &[(usize, char)],
  index: usize,
  has_arabic_text: bool,
  has_hebrew_text: bool,
  style: &TextStyle,
) -> char {
  let character = logical_chars[index].1;
  let class = bidi_class(character);
  if has_hebrew_text
    && style
      .language
      .as_deref()
      .is_some_and(drawingml_is_hebrew_language_tag)
    && matches!(class, BidiClass::ON | BidiClass::WS)
  {
    // Hebrew-tagged quotes and blanks follow the Hebrew portions even in
    // an LTR paragraph. The analysis string leaves their authored glyphs intact.
    return '\u{05D0}';
  }
  if has_arabic_text
    && style
      .language
      .as_deref()
      .is_some_and(drawingml_is_arabic_language_tag)
  {
    // Arabic-tagged punctuation follows the Arabic run even in an LTR
    // paragraph. Preserve the Arabic context for UAX #9 numeric resolution.
    let separates_numbers = class == BidiClass::CS
      && index.checked_sub(1).is_some_and(|previous| {
        let numeric = |(_, ch)| matches!(bidi_class(ch), BidiClass::EN | BidiClass::AN);
        numeric(logical_chars[previous])
          && logical_chars
            .get(index + 1)
            .is_some_and(|&next| numeric(next))
      });
    // A leading Arabic sign follows the paragraph's Arabic content. An
    // internal sign in a numeric range still follows the usual number rules.
    let leading_sign = class == BidiClass::ES
      && logical_chars[..index]
        .iter()
        .all(|&(_, previous)| previous.is_whitespace());
    if class == BidiClass::ON || (class == BidiClass::CS && !separates_numbers) || leading_sign {
      return '\u{0627}';
    }
  }
  let Some(right_to_left) = style.right_to_left else {
    return character;
  };
  if drawingml_bidi_numeric_component(logical_chars, index, style, class) {
    return character;
  }
  if !matches!(
    class,
    BidiClass::B
      | BidiClass::BN
      | BidiClass::CS
      | BidiClass::ES
      | BidiClass::ET
      | BidiClass::NSM
      | BidiClass::ON
      | BidiClass::S
      | BidiClass::WS
  ) {
    return character;
  }
  if right_to_left { '\u{05D0}' } else { 'A' }
}

fn drawingml_bidi_numeric_component(
  logical_chars: &[(usize, char)],
  index: usize,
  style: &TextStyle,
  class: BidiClass,
) -> bool {
  // ECMA-376 Part 1 §21.1.2.2.8 excludes these weak classes from the
  // run-level directional override. ET and CS stay excluded even when the
  // surrounding characters are not numeric; UAX #9 still decides their
  // resolved level from the authored context.
  if matches!(
    class,
    BidiClass::EN | BidiClass::AN | BidiClass::ET | BidiClass::CS
  ) {
    return true;
  }
  // Hebrew text additionally keeps an European Number Separator when it is
  // part of an European-number sequence. Arabic and other RTL runs do not
  // receive that exception.
  if class != BidiClass::ES
    || !style
      .language
      .as_deref()
      .is_some_and(drawingml_is_hebrew_language_tag)
  {
    return false;
  }
  let previous = index
    .checked_sub(1)
    .map(|previous| bidi_class(logical_chars[previous].1));
  let next = logical_chars
    .get(index + 1)
    .map(|&(_, next)| bidi_class(next));
  previous == Some(BidiClass::EN) && next == Some(BidiClass::EN)
}

fn drawingml_is_hebrew_language_tag(value: &str) -> bool {
  value.split(['-', '_']).next().is_some_and(|language| {
    language.eq_ignore_ascii_case("he") || language.eq_ignore_ascii_case("iw")
  })
}

fn drawingml_is_arabic_language_tag(value: &str) -> bool {
  value
    .split(['-', '_'])
    .next()
    .is_some_and(|language| language.eq_ignore_ascii_case("ar"))
}

fn drawingml_empty_or_arabic_blank(run: &TextLineRun<'_>) -> bool {
  run.text.is_empty()
    || (run.style.powerpoint_arabic_digits && run.text.bytes().all(|byte| byte == b' '))
}

fn drawingml_arabic_space_span(
  left: (&str, &TextStyle),
  separator: (&str, &TextStyle),
  right: (&str, &TextStyle),
) -> bool {
  let is_arabic = |(text, style): (&str, &TextStyle)| {
    style.powerpoint_arabic_digits && text.chars().any(|ch| bidi_class(ch) == BidiClass::AL)
  };
  separator.1.language.is_some()
    && !separator.1.powerpoint_arabic_digits
    && !separator.0.is_empty()
    && separator.0.bytes().all(|byte| byte == b' ')
    && is_arabic(left)
    && is_arabic(right)
}

fn drawingml_arabic_space_direction(
  runs: &[TextLineRun<'_>],
  index: usize,
  byte: usize,
  leading_arabic_content: bool,
) -> Option<char> {
  let run = &runs[index];
  let arabic = run.style.powerpoint_arabic_digits;
  let separator = if arabic {
    if !run.text[..byte].bytes().all(|prior| prior == b' ') {
      return None;
    }
    // An Arabic prefix shares the first content's direction, including
    // when the first character is an Arabic-tagged list sign.
    if leading_arabic_content && runs[..index].iter().all(drawingml_empty_or_arabic_blank) {
      return Some('\u{0627}');
    }
    index.checked_sub(1)?
  } else {
    index
  };
  let [left, foreign, right] = runs.get(separator.checked_sub(1)?..=separator + 1)? else {
    return None;
  };
  // The Western space separates two visual RTL portions. Any leading spaces
  // in the following Arabic run stay inside that run and paint on its right.
  drawingml_arabic_space_span(
    (&left.text, &left.style),
    (&foreign.run.text, &foreign.style),
    (&right.text, &right.style),
  )
  .then_some(if arabic { '\u{0627}' } else { 'A' })
}

fn drawingml_complex_portion_font(
  text: &str,
  run: &TextRun,
  style: &TextStyle,
) -> Option<Arc<str>> {
  style.complex_font_family.clone().or_else(|| {
    // Hebrew-tagged letters and attached spaces share one printer cell.
    // Western text and symbols retain their own face in a mixed portion.
    let script = if style.powerpoint_font_mode.is_shape_text()
      && style
        .language
        .as_deref()
        .is_some_and(drawingml_is_hebrew_language_tag)
      && text
        .chars()
        .all(|ch| ch.is_whitespace() || ch.script() == Script::Hebrew)
    {
      TextScript::Hebrew
    } else if (style.powerpoint_font_mode.is_shape_text()
      || run.run_properties.as_deref().is_none_or(|properties| {
        properties.latin_font.is_none() && properties.symbol_font.is_none()
      }))
      && (style.powerpoint_arabic_digits
        || text.chars().any(|character| {
          let scripts = character.script_extension();
          !scripts.is_common() && !scripts.is_inherited() && scripts.contains_script(Script::Arabic)
        }))
    {
      TextScript::Arabic
    } else {
      return None;
    };
    powerpoint_default_complex_font(script).map(Arc::from)
  })
}

fn uses_arabic_printer_cell(style: &TextStyle) -> bool {
  style.powerpoint_arabic_digits
    && style
      .resolved_bidi_level
      .is_some_and(|level| level % 2 == 1)
}

fn push_bidi_text_line_segment<'a>(
  segments: &mut Vec<TextLineRun<'a>>,
  levels: &mut Vec<Level>,
  run: &TextLineRun<'a>,
  range: Range<usize>,
  level: Level,
  western_dash: bool,
  text_metrics: &mut TextMetrics,
) {
  let trailing_spaces = if range.end == run.text.len() {
    run.trailing_spaces
  } else {
    0
  };
  let Some(text) = run.text.get(range) else {
    return;
  };
  let mut style = run.style.clone();
  style.resolved_bidi_level = Some(level.number());
  if western_dash {
    // The dash and its following blanks use the Latin face in the same
    // visual order as the surrounding RTL text.
    style.powerpoint_arabic_digits = false;
  } else if level.is_rtl()
    && text.chars().all(|character| {
      !matches!(
        bidi_class(character),
        BidiClass::L | BidiClass::EN | BidiClass::AN
      )
    })
    && let Some(family) = drawingml_complex_portion_font(text, run.run, &style)
  {
    // Shape the RTL portion, including its neutrals, with the same font
    // used to measure the cell.
    style.font_family = Some(family);
  }
  let width_pt = if run.kind.is_tab() || run.math.is_some() {
    run.width_pt
  } else {
    text_metrics.measure_text(text, &style)
  };
  segments.push(TextLineRun {
    trailing_spaces,
    run: run.run,
    text: text.to_string(),
    width_pt,
    style,
    kind: run.kind,
    math: run.math.clone(),
  });
  levels.push(level);
}

fn layout_text_lines_legacy<'a>(
  context: TextLineLayoutContext<'_>,
  runs: &[PreparedTextRun<'a>],
  text_metrics: &mut TextMetrics,
) -> Vec<TextLine<'a>> {
  let display_math = runs
    .iter()
    .all(|run| run.run.math_source.is_some() || run.run.text.trim().is_empty());
  let wrap_math_width =
    (display_math && context.options.word_wrap).then_some(context.line_boxes.first.wrap_width_pt);
  let mut tokens = Vec::new();
  let mut preceding_non_hyphen = None;
  for (run_index, prepared) in runs.iter().enumerate() {
    let run = prepared.run;
    let style = &prepared.style;
    if let Some(source) = run.math_source.as_deref()
      && let Some(math) = drawingml_math_layout(
        source,
        style,
        display_math,
        wrap_math_width,
        &|properties, style| {
          apply_drawingml_run_properties(context.import, context.slide, None, properties, style);
          // The enclosing run has already been scaled. Scale only properties
          // introduced inside OMML, so inherited values are not scaled twice.
          if properties.font_size.is_some() {
            let fitted = context.options.fitted_font_size(style.font_size_pt);
            style.drawingml_nominal_font_size_pt = Some(fitted);
            style.font_size_pt = units::quantize_points_to_office_print_grid(fitted);
          }
          if properties.spacing.is_some() {
            style.character_spacing_pt = context
              .options
              .fitted_character_spacing(style.character_spacing_pt);
          }
          if properties.baseline.is_some() {
            style.baseline_shift_pt *= context.options.font_scale;
          }
        },
      )
    {
      tokens.push(LegacyTextToken {
        run,
        continues_portion: false,
        // U+FFFC gives bidi and wrapping one atomic inline object. Its
        // searchable contents come from the realized OfficeMath SVG.
        text: "\u{fffc}".to_string(),
        style: math.style.clone(),
        kind: LegacyTextTokenKind::Text,
        math: Some(Rc::new(math)),
        following_space_width_pt: 0.0,
      });
      preceding_non_hyphen = None;
      continue;
    }
    let text = prepared.text.as_ref();
    for (range, has_hard_break) in drawingml_hard_lines(text) {
      let segment = &text[range];
      for (index, token) in text_wrap_tokens(segment, preceding_non_hyphen)
        .into_iter()
        .enumerate()
      {
        tokens.push(LegacyTextToken {
          run,
          continues_portion: index != 0,
          text: token.to_string(),
          style: style.clone(),
          math: None,
          following_space_width_pt: 0.0,
          kind: if token == "\t" {
            LegacyTextTokenKind::Tab
          } else {
            LegacyTextTokenKind::Text
          },
        });
      }
      if has_hard_break {
        tokens.push(LegacyTextToken {
          run,
          continues_portion: false,
          text: String::new(),
          style: style.clone(),
          kind: LegacyTextTokenKind::HardBreak,
          math: None,
          following_space_width_pt: 0.0,
        });
        preceding_non_hyphen = None;
      } else {
        preceding_non_hyphen = last_non_hyphen_character(segment).or(preceding_non_hyphen);
      }
    }
    if !context.paragraph_right_to_left
      && style.powerpoint_arabic_digits
      && let Some([separator, right]) = runs.get(run_index + 1..run_index + 3)
      && let Some(token) = tokens.last_mut()
      && token.kind == LegacyTextTokenKind::Text
      && std::ptr::eq(token.run, run)
      && !token.text.ends_with(is_breakable_wrap_space)
    {
      token.following_space_width_pt =
        drawingml_arabic_following_space_width(prepared, separator, right, text_metrics);
    }
  }

  // An Arabic word can span formatting runs. Use its contextual forms
  // when testing the whole word's advance against the line width.
  for index in 1..tokens.len() {
    let (before, after) = tokens.split_at_mut(index);
    let left = &mut before[index - 1];
    let right = &mut after[0];
    if left.kind == LegacyTextTokenKind::Text
      && right.kind == LegacyTextTokenKind::Text
      && !std::ptr::eq(left.run, right.run)
    {
      set_drawingml_arabic_join(
        (&left.text, &mut left.style),
        (&right.text, &mut right.style),
      );
    }
  }

  let mut lines = Vec::new();
  let mut current = TextLine::default();
  // A run boundary can divide an ordinary word. Look ahead to the end of
  // that word before placing its first fragment on the current line.
  let mut joined_tail_widths = vec![None; tokens.len()];
  for (index, pair) in tokens.windows(2).enumerate().rev() {
    let (left, right) = (&pair[0], &pair[1]);
    let right_tail = joined_tail_widths[index + 1];
    if left.kind == LegacyTextTokenKind::Text
      && right.kind == LegacyTextTokenKind::Text
      && left.math.is_none()
      && right.math.is_none()
      // A printer portion can consist solely of a nonbreaking space.
      // Keep both neighbours in the fit even within a single authored run.
      && (right.text.starts_with(is_nonbreaking_wrap_space)
        || left.text.ends_with(is_nonbreaking_wrap_space)
        || (right_tail.is_some() && right.text.chars().all(is_breakable_wrap_space))
        || ((!std::ptr::eq(left.run, right.run)
          || left.style.explicit_symbol_character != right.style.explicit_symbol_character)
          && text_spans_join_without_break(
            &left.text,
            &right.text,
            tokens[..index]
              .iter()
              .rev()
              .take_while(|token| token.kind == LegacyTextTokenKind::Text)
              .map(|token| token.text.as_str()),
          )))
    {
      joined_tail_widths[index] = Some(wrap_token_fit_width(
        right,
        right_tail,
        context.hanging_punctuation,
        text_metrics,
      ));
    }
  }
  let mut current_fit_width_pt = 0.0;
  for (index, token) in tokens.iter().enumerate() {
    let line_box = context
      .line_boxes
      .for_line(lines.is_empty(), current.after_hard_break);
    match token.kind {
      LegacyTextTokenKind::HardBreak => {
        trim_text_line_end(&mut current, text_metrics);
        lines.push(current);
        current_fit_width_pt = 0.0;
        current = TextLine {
          after_hard_break: true,
          ..Default::default()
        };
      }
      LegacyTextTokenKind::Tab => {
        // Select the stop on the same grid as word placement. The unrounded
        // design advances can fall just short of an already reached stop.
        let mut tab_stop = paragraph_tab_stop(current_fit_width_pt, line_box.leading_pt, context);
        let mut aligned_width =
          tab_aligned_text_width(&tokens[index + 1..], tab_stop.alignment, text_metrics);
        let mut target = tab_stop.position_pt - aligned_width;
        if context.options.word_wrap
          && current_fit_width_pt > f32::EPSILON
          && (target > line_box.wrap_width_pt
            // When consecutive tabs leave no room for the next word,
            // PowerPoint carries the last tab to the continuation line.
            || (current.runs.last().is_some_and(|run| run.kind.is_tab())
              && tab_stop.alignment == a::TextTabAlignmentValues::Left
              && tokens.get(index + 1).is_some_and(|next| {
                next.kind == LegacyTextTokenKind::Text
                  && next.math.is_none()
                  && target + wrap_token_fit_width(
                    next, joined_tail_widths[index+1], context.hanging_punctuation, text_metrics,
                  ) > line_box.wrap_width_pt
              })))
        {
          trim_text_line_end(&mut current, text_metrics);
          lines.push(current);
          current_fit_width_pt = 0.0;
          current = TextLine::default();
          tab_stop = paragraph_tab_stop(0.0, context.line_boxes.following.leading_pt, context);
          aligned_width =
            tab_aligned_text_width(&tokens[index + 1..], tab_stop.alignment, text_metrics);
          target = tab_stop.position_pt - aligned_width;
        }
        let advance_pt = (target - current.width_pt).max(0.0);
        push_text_line_tab(&mut current, token.run, advance_pt, &token.style);
        current_fit_width_pt = current_fit_width_pt.max(target);
      }
      LegacyTextTokenKind::Text => {
        let width_pt = token.math.as_ref().map_or_else(
          || text_metrics.measure_text(&token.text, &token.style),
          |math| math.width_pt,
        );
        // The token's trailing whitespace is discarded if this becomes the
        // end of the line, so it must not force an otherwise fitting word to
        // the next line. Whitespace already accumulated after the previous
        // token remains part of current.width_pt and still separates words.
        let mut boundary_kerning = 0.0;
        if context.options.word_wrap && current.width_pt > f32::EPSILON {
          let fit_width_pt = if token.math.is_some() {
            width_pt
          } else {
            if let Some(previous) = current.runs.last()
              && previous.kind == TextLineRunKind::Text
              && previous.math.is_none()
            {
              boundary_kerning = character_spacing::wrap_space_kerning(
                (&previous.text, &previous.style),
                (&token.text, &token.style),
                text_metrics,
              );
            }
            wrap_token_fit_width(
              token,
              joined_tail_widths[index],
              context.hanging_punctuation,
              text_metrics,
            ) + boundary_kerning
          };
          // Extra ordinary or ideographic spaces belong to the preceding
          // line at a soft wrap, even after their advance has filled the box.
          if current_fit_width_pt + fit_width_pt > line_box.wrap_width_pt
            && !matches!(token.text.as_str(), " " | "\u{3000}")
          {
            trim_text_line_end(&mut current, text_metrics);
            lines.push(current);
            current_fit_width_pt = 0.0;
            boundary_kerning = 0.0;
            current = TextLine::default();
          }
        }
        current_fit_width_pt += boundary_kerning
          + token.math.as_ref().map_or_else(
            || text_metrics.powerpoint_wrap_width_pt(&token.text, &token.style),
            |math| math.width_pt,
          );
        if let Some(math) = &token.math {
          current.width_pt += width_pt;
          current.runs.push(TextLineRun {
            trailing_spaces: 0,
            run: token.run,
            text: token.text.clone(),
            width_pt,
            style: token.style.clone(),
            kind: TextLineRunKind::Text,
            math: Some(math.clone()),
          });
        } else {
          let mut style = Cow::Borrowed(&token.style);
          if style.shaping_context.is_some() {
            // Rebuild the paint context from the actual line's neighbours.
            style.to_mut().shaping_context = None;
          }
          push_text_line_token(
            &mut current,
            token.run,
            &token.text,
            width_pt,
            style.as_ref(),
            token.continues_portion,
          );
        }
      }
    }
  }
  trim_text_line_end(&mut current, text_metrics);
  lines.push(current);
  lines
}

fn drawingml_hard_lines(text: &str) -> Vec<(Range<usize>, bool)> {
  let mut lines = Vec::new();
  let mut start = 0usize;
  let mut characters = text.char_indices().peekable();
  while let Some((index, character)) = characters.next() {
    if !matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
      continue;
    }
    let mut end = index + character.len_utf8();
    if character == '\r'
      && let Some(&(next_index, '\n')) = characters.peek()
    {
      characters.next();
      end = next_index + '\n'.len_utf8();
    }
    lines.push((start..index, true));
    start = end;
  }
  lines.push((start..text.len(), false));
  lines
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LegacyTextTokenKind {
  Text,
  Tab,
  HardBreak,
}

struct LegacyTextToken<'a> {
  continues_portion: bool,
  run: &'a TextRun,
  text: String,
  style: TextStyle,
  kind: LegacyTextTokenKind,
  math: Option<Rc<DrawingmlMathLayout>>,
  following_space_width_pt: f32,
}

fn drawingml_arabic_following_space_width(
  left: &PreparedTextRun<'_>,
  separator: &PreparedTextRun<'_>,
  right: &PreparedTextRun<'_>,
  text_metrics: &mut TextMetrics,
) -> f32 {
  let prefix_len = right.text.len() - right.text.trim_start_matches(' ').len();
  if prefix_len == 0
    || !drawingml_arabic_space_span(
      (&left.text, &left.style),
      (&separator.text, &separator.style),
      (&right.text, &right.style),
    )
  {
    return 0.0;
  }
  // PowerPoint charges the separator and the following RTL run's initial
  // spaces when deciding whether the preceding word still fits this line.
  let mut style = right.style.clone();
  if let Some(family) = drawingml_complex_portion_font(&right.text, right.run, &style) {
    style.font_family = Some(family);
  }
  text_metrics.powerpoint_wrap_width_pt(&separator.text, &separator.style)
    + text_metrics.powerpoint_wrap_width_pt(&right.text[..prefix_len], &style)
}

fn paragraph_tab_stop(
  current_width_pt: f32,
  leading_pt: f32,
  context: TextLineLayoutContext<'_>,
) -> ParagraphTabStop {
  let position = leading_pt + current_width_pt;
  let explicit = context
    .tab_stops
    .iter()
    .find(|stop| stop.position_pt > position + 0.01);
  let margin = context.line_boxes.following.leading_pt;
  // A tab inside the hanging indent reaches the paragraph margin before
  // advancing on the default tab grid. An earlier authored stop still wins.
  if !context.paragraph_right_to_left
    && margin > position + 0.01
    && explicit.is_none_or(|stop| margin < stop.position_pt)
  {
    return ParagraphTabStop {
      position_pt: margin - leading_pt,
      alignment: a::TextTabAlignmentValues::Left,
    };
  }
  if let Some(stop) = explicit {
    return ParagraphTabStop {
      position_pt: stop.position_pt - leading_pt,
      ..*stop
    };
  }
  let interval = context.default_tab_size_pt.max(f32::EPSILON);
  ParagraphTabStop {
    position_pt: ((position / interval).floor() + 1.0) * interval - leading_pt,
    alignment: a::TextTabAlignmentValues::Left,
  }
}

fn tab_aligned_text_width(
  tokens: &[LegacyTextToken<'_>],
  alignment: a::TextTabAlignmentValues,
  text_metrics: &mut TextMetrics,
) -> f32 {
  if alignment == a::TextTabAlignmentValues::Left {
    return 0.0;
  }
  let mut width_pt = 0.0;
  for token in tokens {
    if token.kind != LegacyTextTokenKind::Text {
      break;
    }
    let text = if alignment == a::TextTabAlignmentValues::Decimal {
      token
        .text
        .char_indices()
        .find_map(|(index, character)| matches!(character, '.' | ',').then_some(index))
        .map_or(token.text.as_str(), |index| &token.text[..index])
    } else {
      token.text.as_str()
    };
    width_pt += token.math.as_ref().map_or_else(
      || text_metrics.powerpoint_wrap_width_pt(text, &token.style),
      |math| math.width_pt,
    );
    if alignment == a::TextTabAlignmentValues::Decimal && text.len() != token.text.len() {
      break;
    }
  }
  match alignment {
    a::TextTabAlignmentValues::Center => width_pt / 2.0,
    a::TextTabAlignmentValues::Right | a::TextTabAlignmentValues::Decimal => width_pt,
    a::TextTabAlignmentValues::Left => 0.0,
  }
}

fn push_text_line_token<'a>(
  line: &mut TextLine<'a>,
  run: &'a TextRun,
  token: &str,
  width_pt: f32,
  style: &TextStyle,
  continues_portion: bool,
) {
  line.width_pt += width_pt;
  // Only join wrap tokens from one prepared portion. Font slots with
  // the same face still own independent printer origins and shadows.
  if continues_portion
    && let Some(last) = line.runs.last_mut()
    && last.kind == TextLineRunKind::Text
  {
    last.text.push_str(token);
    last.width_pt += width_pt;
    return;
  }
  line.runs.push(TextLineRun {
    trailing_spaces: 0,
    run,
    text: token.to_string(),
    width_pt,
    style: style.clone(),
    kind: TextLineRunKind::Text,
    math: None,
  });
}

fn push_text_line_tab<'a>(
  line: &mut TextLine<'a>,
  run: &'a TextRun,
  width_pt: f32,
  style: &TextStyle,
) {
  line.width_pt += width_pt;
  line.runs.push(TextLineRun {
    trailing_spaces: 0,
    run,
    text: "\t".to_string(),
    width_pt,
    style: style.clone(),
    kind: TextLineRunKind::Tab {
      target_pt: line.width_pt,
    },
    math: None,
  });
}

fn text_wrap_tokens(text: &str, before_text: Option<char>) -> Vec<&str> {
  if text.is_empty() {
    return Vec::new();
  }
  let mut tokens = Vec::new();
  let mut start = 0usize;
  for (index, ch) in text.char_indices() {
    if ch == '\t' {
      if start < index {
        tokens.push(&text[start..index]);
      }
      let end = index + ch.len_utf8();
      tokens.push(&text[index..end]);
      start = end;
    } else if break_before_wide_punctuation(&text[start..index], ch) {
      tokens.push(&text[start..index]);
      start = index;
    } else if ch == '\u{200B}'
      || (is_breakable_wrap_space(ch)
        && !text[index + ch.len_utf8()..].starts_with(is_nonbreaking_wrap_space))
      || break_after_drawingml_dash(ch, &text[index + ch.len_utf8()..], || {
        last_non_hyphen_character(&text[..index]).or(before_text)
      })
    {
      let end = index + ch.len_utf8();
      tokens.push(&text[start..end]);
      start = end;
    }
  }
  if start < text.len() {
    tokens.push(&text[start..]);
  }
  tokens
}

fn is_breakable_wrap_space(character: char) -> bool {
  character.is_whitespace() && !is_nonbreaking_wrap_space(character)
}

fn is_nonbreaking_wrap_space(character: char) -> bool {
  matches!(character, '\u{00A0}' | '\u{202F}')
}

fn last_non_hyphen_character(text: &str) -> Option<char> {
  text.trim_end_matches(['-', '–']).chars().next_back()
}

fn break_after_drawingml_dash(
  character: char,
  following: &str,
  preceding_non_hyphen: impl FnOnce() -> Option<char>,
) -> bool {
  match character {
    '—' => following.starts_with(char::is_alphabetic),
    // PowerPoint breaks compound words and numeric identifiers after this
    // punctuation. A leading minus sign keeps its number on the same line.
    '-' | '–' => {
      following.starts_with(char::is_alphanumeric)
        && preceding_non_hyphen().is_some_and(char::is_alphanumeric)
    }
    _ => false,
  }
}

fn break_before_wide_punctuation(left: &str, character: char) -> bool {
  use icu_properties::{
    CodePointMapData,
    props::{EastAsianWidth, GeneralCategory, GeneralCategoryGroup},
  };
  !character.is_ascii()
    && matches!(
      CodePointMapData::<EastAsianWidth>::new().get(character),
      EastAsianWidth::Wide | EastAsianWidth::Fullwidth
    )
    && GeneralCategoryGroup::Punctuation
      .contains(CodePointMapData::<GeneralCategory>::new().get(character))
    && left.ends_with(|previous: char| previous.script() == Script::Latin)
}

fn wrap_token_fit_width(
  token: &LegacyTextToken<'_>,
  joined_tail_width_pt: Option<f32>,
  hanging_punctuation: bool,
  text_metrics: &mut TextMetrics,
) -> f32 {
  if let Some(tail) = joined_tail_width_pt {
    // A nonbreaking continuation keeps the preceding spaces inside the word.
    return text_metrics.powerpoint_wrap_width_pt(&token.text, &token.style) + tail;
  }
  hanging_punctuation_fit_width(
    token.text.trim_end_matches(is_breakable_wrap_space),
    &token.style,
    hanging_punctuation,
    text_metrics,
  ) + token.following_space_width_pt
}

fn hanging_punctuation_fit_width(
  text: &str,
  style: &TextStyle,
  hanging_punctuation: bool,
  text_metrics: &mut TextMetrics,
) -> f32 {
  let fit_text = if hanging_punctuation {
    text
      .char_indices()
      .next_back()
      .filter(|&(_, character)| {
        is_hanging_punctuation(character)
          && (!character.is_ascii()
            || !text
              .chars()
              .any(|ch| matches!(bidi_class(ch), BidiClass::R | BidiClass::AL)))
      })
      .map_or(text, |(index, _)| &text[..index])
  } else {
    text
  };
  text_metrics.powerpoint_wrap_width_pt(fit_text, style)
}

fn is_hanging_punctuation(character: char) -> bool {
  matches!(
    character,
    ',' | '.' | '、' | '。' | '，' | '．' | '？' | '！'
  )
}

fn text_line_fit_width(
  line: &TextLine<'_>,
  hanging_punctuation: bool,
  text_metrics: &mut TextMetrics,
) -> f32 {
  let last = line.runs.iter().rposition(|run| !run.text.is_empty());
  line
    .runs
    .iter()
    .enumerate()
    .map(|(index, run)| {
      if run.kind != TextLineRunKind::Text || run.math.is_some() {
        run.width_pt
      } else {
        let mut width = hanging_punctuation_fit_width(
          &run.text,
          &run.style,
          hanging_punctuation && Some(index) == last,
          text_metrics,
        );
        if let Some(previous) = index.checked_sub(1).and_then(|index| line.runs.get(index))
          && previous.kind == TextLineRunKind::Text
          && previous.math.is_none()
        {
          width += character_spacing::wrap_space_kerning(
            (&previous.text, &previous.style),
            (&run.text, &run.style),
            text_metrics,
          );
        }
        width
      }
    })
    .sum()
}

fn trim_text_line_end(line: &mut TextLine<'_>, text_metrics: &mut TextMetrics) {
  // PowerPoint discards trailing breakable space and keeps the authored
  // run formatting in the line metrics. That distinction is visible when a
  // picture bullet is followed only by a formatted space: fdo90607's 32 pt
  // runs produce 38.4 pt line spacing in Office fixed output. Retaining the
  // now-empty run also lets mixed-size trailing spaces select the line height
  // without emitting a PDF text item.
  let mut run_index = line.runs.len();
  while run_index > 0 {
    run_index -= 1;
    let run = &mut line.runs[run_index];
    if run.kind.is_tab() {
      break;
    }
    let trimmed_len = run.text.trim_end_matches(is_breakable_wrap_space).len();
    if trimmed_len == run.text.len() {
      break;
    }
    let trimmed = run.text[..trimmed_len].to_string();
    let removed_width = run.width_pt - text_metrics.measure_text(&trimmed, &run.style);
    // Retain ordinary spaces for edge alignment and for the PDF text of
    // an attached run.
    if run.text[trimmed_len..].bytes().all(|c| c == b' ') {
      run.trailing_spaces = run.text.len() - trimmed_len;
    }
    run.text = trimmed;
    run.width_pt -= removed_width;
    line.width_pt -= removed_width;
    if !run.text.is_empty() {
      break;
    }
  }
}

fn text_line_trailing_space_width(run: &TextLineRun<'_>, metrics: &mut TextMetrics) -> f32 {
  if run.trailing_spaces == 0 {
    0.0
  } else {
    metrics.measure_text(" ", &run.style) * run.trailing_spaces as f32
  }
}

fn text_line_ltr_tail_width(line: &TextLine<'_>, metrics: &mut TextMetrics) -> f32 {
  let Some(last) = line
    .runs
    .iter()
    .rposition(|run| !run.text.is_empty() || run.math.is_some())
  else {
    return 0.0;
  };
  if line.runs[last]
    .style
    .resolved_bidi_level
    .is_some_and(|level| level % 2 == 1)
  {
    return 0.0;
  }
  let attached = text_line_trailing_space_width(&line.runs[last], metrics);
  // Bidi ordering has already measured detached Arabic blanks.
  attached
    + line.runs[last + 1..]
      .iter()
      .filter(|run| !run.style.powerpoint_arabic_digits)
      .map(|run| text_line_trailing_space_width(run, metrics))
      .sum::<f32>()
}

fn styled_text_run(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  base_style: &TextStyle,
  options: &TextLoweringOptions,
  run: &TextRun,
) -> TextStyle {
  let mut style = base_style.clone();
  style.powerpoint_font_mode = options.font_mode;
  apply_run_properties(import, slide, run, &mut style);
  fit_run_style(style, import, slide, options, base_style)
}

fn fit_run_style(
  mut style: TextStyle,
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  options: &TextLoweringOptions,
  inherited_style: &TextStyle,
) -> TextStyle {
  resolve_powerpoint_run_font_slots(&mut style, import, slide, inherited_style);
  apply_text_scale(&mut style, options);
  style.apply_drawingml_automatic_escapement(options.use_nominal_font_size);
  apply_large_run_outlines(&mut style);
  style
}

fn apply_large_run_outlines(style: &mut TextStyle) {
  // PowerPoint exports an em of at least three inches as contours only.
  // Use the realized size: both Arial and Wingdings switch between 215.93
  // and 215.94 pt, the half-dot boundary at 600 dpi.
  if style.font_size_pt >= 3.0 * units::POINTS_PER_INCH {
    ensure_glyph_outlines(style, false);
  }
}

fn resolve_powerpoint_run_font_slots(
  style: &mut TextStyle,
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  inherited_style: &TextStyle,
) {
  // Arabic run language selects the CS face for Western digits even in
  // an otherwise Latin string. Bidi placement still follows the authored
  // characters, and the same font routing applies during line fitting.
  style.powerpoint_arabic_digits = style
    .language
    .as_deref()
    .is_some_and(drawingml_is_arabic_language_tag);
  if let Some(placeholder) = style
    .east_asia_font_family
    .as_deref()
    .filter(|family| crate::fonts::is_drawingml_east_asia_theme_font(family))
  {
    // Keep an empty theme slot distinct from a real East Asian face.
    // Latin-1 signs can then consult the complex-script face before Latin.
    style.east_asia_font_family = import
      .resolve_theme_font_for_slide_and_language(slide, placeholder, style.language.as_deref())
      .map(Arc::from)
      .or_else(|| {
        inherited_style
          .east_asia_font_family
          .as_ref()
          .filter(|family| !crate::fonts::is_drawingml_east_asia_theme_font(family))
          .cloned()
      })
      .or_else(|| {
        if style.powerpoint_font_mode.is_shape_text() {
          style.east_asia_font_family.clone()
        } else {
          style.font_family.clone()
        }
      });
  }
  if style.complex_font_family.as_deref() == Some("") {
    // A directly empty CS face clears the inherited theme face.
    style.complex_font_family = None;
  } else if let slot @ ("+mn-cs" | "+mj-cs" | "minorBidi" | "majorBidi") =
    style.complex_font_family.as_deref().unwrap_or("+mn-cs")
  {
    // Empty theme CS slots select the supplemental typeface once the run's
    // language is known. Keep the major/minor choice from the style cascade.
    style.complex_font_family = import
      .resolve_theme_font_for_slide_and_language(slide, slot, style.language.as_deref())
      .map(Arc::from)
      .or_else(|| {
        inherited_style
          .complex_font_family
          .as_ref()
          .filter(|family| {
            !matches!(
              family.as_ref(),
              "+mn-cs" | "+mj-cs" | "minorBidi" | "majorBidi"
            )
          })
          .cloned()
      });
  }
  if import.shape_font_substitutions.is_some() {
    for family in [
      &mut style.font_family,
      &mut style.east_asia_font_family,
      &mut style.complex_font_family,
      &mut style.symbol_font_family,
    ] {
      if let Some(replacement) = family
        .as_deref()
        .and_then(|name| import.shape_font_substitute(name))
      {
        *family = Some(Arc::from(replacement));
      }
    }
  }
}

fn apply_text_scale(style: &mut TextStyle, options: &TextLoweringOptions) {
  let nominal = style
    .drawingml_nominal_font_size_pt
    .unwrap_or(style.font_size_pt);
  let fitted = options.fitted_font_size(nominal);
  style.drawingml_nominal_font_size_pt = Some(fitted);
  // SmartArt compares the fitted text with its design frame before the PDF
  // printer realizes the selected size. Rounding three 23 pt lines to the
  // printer em during the search can incorrectly exclude that size.
  style.font_size_pt = if options.use_nominal_font_size {
    fitted
  } else {
    units::quantize_points_to_office_print_grid(options.fitted_font_size(style.font_size_pt))
  };
  style.character_spacing_pt = options.fitted_character_spacing(style.character_spacing_pt);
  if nominal > 0.0 {
    style.baseline_shift_pt *= fitted / nominal;
  }
}

#[derive(Clone, Copy, Debug)]
enum ParagraphLineAdjustment {
  None,
  Word {
    extra_per_space: f32,
    count: usize,
    first_run: usize,
  },
  Grapheme {
    extra_per_gap: f32,
    count: usize,
  },
}

fn paragraph_line_adjustment(
  alignment: a::TextAlignmentTypeValues,
  is_last_line: bool,
  right_to_left: bool,
  line: &TextLine<'_>,
  available_width_pt: f32,
) -> ParagraphLineAdjustment {
  let distributed = matches!(
    alignment,
    a::TextAlignmentTypeValues::Distributed | a::TextAlignmentTypeValues::ThaiDistributed
  );
  let justified = matches!(
    alignment,
    a::TextAlignmentTypeValues::Justified | a::TextAlignmentTypeValues::JustifiedLow
  );
  // PowerPoint keeps the final wrapped line of Thai-distributed and
  // justified text at its natural width.
  if (!distributed && !justified)
    || (is_last_line && (justified || alignment == a::TextAlignmentTypeValues::ThaiDistributed))
  {
    return ParagraphLineAdjustment::None;
  }
  // The tab anchors the next portion of the line. A justified line fills
  // the remaining width by stretching the words after the last tab stop.
  let first_run = line
    .runs
    .iter()
    .rposition(|run| run.kind.is_tab())
    .map_or(0, |index| index + 1);
  if (first_run > 0 && (distributed || right_to_left))
    || line.runs.iter().any(|run| {
      run.math.is_some()
        || (distributed
          && run
            .style
            .resolved_bidi_level
            .is_some_and(|level| level % 2 == 1))
    })
  {
    return ParagraphLineAdjustment::None;
  }
  let extra_pt = available_width_pt - line.width_pt;
  if extra_pt <= 0.01 {
    return ParagraphLineAdjustment::None;
  }
  let mut space_count = line.runs[first_run..]
    .iter()
    .filter(|run| run.kind == TextLineRunKind::Text)
    .map(|run| run.text.matches(' ').count())
    .sum::<usize>();
  if right_to_left {
    // Authored leading spaces occupy the right edge of an RTL line. Word
    // spacing is distributed between its words.
    space_count -= right_edge_line_spaces(line);
  }
  if space_count > 0 {
    return ParagraphLineAdjustment::Word {
      extra_per_space: extra_pt / space_count as f32,
      count: space_count,
      first_run,
    };
  }
  if !distributed {
    return ParagraphLineAdjustment::None;
  }
  let grapheme_count = line
    .runs
    .iter()
    .filter(|run| run.kind == TextLineRunKind::Text)
    .map(|run| {
      GraphemeClusterSegmenter::new()
        .segment_str(&run.text)
        .skip(1)
        .count()
    })
    .sum::<usize>();
  if grapheme_count < 2 {
    ParagraphLineAdjustment::None
  } else {
    ParagraphLineAdjustment::Grapheme {
      extra_per_gap: extra_pt / (grapheme_count - 1) as f32,
      count: grapheme_count,
    }
  }
}

fn right_edge_line_spaces(line: &TextLine<'_>) -> usize {
  let mut count = 0;
  for run in line.runs.iter().rev() {
    let visible = if run
      .style
      .resolved_bidi_level
      .is_some_and(|level| level % 2 == 1)
    {
      run.text.trim_start_matches(' ')
    } else {
      run.text.trim_end_matches(' ')
    };
    count += run.text.len() - visible.len();
    if !visible.is_empty() {
      break;
    }
  }
  count
}

// A centered text body is positioned once from its widest line. PowerPoint
// retains the column's sub-master remainder and half an unpaired 1/200 pt
// text step. Mixed paragraph alignments use the full column origin.
fn text_body_center_offset(column_width: f32, widest_steps: Option<i64>) -> f32 {
  let fitted = (column_width * 8.0).floor() / 8.0;
  let scale = crate::text_metrics::POWERPOINT_TEXT_STEPS_PER_POINT;
  let half_step = widest_steps.map_or(0.0, |width| {
    (((fitted * scale).round() as i64 - width) % 2) as f32 / (2.0 * scale)
  });
  (column_width - fitted) / 2.0 + half_step
}

fn paragraph_alignment_offset(
  column_width: f32,
  margins: [f32; 2],
  line_width: f32,
  center_offset_pt: f32,
  diagram_font_cell: bool,
  alignment: a::TextAlignmentTypeValues,
  word_wrap: bool,
) -> f32 {
  use a::TextAlignmentTypeValues::{Center, Right};

  if !matches!(alignment, Center | Right) {
    return powerpoint_printer_edge(margins[0], f64::round);
  }
  let dots_per_pt = units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH;
  // Convert the fitted eighths before dividing. Scaling by a rounded
  // reciprocal can drop a half-dot tie just below the printer boundary.
  let dots = |pt: f32| (pt * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round();
  let leading = dots(margins[0]);

  // PowerPoint fits the column in whole master units (1/8 pt), then subtracts
  // the margins and advance in whole printer dots. Centering also centers that
  // fitted column in the original frame, retaining the sub-master remainder.
  // SmartArt measures the inset column directly in printer dots. Its
  // centered lines retain the inset origin without a master-unit offset.
  let (fitted_column, center_offset_pt) = if diagram_font_cell {
    (column_width, 0.0)
  } else {
    ((column_width * 8.0).floor() / 8.0, center_offset_pt)
  };
  let available = (dots(fitted_column) - leading - dots(margins[1])).max(0.0);
  let slack = available - dots(line_width);
  if alignment == Center {
    center_offset_pt + (leading + (slack / 2.0).trunc()) / dots_per_pt
  } else {
    (leading + if word_wrap { slack.max(0.0) } else { slack }) / dots_per_pt
  }
}

#[derive(Clone, Copy)]
struct TextItemPlacement {
  x_pt: f32,
  y_pt: f32,
  line_height_pt: f32,
  rotation_center_pt: Option<(f32, f32)>,
  paragraph_bidi: bool,
}

fn push_text_item(
  items: &mut Vec<PageItem>,
  placement: TextItemPlacement,
  text: String,
  style: TextStyle,
  hyperlink_url: Option<String>,
) {
  // A hyperlink is one semantic PDF link span even when its DrawingML text is
  // split across several same-style runs. Let the PDF adapter coalesce those
  // runs; preserving each whitespace-only hyperlink run independently makes
  // extraction and link text ordering diverge from the visible line.
  let preserve_text_portion = hyperlink_url.is_none();
  items.push(PageItem::Text(TextItem {
    x_pt: placement.x_pt,
    y_pt: placement.y_pt,
    line_height_pt: placement.line_height_pt,
    drawingml_text_effect_anchor: None,
    paint_clip: None,
    page_culling_bounds: None,
    discard_if_horizontally_clipped: false,
    text,
    style: Box::new(style),
    rotation_center_pt: placement.rotation_center_pt,
    hyperlink_url,
    form_widget_id: None,
    paragraph_bidi: placement.paragraph_bidi,
    // DrawingML run boundaries are layout boundaries in PowerPoint's PDF
    // output, even when adjacent runs share formatting. Preserve them so the
    // PDF adapter does not reshape across rPr/field boundaries and introduce
    // cross-run kerning or cumulative positioning drift.
    preserve_text_portion,
    pdf_text_segmentation: PdfTextSegmentation::Line,
    source_path: Vec::new(),
  }));
}

fn push_printer_text_portions(
  items: &mut Vec<PageItem>,
  mut placement: TextItemPlacement,
  text: &str,
  style: &TextStyle,
  hyperlink_url: Option<String>,
) {
  let plain_text = hyperlink_url.is_none()
    && !placement.paragraph_bidi
    && style.symbol_font_family.is_none()
    && style.rotation_deg == 0.0
    && !style.underline
    && !style.strikethrough
    && style.highlight.is_none()
    && !style.pdf_glyph_outlines
    && style.drawingml_text_static3d.is_none();
  // A nonbreaking space advances the printer cursor but has no independent
  // ink or shadow. Preserve it when a decoration or link needs its cell.
  if plain_text && text.starts_with('\u{a0}') && text.chars().all(|ch| ch == '\u{a0}') {
    return;
  }
  use crate::text_layout::{drawingml_printer_text_portions, is_drawingml_printer_dash};
  let Some(mut cells) = style
    .semantic_character_advances_pt
    .as_deref()
    .filter(|cells| {
      plain_text
        && (text.starts_with(' ') || text.contains(is_drawingml_printer_dash))
        && cells.len() == text.chars().count()
    })
  else {
    push_text_item(
      items,
      placement,
      text.to_owned(),
      style.clone(),
      hyperlink_url,
    );
    return;
  };

  // PowerPoint emits a separate foreground and shadow for each group of
  // identical hyphen-minus, nonbreaking hyphens, en dashes or em dashes in a
  // Latin run. Reuse the advances calculated during shaping and line layout.
  let total_cells = cells.len();
  for portion in drawingml_printer_text_portions(text, is_drawingml_printer_dash) {
    let (widths, next_cells) = cells.split_at(portion.chars().count());
    // Leading blanks advance the text origin without extending the shadow.
    // An all-space portion still carries its logical advance.
    let trimmed = portion.trim_start_matches(' ');
    let leading = if trimmed.is_empty() {
      0
    } else {
      portion.len() - trimmed.len()
    };
    let mut part_style = style.clone();
    if widths.len() - leading != total_cells {
      part_style.semantic_character_advances_pt = Some(widths[leading..].into());
    }
    push_text_item(
      items,
      TextItemPlacement {
        x_pt: placement.x_pt + widths[..leading].iter().sum::<f32>(),
        ..placement
      },
      portion[leading..].to_owned(),
      part_style,
      None,
    );
    placement.x_pt += widths.iter().sum::<f32>();
    cells = next_cells;
  }
}

fn push_word_spaced_text_items(
  items: &mut Vec<PageItem>,
  placement: TextItemPlacement,
  text: &str,
  style: &TextStyle,
  hyperlink_url: Option<String>,
  distribution: LineGapDistribution<'_>,
  text_metrics: &mut TextMetrics,
) -> f32 {
  let mut x_pt = placement.x_pt;
  let rtl = style
    .resolved_bidi_level
    .is_some_and(|level| level % 2 == 1);
  let segments = text.split_inclusive(' ');
  let mut place_segment = |segment: &str| {
    let extra = if segment.ends_with(' ') && *distribution.remaining > 0 {
      *distribution.remaining -= 1;
      distribution.extra_per_gap
    } else {
      0.0
    };
    // In an RTL run the trailing logical space precedes the word visually.
    let origin = if rtl { x_pt + extra } else { x_pt };
    push_printer_text_portions(
      items,
      TextItemPlacement {
        x_pt: origin,
        ..placement
      },
      segment,
      style,
      hyperlink_url.clone(),
    );
    x_pt += text_metrics.measure_text(segment, style) + extra;
  };
  if rtl {
    segments.rev().for_each(&mut place_segment);
  } else {
    segments.for_each(&mut place_segment);
  }
  x_pt
}

struct LineGapDistribution<'a> {
  extra_per_gap: f32,
  remaining: &'a mut usize,
}

fn push_grapheme_distributed_text_items(
  items: &mut Vec<PageItem>,
  placement: TextItemPlacement,
  text: &str,
  style: &TextStyle,
  hyperlink_url: Option<String>,
  distribution: LineGapDistribution<'_>,
  text_metrics: &mut TextMetrics,
) -> f32 {
  let mut x_pt = placement.x_pt;
  let mut start = 0usize;
  for end in GraphemeClusterSegmenter::new().segment_str(text).skip(1) {
    let segment = &text[start..end];
    push_printer_text_portions(
      items,
      TextItemPlacement { x_pt, ..placement },
      segment,
      style,
      hyperlink_url.clone(),
    );
    x_pt += text_metrics.measure_text(segment, style);
    *distribution.remaining = (*distribution.remaining).saturating_sub(1);
    if *distribution.remaining > 0 {
      x_pt += distribution.extra_per_gap;
    }
    start = end;
  }
  x_pt
}

fn is_drawingml_symbol_char(ch: char) -> bool {
  matches!(ch, '\u{f000}'..='\u{f0ff}')
}

fn bullet_graphic_item(
  bullet: &BulletDisplay,
  image_resources: Option<&HashMap<String, ImageResource>>,
  origin: (f32, f32),
  size: (f32, f32),
  shape_hyperlink_url: Option<&str>,
) -> Option<ImageItem> {
  let relationship_id = bullet.picture_relationship_id.as_deref()?;
  let resource = image_resources?.get(relationship_id)?;
  Some(ImageItem {
    x_pt: origin.0,
    y_pt: origin.1,
    width_pt: size.0,
    height_pt: size.1,
    crop: ImageCrop::default(),
    clip_path: Vec::new(),
    rotation_deg: 0.0,
    flip_horizontal: false,
    flip_vertical: false,
    data: resource.data.clone(),
    content_type: resource.content_type.clone(),
    blip_compression_state: common::BlipCompressionState::NotApplicable,
    metafile_monochrome_dib_palette_override: resource.monochrome_dib_palette_override,
    metafile_background_color: None,
    metafile_external_header: None,
    metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
    metafile_semantic_text_includes_raster_backdrop: false,
    alt_text: None,
    hyperlink_url: shape_hyperlink_url.map(ToString::to_string),
    floating: false,
    behind_text: false,
  })
}

fn picture_bullet_overhang(style: &TextStyle, height: f32, metrics: &mut TextMetrics) -> f32 {
  let dots = units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH;
  let ppem = (style.font_size_pt * dots).round();
  let Some(cell) = metrics.windows_cell_extents(style, Some(ppem), false) else {
    return 0.0;
  };
  // Keep half-dot ties on the lower edge, including negative overhangs.
  picture_bullet_overhang_dots((height * dots).round(), cell.ascent, cell.descent) / dots
}

fn picture_bullet_overhang_dots(height: f32, ascent: f32, descent: f32) -> f32 {
  ((height - ascent + descent) * 0.5).ceil()
}

fn picture_bullet_y_pt(
  line_box_top_pt: f32,
  line_height_pt: f32,
  natural_text_height_pt: f32,
  image_height_pt: f32,
) -> f32 {
  // Proportional spacing changes the resolved line advance independently
  // of the physical text height used to center the image.
  line_box_top_pt + line_height_pt - (natural_text_height_pt + image_height_pt) / 2.0
}

fn paragraph_bullet_x(
  text_x_pt: f32,
  text_width_pt: f32,
  indent_pt: f32,
  bullet_width_pt: f32,
  right_to_left: bool,
) -> f32 {
  if right_to_left {
    // DrawingML marL/indent form a logical leading margin in an RTL
    // paragraph. A -36 pt hanging indent therefore reserves 36 pt to the
    // right of the text; place the bullet against that outer edge.
    text_x_pt + text_width_pt - indent_pt - bullet_width_pt
  } else {
    text_x_pt + indent_pt
  }
}

fn line_height(style: &TextStyle, line_scale: f32) -> f32 {
  style
    .automatic_escapement_font_size_pt
    .or_else(|| {
      style
        .drawingml_text_static3d
        .as_ref()
        .and(style.drawingml_nominal_font_size_pt)
    })
    .unwrap_or(style.font_size_pt)
    * DEFAULT_TEXT_LINE_HEIGHT_SCALE
    * line_scale
}

#[derive(Clone, Copy)]
struct TextBodyLayoutContext<'a> {
  import: &'a PowerPointImport,
  slide: Option<&'a SlidePersist>,
  image_resources: Option<&'a HashMap<String, ImageResource>>,
  frame: TextFrame,
  base_style: &'a TextStyle,
  font_reference: Option<&'a FontStyleReference>,
  table_text_style: Option<&'a TableStyleTextProperties>,
  options: &'a TextLoweringOptions,
  slide_number: i32,
}

struct PreparedParagraph<'a> {
  paragraph_style: ParagraphDisplayStyle,
  inherited_style: TextStyle,
  paragraph_base_style: TextStyle,
  bullet: BulletDisplay,
  character_bullet: Option<(TextStyle, f32)>,
  line_boxes: ParagraphLineBoxes,
  text_segments: Vec<TextLineSegment<'a>>,
}

impl PreparedParagraph<'_> {
  fn edge_spacing(
    &self,
    index: usize,
    count: usize,
    options: &TextLoweringOptions,
    metrics: &mut TextMetrics,
  ) -> [Option<f32>; 2] {
    let sizes = paragraph_edge_spacing_sizes(
      &self.text_segments,
      &self.paragraph_base_style,
      options,
      metrics,
    );
    let style = &self.paragraph_style;
    [
      (index > 0 || options.use_first_last_paragraph_spacing)
        .then(|| style.spacing_points(style.space_before, sizes.first_pt, options)),
      (index + 1 < count || options.use_first_last_paragraph_spacing)
        .then(|| style.spacing_points(style.space_after, sizes.last_pt, options)),
    ]
  }
}

fn prepare_paragraph<'a>(
  context: TextBodyLayoutContext<'_>,
  paragraph: &'a TextParagraph,
  column_width: f32,
  text_metrics: &mut TextMetrics,
) -> PreparedParagraph<'a> {
  let mut paragraph_style = ParagraphDisplayStyle::from_paragraph(paragraph);
  let inherited_style = paragraph_style.inherited_run_style(
    paragraph,
    context.base_style,
    context.import,
    context.slide,
    context.table_text_style,
    context.font_reference,
  );
  let mut paragraph_base_style = inherited_style.clone();
  apply_text_scale(&mut paragraph_base_style, context.options);
  paragraph_style.apply_diagram_autofit_spacing_scale(paragraph, context.options, &inherited_style);
  let mut bullet = paragraph_style.bullet(paragraph);
  bullet.graphic_size_100mm =
    paragraph_graphic_bullet_size_100mm(paragraph, &paragraph_style, &bullet, context);
  let mut line_boxes = paragraph_style.line_boxes(column_width, &bullet, paragraph);
  let mut wrapping_line_boxes = line_boxes;
  let character_bullet = if bullet.is_character()
    && let Some(label) = bullet.label.as_deref()
  {
    let end = paragraph
      .runs
      .iter()
      .position(|run| run.kind == TextRunKind::Break)
      .unwrap_or(paragraph.runs.len());
    let style = paragraph_bullet_style(
      context.import,
      context.slide,
      context.options,
      &paragraph.runs[..end],
      &inherited_style,
      &paragraph_base_style,
      &bullet,
    );
    let label = shared_symbol::font_symbol_transport_text(bullet.font.as_deref(), label);
    let gap = paragraph_style.indent_pt.abs();
    // A missing symbol is an empty bitmap cell with searchable text. Its
    // width comes from the cell, independent of the fallback .notdef.
    let (width, fit_width) = if style.symbol_font_family.is_some()
      && label.contains(is_drawingml_symbol_char)
      && let Some(shaped) = text_metrics.shape_text(label.as_ref(), &style)
      && let [glyph] = shaped.glyphs.as_slice()
      && glyph.glyph_id == 0
    {
      let size = style
        .drawingml_nominal_font_size_pt
        .unwrap_or(style.font_size_pt);
      let cell = crate::text_metrics::powerpoint_master_grid(size);
      (units::quantize_points_to_office_print_grid(cell), cell)
    } else {
      (
        text_metrics.measure_text(label.as_ref(), &style),
        text_metrics.powerpoint_wrap_width_pt(label.as_ref(), &style),
      )
    };
    wrapping_line_boxes.first_bullet_advance_pt = (fit_width - gap).max(0.0);
    // Explicit and default tabs are measured from the paragraph ruler.
    // The marker already consumed part of the distance to the first stop.
    wrapping_line_boxes.first.leading_pt += wrapping_line_boxes.first_bullet_advance_pt;
    line_boxes.first_bullet_advance_pt = (width - gap).max(0.0);
    Some((style, width))
  } else {
    None
  };
  let mut text_segments = layout_paragraph_text_segments(
    TextLineLayoutContext {
      import: context.import,
      slide: context.slide,
      base_style: &inherited_style,
      options: context.options,
      line_boxes: wrapping_line_boxes,
      slide_number: context.slide_number,
      east_asian_line_break: paragraph_style.east_asian_line_break,
      latin_line_break: paragraph_style.latin_line_break,
      default_tab_size_pt: paragraph_style.default_tab_size_pt,
      tab_stops: &paragraph_style.tab_stops,
      hanging_punctuation: paragraph_style.hanging_punctuation,
      paragraph_right_to_left: paragraph_style.right_to_left,
    },
    paragraph,
    text_metrics,
  );
  // The paragraph height and the painted lines use the same resolved faces.
  for line in text_segments
    .iter_mut()
    .flat_map(|segment| &mut segment.lines)
  {
    reorder_text_line_bidi(line, paragraph_style.right_to_left, text_metrics);
  }
  // Only the last physical line owns the paragraph mark. It does not
  // paint, but its alignment cell contributes to fitting and anchoring.
  if context.options.diagram_font_cell
    && let Some(end) = paragraph.end_paragraph_run_properties.as_deref()
    && let Some(line) = text_segments
      .last_mut()
      .and_then(|segment| segment.lines.last_mut())
    && line
      .runs
      .iter()
      .all(|run| run.math.is_none() && run.style.baseline_shift_pt == 0.0)
    && let Some(mark) = paragraph_mark_style(
      context.import,
      context.slide,
      end.into(),
      &inherited_style,
      line,
    )
    && let ParagraphLineSpacing::Percent(_) = paragraph_style.line_spacing
  {
    let mark_cell = DiagramFontCell::new(&mark, text_metrics);
    let combined = line.runs.iter().fold(mark_cell, |cell, run| {
      cell.union(DiagramFontCell::new(&run.style, text_metrics))
    });
    line.diagram_mark_cell = Some(combined);
  }
  PreparedParagraph {
    paragraph_style,
    inherited_style,
    paragraph_base_style,
    bullet,
    character_bullet,
    line_boxes,
    text_segments,
  }
}

fn add_paragraph_height(
  height: &mut f32,
  prepared: &PreparedParagraph<'_>,
  paragraph_index: usize,
  paragraph_count: usize,
  options: &TextLoweringOptions,
  text_metrics: &mut TextMetrics,
) {
  let PreparedParagraph {
    paragraph_style,
    paragraph_base_style,
    text_segments,
    ..
  } = prepared;
  let [before, after] =
    prepared.edge_spacing(paragraph_index, paragraph_count, options, text_metrics);
  *height += before.unwrap_or_default();
  let mut lines = text_segments.iter().flat_map(|segment| &segment.lines);
  let final_line = (paragraph_index + 1 == paragraph_count
    && matches!(
      options.fitted_line_spacing(paragraph_style.line_spacing).0,
      ParagraphLineSpacing::Percent(ratio)
        if (options.diagram_font_cell && ratio < 1.0)
          || (!options.diagram_font_cell && options.compatible_line_spacing && ratio > 1.0)
    ))
  .then(|| lines.next_back())
  .flatten();
  for line in lines {
    *height += text_line_height(
      line,
      paragraph_style,
      paragraph_base_style,
      options,
      text_metrics,
    );
  }
  if let Some(line) = final_line {
    *height += final_line_height_with_font_descent(
      line,
      paragraph_style,
      paragraph_base_style,
      options,
      text_metrics,
    );
  }
  *height += after.unwrap_or_default();
}

fn clipped_text_body_height(
  frame: TextFrame,
  options: &TextLoweringOptions,
  paragraphs: &[PreparedParagraph<'_>],
  metrics: &mut TextMetrics,
) -> f32 {
  let (mut cursor, _) = TextCursor::anchored(frame, frame.y_pt, options);
  let mut height_pt = 0.0_f32;
  let mut first = true;
  for (index, paragraph) in paragraphs.iter().enumerate() {
    let [before, after] = paragraph.edge_spacing(index, paragraphs.len(), options, metrics);
    if let Some(before) = before {
      cursor.y_pt += before;
      advance_text_column_if_needed(&mut cursor, frame, *options, 0.0);
    }
    for line in paragraph
      .text_segments
      .iter()
      .flat_map(|segment| &segment.lines)
    {
      let line_height = text_line_height(
        line,
        &paragraph.paragraph_style,
        &paragraph.paragraph_base_style,
        options,
        metrics,
      );
      if !cursor.place_line(frame, *options, line_height, first) {
        return height_pt;
      }
      first = false;
      cursor.y_pt += line_height;
      height_pt = height_pt.max(cursor.y_pt - frame.y_pt);
      advance_text_column_if_needed(&mut cursor, frame, *options, 0.0);
    }
    if let Some(after) = after {
      cursor.y_pt += after;
      height_pt = height_pt.max(cursor.y_pt - frame.y_pt);
      advance_text_column_if_needed(&mut cursor, frame, *options, 0.0);
    }
  }
  // The tallest column establishes one common anchor across the text box.
  height_pt
}

fn estimate_wrapped_text_body_height(
  context: TextBodyLayoutContext<'_>,
  paragraphs: &[TextParagraph],
  text_metrics: &mut TextMetrics,
) -> f32 {
  let column_width = context.options.column_width(context.frame).max(1.0);
  let mut height = 0.0;
  for (index, paragraph) in paragraphs.iter().enumerate() {
    let prepared = prepare_paragraph(context, paragraph, column_width, text_metrics);
    add_paragraph_height(
      &mut height,
      &prepared,
      index,
      paragraphs.len(),
      context.options,
      text_metrics,
    );
  }
  height
}

struct PreparedTextBody<'a> {
  paragraphs: Vec<PreparedParagraph<'a>>,
  height_pt: f32,
  center_offset_pt: f32,
  anchored_block: Option<AnchoredTextBlock>,
}

fn prepare_text_body<'a>(
  context: TextBodyLayoutContext<'_>,
  source_paragraphs: &'a [TextParagraph],
  anchor: a::TextAnchoringTypeValues,
  text_metrics: &mut TextMetrics,
  advance_grid: PowerPointAdvanceGrid,
) -> PreparedTextBody<'a> {
  let column_width = context.options.column_width(context.frame);
  let mut paragraphs = Vec::with_capacity(source_paragraphs.len());
  let mut height_pt = 0.0;
  let needs_height = anchor != a::TextAnchoringTypeValues::Top || context.options.diagram_font_cell;
  let centers_block = context.options.centers_text_block();
  let mut centered = true;
  let mut widest_pt = f32::NEG_INFINITY;
  let mut widest_steps = None;
  let mut centered_wrap_space = 0.0;
  let scale = crate::text_metrics::POWERPOINT_TEXT_STEPS_PER_POINT;
  for (index, paragraph) in source_paragraphs.iter().enumerate() {
    let mut prepared = prepare_paragraph(context, paragraph, column_width, text_metrics);
    if needs_height && column_width >= 1.0 {
      add_paragraph_height(
        &mut height_pt,
        &prepared,
        index,
        source_paragraphs.len(),
        context.options,
        text_metrics,
      );
    }
    let style = &prepared.paragraph_style;
    let baseline_aligned = matches!(
      style.font_alignment,
      a::TextFontAlignmentValues::Automatic | a::TextFontAlignmentValues::Baseline
    );
    let compatible_printer_cell = context.options.compatible_line_spacing
      && !context.options.diagram_font_cell
      && matches!(
        context.options.fitted_line_spacing(style.line_spacing).0,
        ParagraphLineSpacing::Default | ParagraphLineSpacing::Percent(1.0)
      );
    let alignment = if context.options.anchor_center && !centers_block {
      a::TextAlignmentTypeValues::Center
    } else {
      style.alignment
    };
    for (segment_index, segment) in prepared.text_segments.iter_mut().enumerate() {
      let line_count = segment.lines.len();
      for (line_index, line) in segment.lines.iter_mut().enumerate() {
        let master_width_steps =
          character_spacing::realize_paint_advances(line, text_metrics, advance_grid);
        if baseline_aligned
          && master_width_steps.is_none()
          && line.runs.iter().any(|run| {
            (style.right_to_left && run.style.office_text_array && !run.text.trim().is_empty())
              || (compatible_printer_cell && uses_arabic_printer_cell(&run.style))
          })
        {
          // Arabic portions can enter a printer cell in an LTR paragraph.
          // Replay the shared baseline while preserving the shaped advances.
          for run in line
            .runs
            .iter_mut()
            .filter(|run| !run.style.office_text_array)
          {
            run.style.powerpoint_device_baseline = true;
          }
        }
        centered &=
          math_line_alignment(line).unwrap_or(alignment) == a::TextAlignmentTypeValues::Center;
        if centered || centers_block {
          let leading = prepared
            .line_boxes
            .for_line(segment_index == 0 && line_index == 0, line.after_hard_break)
            .leading_pt;
          let trailing_width = if centers_block && context.options.preserve_warp_trailing_spaces {
            text_line_ltr_tail_width(line, text_metrics)
          } else {
            0.0
          };
          let margins = leading + style.right_margin_pt + trailing_width;
          let steps = master_width_steps.map(|n| n + (margins * scale).round() as i64);
          // For centered Western text in an RTL paragraph PowerPoint
          // includes a soft wrap's separating blanks when anchoring the
          // widest line. The same origin applies to all lines in the box.
          let wrap_space = if centered
            && style.right_to_left
            && context.options.word_wrap
            && line_index + 1 < line_count
            && !context.options.preserve_warp_trailing_spaces
            && line.runs.iter().all(|r| {
              r.style
                .resolved_bidi_level
                .is_none_or(|level| level % 2 == 0)
            }) {
            text_line_ltr_tail_width(line, text_metrics)
          } else {
            0.0
          };
          let occupied = steps.map_or(line.width_pt + margins, |n| n as f32 / scale) + wrap_space;
          if occupied > widest_pt {
            widest_pt = occupied;
            widest_steps = steps;
            centered_wrap_space = wrap_space;
          }
        }
      }
    }
    paragraphs.push(prepared);
  }
  // Height estimation uses a one-point minimum column even for a collapsed
  // frame. Painting retains the actual column width in that uncommon case.
  if needs_height && column_width < 1.0 {
    height_pt = estimate_wrapped_text_body_height(context, source_paragraphs, text_metrics);
  }
  if context.options.clip_vertical_overflow && height_pt > context.frame.height_pt {
    height_pt = clipped_text_body_height(context.frame, context.options, &paragraphs, text_metrics);
  }
  // Anchor the block after wrapping. Each paragraph aligns its own lines
  // within the width occupied by the widest line and its margins.
  let anchored_block =
    (centers_block && !centered && widest_pt.is_finite()).then(|| AnchoredTextBlock {
      offset_pt: paragraph_alignment_offset(
        column_width,
        [0.0, 0.0],
        widest_pt,
        text_body_center_offset(column_width, widest_steps),
        context.options.diagram_font_cell,
        a::TextAlignmentTypeValues::Center,
        context.options.word_wrap,
      ),
      width_pt: widest_pt,
    });
  let center_offset_pt = match anchored_block {
    Some(block) => text_body_center_offset(block.width_pt, widest_steps),
    None if centered => {
      text_body_center_offset(column_width, widest_steps) - centered_wrap_space / 2.0
    }
    None => 0.0,
  };
  PreparedTextBody {
    paragraphs,
    height_pt,
    center_offset_pt,
    anchored_block,
  }
}

fn presentation_slide_number(import: &PowerPointImport, page_index: usize) -> i32 {
  import
    .first_slide_number
    .saturating_add(i32::try_from(page_index).unwrap_or(i32::MAX))
}

fn presentation_field_text<'a>(
  run: &'a TextRun,
  slide_number: i32,
  field_update_datetime: Option<FieldUpdateDateTime>,
  field_format_locale: Option<&str>,
  language: Option<&str>,
) -> Cow<'a, str> {
  if run.kind != TextRunKind::Field {
    return Cow::Borrowed(&run.text);
  }
  let Some(field_type) = run.field_type.as_deref() else {
    return Cow::Borrowed(&run.text);
  };
  if field_type.eq_ignore_ascii_case("slidenum") {
    return Cow::Owned(slide_number.to_string());
  }
  let Some(value) = field_update_datetime else {
    return Cow::Borrowed(&run.text);
  };
  let language = language.or(field_format_locale);
  format_presentation_date_time_field(field_type, language, value)
    .map(Cow::<str>::Owned)
    .unwrap_or_else(|| Cow::Borrowed(run.text.as_str()))
}

fn presentation_field_may_generate_text(import: &PowerPointImport, run: &TextRun) -> bool {
  if run.kind != TextRunKind::Field {
    return false;
  }
  run.field_type.as_deref().is_some_and(|field_type| {
    field_type.eq_ignore_ascii_case("slidenum")
      || (import.field_update_datetime.is_some()
        && presentation_date_time_field_is_reserved(field_type))
  })
}

fn presentation_date_time_field_is_reserved(field_type: &str) -> bool {
  matches!(
    field_type.to_ascii_lowercase().as_str(),
    "datetime"
      | "datetime1"
      | "datetime2"
      | "datetime3"
      | "datetime4"
      | "datetime5"
      | "datetime6"
      | "datetime7"
      | "datetime8"
      | "datetime9"
      | "datetime10"
      | "datetime11"
      | "datetime12"
      | "datetime13"
  )
}

pub(super) fn format_presentation_date_time_field(
  field_type: &str,
  language: Option<&str>,
  value: FieldUpdateDateTime,
) -> Option<String> {
  // ISO/IEC 29500-1 §20.1.5.2 reserves datetime and datetime1..13 for
  // periodically refreshed DrawingML fields. PowerPoint takes the formatting
  // locale from a:fld/a:rPr/@lang (numfmt.pptx demonstrates en-US and en-IN in
  // one package). The reserved type selects an Office semantic shape; ICU owns
  // locale order, names, digits, and day periods. LibreOffice maps datetime3
  // and datetime4 to the same locale-long date shape, which also matches the
  // en-IN cached counterexample where datetime4 is day-month-year.
  match field_type.to_ascii_lowercase().as_str() {
    "datetime" | "datetime1" => field_datetime::format_office_short_date(language, value),
    "datetime2" => field_datetime::format_office_long_date(language, value, true),
    "datetime3" | "datetime4" => field_datetime::format_office_long_date(language, value, false),
    "datetime5" => field_datetime::format_date_time_picture("dd-MMM-yy", language, value),
    "datetime6" => field_datetime::format_date_time_picture("MMMM yy", language, value),
    "datetime7" => field_datetime::format_date_time_picture("MMM-yy", language, value),
    "datetime8" | "datetime9" => {
      let time_picture = if field_type.eq_ignore_ascii_case("datetime8") {
        "h:mm am/pm"
      } else {
        "h:mm:ss am/pm"
      };
      Some(format!(
        "{} {}",
        field_datetime::format_office_short_date(language, value)?,
        field_datetime::format_date_time_picture(time_picture, language, value)?
      ))
    }
    "datetime10" => field_datetime::format_date_time_picture("H:mm", language, value),
    "datetime11" => field_datetime::format_date_time_picture("H:mm:ss", language, value),
    "datetime12" => field_datetime::format_date_time_picture("h:mm am/pm", language, value),
    "datetime13" => field_datetime::format_date_time_picture("h:mm:ss am/pm", language, value),
    _ => None,
  }
}

fn advance_text_column_if_needed(
  cursor: &mut TextCursor,
  frame: TextFrame,
  options: TextLoweringOptions,
  next_line_height_pt: f32,
) {
  if options.column_count <= 1
    || cursor.y_pt + next_line_height_pt <= frame.y_pt + frame.height_pt
    // An oversized line must start in the current empty column; moving it
    // would just leave that column blank without making the line fit.
    || cursor.y_pt <= frame.y_pt
  {
    return;
  }
  if cursor.column_index + 1 >= options.column_count {
    return;
  }
  cursor.column_index += 1;
  cursor.y_pt = frame.y_pt;
}

fn math_line_alignment(line: &TextLine<'_>) -> Option<a::TextAlignmentTypeValues> {
  if line
    .runs
    .iter()
    .any(|run| run.math.is_none() && !run.text.trim().is_empty())
  {
    return None;
  }
  line
    .runs
    .iter()
    .find_map(|run| run.math.as_ref())
    .map(|math| match math.alignment {
      ooxmlsdk::schemas::m::JustificationValues::Left => a::TextAlignmentTypeValues::Left,
      ooxmlsdk::schemas::m::JustificationValues::Right => a::TextAlignmentTypeValues::Right,
      ooxmlsdk::schemas::m::JustificationValues::Center
      | ooxmlsdk::schemas::m::JustificationValues::CenterGroup => {
        a::TextAlignmentTypeValues::Center
      }
    })
}

fn text_line_height(
  line: &TextLine<'_>,
  paragraph: &ParagraphDisplayStyle,
  fallback: &TextStyle,
  options: &TextLoweringOptions,
  text_metrics: &mut TextMetrics,
) -> f32 {
  if let Some(cell) = line.diagram_mark_cell {
    return paragraph.line_advance(cell.height, options);
  }
  // ECMA-376 Part 1 §21.1.2.2.5 sizes a populated line from its largest
  // inline item. The paragraph style only supplies the cell for empty lines.
  if line.runs.is_empty() {
    return paragraph.line_height(
      line.empty_style.as_deref().unwrap_or(fallback),
      options,
      text_metrics,
    );
  }
  line.runs.iter().fold(0.0_f32, |height, run| {
    height.max(line_run_height(run, paragraph, options, text_metrics))
  })
}

fn final_line_height_with_font_descent(
  line: &TextLine<'_>,
  paragraph: &ParagraphDisplayStyle,
  fallback: &TextStyle,
  options: &TextLoweringOptions,
  metrics: &mut TextMetrics,
) -> f32 {
  if let Some(cell) = line.diagram_mark_cell {
    let advance = paragraph.line_advance(cell.height, options);
    return cell.baseline(advance) + (cell.height - cell.ascent);
  }
  // The final line retains its cell descent when the host uses an adjusted
  // advance between baselines. This also defines the table's minimum height.
  let mut font_edges = |style: &TextStyle| {
    let shift = style.baseline_shift_pt;
    let descent = if options.diagram_font_cell {
      let cell = DiagramFontCell::new(style, metrics);
      cell.height - cell.ascent
    } else {
      let natural = powerpoint_text_cell_height(style, options.compatible_line_spacing, metrics);
      let baseline = if options.compatible_line_spacing
        && let Some(fraction) = metrics.powerpoint_single_line_ascent_fraction(style, None)
      {
        natural * fraction
      } else {
        raw_baseline_offset(style, natural, metrics) + shift
      };
      natural - baseline
    };
    let advance = paragraph.line_height(style, options, metrics);
    let baseline = paragraph.baseline_offset(style, advance, metrics, options) + shift;
    (baseline, descent - shift)
  };
  if line.runs.is_empty() {
    let (baseline, descent) = font_edges(line.empty_style.as_deref().unwrap_or(fallback));
    return baseline + descent;
  }
  let (baseline, descent) = line
    .runs
    .iter()
    .fold((0.0_f32, 0.0_f32), |(above, below), run| {
      let (run_above, run_below) = match &run.math {
        Some(math) => (math.ascent_pt, math.descent_pt * options.line_scale),
        None => font_edges(&run.style),
      };
      (above.max(run_above), below.max(run_below))
    });
  baseline + descent
}

fn line_run_height(
  run: &TextLineRun<'_>,
  paragraph: &ParagraphDisplayStyle,
  options: &TextLoweringOptions,
  text_metrics: &mut TextMetrics,
) -> f32 {
  run.math.as_ref().map_or_else(
    || paragraph.line_height(&run.style, options, text_metrics),
    |math| (math.ascent_pt + math.descent_pt) * options.line_scale,
  )
}

fn push_office_math_item(
  items: &mut Vec<PageItem>,
  math: &DrawingmlMathLayout,
  x_pt: f32,
  baseline_y_pt: f32,
  options: &TextLoweringOptions,
  hyperlink_url: Option<&str>,
) {
  items.push(PageItem::Image(math.image_item(
    x_pt,
    baseline_y_pt,
    1.0,
    options.rotation_deg,
    options.rotation_center_pt,
    hyperlink_url,
  )));
}

fn push_math_ole_preview_item(
  items: &mut Vec<PageItem>,
  x_pt: f32,
  y_pt: f32,
  width_pt: f32,
  height_pt: f32,
) {
  if width_pt <= f32::EPSILON || height_pt <= f32::EPSILON {
    return;
  }
  let Some(data) = transparent_png_1x1() else {
    return;
  };
  items.push(PageItem::Image(ImageItem {
    x_pt,
    y_pt,
    width_pt,
    height_pt,
    crop: ImageCrop::default(),
    clip_path: Vec::new(),
    rotation_deg: 0.0,
    flip_horizontal: false,
    flip_vertical: false,
    data,
    content_type: Some("image/png".to_string()),
    blip_compression_state: common::BlipCompressionState::NotApplicable,
    metafile_monochrome_dib_palette_override: None,
    metafile_background_color: None,
    metafile_external_header: None,
    metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
    metafile_semantic_text_includes_raster_backdrop: false,
    alt_text: None,
    hyperlink_url: None,
    floating: false,
    behind_text: false,
  }));
}

fn transparent_png_1x1() -> Option<Bytes> {
  let mut output = Vec::new();
  let encoder = PngEncoder::new(Cursor::new(&mut output));
  encoder
    .write_image(&[0, 0, 0, 0], 1, 1, ColorType::Rgba8.into())
    .ok()?;
  Some(output.into())
}

#[derive(Clone, Debug)]
struct ParagraphDisplayStyle {
  left_margin_pt: f32,
  right_margin_pt: f32,
  indent_pt: f32,
  alignment: a::TextAlignmentTypeValues,
  right_to_left: bool,
  east_asian_line_break: bool,
  latin_line_break: bool,
  default_tab_size_pt: f32,
  tab_stops: Vec<ParagraphTabStop>,
  hanging_punctuation: bool,
  font_alignment: a::TextFontAlignmentValues,
  line_spacing: ParagraphLineSpacing,
  space_before: ParagraphSpacing,
  space_after: ParagraphSpacing,
  bullet: BulletDisplay,
  master_default_run_properties: Option<Box<a::DefaultRunProperties>>,
  text_default_run_properties: Option<Box<a::DefaultRunProperties>>,
  direct_default_run_properties: Option<Box<a::DefaultRunProperties>>,
}

#[derive(Clone, Copy, Debug)]
struct ParagraphTabStop {
  position_pt: f32,
  alignment: a::TextTabAlignmentValues,
}

#[derive(Clone, Debug, Default)]
struct BulletDisplay {
  label: Option<String>,
  auto_number: Option<AutoNumberBullet>,
  font: Option<String>,
  color: Option<Color>,
  picture_relationship_id: Option<String>,
  size: BulletSize,
  graphic_size_100mm: Option<(i32, i32)>,
  disabled: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AutoNumberBullet {
  scheme: a::TextAutoNumberSchemeValues,
  start_at: Option<i32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AutoNumberCounter {
  scheme: a::TextAutoNumberSchemeValues,
  start: i32,
  value: i32,
}

#[derive(Default)]
struct AutoNumberingState {
  levels: [Option<AutoNumberCounter>; 9],
}

impl BulletDisplay {
  fn graphic_size_pt(&self) -> Option<(f32, f32)> {
    let (width, height) = self.graphic_size_100mm?;
    let points = |mm100| sdk_units::mm100_to_points100(i64::from(mm100)) as f32 / 100.0;
    Some((points(width), points(height)))
  }

  fn is_character(&self) -> bool {
    self.label.is_some() && self.auto_number.is_none() && self.picture_relationship_id.is_none()
  }
}

impl AutoNumberingState {
  fn resolve(&mut self, paragraph: &TextParagraph, bullet: &mut BulletDisplay) {
    if !paragraph_has_printable_run(paragraph) {
      return;
    }

    let level = usize::from(paragraph.level.unwrap_or(0).min(8));
    let Some(auto_number) = bullet.auto_number else {
      self.levels[level] = None;
      return;
    };

    // ECMA-376 Part 1, 21.1.2.4.1: automatic numbering is based on
    // buAutoNum attributes and paragraph level. Its level 0/1/0 example
    // advances as 1, 1, 2, so each level owns an independent sequence.
    // The default startAt is 1. An omitted start therefore continues an
    // explicit 1, and starts a new sequence after any other start value.
    let start = auto_number.start_at.unwrap_or(1);
    let value = self.levels[level]
      .filter(|counter| counter.scheme == auto_number.scheme && counter.start == start)
      .map_or(start, |counter| counter.value.saturating_add(1));
    self.levels[level] = Some(AutoNumberCounter {
      scheme: auto_number.scheme,
      start,
      value,
    });
    self.levels[level + 1..].fill(None);
    bullet.label = Some(format_auto_number(auto_number.scheme, value));
  }
}

fn paragraph_has_printable_run(paragraph: &TextParagraph) -> bool {
  paragraph.runs.iter().any(|run| {
    !run.text.is_empty() && !matches!(run.kind, TextRunKind::Break | TextRunKind::Placeholder)
  })
}

fn apply_empty_paragraph_end_run_font_size(paragraph: &TextParagraph, style: &mut TextStyle) {
  let Some(font_size) = paragraph
    .end_paragraph_run_properties
    .as_deref()
    .and_then(|properties| properties.font_size)
  else {
    return;
  };
  if paragraph_has_printable_run(paragraph)
    || paragraph
      .runs
      .iter()
      .any(|run| run.kind == TextRunKind::Break)
  {
    return;
  }
  // endParaRPr is the persisted insertion style after a paragraph. For an
  // empty paragraph it is also the only authored character size available
  // to determine that paragraph's line box. PowerPoint uses it before
  // applying body-level autofit and line-spacing percentages.
  let font_size_pt = ooxmlsdk::units::drawingml_text_size_to_points(font_size) as f32;
  style.font_size_pt = font_size_pt;
  style.drawingml_nominal_font_size_pt = Some(font_size_pt);
}

fn format_auto_number(scheme: a::TextAutoNumberSchemeValues, value: i32) -> String {
  use a::TextAutoNumberSchemeValues as Scheme;

  let value = value.max(1);
  match scheme {
    Scheme::AlphaLowerCharacterParenBoth => format!("({})", alpha_number(value, false)),
    Scheme::AlphaUpperCharacterParenBoth => format!("({})", alpha_number(value, true)),
    Scheme::AlphaLowerCharacterParenR => format!("{})", alpha_number(value, false)),
    Scheme::AlphaUpperCharacterParenR => format!("{})", alpha_number(value, true)),
    Scheme::AlphaLowerCharacterPeriod => format!("{}.", alpha_number(value, false)),
    Scheme::AlphaUpperCharacterPeriod => format!("{}.", alpha_number(value, true)),
    Scheme::ArabicParenBoth => format!("({value})"),
    Scheme::ArabicParenR => format!("{value})"),
    Scheme::ArabicPeriod => format!("{value}."),
    Scheme::ArabicPlain => value.to_string(),
    Scheme::Hebrew2Minus => {
      // PowerPoint's Hebrew list adds a tav for each complete alphabet.
      // The numbering cycle restarts at 393. Keep the suffix in logical
      // order and let the paragraph's bidi level position it on the left.
      const LETTERS: &[char] = &[
        'א', 'ב', 'ג', 'ד', 'ה', 'ו', 'ז', 'ח', 'ט', 'י', 'כ', 'ל', 'מ', 'נ', 'ס', 'ע', 'פ', 'צ',
        'ק', 'ר', 'ש', 'ת',
      ];
      let index = (value as usize - 1) % 392;
      format!(
        "{}{}-",
        "ת".repeat(index / LETTERS.len()),
        LETTERS[index % LETTERS.len()]
      )
    }
    Scheme::RomanLowerCharacterParenBoth => format!("({})", roman_number(value, false)),
    Scheme::RomanUpperCharacterParenBoth => format!("({})", roman_number(value, true)),
    Scheme::RomanLowerCharacterParenR => format!("{})", roman_number(value, false)),
    Scheme::RomanUpperCharacterParenR => format!("{})", roman_number(value, true)),
    Scheme::RomanLowerCharacterPeriod => format!("{}.", roman_number(value, false)),
    Scheme::RomanUpperCharacterPeriod => format!("{}.", roman_number(value, true)),
    Scheme::EastAsianJapaneseKoreanPeriod => format!("{}.", east_asian_number(value)),
    Scheme::EastAsianJapaneseKoreanPlain => east_asian_number(value),
    // The remaining schemes require locale-specific numeral systems or
    // symbol-font mappings. Keep the prior visible fallback until each has
    // equivalent source evidence and corpus coverage.
    _ => format!("{value}."),
  }
}

fn alpha_number(value: i32, uppercase: bool) -> String {
  // ECMA-376 Part 1, 21.1.2.4.1 explicitly maps 27 to "aa" and 53 to
  // "aaa": PowerPoint repeats a letter rather than using spreadsheet-style
  // base-26 lettering.
  let zero_based = value.max(1) as usize - 1;
  let character = if uppercase { b'A' } else { b'a' } + (zero_based % 26) as u8;
  std::iter::repeat_n(char::from(character), zero_based / 26 + 1).collect()
}

fn roman_number(value: i32, uppercase: bool) -> String {
  const TOKENS: &[(i32, &str)] = &[
    (1000, "M"),
    (900, "CM"),
    (500, "D"),
    (400, "CD"),
    (100, "C"),
    (90, "XC"),
    (50, "L"),
    (40, "XL"),
    (10, "X"),
    (9, "IX"),
    (5, "V"),
    (4, "IV"),
    (1, "I"),
  ];
  let mut remainder = value.max(1);
  let mut result = String::new();
  for &(unit, token) in TOKENS {
    while remainder >= unit {
      result.push_str(token);
      remainder -= unit;
    }
  }
  if uppercase {
    result
  } else {
    result.to_lowercase()
  }
}

fn east_asian_number(value: i32) -> String {
  // ea1JpnKorPlain and ea1JpnKorPeriod substitute each decimal digit.
  // PowerPoint uses the white circle (U+25CB) for zero.
  const DIGITS: [char; 10] = ['○', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
  value
    .max(1)
    .to_string()
    .bytes()
    .map(|digit| DIGITS[usize::from(digit - b'0')])
    .collect()
}

#[derive(Clone, Copy, Debug, Default)]
enum BulletSize {
  #[default]
  FollowText,
  Percent(f32),
  Points100(i32),
}

fn apply_character_bullet_size(style: &mut TextStyle, size: BulletSize) {
  let nominal = match size {
    BulletSize::FollowText => return,
    BulletSize::Percent(percent) => {
      style
        .drawingml_nominal_font_size_pt
        .unwrap_or(style.font_size_pt)
        * percent
        / 100.0
    }
    BulletSize::Points100(points100) => {
      let points = sdk_units::points100_to_points(points100) as f32;
      // Fixed-size character bullets realize whole points before the printer
      // grid: 25.45 pt still paints at 24.96 pt, 25.50 pt at 26.04 pt.
      if style.drawingml_character_bullet {
        points.round()
      } else {
        points
      }
    }
  };
  style.font_size_pt = units::quantize_points_to_office_print_grid(nominal);
  style.drawingml_nominal_font_size_pt = Some(nominal);
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) enum ParagraphSpacing {
  #[default]
  Zero,
  Percent(f32),
  Points(f32),
}

impl ParagraphSpacing {
  pub(super) fn points(self, font_size_pt: f32) -> f32 {
    match self {
      Self::Zero => 0.0,
      Self::Percent(ratio) => font_size_pt * ratio,
      // PowerPoint realizes each fixed paragraph gap in whole points.
      // A 0.50 pt after-gap and a 0.50 pt before-gap add one point each.
      Self::Points(points) => points.round(),
    }
  }
}

impl Default for ParagraphDisplayStyle {
  fn default() -> Self {
    Self {
      left_margin_pt: 0.0,
      right_margin_pt: 0.0,
      indent_pt: 0.0,
      alignment: a::TextAlignmentTypeValues::Left,
      right_to_left: false,
      // MS-OI29500 §21.1.2.4.13 records the actual Office defaults: East
      // Asian kinsoku is enabled and emergency Latin word breaking is not.
      east_asian_line_break: true,
      latin_line_break: false,
      // MS-OI29500 §21.1.2.4.13: Office uses 914400 EMU (72 pt) when
      // defTabSz is omitted.
      default_tab_size_pt: 72.0,
      tab_stops: Vec::new(),
      hanging_punctuation: true,
      // ECMA-376 Part 1 §21.1.2.2.7: omitted fontAlgn implies base.
      font_alignment: a::TextFontAlignmentValues::Baseline,
      line_spacing: ParagraphLineSpacing::Default,
      space_before: ParagraphSpacing::Zero,
      space_after: ParagraphSpacing::Zero,
      bullet: BulletDisplay::default(),
      master_default_run_properties: None,
      text_default_run_properties: None,
      direct_default_run_properties: None,
    }
  }
}

fn paragraph_tab_stops(source: &a::TabStopList) -> Vec<ParagraphTabStop> {
  let mut stops = source
    .tab_stop
    .iter()
    .filter_map(|stop| {
      stop.position.map(|position| ParagraphTabStop {
        position_pt: units::emu_to_points(position.to_emu()),
        alignment: stop.alignment.unwrap_or(a::TextTabAlignmentValues::Left),
      })
    })
    .collect::<Vec<_>>();
  stops.sort_by(|left, right| left.position_pt.total_cmp(&right.position_pt));
  stops
}

fn text_list_default_run_properties(
  style: &TextListParagraphStyle,
) -> Option<Box<a::DefaultRunProperties>> {
  match style {
    TextListParagraphStyle::Default(properties) => {
      let mut properties = properties.default_run_properties.clone()?;
      // The effective Latin face comes from the matched level, paragraph
      // or run. PowerPoint does not take a:latin from a:defPPr.
      properties.latin_font = None;
      Some(properties)
    }
    TextListParagraphStyle::Level(level) => Some(Box::new(
      TextListParagraphStyleRef::Level(level)
        .default_run_properties()?
        .clone(),
    )),
  }
}

impl ParagraphDisplayStyle {
  fn from_paragraph(paragraph: &TextParagraph) -> Self {
    let mut style = Self {
      left_margin_pt: units::emu_to_points(i64::from(paragraph.default_left_margin_emu)),
      ..Self::default()
    };
    if let Some(master_style) = &paragraph.master_paragraph_style {
      style.apply_text_list_style(master_style);
      style.master_default_run_properties = text_list_default_run_properties(master_style);
    }
    if let Some(properties) = paragraph.placeholder_paragraph_properties.as_deref() {
      style.apply_paragraph_bullet_properties(properties);
    }
    if let Some(text_style) = &paragraph.text_paragraph_style {
      style.apply_text_list_style(text_style);
      style.text_default_run_properties = text_list_default_run_properties(text_style);
    }
    if let Some(properties) = paragraph.paragraph_properties.as_deref() {
      if let Some(left_margin) = properties.left_margin {
        style.left_margin_pt = units::emu_to_points(i64::from(left_margin));
      }
      if let Some(right_margin) = properties.right_margin {
        style.right_margin_pt = units::emu_to_points(i64::from(right_margin));
      }
      if let Some(indent) = properties.indent {
        style.indent_pt = units::emu_to_points(i64::from(indent));
      }
      if let Some(default_run_properties) = &properties.default_run_properties {
        style.direct_default_run_properties = Some(default_run_properties.clone());
      }
      if let Some(alignment) = properties.alignment {
        style.alignment = alignment;
      }
      if let Some(right_to_left) = properties.right_to_left.as_ref() {
        style.right_to_left = right_to_left.as_bool();
      }
      if let Some(east_asian_line_break) = properties.east_asian_line_break.as_ref() {
        style.east_asian_line_break = east_asian_line_break.as_bool();
      }
      if let Some(latin_line_break) = properties.latin_line_break.as_ref() {
        style.latin_line_break = latin_line_break.as_bool();
      }
      if let Some(default_tab_size) = properties.default_tab_size {
        style.default_tab_size_pt =
          units::emu_to_points(default_tab_size.to_emu()).max(f32::EPSILON);
      }
      if let Some(tab_stop_list) = properties.tab_stop_list.as_ref() {
        style.tab_stops = paragraph_tab_stops(tab_stop_list);
      }
      if let Some(hanging_punctuation) = properties.height.as_ref() {
        style.hanging_punctuation = hanging_punctuation.as_bool();
      }
      if let Some(font_alignment) = properties.font_alignment {
        style.font_alignment = font_alignment;
      }
      if let Some(line_spacing) = properties.line_spacing.as_deref() {
        style.line_spacing = paragraph_line_spacing(line_spacing);
      }
      if let Some(space_before) = properties.space_before.as_deref() {
        style.space_before = paragraph_space_before(space_before);
      }
      if let Some(space_after) = properties.space_after.as_deref() {
        style.space_after = paragraph_space_after(space_after);
      }
      style.apply_paragraph_bullet_properties(properties);
    }
    style
  }

  fn inherited_run_style(
    &self,
    paragraph: &TextParagraph,
    base: &TextStyle,
    import: &PowerPointImport,
    slide: Option<&SlidePersist>,
    table_style: Option<&TableStyleTextProperties>,
    font_reference: Option<&FontStyleReference>,
  ) -> TextStyle {
    // Body-level fitting follows the entire character-property cascade,
    // including any size or spacing that an individual run overrides.
    let mut style = base.clone();
    self.apply_master_default_run_style(import, slide, &mut style);
    if let Some(table_style) = table_style {
      apply_table_text_style(import, slide, table_style, &mut style);
    }
    if let Some(font_reference) = font_reference {
      apply_font_reference_text_style(import, slide, font_reference, &mut style);
    }
    self.apply_local_default_run_style(import, slide, &mut style);
    apply_empty_paragraph_end_run_font_size(paragraph, &mut style);
    style
  }

  fn apply_paragraph_bullet_properties(&mut self, properties: &a::ParagraphProperties) {
    self.apply_bullet_size(&properties.paragraph_properties_choice2);
    self.bullet.apply_color(paragraph_properties_bullet_color(
      &properties.paragraph_properties_choice1,
    ));
    self.bullet.apply_font(paragraph_properties_bullet_font(
      &properties.paragraph_properties_choice3,
    ));
    self.bullet.apply_kind(paragraph_properties_bullet(
      &properties.paragraph_properties_choice4,
    ));
  }

  fn apply_text_list_style(&mut self, style: &TextListParagraphStyle) {
    match style {
      TextListParagraphStyle::Default(properties) => {
        self.left_margin_pt = properties
          .left_margin
          .map(|value| units::emu_to_points(i64::from(value)))
          .unwrap_or(self.left_margin_pt);
        self.right_margin_pt = properties
          .right_margin
          .map(|value| units::emu_to_points(i64::from(value)))
          .unwrap_or(self.right_margin_pt);
        self.indent_pt = properties
          .indent
          .map(|value| units::emu_to_points(i64::from(value)))
          .unwrap_or(self.indent_pt);
        self.alignment = properties.alignment.unwrap_or(self.alignment);
        if let Some(right_to_left) = properties.right_to_left.as_ref() {
          self.right_to_left = right_to_left.as_bool();
        }
        if let Some(east_asian_line_break) = properties.east_asian_line_break.as_ref() {
          self.east_asian_line_break = east_asian_line_break.as_bool();
        }
        if let Some(latin_line_break) = properties.latin_line_break.as_ref() {
          self.latin_line_break = latin_line_break.as_bool();
        }
        if let Some(default_tab_size) = properties.default_tab_size {
          self.default_tab_size_pt =
            units::emu_to_points(default_tab_size.to_emu()).max(f32::EPSILON);
        }
        if let Some(tab_stop_list) = properties.tab_stop_list.as_ref() {
          self.tab_stops = paragraph_tab_stops(tab_stop_list);
        }
        if let Some(hanging_punctuation) = properties.height.as_ref() {
          self.hanging_punctuation = hanging_punctuation.as_bool();
        }
        self.font_alignment = properties.font_alignment.unwrap_or(self.font_alignment);
        if let Some(line_spacing) = properties.line_spacing.as_deref() {
          self.line_spacing = paragraph_line_spacing(line_spacing);
        }
        if let Some(space_before) = properties.space_before.as_deref() {
          self.space_before = paragraph_space_before(space_before);
        }
        if let Some(space_after) = properties.space_after.as_deref() {
          self.space_after = paragraph_space_after(space_after);
        }
        self.apply_default_bullet_size(&properties.default_paragraph_properties_choice2);
        self
          .bullet
          .apply_color(default_paragraph_properties_bullet_color(
            &properties.default_paragraph_properties_choice1,
          ));
        self
          .bullet
          .apply_font(default_paragraph_properties_bullet_font(
            &properties.default_paragraph_properties_choice3,
          ));
        self.bullet.apply_kind(default_paragraph_properties_bullet(
          &properties.default_paragraph_properties_choice4,
        ));
      }
      TextListParagraphStyle::Level(level) => {
        self.apply_level_bullet_size(&level.paragraph_properties);
        self
          .bullet
          .apply_color(level_paragraph_properties_bullet_color(
            &level.paragraph_properties,
          ));
        self
          .bullet
          .apply_font(level_paragraph_properties_bullet_font(
            &level.paragraph_properties,
          ));
        self.apply_level_style(&level.paragraph_properties);
      }
    }
  }

  fn apply_level_style(&mut self, properties: &TextListLevelParagraphProperties) {
    macro_rules! apply_level {
      ($properties:expr, $bullet_fn:ident, $choice:ident) => {{
        self.left_margin_pt = $properties
          .left_margin
          .map(|value| units::emu_to_points(i64::from(value)))
          .unwrap_or(self.left_margin_pt);
        self.right_margin_pt = $properties
          .right_margin
          .map(|value| units::emu_to_points(i64::from(value)))
          .unwrap_or(self.right_margin_pt);
        self.indent_pt = $properties
          .indent
          .map(|value| units::emu_to_points(i64::from(value)))
          .unwrap_or(self.indent_pt);
        self.alignment = $properties.alignment.unwrap_or(self.alignment);
        if let Some(right_to_left) = $properties.right_to_left.as_ref() {
          self.right_to_left = right_to_left.as_bool();
        }
        if let Some(east_asian_line_break) = $properties.east_asian_line_break.as_ref() {
          self.east_asian_line_break = east_asian_line_break.as_bool();
        }
        if let Some(latin_line_break) = $properties.latin_line_break.as_ref() {
          self.latin_line_break = latin_line_break.as_bool();
        }
        if let Some(default_tab_size) = $properties.default_tab_size {
          self.default_tab_size_pt =
            units::emu_to_points(default_tab_size.to_emu()).max(f32::EPSILON);
        }
        if let Some(tab_stop_list) = $properties.tab_stop_list.as_ref() {
          self.tab_stops = paragraph_tab_stops(tab_stop_list);
        }
        if let Some(hanging_punctuation) = $properties.height.as_ref() {
          self.hanging_punctuation = hanging_punctuation.as_bool();
        }
        self.font_alignment = $properties.font_alignment.unwrap_or(self.font_alignment);
        if let Some(line_spacing) = $properties.line_spacing.as_deref() {
          self.line_spacing = paragraph_line_spacing(line_spacing);
        }
        if let Some(space_before) = $properties.space_before.as_deref() {
          self.space_before = paragraph_space_before(space_before);
        }
        if let Some(space_after) = $properties.space_after.as_deref() {
          self.space_after = paragraph_space_after(space_after);
        }
        self.bullet.apply_kind($bullet_fn(&$properties.$choice));
      }};
    }

    match properties {
      TextListLevelParagraphProperties::Level1(properties) => {
        apply_level!(
          properties,
          level1_paragraph_properties_bullet,
          level1_paragraph_properties_choice4
        )
      }
      TextListLevelParagraphProperties::Level2(properties) => {
        apply_level!(
          properties,
          level2_paragraph_properties_bullet,
          level2_paragraph_properties_choice4
        )
      }
      TextListLevelParagraphProperties::Level3(properties) => {
        apply_level!(
          properties,
          level3_paragraph_properties_bullet,
          level3_paragraph_properties_choice4
        )
      }
      TextListLevelParagraphProperties::Level4(properties) => {
        apply_level!(
          properties,
          level4_paragraph_properties_bullet,
          level4_paragraph_properties_choice4
        )
      }
      TextListLevelParagraphProperties::Level5(properties) => {
        apply_level!(
          properties,
          level5_paragraph_properties_bullet,
          level5_paragraph_properties_choice4
        )
      }
      TextListLevelParagraphProperties::Level6(properties) => {
        apply_level!(
          properties,
          level6_paragraph_properties_bullet,
          level6_paragraph_properties_choice4
        )
      }
      TextListLevelParagraphProperties::Level7(properties) => {
        apply_level!(
          properties,
          level7_paragraph_properties_bullet,
          level7_paragraph_properties_choice4
        )
      }
      TextListLevelParagraphProperties::Level8(properties) => {
        apply_level!(
          properties,
          level8_paragraph_properties_bullet,
          level8_paragraph_properties_choice4
        )
      }
      TextListLevelParagraphProperties::Level9(properties) => {
        apply_level!(
          properties,
          level9_paragraph_properties_bullet,
          level9_paragraph_properties_choice4
        )
      }
    }
  }

  fn left_offset(&self, has_bullet: bool) -> f32 {
    if has_bullet {
      self.left_margin_pt
    } else {
      // PowerPoint keeps unbulleted text inside the text-body inset when
      // the hanging indent exceeds marL (paraMarginAndIndentation.pptx).
      (self.left_margin_pt + self.indent_pt).max(0.0)
    }
  }

  fn bullet_leading_pt(&self) -> f32 {
    (self.left_margin_pt + self.indent_pt.min(0.0)).max(0.0)
  }

  fn apply_diagram_autofit_spacing_scale(
    &mut self,
    paragraph: &TextParagraph,
    options: &TextLoweringOptions,
    inherited_style: &TextStyle,
  ) {
    if paragraph.diagram_synthesized_bullet_left_margin
      || paragraph.diagram_synthesized_bullet_indent
    {
      let scale = if paragraph.diagram_font_based_bullet_indent {
        let nominal = paragraph
          .runs
          .iter()
          .filter(|run| !run.text.trim().is_empty())
          .find_map(|run| run.run_properties.as_deref()?.font_size)
          .map(|size| size as f32 / 100.0)
          .or(inherited_style.drawingml_nominal_font_size_pt)
          .unwrap_or(inherited_style.font_size_pt);
        let size = (options.fitted_font_size(nominal) * 100.0).round() as i32;
        shared_diagram::smartart_bullet_indent_steps(size) as f32 / 5.0
      } else if options.auto_fit == TextAutoFit::Shape {
        options
          .font_scale
          .max(POWERPOINT_SMARTART_MINIMUM_AUTOFIT_SPACING_SCALE)
      } else {
        POWERPOINT_SMARTART_EXPLICIT_FONT_SPACING_SCALE
      };
      if paragraph.diagram_synthesized_bullet_left_margin {
        self.left_margin_pt *= scale;
      }
      if paragraph.diagram_synthesized_bullet_indent {
        self.indent_pt *= scale;
      }
    }
  }

  fn line_boxes(
    &self,
    column_width: f32,
    bullet: &BulletDisplay,
    paragraph: &TextParagraph,
  ) -> ParagraphLineBoxes {
    // PowerPoint truncates the inset column width to master units, then
    // removes the paragraph margins and first-line indent. Alignment still
    // uses the authored column width.
    let master_unit = units::POWERPOINT_MASTER_UNIT_PT;
    let wrap_column_width = (column_width / master_unit).floor() * master_unit;
    // ECMA-376 §21.1.2.2.7. indent changes only the first line.
    // Wrapped lines and explicit breaks use the paragraph's leading margin.
    let line_box = |leading_pt| ParagraphLineBox {
      wrap_width_pt: self.available_width(wrap_column_width, leading_pt),
      leading_pt,
    };
    ParagraphLineBoxes {
      first: line_box(if let Some((width, _)) = bullet.graphic_size_pt() {
        self.bullet_leading_pt() + self.indent_pt.abs().max(width)
      } else if bullet.is_character() {
        // The bullet starts at the leftmost of the two indent positions.
        // PowerPoint preserves their separation when it clamps the bullet
        // to the body inset. A short gap also reserves the glyph at paint.
        self.bullet_leading_pt() + self.indent_pt.abs()
      } else {
        self.left_offset(
          bullet.label.is_some()
            || (bullet.auto_number.is_some() && paragraph_has_printable_run(paragraph)),
        )
      }),
      following: line_box(self.left_margin_pt),
      first_bullet_advance_pt: 0.0,
    }
  }

  fn available_width(&self, column_width: f32, left_offset: f32) -> f32 {
    (column_width - left_offset - self.right_margin_pt).max(0.0)
  }

  fn bullet(&self, paragraph: &TextParagraph) -> BulletDisplay {
    // Empty text bodies and placeholder prompts do not produce a bullet in
    // printed/slideshow output. LibreOffice handles both through its empty
    // text-body path; placeholder prompts additionally remain edit-view-only.
    let has_printable_run = paragraph.runs.iter().any(|run| {
      !run.text.is_empty() && !matches!(run.kind, TextRunKind::Break | TextRunKind::Placeholder)
    });
    if !has_printable_run {
      return BulletDisplay::default();
    }
    let mut bullet = self.bullet.clone();
    if bullet.disabled {
      return BulletDisplay::default();
    }
    // PowerPoint reserves one space in the text face even if buSzPct
    // or buFont overrides the marker. NBSP is an ordinary scaled bullet.
    if bullet.is_character() && bullet.label.as_deref() == Some(" ") {
      bullet.font = None;
      bullet.size = BulletSize::FollowText;
    }
    bullet
  }

  fn apply_master_default_run_style(
    &self,
    import: &PowerPointImport,
    slide: Option<&SlidePersist>,
    style: &mut TextStyle,
  ) {
    if let Some(properties) = &self.master_default_run_properties {
      apply_default_run_properties(import, slide, None, properties, style);
    }
  }

  fn apply_local_default_run_style(
    &self,
    import: &PowerPointImport,
    slide: Option<&SlidePersist>,
    style: &mut TextStyle,
  ) {
    for properties in [
      self.text_default_run_properties.as_deref(),
      self.direct_default_run_properties.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
      apply_default_run_properties(import, slide, None, properties, style);
    }
  }

  fn line_height(
    &self,
    style: &TextStyle,
    options: &TextLoweringOptions,
    text_metrics: &mut TextMetrics,
  ) -> f32 {
    // ECMA-376 §21.1.2.1.1: compatLnSpc selects the simplified font scene.
    // PowerPoint uses 1.2 em for that scene, but an explicit false measures
    // the font's natural cell before applying lnSpc. Use the same owner for
    // measurement, column fitting and the final line advance.
    let natural = if options.diagram_font_cell {
      DiagramFontCell::new(style, text_metrics).height
    } else {
      powerpoint_text_cell_height(style, options.compatible_line_spacing, text_metrics)
    };
    self.line_advance(natural, options)
  }

  fn line_advance(&self, natural: f32, options: &TextLoweringOptions) -> f32 {
    let (spacing, line_scale) = options.fitted_line_spacing(self.line_spacing);
    let advance = match spacing {
      ParagraphLineSpacing::Default => natural,
      ParagraphLineSpacing::Percent(ratio) => natural * ratio,
      ParagraphLineSpacing::Points(points) => points,
    };
    let scaled = advance * line_scale;
    if options.diagram_font_cell {
      diagram_text_step(scaled)
    } else {
      scaled
    }
  }

  fn spacing_points(
    &self,
    spacing: ParagraphSpacing,
    font_size_pt: f32,
    options: &TextLoweringOptions,
  ) -> f32 {
    let percentage_basis = if options.compatible_line_spacing {
      // ECMA-376 Part 1 §21.1.2.2.11 defines spcPct against the largest
      // text size. PowerPoint fixed output instead keeps the legacy PPT
      // contract for absent/true bodyPr@compatLnSpc; explicit false selects
      // the standard branch. [MS-PPT] §2.2.20 defines positive ParaSpacing
      // against the text line height. That is the natural text cell height,
      // independent of this paragraph's explicit lnSpc percentage; Office's
      // 90% lnSpc + 20% spcBef path applies the two percentages separately.
      // normAutofit@lnSpcReduction compresses lines within the paragraph.
      // Both paragraph edges retain the unreduced cell of the fitted font.
      font_size_pt * DEFAULT_TEXT_LINE_HEIGHT_SCALE
    } else {
      font_size_pt
    };
    spacing.points(percentage_basis)
  }

  fn common_baseline_offset(
    &self,
    context: ParagraphLoweringContext<'_>,
    paragraph_mark: Option<&TextStyle>,
    line: &TextLine<'_>,
    height: f32,
    bottom_aligned: bool,
    metrics: &mut TextMetrics,
  ) -> Option<f32> {
    if line.runs.is_empty()
      || (!bottom_aligned
        && !matches!(
          self.font_alignment,
          a::TextFontAlignmentValues::Automatic | a::TextFontAlignmentValues::Baseline
        ))
    {
      return None;
    }
    if let Some(cell) = line.diagram_mark_cell {
      return Some(cell.baseline(height));
    }
    let (spacing, line_scale) = context.options.fitted_line_spacing(self.line_spacing);
    let compatible_cell =
      context.options.compatible_line_spacing && !context.options.diagram_font_cell;
    let compatible_spacing = compatible_cell
      && matches!(
        spacing,
        ParagraphLineSpacing::Default | ParagraphLineSpacing::Percent(1.0)
      );
    if compatible_cell
      && let Some(mark) = paragraph_mark
      && let ParagraphLineSpacing::Percent(ratio) = spacing
      && ratio > 0.0
      && ratio != 1.0
    {
      // The final line keeps the mixed-face descent when a percentage
      // changes the height of the compatible cell.
      let natural_height = height / ratio;
      if let Some(baseline) =
        compatible_text_line_baseline(line_scale, Some(mark), line, natural_height, metrics)
      {
        return Some(baseline + height - natural_height);
      }
    }
    let printer_line = compatible_spacing
      && !self.right_to_left
      && line.runs.len() > 1
      && line.runs.iter().all(|run| {
        run.style.office_text_array
          || run.kind.is_tab()
          || (run.kind == TextLineRunKind::Text && run.text.is_empty() && run.trailing_spaces != 0)
      });
    if compatible_spacing
      && !bottom_aligned
      && (paragraph_mark.is_some() || printer_line)
      && let Some(baseline) =
        compatible_text_line_baseline(line_scale, paragraph_mark, line, height, metrics)
    {
      return Some(baseline);
    }
    Some(line.runs.iter().fold(0.0_f32, |offset, run| {
      if let Some(math) = &run.math {
        return offset.max(math.ascent_pt);
      }
      let height = self.line_height(&run.style, context.options, metrics);
      // A run's escapement moves its glyphs relative to the common baseline.
      // Tabs retain their font cell even though they have no glyph array.
      // A picture with no painted text uses its ink box, not a text
      // baseline. A formatted space alone does not create a printer run.
      let printer_run = (printer_line && run.kind.is_tab())
        || (compatible_spacing
          && self.bullet.picture_relationship_id.is_some()
          && run.kind == TextLineRunKind::Text
          && !run.text.is_empty());
      let mut unshifted;
      let style =
        if run.style.baseline_shift_pt == 0.0 && (!printer_run || run.style.office_text_array) {
          &run.style
        } else {
          unshifted = run.style.clone();
          unshifted.baseline_shift_pt = 0.0;
          unshifted.office_text_array |= printer_run;
          &unshifted
        };
      offset.max(self.baseline_offset(style, height, metrics, context.options))
    }))
  }

  fn bottom_alignment_descent(
    &self,
    line: &TextLine<'_>,
    options: &TextLoweringOptions,
    metrics: &mut TextMetrics,
  ) -> Option<f32> {
    if self.font_alignment != a::TextFontAlignmentValues::Bottom
      || !options.compatible_line_spacing
      || options.diagram_font_cell
      || !matches!(
        options.vertical,
        None | Some(a::TextVerticalValues::Horizontal)
      )
      || !matches!(
        options.fitted_line_spacing(self.line_spacing).0,
        ParagraphLineSpacing::Default | ParagraphLineSpacing::Percent(1.0)
      )
      || line.runs.len() < 2
    {
      return None;
    }
    line.runs.iter().try_fold(0.0_f32, |largest, run| {
      if run.math.is_some() {
        return None;
      }
      let height = self.line_height(&run.style, options, metrics);
      Some(largest.max(compatible_font_descent(&run.style, height, metrics)?))
    })
  }

  fn baseline_offset(
    &self,
    style: &TextStyle,
    line_height_pt: f32,
    text_metrics: &mut TextMetrics,
    options: &TextLoweringOptions,
  ) -> f32 {
    let (spacing, line_scale) = options.fitted_line_spacing(self.line_spacing);
    // In a top-aligned table paragraph PowerPoint aligns the printer's
    // Windows font cell with the line top. The extra leading stays below it.
    if options.table_cell
      && self.font_alignment == a::TextFontAlignmentValues::Top
      && matches!(
        spacing,
        ParagraphLineSpacing::Default | ParagraphLineSpacing::Percent(1.0)
      )
    {
      let dots_per_pt = units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH;
      let ppem = (style.font_size_pt * dots_per_pt).round();
      if let Some(cell) = text_metrics.windows_cell_extents(style, Some(ppem), false) {
        return cell.ascent / dots_per_pt * line_scale - style.baseline_shift_pt;
      }
    }
    if !options.diagram_font_cell
      && (style.office_text_array
        || style.drawingml_text_effects.is_some()
        || ((self.right_to_left || uses_arabic_printer_cell(style))
          && options.compatible_line_spacing
          && style.use_windows_font_metrics))
      && matches!(
        spacing,
        ParagraphLineSpacing::Default | ParagraphLineSpacing::Percent(1.0)
      )
      && let Some(ascent) = if options.compatible_line_spacing {
        text_metrics
          .powerpoint_single_line_ascent_fraction(style, None)
          .map(|fraction| line_height_pt * fraction)
      } else {
        Some(line_height_pt - text_metrics.line_vertical_metrics(style).descent_pt * line_scale)
      }
    {
      return printer_ascent(ascent) - style.baseline_shift_pt;
    }
    if options.diagram_font_cell
      && let ParagraphLineSpacing::Percent(ratio) = spacing
      && ratio != 1.0
    {
      return DiagramFontCell::new(style, text_metrics).baseline(line_height_pt)
        - style.baseline_shift_pt;
    }
    // PowerPoint preserves the font's descent in a compressed cell until
    // three quarters of the line is needed above the baseline. Expanded
    // explicit spacing always allocates three quarters to the ascent.
    if matches!(spacing, ParagraphLineSpacing::Percent(ratio) if ratio != 1.0)
      || matches!(spacing, ParagraphLineSpacing::Points(_))
    {
      let natural =
        powerpoint_text_cell_height(style, options.compatible_line_spacing, text_metrics)
          * line_scale;
      let descent = if line_height_pt <= natural {
        if options.compatible_line_spacing {
          text_metrics
            .powerpoint_single_line_ascent_fraction(style, None)
            .map(|fraction| natural * (1.0 - fraction))
        } else {
          Some(text_metrics.line_vertical_metrics(style).descent_pt * line_scale)
        }
      } else {
        None
      };
      return powerpoint_line_ascent_with_explicit_spacing(line_height_pt, descent)
        - style.baseline_shift_pt;
    }
    raw_baseline_offset(style, line_height_pt, text_metrics)
  }

  fn apply_bullet_size(&mut self, choice: &Option<a::ParagraphPropertiesChoice2>) {
    if let Some(size) = paragraph_properties_bullet_size(choice) {
      self.bullet.size = size;
    }
  }

  fn apply_default_bullet_size(&mut self, choice: &Option<a::DefaultParagraphPropertiesChoice2>) {
    if let Some(size) = default_paragraph_properties_bullet_size(choice) {
      self.bullet.size = size;
    }
  }

  fn apply_level_bullet_size(&mut self, properties: &TextListLevelParagraphProperties) {
    if let Some(size) = level_paragraph_properties_bullet_size(properties) {
      self.bullet.size = size;
    }
  }
}

pub(super) fn powerpoint_line_ascent_with_explicit_spacing(
  line_height: f32,
  compressed_cell_descent: Option<f32>,
) -> f32 {
  let proportional = 0.75 * line_height;
  compressed_cell_descent.map_or(proportional, |descent| {
    proportional.max(printer_ascent(line_height - descent))
  })
}

fn printer_ascent(points: f32) -> f32 {
  // The line formatter records hundredths of a point before realizing the
  // baseline on the 600-DPI printer. Preserve half-dot ties at that boundary.
  let hundredths = (points * 100.0).round() as i64;
  ((hundredths + 6) / 12 * 12) as f32 / 100.0
}

fn paragraph_mark_style(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  properties: RunCommon<'_>,
  inherited_style: &TextStyle,
  line: &TextLine<'_>,
) -> Option<TextStyle> {
  let last = &line.runs.last()?.style;
  let mut mark = last.clone();
  mark.language = inherited_style.language.clone();
  mark.font_family = inherited_style
    .font_family
    .clone()
    .or_else(|| last.font_family.clone());
  mark.complex_font_family = inherited_style.complex_font_family.clone();
  // The insertion mark contributes face metrics at the line's effective
  // size. Its authored size controls the line of an empty paragraph.
  let properties = RunCommon {
    font_size: None,
    baseline: None,
    ..properties
  };
  apply_run_common(import, slide, None, properties, &mut mark);
  resolve_powerpoint_run_font_slots(&mut mark, import, slide, inherited_style);
  if (mark.powerpoint_arabic_digits
    || mark
      .language
      .as_deref()
      .is_some_and(drawingml_is_hebrew_language_tag))
    && let Some(face) = mark.complex_font_family.take()
  {
    mark.font_family = Some(face);
  }
  line
    .runs
    .iter()
    .any(|run| !compatible_line_face_matches(&run.style, &mark))
    .then_some(mark)
}

fn compatible_line_face_matches(left: &TextStyle, right: &TextStyle) -> bool {
  left.font_family == right.font_family && left.bold == right.bold && left.italic == right.italic
}

fn compatible_font_descent(
  style: &TextStyle,
  height: f32,
  metrics: &mut TextMetrics,
) -> Option<f32> {
  let ascent = metrics.powerpoint_single_line_ascent_fraction(style, None)?;
  Some(height * (1.0 - ascent))
}

fn compatible_text_line_baseline(
  line_scale: f32,
  mark: Option<&TextStyle>,
  line: &TextLine<'_>,
  height: f32,
  metrics: &mut TextMetrics,
) -> Option<f32> {
  let first = &line.runs.first()?.style;
  let first_size = powerpoint_compatible_cell_font_size(first);
  let mixed_sizes = line
    .runs
    .iter()
    .skip(1)
    .any(|run| powerpoint_compatible_cell_font_size(&run.style) != first_size);
  if line.runs.iter().any(|run| run.math.is_some())
    || (mark.is_none()
      && !mixed_sizes
      && line
        .runs
        .iter()
        .skip(1)
        .all(|run| compatible_line_face_matches(first, &run.style)))
  {
    return None;
  }
  // Combine the largest ascent and descent before fitting the line height.
  // A retained blank participates at its own size, like a printed run.
  let mut ascent = 0.0_f32;
  let mut descent = 0.0_f32;
  for style in line.runs.iter().map(|run| &run.style).chain(mark) {
    if style.baseline_shift_pt != 0.0 {
      return None;
    }
    let size = powerpoint_text_cell_height(style, true, metrics) * line_scale;
    let above = size * metrics.powerpoint_single_line_ascent_fraction(style, None)?;
    ascent = ascent.max(above);
    descent = descent.max(size - above);
  }
  let cell_height = ascent + descent;
  (cell_height > 0.0 && (mixed_sizes || cell_height > height + 0.001))
    .then(|| powerpoint_printer_edge(height * ascent / cell_height, f64::round))
}

fn raw_baseline_offset(
  style: &TextStyle,
  line_height_pt: f32,
  text_metrics: &mut TextMetrics,
) -> f32 {
  if style.use_windows_font_metrics {
    text_metrics.baseline_offset_in_line_with_windows_metrics(style, line_height_pt)
  } else {
    text_metrics.baseline_offset_in_line(style, line_height_pt)
  }
}

pub(super) fn paragraph_space_before(space: &a::SpaceBefore) -> ParagraphSpacing {
  match space.space_before_choice.as_ref() {
    Some(a::SpaceBeforeChoice::SpacingPercent(spacing)) => {
      ParagraphSpacing::Percent(spacing.val.as_ratio() as f32)
    }
    Some(a::SpaceBeforeChoice::SpacingPoints(spacing)) => {
      ParagraphSpacing::Points(sdk_units::points100_to_points(spacing.val) as f32)
    }
    None => ParagraphSpacing::Zero,
  }
}

pub(super) fn paragraph_space_after(space: &a::SpaceAfter) -> ParagraphSpacing {
  match space.space_after_choice.as_ref() {
    Some(a::SpaceAfterChoice::SpacingPercent(spacing)) => {
      ParagraphSpacing::Percent(spacing.val.as_ratio() as f32)
    }
    Some(a::SpaceAfterChoice::SpacingPoints(spacing)) => {
      ParagraphSpacing::Points(sdk_units::points100_to_points(spacing.val) as f32)
    }
    None => ParagraphSpacing::Zero,
  }
}

fn paragraph_properties_bullet_size(
  choice: &Option<a::ParagraphPropertiesChoice2>,
) -> Option<BulletSize> {
  match choice {
    Some(a::ParagraphPropertiesChoice2::BulletSizeText) => Some(BulletSize::FollowText),
    Some(a::ParagraphPropertiesChoice2::BulletSizePercentage(size)) => Some(BulletSize::Percent(
      size.val.as_drawingml_percent() as f32 / 1000.0,
    )),
    Some(a::ParagraphPropertiesChoice2::BulletSizePoints(size)) => {
      Some(BulletSize::Points100(size.val))
    }
    None => None,
  }
}

#[derive(Clone, Debug)]
enum BulletColorOverride {
  Unspecified,
  FollowText,
  Color(Color),
}

fn bullet_color(color: &a::BulletColor) -> BulletColorOverride {
  color
    .bullet_color_choice
    .as_ref()
    .and_then(Color::from_bullet_color_choice)
    .map(BulletColorOverride::Color)
    .unwrap_or(BulletColorOverride::Unspecified)
}

fn paragraph_properties_bullet_color(
  choice: &Option<a::ParagraphPropertiesChoice>,
) -> BulletColorOverride {
  match choice {
    Some(a::ParagraphPropertiesChoice::BulletColorText) => BulletColorOverride::FollowText,
    Some(a::ParagraphPropertiesChoice::BulletColor(color)) => bullet_color(color),
    None => BulletColorOverride::Unspecified,
  }
}

fn default_paragraph_properties_bullet_color(
  choice: &Option<a::DefaultParagraphPropertiesChoice>,
) -> BulletColorOverride {
  match choice {
    Some(a::DefaultParagraphPropertiesChoice::BulletColorText) => BulletColorOverride::FollowText,
    Some(a::DefaultParagraphPropertiesChoice::BulletColor(color)) => bullet_color(color),
    None => BulletColorOverride::Unspecified,
  }
}

fn default_paragraph_properties_bullet_size(
  choice: &Option<a::DefaultParagraphPropertiesChoice2>,
) -> Option<BulletSize> {
  match choice {
    Some(a::DefaultParagraphPropertiesChoice2::BulletSizeText) => Some(BulletSize::FollowText),
    Some(a::DefaultParagraphPropertiesChoice2::BulletSizePercentage(size)) => Some(
      BulletSize::Percent(size.val.as_drawingml_percent() as f32 / 1000.0),
    ),
    Some(a::DefaultParagraphPropertiesChoice2::BulletSizePoints(size)) => {
      Some(BulletSize::Points100(size.val))
    }
    None => None,
  }
}

fn paragraph_properties_bullet_font(
  choice: &Option<a::ParagraphPropertiesChoice3>,
) -> BulletFontOverride {
  match choice {
    Some(a::ParagraphPropertiesChoice3::BulletFont(font)) => font
      .typeface
      .clone()
      .map(BulletFontOverride::Font)
      .unwrap_or(BulletFontOverride::Unspecified),
    Some(a::ParagraphPropertiesChoice3::BulletFontText) => BulletFontOverride::FollowText,
    None => BulletFontOverride::Unspecified,
  }
}

fn default_paragraph_properties_bullet_font(
  choice: &Option<a::DefaultParagraphPropertiesChoice3>,
) -> BulletFontOverride {
  match choice {
    Some(a::DefaultParagraphPropertiesChoice3::BulletFont(font)) => font
      .typeface
      .clone()
      .map(BulletFontOverride::Font)
      .unwrap_or(BulletFontOverride::Unspecified),
    Some(a::DefaultParagraphPropertiesChoice3::BulletFontText) => BulletFontOverride::FollowText,
    None => BulletFontOverride::Unspecified,
  }
}

#[derive(Clone, Debug)]
enum BulletFontOverride {
  Unspecified,
  FollowText,
  Font(String),
}

trait LevelBulletSizeChoice {
  fn bullet_size(&self) -> Option<BulletSize>;
}

trait LevelBulletFontChoice {
  fn bullet_font(&self) -> BulletFontOverride;
}

trait LevelBulletColorChoice {
  fn bullet_color(&self) -> BulletColorOverride;
}

macro_rules! impl_level_bullet_size_choice {
  ($ty:ty) => {
    impl LevelBulletSizeChoice for $ty {
      fn bullet_size(&self) -> Option<BulletSize> {
        match self {
          Self::BulletSizeText => Some(BulletSize::FollowText),
          Self::BulletSizePercentage(size) => Some(BulletSize::Percent(
            size.val.as_drawingml_percent() as f32 / 1000.0,
          )),
          Self::BulletSizePoints(size) => Some(BulletSize::Points100(size.val)),
        }
      }
    }
  };
}

macro_rules! impl_level_bullet_font_choice {
  ($ty:ty) => {
    impl LevelBulletFontChoice for $ty {
      fn bullet_font(&self) -> BulletFontOverride {
        match self {
          Self::BulletFont(font) => font
            .typeface
            .clone()
            .map(BulletFontOverride::Font)
            .unwrap_or(BulletFontOverride::Unspecified),
          Self::BulletFontText => BulletFontOverride::FollowText,
        }
      }
    }
  };
}

macro_rules! impl_level_bullet_color_choice {
  ($ty:ty) => {
    impl LevelBulletColorChoice for $ty {
      fn bullet_color(&self) -> BulletColorOverride {
        match self {
          Self::BulletColorText => BulletColorOverride::FollowText,
          Self::BulletColor(color) => bullet_color(color),
        }
      }
    }
  };
}

impl_level_bullet_size_choice!(a::Level1ParagraphPropertiesChoice2);
impl_level_bullet_size_choice!(a::Level2ParagraphPropertiesChoice2);
impl_level_bullet_size_choice!(a::Level3ParagraphPropertiesChoice2);
impl_level_bullet_size_choice!(a::Level4ParagraphPropertiesChoice2);
impl_level_bullet_size_choice!(a::Level5ParagraphPropertiesChoice2);
impl_level_bullet_size_choice!(a::Level6ParagraphPropertiesChoice2);
impl_level_bullet_size_choice!(a::Level7ParagraphPropertiesChoice2);
impl_level_bullet_size_choice!(a::Level8ParagraphPropertiesChoice2);
impl_level_bullet_size_choice!(a::Level9ParagraphPropertiesChoice2);

impl_level_bullet_font_choice!(a::Level1ParagraphPropertiesChoice3);
impl_level_bullet_font_choice!(a::Level2ParagraphPropertiesChoice3);
impl_level_bullet_font_choice!(a::Level3ParagraphPropertiesChoice3);
impl_level_bullet_font_choice!(a::Level4ParagraphPropertiesChoice3);
impl_level_bullet_font_choice!(a::Level5ParagraphPropertiesChoice3);
impl_level_bullet_font_choice!(a::Level6ParagraphPropertiesChoice3);
impl_level_bullet_font_choice!(a::Level7ParagraphPropertiesChoice3);
impl_level_bullet_font_choice!(a::Level8ParagraphPropertiesChoice3);
impl_level_bullet_font_choice!(a::Level9ParagraphPropertiesChoice3);

impl_level_bullet_color_choice!(a::Level1ParagraphPropertiesChoice);
impl_level_bullet_color_choice!(a::Level2ParagraphPropertiesChoice);
impl_level_bullet_color_choice!(a::Level3ParagraphPropertiesChoice);
impl_level_bullet_color_choice!(a::Level4ParagraphPropertiesChoice);
impl_level_bullet_color_choice!(a::Level5ParagraphPropertiesChoice);
impl_level_bullet_color_choice!(a::Level6ParagraphPropertiesChoice);
impl_level_bullet_color_choice!(a::Level7ParagraphPropertiesChoice);
impl_level_bullet_color_choice!(a::Level8ParagraphPropertiesChoice);
impl_level_bullet_color_choice!(a::Level9ParagraphPropertiesChoice);

fn level_paragraph_properties_bullet_color(
  properties: &TextListLevelParagraphProperties,
) -> BulletColorOverride {
  match properties {
    TextListLevelParagraphProperties::Level1(properties) => properties
      .level1_paragraph_properties_choice1
      .as_ref()
      .map(LevelBulletColorChoice::bullet_color),
    TextListLevelParagraphProperties::Level2(properties) => properties
      .level2_paragraph_properties_choice1
      .as_ref()
      .map(LevelBulletColorChoice::bullet_color),
    TextListLevelParagraphProperties::Level3(properties) => properties
      .level3_paragraph_properties_choice1
      .as_ref()
      .map(LevelBulletColorChoice::bullet_color),
    TextListLevelParagraphProperties::Level4(properties) => properties
      .level4_paragraph_properties_choice1
      .as_ref()
      .map(LevelBulletColorChoice::bullet_color),
    TextListLevelParagraphProperties::Level5(properties) => properties
      .level5_paragraph_properties_choice1
      .as_ref()
      .map(LevelBulletColorChoice::bullet_color),
    TextListLevelParagraphProperties::Level6(properties) => properties
      .level6_paragraph_properties_choice1
      .as_ref()
      .map(LevelBulletColorChoice::bullet_color),
    TextListLevelParagraphProperties::Level7(properties) => properties
      .level7_paragraph_properties_choice1
      .as_ref()
      .map(LevelBulletColorChoice::bullet_color),
    TextListLevelParagraphProperties::Level8(properties) => properties
      .level8_paragraph_properties_choice1
      .as_ref()
      .map(LevelBulletColorChoice::bullet_color),
    TextListLevelParagraphProperties::Level9(properties) => properties
      .level9_paragraph_properties_choice1
      .as_ref()
      .map(LevelBulletColorChoice::bullet_color),
  }
  .unwrap_or(BulletColorOverride::Unspecified)
}

fn level_paragraph_properties_bullet_size(
  properties: &TextListLevelParagraphProperties,
) -> Option<BulletSize> {
  match properties {
    TextListLevelParagraphProperties::Level1(properties) => properties
      .level1_paragraph_properties_choice2
      .as_ref()
      .and_then(LevelBulletSizeChoice::bullet_size),
    TextListLevelParagraphProperties::Level2(properties) => properties
      .level2_paragraph_properties_choice2
      .as_ref()
      .and_then(LevelBulletSizeChoice::bullet_size),
    TextListLevelParagraphProperties::Level3(properties) => properties
      .level3_paragraph_properties_choice2
      .as_ref()
      .and_then(LevelBulletSizeChoice::bullet_size),
    TextListLevelParagraphProperties::Level4(properties) => properties
      .level4_paragraph_properties_choice2
      .as_ref()
      .and_then(LevelBulletSizeChoice::bullet_size),
    TextListLevelParagraphProperties::Level5(properties) => properties
      .level5_paragraph_properties_choice2
      .as_ref()
      .and_then(LevelBulletSizeChoice::bullet_size),
    TextListLevelParagraphProperties::Level6(properties) => properties
      .level6_paragraph_properties_choice2
      .as_ref()
      .and_then(LevelBulletSizeChoice::bullet_size),
    TextListLevelParagraphProperties::Level7(properties) => properties
      .level7_paragraph_properties_choice2
      .as_ref()
      .and_then(LevelBulletSizeChoice::bullet_size),
    TextListLevelParagraphProperties::Level8(properties) => properties
      .level8_paragraph_properties_choice2
      .as_ref()
      .and_then(LevelBulletSizeChoice::bullet_size),
    TextListLevelParagraphProperties::Level9(properties) => properties
      .level9_paragraph_properties_choice2
      .as_ref()
      .and_then(LevelBulletSizeChoice::bullet_size),
  }
}

fn level_paragraph_properties_bullet_font(
  properties: &TextListLevelParagraphProperties,
) -> BulletFontOverride {
  match properties {
    TextListLevelParagraphProperties::Level1(properties) => properties
      .level1_paragraph_properties_choice3
      .as_ref()
      .map(LevelBulletFontChoice::bullet_font),
    TextListLevelParagraphProperties::Level2(properties) => properties
      .level2_paragraph_properties_choice3
      .as_ref()
      .map(LevelBulletFontChoice::bullet_font),
    TextListLevelParagraphProperties::Level3(properties) => properties
      .level3_paragraph_properties_choice3
      .as_ref()
      .map(LevelBulletFontChoice::bullet_font),
    TextListLevelParagraphProperties::Level4(properties) => properties
      .level4_paragraph_properties_choice3
      .as_ref()
      .map(LevelBulletFontChoice::bullet_font),
    TextListLevelParagraphProperties::Level5(properties) => properties
      .level5_paragraph_properties_choice3
      .as_ref()
      .map(LevelBulletFontChoice::bullet_font),
    TextListLevelParagraphProperties::Level6(properties) => properties
      .level6_paragraph_properties_choice3
      .as_ref()
      .map(LevelBulletFontChoice::bullet_font),
    TextListLevelParagraphProperties::Level7(properties) => properties
      .level7_paragraph_properties_choice3
      .as_ref()
      .map(LevelBulletFontChoice::bullet_font),
    TextListLevelParagraphProperties::Level8(properties) => properties
      .level8_paragraph_properties_choice3
      .as_ref()
      .map(LevelBulletFontChoice::bullet_font),
    TextListLevelParagraphProperties::Level9(properties) => properties
      .level9_paragraph_properties_choice3
      .as_ref()
      .map(LevelBulletFontChoice::bullet_font),
  }
  .unwrap_or(BulletFontOverride::Unspecified)
}

impl BulletDisplay {
  fn apply_font(&mut self, font: BulletFontOverride) {
    match font {
      BulletFontOverride::Unspecified => {}
      BulletFontOverride::FollowText => self.font = None,
      BulletFontOverride::Font(font) => self.font = Some(font),
    }
  }

  fn apply_color(&mut self, color: BulletColorOverride) {
    match color {
      BulletColorOverride::Unspecified => {}
      BulletColorOverride::FollowText => self.color = None,
      BulletColorOverride::Color(color) => self.color = Some(color),
    }
  }

  fn apply_kind(&mut self, kind: BulletOverride) {
    match kind {
      BulletOverride::Unspecified => {}
      BulletOverride::Disabled => {
        self.label = None;
        self.auto_number = None;
        self.picture_relationship_id = None;
        self.disabled = true;
      }
      BulletOverride::Kind(kind) => {
        self.label = kind.label;
        self.auto_number = kind.auto_number;
        self.picture_relationship_id = kind.picture_relationship_id;
        self.disabled = false;
      }
    }
  }
}

#[derive(Clone, Debug)]
enum BulletOverride {
  Unspecified,
  Disabled,
  Kind(BulletKind),
}

#[derive(Clone, Debug)]
struct BulletKind {
  label: Option<String>,
  auto_number: Option<AutoNumberBullet>,
  picture_relationship_id: Option<String>,
}

fn auto_number_bullet(bullet: &a::AutoNumberedBullet) -> AutoNumberBullet {
  AutoNumberBullet {
    scheme: bullet.r#type,
    start_at: bullet.start_at,
  }
}

fn character_bullet_label(value: &str) -> Option<String> {
  // DrawingML models this as a character bullet. LibreOffice's UNO bridge
  // stores only the first Unicode code point in SvxNumberFormat::BulletChar,
  // which also matches PowerPoint fixed-output behavior for malformed
  // multi-character values such as "••" in legacy SmartArt drawings.
  value.chars().next().map(|character| character.to_string())
}

fn paragraph_properties_bullet(choice: &Option<a::ParagraphPropertiesChoice4>) -> BulletOverride {
  match choice {
    Some(a::ParagraphPropertiesChoice4::NoBullet) => BulletOverride::Disabled,
    Some(a::ParagraphPropertiesChoice4::CharacterBullet(bullet)) => {
      BulletOverride::Kind(BulletKind {
        label: character_bullet_label(&bullet.char),
        auto_number: None,
        picture_relationship_id: None,
      })
    }
    Some(a::ParagraphPropertiesChoice4::AutoNumberedBullet(bullet)) => {
      BulletOverride::Kind(BulletKind {
        label: None,
        auto_number: Some(auto_number_bullet(bullet)),
        picture_relationship_id: None,
      })
    }
    Some(a::ParagraphPropertiesChoice4::PictureBullet(bullet)) => {
      BulletOverride::Kind(BulletKind {
        label: Some("\u{2022}".to_string()),
        auto_number: None,
        picture_relationship_id: bullet.blip.embed.clone(),
      })
    }
    None => BulletOverride::Unspecified,
  }
}

fn paragraph_graphic_bullet_size_100mm(
  paragraph: &TextParagraph,
  paragraph_style: &ParagraphDisplayStyle,
  bullet: &BulletDisplay,
  context: TextBodyLayoutContext<'_>,
) -> Option<(i32, i32)> {
  let relationship_id = bullet.picture_relationship_id.as_deref()?;
  let resource = context.image_resources?.get(relationship_id)?;
  let first_char_height = paragraph_first_char_font_size_points100(
    paragraph,
    paragraph_style,
    context.base_style,
    context.options,
  );
  let font_height = drawingml_text_size_to_mm100(first_char_height);
  let nominal_height = match bullet.size {
    BulletSize::FollowText => font_height as f32,
    BulletSize::Percent(percent) => font_height as f32 * percent / 100.0,
    BulletSize::Points100(points100) => drawingml_text_size_to_mm100(points100) as f32,
  };
  let height_100mm = (nominal_height * 0.7).round() as i32;
  let mut width_100mm = height_100mm;
  if let Some((width, height)) =
    crate::common::drawingml_image_tile::raster_dimensions(&resource.data)
    && height > 0
  {
    width_100mm = (height_100mm as f32 * width as f32 / height as f32).round() as i32;
  }
  Some((width_100mm, height_100mm))
}

fn drawingml_text_size_to_mm100(points100: i32) -> i32 {
  sdk_units::points100_to_mm100(points100) as i32
}

fn paragraph_first_char_font_size_points100(
  paragraph: &TextParagraph,
  paragraph_style: &ParagraphDisplayStyle,
  base_style: &TextStyle,
  options: &TextLoweringOptions,
) -> i32 {
  if let Some(run_font_size) = paragraph
    .runs
    .iter()
    .filter(|run| {
      matches!(
        run.kind,
        TextRunKind::Run | TextRunKind::Field | TextRunKind::Math
      )
    })
    .find_map(|run| {
      run
        .run_properties
        .as_deref()
        .and_then(|properties| properties.font_size)
    })
  {
    return (run_font_size as f32 * options.font_scale).round() as i32;
  }
  [
    paragraph_style.direct_default_run_properties.as_deref(),
    paragraph_style.text_default_run_properties.as_deref(),
    paragraph_style.master_default_run_properties.as_deref(),
  ]
  .into_iter()
  .flatten()
  .find_map(|properties| properties.font_size)
  .map(|font_size| (font_size as f32 * options.font_scale).round() as i32)
  .unwrap_or_else(|| (base_style.font_size_pt * 100.0 * options.font_scale).round() as i32)
}

fn record_bullet_paragraph(
  summary: Option<&mut PptxLayoutSummary>,
  page_index: usize,
  paragraph_index: usize,
  paragraph: &TextParagraph,
  paragraph_style: &ParagraphDisplayStyle,
  bullet: &BulletDisplay,
) {
  let Some(summary) = summary else {
    return;
  };
  if bullet.label.is_none() && bullet.picture_relationship_id.is_none() {
    return;
  }
  summary.bullet_paragraphs.push(PptxBulletParagraphSummary {
    page_index,
    paragraph_index,
    text: paragraph
      .runs
      .iter()
      .filter(|run| {
        matches!(
          run.kind,
          TextRunKind::Run | TextRunKind::Field | TextRunKind::Math
        )
      })
      .map(|run| run.text.as_str())
      .collect(),
    character: bullet.label.clone(),
    font: bullet.font.clone(),
    left_margin_100mm: points_to_100mm(paragraph_style.left_margin_pt),
    indent_100mm: points_to_100mm(paragraph_style.indent_pt),
    graphic_width_100mm: bullet.graphic_size_100mm.map(|(width, _)| width),
    graphic_height_100mm: bullet.graphic_size_100mm.map(|(_, height)| height),
  });
}

macro_rules! bullet_fn {
  ($name:ident, $choice_ty:ty) => {
    fn $name(choice: &Option<$choice_ty>) -> BulletOverride {
      match choice {
        Some(choice) => level_bullet_label(choice),
        None => BulletOverride::Unspecified,
      }
    }
  };
}

fn default_paragraph_properties_bullet(
  choice: &Option<a::DefaultParagraphPropertiesChoice4>,
) -> BulletOverride {
  match choice {
    Some(a::DefaultParagraphPropertiesChoice4::NoBullet) => BulletOverride::Disabled,
    Some(a::DefaultParagraphPropertiesChoice4::CharacterBullet(bullet)) => {
      BulletOverride::Kind(BulletKind {
        label: character_bullet_label(&bullet.char),
        auto_number: None,
        picture_relationship_id: None,
      })
    }
    Some(a::DefaultParagraphPropertiesChoice4::AutoNumberedBullet(bullet)) => {
      BulletOverride::Kind(BulletKind {
        label: None,
        auto_number: Some(auto_number_bullet(bullet)),
        picture_relationship_id: None,
      })
    }
    Some(a::DefaultParagraphPropertiesChoice4::PictureBullet(bullet)) => {
      BulletOverride::Kind(BulletKind {
        label: Some("\u{2022}".to_string()),
        auto_number: None,
        picture_relationship_id: bullet.blip.embed.clone(),
      })
    }
    None => BulletOverride::Unspecified,
  }
}

bullet_fn!(
  level1_paragraph_properties_bullet,
  a::Level1ParagraphPropertiesChoice4
);
bullet_fn!(
  level2_paragraph_properties_bullet,
  a::Level2ParagraphPropertiesChoice4
);
bullet_fn!(
  level3_paragraph_properties_bullet,
  a::Level3ParagraphPropertiesChoice4
);
bullet_fn!(
  level4_paragraph_properties_bullet,
  a::Level4ParagraphPropertiesChoice4
);
bullet_fn!(
  level5_paragraph_properties_bullet,
  a::Level5ParagraphPropertiesChoice4
);
bullet_fn!(
  level6_paragraph_properties_bullet,
  a::Level6ParagraphPropertiesChoice4
);
bullet_fn!(
  level7_paragraph_properties_bullet,
  a::Level7ParagraphPropertiesChoice4
);
bullet_fn!(
  level8_paragraph_properties_bullet,
  a::Level8ParagraphPropertiesChoice4
);
bullet_fn!(
  level9_paragraph_properties_bullet,
  a::Level9ParagraphPropertiesChoice4
);

trait BulletChoice {
  fn no_bullet(&self) -> bool;
  fn character(&self) -> Option<String>;
  fn auto_number(&self) -> Option<AutoNumberBullet>;
  fn picture_relationship_id(&self) -> Option<String>;
}

macro_rules! impl_bullet_choice {
  ($ty:ty) => {
    impl BulletChoice for $ty {
      fn no_bullet(&self) -> bool {
        matches!(self, Self::NoBullet)
      }

      fn character(&self) -> Option<String> {
        match self {
          Self::CharacterBullet(bullet) => character_bullet_label(&bullet.char),
          _ => None,
        }
      }

      fn auto_number(&self) -> Option<AutoNumberBullet> {
        match self {
          Self::AutoNumberedBullet(bullet) => Some(auto_number_bullet(bullet)),
          _ => None,
        }
      }

      fn picture_relationship_id(&self) -> Option<String> {
        match self {
          Self::PictureBullet(bullet) => bullet.blip.embed.clone(),
          _ => None,
        }
      }
    }
  };
}

impl_bullet_choice!(a::Level1ParagraphPropertiesChoice4);
impl_bullet_choice!(a::Level2ParagraphPropertiesChoice4);
impl_bullet_choice!(a::Level3ParagraphPropertiesChoice4);
impl_bullet_choice!(a::Level4ParagraphPropertiesChoice4);
impl_bullet_choice!(a::Level5ParagraphPropertiesChoice4);
impl_bullet_choice!(a::Level6ParagraphPropertiesChoice4);
impl_bullet_choice!(a::Level7ParagraphPropertiesChoice4);
impl_bullet_choice!(a::Level8ParagraphPropertiesChoice4);
impl_bullet_choice!(a::Level9ParagraphPropertiesChoice4);

fn level_bullet_label(choice: &impl BulletChoice) -> BulletOverride {
  if choice.no_bullet() {
    BulletOverride::Disabled
  } else if let Some(character) = choice.character() {
    BulletOverride::Kind(BulletKind {
      label: Some(character),
      auto_number: None,
      picture_relationship_id: None,
    })
  } else if let Some(auto_number) = choice.auto_number() {
    BulletOverride::Kind(BulletKind {
      label: None,
      auto_number: Some(auto_number),
      picture_relationship_id: None,
    })
  } else {
    choice
      .picture_relationship_id()
      .map(|relationship_id| BulletKind {
        label: Some("\u{2022}".to_string()),
        auto_number: None,
        picture_relationship_id: Some(relationship_id),
      })
      .map(BulletOverride::Kind)
      .unwrap_or(BulletOverride::Unspecified)
  }
}

fn apply_run_properties(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  run: &TextRun,
  style: &mut TextStyle,
) {
  if run.kind == TextRunKind::Math {
    // The native OMML entry resolves its nested character properties later.
    // Seed both native zones and legacy flattened diagram runs with the
    // Office math face instead of the enclosing paragraph's text face.
    style.font_family = Some(Arc::from("Cambria Math"));
  }
  let Some(properties) = run.run_properties.as_deref() else {
    return;
  };
  apply_drawingml_run_properties(import, slide, None, properties, style);
}

fn apply_drawingml_run_properties(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  font_override: Option<&ThemeFontScheme>,
  properties: &a::RunProperties,
  style: &mut TextStyle,
) {
  apply_run_common(
    import,
    slide,
    font_override,
    RunCommon::from(properties),
    style,
  );
  if let Some(right_to_left) = properties.right_to_left.as_ref() {
    style.right_to_left = Some(
      right_to_left
        .val
        .as_ref()
        .is_none_or(|value| value.as_bool()),
    );
  }
  if let Some(fill) = properties.run_properties_choice1.as_ref() {
    apply_text_fill(import, slide, fill, style);
  }
  if let Some(outline) = properties.outline.as_deref() {
    apply_text_outline(import, slide, outline, style);
    if properties.run_properties_choice2.is_none() && style.outline_width_pt > f32::EPSILON {
      ensure_glyph_outlines(style, true);
    }
  }
  if let Some(effect) = properties.run_properties_choice2.as_ref() {
    style.drawingml_text_effects = drawingml_run_effects(import, slide, effect);
  }
  if let Some(line) = properties.run_properties_choice3.as_ref() {
    style.drawingml_underline_outline = match line {
      a::RunPropertiesChoice3::UnderlineFollowsText => None,
      a::RunPropertiesChoice3::Underline(line) => Some(Arc::new(line.to_outline())),
    };
  }
  if let Some(fill) = properties.run_properties_choice4.as_ref() {
    apply_run_underline_fill(import, slide, fill, style);
  }
  apply_run_hyperlink_style(import, slide, properties, style);
  if let Some(highlight) = properties.highlight.as_deref() {
    apply_text_highlight(import, slide, highlight, style);
  }
}

fn apply_default_run_properties(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  font_override: Option<&ThemeFontScheme>,
  properties: &a::DefaultRunProperties,
  style: &mut TextStyle,
) {
  apply_run_common(
    import,
    slide,
    font_override,
    RunCommon {
      language: properties.language.as_deref(),
      font_size: properties.font_size,
      kerning: properties.kerning,
      bold: properties.bold.as_ref().map(|value| value.as_bool()),
      italic: properties.italic.as_ref().map(|value| value.as_bool()),
      underline: properties.underline,
      strike: properties.strike,
      capital: properties.capital,
      spacing: properties.spacing,
      baseline: properties.baseline,
      latin_font: properties.latin_font.as_ref(),
      east_asian_font: properties.east_asian_font.as_ref(),
      complex_script_font: properties.complex_script_font.as_ref(),
      symbol_font: properties.symbol_font.as_ref(),
    },
    style,
  );
  if let Some(right_to_left) = properties.right_to_left.as_ref() {
    style.right_to_left = Some(
      right_to_left
        .val
        .as_ref()
        .is_none_or(|value| value.as_bool()),
    );
  }
  if let Some(fill) = properties.default_run_properties_choice1.as_ref() {
    apply_default_text_fill(import, slide, fill, style);
  }
  if let Some(outline) = properties.outline.as_deref() {
    apply_text_outline(import, slide, outline, style);
    if properties.default_run_properties_choice2.is_none() && style.outline_width_pt > f32::EPSILON
    {
      ensure_glyph_outlines(style, true);
    }
  }
  if let Some(effect) = properties.default_run_properties_choice2.as_ref() {
    style.drawingml_text_effects = drawingml_default_run_effects(import, slide, effect);
  }
  if let Some(line) = properties.default_run_properties_choice3.as_ref() {
    style.drawingml_underline_outline = match line {
      a::DefaultRunPropertiesChoice3::UnderlineFollowsText => None,
      a::DefaultRunPropertiesChoice3::Underline(line) => Some(Arc::new(line.to_outline())),
    };
  }
  if let Some(fill) = properties.default_run_properties_choice4.as_ref() {
    apply_default_run_underline_fill(import, slide, fill, style);
  }
  if let Some(highlight) = properties.highlight.as_deref() {
    apply_text_highlight(import, slide, highlight, style);
  }
}

fn drawingml_run_effects(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  effect: &a::RunPropertiesChoice2,
) -> Option<common::drawingml_image_effects::ImageEffectContainer> {
  let resolver = PptxImageEffectColorResolver {
    import,
    slide,
    chart_resource: None,
    placeholder_color: None,
  };
  let effects = match effect {
    a::RunPropertiesChoice2::EffectList(list) => {
      common::drawingml_image_effects::from_effect_list(list, None, &resolver)
    }
    a::RunPropertiesChoice2::EffectDag(dag) => {
      common::drawingml_image_effects::from_effect_dag(dag, None, &resolver)
    }
  };
  (!effects.effects.is_empty()).then_some(effects)
}

fn drawingml_default_run_effects(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  effect: &a::DefaultRunPropertiesChoice2,
) -> Option<common::drawingml_image_effects::ImageEffectContainer> {
  let resolver = PptxImageEffectColorResolver {
    import,
    slide,
    chart_resource: None,
    placeholder_color: None,
  };
  let effects = match effect {
    a::DefaultRunPropertiesChoice2::EffectList(list) => {
      common::drawingml_image_effects::from_effect_list(list, None, &resolver)
    }
    a::DefaultRunPropertiesChoice2::EffectDag(dag) => {
      common::drawingml_image_effects::from_effect_dag(dag, None, &resolver)
    }
  };
  (!effects.effects.is_empty()).then_some(effects)
}

#[derive(Default)]
struct RunCommon<'a> {
  language: Option<&'a str>,
  font_size: Option<i32>,
  kerning: Option<i32>,
  bold: Option<bool>,
  italic: Option<bool>,
  underline: Option<a::TextUnderlineValues>,
  strike: Option<a::TextStrikeValues>,
  capital: Option<a::TextCapsValues>,
  spacing: Option<ooxmlsdk::simple_type::TextPointValue>,
  baseline: Option<ooxmlsdk::simple_type::DrawingmlPercentageValue>,
  latin_font: Option<&'a a::LatinFont>,
  east_asian_font: Option<&'a a::EastAsianFont>,
  complex_script_font: Option<&'a a::ComplexScriptFont>,
  symbol_font: Option<&'a a::SymbolFont>,
}

impl<'a> From<&'a a::RunProperties> for RunCommon<'a> {
  fn from(properties: &'a a::RunProperties) -> Self {
    Self {
      language: properties.language.as_deref(),
      font_size: properties.font_size,
      kerning: properties.kerning,
      bold: properties.bold.as_ref().map(|value| value.as_bool()),
      italic: properties.italic.as_ref().map(|value| value.as_bool()),
      underline: properties.underline,
      strike: properties.strike,
      capital: properties.capital,
      spacing: properties.spacing,
      baseline: properties.baseline,
      latin_font: properties.latin_font.as_ref(),
      east_asian_font: properties.east_asian_font.as_ref(),
      complex_script_font: properties.complex_script_font.as_ref(),
      symbol_font: properties.symbol_font.as_ref(),
    }
  }
}

impl<'a> From<&'a a::EndParagraphRunProperties> for RunCommon<'a> {
  fn from(properties: &'a a::EndParagraphRunProperties) -> Self {
    Self {
      language: properties.language.as_deref(),
      font_size: properties.font_size,
      bold: properties.bold.as_ref().map(|value| value.as_bool()),
      italic: properties.italic.as_ref().map(|value| value.as_bool()),
      baseline: properties.baseline,
      latin_font: properties.latin_font.as_ref(),
      east_asian_font: properties.east_asian_font.as_ref(),
      complex_script_font: properties.complex_script_font.as_ref(),
      ..Self::default()
    }
  }
}

fn apply_run_common(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  font_override: Option<&ThemeFontScheme>,
  properties: RunCommon<'_>,
  style: &mut TextStyle,
) {
  if let Some(language) = properties.language {
    style.language = Some(Arc::from(language));
  }
  let theme_language = style.language.clone();
  let resolve_font = |typeface: &str| {
    Arc::from(
      resolve_theme_font_face(
        import,
        slide,
        font_override,
        typeface,
        theme_language.as_deref(),
      )
      .unwrap_or(typeface),
    )
  };
  if let Some(font_size) = properties.font_size {
    let font_size_pt = ooxmlsdk::units::drawingml_text_size_to_points(font_size) as f32;
    if properties.baseline.is_none() && style.baseline_shift_pt != 0.0 {
      // An inherited baseline remains a percentage when a child run changes
      // sz; keep its displacement relative to that run's new nominal size.
      let inherited_size = style
        .drawingml_nominal_font_size_pt
        .unwrap_or(style.font_size_pt);
      if inherited_size > 0.0 {
        style.baseline_shift_pt *= font_size_pt / inherited_size;
      }
    }
    style.font_size_pt = font_size_pt;
    style.drawingml_nominal_font_size_pt = Some(font_size_pt);
  }
  if let Some(minimum_size_pt) = drawingml_kerning_minimum_size_pt(properties.kerning) {
    style.kerning_minimum_size_pt = Some(minimum_size_pt);
  }
  if let Some(bold) = properties.bold {
    style.bold = bold;
  }
  if let Some(italic) = properties.italic {
    style.italic = italic;
  }
  if let Some(underline) = properties.underline {
    style.underline = underline != a::TextUnderlineValues::None;
  }
  if let Some(strike) = properties.strike {
    style.strikethrough = strike != a::TextStrikeValues::NoStrike;
  }
  if let Some(capital) = properties.capital {
    style.uppercase = capital == a::TextCapsValues::All;
    style.small_caps = capital == a::TextCapsValues::Small;
  }
  if let Some(spacing) = properties.spacing {
    style.character_spacing_pt = spacing.to_points() as f32;
  }
  if let Some(baseline) = properties.baseline {
    style.baseline_shift_pt =
      style.font_size_pt * baseline.as_drawingml_percent() as f32 / 100_000.0;
  }
  if let Some(typeface) = properties
    .latin_font
    .and_then(|font| font.typeface.as_ref())
    .filter(|typeface| !typeface.is_empty())
  {
    style.font_family = Some(resolve_font(typeface));
  }
  if let Some(typeface) = properties
    .east_asian_font
    .and_then(|font| font.typeface.as_ref())
    .filter(|typeface| !typeface.is_empty())
  {
    style.east_asia_font_family = Some(resolve_font(typeface));
  }
  if let Some(typeface) = properties
    .complex_script_font
    .and_then(|font| font.typeface.as_ref())
    .filter(|typeface| !typeface.is_empty() || style.powerpoint_font_mode.is_shape_text())
  {
    style.complex_font_family = Some(resolve_font(typeface));
  }
  if let Some(typeface) = properties
    .symbol_font
    .and_then(|font| font.typeface.as_ref())
    .filter(|typeface| !typeface.is_empty())
  {
    style.symbol_font_family = Some(resolve_font(typeface));
  }
}

fn resolve_theme_font_face<'a>(
  import: &'a PowerPointImport,
  slide: Option<&SlidePersist>,
  font_override: Option<&'a ThemeFontScheme>,
  typeface: &str,
  language: Option<&str>,
) -> Option<&'a str> {
  font_override
    .and_then(|fonts| fonts.resolve_font_for_language(typeface, language))
    .or_else(|| import.resolve_theme_font_for_slide_and_language(slide, typeface, language))
}

fn resolve_theme_font<'a>(import: &'a PowerPointImport, typeface: &'a str) -> &'a str {
  import.resolve_theme_font(typeface).unwrap_or(typeface)
}

fn display_text_paint(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  color: &Color,
) -> Option<DisplayPaint> {
  color
    .resolve_text_rgb(&mut |token| match slide {
      Some(slide) => import
        .get_scheme_color_record_for_slide(slide, token)
        .cloned(),
      None => import.get_scheme_color_record(token).cloned(),
    })
    .map(DisplayPaint::from)
}

fn apply_solid_text_fill(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  fill: &a::SolidFill,
  style: &mut TextStyle,
) {
  if let Some(paint) = fill
    .solid_fill_choice
    .as_ref()
    .and_then(Color::from_solid_fill_choice)
    .and_then(|color| display_text_paint(import, slide, &color))
  {
    style.color = paint.color;
    style.opacity = paint.opacity;
    if paint.opacity == 0.0
      && let Some(options) = &mut style.pdf_glyph_outline_options
    {
      // Curved WordArt emits the zero-alpha outline and its text carrier.
      // Preserve the solid brush so this route can identify it.
      Arc::make_mut(options).fill = Some(common::Fill::Solid(common_rgb(paint.color, 0.0)));
    }
  }
}

fn apply_text_fill(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  fill: &a::RunPropertiesChoice,
  style: &mut TextStyle,
) {
  // A direct character fill replaces the inherited fill as one property.
  // In particular, a solid run fill must discard a gradient captured from
  // the master style instead of leaving that gradient attached to the glyph
  // outline renderer.
  style.clear_searchable_glyph_fill();
  match fill {
    a::RunPropertiesChoice::NoFill(_) => {
      // ECMA-376 Part 1, 20.1.8.44: noFill applies no fill to its parent.
      // Keep the run for layout; the PDF renderer can still paint an
      // independently specified outline.
      style.color = RgbColor { r: 0, g: 0, b: 0 };
      style.opacity = 0.0;
    }
    a::RunPropertiesChoice::SolidFill(fill) => apply_solid_text_fill(import, slide, fill, style),
    a::RunPropertiesChoice::GradientFill(fill) => {
      if let Some(fill) = drawingml_text_gradient_fill(import, slide, fill) {
        style.set_searchable_glyph_fill(fill);
      }
    }
    a::RunPropertiesChoice::PatternFill(fill) => {
      style.set_searchable_glyph_fill(common::Fill::Pattern(pattern_fill_for_optional_slide(
        import, slide, fill, None,
      )));
    }
    a::RunPropertiesChoice::BlipFill(fill) => {
      style.powerpoint_text_picture_fill = Some(Arc::new((**fill).clone()));
    }
    // MS-OI29500 §20.1.8.35: Office treats grpFill in rPr as noFill.
    a::RunPropertiesChoice::GroupFill => {
      style.color = RgbColor { r: 0, g: 0, b: 0 };
      style.opacity = 0.0;
    }
  }
}

fn apply_default_text_fill(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  fill: &a::DefaultRunPropertiesChoice,
  style: &mut TextStyle,
) {
  style.clear_searchable_glyph_fill();
  match fill {
    a::DefaultRunPropertiesChoice::NoFill(_) => {
      // ECMA-376 Part 1, 20.1.8.44: noFill applies no fill to its parent.
      style.color = RgbColor { r: 0, g: 0, b: 0 };
      style.opacity = 0.0;
    }
    a::DefaultRunPropertiesChoice::SolidFill(fill) => {
      apply_solid_text_fill(import, slide, fill, style)
    }
    a::DefaultRunPropertiesChoice::GradientFill(fill) => {
      if let Some(fill) = drawingml_text_gradient_fill(import, slide, fill) {
        style.set_searchable_glyph_fill(fill);
      }
    }
    a::DefaultRunPropertiesChoice::PatternFill(fill) => {
      style.set_searchable_glyph_fill(common::Fill::Pattern(pattern_fill_for_optional_slide(
        import, slide, fill, None,
      )));
    }
    a::DefaultRunPropertiesChoice::BlipFill(fill) => {
      style.powerpoint_text_picture_fill = Some(Arc::new((**fill).clone()));
    }
    // MS-OI29500 §20.1.8.35: Office treats grpFill in defRPr as noFill.
    a::DefaultRunPropertiesChoice::GroupFill => {
      style.color = RgbColor { r: 0, g: 0, b: 0 };
      style.opacity = 0.0;
    }
  }
}

fn drawingml_text_gradient_fill(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  source: &a::GradientFill,
) -> Option<common::Fill<'static>> {
  let mut fill = gradient_fill_for_optional_slide(
    import,
    slide,
    source,
    None,
    shared_diagram::DiagramBounds {
      x: 0.0,
      y: 0.0,
      width: 1.0,
      height: 1.0,
    },
  )?;
  if let common::Fill::Gradient(gradient) = &mut fill {
    if let Some(path) = &mut gradient.path
      && path.kind == common::GradientPathKind::Circle
      && let Some(a::GradientFillChoice::PathGradientFill(source_path)) =
        source.gradient_fill_choice.as_ref()
    {
      *path = common::drawingml_gradient::resolve_path_gradient(
        source,
        source_path,
        common::Transform::default(),
      );
    }
    let constant_path_color = gradient.path.is_some()
      && gradient.stops.first().is_some_and(|first| {
        gradient.stops.iter().all(|stop| {
          (stop.color.r, stop.color.g, stop.color.b)
            == (first.color.r, first.color.g, first.color.b)
        })
      });
    if constant_path_color {
      // Office's fixed-output writer collapses a same-RGB DrawingML text path
      // gradient to its final stop, including that stop's alpha. The
      // tdf139618 Office PDF stores both WordArt lines as constant #4472c4
      // RGB images with no soft mask. This is intentionally text/path scoped:
      // Office preserves the alpha ramp for an equivalent linear shape fill
      // (gradient-multistep-transparency.pptx), and for multicolor text path
      // gradients.
      return gradient
        .stops
        .last()
        .map(|stop| common::Fill::Solid(stop.color));
    }
    // The same fixed-output stop rules apply to character fills and pens.
    // Their brush is bound to the physical line after wrapping.
    gradient.definition_bounds = None;
  }
  Some(fill)
}

fn bind_character_gradient(
  gradient: &mut common::GradientFill<'_>,
  bounds: common::Rect,
  rotation: Affine,
) {
  gradient.definition_bounds = Some(bounds);
  if let Some(path) = &mut gradient.path {
    let t = common::bind_path_transform_to_bounds(path.transform, bounds);
    let local = Affine::new([t.m11, t.m12, t.m21, t.m22, t.dx.0, t.dy.0].map(f64::from));
    path.transform = crate::xlsx::common_transform_from_affine(rotation * local);
    if path.kind == common::GradientPathKind::Circle {
      *path = common::office_circle_gradient_path(*path);
    }
  } else {
    let (start, end) = linear_gradient_line(
      bounds,
      gradient.angle_degrees.unwrap_or_default(),
      gradient.scaled,
    );
    gradient.line = Some((
      transform_point(start, rotation),
      transform_point(end, rotation),
    ));
  }
}

fn warped_text_ink_bounds(items: &[PageItem], text_metrics: &mut TextMetrics) -> Option<KurboRect> {
  items
    .iter()
    .filter_map(|item| {
      let PageItem::Text(text) = item else {
        return None;
      };
      common::drawingml_shape_raster::warped_text_glyph_bounds(
        &common_text_run(text.clone()),
        text_metrics,
      )
    })
    .reduce(|all, run| all.union(run))
}

fn has_linear_character_gradient(options: &common::PdfGlyphOutlineOptions) -> bool {
  [&options.fill, &options.outline_fill]
    .into_iter()
    .flatten()
    .any(|fill| matches!(fill, common::Fill::Gradient(gradient) if gradient.path.is_none()))
}

fn bind_character_linear_gradients(items: &mut [PageItem], bounds: common::Rect) {
  if bounds.size.width.0 <= 0.0 || bounds.size.height.0 <= 0.0 {
    return;
  }
  for item in items {
    let PageItem::Text(text) = item else { continue };
    let Some(options) = &mut text.style.pdf_glyph_outline_options else {
      continue;
    };
    if !has_linear_character_gradient(options) {
      continue;
    }
    let options = Arc::make_mut(options);
    // A one-word paint change still uses the advance of the complete line.
    // The vertical brush starts at the line box before the font baseline adjustment.
    for fill in [&mut options.fill, &mut options.outline_fill]
      .into_iter()
      .flatten()
    {
      if let common::Fill::Gradient(gradient) = fill
        && gradient.path.is_none()
      {
        bind_character_gradient(gradient, bounds, Affine::IDENTITY);
      }
    }
    if let Some(gradient) = options
      .outline_stroke
      .as_mut()
      .and_then(|s| s.gradient.as_mut())
      && gradient.path.is_none()
    {
      bind_character_gradient(gradient, bounds, Affine::IDENTITY);
    }
  }
}

fn ensure_glyph_outlines(style: &mut TextStyle, searchable: bool) {
  style.pdf_glyph_outlines = true;
  let options = Arc::make_mut(style.pdf_glyph_outline_options.get_or_insert_with(|| {
    Arc::new(common::PdfGlyphOutlineOptions {
      semantic_text_overlay: true,
      ..Default::default()
    })
  }));
  options.gdi_synthetic_bold = true;
  options.semantic_text_overlay &= searchable;
}

fn apply_text_outline(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  outline: &a::Outline,
  style: &mut TextStyle,
) {
  // ECMA-376 Part 1, 20.1.2.2.24 defines a:ln as the outline style for both
  // shapes and text. Character outlines participate in the same run-property
  // inheritance as the adjacent fill: an omitted a:ln keeps the inherited
  // value, while an explicit noFill removes it.
  let Some(line) = LineProperties::from_dml_outline(outline) else {
    return;
  };
  if matches!(line.fill, LineFill::None) {
    style.outline_color = None;
    style.outline_opacity = 1.0;
    style.outline_width_pt = 0.0;
    if let Some(current) = style.pdf_glyph_outline_options.as_deref() {
      let mut options = current.clone();
      options.outline_fill = None;
      options.outline_stroke = None;
      style.pdf_glyph_outline_options = Some(Arc::new(options));
    }
    return;
  }
  // PowerPoint snaps a painted character outline to the printer grid and
  // retains a hairline for zero and sub-dot widths. An authored paint with
  // no width uses the default pen.
  if line.width_emu.is_some() || !matches!(line.fill, LineFill::Unspecified) {
    style.outline_width_pt = units::quantize_points_to_office_print_grid(line_width_points(&line))
      .max(units::OFFICE_FIXED_OUTPUT_HAIRLINE_PT);
  }
  let vector_outline_fill = match &line.fill {
    LineFill::Gradient(fill) => drawingml_text_gradient_fill(import, slide, fill),
    LineFill::ResolvedPattern(pattern) => Some(common::Fill::Pattern(**pattern)),
    LineFill::Pattern(fill) => Some(common::Fill::Pattern(pattern_fill_for_optional_slide(
      import, slide, fill, None,
    ))),
    LineFill::Unspecified | LineFill::None | LineFill::Solid(_) => None,
  };
  // A width-only line changes the inherited outline width without replacing
  // its inherited paint. A solid fill replaces both color and opacity.
  if let Some(mut stroke) = line_stroke(import, slide, &line) {
    // Character outlines share the run color transform and printer pen
    // with a:uLnTx, including theme saturation and fractional EMU widths.
    if let LineFill::Solid(Some(color)) = &line.fill
      && let Some(paint) = display_text_paint(import, slide, color)
    {
      stroke.style.color = paint.color;
      stroke.opacity = paint.opacity;
      stroke.common.color = common_rgb(paint.color, paint.opacity);
    }
    stroke.common.width = common::Pt(style.outline_width_pt);
    style.outline_color = Some(stroke.style.color);
    style.outline_opacity = stroke.opacity;
    ensure_glyph_outlines(style, true);
    let mut options = style
      .pdf_glyph_outline_options
      .as_deref()
      .cloned()
      .unwrap_or_default();
    let mut common_stroke = stroke.common;
    if let Some(fill) = vector_outline_fill {
      options.outline_fill = Some(fill.clone());
      match fill {
        common::Fill::Gradient(gradient) => common_stroke.gradient = Some(gradient),
        common::Fill::Pattern(pattern) => common_stroke.pattern = Some(pattern),
        common::Fill::Solid(color) => common_stroke.color = color,
        common::Fill::None
        | common::Fill::Theme(_)
        | common::Fill::Image { .. }
        | common::Fill::Texture(_) => {}
      }
    } else {
      options.outline_fill = None;
    }
    options.outline_stroke = Some(common_stroke);
    style.pdf_glyph_outline_options = Some(Arc::new(options));
  } else if let Some(current) = style.pdf_glyph_outline_options.as_deref()
    && let Some(mut inherited_stroke) = current.outline_stroke.clone()
  {
    inherited_stroke.width = common::Pt(style.outline_width_pt);
    let mut options = current.clone();
    options.outline_stroke = Some(inherited_stroke);
    style.pdf_glyph_outline_options = Some(Arc::new(options));
  }
}

fn apply_text_highlight(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  highlight: &a::Highlight,
  style: &mut TextStyle,
) {
  // imports a:highlight (CT_Color) through ColorContext into CharBackColor.
  if let Some(color) = highlight
    .highlight_choice
    .as_ref()
    .and_then(Color::from_highlight_choice)
    .and_then(|color| display_text_paint(import, slide, &color))
  {
    style.highlight = Some(color.color);
  }
}

fn apply_run_underline_fill(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  fill: &a::RunPropertiesChoice4,
  style: &mut TextStyle,
) {
  match fill {
    a::RunPropertiesChoice4::UnderlineFillText => {
      style.underline_color = None;
      style.drawingml_underline_fill = None;
    }
    a::RunPropertiesChoice4::UnderlineFill(fill) => {
      apply_underline_fill(import, slide, fill, style)
    }
  }
}

fn apply_default_run_underline_fill(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  fill: &a::DefaultRunPropertiesChoice4,
  style: &mut TextStyle,
) {
  match fill {
    a::DefaultRunPropertiesChoice4::UnderlineFillText => {
      style.underline_color = None;
      style.drawingml_underline_fill = None;
    }
    a::DefaultRunPropertiesChoice4::UnderlineFill(fill) => {
      apply_underline_fill(import, slide, fill, style)
    }
  }
}

fn apply_underline_fill(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  fill: &a::UnderlineFill,
  style: &mut TextStyle,
) {
  let Some(choice) = fill.underline_fill_choice.as_ref() else {
    return;
  };
  let paint = match choice {
    a::UnderlineFillChoice::SolidFill(fill) => {
      let Some(paint) = fill
        .solid_fill_choice
        .as_ref()
        .and_then(Color::from_solid_fill_choice)
        .and_then(|color| display_text_paint(import, slide, &color))
      else {
        return;
      };
      style.underline_color = Some(paint.color);
      style.drawingml_underline_fill = (paint.opacity < 1.0)
        .then(|| Arc::new(common::Fill::Solid(common_rgb(paint.color, paint.opacity))));
      return;
    }
    a::UnderlineFillChoice::GradientFill(fill) => drawingml_text_gradient_fill(import, slide, fill),
    a::UnderlineFillChoice::PatternFill(fill) => Some(common::Fill::Pattern(
      pattern_fill_for_optional_slide(import, slide, fill, None),
    )),
    a::UnderlineFillChoice::NoFill(_) | a::UnderlineFillChoice::GroupFill => {
      Some(common::Fill::None)
    }
    a::UnderlineFillChoice::BlipFill(_) => None,
  };
  if let Some(paint) = paint {
    style.underline_color = None;
    style.drawingml_underline_fill = Some(Arc::new(paint));
  }
}

fn apply_run_hyperlink_style(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  properties: &a::RunProperties,
  style: &mut TextStyle,
) {
  // PowerPoint uses the click appearance when a run has both link events.
  // The appearance also applies to action-only links with an empty r:id.
  let Some(extensions) = properties
    .hyperlink_on_click
    .as_ref()
    .map(|link| &link.hyperlink_extension_list)
    .or_else(|| {
      properties
        .hyperlink_on_mouse_over
        .as_ref()
        .map(|link| &link.hyperlink_extension_list)
    })
  else {
    return;
  };
  style.underline = true;
  // MS-ODRAWXML §2.35. A recognized tx extension keeps the run's fill,
  // including inherited, gradient and noFill paints.
  if extensions.as_ref().is_some_and(|list| {
    list.hyperlink_extension.iter().any(|ext| {
      ext
        .uri
        .eq_ignore_ascii_case("{A12FA001-AC4F-418D-AE19-62706E023703}")
        && matches!(&ext.hyperlink_extension_choice,
          Some(a::HyperlinkExtensionChoice::HyperlinkColor(color))
            if color.val == ooxmlsdk::schemas::ahyp::HyperlinkColorEnum::Tx)
    })
  }) {
    return;
  }
  let color = Color::Scheme(SchemeColor {
    value: a::SchemeColorValues::Hyperlink,
    transformations: Vec::new(),
  });
  if let Some(color) = display_text_paint(import, slide, &color) {
    style.clear_searchable_glyph_fill();
    style.color = color.color;
    style.opacity = color.opacity;
  }
}

#[derive(Clone, Copy, Debug)]
struct DisplayPaint {
  color: RgbColor,
  opacity: f32,
}

impl From<ResolvedColor> for DisplayPaint {
  fn from(color: ResolvedColor) -> Self {
    Self {
      color: RgbColor {
        r: color.r,
        g: color.g,
        b: color.b,
      },
      opacity: color_opacity(color.alpha),
    }
  }
}

#[derive(Clone, Debug)]
struct DisplayStroke {
  style: BorderStyle,
  opacity: f32,
  common: common::Stroke<'static>,
}

fn shape_common_fill(
  import: &PowerPointImport,
  slide: &SlidePersist,
  shape: &Shape,
  fill: &FillProperties,
  frame: TextFrame,
) -> Option<common::Fill<'static>> {
  if !matches!(fill.kind, FillKind::SlideBackground) {
    let mut paint = common_fill_for_optional_slide(import, Some(slide), fill)?;
    if let common::Fill::Pattern(pattern) = &mut paint {
      // PowerPoint selects the page-aligned tile at the transformed local
      // origin. Rotation and flips move that origin without turning the hatch.
      let near = transform_shape_point(common_point(frame.x_pt, frame.y_pt), frame, shape);
      pattern.anchor_to_tile_grid(near, common::Point::default());
    }
    return Some(paint);
  }

  let Some(ResolvedSlideBackground {
    fill: background, ..
  }) = resolved_slide_background(import, slide)
  else {
    let paint = default_page_background_paint();
    return Some(common::Fill::Solid(common_rgb(paint.color, paint.opacity)));
  };
  match background.kind {
    FillKind::None => {
      let paint = default_page_background_paint();
      Some(common::Fill::Solid(common_rgb(paint.color, paint.opacity)))
    }
    _ => common_fill_for_optional_slide(import, Some(slide), &background),
  }
}

fn common_fill_for_optional_slide(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  fill: &FillProperties,
) -> Option<common::Fill<'static>> {
  match &fill.kind {
    FillKind::Solid(color) => color
      .as_ref()
      .and_then(|color| {
        display_paint_for_optional_slide(import, slide, color, fill.placeholder_color.as_ref())
      })
      .map(|paint| common::Fill::Solid(common_rgb(paint.color, paint.opacity))),
    FillKind::ResolvedBrush(fill) => Some((**fill).clone()),
    FillKind::Pattern(pattern) => Some(common::Fill::Pattern(pattern_fill_for_optional_slide(
      import,
      slide,
      pattern,
      fill.placeholder_color.as_ref(),
    ))),
    FillKind::None
    | FillKind::SlideBackground
    | FillKind::Group
    | FillKind::Gradient(_)
    | FillKind::Blip(_) => None,
  }
}

fn pattern_fill_for_optional_slide(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  fill: &a::PatternFill,
  placeholder_color: Option<&Color>,
) -> common::PatternFill {
  let foreground = fill
    .foreground_color
    .as_ref()
    .and_then(|color| color.foreground_color_choice.as_ref())
    .and_then(Color::from_foreground_color_choice)
    .and_then(|color| display_paint_for_optional_slide(import, slide, &color, placeholder_color))
    .map(|paint| common_rgb(paint.color, paint.opacity))
    .unwrap_or(common::Color {
      r: 0,
      g: 0,
      b: 0,
      a: u8::MAX,
    });
  let background = fill
    .background_color
    .as_ref()
    .and_then(|color| color.background_color_choice.as_ref())
    .and_then(Color::from_background_color_choice)
    .and_then(|color| display_paint_for_optional_slide(import, slide, &color, placeholder_color))
    .map(|paint| common_rgb(paint.color, paint.opacity))
    .unwrap_or(common::Color {
      r: u8::MAX,
      g: u8::MAX,
      b: u8::MAX,
      a: u8::MAX,
    });
  common::PatternFill::drawingml(
    common::drawingml_pattern::hatch_style(fill.preset),
    foreground,
    background,
  )
}

fn default_page_background_paint() -> DisplayPaint {
  DisplayPaint {
    color: RgbColor {
      r: 255,
      g: 255,
      b: 255,
    },
    opacity: 1.0,
  }
}

fn line_width_points(line: &LineProperties) -> f32 {
  line.width_emu.map(units::emu_to_points).unwrap_or(0.75)
}

fn line_stroke(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  line: &LineProperties,
) -> Option<DisplayStroke> {
  let pattern_paint = |pattern: common::PatternFill| {
    (
      DisplayPaint {
        color: RgbColor {
          r: pattern.foreground.r,
          g: pattern.foreground.g,
          b: pattern.foreground.b,
        },
        opacity: opacity_from_common_color(pattern.foreground),
      },
      Some(pattern),
    )
  };
  let (paint, pattern) = match &line.fill {
    LineFill::Solid(color) => (
      color.as_ref().and_then(|color| {
        display_paint_for_optional_slide_with_transform_precision(
          import,
          slide,
          color,
          line.placeholder_color.as_ref(),
        )
      })?,
      None,
    ),
    LineFill::ResolvedPattern(pattern) => pattern_paint(**pattern),
    LineFill::Pattern(fill) => pattern_paint(pattern_fill_for_optional_slide(
      import,
      slide,
      fill,
      line.placeholder_color.as_ref(),
    )),
    LineFill::Gradient(fill) => {
      let paint = fill
        .gradient_stop_list
        .as_ref()
        .and_then(|list| list.gradient_stop.first())
        .and_then(|stop| stop.gradient_stop_choice.as_ref())
        .and_then(Color::from_gradient_stop_choice)
        .and_then(|color| {
          display_paint_for_optional_slide(import, slide, &color, line.placeholder_color.as_ref())
        })?;
      (paint, None)
    }
    LineFill::Unspecified | LineFill::None => return None,
  };
  let width_pt = line_width_points(line);
  let mut common = common::Stroke {
    width: common::Pt(width_pt),
    color: common_rgb(paint.color, paint.opacity),
    pattern,
    ..Default::default()
  };
  if let Some(outline) = line.source_outline.as_deref() {
    common::drawingml_stroke::apply_outline_style(&mut common, outline);
  }
  Some(DisplayStroke {
    style: BorderStyle {
      width_pt,
      spacing_pt: 0.0,
      color: paint.color,
      compound: false,
      compound_pattern: crate::model::BorderCompoundPattern::Equal,
      dash_pattern: crate::model::BorderDashPattern::Solid,
      shadow: false,
      relief: None,
    },
    opacity: paint.opacity,
    common,
  })
}

fn opacity_from_common_color(color: common::Color) -> f32 {
  f32::from(color.a) / f32::from(u8::MAX)
}

fn display_paint(
  import: &PowerPointImport,
  color: &Color,
  placeholder_color: Option<&Color>,
) -> Option<DisplayPaint> {
  let color = import.resolve_color(color, placeholder_color)?;
  Some(color.into())
}

fn display_paint_for_slide(
  import: &PowerPointImport,
  slide: &SlidePersist,
  color: &Color,
  placeholder_color: Option<&Color>,
) -> Option<DisplayPaint> {
  let color = import.resolve_color_for_slide(slide, color, placeholder_color)?;
  Some(color.into())
}

fn display_paint_for_optional_slide(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  color: &Color,
  placeholder_color: Option<&Color>,
) -> Option<DisplayPaint> {
  match slide {
    Some(slide) => display_paint_for_slide(import, slide, color, placeholder_color),
    None => display_paint(import, color, placeholder_color),
  }
}

fn display_paint_for_optional_slide_with_transform_precision(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  color: &Color,
  placeholder_color: Option<&Color>,
) -> Option<DisplayPaint> {
  // Office retains transform precision for outline, gradient and effect
  // colors. Stroke operands and gradient endpoints expose saturation above
  // 100% until the channels are clipped at the sRGB conversion.
  let mut scheme_resolver = |token| match slide {
    Some(slide) => import
      .get_scheme_color_record_for_slide(slide, token)
      .cloned(),
    None => import.get_scheme_color_record(token).cloned(),
  };
  let color =
    color.resolve_rgb_preserving_transform_precision(&mut scheme_resolver, placeholder_color)?;
  Some(color.into())
}

fn display_paint_for_gradient_stop(
  import: &PowerPointImport,
  slide: Option<&SlidePersist>,
  color: &Color,
  placeholder_color: Option<&Color>,
) -> Option<DisplayPaint> {
  // PowerPoint uses black for a local gradient stop whose phClr has no style binding.
  const BLACK: Color = Color::RgbPercent(RgbPercentColor {
    red: 0,
    green: 0,
    blue: 0,
    transformations: Vec::new(),
  });
  display_paint_for_optional_slide_with_transform_precision(
    import,
    slide,
    color,
    placeholder_color.or(Some(&BLACK)),
  )
}

fn color_opacity(alpha: i32) -> f32 {
  alpha.clamp(0, 100_000) as f32 / 100_000.0
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn slide_dashes_include_projecting_caps_and_follow_the_final_path() {
    use common::{Pt, Stroke, StrokeCap, StrokeDashPreset};
    let mut path = common::PathItem {
      stroke: Some(Stroke {
        width: Pt(2.0),
        cap: Some(StrokeCap::Square),
        preset_dash: Some(StrokeDashPreset::SystemDashDot),
        ..Default::default()
      }),
      ..Default::default()
    };
    let mut open = path.clone();
    realize_slide_dashes(&mut open);
    let stroke = open.stroke.unwrap();
    assert_eq!(stroke.cap, Some(StrokeCap::Square));
    assert_eq!(
      stroke.resolved_dash().unwrap(),
      [Pt(4.), Pt(4.), Pt(0.), Pt(4.)]
    );

    path.closed = true;
    path.commands =
      common::drawingml_geometry::rectangle_path_commands(common_rect(1., 2., 5., 6.));
    let mut square = path.clone();
    realize_slide_dashes(&mut square);
    let stroke = square.stroke.unwrap();
    assert_eq!(stroke.cap, Some(StrokeCap::Flat));
    assert_eq!(
      stroke.resolved_dash().unwrap(),
      [Pt(6.), Pt(2.), Pt(2.), Pt(2.)]
    );
    assert_eq!(
      square.commands,
      common::drawingml_geometry::rectangle_path_commands(common_rect(1., 8., 5., -6.))
    );

    let stroke = path.stroke.as_mut().unwrap();
    stroke.cap = Some(StrokeCap::Round);
    stroke.preset_dash = None;
    stroke.dash = Some(vec![Pt(6.), Pt(2.), Pt(1.), Pt(3.)]);
    realize_slide_dashes(&mut path);
    let stroke = path.stroke.unwrap();
    assert_eq!(stroke.cap, Some(StrokeCap::Round));
    assert_eq!(
      stroke.resolved_dash().unwrap(),
      [Pt(4.), Pt(4.), Pt(0.), Pt(5.)]
    );
  }

  #[test]
  fn native_math_survives_import_and_bidi_as_an_inline_object() {
    use ooxmlsdk::sdk::SdkType;
    let source = r#"<a:txBody xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:a14="http://schemas.microsoft.com/office/drawing/2010/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><a:bodyPr/><a:p><a14:m><m:oMathPara><m:oMathParaPr><m:jc m:val="right"/></m:oMathParaPr><m:oMath><m:rad><m:radPr><m:degHide m:val="1"/></m:radPr><m:deg/><m:e><m:r><a:rPr sz="3600"/><m:t>x+1</m:t></m:r></m:e></m:rad></m:oMath></m:oMathPara></a14:m></a:p></a:txBody>"#;
    let body = TextBody::from_dml(&a::TextBody::from_bytes(source.as_bytes()).unwrap());
    let run = &body.paragraphs[0].runs[0];
    assert_eq!(run.kind, TextRunKind::Math);
    assert!(run.text.contains('√'));
    let math = Rc::new(
      drawingml_math_layout(
        run.math_source.as_deref().unwrap(),
        &TextStyle {
          font_size_pt: 18.0,
          ..TextStyle::default()
        },
        true,
        None,
        &|properties, style| {
          if let Some(size) = properties.font_size {
            style.font_size_pt = size as f32 / 100.0;
          }
        },
      )
      .unwrap(),
    );
    assert_eq!(math.style.font_size_pt, 36.0);
    let width = math.width_pt;
    assert!(width > 0.0);
    let mut line = TextLine {
      width_pt: width,
      runs: vec![TextLineRun {
        trailing_spaces: 0,
        run,
        text: "\u{fffc}".into(),
        width_pt: width,
        style: math.style.clone(),
        kind: TextLineRunKind::Text,
        math: Some(math.clone()),
      }],
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    reorder_text_line_bidi(&mut line, true, &mut metrics);
    assert_eq!(line.runs.len(), 1);
    assert_eq!(line.width_pt, width);
    assert_eq!(
      math_line_alignment(&line),
      Some(a::TextAlignmentTypeValues::Right)
    );
    let mut items = Vec::new();
    push_office_math_item(
      &mut items,
      &math,
      10.0,
      60.0,
      &TextLoweringOptions::from_text_body(&body),
      None,
    );
    let [PageItem::Image(image)] = items.as_slice() else {
      panic!("one native math image");
    };
    assert_eq!(
      image.content_type.as_deref(),
      Some("application/vnd.ooxmlsdk.office-math+xml")
    );
    let svg = std::str::from_utf8(&image.data).unwrap();
    assert!(svg.contains("ooxmlsdk-math-visible-"));
    assert!(svg.contains("font-size=\"36.0000\""));
    let original_center = (
      image.x_pt + image.width_pt / 2.0,
      image.y_pt + image.height_pt / 2.0,
    );
    let original_size = (image.width_pt, image.height_pt);
    // Both vector math and picture bullets remain inline painted content:
    // rotating the host keeps their size and rotates their placement/pixels.
    let mut picture_bullet = image.clone();
    picture_bullet.content_type = Some("image/png".to_string());
    items.push(PageItem::Image(picture_bullet));
    rotate_text_items_about(&mut items, (0.0, 0.0), 90.0);
    for item in &items {
      let PageItem::Image(image) = item else {
        unreachable!();
      };
      assert_eq!((image.width_pt, image.height_pt), original_size);
      assert_eq!(image.rotation_deg, 90.0);
      assert!((image.x_pt + image.width_pt / 2.0 + original_center.1).abs() < 0.001);
      assert!((image.y_pt + image.height_pt / 2.0 - original_center.0).abs() < 0.001);
    }
  }

  #[test]
  fn smartart_text_transform_keeps_its_rectangle_and_composes_rotations() {
    use ooxmlsdk::sdk::SdkType;

    for (shape_angle, text_angle) in [(90, -90), (30, 15), (-45, 15)] {
      let xml = format!(
        r#"<dsp:sp xmlns:dsp="http://schemas.microsoft.com/office/drawing/2008/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" modelId="0"><dsp:nvSpPr><dsp:cNvPr id="1" name="test"/><dsp:cNvSpPr/></dsp:nvSpPr><dsp:spPr><a:xfrm rot="{}"><a:off x="1270000" y="2540000"/><a:ext cx="3810000" cy="2540000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></dsp:spPr><dsp:txXfrm rot="{}"><a:off x="1524000" y="2921000"/><a:ext cx="2032000" cy="1270000"/></dsp:txXfrm></dsp:sp>"#,
        shape_angle * 60_000,
        text_angle * 60_000
      );
      let shape = dsp::Shape::from_bytes(xml.as_bytes()).unwrap();
      let parent = DiagramDrawingTransform(Affine::translate((7.0, 11.0)));
      let bounds =
        diagram_text_transform_bounds(shape.transform2_d.as_deref().unwrap(), parent).unwrap();
      assert_eq!(
        (bounds.x, bounds.y, bounds.width, bounds.height),
        (127.0, 241.0, 160.0, 100.0)
      );
      let shape_bounds = diagram_shape_bounds(&shape.shape_properties, parent).unwrap();
      let frame = diagram_drawing_text_frame(&shape, shape_bounds, parent, &TextBody::default());
      assert_eq!(frame.rotation_deg, (shape_angle + text_angle) as f32);
      assert_eq!(
        frame.rotation_center_pt,
        if shape_angle + text_angle == 0 {
          None
        } else {
          Some((207.0, 291.0))
        }
      );
    }
  }

  #[test]
  fn solid_source_stroke_minimum_preserves_absence_and_wider_lines() {
    for (authored, scale, realized) in [
      (0.0, 1.0, 1.0),
      (0.01, 1.0, 1.0),
      (0.5, 1.0, 1.0),
      (0.75, 1.0, 1.0),
      (1.0, 1.0, 1.0),
      (1.01, 1.0, 1.01),
      (1.5, 1.0, 1.5),
      (2.5, 1.0, 2.5),
      (0.25, 0.43, 0.43),
      (0.86, 0.43, 0.86),
    ] {
      let stroke = common::Stroke {
        width: common::Pt(authored),
        ..Default::default()
      };
      let mut items = [
        common::DisplayItem::Path(common::PathItem {
          stroke: Some(stroke.clone()),
          ..Default::default()
        }),
        common::DisplayItem::Rect(common::RectItem {
          stroke: Some(stroke.clone()),
          ..Default::default()
        }),
        common::DisplayItem::Line(common::LineItem {
          start: common_point(0.0, 0.0),
          end: common_point(10.0, 0.0),
          stroke: stroke.clone(),
          kind: common::LineKind::Stroke,
        }),
        common::DisplayItem::Path(common::PathItem::default()),
      ];
      realize_powerpoint_solid_source_strokes(&mut items, scale);
      let expected = common::Stroke {
        width: common::Pt(realized),
        ..stroke
      };
      assert!(
        matches!(&items[0], common::DisplayItem::Path(path) if path.stroke.as_ref() == Some(&expected))
      );
      assert!(
        matches!(&items[1], common::DisplayItem::Rect(rect) if rect.stroke.as_ref() == Some(&expected))
      );
      assert!(matches!(&items[2], common::DisplayItem::Line(line) if line.stroke == expected));
      assert!(matches!(&items[3], common::DisplayItem::Path(path) if path.stroke.is_none()));
    }
  }

  #[test]
  fn picture_paint_opacity_does_not_include_rasterized_clip_coverage() {
    let rgb = image::DynamicImage::ImageRgb8(image::RgbImage::new(3, 2));
    assert_eq!(uniform_image_paint_opacity(&rgb), Some(1.0));
    for alpha in [0, 64, 128, 255] {
      let mut source = image::RgbaImage::from_pixel(3, 2, image::Rgba([16, 32, 48, alpha]));
      source.put_pixel(0, 0, image::Rgba([250, 150, 50, alpha]));
      assert_eq!(
        uniform_image_paint_opacity(&source.clone().into()),
        Some(f32::from(alpha) / 255.0)
      );
      source.put_pixel(2, 1, image::Rgba([16, 32, 48, alpha.wrapping_add(1)]));
      assert_eq!(uniform_image_paint_opacity(&source.into()), None);
    }
  }

  #[test]
  fn powerpoint_shape_camera_and_screen_allocation_keep_separate_edges() {
    // PowerPoint at Screen quality. A rounded PDF edge considered as a
    // whole pixel would allocate 58 rows instead of the native 57.
    let rect = common_rect(317.90552, 25.07063, 60.13992, 42.058662);
    let target = PowerPoint3dViewport::Shape
      .target(rect, None, 96.0 / 72.0)
      .unwrap();
    assert_eq!(
      (target.mapping.width_px, target.mapping.height_px),
      (82, 57)
    );
    assert!((target.surface_bounds.origin.x.0 - (rect.origin.x.0 - 0.24)).abs() < 0.001);
    let margin = (rect.origin.y.0 - target.surface_bounds.origin.y.0) * target.mapping.scale_y;
    // Three uncovered samples of eight at the top and bottom straight edges.
    assert_eq!((margin * 8.0).round(), 3.0);
  }

  #[test]
  fn powerpoint_projected_picture_snaps_printer_edges_to_an_eighth_pixel() {
    let scene = a::Scene3DType {
      camera: Box::new(a::Camera {
        preset: a::PresetCameraValues::PerspectiveContrastingRightFacing,
        field_of_view: Some(30 * 60_000),
        zoom: Some("110%".parse().unwrap()),
        ..Default::default()
      }),
      ..Default::default()
    };
    let shape = a::Shape3DType {
      extrusion_height: Some("76200".parse().unwrap()),
      ..Default::default()
    };
    let frame = common_rect(
      1_318_545.0 / 12_700.0,
      1_776_940.0 / 12_700.0,
      2_053_313.0 / 12_700.0,
      662_661.0 / 12_700.0,
    );
    let camera =
      common::drawingml_3d::fixed_output_shape_camera_projection(&scene, 0.0, [0.0; 2]).unwrap();
    let (target, _) = projected_solid_target(
      frame,
      frame,
      None,
      camera,
      super::ProjectedSolidSource::SlidePicture,
      &shape,
      96.0 / 72.0,
    )
    .unwrap();
    assert_eq!(
      (target.mapping.width_px, target.mapping.height_px),
      (185, 121)
    );
  }

  #[test]
  fn translated_shape_keeps_its_local_extents_across_a_printer_edge() {
    let shape = Shape::new(ShapeService::Custom);
    for emu in [-1, 0, 1] {
      let shift = units::emu_to_points(106_680 + emu);
      let frame = TextFrame {
        x_pt: 210.0 + shift,
        y_pt: 192.0 + shift,
        width_pt: 306.0,
        height_pt: 168.0,
      };
      let bounds = super::transformed_shape_bounds(frame, &shape);
      assert_eq!(bounds.size.width.0, frame.width_pt);
      assert_eq!(bounds.size.height.0, frame.height_pt);
    }
  }

  #[test]
  fn powerpoint_static_3d_grid_retains_world_phase_and_scene_aa_guard() {
    use common::drawingml_image_effects::{ImageEffectContainer, ImageEffectContainerKind};
    let empty = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: vec![],
    };
    let frame = |shift: f32, width_scale: f32| {
      crate::model::common_rect(
        4_114_483.0 / 12_700.0 + shift,
        476_592.0 / 12_700.0 + shift,
        813_661.0 / 12_700.0 * width_scale,
        5_749_202.0 / 12_700.0,
      )
    };
    // Original-config Office position controls: extent alone is unchanged.
    for (shift, expected) in [(0.0, (87, 606)), (0.25, (88, 606)), (0.5, (87, 605))] {
      let target = PowerPoint3dViewport::PrinterAligned
        .target(frame(shift, 1.0), Some(&empty), 96.0 / 72.0)
        .unwrap();
      assert_eq!(
        (target.mapping.width_px, target.mapping.height_px),
        expected
      );
      assert_eq!(target.geometry_mapping.scale_x, target.mapping.scale_x);
      assert_eq!(target.geometry_mapping.scale_y, target.mapping.scale_y);
      assert_eq!(
        target.geometry_mapping.translate_x,
        target.mapping.translate_x - 0.5
      );
      assert_eq!(
        target.geometry_mapping.translate_y,
        target.mapping.translate_y - 0.5
      );
    }
    // The unstroked source's right edge separates a three-dot guard from
    // half a CSS pixel. Both native export densities enclose the same dots.
    let button = common_rect(
      6_000_762.0 / 12_700.0,
      6_000_768.0 / 12_700.0,
      2_071_703.0 / 12_700.0,
      571_504.0 / 12_700.0,
    );
    for dpi in [96.0, 200.0] {
      let target = PowerPoint3dViewport::PrinterAligned
        .target(button, None, dpi / 72.0)
        .unwrap();
      assert!((target.surface_bounds.origin.x.0 - 472.2).abs() < 0.001);
      assert!((target.surface_bounds.size.width.0 - 163.68).abs() < 0.001);
    }
    // The enclosing SmartArt scene crosses two exact output-pixel edges.
    // Promoting rounded f32 points to f64 used to allocate 1206 × 478.
    let scene = crate::model::common_rect(119.5044, 137.1158, 432.9881, 171.0821);
    let target = PowerPoint3dViewport::PrinterAligned
      .target(scene, None, 200.0 / 72.0)
      .unwrap();
    assert_eq!(
      (target.mapping.width_px, target.mapping.height_px),
      (1205, 477)
    );
    let mut shadow = common::drawingml_image_effects::offset_outer_shadow_with_identity(
      0.0,
      2.2 / units::POINTS_PER_CSS_PIXEL,
      ResolvedEffectColor {
        color: RgbColor { r: 0, g: 0, b: 0 },
        alpha: 82,
      },
    );
    let ImageEffect::OuterShadow { blur_radius_px, .. } = &mut shadow.effects[0] else {
      unreachable!()
    };
    *blur_radius_px = 3.5 / units::POINTS_PER_CSS_PIXEL;
    for (width_scale, dpi, expected) in [
      (0.5, 96.0, (54, 615)),
      (1.0, 96.0, (97, 615)),
      (2.0, 96.0, (182, 615)),
      (0.5, 200.0, (111, 1280)),
      (1.0, 200.0, (200, 1280)),
      (2.0, 200.0, (378, 1280)),
    ] {
      let target = PowerPoint3dViewport::PrinterAligned
        .target(frame(0.0, width_scale), Some(&shadow), dpi / 72.0)
        .unwrap();
      assert_eq!(
        (target.mapping.width_px, target.mapping.height_px),
        expected
      );
      assert!((target.display_bounds.origin.x.0 - 320.16).abs() < 0.001);
      assert!((target.display_bounds.origin.y.0 - 35.88).abs() < 0.001);
      assert!((target.display_bounds.size.height.0 - (460.32 - 36.0 / dpi)).abs() < 0.001);
    }
    assert!(
      PowerPoint3dViewport::PrinterAligned
        .target(frame(0.0, 1.0), Some(&empty), 0.0)
        .is_none()
    );
    assert!(
      PowerPoint3dViewport::PrinterAligned
        .target(frame(0.0, 0.0), Some(&empty), 96.0 / 72.0)
        .is_none()
    );
  }

  #[test]
  fn pptx_fixed_output_profile_carries_the_layout_bitmap_intent() {
    let mut options = LayoutOptions {
      fixed_output_raster_dpi: Some(96),
      fixed_output_forbids_transparency: true,
      ..LayoutOptions::default()
    };
    let screen = PptxFixedOutputProfile::from_layout_options(&options);
    assert_eq!(screen.raster_dpi, 96.0);
    assert_eq!(screen.pixels_per_point(), 96.0 / units::POINTS_PER_INCH);
    assert_eq!(
      screen.simple_shape_glow_pixels_per_point(11.0),
      48.0 / units::POINTS_PER_INCH
    );
    assert_eq!(
      screen.simple_shape_glow_pixels_per_point(5.76),
      96.0 / units::POINTS_PER_INCH
    );
    assert_eq!(
      screen.simple_shape_glow_pixels_per_point(5.77),
      48.0 / units::POINTS_PER_INCH
    );
    assert_eq!(
      screen.simple_shape_glow_pixels_per_point(11.52),
      48.0 / units::POINTS_PER_INCH
    );
    assert_eq!(
      screen.simple_shape_glow_pixels_per_point(11.53),
      32.0 / units::POINTS_PER_INCH
    );
    assert!(screen.forbids_transparency);

    options.fixed_output_raster_dpi = Some(200);
    let print = PptxFixedOutputProfile::from_layout_options(&options);
    assert_eq!(print.raster_dpi, 200.0);
    assert_eq!(print.pixels_per_point(), 200.0 / units::POINTS_PER_INCH);
    assert_eq!(
      print.simple_shape_glow_pixels_per_point(11.0),
      100.0 / units::POINTS_PER_INCH
    );
    assert_eq!(
      print.simple_shape_glow_pixels_per_point(5.76),
      200.0 / units::POINTS_PER_INCH
    );
    assert_eq!(
      print.simple_shape_glow_pixels_per_point(5.77),
      100.0 / units::POINTS_PER_INCH
    );
    assert_eq!(
      print.simple_shape_glow_pixels_per_point(11.52),
      100.0 / units::POINTS_PER_INCH
    );
    assert!(
      (print.simple_shape_glow_pixels_per_point(11.53) - (200.0 / 3.0) / units::POINTS_PER_INCH)
        .abs()
        < f32::EPSILON
    );

    options.fixed_output_raster_dpi = Some(0);
    assert_eq!(
      PptxFixedOutputProfile::from_layout_options(&options).raster_dpi,
      units::OFFICE_FIXED_OUTPUT_RASTER_DPI
    );
  }

  #[test]
  fn powerpoint_shape_shadow_uses_balanced_not_glow_density_tiers() {
    let profile = PptxFixedOutputProfile {
      raster_dpi: 96.0,
      forbids_transparency: false,
    };
    for (radius_emu, divisor) in [
      (0, 1),
      (12700, 1),
      (36575, 1),
      (36576, 1),
      (36577, 2),
      (40000, 2),
      (73151, 2),
      (73152, 2),
      (73153, 3),
      (152400, 5),
      (304800, 9),
    ] {
      assert_eq!(
        profile.simple_shape_shadow_pixels_per_point(radius_emu as f32 / 9525.0),
        profile.pixels_per_point() / divisor as f32,
        "radius={radius_emu} EMU",
      );
    }
  }

  #[test]
  fn powerpoint_reflection_keeps_configured_density_and_own_sample_range() {
    use common::drawingml_image_effects::EffectOutputBounds;
    let profile = PptxFixedOutputProfile {
      raster_dpi: 96.0,
      forbids_transparency: false,
    };
    for (height, radius, expected, dimensions) in [
      (78.0, 0.0, [605.4, 107.88, 84.345, 77.865], (113, 104)),
      (78.0, 0.5, [604.8, 107.28, 85.545, 79.065], (115, 106)),
      (78.0, 3.0, [602.4, 104.88, 89.970, 83.490], (60, 56)),
      (78.0, 6.0, [599.4, 101.88, 95.595, 89.115], (43, 40)),
      (156.0, 0.0, [605.4, 185.88, 84.345, 155.865], (113, 208)),
      (156.0, 0.5, [604.8, 185.28, 85.545, 157.065], (115, 210)),
      (156.0, 3.0, [602.4, 182.88, 89.970, 161.490], (60, 108)),
      (156.0, 6.0, [599.4, 179.88, 95.595, 167.115], (43, 75)),
    ] {
      let density = profile.simple_shape_shadow_pixels_per_point(radius * 96.0 / 72.0);
      let sample = common::drawingml_shape_raster::office_shape_shadow_bitmap_sample_bounds(
        common_rect(605.5, 30.0, 84.5, height),
        EffectOutputBounds {
          left_pt: -radius,
          top_pt: height - radius,
          right_pt: 84.5 + radius,
          bottom_pt: 2.0 * height + radius,
        },
        radius,
        density,
      );
      for (actual, expected) in [
        sample.origin.x.0,
        sample.origin.y.0,
        sample.size.width.0,
        sample.size.height.0,
      ]
      .into_iter()
      .zip(expected)
      {
        assert!(
          (actual - expected).abs() < 0.0001,
          "{height}/{radius}: {actual} != {expected}"
        );
      }
      assert_eq!(
        (
          (sample.size.width.0 * density).ceil() as u32,
          (sample.size.height.0 * density).ceil() as u32
        ),
        dimensions
      );
    }
  }

  #[test]
  fn powerpoint_unblurred_shadow_keeps_printer_boundary_ownership() {
    use common::drawingml_image_effects::EffectOutputBounds;
    let distance = 11.0 / 2.0_f32.sqrt();
    for (dx, dy, expected) in [
      (0.0, 0.0, [181.56, 201.36, 266.94, 29.94]),
      (0.06, 0.0, [181.56, 201.36, 266.94, 29.94]),
      (0.09, 0.0, [181.68, 201.36, 266.82, 29.94]),
      (0.12, 0.0, [181.68, 201.36, 266.94, 29.94]),
      (0.0, 0.06, [181.56, 201.48, 266.94, 29.82]),
      (0.0, 0.12, [181.56, 201.48, 266.94, 29.94]),
    ] {
      let frame = common_rect(
        2213113.0 / 12700.0 + dx,
        2464904.0 / 12700.0 + dy,
        3379304.0 / 12700.0,
        369332.0 / 12700.0,
      );
      let sample = common::drawingml_shape_raster::office_shape_shadow_bitmap_sample_bounds(
        frame,
        EffectOutputBounds {
          left_pt: distance - 0.375,
          top_pt: distance - 0.375,
          right_pt: frame.size.width.0 + distance + 0.375,
          bottom_pt: frame.size.height.0 + distance + 0.375,
        },
        0.0,
        200.0 / 72.0,
      );
      for (actual, expected) in [
        sample.origin.x.0,
        sample.origin.y.0,
        sample.size.width.0,
        sample.size.height.0,
      ]
      .into_iter()
      .zip(expected)
      {
        assert!((actual - expected).abs() < 0.0001, "{actual} vs {expected}");
      }
    }
  }

  #[test]
  fn powerpoint_shape_shadow_working_padding_preserves_the_sample_lattice() {
    let pixels_per_point = 48.0 / 72.0;
    let source = common_rect(92.8504, 247.8504, 126.2992, 8.2992);
    for (dx, dy) in [
      (0.0, 0.0),
      (3.0, 0.0),
      (0.0, 3.0),
      (-15.0, 0.0),
      (0.0, 15.0),
    ] {
      let sample = common_rect(92.64 + dx, 249.24 + dy, 125.97, 7.89);
      let working = common::drawingml_shape_raster::office_shape_shadow_working_bounds(
        source,
        sample,
        pixels_per_point,
      );
      for (near, length, sample_near, sample_length, source_near, source_length) in [
        (
          working.origin.x.0,
          working.size.width.0,
          sample.origin.x.0,
          sample.size.width.0,
          source.origin.x.0,
          source.size.width.0,
        ),
        (
          working.origin.y.0,
          working.size.height.0,
          sample.origin.y.0,
          sample.size.height.0,
          source.origin.y.0,
          source.size.height.0,
        ),
      ] {
        assert!(near <= sample_near + 0.0001);
        assert!(near <= source_near + 0.0001);
        assert!(near + length >= sample_near + sample_length - 0.0001);
        assert!(near + length >= source_near + source_length - 0.0001);
        let offset = (sample_near - near) * pixels_per_point;
        assert!((offset - offset.round()).abs() < 0.0001);
        let extent = length * pixels_per_point;
        assert!((extent - extent.round()).abs() < 0.0001);
      }
    }
  }

  #[test]
  fn powerpoint_shape_shadow_crop_recovers_integral_padding_after_page_round_trip() {
    use common::drawingml_image_effects::{
      EffectBitmapExtentRounding, EffectBitmapOffsetRounding, EffectBitmapTargetRounding,
      EffectOutputBounds, effect_bitmap_target_with_rounding_modes,
    };
    let pixels_per_point = 100.0 / 72.0;
    for sample_left in [461.4, 487.68, 513.84, 540.12, 566.4] {
      let sample = common_rect(sample_left, 503.52, 25.68, 26.28);
      let required = common_rect(sample_left - 2.0, 501.54, 27.8, 28.3);
      let working = common::drawingml_shape_raster::office_shape_shadow_working_bounds(
        required,
        sample,
        pixels_per_point,
      );
      let bounds = |rect: common::Rect| EffectOutputBounds {
        left_pt: rect.origin.x.0,
        top_pt: rect.origin.y.0,
        right_pt: rect.origin.x.0 + rect.size.width.0,
        bottom_pt: rect.origin.y.0 + rect.size.height.0,
      };
      let target = effect_bitmap_target_with_rounding_modes(
        bounds(sample),
        bounds(working),
        pixels_per_point,
        40,
        40,
        EffectBitmapTargetRounding {
          offset_x: EffectBitmapOffsetRounding::Nearest,
          offset_y: EffectBitmapOffsetRounding::Nearest,
          extent: EffectBitmapExtentRounding::Ceil,
        },
      )
      .unwrap();
      assert_eq!((target.left_px, target.top_px), (3, 3));
      assert_eq!((target.width_px, target.height_px), (36, 37));
    }
  }

  #[test]
  fn powerpoint_shape_shadow_output_grid_keeps_working_and_display_bounds_separate() {
    let frame = common_rect(380.36362, 189.63638, 199.27274, 160.72726);
    let output = common::drawingml_image_effects::EffectOutputBounds {
      left_pt: -4.5,
      top_pt: -3.0,
      right_pt: frame.size.width.0 + 4.5,
      bottom_pt: frame.size.height.0 + 6.0,
    };
    let sample = common::drawingml_shape_raster::office_shape_shadow_bitmap_sample_bounds(
      frame,
      output,
      4.5,
      48.0 / 72.0,
    );
    for (actual, expected) in [
      (sample.origin.x.0, 375.72),
      (sample.origin.y.0, 186.48),
      (sample.size.width.0, 207.81),
      (sample.size.height.0, 169.29),
    ] {
      assert!((actual - expected).abs() < 0.0002, "{actual} != {expected}");
    }
    assert_eq!(
      common::drawingml_shape_raster::raster_pixel_extent(sample.size.width.0, 48.0 / 72.0),
      139
    );
    assert_eq!(
      common::drawingml_shape_raster::raster_pixel_extent(sample.size.height.0, 48.0 / 72.0),
      113
    );
  }

  #[test]
  fn powerpoint_blurred_line_allocation_keeps_cap_and_path_direction() {
    for vertical in [false, true] {
      for flip in [false, true] {
        for (cap, near, far) in [
          (
            common::StrokeCap::Flat,
            if flip { -3.0 } else { 0.0 },
            if flip { 120.0 } else { 123.0 },
          ),
          (common::StrokeCap::Round, -3.0, 123.0),
          (
            common::StrokeCap::Square,
            -3.0 * std::f32::consts::SQRT_2,
            120.0 + 3.0 * std::f32::consts::SQRT_2,
          ),
        ] {
          let frame = common_rect(
            96.0,
            252.0,
            if vertical { 0.0 } else { 120.0 },
            if vertical { 120.0 } else { 0.0 },
          );
          let end = common_point(
            frame.origin.x.0 + frame.size.width.0,
            frame.origin.y.0 + frame.size.height.0,
          );
          let item = common::DisplayItem::Line(common::LineItem {
            kind: Default::default(),
            start: if flip { end } else { frame.origin },
            end: if flip { frame.origin } else { end },
            stroke: common::Stroke {
              width: common::Pt(6.0),
              color: common::Color {
                r: 0,
                g: 0,
                b: 0,
                a: 255,
              },
              cap: Some(cap),
              ..Default::default()
            },
          });
          let bounds = powerpoint_line_surface_bounds(&[item], frame).unwrap();
          let (low, high) = if vertical {
            (bounds.top_pt, bounds.bottom_pt)
          } else {
            (bounds.left_pt, bounds.right_pt)
          };
          assert!((low - near).abs() < 0.0001);
          assert!((high - far).abs() < 0.0001);
        }
      }
    }
  }

  #[test]
  fn powerpoint_blurred_line_placement_uses_the_allocated_sample_step() {
    // Native Office flat 2/6pt, round 6pt and square 6pt controls. Source
    // bounds retain the full printer guard; placement drops half a sample.
    for (source_width, source_height, width, height, expected_width, expected_height) in [
      (127.68, 8.64, 85, 6, 126.92894, 7.92),
      (129.72, 12.72, 87, 8, 128.97448, 11.925),
      (132.72, 12.72, 88, 8, 131.96591, 11.925),
      (135.12, 15.12, 90, 10, 134.36934, 14.364),
    ] {
      let sample = common_rect(92.64, 249.24, source_width - 0.75, source_height - 0.75);
      let placed = powerpoint_sampled_image_bounds(sample, width, height, 48.0 / 72.0);
      assert_eq!(placed.origin, sample.origin);
      assert!((placed.size.width.0 - expected_width).abs() < 0.0001);
      assert!((placed.size.height.0 - expected_height).abs() < 0.0001);
    }
  }

  #[test]
  fn shape_backdrop_bounds_retain_zero_axis_stroke_and_logical_frame() {
    for (width, height) in [(120.0, 0.0), (0.0, 120.0)] {
      let frame = common_rect(96.0, 252.0, width, height);
      let line = common::DisplayItem::Path(common::PathItem {
        bounds: frame,
        commands: vec![
          common::PathCommand::MoveTo(frame.origin),
          common::PathCommand::LineTo(common_point(96.0 + width, 252.0 + height)),
        ],
        stroke: Some(common::Stroke {
          width: common::Pt(2.0),
          color: common::Color {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
          },
          cap: Some(common::StrokeCap::Flat),
          ..Default::default()
        }),
        ..Default::default()
      });
      let bounds = shape_paint_bounds(&[line], frame);
      if height == 0.0 {
        assert_eq!((bounds.left_pt, bounds.right_pt), (0.0, 120.0));
        assert_eq!((bounds.top_pt, bounds.bottom_pt), (-1.0, 1.0));
      } else {
        assert_eq!((bounds.left_pt, bounds.right_pt), (-1.0, 1.0));
        assert_eq!((bounds.top_pt, bounds.bottom_pt), (0.0, 120.0));
      }
      let empty = shape_paint_bounds(&[], frame);
      assert_eq!((empty.left_pt, empty.top_pt), (0.0, 0.0));
      assert_eq!((empty.right_pt, empty.bottom_pt), (width, height));
    }
  }

  #[test]
  fn shape_paint_bounds_retain_centered_arrow_stroke_and_miter_tips() {
    let frame = common_rect(0.0, 24.827166, 510.2362, 85.03937);
    let point = |x: f32, y: f32| common_point(frame.origin.x.0 + x, frame.origin.y.0 + y);
    let w = frame.size.width.0;
    let h = frame.size.height.0;
    let mut path = common::PathItem {
      bounds: frame,
      commands: vec![
        common::PathCommand::MoveTo(point(0.0, h * 0.25)),
        common::PathCommand::LineTo(point(w - h * 0.5, h * 0.25)),
        common::PathCommand::LineTo(point(w - h * 0.5, 0.0)),
        common::PathCommand::LineTo(point(w, h * 0.5)),
        common::PathCommand::LineTo(point(w - h * 0.5, h)),
        common::PathCommand::LineTo(point(w - h * 0.5, h * 0.75)),
        common::PathCommand::LineTo(point(0.0, h * 0.75)),
        common::PathCommand::Close,
      ],
      closed: true,
      ..Default::default()
    };
    for width in [0.5, 1.0, 2.0] {
      path.stroke = Some(common::Stroke {
        width: common::Pt(width),
        color: common::Color {
          r: 0,
          g: 176,
          b: 80,
          a: 255,
        },
        join: Some(common::StrokeJoin::Miter { limit: Some(8.0) }),
        alignment: Some(common::StrokeAlignment::Center),
        ..Default::default()
      });
      let bounds = shape_paint_bounds(&[common::DisplayItem::Path(path.clone())], frame);
      let tip = width * 0.5 * (1.0 + std::f32::consts::SQRT_2);
      assert!((bounds.left_pt + width * 0.5).abs() < 0.0001);
      assert!((bounds.top_pt + tip).abs() < 0.0001);
      assert!((bounds.right_pt - w - width / std::f32::consts::SQRT_2).abs() < 0.0001);
      assert!((bounds.bottom_pt - h - tip).abs() < 0.0001);
    }
    path.stroke = None;
    let bounds = shape_paint_bounds(&[common::DisplayItem::Path(path)], frame);
    assert_eq!(
      (
        bounds.left_pt,
        bounds.top_pt,
        bounds.right_pt,
        bounds.bottom_pt
      ),
      (0.0, 0.0, w, h)
    );
  }

  #[test]
  fn simple_glow_allocation_reserves_the_same_pen_for_both_alignments() {
    let item = |alignment| {
      common::DisplayItem::Rect(common::RectItem {
        stroke: Some(common::Stroke {
          width: common::Pt(1.0),
          alignment,
          ..common::Stroke::default()
        }),
        ..common::RectItem::default()
      })
    };

    assert_eq!(
      simple_glow_pen_allowance_pt(&[item(Some(common::StrokeAlignment::Center))]),
      0.5
    );
    assert_eq!(
      simple_glow_pen_allowance_pt(&[item(Some(common::StrokeAlignment::Inside))]),
      0.5
    );
  }

  #[test]
  fn powerpoint_shadow_complement_uses_page_not_bitmap_edges() {
    let shape = common::DisplayItem::Rect(common::RectItem {
      bounds: common_rect(174.26, 194.09, 266.09, 29.08),
      fill: common::Fill::Solid(common::Color {
        r: 68,
        g: 114,
        b: 196,
        a: 255,
      }),
      stroke: None,
    });
    let clip = shape_shadow_exclusion_clip_path(
      &[shape],
      super::super::slide::SlideSize {
        width_pt: 960.0,
        height_pt: 540.0,
      },
    );
    assert_eq!(clip.len(), 10);
    assert_eq!(clip[0], common::PathCommand::MoveTo(common_point(0.0, 0.0)));
    assert_eq!(
      clip[2],
      common::PathCommand::LineTo(common_point(960.0, 540.0))
    );
    assert_eq!(
      clip[5],
      common::PathCommand::MoveTo(common_point(174.26, 194.09))
    );
  }

  #[test]
  fn simple_shape_glow_excludes_only_one_actual_fill_contour() {
    let raster_bounds = common::Rect {
      origin: common::Point {
        x: common::Pt(1.0),
        y: common::Pt(2.0),
      },
      size: common::Size {
        width: common::Pt(30.0),
        height: common::Pt(40.0),
      },
    };
    let shape_bounds = common::Rect {
      origin: common::Point {
        x: common::Pt(10.0),
        y: common::Pt(12.0),
      },
      size: common::Size {
        width: common::Pt(8.0),
        height: common::Pt(9.0),
      },
    };
    let item = |fill| {
      common::DisplayItem::Rect(common::RectItem {
        bounds: shape_bounds,
        fill,
        ..common::RectItem::default()
      })
    };
    let filled = item(common::Fill::Solid(common::Color {
      r: 1,
      g: 2,
      b: 3,
      a: 255,
    }));
    let clip = simple_shape_glow_exclusion_clip_path(std::slice::from_ref(&filled), raster_bounds);
    assert_eq!(clip.len(), 10);
    assert_eq!(clip[0], common::PathCommand::MoveTo(raster_bounds.origin));
    assert_eq!(clip[5], common::PathCommand::MoveTo(shape_bounds.origin));

    assert!(
      simple_shape_glow_exclusion_clip_path(&[item(common::Fill::None)], raster_bounds).is_empty()
    );
    assert!(
      simple_shape_glow_exclusion_clip_path(&[filled.clone(), filled], raster_bounds).is_empty()
    );
  }

  #[test]
  fn paragraph_alignment_uses_master_column_and_signed_printer_slack() {
    use a::TextAlignmentTypeValues::{Center, Left, Right};
    let offset = |width, margins, line, alignment, wrap| {
      paragraph_alignment_offset(
        width,
        margins,
        line,
        text_body_center_offset(width, None),
        false,
        alignment,
        wrap,
      )
    };
    // 501.6 pt fits in 501.5 pt, realized as 4179 printer dots. Odd slack
    // loses half a printer dot, while half the 0.1 pt frame remainder survives.
    for (alignment, expected) in [(Left, 0.0), (Center, 129.29), (Right, 258.6)] {
      assert!((offset(501.6, [0.0; 2], 242.88, alignment, true) - expected).abs() < 0.0001);
    }
    assert!((offset(500.6, [11.9, 12.55], 242.88, Left, true) - 11.88).abs() < 0.0001);
    // 424.5 pt is exactly 3537.5 dots. Rounding up leaves even slack.
    assert!((offset(424.5, [0.0; 2], 120.0, Center, true) - 152.28).abs() < 0.0001);
    // Narrow no-wrap frames preserve signed alignment. Wrapping a right-
    // aligned line clamps its origin to the leading margin.
    assert!((offset(114.6, [0.0; 2], 242.88, Center, false) + 64.15).abs() < 0.0001);
    assert!((offset(114.6, [0.0; 2], 242.88, Right, false) + 128.4).abs() < 0.0001);
    assert_eq!(offset(114.6, [0.0; 2], 242.88, Right, true), 0.0);
    for (width, expected) in [(501.6, 129.2925), (114.6, -64.1525)] {
      let origin = text_body_center_offset(width, Some(48_577));
      assert!(
        (paragraph_alignment_offset(width, [0.0; 2], 242.88, origin, false, Center, false)
          - expected)
          .abs()
          < 0.0001
      );
    }
  }

  #[test]
  fn diagram_mark_extends_only_the_final_line_descent() {
    let glyph = DiagramFontCell {
      ascent: 19.0,
      height: 23.0,
    };
    let mark = DiagramFontCell {
      ascent: 14.0,
      height: 19.0,
    };
    let last = glyph.union(mark);
    let mut options = TextLoweringOptions::from_text_body(&TextBody::default());
    options.diagram_font_cell = true;
    let paragraph = ParagraphDisplayStyle {
      line_spacing: ParagraphLineSpacing::Percent(0.9),
      ..Default::default()
    };
    // The two physical lines advance by 90% of 23 pt and 24 pt. The
    // insertion face adds a point below the baseline on the second line.
    let first_height = paragraph.line_advance(glyph.height, &options);
    let last_height = paragraph.line_advance(last.height, &options);
    assert_eq!(last.ascent, glyph.ascent);
    assert_eq!(last.height, 24.0);
    assert!((first_height + last_height - 42.3).abs() < 0.0001);
    assert!((last.baseline(last_height) - 16.6).abs() < 0.0001);
  }

  #[test]
  fn diagram_centers_the_unfitted_column_in_printer_dots() {
    let center = |width| {
      paragraph_alignment_offset(
        width,
        [0.0; 2],
        177.96,
        0.0,
        true,
        a::TextAlignmentTypeValues::Center,
        true,
      )
    };
    // The spare dot is discarded until two dots are available.
    assert!((center(193.97) - 7.92).abs() < 0.0001);
    assert!((center(193.99) - 8.04).abs() < 0.0001);
  }

  #[test]
  fn grouped_arrow_text_uses_the_scaled_short_side() {
    let mut shape = Shape::new(ShapeService::Custom);
    shape.size.cx = 400;
    shape.size.cy = 100;
    shape.custom_shape_properties.geometry =
      Some(CustomShapeGeometry::Preset(Box::new(a::PresetGeometry {
        preset: a::ShapeTypeValues::HomePlate,
        ..Default::default()
      })));
    let offset = DisplayOffset(Affine::scale_non_uniform(12700., 25400.));
    let frame = shape_text_rectangle(&shape, offset);
    // The 400 × 200 pt arrow reserves a quarter of its height at the tip.
    assert_eq!((frame.width_pt, frame.height_pt), (350., 200.));
  }

  #[test]
  fn shape_text_rectangle_precedes_insets_and_retains_group_scale() {
    let mut shape = Shape::new(ShapeService::Custom);
    shape.position.x = 127000;
    shape.position.y = 254000;
    shape.size.cx = 2540000;
    shape.size.cy = 3810000;
    shape.custom_shape_properties.geometry =
      Some(CustomShapeGeometry::Preset(Box::new(a::PresetGeometry {
        preset: a::ShapeTypeValues::DownArrow,
        ..Default::default()
      })));
    let body = TextBody {
      body_properties: Some(Box::new(a::BodyProperties {
        left_inset: Some("0".parse().unwrap()),
        top_inset: Some("127000".parse().unwrap()),
        right_inset: Some("1524000".parse().unwrap()),
        bottom_inset: Some("0".parse().unwrap()),
        ..Default::default()
      })),
      ..Default::default()
    };
    let text_box_metrics = |shape: &Shape, offset, body: &TextBody| {
      let r = shape_text_rectangle(shape, offset);
      text_body_frame(r.x_pt, r.y_pt, r.width_pt, r.height_pt, body)
    };
    let frame = text_box_metrics(&shape, DisplayOffset::default(), &body);
    // Shaft text rect [50,0,150,250]pt plus shape origin; 120pt right inset
    // exceeds its 100pt width, so collapse symmetrically before layout.
    assert_eq!(
      (frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt),
      (50.0, 30.0, 0.0, 240.0)
    );
    let frame = text_box_metrics(&shape, DisplayOffset(Affine::scale(2.0)), &body);
    assert_eq!(
      (frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt),
      (120.0, 50.0, 80.0, 490.0)
    );
    shape.custom_shape_properties.geometry = None;
    let frame = text_box_metrics(&shape, DisplayOffset::default(), &body);
    assert_eq!(
      (frame.x_pt, frame.y_pt, frame.width_pt, frame.height_pt),
      (10.0, 30.0, 80.0, 290.0)
    );
  }

  #[test]
  fn text_rotation_composes_independent_centers_without_losing_translation() {
    for first in [-90.0_f32, -45.0, 0.0, 30.0, 90.0] {
      for second in [-90.0_f32, -45.0, 0.0, 30.0, 360.0] {
        let mut items = Vec::new();
        let old_center = (18.0, 47.0);
        let outer_center = (130.0, 180.0);
        push_text_item(
          &mut items,
          TextItemPlacement {
            x_pt: 10.0,
            y_pt: 20.0,
            line_height_pt: 24.0,
            rotation_center_pt: Some(old_center),
            paragraph_bidi: false,
          },
          "Hgp".into(),
          TextStyle {
            rotation_deg: first,
            ..TextStyle::default()
          },
          None,
        );
        rotate_text_items_about(&mut items, outer_center, second);
        let PageItem::Text(text) = &items[0] else {
          panic!("rotation must preserve the text item");
        };
        for point in [(10.0, 20.0), (100.0, 40.0), (-20.0, 75.0)] {
          let first_result = rotate_point(
            point.0,
            point.1,
            old_center.0,
            old_center.1,
            first.to_radians(),
          );
          let expected = rotate_point(
            first_result.0,
            first_result.1,
            outer_center.0,
            outer_center.1,
            second.to_radians(),
          );
          let center = text.rotation_center_pt.unwrap();
          let actual = rotate_point(
            point.0 + text.x_pt - 10.0,
            point.1 + text.y_pt - 20.0,
            center.0,
            center.1,
            text.style.rotation_deg.to_radians(),
          );
          assert!((actual.0 - expected.0).abs() < 0.0001, "{first}/{second}");
          assert!((actual.1 - expected.1).abs() < 0.0001, "{first}/{second}");
        }
      }
    }
  }

  #[test]
  fn drawingml_text_effect_anchor_is_shared_only_within_one_physical_line() {
    let mut items = Vec::new();
    let placement = |x_pt, y_pt| TextItemPlacement {
      x_pt,
      y_pt,
      line_height_pt: 20.0,
      rotation_center_pt: None,
      paragraph_bidi: false,
    };
    let style = TextStyle {
      font_size_pt: 16.0,
      drawingml_text_effects: Some(
        common::drawingml_image_effects::offset_outer_shadow_with_identity(
          1.0,
          2.0,
          ResolvedEffectColor {
            color: RgbColor { r: 0, g: 0, b: 0 },
            alpha: 128,
          },
        ),
      ),
      ..TextStyle::default()
    };
    push_text_item(
      &mut items,
      placement(10.0, 20.0),
      "effect".to_string(),
      style.clone(),
      None,
    );
    push_text_item(
      &mut items,
      placement(80.0, 20.0),
      "no-effect suffix".to_string(),
      TextStyle {
        drawingml_text_effects: None,
        ..style.clone()
      },
      None,
    );

    let mut text_metrics = TextMetrics::new();
    let (expected_anchor_top, expected_anchor_bottom) = match &items[0] {
      PageItem::Text(text) => {
        let baseline = text.y_pt + pptx_text_baseline_offset(text, &mut text_metrics);
        let descent = text_metrics
          .line_vertical_metrics_for_text(&text.text, &text.style)
          .descent_pt;
        (baseline - text.line_height_pt + descent, baseline + descent)
      }
      _ => unreachable!(),
    };
    assign_drawingml_text_effect_line_anchor(&mut items, &mut text_metrics, true, None);
    let first_line_anchor = match (&items[0], &items[1]) {
      (PageItem::Text(first), PageItem::Text(second)) => {
        assert_eq!(
          first.drawingml_text_effect_anchor,
          second.drawingml_text_effect_anchor
        );
        first.drawingml_text_effect_anchor.unwrap()
      }
      _ => unreachable!(),
    };
    let DrawingmlTextEffectBounds::Line(first_line_bounds) = first_line_anchor.bounds else {
      panic!("expected an unpainted line anchor");
    };
    assert_eq!(first_line_bounds.origin.x.0, 10.0);
    assert!(first_line_bounds.size.width.0 > 70.0);
    assert!((first_line_bounds.origin.y.0 - expected_anchor_top).abs() < 0.000_1);
    assert!(
      (first_line_bounds.origin.y.0 + first_line_bounds.size.height.0 - expected_anchor_bottom)
        .abs()
        < 0.000_1
    );

    let second_line_start = items.len();
    push_text_item(
      &mut items,
      placement(10.0, 60.0),
      "next physical line".to_string(),
      style,
      None,
    );
    assign_drawingml_text_effect_line_anchor(
      &mut items[second_line_start..],
      &mut text_metrics,
      true,
      None,
    );
    let second_line_anchor = match &items[second_line_start] {
      PageItem::Text(text) => text.drawingml_text_effect_anchor.unwrap(),
      _ => unreachable!(),
    };
    let DrawingmlTextEffectBounds::Line(second_line_bounds) = second_line_anchor.bounds else {
      panic!("expected an unpainted line anchor");
    };
    assert_eq!(second_line_bounds.origin.x.0, first_line_bounds.origin.x.0);
    assert!(second_line_bounds.origin.y.0 > first_line_bounds.origin.y.0);
    assert_eq!(first_line_anchor.ascent_pt, second_line_anchor.ascent_pt);
    assert_ne!(second_line_anchor, first_line_anchor);
  }

  #[test]
  fn powerpoint_text_dash_portions_keep_the_original_character_advances() {
    let style = TextStyle {
      semantic_character_advances_pt: Some([2.0, 8.0, 4.0, 4.0, 9.0, 8.5, 7.5, 8.0, 4.0].into()),
      ..TextStyle::default()
    };
    let placement = TextItemPlacement {
      x_pt: 40.0,
      y_pt: 10.0,
      line_height_pt: 20.0,
      rotation_center_pt: None,
      paragraph_bidi: false,
    };
    let mut items = Vec::new();
    push_printer_text_portions(&mut items, placement, " A--—B‐C\u{2011}", &style, None);
    let portions: Vec<_> = items
      .iter()
      .map(|item| {
        let PageItem::Text(text) = item else {
          panic!("expected printed text")
        };
        (
          text.text.as_str(),
          text.x_pt,
          text
            .style
            .semantic_character_advances_pt
            .as_deref()
            .unwrap(),
        )
      })
      .collect();
    assert_eq!(
      portions,
      [
        ("A", 42.0, &[8.0][..]),
        ("--", 50.0, &[4.0, 4.0]),
        ("—", 58.0, &[9.0]),
        ("B‐C", 67.0, &[8.5, 7.5, 8.0]),
        ("\u{2011}", 91.0, &[4.0]),
      ]
    );
  }

  #[test]
  fn powerpoint_selects_font_slots_before_sizing_mixed_field_text() {
    let run = TextRun::default();
    let style = TextStyle {
      font_family: Some("Arial".into()),
      east_asia_font_family: Some("SimSun".into()),
      symbol_font_family: Some("Wingdings".into()),
      ..Default::default()
    };
    let mut portions = Vec::new();
    prepare_font_runs(
      &mut portions,
      &run,
      Cow::Owned("下午1时\u{fe00}\u{f06c}2ﾋﾟ".into()),
      style,
      &mut TextMetrics::new(),
    );
    assert_eq!(
      portions
        .iter()
        .map(|r| (
          r.text.as_ref(),
          r.style.font_family.as_deref(),
          r.style.explicit_symbol_character
        ))
        .collect::<Vec<_>>(),
      [
        ("下午", Some("SimSun"), false),
        ("1", Some("Arial"), false),
        ("时\u{fe00}", Some("SimSun"), false),
        ("\u{f06c}", Some("Wingdings"), true),
        ("2", Some("Arial"), false),
        ("ﾋﾟ", Some("SimSun"), false),
      ]
    );
  }

  #[test]
  fn powerpoint_text_effect_word_origins_survive_paint_portion_boundaries() {
    let source = TextRun {
      text: String::new(),
      kind: TextRunKind::Run,
      hyperlink_url: None,
      field_type: None,
      run_properties: None,
      math_source: None,
      field_paragraph_properties: None,
    };
    let style = TextStyle {
      font_family: Some("Times New Roman".into()),
      font_size_pt: 24.0,
      drawingml_nominal_font_size_pt: Some(24.0),
      bold: true,
      kerning_minimum_size_pt: Some(1.0),
      ..TextStyle::default()
    };
    let mut metrics = TextMetrics::new();
    let mut measure = |parts: &[&str]| {
      let mut line = TextLine::default();
      for (index, &text) in parts.iter().enumerate() {
        let mut paint_style = style.clone();
        if index % 2 == 1 {
          paint_style.underline = true;
          paint_style.color = RgbColor {
            r: 0,
            g: 32,
            b: 128,
          };
        }
        line.runs.push(TextLineRun {
          run: &source,
          text: text.into(),
          width_pt: 0.0,
          style: paint_style,
          kind: TextLineRunKind::Text,
          math: None,
          trailing_spaces: 0,
        });
      }
      let width = character_spacing::realize_paint_advances(
        &mut line,
        &mut metrics,
        PowerPointAdvanceGrid::Printer,
      )
      .unwrap();
      assert_eq!(line.runs.len(), parts.len());
      let cells: Vec<_> = line
        .runs
        .iter()
        .flat_map(|r| r.style.semantic_character_advances_pt.as_deref().unwrap())
        .copied()
        .collect();
      (width, cells)
    };
    for parts in [
      &["Outline", " of ", "the", " ", "presentation"][..],
      &["Outline ", "of ", "the ", "presentation"],
      &["Outline", " ", "of", " ", "the", " ", "presentation"],
      &["IV ", "World", " ", "Water", " ", "Forum"],
      &[
        "Access ",
        "to",
        " ",
        "Finance",
        " ",
        "for",
        " Local ",
        "Governments",
      ],
    ] {
      assert_eq!(measure(parts), measure(&[&parts.concat()]), "{parts:?}");
    }
  }

  #[test]
  fn powerpoint_text_effect_word_origin_rounds_midpoints_by_accumulated_distance() {
    let style = TextStyle {
      font_family: Some("Times New Roman".into()),
      font_size_pt: 32.04,
      drawingml_nominal_font_size_pt: Some(32.0),
      ..TextStyle::default()
    };
    let mut metrics = TextMetrics::new();
    let widths = metrics
      .powerpoint_text_paint_advances_pt("test ", 0, &style, &mut Default::default())
      .unwrap()
      .advances_pt;
    // 52.5 pt on the master = 437.5 printer dots.
    assert!((widths.iter().sum::<f32>() - 437.0 * 0.12).abs() < 0.001);

    let title = TextStyle {
      font_size_pt: 44.04,
      drawingml_nominal_font_size_pt: Some(44.0),
      ..style
    };
    let widths = metrics
      .powerpoint_text_paint_advances_pt(
        "Project structuring: ",
        0,
        &title,
        &mut Default::default(),
      )
      .unwrap()
      .advances_pt;
    // 349.5 pt on the master = 2912.5 printer dots.
    assert!((widths.iter().sum::<f32>() - 2913.0 * 0.12).abs() < 0.001);
  }

  #[test]
  fn powerpoint_text_effect_selects_sharp_shadow_from_authored_radius_and_paint() {
    let mut metrics = TextMetrics::new();
    for (blur_emu, opacity, alpha, vector) in [
      (38_100, 1.0, 255, false),
      (609, 1.0, 255, true),
      (610, 1.0, 255, false),
      (0, 0.25, 255, false),
      (0, 1.0, 153, false),
    ] {
      let mut effects = common::drawingml_image_effects::offset_outer_shadow_with_identity(
        1.0,
        2.0,
        ResolvedEffectColor {
          color: RgbColor {
            r: 83,
            g: 151,
            b: 24,
          },
          alpha,
        },
      );
      let ImageEffect::OuterShadow { blur_radius_px, .. } = &mut effects.effects[0] else {
        unreachable!();
      };
      *blur_radius_px =
        blur_emu as f32 / sdk_units::EMUS_PER_POINT as f32 / units::POINTS_PER_CSS_PIXEL;
      let mut items = Vec::new();
      push_text_item(
        &mut items,
        TextItemPlacement {
          x_pt: 10.0,
          y_pt: 15.0,
          line_height_pt: 24.0,
          rotation_center_pt: None,
          paragraph_bidi: false,
        },
        "Ab".into(),
        TextStyle {
          font_size_pt: 20.0,
          opacity,
          drawingml_text_effects: Some(effects),
          ..Default::default()
        },
        None,
      );
      assign_drawingml_text_effect_line_anchor(&mut items, &mut metrics, true, None);
      materialize_drawingml_text_effects(
        &mut items,
        &mut metrics,
        PptxFixedOutputProfile::default(),
        None,
      );
      let PageItem::Group { items, .. } = &items[0] else {
        panic!("expected shadow and foreground");
      };
      assert!(matches!(items.as_slice(), [_, PageItem::Text(text)] if text.text == "Ab"));
      assert_eq!(matches!(items[0], PageItem::Path(_)), vector);
      assert_eq!(matches!(items[0], PageItem::Image(_)), !vector);
      if blur_emu == 38_100 {
        let [PageItem::Image(image), PageItem::Text(text)] = items.as_slice() else {
          unreachable!();
        };
        let recorded = recorded_character_shadow(text).expect("continuous shadow");
        assert!(recorded.y0 > f64::from(image.y_pt));
        let dot = f64::from(units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI);
        assert!(recorded.y0 - f64::from(image.y_pt) < 3.0 * dot);
      }
    }
  }

  #[test]
  fn powerpoint_text_effect_source_uses_the_guarded_run_cell() {
    let style = TextStyle {
      font_size_pt: 32.0,
      semantic_character_advances_pt: Some([17.4, 15.36].into()),
      ..TextStyle::default()
    };
    let mut items = Vec::new();
    push_text_item(
      &mut items,
      TextItemPlacement {
        x_pt: 54.0,
        y_pt: 168.0,
        line_height_pt: 38.4,
        rotation_center_pt: None,
        paragraph_bidi: false,
      },
      "AB".to_string(),
      style,
      None,
    );
    let PageItem::Text(text) = &items[0] else {
      unreachable!();
    };
    let mut text_metrics = TextMetrics::new();
    let (ink_left, ink_top, _, _) =
      pptx_text_item_ink_bounds(text, &mut text_metrics).expect("glyph ink");
    let source =
      powerpoint_text_effect_source_bounds(text, ink_left, ink_top, &mut text_metrics, None);

    assert!(((source.right_pt - source.left_pt) - (17.4 + 15.36 + 38.4)).abs() < 0.000_1);
    assert!(((source.bottom_pt - source.top_pt) - 1.75 * 38.4).abs() < 0.000_1);
    let baseline = text.y_pt + pptx_text_baseline_offset(text, &mut text_metrics);
    let ascent = powerpoint_text_cell_ascent(text, true, &mut text_metrics);
    assert!((source.top_pt + ink_top - (baseline - ascent - 9.6)).abs() < 0.000_1);
  }

  #[test]
  fn powerpoint_text_shadow_uses_line_ascent_and_selects_blur_tiers() {
    let shadow = |blur_pt: f32| {
      let mut effects = common::drawingml_image_effects::offset_outer_shadow_with_identity(
        0.0,
        20.0,
        ResolvedEffectColor {
          color: RgbColor { r: 0, g: 0, b: 0 },
          alpha: 255,
        },
      );
      effects.effects.truncate(1);
      let ImageEffect::OuterShadow { blur_radius_px, .. } = &mut effects.effects[0] else {
        unreachable!();
      };
      *blur_radius_px = blur_pt * units::CSS_PIXELS_PER_INCH / units::POINTS_PER_INCH;
      effects
    };

    for (blur_pt, ascent_pt) in [(3.7, 42.3), (3.9, 29.9), (4.1, 15.4)] {
      let mut effects = shadow(blur_pt);
      prepare_powerpoint_text_effect_raster(&mut effects, ascent_pt, 44.0);
      let expected_scale = common::drawingml_image_effects::text_geometry_render_scale(ascent_pt);
      let ImageEffect::OuterShadow {
        blur_radius_px,
        raster_length_scale,
        distance_length_scale,
        bounds_radius_scale,
        ..
      } = &effects.effects[0]
      else {
        unreachable!();
      };
      assert!(
        (*blur_radius_px * units::POINTS_PER_INCH / units::CSS_PIXELS_PER_INCH - blur_pt).abs()
          < 0.000_1
      );
      let normalize = common::drawingml_image_effects::fixed_output_text_shadow_length_scale;
      assert_eq!(
        *raster_length_scale,
        normalize(*blur_radius_px, expected_scale)
      );
      assert_eq!(*bounds_radius_scale, *raster_length_scale);
      assert_eq!(*distance_length_scale, normalize(20.0, expected_scale));
    }

    for (font_size_pt, blur_pt, expected_divisor) in [
      (32.0, 5.2, 1.0),
      (32.0, 5.3, 2.0),
      (32.0, 10.6, 2.0),
      (32.0, 10.7, 3.0),
      (14.0, 9.0, 1.0),
      (15.0, 9.0, 2.0),
      (26.6, 6.0, 1.0),
      (26.7, 6.0, 2.0),
      (40.0, 4.5, 1.0),
      (41.0, 4.5, 2.0),
      (26.0, 12.0, 2.0),
      (27.0, 12.0, 3.0),
    ] {
      let mut effects = shadow(blur_pt);
      assert_eq!(
        prepare_powerpoint_text_effect_raster(&mut effects, font_size_pt, font_size_pt),
        expected_divisor,
        "font={font_size_pt}, blur={blur_pt}",
      );
    }
  }

  #[test]
  fn large_run_outlines_use_the_realized_em_and_keep_other_runs_searchable() {
    let options = TextLoweringOptions::from_text_body(&TextBody::default());
    for (size, outlined) in [(215.93, false), (215.94, true)] {
      let mut style = TextStyle {
        font_size_pt: size,
        ..Default::default()
      };
      apply_text_scale(&mut style, &options);
      apply_large_run_outlines(&mut style);
      assert_eq!(style.pdf_glyph_outlines, outlined);
      ensure_glyph_outlines(&mut style, true);
      assert_eq!(
        style
          .pdf_glyph_outline_options
          .unwrap()
          .semantic_text_overlay,
        !outlined
      );
    }
  }

  #[test]
  fn powerpoint_text_effect_font_size_precedes_the_print_grid() {
    let options = TextLoweringOptions::from_text_body(&TextBody::default());

    for (authored_font_size_pt, expected_layout_font_size_pt) in [(26.6, 26.64), (26.7, 26.76)] {
      let mut style = TextStyle {
        font_size_pt: authored_font_size_pt,
        drawingml_nominal_font_size_pt: Some(authored_font_size_pt),
        ..TextStyle::default()
      };
      apply_text_scale(&mut style, &options);
      assert!(
        (style.drawingml_nominal_font_size_pt.unwrap() - authored_font_size_pt).abs() < 0.000_1
      );
      assert!((style.font_size_pt - expected_layout_font_size_pt).abs() < 0.000_1);
    }
  }

  #[test]
  fn vertical_clipping_uses_the_overflow_mode_with_or_without_no_autofit() {
    use a::TextVerticalOverflowValues::{Clip, Ellipsis, Overflow};

    for fit in [None, Some(a::BodyPropertiesChoice::NoAutoFit)] {
      for (mode, clips) in [
        (None, false),
        (Some(Overflow), false),
        (Some(Clip), true),
        (Some(Ellipsis), true),
      ] {
        let body = TextBody {
          display_properties: TextBodyDisplayProperties::from_body_properties(&a::BodyProperties {
            vertical_overflow: mode,
            body_properties_choice1: fit.clone(),
            ..a::BodyProperties::default()
          }),
          ..TextBody::default()
        };
        assert_eq!(
          TextLoweringOptions::from_text_body(&body).clip_vertical_overflow,
          clips
        );
      }
    }
  }

  #[test]
  fn inherited_legacy_slide_number_field_obeys_the_header_footer_gate() {
    let mut shape = Shape::new(ShapeService::Outliner);
    shape.shape_location = Some(super::super::slide::ShapeLocation::Layout);
    shape.name = Some("Slide Number Placeholder 17".to_string());
    shape.text_body = Some(TextBody {
      paragraphs: vec![TextParagraph {
        runs: vec![TextRun {
          text: "‹#›".to_string(),
          kind: TextRunKind::Field,
          hyperlink_url: None,
          field_type: Some("slidenum".to_string()),
          run_properties: None,
          math_source: None,
          field_paragraph_properties: None,
        }],
        ..TextParagraph::default()
      }],
      ..TextBody::default()
    });

    assert!(has_inherited_slide_number_field(&shape));
    assert!(is_legacy_slide_number_placeholder(&shape));
    assert!(is_disabled_inherited_slide_number_field(false, &shape));
    assert!(!is_disabled_inherited_slide_number_field(true, &shape));

    shape.user_drawn = true;
    assert!(!is_disabled_inherited_slide_number_field(false, &shape));

    shape.user_drawn = false;
    shape.name = Some("Google Shape;233;p55".to_string());
    assert!(has_inherited_slide_number_field(&shape));
    assert!(!is_legacy_slide_number_placeholder(&shape));
    assert!(!is_disabled_inherited_slide_number_field(false, &shape));
  }

  #[test]
  fn powerpoint_text_effect_bitmap_ceil_does_not_change_continuous_extent() {
    let output = common::drawingml_image_effects::EffectOutputBounds {
      left_pt: -1.25,
      top_pt: 2.0,
      right_pt: 36.31,
      bottom_pt: 18.21,
    };
    let target = common::drawingml_image_effects::effect_bitmap_target_with_rounding(
      output,
      common::drawingml_image_effects::EffectOutputBounds {
        left_pt: -4.0,
        top_pt: 0.0,
        right_pt: 40.0,
        bottom_pt: 22.0,
      },
      2.0,
      88,
      44,
      common::drawingml_image_effects::EffectBitmapExtentRounding::Ceil,
    )
    .expect("positive PowerPoint effect target");

    assert_eq!(target.width_px, 76);
    assert_eq!(target.height_px, 33);
    assert!(((output.right_pt - output.left_pt) - 37.56).abs() < 0.000_1);
    assert!(((output.bottom_pt - output.top_pt) - 16.21).abs() < 0.000_1);
  }

  #[test]
  fn compatible_line_spacing_uses_line_height_for_percentage_paragraph_spacing() {
    let paragraph = ParagraphDisplayStyle {
      line_spacing: ParagraphLineSpacing::Percent(0.9),
      ..ParagraphDisplayStyle::default()
    };
    let style = TextStyle {
      font_size_pt: 32.0,
      ..TextStyle::default()
    };
    let compatible = TextLoweringOptions::from_text_body(&TextBody::default());
    let standard = TextLoweringOptions {
      compatible_line_spacing: false,
      ..compatible
    };

    let standard_points = paragraph.spacing_points(
      ParagraphSpacing::Percent(0.2),
      style.font_size_pt,
      &standard,
    );
    let compatible_points = paragraph.spacing_points(
      ParagraphSpacing::Percent(0.2),
      style.font_size_pt,
      &compatible,
    );
    assert!((standard_points - 6.4).abs() < 0.000_1);
    assert!((compatible_points - 7.68).abs() < 0.000_1);
    assert!(
      (paragraph.spacing_points(ParagraphSpacing::Percent(0.2), 48.0, &compatible) - 11.52).abs()
        < 0.000_1
    );
    assert!(
      (paragraph.line_height(&style, &compatible, &mut TextMetrics::new()) - 34.56).abs() < 0.000_1
    );

    let compressed = TextLoweringOptions {
      line_scale: 0.8,
      ..compatible
    };
    assert_eq!(
      paragraph.spacing_points(
        ParagraphSpacing::Percent(0.2),
        style.font_size_pt,
        &compressed
      ),
      compatible_points
    );

    for options in [&standard, &compatible] {
      assert_eq!(
        paragraph.spacing_points(ParagraphSpacing::Points(5.49), style.font_size_pt, options),
        5.0
      );
      assert_eq!(
        paragraph.spacing_points(ParagraphSpacing::Points(5.50), style.font_size_pt, options),
        6.0
      );
    }
  }

  #[test]
  fn explicit_line_spacing_uses_the_native_cell_baseline() {
    let options = TextLoweringOptions::from_text_body(&TextBody::default());
    let mut metrics = TextMetrics::new();
    for (spacing, height, baseline) in [
      (ParagraphLineSpacing::Percent(0.75), 21.6, 16.2),
      (ParagraphLineSpacing::Percent(1.01), 29.088, 21.816),
      (ParagraphLineSpacing::Percent(1.1), 31.68, 23.76),
      (ParagraphLineSpacing::Percent(1.5), 43.2, 32.4),
      (ParagraphLineSpacing::Percent(2.0), 57.6, 43.2),
      (ParagraphLineSpacing::Percent(3.0), 86.4, 64.8),
      (ParagraphLineSpacing::Points(72.0), 72.0, 54.0),
    ] {
      let paragraph = ParagraphDisplayStyle {
        line_spacing: spacing,
        ..ParagraphDisplayStyle::default()
      };
      for family in ["Calibri Light", "Arial", "Arial Black"] {
        let style = TextStyle {
          font_family: Some(Arc::from(family)),
          font_size_pt: 24.0,
          use_windows_font_metrics: true,
          ..TextStyle::default()
        };
        let actual_height = paragraph.line_height(&style, &options, &mut metrics);
        assert!((actual_height - height).abs() < 0.000_1);
        assert!(
          (paragraph.baseline_offset(&style, actual_height, &mut metrics, &options) - baseline)
            .abs()
            < 0.000_1,
          "{family}, {spacing:?}",
        );
        let shifted = TextStyle {
          baseline_shift_pt: 6.0,
          ..style
        };
        assert!(
          (paragraph.baseline_offset(&shifted, actual_height, &mut metrics, &options)
            - (baseline - 6.0))
            .abs()
            < 0.000_1,
        );
      }
    }
  }

  #[test]
  fn empty_paragraph_uses_persisted_end_run_font_size() {
    let mut paragraph = TextParagraph {
      end_paragraph_run_properties: Some(Box::new(a::EndParagraphRunProperties {
        font_size: Some(1_800),
        ..a::EndParagraphRunProperties::default()
      })),
      ..TextParagraph::default()
    };
    let mut empty_style = TextStyle {
      font_size_pt: 32.0,
      drawingml_nominal_font_size_pt: Some(32.0),
      ..TextStyle::default()
    };

    apply_empty_paragraph_end_run_font_size(&paragraph, &mut empty_style);

    assert_eq!(empty_style.font_size_pt, 18.0);
    assert_eq!(empty_style.drawingml_nominal_font_size_pt, Some(18.0));

    paragraph.runs.push(TextRun {
      text: "visible".to_string(),
      kind: TextRunKind::Run,
      hyperlink_url: None,
      field_type: None,
      run_properties: None,
      math_source: None,
      field_paragraph_properties: None,
    });
    let mut visible_style = TextStyle {
      font_size_pt: 32.0,
      drawingml_nominal_font_size_pt: Some(32.0),
      ..TextStyle::default()
    };
    apply_empty_paragraph_end_run_font_size(&paragraph, &mut visible_style);
    assert_eq!(visible_style.font_size_pt, 32.0);
  }

  #[test]
  fn paragraph_spacing_uses_the_largest_run_on_each_edge_line() {
    let run = TextRun {
      text: "edge".to_string(),
      kind: TextRunKind::Run,
      hyperlink_url: None,
      field_type: None,
      run_properties: None,
      math_source: None,
      field_paragraph_properties: None,
    };
    let line_run = |font_size_pt| TextLineRun {
      trailing_spaces: 0,
      run: &run,
      text: "edge".to_string(),
      width_pt: 1.0,
      style: TextStyle {
        font_size_pt,
        ..TextStyle::default()
      },
      kind: TextLineRunKind::Text,
      math: None,
    };
    let segments = vec![
      TextLineSegment {
        start: 0,
        end: 0,
        lines: vec![TextLine {
          runs: vec![line_run(12.0), line_run(48.0)],
          width_pt: 2.0,
          ..Default::default()
        }],
      },
      TextLineSegment {
        start: 0,
        end: 0,
        lines: vec![TextLine {
          runs: vec![line_run(20.0)],
          width_pt: 1.0,
          ..Default::default()
        }],
      },
    ];

    let edges = paragraph_edge_spacing_sizes(
      &segments,
      &TextStyle {
        font_size_pt: 32.0,
        ..Default::default()
      },
      &TextLoweringOptions::from_text_body(&TextBody::default()),
      &mut TextMetrics::new(),
    );

    assert_eq!(edges.first_pt, 48.0);
    assert_eq!(edges.last_pt, 20.0);
  }

  #[test]
  fn semantic_metafile_overlay_distinguishes_ordinary_wmf_from_activex() {
    assert!(supports_semantic_metafile_text(Some("image/x-emf"), false));
    assert!(!supports_semantic_metafile_text(Some("IMAGE/WMF"), false));
    assert!(supports_semantic_metafile_text(Some("IMAGE/WMF"), true));
    assert!(!supports_semantic_metafile_text(Some("image/png"), true));
    assert!(!supports_semantic_metafile_text(None, true));
  }

  #[test]
  fn semantic_text_overlay_retains_the_authored_foreground_color() {
    let authored_color = RgbColor {
      r: 0xf0,
      g: 0xfc,
      b: 0x02,
    };
    let mut style = TextStyle {
      color: authored_color,
      outline_color: Some(RgbColor { r: 1, g: 2, b: 3 }),
      outline_width_pt: 2.0,
      pdf_glyph_outlines: true,
      ..TextStyle::default()
    };

    prepare_pptx_semantic_overlay_style(&mut style);

    assert!(style.semantic_only);
    assert_eq!(style.color, authored_color);
    assert_eq!(style.opacity, 1.0);
    assert_eq!(style.outline_color, None);
    assert_eq!(style.outline_width_pt, 0.0);
    assert!(!style.pdf_glyph_outlines);
  }

  #[test]
  fn archival_shape_effects_omit_top_level_outer_shadow() {
    let color = ResolvedEffectColor {
      color: RgbColor { r: 1, g: 2, b: 3 },
      alpha: 128,
    };
    let mut effects =
      common::drawingml_image_effects::offset_outer_shadow_with_identity(2.0, 3.0, color);
    effects.effects.insert(
      1,
      ImageEffect::Glow {
        radius_px: 4.0,
        raster_length_scale: 1.0,
        bounds_radius_scale: 1.0,
        bounds_radius_offset_px: 0.0,
        spread_ratio: 0.0,
        spread_kernel: common::drawingml_image_effects::GlowSpreadKernel::Square,
        spread_radius_rounding: common::drawingml_image_effects::GlowSpreadRadiusRounding::Outward,
        blur_kernel: common::drawingml_image_effects::GlowBlurKernel::Gaussian,
        color,
      },
    );

    let mut projected = effects.clone();
    apply_powerpoint_archival_effects(&mut projected, false);
    assert!(
      projected
        .effects
        .iter()
        .all(|effect| !matches!(effect, ImageEffect::OuterShadow { .. }))
    );

    apply_powerpoint_archival_effects(&mut effects, true);

    assert_eq!(effects.effects.len(), 2);
    assert!(matches!(effects.effects[0], ImageEffect::Glow { .. }));
    assert!(matches!(effects.effects[1], ImageEffect::Identity));

    let mut effect_dag =
      common::drawingml_image_effects::offset_outer_shadow_with_identity(2.0, 3.0, color);
    effect_dag.kind = common::drawingml_image_effects::ImageEffectContainerKind::Tree;
    apply_powerpoint_archival_effects(&mut effect_dag, true);
    assert!(matches!(
      effect_dag.effects[0],
      ImageEffect::OuterShadow { .. }
    ));
  }

  #[test]
  fn archival_shape_effects_preserve_soft_edge_siblings_and_simplify_chains() {
    use common::drawingml_image_effects::{ImageEffectContainer, ImageEffectContainerKind};

    let mut chain = ImageEffectContainer {
      kind: ImageEffectContainerKind::Tree,
      effects: vec![ImageEffect::Grayscale, ImageEffect::SoftEdge(8.0)],
    };
    apply_powerpoint_archival_effects(&mut chain, true);
    assert_eq!(chain.effects, [ImageEffect::Grayscale]);

    let mut siblings = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: vec![
        ImageEffect::SoftEdge(2.0),
        ImageEffect::Container(ImageEffectContainer {
          kind: ImageEffectContainerKind::Tree,
          effects: vec![ImageEffect::SoftEdge(4.0), ImageEffect::SoftEdge(8.0)],
        }),
      ],
    };
    apply_powerpoint_archival_effects(&mut siblings, true);
    assert!(!siblings.is_identity());
    let [ImageEffect::Identity, ImageEffect::Container(branch)] = siblings.effects.as_slice()
    else {
      panic!("each sibling must still paint its input");
    };
    assert_eq!(branch.effects, [ImageEffect::Identity]);
    assert!(branch.is_identity());
  }

  #[test]
  fn group_child_coordinates_apply_child_extents_scaling() {
    let shape = Shape {
      position: crate::pptx::drawingml::shape::Point { x: 1_000, y: 2_000 },
      size: crate::pptx::drawingml::shape::Size {
        cx: 4_000,
        cy: 6_000,
      },
      child_position: crate::pptx::drawingml::shape::Point { x: 100, y: 200 },
      child_size: crate::pptx::drawingml::shape::Size {
        cx: 2_000,
        cy: 3_000,
      },
      ..Shape::new(ShapeService::Group)
    };

    let child = child_display_offset(&shape, DisplayOffset::default());

    assert_eq!(child.0.as_coeffs()[0], 2.0);
    assert_eq!(child.scale_y(), 2.0);
    assert_eq!(child.0.as_coeffs()[4], 800.0);
    assert_eq!(child.0.as_coeffs()[5], 1_600.0);
    assert_eq!(child.x_pt(100), units::emu_to_points_f32(1_000.0));
    assert_eq!(child.y_pt(200), units::emu_to_points_f32(2_000.0));
  }

  #[test]
  fn nested_group_reflections_transform_the_center_and_compose_leaf_orientation() {
    use crate::pptx::drawingml::shape::{Point, Size};
    let mut group = Shape::new(ShapeService::Group);
    group.position = Point { x: 200, y: 100 };
    group.size = Size { cx: 200, cy: 400 };
    group.child_size = Size { cx: 100, cy: 200 };
    group.flip_v = true;
    let mut leaf = Shape::new(ShapeService::Custom);
    leaf.position = Point { x: 10, y: 20 };
    leaf.size = Size { cx: 10, cy: 20 };
    let placement = GroupPlacement::default().child(&group);
    let offset = placement.shape_offset(&leaf);
    assert_eq!(
      offset.0 * kurbo::Point::new(15.0, 30.0),
      kurbo::Point::new(230.0, 440.0)
    );
    assert_eq!(placement.angle(35.0), -35.0);
    assert_eq!(offset.scale_y(), 2.0);
  }

  #[test]
  fn positive_fill_rectangle_insets_the_image_destination() {
    let rectangle = a::FillRectangle {
      top: Some(DrawingmlPercentageValue::Decimal(34_000)),
      bottom: Some(DrawingmlPercentageValue::Decimal(11_000)),
      ..Default::default()
    };
    let (frame, outsets) = stretch_fill_rectangle_frame(
      &rectangle,
      TextFrame {
        x_pt: 10.0,
        y_pt: 20.0,
        width_pt: 200.0,
        height_pt: 100.0,
      },
    )
    .unwrap();

    assert!(!outsets);
    assert!((frame.x_pt - 10.0).abs() < 0.001);
    assert!((frame.y_pt - 54.0).abs() < 0.001);
    assert!((frame.width_pt - 200.0).abs() < 0.001);
    assert!((frame.height_pt - 55.0).abs() < 0.001);
  }

  #[test]
  fn jfif_density_reports_physical_image_resolution() {
    let jpeg = [
      0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x01, 0x00,
      0x4b, 0x00, 0x4b, 0x00, 0x00, 0xff, 0xd9,
    ];

    assert_eq!(
      common::drawingml_image_tile::jpeg_density_dpi(&jpeg),
      Some((75.0, 75.0))
    );
  }

  #[test]
  fn slide_number_field_uses_the_current_presentation_number() {
    let run = TextRun {
      text: "‹#›".to_string(),
      kind: TextRunKind::Field,
      hyperlink_url: None,
      field_type: Some("slidenum".to_string()),
      run_properties: None,
      math_source: None,
      field_paragraph_properties: None,
    };
    assert_eq!(presentation_field_text(&run, 7, None, None, None), "7");
  }

  #[test]
  fn unspecified_bullet_font_preserves_inherited_font() {
    let mut bullet = BulletDisplay {
      font: Some("Arial".to_string()),
      ..BulletDisplay::default()
    };
    bullet.apply_font(BulletFontOverride::Unspecified);
    assert_eq!(bullet.font.as_deref(), Some("Arial"));
    bullet.apply_font(BulletFontOverride::FollowText);
    assert!(bullet.font.is_none());
  }

  #[test]
  fn blank_soft_break_line_uses_the_ending_style_for_height() {
    let fallback = TextStyle {
      font_size_pt: 24.0,
      ..TextStyle::default()
    };
    let line = TextLine {
      empty_style: Some(Box::new(TextStyle {
        font_size_pt: 36.0,
        ..TextStyle::default()
      })),
      ..TextLine::default()
    };
    let options = TextLoweringOptions::from_text_body(&TextBody::default());
    let paragraph = ParagraphDisplayStyle::from_paragraph(&TextParagraph::default());
    let mut metrics = TextMetrics::new();
    let height = text_line_height(&line, &paragraph, &fallback, &options, &mut metrics);
    assert!((height - 43.2).abs() < 0.000_01);
  }

  #[test]
  fn unreduced_text_preserves_fractional_sizes_in_every_autofit_mode() {
    for auto_fit in [
      TextAutoFit::Unspecified,
      TextAutoFit::NoAutoFit,
      TextAutoFit::Shape,
      TextAutoFit::Normal {
        font_scale: 100_000,
        line_space_reduction: 0,
      },
    ] {
      let body = TextBody {
        display_properties: TextBodyDisplayProperties {
          auto_fit,
          ..Default::default()
        },
        ..Default::default()
      };
      let options = TextLoweringOptions::from_text_body(&body);
      // Native Calibri regular/bold controls distinguish hundredth-point
      // character sizes from LO's whole-point AUTOFIT rounding. Only the
      // existing printer-grid conversion follows the authored/scaled size.
      for (nominal, printed) in [(12.5, 12.48), (13.5, 13.56), (18.25, 18.24)] {
        let mut style = TextStyle {
          font_size_pt: nominal,
          ..Default::default()
        };
        apply_text_scale(&mut style, &options);
        assert!(
          (style.font_size_pt - printed).abs() < 0.0001,
          "autofit={auto_fit:?}, source={nominal}, printed={}",
          style.font_size_pt
        );
        assert_eq!(style.drawingml_nominal_font_size_pt, Some(nominal));
      }
    }
  }

  #[test]
  fn normal_autofit_rounds_reduced_font_sizes_before_printer_quantization() {
    for (nominal, scale, fitted, printed) in [
      (44.0, 90_000, 40.0, 39.96),
      (20.0, 52_400, 10.0, 9.96),
      (20.0, 52_500, 11.0, 11.04),
      (12.5, 99_999, 12.0, 12.0),
      (1.0, 40_000, 1.0, 0.96),
    ] {
      let body = TextBody {
        display_properties: TextBodyDisplayProperties {
          auto_fit: TextAutoFit::Normal {
            font_scale: scale,
            line_space_reduction: 0,
          },
          ..Default::default()
        },
        ..Default::default()
      };
      let mut style = TextStyle {
        font_size_pt: nominal,
        ..Default::default()
      };
      apply_text_scale(&mut style, &TextLoweringOptions::from_text_body(&body));
      assert_eq!(style.drawingml_nominal_font_size_pt, Some(fitted));
      assert!((style.font_size_pt - printed).abs() < 0.0001);
    }
  }

  #[test]
  fn character_bullet_uses_one_unicode_code_point() {
    assert_eq!(character_bullet_label("••").as_deref(), Some("•"));
    assert_eq!(character_bullet_label(""), None);
  }

  #[test]
  fn space_bullet_uses_the_body_advance_but_nbsp_uses_the_marker_face() {
    let paragraph = TextParagraph {
      runs: vec![TextRun {
        text: "Line".into(),
        kind: TextRunKind::Run,
        hyperlink_url: None,
        field_type: None,
        run_properties: None,
        math_source: None,
        field_paragraph_properties: None,
      }],
      ..Default::default()
    };
    let mut style = ParagraphDisplayStyle::default();
    style.bullet.font = Some("Impact".into());
    style.bullet.size = BulletSize::Percent(25.);
    style.bullet.label = Some(" ".into());
    let space = style.bullet(&paragraph);
    assert!(space.font.is_none());
    assert!(matches!(space.size, BulletSize::FollowText));
    style.bullet.label = Some("\u{a0}".into());
    let nbsp = style.bullet(&paragraph);
    assert_eq!(nbsp.font.as_deref(), Some("Impact"));
    assert!(matches!(nbsp.size, BulletSize::Percent(25.)));
  }

  #[test]
  fn picture_bullet_is_centered_in_the_scaled_windows_cell() {
    // 36 pt, 155% at 600 dpi. The same picture can end above or below
    // the baseline depending on the first run's face.
    assert_eq!(picture_bullet_overhang_dots(326., 421., 99.), 2.);
    assert_eq!(picture_bullet_overhang_dots(326., 469., 98.), -22.);
  }

  #[test]
  fn picture_bullet_uses_resolved_and_natural_line_heights() {
    assert!((picture_bullet_y_pt(10.0, 38.4, 38.4, 20.0) - 19.2).abs() < 0.001);
    assert!((picture_bullet_y_pt(10.0, 30.24, 33.6, 20.0) - 13.44).abs() < 0.001);
  }

  #[test]
  fn picture_bullet_is_the_centered_content_of_an_empty_visible_line() {
    let style = ParagraphDisplayStyle::default();
    let bullet = BulletDisplay {
      graphic_size_100mm: Some((720, 720)),
      ..BulletDisplay::default()
    };
    let width = bullet.graphic_size_pt().unwrap().0;
    let leading = style
      .line_boxes(200.0, &bullet, &TextParagraph::default())
      .first
      .leading_pt;
    let x = paragraph_alignment_offset(
      200.0,
      [leading, 0.0],
      0.0,
      0.0,
      false,
      a::TextAlignmentTypeValues::Center,
      true,
    );
    let marker = paragraph_bullet_x(x, 0.0, style.bullet_leading_pt() - leading, width, false);
    assert!((marker + width * 0.5 - 100.0).abs() <= 0.12);
  }

  #[test]
  fn trailing_space_keeps_its_style_for_line_height() {
    let source_run = TextRun {
      text: " ".to_string(),
      kind: TextRunKind::Run,
      hyperlink_url: None,
      field_type: None,
      run_properties: None,
      math_source: None,
      field_paragraph_properties: None,
    };
    let mut line = TextLine {
      width_pt: 8.0,
      runs: vec![TextLineRun {
        trailing_spaces: 0,
        run: &source_run,
        text: " ".to_string(),
        width_pt: 8.0,
        style: TextStyle {
          font_size_pt: 32.0,
          ..TextStyle::default()
        },
        kind: TextLineRunKind::Text,
        math: None,
      }],
      ..TextLine::default()
    };

    trim_text_line_end(&mut line, &mut TextMetrics::new());

    assert!(line.width_pt.abs() < f32::EPSILON);
    assert_eq!(line.runs.len(), 1);
    assert!(line.runs[0].text.is_empty());
    assert_eq!(line.runs[0].style.font_size_pt, 32.0);
  }

  #[test]
  fn formatting_run_boundaries_do_not_create_line_break_opportunities() {
    let joins = |left, right| text_spans_join_without_break(left, right, std::iter::empty());
    assert!(joins("keywords (", "endpararpr"));
    assert!(joins("endpararpr", ")."));
    assert!(!joins("keywords ", "next"));
    assert!(!joins("word", " next"));
  }

  fn numbered_test_paragraph(level: u8) -> TextParagraph {
    TextParagraph {
      level: Some(level),
      runs: vec![TextRun {
        text: "item".to_string(),
        kind: TextRunKind::Run,
        hyperlink_url: None,
        field_type: None,
        run_properties: None,
        math_source: None,
        field_paragraph_properties: None,
      }],
      ..TextParagraph::default()
    }
  }

  #[test]
  fn drawingml_auto_number_sequences_are_independent_by_paragraph_level() {
    let mut state = AutoNumberingState::default();
    let base_bullet = BulletDisplay {
      auto_number: Some(AutoNumberBullet {
        scheme: a::TextAutoNumberSchemeValues::ArabicPeriod,
        start_at: None,
      }),
      ..BulletDisplay::default()
    };

    let mut level_zero_first = base_bullet.clone();
    state.resolve(&numbered_test_paragraph(0), &mut level_zero_first);
    let mut level_one_first = base_bullet.clone();
    state.resolve(&numbered_test_paragraph(1), &mut level_one_first);
    let mut level_zero_second = base_bullet;
    state.resolve(&numbered_test_paragraph(0), &mut level_zero_second);

    assert_eq!(level_zero_first.label.as_deref(), Some("1."));
    assert_eq!(level_one_first.label.as_deref(), Some("1."));
    assert_eq!(level_zero_second.label.as_deref(), Some("2."));
  }

  #[test]
  fn drawingml_auto_number_labels_follow_ecma_schemes() {
    use a::TextAutoNumberSchemeValues as Scheme;

    for (ordinal, label) in [
      (1, "א-"),
      (22, "ת-"),
      (23, "תא-"),
      (44, "תת-"),
      (393, "א-"),
      (785, "א-"),
    ] {
      assert_eq!(format_auto_number(Scheme::Hebrew2Minus, ordinal), label);
    }
    assert_eq!(
      format_auto_number(Scheme::AlphaLowerCharacterPeriod, 27),
      "aa."
    );
    assert_eq!(
      format_auto_number(Scheme::AlphaLowerCharacterPeriod, 53),
      "aaa."
    );
    assert_eq!(
      format_auto_number(Scheme::RomanUpperCharacterParenBoth, 3),
      "(III)"
    );
    assert_eq!(
      format_auto_number(Scheme::EastAsianJapaneseKoreanPeriod, 1),
      "一."
    );
    assert_eq!(
      format_auto_number(Scheme::EastAsianJapaneseKoreanPlain, 10002),
      "一○○○二"
    );
  }

  #[test]
  fn repeated_start_at_describes_one_continuing_sequence() {
    let mut state = AutoNumberingState::default();
    let base_bullet = BulletDisplay {
      auto_number: Some(AutoNumberBullet {
        scheme: a::TextAutoNumberSchemeValues::ArabicPeriod,
        start_at: Some(3),
      }),
      ..BulletDisplay::default()
    };
    let mut first = base_bullet.clone();
    state.resolve(&numbered_test_paragraph(0), &mut first);
    let mut second = base_bullet;
    state.resolve(&numbered_test_paragraph(0), &mut second);

    assert_eq!(first.label.as_deref(), Some("3."));
    assert_eq!(second.label.as_deref(), Some("4."));
  }

  #[test]
  fn paragraph_keeps_master_shape_and_direct_run_style_precedence_layers() {
    let run_properties = |font_size| {
      Some(Box::new(a::DefaultRunProperties {
        font_size: Some(font_size),
        ..a::DefaultRunProperties::default()
      }))
    };
    let paragraph = TextParagraph {
      master_paragraph_style: Some(TextListParagraphStyle::Default(Box::new(
        a::DefaultParagraphProperties {
          default_run_properties: run_properties(1_000),
          ..a::DefaultParagraphProperties::default()
        },
      ))),
      text_paragraph_style: Some(TextListParagraphStyle::Default(Box::new(
        a::DefaultParagraphProperties {
          default_run_properties: run_properties(2_000),
          ..a::DefaultParagraphProperties::default()
        },
      ))),
      paragraph_properties: Some(Box::new(a::ParagraphProperties {
        default_run_properties: run_properties(3_000),
        ..a::ParagraphProperties::default()
      })),
      ..TextParagraph::default()
    };

    let style = ParagraphDisplayStyle::from_paragraph(&paragraph);

    assert_eq!(
      style
        .master_default_run_properties
        .as_deref()
        .and_then(|properties| properties.font_size),
      Some(1_000)
    );
    assert_eq!(
      style
        .text_default_run_properties
        .as_deref()
        .and_then(|properties| properties.font_size),
      Some(2_000)
    );
    assert_eq!(
      style
        .direct_default_run_properties
        .as_deref()
        .and_then(|properties| properties.font_size),
      Some(3_000)
    );
  }

  #[test]
  fn paragraph_margins_follow_style_precedence_and_reduce_the_line_box() {
    let paragraph = TextParagraph {
      master_paragraph_style: Some(TextListParagraphStyle::Default(Box::new(
        a::DefaultParagraphProperties {
          left_margin: Some(457_200),
          right_margin: Some(91_440),
          ..a::DefaultParagraphProperties::default()
        },
      ))),
      text_paragraph_style: Some(TextListParagraphStyle::Default(Box::new(
        a::DefaultParagraphProperties {
          left_margin: Some(742_950),
          ..a::DefaultParagraphProperties::default()
        },
      ))),
      paragraph_properties: Some(Box::new(a::ParagraphProperties {
        right_margin: Some(182_880),
        ..a::ParagraphProperties::default()
      })),
      ..TextParagraph::default()
    };

    let style = ParagraphDisplayStyle::from_paragraph(&paragraph);

    assert!((style.left_margin_pt - 58.5).abs() < 0.001);
    assert!((style.right_margin_pt - 14.4).abs() < 0.001);
    let bullet_left = style.left_offset(true);
    assert!((style.available_width(633.6, bullet_left) - 560.7).abs() < 0.001);
    assert_eq!(style.available_width(50.0, bullet_left), 0.0);

    let mut level_two = TextParagraph {
      level: Some(1),
      ..TextParagraph::default()
    };
    let built_in = TextListStyle::from_pml_default_text_style(None);
    level_two.apply_text_styles(Some(&built_in), None, None);
    assert_eq!(
      ParagraphDisplayStyle::from_paragraph(&level_two).left_margin_pt,
      36.0
    );
    let authored_empty =
      TextListStyle::from_pml_default_text_style(Some(&p::DefaultTextStyle::default()));
    level_two.apply_text_styles(Some(&authored_empty), None, None);
    assert_eq!(
      ParagraphDisplayStyle::from_paragraph(&level_two).left_margin_pt,
      0.0
    );
    let explicit_zero = ParagraphDisplayStyle::from_paragraph(&TextParagraph {
      level: Some(1),
      paragraph_properties: Some(Box::new(a::ParagraphProperties {
        left_margin: Some(0),
        ..a::ParagraphProperties::default()
      })),
      ..TextParagraph::default()
    });
    assert_eq!(explicit_zero.left_margin_pt, 0.0);

    let hanging = ParagraphDisplayStyle {
      left_margin_pt: 8.781_496,
      indent_pt: -8.781_496,
      ..ParagraphDisplayStyle::default()
    };
    let unbulleted_left = hanging.left_offset(false);
    assert!(unbulleted_left.abs() < 0.001);
    assert!((hanging.available_width(74.192_28, unbulleted_left) - 74.192_28).abs() < 0.001);
    let excessive_hanging = ParagraphDisplayStyle {
      left_margin_pt: 28.346_457,
      indent_pt: -36.0,
      ..ParagraphDisplayStyle::default()
    };
    assert_eq!(excessive_hanging.left_offset(false), 0.0);
    assert_eq!(
      excessive_hanging.left_offset(true),
      excessive_hanging.left_margin_pt
    );
    assert_eq!(
      excessive_hanging.available_width(100.0, excessive_hanging.left_offset(false)),
      100.0
    );
    let positive_indent = ParagraphDisplayStyle {
      left_margin_pt: 12.0,
      indent_pt: 6.0,
      ..ParagraphDisplayStyle::default()
    };
    assert_eq!(positive_indent.left_offset(false), 18.0);
  }

  #[test]
  fn paragraph_wrap_truncates_column_width_before_subtracting_margins() {
    let style = ParagraphDisplayStyle {
      left_margin_pt: 0.065,
      right_margin_pt: 0.04,
      indent_pt: 0.02,
      ..ParagraphDisplayStyle::default()
    };
    let column_width = 16.7;
    let lines = style.line_boxes(
      column_width,
      &BulletDisplay::default(),
      &TextParagraph::default(),
    );

    assert!((lines.first.wrap_width_pt - 16.5).abs() < 0.0001);
    assert!((lines.following.wrap_width_pt - 16.52).abs() < 0.0001);
    assert!(
      (style.available_width(column_width, lines.following.leading_pt) - 16.595).abs() < 0.0001
    );
  }

  #[test]
  fn editor_only_placeholder_does_not_render_inherited_bullet() {
    let style = ParagraphDisplayStyle {
      bullet: BulletDisplay {
        label: Some("\u{2022}".to_string()),
        ..BulletDisplay::default()
      },
      ..ParagraphDisplayStyle::default()
    };
    let paragraph = TextParagraph {
      runs: vec![TextRun {
        text: "Click to add text".to_string(),
        kind: TextRunKind::Placeholder,
        hyperlink_url: None,
        field_type: None,
        run_properties: None,
        math_source: None,
        field_paragraph_properties: None,
      }],
      ..TextParagraph::default()
    };

    let bullet = style.bullet(&paragraph);

    assert!(bullet.label.is_none());
    assert!(bullet.picture_relationship_id.is_none());
  }

  #[test]
  fn empty_paragraph_does_not_render_inherited_bullet() {
    let style = ParagraphDisplayStyle {
      bullet: BulletDisplay {
        label: Some("\u{2022}".to_string()),
        ..BulletDisplay::default()
      },
      ..ParagraphDisplayStyle::default()
    };

    let bullet = style.bullet(&TextParagraph::default());

    assert!(bullet.label.is_none());
    assert!(bullet.picture_relationship_id.is_none());
  }

  #[test]
  fn paragraph_level_without_bullet_declaration_stays_unbulleted() {
    let paragraph = TextParagraph {
      level: Some(1),
      runs: vec![TextRun {
        text: "Visible text".to_string(),
        kind: TextRunKind::Run,
        hyperlink_url: None,
        field_type: None,
        run_properties: None,
        math_source: None,
        field_paragraph_properties: None,
      }],
      ..TextParagraph::default()
    };

    let bullet = ParagraphDisplayStyle::default().bullet(&paragraph);

    assert!(bullet.label.is_none());
    assert!(bullet.auto_number.is_none());
    assert!(bullet.picture_relationship_id.is_none());
  }

  #[test]
  fn explicit_level_no_bullet_clears_inherited_bullet() {
    let mut style = ParagraphDisplayStyle {
      bullet: BulletDisplay {
        label: Some("\u{2022}".to_string()),
        ..BulletDisplay::default()
      },
      ..ParagraphDisplayStyle::default()
    };
    style
      .bullet
      .apply_kind(level2_paragraph_properties_bullet(&Some(
        a::Level2ParagraphPropertiesChoice4::NoBullet,
      )));
    let paragraph = TextParagraph {
      level: Some(1),
      runs: vec![TextRun {
        text: "Visible text".to_string(),
        kind: TextRunKind::Run,
        hyperlink_url: None,
        field_type: None,
        run_properties: None,
        math_source: None,
        field_paragraph_properties: None,
      }],
      ..TextParagraph::default()
    };

    let bullet = style.bullet(&paragraph);

    assert!(bullet.label.is_none());
    assert!(bullet.picture_relationship_id.is_none());
  }

  #[test]
  fn placeholder_sample_paragraph_supplies_missing_character_bullet() {
    let paragraph = TextParagraph {
      level: Some(1),
      placeholder_paragraph_properties: Some(Box::new(a::ParagraphProperties {
        paragraph_properties_choice3: Some(a::ParagraphPropertiesChoice3::BulletFont(
          a::BulletFont {
            typeface: Some("Wingdings".into()),
            ..a::BulletFont::default()
          },
        )),
        paragraph_properties_choice4: Some(a::ParagraphPropertiesChoice4::CharacterBullet(
          a::CharacterBullet { char: "§".into() },
        )),
        ..a::ParagraphProperties::default()
      })),
      runs: vec![TextRun {
        text: "Visible text".to_string(),
        kind: TextRunKind::Run,
        hyperlink_url: None,
        field_type: None,
        run_properties: None,
        math_source: None,
        field_paragraph_properties: None,
      }],
      ..TextParagraph::default()
    };

    let bullet = ParagraphDisplayStyle::from_paragraph(&paragraph).bullet(&paragraph);

    assert_eq!(bullet.label.as_deref(), Some("§"));
    assert_eq!(bullet.font.as_deref(), Some("Wingdings"));
  }

  #[test]
  fn office_alpha_modulation_wraps_values_beyond_one_hundred_percent() {
    assert_eq!(
      office_alpha_modulate_amount(DrawingmlPercentageValue::Decimal(100_000)),
      1.0
    );
    assert_eq!(
      office_alpha_modulate_amount(DrawingmlPercentageValue::Decimal(150_000)),
      0.5
    );
    assert_eq!(
      office_alpha_modulate_amount(DrawingmlPercentageValue::Decimal(200_000)),
      1.0
    );
  }

  #[test]
  fn duotone_interpolation_rounds_the_combined_channels() {
    assert_eq!(duotone_component(0, 20, 220), 20);
    assert_eq!(duotone_component(255, 20, 220), 220);
    assert_eq!(duotone_component(128, 0, 255), 128);
    assert_eq!(duotone_component(128, 32, 240), 136);
  }

  #[test]
  fn office_suppresses_group_fill_on_both_diagram_shape_models() {
    use ooxmlsdk::parts::presentation_document::PresentationDocument;
    use ooxmlsdk::parts::presentation_part::PresentationPart;
    use ooxmlsdk::schemas::schemas_openxmlformats_org_presentationml_2006_main::Presentation;
    use ooxmlsdk::sdk::PresentationDocumentType;

    let model = dgm::ShapeProperties {
      shape_properties_choice2: Some(dgm::ShapePropertiesChoice2::GroupFill),
      ..Default::default()
    };
    let persisted = dsp::ShapeProperties {
      shape_properties_choice2: Some(dsp::ShapePropertiesChoice2::GroupFill),
      ..Default::default()
    };

    assert!(diagram_model_shape_suppresses_fill(&model));
    let mut package = PresentationDocument::create(PresentationDocumentType::Presentation);
    package
      .add_new_part_auto_id::<PresentationPart>()
      .unwrap()
      .set_root_element(&mut package, Presentation::default())
      .unwrap();
    let import = PowerPointImport::import_document(&package).unwrap();
    let slide = SlidePersist::new_slide(
      String::new(),
      String::new(),
      crate::pptx::slide::SlideSize {
        width_pt: 720.0,
        height_pt: 540.0,
      },
    );
    // MS-OI29500 §21.4.3.7: the parent brush leaves a diagram shape's
    // grpFill invisible. Exercise paint resolution on the persisted shape.
    let group_fill = common::Fill::Solid(common::Color {
      r: 0,
      g: 0,
      b: 0,
      a: 255,
    });
    assert!(
      diagram_shape_common_fill(
        &import,
        &slide,
        &persisted,
        shared_diagram::DiagramBounds {
          x: 0.0,
          y: 0.0,
          width: 100.0,
          height: 100.0,
        },
        Some(&group_fill),
      )
      .is_none()
    );
  }

  #[test]
  fn office_circle_gradient_circumscribes_the_transformed_rectangle() {
    let transform = common::office_circle_gradient_transform(common::Transform {
      m11: 3.0,
      m22: 4.0,
      ..common::Transform::default()
    });

    assert!((transform.m11 - 5.0).abs() < f32::EPSILON);
    assert!((transform.m22 - 5.0).abs() < f32::EPSILON);
    assert!((transform.dx.0 + 1.0).abs() < f32::EPSILON);
    assert!((transform.dy.0 + 0.5).abs() < f32::EPSILON);
  }

  #[test]
  fn powerpoint_page_fixed_gradient_uses_path_extrema_not_frame_corners() {
    let commands = [
      (0.0, 0.0),
      (130.0, 0.0),
      (180.0, 50.0),
      (130.0, 100.0),
      (0.0, 100.0),
      (50.0, 50.0),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (x, y))| {
      if index == 0 {
        common::PathCommand::MoveTo(common_point(x, y))
      } else {
        common::PathCommand::LineTo(common_point(x, y))
      }
    })
    .chain([common::PathCommand::Close])
    .collect::<Vec<_>>();
    for (angle, width, height) in [
      (0.0_f64, 180.0, 100.0),
      (30.0, 180.88457, 151.60254),
      (90.0, 100.0, 180.0),
    ] {
      let paths = [common::DrawingPath {
        commands: transform_commands(commands.clone(), Affine::rotate(angle.to_radians())),
        ..Default::default()
      }];
      let bounds = drawing_paths_bounds(&paths, Affine::IDENTITY).unwrap();
      assert!((bounds.size.width.0 - width).abs() < 0.0001);
      assert!((bounds.size.height.0 - height).abs() < 0.0001);
    }
    // Bézier control points are not extrema: the arch reaches y=75, not100.
    let curve = [common::DrawingPath {
      commands: vec![
        common::PathCommand::MoveTo(common_point(0.0, 0.0)),
        common::PathCommand::CubicTo {
          control1: common_point(0.0, 100.0),
          control2: common_point(100.0, 100.0),
          end: common_point(100.0, 0.0),
        },
      ],
      ..Default::default()
    }];
    assert_eq!(
      drawing_paths_bounds(&curve, Affine::IDENTITY)
        .unwrap()
        .size
        .height
        .0,
      75.0
    );
    assert!(drawing_paths_bounds(&[], Affine::IDENTITY).is_none());
  }

  #[test]
  fn powerpoint_scaled_gradient_uses_the_color_field_normal() {
    let bounds = common_rect(0.0, 0.0, 120.0, 160.0);
    let (start, end) = linear_gradient_line(bounds, 45.0, true);
    // The two ends of this native 45-degree color ramp on a 3:4 shape.
    for (actual, expected) in [
      (start.x.0, -16.8),
      (start.y.0, 22.4),
      (end.x.0, 136.8),
      (end.y.0, 137.6),
    ] {
      assert!((actual - expected).abs() < 0.001);
    }
  }

  #[test]
  fn powerpoint_two_stop_linear_gradient_uses_fixed_output_gamma_sigma() {
    let mut stops = [0.0, 1.0].map(|position| common::GradientStop {
      position,
      color: common::Color {
        a: 255,
        ..Default::default()
      },
      scheme: None,
    });
    assert_eq!(
      powerpoint_fixed_output_linear_gradient_interpolation(&mut stops),
      common::GradientInterpolation::PowerPointGammaSigma
    );
  }

  #[test]
  fn powerpoint_multistop_linear_gradient_keeps_authored_stop_interpolation() {
    let mut stops = [0.0, 0.5, 1.0].map(|position| common::GradientStop {
      position,
      color: common::Color {
        a: 255,
        ..Default::default()
      },
      scheme: None,
    });
    stops[2].color.r = 1;
    assert_eq!(
      powerpoint_fixed_output_linear_gradient_interpolation(&mut stops),
      common::GradientInterpolation::LinearSrgb
    );
  }

  #[test]
  fn powerpoint_opaque_mirrored_gradient_centers_the_inner_color() {
    let mut stops = [0.0, 0.35, 1.0].map(|position| common::GradientStop {
      position,
      color: common::Color {
        a: 255,
        ..Default::default()
      },
      scheme: None,
    });
    stops[1].color.r = 255;
    let mut translucent = stops.clone();
    translucent[1].color.a = 254;
    assert_eq!(
      powerpoint_fixed_output_linear_gradient_interpolation(&mut translucent),
      common::GradientInterpolation::PowerPointPreset
    );
    assert_eq!(translucent[1].position, 0.35);
    assert_eq!(
      powerpoint_fixed_output_linear_gradient_interpolation(&mut stops),
      common::GradientInterpolation::PowerPointGammaSigma
    );
    assert_eq!(stops[1].position, 0.5);
  }

  #[test]
  fn powerpoint_two_stop_linear_gradient_with_interior_endpoints_is_linear() {
    for [first, last] in [
      [0.00001, 1.0],
      [0.25, 1.0],
      [0.5, 1.0],
      [0.0, 0.99999],
      [0.0, 0.75],
      [0.0, 0.5],
      [0.25, 0.75],
      [0.00001, 0.99999],
    ] {
      let mut stops = [first, last].map(|position| common::GradientStop {
        position,
        color: common::Color {
          a: 255,
          ..Default::default()
        },
        scheme: None,
      });
      assert_eq!(
        powerpoint_fixed_output_linear_gradient_interpolation(&mut stops),
        common::GradientInterpolation::LinearSrgb,
        "interior endpoint range {first}..{last} requires boundary padding"
      );
    }
  }

  #[test]
  fn office_path_gradient_focus_is_converted_from_shape_to_tile_space() {
    let gradient = a::GradientFill {
      tile_rectangle: Some(a::TileRectangle {
        top: Some(DrawingmlPercentageValue::Decimal(-100_000)),
        right: Some(DrawingmlPercentageValue::Decimal(-100_000)),
        ..Default::default()
      }),
      ..Default::default()
    };
    let path = a::PathGradientFill {
      fill_to_rectangle: Some(a::FillToRectangle {
        left: Some(DrawingmlPercentageValue::Decimal(100_000)),
        bottom: Some(DrawingmlPercentageValue::Decimal(100_000)),
        ..Default::default()
      }),
      ..Default::default()
    };
    let resolved = common::drawingml_gradient::resolve_path_gradient(
      &gradient,
      &path,
      common::Transform::default(),
    );

    assert_eq!(
      resolved.fill_to,
      common::RelativeRect {
        left: 0.5,
        top: 0.5,
        right: 0.5,
        bottom: 0.5,
      }
    );
    assert_eq!(resolved.transform.m11, 2.0);
    assert_eq!(resolved.transform.m22, 2.0);
    assert_eq!(resolved.transform.dx.0, 0.0);
    assert_eq!(resolved.transform.dy.0, -1.0);
    assert!(!resolved.mirror_tile);
  }

  #[test]
  fn front_facing_empty_text_3d_container_is_inert() {
    let mut scene = a::Scene3DType::default();
    scene.camera.preset = a::PresetCameraValues::OrthographicFront;
    let shape = a::Shape3DType::default();

    assert!(!effective_text_static3d(&scene, &shape));

    scene.light_rig.rotation = Some(a::Rotation {
      revolution: 4_500_000,
      ..Default::default()
    });
    assert!(!effective_text_static3d(&scene, &shape));
    let mut properties = a::BodyProperties {
      scene3_d_type: Some(Box::new(scene.clone())),
      ..a::BodyProperties::default()
    };
    assert!(!effective_text_3d(&properties));

    properties
      .scene3_d_type
      .as_deref_mut()
      .unwrap()
      .camera
      .rotation = Some(a::Rotation::default());
    assert!(!effective_text_3d(&properties));
    properties
      .scene3_d_type
      .as_mut()
      .unwrap()
      .camera
      .rotation
      .as_mut()
      .unwrap()
      .latitude = 1_800_000;
    assert!(effective_text_3d(&properties));

    scene.camera.preset = a::PresetCameraValues::IsometricRightUp;
    assert!(effective_text_static3d(&scene, &shape));
  }
}
