//! Shared font discovery, fallback, shaping and text metrics for Office documents.
#![forbid(unsafe_code)]

mod error;
mod model;
mod wordprocessing_arabic_plan;

pub use error::{FontError, Result};
pub use model::*;
