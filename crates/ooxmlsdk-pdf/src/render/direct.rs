mod emf;

use std::borrow::Cow;
use std::io::Write;
use std::num::NonZeroU32;
use std::sync::{Arc, OnceLock};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use pdf_writer::types::{
  LineCapStyle, LineJoinStyle, NumberingStyle, PageLayout, PageMode, TabOrder, TextRenderingMode,
};
use pdf_writer::{Content, Filter, Finish, Name, Null, Pdf, Rect, Ref, Settings, Str, TextStr};
use rustc_hash::FxHashMap as HashMap;
use skrifa::MetadataProvider;

use super::direct_conformance::{ConformanceObjects, DirectConformance};
use super::direct_font::{DirectFontSet, GlyphWidths, RegisteredGlyph, TextFontNames};
use super::direct_form::{DirectForm, DirectFormSet};
use super::direct_glyph::{GlyphOutlinePlacement, build_glyph_outline_path};
use super::direct_gradient::{
  DirectGradientSet, GradientOpacity, RegisteredGradient, RegisteredGradientPattern,
};
use super::direct_image::{DirectImageSet, RegisteredImage};
use super::direct_link::DirectPageLinks;
use super::direct_outline::DirectOutline;
use super::direct_path_gradient::{PathGradientProfile, PathGradientRasterSampling};
use super::direct_pattern::DirectPatternSet;
use super::direct_tag::{DirectPageTags, DirectTaggedPageSource, DirectTagging};
use super::image::{
  DirectRasterColorSpace, DirectRasterEncoding, DirectRasterImage, ImageSet, PdfRasterPixels,
  PreparedRasterImage,
};
use super::link::{InternalLinkTargets, LinkRect};
use super::marker::{
  StrokeMarkerGeometry, shortened_straight_polyline_points, stroke_marker_geometries,
};
use super::metafile::{DrawingForm, Recording};
use super::page::{PageLabelSpec, PageSelection, page_label_spec, pdf_page_dimension};
use crate::error::{PdfError, Result};
use crate::options::{
  PdfImageOptimizationPolicy, PdfOptimizeFor, PdfOptions, PdfPageLayout, PdfStandard,
  PdfViewerMagnification, PdfViewerPageMode,
};
use crate::{
  PdfConversionDiagnostics, PdfConversionOutput, PdfFontAudit, PdfFontAuditOutput,
  PdfPageDiagnostics,
};
use ooxmlsdk_layout::common;

/// Transitional direct-serialization backend.
///
/// Each supported feature is lowered directly into `pdf-writer` objects. A
/// layout feature that has not been migrated must fail here instead of being
/// silently omitted or delegated to the legacy backend.
pub(crate) fn render(
  document: &common::LayoutDocument<'static>,
  options: &PdfOptions,
) -> Result<Vec<u8>> {
  render_inner(document, options, RenderObservation::None).map(|output| output.pdf)
}

pub(crate) fn render_with_diagnostics(
  document: &common::LayoutDocument<'static>,
  options: &PdfOptions,
) -> Result<PdfConversionOutput> {
  let output = render_inner(document, options, RenderObservation::Diagnostics)?;
  Ok(PdfConversionOutput {
    pdf: output.pdf,
    diagnostics: output.diagnostics,
  })
}

pub(crate) fn render_with_font_audit(
  document: &common::LayoutDocument<'static>,
  options: &PdfOptions,
) -> Result<PdfFontAuditOutput> {
  let output = render_inner(document, options, RenderObservation::FontAudit)?;
  Ok(PdfFontAuditOutput {
    pdf: output.pdf,
    audit: output.font_audit,
  })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RenderObservation {
  None,
  Diagnostics,
  FontAudit,
}

struct RenderOutput {
  pdf: Vec<u8>,
  diagnostics: PdfConversionDiagnostics,
  font_audit: PdfFontAudit,
}

fn render_inner(
  document: &common::LayoutDocument<'static>,
  options: &PdfOptions,
  observation: RenderObservation,
) -> Result<RenderOutput> {
  let options = pdf_ua_render_options(document, options)?;
  let options = options.as_ref();
  let conformance = DirectConformance::from_options(options)?;
  let selection =
    PageSelection::from_range(document.pages.len(), options.general.page_range.as_deref())?;
  ensure_page_subset_is_supported(document, options, &selection)?;

  let needs_preparation = selection
    .source_indices
    .iter()
    .any(|&source_index| display_items_need_preparation(&document.pages[source_index].items));
  let paint = needs_preparation.then(|| {
    let all_paint = super::paint::prepare_for_direct(document, options);
    super::paint::PaintDocument {
      pages: selection
        .source_indices
        .iter()
        .map(|&source_index| all_paint.pages[source_index].clone())
        .collect(),
    }
  });
  let diagnostics = if observation == RenderObservation::Diagnostics {
    paint.as_ref().map_or_else(
      || empty_page_diagnostics(document, &selection),
      |paint| super::paint::conversion_diagnostics(paint, options.office_fixed_output_kind()),
    )
  } else {
    PdfConversionDiagnostics::default()
  };
  let font_audit = if observation == RenderObservation::FontAudit {
    paint.as_ref().map_or_else(PdfFontAudit::default, |paint| {
      super::paint::conversion_font_audit_for_direct(paint)
    })
  } else {
    PdfFontAudit::default()
  };
  let pdf = write_page_document(document, options, &selection, paint.as_ref(), conformance)?;
  Ok(RenderOutput {
    pdf,
    diagnostics,
    font_audit,
  })
}

fn pdf_ua_render_options<'a>(
  document: &common::LayoutDocument<'static>,
  options: &'a PdfOptions,
) -> Result<Cow<'a, PdfOptions>> {
  let requests_pdf_ua = options.general.pdf_ua_compliance
    || options
      .standards
      .iter()
      .any(|standard| matches!(standard, PdfStandard::PdfUa1));
  if !requests_pdf_ua {
    return Ok(Cow::Borrowed(options));
  }
  if options
    .metadata
    .title
    .as_deref()
    .is_some_and(|title| !title.trim().is_empty())
  {
    return Ok(Cow::Borrowed(options));
  }

  let title = options
    .source_file_name
    .as_deref()
    .map(str::trim)
    .filter(|title| !title.is_empty())
    .or_else(|| {
      document
        .outline_entries
        .iter()
        .map(|entry| entry.text.trim())
        .find(|title| !title.is_empty())
    })
    .ok_or_else(|| {
      PdfError::Options(
        "PDF/UA requires a non-empty metadata title, source file name, or outline title"
          .to_string(),
      )
    })?;
  let mut effective = options.clone();
  effective.metadata.title = Some(title.to_string());
  Ok(Cow::Owned(effective))
}

fn ensure_page_subset_is_supported(
  document: &common::LayoutDocument<'static>,
  options: &PdfOptions,
  selection: &PageSelection,
) -> Result<()> {
  for &source_index in &selection.source_indices {
    for item in &document.pages[source_index].items {
      ensure_display_item_supported(item)?;
    }
  }
  // Office's built-in fixed-format exporters produce a static PDF view of
  // document controls even when the source contains editable content
  // controls. Keep `form_widget_id` as layout metadata and paint its resolved
  // value normally; interactive AcroForm export is a separate capability.
  if options.watermark.is_some() {
    return Err(PdfError::DirectWriterUnsupported {
      feature: "watermarks",
    });
  }
  Ok(())
}

fn ensure_display_item_supported(item: &common::DisplayItem<'static>) -> Result<()> {
  match item {
    common::DisplayItem::Rect(rect) => {
      ensure_fill_supported(&rect.fill, rect.bounds)?;
      if let Some(stroke) = &rect.stroke {
        ensure_stroke_supported(stroke, StrokeUse::Rectangle)?;
      }
      validate_rect(rect.bounds)
    }
    common::DisplayItem::Line(line) => {
      ensure_stroke_supported(&line.stroke, StrokeUse::Line)?;
      validate_point(line.start)?;
      validate_point(line.end)
    }
    common::DisplayItem::Path(path) => {
      ensure_fill_supported(&path.fill, path.bounds)?;
      if let Some(stroke) = &path.stroke {
        ensure_path_stroke_supported(stroke, path.closed)?;
        if let Some(gradient) = &stroke.gradient {
          DirectGradientSet::validate(gradient, path.bounds)?;
        }
      }
      validate_rect(path.bounds)?;
      for point in &path.points {
        validate_point(*point)?;
      }
      for command in &path.commands {
        validate_path_command(*command)?;
      }
      Ok(())
    }
    common::DisplayItem::Text(text) => {
      validate_point(text.origin)?;
      if !text.line_height.0.is_finite() || text.line_height.0 < 0.0 {
        return Err(PdfError::Writer(format!(
          "invalid text line height {} pt",
          text.line_height.0
        )));
      }
      Ok(())
    }
    common::DisplayItem::Glyphs(_) => unsupported("explicit glyph-run painting"),
    common::DisplayItem::Image(image) => {
      validate_rect(image.bounds)?;
      if !image.rotation_degrees.is_finite() {
        return Err(PdfError::Writer(
          "non-finite image rotation angle".to_string(),
        ));
      }
      for command in &image.clip_path {
        validate_path_command(*command)?;
      }
      Ok(())
    }
    common::DisplayItem::Group(group) => ensure_group_supported(group),
    // Link rectangles use the legacy annotation boundary: malformed or
    // degenerate rectangles are omitted instead of failing visible content.
    common::DisplayItem::LinkArea(_) => Ok(()),
    common::DisplayItem::AnnotationHint(_) => unsupported("annotation hints"),
    common::DisplayItem::Clip(_) => unsupported("display-list clipping operations"),
    common::DisplayItem::Transform(_) => unsupported("display-list transform operations"),
  }
}

fn ensure_group_supported(group: &common::CompositingGroup<'static>) -> Result<()> {
  if group.mask.is_some() {
    return unsupported("group alpha masks");
  }
  if let Some(transform) = group.transform {
    group_local_bounds([0.0, 0.0, 1.0, 1.0], transform)?;
  }
  if group.blend_mode != common::BlendMode::Normal {
    return unsupported("group blend modes");
  }
  opacity_alpha(group.opacity)?;
  match &group.clip {
    Some(common::GroupClip::Rect(rect)) => validate_rect(*rect)?,
    Some(common::GroupClip::EvenOddPath(commands)) => {
      for &command in commands.iter() {
        validate_path_command(command)?;
      }
    }
    None => {}
  }
  for item in &group.items {
    ensure_display_item_supported(item)?;
  }
  Ok(())
}

fn group_matrix(transform: common::Transform) -> PdfTransform {
  [
    transform.m11,
    transform.m12,
    transform.m21,
    transform.m22,
    transform.dx.0,
    transform.dy.0,
  ]
}

fn group_local_bounds(bounds: [f32; 4], transform: common::Transform) -> Result<[f32; 4]> {
  let values = group_matrix(transform);
  if !values.into_iter().all(f32::is_finite) {
    return Err(PdfError::Writer("non-finite group transform".into()));
  }
  let [a, b, c, d, tx, ty] = values.map(f64::from);
  let determinant = a * d - b * c;
  if determinant == 0.0 {
    return Err(PdfError::Writer("non-invertible group transform".into()));
  }
  let mut local = [
    f64::INFINITY,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NEG_INFINITY,
  ];
  for (x, y) in [
    (bounds[0], bounds[1]),
    (bounds[0], bounds[3]),
    (bounds[2], bounds[1]),
    (bounds[2], bounds[3]),
  ] {
    let (x, y) = (f64::from(x) - tx, f64::from(y) - ty);
    let (x, y) = (
      (d * x - c * y) / determinant,
      (-b * x + a * y) / determinant,
    );
    local = [
      local[0].min(x),
      local[1].min(y),
      local[2].max(x),
      local[3].max(y),
    ];
  }
  let local = local.map(|value| value as f32);
  if !local.into_iter().all(f32::is_finite) {
    return Err(PdfError::Writer(
      "group bounds overflow under inverse transform".into(),
    ));
  }
  Ok(local)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StrokeUse {
  Rectangle,
  Line,
  Path,
}

fn ensure_fill_supported(fill: &common::Fill<'static>, bounds: common::Rect) -> Result<()> {
  match fill {
    common::Fill::None => Ok(()),
    common::Fill::Solid(_) => Ok(()),
    common::Fill::Gradient(gradient) => DirectGradientSet::validate(gradient, bounds),
    common::Fill::Pattern(pattern) => DirectPatternSet::validate(*pattern),
    common::Fill::Texture(texture) => DirectPatternSet::validate_texture(texture),
    common::Fill::Theme(_) => unsupported("unresolved theme fills"),
    common::Fill::Image { .. } => unsupported("image fills"),
  }
}

fn ensure_stroke_supported(stroke: &common::Stroke<'static>, usage: StrokeUse) -> Result<()> {
  if !stroke.width.0.is_finite() || stroke.width.0 < 0.0 {
    return Err(PdfError::Writer(format!(
      "invalid stroke width {} pt",
      stroke.width.0
    )));
  }
  if let Some(pattern) = stroke.pattern {
    if usage != StrokeUse::Path
      || stroke.gradient.is_some()
      || stroke.width.0 <= f32::EPSILON
      || stroke_has_visible_endpoint_markers(stroke)
    {
      return unsupported("tiling-pattern stroke without a plain path outline");
    }
    DirectPatternSet::validate(pattern)?;
  }
  if !matches!(stroke.compound, None | Some(common::StrokeCompound::Single)) {
    return unsupported("compound strokes");
  }
  if stroke.alignment == Some(common::StrokeAlignment::Inside) {
    return unsupported("inside-aligned strokes");
  }
  if stroke.gradient.is_some() {
    if usage != StrokeUse::Path {
      return unsupported("gradient strokes on non-path display items");
    }
    if stroke.width.0 <= f32::EPSILON {
      return unsupported("zero-width gradient strokes");
    }
    if stroke_has_visible_endpoint_markers(stroke) {
      return unsupported("gradient stroke endpoint markers");
    }
  }
  if usage != StrokeUse::Path && stroke_has_visible_endpoint_markers(stroke) {
    return unsupported("stroke endpoint markers");
  }
  if usage == StrokeUse::Rectangle
    && (stroke.dash.is_some()
      || stroke.preset_dash.is_some()
      || stroke.dash_offset.0 != 0.0
      || stroke.cap.is_some()
      || stroke.join.is_some())
  {
    return unsupported("styled rectangle outlines");
  }
  if !stroke.dash_offset.0.is_finite() {
    return Err(PdfError::Writer(
      "non-finite stroke dash offset".to_string(),
    ));
  }
  if let Some(values) = stroke.resolved_dash()
    && values
      .iter()
      .any(|value| !value.0.is_finite() || value.0 < 0.0)
  {
    return Err(PdfError::Writer(
      "stroke dash array contains an invalid length".to_string(),
    ));
  }
  if let Some(common::StrokeJoin::Miter { limit: Some(limit) }) = stroke.join
    && (!limit.is_finite() || limit < 1.0)
  {
    return Err(PdfError::Writer(format!(
      "invalid stroke miter limit {limit}"
    )));
  }
  Ok(())
}

fn ensure_path_stroke_supported(stroke: &common::Stroke<'static>, closed: bool) -> Result<()> {
  if !stroke_is_compound(stroke) {
    if stroke.alignment == Some(common::StrokeAlignment::Inside) {
      if !closed
        || stroke_has_visible_endpoint_markers(stroke)
        || stroke.gradient.is_some()
        || stroke.pattern.is_some()
      {
        return unsupported("open, patterned, gradient or marked inside-aligned strokes");
      }
      let mut centered = stroke.clone();
      centered.alignment = None;
      return ensure_stroke_supported(&centered, StrokeUse::Path);
    }
    return ensure_stroke_supported(stroke, StrokeUse::Path);
  }
  if !stroke.width.0.is_finite() || stroke.width.0 < 0.0 {
    return Err(PdfError::Writer(format!(
      "invalid stroke width {} pt",
      stroke.width.0
    )));
  }
  if stroke.pattern.is_some() {
    return unsupported("tiling-pattern strokes");
  }
  if stroke.alignment == Some(common::StrokeAlignment::Inside) {
    return unsupported("inside-aligned strokes");
  }
  if stroke.width.0 <= f32::EPSILON {
    return unsupported("zero-width compound strokes");
  }
  if stroke.gradient.is_some() {
    return unsupported("compound gradient strokes");
  }
  if stroke.resolved_dash().is_some() && !matches!(stroke.cap, None | Some(common::StrokeCap::Flat))
  {
    return unsupported("non-flat dashed compound strokes");
  }
  if stroke_has_visible_endpoint_markers(stroke) {
    return unsupported("compound stroke endpoint markers");
  }
  if !closed && !matches!(stroke.cap, None | Some(common::StrokeCap::Flat)) {
    return unsupported("open compound strokes");
  }
  Ok(())
}

fn stroke_is_compound(stroke: &common::Stroke<'static>) -> bool {
  !matches!(stroke.compound, None | Some(common::StrokeCompound::Single))
}

fn stroke_has_visible_endpoint_markers(stroke: &common::Stroke<'static>) -> bool {
  stroke
    .head_end
    .is_some_and(|end| end.kind != common::StrokeEndKind::None)
    || stroke
      .tail_end
      .is_some_and(|end| end.kind != common::StrokeEndKind::None)
}

fn validate_rect(rect: common::Rect) -> Result<()> {
  validate_point(rect.origin)?;
  if !rect.size.width.0.is_finite() || !rect.size.height.0.is_finite() {
    return Err(PdfError::Writer("non-finite rectangle size".to_string()));
  }
  Ok(())
}

fn validate_point(point: common::Point) -> Result<()> {
  if !point.x.0.is_finite() || !point.y.0.is_finite() {
    return Err(PdfError::Writer("non-finite path coordinate".to_string()));
  }
  Ok(())
}

fn validate_path_command(command: common::PathCommand) -> Result<()> {
  match command {
    common::PathCommand::MoveTo(point) | common::PathCommand::LineTo(point) => {
      validate_point(point)
    }
    common::PathCommand::CubicTo {
      control1,
      control2,
      end,
    } => {
      validate_point(control1)?;
      validate_point(control2)?;
      validate_point(end)
    }
    common::PathCommand::Close => Ok(()),
  }
}

fn unsupported(feature: &'static str) -> Result<()> {
  Err(PdfError::DirectWriterUnsupported { feature })
}

fn empty_page_diagnostics(
  document: &common::LayoutDocument<'static>,
  selection: &PageSelection,
) -> PdfConversionDiagnostics {
  PdfConversionDiagnostics {
    fonts: Vec::new(),
    pages: selection
      .source_indices
      .iter()
      .enumerate()
      .map(|(page_index, &source_index)| {
        let source_page = &document.pages[source_index];
        PdfPageDiagnostics {
          page_index,
          width_pt: pdf_page_dimension(document.engine_kind, source_page.setup.size.width.0),
          height_pt: pdf_page_dimension(document.engine_kind, source_page.setup.size.height.0),
          text_runs: Vec::new(),
        }
      })
      .collect(),
  }
}

fn write_page_document(
  document: &common::LayoutDocument<'static>,
  options: &PdfOptions,
  selection: &PageSelection,
  paint: Option<&super::paint::PaintDocument<'_>>,
  conformance: DirectConformance,
) -> Result<Vec<u8>> {
  let settings = Settings { pretty: false };
  let version = actual_text_version_floor(
    ordinary_pdf_version(options)?,
    paint.is_some_and(|paint| {
      paint_document_requires_actual_text(paint, options.office_fixed_output_kind())
    }),
  );
  let mut refs = RefAllocator::default();
  let catalog_id = refs.alloc()?;
  let page_tree_id = refs.alloc()?;
  let page_objects = selection
    .source_indices
    .iter()
    .map(|_| Ok((refs.alloc()?, refs.alloc()?)))
    .collect::<Result<Vec<_>>>()?;
  let page_heights_pt = selection
    .source_indices
    .iter()
    .map(|&source_index| {
      pdf_page_dimension(
        document.engine_kind,
        document.pages[source_index].setup.size.height.0,
      )
    })
    .collect::<Vec<_>>();
  let outline = DirectOutline::allocate(document, options, selection, &mut refs)?;
  let page_label_entries = page_label_entries(document, selection)
    .into_iter()
    .map(|(output_index, label)| Ok((output_index, label, refs.alloc()?)))
    .collect::<Result<Vec<_>>>()?;
  let named_destinations = collect_named_destinations(document, options, selection, &mut refs)?;
  let attachment_objects =
    super::direct_attachment::AttachmentObjects::allocate(options, || refs.alloc())?;
  let metadata_objects =
    super::direct_metadata::MetadataObjects::allocate(options, version, || refs.alloc())?;
  let conformance_objects = conformance.allocate(&mut refs)?;
  let supports_associated_files = conformance.supports_associated_files(version);
  let mut tagging = super::settings::requests_tagging(options)
    .then(|| DirectTagging::allocate(&mut refs))
    .transpose()?;
  let mut fonts = DirectFontSet::default();
  let mut image_policy = ImageSet::default();
  if let Some(paint) = paint {
    observe_raster_displays(paint, options, &mut image_policy);
  }
  let mut images = DirectImageSet::default();
  let mut patterns = DirectPatternSet::new(
    options.compress_content_streams,
    document.engine_kind,
    options.optimize_for,
  );
  let mut forms = DirectFormSet::default();
  let internal_links = paint
    .map(|paint| InternalLinkTargets::from_layout(paint, document, selection))
    .unwrap_or_default();

  let mut pdf = Pdf::with_settings(settings);
  let (major, minor) = version;
  pdf.set_version(major, minor);
  pdf
    .pages(page_tree_id)
    .kids(page_objects.iter().map(|&(page_id, _)| page_id))
    .count(
      i32::try_from(page_objects.len())
        .map_err(|_| PdfError::Writer("page count exceeds the PDF integer range".to_string()))?,
    );

  for (output_index, (&source_index, &(page_id, content_id))) in selection
    .source_indices
    .iter()
    .zip(&page_objects)
    .enumerate()
  {
    let source_page = &document.pages[source_index];
    let width_pt = pdf_page_dimension(document.engine_kind, source_page.setup.size.width.0);
    let height_pt = pdf_page_dimension(document.engine_kind, source_page.setup.size.height.0);
    validate_page_size(width_pt, height_pt)?;

    // Page contents start with a y reflection. Patterns use the default
    // space of their owning stream and need the same mapping independently.
    let layout_to_page = [1.0, 0.0, 0.0, -1.0, 0.0, height_pt];
    let mut resources = PageResources::new(
      [0.0, 0.0, width_pt, height_pt],
      layout_to_page,
      path_gradient_profile(options),
    );
    let mut page_links = DirectPageLinks::default();
    let mut content = Content::with_settings(settings);
    content.save_state().transform(layout_to_page);
    let paint_page = if display_items_need_preparation(&source_page.items) {
      Some(
        paint
          .and_then(|paint| paint.pages.get(output_index))
          .ok_or_else(|| {
            PdfError::Writer(format!(
              "prepared PDF paint page {output_index} for source page {source_index} is missing"
            ))
          })?,
      )
    } else {
      None
    };
    let mut page_tags = tagging.as_ref().map(|_| DirectPageTags::default());
    if let Some(paint_page) = paint_page {
      image_policy.output_page_index = output_index;
      let mut writer = PreparedPageWriter {
        engine_kind: document.engine_kind,
        options,
        resources: &mut resources,
        fonts: &mut fonts,
        image_policy: &mut image_policy,
        images: &mut images,
        patterns: &mut patterns,
        forms: &mut forms,
        refs: &mut refs,
        internal_links: &internal_links,
        page_links: &mut page_links,
        requires_codepoint_mappings: conformance.requires_codepoint_mappings(),
        requires_actual_text_for_private_use: conformance.requires_actual_text_for_private_use(),
        structure_actual_text: false,
        uses_actual_text: false,
        page_width_pt: width_pt,
        page_height_pt: height_pt,
        group_bounds: [0.0, 0.0, width_pt, height_pt],
        group_to_page: kurbo::Affine::new(layout_to_page.map(f64::from)),
      };
      // The prepared display list can retain table cells and drawing objects
      // outside the physical page. PDF page boxes suppress their ink but not
      // necessarily their extractable text, so preserve the source-backed
      // fixed-output culling boundary before assigning tags or annotations.
      for (item_index, item) in paint_page
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| super::paint::paint_item_intersects_page(item, width_pt, height_pt))
      {
        let annotation_start = writer.page_links.len();
        let marked = page_tags
          .as_mut()
          .map(|tags| tags.begin_prepared(&mut content, item_index, item))
          .transpose()?
          .unwrap_or(false);
        writer.structure_actual_text = marked && super::direct_tag::bitmap_text(item).is_some();
        write_prepared_item(&mut content, item, &mut writer)?;
        if marked {
          content.end_marked_content();
        }
        if let Some(tags) = &mut page_tags {
          tags.finish_item(item_index, annotation_start, writer.page_links.len())?;
        }
      }
    } else {
      for (item_index, item) in source_page.items.iter().enumerate() {
        let marked = page_tags
          .as_mut()
          .map(|tags| tags.begin_display(&mut content, item_index, item))
          .transpose()?
          .unwrap_or(false);
        write_display_item(
          &mut content,
          item,
          &mut DisplayPageWriter {
            engine_kind: document.engine_kind,
            resources: &mut resources,
            patterns: &mut patterns,
            images: &mut images,
            refs: &mut refs,
            page_height_pt: height_pt,
          },
        )?;
        if marked {
          content.end_marked_content();
        }
      }
    }
    content.restore_state();
    let content = content.finish();
    write_content_stream(
      &mut pdf,
      content_id,
      content.as_slice(),
      options.compress_content_streams,
    )?;
    resources.write_objects(&mut pdf);

    let struct_parent_key = match (&mut tagging, page_tags) {
      (Some(tagging), Some(page_tags)) => tagging.finish_page(
        DirectTaggedPageSource {
          document,
          page_index: source_index,
          page_id,
        },
        paint_page,
        page_tags,
        &mut page_links,
        &mut refs,
      )?,
      (None, None) => None,
      _ => {
        return Err(PdfError::Writer(
          "direct tagged-PDF page state is inconsistent".to_string(),
        ));
      }
    };
    page_links.write_objects(&mut pdf, height_pt, &page_objects, &page_heights_pt)?;

    let mut page = pdf.page(page_id);
    page
      .parent(page_tree_id)
      .media_box(Rect::new(0.0, 0.0, width_pt, height_pt))
      .contents(content_id);
    {
      let mut dictionary = page.resources();
      resources.write_dictionary(&mut dictionary);
    }
    if let Some(key) = struct_parent_key {
      page.struct_parents(key);
    }
    if conformance.requires_structure_tab_order() {
      page.tab_order(TabOrder::StructureOrder);
    }
    if !page_links.is_empty() {
      page.annotations(page_links.ids());
    }
    page.finish();
  }

  fonts.write_objects(&mut pdf, || refs.alloc())?;
  patterns.write_objects(&mut pdf)?;
  images.write_objects(&mut pdf)?;
  forms.write_objects(&mut pdf)?;
  if let Some(tagging) = &tagging {
    tagging.write_objects(&mut pdf);
  }
  if let Some(outline) = &outline {
    outline.write_objects(&mut pdf, document, selection, &page_objects)?;
  }

  write_page_label_objects(&mut pdf, &page_label_entries)?;
  write_named_destination_objects(
    &mut pdf,
    document,
    selection,
    &page_objects,
    &named_destinations,
  );
  attachment_objects.write_objects(&mut pdf, version, supports_associated_files)?;
  conformance.write_objects(&mut pdf, conformance_objects)?;
  super::direct_metadata::write(
    &mut pdf,
    metadata_objects,
    options,
    version,
    page_objects.len(),
    conformance,
  )?;
  write_catalog(
    &mut pdf,
    CatalogObjects {
      catalog_id,
      page_tree_id,
      page_objects: &page_objects,
      page_label_entries: &page_label_entries,
      named_destinations: &named_destinations,
      attachments: &attachment_objects,
      metadata_id: metadata_objects.xmp_id(),
      tagging: tagging.as_ref(),
      outline: outline.as_ref(),
      supports_associated_files,
      conformance,
      conformance_objects,
    },
    options,
  )?;

  let mut bytes = pdf.finish();
  bytes.push(b'\n');
  Ok(bytes)
}

fn observe_raster_displays(
  paint: &super::paint::PaintDocument<'_>,
  options: &PdfOptions,
  image_policy: &mut ImageSet,
) {
  let mut excel_screen_pictures = Vec::new();
  for (page_index, page) in paint.pages.iter().enumerate() {
    for item in page
      .items
      .iter()
      .filter(|item| super::paint::paint_item_intersects_page(item, page.width_pt, page.height_pt))
    {
      observe_raster_display_item(
        item,
        options,
        image_policy,
        &mut excel_screen_pictures,
        page_index,
        kurbo::Affine::IDENTITY,
      );
    }
  }
  image_policy.plan_excel_screen_pictures(&excel_screen_pictures, options);
}

// EMF+ printer records place bitmaps in device pixels. Use the transformed
// axis lengths for image selection and keep the local rectangle for painting.
fn placed_raster_size((width, height): (f32, f32), transform: kurbo::Affine) -> (f32, f32) {
  let [a, b, c, d, ..] = transform.as_coeffs();
  (width * a.hypot(b) as f32, height * c.hypot(d) as f32)
}

fn observe_raster_display_item<'a, 'doc>(
  item: &'a super::paint::PaintItem<'doc>,
  options: &PdfOptions,
  image_policy: &mut ImageSet,
  excel_screen_pictures: &mut Vec<super::image::ExcelScreenPicture<'a, 'doc>>,
  page_index: usize,
  placement: kurbo::Affine,
) {
  match item {
    super::paint::PaintItem::Image(image) => {
      if options.optimize_for == crate::PdfOptimizeFor::Print
        && let Some(layer) = &image.metafile_drawing
        && let Some(DrawingForm::Group(Recording::Emf(form)) | DrawingForm::EmfPicture(form)) =
          &layer.form
      {
        emf::observe_displays(form, &layer.drawing, image_policy);
      }
      let materialized_outsets = image.materialized_crop_outsets(options);
      let Some(display_size_pt) = expanded_image_display_size(
        image.width_pt,
        image.height_pt,
        materialized_outsets.unwrap_or(image.crop),
      ) else {
        return;
      };
      match options.office_fixed_output_kind() {
        Some(crate::PdfDocumentKind::Pptx) => {
          image_policy.observe_powerpoint_picture(image, display_size_pt)
        }
        Some(crate::PdfDocumentKind::Xlsx) => {
          if materialized_outsets.is_none() {
            if options.optimize_for == crate::PdfOptimizeFor::Screen {
              excel_screen_pictures.push((image, display_size_pt, page_index));
            } else {
              image_policy.observe_excel_picture_display(
                &image.data,
                image.content_type.as_deref(),
                options,
                display_size_pt,
                image.blip_compression_state,
              );
            }
          }
        }
        Some(crate::PdfDocumentKind::Docx) => {
          let display_size_pt = placed_raster_size(display_size_pt, placement);
          image_policy.observe_word_border_tile(
            page_index,
            &image.data,
            image.content_type.as_deref(),
            display_size_pt,
          );
          image_policy.observe_word_jpeg_display(
            &image.data,
            image.content_type.as_deref(),
            options,
            display_size_pt,
            image.blip_compression_state,
          );
          image_policy.observe_word_screen_display(
            &image.data,
            image.content_type.as_deref(),
            options,
            display_size_pt,
            image.crop,
            (placement == kurbo::Affine::IDENTITY
              && image.rotation_deg == 0.0
              && !image.flip_horizontal
              && !image.flip_vertical)
              .then_some(super::image::WordPictureOrigin {
                x_pt: image.x_pt,
                y_pt: image.y_pt,
                floating_vml: image.metafile_fixed_output_profile
                  == common::MetafileFixedOutputProfile::WordFloatingVmlPicture,
              }),
          );
        }
        None => {}
      }
    }
    super::paint::PaintItem::Group {
      items, transform, ..
    } => {
      let placement = transform.map_or(placement, |t| {
        placement * kurbo::Affine::new(group_matrix(t).map(f64::from))
      });
      for item in items {
        observe_raster_display_item(
          item,
          options,
          image_policy,
          excel_screen_pictures,
          page_index,
          placement,
        );
      }
    }
    super::paint::PaintItem::Text(_)
    | super::paint::PaintItem::LinkArea(_)
    | super::paint::PaintItem::Rect(_)
    | super::paint::PaintItem::Line(_)
    | super::paint::PaintItem::Polyline(_) => {}
  }
}

struct CatalogObjects<'a, 'attachment> {
  catalog_id: Ref,
  page_tree_id: Ref,
  page_objects: &'a [(Ref, Ref)],
  page_label_entries: &'a [(usize, Option<PageLabelSpec>, Ref)],
  named_destinations: &'a [NamedDestinationEntry],
  attachments: &'a super::direct_attachment::AttachmentObjects<'attachment>,
  metadata_id: Ref,
  tagging: Option<&'a DirectTagging>,
  outline: Option<&'a DirectOutline>,
  supports_associated_files: bool,
  conformance: DirectConformance,
  conformance_objects: ConformanceObjects,
}

fn write_catalog(
  pdf: &mut Pdf,
  objects: CatalogObjects<'_, '_>,
  options: &PdfOptions,
) -> Result<()> {
  let CatalogObjects {
    catalog_id,
    page_tree_id,
    page_objects,
    page_label_entries,
    named_destinations,
    attachments,
    metadata_id,
    tagging,
    outline,
    supports_associated_files,
    conformance,
    conformance_objects,
  } = objects;
  let mut catalog = pdf.catalog(catalog_id);
  catalog.pages(page_tree_id);
  catalog.metadata(metadata_id);

  if let Some(tagging) = tagging {
    catalog.pair(Name(b"StructTreeRoot"), tagging.root_id());
    let mut mark_info = catalog.mark_info();
    mark_info.marked(true);
    if conformance.requests_pdf_ua() {
      mark_info.suspects(false);
    }
    mark_info.finish();
  }
  if let Some(outline) = outline {
    catalog.outlines(outline.root_id());
  }

  if let Some(language) = options.canonical_document_language() {
    catalog.lang(TextStr(&language));
  }

  if !page_label_entries.is_empty() {
    let mut tree = catalog.page_labels();
    let mut numbers = tree.nums();
    for &(output_index, _, label_id) in page_label_entries {
      let output_index = i32::try_from(output_index).map_err(|_| {
        PdfError::Writer("page-label index exceeds the PDF integer range".to_string())
      })?;
      numbers.insert(output_index, label_id);
    }
    numbers.finish();
    tree.finish();
  }

  if !named_destinations.is_empty() || !attachments.is_empty() {
    let mut names = catalog.names();
    if !named_destinations.is_empty() {
      let mut tree = names.destinations();
      let mut entries = tree.names();
      for destination in named_destinations {
        entries.insert(Str(destination.name.as_bytes()), destination.id);
      }
      entries.finish();
      tree.finish();
    }
    if !attachments.is_empty() {
      attachments.write_name_tree(&mut names);
    }
    names.finish();
  }

  attachments.write_catalog_associations(&mut catalog, supports_associated_files);
  conformance.write_catalog(&mut catalog, conformance_objects);

  match options.viewer.page_layout {
    PdfPageLayout::Default => {}
    PdfPageLayout::SinglePage => {
      catalog.page_layout(PageLayout::SinglePage);
    }
    PdfPageLayout::Continuous => {
      catalog.page_layout(PageLayout::OneColumn);
    }
    PdfPageLayout::ContinuousFacing => {
      // The catalog's PageLayout controls which side holds odd-numbered
      // pages. ViewerPreferences/Direction instead declares the predominant
      // text reading order; changing it can reverse extracted Unicode text.
      catalog.page_layout(if options.viewer.first_page_left {
        PageLayout::TwoColumnLeft
      } else {
        PageLayout::TwoColumnRight
      });
    }
  }

  let requested_page_mode = viewer_page_mode(options.viewer.page_mode);
  if options.viewer.full_screen {
    catalog.page_mode(PageMode::FullScreen);
  } else if options.viewer.page_mode != PdfViewerPageMode::Default {
    catalog.page_mode(requested_page_mode);
  }

  let display_document_title = options.metadata.title.as_deref().is_some_and(|title| {
    !title.is_empty() && (options.viewer.display_document_title || conformance.requests_pdf_ua())
  });
  let needs_preferences = options.viewer.hide_toolbar
    || options.viewer.hide_menubar
    || options.viewer.hide_window_controls
    || options.viewer.fit_window
    || options.viewer.center_window
    || options.viewer.full_screen
    || display_document_title;
  if needs_preferences {
    let mut preferences = catalog.viewer_preferences();
    if options.viewer.hide_toolbar {
      preferences.hide_toolbar(true);
    }
    if options.viewer.hide_menubar {
      preferences.hide_menubar(true);
    }
    if options.viewer.hide_window_controls {
      preferences.pair(Name(b"HideWindowUI"), true);
    }
    if options.viewer.fit_window {
      preferences.fit_window(true);
    }
    if options.viewer.center_window {
      preferences.center_window(true);
    }
    if display_document_title {
      preferences.display_doc_title(true);
    }
    if options.viewer.full_screen {
      preferences.non_full_screen_page_mode(requested_page_mode);
    }
    preferences.finish();
  }

  let needs_open_action = options.viewer.initial_page != 1
    || options.viewer.magnification != PdfViewerMagnification::Default;
  if needs_open_action {
    let page_index = usize::try_from(options.viewer.initial_page)
      .ok()
      .and_then(|page| page.checked_sub(1))
      .filter(|&page| page < page_objects.len())
      .ok_or_else(|| {
        PdfError::Options(format!(
          "viewer initial page {} exceeds the generated PDF page count {}",
          options.viewer.initial_page,
          page_objects.len()
        ))
      })?;
    let page_id = page_objects[page_index].0;
    let mut action = catalog.insert(Name(b"OpenAction")).array();
    action.item(page_id);
    match options.viewer.magnification {
      PdfViewerMagnification::Default => {
        action.item(Name(b"XYZ"));
        action.item(Null);
        action.item(Null);
        action.item(0);
      }
      PdfViewerMagnification::FitInWindow => {
        action.item(Name(b"Fit"));
      }
      PdfViewerMagnification::FitWidth => {
        action.item(Name(b"FitH"));
        action.item(Null);
      }
      PdfViewerMagnification::FitVisible => {
        action.item(Name(b"FitBH"));
        action.item(Null);
      }
      PdfViewerMagnification::Zoom(zoom) => {
        action.item(Name(b"XYZ"));
        action.item(Null);
        action.item(Null);
        action.item(zoom);
      }
    }
    action.finish();
  }
  catalog.finish();
  Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct NamedDestinationEntry {
  name: String,
  output_page_index: usize,
  id: Ref,
}

fn collect_named_destinations(
  document: &common::LayoutDocument<'static>,
  options: &PdfOptions,
  selection: &PageSelection,
  refs: &mut RefAllocator,
) -> Result<Vec<NamedDestinationEntry>> {
  if !options.links.export_bookmarks_to_pdf_destinations {
    return Ok(Vec::new());
  }

  let mut destinations = document
    .anchor_pages
    .iter()
    .filter_map(|anchor| {
      let output_page_index = selection.output_index(anchor.page_index)?;
      (!anchor.name.is_empty() && anchor.page_index < document.pages.len())
        .then(|| (anchor.name.to_string(), output_page_index))
    })
    .collect::<Vec<_>>();
  destinations.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
  if let Some(duplicate) = destinations
    .windows(2)
    .find(|pair| pair[0].0.as_bytes() == pair[1].0.as_bytes())
  {
    return Err(PdfError::Options(format!(
      "bookmark '{}' resolves to more than one PDF destination",
      duplicate[0].0
    )));
  }

  destinations
    .into_iter()
    .map(|(name, output_page_index)| {
      Ok(NamedDestinationEntry {
        name,
        output_page_index,
        id: refs.alloc()?,
      })
    })
    .collect()
}

fn write_named_destination_objects(
  pdf: &mut Pdf,
  document: &common::LayoutDocument<'static>,
  selection: &PageSelection,
  page_objects: &[(Ref, Ref)],
  destinations: &[NamedDestinationEntry],
) {
  for destination in destinations {
    let source_page_index = selection.source_indices[destination.output_page_index];
    let page_height = pdf_page_dimension(
      document.engine_kind,
      document.pages[source_page_index].setup.size.height.0,
    );
    pdf
      .destination(destination.id)
      .page(page_objects[destination.output_page_index].0)
      .xyz(0.0, page_height, None);
  }
}

fn page_label_entries(
  document: &common::LayoutDocument<'static>,
  selection: &PageSelection,
) -> Vec<(usize, Option<PageLabelSpec>)> {
  let labels = selection
    .source_indices
    .iter()
    .map(|&source_index| page_label_spec(document, source_index))
    .collect::<Vec<_>>();
  if labels.iter().all(Option::is_none) {
    return Vec::new();
  }

  let mut entries = Vec::new();
  let mut previous = None;
  for (output_index, label) in labels.into_iter().enumerate() {
    let continues = previous.is_some_and(|previous| page_label_continues(previous, label));
    if output_index == 0 || !continues {
      entries.push((output_index, label));
    }
    previous = Some(label);
  }
  entries
}

fn page_label_continues(previous: Option<PageLabelSpec>, current: Option<PageLabelSpec>) -> bool {
  match (previous, current) {
    (None, None) => true,
    (Some(previous), Some(current)) => {
      let previous = previous.start.map_or(1, NonZeroU32::get);
      let current = current.start.map_or(1, NonZeroU32::get);
      previous.checked_add(1) == Some(current)
    }
    _ => false,
  }
}

fn write_page_label_objects(
  pdf: &mut Pdf,
  entries: &[(usize, Option<PageLabelSpec>, Ref)],
) -> Result<()> {
  for &(_, label, label_id) in entries {
    let mut object = pdf
      .indirect(label_id)
      .start::<pdf_writer::writers::PageLabel>();
    if let Some(label) = label {
      object.style(NumberingStyle::Arabic);
      if let Some(start) = label.start {
        let start = i32::try_from(start.get()).map_err(|_| {
          PdfError::Writer("page-label start exceeds the PDF integer range".to_string())
        })?;
        object.offset(start);
      }
    }
    object.finish();
  }
  Ok(())
}

fn viewer_page_mode(mode: PdfViewerPageMode) -> PageMode {
  match mode {
    PdfViewerPageMode::Default => PageMode::UseNone,
    PdfViewerPageMode::UseOutlines => PageMode::UseOutlines,
    PdfViewerPageMode::UseThumbs => PageMode::UseThumbs,
  }
}

fn display_items_need_preparation(items: &[common::DisplayItem<'static>]) -> bool {
  items.iter().any(|item| match item {
    common::DisplayItem::Text(_)
    | common::DisplayItem::Image(_)
    | common::DisplayItem::LinkArea(_) => true,
    common::DisplayItem::Rect(rect) => matches!(rect.fill, common::Fill::Texture(_)),
    common::DisplayItem::Path(path) => {
      matches!(path.fill, common::Fill::Texture(_))
        || path
          .stroke
          .as_ref()
          .is_some_and(|stroke| stroke.head_end.is_some() || stroke.tail_end.is_some())
    }
    common::DisplayItem::Group(group) => {
      !group.flatten_identity
        || group.transform.is_some()
        || (group.opacity - 1.0).abs() > f32::EPSILON
        || display_items_need_preparation(&group.items)
    }
    common::DisplayItem::Glyphs(_)
    | common::DisplayItem::AnnotationHint(_)
    | common::DisplayItem::Clip(_)
    | common::DisplayItem::Transform(_)
    | common::DisplayItem::Line(_) => false,
  })
}

struct PreparedPageWriter<'a> {
  engine_kind: common::LayoutEngineKind,
  options: &'a PdfOptions,
  resources: &'a mut PageResources,
  fonts: &'a mut DirectFontSet,
  image_policy: &'a mut ImageSet,
  images: &'a mut DirectImageSet,
  patterns: &'a mut DirectPatternSet,
  forms: &'a mut DirectFormSet,
  refs: &'a mut RefAllocator,
  internal_links: &'a InternalLinkTargets,
  page_links: &'a mut DirectPageLinks,
  requires_codepoint_mappings: bool,
  requires_actual_text_for_private_use: bool,
  structure_actual_text: bool,
  uses_actual_text: bool,
  page_width_pt: f32,
  page_height_pt: f32,
  group_bounds: [f32; 4],
  group_to_page: kurbo::Affine,
}

impl PreparedPageWriter<'_> {
  fn for_form<'a>(
    &'a mut self,
    resources: &'a mut PageResources,
    group_bounds: [f32; 4],
  ) -> PreparedPageWriter<'a> {
    PreparedPageWriter {
      engine_kind: self.engine_kind,
      options: self.options,
      resources,
      fonts: &mut *self.fonts,
      image_policy: &mut *self.image_policy,
      images: &mut *self.images,
      patterns: &mut *self.patterns,
      forms: &mut *self.forms,
      refs: &mut *self.refs,
      internal_links: self.internal_links,
      page_links: &mut *self.page_links,
      requires_codepoint_mappings: self.requires_codepoint_mappings,
      requires_actual_text_for_private_use: self.requires_actual_text_for_private_use,
      structure_actual_text: self.structure_actual_text,
      uses_actual_text: false,
      page_width_pt: self.page_width_pt,
      page_height_pt: self.page_height_pt,
      group_bounds,
      group_to_page: self.group_to_page,
    }
  }
}

fn write_prepared_item(
  content: &mut Content,
  item: &super::paint::PaintItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  match item {
    super::paint::PaintItem::Text(text) => write_prepared_text(content, text, writer),
    super::paint::PaintItem::Rect(rect) => write_prepared_rect(content, rect, writer),
    super::paint::PaintItem::Line(line) => {
      write_prepared_line(content, line, writer.resources, writer.refs)
    }
    super::paint::PaintItem::Polyline(path) => write_prepared_polyline(content, path, writer),
    super::paint::PaintItem::Group {
      recording,
      mask,
      clip,
      transform,
      blend_mode,
      opacity,
      flatten_identity,
      items,
    } => {
      if mask.is_some() {
        return unsupported("group alpha masks");
      }
      if *blend_mode != common::BlendMode::Normal {
        return unsupported("group blend modes");
      }
      let alpha = opacity_alpha(*opacity)?;
      let parent_bounds = writer.group_bounds;
      let parent_to_page = writer.group_to_page;
      let annotation_start = writer.page_links.len();
      let pushed_clip = push_group_clip(content, clip.as_ref());
      let recording = if !*flatten_identity
        && alpha == u8::MAX
        && let Some(transform) = transform
      {
        match recording {
          Some(Recording::WordPattern(form)) => Some((
            MetafileTransform {
              enclosing: None,
              outer_clip: None,
              size_pt: form.size,
              scale: form.scale,
              placement: form.placement([transform.dx.0, transform.dy.0], writer.page_height_pt),
            },
            form.local_height,
          )),
          Some(Recording::Emf(form)) => form
            .transform(writer.page_height_pt)
            .map(|m| (m, form.frame.size_pt()[1])),
          None => None,
        }
      } else {
        None
      };
      if let Some(transform) = transform {
        writer.group_bounds = group_local_bounds(parent_bounds, *transform)?;
        let matrix = group_matrix(*transform);
        writer.group_to_page *= kurbo::Affine::new(matrix.map(f64::from));
        content.save_state();
        if let Some((form, _)) = &recording {
          let height = form
            .enclosing
            .filter(|outer| !outer.single)
            .map_or(writer.page_height_pt, |outer| outer.size_pt[1]);
          content
            .transform([1., 0., 0., -1., 0., height])
            .transform(form.placement);
        } else {
          content.transform(matrix);
        }
      }
      let is_coordinate_scale = transform.is_none_or(is_uniform_scale_about_origin);
      if *flatten_identity && alpha == u8::MAX && is_coordinate_scale {
        for child in items {
          write_prepared_item(content, child, writer)?;
        }
      } else {
        // Group alpha belongs to the Do operation, not its children. The
        // transparency Form initializes their alpha to one (PDF 1.5 §7.5.5).
        if alpha != u8::MAX {
          content.save_state();
          set_alpha(content, writer.resources, writer.refs, None, Some(alpha))?;
        }
        write_prepared_group_form(content, items, writer, alpha == u8::MAX, recording)?;
        if alpha != u8::MAX {
          content.restore_state();
        }
      }
      if let Some(transform) = transform {
        content.restore_state();
        writer.group_bounds = parent_bounds;
        writer.group_to_page = parent_to_page;
        writer
          .page_links
          .transform_since(annotation_start, *transform)?;
      }
      if pushed_clip {
        content.restore_state();
      }
      Ok(())
    }
    super::paint::PaintItem::Image(image) => {
      write_prepared_image(content, image, writer)?;
      if let Some(url) = image.hyperlink_url.as_deref() {
        writer.page_links.resolve_and_push(
          LinkRect {
            x_pt: image.x_pt,
            y_pt: image.y_pt,
            width_pt: image.width_pt,
            height_pt: image.height_pt,
          },
          image.alt_text.as_deref(),
          url,
          writer.internal_links,
          writer.options,
          writer.refs,
        )?;
      }
      Ok(())
    }
    super::paint::PaintItem::LinkArea(link) => writer.page_links.resolve_and_push(
      LinkRect {
        x_pt: link.x_pt,
        y_pt: link.y_pt,
        width_pt: link.width_pt,
        height_pt: link.height_pt,
      },
      None,
      &link.hyperlink_url,
      writer.internal_links,
      writer.options,
      writer.refs,
    ),
  }
}

fn is_uniform_scale_about_origin(transform: common::Transform) -> bool {
  transform.m11 == transform.m22 && is_scale_about_origin(transform)
}

fn is_scale_about_origin(transform: common::Transform) -> bool {
  transform.m11 > 0.0
    && transform.m22 > 0.0
    && transform.m12 == 0.0
    && transform.m21 == 0.0
    && transform.dx.0 == 0.0
    && transform.dy.0 == 0.0
}

// PDFium reads ActualText positions in the parent coordinates of the Form.
// Keep the enclosing picture and its text together, moving their full device
// transform to the Form matrix. Undo it at Do to preserve the painted result.
fn actual_text_form_frame(writer: &PreparedPageWriter<'_>) -> Option<(PdfTransform, PdfTransform)> {
  // A second encoding for an existing glyph also needs ActualText, even
  // when the output profile permits private-use characters in ToUnicode.
  if !writer.uses_actual_text
    || !matches!(
      writer.options.office_fixed_output_kind(),
      Some(crate::PdfDocumentKind::Docx | crate::PdfDocumentKind::Pptx)
    )
  {
    return None;
  }
  let matrix = writer.group_to_page.as_coeffs().map(|v| v as f32);
  let inverse = writer.group_to_page.inverse().as_coeffs().map(|v| v as f32);
  matrix
    .into_iter()
    .chain(inverse)
    .all(f32::is_finite)
    .then_some((matrix, inverse))
}

fn write_prepared_group_form(
  content: &mut Content,
  items: &[super::paint::PaintItem<'_>],
  writer: &mut PreparedPageWriter<'_>,
  opaque: bool,
  recording: Option<(MetafileTransform, f32)>,
) -> Result<()> {
  // A captured worksheet range uses a child scale to set its Form
  // coordinates. Keep that scale in the Form matrix so tiling patterns and text
  // objects both inherit it. A scale in the content stream moves the paths
  // but leaves the Form's pattern matrices in the previous coordinates.
  let (items, local_frame) = match items {
    [
      super::paint::PaintItem::Group {
        recording: None,
        mask: None,
        clip: Some(common::GroupClip::Rect(clip)),
        transform: Some(transform),
        blend_mode: common::BlendMode::Normal,
        opacity,
        flatten_identity: true,
        items,
      },
    ] if writer.engine_kind == common::LayoutEngineKind::Xlsx
      && *opacity == 1.0
      && is_scale_about_origin(*transform) =>
    {
      (items.as_slice(), Some((*transform, *clip)))
    }
    _ => (items, None),
  };
  let group_bounds = local_frame.map_or(Ok(writer.group_bounds), |(transform, _)| {
    group_local_bounds(writer.group_bounds, transform)
  })?;
  let (name, id) = writer.forms.allocate(writer.refs)?;
  let mut resources = PageResources::for_form(group_bounds, writer.options);
  let mut group_content = Content::with_settings(Settings { pretty: false });
  group_content.save_state();
  if let Some((form, height)) = &recording {
    if let Some([x, y, w, h]) = form.outer_clip {
      group_content.rect(x, y, w, h).clip_even_odd().end_path();
    }
    group_content.transform([1., 0., 0., -1., 0., *height]);
  }
  if let Some((transform, clip)) = local_frame {
    resources.local_pattern_origin = true;
    group_content
      .rect(
        clip.origin.x.0 / transform.m11,
        clip.origin.y.0 / transform.m22,
        clip.size.width.0 / transform.m11,
        clip.size.height.0 / transform.m22,
      )
      .clip_nonzero()
      .end_path();
  }
  let annotation_start = writer.page_links.len();
  let actual_text_frame = {
    let mut group_writer = writer.for_form(&mut resources, group_bounds);
    for item in items {
      write_prepared_item(&mut group_content, item, &mut group_writer)?;
    }
    if recording.is_some() {
      None
    } else {
      actual_text_form_frame(&group_writer)
    }
  };
  group_content.restore_state();
  let matrix = if let Some((form, _)) = &recording {
    Some([form.scale[0], 0., 0., form.scale[1], 0., 0.])
  } else if let Some((transform, _)) = local_frame {
    writer
      .page_links
      .transform_since(annotation_start, transform)?;
    Some([transform.m11, 0.0, 0.0, transform.m22, 0.0, 0.0])
  } else {
    actual_text_frame.map(|(matrix, _)| matrix)
  };
  writer.forms.register(DirectForm {
    id,
    bounds: recording.as_ref().map_or(group_bounds, |(form, _)| {
      [0., 0., form.size_pt[0], form.size_pt[1]]
    }),
    matrix,
    content: group_content.finish().into_vec(),
    resources,
    compress: writer.options.compress_content_streams,
    isolated: (local_frame.is_none() && recording.is_none()) || !opaque,
  });
  // Keep DrawImagePoints in a parent Form. Flattening its matrix into
  // the page changes the product order when a PDF reader maps the WMF's
  // fine recording grid to device pixels.
  let (name, id) = if let Some(outer) = recording
    .and_then(|(form, _)| form.enclosing)
    .filter(|outer| outer.single)
  {
    let [w, h] = outer.size_pt.map(emf::pdf);
    let bounds = [0., 0., w, h];
    let mut resources = PageResources::for_form(bounds, writer.options);
    resources.register_x_object(&name, id);
    let mut parent = Content::with_settings(Settings { pretty: false });
    let matrix = emf::placement(outer.child_edges, outer.size_pt[1])
      .ok_or_else(|| PdfError::Image("invalid child metafile placement".to_owned()))?;
    parent.transform(matrix).x_object(Name(&name));
    let (parent_name, parent_id) = writer.forms.allocate(writer.refs)?;
    let [sx, sy] = outer.scale.map(emf::pdf);
    writer.forms.register(DirectForm {
      id: parent_id,
      bounds,
      matrix: Some([sx, 0., 0., sy, 0., 0.]),
      content: parent.finish().into_vec(),
      resources,
      compress: writer.options.compress_content_streams,
      isolated: false,
    });
    (parent_name, parent_id)
  } else {
    (name, id)
  };
  writer.resources.register_x_object(&name, id);
  if let Some((_, inverse)) = actual_text_frame {
    content.save_state().transform(inverse);
  }
  content.x_object(Name(&name));
  if actual_text_frame.is_some() {
    content.restore_state();
  }
  Ok(())
}

struct MetafileTransform {
  outer_clip: Option<[f32; 4]>,
  enclosing: Option<super::metafile::EnclosingEmf>,
  size_pt: [f32; 2],
  scale: [f32; 2],
  placement: [f32; 6],
}

fn write_metafile_form(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  form: MetafileTransform,
  writer: &mut PreparedPageWriter<'_>,
  draw: impl FnOnce(&mut Content, &mut PreparedPageWriter<'_>) -> Result<()>,
) -> Result<()> {
  let [w, h] = form.size_pt;
  let [sx, sy] = form.scale;
  let bounds = [0., 0., w, h];
  let mut resources = PageResources::for_form(bounds, writer.options);
  let mut stream = Content::with_settings(Settings { pretty: false });
  let (name, id) = writer.forms.allocate(writer.refs)?;
  // Placement and form normalization are distinct rounded transforms.
  draw(&mut stream, &mut writer.for_form(&mut resources, bounds))?;
  writer.forms.register(DirectForm {
    id,
    bounds,
    matrix: Some([sx, 0., 0., sy, 0., 0.]),
    content: stream.finish().into_vec(),
    resources,
    compress: writer.options.compress_content_streams,
    isolated: false,
  });
  writer.resources.register_x_object(&name, id);
  content.save_state();
  if !image.clip_path.is_empty() {
    append_path_commands(content, image.clip_path);
    content.clip_even_odd().end_path();
  }
  content
    .rect(image.x_pt, image.y_pt, image.width_pt, image.height_pt)
    .clip_nonzero()
    .end_path()
    // Enter page space before translating to the bottom edge. Computing
    // page height minus the translation can lose a pattern phase bit.
    .transform([1., 0., 0., -1., 0., writer.page_height_pt])
    .transform(form.placement)
    .x_object(Name(&name))
    .restore_state();
  Ok(())
}

fn write_emf_picture(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  drawing: &emfsdk_render::MetafileVectorDrawing,
  form: &super::metafile::EmfDrawingForm,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  let Some(transform) = form.transform(writer.page_height_pt) else {
    return write_metafile_vector_drawing(content, image, drawing, writer);
  };
  write_metafile_form(content, image, transform, writer, |stream, writer| {
    emf::paint(stream, image, drawing, form, writer)
  })
}

fn write_prepared_image(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  if let Some(layer) = &image.metafile_drawing {
    if let Some(super::metafile::DrawingForm::EmfPicture(form)) = &layer.form {
      return write_emf_picture(content, image, &layer.drawing, form, writer);
    }
    if let Some(DrawingForm::Group(Recording::Emf(form))) = &layer.form {
      content
        .save_state()
        .transform([1., 0., 0., -1., 0., form.frame.size_pt()[1]]);
      emf::paint(content, image, &layer.drawing, form, writer)?;
      content.restore_state();
      return Ok(());
    }
    if let Some(form) = layer.control() {
      if let Some(color) = image.metafile_background_color {
        write_metafile_host_background(content, image, color)?;
      }
      let transform = MetafileTransform {
        enclosing: None,
        outer_clip: None,
        size_pt: form.size_pt,
        scale: form.scale,
        placement: form.placement(image, writer.page_height_pt),
      };
      return write_metafile_form(content, image, transform, writer, |stream, writer| {
        stream
          .save_state()
          .transform([1., 0., 0., -1., 0., form.size_pt[1]]);
        write_metafile_vector_drawing(stream, image, &layer.drawing, writer)?;
        stream.restore_state();
        Ok(())
      });
    }
    return write_metafile_vector_drawing(content, image, &layer.drawing, writer);
  }
  if let Some(bitmap) = &image.font_bitmap {
    use super::paint::FontBitmap;
    match bitmap {
      FontBitmap::Page(bitmap) => {
        return write_registered_raster_image(
          content,
          image,
          writer,
          bitmap.clone(),
          image.width_pt,
          image.height_pt,
        );
      }
      FontBitmap::Emf {
        bitmap,
        form_height_pt,
        upward,
        clip,
      } => {
        // A recorded bitmap face keeps the same top-down source as the
        // text. Turn the printer surface only for an upward vector face.
        let registered = writer
          .images
          .register(bitmap.clone(), || writer.refs.alloc())?;
        writer
          .resources
          .register_image(&registered.name, registered.id);
        content
          .save_state()
          .transform([1., 0., 0., -1., 0., *form_height_pt]);
        if let Some(rect) = clip {
          let [x, y, w, h] = rect.map(emf::pdf);
          content.rect(x, y, w, h).clip_even_odd().end_path();
        }
        let bottom = form_height_pt - (image.y_pt + image.height_pt);
        let matrix = if *upward {
          [
            0.,
            image.height_pt,
            -image.width_pt,
            0.,
            image.x_pt + image.width_pt,
            bottom,
          ]
        } else {
          [image.width_pt, 0., 0., image.height_pt, image.x_pt, bottom]
        };
        content
          .transform(matrix.map(emf::pdf))
          .x_object(Name(&registered.name))
          .restore_state();
        return Ok(());
      }
    }
  }
  ensure_image_supported(image)?;
  if image.data.is_empty() {
    return write_missing_image_placeholder(content, image, writer);
  }
  if is_office_math_svg(image) {
    return write_prepared_office_math_svg(content, image, writer);
  }
  if is_svg_image(image) {
    return write_prepared_svg(content, image, writer);
  }
  if super::metafile::is_metafile_image(image) {
    return write_prepared_metafile(content, image, writer);
  }

  let chart_image;
  let image = if writer.options.is_word_fixed_output()
    && image.content_type.as_deref() == Some(super::image::WORD_CHART_3D_BITMAP_CONTENT_TYPE)
  {
    let [x_pt, y_pt, width_pt, height_pt] = ooxmlsdk_layout::units::office_image_matrix_bounds(
      writer.page_height_pt,
      image.x_pt,
      writer.page_height_pt - image.y_pt - image.height_pt,
      image.width_pt,
      image.height_pt,
    );
    chart_image = super::paint::ImageItem {
      x_pt,
      y_pt,
      width_pt,
      height_pt,
      ..image.clone()
    };
    &chart_image
  } else {
    image
  };
  write_prepared_raster_image(
    content,
    image,
    writer,
    None,
    image.width_pt,
    image.height_pt,
  )
}

fn write_missing_image_placeholder(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  if image.width_pt <= f32::EPSILON || image.height_pt <= f32::EPSILON {
    return Ok(());
  }

  // Word paints an opaque placeholder canvas before its frame and icon. A
  // missing picture must therefore cover earlier page/shape backgrounds too.
  content
    .save_state()
    .set_fill_rgb(1.0, 1.0, 1.0)
    .rect(image.x_pt, image.y_pt, image.width_pt, image.height_pt)
    .fill_nonzero()
    .restore_state();

  let legacy = image.is_missing_doc_picture();
  let stroke = if legacy { 0.72 } else { 0.14 };
  let inset = if legacy { stroke / 2.0 } else { 0.06 };
  let frame_width = (image.width_pt - 2.0 * inset).max(0.0);
  let frame_height = (image.height_pt - 2.0 * inset).max(0.0);
  if frame_width > f32::EPSILON && frame_height > f32::EPSILON {
    content
      .save_state()
      .set_stroke_rgb(0.0, 0.0, 0.0)
      .set_line_width(stroke)
      .set_line_cap(LineCapStyle::ButtCap)
      .set_line_join(LineJoinStyle::MiterJoin)
      .set_dash_pattern(std::iter::empty(), 0.0);
    let (left, top) = (image.x_pt + inset, image.y_pt + inset);
    if legacy {
      content.rect(left, top, frame_width, frame_height).stroke();
    } else {
      // Office paints independent butt-capped sides on the 600 dpi grid.
      let (right, bottom) = (
        image.x_pt + image.width_pt - inset,
        image.y_pt + image.height_pt - inset,
      );
      let (left, top, right, bottom) =
        if image.content_type.as_deref() == Some(common::MISSING_EMBEDDED_PICTURE_CONTENT_TYPE) {
          // The native box is stroked in bottom-up page coordinates.
          let h = writer.page_height_pt;
          content.transform([1., 0., 0., -1., 0., h]);
          // Word clips an inline picture to the top of its line. The
          // 0.14 pt stroke extends past its 0.06 pt inset. The line's
          // descent leaves the lower edge of the frame unconstrained.
          if writer.options.is_word_fixed_output()
            && matches!(
              image.metafile_fixed_output_profile,
              common::MetafileFixedOutputProfile::Default
                | common::MetafileFixedOutputProfile::WordVmlEmfPicture
                | common::MetafileFixedOutputProfile::WordInlineVmlPicture
                | common::MetafileFixedOutputProfile::WordInlineEmfObject
                | common::MetafileFixedOutputProfile::WordInlineWmfObject
            )
          {
            content
              .rect(0., 0., writer.page_width_pt, emf::pdf(h - image.y_pt))
              .clip_even_odd()
              .end_path();
          }
          (
            emf::pdf(left),
            emf::pdf(h - top),
            emf::pdf(right),
            emf::pdf(h - bottom),
          )
        } else {
          (left, top, right, bottom)
        };
      for (x, y, u, v) in [
        (left, top, right, top),
        (left, top, left, bottom),
        (left, bottom, right, bottom),
        (right, bottom, right, top),
      ] {
        content.move_to(x, y).line_to(u, v).stroke();
      }
    }
    content.restore_state();
  }

  let (icon, inset, width, height) = if legacy {
    // DOC clips the source icon in the 96 dpi frame, leaving a one-pixel
    // border on each side. Both output qualities place it on a 100 dpi grid.
    let w = ((image.width_pt / 0.75).round() as u32)
      .saturating_sub(2)
      .min(14);
    let h = ((image.height_pt / 0.75).round() as u32)
      .saturating_sub(2)
      .min(16);
    if w == 0 || h == 0 {
      return Ok(());
    }
    (
      doc_missing_image_icon(w, h),
      5.04,
      w as f32 * 0.72,
      h as f32 * 0.72,
    )
  } else if image.content_type.as_deref() == Some(common::MISSING_EMBEDDED_PICTURE_CONTENT_TYPE) {
    let Some((icon, width, height)) =
      embedded_picture_icon(image.width_pt, image.height_pt, writer.options.optimize_for)
    else {
      return Ok(());
    };
    (icon, 0.84, width, height)
  } else {
    // DrawingML varies only the sample plane with export quality.
    (
      missing_image_icon(writer.options.optimize_for),
      0.84,
      1.68,
      1.92,
    )
  };
  let icon = writer.images.register(icon, || writer.refs.alloc())?;
  writer.resources.register_image(&icon.name, icon.id);
  content
    .save_state()
    .transform([
      width,
      0.0,
      0.0,
      -height,
      image.x_pt + inset,
      image.y_pt + inset + height,
    ])
    .x_object(Name(&icon.name))
    .restore_state();
  Ok(())
}

fn doc_missing_image_icon(width: u32, height: u32) -> PreparedRasterImage {
  let mut pixels = Vec::with_capacity((width * height * 3) as usize);
  for y in 0..height {
    for x in 0..width {
      let color = match (x, y) {
        (_, 15) | (13, 1..) => [0; 3],
        (0, _) | (_, 0) => [128; 3],
        (12, _) | (_, 14) => [192; 3],
        (4..=9, 5..=9) if matches!(x + y, 13 | 14) || x + 1 == y || x == y => [255, 0, 0],
        _ => [255; 3],
      };
      pixels.extend_from_slice(&color);
    }
  }
  sampled_icon(width, height, pixels)
}

// The unavailable-image resource is a 14 by 16 dot image on a 600 dpi
// canvas. Small shapes crop the top-left samples before downsampling.
fn embedded_picture_icon(
  w: f32,
  h: f32,
  optimize_for: PdfOptimizeFor,
) -> Option<(PreparedRasterImage, f32, f32)> {
  use ooxmlsdk_layout::units;
  const DOT: f32 = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let extent = |size: f32, limit: f32| (size / DOT - 14.).round().clamp(0., limit);
  let x = extent(w, 14.);
  let y = extent(h, 16.);
  if x == 0. || y == 0. {
    return None;
  }
  if x == 14. && y == 16. {
    return Some((missing_image_icon(optimize_for), 1.68, 1.92));
  }
  let screen = optimize_for == PdfOptimizeFor::Screen;
  let (iw, ih, rgb) = common::office_missing_picture_icon_samples(screen);
  let dpi = if screen {
    units::CSS_PIXELS_PER_INCH
  } else {
    units::OFFICE_FIXED_OUTPUT_RASTER_DPI
  };
  let samples =
    |n: f32, limit: u32| ((n * dpi / units::OFFICE_FIXED_OUTPUT_DPI) as u32).clamp(1, limit);
  let width = samples(x, iw);
  let height = samples(y, ih);
  let pixels = rgb
    .chunks_exact(iw as usize * 3)
    .take(height as usize)
    .flat_map(|row| row[..width as usize * 3].iter().copied())
    .collect();
  Some((sampled_icon(width, height, pixels), x * DOT, y * DOT))
}

fn missing_image_icon(optimize_for: PdfOptimizeFor) -> PreparedRasterImage {
  static PRINT: OnceLock<PreparedRasterImage> = OnceLock::new();
  static SCREEN: OnceLock<PreparedRasterImage> = OnceLock::new();
  let screen = optimize_for == PdfOptimizeFor::Screen;
  let cache = if screen { &SCREEN } else { &PRINT };
  cache
    .get_or_init(|| {
      let (width, height, pixels) =
        ooxmlsdk_layout::common::office_missing_picture_icon_samples(screen);
      sampled_icon(width, height, pixels.to_vec())
    })
    .clone()
}

fn sampled_icon(width: u32, height: u32, pixels: Vec<u8>) -> PreparedRasterImage {
  PreparedRasterImage::new(DirectRasterImage {
    width,
    height,
    color_space: DirectRasterColorSpace::Rgb,
    bits_per_component: 8,
    encoding: DirectRasterEncoding::Sampled {
      pixels: Arc::new(PdfRasterPixels {
        width,
        height,
        rgb: pixels,
        alpha: None,
        icc_profile: None,
      }),
    },
    interpolate: false,
    soft_mask_interpolate: false,
    matte: None,
  })
}

fn is_office_math_svg(image: &super::paint::ImageItem<'_>) -> bool {
  image.content_type.as_deref().is_some_and(|content_type| {
    content_type.eq_ignore_ascii_case("application/vnd.ooxmlsdk.office-math+xml")
  })
}

fn is_svg_image(image: &super::paint::ImageItem<'_>) -> bool {
  image
    .content_type
    .as_deref()
    .is_some_and(|content_type| content_type.eq_ignore_ascii_case("image/svg+xml"))
    || has_svg_document_root(&image.data)
}

fn has_svg_document_root(data: &[u8]) -> bool {
  use quick_xml::events::Event;
  use quick_xml::name::ResolveResult;

  // Image parts can carry an unknown content type. Recognize the XML root,
  // including a declaration, comments, BOM or namespace prefix before it;
  // text inside another XML document is not an SVG image.
  let mut reader = quick_xml::NsReader::from_reader(data);
  loop {
    match reader.read_resolved_event() {
      Ok((namespace, Event::Start(root) | Event::Empty(root))) => {
        return root.local_name().as_ref() == b"svg"
          && matches!(namespace, ResolveResult::Bound(uri)
            if uri.as_ref() == b"http://www.w3.org/2000/svg");
      }
      Ok((_, Event::Decl(_) | Event::Comment(_) | Event::PI(_) | Event::DocType(_))) => {}
      Ok((_, Event::Text(text))) if text.iter().all(u8::is_ascii_whitespace) => {}
      _ => return false,
    }
  }
}

fn write_prepared_svg(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  let scene = writer.image_policy.svg(&image.data)?;
  if !scene.directly_writable(writer.options) {
    let prepared = writer.image_policy.rasterized_svg(
      &image.data,
      &scene,
      writer.options,
      image.width_pt,
      image.height_pt,
    )?;
    return write_registered_raster_image(
      content,
      image,
      writer,
      prepared,
      image.width_pt,
      image.height_pt,
    );
  }

  let tree = scene.tree();
  let tree_width = tree.size().width();
  let tree_height = tree.size().height();
  // Word records vector artwork in a metafile frame. Its bitmap fallback
  // above instead fills the unmodified picture bounds.
  let [x, y, width, height] = if writer.options.is_word_fixed_output() {
    common::wordprocessing_device::svg_picture_frame(
      [writer.page_width_pt, writer.page_height_pt],
      [tree_width, tree_height],
    )
  } else {
    None
  }
  .unwrap_or([0.0, 0.0, 1.0, 1.0]);
  let resources = &mut *writer.resources;
  let refs = &mut *writer.refs;
  write_transformed_image_content(
    content,
    image,
    image.width_pt,
    image.height_pt,
    image.crop,
    |content, draw_width, draw_height, local_transform| {
      if local_transform != IDENTITY_TRANSFORM {
        content.transform(local_transform);
      }
      content
        .transform([
          width * draw_width / tree_width,
          0.0,
          0.0,
          height * draw_height / tree_height,
          x * draw_width,
          y * draw_height,
        ])
        .rect(0.0, 0.0, tree_width, tree_height)
        .clip_nonzero()
        .end_path();
      super::direct_svg::write_svg_scene(
        content,
        &scene,
        &mut super::direct_svg::SvgWriteContext {
          resources,
          refs,
          forms: writer.forms,
          options: writer.options,
        },
      )
    },
  )
}

fn write_prepared_office_math_svg(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  let scene = writer.image_policy.office_math_svg(&image.data)?;
  let tree = scene.tree();
  let tree_width = tree.size().width();
  let tree_height = tree.size().height();
  if !tree_width.is_finite() || !tree_height.is_finite() || tree_width <= 0.0 || tree_height <= 0.0
  {
    return Err(PdfError::Image(
      "OfficeMath SVG has an invalid intrinsic size".to_string(),
    ));
  }
  let resources = &mut *writer.resources;
  let fonts = &mut *writer.fonts;
  let refs = &mut *writer.refs;
  let requires_codepoint_mappings = writer.requires_codepoint_mappings;
  let requires_actual_text_for_private_use = writer.requires_actual_text_for_private_use;
  write_transformed_image_content(
    content,
    image,
    image.width_pt,
    image.height_pt,
    image.crop,
    |content, draw_width, draw_height, local_transform| {
      if local_transform != IDENTITY_TRANSFORM {
        content.transform(local_transform);
      }
      content
        .transform(scale(draw_width / tree_width, draw_height / tree_height))
        .rect(0.0, 0.0, tree_width, tree_height)
        .clip_nonzero()
        .end_path();
      super::direct_svg::write_office_math_scene(
        content,
        &scene,
        &mut super::direct_svg::OfficeMathWriteContext {
          resources,
          fonts,
          refs,
          requires_codepoint_mappings,
          requires_actual_text_for_private_use,
        },
      )
    },
  )
}

fn write_metafile_bitmap_picture(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  picture: &emfsdk_render::MetafileBitmapPicture,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  let Some(display_size) = expanded_image_display_size(image.width_pt, image.height_pt, image.crop)
  else {
    return Ok(());
  };
  let registered = register_metafile_bitmap(image, picture, display_size, None, writer)?;
  write_transformed_image_content(
    content,
    image,
    image.width_pt,
    image.height_pt,
    image.crop,
    |content, width, height, local_transform| {
      content
        .transform(local_transform)
        .rect(0.0, 0.0, width, height)
        .clip_nonzero()
        .end_path();
      paint_metafile_bitmap(content, picture, &registered, width, height);
      Ok(())
    },
  )
}

fn register_metafile_bitmap(
  image: &super::paint::ImageItem<'_>,
  picture: &emfsdk_render::MetafileBitmapPicture,
  display_size: (f32, f32),
  form: Option<&super::metafile::EmfDrawingForm>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<RegisteredImage> {
  let bitmap = &picture.bitmap;
  use common::MetafileFixedOutputProfile;
  let content_type = match (image.metafile_fixed_output_profile, bitmap.content_type) {
    // Excel keeps bitmap records in the saved OLE preview at their native sampling.
    (MetafileFixedOutputProfile::ExcelVmlOlePreview, "image/png") => {
      super::image::EXCEL_OLE_BITMAP_CONTENT_TYPE
    }
    // Excel Screen reuses the first sampled image. Print shares the
    // Office DIB samplers, including the original packed one-bit plane.
    (MetafileFixedOutputProfile::ExcelDrawingMlEmfPicture, "image/png") => {
      match (writer.options.optimize_for, &picture.samples) {
        (PdfOptimizeFor::Screen, _) => super::image::EXCEL_EMF_BITMAP_CONTENT_TYPE,
        (PdfOptimizeFor::Print, emfsdk_render::MetafileBitmapSamples::IndexedDib) => {
          super::image::EMF_INDEXED_DIB_CONTENT_TYPE
        }
        (PdfOptimizeFor::Print, _) => super::image::EMF_PRINT_BITMAP_CONTENT_TYPE,
      }
    }
    (_, "image/png" | "image/jpeg") => match picture.samples {
      emfsdk_render::MetafileBitmapSamples::PremultipliedBgra => {
        super::image::EMF_ALPHA_BLEND_CONTENT_TYPE
      }
      emfsdk_render::MetafileBitmapSamples::IndexedDib => {
        super::image::EMF_INDEXED_DIB_CONTENT_TYPE
      }
      emfsdk_render::MetafileBitmapSamples::MaskedDib => super::image::EMF_MASKED_DIB_CONTENT_TYPE,
      emfsdk_render::MetafileBitmapSamples::StretchDib => {
        super::image::EMF_PRINT_BITMAP_CONTENT_TYPE
      }
      emfsdk_render::MetafileBitmapSamples::Encoded
        if form.is_some_and(|f| f.emf_plus && f.frame.units_per_pixel().is_none()) =>
      {
        super::image::EMF_PRINT_BITMAP_CONTENT_TYPE
      }
      emfsdk_render::MetafileBitmapSamples::Window(_)
      | emfsdk_render::MetafileBitmapSamples::MaskedIndexed(_)
      | emfsdk_render::MetafileBitmapSamples::Encoded => bitmap.content_type,
    },
    (_, content_type) => content_type,
  };
  // Size transfers on the placed picture. The local Form can be
  // stretched differently on each axis, including in a worksheet.
  let mut extent = (
    display_size.0 * bitmap.width,
    display_size.1 * bitmap.height,
  );
  if let Some(form) = form
    && matches!(
      content_type,
      super::image::EMF_INDEXED_DIB_CONTENT_TYPE
        | super::image::EMF_MASKED_DIB_CONTENT_TYPE
        | super::image::EMF_PRINT_BITMAP_CONTENT_TYPE
        | super::image::EMF_ALPHA_BLEND_CONTENT_TYPE
        | super::image::EXCEL_EMF_BITMAP_CONTENT_TYPE
    )
  {
    extent = form.bitmap_extent(picture);
  }
  let data = writer.image_policy.retain_metafile_stream(&bitmap.data);
  let prepared = if let emfsdk_render::MetafileBitmapSamples::MaskedIndexed(alpha) =
    &picture.samples
  {
    super::image::PreparedRasterImage::masked_indexed(&data, alpha.clone(), writer.options, extent)?
  } else if let emfsdk_render::MetafileBitmapSamples::Window([x, y, w, h]) = picture.samples {
    let [sw, sh] = picture.source_size;
    let crop = common::ImageCrop {
      left: x as f32 / sw as f32,
      top: y as f32 / sh as f32,
      right: (sw - x - w) as f32 / sw as f32,
      bottom: (sh - y - h) as f32 / sh as f32,
    };
    writer.image_policy.cropped_picture_bitmap(
      &data,
      Some(bitmap.content_type),
      image.blip_compression_state,
      crop,
      writer.options,
      extent,
    )?
  } else {
    writer.image_policy.raster_direct(
      &data,
      Some(content_type),
      writer.options,
      None,
      extent,
      image.blip_compression_state,
    )?
  };
  let registered = writer.images.register(prepared, || writer.refs.alloc())?;
  writer
    .resources
    .register_image(&registered.name, registered.id);
  Ok(registered)
}

fn paint_metafile_bitmap(
  content: &mut Content,
  picture: &emfsdk_render::MetafileBitmapPicture,
  registered: &RegisteredImage,
  width: f32,
  height: f32,
) {
  let bitmap = &picture.bitmap;
  let [sx, sy] = picture.sample_fraction();
  let draw_width = width * bitmap.width * sx;
  let draw_height = height * bitmap.height * sy;
  content
    .transform([
      if bitmap.flip_horizontal {
        -draw_width
      } else {
        draw_width
      },
      0.0,
      0.0,
      if bitmap.flip_vertical {
        draw_height
      } else {
        -draw_height
      },
      width * bitmap.x
        + if bitmap.flip_horizontal {
          draw_width
        } else {
          0.0
        },
      height * bitmap.y
        + if bitmap.flip_vertical {
          0.0
        } else {
          draw_height
        },
    ])
    .x_object(Name(&registered.name));
}

fn write_prepared_metafile(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  let floating_frame = super::metafile::floating_vml_raster_frame(image, writer.options);
  // A floating Word form and its backdrop share the half-dot origin.
  // Only raster playback intersects the frame with the integer header.
  let floating_host = floating_frame.map(|_| {
    let mut host = image.clone();
    let half_dot = ooxmlsdk_layout::units::POINTS_PER_INCH
      / ooxmlsdk_layout::units::OFFICE_FIXED_OUTPUT_DPI
      / 2.0;
    host.x_pt += half_dot;
    host.y_pt += half_dot;
    host
  });
  if let Some(color) = image.metafile_background_color {
    write_metafile_host_background(content, floating_host.as_ref().unwrap_or(image), color)?;
  }

  let raster_options = super::metafile::raster_options_for_image(image, writer.options);
  let render_options = raster_options.replay;
  if writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Pptx)
    && image.metafile_fixed_output_profile
      == common::MetafileFixedOutputProfile::PowerPointDrawingMlOlePreview
    && let Some(mut picture) =
      emfsdk_render::extract_powerpoint_gray_wmf_bitmap_picture(&image.data, render_options)
  {
    picture.bitmap.content_type = super::image::POWERPOINT_GRAY_METAFILE_DIB_CONTENT_TYPE;
    return write_metafile_bitmap_picture(content, image, &picture, writer);
  }
  let word_fixed_output = writer.options.is_word_fixed_output();
  let word_wmf =
    word_fixed_output && emfsdk::detect_format(&image.data) == Some(emfsdk::Format::Wmf);
  let excel_wmf = writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Xlsx)
    && image.metafile_fixed_output_profile == common::MetafileFixedOutputProfile::ExcelWmfPicture;
  let powerpoint = writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Pptx);
  let powerpoint_wmf = powerpoint
    && image.metafile_fixed_output_profile
      == common::MetafileFixedOutputProfile::PowerPointWmfPicture;
  let powerpoint_ole = powerpoint
    && image.metafile_fixed_output_profile
      == common::MetafileFixedOutputProfile::PowerPointOlePreview;
  if (powerpoint_wmf || powerpoint_ole)
    && let Some(mut picture) =
      emfsdk_render::extract_powerpoint_wmf_bitmap_picture(&image.data, render_options)
  {
    // OLE previews use the ordinary picture policy on the DIB's own
    // destination, including indexed storage and per-axis reduction.
    if powerpoint_wmf {
      picture.bitmap.content_type = super::image::POWERPOINT_METAFILE_DIB_CONTENT_TYPE;
    }
    return write_metafile_bitmap_picture(content, image, &picture, writer);
  }
  let mut vector_options = render_options;
  vector_options.office.powerpoint_clips = powerpoint;
  // A DIB embedded in a Form is a source image. The smaller raster
  // fallback canvas budget applies only when painting the whole picture.
  if powerpoint || word_fixed_output {
    vector_options.max_pixels = Some(super::metafile::MAX_METAFILE_PIXELS);
  }
  if powerpoint_wmf || excel_wmf {
    // The vector playback keeps the fractional placeable frame in the
    // reference viewport. Raster playback resolves its own sample grid.
    vector_options.wmf.conversion_profile = Some(emfsdk_render::WmfConversionProfile {
      initial_system_font: None,
      ..super::metafile::OFFICE_REFERENCE_WMF_CONVERSION
    });
  }
  // All WMF layers share the VML printer rectangle, including partial DIBs.
  let vector_image = word_wmf
    .then(|| super::metafile::fixed_output_paint_image(image, writer.options))
    .flatten();
  let vector_image = vector_image.as_ref().unwrap_or(image);
  let emf_picture = if (powerpoint || word_fixed_output) && emfsdk::emf::looks_like_emf(&image.data)
  {
    // Word and PowerPoint leave the picture empty when the record stream
    // cannot be framed. Never play a prefix. A framed but unsupported
    // drawing still needs the ordinary fallback and its error reporting.
    let Ok(source) = emfsdk_render::EmfPicture::from_bytes(&image.data) else {
      return Ok(());
    };
    Some(source)
  } else {
    None
  };
  // A complete DrawingML EMF recording puts vector and bitmap layers on
  // the same form. A separate cropped DIB is still available as a fallback.
  if image.metafile_fixed_output_profile == common::MetafileFixedOutputProfile::Default
    && let Some(source) = emf_picture
    && let Some(drawing) = super::metafile::EmfDrawingForm::drawing(source, vector_options)
  {
    if drawing.operations.is_empty() {
      return Ok(());
    }
    if let Some(form) = super::metafile::EmfDrawingForm::new(image, source, word_fixed_output) {
      return write_emf_picture(content, image, &drawing, &form, writer);
    }
    return write_metafile_vector_drawing(content, vector_image, &drawing, writer);
  }
  let bitmap_picture = match writer.options.office_fixed_output_kind() {
    Some(crate::PdfDocumentKind::Docx) => {
      ooxmlsdk_layout::render::emf_wmf::extract_metafile_bitmap_picture_with_options(
        &image.data,
        render_options,
      )
    }
    Some(crate::PdfDocumentKind::Pptx) => {
      emf_picture.and_then(|picture| picture.powerpoint_bitmap(render_options))
    }
    _ => None,
  };
  if let Some(picture) = bitmap_picture {
    return write_metafile_bitmap_picture(content, vector_image, &picture, writer);
  }
  if word_fixed_output
    && !word_wmf
    && let Some(picture) = super::metafile::inline_emf_bitmap(image, render_options)
  {
    let mut host = image.clone();
    super::metafile::realize_inline_vml_printer_frame(&mut host);
    return write_metafile_bitmap_picture(content, &host, &picture, writer);
  }
  let picture_layers = if word_wmf {
    emfsdk_render::extract_word_wmf_picture_layers(
      &image.data,
      emfsdk_render::RenderOptions {
        office: emfsdk_render::OfficePlayback {
          word_vector_pens: true,
          ..render_options.office
        },
        ..render_options
      },
    )
  } else if floating_host.is_some() {
    emfsdk_render::extract_word_emf_picture_layers(&image.data, render_options)
  } else if writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Xlsx)
    && image.metafile_fixed_output_profile.is_excel_vml_picture()
  {
    emfsdk_render::extract_classic_emf_picture_layers(&image.data, render_options)
  } else {
    Ok(None)
  };
  if let Ok(Some(layers)) = picture_layers {
    let vector_image = floating_host.as_ref().unwrap_or(vector_image);
    for layer in layers {
      match layer {
        emfsdk_render::MetafilePictureLayer::Drawing(drawing) => {
          write_metafile_vector_drawing(content, vector_image, &drawing, writer)?
        }
        emfsdk_render::MetafilePictureLayer::Bitmap(picture) => {
          write_metafile_bitmap_picture(content, vector_image, &picture, writer)?
        }
      }
    }
    return Ok(());
  }
  let vector_drawing = if powerpoint_wmf {
    emfsdk_render::extract_powerpoint_wmf_picture_drawing(&image.data, vector_options)
  } else if image.metafile_fixed_output_profile.is_word_emf_picture() || word_wmf || excel_wmf {
    emfsdk_render::extract_metafile_vector_drawing_with_options(
      &image.data,
      image.content_type.as_deref(),
      emfsdk_render::RenderOptions {
        office: emfsdk_render::OfficePlayback {
          word_vector_pens: true,
          // Word keeps the GDI+ frame for a DrawingML blip. Its binary
          // presentation uses a local form, even with the same WMF records.
          picture_frame: excel_wmf
            || (word_wmf
              && image.blip_compression_state != common::BlipCompressionState::NotApplicable),
          ..vector_options.office
        },
        ..vector_options
      },
    )
  } else {
    Ok(None)
  };
  if let Ok(Some(drawing)) = vector_drawing {
    return write_metafile_vector_drawing(content, vector_image, &drawing, writer);
  }
  if word_wmf
    && !image.metafile_semantic_text_includes_raster_backdrop
    && let Ok(Some(prefix)) =
      ooxmlsdk_layout::render::emf_wmf::extract_metafile_vector_prefix_with_options(
        &image.data,
        image.content_type.as_deref(),
        ooxmlsdk_layout::render::emf_wmf::RenderOptions {
          office: emfsdk_render::OfficePlayback {
            word_vector_pens: true,
            ..render_options.office
          },
          ..render_options
        },
      )
  {
    write_metafile_vector_drawing(content, vector_image, &prefix.drawing, writer)?;
    let mut tail = vector_image.clone();
    let data = writer
      .image_policy
      .retain_metafile_stream(&prefix.residual_metafile);
    tail.data = Cow::Borrowed(&data);
    let (paint_width, paint_height) =
      super::metafile::native_paint_size(&tail).unwrap_or((tail.width_pt, tail.height_pt));
    return write_prepared_raster_image(
      content,
      &tail,
      writer,
      Some(super::image::MetafileRasterOptions {
        replay: ooxmlsdk_layout::render::emf_wmf::RenderOptions {
          transparent_background: true,
          ..render_options
        },
        ..raster_options
      }),
      paint_width,
      paint_height,
    );
  }
  let fills = match emf_picture {
    Some(picture) => picture.fill_operations(vector_options),
    None => emfsdk_render::extract_metafile_fill_operations(
      &image.data,
      image.content_type.as_deref(),
      vector_options,
    ),
  };
  if let Ok(Some(fills)) = fills {
    return write_metafile_vector_fills(content, vector_image, &fills);
  }

  let painted_image = floating_frame
    .map(|[x, y, width, height]| {
      let mut painted = image.clone();
      painted.x_pt = x;
      painted.y_pt = y;
      painted.width_pt = width;
      painted.height_pt = height;
      painted.metafile_native_size = false;
      painted
    })
    .or_else(|| super::metafile::inline_raster_paint_image(image, writer.options));
  let image = painted_image.as_ref().unwrap_or(image);
  let (paint_width_pt, paint_height_pt) =
    super::metafile::native_paint_size(image).unwrap_or((image.width_pt, image.height_pt));
  if matches!(
    writer.options.images.optimization_policy,
    PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(crate::PdfDocumentKind::Docx)
  ) && let Some(bitmap) =
    ooxmlsdk_layout::render::emf_wmf::extract_metafile_full_bitmap_with_options(
      &image.data,
      render_options,
    )
  {
    // Word retains the source DIB as an ordinary picture. A generated GDI
    // surface would resample it and force the lossless preview codec, losing
    // both its original dimensions and the host's photographic JPEG profile.
    let mut source = image.clone();
    let data = writer.image_policy.retain_metafile_stream(&bitmap.data);
    source.data = Cow::Borrowed(&data);
    source.content_type = Some(Cow::Borrowed(bitmap.content_type));
    return write_prepared_raster_image(
      content,
      &source,
      writer,
      None,
      paint_width_pt,
      paint_height_pt,
    );
  }
  write_prepared_raster_image(
    content,
    image,
    writer,
    Some(raster_options),
    paint_width_pt,
    paint_height_pt,
  )
}

fn write_prepared_raster_image(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
  metafile_render_options: Option<super::image::MetafileRasterOptions>,
  paint_width_pt: f32,
  paint_height_pt: f32,
) -> Result<()> {
  if paint_width_pt <= f32::EPSILON || paint_height_pt <= f32::EPSILON {
    return Ok(());
  }

  let mut cropped;
  let image = if metafile_render_options.is_some_and(|opts| opts.crop.is_some()) {
    cropped = image.clone();
    cropped.crop = super::paint::ImageCrop::default();
    &cropped
  } else {
    image
  };
  let materialized_outsets = image.materialized_crop_outsets(writer.options);
  let Some((display_width_pt, display_height_pt)) = expanded_image_display_size(
    paint_width_pt,
    paint_height_pt,
    materialized_outsets.unwrap_or(image.crop),
  ) else {
    return Ok(());
  };

  let display_size = if metafile_render_options.is_none()
    && writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Pptx)
  {
    writer
      .image_policy
      .powerpoint_picture_display_size(image, (display_width_pt, display_height_pt))
  } else if metafile_render_options.is_none()
    && writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Docx)
  {
    placed_raster_size((display_width_pt, display_height_pt), writer.group_to_page)
  } else {
    (display_width_pt, display_height_pt)
  };
  if let Some(outsets) = materialized_outsets {
    let prepared = writer.image_policy.cropped_picture_bitmap(
      &image.data,
      image.content_type.as_deref(),
      image.blip_compression_state,
      image.crop,
      writer.options,
      display_size,
    )?;
    let mut cropped = image.clone();
    cropped.crop = outsets;
    return write_registered_raster_image(
      content,
      &cropped,
      writer,
      prepared,
      paint_width_pt,
      paint_height_pt,
    );
  }
  let prepared = writer.image_policy.raster_direct(
    &image.data,
    image.content_type.as_deref(),
    writer.options,
    metafile_render_options,
    display_size,
    image.blip_compression_state,
  )?;
  // A control whose paths, DIB and caption have all been lifted leaves
  // a transparent replay surface. Write a residual only if it paints.
  if image.metafile_semantic_text_includes_raster_backdrop
    && prepared
      .direct()
      .alpha()
      .is_some_and(|alpha| alpha.iter().all(|&a| a == 0))
  {
    return Ok(());
  }
  if metafile_render_options.is_some()
    && writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Pptx)
    && image.metafile_fixed_output_profile.is_powerpoint_picture()
    && !image.metafile_semantic_text_includes_raster_backdrop
    && emfsdk::wmf::looks_like_wmf(&image.data)
    && image.crop == super::paint::ImageCrop::default()
    && image.rotation_deg == 0.0
  {
    let [x, y, width, height] = ooxmlsdk_layout::units::powerpoint_raster_image_bounds(
      writer.page_height_pt,
      [f64::from(image.x_pt), f64::from(image.y_pt)],
      [f64::from(paint_width_pt), f64::from(paint_height_pt)],
      [prepared.direct().width, prepared.direct().height],
    );
    let mut image = image.clone();
    image.x_pt = x;
    image.y_pt = y;
    return write_registered_raster_image(content, &image, writer, prepared, width, height);
  }
  write_registered_raster_image(
    content,
    image,
    writer,
    prepared,
    paint_width_pt,
    paint_height_pt,
  )
}

fn expanded_image_display_size(
  width_pt: f32,
  height_pt: f32,
  crop: super::paint::ImageCrop,
) -> Option<(f32, f32)> {
  let visible_width = 1.0 - crop.left - crop.right;
  let visible_height = 1.0 - crop.top - crop.bottom;
  if visible_width <= f32::EPSILON || visible_height <= f32::EPSILON {
    return None;
  }
  let display_width = width_pt / visible_width;
  let display_height = height_pt / visible_height;
  (display_width.is_finite() && display_height.is_finite())
    .then_some((display_width, display_height))
}

fn write_registered_raster_image(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
  prepared: PreparedRasterImage,
  paint_width_pt: f32,
  paint_height_pt: f32,
) -> Result<()> {
  let kind = writer.options.office_fixed_output_kind();
  let excel_jpeg = kind == Some(crate::PdfDocumentKind::Xlsx)
    && (matches!(
      &prepared.direct().encoding,
      super::image::DirectRasterEncoding::Dct { .. }
    ) || super::image::raster_format(&image.data, image.content_type.as_deref())
      == Some(image::ImageFormat::Jpeg));
  let samples = [prepared.direct().width, prepared.direct().height];
  let registered = writer.images.register(prepared, || writer.refs.alloc())?;
  writer
    .resources
    .register_image(&registered.name, registered.id);

  // Word writes straight PNGs directly in PDF page coordinates. Even at
  // the page top an extra local translation can select another sample row.
  let word_png = kind == Some(crate::PdfDocumentKind::Docx)
    && image.content_type.as_deref() == Some("image/png");
  if (kind == Some(crate::PdfDocumentKind::Pptx) || excel_jpeg || word_png)
    && image.crop == super::paint::ImageCrop::default()
    && image.rotation_deg == 0.0
    && !image.flip_horizontal
    && !image.flip_vertical
  {
    // Office positions these bitmaps in bottom-up PDF space. Translating the
    // frame in page-top space can select a different sample row.
    use ooxmlsdk_layout::units::{office_pdf_matrix_number, office_raster_edges};
    let page_height = writer.page_height_pt;
    let (left, bottom, width, height) = if excel_jpeg {
      // Realize Excel's printer span before rounding the PDF coefficients.
      let [left, top, right, bottom] = office_raster_edges(
        [f64::from(image.x_pt), f64::from(image.y_pt)],
        [f64::from(paint_width_pt), f64::from(paint_height_pt)],
        samples,
      );
      (left, bottom, right - left, bottom - top)
    } else {
      (
        image.x_pt,
        image.y_pt + paint_height_pt,
        paint_width_pt,
        paint_height_pt,
      )
    };
    return write_image_in_clip(content, image, paint_width_pt, paint_height_pt, |content| {
      content
        .transform([1.0, 0.0, 0.0, -1.0, 0.0, page_height])
        .transform([
          office_pdf_matrix_number(width),
          0.0,
          0.0,
          office_pdf_matrix_number(height),
          office_pdf_matrix_number(left),
          office_pdf_matrix_number(page_height - bottom),
        ])
        .x_object(Name(&registered.name));
      Ok(())
    });
  }

  write_transformed_image_content(
    content,
    image,
    paint_width_pt,
    paint_height_pt,
    image.crop,
    |content, draw_width, draw_height, local_transform| {
      content
        .transform(concat_transform(
          local_transform,
          [draw_width, 0.0, 0.0, -draw_height, 0.0, draw_height],
        ))
        .x_object(Name(&registered.name));
      Ok(())
    },
  )
}

fn write_metafile_host_background(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  color: [u8; 3],
) -> Result<()> {
  write_transformed_image_content(
    content,
    image,
    image.width_pt,
    image.height_pt,
    super::paint::ImageCrop::default(),
    |content, draw_width, draw_height, local_transform| {
      if local_transform != IDENTITY_TRANSFORM {
        content.transform(local_transform);
      }
      content
        .set_fill_rgb(
          f32::from(color[0]) / 255.0,
          f32::from(color[1]) / 255.0,
          f32::from(color[2]) / 255.0,
        )
        .rect(0.0, 0.0, draw_width, draw_height)
        .fill_nonzero();
      Ok(())
    },
  )
}

fn fill_metafile_path(
  content: &mut Content,
  color: [u8; 3],
  rule: emfsdk_render::MetafileVectorFillRule,
) {
  use emfsdk_render::MetafileVectorFillRule;
  content.set_fill_rgb(
    f32::from(color[0]) / 255.0,
    f32::from(color[1]) / 255.0,
    f32::from(color[2]) / 255.0,
  );
  match rule {
    MetafileVectorFillRule::Alternate => content.fill_even_odd(),
    MetafileVectorFillRule::Winding => content.fill_nonzero(),
  };
}

fn write_metafile_vector_fills(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  fills: &[emfsdk_render::MetafileFillOperation],
) -> Result<()> {
  use emfsdk_render::MetafileFillOperation;
  for fill in fills {
    // A tiny-skia Path is finite by construction. Polygon scenes can also
    // be supplied directly and need validation before writing any content.
    if let MetafileFillOperation::Polygon(fill) = fill
      && fill
        .subpaths
        .iter()
        .flatten()
        .any(|p| !p.x.is_finite() || !p.y.is_finite())
    {
      return Err(PdfError::Writer(
        "metafile vector scene contains a non-finite point".to_owned(),
      ));
    }
  }
  let (w, h) =
    super::metafile::native_paint_size(image).unwrap_or((image.width_pt, image.height_pt));
  write_transformed_image_content(
    content,
    image,
    w,
    h,
    image.crop,
    |content, width, height, local| {
      if local != IDENTITY_TRANSFORM {
        content.transform(local);
      }
      for fill in fills {
        let (color, rule) = match fill {
          MetafileFillOperation::Polygon(fill) => {
            if !append_metafile_vector_path(content, &fill.subpaths, width, height, true) {
              continue;
            }
            (fill.color, fill.fill_rule)
          }
          MetafileFillOperation::Path {
            path,
            color,
            fill_rule,
          } => {
            content.save_state();
            content.transform([width, 0.0, 0.0, height, 0.0, 0.0]);
            super::direct_svg::append_tiny_path(content, path)?;
            (*color, *fill_rule)
          }
        };
        fill_metafile_path(content, color, rule);
        if matches!(fill, MetafileFillOperation::Path { .. }) {
          content.restore_state();
        }
      }
      Ok(())
    },
  )
}

fn metafile_pattern_fill(
  rows: [u8; 8],
  pitch: [f32; 2],
  foreground: [u8; 3],
  background: Option<[u8; 3]>,
) -> common::PatternFill {
  let color = |[r, g, b]: [u8; 3]| common::Color { r, g, b, a: 255 };
  common::PatternFill::bitmap8(
    rows,
    (8000.0 * pitch[0]).round() as u16,
    color(foreground),
    background.map_or(
      common::Color {
        a: 0,
        ..color([255; 3])
      },
      color,
    ),
  )
}

enum MetafileResource<'a> {
  FillAlpha(u8),
  Bitmap(&'a emfsdk_render::MetafileBitmapPicture),
  Pattern(
    &'a emfsdk_render::MetafileVectorFill,
    [u8; 8],
    [u8; 3],
    [u32; 2],
  ),
}

fn write_metafile_vector_drawing(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  drawing: &ooxmlsdk_layout::render::emf_wmf::MetafileVectorDrawing,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  write_metafile_drawing_content(
    content,
    image,
    drawing,
    |content, resource, width, height| match resource {
      MetafileResource::FillAlpha(alpha) => emf::set_fill_alpha(content, writer, alpha),
      MetafileResource::Bitmap(picture) => {
        let display_size = image
          .metafile_drawing
          .as_ref()
          .and_then(|layer| layer.display_size_pt)
          .unwrap_or((width, height));
        let registered = register_metafile_bitmap(image, picture, display_size, None, writer)?;
        paint_metafile_bitmap(content, picture, &registered, width, height);
        Ok(())
      }
      MetafileResource::Pattern(fill, rows, background, pixels) => {
        use super::direct_pattern::MetafileTileOrigin;
        let (origin, pitch) = super::metafile::wmf_pattern_geometry(image, [width, height], pixels);
        let brush = metafile_pattern_fill(rows, pitch, fill.color, Some(background));
        let origin = image
          .metafile_drawing
          .as_ref()
          .and_then(|layer| {
            layer
              .control()
              .map(|form| MetafileTileOrigin::Scaled(form.size_pt[1]))
              .or_else(|| {
                layer
                  .word_pattern()
                  .map(|form| MetafileTileOrigin::Physical(form.size[1]))
              })
          })
          .unwrap_or(MetafileTileOrigin::Page(origin));
        let tile = writer.patterns.register_metafile_tile(
          brush,
          origin,
          pitch,
          writer.images,
          writer.refs,
        )?;
        paint_pattern_tile(
          content,
          &tile,
          writer.resources,
          |content| {
            append_metafile_vector_path(content, &fill.subpaths, width, height, true);
          },
          fill.fill_rule == emfsdk_render::MetafileVectorFillRule::Alternate,
        );
        Ok(())
      }
    },
  )
}

fn write_metafile_drawing_content(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  drawing: &ooxmlsdk_layout::render::emf_wmf::MetafileVectorDrawing,
  mut paint_resource: impl FnMut(&mut Content, MetafileResource<'_>, f32, f32) -> Result<()>,
) -> Result<()> {
  use ooxmlsdk_layout::render::emf_wmf::MetafileVectorDraw;
  // Reject incomplete/non-finite caller input before touching the stream.
  for operation in &drawing.operations {
    let (subpaths, clip, excluded_clip) = match operation {
      MetafileVectorDraw::DeviceRect { edges, clip, .. } => {
        if !edges.iter().all(|v| v.is_finite()) {
          return Err(PdfError::Writer(
            "metafile rectangle has a non-finite coordinate".into(),
          ));
        }
        (&[][..], clip, &None)
      }
      MetafileVectorDraw::Pattern {
        fill,
        clip,
        excluded_clip,
        ..
      }
      | MetafileVectorDraw::Fill {
        fill,
        clip,
        excluded_clip,
        ..
      } => (fill.subpaths.as_slice(), clip, excluded_clip),
      MetafileVectorDraw::Stroke {
        subpaths,
        width,
        clip,
        excluded_clip,
        ..
      } => {
        validate_metafile_pen_width(*width)?;
        (subpaths.as_slice(), clip, excluded_clip)
      }
      MetafileVectorDraw::Curve { stroke, clip, .. } => {
        if let Some(stroke) = stroke {
          validate_metafile_pen_width(stroke.width)?;
        }
        (&[][..], clip, &None)
      }
      MetafileVectorDraw::Embedded(_) => return unsupported("an unexpanded child recording"),
      MetafileVectorDraw::Outline { clip, .. } | MetafileVectorDraw::Bitmap { clip, .. } => {
        (&[][..], clip, &None)
      }
    };
    if subpaths
      .iter()
      .flatten()
      .any(|point| !point.x.is_finite() || !point.y.is_finite())
      || clip
        .iter()
        .chain(excluded_clip)
        .flatten()
        .any(|edge| !edge.is_finite())
      || (clip.is_none() && excluded_clip.is_some())
    {
      return Err(PdfError::Writer(
        "metafile vector drawing has a non-finite coordinate".into(),
      ));
    }
  }
  let mut draw = |content: &mut Content,
                  draw_width: f32,
                  draw_height: f32,
                  local_transform: PdfTransform| {
    if local_transform != IDENTITY_TRANSFORM {
      content.transform(local_transform);
    }
    for operation in &drawing.operations {
      let (clip, excluded_clip) = match operation {
        MetafileVectorDraw::Pattern {
          clip,
          excluded_clip,
          ..
        }
        | MetafileVectorDraw::Fill {
          clip,
          excluded_clip,
          ..
        }
        | MetafileVectorDraw::Stroke {
          clip,
          excluded_clip,
          ..
        } => (clip, excluded_clip),
        MetafileVectorDraw::DeviceRect { clip, .. }
        | MetafileVectorDraw::Curve { clip, .. }
        | MetafileVectorDraw::Outline { clip, .. }
        | MetafileVectorDraw::Bitmap { clip, .. } => (clip, &None),
        MetafileVectorDraw::Embedded(_) => return unsupported("an unexpanded child recording"),
      };
      content.save_state();
      if let MetafileVectorDraw::Fill { fill_alpha, .. }
      | MetafileVectorDraw::Curve { fill_alpha, .. } = operation
        && *fill_alpha != 255
      {
        paint_resource(
          content,
          MetafileResource::FillAlpha(*fill_alpha),
          draw_width,
          draw_height,
        )?;
      }
      if let Some(edges) = clip {
        let mut clip_rect = |edges: &[f32; 4]| {
          let x = edges[0] * draw_width;
          let y = edges[1] * draw_height;
          let width = (edges[2] - edges[0]).max(0.0) * draw_width;
          let height = (edges[3] - edges[1]).max(0.0) * draw_height;
          // Preserve the fractional clip coverage of PowerPoint's
          // three-point GDI+ placement even on the flattened axes.
          if image
            .metafile_drawing
            .as_ref()
            .is_some_and(|layer| layer.fractional_clip)
          {
            append_path_commands(
              content,
              &super::paint::metafile_rectangle(x, y, width, height),
            );
          } else {
            content.rect(x, y, width, height);
          }
        };
        clip_rect(edges);
        if let Some(hole) = excluded_clip {
          // Limit the hole to the outer bounds so even-odd winding cannot
          // admit an area outside the current device clip.
          clip_rect(&[
            hole[0].max(edges[0]),
            hole[1].max(edges[1]),
            hole[2].min(edges[2]),
            hole[3].min(edges[3]),
          ]);
          content.clip_even_odd();
        } else {
          content.clip_nonzero();
        }
        content.end_path();
      }
      match operation {
        MetafileVectorDraw::DeviceRect {
          edges: [l, t, r, b],
          color,
          ..
        } => {
          content.rect(
            l * draw_width,
            t * draw_height,
            (r - l) * draw_width,
            (b - t) * draw_height,
          );
          fill_metafile_path(
            content,
            *color,
            emfsdk_render::MetafileVectorFillRule::Winding,
          );
        }
        MetafileVectorDraw::Fill { fill, .. } => {
          if append_metafile_vector_path(content, &fill.subpaths, draw_width, draw_height, true) {
            fill_metafile_path(content, fill.color, fill.fill_rule);
          }
        }
        MetafileVectorDraw::Stroke {
          subpaths,
          color,
          width,
          line_cap,
          line_join,
          dash,
          interior_clip,
          closed,
          ..
        } => {
          if let Some(rule) = interior_clip {
            append_metafile_vector_path(content, subpaths, draw_width, draw_height, true);
            match rule {
              emfsdk_render::MetafileVectorFillRule::Alternate => content.clip_even_odd(),
              emfsdk_render::MetafileVectorFillRule::Winding => content.clip_nonzero(),
            }
            .end_path();
          }
          set_metafile_pen(
            content,
            *color,
            *line_cap,
            *line_join,
            [draw_width * width[0], draw_height * width[1]],
            interior_clip.is_some(),
          );
          if !dash.pattern().is_empty() {
            content.set_dash_pattern(dash.lengths(*line_cap), 0.0);
          }
          if append_metafile_vector_path(content, subpaths, 1.0 / width[0], 1.0 / width[1], *closed)
          {
            content.stroke();
          }
        }
        MetafileVectorDraw::Embedded(_) => return unsupported("an unexpanded child recording"),
        MetafileVectorDraw::Bitmap {
          picture,
          path_clip,
          corners,
          ..
        } => {
          if corners.is_some() || path_clip.is_some() {
            return unsupported("a clipped EMF+ bitmap without its recording frame");
          }
          paint_resource(
            content,
            MetafileResource::Bitmap(picture),
            draw_width,
            draw_height,
          )?;
        }
        MetafileVectorDraw::Pattern {
          fill, rows, tile, ..
        } => {
          let emfsdk_render::MetafilePatternTile::Bitmap {
            background,
            device_pixels,
            ..
          } = tile
          else {
            return unsupported("an EMF hatch without its recording frame");
          };
          paint_resource(
            content,
            MetafileResource::Pattern(fill, *rows, *background, *device_pixels),
            draw_width,
            draw_height,
          )?;
        }
        MetafileVectorDraw::Outline {
          outline,
          paint,
          path_clip,
          ..
        } => {
          let (
            emfsdk_render::MetafileOutlinePaint::Fill {
              color,
              alpha,
              fill_rule,
            },
            None,
          ) = (paint, path_clip)
          else {
            return Err(PdfError::Writer(
              "a GDI+ recording needs its original picture form".into(),
            ));
          };
          if *alpha != 255 {
            content.save_state();
            paint_resource(
              content,
              MetafileResource::FillAlpha(*alpha),
              draw_width,
              draw_height,
            )?;
          }
          super::direct_svg::append_mapped_path(content, &outline.path, |mut p| {
            let [x, y] = outline.normalized_point(p);
            p.x = (x * f64::from(draw_width)) as f32;
            p.y = (y * f64::from(draw_height)) as f32;
            p
          })?;
          fill_metafile_path(content, *color, *fill_rule);
          if *alpha != 255 {
            content.restore_state();
          }
        }
        MetafileVectorDraw::Curve {
          path,
          fill,
          fill_rule,
          stroke,
          ..
        } => {
          if let Some(fill) = fill {
            let emfsdk_render::MetafileCurveFill::Solid(color) = fill else {
              return unsupported("a patterned EMF curve without its recording frame");
            };
            content
              .save_state()
              .transform(scale(draw_width, draw_height));
            super::direct_svg::append_tiny_path(content, path)?;
            fill_metafile_path(content, *color, *fill_rule);
            content.restore_state();
          }
          if let Some(stroke) = stroke {
            let [x, y] = stroke.width;
            let outline = path
              .clone()
              .transform(usvg::tiny_skia_path::Transform::from_scale(
                x.recip(),
                y.recip(),
              ))
              .ok_or_else(|| PdfError::Writer("invalid metafile curve coordinates".into()))?;
            set_metafile_pen(
              content,
              stroke.color,
              stroke.line_cap,
              stroke.line_join,
              [draw_width * x, draw_height * y],
              stroke.inside_frame,
            );
            if stroke.inside_frame {
              super::direct_svg::append_tiny_path(content, &outline)?;
              content.clip_even_odd().end_path();
            }
            if !stroke.dash.pattern().is_empty() {
              content.set_dash_pattern(stroke.dash.lengths(stroke.line_cap), 0.);
            }
            super::direct_svg::append_tiny_path(content, &outline)?;
            content.stroke();
          }
        }
      }
      content.restore_state();
    }
    Ok(())
  };
  if let Some(form) = image
    .metafile_drawing
    .as_ref()
    .and_then(|layer| layer.control())
  {
    let [w, h] = form.viewport_pt;
    return draw(content, w, h, IDENTITY_TRANSFORM);
  }
  let (w, h) =
    super::metafile::native_paint_size(image).unwrap_or((image.width_pt, image.height_pt));
  write_transformed_image_content(content, image, w, h, image.crop, draw)
}

fn validate_metafile_pen_width(width: [f32; 2]) -> Result<()> {
  if width
    .into_iter()
    .any(|value| !value.is_finite() || value <= 0.0)
  {
    return Err(PdfError::Writer(
      "metafile vector drawing has an invalid pen width".into(),
    ));
  }
  Ok(())
}

fn metafile_line_cap(cap: emfsdk_render::MetafileVectorLineCap) -> LineCapStyle {
  use emfsdk_render::MetafileVectorLineCap as Cap;
  match cap {
    Cap::Flat | Cap::PixelFlat => LineCapStyle::ButtCap,
    Cap::Round => LineCapStyle::RoundCap,
    Cap::Square | Cap::PixelSquare | Cap::DevicePixel => LineCapStyle::ProjectingSquareCap,
  }
}

fn set_metafile_line_join(content: &mut Content, join: emfsdk_render::MetafileVectorLineJoin) {
  use emfsdk_render::MetafileVectorLineJoin as Join;
  let style = match join {
    Join::Miter { limit } => {
      content.set_miter_limit(limit);
      LineJoinStyle::MiterJoin
    }
    Join::Round => LineJoinStyle::RoundJoin,
    Join::Bevel => LineJoinStyle::BevelJoin,
  };
  content.set_line_join(style);
}

fn set_metafile_pen(
  content: &mut Content,
  color: [u8; 3],
  line_cap: emfsdk_render::MetafileVectorLineCap,
  line_join: emfsdk_render::MetafileVectorLineJoin,
  width: [f32; 2],
  inside_frame: bool,
) {
  // A cosmetic pen is one recording-device pixel before the two independent
  // picture axes. Scale the CTM to keep that footprint under anisotropic host transforms.
  content
    .transform(scale(width[0], width[1]))
    .set_line_width(if inside_frame { 2.0 } else { 1.0 })
    .set_line_cap(metafile_line_cap(line_cap));
  set_metafile_line_join(content, line_join);
  content.set_stroke_rgb(
    f32::from(color[0]) / 255.0,
    f32::from(color[1]) / 255.0,
    f32::from(color[2]) / 255.0,
  );
}

fn append_metafile_vector_path(
  content: &mut Content,
  subpaths: &[Vec<ooxmlsdk_layout::render::emf_wmf::MetafileVectorPoint>],
  width: f32,
  height: f32,
  closed: bool,
) -> bool {
  let mut has_path = false;
  for subpath in subpaths {
    let Some(first) = subpath.first() else {
      continue;
    };
    content.move_to(first.x * width, first.y * height);
    for point in &subpath[1..] {
      content.line_to(point.x * width, point.y * height);
    }
    if closed {
      content.close_path();
    }
    has_path = true;
  }
  has_path
}

fn write_image_in_clip(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  width_pt: f32,
  height_pt: f32,
  draw: impl FnOnce(&mut Content) -> Result<()>,
) -> Result<()> {
  if !width_pt.is_finite() || !height_pt.is_finite() {
    return Err(PdfError::Writer(
      "image paint size contains a non-finite value".to_string(),
    ));
  }
  if width_pt <= f32::EPSILON || height_pt <= f32::EPSILON {
    return Ok(());
  }
  content.save_state();
  if !image.clip_path.is_empty() {
    append_path_commands(content, image.clip_path);
    content.clip_even_odd().end_path();
  }

  let result = draw(content);
  content.restore_state();
  result
}

fn write_transformed_image_content(
  content: &mut Content,
  image: &super::paint::ImageItem<'_>,
  width_pt: f32,
  height_pt: f32,
  crop: super::paint::ImageCrop,
  draw: impl FnOnce(&mut Content, f32, f32, PdfTransform) -> Result<()>,
) -> Result<()> {
  write_image_in_clip(content, image, width_pt, height_pt, |content| {
    let visible_width = 1.0 - crop.left - crop.right;
    let visible_height = 1.0 - crop.top - crop.bottom;
    if visible_width <= f32::EPSILON || visible_height <= f32::EPSILON {
      return Ok(());
    }

    let mut frame = translate(image.x_pt, image.y_pt);
    if image.rotation_deg.abs() > f32::EPSILON {
      frame = concat_transform(
        frame,
        rotate_at(image.rotation_deg, width_pt / 2.0, height_pt / 2.0),
      );
    }
    content.transform(frame);

    if crop != super::paint::ImageCrop::default() {
      content
        .rect(0.0, 0.0, width_pt, height_pt)
        .clip_nonzero()
        .end_path();
    }

    let mut local_transform = IDENTITY_TRANSFORM;
    if image.flip_horizontal {
      local_transform = concat_transform(local_transform, translate(width_pt, 0.0));
      local_transform = concat_transform(local_transform, scale(-1.0, 1.0));
    }
    if image.flip_vertical {
      local_transform = concat_transform(local_transform, translate(0.0, height_pt));
      local_transform = concat_transform(local_transform, scale(1.0, -1.0));
    }
    let draw_width = width_pt / visible_width;
    let draw_height = height_pt / visible_height;
    local_transform = concat_transform(
      local_transform,
      translate(-crop.left * draw_width, -crop.top * draw_height),
    );
    draw(content, draw_width, draw_height, local_transform)
  })
}

fn ensure_image_supported(image: &super::paint::ImageItem<'_>) -> Result<()> {
  for value in [
    image.x_pt,
    image.y_pt,
    image.width_pt,
    image.height_pt,
    image.rotation_deg,
    image.crop.left,
    image.crop.top,
    image.crop.right,
    image.crop.bottom,
  ] {
    if !value.is_finite() {
      return Err(PdfError::Writer(
        "image geometry contains a non-finite value".to_string(),
      ));
    }
  }
  for command in image.clip_path {
    validate_path_command(*command)?;
  }
  if let Some(signature_line) = image.signature_line.as_ref() {
    match signature_line.state {
      common::SignatureLineState::Unsigned => {
        return unsupported("unsigned signature-line image semantics");
      }
      common::SignatureLineState::SignedValid | common::SignatureLineState::SignedInvalid
        if image.data.is_empty() =>
      {
        return unsupported("signed signature-line image without provider data");
      }
      common::SignatureLineState::SignedValid | common::SignatureLineState::SignedInvalid => {}
    }
  }
  if image.data.is_empty() {
    return Ok(());
  }
  Ok(())
}

type PdfTransform = [f32; 6];

const IDENTITY_TRANSFORM: PdfTransform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn translate(x: f32, y: f32) -> PdfTransform {
  [1.0, 0.0, 0.0, 1.0, x, y]
}

fn scale(x: f32, y: f32) -> PdfTransform {
  [x, 0.0, 0.0, y, 0.0, 0.0]
}

fn rotate_at(degrees: f32, x: f32, y: f32) -> PdfTransform {
  let radians = degrees.to_radians();
  let (sin, cos) = radians.sin_cos();
  concat_transform(
    concat_transform(translate(x, y), [cos, sin, -sin, cos, 0.0, 0.0]),
    translate(-x, -y),
  )
}

fn prepared_text_rotation_transform(
  degrees: f32,
  center_x: f32,
  center_y: f32,
) -> Result<Option<PdfTransform>> {
  if !degrees.is_finite() {
    return Err(PdfError::Writer(
      "text rotation angle must be finite".to_string(),
    ));
  }

  // Normalize before converting to radians so very large but finite authored
  // angles cannot overflow the trigonometric input. Keep an exact full turn
  // as the identity; its center is then intentionally inert.
  let normalized = f64::from(degrees).rem_euclid(360.0);
  let signed_degrees = if normalized > 180.0 {
    normalized - 360.0
  } else {
    normalized
  };
  if signed_degrees.abs() <= f64::from(f32::EPSILON) {
    return Ok(None);
  }
  if !center_x.is_finite() || !center_y.is_finite() {
    return Err(PdfError::Writer(
      "text rotation center must be finite".to_string(),
    ));
  }

  let (sin, cos) = signed_degrees.to_radians().sin_cos();
  let center_x = f64::from(center_x);
  let center_y = f64::from(center_y);
  let transform = [
    cos as f32,
    sin as f32,
    (-sin) as f32,
    cos as f32,
    (center_x - cos * center_x + sin * center_y) as f32,
    (center_y - sin * center_x - cos * center_y) as f32,
  ];
  if !transform.into_iter().all(f32::is_finite) {
    return Err(PdfError::Writer(
      "text rotation transform is not finite".to_string(),
    ));
  }
  Ok(Some(transform))
}

fn begin_prepared_text_rotation(content: &mut Content, transform: Option<PdfTransform>) -> bool {
  let Some(transform) = transform else {
    return false;
  };
  content.save_state().transform(transform);
  true
}

/// Matrix concatenation in the same row-vector order used by tiny-skia and
/// Krilla's `GraphicsState::concat_transform`.
pub(super) fn concat_transform(left: PdfTransform, right: PdfTransform) -> PdfTransform {
  let [la, lb, lc, ld, le, lf] = left;
  let [ra, rb, rc, rd, re, rf] = right;
  [
    la * ra + lc * rb,
    lb * ra + ld * rb,
    la * rc + lc * rd,
    lb * rc + ld * rd,
    la * re + lc * rf + le,
    lb * re + ld * rf + lf,
  ]
}

fn append_path_commands(content: &mut Content, commands: &[common::PathCommand]) {
  for command in commands {
    match *command {
      common::PathCommand::MoveTo(point) => {
        content.move_to(point.x.0, point.y.0);
      }
      common::PathCommand::LineTo(point) => {
        content.line_to(point.x.0, point.y.0);
      }
      common::PathCommand::CubicTo {
        control1,
        control2,
        end,
      } => {
        content.cubic_to(
          control1.x.0,
          control1.y.0,
          control2.x.0,
          control2.y.0,
          end.x.0,
          end.y.0,
        );
      }
      common::PathCommand::Close => {
        content.close_path();
      }
    }
  }
}

fn write_prepared_text(
  content: &mut Content,
  text: &super::paint::PaintText<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  ensure_ordinary_text_supported(text)?;
  let baseline_device_coordinates = text
    .item
    .style
    .powerpoint_device_baseline
    .then(|| powerpoint_text_device_coordinates(text, writer))
    .flatten();
  let portion_rotations = text
    .portions
    .iter()
    .map(|portion| {
      let (center_x, center_y) = text
        .item
        .rotation_center_pt
        .unwrap_or((portion.x_pt, portion.baseline_y));
      if text.item.style.emf_text.is_some() {
        return Ok(None);
      }
      prepared_text_rotation_transform(text.item.style.rotation_deg, center_x, center_y)
    })
    .collect::<Result<Vec<_>>>()?;
  let highlight_right = text
    .item
    .style
    .wordprocessing_highlight_limit_pt
    .filter(|_| text.item.style.rotation_deg == 0.0)
    .map(|remaining| {
      // Word paints trailing blanks up to the physical right edge. Keep
      // their original glyph array and convert just the brush limit.
      let right = text.item.x_pt + remaining;
      text_device_coordinates(text, writer).map_or(right, |device| {
        device
          .map_device_point(common::wordprocessing_device::source_coordinate(right), 0)
          .0
      })
    });
  let horizontal_scale = text.item.style.horizontal_scale.unwrap_or(1.0);
  let outlined = direct_text_requires_glyph_outlines(&text.item.style);
  let word_gradient_path_bounds = if outlined {
    wordprocessing_gradient_glyph_path_bounds(text)?
  } else {
    None
  };
  let paints_glyphs =
    !text.item.text.is_empty() && super::paint::text_emits_glyphs(&text.item.style);
  if text.item.text.is_empty()
    && !text.portions.iter().any(|portion| {
      portion.highlight.is_some() || portion.underline.is_some() || portion.strikethrough.is_some()
    })
  {
    return Ok(());
  }

  let office_kind = writer.options.office_fixed_output_kind();
  let word_line = word_text_uses_fixed_output(text, writer);
  let powerpoint_bold = office_kind == Some(crate::PdfDocumentKind::Pptx)
    && text.item.style.bold
    && ooxmlsdk_layout::fonts::FontStyleRef::powerpoint_font_mode(&text.item.style).is_shape_text();
  // Word retains the recorded LOGFONT family for metafile text even
  // when GDI selects a physical substitute (e.g. Helvetica -> Arial).
  let word_family = word_line || text.item.style.metafile_reference_baseline;
  let font_names = match (office_kind, text.item.style.pdf_font_family()) {
    (Some(crate::PdfDocumentKind::Docx), family)
      if (word_family && family.is_some())
        || ooxmlsdk_layout::fonts::FontStyleRef::wordprocessingml_font_slots(&text.item.style) =>
    {
      // Generated Word leaders retain their own placement and use Word's
      // resource spelling without taking a story-level family alias.
      TextFontNames::Word(family.filter(|_| word_family))
    }
    (Some(crate::PdfDocumentKind::Pptx), Some(family)) => TextFontNames::PowerPoint(family),
    (Some(crate::PdfDocumentKind::Xlsx), _) if text.item.style.spreadsheet_semibold => {
      TextFontNames::ExcelSemibold(&text.item.style)
    }
    (Some(crate::PdfDocumentKind::Xlsx), Some(family)) => {
      let style = &text.item.style;
      style.legacy_excel_header_font_name.map_or_else(
        || {
          TextFontNames::excel(
            family,
            ooxmlsdk_layout::fonts::FontStyleRef::fallback_font_family(style),
            ooxmlsdk_layout::fonts::FontStyleRef::font_size_pt(style),
          )
        },
        |name| TextFontNames::ExcelAlias {
          face: "ArialMT",
          name,
        },
      )
    }
    _ => TextFontNames::Physical,
  };
  let glyph_semantic_text = super::paint::prepared_pdf_semantic_text(text, office_kind);

  let color = text.item.style.color;
  // Draw the selected font's actual glyph zero. The malformed source
  // cannot contribute text to selection or be joined across records.
  let unpaired = text.item.style.metafile_font == super::paint::MetafileFont::UnpairedSurrogate;
  if unpaired {
    writer.uses_actual_text = true;
    begin_actual_text(content, "");
  }
  let emf_alpha = text.item.style.emf_text.is_some()
    && text.item.style.opacity > 0.
    && text.item.style.opacity < 1.;
  if emf_alpha {
    content.save_state();
    emf::set_fill_alpha(
      content,
      writer,
      normalized_opacity_u8(text.item.style.opacity),
    )?;
  }
  if paints_glyphs {
    set_prepared_fill_rgb(content, color);
  }
  for (portion, rotation) in text.portions.iter().zip(portion_rotations) {
    let emf_text = text.item.style.emf_text.as_ref().map(|form| {
      emf::TextTransform::new(
        form,
        text.item.style.rotation_deg,
        [portion.x_pt, portion.baseline_y],
      )
    });
    let paints_portion = (paints_glyphs
      && !matches!(portion.kind, super::paint::PaintTextPortionKind::Tab))
      || portion.highlight.is_some()
      || portion.underline.is_some()
      || portion.strikethrough.is_some();
    let semantic_clipped =
      paints_portion && begin_semantic_only_text_clip(content, text.item.style.semantic_only);
    let clipped = paints_portion
      && begin_prepared_text_clip(content, portion.clip.as_ref(), emf_text.map(|t| t.height))?;
    // Paint clips are resolved in page space by layout ownership. Establish
    // them before concatenating the text-local rotation; clipping paths are
    // frozen in device space when `W` executes and must not rotate a second
    // time with the glyphs, highlights, or decorations.
    let rotated = paints_portion && begin_prepared_text_rotation(content, rotation);
    if paints_portion && let Some(highlight) = portion.highlight.as_ref() {
      let mut highlight = *highlight;
      if let Some(right) = highlight_right {
        highlight.width_pt = highlight.width_pt.min(right - highlight.x_pt);
      }
      write_prepared_text_highlight(content, &highlight)?;
    }
    // A tab's measured advance is already reflected in the following
    // portion's page-space origin. Its shaped glyph is only a layout sentinel
    // and must not become a PDF glyph, a .notdef CID, or a ToUnicode entry.
    if paints_glyphs && !matches!(portion.kind, super::paint::PaintTextPortionKind::Tab) {
      let glyph_runs = portion
        .glyphs
        .as_ref()
        .ok_or(PdfError::DirectWriterUnsupported {
          feature: "text without resolved glyphs",
        })?;
      let variation_glyph_runs =
        super::paint::merge_variation_selector_font_runs(glyph_runs, &text.item.text);
      // Shaping can split one physical face by script or whitespace. Those
      // bookkeeping boundaries must not reset Office's PDF width accumulator.
      let word_glyph_runs = if !outlined
        && !text.item.style.spreadsheet_emoji_selector_glyphs
        && (word_line || text_uses_office_array(text, writer))
      {
        super::paint::merge_word_font_runs(variation_glyph_runs.as_ref())
      } else {
        Cow::Borrowed(variation_glyph_runs.as_ref())
      };
      let worksheet_axis = (text.item.style.spreadsheet_emoji_selector_glyphs
        && !outlined
        && text.item.style.rotation_deg == 0.0
        && horizontal_scale == 1.0
        && writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Xlsx))
      .then(|| {
        common::fixed_output_device::PageCoordinates::for_standard_size(
          writer.page_width_pt,
          writer.page_height_pt,
        )
      })
      .flatten()
      .map(|page| page.horizontal_text_origin(portion.x_pt));
      for run in word_glyph_runs.as_ref() {
        let replayed = worksheet_axis.map(|axis| replay_worksheet_mixed_text_run(run, axis));
        let run = replayed.as_ref().unwrap_or(run);
        let remapped_glyphs = super::paint::remap_glyph_text_ranges(
          &run.glyphs,
          &text.item.text,
          glyph_semantic_text.as_ref(),
        );
        let (run_semantic_text, run_glyphs) = match &remapped_glyphs {
          Some(glyphs) => (glyph_semantic_text.as_ref(), glyphs.as_ref()),
          None => (text.item.text.as_ref(), run.glyphs.as_slice()),
        };
        let font_horizontal_scale = if !outlined
          && text.item.style.layout_font_sizes.is_some()
          && writer.options.is_word_fixed_output()
        {
          text
            .item
            .style
            .wordprocessing_font_width_percent
            .and_then(|percent| {
              super::direct_word_text::font_horizontal_scale(
                &run.font_face,
                run.font_size_pt,
                percent,
              )
              .map(|scale| (horizontal_scale / (f32::from(percent) / 100.0)) * scale)
            })
            .unwrap_or(horizontal_scale)
        } else {
          horizontal_scale
        };
        if outlined {
          if write_prepared_glyph_outline_run(
            content,
            text,
            portion,
            run,
            word_gradient_path_bounds,
            rotation,
            writer,
          )? {
            let powerpoint_device = text_device_coordinates(text, writer).filter(|_| {
              writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Pptx)
            });
            let semantic_run = PreparedTextRun {
              emf_text,
              powerpoint_bold,
              font_names: TextFontNames::Physical,
              metafile_font: text.item.style.metafile_font,
              windows_vector_font: text.item.style.windows_vector_font(),
              portion,
              run,
              semantic_text: run_semantic_text,
              glyphs: run_glyphs,
              horizontal_scale,
              font_horizontal_scale,
              color: super::paint::RgbColor { r: 0, g: 0, b: 0 },
              kind: PreparedTextRunKind::TransparentSemanticOverlay,
              device_coordinates: powerpoint_device,
              baseline_device_coordinates: None,
              upright_run_offset_pt: 0.0,
              word_text_spacing: false,
              office_text_spacing: powerpoint_device.is_some(),
              excel_printer_cells: false,
              word_leader_spacing_scale: None,
              word_winansi_control: None,
            };
            if let Some(warp) = text
              .item
              .style
              .pdf_glyph_outline_options
              .as_ref()
              .and_then(|options| options.text_warp.as_deref())
              .filter(|warp| warp.follow_path.is_some())
            {
              write_prepared_follow_path_font_run_as_text(content, semantic_run, warp, writer)?;
            } else {
              write_prepared_font_run_as_text(content, semantic_run, writer)?;
            }
          }
        } else {
          let prepared = PreparedTextRun {
            emf_text,
            powerpoint_bold,
            excel_printer_cells: office_kind == Some(crate::PdfDocumentKind::Xlsx)
              && text.item.style.spreadsheet_printer_cells(&text.item.text),
            metafile_font: text.item.style.metafile_font,
            windows_vector_font: text.item.style.windows_vector_font(),
            font_names,
            portion,
            run,
            semantic_text: run_semantic_text,
            glyphs: run_glyphs,
            horizontal_scale,
            font_horizontal_scale,
            color,
            kind: if (text.item.style.semantic_only || text.item.style.bitmap_semantic_text)
              && text.item.style.opacity <= f32::EPSILON
            {
              // Word's linked-shape descriptions are searchable alpha-zero
              // text. Keep that state rather than making the semantic
              // carrier opaque under its independent nonpainting clip.
              if text.item.style.bitmap_semantic_text {
                PreparedTextRunKind::TransparentBitmapSemanticOverlay
              } else {
                PreparedTextRunKind::TransparentSemanticOverlay
              }
            } else {
              PreparedTextRunKind::Ordinary
            },
            device_coordinates: text_device_coordinates(text, writer),
            baseline_device_coordinates,
            upright_run_offset_pt: text.item.style.wordprocessing_upright_run_offset_pt,
            word_text_spacing: word_line || word_tab_leader_uses_fixed_output(text, writer),
            office_text_spacing: word_line
              || word_tab_leader_uses_fixed_output(text, writer)
              || text_uses_office_array(text, writer),
            word_leader_spacing_scale: text
              .item
              .style
              .wordprocessing_tab_leader
              .filter(|native| {
                !(native.paragraph_bidi
                  && ooxmlsdk_layout::fonts::FontStyleRef::right_to_left(&text.item.style))
              })
              .and_then(|_| {
                common::wordprocessing_device::font_width_ratio(
                  &run.font_face,
                  run.font_size_pt,
                  text
                    .item
                    .style
                    .wordprocessing_font_width_percent
                    .unwrap_or(100),
                )
              })
              .map(|ratio| ratio as f32),
            word_winansi_control: None,
          };
          write_prepared_word_font_run_as_text(content, text, prepared, writer)?;
        }
      }
    }
    if paints_portion {
      if let Some(underline) = portion.underline.as_ref() {
        let paint = if let Some(drawingml) = text
          .item
          .style
          .drawingml_underline
          .filter(|underline| underline.is_double())
        {
          TextDecorationPaint::DoubleUnderline {
            clip_bottom_pt: drawingml.clip_bottom_pt,
          }
        } else if text.item.decoration_span_start_x_pt.is_some()
          || text.item.style.office_text_array
          || ooxmlsdk_layout::fonts::FontStyleRef::powerpoint_font_mode(&text.item.style)
            .is_shape_text()
          || text.item.wordprocessing_line_metrics.is_some()
        {
          TextDecorationPaint::UnderlineBand
        } else {
          TextDecorationPaint::Stroke
        };
        write_prepared_text_decoration(content, underline, paint)?;
      }
      if let Some(strikethrough) = portion.strikethrough.as_ref() {
        write_prepared_text_decoration(content, strikethrough, TextDecorationPaint::Stroke)?;
      }
    }
    match (&portion.link, text.item.hyperlink_url.as_deref()) {
      (Some(link), Some(url)) => writer.page_links.resolve_and_push(
        LinkRect {
          x_pt: link.x_pt,
          y_pt: link.y_pt,
          width_pt: link.width_pt,
          height_pt: link.height_pt,
        },
        text.item.text.get(portion.text_range.clone()),
        url,
        writer.internal_links,
        writer.options,
        writer.refs,
      )?,
      (Some(_), None) => {
        return Err(PdfError::Writer(
          "prepared text link is missing its hyperlink target".to_string(),
        ));
      }
      (None, _) => {}
    }
    if rotated {
      content.restore_state();
    }
    if clipped {
      content.restore_state();
    }
    if semantic_clipped {
      content.restore_state();
    }
  }
  if emf_alpha {
    content.restore_state();
  }
  if unpaired {
    content.end_marked_content();
  }
  Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreparedTextRunKind {
  Ordinary,
  TransparentSemanticOverlay,
  TransparentBitmapSemanticOverlay,
  TransparentPrivateUse,
}

struct PreparedTextRun<'a> {
  powerpoint_bold: bool,
  font_names: TextFontNames<'a>,
  metafile_font: super::paint::MetafileFont,
  emf_text: Option<emf::TextTransform<'a>>,
  windows_vector_font: Option<ooxmlsdk_fonts::WindowsVectorFont>,
  portion: &'a super::paint::PaintTextPortion,
  run: &'a super::paint::PaintGlyphFontRun,
  semantic_text: &'a str,
  glyphs: &'a [super::paint::PaintGlyph],
  horizontal_scale: f32,
  font_horizontal_scale: f32,
  color: super::paint::RgbColor,
  kind: PreparedTextRunKind,
  device_coordinates: Option<common::wordprocessing_device::PageCoordinates>,
  baseline_device_coordinates: Option<common::wordprocessing_device::PageCoordinates>,
  upright_run_offset_pt: f32,
  word_text_spacing: bool,
  office_text_spacing: bool,
  excel_printer_cells: bool,
  word_leader_spacing_scale: Option<f32>,
  word_winansi_control: Option<u8>,
}

fn write_prepared_follow_path_font_run_as_text(
  content: &mut Content,
  text_run: PreparedTextRun<'_>,
  warp: &common::TextWarp,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  let face = skrifa::FontRef::from_index(
    text_run.run.font_face.data.as_slice(),
    text_run.run.font_face.index,
  )
  .map_err(|error| PdfError::Writer(format!("follow-path font could not be parsed: {error}")))?;
  let cell = common::text_warp_projection::TextFollowPathFontCell::from_font(
    &face,
    text_run.run.font_size_pt,
  )
  .ok_or_else(|| PdfError::Writer("follow-path font has no printer cell".into()))?;
  let mut cursor_x = scaled_text_x(
    text_run.portion.x_pt,
    text_run.run.x_offset_pt,
    text_run.horizontal_scale,
  )?;
  let mut cursor_y = text_run.portion.baseline_y;
  let powerpoint = writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Pptx);
  for glyph in text_run.glyphs {
    let origin_x =
      cursor_x + glyph.x_offset * text_run.run.font_size_pt * text_run.horizontal_scale;
    let origin_y = cursor_y - glyph.y_offset * text_run.run.font_size_pt;
    let powerpoint_space = powerpoint
      && text_run
        .semantic_text
        .get(glyph.text_range.clone())
        .is_some_and(|text| text.chars().all(char::is_whitespace));
    let transform = if powerpoint_space {
      None
    } else {
      super::direct_glyph::follow_path_glyph_transform(
        warp,
        glyph,
        kurbo::Point::new(f64::from(origin_x), f64::from(origin_y)),
        f64::from(glyph.x_advance * text_run.run.font_size_pt * text_run.horizontal_scale),
        cell,
      )
    };
    if let Some(transform) = transform {
      // Only the source origin is needed by the font serializer. Cloning
      // the enclosing portion here would copy its complete glyph arrays for
      // every character, making a long followed string quadratic.
      let portion = super::paint::PaintTextPortion {
        kind: text_run.portion.kind,
        text_range: glyph.text_range.clone(),
        x_pt: cursor_x,
        baseline_y: cursor_y,
        width_pt: glyph.x_advance * text_run.run.font_size_pt * text_run.horizontal_scale,
        clip: None,
        glyphs: None,
        highlight: None,
        underline: None,
        strikethrough: None,
        link: None,
      };
      let run = super::paint::PaintGlyphFontRun {
        font_face: text_run.run.font_face.clone(),
        font_size_pt: text_run.run.font_size_pt,
        x_offset_pt: 0.0,
        glyphs: Vec::new(),
      };
      content
        .save_state()
        .transform(transform.as_coeffs().map(|value| value as f32));
      write_prepared_font_run_as_text(
        content,
        PreparedTextRun {
          portion: &portion,
          run: &run,
          glyphs: std::slice::from_ref(glyph),
          ..text_run
        },
        writer,
      )?;
      content.restore_state();
    }
    cursor_x += glyph.x_advance * text_run.run.font_size_pt * text_run.horizontal_scale;
    cursor_y -= glyph.y_advance * text_run.run.font_size_pt;
  }
  Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum WordPrivateUseCell {
  Missing,
  Outlined,
}

fn word_private_use_cell(font: &skrifa::FontRef<'_>, glyph_id: u32) -> Option<WordPrivateUseCell> {
  use skrifa::raw::TableProvider;
  if glyph_id == 0 {
    return Some(WordPrivateUseCell::Missing);
  }
  if !super::direct_font::word_gb2312_face(font) {
    return None;
  }
  // GB2312 fonts can map a PUA scalar to a blank full-width cell, or
  // to an inked glyph. Word paints the latter separately from its
  // transparent, searchable glyph. Keep its identity and source advance.
  let glyph = font
    .loca(None)
    .ok()?
    .get_glyf(skrifa::GlyphId::new(glyph_id), &font.glyf().ok()?)
    .ok()?;
  Some(if glyph.is_none_or(|g| g.number_of_contours() == 0) {
    WordPrivateUseCell::Missing
  } else {
    WordPrivateUseCell::Outlined
  })
}

fn word_missing_winansi_control(glyph: &super::paint::PaintGlyph, source: &str) -> Option<u8> {
  if glyph.glyph_id != 0 {
    return None;
  }
  let mut characters = source.get(glyph.text_range.clone())?.chars();
  let character = characters.next()?;
  (characters.next().is_none() && ('\u{7f}'..='\u{9f}').contains(&character))
    .then_some(character as u8)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum WordTextCell {
  Nul,
  Control,
  Blank,
  Hyphen,
  Western,
  EastAsian,
}

fn word_text_cell(
  source: &str,
  glyph: &super::paint::PaintGlyph,
  split_controls: bool,
) -> WordTextCell {
  match source.get(glyph.text_range.clone()) {
    Some("\0") => WordTextCell::Nul,
    Some(text) if split_controls && text.len() == 1 && text.as_bytes()[0].is_ascii_control() => {
      WordTextCell::Control
    }
    Some(" ") => WordTextCell::Blank,
    Some("-") => WordTextCell::Hyphen,
    Some(text) if !text.is_ascii() => WordTextCell::EastAsian,
    _ => WordTextCell::Western,
  }
}

fn write_prepared_word_font_run_as_text(
  content: &mut Content,
  text: &super::paint::PaintText<'_>,
  text_run: PreparedTextRun<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  if text.item.style.explicit_symbol_character {
    if let [glyph] = text_run.glyphs
      && text_run.kind == PreparedTextRunKind::Ordinary
      && text_run.emf_text.is_none()
      && let Some(source) = text_run.semantic_text.get(glyph.text_range.clone())
      && let Some(layers) = super::direct_font::opaque_symbol_layers(
        &text_run.run.font_face,
        glyph.glyph_id,
        text_run.color,
      )
    {
      // Layer glyphs have no separate Unicode identity. Keep a single
      // searchable character for the entire stack.
      writer.uses_actual_text = true;
      content.save_state();
      begin_actual_text(content, source);
      let mut layer = glyph.clone();
      layer.text_range = 0..1;
      for (id, color) in layers {
        layer.glyph_id = id;
        set_prepared_fill_rgb(content, color);
        write_prepared_font_run_as_text(
          content,
          PreparedTextRun {
            glyphs: std::slice::from_ref(&layer),
            semantic_text: " ",
            color,
            ..text_run
          },
          writer,
        )?;
      }
      content.end_marked_content();
      content.restore_state();
      return Ok(());
    }
    return write_prepared_font_run_as_text(content, text_run, writer);
  }
  // Word's Plain Text converter retains the missing glyph's full cell
  // during layout but exports its NUL as a space in the Unicode map.
  let source = text_run.semantic_text;
  let has_nul_cells = source.contains('\0');
  let spaces;
  let text_run = if has_nul_cells {
    spaces = text_run.semantic_text.replace('\0', " ");
    PreparedTextRun {
      semantic_text: &spaces,
      ..text_run
    }
  } else {
    text_run
  };
  if !text_run.word_text_spacing || text_run.glyphs.iter().any(|glyph| glyph.y_advance != 0.0) {
    return write_prepared_font_run_as_text(content, text_run, writer);
  }
  let winansi_controls = text_run.kind == PreparedTextRunKind::Ordinary
    && !writer.requires_codepoint_mappings
    && !writer.options.standards.iter().any(|s| s.is_archival());
  let source_face = std::cell::LazyCell::new(|| {
    skrifa::FontRef::from_index(
      text_run.run.font_face.data.as_slice(),
      text_run.run.font_face.index,
    )
    .ok()
  });
  let private_use = |glyph: &super::paint::PaintGlyph| {
    let source = text_run.semantic_text;
    if !matches!(
      source.as_bytes().get(glyph.text_range.start),
      Some(0xee | 0xef)
    ) {
      return None;
    }
    let value = source.get(glyph.text_range.clone())?;
    if !value
      .chars()
      .all(|ch| ('\u{e000}'..='\u{f8ff}').contains(&ch))
      || value.is_empty()
    {
      return None;
    }
    word_private_use_cell(source_face.as_ref()?, glyph.glyph_id)
  };
  let mut has_private_use = false;
  let mut has_missing_control = false;
  let (script_runs, split_controls) = match text.item.pdf_text_segmentation {
    common::PdfTextSegmentation::WordScriptRuns { separate_controls } => (true, separate_controls),
    _ => (false, false),
  };
  let split_cells = script_runs || has_nul_cells;
  for glyph in text_run.glyphs {
    has_private_use |= private_use(glyph).is_some();
    has_missing_control |=
      winansi_controls && word_missing_winansi_control(glyph, text_run.semantic_text).is_some();
  }
  if !has_private_use && !has_missing_control && !split_cells {
    return write_prepared_font_run_as_text(content, text_run, writer);
  }
  if source_face
    .as_ref()
    .is_some_and(|face| face.charmap().is_symbol())
  {
    // Windows symbol cmaps use the F000..F0FF transport range as their
    // character repertoire. Native Word keeps an unavailable symbol on that
    // physical face and paints its .notdef outline (MT Extra controls).
    // The transparent missing-Unicode-PUA path below belongs to ordinary
    // Unicode fonts; it must not erase a symbol font's drawable missing box.
    return write_prepared_font_run_as_text(content, text_run, writer);
  }
  // Word carries unavailable BMP private-use characters in transparent text.
  // The source face owns the advance even if the carrier is a different font.
  // Supplementary private-use controls keep ordinary glyph painting.
  // Word's East Asian text converters use their fixed-pitch source font
  // for the transparent text as well (SimSun or MS Gothic).
  let carrier_face = if !has_private_use {
    None
  } else if script_runs {
    Some(text_run.run.font_face.clone())
  } else {
    writer
      .fonts
      .word_missing_glyph_face(&text_run.run.font_face)
  };
  let mut start = 0;
  let mut advance_em = 0.0;
  while start < text_run.glyphs.len() {
    let cell_paint = private_use(&text_run.glyphs[start]);
    let control = winansi_controls
      .then(|| word_missing_winansi_control(&text_run.glyphs[start], text_run.semantic_text))
      .flatten();
    let mut end = start + 1;
    // Each missing glyph is a separate native text object; preserve ordinary
    // contiguous text so its Word PDF width accumulator is not reset per glyph.
    if cell_paint.is_none() && control.is_none() {
      // A converted NUL still uses the missing glyph and its full cell.
      // Word starts another text object for the next script. Western text
      // owns trailing spaces, while leading blanks keep their own origin.
      let cell = |index: usize| word_text_cell(source, &text_run.glyphs[index], split_controls);
      // A sequence of control cells has its own Word text object. Each
      // occupies a full advance even when the font has no matching ink.
      let first = split_cells.then(|| cell(start));
      while end < text_run.glyphs.len()
        && first.is_none_or(|first| {
          let next = cell(end);
          first == next || (first == WordTextCell::Western && next == WordTextCell::Blank)
        })
        && private_use(&text_run.glyphs[end]).is_none()
        && (!winansi_controls
          || word_missing_winansi_control(&text_run.glyphs[end], text_run.semantic_text).is_none())
      {
        end += 1;
      }
    }
    let mut face = text_run.run.font_face.clone();
    let mut carrier_glyph;
    let mut glyphs = &text_run.glyphs[start..end];
    if cell_paint == Some(WordPrivateUseCell::Missing)
      && let Some(carrier) = &carrier_face
    {
      face = carrier.clone();
      face.synthetic_bold = text_run.run.font_face.synthetic_bold;
      face.synthetic_italic = text_run.run.font_face.synthetic_italic;
      carrier_glyph = glyphs[0].clone();
      carrier_glyph.glyph_id = 0;
      glyphs = std::slice::from_ref(&carrier_glyph);
    }
    let mut run = super::paint::PaintGlyphFontRun {
      font_face: face,
      font_size_pt: text_run.run.font_size_pt,
      x_offset_pt: text_run.run.x_offset_pt + advance_em * text_run.run.font_size_pt,
      glyphs: Vec::new(),
    };
    if cell_paint == Some(WordPrivateUseCell::Outlined)
      && text_run.kind == PreparedTextRunKind::Ordinary
    {
      run.glyphs.extend_from_slice(glyphs);
      write_prepared_glyph_outline_run(content, text, text_run.portion, &run, None, None, writer)?;
    }
    if has_nul_cells {
      // Word repeats the page clip at text object boundaries. Keep blank
      // cells separate from adjacent objects with visible outlines.
      content
        .save_state()
        .rect(0.0, 0.0, writer.page_width_pt, writer.page_height_pt)
        .clip_nonzero()
        .end_path();
    }
    write_prepared_font_run_as_text(
      content,
      PreparedTextRun {
        run: &run,
        glyphs,
        kind: if cell_paint.is_some() {
          PreparedTextRunKind::TransparentPrivateUse
        } else {
          text_run.kind
        },
        color: if cell_paint.is_some() {
          super::paint::RgbColor { r: 0, g: 0, b: 0 }
        } else {
          text_run.color
        },
        word_winansi_control: control,
        ..text_run
      },
      writer,
    )?;
    if has_nul_cells {
      content.restore_state();
    }
    for glyph in &text_run.glyphs[start..end] {
      advance_em += glyph.x_advance;
    }
    start = end;
  }
  Ok(())
}

fn word_text_uses_fixed_output(
  text: &super::paint::PaintText<'_>,
  writer: &PreparedPageWriter<'_>,
) -> bool {
  // Ordinary Word stories use page-space EMF text origins. Drawing-layer
  // portions and rotated/outlined text have their own realization transforms.
  writer.options.is_word_fixed_output()
    && text.item.pdf_text_segmentation.is_word_line()
    && text.item.style.rotation_deg.abs() <= f32::EPSILON
}

fn word_tab_leader_uses_fixed_output(
  text: &super::paint::PaintText<'_>,
  writer: &PreparedPageWriter<'_>,
) -> bool {
  text.item.style.wordprocessing_tab_leader.is_some()
    && text.item.style.rotation_deg.abs() <= f32::EPSILON
    && writer.options.is_word_fixed_output()
}

fn text_uses_office_array(
  text: &super::paint::PaintText<'_>,
  writer: &PreparedPageWriter<'_>,
) -> bool {
  text.item.style.office_text_array
    && match writer.options.office_fixed_output_kind() {
      // Excel uses the same glyph arrays for cell text and quarter-turn
      // category captions. Keep the overflow ellipsis in its caption's run.
      Some(crate::PdfDocumentKind::Xlsx) => true,
      Some(crate::PdfDocumentKind::Docx) => text.item.style.metafile_reference_baseline,
      Some(crate::PdfDocumentKind::Pptx) => {
        text.item.style.emf_text.is_some() || text.item.style.rotation_deg.abs() <= f32::EPSILON
      }
      _ => false,
    }
}

fn powerpoint_text_device_coordinates(
  text: &super::paint::PaintText<'_>,
  writer: &PreparedPageWriter<'_>,
) -> Option<common::wordprocessing_device::PageCoordinates> {
  (text.item.style.rotation_deg.abs() <= f32::EPSILON
    && writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Pptx))
  .then(|| {
    common::fixed_output_device::PageCoordinates::for_powerpoint_slide(
      writer.page_width_pt,
      writer.page_height_pt,
    )
  })
  .flatten()
}

fn text_device_coordinates(
  text: &super::paint::PaintText<'_>,
  writer: &PreparedPageWriter<'_>,
) -> Option<common::wordprocessing_device::PageCoordinates> {
  if text.item.style.office_text_array
    && !text.item.style.metafile_reference_baseline
    && let Some(device) = powerpoint_text_device_coordinates(text, writer)
  {
    return Some(device);
  }
  // Number portions share their Word line's page-space origin but retain
  // their own horizontal segmentation and font resource policy. Coordinate
  // ownership must not implicitly enable WordLine run merging or spacing.
  let page_origin = (text.item.wordprocessing_line_metrics.is_some()
    || text.item.style.word_chart_text)
    && text.item.style.rotation_deg.abs() <= f32::EPSILON
    && writer.options.is_word_fixed_output();
  if !word_text_uses_fixed_output(text, writer)
    && !word_tab_leader_uses_fixed_output(text, writer)
    && !page_origin
  {
    return None;
  }
  common::wordprocessing_device::page_coordinates(writer.page_width_pt, writer.page_height_pt)
}

fn replay_worksheet_mixed_text_run(
  run: &super::paint::PaintGlyphFontRun,
  axis: common::fixed_output_device::TextAxisOrigin,
) -> super::paint::PaintGlyphFontRun {
  // The cell origin is already positioned on the page. Replay cumulative
  // advances from that origin so each font or punctuation portion keeps its
  // place on the output device, including text outside the physical page.
  let mut output = run.clone();
  let mut next_source = f64::from(run.x_offset_pt);
  let mut previous = axis.glyph_advance(run.x_offset_pt);
  output.x_offset_pt = previous;
  for glyph in &mut output.glyphs {
    next_source += f64::from(glyph.x_advance) * f64::from(run.font_size_pt);
    let next = axis.glyph_advance(next_source as f32);
    glyph.x_advance = (next - previous) / run.font_size_pt;
    previous = next;
  }
  output
}

fn write_prepared_font_run_as_text(
  content: &mut Content,
  text_run: PreparedTextRun<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  let PreparedTextRun {
    emf_text,
    powerpoint_bold,
    font_names,
    metafile_font,
    windows_vector_font,
    portion,
    run,
    semantic_text,
    glyphs,
    horizontal_scale,
    font_horizontal_scale,
    color,
    kind,
    device_coordinates,
    baseline_device_coordinates,
    upright_run_offset_pt,
    word_text_spacing: _,
    office_text_spacing,
    excel_printer_cells,
    word_leader_spacing_scale,
    word_winansi_control,
  } = text_run;
  let visible_glyphs = without_nonprinting_control_glyphs(glyphs, semantic_text);
  let glyphs = visible_glyphs.as_ref();
  if glyphs.is_empty() {
    return Ok(());
  }
  // The observed Office device-array contract covers independently advanced
  // horizontal glyphs. Positioned marks and multi-glyph clusters retain
  // exact widths and placement, including their ActualText bounds.
  let office_text_spacing = office_text_spacing
    && glyphs.iter().all(|glyph| {
      // Zero-width separators and projected GDI cells need their own
      // cancelling TJ adjustments, even at coincident glyph origins.
      (glyph.x_advance > 0.0
        || ((excel_printer_cells || emf_text.is_some()) && glyph.x_advance == 0.0))
        && glyph.x_offset == 0.0
        && glyph.y_offset == 0.0
        && glyph.y_advance == 0.0
    })
    && glyphs
      .windows(2)
      .all(|pair| pair[0].text_range != pair[1].text_range);
  let powerpoint = writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Pptx);
  let handle = if kind == PreparedTextRunKind::TransparentBitmapSemanticOverlay {
    writer
      .fonts
      .register_bitmap_semantic_face(&run.font_face, office_text_spacing, || writer.refs.alloc())?
  } else if metafile_font != super::paint::MetafileFont::Outline {
    writer.fonts.register_metafile_face(
      &run.font_face,
      metafile_font,
      office_text_spacing,
      || writer.refs.alloc(),
    )?
  } else if let Some(font) = windows_vector_font {
    writer
      .fonts
      .register_windows_vector_face(&run.font_face, font, office_text_spacing, || {
        writer.refs.alloc()
      })?
  } else if let Some(index) = run.font_face.powerpoint_pdf_alias
    && powerpoint
  {
    writer
      .fonts
      .register_powerpoint_embedded_face(&run.font_face, index, || writer.refs.alloc())?
  } else {
    // PowerPoint stores integer PDF widths for both simple and CID fonts.
    // Use the same widths for TJ compensation so coincident glyphs stay at
    // one origin even in readers that round nominal widths internally.
    let widths = if office_text_spacing
      && emf_text
        .is_some_and(|t| !matches!(t.encoding, super::metafile::EmfTextEncoding::Driver { .. }))
    {
      GlyphWidths::RecordedGdi
    } else {
      GlyphWidths::from(office_text_spacing || powerpoint)
    };
    writer
      .fonts
      .register_text_face(&run.font_face, widths, font_names, || writer.refs.alloc())?
  };
  let word_winansi_control = if word_winansi_control.is_some()
    && writer
      .fonts
      .enable_word_winansi(handle, || writer.refs.alloc())?
  {
    word_winansi_control
  } else {
    None
  };
  let (resource_name, font_id) = if word_winansi_control.is_some() {
    writer.fonts.word_winansi_resource(handle)?
  } else {
    writer.fonts.resource(handle)?
  };
  let resource_name = resource_name.to_vec();
  writer.resources.register_font(&resource_name, font_id);
  let baseline_y = baseline_device_coordinates
    .or(device_coordinates)
    // Word maps the record's initial origin to the PDF device once. Its
    // vertical text displacements remain in 600-DPI font coordinates.
    .map(|device| {
      device
        .map_point(0.0, portion.baseline_y - upright_run_offset_pt)
        .1
        + upright_run_offset_pt
    })
    .unwrap_or(portion.baseline_y);
  let word_fixed_output = writer.options.is_word_fixed_output();
  let powerpoint_device = device_coordinates.filter(|_| powerpoint);
  // On a CP936 printer, PowerPoint and GDI TextOut measure WinAnsi lead
  // bytes with the face's missing-glyph width. The visible glyph still
  // comes from the Unicode cmap. Unicode text arrays use normal CID widths.
  let winansi_lead_width = if emf_text.map_or(powerpoint_device.is_some(), |t| {
    t.encoding == super::metafile::EmfTextEncoding::WinAnsi
  }) && office_text_spacing
    && writer.options.windows_ansi_code_page == Some(936)
    && !semantic_text.is_ascii()
    && semantic_text.chars().all(|ch| ch <= '\u{ff}')
  {
    Some(
      writer
        .fonts
        .register_glyph(handle, 0, None)?
        .natural_advance_pdf_units,
    )
  } else {
    None
  };
  let office_output_font_size_pt = powerpoint_device
    .filter(|_| office_text_spacing)
    .map(|device| device.map_font_height_at_baseline(portion.baseline_y, run.font_size_pt))
    .filter(|size| *size > 0.0)
    .unwrap_or(run.font_size_pt);
  // A heavy Regular face can receive a PDF text stroke even when GDI
  // uses its original outlines and advances. Keep this out of shaping.
  let bold = run.font_face.synthetic_bold
    || (powerpoint_bold && writer.fonts.powerpoint_heavy_regular(handle));
  let synthesis = DirectTextSynthesis {
    // PowerPoint uses the same simulated weight in visible text and in the
    // transparent search text accompanying a separately painted outline.
    bold: (powerpoint
      || matches!(
        kind,
        PreparedTextRunKind::Ordinary | PreparedTextRunKind::TransparentPrivateUse
      ))
      && bold
      && (!word_fixed_output || writer.fonts.word_synthetic_bold_stroke(handle)),
    italic: run.font_face.synthetic_italic && emf_text.is_none(),
    color,
    stroke_width_pt: DirectTextSynthesis::stroke_width(
      office_output_font_size_pt,
      writer.options.office_fixed_output_kind().is_some(),
      emf_text.is_some(),
    ),
    baseline_y,
  };
  if kind != PreparedTextRunKind::Ordinary {
    content.save_state();
    set_alpha(
      content,
      writer.resources,
      writer.refs,
      synthesis.bold.then_some(0),
      Some(0),
    )?;
    // Word fixed output carries outlined DrawingML text in a separate,
    // transparent black text object. Its visible vector paint remains wholly
    // independent; preserving black here keeps extracted text-style state
    // stable across differently coloured outlines.
    set_prepared_fill_rgb(content, color);
  }
  synthesis.begin(content);
  // PowerPoint strokes simulated bold text in the PDF's native y-up
  // coordinates. Flipping at each glyph is algebraically equivalent,
  // but some rasterizers then resolve the two stroke edges differently.
  let bottom_up = synthesis.bold && powerpoint_device.is_some();
  if let Some(transform) = emf_text {
    // The recording serializes text and paths in the same y-up space.
    content
      .save_state()
      .transform([1., 0., 0., -1., 0., transform.height]);
  } else if bottom_up {
    content.transform([1., 0., 0., -1., 0., writer.page_height_pt]);
  }
  let mut segment_start = 0usize;
  let mut consumed_advance_em = 0.0f32;
  let mut consumed_y_advance_em = 0.0f32;
  while segment_start < glyphs.len() {
    let ordinary = kind == PreparedTextRunKind::Ordinary;
    let mut segment = next_glyph_segment(semantic_text, glyphs, segment_start, ordinary);
    // Splitting a GDI advance array restarts the printer's integer TJ
    // corrections. Keep the entire contiguous run in one ActualText span
    // when the reader could merge narrow repeated glyphs as overprint.
    if emf_text.is_some()
      && office_text_spacing
      && ordinary
      && segment_start == 0
      && segment.end < glyphs.len()
      && glyphs
        .windows(2)
        .all(|g| g[0].text_range.end == g[1].text_range.start)
    {
      segment = GlyphSegment {
        end: glyphs.len(),
        actual_text_range: Some(
          glyphs[0].text_range.start..glyphs[glyphs.len() - 1].text_range.end,
        ),
      };
    }
    let actual_text = segment
      .actual_text_range
      .as_ref()
      .map(|range| {
        semantic_text
          .get(range.clone())
          .ok_or_else(|| PdfError::Writer("ActualText cluster has an invalid range".to_string()))
      })
      .transpose()?;
    let x_pt = scaled_text_x(
      portion.x_pt,
      run.x_offset_pt + consumed_advance_em * run.font_size_pt,
      horizontal_scale,
    )?;
    let glyph_context = GlyphWriteContext {
      emf_text: emf_text.map(|t| t.synthesized(run.font_face.synthetic_italic)),
      bottom_up,
      office_page_height_pt: (device_coordinates.is_some() || excel_printer_cells)
        .then_some(writer.page_height_pt),
      powerpoint_advance_origin: powerpoint_device
        .filter(|_| office_text_spacing)
        .map(|device| device.horizontal_text_origin(x_pt)),
      winansi_lead_width,
      office_text_spacing,
      office_output_font_size_pt,
      word_leader_spacing_scale,
      source: semantic_text,
      baseline_y,
      font_size_pt: run.font_size_pt,
      horizontal_scale,
      font_horizontal_scale,
      resource_name: &resource_name,
      handle,
      rendering_mode: synthesis.rendering_mode(),
      word_winansi_control,
    };
    let x_pt = device_coordinates
      .map(|device| device.map_point(x_pt, 0.0).0)
      .unwrap_or(x_pt);
    consumed_advance_em += write_positioned_glyph_segment(
      content,
      PositionedGlyphSegment {
        glyphs: &glyphs[segment_start..segment.end],
        actual_text,
        x_pt,
      },
      &glyph_context,
      &mut consumed_y_advance_em,
      writer,
    )?;
    segment_start = segment.end;
  }
  if emf_text.is_some() {
    content.restore_state();
  }
  synthesis.end(content);
  if kind != PreparedTextRunKind::Ordinary {
    content.restore_state();
  }
  Ok(())
}

fn wordprocessing_unresolved_path_gradient(gradient: &common::GradientFill<'static>) -> bool {
  gradient.definition_bounds.is_none()
    && gradient.path.as_ref().is_some_and(|path| {
      matches!(
        path.kind,
        common::GradientPathKind::Circle | common::GradientPathKind::Rectangle
      ) && path.context == common::GradientPathContext::WordprocessingText
        && !path.mirror_tile
    })
}

fn wordprocessing_unresolved_glyph_bounds_gradient(
  gradient: &common::GradientFill<'static>,
  options: &common::PdfGlyphOutlineOptions,
) -> bool {
  wordprocessing_unresolved_path_gradient(gradient)
    || (options.wordprocessing_unscaled_linear_fill
      && gradient.definition_bounds.is_none()
      && gradient.line.is_none()
      && gradient.path.is_none()
      && !gradient.scaled)
}

fn wordprocessing_gradient_glyph_path_bounds(
  text: &super::paint::PaintText<'_>,
) -> Result<Option<common::Rect>> {
  let Some(options) = text.item.style.pdf_glyph_outline_options.as_ref() else {
    return Ok(None);
  };
  let Some(common::Fill::Gradient(gradient)) = options.fill.as_ref() else {
    return Ok(None);
  };
  if !wordprocessing_unresolved_glyph_bounds_gradient(gradient, options) {
    return Ok(None);
  }
  let mut union: Option<common::Rect> = None;
  for portion in &text.portions {
    if matches!(portion.kind, super::paint::PaintTextPortionKind::Tab) {
      continue;
    }
    let Some(glyph_runs) = portion.glyphs.as_ref() else {
      continue;
    };
    let font_runs = super::paint::merge_variation_selector_font_runs(glyph_runs, &text.item.text);
    for run in font_runs.as_ref() {
      let path = build_glyph_outline_path(
        run,
        GlyphOutlinePlacement {
          anchor_x_pt: portion.x_pt,
          run_x_offset_pt: run.x_offset_pt,
          baseline_y_pt: portion.baseline_y,
          horizontal_scale: text.item.style.horizontal_scale.unwrap_or(1.0),
          vertical_scale: 1.0,
        },
        options.transform,
        options.text_warp.as_deref(),
        false,
        None,
      )?;
      let Some(bounds) = path.paint_bounds() else {
        continue;
      };
      union = Some(match union {
        None => bounds,
        Some(existing) => {
          let left = existing.origin.x.0.min(bounds.origin.x.0);
          let top = existing.origin.y.0.min(bounds.origin.y.0);
          let right = (existing.origin.x.0 + existing.size.width.0)
            .max(bounds.origin.x.0 + bounds.size.width.0);
          let bottom = (existing.origin.y.0 + existing.size.height.0)
            .max(bounds.origin.y.0 + bounds.size.height.0);
          common::Rect {
            origin: common::Point {
              x: common::Pt(left),
              y: common::Pt(top),
            },
            size: common::Size {
              width: common::Pt(right - left),
              height: common::Pt(bottom - top),
            },
          }
        }
      });
    }
  }
  Ok(union)
}

fn write_prepared_glyph_outline_run(
  content: &mut Content,
  text: &super::paint::PaintText<'_>,
  portion: &super::paint::PaintTextPortion,
  run: &super::paint::PaintGlyphFontRun,
  word_gradient_path_bounds: Option<common::Rect>,
  rotation: Option<PdfTransform>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<bool> {
  let options = text.item.style.pdf_glyph_outline_options.as_ref();
  let semantic_text_overlay = options.is_some_and(|options| options.semantic_text_overlay);
  let powerpoint = writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Pptx);
  let gdi_bold = run.font_face.synthetic_bold
    && powerpoint
    && options.is_some_and(|options| options.gdi_synthetic_bold)
    && run.glyphs.iter().any(|glyph| {
      writer
        .fonts
        .synthetic_outlines
        .get(&run.font_face, glyph.glyph_id)
        .is_some_and(|path| !path.is_empty())
    });
  let stroke = resolved_glyph_outline_stroke(
    &text.item.style,
    run.font_size_pt,
    run.font_face.synthetic_bold && !gdi_bold,
    powerpoint,
  )?;
  let mut path = build_glyph_outline_path(
    run,
    GlyphOutlinePlacement {
      anchor_x_pt: portion.x_pt,
      run_x_offset_pt: run.x_offset_pt,
      baseline_y_pt: portion.baseline_y,
      horizontal_scale: text.item.style.horizontal_scale.unwrap_or(1.0),
      // Font family, weight and em size do not imply a vertical stretch.
      // Authored outline transforms are applied separately below.
      vertical_scale: 1.0,
    },
    options.and_then(|options| options.transform),
    options.and_then(|options| options.text_warp.as_deref()),
    stroke
      .as_ref()
      .is_some_and(|stroke| stroke.office_round_dots),
    gdi_bold.then_some(&mut writer.fonts.synthetic_outlines),
  )?;
  if path.is_empty() {
    return Ok(semantic_text_overlay);
  }
  // Legacy w:outline uses a plain printer pen. DrawingML fills, transformed
  // outlines and searchable overlays retain their own coordinate systems.
  if options.is_some_and(|options| {
    options.wordprocessing_outline
      && !options.semantic_text_overlay
      && options.outline_stroke.is_some()
      && options.outline_fill.is_none()
      && options.transform.is_none()
      && options.text_warp.is_none()
  }) && let Some(device) = text_device_coordinates(text, writer)
  {
    path.realize_word_contours(device);
  } else if text.item.style.gdiplus_label {
    // This path is already in page points. Round the bottom-up values
    // written by Office, including both cubic controls.
    path.map_points(|p| {
      p.x.0 = emf::pdf(p.x.0);
      p.y.0 = emf::pdf(writer.page_height_pt - p.y.0);
    });
    content
      .save_state()
      .transform([1., 0., 0., -1., 0., writer.page_height_pt]);
  }

  for shadow in options
    .into_iter()
    .flat_map(|options| options.vml_text_shadows())
  {
    let Some(shadow_path) = path.vml_shadowed(shadow) else {
      continue;
    };
    write_glyph_outline_fill(
      content,
      GlyphOutlinePaintContext {
        text,
        portion,
        font_size_pt: run.font_size_pt,
        options: None,
        word_gradient_path_bounds: None,
      },
      &shadow_path,
      &common::Fill::Solid(shadow.color),
      writer,
    )?;
  }

  let fallback;
  let fill = if let Some(fill) = options.and_then(|options| options.fill.as_ref()) {
    fill
  } else {
    fallback = fallback_glyph_fill(&text.item.style);
    &fallback
  };
  let paint_context = GlyphOutlinePaintContext {
    text,
    portion,
    font_size_pt: run.font_size_pt,
    options,
    word_gradient_path_bounds,
  };
  write_glyph_outline_fill(content, paint_context, &path, fill, writer)?;
  if text.item.style.gdiplus_label {
    content.restore_state();
  }

  if let Some(stroke) = stroke.as_ref() {
    write_glyph_outline_stroke(content, paint_context, &path, stroke, writer)?;
  }

  // PowerPoint emits the text accompanying a glyph brush only if the
  // contour reaches the slide. A partially visible contour keeps the entire
  // font run, including glyphs that are individually outside the page.
  let authored_outline = stroke.is_some()
    && (text.item.style.outline_color.is_some()
      || options.is_some_and(|options| options.outline_stroke.is_some()));
  let brush_painted = matches!(
    fill,
    common::Fill::Gradient(_) | common::Fill::Pattern(_) | common::Fill::Texture(_)
  ) || authored_outline
    || options.is_some_and(|options| options.image_fill.is_some());
  if !semantic_text_overlay || !powerpoint || !brush_painted {
    return Ok(semantic_text_overlay);
  }
  if glyph_outline_intersects_view(&path, rotation, writer.group_bounds) {
    return Ok(true);
  }
  Ok(stroke.is_some_and(|stroke| {
    path
      .expanded_stroke(&stroke.style)
      .map_or(true, |expanded| {
        glyph_outline_intersects_view(&expanded, rotation, writer.group_bounds)
      })
  }))
}

fn glyph_outline_intersects_view(
  path: &super::direct_glyph::DirectOutlinePath,
  rotation: Option<PdfTransform>,
  view: [f32; 4],
) -> bool {
  let rotation = rotation.map_or(kurbo::Affine::IDENTITY, |matrix| {
    kurbo::Affine::new(matrix.map(f64::from))
  });
  let [left, top, right, bottom] = view.map(f64::from);
  let view = kurbo::Rect::new(left, top, right, bottom);
  if let Some(common::PathCommand::MoveTo(point)) = path.commands().first() {
    let point = rotation * kurbo::Point::new(f64::from(point.x.0), f64::from(point.y.0));
    if left < point.x && point.x < right && top < point.y && point.y < bottom {
      return true;
    }
  }
  path.paint_bounds().is_some_and(|bounds| {
    let x = f64::from(bounds.origin.x.0);
    let y = f64::from(bounds.origin.y.0);
    let bounds = kurbo::Rect::new(
      x,
      y,
      x + f64::from(bounds.size.width.0),
      y + f64::from(bounds.size.height.0),
    );
    view.intersect(rotation.transform_rect_bbox(bounds)).area() > 0.0
  })
}

#[derive(Clone, Copy)]
struct GlyphOutlinePaintContext<'a, 'text> {
  text: &'a super::paint::PaintText<'text>,
  portion: &'a super::paint::PaintTextPortion,
  font_size_pt: f32,
  options: Option<&'a common::PdfGlyphOutlineOptions>,
  word_gradient_path_bounds: Option<common::Rect>,
}

fn resolved_glyph_outline_gradient(
  gradient: &common::GradientFill<'static>,
  bounds: common::Rect,
) -> common::GradientFill<'static> {
  let mut gradient = gradient.clone();
  let unresolved = gradient.definition_bounds.is_none();
  gradient.definition_bounds.get_or_insert(bounds);
  if let Some(path) = &mut gradient.path
    && unresolved
  {
    path.transform = common::bind_path_transform_to_bounds(path.transform, bounds);
    if path.kind == common::GradientPathKind::Circle {
      *path = common::office_circle_gradient_path(*path);
    }
  }
  gradient
}

fn write_glyph_outline_fill(
  content: &mut Content,
  context: GlyphOutlinePaintContext<'_, '_>,
  path: &super::direct_glyph::DirectOutlinePath,
  fill: &common::Fill<'static>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  let GlyphOutlinePaintContext {
    text,
    portion,
    font_size_pt,
    options,
    word_gradient_path_bounds,
  } = context;
  if let Some(images) = options.and_then(|options| options.image_fill.as_deref()) {
    content.save_state();
    append_path_commands(content, path.commands());
    content.clip_even_odd().end_path();
    for image in images {
      write_prepared_image(
        content,
        &super::paint::image_item_from_common(image),
        writer,
      )?;
    }
    content.restore_state();
    return Ok(());
  }
  match fill {
    common::Fill::None => Ok(()),
    common::Fill::Solid(color) => paint_solid_glyph_fill(content, path, *color, writer, true),
    common::Fill::Gradient(gradient) => {
      let bounds = match (word_gradient_path_bounds, options) {
        (Some(bounds), Some(options))
          if wordprocessing_unresolved_glyph_bounds_gradient(gradient, options) =>
        {
          bounds
        }
        _ => outlined_glyph_paint_bounds(text, portion, font_size_pt, options)?,
      };
      let gradient = resolved_glyph_outline_gradient(gradient, bounds);
      // VML's containing block maps the brush; it does not clip the textpath.
      // A custom envelope may extend far beyond that definition rectangle.
      // Keep the brush transform while rasterizing its visible paint region,
      // including the gradient's padded edge color outside the host box.
      let mut raster_bounds = bounds;
      if options
        .and_then(|options| options.text_warp.as_deref())
        .is_some_and(|warp| warp.vml_fit_path.is_some())
        && let Some(paint) = path.paint_bounds()
      {
        let left = bounds.origin.x.0;
        let top = bounds.origin.y.0;
        let right = left + bounds.size.width.0;
        let bottom = top + bounds.size.height.0;
        let paint_right = paint.origin.x.0 + paint.size.width.0;
        let paint_bottom = paint.origin.y.0 + paint.size.height.0;
        if paint.origin.x.0 < left
          || paint.origin.y.0 < top
          || paint_right > right
          || paint_bottom > bottom
        {
          // group_bounds is the physical page expressed in the active local
          // coordinate system. Clipping here bounds memory without rebinding
          // the brush or losing transformed-group paint.
          let [view_left, view_top, view_right, view_bottom] = writer.group_bounds;
          let left = left.min(paint.origin.x.0).max(view_left);
          let top = top.min(paint.origin.y.0).max(view_top);
          let right = right.max(paint_right).min(view_right);
          let bottom = bottom.max(paint_bottom).min(view_bottom);
          if right <= left || bottom <= top {
            return Ok(());
          }
          raster_bounds = common::Rect {
            origin: common::Point {
              x: common::Pt(left),
              y: common::Pt(top),
            },
            size: common::Size {
              width: common::Pt(right - left),
              height: common::Pt(bottom - top),
            },
          };
        }
      }
      match writer.resources.gradients.register_pattern(
        &gradient,
        bounds,
        raster_bounds,
        Some(path.commands()),
        writer.refs,
      )? {
        RegisteredGradientPattern::Solid(color) => {
          paint_solid_glyph_fill(content, path, color, writer, true)
        }
        RegisteredGradientPattern::Pattern { name, opacity } => {
          content.save_state();
          apply_gradient_opacity(content, writer.resources, writer.refs, opacity)?;
          content
            .set_fill_color_space(Name(b"Pattern"))
            .set_fill_pattern(std::iter::empty(), Name(&name));
          append_path_commands(content, path.commands());
          content.fill_even_odd().restore_state();
          Ok(())
        }
        RegisteredGradientPattern::Raster(image) => write_raster_gradient_pattern(
          content,
          image,
          TilingPatternWriter {
            page_height_pt: writer.page_height_pt,
            patterns: &mut *writer.patterns,
            resources: &mut *writer.resources,
            images: &mut *writer.images,
            refs: &mut *writer.refs,
          },
          path.commands(),
          true,
        ),
      }
    }
    common::Fill::Pattern(pattern) => {
      let bounds = outlined_glyph_paint_bounds(text, portion, font_size_pt, options)?;
      write_tiling_pattern_fill(
        content,
        *pattern,
        bounds.origin,
        TilingPatternWriter {
          page_height_pt: writer.page_height_pt,
          resources: &mut *writer.resources,
          patterns: &mut *writer.patterns,
          images: &mut *writer.images,
          refs: &mut *writer.refs,
        },
        |content| append_path_commands(content, path.commands()),
        true,
      )
    }
    common::Fill::Texture(texture) => write_texture_fill(content, texture, writer, |content| {
      append_path_commands(content, path.commands());
    }),
    common::Fill::Theme(_) => unsupported("unresolved theme outlined glyph fills"),
    common::Fill::Image { .. } => unsupported("unresolved image outlined glyph fills"),
  }
}

fn paint_solid_glyph_fill(
  content: &mut Content,
  path: &super::direct_glyph::DirectOutlinePath,
  color: common::Color,
  writer: &mut PreparedPageWriter<'_>,
  even_odd: bool,
) -> Result<()> {
  content.save_state();
  set_alpha(content, writer.resources, writer.refs, None, Some(color.a))?;
  set_fill_color(content, color);
  append_path_commands(content, path.commands());
  if even_odd {
    content.fill_even_odd();
  } else {
    content.fill_nonzero();
  }
  content.restore_state();
  Ok(())
}

fn write_glyph_outline_stroke(
  content: &mut Content,
  context: GlyphOutlinePaintContext<'_, '_>,
  path: &super::direct_glyph::DirectOutlinePath,
  stroke: &ResolvedGlyphOutlineStroke,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  let GlyphOutlinePaintContext {
    text,
    portion,
    font_size_pt,
    options,
    word_gradient_path_bounds: _,
  } = context;
  match &stroke.paint {
    common::Fill::None => Ok(()),
    common::Fill::Solid(color) => {
      if glyph_stroke_uses_filled_geometry(&stroke.style) {
        let expanded = path.expanded_stroke(&stroke.style)?;
        if expanded.is_empty() {
          return Ok(());
        }
        paint_solid_glyph_fill(content, &expanded, *color, writer, false)
      } else {
        paint_solid_glyph_stroke(content, path, stroke, *color, writer)
      }
    }
    common::Fill::Gradient(gradient) => {
      let bounds = outlined_glyph_paint_bounds(text, portion, font_size_pt, options)?;
      let gradient = resolved_glyph_outline_gradient(gradient, bounds);
      let expanded = path.expanded_stroke(&stroke.style)?;
      if expanded.is_empty() {
        return Ok(());
      }
      match writer.resources.gradients.register_pattern(
        &gradient,
        bounds,
        bounds,
        Some(expanded.commands()),
        writer.refs,
      )? {
        RegisteredGradientPattern::Solid(color) => {
          if glyph_stroke_uses_filled_geometry(&stroke.style) {
            paint_solid_glyph_fill(content, &expanded, color, writer, false)
          } else {
            paint_solid_glyph_stroke(content, path, stroke, color, writer)
          }
        }
        RegisteredGradientPattern::Pattern { name, opacity } => {
          content.save_state();
          apply_gradient_opacity(content, writer.resources, writer.refs, opacity)?;
          content
            .set_fill_color_space(Name(b"Pattern"))
            .set_fill_pattern(std::iter::empty(), Name(&name));
          append_path_commands(content, expanded.commands());
          content.fill_nonzero().restore_state();
          Ok(())
        }
        RegisteredGradientPattern::Raster(image) => write_raster_gradient_pattern(
          content,
          image,
          TilingPatternWriter {
            page_height_pt: writer.page_height_pt,
            patterns: &mut *writer.patterns,
            resources: &mut *writer.resources,
            images: &mut *writer.images,
            refs: &mut *writer.refs,
          },
          expanded.commands(),
          false,
        ),
      }
    }
    common::Fill::Pattern(_) => unsupported("pattern outlined glyph strokes"),
    common::Fill::Theme(_) => unsupported("unresolved theme outlined glyph strokes"),
    common::Fill::Image { .. } | common::Fill::Texture(_) => {
      unsupported("image outlined glyph strokes")
    }
  }
}

fn glyph_stroke_uses_filled_geometry(stroke: &common::Stroke<'static>) -> bool {
  !matches!(stroke.compound, None | Some(common::StrokeCompound::Single))
}

fn office_round_sys_dot_glyph_stroke(stroke: &common::Stroke<'static>) -> bool {
  stroke.dash.is_none()
    && stroke.preset_dash == Some(common::StrokeDashPreset::SystemDot)
    && stroke.cap == Some(common::StrokeCap::Round)
    && matches!(stroke.compound, None | Some(common::StrokeCompound::Single))
    && stroke.dash_offset.0 == 0.0
}

fn paint_solid_glyph_stroke(
  content: &mut Content,
  path: &super::direct_glyph::DirectOutlinePath,
  stroke: &ResolvedGlyphOutlineStroke,
  color: common::Color,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  let mut pen = stroke.style.clone();
  pen.color = color;
  // PowerPoint leaves the PDF miter limit at its default (10) for stroked
  // glyphs. The authored limit still shapes the raster shadow and filled paths.
  if writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Pptx)
    && let Some(common::StrokeJoin::Miter { limit }) = &mut pen.join
  {
    *limit = None;
  }
  content.save_state();
  set_alpha(content, writer.resources, writer.refs, Some(color.a), None)?;
  if stroke.office_round_dots {
    // Word and PowerPoint use a zero-length round dot and a two-width gap.
    // Keep the positive-length fallback for consumers that expand the stroke.
    pen.dash = Some(vec![common::Pt(0.0), common::Pt(pen.width.0 * 2.0)]);
  }
  set_stroke(content, &pen);
  append_path_commands(content, path.commands());
  content.stroke().restore_state();
  Ok(())
}

fn outlined_glyph_paint_bounds(
  text: &super::paint::PaintText<'_>,
  portion: &super::paint::PaintTextPortion,
  font_size_pt: f32,
  options: Option<&common::PdfGlyphOutlineOptions>,
) -> Result<common::Rect> {
  let definition_width =
    options.map_or(common::Pt(portion.width_pt.max(font_size_pt)), |options| {
      options.unresolved_definition_width(common::Pt(portion.width_pt), common::Pt(font_size_pt))
    });
  let bounds = options
    .and_then(|options| options.text_warp.as_deref())
    .map(|warp| warp.paint_bounds)
    .unwrap_or(common::Rect {
      origin: common::Point {
        x: common::Pt(portion.x_pt),
        y: common::Pt(text.item.y_pt),
      },
      size: common::Size {
        width: definition_width,
        height: common::Pt(text.item.line_height_pt.max(font_size_pt)),
      },
    });
  if ![
    bounds.origin.x.0,
    bounds.origin.y.0,
    bounds.size.width.0,
    bounds.size.height.0,
  ]
  .into_iter()
  .all(f32::is_finite)
    || bounds.size.width.0 <= f32::EPSILON
    || bounds.size.height.0 <= f32::EPSILON
  {
    return Err(PdfError::Writer(
      "outlined glyph paint bounds must be finite and positive".to_string(),
    ));
  }
  Ok(bounds)
}

fn fallback_glyph_fill(style: &super::paint::TextStyle<'_>) -> common::Fill<'static> {
  common::Fill::Solid(common::Color {
    r: style.color.r,
    g: style.color.g,
    b: style.color.b,
    a: normalized_opacity_u8(style.opacity),
  })
}

struct ResolvedGlyphOutlineStroke {
  office_round_dots: bool,
  style: common::Stroke<'static>,
  paint: common::Fill<'static>,
}

fn resolved_glyph_outline_stroke(
  style: &super::paint::TextStyle<'_>,
  font_size_pt: f32,
  synthetic_bold: bool,
  powerpoint: bool,
) -> Result<Option<ResolvedGlyphOutlineStroke>> {
  let options = style.pdf_glyph_outline_options.as_ref();
  let mut stroke = options
    .and_then(|options| options.outline_stroke.clone())
    .or_else(|| {
      let color = style.outline_color?;
      (style.outline_width_pt > f32::EPSILON && style.outline_opacity > f32::EPSILON).then(|| {
        common::Stroke {
          width: common::Pt(style.outline_width_pt),
          color: common::Color {
            r: color.r,
            g: color.g,
            b: color.b,
            a: normalized_opacity_u8(style.outline_opacity),
          },
          ..Default::default()
        }
      })
    })
    .or_else(|| {
      synthetic_bold.then(|| common::Stroke {
        width: common::Pt(font_size_pt / 30.0),
        color: common::Color {
          r: style.color.r,
          g: style.color.g,
          b: style.color.b,
          a: normalized_opacity_u8(style.opacity),
        },
        ..Default::default()
      })
    });
  let Some(mut stroke) = stroke.take() else {
    return Ok(None);
  };
  if !stroke.width.0.is_finite() || stroke.width.0 <= f32::EPSILON {
    return Ok(None);
  }
  if !matches!(
    stroke.alignment,
    None | Some(common::StrokeAlignment::Center)
  ) {
    return Err(PdfError::DirectWriterUnsupported {
      feature: "inside-aligned outlined glyph strokes",
    });
  }
  let paint = options
    .and_then(|options| options.outline_fill.clone())
    .or_else(|| stroke.gradient.clone().map(common::Fill::Gradient))
    .or_else(|| stroke.pattern.map(common::Fill::Pattern))
    .unwrap_or(common::Fill::Solid(stroke.color));
  stroke.gradient = None;
  stroke.pattern = None;
  if matches!(paint, common::Fill::None)
    || matches!(paint, common::Fill::Solid(color) if color.a == 0)
  {
    return Ok(None);
  }
  Ok(Some(ResolvedGlyphOutlineStroke {
    office_round_dots: (powerpoint
      || options.is_some_and(|options| options.wordprocessing_outline))
      && office_round_sys_dot_glyph_stroke(&stroke),
    style: stroke,
    paint,
  }))
}

fn normalized_opacity_u8(opacity: f32) -> u8 {
  (opacity.clamp(0.0, 1.0) * f32::from(u8::MAX)).round() as u8
}

fn begin_semantic_only_text_clip(content: &mut Content, semantic_only: bool) -> bool {
  if !semantic_only {
    return false;
  }

  // A semantic carrier must retain its real font, glyph positioning, colour,
  // ToUnicode map, and structure ownership without contributing page ink.
  // Keep that state observable and suppress only its effective painted shape,
  // matching the source-backed legacy lowering. The clip is isolated because
  // clipping paths can only be intersected, not enlarged, within one graphics
  // state.
  content
    .save_state()
    .rect(-10_000.0, -10_000.0, 0.001, 0.001)
    .clip_nonzero()
    .end_path();
  true
}

fn begin_prepared_text_clip(
  content: &mut Content,
  clip: Option<&super::paint::PaintClipRect>,
  emf_height: Option<f32>,
) -> Result<bool> {
  let Some(clip) = clip else {
    return Ok(false);
  };
  if ![clip.x_pt, clip.y_pt, clip.width_pt, clip.height_pt]
    .into_iter()
    .all(f32::is_finite)
  {
    return Err(PdfError::Writer(
      "text clip rectangle contains a non-finite coordinate".to_string(),
    ));
  }
  if clip.width_pt <= 0.0 || clip.height_pt <= 0.0 {
    return Ok(false);
  }
  if let Some(height) = emf_height {
    // Serialize the clip in the same y-up space and precision as TextOut.
    let flip = [1., 0., 0., -1., 0., height];
    let [x, y, w, h] = [
      clip.x_pt,
      height - (clip.y_pt + clip.height_pt),
      clip.width_pt,
      clip.height_pt,
    ]
    .map(emf::pdf);
    content
      .save_state()
      .transform(flip)
      .rect(x, y, w, h)
      .clip_even_odd()
      .end_path()
      .transform(flip);
    return Ok(true);
  }
  content
    .save_state()
    .rect(clip.x_pt, clip.y_pt, clip.width_pt, clip.height_pt)
    .clip_nonzero()
    .end_path();
  Ok(true)
}

fn write_prepared_text_highlight(
  content: &mut Content,
  rect: &super::paint::PaintRect,
) -> Result<()> {
  if ![rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt]
    .into_iter()
    .all(f32::is_finite)
  {
    return Err(PdfError::Writer(
      "text highlight rectangle contains a non-finite coordinate".to_string(),
    ));
  }
  if rect.width_pt <= 0.0 || rect.height_pt <= 0.0 {
    return Ok(());
  }
  content.save_state();
  set_prepared_fill_rgb(content, rect.color);
  content
    .rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt)
    .fill_nonzero();
  content.restore_state();
  Ok(())
}

enum TextDecorationPaint {
  Stroke,
  UnderlineBand,
  DoubleUnderline { clip_bottom_pt: Option<f32> },
}

fn write_prepared_text_decoration(
  content: &mut Content,
  line: &super::paint::PaintStrokeLine,
  paint: TextDecorationPaint,
) -> Result<()> {
  if ![
    line.x1_pt,
    line.y1_pt,
    line.x2_pt,
    line.y2_pt,
    line.width_pt,
  ]
  .into_iter()
  .all(f32::is_finite)
    || line.width_pt <= 0.0
  {
    return Err(PdfError::Writer(
      "text decoration contains invalid line geometry".to_string(),
    ));
  }
  if matches!(paint, TextDecorationPaint::Stroke) {
    content.save_state();
    set_prepared_stroke_rgb(content, line.color);
    content
      .set_line_width(line.width_pt)
      .set_line_cap(LineCapStyle::ButtCap)
      .set_line_join(LineJoinStyle::MiterJoin)
      .set_dash_pattern(std::iter::empty(), 0.0)
      .move_to(line.x1_pt, line.y1_pt)
      .line_to(line.x2_pt, line.y2_pt)
      .stroke()
      .restore_state();
    return Ok(());
  }
  use ooxmlsdk_layout::units::{
    OFFICE_FIXED_OUTPUT_DPI, POINTS_PER_INCH, quantize_points_to_office_print_grid,
  };
  let quantize = quantize_points_to_office_print_grid;
  let dot_pt = POINTS_PER_INCH / OFFICE_FIXED_OUTPUT_DPI;
  let thickness_pt = quantize(line.width_pt).max(dot_pt);
  let start_pt = line.x1_pt.min(line.x2_pt);
  let end_pt = line.x1_pt.max(line.x2_pt);
  let (left_pt, right_pt, top_pt, band_pt, second_top_pt) =
    if let TextDecorationPaint::DoubleUnderline { clip_bottom_pt } = paint {
      // Excel uses a band of half the printer pen's dot count, rounding up.
      // The pair extends one pen thickness on each side of the single-band top.
      let top_pt = line.y1_pt - thickness_pt;
      if clip_bottom_pt.is_some_and(|bottom| top_pt >= bottom) {
        return Ok(());
      }
      let thickness_dots = (thickness_pt / dot_pt).round();
      let band_pt = (thickness_dots / 2.0).ceil() * dot_pt;
      (
        quantize(start_pt),
        quantize(end_pt),
        top_pt,
        band_pt,
        Some(line.y1_pt + thickness_pt - band_pt),
      )
    } else {
      // Word lines and Excel GDI cell strings start at the OpenType underline top.
      (start_pt, end_pt, line.y1_pt, thickness_pt, None)
    };
  content.save_state();
  set_prepared_fill_rgb(content, line.color);
  let width_pt = right_pt - left_pt;
  content.rect(left_pt, top_pt, width_pt, band_pt);
  if let Some(second_top_pt) = second_top_pt {
    content.rect(left_pt, second_top_pt, width_pt, band_pt);
  }
  content.fill_nonzero().restore_state();
  Ok(())
}

#[derive(Clone, Copy, Debug)]
struct DirectTextSynthesis {
  bold: bool,
  italic: bool,
  color: super::paint::RgbColor,
  stroke_width_pt: f32,
  baseline_y: f32,
}

impl DirectTextSynthesis {
  fn stroke_width(size: f32, office: bool, metafile: bool) -> f32 {
    // Word and PowerPoint use one thirty-fifth of the realized PDF em.
    let width = size / if office { 35. } else { 30. };
    if metafile { emf::pdf(width) } else { width }
  }

  fn begin(self, content: &mut Content) {
    if !self.is_active() {
      return;
    }
    content.save_state();
    if self.bold {
      set_prepared_stroke_rgb(content, self.color);
      content.set_line_width(self.stroke_width_pt);
    }
    if self.italic {
      content.transform([
        1.0,
        0.0,
        -SYNTHETIC_ITALIC_SHEAR,
        1.0,
        self.baseline_y * SYNTHETIC_ITALIC_SHEAR,
        0.0,
      ]);
    }
  }

  fn end(self, content: &mut Content) {
    if self.is_active() {
      content.restore_state();
    }
  }

  fn is_active(self) -> bool {
    self.bold || self.italic
  }

  fn rendering_mode(self) -> TextRenderingMode {
    if self.bold {
      TextRenderingMode::FillStroke
    } else {
      TextRenderingMode::Fill
    }
  }
}

const SYNTHETIC_ITALIC_SHEAR: f32 = 1.0 / 3.0;

struct GlyphSegment {
  end: usize,
  actual_text_range: Option<std::ops::Range<usize>>,
}

fn next_glyph_segment(
  source: &str,
  glyphs: &[super::paint::PaintGlyph],
  start: usize,
  preserve_cluster_neighbors: bool,
) -> GlyphSegment {
  debug_assert!(start < glyphs.len());
  let mut end = glyph_cluster_end(glyphs, start);
  let mut has_multi_glyph_cluster = end > start + 1;
  let mut replacement = has_multi_glyph_cluster;
  let mut previous = start;
  let mut source_range = glyphs[start].text_range.clone();
  while end < glyphs.len() {
    let next_end = glyph_cluster_end(glyphs, end);
    // Each multi-glyph cluster already has its own replacement owner. Extend
    // that owner over an unprotected neighbor, but keep other replacement
    // owners separate (including consecutive justified extender clusters).
    if has_multi_glyph_cluster && next_end > end + 1 {
      break;
    }
    if !neighboring_glyph_clusters_need_replacement(
      source,
      glyphs,
      previous..end,
      end..next_end,
      preserve_cluster_neighbors,
    ) {
      break;
    }
    source_range.start = source_range.start.min(glyphs[end].text_range.start);
    source_range.end = source_range.end.max(glyphs[end].text_range.end);
    has_multi_glyph_cluster |= next_end > end + 1;
    previous = end;
    end = next_end;
    replacement = true;
  }
  if replacement {
    return GlyphSegment {
      end,
      actual_text_range: Some(source_range),
    };
  }

  while end < glyphs.len() {
    let next_end = glyph_cluster_end(glyphs, end);
    if next_end > end + 1
      || (next_end < glyphs.len()
        && neighboring_glyph_clusters_need_replacement(
          source,
          glyphs,
          end..next_end,
          next_end..glyph_cluster_end(glyphs, next_end),
          preserve_cluster_neighbors,
        ))
    {
      break;
    }
    end = next_end;
  }
  GlyphSegment {
    end,
    actual_text_range: None,
  }
}

fn glyph_cluster_end(glyphs: &[super::paint::PaintGlyph], start: usize) -> usize {
  let mut end = start + 1;
  while end < glyphs.len() && glyphs[end].text_range == glyphs[start].text_range {
    end += 1;
  }
  end
}

fn neighboring_glyph_clusters_need_replacement(
  source: &str,
  glyphs: &[super::paint::PaintGlyph],
  previous: std::ops::Range<usize>,
  next: std::ops::Range<usize>,
  preserve_cluster_neighbors: bool,
) -> bool {
  if adjacent_text_clusters_overlap(source, &glyphs[previous.end - 1], &glyphs[next.start]) {
    return true;
  }
  if preserve_cluster_neighbors
    && adjacent_narrow_repeated_glyphs(source, &glyphs[previous.end - 1], &glyphs[next.start])
  {
    return true;
  }
  if !preserve_cluster_neighbors || (previous.len() == 1 && next.len() == 1) {
    return false;
  }
  let previous = &glyphs[previous.start].text_range;
  let next = &glyphs[next.start].text_range;
  if previous.end != next.start && next.end != previous.start {
    return false;
  }
  let (Some(previous), Some(next)) = (source.get(previous.clone()), source.get(next.clone()))
  else {
    return false;
  };
  // The replacement bounds of a marked/decomposed cluster cover all of its
  // glyphs. A reader can suppress a neighboring equal scalar against those
  // bounds even when the cluster's base advance does not overlap it. Keep
  // both contiguous source owners in one replacement span. Invisible search
  // layers retain their separate, already established segmentation policy.
  previous
    .chars()
    .any(|ch| !ch.is_whitespace() && !ch.is_control() && next.contains(ch))
}

fn adjacent_text_clusters_overlap(
  source: &str,
  previous: &super::paint::PaintGlyph,
  next: &super::paint::PaintGlyph,
) -> bool {
  if (previous.text_range.end != next.text_range.start
    && next.text_range.end != previous.text_range.start)
    || previous.x_advance <= 0.0
    || next.x_advance <= 0.0
    || previous.y_advance != 0.0
    || next.y_advance != 0.0
    || previous.y_offset != next.y_offset
  {
    return false;
  }
  let distance = previous.x_advance + next.x_offset - previous.x_offset;
  if distance < 0.0 || distance >= previous.x_advance {
    return false;
  }
  // A positioned ligature can overlap a neighboring glyph with the same
  // leading Unicode scalar. Readers can mistake these distinct source
  // clusters for overprinted bold text and discard a character. Preserve
  // their contiguous source span as replacement text (PDF 1.7, 10.8.3),
  // retaining both original glyph positions and their ToUnicode mappings.
  let Some(previous) = source.get(previous.text_range.clone()) else {
    return false;
  };
  let Some(next) = source.get(next.text_range.clone()) else {
    return false;
  };
  let mut previous_chars = previous.chars();
  let mut next_chars = next.chars();
  let previous_first = previous_chars.next();
  let next_first = next_chars.next();
  // Ordinary single-character kerning already has one lossless CID mapping
  // per glyph. Replacement is needed for an overlapping ligature cluster,
  // whose glyph carries multiple source scalars. Unnecessary ActualText on
  // an invisible metafile search layer has no painted bounds for readers.
  previous_first.is_some()
    && previous_first == next_first
    && (previous_chars.next().is_some() || next_chars.next().is_some())
}

fn adjacent_narrow_repeated_glyphs(
  source: &str,
  previous: &super::paint::PaintGlyph,
  next: &super::paint::PaintGlyph,
) -> bool {
  if (previous.text_range.end != next.text_range.start
    && next.text_range.end != previous.text_range.start)
    || previous.glyph_id != next.glyph_id
    || previous.x_advance <= 0.0
    || next.x_advance <= 0.0
    || previous.y_advance != 0.0
    || next.y_advance != 0.0
    || previous.y_offset != next.y_offset
  {
    return false;
  }
  let distance = previous.x_advance + next.x_offset - previous.x_offset;
  // Poppler TextOutputDev's dupMaxPriDelta is 0.1 em: distinct authored
  // narrow characters can otherwise be discarded as fake bold/overprint.
  // PDF 1.7 §10.8.3 ActualText preserves their contiguous source owner while
  // retaining every original glyph, mapping and paint coordinate.
  if !(0.0..0.1).contains(&distance) {
    return false;
  }
  let (Some(previous), Some(next)) = (
    source.get(previous.text_range.clone()),
    source.get(next.text_range.clone()),
  ) else {
    return false;
  };
  let mut chars = previous.chars();
  let Some(ch) = chars.next() else {
    return false;
  };
  chars.next().is_none() && !ch.is_whitespace() && !ch.is_control() && previous == next
}

fn begin_actual_text(content: &mut Content, text: &str) {
  let mut marked = content.begin_marked_content_with_properties(Name(b"Span"));
  let mut properties = marked.properties();
  properties.actual_text(TextStr(text));
  properties.finish();
  marked.finish();
}

#[derive(Clone, Copy)]
struct GlyphWriteContext<'a> {
  emf_text: Option<emf::TextTransform<'a>>,
  bottom_up: bool,
  office_page_height_pt: Option<f32>,
  powerpoint_advance_origin: Option<common::fixed_output_device::TextAxisOrigin>,
  winansi_lead_width: Option<f32>,
  office_text_spacing: bool,
  office_output_font_size_pt: f32,
  word_leader_spacing_scale: Option<f32>,
  source: &'a str,
  baseline_y: f32,
  font_size_pt: f32,
  horizontal_scale: f32,
  font_horizontal_scale: f32,
  resource_name: &'a [u8],
  handle: super::direct_font::FontHandle,
  rendering_mode: TextRenderingMode,
  word_winansi_control: Option<u8>,
}

impl GlyphWriteContext<'_> {
  fn text_matrix(&self, x_pt: f32) -> [f32; 6] {
    if let Some(transform) = self.emf_text {
      return transform.matrix(x_pt, self.baseline_y, self.font_horizontal_scale);
    }
    let (x, y) = if let Some(height) = self.office_page_height_pt {
      // Office serializes these page-space origins to five significant
      // digits after measuring the PDF ordinate from the page bottom.
      // Rounding in page-top space can move hinted glyph edges by a pixel.
      use ooxmlsdk_layout::units::office_pdf_matrix_number;
      let x = office_pdf_matrix_number(x_pt);
      let y = office_pdf_matrix_number(height - self.baseline_y);
      if self.bottom_up {
        return [self.font_horizontal_scale, 0., 0., 1., x, y];
      }
      (x, height - y)
    } else {
      (x_pt, self.baseline_y)
    };
    [self.font_horizontal_scale, 0.0, 0.0, -1.0, x, y]
  }
}

struct PositionedGlyphSegment<'glyphs, 'text> {
  glyphs: &'glyphs [super::paint::PaintGlyph],
  actual_text: Option<&'text str>,
  x_pt: f32,
}

fn write_positioned_glyph_segment(
  content: &mut Content,
  segment: PositionedGlyphSegment<'_, '_>,
  context: &GlyphWriteContext<'_>,
  consumed_y_advance_em: &mut f32,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<f32> {
  let PositionedGlyphSegment {
    glyphs,
    actual_text,
    x_pt,
  } = segment;
  let requires_codepoint_mappings = writer.requires_codepoint_mappings;
  let requires_actual_text_for_private_use = writer.requires_actual_text_for_private_use;
  let excel_winansi = context.office_text_spacing
    && context.source.starts_with('\x7f')
    && context.source.is_ascii()
    && writer.options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Xlsx);
  let fonts = &mut *writer.fonts;
  if let Some(actual_text) = actual_text {
    let actual_text = without_nonprinting_controls(actual_text);
    let mut prepared = Vec::with_capacity(glyphs.len());
    for (index, glyph) in glyphs.iter().enumerate() {
      let semantic = glyph_semantic_text(context.source, glyph, excel_winansi)?;
      ensure_glyph_semantic_mapping_supported(
        &semantic,
        requires_codepoint_mappings,
        requires_actual_text_for_private_use,
        true,
      )?;
      let registered = if let Some(code) = context.word_winansi_control {
        fonts.register_word_winansi_control(context.handle, code)?
      } else {
        fonts.register_glyph(
          context.handle,
          glyph.glyph_id,
          (index == 0
            || glyph.text_range != glyphs[index - 1].text_range
            || requires_codepoint_mappings)
            .then_some(semantic.as_ref()),
        )?
      };
      prepared.push(PreparedGlyph { glyph, registered });
    }
    writer.uses_actual_text = true;
    begin_actual_text(content, &actual_text);
    let advance =
      write_registered_glyph_segment(content, &prepared, x_pt, context, consumed_y_advance_em)?;
    content.end_marked_content();
    return Ok(advance);
  }

  let mut compatible = Vec::new();
  let mut current_x_pt = x_pt;
  let mut total_advance_em = 0.0;
  for glyph in glyphs {
    let semantic = glyph_semantic_text(context.source, glyph, excel_winansi)?;
    // Isolating a blank private-use cell in its own text object can leave
    // a zero-width selection. A tagged bitmap already has a covering Span.
    let private_use_actual_text = !writer.structure_actual_text
      && private_use_requires_actual_text(&semantic, requires_actual_text_for_private_use);
    ensure_glyph_semantic_mapping_supported(
      &semantic,
      requires_codepoint_mappings,
      requires_actual_text_for_private_use,
      private_use_actual_text || writer.structure_actual_text,
    )?;
    let registered = if let Some(code) = context.word_winansi_control {
      fonts.register_word_winansi_control(context.handle, code)?
    } else {
      fonts.register_glyph(context.handle, glyph.glyph_id, Some(&semantic))?
    };
    let prepared = PreparedGlyph { glyph, registered };
    if registered.semantic_conflict || private_use_actual_text {
      let advance = write_registered_glyph_segment(
        content,
        &compatible,
        current_x_pt,
        context,
        consumed_y_advance_em,
      )?;
      compatible.clear();
      current_x_pt += advance * context.font_size_pt * context.horizontal_scale;
      total_advance_em += advance;

      writer.uses_actual_text = true;
      begin_actual_text(content, &semantic);
      let advance = write_registered_glyph_segment(
        content,
        std::slice::from_ref(&prepared),
        current_x_pt,
        context,
        consumed_y_advance_em,
      )?;
      content.end_marked_content();
      current_x_pt += advance * context.font_size_pt * context.horizontal_scale;
      total_advance_em += advance;
    } else {
      compatible.push(prepared);
    }
  }
  total_advance_em += write_registered_glyph_segment(
    content,
    &compatible,
    current_x_pt,
    context,
    consumed_y_advance_em,
  )?;
  Ok(total_advance_em)
}

fn glyph_semantic_text<'a>(
  source: &'a str,
  glyph: &super::paint::PaintGlyph,
  excel_winansi: bool,
) -> Result<Cow<'a, str>> {
  // Excel encodes an ASCII-only suffix with WinAnsi. Preserve the
  // unmapped glyph and advance, but give its CID the WinAnsi meaning.
  if excel_winansi && word_missing_winansi_control(glyph, source) == Some(0x7f) {
    return Ok(Cow::Borrowed("•"));
  }
  source
    .get(glyph.text_range.clone())
    .map(without_nonprinting_controls)
    .ok_or_else(|| PdfError::Writer("shaped glyph has an invalid text range".to_string()))
}

// Unicode UAX #9, section 2: Bidi_Control characters affect ordering, not
// visible glyphs. Their effect is already resolved by layout. Word fixed output
// omits their inkless glyphs and text mappings (tdf104649's nine RLMs).
// U+200B likewise only supplies a line-break opportunity (UAX #14): native
// stress012 retains all sixteen in the document, but none in the PDF text.
// Filter after shaping/layout so these controls still affect line placement.
fn is_nonprinting_control(character: char) -> bool {
  matches!(character, '\u{200b}' | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn without_nonprinting_controls(text: &str) -> Cow<'_, str> {
  if text.chars().any(is_nonprinting_control) {
    Cow::Owned(
      text
        .chars()
        .filter(|&ch| !is_nonprinting_control(ch))
        .collect(),
    )
  } else {
    Cow::Borrowed(text)
  }
}

fn glyph_contains_only_nonprinting_controls(
  source: &str,
  glyph: &super::paint::PaintGlyph,
) -> bool {
  source
    .get(glyph.text_range.clone())
    .is_some_and(|text| !text.is_empty() && text.chars().all(is_nonprinting_control))
}

fn without_nonprinting_control_glyphs<'a>(
  glyphs: &'a [super::paint::PaintGlyph],
  source: &str,
) -> Cow<'a, [super::paint::PaintGlyph]> {
  if !glyphs
    .iter()
    .any(|glyph| glyph_contains_only_nonprinting_controls(source, glyph))
  {
    return Cow::Borrowed(glyphs);
  }
  let mut visible: Vec<super::paint::PaintGlyph> = Vec::with_capacity(glyphs.len());
  let mut leading_x = 0.0;
  let mut leading_y = 0.0;
  for glyph in glyphs {
    if glyph_contains_only_nonprinting_controls(source, glyph) {
      if let Some(previous) = visible.last_mut() {
        previous.x_advance += glyph.x_advance;
        previous.y_advance += glyph.y_advance;
      } else {
        leading_x += glyph.x_advance;
        leading_y += glyph.y_advance;
      }
    } else {
      let mut glyph = glyph.clone();
      if visible.is_empty() {
        glyph.x_offset += leading_x;
        glyph.y_offset += leading_y;
        glyph.x_advance += leading_x;
        glyph.y_advance += leading_y;
      }
      visible.push(glyph);
    }
  }
  Cow::Owned(visible)
}

pub(super) fn ensure_glyph_semantic_mapping_supported(
  semantic: &str,
  requires_codepoint_mappings: bool,
  requires_actual_text_for_private_use: bool,
  actual_text_present: bool,
) -> Result<()> {
  if requires_codepoint_mappings
    && (semantic.is_empty()
      || semantic
        .chars()
        .any(|character| matches!(character as u32, 0x0000 | 0xfeff | 0xfffe)))
  {
    return unsupported("invalid glyph semantics in a Unicode-mapped PDF profile");
  }
  if !actual_text_present
    && private_use_requires_actual_text(semantic, requires_actual_text_for_private_use)
  {
    return unsupported("private-use glyph semantics in PDF/A-3a");
  }
  Ok(())
}

pub(super) fn private_use_requires_actual_text(semantic: &str, required: bool) -> bool {
  required && semantic.chars().any(super::paint::is_unicode_private_use)
}

#[derive(Clone, Copy)]
struct PreparedGlyph<'a> {
  glyph: &'a super::paint::PaintGlyph,
  registered: RegisteredGlyph,
}

// A horizontal CID font's TJ adjustments cannot move the baseline (ISO
// 32000-1, 9.4.3-9.4.4). Keep each equal-baseline span together and place the
// next span with Tm. Shaping uses y-up em coordinates; the page uses y-down
// points. Carry the pen advance across ActualText and CID-conflict boundaries.
fn write_registered_glyph_segment(
  content: &mut Content,
  glyphs: &[PreparedGlyph<'_>],
  x_pt: f32,
  context: &GlyphWriteContext<'_>,
  consumed_y_advance_em: &mut f32,
) -> Result<f32> {
  let mut start = 0;
  let mut total_advance_em = 0.0;
  while start < glyphs.len() {
    let baseline_em = *consumed_y_advance_em + glyphs[start].glyph.y_offset;
    let mut end = start;
    while end < glyphs.len() {
      let glyph = glyphs[end].glyph;
      if end > start && *consumed_y_advance_em + glyph.y_offset != baseline_em {
        break;
      }
      *consumed_y_advance_em += glyph.y_advance;
      end += 1;
    }
    let span_context = GlyphWriteContext {
      baseline_y: context.baseline_y - baseline_em * context.font_size_pt,
      ..*context
    };
    total_advance_em += write_horizontal_glyph_segment(
      content,
      &glyphs[start..end],
      x_pt + total_advance_em * context.font_size_pt * context.horizontal_scale,
      &span_context,
    )?;
    start = end;
  }
  Ok(total_advance_em)
}

fn write_horizontal_glyph_segment(
  content: &mut Content,
  glyphs: &[PreparedGlyph<'_>],
  x_pt: f32,
  context: &GlyphWriteContext<'_>,
) -> Result<f32> {
  if let Some(transform) = context
    .emf_text
    .filter(emf::TextTransform::uses_displacements)
  {
    return transform.write_displaced_glyphs(content, glyphs, x_pt, context);
  }
  if context.office_text_spacing && glyphs.iter().all(|glyph| glyph.glyph.x_offset == 0.0) {
    return Ok(write_office_horizontal_glyph_segment(
      content, glyphs, x_pt, context,
    ));
  }
  // PDF glyph-space uses the realized font width; source advances and marks
  // retain their independently measured physical positions.
  let advance_scale = context.horizontal_scale / context.font_horizontal_scale;
  let mut positioned = Vec::new();
  let mut encoded = Vec::with_capacity(glyphs.len() * 2);
  let mut adjustment_em = 0.0f32;
  let mut total_advance_em = 0.0;
  for prepared in glyphs {
    let glyph = prepared.glyph;
    let registered = prepared.registered;
    adjustment_em += glyph.x_offset * advance_scale;
    if adjustment_em.abs() > 1.0e-7 {
      if !encoded.is_empty() {
        positioned.push(PositionedTextItem::Show(std::mem::take(&mut encoded)));
      }
      positioned.push(PositionedTextItem::Adjust(
        -adjustment_em * PDF_TEXT_UNITS_PER_EM,
      ));
      adjustment_em = 0.0;
    }
    if context.word_winansi_control.is_none() {
      encoded.push((registered.cid >> 8) as u8);
    }
    encoded.push(registered.cid as u8);
    adjustment_em += glyph.x_advance * advance_scale
      - registered.natural_advance_pdf_units / PDF_TEXT_UNITS_PER_EM;
    adjustment_em -= glyph.x_offset * advance_scale;
    total_advance_em += glyph.x_advance;
  }
  if !encoded.is_empty() {
    positioned.push(PositionedTextItem::Show(encoded));
  }

  content
    .begin_text()
    .set_text_rendering_mode(context.rendering_mode)
    .set_font(Name(context.resource_name), context.font_size_pt)
    .set_text_matrix(context.text_matrix(x_pt));
  let mut show = content.show_positioned();
  let mut items = show.items();
  for item in &positioned {
    match item {
      PositionedTextItem::Show(bytes) => {
        items.show(Str(bytes));
      }
      PositionedTextItem::Adjust(amount) => {
        items.adjust(*amount);
      }
    }
  }
  items.finish();
  show.finish();
  content.end_text();
  Ok(total_advance_em)
}

const PDF_TEXT_UNITS_PER_EM: f32 = 1000.0;

fn write_office_horizontal_glyph_segment(
  content: &mut Content,
  glyphs: &[PreparedGlyph<'_>],
  x_pt: f32,
  context: &GlyphWriteContext<'_>,
) -> f32 {
  let widths = glyphs
    .iter()
    .map(|glyph| {
      context
        .winansi_lead_width
        .filter(|_| {
          matches!(
            context
              .source
              .get(glyph.glyph.text_range.clone())
              .and_then(|text| text.chars().next()),
            Some('\u{a0}'..='\u{fe}')
          )
        })
        .unwrap_or(glyph.registered.natural_advance_pdf_units)
    })
    .collect::<Vec<_>>();
  let positioning = if context
    .emf_text
    .is_some_and(|t| t.encoding == super::metafile::EmfTextEncoding::Ansi)
  {
    // ExtTextOutA has no per-cell corrections in the recording. Computing
    // Tc from shaped advances would reintroduce fractional width error.
    super::direct_word_text::OfficeTextPositioning::default()
  } else {
    let advances = glyphs
      .iter()
      .map(|glyph| {
        let advance = glyph.glyph.x_advance * context.font_size_pt * context.horizontal_scale;
        context
          .powerpoint_advance_origin
          .map_or(advance, |origin| origin.glyph_advance(advance))
      })
      .collect::<Vec<_>>();
    super::direct_word_text::OfficeTextPositioning::new(
      &widths,
      &advances,
      context.office_output_font_size_pt,
      context
        .word_leader_spacing_scale
        .unwrap_or(context.font_horizontal_scale),
      context.emf_text.and_then(|t| t.spacing_tolerance),
    )
  };
  let character_spacing = if context.emf_text.is_some()
    || context.word_leader_spacing_scale.is_some()
    || context.powerpoint_advance_origin.is_some()
  {
    super::direct_word_text::serialize_character_spacing(
      positioning.character_spacing_pt,
      context.powerpoint_advance_origin.is_some(),
    )
  } else {
    positioning.character_spacing_pt
  };
  content
    .begin_text()
    .set_text_rendering_mode(context.rendering_mode)
    .set_font(
      Name(context.resource_name),
      if context.emf_text.is_some() {
        emf::pdf(context.office_output_font_size_pt)
      } else {
        context.office_output_font_size_pt
      },
    )
    .set_char_spacing(character_spacing)
    .set_text_matrix(context.text_matrix(x_pt));
  let mut show = content.show_positioned();
  let mut items = show.items();
  let mut encoded = Vec::new();
  let mut adjustments = positioning.adjustments.into_iter().peekable();
  let mut total_advance = 0.0;
  for (index, glyph) in glyphs.iter().enumerate() {
    if context.word_winansi_control.is_none() {
      encoded.push((glyph.registered.cid >> 8) as u8);
    }
    encoded.push(glyph.registered.cid as u8);
    total_advance += glyph.glyph.x_advance;
    let adjustment = adjustments
      .next_if(|&(boundary, _)| boundary == index)
      .map_or(0, |(_, amount)| amount);
    // Preserve the printer's pen positions with the actual CID widths.
    let amount = adjustment as f32 + (glyph.registered.natural_advance_pdf_units - widths[index]);
    if amount != 0.0 && index + 1 != glyphs.len() {
      items.show(Str(&encoded));
      encoded.clear();
      items.adjust(amount);
    }
  }
  if !encoded.is_empty() {
    items.show(Str(&encoded));
  }
  items.finish();
  show.finish();
  // Text-state operators persist outside BT/ET; avoid carrying Tc into an
  // independently positioned drawing, semantic overlay or later exact run.
  content.set_char_spacing(0.0).end_text();
  total_advance
}

enum PositionedTextItem {
  Show(Vec<u8>),
  Adjust(f32),
}

fn direct_text_requires_glyph_outlines(style: &super::paint::TextStyle<'_>) -> bool {
  super::paint::text_requires_glyph_outlines(style)
}

fn ensure_ordinary_text_supported(text: &super::paint::PaintText<'_>) -> Result<()> {
  let style = &text.item.style;
  let outlined = direct_text_requires_glyph_outlines(style);
  let paints_glyphs = super::paint::text_emits_glyphs(style);
  if style.hidden {
    return unsupported("hidden text painting");
  }
  if !outlined
    && style.outline_color.is_some()
    && style.outline_width_pt > f32::EPSILON
    && style.outline_opacity > f32::EPSILON
  {
    return unsupported("text outline strokes");
  }
  let horizontal_scale = style.horizontal_scale.unwrap_or(1.0);
  if !horizontal_scale.is_finite() || horizontal_scale <= 0.0 {
    return Err(PdfError::Writer(
      "text horizontal scale must be finite and positive".to_string(),
    ));
  }
  let source = text.item.text.as_ref();
  for portion in &text.portions {
    if !valid_text_range(source, &portion.text_range) {
      return Err(PdfError::Writer(format!(
        "text portion range {:?} is invalid for {} UTF-8 bytes",
        portion.text_range,
        source.len()
      )));
    }
    match portion.kind {
      super::paint::PaintTextPortionKind::Tab => {
        if source.get(portion.text_range.clone()) != Some("\t") {
          return Err(PdfError::Writer(
            "tab text portion must cover exactly one tab character".to_string(),
          ));
        }
        continue;
      }
      super::paint::PaintTextPortionKind::Text
      | super::paint::PaintTextPortionKind::Field
      | super::paint::PaintTextPortionKind::Link => {}
    }
    if !paints_glyphs {
      continue;
    }
    let Some(runs) = &portion.glyphs else {
      return unsupported("text without resolved glyphs");
    };
    for run in runs {
      if !run.font_size_pt.is_finite() || run.font_size_pt <= 0.0 || !run.x_offset_pt.is_finite() {
        return Err(PdfError::Writer(
          "text run has invalid font metrics".to_string(),
        ));
      }
      for glyph in &run.glyphs {
        // OpenType glyph 0 is the font's drawable .notdef glyph. Keep its
        // shaped metrics and outline; missing-character coverage is reported
        // separately by the font audit, not a writer capability failure.
        if !glyph.x_advance.is_finite()
          || !glyph.x_offset.is_finite()
          || !glyph.y_offset.is_finite()
          || !glyph.y_advance.is_finite()
        {
          return Err(PdfError::Writer(
            "text glyph has non-finite metrics".to_string(),
          ));
        }
        if !valid_text_range(source, &glyph.text_range) || glyph.text_range.is_empty() {
          return Err(PdfError::Writer(format!(
            "glyph text range {:?} is invalid for {} UTF-8 bytes",
            glyph.text_range,
            source.len()
          )));
        }
      }
    }
  }
  Ok(())
}

fn scaled_text_x(anchor_x_pt: f32, unscaled_offset_pt: f32, horizontal_scale: f32) -> Result<f32> {
  let x_pt = horizontal_scale.mul_add(unscaled_offset_pt, anchor_x_pt);
  if !x_pt.is_finite() {
    return Err(PdfError::Writer(
      "scaled text origin is not finite".to_string(),
    ));
  }
  Ok(x_pt)
}

fn valid_text_range(text: &str, range: &std::ops::Range<usize>) -> bool {
  range.start <= range.end
    && range.end <= text.len()
    && text.is_char_boundary(range.start)
    && text.is_char_boundary(range.end)
}

fn write_prepared_rect(
  content: &mut Content,
  rect: &super::paint::RectItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  if let Some(fill) = rect.fill {
    match fill {
      super::paint::RectFill::Texture(texture) => {
        write_texture_fill(content, texture, writer, |content| {
          content.rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt);
        })?;
      }
      super::paint::RectFill::MetafileBrush(color) => {
        content.save_state();
        set_prepared_fill_rgb(content, color);
        let path =
          super::paint::metafile_rectangle(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt);
        append_path_commands(content, &path);
        content.fill_even_odd().restore_state();
      }
      super::paint::RectFill::Solid { color, opacity } => {
        content.save_state();
        set_alpha(
          content,
          writer.resources,
          writer.refs,
          None,
          Some(opacity_alpha(opacity)?),
        )?;
        set_prepared_fill_rgb(content, color);
        content
          .rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt)
          .fill_even_odd();
        content.restore_state();
      }
      super::paint::RectFill::Gradient(gradient) => write_gradient_fill(
        content,
        gradient,
        common::Rect {
          origin: common::Point {
            x: common::Pt(rect.x_pt),
            y: common::Pt(rect.y_pt),
          },
          size: common::Size {
            width: common::Pt(rect.width_pt),
            height: common::Pt(rect.height_pt),
          },
        },
        None,
        TilingPatternWriter {
          page_height_pt: writer.page_height_pt,
          patterns: &mut *writer.patterns,
          resources: &mut *writer.resources,
          images: &mut *writer.images,
          refs: &mut *writer.refs,
        },
        |content| {
          content.rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt);
        },
      )?,
      super::paint::RectFill::Pattern(pattern) => write_tiling_pattern_fill(
        content,
        *pattern,
        common::Point {
          x: common::Pt(rect.x_pt),
          y: common::Pt(rect.y_pt),
        },
        TilingPatternWriter {
          page_height_pt: writer.page_height_pt,
          resources: &mut *writer.resources,
          patterns: &mut *writer.patterns,
          images: &mut *writer.images,
          refs: &mut *writer.refs,
        },
        |content| {
          content.rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt);
        },
        true,
      )?,
    }
  }
  if let Some(stroke) = rect.stroke {
    content.save_state();
    set_alpha(
      content,
      writer.resources,
      writer.refs,
      Some(opacity_alpha(rect.stroke_opacity)?),
      None,
    )?;
    set_prepared_stroke_rgb(content, stroke.color);
    content
      .set_line_width(stroke.width_pt)
      .set_line_cap(LineCapStyle::ButtCap)
      .set_line_join(LineJoinStyle::MiterJoin)
      .set_dash_pattern(std::iter::empty(), 0.0)
      .rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt)
      .stroke();
    content.restore_state();
  }
  Ok(())
}

fn write_gradient_fill(
  content: &mut Content,
  gradient: &common::GradientFill<'static>,
  bounds: common::Rect,
  commands: Option<&[common::PathCommand]>,
  writer: TilingPatternWriter<'_>,
  append_clip_path: impl FnOnce(&mut Content),
) -> Result<()> {
  let TilingPatternWriter {
    resources,
    images,
    refs,
    ..
  } = writer;
  let registered = resources
    .gradients
    .register(gradient, bounds, commands, refs)?;
  content.save_state();
  match registered {
    RegisteredGradient::Solid(color) => {
      set_alpha(content, resources, refs, None, Some(color.a))?;
      set_fill_color(content, color);
      append_clip_path(content);
      content.fill_even_odd();
    }
    RegisteredGradient::Shading {
      name,
      opacity,
      rectangle,
    } => {
      apply_gradient_opacity(content, resources, refs, opacity)?;
      if let Some(rect) = rectangle {
        content.rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt);
      } else {
        append_clip_path(content);
      }
      content.clip_even_odd().end_path().shading(Name(&name));
    }
    RegisteredGradient::Pattern { name, opacity } => {
      apply_gradient_opacity(content, resources, refs, opacity)?;
      content
        .set_fill_color_space(Name(b"Pattern"))
        .set_fill_pattern(std::iter::empty(), Name(&name));
      append_clip_path(content);
      content.fill_even_odd();
    }
    RegisteredGradient::Raster(raster) if raster.local && !resources.local_pattern_origin => {
      let tile =
        writer
          .patterns
          .register_outline_gradient(raster, writer.page_height_pt, images, refs)?;
      paint_pattern_tile(content, &tile, resources, append_clip_path, true);
    }
    RegisteredGradient::Raster(raster) => {
      let registered = images.register(raster.image, || refs.alloc())?;
      resources.register_image(&registered.name, registered.id);
      append_clip_path(content);
      content
        .clip_even_odd()
        .end_path()
        .transform(raster.matrix)
        .x_object(Name(&registered.name));
    }
  }
  content.restore_state();
  Ok(())
}

fn write_brush_stroke(
  content: &mut Content,
  definition_bounds: common::Rect,
  commands: &[common::PathCommand],
  stroke: &common::Stroke<'static>,
  writer: TilingPatternWriter<'_>,
) -> Result<()> {
  // Office widens a patterned or gradient pen into a filled band. Anchor
  // the brush at the source geometry, before the expansion for caps and joins.
  let expanded =
    super::direct_glyph::DirectOutlinePath::from_commands(commands).expanded_stroke(stroke)?;
  if expanded.is_empty() {
    return Ok(());
  }
  if let Some(pattern) = stroke.pattern {
    let band = writer
      .patterns
      .slide_pattern_band(expanded.commands(), writer.page_height_pt);
    let outline = band
      .as_ref()
      .map_or(expanded.commands(), |path| path.as_slice());
    return write_tiling_pattern_fill(
      content,
      pattern,
      definition_bounds.origin,
      writer,
      |content| append_path_commands(content, outline),
      false,
    );
  }
  let gradient = stroke
    .gradient
    .as_ref()
    .ok_or_else(|| PdfError::Writer("missing stroke brush".into()))?;
  let TilingPatternWriter {
    resources,
    images,
    refs,
    ..
  } = writer;
  if resources.gradients.stroke_is_transparent(gradient)? {
    return Ok(());
  }
  let raster_bounds = expanded.paint_bounds().ok_or_else(|| {
    PdfError::Writer("expanded gradient stroke has no finite paint bounds".to_string())
  })?;

  match resources.gradients.register_pattern(
    gradient,
    definition_bounds,
    raster_bounds,
    Some(expanded.commands()),
    refs,
  )? {
    RegisteredGradientPattern::Solid(color) => {
      content.save_state();
      set_alpha(content, resources, refs, None, Some(color.a))?;
      set_fill_color(content, color);
      append_path_commands(content, expanded.commands());
      content.fill_nonzero().restore_state();
      Ok(())
    }
    RegisteredGradientPattern::Pattern { name, opacity } => {
      content.save_state();
      apply_gradient_opacity(content, resources, refs, opacity)?;
      content
        .set_fill_color_space(Name(b"Pattern"))
        .set_fill_pattern(std::iter::empty(), Name(&name));
      append_path_commands(content, expanded.commands());
      content.fill_nonzero().restore_state();
      Ok(())
    }
    RegisteredGradientPattern::Raster(image) => write_raster_gradient_pattern(
      content,
      image,
      TilingPatternWriter {
        resources,
        images,
        refs,
        ..writer
      },
      expanded.commands(),
      false,
    ),
  }
}

fn write_compound_stroke(
  content: &mut Content,
  commands: &[common::PathCommand],
  stroke: &common::Stroke<'static>,
  resources: &mut PageResources,
  refs: &mut RefAllocator,
) -> Result<()> {
  if stroke.color.a == 0 {
    return Ok(());
  }
  let source = super::direct_glyph::DirectOutlinePath::from_commands(commands);
  let mut solid = stroke.clone();
  solid.dash = None;
  solid.preset_dash = None;
  let expanded = source.expanded_stroke(&solid)?;
  if expanded.is_empty() {
    return Ok(());
  }

  content.save_state();
  if stroke.resolved_dash().is_some() {
    // Flat dash ends cut every compound band at the same centerline phase.
    // Intersect the full-width dash geometry with the solid parallel bands;
    // their gaps remain transparent, including with a translucent pen.
    let mut dashed = stroke.clone();
    dashed.compound = Some(common::StrokeCompound::Single);
    let dash_clip = source.expanded_stroke(&dashed)?;
    append_path_commands(content, dash_clip.commands());
    content.clip_nonzero().end_path();
  }
  set_alpha(content, resources, refs, None, Some(stroke.color.a))?;
  set_fill_color(content, stroke.color);
  append_path_commands(content, expanded.commands());
  content.fill_nonzero().restore_state();
  Ok(())
}

fn write_raster_gradient_pattern(
  content: &mut Content,
  raster: super::direct_path_gradient::RasterGradient,
  writer: TilingPatternWriter<'_>,
  commands: &[common::PathCommand],
  even_odd: bool,
) -> Result<()> {
  let TilingPatternWriter {
    resources,
    images,
    refs,
    ..
  } = writer;
  let registered = images.register(raster.image, || refs.alloc())?;
  resources.register_image(&registered.name, registered.id);
  content.save_state();
  append_path_commands(content, commands);
  if even_odd {
    content.clip_even_odd();
  } else {
    content.clip_nonzero();
  }
  content
    .end_path()
    .transform(raster.matrix)
    .x_object(Name(&registered.name))
    .restore_state();
  Ok(())
}

struct TilingPatternWriter<'a> {
  page_height_pt: f32,
  resources: &'a mut PageResources,
  patterns: &'a mut DirectPatternSet,
  images: &'a mut DirectImageSet,
  refs: &'a mut RefAllocator,
}

fn write_tiling_pattern_fill(
  content: &mut Content,
  pattern: common::PatternFill,
  origin: common::Point,
  writer: TilingPatternWriter<'_>,
  append_path: impl FnOnce(&mut Content),
  even_odd: bool,
) -> Result<()> {
  let registered = writer.patterns.register(
    pattern,
    origin.x.0,
    origin.y.0,
    (!writer.resources.local_pattern_origin).then_some(writer.page_height_pt),
    writer.images,
    writer.refs,
  )?;
  paint_pattern_tile(
    content,
    &registered,
    writer.resources,
    append_path,
    even_odd,
  );
  Ok(())
}

fn paint_pattern_tile(
  content: &mut Content,
  registered: &super::direct_pattern::RegisteredTilingPattern,
  resources: &mut PageResources,
  append_path: impl FnOnce(&mut Content),
  even_odd: bool,
) {
  resources.register_tiling_pattern(&registered.name, registered.id);
  content
    .save_state()
    .set_fill_color_space(Name(b"Pattern"))
    .set_fill_pattern(std::iter::empty(), Name(&registered.name));
  append_path(content);
  if even_odd {
    content.fill_even_odd();
  } else {
    content.fill_nonzero();
  }
  content.restore_state();
}

fn apply_gradient_opacity(
  content: &mut Content,
  resources: &mut PageResources,
  refs: &mut RefAllocator,
  opacity: GradientOpacity,
) -> Result<()> {
  match opacity {
    GradientOpacity::Opaque => Ok(()),
    GradientOpacity::Constant(alpha) => set_alpha(content, resources, refs, None, Some(alpha)),
    GradientOpacity::SoftMask { name } => {
      content.set_parameters(Name(&name));
      Ok(())
    }
  }
}

fn write_prepared_line(
  content: &mut Content,
  line: &super::paint::LineItem,
  resources: &mut PageResources,
  refs: &mut RefAllocator,
) -> Result<()> {
  content.save_state();
  let alpha = opacity_alpha(line.opacity)?;
  let fill_alpha = (line.kind == super::paint::LineItemKind::FilledRect).then_some(alpha);
  set_alpha(content, resources, refs, Some(alpha), fill_alpha)?;
  set_prepared_stroke_rgb(content, line.color);
  content
    .set_line_width(line.width_pt)
    .set_line_cap(match line.line_cap {
      super::paint::PaintLineCap::Butt => LineCapStyle::ButtCap,
      super::paint::PaintLineCap::Round => LineCapStyle::RoundCap,
      super::paint::PaintLineCap::Square => LineCapStyle::ProjectingSquareCap,
    })
    .set_line_join(LineJoinStyle::MiterJoin);
  if let Some(dash) = &line.dash {
    content.set_dash_pattern(dash.iter().copied(), line.dash_offset);
  } else {
    content.set_dash_pattern(std::iter::empty(), 0.0);
  }
  match line.kind {
    super::paint::LineItemKind::Stroke => {
      content
        .move_to(line.x1_pt, line.y1_pt)
        .line_to(line.x2_pt, line.y2_pt)
        .stroke();
    }
    super::paint::LineItemKind::FilledRect => {
      set_prepared_fill_rgb(content, line.color);
      content
        .move_to(line.x1_pt, line.y2_pt)
        .line_to(line.x1_pt, line.y1_pt)
        .line_to(line.x2_pt, line.y1_pt)
        .line_to(line.x2_pt, line.y2_pt)
        .close_path()
        .fill_even_odd_and_stroke();
    }
  }
  content.restore_state();
  Ok(())
}

fn prepared_polyline_bounds(path: &super::paint::PolylineItem<'_>) -> common::Rect {
  common::Rect {
    origin: common::Point {
      x: common::Pt(path.x_pt),
      y: common::Pt(path.y_pt),
    },
    size: common::Size {
      width: common::Pt(path.width_pt),
      height: common::Pt(path.height_pt),
    },
  }
}

fn write_texture_fill(
  content: &mut Content,
  texture: &common::TextureFill,
  writer: &mut PreparedPageWriter<'_>,
  append_path: impl FnOnce(&mut Content),
) -> Result<()> {
  let prepared = writer
    .image_policy
    .texture_direct(texture, writer.options)?;
  let pattern = writer.patterns.register_texture(
    texture,
    prepared,
    writer.page_height_pt,
    writer.images,
    writer.refs,
  )?;
  writer
    .resources
    .register_tiling_pattern(&pattern.name, pattern.id);
  content
    .save_state()
    .set_fill_color_space(Name(b"Pattern"))
    .set_fill_pattern(std::iter::empty(), Name(&pattern.name));
  append_path(content);
  content.fill_even_odd().restore_state();
  Ok(())
}

fn write_prepared_polyline_fill_only(
  content: &mut Content,
  path: &super::paint::PolylineItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  match path.fill {
    common::Fill::None => Ok(()),
    common::Fill::Solid(color) => {
      content.save_state();
      set_alpha(content, writer.resources, writer.refs, None, Some(color.a))?;
      set_fill_color(content, *color);
      append_prepared_polyline(content, path);
      content.fill_even_odd().restore_state();
      Ok(())
    }
    common::Fill::Gradient(gradient) => {
      let commands = path_commands_for_paint(path.commands, path.points, path.closed);
      write_gradient_fill(
        content,
        gradient,
        prepared_polyline_bounds(path),
        Some(commands.as_ref()),
        TilingPatternWriter {
          page_height_pt: writer.page_height_pt,
          patterns: &mut *writer.patterns,
          resources: &mut *writer.resources,
          images: &mut *writer.images,
          refs: &mut *writer.refs,
        },
        |content| append_prepared_polyline(content, path),
      )
    }
    common::Fill::Pattern(pattern) => write_tiling_pattern_fill(
      content,
      *pattern,
      common::Point {
        x: common::Pt(path.x_pt),
        y: common::Pt(path.y_pt),
      },
      TilingPatternWriter {
        page_height_pt: writer.page_height_pt,
        resources: &mut *writer.resources,
        patterns: &mut *writer.patterns,
        images: &mut *writer.images,
        refs: &mut *writer.refs,
      },
      |content| append_prepared_polyline(content, path),
      true,
    ),
    common::Fill::Theme(_) => unsupported("unresolved theme path fills"),
    common::Fill::Texture(texture) => write_texture_fill(content, texture, writer, |content| {
      append_prepared_polyline(content, path)
    }),
    common::Fill::Image { .. } => unsupported("image path fills"),
  }
}

fn write_prepared_polyline(
  content: &mut Content,
  path: &super::paint::PolylineItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  if path.commands.is_empty() && path.points.len() < 2 {
    return Ok(());
  }
  if let Some(stroke) = path.stroke
    && stroke.alignment == Some(common::StrokeAlignment::Inside)
  {
    // PDF centers S on its path. A doubled pen clipped to the closed caster
    // paints the authored inside width, including GDI PS_INSIDEFRAME art.
    // Keep fill and stroke separate so translucent outlines composite once.
    write_prepared_polyline_fill_only(content, path, writer)?;
    content.save_state();
    append_prepared_polyline(content, path);
    content.clip_even_odd().end_path();
    let mut centered = stroke.clone();
    centered.alignment = None;
    centered.width.0 *= 2.0;
    set_alpha(
      content,
      writer.resources,
      writer.refs,
      Some(stroke.color.a),
      None,
    )?;
    set_stroke(content, &centered);
    append_prepared_polyline(content, path);
    content.stroke().restore_state();
    return Ok(());
  }
  if let Some(stroke) = path.stroke
    && let Some(outline) =
      common::drawingml_triangle_stroke_outline(path.commands, path.points, path.closed, stroke)
  {
    write_prepared_polyline_fill_only(content, path, writer)?;
    content.save_state();
    set_alpha(
      content,
      writer.resources,
      writer.refs,
      None,
      Some(stroke.color.a),
    )?;
    set_fill_color(content, stroke.color);
    append_path_commands(content, &outline);
    content.fill_nonzero().restore_state();
    return Ok(());
  }
  if let Some(stroke) = path.stroke
    && stroke_is_compound(stroke)
  {
    write_prepared_polyline_fill_only(content, path, writer)?;
    let commands = path_commands_for_paint(path.commands, path.points, path.closed);
    write_compound_stroke(
      content,
      commands.as_ref(),
      stroke,
      writer.resources,
      writer.refs,
    )?;
    return Ok(());
  }
  if let Some(stroke) = path.stroke
    && (stroke.gradient.is_some() || stroke.pattern.is_some())
  {
    write_prepared_polyline_fill_only(content, path, writer)?;
    let commands = path_commands_for_paint(path.commands, path.points, path.closed);
    write_brush_stroke(
      content,
      prepared_polyline_bounds(path),
      commands.as_ref(),
      stroke,
      TilingPatternWriter {
        patterns: &mut *writer.patterns,
        page_height_pt: writer.page_height_pt,
        resources: &mut *writer.resources,
        images: &mut *writer.images,
        refs: &mut *writer.refs,
      },
    )?;
    return Ok(());
  }
  if matches!(
    path.fill,
    common::Fill::Gradient(_) | common::Fill::Pattern(_) | common::Fill::Texture(_)
  ) {
    write_prepared_polyline_fill_only(content, path, writer)?;
    if let Some(stroke) = path.stroke {
      content.save_state();
      set_alpha(
        content,
        writer.resources,
        writer.refs,
        Some(stroke.color.a),
        None,
      )?;
      set_stroke(content, stroke);
      append_prepared_polyline(content, path);
      content.stroke();
      content.restore_state();
      write_prepared_stroke_markers(content, path, stroke, writer.resources, writer.refs)?;
    }
    return Ok(());
  }
  let fill = match path.fill {
    common::Fill::Solid(color) => Some(*color),
    common::Fill::None => None,
    _ => return unsupported("non-solid path fills"),
  };
  let stroke = path.stroke;
  // Keep the rasterizer's fill-then-stroke order for translucent strokes.
  // The combined PDF operator knocks out the underlying fill in the stroke
  // region (ISO 32000-1, 11.7.4.4).
  match (fill, stroke) {
    (Some(fill), Some(stroke)) if path.separate_fill_and_stroke || stroke.color.a < u8::MAX => {
      content.save_state();
      set_alpha(content, writer.resources, writer.refs, None, Some(fill.a))?;
      set_fill_color(content, fill);
      append_prepared_polyline(content, path);
      content.fill_even_odd();
      content.restore_state();

      content.save_state();
      set_alpha(
        content,
        writer.resources,
        writer.refs,
        Some(stroke.color.a),
        None,
      )?;
      set_stroke(content, stroke);
      append_prepared_polyline(content, path);
      content.stroke();
      content.restore_state();
    }
    (Some(fill), Some(stroke)) => {
      content.save_state();
      set_alpha(
        content,
        writer.resources,
        writer.refs,
        Some(stroke.color.a),
        Some(fill.a),
      )?;
      set_fill_color(content, fill);
      set_stroke(content, stroke);
      append_prepared_polyline(content, path);
      content.fill_even_odd_and_stroke();
      content.restore_state();
    }
    (Some(fill), None) => {
      content.save_state();
      set_alpha(content, writer.resources, writer.refs, None, Some(fill.a))?;
      set_fill_color(content, fill);
      if writer.engine_kind != common::LayoutEngineKind::Pptx
        || !append_powerpoint_rectangle(content, path.commands, writer.page_height_pt)
      {
        append_prepared_polyline(content, path);
      }
      content.fill_even_odd();
      content.restore_state();
    }
    (None, Some(stroke)) => {
      content.save_state();
      set_alpha(
        content,
        writer.resources,
        writer.refs,
        Some(stroke.color.a),
        None,
      )?;
      set_stroke(content, stroke);
      append_prepared_polyline(content, path);
      content.stroke();
      content.restore_state();
    }
    (None, None) => {}
  }
  if let Some(stroke) = stroke {
    write_prepared_stroke_markers(content, path, stroke, writer.resources, writer.refs)?;
  }
  Ok(())
}

fn append_prepared_polyline(content: &mut Content, path: &super::paint::PolylineItem<'_>) {
  if let Some((start, end)) = shortened_straight_polyline_points(path) {
    content.move_to(start.0, start.1).line_to(end.0, end.1);
    return;
  }
  if path.commands.is_empty() {
    let first = path.points[0];
    content.move_to(first.x.0, first.y.0);
    for point in &path.points[1..] {
      content.line_to(point.x.0, point.y.0);
    }
    if path.closed {
      content.close_path();
    }
    return;
  }
  for command in path.commands {
    match *command {
      common::PathCommand::MoveTo(point) => {
        content.move_to(point.x.0, point.y.0);
      }
      common::PathCommand::LineTo(point) => {
        content.line_to(point.x.0, point.y.0);
      }
      common::PathCommand::CubicTo {
        control1,
        control2,
        end,
      } => {
        content.cubic_to(
          control1.x.0,
          control1.y.0,
          control2.x.0,
          control2.y.0,
          end.x.0,
          end.y.0,
        );
      }
      common::PathCommand::Close => {
        content.close_path();
      }
    }
  }
}

fn path_commands_for_paint<'a>(
  commands: &'a [common::PathCommand],
  points: &'a [common::Point],
  closed: bool,
) -> Cow<'a, [common::PathCommand]> {
  if !commands.is_empty() {
    return Cow::Borrowed(commands);
  }

  let mut commands = Vec::with_capacity(points.len() + usize::from(closed));
  if let Some((first, rest)) = points.split_first() {
    commands.push(common::PathCommand::MoveTo(*first));
    commands.extend(rest.iter().copied().map(common::PathCommand::LineTo));
    if closed {
      commands.push(common::PathCommand::Close);
    }
  }
  Cow::Owned(commands)
}

fn write_prepared_stroke_markers(
  content: &mut Content,
  path: &super::paint::PolylineItem<'_>,
  stroke: &common::Stroke<'static>,
  resources: &mut PageResources,
  refs: &mut RefAllocator,
) -> Result<()> {
  for geometry in stroke_marker_geometries(path, stroke).into_iter().flatten() {
    match geometry {
      StrokeMarkerGeometry::Filled { points } => {
        let Some((&first, rest)) = points.split_first() else {
          continue;
        };
        if !points
          .iter()
          .flat_map(|p| [p.x.0, p.y.0])
          .all(f32::is_finite)
        {
          return Err(PdfError::Writer(
            "filled stroke marker has non-finite geometry".to_string(),
          ));
        }
        content.save_state();
        set_alpha(content, resources, refs, None, Some(stroke.color.a))?;
        set_fill_color(content, stroke.color);
        content.move_to(first.x.0, first.y.0);
        for point in rest {
          content.line_to(point.x.0, point.y.0);
        }
        content.close_path().fill_nonzero();
      }
      StrokeMarkerGeometry::StrokedOpen { points, width, .. } => {
        let width_pt = width.0;
        if !points
          .into_iter()
          .flat_map(|p| [p.x.0, p.y.0])
          .chain(std::iter::once(width_pt))
          .all(f32::is_finite)
          || width_pt < 0.0
        {
          return Err(PdfError::Writer(
            "open stroke marker has invalid geometry".to_string(),
          ));
        }
        content.save_state();
        set_alpha(content, resources, refs, Some(stroke.color.a), None)?;
        let [first, middle, last] = points;
        let [r, g, b] = normalized_rgb(stroke.color);
        content
          .set_stroke_rgb(r, g, b)
          .set_line_width(width_pt)
          .set_line_cap(LineCapStyle::RoundCap)
          .set_line_join(LineJoinStyle::MiterJoin)
          .set_dash_pattern(std::iter::empty(), 0.0)
          .move_to(first.x.0, first.y.0)
          .line_to(middle.x.0, middle.y.0)
          .line_to(last.x.0, last.y.0)
          .stroke();
      }
    }
    content.restore_state();
  }
  Ok(())
}

fn set_prepared_fill_rgb(content: &mut Content, color: super::paint::RgbColor) {
  content.set_fill_rgb(
    f32::from(color.r) / f32::from(u8::MAX),
    f32::from(color.g) / f32::from(u8::MAX),
    f32::from(color.b) / f32::from(u8::MAX),
  );
}

fn set_prepared_stroke_rgb(content: &mut Content, color: super::paint::RgbColor) {
  content.set_stroke_rgb(
    f32::from(color.r) / f32::from(u8::MAX),
    f32::from(color.g) / f32::from(u8::MAX),
    f32::from(color.b) / f32::from(u8::MAX),
  );
}

fn opacity_alpha(opacity: f32) -> Result<u8> {
  if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
    return Err(PdfError::Writer(format!("invalid paint opacity {opacity}")));
  }
  Ok((opacity * f32::from(u8::MAX)).round() as u8)
}

struct DisplayPageWriter<'a> {
  engine_kind: common::LayoutEngineKind,
  resources: &'a mut PageResources,
  patterns: &'a mut DirectPatternSet,
  images: &'a mut DirectImageSet,
  refs: &'a mut RefAllocator,
  page_height_pt: f32,
}

fn write_display_item(
  content: &mut Content,
  item: &common::DisplayItem<'static>,
  writer: &mut DisplayPageWriter<'_>,
) -> Result<()> {
  match item {
    common::DisplayItem::Rect(rect) => write_rect_item(content, rect, writer),
    common::DisplayItem::Line(line) => {
      write_line_item(content, line, writer.resources, writer.refs)
    }
    common::DisplayItem::Path(path) => write_path_item(content, path, writer),
    common::DisplayItem::Text(_) => unsupported("text painting"),
    common::DisplayItem::Glyphs(_) => unsupported("explicit glyph-run painting"),
    common::DisplayItem::Image(_) => unsupported("image painting"),
    common::DisplayItem::Group(group) => write_flattened_group(content, group, writer),
    common::DisplayItem::LinkArea(_) => unsupported("link annotations"),
    common::DisplayItem::AnnotationHint(_) => unsupported("annotation hints"),
    common::DisplayItem::Clip(_) => unsupported("display-list clipping operations"),
    common::DisplayItem::Transform(_) => unsupported("display-list transform operations"),
  }
}

fn push_group_clip(content: &mut Content, clip: Option<&common::GroupClip>) -> bool {
  match clip {
    Some(common::GroupClip::Rect(rect)) if rect.size.width.0 > 0.0 && rect.size.height.0 > 0.0 => {
      content
        .save_state()
        .rect(
          rect.origin.x.0,
          rect.origin.y.0,
          rect.size.width.0,
          rect.size.height.0,
        )
        .clip_nonzero()
        .end_path();
    }
    Some(common::GroupClip::EvenOddPath(commands)) => {
      content.save_state();
      append_path_commands(content, commands);
      content.clip_even_odd().end_path();
    }
    _ => return false,
  }
  true
}

fn write_flattened_group(
  content: &mut Content,
  group: &common::CompositingGroup<'static>,
  writer: &mut DisplayPageWriter<'_>,
) -> Result<()> {
  let pushed_clip = push_group_clip(content, group.clip.as_ref());
  for item in &group.items {
    write_display_item(content, item, writer)?;
  }
  if pushed_clip {
    content.restore_state();
  }
  Ok(())
}

fn write_rect_item(
  content: &mut Content,
  rect: &common::RectItem<'static>,
  writer: &mut DisplayPageWriter<'_>,
) -> Result<()> {
  let bounds = rect.bounds;
  match &rect.fill {
    common::Fill::Solid(color) => {
      content.save_state();
      set_alpha(content, writer.resources, writer.refs, None, Some(color.a))?;
      set_fill_color(content, *color);
      content
        .rect(
          bounds.origin.x.0,
          bounds.origin.y.0,
          bounds.size.width.0,
          bounds.size.height.0,
        )
        .fill_even_odd();
      content.restore_state();
    }
    common::Fill::Gradient(gradient) => write_gradient_fill(
      content,
      gradient,
      bounds,
      None,
      TilingPatternWriter {
        page_height_pt: writer.page_height_pt,
        patterns: &mut *writer.patterns,
        resources: &mut *writer.resources,
        images: &mut *writer.images,
        refs: &mut *writer.refs,
      },
      |content| {
        content.rect(
          bounds.origin.x.0,
          bounds.origin.y.0,
          bounds.size.width.0,
          bounds.size.height.0,
        );
      },
    )?,
    common::Fill::Pattern(pattern) => write_tiling_pattern_fill(
      content,
      *pattern,
      bounds.origin,
      TilingPatternWriter {
        page_height_pt: writer.page_height_pt,
        resources: &mut *writer.resources,
        patterns: &mut *writer.patterns,
        images: &mut *writer.images,
        refs: &mut *writer.refs,
      },
      |content| {
        content.rect(
          bounds.origin.x.0,
          bounds.origin.y.0,
          bounds.size.width.0,
          bounds.size.height.0,
        );
      },
      true,
    )?,
    common::Fill::None => {}
    common::Fill::Theme(_) | common::Fill::Image { .. } | common::Fill::Texture(_) => {
      return unsupported("non-solid rectangle fills");
    }
  }
  if let Some(stroke) = &rect.stroke {
    content.save_state();
    set_alpha(
      content,
      writer.resources,
      writer.refs,
      Some(stroke.color.a),
      None,
    )?;
    set_stroke(content, stroke);
    content
      .rect(
        bounds.origin.x.0,
        bounds.origin.y.0,
        bounds.size.width.0,
        bounds.size.height.0,
      )
      .stroke();
    content.restore_state();
  }
  Ok(())
}

fn write_line_item(
  content: &mut Content,
  line: &common::LineItem<'static>,
  resources: &mut PageResources,
  refs: &mut RefAllocator,
) -> Result<()> {
  content.save_state();
  let non_stroking_alpha =
    (line.kind == common::LineKind::FilledRect).then_some(line.stroke.color.a);
  set_alpha(
    content,
    resources,
    refs,
    Some(line.stroke.color.a),
    non_stroking_alpha,
  )?;
  set_stroke(content, &line.stroke);
  match line.kind {
    common::LineKind::Stroke => {
      content
        .move_to(line.start.x.0, line.start.y.0)
        .line_to(line.end.x.0, line.end.y.0)
        .stroke();
    }
    common::LineKind::FilledRect => {
      set_fill_color(content, line.stroke.color);
      content
        .move_to(line.start.x.0, line.end.y.0)
        .line_to(line.start.x.0, line.start.y.0)
        .line_to(line.end.x.0, line.start.y.0)
        .line_to(line.end.x.0, line.end.y.0)
        .close_path()
        .fill_even_odd_and_stroke();
    }
  }
  content.restore_state();
  Ok(())
}

fn write_path_fill_only(
  content: &mut Content,
  path: &common::PathItem<'static>,
  writer: &mut DisplayPageWriter<'_>,
) -> Result<()> {
  match &path.fill {
    common::Fill::None => Ok(()),
    common::Fill::Solid(color) => {
      content.save_state();
      set_alpha(content, writer.resources, writer.refs, None, Some(color.a))?;
      set_fill_color(content, *color);
      append_path(content, path);
      content.fill_even_odd().restore_state();
      Ok(())
    }
    common::Fill::Gradient(gradient) => {
      let commands = path_commands_for_paint(&path.commands, &path.points, path.closed);
      write_gradient_fill(
        content,
        gradient,
        path.bounds,
        Some(commands.as_ref()),
        TilingPatternWriter {
          page_height_pt: writer.page_height_pt,
          patterns: &mut *writer.patterns,
          resources: &mut *writer.resources,
          images: &mut *writer.images,
          refs: &mut *writer.refs,
        },
        |content| append_path(content, path),
      )
    }
    common::Fill::Pattern(pattern) => write_tiling_pattern_fill(
      content,
      *pattern,
      path.bounds.origin,
      TilingPatternWriter {
        page_height_pt: writer.page_height_pt,
        resources: &mut *writer.resources,
        patterns: &mut *writer.patterns,
        images: &mut *writer.images,
        refs: &mut *writer.refs,
      },
      |content| append_path(content, path),
      true,
    ),
    common::Fill::Theme(_) => unsupported("unresolved theme path fills"),
    common::Fill::Image { .. } | common::Fill::Texture(_) => unsupported("image path fills"),
  }
}

fn write_path_item(
  content: &mut Content,
  path: &common::PathItem<'static>,
  writer: &mut DisplayPageWriter<'_>,
) -> Result<()> {
  if path.commands.is_empty() && path.points.len() < 2 {
    return Ok(());
  }
  if let Some(stroke) = &path.stroke
    && stroke.alignment == Some(common::StrokeAlignment::Inside)
  {
    write_path_fill_only(content, path, writer)?;
    content.save_state();
    append_path(content, path);
    content.clip_even_odd().end_path();
    let mut centered = stroke.clone();
    centered.alignment = None;
    centered.width.0 *= 2.0;
    set_alpha(
      content,
      writer.resources,
      writer.refs,
      Some(stroke.color.a),
      None,
    )?;
    set_stroke(content, &centered);
    append_path(content, path);
    content.stroke().restore_state();
    return Ok(());
  }
  if let Some(stroke) = &path.stroke
    && stroke_is_compound(stroke)
  {
    write_path_fill_only(content, path, writer)?;
    let commands = path_commands_for_paint(&path.commands, &path.points, path.closed);
    write_compound_stroke(
      content,
      commands.as_ref(),
      stroke,
      writer.resources,
      writer.refs,
    )?;
    return Ok(());
  }
  if let Some(stroke) = &path.stroke
    && (stroke.gradient.is_some() || stroke.pattern.is_some())
  {
    write_path_fill_only(content, path, writer)?;
    let commands = path_commands_for_paint(&path.commands, &path.points, path.closed);
    write_brush_stroke(
      content,
      path.bounds,
      commands.as_ref(),
      stroke,
      TilingPatternWriter {
        patterns: &mut *writer.patterns,
        page_height_pt: writer.page_height_pt,
        resources: &mut *writer.resources,
        images: &mut *writer.images,
        refs: &mut *writer.refs,
      },
    )?;
    return Ok(());
  }
  if let common::Fill::Gradient(gradient) = &path.fill {
    let gradient_commands = path_commands_for_paint(&path.commands, &path.points, path.closed);
    write_gradient_fill(
      content,
      gradient,
      path.bounds,
      Some(gradient_commands.as_ref()),
      TilingPatternWriter {
        page_height_pt: writer.page_height_pt,
        patterns: &mut *writer.patterns,
        resources: &mut *writer.resources,
        images: &mut *writer.images,
        refs: &mut *writer.refs,
      },
      |content| {
        append_path(content, path);
      },
    )?;
    if let Some(stroke) = &path.stroke {
      content.save_state();
      set_alpha(
        content,
        writer.resources,
        writer.refs,
        Some(stroke.color.a),
        None,
      )?;
      set_stroke(content, stroke);
      append_path(content, path);
      content.stroke();
      content.restore_state();
    }
    return Ok(());
  }
  if let common::Fill::Pattern(pattern) = &path.fill {
    write_tiling_pattern_fill(
      content,
      *pattern,
      path.bounds.origin,
      TilingPatternWriter {
        page_height_pt: writer.page_height_pt,
        resources: &mut *writer.resources,
        patterns: &mut *writer.patterns,
        images: &mut *writer.images,
        refs: &mut *writer.refs,
      },
      |content| append_path(content, path),
      true,
    )?;
    if let Some(stroke) = &path.stroke {
      content.save_state();
      set_alpha(
        content,
        writer.resources,
        writer.refs,
        Some(stroke.color.a),
        None,
      )?;
      set_stroke(content, stroke);
      append_path(content, path);
      content.stroke();
      content.restore_state();
    }
    return Ok(());
  }
  let fill = match &path.fill {
    common::Fill::Solid(color) => Some(*color),
    common::Fill::None => None,
    _ => return unsupported("non-solid path fills"),
  };
  let stroke = path.stroke.as_ref();

  match (fill, stroke) {
    (Some(fill), Some(stroke))
      if writer.engine_kind == common::LayoutEngineKind::Pptx || stroke.color.a < u8::MAX =>
    {
      // Rebuild the path for S after f* so the stroke composites over the fill.
      content.save_state();
      set_alpha(content, writer.resources, writer.refs, None, Some(fill.a))?;
      set_fill_color(content, fill);
      append_path(content, path);
      content.fill_even_odd();
      content.restore_state();

      content.save_state();
      set_alpha(
        content,
        writer.resources,
        writer.refs,
        Some(stroke.color.a),
        None,
      )?;
      set_stroke(content, stroke);
      append_path(content, path);
      content.stroke();
      content.restore_state();
    }
    (Some(fill), Some(stroke)) => {
      content.save_state();
      set_alpha(
        content,
        writer.resources,
        writer.refs,
        Some(stroke.color.a),
        Some(fill.a),
      )?;
      set_fill_color(content, fill);
      set_stroke(content, stroke);
      append_path(content, path);
      content.fill_even_odd_and_stroke();
      content.restore_state();
    }
    (Some(fill), None) => {
      content.save_state();
      set_alpha(content, writer.resources, writer.refs, None, Some(fill.a))?;
      set_fill_color(content, fill);
      if writer.engine_kind != common::LayoutEngineKind::Pptx
        || !append_powerpoint_rectangle(content, &path.commands, writer.page_height_pt)
      {
        append_path(content, path);
      }
      content.fill_even_odd();
      content.restore_state();
    }
    (None, Some(stroke)) => {
      content.save_state();
      set_alpha(
        content,
        writer.resources,
        writer.refs,
        Some(stroke.color.a),
        None,
      )?;
      set_stroke(content, stroke);
      append_path(content, path);
      content.stroke();
      content.restore_state();
    }
    (None, None) => {}
  }
  Ok(())
}

fn append_powerpoint_rectangle(
  content: &mut Content,
  commands: &[common::PathCommand],
  page_height: f32,
) -> bool {
  use ooxmlsdk_layout::units::office_pdf_matrix_number;
  let Some(rect) = super::paint::rectangular_path_clip(commands) else {
    return false;
  };
  // Office writes each rectangle operand to five significant digits in
  // bottom-up PDF coordinates.
  content.transform([1.0, 0.0, 0.0, -1.0, 0.0, page_height]);
  content.rect(
    office_pdf_matrix_number(rect.x_pt),
    office_pdf_matrix_number(page_height - rect.y_pt - rect.height_pt),
    office_pdf_matrix_number(rect.width_pt),
    office_pdf_matrix_number(rect.height_pt),
  );
  true
}

fn append_path(content: &mut Content, path: &common::PathItem<'static>) {
  if path.commands.is_empty() {
    let first = path.points[0];
    content.move_to(first.x.0, first.y.0);
    for point in &path.points[1..] {
      content.line_to(point.x.0, point.y.0);
    }
    if path.closed {
      content.close_path();
    }
    return;
  }

  for command in &path.commands {
    match *command {
      common::PathCommand::MoveTo(point) => {
        content.move_to(point.x.0, point.y.0);
      }
      common::PathCommand::LineTo(point) => {
        content.line_to(point.x.0, point.y.0);
      }
      common::PathCommand::CubicTo {
        control1,
        control2,
        end,
      } => {
        content.cubic_to(
          control1.x.0,
          control1.y.0,
          control2.x.0,
          control2.y.0,
          end.x.0,
          end.y.0,
        );
      }
      common::PathCommand::Close => {
        content.close_path();
      }
    }
  }
}

fn set_fill_color(content: &mut Content, color: common::Color) {
  let [r, g, b] = normalized_rgb(color);
  content.set_fill_rgb(r, g, b);
}

fn set_stroke(content: &mut Content, stroke: &common::Stroke<'static>) {
  let [r, g, b] = normalized_rgb(stroke.color);
  content
    .set_stroke_rgb(r, g, b)
    .set_line_width(stroke.width.0)
    .set_line_cap(match stroke.cap {
      Some(common::StrokeCap::Round) => LineCapStyle::RoundCap,
      Some(common::StrokeCap::Square) => LineCapStyle::ProjectingSquareCap,
      Some(common::StrokeCap::Flat) | None => LineCapStyle::ButtCap,
    })
    .set_line_join(match stroke.join {
      Some(common::StrokeJoin::Round) => LineJoinStyle::RoundJoin,
      Some(common::StrokeJoin::Bevel) => LineJoinStyle::BevelJoin,
      Some(common::StrokeJoin::Miter { .. }) | None => LineJoinStyle::MiterJoin,
    });
  if let Some(common::StrokeJoin::Miter { limit: Some(limit) }) = stroke.join {
    content.set_miter_limit(limit);
  }
  if let Some(dash) = stroke.resolved_dash() {
    content.set_dash_pattern(dash.into_iter().map(|value| value.0), stroke.dash_offset.0);
  } else {
    content.set_dash_pattern(std::iter::empty(), 0.0);
  }
}

fn normalized_rgb(color: common::Color) -> [f32; 3] {
  const CHANNEL_MAX: f32 = u8::MAX as f32;
  [
    f32::from(color.r) / CHANNEL_MAX,
    f32::from(color.g) / CHANNEL_MAX,
    f32::from(color.b) / CHANNEL_MAX,
  ]
}

pub(super) fn set_alpha(
  content: &mut Content,
  resources: &mut PageResources,
  refs: &mut RefAllocator,
  stroking: Option<u8>,
  non_stroking: Option<u8>,
) -> Result<()> {
  if let Some(state) = AlphaState::new(stroking, non_stroking) {
    let name = resources.register_alpha(refs, state)?;
    content.set_parameters(Name(name));
  }
  Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct AlphaState {
  stroking: Option<f32>,
  non_stroking: Option<f32>,
}

impl AlphaState {
  fn new(stroking: Option<u8>, non_stroking: Option<u8>) -> Option<Self> {
    let stroking = stroking.filter(|alpha| *alpha != u8::MAX);
    let non_stroking = non_stroking.filter(|alpha| *alpha != u8::MAX);
    (stroking.is_some() || non_stroking.is_some()).then_some(Self {
      stroking: stroking.map(normalized_alpha),
      non_stroking: non_stroking.map(normalized_alpha),
    })
  }
}

#[derive(Debug)]
struct ExtGraphicsResource {
  name: Vec<u8>,
  id: Ref,
  state: AlphaState,
}

#[derive(Debug)]
struct FontResource {
  name: Vec<u8>,
  id: Ref,
}

#[derive(Debug)]
struct XObjectResource {
  name: Vec<u8>,
  id: Ref,
}

#[derive(Debug)]
struct TilingPatternResource {
  name: Vec<u8>,
  id: Ref,
}

#[derive(Debug)]
pub(super) struct PageResources {
  local_pattern_origin: bool,
  ext_graphics: Vec<ExtGraphicsResource>,
  fonts: Vec<FontResource>,
  gradients: DirectGradientSet,
  tiling_patterns: Vec<TilingPatternResource>,
  x_objects: Vec<XObjectResource>,
}

impl PageResources {
  pub(super) fn for_form(bounds: [f32; 4], options: &PdfOptions) -> Self {
    Self::new(bounds, IDENTITY_TRANSFORM, path_gradient_profile(options))
  }

  fn new(
    bounds: [f32; 4],
    layout_to_stream: PdfTransform,
    path_gradient_profile: PathGradientProfile,
  ) -> Self {
    Self {
      local_pattern_origin: false,
      ext_graphics: Vec::new(),
      fonts: Vec::new(),
      gradients: DirectGradientSet::new(bounds, layout_to_stream, path_gradient_profile),
      tiling_patterns: Vec::new(),
      x_objects: Vec::new(),
    }
  }

  pub(super) fn register_font(&mut self, name: &[u8], id: Ref) {
    if self.fonts.iter().any(|font| font.id == id) {
      return;
    }
    self.fonts.push(FontResource {
      name: name.to_vec(),
      id,
    });
  }

  fn register_image(&mut self, name: &[u8], id: Ref) {
    self.register_x_object(name, id);
  }

  pub(super) fn register_x_object(&mut self, name: &[u8], id: Ref) {
    if self.x_objects.iter().any(|resource| resource.id == id) {
      return;
    }
    self.x_objects.push(XObjectResource {
      name: name.to_vec(),
      id,
    });
  }

  fn register_tiling_pattern(&mut self, name: &[u8], id: Ref) {
    if self
      .tiling_patterns
      .iter()
      .any(|resource| resource.id == id)
    {
      return;
    }
    self.tiling_patterns.push(TilingPatternResource {
      name: name.to_vec(),
      id,
    });
  }

  fn register_alpha(&mut self, refs: &mut RefAllocator, state: AlphaState) -> Result<&[u8]> {
    let index = if let Some(index) = self
      .ext_graphics
      .iter()
      .position(|resource| resource.state == state)
    {
      index
    } else {
      let index = self.ext_graphics.len();
      self.ext_graphics.push(ExtGraphicsResource {
        name: format!("GS{index}").into_bytes(),
        id: refs.alloc()?,
        state,
      });
      index
    };
    Ok(self.ext_graphics[index].name.as_slice())
  }

  pub(super) fn write_objects(&self, pdf: &mut Pdf) {
    for resource in &self.ext_graphics {
      let mut state = pdf.ext_graphics(resource.id);
      if let Some(alpha) = resource.state.stroking {
        state.stroking_alpha(alpha);
      }
      if let Some(alpha) = resource.state.non_stroking {
        state.non_stroking_alpha(alpha);
      }
      state.finish();
    }
    self.gradients.write_objects(pdf);
  }

  pub(super) fn write_dictionary(&self, resources: &mut pdf_writer::writers::Resources<'_>) {
    if !self.x_objects.is_empty() {
      resources.x_objects().pairs(
        self
          .x_objects
          .iter()
          .map(|resource| (Name(resource.name.as_slice()), resource.id)),
      );
    }
    if !self.fonts.is_empty() {
      resources.fonts().pairs(
        self
          .fonts
          .iter()
          .map(|resource| (Name(resource.name.as_slice()), resource.id)),
      );
    }
    if !self.ext_graphics.is_empty() || self.gradients.has_soft_masks() {
      resources.ext_g_states().pairs(
        self
          .ext_graphics
          .iter()
          .map(|resource| (Name(resource.name.as_slice()), resource.id))
          .chain(self.gradients.soft_mask_dictionary_entries()),
      );
    }
    if self.gradients.has_shadings() {
      resources
        .shadings()
        .pairs(self.gradients.dictionary_entries());
    }
    if self.gradients.has_patterns() || !self.tiling_patterns.is_empty() {
      resources.patterns().pairs(
        self.gradients.pattern_dictionary_entries().chain(
          self
            .tiling_patterns
            .iter()
            .map(|resource| (Name(resource.name.as_slice()), resource.id)),
        ),
      );
    }
  }
}

fn path_gradient_profile(options: &PdfOptions) -> PathGradientProfile {
  let office_document = options.office_fixed_output_kind();
  PathGradientProfile {
    opaque_vector_gradients: office_document == Some(crate::PdfDocumentKind::Pptx)
      && options.fixed_output_forbids_transparency(),
    office_document,
    // Office's Word-print and Excel-screen rectangle-path controls both use
    // the shared 96-DPI, twip-quantized inclusive-endpoint surface. The
    // generic profile retains the former bounded 144-DPI sampler ceiling.
    raster_sampling: if office_document.is_some() {
      PathGradientRasterSampling::OfficeFixedOutputDpi(96)
    } else {
      PathGradientRasterSampling::BoundedPixelsPerPoint(2.0)
    },
  }
}

fn normalized_alpha(alpha: u8) -> f32 {
  f32::from(alpha) / f32::from(u8::MAX)
}

fn ordinary_pdf_version(options: &PdfOptions) -> Result<(u8, u8)> {
  let mut resolved = None;
  for standard in &options.standards {
    let version = match standard {
      PdfStandard::Pdf14 => Some((1, 4)),
      PdfStandard::Pdf15 => Some((1, 5)),
      PdfStandard::Pdf16 => Some((1, 6)),
      PdfStandard::Pdf17 => Some((1, 7)),
      PdfStandard::Pdf20 => Some((2, 0)),
      _ => None,
    };
    if let Some(version) = version {
      if resolved.is_some_and(|previous| previous != version) {
        return Err(PdfError::Writer(
          "resolved options contain more than one PDF version".to_string(),
        ));
      }
      resolved = Some(version);
    }
  }
  Ok(resolved.unwrap_or((1, 7)))
}

fn actual_text_version_floor(version: (u8, u8), requires_actual_text: bool) -> (u8, u8) {
  if requires_actual_text && version < (1, 5) {
    (1, 5)
  } else {
    version
  }
}

fn paint_document_requires_actual_text(
  paint: &super::paint::PaintDocument<'_>,
  office: Option<crate::PdfDocumentKind>,
) -> bool {
  let mut mappings = HashMap::default();
  paint
    .pages
    .iter()
    .any(|page| paint_items_require_actual_text(&page.items, &mut mappings, office))
}

fn paint_items_require_actual_text(
  items: &[super::paint::PaintItem<'_>],
  mappings: &mut HashMap<ooxmlsdk_layout::fonts::FontFaceCacheKey, HashMap<u32, String>>,
  office: Option<crate::PdfDocumentKind>,
) -> bool {
  items.iter().any(|item| match item {
    super::paint::PaintItem::Text(text) => {
      let glyph_semantic_text = super::paint::prepared_pdf_semantic_text(text, office);
      for portion in &text.portions {
        if matches!(portion.kind, super::paint::PaintTextPortionKind::Tab) {
          continue;
        }
        let Some(glyph_runs) = &portion.glyphs else {
          continue;
        };
        let variation_glyph_runs =
          super::paint::merge_variation_selector_font_runs(glyph_runs, &text.item.text);
        for run in variation_glyph_runs.as_ref() {
          let remapped_glyphs = super::paint::remap_glyph_text_ranges(
            &run.glyphs,
            &text.item.text,
            glyph_semantic_text.as_ref(),
          );
          let (run_semantic_text, run_glyphs) = match &remapped_glyphs {
            Some(glyphs) => (glyph_semantic_text.as_ref(), glyphs.as_ref()),
            None => (text.item.text.as_ref(), run.glyphs.as_slice()),
          };
          if run_glyphs.windows(2).any(|pair| {
            pair[0].text_range == pair[1].text_range
              || adjacent_text_clusters_overlap(run_semantic_text, &pair[0], &pair[1])
              || adjacent_narrow_repeated_glyphs(run_semantic_text, &pair[0], &pair[1])
          }) {
            return true;
          }
          let font_mappings = mappings.entry(run.font_face.cache_key()).or_default();
          for glyph in run_glyphs {
            let Some(semantic) = run_semantic_text.get(glyph.text_range.clone()) else {
              continue;
            };
            match font_mappings.get(&glyph.glyph_id) {
              Some(existing) if existing != semantic => return true,
              Some(_) => {}
              None => {
                font_mappings.insert(glyph.glyph_id, semantic.to_string());
              }
            }
          }
        }
      }
      false
    }
    super::paint::PaintItem::Group { items, .. } => {
      paint_items_require_actual_text(items, mappings, office)
    }
    super::paint::PaintItem::Image(_)
    | super::paint::PaintItem::LinkArea(_)
    | super::paint::PaintItem::Rect(_)
    | super::paint::PaintItem::Line(_)
    | super::paint::PaintItem::Polyline(_) => false,
  })
}

fn validate_page_size(width_pt: f32, height_pt: f32) -> Result<()> {
  if !width_pt.is_finite() || !height_pt.is_finite() || width_pt < 3.0 || height_pt < 3.0 {
    return Err(PdfError::Writer(format!(
      "invalid page size {width_pt} x {height_pt} pt"
    )));
  }
  Ok(())
}

fn write_content_stream(pdf: &mut Pdf, id: Ref, content: &[u8], compress: bool) -> Result<()> {
  if compress {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
      .write_all(content)
      .map_err(|error| PdfError::Writer(format!("content compression failed: {error}")))?;
    let compressed = encoder
      .finish()
      .map_err(|error| PdfError::Writer(format!("content compression failed: {error}")))?;
    pdf.stream(id, &compressed).filter(Filter::FlateDecode);
  } else {
    pdf.stream(id, content);
  }
  Ok(())
}

#[derive(Debug)]
pub(super) struct RefAllocator {
  next: i32,
}

impl Default for RefAllocator {
  fn default() -> Self {
    Self { next: 1 }
  }
}

impl RefAllocator {
  pub(super) fn alloc(&mut self) -> Result<Ref> {
    let id = self.next;
    self.next = self
      .next
      .checked_add(1)
      .ok_or_else(|| PdfError::Writer("indirect object ID space exhausted".to_string()))?;
    Ok(Ref::new(id))
  }
}

#[cfg(test)]
mod tests {
  use std::borrow::Cow;
  use std::sync::Arc;

  use super::*;
  use ooxmlsdk_layout::common::{DisplayPage, Pt, Size};

  fn blank_document(sizes: &[(f32, f32)]) -> common::LayoutDocument<'static> {
    common::LayoutDocument {
      pages: sizes
        .iter()
        .map(|&(width, height)| DisplayPage {
          setup: common::PageSetup {
            size: Size {
              width: Pt(width),
              height: Pt(height),
            },
            ..Default::default()
          },
          ..Default::default()
        })
        .collect(),
      ..Default::default()
    }
  }

  fn uncompressed_options() -> PdfOptions {
    PdfOptions {
      compress_content_streams: false,
      ..PdfOptions::default()
    }
  }

  fn archival_options() -> PdfOptions {
    let mut archival_options = uncompressed_options();
    archival_options.standards.push(PdfStandard::PdfA3a);
    archival_options.default_document_language = Some("en-US".to_string());
    archival_options.metadata.creation_date = Some(crate::PdfDateTime {
      year: 2026,
      month: Some(8),
      day: Some(18),
      hour: Some(12),
      minute: Some(0),
      second: Some(0),
      utc_offset_hour: Some(8),
      utc_offset_minute: Some(0),
    });
    archival_options
  }

  fn color(r: u8, g: u8, b: u8, a: u8) -> common::Color {
    common::Color { r, g, b, a }
  }

  fn text_document(
    text: &str,
    style: common::TextStyle<'static>,
  ) -> common::LayoutDocument<'static> {
    let mut document = blank_document(&[(612.0, 792.0)]);
    document.pages[0]
      .items
      .push(common::DisplayItem::Text(Box::new(common::TextRun {
        text: text.to_string().into(),
        origin: common::Point {
          x: Pt(72.0),
          y: Pt(72.0),
        },
        line_height: Pt(14.0),
        wordprocessing_line_metrics: None,
        origin_is_baseline: false,
        line_metrics_participant: true,
        paint_clip: None,
        page_culling_bounds: None,
        style,
        font_id: None,
        color: color(0, 0, 0, u8::MAX),
        rotation_center: None,
        hyperlink_url: None,
        dynamic_field: None,
        form_widget_id: None,
        paragraph_bidi: false,
        word_spacing_pt: 0.0,
        preserve_text_portion: false,
        decoration_span_start_x: None,
        pdf_text_segmentation: common::PdfTextSegmentation::default(),
        source: None,
      })));
    document
  }

  fn opaque_test_png() -> Vec<u8> {
    let mut encoded = Vec::new();
    {
      let mut encoder = png::Encoder::new(&mut encoded, 2, 2);
      encoder.set_color(png::ColorType::Rgb);
      encoder.set_depth(png::BitDepth::Eight);
      let mut writer = encoder.write_header().unwrap();
      writer
        .write_image_data(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255])
        .unwrap();
    }
    encoded
  }

  fn test_image_item(bytes: Vec<u8>) -> common::ImageItem<'static> {
    common::ImageItem {
      bounds: common::Rect {
        origin: common::Point {
          x: Pt(10.0),
          y: Pt(20.0),
        },
        size: Size {
          width: Pt(30.0),
          height: Pt(40.0),
        },
      },
      crop: None,
      clip_path: Vec::new(),
      rotation_degrees: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      content_type: "image/png".into(),
      bytes: bytes.into(),
      blip_compression_state: common::BlipCompressionState::NotApplicable,
      metafile_monochrome_dib_palette_override: None,
      metafile_background_color: None,
      metafile_external_header: None,
      metafile_fixed_output_profile: common::MetafileFixedOutputProfile::Default,
      relationship_id: None,
      alt_text: None,
      hyperlink_url: None,
      semantic_metafile_text: false,
      metafile_semantic_text_includes_raster_backdrop: false,
      signature_line: None,
      metafile_native_size: false,
      floating: false,
      behind_text: false,
    }
  }

  fn image_document(image: common::ImageItem<'static>) -> common::LayoutDocument<'static> {
    let mut document = blank_document(&[(100.0, 100.0)]);
    document.pages[0]
      .items
      .push(common::DisplayItem::Image(image));
    document
  }

  fn paint_metafile_item() -> super::super::paint::ImageItem<'static> {
    super::super::paint::ImageItem {
      font_bitmap: None,
      x_pt: 10.0,
      y_pt: 20.0,
      width_pt: 30.0,
      height_pt: 40.0,
      crop: super::super::paint::ImageCrop::default(),
      clip_path: &[],
      rotation_deg: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      data: Cow::Borrowed(&[]),
      content_type: Some(Cow::Borrowed("image/x-emf")),
      blip_compression_state: common::BlipCompressionState::NotApplicable,
      metafile_monochrome_dib_palette_override: None,
      metafile_background_color: None,
      metafile_external_header: None,
      metafile_fixed_output_profile: common::MetafileFixedOutputProfile::Default,
      alt_text: None,
      hyperlink_url: None,
      semantic_metafile_text: false,
      metafile_semantic_text_includes_raster_backdrop: false,
      signature_line: None,
      metafile_native_size: false,
      metafile_drawing: None,
    }
  }

  fn trailer_identifiers(pdf: &str) -> (uuid::Uuid, uuid::Uuid) {
    let trailer = &pdf[pdf.rfind("trailer").unwrap()..];
    let identifiers = &trailer[trailer.find("/ID").unwrap()..];
    let first_start = identifiers.find('<').unwrap() + 1;
    let first_end = identifiers[first_start..].find('>').unwrap() + first_start;
    let second_start = identifiers[first_end + 1..].find('<').unwrap() + first_end + 2;
    let second_end = identifiers[second_start..].find('>').unwrap() + second_start;
    (
      uuid::Uuid::parse_str(&identifiers[first_start..first_end]).unwrap(),
      uuid::Uuid::parse_str(&identifiers[second_start..second_end]).unwrap(),
    )
  }

  fn object_body(pdf: &str, id: i32) -> &str {
    let marker = format!("{id} 0 obj");
    let start = pdf.find(&marker).unwrap() + marker.len();
    let object = &pdf[start..];
    &object[..object.find("endobj").unwrap()]
  }

  fn content_matrices(pdf: &str) -> Vec<[f32; 6]> {
    let tokens = pdf.split_ascii_whitespace().collect::<Vec<_>>();
    tokens
      .windows(7)
      .filter_map(|window| {
        if window[6] != "cm" && !window[6].starts_with("cm/") {
          return None;
        }
        let mut matrix = [0.0; 6];
        for (index, token) in window[..6].iter().enumerate() {
          matrix[index] = token.parse().ok()?;
        }
        Some(matrix)
      })
      .collect()
  }

  fn assert_matrix_near(actual: [f32; 6], expected: [f32; 6]) {
    for (actual, expected) in actual.into_iter().zip(expected) {
      assert!(
        (actual - expected).abs() <= 1.0e-5,
        "matrix component {actual} differs from {expected}"
      );
    }
  }

  fn attachment(
    path: &str,
    association: crate::PdfAttachmentAssociation,
    data: &[u8],
    compress: Option<bool>,
  ) -> crate::PdfAttachment {
    crate::PdfAttachment {
      path: path.to_string(),
      mime_type: "text/plain".to_string(),
      description: format!("Description for {path}"),
      association,
      data: Arc::from(data),
      modification_date: None,
      compress,
    }
  }

  #[test]
  fn direct_writer_serializes_selected_page_tree_geometry_and_root_transform() {
    let document = blank_document(&[(612.0, 792.0), (720.0, 540.0)]);
    let mut options = uncompressed_options();
    options.general.page_range = Some("2,1".to_string());

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);

    assert!(pdf.starts_with("%PDF-1.7"));
    assert!(bytes.ends_with(b"%%EOF\n"));
    assert!(pdf.contains("/Count 2"));
    let landscape = pdf.find("/MediaBox[0 0 720 540]").unwrap();
    let portrait = pdf.find("/MediaBox[0 0 612 792]").unwrap();
    assert!(landscape < portrait);
    assert!(pdf.contains("1 0 0 -1 0 540 cm"));
    assert!(pdf.contains("1 0 0 -1 0 792 cm"));
  }

  #[test]
  fn direct_writer_emits_viewer_catalog_preferences_and_selected_open_action() {
    let document = blank_document(&[(612.0, 792.0), (612.0, 792.0)]);
    let mut options = uncompressed_options();
    options.viewer.page_mode = PdfViewerPageMode::UseThumbs;
    options.viewer.page_layout = PdfPageLayout::ContinuousFacing;
    options.viewer.magnification = PdfViewerMagnification::FitVisible;
    options.viewer.initial_page = 2;
    options.viewer.hide_toolbar = true;
    options.viewer.hide_window_controls = true;
    options.viewer.fit_window = true;
    options.viewer.first_page_left = true;

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);

    assert!(pdf.contains("/PageMode/UseThumbs"));
    assert!(pdf.contains("/PageLayout/TwoColumnLeft"));
    assert!(pdf.contains("/HideToolbar true"));
    assert!(pdf.contains("/HideWindowUI true"));
    assert!(pdf.contains("/FitWindow true"));
    assert!(!pdf.contains("/Direction"));
    assert!(pdf.contains("/OpenAction[5 0 R/FitBH null]"));

    options.viewer.first_page_left = false;
    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("/PageLayout/TwoColumnRight"));
    assert!(!pdf.contains("/Direction"));
  }

  #[test]
  fn direct_writer_outlines_filter_selected_pages_and_close_the_object_graph() {
    let mut document = blank_document(&[(612.0, 792.0), (612.0, 792.0)]);
    document.outline_entries = vec![
      common::OutlineEntry {
        level: 0,
        text: "Selected parent".into(),
        page_index: 1,
        target: common::Point {
          x: Pt(87.0),
          y: Pt(72.0),
        },
        merged_hidden_separator: false,
      },
      common::OutlineEntry {
        level: 1,
        text: "Selected child".into(),
        page_index: 1,
        target: common::Point {
          x: Pt(90.0),
          y: Pt(119.0),
        },
        merged_hidden_separator: false,
      },
      common::OutlineEntry {
        level: 0,
        text: "Excluded page".into(),
        page_index: 0,
        target: common::Point::default(),
        merged_hidden_separator: false,
      },
    ];
    let mut options = uncompressed_options();
    options.general.export_bookmarks = true;
    options.general.open_bookmark_levels = Some(0);
    options.general.page_range = Some("2".to_string());

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("/Outlines"));
    assert!(pdf.contains("/Title(Selected parent)"));
    assert!(pdf.contains("/Title(Selected child)"));
    assert!(!pdf.contains("Excluded page"));
    assert!(pdf.contains("/XYZ 87 720 0"));
    assert!(pdf.contains("/XYZ 90 673 0"));
    assert!(pdf.contains("/Count 1"));

    options.general.page_range = Some("1".to_string());
    let excluded = String::from_utf8_lossy(&render(&document, &options).unwrap()).into_owned();
    assert!(excluded.contains("/Title(Excluded page)"));
    assert!(!excluded.contains("Selected parent"));
  }

  #[test]
  fn direct_writer_omits_outlines_when_export_is_disabled_or_selection_is_empty() {
    let mut document = blank_document(&[(612.0, 792.0), (612.0, 792.0)]);
    document.outline_entries.push(common::OutlineEntry {
      level: 0,
      text: "Only second page".into(),
      page_index: 1,
      target: common::Point::default(),
      merged_hidden_separator: false,
    });

    let mut disabled = uncompressed_options();
    disabled.general.export_bookmarks = false;
    let pdf = String::from_utf8_lossy(&render(&document, &disabled).unwrap()).into_owned();
    assert!(!pdf.contains("/Outlines"));

    let mut selected = uncompressed_options();
    selected.general.export_bookmarks = true;
    selected.general.page_range = Some("1".to_string());
    let pdf = String::from_utf8_lossy(&render(&document, &selected).unwrap()).into_owned();
    assert!(!pdf.contains("/Outlines"));
  }

  #[test]
  fn direct_writer_omits_default_viewer_entries_and_rejects_an_invalid_initial_page() {
    let document = blank_document(&[(612.0, 792.0)]);
    let default_pdf =
      String::from_utf8_lossy(&render(&document, &uncompressed_options()).unwrap()).into_owned();
    assert!(!default_pdf.contains("/ViewerPreferences"));
    assert!(!default_pdf.contains("/PageMode"));
    assert!(!default_pdf.contains("/PageLayout"));
    assert!(!default_pdf.contains("/OpenAction"));

    let mut invalid = uncompressed_options();
    invalid.viewer.initial_page = 2;
    assert!(matches!(
      render(&document, &invalid),
      Err(PdfError::Options(message)) if message.contains("page count 1")
    ));
  }

  #[test]
  fn direct_writer_emits_only_the_resolved_catalog_document_language() {
    let document = blank_document(&[(612.0, 792.0)]);

    let mut explicit = uncompressed_options();
    explicit.ui_language = Some("zh-CN".to_string());
    explicit.default_document_language = Some("ja_jp".to_string());
    let explicit_pdf = String::from_utf8_lossy(&render(&document, &explicit).unwrap()).into_owned();
    assert!(explicit_pdf.contains("/Lang(ja-JP)"));
    assert!(!explicit_pdf.contains("/Lang(zh-CN)"));

    let mut fallback = uncompressed_options();
    fallback.ui_language = Some("zh_hant_tw".to_string());
    let fallback_pdf = String::from_utf8_lossy(&render(&document, &fallback).unwrap()).into_owned();
    assert!(fallback_pdf.contains("/Lang(zh-Hant-TW)"));

    let absent_pdf =
      String::from_utf8_lossy(&render(&document, &uncompressed_options()).unwrap()).into_owned();
    assert!(!absent_pdf.contains("/Lang"));
  }

  #[test]
  fn direct_writer_always_emits_deterministic_xmp_and_matching_initial_file_ids() {
    let document = blank_document(&[(612.0, 792.0)]);
    let first = render(&document, &uncompressed_options()).unwrap();
    let second = render(&document, &uncompressed_options()).unwrap();
    assert_eq!(first, second);

    let pdf = String::from_utf8_lossy(&first);
    assert!(pdf.contains("/Metadata"));
    assert!(pdf.contains("/Type/Metadata/Subtype/XML"));
    assert!(pdf.contains("<dc:format>application/pdf</dc:format>"));
    assert!(pdf.contains("<xmpTPg:NPages>1</xmpTPg:NPages>"));
    assert!(pdf.contains("<pdf:PDFVersion>1.7</pdf:PDFVersion>"));
    assert!(!pdf.contains("/Info "));

    let (document_id, instance_id) = trailer_identifiers(&pdf);
    assert_eq!(document_id, instance_id);
    assert_eq!(document_id.get_version(), Some(uuid::Version::Sha1));
    let xmp_id = format!("uuid:{document_id}");
    assert!(pdf.contains(&format!("<xmpMM:DocumentID>{xmp_id}</xmpMM:DocumentID>")));
    assert!(pdf.contains(&format!("<xmpMM:InstanceID>{xmp_id}</xmpMM:InstanceID>")));

    let changed = render(&blank_document(&[(613.0, 792.0)]), &uncompressed_options()).unwrap();
    let changed = String::from_utf8_lossy(&changed);
    assert_ne!(trailer_identifiers(&changed).0, document_id);
  }

  #[test]
  fn direct_writer_synchronizes_unicode_info_xmp_keywords_dates_and_title_display() {
    let document = blank_document(&[(612.0, 792.0)]);
    let mut options = uncompressed_options();
    options.default_document_language = Some("ja_jp".to_string());
    options.viewer.display_document_title = true;
    options.metadata.title = Some("标题 & <proof>".to_string());
    options.metadata.author = Some("作者".to_string());
    options.metadata.subject = Some("主题".to_string());
    options.metadata.keywords = Some("alpha, beta; ; gamma".to_string());
    options.metadata.creator = Some("creator".to_string());
    options.metadata.producer = Some("producer".to_string());
    options.metadata.creation_date = Some(crate::PdfDateTime {
      year: 2026,
      month: Some(8),
      day: Some(17),
      hour: Some(12),
      minute: Some(30),
      second: Some(45),
      utc_offset_hour: Some(8),
      utc_offset_minute: Some(30),
    });

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("/Info 5 0 R"));
    let info = pdf
      .split("5 0 obj")
      .nth(1)
      .unwrap()
      .split("endobj")
      .next()
      .unwrap();
    assert!(info.contains("/Title<FEFF"));
    assert!(info.contains("/Author<FEFF4F5C8005>"));
    assert!(info.contains("/Subject<FEFF4E3B9898>"));
    assert!(info.contains("/Keywords(alpha, beta, gamma)"));
    assert!(info.contains("/Creator(creator)"));
    assert!(info.contains("/Producer(producer)"));
    assert!(info.contains("/CreationDate(D:20260817123045+08'30')"));
    assert!(info.contains("/ModDate(D:20260817123045+08'30')"));

    assert!(pdf.contains("标题 &amp; &lt;proof&gt;"));
    assert!(pdf.contains("<rdf:li>作者</rdf:li>"));
    assert!(pdf.contains("<pdf:Keywords>alpha, beta, gamma</pdf:Keywords>"));
    assert!(pdf.contains("<xmp:CreatorTool>creator</xmp:CreatorTool>"));
    assert!(pdf.contains("<pdf:Producer>producer</pdf:Producer>"));
    assert!(pdf.contains("<rdf:li>ja-JP</rdf:li>"));
    assert!(pdf.contains("<xmp:CreateDate>2026-08-17T12:30:45+08:30</xmp:CreateDate>"));
    assert!(pdf.contains("<xmp:ModifyDate>2026-08-17T12:30:45+08:30</xmp:ModifyDate>"));
    assert!(pdf.contains("/DisplayDocTitle true"));
  }

  #[test]
  fn direct_writer_omits_empty_info_values_and_pdf20_keeps_text_only_in_xmp() {
    let document = blank_document(&[(612.0, 792.0)]);
    let mut empty = uncompressed_options();
    empty.metadata.title = Some(String::new());
    empty.metadata.author = Some(String::new());
    empty.metadata.subject = Some(String::new());
    empty.metadata.keywords = Some(" , ; ".to_string());
    empty.metadata.creator = Some(String::new());
    empty.metadata.producer = Some(String::new());
    let empty_pdf = String::from_utf8_lossy(&render(&document, &empty).unwrap()).into_owned();
    assert!(!empty_pdf.contains("/Info "));
    assert!(!empty_pdf.contains("<dc:title>"));
    assert!(!empty_pdf.contains("<dc:creator>"));
    assert!(!empty_pdf.contains("<pdf:Keywords>"));

    let mut pdf20 = uncompressed_options();
    pdf20.standards = vec![PdfStandard::Pdf20];
    pdf20.metadata.title = Some("PDF 2 title".to_string());
    pdf20.metadata.author = Some("PDF 2 author".to_string());
    let text_only = String::from_utf8_lossy(&render(&document, &pdf20).unwrap()).into_owned();
    assert!(!text_only.contains("/Info "));
    assert!(text_only.contains("PDF 2 title"));
    assert!(text_only.contains("PDF 2 author"));

    pdf20.metadata.creation_date = Some(crate::PdfDateTime {
      year: 2026,
      month: None,
      day: None,
      hour: None,
      minute: None,
      second: None,
      utc_offset_hour: None,
      utc_offset_minute: None,
    });
    let dated = String::from_utf8_lossy(&render(&document, &pdf20).unwrap()).into_owned();
    assert!(dated.contains("/Info 5 0 R"));
    let info = dated
      .split("5 0 obj")
      .nth(1)
      .unwrap()
      .split("endobj")
      .next()
      .unwrap();
    assert!(!info.contains("/Title"));
    assert!(!info.contains("/Author"));
    assert!(info.contains("/CreationDate(D:20260101000000Z)"));
    assert!(dated.contains("<xmp:CreateDate>2026-01-01T00:00:00Z</xmp:CreateDate>"));
  }

  #[test]
  fn direct_writer_embeds_sorted_files_and_preserves_stream_parameters() {
    let document = blank_document(&[(612.0, 792.0)]);
    let mut options = uncompressed_options();
    let mut z_file = attachment(
      "z.txt",
      crate::PdfAttachmentAssociation::Supplement,
      b"uncompressed attachment",
      Some(false),
    );
    z_file.modification_date = Some(crate::PdfDateTime {
      year: 2026,
      month: Some(8),
      day: Some(25),
      hour: Some(9),
      minute: Some(30),
      second: Some(45),
      utc_offset_hour: Some(8),
      utc_offset_minute: Some(30),
    });
    options.attachments = vec![
      z_file,
      attachment(
        "a.txt",
        crate::PdfAttachmentAssociation::Source,
        &[b'a'; 128],
        Some(true),
      ),
    ];

    let first = render(&document, &options).unwrap();
    options.attachments.reverse();
    let second = render(&document, &options).unwrap();
    assert_eq!(first, second);

    let pdf = String::from_utf8_lossy(&first);
    assert!(pdf.contains("/Names<</EmbeddedFiles<</Names[(a.txt)5 0 R(z.txt)7 0 R]>>>>"));
    let a_stream = object_body(&pdf, 6);
    assert!(a_stream.contains("/Type/EmbeddedFile"));
    assert!(a_stream.contains("/Subtype/text#2Fplain"));
    assert!(a_stream.contains("/Filter/FlateDecode"));
    assert!(a_stream.contains("/Params<</Size 128>>"));
    assert!(!a_stream.contains("/CheckSum"));

    let z_stream = object_body(&pdf, 8);
    assert!(!z_stream.contains("/Filter"));
    assert!(z_stream.contains("/Size 23"));
    assert!(z_stream.contains("/ModDate(D:20260825093045+08'30)"));
    assert!(!z_stream.contains("+08'30')"));
    assert!(z_stream.contains("uncompressed attachment"));

    let a_spec = object_body(&pdf, 5);
    assert!(a_spec.contains("/Type/Filespec/F(a.txt)/UF(a.txt)"));
    assert!(a_spec.contains("/EF<</F 6 0 R/UF 6 0 R>>"));
    assert!(a_spec.contains("/Desc(Description for a.txt)"));
    assert!(!a_spec.contains("/AFRelationship"));
    assert!(!pdf.contains("/AF["));
  }

  #[test]
  fn direct_writer_attachment_unicode_and_association_keys_follow_pdf_version() {
    let document = blank_document(&[(612.0, 792.0)]);
    for (standard, has_unicode, has_association) in [
      (PdfStandard::Pdf14, false, false),
      (PdfStandard::Pdf16, false, false),
      (PdfStandard::Pdf17, true, false),
      (PdfStandard::Pdf20, true, true),
    ] {
      let mut options = uncompressed_options();
      options.standards = vec![standard];
      options.attachments.push(attachment(
        "数据.txt",
        crate::PdfAttachmentAssociation::Data,
        b"data",
        Some(false),
      ));

      let bytes = render(&document, &options).unwrap();
      let pdf = String::from_utf8_lossy(&bytes);
      let file_spec = object_body(&pdf, 5);
      assert_eq!(
        file_spec.contains("/UF<FEFF6570636E002E007400780074>"),
        has_unicode
      );
      assert_eq!(file_spec.contains("/EF<</F 6 0 R/UF 6 0 R>>"), has_unicode);
      assert_eq!(file_spec.contains("/AFRelationship/Data"), has_association);
      assert_eq!(pdf.contains("/AF[5 0 R]"), has_association);
      assert!(pdf.contains("/EmbeddedFiles"));
    }
  }

  #[test]
  fn direct_writer_maps_every_pdf20_attachment_relationship_and_merges_name_trees() {
    let mut document = blank_document(&[(612.0, 792.0)]);
    document.anchor_pages.push(common::AnchorPage {
      name: "destination".into(),
      page_index: 0,
      section_index: 0,
      section_page_index: 0,
      physical_page_number: 1,
      virtual_page_number: 1,
    });
    let mut options = uncompressed_options();
    options.standards = vec![PdfStandard::Pdf20];
    options.links.export_bookmarks_to_pdf_destinations = true;
    for (path, association) in [
      (
        "alternative.txt",
        crate::PdfAttachmentAssociation::Alternative,
      ),
      ("data.txt", crate::PdfAttachmentAssociation::Data),
      ("source.txt", crate::PdfAttachmentAssociation::Source),
      (
        "supplement.txt",
        crate::PdfAttachmentAssociation::Supplement,
      ),
      (
        "unspecified.txt",
        crate::PdfAttachmentAssociation::Unspecified,
      ),
    ] {
      options
        .attachments
        .push(attachment(path, association, b"data", Some(false)));
    }

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("/Names<</Dests<</Names[(destination)5 0 R]>>/EmbeddedFiles<<"));
    for relationship in ["Alternative", "Data", "Source", "Supplement", "Unspecified"] {
      assert!(pdf.contains(&format!("/AFRelationship/{relationship}")));
    }
    assert!(pdf.contains("/AF[6 0 R 8 0 R 10 0 R 12 0 R 14 0 R]"));
  }

  #[test]
  fn direct_writer_page_labels_follow_selected_output_order_and_compress_forward_runs() {
    let mut document = blank_document(&[(612.0, 792.0); 3]);
    for (index, page) in document.pages.iter_mut().enumerate() {
      page.section_page_index = index;
      page.setup.page_number_start = Some(7);
    }
    let selection = PageSelection::from_range(3, Some("3,1,2")).unwrap();

    let entries = page_label_entries(&document, &selection);
    assert_eq!(
      entries,
      vec![
        (
          0,
          Some(PageLabelSpec {
            start: NonZeroU32::new(9),
          }),
        ),
        (
          1,
          Some(PageLabelSpec {
            start: NonZeroU32::new(7),
          }),
        ),
      ]
    );

    let mut options = uncompressed_options();
    options.general.page_range = Some("3,1,2".to_string());
    let pdf = String::from_utf8_lossy(&render(&document, &options).unwrap()).into_owned();
    assert!(pdf.contains("/PageLabels<</Nums[0 9 0 R 1 10 0 R]>>"));
    let first_run = pdf
      .split("9 0 obj")
      .nth(1)
      .unwrap()
      .split("endobj")
      .next()
      .unwrap();
    let second_run = pdf
      .split("10 0 obj")
      .nth(1)
      .unwrap()
      .split("endobj")
      .next()
      .unwrap();
    assert!(first_run.contains("/Type/PageLabel/S/D/St 9"));
    assert!(second_run.contains("/Type/PageLabel/S/D/St 7"));
  }

  #[test]
  fn direct_writer_page_labels_reset_unlabelled_runs_and_reject_integer_overflow() {
    let mut document = blank_document(&[(612.0, 792.0); 3]);
    document.pages[1].setup.page_number_start = Some(7);
    let selection = PageSelection::from_range(3, None).unwrap();
    let entries = page_label_entries(&document, &selection);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].0, 0);
    assert_eq!(entries[0].1, None);
    assert_eq!(entries[1].1.unwrap().start, NonZeroU32::new(7));
    assert_eq!(entries[2].1, None);

    let pdf =
      String::from_utf8_lossy(&render(&document, &uncompressed_options()).unwrap()).into_owned();
    assert!(pdf.contains("/PageLabels"));
    assert_eq!(pdf.matches("/Type/PageLabel").count(), 3);

    let absent = blank_document(&[(612.0, 792.0)]);
    let absent_pdf =
      String::from_utf8_lossy(&render(&absent, &uncompressed_options()).unwrap()).into_owned();
    assert!(!absent_pdf.contains("/PageLabels"));

    let mut overflow = blank_document(&[(612.0, 792.0)]);
    overflow.pages[0].setup.page_number_start = Some(i32::MAX);
    overflow.pages[0].section_page_index = 1;
    assert!(matches!(
      render(&overflow, &uncompressed_options()),
      Err(PdfError::Writer(message)) if message.contains("page-label start")
    ));
  }

  #[test]
  fn direct_writer_named_destinations_sort_and_remap_selected_pages() {
    let mut document = blank_document(&[(200.0, 696.0), (240.0, 708.0), (280.0, 720.0)]);
    document.anchor_pages = vec![
      common::AnchorPage {
        name: "z-third".into(),
        page_index: 2,
        section_index: 0,
        section_page_index: 2,
        physical_page_number: 3,
        virtual_page_number: 3,
      },
      common::AnchorPage {
        name: "a-first".into(),
        page_index: 0,
        section_index: 0,
        section_page_index: 0,
        physical_page_number: 1,
        virtual_page_number: 1,
      },
      common::AnchorPage {
        name: "m-unselected".into(),
        page_index: 1,
        section_index: 0,
        section_page_index: 1,
        physical_page_number: 2,
        virtual_page_number: 2,
      },
    ];
    let mut options = uncompressed_options();
    options.general.page_range = Some("3,1".to_string());
    options.links.export_bookmarks_to_pdf_destinations = true;

    let pdf = String::from_utf8_lossy(&render(&document, &options).unwrap()).into_owned();
    assert!(pdf.contains("/Names<</Dests<</Names[(a-first)7 0 R(z-third)8 0 R]>>>>"));
    let first = pdf
      .split("7 0 obj")
      .nth(1)
      .unwrap()
      .split("endobj")
      .next()
      .unwrap();
    let third = pdf
      .split("8 0 obj")
      .nth(1)
      .unwrap()
      .split("endobj")
      .next()
      .unwrap();
    assert!(first.contains("[5 0 R/XYZ 0 696 0]"));
    assert!(third.contains("[3 0 R/XYZ 0 720 0]"));
    assert!(!pdf.contains("m-unselected"));
  }

  #[test]
  fn direct_writer_named_destinations_are_opt_in_and_reject_selected_duplicates() {
    let mut document = blank_document(&[(612.0, 792.0), (612.0, 792.0)]);
    document.anchor_pages = vec![
      common::AnchorPage {
        name: "same".into(),
        page_index: 0,
        section_index: 0,
        section_page_index: 0,
        physical_page_number: 1,
        virtual_page_number: 1,
      },
      common::AnchorPage {
        name: "same".into(),
        page_index: 1,
        section_index: 0,
        section_page_index: 1,
        physical_page_number: 2,
        virtual_page_number: 2,
      },
    ];

    let disabled =
      String::from_utf8_lossy(&render(&document, &uncompressed_options()).unwrap()).into_owned();
    assert!(!disabled.contains("/Names"));

    let mut duplicate = uncompressed_options();
    duplicate.links.export_bookmarks_to_pdf_destinations = true;
    assert!(matches!(
      render(&document, &duplicate),
      Err(PdfError::Options(message)) if message.contains("same")
    ));

    duplicate.general.page_range = Some("1".to_string());
    let selected = String::from_utf8_lossy(&render(&document, &duplicate).unwrap()).into_owned();
    assert!(selected.contains("/Names<</Dests<</Names[(same)5 0 R]>>>>"));
  }

  #[test]
  fn direct_writer_uses_flate_only_when_requested() {
    let document = blank_document(&[(612.0, 792.0)]);
    let compressed = render(&document, &PdfOptions::default()).unwrap();
    let plain = render(&document, &uncompressed_options()).unwrap();

    assert!(
      compressed
        .windows(b"/Filter/FlateDecode".len())
        .any(|window| { window == b"/Filter/FlateDecode" })
    );
    assert!(
      !plain
        .windows(b"/Filter/FlateDecode".len())
        .any(|window| { window == b"/Filter/FlateDecode" })
    );
  }

  #[test]
  fn direct_writer_diagnostics_follow_selected_output_page_order() {
    let style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      ..Default::default()
    };
    let mut first = text_document("first", style.clone());
    let mut second = text_document("second", style);
    let mut document = blank_document(&[(612.0, 792.0), (720.0, 540.0)]);
    document.pages[0].items = std::mem::take(&mut first.pages[0].items);
    document.pages[1].items = std::mem::take(&mut second.pages[0].items);
    let mut options = uncompressed_options();
    options.general.page_range = Some("2,1".to_string());

    let output = render_with_diagnostics(&document, &options).unwrap();

    assert_eq!(output.diagnostics.pages.len(), 2);
    assert_eq!(output.diagnostics.pages[0].page_index, 0);
    assert_eq!(output.diagnostics.pages[0].width_pt, 720.0);
    assert_eq!(output.diagnostics.pages[0].height_pt, 540.0);
    assert_eq!(output.diagnostics.pages[0].text_runs[0].text, "second");
    assert_eq!(output.diagnostics.pages[1].page_index, 1);
    assert_eq!(output.diagnostics.pages[1].width_pt, 612.0);
    assert_eq!(output.diagnostics.pages[1].height_pt, 792.0);
    assert_eq!(output.diagnostics.pages[1].text_runs[0].text, "first");
  }

  #[test]
  fn direct_writer_observes_text_inside_nested_compositing_groups() {
    let style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      ..Default::default()
    };
    let text_item = |text: &str| {
      text_document(text, style.clone())
        .pages
        .remove(0)
        .items
        .remove(0)
    };
    for flatten_identity in [false, true] {
      let group = |items| {
        common::DisplayItem::Group(common::CompositingGroup {
          mask: None,
          clip: None,
          transform: None,
          blend_mode: common::BlendMode::Normal,
          opacity: 1.0,
          flatten_identity,
          inherit_text_line_owner: false,
          items,
        })
      };
      let mut document = blank_document(&[(612.0, 792.0)]);
      document.pages[0].items = vec![
        text_item("top"),
        group(vec![text_item("middle"), group(vec![text_item("nested")])]),
        text_item("last"),
      ];
      let options = uncompressed_options();
      let output = render_with_diagnostics(&document, &options).unwrap();
      let audit = render_with_font_audit(&document, &options).unwrap();

      assert_eq!(output.pdf, render(&document, &options).unwrap());
      assert_eq!(output.pdf, audit.pdf);
      assert_eq!(
        output.diagnostics.pages[0]
          .text_runs
          .iter()
          .map(|run| run.text.as_str())
          .collect::<Vec<_>>(),
        ["top", "middle", "nested", "last"]
      );
      assert_eq!(output.diagnostics.fonts.len(), 1);
      assert_eq!(audit.audit.text_portion_count, 4);
      assert_eq!(audit.audit.explicit_glyph_portion_count, 4);
      assert_eq!(audit.audit.glyph_count, 19);
      assert_eq!(audit.audit.fonts.len(), 1);
      assert!(audit.audit.issues.is_empty(), "{:?}", audit.audit.issues);
    }
  }

  #[test]
  fn direct_writer_diagnostics_keep_layout_ranges_and_pdf_semantics_separate() {
    for (source, family, small_caps, expected) in [
      ("A\u{2011}B", "Liberation Serif", false, "A-B"),
      ("Mixed", "Liberation Serif", true, "MIXED"),
      ("\u{f0b7}", "Symbol", false, "\u{2022}"),
    ] {
      let document = text_document(
        source,
        common::TextStyle {
          font_family: Some(family.into()),
          font_size: Pt(12.0),
          color: color(0, 0, 0, u8::MAX),
          small_caps,
          ..Default::default()
        },
      );
      let options = uncompressed_options();
      let output = render_with_diagnostics(&document, &options).unwrap();
      assert_eq!(output.pdf, render(&document, &options).unwrap());
      let run = &output.diagnostics.pages[0].text_runs[0];
      assert_eq!(run.text, source);
      assert_eq!(run.pdf_text, expected);
      for portion in &run.portions {
        assert!(
          source
            .get(portion.text_range_start..portion.text_range_end)
            .is_some()
        );
        for glyph in portion.glyph_runs.iter().flat_map(|run| &run.glyphs) {
          assert!(
            source
              .get(glyph.text_range_start..glyph.text_range_end)
              .is_some()
          );
        }
      }
    }
  }

  #[test]
  fn direct_writer_clips_inside_path_outline_and_restores_following_paint() {
    let mut document = blank_document(&[(100.0, 100.0)]);
    let point = |x, y| common::Point { x: Pt(x), y: Pt(y) };
    let path = common::PathItem {
      bounds: common::Rect {
        origin: point(10.0, 10.0),
        size: Size {
          width: Pt(20.0),
          height: Pt(20.0),
        },
      },
      commands: vec![
        common::PathCommand::MoveTo(point(10.0, 10.0)),
        common::PathCommand::LineTo(point(30.0, 10.0)),
        common::PathCommand::LineTo(point(10.0, 30.0)),
        common::PathCommand::Close,
      ],
      closed: true,
      fill: common::Fill::Solid(color(255, 0, 0, 255)),
      stroke: Some(common::Stroke {
        width: Pt(2.0),
        color: color(0, 0, 255, 128),
        alignment: Some(common::StrokeAlignment::Inside),
        ..Default::default()
      }),
      ..Default::default()
    };
    document.pages[0]
      .items
      .push(common::DisplayItem::Path(path.clone()));
    document.pages[0]
      .items
      .push(common::DisplayItem::Rect(common::RectItem {
        bounds: common::Rect {
          origin: point(50.0, 50.0),
          size: Size {
            width: Pt(10.0),
            height: Pt(10.0),
          },
        },
        fill: common::Fill::Solid(color(0, 255, 0, 255)),
        stroke: None,
      }));
    let options = uncompressed_options();
    let bytes = render(&document, &options).unwrap();
    assert_eq!(
      render_with_diagnostics(&document, &options).unwrap().pdf,
      bytes
    );
    let pdf = String::from_utf8_lossy(&bytes);
    let fill = pdf.find("1 0 0 rg").unwrap();
    let clip = pdf.find("W*").unwrap();
    let pen = pdf[clip..].find("4 w").unwrap() + clip;
    let following = pdf.find("50 50 10 10 re").unwrap();
    assert!(fill < clip && clip < pen && pen < following);
    assert!(pdf[pen..following].contains("Q"));
    assert!(ensure_path_stroke_supported(path.stroke.as_ref().unwrap(), false).is_err());
  }

  #[test]
  fn direct_writer_emits_solid_rect_fill_and_outline_as_independent_paths() {
    let mut document = blank_document(&[(612.0, 792.0)]);
    document.pages[0]
      .items
      .push(common::DisplayItem::Rect(common::RectItem {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(10.0),
            y: Pt(20.0),
          },
          size: Size {
            width: Pt(30.0),
            height: Pt(40.0),
          },
        },
        fill: common::Fill::Solid(color(255, 0, 0, 255)),
        stroke: Some(common::Stroke {
          width: Pt(2.0),
          color: color(0, 0, 255, 255),
          ..Default::default()
        }),
      }));

    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);

    let fill = pdf.find("1 0 0 rg").unwrap();
    let fill_path = pdf[fill..].find("10 20 30 40 re").unwrap() + fill;
    let fill_operator = pdf[fill_path..].find("f*").unwrap() + fill_path;
    let stroke = pdf[fill_operator..].find("0 0 1 RG").unwrap() + fill_operator;
    let stroke_path = pdf[stroke..].find("10 20 30 40 re").unwrap() + stroke;
    let stroke_operator = pdf[stroke_path..].find("S").unwrap() + stroke_path;
    assert!(fill < fill_path && fill_path < fill_operator);
    assert!(fill_operator < stroke && stroke < stroke_path && stroke_path < stroke_operator);
    assert!(!pdf.contains("/ExtGState"));
  }

  #[test]
  fn direct_writer_emits_one_clipped_axial_shading_for_prepared_multistop_gradient() {
    let gradient = common::GradientFill {
      stops: vec![
        common::GradientStop {
          position: 0.0,
          color: color(255, 0, 0, 128),
          scheme: None,
        },
        common::GradientStop {
          position: 0.25,
          color: color(0, 255, 0, 128),
          scheme: None,
        },
        common::GradientStop {
          position: 1.0,
          color: color(0, 0, 255, 128),
          scheme: None,
        },
      ],
      line: Some((
        common::Point {
          x: Pt(10.0),
          y: Pt(20.0),
        },
        common::Point {
          x: Pt(110.0),
          y: Pt(70.0),
        },
      )),
      ..Default::default()
    };
    let mut document = text_document(
      "",
      common::TextStyle {
        font_size: Pt(12.0),
        color: color(0, 0, 0, 255),
        ..Default::default()
      },
    );
    document.pages[0].items.insert(
      0,
      common::DisplayItem::Rect(common::RectItem {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(10.0),
            y: Pt(20.0),
          },
          size: Size {
            width: Pt(100.0),
            height: Pt(50.0),
          },
        },
        fill: common::Fill::Gradient(gradient),
        stroke: Some(common::Stroke {
          width: Pt(1.0),
          color: color(0, 0, 0, 255),
          ..Default::default()
        }),
      }),
    );

    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert_eq!(pdf.matches("/ShadingType 2").count(), 1);
    assert_eq!(pdf.matches("/FunctionType 3").count(), 1);
    assert_eq!(pdf.matches("/FunctionType 2").count(), 2);
    assert!(pdf.contains("/Bounds[0.25]"));
    assert!(pdf.contains("/Coords[10 20 110 70]"));
    assert!(pdf.contains("/ca 0.5019608"));
    let clip_path = pdf.find("10 20 100 50 re").unwrap();
    let clip = pdf[clip_path..].find("W*").unwrap() + clip_path;
    let end_path = pdf[clip..].find("n").unwrap() + clip;
    let shading = pdf[end_path..].find("/Sh0 sh").unwrap() + end_path;
    let stroke_path = pdf[shading..].find("10 20 100 50 re").unwrap() + shading;
    let stroke = pdf[stroke_path..].find("S").unwrap() + stroke_path;
    assert!(clip_path < clip && clip < end_path && end_path < shading);
    assert!(shading < stroke_path && stroke_path < stroke);

    document.pages[0].items.pop();
    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert_eq!(pdf.matches("/ShadingType 2").count(), 1);
    let clip_path = pdf.find("10 20 100 50 re").unwrap();
    let clip = pdf[clip_path..].find("W*").unwrap() + clip_path;
    let end_path = pdf[clip..].find("n").unwrap() + clip;
    let shading = pdf[end_path..].find("/Sh0 sh").unwrap() + end_path;
    assert!(clip_path < clip && clip < end_path && end_path < shading);
  }

  #[test]
  fn direct_writer_selects_opaque_constant_and_variable_gradient_alpha_paths() {
    let render_gradient = |alphas: [u8; 3], opaque_for_pdf, options: &PdfOptions| {
      let gradient = common::GradientFill {
        opaque_for_pdf,
        stops: vec![
          common::GradientStop {
            position: 0.0,
            color: color(255, 0, 0, alphas[0]),
            scheme: None,
          },
          common::GradientStop {
            position: 0.25,
            color: color(0, 255, 0, alphas[1]),
            scheme: None,
          },
          common::GradientStop {
            position: 1.0,
            color: color(0, 0, 255, alphas[2]),
            scheme: None,
          },
        ],
        line: Some((
          common::Point {
            x: Pt(10.0),
            y: Pt(20.0),
          },
          common::Point {
            x: Pt(110.0),
            y: Pt(70.0),
          },
        )),
        ..Default::default()
      };
      let mut document = blank_document(&[(612.0, 792.0)]);
      document.pages[0]
        .items
        .push(common::DisplayItem::Rect(common::RectItem {
          bounds: common::Rect {
            origin: common::Point {
              x: Pt(10.0),
              y: Pt(20.0),
            },
            size: Size {
              width: Pt(100.0),
              height: Pt(50.0),
            },
          },
          fill: common::Fill::Gradient(gradient),
          stroke: None,
        }));
      String::from_utf8_lossy(&render(&document, options).unwrap()).into_owned()
    };

    let options = uncompressed_options();
    let opaque = render_gradient([u8::MAX; 3], false, &options);
    assert_eq!(opaque.matches("/Sh0 sh").count(), 1, "{opaque}");
    assert_eq!(opaque.matches("/ShadingType 2").count(), 1, "{opaque}");
    assert!(!opaque.contains("/ExtGState"), "{opaque}");
    assert!(!opaque.contains("/SMask"), "{opaque}");

    let constant = render_gradient([128; 3], false, &options);
    assert_eq!(constant.matches("/ShadingType 2").count(), 1, "{constant}");
    assert!(constant.contains("/ca 0.5019608"), "{constant}");
    assert!(!constant.contains("/SMask"), "{constant}");

    let variable = render_gradient([u8::MAX, 128, 0], false, &options);
    assert_eq!(variable.matches("/ShadingType 2").count(), 2, "{variable}");
    assert_eq!(variable.matches("/FunctionType 3").count(), 2, "{variable}");
    assert_eq!(variable.matches("/FunctionType 2").count(), 4, "{variable}");
    assert_eq!(variable.matches("/GSM0 gs").count(), 1, "{variable}");
    assert_eq!(variable.matches("/SMask").count(), 1, "{variable}");
    assert!(variable.contains("/S/Luminosity"), "{variable}");
    assert!(variable.contains("/CS/DeviceGray"), "{variable}");
    assert!(variable.contains("/ColorSpace/DeviceGray"), "{variable}");
    assert!(variable.contains("/BC[0]"), "{variable}");
    assert!(variable.contains("/BBox[0 0 612 792]"), "{variable}");
    assert!(variable.contains("/ExtGState<</GSM0"), "{variable}");
    assert!(!variable.contains("/ca "), "{variable}");

    // Archival WPS output omits foreground opacity while the layout model
    // retains authored stop alpha for shadow/effect rasterization.
    for alphas in [[u8::MAX, 128, 0], [128; 3], [0; 3]] {
      let archival = render_gradient(alphas, true, &options);
      assert_eq!(archival.matches("/Sh0 sh").count(), 1, "{archival}");
      assert_eq!(archival.matches("/ShadingType 2").count(), 1, "{archival}");
      assert!(!archival.contains("/ExtGState"), "{archival}");
      assert!(!archival.contains("/SMask"), "{archival}");
    }

    let mut powerpoint = archival_options();
    powerpoint.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(crate::PdfDocumentKind::Pptx);
    let pdf = render_gradient([u8::MAX; 3], false, &powerpoint);
    // Archival shadow and glow stages replay the foreground in layout.
    // Each emitted brush paints exactly once, even in PDF/A.
    assert_eq!(pdf.matches("/Sh0 sh").count(), 1);
    assert_eq!(pdf.matches("/ShadingType 2").count(), 1);
  }

  #[test]
  fn direct_writer_keeps_unresolved_gradient_boundaries_typed() {
    let bounds = common::Rect {
      origin: common::Point {
        x: Pt(0.0),
        y: Pt(0.0),
      },
      size: Size {
        width: Pt(100.0),
        height: Pt(100.0),
      },
    };
    let stops = vec![
      common::GradientStop {
        position: 0.0,
        color: color(255, 0, 0, 255),
        scheme: None,
      },
      common::GradientStop {
        position: 1.0,
        color: color(0, 0, 255, 255),
        scheme: None,
      },
    ];
    let mut path_gradient = common::GradientFill {
      stops: stops.clone(),
      path: Some(common::GradientPath {
        kind: common::GradientPathKind::Circle,
        context: common::GradientPathContext::DrawingObject,
        fill_to: common::RelativeRect::default(),
        transform: common::Transform::default(),
        mirror_tile: false,
      }),
      ..Default::default()
    };
    DirectGradientSet::validate(&path_gradient, bounds).unwrap();

    path_gradient.path = None;
    path_gradient.stops[1].color.a = 127;
    DirectGradientSet::validate(&path_gradient, bounds).unwrap();

    path_gradient.stops = vec![
      stops[0].clone(),
      common::GradientStop {
        position: 0.0,
        color: color(0, 255, 0, 255),
        scheme: None,
      },
      stops[1].clone(),
    ];
    DirectGradientSet::validate(&path_gradient, bounds).unwrap();
  }

  fn glyph_path_gradient(
    kind: common::GradientPathKind,
    transform: common::Transform,
    definition_bounds: Option<common::Rect>,
  ) -> common::GradientFill<'static> {
    common::GradientFill {
      definition_bounds,
      path: Some(common::GradientPath {
        kind,
        context: common::GradientPathContext::WordprocessingText,
        fill_to: common::RelativeRect::default(),
        transform,
        mirror_tile: false,
      }),
      ..Default::default()
    }
  }

  fn glyph_gradient_bounds() -> common::Rect {
    common::Rect {
      origin: common::Point {
        x: Pt(20.0),
        y: Pt(30.0),
      },
      size: Size {
        width: Pt(100.0),
        height: Pt(50.0),
      },
    }
  }

  #[test]
  fn direct_writer_binds_unresolved_glyph_circle_gradient_to_outline_bounds() {
    let bounds = glyph_gradient_bounds();
    let mut gradient = glyph_path_gradient(
      common::GradientPathKind::Circle,
      common::Transform::default(),
      None,
    );
    gradient.path.as_mut().unwrap().fill_to = common::RelativeRect {
      left: 0.5,
      top: 1.3,
      right: 0.5,
      bottom: -0.3,
    };
    let resolved = resolved_glyph_outline_gradient(&gradient, bounds);
    let path = resolved.path.expect("bound circle gradient path");
    let diameter = 2.0 * 65.0_f32.hypot(50.0);

    assert_eq!(resolved.definition_bounds, Some(bounds));
    assert_eq!(
      path.fill_to,
      common::RelativeRect {
        left: 0.5,
        top: 0.5,
        right: 0.5,
        bottom: 0.5,
      }
    );
    assert!((path.transform.m11 - diameter).abs() < 1.0e-4);
    assert!((path.transform.m22 - diameter).abs() < 1.0e-4);
    assert!((path.transform.dx.0 + path.transform.m11 * 0.5 - 70.0).abs() < 1.0e-4);
    assert!((path.transform.dy.0 + path.transform.m22 * 0.5 - 95.0).abs() < 1.0e-4);
  }

  #[test]
  fn direct_writer_does_not_rebind_resolved_glyph_path_gradient() {
    let bounds = glyph_gradient_bounds();
    let gradient = glyph_path_gradient(
      common::GradientPathKind::Circle,
      common::Transform {
        m11: 120.0,
        m12: 0.0,
        m21: 0.0,
        m22: 120.0,
        dx: Pt(10.0),
        dy: Pt(20.0),
      },
      Some(bounds),
    );

    assert_eq!(resolved_glyph_outline_gradient(&gradient, bounds), gradient);
  }

  #[test]
  fn direct_writer_binds_unresolved_glyph_raster_gradient_to_outline_bounds() {
    let bounds = glyph_gradient_bounds();
    let resolved = resolved_glyph_outline_gradient(
      &glyph_path_gradient(
        common::GradientPathKind::Rectangle,
        common::Transform::default(),
        None,
      ),
      bounds,
    );
    let path = resolved.path.expect("bound rectangle gradient path");

    assert_eq!(resolved.definition_bounds, Some(bounds));
    assert_eq!(
      path.transform,
      common::Transform {
        m11: 100.0,
        m12: 0.0,
        m21: 0.0,
        m22: 50.0,
        dx: Pt(20.0),
        dy: Pt(30.0),
      }
    );
  }

  #[test]
  fn direct_writer_keeps_office_and_requested_path_gradient_owners_distinct() {
    let bounds = common::Rect {
      origin: common::Point {
        x: Pt(20.0),
        y: Pt(30.0),
      },
      size: Size {
        width: Pt(100.0),
        height: Pt(100.0),
      },
    };
    let gradient = common::GradientFill {
      stops: vec![
        common::GradientStop {
          position: 0.0,
          color: color(255, 255, 0, 255),
          scheme: None,
        },
        common::GradientStop {
          position: 1.0,
          color: color(0, 176, 80, 255),
          scheme: None,
        },
      ],
      path: Some(common::GradientPath {
        kind: common::GradientPathKind::Circle,
        context: common::GradientPathContext::DrawingObject,
        fill_to: common::RelativeRect {
          left: 0.2,
          top: 0.5,
          right: 0.8,
          bottom: 0.5,
        },
        transform: common::Transform {
          m11: 100.0,
          m12: 0.0,
          m21: 0.0,
          m22: 100.0,
          dx: Pt(20.0),
          dy: Pt(30.0),
        },
        mirror_tile: false,
      }),
      ..Default::default()
    };
    let document = |gradient: common::GradientFill<'static>, bounds| {
      let mut document = blank_document(&[(200.0, 200.0)]);
      document.engine_kind = common::LayoutEngineKind::Pptx;
      document.pages[0]
        .items
        .push(common::DisplayItem::Rect(common::RectItem {
          bounds,
          fill: common::Fill::Gradient(gradient),
          stroke: None,
        }));
      document
    };

    let requested = String::from_utf8_lossy(
      &render(&document(gradient.clone(), bounds), &uncompressed_options()).unwrap(),
    )
    .into_owned();
    assert!(requested.contains("/ShadingType 3"), "{requested}");
    assert!(
      requested.contains("/Coords[40 80 0 70 80 50]"),
      "{requested}"
    );
    assert!(
      requested.contains("/Matrix[1 0 0 -1 0 200.04]"),
      "{requested}"
    );

    // A Form already inherits its parent's reflection and placement at Do.
    // Applying the page reflection a second time moves the focus off the shape.
    let mut nested = document(gradient.clone(), bounds);
    let items = std::mem::take(&mut nested.pages[0].items);
    nested.pages[0]
      .items
      .push(common::DisplayItem::Group(common::CompositingGroup {
        items,
        transform: Some(common::Transform {
          m11: 0.8,
          m22: 0.6,
          ..Default::default()
        }),
        clip: None,
        mask: None,
        blend_mode: common::BlendMode::Normal,
        opacity: 1.0,
        flatten_identity: false,
        inherit_text_line_owner: false,
      }));
    let nested_pdf = render(&nested, &uncompressed_options()).unwrap();
    let nested_pdf = String::from_utf8_lossy(&nested_pdf);
    assert!(nested_pdf.contains("/PatternType 2"), "{nested_pdf}");
    assert!(nested_pdf.contains("/Matrix[1 0 0 1 0 0]"), "{nested_pdf}");

    let mut office_options = uncompressed_options();
    office_options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(crate::PdfDocumentKind::Pptx);
    let office =
      String::from_utf8_lossy(&render(&document(gradient, bounds), &office_options).unwrap())
        .into_owned();
    assert!(office.contains("/ShadingType 3"), "{office}");
    assert!(office.contains("/Coords[70 80 0 70 80 50]"), "{office}");
    assert_eq!(office.matches("/PatternType 2").count(), 1, "{office}");

    let rectangle = common::GradientFill {
      stops: vec![
        common::GradientStop {
          position: 0.0,
          color: color(255, 255, 255, 255),
          scheme: None,
        },
        common::GradientStop {
          position: 1.0,
          color: color(0, 0, 255, 255),
          scheme: None,
        },
      ],
      path: Some(common::GradientPath {
        kind: common::GradientPathKind::Rectangle,
        context: common::GradientPathContext::DrawingObject,
        fill_to: common::RelativeRect {
          left: 0.5,
          top: 0.5,
          right: 0.5,
          bottom: 0.5,
        },
        transform: common::Transform {
          m11: 100.0,
          m12: 0.0,
          m21: 0.0,
          m22: 50.0,
          dx: Pt(20.0),
          dy: Pt(30.0),
        },
        mirror_tile: false,
      }),
      ..Default::default()
    };
    let rectangle_bounds = common::Rect {
      size: Size {
        width: Pt(100.0),
        height: Pt(50.0),
      },
      ..bounds
    };
    let office_rectangle = String::from_utf8_lossy(
      &render(&document(rectangle, rectangle_bounds), &office_options).unwrap(),
    )
    .into_owned();
    assert!(
      !office_rectangle.contains("/ShadingType"),
      "{office_rectangle}"
    );
    assert!(
      office_rectangle.contains("/Subtype/Image"),
      "{office_rectangle}"
    );
    assert!(
      office_rectangle.contains("/Width 133"),
      "{office_rectangle}"
    );
    assert!(
      office_rectangle.contains("/Height 66"),
      "{office_rectangle}"
    );
    assert!(
      !office_rectangle.contains("/Interpolate"),
      "{office_rectangle}"
    );
  }

  #[test]
  fn direct_writer_preserves_powerpoint_separate_fill_then_stroke_operators() {
    let mut document = blank_document(&[(720.0, 540.0)]);
    document.engine_kind = common::LayoutEngineKind::Pptx;
    document.pages[0]
      .items
      .push(common::DisplayItem::Path(common::PathItem {
        commands: vec![
          common::PathCommand::MoveTo(common::Point {
            x: Pt(10.0),
            y: Pt(10.0),
          }),
          common::PathCommand::LineTo(common::Point {
            x: Pt(40.0),
            y: Pt(10.0),
          }),
          common::PathCommand::LineTo(common::Point {
            x: Pt(25.0),
            y: Pt(35.0),
          }),
          common::PathCommand::Close,
        ],
        fill: common::Fill::Solid(color(255, 0, 0, 255)),
        stroke: Some(common::Stroke {
          width: Pt(1.0),
          color: color(0, 0, 255, 255),
          ..Default::default()
        }),
        ..Default::default()
      }));

    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    let fill = pdf.find("f*").unwrap();
    let stroke = pdf[fill..].find("S").unwrap() + fill;

    assert!(fill < stroke);
    assert!(!pdf.contains("B*"));
  }

  #[test]
  fn direct_writer_embeds_and_reuses_one_ordinary_opaque_raster() {
    let mut image = test_image_item(opaque_test_png());
    // This flag is inert for a proven PNG. The legacy renderer consults it
    // only after metafile parsing succeeds.
    image.metafile_native_size = true;
    let mut document = blank_document(&[(100.0, 100.0), (100.0, 100.0)]);
    document.pages[0]
      .items
      .push(common::DisplayItem::Image(image.clone()));
    document.pages[1]
      .items
      .push(common::DisplayItem::Image(image));

    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert_eq!(pdf.matches("/Subtype/Image").count(), 1);
    assert_eq!(pdf.matches("/XObject<</Im0").count(), 2);
    assert_eq!(pdf.matches("/Im0 Do").count(), 2);
    assert!(
      pdf.contains("/Width 2/Height 2/BitsPerComponent 8/ColorSpace/DeviceRGB"),
      "{pdf}"
    );
    assert!(pdf.contains("1 0 0 1 10 20 cm 30 0 0 -40 0 40 cm/Im0 Do"));
    assert!(!pdf.contains("/SMask"));
    assert!(!pdf.contains("/Interpolate"));
  }

  #[test]
  fn direct_writer_paints_missing_picture_at_the_configured_export_quality() {
    for (quality, dimensions) in [
      (PdfOptimizeFor::Print, "/Width 4/Height 5"),
      (PdfOptimizeFor::Screen, "/Width 2/Height 2"),
    ] {
      for (content_type, relationship_id) in [
        ("application/octet-stream", Some("rId5")),
        (common::MISSING_EMBEDDED_PICTURE_CONTENT_TYPE, Some("rId6")),
        (common::MISSING_EMBEDDED_PICTURE_CONTENT_TYPE, None),
      ] {
        let mut image = test_image_item(Vec::new());
        image.content_type = content_type.into();
        image.relationship_id = relationship_id.map(Into::into);
        let mut options = uncompressed_options();
        options.optimize_for = quality;
        let pdf =
          String::from_utf8_lossy(&render(&image_document(image), &options).unwrap()).into_owned();

        assert_eq!(pdf.matches("/Subtype/Image").count(), 1, "{pdf}");
        assert!(
          pdf.contains(&format!(
            "{dimensions}/BitsPerComponent 8/ColorSpace/DeviceRGB"
          )),
          "{quality:?} {content_type}: {pdf}"
        );
        assert!(!pdf.contains("/Interpolate"), "{pdf}");
        assert!(pdf.contains("1 1 1 rg 10 20 30 40 re\nf"), "{pdf}");
        // The embedded placeholder uses Office's bottom-up printer
        // coordinates. Its top edge is still at 99.96 - 79.90 = 20.06 pt.
        let top_edge = if content_type == common::MISSING_EMBEDDED_PICTURE_CONTENT_TYPE {
          "1 0 0 -1 0 99.96 cm 10.06 79.9 m 39.94 79.9 l"
        } else {
          "10.06 20.06 m 39.94 20.06 l"
        };
        assert!(
          pdf.contains(&format!("0 0 0 RG 0.14 w 0 J 0 j[]0 d {top_edge}")),
          "{quality:?} {content_type}"
        );
        assert!(
          pdf.contains("1.68 0 0 -1.92 10.84 22.76 cm/Im0 Do"),
          "{pdf}"
        );
      }
    }
  }

  #[test]
  fn missing_doc_picture_clips_the_stock_icon_on_the_source_grid() {
    for (width, height, samples) in [
      (225.0, 18.75, "/Width 14/Height 16"),
      (12.0, 12.0, "/Width 14/Height 14"),
      (10.5, 12.0, "/Width 12/Height 14"),
    ] {
      let mut image = test_image_item(Vec::new());
      image.content_type = common::MISSING_DOC_PICTURE_CONTENT_TYPE.into();
      image.bounds.size.width = Pt(width);
      image.bounds.size.height = Pt(height);
      let bytes = render(&image_document(image), &uncompressed_options()).unwrap();
      let pdf = String::from_utf8_lossy(&bytes);
      assert!(pdf.contains(samples), "{samples}");
      assert!(pdf.contains("0 0 0 RG 0.72 w"));
      assert!(!pdf.contains("/Subtype/Form"));
    }
  }

  #[test]
  fn missing_image_icon_for_print_is_the_fixed_office_rgb_sample_plane() {
    const EXPECTED: [u8; 60] = [
      128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, // row 1
      128, 128, 128, 255, 255, 255, 255, 255, 255, 255, 255, 255, // row 2
      128, 128, 128, 255, 255, 255, 255, 0, 0, 255, 255, 255, // row 3
      128, 128, 128, 255, 204, 204, 255, 255, 255, 255, 255, 255, // row 4
      128, 128, 128, 255, 255, 255, 255, 255, 255, 255, 255, 255, // row 5
    ];
    let icon = missing_image_icon(PdfOptimizeFor::Print);
    let direct = icon.direct();

    assert_eq!((direct.width, direct.height), (4, 5));
    assert_eq!(direct.color_space, DirectRasterColorSpace::Rgb);
    assert_eq!(direct.bits_per_component, 8);
    assert!(!direct.interpolate);
    assert!(direct.matte.is_none());
    let DirectRasterEncoding::Sampled { pixels } = &direct.encoding else {
      panic!("missing-image icon must use the unencoded sampled transport");
    };
    assert_eq!(pixels.rgb, EXPECTED);
    assert!(pixels.alpha.is_none());
    assert!(pixels.icc_profile.is_none());
  }

  #[test]
  fn missing_image_icon_for_screen_is_the_fixed_office_rgb_sample_plane() {
    const EXPECTED: [u8; 12] = [
      128, 128, 128, 128, 128, 128, // row 1
      128, 128, 128, 255, 0, 0, // row 2
    ];
    let icon = missing_image_icon(PdfOptimizeFor::Screen);
    let direct = icon.direct();

    assert_eq!((direct.width, direct.height), (2, 2));
    assert_eq!(direct.color_space, DirectRasterColorSpace::Rgb);
    assert_eq!(direct.bits_per_component, 8);
    assert!(!direct.interpolate);
    assert!(direct.matte.is_none());
    let DirectRasterEncoding::Sampled { pixels } = &direct.encoding else {
      panic!("missing-image icon must use the unencoded sampled transport");
    };
    assert_eq!(pixels.rgb, EXPECTED);
    assert!(pixels.alpha.is_none());
    assert!(pixels.icc_profile.is_none());
  }

  #[test]
  fn svg_sniffing_recognizes_the_namespaced_root_after_xml_prolog() {
    let sources: &[&[u8]] = &[
      br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#,
      br#"<?xml version="1.0"?><!-- generator -->
        <svg xmlns="http://www.w3.org/2000/svg"/>"#,
      b"\xef\xbb\xbf<?xml version='1.0'?><?generator svg?>
        <s:svg xmlns:s='http://www.w3.org/2000/svg'/>",
      b"\xef\xbb\xbf<svg xmlns='http://www.w3.org/2000/svg'><path d='M0 0H1'/></svg>",
      br#"<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN"
        "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">
        <svg xmlns="http://www.w3.org/2000/svg"/>"#,
    ];
    for source in sources {
      assert!(has_svg_document_root(source));
      let mut image = test_image_item(source.to_vec());
      image.content_type = "image/unknown".into();
      render(&image_document(image), &uncompressed_options())
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(source)));
    }
    for source in [
      "<svg xmlns='urn:other'/>",
      "<svgExtra xmlns='http://www.w3.org/2000/svg'/>",
      "<document><svg xmlns='http://www.w3.org/2000/svg'/></document>",
      "<!-- <svg xmlns='http://www.w3.org/2000/svg'/> -->",
      "not XML <svg xmlns='http://www.w3.org/2000/svg'/>",
    ] {
      assert!(!has_svg_document_root(source.as_bytes()), "{source}");
    }
  }

  #[test]
  fn image_support_keeps_signature_svg_and_invalid_raster_states_independent() {
    let mut signature = paint_metafile_item();
    signature.data = Cow::Borrowed(b"signature preview");
    signature.signature_line = Some(common::SignatureLineProperties::default());
    assert!(
      matches!(
        ensure_image_supported(&signature),
        Err(PdfError::DirectWriterUnsupported {
          feature: "unsigned signature-line image semantics"
        })
      ),
      "an unsigned signature line that escaped paint expansion remains unsupported"
    );

    for state in [
      common::SignatureLineState::SignedValid,
      common::SignatureLineState::SignedInvalid,
    ] {
      signature.signature_line.as_mut().unwrap().state = state;
      assert!(
        ensure_image_supported(&signature).is_ok(),
        "a signed provider image is ordinary image content after validity selection: {state:?}"
      );
    }

    signature.data = Cow::Borrowed(&[]);
    assert!(matches!(
      ensure_image_supported(&signature),
      Err(PdfError::DirectWriterUnsupported {
        feature: "signed signature-line image without provider data"
      })
    ));

    let mut svg_paint = paint_metafile_item();
    svg_paint.data = Cow::Borrowed(b"<svg xmlns='http://www.w3.org/2000/svg'/>");
    svg_paint.content_type = Some(Cow::Borrowed("image/svg+xml"));
    assert!(ensure_image_supported(&svg_paint).is_ok());

    let mut svg = test_image_item(b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec());
    svg.content_type = "image/svg+xml".into();
    assert!(render(&image_document(svg), &uncompressed_options()).is_ok());

    let malformed = test_image_item(b"not a PNG".to_vec());
    assert!(matches!(
      render(&image_document(malformed), &uncompressed_options()),
      Err(PdfError::Image(_))
    ));
  }

  #[test]
  fn direct_writer_source_crop_changes_only_clip_and_image_matrix() {
    let mut image = test_image_item(opaque_test_png());
    image.crop = Some(common::ImageCrop {
      left: 0.25,
      top: 0.0,
      right: 0.25,
      bottom: 0.0,
    });

    let pdf =
      String::from_utf8_lossy(&render(&image_document(image), &uncompressed_options()).unwrap())
        .into_owned();
    assert!(pdf.contains("0 0 30 40 re\nW\nn"), "{pdf}");
    assert!(pdf.contains("60 0 0 -40 -15 40 cm/Im0 Do"));
  }

  #[test]
  fn direct_writer_uses_expanded_crop_matrix_for_powerpoint_downsampling() {
    let mut png = Vec::new();
    {
      let mut encoder = png::Encoder::new(&mut png, 160, 90);
      encoder.set_color(png::ColorType::Rgb);
      encoder.set_depth(png::BitDepth::Eight);
      encoder
        .write_header()
        .unwrap()
        .write_image_data(&vec![128; 160 * 90 * 3])
        .unwrap();
    }

    let mut image = test_image_item(png);
    image.bounds.size = Size {
      width: Pt(72.0),
      height: Pt(54.0),
    };
    let mut document = image_document(image.clone());
    document.engine_kind = common::LayoutEngineKind::Pptx;
    let mut options = uncompressed_options();
    options.optimize_for = crate::PdfOptimizeFor::Screen;
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(crate::PdfDocumentKind::Pptx);

    let uncropped = String::from_utf8_lossy(&render(&document, &options).unwrap()).into_owned();
    assert!(uncropped.contains("/Width 95"), "{uncropped}");
    assert!(uncropped.contains("/Height 90"), "{uncropped}");

    image.crop = Some(common::ImageCrop {
      right: 17.0 / 117.0,
      ..Default::default()
    });
    let mut document = image_document(image);
    document.engine_kind = common::LayoutEngineKind::Pptx;
    let cropped = String::from_utf8_lossy(&render(&document, &options).unwrap()).into_owned();
    assert!(cropped.contains("/Width 160"), "{cropped}");
    assert!(cropped.contains("/Height 90"), "{cropped}");
  }

  #[test]
  fn direct_writer_horizontal_and_vertical_image_flips_are_independent() {
    let mut horizontal = test_image_item(opaque_test_png());
    horizontal.flip_horizontal = true;
    let horizontal_pdf = String::from_utf8_lossy(
      &render(&image_document(horizontal), &uncompressed_options()).unwrap(),
    )
    .into_owned();
    assert!(horizontal_pdf.contains("-30 0 0 -40 30 40 cm/Im0 Do"));

    let mut vertical = test_image_item(opaque_test_png());
    vertical.flip_vertical = true;
    let vertical_pdf =
      String::from_utf8_lossy(&render(&image_document(vertical), &uncompressed_options()).unwrap())
        .into_owned();
    assert!(vertical_pdf.contains("30 0 0 40 0 0 cm/Im0 Do"));
  }

  #[test]
  fn direct_writer_rotates_an_image_about_its_frame_center() {
    let mut image = test_image_item(opaque_test_png());
    image.rotation_degrees = 90.0;
    let pdf =
      String::from_utf8_lossy(&render(&image_document(image), &uncompressed_options()).unwrap())
        .into_owned();
    let matrices = content_matrices(&pdf);
    assert_eq!(matrices.len(), 3, "{pdf}");
    assert_matrix_near(matrices[1], [0.0, 1.0, -1.0, 0.0, 45.0, 25.0]);
    assert_eq!(matrices[2], [30.0, 0.0, 0.0, -40.0, 0.0, 40.0]);
  }

  #[test]
  fn direct_writer_vectorizes_plain_svg_and_sniffs_metafile_bytes_before_fallback() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
      <g transform="translate(1 2)"><path d="M0 0L8 0L4 7Z" fill="#123456"/></g>
    </svg>"##;
    let mut svg = test_image_item(svg.to_vec());
    svg.content_type = "application/octet-stream".into();
    let pdf =
      String::from_utf8_lossy(&render(&image_document(svg), &uncompressed_options()).unwrap())
        .into_owned();
    assert!(!pdf.contains("/Subtype/Image"), "{pdf}");
    assert!(pdf.contains("0.07058824 0.20392157 0.3372549 rg"), "{pdf}");
    assert!(pdf.contains("0 0 m 8 0 l 4 7 l"), "{pdf}");
    assert!(pdf.contains("f\n"), "{pdf}");

    let mut metafile = test_image_item(opaque_test_png());
    metafile.content_type = "image/x-emf".into();
    let pdf =
      String::from_utf8_lossy(&render(&image_document(metafile), &uncompressed_options()).unwrap())
        .into_owned();
    assert!(pdf.contains("/Subtype/Image"), "{pdf}");
    assert!(pdf.contains("/Im0 Do"), "{pdf}");
  }

  #[test]
  fn office_omits_a_picture_with_a_broken_emf_record_boundary() {
    let mut data = vec![0_u8; 96];
    for (offset, value) in [
      (0, 1_u32),
      (4, 88),
      (40, emfsdk::emf::EMF_SIGNATURE),
      (88, 57),
      (92, 256),
    ] {
      data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let mut image = test_image_item(data);
    image.content_type = "image/x-emf".into();
    let document = image_document(image);
    let mut options = uncompressed_options();
    assert!(render(&document, &options).is_err());
    for kind in [crate::PdfDocumentKind::Pptx, crate::PdfDocumentKind::Docx] {
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(kind);
      let pdf = render(&document, &options).unwrap();
      assert!(!String::from_utf8_lossy(&pdf).contains("/Subtype/Image"));
    }
  }

  #[test]
  fn direct_writer_applies_svg_group_opacity_once() {
    for (shapes, forms, alpha) in [
      (
        r#"<rect width="8" height="8" fill-opacity=".5"/>"#,
        0,
        "/ca 0.2509804",
      ),
      (
        r#"<path stroke="red" fill="none" d="M1 1L8 8"/>"#,
        0,
        "/CA 0.5019608",
      ),
      (
        r#"<rect width="8" height="8" stroke="red"/>"#,
        1,
        "/ca 0.5019608",
      ),
      (
        r#"<rect width="8" height="8"/><circle cx="6" cy="6" r="3" fill="red"/>"#,
        1,
        "/ca 0.5019608",
      ),
    ] {
      let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
        <rect width="10" height="10" fill="white"/><g opacity=".5">{shapes}</g></svg>"#
      );
      let mut image = test_image_item(svg.into_bytes());
      image.content_type = "image/svg+xml".into();
      let doc = image_document(image);
      let bytes = render(&doc, &uncompressed_options()).unwrap();
      let pdf = String::from_utf8_lossy(&bytes);
      assert!(!pdf.contains("/Subtype/Image"), "{pdf}");
      assert_eq!(pdf.matches("/Subtype/Form").count(), forms, "{pdf}");
      assert_eq!(pdf.matches("/I true").count(), forms, "{pdf}");
      assert_eq!(pdf.matches(alpha).count(), 1, "{pdf}");

      let mut options = archival_options();
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(crate::PdfDocumentKind::Docx);
      let bytes = render(&doc, &options).unwrap();
      let pdf = String::from_utf8_lossy(&bytes);
      assert!(pdf.contains("/Subtype/Image"), "{pdf}");
      assert!(!pdf.contains("/Subtype/Form"), "{pdf}");
      assert!(!pdf.contains("/SMask"), "{pdf}");
    }
  }

  #[test]
  fn direct_writer_rasterizes_svg_compositing_at_the_fixed_output_density() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="40">
      <defs><linearGradient id="g"><stop offset="0" stop-color="#102030"/><stop offset="1" stop-color="#f0e0d0"/></linearGradient></defs>
      <rect width="30" height="40" fill="url(#g)"/>
    </svg>"##;
    let mut image = test_image_item(svg.to_vec());
    image.content_type = "image/svg+xml".into();
    let pdf =
      String::from_utf8_lossy(&render(&image_document(image), &uncompressed_options()).unwrap())
        .into_owned();

    assert_eq!(pdf.matches("/Subtype/Image").count(), 1, "{pdf}");
    assert!(pdf.contains("/Width 84/Height 112"), "{pdf}");
    assert!(pdf.contains("/Interpolate true"), "{pdf}");
    assert!(pdf.contains("/Im0 Do"), "{pdf}");

    let mut archival_image = test_image_item(svg.to_vec());
    archival_image.content_type = "image/svg+xml".into();
    let archival_options = archival_options();
    let archival_pdf =
      String::from_utf8_lossy(&render(&image_document(archival_image), &archival_options).unwrap())
        .into_owned();
    assert!(
      !archival_pdf.contains("/Interpolate true"),
      "{archival_pdf}"
    );
  }

  #[test]
  fn direct_writer_lowers_only_the_closed_office_math_svg_scene() {
    let office_math = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
      <defs><clipPath id="math-semantic-clip" clipPathUnits="userSpaceOnUse"><path d="M0 0L0 0"/></clipPath></defs>
      <rect x="1" y="2" width="5" height="4" fill="#123456" fill-opacity="0.5"/>
      <path d="M2 10L8 10L5 4Z" transform="matrix(1 0 0 -1 0 14)" fill="#abcdef" stroke="#102030" stroke-width="0.5" stroke-linejoin="round" paint-order="fill stroke"/>
      <text id="ooxmlsdk-math-visible-0" visibility="hidden" x="0" y="0" transform="translate(2 15) scale(0.9 1)" font-family="DejaVu Sans" font-size="12" fill="#00000a">x</text>
      <g clip-path="url(#math-semantic-clip)"><text id="ooxmlsdk-math-semantic-1" visibility="hidden" x="0" y="0" transform="translate(2 15) scale(0.9 1)" font-family="DejaVu Sans" font-size="12" font-weight="normal" font-style="normal" fill="#00000a" fill-opacity="1" stroke="none" xml:space="preserve">x</text></g>
      <g clip-path="url(#math-semantic-clip)"><text id="ooxmlsdk-math-semantic-2-gid-3" visibility="hidden" x="0" y="0" transform="translate(8 15) scale(1 1)" font-family="DejaVu Sans" font-size="12" font-weight="normal" font-style="normal" fill="#00000a" fill-opacity="1" stroke="none" xml:space="preserve"> </text></g>
      <line x1="1" y1="18" x2="19" y2="18" stroke="#445566" stroke-width="0.2" stroke-linecap="butt"/>
    </svg>"##;
    let mut image = test_image_item(office_math.to_vec());
    image.content_type = "application/vnd.ooxmlsdk.office-math+xml".into();
    let pdf =
      String::from_utf8_lossy(&render(&image_document(image), &uncompressed_options()).unwrap())
        .into_owned();
    assert!(pdf.contains("/Subtype/Type0"), "{pdf}");
    assert!(!pdf.contains("/Subtype/Image"), "{pdf}");
    assert!(pdf.contains("0 0 20 20 re\nW\nn"), "{pdf}");
    assert!(pdf.contains("0 0 m 0 0 l\nW\nn"), "{pdf}");
    assert!(pdf.contains("/F0 12 Tf"), "{pdf}");
    assert!(pdf.contains(")Tj"), "{pdf}");
    assert!(pdf.contains("(\\000\\002)Tj"), "{pdf}");

    let whitespace_without_exact_gid = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" viewBox="0 0 10 10">
      <defs><clipPath id="math-semantic-clip" clipPathUnits="userSpaceOnUse"><path d="M0 0L0 0"/></clipPath></defs>
      <g clip-path="url(#math-semantic-clip)"><text id="ooxmlsdk-math-semantic-0" visibility="hidden" x="0" y="0" transform="translate(1 8) scale(1 1)" font-family="DejaVu Sans" font-size="8" font-weight="normal" font-style="normal" fill="#000000" fill-opacity="1" stroke="none" xml:space="preserve"> </text></g>
    </svg>"##;
    let mut whitespace_without_exact_gid_image =
      test_image_item(whitespace_without_exact_gid.to_vec());
    whitespace_without_exact_gid_image.content_type =
      "application/vnd.ooxmlsdk.office-math+xml".into();
    assert!(matches!(
      render(
        &image_document(whitespace_without_exact_gid_image),
        &uncompressed_options()
      ),
      Err(PdfError::DirectWriterUnsupported {
        feature: "OfficeMath SVG dropped semantic carrier without exact GID"
      })
    ));

    let unsupported_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
      <defs><linearGradient id="g"><stop offset="0" stop-color="#000"/><stop offset="1" stop-color="#fff"/></linearGradient></defs>
      <rect width="10" height="10" fill="url(#g)"/>
    </svg>"##;
    let mut unsupported_image = test_image_item(unsupported_svg.to_vec());
    unsupported_image.content_type = "application/vnd.ooxmlsdk.office-math+xml".into();
    assert!(matches!(
      render(&image_document(unsupported_image), &uncompressed_options()),
      Err(PdfError::DirectWriterUnsupported {
        feature: "OfficeMath SVG paint servers"
      })
    ));
  }

  #[test]
  fn direct_writer_serializes_only_a_complete_metafile_vector_scene() {
    use emfsdk_render::MetafileFillOperation::Polygon;
    use ooxmlsdk_layout::render::emf_wmf::{
      MetafileVectorFill, MetafileVectorFillRule, MetafileVectorPoint,
    };

    let fills = [
      Polygon(MetafileVectorFill {
        subpaths: vec![
          vec![
            MetafileVectorPoint { x: 0.0, y: 0.0 },
            MetafileVectorPoint { x: 1.0, y: 0.0 },
            MetafileVectorPoint { x: 1.0, y: 1.0 },
            MetafileVectorPoint { x: 0.0, y: 1.0 },
          ],
          vec![
            MetafileVectorPoint { x: 0.25, y: 0.25 },
            MetafileVectorPoint { x: 0.75, y: 0.25 },
            MetafileVectorPoint { x: 0.75, y: 0.75 },
            MetafileVectorPoint { x: 0.25, y: 0.75 },
          ],
        ],
        color: [255, 0, 0],
        fill_rule: MetafileVectorFillRule::Alternate,
      }),
      Polygon(MetafileVectorFill {
        subpaths: vec![vec![
          MetafileVectorPoint { x: 0.0, y: 0.0 },
          MetafileVectorPoint { x: 0.5, y: 1.0 },
          MetafileVectorPoint { x: 1.0, y: 0.0 },
        ]],
        color: [0, 0, 255],
        fill_rule: MetafileVectorFillRule::Winding,
      }),
    ];
    let mut content = Content::with_settings(Settings { pretty: false });
    write_metafile_vector_fills(&mut content, &paint_metafile_item(), &fills).unwrap();
    let stream = String::from_utf8(content.finish().into_vec()).unwrap();
    let tokens = stream
      .split_ascii_whitespace()
      .collect::<Vec<_>>()
      .join(" ");

    assert!(tokens.contains("1 0 0 1 10 20 cm"), "{stream}");
    assert!(tokens.contains("0 0 m 30 0 l 30 40 l 0 40 l h"), "{stream}");
    assert!(tokens.contains("7.5 10 m 22.5 10 l 22.5 30 l"), "{stream}");
    assert!(tokens.contains("1 0 0 rg f*"), "{stream}");
    assert!(tokens.contains("0 0 1 rg f"), "{stream}");
    assert!(!tokens.contains(" Do"), "{stream}");

    let invalid = [Polygon(MetafileVectorFill {
      subpaths: vec![vec![MetafileVectorPoint {
        x: f32::NAN,
        y: 0.0,
      }]],
      color: [0, 0, 0],
      fill_rule: MetafileVectorFillRule::Winding,
    })];
    let mut untouched = Content::with_settings(Settings { pretty: false });
    assert!(matches!(
      write_metafile_vector_fills(&mut untouched, &paint_metafile_item(), &invalid),
      Err(PdfError::Writer(message))
        if message == "metafile vector scene contains a non-finite point"
    ));
    assert!(untouched.finish().into_vec().is_empty());
  }

  #[test]
  fn direct_writer_keeps_clipped_metafile_cosmetic_pens_on_both_picture_axes() {
    use ooxmlsdk_layout::render::emf_wmf::{
      MetafileVectorDraw, MetafileVectorDrawing, MetafileVectorFill, MetafileVectorFillRule,
      MetafileVectorPoint,
    };
    let subpaths = vec![vec![
      MetafileVectorPoint { x: 0.0, y: 0.5 },
      MetafileVectorPoint { x: 1.0, y: 0.5 },
    ]];
    let drawing = MetafileVectorDrawing {
      operations: vec![
        MetafileVectorDraw::Fill {
          fill_alpha: 255,
          fill: MetafileVectorFill {
            subpaths: subpaths.clone(),
            color: [255, 0, 0],
            fill_rule: MetafileVectorFillRule::Alternate,
          },
          clip: None,
          excluded_clip: None,
        },
        MetafileVectorDraw::Stroke {
          subpaths,
          color: [0, 0, 255],
          width: [0.1, 0.05],
          interior_clip: None,
          line_cap: ooxmlsdk_layout::render::emf_wmf::MetafileVectorLineCap::Square,
          line_join: emfsdk_render::MetafileVectorLineJoin::Round,
          dash: emfsdk_render::MetafileVectorDash::Solid,
          closed: false,
          clip: Some([0.25, 0.0, 0.75, 1.0]),
          excluded_clip: None,
        },
      ],
    };
    let mut content = Content::with_settings(Settings { pretty: false });
    let no_bitmaps = |_: &mut Content, _: super::MetafileResource<'_>, _: f32, _: f32| {
      unreachable!("vector-only fixture")
    };
    write_metafile_drawing_content(&mut content, &paint_metafile_item(), &drawing, no_bitmaps)
      .unwrap();
    let stream = String::from_utf8(content.finish().into_vec()).unwrap();
    let tokens = stream
      .split_ascii_whitespace()
      .collect::<Vec<_>>()
      .join(" ");
    assert!(tokens.contains("7.5 0 15 40 re W n"), "{stream}");
    assert!(tokens.contains("3 0 0 2 0 0 cm"), "{stream}");
    assert!(tokens.contains("1 w 2 J 1 j 0 0 1 RG"), "{stream}");
    assert!(tokens.contains("0 10 m 10 10 l S"), "{stream}");
    assert!(tokens.find("1 0 0 rg f*").unwrap() < tokens.find("0 0 1 RG").unwrap());
    assert!(!tokens.contains(" Do"));
    let mut invalid = drawing;
    let MetafileVectorDraw::Stroke { width, .. } = &mut invalid.operations[1] else {
      unreachable!()
    };
    width[0] = f32::NAN;
    let mut content = Content::with_settings(Settings { pretty: false });
    assert!(
      write_metafile_drawing_content(&mut content, &paint_metafile_item(), &invalid, no_bitmaps)
        .is_err()
    );
    assert!(
      content.finish().is_empty(),
      "invalid input must not leave partial output"
    );
  }

  #[test]
  fn direct_writer_tags_image_links_and_removes_the_external_counterexample() {
    let target = "https://example.test/image";
    let mut linked = test_image_item(opaque_test_png());
    linked.hyperlink_url = Some(target.into());
    let document = image_document(linked);
    let mut options = uncompressed_options();
    options.general.tagged_pdf = true;

    let pdf = String::from_utf8_lossy(&render(&document, &options).unwrap()).into_owned();
    assert!(pdf.contains("/Subtype/Link"), "{pdf}");
    assert!(pdf.contains("/Rect[10 39.96 40 79.96]"), "{pdf}");
    assert!(pdf.contains(&format!("/Contents({target})")), "{pdf}");
    assert!(pdf.contains("/StructParent 0"), "{pdf}");
    assert!(pdf.contains("/S/Link"), "{pdf}");
    assert!(pdf.contains("/Type/OBJR"), "{pdf}");
    assert!(pdf.contains("/ParentTreeNextKey 1"), "{pdf}");
    assert!(!pdf.contains("/StructParents"), "{pdf}");

    options.links.default_action = crate::PdfLinkDefaultAction::RemoveExternalLinks;
    let removed = String::from_utf8_lossy(&render(&document, &options).unwrap()).into_owned();
    assert!(!removed.contains("/Subtype/Link"), "{removed}");
    assert!(!removed.contains("/StructParent"), "{removed}");
    assert!(!removed.contains("/Type/OBJR"), "{removed}");
    assert!(!removed.contains("/ParentTree"), "{removed}");
  }

  #[test]
  fn direct_writer_omits_hidden_text_and_decorations_before_font_preparation() {
    let style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      hidden: true,
      underline: true,
      strikethrough: true,
      highlight: Some(color(255, 255, 0, u8::MAX)),
      color: color(255, 0, 0, u8::MAX),
      ..Default::default()
    };
    let options = uncompressed_options();
    let blank = render(&blank_document(&[(612.0, 792.0)]), &options).unwrap();
    for source in ["", "SECRET", "\tSECRET\t"] {
      let document = text_document(source, style.clone());
      assert_eq!(render(&document, &options).unwrap(), blank);
    }

    let hidden = text_document("SECRET", style.clone()).pages.remove(0).items;
    for flatten_identity in [false, true] {
      let mut grouped = blank_document(&[(612.0, 792.0)]);
      grouped.pages[0]
        .items
        .push(common::DisplayItem::Group(common::CompositingGroup {
          mask: None,
          clip: None,
          transform: Some(common::Transform {
            dx: Pt(10.0),
            dy: Pt(20.0),
            ..Default::default()
          }),
          blend_mode: common::BlendMode::Normal,
          opacity: 1.0,
          flatten_identity,
          inherit_text_line_owner: true,
          items: hidden.clone(),
        }));
      let bytes = render(&grouped, &options).unwrap();
      let pdf = String::from_utf8_lossy(&bytes);
      assert!(!pdf.contains("/Subtype/Type0"), "{pdf}");
      assert!(!pdf.contains("\nBT "), "{pdf}");
    }

    let visible = text_document(
      "SECRET",
      common::TextStyle {
        hidden: false,
        ..style
      },
    );
    let bytes = render(&visible, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("/Subtype/Type0"), "{pdf}");
    assert!(pdf.contains("\nBT "), "{pdf}");
    assert!(
      pdf.contains("1 1 0 rg"),
      "visible highlight must survive: {pdf}"
    );
  }

  #[test]
  fn direct_writer_embeds_ordinary_text_as_positioned_type0_cid_glyphs() {
    let document = text_document(
      "aaaa",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(12.0),
        color: color(12, 34, 56, u8::MAX),
        ..Default::default()
      },
    );

    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("/Subtype/Type0"));
    assert!(pdf.contains("/Encoding/Identity-H"));
    assert!(pdf.contains("/Subtype/CIDFontType2"));
    assert!(pdf.contains("/CIDToGIDMap/Identity"));
    assert!(pdf.contains("/ToUnicode"));
    assert!(pdf.contains("/FontFile2"));
    let expected_color = format!(
      "{} {} {} rg",
      f32::from(12_u8) / f32::from(u8::MAX),
      f32::from(34_u8) / f32::from(u8::MAX),
      f32::from(56_u8) / f32::from(u8::MAX),
    );
    assert!(pdf.contains(&expected_color), "{pdf}");
    assert!(pdf.contains("BT"));
    assert!(pdf.contains("1 0 0 -1 72 "));
    assert!(pdf.contains(" Tm"));
    assert!(pdf.contains("TJ"));
  }

  #[test]
  fn direct_writer_culls_fully_off_page_prepared_text_but_keeps_edge_intersections() {
    let style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      ..Default::default()
    };
    let mut outside = text_document("outside", style.clone());
    let common::DisplayItem::Text(text) = &mut outside.pages[0].items[0] else {
      unreachable!();
    };
    text.origin.x = Pt(621.0);
    let outside_pdf =
      String::from_utf8_lossy(&render(&outside, &uncompressed_options()).unwrap()).into_owned();
    assert!(!outside_pdf.contains("/Subtype/Type0"), "{outside_pdf}");
    assert!(!outside_pdf.contains("\nBT "), "{outside_pdf}");

    // A merged cell can own this page even when its complete glyph payload
    // lies on another page. Its explicit ownership survives physical culling;
    // a paint clip still suppresses all ink outside the worksheet page band.
    let common::DisplayItem::Text(text) = &mut outside.pages[0].items[0] else {
      unreachable!();
    };
    let owner = common::Rect {
      origin: common::Point {
        x: Pt(36.0),
        y: Pt(36.0),
      },
      size: Size {
        width: Pt(540.0),
        height: Pt(720.0),
      },
    };
    text.paint_clip = Some(owner);
    let clipped_only_pdf =
      String::from_utf8_lossy(&render(&outside, &uncompressed_options()).unwrap()).into_owned();
    assert!(!clipped_only_pdf.contains("\nBT "), "{clipped_only_pdf}");
    let common::DisplayItem::Text(text) = &mut outside.pages[0].items[0] else {
      unreachable!();
    };
    text.page_culling_bounds = Some(owner);
    let owned_pdf =
      String::from_utf8_lossy(&render(&outside, &uncompressed_options()).unwrap()).into_owned();
    assert_eq!(owned_pdf.matches("\nBT ").count(), 1, "{owned_pdf}");
    assert!(owned_pdf.contains("36 36 540 720 re\nW\nn"), "{owned_pdf}");
    let common::DisplayItem::Text(text) = &mut outside.pages[0].items[0] else {
      unreachable!();
    };
    text.page_culling_bounds.as_mut().unwrap().origin.x = Pt(621.0);
    let unowned_pdf =
      String::from_utf8_lossy(&render(&outside, &uncompressed_options()).unwrap()).into_owned();
    assert!(!unowned_pdf.contains("\nBT "), "{unowned_pdf}");

    let mut crossing = text_document("crossing", style);
    let common::DisplayItem::Text(text) = &mut crossing.pages[0].items[0] else {
      unreachable!();
    };
    text.origin.x = Pt(600.0);
    let crossing_pdf =
      String::from_utf8_lossy(&render(&crossing, &uncompressed_options()).unwrap()).into_owned();
    assert!(crossing_pdf.contains("/Subtype/Type0"), "{crossing_pdf}");
    assert_eq!(crossing_pdf.matches("\nBT ").count(), 1, "{crossing_pdf}");
  }

  #[test]
  fn direct_writer_keeps_tab_advance_and_decorations_without_painting_a_tab_glyph() {
    let style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      ..Default::default()
    };
    let document = text_document("A\tB", style.clone());
    let options = uncompressed_options();
    let paint = super::super::paint::prepare_for_direct(&document, &options);
    let super::super::paint::PaintItem::Text(text) = &paint.pages[0].items[0] else {
      unreachable!();
    };
    assert_eq!(text.portions.len(), 3);
    assert_eq!(
      text
        .portions
        .iter()
        .map(|portion| portion.kind)
        .collect::<Vec<_>>(),
      [
        super::super::paint::PaintTextPortionKind::Text,
        super::super::paint::PaintTextPortionKind::Tab,
        super::super::paint::PaintTextPortionKind::Text,
      ]
    );
    let tab = &text.portions[1];
    assert_eq!(text.item.text.get(tab.text_range.clone()), Some("\t"));
    assert!(tab.width_pt > 0.0);
    assert!(
      (text.portions[2].x_pt - (tab.x_pt + tab.width_pt)).abs() <= 1.0e-4,
      "following text origin {} does not include tab advance {} + {}",
      text.portions[2].x_pt,
      tab.x_pt,
      tab.width_pt
    );

    let mut tab_without_glyphs = text.as_ref().clone();
    tab_without_glyphs.portions[1].glyphs = None;
    assert!(ensure_ordinary_text_supported(&tab_without_glyphs).is_ok());

    let mut invalid_tab = text.as_ref().clone();
    invalid_tab.portions[1].text_range = 0..1;
    assert!(matches!(
      ensure_ordinary_text_supported(&invalid_tab),
      Err(PdfError::Writer(message))
        if message == "tab text portion must cover exactly one tab character"
    ));

    let pdf = String::from_utf8_lossy(&render(&document, &options).unwrap()).into_owned();
    assert_eq!(pdf.matches("\nBT ").count(), 2, "{pdf}");

    let decorated = text_document(
      "\t",
      common::TextStyle {
        underline: true,
        ..style
      },
    );
    let decorated_pdf =
      String::from_utf8_lossy(&render(&decorated, &options).unwrap()).into_owned();
    assert!(!decorated_pdf.contains("/Subtype/Type0"), "{decorated_pdf}");
    assert!(!decorated_pdf.contains("\nBT "), "{decorated_pdf}");
    assert!(decorated_pdf.contains("\nS\n"), "{decorated_pdf}");
  }

  #[test]
  fn direct_writer_single_path_semantics_follow_each_rigid_glyph() {
    let point = |x, y| common::Point { x: Pt(x), y: Pt(y) };
    let warp = common::TextWarp {
      source_bounds: common::Rect {
        origin: point(72.0, 74.0),
        size: Size {
          width: Pt(100.0),
          height: Pt(12.0),
        },
      },
      paint_bounds: common::Rect {
        origin: point(72.0, 72.0),
        size: Size {
          width: Pt(100.0),
          height: Pt(50.0),
        },
      },
      boundaries: vec![vec![
        common::PathCommand::MoveTo(point(72.0, 122.0)),
        common::PathCommand::CubicTo {
          control1: point(82.0, 72.0),
          control2: point(162.0, 72.0),
          end: point(172.0, 122.0),
        },
      ]],
      word_envelope: false,
      envelope_samples: None,
      follow_path: None,
      vml_fit_path: None,
      vml_trim_band: None,
    };
    let mut warp = warp;
    warp.follow_path = common::TextFollowPath::from_path(0.8, &warp.boundaries[0]);
    let style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      pdf_glyph_outlines: true,
      pdf_glyph_outline_options: Some(Arc::new(common::PdfGlyphOutlineOptions {
        semantic_text_overlay: true,
        text_warp: Some(Arc::new(warp)),
        ..Default::default()
      })),
      ..Default::default()
    };
    let pdf = render(&text_document("A B", style), &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&pdf);
    assert!(pdf.contains("/ToUnicode"));
    assert!(pdf.contains("/ca 0"));
    let content = object_body(&pdf, 4);
    assert_eq!(content.matches("BT").count(), 2, "{content}");
    assert!(content.split_ascii_whitespace().any(|token| token == "f*"));
    let tokens = content.split_ascii_whitespace().collect::<Vec<_>>();
    let transforms = tokens
      .iter()
      .enumerate()
      .filter_map(|(index, token)| {
        if *token != "cm" || index < 6 {
          return None;
        }
        let values = tokens[index - 6..index]
          .iter()
          .map(|value| value.parse::<f32>())
          .collect::<std::result::Result<Vec<_>, _>>()
          .ok()?;
        ((values[0].hypot(values[1]) - 0.8).abs() < 0.0001).then_some(values)
      })
      .collect::<Vec<_>>();
    assert_eq!(transforms.len(), 2, "{content}");
    assert_ne!(transforms[0][..4], transforms[1][..4]);
  }

  #[test]
  fn direct_writer_paints_solid_glyph_paths_and_keeps_only_the_requested_semantic_layer() {
    let outlined_style = |semantic_text_overlay| common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(235, 233, 233, u8::MAX),
      outline_color: Some(color(57, 82, 116, u8::MAX)),
      outline_width: Pt(0.5),
      pdf_glyph_outlines: true,
      pdf_glyph_outline_options: Some(Arc::new(common::PdfGlyphOutlineOptions {
        semantic_text_overlay,
        outline_stroke: Some(common::Stroke {
          width: Pt(0.5),
          color: color(57, 82, 116, u8::MAX),
          cap: Some(common::StrokeCap::Flat),
          join: Some(common::StrokeJoin::Round),
          compound: Some(common::StrokeCompound::Single),
          alignment: Some(common::StrokeAlignment::Center),
          ..Default::default()
        }),
        ..Default::default()
      })),
      ..Default::default()
    };

    let semantic = String::from_utf8_lossy(
      &render(
        &text_document("Mills", outlined_style(true)),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    assert!(semantic.contains("/Subtype/Type0"), "{semantic}");
    assert!(semantic.contains("/ToUnicode"), "{semantic}");
    assert!(semantic.contains("/ca 0"), "{semantic}");
    let semantic_content = object_body(&semantic, 4);
    let semantic_tokens = semantic_content
      .split_ascii_whitespace()
      .collect::<Vec<_>>();
    assert!(semantic_content.contains("0 0 0 rg"), "{semantic_content}");
    assert!(semantic_content.contains("0.5 w"), "{semantic_content}");
    assert!(semantic_content.contains("1 j"), "{semantic_content}");
    assert!(semantic_tokens.contains(&"f*"), "{semantic_content}");
    assert!(semantic_tokens.contains(&"S"), "{semantic_content}");

    let paths_only = String::from_utf8_lossy(
      &render(
        &text_document("Mills", outlined_style(false)),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    assert!(!paths_only.contains("/Subtype/Type0"), "{paths_only}");
    assert!(!paths_only.contains("/ToUnicode"), "{paths_only}");
    let paths_only_content = object_body(&paths_only, 4);
    let paths_only_tokens = paths_only_content
      .split_ascii_whitespace()
      .collect::<Vec<_>>();
    assert!(!paths_only_content.contains("BT"), "{paths_only_content}");
    assert!(!paths_only.contains("/ca 0"), "{paths_only}");
    assert!(paths_only_content.contains("0.5 w"), "{paths_only_content}");
    assert!(paths_only_tokens.contains(&"f*"), "{paths_only_content}");
    assert!(paths_only_tokens.contains(&"S"), "{paths_only_content}");
  }

  #[test]
  fn powerpoint_round_system_dots_repeat_every_two_pen_widths() {
    let style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      outline_color: Some(color(57, 82, 116, u8::MAX)),
      outline_width: Pt(1.5),
      pdf_glyph_outlines: true,
      pdf_glyph_outline_options: Some(Arc::new(common::PdfGlyphOutlineOptions {
        outline_stroke: Some(common::Stroke {
          width: Pt(1.5),
          color: color(57, 82, 116, u8::MAX),
          cap: Some(common::StrokeCap::Round),
          preset_dash: Some(common::StrokeDashPreset::SystemDot),
          ..Default::default()
        }),
        ..Default::default()
      })),
      ..Default::default()
    };
    let document = text_document("B", style);
    let mut options = uncompressed_options();
    let content = |options: &PdfOptions| {
      let pdf = render(&document, options).unwrap();
      object_body(&String::from_utf8_lossy(&pdf), 4).to_owned()
    };
    assert!(!content(&options).contains("[0 3]0 d"));
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(crate::PdfDocumentKind::Pptx);
    let page = content(&options);
    assert!(page.contains("[0 3]0 d"), "{page}");
  }

  #[test]
  fn direct_writer_uses_one_shading_pattern_for_glyph_fill_and_expanded_gradient_stroke() {
    let gradient = common::GradientFill {
      stops: vec![
        common::GradientStop {
          position: 0.0,
          color: color(251, 251, 251, 128),
          scheme: None,
        },
        common::GradientStop {
          position: 0.86,
          color: color(68, 114, 196, 128),
          scheme: None,
        },
      ],
      angle_degrees: Some(90.0),
      ..Default::default()
    };
    let outlined_style = |gradient: common::GradientFill<'static>| common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(235, 233, 233, u8::MAX),
      pdf_glyph_outlines: true,
      pdf_glyph_outline_options: Some(Arc::new(common::PdfGlyphOutlineOptions {
        semantic_text_overlay: false,
        fill: Some(common::Fill::Gradient(gradient.clone())),
        outline_fill: Some(common::Fill::Gradient(gradient)),
        outline_stroke: Some(common::Stroke {
          width: Pt(2.0),
          cap: Some(common::StrokeCap::Flat),
          join: Some(common::StrokeJoin::Round),
          compound: Some(common::StrokeCompound::Single),
          alignment: Some(common::StrokeAlignment::Center),
          ..Default::default()
        }),
        ..Default::default()
      })),
      ..Default::default()
    };

    let pdf = String::from_utf8_lossy(
      &render(
        &text_document("Gradient", outlined_style(gradient.clone())),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    assert_eq!(pdf.matches("/ShadingType 2").count(), 1, "{pdf}");
    assert_eq!(pdf.matches("/PatternType 2").count(), 1, "{pdf}");
    assert_eq!(pdf.matches("/Pattern cs/P0 scn").count(), 2, "{pdf}");
    assert!(pdf.contains("/ca 0.5019608"), "{pdf}");
    assert!(!pdf.contains("/SMask"), "{pdf}");
    assert!(!pdf.contains("/Sh0 sh"), "{pdf}");
    let content = object_body(&pdf, 4);
    let tokens = content.split_ascii_whitespace().collect::<Vec<_>>();
    assert!(tokens.contains(&"f*"), "{content}");
    assert!(tokens.contains(&"f"), "{content}");
    assert!(!tokens.contains(&"S"), "{content}");

    let mut variable_alpha = gradient;
    variable_alpha.stops[1].color.a = 64;
    let pdf = String::from_utf8_lossy(
      &render(
        &text_document("Gradient", outlined_style(variable_alpha)),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    assert_eq!(pdf.matches("/ShadingType 2").count(), 2, "{pdf}");
    assert_eq!(pdf.matches("/PatternType 2").count(), 1, "{pdf}");
    assert_eq!(pdf.matches("/GSM0 gs").count(), 2, "{pdf}");
    assert_eq!(pdf.matches("/SMask").count(), 1, "{pdf}");
    assert!(pdf.contains("/S/Luminosity"), "{pdf}");
    assert!(pdf.contains("/CS/DeviceGray"), "{pdf}");
    assert!(pdf.contains("/ColorSpace/DeviceGray"), "{pdf}");
    assert!(pdf.contains("/BC[0]"), "{pdf}");
    assert!(pdf.contains("/BBox[0 0 612 792]"), "{pdf}");
    assert!(pdf.contains("/ExtGState<</GSM0"), "{pdf}");
    assert!(!pdf.contains("/ca 0.5019608"), "{pdf}");
  }

  #[test]
  fn direct_writer_expands_shape_gradient_strokes_for_raw_and_prepared_pages() {
    let gradient = common::GradientFill {
      stops: vec![
        common::GradientStop {
          position: 0.0,
          color: color(31, 73, 125, 255),
          scheme: None,
        },
        common::GradientStop {
          position: 0.5,
          color: color(99, 37, 35, 255),
          scheme: None,
        },
        common::GradientStop {
          position: 1.0,
          color: color(247, 150, 70, 255),
          scheme: None,
        },
      ],
      angle_degrees: Some(90.0),
      definition_bounds: Some(common::Rect {
        origin: common::Point {
          x: Pt(100.0),
          y: Pt(100.0),
        },
        size: Size {
          width: Pt(120.0),
          height: Pt(60.0),
        },
      }),
      ..Default::default()
    };
    let gradient_path = || {
      common::DisplayItem::Path(common::PathItem {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(100.0),
            y: Pt(100.0),
          },
          size: Size {
            width: Pt(120.0),
            height: Pt(60.0),
          },
        },
        commands: vec![
          common::PathCommand::MoveTo(common::Point {
            x: Pt(100.0),
            y: Pt(100.0),
          }),
          common::PathCommand::LineTo(common::Point {
            x: Pt(220.0),
            y: Pt(100.0),
          }),
          common::PathCommand::LineTo(common::Point {
            x: Pt(220.0),
            y: Pt(160.0),
          }),
          common::PathCommand::LineTo(common::Point {
            x: Pt(100.0),
            y: Pt(160.0),
          }),
          common::PathCommand::Close,
        ],
        closed: true,
        fill: common::Fill::None,
        stroke: Some(common::Stroke {
          width: Pt(10.0),
          preset_dash: Some(common::StrokeDashPreset::Solid),
          cap: Some(common::StrokeCap::Flat),
          join: Some(common::StrokeJoin::Round),
          compound: Some(common::StrokeCompound::Single),
          alignment: Some(common::StrokeAlignment::Center),
          gradient: Some(gradient.clone()),
          ..Default::default()
        }),
        ..Default::default()
      })
    };

    let mut raw = blank_document(&[(320.0, 260.0)]);
    raw.engine_kind = common::LayoutEngineKind::Pptx;
    raw.pages[0].items.push(gradient_path());

    let mut prepared = raw.clone();
    prepared.pages[0]
      .items
      .push(common::DisplayItem::LinkArea(common::LinkArea {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(1.0),
            y: Pt(1.0),
          },
          size: Size {
            width: Pt(1.0),
            height: Pt(1.0),
          },
        },
        target: "https://example.test/".into(),
      }));

    for document in [&raw, &prepared] {
      let pdf =
        String::from_utf8_lossy(&render(document, &uncompressed_options()).unwrap()).into_owned();
      assert_eq!(pdf.matches("/ShadingType 2").count(), 1, "{pdf}");
      assert_eq!(pdf.matches("/PatternType 2").count(), 1, "{pdf}");
      assert!(pdf.contains("/Pattern cs/P0 scn"), "{pdf}");
      assert!(!pdf.contains("/Pattern CS"), "{pdf}");
      let content = object_body(&pdf, 4);
      let tokens = content.split_ascii_whitespace().collect::<Vec<_>>();
      assert!(tokens.contains(&"f"), "{content}");
      assert!(!tokens.contains(&"S"), "{content}");
      assert!(content.contains("95"), "{content}");
      assert!(content.contains("225"), "{content}");
    }
  }

  #[test]
  fn direct_writer_shape_gradient_stroke_freezes_alpha_and_typed_boundaries() {
    let gradient = |alphas: [u8; 2]| common::GradientFill {
      stops: vec![
        common::GradientStop {
          position: 0.0,
          color: color(255, 0, 0, alphas[0]),
          scheme: None,
        },
        common::GradientStop {
          position: 1.0,
          color: color(0, 0, 255, alphas[1]),
          scheme: None,
        },
      ],
      line: Some((
        common::Point {
          x: Pt(20.0),
          y: Pt(50.0),
        },
        common::Point {
          x: Pt(180.0),
          y: Pt(50.0),
        },
      )),
      ..Default::default()
    };
    let path_document = |gradient| {
      let mut document = blank_document(&[(200.0, 100.0)]);
      document.pages[0]
        .items
        .push(common::DisplayItem::Path(common::PathItem {
          bounds: common::Rect {
            origin: common::Point {
              x: Pt(20.0),
              y: Pt(50.0),
            },
            size: Size {
              width: Pt(160.0),
              height: Pt(0.0),
            },
          },
          points: vec![
            common::Point {
              x: Pt(20.0),
              y: Pt(50.0),
            },
            common::Point {
              x: Pt(180.0),
              y: Pt(50.0),
            },
          ],
          stroke: Some(common::Stroke {
            width: Pt(4.0),
            cap: Some(common::StrokeCap::Flat),
            join: Some(common::StrokeJoin::Round),
            gradient: Some(gradient),
            ..Default::default()
          }),
          ..Default::default()
        }));
      document
    };

    let variable = String::from_utf8_lossy(
      &render(
        &path_document(gradient([u8::MAX, 64])),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    assert_eq!(variable.matches("/ShadingType 2").count(), 2, "{variable}");
    assert!(variable.contains("/SMask"), "{variable}");
    assert!(variable.contains("/Pattern cs/P0 scn"), "{variable}");

    let transparent = String::from_utf8_lossy(
      &render(&path_document(gradient([0, 0])), &uncompressed_options()).unwrap(),
    )
    .into_owned();
    assert!(!transparent.contains("/PatternType"), "{transparent}");
    assert!(!transparent.contains("/ShadingType"), "{transparent}");
    assert!(!transparent.contains("/SMask"), "{transparent}");

    let base = common::Stroke {
      width: Pt(2.0),
      gradient: Some(gradient([255, 255])),
      ..Default::default()
    };
    assert!(ensure_stroke_supported(&base, StrokeUse::Path).is_ok());

    let mut compound = base.clone();
    compound.compound = Some(common::StrokeCompound::ThickThin);
    assert!(matches!(
      ensure_path_stroke_supported(&compound, true),
      Err(PdfError::DirectWriterUnsupported {
        feature: "compound gradient strokes"
      })
    ));

    let mut marker = base.clone();
    marker.tail_end = Some(common::StrokeEnd {
      kind: common::StrokeEndKind::Triangle,
      width: common::StrokeEndSize::Medium,
      length: common::StrokeEndSize::Medium,
    });
    assert!(matches!(
      ensure_stroke_supported(&marker, StrokeUse::Path),
      Err(PdfError::DirectWriterUnsupported {
        feature: "gradient stroke endpoint markers"
      })
    ));

    let mut hairline = base.clone();
    hairline.width = Pt(0.0);
    assert!(matches!(
      ensure_stroke_supported(&hairline, StrokeUse::Path),
      Err(PdfError::DirectWriterUnsupported {
        feature: "zero-width gradient strokes"
      })
    ));

    assert!(matches!(
      ensure_stroke_supported(&base, StrokeUse::Line),
      Err(PdfError::DirectWriterUnsupported {
        feature: "gradient strokes on non-path display items"
      })
    ));
  }

  #[test]
  fn direct_writer_expands_closed_compound_paths_for_raw_and_prepared_pages() {
    let compound_path = |compound, commands: bool, alpha| {
      let points = [
        common::Point {
          x: Pt(100.0),
          y: Pt(100.0),
        },
        common::Point {
          x: Pt(220.0),
          y: Pt(100.0),
        },
        common::Point {
          x: Pt(220.0),
          y: Pt(160.0),
        },
        common::Point {
          x: Pt(100.0),
          y: Pt(160.0),
        },
      ];
      common::DisplayItem::Path(common::PathItem {
        bounds: common::Rect {
          origin: points[0],
          size: Size {
            width: Pt(120.0),
            height: Pt(60.0),
          },
        },
        points: if commands {
          Vec::new()
        } else {
          points.to_vec()
        },
        commands: if commands {
          vec![
            common::PathCommand::MoveTo(points[0]),
            common::PathCommand::LineTo(points[1]),
            common::PathCommand::LineTo(points[2]),
            common::PathCommand::LineTo(points[3]),
            common::PathCommand::Close,
          ]
        } else {
          Vec::new()
        },
        closed: true,
        fill: common::Fill::None,
        stroke: Some(common::Stroke {
          width: Pt(6.0),
          color: color(57, 82, 116, alpha),
          preset_dash: Some(common::StrokeDashPreset::Solid),
          cap: Some(common::StrokeCap::Flat),
          join: Some(common::StrokeJoin::Round),
          compound: Some(compound),
          alignment: Some(common::StrokeAlignment::Center),
          ..Default::default()
        }),
      })
    };

    for (compound, commands, boundary_count) in [
      (common::StrokeCompound::Double, true, 4),
      (common::StrokeCompound::ThickThin, false, 4),
      (common::StrokeCompound::ThinThick, true, 4),
      (common::StrokeCompound::Triple, false, 6),
    ] {
      for dashed in [false, true] {
        let mut raw = blank_document(&[(320.0, 260.0)]);
        raw.pages[0]
          .items
          .push(compound_path(compound, commands, 192));
        if dashed {
          let common::DisplayItem::Path(path) = &mut raw.pages[0].items[0] else {
            unreachable!();
          };
          let stroke = path.stroke.as_mut().unwrap();
          stroke.preset_dash = Some(common::StrokeDashPreset::DashDot);
          stroke.dash_offset = Pt(1.5);
        }

        let mut prepared = raw.clone();
        prepared.pages[0]
          .items
          .push(common::DisplayItem::LinkArea(common::LinkArea {
            bounds: common::Rect {
              origin: common::Point {
                x: Pt(1.0),
                y: Pt(1.0),
              },
              size: Size {
                width: Pt(1.0),
                height: Pt(1.0),
              },
            },
            target: "https://example.test/".into(),
          }));

        for document in [&raw, &prepared] {
          let pdf = String::from_utf8_lossy(&render(document, &uncompressed_options()).unwrap())
            .into_owned();
          let content = object_body(&pdf, 4);
          let tokens = content.split_ascii_whitespace().collect::<Vec<_>>();
          let contours = tokens.iter().filter(|&&token| token == "h").count();
          if dashed {
            assert!(contours > boundary_count, "dash clip contours");
            assert!(
              tokens.contains(&"W"),
              "compound gaps intersect the dash clip"
            );
          } else {
            assert_eq!(contours, boundary_count);
          }
          assert_eq!(tokens.iter().filter(|&&token| token == "f").count(), 1);
          assert!(!tokens.contains(&"S"), "{compound:?}: {content}");
          assert!(!tokens.contains(&"B"), "{compound:?}: {content}");
          assert!(pdf.contains("/ca 0.7529412"), "{compound:?}: {pdf}");
        }
      }
    }

    let mut transparent = blank_document(&[(320.0, 260.0)]);
    transparent.pages[0]
      .items
      .push(compound_path(common::StrokeCompound::Double, true, 0));
    let pdf =
      String::from_utf8_lossy(&render(&transparent, &uncompressed_options()).unwrap()).into_owned();
    assert!(
      !object_body(&pdf, 4)
        .split_ascii_whitespace()
        .any(|token| token == "f")
    );
    assert!(!pdf.contains("/ca 0"), "{pdf}");
  }

  #[test]
  fn direct_writer_expands_open_symmetric_compound_paths_for_raw_and_prepared_pages() {
    let compound_path = |compound, commands: bool, alpha| {
      let points = [
        common::Point {
          x: Pt(100.0),
          y: Pt(100.0),
        },
        common::Point {
          x: Pt(220.0),
          y: Pt(100.0),
        },
        common::Point {
          x: Pt(220.0),
          y: Pt(160.0),
        },
      ];
      common::DisplayItem::Path(common::PathItem {
        bounds: common::Rect {
          origin: points[0],
          size: Size {
            width: Pt(120.0),
            height: Pt(60.0),
          },
        },
        points: if commands {
          Vec::new()
        } else {
          points.to_vec()
        },
        commands: if commands {
          vec![
            common::PathCommand::MoveTo(points[0]),
            common::PathCommand::LineTo(points[1]),
            common::PathCommand::LineTo(points[2]),
          ]
        } else {
          Vec::new()
        },
        closed: false,
        fill: common::Fill::None,
        stroke: Some(common::Stroke {
          width: Pt(6.0),
          color: color(57, 82, 116, alpha),
          preset_dash: Some(common::StrokeDashPreset::Solid),
          cap: Some(common::StrokeCap::Flat),
          join: Some(common::StrokeJoin::Round),
          compound: Some(compound),
          alignment: Some(common::StrokeAlignment::Center),
          ..Default::default()
        }),
      })
    };

    for (compound, commands, boundary_count) in [
      (common::StrokeCompound::Double, true, 2),
      (common::StrokeCompound::Double, false, 2),
      (common::StrokeCompound::Triple, true, 3),
      (common::StrokeCompound::Triple, false, 3),
    ] {
      for dashed in [false, true] {
        let mut raw = blank_document(&[(320.0, 260.0)]);
        raw.pages[0]
          .items
          .push(compound_path(compound, commands, 192));
        if dashed {
          let common::DisplayItem::Path(path) = &mut raw.pages[0].items[0] else {
            unreachable!();
          };
          let stroke = path.stroke.as_mut().unwrap();
          stroke.preset_dash = Some(common::StrokeDashPreset::DashDot);
          stroke.dash_offset = Pt(1.5);
        }

        let mut prepared = raw.clone();
        prepared.pages[0]
          .items
          .push(common::DisplayItem::LinkArea(common::LinkArea {
            bounds: common::Rect {
              origin: common::Point {
                x: Pt(1.0),
                y: Pt(1.0),
              },
              size: Size {
                width: Pt(1.0),
                height: Pt(1.0),
              },
            },
            target: "https://example.test/".into(),
          }));

        for document in [&raw, &prepared] {
          let pdf = String::from_utf8_lossy(&render(document, &uncompressed_options()).unwrap())
            .into_owned();
          let content = object_body(&pdf, 4);
          let tokens = content.split_ascii_whitespace().collect::<Vec<_>>();
          let contours = tokens.iter().filter(|&&token| token == "h").count();
          if dashed {
            assert!(contours > boundary_count, "dash clip contours");
            assert!(
              tokens.contains(&"W"),
              "compound gaps intersect the dash clip"
            );
          } else {
            assert_eq!(contours, boundary_count);
          }
          assert_eq!(tokens.iter().filter(|&&token| token == "f").count(), 1);
          assert!(!tokens.contains(&"S"), "{compound:?}: {content}");
          assert!(!tokens.contains(&"B"), "{compound:?}: {content}");
          assert!(pdf.contains("/ca 0.7529412"), "{compound:?}: {pdf}");
        }
      }
    }

    let mut transparent = blank_document(&[(320.0, 260.0)]);
    transparent.pages[0]
      .items
      .push(compound_path(common::StrokeCompound::Double, true, 0));
    let pdf =
      String::from_utf8_lossy(&render(&transparent, &uncompressed_options()).unwrap()).into_owned();
    assert!(
      !object_body(&pdf, 4)
        .split_ascii_whitespace()
        .any(|token| token == "f")
    );
    assert!(!pdf.contains("/ca 0"), "{pdf}");
  }

  #[test]
  fn direct_writer_keeps_unsettled_compound_path_states_typed() {
    let base = common::Stroke {
      width: Pt(6.0),
      compound: Some(common::StrokeCompound::Double),
      alignment: Some(common::StrokeAlignment::Center),
      ..Default::default()
    };
    assert!(ensure_path_stroke_supported(&base, true).is_ok());

    let mut gradient = base.clone();
    gradient.gradient = Some(common::GradientFill {
      stops: vec![
        common::GradientStop {
          position: 0.0,
          color: color(255, 0, 0, 255),
          scheme: None,
        },
        common::GradientStop {
          position: 1.0,
          color: color(0, 0, 255, 255),
          scheme: None,
        },
      ],
      ..Default::default()
    });
    assert!(matches!(
      ensure_path_stroke_supported(&gradient, true),
      Err(PdfError::DirectWriterUnsupported {
        feature: "compound gradient strokes"
      })
    ));

    let mut dashed = base.clone();
    dashed.preset_dash = Some(common::StrokeDashPreset::Dash);
    assert!(ensure_path_stroke_supported(&dashed, true).is_ok());
    dashed.cap = Some(common::StrokeCap::Round);
    assert!(matches!(
      ensure_path_stroke_supported(&dashed, true),
      Err(PdfError::DirectWriterUnsupported {
        feature: "non-flat dashed compound strokes"
      })
    ));
    assert!(ensure_path_stroke_supported(&base, false).is_ok());
    let mut round_open = base.clone();
    round_open.cap = Some(common::StrokeCap::Round);
    assert!(matches!(
      ensure_path_stroke_supported(&round_open, false),
      Err(PdfError::DirectWriterUnsupported {
        feature: "open compound strokes"
      })
    ));

    let mut marker = base.clone();
    marker.tail_end = Some(common::StrokeEnd {
      kind: common::StrokeEndKind::Triangle,
      width: common::StrokeEndSize::Medium,
      length: common::StrokeEndSize::Medium,
    });
    assert!(matches!(
      ensure_path_stroke_supported(&marker, true),
      Err(PdfError::DirectWriterUnsupported {
        feature: "compound stroke endpoint markers"
      })
    ));

    let mut hairline = base.clone();
    hairline.width = Pt(0.0);
    assert!(matches!(
      ensure_path_stroke_supported(&hairline, true),
      Err(PdfError::DirectWriterUnsupported {
        feature: "zero-width compound strokes"
      })
    ));

    let mut inside = base.clone();
    inside.alignment = Some(common::StrokeAlignment::Inside);
    assert!(matches!(
      ensure_path_stroke_supported(&inside, true),
      Err(PdfError::DirectWriterUnsupported {
        feature: "inside-aligned strokes"
      })
    ));
    assert!(matches!(
      ensure_stroke_supported(&base, StrokeUse::Rectangle),
      Err(PdfError::DirectWriterUnsupported {
        feature: "compound strokes"
      })
    ));
  }

  #[test]
  fn direct_writer_expands_compound_glyph_strokes_as_filled_band_geometry() {
    let outlined_style = |compound, preset_dash| common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      pdf_glyph_outlines: true,
      pdf_glyph_outline_options: Some(Arc::new(common::PdfGlyphOutlineOptions {
        semantic_text_overlay: false,
        fill: Some(common::Fill::None),
        outline_fill: Some(common::Fill::Solid(color(57, 82, 116, 192))),
        outline_stroke: Some(common::Stroke {
          width: Pt(2.0),
          cap: Some(common::StrokeCap::Round),
          join: Some(common::StrokeJoin::Miter { limit: Some(0.0) }),
          compound: Some(compound),
          alignment: Some(common::StrokeAlignment::Center),
          preset_dash,
          ..Default::default()
        }),
        ..Default::default()
      })),
      ..Default::default()
    };

    for compound in [
      common::StrokeCompound::Double,
      common::StrokeCompound::ThickThin,
      common::StrokeCompound::ThinThick,
      common::StrokeCompound::Triple,
    ] {
      let pdf = String::from_utf8_lossy(
        &render(
          &text_document("Band", outlined_style(compound, None)),
          &uncompressed_options(),
        )
        .unwrap(),
      )
      .into_owned();
      let content = object_body(&pdf, 4);
      let tokens = content.split_ascii_whitespace().collect::<Vec<_>>();
      assert!(tokens.contains(&"f"), "{compound:?}: {content}");
      assert!(!tokens.contains(&"S"), "{compound:?}: {content}");
      assert!(!tokens.contains(&"B"), "{compound:?}: {content}");
      assert!(pdf.contains("/ca 0.7529412"), "{compound:?}: {pdf}");
    }

    for compound in [
      common::StrokeCompound::Double,
      common::StrokeCompound::Triple,
    ] {
      let pdf = String::from_utf8_lossy(
        &render(
          &text_document(
            "Dash",
            outlined_style(compound, Some(common::StrokeDashPreset::Dash)),
          ),
          &uncompressed_options(),
        )
        .unwrap(),
      )
      .into_owned();
      let tokens = object_body(&pdf, 4)
        .split_ascii_whitespace()
        .collect::<Vec<_>>();
      assert!(tokens.contains(&"f"), "{compound:?}: {pdf}");
      assert!(!tokens.contains(&"S"), "{compound:?}: {pdf}");
    }

    for compound in [
      common::StrokeCompound::ThickThin,
      common::StrokeCompound::ThinThick,
    ] {
      assert!(matches!(
        render(
          &text_document(
            "Dash",
            outlined_style(compound, Some(common::StrokeDashPreset::Dash)),
          ),
          &uncompressed_options(),
        ),
        Err(PdfError::DirectWriterUnsupported {
          feature: "dashed asymmetric compound outlined glyph strokes"
        })
      ));
    }
  }

  #[test]
  fn direct_writer_keeps_semantic_only_text_under_an_isolated_nonpainting_clip() {
    let semantic_style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      semantic_only: true,
      color: color(9, 23, 47, 0),
      ..Default::default()
    };
    let semantic = String::from_utf8_lossy(
      &render(
        &text_document("searchable carrier", semantic_style.clone()),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    let tokens = semantic.split_ascii_whitespace().collect::<Vec<_>>();
    let clip = tokens
      .windows(7)
      .position(|window| {
        window[0] == "-10000"
          && window[1] == "-10000"
          && window[2].parse::<f32>().ok() == Some(0.001)
          && window[3].parse::<f32>().ok() == Some(0.001)
          && window[4..] == ["re", "W", "n"]
      })
      .expect("semantic-only nonpainting clip");
    let text = tokens[clip + 7..]
      .iter()
      .position(|token| *token == "BT")
      .map(|index| index + clip + 7)
      .expect("semantic-only text object");
    let restore = tokens[text + 1..]
      .iter()
      .position(|token| *token == "Q")
      .map(|index| index + text + 1)
      .expect("semantic-only clip restore");

    assert!(clip < text && text < restore, "{semantic}");
    assert!(semantic.contains("/Subtype/Type0"), "{semantic}");
    assert!(semantic.contains("/ToUnicode"), "{semantic}");
    assert!(!tokens.windows(2).any(|window| window == ["3", "Tr"]));
    assert!(
      semantic.contains(&format!(
        "{} {} {} rg",
        f32::from(9_u8) / f32::from(u8::MAX),
        f32::from(23_u8) / f32::from(u8::MAX),
        f32::from(47_u8) / f32::from(u8::MAX),
      )),
      "{semantic}"
    );

    let ordinary = String::from_utf8_lossy(
      &render(
        &text_document(
          "ordinary counterexample",
          common::TextStyle {
            semantic_only: false,
            color: color(9, 23, 47, u8::MAX),
            ..semantic_style.clone()
          },
        ),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    assert!(!ordinary.contains("-10000 -10000"), "{ordinary}");

    let rotated = String::from_utf8_lossy(
      &render(
        &text_document(
          "independent rotation",
          common::TextStyle {
            rotation_degrees: 15.0,
            ..semantic_style.clone()
          },
        ),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    let rotated_tokens = rotated.split_ascii_whitespace().collect::<Vec<_>>();
    let semantic_clip = rotated_tokens
      .windows(7)
      .position(|window| window[0] == "-10000" && window[4..] == ["re", "W", "n"])
      .expect("semantic-only nonpainting clip");
    let rotation = rotated_tokens
      .iter()
      .enumerate()
      .filter(|(_, token)| **token == "cm")
      .nth(1)
      .map(|(index, _)| index)
      .expect("text rotation matrix");
    let text = rotated_tokens
      .iter()
      .position(|token| *token == "BT")
      .expect("semantic text object");
    assert!(semantic_clip < rotation && rotation < text, "{rotated}");
    let matrices = content_matrices(&rotated);
    assert_eq!(matrices.len(), 2, "{rotated}");
    let angle = 15.0_f32.to_radians();
    assert_matrix_near(
      [
        matrices[1][0],
        matrices[1][1],
        matrices[1][2],
        matrices[1][3],
        0.0,
        0.0,
      ],
      [
        angle.cos(),
        angle.sin(),
        -angle.sin(),
        angle.cos(),
        0.0,
        0.0,
      ],
    );

    let invisible_ordinary = text_document(
      "independent opacity",
      common::TextStyle {
        semantic_only: false,
        ..semantic_style
      },
    );
    let invisible =
      String::from_utf8_lossy(&render(&invisible_ordinary, &uncompressed_options()).unwrap())
        .into_owned();
    assert!(!invisible.contains("BT"), "{invisible}");
    assert!(!invisible.contains("/Subtype/Type0"), "{invisible}");
    assert!(!invisible.contains("-10000 -10000"), "{invisible}");
  }

  #[test]
  fn direct_writer_scales_horizontal_text_space_about_the_run_anchor() {
    for horizontal_scale in [0.33, 0.75, 1.2, 1.5] {
      let document = text_document(
        "scaled text",
        common::TextStyle {
          font_family: Some("Liberation Serif".into()),
          font_size: Pt(12.0),
          horizontal_scale: Some(horizontal_scale),
          color: color(0, 0, 0, u8::MAX),
          ..Default::default()
        },
      );

      let bytes = render(&document, &uncompressed_options()).unwrap();
      let pdf = String::from_utf8_lossy(&bytes);
      let tokens = pdf.split_ascii_whitespace().collect::<Vec<_>>();
      let matrix = tokens
        .windows(7)
        .find_map(|window| {
          window[6].starts_with("Tm").then(|| {
            let mut matrix = [0.0; 6];
            for (index, token) in window[..6].iter().enumerate() {
              matrix[index] = token.parse::<f32>().unwrap();
            }
            matrix
          })
        })
        .expect("scaled text matrix");

      assert_matrix_near(matrix, [horizontal_scale, 0.0, 0.0, -1.0, 72.0, matrix[5]]);
      assert!(!tokens.contains(&"Tz"), "{pdf}");
    }

    assert!((scaled_text_x(72.0, 10.0, 0.33).unwrap() - 75.3).abs() <= 1.0e-5);
    assert!((scaled_text_x(72.0, 10.0, 1.5).unwrap() - 87.0).abs() <= 1.0e-5);
  }

  #[test]
  fn direct_writer_restores_scaled_visible_portion_and_definition_widths() {
    let measure = |horizontal_scale: f32, character_spacing_pt: f32| {
      let document = text_document(
        "abcdef",
        common::TextStyle {
          font_family: Some("Liberation Serif".into()),
          font_size: Pt(12.0),
          horizontal_scale: Some(horizontal_scale),
          character_spacing: Pt(character_spacing_pt),
          pdf_glyph_outlines: true,
          pdf_glyph_outline_options: Some(Arc::new(common::PdfGlyphOutlineOptions {
            definition_trailing_advance: Pt(9.0),
            ..Default::default()
          })),
          color: color(0, 0, 0, u8::MAX),
          ..Default::default()
        },
      );
      let options = uncompressed_options();
      let paint = super::super::paint::prepare_for_direct(&document, &options);
      let super::super::paint::PaintItem::Text(text) = &paint.pages[0].items[0] else {
        unreachable!();
      };
      assert_eq!(text.portions.len(), 1);
      let portion = &text.portions[0];
      let bounds = outlined_glyph_paint_bounds(
        text,
        portion,
        12.0,
        text.item.style.pdf_glyph_outline_options.as_ref(),
      )
      .unwrap();
      (portion.width_pt, bounds.size.width.0)
    };

    let (natural_width, natural_definition_width) = measure(1.0, 0.0);
    assert!((natural_definition_width - natural_width - 9.0).abs() <= 1.0e-4);
    for horizontal_scale in [0.75, 1.25, 1.5, 2.0, 3.0, 6.0] {
      let (visible_width, definition_width) = measure(horizontal_scale, 0.0);
      assert!((visible_width - natural_width * horizontal_scale).abs() <= 1.0e-4);
      assert!((definition_width - visible_width - 9.0).abs() <= 1.0e-4);
    }

    let (scaled_spaced_width, scaled_spaced_definition_width) = measure(1.5, 2.0);
    assert!((scaled_spaced_width - (natural_width * 1.5 + 12.0)).abs() <= 1.0e-4);
    assert!((scaled_spaced_definition_width - scaled_spaced_width - 9.0).abs() <= 1.0e-4);
  }

  #[test]
  fn direct_writer_scopes_word_text_advance_definition_width_without_one_em_floor() {
    let measure = |definition_width_basis| {
      let document = text_document(
        "a",
        common::TextStyle {
          font_family: Some("Liberation Serif".into()),
          font_size: Pt(48.0),
          pdf_glyph_outlines: true,
          pdf_glyph_outline_options: Some(Arc::new(common::PdfGlyphOutlineOptions {
            definition_width_basis,
            definition_trailing_advance: Pt(9.0),
            ..Default::default()
          })),
          color: color(0, 0, 0, u8::MAX),
          ..Default::default()
        },
      );
      let options = uncompressed_options();
      let paint = super::super::paint::prepare_for_direct(&document, &options);
      let super::super::paint::PaintItem::Text(text) = &paint.pages[0].items[0] else {
        unreachable!();
      };
      let portion = &text.portions[0];
      let bounds = outlined_glyph_paint_bounds(
        text,
        portion,
        48.0,
        text.item.style.pdf_glyph_outline_options.as_ref(),
      )
      .unwrap();
      (portion.width_pt, bounds.size.width.0)
    };

    let (text_advance, word_width) = measure(common::PdfGlyphDefinitionWidthBasis::TextAdvance);
    assert!(text_advance < 48.0);
    assert!((word_width - text_advance - 9.0).abs() <= 1.0e-4);

    let (_, drawingml_width) = measure(common::PdfGlyphDefinitionWidthBasis::AtLeastFontSize);
    assert!((drawingml_width - 57.0).abs() <= 1.0e-4);
  }

  #[test]
  fn direct_writer_rejects_invalid_horizontal_text_scaling() {
    for horizontal_scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
      let document = text_document(
        "invalid scale",
        common::TextStyle {
          font_family: Some("Liberation Serif".into()),
          font_size: Pt(12.0),
          horizontal_scale: Some(horizontal_scale),
          color: color(0, 0, 0, u8::MAX),
          ..Default::default()
        },
      );
      assert!(matches!(
        render(&document, &uncompressed_options()),
        Err(PdfError::Writer(message))
          if message == "text horizontal scale must be finite and positive"
      ));
    }
  }

  #[test]
  fn direct_writer_preserves_arial_em_proportions_across_weights_and_sizes() {
    // Current Office stress024.xlsx and 57181.xlsm PDFs paint authored
    // 11pt Arial bold with equal horizontal and vertical em dimensions.
    for bold in [false, true] {
      for font_size in [10.0, 11.0, 12.0] {
        let document = text_document(
          "Arial proportions",
          common::TextStyle {
            font_family: Some("Arial".into()),
            font_size: Pt(font_size),
            bold,
            color: color(0, 0, 0, u8::MAX),
            ..Default::default()
          },
        );
        let options = uncompressed_options();
        let paint = super::super::paint::prepare_for_direct(&document, &options);
        let super::super::paint::PaintItem::Text(text) = &paint.pages[0].items[0] else {
          unreachable!();
        };
        let baseline = text.portions[0].baseline_y;
        let bytes = render(&document, &options).unwrap();
        let pdf = String::from_utf8_lossy(&bytes);
        let tokens = pdf.split_ascii_whitespace().collect::<Vec<_>>();
        let matrices = tokens
          .windows(7)
          .filter(|window| window[6].starts_with("Tm"))
          .map(|window| std::array::from_fn(|index| window[index].parse::<f32>().unwrap()))
          .collect::<Vec<[f32; 6]>>();
        assert_eq!(matrices.len(), 1, "{font_size}pt, bold={bold}");
        assert_matrix_near(matrices[0], [1.0, 0.0, 0.0, -1.0, 72.0, baseline]);
      }
    }
  }

  #[test]
  fn direct_writer_preserves_arial_outline_proportions_and_authored_transforms() {
    let measure = |font_size: f32, bold: bool, transform| {
      let document = text_document(
        "H",
        common::TextStyle {
          font_family: Some("Arial".into()),
          font_size: Pt(font_size),
          bold,
          color: color(0, 0, 0, u8::MAX),
          pdf_glyph_outlines: true,
          pdf_glyph_outline_options: Some(Arc::new(common::PdfGlyphOutlineOptions {
            transform,
            ..Default::default()
          })),
          ..Default::default()
        },
      );
      let bytes = render(&document, &uncompressed_options()).unwrap();
      let pdf = String::from_utf8_lossy(&bytes);
      let content = object_body(&pdf, 4);
      assert!(!content.contains("BT"), "{content}");
      let tokens = content.split_ascii_whitespace().collect::<Vec<_>>();
      // Arial's H has straight contours, so the emitted line endpoints give
      // its exact visible bounds without relying on font-specific metrics.
      let points = tokens
        .windows(3)
        .filter(|window| matches!(window[2], "m" | "l"))
        .map(|window| {
          (
            window[0].parse::<f32>().unwrap(),
            window[1].parse::<f32>().unwrap(),
          )
        })
        .collect::<Vec<_>>();
      assert!(points.len() >= 4, "{content}");
      let left = points
        .iter()
        .map(|point| point.0)
        .fold(f32::INFINITY, f32::min);
      let right = points
        .iter()
        .map(|point| point.0)
        .fold(f32::NEG_INFINITY, f32::max);
      let top = points
        .iter()
        .map(|point| point.1)
        .fold(f32::INFINITY, f32::min);
      let bottom = points
        .iter()
        .map(|point| point.1)
        .fold(f32::NEG_INFINITY, f32::max);
      (right - left, bottom - top)
    };

    for bold in [false, true] {
      let natural = measure(12.0, bold, None);
      let eleven = measure(11.0, bold, None);
      assert!((eleven.0 / 11.0 - natural.0 / 12.0).abs() < 1.0e-4);
      assert!((eleven.1 / 11.0 - natural.1 / 12.0).abs() < 1.0e-4);
      let transformed = measure(
        11.0,
        bold,
        Some(common::Transform {
          m22: 1.5,
          ..Default::default()
        }),
      );
      assert!((transformed.0 - eleven.0).abs() < 1.0e-4);
      assert!((transformed.1 - eleven.1 * 1.5).abs() < 1.0e-4);
    }
  }

  #[test]
  fn direct_writer_matches_office_fixed_output_by_flattening_form_values() {
    let mut document = text_document(
      "12",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(11.0),
        color: color(0, 0, 0, u8::MAX),
        ..Default::default()
      },
    );
    let common::DisplayItem::Text(text) = &mut document.pages[0].items[0] else {
      unreachable!();
    };
    text.dynamic_field = Some(common::DynamicField::Page {
      number_format: common::FieldNumberFormat::Decimal,
    });
    text.form_widget_id = Some(7);
    document.form_widgets.push(common::FormWidget {
      id: 7,
      kind: common::FormWidgetKind::Text,
      entries: Vec::new(),
    });

    let flattened = render(&document, &uncompressed_options()).unwrap();
    let flattened = String::from_utf8_lossy(&flattened);
    assert!(flattened.contains("/Subtype/Type0"));
    assert!(!flattened.contains("/Subtype/Widget"));

    let mut widgets = uncompressed_options();
    widgets.forms.export_form_fields = true;
    let flattened = render(&document, &widgets).unwrap();
    let flattened = String::from_utf8_lossy(&flattened);
    assert!(flattened.contains("/Subtype/Type0"));
    assert!(!flattened.contains("/Subtype/Widget"));
    assert!(!flattened.contains("/AcroForm"));
  }

  #[test]
  fn direct_writer_omits_nonprinting_controls_without_changing_shaped_positions() {
    let source = "\u{200f}a\u{200b}b\u{061c}";
    let glyphs = source
      .char_indices()
      .map(|(start, ch)| super::super::paint::PaintGlyph {
        glyph_id: 3,
        text_range: start..start + ch.len_utf8(),
        x_advance: 0.5,
        y_advance: 0.25,
        x_offset: 0.125,
        y_offset: -0.125,
        bounds_em: None,
      })
      .collect::<Vec<_>>();
    let visible = without_nonprinting_control_glyphs(&glyphs, source);
    assert_eq!(visible.len(), 2);
    let positions = |glyphs: &[super::super::paint::PaintGlyph]| {
      let mut pen = (0.0, 0.0);
      glyphs
        .iter()
        .map(|glyph| {
          let position = (pen.0 + glyph.x_offset, pen.1 + glyph.y_offset);
          pen.0 += glyph.x_advance;
          pen.1 += glyph.y_advance;
          position
        })
        .collect::<Vec<_>>()
    };
    let original = positions(&glyphs);
    assert_eq!(positions(&visible), [original[1], original[3]]);
    assert_eq!(visible.iter().map(|g| g.x_advance).sum::<f32>(), 2.5);
    assert_eq!(visible.iter().map(|g| g.y_advance).sum::<f32>(), 1.25);
    for codepoint in [
      0x061c, 0x200b, 0x200e, 0x200f, 0x202a, 0x202b, 0x202c, 0x202d, 0x202e, 0x2066, 0x2067,
      0x2068, 0x2069,
    ] {
      let control = char::from_u32(codepoint).unwrap();
      assert_eq!(without_nonprinting_controls(&format!("a{control}b")), "ab");
    }
    // Joiners and variation selectors retain their separate shaping semantics.
    assert_eq!(
      without_nonprinting_controls("a\u{200c}\u{200d}\u{fe0f}b"),
      "a\u{200c}\u{200d}\u{fe0f}b"
    );
    assert!(matches!(
      without_nonprinting_control_glyphs(&glyphs[1..2], source),
      Cow::Borrowed(_)
    ));
  }

  #[test]
  fn direct_writer_preserves_vertical_positions_across_clusters_and_cid_conflicts() {
    for horizontal_scale in [0.75, 1.0, 1.5] {
      let document = text_document(
        "abcdef",
        common::TextStyle {
          font_family: Some("Liberation Serif".into()),
          font_size: Pt(12.0),
          horizontal_scale: Some(horizontal_scale),
          color: color(0, 0, 0, u8::MAX),
          ..Default::default()
        },
      );
      let options = uncompressed_options();
      let mut paint = super::super::paint::prepare_for_direct(&document, &options);
      let super::super::paint::PaintItem::Text(text) = &mut paint.pages[0].items[0] else {
        unreachable!();
      };
      let baseline = text.portions[0].baseline_y;
      let glyphs = &mut text.portions[0].glyphs.as_mut().unwrap()[0].glyphs;
      assert_eq!(glyphs.len(), 6);
      for ((glyph, offset), advance) in glyphs
        .iter_mut()
        .zip([0.0, 0.25, -0.25, 0.0, 0.0, 0.125])
        .zip([0.125, 0.25, -0.125, 0.0, -0.25, 0.0])
      {
        glyph.x_advance = 0.5;
        glyph.x_offset = 0.0;
        glyph.y_offset = offset;
        glyph.y_advance = advance;
      }
      glyphs[1].text_range = 1..3;
      glyphs[2].text_range = 1..3;
      glyphs[5].glyph_id = glyphs[0].glyph_id;
      let selection = PageSelection::from_range(document.pages.len(), None).unwrap();
      let conformance = DirectConformance::from_options(&options).unwrap();
      let bytes =
        write_page_document(&document, &options, &selection, Some(&paint), conformance).unwrap();
      let pdf = String::from_utf8_lossy(&bytes);
      let tokens = pdf.split_ascii_whitespace().collect::<Vec<_>>();
      let matrices = tokens
        .windows(7)
        .filter(|window| window[6].starts_with("Tm"))
        .map(|window| std::array::from_fn(|index| window[index].parse::<f32>().unwrap()))
        .collect::<Vec<[f32; 6]>>();
      assert_eq!(matrices.len(), 5);
      for (matrix, (index, rise)) in
        matrices
          .into_iter()
          .zip([(0, 0.0), (1, 4.5), (2, 1.5), (3, 3.0), (5, 1.5)])
      {
        assert_matrix_near(
          matrix,
          [
            horizontal_scale,
            0.0,
            0.0,
            -1.0,
            72.0 + index as f32 * 6.0 * horizontal_scale,
            baseline - rise,
          ],
        );
      }
      assert_eq!(pdf.matches("/ActualText").count(), 2);
      assert!(pdf.contains("/ActualText(bc)"), "{pdf}");
      assert!(pdf.contains("/ActualText(f)"), "{pdf}");
    }
  }

  #[test]
  fn direct_writer_splits_actual_text_at_exact_multi_glyph_cluster_boundaries() {
    let glyph = |text_range| super::super::paint::PaintGlyph {
      glyph_id: 1,
      text_range,
      x_advance: 1.0,
      x_offset: 0.0,
      y_offset: 0.0,
      y_advance: 0.0,
      bounds_em: None,
    };
    let glyphs = vec![
      glyph(0..1),
      glyph(1..4),
      glyph(1..4),
      glyph(4..5),
      glyph(5..6),
      glyph(5..6),
      glyph(5..6),
    ];

    let first = next_glyph_segment("abcdef", &glyphs, 0, true);
    assert_eq!(first.end, 1);
    assert_eq!(first.actual_text_range, None);
    let second = next_glyph_segment("abcdef", &glyphs, first.end, true);
    assert_eq!(second.end, 3);
    assert_eq!(second.actual_text_range, Some(1..4));
    let third = next_glyph_segment("abcdef", &glyphs, second.end, true);
    assert_eq!(third.end, 4);
    assert_eq!(third.actual_text_range, None);
    let fourth = next_glyph_segment("abcdef", &glyphs, third.end, true);
    assert_eq!(fourth.end, glyphs.len());
    assert_eq!(fourth.actual_text_range, Some(5..6));

    let mut content = Content::with_settings(Settings { pretty: false });
    begin_actual_text(&mut content, "ffi");
    content.end_marked_content();
    let content = String::from_utf8(content.finish().into_vec()).unwrap();
    assert_eq!(content.matches("/ActualText").count(), 1);
    assert!(content.starts_with("/Span<</ActualText(ffi)>>BDC"));
    assert!(content.ends_with("EMC"));
  }

  #[test]
  fn direct_writer_preserves_a_marked_cluster_and_its_equal_scalar_neighbor() {
    let glyph = |text_range, x_advance, x_offset, y_offset| super::super::paint::PaintGlyph {
      glyph_id: 1,
      text_range,
      x_advance,
      x_offset,
      y_offset,
      y_advance: 0.0,
      bounds_em: None,
    };
    // A marked lam-alef owns two glyphs; its neighbor's alef is a distinct
    // source scalar. Replacement bounds must not make readers deduplicate it.
    let marked = [glyph(2..8, 0.0, 0.265, 0.145), glyph(2..8, 0.542, 0.0, 0.0)];
    let alef = glyph(0..2, 0.206, 0.0, 0.0);
    for glyphs in [
      vec![marked[0].clone(), marked[1].clone(), alef.clone()],
      vec![alef, marked[0].clone(), marked[1].clone()],
    ] {
      let segment = next_glyph_segment("الّا", &glyphs, 0, true);
      assert_eq!(segment.end, 3);
      assert_eq!(segment.actual_text_range, Some(0..8));
    }
    let glyphs = [
      marked[0].clone(),
      marked[1].clone(),
      glyph(0..2, 0.206, 0.0, 0.0),
    ];
    let invisible = next_glyph_segment("الّا", &glyphs, 0, false);
    assert_eq!(invisible.end, 2);
    assert_eq!(invisible.actual_text_range, Some(2..8));
    let unrelated = next_glyph_segment("بلّا", &glyphs, 0, true);
    assert_eq!(unrelated.end, 2);
    assert_eq!(unrelated.actual_text_range, Some(2..8));
  }

  #[test]
  fn direct_writer_keeps_each_multi_glyph_replacement_owner_separate() {
    let glyph = |text_range| super::super::paint::PaintGlyph {
      glyph_id: 1,
      text_range,
      x_advance: 1.0,
      x_offset: 0.0,
      y_offset: 0.0,
      y_advance: 0.0,
      bounds_em: None,
    };
    // Equal source scalars can each own a base plus inserted extenders. Both
    // clusters already have ActualText; neither is an unprotected neighbor.
    for ranges in [[0..2, 2..4], [2..4, 0..2]] {
      let glyphs = [
        glyph(ranges[0].clone()),
        glyph(ranges[0].clone()),
        glyph(ranges[1].clone()),
        glyph(ranges[1].clone()),
      ];
      let first = next_glyph_segment("یی", &glyphs, 0, true);
      assert_eq!(first.end, 2);
      assert_eq!(first.actual_text_range, Some(ranges[0].clone()));
      let second = next_glyph_segment("یی", &glyphs, first.end, true);
      assert_eq!(second.end, 4);
      assert_eq!(second.actual_text_range, Some(ranges[1].clone()));
    }

    // A singleton between two replacement clusters may join one owner, but
    // must not bridge both owners into one span.
    let glyphs = [
      glyph(0..2),
      glyph(0..2),
      glyph(2..4),
      glyph(4..6),
      glyph(4..6),
    ];
    let first = next_glyph_segment("ییی", &glyphs, 0, true);
    assert_eq!(first.end, 3);
    assert_eq!(first.actual_text_range, Some(0..4));
    let second = next_glyph_segment("ییی", &glyphs, first.end, true);
    assert_eq!(second.end, glyphs.len());
    assert_eq!(second.actual_text_range, Some(4..6));
  }

  #[test]
  fn direct_writer_preserves_narrow_repeated_source_clusters() {
    let source = "ـ".repeat(16);
    for advance in [0.046, 0.099, 0.1, 0.2] {
      for reversed in [false, true] {
        let mut glyphs = (0..16)
          .map(|i| super::super::paint::PaintGlyph {
            glyph_id: 1,
            text_range: i * 2..(i + 1) * 2,
            x_advance: advance,
            x_offset: 0.0,
            y_offset: 0.0,
            y_advance: 0.0,
            bounds_em: None,
          })
          .collect::<Vec<_>>();
        if reversed {
          glyphs.reverse();
        }
        let segment = next_glyph_segment(&source, &glyphs, 0, true);
        assert_eq!(segment.end, 16);
        assert_eq!(
          segment.actual_text_range,
          (advance < 0.1).then_some(0..source.len())
        );
        assert_eq!(
          next_glyph_segment(&source, &glyphs, 0, false).actual_text_range,
          None
        );
        glyphs[1].glyph_id = 2;
        assert!(!super::adjacent_narrow_repeated_glyphs(
          &source, &glyphs[0], &glyphs[1]
        ));
      }
    }
  }

  #[test]
  fn direct_writer_keeps_overlapping_source_clusters_in_one_replacement_span() {
    let glyph = |text_range, x_offset| super::super::paint::PaintGlyph {
      glyph_id: 1,
      text_range,
      x_advance: 1.0,
      x_offset,
      y_offset: 0.0,
      y_advance: 0.0,
      bounds_em: None,
    };
    let latin = [
      glyph(0..1, 0.0),
      glyph(1..2, 0.0),
      glyph(2..4, -0.25),
      glyph(4..5, 0.0),
    ];
    let first = next_glyph_segment("-ffix", &latin, 0, true);
    assert_eq!(first.end, 1);
    assert_eq!(first.actual_text_range, None);
    let overlap = next_glyph_segment("-ffix", &latin, first.end, true);
    assert_eq!(overlap.end, 3);
    assert_eq!(overlap.actual_text_range, Some(1..4));
    let last = next_glyph_segment("-ffix", &latin, overlap.end, true);
    assert_eq!(last.end, 4);
    assert_eq!(last.actual_text_range, None);

    let arabic = [glyph(4..6, 0.0), glyph(0..4, -0.25)];
    let overlap = next_glyph_segment("يري", &arabic, 0, true);
    assert_eq!(overlap.end, 2);
    assert_eq!(overlap.actual_text_range, Some(0..6));

    let chain = [glyph(0..1, 0.0), glyph(1..3, -0.25), glyph(3..6, -0.5)];
    let overlap = next_glyph_segment("ffiffi", &chain, 0, true);
    assert_eq!(overlap.end, 3);
    assert_eq!(overlap.actual_text_range, Some(0..6));

    let separate = |source: &str, glyphs: &[super::super::paint::PaintGlyph]| {
      assert_eq!(
        next_glyph_segment(source, glyphs, 0, true).actual_text_range,
        None
      );
    };
    separate("يري", &[glyph(4..6, 0.0), glyph(0..4, 0.0)]);
    separate("tt", &[glyph(0..1, 0.0), glyph(1..2, -0.00390625)]);
    separate(
      "fff",
      &[glyph(0..1, 0.0), glyph(1..2, -0.25), glyph(2..3, -0.5)],
    );
    separate("يرة", &arabic);
    separate("ير ي", &[glyph(5..7, 0.0), glyph(0..4, -0.25)]);
    separate("يري", &[glyph(4..6, 0.0), glyph(0..4, -1.25)]);
    let mut raised = arabic.clone();
    raised[1].y_offset = 0.25;
    separate("يري", &raised);
    let mut vertical = arabic.clone();
    vertical[1].y_advance = 1.0;
    separate("يري", &vertical);
  }

  #[test]
  fn literal_soft_hyphen_pdf_semantics_require_the_realized_minus_glyph_alias() {
    for (family, source, expected) in [
      ("Times New Roman", "\u{00ad}", "-"),
      ("Arial", "\u{00ad}", "-"),
      ("Symbol", "\u{f0ad}", "\u{f0ad}"),
      ("Wingdings", "\u{f0ad}", "\u{f0ad}"),
    ] {
      let document = text_document(
        source,
        common::TextStyle {
          font_family: Some(family.into()),
          font_size: Pt(12.0),
          wordprocessingml_font_slots: true,
          wordprocessingml_literal_soft_hyphen: true,
          color: color(0, 0, 0, u8::MAX),
          ..Default::default()
        },
      );
      let mut paint = super::super::paint::prepare_for_direct(&document, &uncompressed_options());
      let super::super::paint::PaintItem::Text(text) = &mut paint.pages[0].items[0] else {
        panic!("painted text")
      };
      assert_eq!(text.item.text, source);
      assert_eq!(
        super::super::paint::prepared_pdf_semantic_text(text, None),
        expected
      );
      if source == "\u{00ad}" {
        // A missing or changed glyph must not acquire hyphen semantics just
        // because the source scalar and family happen to be familiar.
        let glyph = &mut text.portions[0].glyphs.as_mut().unwrap()[0].glyphs[0];
        assert_ne!(glyph.glyph_id, 0);
        glyph.glyph_id = 0;
        assert_eq!(
          super::super::paint::prepared_pdf_semantic_text(text, None),
          source
        );
      }
    }
  }

  #[test]
  fn direct_writer_uses_actual_text_only_for_contextual_cid_mapping_conflicts() {
    fn forced_conflict(source: &str, in_word_form: bool) -> String {
      let document = text_document(
        source,
        common::TextStyle {
          font_family: Some("Liberation Serif".into()),
          font_size: Pt(12.0),
          color: color(0, 0, 0, u8::MAX),
          ..Default::default()
        },
      );
      let mut options = uncompressed_options();
      options.standards = vec![PdfStandard::Pdf14];
      if in_word_form {
        options.images.optimization_policy =
          PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(crate::PdfDocumentKind::Docx);
      }
      let mut paint = super::super::paint::prepare_for_direct(&document, &options);
      let super::super::paint::PaintItem::Text(text) = &mut paint.pages[0].items[0] else {
        unreachable!();
      };
      let glyphs = &mut text.portions[0].glyphs.as_mut().unwrap()[0].glyphs;
      assert_eq!(glyphs.len(), 2);
      glyphs[1].glyph_id = glyphs[0].glyph_id;

      if in_word_form {
        let items = std::mem::take(&mut paint.pages[0].items);
        paint.pages[0]
          .items
          .push(super::super::paint::PaintItem::Group {
            recording: None,
            mask: None,
            clip: None,
            transform: Some(common::Transform {
              dx: Pt(14.0),
              dy: Pt(20.0),
              ..Default::default()
            }),
            blend_mode: common::BlendMode::Normal,
            opacity: 1.0,
            flatten_identity: false,
            items,
          });
      }
      let selection = PageSelection::from_range(document.pages.len(), None).unwrap();
      let conformance = DirectConformance::from_options(&options).unwrap();
      String::from_utf8_lossy(
        &write_page_document(&document, &options, &selection, Some(&paint), conformance).unwrap(),
      )
      .into_owned()
    }

    let first_then_second = forced_conflict("ab", false);
    assert!(first_then_second.starts_with("%PDF-1.5"));
    assert_eq!(first_then_second.matches("/ActualText").count(), 1);
    assert!(
      first_then_second.contains("/ActualText(b)"),
      "{first_then_second}"
    );

    let second_then_first = forced_conflict("ba", false);
    assert!(second_then_first.starts_with("%PDF-1.5"));
    assert_eq!(second_then_first.matches("/ActualText").count(), 1);
    assert!(
      second_then_first.contains("/ActualText(a)"),
      "{second_then_first}"
    );

    let in_form = forced_conflict("ab", true);
    assert!(in_form.contains("/ActualText(b)"));
    assert!(in_form.contains("/Matrix[1 0 0 -1 14 772]"));

    let mut compatible_options = uncompressed_options();
    compatible_options.standards = vec![PdfStandard::Pdf14];
    let compatible = String::from_utf8_lossy(
      &render(
        &text_document(
          "aa",
          common::TextStyle {
            font_family: Some("Liberation Serif".into()),
            font_size: Pt(12.0),
            color: color(0, 0, 0, u8::MAX),
            ..Default::default()
          },
        ),
        &compatible_options,
      )
      .unwrap(),
    )
    .into_owned();
    assert!(compatible.starts_with("%PDF-1.4"));
    assert!(!compatible.contains("/ActualText"), "{compatible}");
  }

  #[test]
  fn direct_writer_embeds_notdef_and_preserves_missing_character_diagnostics() {
    let document = text_document(
      "ab",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(12.0),
        color: color(0, 0, 0, u8::MAX),
        ..Default::default()
      },
    );
    let options = uncompressed_options();
    let mut paint = super::super::paint::prepare_for_direct(&document, &options);
    let super::super::paint::PaintItem::Text(text) = &mut paint.pages[0].items[0] else {
      unreachable!();
    };
    let glyphs = &mut text.portions[0].glyphs.as_mut().unwrap()[0].glyphs;
    assert_eq!(glyphs.len(), 2);
    // Exercise an unavailable glyph with a non-PUA source character. Both
    // uses share CID 0 but must retain distinct Unicode text and advances.
    for glyph in glyphs {
      glyph.glyph_id = 0;
    }
    let audit = super::super::paint::conversion_font_audit_for_direct(&paint);
    assert_eq!(
      audit
        .issues
        .iter()
        .filter(|issue| issue.kind == crate::PdfFontAuditIssueKind::MissingGlyph)
        .count(),
      2
    );
    let selection = PageSelection::from_range(document.pages.len(), None).unwrap();
    let conformance = DirectConformance::from_options(&options).unwrap();
    let pdf = write_page_document(&document, &options, &selection, Some(&paint), conformance)
      .expect("a font's .notdef glyph is renderable");
    let pdf = String::from_utf8_lossy(&pdf);
    assert!(pdf.contains("/Subtype/CIDFontType2"));
    assert!(pdf.contains("/FontFile2"));
    assert!(pdf.contains("/ToUnicode"));
    assert!(pdf.contains("/ActualText(b)"));
  }

  #[test]
  fn direct_writer_word_symbol_notdef_keeps_its_physical_face_visible() {
    let style = common::TextStyle {
      font_family: Some("MT Extra".into()),
      font_size: Pt(28.0),
      color: color(0, 0, 0, u8::MAX),
      ..Default::default()
    };
    // MT Extra is an optional Office-installed face. Exercise its real symbol
    // cmap when available without importing a proprietary font fixture.
    let Some(face) = ooxmlsdk_layout::fonts::FontResolver::default().cached_text_face(&style)
    else {
      return;
    };
    if !face.id().split(':').any(|part| part == "MT-Extra") {
      return;
    }
    let mut document = text_document("\u{f02a}\u{f035}", style);
    let common::DisplayItem::Text(text) = &mut document.pages[0].items[0] else {
      unreachable!();
    };
    text.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
    let mut options = uncompressed_options();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(crate::PdfDocumentKind::Docx);
    let paint = super::super::paint::prepare_for_direct(&document, &options);
    let super::super::paint::PaintItem::Text(text) = &paint.pages[0].items[0] else {
      unreachable!();
    };
    let runs = text.portions[0].glyphs.as_ref().unwrap();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].glyphs.iter().all(|glyph| glyph.glyph_id == 0));
    assert!(
      skrifa::FontRef::from_index(runs[0].font_face.data.as_slice(), runs[0].font_face.index)
        .unwrap()
        .charmap()
        .is_symbol()
    );
    let selection = PageSelection::from_range(document.pages.len(), None).unwrap();
    let conformance = DirectConformance::from_options(&options).unwrap();
    let pdf =
      write_page_document(&document, &options, &selection, Some(&paint), conformance).unwrap();
    let serialized = String::from_utf8_lossy(&pdf);
    assert!(serialized.contains("MT-Extra"));
    assert!(!serialized.contains("/ca 0"));
    assert!(serialized.contains("/ActualText<FEFFF035>"));
  }

  #[test]
  fn direct_writer_word_winansi_controls_keep_source_missing_glyph_advances() {
    let mut document = text_document(
      "A\u{81}B\u{8d}C",
      common::TextStyle {
        font_family: Some("Arial".into()),
        font_size: Pt(12.0),
        color: color(0, 0, 0, u8::MAX),
        ..Default::default()
      },
    );
    let common::DisplayItem::Text(text) = &mut document.pages[0].items[0] else {
      unreachable!();
    };
    text.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
    let mut options = uncompressed_options();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(crate::PdfDocumentKind::Docx);
    let paint = super::super::paint::prepare_for_direct(&document, &options);
    let super::super::paint::PaintItem::Text(text) = &paint.pages[0].items[0] else {
      unreachable!();
    };
    let missing = text
      .portions
      .iter()
      .flat_map(|portion| portion.glyphs.as_ref().unwrap())
      .flat_map(|run| &run.glyphs)
      .filter(|glyph| glyph.glyph_id == 0)
      .collect::<Vec<_>>();
    assert_eq!(missing.len(), 2);
    assert!(missing.iter().all(|g| (g.x_advance - 0.75).abs() < 0.001));
    let selection = PageSelection::from_range(document.pages.len(), None).unwrap();
    let conformance = DirectConformance::from_options(&options).unwrap();
    let pdf =
      write_page_document(&document, &options, &selection, Some(&paint), conformance).unwrap();
    let serialized = String::from_utf8_lossy(&pdf);
    assert!(serialized.contains("/Subtype/TrueType"));
    assert!(serialized.contains("/Encoding/WinAnsiEncoding"));
    assert!(serialized.contains("/Subtype/CIDFontType2"));
    assert!(serialized.contains("/Widths[750 0 0 0 0 0 0 0 0 0 0 0 750]"));
    assert!(!serialized.contains("/ActualText"));

    let options = uncompressed_options();
    let conformance = DirectConformance::from_options(&options).unwrap();
    let pdf =
      write_page_document(&document, &options, &selection, Some(&paint), conformance).unwrap();
    assert!(!String::from_utf8_lossy(&pdf).contains("/WinAnsiEncoding"));
  }

  #[test]
  fn direct_writer_word_missing_private_use_is_transparent_but_preserves_text() {
    let mut document = text_document(
      "A\u{e037}B\u{e038}C",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(13.0),
        color: color(0, 0, 0, u8::MAX),
        ..Default::default()
      },
    );
    let common::DisplayItem::Text(text) = &mut document.pages[0].items[0] else {
      unreachable!();
    };
    text.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
    let mut options = uncompressed_options();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(crate::PdfDocumentKind::Docx);
    let mut paint = super::super::paint::prepare_for_direct(&document, &options);
    let super::super::paint::PaintItem::Text(text) = &mut paint.pages[0].items[0] else {
      unreachable!();
    };
    let mut missing_count = 0;
    for portion in &mut text.portions {
      for run in portion.glyphs.as_mut().unwrap() {
        for glyph in &mut run.glyphs {
          if text.item.text[glyph.text_range.clone()]
            .chars()
            .any(super::super::paint::is_unicode_private_use)
          {
            glyph.glyph_id = 0;
            missing_count += 1;
          }
        }
      }
    }
    assert_eq!(missing_count, 2);
    let selection = PageSelection::from_range(document.pages.len(), None).unwrap();
    let conformance = DirectConformance::from_options(&options).unwrap();
    let pdf =
      write_page_document(&document, &options, &selection, Some(&paint), conformance).unwrap();
    let serialized = String::from_utf8_lossy(&pdf);
    assert!(serialized.contains("/ca 0"));
    assert!(serialized.contains("/ActualText<FEFFE038>"));
    let mut cmaps = String::new();
    for (start, _) in pdf
      .windows(10)
      .enumerate()
      .filter(|(_, s)| *s == b"/Type/CMap")
    {
      let stream = start
        + pdf[start..]
          .windows(7)
          .position(|s| s == b"stream\n")
          .unwrap()
        + 7;
      let mut decoder = flate2::read::ZlibDecoder::new(&pdf[stream..]);
      std::io::Read::read_to_string(&mut decoder, &mut cmaps).unwrap();
    }
    assert!(cmaps.contains("<E037>"), "{cmaps}");

    // Other producers retain ordinary .notdef painting for the same source.
    let options = uncompressed_options();
    let conformance = DirectConformance::from_options(&options).unwrap();
    let pdf =
      write_page_document(&document, &options, &selection, Some(&paint), conformance).unwrap();
    let pdf = String::from_utf8_lossy(&pdf);
    assert!(!pdf.contains("/ca 0"), "{pdf}");
  }

  #[test]
  fn direct_writer_accepts_the_source_backed_pdf_semantic_remapping_families() {
    let base_style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      ..Default::default()
    };
    let mut small_caps = base_style.clone();
    small_caps.small_caps = true;
    let mut uppercase = base_style.clone();
    uppercase.uppercase = true;
    let mut symbol = base_style.clone();
    symbol.font_family = Some("Symbol".into());
    symbol.explicit_symbol_character = true;

    for (source, style) in [
      ("small caps", small_caps),
      ("uppercase", uppercase),
      ("A\u{2011}B", base_style.clone()),
      ("☀\u{fe0e}", base_style),
      ("\u{f0b7}", symbol),
    ] {
      let pdf = render(&text_document(source, style), &uncompressed_options()).unwrap();
      assert!(String::from_utf8_lossy(&pdf).contains("/ToUnicode"));
    }
  }

  #[test]
  fn direct_writer_pdfa3a_covers_private_use_mappings_with_actual_text() {
    let creation_date = crate::PdfDateTime {
      year: 2026,
      month: Some(10),
      day: Some(20),
      hour: Some(0),
      minute: Some(0),
      second: Some(0),
      utc_offset_hour: Some(0),
      utc_offset_minute: Some(0),
    };
    for source in ["A\u{e225}B\u{e226}\u{e225}C", "A\u{f0000}B\u{100001}C"] {
      for semantic_only in [false, true] {
        let document = text_document(
          source,
          common::TextStyle {
            font_family: Some("Calibri".into()),
            font_size: Pt(12.0),
            color: color(0, 0, 0, u8::MAX),
            semantic_only,
            ..Default::default()
          },
        );
        let mut options = uncompressed_options();
        options.standards = vec![PdfStandard::PdfA3a, PdfStandard::PdfUa1];
        options.default_document_language = Some("en-US".to_string());
        options.metadata.title = Some("Private-use text".to_string());
        options.metadata.creation_date = Some(creation_date);
        let pdf = render(&document, &options).unwrap();
        let serialized = String::from_utf8_lossy(&pdf);
        let mut covered = String::new();
        for property in serialized.split("/ActualText<").skip(1) {
          let end = property.find('>').unwrap();
          let hex = &property[..end];
          assert!(property[end + 1..].starts_with(">>BDC"));
          assert_eq!(hex.len() % 4, 0);
          let utf16 = (0..hex.len())
            .step_by(4)
            .map(|i| u16::from_str_radix(&hex[i..i + 4], 16).unwrap())
            .collect::<Vec<_>>();
          assert_eq!(utf16[0], 0xfeff);
          covered.extend(
            String::from_utf16(&utf16[1..])
              .unwrap()
              .chars()
              .filter(|&ch| super::super::paint::is_unicode_private_use(ch)),
          );
        }
        let expected: String = source
          .chars()
          .filter(|&ch| super::super::paint::is_unicode_private_use(ch))
          .collect();
        assert_eq!(covered, expected, "semantic_only={semantic_only}");
      }
    }

    // A first, unambiguous PUA mapping needs no added wrapper in profiles
    // without the levelA requirement. Existing CID-conflict policy is separate.
    let document = text_document(
      "A\u{e225}B",
      common::TextStyle {
        font_family: Some("Calibri".into()),
        font_size: Pt(12.0),
        ..Default::default()
      },
    );
    for standard in [PdfStandard::Pdf14, PdfStandard::PdfA3u, PdfStandard::PdfUa1] {
      let mut options = uncompressed_options();
      options.standards = vec![standard];
      options.default_document_language = Some("en-US".to_string());
      options.metadata.title = Some("Private-use text".to_string());
      options.metadata.creation_date = Some(creation_date);
      let pdf = render(&document, &options).unwrap();
      assert!(!String::from_utf8_lossy(&pdf).contains("/ActualText"));
    }
  }

  #[test]
  fn direct_writer_applies_profile_semantic_rules_after_legacy_symbol_remapping() {
    assert!(ensure_glyph_semantic_mapping_supported("\u{2022}", true, true, false).is_ok());
    let webdings = super::super::paint::symbol_font_semantic_text(
      "\u{f045}\u{f04a}\u{f049}",
      Some("Webdings"),
      None,
    );
    assert!(ensure_glyph_semantic_mapping_supported(&webdings, true, true, false).is_ok());
    assert!(ensure_glyph_semantic_mapping_supported("\u{f0b7}", false, false, false).is_ok());
    assert!(ensure_glyph_semantic_mapping_supported("\u{f0b7}", true, false, false).is_ok());
    assert!(matches!(
      ensure_glyph_semantic_mapping_supported("\u{f0b7}", true, true, false),
      Err(PdfError::DirectWriterUnsupported {
        feature: "private-use glyph semantics in PDF/A-3a"
      })
    ));
    assert!(ensure_glyph_semantic_mapping_supported("\u{f0b7}", true, true, true).is_ok());
    for semantic in ["", "\0", "\u{feff}", "\u{fffe}"] {
      assert!(matches!(
        ensure_glyph_semantic_mapping_supported(semantic, true, true, true),
        Err(PdfError::DirectWriterUnsupported {
          feature: "invalid glyph semantics in a Unicode-mapped PDF profile"
        })
      ));
    }
    assert!(ensure_glyph_semantic_mapping_supported("\0", false, false, false).is_ok());
    assert!(matches!(
      ensure_glyph_semantic_mapping_supported("\0", true, false, false),
      Err(PdfError::DirectWriterUnsupported {
        feature: "invalid glyph semantics in a Unicode-mapped PDF profile"
      })
    ));
  }

  #[test]
  fn direct_writer_legacy_symbol_selectors_keep_unknown_private_use_rejected() {
    for (family, source) in [("Wingdings", "\u{f0e8}"), ("Symbol", "\u{f0ae}")] {
      let semantic = super::super::paint::symbol_font_semantic_text(source, Some(family), None);
      assert!(ensure_glyph_semantic_mapping_supported(&semantic, true, true, false).is_ok());
      for (family, source) in [("Calibri", source), (family, "\u{e225}")] {
        let unsupported =
          super::super::paint::symbol_font_semantic_text(source, Some(family), None);
        assert!(matches!(
          ensure_glyph_semantic_mapping_supported(&unsupported, true, true, false),
          Err(PdfError::DirectWriterUnsupported {
            feature: "private-use glyph semantics in PDF/A-3a"
          })
        ));
      }
    }
    // Office keeps Symbol DE private; level A still requires covering
    // ActualText for that mapping, independently of its known glyph.
    let private = super::super::paint::symbol_font_semantic_text("\u{f0de}", Some("Symbol"), None);
    assert_eq!(private, "\u{f0de}");
    assert!(ensure_glyph_semantic_mapping_supported(&private, true, true, false).is_err());
    assert!(ensure_glyph_semantic_mapping_supported(&private, true, true, true).is_ok());
    let mixed =
      super::super::paint::symbol_font_semantic_text("\u{f0e8}\u{e225}", Some("Wingdings"), None);
    assert_eq!(mixed, "\u{2794}\u{e225}");
    assert!(matches!(
      ensure_glyph_semantic_mapping_supported(&mixed, true, true, false),
      Err(PdfError::DirectWriterUnsupported {
        feature: "private-use glyph semantics in PDF/A-3a"
      })
    ));
  }

  #[test]
  fn direct_writer_raises_only_actual_text_pdf14_to_the_pdf15_feature_floor() {
    assert_eq!(actual_text_version_floor((1, 4), false), (1, 4));
    assert_eq!(actual_text_version_floor((1, 4), true), (1, 5));
    assert_eq!(actual_text_version_floor((1, 5), true), (1, 5));
    assert_eq!(actual_text_version_floor((2, 0), true), (2, 0));
  }

  #[test]
  fn direct_writer_isolates_source_backed_synthetic_bold_and_italic_state() {
    let synthesis = DirectTextSynthesis {
      bold: true,
      italic: true,
      color: super::super::paint::RgbColor {
        r: 12,
        g: 34,
        b: 56,
      },
      stroke_width_pt: DirectTextSynthesis::stroke_width(18., false, false),
      baseline_y: 96.0,
    };
    let mut content = Content::with_settings(Settings { pretty: false });
    synthesis.begin(&mut content);
    content
      .begin_text()
      .set_text_rendering_mode(synthesis.rendering_mode());
    content.end_text();
    synthesis.end(&mut content);
    let content = String::from_utf8(content.finish().into_vec()).unwrap();

    assert!(content.starts_with("q"), "{content}");
    assert!(
      content.contains("0.047058824 0.13333334 0.21960784 RG"),
      "{content}"
    );
    assert!(content.contains("0.6 w"), "{content}");
    assert!(content.contains("1 0 -0.33333334 1 32 0 cm"), "{content}");
    assert!(content.contains("2 Tr"), "{content}");
    assert!(content.ends_with('Q'), "{content}");

    for (size, native_width) in [
      (8.04, 0.22971),
      (9.48, 0.27086),
      (9.96, 0.28457),
      (12.0, 0.34286),
      (18.0, 0.51429),
      (24.0, 0.68571),
    ] {
      let word = DirectTextSynthesis {
        stroke_width_pt: DirectTextSynthesis::stroke_width(size, true, false),
        ..synthesis
      };
      let mut content = Content::with_settings(Settings { pretty: false });
      word.begin(&mut content);
      word.end(&mut content);
      let content = String::from_utf8(content.finish().into_vec()).unwrap();
      let tokens = content.split_whitespace().collect::<Vec<_>>();
      let width = tokens.windows(2).find(|pair| pair[1] == "w").unwrap()[0]
        .parse::<f32>()
        .unwrap();
      assert!((width - native_width).abs() < 0.00001);
    }

    let ordinary = DirectTextSynthesis {
      bold: false,
      italic: false,
      color: super::super::paint::RgbColor {
        r: 12,
        g: 34,
        b: 56,
      },
      stroke_width_pt: DirectTextSynthesis::stroke_width(18., false, false),
      baseline_y: 96.0,
    };
    let mut ordinary_content = Content::with_settings(Settings { pretty: false });
    ordinary.begin(&mut ordinary_content);
    ordinary.end(&mut ordinary_content);
    assert!(ordinary_content.finish().into_vec().is_empty());
    assert_eq!(ordinary.rendering_mode(), TextRenderingMode::Fill);
  }

  #[test]
  fn direct_writer_applies_only_finite_positive_resolved_text_clips() {
    let text_style = || common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      ..Default::default()
    };
    let set_clip = |document: &mut common::LayoutDocument<'static>, clip| {
      let common::DisplayItem::Text(text) = &mut document.pages[0].items[0] else {
        unreachable!();
      };
      text.paint_clip = Some(clip);
    };

    let mut clipped = text_document("clipped text", text_style());
    set_clip(
      &mut clipped,
      common::Rect {
        origin: common::Point {
          x: Pt(80.0),
          y: Pt(60.0),
        },
        size: Size {
          width: Pt(10.0),
          height: Pt(20.0),
        },
      },
    );
    let clipped =
      String::from_utf8_lossy(&render(&clipped, &uncompressed_options()).unwrap()).into_owned();
    let clip = clipped.find("80 60 10 20 re\nW\nn").unwrap();
    let text = clipped[clip..].find("BT").unwrap() + clip;
    let restore = clipped[text..].find("\nQ").unwrap() + text;
    assert!(clip < text && text < restore, "{clipped}");

    let mut empty = text_document("not clipped", text_style());
    set_clip(
      &mut empty,
      common::Rect {
        origin: common::Point {
          x: Pt(80.0),
          y: Pt(60.0),
        },
        size: Size {
          width: Pt(0.0),
          height: Pt(20.0),
        },
      },
    );
    let empty =
      String::from_utf8_lossy(&render(&empty, &uncompressed_options()).unwrap()).into_owned();
    assert!(!empty.contains("80 60 0 20 re"), "{empty}");
    assert!(empty.contains("BT"), "{empty}");

    let mut invalid = text_document("invalid clip", text_style());
    set_clip(
      &mut invalid,
      common::Rect {
        origin: common::Point {
          x: Pt(f32::NAN),
          y: Pt(60.0),
        },
        size: Size {
          width: Pt(10.0),
          height: Pt(20.0),
        },
      },
    );
    assert!(matches!(
      render(&invalid, &uncompressed_options()),
      Err(PdfError::Writer(message)) if message.contains("text clip rectangle")
    ));
  }

  #[test]
  fn direct_writer_matches_native_excel_font_underline_bands() {
    // Independent plain/rich Office controls, three lines per font. These
    // are the observed top offsets and filled heights at the printed sizes.
    for (family, size, offset, thickness) in [
      ("Arial", 7.08, 0.72, 0.48),
      ("Calibri", 7.08, 0.84, 0.48),
      ("Cambria", 14.16, 0.84, 0.84),
      ("Times New Roman", 21.24, 2.28, 1.08),
    ] {
      let mut document = text_document(
        "Hxgj",
        common::TextStyle {
          font_family: Some(family.into()),
          font_size: Pt(size),
          color: color(0, 0, 0, u8::MAX),
          underline: true,
          office_text_array: true,
          ..Default::default()
        },
      );
      let common::DisplayItem::Text(run) = &mut document.pages[0].items[0] else {
        panic!("text control");
      };
      run.origin.y = Pt(100.0);
      run.origin_is_baseline = true;
      let pdf =
        String::from_utf8_lossy(&render(&document, &uncompressed_options()).unwrap()).into_owned();
      let glyph_end = pdf.find("ET").unwrap();
      let rectangles = pdf[glyph_end..]
        .lines()
        .filter(|line| line.split_whitespace().last() == Some("re"))
        .map(|line| {
          let values = line.split_whitespace().collect::<Vec<_>>();
          values[values.len() - 5..values.len() - 1]
            .iter()
            .map(|value| value.parse::<f32>().unwrap())
            .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
      assert_eq!(rectangles.len(), 1, "{family}: {pdf}");
      assert!(
        (rectangles[0][1] - (100.0 + offset)).abs() < 0.0001,
        "{family}"
      );
      assert!((rectangles[0][3] - thickness).abs() < 0.0001, "{family}");
      assert!(pdf[glyph_end..].contains("\nf\n"), "{family}: {pdf}");
      assert!(!pdf[glyph_end..].contains("\nS\n"), "{family}: {pdf}");
    }
  }

  #[test]
  fn direct_writer_paints_resolved_underline_and_strikethrough_after_glyphs() {
    let document = text_document(
      "decorated",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(12.0),
        color: color(0, 0, 0, u8::MAX),
        underline: true,
        strikethrough: true,
        underline_color: Some(color(255, 0, 0, u8::MAX)),
        ..Default::default()
      },
    );

    let pdf =
      String::from_utf8_lossy(&render(&document, &uncompressed_options()).unwrap()).into_owned();
    let glyphs = pdf.find("ET").unwrap();
    let underline = pdf[glyphs..].find("1 0 0 RG").unwrap() + glyphs;
    let strikethrough = pdf[underline..].find("0 0 0 RG").unwrap() + underline;
    assert!(glyphs < underline && underline < strikethrough, "{pdf}");
    assert_eq!(pdf[glyphs..].matches("\nS").count(), 2, "{pdf}");

    let mut invalid_content = Content::with_settings(Settings { pretty: false });
    let invalid = super::super::paint::PaintStrokeLine {
      x1_pt: f32::NAN,
      y1_pt: 10.0,
      x2_pt: 20.0,
      y2_pt: 10.0,
      width_pt: 1.0,
      color: super::super::paint::RgbColor { r: 0, g: 0, b: 0 },
    };
    assert!(matches!(
      write_prepared_text_decoration(&mut invalid_content, &invalid, TextDecorationPaint::Stroke),
      Err(PdfError::Writer(message)) if message.contains("text decoration")
    ));
    assert!(invalid_content.finish().into_vec().is_empty());
  }

  #[test]
  fn direct_writer_serializes_uri_link_annotations_from_text_and_link_areas() {
    let mut area_document = blank_document(&[(100.0, 100.0)]);
    area_document.pages[0]
      .items
      .push(common::DisplayItem::LinkArea(common::LinkArea {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(10.0),
            y: Pt(20.0),
          },
          size: Size {
            width: Pt(30.0),
            height: Pt(40.0),
          },
        },
        target: "https://example.test/report.docx?view=1".into(),
      }));
    let mut options = uncompressed_options();
    options.links.convert_office_targets_to_pdf_targets = true;
    let area_pdf = String::from_utf8_lossy(&render(&area_document, &options).unwrap()).into_owned();
    assert!(area_pdf.contains("/Subtype/Link"), "{area_pdf}");
    assert!(area_pdf.contains("/Rect[10 39.96 40 79.96]"), "{area_pdf}");
    assert!(area_pdf.contains("/Border[0 0 0]"), "{area_pdf}");
    assert!(area_pdf.contains("/F 4"), "{area_pdf}");
    assert!(area_pdf.contains("/Contents(https://example.test/report.docx?view=1)"));
    assert!(
      area_pdf.contains("/S/URI/URI(https://example.test/report.pdf?view=1)"),
      "{area_pdf}"
    );
    assert!(area_pdf.contains("/Annots["), "{area_pdf}");

    let mut text_document = text_document(
      "Linked text",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(12.0),
        color: color(0, 0, 0, u8::MAX),
        ..Default::default()
      },
    );
    let common::DisplayItem::Text(text) = &mut text_document.pages[0].items[0] else {
      unreachable!();
    };
    text.hyperlink_url = Some("https://example.test/text".into());
    let text_pdf =
      String::from_utf8_lossy(&render(&text_document, &uncompressed_options()).unwrap())
        .into_owned();
    assert!(text_pdf.contains("/Subtype/Link"), "{text_pdf}");
    assert!(text_pdf.contains("/Contents(Linked text)"), "{text_pdf}");
    assert!(
      text_pdf.contains("/S/URI/URI(https://example.test/text)"),
      "{text_pdf}"
    );
  }

  #[test]
  fn direct_writer_omits_removed_missing_and_invalid_link_annotations() {
    let link_area = |width| {
      common::DisplayItem::LinkArea(common::LinkArea {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(10.0),
            y: Pt(20.0),
          },
          size: Size {
            width: Pt(width),
            height: Pt(40.0),
          },
        },
        target: "https://example.test/report".into(),
      })
    };

    let mut removed = blank_document(&[(100.0, 100.0)]);
    removed.pages[0].items.push(link_area(30.0));
    let mut options = uncompressed_options();
    options.links.default_action = crate::PdfLinkDefaultAction::RemoveExternalLinks;
    let removed = String::from_utf8_lossy(&render(&removed, &options).unwrap()).into_owned();
    assert!(!removed.contains("/Subtype/Link"), "{removed}");
    assert!(!removed.contains("/Annots["), "{removed}");

    let mut invalid = blank_document(&[(100.0, 100.0)]);
    invalid.pages[0].items.push(link_area(0.0));
    invalid.pages[0].items.push(link_area(f32::NAN));
    let invalid =
      String::from_utf8_lossy(&render(&invalid, &uncompressed_options()).unwrap()).into_owned();
    assert!(!invalid.contains("/Subtype/Link"), "{invalid}");
    assert!(!invalid.contains("/Annots["), "{invalid}");
  }

  #[test]
  fn direct_writer_internal_note_links_follow_selected_output_pages() {
    let style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      ..Default::default()
    };
    let mut reference = text_document("reference", style.clone()).pages[0]
      .items
      .remove(0);
    let common::DisplayItem::Text(reference_text) = &mut reference else {
      unreachable!();
    };
    reference_text.hyperlink_url = Some("ooxmlsdk-pdf:footnote-reference:7".into());
    let mut backlink = text_document("backlink", style).pages[0].items.remove(0);
    let common::DisplayItem::Text(backlink_text) = &mut backlink else {
      unreachable!();
    };
    backlink_text.origin = common::Point {
      x: Pt(96.0),
      y: Pt(120.0),
    };
    backlink_text.hyperlink_url = Some("ooxmlsdk-pdf:footnote-backlink:7".into());

    let mut document = blank_document(&[(612.0, 792.0), (612.0, 792.0)]);
    document.pages[0].items.push(reference);
    document.pages[1].items.push(backlink);
    let mut options = uncompressed_options();
    options.general.page_range = Some("2,1".to_string());
    let selected = String::from_utf8_lossy(&render(&document, &options).unwrap()).into_owned();
    assert_eq!(selected.matches("/Subtype/Link").count(), 2, "{selected}");
    assert!(selected.contains("/Dest[3 0 R/XYZ"), "{selected}");
    assert!(selected.contains("/Dest[5 0 R/XYZ"), "{selected}");
    assert!(!selected.contains("/S/URI"), "{selected}");

    options.general.page_range = Some("1".to_string());
    let missing = String::from_utf8_lossy(&render(&document, &options).unwrap()).into_owned();
    assert!(!missing.contains("/Subtype/Link"), "{missing}");
    assert!(!missing.contains("/Annots["), "{missing}");
  }

  #[test]
  fn direct_writer_paints_filled_and_stroked_endpoint_markers_after_a_shortened_shaft() {
    let marker = |kind| common::StrokeEnd {
      kind,
      width: common::StrokeEndSize::Medium,
      length: common::StrokeEndSize::Medium,
    };
    let stroke = common::Stroke {
      width: Pt(2.0),
      color: color(255, 0, 0, 128),
      head_end: Some(marker(common::StrokeEndKind::Triangle)),
      tail_end: Some(marker(common::StrokeEndKind::Arrow)),
      ..Default::default()
    };
    let mut document = blank_document(&[(100.0, 100.0)]);
    document.pages[0]
      .items
      .push(common::DisplayItem::Path(common::PathItem {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(10.0),
            y: Pt(50.0),
          },
          size: Size {
            width: Pt(80.0),
            height: Pt(0.0),
          },
        },
        points: vec![
          common::Point {
            x: Pt(10.0),
            y: Pt(50.0),
          },
          common::Point {
            x: Pt(90.0),
            y: Pt(50.0),
          },
        ],
        commands: Vec::new(),
        closed: false,
        fill: common::Fill::None,
        stroke: Some(stroke.clone()),
      }));

    let pdf =
      String::from_utf8_lossy(&render(&document, &uncompressed_options()).unwrap()).into_owned();
    assert!(pdf.contains("10 50 m 88 50 l\nS"), "{pdf}");
    assert!(pdf.contains("1 J"), "{pdf}");
    assert!(pdf.contains("2 w"), "{pdf}");
    assert!(pdf.contains("\nh\nf"), "{pdf}");
    assert!(pdf.contains("/CA 0.5019608"), "{pdf}");
    assert!(pdf.contains("/ca 0.5019608"), "{pdf}");

    let mut unresolved_line = blank_document(&[(100.0, 100.0)]);
    unresolved_line.pages[0]
      .items
      .push(common::DisplayItem::Line(common::LineItem {
        start: common::Point {
          x: Pt(10.0),
          y: Pt(50.0),
        },
        end: common::Point {
          x: Pt(90.0),
          y: Pt(50.0),
        },
        stroke,
        kind: common::LineKind::Stroke,
      }));
    assert!(matches!(
      render(&unresolved_line, &uncompressed_options()),
      Err(PdfError::DirectWriterUnsupported {
        feature: "stroke endpoint markers"
      })
    ));
  }

  #[test]
  fn direct_writer_reports_the_exact_prepared_glyphs_used_for_serialization() {
    let document = text_document(
      "aaaa",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(12.0),
        color: color(0, 0, 0, u8::MAX),
        ..Default::default()
      },
    );

    let output = render_with_diagnostics(&document, &uncompressed_options()).unwrap();
    assert_eq!(output.diagnostics.fonts.len(), 1);
    assert_eq!(output.diagnostics.pages.len(), 1);
    let text = &output.diagnostics.pages[0].text_runs[0];
    assert_eq!(text.text, "aaaa");
    assert_eq!(text.portions.len(), 1);
    assert!(text.portions[0].has_explicit_glyphs);
    assert_eq!(text.portions[0].glyph_runs.len(), 1);
    assert_eq!(text.portions[0].glyph_runs[0].glyphs.len(), 4);
    assert!(String::from_utf8_lossy(&output.pdf).contains("/Subtype/Type0"));
  }

  #[test]
  fn direct_writer_keeps_opaque_text_with_paint_metadata_as_pdf_text() {
    for outlined in [false, true] {
      let document = text_document(
        "first second",
        common::TextStyle {
          font_family: Some("Liberation Serif".into()),
          font_size: Pt(12.0),
          color: color(0, 0, 0, u8::MAX),
          pdf_glyph_outlines: outlined,
          pdf_glyph_outline_options: Some(Arc::new(common::PdfGlyphOutlineOptions {
            fill: Some(common::Fill::Solid(color(0, 0, 0, u8::MAX))),
            outline_fill: Some(common::Fill::None),
            ..Default::default()
          })),
          ..Default::default()
        },
      );
      let output = render_with_font_audit(&document, &uncompressed_options()).unwrap();
      let pdf = String::from_utf8_lossy(&output.pdf);
      assert_eq!(pdf.contains("/ToUnicode"), !outlined);
      assert_eq!(pdf.contains("/Subtype/Type0"), !outlined);
      assert_eq!(output.audit.painted_text_portion_count > 0, !outlined);
    }
  }

  #[test]
  fn direct_writer_font_audit_counts_serialized_text_instead_of_returning_an_empty_audit() {
    let document = text_document(
      "aaaa",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(12.0),
        color: color(0, 0, 0, u8::MAX),
        ..Default::default()
      },
    );

    let output = render_with_font_audit(&document, &uncompressed_options()).unwrap();
    assert_eq!(output.audit.fonts.len(), 1);
    assert_eq!(output.audit.text_portion_count, 1);
    assert_eq!(output.audit.painted_text_portion_count, 1);
    assert_eq!(output.audit.explicit_glyph_portion_count, 1);
    assert_eq!(output.audit.glyph_run_count, 1);
    assert_eq!(output.audit.glyph_count, 4);
    assert_eq!(output.audit.actual_text_cluster_count, 0);
    assert!(output.audit.issues.is_empty());
    assert!(String::from_utf8_lossy(&output.pdf).contains("/ToUnicode"));
  }

  #[test]
  fn direct_writer_tagged_text_closes_the_structure_and_parent_tree_indexes() {
    let document = text_document(
      "Tagged paragraph",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(12.0),
        color: color(0, 0, 0, u8::MAX),
        ..Default::default()
      },
    );
    let mut options = uncompressed_options();
    options.general.tagged_pdf = true;
    options.ui_language = Some("en-US".to_string());

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);

    assert!(pdf.contains("/MarkInfo<</Marked true>>"), "{pdf}");
    assert!(pdf.contains("/StructTreeRoot"), "{pdf}");
    assert!(pdf.contains("/Type/StructTreeRoot"), "{pdf}");
    assert!(pdf.contains("/S/Document"), "{pdf}");
    assert!(pdf.contains("/S/Part"), "{pdf}");
    assert!(pdf.contains("/S/P"), "{pdf}");
    assert!(pdf.contains("/Span<</MCID 0>>BDC"), "{pdf}");
    assert!(pdf.contains("/StructParents 0"), "{pdf}");
    assert!(pdf.contains("/ParentTree"), "{pdf}");
    assert!(pdf.contains("/ParentTreeNextKey 1"), "{pdf}");
    assert_eq!(pdf.matches("/MCID 0").count(), 1);
  }

  #[test]
  fn direct_writer_tagged_no_fill_text_has_no_empty_mcid_or_font_resource() {
    let document = text_document(
      "Invisible due to no fill",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(12.0),
        color: color(255, 255, 255, 0),
        ..Default::default()
      },
    );
    let mut options = uncompressed_options();
    options.general.tagged_pdf = true;
    options.ui_language = Some("en-US".to_string());

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);

    assert!(pdf.contains("/MarkInfo<</Marked true>>"), "{pdf}");
    assert!(pdf.contains("/S/Document"), "{pdf}");
    assert!(pdf.contains("/S/Part"), "{pdf}");
    assert!(!pdf.contains("/MCID"), "{pdf}");
    assert!(!pdf.contains("/StructParents"), "{pdf}");
    assert!(!pdf.contains("/ParentTree"), "{pdf}");
    assert!(!pdf.contains("/Subtype/Type0"), "{pdf}");
    assert!(!pdf.contains("BT"), "{pdf}");
  }

  #[test]
  fn direct_writer_tagged_layout_artifact_has_no_semantic_mcid_or_parent_index() {
    let mut document = blank_document(&[(612.0, 792.0)]);
    document.pages[0]
      .items
      .push(common::DisplayItem::Rect(common::RectItem {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(10.0),
            y: Pt(20.0),
          },
          size: Size {
            width: Pt(30.0),
            height: Pt(40.0),
          },
        },
        fill: common::Fill::Solid(color(255, 0, 0, u8::MAX)),
        stroke: None,
      }));
    let mut options = uncompressed_options();
    options.general.tagged_pdf = true;

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);

    assert!(pdf.contains("/Artifact<</Type/Layout>>BDC"), "{pdf}");
    assert!(pdf.contains("/MarkInfo<</Marked true>>"), "{pdf}");
    assert!(pdf.contains("/S/Document"), "{pdf}");
    assert!(pdf.contains("/S/Part"), "{pdf}");
    assert!(!pdf.contains("/MCID"), "{pdf}");
    assert!(!pdf.contains("/StructParents"), "{pdf}");
    assert!(!pdf.contains("/ParentTree"), "{pdf}");
  }

  #[test]
  fn direct_writer_painted_text_artifact_retains_font_operators_without_a_logical_text_node() {
    let style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(192, 192, 192, u8::MAX),
      pdf_painted_artifact: true,
      ..Default::default()
    };
    let document = text_document("Shadow", style);
    let mut options = uncompressed_options();
    options.general.tagged_pdf = true;
    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("/Artifact<</Type/Layout>>BDC"), "{pdf}");
    assert!(pdf.contains("BT"), "{pdf}");
    assert!(pdf.contains("/Subtype/Type0"), "{pdf}");
    assert!(pdf.contains("/ToUnicode"), "{pdf}");
    assert!(!pdf.contains("/MCID"), "{pdf}");
    assert!(!pdf.contains("/StructParents"), "{pdf}");
    assert!(!pdf.contains("/ParentTree"), "{pdf}");
  }

  #[test]
  fn direct_writer_tagged_mcid_scope_resets_per_page_while_parent_keys_do_not() {
    let mut document = text_document(
      "Page one",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(12.0),
        color: color(0, 0, 0, u8::MAX),
        ..Default::default()
      },
    );
    let mut second_page = document.pages[0].clone();
    let common::DisplayItem::Text(text) = &mut second_page.items[0] else {
      unreachable!();
    };
    text.text = "Page two".into();
    document.pages.push(second_page);
    let mut options = uncompressed_options();
    options.general.tagged_pdf = true;

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);

    assert_eq!(pdf.matches("/Span<</MCID 0>>BDC").count(), 2, "{pdf}");
    assert!(!pdf.contains("/MCID 1"), "{pdf}");
    assert!(pdf.contains("/StructParents 0"), "{pdf}");
    assert!(pdf.contains("/StructParents 1"), "{pdf}");
    assert!(pdf.contains("/ParentTreeNextKey 2"), "{pdf}");
  }

  #[test]
  fn direct_writer_keeps_mixed_shape_and_text_z_order_in_the_shared_paint_list() {
    let mut document = text_document(
      "aaaa",
      common::TextStyle {
        font_family: Some("Liberation Serif".into()),
        font_size: Pt(12.0),
        color: color(0, 0, 0, u8::MAX),
        ..Default::default()
      },
    );
    document.pages[0].items.insert(
      0,
      common::DisplayItem::Rect(common::RectItem {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(10.0),
            y: Pt(20.0),
          },
          size: Size {
            width: Pt(30.0),
            height: Pt(40.0),
          },
        },
        fill: common::Fill::Solid(color(255, 0, 0, u8::MAX)),
        stroke: None,
      }),
    );
    document.pages[0]
      .items
      .push(common::DisplayItem::Line(common::LineItem {
        start: common::Point {
          x: Pt(100.0),
          y: Pt(100.0),
        },
        end: common::Point {
          x: Pt(120.0),
          y: Pt(100.0),
        },
        stroke: common::Stroke {
          width: Pt(1.0),
          color: color(0, 0, 255, u8::MAX),
          ..Default::default()
        },
        kind: common::LineKind::Stroke,
      }));

    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    let rect = pdf.find("10 20 30 40 re").unwrap();
    let text = pdf.find("BT").unwrap();
    let line_start = pdf.find("100 100 m").unwrap();
    let line_end = pdf[line_start..].find("120 100 l").unwrap() + line_start;
    let line_stroke = pdf[line_end..].find("\nS").unwrap() + line_end;
    assert!(rect < text && text < line_start && line_start < line_end);
    assert!(line_end < line_stroke);
  }

  #[test]
  fn direct_writer_freezes_ordinary_text_boundary_with_independent_examples() {
    let mut translucent = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      ..Default::default()
    };
    translucent.color.a = 128;
    let mut invisible = translucent.clone();
    invisible.color.a = 0;
    for alpha in [1, 128, 254] {
      let mut style = translucent.clone();
      style.color.a = alpha;
      let translucent_pdf = String::from_utf8_lossy(
        &render(&text_document("aaaa", style), &uncompressed_options()).unwrap(),
      )
      .into_owned();
      assert!(
        translucent_pdf.contains("/Type/ExtGState"),
        "{translucent_pdf}"
      );
      assert!(translucent_pdf.contains("f*"), "{translucent_pdf}");
      assert!(!translucent_pdf.contains("BT"), "{translucent_pdf}");
      if alpha == 128 {
        assert!(
          translucent_pdf.contains("/ca 0.5019608"),
          "{translucent_pdf}"
        );
      }
    }

    let invisible_pdf = String::from_utf8_lossy(
      &render(
        &text_document("aaaa", invisible.clone()),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    assert!(!invisible_pdf.contains("BT"), "{invisible_pdf}");
    assert!(!invisible_pdf.contains("/Subtype/Type0"), "{invisible_pdf}");
    assert!(
      !invisible_pdf.contains("/Type/ExtGState"),
      "{invisible_pdf}"
    );
    assert!(!invisible_pdf.contains(" rg"), "{invisible_pdf}");

    let mut invisible_highlight = invisible.clone();
    invisible_highlight.highlight = Some(color(255, 255, 0, u8::MAX));
    let invisible_highlight_pdf = String::from_utf8_lossy(
      &render(
        &text_document("aaaa", invisible_highlight),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    assert!(invisible_highlight_pdf.contains("1 1 0 rg"));
    assert!(invisible_highlight_pdf.contains(" re\nf"));
    assert!(!invisible_highlight_pdf.contains("BT"));

    let outline_color = color(57, 82, 116, u8::MAX);
    let outline_only = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(235, 233, 233, 0),
      outline_color: Some(outline_color),
      outline_width: Pt(0.5),
      pdf_glyph_outlines: true,
      pdf_glyph_outline_options: Some(Arc::new(common::PdfGlyphOutlineOptions {
        outline_stroke: Some(common::Stroke {
          width: Pt(0.5),
          color: outline_color,
          ..Default::default()
        }),
        ..Default::default()
      })),
      ..Default::default()
    };
    let outline_only_pdf = String::from_utf8_lossy(
      &render(
        &text_document("aaaa", outline_only),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    assert!(outline_only_pdf.contains("\nS\n"), "{outline_only_pdf}");
    assert!(!outline_only_pdf.contains("BT"), "{outline_only_pdf}");

    let highlighted = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      highlight: Some(color(255, 255, 0, u8::MAX)),
      ..Default::default()
    };
    let highlighted_pdf = String::from_utf8_lossy(
      &render(&text_document("aaaa", highlighted), &uncompressed_options()).unwrap(),
    )
    .into_owned();
    let highlight_color = highlighted_pdf.find("1 1 0 rg").unwrap();
    let highlight_rect =
      highlighted_pdf[highlight_color..].find(" re\nf").unwrap() + highlight_color;
    let text = highlighted_pdf[highlight_rect..].find("BT").unwrap() + highlight_rect;
    assert!(highlight_color < highlight_rect && highlight_rect < text);

    let rotated = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      rotation_degrees: 30.0,
      ..Default::default()
    };
    let rotated_pdf = String::from_utf8_lossy(
      &render(&text_document("aaaa", rotated), &uncompressed_options()).unwrap(),
    )
    .into_owned();
    assert_eq!(content_matrices(&rotated_pdf).len(), 2, "{rotated_pdf}");
  }

  #[test]
  fn direct_writer_rotates_the_complete_text_paint_about_one_frozen_center() {
    let style = common::TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      color: color(0, 0, 0, u8::MAX),
      highlight: Some(color(255, 255, 0, u8::MAX)),
      underline: true,
      rotation_degrees: 30.0,
      ..Default::default()
    };
    let mut document = text_document("rotation", style.clone());
    let common::DisplayItem::Text(text) = &mut document.pages[0].items[0] else {
      unreachable!();
    };
    text.rotation_center = Some(common::Point {
      x: Pt(100.0),
      y: Pt(200.0),
    });
    text.paint_clip = Some(common::Rect {
      origin: common::Point {
        x: Pt(80.0),
        y: Pt(60.0),
      },
      size: Size {
        width: Pt(10.0),
        height: Pt(20.0),
      },
    });

    let ordinary =
      String::from_utf8_lossy(&render(&document, &uncompressed_options()).unwrap()).into_owned();
    let matrices = content_matrices(&ordinary);
    assert_eq!(matrices.len(), 2, "{ordinary}");
    assert_matrix_near(
      matrices[1],
      [0.866_025_4, 0.5, -0.5, 0.866_025_4, 113.397_46, -23.205_08],
    );

    let tokens = ordinary.split_ascii_whitespace().collect::<Vec<_>>();
    let rotation = tokens
      .iter()
      .enumerate()
      .filter(|(_, token)| **token == "cm")
      .nth(1)
      .map(|(index, _)| index)
      .expect("text rotation matrix");
    let page_space_clip = tokens
      .iter()
      .position(|token| *token == "W")
      .expect("resolved text clip");
    assert!(page_space_clip < rotation, "{ordinary}");
    let mut depth = 1_u32;
    let mut saw_highlight = false;
    let mut saw_text = false;
    let mut saw_decoration = false;
    for token in &tokens[rotation + 1..] {
      match *token {
        "q" => depth += 1,
        "Q" => {
          depth -= 1;
          if depth == 0 {
            break;
          }
        }
        "rg" if depth > 0 => saw_highlight = true,
        "BT" if depth > 0 => saw_text = true,
        "S" if depth > 0 => saw_decoration = true,
        _ => {}
      }
    }
    assert!(saw_highlight && saw_text && saw_decoration, "{ordinary}");

    let mut outlined_document = text_document(
      "rotation",
      common::TextStyle {
        pdf_glyph_outlines: true,
        highlight: None,
        underline: false,
        ..style
      },
    );
    let common::DisplayItem::Text(text) = &mut outlined_document.pages[0].items[0] else {
      unreachable!();
    };
    text.rotation_center = Some(common::Point {
      x: Pt(100.0),
      y: Pt(200.0),
    });
    let outlined =
      String::from_utf8_lossy(&render(&outlined_document, &uncompressed_options()).unwrap())
        .into_owned();
    let outlined_matrices = content_matrices(&outlined);
    assert_eq!(outlined_matrices.len(), 2, "{outlined}");
    assert_matrix_near(outlined_matrices[1], matrices[1]);
    assert!(!outlined.contains("BT"), "{outlined}");
    assert!(outlined.contains("f*"), "{outlined}");
  }

  #[test]
  fn direct_writer_freezes_text_rotation_identity_fallback_and_invalid_inputs() {
    assert!(
      prepared_text_rotation_transform(360.0, f32::NAN, f32::INFINITY)
        .unwrap()
        .is_none()
    );
    assert!(matches!(
      prepared_text_rotation_transform(f32::NAN, 0.0, 0.0),
      Err(PdfError::Writer(message)) if message == "text rotation angle must be finite"
    ));
    assert!(matches!(
      prepared_text_rotation_transform(30.0, f32::NAN, 0.0),
      Err(PdfError::Writer(message)) if message == "text rotation center must be finite"
    ));

    let fallback = String::from_utf8_lossy(
      &render(
        &text_document(
          "fallback",
          common::TextStyle {
            font_family: Some("Liberation Serif".into()),
            font_size: Pt(12.0),
            color: color(0, 0, 0, u8::MAX),
            rotation_degrees: 90.0,
            ..Default::default()
          },
        ),
        &uncompressed_options(),
      )
      .unwrap(),
    )
    .into_owned();
    let matrices = content_matrices(&fallback);
    assert_eq!(matrices.len(), 2, "{fallback}");
    assert_matrix_near(
      [
        matrices[1][0],
        matrices[1][1],
        matrices[1][2],
        matrices[1][3],
        0.0,
        0.0,
      ],
      [0.0, 1.0, -1.0, 0.0, 0.0, 0.0],
    );
    let recovered_x = (matrices[1][4] - matrices[1][5]) * 0.5;
    let recovered_baseline = (matrices[1][4] + matrices[1][5]) * 0.5;
    assert!((recovered_x - 72.0).abs() <= 1.0e-5, "{fallback}");
    assert!(recovered_baseline > 72.0, "{fallback}");
  }

  #[test]
  fn direct_writer_flattens_only_source_backed_identity_group_with_parent_clip() {
    let mut document = blank_document(&[(612.0, 792.0)]);
    document.pages[0]
      .items
      .push(common::DisplayItem::Group(common::CompositingGroup {
        mask: None,
        clip: Some(
          common::Rect {
            origin: common::Point {
              x: Pt(5.0),
              y: Pt(6.0),
            },
            size: Size {
              width: Pt(20.0),
              height: Pt(30.0),
            },
          }
          .into(),
        ),
        transform: None,
        blend_mode: common::BlendMode::Normal,
        opacity: 1.0,
        flatten_identity: true,
        inherit_text_line_owner: false,
        items: vec![common::DisplayItem::Rect(common::RectItem {
          bounds: common::Rect {
            origin: common::Point {
              x: Pt(0.0),
              y: Pt(0.0),
            },
            size: Size {
              width: Pt(50.0),
              height: Pt(50.0),
            },
          },
          fill: common::Fill::Solid(color(255, 0, 0, 255)),
          stroke: None,
        })],
      }));

    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    let clip = pdf.find("5 6 20 30 re").unwrap();
    let clip_operator = pdf[clip..].find("W").unwrap() + clip;
    let end_path = pdf[clip_operator..].find("n").unwrap() + clip_operator;
    let fill = pdf[end_path..].find("1 0 0 rg").unwrap() + end_path;

    assert!(clip < clip_operator && clip_operator < end_path && end_path < fill);
  }

  #[test]
  fn even_odd_group_clip_is_restored_after_the_last_child() {
    let mut document = blank_document(&[(72.0, 72.0)]);
    let point = |x, y| common::Point { x: Pt(x), y: Pt(y) };
    let triangle = |x| {
      [
        common::PathCommand::MoveTo(point(x, 1.0)),
        common::PathCommand::LineTo(point(x + 8.0, 10.0)),
        common::PathCommand::LineTo(point(x + 11.0, 1.0)),
        common::PathCommand::Close,
      ]
    };
    let commands: Vec<_> = [triangle(1.0), triangle(3.0)]
      .into_iter()
      .flatten()
      .collect();
    let clip = common::GroupClip::EvenOddPath(commands.into());
    let square = |color| {
      common::DisplayItem::Rect(common::RectItem {
        bounds: common::Rect {
          origin: point(0.0, 0.0),
          size: common::Size {
            width: Pt(20.0),
            height: Pt(20.0),
          },
        },
        fill: common::Fill::Solid(color),
        stroke: None,
      })
    };
    document.pages[0].items = vec![
      common::DisplayItem::Group(common::CompositingGroup {
        clip: Some(clip),
        mask: None,
        transform: None,
        opacity: 1.0,
        flatten_identity: true,
        inherit_text_line_owner: false,
        blend_mode: common::BlendMode::Normal,
        items: vec![square(color(255, 0, 0, 255))],
      }),
      square(color(0, 0, 255, 255)),
    ];
    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    let (contours, clipped) = pdf.split_once("W*").unwrap();
    assert!(contours.contains("1 1 m") && contours.contains("3 1 m"));
    let between = clipped
      .split_once("1 0 0 rg")
      .unwrap()
      .1
      .split_once("0 0 1 rg")
      .unwrap()
      .0;
    assert!(between.lines().any(|line| line.trim() == "Q"));
    assert!(!pdf.contains("/Subtype /Form"));
  }

  #[test]
  fn direct_writer_writes_an_authored_isolation_boundary_as_a_form_group() {
    let mut document = blank_document(&[(612.0, 792.0)]);
    document.pages[0]
      .items
      .push(common::DisplayItem::Group(common::CompositingGroup {
        mask: None,
        clip: None,
        transform: None,
        blend_mode: common::BlendMode::Normal,
        opacity: 1.0,
        flatten_identity: false,
        inherit_text_line_owner: false,
        items: vec![
          common::DisplayItem::Rect(common::RectItem {
            bounds: common::Rect {
              origin: common::Point {
                x: Pt(10.0),
                y: Pt(20.0),
              },
              size: Size {
                width: Pt(40.0),
                height: Pt(30.0),
              },
            },
            fill: common::Fill::Solid(color(255, 0, 0, 128)),
            stroke: None,
          }),
          common::DisplayItem::Rect(common::RectItem {
            bounds: common::Rect {
              origin: common::Point {
                x: Pt(30.0),
                y: Pt(20.0),
              },
              size: Size {
                width: Pt(40.0),
                height: Pt(30.0),
              },
            },
            fill: common::Fill::Solid(color(0, 0, 255, 128)),
            stroke: None,
          }),
        ],
      }));

    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert_eq!(pdf.matches("/Subtype/Form").count(), 1);
    assert!(pdf.contains("/BBox[0 0 612 792]"), "{pdf}");
    assert!(pdf.contains("/S/Transparency"), "{pdf}");
    assert!(pdf.contains("/I true"), "{pdf}");
    assert!(pdf.contains("/CS/DeviceRGB"), "{pdf}");
    assert!(pdf.contains("/XObject<</Fm0"), "{pdf}");
    assert!(pdf.contains("/Fm0 Do"), "{pdf}");
    assert!(pdf.contains("/ExtGState<</GS0"), "{pdf}");
  }

  #[test]
  fn direct_writer_applies_group_alpha_once_even_with_flatten_identity_requested() {
    for alpha in [0_u8, 64, 128, 254] {
      let mut document = blank_document(&[(612.0, 792.0)]);
      document.pages[0]
        .items
        .push(common::DisplayItem::Group(common::CompositingGroup {
          mask: None,
          clip: None,
          transform: None,
          blend_mode: common::BlendMode::Normal,
          opacity: f32::from(alpha) / 255.0,
          flatten_identity: true,
          inherit_text_line_owner: true,
          items: vec![common::DisplayItem::Rect(common::RectItem {
            bounds: common::Rect {
              origin: common::Point {
                x: Pt(10.0),
                y: Pt(20.0),
              },
              size: Size {
                width: Pt(40.0),
                height: Pt(30.0),
              },
            },
            fill: common::Fill::Solid(color(0, 0, 0, 255)),
            stroke: Some(common::Stroke {
              width: Pt(4.0),
              color: color(0, 0, 0, 255),
              ..Default::default()
            }),
          })],
        }));
      assert!(display_items_need_preparation(&document.pages[0].items));
      let bytes = render(&document, &uncompressed_options()).unwrap();
      let pdf = String::from_utf8_lossy(&bytes);
      assert_eq!(pdf.matches("/Subtype/Form").count(), 1, "{pdf}");
      assert!(pdf.contains("/I true"), "{pdf}");
      assert_eq!(pdf.matches("/ca ").count(), 1, "{pdf}");
      assert_eq!(pdf.matches("/CA ").count(), 0, "{pdf}");
      assert!(pdf.contains("/GS0 gs/Fm0 Do"), "{pdf}");
    }
  }

  #[test]
  fn direct_writer_transforms_isolated_groups_without_clipping_large_local_coordinates() {
    let mut document = blank_document(&[(612.0, 792.0)]);
    let mut group = common::CompositingGroup {
      mask: None,
      clip: None,
      transform: None,
      blend_mode: common::BlendMode::Normal,
      opacity: 1.0,
      flatten_identity: false,
      inherit_text_line_owner: false,
      items: vec![common::DisplayItem::Rect(common::RectItem {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(1400.0),
            y: Pt(1800.0),
          },
          size: Size {
            width: Pt(40.0),
            height: Pt(30.0),
          },
        },
        fill: common::Fill::Solid(color(255, 0, 0, 255)),
        stroke: None,
      })],
    };
    group.transform = Some(common::Transform {
      m11: 0.25,
      m22: 0.25,
      dx: Pt(100.0),
      dy: Pt(50.0),
      ..common::Transform::default()
    });
    document.pages[0]
      .items
      .push(common::DisplayItem::Group(group));
    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("0.25 0 0 0.25 100 50 cm"), "{pdf}");
    assert!(pdf.contains("/BBox[-400 -200 2048 2968]"), "{pdf}");
    assert!(pdf.contains("1400 1800 40 30 re"), "{pdf}");
    assert!(pdf.contains("/Fm0 Do"), "{pdf}");
  }

  #[test]
  fn direct_writer_transforms_nested_group_link_bounds_once_per_parent() {
    let mut document = blank_document(&[(612.0, 792.0)]);
    let mut child = common::CompositingGroup {
      mask: None,
      clip: None,
      transform: None,
      blend_mode: common::BlendMode::Normal,
      opacity: 1.0,
      flatten_identity: false,
      inherit_text_line_owner: false,
      items: vec![common::DisplayItem::LinkArea(common::LinkArea {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(20.0),
            y: Pt(30.0),
          },
          size: Size {
            width: Pt(40.0),
            height: Pt(10.0),
          },
        },
        target: Cow::Borrowed("https://example.com/"),
      })],
    };
    child.transform = Some(common::Transform {
      m11: 2.0,
      m22: 3.0,
      dx: Pt(10.0),
      dy: Pt(20.0),
      ..common::Transform::default()
    });
    let mut parent = common::CompositingGroup {
      mask: None,
      clip: None,
      transform: None,
      blend_mode: common::BlendMode::Normal,
      opacity: 1.0,
      flatten_identity: false,
      inherit_text_line_owner: false,
      items: vec![common::DisplayItem::Group(child)],
    };
    parent.transform = Some(common::Transform {
      m11: 0.5,
      m22: 0.5,
      dx: Pt(100.0),
      dy: Pt(50.0),
      ..common::Transform::default()
    });
    document.pages[0]
      .items
      .push(common::DisplayItem::Group(parent));
    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("/Rect[125 672 165 687]"), "{pdf}");
    assert_eq!(pdf.matches("/Subtype/Link").count(), 1);
  }

  #[test]
  fn direct_writer_keeps_other_group_compositing_states_independent() {
    let base = common::CompositingGroup {
      mask: None,
      clip: None,
      transform: None,
      blend_mode: common::BlendMode::Normal,
      opacity: 1.0,
      flatten_identity: false,
      inherit_text_line_owner: false,
      items: Vec::new(),
    };

    let mut masked = base.clone();
    masked.mask = Some(test_image_item(opaque_test_png()));
    assert!(matches!(
      ensure_group_supported(&masked),
      Err(PdfError::DirectWriterUnsupported {
        feature: "group alpha masks"
      })
    ));

    let mut transformed = base.clone();
    transformed.transform = Some(common::Transform::default());
    assert!(ensure_group_supported(&transformed).is_ok());
    transformed.transform.as_mut().unwrap().m11 = f32::NAN;
    assert!(matches!(
      ensure_group_supported(&transformed),
      Err(PdfError::Writer(_))
    ));

    let mut blended = base.clone();
    blended.blend_mode = common::BlendMode::Multiply;
    assert!(matches!(
      ensure_group_supported(&blended),
      Err(PdfError::DirectWriterUnsupported {
        feature: "group blend modes"
      })
    ));

    let mut translucent = base;
    translucent.opacity = 0.5;
    assert!(ensure_group_supported(&translucent).is_ok());
    for invalid in [f32::NAN, f32::INFINITY, -0.01, 1.01] {
      translucent.opacity = invalid;
      assert!(matches!(
        ensure_group_supported(&translucent),
        Err(PdfError::Writer(_))
      ));
    }
  }

  #[test]
  fn direct_writer_serializes_and_deduplicates_stroking_and_nonstroking_alpha() {
    let mut document = blank_document(&[(612.0, 792.0)]);
    for x in [10.0, 50.0] {
      document.pages[0]
        .items
        .push(common::DisplayItem::Rect(common::RectItem {
          bounds: common::Rect {
            origin: common::Point {
              x: Pt(x),
              y: Pt(20.0),
            },
            size: Size {
              width: Pt(30.0),
              height: Pt(40.0),
            },
          },
          fill: common::Fill::Solid(color(255, 0, 0, 128)),
          stroke: Some(common::Stroke {
            width: Pt(1.0),
            color: color(0, 0, 255, 64),
            ..Default::default()
          }),
        }));
    }

    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);

    assert_eq!(pdf.matches("/Type/ExtGState").count(), 2);
    assert!(pdf.contains("/ca 0.5019608"));
    assert!(pdf.contains("/CA 0.2509804"));
    assert_eq!(pdf.matches("/GS0 gs").count(), 2);
    assert_eq!(pdf.matches("/GS1 gs").count(), 2);
  }

  #[test]
  fn direct_writer_sets_explicit_pdf_version_but_rejects_unimplemented_pdf_a_profiles() {
    let document = blank_document(&[(612.0, 792.0)]);
    let mut pdf_20 = uncompressed_options();
    pdf_20.standards.push(PdfStandard::Pdf20);
    assert!(render(&document, &pdf_20).unwrap().starts_with(b"%PDF-2.0"));

    let mut pdf_a = uncompressed_options();
    pdf_a.standards.push(PdfStandard::PdfA1b);
    assert!(matches!(
      render(&document, &pdf_a),
      Err(PdfError::DirectWriterUnsupported {
        feature: "PDF/A profiles outside the implemented PDF/A-3 family"
      })
    ));
  }

  #[test]
  fn direct_writer_pdf_a3a_closes_the_output_intent_and_metadata_chain() {
    let document = blank_document(&[(612.0, 792.0)]);
    let creation_date = crate::PdfDateTime {
      year: 2026,
      month: Some(8),
      day: Some(18),
      hour: Some(12),
      minute: Some(0),
      second: Some(0),
      utc_offset_hour: Some(8),
      utc_offset_minute: Some(0),
    };
    let mut options = uncompressed_options();
    options.standards.push(PdfStandard::PdfA3a);
    options.default_document_language = Some("en-US".to_string());
    options.metadata.creation_date = Some(creation_date);
    options.metadata.creator = Some("ooxmlsdk-pdf".to_string());
    options.metadata.producer = Some("ooxmlsdk-pdf configured campaign".to_string());

    let bytes = render(&document, &options).unwrap();
    assert_eq!(&bytes[..16], b"%PDF-1.7\n%\x80\x80\x80\x80\n\n");
    let pdf = String::from_utf8_lossy(&bytes);

    assert!(pdf.contains("/OutputIntents["));
    assert!(pdf.contains("/Type/OutputIntent"));
    assert!(pdf.contains("/S/GTS_PDFA1"));
    assert!(pdf.contains("/DestOutputProfile"));
    assert!(pdf.contains("/OutputConditionIdentifier(sRGB)"));
    assert!(pdf.contains("/N 3"));
    assert!(pdf.contains("/Range[0 1 0 1 0 1]"));
    assert!(pdf.contains("/Filter/FlateDecode"));
    assert!(pdf.contains("<pdfaid:part>3</pdfaid:part>"));
    assert!(pdf.contains("<pdfaid:conformance>A</pdfaid:conformance>"));
    assert!(pdf.contains("pdfaExtension:schemas"));
    assert!(pdf.contains("<xmpMM:History>"));
    assert!(pdf.contains("<stEvt:action>saved</stEvt:action>"));
    assert!(pdf.contains("<stEvt:action>converted</stEvt:action>"));
    assert!(!pdf.contains("<pdfuaid:part>"));
    assert!(pdf.contains("/MarkInfo<</Marked true>>"));
    assert!(pdf.contains("/Tabs/S"));
  }

  #[test]
  fn direct_writer_pdf_a3_associates_each_dated_embedded_file() {
    let document = blank_document(&[(612.0, 792.0)]);
    let creation_date = crate::PdfDateTime {
      year: 2026,
      month: Some(8),
      day: Some(18),
      hour: Some(12),
      minute: Some(0),
      second: Some(0),
      utc_offset_hour: Some(8),
      utc_offset_minute: Some(0),
    };
    let mut options = uncompressed_options();
    options.standards.push(PdfStandard::PdfA3a);
    options.default_document_language = Some("en-US".to_string());
    options.metadata.creation_date = Some(creation_date);
    let mut embedded = attachment(
      "source.txt",
      crate::PdfAttachmentAssociation::Source,
      b"source",
      Some(false),
    );
    embedded.modification_date = Some(creation_date);
    options.attachments.push(embedded);

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("/EmbeddedFiles"));
    assert!(pdf.contains("/AFRelationship/Source"));
    assert!(pdf.contains("/AF["));

    options.attachments[0].modification_date = None;
    assert!(matches!(
      render(&document, &options),
      Err(PdfError::Options(message)) if message.contains("requires a modification date")
    ));
  }

  #[test]
  fn direct_writer_pdf_ua_adds_identity_navigation_and_accessibility_keys() {
    let mut document = blank_document(&[(612.0, 792.0)]);
    document.outline_entries.clear();
    let mut options = uncompressed_options();
    options.standards.push(PdfStandard::PdfUa1);
    options.default_document_language = Some("en-US".to_string());
    options.source_file_name = Some("fallback.docx".to_string());

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("<pdfuaid:part>1</pdfuaid:part>"));
    assert!(pdf.contains("/Lang(en-US)"));
    assert!(pdf.contains("/MarkInfo<</Marked true/Suspects false>>"));
    assert!(pdf.contains("/ViewerPreferences<</DisplayDocTitle true>>"));
    assert!(pdf.contains("/Tabs/S"));
    assert!(pdf.contains("/Outlines"));
    assert!(pdf.contains("/Title(fallback.docx)"));
    assert!(pdf.contains("<dc:title>"));
    assert!(pdf.contains("fallback.docx"));

    let mut embedded = attachment(
      "source.txt",
      crate::PdfAttachmentAssociation::Source,
      b"source",
      Some(false),
    );
    embedded.modification_date = None;
    options.attachments.push(embedded);
    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("/EmbeddedFiles"));
    assert!(!pdf.contains("/ModDate"));

    options.default_document_language = None;
    options.ui_language = None;
    assert!(matches!(
      render(&document, &options),
      Err(PdfError::Options(message)) if message.contains("requires a non-empty document or UI language")
    ));
  }

  #[test]
  fn direct_writer_combined_pdf_a3a_pdf_ua_describes_the_pdf_ua_extension_schema() {
    let document = blank_document(&[(612.0, 792.0)]);
    let mut options = uncompressed_options();
    options.standards = vec![PdfStandard::PdfA3a, PdfStandard::PdfUa1];
    options.default_document_language = Some("en-US".to_string());
    options.metadata.title = Some("Combined conformance".to_string());
    options.metadata.creation_date = Some(crate::PdfDateTime {
      year: 2026,
      month: Some(8),
      day: Some(18),
      hour: Some(12),
      minute: Some(0),
      second: Some(0),
      utc_offset_hour: Some(8),
      utc_offset_minute: Some(0),
    });

    let bytes = render(&document, &options).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("<pdfaid:part>3</pdfaid:part>"));
    assert!(pdf.contains("<pdfuaid:part>1</pdfuaid:part>"));
    assert!(pdf.contains("Part Number of ISO 14289 (PDF/UA)"));
    assert!(pdf.contains("http://www.aiim.org/pdfua/ns/id/"));
    assert!(pdf.contains("<pdfaSchema:prefix>pdfuaid</pdfaSchema:prefix>"));
    assert!(pdf.contains("http://www.aiim.org/pdfua/ns/id/"));
    assert!(pdf.contains("/OutputIntents["));
    assert!(pdf.contains("/Suspects false"));
  }

  #[test]
  fn direct_writer_uses_the_materialized_display_item_as_the_only_page_background_owner() {
    let mut document = blank_document(&[(612.0, 792.0)]);
    let background = color(255, 0, 255, 255);
    document.pages[0].background = Some(common::Fill::Solid(background));
    document.pages[0].setup.background = Some(background);
    document.pages[0]
      .items
      .push(common::DisplayItem::Rect(common::RectItem {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(0.0),
            y: Pt(0.0),
          },
          size: Size {
            width: Pt(612.0),
            height: Pt(792.0),
          },
        },
        fill: common::Fill::Solid(background),
        stroke: None,
      }));

    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert_eq!(pdf.matches("1 0 1 rg").count(), 1);
    assert_eq!(pdf.matches("0 0 612 792 re").count(), 1);

    document.pages[0].items.clear();
    let bytes = render(&document, &uncompressed_options()).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(!pdf.contains("1 0 1 rg"));
  }

  #[test]
  fn direct_writer_keeps_tiling_patterns_across_raw_and_prepared_paint_paths() {
    let pattern = common::PatternFill::drawingml(
      emfsdk::emfplus::EmfPlusHatchStyle::LightHorizontal,
      color(153, 255, 102, 255),
      color(255, 255, 255, 255),
    );
    let pattern_rect = common::DisplayItem::Rect(common::RectItem {
      bounds: common::Rect {
        origin: common::Point {
          x: Pt(100.0),
          y: Pt(100.0),
        },
        size: Size {
          width: Pt(120.0),
          height: Pt(60.0),
        },
      },
      fill: common::Fill::Pattern(pattern),
      stroke: None,
    });

    let mut raw_document = blank_document(&[(612.0, 792.0)]);
    let line = common::DisplayItem::Path(common::PathItem {
      bounds: common::Rect {
        origin: common::Point {
          x: Pt(0.),
          y: Pt(24.),
        },
        size: Size {
          width: Pt(120.),
          height: Pt(0.),
        },
      },
      points: vec![
        common::Point {
          x: Pt(0.),
          y: Pt(24.),
        },
        common::Point {
          x: Pt(120.),
          y: Pt(24.),
        },
      ],
      commands: vec![],
      closed: false,
      fill: common::Fill::None,
      stroke: Some(common::Stroke {
        width: Pt(0.75),
        pattern: Some(pattern),
        ..Default::default()
      }),
    });
    raw_document.pages[0].items.push(pattern_rect.clone());
    raw_document.pages[0].items.push(line.clone());
    let raw_pdf = render(&raw_document, &uncompressed_options()).unwrap();

    let mut prepared_document = blank_document(&[(612.0, 792.0)]);
    prepared_document.pages[0].items.push(pattern_rect);
    prepared_document.pages[0].items.push(line);
    prepared_document.pages[0]
      .items
      .push(common::DisplayItem::LinkArea(common::LinkArea {
        bounds: common::Rect {
          origin: common::Point {
            x: Pt(1.0),
            y: Pt(1.0),
          },
          size: Size {
            width: Pt(1.0),
            height: Pt(1.0),
          },
        },
        target: "https://example.test/".into(),
      }));
    let prepared_pdf = render(&prepared_document, &uncompressed_options()).unwrap();

    for bytes in [&raw_pdf, &prepared_pdf] {
      let source = String::from_utf8_lossy(bytes);
      assert!(source.contains("/PatternType 1"), "{source}");
      assert!(source.contains("/PaintType 1"), "{source}");
      assert!(source.contains("/TilingType 2"), "{source}");
      assert!(source.contains("/BBox[0 0 16 16]"), "{source}");
      assert!(
        source.contains("/Matrix[0.375 0 0 0.375 96 696]"),
        "{source}"
      );
      assert!(source.contains("/Pattern<</TP0"), "{source}");
      assert!(source.contains("/Pattern cs/TP0 scn"), "{source}");
      assert!(source.contains("/XObject<</Im0"), "{source}");
      assert!(!source.contains("/Interpolate true"), "{source}");
      assert!(
        source.contains("/Matrix[0.375 0 0 0.375 0 768]"),
        "{source}"
      );
      assert!(source.contains("/Pattern cs/TP1 scn"), "{source}");
    }
  }

  #[test]
  fn direct_writer_texture_preserves_period_phase_and_shared_image() {
    let texture = common::TextureFill {
      transform: Default::default(),
      alt_text: None,
      bytes: opaque_test_png().into(),
      content_type: Some("image/png".into()),
      tile_size: Size {
        width: Pt(12.0),
        height: Pt(18.0),
      },
      raster_sample_size: None,
      origin: common::Point {
        x: Pt(3.0),
        y: Pt(5.0),
      },
      blip_compression_state: common::BlipCompressionState::NotApplicable,
    };
    let mut document = blank_document(&[(120.0, 192.0), (120.0, 288.0)]);
    for page in &mut document.pages {
      page.items.push(common::DisplayItem::Rect(common::RectItem {
        bounds: common::Rect {
          origin: common::Point::default(),
          size: page.setup.size,
        },
        fill: common::Fill::Texture(Box::new(texture.clone())),
        stroke: None,
      }));
    }
    let bytes = render(&document, &uncompressed_options()).unwrap();
    let source = String::from_utf8_lossy(&bytes);
    assert_eq!(source.matches("/Subtype/Image").count(), 1);
    assert_eq!(source.matches("/PatternType 1").count(), 2);
    assert!(source.contains("/BBox[0 0 2 2]"));
    assert!(source.contains("/Matrix[6 0 0 9 3 187]"));
    assert!(source.contains("/Matrix[6 0 0 9 3 283]"));
    assert!(source.contains("/Pattern cs/TP0 scn"));
    assert!(source.contains("/Pattern cs/TP1 scn"));

    let mut rotated = texture;
    rotated.transform = common::Transform {
      m11: 0.0,
      m12: 1.0,
      m21: -1.0,
      m22: 0.0,
      dx: Pt(100.0),
      dy: Pt(0.0),
    };
    rotated.alt_text = Some("Textured triangle".into());
    let point = |x, y| common::Point { x: Pt(x), y: Pt(y) };
    document.pages[0]
      .items
      .push(common::DisplayItem::Path(common::PathItem {
        bounds: common::Rect {
          origin: point(20.0, 20.0),
          size: Size {
            width: Pt(68.0),
            height: Pt(60.0),
          },
        },
        points: vec![point(20.0, 20.0), point(88.0, 50.0), point(20.0, 80.0)],
        closed: true,
        fill: common::Fill::Texture(Box::new(rotated)),
        ..Default::default()
      }));
    let mut options = uncompressed_options();
    options.general.tagged_pdf = true;
    let bytes = render(&document, &options).unwrap();
    let source = String::from_utf8_lossy(&bytes);
    assert_eq!(source.matches("/Subtype/Image").count(), 1);
    assert_eq!(source.matches("/PatternType 1").count(), 3);
    assert!(source.contains("/Matrix[0 -6 9 0 95 189]"));
    assert_eq!(source.matches("/S/Figure").count(), 1);
  }
}
