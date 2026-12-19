mod activex;
pub(crate) mod chart;
mod display;
pub(crate) mod drawingml;
mod embedded_fonts;
mod gradient;
mod import;
mod legacy;
mod legacy_diagram_text;
mod model3d;
mod ole;
mod presentation;
mod shadow;
mod shape;
mod shape_group_context;
mod slide;
mod slide_fragment;

pub(crate) use display::{
  DrawingmlFixedOutputShape, DrawingmlFixedOutputTarget, effective_text_3d,
  render_drawingml_fixed_output_shape, render_drawingml_text_camera, resolved_text_camera_style,
  text_items_ink_bounds,
};

use ooxmlsdk::parts::presentation_document::PresentationDocument;

use crate::error::Result;
use crate::options::LayoutOptions;

use import::PowerPointImport;

pub use legacy::layout_binary_presentation;

#[derive(Clone, Debug, Default)]
pub struct PptxLayoutSummary {
  pub is_endless: bool,
  pub is_automatic: bool,
  pub first_page_name: Option<String>,
  pub custom_show_name: Option<String>,
  pub embed_true_type_fonts: bool,
  pub save_subset_fonts: bool,
  pub embedded_font_typefaces: Vec<String>,
  pub notes_page_shape_counts: Vec<usize>,
  pub draw_page_shape_counts: Vec<usize>,
  pub draw_shapes: Vec<PptxDrawShapeSummary>,
  pub master_text_shapes: Vec<PptxTextShapeSummary>,
  pub smartart_text_shapes: Vec<PptxSmartArtTextShapeSummary>,
  pub bullet_paragraphs: Vec<PptxBulletParagraphSummary>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PptxDrawShapeSummary {
  pub page_index: usize,
  pub shape_path: Vec<usize>,
  pub service_name: String,
  pub geometry: Option<String>,
  pub text: String,
  pub left_100mm: i32,
  pub top_100mm: i32,
  pub right_100mm: i32,
  pub bottom_100mm: i32,
  pub width_100mm: i32,
  pub height_100mm: i32,
  pub fill_style: String,
  pub fill_uses_slide_background: bool,
  pub gradient_style: Option<String>,
  pub gradient_angle: Option<i16>,
  pub text_left_distance_100mm: Option<i32>,
  pub text_upper_distance_100mm: Option<i32>,
  pub text_right_distance_100mm: Option<i32>,
  pub text_lower_distance_100mm: Option<i32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PptxTextShapeSummary {
  pub master_page_index: usize,
  pub shape_index: usize,
  pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PptxSmartArtTextShapeSummary {
  pub page_index: usize,
  pub text: String,
  pub text_left_distance_100mm: i32,
  pub text_upper_distance_100mm: i32,
  pub text_anchor_left_100mm: i32,
  pub text_anchor_top_100mm: i32,
  pub text_anchor_right_100mm: i32,
  pub text_anchor_bottom_100mm: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PptxBulletParagraphSummary {
  pub page_index: usize,
  pub paragraph_index: usize,
  pub text: String,
  pub character: Option<String>,
  pub font: Option<String>,
  pub left_margin_100mm: i32,
  pub indent_100mm: i32,
  pub graphic_width_100mm: Option<i32>,
  pub graphic_height_100mm: Option<i32>,
}

pub fn layout(
  package: &PresentationDocument,
  options: &LayoutOptions,
) -> Result<crate::common::LayoutDocument<'static>> {
  layout_document(package, options)
}

pub fn layout_document(
  package: &PresentationDocument,
  options: &LayoutOptions,
) -> Result<crate::common::LayoutDocument<'static>> {
  Ok(PresentationLayout::new(package, options)?.layout_pages(|_| true))
}

/// An imported presentation with its output slide order resolved.
pub struct PresentationLayout<'a> {
  import: PowerPointImport,
  options: &'a LayoutOptions,
}

impl<'a> PresentationLayout<'a> {
  pub fn new(package: &PresentationDocument, options: &'a LayoutOptions) -> Result<Self> {
    let import = PowerPointImport::import_document(package)?;
    Ok(Self::from_import(import, options))
  }

  fn from_import(mut import: PowerPointImport, options: &'a LayoutOptions) -> Self {
    import.field_update_datetime = options.field_update_datetime;
    import.field_format_locale = options
      .format_locale
      .clone()
      .or_else(|| options.ui_language.clone());
    import.shape_font_substitutions = options.powerpoint_shape_font_substitutions.clone();
    Self { import, options }
  }

  fn slides(&self) -> impl Iterator<Item = (usize, &slide::SlidePersist)> {
    self
      .import
      .draw_pages
      .iter()
      .enumerate()
      .filter(|(_, slide)| slide.visible || self.options.include_hidden_slides)
  }

  /// Includes the blank output page used for an empty presentation.
  pub fn page_count(&self) -> usize {
    self.slides().count().max(1)
  }

  /// Paint selected zero-based output pages. Unselected pages retain their
  /// size and index so links, fields and subsequent output reordering still
  /// refer to the original slides.
  pub fn layout_pages(
    &self,
    include: impl Fn(usize) -> bool,
  ) -> crate::common::LayoutDocument<'static> {
    let mut document = display::lower_to_layout_document(self, include);
    if self.options.diagnostics.collect_debug_records {
      document
        .debug_records
        .extend(display::debug_records(&self.import));
    }
    document
  }
}

pub fn inspect_layout(package: &PresentationDocument) -> Result<PptxLayoutSummary> {
  let import = PowerPointImport::import_document(package)?;
  Ok(display::inspect_layout_summary(&import))
}
