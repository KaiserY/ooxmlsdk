use std::sync::Arc;
use std::{collections::BTreeSet, fmt, mem};

use crate::error::{PdfError, Result};

/// Office application family. Binary inputs use the same options as their OOXML counterparts.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PdfDocumentKind {
  Docx,
  Xlsx,
  Pptx,
}

/// Resolution/quality target for fixed-format export.
///
/// This mirrors Office's print-versus-screen fixed-format intent.  Print is
/// the Office default; screen output uses lower-resolution bitmap surfaces.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PdfOptimizeFor {
  #[default]
  Print,
  Screen,
}

impl fmt::Display for PdfDocumentKind {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_str(match self {
      Self::Docx => "DOCX",
      Self::Xlsx => "XLSX",
      Self::Pptx => "PPTX",
    })
  }
}

/// Stable capability identifiers used by callers and golden-plan generators.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PdfOptionFeature {
  PdfVersion,
  PdfA,
  PdfUa,
  ContentStreamCompression,
  OptimizeFor,
  UiLanguage,
  FormatLocale,
  DocumentLanguage,
  FieldUpdateDateTime,
  FieldUpdateTimeZone,
  UpdateFieldsAtPrint,
  PrintHiddenText,
  PaperSize,
  TaggedPdf,
  Bookmarks,
  PageRange,
  SkipEmptyPages,
  TransparencyFlattening,
  ImageCompression,
  ImageDownsampling,
  Links,
  FormFields,
  ViewerPreferences,
  Metadata,
  Attachments,
  Watermark,
  SinglePageSheets,
}

impl PdfOptionFeature {
  pub const ALL: [Self; 27] = [
    Self::PdfVersion,
    Self::PdfA,
    Self::PdfUa,
    Self::ContentStreamCompression,
    Self::OptimizeFor,
    Self::UiLanguage,
    Self::FormatLocale,
    Self::DocumentLanguage,
    Self::FieldUpdateDateTime,
    Self::FieldUpdateTimeZone,
    Self::UpdateFieldsAtPrint,
    Self::PrintHiddenText,
    Self::PaperSize,
    Self::TaggedPdf,
    Self::Bookmarks,
    Self::PageRange,
    Self::SkipEmptyPages,
    Self::TransparencyFlattening,
    Self::ImageCompression,
    Self::ImageDownsampling,
    Self::Links,
    Self::FormFields,
    Self::ViewerPreferences,
    Self::Metadata,
    Self::Attachments,
    Self::Watermark,
    Self::SinglePageSheets,
  ];
}

impl fmt::Display for PdfOptionFeature {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_str(match self {
      Self::PdfVersion => "pdf-version",
      Self::PdfA => "pdf-a",
      Self::PdfUa => "pdf-ua",
      Self::ContentStreamCompression => "content-stream-compression",
      Self::OptimizeFor => "optimize-for",
      Self::UiLanguage => "ui-language",
      Self::FormatLocale => "format-locale",
      Self::DocumentLanguage => "document-language",
      Self::FieldUpdateDateTime => "field-update-date-time",
      Self::FieldUpdateTimeZone => "field-update-time-zone",
      Self::PrintHiddenText => "print-hidden-text",
      Self::UpdateFieldsAtPrint => "update-fields-at-print",
      Self::PaperSize => "paper-size",
      Self::TaggedPdf => "tagged-pdf",
      Self::Bookmarks => "bookmarks",
      Self::PageRange => "page-range",
      Self::SkipEmptyPages => "skip-empty-pages",
      Self::TransparencyFlattening => "transparency-flattening",
      Self::ImageCompression => "image-compression",
      Self::ImageDownsampling => "image-downsampling",
      Self::Links => "links",
      Self::FormFields => "form-fields",
      Self::ViewerPreferences => "viewer-preferences",
      Self::Metadata => "metadata",
      Self::Attachments => "attachments",
      Self::Watermark => "watermark",
      Self::SinglePageSheets => "single-page-sheets",
    })
  }
}

/// Whether a requested PDF feature is ready for corpus assignment.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PdfOptionSupport {
  Supported,
  SupportedWithRestrictions,
  Unsupported,
}

/// Report the current candidate-backend support for one option family.
pub const fn pdf_option_support(
  document_kind: PdfDocumentKind,
  feature: PdfOptionFeature,
) -> PdfOptionSupport {
  use PdfOptionFeature as Feature;
  use PdfOptionSupport as Support;

  match feature {
    Feature::PdfVersion
    | Feature::ContentStreamCompression
    | Feature::OptimizeFor
    | Feature::FormatLocale
    | Feature::DocumentLanguage
    | Feature::TaggedPdf
    | Feature::Bookmarks
    | Feature::PageRange
    | Feature::ImageCompression
    | Feature::ImageDownsampling
    | Feature::ViewerPreferences
    | Feature::Metadata => Support::Supported,
    Feature::PdfA
    | Feature::PdfUa
    | Feature::UiLanguage
    | Feature::FieldUpdateDateTime
    | Feature::FieldUpdateTimeZone
    | Feature::Links
    | Feature::Attachments => Support::SupportedWithRestrictions,
    Feature::FormFields | Feature::UpdateFieldsAtPrint
      if matches!(document_kind, PdfDocumentKind::Docx) =>
    {
      Support::SupportedWithRestrictions
    }
    Feature::PrintHiddenText if matches!(document_kind, PdfDocumentKind::Docx) => {
      Support::Supported
    }
    Feature::SkipEmptyPages
    | Feature::TransparencyFlattening
    | Feature::PaperSize
    | Feature::FormFields
    | Feature::UpdateFieldsAtPrint
    | Feature::PrintHiddenText
    | Feature::Watermark
    | Feature::SinglePageSheets => Support::Unsupported,
  }
}

/// A deterministic normalization performed while resolving requested options.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PdfOptionAdjustment {
  pub feature: PdfOptionFeature,
  pub reason: &'static str,
}

/// Validated options consumed by layout and PDF serialization.
#[derive(Clone, Debug)]
pub struct ResolvedPdfOptions {
  pub effective: PdfOptions,
  pub adjustments: Vec<PdfOptionAdjustment>,
}

impl ResolvedPdfOptions {
  pub fn effective(&self) -> &PdfOptions {
    &self.effective
  }

  pub fn into_effective(self) -> PdfOptions {
    self.effective
  }
}

/// Options for converting Office documents to PDF.
#[derive(Clone, Debug)]
pub struct PdfOptions {
  /// Observed Excel scalar random draws. Cells without a draw recalculate normally.
  pub excel_random_values: Option<std::sync::Arc<ooxmlsdk_layout::options::RecordedRandomValues>>,
  /// Native NOW() serial in milliseconds from day zero of this workbook's date system.
  pub excel_now_serial_millis: Option<i64>,
  /// Refresh worksheet PivotTable captions as Excel does on a repair-mode open.
  pub excel_repair_pivot_captions: bool,
  /// Typeface replacements from the PowerPoint environment for shape text.
  pub powerpoint_shape_font_substitutions:
    Option<std::sync::Arc<std::collections::BTreeMap<String, String>>>,
  /// PDF version or conformance standards requested from the backend.
  pub standards: Vec<PdfStandard>,

  /// Whether PDF content streams should be compressed.
  pub compress_content_streams: bool,

  /// Whether fixed-format bitmap surfaces target print or screen output.
  pub optimize_for: PdfOptimizeFor,

  /// Rasterize document-private fonts that Word cannot embed directly in
  /// fixed-format output, retaining transparent searchable text.
  pub bitmap_missing_fonts: bool,

  /// JPEG quality used when the PDF filter asks raster graphics to be stored as JPEG.
  pub jpeg_quality: Option<u8>,

  /// Input file name used by spreadsheet formulas such as CELL("filename").
  pub source_file_name: Option<String>,

  /// Opened document path used by Word's FILENAME \\p and Excel's CELL and &Z fields.
  /// The path is supplied as text for rendering.
  pub source_file_path: Option<String>,

  /// Explicit application user name for Word USERNAME field updates.
  /// Independent of document authors; absent context preserves field caches.
  pub field_user_name: Option<String>,

  /// Explicit application initials for Word USERINITIALS field updates.
  /// These are not inferred from the name or the rendering host.
  pub field_user_initials: Option<String>,

  /// Explicit attached template path for Word TEMPLATE fields. This input
  /// is independent of embedded app.xml metadata and the rendering host.
  pub field_template_path: Option<String>,

  /// Resolved OOXML Word template for documents enabling `w:linkStyles`.
  /// The caller supplies the actual attached/default template; the converter
  /// does not locate templates on the rendering host.
  pub linked_styles_template: Option<Arc<[u8]>>,

  /// BCP 47 user-interface language for generated document labels.
  pub ui_language: Option<String>,

  /// BCP 47 locale for locale-dependent number, date, currency, and value
  /// formatting. This does not select translated application labels.
  pub format_locale: Option<String>,

  /// BCP 47 language for document authoring defaults and the PDF document
  /// language. This does not select translated application labels or value
  /// formatting conventions.
  pub default_document_language: Option<String>,

  /// Windows ANSI code page for legacy WMF, Excel 5/95 print captions and
  /// PowerPoint printer text widths. `None` uses the default metafile mapping,
  /// workbook encoding and nominal glyph advances.
  pub windows_ansi_code_page: Option<u16>,

  /// Initial System font selected by Word's WMF conversion and playback DCs.
  /// Unset uses the reference display. Selecting a font in the file overrides it.
  pub word_wmf_system_font: Option<ooxmlsdk_layout::render::emf_wmf::WmfSystemFontProfile>,

  /// Available automatic hyphenation dictionaries, as BCP 47 language tags.
  /// `None` uses the bundled provider's full language set. Set this when
  /// matching an application installation with a restricted proofing set;
  /// authored soft hyphens remain supported.
  pub automatic_hyphenation_languages: Option<Vec<String>>,

  /// Optional English application proofing data. Parsed immutable tables are
  /// shared with layout; no native hyphenator is loaded by the converter.
  pub english_hyphenation_dictionary:
    Option<Arc<ooxmlsdk_layout::hyphenation::EnglishHyphenationDictionary>>,

  /// Word's print-time field update policy. `Some(false)` retains cached
  /// body fields that require a print update; pagination/display fields and
  /// headers/footers retain their independent rules. Locked results stay
  /// protected. `None` preserves the existing behavior. Date/time fields
  /// still require an explicit field clock; this flag does not supply one.
  /// Supported for DOCX only.
  pub update_fields_at_print: Option<bool>,

  /// Print Word text and paragraph marks formatted as hidden. Defaults to off.
  pub print_hidden_text: Option<bool>,

  /// Local civil time used to refresh unlocked WordprocessingML DATE, TIME,
  /// PRINTDATE, SAVEDATE, and PresentationML datetime fields, and to evaluate
  /// SpreadsheetML TODAY(). When absent, Word/Presentation cached fields stay
  /// authoritative and spreadsheet TODAY() uses the evaluator's system clock.
  pub field_update_datetime: Option<ooxmlsdk_layout::options::FieldUpdateDateTime>,
  /// Opening snapshot for Word DATE/TIME and binary PowerPoint slide fields.
  /// PowerPoint master fields use the separate export-time snapshot.
  /// None retains the ordinary `field_update_datetime` input.
  pub field_open_datetime: Option<ooxmlsdk_layout::options::FieldUpdateDateTime>,

  /// IANA time-zone name used to convert absolute package-property
  /// timestamps when fields such as WordprocessingML CREATEDATE are
  /// refreshed. This is independent from UI language and format locale.
  pub field_update_time_zone: Option<String>,

  /// Include hidden PowerPoint slides in fixed-format output.
  pub include_hidden_slides: bool,

  pub general: PdfGeneralOptions,
  pub images: PdfImageOptions,
  pub links: PdfLinkOptions,
  pub forms: PdfFormOptions,
  pub viewer: PdfViewerOptions,
  pub metadata: PdfMetadataOptions,
  /// Files embedded in the PDF name tree and, where supported, associated with the document.
  pub attachments: Vec<PdfAttachment>,
  pub watermark: Option<PdfWatermarkOptions>,
  pub spreadsheet: PdfSpreadsheetOptions,
}

impl Default for PdfOptions {
  fn default() -> Self {
    Self {
      standards: Vec::new(),
      compress_content_streams: true,
      optimize_for: PdfOptimizeFor::Print,
      bitmap_missing_fonts: true,
      jpeg_quality: None,
      source_file_name: None,
      source_file_path: None,
      field_user_name: None,
      field_user_initials: None,
      field_template_path: None,
      linked_styles_template: None,
      ui_language: None,
      format_locale: None,
      default_document_language: None,
      windows_ansi_code_page: None,
      word_wmf_system_font: None,
      automatic_hyphenation_languages: None,
      english_hyphenation_dictionary: None,
      update_fields_at_print: None,
      print_hidden_text: None,
      excel_random_values: None,
      excel_now_serial_millis: None,
      excel_repair_pivot_captions: false,
      powerpoint_shape_font_substitutions: None,
      field_update_datetime: None,
      field_open_datetime: None,
      field_update_time_zone: None,
      include_hidden_slides: false,
      general: PdfGeneralOptions::default(),
      images: PdfImageOptions::default(),
      links: PdfLinkOptions::default(),
      forms: PdfFormOptions::default(),
      viewer: PdfViewerOptions::default(),
      metadata: PdfMetadataOptions::default(),
      attachments: Vec::new(),
      watermark: None,
      spreadsheet: PdfSpreadsheetOptions::default(),
    }
  }
}

/// A file to embed in the generated PDF.
#[derive(Clone, Debug)]
pub struct PdfAttachment {
  pub path: String,
  pub mime_type: String,
  pub description: String,
  pub association: PdfAttachmentAssociation,
  pub data: Arc<[u8]>,
  pub modification_date: Option<PdfDateTime>,
  pub compress: Option<bool>,
}

/// How an attachment relates to the generated PDF.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PdfAttachmentAssociation {
  Source,
  Data,
  Alternative,
  Supplement,
  #[default]
  Unspecified,
}

/// A deterministic PDF timestamp, including an optional UTC offset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PdfDateTime {
  pub year: u16,
  pub month: Option<u8>,
  pub day: Option<u8>,
  pub hour: Option<u8>,
  pub minute: Option<u8>,
  pub second: Option<u8>,
  pub utc_offset_hour: Option<i8>,
  pub utc_offset_minute: Option<u8>,
}

impl PdfOptions {
  pub(crate) fn office_fixed_output_kind(&self) -> Option<PdfDocumentKind> {
    match self.images.optimization_policy {
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(kind) => Some(kind),
      PdfImageOptimizationPolicy::Requested => None,
    }
  }

  pub(crate) fn is_word_fixed_output(&self) -> bool {
    self.office_fixed_output_kind() == Some(PdfDocumentKind::Docx)
  }

  pub(crate) fn effective_jpeg_quality(&self) -> Option<u8> {
    self.images.jpeg_quality.or(self.jpeg_quality)
  }

  /// Derive the layout inputs without performing layout or encoding a PDF.
  ///
  /// Use effective options returned by [`crate::resolve_pdf_options`]. A native
  /// picture producer may explicitly select a different working raster density
  /// on the returned value; this does not change the PDF export options.
  pub fn layout_options(&self) -> ooxmlsdk_layout::options::LayoutOptions {
    ooxmlsdk_layout::options::LayoutOptions {
      source_file_name: self.source_file_name.clone(),
      windows_ansi_code_page: self.windows_ansi_code_page,
      source_file_path: self.source_file_path.clone(),
      field_user_name: self.field_user_name.clone(),
      field_user_initials: self.field_user_initials.clone(),
      field_template_path: self.field_template_path.clone(),
      linked_styles_template: self.linked_styles_template.clone(),
      ui_language: self.ui_language.clone(),
      format_locale: self.format_locale.clone(),
      default_document_language: self.default_document_language.clone(),
      automatic_hyphenation_languages: self.automatic_hyphenation_languages.clone(),
      english_hyphenation_dictionary: self.english_hyphenation_dictionary.clone(),
      excel_random_values: self.excel_random_values.clone(),
      excel_now_serial_millis: self.excel_now_serial_millis,
      excel_repair_pivot_captions: self.excel_repair_pivot_captions,
      powerpoint_shape_font_substitutions: self.powerpoint_shape_font_substitutions.clone(),
      field_update_datetime: self.field_update_datetime,
      field_open_datetime: self.field_open_datetime,
      field_update_time_zone: self.field_update_time_zone.clone(),
      update_fields_at_print: self.update_fields_at_print,
      print_hidden_text: self.print_hidden_text,
      include_hidden_slides: self.include_hidden_slides,
      // WdExportOptimizeFor selects the fixed-output bitmap surface itself:
      // Word's controlled static-3D screen export realizes a 34.5-point face
      // as exactly 46 pixels at 96 DPI rather than reducing a 200-DPI face
      // after the effect graph has been evaluated.
      fixed_output_raster_dpi: Some(match self.optimize_for {
        PdfOptimizeFor::Print => 200,
        PdfOptimizeFor::Screen => 96,
      }),
      fixed_output_forbids_transparency: self.fixed_output_forbids_transparency(),
      ..Default::default()
    }
  }

  pub(crate) fn fixed_output_forbids_transparency(&self) -> bool {
    let office_fixed_output = matches!(
      self.images.optimization_policy,
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(_)
    );
    // The public A2/A3/A4 profiles retain their own transparency semantics.
    // Office's fixed-output reference adapter is different: Word and
    // PowerPoint expose only UseISO19005_1, so every archival request in that
    // profile is realized through the application's PDF/A-1 branch.
    self.standards.iter().any(|standard| {
      standard.forbids_transparency() || (office_fixed_output && standard.is_archival())
    })
  }

  pub(crate) fn canonical_document_language(&self) -> Option<String> {
    ooxmlsdk_layout::localization::canonical_office_locale_tag(
      self.default_document_language.as_deref(),
    )
    .or_else(|| {
      ooxmlsdk_layout::localization::canonical_office_locale_tag(self.ui_language.as_deref())
    })
  }

  pub(crate) fn resolve_for(self, document_kind: PdfDocumentKind) -> Result<ResolvedPdfOptions> {
    if self.update_fields_at_print.is_some() && document_kind != PdfDocumentKind::Docx {
      return unsupported(
        document_kind,
        PdfOptionFeature::UpdateFieldsAtPrint,
        "print-time field updates apply only to WordprocessingML",
      );
    }
    if self.print_hidden_text.is_some() && document_kind != PdfDocumentKind::Docx {
      return unsupported(
        document_kind,
        PdfOptionFeature::PrintHiddenText,
        "printing hidden text applies only to WordprocessingML",
      );
    }
    let mut effective = self;
    let mut adjustments = Vec::new();

    resolve_layout_environment(&mut effective, &mut adjustments)?;
    resolve_standards(&mut effective, &mut adjustments)?;
    resolve_images(&mut effective, &mut adjustments)?;
    resolve_bookmarks(&mut effective, &mut adjustments)?;
    resolve_forms(document_kind, &mut effective, &mut adjustments)?;
    resolve_links(document_kind, &effective)?;
    resolve_viewer(&effective)?;
    resolve_metadata(&effective)?;
    reject_unimplemented_options(document_kind, &effective)?;
    crate::render::settings::validate_options(&effective)?;

    Ok(ResolvedPdfOptions {
      effective,
      adjustments,
    })
  }
}

fn resolve_layout_environment(
  options: &mut PdfOptions,
  adjustments: &mut Vec<PdfOptionAdjustment>,
) -> Result<()> {
  canonicalize_locale(
    &mut options.ui_language,
    PdfOptionFeature::UiLanguage,
    "UI language",
    adjustments,
  )?;
  canonicalize_locale(
    &mut options.format_locale,
    PdfOptionFeature::FormatLocale,
    "format locale",
    adjustments,
  )?;
  canonicalize_locale(
    &mut options.default_document_language,
    PdfOptionFeature::DocumentLanguage,
    "document language",
    adjustments,
  )?;

  if options.ui_language.as_deref().is_some_and(|language| {
    !language.eq_ignore_ascii_case("en")
      && !language.starts_with("en-")
      && !language.eq_ignore_ascii_case("zh")
      && !language.starts_with("zh-")
  }) {
    adjustments.push(PdfOptionAdjustment {
      feature: PdfOptionFeature::UiLanguage,
      reason: "application-generated UI strings currently fall back to English outside English and Chinese resource packs",
    });
  }

  for value in [options.field_update_datetime, options.field_open_datetime]
    .into_iter()
    .flatten()
  {
    let year = i16::try_from(value.year).map_err(|_| {
      PdfError::Options(format!(
        "field update year must be in the supported civil range, got {}",
        value.year
      ))
    })?;
    let component = |name: &str, value: u8| {
      i8::try_from(value).map_err(|_| {
        PdfError::Options(format!(
          "field update {name} is outside the supported civil range: {value}"
        ))
      })
    };
    let month = component("month", value.month)?;
    let day = component("day", value.day)?;
    let hour = component("hour", value.hour)?;
    let minute = component("minute", value.minute)?;
    let second = component("second", value.second)?;
    jiff::civil::DateTime::new(year, month, day, hour, minute, second, 0)
      .map_err(|error| PdfError::Options(format!("invalid field update date-time: {error}")))?;
  }

  if let Some(time_zone) = options.field_update_time_zone.as_deref() {
    if options.field_update_datetime.is_none() {
      options.field_update_time_zone = None;
      adjustments.push(PdfOptionAdjustment {
        feature: PdfOptionFeature::FieldUpdateTimeZone,
        reason: "field update time zone is inactive without a field update date-time",
      });
    } else {
      jiff::tz::TimeZone::get(time_zone).map_err(|error| {
        PdfError::Options(format!(
          "invalid IANA field update time zone {time_zone:?}: {error}"
        ))
      })?;
    }
  }
  Ok(())
}

fn canonicalize_locale(
  value: &mut Option<String>,
  feature: PdfOptionFeature,
  label: &str,
  adjustments: &mut Vec<PdfOptionAdjustment>,
) -> Result<()> {
  let Some(requested) = value.take() else {
    return Ok(());
  };
  let canonical = ooxmlsdk_layout::localization::canonical_office_locale_tag(Some(&requested))
    .ok_or_else(|| PdfError::Options(format!("invalid BCP 47 {label} {requested:?}")))?;
  if canonical != requested {
    adjustments.push(PdfOptionAdjustment {
      feature,
      reason: "the BCP 47 locale identifier was canonicalized",
    });
  }
  *value = Some(canonical);
  Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PdfStandard {
  Pdf14,
  Pdf15,
  Pdf16,
  Pdf17,
  Pdf20,
  PdfA1a,
  PdfA1b,
  PdfA2a,
  PdfA2b,
  PdfA2u,
  PdfA3a,
  PdfA3b,
  PdfA3u,
  PdfA4,
  PdfA4f,
  PdfA4e,
  PdfUa1,
}

fn resolve_standards(
  options: &mut PdfOptions,
  adjustments: &mut Vec<PdfOptionAdjustment>,
) -> Result<()> {
  let mut version = None;
  let mut archival = None;
  let mut requests_pdf_ua = options.general.pdf_ua_compliance;
  let mut saw_pdf_ua_standard = false;
  let mut duplicate_version = false;
  let mut duplicate_archival = false;
  let mut duplicate_pdf_ua = false;

  for standard in mem::take(&mut options.standards) {
    if standard.is_version() {
      duplicate_version |= version == Some(standard);
      set_unique_standard(&mut version, standard, "PDF version")?;
    } else if standard.is_archival() {
      duplicate_archival |= archival == Some(standard);
      set_unique_standard(&mut archival, standard, "PDF/A conformance")?;
    } else {
      duplicate_pdf_ua |= requests_pdf_ua;
      saw_pdf_ua_standard = true;
      requests_pdf_ua = true;
    }
  }

  let mut standards = Vec::with_capacity(3);
  if let Some(version) = version {
    standards.push(version);
  }
  if let Some(archival) = archival {
    standards.push(archival);
    if archival.requires_tagging() && !options.general.tagged_pdf {
      options.general.tagged_pdf = true;
      adjustments.push(PdfOptionAdjustment {
        feature: PdfOptionFeature::TaggedPdf,
        reason: "the requested PDF/A conformance requires tagged PDF",
      });
    }
  }
  if requests_pdf_ua {
    standards.push(PdfStandard::PdfUa1);
    if !options.general.pdf_ua_compliance {
      options.general.pdf_ua_compliance = true;
      adjustments.push(PdfOptionAdjustment {
        feature: PdfOptionFeature::PdfUa,
        reason: "PdfUa1 and pdf_ua_compliance are canonicalized to one effective request",
      });
    } else if !saw_pdf_ua_standard {
      adjustments.push(PdfOptionAdjustment {
        feature: PdfOptionFeature::PdfUa,
        reason: "pdf_ua_compliance was represented as the effective PdfUa1 standard",
      });
    }
    if !options.general.tagged_pdf {
      options.general.tagged_pdf = true;
      adjustments.push(PdfOptionAdjustment {
        feature: PdfOptionFeature::TaggedPdf,
        reason: "PDF/UA requires tagged PDF",
      });
    }
    if !options.general.export_bookmarks {
      options.general.export_bookmarks = true;
      adjustments.push(PdfOptionAdjustment {
        feature: PdfOptionFeature::Bookmarks,
        reason: "PDF/UA export keeps the document outline available",
      });
    }
    if !options.viewer.display_document_title {
      options.viewer.display_document_title = true;
      adjustments.push(PdfOptionAdjustment {
        feature: PdfOptionFeature::ViewerPreferences,
        reason: "PDF/UA requires the viewer to display the document title",
      });
    }
  }
  if duplicate_version {
    adjustments.push(PdfOptionAdjustment {
      feature: PdfOptionFeature::PdfVersion,
      reason: "duplicate PDF version requests were removed",
    });
  }
  if duplicate_archival {
    adjustments.push(PdfOptionAdjustment {
      feature: PdfOptionFeature::PdfA,
      reason: "duplicate PDF/A requests were removed",
    });
  }
  if duplicate_pdf_ua {
    adjustments.push(PdfOptionAdjustment {
      feature: PdfOptionFeature::PdfUa,
      reason: "duplicate PDF/UA requests were removed",
    });
  }
  options.standards = standards;
  Ok(())
}

fn set_unique_standard(
  slot: &mut Option<PdfStandard>,
  standard: PdfStandard,
  family: &str,
) -> Result<()> {
  if let Some(previous) = *slot
    && previous != standard
  {
    return Err(PdfError::Options(format!(
      "{family} cannot request both {previous:?} and {standard:?}"
    )));
  }
  *slot = Some(standard);
  Ok(())
}

impl PdfStandard {
  const fn is_version(self) -> bool {
    matches!(
      self,
      Self::Pdf14 | Self::Pdf15 | Self::Pdf16 | Self::Pdf17 | Self::Pdf20
    )
  }

  pub(crate) const fn is_archival(self) -> bool {
    !self.is_version() && !matches!(self, Self::PdfUa1)
  }

  const fn forbids_transparency(self) -> bool {
    matches!(self, Self::PdfA1a | Self::PdfA1b)
  }

  const fn requires_tagging(self) -> bool {
    matches!(self, Self::PdfA1a | Self::PdfA2a | Self::PdfA3a)
  }
}

fn resolve_images(
  options: &mut PdfOptions,
  adjustments: &mut Vec<PdfOptionAdjustment>,
) -> Result<()> {
  if let Some(quality) = options.jpeg_quality {
    if let Some(image_quality) = options.images.jpeg_quality
      && image_quality != quality
    {
      return Err(PdfError::Options(format!(
        "jpeg_quality ({quality}) conflicts with images.jpeg_quality ({image_quality})"
      )));
    }
    if options.images.jpeg_quality.is_none() {
      options.images.jpeg_quality = Some(quality);
      adjustments.push(PdfOptionAdjustment {
        feature: PdfOptionFeature::ImageCompression,
        reason: "the compatibility jpeg_quality field was moved to images.jpeg_quality",
      });
    }
    options.jpeg_quality = None;
  }

  if let Some(quality) = options.images.jpeg_quality
    && !(1..=100).contains(&quality)
  {
    return Err(PdfError::Options(format!(
      "JPEG quality must be between 1 and 100, got {quality}"
    )));
  }

  if options.images.use_lossless_compression && options.images.jpeg_quality.take().is_some() {
    adjustments.push(PdfOptionAdjustment {
      feature: PdfOptionFeature::ImageCompression,
      reason: "lossless image compression makes JPEG quality inapplicable",
    });
  }

  if options.images.reduce_resolution {
    let dpi = options.images.max_resolution_dpi.unwrap_or(300);
    if !(51..=2400).contains(&dpi) {
      return Err(PdfError::Options(format!(
        "image downsampling DPI must be between 51 and 2400, got {dpi}"
      )));
    }
    options.images.max_resolution_dpi = Some(dpi);
  } else {
    let inactive_dpi = options.images.max_resolution_dpi.take();
    if inactive_dpi.is_some_and(|dpi| dpi != 300) {
      adjustments.push(PdfOptionAdjustment {
        feature: PdfOptionFeature::ImageDownsampling,
        reason: "maximum image resolution is inactive when downsampling is disabled",
      });
    }
  }
  Ok(())
}

fn resolve_bookmarks(
  options: &mut PdfOptions,
  adjustments: &mut Vec<PdfOptionAdjustment>,
) -> Result<()> {
  if let Some(levels) = options.general.open_bookmark_levels
    && levels < -1
  {
    return Err(PdfError::Options(format!(
      "open bookmark levels must be -1 or non-negative, got {levels}"
    )));
  }
  if !options.general.export_bookmarks && options.general.open_bookmark_levels.take().is_some() {
    adjustments.push(PdfOptionAdjustment {
      feature: PdfOptionFeature::Bookmarks,
      reason: "open bookmark levels are inactive when bookmark export is disabled",
    });
  }
  Ok(())
}

fn resolve_forms(
  document_kind: PdfDocumentKind,
  options: &mut PdfOptions,
  adjustments: &mut Vec<PdfOptionAdjustment>,
) -> Result<()> {
  if options.forms.export_form_fields && !matches!(document_kind, PdfDocumentKind::Docx) {
    return unsupported(
      document_kind,
      PdfOptionFeature::FormFields,
      "the current layout model exposes form widgets only for DOCX",
    );
  }
  if options.forms.export_form_fields {
    if !matches!(options.forms.submit_format, PdfFormSubmitFormat::Pdf) {
      return unsupported(
        document_kind,
        PdfOptionFeature::FormFields,
        "non-PDF form submit actions are not implemented",
      );
    }
    if options.forms.allow_duplicate_field_names {
      return unsupported(
        document_kind,
        PdfOptionFeature::FormFields,
        "duplicate AcroForm field names are not implemented",
      );
    }
  } else if !matches!(options.forms.submit_format, PdfFormSubmitFormat::Pdf)
    || options.forms.allow_duplicate_field_names
  {
    options.forms.submit_format = PdfFormSubmitFormat::Pdf;
    options.forms.allow_duplicate_field_names = false;
    adjustments.push(PdfOptionAdjustment {
      feature: PdfOptionFeature::FormFields,
      reason: "form sub-options are inactive when form field export is disabled",
    });
  }
  Ok(())
}

fn resolve_links(document_kind: PdfDocumentKind, options: &PdfOptions) -> Result<()> {
  if options.links.export_relative_filesystem_links {
    return unsupported(
      document_kind,
      PdfOptionFeature::Links,
      "relative filesystem link rewriting needs an explicit source/output base path",
    );
  }
  if matches!(
    options.links.default_action,
    PdfLinkDefaultAction::UriDestination | PdfLinkDefaultAction::Launch
  ) {
    return unsupported(
      document_kind,
      PdfOptionFeature::Links,
      "remote-destination and launch actions are not available in the current PDF backend",
    );
  }
  Ok(())
}

fn resolve_viewer(options: &PdfOptions) -> Result<()> {
  if options.viewer.initial_page == 0 {
    return Err(PdfError::Options(
      "viewer initial page is one-based and must be at least 1".to_string(),
    ));
  }
  if let PdfViewerMagnification::Zoom(zoom) = options.viewer.magnification
    && (!zoom.is_finite() || !(0.5..=16.0).contains(&zoom))
  {
    return Err(PdfError::Options(format!(
      "viewer zoom must be a finite scale between 0.5 and 16.0, got {zoom}"
    )));
  }
  if options.viewer.first_page_left
    && !matches!(options.viewer.page_layout, PdfPageLayout::ContinuousFacing)
  {
    return Err(PdfError::Options(
      "first_page_left is only meaningful with ContinuousFacing page layout".to_string(),
    ));
  }
  Ok(())
}

fn resolve_metadata(options: &PdfOptions) -> Result<()> {
  if options
    .standards
    .iter()
    .any(|standard| standard.is_archival())
    && options.metadata.creation_date.is_none()
  {
    return Err(PdfError::Options(
      "PDF/A export requires a deterministic metadata creation date".to_string(),
    ));
  }
  if let Some(date) = options.metadata.creation_date {
    validate_pdf_date_time(date, "metadata creation date")?;
  }
  for attachment in &options.attachments {
    if let Some(date) = attachment.modification_date {
      validate_pdf_date_time(date, "attachment modification date")?;
    }
  }
  validate_attachments(&options.attachments)?;
  Ok(())
}

pub(crate) fn validate_attachments(attachments: &[PdfAttachment]) -> Result<()> {
  let mut paths = BTreeSet::new();
  for attachment in attachments {
    if attachment.path.is_empty() {
      return Err(PdfError::Options(
        "attachment path must not be empty".to_string(),
      ));
    }
    if attachment.description.is_empty() {
      return Err(PdfError::Options(format!(
        "attachment '{}' must have a description",
        attachment.path
      )));
    }
    if !valid_attachment_mime_type(&attachment.mime_type) {
      return Err(PdfError::Options(format!(
        "attachment '{}' has invalid MIME type '{}'",
        attachment.path, attachment.mime_type
      )));
    }
    if !paths.insert(attachment.path.as_str()) {
      return Err(PdfError::Options(format!(
        "attachment path '{}' is present more than once",
        attachment.path
      )));
    }
  }
  Ok(())
}

fn valid_attachment_mime_type(mime_type: &str) -> bool {
  let mut parts = mime_type.split('/');
  let Some(type_part) = parts.next() else {
    return false;
  };
  let Some(subtype_part) = parts.next() else {
    return false;
  };
  parts.next().is_none()
    && valid_attachment_mime_part(type_part)
    && valid_attachment_mime_part(subtype_part)
}

fn valid_attachment_mime_part(part: &str) -> bool {
  !part.is_empty()
    && part
      .bytes()
      .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'+' | b'.'))
}

fn validate_pdf_date_time(value: PdfDateTime, label: &str) -> Result<()> {
  if value.year == 0 || value.year > 9999 {
    return Err(PdfError::Options(format!(
      "{label} year must be between 1 and 9999, got {}",
      value.year
    )));
  }
  if value.month.is_none()
    && (value.day.is_some()
      || value.hour.is_some()
      || value.minute.is_some()
      || value.second.is_some())
  {
    return Err(PdfError::Options(format!(
      "{label} components must form a contiguous year-to-second prefix"
    )));
  }
  if value.day.is_none()
    && (value.hour.is_some() || value.minute.is_some() || value.second.is_some())
  {
    return Err(PdfError::Options(format!(
      "{label} components must form a contiguous year-to-second prefix"
    )));
  }
  if value.hour.is_none() && (value.minute.is_some() || value.second.is_some()) {
    return Err(PdfError::Options(format!(
      "{label} components must form a contiguous year-to-second prefix"
    )));
  }
  if value.minute.is_none() && value.second.is_some() {
    return Err(PdfError::Options(format!(
      "{label} components must form a contiguous year-to-second prefix"
    )));
  }
  if value.utc_offset_hour.is_none() && value.utc_offset_minute.is_some() {
    return Err(PdfError::Options(format!(
      "{label} UTC offset minutes require an offset hour"
    )));
  }
  if value.utc_offset_hour.is_some() && value.hour.is_none() {
    return Err(PdfError::Options(format!(
      "{label} UTC offset requires a time component"
    )));
  }
  if let Some(hour) = value.utc_offset_hour
    && !(-23..=23).contains(&hour)
  {
    return Err(PdfError::Options(format!(
      "{label} UTC offset hour must be between -23 and 23, got {hour}"
    )));
  }
  if let Some(minute) = value.utc_offset_minute
    && minute > 59
  {
    return Err(PdfError::Options(format!(
      "{label} UTC offset minute must be between 0 and 59, got {minute}"
    )));
  }

  let year = i16::try_from(value.year).expect("validated four-digit PDF year fits i16");
  let component = |name: &str, value: u8| {
    i8::try_from(value)
      .map_err(|_| PdfError::Options(format!("{label} {name} is out of range: {value}")))
  };
  let month = component("month", value.month.unwrap_or(1))?;
  let day = component("day", value.day.unwrap_or(1))?;
  let hour = component("hour", value.hour.unwrap_or(0))?;
  let minute = component("minute", value.minute.unwrap_or(0))?;
  let second = component("second", value.second.unwrap_or(0))?;
  jiff::civil::DateTime::new(year, month, day, hour, minute, second, 0)
    .map_err(|error| PdfError::Options(format!("invalid {label}: {error}")))?;
  Ok(())
}

fn reject_unimplemented_options(
  document_kind: PdfDocumentKind,
  options: &PdfOptions,
) -> Result<()> {
  if options.general.skip_empty_pages {
    return unsupported(
      document_kind,
      PdfOptionFeature::SkipEmptyPages,
      "the layout model does not yet distinguish application-inserted blank pages",
    );
  }
  if options.general.remove_transparencies {
    return unsupported(
      document_kind,
      PdfOptionFeature::TransparencyFlattening,
      "transparent groups do not yet have a document-wide flattening pass",
    );
  }
  if options.watermark.is_some() {
    return unsupported(
      document_kind,
      PdfOptionFeature::Watermark,
      "watermarks need shaped Unicode text and archival-safe font embedding",
    );
  }
  if options.spreadsheet.single_page_sheets {
    return unsupported(
      document_kind,
      PdfOptionFeature::SinglePageSheets,
      "single-page sheets require spreadsheet pagination and drawing-scale integration",
    );
  }
  Ok(())
}

fn unsupported<T>(
  document_kind: PdfDocumentKind,
  feature: PdfOptionFeature,
  reason: &'static str,
) -> Result<T> {
  Err(PdfError::UnsupportedOption {
    feature,
    document_kind,
    reason,
  })
}

#[derive(Clone, Debug)]
pub struct PdfGeneralOptions {
  pub tagged_pdf: bool,
  pub pdf_ua_compliance: bool,
  pub export_bookmarks: bool,
  pub open_bookmark_levels: Option<i32>,
  pub page_range: Option<String>,
  pub skip_empty_pages: bool,
  pub remove_transparencies: bool,
}

impl Default for PdfGeneralOptions {
  fn default() -> Self {
    Self {
      tagged_pdf: false,
      pdf_ua_compliance: false,
      export_bookmarks: true,
      open_bookmark_levels: None,
      page_range: None,
      skip_empty_pages: false,
      remove_transparencies: false,
    }
  }
}

#[derive(Clone, Debug)]
pub struct PdfImageOptions {
  pub use_lossless_compression: bool,
  pub jpeg_quality: Option<u8>,
  pub reduce_resolution: bool,
  pub max_resolution_dpi: Option<u32>,
  /// Selects whether raster realization follows the explicit public image
  /// options or a Microsoft Office application's fixed-output quality
  /// profile.
  pub optimization_policy: PdfImageOptimizationPolicy,
}

impl Default for PdfImageOptions {
  fn default() -> Self {
    Self {
      use_lossless_compression: false,
      jpeg_quality: None,
      reduce_resolution: false,
      max_resolution_dpi: Some(300),
      optimization_policy: PdfImageOptimizationPolicy::Requested,
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PdfImageOptimizationPolicy {
  /// Apply `use_lossless_compression`, `jpeg_quality`, and the requested
  /// downsampling ceiling directly.
  #[default]
  Requested,
  /// Reproduce the selected Office application's fixed-output raster policy.
  /// Word, Excel, and PowerPoint expose one Print/Screen quality selector
  /// rather than independent JPEG and maximum-resolution arguments, so that
  /// selector owns both decisions. The document kind remains explicit because
  /// the applications do not share every raster realization detail.
  MicrosoftOfficeFixedOutput(PdfDocumentKind),
}

#[derive(Clone, Debug)]
pub struct PdfLinkOptions {
  pub export_relative_filesystem_links: bool,
  pub convert_office_targets_to_pdf_targets: bool,
  pub export_bookmarks_to_pdf_destinations: bool,
  pub default_action: PdfLinkDefaultAction,
}

impl Default for PdfLinkOptions {
  fn default() -> Self {
    Self {
      export_relative_filesystem_links: false,
      convert_office_targets_to_pdf_targets: false,
      export_bookmarks_to_pdf_destinations: false,
      default_action: PdfLinkDefaultAction::Uri,
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PdfLinkDefaultAction {
  #[default]
  Uri,
  UriDestination,
  Launch,
  RemoveExternalLinks,
}

#[derive(Clone, Debug)]
pub struct PdfFormOptions {
  pub export_form_fields: bool,
  pub submit_format: PdfFormSubmitFormat,
  pub allow_duplicate_field_names: bool,
}

impl Default for PdfFormOptions {
  fn default() -> Self {
    Self {
      export_form_fields: false,
      submit_format: PdfFormSubmitFormat::Pdf,
      allow_duplicate_field_names: false,
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PdfFormSubmitFormat {
  Html,
  Xml,
  Fdf,
  #[default]
  Pdf,
}

#[derive(Clone, Debug)]
pub struct PdfViewerOptions {
  pub page_mode: PdfViewerPageMode,
  pub page_layout: PdfPageLayout,
  pub magnification: PdfViewerMagnification,
  pub initial_page: u32,
  pub hide_toolbar: bool,
  pub hide_menubar: bool,
  pub hide_window_controls: bool,
  pub fit_window: bool,
  pub center_window: bool,
  pub display_document_title: bool,
  pub full_screen: bool,
  pub first_page_left: bool,
}

impl Default for PdfViewerOptions {
  fn default() -> Self {
    Self {
      page_mode: PdfViewerPageMode::Default,
      page_layout: PdfPageLayout::Default,
      magnification: PdfViewerMagnification::Default,
      initial_page: 1,
      hide_toolbar: false,
      hide_menubar: false,
      hide_window_controls: false,
      fit_window: false,
      center_window: false,
      display_document_title: true,
      full_screen: false,
      first_page_left: false,
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PdfViewerPageMode {
  #[default]
  Default,
  UseOutlines,
  UseThumbs,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PdfPageLayout {
  #[default]
  Default,
  SinglePage,
  Continuous,
  ContinuousFacing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PdfViewerMagnification {
  #[default]
  Default,
  FitInWindow,
  FitWidth,
  FitVisible,
  Zoom(f32),
}

#[derive(Clone, Debug, Default)]
pub struct PdfMetadataOptions {
  pub title: Option<String>,
  pub author: Option<String>,
  pub subject: Option<String>,
  pub keywords: Option<String>,
  pub creator: Option<String>,
  pub producer: Option<String>,
  /// Deterministic creation date written to both PDF document information and XMP metadata.
  ///
  /// The current backend also uses this value as the modification date so the
  /// two representations remain consistent for PDF/A validation.
  pub creation_date: Option<PdfDateTime>,
}

#[derive(Clone, Debug)]
pub struct PdfWatermarkOptions {
  pub text: String,
  pub color_rgb: Option<u32>,
  pub font_name: Option<String>,
  pub font_height_pt: Option<f32>,
  pub rotate_degrees: Option<f32>,
  pub tiled_text: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct PdfSpreadsheetOptions {
  pub single_page_sheets: bool,
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn layout_transparency_constraint_distinguishes_requested_and_office_profiles() {
    for standard in [PdfStandard::PdfA1a, PdfStandard::PdfA1b] {
      let options = PdfOptions {
        standards: vec![standard],
        ..PdfOptions::default()
      };
      assert!(options.layout_options().fixed_output_forbids_transparency);
    }

    for standard in [
      PdfStandard::Pdf17,
      PdfStandard::PdfA2b,
      PdfStandard::PdfA3b,
      PdfStandard::PdfA4,
      PdfStandard::PdfUa1,
    ] {
      let options = PdfOptions {
        standards: vec![standard],
        ..PdfOptions::default()
      };
      assert!(!options.layout_options().fixed_output_forbids_transparency);
    }

    let mut office_pdf_a3 = PdfOptions {
      standards: vec![PdfStandard::PdfA3a],
      ..PdfOptions::default()
    };
    office_pdf_a3.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    assert!(
      office_pdf_a3
        .layout_options()
        .fixed_output_forbids_transparency
    );

    let mut office_pdf_ua = PdfOptions {
      standards: vec![PdfStandard::Pdf17, PdfStandard::PdfUa1],
      ..PdfOptions::default()
    };
    office_pdf_ua.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    assert!(
      !office_pdf_ua
        .layout_options()
        .fixed_output_forbids_transparency
    );
  }

  #[test]
  fn pdf_ua_request_is_resolved_to_effective_tagging_and_outline_options() {
    let mut options = PdfOptions::default();
    options.standards.push(PdfStandard::PdfUa1);
    options.general.export_bookmarks = false;
    options.viewer.display_document_title = false;

    let resolved = options.resolve_for(PdfDocumentKind::Docx).unwrap();

    assert_eq!(resolved.effective.standards, vec![PdfStandard::PdfUa1]);
    assert!(resolved.effective.general.pdf_ua_compliance);
    assert!(resolved.effective.general.tagged_pdf);
    assert!(resolved.effective.general.export_bookmarks);
    assert!(resolved.effective.viewer.display_document_title);
    assert!(
      resolved
        .adjustments
        .iter()
        .any(|adjustment| adjustment.feature == PdfOptionFeature::TaggedPdf)
    );
  }

  #[test]
  fn inactive_image_suboptions_are_removed_from_effective_configuration() {
    let mut options = PdfOptions::default();
    options.images.max_resolution_dpi = Some(600);

    let resolved = options.resolve_for(PdfDocumentKind::Pptx).unwrap();

    assert_eq!(resolved.effective.images.max_resolution_dpi, None);
    assert!(
      resolved
        .adjustments
        .iter()
        .any(|adjustment| adjustment.feature == PdfOptionFeature::ImageDownsampling)
    );
  }

  #[test]
  fn lossless_images_remove_inapplicable_jpeg_quality() {
    let mut options = PdfOptions::default();
    options.images.use_lossless_compression = true;
    options.images.jpeg_quality = Some(80);

    let resolved = options.resolve_for(PdfDocumentKind::Xlsx).unwrap();

    assert_eq!(resolved.effective.images.jpeg_quality, None);
    assert!(
      resolved
        .adjustments
        .iter()
        .any(|adjustment| adjustment.feature == PdfOptionFeature::ImageCompression)
    );
  }

  #[test]
  fn field_user_profile_reaches_layout_without_inference_or_normalization() {
    let template: Arc<[u8]> = Arc::from(&b"resolved immutable template"[..]);
    let options = PdfOptions {
      field_user_name: Some("Mixed Name".into()),
      field_user_initials: Some(String::new()),
      field_template_path: Some(r"C:\Templates\Observed.dotm".into()),
      update_fields_at_print: Some(true),
      print_hidden_text: Some(true),
      linked_styles_template: Some(template.clone()),
      ..Default::default()
    };
    let resolved = options.resolve_for(PdfDocumentKind::Docx).unwrap();
    let layout = resolved.effective.layout_options();
    assert_eq!(layout.field_user_name.as_deref(), Some("Mixed Name"));
    assert_eq!(layout.field_user_initials.as_deref(), Some(""));
    assert_eq!(
      layout.field_template_path.as_deref(),
      Some(r"C:\Templates\Observed.dotm")
    );
    assert_eq!(layout.update_fields_at_print, Some(true));
    assert_eq!(layout.print_hidden_text, Some(true));
    assert!(Arc::ptr_eq(
      layout.linked_styles_template.as_ref().unwrap(),
      &template
    ));
  }

  #[test]
  fn layout_environment_is_canonicalized_and_records_ui_resource_fallback() {
    let mut options = PdfOptions {
      ui_language: Some("de_de".to_string()),
      format_locale: Some("fr_fr".to_string()),
      default_document_language: Some("ja_jp".to_string()),
      ..Default::default()
    };
    options.field_update_datetime = Some(ooxmlsdk_layout::options::FieldUpdateDateTime {
      year: 2024,
      month: 2,
      day: 29,
      hour: 23,
      minute: 59,
      second: 58,
    });
    options.field_update_time_zone = Some("Asia/Shanghai".to_string());

    let resolved = options.resolve_for(PdfDocumentKind::Docx).unwrap();

    assert_eq!(resolved.effective.ui_language.as_deref(), Some("de-DE"));
    assert_eq!(resolved.effective.format_locale.as_deref(), Some("fr-FR"));
    assert_eq!(
      resolved.effective.default_document_language.as_deref(),
      Some("ja-JP")
    );
    assert!(resolved.adjustments.iter().any(|adjustment| {
      adjustment.feature == PdfOptionFeature::UiLanguage
        && adjustment.reason.contains("fall back to English")
    }));
  }

  #[test]
  fn invalid_layout_environment_values_are_rejected_before_conversion() {
    let invalid_locale = PdfOptions {
      format_locale: Some("not a locale".to_string()),
      ..Default::default()
    };
    assert!(matches!(
      invalid_locale.resolve_for(PdfDocumentKind::Xlsx),
      Err(PdfError::Options(message)) if message.contains("invalid BCP 47 format locale")
    ));

    let invalid_date = PdfOptions {
      field_update_datetime: Some(ooxmlsdk_layout::options::FieldUpdateDateTime {
        year: 2023,
        month: 2,
        day: 29,
        hour: 0,
        minute: 0,
        second: 0,
      }),
      ..Default::default()
    };
    assert!(matches!(
      invalid_date.resolve_for(PdfDocumentKind::Docx),
      Err(PdfError::Options(message)) if message.contains("invalid field update date-time")
    ));

    let invalid_time_zone = PdfOptions {
      field_update_datetime: Some(ooxmlsdk_layout::options::FieldUpdateDateTime {
        year: 2024,
        month: 1,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
      }),
      field_update_time_zone: Some("Mars/Olympus_Mons".to_string()),
      ..Default::default()
    };
    assert!(matches!(
      invalid_time_zone.resolve_for(PdfDocumentKind::Pptx),
      Err(PdfError::Options(message)) if message.contains("invalid IANA field update time zone")
    ));
  }

  #[test]
  fn pdf_a_requires_a_valid_deterministic_document_date() {
    let mut missing = PdfOptions::default();
    missing.standards.push(PdfStandard::PdfA3a);
    assert!(matches!(
      missing.resolve_for(PdfDocumentKind::Docx),
      Err(PdfError::Options(message)) if message.contains("requires a deterministic metadata creation date")
    ));

    let mut valid = PdfOptions::default();
    valid.standards.push(PdfStandard::PdfA3a);
    valid.metadata.creation_date = Some(PdfDateTime {
      year: 2026,
      month: Some(8),
      day: Some(17),
      hour: Some(12),
      minute: Some(30),
      second: Some(45),
      utc_offset_hour: Some(8),
      utc_offset_minute: Some(0),
    });
    assert!(valid.resolve_for(PdfDocumentKind::Docx).is_ok());

    let mut invalid = PdfOptions::default();
    invalid.metadata.creation_date = Some(PdfDateTime {
      year: 2025,
      month: Some(2),
      day: Some(29),
      hour: None,
      minute: None,
      second: None,
      utc_offset_hour: None,
      utc_offset_minute: None,
    });
    assert!(matches!(
      invalid.resolve_for(PdfDocumentKind::Pptx),
      Err(PdfError::Options(message)) if message.contains("invalid metadata creation date")
    ));
  }

  #[test]
  fn attachment_validation_is_backend_independent_and_preserves_mime_boundaries() {
    let attachment = |path: &str, mime_type: &str, description: &str| PdfAttachment {
      path: path.to_string(),
      mime_type: mime_type.to_string(),
      description: description.to_string(),
      association: PdfAttachmentAssociation::Unspecified,
      data: Arc::from(&b"data"[..]),
      modification_date: None,
      compress: None,
    };

    validate_attachments(&[
      attachment("source.txt", "text/plain", "Source"),
      attachment(
        "数据.xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "Data",
      ),
    ])
    .unwrap();

    for mime_type in [
      "",
      "text",
      "text/",
      "/plain",
      "text/plain/extra",
      "text/plain*",
    ] {
      assert!(matches!(
        validate_attachments(&[attachment("source.txt", mime_type, "Source")]),
        Err(PdfError::Options(message)) if message.contains("invalid MIME type")
      ));
    }
    assert!(matches!(
      validate_attachments(&[attachment("", "text/plain", "Source")]),
      Err(PdfError::Options(message)) if message == "attachment path must not be empty"
    ));
    assert!(matches!(
      validate_attachments(&[attachment("source.txt", "text/plain", "")]),
      Err(PdfError::Options(message)) if message.contains("must have a description")
    ));
    assert!(matches!(
      validate_attachments(&[
        attachment("source.txt", "text/plain", "First"),
        attachment("source.txt", "text/plain", "Second"),
      ]),
      Err(PdfError::Options(message)) if message.contains("present more than once")
    ));
  }

  #[test]
  fn inactive_field_update_time_zone_is_removed_from_effective_configuration() {
    let options = PdfOptions {
      field_update_time_zone: Some("Asia/Shanghai".to_string()),
      ..Default::default()
    };

    let resolved = options.resolve_for(PdfDocumentKind::Docx).unwrap();

    assert_eq!(resolved.effective.field_update_time_zone, None);
    assert!(
      resolved
        .adjustments
        .iter()
        .any(|adjustment| { adjustment.feature == PdfOptionFeature::FieldUpdateTimeZone })
    );
  }

  #[test]
  fn xlsx_form_export_is_a_typed_unsupported_option() {
    let mut options = PdfOptions::default();
    options.forms.export_form_fields = true;

    assert!(matches!(
      options.resolve_for(PdfDocumentKind::Xlsx),
      Err(PdfError::UnsupportedOption {
        feature: PdfOptionFeature::FormFields,
        document_kind: PdfDocumentKind::Xlsx,
        ..
      })
    ));
  }

  #[test]
  fn unimplemented_watermark_is_not_silently_ignored() {
    let options = PdfOptions {
      watermark: Some(PdfWatermarkOptions {
        text: "Draft".to_string(),
        color_rgb: None,
        font_name: None,
        font_height_pt: None,
        rotate_degrees: None,
        tiled_text: None,
      }),
      ..Default::default()
    };

    assert!(matches!(
      options.resolve_for(PdfDocumentKind::Docx),
      Err(PdfError::UnsupportedOption {
        feature: PdfOptionFeature::Watermark,
        ..
      })
    ));
  }

  #[test]
  fn capability_report_matches_document_specific_form_support() {
    assert_eq!(
      pdf_option_support(PdfDocumentKind::Docx, PdfOptionFeature::FormFields),
      PdfOptionSupport::SupportedWithRestrictions
    );
    assert_eq!(
      pdf_option_support(PdfDocumentKind::Pptx, PdfOptionFeature::FormFields),
      PdfOptionSupport::Unsupported
    );
    assert_eq!(
      pdf_option_support(PdfDocumentKind::Xlsx, PdfOptionFeature::PageRange),
      PdfOptionSupport::Supported
    );
    assert_eq!(
      pdf_option_support(PdfDocumentKind::Docx, PdfOptionFeature::UiLanguage),
      PdfOptionSupport::SupportedWithRestrictions
    );
    assert_eq!(
      pdf_option_support(PdfDocumentKind::Xlsx, PdfOptionFeature::PaperSize),
      PdfOptionSupport::Unsupported
    );
  }
}
