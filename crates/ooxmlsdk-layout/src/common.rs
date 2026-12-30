pub(crate) mod color_math;
mod debug;
mod display;
pub(crate) mod drawingml_3d;
pub(crate) mod drawingml_color;
mod drawingml_curve_stroke;
pub(crate) mod drawingml_custom_geometry;
pub(crate) mod drawingml_device_stroke;
mod drawingml_direct_inset;
pub(crate) mod drawingml_geometry;
pub(crate) mod drawingml_gradient;
pub(crate) mod drawingml_image_crop;
pub(crate) mod drawingml_image_effects;
pub(crate) mod drawingml_image_tile;
mod drawingml_mil_raster;
pub(crate) mod drawingml_missing_picture;
pub(crate) use drawingml_mil_raster::flatten_gdiplus_device_path;
pub(crate) mod drawingml_pattern;
pub(crate) mod drawingml_preset_data;
mod drawingml_preset_data_generated;
pub(crate) mod drawingml_preset_geometry;
pub(crate) mod drawingml_shape_raster;
pub(crate) mod drawingml_stroke;
pub(crate) mod drawingml_text_warp;
mod drawingml_text_warp_data_generated;
#[doc(hidden)]
pub mod fixed_output_device;
#[doc(hidden)]
pub use ooxmlsdk_render::gdiplus_resample;
mod geom;
pub(crate) mod office_art;
pub(crate) mod office_art_geometry;
pub(crate) mod office_art_image;
mod style;
pub mod text_warp_projection;
mod units;
pub(crate) mod vml_path_bounds;
pub mod wordprocessing_device;
mod wordprocessing_emphasis;
pub use wordprocessing_emphasis::*;

/// Internal paint marker for a DrawingML picture whose embedded image part is
/// absent while its authored host frame remains visible.
pub const MISSING_EMBEDDED_PICTURE_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.missing-embedded-picture";

/// Uncached Word binary picture link. Its frame and icon use the legacy
/// device grid even in a document exported for screen viewing.
pub const MISSING_DOC_PICTURE_CONTENT_TYPE: &str = "application/vnd.ooxmlsdk.missing-doc-picture";

pub use debug::*;
pub use display::*;
pub use drawingml_gradient::{
  bind_path_transform_to_bounds, office_sigma_blend, resolved_stops as resolve_gradient_stops,
};
pub use drawingml_stroke::{
  StrokeMarkerGeometry, drawingml_triangle_stroke_outline, shortened_straight_shaft,
  stroke_marker_geometries,
};
pub use geom::*;
pub use ooxmlsdk_render::gdiplus_resample::gdiplus_unassociate_rgb;
pub use style::*;
pub use units::*;
