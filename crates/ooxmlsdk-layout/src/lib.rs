//! Layout trees, page selection and display lists for Word, Excel and PowerPoint.
// rustdoc follows nested OOXML chart and VML types when inferring auto traits.
#![cfg_attr(doc, recursion_limit = "512")]
#![forbid(unsafe_code)]

pub mod common;
pub mod docx;
pub mod error;
mod field_datetime;
pub mod fonts;
pub mod hyphenation;
mod legacy_text;
#[doc(hidden)]
pub mod localization;
mod model;
pub mod options;
pub mod pptx;
pub mod render;
mod text_layout;
pub mod text_metrics;
pub mod units;
pub mod xlsx;

pub use common::LayoutDocument;
pub use common::LayoutDocument as CommonLayoutDocument;
pub use error::{LayoutError, Result};
pub use options::LayoutOptions;
