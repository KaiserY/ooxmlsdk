use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use icu_properties::{CodePointMapData, props::GeneralCategory};
use rustc_hash::FxHashMap as HashMap;
use skrifa::{
  FontRef as SkrifaFontRef, MetadataProvider, instance::Size as SkrifaSize,
  raw::TableProvider as SkrifaTableProvider, string::StringId as SkrifaStringId,
};
use smallvec::SmallVec;

use super::page::pdf_page_dimension;
use crate::options::{PdfDocumentKind, PdfOptions};
use crate::{
  PdfConversionDiagnostics, PdfFontAudit, PdfFontAuditIssue, PdfFontAuditIssueKind,
  PdfFontFaceDiagnostics, PdfGlyphBoundsDiagnostics, PdfGlyphDiagnostics, PdfGlyphRunDiagnostics,
  PdfPageDiagnostics, PdfTextPortionDiagnostics, PdfTextPortionKind, PdfTextRunDiagnostics,
};
use ooxmlsdk_layout::fonts::{FontFaceData, FontStyleRef};
use ooxmlsdk_layout::text_metrics::{TextMetrics, TextVerticalMetrics};
use ooxmlsdk_layout::{common, units};

#[path = "paint_embedded_fonts.rs"]
mod embedded_fonts;
#[path = "paint_metafile.rs"]
mod recording;
#[path = "paint_stroke_font.rs"]
mod stroke_font;
#[path = "paint_word_advances.rs"]
mod word_advances;
#[path = "paint_word_baselines.rs"]
mod word_baselines;
#[path = "paint_word_emphasis.rs"]
mod word_emphasis;

type PaintTextPortionRanges = SmallVec<[(PaintTextPortionKind, Range<usize>); 2]>;
pub(super) type PaintGlyphFontRuns = SmallVec<[PaintGlyphFontRun; 2]>;

pub(super) fn prepare_for_direct<'doc>(
  document: &'doc common::LayoutDocument<'static>,
  options: &PdfOptions,
) -> PaintDocument<'doc> {
  let mut text_metrics = TextMetrics::new();
  PaintDocument::from_layout(document, &mut text_metrics, options)
}

#[derive(Clone, Debug)]
pub(super) struct PaintDocument<'doc> {
  pub(super) pages: Vec<PaintPage<'doc>>,
}

#[derive(Clone, Debug)]
pub(super) struct PaintPage<'doc> {
  pub(super) width_pt: f32,
  pub(super) height_pt: f32,
  pub(super) items: Vec<PaintItem<'doc>>,
}

#[derive(Clone, Debug)]
enum PageItem<'doc> {
  Text(Box<TextItem<'doc>>),
  Image(ImageItem<'doc>),
  Group {
    recording: Option<super::metafile::Recording>,
    mask: Option<ImageItem<'doc>>,
    clip: Option<common::GroupClip>,
    transform: Option<common::Transform>,
    blend_mode: common::BlendMode,
    opacity: f32,
    flatten_identity: bool,
    inherit_text_line_owner: bool,
    items: Vec<PageItem<'doc>>,
  },
  LinkArea(LinkAreaItem<'doc>),
  Rect(RectItem<'doc>),
  Line(LineItem),
  Polyline(PolylineItem<'doc>),
}

#[derive(Clone, Debug)]
pub(super) struct TextItem<'doc> {
  pub(super) x_pt: f32,
  pub(super) y_pt: f32,
  pub(super) line_height_pt: f32,
  origin_is_baseline: bool,
  pub(super) wordprocessing_line_metrics: Option<common::WordprocessingLineMetrics>,
  line_metrics_participant: bool,
  pub(super) paint_clip: Option<PaintClipRect>,
  page_culling_bounds: Option<PaintClipRect>,
  pub(super) text: Cow<'doc, str>,
  pub(super) style: TextStyle<'doc>,
  pub(super) rotation_center_pt: Option<(f32, f32)>,
  pub(super) hyperlink_url: Option<Cow<'doc, str>>,
  // Dynamic fields are uncommon, while this item is stored in a mixed page
  // enum for every text run. Keep the cold payload indirect so ordinary text
  // does not inflate every non-text enum variant or require boxing the hot
  // TextItem itself.
  pub(super) dynamic_field: Option<Box<common::DynamicField<'doc>>>,
  pub(super) form_widget_id: Option<u32>,
  paragraph_bidi: bool,
  word_spacing_pt: f32,
  preserve_text_portion: bool,
  pub(super) decoration_span_start_x_pt: Option<f32>,
  pub(super) pdf_text_segmentation: common::PdfTextSegmentation,
  source_path: Option<&'doc [usize]>,
  semantic_target_width_pt: Option<f32>,
}

#[derive(Clone, Debug)]
pub(super) struct MetafileDrawingLayer {
  pub(super) fractional_clip: bool,
  pub(super) form: Option<super::metafile::DrawingForm>,
  pub(super) drawing: emfsdk_render::MetafileVectorDrawing,
  // In Excel the enclosing Form owns the transform. The bitmap sampling
  // decision still uses the full worksheet picture before page clipping.
  pub(super) display_size_pt: Option<(f32, f32)>,
}

impl MetafileDrawingLayer {
  pub(super) fn control(&self) -> Option<super::metafile::WmfVectorForm> {
    match &self.form {
      Some(super::metafile::DrawingForm::WmfControl(form)) => Some(*form),
      _ => None,
    }
  }
  pub(super) fn word_pattern(&self) -> Option<super::metafile::WordPatternForm> {
    match &self.form {
      Some(super::metafile::DrawingForm::Group(super::metafile::Recording::WordPattern(form))) => {
        Some(*form)
      }
      _ => None,
    }
  }
}

#[derive(Clone, Debug)]
pub(super) enum FontBitmap {
  Page(super::image::PreparedRasterImage),
  Emf {
    bitmap: super::image::PreparedRasterImage,
    form_height_pt: f32,
    upward: bool,
    clip: Option<[f32; 4]>,
  },
}

#[derive(Clone, Debug)]
pub(super) struct ImageItem<'doc> {
  /// A font raster is already realized at Word's glyph device resolution;
  /// source-picture JPEG selection and downsampling do not apply to it.
  pub(super) font_bitmap: Option<FontBitmap>,
  pub(super) x_pt: f32,
  pub(super) y_pt: f32,
  pub(super) width_pt: f32,
  pub(super) height_pt: f32,
  pub(super) crop: ImageCrop,
  pub(super) clip_path: &'doc [common::PathCommand],
  pub(super) rotation_deg: f32,
  pub(super) flip_horizontal: bool,
  pub(super) flip_vertical: bool,
  pub(super) data: Cow<'doc, [u8]>,
  pub(super) content_type: Option<Cow<'doc, str>>,
  pub(super) blip_compression_state: common::BlipCompressionState,
  pub(super) metafile_monochrome_dib_palette_override: Option<[[u8; 3]; 2]>,
  pub(super) metafile_background_color: Option<[u8; 3]>,
  pub(super) metafile_external_header: Option<ooxmlsdk_layout::render::emf_wmf::WmfExternalHeader>,
  pub(super) metafile_fixed_output_profile: common::MetafileFixedOutputProfile,
  pub(super) alt_text: Option<Cow<'doc, str>>,
  pub(super) hyperlink_url: Option<Cow<'doc, str>>,
  pub(super) semantic_metafile_text: bool,
  pub(super) metafile_semantic_text_includes_raster_backdrop: bool,
  pub(super) signature_line: Option<common::SignatureLineProperties<'doc>>,
  pub(super) metafile_native_size: bool,
  pub(super) metafile_drawing: Option<Box<MetafileDrawingLayer>>,
}

pub(super) type ImageCrop = common::ImageCrop;

impl ImageItem<'_> {
  fn from_font_bitmap(bitmap: FontBitmap, [x_pt, y_pt, width_pt, height_pt]: [f32; 4]) -> Self {
    Self {
      font_bitmap: Some(bitmap),
      x_pt,
      y_pt,
      width_pt,
      height_pt,
      crop: ImageCrop::default(),
      clip_path: &[],
      rotation_deg: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      data: Cow::Borrowed(&[]),
      content_type: None,
      blip_compression_state: common::BlipCompressionState::NotApplicable,
      metafile_monochrome_dib_palette_override: None,
      metafile_background_color: None,
      metafile_external_header: None,
      metafile_fixed_output_profile: common::MetafileFixedOutputProfile::default(),
      alt_text: None,
      hyperlink_url: None,
      semantic_metafile_text: false,
      metafile_semantic_text_includes_raster_backdrop: false,
      signature_line: None,
      metafile_native_size: false,
      metafile_drawing: None,
    }
  }

  pub(super) fn is_missing_doc_picture(&self) -> bool {
    self.content_type.as_deref() == Some(common::MISSING_DOC_PICTURE_CONTENT_TYPE)
  }

  /// The placement insets left after extracting the bitmap's source pixels.
  pub(super) fn materialized_crop_outsets(&self, options: &crate::PdfOptions) -> Option<ImageCrop> {
    if matches!(
      self.content_type.as_deref(),
      Some(
        common::POWERPOINT_CROPPED_JPEG_CONTENT_TYPE | common::POWERPOINT_CROPPED_PNG_CONTENT_TYPE
      )
    ) {
      return Some(ImageCrop::default());
    }
    let crop = self.crop;
    let insets = [crop.left, crop.top, crop.right, crop.bottom];
    let word_jpeg = self.content_type.as_deref() == Some(common::WORD_CROPPED_JPEG_CONTENT_TYPE);
    if (!word_jpeg && options.office_fixed_output_kind() != Some(crate::PdfDocumentKind::Xlsx))
      || !insets.into_iter().all(f32::is_finite)
      || !insets.into_iter().any(|inset| inset > 0.0)
    {
      return None;
    }
    let cropped_width = 1.0 - crop.left.max(0.0) - crop.right.max(0.0);
    let cropped_height = 1.0 - crop.top.max(0.0) - crop.bottom.max(0.0);
    if cropped_width <= 0.0 || cropped_height <= 0.0 {
      return None;
    }

    match super::image::raster_format(&self.data, self.content_type.as_deref()) {
      Some(format)
        if (format == image::ImageFormat::Png
          || word_jpeg && format == image::ImageFormat::Jpeg)
          && super::image::source_crop_has_pixels(&self.data, format, crop) =>
      {
        // Signed outsets now measure against the retained source window.
        Some(ImageCrop {
          left: crop.left.min(0.0) / cropped_width,
          top: crop.top.min(0.0) / cropped_height,
          right: crop.right.min(0.0) / cropped_width,
          bottom: crop.bottom.min(0.0) / cropped_height,
        })
      }
      Some(image::ImageFormat::Jpeg)
        if !word_jpeg
          && options.optimize_for == crate::PdfOptimizeFor::Print
          && insets.into_iter().all(|inset| inset >= 0.0) =>
      {
        Some(ImageCrop::default())
      }
      _ => None,
    }
  }
}

#[derive(Clone, Debug)]
pub(super) struct LinkAreaItem<'doc> {
  pub(super) x_pt: f32,
  pub(super) y_pt: f32,
  pub(super) width_pt: f32,
  pub(super) height_pt: f32,
  pub(super) hyperlink_url: Cow<'doc, str>,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum RectFill<'doc> {
  MetafileBrush(RgbColor),
  Solid { color: RgbColor, opacity: f32 },
  Gradient(&'doc common::GradientFill<'static>),
  Pattern(&'doc common::PatternFill),
  Texture(&'doc common::TextureFill),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RectItem<'doc> {
  pub(super) x_pt: f32,
  pub(super) y_pt: f32,
  pub(super) width_pt: f32,
  pub(super) height_pt: f32,
  pub(super) fill: Option<RectFill<'doc>>,
  pub(super) stroke: Option<BorderStyle>,
  pub(super) stroke_opacity: f32,
}

#[derive(Clone, Debug)]
pub(super) struct LineItem {
  pub(super) x1_pt: f32,
  pub(super) y1_pt: f32,
  pub(super) x2_pt: f32,
  pub(super) y2_pt: f32,
  pub(super) width_pt: f32,
  pub(super) color: RgbColor,
  pub(super) opacity: f32,
  pub(super) dash: Option<Vec<f32>>,
  pub(super) dash_offset: f32,
  pub(super) line_cap: PaintLineCap,
  pub(super) kind: LineItemKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PaintLineCap {
  Butt,
  Round,
  Square,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LineItemKind {
  Stroke,
  FilledRect,
}

#[derive(Clone, Debug)]
pub(super) struct PolylineItem<'doc> {
  pub(super) x_pt: f32,
  pub(super) y_pt: f32,
  pub(super) width_pt: f32,
  pub(super) height_pt: f32,
  pub(super) points: &'doc [common::Point],
  pub(super) commands: &'doc [common::PathCommand],
  pub(super) closed: bool,
  pub(super) fill: &'doc common::Fill<'static>,
  pub(super) stroke: Option<&'doc common::Stroke<'static>>,
  pub(super) separate_fill_and_stroke: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct BorderStyle {
  pub(super) width_pt: f32,
  pub(super) color: RgbColor,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct RgbColor {
  pub(super) r: u8,
  pub(super) g: u8,
  pub(super) b: u8,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum MetafileFont {
  #[default]
  Outline,
  StockSystem,
  UnpairedSurrogate,
  MsSansSerif,
  BitmapSymbol,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct TextStyle<'doc> {
  embedded_fonts: Option<Arc<ooxmlsdk_layout::fonts::EmbeddedFontSet>>,
  font_family: Option<Cow<'doc, str>>,
  pub(super) legacy_excel_header_font_name: Option<&'static str>,
  pub(super) spreadsheet_semibold: bool,
  high_ansi_font_family: Option<Cow<'doc, str>>,
  fallback_font_family: Option<Cow<'doc, str>>,
  high_ansi_fallback_font_family: Option<Cow<'doc, str>>,
  east_asia_fallback_font_family: Option<Cow<'doc, str>>,
  complex_fallback_font_family: Option<Cow<'doc, str>>,
  font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  high_ansi_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  east_asia_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  complex_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  east_asia_font_family: Option<Cow<'doc, str>>,
  drawingml_japanese_font_family: Option<Cow<'doc, str>>,
  complex_font_family: Option<Cow<'doc, str>>,
  symbol_font_family: Option<Cow<'doc, str>>,
  pub(super) explicit_symbol_character: bool,
  drawingml_character_bullet: bool,
  font_size_pt: f32,
  complex_font_size_pt: Option<f32>,
  pub(super) layout_font_sizes: Option<common::LayoutFontSizes>,
  complex_script: Option<bool>,
  right_to_left: Option<bool>,
  resolved_bidi_level: Option<u8>,
  wordprocessing_simple_latin_glyphs: Option<bool>,
  wordprocessing_nominal_control_metrics: bool,
  kerning_minimum_size_pt: Option<f32>,
  ligatures: Option<common::OpenTypeLigatures>,
  open_type_features: common::OpenTypeFeatureSettings,
  pub(super) horizontal_scale: Option<f32>,
  pub(super) wordprocessing_font_width_percent: Option<u16>,
  wordprocessing_legacy_font_measurement: Option<bool>,
  pub(super) wordprocessing_tab_leader: Option<common::wordprocessing_device::TabLeader>,
  semantic_character_advances_pt: Option<Arc<[f32]>>,
  // A generated metafile can stretch character origins independently of its
  // vertical LOGFONT realization; this does not stretch the glyph outlines.
  metafile_advance_scale: Option<f32>,
  pub(super) office_text_array: bool,
  pub(super) powerpoint_device_baseline: bool,
  pub(super) word_chart_text: bool,
  shaping_context: Option<Arc<common::TextShapingContext>>,
  kashida_expansions: Option<Arc<[common::KashidaExpansion]>>,
  wordprocessing_kashida: Option<Arc<common::WordprocessingKashida>>,
  character_spacing_pt: f32,
  baseline_shift_pt: f32,
  automatic_escapement_font_size_pt: Option<f32>,
  automatic_escapement_complex_font_size_pt: Option<f32>,
  automatic_escapement_baseline_normalized: bool,
  line_vertical_alignment: common::LineVerticalAlignment,
  use_windows_font_metrics: bool,
  wordprocessingml_font_slots: bool,
  wordprocessingml_complex_numbering: bool,
  wordprocessingml_no_break_hyphen: bool,
  wordprocessingml_literal_soft_hyphen: bool,
  wordprocessingml_bitmap_revisions: Option<Arc<[Option<u32>; 3]>>,
  powerpoint_font_mode: common::PowerPointFontMode,
  powerpoint_arabic_digits: bool,
  spreadsheet_kana_glyph_fallback: bool,
  spreadsheet_chart_east_asia_glyph_fallback: bool,
  pub(super) spreadsheet_emoji_selector_glyphs: bool,
  pub(super) spreadsheet_literal_soft_hyphen: bool,
  simsun_han_glyph_fallback: bool,
  wordprocessingml_han_fallback: bool,
  wordprocessingml_symbol_fallback: bool,
  wordprocessingml_cjk_line_metrics: bool,
  wordprocessing_emphasis: Option<common::WordprocessingEmphasis>,
  wordprocessingml_font_hint: Option<ooxmlsdk_fonts::WordprocessingFontTypeHint>,
  wordprocessingml_resolved_font_slot: Option<ooxmlsdk_fonts::WordprocessingFontSlot>,
  wordprocessingml_east_asia_language_is_chinese: bool,
  wordprocessingml_bidi_language_is_hebrew: bool,
  wordprocessingml_bidi_language: Option<Arc<str>>,
  font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  high_ansi_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  wordprocessingml_east_asia_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  complex_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  high_ansi_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  east_asia_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  complex_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  cjk_punctuation_compression_ratio: f32,
  cjk_bracket_compression_ratio: f32,
  cjk_quotation_compression_ratio: f32,
  wordprocessing_terminal_punctuation: Option<(usize, f32)>,
  wordprocessing_paired_punctuation_em: f32,
  pub(super) wordprocessing_upright_run_offset_pt: f32,
  wordprocessing_justification_expansion_pt: Option<Arc<[f32]>>,
  wordprocessingml_punctuation_language: common::WordprocessingTextLanguage,
  wordprocessingml_legacy_punctuation_spacing: bool,
  wordprocessingml_punctuation_spacing: bool,
  wordprocessingml_bracket_spacing: bool,
  wordprocessingml_vertical_punctuation: bool,
  wordprocessingml_balance_single_byte_double_byte_width: bool,
  wordprocessingml_balanced_space_portion: bool,
  wordprocessingml_balance_with_run_average: bool,
  wordprocessingml_balance_reference_font_family: Option<&'doc str>,
  pub(super) pdf_glyph_outlines: bool,
  pub(super) gdiplus_label: bool,
  pub(super) pdf_glyph_outline_options: Option<common::PdfGlyphOutlineOptions>,
  pub(super) bold: bool,
  pub(super) italic: bool,
  complex_bold: Option<bool>,
  complex_italic: Option<bool>,
  pub(super) underline: bool,
  pub(super) strikethrough: bool,
  pub(super) uppercase: bool,
  pub(super) small_caps: bool,
  pub(super) small_caps_size_pt: Option<f32>,
  pub(super) hidden: bool,
  pub(super) semantic_only: bool,
  pub(super) bitmap_semantic_text: bool,
  pub(super) pdf_painted_artifact: bool,
  /// The text origin is already the metafile playback baseline rather than a
  /// document-layout line-box origin.
  pub(super) metafile_reference_baseline: bool,
  /// A text-only recording still needs its own form and device grid.
  pub(super) emf_text: Option<super::metafile::EmfTextFrame>,
  pub(super) metafile_font: MetafileFont,
  pub(super) rotation_deg: f32,
  pub(super) color: RgbColor,
  pub(super) opacity: f32,
  pub(super) outline_color: Option<RgbColor>,
  pub(super) outline_opacity: f32,
  pub(super) outline_width_pt: f32,
  pub(super) highlight: Option<RgbColor>,
  pub(super) wordprocessing_highlight_limit_pt: Option<f32>,
  pub(super) wordprocessing_highlight_inset_pt: f32,
  decoration_end: Option<common::TextDecorationEnd>,
  underline_color: Option<RgbColor>,
  pub(super) drawingml_underline: Option<common::DrawingmlUnderline>,
}

impl FontStyleRef for TextStyle<'_> {
  fn wordprocessingml_bidi_language(&self) -> Option<&str> {
    self.wordprocessingml_bidi_language.as_deref()
  }
  fn embedded_fonts(&self) -> Option<&Arc<ooxmlsdk_layout::fonts::EmbeddedFontSet>> {
    self.embedded_fonts.as_ref()
  }
  fn font_family(&self) -> Option<&str> {
    self.font_family.as_deref()
  }

  fn symbol_font_family(&self) -> Option<&str> {
    self.symbol_font_family.as_deref()
  }

  fn high_ansi_font_family(&self) -> Option<&str> {
    self
      .high_ansi_font_family
      .as_deref()
      .or_else(|| self.font_family())
  }

  fn fallback_font_family(&self) -> Option<&str> {
    self.fallback_font_family.as_deref()
  }

  fn high_ansi_fallback_font_family(&self) -> Option<&str> {
    self.high_ansi_fallback_font_family.as_deref()
  }

  fn east_asia_fallback_font_family(&self) -> Option<&str> {
    self.east_asia_fallback_font_family.as_deref()
  }

  fn complex_fallback_font_family(&self) -> Option<&str> {
    self.complex_fallback_font_family.as_deref()
  }

  fn font_family_class(&self) -> Option<ooxmlsdk_fonts::FontFamilyClass> {
    self.font_family_class
  }

  fn high_ansi_font_family_class(&self) -> Option<ooxmlsdk_fonts::FontFamilyClass> {
    self.high_ansi_font_family_class
  }

  fn east_asia_font_family_class(&self) -> Option<ooxmlsdk_fonts::FontFamilyClass> {
    self.east_asia_font_family_class
  }

  fn complex_font_family_class(&self) -> Option<ooxmlsdk_fonts::FontFamilyClass> {
    self.complex_font_family_class
  }

  fn east_asia_font_family(&self) -> Option<&str> {
    self
      .east_asia_font_family
      .as_deref()
      .or_else(|| self.font_family())
  }

  fn drawingml_japanese_font_family(&self) -> Option<&str> {
    self.drawingml_japanese_font_family.as_deref()
  }

  fn complex_font_family(&self) -> Option<&str> {
    self
      .configured_complex_font_family()
      .or_else(|| self.font_family())
  }

  fn configured_complex_font_family(&self) -> Option<&str> {
    self.complex_font_family.as_deref()
  }

  fn font_size_pt(&self) -> f32 {
    self.font_size_pt
  }

  fn complex_font_size_pt(&self) -> Option<f32> {
    self.complex_font_size_pt
  }

  fn complex_script_override(&self) -> Option<bool> {
    if self.complex_script == Some(true) || self.right_to_left == Some(true) {
      Some(true)
    } else {
      None
    }
  }

  fn complex_script_property(&self) -> Option<bool> {
    self.complex_script
  }

  fn right_to_left(&self) -> bool {
    self.right_to_left == Some(true)
  }

  fn wordprocessing_nominal_control_metrics(&self) -> bool {
    self.wordprocessing_nominal_control_metrics
  }

  fn resolved_bidi_level(&self) -> Option<u8> {
    self.resolved_bidi_level
  }

  fn wordprocessing_simple_latin_glyphs(&self) -> Option<bool> {
    self.wordprocessing_simple_latin_glyphs
  }

  fn complex_bold(&self) -> Option<bool> {
    self.complex_bold
  }

  fn complex_italic(&self) -> Option<bool> {
    self.complex_italic
  }

  fn shaping_context(&self) -> Option<&common::TextShapingContext> {
    self.shaping_context.as_deref()
  }

  fn kashida_expansions(&self) -> &[common::KashidaExpansion] {
    self.kashida_expansions.as_deref().unwrap_or_default()
  }
  fn wordprocessing_kashida(&self) -> Option<&common::WordprocessingKashida> {
    self.wordprocessing_kashida.as_deref()
  }

  fn character_spacing_pt(&self) -> f32 {
    self.character_spacing_pt
  }

  fn baseline_shift_pt(&self) -> f32 {
    self.baseline_shift_pt
  }

  fn automatic_escapement_font_sizes_pt(&self) -> Option<(f32, Option<f32>)> {
    self
      .automatic_escapement_font_size_pt
      .map(|size| (size, self.automatic_escapement_complex_font_size_pt))
  }

  fn bold(&self) -> bool {
    self.bold
  }

  fn italic(&self) -> bool {
    self.italic
  }

  fn small_caps(&self) -> bool {
    self.small_caps
  }
  fn small_caps_size_pt(&self) -> Option<f32> {
    self.small_caps_size_pt
  }

  fn wordprocessingml_font_slots(&self) -> bool {
    self.wordprocessingml_font_slots
  }
  fn wordprocessingml_complex_numbering(&self) -> bool {
    self.wordprocessingml_complex_numbering
  }

  fn wordprocessingml_no_break_hyphen(&self) -> bool {
    self.wordprocessingml_no_break_hyphen
  }
  fn wordprocessingml_literal_soft_hyphen(&self) -> bool {
    self.wordprocessingml_literal_soft_hyphen
  }

  fn powerpoint_font_mode(&self) -> common::PowerPointFontMode {
    self.powerpoint_font_mode
  }

  fn powerpoint_arabic_digits(&self) -> bool {
    self.powerpoint_arabic_digits
  }

  fn spreadsheet_kana_glyph_fallback(&self) -> bool {
    self.spreadsheet_kana_glyph_fallback
  }
  fn spreadsheet_chart_east_asia_glyph_fallback(&self) -> bool {
    self.spreadsheet_chart_east_asia_glyph_fallback
  }
  fn spreadsheet_emoji_selector_glyphs(&self) -> bool {
    self.spreadsheet_emoji_selector_glyphs
  }
  fn spreadsheet_literal_soft_hyphen(&self) -> bool {
    self.spreadsheet_literal_soft_hyphen
  }

  fn simsun_han_glyph_fallback(&self) -> bool {
    self.simsun_han_glyph_fallback
  }

  fn wordprocessingml_han_fallback(&self) -> bool {
    self.wordprocessingml_han_fallback
  }
  fn wordprocessingml_symbol_fallback(&self) -> bool {
    self.wordprocessingml_symbol_fallback
  }
  fn metafile_gdi_cells(&self) -> bool {
    self.emf_text.as_ref().is_some_and(|text| {
      !matches!(
        text.encoding,
        super::metafile::EmfTextEncoding::Driver { .. }
      )
    })
  }

  fn wordprocessingml_cjk_line_metrics(&self) -> bool {
    self.wordprocessingml_cjk_line_metrics
  }
  fn wordprocessing_emphasis(&self) -> Option<common::WordprocessingEmphasis> {
    self.wordprocessing_emphasis
  }

  fn wordprocessingml_font_hint(&self) -> Option<ooxmlsdk_fonts::WordprocessingFontTypeHint> {
    self.wordprocessingml_font_hint
  }
  fn wordprocessingml_resolved_font_slot(&self) -> Option<ooxmlsdk_fonts::WordprocessingFontSlot> {
    self.wordprocessingml_resolved_font_slot
  }

  fn wordprocessingml_east_asia_language_is_chinese(&self) -> bool {
    self.wordprocessingml_east_asia_language_is_chinese
  }
  fn wordprocessingml_bidi_language_is_hebrew(&self) -> bool {
    self.wordprocessingml_bidi_language_is_hebrew
  }

  fn font_charset(&self) -> Option<ooxmlsdk_fonts::FontCharset> {
    self.font_charset
  }

  fn high_ansi_font_charset(&self) -> Option<ooxmlsdk_fonts::FontCharset> {
    self.high_ansi_font_charset.or(self.font_charset)
  }

  fn wordprocessingml_east_asia_font_charset(&self) -> Option<ooxmlsdk_fonts::FontCharset> {
    self.wordprocessingml_east_asia_font_charset
  }

  fn complex_font_charset(&self) -> Option<ooxmlsdk_fonts::FontCharset> {
    self.complex_font_charset
  }

  fn font_pitch(&self) -> Option<ooxmlsdk_fonts::FontPitch> {
    self.font_pitch
  }

  fn high_ansi_font_pitch(&self) -> Option<ooxmlsdk_fonts::FontPitch> {
    self.high_ansi_font_pitch.or(self.font_pitch)
  }

  fn east_asia_font_pitch(&self) -> Option<ooxmlsdk_fonts::FontPitch> {
    self.east_asia_font_pitch
  }

  fn complex_font_pitch(&self) -> Option<ooxmlsdk_fonts::FontPitch> {
    self.complex_font_pitch
  }

  fn wordprocessing_justification_expansion_pt(&self) -> &[f32] {
    self
      .wordprocessing_justification_expansion_pt
      .as_deref()
      .unwrap_or_default()
  }

  fn cjk_punctuation_compression_ratio(&self) -> f32 {
    self.cjk_punctuation_compression_ratio
  }
  fn cjk_bracket_compression_ratio(&self) -> f32 {
    self
      .cjk_bracket_compression_ratio
      .max(self.cjk_punctuation_compression_ratio)
  }
  fn cjk_quotation_compression_ratio(&self) -> f32 {
    self.cjk_quotation_compression_ratio
  }
  fn wordprocessing_terminal_punctuation(&self) -> Option<(usize, f32)> {
    self.wordprocessing_terminal_punctuation
  }
  fn wordprocessing_paired_punctuation_em(&self) -> f32 {
    self.wordprocessing_paired_punctuation_em
  }
  fn wordprocessingml_punctuation_language(&self) -> common::WordprocessingTextLanguage {
    self.wordprocessingml_punctuation_language
  }
  fn wordprocessingml_legacy_punctuation_spacing(&self) -> bool {
    self.wordprocessingml_legacy_punctuation_spacing
  }
  fn wordprocessingml_punctuation_spacing(&self) -> bool {
    self.wordprocessingml_punctuation_spacing
  }
  fn wordprocessingml_bracket_spacing(&self) -> bool {
    self.wordprocessingml_bracket_spacing || self.wordprocessingml_punctuation_spacing
  }
  fn wordprocessingml_vertical_punctuation(&self) -> bool {
    self.wordprocessingml_vertical_punctuation
  }

  fn wordprocessingml_balance_single_byte_double_byte_width(&self) -> bool {
    self.wordprocessingml_balance_single_byte_double_byte_width
  }

  fn wordprocessingml_balanced_space_portion(&self) -> bool {
    self.wordprocessingml_balanced_space_portion
  }

  fn wordprocessingml_balance_with_run_average(&self) -> bool {
    self.wordprocessingml_balance_with_run_average
  }

  fn wordprocessingml_balance_reference_font_family(&self) -> Option<&str> {
    self
      .wordprocessingml_balance_single_byte_double_byte_width
      .then_some(self.wordprocessingml_balance_reference_font_family)
      .flatten()
  }

  fn kerning_enabled(&self) -> bool {
    // Explicit GDI cells already include the producer's kerning. A
    // second pair adjustment would displace individual glyph origins.
    if self.emf_text.is_some() && self.semantic_character_advances_pt.is_some() {
      return false;
    }
    let font_size_pt = if self.complex_script_override() == Some(true) {
      self.complex_font_size_pt.unwrap_or(self.font_size_pt)
    } else {
      self.font_size_pt
    };
    self
      .kerning_minimum_size_pt
      .is_none_or(|minimum| font_size_pt + f32::EPSILON >= minimum)
  }

  fn ligatures(&self) -> Option<common::OpenTypeLigatures> {
    self.ligatures
  }

  fn open_type_features(&self) -> common::OpenTypeFeatureSettings {
    self.open_type_features
  }

  fn horizontal_scale(&self) -> f32 {
    self.horizontal_scale.unwrap_or(1.0)
  }
  fn wordprocessing_layout_font_sizes(&self) -> Option<common::LayoutFontSizes> {
    self.layout_font_sizes
  }

  fn wordprocessing_measurement_profile(&self) -> Option<(bool, u16)> {
    // An already realized paint em must not be quantized as an ideal font.
    // text_layout_glyphs restores the authored sizes and clears this marker.
    if self.layout_font_sizes.is_some() {
      return None;
    }
    self.wordprocessing_legacy_font_measurement.map(|legacy| {
      (
        legacy,
        self.wordprocessing_font_width_percent.unwrap_or(100),
      )
    })
  }
}

impl TextStyle<'_> {
  pub(super) fn spreadsheet_printer_cells(&self, text: &str) -> bool {
    self.office_text_array
      && !self.bold
      && !self.italic
      && self.rotation_deg == 0.0
      && matches!(self.font_family.as_deref(), Some("DengXian" | "等线"))
      && text
        .chars()
        .any(|c| c.is_ascii_control() || matches!(c, '\u{e000}'..='\u{f8ff}'))
  }

  pub(super) fn windows_vector_font(&self) -> Option<ooxmlsdk_fonts::WindowsVectorFont> {
    self.semantic_character_advances_pt.as_ref()?;
    ooxmlsdk_fonts::WindowsVectorFont::from_family(self.font_family.as_deref()?, self.font_charset)
  }

  pub(super) fn pdf_font_family(&self) -> Option<&str> {
    self.font_family.as_deref()
  }
}

impl PaintText<'_> {
  pub(super) fn tag_source_frame_index(&self) -> Option<usize> {
    self.source_frame_index
  }

  pub(super) fn tag_source_line_index(&self) -> Option<usize> {
    self.source_line_index
  }

  pub(super) fn tag_source_path(&self) -> Option<&[usize]> {
    self.item.source_path
  }

  /// Whether serializing this item emits page-stream paint or semantic text.
  ///
  /// Runs without visible paint can still carry curved WordArt search text,
  /// and decorations can paint independently of the glyphs.
  pub(super) fn emits_page_content(&self) -> bool {
    self.portions.iter().any(|portion| {
      portion.highlight.is_some()
        || portion.underline.is_some()
        || portion.strikethrough.is_some()
        || (!matches!(portion.kind, PaintTextPortionKind::Tab)
          && text_emits_glyphs(&self.item.style))
    })
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FollowFrameKind {
  Paragraph,
  Table,
  Notes,
}

#[derive(Clone, Copy, Debug, Default)]
struct DecorationRenderMetadata {
  suppress: bool,
  span_start_x_pt: Option<f32>,
}

#[derive(Clone, Debug)]
pub(super) enum PaintItem<'doc> {
  Text(Box<PaintText<'doc>>),
  Image(ImageItem<'doc>),
  Group {
    recording: Option<super::metafile::Recording>,
    mask: Option<ImageItem<'doc>>,
    clip: Option<common::GroupClip>,
    transform: Option<common::Transform>,
    blend_mode: common::BlendMode,
    opacity: f32,
    flatten_identity: bool,
    items: Vec<PaintItem<'doc>>,
  },
  LinkArea(LinkAreaItem<'doc>),
  Rect(RectItem<'doc>),
  Line(LineItem),
  Polyline(PolylineItem<'doc>),
}

#[derive(Clone, Debug)]
pub(super) struct PaintText<'doc> {
  pub(super) item: TextItem<'doc>,
  source_frame_index: Option<usize>,
  source_line_index: Option<usize>,
  pub(super) baseline_y: f32,
  width_pt: f32,
  pub(super) portions: Vec<PaintTextPortion>,
}

#[derive(Clone, Debug)]
pub(super) struct PaintTextPortion {
  pub(super) kind: PaintTextPortionKind,
  pub(super) text_range: std::ops::Range<usize>,
  pub(super) x_pt: f32,
  pub(super) baseline_y: f32,
  pub(super) width_pt: f32,
  pub(super) clip: Option<PaintClipRect>,
  pub(super) glyphs: Option<PaintGlyphFontRuns>,
  pub(super) highlight: Option<PaintRect>,
  pub(super) underline: Option<PaintStrokeLine>,
  pub(super) strikethrough: Option<PaintStrokeLine>,
  pub(super) link: Option<PaintLink>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PaintTextPortionKind {
  Text,
  Tab,
  Field,
  Link,
}

#[derive(Clone, Debug)]
struct PaintGlyphRun {
  width_pt: f32,
  font_runs: PaintGlyphFontRuns,
}

#[derive(Clone, Debug)]
pub(super) struct PaintGlyphFontRun {
  pub(super) font_face: FontFaceData,
  pub(super) font_size_pt: f32,
  pub(super) x_offset_pt: f32,
  pub(super) glyphs: Vec<PaintGlyph>,
}

#[derive(Clone, Debug)]
pub(super) struct PaintGlyph {
  // Keep the shaping bounds beside the exact normalized values consumed by
  // the serializer instead of reconstructing them from the serialized PDF.
  pub(super) glyph_id: u32,
  pub(super) text_range: Range<usize>,
  pub(super) x_advance: f32,
  pub(super) x_offset: f32,
  pub(super) y_offset: f32,
  pub(super) y_advance: f32,
  pub(super) bounds_em: Option<PdfGlyphBoundsDiagnostics>,
}

pub(super) fn word_small_caps_semantic_text(text: &str, small_caps: bool) -> Cow<'_, str> {
  if !small_caps || !text.chars().any(char::is_lowercase) {
    return Cow::Borrowed(text);
  }

  let mut uppercase = String::with_capacity(text.len());
  for character in text.chars() {
    let mapped = character.to_uppercase().collect::<String>();
    if mapped.len() != character.len_utf8() {
      // Glyph clusters still address the original UTF-8 ranges. Keep the
      // source text when a case mapping would move those boundaries; a
      // future explicit semantic-range map can cover that uncommon case.
      return Cow::Borrowed(text);
    }
    uppercase.push_str(&mapped);
  }

  // ECMA-376 Part 1 section 17.3.2.33 keeps the OOXML Unicode unchanged while
  // displaying lowercase letters as smaller capitals. Word fixed output
  // exposes those displayed capitals through PDF ToUnicode.
  Cow::Owned(uppercase)
}

pub(super) fn word_no_break_hyphen_semantic_text(text: &str) -> Cow<'_, str> {
  if !text.contains('\u{2011}') {
    return Cow::Borrowed(text);
  }

  // Word preserves no-break layout behavior but exposes the displayed hyphen
  // as U+002D in fixed-output ToUnicode. Change semantics after shaping so the
  // line-breaking input remains U+2011.
  Cow::Owned(
    text
      .chars()
      .map(|character| {
        if character == '\u{2011}' {
          '-'
        } else {
          character
        }
      })
      .collect(),
  )
}

pub(super) fn pdf_semantic_text<'a>(
  text: &'a str,
  small_caps: bool,
  font_family: Option<&str>,
  office: Option<PdfDocumentKind>,
) -> Cow<'a, str> {
  let mut semantic = word_small_caps_semantic_text(text, small_caps);
  if let Cow::Owned(mapped) = symbol_font_semantic_text(semantic.as_ref(), font_family, office) {
    semantic = Cow::Owned(mapped);
  }
  if let Cow::Owned(mapped) = word_no_break_hyphen_semantic_text(semantic.as_ref()) {
    semantic = Cow::Owned(mapped);
  }
  semantic
}

pub(super) fn prepared_pdf_semantic_text<'a>(
  text: &'a PaintText<'_>,
  office: Option<PdfDocumentKind>,
) -> Cow<'a, str> {
  // GDI has supplied one visual cell with no Unicode scalar. Give it
  // the same blank fallback as ETO_GLYPH_INDEX. A literal U+FFFD from a
  // well-formed record must keep its own mapping.
  if text.item.style.metafile_font == MetafileFont::UnpairedSurrogate {
    return Cow::Borrowed(" ");
  }
  let semantic = pdf_semantic_text(
    &text.item.text,
    text.item.style.small_caps,
    text.item.style.pdf_font_family(),
    office,
  );
  if office == Some(PdfDocumentKind::Xlsx)
    && text.item.style.office_text_array
    && semantic.contains(|c: char| c == '\u{00a0}' || c < ' ')
  {
    // Excel's printer text keeps the nonbreaking advance within the same
    // text operation as its neighbors. The archived exporter maps that blank
    // to U+0020. Use the same mapping after layout so a shared space glyph
    // does not split a clipped worksheet line into separate ActualText runs.
    return Cow::Owned(semantic.replace(|c: char| c == '\u{00a0}' || c < ' ', " "));
  }
  if !text.item.style.wordprocessingml_literal_soft_hyphen || text.item.text != "\u{00ad}" {
    return semantic;
  }
  // Native Word exposes the displayed hyphen in ToUnicode when the literal
  // AD and ASCII minus select the same font glyph. Test the realized face,
  // not its family name: symbol-font AD has a distinct glyph and semantics.
  // Keep the layout text and painted glyph untouched.
  let mut seen_glyph = false;
  let aliases_minus = text.portions.iter().all(|portion| {
    portion.glyphs.iter().flatten().all(|run| {
      if run.glyphs.is_empty() {
        return true;
      }
      let Ok(face) = SkrifaFontRef::from_index(run.font_face.data.as_slice(), run.font_face.index)
      else {
        return false;
      };
      let charmap = face.charmap();
      let Some(minus) = charmap.map('-').filter(|id| *id != skrifa::GlyphId::NOTDEF) else {
        return false;
      };
      if charmap.map('\u{00ad}') != Some(minus) {
        return false;
      }
      run.glyphs.iter().all(|glyph| {
        seen_glyph = true;
        glyph.glyph_id == minus.to_u32()
      })
    })
  });
  if seen_glyph && aliases_minus {
    Cow::Borrowed("-")
  } else {
    semantic
  }
}

pub(super) fn remap_glyph_text_ranges<'a>(
  glyphs: &'a [PaintGlyph],
  source_text: &str,
  semantic_text: &str,
) -> Option<Cow<'a, [PaintGlyph]>> {
  let mut source_boundaries = source_text
    .char_indices()
    .map(|(index, _)| index)
    .collect::<Vec<_>>();
  source_boundaries.push(source_text.len());
  let mut semantic_boundaries = semantic_text
    .char_indices()
    .map(|(index, _)| index)
    .collect::<Vec<_>>();
  semantic_boundaries.push(semantic_text.len());

  // Every supported semantic substitution owns exactly one source scalar.
  // Refuse to infer cluster ownership if a future mapping violates that
  // contract.
  if source_boundaries.len() != semantic_boundaries.len() {
    return None;
  }
  if source_boundaries == semantic_boundaries {
    return Some(Cow::Borrowed(glyphs));
  }

  let mut remapped = Vec::with_capacity(glyphs.len());
  for glyph in glyphs {
    let start = source_boundaries
      .binary_search(&glyph.text_range.start)
      .ok()?;
    let end = source_boundaries
      .binary_search(&glyph.text_range.end)
      .ok()?;
    let mut glyph = glyph.clone();
    glyph.text_range = semantic_boundaries[start]..semantic_boundaries[end];
    remapped.push(glyph);
  }
  Some(Cow::Owned(remapped))
}

pub(super) fn merge_word_font_runs(glyph_runs: &PaintGlyphFontRuns) -> Cow<'_, PaintGlyphFontRuns> {
  let contiguous = |left: &PaintGlyphFontRun, right: &PaintGlyphFontRun| {
    if left.font_face != right.font_face
      || left.font_face.synthetic_bold != right.font_face.synthetic_bold
      || left.font_face.synthetic_italic != right.font_face.synthetic_italic
      || left.font_size_pt.to_bits() != right.font_size_pt.to_bits()
    {
      return false;
    }
    let mut end = left.x_offset_pt;
    let mut magnitude = end.abs();
    for glyph in &left.glyphs {
      let advance = glyph.x_advance * left.font_size_pt;
      end += advance;
      magnitude += advance.abs();
    }
    // Positions and advances have passed through separate FLOAT sums and
    // EM normalization. Admit their arithmetic error, never a layout gap.
    let error = f32::EPSILON * (left.glyphs.len() + 4) as f32 * magnitude;
    (end - right.x_offset_pt).abs() <= error
  };
  if !glyph_runs
    .windows(2)
    .any(|pair| contiguous(&pair[0], &pair[1]))
  {
    return Cow::Borrowed(glyph_runs);
  }
  let mut merged = PaintGlyphFontRuns::new();
  for (index, run) in glyph_runs.iter().enumerate() {
    // Compare original adjacent runs so accumulation stays linear and the
    // rounding bound cannot grow across an entire merged line.
    if index > 0 && contiguous(&glyph_runs[index - 1], run) {
      merged
        .last_mut()
        .unwrap()
        .glyphs
        .extend_from_slice(&run.glyphs);
    } else {
      merged.push(run.clone());
    }
  }
  Cow::Owned(merged)
}

pub(super) fn merge_variation_selector_font_runs<'a>(
  glyph_runs: &'a PaintGlyphFontRuns,
  source_text: &str,
) -> Cow<'a, PaintGlyphFontRuns> {
  let mut merged = glyph_runs.clone();
  let mut changed = false;
  let mut run_index = 0;
  while run_index < merged.len() {
    let mut glyph_index = 0;
    while glyph_index < merged[run_index].glyphs.len() {
      let glyph = &merged[run_index].glyphs[glyph_index];
      let selector = source_text
        .get(glyph.text_range.clone())
        .is_some_and(|text| {
          !text.is_empty() && text.chars().all(is_unicode_text_presentation_selector)
        });
      let zero_width_no_ink = glyph.x_advance.abs() <= f32::EPSILON
        && (glyph.glyph_id == 0
          || glyph.bounds_em.is_some_and(|bounds| {
            bounds.x_min_em.abs() <= f32::EPSILON
              && bounds.y_min_em.abs() <= f32::EPSILON
              && bounds.x_max_em.abs() <= f32::EPSILON
              && bounds.y_max_em.abs() <= f32::EPSILON
          }));
      if !(selector && zero_width_no_ink) {
        glyph_index += 1;
        continue;
      }
      let previous = if glyph_index > 0 {
        Some((run_index, glyph_index - 1))
      } else {
        (0..run_index).rev().find_map(|previous_run| {
          merged[previous_run]
            .glyphs
            .len()
            .checked_sub(1)
            .map(|previous_glyph| (previous_run, previous_glyph))
        })
      };
      let Some((previous_run, previous_glyph)) = previous else {
        glyph_index += 1;
        continue;
      };
      let selector_end = glyph.text_range.end;
      merged[previous_run].glyphs[previous_glyph].text_range.end = selector_end;
      merged[run_index].glyphs.remove(glyph_index);
      changed = true;
    }
    if merged[run_index].glyphs.is_empty() {
      merged.remove(run_index);
    } else {
      run_index += 1;
    }
  }
  if changed {
    Cow::Owned(merged)
  } else {
    Cow::Borrowed(glyph_runs)
  }
}

pub(super) fn is_unicode_text_presentation_selector(character: char) -> bool {
  character == '\u{fe0e}'
}

pub(super) fn symbol_font_semantic_text<'a>(
  text: &'a str,
  font_family: Option<&str>,
  office: Option<PdfDocumentKind>,
) -> Cow<'a, str> {
  let symbol = font_family.is_some_and(|family| {
    family.eq_ignore_ascii_case("Symbol") || family.eq_ignore_ascii_case("SymbolMT")
  });
  let wingdings = font_family.is_some_and(|family| family.eq_ignore_ascii_case("Wingdings"));
  let wingdings_2 = font_family.is_some_and(|family| {
    family.eq_ignore_ascii_case("Wingdings 2") || family.eq_ignore_ascii_case("Wingdings2")
  });
  let wingdings_3 = office.is_none()
    && font_family.is_some_and(|family| {
      family.eq_ignore_ascii_case("Wingdings 3") || family.eq_ignore_ascii_case("Wingdings3")
    });
  let webdings = office != Some(PdfDocumentKind::Docx)
    && font_family.is_some_and(|family| family.eq_ignore_ascii_case("Webdings"));
  let mt_extra = font_family.is_some_and(|family| {
    family.eq_ignore_ascii_case("MT Extra") || family.eq_ignore_ascii_case("MTExtra")
  });
  let bookshelf_symbol_7 =
    font_family.is_some_and(|family| family.eq_ignore_ascii_case("Bookshelf Symbol 7"));
  if !(symbol
    || wingdings
    || wingdings_2
    || wingdings_3
    || webdings
    || mt_extra
    || bookshelf_symbol_7)
  {
    return Cow::Borrowed(text);
  }

  // ECMA-376 Part 1 section 17.3.3.30 defines F000-offset storage as a
  // legacy glyph selector, not portable Unicode semantics. Office fixed-format
  // exports preserve most Symbol selectors, including Greek letters and large
  // operators; an Adobe Symbol-to-Unicode table changes their extracted text.
  // The sparse Symbol aliases below agree across native Word/Excel/PowerPoint
  // exports. Unicode WG2 N4363 supplies the Webdings/Wingdings mappings.
  // Fixed-output PDFs from Word, Excel and PowerPoint preserve Wingdings 3
  // F07D and Wingdings 2 F097. Word also retains its Webdings selectors.
  // Portable export exposes the Unicode aliases of the same painted glyphs.
  let mut changed = false;
  let mapped = text
    .chars()
    .map(|character| {
      let mapped = match character {
        '\u{f020}' if symbol => '\u{0020}',
        '\u{f028}' if symbol => '\u{0028}',
        '\u{f029}' if symbol => '\u{0029}',
        '\u{f02b}' if symbol => '\u{002b}',
        '\u{f02d}' if symbol => '\u{2212}',
        '\u{f03d}' if symbol => '\u{003d}',
        '\u{f05e}' if symbol => '\u{22a5}',
        '\u{f0ae}' if symbol => '\u{2192}',
        // Symbol's legacy byte B7 and its F000-offset form select the same
        // bullet. Native Excel and fontcvt.cxx map both to Unicode 2022.
        '\u{00b7}' | '\u{f0b7}' if symbol => '\u{2022}',
        '\u{f0be}' if symbol => '\u{23af}',
        '\u{f0d3}' | '\u{f0e3}' if symbol => '\u{00a9}',
        '\u{006f}' if bookshelf_symbol_7 => '\u{f06f}',
        '\u{f04a}' if wingdings => '\u{263a}',
        '\u{f04c}' if wingdings => '\u{2639}',
        '\u{f04d}' if wingdings => '\u{1f4a3}',
        '\u{f04f}' if wingdings => '\u{1f3f3}',
        '\u{f06c}' if wingdings => '\u{26ab}',
        '\u{f06e}' if wingdings => '\u{25fc}',
        '\u{f06f}' if wingdings => '\u{1f78f}',
        '\u{f071}' if wingdings => '\u{2751}',
        '\u{f075}' if wingdings => '\u{25c6}',
        '\u{f076}' if wingdings => '\u{2756}',
        '\u{f097}' if wingdings => '\u{1f660}',
        '\u{f0a3}' if wingdings => '\u{1f788}',
        '\u{f0a7}' if wingdings => '\u{25aa}',
        '\u{f0c9}' if wingdings => '\u{2bb6}',
        '\u{f0ca}' if wingdings => '\u{2bb7}',
        '\u{f0cb}' if wingdings => '\u{1f66a}',
        '\u{f0cc}' if wingdings => '\u{1f66b}',
        '\u{f0cd}' if wingdings => '\u{1f655}',
        '\u{f0ce}' if wingdings => '\u{1f654}',
        '\u{f0cf}' if wingdings => '\u{1f657}',
        '\u{f0d5}' if wingdings => '\u{232b}',
        '\u{f0d8}' if wingdings => '\u{27a2}',
        '\u{f0e0}' if wingdings => '\u{2192}',
        '\u{f0e7}' if wingdings => '\u{1f878}',
        // Word fixed output retains the older Dingbats compatibility text
        // for Wingdings E8. Keep the selected legacy glyph unchanged, but
        // expose U+2794 in ToUnicode rather than its newer U+1F87A encoding.
        '\u{f0e8}' if wingdings => '\u{2794}',
        '\u{f0fb}' if wingdings => '\u{1f5f6}',
        '\u{f0fc}' if wingdings => '\u{2713}',
        '\u{f0fd}' if wingdings => '\u{1f5f7}',
        '\u{f0fe}' if wingdings => '\u{1f5f9}',
        '\u{f020}' if wingdings => '\u{2002}',
        '\u{f097}' if wingdings_2 && office.is_none() => '\u{2981}',
        '\u{f0a3}' if wingdings_2 => '\u{25a1}',
        // Unicode WG2 N4363, Webdings IDs 0069, 0073 and 0074
        // (decimal legacy selectors), pp. 22-23: desert, beach, island.
        '\u{f045}' if webdings => '\u{1f3dc}',
        '\u{f049}' if webdings => '\u{26f1}',
        '\u{f04a}' if webdings => '\u{1f3dd}',
        '\u{f067}' if webdings => '\u{2b1b}',
        '\u{f06e}' if webdings => '\u{2b24}',
        '\u{f07d}' if wingdings_3 => '\u{1f782}',
        '\u{f04c}' if mt_extra => '\u{22ef}',
        '\u{f04d}' if mt_extra => '\u{22ee}',
        '\u{f04f}' if mt_extra => '\u{22f1}',
        _ => character,
      };
      changed |= mapped != character;
      mapped
    })
    .collect();
  if changed {
    Cow::Owned(mapped)
  } else {
    Cow::Borrowed(text)
  }
}

// Groups and their Form XObjects keep their own paint lists. Observations must
// visit those lists in the same depth-first order as the direct serializer.
fn paint_text_items<'paint, 'doc>(
  items: &'paint [PaintItem<'doc>],
) -> impl Iterator<Item = &'paint PaintText<'doc>> {
  let mut pending = SmallVec::<[_; 4]>::new();
  pending.push(items.iter());
  std::iter::from_fn(move || {
    loop {
      match pending.last_mut()?.next() {
        Some(PaintItem::Text(text)) => return Some(text.as_ref()),
        Some(PaintItem::Group { items, .. }) => pending.push(items.iter()),
        Some(_) => {}
        None => {
          pending.pop();
        }
      }
    }
  })
}

pub(super) fn conversion_diagnostics(
  paint: &PaintDocument<'_>,
  office: Option<PdfDocumentKind>,
) -> PdfConversionDiagnostics {
  let mut fonts = Vec::new();
  let mut font_indices = HashMap::default();
  let pages = paint
    .pages
    .iter()
    .enumerate()
    .map(|(page_index, page)| {
      let text_runs = paint_text_items(&page.items)
        .map(|text| text_run_diagnostics(text, &mut fonts, &mut font_indices, office))
        .collect();
      PdfPageDiagnostics {
        page_index,
        width_pt: page.width_pt,
        height_pt: page.height_pt,
        text_runs,
      }
    })
    .collect();
  PdfConversionDiagnostics { fonts, pages }
}

const MAX_FONT_AUDIT_ISSUES: usize = 64;

/// Audits the exact shared paint list consumed by the direct serializer.
///
/// Font parsing, outline support, subsetting, and embedding are validated by
/// the direct writer itself, so the audit reports exactly that backend's input
/// instead of imposing a second renderer's font-constructor boundary.
pub(super) fn conversion_font_audit_for_direct(paint: &PaintDocument<'_>) -> PdfFontAudit {
  let mut audit = PdfFontAudit::default();
  let mut font_indices = HashMap::default();
  for (page_index, page) in paint.pages.iter().enumerate() {
    for (text_run_index, text) in paint_text_items(&page.items).enumerate() {
      for (portion_index, portion) in text.portions.iter().enumerate() {
        audit.text_portion_count += 1;
        let visible =
          !matches!(portion.kind, PaintTextPortionKind::Tab) && text_emits_glyphs(&text.item.style);
        let source_requires_visible_glyph =
          source_range_requires_visible_glyph(&text.item.text, &portion.text_range);
        let painted_as_text = visible && !text_requires_glyph_outlines(&text.item.style);
        if painted_as_text {
          audit.painted_text_portion_count += 1;
        }
        if !valid_text_range(&text.item.text, &portion.text_range) {
          push_font_audit_issue(
            &mut audit,
            PdfFontAuditIssue {
              page_index,
              text_run_index,
              portion_index: Some(portion_index),
              glyph_run_index: None,
              glyph_index: None,
              kind: PdfFontAuditIssueKind::PortionTextRange,
              detail: format!(
                "range={:?}, text_len={}",
                portion.text_range,
                text.item.text.len()
              ),
            },
          );
        }
        let Some(glyph_runs) = &portion.glyphs else {
          if visible && source_requires_visible_glyph {
            push_font_audit_issue(
              &mut audit,
              PdfFontAuditIssue {
                page_index,
                text_run_index,
                portion_index: Some(portion_index),
                glyph_run_index: None,
                glyph_index: None,
                kind: PdfFontAuditIssueKind::MissingShapedGlyphs,
                detail: format!("range={:?}", portion.text_range),
              },
            );
          }
          continue;
        };
        audit.explicit_glyph_portion_count += 1;
        for (glyph_run_index, run) in glyph_runs.iter().enumerate() {
          audit.glyph_run_count += 1;
          if painted_as_text {
            let mut in_multi_glyph_cluster = false;
            for glyphs in run.glyphs.windows(2) {
              if glyphs[0].text_range == glyphs[1].text_range {
                if !in_multi_glyph_cluster {
                  audit.actual_text_cluster_count += 1;
                }
                in_multi_glyph_cluster = true;
              } else {
                in_multi_glyph_cluster = false;
              }
            }
          }
          let key = run.font_face.cache_key();
          let font_index = if let Some(index) = font_indices.get(&key) {
            *index
          } else {
            let index = audit.fonts.len();
            let font = font_face_diagnostics(&run.font_face);
            if let Some(error) = &font.parse_error {
              push_font_audit_issue(
                &mut audit,
                PdfFontAuditIssue {
                  page_index,
                  text_run_index,
                  portion_index: Some(portion_index),
                  glyph_run_index: Some(glyph_run_index),
                  glyph_index: None,
                  kind: PdfFontAuditIssueKind::FontParse,
                  detail: format!("font_id={:?}, error={error}", font.font_id),
                },
              );
            }
            audit.fonts.push(font);
            font_indices.insert(key, index);
            index
          };
          if !run.x_offset_pt.is_finite() {
            push_font_audit_issue(
              &mut audit,
              PdfFontAuditIssue {
                page_index,
                text_run_index,
                portion_index: Some(portion_index),
                glyph_run_index: Some(glyph_run_index),
                glyph_index: None,
                kind: PdfFontAuditIssueKind::NonFiniteGlyphMetric,
                detail: format!("font_index={font_index}, x_offset_pt={}", run.x_offset_pt),
              },
            );
          }
          if !run.font_size_pt.is_finite() || run.font_size_pt <= 0.0 {
            push_font_audit_issue(
              &mut audit,
              PdfFontAuditIssue {
                page_index,
                text_run_index,
                portion_index: Some(portion_index),
                glyph_run_index: Some(glyph_run_index),
                glyph_index: None,
                kind: PdfFontAuditIssueKind::NonFiniteGlyphMetric,
                detail: format!("font_index={font_index}, font_size_pt={}", run.font_size_pt),
              },
            );
          }
          for (glyph_index, glyph) in run.glyphs.iter().enumerate() {
            audit.glyph_count += 1;
            let location = || PdfFontAuditIssue {
              page_index,
              text_run_index,
              portion_index: Some(portion_index),
              glyph_run_index: Some(glyph_run_index),
              glyph_index: Some(glyph_index),
              kind: PdfFontAuditIssueKind::GlyphTextRange,
              detail: String::new(),
            };
            if !valid_text_range(&text.item.text, &glyph.text_range) {
              let mut issue = location();
              issue.detail = format!(
                "font_index={font_index}, range={:?}, text_len={}",
                glyph.text_range,
                text.item.text.len()
              );
              push_font_audit_issue(&mut audit, issue);
            }
            let (font_parsed, font_glyph_count, resolved_family) = {
              let font = &audit.fonts[font_index];
              (
                font.parse_error.is_none(),
                font.glyph_count,
                font.family_names.first().cloned(),
              )
            };
            if font_parsed && glyph.glyph_id >= font_glyph_count {
              let mut issue = location();
              issue.kind = PdfFontAuditIssueKind::GlyphIdOutOfRange;
              issue.detail = format!(
                "font_index={font_index}, glyph_id={}, glyph_count={}",
                glyph.glyph_id, font_glyph_count
              );
              push_font_audit_issue(&mut audit, issue);
            }
            if visible
              // A bitmap's alpha-zero extraction carrier can deliberately
              // use .notdef with a valid Unicode mapping. The visible glyph
              // has already been realized in the separate raster surface.
              && !text.item.style.bitmap_semantic_text
              && glyph.glyph_id == 0
              && glyph_requires_font_coverage(
                &text.item.text,
                glyph,
                text.item.style.explicit_symbol_character,
              )
            {
              if text.item.style.explicit_symbol_character {
                audit.explicit_symbol_notdef_glyph_count += 1;
              } else if text.item.style.metafile_font == MetafileFont::UnpairedSurrogate
                && text.item.text == "\u{fffd}"
                && glyph.text_range == (0..text.item.text.len())
                && run.glyphs.len() == 1
              {
                // This cell is the source's glyph zero, with empty ActualText.
                // A real U+FFFD in a valid record still needs font coverage.
                audit.unpaired_surrogate_glyph_count += 1;
              } else {
                let mut issue = location();
                issue.kind = PdfFontAuditIssueKind::MissingGlyph;
                let source_text = text
                  .item
                  .text
                  .get(glyph.text_range.clone())
                  .unwrap_or("<invalid-range>");
                issue.detail = format!(
                  "font_index={font_index}, requested_family={:?}, resolved_family={:?}, text={source_text:?}, range={:?}",
                  text.item.style.font_family, resolved_family, glyph.text_range
                );
                push_font_audit_issue(&mut audit, issue);
              }
            }
            if ![
              glyph.x_advance,
              glyph.x_offset,
              glyph.y_offset,
              glyph.y_advance,
            ]
            .into_iter()
            .all(f32::is_finite)
            {
              let mut issue = location();
              issue.kind = PdfFontAuditIssueKind::NonFiniteGlyphMetric;
              issue.detail = format!(
                "font_index={font_index}, advance=({}, {}), offset=({}, {})",
                glyph.x_advance, glyph.y_advance, glyph.x_offset, glyph.y_offset
              );
              push_font_audit_issue(&mut audit, issue);
            }
            if let Some(bounds) = glyph.bounds_em
              && (![
                bounds.x_min_em,
                bounds.y_min_em,
                bounds.x_max_em,
                bounds.y_max_em,
              ]
              .into_iter()
              .all(f32::is_finite)
                || bounds.x_min_em > bounds.x_max_em
                || bounds.y_min_em > bounds.y_max_em)
            {
              let mut issue = location();
              issue.kind = PdfFontAuditIssueKind::InvalidGlyphBounds;
              issue.detail = format!("font_index={font_index}, bounds={bounds:?}");
              push_font_audit_issue(&mut audit, issue);
            }
          }
        }
      }
    }
  }
  audit
}

fn valid_text_range(text: &str, range: &Range<usize>) -> bool {
  range.start <= range.end
    && range.end <= text.len()
    && text.is_char_boundary(range.start)
    && text.is_char_boundary(range.end)
}

fn source_range_requires_visible_glyph(text: &str, range: &Range<usize>) -> bool {
  text
    .get(range.clone())
    .is_some_and(|source| source.chars().any(|ch| !ch.is_control()))
}

fn glyph_requires_font_coverage(
  text: &str,
  glyph: &PaintGlyph,
  explicit_symbol_character: bool,
) -> bool {
  let Some(source) = text.get(glyph.text_range.clone()) else {
    return true;
  };
  if !source.chars().any(|ch| !ch.is_control()) {
    return false;
  }

  // Ordinary PUA text has font-specific semantics rather than portable
  // character coverage. Excluding it from a missing-character audit does not
  // decide painting: the selected face's .notdef can have a visible outline,
  // while Word fixed output has a separate transparent missing-PUA path.
  // Explicit w:sym selectors are accounted for separately by the caller,
  // even for an inkless glyph.
  let private_use_only =
    !explicit_symbol_character && !source.is_empty() && source.chars().all(is_unicode_private_use);
  if !private_use_only {
    return true;
  }

  glyph.glyph_id != 0
    && glyph
      .bounds_em
      .is_some_and(|bounds| bounds.x_min_em < bounds.x_max_em && bounds.y_min_em < bounds.y_max_em)
}

pub(super) fn is_unicode_private_use(character: char) -> bool {
  matches!(
    character as u32,
    0xe000..=0xf8ff | 0xf0000..=0xffffd | 0x100000..=0x10fffd
  )
}

fn push_font_audit_issue(audit: &mut PdfFontAudit, issue: PdfFontAuditIssue) {
  if audit.issues.len() < MAX_FONT_AUDIT_ISSUES {
    audit.issues.push(issue);
  }
}

fn text_run_diagnostics(
  text: &PaintText<'_>,
  fonts: &mut Vec<PdfFontFaceDiagnostics>,
  font_indices: &mut HashMap<ooxmlsdk_layout::fonts::FontFaceCacheKey, usize>,
  office: Option<PdfDocumentKind>,
) -> PdfTextRunDiagnostics {
  let portions = text
    .portions
    .iter()
    .map(|portion| {
      let glyph_runs = portion
        .glyphs
        .iter()
        .flatten()
        .map(|run| {
          let key = run.font_face.cache_key();
          let font_index = *font_indices.entry(key).or_insert_with(|| {
            let index = fonts.len();
            fonts.push(font_face_diagnostics(&run.font_face));
            index
          });
          PdfGlyphRunDiagnostics {
            font_index,
            font_size_pt: run.font_size_pt,
            x_offset_pt: run.x_offset_pt,
            synthetic_bold: run.font_face.synthetic_bold,
            synthetic_italic: run.font_face.synthetic_italic,
            glyphs: run
              .glyphs
              .iter()
              .map(|glyph| PdfGlyphDiagnostics {
                glyph_id: glyph.glyph_id,
                text_range_start: glyph.text_range.start,
                text_range_end: glyph.text_range.end,
                x_advance_em: glyph.x_advance,
                x_offset_em: glyph.x_offset,
                y_offset_em: glyph.y_offset,
                y_advance_em: glyph.y_advance,
                bounds_em: glyph.bounds_em,
              })
              .collect(),
          }
        })
        .collect();
      PdfTextPortionDiagnostics {
        kind: match portion.kind {
          PaintTextPortionKind::Text => PdfTextPortionKind::Text,
          PaintTextPortionKind::Tab => PdfTextPortionKind::Tab,
          PaintTextPortionKind::Field => PdfTextPortionKind::Field,
          PaintTextPortionKind::Link => PdfTextPortionKind::Link,
        },
        text_range_start: portion.text_range.start,
        text_range_end: portion.text_range.end,
        x_pt: portion.x_pt,
        baseline_y_pt: portion.baseline_y,
        width_pt: portion.width_pt,
        has_explicit_glyphs: portion.glyphs.is_some(),
        glyph_runs,
      }
    })
    .collect();
  PdfTextRunDiagnostics {
    text: text.item.text.to_string(),
    pdf_text: prepared_pdf_semantic_text(text, office).into_owned(),
    source_frame_index: text.source_frame_index,
    source_line_index: text.source_line_index,
    source_path: text
      .item
      .source_path
      .map_or_else(Vec::new, |path| path.to_vec()),
    x_pt: text.item.x_pt,
    y_pt: text.item.y_pt,
    baseline_y_pt: text.baseline_y,
    line_height_pt: text.item.line_height_pt,
    width_pt: text.width_pt,
    font_size_pt: text.item.style.font_size_pt,
    character_spacing_pt: text.item.style.character_spacing_pt,
    baseline_shift_pt: text.item.style.baseline_shift_pt,
    requested_font_family: text.item.style.font_family.as_deref().map(str::to_string),
    requested_east_asia_font_family: text
      .item
      .style
      .east_asia_font_family
      .as_deref()
      .map(str::to_string),
    requested_complex_font_family: text
      .item
      .style
      .complex_font_family
      .as_deref()
      .map(str::to_string),
    bold: text.item.style.bold,
    italic: text.item.style.italic,
    small_caps: text.item.style.small_caps,
    portions,
  }
}

fn font_face_diagnostics(face_data: &FontFaceData) -> PdfFontFaceDiagnostics {
  let data = face_data.data.as_slice();
  // Face index plus the OpenType `head` checksum adjustment and data length
  // distinguish faces without hashing a multi-megabyte font per glyph run.
  let parsed_face = SkrifaFontRef::from_index(data, face_data.index);
  let checksum_adjustment = parsed_face
    .as_ref()
    .ok()
    .and_then(|face| face.head().ok())
    .map(|head| head.checksum_adjustment());
  let face = match parsed_face {
    Ok(face) => face,
    Err(error) => {
      return PdfFontFaceDiagnostics {
        font_id: face_data.id().to_string(),
        face_index: face_data.index,
        data_len: data.len(),
        parse_error: Some(error.to_string()),
        checksum_adjustment,
        postscript_name: None,
        family_names: Vec::new(),
        style_name: None,
        units_per_em: 0,
        glyph_count: 0,
        ascender_em: 0.0,
        descender_em: 0.0,
        cap_height_em: None,
        global_bounds_em: PdfGlyphBoundsDiagnostics::default(),
        monospaced: false,
      };
    }
  };
  let metrics = face.metrics(SkrifaSize::new(1.0), face_data.location());
  let units_per_em = metrics.units_per_em;
  let mut family_names = Vec::new();
  for name_id in [
    SkrifaStringId::FAMILY_NAME,
    SkrifaStringId::TYPOGRAPHIC_FAMILY_NAME,
  ] {
    for name in face.localized_strings(name_id) {
      let value = name.to_string();
      if !family_names.contains(&value) {
        family_names.push(value);
      }
    }
  }
  let font_name = |name_id| {
    face
      .localized_strings(name_id)
      .english_or_first()
      .map(|name| name.to_string())
  };
  let postscript_name = font_name(SkrifaStringId::POSTSCRIPT_NAME);
  let style_name = font_name(SkrifaStringId::SUBFAMILY_NAME);
  let bounds = metrics.bounds.unwrap_or_default();
  PdfFontFaceDiagnostics {
    font_id: face_data.id().to_string(),
    face_index: face_data.index,
    data_len: data.len(),
    parse_error: None,
    checksum_adjustment,
    postscript_name,
    family_names,
    style_name,
    units_per_em,
    glyph_count: metrics.glyph_count,
    ascender_em: metrics.ascent,
    descender_em: metrics.descent,
    cap_height_em: metrics.cap_height,
    global_bounds_em: PdfGlyphBoundsDiagnostics {
      x_min_em: bounds.x_min,
      y_min_em: bounds.y_min,
      x_max_em: bounds.x_max,
      y_max_em: bounds.y_max,
    },
    monospaced: metrics.is_monospace,
  }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PaintRect {
  pub(super) x_pt: f32,
  pub(super) y_pt: f32,
  pub(super) width_pt: f32,
  pub(super) height_pt: f32,
  pub(super) color: RgbColor,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PaintClipRect {
  pub(super) x_pt: f32,
  pub(super) y_pt: f32,
  pub(super) width_pt: f32,
  pub(super) height_pt: f32,
}

// A collinear vertex keeps the subpixel coverage of the converted WMF
// form and its PATCOPY brushes without perturbing their coordinates.
pub(super) fn metafile_rectangle(
  x: f32,
  y: f32,
  width: f32,
  height: f32,
) -> [common::PathCommand; 6] {
  use common::PathCommand::{Close, LineTo, MoveTo};
  let point = |x, y| common::Point {
    x: common::Pt(x),
    y: common::Pt(y),
  };
  [
    MoveTo(point(x, y)),
    LineTo(point(x + width, y)),
    LineTo(point(x + width, y + height)),
    LineTo(point(x, y + height)),
    LineTo(point(x, y + height * 0.5)),
    Close,
  ]
}

impl From<PaintClipRect> for common::GroupClip {
  fn from(clip: PaintClipRect) -> Self {
    common::Rect {
      origin: common::Point {
        x: common::Pt(clip.x_pt),
        y: common::Pt(clip.y_pt),
      },
      size: common::Size {
        width: common::Pt(clip.width_pt),
        height: common::Pt(clip.height_pt),
      },
    }
    .into()
  }
}

fn paint_clip_from_common(rect: common::Rect) -> PaintClipRect {
  PaintClipRect {
    x_pt: rect.origin.x.0,
    y_pt: rect.origin.y.0,
    width_pt: rect.size.width.0,
    height_pt: rect.size.height.0,
  }
}

pub(super) fn rectangular_path_clip(path: &[common::PathCommand]) -> Option<PaintClipRect> {
  rectangular_path_clip_by(path, |a, b| a == b)
}

pub(super) fn rectangular_path_clip_by(
  path: &[common::PathCommand],
  aligned: impl Fn(f32, f32) -> bool,
) -> Option<PaintClipRect> {
  use common::PathCommand::{Close, LineTo, MoveTo};
  let [MoveTo(a), LineTo(b), LineTo(c), LineTo(d), Close] = path else {
    return None;
  };
  let rectangular = (aligned(a.x.0, b.x.0)
    && aligned(b.y.0, c.y.0)
    && aligned(c.x.0, d.x.0)
    && aligned(d.y.0, a.y.0))
    || (aligned(a.y.0, b.y.0)
      && aligned(b.x.0, c.x.0)
      && aligned(c.y.0, d.y.0)
      && aligned(d.x.0, a.x.0));
  let width_pt = (c.x.0 - a.x.0).abs();
  let height_pt = (c.y.0 - a.y.0).abs();
  (rectangular && width_pt > 0.0 && height_pt > 0.0).then_some(PaintClipRect {
    x_pt: a.x.0.min(c.x.0),
    y_pt: a.y.0.min(c.y.0),
    width_pt,
    height_pt,
  })
}

fn intersect_paint_clips(
  left: Option<PaintClipRect>,
  right: Option<PaintClipRect>,
) -> Option<PaintClipRect> {
  match (left, right) {
    (Some(left), Some(right)) => {
      let x_pt = left.x_pt.max(right.x_pt);
      let y_pt = left.y_pt.max(right.y_pt);
      let right_pt = (left.x_pt + left.width_pt).min(right.x_pt + right.width_pt);
      let bottom_pt = (left.y_pt + left.height_pt).min(right.y_pt + right.height_pt);
      Some(PaintClipRect {
        x_pt,
        y_pt,
        width_pt: (right_pt - x_pt).max(0.0),
        height_pt: (bottom_pt - y_pt).max(0.0),
      })
    }
    (Some(clip), None) | (None, Some(clip)) => Some(clip),
    (None, None) => None,
  }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PaintStrokeLine {
  pub(super) x1_pt: f32,
  pub(super) y1_pt: f32,
  pub(super) x2_pt: f32,
  pub(super) y2_pt: f32,
  pub(super) width_pt: f32,
  pub(super) color: RgbColor,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PaintLink {
  pub(super) x_pt: f32,
  pub(super) y_pt: f32,
  pub(super) width_pt: f32,
  pub(super) height_pt: f32,
}

fn decoration_render_metadata(
  items: &[PageItem<'_>],
  text_metrics: &mut TextMetrics,
) -> Vec<DecorationRenderMetadata> {
  let mut metadata = vec![DecorationRenderMetadata::default(); items.len()];
  let mut index = 0usize;

  while index < items.len() {
    let Some(PageItem::Text(text)) = items.get(index) else {
      index += 1;
      continue;
    };

    if !text.style.underline && !text.style.strikethrough {
      index += 1;
      continue;
    }

    let start_index = index;
    let start_x_pt = text.decoration_span_start_x_pt.unwrap_or(text.x_pt);
    let mut end_index = index;
    let mut previous = text;

    while end_index + 1 < items.len() {
      let Some(PageItem::Text(next)) = items.get(end_index + 1) else {
        break;
      };
      if !decoration_compatible(text, next) || !decoration_items_touch(previous, next, text_metrics)
      {
        break;
      }
      end_index += 1;
      previous = next;
    }

    if end_index > start_index {
      for entry in metadata.iter_mut().take(end_index).skip(start_index) {
        entry.suppress = true;
      }
      metadata[end_index].span_start_x_pt = Some(start_x_pt);
    }

    index = end_index + 1;
  }

  metadata
}

fn decoration_items_touch(
  current: &TextItem<'_>,
  next: &TextItem<'_>,
  text_metrics: &mut TextMetrics,
) -> bool {
  // A physical row can contain more than one column or frame. Matching
  // baseline/style (and even the coarse row owner) does not connect their
  // decorations. Use the actual text advance, including justified spaces;
  // an explicitly carried tab stroke supplies its own starting edge.
  let width_pt = text_layout_glyphs(
    &current.text,
    &current.style,
    current.word_spacing_pt,
    text_metrics,
  )
  .map(|run| run.width_pt)
  .unwrap_or_else(|| {
    text_metrics.measure_text(&current.text, &current.style)
      + current.text.matches(' ').count() as f32 * current.word_spacing_pt
  });
  let end_x_pt = current.x_pt + width_pt;
  let next_start_x_pt = next.decoration_span_start_x_pt.unwrap_or(next.x_pt);
  // Same physical-adjacency precision as writer_text_items_coalesce.
  (end_x_pt - next_start_x_pt).abs() < 0.25
}

fn decoration_compatible(current: &TextItem<'_>, next: &TextItem<'_>) -> bool {
  current.style == next.style
    && current.hyperlink_url == next.hyperlink_url
    && current.dynamic_field == next.dynamic_field
    && (current.y_pt - next.y_pt).abs() < 0.01
    && (current.line_height_pt - next.line_height_pt).abs() < 0.01
}

impl<'doc> PaintDocument<'doc> {
  fn from_layout(
    document: &'doc common::LayoutDocument<'static>,
    text_metrics: &mut TextMetrics,
    options: &PdfOptions,
  ) -> Self {
    let ui_language = options.ui_language.as_deref();
    let metafile_options = ooxmlsdk_layout::render::emf_wmf::RenderOptions {
      wmf: emfsdk_render::WmfOptions {
        conversion_profile: super::metafile::word_wmf_conversion_profile(options),
        ansi_code_page: options.windows_ansi_code_page,
        ..Default::default()
      },
      ..Default::default()
    };
    let separate_path_fill_and_stroke = document.engine_kind == common::LayoutEngineKind::Pptx;
    let mut natural_metrics = word_advances::NaturalMetricsCache::default();
    let mut emphasis = word_emphasis::EmphasisCache::default();
    let archival = options
      .standards
      .iter()
      .any(|standard| standard.is_archival());
    let mut font_bitmaps = options
      .office_fixed_output_kind()
      .map(|kind| embedded_fonts::FontBitmaps::new(kind, options.bitmap_missing_fonts, archival));
    let word_fixed_output = options.is_word_fixed_output();
    let mut metafiles = MetafileTextContext {
      ui_language,
      options: &metafile_options,
      powerpoint: options.office_fixed_output_kind() == Some(crate::PdfDocumentKind::Pptx),
      printer_fonts: Default::default(),
      bitmap_frames: Default::default(),
    };
    let pages = document
      .pages
      .iter()
      .enumerate()
      .map(|(page_index, page)| {
        let source_line_owners = paint_line_owners(document, page_index, &page.items);
        let page_items = page
          .items
          .iter()
          .enumerate()
          .filter_map(|(item_index, item)| {
            page_item_from_common(
              item,
              ui_language,
              text_metrics,
              separate_path_fill_and_stroke,
            )
            .map(|item| (item, source_line_owners.get(item_index).copied().flatten()))
          })
          .collect::<Vec<_>>();
        let (layout_items, line_owners) = coalesced_writer_text_items(page_items, text_metrics);
        let (layout_items, line_owners) =
          expand_metafile_semantic_text_items(layout_items, line_owners, &mut metafiles);
        let common_line_baselines =
          common_writer_line_baselines(&layout_items, &line_owners, text_metrics);
        let decoration_metadata = decoration_render_metadata(&layout_items, text_metrics);
        let mut items: Vec<_> = layout_items
          .into_iter()
          .enumerate()
          .map(|(item_index, item)| {
            let owner = line_owners.get(item_index).copied().flatten();
            let common_line_baseline = common_line_baselines.get(item_index).copied().flatten();
            match item {
              PageItem::Text(mut text) => {
                let metadata = decoration_metadata[item_index];
                if metadata.suppress {
                  text.style.underline = false;
                  text.style.strikethrough = false;
                }
                text.decoration_span_start_x_pt =
                  metadata.span_start_x_pt.or(text.decoration_span_start_x_pt);
                PaintItem::Text(Box::new(PaintText::from_layout_text(
                  *text,
                  owner,
                  common_line_baseline,
                  page.setup.size.width.0,
                  text_metrics,
                )))
              }
              PageItem::Image(image) => PaintItem::Image(image),
              PageItem::Group {
                recording,
                mask,
                clip,
                transform,
                blend_mode,
                opacity,
                flatten_identity,
                inherit_text_line_owner,
                items,
              } => {
                let mut items = {
                  let child_owner = inherit_text_line_owner.then_some(owner).flatten();
                  let child_line_baseline = inherit_text_line_owner
                    .then_some(common_line_baseline)
                    .flatten();
                  items
                    .into_iter()
                    .map(|item| {
                      paint_group_item(
                        item,
                        child_owner,
                        child_line_baseline,
                        page.setup.size.width.0,
                        text_metrics,
                      )
                    })
                    .collect::<Vec<_>>()
                };
                if clip.is_some() && flatten_identity {
                  // Clip-only worksheet children are already in page space.
                  // Word EMF+ children still use the recording device's units.
                  // Cull in page space before emitting extractable text.
                  items.retain(|item| {
                    transformed_item_intersects_page(
                      item,
                      transform.as_ref(),
                      page.setup.size.width.0,
                      page.setup.size.height.0,
                    )
                  });
                }
                PaintItem::Group {
                  recording,
                  mask,
                  clip,
                  transform,
                  blend_mode,
                  opacity,
                  flatten_identity,
                  items,
                }
              }
              PageItem::LinkArea(link_area) => PaintItem::LinkArea(link_area),
              PageItem::Rect(rect) => PaintItem::Rect(rect),
              PageItem::Line(line) => PaintItem::Line(line),
              PageItem::Polyline(polyline) => PaintItem::Polyline(polyline),
            }
          })
          .collect();
        if word_fixed_output {
          word_advances::realize(&mut items, &mut natural_metrics);
        }
        // Emphasis is authored text semantics, independent of image policy.
        // Consume final Word cells when available, then precede bitmap fallback.
        emphasis.realize(&mut items, text_metrics, &mut natural_metrics);
        if let Some(font_bitmaps) = &mut font_bitmaps {
          font_bitmaps.realize(
            &mut items,
            options.optimize_for,
            page.setup.size.width.0,
            page.setup.size.height.0,
            text_metrics,
          );
        }
        if document.engine_kind == common::LayoutEngineKind::Xlsx {
          split_spreadsheet_mark_clusters(&mut items);
        }
        PaintPage {
          width_pt: pdf_page_dimension(document.engine_kind, page.setup.size.width.0),
          height_pt: pdf_page_dimension(document.engine_kind, page.setup.size.height.0),
          items,
        }
      })
      .collect();
    Self { pages }
  }
}

struct MetafileTextContext<'a, 'doc> {
  bitmap_frames: HashMap<Cow<'doc, [u8]>, [f32; 2]>,
  printer_fonts: emfsdk_render::device_font::PrinterFonts,
  ui_language: Option<&'a str>,
  options: &'a ooxmlsdk_layout::render::emf_wmf::RenderOptions,
  powerpoint: bool,
}

impl<'doc> MetafileTextContext<'_, 'doc> {
  fn sample_frame(
    &mut self,
    image: &ImageItem<'doc>,
    form: &mut super::metafile::EmfDrawingForm,
    drawing: &emfsdk_render::MetafileVectorDrawing,
  ) {
    // Identical records reference one Office picture, even across pages.
    // Keep the drawing's actual page edges for placement and clipping.
    if drawing.operations.iter().any(|op| {
      matches!(
        op,
        emfsdk_render::MetafileVectorDraw::Bitmap { .. }
          | emfsdk_render::MetafileVectorDraw::Embedded(_)
      )
    }) {
      // Borrowed keys cost nothing to insert. Check for a hit before
      // copying an owned image from an unpacked or nested picture.
      if let Cow::Owned(bytes) = &image.data
        && let Some(&sample) = self.bitmap_frames.get(bytes.as_slice())
      {
        form.sample_size = sample;
        return;
      }
      form.sample_size = *self
        .bitmap_frames
        .entry(image.data.clone())
        .or_insert(form.sample_size);
    }
  }
}

fn expand_metafile_semantic_text_items<'doc>(
  items: Vec<PageItem<'doc>>,
  owners: Vec<Option<PaintLineOwner>>,
  context: &mut MetafileTextContext<'_, 'doc>,
) -> (Vec<PageItem<'doc>>, Vec<Option<PaintLineOwner>>) {
  let mut expanded_items = Vec::with_capacity(items.len());
  let mut expanded_owners = Vec::with_capacity(owners.len());
  for (item, owner) in items.into_iter().zip(owners) {
    expanded_items.push(expand_metafile_semantic_text_item(item, owner, context));
    expanded_owners.push(owner);
  }
  (expanded_items, expanded_owners)
}

fn expand_metafile_semantic_text_item<'doc>(
  item: PageItem<'doc>,
  owner: Option<PaintLineOwner>,
  context: &mut MetafileTextContext<'_, 'doc>,
) -> PageItem<'doc> {
  let MetafileTextContext {
    ui_language,
    options: metafile_options,
    powerpoint,
    ..
  } = *context;
  let word_inline_emf = matches!(&item, PageItem::Image(image)
    if image.metafile_fixed_output_profile == common::MetafileFixedOutputProfile::WordInlineVmlPicture
      && metafile_options.wmf.conversion_profile.is_some()
      && emfsdk::detect_format(&image.data) == Some(emfsdk::Format::Emf));
  // GDI+ pads a placeable WMF to a DWORD inside an EMF+ Image
  // object. As a standalone picture the same data has no valid
  // META_HEADER at byte 22. Office paints a missing-picture box.
  let placeable = matches!(&item,PageItem::Image(image)
    if image.data.starts_with(&emfsdk::wmf::PLACEABLE_KEY.to_le_bytes()));
  let word_picture = matches!(&item, PageItem::Image(image)
    if image.metafile_fixed_output_profile == common::MetafileFixedOutputProfile::Default
      && metafile_options.wmf.conversion_profile.is_some()
      && (placeable || emfsdk::emf::looks_like_emf(&image.data)));
  match item {
    PageItem::Group {
      recording,
      mask,
      clip,
      transform,
      blend_mode,
      opacity,
      flatten_identity,
      inherit_text_line_owner,
      items,
    } => {
      let child_owner = inherit_text_line_owner.then_some(owner).flatten();
      let child_count = items.len();
      let (items, _) =
        expand_metafile_semantic_text_items(items, vec![child_owner; child_count], context);
      PageItem::Group {
        recording,
        mask,
        clip,
        transform,
        blend_mode,
        opacity,
        flatten_identity,
        inherit_text_line_owner,
        items,
      }
    }
    PageItem::Image(mut image)
      if (image.semantic_metafile_text
        || image.signature_line.is_some()
        || image.metafile_fixed_output_profile.is_powerpoint_picture()
        || word_inline_emf
        || word_picture)
        && image.rotation_deg.abs() <= f32::EPSILON
        && !image.flip_horizontal
        && !image.flip_vertical
        && (image.crop == ImageCrop::default()
          || (powerpoint
            && image.metafile_fixed_output_profile.is_powerpoint_picture()
            && !image.metafile_semantic_text_includes_raster_backdrop
            && emfsdk::wmf::looks_like_wmf(&image.data))) =>
    {
      let word_drawingml = word_picture && !powerpoint;
      let conversion = metafile_options.wmf.conversion_profile;
      let include_raster_backdrop_text = image.metafile_semantic_text_includes_raster_backdrop;
      let powerpoint_control =
        include_raster_backdrop_text && image.metafile_fixed_output_profile.is_powerpoint_picture();
      let excel_drawingml = image.metafile_fixed_output_profile
        == common::MetafileFixedOutputProfile::ExcelDrawingMlEmfPicture;
      // A nonseparable picture can still use its complete classic record
      // order. Preserve the original bitmap fallback unless every paint
      // and every text placement can be represented together.
      let word_inline_wmf = image.metafile_fixed_output_profile
        == common::MetafileFixedOutputProfile::WordInlineVmlPicture
        && conversion.is_some()
        && emfsdk::wmf::looks_like_wmf(&image.data);
      let word_inline_document_preview = image.semantic_metafile_text
        && (word_inline_emf || (word_inline_wmf && include_raster_backdrop_text));
      // A floating OLE preview keeps its raster profile until the
      // AlphaBlend and TextOut records can be replayed together.
      let word_vml_picture = conversion.is_some()
        && matches!(
          image.metafile_fixed_output_profile,
          common::MetafileFixedOutputProfile::WordVmlEmfPicture
            | common::MetafileFixedOutputProfile::WordFloatingVmlEmfPicture
            | common::MetafileFixedOutputProfile::WordFloatingVmlPicture
        );
      let emf_picture =
        (word_inline_emf || word_picture || word_vml_picture || powerpoint || excel_drawingml)
          .then(|| emfsdk_render::EmfPicture::from_bytes(&image.data).ok())
          .flatten();
      if placeable && !emfsdk::wmf::looks_like_wmf(&image.data)
        || emf_picture.is_some_and(|p| p.requires_office_placeholder())
      {
        let (message, font) =
          ooxmlsdk_layout::localization::drawingml_missing_picture_message(ui_language, None);
        image.data = Cow::Borrowed(&[]);
        image.content_type = Some(Cow::Borrowed(common::MISSING_EMBEDDED_PICTURE_CONTENT_TYPE));
        return missing_picture_group(image, &message, font, true, &mut TextMetrics::new());
      }
      let has_classic_text = emf_picture.is_some_and(|p| p.has_classic_text());
      let word_classic = word_inline_emf && !image.semantic_metafile_text && has_classic_text;
      let original_clip_path = image.clip_path;
      let mut host_clip = rectangular_path_clip(original_clip_path);
      let control_bounds = PaintClipRect {
        x_pt: image.x_pt,
        y_pt: image.y_pt,
        width_pt: image.width_pt,
        height_pt: image.height_pt,
      };
      let control_frame = (powerpoint_control
        && (original_clip_path.is_empty() || host_clip.is_some()))
      .then(|| {
        let wmf = emfsdk::wmf::WmfMetafileRef::from_bytes(&image.data).ok()?;
        super::metafile::wmf_picture_reference(image.metafile_fixed_output_profile)
          .control_frame(&wmf)
      })
      .flatten();
      let extraction_options = ooxmlsdk_layout::render::emf_wmf::RenderOptions {
        wmf: emfsdk_render::WmfOptions {
          external_header: if control_frame.is_some() {
            None
          } else {
            image.metafile_external_header
          },
          ..metafile_options.wmf
        },
        office: emfsdk_render::OfficePlayback {
          powerpoint_clips: powerpoint,
          emf_text_advance_quantization: if image
            .metafile_fixed_output_profile
            .is_word_emf_picture()
          {
            ooxmlsdk_layout::render::emf_wmf::EmfTextAdvanceQuantization::IndividualProjectedCells
          } else {
            ooxmlsdk_layout::render::emf_wmf::EmfTextAdvanceQuantization::CumulativeOrigins
          },
          word_logical_font_metrics: image.metafile_fixed_output_profile.is_word_emf_picture()
            || word_inline_emf
            || excel_drawingml,
          ..metafile_options.office
        },
        ..*metafile_options
      };
      if let Some(signature_line) = image
        .signature_line
        .as_ref()
        .filter(|properties| properties.state == common::SignatureLineState::Unsigned)
      {
        let items = word_unsigned_signature_line_items(
          image.x_pt,
          image.y_pt,
          image.width_pt,
          image.height_pt,
          signature_line,
          ui_language,
        );
        return PageItem::Group {
          recording: None,
          mask: None,
          clip: None,
          transform: None,
          blend_mode: common::BlendMode::Normal,
          opacity: 1.0,
          flatten_identity: true,
          inherit_text_line_owner: true,
          items,
        };
      }
      let can_replay = (image.metafile_background_color.is_none() || word_inline_document_preview)
        && image.metafile_monochrome_dib_palette_override.is_none()
        && image.signature_line.is_none()
        && (original_clip_path.is_empty() || host_clip.is_some() || excel_drawingml);
      let can_paint_ordered =
        can_replay && (!include_raster_backdrop_text || word_inline_document_preview);
      let extract_runs = |options| {
        ooxmlsdk_layout::render::emf_wmf::extract_metafile_text_runs_with_options(
          &image.data,
          image.content_type.as_deref(),
          include_raster_backdrop_text,
          options,
        )
      };
      let excel_control =
        image.metafile_fixed_output_profile == common::MetafileFixedOutputProfile::ExcelVmlControl;
      let excel_ole = image.metafile_fixed_output_profile
        == common::MetafileFixedOutputProfile::ExcelVmlOlePreview;
      let excel_emf = excel_control || excel_ole;
      let powerpoint_classic = powerpoint && can_paint_ordered && has_classic_text;
      // A pasted chart can be a standalone DrawingML or VML picture.
      // Keep EMF+ drawing commands and GetDC text in recording order, just
      // as for an OLE preview. Only a complete replay replaces the bitmap.
      let ordered_plus = (powerpoint || word_picture)
        && can_paint_ordered
        && !powerpoint_classic
        && !image.metafile_fixed_output_profile.is_powerpoint_picture()
        // Text-free pictures retain the original grid in the PDF form.
        && emf_picture.is_some_and(|p| p.has_emf_plus() && p.has_text_records());
      // A Dual file can contain TextOut solely in the GDI fallback.
      // Keep a complete GDI+ picture on its own grid without adding the
      // fallback strings as a second, hidden layer in a transparency group.
      let picture = (powerpoint || word_picture)
        && image.metafile_fixed_output_profile == common::MetafileFixedOutputProfile::Default;
      // A worksheet's bitmap-only EMF has the same printer frame as
      // a recording with TextOut. Keep it across worksheet page breaks.
      let worksheet_picture = excel_drawingml
        && can_replay
        && emf_picture.is_some_and(|source| !source.has_text_records());
      if (picture || worksheet_picture)
        && image.signature_line.is_none()
        && image.metafile_background_color.is_none()
        && image.metafile_monochrome_dib_palette_override.is_none()
        && let Some(source) = emf_picture
        && (worksheet_picture || source.has_emf_plus() || source.has_mono_brush())
        && let Some(drawing) = super::metafile::EmfDrawingForm::drawing(source, extraction_options)
        && (source.has_mono_brush()
          || source.has_text_records()
          || drawing
            .operations
            .iter()
            .any(|op| matches!(op, emfsdk_render::MetafileVectorDraw::Bitmap { .. })))
        && let Some(mut form) = super::metafile::EmfDrawingForm::new(&image, source, word_drawingml)
      {
        context.sample_frame(&image, &mut form, &drawing);
        image.metafile_drawing = Some(Box::new(MetafileDrawingLayer {
          form: Some(super::metafile::DrawingForm::EmfPicture(
            std::sync::Arc::new(form),
          )),
          drawing,
          fractional_clip: false,
          display_size_pt: None,
        }));
        return PageItem::Image(image);
      }
      let ordered_picture = can_paint_ordered
        && (image.metafile_fixed_output_profile.is_powerpoint_picture()
          || powerpoint_classic
          || ordered_plus
          || excel_emf
          || excel_drawingml
          || word_inline_document_preview
          || word_inline_wmf
          || word_classic);
      let mut embedded_metafile = (can_replay
        && (powerpoint || word_picture || word_vml_picture || word_inline_emf))
        .then(|| {
          let mut options = extraction_options;
          options.wmf.image_reference = Some(super::metafile::wmf_picture_reference(
            image.metafile_fixed_output_profile,
          ));
          emf_picture?
            .embedded_metafile_drawing(options, super::metafile::OFFICE_REFERENCE_WMF_CONVERSION)
        })
        .flatten();
      if let Some(control) = control_frame
        && let Some(layer) =
          super::metafile::WmfVectorForm::wmf_control(&image, control, extraction_options)
      {
        image.data = Cow::Borrowed(&[]);
        image.metafile_native_size = false;
        image.metafile_drawing = Some(Box::new(layer));
        return PageItem::Image(image);
      }
      // Classic and GetDC-only charts keep TextOut and geometry on one
      // printer grid. Only complete playback can replace a raster backdrop.
      // Preserve the ordinary host fallback when the PDF form is unsupported.
      let mut emf_form = None;
      let mut remaining_mask_pixels = super::metafile::MAX_METAFILE_PIXELS as usize;
      let mut recorded_masks = Vec::new();
      let recording = if placeable
        && can_replay
        && matches!(
          image.metafile_fixed_output_profile,
          common::MetafileFixedOutputProfile::Default
            | common::MetafileFixedOutputProfile::WordVmlEmfPicture
        )
        && let Ok(wmf) = emfsdk::wmf::WmfMetafileRef::from_bytes(&image.data)
        && let Some(recording) = emfsdk_render::MetafileRecording::from_placeable_wmf(
          wmf,
          emfsdk_render::RenderOptions {
            wmf: emfsdk_render::WmfOptions {
              conversion_profile: Some(super::metafile::OFFICE_REFERENCE_WMF_CONVERSION),
              image_reference: Some(super::metafile::wmf_picture_reference(
                image.metafile_fixed_output_profile,
              )),
              ..extraction_options.wmf
            },
            ..extraction_options
          },
        )
        && let Some(form) =
          super::metafile::EmfDrawingForm::placeable(&image, &recording, word_drawingml)
      {
        Some((form, recording.drawing, recording.runs))
      } else if let Some(form) = embedded_metafile.as_ref().and_then(|embedded| {
        super::metafile::EmfDrawingForm::nested_metafile(
          &image,
          emf_picture?,
          embedded,
          word_drawingml,
        )
      }) && let Some(embedded) = embedded_metafile.take()
      {
        Some((form, embedded.recording.drawing, embedded.recording.runs))
      } else if can_replay
        && embedded_metafile.is_none()
        && let Some(source) = emf_picture
        && (has_classic_text || word_vml_picture || word_picture || powerpoint)
        && let Some((drawing, runs)) = source.recorded_text_drawing_with_fonts(
          emfsdk_render::RenderOptions {
            wmf: emfsdk_render::WmfOptions {
              conversion_profile: Some(super::metafile::OFFICE_REFERENCE_EMF_RECORDING),
              ..extraction_options.wmf
            },
            ..extraction_options
          },
          &mut context.printer_fonts,
        )
        && let Some(form) = super::metafile::EmfDrawingForm::new(&image, source, word_drawingml)
      {
        Some((form, drawing, runs))
      } else {
        None
      };
      let recorded = recording.map(|(mut form, drawing, runs)| {
        context.sample_frame(&image, &mut form, &drawing.drawing);
        recorded_masks = recording::prepare(&mut form, &drawing, &runs, &mut remaining_mask_pixels);
        emf_form = Some(form);
        (drawing, runs.into_iter().map(Into::into).collect())
      });
      let recorded_text = recorded.is_some();
      let mut embedded_metafile_frame = None;
      let picture_drawing = recorded.or_else(|| {
        if !ordered_picture && embedded_metafile.is_none() {
          return None;
        }
        let options = emfsdk_render::RenderOptions {
          wmf: emfsdk_render::WmfOptions {
            image_reference: (powerpoint || word_inline_wmf)
              .then(|| super::metafile::wmf_picture_reference(image.metafile_fixed_output_profile)),
            ..extraction_options.wmf
          },
          office: emfsdk_render::OfficePlayback {
            word_vector_pens: word_classic
              || word_inline_wmf
              || excel_drawingml
              || extraction_options.office.word_vector_pens,
            word_logical_font_metrics: true,
            picture_frame: excel_drawingml,
            emf_text_advance_quantization: if excel_drawingml {
              emfsdk_render::EmfTextAdvanceQuantization::Logical
            } else {
              extraction_options.office.emf_text_advance_quantization
            },
            ..extraction_options.office
          },
          ..extraction_options
        };
        if let Some(embedded) = embedded_metafile {
          let [x, y, width, height] = embedded.bounds;
          host_clip.get_or_insert(control_bounds);
          image.x_pt += x * image.width_pt;
          image.y_pt += y * image.height_pt;
          image.width_pt *= width;
          image.height_pt *= height;
          embedded_metafile_frame = Some(embedded.recording.logical_size);
          return Some((
            embedded.recording.drawing,
            embedded
              .recording
              .runs
              .into_iter()
              .map(Into::into)
              .collect(),
          ));
        }
        let drawing = if word_inline_wmf {
          emfsdk_render::extract_word_wmf_text_drawing(&image.data, options)?
        } else if word_inline_document_preview {
          emfsdk_render::extract_word_emf_plus_text_drawing(&image.data, options)?
        } else if excel_control {
          emfsdk_render::extract_office_control_emf_text_drawing(&image.data, options)?
        } else if excel_drawingml || word_classic {
          emfsdk_render::extract_office_emf_text_drawing(&image.data, options)?
        } else if excel_ole {
          emfsdk_render::extract_powerpoint_emf_text_drawing(&image.data, options)?
        } else {
          emfsdk_render::extract_powerpoint_text_drawing(&image.data, options)?
        };
        let runs = extract_runs(options);
        // Relative TextOut depends on converted character cells. Keep
        // the raster fallback if a font could not be realized.
        if word_inline_wmf && runs.iter().any(|run| run.advances.is_none()) {
          return None;
        }
        (drawing.text.len() == runs.len() && (!(excel_emf || word_classic) || !runs.is_empty()))
          .then_some((drawing, runs))
      });
      let (ordered_picture_drawing, semantic_runs) = match picture_drawing {
        Some((drawing, runs)) => (Some(drawing), runs),
        None
          if image.crop != ImageCrop::default()
            || (!image.semantic_metafile_text && image.signature_line.is_none()) =>
        {
          return PageItem::Image(image);
        }
        None => (None, extract_runs(extraction_options)),
      };
      let ordered_picture_text = ordered_picture_drawing.is_some();
      if !recorded_text
        && ordered_plus
        && image.metafile_fixed_output_profile == common::MetafileFixedOutputProfile::Default
        && let Some(drawing) = &ordered_picture_drawing
        && !drawing.text.is_empty()
        && !drawing.drawing.operations.is_empty()
        && semantic_runs
          .iter()
          .all(|run| run.rotation_degrees == 0. && run.advances.is_some())
      {
        emf_form = emf_picture
          .and_then(|source| super::metafile::EmfDrawingForm::new(&image, source, word_drawingml));
      }
      let use_picture_metrics =
        ordered_picture_text && (powerpoint || word_inline_wmf || emf_form.is_some());
      // A cropped PowerPoint WMF still uses the complete recording frame.
      // Expand it once for text and paths together, retaining the visible
      // rectangle as the outer clip. Leave raster fallbacks untouched.
      if image.crop != ImageCrop::default() {
        let crop = image.crop;
        let w = 1.0 - crop.left - crop.right;
        let h = 1.0 - crop.top - crop.bottom;
        if w <= f32::EPSILON || h <= f32::EPSILON {
          return PageItem::Image(image);
        }
        host_clip = intersect_paint_clips(host_clip, Some(control_bounds));
        image.width_pt /= w;
        image.height_pt /= h;
        image.x_pt -= image.width_pt * crop.left;
        image.y_pt -= image.height_pt * crop.top;
        image.crop = ImageCrop::default();
      }
      let mut excel_font_scale =
        (excel_control
          && ordered_picture_drawing.as_ref().is_some_and(|drawing| {
            drawing.drawing.operations.iter().any(|operation| {
              matches!(operation, emfsdk_render::MetafileVectorDraw::Bitmap { .. })
            })
          }))
        .then(|| super::metafile::excel_control_font_scale(&image))
        .flatten();
      if excel_ole && ordered_picture_text {
        host_clip.get_or_insert(control_bounds);
      }
      if excel_drawingml && original_clip_path.is_empty() {
        // Classic drawing commands can extend past the recording's frame.
        // An image without a separate shape contour still has its viewport.
        host_clip.get_or_insert(control_bounds);
      }
      let mut metafile_system_font = false;
      let mut wmf_text_scale = None;
      let mut recording_form = None;
      // Only GDI paths and unrotated cell text share this recording grid.
      // EMF+ curves, DIBs and turned stroke fonts keep their own transforms.
      let powerpoint_gdi = powerpoint
        && image.metafile_fixed_output_profile.is_powerpoint_picture()
        && ordered_picture_drawing.as_ref().is_some_and(|ordered| {
          use emfsdk_render::MetafileVectorDraw as Draw;
          ordered
            .drawing
            .operations
            .iter()
            .all(|op| matches!(op, Draw::Fill { .. } | Draw::Stroke { .. }))
        })
        && semantic_runs
          .iter()
          .all(|run| run.rotation_degrees == 0. && run.advances.is_some());
      let mut powerpoint_emf = None;
      let mut word_emf_form = None;
      let native_picture_transform = ((image.metafile_fixed_output_profile.is_word_emf_picture()
        || ordered_picture_text
        || excel_drawingml
        || control_frame.is_some())
        && (original_clip_path.is_empty() || host_clip.is_some() || excel_drawingml))
        .then(|| {
          let physical = ooxmlsdk_layout::render::emf_wmf::metafile_physical_size(
            &image.data,
            image.content_type.as_deref(),
          );
          let frame = if let Some(form) = &emf_form {
            // Floating VML already clips the recording to its Form BBox.
            // The unsnapped host rectangle would remove the final half-dot
            // on the bottom and right. Keep any explicit contour.
            // Excel uses the picture as the fill of an arbitrary shape.
            // The recording BBox already bounds the image. Preserve the
            // host path instead of replacing it with a second rectangle.
            if original_clip_path.is_empty()
              && image.metafile_fixed_output_profile
                != common::MetafileFixedOutputProfile::WordFloatingVmlEmfPicture
            {
              host_clip.get_or_insert(control_bounds);
            }
            form.frame.size_pt()
          } else if let Some(frame) = embedded_metafile_frame {
            frame.map(|v| v as f32)
          } else if let Some(control) = control_frame {
            host_clip.get_or_insert(control_bounds);
            let form = super::metafile::RecordingForm::from_frame(&image, control);
            recording_form = Some(form);
            form.recording_frame()
          } else if physical.is_none() && use_picture_metrics {
            if word_inline_wmf {
              super::metafile::realize_inline_vml_printer_frame(&mut image);
            }
            let form = super::metafile::RecordingForm::from_wmf(&image, None)?;
            recording_form = Some(form);
            host_clip.get_or_insert(control_bounds);
            if word_inline_wmf {
              form.recording_frame()
            } else {
              form.canvas_pt()
            }
          } else if let Some(physical) = physical
            && powerpoint_gdi
            && let Some(form) = super::metafile::RecordingForm::powerpoint_emf(&image, physical)
          {
            recording_form = Some(form);
            form.recording_frame()
          } else if let Some(physical) = physical {
            if conversion.is_some()
              && (image.metafile_fixed_output_profile
                == common::MetafileFixedOutputProfile::WordInlineEmfObject
                || (word_classic && ordered_picture_text))
              && let Some(form) = super::metafile::EmfForm::new(&image, physical)
            {
              super::metafile::realize_inline_vml_printer_frame(&mut image);
              host_clip.get_or_insert(PaintClipRect {
                x_pt: image.x_pt,
                y_pt: image.y_pt,
                width_pt: image.width_pt,
                height_pt: image.height_pt,
              });
              word_emf_form = Some(form);
            }
            [
              physical.natural_width_px as f32,
              physical.natural_height_px as f32,
            ]
          } else {
            let frame = ooxmlsdk_layout::render::emf_wmf::metafile_text_frame_size(
              &image.data,
              image.content_type.as_deref(),
            )?;
            metafile_system_font = extraction_options
              .wmf
              .conversion_profile
              .and_then(|profile| profile.initial_system_font)
              .is_some()
              && emfsdk_render::wmf_initial_system_text_can_be_lifted(&image.data);
            if include_raster_backdrop_text && !metafile_system_font {
              wmf_text_scale = conversion.and_then(|profile| {
                emfsdk_render::placeable_wmf_text_viewport_scale(&image.data, profile)
              });
            }
            if conversion.is_some()
              && image.metafile_fixed_output_profile
                == common::MetafileFixedOutputProfile::WordInlineWmfObject
            {
              // The PICF character and its print presentation have separate
              // rounding steps. Project the preserved scale product onto the
              // printer before placing both the form and its outer clip.
              super::metafile::realize_inline_vml_printer_frame(&mut image);
              recording_form = wmf_text_scale
                .and_then(|scale| super::metafile::RecordingForm::from_wmf(&image, Some(scale)));
            }
            // Word writes a placeable WMF as a clipped picture form. Preserve
            // that frame while lifting its text, including glyph overhangs.
            host_clip.get_or_insert(PaintClipRect {
              x_pt: image.x_pt,
              y_pt: image.y_pt,
              width_pt: image.width_pt,
              height_pt: image.height_pt,
            });
            frame.map(|v| v as f32)
          };
          // Word offsets floating and inline EMF previews by half a
          // printer dot. The WMF recording already uses the printer origin.
          let paint_offset = if image.metafile_fixed_output_profile
            == common::MetafileFixedOutputProfile::WordFloatingVmlEmfPicture
            || (word_inline_emf && word_inline_document_preview && ordered_picture_text)
          {
            units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI / 2.0
          } else {
            0.0
          };
          let [sx, sy] = word_emf_form
            .map(|form| form.viewport_scale())
            .or_else(|| {
              recording_form
                .filter(|_| use_picture_metrics)
                .map(|form| form.viewport_scale())
            })
            .or_else(|| {
              if powerpoint_classic && ordered_picture_text && emf_form.is_none() {
                powerpoint_emf = super::metafile::EmfForm::new(&image, physical?);
                powerpoint_emf.map(|form| form.viewport_scale())
              } else {
                None
              }
            })
            .or_else(|| control_frame.map(|frame| frame.viewport_scale))
            .unwrap_or([1.0; 2]);
          // Excel embeds a point-sized Form and places the same source
          // coordinates on each page, including text outside the page clip.
          let frame = if excel_drawingml
            && emf_form.is_none()
            && ordered_picture_text
            && let Some(form) =
              physical.and_then(|size| super::metafile::EmfForm::new(&image, size))
          {
            // LOGFONT height uses the vertical device pitch. Excel places
            // glyph outlines on the same horizontal grid as the saved Dx.
            excel_font_scale = Some([form.pixel_aspect(), 1.0]);
            form.source_pt()
          } else {
            word_emf_form.map(|form| form.canvas_pt()).unwrap_or(frame)
          };
          let transform = common::Transform {
            m11: image.width_pt * sx / frame[0],
            m22: image.height_pt * sy / frame[1],
            dx: common::Pt(image.x_pt + paint_offset),
            dy: common::Pt(image.y_pt + paint_offset),
            ..common::Transform::default()
          };
          // GDI realizes character cells on the recording device first; the
          // Word picture then transforms both font axes and all Dx origins.
          // Stretching only the summed string width changes the glyph shape
          // and loses rotated labels under anisotropic picture scaling.
          image.x_pt = 0.0;
          image.y_pt = 0.0;
          image.width_pt = frame[0];
          image.height_pt = frame[1];
          // The picture frame is in its parent's coordinates. Apply it to
          // the whole group before transforming the native EMF layers, not
          // to the residual raster after switching to recording coordinates.
          image.clip_path = &[];
          Some(transform)
        })
        .flatten();
      let control_form = control_frame.and(recording_form);
      let emf_recording = recording_form.is_some_and(super::metafile::RecordingForm::is_emf);
      let record_advances =
        word_inline_wmf || control_form.is_some() || emf_recording || emf_form.is_some();
      let group_clip = host_clip
        .map(|clip| {
          // Apply fractional form coverage only where the viewport extends
          // past the form. An inset background already has its own edge.
          if emf_recording || control_form.is_some_and(|form| form.recording_overflows_form()) {
            common::GroupClip::EvenOddPath(
              metafile_rectangle(clip.x_pt, clip.y_pt, clip.width_pt, clip.height_pt).into(),
            )
          } else {
            clip.into()
          }
        })
        .or_else(|| {
          (excel_drawingml && !original_clip_path.is_empty())
            .then(|| common::GroupClip::EvenOddPath(original_clip_path.into()))
        });
      let localize_signature_ui_text = image
        .signature_line
        .as_ref()
        .is_some_and(|properties| properties.state == common::SignatureLineState::Unsigned);
      let control_interval = |axis, start, extent| {
        control_form.map_or((start, extent), |form| form.interval(axis, start, extent))
      };
      let solid_rects = if include_raster_backdrop_text && !ordered_picture_text {
        ooxmlsdk_layout::render::emf_wmf::extract_metafile_solid_rects_with_options(
          &image.data,
          image.content_type.as_deref(),
          extraction_options,
        )
      } else {
        Vec::new()
      }
      .into_iter()
      .map(|rect| {
        let (x, width) = control_interval(0, rect.x, rect.width);
        let (y, height) = control_interval(1, rect.y, rect.height);
        let color = RgbColor {
          r: rect.color[0],
          g: rect.color[1],
          b: rect.color[2],
        };
        PageItem::Rect(RectItem {
          x_pt: image.x_pt + x * image.width_pt,
          y_pt: image.y_pt + y * image.height_pt,
          width_pt: width * image.width_pt,
          height_pt: height * image.height_pt,
          fill: Some(if control_frame.is_some() {
            RectFill::MetafileBrush(color)
          } else {
            RectFill::Solid {
              color,
              opacity: 1.0,
            }
          }),
          stroke: None,
          stroke_opacity: 1.0,
        })
      })
      .collect::<Vec<_>>();
      let bitmap_layers = if include_raster_backdrop_text && !ordered_picture_text {
        ooxmlsdk_layout::render::emf_wmf::extract_metafile_bitmap_layers_with_options(
          &image.data,
          image.content_type.as_deref(),
          extraction_options,
        )
      } else {
        Vec::new()
      }
      .into_iter()
      .map(|layer| {
        let (x, width) = control_interval(0, layer.x, layer.width);
        let (y, height) = control_interval(1, layer.y, layer.height);
        // PowerPoint encodes the original DIB with the selected print or
        // screen image policy. Keep the source samples until that step.
        let (data, content_type) = if powerpoint_control {
          (
            layer.data,
            super::image::POWERPOINT_METAFILE_DIB_CONTENT_TYPE,
          )
        } else {
          (
            super::image::recompress_metafile_bitmap_png(&layer.data, 75).unwrap_or(layer.data),
            layer.content_type,
          )
        };
        PageItem::Image(ImageItem {
          font_bitmap: None,
          x_pt: image.x_pt + x * image.width_pt,
          y_pt: image.y_pt + y * image.height_pt,
          width_pt: width * image.width_pt,
          height_pt: height * image.height_pt,
          crop: ImageCrop::default(),
          clip_path: &[],
          rotation_deg: 0.0,
          flip_horizontal: layer.flip_horizontal,
          flip_vertical: layer.flip_vertical,
          data: Cow::Owned(data),
          content_type: Some(Cow::Borrowed(content_type)),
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
        })
      })
      .collect::<Vec<_>>();
      let ordered_drawing = ordered_picture_drawing
        .or_else(|| {
          (conversion.is_some() && can_paint_ordered)
            .then(|| {
              emfsdk_render::extract_word_wmf_text_drawing(
                &image.data,
                emfsdk_render::RenderOptions {
                  office: emfsdk_render::OfficePlayback {
                    word_vector_pens: true,
                    ..extraction_options.office
                  },
                  ..extraction_options
                },
              )
            })
            .flatten()
        })
        .filter(|ordered| ordered.text.len() == semantic_runs.len());
      // A recording already includes its last device pixel. Applying the
      // standalone picture size again would shrink glyphs inside the form.
      if ordered_drawing.is_some() && emf_form.is_none() {
        if image.metafile_fixed_output_profile
          == common::MetafileFixedOutputProfile::WordInlineVmlPicture
          && word_emf_form.is_none()
          && recording_form.is_none()
        {
          super::metafile::realize_inline_vml_printer_frame(&mut image);
        }
        if let Some((width, height)) = super::metafile::native_paint_size(&image) {
          image.width_pt = width;
          image.height_pt = height;
        }
      }
      let paint_native_text = include_raster_backdrop_text || ordered_drawing.is_some();
      // Excel clips a saved picture at the worksheet page bounds. Keep
      // its complete Form text when even a blank part of the picture reaches
      // the continuation page. These bounds are in the picture's own space.
      let picture_text_owner =
        ((excel_ole || excel_drawingml) && ordered_picture_text).then_some(PaintClipRect {
          x_pt: image.x_pt,
          y_pt: image.y_pt,
          width_pt: image.width_pt,
          height_pt: image.height_pt,
        });
      let emf_form = emf_form.map(Arc::new);
      let paint_runs = |image: &ImageItem<'doc>,
                        emf_form: Option<&Arc<super::metafile::EmfDrawingForm>>,
                        ordered_drawing: Option<&emfsdk_render::MetafileTextDrawing>,
                        semantic_runs: Vec<ooxmlsdk_layout::render::emf_wmf::MetafileTextRun>,
                        recorded_masks: recording::Masks| {
        let mut stroke_runs = Vec::new();
        let mut masked_runs = recorded_masks.iter().map(|(i, _)| *i).peekable();
        let semantic_runs = semantic_runs
          .into_iter()
          .enumerate()
          .map(|(index, mut run)| {
            use emfsdk_render::MetafileTextSource;
            let placement = ordered_drawing.as_ref().map(|drawing| &drawing.text[index]);
            let source = placement.map_or(MetafileTextSource::TextOut, |item| item.source);
            let emf_origin = emf_form
              .as_ref()
              .map(|form| form.realize_text(&mut run, source));
            if let Some(form) = word_emf_form {
              form.realize_word_text(&mut run);
            } else if let Some(form) = recording_form {
              form.realize_text(&mut run);
              if record_advances && let Some(advances) = &mut run.advances {
                form.realize_advances(advances);
              }
            }
            let clip = ordered_drawing.as_ref().map_or_else(
              || {
                run
                  .clip
                  .filter(|_| powerpoint_control || native_picture_transform.is_some())
              },
              |ordered| {
                ordered.text[index]
                  .clip
                  .filter(|clip| {
                    !emf_form
                      .as_ref()
                      .is_some_and(|form| form.outer_clip == Some(*clip))
                  })
                  .map(|clip| emf_form.as_ref().map_or(clip, |form| form.text_clip(clip)))
              },
            );
            let fully_clipped =
              ordered_picture_text && clip.is_some_and(|[x0, y0, x1, y1]| x0 >= x1 || y0 >= y1);
            let workbook_font_size_pt =
              if let common::MetafileFixedOutputProfile::LegacyExcelContentPreview {
                font_size_twips,
              } = image.metafile_fixed_output_profile
              {
                // Retain the missing-print-presentation fallback. A complete
                // Excel PRINT presentation bypasses this profile and keeps
                // its own LOGFONT/Dx; screen-cache mutations alone do not
                // establish that Word regenerates the editable workbook.
                run.advances = None;
                run.width = None;
                Some(f32::from(font_size_twips) / 20.0)
              } else {
                None
              };
            run.font_family = localized_metafile_ui_font_family(
              run.font_family,
              ui_language,
              localize_signature_ui_text,
            );
            let mut font_size_pt = workbook_font_size_pt
              // A form is scaled on placement. Its internal Tf and Dx can
              // legitimately be below a point even for large, legible text.
              .or_else(|| {
                run.font_size.map(|size| {
                  if emf_origin.is_some() {
                    size
                  } else {
                    size * image.height_pt
                  }
                })
              })
              .unwrap_or(11.0);
            if emf_origin.is_none() || !font_size_pt.is_finite() || font_size_pt <= 0. {
              font_size_pt = font_size_pt.max(1.);
            }
            let horizontal_scale = if use_picture_metrics {
              run.font_width_scale
            } else {
              excel_font_scale.map(|[horizontal, vertical]| {
                font_size_pt *= vertical;
                horizontal / vertical
              })
            };
            let mut metafile_font = if matches!(
              source,
              MetafileTextSource::UnpairedSurrogate(0xd800..=0xdfff)
            ) {
              MetafileFont::UnpairedSurrogate
            } else if metafile_system_font
              || matches!(
                source,
                MetafileTextSource::StockFont(
                  emfsdk::emf::EmrStockObject::SystemFont
                    | emfsdk::emf::EmrStockObject::DeviceDefaultFont
                )
              )
            {
              MetafileFont::StockSystem
            } else if powerpoint
              && ordered_picture_text
              && !matches!(run.font_charset, 0 | 2)
              && run
                .font_family
                .as_deref()
                .is_some_and(|face| face.eq_ignore_ascii_case("MT Extra"))
            {
              // Equation Editor previews with DEFAULT or an unknown charset
              // print MT Extra as a mask over searchable Calibri. Explicit
              // ANSI and SYMBOL records keep the outline face in PowerPoint.
              MetafileFont::BitmapSymbol
            } else {
              MetafileFont::Outline
            };
            if excel_control
              && ordered_picture_text
              && run
                .font_family
                .as_deref()
                .is_some_and(|face| face.eq_ignore_ascii_case("MS Sans Serif"))
            {
              // Excel prints this GDI raster face with Arial metrics. The small
              // recording-device strikes retain their device face name in PDF.
              run.font_family = Some("Arial".into());
              if !run.bold && !run.italic && font_size_pt.round() <= 14.0 {
                font_size_pt = if font_size_pt.round() <= 12.0 {
                  11.0
                } else {
                  13.0
                };
                metafile_font = MetafileFont::MsSansSerif;
              }
            }
            let masked = masked_runs.next_if_eq(&index).is_some();
            let device_text = if fully_clipped {
              false
            } else if masked {
              true
            } else if let Some(form) = powerpoint_emf
              && let Some(strokes) =
                stroke_font::turned_strokes(&run, image, form, font_size_pt, clip)
            {
              stroke_runs.push((index, strokes));
              font_size_pt *= form.pixel_aspect();
              true
            } else {
              false
            };
            if device_text {
              run.font_family = Some("Calibri".into());
              run.advances = None;
              run.width = None;
            }
            PageItem::Text(Box::new(TextItem {
              x_pt: image.x_pt + emf_origin.map_or(run.x * image.width_pt, |origin| origin[0]),
              y_pt: image.y_pt + emf_origin.map_or(run.y * image.height_pt, |origin| origin[1]),
              line_height_pt: (font_size_pt * 1.15).max(1.0),
              wordprocessing_line_metrics: None,
              origin_is_baseline: false,
              line_metrics_participant: true,
              paint_clip: clip.map(|edges| PaintClipRect {
                x_pt: image.x_pt + edges[0] * image.width_pt,
                y_pt: image.y_pt + edges[1] * image.height_pt,
                width_pt: (edges[2] - edges[0]).max(0.0) * image.width_pt,
                height_pt: (edges[3] - edges[1]).max(0.0) * image.height_pt,
              }),
              page_culling_bounds: picture_text_owner,
              text: Cow::Owned(run.text),
              style: TextStyle {
                font_family: run.font_family.map(Cow::Owned),
                font_size_pt,
                horizontal_scale,
                bold: run.bold,
                italic: run.italic,
                // MS-EMF's text records use the current DC text color. Once
                // the text is visibly lifted out of the raster, keep that color
                // for cached content previews as well as ordinary VML pictures.
                // Legacy Excel regenerates text from BIFF, so its existing
                // workbook-owned color policy must not follow the cached EMF.
                color: if native_picture_transform.is_some()
                  || (paint_native_text && workbook_font_size_pt.is_none())
                {
                  RgbColor {
                    r: run.color[0],
                    g: run.color[1],
                    b: run.color[2],
                  }
                } else {
                  RgbColor::default()
                },
                // GDI supplied a character origin for each letter of this
                // string. Optional OpenType ligatures would merge those cells.
                ligatures: (ordered_picture_text && run.advances.is_some())
                  .then(common::OpenTypeLigatures::default),
                semantic_only: !paint_native_text || fully_clipped,
                // The recording DC owns the character advances, including
                // the integer TJ corrections for PowerPoint captions.
                office_text_array: record_advances
                  && (ordered_picture_text || control_form.is_some()),
                metafile_reference_baseline: true,
                emf_text: emf_form.filter(|_| recorded_text).map(|form| {
                  use super::metafile::{EmfTextEncoding, EmfTextFrame};
                  let encoding = if let MetafileTextSource::DriverString { em_size, .. } = source {
                    EmfTextEncoding::Driver { em_size }
                  } else if source == MetafileTextSource::TextOut && run.advances.is_none() {
                    EmfTextEncoding::Ansi
                  } else if run.font_charset == 0
                    && placement.is_none_or(|p| p.glyph_indices.is_none())
                  {
                    EmfTextEncoding::WinAnsi
                  } else {
                    EmfTextEncoding::Unicode
                  };
                  EmfTextFrame {
                    form: Arc::clone(form),
                    encoding,
                    glyph_indices: placement.and_then(|p| p.glyph_indices.clone()),
                    recording_step: placement.and_then(|item| item.recording_step),
                    vertical_advances: placement
                      .and_then(|item| item.vertical_advances.as_deref())
                      .map(|deltas| {
                        deltas
                          .iter()
                          .map(|&dy| form.frame.text_size_pt([0., dy])[1])
                          .collect()
                      }),
                  }
                }),
                metafile_font,
                rotation_deg: run.rotation_degrees,
                bitmap_semantic_text: device_text,
                opacity: if device_text {
                  0.0
                } else {
                  match source {
                    MetafileTextSource::DriverString { alpha, .. } => f32::from(alpha) / 255.,
                    _ => 1.,
                  }
                },
                semantic_character_advances_pt: run.advances.map(|mut advances| {
                  if emf_origin.is_none() {
                    for advance in &mut advances {
                      *advance *= image.width_pt;
                    }
                  }
                  advances.into()
                }),
                ..TextStyle::default()
              },
              rotation_center_pt: None,
              hyperlink_url: None,
              dynamic_field: None,
              form_widget_id: None,
              paragraph_bidi: false,
              word_spacing_pt: 0.0,
              preserve_text_portion: false,
              decoration_span_start_x_pt: None,
              pdf_text_segmentation: common::PdfTextSegmentation::Line,
              source_path: None,
              semantic_target_width_pt: native_picture_transform
                .is_none()
                .then(|| run.width.map(|width| width * image.width_pt))
                .flatten(),
            }))
          })
          .collect::<Vec<_>>();
        recording::Text {
          runs: semantic_runs,
          strokes: stroke_runs,
          masks: recorded_masks,
        }
      };
      let text = paint_runs(
        &image,
        emf_form.as_ref(),
        ordered_drawing.as_ref(),
        semantic_runs,
        recorded_masks,
      );
      if let Some(mut ordered) = ordered_drawing {
        if let Some(form) = recording_form.filter(|_| use_picture_metrics) {
          form.realize_picture(&mut ordered.drawing);
        }
        // All records were validated before emitting any items. Interleave
        // runs with contiguous drawing spans, preserving later overpainting.
        image.data = Cow::Borrowed(&[]);
        image.metafile_native_size = false;
        let group_form = recording_form
          .filter(|_| {
            word_inline_wmf
              && ordered
                .drawing
                .operations
                .iter()
                .any(|op| matches!(op, emfsdk_render::MetafileVectorDraw::Pattern { .. }))
          })
          .map(|form| super::metafile::Recording::WordPattern(form.word_pattern()))
          .or_else(|| emf_form.map(super::metafile::Recording::Emf));
        let picture = recording::Picture {
          image,
          form: group_form,
          fractional_clip: emf_recording,
          transform: native_picture_transform,
          clip: group_clip,
          display_size_pt: excel_drawingml
            .then_some((control_bounds.width_pt, control_bounds.height_pt)),
        };
        return picture.group(ordered, text, &paint_runs, &mut remaining_mask_pixels);
      }
      let semantic_runs = text.runs;
      if semantic_runs.is_empty() && solid_rects.is_empty() && bitmap_layers.is_empty() {
        if control_frame.is_some() {
          let bounds = control_bounds;
          image.x_pt = bounds.x_pt;
          image.y_pt = bounds.y_pt;
          image.width_pt = bounds.width_pt;
          image.height_pt = bounds.height_pt;
          image.clip_path = original_clip_path;
        } else if let Some(transform) = native_picture_transform {
          image.x_pt = transform.dx.0;
          image.y_pt = transform.dy.0;
          image.width_pt *= transform.m11;
          image.height_pt *= transform.m22;
          image.clip_path = original_clip_path;
        }
        return PageItem::Image(image);
      }

      let flatten_native_emf_text = paint_native_text
        && image.signature_line.is_some()
        && image.content_type.as_deref().is_some_and(|content_type| {
          matches!(
            content_type.to_ascii_lowercase().as_str(),
            "image/emf" | "image/x-emf" | "application/emf" | "application/x-emf"
          )
        });
      let host_background = if paint_native_text && image.clip_path.is_empty() {
        image.metafile_background_color.take().map(|color| {
          // The host fill is behind the complete metafile, including lifted
          // cells and text. Leaving it on the residual Image would cover
          // vector rectangles already emitted before that Image.
          // A host fill also disables native-size painting; preserve that
          // decision after transferring the fill to its own first item.
          image.metafile_native_size = false;
          PageItem::Rect(RectItem {
            x_pt: image.x_pt,
            y_pt: image.y_pt,
            width_pt: image.width_pt,
            height_pt: image.height_pt,
            fill: Some(RectFill::Solid {
              color: RgbColor {
                r: color[0],
                g: color[1],
                b: color[2],
              },
              opacity: 1.0,
            }),
            stroke: None,
            stroke_opacity: 1.0,
          })
        })
      } else {
        None
      };
      let mut items = Vec::with_capacity(
        solid_rects.len()
          + bitmap_layers.len()
          + semantic_runs.len()
          + 1
          + usize::from(host_background.is_some()),
      );
      items.extend(host_background);
      items.extend(solid_rects);
      items.extend(bitmap_layers);
      if control_frame.is_some() {
        image.metafile_external_header = None;
      }
      items.push(PageItem::Image(image));
      if let Some([m11, m22]) = wmf_text_scale
        && !semantic_runs.is_empty()
        && (m11 != 1.0 || m22 != 1.0)
      {
        // Word records selected-font WMF text on an integer viewport; its
        // picture form retains the independently sized physical frame.
        // Transform origins, outlines and advances together. The host clip,
        // background and vector prefix already have their own coordinates.
        items.push(PageItem::Group {
          recording: None,
          mask: None,
          clip: None,
          transform: Some(common::Transform {
            m11,
            m22,
            ..common::Transform::default()
          }),
          blend_mode: common::BlendMode::Normal,
          opacity: 1.0,
          flatten_identity: true,
          inherit_text_line_owner: true,
          items: semantic_runs,
        });
      } else {
        items.extend(semantic_runs);
      }
      // Ordinary semantic-only previews and PowerPoint's native WMF controls
      // remain Form XObjects. Word's native unsigned signature-line EMF is a
      // counterexample: fixed output writes its Arial/localized UI labels in
      // the page stream, which also makes their real text styles observable.
      PageItem::Group {
        recording: None,
        mask: None,
        clip: native_picture_transform.and(group_clip),
        transform: native_picture_transform,
        blend_mode: common::BlendMode::Normal,
        opacity: 1.0,
        flatten_identity: flatten_native_emf_text,
        inherit_text_line_owner: native_picture_transform.is_none(),
        items,
      }
    }
    item => item,
  }
}

fn localized_metafile_ui_font_family(
  font_family: Option<String>,
  ui_language: Option<&str>,
  localized_ui_text: bool,
) -> Option<String> {
  let mut font_family = font_family?;
  let simplified_chinese_ui = localized_ui_text
    && ooxmlsdk_layout::localization::canonical_office_locale_tag(ui_language)
      .is_some_and(|locale| locale.eq_ignore_ascii_case("zh-CN") || locale.starts_with("zh-Hans"));
  // Microsoft's localized Windows UI guidance replaces Segoe UI with the
  // locale's UI face; the fixed-output zh-CN signature-line preview uses
  // Microsoft YaHei UI even for the Latin signer/title stored in the EMF.
  if simplified_chinese_ui && font_family.eq_ignore_ascii_case("Segoe UI") {
    font_family = "Microsoft YaHei UI".to_string();
  }
  Some(font_family)
}

fn word_unsigned_signature_line_items<'doc>(
  x_pt: f32,
  y_pt: f32,
  width_pt: f32,
  height_pt: f32,
  properties: &common::SignatureLineProperties<'_>,
  ui_language: Option<&str>,
) -> Vec<PageItem<'doc>> {
  // Word regenerates the provider image instead of replaying its cached EMF.
  // Native PDF and C# Range.EnhMetaFileBits controls retain a 512x256 logical
  // canvas across independent shape axes and modified cached font faces/sizes.
  // The UI font owns its integer GDI cell: Segoe UI(-21) has height30/ascent24;
  // Microsoft YaHei UI(-24) has height31/ascent25. Metadata reserves three
  // rows with eight-pixel gaps/padding, even when only two rows are painted.
  // These are provider-grid measurements, not coordinates fitted to a page.
  let label_font_family =
    localized_metafile_ui_font_family(Some("Segoe UI".to_string()), ui_language, true);
  let (label_em, label_height, label_ascent, label_left, x_left) =
    if label_font_family.as_deref() == Some("Microsoft YaHei UI") {
      (24.0, 31.0, 25.0, 37.0, 19.0)
    } else {
      (21.0, 30.0, 24.0, 35.0, 18.0)
    };
  let signer_top = 256.0 - 8.0 - 3.0 * label_height - 2.0 * 8.0;
  let rule_top = signer_top - 10.0;
  let scale_x = width_pt / 512.0;
  let scale_y = height_pt / 256.0;
  let advance_scale = if scale_y > f32::EPSILON {
    scale_x / scale_y
  } else {
    1.0
  };
  let mut items = Vec::with_capacity(5);
  items.push(PageItem::Rect(RectItem {
    x_pt,
    y_pt,
    width_pt,
    height_pt,
    fill: Some(RectFill::Solid {
      color: RgbColor {
        r: 255,
        g: 255,
        b: 255,
      },
      opacity: 1.0,
    }),
    stroke: None,
    stroke_opacity: 1.0,
  }));
  items.push(PageItem::Rect(RectItem {
    x_pt,
    y_pt: y_pt + rule_top * scale_y,
    width_pt,
    height_pt: 2.0 * scale_y,
    fill: Some(RectFill::Solid {
      color: RgbColor { r: 0, g: 0, b: 0 },
      opacity: 1.0,
    }),
    stroke: None,
    stroke_opacity: 1.0,
  }));

  items.push(word_signature_line_text_item(
    x_pt + x_left * scale_x,
    y_pt + (rule_top - 7.0) * scale_y,
    32.0 * scale_y,
    "X".to_string(),
    Some("Arial".to_string()),
    advance_scale,
  ));
  if let Some(signer) = properties
    .suggested_signer
    .as_deref()
    .filter(|value| !value.is_empty())
  {
    items.push(word_signature_line_text_item(
      x_pt + label_left * scale_x,
      y_pt + (signer_top + label_ascent) * scale_y,
      label_em * scale_y,
      signer.to_string(),
      label_font_family.clone(),
      advance_scale,
    ));
  }
  if let Some(title) = properties
    .suggested_signer_title
    .as_deref()
    .filter(|value| !value.is_empty())
  {
    items.push(word_signature_line_text_item(
      x_pt + label_left * scale_x,
      y_pt + (signer_top + label_height + 8.0 + label_ascent) * scale_y,
      label_em * scale_y,
      title.to_string(),
      label_font_family,
      advance_scale,
    ));
  }
  items
}

fn word_signature_line_text_item<'doc>(
  x_pt: f32,
  baseline_y_pt: f32,
  font_size_pt: f32,
  text: String,
  font_family: Option<String>,
  advance_scale: f32,
) -> PageItem<'doc> {
  PageItem::Text(Box::new(TextItem {
    x_pt,
    y_pt: baseline_y_pt,
    line_height_pt: font_size_pt * 1.15,
    wordprocessing_line_metrics: None,
    origin_is_baseline: false,
    line_metrics_participant: true,
    paint_clip: None,
    page_culling_bounds: None,
    text: Cow::Owned(text),
    style: TextStyle {
      font_family: font_family.map(Cow::Owned),
      font_size_pt,
      metafile_advance_scale: Some(advance_scale),
      metafile_reference_baseline: true,
      opacity: 1.0,
      ..TextStyle::default()
    },
    rotation_center_pt: None,
    hyperlink_url: None,
    dynamic_field: None,
    form_widget_id: None,
    paragraph_bidi: false,
    word_spacing_pt: 0.0,
    preserve_text_portion: false,
    decoration_span_start_x_pt: None,
    pdf_text_segmentation: common::PdfTextSegmentation::Line,
    source_path: None,
    semantic_target_width_pt: None,
  }))
}

fn page_item_from_common<'doc>(
  item: &'doc common::DisplayItem<'static>,
  ui_language: Option<&str>,
  text_metrics: &mut TextMetrics,
  separate_path_fill_and_stroke: bool,
) -> Option<PageItem<'doc>> {
  match item {
    common::DisplayItem::Text(text) => {
      if text.style.hidden {
        // Hidden runs have no printed glyphs, decorations or semantic text.
        // Omit them before coalescing and font preparation, including inside
        // groups. Layout retains ownership of their source positions.
        return None;
      }
      Some(PageItem::Text(Box::new(text_item_from_common(text))))
    }
    common::DisplayItem::Image(image) => Some(image_page_item_from_common(
      image,
      ui_language,
      text_metrics,
    )),
    common::DisplayItem::Group(group) => Some(PageItem::Group {
      recording: None,
      mask: group.mask.as_ref().map(image_item_from_common),
      clip: group.clip.clone(),
      transform: group.transform,
      blend_mode: group.blend_mode,
      opacity: group.opacity,
      flatten_identity: group.flatten_identity,
      inherit_text_line_owner: group.inherit_text_line_owner,
      items: group
        .items
        .iter()
        .filter_map(|item| {
          page_item_from_common(
            item,
            ui_language,
            text_metrics,
            separate_path_fill_and_stroke,
          )
        })
        .collect(),
    }),
    common::DisplayItem::Path(path) => Some(PageItem::Polyline(polyline_from_common(
      path,
      separate_path_fill_and_stroke,
    ))),
    common::DisplayItem::Rect(rect) => Some(PageItem::Rect(rect_item_from_common(rect))),
    common::DisplayItem::Line(line) => Some(PageItem::Line(line_item_from_common(line))),
    common::DisplayItem::LinkArea(link) => Some(PageItem::LinkArea(link_area_from_common(link))),
    common::DisplayItem::Glyphs(_)
    | common::DisplayItem::AnnotationHint(_)
    | common::DisplayItem::Clip(_)
    | common::DisplayItem::Transform(_) => None,
  }
}

fn image_page_item_from_common<'doc>(
  image: &'doc common::ImageItem<'static>,
  ui_language: Option<&str>,
  text_metrics: &mut TextMetrics,
) -> PageItem<'doc> {
  let image = image_item_from_common(image);
  if !image.data.is_empty() {
    return PageItem::Image(image);
  }

  let resource = ooxmlsdk_layout::localization::office_missing_linked_image_resource(ui_language);
  missing_picture_group(
    image,
    resource.text,
    resource.font_family,
    false,
    text_metrics,
  )
}

fn missing_picture_group<'doc>(
  image: ImageItem<'doc>,
  text: &str,
  font_family: &'static str,
  rejected_metafile: bool,
  text_metrics: &mut TextMetrics,
) -> PageItem<'doc> {
  let mut style = missing_picture_text_style(font_family);
  let legacy = image.is_missing_doc_picture();
  let mut clip = PaintClipRect {
    x_pt: image.x_pt,
    y_pt: image.y_pt,
    width_pt: image.width_pt,
    height_pt: image.height_pt,
  };
  let (text_x_pt, text_y_pt, line_height_pt, lines) = if rejected_metafile {
    // The resource is laid out by GDI+ in a ten-dot Tahoma em. The
    // Chinese message uses linked SimSun ink at 110%, retaining Tahoma's
    // margin, baseline and line pitch. The printer uses 600 dots/inch.
    const EM: f32 = 1.2;
    const UNIT: f32 = EM / 2048.;
    const MARGIN: f32 = 341. * UNIT; // round(2048 / 6)
    const BASELINE: f32 = 2049. * UNIT;
    const LINE: f32 = (2049. + 423.) * UNIT;
    clip.x_pt += 3.24;
    clip.y_pt += 0.84;
    clip.width_pt = (clip.width_pt - 4.08).max(0.);
    clip.height_pt = (clip.height_pt - 1.68).max(0.);
    let width = clip.width_pt - 2. * MARGIN;
    let lines = if font_family == "SimSun" {
      const ADVANCE: f32 = 2320. * UNIT; // round(2048 * 1.1 * 1.03)
      style.font_size_pt = EM * 1.1;
      style.metafile_advance_scale = Some(ADVANCE / style.font_size_pt);
      wrap_missing_picture_cjk(text, (width / ADVANCE).floor() as usize)
    } else {
      style = missing_picture_text_style("Tahoma");
      style.font_size_pt = EM;
      style.metafile_advance_scale = Some(1.03);
      wrap_missing_picture_text(text, &style, width, text_metrics)
    };
    style.gdiplus_label = true;
    (clip.x_pt + MARGIN, clip.y_pt + BASELINE, LINE, lines)
  } else {
    let (left, top, right) = if legacy {
      (19.68, 5.04, 0.)
    } else {
      (3.5, 0.84, 1.5)
    };
    let width = (image.width_pt - left - right).max(0.);
    (
      image.x_pt + left,
      image.y_pt + top,
      1.2,
      wrap_missing_picture_text(text, &style, width, text_metrics),
    )
  };
  let mut items = Vec::with_capacity(3);
  items.push(PageItem::Image(image));
  items.extend(
    lines
      .into_iter()
      .enumerate()
      .take_while(|(i, _)| {
        !rejected_metafile
          || (clip.width_pt > 0. && *i as f32 * line_height_pt + 0.36 <= clip.height_pt)
      })
      .map(|(line_index, text)| {
        PageItem::Text(Box::new(TextItem {
          x_pt: text_x_pt,
          y_pt: text_y_pt + line_index as f32 * line_height_pt,
          line_height_pt,
          wordprocessing_line_metrics: None,
          origin_is_baseline: rejected_metafile,
          line_metrics_participant: true,
          paint_clip: Some(clip),
          page_culling_bounds: None,
          text: Cow::Owned(text),
          style: style.clone(),
          rotation_center_pt: None,
          hyperlink_url: None,
          dynamic_field: None,
          form_widget_id: None,
          paragraph_bidi: false,
          word_spacing_pt: 0.0,
          preserve_text_portion: false,
          decoration_span_start_x_pt: None,
          pdf_text_segmentation: common::PdfTextSegmentation::default(),
          source_path: None,
          semantic_target_width_pt: None,
        }))
      }),
  );
  PageItem::Group {
    recording: None,
    mask: None,
    clip: None,
    transform: None,
    blend_mode: common::BlendMode::Normal,
    opacity: 1.0,
    // Office paints the opaque frame directly. A transparency group clips
    // the outer half of a thin border at fractional device positions.
    flatten_identity: legacy || rejected_metafile,
    inherit_text_line_owner: true,
    items,
  }
}

fn missing_picture_text_style(font_family: &'static str) -> TextStyle<'static> {
  TextStyle {
    font_family: Some(Cow::Borrowed(font_family)),
    east_asia_font_family: Some(Cow::Borrowed(font_family)),
    font_size_pt: 1.32,
    line_vertical_alignment: common::LineVerticalAlignment::Top,
    use_windows_font_metrics: true,
    wordprocessingml_font_slots: true,
    pdf_glyph_outlines: true,
    color: RgbColor { r: 0, g: 0, b: 0 },
    opacity: 1.0,
    outline_opacity: 1.0,
    ..TextStyle::default()
  }
}

fn wrap_missing_picture_cjk(mut text: &str, cells: usize) -> Vec<String> {
  let mut lines = Vec::new();
  while let Some((mut end, next)) = text.char_indices().nth(cells.max(1)) {
    // Keep the ideographic full stop with the preceding character.
    if cells > 1
      && next == '。'
      && let Some((last, _)) = text[..end].char_indices().next_back()
    {
      end = last;
    }
    lines.push(text[..end].to_owned());
    text = &text[end..];
  }
  if !text.is_empty() {
    lines.push(text.to_owned());
  }
  lines
}

fn wrap_missing_picture_text(
  text: &str,
  style: &TextStyle<'_>,
  max_width_pt: f32,
  text_metrics: &mut TextMetrics,
) -> Vec<String> {
  if max_width_pt <= f32::EPSILON {
    return Vec::new();
  }
  let mut lines = Vec::new();
  let mut line = String::new();
  for character in text.chars() {
    line.push(character);
    if line.chars().count() > 1 && text_metrics.measure_text(&line, style) > max_width_pt {
      line.pop();
      lines.push(std::mem::take(&mut line));
      line.push(character);
    }
  }
  if !line.is_empty() {
    lines.push(line);
  }
  lines
}

fn paint_group_item<'doc>(
  item: PageItem<'doc>,
  owner: Option<PaintLineOwner>,
  common_line_baseline: Option<f32>,
  page_width_pt: f32,
  text_metrics: &mut TextMetrics,
) -> PaintItem<'doc> {
  match item {
    PageItem::Text(text) => PaintItem::Text(Box::new(PaintText::from_layout_text(
      *text,
      owner,
      common_line_baseline,
      page_width_pt,
      text_metrics,
    ))),
    PageItem::Image(image) => PaintItem::Image(image),
    PageItem::Group {
      recording,
      mask,
      clip,
      transform,
      blend_mode,
      opacity,
      flatten_identity,
      inherit_text_line_owner,
      items,
    } => PaintItem::Group {
      recording,
      mask,
      clip,
      transform,
      blend_mode,
      opacity,
      flatten_identity,
      items: {
        let child_owner = inherit_text_line_owner.then_some(owner).flatten();
        let child_line_baseline = inherit_text_line_owner
          .then_some(common_line_baseline)
          .flatten();
        items
          .into_iter()
          .map(|item| {
            paint_group_item(
              item,
              child_owner,
              child_line_baseline,
              page_width_pt,
              text_metrics,
            )
          })
          .collect()
      },
    },
    PageItem::LinkArea(link_area) => PaintItem::LinkArea(link_area),
    PageItem::Rect(rect) => PaintItem::Rect(rect),
    PageItem::Line(line) => PaintItem::Line(line),
    PageItem::Polyline(polyline) => PaintItem::Polyline(polyline),
  }
}

fn text_item_from_common<'doc>(text: &'doc common::TextRun<'static>) -> TextItem<'doc> {
  TextItem {
    x_pt: text.origin.x.0,
    y_pt: text.origin.y.0,
    line_height_pt: text.line_height.0,
    wordprocessing_line_metrics: text.wordprocessing_line_metrics,
    origin_is_baseline: text.origin_is_baseline,
    line_metrics_participant: text.line_metrics_participant,
    paint_clip: text.paint_clip.map(paint_clip_from_common),
    page_culling_bounds: text.page_culling_bounds.map(paint_clip_from_common),
    text: Cow::Borrowed(text.text.as_ref()),
    style: text_style_from_common(&text.style),
    rotation_center_pt: text.rotation_center.map(|point| (point.x.0, point.y.0)),
    hyperlink_url: text
      .hyperlink_url
      .as_ref()
      .map(|url| Cow::Borrowed(url.as_ref())),
    dynamic_field: text
      .dynamic_field
      .as_ref()
      .map(dynamic_field_borrowed)
      .map(Box::new),
    form_widget_id: text.form_widget_id,
    paragraph_bidi: text.paragraph_bidi,
    word_spacing_pt: text.word_spacing_pt,
    preserve_text_portion: text.preserve_text_portion,
    decoration_span_start_x_pt: text.decoration_span_start_x.map(|start| start.0),
    pdf_text_segmentation: text.pdf_text_segmentation,
    source_path: text.source.as_ref().map(|source| source.path.as_slice()),
    semantic_target_width_pt: None,
  }
}

pub(super) fn image_item_from_common<'doc>(
  image: &'doc common::ImageItem<'static>,
) -> ImageItem<'doc> {
  ImageItem {
    font_bitmap: None,
    x_pt: image.bounds.origin.x.0,
    y_pt: image.bounds.origin.y.0,
    width_pt: image.bounds.size.width.0,
    height_pt: image.bounds.size.height.0,
    crop: image.crop.unwrap_or_default(),
    clip_path: &image.clip_path,
    rotation_deg: image.rotation_degrees,
    flip_horizontal: image.flip_horizontal,
    flip_vertical: image.flip_vertical,
    data: Cow::Borrowed(image.bytes.as_ref()),
    content_type: Some(Cow::Borrowed(image.content_type.as_ref())),
    blip_compression_state: image.blip_compression_state,
    metafile_monochrome_dib_palette_override: image.metafile_monochrome_dib_palette_override,
    metafile_background_color: image.metafile_background_color,
    metafile_external_header: image.metafile_external_header,
    metafile_fixed_output_profile: image.metafile_fixed_output_profile,
    alt_text: image
      .alt_text
      .as_ref()
      .map(|text| Cow::Borrowed(text.as_ref())),
    hyperlink_url: image
      .hyperlink_url
      .as_ref()
      .map(|url| Cow::Borrowed(url.as_ref())),
    semantic_metafile_text: image.semantic_metafile_text,
    metafile_semantic_text_includes_raster_backdrop: image
      .metafile_semantic_text_includes_raster_backdrop,
    signature_line: image
      .signature_line
      .as_ref()
      .map(signature_line_properties_from_common),
    metafile_native_size: image.metafile_native_size,
    metafile_drawing: None,
  }
}

fn signature_line_properties_from_common<'doc>(
  properties: &'doc common::SignatureLineProperties<'static>,
) -> common::SignatureLineProperties<'doc> {
  common::SignatureLineProperties {
    state: properties.state,
    id: properties
      .id
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    provider_id: properties
      .provider_id
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    signing_instructions_set: properties.signing_instructions_set,
    allow_comments: properties.allow_comments,
    show_sign_date: properties.show_sign_date,
    suggested_signer: properties
      .suggested_signer
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    suggested_signer_title: properties
      .suggested_signer_title
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    suggested_signer_email: properties
      .suggested_signer_email
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    signing_instructions: properties
      .signing_instructions
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    additional_xml: properties
      .additional_xml
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    signature_provider_url: properties
      .signature_provider_url
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
  }
}

fn polyline_from_common<'doc>(
  path: &'doc common::PathItem<'static>,
  separate_fill_and_stroke: bool,
) -> PolylineItem<'doc> {
  let x_pt = path.bounds.origin.x.0;
  let y_pt = path.bounds.origin.y.0;
  PolylineItem {
    x_pt,
    y_pt,
    width_pt: path.bounds.size.width.0,
    height_pt: path.bounds.size.height.0,
    points: &path.points,
    commands: &path.commands,
    closed: path.closed,
    fill: &path.fill,
    stroke: path.stroke.as_ref(),
    separate_fill_and_stroke,
  }
}

fn rect_item_from_common<'doc>(rect: &'doc common::RectItem<'static>) -> RectItem<'doc> {
  let fill = match &rect.fill {
    common::Fill::Solid(color) => Some(RectFill::Solid {
      color: rgb(*color),
      opacity: opacity(*color),
    }),
    common::Fill::Gradient(gradient) => Some(RectFill::Gradient(gradient)),
    common::Fill::Pattern(pattern) => Some(RectFill::Pattern(pattern)),
    common::Fill::Texture(texture) => Some(RectFill::Texture(texture)),
    common::Fill::None | common::Fill::Theme(_) | common::Fill::Image { .. } => None,
  };
  RectItem {
    x_pt: rect.bounds.origin.x.0,
    y_pt: rect.bounds.origin.y.0,
    width_pt: rect.bounds.size.width.0,
    height_pt: rect.bounds.size.height.0,
    fill,
    stroke: rect.stroke.as_ref().map(stroke_from_common),
    stroke_opacity: rect
      .stroke
      .as_ref()
      .map_or(1.0, |stroke| opacity(stroke.color)),
  }
}

fn line_item_from_common(line: &common::LineItem<'static>) -> LineItem {
  let line_cap = match line.stroke.cap {
    Some(common::StrokeCap::Round) => PaintLineCap::Round,
    Some(common::StrokeCap::Square) => PaintLineCap::Square,
    Some(common::StrokeCap::Flat) | None => PaintLineCap::Butt,
  };
  LineItem {
    x1_pt: line.start.x.0,
    y1_pt: line.start.y.0,
    x2_pt: line.end.x.0,
    y2_pt: line.end.y.0,
    width_pt: line.stroke.width.0,
    color: rgb(line.stroke.color),
    opacity: opacity(line.stroke.color),
    dash: line
      .stroke
      .resolved_dash()
      .map(|values| values.into_iter().map(|value| value.0).collect()),
    dash_offset: line.stroke.dash_offset.0,
    line_cap,
    kind: match line.kind {
      common::LineKind::Stroke => LineItemKind::Stroke,
      common::LineKind::FilledRect => LineItemKind::FilledRect,
    },
  }
}

fn link_area_from_common<'doc>(link: &'doc common::LinkArea<'static>) -> LinkAreaItem<'doc> {
  LinkAreaItem {
    x_pt: link.bounds.origin.x.0,
    y_pt: link.bounds.origin.y.0,
    width_pt: link.bounds.size.width.0,
    height_pt: link.bounds.size.height.0,
    hyperlink_url: Cow::Borrowed(link.target.as_ref()),
  }
}

fn text_style_from_common<'doc>(style: &'doc common::TextStyle<'static>) -> TextStyle<'doc> {
  TextStyle {
    embedded_fonts: style.embedded_fonts.clone(),
    legacy_excel_header_font_name: style.legacy_excel_header_font_name,
    spreadsheet_semibold: style.spreadsheet_semibold,
    font_family: style
      .font_family
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    high_ansi_font_family: style
      .high_ansi_font_family
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    fallback_font_family: style
      .fallback_font_family
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    high_ansi_fallback_font_family: style
      .high_ansi_fallback_font_family
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    east_asia_fallback_font_family: style
      .east_asia_fallback_font_family
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    complex_fallback_font_family: style
      .complex_fallback_font_family
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    font_family_class: style.font_family_class,
    high_ansi_font_family_class: style.high_ansi_font_family_class,
    east_asia_font_family_class: style.east_asia_font_family_class,
    complex_font_family_class: style.complex_font_family_class,
    east_asia_font_family: style
      .east_asia_font_family
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    drawingml_japanese_font_family: style
      .drawingml_japanese_font_family
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    complex_font_family: style
      .complex_font_family
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    symbol_font_family: style
      .symbol_font_family
      .as_ref()
      .map(|value| Cow::Borrowed(value.as_ref())),
    explicit_symbol_character: style.explicit_symbol_character,
    drawingml_character_bullet: style.drawingml_character_bullet,
    font_size_pt: style.font_size.0,
    complex_font_size_pt: style.complex_font_size.map(|size| size.0),
    layout_font_sizes: style.layout_font_sizes,
    complex_script: style.complex_script,
    right_to_left: style.right_to_left,
    resolved_bidi_level: style.resolved_bidi_level(),
    wordprocessing_simple_latin_glyphs: style.wordprocessing_simple_latin_glyphs,
    wordprocessing_nominal_control_metrics: style.wordprocessing_nominal_control_metrics(),
    kerning_minimum_size_pt: style.kerning_minimum_size.map(|size| size.0),
    ligatures: style.ligatures,
    open_type_features: style.open_type_features,
    horizontal_scale: style.horizontal_scale,
    wordprocessing_font_width_percent: style.wordprocessing_font_width_percent,
    wordprocessing_legacy_font_measurement: style.wordprocessing_legacy_font_measurement,
    wordprocessing_tab_leader: style.wordprocessing_tab_leader,
    semantic_character_advances_pt: style.semantic_character_advances_pt.clone(),
    office_text_array: style.office_text_array,
    powerpoint_device_baseline: style.powerpoint_device_baseline,
    word_chart_text: style.word_chart_text,
    shaping_context: style.shaping_context.clone(),
    kashida_expansions: style.kashida_expansions.clone(),
    wordprocessing_kashida: style.wordprocessing_kashida.clone(),
    character_spacing_pt: style.character_spacing.0,
    baseline_shift_pt: style.baseline_shift.0,
    automatic_escapement_font_size_pt: style.automatic_escapement_font_size.map(|size| size.0),
    automatic_escapement_complex_font_size_pt: style
      .automatic_escapement_complex_font_size
      .map(|size| size.0),
    automatic_escapement_baseline_normalized: style.automatic_escapement_baseline_normalized,
    line_vertical_alignment: style.line_vertical_alignment,
    use_windows_font_metrics: style.use_windows_font_metrics,
    wordprocessingml_font_slots: style.wordprocessingml_font_slots,
    wordprocessingml_complex_numbering: style.wordprocessingml_complex_numbering,
    wordprocessingml_no_break_hyphen: style.wordprocessingml_no_break_hyphen,
    wordprocessingml_literal_soft_hyphen: style.wordprocessingml_literal_soft_hyphen,
    wordprocessingml_bitmap_revisions: style.wordprocessingml_bitmap_revisions.clone(),
    powerpoint_font_mode: style.powerpoint_font_mode,
    powerpoint_arabic_digits: style.powerpoint_arabic_digits,
    spreadsheet_kana_glyph_fallback: style.spreadsheet_kana_glyph_fallback,
    spreadsheet_chart_east_asia_glyph_fallback: style.spreadsheet_chart_east_asia_glyph_fallback,
    spreadsheet_emoji_selector_glyphs: style.spreadsheet_emoji_selector_glyphs,
    spreadsheet_literal_soft_hyphen: style.spreadsheet_literal_soft_hyphen,
    simsun_han_glyph_fallback: style.simsun_han_glyph_fallback,
    wordprocessingml_han_fallback: style.wordprocessingml_han_fallback,
    wordprocessingml_symbol_fallback: style.wordprocessingml_symbol_fallback,
    wordprocessingml_cjk_line_metrics: style.wordprocessingml_cjk_line_metrics,
    wordprocessing_emphasis: style.wordprocessing_emphasis,
    wordprocessingml_font_hint: style.wordprocessingml_font_hint,
    wordprocessingml_resolved_font_slot: style.wordprocessingml_resolved_font_slot,
    wordprocessingml_east_asia_language_is_chinese: style
      .wordprocessingml_east_asia_language_is_chinese,
    wordprocessingml_bidi_language_is_hebrew: style.wordprocessingml_bidi_language_is_hebrew,
    wordprocessingml_bidi_language: style.wordprocessingml_bidi_language.clone(),
    font_charset: style.font_charset,
    high_ansi_font_charset: style.high_ansi_font_charset,
    wordprocessingml_east_asia_font_charset: style.wordprocessingml_east_asia_font_charset,
    complex_font_charset: style.complex_font_charset,
    font_pitch: style.font_pitch,
    high_ansi_font_pitch: style.high_ansi_font_pitch,
    east_asia_font_pitch: style.east_asia_font_pitch,
    complex_font_pitch: style.complex_font_pitch,
    cjk_punctuation_compression_ratio: style.cjk_punctuation_compression_ratio,
    cjk_bracket_compression_ratio: style.cjk_bracket_compression_ratio,
    cjk_quotation_compression_ratio: style.cjk_quotation_compression_ratio,
    wordprocessing_terminal_punctuation: style.wordprocessing_terminal_punctuation,
    wordprocessing_paired_punctuation_em: style.wordprocessing_paired_punctuation_em,
    wordprocessing_upright_run_offset_pt: style.wordprocessing_upright_run_offset_pt,
    wordprocessing_justification_expansion_pt: style
      .wordprocessing_justification_expansion_pt
      .clone(),
    wordprocessingml_punctuation_language: style.wordprocessingml_punctuation_language,
    wordprocessingml_legacy_punctuation_spacing: style.wordprocessingml_legacy_punctuation_spacing,
    wordprocessingml_punctuation_spacing: style.wordprocessingml_punctuation_spacing,
    wordprocessingml_bracket_spacing: style.wordprocessingml_bracket_spacing,
    wordprocessingml_vertical_punctuation: style.wordprocessingml_vertical_punctuation,
    wordprocessingml_balance_single_byte_double_byte_width: style
      .wordprocessingml_balance_single_byte_double_byte_width,
    wordprocessingml_balanced_space_portion: style.wordprocessingml_balanced_space_portion,
    wordprocessingml_balance_with_run_average: style.wordprocessingml_balance_with_run_average,
    wordprocessingml_balance_reference_font_family: style
      .wordprocessingml_balance_single_byte_double_byte_width
      .then_some(
        style
          .wordprocessingml_balance_reference_font_family
          .as_deref(),
      )
      .flatten(),
    pdf_glyph_outlines: style.pdf_glyph_outlines,
    gdiplus_label: false,
    pdf_glyph_outline_options: style.pdf_glyph_outline_options.as_deref().cloned(),
    bold: style.bold,
    italic: style.italic,
    complex_bold: style.complex_bold,
    complex_italic: style.complex_italic,
    underline: style.underline,
    strikethrough: style.strikethrough,
    uppercase: style.uppercase,
    small_caps: style.small_caps,
    small_caps_size_pt: style.small_caps_size.map(|size| size.0),
    hidden: style.hidden,
    semantic_only: style.semantic_only,
    bitmap_semantic_text: false,
    pdf_painted_artifact: style.pdf_painted_artifact,
    metafile_reference_baseline: false,
    emf_text: None,
    metafile_font: MetafileFont::Outline,
    metafile_advance_scale: None,
    rotation_deg: style.rotation_degrees,
    color: rgb(style.color),
    opacity: opacity(style.color),
    outline_color: style.outline_color.map(rgb),
    outline_opacity: style.outline_color.map_or(1.0, opacity),
    outline_width_pt: style.outline_width.0,
    highlight: style.highlight.map(rgb),
    wordprocessing_highlight_limit_pt: style.wordprocessing_highlight_limit_pt,
    wordprocessing_highlight_inset_pt: style.wordprocessing_highlight_inset_pt,
    decoration_end: style.decoration_end,
    underline_color: style.underline_color.map(rgb),
    drawingml_underline: style.drawingml_underline,
  }
}

fn dynamic_field_borrowed<'doc>(
  field: &'doc common::DynamicField<'static>,
) -> common::DynamicField<'doc> {
  match field {
    common::DynamicField::Page { number_format } => common::DynamicField::Page {
      number_format: *number_format,
    },
    common::DynamicField::NumPages { number_format } => common::DynamicField::NumPages {
      number_format: *number_format,
    },
    common::DynamicField::Section { number_format } => common::DynamicField::Section {
      number_format: *number_format,
    },
    common::DynamicField::SectionPages { number_format } => common::DynamicField::SectionPages {
      number_format: *number_format,
    },
    common::DynamicField::Sequence {
      identifier,
      bookmark_name,
      number_format,
    } => common::DynamicField::Sequence {
      identifier: Cow::Borrowed(identifier.as_ref()),
      bookmark_name: bookmark_name
        .as_ref()
        .map(|name| Cow::Borrowed(name.as_ref())),
      number_format: *number_format,
    },
    common::DynamicField::PageRef { bookmark_name } => common::DynamicField::PageRef {
      bookmark_name: Cow::Borrowed(bookmark_name.as_ref()),
    },
    common::DynamicField::StyleRef {
      style_name,
      from_bottom,
    } => common::DynamicField::StyleRef {
      style_name: Cow::Borrowed(style_name.as_ref()),
      from_bottom: *from_bottom,
    },
  }
}

fn frame_kind_name_from_common(kind: &str) -> FollowFrameKind {
  match kind {
    "table" => FollowFrameKind::Table,
    "notes" => FollowFrameKind::Notes,
    _ => FollowFrameKind::Paragraph,
  }
}

fn stroke_from_common(stroke: &common::Stroke<'static>) -> BorderStyle {
  BorderStyle {
    width_pt: stroke.width.0,
    color: rgb(stroke.color),
  }
}

fn rgb(color: common::Color) -> RgbColor {
  RgbColor {
    r: color.r,
    g: color.g,
    b: color.b,
  }
}

fn opacity(color: common::Color) -> f32 {
  f32::from(color.a) / 255.0
}

fn coalesced_writer_text_items<'doc>(
  items: impl IntoIterator<Item = (PageItem<'doc>, Option<PaintLineOwner>)>,
  text_metrics: &mut TextMetrics,
) -> (Vec<PageItem<'doc>>, Vec<Option<PaintLineOwner>>) {
  let items = items.into_iter();
  let mut output: Vec<PageItem<'doc>> = Vec::with_capacity(items.size_hint().0);
  let mut owners = Vec::with_capacity(items.size_hint().0);
  for (item, owner) in items {
    match item {
      PageItem::Text(text) => {
        if let Some(PageItem::Text(previous)) = output.last_mut()
          && same_paint_line_owner(owners.last().copied().flatten(), owner)
          && writer_text_items_coalesce(previous, &text, text_metrics)
        {
          previous.text.to_mut().push_str(&text.text);
          previous.line_height_pt = previous.line_height_pt.max(text.line_height_pt);
          previous.line_metrics_participant |= text.line_metrics_participant;
          continue;
        }
        output.push(PageItem::Text(text));
      }
      PageItem::Image(image) => output.push(PageItem::Image(image)),
      PageItem::Group {
        recording,
        mask,
        clip,
        transform,
        blend_mode,
        opacity,
        flatten_identity,
        inherit_text_line_owner,
        items,
      } => {
        output.push(PageItem::Group {
          recording,
          mask,
          clip,
          transform,
          blend_mode,
          opacity,
          flatten_identity,
          inherit_text_line_owner,
          items,
        });
      }
      PageItem::LinkArea(link_area) => output.push(PageItem::LinkArea(link_area)),
      PageItem::Rect(rect) => output.push(PageItem::Rect(rect)),
      PageItem::Line(line) => output.push(PageItem::Line(line)),
      PageItem::Polyline(polyline) => output.push(PageItem::Polyline(polyline)),
    }
    owners.push(owner);
  }
  (output, owners)
}

fn writer_text_items_coalesce(
  current: &TextItem<'_>,
  next: &TextItem<'_>,
  text_metrics: &mut TextMetrics,
) -> bool {
  if current.pdf_text_segmentation != next.pdf_text_segmentation
    || current.form_widget_id.is_some()
    || next.form_widget_id.is_some()
    || current.preserve_text_portion
    || next.preserve_text_portion
    || current.style.small_caps
    || next.style.small_caps
    // These adjustments are indexed within one portion. Even identical
    // styles would lose the second array or use the wrong terminal offset
    // if we concatenated only the strings.
    || current.style.wordprocessing_justification_expansion_pt.is_some()
    || current.style.wordprocessing_terminal_punctuation.is_some()
    // The display list already positions RTL portions in visual order.
    // Concatenating their logical strings would reverse those portions again.
    || current.style.resolved_bidi_level.is_some_and(|level| level % 2 == 1)
  {
    return false;
  }
  if current.pdf_text_segmentation == common::PdfTextSegmentation::Portion
    && (current.text.contains('\t') || next.text.contains('\t'))
  {
    return false;
  }
  if current.style != next.style
    || current.origin_is_baseline != next.origin_is_baseline
    || current.hyperlink_url != next.hyperlink_url
    || current.dynamic_field != next.dynamic_field
    || current.paragraph_bidi != next.paragraph_bidi
    || (current.word_spacing_pt - next.word_spacing_pt).abs() >= 0.001
    || current.rotation_center_pt != next.rotation_center_pt
    || current.source_path != next.source_path
    || current.decoration_span_start_x_pt != next.decoration_span_start_x_pt
    || (current.y_pt - next.y_pt).abs() >= 0.01
    || (current.line_height_pt - next.line_height_pt).abs() >= 0.01
  {
    return false;
  }
  let current_right = current.x_pt
    + text_metrics.measure_text(&current.text, &current.style)
    + current.text.matches(' ').count() as f32 * current.word_spacing_pt;
  (current_right - next.x_pt).abs() < 0.25
}

fn common_writer_line_baselines(
  items: &[PageItem<'_>],
  owners: &[Option<PaintLineOwner>],
  text_metrics: &mut TextMetrics,
) -> Vec<Option<f32>> {
  let mut line_metrics = HashMap::<(usize, usize), WriterLineMetrics>::default();
  for (item, owner) in items.iter().zip(owners) {
    let Some(owner) = owner else {
      continue;
    };
    if !matches!(
      owner.frame_kind,
      FollowFrameKind::Paragraph | FollowFrameKind::Notes
    ) {
      continue;
    }
    let Some(metrics) = writer_item_line_metrics(item, text_metrics) else {
      continue;
    };
    line_metrics
      .entry((owner.frame_index, owner.line_index))
      .and_modify(|line| line.include(metrics))
      .or_insert(metrics);
  }
  owners
    .iter()
    .map(|owner| {
      let owner = owner.as_ref()?;
      line_metrics
        .get(&(owner.frame_index, owner.line_index))
        .map(|metrics| metrics.baseline_offset_pt())
    })
    .collect()
}

#[derive(Clone, Copy, Debug, Default)]
struct WriterLineMetrics {
  ascent_pt: f32,
  descent_pt: f32,
  resolved_height_pt: f32,
  top_aligned: bool,
}

impl WriterLineMetrics {
  fn include(&mut self, other: Self) {
    self.ascent_pt = self.ascent_pt.max(other.ascent_pt);
    self.descent_pt = self.descent_pt.max(other.descent_pt);
    self.resolved_height_pt = self.resolved_height_pt.max(other.resolved_height_pt);
    self.top_aligned &= other.top_aligned;
  }

  fn baseline_offset_pt(self) -> f32 {
    let content_height_pt = self.ascent_pt + self.descent_pt;
    let extra_leading_pt = (self.resolved_height_pt - content_height_pt).max(0.0);
    self.ascent_pt
      + if self.top_aligned {
        0.0
      } else {
        extra_leading_pt / 2.0
      }
  }
}

fn writer_item_line_metrics(
  item: &PageItem<'_>,
  text_metrics: &mut TextMetrics,
) -> Option<WriterLineMetrics> {
  match item {
    PageItem::Text(text)
      if text.line_metrics_participant
        && !text.style.semantic_only
        && matches!(
          text.style.line_vertical_alignment,
          common::LineVerticalAlignment::Auto | common::LineVerticalAlignment::Baseline
        ) =>
    {
      let normalized_automatic_escapement = text.style.automatic_escapement_font_size_pt.is_some()
        && text.style.automatic_escapement_baseline_normalized;
      let metrics = if normalized_automatic_escapement {
        text_metrics.vertical_metrics_for_text(&text.text, &text.style)
      } else {
        text_metrics.line_vertical_metrics_for_text(&text.text, &text.style)
      };
      let default_baseline_pt = if text.style.use_windows_font_metrics {
        metrics.directwrite_baseline_offset_pt
      } else {
        metrics.leading_above_pt() + metrics.ascent_pt
      };
      let line_shift_pt = if text.style.automatic_escapement_font_size_pt.is_some() {
        0.0
      } else {
        text.style.baseline_shift_pt
      };
      Some(WriterLineMetrics {
        ascent_pt: (default_baseline_pt + line_shift_pt).max(0.0),
        descent_pt: (metrics.line_height_pt() - default_baseline_pt - line_shift_pt).max(0.0),
        resolved_height_pt: text.line_height_pt,
        top_aligned: normalized_automatic_escapement,
      })
    }
    PageItem::Group {
      inherit_text_line_owner: true,
      items,
      ..
    } => items.iter().fold(None, |line, item| {
      let Some(metrics) = writer_item_line_metrics(item, text_metrics) else {
        return line;
      };
      Some(line.map_or(metrics, |mut line: WriterLineMetrics| {
        line.include(metrics);
        line
      }))
    }),
    PageItem::Group { .. } => None,
    PageItem::Text(_)
    | PageItem::Image(_)
    | PageItem::LinkArea(_)
    | PageItem::Rect(_)
    | PageItem::Line(_)
    | PageItem::Polyline(_) => None,
  }
}

impl<'doc> PaintText<'doc> {
  fn from_layout_text(
    mut text: TextItem<'doc>,
    owner: Option<PaintLineOwner>,
    common_line_baseline: Option<f32>,
    page_width_pt: f32,
    text_metrics: &mut TextMetrics,
  ) -> Self {
    let paint_clip = intersect_paint_clips(owner.and_then(|owner| owner.clip), text.paint_clip);
    if let Some(target_width_pt) = text.semantic_target_width_pt {
      let measured_width_pt = text_metrics.measure_text(&text.text, &text.style);
      if measured_width_pt > f32::EPSILON {
        text.style.horizontal_scale = Some((target_width_pt / measured_width_pt).max(0.01));
        text.style.wordprocessing_font_width_percent = None;
      }
    }
    let text_ref = &text;
    let mut glyphs = shaped_pdf_glyphs(
      &text_ref.text,
      &text_ref.style,
      text_ref.word_spacing_pt,
      text_metrics,
    );
    let has_text_warp = text_ref
      .style
      .pdf_glyph_outline_options
      .as_ref()
      .is_some_and(|options| options.text_warp.is_some());
    // Justification and punctuation spacing use logical character cells. Remeasuring
    // those cells at the rounded PDF em (e.g. 13pt -> 12.96pt) shortens every
    // word while retaining the original space expansion, so the line no
    // longer reaches its laid-out right edge. Native Line Services arrays
    // retain the 13pt ideal widths and add space expansion independently.
    // Tracked Word 97 text also keeps its logical advances. Its measurement
    // font can use a 1000-unit em, so keep those widths as shaped.
    // An ordinary Word outline still belongs to the justified text line.
    // Its pen uses the printer em, but its advance uses the document em.
    let independent_outline = word_advances::independent_outline_geometry(&text_ref.style);
    let has_logical_spacing = text_ref.pdf_text_segmentation.is_word_line()
      && (text_ref.word_spacing_pt != 0.0
        || (text_ref.style.character_spacing_pt != 0.0
          && text_ref
            .style
            .wordprocessing_legacy_font_measurement
            .is_some())
        || text_ref
          .style
          .wordprocessing_justification_expansion_pt
          .is_some()
        || ooxmlsdk_layout::fonts::wordprocessingml_punctuation_affects_advances(
          &text_ref.text,
          &text_ref.style,
        ))
      && !text_ref.paragraph_bidi
      && text_ref.style.rotation_deg == 0.0
      && text_ref.style.horizontal_scale.unwrap_or(1.0) == 1.0
      && !independent_outline
      && !text_ref.style.semantic_only
      && text_ref.style.semantic_character_advances_pt.is_none();
    // A ligature cannot use the later one-character Natural-width balancer.
    // Word still positions it with the unrounded document em, independently
    // of the realized PDF font (native 11/11.5/12pt placement arrays). Keep
    // that existing logical owner instead of remeasuring at the paint em.
    let has_word_ligature_positions = text_ref.pdf_text_segmentation.is_word_line()
      && text_ref.style.wordprocessingml_font_slots
      && text_ref.style.layout_font_sizes.is_some_and(|sizes| {
        sizes.primary.0 != text_ref.style.font_size_pt
          || sizes.complex.map(|size| size.0) != text_ref.style.complex_font_size_pt
      })
      && text_ref.style.wordprocessing_kashida.is_none()
      && text_ref.style.rotation_deg == 0.0
      && text_ref.style.horizontal_scale.unwrap_or(1.0) == 1.0
      && !independent_outline
      && !text_ref.style.semantic_only
      && text_ref.style.semantic_character_advances_pt.is_none()
      && glyphs.as_ref().is_some_and(|shaped| {
        shaped.font_runs.iter().any(|run| {
          run.glyphs.iter().any(|glyph| {
            text_ref
              .text
              .get(glyph.text_range.clone())
              .is_some_and(|cluster| cluster.chars().nth(1).is_some())
          })
        })
      });
    let retain_layout_positions =
      has_text_warp || has_logical_spacing || has_word_ligature_positions;
    let layout_glyphs = (retain_layout_positions || text_ref.style.highlight.is_some())
      .then(|| {
        text_layout_glyphs(
          &text_ref.text,
          &text_ref.style,
          text_ref.word_spacing_pt,
          text_metrics,
        )
      })
      .flatten();
    if retain_layout_positions
      && let (Some(paint), Some(layout)) = (glyphs.as_mut(), layout_glyphs.as_ref())
    {
      retain_layout_glyph_positions(
        paint,
        layout,
        text_ref.style.wordprocessingml_font_slots && !has_text_warp,
      );
    }
    let width_pt = glyphs
      .as_ref()
      .map(|run| run.width_pt)
      .unwrap_or_else(|| text_metrics.measure_text(&text_ref.text, &text_ref.style));
    let vertical_metrics = text_metrics.vertical_metrics_for_text(&text_ref.text, &text_ref.style);
    let baseline_y = if text_ref.style.semantic_only || text_ref.style.metafile_reference_baseline {
      // EMF text extraction reports the reference point consumed as the
      // baseline by emfsdk's raster replay. Preserve that exact coordinate
      // instead of applying the surrounding document line-box metrics.
      text_ref.y_pt
    } else if text_ref.origin_is_baseline {
      // Nested table stories can lose their page-level frame owner when a
      // containing shape is flattened. Their formatter already supplied the
      // baseline; a second font ascent would move every glyph below the cell.
      text_ref.y_pt - text_ref.style.baseline_shift_pt
    } else {
      match owner.map(|owner| owner.frame_kind) {
        Some(FollowFrameKind::Table) => text_ref.y_pt - text_ref.style.baseline_shift_pt,
        Some(FollowFrameKind::Paragraph | FollowFrameKind::Notes) | None => {
          let mut centered_offset = || {
            if text_ref.style.use_windows_font_metrics {
              text_metrics.baseline_offset_in_line_with_windows_metrics_for_text(
                &text_ref.text,
                &text_ref.style,
                text_ref.line_height_pt,
              )
            } else {
              text_metrics.baseline_offset_in_line_for_text(
                &text_ref.text,
                &text_ref.style,
                text_ref.line_height_pt,
              )
            }
          };
          let natural_baseline = if text_ref.style.use_windows_font_metrics
            && vertical_metrics.baseline_offset_pt > 0.0
          {
            vertical_metrics.baseline_offset_pt
          } else {
            vertical_metrics.leading_above_pt() + vertical_metrics.ascent_pt
          };
          let natural_height =
            vertical_metrics.line_height_pt() + text_ref.style.baseline_shift_pt.abs();
          let offset = match text_ref.style.line_vertical_alignment {
            common::LineVerticalAlignment::Auto | common::LineVerticalAlignment::Baseline => {
              common_line_baseline
                .map(|baseline| baseline - text_ref.style.baseline_shift_pt)
                .unwrap_or_else(centered_offset)
            }
            common::LineVerticalAlignment::Top => {
              natural_baseline - text_ref.style.baseline_shift_pt
            }
            common::LineVerticalAlignment::Center => centered_offset(),
            common::LineVerticalAlignment::Bottom => {
              (text_ref.line_height_pt - natural_height).max(0.0) + natural_baseline
                - text_ref.style.baseline_shift_pt
            }
          };
          text_ref.y_pt + offset
        }
      }
    };
    let text_box_y_pt =
      baseline_y - vertical_metrics.ascent_pt - vertical_metrics.leading_above_pt();
    let text_box_height_pt = vertical_metrics.line_height_pt();
    let highlight_glyphs = text_ref.style.highlight.and(layout_glyphs);
    let highlight = text_ref.style.highlight.map(|color| {
      let (top_pt, height_pt) = text_ref
        .wordprocessing_line_metrics
        .and_then(|line| {
          wordprocessing_highlight_vertical_bounds(
            text_ref.y_pt,
            line,
            text_ref.style.wordprocessing_highlight_inset_pt,
          )
        })
        .unwrap_or_else(|| {
          text_highlight_vertical_bounds(
            baseline_y,
            vertical_metrics,
            text_ref.style.use_windows_font_metrics,
          )
        });
      PaintRect {
        x_pt: text_ref.x_pt,
        y_pt: top_pt,
        width_pt: highlight_glyphs
          .as_ref()
          .map_or(width_pt, |run| run.width_pt),
        height_pt,
        color,
      }
    });
    let decoration_metrics =
      if text_ref.style.underline && text_ref.style.powerpoint_font_mode.is_shape_text() {
        text_metrics.powerpoint_text_decoration_metrics(&text_ref.style, text_ref.line_height_pt)
      } else if text_ref.style.underline
        && text_ref.wordprocessing_line_metrics.is_some()
        && vertical_metrics.wordprocessingml_cjk_line_metrics
      {
        text_metrics.wordprocessing_cjk_text_decoration_metrics(&text_ref.text, &text_ref.style)
      } else {
        text_metrics.text_decoration_metrics(&text_ref.style)
      };
    let decoration_start_x_pt = text_ref.decoration_span_start_x_pt.unwrap_or(text_ref.x_pt);
    // The OpenType post position is the band's top, not a stroke centre.
    // Word line and Excel GDI controls independently realize that offset on
    // the 600dpi device. Keep it separate from the text baseline's own phase.
    let drawingml_double = text_ref
      .style
      .drawingml_underline
      .is_some_and(common::DrawingmlUnderline::is_double);
    let underline_offset_pt = if drawingml_double
      || text_ref.style.office_text_array
      || text_ref.wordprocessing_line_metrics.is_some()
    {
      ooxmlsdk_layout::units::quantize_points_to_office_print_grid(
        decoration_metrics.underline_offset_pt,
      )
    } else {
      decoration_metrics.underline_offset_pt
    };
    // A tab can paint a decoration on a line with no glyphs. Use the
    // formatter's completed Word baseline, including when proportional
    // spacing belongs below the line and the generic fallback centers it.
    let decoration_baseline = text_ref
      .decoration_span_start_x_pt
      .and(text_ref.wordprocessing_line_metrics)
      .and_then(|line| common::wordprocessing_device::line_baseline(line, text_ref.y_pt))
      .map_or(baseline_y, |baseline| {
        baseline - text_ref.style.baseline_shift_pt
      });
    let underline_baseline = if drawingml_double {
      ooxmlsdk_layout::units::quantize_points_to_office_print_grid(decoration_baseline)
    } else {
      decoration_baseline
    };
    let underline_y_pt = underline_baseline + underline_offset_pt;
    let underline = text_ref.style.underline.then_some(PaintStrokeLine {
      x1_pt: decoration_start_x_pt,
      y1_pt: underline_y_pt,
      x2_pt: text_ref.x_pt + width_pt,
      y2_pt: underline_y_pt,
      width_pt: decoration_metrics.underline_width_pt,
      color: text_ref
        .style
        .underline_color
        .unwrap_or(text_ref.style.color),
    });
    let strikethrough_y_pt = decoration_baseline - decoration_metrics.strikethrough_offset_pt;
    let strikethrough = text_ref.style.strikethrough.then_some(PaintStrokeLine {
      x1_pt: decoration_start_x_pt,
      y1_pt: strikethrough_y_pt,
      x2_pt: text_ref.x_pt + width_pt,
      y2_pt: strikethrough_y_pt,
      width_pt: decoration_metrics.strikethrough_width_pt,
      color: text_ref.style.color,
    });
    let link = text_ref.hyperlink_url.as_ref().map(|_| PaintLink {
      x_pt: text_ref.x_pt,
      y_pt: text_box_y_pt,
      width_pt,
      height_pt: text_box_height_pt,
    });

    let portions = text_paint_portions(
      PaintTextPortionSource {
        text: text_ref,
        baseline_y,
        width_pt,
        page_width_pt,
        clip: paint_clip,
        glyphs: glyphs.map(|run| run.font_runs),
        highlight_glyphs: highlight_glyphs.map(|run| run.font_runs),
        highlight,
        underline,
        strikethrough,
        link,
      },
      text_metrics,
    );

    Self {
      item: text,
      source_frame_index: owner.map(|owner| owner.frame_index),
      source_line_index: owner.map(|owner| owner.line_index),
      baseline_y,
      width_pt,
      portions,
    }
  }
}

struct PaintTextPortionSource<'a, 'doc> {
  text: &'a TextItem<'doc>,
  baseline_y: f32,
  width_pt: f32,
  page_width_pt: f32,
  clip: Option<PaintClipRect>,
  glyphs: Option<PaintGlyphFontRuns>,
  highlight_glyphs: Option<PaintGlyphFontRuns>,
  highlight: Option<PaintRect>,
  underline: Option<PaintStrokeLine>,
  strikethrough: Option<PaintStrokeLine>,
  link: Option<PaintLink>,
}

fn text_paint_portions<'doc>(
  source: PaintTextPortionSource<'_, 'doc>,
  text_metrics: &mut TextMetrics,
) -> Vec<PaintTextPortion> {
  let PaintTextPortionSource {
    text,
    baseline_y,
    width_pt,
    page_width_pt,
    clip,
    glyphs,
    highlight_glyphs,
    highlight,
    underline,
    strikethrough,
    link,
  } = source;
  let ranges = visually_ordered_text_portion_ranges(text);
  let horizontal_scale = text.style.horizontal_scale.unwrap_or(1.0).max(f32::EPSILON);
  let can_move_glyphs =
    glyphs.is_some() && ranges.len() == 1 && ranges[0].1 == (0..text.text.len());
  let mut glyphs = glyphs;
  let mut portions = Vec::with_capacity(ranges.len().max(1));
  let mut x_pt = text.x_pt;
  let mut highlight_x_pt = text.x_pt;
  for (portion_index, (kind, range)) in ranges.into_iter().enumerate() {
    if let Some(native) = text.style.wordprocessing_tab_leader {
      // Each native32-character operation starts on its source device grid;
      // RTL100em rounding applies only to the positions within that operation.
      x_pt = text.x_pt + text.text[..range.start].chars().count() as f32 * native.source_advance_pt;
      highlight_x_pt = x_pt;
    }
    let portion_clip = paint_clip_for_portion(clip, &kind, page_width_pt);
    let portion_glyphs = if can_move_glyphs {
      glyphs.take()
    } else {
      glyphs
        .as_ref()
        .map(|glyphs| glyphs_for_text_range(glyphs, &range))
    };
    let portion_width = portion_glyphs
      .as_ref()
      .map(|glyphs| glyph_runs_visible_width_pt(glyphs, horizontal_scale))
      .unwrap_or_else(|| {
        text_metrics.measure_text(&text.text[range.start..range.end], &text.style)
      });
    let highlight_width = highlight_glyphs.as_ref().map_or(portion_width, |glyphs| {
      if range == (0..text.text.len()) {
        glyph_runs_visible_width_pt(glyphs, horizontal_scale)
      } else {
        glyph_runs_visible_width_pt(&glyphs_for_text_range(glyphs, &range), horizontal_scale)
      }
    });
    let (paints_underline, paints_strike) = match text.style.decoration_end {
      Some(common::TextDecorationEnd::Underline(end)) => (range.start < end, true),
      Some(common::TextDecorationEnd::UnderlineAndStrike(end)) => {
        (range.start < end, range.start < end)
      }
      None => (true, true),
    };
    portions.push(PaintTextPortion {
      kind,
      text_range: range,
      x_pt,
      baseline_y,
      width_pt: portion_width,
      clip: portion_clip,
      glyphs: portion_glyphs.filter(|glyphs| !glyphs.is_empty()),
      highlight: highlight
        .as_ref()
        .map(|rect| paint_rect_for_portion(rect, highlight_x_pt, highlight_width)),
      underline: underline
        .as_ref()
        .filter(|_| paints_underline)
        .map(|line| paint_line_for_portion(line, x_pt, portion_width, portion_index == 0)),
      strikethrough: strikethrough
        .as_ref()
        .filter(|_| paints_strike)
        .map(|line| paint_line_for_portion(line, x_pt, portion_width, portion_index == 0)),
      link: link
        .as_ref()
        .map(|link| paint_link_for_portion(link, x_pt, portion_width)),
    });
    x_pt += portion_width;
    highlight_x_pt += highlight_width;
  }
  if portions.is_empty() {
    let portion_clip = paint_clip_for_portion(clip, &PaintTextPortionKind::Text, page_width_pt);
    portions.push(PaintTextPortion {
      kind: PaintTextPortionKind::Text,
      text_range: 0..text.text.len(),
      x_pt: text.x_pt,
      baseline_y,
      width_pt,
      clip: portion_clip,
      glyphs,
      highlight,
      underline,
      strikethrough,
      link,
    });
  }
  portions
}

fn visually_ordered_text_portion_ranges(text: &TextItem<'_>) -> PaintTextPortionRanges {
  let mut ranges = text_portion_ranges(text);
  if let Some(end) = text
    .style
    .decoration_end
    .map(common::TextDecorationEnd::offset)
    && text.text.is_char_boundary(end)
    && let Some(index) = ranges
      .iter()
      .position(|(_, range)| range.start < end && end < range.end)
  {
    let (kind, range) = &mut ranges[index];
    let tail = (*kind, end..range.end);
    range.end = end;
    ranges.insert(index + 1, tail);
  }
  if text.style.wordprocessing_tab_leader.is_some() {
    return ranges;
  }
  if text
    .style
    .resolved_bidi_level
    .is_some_and(|level| level % 2 == 1)
  {
    // The source ranges remain logical for tagging and ActualText, but their
    // paint origins must follow the visual order resolved by UAX #9 rule L2.
    // This matters when Office's WordLine segmentation isolates a hyphen
    // inside one otherwise directionally uniform RTL text item.
    ranges.reverse();
  }
  ranges
}

fn text_portion_ranges(text: &TextItem<'_>) -> PaintTextPortionRanges {
  if text.text.is_empty() {
    return PaintTextPortionRanges::new();
  }
  if (text.style.office_text_array && text.style.bitmap_semantic_text)
    || text.style.spreadsheet_printer_cells(&text.text)
    || (text.pdf_text_segmentation == common::PdfTextSegmentation::WordGlyphRun
      && !text.text.contains('\t'))
  {
    // The bitmap and its carrier share one operation, including spaces.
    // Word glyph effects likewise retain decorated blanks in each layer.
    let mut ranges = PaintTextPortionRanges::new();
    ranges.push((PaintTextPortionKind::Text, 0..text.text.len()));
    return ranges;
  }
  if let Some(ranges) = office_tab_leader_portion_ranges(text) {
    return ranges;
  }
  if text.dynamic_field.is_some() {
    let mut ranges = PaintTextPortionRanges::new();
    ranges.push((PaintTextPortionKind::Field, 0..text.text.len()));
    return ranges;
  }
  let decorated_edge_space = (text.style.underline || text.style.strikethrough)
    && (text.text.starts_with(char::is_whitespace) || text.text.ends_with(char::is_whitespace));
  let split_decorated_portions =
    text.preserve_text_portion && (text.style.underline || text.style.strikethrough);
  if decorated_edge_space
    && !text.text.contains('\t')
    && text.pdf_text_segmentation != common::PdfTextSegmentation::Portion
    && !split_decorated_portions
  {
    return edge_whitespace_text_portion_ranges(text);
  }
  let split_portions =
    text.pdf_text_segmentation == common::PdfTextSegmentation::Portion || split_decorated_portions;
  if text.pdf_text_segmentation == common::PdfTextSegmentation::Line
    && !split_decorated_portions
    && text.hyperlink_url.is_some()
    && !text.text.contains('\t')
  {
    let mut ranges = PaintTextPortionRanges::new();
    ranges.push((PaintTextPortionKind::Link, 0..text.text.len()));
    return ranges;
  }

  let kind = if text.hyperlink_url.is_some() {
    PaintTextPortionKind::Link
  } else {
    PaintTextPortionKind::Text
  };
  let mut ranges = PaintTextPortionRanges::new();
  let mut start = 0usize;
  let word_line = matches!(
    text.pdf_text_segmentation,
    common::PdfTextSegmentation::WordLine | common::PdfTextSegmentation::WordScriptRuns { .. }
  );
  let push_text = |ranges: &mut PaintTextPortionRanges, start: usize, end: usize| {
    // Leading blanks have their own origin. Spaces after a Western
    // character stay in the same text object, including trailing blanks.
    let mut first = start;
    if word_line && !split_portions {
      while first < end && text.text.as_bytes()[first] == b' ' {
        first += 1;
      }
      if start < first {
        ranges.push((kind, start..first));
      }
    }
    if first < end {
      ranges.push((kind, first..end));
    }
  };
  for (index, ch) in text.text.char_indices() {
    // Word emits each backslash in its own text object, including in paths.
    // Grouping it with a missing glyph changes PDFium's extracted text.
    let isolated = match ch {
      '\t' => Some(PaintTextPortionKind::Tab),
      '-' if text.pdf_text_segmentation == common::PdfTextSegmentation::WordLine => Some(kind),
      '\\' if word_line => Some(kind),
      _ if split_portions && ch.is_whitespace() => None,
      _ => continue,
    };
    push_text(&mut ranges, start, index);
    start = index;
    if let Some(isolated) = isolated {
      start += ch.len_utf8();
      ranges.push((isolated, index..start));
    }
  }
  push_text(&mut ranges, start, text.text.len());
  ranges
}

const OFFICE_TAB_LEADER_PORTION_CHARACTERS: usize = 32;

fn office_tab_leader_portion_ranges(text: &TextItem<'_>) -> Option<PaintTextPortionRanges> {
  if !text.preserve_text_portion {
    return None;
  }
  let mut characters = text.text.chars();
  let fill = characters.next()?;
  if !matches!(fill, '.' | '-' | '_' | '·')
    || characters.clone().count() < OFFICE_TAB_LEADER_PORTION_CHARACTERS
    || !characters.all(|character| character == fill)
  {
    return None;
  }
  // Word fixed output caps a repeated tab-leader text operation at 32
  // characters. Preserve those portion boundaries: besides matching the
  // content stream, PDFium exposes them through segment extraction.
  let kind = if text.hyperlink_url.is_some() {
    PaintTextPortionKind::Link
  } else {
    PaintTextPortionKind::Text
  };
  let mut ranges = PaintTextPortionRanges::new();
  if text
    .style
    .wordprocessing_tab_leader
    .is_some_and(|native| native.paragraph_bidi)
  {
    let mut ends = text
      .text
      .char_indices()
      .map(|(index, _)| index)
      .collect::<Vec<_>>();
    ends.push(text.text.len());
    let mut end = ends.len() - 1;
    while end > 0 {
      let start = end.saturating_sub(OFFICE_TAB_LEADER_PORTION_CHARACTERS);
      ranges.push((kind, ends[start]..ends[end]));
      end = start;
    }
    return Some(ranges);
  }
  let mut start = 0;
  for (character_index, (byte_index, _)) in text.text.char_indices().enumerate() {
    if character_index > 0 && character_index.is_multiple_of(OFFICE_TAB_LEADER_PORTION_CHARACTERS) {
      ranges.push((kind, start..byte_index));
      start = byte_index;
    }
  }
  ranges.push((kind, start..text.text.len()));
  Some(ranges)
}

fn edge_whitespace_text_portion_ranges(text: &TextItem<'_>) -> PaintTextPortionRanges {
  let kind = if text.hyperlink_url.is_some() {
    PaintTextPortionKind::Link
  } else {
    PaintTextPortionKind::Text
  };
  let leading_end = text
    .text
    .char_indices()
    .find_map(|(index, ch)| (!ch.is_whitespace()).then_some(index))
    .unwrap_or(text.text.len());
  let trailing_start = text
    .text
    .char_indices()
    .rev()
    .find_map(|(index, ch)| (!ch.is_whitespace()).then_some(index + ch.len_utf8()))
    .unwrap_or(0);
  let mut ranges = PaintTextPortionRanges::new();
  if leading_end > 0 {
    ranges.push((kind, 0..leading_end));
  }
  // A whitespace-only run has one range. It is both leading and trailing
  // whitespace, but emitting it twice duplicates its advance and decoration.
  if leading_end == text.text.len() {
    return ranges;
  }
  if leading_end < trailing_start {
    ranges.push((kind, leading_end..trailing_start));
  }
  if trailing_start < text.text.len() {
    ranges.push((kind, trailing_start..text.text.len()));
  }
  ranges
}

fn glyphs_for_text_range(glyphs: &[PaintGlyphFontRun], range: &Range<usize>) -> PaintGlyphFontRuns {
  let mut output = PaintGlyphFontRuns::new();
  let mut range_origin_x_pt = None::<f32>;
  let mut excluded_advance_pt = 0.0;
  for run in glyphs {
    let mut x_pt = run.x_offset_pt;
    let mut active = None::<PaintGlyphFontRun>;
    for glyph in &run.glyphs {
      let intersects = glyph.text_range.start < range.end && glyph.text_range.end > range.start;
      if intersects {
        let origin_x_pt = *range_origin_x_pt.get_or_insert(x_pt);
        active
          .get_or_insert_with(|| PaintGlyphFontRun {
            font_face: run.font_face.clone(),
            font_size_pt: run.font_size_pt,
            x_offset_pt: x_pt - origin_x_pt - excluded_advance_pt,
            glyphs: Vec::with_capacity(run.glyphs.len().min(range.len())),
          })
          .glyphs
          .push(glyph.clone());
      } else {
        // A logical source range need not be contiguous in the visual glyph
        // sequence (e.g. an RTL Word line with an LTR punctuation span).
        // Other portions own these omitted advances. Preserve explicit font
        // positioning gaps, but do not charge omitted glyphs a second time.
        if range_origin_x_pt.is_some() {
          excluded_advance_pt += glyph.x_advance * run.font_size_pt;
        }
        if let Some(active) = active.take() {
          output.push(active);
        }
      }
      x_pt += glyph.x_advance * run.font_size_pt;
    }
    if let Some(active) = active {
      output.push(active);
    }
  }
  output
}

fn glyph_runs_visible_width_pt(glyphs: &[PaintGlyphFontRun], horizontal_scale: f32) -> f32 {
  // Paint glyph coordinates are normalized back to the pre-transform text
  // surface so the direct writer can scale their outlines, offsets, and
  // advances exactly once. Portion geometry, however, is page-visible state:
  // highlights, links, decorations, following portions, and unresolved paint
  // definitions all consume the transformed advance.
  glyphs
    .iter()
    .map(|run| {
      run
        .glyphs
        .iter()
        .map(|glyph| glyph.x_advance * run.font_size_pt)
        .sum::<f32>()
    })
    .sum::<f32>()
    * horizontal_scale
}

fn wordprocessing_highlight_vertical_bounds(
  origin_y_pt: f32,
  line: common::WordprocessingLineMetrics,
  inset: f32,
) -> Option<(f32, f32)> {
  // Word paints run shading/highlighting across the completed line's text
  // box, including larger unhighlighted runs or a taller number. Extra auto
  // spacing stays below it; minimum-line leading stays above it. Exact lines
  // use the authored box. Native mixed-size, mark, numbering and spacing
  // controls distinguish all four from an individual font's character cell.
  // Shape/EMF stories without this ordinary Word line owner keep their own
  // existing font-cell policy.
  let top = origin_y_pt + line.bottom_offset_pt - line.height_pt + line.spacing_before_pt;
  let height = line.height_pt - line.spacing_before_pt - line.spacing_after_pt;
  if !(top.is_finite() && height.is_finite() && height > 0.0) {
    return None;
  }
  // Exact line heights can be smaller than two full shadow brushes.
  // Word still paints the rectangle between the two inset endpoints.
  let bottom = height - inset;
  Some((top + inset.min(bottom), (bottom - inset).abs()))
}

fn text_highlight_vertical_bounds(
  baseline_y_pt: f32,
  metrics: TextVerticalMetrics,
  use_windows_font_metrics: bool,
) -> (f32, f32) {
  if use_windows_font_metrics && metrics.baseline_offset_pt > 0.0 {
    // The opaque character cell follows the same metrics as its baseline:
    // TEXTMETRIC tmAscent above it and tmHeight (ascent + descent) in total.
    // Typographic ascent plus half-leading is a different alignment box.
    // Mixing the latter with a Windows baseline displaced WML highlights
    // even when the glyphs themselves were correctly placed. Office PDF
    // body/WPS/group controls corroborate both Calibri and Consolas cells.
    (
      baseline_y_pt - metrics.baseline_offset_pt,
      metrics.windows_line_height_pt(),
    )
  } else {
    (
      baseline_y_pt - metrics.ascent_pt - metrics.leading_above_pt(),
      metrics.line_height_pt(),
    )
  }
}

fn paint_rect_for_portion(rect: &PaintRect, x_pt: f32, width_pt: f32) -> PaintRect {
  PaintRect {
    x_pt,
    width_pt,
    ..*rect
  }
}

fn paint_line_for_portion(
  line: &PaintStrokeLine,
  x_pt: f32,
  width_pt: f32,
  first_portion: bool,
) -> PaintStrokeLine {
  PaintStrokeLine {
    // The final text item can own the decoration of earlier coalesced
    // items. Its first visual portion must retain that carried start.
    x1_pt: if first_portion { line.x1_pt } else { x_pt },
    x2_pt: x_pt + width_pt,
    ..*line
  }
}

fn paint_link_for_portion(link: &PaintLink, x_pt: f32, width_pt: f32) -> PaintLink {
  PaintLink {
    x_pt,
    width_pt,
    ..*link
  }
}

fn paint_clip_for_portion(
  clip: Option<PaintClipRect>,
  kind: &PaintTextPortionKind,
  page_width_pt: f32,
) -> Option<PaintClipRect> {
  let mut clip = clip?;
  if matches!(kind, PaintTextPortionKind::Tab) {
    let paint_right_pt = page_width_pt.max(clip.x_pt + clip.width_pt);
    clip.width_pt = (paint_right_pt - clip.x_pt).max(clip.width_pt);
  }
  Some(clip)
}

#[derive(Clone, Copy, Debug)]
struct PaintLineOwner {
  frame_index: usize,
  line_index: usize,
  frame_kind: FollowFrameKind,
  clip: Option<PaintClipRect>,
}

fn same_paint_line_owner(left: Option<PaintLineOwner>, right: Option<PaintLineOwner>) -> bool {
  match (left, right) {
    (None, None) => true,
    (Some(left), Some(right)) => {
      left.frame_index == right.frame_index
        && left.line_index == right.line_index
        && left.frame_kind == right.frame_kind
    }
    _ => false,
  }
}

fn display_item_paint_owner_origin(item: &common::DisplayItem<'_>) -> Option<(f32, f32)> {
  match item {
    common::DisplayItem::Text(text) => {
      let x_pt = text.origin.x.0;
      let y_pt = text.origin.y.0;
      let degrees = text.style.rotation_degrees;
      if !degrees.is_finite() || degrees.abs() <= f32::EPSILON {
        return Some((x_pt, y_pt));
      }
      let center = text.rotation_center.unwrap_or(text.origin);
      if ![x_pt, y_pt, center.x.0, center.y.0]
        .into_iter()
        .all(f32::is_finite)
      {
        return Some((x_pt, y_pt));
      }

      let normalized = f64::from(degrees).rem_euclid(360.0);
      let signed_degrees = if normalized > 180.0 {
        normalized - 360.0
      } else {
        normalized
      };
      let (sin, cos) = signed_degrees.to_radians().sin_cos();
      let dx = f64::from(x_pt - center.x.0);
      let dy = f64::from(y_pt - center.y.0);
      let transformed = (
        (f64::from(center.x.0) + dx * cos - dy * sin) as f32,
        (f64::from(center.y.0) + dx * sin + dy * cos) as f32,
      );
      if transformed.0.is_finite() && transformed.1.is_finite() {
        Some(transformed)
      } else {
        Some((x_pt, y_pt))
      }
    }
    common::DisplayItem::Glyphs(glyphs) => Some((glyphs.origin.x.0, glyphs.origin.y.0)),
    _ => None,
  }
}

fn table_cell_fragment_order(
  left: &common::FrameFragment,
  right: &common::FrameFragment,
) -> std::cmp::Ordering {
  let left_range = left.item_range.end - left.item_range.start;
  let right_range = right.item_range.end - right.item_range.start;
  left_range.cmp(&right_range).then_with(|| {
    let area = |fragment: &common::FrameFragment| {
      fragment.bounds.map_or(f32::INFINITY, |bounds| {
        bounds.size.width.0 * bounds.size.height.0
      })
    };
    area(left).total_cmp(&area(right))
  })
}

fn table_cell_clip_bounds(
  fragments: &[common::FrameFragment],
  item_index: usize,
  item: &common::DisplayItem<'_>,
) -> Option<common::Rect> {
  // Layout has the exact cell owner before flattening nested rows. A tab
  // leader or hanging text can originate in an adjacent cell, so preserve
  // that explicit clip instead of selecting a neighbor from its origin.
  if let common::DisplayItem::Text(text) = item
    && let Some(clip) = text.paint_clip
  {
    return Some(clip);
  }
  let cell_fragments = || {
    fragments
      .iter()
      .filter(|fragment| fragment.kind == common::FrameFragmentKind::TableCell)
  };
  let origin_match = display_item_paint_owner_origin(item).and_then(|(x_pt, y_pt)| {
    cell_fragments()
      .filter(|fragment| {
        fragment.bounds.is_some_and(|bounds| {
          x_pt + f32::EPSILON >= bounds.origin.x.0
            && x_pt < bounds.origin.x.0 + bounds.size.width.0
            && y_pt + f32::EPSILON >= bounds.origin.y.0
            && y_pt < bounds.origin.y.0 + bounds.size.height.0
        })
      })
      .min_by(|left, right| table_cell_fragment_order(left, right))
  });

  // A rotated baseline can lie exactly on the cell's right/bottom-open edge,
  // as Word's btLr layout does. The page display range remains authoritative
  // in that boundary case. Keep it as a fallback so ordinary and nested-cell
  // ownership continues to prefer the unambiguous physical origin.
  origin_match
    .or_else(|| {
      cell_fragments()
        .filter(|fragment| {
          fragment.item_range.start <= item_index && item_index < fragment.item_range.end
        })
        .min_by(|left, right| table_cell_fragment_order(left, right))
    })
    .and_then(|fragment| fragment.bounds)
}

fn paint_line_owners(
  document: &common::LayoutDocument<'static>,
  page_index: usize,
  items: &[common::DisplayItem<'static>],
) -> Vec<Option<PaintLineOwner>> {
  let item_count = items.len();
  let mut owners = vec![None; item_count];
  for (frame_index, frame) in document
    .frames
    .iter()
    .enumerate()
    .filter(|(_, frame)| frame.page_index == page_index)
  {
    let frame_kind = frame_kind_name_from_common(&frame.kind);
    for (line_index, line) in frame.lines.iter().enumerate() {
      let start = line.item_range.start.min(item_count);
      let end = line.item_range.end.min(item_count);
      // Writer's normal PDF paint path does not clip paragraph text to the
      // line rectangle. Glyph ink and justified terminal blanks may extend
      // into the paragraph margin; SwTextPainter only installs a line clip
      // for an undersized/clipping frame. Table cells are the exception: the
      // cell fragment owns a real print rectangle and clips its inline text.
      for (item_index, owner) in owners.iter_mut().enumerate().take(end).skip(start) {
        if owner.is_none() {
          let clip_bounds = (frame_kind == FollowFrameKind::Table).then(|| {
            // One physical baseline can contain text from several adjacent
            // cells, and a nested table can add another cell hierarchy at
            // that same baseline. Select the narrowest fragment which owns
            // this item, rather than one fragment for the complete line;
            // otherwise the chosen cell clips every sibling's text while
            // leaving it only in the semantic PDF layer.
            // Nested table fragments are folded into their outer table frame,
            // so a same-baseline item can outlive an imprecise flattened item
            // range. Prefer the smallest cell containing its physical paint
            // origin. Rotated text must first move that logical origin into
            // page space; its item range is used only at an open-edge tie.
            table_cell_clip_bounds(&frame.fragments, item_index, &items[item_index])
              .unwrap_or(line.bounds)
          });
          *owner = Some(PaintLineOwner {
            frame_index,
            line_index,
            frame_kind,
            clip: clip_bounds.map(|bounds| PaintClipRect {
              x_pt: bounds.origin.x.0,
              y_pt: bounds.origin.y.0,
              width_pt: bounds.size.width.0,
              height_pt: bounds.size.height.0,
            }),
          });
        }
      }
    }
  }
  owners
}

pub(super) fn paint_item_intersects_page(
  item: &PaintItem<'_>,
  page_width_pt: f32,
  page_height_pt: f32,
) -> bool {
  transformed_item_intersects_page(item, None, page_width_pt, page_height_pt)
}

fn transformed_item_intersects_page(
  item: &PaintItem<'_>,
  transform: Option<&common::Transform>,
  page_width_pt: f32,
  page_height_pt: f32,
) -> bool {
  let Some(bounds) = paint_item_bounds(item) else {
    return true;
  };
  let (left, top, right, bottom) = transform.map_or(bounds, |t| transform_paint_bounds(bounds, t));
  right > 0.0 && bottom > 0.0 && left < page_width_pt && top < page_height_pt
}

fn paint_item_bounds(item: &PaintItem<'_>) -> Option<(f32, f32, f32, f32)> {
  match item {
    PaintItem::Text(text) => {
      let item = &text.item;
      if let Some(bounds) = item.page_culling_bounds {
        return Some((
          bounds.x_pt,
          bounds.y_pt,
          bounds.x_pt + bounds.width_pt,
          bounds.y_pt + bounds.height_pt,
        ));
      }
      let bounds = (
        item.x_pt,
        item.y_pt,
        item.x_pt + text.width_pt,
        item.y_pt + item.line_height_pt,
      );
      if item.style.rotation_deg.abs() <= f32::EPSILON {
        return Some(bounds);
      }
      let (rotation_x, rotation_y) = item.rotation_center_pt.unwrap_or((item.x_pt, item.y_pt));
      Some(rotated_rect_bounds(
        bounds,
        rotation_x,
        rotation_y,
        item.style.rotation_deg,
      ))
    }
    PaintItem::Image(image) => Some((
      image.x_pt,
      image.y_pt,
      image.x_pt + image.width_pt,
      image.y_pt + image.height_pt,
    )),
    PaintItem::Group {
      transform, items, ..
    } => {
      let bounds = items
        .iter()
        .filter_map(paint_item_bounds)
        .reduce(union_paint_bounds)?;
      transform.as_ref().map_or(Some(bounds), |transform| {
        Some(transform_paint_bounds(bounds, transform))
      })
    }
    PaintItem::LinkArea(link_area) => Some((
      link_area.x_pt,
      link_area.y_pt,
      link_area.x_pt + link_area.width_pt,
      link_area.y_pt + link_area.height_pt,
    )),
    PaintItem::Rect(rect) => Some(stroked_bounds(
      rect.x_pt,
      rect.y_pt,
      rect.x_pt + rect.width_pt,
      rect.y_pt + rect.height_pt,
      rect.stroke.map_or(0.0, |stroke| stroke.width_pt),
    )),
    PaintItem::Line(line) => Some(stroked_bounds(
      line.x1_pt.min(line.x2_pt),
      line.y1_pt.min(line.y2_pt),
      line.x1_pt.max(line.x2_pt),
      line.y1_pt.max(line.y2_pt),
      line.width_pt,
    )),
    PaintItem::Polyline(polyline) => Some(stroked_bounds(
      polyline.x_pt,
      polyline.y_pt,
      polyline.x_pt + polyline.width_pt,
      polyline.y_pt + polyline.height_pt,
      polyline.stroke.map_or(0.0, |stroke| stroke.width.0),
    )),
  }
}

// Path bounds describe the centerline. Include its pen before applying
// the group transform, even for a horizontal or vertical line on a page edge.
fn stroked_bounds(
  left: f32,
  top: f32,
  right: f32,
  bottom: f32,
  width: f32,
) -> (f32, f32, f32, f32) {
  let radius = width.max(0.0) * 0.5;
  (left - radius, top - radius, right + radius, bottom + radius)
}

fn union_paint_bounds(
  left: (f32, f32, f32, f32),
  right: (f32, f32, f32, f32),
) -> (f32, f32, f32, f32) {
  (
    left.0.min(right.0),
    left.1.min(right.1),
    left.2.max(right.2),
    left.3.max(right.3),
  )
}

fn transform_paint_bounds(
  (left, top, right, bottom): (f32, f32, f32, f32),
  transform: &common::Transform,
) -> (f32, f32, f32, f32) {
  let transform_point = |x: f32, y: f32| {
    (
      transform.m11 * x + transform.m21 * y + transform.dx.0,
      transform.m12 * x + transform.m22 * y + transform.dy.0,
    )
  };
  let corners = [
    transform_point(left, top),
    transform_point(right, top),
    transform_point(right, bottom),
    transform_point(left, bottom),
  ];
  corners.into_iter().fold(
    (
      f32::INFINITY,
      f32::INFINITY,
      f32::NEG_INFINITY,
      f32::NEG_INFINITY,
    ),
    |bounds, (x, y)| {
      (
        bounds.0.min(x),
        bounds.1.min(y),
        bounds.2.max(x),
        bounds.3.max(y),
      )
    },
  )
}

fn rotated_rect_bounds(
  (left, top, right, bottom): (f32, f32, f32, f32),
  rotation_x: f32,
  rotation_y: f32,
  rotation_deg: f32,
) -> (f32, f32, f32, f32) {
  let angle = rotation_deg.to_radians();
  let corners = [
    rotate_point(left, top, rotation_x, rotation_y, angle),
    rotate_point(right, top, rotation_x, rotation_y, angle),
    rotate_point(right, bottom, rotation_x, rotation_y, angle),
    rotate_point(left, bottom, rotation_x, rotation_y, angle),
  ];
  let mut min_x = f32::INFINITY;
  let mut min_y = f32::INFINITY;
  let mut max_x = f32::NEG_INFINITY;
  let mut max_y = f32::NEG_INFINITY;
  for (x, y) in corners {
    min_x = min_x.min(x);
    min_y = min_y.min(y);
    max_x = max_x.max(x);
    max_y = max_y.max(y);
  }
  (min_x, min_y, max_x, max_y)
}

fn rotate_point(x: f32, y: f32, rotation_x: f32, rotation_y: f32, angle: f32) -> (f32, f32) {
  let dx = x - rotation_x;
  let dy = y - rotation_y;
  (
    rotation_x + dx * angle.cos() - dy * angle.sin(),
    rotation_y + dx * angle.sin() + dy * angle.cos(),
  )
}

pub(super) fn text_emits_glyphs(style: &TextStyle<'_>) -> bool {
  style.semantic_only
    || style.bitmap_semantic_text
    || style.opacity > f32::EPSILON
    || (style.outline_color.is_some()
      && style.outline_width_pt > f32::EPSILON
      && style.outline_opacity > f32::EPSILON)
    || style
      .pdf_glyph_outline_options
      .as_ref()
      .is_some_and(|options| {
        options.semantic_text_overlay
          && matches!(options.fill, Some(common::Fill::Solid(color)) if color.a == 0)
          && options
            .text_warp
            .as_ref()
            .is_some_and(|warp| warp.follow_path.is_some())
      })
}

pub(super) fn text_requires_glyph_outlines(style: &TextStyle<'_>) -> bool {
  // Office's fixed-format writers convert translucent glyphs to paths. This
  // preserves the alpha compositing result without exposing those glyphs as
  // PDF text; both Word's w14:textFill alpha and PowerPoint's DrawingML alpha
  // use that path. Explicit glyph-outline rendering must remain active when
  // the authored fill is `noFill`: the independently visible text outline is
  // still painted as vector glyph geometry. Opaque ordinary text remains real
  // PDF text for search/accessibility.
  !style.semantic_only
    && (style.pdf_glyph_outlines
      // A driver string retains its native text and translucent brush.
      || (style.emf_text.is_none() && style.opacity > f32::EPSILON && style.opacity < 1.0 - f32::EPSILON))
}

/// Preserve laid-out glyph positions independently of the realized paint em.
/// WordArt's deformation source retains the authored layout positions while
/// enclosing the realized outlines. Replacing its advances with the rounded
/// PDF font's advances accumulates a new error
/// inside every XML run. Office size/run-segmentation controls distinguish the
/// two owners; the glyph outlines themselves keep their realized font sizes.
fn retain_layout_glyph_positions(
  paint: &mut PaintGlyphRun,
  layout: &PaintGlyphRun,
  word_printer_offsets: bool,
) {
  let positions = layout
    .font_runs
    .iter()
    .flat_map(|run| {
      let mut x = run.x_offset_pt;
      run.glyphs.iter().map(move |glyph| {
        let position = (run, glyph, x);
        x += glyph.x_advance * run.font_size_pt;
        position
      })
    })
    .collect::<Vec<_>>();
  let compatible = paint
    .font_runs
    .iter()
    .map(|run| run.glyphs.len())
    .sum::<usize>()
    == positions.len()
    && paint
      .font_runs
      .iter()
      .flat_map(|run| run.glyphs.iter().map(move |glyph| (run, glyph)))
      .zip(&positions)
      .all(
        |((paint_run, paint_glyph), (layout_run, layout_glyph, _))| {
          paint_run.font_face.id() == layout_run.font_face.id()
            && paint_glyph.glyph_id == layout_glyph.glyph_id
            && paint_glyph.text_range == layout_glyph.text_range
        },
      );
  // A different shaping topology is not a one-to-one position transfer. Never
  // partially rewrite a run or assign another cluster's placement to a glyph.
  if !compatible {
    return;
  }
  let mut positions = positions.into_iter();
  for run in &mut paint.font_runs {
    let retain_paint_vertical_offsets = word_printer_offsets
      && run.glyphs.iter().any(|glyph| glyph.y_offset != 0.0)
      && run.glyphs.iter().all(|glyph| glyph.y_advance == 0.0)
      && SkrifaFontRef::from_index(run.font_face.data.as_slice(), run.font_face.index)
        .is_ok_and(|face| face.glyf().is_ok() && face.fvar().is_err());
    for (index, glyph) in run.glyphs.iter_mut().enumerate() {
      let (layout_run, layout_glyph, x) = positions.next().expect("glyph counts were checked");
      if index == 0 {
        run.x_offset_pt = x;
      }
      let scale = layout_run.font_size_pt / run.font_size_pt;
      glyph.x_advance = layout_glyph.x_advance * scale;
      glyph.y_advance = layout_glyph.y_advance * scale;
      glyph.x_offset = layout_glyph.x_offset * scale;
      // Source advances still own the logical cell. A Word mark's vertical
      // placement belongs to the realized printer font, independently of it.
      if !retain_paint_vertical_offsets {
        glyph.y_offset = layout_glyph.y_offset * scale;
      }
    }
  }
  paint.width_pt = layout.width_pt;
}

fn text_layout_glyphs(
  text: &str,
  style: &TextStyle<'_>,
  word_spacing_pt: f32,
  text_metrics: &mut TextMetrics,
) -> Option<PaintGlyphRun> {
  let sizes = style.layout_font_sizes?;
  if sizes.primary.0 == style.font_size_pt
    && sizes.complex.map(|size| size.0) == style.complex_font_size_pt
    && style.wordprocessing_legacy_font_measurement.is_none()
  {
    return None;
  }
  // Logical character cells are not the advances remeasured at the rounded
  // output em. Shape at the logical sizes instead
  // of scaling the final width: character spacing, justification and explicit
  // GDI advances are independent of the em, and scripts can use different ems.
  let mut logical_style = style.clone();
  logical_style.font_size_pt = sizes.primary.0;
  logical_style.complex_font_size_pt = sizes.complex.map(|size| size.0);
  logical_style.layout_font_sizes = None;
  shaped_pdf_glyphs(text, &logical_style, word_spacing_pt, text_metrics)
}

fn shaped_pdf_glyphs(
  text: &str,
  style: &TextStyle<'_>,
  word_spacing_pt: f32,
  text_metrics: &mut TextMetrics,
) -> Option<PaintGlyphRun> {
  if let Some(ids) = style
    .emf_text
    .as_ref()
    .and_then(|frame| frame.glyph_indices.as_deref())
  {
    let advances = style.semantic_character_advances_pt.as_deref()?;
    if ids.len() != advances.len() || ids.len() != text.len() {
      return None;
    }
    return nominal_pdf_glyphs(text, style, text_metrics, Some(advances));
  }
  if style.bitmap_semantic_text || style.metafile_font == MetafileFont::UnpairedSurrogate {
    return nominal_pdf_glyphs(text, style, text_metrics, None);
  }
  if style.spreadsheet_printer_cells(text)
    && let Some(advances) = style.semantic_character_advances_pt.as_deref()
    && advances.len() == text.chars().count()
    && let Some(run) = nominal_pdf_glyphs(text, style, text_metrics, Some(advances))
  {
    return Some(run);
  }
  // U+FE0E selects the text presentation of the preceding emoji, but it is
  // not itself a drawable character. Keep it in the semantic source while
  // shaping the base emoji alone so the selector cannot redirect the whole
  // cluster to a symbol fallback face (Pandoc test/command/11113.docx).
  let shaping_text_storage = text
    .strip_suffix('\u{fe0e}')
    .map(|prefix| format!("{prefix}\u{fe0f}"));
  let shaping_text = shaping_text_storage.as_deref().unwrap_or(text);
  let vector_font = style.windows_vector_font();
  let substitute;
  let shaping_style = if vector_font.is_some() {
    substitute = TextStyle {
      font_family: Some(Cow::Borrowed(
        ooxmlsdk_fonts::WindowsVectorFont::OUTLINE_SUBSTITUTE,
      )),
      font_charset: None,
      bold: false,
      italic: false,
      ..style.clone()
    };
    &substitute
  } else {
    style
  };
  let shaped = text_metrics.shape_text(shaping_text, shaping_style)?;
  let semantic_advances = style
    .semantic_character_advances_pt
    .as_deref()
    .filter(|advances| advances.len() == text.chars().count());
  let horizontal_scale = style.horizontal_scale.unwrap_or(1.0).max(f32::EPSILON);
  let mut font_runs = PaintGlyphFontRuns::new();
  let mut x_offset_pt = 0.0;
  let mut last_run = None;
  for glyph in shaped.glyphs {
    let face_key = (glyph.font_index, glyph.font_size_pt.to_bits());
    let part = if style.spreadsheet_emoji_selector_glyphs {
      let previous = last_run
        .filter(|(last_face, _)| *last_face == face_key)
        .and_then(|(_, part)| part);
      spreadsheet_mixed_text_part(text, &glyph.text_range, previous)
    } else {
      None
    };
    let run_key = (face_key, part);
    if last_run != Some(run_key) {
      let mut font_face = shaped.font_faces.get(glyph.font_index)?.clone();
      if vector_font.is_some() {
        font_face.synthetic_bold = style.bold;
        font_face.synthetic_italic = style.italic;
      }
      font_runs.push(PaintGlyphFontRun {
        font_face,
        font_size_pt: glyph.font_size_pt,
        // The surface transform scales the glyph outlines and their paint
        // coordinates. Undo the logical layout scale here so the transform
        // produces exactly the already-scaled advance once, not twice.
        x_offset_pt: x_offset_pt / horizontal_scale,
        glyphs: Vec::new(),
      });
      last_run = Some(run_key);
    }
    let is_word_space = shaping_text
      .get(glyph.text_range.clone())
      .is_some_and(|cluster| cluster.contains(' '));
    let word_spacing_em = if is_word_space {
      word_spacing_pt / glyph.font_size_pt
    } else {
      0.0
    };
    let natural_advance_pt =
      glyph.x_advance_em * glyph.font_size_pt + word_spacing_em * glyph.font_size_pt;
    let advance_pt = semantic_advances
      .and_then(|advances| semantic_advance_for_text_range(text, advances, &glyph.text_range))
      .unwrap_or(natural_advance_pt)
      * style.metafile_advance_scale.unwrap_or(1.0);
    let run = font_runs.last_mut().expect("font run was just pushed");
    let mut painted = PaintGlyph {
      glyph_id: glyph.glyph_id,
      text_range: glyph.text_range,
      x_advance: advance_pt / glyph.font_size_pt / horizontal_scale,
      x_offset: glyph.x_offset_em / horizontal_scale,
      y_offset: glyph.y_offset_em,
      y_advance: glyph.y_advance_em,
      bounds_em: glyph.bounds_em.map(|bounds| PdfGlyphBoundsDiagnostics {
        x_min_em: bounds.x_min_em,
        y_min_em: bounds.y_min_em,
        x_max_em: bounds.x_max_em,
        y_max_em: bounds.y_max_em,
      }),
    };
    let selector = if style.spreadsheet_emoji_selector_glyphs {
      worksheet_emoji_presentation_glyph(text, &mut painted, run)
    } else {
      None
    };
    run.glyphs.push(painted);
    run.glyphs.extend(selector);
    x_offset_pt += advance_pt;
  }
  if shaping_text.len() < text.len()
    && let Some(glyph) = font_runs
      .iter_mut()
      .rev()
      .find_map(|run| run.glyphs.last_mut())
    && glyph.text_range.end == shaping_text.len()
  {
    glyph.text_range.end = text.len();
  }
  for run in &mut font_runs {
    let separate_marks = run
      .glyphs
      .windows(2)
      .any(|pair| pair[0].text_range == pair[1].text_range);
    let printer_offsets = style.wordprocessingml_font_slots
      && style.layout_font_sizes.is_some()
      && run.glyphs.iter().any(|glyph| glyph.y_offset != 0.0)
      && run.glyphs.iter().all(|glyph| glyph.y_advance == 0.0);
    if !separate_marks && !printer_offsets {
      continue;
    }
    let Ok(face) = SkrifaFontRef::from_index(run.font_face.data.as_slice(), run.font_face.index)
    else {
      continue;
    };
    if printer_offsets
      && face.glyf().is_ok()
      && face.fvar().is_err()
      && let Ok(head) = face.head()
    {
      for glyph in &mut run.glyphs {
        glyph.y_offset =
          word_printer_glyph_vertical_offset(glyph.y_offset, run.font_size_pt, head.units_per_em());
      }
    }
    if !separate_marks {
      continue;
    }
    let charmap = face.charmap();
    split_nominal_nonspacing_mark_clusters(
      text,
      &mut run.glyphs,
      style.wordprocessingml_font_slots,
      |character| charmap.map(character).map(|glyph| glyph.to_u32()),
    );
  }
  Some(PaintGlyphRun {
    width_pt: x_offset_pt,
    font_runs,
  })
}

fn worksheet_emoji_presentation_glyph(
  source: &str,
  base: &mut PaintGlyph,
  run: &PaintGlyphFontRun,
) -> Option<PaintGlyph> {
  const SELECTOR: char = '\u{fe0f}';
  let cluster = source.get(base.text_range.clone())?;
  let nominal = cluster.strip_suffix(SELECTOR)?;
  if nominal.chars().count() != 1 || base.x_advance <= 0.0 {
    return None;
  }
  let face = SkrifaFontRef::from_index(run.font_face.data.as_slice(), run.font_face.index).ok()?;
  let selector_glyph = face.charmap().map(SELECTOR)?;
  let end = base.text_range.end;
  let start = end - SELECTOR.len_utf8();
  // Excel emits the first selector in the same text object as the base.
  // It divides that glyph cell at a whole printer dot before positioning
  // any additional selectors in their own operations.
  let dot =
    ooxmlsdk_layout::units::POINTS_PER_INCH / ooxmlsdk_layout::units::OFFICE_FIXED_OUTPUT_DPI;
  let dots = (base.x_advance * run.font_size_pt / dot).round();
  let first_advance = (dots / 2.0).floor() * dot / run.font_size_pt;
  let selector_advance = base.x_advance - first_advance;
  base.text_range.end = start;
  base.x_advance = first_advance;
  Some(PaintGlyph {
    glyph_id: selector_glyph.to_u32(),
    text_range: start..end,
    x_advance: selector_advance,
    x_offset: 0.0,
    y_offset: 0.0,
    y_advance: 0.0,
    bounds_em: None,
  })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpreadsheetMixedTextPart {
  Word,
  Punctuation,
  Space,
  Glyph(usize),
}

fn spreadsheet_mixed_text_part(
  text: &str,
  range: &Range<usize>,
  previous: Option<SpreadsheetMixedTextPart>,
) -> Option<SpreadsheetMixedTextPart> {
  use SpreadsheetMixedTextPart::*;

  // Excel's mixed-font print run writes each emoji cluster and redundant
  // selector as its own object. Letters and punctuation own separate
  // portions, including their trailing blanks, at the edge of a page.
  text.get(range.clone())?.chars().next().map(|character| {
    if character.is_whitespace() {
      match previous {
        Some(Word) => Word,
        Some(Punctuation) => Punctuation,
        _ => Space,
      }
    } else if character.is_alphanumeric() {
      Word
    } else if character.is_ascii_punctuation() {
      Punctuation
    } else {
      Glyph(range.start)
    }
  })
}

fn nominal_pdf_glyphs(
  text: &str,
  style: &TextStyle<'_>,
  text_metrics: &mut TextMetrics,
  advances: Option<&[f32]>,
) -> Option<PaintGlyphRun> {
  // Resolve the nominal carrier once through the existing text/face cache.
  // The visible bitmap owns the ink. Keep the semantic text on one face,
  // including characters absent from the font's nominal repertoire.
  let carrier = text_metrics.shape_text(" ", style)?;
  let face = carrier.font_faces.first()?.clone();
  let size = carrier.glyphs.first()?.font_size_pt;
  let font = SkrifaFontRef::from_index(face.data.as_slice(), face.index).ok()?;
  let charmap = font.charmap();
  let metrics = font.glyph_metrics(SkrifaSize::new(1.0), face.location());
  // Transparent text is still subject to PDF/A's .notdef restriction.
  // Prefer a real replacement cell of the same advance when available.
  // Each missing character keeps its own Unicode mapping on that glyph.
  let replacement = std::cell::LazyCell::new(|| {
    if !style.bitmap_semantic_text {
      return None;
    }
    let width = metrics.advance_width(skrifa::GlyphId::NOTDEF)?;
    // SimSun's missing cell in an Excel text array is a full-width
    // blank. A square preserves the advance but gives an otherwise
    // empty text object ink bounds. Keep the per-CID Unicode mapping.
    if style.office_text_array
      && style.font_family.as_deref() == Some("SimSun")
      && let Some(blank) = charmap.map('\u{3000}')
      && metrics.advance_width(blank) == Some(width)
      && [skrifa::GlyphId::NOTDEF, blank]
        .iter()
        .all(|&glyph| metrics.bounds(glyph).is_some_and(|b| b.x_min == b.x_max))
    {
      return Some(blank);
    }
    ['\u{fffd}', '\u{25a1}']
      .into_iter()
      .filter_map(|c| charmap.map(c))
      .find(|&g| metrics.advance_width(g) == Some(width))
  });
  // ETO_GLYPH_INDEX is pre-shaped in the selected physical font.
  // Preserve one blank semantic cell per glyph, as in the Office PDF.
  let indices = style
    .emf_text
    .as_ref()
    .and_then(|frame| frame.glyph_indices.as_deref());
  let mut width_pt = 0.0;
  let glyphs = text
    .char_indices()
    .enumerate()
    .map(|(index, (start, character))| {
      let code = if advances.is_some() && character < ' ' {
        ' '
      } else {
        character
      };
      let glyph = if let Some(ids) = indices {
        let id = u32::from(ids[index]);
        if id < metrics.glyph_count() {
          skrifa::GlyphId::new(id)
        } else {
          skrifa::GlyphId::NOTDEF
        }
      } else if style.metafile_font == MetafileFont::UnpairedSurrogate {
        skrifa::GlyphId::NOTDEF
      } else {
        charmap
          .map(code)
          .or_else(|| *replacement)
          .unwrap_or(skrifa::GlyphId::NOTDEF)
      };
      let advance = advances.map_or_else(
        || metrics.advance_width(glyph).unwrap_or_default(),
        |a| a[index] / size,
      );
      width_pt += advance * size;
      PaintGlyph {
        glyph_id: glyph.to_u32(),
        text_range: start..start + character.len_utf8(),
        x_advance: advance,
        x_offset: 0.0,
        y_offset: 0.0,
        y_advance: 0.0,
        bounds_em: None,
      }
    })
    .collect();
  Some(PaintGlyphRun {
    width_pt,
    font_runs: std::iter::once(PaintGlyphFontRun {
      font_face: face,
      font_size_pt: size,
      x_offset_pt: 0.0,
      glyphs,
    })
    .collect(),
  })
}

/// Word's final 600-DPI font uses natural positioning, then truncates each
/// vertical glyph displacement to an integer device pixel. Actual DirectWrite
/// return arrays and PDF origins agree for 220 marks across four faces and
/// four sizes. This conversion belongs to the realized paint font, not the
/// ideal measurement font or line baseline. Recover integral design units
/// first so an f32 round trip cannot move an exact device integer below itself.
fn word_printer_glyph_vertical_offset(offset_em: f32, font_size_pt: f32, units: u16) -> f32 {
  if offset_em == 0.0 || units == 0 || !font_size_pt.is_finite() || font_size_pt <= 0.0 {
    return offset_em;
  }
  let ppem = (f64::from(font_size_pt) / 0.12).round();
  let design = (f64::from(offset_em) * f64::from(units)).round();
  let pixels = (design * ppem / f64::from(units)).trunc();
  (pixels * 0.12 / f64::from(font_size_pt)) as f32
}

/// Keep separately painted base and nominal mark glyphs separately extractable.
/// Word maps them independently even in text with multiple attached marks.
/// A shared ActualText span instead gives the mark its base's extraction box.
/// Keep inseparable/ambiguous clusters intact; other producers retain the
/// existing isolated-mark policy.
fn split_nominal_nonspacing_mark_clusters(
  text: &str,
  glyphs: &mut [PaintGlyph],
  wordprocessing: bool,
  mut nominal_glyph: impl FnMut(char) -> Option<u32>,
) {
  let mapping = if wordprocessing {
    NonspacingMarkMapping::Word
  } else {
    NonspacingMarkMapping::Isolated
  };
  split_nonspacing_mark_clusters(text, glyphs, mapping, |marks, glyph_id| {
    marks.chars().next().and_then(&mut nominal_glyph) == Some(glyph_id)
  });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NonspacingMarkMapping {
  Isolated,
  Word,
  Spreadsheet,
}

fn spreadsheet_mark_cluster_base(character: char) -> bool {
  use unicode_script::{Script, UnicodeScript};
  character.is_alphabetic() && matches!(character.script(), Script::Arabic | Script::Hebrew)
}

fn split_spreadsheet_mark_clusters(items: &mut [PaintItem<'_>]) {
  for item in items {
    match item {
      PaintItem::Text(text) if text.item.text.chars().any(spreadsheet_mark_cluster_base) => {
        for run in text
          .portions
          .iter_mut()
          .flat_map(|portion| portion.glyphs.iter_mut().flatten())
        {
          if !run
            .glyphs
            .windows(2)
            .any(|pair| pair[0].text_range == pair[1].text_range)
          {
            continue;
          }
          let Ok(face) =
            SkrifaFontRef::from_index(run.font_face.data.as_slice(), run.font_face.index)
          else {
            continue;
          };
          let Ok(gdef) = face.gdef() else {
            continue;
          };
          let Some(Ok(classes)) = gdef.glyph_class_def() else {
            continue;
          };
          // GSUB mark variants and ligatures retain their GDEF class when
          // they have no nominal cmap entry. Excel maps their separate
          // glyph origins. Prepare these ranges before font auditing and
          // serialization so both consume the same text ownership.
          split_nonspacing_mark_clusters(
            &text.item.text,
            &mut run.glyphs,
            NonspacingMarkMapping::Spreadsheet,
            |_, glyph_id| classes.get(skrifa::GlyphId::new(glyph_id)) == 3,
          );
        }
      }
      PaintItem::Group { items, .. } => split_spreadsheet_mark_clusters(items),
      _ => {}
    }
  }
}

fn split_nonspacing_mark_clusters(
  text: &str,
  glyphs: &mut [PaintGlyph],
  mapping: NonspacingMarkMapping,
  mut is_mark_glyph: impl FnMut(&str, u32) -> bool,
) {
  let categories = CodePointMapData::<GeneralCategory>::new();
  let nonspacing = |character| categories.get(character) == GeneralCategory::NonspacingMark;
  if mapping == NonspacingMarkMapping::Isolated
    && text
      .chars()
      .filter(|&character| nonspacing(character))
      .take(2)
      .count()
      != 1
  {
    return;
  }
  let mut start = 0;
  while start + 1 < glyphs.len() {
    if glyphs[start].text_range != glyphs[start + 1].text_range {
      start += 1;
      continue;
    }
    let cluster_range = glyphs[start].text_range.clone();
    let mut end = start + 2;
    while end < glyphs.len() && glyphs[end].text_range == cluster_range {
      end += 1;
    }
    if end - start == 2
      && let Some(cluster) = text.get(cluster_range.clone())
    {
      let Some((base_start, base)) = cluster.char_indices().find(|(_, ch)| !nonspacing(*ch)) else {
        start = end;
        continue;
      };
      let base_end = base_start + base.len_utf8();
      let mark_range = if base_start == 0 {
        base_end..cluster.len()
      } else if base_end == cluster.len() {
        0..base_start
      } else {
        start = end;
        continue;
      };
      let marks = &cluster[mark_range.clone()];
      let mut scalars = marks.chars();
      if let Some(mark) = scalars.next()
        && nonspacing(mark)
        && base.is_alphabetic()
        && (if mapping == NonspacingMarkMapping::Spreadsheet {
          spreadsheet_mark_cluster_base(base) && scalars.all(nonspacing)
        } else {
          scalars.next().is_none()
        })
        && let Some(mark_index) = glyphs[start..end]
          .iter()
          .position(|glyph| glyph.x_advance.abs() <= 1.0e-4 && is_mark_glyph(marks, glyph.glyph_id))
        && glyphs[start + 1 - mark_index].x_advance > 1.0e-4
        && !is_mark_glyph(marks, glyphs[start + 1 - mark_index].glyph_id)
        && (mapping != NonspacingMarkMapping::Word
          || !mark_overlaps_replacement_cluster(text, glyphs, start..end, mark_index, mark))
      {
        let origin = cluster_range.start;
        glyphs[start + mark_index].text_range = origin + mark_range.start..origin + mark_range.end;
        glyphs[start + 1 - mark_index].text_range = origin + base_start..origin + base_end;
      }
    }
    start = end;
  }
}

/// A neighboring inseparable cluster exposes replacement text over its whole
/// advance. A nominal mark over that rectangle can be mistaken for the same
/// mark in the replacement (Poppler TextBlock::coalesce removes overlapping
/// suffixes). Keep this mark with its own base so both source occurrences
/// remain extractable. Ordinary separated marks need no replacement span.
/// Only neighboring clusters are examined; no paragraph-wide pair search.
fn mark_overlaps_replacement_cluster(
  text: &str,
  glyphs: &[PaintGlyph],
  cluster: Range<usize>,
  mark_index: usize,
  mark: char,
) -> bool {
  let mark_x = glyphs[cluster.start..cluster.start + mark_index]
    .iter()
    .map(|glyph| glyph.x_advance)
    .sum::<f32>()
    + glyphs[cluster.start + mark_index].x_offset;
  for before in [true, false] {
    let neighbor = if before {
      let Some(last) = cluster.start.checked_sub(1) else {
        continue;
      };
      let range = &glyphs[last].text_range;
      let start = glyphs[..last]
        .iter()
        .rposition(|glyph| glyph.text_range != *range)
        .map_or(0, |index| index + 1);
      start..cluster.start
    } else {
      let Some(first) = glyphs.get(cluster.end) else {
        continue;
      };
      let count = glyphs[cluster.end..]
        .iter()
        .take_while(|glyph| glyph.text_range == first.text_range)
        .count();
      cluster.end..cluster.end + count
    };
    let Some(source) = text.get(glyphs[neighbor.start].text_range.clone()) else {
      continue;
    };
    // A previously visited pair that still shares its source range was kept
    // as replacement text, possibly because it overlaps the cluster before
    // it. Include it so a chain of overlapping marks remains lossless. A
    // following ordinary pair has not been visited and can still be split.
    let scalars = source.chars().count();
    if !source.contains(mark) || scalars < 2 || (!before && scalars == 2 && neighbor.len() == 2) {
      continue;
    }
    let mut pen = if before {
      -glyphs[neighbor.clone()]
        .iter()
        .map(|glyph| glyph.x_advance)
        .sum::<f32>()
    } else {
      glyphs[cluster.clone()]
        .iter()
        .map(|glyph| glyph.x_advance)
        .sum::<f32>()
    };
    let mut left = f32::INFINITY;
    let mut right = f32::NEG_INFINITY;
    for glyph in &glyphs[neighbor] {
      let x = pen + glyph.x_offset;
      left = left.min(x);
      right = right.max(x + glyph.x_advance);
      pen += glyph.x_advance;
    }
    if left <= mark_x && mark_x <= right {
      return true;
    }
  }
  false
}

fn semantic_advance_for_text_range(
  text: &str,
  advances: &[f32],
  range: &Range<usize>,
) -> Option<f32> {
  let mut total = 0.0;
  let mut matched = false;
  for ((byte_index, _), advance) in text.char_indices().zip(advances) {
    if byte_index >= range.start && byte_index < range.end {
      total += advance;
      matched = true;
    }
  }
  (matched && total.is_finite()).then_some(total)
}

#[cfg(test)]
mod tests {
  #[test]
  fn missing_picture_wrap_keeps_the_final_stop_with_the_last_character() {
    use super::wrap_missing_picture_cjk as wrap;
    assert_eq!(wrap("无法显示该图片。", 7), ["无法显示该图", "片。"]);
    assert_eq!(wrap("图片。", 0), ["图", "片", "。"]);
    assert_eq!(wrap("图片。", usize::MAX), ["图片。"]);
  }

  #[test]
  fn page_edge_culling_preserves_the_visible_part_of_a_path_stroke() {
    let stroke = super::common::Stroke {
      width: super::common::Pt(4.0),
      ..Default::default()
    };
    let visible = |y_pt, pen| {
      let item = super::PaintItem::Polyline(super::PolylineItem {
        x_pt: 0.0,
        y_pt,
        width_pt: 100.0,
        height_pt: 0.0,
        points: &[],
        commands: &[],
        closed: false,
        fill: &super::common::Fill::None,
        stroke: pen,
        separate_fill_and_stroke: false,
      });
      super::paint_item_intersects_page(&item, 100.0, 80.0)
    };
    assert!(visible(-1.0, Some(&stroke)));
    assert!(visible(80.0, Some(&stroke)));
    assert!(!visible(-2.0, Some(&stroke)));
    assert!(!visible(80.0, None));
  }

  #[test]
  fn clipped_picture_children_use_page_space_for_culling() {
    let item = super::PaintItem::Rect(super::RectItem {
      x_pt: 600.0,
      y_pt: 10.0,
      width_pt: 4.0,
      height_pt: 20.0,
      fill: None,
      stroke: None,
      stroke_opacity: 1.0,
    });
    let mut transform = super::common::Transform {
      m11: 0.5,
      m22: 0.5,
      dx: super::common::Pt(115.0),
      ..Default::default()
    };
    assert!(!super::paint_item_intersects_page(&item, 595.0, 842.0));
    assert!(super::transformed_item_intersects_page(
      &item,
      Some(&transform),
      595.0,
      842.0
    ));
    transform.dx = super::common::Pt(300.0);
    assert!(!super::transformed_item_intersects_page(
      &item,
      Some(&transform),
      595.0,
      842.0
    ));
  }

  #[test]
  fn logical_glyph_slice_excludes_other_portions_but_keeps_position_gaps() {
    let mut metrics = TextMetrics::new();
    let style = super::TextStyle {
      font_family: Some(Cow::Borrowed("Calibri")),
      font_size_pt: 11.0,
      ..Default::default()
    };
    let shaped = super::shaped_pdf_glyphs("abcd", &style, 0.0, &mut metrics).unwrap();
    let template = &shaped.font_runs[0];
    let mut runs = Vec::new();
    for (source, x) in [(0, 0.0), (3, 5.5), (1, 13.0), (2, 18.5)] {
      let mut glyph = template.glyphs[0].clone();
      glyph.text_range = source..source + 1;
      glyph.x_advance = 0.5;
      runs.push(super::PaintGlyphFontRun {
        x_offset_pt: x,
        glyphs: vec![glyph],
        ..template.clone()
      });
    }
    let selected = super::glyphs_for_text_range(&runs, &(0..3));
    assert_eq!(
      selected.iter().map(|r| r.x_offset_pt).collect::<Vec<_>>(),
      [0.0, 7.5, 13.0]
    );
    let all = super::glyphs_for_text_range(&runs, &(0..4));
    assert_eq!(
      all.iter().map(|r| r.x_offset_pt).collect::<Vec<_>>(),
      [0.0, 5.5, 13.0, 18.5]
    );
    let suffix = super::glyphs_for_text_range(&runs, &(1..3));
    assert_eq!(
      suffix.iter().map(|r| r.x_offset_pt).collect::<Vec<_>>(),
      [0.0, 5.5]
    );
    assert!(super::glyphs_for_text_range(&runs, &(8..9)).is_empty());
    let combined = super::PaintGlyphFontRun {
      x_offset_pt: 0.0,
      glyphs: runs.into_iter().flat_map(|r| r.glyphs).collect(),
      ..template.clone()
    };
    let selected = super::glyphs_for_text_range(&[combined], &(0..3));
    assert_eq!(
      selected.iter().map(|r| r.x_offset_pt).collect::<Vec<_>>(),
      [0.0, 5.5]
    );
    assert_eq!(selected.iter().map(|r| r.glyphs.len()).sum::<usize>(), 3);
  }

  #[test]
  fn word_bidi_glyph_protocol_survives_the_pdf_paint_adapter() {
    let mut metrics = TextMetrics::new();
    let mut style = common::TextStyle {
      font_family: Some(Cow::Borrowed("Calibri")),
      complex_font_family: Some(Cow::Borrowed("Calibri")),
      font_size: common::Pt(11.0),
      resolved_bidi_level: Some(1),
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    for protocol in [None, Some(false), Some(true), Some(false), Some(true)] {
      style.wordprocessing_simple_latin_glyphs = protocol;
      let adapted = text_style_from_common(&style);
      let expected = metrics.shape_text("اب ( اب", &style).unwrap();
      let actual = metrics.shape_text("اب ( اب", &adapted).unwrap();
      let signature = |shaped: &ooxmlsdk_layout::text_metrics::ShapedText| {
        shaped
          .glyphs
          .iter()
          .map(|g| (g.glyph_id, g.text_range.clone(), g.x_advance_em))
          .collect::<Vec<_>>()
      };
      assert_eq!(signature(&actual), signature(&expected));
    }
  }

  use std::borrow::Cow;

  use super::{
    PaintGlyph, display_item_paint_owner_origin, remap_glyph_text_ranges,
    split_nominal_nonspacing_mark_clusters, symbol_font_semantic_text, table_cell_clip_bounds,
    text_style_from_common, word_no_break_hyphen_semantic_text, word_small_caps_semantic_text,
  };
  use ooxmlsdk_layout::{common, text_metrics::TextMetrics};

  fn colored_metafile_preview(paint_text: bool) -> super::ImageItem<'static> {
    use emfsdk::emf::{EmfMetafile, EmfRecord, EmfRecordData, EmrBitBlt, EmrExtTextOut, EmrText};
    use emfsdk::string::{SdkEncoding, SdkString};
    use emfsdk::types::{ColorRef, PointL, RectL, SizeL, XForm};
    let mut header = vec![0; 100];
    for (offset, value) in [
      (8, 95i32),
      (12, 95),
      (24, 2500),
      (28, 2500),
      (64, 96),
      (68, 96),
      (72, 25),
      (76, 25),
    ] {
      header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    header[32..36].copy_from_slice(&emfsdk::emf::EMF_SIGNATURE.to_le_bytes());
    let mut font = vec![0; 96];
    font[..4].copy_from_slice(&1u32.to_le_bytes());
    font[4..8].copy_from_slice(&(-13i32).to_le_bytes());
    for (i, unit) in "Arial".encode_utf16().enumerate() {
      font[32 + i * 2..34 + i * 2].copy_from_slice(&unit.to_le_bytes());
    }
    let cell = EmfRecordData::BitBlt(EmrBitBlt {
      bounds: RectL {
        left: 0,
        top: 0,
        right: 48,
        bottom: 48,
      },
      dest: PointL::default(),
      dest_size: SizeL { cx: 48, cy: 48 },
      raster_operation: 0x00f0_0021, // PATCOPY: the selected solid brush.
      source: PointL::default(),
      xform_source: XForm {
        m11: 1.0,
        m22: 1.0,
        ..XForm::default()
      },
      background_color_source: ColorRef::default(),
      color_usage: 0,
      bitmap: None,
      padding: Vec::new(),
    })
    .to_record()
    .unwrap();
    let text = EmfRecordData::ExtTextOutW(EmrExtTextOut {
      bounds: RectL {
        left: 20,
        top: 20,
        right: 40,
        bottom: 40,
      },
      graphics_mode: 1,
      ex_scale: 1.0,
      ey_scale: 1.0,
      text: EmrText {
        reference: PointL { x: 20, y: 20 },
        options: emfsdk::emf::ExtTextOutOptions::empty(),
        // Match Office's complete EMRTEXT descriptor and emfsdk's
        // ext_text_out_w_record fixture. With neither CLIPPED nor OPAQUE,
        // the rectangle is present in the record but has no painting effect.
        rectangle: Some(RectL::default()),
        text: SdkString::raw(vec![b'A', 0], SdkEncoding::Utf16Le),
        undefined_space_before_string: Vec::new(),
        dx_buffer_present: true,
        undefined_space_before_dx: Vec::new(),
        dx: vec![8],
      },
      padding: Vec::new(),
    })
    .to_record()
    .unwrap();
    let data = EmfMetafile {
      records: vec![
        EmfRecord::new(1, header),
        EmfRecord::new(
          39,
          [2u32, 0, 0x00ce_c7ff, 0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect(),
        ),
        EmfRecord::new(37, 2u32.to_le_bytes().to_vec()),
        cell,
        EmfRecord::new(82, font),
        EmfRecord::new(37, 1u32.to_le_bytes().to_vec()),
        EmfRecord::new(24, 0x0000_6100u32.to_le_bytes().to_vec()),
        text,
        EmfRecord::new(14, vec![0; 12]),
      ],
      trailing_data: Vec::new(),
    }
    .to_bytes()
    .unwrap();
    let runs = emfsdk_render::extract_metafile_text_runs(&data, Some("image/x-emf"));
    assert_eq!(
      runs.len(),
      1,
      "fixture must provide a real cached text layer"
    );
    assert_eq!(runs[0].text, "A");
    assert_eq!(runs[0].color, [0, 97, 0]);
    super::ImageItem {
      font_bitmap: None,
      x_pt: 10.0,
      y_pt: 20.0,
      width_pt: 72.0,
      height_pt: 72.0,
      crop: super::ImageCrop::default(),
      clip_path: &[],
      rotation_deg: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      data: Cow::Owned(data),
      content_type: Some(Cow::Borrowed("image/x-emf")),
      blip_compression_state: common::BlipCompressionState::NotApplicable,
      metafile_monochrome_dib_palette_override: None,
      metafile_background_color: Some([51, 102, 204]),
      metafile_external_header: None,
      metafile_fixed_output_profile: common::MetafileFixedOutputProfile::Default,
      alt_text: None,
      hyperlink_url: None,
      semantic_metafile_text: true,
      metafile_semantic_text_includes_raster_backdrop: paint_text,
      signature_line: None,
      metafile_native_size: true,
      metafile_drawing: None,
    }
  }

  #[test]
  fn unsigned_signature_uses_ui_provider_metrics_and_independent_shape_axes() {
    for (ui, family, em, rule, baseline, step, left) in [
      ("en-US", "Segoe UI", 21.0, 132.0, 166.0, 38.0, 35.0),
      ("de-DE", "Segoe UI", 21.0, 132.0, 166.0, 38.0, 35.0),
      ("es-MX", "Segoe UI", 21.0, 132.0, 166.0, 38.0, 35.0),
      (
        "zh-CN",
        "Microsoft YaHei UI",
        24.0,
        129.0,
        164.0,
        39.0,
        37.0,
      ),
    ] {
      for (width, height) in [(192.0, 96.0), (288.0, 96.0), (192.0, 144.0)] {
        // The cached picture has an unrelated Arial label and colored cell.
        // Word's provider replaces both with the signature setup/UI policy.
        let mut image = colored_metafile_preview(true);
        image.width_pt = width;
        image.height_pt = height;
        image.signature_line = Some(common::SignatureLineProperties {
          suggested_signer: Some("Signer".into()),
          suggested_signer_title: Some("Role".into()),
          ..Default::default()
        });
        let super::PageItem::Group { items, .. } = super::expand_metafile_semantic_text_item(
          super::PageItem::Image(image),
          None,
          &mut super::MetafileTextContext {
            printer_fonts: Default::default(),
            bitmap_frames: Default::default(),
            ui_language: Some(ui),
            options: &Default::default(),
            powerpoint: false,
          },
        ) else {
          panic!("generated signature");
        };
        assert_eq!(items.len(), 5);
        let super::PageItem::Rect(line) = &items[1] else {
          panic!("signature rule");
        };
        assert_eq!(line.y_pt, 20.0 + rule * height / 256.0);
        assert_eq!(line.height_pt, 2.0 * height / 256.0);
        assert_eq!(line.width_pt, width);
        for (index, label) in ["Signer", "Role"].into_iter().enumerate() {
          let super::PageItem::Text(text) = &items[index + 3] else {
            panic!("signature label");
          };
          assert_eq!(text.text, label);
          assert_eq!(text.style.font_family.as_deref(), Some(family));
          assert_eq!(text.style.font_size_pt, em * height / 256.0);
          assert_eq!(text.x_pt, 10.0 + left * width / 512.0);
          assert_eq!(
            text.y_pt,
            20.0 + (baseline + index as f32 * step) * height / 256.0
          );
          assert_eq!(
            text.style.metafile_advance_scale,
            Some(width / (2.0 * height))
          );
          assert!(!text.style.bold && !text.style.italic);
        }
      }
    }
  }

  #[test]
  fn metafile_origin_scaling_preserves_realized_glyph_sizes() {
    let mut metrics = super::TextMetrics::new();
    let style = super::TextStyle {
      font_family: Some("Segoe UI".into()),
      font_size_pt: 7.875,
      ..Default::default()
    };
    let plain = super::shaped_pdf_glyphs("Signer", &style, 0.0, &mut metrics).unwrap();
    for scale in [2.0 / 3.0, 1.5] {
      let scaled = super::shaped_pdf_glyphs(
        "Signer",
        &super::TextStyle {
          metafile_advance_scale: Some(scale),
          ..style.clone()
        },
        0.0,
        &mut metrics,
      )
      .unwrap();
      assert!((scaled.width_pt - plain.width_pt * scale).abs() < 0.001);
      for (a, b) in plain.font_runs.iter().zip(&scaled.font_runs) {
        assert_eq!(a.font_size_pt, b.font_size_pt);
        for (a, b) in a.glyphs.iter().zip(&b.glyphs) {
          assert_eq!(a.glyph_id, b.glyph_id);
          assert_eq!(a.bounds_em, b.bounds_em);
          assert!((b.x_advance - a.x_advance * scale).abs() < 0.0001);
        }
      }
    }
  }

  #[test]
  fn lifted_metafile_cells_and_text_remain_above_the_colored_host() {
    use super::{PageItem, RectFill};
    for (profile, paint_offset) in [
      (common::MetafileFixedOutputProfile::Default, 0.0),
      (common::MetafileFixedOutputProfile::WordVmlEmfPicture, 0.0),
      (
        common::MetafileFixedOutputProfile::WordFloatingVmlEmfPicture,
        0.06,
      ),
    ] {
      let native_transform = profile.is_word_emf_picture();
      let mut image = colored_metafile_preview(true);
      image.metafile_fixed_output_profile = profile;
      let PageItem::Group {
        items, transform, ..
      } = super::expand_metafile_semantic_text_item(
        PageItem::Image(image),
        None,
        &mut super::MetafileTextContext {
          printer_fonts: Default::default(),
          bitmap_frames: Default::default(),
          ui_language: None,
          options: &Default::default(),
          powerpoint: false,
        },
      )
      else {
        panic!("visible metafile layers");
      };
      let [
        PageItem::Rect(host),
        PageItem::Rect(cell),
        PageItem::Image(backdrop),
        PageItem::Text(text),
      ] = items.as_slice()
      else {
        panic!("host, cached cell, residual raster, then visible text");
      };
      let Some(RectFill::Solid { color, .. }) = host.fill else {
        panic!("host fill");
      };
      assert_eq!((color.r, color.g, color.b), (51, 102, 204));
      let Some(RectFill::Solid { color, .. }) = cell.fill else {
        panic!("cached cell fill");
      };
      assert_eq!((color.r, color.g, color.b), (255, 199, 206));
      assert_eq!(backdrop.metafile_background_color, None);
      assert!(
        !backdrop.metafile_native_size,
        "host frame still controls the residual raster"
      );
      assert!(
        super::super::metafile::render_options_for_image(backdrop, &crate::PdfOptions::default())
          .transparent_background
      );
      assert_eq!(
        (text.style.color.r, text.style.color.g, text.style.color.b),
        (0, 97, 0)
      );
      assert!(!text.style.semantic_only);
      assert_eq!(text.text, "A");
      assert_eq!(
        (host.x_pt, host.y_pt, host.width_pt, host.height_pt),
        (
          backdrop.x_pt,
          backdrop.y_pt,
          backdrop.width_pt,
          backdrop.height_pt
        )
      );
      assert_eq!(transform.is_some(), native_transform);
      if let Some(transform) = transform {
        assert_eq!((host.x_pt, host.y_pt), (0.0, 0.0));
        assert_eq!(
          (transform.dx.0, transform.dy.0),
          (10.0 + paint_offset, 20.0 + paint_offset)
        );
        assert!((host.width_pt * transform.m11 - 72.0).abs() < 0.001);
        assert!((host.height_pt * transform.m22 - 72.0).abs() < 0.001);
      }
    }
  }

  #[test]
  fn native_metafile_frame_clips_all_layers_before_the_recording_transform() {
    use super::{PageItem, expand_metafile_semantic_text_item};
    use common::PathCommand::{Close, LineTo, MoveTo};
    let point = |x, y| common::Point {
      x: common::Pt(x),
      y: common::Pt(y),
    };
    // Both winding orders and nonzero origins are used by DrawingML frames.
    for corners in [
      [(10.0, 92.0), (10.0, 20.0), (82.0, 20.0), (82.0, 92.0)],
      [(10.0, 20.0), (82.0, 20.0), (82.0, 92.0), (10.0, 92.0)],
    ] {
      let [a, b, c, d] = corners.map(|(x, y)| point(x, y));
      let path = [MoveTo(a), LineTo(b), LineTo(c), LineTo(d), Close];
      let mut image = colored_metafile_preview(true);
      image.clip_path = &path;
      image.metafile_fixed_output_profile = common::MetafileFixedOutputProfile::WordVmlEmfPicture;
      let PageItem::Group {
        clip: Some(common::GroupClip::Rect(rect)),
        transform: Some(transform),
        items,
        ..
      } = expand_metafile_semantic_text_item(
        PageItem::Image(image),
        None,
        &mut super::MetafileTextContext {
          printer_fonts: Default::default(),
          bitmap_frames: Default::default(),
          ui_language: None,
          options: &Default::default(),
          powerpoint: false,
        },
      )
      else {
        panic!("frame in parent coordinates and native recording transform");
      };
      let clip = super::paint_clip_from_common(rect);
      assert_eq!(
        (clip.x_pt, clip.y_pt, clip.width_pt, clip.height_pt),
        (10.0, 20.0, 72.0, 72.0)
      );
      let [
        PageItem::Rect(host),
        PageItem::Rect(_),
        PageItem::Image(raster),
        PageItem::Text(_),
      ] = items.as_slice()
      else {
        panic!("host, cell, raster and text share the frame");
      };
      assert!(raster.clip_path.is_empty());
      assert_eq!((raster.x_pt, raster.y_pt), (0.0, 0.0));
      assert_eq!((transform.dx.0, transform.dy.0), (clip.x_pt, clip.y_pt));
      assert!((host.width_pt * transform.m11 - clip.width_pt).abs() < 0.001);
      assert!((host.height_pt * transform.m22 - clip.height_pt).abs() < 0.001);
    }
    let trapezoid = [
      MoveTo(point(10.0, 20.0)),
      LineTo(point(82.0, 20.0)),
      LineTo(point(72.0, 92.0)),
      LineTo(point(20.0, 92.0)),
      Close,
    ];
    assert!(super::rectangular_path_clip(&trapezoid).is_none());
  }

  #[test]
  fn semantic_only_metafile_keeps_host_background_and_invisible_text_policy() {
    let super::PageItem::Group { items, .. } = super::expand_metafile_semantic_text_item(
      super::PageItem::Image(colored_metafile_preview(false)),
      None,
      &mut super::MetafileTextContext {
        printer_fonts: Default::default(),
        bitmap_frames: Default::default(),
        ui_language: None,
        options: &Default::default(),
        powerpoint: false,
      },
    ) else {
      panic!("semantic-only preview");
    };
    let [super::PageItem::Image(image), super::PageItem::Text(text)] = items.as_slice() else {
      panic!("unchanged preview with invisible semantic text");
    };
    assert_eq!(image.metafile_background_color, Some([51, 102, 204]));
    assert!(image.metafile_native_size);
    assert!(text.style.semantic_only);
    assert_eq!(
      (text.style.color.r, text.style.color.g, text.style.color.b),
      (0, 0, 0)
    );
  }

  #[test]
  fn metafile_host_with_shape_clip_keeps_its_image_owned_background() {
    const CLIP: [common::PathCommand; 4] = [
      common::PathCommand::MoveTo(common::Point {
        x: common::Pt(0.0),
        y: common::Pt(0.0),
      }),
      common::PathCommand::LineTo(common::Point {
        x: common::Pt(72.0),
        y: common::Pt(0.0),
      }),
      common::PathCommand::LineTo(common::Point {
        x: common::Pt(0.0),
        y: common::Pt(72.0),
      }),
      common::PathCommand::Close,
    ];
    let mut image = colored_metafile_preview(true);
    image.clip_path = &CLIP;
    let super::PageItem::Group { items, .. } = super::expand_metafile_semantic_text_item(
      super::PageItem::Image(image),
      None,
      &mut super::MetafileTextContext {
        printer_fonts: Default::default(),
        bitmap_frames: Default::default(),
        ui_language: None,
        options: &Default::default(),
        powerpoint: false,
      },
    ) else {
      panic!("clipped metafile preview");
    };
    let [
      super::PageItem::Rect(_),
      super::PageItem::Image(image),
      super::PageItem::Text(_),
    ] = items.as_slice()
    else {
      panic!("no unclipped host rectangle inserted");
    };
    assert_eq!(image.metafile_background_color, Some([51, 102, 204]));
    assert_eq!(image.clip_path.len(), 4);
    assert!(image.metafile_native_size);
  }

  #[test]
  fn regenerated_legacy_excel_text_does_not_adopt_cached_metafile_color() {
    let mut image = colored_metafile_preview(true);
    image.metafile_fixed_output_profile =
      common::MetafileFixedOutputProfile::LegacyExcelContentPreview {
        font_size_twips: 220,
      };
    let super::PageItem::Group { items, .. } = super::expand_metafile_semantic_text_item(
      super::PageItem::Image(image),
      None,
      &mut super::MetafileTextContext {
        printer_fonts: Default::default(),
        bitmap_frames: Default::default(),
        ui_language: None,
        options: &Default::default(),
        powerpoint: false,
      },
    ) else {
      panic!("legacy workbook preview");
    };
    let Some(super::PageItem::Text(text)) = items.last() else {
      panic!("workbook-owned text");
    };
    assert!(!text.style.semantic_only);
    assert_eq!(text.style.font_size_pt, 11.0);
    assert_eq!(text.style.semantic_character_advances_pt, None);
    assert_eq!(
      (text.style.color.r, text.style.color.g, text.style.color.b),
      (0, 0, 0)
    );
  }

  #[test]
  fn exact_and_word_device_widths_do_not_share_a_font_resource() {
    let style = super::TextStyle {
      font_family: Some("Times New Roman".into()),
      font_size_pt: 12.0,
      ..Default::default()
    };
    let shaped = ooxmlsdk_layout::text_metrics::shape_text("f", &style).unwrap();
    let face = &shaped.font_faces[0];
    let glyph = shaped.glyphs[0].glyph_id;
    let mut next = 1;
    let mut alloc = || {
      let reference = pdf_writer::Ref::new(next);
      next += 1;
      Ok(reference)
    };
    let mut fonts = crate::render::direct_font::DirectFontSet::default();
    let exact = fonts.register_face(face, &mut alloc).unwrap();
    let device = fonts.register_word_device_face(face, &mut alloc).unwrap();
    assert_ne!(exact, device);
    assert_eq!(fonts.register_face(face, &mut alloc).unwrap(), exact);
    assert_eq!(
      fonts.register_word_device_face(face, &mut alloc).unwrap(),
      device
    );
    let exact_width = fonts
      .register_glyph(exact, glyph, Some("f"))
      .unwrap()
      .natural_advance_pdf_units;
    let device_width = fonts
      .register_glyph(device, glyph, Some("f"))
      .unwrap()
      .natural_advance_pdf_units;
    assert_ne!(exact_width, device_width);
    assert_eq!(exact_width.round(), device_width);
  }

  #[test]
  fn word_font_runs_keep_font_changes_and_explicit_position_gaps() {
    let mut metrics = super::TextMetrics::new();
    let style = super::TextStyle {
      font_family: Some(Cow::Borrowed("Times New Roman")),
      font_size_pt: 12.0,
      ..Default::default()
    };
    let shaped = super::shaped_pdf_glyphs("abcd", &style, 0.0, &mut metrics).unwrap();
    let mut split = super::PaintGlyphFontRuns::new();
    let mut offset = 0.0;
    for run in &shaped.font_runs {
      for glyph in &run.glyphs {
        split.push(super::PaintGlyphFontRun {
          x_offset_pt: offset,
          glyphs: vec![glyph.clone()],
          ..run.clone()
        });
        offset += glyph.x_advance * run.font_size_pt;
      }
    }
    let merged = super::merge_word_font_runs(&split);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].glyphs.len(), 4);
    assert_eq!(merged[0].glyphs[3].text_range, 3..4);
    assert_eq!(merged[0].x_offset_pt, 0.0);
    for (merged, original) in merged[0].glyphs.iter().zip(split.iter()) {
      assert_eq!(merged.x_advance, original.glyphs[0].x_advance);
    }
    split[1].font_face.synthetic_bold = true;
    assert_eq!(super::merge_word_font_runs(&split).len(), 3);
    split[1].font_face.synthetic_bold = false;
    split[1].font_face.synthetic_italic = true;
    assert_eq!(super::merge_word_font_runs(&split).len(), 3);
    split[1].font_face.synthetic_italic = false;
    split[1].x_offset_pt += 1.0;
    assert_eq!(super::merge_word_font_runs(&split).len(), 3);
  }

  #[test]
  fn word_printer_mark_offsets_use_signed_truncation_in_the_realized_font() {
    // Native Arial/TNR 600-DPI GetGlyphPlacements -> exported PDF origins.
    // Positive, negative, subpixel and exact integer displacements distinguish
    // signed truncation from floor, nearest-pixel and whole-baseline rounding.
    for (design, ppem, expected_pixels) in [
      (417, 67, 13),
      (417, 92, 18),
      (417, 117, 23),
      (417, 167, 34),
      (50, 92, 2),
      (-85, 92, -3),
      (-102, 117, -5),
      (-30, 67, 0),
      (30, 67, 0),
      (1024, 92, 46),
      (-1024, 92, -46),
    ] {
      let size = ppem as f32 * 0.12;
      let actual = super::word_printer_glyph_vertical_offset(design as f32 / 2048.0, size, 2048);
      assert!((actual * size - expected_pixels as f32 * 0.12).abs() < 0.00001);
    }
  }

  #[test]
  fn nominal_marks_overlapping_an_inseparable_cluster_retain_their_source_base() {
    // RTL: a lam with stacked shadda/fatha is followed visually by an ain
    // whose fatha crosses the preceding cluster's replacement-text rectangle.
    let glyph = |glyph_id, text_range, x_advance, x_offset| PaintGlyph {
      glyph_id,
      text_range,
      x_advance,
      x_offset,
      y_offset: 0.0,
      y_advance: 0.0,
      bounds_em: None,
    };
    let original = [
      glyph(900, 4..10, 0.0, -0.007),
      glyph(991, 4..10, 0.207, 0.0),
      glyph(756, 0..4, 0.0, -0.00488),
      glyph(972, 0..4, 0.394, 0.0),
    ];
    let nominal = |character| (character == '\u{64e}').then_some(756);
    let mut overlapping = original.clone();
    split_nominal_nonspacing_mark_clusters("عَلَّ", &mut overlapping, true, nominal);
    assert_eq!(overlapping[2].text_range, 0..4);
    assert_eq!(overlapping[3].text_range, 0..4);
    let mut separate = original.clone();
    separate[2].x_offset = 0.02;
    split_nominal_nonspacing_mark_clusters("عَلَّ", &mut separate, true, nominal);
    assert_eq!(separate[2].text_range, 2..4);
    assert_eq!(separate[3].text_range, 0..2);
    let mut different_mark = original;
    split_nominal_nonspacing_mark_clusters("عَلِّ", &mut different_mark, true, nominal);
    assert_eq!(different_mark[2].text_range, 2..4);

    // The retained ain/fatha replacement itself overlaps the following lam's
    // mark. Preserve the complete chain, not just its first pair.
    let mut chain = [
      glyph(900, 8..14, 0.0, -0.007),
      glyph(991, 8..14, 0.207, 0.0),
      glyph(756, 4..8, 0.0, -0.00488),
      glyph(972, 4..8, 0.394, 0.0),
      glyph(756, 0..4, 0.0, -0.00488),
      glyph(991, 0..4, 0.207, 0.0),
    ];
    split_nominal_nonspacing_mark_clusters("لَعَلَّ", &mut chain, true, nominal);
    assert_eq!(chain[2].text_range, 4..8);
    assert_eq!(chain[4].text_range, 0..4);
    assert_eq!(chain[5].text_range, 0..4);
  }

  #[test]
  fn worksheet_contextual_and_combined_marks_keep_their_own_text_ranges() {
    let glyph = |glyph_id, text_range, x_advance| PaintGlyph {
      glyph_id,
      text_range,
      x_advance,
      x_offset: 0.0,
      y_offset: 0.0,
      y_advance: 0.0,
      bounds_em: None,
    };
    let source = "يَّלְ";
    let mut glyphs = [
      glyph(4697, 0..6, 0.0),
      glyph(5677, 0..6, 0.4),
      glyph(4163, 6..10, 0.0),
      glyph(4204, 6..10, 0.4),
    ];
    super::split_nonspacing_mark_clusters(
      source,
      &mut glyphs,
      super::NonspacingMarkMapping::Spreadsheet,
      |_, glyph_id| matches!(glyph_id, 4697 | 4163),
    );
    assert_eq!(
      glyphs.map(|glyph| &source[glyph.text_range]),
      ["َّ", "ي", "ְ", "ל"]
    );
  }

  #[test]
  fn nominal_zero_advance_mark_keeps_its_own_pdf_text_mapping() {
    let glyph = |glyph_id, text_range, x_advance| PaintGlyph {
      glyph_id,
      text_range,
      x_advance,
      x_offset: 0.0,
      y_offset: 0.0,
      y_advance: 0.0,
      bounds_em: None,
    };

    // HarfBuzz's visual RTL order is mark then shaped base; Office's PDF
    // exposes the two painted glyphs independently in that same order.
    let mut arabic = [glyph(282, 0..4, 0.0), glyph(47, 0..4, 0.291)];
    split_nominal_nonspacing_mark_clusters("ا\u{64b}", &mut arabic, false, |character| {
      (character == '\u{64b}').then_some(282)
    });
    assert_eq!(arabic[0].text_range, 2..4);
    assert_eq!(arabic[1].text_range, 0..2);
    assert_eq!(arabic[0].x_advance, 0.0);
    assert_eq!(arabic[1].x_advance, 0.291);

    let mut latin = [glyph(8, 0..3, 0.5), glyph(9, 0..3, 0.0)];
    split_nominal_nonspacing_mark_clusters("a\u{301}", &mut latin, false, |character| {
      (character == '\u{301}').then_some(9)
    });
    assert_eq!(latin[0].text_range, 0..1);
    assert_eq!(latin[1].text_range, 1..3);

    let mut unsupported = [glyph(282, 0..4, 0.0), glyph(47, 0..4, 0.291)];
    split_nominal_nonspacing_mark_clusters("ا\u{64b}", &mut unsupported, false, |_| Some(999));
    assert!(unsupported.iter().all(|glyph| glyph.text_range == (0..4)));

    let mut dense = [
      glyph(282, 0..4, 0.0),
      glyph(47, 0..4, 0.291),
      glyph(282, 4..8, 0.0),
      glyph(47, 4..8, 0.291),
    ];
    split_nominal_nonspacing_mark_clusters("ا\u{64b}ب\u{64b}", &mut dense, false, |character| {
      (character == '\u{64b}').then_some(282)
    });
    assert_eq!(dense[0].text_range, 0..4);
    assert_eq!(dense[1].text_range, 0..4);
    assert_eq!(dense[2].text_range, 4..8);
    assert_eq!(dense[3].text_range, 4..8);
    let original_placement = dense
      .iter()
      .map(|glyph| {
        (
          glyph.glyph_id,
          glyph.x_advance,
          glyph.x_offset,
          glyph.y_offset,
        )
      })
      .collect::<Vec<_>>();
    split_nominal_nonspacing_mark_clusters("ا\u{64b}ب\u{64b}", &mut dense, true, |character| {
      (character == '\u{64b}').then_some(282)
    });
    assert_eq!(
      dense
        .iter()
        .map(|glyph| glyph.text_range.clone())
        .collect::<Vec<_>>(),
      [2..4, 0..2, 6..8, 4..6]
    );
    assert_eq!(
      dense
        .iter()
        .map(|glyph| (
          glyph.glyph_id,
          glyph.x_advance,
          glyph.x_offset,
          glyph.y_offset
        ))
        .collect::<Vec<_>>(),
      original_placement
    );
  }

  #[test]
  fn wordart_positions_keep_layout_advances_and_realized_glyph_sizes() {
    use super::{TextMetrics, TextStyle, retain_layout_glyph_positions, shaped_pdf_glyphs};

    let mut metrics = TextMetrics::new();
    for text in ["abc Transform", "This is a longer second line.", "אב i Wm"] {
      for (size, realized) in [(10.0, 9.96), (11.0, 11.04), (12.0, 12.0), (14.0, 14.04)] {
        for spacing in [0.0, 1.5] {
          for horizontal_scale in [0.8, 1.0, 1.2] {
            let style = TextStyle {
              font_family: Some(Cow::Borrowed("Courier New")),
              font_size_pt: size,
              character_spacing_pt: spacing,
              horizontal_scale: Some(horizontal_scale),
              ..Default::default()
            };
            let layout = shaped_pdf_glyphs(text, &style, spacing, &mut metrics).unwrap();
            let mut paint = shaped_pdf_glyphs(
              text,
              &TextStyle {
                font_size_pt: realized,
                ..style
              },
              spacing,
              &mut metrics,
            )
            .unwrap();
            let paint_sizes = paint
              .font_runs
              .iter()
              .map(|run| run.font_size_pt)
              .collect::<Vec<_>>();
            retain_layout_glyph_positions(&mut paint, &layout, false);
            assert_eq!(paint.width_pt, layout.width_pt);
            assert_eq!(
              paint
                .font_runs
                .iter()
                .map(|run| run.font_size_pt)
                .collect::<Vec<_>>(),
              paint_sizes,
            );
            let advances = |run: &super::PaintGlyphRun| {
              run
                .font_runs
                .iter()
                .flat_map(|font| {
                  font
                    .glyphs
                    .iter()
                    .map(move |glyph| glyph.x_advance * font.font_size_pt)
                })
                .collect::<Vec<_>>()
            };
            for (actual, expected) in advances(&paint).into_iter().zip(advances(&layout)) {
              assert!((actual - expected).abs() < 0.00001);
            }
          }
        }
      }
    }
  }

  #[test]
  fn wordart_position_transfer_rejects_different_clusters_without_partial_changes() {
    let mut metrics = super::TextMetrics::new();
    let style = super::TextStyle {
      font_family: Some(Cow::Borrowed("Arial")),
      font_size_pt: 11.0,
      ..Default::default()
    };
    let layout = super::shaped_pdf_glyphs("abc", &style, 0.0, &mut metrics).unwrap();
    let mut paint = super::shaped_pdf_glyphs(
      "xyz",
      &super::TextStyle {
        font_size_pt: 11.04,
        ..style
      },
      0.0,
      &mut metrics,
    )
    .unwrap();
    let before = format!("{paint:?}");
    super::retain_layout_glyph_positions(&mut paint, &layout, false);
    assert_eq!(format!("{paint:?}"), before);
  }

  #[test]
  fn justified_word_text_keeps_logical_advances_and_realized_outlines() {
    for (logical_size, paint_size) in [(13.0, 12.96), (11.0, 11.04), (12.0, 12.0)] {
      for word_spacing in [0.315_429_7, 2.270_345, -0.25] {
        let common::DisplayItem::Text(mut run) = text_item(point(72.0, 81.0), None, 0.0) else {
          unreachable!()
        };
        run.text = Cow::Borrowed("In the present endeavor, we propose a methodologic framework");
        run.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
        run.word_spacing_pt = word_spacing;
        run.style.font_family = Some(Cow::Borrowed("Times New Roman"));
        run.style.font_size = common::Pt(paint_size);
        run.style.layout_font_sizes = Some(common::LayoutFontSizes {
          primary: common::Pt(logical_size),
          complex: None,
        });
        let mut metrics = super::TextMetrics::new();
        let text = super::text_item_from_common(&run);
        let mut logical_style = text.style.clone();
        logical_style.font_size_pt = logical_size;
        let expected =
          super::shaped_pdf_glyphs(&text.text, &logical_style, word_spacing, &mut metrics)
            .expect("logical glyphs")
            .width_pt;
        let paint = super::PaintText::from_layout_text(text, None, None, 612.0, &mut metrics);
        assert!((paint.width_pt - expected).abs() < 0.0001);
        for portion in &paint.portions {
          for font in portion.glyphs.as_ref().expect("painted glyphs") {
            assert_eq!(font.font_size_pt, paint_size);
          }
        }
      }
    }
  }

  #[test]
  fn writer_coalescing_preserves_run_relative_word_spacing() {
    let common::DisplayItem::Text(mut left) = text_item(point(60.0, 100.0), None, 0.0) else {
      unreachable!()
    };
    left.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
    let mut metrics = super::TextMetrics::new();
    for (a, b, expansion, terminal, coalesce) in [
      ("ABC", "甲乙丙", None, None, true),
      ("ABC", "甲乙丙", Some([0.0, 0.0, 2.25]), None, false),
      ("甲，", "乙，", None, Some((3, 0.5)), false),
    ] {
      left.text = Cow::Borrowed(a);
      left.style.wordprocessing_justification_expansion_pt = expansion.map(Into::into);
      left.style.wordprocessing_terminal_punctuation = terminal;
      let first = super::text_item_from_common(&left);
      let mut right = left.clone();
      right.origin.x.0 += metrics.measure_text(&first.text, &first.style);
      right.text = Cow::Borrowed(b);
      let second = super::text_item_from_common(&right);
      assert_eq!(
        super::writer_text_items_coalesce(&first, &second, &mut metrics),
        coalesce
      );
    }
  }

  #[test]
  fn bitmap_revision_owners_survive_writer_coalescing() {
    let common::DisplayItem::Text(mut template) = text_item(point(60.0, 100.0), None, 0.0) else {
      unreachable!()
    };
    template.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
    let mut metrics = super::TextMetrics::new();
    for (revisions, expected) in [
      ([None, None, None], 1),
      ([Some([Some(1), None, None]); 3], 1),
      (
        [
          Some([Some(1), None, None]),
          Some([Some(2), None, None]),
          Some([Some(1), None, None]),
        ],
        3,
      ),
      (
        [
          Some([Some(1), None, None]),
          Some([Some(1), Some(2), None]),
          Some([Some(1), None, None]),
        ],
        3,
      ),
    ] {
      let mut x = template.origin.x.0;
      let mut runs = Vec::new();
      for (text, revision) in ["N", "umbering", " by default"].into_iter().zip(revisions) {
        let mut item = template.clone();
        item.origin.x.0 = x;
        item.text = Cow::Borrowed(text);
        item.style.wordprocessingml_bitmap_revisions = revision.map(std::sync::Arc::new);
        let paint = super::text_item_from_common(&item);
        x += metrics.measure_text(text, &paint.style);
        runs.push(item);
      }
      let source = runs.iter().map(|item| {
        (
          super::PageItem::Text(Box::new(super::text_item_from_common(item))),
          None,
        )
      });
      let (items, _) = super::coalesced_writer_text_items(source, &mut metrics);
      assert_eq!(items.len(), expected, "{revisions:?}");
    }
  }

  #[test]
  fn ordinary_tab_gaps_keep_independent_native_text_advances() {
    let parts = ["Times New Roman", "3/4 pt box", "5 % shading"];
    let snapshot = |items: &[super::PaintItem<'_>]| {
      items
        .iter()
        .map(|item| {
          let super::PaintItem::Text(text) = item else {
            unreachable!()
          };
          let origins = text.portions.iter().map(|p| p.x_pt).collect::<Vec<_>>();
          let advances = text
            .portions
            .iter()
            .flat_map(|p| p.glyphs.as_ref().unwrap())
            .flat_map(|run| {
              run
                .glyphs
                .iter()
                .map(move |glyph| glyph.x_advance * run.font_size_pt)
            })
            .collect::<Vec<_>>();
          (origins, advances)
        })
        .collect::<Vec<_>>()
    };
    for (logical, realized) in [(8.0, 8.04), (14.0, 14.04), (22.0, 21.96)] {
      let paint = |shared: bool, detached: bool, positions: [f32; 3]| {
        let mut metrics = super::TextMetrics::new();
        let common::DisplayItem::Text(mut template) = text_item(point(90.0, 100.0), None, 0.0)
        else {
          unreachable!()
        };
        template.origin_is_baseline = true;
        template.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
        template.style = common::TextStyle {
          font_family: Some(Cow::Borrowed("Times New Roman")),
          font_size: common::Pt(realized),
          layout_font_sizes: Some(common::LayoutFontSizes {
            primary: common::Pt(logical),
            complex: None,
          }),
          use_windows_font_metrics: true,
          wordprocessingml_font_slots: true,
          ..Default::default()
        };
        let runs = parts
          .into_iter()
          .zip(positions)
          .map(|(text, x)| {
            let mut run = template.clone();
            run.text = Cow::Borrowed(text);
            run.origin.x.0 = x;
            run
          })
          .collect::<Vec<_>>();
        let mut items = runs
          .iter()
          .enumerate()
          .map(|(i, item)| {
            let owner = (!detached).then_some(super::PaintLineOwner {
              frame_index: if shared { 1 } else { i + 1 },
              line_index: 0,
              frame_kind: super::FollowFrameKind::Paragraph,
              clip: None,
            });
            super::PaintItem::Text(Box::new(super::PaintText::from_layout_text(
              super::text_item_from_common(item),
              owner,
              None,
              612.0,
              &mut metrics,
            )))
          })
          .collect::<Vec<_>>();
        let before = snapshot(&items);
        super::word_advances::realize(
          &mut items,
          &mut super::word_advances::NaturalMetricsCache::default(),
        );
        (before, snapshot(&items))
      };
      let positions = [90.0, 300.0, 500.0];
      let (before, actual) = paint(true, false, positions);
      let (_, expected) = paint(false, false, positions);
      assert_ne!(actual, before, "the native device path must actually run");
      assert_eq!(actual, expected, "tab gaps separate native text batches");
      for (detached, positions) in [(true, positions), (false, [90.0, 100.0, 110.0])] {
        let (before, after) = paint(true, detached, positions);
        assert_eq!(
          before, after,
          "unowned gaps and overlaps retain their own positions"
        );
      }
    }
  }

  #[test]
  fn balanced_source_spaces_survive_pdf_coalescing_and_final_word_advances() {
    let mut metrics = super::TextMetrics::new();
    let common::DisplayItem::Text(mut template) = text_item(point(60.96, 100.0), None, 0.0) else {
      unreachable!()
    };
    template.origin_is_baseline = true;
    template.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
    template.style = common::TextStyle {
      font_family: Some(Cow::Borrowed("Times New Roman")),
      font_size: common::Pt(8.04),
      layout_font_sizes: Some(common::LayoutFontSizes {
        primary: common::Pt(8.0),
        complex: None,
      }),
      use_windows_font_metrics: true,
      wordprocessingml_font_slots: true,
      wordprocessingml_balance_single_byte_double_byte_width: true,
      ..Default::default()
    };
    let owner = Some(super::PaintLineOwner {
      frame_index: 1,
      line_index: 0,
      frame_kind: super::FollowFrameKind::Paragraph,
      clip: None,
    });
    let mut paint = |parts: &[(&'static str, bool)]| {
      let mut x = template.origin.x.0;
      let mut runs = Vec::new();
      for &(text, qualified) in parts {
        let mut item = template.clone();
        item.origin.x.0 = x;
        item.text = Cow::Borrowed(text);
        item.style.wordprocessingml_balanced_space_portion = qualified;
        let common_item = super::text_item_from_common(&item);
        assert_eq!(
          common_item.style.wordprocessingml_balanced_space_portion,
          qualified
        );
        x += super::text_layout_glyphs(&common_item.text, &common_item.style, 0.0, &mut metrics)
          .unwrap()
          .width_pt;
        runs.push(item);
      }
      let source = runs.iter().map(|item| {
        (
          super::PageItem::Text(Box::new(super::text_item_from_common(item))),
          owner,
        )
      });
      let (items, owners) = super::coalesced_writer_text_items(source, &mut metrics);
      let count = items.len();
      let mut painted = items
        .into_iter()
        .zip(owners)
        .map(|(item, owner)| {
          let super::PageItem::Text(item) = item else {
            unreachable!()
          };
          super::PaintItem::Text(Box::new(super::PaintText::from_layout_text(
            *item,
            owner,
            None,
            612.0,
            &mut metrics,
          )))
        })
        .collect::<Vec<_>>();
      super::word_advances::realize(
        &mut painted,
        &mut super::word_advances::NaturalMetricsCache::default(),
      );
      let mut glyphs = Vec::new();
      for item in painted {
        let super::PaintItem::Text(text) = item else {
          unreachable!()
        };
        for portion in text.portions {
          for run in portion.glyphs.unwrap() {
            let mut x = portion.x_pt + run.x_offset_pt;
            for glyph in run.glyphs {
              let width = glyph.x_advance * run.font_size_pt;
              glyphs.push((x, width));
              x += width;
            }
          }
        }
      }
      (count, glyphs)
    };
    let (_, joined) = paint(&[("  A", false)]);
    let (split_count, split) = paint(&[(" ", true), (" ", true), ("A", false)]);
    assert_eq!(
      split_count, 2,
      "qualified blanks can join each other but not ordinary text"
    );
    assert_eq!(joined.len(), 3);
    assert_eq!(split.len(), joined.len());
    for ((x, width), (expected_x, expected_width)) in split.iter().zip(&joined) {
      assert!((x - expected_x).abs() < 0.0001);
      assert!((width - expected_width).abs() < 0.0001);
    }
    let (_, ordinary) = paint(&[(" A", false)]);
    let (_, qualified) = paint(&[(" ", true), ("A", false)]);
    assert!(
      qualified[1].0 - ordinary[1].0 > 1.0,
      "final device realization must retain the source-qualified ideal blank"
    );
  }

  #[test]
  fn cell_text_array_owner_survives_the_common_pdf_style_adapter() {
    let common_style = common::TextStyle {
      office_text_array: true,
      semantic_character_advances_pt: Some([5.16, 6.96].into()),
      ..Default::default()
    };
    let painted = super::text_style_from_common(&common_style);
    assert!(painted.office_text_array);
    assert_eq!(
      painted.semantic_character_advances_pt.as_deref(),
      Some([5.16, 6.96].as_slice())
    );
    let semantic_only_owner = common::TextStyle {
      office_text_array: false,
      ..common_style
    };
    assert!(!super::text_style_from_common(&semantic_only_owner).office_text_array);
  }

  #[test]
  fn literal_soft_hyphen_keeps_its_glyph_through_pdf_style_transport() {
    let mut common_style = common::TextStyle {
      font_family: Some("Arial".into()),
      high_ansi_font_family: Some("Times New Roman".into()),
      font_size: common::Pt(12.0),
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    let mut metrics = super::TextMetrics::new();
    for literal in [false, true, false, true] {
      common_style.wordprocessingml_literal_soft_hyphen = literal;
      let painted = super::text_style_from_common(&common_style);
      assert_eq!(painted.wordprocessingml_literal_soft_hyphen, literal);
      let glyphs = super::shaped_pdf_glyphs("\u{00ad}", &painted, 0.0, &mut metrics).unwrap();
      assert_eq!(glyphs.font_runs.len(), 1);
      let run = &glyphs.font_runs[0];
      assert!(run.font_face.id().contains("TimesNewRoman"));
      assert_eq!(
        run.glyphs.iter().any(|glyph| glyph.x_advance > 0.0),
        literal
      );
    }
  }

  #[test]
  fn no_break_hyphen_control_keeps_its_glyph_through_pdf_style_transport() {
    let mut common_style = common::TextStyle {
      font_family: Some("Arial".into()),
      high_ansi_font_family: Some("Times New Roman".into()),
      font_size: common::Pt(12.0),
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    let mut metrics = super::TextMetrics::new();
    for control in [false, true, false, true] {
      common_style.wordprocessingml_no_break_hyphen = control;
      let painted = super::text_style_from_common(&common_style);
      assert_eq!(painted.wordprocessingml_no_break_hyphen, control);
      let glyphs = super::shaped_pdf_glyphs("\u{2011}", &painted, 0.0, &mut metrics).unwrap();
      assert_eq!(glyphs.font_runs.len(), 1);
      assert!(glyphs.font_runs[0].font_face.id().contains(if control {
        "Arial"
      } else {
        "TimesNewRoman"
      }));
    }
  }

  #[test]
  fn complex_numbering_keeps_its_font_slots_through_pdf_paint_and_cache() {
    let mut common_style = common::TextStyle {
      font_family: Some("Calibri".into()),
      complex_font_family: Some("Arial".into()),
      font_size: common::Pt(11.0),
      complex_font_size: Some(common::Pt(16.0)),
      complex_script: Some(true),
      complex_bold: Some(true),
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    let mut metrics = super::TextMetrics::new();
    for numbered in [false, true, false, true] {
      common_style.wordprocessingml_complex_numbering = numbered;
      let painted = super::text_style_from_common(&common_style);
      assert_eq!(painted.wordprocessingml_complex_numbering, numbered);
      let glyphs = super::shaped_pdf_glyphs("א.", &painted, 0.0, &mut metrics).unwrap();
      if numbered {
        assert_eq!(glyphs.font_runs.len(), 2);
        assert!(glyphs.font_runs[0].font_face.id().contains("Arial"));
        assert!(glyphs.font_runs[1].font_face.id().contains("Calibri"));
        assert_eq!(glyphs.font_runs[0].font_size_pt, 16.0);
        assert_eq!(glyphs.font_runs[1].font_size_pt, 11.0);
      } else {
        assert_eq!(glyphs.font_runs.len(), 1);
        assert!(glyphs.font_runs[0].font_face.id().contains("Arial"));
        assert_eq!(glyphs.font_runs[0].font_size_pt, 16.0);
      }
    }
  }

  #[test]
  fn word_symbol_fallback_reaches_pdf_glyphs_without_changing_drawingml() {
    let mut metrics = super::TextMetrics::new();
    let mut style = common::TextStyle {
      font_family: Some("Verdana".into()),
      font_size: common::Pt(10.0),
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    for word in [false, true, false, true] {
      style.wordprocessingml_symbol_fallback = word;
      let painted = super::text_style_from_common(&style);
      assert_eq!(painted.wordprocessingml_symbol_fallback, word);
      let glyphs = super::shaped_pdf_glyphs("■", &painted, 0.0, &mut metrics).unwrap();
      let expected = if word {
        "TimesNewRoman"
      } else {
        "SegoeUISymbol"
      };
      assert_eq!(glyphs.font_runs.len(), 1);
      assert!(glyphs.font_runs[0].font_face.id().contains(expected));
      assert!(
        glyphs.font_runs[0]
          .glyphs
          .iter()
          .all(|glyph| glyph.glyph_id != 0)
      );
    }
  }

  #[test]
  fn word_han_fallback_reaches_pdf_glyphs_after_slot_selection() {
    let mut metrics = super::TextMetrics::new();
    let mut common_style = common::TextStyle {
      font_family: Some("Calibri".into()),
      high_ansi_font_family: Some("Calibri".into()),
      east_asia_font_family: Some("Times New Roman".into()),
      font_size: common::Pt(12.0),
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    // MS-OI29500 2.1.88 selects ascii for EA=Times New Roman and equal
    // ascii/hAnsi. This keeps primary EA mapping separate from the missing
    // Han fallback policy whose PDF adapter/cache is under test.
    for word in [true, false, true, false] {
      common_style.wordprocessingml_han_fallback = word;
      let painted = super::text_style_from_common(&common_style);
      let glyphs = super::shaped_pdf_glyphs("地址块", &painted, 0.0, &mut metrics).unwrap();
      let expected = if word { "SimSun" } else { "MicrosoftYaHei" };
      assert!(glyphs.font_runs.iter().all(|run| {
        run.font_face.id().contains(expected) && run.glyphs.iter().all(|glyph| glyph.glyph_id != 0)
      }));
    }
    common_style.wordprocessingml_han_fallback = true;
    common_style.east_asia_font_family = Some("MS Mincho".into());
    let painted = super::text_style_from_common(&common_style);
    let glyphs = super::shaped_pdf_glyphs("地块", &painted, 0.0, &mut metrics).unwrap();
    assert_eq!(glyphs.font_runs.len(), 2);
    assert!(glyphs.font_runs[0].font_face.id().contains("MS-Mincho"));
    assert!(
      glyphs.font_runs[1]
        .font_face
        .id()
        .contains("MicrosoftYaHei")
    );
  }

  #[test]
  fn drawingml_chart_theme_fonts_reach_the_pdf_glyph_runs() {
    let common_style = common::TextStyle {
      font_family: Some("Calibri".into()),
      east_asia_font_family: Some("SimSun".into()),
      drawingml_japanese_font_family: Some("MS Mincho".into()),
      font_size: common::Pt(10.0),
      wordprocessingml_font_slots: true,
      bold: true,
      ..Default::default()
    };
    let painted = super::text_style_from_common(&common_style);
    let mut metrics = super::TextMetrics::new();
    let text = "軸ラベルA";
    let glyphs = super::shaped_pdf_glyphs(text, &painted, 0.0, &mut metrics).unwrap();
    assert_eq!(glyphs.font_runs.len(), 3);
    let simsun = glyphs.font_runs[0].font_face.clone();
    for (actual, (part, family)) in
      glyphs
        .font_runs
        .iter()
        .zip([("軸", "SimSun"), ("ラベル", "MS Mincho"), ("A", "Calibri")])
    {
      let explicit = super::TextStyle {
        font_family: Some(family.into()),
        font_size_pt: 10.0,
        bold: true,
        ..Default::default()
      };
      let expected = super::shaped_pdf_glyphs(part, &explicit, 0.0, &mut metrics).unwrap();
      assert_eq!(actual.font_face, expected.font_runs[0].font_face);
      assert_eq!(
        actual.glyphs.iter().map(|g| g.glyph_id).collect::<Vec<_>>(),
        expected.font_runs[0]
          .glyphs
          .iter()
          .map(|g| g.glyph_id)
          .collect::<Vec<_>>()
      );
    }
    let explicit_ea = common::TextStyle {
      drawingml_japanese_font_family: None,
      ..common_style
    };
    let painted = super::text_style_from_common(&explicit_ea);
    let glyphs = super::shaped_pdf_glyphs("軸ラベル", &painted, 0.0, &mut metrics).unwrap();
    assert!(glyphs.font_runs.iter().all(|run| run.font_face == simsun));
  }

  #[test]
  fn word_ligatures_keep_layout_advances_and_realized_outline_sizes() {
    let mut metrics = super::TextMetrics::new();
    for (logical, realized) in [(11.0, 11.04), (11.5, 11.52), (12.0, 12.0)] {
      for paragraph_bidi in [false, true] {
        let common::DisplayItem::Text(mut item) = text_item(point(100.0, 72.0), None, 0.0) else {
          unreachable!()
        };
        item.text = Cow::Borrowed("بلا بلا");
        item.paragraph_bidi = paragraph_bidi;
        item.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
        item.style.font_family = Some(Cow::Borrowed("Arial"));
        item.style.complex_font_family = Some(Cow::Borrowed("Arial"));
        item.style.font_size = common::Pt(realized);
        item.style.complex_font_size = Some(common::Pt(realized));
        item.style.layout_font_sizes = Some(common::LayoutFontSizes {
          primary: common::Pt(logical),
          complex: Some(common::Pt(logical)),
        });
        item.style.wordprocessingml_font_slots = true;
        item.style.wordprocessing_legacy_font_measurement = Some(false);
        item.style.right_to_left = Some(true);
        let source = super::text_item_from_common(&item);
        let layout = super::text_layout_glyphs(&source.text, &source.style, 0.0, &mut metrics)
          .expect("logical ligature run");
        let expected = layout
          .font_runs
          .iter()
          .flat_map(|run| {
            run
              .glyphs
              .iter()
              .map(move |glyph| glyph.x_advance * run.font_size_pt)
          })
          .collect::<Vec<_>>();
        assert!(expected.len() < item.text.chars().count());
        let text = super::PaintText::from_layout_text(source, None, None, 792.0, &mut metrics);
        let mut items = vec![super::PaintItem::Text(Box::new(text))];
        super::word_advances::realize(
          &mut items,
          &mut super::word_advances::NaturalMetricsCache::default(),
        );
        let super::PaintItem::Text(text) = &items[0] else {
          unreachable!()
        };
        let actual = text
          .portions
          .iter()
          .flat_map(|portion| portion.glyphs.iter().flatten())
          .flat_map(|run| {
            assert_eq!(run.font_size_pt, realized);
            run
              .glyphs
              .iter()
              .map(move |glyph| glyph.x_advance * run.font_size_pt)
          })
          .collect::<Vec<_>>();
        assert_eq!(actual.len(), expected.len());
        for (actual, expected) in actual.into_iter().zip(expected) {
          assert!((actual - expected).abs() < 0.00001);
        }
      }
    }
  }

  #[test]
  fn word_ideal_measurement_stays_separate_from_realized_paint_fonts() {
    use ooxmlsdk_layout::fonts::FontStyleRef;
    let mut metrics = super::TextMetrics::new();
    for legacy in [false, true] {
      // Office's ideal font and printer font differ even when both sizes
      // happen to be exactly 15pt. Font-size equality cannot merge the owners.
      let mut common_style = common::TextStyle {
        font_family: Some("Arial".into()),
        complex_font_family: Some("Arial".into()),
        font_size: common::Pt(15.0),
        complex_font_size: Some(common::Pt(15.0)),
        right_to_left: Some(true),
        wordprocessingml_font_slots: true,
        horizontal_scale: Some(1.03),
        wordprocessing_font_width_percent: Some(103),
        wordprocessing_legacy_font_measurement: Some(legacy),
        ..Default::default()
      };
      let logical = super::text_style_from_common(&common_style);
      let expected =
        super::shaped_pdf_glyphs("باء -", &logical, 0.0, &mut metrics).expect("logical test font");
      assert_eq!(
        logical.wordprocessing_measurement_profile(),
        Some((legacy, 103))
      );
      common_style.layout_font_sizes = Some(common::LayoutFontSizes {
        primary: common::Pt(15.0),
        complex: Some(common::Pt(15.0)),
      });
      let painted = super::text_style_from_common(&common_style);
      assert_eq!(common_style.wordprocessing_measurement_profile(), None);
      assert_eq!(painted.wordprocessing_measurement_profile(), None);
      let restored = super::text_layout_glyphs("باء -", &painted, 0.0, &mut metrics)
        .expect("same-size fonts still have distinct measurement profiles");
      assert_eq!(restored.width_pt, expected.width_pt);
      for (actual, expected) in restored.font_runs.iter().zip(&expected.font_runs) {
        for (actual, expected) in actual.glyphs.iter().zip(&expected.glyphs) {
          assert_eq!(actual.x_advance, expected.x_advance);
        }
      }
    }
  }

  #[test]
  fn highlight_width_uses_layout_sizes_without_scaling_absolute_spacing() {
    use super::{TextMetrics, TextStyle, shaped_pdf_glyphs, text_layout_glyphs};

    let mut metrics = TextMetrics::new();
    for text in ["darkYellow", "i Wm", "אב cd"] {
      for spacing in [0.0, 1.5] {
        for scale in [0.8, 1.0, 1.2] {
          let logical = TextStyle {
            font_family: Some(Cow::Borrowed("Arial")),
            font_size_pt: 11.0,
            complex_font_size_pt: Some(14.0),
            character_spacing_pt: spacing,
            horizontal_scale: Some(scale),
            ..Default::default()
          };
          let expected = shaped_pdf_glyphs(text, &logical, spacing, &mut metrics)
            .expect("test font must shape")
            .width_pt;
          let painted = TextStyle {
            font_size_pt: 11.04,
            complex_font_size_pt: Some(14.04),
            layout_font_sizes: Some(common::LayoutFontSizes {
              primary: common::Pt(11.0),
              complex: Some(common::Pt(14.0)),
            }),
            ..logical
          };
          assert_eq!(
            text_layout_glyphs(text, &painted, spacing, &mut metrics)
              .expect("logical highlight glyphs")
              .width_pt,
            expected
          );
          assert_eq!(painted.font_size_pt, 11.04);
          assert_eq!(painted.complex_font_size_pt, Some(14.04));
        }
      }
    }
    let plain = TextStyle::default();
    assert!(text_layout_glyphs("x", &plain, 0.0, &mut metrics).is_none());
  }

  #[test]
  fn highlight_layout_width_survives_paint_portion_segmentation() {
    let common::DisplayItem::Text(mut run) = text_item(point(10.0, 20.0), None, 0.0) else {
      unreachable!()
    };
    run.text = Cow::Borrowed("one-two");
    run.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
    run.style.font_family = Some(Cow::Borrowed("Arial"));
    run.style.font_size = common::Pt(11.04);
    run.style.highlight = Some(common::Color {
      r: 255,
      g: 255,
      b: 0,
      a: 255,
    });
    run.style.layout_font_sizes = Some(common::LayoutFontSizes {
      primary: common::Pt(11.0),
      complex: None,
    });
    let mut metrics = super::TextMetrics::new();
    let text = super::text_item_from_common(&run);
    let expected = super::text_layout_glyphs(&text.text, &text.style, 0.0, &mut metrics)
      .expect("logical glyphs")
      .width_pt;
    let painted = super::PaintText::from_layout_text(text, None, None, 600.0, &mut metrics);
    assert_eq!(painted.portions.len(), 3);
    let mut end = 10.0;
    for portion in &painted.portions {
      let rect = portion.highlight.expect("every portion highlighted");
      assert!((rect.x_pt - end).abs() < 0.0001);
      end += rect.width_pt;
    }
    assert!((end - 10.0 - expected).abs() < 0.0001);
    let mut original_run = run.clone();
    original_run.style.layout_font_sizes = None;
    let unchanged = super::PaintText::from_layout_text(
      super::text_item_from_common(&original_run),
      None,
      None,
      600.0,
      &mut metrics,
    );
    assert_eq!(painted.width_pt, unchanged.width_pt);
    assert_eq!(painted.baseline_y, unchanged.baseline_y);
    for (actual, original) in painted.portions.iter().zip(&unchanged.portions) {
      assert_eq!(actual.x_pt, original.x_pt);
      assert_eq!(actual.width_pt, original.width_pt);
    }
  }

  #[test]
  fn word_highlight_uses_shared_line_geometry_through_portion_splitting() {
    let common::DisplayItem::Text(mut run) = text_item(point(10.0, 20.0), None, 0.0) else {
      unreachable!()
    };
    run.text = Cow::Borrowed("one-two");
    run.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
    run.style.font_family = Some(Cow::Borrowed("Arial"));
    run.style.highlight = Some(common::Color {
      r: 0,
      g: 255,
      b: 255,
      a: 255,
    });
    let mut metrics = super::TextMetrics::new();
    // Native mixed-size controls use one shared line box. Extra Auto leading
    // lies below, minimum leading above; Exact lines retain their full box.
    for (height, before, after, inset, expected_top, expected_height) in [
      (48.0, 0.0, 0.0, 0.0, 20.0, 48.0),
      (48.0, 0.0, 24.0, 0.0, 20.0, 24.0),
      (48.0, 24.0, 0.0, 0.0, 44.0, 24.0),
      (12.0, 0.0, 0.0, 0.0, 20.0, 12.0),
      (48.0, 0.0, 24.0, 3.0, 23.0, 18.0),
      (30.0, 0.0, 0.0, 18.0, 32.0, 6.0),
    ] {
      run.style.wordprocessing_highlight_inset_pt = inset;
      for size in [8.0, 24.0] {
        run.style.font_size = common::Pt(size);
        run.wordprocessing_line_metrics = Some(common::WordprocessingLineMetrics {
          frame_origin_offset_x_pt: 0.0,
          frame_width_pt: 400.0,
          alignment: None,
          bottom_offset_pt: height,
          height_pt: height,
          baseline_from_bottom_pt: 4.0 + after,
          spacing_before_pt: before,
          spacing_after_pt: after,
        });
        let painted = super::PaintText::from_layout_text(
          super::text_item_from_common(&run),
          None,
          None,
          600.0,
          &mut metrics,
        );
        assert_eq!(painted.portions.len(), 3);
        for portion in painted.portions {
          let rect = portion.highlight.expect("highlighted portion");
          assert_eq!((rect.y_pt, rect.height_pt), (expected_top, expected_height));
        }
      }
    }
  }

  #[test]
  fn highlight_bounds_keep_windows_and_typographic_metrics_independent() {
    use ooxmlsdk_layout::text_metrics::TextVerticalMetrics;

    // Deliberately unequal alignment boxes, so half-leading cannot
    // accidentally produce the Windows result. Scale without a fitted offset.
    for scale in [0.5, 1.0, 2.0, 4.0] {
      let metrics = TextVerticalMetrics {
        font_design_unit_pt: 0.0,
        ascent_pt: 8.0 * scale,
        descent_pt: 2.0 * scale,
        windows_line_height_pt: 13.0 * scale,
        line_gap_pt: 2.0 * scale,
        baseline_offset_pt: 10.5 * scale,
        directwrite_baseline_offset_pt: 11.0 * scale,
        wordprocessingml_cjk_line_metrics: false,
      };
      for baseline in [0.0, 20.0, 100.0] {
        assert_eq!(
          super::text_highlight_vertical_bounds(baseline, metrics, true),
          (baseline - 10.5 * scale, 13.0 * scale)
        );
        assert_eq!(
          super::text_highlight_vertical_bounds(baseline, metrics, false),
          (baseline - 9.0 * scale, 12.0 * scale)
        );
        assert_eq!(
          super::text_highlight_vertical_bounds(
            baseline,
            TextVerticalMetrics {
              baseline_offset_pt: 0.0,
              ..metrics
            },
            true
          ),
          (baseline - 9.0 * scale, 12.0 * scale)
        );
      }
    }
  }

  fn point(x: f32, y: f32) -> common::Point {
    common::Point {
      x: common::Pt(x),
      y: common::Pt(y),
    }
  }

  fn rect(x: f32, y: f32, width: f32, height: f32) -> common::Rect {
    common::Rect {
      origin: point(x, y),
      size: common::Size {
        width: common::Pt(width),
        height: common::Pt(height),
      },
    }
  }

  fn text_item(
    origin: common::Point,
    rotation_center: Option<common::Point>,
    rotation_degrees: f32,
  ) -> common::DisplayItem<'static> {
    let style = common::TextStyle {
      rotation_degrees,
      ..common::TextStyle::default()
    };
    common::DisplayItem::Text(Box::new(common::TextRun {
      text: Cow::Borrowed("x"),
      origin,
      line_height: common::Pt(12.0),
      wordprocessing_line_metrics: None,
      origin_is_baseline: false,
      line_metrics_participant: true,
      paint_clip: None,
      page_culling_bounds: None,
      style,
      font_id: None,
      color: common::Color {
        r: 0,
        g: 0,
        b: 0,
        a: u8::MAX,
      },
      rotation_center,
      hyperlink_url: None,
      dynamic_field: None,
      form_widget_id: None,
      paragraph_bidi: false,
      word_spacing_pt: 0.0,
      preserve_text_portion: false,
      decoration_span_start_x: None,
      pdf_text_segmentation: common::PdfTextSegmentation::default(),
      source: None,
    }))
  }

  fn audit_text(text: super::PaintText<'_>) -> super::PdfFontAudit {
    super::conversion_font_audit_for_direct(&super::PaintDocument {
      pages: vec![super::PaintPage {
        width_pt: 595.32,
        height_pt: 841.92,
        items: vec![super::PaintItem::Text(Box::new(text))],
      }],
    })
  }

  #[test]
  fn metafile_surrogate_audit_distinguishes_a_literal_replacement_character() {
    let common::DisplayItem::Text(mut run) = text_item(point(72.0, 90.0), None, 0.0) else {
      unreachable!()
    };
    run.text = Cow::Borrowed("\u{fffd}");
    run.style.color = run.color;
    run.style.font_family = Some("Calibri".into());
    run.style.font_size = common::Pt(12.0);
    let mut item = super::text_item_from_common(&run);
    item.style.metafile_font = super::MetafileFont::UnpairedSurrogate;
    let mut text =
      super::PaintText::from_layout_text(item, None, None, 595.32, &mut super::TextMetrics::new());
    assert!(super::text_emits_glyphs(&text.item.style));
    let glyphs = &text.portions[0].glyphs.as_ref().unwrap()[0].glyphs;
    assert_eq!(glyphs.len(), 1);
    assert_eq!(glyphs[0].text_range, 0.."\u{fffd}".len());
    assert_eq!(glyphs[0].glyph_id, 0);
    assert_eq!(super::prepared_pdf_semantic_text(&text, None), " ");
    let audit = audit_text(text.clone());
    assert_eq!(audit.unpaired_surrogate_glyph_count, 1);
    assert!(audit.issues.is_empty());

    // Keep the same missing glyph. Only its origin changes.
    text.item.style.metafile_font = super::MetafileFont::Outline;
    assert_eq!(super::prepared_pdf_semantic_text(&text, None), "\u{fffd}");
    let audit = audit_text(text);
    assert_eq!(audit.unpaired_surrogate_glyph_count, 0);
    assert_eq!(audit.issues.len(), 1);
    assert_eq!(
      audit.issues[0].kind,
      crate::PdfFontAuditIssueKind::MissingGlyph
    );
  }

  #[test]
  fn bitmap_carrier_notdef_does_not_hide_visible_missing_glyphs() {
    let common::DisplayItem::Text(mut run) = text_item(point(72.0, 90.0), None, 0.0) else {
      unreachable!()
    };
    run.text = Cow::Borrowed("一");
    run.style.font_family = Some("Calibri".into());
    run.style.font_size = common::Pt(12.0);
    let mut item = super::text_item_from_common(&run);
    item.style.bitmap_semantic_text = true;
    item.style.opacity = 0.0;
    let text =
      super::PaintText::from_layout_text(item, None, None, 595.32, &mut super::TextMetrics::new());
    assert!(
      text
        .portions
        .iter()
        .flat_map(|p| p.glyphs.iter().flatten())
        .flat_map(|r| &r.glyphs)
        .all(|g| g.glyph_id == 0)
    );
    for bitmap in [true, false] {
      let mut text = text.clone();
      text.item.style.bitmap_semantic_text = bitmap;
      text.item.style.opacity = if bitmap { 0.0 } else { 1.0 };
      let audit = audit_text(text);
      assert_eq!(audit.issues.len(), usize::from(!bitmap));
      if !bitmap {
        assert_eq!(
          audit.issues[0].kind,
          crate::PdfFontAuditIssueKind::MissingGlyph
        );
      }
    }
  }

  #[test]
  fn excel_missing_private_use_keeps_one_searchable_run() {
    let common::DisplayItem::Text(mut run) = text_item(point(72.0, 90.0), None, 0.0) else {
      unreachable!()
    };
    run.text = Cow::Borrowed("ABC \u{f0f0} Test");
    run.origin_is_baseline = true;
    run.style = common::TextStyle {
      font_family: Some(Cow::Borrowed("Trebuchet MS")),
      font_size: common::Pt(9.96),
      color: run.color,
      use_windows_font_metrics: true,
      ..Default::default()
    };
    let mut metrics = super::TextMetrics::new();
    let text = super::PaintText::from_layout_text(
      super::text_item_from_common(&run),
      None,
      None,
      595.32,
      &mut metrics,
    );
    let mut items = [super::PaintItem::Text(Box::new(text))];
    super::embedded_fonts::FontBitmaps::new(crate::PdfDocumentKind::Xlsx, false, false).realize(
      &mut items,
      crate::PdfOptimizeFor::Print,
      595.32,
      841.92,
      &mut metrics,
    );
    let super::PaintItem::Group {
      items: children, ..
    } = &items[0]
    else {
      panic!("missing Excel bitmap")
    };
    let Some(super::PaintItem::Text(carrier)) = children.last() else {
      panic!("missing Excel extraction text")
    };
    assert!(matches!(children.first(), Some(super::PaintItem::Image(_))));
    assert_eq!(carrier.item.text, run.text);
    assert_eq!(carrier.item.style.font_family.as_deref(), Some("Calibri"));
    assert_eq!(carrier.item.style.opacity, 0.0);
    assert!(carrier.item.style.bitmap_semantic_text);
    assert_eq!(
      super::super::direct_tag::bitmap_text(&items[0])
        .unwrap()
        .item
        .text,
      run.text
    );
  }

  #[test]
  fn word_cff_bitmap_portions_keep_vector_suffixes_and_font_policy() {
    fn inspect<'a, 'doc>(
      items: &'a [super::PaintItem<'doc>],
      images: &mut usize,
      text: &mut Vec<(&'a str, f32)>,
      expected_carrier: &str,
    ) {
      for item in items {
        match item {
          super::PaintItem::Image(image) => {
            assert!(image.font_bitmap.is_some());
            assert!(image.width_pt > 0.0 && image.height_pt > 0.0);
            *images += 1;
          }
          super::PaintItem::Text(run) => {
            if run.item.style.opacity == 0.0 {
              assert!(
                run
                  .portions
                  .iter()
                  .flat_map(|p| p.glyphs.iter().flatten())
                  .all(|r| r.font_face.id().contains(expected_carrier)),
                "carrier {:?}: {:?}",
                run.item.text,
                run.portions
              );
            }
            text.push((&run.item.text, run.item.style.opacity));
          }
          super::PaintItem::Group { items, .. } => inspect(items, images, text, expected_carrier),
          _ => panic!("unexpected bitmap text paint"),
        }
      }
    }
    // Native crossed installed CID/name-keyed CFF controls. A Latin-1 glyph
    // in a name-keyed face is a counterexample to blanket non-ASCII bitmaps.
    for (ascii, high_ansi, source, bitmap, expected_images, expected_text) in [
      (
        "Liberation Serif",
        "Noto Serif CJK SC",
        "①.",
        false,
        1,
        vec![("①", 0.0), (".", 1.0)],
      ),
      (
        "Liberation Serif",
        "Noto Serif CJK SC",
        "①.",
        true,
        1,
        vec![("①", 0.0), (".", 1.0)],
      ),
      (
        "Noto Serif CJK SC",
        "Noto Serif CJK SC",
        "A①",
        false,
        1,
        vec![("A①", 0.0)],
      ),
      (
        "Noto Serif CJK SC",
        "Noto Serif CJK SC",
        "é",
        false,
        1,
        vec![("é", 0.0)],
      ),
      (
        "Noto Serif CJK SC",
        "Noto Serif CJK SC",
        "A",
        false,
        0,
        vec![("A", 1.0)],
      ),
      (
        "Noto Serif CJK SC",
        "Noto Serif CJK SC",
        "A",
        true,
        1,
        vec![("A", 0.0)],
      ),
      (
        "Linux Libertine O",
        "Linux Libertine O",
        "é",
        false,
        0,
        vec![("é", 1.0)],
      ),
      (
        "Linux Libertine O",
        "Linux Libertine O",
        "é",
        true,
        1,
        vec![("é", 0.0)],
      ),
      (
        "Noto Serif CJK SC",
        "Noto Serif CJK SC",
        "一",
        false,
        1,
        vec![("一", 0.0)],
      ),
    ] {
      let common::DisplayItem::Text(mut run) = text_item(point(72.0, 90.0), None, 0.0) else {
        unreachable!()
      };
      run.text = Cow::Borrowed(source);
      run.origin_is_baseline = true;
      run.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
      run.style = common::TextStyle {
        color: run.color,
        font_family: Some(Cow::Borrowed(ascii)),
        high_ansi_font_family: Some(Cow::Borrowed(high_ansi)),
        east_asia_font_family: Some(Cow::Borrowed(high_ansi)),
        wordprocessingml_font_hint: (source == "①.")
          .then_some(ooxmlsdk_fonts::WordprocessingFontTypeHint::EastAsia),
        font_size: common::Pt(12.0),
        use_windows_font_metrics: true,
        wordprocessingml_font_slots: true,
        ..common::TextStyle::default()
      };
      let mut metrics = super::TextMetrics::new();
      let paint = super::PaintText::from_layout_text(
        super::text_item_from_common(&run),
        None,
        None,
        595.32,
        &mut metrics,
      );
      let mut items = vec![super::PaintItem::Text(Box::new(paint))];
      super::embedded_fonts::FontBitmaps::new(crate::PdfDocumentKind::Docx, bitmap, false).realize(
        &mut items,
        crate::PdfOptimizeFor::Print,
        595.32,
        841.92,
        &mut metrics,
      );
      let mut images = 0;
      let mut text = Vec::new();
      inspect(
        &items,
        &mut images,
        &mut text,
        if high_ansi == "Linux Libertine O" {
          "Calibri"
        } else {
          "MingLiU-ExtB"
        },
      );
      assert_eq!(
        (images, text),
        (expected_images, expected_text),
        "{ascii}/{high_ansi} {source} bitmap={bitmap}"
      );
    }
  }

  #[test]
  fn word_emphasis_paints_with_requested_and_office_image_policies() {
    let common::DisplayItem::Text(mut text) = text_item(point(72.0, 90.0), None, 0.0) else {
      unreachable!()
    };
    text.text = Cow::Borrowed("Ai \u{a0}、");
    text.origin_is_baseline = true;
    text.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
    text.style = common::TextStyle {
      font_family: Some(Cow::Borrowed("Calibri")),
      font_size: common::Pt(11.04),
      wordprocessingml_font_slots: true,
      use_windows_font_metrics: true,
      wordprocessing_emphasis: Some(common::WordprocessingEmphasis::new(
        common::EmphasisMark::Dot,
        Some("ja-JP"),
      )),
      ..common::TextStyle::default()
    };
    let document = common::LayoutDocument {
      pages: vec![common::DisplayPage {
        setup: common::PageSetup {
          size: common::Size {
            width: common::Pt(612.0),
            height: common::Pt(792.0),
          },
          ..Default::default()
        },
        items: vec![common::DisplayItem::Text(text)],
        ..Default::default()
      }],
      ..Default::default()
    };
    for policy in [
      crate::PdfImageOptimizationPolicy::Requested,
      crate::PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(crate::PdfDocumentKind::Docx),
    ] {
      let mut options = crate::PdfOptions::default();
      options.images.optimization_policy = policy;
      let paint = super::prepare_for_direct(&document, &options);
      let texts = paint.pages[0]
        .items
        .iter()
        .filter_map(|item| match item {
          super::PaintItem::Text(text) => Some(text.as_ref()),
          _ => None,
        })
        .collect::<Vec<_>>();
      assert_eq!(texts.len(), 2);
      assert_eq!(texts[0].item.text, "Ai \u{a0}、");
      assert_eq!(
        texts[1].item.text, "．．．",
        "spaces are unmarked; punctuation is marked"
      );
      assert_eq!(texts[1].portions.len(), 3);
      for portion in &texts[1].portions {
        let runs = portion.glyphs.as_ref().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].glyphs.len(), 1);
        assert!((runs[0].font_size_pt - 11.04).abs() < 0.001);
        assert!((portion.baseline_y - (texts[0].baseline_y - 11.16)).abs() < 0.001);
      }
    }
  }

  #[test]
  fn word_paths_isolate_each_backslash_even_next_to_a_control_cell() {
    let common::DisplayItem::Text(mut run) = text_item(point(20.0, 30.0), None, 0.0) else {
      unreachable!()
    };
    run.text = Cow::Borrowed("  A/B \\\\中\u{15}\\ \u{15} D");
    for segmentation in [
      common::PdfTextSegmentation::WordLine,
      common::PdfTextSegmentation::WordScriptRuns {
        separate_controls: true,
      },
    ] {
      run.pdf_text_segmentation = segmentation;
      let ranges = super::text_portion_ranges(&super::text_item_from_common(&run));
      let parts = ranges
        .iter()
        .map(|(_, range)| &run.text[range.clone()])
        .collect::<Vec<_>>();
      assert_eq!(
        parts,
        ["  ", "A/B ", "\\", "\\", "中\u{15}", "\\", " ", "\u{15} D"]
      );
    }
    run.pdf_text_segmentation = common::PdfTextSegmentation::Line;
    assert_eq!(
      super::text_portion_ranges(&super::text_item_from_common(&run)).len(),
      1
    );
  }

  #[test]
  fn legacy_word_glyph_effect_preserves_decorated_edge_blanks() {
    let common::DisplayItem::Text(mut run) = text_item(point(20.0, 30.0), None, 0.0) else {
      unreachable!()
    };
    run.text = Cow::Borrowed("AV TEXT ");
    run.style.strikethrough = true;
    run.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
    let ordinary = super::text_portion_ranges(&super::text_item_from_common(&run));
    assert_eq!(ordinary.len(), 2);
    assert_eq!(ordinary[0].1, 0..7);
    assert_eq!(ordinary[1].1, 7..8);

    run.pdf_text_segmentation = common::PdfTextSegmentation::WordGlyphRun;
    run.preserve_text_portion = true;
    let effects = super::text_portion_ranges(&super::text_item_from_common(&run));
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].1, 0..8);
    assert!(run.pdf_text_segmentation.is_word_line());
  }

  #[test]
  fn trailing_spaces_keep_text_and_only_the_requested_decorations() {
    use common::TextDecorationEnd::{Underline, UnderlineAndStrike};
    let mut metrics = super::TextMetrics::new();
    let common::DisplayItem::Text(mut run) = text_item(point(20.0, 30.0), None, 0.0) else {
      unreachable!()
    };
    run.text = Cow::Borrowed("one two  ");
    run.style.underline = true;
    run.style.strikethrough = true;
    for (end, strike) in [(Underline(7), true), (UnderlineAndStrike(7), false)] {
      run.style.decoration_end = Some(end);
      let text = super::text_item_from_common(&run);
      let paint = super::PaintText::from_layout_text(text, None, None, 612.0, &mut metrics);
      let last = paint.portions.last().unwrap();
      assert_eq!(last.text_range, 7..9);
      assert!(last.underline.is_none());
      assert_eq!(last.strikethrough.is_some(), strike);
      assert!(
        paint.portions[..paint.portions.len() - 1]
          .iter()
          .all(|part| part.underline.is_some() && part.strikethrough.is_some())
      );
    }
  }

  #[test]
  fn decoration_spans_respect_disconnected_columns_and_explicit_tab_strokes() {
    let mut metrics = super::TextMetrics::new();
    let common::DisplayItem::Text(mut run) = text_item(point(20.0, 30.0), None, 0.0) else {
      unreachable!()
    };
    run.text = Cow::Borrowed("prefix");
    run.style.font_size = common::Pt(10.0);
    run.style.font_family = Some(Cow::Borrowed("Calibri"));
    run.style.underline = true;
    run.style.strikethrough = true;
    let first = super::text_item_from_common(&run);
    let mut next = first.clone();
    next.x_pt = first.x_pt + metrics.measure_text(&first.text, &first.style) + 100.0;
    next.text = Cow::Borrowed("suffix");
    let items = vec![
      super::PageItem::Text(Box::new(first)),
      super::PageItem::Text(Box::new(next)),
    ];
    let metadata = super::decoration_render_metadata(&items, &mut metrics);
    assert!(metadata.iter().all(|entry| !entry.suppress));
    assert!(metadata.iter().all(|entry| entry.span_start_x_pt.is_none()));
    let paints = items
      .into_iter()
      .map(|item| {
        let super::PageItem::Text(text) = item else {
          unreachable!()
        };
        super::PaintText::from_layout_text(*text, None, None, 612.0, &mut metrics)
      })
      .collect::<Vec<_>>();
    assert!(
      paints[0].portions[0].underline.as_ref().unwrap().x2_pt
        < paints[1].portions[0].underline.as_ref().unwrap().x1_pt
    );
    assert!(
      paints[0].portions[0].strikethrough.as_ref().unwrap().x2_pt
        < paints[1].portions[0].strikethrough.as_ref().unwrap().x1_pt
    );

    // A leading tab is an explicit decorated span, even though its empty
    // text item sits at the tab's end. Joining its following text must keep
    // the original starting edge rather than erase the carried stroke.
    let mut carrier = super::text_item_from_common(&run);
    carrier.text = Cow::Borrowed("");
    carrier.x_pt = 80.0;
    carrier.decoration_span_start_x_pt = Some(20.0);
    let mut following = carrier.clone();
    following.text = Cow::Borrowed("suffix");
    following.decoration_span_start_x_pt = None;
    let items = vec![
      super::PageItem::Text(Box::new(carrier)),
      super::PageItem::Text(Box::new(following)),
    ];
    let metadata = super::decoration_render_metadata(&items, &mut metrics);
    assert!(metadata[0].suppress);
    assert_eq!(metadata[1].span_start_x_pt, Some(20.0));
  }

  #[test]
  fn split_text_paint_retains_carried_decorations_without_repeating_blanks() {
    let mut metrics = super::TextMetrics::new();
    for contents in ["     ", "  text  "] {
      let common::DisplayItem::Text(mut run) = text_item(point(20.0, 30.0), None, 0.0) else {
        unreachable!()
      };
      run.text = Cow::Borrowed("prefix");
      run.style.font_size = common::Pt(10.0);
      run.style.font_family = Some(Cow::Borrowed("Calibri"));
      run.style.underline = true;
      run.style.strikethrough = true;
      let first = super::text_item_from_common(&run);
      let mut following = run.clone();
      following.origin.x.0 += metrics.measure_text("prefix", &first.style);
      following.text = Cow::Borrowed(contents);
      let last = super::text_item_from_common(&following);
      let items = vec![
        super::PageItem::Text(Box::new(first)),
        super::PageItem::Text(Box::new(last)),
      ];
      let metadata = super::decoration_render_metadata(&items, &mut metrics);
      assert!(metadata[0].suppress);
      assert_eq!(metadata[1].span_start_x_pt, Some(20.0));
      let super::PageItem::Text(mut last) = items.into_iter().last().unwrap() else {
        unreachable!()
      };
      last.decoration_span_start_x_pt = metadata[1].span_start_x_pt;
      let paint = super::PaintText::from_layout_text(*last, None, None, 612.0, &mut metrics);
      let ranges = paint
        .portions
        .iter()
        .map(|portion| portion.text_range.clone())
        .collect::<Vec<_>>();
      let expected = if contents.trim().is_empty() {
        std::iter::once(0..5).collect::<Vec<_>>()
      } else {
        vec![0..2, 2..6, 6..8]
      };
      assert_eq!(ranges, expected);
      assert_eq!(paint.portions[0].underline.as_ref().unwrap().x1_pt, 20.0);
      assert_eq!(
        paint.portions[0].strikethrough.as_ref().unwrap().x1_pt,
        20.0
      );
      for pair in paint.portions.windows(2) {
        assert_eq!(
          pair[0].underline.as_ref().unwrap().x2_pt,
          pair[1].underline.as_ref().unwrap().x1_pt
        );
        assert_eq!(
          pair[0].strikethrough.as_ref().unwrap().x2_pt,
          pair[1].strikethrough.as_ref().unwrap().x1_pt
        );
      }
    }
  }

  #[test]
  fn tracked_word_lines_match_native_font_and_device_advances() {
    // Independently observed MSLS input/output: regular/bold, kerned/simple,
    // signed pitch and design-unit measurement. Expected arrays are
    // native captures, never generated by the renderer under test.
    type NativeControl<'a> = (&'static str, bool, bool, f32, &'static str, &'a [i32]);
    let controls: &[NativeControl<'_>] = &[
      (
        "Calibri",
        true,
        true,
        -0.1_f32,
        "N012 SOFTWARE RELATED AV To 01234",
        &[
          60, 46, 45, 46, 20, 42, 61, 41, 45, 78, 55, 51, 44, 20, 51, 44, 37, 48, 45, 44, 56, 19,
          50, 53, 20, 37, 48, 20, 46, 46, 46, 45, 45,
        ],
      ),
      (
        "Calibri",
        true,
        true,
        0.1_f32,
        "N044 SOFTWARE RELATED AV To 01234",
        &[
          62, 47, 47, 48, 22, 44, 63, 42, 46, 80, 56, 53, 45, 22, 52, 46, 39, 49, 47, 46, 58, 22,
          52, 55, 21, 39, 50, 21, 47, 48, 47, 47, 47,
        ],
      ),
      (
        "Arial",
        false,
        false,
        -0.1_f32,
        "N048 SOFTWARE RELATED AV To 01234",
        &[
          65, 50, 50, 50, 25, 60, 71, 55, 55, 86, 60, 65, 60, 25, 66, 60, 50, 61, 55, 60, 65, 25,
          60, 60, 25, 55, 50, 25, 50, 50, 50, 50, 51,
        ],
      ),
      (
        "Arial",
        false,
        false,
        0.1_f32,
        "N080 SOFTWARE RELATED AV To 01234",
        &[
          67, 52, 52, 52, 27, 61, 73, 57, 56, 88, 62, 67, 61, 27, 67, 62, 51, 62, 57, 62, 67, 27,
          62, 61, 27, 57, 51, 27, 52, 52, 52, 51, 51,
        ],
      ),
      (
        "Times New Roman",
        false,
        true,
        -0.1_f32,
        "N104 SOFTWARE RELATED AV To 01234",
        &[
          65, 45, 45, 45, 22, 50, 65, 50, 55, 76, 66, 60, 55, 22, 60, 55, 56, 55, 56, 55, 65, 17,
          54, 64, 20, 49, 45, 22, 45, 45, 45, 45, 45,
        ],
      ),
      (
        "Times New Roman",
        false,
        true,
        0.1_f32,
        "N136 SOFTWARE RELATED AV To 01234",
        &[
          67, 47, 47, 47, 24, 52, 66, 52, 57, 78, 67, 61, 57, 24, 62, 57, 57, 56, 57, 57, 67, 19,
          55, 66, 22, 50, 47, 24, 46, 47, 47, 46, 46,
        ],
      ),
    ];
    // Word 97 line breaking, Times New Roman at 14pt (printed at 14.04pt).
    // The exported PDF has 36 origins, hence 35 observable advances.
    const REPEATED: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let mut expanded = [86; 35];
    for i in [10, 21, 32] {
      expanded[i] = 85;
    }
    let legacy_controls: &[NativeControl<'_>] = &[
      ("Times New Roman", false, false, -0.15, REPEATED, &[83; 35]),
      ("Times New Roman", false, false, 0.20, REPEATED, &expanded),
    ];
    let mut metrics = super::TextMetrics::new();
    for (legacy, &(family, bold, kerning, pitch, source, expected)) in controls
      .iter()
      .map(|control| (false, control))
      .chain(legacy_controls.iter().map(|control| (true, control)))
    {
      let common::DisplayItem::Text(mut run) = text_item(point(72.0, 100.0), None, 0.0) else {
        unreachable!()
      };
      run.text = Cow::Borrowed(source);
      run.origin_is_baseline = true;
      run.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
      run.style = common::TextStyle {
        font_family: Some(Cow::Borrowed(family)),
        font_size: common::Pt(if legacy { 14.04 } else { 11.04 }),
        layout_font_sizes: Some(common::LayoutFontSizes {
          primary: common::Pt(if legacy { 14.0 } else { 11.0 }),
          complex: None,
        }),
        bold,
        kerning_minimum_size: Some(common::Pt(if kerning { 1.0 } else { 200.0 })),
        character_spacing: common::Pt(pitch),
        use_windows_font_metrics: true,
        wordprocessingml_font_slots: true,
        wordprocessing_legacy_font_measurement: Some(legacy),
        ..common::TextStyle::default()
      };
      let text = super::PaintText::from_layout_text(
        super::text_item_from_common(&run),
        None,
        None,
        595.32,
        &mut metrics,
      );
      let mut items = vec![super::PaintItem::Text(Box::new(text))];
      super::word_advances::realize(
        &mut items,
        &mut super::word_advances::NaturalMetricsCache::default(),
      );
      let super::PaintItem::Text(text) = &items[0] else {
        unreachable!()
      };
      let actual = text
        .portions
        .iter()
        .flat_map(|p| p.glyphs.iter().flatten())
        .flat_map(|r| {
          r.glyphs
            .iter()
            .map(move |g| (g.x_advance * r.font_size_pt / 0.12).round() as i32)
        })
        .collect::<Vec<_>>();
      assert_eq!(actual.len(), expected.len() + usize::from(legacy));
      assert_eq!(
        &actual[..expected.len()],
        expected,
        "{family} bold={bold} kern={kerning} pitch={pitch}"
      );
    }
  }

  #[test]
  fn detached_word_lines_keep_native_advances_and_independent_group_owners() {
    fn glyph_advances(items: &[super::PaintItem<'_>]) -> Vec<f32> {
      items
        .iter()
        .flat_map(|item| {
          let super::PaintItem::Text(text) = item else {
            panic!("test line must contain text");
          };
          text.portions.iter().flat_map(|portion| {
            portion.glyphs.iter().flatten().flat_map(|run| {
              run
                .glyphs
                .iter()
                .map(|glyph| glyph.x_advance * run.font_size_pt)
            })
          })
        })
        .collect()
    }
    fn positions(items: &[super::PaintItem<'_>]) -> Vec<f32> {
      items
        .iter()
        .flat_map(|item| {
          let super::PaintItem::Text(text) = item else {
            panic!("test line must contain text");
          };
          text.portions.iter().flat_map(|portion| {
            [portion.x_pt, portion.baseline_y, portion.width_pt]
              .into_iter()
              .chain(portion.glyphs.iter().flatten().flat_map(|run| {
                run
                  .glyphs
                  .iter()
                  .map(|glyph| glyph.x_advance * run.font_size_pt)
              }))
          })
        })
        .collect()
    }
    fn group(items: Vec<super::PaintItem<'_>>) -> super::PaintItem<'_> {
      super::PaintItem::Group {
        recording: None,
        mask: None,
        clip: None,
        transform: None,
        blend_mode: common::BlendMode::Normal,
        opacity: 1.0,
        flatten_identity: false,
        items,
      }
    }
    let mut metrics = super::TextMetrics::new();
    let common::DisplayItem::Text(mut first) = text_item(point(60.96, 100.0), None, 0.0) else {
      unreachable!()
    };
    first.text = Cow::Borrowed("Universal PROBE ");
    first.origin_is_baseline = true;
    first.pdf_text_segmentation = common::PdfTextSegmentation::WordLine;
    first.style = common::TextStyle {
      font_family: Some(Cow::Borrowed("Calibri")),
      font_size: common::Pt(14.04),
      layout_font_sizes: Some(common::LayoutFontSizes {
        primary: common::Pt(14.0),
        complex: None,
      }),
      use_windows_font_metrics: true,
      wordprocessingml_font_slots: true,
      ..common::TextStyle::default()
    };
    let logical_width = super::text_layout_glyphs(
      &first.text,
      &super::text_style_from_common(&first.style),
      0.0,
      &mut metrics,
    )
    .unwrap()
    .width_pt;
    let mut second = first.clone();
    second.text = Cow::Borrowed("minimum WHITE 01234");
    second.origin.x.0 += logical_width;
    second.color.r = 255;
    let runs = [first, second];
    let mut paint = |owner| {
      runs
        .iter()
        .map(|run| {
          super::PaintItem::Text(Box::new(super::PaintText::from_layout_text(
            super::text_item_from_common(run),
            owner,
            None,
            612.0,
            &mut metrics,
          )))
        })
        .collect::<Vec<_>>()
    };
    let mut owned = paint(Some(super::PaintLineOwner {
      frame_index: 7,
      line_index: 3,
      frame_kind: super::FollowFrameKind::Paragraph,
      clip: None,
    }));
    let mut detached = paint(None);
    let mut outlined = paint(None);
    let mut independent_outline = paint(None);
    for items in [&mut outlined, &mut independent_outline] {
      for item in items {
        let super::PaintItem::Text(text) = item else {
          unreachable!()
        };
        text.item.style.pdf_glyph_outline_options = Some(common::PdfGlyphOutlineOptions {
          wordprocessing_outline: true,
          ..Default::default()
        });
        text.item.origin_is_baseline = false;
      }
    }
    for item in &mut independent_outline {
      let super::PaintItem::Text(text) = item else {
        unreachable!()
      };
      text
        .item
        .style
        .pdf_glyph_outline_options
        .as_mut()
        .unwrap()
        .transform = Some(common::Transform::default());
    }
    let before = positions(&detached);
    let advances_before = glyph_advances(&detached);
    let mut separate_stories = vec![group(paint(None)), group(paint(None))];
    let mut separate_clips = Vec::new();
    for x_pt in [0.0, 1.0] {
      let mut clipped = paint(None);
      for item in &mut clipped {
        let super::PaintItem::Text(text) = item else {
          unreachable!()
        };
        for portion in &mut text.portions {
          portion.clip = Some(super::PaintClipRect {
            x_pt,
            y_pt: 0.0,
            width_pt: 612.0,
            height_pt: 792.0,
          });
        }
      }
      separate_clips.extend(clipped);
    }
    // Flattened cells may share their group, baseline and clip without
    // sharing a logical line. A real gap must not move either origin.
    let mut separate_cells = paint(None);
    for (item, offset) in separate_cells.iter_mut().zip([8.19, 100.0]) {
      let super::PaintItem::Text(text) = item else {
        unreachable!()
      };
      text.item.x_pt += offset;
      for portion in &mut text.portions {
        portion.x_pt += offset;
      }
    }
    let cells_before = positions(&separate_cells);
    let mut opposites = paint(None);
    for item in &mut opposites {
      let super::PaintItem::Text(text) = item else {
        unreachable!()
      };
      text.item.origin_is_baseline = false;
    }
    let mut cache = super::word_advances::NaturalMetricsCache::default();
    for items in [
      &mut owned,
      &mut detached,
      &mut outlined,
      &mut independent_outline,
      &mut separate_stories,
      &mut separate_clips,
      &mut separate_cells,
      &mut opposites,
    ] {
      super::word_advances::realize(items, &mut cache);
    }
    let expected = positions(&owned);
    assert_ne!(
      glyph_advances(&owned),
      advances_before,
      "native advance path must run independently of origin rounding"
    );
    assert_eq!(positions(&detached), expected);
    assert_eq!(positions(&outlined), expected);
    assert_eq!(glyph_advances(&outlined), glyph_advances(&owned));
    assert_eq!(positions(&independent_outline), before);
    assert_eq!(glyph_advances(&independent_outline), advances_before);
    assert_eq!(positions(&opposites), before);
    assert_eq!(positions(&separate_cells), cells_before);
    for items in separate_clips.chunks_exact(runs.len()) {
      assert_eq!(positions(items), expected, "distinct clips stay separate");
    }
    for item in separate_stories {
      let super::PaintItem::Group { items, .. } = item else {
        unreachable!()
      };
      assert_eq!(
        positions(&items),
        expected,
        "overlapping stories stay separate"
      );
    }
    for item in detached {
      let super::PaintItem::Text(text) = item else {
        unreachable!()
      };
      assert_eq!(text.source_frame_index, None);
      assert_eq!(text.source_line_index, None);
      assert_eq!(text.baseline_y, 100.0);
    }
  }

  #[test]
  fn rtl_word_lines_realize_shared_baselines_without_changing_horizontal_positions() {
    let mut metrics = super::TextMetrics::new();
    let mut cache = super::word_advances::NaturalMetricsCache::default();
    for multiple in [1.0, 1.5] {
      for shift in [0.0, 3.0, 4.5] {
        let common::DisplayItem::Text(mut run) = text_item(point(340.0, 72.0), None, 0.0) else {
          unreachable!()
        };
        run.text = Cow::Borrowed("אבגדה 12");
        run.paragraph_bidi = true;
        run.style.font_family = Some(Cow::Borrowed("Times New Roman"));
        run.style.font_size = common::Pt(12.0);
        run.style.baseline_shift = common::Pt(shift);
        let natural = 13.798828;
        let after = natural * (multiple - 1.0);
        run.line_height = common::Pt(natural * multiple);
        run.wordprocessing_line_metrics = Some(common::WordprocessingLineMetrics {
          frame_origin_offset_x_pt: -250.0,
          frame_width_pt: 415.3,
          alignment: None,
          bottom_offset_pt: natural * multiple,
          height_pt: natural * multiple,
          baseline_from_bottom_pt: 2.595703 + after,
          spacing_before_pt: 0.0,
          spacing_after_pt: after,
        });
        let text = super::PaintText::from_layout_text(
          super::text_item_from_common(&run),
          None,
          None,
          595.32,
          &mut metrics,
        );
        let horizontal = text
          .portions
          .iter()
          .map(|p| (p.x_pt, p.width_pt))
          .collect::<Vec<_>>();
        assert!(!horizontal.is_empty());
        assert!(
          horizontal
            .iter()
            .all(|(x, width)| x.is_finite() && width.is_finite())
        );
        let mut items = vec![super::PaintItem::Text(Box::new(text))];
        super::word_advances::realize(&mut items, &mut cache);
        let super::PaintItem::Text(text) = &items[0] else {
          unreachable!()
        };
        assert!((text.baseline_y - (83.16 - shift)).abs() < 0.001);
        for (portion, expected) in text.portions.iter().zip(horizontal) {
          assert_eq!((portion.x_pt, portion.width_pt), expected);
          assert!((portion.baseline_y - text.baseline_y).abs() < 0.001);
        }
      }
    }
  }

  #[test]
  fn resolved_cell_baselines_survive_missing_page_frame_owners() {
    let mut metrics = super::TextMetrics::new();
    for shift in [-2.0, 0.0, 3.0] {
      let common::DisplayItem::Text(mut text) = text_item(point(59.75, 66.16), None, 0.0) else {
        unreachable!()
      };
      text.style.baseline_shift = common::Pt(shift);
      let table_owner = Some(super::PaintLineOwner {
        frame_index: 0,
        line_index: 0,
        frame_kind: super::FollowFrameKind::Table,
        clip: None,
      });
      let owned_baseline = super::PaintText::from_layout_text(
        super::text_item_from_common(&text),
        table_owner,
        None,
        612.0,
        &mut metrics,
      )
      .baseline_y;
      text.origin_is_baseline = true;
      let flattened = super::PaintText::from_layout_text(
        super::text_item_from_common(&text),
        None,
        Some(20.0),
        612.0,
        &mut metrics,
      );
      assert_eq!(flattened.baseline_y, owned_baseline);
      assert_eq!(flattened.baseline_y, 66.16 - shift);
      let flattened_baseline = flattened.baseline_y;
      drop(flattened);
      text.origin_is_baseline = false;
      let paragraph = super::PaintText::from_layout_text(
        super::text_item_from_common(&text),
        None,
        Some(20.0),
        612.0,
        &mut metrics,
      );
      assert!((paragraph.baseline_y - flattened_baseline - 20.0).abs() < 0.0001);
    }
  }

  fn table_cell_fragment(
    bounds: common::Rect,
    item_range: std::ops::Range<usize>,
  ) -> common::FrameFragment {
    common::FrameFragment {
      kind: common::FrameFragmentKind::TableCell,
      split: common::FragmentSplitKind::Complete,
      index: 0,
      row_index: 0,
      cell_index: Some(0),
      item_range: common::ItemRange {
        start: item_range.start,
        end: item_range.end,
      },
      bounds: Some(bounds),
    }
  }

  fn glyph(text_range: std::ops::Range<usize>) -> PaintGlyph {
    PaintGlyph {
      glyph_id: 1,
      text_range,
      x_advance: 1.0,
      x_offset: 0.0,
      y_offset: 0.0,
      y_advance: 0.0,
      bounds_em: None,
    }
  }

  #[test]
  fn semantic_text_transforms_keep_layout_text_and_change_only_source_backed_pdf_mappings() {
    assert_eq!(word_small_caps_semantic_text("Xxxx", true), "XXXX");
    assert_eq!(word_small_caps_semantic_text("Xxxx", false), "Xxxx");
    assert_eq!(word_small_caps_semantic_text("ı", true), "ı");
    assert_eq!(word_no_break_hyphen_semantic_text("A\u{2011}B"), "A-B");
    assert_eq!(word_no_break_hyphen_semantic_text("A-B"), "A-B");

    assert_eq!(
      symbol_font_semantic_text("\u{f0b7}", Some("Symbol"), None),
      "\u{2022}"
    );
    assert_eq!(
      symbol_font_semantic_text("\u{f020}\u{f0fc}", Some("Wingdings"), None),
      "\u{2002}\u{2713}"
    );
    assert_eq!(
      symbol_font_semantic_text("\u{f097}\u{f0a3}", Some("Wingdings 2"), None),
      "\u{2981}\u{25a1}"
    );
    assert_eq!(
      symbol_font_semantic_text("\u{f07d}", Some("Wingdings 3"), None),
      "\u{1f782}"
    );
    for kind in [
      crate::PdfDocumentKind::Docx,
      crate::PdfDocumentKind::Xlsx,
      crate::PdfDocumentKind::Pptx,
    ] {
      for (text, family) in [("\u{f07d}", "Wingdings 3"), ("\u{f097}", "Wingdings 2")] {
        assert!(
          matches!(symbol_font_semantic_text(text, Some(family), Some(kind)), Cow::Borrowed(value) if value == text)
        );
      }
    }
    assert_eq!(
      symbol_font_semantic_text("\u{f067}\u{f06e}", Some("Webdings"), None),
      "\u{2b1b}\u{2b24}"
    );
    assert_eq!(
      symbol_font_semantic_text("\u{f04c}\u{f04d}\u{f04f}", Some("MT Extra"), None),
      "\u{22ef}\u{22ee}\u{22f1}"
    );
    assert_eq!(
      symbol_font_semantic_text("o", Some("Bookshelf Symbol 7"), None),
      "\u{f06f}"
    );
    assert_eq!(
      symbol_font_semantic_text("\u{f0b7}", Some("Calibri"), None),
      "\u{f0b7}"
    );
  }

  #[test]
  fn symbol_bullet_byte_alias_preserves_glyphs_and_remaps_utf8_clusters() {
    let source = "A\u{00b7}B\u{f0b7}";
    for family in ["Symbol", "SymbolMT", "sYmBoL"] {
      let semantic = symbol_font_semantic_text(source, Some(family), None);
      assert_eq!(semantic, "A\u{2022}B\u{2022}");
      let glyphs = [glyph(0..1), glyph(1..3), glyph(3..4), glyph(4..7)];
      let remapped = remap_glyph_text_ranges(&glyphs, source, &semantic).unwrap();
      for (index, range) in [0..1, 1..4, 4..5, 5..8].into_iter().enumerate() {
        assert_eq!(remapped[index].text_range, range);
        assert_eq!(remapped[index].glyph_id, glyphs[index].glyph_id);
        assert_eq!(remapped[index].x_advance, glyphs[index].x_advance);
      }
    }
    for family in [None, Some("Arial"), Some("Calibri"), Some("Symbol Bold")] {
      assert!(matches!(
        symbol_font_semantic_text(source, family, None),
        Cow::Borrowed(_)
      ));
    }
  }

  #[test]
  fn office_symbol_semantics_keep_private_selectors_and_shaped_glyphs() {
    // Native legacy selectors keep their source codes even where Adobe's
    // portable Symbol table supplies a Greek letter or mathematical operator.
    let private = "\u{f02a}\u{f031}\u{f061}\u{f062}\u{f0a3}\u{f0d5}\u{f0e8}";
    let source = "\u{f062}\u{f0d3}\u{f0e3}\u{f0ae}\u{f0be}";
    for family in ["Symbol", "SymbolMT", "sYmBoL"] {
      assert!(matches!(
        symbol_font_semantic_text(private, Some(family), None),
        Cow::Borrowed(_)
      ));
      let semantic = symbol_font_semantic_text(source, Some(family), None);
      assert_eq!(semantic, "\u{f062}©©→\u{23af}");
      let glyphs = [
        glyph(0..3),
        glyph(3..6),
        glyph(6..9),
        glyph(9..12),
        glyph(12..15),
      ];
      let remapped = remap_glyph_text_ranges(&glyphs, source, &semantic).unwrap();
      for (index, range) in [0..3, 3..5, 5..7, 7..10, 10..13].into_iter().enumerate() {
        assert_eq!(remapped[index].text_range, range);
        assert_eq!(remapped[index].glyph_id, glyphs[index].glyph_id);
        assert_eq!(remapped[index].x_advance, glyphs[index].x_advance);
        assert_eq!(remapped[index].x_offset, glyphs[index].x_offset);
        assert_eq!(remapped[index].y_offset, glyphs[index].y_offset);
      }
    }
    for family in [None, Some("Arial"), Some("Calibri"), Some("Symbol Bold")] {
      assert!(matches!(
        symbol_font_semantic_text(source, family, None),
        Cow::Borrowed(_)
      ));
    }
  }

  #[test]
  fn webdings_map_symbols_remap_semantics_without_changing_glyphs() {
    let source = "\u{f045}\u{f04a}\u{f049}";
    let semantic = symbol_font_semantic_text(source, Some("wEbDiNgS"), None);
    assert_eq!(semantic, "\u{1f3dc}\u{1f3dd}\u{26f1}");
    let glyphs = [glyph(0..3), glyph(3..6), glyph(6..9)];
    let remapped = remap_glyph_text_ranges(&glyphs, source, &semantic).unwrap();
    for (index, expected_range) in [0..4, 4..8, 8..11].into_iter().enumerate() {
      assert_eq!(remapped[index].text_range, expected_range);
      assert_eq!(remapped[index].glyph_id, glyphs[index].glyph_id);
      assert_eq!(remapped[index].x_advance, glyphs[index].x_advance);
    }
    assert_eq!(
      symbol_font_semantic_text(source, Some("Calibri"), None),
      source
    );
    assert_eq!(
      symbol_font_semantic_text("\u{f04a}", Some("Wingdings"), None),
      "\u{263a}"
    );
    assert_eq!(
      symbol_font_semantic_text("\u{e225}", Some("ZBFH"), None),
      "\u{e225}"
    );
  }

  #[test]
  fn legacy_symbol_missing_selectors_keep_font_scope_and_unknown_private_use() {
    for family in ["Symbol", "SymbolMT", "sYmBoLmT"] {
      assert_eq!(
        symbol_font_semantic_text("\u{f0de}", Some(family), None),
        "\u{f0de}"
      );
    }
    for family in ["Wingdings", "wInGdInGs"] {
      assert_eq!(
        symbol_font_semantic_text("\u{f0a8}\u{f0e8}", Some(family), None),
        "\u{f0a8}\u{2794}"
      );
      assert_eq!(
        symbol_font_semantic_text("\u{f0e8}\u{2794}\u{1f87a}", Some(family), None),
        "\u{2794}\u{2794}\u{1f87a}"
      );
    }
    let selectors = "\u{f0a8}\u{f0e8}\u{f0de}";
    for family in [
      None,
      Some("Calibri"),
      Some("Wingdings 2"),
      Some("Wingdings2"),
      Some("Wingdings 3"),
      Some("Webdings"),
      Some("Symbol Bold"),
    ] {
      let semantic = symbol_font_semantic_text(selectors, family, None);
      assert_eq!(semantic, selectors, "unrelated font {family:?}");
      assert!(matches!(semantic, Cow::Borrowed(_)));
    }
    // Office normalizes Wingdings E8 but retains Symbol's legacy selector.
    assert_eq!(
      symbol_font_semantic_text("\u{f0e8}", Some("Symbol"), None),
      "\u{f0e8}"
    );
    for family in ["Symbol", "Wingdings"] {
      let unknown = "\u{f0ff}\u{e225}\u{e004}";
      assert_eq!(
        symbol_font_semantic_text(unknown, Some(family), None),
        unknown
      );
      // Ordinary Unicode scalars are not F000-offset legacy selectors.
      let ordinary = "\u{00a8}\u{00e8}\u{00de}";
      assert_eq!(
        symbol_font_semantic_text(ordinary, Some(family), None),
        ordinary
      );
    }
  }

  #[test]
  fn legacy_symbol_office_square_selector_preserves_its_private_use_encoding() {
    // Office retains F0A8 in tdf138899's PDF 1.4 output. A standardized
    // pictograph exists, but substituting it changes the extracted text.
    for family in ["Wingdings", "wInGdInGs"] {
      let semantic = symbol_font_semantic_text("\u{f0a8}", Some(family), None);
      assert_eq!(semantic, "\u{f0a8}");
      assert!(matches!(semantic, Cow::Borrowed(_)));
    }
  }

  #[test]
  fn legacy_symbol_scalar_ranges_preserve_all_glyph_metrics_and_visual_order() {
    let source = "A\u{f04d}\u{f04d}B\u{e225}";
    let semantic = symbol_font_semantic_text(source, Some("Wingdings"), None);
    assert_eq!(semantic, "A\u{1f4a3}\u{1f4a3}B\u{e225}");
    assert_eq!((source.len(), semantic.len()), (11, 13));
    let source_ranges = [0..1, 1..4, 4..7, 4..7, 7..8, 8..11];
    let semantic_ranges = [0..1, 1..5, 5..9, 5..9, 9..10, 10..13];
    let ids = [17, 42, 91, 92, 3, 99];
    let advances = [0.75, 1.25, 0.0, 1.5, 0.25, 0.5];
    let y_advances = [0.0, 0.125, 0.0, -0.125, 0.25, 0.0];
    let glyphs = source_ranges
      .iter()
      .enumerate()
      .map(|(index, range)| PaintGlyph {
        glyph_id: ids[index],
        text_range: range.clone(),
        x_advance: advances[index],
        x_offset: index as f32 * 0.125 - 0.25,
        y_offset: index as f32 * -0.0625,
        y_advance: y_advances[index],
        bounds_em: Some(super::PdfGlyphBoundsDiagnostics {
          x_min_em: -0.125,
          y_min_em: -0.25,
          x_max_em: 0.75 + index as f32 * 0.125,
          y_max_em: 1.0,
        }),
      })
      .collect::<Vec<_>>();
    for reverse in [false, true] {
      let mut visual_glyphs = glyphs.clone();
      let mut expected_ranges = semantic_ranges.clone();
      if reverse {
        visual_glyphs.reverse();
        expected_ranges.reverse();
      }
      let remapped = remap_glyph_text_ranges(&visual_glyphs, source, &semantic)
        .expect("one-to-one scalars must preserve shared clusters and visual order");
      assert_eq!(remapped.len(), visual_glyphs.len());
      for ((before, after), expected) in visual_glyphs
        .iter()
        .zip(remapped.iter())
        .zip(expected_ranges)
      {
        assert_eq!(after.text_range, expected);
        assert_eq!(after.glyph_id, before.glyph_id);
        assert_eq!(after.x_advance.to_bits(), before.x_advance.to_bits());
        assert_eq!(after.y_advance.to_bits(), before.y_advance.to_bits());
        assert_eq!(after.x_offset.to_bits(), before.x_offset.to_bits());
        assert_eq!(after.y_offset.to_bits(), before.y_offset.to_bits());
        assert_eq!(after.bounds_em, before.bounds_em);
        assert!(semantic.get(after.text_range.clone()).is_some());
      }
    }
    // Remapping cannot mutate the original glyph run used for visible outlines.
    for (glyph, original_range) in glyphs.iter().zip(source_ranges) {
      assert_eq!(glyph.text_range, original_range);
    }
    assert!(remap_glyph_text_ranges(&[glyph(2..4)], source, &semantic).is_none());
    assert!(remap_glyph_text_ranges(&glyphs, source, "expanded into extra scalars").is_none());
  }

  #[test]
  fn legacy_symbol_office_arrow_keeps_the_original_glyph_run_borrowed() {
    let source = "A\u{f0e8}B";
    let semantic = symbol_font_semantic_text(source, Some("Wingdings"), None);
    assert_eq!(semantic, "A\u{2794}B");
    let glyphs = [glyph(0..1), glyph(1..4), glyph(4..5)];
    let remapped = remap_glyph_text_ranges(&glyphs, source, &semantic)
      .expect("the compatibility scalar keeps the source byte boundaries");
    assert!(matches!(remapped, Cow::Borrowed(_)));
    assert!(std::ptr::eq(remapped.as_ref(), glyphs.as_slice()));
  }

  #[test]
  fn semantic_range_remapping_is_scalar_indexed_and_rejects_non_bijective_substitutions() {
    let source = "\u{f04d}x";
    let semantic = "\u{1f4a3}x";
    let glyphs = [glyph(0..3), glyph(3..4)];
    let remapped = remap_glyph_text_ranges(&glyphs, source, semantic)
      .expect("one-to-one scalar substitution must remap");
    assert_eq!(remapped[0].text_range, 0..4);
    assert_eq!(remapped[1].text_range, 4..5);
    assert!(remap_glyph_text_ranges(&[glyph(0..1)], "A", "AA").is_none());
  }

  #[test]
  fn curly_quotation_pressure_survives_pdf_style_adapter() {
    use ooxmlsdk_layout::fonts::FontStyleRef;

    let mut metrics = ooxmlsdk_layout::text_metrics::TextMetrics::new();
    let mut style = common::TextStyle {
      font_family: Some(Cow::Borrowed("Calibri")),
      east_asia_font_family: Some(Cow::Borrowed("SimSun")),
      font_size: common::Pt(15.0),
      kerning_minimum_size: Some(common::Pt(500.0)),
      wordprocessingml_font_slots: true,
      wordprocessingml_font_hint: Some(ooxmlsdk_fonts::WordprocessingFontTypeHint::EastAsia),
      cjk_punctuation_compression_ratio: 1.0,
      cjk_bracket_compression_ratio: 1.0,
      ..Default::default()
    };
    for ratio in [0.0, 1.0, 0.4, 0.0] {
      style.cjk_quotation_compression_ratio = ratio;
      let paint = text_style_from_common(&style);
      assert_eq!(paint.cjk_quotation_compression_ratio(), ratio);
      for quotation in ['“', '”', '‘', '’'] {
        let text = format!("甲{quotation}乙");
        let expected = 45.0 - 7.5 * ratio;
        assert!((metrics.measure_text(&text, &style) - expected).abs() < 0.001);
        assert!((metrics.measure_text(&text, &paint) - expected).abs() < 0.001);
      }
    }
  }

  #[test]
  fn western_bracket_compression_survives_pdf_style_adapter() {
    let mut metrics = ooxmlsdk_layout::text_metrics::TextMetrics::new();
    let style = common::TextStyle {
      font_family: Some(Cow::Borrowed("Calibri")),
      east_asia_font_family: Some(Cow::Borrowed("宋体")),
      font_size: common::Pt(10.0),
      kerning_minimum_size: Some(common::Pt(f32::INFINITY)),
      wordprocessingml_font_slots: true,
      cjk_bracket_compression_ratio: 1.0,
      ..Default::default()
    };
    let paint = text_style_from_common(&style);
    for (text, expected) in [("甲《乙", 25.0), ("甲，乙", 30.0)] {
      assert!((metrics.measure_text(text, &style) - expected).abs() < 0.001);
      assert!((metrics.measure_text(text, &paint) - expected).abs() < 0.001);
    }
  }

  #[test]
  fn word_balance_reference_survives_pdf_style_adapter_and_distinguishes_styles() {
    use ooxmlsdk_layout::fonts::FontStyleRef;
    use std::sync::Arc;

    let plain = common::TextStyle {
      font_family: Some(Cow::Borrowed("Times New Roman")),
      east_asia_font_family: Some(Cow::Borrowed("Microsoft YaHei")),
      wordprocessingml_balance_single_byte_double_byte_width: true,
      ..Default::default()
    };
    let plain_paint = text_style_from_common(&plain);
    assert_eq!(
      plain_paint.wordprocessingml_balance_reference_font_family(),
      None
    );
    let run_average = common::TextStyle {
      wordprocessingml_balance_with_run_average: true,
      ..plain.clone()
    };
    let run_paint = text_style_from_common(&run_average);
    assert!(run_paint.wordprocessingml_balance_with_run_average());
    assert_ne!(run_paint, plain_paint);
    for family in ["SimSun", "Times New Roman"] {
      let common = common::TextStyle {
        wordprocessingml_balance_reference_font_family: Some(Arc::from(family)),
        ..plain.clone()
      };
      let paint = text_style_from_common(&common);
      assert_eq!(
        paint.wordprocessingml_balance_reference_font_family(),
        Some(family)
      );
      assert_eq!(paint.font_family(), plain_paint.font_family());
      assert_eq!(
        paint.east_asia_font_family(),
        plain_paint.east_asia_font_family()
      );
      assert_ne!(paint, plain_paint);
      assert!(std::ptr::eq(
        paint
          .wordprocessingml_balance_reference_font_family()
          .unwrap()
          .as_ptr(),
        common
          .wordprocessingml_balance_reference_font_family
          .as_ref()
          .unwrap()
          .as_ptr(),
      ));
    }
    let disabled = common::TextStyle {
      wordprocessingml_balance_reference_font_family: Some(Arc::from("SimSun")),
      wordprocessingml_balance_single_byte_double_byte_width: false,
      ..plain
    };
    assert_eq!(
      text_style_from_common(&disabled).wordprocessingml_balance_reference_font_family(),
      None
    );
  }

  #[test]
  fn pdf_paint_style_preserves_word_opentype_features() {
    let mut stylistic_sets = common::OpenTypeStylisticSets::default();
    stylistic_sets.enable(7);
    let mut open_type_features = common::OpenTypeFeatureSettings::default();
    open_type_features.number_form = Some(common::OpenTypeNumberForm::OldStyle);
    open_type_features.number_spacing = Some(common::OpenTypeNumberSpacing::Proportional);
    open_type_features.contextual_alternates = Some(true);
    open_type_features.stylistic_sets = Some(stylistic_sets);
    let common_style = common::TextStyle {
      open_type_features,
      wordprocessingml_bidi_language_is_hebrew: true,
      wordprocessingml_bidi_language: Some("he-IL".into()),
      ..Default::default()
    };

    let paint_style = text_style_from_common(&common_style);

    assert!(
      ooxmlsdk_layout::fonts::FontStyleRef::wordprocessingml_bidi_language_is_hebrew(&paint_style)
    );
    assert_eq!(
      ooxmlsdk_layout::fonts::FontStyleRef::wordprocessingml_bidi_language(&paint_style),
      Some("he-IL")
    );

    assert_eq!(
      paint_style.open_type_features,
      common_style.open_type_features
    );
    assert_ne!(
      paint_style,
      text_style_from_common(&common::TextStyle::default())
    );
  }

  #[test]
  fn word_automatic_escapement_zero_shift_keeps_its_original_line_box() {
    let common::DisplayItem::Text(mut run) = text_item(point(20.0, 30.0), None, 0.0) else {
      unreachable!()
    };
    run.style.font_family = Some(Cow::Borrowed("Miriam Mono CLM"));
    run.style.font_size = common::Pt(3.0);
    run.style.automatic_escapement_font_size = Some(common::Pt(4.0));
    run.style.use_windows_font_metrics = true;
    let mut metrics = super::TextMetrics::new();
    let item = super::PageItem::Text(Box::new(super::text_item_from_common(&run)));
    let original = super::writer_item_line_metrics(&item, &mut metrics).unwrap();
    assert!(!original.top_aligned);
    run.style.automatic_escapement_baseline_normalized = true;
    let item = super::PageItem::Text(Box::new(super::text_item_from_common(&run)));
    let normalized = super::writer_item_line_metrics(&item, &mut metrics).unwrap();
    assert!(normalized.top_aligned);
    assert!(original.ascent_pt > normalized.ascent_pt + 0.5);
    assert!(original.descent_pt >= normalized.descent_pt);
  }

  #[test]
  fn rotated_text_uses_its_page_space_origin_to_select_a_table_cell() {
    let cell = rect(110.0, 90.0, 20.0, 20.0);
    let item = text_item(point(100.0, 120.0), Some(point(100.0, 100.0)), -90.0);
    let fragment = table_cell_fragment(cell, 10..11);

    assert_eq!(display_item_paint_owner_origin(&item), Some((120.0, 100.0)));
    assert_eq!(table_cell_clip_bounds(&[fragment], 2, &item), Some(cell));
  }

  #[test]
  fn rotated_text_uses_item_range_only_at_an_open_cell_edge() {
    let item = text_item(point(70.6, 138.008), Some(point(70.6, 128.05)), -90.0);
    let (paint_x, paint_y) =
      display_item_paint_owner_origin(&item).expect("text has a paint origin");
    let cell = rect(65.45, 70.85, 460.6, paint_y - 70.85);
    assert!(paint_x >= cell.origin.x.0);
    assert_eq!(paint_y, cell.origin.y.0 + cell.size.height.0);

    let outside_range = table_cell_fragment(cell, 7..8);
    assert_eq!(table_cell_clip_bounds(&[outside_range], 2, &item), None);

    let owning_range = table_cell_fragment(cell, 0..5);
    assert_eq!(
      table_cell_clip_bounds(&[owning_range], 2, &item),
      Some(cell)
    );
  }

  #[test]
  fn explicit_cell_clip_survives_a_text_origin_in_the_neighbor() {
    let owner = rect(88.6, 100.0, 451.4, 23.0);
    let neighbor = rect(48.3, 100.0, 40.3, 23.0);
    let fragments = [
      table_cell_fragment(neighbor, 0..1),
      table_cell_fragment(owner, 1..3),
    ];
    for x in [88.55, 87.6, 78.6] {
      let mut item = text_item(point(x, 114.0), None, 0.0);
      let common::DisplayItem::Text(text) = &mut item else {
        unreachable!()
      };
      text.paint_clip = Some(owner);
      assert_eq!(table_cell_clip_bounds(&fragments, 2, &item), Some(owner));
    }
  }

  #[test]
  fn unrotated_physical_origin_precedes_an_imprecise_fragment_range() {
    let physical_cell = rect(0.0, 0.0, 50.0, 50.0);
    let range_cell = rect(100.0, 0.0, 50.0, 50.0);
    let fragments = [
      table_cell_fragment(physical_cell, 50..60),
      table_cell_fragment(range_cell, 0..10),
    ];
    let item = text_item(point(10.0, 10.0), None, 0.0);

    assert_eq!(
      table_cell_clip_bounds(&fragments, 3, &item),
      Some(physical_cell)
    );
  }
}
