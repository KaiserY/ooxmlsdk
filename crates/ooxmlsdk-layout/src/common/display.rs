use std::borrow::Cow;
use std::sync::Arc;

use bytes::Bytes;
use kurbo::{Affine, BezPath, PathEl, Point as KurboPoint, flatten};
use ooxmlsdk::schemas::{
  schemas_openxmlformats_org_drawingml_2006_main as a,
  schemas_openxmlformats_org_wordprocessingml_2006_main as w,
};
use ooxmlsdk_fonts::{FontId, ShapedGlyph, ShapedRun};

use crate::common::{Color, Fill, Insets, Point, Pt, Rect, Size, Stroke, Transform};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutDocument<'doc> {
  pub engine_kind: LayoutEngineKind,
  pub options: LayoutOptions,
  pub pages: Vec<DisplayPage<'doc>>,
  pub form_widgets: Vec<FormWidget<'doc>>,
  pub frames: Vec<FrameRecord<'doc>>,
  pub follows: Vec<FrameFollow>,
  pub outline_entries: Vec<OutlineEntry<'doc>>,
  pub anchor_pages: Vec<AnchorPage<'doc>>,
  pub reflow: ReflowDiagnostics<'doc>,
  pub debug_records: Vec<crate::common::DebugRecord<'doc>>,
  pub unsupported: Vec<UnsupportedLayoutFeature<'doc>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LayoutEngineKind {
  #[default]
  Docx,
  Xlsx,
  Pptx,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutOptions {
  pub collect_debug: bool,
  pub approximate_unsupported: bool,
  pub preserve_source_links: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnchorPage<'doc> {
  pub name: Cow<'doc, str>,
  pub page_index: usize,
  pub section_index: usize,
  pub section_page_index: usize,
  pub physical_page_number: usize,
  pub virtual_page_number: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayDocument<'doc> {
  pub pages: Vec<DisplayPage<'doc>>,
  pub resources: DisplayResources<'doc>,
  pub outlines: Vec<OutlineItem<'doc>>,
  pub links: Vec<LinkArea<'doc>>,
  pub accessibility_hints: Vec<AccessibilityHint<'doc>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayPage<'doc> {
  pub name: Option<Cow<'doc, str>>,
  pub section_index: usize,
  pub section_page_index: usize,
  pub setup: PageSetup,
  pub bounds: Rect,
  pub background: Option<Fill<'doc>>,
  pub items: Vec<DisplayItem<'doc>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DisplayItem<'doc> {
  Text(Box<TextRun<'doc>>),
  Glyphs(GlyphRun<'doc>),
  Image(ImageItem<'doc>),
  Group(CompositingGroup<'doc>),
  Path(PathItem<'doc>),
  Rect(RectItem<'doc>),
  Line(LineItem<'doc>),
  LinkArea(LinkArea<'doc>),
  AnnotationHint(AnnotationHint<'doc>),
  Clip(ClipItem),
  Transform(Transform),
}

impl<'doc> DisplayItem<'doc> {
  pub(crate) fn stroke_mut(&mut self) -> Option<&mut Stroke<'doc>> {
    match self {
      Self::Path(path) => path.stroke.as_mut(),
      Self::Rect(rect) => rect.stroke.as_mut(),
      Self::Line(line) => Some(&mut line.stroke),
      _ => None,
    }
  }
}

/// A group clip in the coordinate system of its parent.
#[derive(Clone, Debug, PartialEq)]
pub enum GroupClip {
  Rect(Rect),
  EvenOddPath(Arc<[PathCommand]>),
}

impl From<Rect> for GroupClip {
  fn from(rect: Rect) -> Self {
    Self::Rect(rect)
  }
}

/// A sequence of display items composed as one graphics group.
///
/// Keeping the items grouped is significant for DrawingML effects. A mask or
/// blend applied independently to overlapping paths changes their composite
/// result at the overlap, while reflections need one transform shared by the
/// content and its fade mask.
#[derive(Clone, Debug, PartialEq)]
pub struct CompositingGroup<'doc> {
  pub mask: Option<ImageItem<'doc>>,
  /// Parent-coordinate clip applied to the complete group before any group
  /// transform or compositing state.
  pub clip: Option<GroupClip>,
  pub transform: Option<Transform>,
  pub blend_mode: BlendMode,
  pub opacity: f32,
  /// Allow a clipped or uniformly scaled group with identity compositing to
  /// paint directly into its parent content stream. Most groups remain
  /// isolated because that boundary affects extraction, tagging, and paint.
  pub flatten_identity: bool,
  /// Whether nested text belongs to the enclosing text line for PDF baseline
  /// and clipping ownership. Drawing-layer ordering containers set this to
  /// false because their text has already been laid out in its own frame.
  pub inherit_text_line_owner: bool,
  pub items: Vec<DisplayItem<'doc>>,
}

impl<'doc> CompositingGroup<'doc> {
  pub fn masked(mask: ImageItem<'doc>, items: Vec<DisplayItem<'doc>>) -> Self {
    Self {
      mask: Some(mask),
      clip: None,
      transform: None,
      blend_mode: BlendMode::Normal,
      opacity: 1.0,
      flatten_identity: false,
      inherit_text_line_owner: true,
      items,
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BlendMode {
  #[default]
  Normal,
  Multiply,
  Screen,
  Darken,
  Lighten,
  Overlay,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextRun<'doc> {
  pub text: Cow<'doc, str>,
  pub origin: Point,
  /// The formatter has already resolved the origin's Y coordinate to a
  /// baseline, before the run's baseline shift. This survives flattening a
  /// nested story whose table frame is absent from the final page frames.
  pub origin_is_baseline: bool,
  pub line_height: Pt,
  /// Completed ordinary Word line geometry for printer baseline realization.
  pub wordprocessing_line_metrics: Option<WordprocessingLineMetrics>,
  /// Whether this painted run contributes font ascent/descent to its shared
  /// logical line metrics. Word can retain blank/tab portions in fixed output
  /// while excluding their font box from line-height and baseline maxima.
  pub line_metrics_participant: bool,
  /// Optional page-space paint clip. Text remains present in the PDF content
  /// stream and semantic layer while glyph ink outside this rectangle is
  /// suppressed.
  pub paint_clip: Option<Rect>,
  /// Optional page-space ownership bounds used instead of glyph bounds when
  /// deciding whether to emit this run on a physical page. For example, a
  /// spanning spreadsheet merge retains its complete text on each owned page.
  /// This does not change the text geometry or its paint clip.
  pub page_culling_bounds: Option<Rect>,
  pub style: TextStyle<'doc>,
  pub font_id: Option<FontId>,
  pub color: Color,
  pub rotation_center: Option<Point>,
  pub hyperlink_url: Option<Cow<'doc, str>>,
  pub dynamic_field: Option<DynamicField<'doc>>,
  pub form_widget_id: Option<u32>,
  pub paragraph_bidi: bool,
  pub word_spacing_pt: f32,
  pub preserve_text_portion: bool,
  /// Page-space start of a text decoration whose visible glyph advance is
  /// empty, such as an underlined paragraph-terminal tab.
  pub decoration_span_start_x: Option<Pt>,
  pub pdf_text_segmentation: PdfTextSegmentation,
  pub source: Option<DisplaySource<'doc>>,
}

/// Resolved Word line geometry for fixed-output baseline realization.
///
/// The complete line owns paragraph spacing as well as its font box. Keeping
/// these distances until paint preserves printer rounding after pagination,
/// cell alignment and movement of a containing frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WordprocessingLineMetrics {
  /// Distance from this item's X origin to its containing line frame's origin.
  /// Word converts that frame before applying paragraph-local Line Services
  /// offsets. A relative distance survives movement of the containing story.
  pub frame_origin_offset_x_pt: f64,
  pub frame_width_pt: f64,
  /// Paragraph-local alignment is independent of movement of its frame.
  pub alignment: Option<WordprocessingLineAlignment>,
  /// Distance from this text item's logical origin to the complete line bottom.
  pub bottom_offset_pt: f32,
  pub height_pt: f32,
  pub baseline_from_bottom_pt: f32,
  pub spacing_before_pt: f32,
  pub spacing_after_pt: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WordprocessingLineAlignment {
  pub logical_offset_pt: f64,
  pub device_offset_px: i32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PdfTextSegmentation {
  #[default]
  Line,
  WordLine,
  /// Word script boundaries within a single physical font. Controls stay
  /// with Western text unless the line contains a wider script.
  WordScriptRuns {
    separate_controls: bool,
  },
  /// A native Word glyph-output effect segment. Keep its blanks and
  /// decorations in one text operation while retaining Word line metrics.
  WordGlyphRun,
  Portion,
  /// A visible hyphen inserted by Word's automatic hyphenation engine.
  ///
  /// Keep the physical and semantic glyph as a hyphen-minus. PDF text
  /// extractors identify the line-end discretionary use (PDFium reports it as
  /// U+0002), while the same glyph at a page boundary remains a literal `-`.
  AutomaticHyphen,
}

impl PdfTextSegmentation {
  pub fn is_word_line(self) -> bool {
    matches!(
      self,
      Self::WordLine | Self::WordScriptRuns { .. } | Self::WordGlyphRun
    )
  }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlyphRun<'doc> {
  pub shaped: ShapedRun<'doc, 'doc>,
  pub origin: Point,
  pub glyphs: Cow<'doc, [ShapedGlyph]>,
  pub color: Color,
  pub source: Option<DisplaySource<'doc>>,
}

/// Host-specific fixed-output treatment for a metafile image.
///
/// The profile identifies an Office feature boundary, not a source filename.
/// It lets PDF export retain device-rectangle semantics that are not encoded
/// in the EMF/WMF bytes themselves.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MetafileFixedOutputProfile {
  #[default]
  Default,
  /// PowerPoint embedded-object replacement picture.
  PowerPointOlePreview,
  /// PowerPoint embedded-object replacement loaded from `p:pic`.
  PowerPointDrawingMlOlePreview,
  /// A PowerPoint picture carrying a classic WMF.
  PowerPointWmfPicture,
  /// Excel VML `ObjectType="Pict"` replacement graphics, including OLE icons.
  ExcelVmlPicture,
  /// The VML snapshot of an Excel worksheet control.
  ExcelVmlControl,
  /// The stored VML preview of an Excel worksheet OLE object.
  ExcelVmlOlePreview,
  /// An Excel DrawingML picture or picture fill with classic EMF layers.
  ExcelDrawingMlEmfPicture,
  /// A worksheet picture with classic WMF paths and logical pens.
  ExcelWmfPicture,
  /// Word inline VML pictures, including embedded-object replacement graphics.
  WordInlineVmlPicture,
  /// A Word binary inline bitmap with a native PICF character baseline.
  WordInlinePicfBitmap,
  /// A PICF bitmap whose origin was already centered on a document-grid line.
  WordGridPicfBitmap,
  /// Word floating VML pictures, including embedded-object replacement graphics.
  WordFloatingVmlPicture,
  /// Word EMF pictures whose classic text is independent of later graphics.
  /// DrawingML and VML share this affine font transform in fixed output;
  /// the variant retains its original VML name for API compatibility.
  WordVmlEmfPicture,
  /// A VML inline OLE preview whose picture frame is realized on the Word printer.
  WordInlineWmfObject,
  /// Inline OLE with a static EMF presentation on the GDI+ image frame.
  WordInlineEmfObject,
  /// The same independent EMF layers in a floating VML host, retaining its
  /// printer-device paint origin separately from the authored layout frame.
  WordFloatingVmlEmfPicture,
  /// Legacy Excel.Sheet.8 fallback when a usable print presentation is absent.
  /// The retained fallback uses the workbook's default FONT height in twips;
  /// an available print presentation owns its LOGFONT and character advances.
  LegacyExcelContentPreview { font_size_twips: u16 },
}

impl MetafileFixedOutputProfile {
  pub const fn is_powerpoint_picture(self) -> bool {
    matches!(
      self,
      Self::PowerPointOlePreview | Self::PowerPointDrawingMlOlePreview | Self::PowerPointWmfPicture
    )
  }

  pub const fn is_excel_vml_picture(self) -> bool {
    matches!(
      self,
      Self::ExcelVmlPicture | Self::ExcelVmlControl | Self::ExcelVmlOlePreview
    )
  }

  /// Whether classic EMF layers share Word's recording-device text transform.
  pub const fn is_word_emf_picture(self) -> bool {
    matches!(
      self,
      Self::WordVmlEmfPicture
        | Self::WordInlineWmfObject
        | Self::WordInlineEmfObject
        | Self::WordFloatingVmlEmfPicture
    )
  }
}

/// Compression metadata of an Office blip, or its absence on another producer.
///
/// The value describes the stored source and remains separate from the PDF
/// export quality selected by the host application.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum BlipCompressionState {
  /// The producer supplies no blip metadata, for example a legacy VML picture.
  #[default]
  NotApplicable,
  /// The blip has no authored compression attribute. This also covers
  /// original GIFs recovered from an OfficeArt PNG preview.
  Unspecified,
  Email,
  Screen,
  Print,
  HighQualityPrint,
  None,
}

/// Layout-generated PNG carrying Office's color and alpha planes for a black PDF matte.
/// Stock icons retain their original RGB samples at fully transparent pixels.
pub const OFFICE_BLACK_MATTED_PNG_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.office-black-matted+png";

/// Office's fixed-output missing-picture icon. Screen and Print use the
/// same physical frame and different RGB sample planes.
#[doc(hidden)]
pub fn office_missing_picture_icon_samples(screen: bool) -> (u32, u32, &'static [u8]) {
  const PRINT_RGB: [u8; 60] = [
    128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, // row 1
    128, 128, 128, 255, 255, 255, 255, 255, 255, 255, 255, 255, // row 2
    128, 128, 128, 255, 255, 255, 255, 0, 0, 255, 255, 255, // row 3
    128, 128, 128, 255, 204, 204, 255, 255, 255, 255, 255, 255, // row 4
    128, 128, 128, 255, 255, 255, 255, 255, 255, 255, 255, 255, // row 5
  ];
  const SCREEN_RGB: [u8; 12] = [
    128, 128, 128, 128, 128, 128, // row 1
    128, 128, 128, 255, 0, 0, // row 2
  ];
  if screen {
    (2, 2, &SCREEN_RGB)
  } else {
    (4, 5, &PRINT_RGB)
  }
}

/// The final PowerPoint shape-overlay bitmap on its fixed-output sampling grid.
pub const POWERPOINT_SHAPE_OVERLAY_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.powerpoint-shape-overlay+png";

/// A stock Excel conditional-format icon before fixed-output sampling.
pub const EXCEL_CONDITIONAL_ICON_PNG_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.excel-conditional-icon+png";

/// A chart raster whose separate color and coverage planes are kept lossless.
pub const OFFICE_CHART_MARKER_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.office-chart-marker+png";

/// A worksheet sparkline on its final fixed-output sampling grid.
pub const EXCEL_SPARKLINE_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.excel-sparkline+png";

/// A one-bit worksheet control already sampled on its final output grid.
pub const EXCEL_MONOCHROME_CONTROL_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.excel-monochrome-control+png";

/// A sampled worksheet control with separate black-matted RGB and coverage.
pub const EXCEL_MATTED_CONTROL_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.excel-matted-control+png";

/// Excel chart effect with a printer-ready black-matted color plane and separate coverage.
pub const EXCEL_CHART_EFFECT_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.excel-chart-effect+png";

/// Layout-generated PNG carrying a worksheet picture's resolved color effect.
pub const EXCEL_PICTURE_EFFECT_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.excel-picture-effect+png";

/// An Excel metafile effect after printer sampling and black matte association.
pub const EXCEL_METAFILE_EFFECT_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.excel-metafile-effect+png";

/// A metafile already resolved on the worksheet's black-and-white print surface.
pub const EXCEL_METAFILE_GRAYSCALE_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.excel-metafile-grayscale+png";

/// An Excel metafile projected with its 3-D backdrop effects.
pub const EXCEL_METAFILE_SCENE_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.excel-metafile-scene+png";

/// A Word JPEG whose source pixels are cropped before PDF downsampling.
#[doc(hidden)]
pub const WORD_CROPPED_JPEG_CONTENT_TYPE: &str = "application/vnd.ooxmlsdk.word-cropped+jpeg";

/// A PowerPoint JPEG whose source rectangle is realized on the PDF raster grid.
#[doc(hidden)]
pub const POWERPOINT_CROPPED_JPEG_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.powerpoint-cropped+jpeg";

/// A PowerPoint Screen PNG with a source rectangle on the PDF raster grid.
#[doc(hidden)]
pub const POWERPOINT_CROPPED_PNG_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.powerpoint-cropped+png";

#[derive(Clone, Debug, PartialEq)]
pub struct ImageItem<'doc> {
  pub bounds: Rect,
  pub crop: Option<ImageCrop>,
  /// Optional page-space vector path used to clip the image before painting.
  pub clip_path: Vec<PathCommand>,
  pub rotation_degrees: f32,
  pub flip_horizontal: bool,
  pub flip_vertical: bool,
  pub content_type: Cow<'doc, str>,
  pub bytes: Bytes,
  pub blip_compression_state: BlipCompressionState,
  /// Optional caller-specific realization colors for a one-bit WMF DIB
  /// pattern. Ordinary metafiles retain their embedded palettes.
  pub metafile_monochrome_dib_palette_override: Option<[[u8; 3]; 2]>,
  /// Solid fill painted by the host shape behind an EMF/WMF preview.
  pub metafile_background_color: Option<[u8; 3]>,
  /// External physical playback header for a non-placeable WMF preview.
  pub metafile_external_header: Option<crate::render::emf_wmf::WmfExternalHeader>,
  pub metafile_fixed_output_profile: MetafileFixedOutputProfile,
  pub relationship_id: Option<Cow<'doc, str>>,
  pub alt_text: Option<Cow<'doc, str>>,
  pub hyperlink_url: Option<Cow<'doc, str>>,
  /// Whether PDF export should recover semantic text from an EMF/WMF OLE preview.
  pub semantic_metafile_text: bool,
  /// Whether semantic extraction preserves text after destination-reading
  /// raster records. PowerPoint ActiveX thumbnails keep those native WMF text
  /// records, while ordinary Office OLE previews are flattened.
  pub metafile_semantic_text_includes_raster_backdrop: bool,
  /// Host metadata for a VML `o:signatureline` image. Office regenerates the
  /// visible unsigned/signed signature-line graphic from these properties;
  /// the embedded metafile is only a fallback preview.
  pub signature_line: Option<SignatureLineProperties<'doc>>,
  /// Whether a DrawingML metafile preview may use its near-native Header.Frame.
  pub metafile_native_size: bool,
  pub floating: bool,
  pub behind_text: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SignatureLineProperties<'doc> {
  pub state: SignatureLineState,
  pub id: Option<Cow<'doc, str>>,
  pub provider_id: Option<Cow<'doc, str>>,
  pub signing_instructions_set: bool,
  pub allow_comments: bool,
  pub show_sign_date: bool,
  pub suggested_signer: Option<Cow<'doc, str>>,
  pub suggested_signer_title: Option<Cow<'doc, str>>,
  pub suggested_signer_email: Option<Cow<'doc, str>>,
  pub signing_instructions: Option<Cow<'doc, str>>,
  pub additional_xml: Option<Cow<'doc, str>>,
  pub signature_provider_url: Option<Cow<'doc, str>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SignatureLineState {
  #[default]
  Unsigned,
  SignedValid,
  SignedInvalid,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImageCrop {
  pub left: f32,
  pub top: f32,
  pub right: f32,
  pub bottom: f32,
}

impl ImageCrop {
  /// Returns the independently rounded source origin and extent in pixels.
  pub fn source_pixel_rect(self, (width, height): (u32, u32)) -> [u32; 4] {
    use super::drawingml_image_crop::source_interval;

    let (left, width) = source_interval(width, self.left, self.right);
    let (top, height) = source_interval(height, self.top, self.bottom);
    [left, top, width, height]
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PathItem<'doc> {
  pub bounds: Rect,
  pub points: Vec<Point>,
  pub commands: Vec<PathCommand>,
  pub closed: bool,
  pub fill: Fill<'doc>,
  pub stroke: Option<Stroke<'doc>>,
}

/// Fill behavior attached to one DrawingML `a:path`.
///
/// This remains separate from [`Fill`] because the lighten and darken variants
/// modify the owning shape fill rather than naming an independent paint.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DrawingPathFillMode {
  None,
  #[default]
  Normal,
  Lighten,
  LightenLess,
  Darken,
  DarkenLess,
}

impl DrawingPathFillMode {
  /// Applies the per-path DrawingML shade/tint mode to resolved paint.
  ///
  /// `[MS-OI29500]` 20.1.10.37 defines Office's strong variants as a 40%
  /// black/white blend and, importantly, the `Less` variants as exactly
  /// `50/255` rather than `0.2`. Keeping the factors as integer channel units
  /// avoids an unnecessary floating-point compatibility boundary.
  pub fn apply_to_fill<'doc>(self, mut fill: Fill<'doc>) -> Fill<'doc> {
    if self == Self::None {
      return Fill::None;
    }
    if self == Self::Normal {
      return fill;
    }
    match &mut fill {
      Fill::Solid(color) => *color = self.apply_to_color(*color),
      Fill::Gradient(gradient) => {
        for stop in &mut gradient.stops {
          stop.color = self.apply_to_color(stop.color);
        }
      }
      Fill::Pattern(pattern) => {
        pattern.foreground = self.apply_to_color(pattern.foreground);
        pattern.background = self.apply_to_color(pattern.background);
      }
      Fill::None | Fill::Theme(_) | Fill::Image { .. } | Fill::Texture(_) => {}
    }
    fill
  }

  pub fn apply_to_color(self, color: Color) -> Color {
    const CHANNEL_MAX: u16 = u8::MAX as u16;
    const STRONG_BLEND_CHANNELS: u16 = 102;
    const LESS_BLEND_CHANNELS: u16 = 50;
    let (target, target_weight) = match self {
      Self::Lighten => (u8::MAX, STRONG_BLEND_CHANNELS),
      Self::LightenLess => (u8::MAX, LESS_BLEND_CHANNELS),
      Self::Darken => (u8::MIN, STRONG_BLEND_CHANNELS),
      Self::DarkenLess => (u8::MIN, LESS_BLEND_CHANNELS),
      Self::None | Self::Normal => return color,
    };
    let channel = |value: u8| -> u8 {
      let source_weight = CHANNEL_MAX - target_weight;
      ((u16::from(value) * source_weight + u16::from(target) * target_weight) / CHANNEL_MAX) as u8
    };
    Color {
      r: channel(color.r),
      g: channel(color.g),
      b: channel(color.b),
      a: color.a,
    }
  }
}

/// One independently painted path from a DrawingML custom or preset geometry.
///
/// DrawingML geometries may contain several paths with different fill and
/// stroke flags. Keeping those flags beside the commands prevents host
/// renderers from flattening stroke-only and fill-only paths into one shape.
#[derive(Clone, Debug, PartialEq)]
pub struct DrawingPath {
  pub commands: Vec<PathCommand>,
  pub fill_mode: DrawingPathFillMode,
  pub stroke: bool,
  pub extrusion_allowed: bool,
}

impl Default for DrawingPath {
  fn default() -> Self {
    Self {
      commands: Vec::new(),
      fill_mode: DrawingPathFillMode::Normal,
      stroke: true,
      extrusion_allowed: true,
    }
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathCommand {
  MoveTo(Point),
  LineTo(Point),
  CubicTo {
    control1: Point,
    control2: Point,
    end: Point,
  },
  Close,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RectItem<'doc> {
  pub bounds: Rect,
  pub fill: Fill<'doc>,
  pub stroke: Option<Stroke<'doc>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LineItem<'doc> {
  pub start: Point,
  pub end: Point,
  pub stroke: Stroke<'doc>,
  pub kind: LineKind,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LineKind {
  #[default]
  Stroke,
  FilledRect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClipItem {
  pub bounds: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LinkArea<'doc> {
  pub bounds: Rect,
  pub target: Cow<'doc, str>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnnotationHint<'doc> {
  pub bounds: Rect,
  pub kind: Cow<'doc, str>,
  pub text: Option<Cow<'doc, str>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutlineItem<'doc> {
  pub title: Cow<'doc, str>,
  pub page_index: usize,
  pub target: Option<Point>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccessibilityHint<'doc> {
  pub item_index: usize,
  pub role: Cow<'doc, str>,
  pub label: Option<Cow<'doc, str>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayResources<'doc> {
  pub fonts: Vec<FontId>,
  pub images: Vec<Cow<'doc, str>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrameRecord<'doc> {
  pub id: FrameId,
  pub parent: Option<FrameId>,
  pub kind: Cow<'doc, str>,
  pub block_index: Option<usize>,
  pub page_index: usize,
  pub section_index: usize,
  pub section_page_index: usize,
  pub column_index: usize,
  pub item_range: ItemRange,
  pub split_start: FrameCursor,
  pub split_end: FrameCursor,
  pub bounds: Option<Rect>,
  pub print_bounds: Option<Rect>,
  pub lines: Vec<LineBox>,
  pub fragments: Vec<FrameFragment>,
  pub influences: Vec<FrameInfluence>,
  pub invalidation: FrameInvalidation,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct FrameId(pub u32);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisplaySource<'doc> {
  pub engine: LayoutEngineKind,
  pub path: Vec<usize>,
  pub relationship_id: Option<Cow<'doc, str>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UnsupportedLayoutFeature<'doc> {
  pub owner: Cow<'doc, str>,
  pub feature: Cow<'doc, str>,
  pub fallback: UnsupportedFallback,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UnsupportedFallback {
  #[default]
  Omitted,
  Approximated,
  Placeholder,
  PreservedForLater,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PageSetup {
  pub size: Size,
  pub margins: Insets,
  pub mirror_margins: bool,
  pub top_margin_was_negative: bool,
  pub bottom_margin_was_negative: bool,
  pub header_distance: Pt,
  pub footer_distance: Pt,
  pub background: Option<Color>,
  pub borders: CellBorders,
  pub borders_offset_from_text: bool,
  pub line_numbering: Option<LineNumbering>,
  pub doc_grid_line_pitch: Option<Pt>,
  pub page_number_start: Option<i32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CellBorders {
  pub top: Option<BorderStyle>,
  pub right: Option<BorderStyle>,
  pub bottom: Option<BorderStyle>,
  pub left: Option<BorderStyle>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorderStyle {
  pub width: Pt,
  pub spacing: Pt,
  pub color: Color,
  pub compound: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineNumbering {
  pub count_by: i16,
  pub start: i16,
  pub distance: Pt,
  pub restart_each_page: bool,
}

/// WordprocessingML vertical character alignment within a paragraph line.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LineVerticalAlignment {
  #[default]
  Auto,
  Top,
  Center,
  Baseline,
  Bottom,
}

/// Font sizes used to measure logical text cells before output-device font
/// realization. The complex-script override must travel with the primary size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutFontSizes {
  pub primary: Pt,
  pub complex: Option<Pt>,
}

/// Source neighbors of a laid-out text portion. They affect contextual forms
/// but are not part of this portion's glyphs or accessible text.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TextShapingContext {
  pub before: Arc<str>,
  pub after: Arc<str>,
  /// Imported context for a leading mark, rather than every wrapped portion
  /// of the source run. Ordinary line-level joining context is unrestricted.
  pub leading_marks_only: bool,
}

/// A layout-selected Arabic join extension. Source text remains unchanged;
/// repeated font extenders belong to the original cluster for accessibility.
#[derive(Clone, Debug, PartialEq)]
pub struct KashidaExpansion {
  /// UTF-8 offset of the cluster whose preceding join is extended.
  pub byte_index: usize,
  pub advance: Pt,
  /// Chosen at layout size, retained when the output font is quantized.
  pub glyph_count: usize,
}

/// Completed Word Kashida line realization, separate from its ideal fit widths.
#[derive(Clone, Debug, PartialEq)]
pub struct WordprocessingKashida {
  pub font_width_percent: u16,
  /// Modern complex-script line balancing, in the shaped glyph order. Ink
  /// extenders remain separate; spaces already include their final glue.
  pub glyph_advances: Vec<i32>,
  /// UTF-8 space positions and their extra whole 600-DPI pixels. Native Word
  /// spends the remaining glue on logical leading spaces first.
  pub space_expansions: Vec<(usize, i32)>,
  /// A completed foreign LTR tail participates in the justification budget.
  /// Retain it in later alignment instead of aligning its last ink alone.
  pub retain_trailing_blank: bool,
  /// An independent ordinary blank outside a complex-script shaping run.
  /// Its GDI Natural advance precedes LOGFONT width realization.
  pub unshaped_blanks: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum WordprocessingTextLanguage {
  #[default]
  Unknown,
  Other,
  RightToLeftScript,
  SimplifiedChinese,
  TraditionalChinese,
  Japanese,
  Korean,
}

impl WordprocessingTextLanguage {
  pub(crate) fn from_tag(language: &str) -> Self {
    let mut subtags = language.split(['-', '_']);
    let primary = subtags.next().unwrap_or_default();
    if primary.eq_ignore_ascii_case("zh") {
      if subtags.any(|tag| {
        ["Hant", "TW", "HK", "MO"]
          .iter()
          .any(|value| tag.eq_ignore_ascii_case(value))
      }) {
        Self::TraditionalChinese
      } else {
        Self::SimplifiedChinese
      }
    } else if primary.eq_ignore_ascii_case("ja") {
      Self::Japanese
    } else if primary.eq_ignore_ascii_case("ko") {
      Self::Korean
    } else {
      Self::Other
    }
  }
}

/// PowerPoint chooses one logical face for a generated number. Literal
/// shape text selects Latin punctuation separately from adjacent Han.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum PowerPointFontMode {
  #[default]
  Default,
  ShapeText,
  /// A horizontal Western text body uses the font's legacy kerning pairs.
  SimpleShapeText,
  AutomaticNumber,
}

impl PowerPointFontMode {
  pub fn is_shape_text(self) -> bool {
    matches!(self, Self::ShapeText | Self::SimpleShapeText)
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawingmlUnderline {
  pub kind: a::TextUnderlineValues,
  /// Lower edge of the worksheet text box in the run's local coordinates.
  pub clip_bottom_pt: Option<f32>,
}

impl DrawingmlUnderline {
  pub fn is_double(self) -> bool {
    self.kind == a::TextUnderlineValues::Double
  }
}

/// Logical UTF-8 boundary for line-end decorations. The PDF text itself
/// still includes the trailing blanks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextDecorationEnd {
  Underline(usize),
  UnderlineAndStrike(usize),
}

impl TextDecorationEnd {
  pub fn offset(self) -> usize {
    match self {
      Self::Underline(end) | Self::UnderlineAndStrike(end) => end,
    }
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextStyle<'doc> {
  pub embedded_fonts: Option<Arc<crate::fonts::EmbeddedFontSet>>,
  pub font_family: Option<Cow<'doc, str>>,
  /// A small Excel header/footer device font uses a legacy PDF resource name.
  pub legacy_excel_header_font_name: Option<&'static str>,
  /// A BIFF semibold cell embeds bold outlines under the regular face name.
  pub spreadsheet_semibold: bool,
  pub high_ansi_font_family: Option<Cow<'doc, str>>,
  /// Document-scoped substitute preferred before generic system fallbacks.
  pub fallback_font_family: Option<Cow<'doc, str>>,
  pub high_ansi_fallback_font_family: Option<Cow<'doc, str>>,
  pub east_asia_fallback_font_family: Option<Cow<'doc, str>>,
  pub complex_fallback_font_family: Option<Cow<'doc, str>>,
  pub font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  pub high_ansi_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  pub east_asia_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  pub complex_font_family_class: Option<ooxmlsdk_fonts::FontFamilyClass>,
  pub east_asia_font_family: Option<Cow<'doc, str>>,
  pub drawingml_japanese_font_family: Option<Cow<'doc, str>>,
  pub complex_font_family: Option<Cow<'doc, str>>,
  pub symbol_font_family: Option<Cow<'doc, str>>,
  /// The owning OOXML construct explicitly transports one legacy symbol
  /// character rather than applying a symbol face as an ordinary fallback.
  pub explicit_symbol_character: bool,
  /// A generated presentation marker, separate from the paragraph text.
  pub drawingml_character_bullet: bool,
  /// Effective WordprocessingML `w:rFonts/@w:hint` for ambiguous font slots.
  pub wordprocessingml_font_hint: Option<ooxmlsdk_fonts::WordprocessingFontTypeHint>,
  pub wordprocessingml_resolved_font_slot: Option<ooxmlsdk_fonts::WordprocessingFontSlot>,
  pub wordprocessingml_east_asia_language_is_chinese: bool,
  /// Hebrew bidi language retains the family's real italic face in RTL runs.
  pub wordprocessingml_bidi_language_is_hebrew: bool,
  /// Imported complex-script language, retained through shaping and PDF paint.
  pub wordprocessingml_bidi_language: Option<Arc<str>>,
  pub font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  pub high_ansi_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  pub wordprocessingml_east_asia_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  pub complex_font_charset: Option<ooxmlsdk_fonts::FontCharset>,
  pub font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  pub high_ansi_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  pub east_asia_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  pub complex_font_pitch: Option<ooxmlsdk_fonts::FontPitch>,
  pub font_size: Pt,
  pub complex_font_size: Option<Pt>,
  /// Preserve logical measurement when output font sizes are quantized.
  /// Glyph paint continues to use `font_size` / `complex_font_size`.
  pub layout_font_sizes: Option<LayoutFontSizes>,
  pub complex_script: Option<bool>,
  pub right_to_left: Option<bool>,
  /// Resolved Unicode bidi level for a directionally uniform text portion.
  /// Unlike `right_to_left`, this affects shaping only and does not select
  /// WordprocessingML complex-script formatting.
  pub resolved_bidi_level: Option<u8>,
  /// Preserve nominal LTR glyphs in an implicit Word Latin shaping portion.
  pub wordprocessing_simple_latin_glyphs: Option<bool>,
  /// Preserve nominal metrics of a Word literal nonprinting control portion.
  pub wordprocessing_nominal_control_metrics: bool,
  pub complex_bold: Option<bool>,
  pub complex_italic: Option<bool>,
  pub kerning_minimum_size: Option<Pt>,
  /// OpenType ligature categories selected by WordprocessingML. `None`
  /// preserves the shaping engine defaults for non-Word document models.
  pub ligatures: Option<OpenTypeLigatures>,
  /// Word 2010 OpenType controls that inherit independently as run
  /// properties. Nested options distinguish an absent property from an
  /// explicit `default`, `false`, or empty stylistic-set override.
  pub open_type_features: OpenTypeFeatureSettings,
  pub horizontal_scale: Option<f32>,
  /// Authored Word font width percentage; geometric stretching stays separate.
  pub wordprocessing_font_width_percent: Option<u16>,
  /// Word97 font measurement profile retained through layout and painting.
  pub wordprocessing_legacy_font_measurement: Option<bool>,
  /// Native source advance and chunk direction for generated Word leaders.
  pub wordprocessing_tab_leader: Option<super::wordprocessing_device::TabLeader>,
  /// Explicit distances in points between consecutive input-character
  /// origins for semantic GDI replacement text.
  pub semantic_character_advances_pt: Option<Arc<[f32]>>,
  /// Office GDI text arrays own integer font widths and PDF text adjustments.
  pub office_text_array: bool,
  /// Map this portion's baseline through the same PowerPoint device as its line's text arrays.
  pub powerpoint_device_baseline: bool,
  pub word_chart_text: bool,
  pub shaping_context: Option<Arc<TextShapingContext>>,
  pub kashida_expansions: Option<Arc<[KashidaExpansion]>>,
  pub wordprocessing_kashida: Option<Arc<WordprocessingKashida>>,
  pub character_spacing: Pt,
  pub baseline_shift: Pt,
  /// Original font size used by an automatic WordprocessingML
  /// superscript/subscript line box while the painted glyph stays reduced.
  pub automatic_escapement_font_size: Option<Pt>,
  /// Complex-script counterpart of `automatic_escapement_font_size`.
  pub automatic_escapement_complex_font_size: Option<Pt>,
  /// The paragraph line box already owns the automatic script displacement.
  pub automatic_escapement_baseline_normalized: bool,
  pub line_vertical_alignment: LineVerticalAlignment,
  /// Retain searchable/taggable text without painting visible glyphs.
  pub semantic_only: bool,
  /// Visible glyphs excluded from the tagged PDF's logical text structure.
  /// Legacy Word shadow/relief layers retain real text operators in fixed
  /// output; vectorizing them changes font realization and extraction.
  pub pdf_painted_artifact: bool,
  /// Use the OS/2 Windows/GDI alignment-box ascent for the baseline. Office
  /// fixed output selects this for WordprocessingML and DrawingML text unless
  /// the face opts into typographic metrics.
  pub use_windows_font_metrics: bool,
  /// Select Common characters using the WordprocessingML rFonts slot table.
  pub wordprocessingml_font_slots: bool,
  /// Alphabetic RTL numbering retains script-specific fonts and sizes while
  /// sharing the complex-script weight with its Latin suffix.
  pub wordprocessingml_complex_numbering: bool,
  /// OOXML `w:noBreakHyphen`: retain U+2011 for line breaking, but use
  /// the U+002D font slot and glyph. Literal U+2011 text remains distinct.
  pub wordprocessingml_no_break_hyphen: bool,
  /// Paint the font's nominal U+00AD glyph from a literal Word text portion.
  /// This does not enable unused w:softHyphen operators or other ignorables.
  pub wordprocessingml_literal_soft_hyphen: bool,
  /// Effective editing-session identities for Word variable-font bitmap
  /// portions. Equal identities may coalesce; distinct owners must survive
  /// lowering to the fixed-format writer.
  pub wordprocessingml_bitmap_revisions: Option<Arc<[Option<u32>; 3]>>,
  pub powerpoint_font_mode: PowerPointFontMode,
  pub powerpoint_arabic_digits: bool,
  /// Use Excel's Chinese printer glyph links for kana.
  pub spreadsheet_kana_glyph_fallback: bool,
  /// Resolve the chart's East Asian slot by glyph coverage.
  pub spreadsheet_chart_east_asia_glyph_fallback: bool,
  pub spreadsheet_emoji_selector_glyphs: bool,
  /// Print a worksheet cell's U+00AD with its nominal glyph and advance.
  pub spreadsheet_literal_soft_hyphen: bool,
  /// Link missing Han glyphs from Latin faces through SimSun.
  pub simsun_han_glyph_fallback: bool,
  /// Word's missing-Han fallback, independently of the shared font-slot table.
  pub wordprocessingml_han_fallback: bool,
  /// Word's geometric-symbol glyph fallback, separate from font-slot choice.
  pub wordprocessingml_symbol_fallback: bool,
  /// Enable CJK-capable font line metrics for WordprocessingML documents
  /// carrying the `w:noLeading` compatibility setting.
  pub wordprocessingml_cjk_line_metrics: bool,
  /// Resolved Word annotation ownership, independent of the body font.
  pub wordprocessing_emphasis: Option<super::WordprocessingEmphasis>,
  /// Omit extra font leading for legacy Word `w:noLeading`, independently
  /// of CJK font-side leading or an authored paragraph line-spacing value.
  pub wordprocessingml_no_leading: bool,
  /// Use WordPerfect single spacing (one em plus two points).
  pub wordprocessingml_static_leading: bool,
  /// Enable Word's document-level East Asian punctuation compression.
  pub cjk_punctuation_compression_ratio: f32,
  /// Full-width bracket capacity, including Western East Asian proofing.
  pub cjk_bracket_compression_ratio: f32,
  /// East Asian proofing language for horizontal punctuation bearings.
  pub wordprocessingml_punctuation_language: WordprocessingTextLanguage,
  /// Horizontal full-cell curly-quotation capacity after Word language resolution.
  pub cjk_quotation_compression_ratio: f32,
  /// Completed-line terminal byte index and independent compression ratio.
  /// Its glyph origin is preserved independently of internal punctuation.
  pub wordprocessing_terminal_punctuation: Option<(usize, f32)>,
  /// Natural kerning at the next source run, attached to its preceding punctuation cell.
  pub wordprocessing_paired_punctuation_em: f32,
  pub wordprocessing_justification_expansion_pt: Option<Arc<[f32]>>,
  /// Preserve legacy Word 95 punctuation spacing classes.
  pub wordprocessingml_legacy_punctuation_spacing: bool,
  /// Apply Word prose punctuation spacing independently of font-slot selection.
  pub wordprocessingml_punctuation_spacing: bool,
  /// Natural bracket-pair spacing after language and kerning resolution.
  pub wordprocessingml_bracket_spacing: bool,
  /// Retain Word vertical quotation cells through measurement and PDF paint.
  pub wordprocessingml_vertical_punctuation: bool,
  /// Printer advance from the first upright glyph in this vertical font run.
  pub wordprocessing_upright_run_offset_pt: f32,
  /// Balance qualifying ordinary spaces using the logical reference font for
  /// the WordprocessingML compatibility setting of the same name.
  pub wordprocessingml_balance_single_byte_double_byte_width: bool,
  /// This whitespace-only portion owns a source-qualified balanced blank.
  /// Trial shaping boundaries never infer this qualification.
  pub wordprocessingml_balanced_space_portion: bool,
  /// For a Western reference face, balance spaces using the painted run's average width.
  pub wordprocessingml_balance_with_run_average: bool,
  /// Resolved reference face for Word's balanced-space metrics. It does not
  /// replace any of the painted text's font slots.
  pub wordprocessingml_balance_reference_font_family: Option<Arc<str>>,
  /// Paint glyph outlines instead of searchable PDF text. Office uses this
  /// for DrawingML text transforms that its fixed-format writer vectorizes.
  pub pdf_glyph_outlines: bool,
  pub pdf_glyph_outline_options: Option<Arc<PdfGlyphOutlineOptions>>,
  pub bold: bool,
  pub italic: bool,
  pub underline: bool,
  pub strikethrough: bool,
  pub uppercase: bool,
  pub small_caps: bool,
  /// Realized em for the synthesized lowercase portion of a small-cap run.
  pub small_caps_size: Option<Pt>,
  pub hidden: bool,
  pub rotation_degrees: f32,
  pub color: Color,
  pub outline_color: Option<Color>,
  pub outline_width: Pt,
  pub highlight: Option<Color>,
  /// Available highlight width from this Word run's aligned origin to the
  /// right edge of its physical line. Text and decorations retain their spans.
  pub wordprocessing_highlight_limit_pt: Option<f32>,
  /// Thickness of the Word character frame, including spacing and shadow,
  /// removed from each vertical end of the shared line's shading.
  pub wordprocessing_highlight_inset_pt: f32,
  pub decoration_end: Option<TextDecorationEnd>,
  pub underline_color: Option<Color>,
  pub drawingml_underline: Option<DrawingmlUnderline>,
}

impl TextStyle<'_> {
  /// Unicode bidi level resolved by the owning paragraph layout, when this
  /// text portion contains only one shaping direction.
  pub fn resolved_bidi_level(&self) -> Option<u8> {
    self.resolved_bidi_level
  }
}

/// Logical width used to resolve a glyph paint whose source did not provide
/// an authored definition rectangle.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PdfGlyphDefinitionWidthBasis {
  /// Preserve the generic DrawingML fallback used by vectorized shape text.
  #[default]
  AtLeastFontSize,
  /// Use the shaped, page-visible text advance without a one-em floor.
  TextAdvance,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PdfGlyphOutlineOptions {
  pub semantic_text_overlay: bool,
  /// Legacy VML textpath geometry retains the logical em while fitting the
  /// parent shape. Printer font-size rounding belongs to ordinary text.
  pub vml_fitted_text: bool,
  /// The outline came from WordprocessingML `w:outline` or `w14:textOutline`. Word's PDF
  /// writer uses a different contour start and round `sysDot` dash from the
  /// PowerPoint/Excel DrawingML text path.
  pub wordprocessing_outline: bool,
  /// A legacy canvas glyph-path source uses GDI's synthesized TrueType
  /// contour, independently of ordinary text and DirectWrite simulation.
  pub gdi_synthetic_bold: bool,
  /// An unscaled WordArt text gradient uses the combined warped glyph bounds
  /// as its definition rectangle in Word's fixed-format output.
  pub wordprocessing_unscaled_linear_fill: bool,
  pub definition_width_basis: PdfGlyphDefinitionWidthBasis,
  /// Extra logical advance appended to an unresolved glyph-paint definition
  /// rectangle without moving or reshaping the visible glyphs. Word uses
  /// this for the terminal paragraph-mark cell when it shares the trailing
  /// run's text fill, font slot, and font size.
  pub definition_trailing_advance: Pt,
  /// Vector paint for outlined DrawingML text. WordArt text fills live on the
  /// WordprocessingML run rather than the owning shape, so retaining the
  /// resolved fill here lets the PDF backend clip the authored gradient or
  /// pattern to the warped glyph outlines.
  pub fill: Option<Fill<'static>>,
  /// Image placements for an image-filled WordArt brush. The PDF writer clips
  /// these page-space tiles to the warped glyph outlines.
  pub image_fill: Option<Arc<Vec<ImageItem<'static>>>>,
  /// The Word 2010 text fill carries a nonzero authored `w14:alpha`
  /// transparency transform.
  ///
  /// This source state is independent from resolved 8-bit opacity. Word's
  /// static-3-D material path changes texture routes for any positive authored
  /// value, including values which still quantize to an opaque texel.
  pub fill_has_authored_transparency: bool,
  /// Vector paint for a DrawingML character outline. This stays independent
  /// from `fill`: w14:textOutline and a:rPr/a:ln may use a gradient while the
  /// glyph interior uses a solid color (or the reverse).
  pub outline_fill: Option<Fill<'static>>,
  /// Complete DrawingML character-outline style. Keeping the authored stroke
  /// beside the glyph paint preserves preset/custom dashes, cap, join, and
  /// miter semantics when text is vectorized or rasterized for WordArt.
  pub outline_stroke: Option<Stroke<'static>>,
  /// The Word 2010 outline color carries a nonzero authored `w14:alpha`
  /// transparency transform.
  ///
  /// Keep this source state independently of the resolved 8-bit alpha. Word's
  /// static-3-D text material path distinguishes an omitted/zero transform
  /// from any positive value, including values which still quantize to 255.
  pub outline_has_authored_transparency: bool,
  /// Page-space transform applied only to visible vector glyphs.
  pub transform: Option<crate::common::Transform>,
  /// Non-affine DrawingML WordArt mapping applied after shaping. A one-path
  /// preset follows a centerline; a multi-path preset interpolates piecewise
  /// across every authored warp boundary.
  pub text_warp: Option<Arc<TextWarp>>,
  /// Page-space copy of a VML textpath glyph silhouette painted before its
  /// foreground fill and outline.
  pub vml_text_shadow: Option<VmlTextShadow>,
  /// The second copy of a VML double or embossed textpath shadow. It paints
  /// before the primary copy. Keep the uncommon layer out of the inline
  /// options storage; ordinary and single-shadow runs allocate nothing here.
  pub vml_text_shadow_secondary: Option<Box<VmlTextShadow>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VmlTextShadow {
  pub transform: crate::common::Transform,
  /// Perspective coefficients after converting inverse EMUs to inverse pt.
  pub perspective_per_pt: [f32; 2],
  pub origin: Point,
  pub color: Color,
}

impl VmlTextShadow {
  /// Apply the VML shadow homography around its authored origin. A projective
  /// image of a cubic is rational, so flatten its source to 0.02 pt before
  /// projecting; affine shadows retain their exact cubic outlines.
  pub fn project_path(self, path: &BezPath) -> Option<BezPath> {
    let transform = Affine::new([
      f64::from(self.transform.m11),
      f64::from(self.transform.m12),
      f64::from(self.transform.m21),
      f64::from(self.transform.m22),
      f64::from(self.transform.dx.0),
      f64::from(self.transform.dy.0),
    ]);
    if self.perspective_per_pt == [0.0, 0.0] {
      return Some(transform * path.clone());
    }
    let origin = KurboPoint::new(f64::from(self.origin.x.0), f64::from(self.origin.y.0));
    let anchor = transform * origin;
    let [px, py] = self.perspective_per_pt.map(f64::from);
    let project = |point: KurboPoint| {
      let x = point.x - origin.x;
      let y = point.y - origin.y;
      let denominator = 1.0 + px * x + py * y;
      if !denominator.is_finite() || denominator <= 1e-6 {
        return None;
      }
      let mapped = KurboPoint::new(
        anchor.x
          + (f64::from(self.transform.m11) * x + f64::from(self.transform.m21) * y) / denominator,
        anchor.y
          + (f64::from(self.transform.m12) * x + f64::from(self.transform.m22) * y) / denominator,
      );
      (mapped.x.is_finite() && mapped.y.is_finite()).then_some(mapped)
    };
    let mut projected = BezPath::new();
    let mut valid = true;
    flatten(path.iter(), 0.02, |element| {
      if !valid {
        return;
      }
      match element {
        PathEl::MoveTo(point) => {
          if let Some(point) = project(point) {
            projected.move_to(point);
          } else {
            valid = false;
          }
        }
        PathEl::LineTo(point) => {
          if let Some(point) = project(point) {
            projected.line_to(point);
          } else {
            valid = false;
          }
        }
        PathEl::ClosePath => projected.close_path(),
        PathEl::QuadTo(..) | PathEl::CurveTo(..) => valid = false,
      }
    });
    valid.then_some(projected)
  }
}

impl PdfGlyphOutlineOptions {
  pub fn vml_text_shadows(&self) -> impl Iterator<Item = VmlTextShadow> + '_ {
    self
      .vml_text_shadow_secondary
      .as_deref()
      .copied()
      .into_iter()
      .chain(self.vml_text_shadow)
  }

  pub fn unresolved_definition_width(&self, text_advance: Pt, font_size: Pt) -> Pt {
    let base = match self.definition_width_basis {
      PdfGlyphDefinitionWidthBasis::AtLeastFontSize => text_advance.0.max(font_size.0),
      PdfGlyphDefinitionWidthBasis::TextAdvance => text_advance.0,
    };
    Pt(base + self.definition_trailing_advance.0)
  }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextWarp {
  pub source_bounds: Rect,
  /// Host-provided paint coordinate space. This is independent of the
  /// destination warp rectangle because Word, PowerPoint, and Excel can bind
  /// WordArt gradient or pattern coordinates to different shape/text frames.
  pub paint_bounds: Rect,
  pub boundaries: Vec<Vec<PathCommand>>,
  /// The paired envelope realizes cubic contours and preserves the
  /// interpolated boundary tangent when transporting their controls.
  pub word_envelope: bool,
  /// Device-space distance samples for the upper and lower PowerPoint
  /// curves. Page-space rounding can change which terminal sample fits.
  pub envelope_samples: Option<[Arc<super::text_warp_projection::EnvelopeSamples>; 2]>,
  /// A single DrawingML path carries complete, rigid glyphs. Its uniform
  /// fit is independent of the two-boundary contour-deformation contract.
  pub follow_path: Option<TextFollowPath>,
  /// Legacy VML fitpath places rigid glyphs on a centerline or deforms
  /// their contours between two independently sampled authored paths.
  pub vml_fit_path: Option<VmlFitPath>,
  /// Legacy VML `trim` fits one text line's visible ink into one authored
  /// boundary pair, leaving interline gaps to the preset geometry itself.
  pub vml_trim_band: Option<VmlTrimBand>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextFollowPath {
  pub scale: f64,
  pub(crate) sampler: Arc<super::text_warp_projection::TextFollowPathSampler>,
  pub(crate) translation: Point,
  pub(crate) source_reference_y_pt: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VmlFitPath {
  pub start_x: Pt,
  pub advance_width: Pt,
  pub authored_path: Option<super::text_warp_projection::VmlPathProjection>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VmlTrimBand {
  pub source_top: Pt,
  pub source_bottom: Pt,
  pub upper_boundary: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OpenTypeLigatures {
  pub standard: bool,
  pub contextual: bool,
  pub historical: bool,
  pub discretionary: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OpenTypeNumberForm {
  #[default]
  Default,
  Lining,
  OldStyle,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OpenTypeNumberSpacing {
  #[default]
  Default,
  Proportional,
  Tabular,
}

/// Enabled OpenType stylistic sets (`ss01` through `ss20`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OpenTypeStylisticSets(u32);

impl OpenTypeStylisticSets {
  pub fn enable(&mut self, id: u32) {
    if (1..=20).contains(&id) {
      self.0 |= 1 << (id - 1);
    }
  }

  pub fn contains(self, id: u8) -> bool {
    (1..=20).contains(&id) && self.0 & (1 << (id - 1)) != 0
  }

  pub fn enabled_ids(self) -> impl Iterator<Item = u8> {
    (1_u8..=20).filter(move |&id| self.contains(id))
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OpenTypeFeatureSettings {
  pub number_form: Option<OpenTypeNumberForm>,
  pub number_spacing: Option<OpenTypeNumberSpacing>,
  pub contextual_alternates: Option<bool>,
  pub stylistic_sets: Option<OpenTypeStylisticSets>,
  /// Font-owned glyph substitution used while lowering mixed-orientation
  /// vertical text. This is an implementation transport rather than an
  /// authored DrawingML switch: UAX #50 decides which grapheme needs a
  /// vertical form, then the selected OpenType feature must survive into the
  /// PDF shaper for that individual grapheme.
  pub(crate) vertical_feature: Option<OpenTypeVerticalFeature>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OpenTypeVerticalFeature {
  VerticalAlternates,
  VerticalAlternatesAndRotation,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DynamicField<'doc> {
  Page {
    number_format: FieldNumberFormat,
  },
  NumPages {
    number_format: FieldNumberFormat,
  },
  Section {
    number_format: FieldNumberFormat,
  },
  SectionPages {
    number_format: FieldNumberFormat,
  },
  Sequence {
    identifier: Cow<'doc, str>,
    bookmark_name: Option<Cow<'doc, str>>,
    number_format: FieldNumberFormat,
  },
  PageRef {
    bookmark_name: Cow<'doc, str>,
  },
  StyleRef {
    style_name: Cow<'doc, str>,
    from_bottom: bool,
  },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FieldNumberFormat {
  #[default]
  Decimal,
  LowerRoman,
  UpperRoman,
  LowerLetter,
  UpperLetter,
  WordprocessingMl(w::NumberFormatValues),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FormWidget<'doc> {
  pub id: u32,
  pub kind: FormWidgetKind,
  pub entries: Vec<Cow<'doc, str>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FormWidgetKind {
  Text,
  DropDownList,
  ComboBox,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutlineEntry<'doc> {
  pub level: u8,
  pub text: Cow<'doc, str>,
  pub page_index: usize,
  pub target: Point,
  pub merged_hidden_separator: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameKind {
  #[default]
  Paragraph,
  Table,
  Notes,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FollowReason {
  KeepTogether,
  Overflow,
  ExplicitBreak,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrameFollow {
  pub kind: FrameKind,
  pub reason: FollowReason,
  pub block_index: Option<usize>,
  pub from_page_index: usize,
  pub to_page_index: usize,
  pub from_section_page_index: usize,
  pub to_section_page_index: usize,
  pub from_column_index: usize,
  pub to_column_index: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameCursor {
  pub block_index: Option<usize>,
  pub kind: FrameCursorKind,
  pub inline_index: usize,
  pub text_offset: usize,
  pub row_index: usize,
  pub cell_index: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameCursorKind {
  #[default]
  BlockStart,
  Inline,
  TableRow,
  TableCell,
  BlockEnd,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ItemRange {
  pub start: usize,
  pub end: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineBox {
  pub bounds: Rect,
  pub item_range: ItemRange,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameFragmentKind {
  ParagraphLine,
  TableRow,
  TableCell,
  NoteLine,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FragmentSplitKind {
  Complete,
  Master,
  Follow,
  RepeatedHeader,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrameFragment {
  pub kind: FrameFragmentKind,
  pub split: FragmentSplitKind,
  pub index: usize,
  pub row_index: usize,
  pub cell_index: Option<usize>,
  pub item_range: ItemRange,
  pub bounds: Option<Rect>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameInfluenceKind {
  FootnoteReservation,
  FlyWrap,
  TableSplit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrameInfluence {
  pub kind: FrameInfluenceKind,
  pub count: usize,
  pub block_index: Option<usize>,
  pub item_range: ItemRange,
  pub bounds: Option<Rect>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameInvalidation {
  #[default]
  Clean,
  PageItemsDecorated,
  NeedsReflow,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReflowDiagnostics<'doc> {
  pub page_replays: Vec<PageReplay<'doc>>,
  pub page_replay_applications: Vec<PageReplayApplication>,
  pub backward_moves: Vec<BackwardMove>,
  pub layout_reruns: Vec<LayoutRerun>,
  pub page_invalidations: Vec<PageInvalidation>,
  pub reflow_executions: Vec<ReflowExecution>,
  pub reflow_requests: Vec<ReflowRequest>,
  pub restart_plan: Option<RestartPlan>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PageReplay<'doc> {
  pub page_index: usize,
  pub section_page_index: usize,
  pub column_index: usize,
  pub scope: ReflowScope,
  pub item_range: ItemRange,
  pub replacement_items: Vec<DisplayItem<'doc>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PageReplayApplication {
  pub page_index: usize,
  pub section_page_index: usize,
  pub column_index: usize,
  pub scope: ReflowScope,
  pub item_range: ItemRange,
  pub replacement_count: usize,
  pub applied: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackwardMove {
  pub frame_index: usize,
  pub replay_start_frame_index: usize,
  pub from_page_index: usize,
  pub to_page_index: usize,
  pub from_section_page_index: usize,
  pub to_section_page_index: usize,
  pub scope: ReflowScope,
  pub reason: ReflowReason,
  pub suppressed: bool,
  pub replayed_frames: usize,
  pub replayed_items: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutRerun {
  pub checkpoint_index: usize,
  pub section_index: usize,
  pub block_index: usize,
  pub page_index: usize,
  pub frame_index: usize,
  pub reason: ReflowReason,
  pub scope: ReflowScope,
  pub replaced_pages: usize,
  pub produced_pages: usize,
  pub produced_frames: usize,
  pub constraints: Vec<LayoutRerunConstraint>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutRerunConstraint {
  pub kind: FrameInfluenceKind,
  pub scope: ReflowScope,
  pub bounds: Option<Rect>,
  pub content_left: Pt,
  pub content_width: Pt,
  pub content_bottom: Pt,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PageInvalidation {
  pub page_index: usize,
  pub section_page_index: usize,
  pub first_frame_index: usize,
  pub reason: ReflowReason,
  pub scope: ReflowScope,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReflowExecution {
  pub first_page_index: usize,
  pub request_count: usize,
  pub action: ReflowAction,
  pub scope: ReflowScope,
  pub suppressed_moves: usize,
  pub backward_moves: usize,
  pub page_replacements: usize,
  pub replayed_frames: usize,
  pub replayed_items: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReflowRequest {
  pub frame_index: usize,
  pub kind: FrameKind,
  pub reason: ReflowReason,
  pub scope: ReflowScope,
  pub restart: FrameCursor,
  pub page_index: usize,
  pub section_page_index: usize,
  pub column_index: usize,
  pub influence_count: usize,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Ord, PartialOrd)]
pub enum ReflowScope {
  Frame,
  Column,
  Page,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReflowReason {
  DecorationChangedItems,
  InsertionInfluenceChanged,
  InvalidBounds,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReflowAction {
  StabilizedRetainedDecorationItems,
  StabilizedInsertionInfluences,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestartPlan {
  pub page_index: usize,
  pub frame_index: usize,
  pub block_index: Option<usize>,
  pub cursor: FrameCursor,
  pub reason: ReflowReason,
  pub scope: ReflowScope,
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn drawing_path_less_fill_modes_use_office_50_over_255_factor() {
    let source = Color {
      r: 100,
      g: 150,
      b: 200,
      a: 77,
    };
    assert_eq!(
      DrawingPathFillMode::DarkenLess.apply_to_color(source),
      Color {
        r: 80,
        g: 120,
        b: 160,
        a: 77,
      }
    );
    assert_eq!(
      DrawingPathFillMode::LightenLess.apply_to_color(source),
      Color {
        r: 130,
        g: 170,
        b: 210,
        a: 77,
      }
    );
  }

  #[test]
  fn unresolved_glyph_definition_width_keeps_word_and_drawingml_bases_distinct() {
    let text_advance = Pt(22.992_188);
    let font_size = Pt(48.0);
    let trailing_advance = Pt(9.0);

    let drawingml = PdfGlyphOutlineOptions {
      definition_trailing_advance: trailing_advance,
      ..Default::default()
    };
    assert_eq!(
      drawingml.unresolved_definition_width(text_advance, font_size),
      Pt(57.0)
    );

    let word = PdfGlyphOutlineOptions {
      definition_width_basis: PdfGlyphDefinitionWidthBasis::TextAdvance,
      definition_trailing_advance: trailing_advance,
      ..Default::default()
    };
    assert_eq!(
      word.unresolved_definition_width(text_advance, font_size),
      Pt(31.992_188)
    );
  }
}
