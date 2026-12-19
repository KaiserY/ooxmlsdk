use std::io::{Cursor, Read};
use std::sync::Arc;

use olecfsdk::cfb::CompoundFile;
use olecfsdk::doc::DocFile;
use olecfsdk::limits::Limits;
use olecfsdk::ppt::PptFile;
use olecfsdk::xls::XlsFile;
use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
use ooxmlsdk::parts::wordprocessing_document::WordprocessingDocument;
use ooxmlsdk_layout::{LayoutDocument, LayoutOptions, docx};

use crate::{
  PdfConversionOutput, PdfDocumentKind, PdfFontAuditOutput, PdfOptions, Result, render,
  resolve_pdf_options,
};

const ZIP_LOCAL_HEADER: &[u8] = b"PK\x03\x04";

/// Convert a Word 97–2003 DOC or DOT stream directly to PDF.
///
/// Word fixed output also recognizes WordprocessingML packages, empty
/// files and selected plain or encoded text inputs. Use a parsed `DocFile` for DOC-only input.
pub fn convert_doc(reader: impl Read, options: PdfOptions) -> Result<Vec<u8>> {
  let (document, options) = layout_word_reader(reader, options)?;
  render::render(&document, &options)
}

/// Convert a parsed binary Word file to PDF.
pub fn convert_doc_file(file: &DocFile, options: PdfOptions) -> Result<Vec<u8>> {
  let (layout, options) = word_options(options)?;
  let document = docx::layout_binary_document(file, &layout)?;
  render::render(&document, &options)
}

/// Convert a binary Word file and return its PDF text and glyph diagnostics.
pub fn convert_doc_with_diagnostics(
  reader: impl Read,
  options: PdfOptions,
) -> Result<PdfConversionOutput> {
  let (document, options) = layout_word_reader(reader, options)?;
  render::render_with_diagnostics(&document, &options)
}

/// Convert a binary Word file with a bounded font-integrity audit.
pub fn convert_doc_with_font_audit(
  reader: impl Read,
  options: PdfOptions,
) -> Result<PdfFontAuditOutput> {
  let (document, options) = layout_word_reader(reader, options)?;
  render::render_with_font_audit(&document, &options)
}

fn layout_word_reader(
  reader: impl Read,
  options: PdfOptions,
) -> Result<(LayoutDocument<'static>, PdfOptions)> {
  let limits = Limits::default();
  let source = limits.read_file(reader)?;
  let (layout, options) = word_options(options)?;
  if options.is_word_fixed_output() {
    // Only a zero-byte file opens as a new document.
    if source.is_empty() {
      return Ok((docx::layout_empty_document(&layout)?, options));
    }
    // A .doc extension can hide a WordprocessingML package. Open the
    // original bytes and let the Word reader validate the main part.
    if source.starts_with(ZIP_LOCAL_HEADER) {
      let package = WordprocessingDocument::new_with_settings(
        Cursor::new(source),
        crate::office_open_settings(),
      )?;
      return Ok((docx::layout_document(&package, &layout)?, options));
    }
    if let Some(document) = docx::try_layout_word_flat_text(&source, &layout)? {
      return Ok((document, options));
    }
  }
  let source = Arc::new(source);
  let storage = CompoundFile::from_shared_archive_with_limits(Arc::clone(&source), limits);
  if options.is_word_fixed_output()
    && let Some(document) = docx::try_layout_word_plain_text(storage.as_ref(), &source, &layout)?
  {
    return Ok((document, options));
  }
  drop(source);
  let document = docx::layout_binary_document(&DocFile::from_compound_file(storage?)?, &layout)?;
  Ok((document, options))
}

fn word_options(options: PdfOptions) -> Result<(LayoutOptions, PdfOptions)> {
  let mut options = resolve_pdf_options(PdfDocumentKind::Docx, &options)?.into_effective();
  Ok((options.take_layout_options(), options))
}

/// Convert a binary Excel workbook directly to PDF.
///
/// Excel 5.0/95 support covers basic worksheet cells, styles and print settings.
/// Excel fixed output also recognizes SpreadsheetML packages, XML Spreadsheet 2003
/// and delimited text with an XLS extension. Use a parsed `XlsFile` for binary-only input.
pub fn convert_xls(reader: impl Read, options: PdfOptions) -> Result<Vec<u8>> {
  let (document, options) = layout_excel_reader(reader, options)?;
  render::render(&document, &options)
}

/// Convert a parsed binary Excel workbook to PDF.
pub fn convert_xls_file(file: &XlsFile, options: PdfOptions) -> Result<Vec<u8>> {
  let (document, options) = layout_excel(file, options)?;
  render::render(&document, &options)
}

/// Convert a binary Excel file and return its PDF text and glyph diagnostics.
pub fn convert_xls_with_diagnostics(
  reader: impl Read,
  options: PdfOptions,
) -> Result<PdfConversionOutput> {
  let (document, options) = layout_excel_reader(reader, options)?;
  render::render_with_diagnostics(&document, &options)
}

/// Convert a binary Excel file with a bounded font-integrity audit.
pub fn convert_xls_with_font_audit(
  reader: impl Read,
  options: PdfOptions,
) -> Result<PdfFontAuditOutput> {
  let (document, options) = layout_excel_reader(reader, options)?;
  render::render_with_font_audit(&document, &options)
}

fn layout_excel_reader(
  reader: impl Read,
  options: PdfOptions,
) -> Result<(LayoutDocument<'static>, PdfOptions)> {
  let limits = Limits::default();
  let source = limits.read_file(reader)?;
  let fixed_output = options.office_fixed_output_kind() == Some(PdfDocumentKind::Xlsx);
  let mut options = resolve_pdf_options(PdfDocumentKind::Xlsx, &options)?.into_effective();
  if fixed_output && source.starts_with(ZIP_LOCAL_HEADER) {
    // The signature selects the reader. The package must have an Excel main part.
    let package =
      SpreadsheetDocument::new_with_settings(Cursor::new(source), crate::office_open_settings())?;
    return Ok((crate::xlsx::layout(&package, &mut options)?, options));
  }
  let layout = options.take_layout_options();
  if fixed_output
    && let Some(document) = ooxmlsdk_layout::xlsx::try_layout_excel_flat(&source, &layout)
  {
    return Ok((document, options));
  }
  let file = XlsFile::from_vec_with_limits(source, limits)?;
  let document = ooxmlsdk_layout::xlsx::layout_binary_workbook(&file, &layout)?;
  Ok((document, options))
}

fn layout_excel(
  file: &XlsFile,
  options: PdfOptions,
) -> Result<(LayoutDocument<'static>, PdfOptions)> {
  let mut options = resolve_pdf_options(PdfDocumentKind::Xlsx, &options)?.into_effective();
  let layout_options = options.take_layout_options();
  let document = ooxmlsdk_layout::xlsx::layout_binary_workbook(file, &layout_options)?;
  Ok((document, options))
}

/// Convert a PowerPoint 97–2003 PPT, POT or PPS stream directly to PDF.
pub fn convert_ppt(reader: impl Read, options: PdfOptions) -> Result<Vec<u8>> {
  convert_ppt_file(&PptFile::from_reader(reader)?, options)
}

/// Convert a parsed binary PowerPoint presentation to PDF.
pub fn convert_ppt_file(file: &PptFile, options: PdfOptions) -> Result<Vec<u8>> {
  let (document, options) = layout_powerpoint(file, options)?;
  render::render(&document, &options)
}

/// Convert a binary PowerPoint file and return its PDF text and glyph diagnostics.
pub fn convert_ppt_with_diagnostics(
  reader: impl Read,
  options: PdfOptions,
) -> Result<PdfConversionOutput> {
  let (document, options) = layout_powerpoint(&PptFile::from_reader(reader)?, options)?;
  render::render_with_diagnostics(&document, &options)
}

/// Convert a binary PowerPoint file with a bounded font-integrity audit.
pub fn convert_ppt_with_font_audit(
  reader: impl Read,
  options: PdfOptions,
) -> Result<PdfFontAuditOutput> {
  let (document, options) = layout_powerpoint(&PptFile::from_reader(reader)?, options)?;
  render::render_with_font_audit(&document, &options)
}

fn layout_powerpoint(
  file: &PptFile,
  options: PdfOptions,
) -> Result<(LayoutDocument<'static>, PdfOptions)> {
  let mut options = resolve_pdf_options(PdfDocumentKind::Pptx, &options)?.into_effective();
  let layout_options = options.take_layout_options();
  let document = ooxmlsdk_layout::pptx::layout_binary_presentation(file, &layout_options)?;
  Ok((document, options))
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::{PdfError, PdfImageOptimizationPolicy};

  #[test]
  fn only_excel_fixed_output_routes_zip_input_to_the_package_reader() {
    let mut options = PdfOptions::default();
    assert!(matches!(
      layout_excel_reader(ZIP_LOCAL_HEADER, options.clone()),
      Err(PdfError::BinaryOffice(_))
    ));
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx);
    assert!(matches!(
      layout_excel_reader(ZIP_LOCAL_HEADER, options.clone()),
      Err(PdfError::Ooxml(_))
    ));
    assert!(matches!(
      layout_excel_reader(&[0xd0, 0xcf][..], options),
      Err(PdfError::BinaryOffice(_))
    ));
  }

  #[test]
  fn only_word_fixed_output_opens_an_empty_stream_as_a_blank_document() {
    let empty: &[u8] = &[];
    assert!(matches!(
      layout_word_reader(empty, PdfOptions::default()),
      Err(PdfError::BinaryOffice(_))
    ));
    let mut options = PdfOptions {
      default_document_language: Some("zh-CN".into()),
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    assert!(matches!(
      layout_word_reader(&[0xd0, 0xcf][..], options.clone()),
      Err(PdfError::BinaryOffice(_))
    ));
    let (document, _) = layout_word_reader(empty, options).unwrap();
    let [page] = &document.pages[..] else {
      panic!("expected one blank page");
    };
    assert_eq!(page.setup.size.width.0, 595.3);
    assert_eq!(page.setup.size.height.0, 841.9);
    assert_eq!(page.setup.margins.left.0, 90.0);
  }
}
