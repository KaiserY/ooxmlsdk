use thiserror::Error;

use crate::options::{PdfDocumentKind, PdfOptionFeature};

pub type Result<T> = std::result::Result<T, PdfError>;

#[derive(Debug, Error)]
pub enum PdfError {
  #[error(transparent)]
  Ooxml(#[from] ooxmlsdk::common::SdkError),
  #[error(transparent)]
  BinaryOffice(#[from] olecfsdk::Error),

  #[error(transparent)]
  Layout(#[from] ooxmlsdk_layout::error::LayoutError),

  #[error("PDF image processing failed: {0}")]
  Image(String),

  #[error("invalid PDF options: {0}")]
  Options(String),

  #[error("PDF option {feature} is not supported for {document_kind}: {reason}")]
  UnsupportedOption {
    feature: PdfOptionFeature,
    document_kind: PdfDocumentKind,
    reason: &'static str,
  },

  #[error("direct PDF writer failed: {0}")]
  Writer(String),

  #[error("direct PDF writer does not yet support {feature}")]
  DirectWriterUnsupported { feature: &'static str },
}
