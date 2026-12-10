//! Device-space rendering kernels shared by Office layout and fixed output.
#![forbid(unsafe_code)]

pub mod coverage;
pub mod direct2d;
pub mod gaussian;
pub mod gdiplus_resample;
pub mod raster;

#[cfg(feature = "svg")]
pub mod svg;
