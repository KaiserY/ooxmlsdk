//! Convert Word, Excel and PowerPoint files to PDF.
//!
//! Use [`convert_docx`], [`convert_xlsx`] or [`convert_pptx`] for Office Open XML,
//! and [`convert_doc`], [`convert_xls`] or [`convert_ppt`] for binary Office files.
//! Both paths lay out pages with `ooxmlsdk-layout` and share the PDF writer.
#![forbid(unsafe_code)]

mod diagnostics;
mod error;
mod legacy;
mod options;
mod render;

use std::io::{Read, Seek};

use ooxmlsdk::parts::{
  presentation_document::PresentationDocument, spreadsheet_document::SpreadsheetDocument,
  wordprocessing_document::WordprocessingDocument,
};
use ooxmlsdk::sdk::{
  FileFormatVersion, MarkupCompatibilityProcessMode, MarkupCompatibilityProcessSettings,
  OpenSettings,
};

use ooxmlsdk_layout::LayoutDocument;

pub use diagnostics::{
  PdfConversionDiagnostics, PdfConversionOutput, PdfFontAudit, PdfFontAuditIssue,
  PdfFontAuditIssueKind, PdfFontAuditOutput, PdfFontFaceDiagnostics, PdfGlyphBoundsDiagnostics,
  PdfGlyphDiagnostics, PdfGlyphRunDiagnostics, PdfPageDiagnostics, PdfTextPortionDiagnostics,
  PdfTextPortionKind, PdfTextRunDiagnostics,
};
pub use error::{PdfError, Result};
pub use legacy::{
  convert_doc, convert_doc_file, convert_doc_with_diagnostics, convert_doc_with_font_audit,
  convert_ppt, convert_ppt_file, convert_ppt_with_diagnostics, convert_ppt_with_font_audit,
  convert_xls, convert_xls_file, convert_xls_with_diagnostics, convert_xls_with_font_audit,
};
pub use ooxmlsdk_layout::docx::{DocxLayoutLineSummary, DocxLayoutRowSummary, DocxLayoutSummary};
pub use ooxmlsdk_layout::options::FieldUpdateDateTime;
pub use ooxmlsdk_layout::pptx::{
  PptxBulletParagraphSummary, PptxDrawShapeSummary, PptxLayoutSummary,
  PptxSmartArtTextShapeSummary, PptxTextShapeSummary,
};
pub use options::{
  PdfAttachment, PdfAttachmentAssociation, PdfDateTime, PdfDocumentKind, PdfFormOptions,
  PdfFormSubmitFormat, PdfGeneralOptions, PdfImageOptimizationPolicy, PdfImageOptions,
  PdfLinkDefaultAction, PdfLinkOptions, PdfMetadataOptions, PdfOptimizeFor, PdfOptionAdjustment,
  PdfOptionFeature, PdfOptionSupport, PdfOptions, PdfPageLayout, PdfSpreadsheetOptions,
  PdfStandard, PdfViewerMagnification, PdfViewerOptions, PdfViewerPageMode, PdfWatermarkOptions,
  ResolvedPdfOptions, pdf_option_support,
};

/// Validate and normalize a requested option set for one Office document family.
///
/// Conversion entry points apply the same checks before layout. Callers that generate test
/// plans can use the same function to store the effective configuration and
/// any implied settings rather than assuming every requested field is active.
pub fn resolve_pdf_options(
  document_kind: PdfDocumentKind,
  options: &PdfOptions,
) -> Result<ResolvedPdfOptions> {
  options.clone().resolve_for(document_kind)
}

fn office_open_settings() -> OpenSettings {
  OpenSettings {
    markup_compatibility_process_settings: MarkupCompatibilityProcessSettings {
      process_mode: MarkupCompatibilityProcessMode::ProcessLoadedPartsOnly,
      target_file_format_version: FileFormatVersion::Microsoft365,
    },
    ..Default::default()
  }
}

fn layout_docx(
  document: &WordprocessingDocument,
  options: PdfOptions,
) -> Result<(LayoutDocument<'static>, PdfOptions)> {
  let options = options.resolve_for(PdfDocumentKind::Docx)?.into_effective();
  let pages = ooxmlsdk_layout::docx::layout_document(document, &options.layout_options())?;
  Ok((pages, options))
}

/// Convert a DOCX stream into PDF bytes.
pub fn convert_docx<R>(reader: R, options: PdfOptions) -> Result<Vec<u8>>
where
  R: Read + Seek,
{
  let document = WordprocessingDocument::new_with_settings(reader, office_open_settings())?;
  convert_wordprocessing_document(&document, options)
}

/// Convert a DOCX stream and return the exact font/glyph data passed to PDF serialization.
pub fn convert_docx_with_diagnostics<R>(
  reader: R,
  options: PdfOptions,
) -> Result<PdfConversionOutput>
where
  R: Read + Seek,
{
  let document = WordprocessingDocument::new_with_settings(reader, office_open_settings())?;
  let (pages, options) = layout_docx(&document, options)?;
  render::render_with_diagnostics(&pages, &options)
}

/// Convert a DOCX stream and return a bounded font-integrity audit.
pub fn convert_docx_with_font_audit<R>(reader: R, options: PdfOptions) -> Result<PdfFontAuditOutput>
where
  R: Read + Seek,
{
  let document = WordprocessingDocument::new_with_settings(reader, office_open_settings())?;
  let (pages, options) = layout_docx(&document, options)?;
  render::render_with_font_audit(&pages, &options)
}

/// Convert an opened Wordprocessing document into PDF bytes.
pub fn convert_wordprocessing_document(
  document: &WordprocessingDocument,
  options: PdfOptions,
) -> Result<Vec<u8>> {
  let (pages, options) = layout_docx(document, options)?;
  render::render(&pages, &options)
}

/// Inspect DOCX layout line boxes without rendering to PDF.
///
/// This mirrors upstream layout-dump tests that assert line metrics directly
/// instead of going through PDF text extraction.
pub fn inspect_docx_layout<R>(reader: R, options: PdfOptions) -> Result<DocxLayoutSummary>
where
  R: Read + Seek,
{
  let document = WordprocessingDocument::new_with_settings(reader, office_open_settings())?;
  let mut layout_options = options.layout_options();
  layout_options.diagnostics = ooxmlsdk_layout::options::LayoutDiagnosticsOptions {
    collect_debug_records: true,
    collect_reflow_records: true,
    preserve_source_links: true,
  };
  Ok(ooxmlsdk_layout::docx::inspect_layout(
    &document,
    &layout_options,
  )?)
}

/// Inspect PPTX SmartArt layout without rendering to PDF.
///
/// This mirrors upstream SmartArt import tests that assert shape text
/// distances and `TakeTextAnchorRect()` values directly.
pub fn inspect_pptx_layout<R>(reader: R, _options: PdfOptions) -> Result<PptxLayoutSummary>
where
  R: Read + Seek,
{
  let document = PresentationDocument::new_with_settings(reader, office_open_settings())?;
  ooxmlsdk_layout::pptx::inspect_layout(&document).map_err(Into::into)
}

fn layout_xlsx(
  document: &SpreadsheetDocument,
  options: PdfOptions,
) -> Result<(LayoutDocument<'static>, PdfOptions)> {
  let options = options.resolve_for(PdfDocumentKind::Xlsx)?.into_effective();
  let pages = ooxmlsdk_layout::xlsx::layout_document(document, &options.layout_options())?;
  Ok((pages, options))
}

/// Convert an XLSX stream into PDF bytes.
pub fn convert_xlsx<R>(reader: R, options: PdfOptions) -> Result<Vec<u8>>
where
  R: Read + Seek,
{
  let document = SpreadsheetDocument::new_with_settings(reader, office_open_settings())?;
  convert_spreadsheet_document(&document, options)
}

/// Convert an XLSX stream and return the exact font/glyph data passed to PDF serialization.
pub fn convert_xlsx_with_diagnostics<R>(
  reader: R,
  options: PdfOptions,
) -> Result<PdfConversionOutput>
where
  R: Read + Seek,
{
  let document = SpreadsheetDocument::new_with_settings(reader, office_open_settings())?;
  let (pages, options) = layout_xlsx(&document, options)?;
  render::render_with_diagnostics(&pages, &options)
}

/// Convert an XLSX stream and return a bounded font-integrity audit.
pub fn convert_xlsx_with_font_audit<R>(reader: R, options: PdfOptions) -> Result<PdfFontAuditOutput>
where
  R: Read + Seek,
{
  let document = SpreadsheetDocument::new_with_settings(reader, office_open_settings())?;
  let (pages, options) = layout_xlsx(&document, options)?;
  render::render_with_font_audit(&pages, &options)
}

/// Convert an opened spreadsheet document into PDF bytes.
pub fn convert_spreadsheet_document(
  document: &SpreadsheetDocument,
  options: PdfOptions,
) -> Result<Vec<u8>> {
  let (pages, options) = layout_xlsx(document, options)?;
  render::render(&pages, &options)
}

fn layout_pptx(
  document: &PresentationDocument,
  options: PdfOptions,
) -> Result<(LayoutDocument<'static>, PdfOptions)> {
  let options = options.resolve_for(PdfDocumentKind::Pptx)?.into_effective();
  let pages = render::layout_presentation(document, &options)?;
  Ok((pages, options))
}

/// Convert a PPTX stream into PDF bytes.
pub fn convert_pptx<R>(reader: R, options: PdfOptions) -> Result<Vec<u8>>
where
  R: Read + Seek,
{
  let document = PresentationDocument::new_with_settings(reader, office_open_settings())?;
  convert_presentation_document(&document, options)
}

/// Convert a PPTX stream and return the exact font/glyph data passed to PDF serialization.
pub fn convert_pptx_with_diagnostics<R>(
  reader: R,
  options: PdfOptions,
) -> Result<PdfConversionOutput>
where
  R: Read + Seek,
{
  let document = PresentationDocument::new_with_settings(reader, office_open_settings())?;
  let (pages, options) = layout_pptx(&document, options)?;
  render::render_with_diagnostics(&pages, &options)
}

/// Convert a PPTX stream and return a bounded font-integrity audit.
pub fn convert_pptx_with_font_audit<R>(reader: R, options: PdfOptions) -> Result<PdfFontAuditOutput>
where
  R: Read + Seek,
{
  let document = PresentationDocument::new_with_settings(reader, office_open_settings())?;
  let (pages, options) = layout_pptx(&document, options)?;
  render::render_with_font_audit(&pages, &options)
}

/// Convert an opened presentation document into PDF bytes.
pub fn convert_presentation_document(
  document: &PresentationDocument,
  options: PdfOptions,
) -> Result<Vec<u8>> {
  let (pages, options) = layout_pptx(document, options)?;
  render::render(&pages, &options)
}
