mod cmyk;
mod office_deflate_size;
mod word_print_codec;

use std::hash::{Hash, Hasher};
use std::io::{Cursor, Write};
use std::sync::{Arc, OnceLock};

use flate2::{Compression, write::ZlibEncoder};
use image::codecs::png::PngEncoder;
use image::metadata::Orientation;
use image::{
  ColorType, DynamicImage, GenericImageView, ImageDecoder, ImageEncoder,
  ImageFormat as RasterImageFormat, ImageReader, Rgba, RgbaImage, imageops::FilterType,
};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use zune_jpeg::{JpegDecoder, zune_core::colorspace::ColorSpace};

use crate::error::{PdfError, Result};
use crate::options::{PdfDocumentKind, PdfImageOptimizationPolicy, PdfOptimizeFor, PdfOptions};
use ooxmlsdk_layout::{
  common::{
    BlipCompressionState, EXCEL_CHART_EFFECT_BITMAP_CONTENT_TYPE,
    EXCEL_CONDITIONAL_ICON_PNG_CONTENT_TYPE, EXCEL_MATTED_CONTROL_CONTENT_TYPE,
    EXCEL_METAFILE_EFFECT_BITMAP_CONTENT_TYPE, EXCEL_METAFILE_GRAYSCALE_BITMAP_CONTENT_TYPE,
    EXCEL_METAFILE_SCENE_BITMAP_CONTENT_TYPE, EXCEL_MONOCHROME_CONTROL_CONTENT_TYPE,
    EXCEL_PICTURE_EFFECT_BITMAP_CONTENT_TYPE, EXCEL_SPARKLINE_BITMAP_CONTENT_TYPE, ImageCrop,
    OFFICE_BLACK_MATTED_PNG_CONTENT_TYPE, OFFICE_CHART_MARKER_BITMAP_CONTENT_TYPE,
    POWERPOINT_SHAPE_OVERLAY_BITMAP_CONTENT_TYPE, TextureFill,
  },
  render::{emf_wmf, png::chunk_data as png_chunk_data},
};

const OFFICE_MIN_JPEG_SOURCE_BYTES: u64 = 650;

use super::native_png::NativePng;
use ooxmlsdk_layout::units::office_raster_axis_points;
use ooxmlsdk_render::gdiplus_resample::{
  GDIPLUS_BILINEAR_ONE, GDIPLUS_BITMAP_AREA_THRESHOLD, gdiplus_bilinear_axes,
  gdiplus_bilinear_rgb_window, gdiplus_round_down_f32, gdiplus_unassociate_rgb,
  resize_gdiplus_bilinear, resize_gdiplus_straight_rgba_bilinear,
};

pub(super) const WORD_CHART_3D_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.wordprocessing-chart-3d+png";

const WORD_STATIC_3D_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.wordprocessing-static-3d+png";
pub(super) const EXCEL_OLE_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.excel-ole-bitmap+png";
pub(super) const EMF_PRINT_BITMAP_CONTENT_TYPE: &str = "application/vnd.ooxmlsdk.emf-print-bitmap";
pub(super) const EMF_INDEXED_DIB_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.emf-indexed-dib+png";
pub(super) const EMF_MASKED_DIB_CONTENT_TYPE: &str = "application/vnd.ooxmlsdk.emf-masked-dib+png";
pub(super) const EMF_ALPHA_BLEND_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.emf-alpha-blend+png";
pub(super) const EXCEL_EMF_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.excel-emf-bitmap+png";
pub(super) const POWERPOINT_METAFILE_DIB_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.powerpoint-metafile-dib+png";
pub(super) const POWERPOINT_GRAY_METAFILE_DIB_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.powerpoint-gray-metafile-dib+png";
const POWERPOINT_STATIC_3D_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.powerpoint-static-3d+png";
const POWERPOINT_MODEL3D_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.powerpoint-model3d+png";
const WORD_STATIC_3D_PHYSICAL_RGBA_CHUNK: [u8; 4] = *b"oxPr";
const WORD_STATIC_3D_EFFECT_RGBA_CHUNK: [u8; 4] = *b"oxEr";
const WORD_STATIC_3D_PHYSICAL_MAPPING_CHUNK: [u8; 4] = *b"oxMr";
const WORD_STATIC_3D_FINAL_GRID_RGBA_CHUNK: [u8; 4] = *b"oxSr";
const WORD_STATIC_3D_BACKDROP_GRID_RGBA_CHUNK: [u8; 4] = *b"oxBr";
const WORD_STATIC_3D_OUTPUT_SIZE_CHUNK: [u8; 4] = *b"oxAr";
const WORD_LOCKED_CANVAS_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.wordprocessing-locked-canvas+png";
const WORD_LOCKED_CANVAS_DEVICE_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.wordprocessing-locked-canvas-device+png";
const WORD_SHAPE_STORY_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.wordprocessing-shape-story+png";
const WORD_SHAPE_STORY_PAINT_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.wordprocessing-shape-story-paint+png";
const WORD_SHAPE_SOFT_EDGE_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.wordprocessing-shape-soft-edge+png";
const WORD_GROUP_GLOW_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.wordprocessing-group-glow+png";
const WORD_SHAPE_GLOW_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.wordprocessing-shape-glow+png";
const WORD_SHAPE_SHADOW_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.wordprocessing-shape-shadow+png";
const WORD_TABLE_BORDER_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.wordprocessing-table-border+png";
const SOURCE_RECTANGLE_CROP_BITMAP_CONTENT_TYPE: &str =
  "application/vnd.ooxmlsdk.source-rectangle-crop+png";
const OFFICE_SMALL_RASTER_UNCOMPRESSED_RGB_BYTES: u64 = 64 * 1024;

/// Backend-neutral raster selected by the image policy.
///
/// Decoding, resampling, JPEG selection, hidden-color cleanup, interpolation,
/// ICC ownership, and matte association happen once. Cloning and identity
/// lookup remain O(1) even for large images.
#[derive(Clone, Debug)]
pub(super) struct PreparedRasterImage(Arc<PreparedRasterImageInner>);

#[derive(Clone, Debug)]
struct PreparedRasterImageInner {
  direct: DirectRasterImage,
  binary_soft_mask: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DirectRasterColorSpace {
  Gray,
  Rgb,
  Cmyk,
}

impl DirectRasterColorSpace {
  pub(super) const fn components(self) -> i32 {
    match self {
      Self::Gray => 1,
      Self::Rgb => 3,
      Self::Cmyk => 4,
    }
  }

  fn accepts_icc(self, profile: &[u8]) -> bool {
    let expected = match self {
      Self::Gray => b"GRAY".as_slice(),
      Self::Rgb => b"RGB ".as_slice(),
      Self::Cmyk => b"CMYK".as_slice(),
    };
    let declared_length = profile
      .get(..4)
      .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
      .map(u32::from_be_bytes)
      .and_then(|length| usize::try_from(length).ok());
    profile.get(16..20) == Some(expected)
      && profile.get(36..40) == Some(b"acsp")
      && declared_length.is_some_and(|length| length >= 132 && length == profile.len())
  }
}

#[derive(Clone, Debug)]
pub(super) enum DirectRasterEncoding {
  /// A constant color plane and an independently sized binary glyph mask.
  /// PDF soft masks have their own dimensions and component depth.
  BinaryStencil {
    color: [u8; 3],
    width: u32,
    height: u32,
    alpha: Arc<[u8]>,
  },
  /// Unencoded component samples. The direct writer compresses each color and
  /// alpha plane once when it writes the shared image object.
  Sampled { pixels: Arc<PdfRasterPixels> },
  /// A complete baseline/progressive JPEG stream consumed by `/DCTDecode`.
  Dct {
    data: Arc<[u8]>,
    icc_profile: Option<Arc<[u8]>>,
    invert_cmyk: bool,
    /// Optional 8-bit soft-mask samples stored independently from the JPEG
    /// color stream. PDF permits a DCT parent image to reference an ordinary
    /// grayscale image XObject through `/SMask`.
    alpha: Option<Arc<[u8]>>,
  },
  /// A validated indexed PNG IDAT stream consumed through PDF's PNG predictor.
  IndexedPng {
    /// One unassociated opacity byte per pixel, independent of index depth.
    alpha: Option<Arc<[u8]>>,
    data: Arc<[u8]>,
    palette: Arc<[u8]>,
    icc_profile: Option<Arc<[u8]>>,
  },
  /// Opaque grayscale samples in a PDF PNG-predictor stream.
  GrayPng {
    data: Arc<[u8]>,
    icc_profile: Option<Arc<[u8]>>,
  },
}

#[derive(Clone, Debug)]
pub(super) struct DirectRasterImage {
  pub(super) width: u32,
  pub(super) height: u32,
  pub(super) color_space: DirectRasterColorSpace,
  pub(super) bits_per_component: u8,
  pub(super) encoding: DirectRasterEncoding,
  pub(super) interpolate: bool,
  /// Soft masks have their own image dictionary and interpolation policy.
  pub(super) soft_mask_interpolate: bool,
  /// Present only when the color plane is associated with this matte.
  /// PDF writes the value on the linked soft-mask image, not on the parent.
  pub(super) matte: Option<[f32; 3]>,
}

impl DirectRasterImage {
  pub(super) fn icc_profile(&self) -> Option<&[u8]> {
    let profile = match &self.encoding {
      DirectRasterEncoding::BinaryStencil { .. } => None,
      DirectRasterEncoding::Sampled { pixels } => pixels.icc_profile.as_deref(),
      DirectRasterEncoding::Dct { icc_profile, .. }
      | DirectRasterEncoding::IndexedPng { icc_profile, .. }
      | DirectRasterEncoding::GrayPng { icc_profile, .. } => icc_profile.as_deref(),
    }?;
    self.color_space.accepts_icc(profile).then_some(profile)
  }

  pub(super) fn alpha(&self) -> Option<&[u8]> {
    match &self.encoding {
      DirectRasterEncoding::BinaryStencil { alpha, .. } => Some(alpha),
      DirectRasterEncoding::Sampled { pixels } => pixels.alpha.as_deref(),
      DirectRasterEncoding::Dct { alpha, .. } => alpha.as_deref(),
      DirectRasterEncoding::IndexedPng { alpha, .. } => alpha.as_deref(),
      DirectRasterEncoding::GrayPng { .. } => None,
    }
  }
}

impl PreparedRasterImage {
  pub(super) fn font_bitmap(width: u32, height: u32, color: [u8; 3], alpha: Vec<u8>) -> Self {
    Self::new(DirectRasterImage {
      width: 2,
      height: 2,
      color_space: DirectRasterColorSpace::Rgb,
      bits_per_component: 1,
      encoding: DirectRasterEncoding::BinaryStencil {
        color,
        width,
        height,
        alpha: alpha.into(),
      },
      interpolate: false,
      soft_mask_interpolate: false,
      matte: None,
    })
  }
  pub(super) fn masked_indexed(
    data: &[u8],
    alpha: Arc<[u8]>,
    options: &PdfOptions,
    extent: (f32, f32),
  ) -> Result<Self> {
    // The renderer has validated both DIBs. One palette index can have
    // different opacities, so keep coverage independent of color coding.
    let image = NativePng::parse(data)
      .filter(|p| p.color_type == png::ColorType::Indexed)
      .ok_or_else(|| PdfError::Image("invalid masked DIB palette".into()))?;
    let export = RasterExportOptions::new(options, extent.0, extent.1);
    prepare_indexed_png(data, image, export, Some(alpha)).map(Self::with_binary_soft_mask)
  }

  pub(super) fn new(direct: DirectRasterImage) -> Self {
    Self(Arc::new(PreparedRasterImageInner {
      direct,
      binary_soft_mask: false,
    }))
  }

  pub(super) fn direct(&self) -> &DirectRasterImage {
    &self.0.direct
  }

  pub(super) fn with_binary_soft_mask(mut self) -> Self {
    Arc::make_mut(&mut self.0).binary_soft_mask = true;
    self
  }

  pub(super) fn binary_soft_mask(&self) -> bool {
    self.0.binary_soft_mask
  }

  pub(super) fn identity(&self) -> usize {
    Arc::as_ptr(&self.0) as usize
  }

  #[cfg(test)]
  fn size(&self) -> (u32, u32) {
    (self.0.direct.width, self.0.direct.height)
  }
}

type WordBorderTiles = HashMap<Box<[u8]>, (f32, f32)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum EmfSource {
  Image((usize, usize)),
  Brush(MonoTile),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct MonoTile {
  pub rows: [u8; 8],
  pub foreground: [u8; 3],
  pub background: [u8; 3],
}

#[derive(Default)]
pub(super) struct ImageSet {
  pub(super) output_page_index: usize,
  rasters: HashMap<(usize, usize), Vec<CachedRaster>>,
  metafile_streams: HashSet<Arc<[u8]>>,
  jpeg_source_displays: HashMap<(usize, usize), (f32, f32)>,
  word_border_tiles: HashMap<usize, WordBorderTiles>,
  word_screen_displays: HashMap<(usize, usize), Vec<RasterDisplay>>,
  word_screen_independent_sources: HashSet<(usize, usize)>,
  excel_print_pngs: HashMap<(usize, usize), ExcelPrintPngPlan>,
  emf_print_displays: HashMap<EmfSource, Vec<RasterDisplay>>,
  excel_screen_sources: HashMap<((usize, usize), BlipCompressionState), usize>,
  excel_screen_displays: Vec<ExcelScreenPicturePlan>,
  excel_icon_widths: HashMap<(usize, usize), f32>,
  excel_icon_rasters: HashMap<(usize, usize), PreparedRasterImage>,
  powerpoint_displays: HashMap<PowerPointPictureKey, Vec<RasterDisplay>>,
  svgs: HashMap<(usize, usize), Arc<super::direct_svg::PreparedSvg>>,
  svg_rasters: HashMap<(usize, usize, u32, u32), PreparedRasterImage>,
  office_math_svgs: HashMap<(usize, usize), Arc<super::direct_svg::PreparedOfficeMathSvg>>,
}

#[derive(Clone, Copy)]
struct RasterDisplay {
  size_pt: (f32, f32),
  samples: Option<(u32, u32)>,
  source_crop: Option<ImageCrop>,
}

impl RasterDisplay {
  fn covers(&self, (width, height): (f32, f32)) -> bool {
    self.size_pt.0 >= width && self.size_pt.1 >= height
  }

  fn smallest_covering(displays: &[Self], size: (f32, f32)) -> Option<&Self> {
    displays
      .iter()
      .filter(|display| display.covers(size))
      .min_by(|a, b| {
        (f64::from(a.size_pt.0) * f64::from(a.size_pt.1))
          .total_cmp(&(f64::from(b.size_pt.0) * f64::from(b.size_pt.1)))
          .then_with(|| a.size_pt.0.total_cmp(&b.size_pt.0))
      })
  }

  fn observe(displays: &mut Vec<Self>, display: Self) {
    if displays.iter().any(|larger| larger.covers(display.size_pt)) {
      return;
    }
    displays.retain(|other| !display.covers(other.size_pt));
    displays.push(display);
  }
}

// Excel Print can keep the source PNG and a shared 200-dpi reduction
// in the same workbook. Match reductions by the allocated pixel pair:
// two placements that differ by a fraction of a printer dot can request
// the same surface. A wider but shorter request needs a separate one.
#[derive(Default)]
struct ExcelPrintPngPlan {
  source: (u32, u32),
  full_resolution: bool,
  reduced: Vec<(u32, u32)>,
}

impl ExcelPrintPngPlan {
  fn target(&self, policy: RasterExportOptions) -> Option<(u32, u32)> {
    policy.downsample_source_size(self.source, RasterImageFormat::Png, RasterOwner::Source)
  }

  fn observe(&mut self, policy: RasterExportOptions) {
    let Some((w, h)) = self.target(policy) else {
      self.full_resolution = true;
      return;
    };
    if w == self.source.0 || h == self.source.1 {
      return;
    }
    if self.reduced.iter().any(|&(x, y)| x >= w && y >= h) {
      return;
    }
    self.reduced.retain(|&(x, y)| x > w || y > h);
    self.reduced.push((w, h));
  }

  fn resolve(&self, mut policy: RasterExportOptions) -> RasterExportOptions {
    let Some((w, h)) = self.target(policy) else {
      return policy.without_downsampling();
    };
    // A retained axis can use a source-size surface on another selected
    // page. Keep two-axis reductions independent of that cache entry.
    if w == self.source.0 || h == self.source.1 {
      return if self.full_resolution {
        policy.without_downsampling()
      } else {
        policy
      };
    }
    if let Some(&(x, y)) = self
      .reduced
      .iter()
      .filter(|&&(x, y)| x >= w && y >= h)
      .min_by_key(|&&(x, y)| (u64::from(x) * u64::from(y), x))
    {
      let samples = RasterPixelLimits::from_pixels(f64::from(x), f64::from(y));
      policy.max_size_px = samples;
      policy.downsample_trigger_px = samples;
    }
    policy
  }
}

pub(super) type ExcelScreenPicture<'a, 'doc> =
  (&'a super::paint::ImageItem<'doc>, (f32, f32), usize);

struct ExcelScreenPicturePlan {
  source: (usize, usize),
  dimensions: (u32, u32),
  full_resolution: Option<(f32, f32)>,
  stretched_displays: HashMap<usize, Vec<RasterDisplay>>,
}

impl ExcelScreenPicturePlan {
  fn is_stretched(&self, (width, height): (f32, f32)) -> bool {
    let (source_width, source_height) = self.dimensions;
    let (source_width, source_height) = (source_width as f64, source_height as f64);
    let difference = (f64::from(width) * source_height - f64::from(height) * source_width).abs();
    // A Screen sample can round by a pixel on either axis. Leave a
    // proportionally resized picture in its own sampling path.
    difference
      > f64::from(ooxmlsdk_layout::units::POINTS_PER_CSS_PIXEL) * (source_width + source_height)
  }

  fn display_size(&self, size: (f32, f32), page_index: usize) -> (f32, f32) {
    if self.is_stretched(size) {
      self.full_resolution.unwrap_or_else(|| {
        self
          .stretched_displays
          .get(&page_index)
          .and_then(|displays| RasterDisplay::smallest_covering(displays, size))
          .map_or(size, |display| display.size_pt)
      })
    } else {
      size
    }
  }
}

#[derive(PartialEq, Eq, Hash)]
struct PowerPointPictureKey {
  data: (usize, usize),
  crop: [u32; 4],
  compression: BlipCompressionState,
}

impl PowerPointPictureKey {
  fn new(image: &super::paint::ImageItem<'_>) -> Self {
    let crop = image.crop;
    Self {
      data: image_data_key(&image.data),
      crop: [crop.left, crop.top, crop.right, crop.bottom].map(f32::to_bits),
      compression: image.blip_compression_state,
    }
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct MetafileRasterOptions {
  pub(super) replay: emf_wmf::RenderOptions,
  pub(super) excel_vml_control: bool,
  pub(super) crop: Option<[u32; 4]>,
}

struct CachedRaster {
  content_type: Option<String>,
  metafile_render_options: Option<MetafileRasterOptions>,
  export_options: RasterExportOptions,
  source_crop: Option<ImageCrop>,
  image: PreparedRasterImage,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RasterExportOptions {
  use_lossless_compression: bool,
  jpeg_quality: Option<u8>,
  max_size_px: Option<RasterPixelLimits>,
  stroked_border_size: Option<WordStrokedBorderSize>,
  word_screen_samples: Option<(u32, u32)>,
  texture_samples: Option<(u32, u32)>,
  downsample_trigger_px: Option<RasterPixelLimits>,
  print_picture_downsample_trigger_px: Option<RasterPixelLimits>,
  exact_downsample_trigger: bool,
  use_gdiplus_jpeg_resampler: bool,
  allow_interpolation: bool,
  profile: RasterExportProfile,
  blip_compression_state: BlipCompressionState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RasterExportProfile {
  Requested,
  MicrosoftOfficeFixedOutput {
    document_kind: PdfDocumentKind,
    optimize_for: PdfOptimizeFor,
  },
}

impl RasterExportProfile {
  fn from_options(options: &PdfOptions) -> Self {
    match options.images.optimization_policy {
      PdfImageOptimizationPolicy::Requested => Self::Requested,
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(document_kind) => {
        Self::MicrosoftOfficeFixedOutput {
          document_kind,
          optimize_for: options.optimize_for,
        }
      }
    }
  }

  fn is_office_fixed_output(self) -> bool {
    matches!(self, Self::MicrosoftOfficeFixedOutput { .. })
  }

  fn is_office_screen(self) -> bool {
    matches!(
      self,
      Self::MicrosoftOfficeFixedOutput {
        optimize_for: PdfOptimizeFor::Screen,
        ..
      }
    )
  }

  fn is_word_print(self) -> bool {
    matches!(
      self,
      Self::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Docx,
        optimize_for: PdfOptimizeFor::Print,
      }
    )
  }

  fn is_excel_print(self) -> bool {
    matches!(
      self,
      Self::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Xlsx,
        optimize_for: PdfOptimizeFor::Print,
      }
    )
  }

  fn uses_print_bitmap_sampling(self, format: RasterImageFormat, owner: RasterOwner) -> bool {
    owner == RasterOwner::EmfPrintBitmap
      || self.is_excel_print()
        && matches!(
          (format, owner),
          (
            RasterImageFormat::Jpeg | RasterImageFormat::Png,
            RasterOwner::Source
          ) | (RasterImageFormat::Png, RasterOwner::ExcelPictureEffect)
        )
  }

  fn is_excel_screen(self) -> bool {
    matches!(
      self,
      Self::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Xlsx,
        optimize_for: PdfOptimizeFor::Screen,
      }
    )
  }

  fn is_word(self) -> bool {
    matches!(
      self,
      Self::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Docx,
        ..
      }
    )
  }

  fn uses_word_jpeg_sampling(self) -> bool {
    matches!(
      self,
      Self::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Docx | PdfDocumentKind::Pptx,
        ..
      }
    )
  }

  fn word_bitmap_dpi(self) -> Option<u32> {
    match self {
      Self::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Docx,
        optimize_for,
      } => Some(match optimize_for {
        PdfOptimizeFor::Screen => 96,
        PdfOptimizeFor::Print => 200,
      }),
      _ => None,
    }
  }

  fn is_power_point_print(self) -> bool {
    matches!(
      self,
      Self::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Pptx,
        optimize_for: PdfOptimizeFor::Print,
      }
    )
  }

  fn is_power_point(self) -> bool {
    matches!(
      self,
      Self::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Pptx,
        ..
      }
    )
  }

  fn is_power_point_screen(self) -> bool {
    matches!(
      self,
      Self::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Pptx,
        optimize_for: PdfOptimizeFor::Screen,
      }
    )
  }

  fn trials_indexed_screen_jpeg(self) -> bool {
    (self.is_word() || self.is_power_point()) && self.is_office_screen()
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RasterOwner {
  Source,
  ExcelPictureEffect,
  ExcelSparkline,
  WordChart3d,
  OfficeChartMarker,
  ExcelOleBitmap,
  EmfPrintBitmap,
  EmfIndexedDib,
  OfficeBlackMattedPng,
  ExcelPrinterBitmap,
  MaterializedSourceRectangleCrop,
  WordGroupGlow,
  WordShapeGlow,
  WordShapeShadow,
  WordLockedCanvas,
  WordLockedCanvasDevice,
  WordShapeStory,
  WordShapeStoryPaint,
  WordShapeSoftEdge,
  WordStatic3d,
  PowerPointStatic3d,
  PowerPointMetafileDib,
  PowerPointGrayMetafileDib,
  WordTableBorder,
  WordStrokedBorder,
  WordWaveBorder,
  MetafilePreview,
}

impl RasterOwner {
  fn for_export(content_type: Option<&str>, profile: RasterExportProfile) -> Self {
    if let RasterExportProfile::MicrosoftOfficeFixedOutput {
      optimize_for: PdfOptimizeFor::Print,
      ..
    } = profile
    {
      match content_type {
        Some(EMF_PRINT_BITMAP_CONTENT_TYPE | EMF_MASKED_DIB_CONTENT_TYPE) => {
          return Self::EmfPrintBitmap;
        }
        Some(EMF_INDEXED_DIB_CONTENT_TYPE) => return Self::EmfIndexedDib,
        _ => {}
      }
    }
    if (profile.is_excel_screen() || profile.is_excel_print())
      && content_type == Some(EXCEL_PICTURE_EFFECT_BITMAP_CONTENT_TYPE)
    {
      Self::ExcelPictureEffect
    } else {
      Self::from_content_type(content_type)
    }
  }

  fn from_content_type(content_type: Option<&str>) -> Self {
    if content_type == Some(EXCEL_SPARKLINE_BITMAP_CONTENT_TYPE) {
      Self::ExcelSparkline
    } else if matches!(
      content_type,
      Some(
        EXCEL_CHART_EFFECT_BITMAP_CONTENT_TYPE
          | EXCEL_MATTED_CONTROL_CONTENT_TYPE
          | EXCEL_METAFILE_EFFECT_BITMAP_CONTENT_TYPE
          | EXCEL_METAFILE_GRAYSCALE_BITMAP_CONTENT_TYPE
          | EXCEL_METAFILE_SCENE_BITMAP_CONTENT_TYPE
      )
    ) {
      Self::ExcelPrinterBitmap
    } else if content_type
      .is_some_and(|value| value.eq_ignore_ascii_case(WORD_CHART_3D_BITMAP_CONTENT_TYPE))
    {
      Self::WordChart3d
    } else if content_type.is_some_and(|value| {
      value.eq_ignore_ascii_case(OFFICE_CHART_MARKER_BITMAP_CONTENT_TYPE)
        || value.eq_ignore_ascii_case("application/vnd.ooxmlsdk.excel-chartsheet-marker+png")
    }) {
      Self::OfficeChartMarker
    } else if content_type == Some(EXCEL_OLE_BITMAP_CONTENT_TYPE) {
      Self::ExcelOleBitmap
    } else if matches!(
      content_type,
      Some(OFFICE_BLACK_MATTED_PNG_CONTENT_TYPE | EXCEL_CONDITIONAL_ICON_PNG_CONTENT_TYPE)
    ) {
      Self::OfficeBlackMattedPng
    } else if content_type
      .is_some_and(|value| value.eq_ignore_ascii_case(SOURCE_RECTANGLE_CROP_BITMAP_CONTENT_TYPE))
    {
      Self::MaterializedSourceRectangleCrop
    } else if content_type
      .is_some_and(|value| value.eq_ignore_ascii_case(WORD_GROUP_GLOW_BITMAP_CONTENT_TYPE))
    {
      Self::WordGroupGlow
    } else if content_type
      .is_some_and(|value| value.eq_ignore_ascii_case(WORD_SHAPE_GLOW_BITMAP_CONTENT_TYPE))
    {
      Self::WordShapeGlow
    } else if content_type
      .is_some_and(|value| value.eq_ignore_ascii_case(WORD_SHAPE_SHADOW_BITMAP_CONTENT_TYPE))
    {
      Self::WordShapeShadow
    } else if content_type
      .is_some_and(|value| value.eq_ignore_ascii_case(WORD_LOCKED_CANVAS_BITMAP_CONTENT_TYPE))
    {
      Self::WordLockedCanvas
    } else if content_type.is_some_and(|value| {
      value.eq_ignore_ascii_case(WORD_LOCKED_CANVAS_DEVICE_BITMAP_CONTENT_TYPE)
    }) {
      Self::WordLockedCanvasDevice
    } else if content_type
      .is_some_and(|value| value.eq_ignore_ascii_case(WORD_SHAPE_STORY_BITMAP_CONTENT_TYPE))
    {
      Self::WordShapeStory
    } else if content_type
      .is_some_and(|value| value.eq_ignore_ascii_case(WORD_SHAPE_STORY_PAINT_BITMAP_CONTENT_TYPE))
    {
      Self::WordShapeStoryPaint
    } else if content_type
      .is_some_and(|value| value.eq_ignore_ascii_case(WORD_SHAPE_SOFT_EDGE_BITMAP_CONTENT_TYPE))
    {
      Self::WordShapeSoftEdge
    } else if content_type
      .is_some_and(|value| value.eq_ignore_ascii_case(WORD_STATIC_3D_BITMAP_CONTENT_TYPE))
    {
      Self::WordStatic3d
    } else if content_type.is_some_and(|value| {
      value.eq_ignore_ascii_case(POWERPOINT_STATIC_3D_BITMAP_CONTENT_TYPE)
        || value.eq_ignore_ascii_case(POWERPOINT_MODEL3D_BITMAP_CONTENT_TYPE)
    }) {
      // Both layout-owned 3-D surfaces retain their final grid and use the
      // same independent associated RGB/A8 encoding. Their geometry and
      // cached-model realization remain separate layout implementations.
      Self::PowerPointStatic3d
    } else if content_type == Some(POWERPOINT_METAFILE_DIB_CONTENT_TYPE) {
      Self::PowerPointMetafileDib
    } else if content_type == Some(POWERPOINT_GRAY_METAFILE_DIB_CONTENT_TYPE) {
      Self::PowerPointGrayMetafileDib
    } else if content_type
      .is_some_and(|value| value.eq_ignore_ascii_case(WORD_TABLE_BORDER_BITMAP_CONTENT_TYPE))
    {
      Self::WordTableBorder
    } else if content_type.is_some_and(|value| {
      value.eq_ignore_ascii_case("application/vnd.ooxmlsdk.wordprocessing-stroked-border+png")
    }) {
      Self::WordStrokedBorder
    } else if content_type.is_some_and(|value| {
      value.eq_ignore_ascii_case("application/vnd.ooxmlsdk.wordprocessing-wave-border+png")
    }) {
      Self::WordWaveBorder
    } else {
      Self::Source
    }
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RasterPixelLimits {
  width_bits: u64,
  height_bits: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WordStrokedBorderSize {
  width_bits: u32,
  height_bits: u32,
  dpi: u32,
}

impl WordStrokedBorderSize {
  fn pixels(self, source: (u32, u32)) -> (u32, u32) {
    let dimension = |dots: u32, points: u32| {
      // Native Word bitmap sizing first derives effective source DPI from
      // the FLOAT physical extent, then truncates the reduced pixel count.
      // Preserve both divisions: an algebraic simplification loses ties.
      let source_dpi = dots as f32 / (f32::from_bits(points) / 72.0);
      ((self.dpi as f32 * dots as f32 / source_dpi) as u32).clamp(1, dots)
    };
    (
      dimension(source.0, self.width_bits),
      dimension(source.1, self.height_bits),
    )
  }
}

pub(super) struct WordPictureOrigin {
  pub(super) x_pt: f32,
  pub(super) y_pt: f32,
  pub(super) floating_vml: bool,
}

impl WordPictureOrigin {
  fn samples(
    self,
    data: &[u8],
    format: RasterImageFormat,
    (width, height): (f32, f32),
    crop: ImageCrop,
  ) -> Option<(u32, u32)> {
    let outset = crop != ImageCrop::default();
    let (columns, rows) = match format {
      RasterImageFormat::Jpeg => {
        let metadata = raster_metadata(data, format).ok().flatten()?;
        if metadata.orientation != Orientation::NoTransforms
          || metadata.original_color_type != image::ExtendedColorType::Rgb8
        {
          return None;
        }
        metadata.size
      }
      RasterImageFormat::Png => {
        let decoder = png::Decoder::new(Cursor::new(data)).read_info().ok()?;
        let info = decoder.info();
        if !(info.color_type == png::ColorType::Rgb
          || outset && info.color_type == png::ColorType::Rgba)
          || info.bit_depth != png::BitDepth::Eight
          || info.trns.is_some()
          || info.exif_metadata.is_some()
        {
          return None;
        }
        (info.width, info.height)
      }
      _ => return None,
    };
    let axis = |origin: f32, extent: f32, inset: f32, pixels: u32| {
      if outset {
        // With negative insets the whole source survives. Only the enclosing
        // frame landed on the twip grid. Keep the recovered fractional extent.
        let start = f64::from(origin) - f64::from(inset) * f64::from(extent);
        word_screen_placed_axis(start / 0.12, f64::from(extent), pixels)
      } else if self.floating_vml {
        word_screen_floating_axis(origin, extent, pixels)
      } else {
        word_screen_picture_axis(origin, extent, pixels)
      }
    };
    Some((
      axis(self.x_pt, width, crop.left, columns)?,
      axis(self.y_pt, height, crop.top, rows)?,
    ))
  }
}

// Word records a source picture on the 600-DPI page DC. GDI+ rounds each
// matrix element and point down to FLOAT before the exporter takes the
// distance between the transformed ends. At integer sample boundaries both
// the source pixel count and the page origin can change that distance.
fn word_screen_picture_axis(origin_pt: f32, extent_pt: f32, source: u32) -> Option<u32> {
  if source == 0 || !origin_pt.is_finite() || !extent_pt.is_finite() || extent_pt <= 0.0 {
    return None;
  }
  let extent = f64::from((extent_pt * 20.0).floor()) / 20.0;
  let origin = f64::from((origin_pt * 20.0).floor()) / 20.0;
  word_screen_placed_axis(word_picture_origin_emu(origin) / 1524.0, extent, source)
}

/// Word positions both bitmaps and metafiles on the 1/4096 pt layout
/// grid, then converts that origin to whole EMUs for DrawingML playback.
/// The picture extent is independent of the origin.
pub(super) fn word_picture_origin_emu(origin_pt: f64) -> f64 {
  const GRID: f64 = 4096.0;
  ((origin_pt * GRID).round() * (ooxmlsdk::units::EMUS_PER_POINT as f64 / GRID)).round()
}

fn word_screen_placed_axis(origin_dots: f64, extent: f64, source: u32) -> Option<u32> {
  let (start, end) = office_raster_axis_points(origin_dots, extent, source);
  word_screen_axis_samples(end - start, source)
}

// Floating OfficeArt pictures use EMF+ DrawImagePoints. Word positions the
// image about its center on the 600 DPI page, then converts both corners to
// points. At exact 96 DPI ties even the origin affects the distance.
fn word_screen_floating_axis(origin_pt: f32, extent_pt: f32, source: u32) -> Option<u32> {
  if source == 0 || !origin_pt.is_finite() || !extent_pt.is_finite() || extent_pt <= 0.0 {
    return None;
  }
  let origin = f64::from((origin_pt * 20.0).round());
  let extent = f64::from((extent_pt * 20.0).round());
  let down = |v| f64::from(gdiplus_round_down_f32(v));
  let pixels = f64::from(source);
  const DOTS_PER_TWIP: f64 = 600.0 / 1440.0;
  let center = down((origin + extent * 0.5) * DOTS_PER_TWIP);
  // Retain the FLOAT inverse source scale and multiplication separately.
  let half_step = down(extent * 0.5 * DOTS_PER_TWIP * down(1.0 / pixels));
  let radius = down(half_step * pixels);
  let point = |dot| gdiplus_round_down_f32(down(dot) * f64::from(72.0_f32 / 600.0));
  word_screen_axis_samples(point(center + radius) - point(center - radius), source)
}

fn word_screen_axis_samples(extent_pt: f32, source: u32) -> Option<u32> {
  if extent_pt <= 0.0 || !extent_pt.is_finite() {
    return None;
  }
  let source_ppi = source as f32 / (extent_pt / 72.0);
  Some(if source_ppi > 150.0 {
    ((96.0 * source as f32 / source_ppi) as u32).clamp(1, source)
  } else {
    source
  })
}

impl RasterPixelLimits {
  fn from_display_size(width_pt: f32, height_pt: f32, dpi: u32) -> Option<Self> {
    if !width_pt.is_finite() || width_pt <= 0.0 || !height_pt.is_finite() || height_pt <= 0.0 {
      return None;
    }
    Self::from_pixels(
      f64::from(width_pt) * f64::from(dpi) / 72.0,
      f64::from(height_pt) * f64::from(dpi) / 72.0,
    )
  }

  fn from_office_fixed_output_display_size(
    width_pt: f32,
    height_pt: f32,
    dpi: u32,
  ) -> Option<Self> {
    if !width_pt.is_finite() || width_pt <= 0.0 || !height_pt.is_finite() || height_pt <= 0.0 {
      return None;
    }
    // Office lays out DrawingML extents on its integer-twip grid before
    // allocating a fixed-output bitmap. The GDI destination rectangle then
    // counts inclusive device endpoints: an exact N-pixel logical extent
    // contains N-1 samples, while any positive fraction reaches sample N.
    // Controlled Word and PowerPoint Print/Screen ladders expose the same
    // `ceil(twips * dpi / 1440) - 1` rule.
    let twip_device_extent = |points: f32| {
      // Recover the twip grid in the precision that carries the layout
      // extent. Widening first freezes f32's representation error: 331twips
      // (16.55pt) becomes 330.9999847 and loses a complete device column.
      // Native +/-1EMU controls retain the floor boundary on both sides.
      let twips = f64::from((points * 20.0).floor());
      twips * f64::from(dpi) / 1440.0
    };
    Self::excluding_far_endpoints(twip_device_extent(width_pt), twip_device_extent(height_pt))
  }

  fn excluding_far_endpoints(width: f64, height: f64) -> Option<Self> {
    let samples = |extent: f64| (extent.ceil() - 1.0).max(1.0);
    Self::from_pixels(samples(width), samples(height))
  }

  fn from_word_static_3d_fixed_output_display_size(
    width_pt: f32,
    height_pt: f32,
    dpi: u32,
  ) -> Option<Self> {
    // Compatibility sizing for surfaces without a layout-owned final grid.
    // A PDF display extent is not the natural raster allocation rectangle:
    // retained Office PDF/EMF controls include counterexamples to this rule.
    // When layout supplies a final grid, its dimensions take precedence at
    // export; do not discard that grid using this display-derived estimate.
    let (width, height) = ooxmlsdk_layout::units::word_static_3d_fixed_output_raster_dimensions(
      width_pt, height_pt, dpi,
    )?;
    Self::from_pixels(f64::from(width), f64::from(height))
  }

  fn from_pixels(width: f64, height: f64) -> Option<Self> {
    (width.is_finite() && width > 0.0 && height.is_finite() && height > 0.0).then_some(Self {
      width_bits: width.to_bits(),
      height_bits: height.to_bits(),
    })
  }

  fn pixels(self) -> (f64, f64) {
    (
      f64::from_bits(self.width_bits),
      f64::from_bits(self.height_bits),
    )
  }

  fn on_floor_twip_display_grid(self, dpi: u32) -> Self {
    let (width, height) = self.pixels();
    let dpi = f64::from(dpi);
    let quantize = |pixels: f64| {
      let twips = (pixels * 1440.0 / dpi).floor();
      twips * dpi / 1440.0
    };
    Self::from_pixels(quantize(width), quantize(height)).unwrap_or(self)
  }
}

pub(super) fn office_fixed_output_raster_dimensions(
  width_pt: f32,
  height_pt: f32,
  dpi: u32,
  local_outline: bool,
) -> Option<(u32, u32)> {
  let (width, height) = if local_outline {
    // PowerPoint allocates an outline brush before rounding page
    // extents to twips. At 96 dpi, 27 and 27.007 pt in a scaled group
    // produce 35 and 36 samples respectively.
    let pixels = |points: f32| f64::from(points) * f64::from(dpi) / 72.;
    RasterPixelLimits::excluding_far_endpoints(pixels(width_pt), pixels(height_pt))
  } else {
    RasterPixelLimits::from_office_fixed_output_display_size(width_pt, height_pt, dpi)
  }?
  .pixels();
  let dimension = |value: f64| {
    (value.is_finite() && value >= 1.0 && value <= f64::from(u32::MAX)).then_some(value as u32)
  };
  Some((dimension(width)?, dimension(height)?))
}

impl RasterExportOptions {
  fn new(options: &PdfOptions, display_width_pt: f32, display_height_pt: f32) -> Self {
    let profile = RasterExportProfile::from_options(options);
    let office_fixed_output = profile.is_office_fixed_output();
    let archival = options
      .standards
      .iter()
      .any(|standard| standard.is_archival());
    let configured_max_dpi = (!office_fixed_output && options.images.reduce_resolution)
      .then_some(options.images.max_resolution_dpi)
      .flatten()
      .filter(|dpi| *dpi > 50);
    // Word's WdExportOptimizeFor, Excel's XlFixedFormatQuality, and
    // PowerPoint's fixed-format Intent expose one 96-DPI Screen / 200-DPI
    // Print host profile. Controlled exports show that the same selector owns
    // JPEG quantization (the Screen table is byte-identical to IJG quality
    // 59; Print uses quality 75). Word's ordinary JPEG path has independently
    // measured 150-DPI Screen and 275-DPI Print reduction boundaries; other
    // raster owners retain their separately established trigger policy.
    // Word and PowerPoint Print exports switch from IJG quality 75 to 89
    // for PDF/A. Screen retains quality 59. These are the actual DQT tables
    // in the embedded streams, including photographic PNGs emitted as JPEG.
    // Requested public options remain independent: merely selecting Screen must not
    // invent an implicit resolution ceiling.
    let optimize_for_max_dpi = if office_fixed_output {
      Some(match options.optimize_for {
        PdfOptimizeFor::Screen => 96,
        PdfOptimizeFor::Print => 200,
      })
    } else {
      None
    };
    let target_dpi = configured_max_dpi
      .into_iter()
      .chain(optimize_for_max_dpi)
      .min();
    let max_size_px = target_dpi.and_then(|dpi| {
      if office_fixed_output {
        RasterPixelLimits::from_office_fixed_output_display_size(
          display_width_pt,
          display_height_pt,
          dpi,
        )
      } else {
        RasterPixelLimits::from_display_size(display_width_pt, display_height_pt, dpi)
      }
    });
    let downsample_trigger_px = office_fixed_output
      .then_some(match options.optimize_for {
        PdfOptimizeFor::Screen => 150,
        PdfOptimizeFor::Print => 300,
      })
      .and_then(|dpi| {
        RasterPixelLimits::from_display_size(display_width_pt, display_height_pt, dpi)
      });
    Self {
      use_lossless_compression: if office_fixed_output {
        false
      } else {
        options.images.use_lossless_compression
      },
      jpeg_quality: if office_fixed_output {
        Some(match profile {
          RasterExportProfile::MicrosoftOfficeFixedOutput {
            document_kind: PdfDocumentKind::Docx | PdfDocumentKind::Pptx,
            optimize_for: PdfOptimizeFor::Print,
          } if archival => 89,
          RasterExportProfile::MicrosoftOfficeFixedOutput {
            optimize_for: PdfOptimizeFor::Screen,
            ..
          } => 59,
          RasterExportProfile::MicrosoftOfficeFixedOutput {
            optimize_for: PdfOptimizeFor::Print,
            ..
          } => 75,
          RasterExportProfile::Requested => unreachable!("Office profile was established above"),
        })
      } else {
        options.effective_jpeg_quality()
      },
      max_size_px,
      stroked_border_size: None,
      word_screen_samples: None,
      texture_samples: None,
      downsample_trigger_px,
      print_picture_downsample_trigger_px: (profile.uses_word_jpeg_sampling()
        && !profile.is_office_screen())
      .then(|| RasterPixelLimits::from_display_size(display_width_pt, display_height_pt, 275))
      .flatten(),
      exact_downsample_trigger: false,
      use_gdiplus_jpeg_resampler: false,
      // ISO 19005 forbids the image Interpolate key with a true value.
      // Preserve Office's ordinary-PDF smoothing policy, but force the
      // explicitly false archival form for every PDF/A profile.
      allow_interpolation: !archival,
      profile,
      blip_compression_state: BlipCompressionState::NotApplicable,
    }
  }

  fn for_blip_compression_state(mut self, state: BlipCompressionState) -> Self {
    self.blip_compression_state = state;
    self
  }

  fn for_raster_format(mut self, format: RasterImageFormat, owner: RasterOwner) -> Self {
    if format == RasterImageFormat::Jpeg {
      if self.profile.is_word()
        || (owner == RasterOwner::Source && self.profile.uses_word_jpeg_sampling())
      {
        // Both picture hosts decode and resize with the GDI+ bitmap sampler.
        // A 72 pt picture begins reducing at exactly 150/275 samples in
        // Screen/Print, even if the opposite axis is only 47 samples.
        self.exact_downsample_trigger = true;
        self.use_gdiplus_jpeg_resampler = true;
        if !self.profile.is_office_screen() {
          self.downsample_trigger_px = self.print_picture_downsample_trigger_px;
        }
      } else if self.profile.is_power_point_screen()
        || (owner == RasterOwner::Source && self.profile.is_excel_screen())
      {
        // Screen exports sample Excel source JPEGs through the bitmap
        // constructor as well. Keep the Excel size and trigger policy.
        self.use_gdiplus_jpeg_resampler = true;
      }
    }
    if self.profile.is_word() && self.profile.is_office_screen() && format == RasterImageFormat::Gif
    {
      // Word realizes a reduced GIF through the same GDI+ Bitmap(Image,
      // width, height) surface used by its photographic path. For Apache POI
      // issue_51265_1 Screen output, the resulting 236x177 RGB plane plus the
      // established encoder reproduces Office's embedded JPEG byte for byte.
      // Keep GIF's independently observed allocation trigger; only its
      // sampling path changes here.
      self.use_gdiplus_jpeg_resampler = true;
    }
    self
  }

  fn for_owner(
    mut self,
    owner: RasterOwner,
    display_width_pt: f32,
    display_height_pt: f32,
  ) -> Self {
    if owner == RasterOwner::PowerPointGrayMetafileDib {
      return self.without_downsampling();
    }
    if !matches!(
      owner,
      RasterOwner::WordStatic3d | RasterOwner::WordStrokedBorder
    ) {
      return self;
    }
    let Some(dpi) = self.profile.word_bitmap_dpi() else {
      return self;
    };
    self.max_size_px = if owner == RasterOwner::WordStrokedBorder {
      self.stroked_border_size = Some(WordStrokedBorderSize {
        width_bits: display_width_pt.to_bits(),
        height_bits: display_height_pt.to_bits(),
        dpi,
      });
      RasterPixelLimits::from_display_size(display_width_pt, display_height_pt, dpi)
    } else {
      RasterPixelLimits::from_word_static_3d_fixed_output_display_size(
        display_width_pt,
        display_height_pt,
        dpi,
      )
    };
    self
  }

  fn for_source_format(
    mut self,
    owner: RasterOwner,
    format: Option<RasterImageFormat>,
    display_width_pt: f32,
    display_height_pt: f32,
  ) -> Self {
    if owner == RasterOwner::ExcelPictureEffect && self.profile.is_excel_screen() {
      self.max_size_px =
        RasterPixelLimits::from_display_size(display_width_pt, display_height_pt, 96);
    } else if owner == RasterOwner::Source
      && (self.profile.is_power_point_screen() || self.profile.is_excel_screen())
      && format == Some(RasterImageFormat::Png)
    {
      // Screen PNG reduction excludes the far endpoint of the printer span.
      // PowerPoint's 118.5 pt +/- 1 EMU controls and Excel's 92.25/92.28 pt
      // controls both cross the sample boundary before rounding to twips.
      self.max_size_px =
        RasterPixelLimits::from_display_size(display_width_pt, display_height_pt, 96).and_then(
          |limits| {
            let (width, height) = limits.pixels();
            RasterPixelLimits::excluding_far_endpoints(width, height)
          },
        );
    } else if owner == RasterOwner::EmfIndexedDib {
      self.max_size_px =
        RasterPixelLimits::from_display_size(display_width_pt, display_height_pt, 600);
      self.downsample_trigger_px =
        RasterPixelLimits::from_display_size(display_width_pt, display_height_pt, 750);
    } else if format.is_some_and(|format| self.profile.uses_print_bitmap_sampling(format, owner)) {
      // Excel pictures and embedded EMF+ bitmaps use the fractional
      // physical extent. Each axis retains its own sampling density.
      self.max_size_px =
        RasterPixelLimits::from_display_size(display_width_pt, display_height_pt, 200);
      self.downsample_trigger_px =
        RasterPixelLimits::from_display_size(display_width_pt, display_height_pt, 275);
      self.exact_downsample_trigger = true;
      self.use_gdiplus_jpeg_resampler = true;
    }
    self
  }

  fn without_downsampling(mut self) -> Self {
    self.word_screen_samples = None;
    self.max_size_px = None;
    self.downsample_trigger_px = None;
    self.print_picture_downsample_trigger_px = None;
    self.use_gdiplus_jpeg_resampler = false;
    self
  }

  fn print_bitmap_size(self, size: (u32, u32)) -> Option<(u32, u32)> {
    let (target_width, target_height) = self.max_size_px?.pixels();
    let (trigger_width, trigger_height) = self.downsample_trigger_px?.pixels();
    // Native Excel picture controls retain an axis below 275ppi even when the
    // other axis reduces. A short source axis does not exempt the picture.
    // MSO's bitmap producer compares source DPI strictly and truncates the
    // requested-DPI extent, without a four-pixel allocation allowance.
    let axis = |source: u32, threshold: f64, target: f64| {
      if f64::from(source) > threshold {
        (target as u32).clamp(1, source)
      } else {
        source
      }
    };
    let target = (
      axis(size.0, trigger_width, target_width),
      axis(size.1, trigger_height, target_height),
    );
    (target != size).then_some(target)
  }

  fn word_one_bit_grayscale_size(self, source: (u32, u32)) -> Option<(u32, u32)> {
    // Word independently tests the density of each axis on the layout twip
    // grid. The reduced monochrome grid has the same inclusive far endpoint
    // as a color picture, with separate trigger and output resolutions.
    let (color_dpi, trigger_dpi, output_dpi) = if self.profile.is_office_screen() {
      (150, 450, 300)
    } else {
      (300, 750, 600)
    };
    let (width, height) = self.downsample_trigger_px?.pixels();
    let axis = |samples: u32, color_extent: f64| {
      // Recover the twip in layout precision, as for the color target grid.
      // Widening 9.65pt before flooring would turn its 193 twips into 192.
      let twips = f64::from(((color_extent * 1440.0 / f64::from(color_dpi)) as f32).floor());
      if f64::from(samples) * 1440.0 >= twips * f64::from(trigger_dpi) {
        (((twips * f64::from(output_dpi) / 1440.0).ceil() - 1.0) as u32).clamp(1, samples)
      } else {
        samples
      }
    };
    let target = (axis(source.0, width), axis(source.1, height));
    (target != source).then_some(target)
  }

  fn downsample_size(self, size: (u32, u32)) -> Option<(u32, u32)> {
    let max_size = self.max_size_px?;
    if let Some(trigger) = self.downsample_trigger_px {
      let (trigger_width, trigger_height) = trigger.pixels();
      let reaches_trigger = if self.exact_downsample_trigger {
        f64::from(size.0) >= trigger_width || f64::from(size.1) >= trigger_height
      } else {
        f64::from(size.0) + 4.0 >= trigger_width || f64::from(size.1) + 4.0 >= trigger_height
      };
      if !reaches_trigger {
        return None;
      }
    }
    if self.profile.is_word()
      && self.profile.is_office_screen()
      && self.exact_downsample_trigger
      && self.blip_compression_state == BlipCompressionState::Print
    {
      // Print-state JPEGs still obey Word's 150-DPI Screen trigger. Native
      // controls retain 96..149-DPI sources, including exact device extents
      // whose inclusive allocation would otherwise lose one sample. Once
      // reduction is required, even a three-pixel reduction is materialized;
      // the ordinary four-pixel allocation tolerance does not apply.
      return downsample_office_fixed_output(size, max_size, 0);
    }
    if self.profile.is_office_fixed_output() {
      downsample_office_fixed_output(size, max_size, 4)
    } else {
      downsample_size(size, max_size)
    }
  }

  fn word_screen_source_size(self, size: (u32, u32)) -> Option<(u32, u32)> {
    if let Some(samples) = self.word_screen_samples {
      return (samples != size).then_some(samples);
    }

    // Word tests source PNG/RGB TIFF density against the inline extent after
    // flooring that extent to its integer-twip layout grid. Unlike the
    // generic raster-owner path, there is no four-pixel trigger allowance:
    // a controlled 64px Screen matrix retains 149.0 DPI and reduces at
    // 149.987/150/151 DPI. This also keeps copy-bookmarks.docx's 146.3-DPI
    // image at its authored 64x64 sample count.
    let trigger = self.downsample_trigger_px?.on_floor_twip_display_grid(150);
    self.downsample_axes(size, trigger)
  }

  fn downsample_axes(self, size: (u32, u32), trigger: RasterPixelLimits) -> Option<(u32, u32)> {
    let (target_width, target_height) = self.max_size_px?.pixels();
    let (trigger_width, trigger_height) = trigger.pixels();
    // Native ordinary-picture controls reduce each axis independently,
    // including sources below 50 pixels. A 64x39 image can become 40x39
    // or 64x12: neither a short-side exemption nor reducing both axes after
    // one density test preserves the untouched source samples.
    let axis = |source: u32, threshold: f64, target: f64| {
      if f64::from(source) >= threshold {
        (target.round() as u32).clamp(1, source)
      } else {
        source
      }
    };
    let target = (
      axis(size.0, trigger_width, target_width),
      axis(size.1, trigger_height, target_height),
    );
    (target != size).then_some(target)
  }

  fn downsample_source_size(
    self,
    size: (u32, u32),
    format: RasterImageFormat,
    owner: RasterOwner,
  ) -> Option<(u32, u32)> {
    if let Some((width, height)) = self.texture_samples {
      let target = (width.max(1).min(size.0), height.max(1).min(size.1));
      return (target != size).then_some(target);
    }
    if owner == RasterOwner::ExcelPictureEffect && self.profile.is_excel_screen() {
      // Screen exports test each axis of the realized color bitmap at 150
      // DPI. The physical extent keeps its fraction when Excel derives the
      // source density and then truncates the replacement at 96 DPI.
      let (width, height) = self.max_size_px?.pixels();
      let axis = |source: u32, pixels: f64| {
        let (_, extent_pt) = office_raster_axis_points(0.0, pixels * 0.75, source);
        let source_dpi = source as f32 / (extent_pt / 72.0);
        if source_dpi >= 150.0 {
          ((96.0 * source as f32 / source_dpi) as u32).clamp(1, source)
        } else {
          source
        }
      };
      let target = (axis(size.0, width), axis(size.1, height));
      return (target != size).then_some(target);
    }
    if owner == RasterOwner::Source
      && self.profile.is_power_point_print()
      && format == RasterImageFormat::Png
    {
      // PowerPoint retains a 274-ppi source axis and reduces at 275 ppi
      // on its layout twip grid. The other axis retains its own density.
      return self.downsample_axes(
        size,
        self
          .print_picture_downsample_trigger_px?
          .on_floor_twip_display_grid(275),
      );
    }
    if self.profile.uses_print_bitmap_sampling(format, owner) {
      return self.print_bitmap_size(size);
    }
    if owner == RasterOwner::Source
      && self.profile.is_word()
      && self.profile.is_office_screen()
      && (format == RasterImageFormat::Png
        || format == RasterImageFormat::Jpeg && self.word_screen_samples.is_some())
    {
      return self.word_screen_source_size(size);
    }
    if owner == RasterOwner::Source
      && self.profile.uses_word_jpeg_sampling()
      && (self.profile.is_word_print() || !self.profile.is_word())
      && format == RasterImageFormat::Jpeg
    {
      // At 29.4 pt Word retains a 112-pixel axis at its source resolution,
      // and reduces a 113-pixel axis to 81 even if the other axis is only 49.
      return self.downsample_axes(size, self.downsample_trigger_px?);
    }
    if owner == RasterOwner::Source
      && (self.profile.is_power_point_screen()
        && matches!(format, RasterImageFormat::Gif | RasterImageFormat::Png)
        || self.profile.is_excel_screen() && format == RasterImageFormat::Png)
    {
      // Screen tests each axis at 150 dpi even for small pictures.
      // Excel uses the same rule for PNGs and alpha DIBs inside EMF.
      return self.downsample_axes(size, self.downsample_trigger_px?);
    }
    self.downsample_size(size)
  }
}

impl ImageSet {
  pub(super) fn observe_emf_bitmap(&mut self, data: &[u8], size_pt: (f32, f32)) {
    let data = self.retain_metafile_stream(data);
    self.observe_emf_source(EmfSource::Image(image_data_key(&data)), size_pt);
  }

  pub(super) fn observe_emf_tile(&mut self, tile: MonoTile, pitch: [f32; 2]) {
    self.observe_emf_source(EmfSource::Brush(tile), pitch.into());
  }

  fn observe_emf_source(&mut self, source: EmfSource, size_pt: (f32, f32)) {
    let displays = self.emf_print_displays.entry(source).or_default();
    RasterDisplay::observe(
      displays,
      RasterDisplay {
        size_pt,
        samples: None,
        source_crop: None,
      },
    );
  }

  fn emf_sample_size(&self, key: EmfSource, size: (f32, f32)) -> (f32, f32) {
    self
      .emf_print_displays
      .get(&key)
      .and_then(|displays| RasterDisplay::smallest_covering(displays, size))
      .map_or(size, |display| display.size_pt)
  }

  pub(super) fn emf_tile_pitch(&self, tile: MonoTile, pitch: [f32; 2]) -> [f32; 2] {
    self
      .emf_sample_size(EmfSource::Brush(tile), pitch.into())
      .into()
  }

  pub(super) fn observe_powerpoint_picture(
    &mut self,
    image: &super::paint::ImageItem<'_>,
    size_pt: (f32, f32),
  ) {
    let content_type = image.content_type.as_deref();
    if size_pt.0 <= 0.0
      || size_pt.1 <= 0.0
      || RasterOwner::from_content_type(content_type) != RasterOwner::Source
      || !matches!(
        raster_format(&image.data, content_type),
        Some(
          RasterImageFormat::Png
            | RasterImageFormat::Jpeg
            | RasterImageFormat::Bmp
            | RasterImageFormat::Gif
        )
      )
    {
      return;
    }
    let displays = self
      .powerpoint_displays
      .entry(PowerPointPictureKey::new(image))
      .or_default();
    // A bigger placement can supply every smaller placement of the same
    // picture, including on preceding slides. Opposing axis sizes stay separate.
    RasterDisplay::observe(
      displays,
      RasterDisplay {
        size_pt,
        samples: None,
        source_crop: None,
      },
    );
  }

  pub(super) fn powerpoint_picture_display_size(
    &self,
    image: &super::paint::ImageItem<'_>,
    size_pt: (f32, f32),
  ) -> (f32, f32) {
    self
      .powerpoint_displays
      .get(&PowerPointPictureKey::new(image))
      .and_then(|displays| RasterDisplay::smallest_covering(displays, size_pt))
      .map_or(size_pt, |display| display.size_pt)
  }

  pub(super) fn observe_excel_picture_display(
    &mut self,
    data: &[u8],
    content_type: Option<&str>,
    options: &PdfOptions,
    display_size_pt: (f32, f32),
    blip_compression_state: BlipCompressionState,
  ) {
    let owner = RasterOwner::from_content_type(content_type);
    if owner != RasterOwner::Source || !RasterExportProfile::from_options(options).is_excel_print()
    {
      return;
    }
    let Some(format @ (RasterImageFormat::Png | RasterImageFormat::Jpeg)) =
      raster_format(data, content_type)
    else {
      return;
    };
    let key = image_data_key(data);
    let (width_pt, height_pt) = display_size_pt;
    if !width_pt.is_finite() || width_pt <= 0.0 || !height_pt.is_finite() || height_pt <= 0.0 {
      return;
    }
    if format == RasterImageFormat::Jpeg {
      self.observe_jpeg_source_display(key, display_size_pt);
      return;
    }
    use std::collections::hash_map::Entry;
    let plan = match self.excel_print_pngs.entry(key) {
      Entry::Occupied(plan) => plan.into_mut(),
      Entry::Vacant(slot) => {
        let Ok(source) = ImageReader::with_format(Cursor::new(data), format).into_dimensions()
        else {
          // The ordinary decode path reports malformed images.
          return;
        };
        slot.insert(ExcelPrintPngPlan {
          source,
          ..Default::default()
        })
      }
    };
    let policy = RasterExportOptions::new(options, width_pt, height_pt)
      .for_owner(owner, width_pt, height_pt)
      .for_source_format(owner, Some(format), width_pt, height_pt)
      .for_blip_compression_state(blip_compression_state);
    plan.observe(policy);
  }

  pub(super) fn plan_excel_screen_pictures(
    &mut self,
    pictures: &[ExcelScreenPicture<'_, '_>],
    options: &PdfOptions,
  ) {
    let mut by_content = HashMap::default();
    let mut cropped = HashSet::default();
    for &(image, size_pt, page_index) in pictures {
      let part = image_data_key(&image.data);
      let state = image.blip_compression_state;
      let key = (part, state);
      if image.crop != ImageCrop::default() {
        cropped.insert(key);
        continue;
      }
      let content_type = image.content_type.as_deref();
      if content_type == Some(EXCEL_CONDITIONAL_ICON_PNG_CONTENT_TYPE) {
        let width = self.excel_icon_widths.entry(part).or_default();
        *width = width.max(size_pt.0);
        continue;
      }
      if RasterOwner::from_content_type(content_type) != RasterOwner::Source {
        continue;
      }
      let Some(format @ (RasterImageFormat::Png | RasterImageFormat::Jpeg)) =
        raster_format(&image.data, content_type)
      else {
        continue;
      };
      let group = if let Some(&group) = self.excel_screen_sources.get(&key) {
        group
      } else {
        // Some producers store identical byte streams in separate parts.
        // Group those streams once per allocation while the bytes are borrowed.
        let source = (image.data.as_ref(), state);
        let group = if let Some(&group) = by_content.get(&source) {
          group
        } else {
          let Ok(dimensions) =
            ImageReader::with_format(Cursor::new(image.data.as_ref()), format).into_dimensions()
          else {
            continue;
          };
          let group = self.excel_screen_displays.len();
          self.excel_screen_displays.push(ExcelScreenPicturePlan {
            source: part,
            dimensions,
            full_resolution: None,
            stretched_displays: HashMap::default(),
          });
          by_content.insert(source, group);
          group
        };
        self.excel_screen_sources.insert(key, group);
        group
      };
      let plan = &mut self.excel_screen_displays[group];
      let (width, height) = size_pt;
      let policy = RasterExportOptions::new(options, width, height)
        .for_source_format(RasterOwner::Source, Some(format), width, height)
        .for_blip_compression_state(state);
      // Excel reuses a source-size bitmap across the workbook. Reduced
      // stretched placements can share a covering surface on the same page,
      // but a different print scale on a later page gets its own samples.
      if policy
        .downsample_source_size(plan.dimensions, format, RasterOwner::Source)
        .is_none()
      {
        plan.full_resolution.get_or_insert(size_pt);
      } else if plan.is_stretched(size_pt) {
        RasterDisplay::observe(
          plan.stretched_displays.entry(page_index).or_default(),
          RasterDisplay {
            size_pt,
            samples: None,
            source_crop: None,
          },
        );
      }
    }
    self
      .excel_screen_sources
      .retain(|key, _| !cropped.contains(key));
  }

  pub(super) fn observe_word_border_tile(
    &mut self,
    page: usize,
    data: &[u8],
    content_type: Option<&str>,
    size: (f32, f32),
  ) {
    if RasterOwner::from_content_type(content_type) != RasterOwner::WordStrokedBorder {
      return;
    }
    // Word reuses an identical colored brush tile on the page. Even a
    // single printer-dot rounding difference between occurrences can
    // change the shared bitmap resolution. The individual rectangles stay
    // independent. Match the encoded source, including its mask and color.
    let tiles = self.word_border_tiles.entry(page).or_default();
    if let Some(extent) = tiles.get_mut(data) {
      extent.0 = extent.0.max(size.0);
      extent.1 = extent.1.max(size.1);
    } else {
      tiles.insert(data.into(), size);
    }
  }

  pub(super) fn observe_word_jpeg_display(
    &mut self,
    data: &[u8],
    content_type: Option<&str>,
    options: &PdfOptions,
    display_size_pt: (f32, f32),
    blip_compression_state: BlipCompressionState,
  ) {
    let owner = RasterOwner::from_content_type(content_type);
    let profile = RasterExportProfile::from_options(options);
    if owner != RasterOwner::Source
      || !profile.is_word()
      || !profile.is_office_screen()
      || blip_compression_state != BlipCompressionState::Print
      || raster_format(data, content_type) != Some(RasterImageFormat::Jpeg)
    {
      return;
    }
    let (width_pt, height_pt) = display_size_pt;
    if !width_pt.is_finite() || width_pt <= 0.0 || !height_pt.is_finite() || height_pt <= 0.0 {
      return;
    }
    self.observe_jpeg_source_display(image_data_key(data), display_size_pt);
  }

  fn observe_jpeg_source_display(&mut self, key: (usize, usize), size_pt: (f32, f32)) {
    self
      .jpeg_source_displays
      .entry(key)
      .and_modify(|display| {
        display.0 = display.0.max(size_pt.0);
        display.1 = display.1.max(size_pt.1);
      })
      .or_insert(size_pt);
  }

  pub(super) fn observe_word_screen_display(
    &mut self,
    data: &[u8],
    content_type: Option<&str>,
    options: &PdfOptions,
    display_size_pt: (f32, f32),
    crop: ImageCrop,
    page_origin: Option<WordPictureOrigin>,
  ) {
    let profile = RasterExportProfile::from_options(options);
    if RasterOwner::from_content_type(content_type) != RasterOwner::Source
      || !profile.is_word()
      || !profile.is_office_screen()
    {
      return;
    }
    let Some(format @ (RasterImageFormat::Png | RasterImageFormat::Jpeg)) =
      raster_format(data, content_type)
    else {
      return;
    };
    let key = image_data_key(data);
    // A cropped source rectangle has a different native identity. Keep the
    // separate JPEG print-state policy if a part also has a non-VML placement.
    let independent = if format == RasterImageFormat::Jpeg {
      crop != ImageCrop::default() || page_origin.as_ref().is_none_or(|p| !p.floating_vml)
    } else {
      [crop.left, crop.top, crop.right, crop.bottom]
        .iter()
        .any(|edge| *edge > 0.0)
    };
    if independent {
      self.word_screen_independent_sources.insert(key);
      self.word_screen_displays.remove(&key);
      return;
    }
    let (width, height) = display_size_pt;
    if self.word_screen_independent_sources.contains(&key)
      || !width.is_finite()
      || !height.is_finite()
      || width <= 0.0
      || height <= 0.0
    {
      return;
    }
    let displays = self.word_screen_displays.entry(key).or_default();
    if displays
      .iter()
      .any(|display| display.covers(display_size_pt))
    {
      return;
    }
    let samples =
      page_origin.and_then(|origin| origin.samples(data, format, display_size_pt, crop));
    if samples.is_none() && format == RasterImageFormat::Jpeg {
      return;
    }
    // Plan before emitting PDF objects so earlier references share a larger
    // surface. Opposing width and height changes stay independent.
    RasterDisplay::observe(
      displays,
      RasterDisplay {
        size_pt: display_size_pt,
        samples,
        source_crop: None,
      },
    );
  }

  pub(super) fn svg(&mut self, data: &[u8]) -> Result<Arc<super::direct_svg::PreparedSvg>> {
    let key = image_data_key(data);
    if let Some(scene) = self.svgs.get(&key) {
      return Ok(scene.clone());
    }
    let scene = Arc::new(super::direct_svg::prepare_svg(data, svg_options(false))?);
    self.svgs.insert(key, scene.clone());
    Ok(scene)
  }

  pub(super) fn rasterized_svg(
    &mut self,
    data: &[u8],
    scene: &super::direct_svg::PreparedSvg,
    options: &PdfOptions,
    display_width_pt: f32,
    display_height_pt: f32,
  ) -> Result<PreparedRasterImage> {
    let (width, height) = svg_raster_dimensions(options, display_width_pt, display_height_pt)?;
    let interpolate =
      RasterExportOptions::new(options, display_width_pt, display_height_pt).allow_interpolation;
    let data_key = image_data_key(data);
    let key = (data_key.0, data_key.1, width, height);
    if let Some(image) = self.svg_rasters.get(&key) {
      return Ok(image.clone());
    }

    let tree = scene.tree();
    let tree_size = tree.size();
    if !tree_size.width().is_finite()
      || !tree_size.height().is_finite()
      || tree_size.width() <= 0.0
      || tree_size.height() <= 0.0
    {
      return Err(PdfError::Image(
        "SVG image has an invalid intrinsic size".to_string(),
      ));
    }
    let pixels = ooxmlsdk_render::svg::rasterize(tree, width, height)
      .ok_or_else(|| PdfError::Image(format!("could not rasterize {width}x{height} SVG image")))?;

    // SVG rasterization returns associated sRGB. PDF embeds independent
    // straight RGB and SMask planes.
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    let mut alpha = Vec::with_capacity(width as usize * height as usize);
    let mut has_transparency = false;
    for pixel in pixels.as_chunks::<4>().0 {
      let a = u16::from(pixel[3]);
      has_transparency |= a != 255;
      for channel in &pixel[..3] {
        let unassociated = (u16::from(*channel) * 255 + a / 2)
          .checked_div(a)
          .unwrap_or_default();
        rgb.push(unassociated.min(255) as u8);
      }
      alpha.push(pixel[3]);
    }
    let image = PreparedRasterImage::new(DirectRasterImage {
      width,
      height,
      color_space: DirectRasterColorSpace::Rgb,
      bits_per_component: 8,
      encoding: DirectRasterEncoding::Sampled {
        pixels: Arc::new(PdfRasterPixels {
          width,
          height,
          rgb,
          alpha: has_transparency.then_some(alpha),
          icc_profile: None,
        }),
      },
      interpolate,
      soft_mask_interpolate: interpolate,
      matte: None,
    });
    self.svg_rasters.insert(key, image.clone());
    Ok(image)
  }

  pub(super) fn office_math_svg(
    &mut self,
    data: &[u8],
  ) -> Result<Arc<super::direct_svg::PreparedOfficeMathSvg>> {
    let key = image_data_key(data);
    if let Some(scene) = self.office_math_svgs.get(&key) {
      return Ok(scene.clone());
    }
    let scene = Arc::new(super::direct_svg::prepare_office_math_svg(
      data,
      svg_options(true),
    )?);
    self.office_math_svgs.insert(key, scene.clone());
    Ok(scene)
  }

  /// Extracted bitmaps and residual WMFs live only for one draw. Give equal
  /// streams a document-lifetime address for the normal raster policy cache.
  pub(super) fn retain_metafile_stream(&mut self, data: &[u8]) -> Arc<[u8]> {
    if let Some(stream) = self.metafile_streams.get(data) {
      return Arc::clone(stream);
    }
    let stream = Arc::<[u8]>::from(data);
    self.metafile_streams.insert(Arc::clone(&stream));
    stream
  }

  pub(super) fn raster_direct(
    &mut self,
    data: &[u8],
    content_type: Option<&str>,
    options: &PdfOptions,
    metafile_render_options: Option<MetafileRasterOptions>,
    display_size_pt: (f32, f32),
    blip_compression_state: BlipCompressionState,
  ) -> Result<PreparedRasterImage> {
    self.raster_direct_for_display(
      data,
      content_type,
      options,
      metafile_render_options,
      RasterDisplay {
        size_pt: display_size_pt,
        samples: None,
        source_crop: None,
      },
      blip_compression_state,
    )
  }

  pub(super) fn cropped_picture_bitmap(
    &mut self,
    data: &[u8],
    content_type: Option<&str>,
    blip_compression_state: BlipCompressionState,
    crop: ImageCrop,
    options: &PdfOptions,
    display_size_pt: (f32, f32),
  ) -> Result<PreparedRasterImage> {
    self.raster_direct_for_display(
      data,
      content_type,
      options,
      None,
      RasterDisplay {
        size_pt: display_size_pt,
        samples: None,
        source_crop: Some(crop),
      },
      blip_compression_state,
    )
  }

  pub(super) fn texture_direct(
    &mut self,
    texture: &TextureFill,
    options: &PdfOptions,
  ) -> Result<PreparedRasterImage> {
    self.raster_direct_for_display(
      &texture.bytes,
      texture.content_type.as_deref(),
      options,
      None,
      RasterDisplay {
        size_pt: (texture.tile_size.width.0, texture.tile_size.height.0),
        samples: texture.raster_sample_size,
        source_crop: None,
      },
      texture.blip_compression_state,
    )
  }

  fn raster_direct_for_display(
    &mut self,
    data: &[u8],
    content_type: Option<&str>,
    options: &PdfOptions,
    metafile_render_options: Option<MetafileRasterOptions>,
    display: RasterDisplay,
    blip_compression_state: BlipCompressionState,
  ) -> Result<PreparedRasterImage> {
    let display_size_pt = display.size_pt;
    if content_type == Some(EXCEL_CONDITIONAL_ICON_PNG_CONTENT_TYPE)
      && options.optimize_for == PdfOptimizeFor::Screen
    {
      return self.excel_screen_icon(data, display_size_pt.0);
    }
    let (mut display_width_pt, mut display_height_pt) = display_size_pt;
    let profile = RasterExportProfile::from_options(options);
    let owner = RasterOwner::for_export(content_type, profile);
    let format = raster_format(data, content_type);
    let mut key = image_data_key(data);
    if owner == RasterOwner::WordStrokedBorder
      && let Some(tiles) = self.word_border_tiles.get(&self.output_page_index)
      && let Some((source, extent)) = tiles.get_key_value(data)
    {
      (display_width_pt, display_height_pt) = *extent;
      key = image_data_key(source);
    }
    // Different metafiles may refer to the same encoded image. Reuse
    // the smallest covering sample grid, preserving opposing stretches.
    if matches!(
      owner,
      RasterOwner::EmfPrintBitmap | RasterOwner::EmfIndexedDib
    ) {
      (display_width_pt, display_height_pt) =
        self.emf_sample_size(EmfSource::Image(key), display_size_pt);
    }
    let mut word_screen_samples = None;
    if owner == RasterOwner::Source
      && profile.is_excel_screen()
      && display.source_crop.is_none()
      && display.samples.is_none()
      && let Some(&group) = self
        .excel_screen_sources
        .get(&(key, blip_compression_state))
    {
      let plan = &self.excel_screen_displays[group];
      key = plan.source;
      (display_width_pt, display_height_pt) =
        plan.display_size(display_size_pt, self.output_page_index);
    }
    if owner == RasterOwner::Source
      && profile.is_word()
      && profile.is_office_screen()
      && matches!(
        format,
        Some(RasterImageFormat::Png | RasterImageFormat::Jpeg)
      )
      && display.source_crop.is_none()
      && let Some(display) = self
        .word_screen_displays
        .get(&key)
        .and_then(|displays| RasterDisplay::smallest_covering(displays, display_size_pt))
    {
      (display_width_pt, display_height_pt) = display.size_pt;
      word_screen_samples = display.samples;
    }
    if owner == RasterOwner::Source
      && format == Some(RasterImageFormat::Jpeg)
      && display.source_crop.is_none()
      && (profile.is_excel_print()
        || profile.is_word()
          && matches!(
            blip_compression_state,
            BlipCompressionState::NotApplicable | BlipCompressionState::Unspecified
          ))
      && let Some(planned_display) = self.jpeg_source_displays.get(&key)
    {
      // Word chooses the largest target surface requested by explicit
      // print-state references to one image part, and an omitted-state
      // reference can reuse that realization. Excel Print shares the largest
      // uncropped realization between worksheets, including source-size JPEGs.
      if planned_display.0 > display_width_pt || planned_display.1 > display_height_pt {
        word_screen_samples = None;
        display_width_pt = display_width_pt.max(planned_display.0);
        display_height_pt = display_height_pt.max(planned_display.1);
      }
    }
    let mut export_options = RasterExportOptions::new(options, display_width_pt, display_height_pt)
      .for_owner(owner, display_width_pt, display_height_pt)
      .for_source_format(owner, format, display_width_pt, display_height_pt)
      .for_blip_compression_state(
        if owner == RasterOwner::Source
          && profile.is_word()
          && format == Some(RasterImageFormat::Gif)
        {
          blip_compression_state
        } else if blip_compression_state == BlipCompressionState::NotApplicable {
          // Only Word GIF realization distinguishes blips from ordinary
          // VML pictures. Other formats share their existing cache.
          BlipCompressionState::Unspecified
        } else {
          blip_compression_state
        },
      );
    export_options.word_screen_samples = word_screen_samples;
    if let Some(samples) = display
      .samples
      .filter(|_| export_options.profile.is_office_fixed_output())
    {
      // Excel chart textures use the chart sample grid and the same JPEG
      // quantization in Screen and Print exports.
      export_options.texture_samples = Some(samples);
      export_options.use_gdiplus_jpeg_resampler = true;
      export_options.jpeg_quality = Some(75);
    }
    if owner == RasterOwner::Source
      && profile.is_excel_print()
      && display.source_crop.is_none()
      && display.samples.is_none()
      && let Some(plan) = self.excel_print_pngs.get(&key)
    {
      export_options = plan.resolve(export_options);
    }
    // Excel Screen reuses the first sampled bitmap. Placement stays per draw.
    let reuse_first_sample =
      profile.is_excel_screen() && content_type == Some(EXCEL_EMF_BITMAP_CONTENT_TYPE);
    if let Some(image) = self.rasters.get(&key).and_then(|images| {
      images.iter().find(|image| {
        image.content_type.as_deref() == content_type
          && image.metafile_render_options == metafile_render_options
          && (image.export_options == export_options
            || reuse_first_sample && image.export_options.profile == profile)
          && image.source_crop == display.source_crop
      })
    }) {
      return Ok(image.image.clone());
    }
    let image = if let Some(crop) = display.source_crop {
      let format = format.ok_or_else(|| PdfError::Image("unknown cropped bitmap format".into()))?;
      export_bitmap_source_crop(data, format, crop, export_options)?
    } else {
      decode_image(data, content_type, export_options, metafile_render_options)?
    };
    self.rasters.entry(key).or_default().push(CachedRaster {
      content_type: content_type.map(str::to_string),
      metafile_render_options,
      export_options,
      source_crop: display.source_crop,
      image: image.clone(),
    });
    Ok(image)
  }

  fn excel_screen_icon(&mut self, data: &[u8], width_pt: f32) -> Result<PreparedRasterImage> {
    // A legend and its data cells can share an icon at different widths.
    // The widest occurrence determines the shared screen bitmap.
    let key = image_data_key(data);
    let width_pt = self
      .excel_icon_widths
      .get(&key)
      .copied()
      .unwrap_or(width_pt);
    if let Some(image) = self.excel_icon_rasters.get(&key) {
      return Ok(image.clone());
    }
    let mut decoded = decode_dynamic_image(data, RasterImageFormat::Png)?;
    let pixels = (width_pt / ooxmlsdk_layout::units::POINTS_PER_CSS_PIXEL).floor() as u32;
    if pixels < 16 {
      decoded.image =
        DynamicImage::ImageRgba8(sample_excel_icon(&decoded.image.to_rgba8(), pixels.max(1)));
    }
    let raster =
      PdfRasterImage::from_dynamic_preserving_hidden_rgb(decoded.image, decoded.icc_profile);
    let image = prepare_sampled_image(raster, false, Some([0.0, 0.0, 0.0]))?;
    self.excel_icon_rasters.insert(key, image.clone());
    Ok(image)
  }
}

fn sample_excel_icon(source: &RgbaImage, pixels: u32) -> RgbaImage {
  // The stock image is already flipped for PDF placement. Excel's
  // bottom-up interpolation treats fully clear source texels as black.
  let scale = source.width() as f32 / pixels as f32;
  let sample = |x, y| source.get_pixel(x, source.height() - y - 1);
  RgbaImage::from_fn(pixels, pixels, |x, y| {
    let sx = x as f32 * scale;
    let sy = (pixels - y - 1) as f32 * scale;
    let left = sx as u32;
    let top = sy as u32;
    let right = (left + 1).min(source.width() - 1);
    let bottom = (top + 1).min(source.height() - 1);
    let fx = sx.fract();
    let fy = sy.fract();
    let samples = [
      (sample(left, top), (1.0 - fx) * (1.0 - fy)),
      (sample(right, top), fx * (1.0 - fy)),
      (sample(left, bottom), (1.0 - fx) * fy),
      (sample(right, bottom), fx * fy),
    ];
    Rgba(std::array::from_fn(|channel| {
      samples
        .iter()
        .filter(|(color, _)| color[3] != 0)
        .map(|(color, weight)| f32::from(color[channel]) * weight)
        .sum::<f32>()
        .round() as u8
    }))
  })
}

fn svg_raster_dimensions(
  options: &PdfOptions,
  display_width_pt: f32,
  display_height_pt: f32,
) -> Result<(u32, u32)> {
  const MAX_SVG_RASTER_DIMENSION: f64 = 16_384.0;
  const MAX_SVG_RASTER_PIXELS: f64 = 16_777_216.0;

  if !display_width_pt.is_finite()
    || !display_height_pt.is_finite()
    || display_width_pt <= 0.0
    || display_height_pt <= 0.0
  {
    return Err(PdfError::Image(
      "SVG image has invalid display dimensions".to_string(),
    ));
  }
  let dpi = match options.optimize_for {
    PdfOptimizeFor::Print => f64::from(ooxmlsdk_layout::units::OFFICE_FIXED_OUTPUT_RASTER_DPI),
    PdfOptimizeFor::Screen => f64::from(ooxmlsdk_layout::units::CSS_PIXELS_PER_INCH),
  };
  let mut width = (f64::from(display_width_pt) * dpi
    / f64::from(ooxmlsdk_layout::units::POINTS_PER_INCH))
  .ceil()
  .clamp(1.0, MAX_SVG_RASTER_DIMENSION);
  let mut height = (f64::from(display_height_pt) * dpi
    / f64::from(ooxmlsdk_layout::units::POINTS_PER_INCH))
  .ceil()
  .clamp(1.0, MAX_SVG_RASTER_DIMENSION);
  let pixels = width * height;
  if pixels > MAX_SVG_RASTER_PIXELS {
    let scale = (MAX_SVG_RASTER_PIXELS / pixels).sqrt();
    width = (width * scale).floor().max(1.0);
    height = (height * scale).floor().max(1.0);
  }
  Ok((width as u32, height as u32))
}

fn svg_options(office_math: bool) -> &'static usvg::Options {
  static IMAGE_OPTIONS: OnceLock<usvg::Options> = OnceLock::new();
  static MATH_OPTIONS: OnceLock<usvg::Options> = OnceLock::new();
  if office_math {
    MATH_OPTIONS.get_or_init(usvg::Options::default)
  } else {
    IMAGE_OPTIONS.get_or_init(|| usvg::Options {
      // Word's package SVG uses Arial 12 when the source omits a font.
      font_family: "Arial".to_owned(),
      ..usvg::Options::default()
    })
  }
}

fn image_data_key(data: &[u8]) -> (usize, usize) {
  // ImageItem owns its Arc-backed bytes for the whole render. Using that stable
  // allocation identity avoids hashing large images on every repeated draw.
  (data.as_ptr() as usize, data.len())
}

fn prepare_metafile_dib(
  data: &[u8],
  export_options: RasterExportOptions,
  masked_dib: bool,
) -> Result<PreparedRasterImage> {
  // The two GDI transfers carry independent planes. Preserve RGB even
  // under a clear bit. Only the stretched EMF pair is resampled for print.
  let image = decode_dynamic_image(data, RasterImageFormat::Png)?.image;
  let rgba = if masked_dib && let Some(size) = export_options.print_bitmap_size(image.dimensions())
  {
    let mut samples = if image.width().max(image.height()) < GDIPLUS_BITMAP_AREA_THRESHOLD {
      resize_gdiplus_bilinear(image.into_rgba8(), size)
    } else {
      resize_for_gdiplus_fixed_area(image, size).into_rgba8()
    };
    for pixel in samples.pixels_mut() {
      pixel[3] = if pixel[3] >= 128 { 255 } else { 0 };
    }
    samples
  } else {
    image.into_rgba8()
  };
  if let Some(quality) = export_options.jpeg_quality {
    let jpeg = encode_office_h2v2_jpeg(&rgba, quality)?;
    if jpeg.len() < deflated_rgb_size(&rgba) {
      if rgba.pixels().any(|p| p[3] != 255) {
        return prepare_encoded_jpeg_image_with_soft_mask(
          jpeg,
          None,
          &rgba,
          export_options.allow_interpolation,
          false,
          None,
        )
        .map(PreparedRasterImage::with_binary_soft_mask);
      }
      return prepare_encoded_jpeg_image(jpeg, None, export_options.allow_interpolation);
    }
  }
  prepare_sampled_image(
    PdfRasterImage::from_dynamic_preserving_hidden_rgb(DynamicImage::ImageRgba8(rgba), None),
    false,
    None,
  )
  .map(PreparedRasterImage::with_binary_soft_mask)
}

fn decode_image(
  data: &[u8],
  content_type: Option<&str>,
  export_options: RasterExportOptions,
  metafile_render_options: Option<MetafileRasterOptions>,
) -> Result<PreparedRasterImage> {
  let owner = RasterOwner::for_export(content_type, export_options.profile);
  if owner == RasterOwner::EmfIndexedDib
    && let Some(native) = NativePng::parse(data)
    && native.color_type == png::ColorType::Indexed
    && matches!(native.bit_depth, png::BitDepth::One | png::BitDepth::Four)
  {
    // PDF viewers sample one-bit indexed images differently from expanded
    // RGB, even when the two streams decode to identical pixel colors.
    let mut native = native;
    let mut target = None;
    if native.bit_depth == png::BitDepth::One && native.palette == [0, 0, 0, 255, 255, 255] {
      native.color_type = png::ColorType::Grayscale;
      target = export_options.print_bitmap_size((native.width, native.height));
    }
    return prepare_native_png_image(data, export_options, Some(native), target);
  }
  if content_type == Some(EXCEL_MONOCHROME_CONTROL_CONTENT_TYPE)
    && (export_options.profile.is_excel_print() || export_options.profile.is_excel_screen())
    && let Some(native) = NativePng::parse(data)
    && native.color_type == png::ColorType::Grayscale
    && native.bit_depth == png::BitDepth::One
  {
    // The control painter has already sampled this at 600/300 dpi.
    // Preserve its one-bit plane through the PDF PNG predictor.
    return prepare_native_png_image(data, export_options, Some(native), None);
  }
  if owner == RasterOwner::PowerPointGrayMetafileDib {
    // The WMF carries the original grayscale samples independently from
    // the preview's scale. Screen trials JPEG against expanded RGB;
    // Print emits its source component plane with Flate.
    let gray = decode_dynamic_image(data, RasterImageFormat::Png)?
      .image
      .into_luma8();
    if export_options.profile.is_power_point_screen()
      && let Some(quality) = export_options.jpeg_quality
      && let Some(jpeg) = encode_office_screen_gray_jpeg(&gray, quality, 92)?
    {
      return prepare_encoded_jpeg_image(jpeg, None, false);
    }
    return prepare_flate_gray_samples(&gray);
  }
  let masked_dib =
    owner == RasterOwner::EmfPrintBitmap && content_type == Some(EMF_MASKED_DIB_CONTENT_TYPE);
  if owner == RasterOwner::PowerPointMetafileDib || masked_dib {
    if !export_options.profile.is_office_fixed_output() {
      return decode_image(
        data,
        Some("image/png"),
        export_options,
        metafile_render_options,
      );
    }
    return prepare_metafile_dib(data, export_options, masked_dib);
  }
  if matches!(
    owner,
    RasterOwner::OfficeChartMarker
      | RasterOwner::ExcelOleBitmap
      | RasterOwner::OfficeBlackMattedPng
      | RasterOwner::ExcelPrinterBitmap
      | RasterOwner::ExcelSparkline
  ) {
    // The worksheet and chart surfaces pair a black-matted color plane with
    // independent A8 coverage. Stock cell icons retain their authored RGB.
    let decoded = decode_dynamic_image(data, RasterImageFormat::Png)?;
    let matte = Some([0.0, 0.0, 0.0]);
    let raster = if matches!(
      owner,
      RasterOwner::OfficeBlackMattedPng | RasterOwner::ExcelPrinterBitmap
    ) {
      if owner == RasterOwner::ExcelPrinterBitmap
        && (export_options.profile.is_excel_print() || export_options.profile.is_excel_screen())
        && let Some(quality) = export_options.jpeg_quality
      {
        let associated = decoded.image.to_rgba8();
        // Grayscale print surfaces compare the two compressed streams
        // directly. Their RGB histogram always fits in 256 entries.
        let palette = content_type == Some(EXCEL_METAFILE_EFFECT_BITMAP_CONTENT_TYPE)
          && office_top_256_palette_gate_from_metrics(office_rgb_histogram_metrics_from_pixels(
            associated
              .pixels()
              .filter(|p| p[3] != 0)
              .map(|p| [p[0], p[1], p[2]]),
          ));
        let jpeg = (!palette)
          .then(|| encode_office_h2v2_jpeg(&associated, quality))
          .transpose()?;
        if let Some(jpeg) = jpeg
          && jpeg.len() < deflated_rgb_size(&associated)
        {
          return prepare_encoded_jpeg_image_with_soft_mask(
            jpeg,
            decoded.icc_profile,
            &associated,
            export_options.allow_interpolation,
            false,
            matte,
          );
        }
      }
      PdfRasterImage::from_dynamic_preserving_hidden_rgb(decoded.image, decoded.icc_profile)
    } else {
      let mut associated = apply_black_matte(&decoded.image.to_rgba8());
      // Excel's OLE preview stores white behind fully transparent samples.
      let preserve_hidden_rgb = owner == RasterOwner::ExcelOleBitmap;
      if preserve_hidden_rgb {
        for pixel in associated.pixels_mut().filter(|p| p[3] == 0) {
          *pixel = Rgba([255, 255, 255, 0]);
        }
      }
      if owner == RasterOwner::ExcelSparkline
        && export_options.profile.is_excel_screen()
        && let Some(quality) = export_options.jpeg_quality
      {
        // Compare the final color streams. The independent coverage plane
        // keeps its sampling even when the DCT color plane interpolates.
        let jpeg = encode_office_h2v2_jpeg(&associated, quality)?;
        if jpeg.len() < deflated_rgb_size(&associated) {
          return prepare_encoded_jpeg_image_with_soft_mask(
            jpeg,
            decoded.icc_profile,
            &associated,
            export_options.allow_interpolation,
            false,
            matte,
          );
        }
      }
      PdfRasterImage::from_dynamic_with_icc_and_hidden_rgb(
        DynamicImage::ImageRgba8(associated),
        decoded.icc_profile,
        (!preserve_hidden_rgb).then_some([0; 3]),
      )
    };
    return prepare_sampled_image(raster, false, matte);
  }
  if owner == RasterOwner::WordChart3d {
    let mut raster = decode_dynamic_image(data, RasterImageFormat::Png)?;
    if let Some(payload) = png_chunk_data(data, *b"oxCg")
      && let Ok(payload) = <&[u8; 8]>::try_from(payload)
    {
      let width = u32::from_be_bytes(payload[..4].try_into().expect("four-byte width"));
      let height = u32::from_be_bytes(payload[4..].try_into().expect("four-byte height"));
      if width > 0
        && height > 0
        && u64::from(width) * u64::from(height) <= 16_000_000
        && (width, height) != raster.image.dimensions()
      {
        // Office resolves the 200-DPI chart surface onto the configured
        // canvas allocation. Its pixel count includes the device-grid phase
        // and cannot be recovered from the shortened PDF image matrix.
        raster.image = resize_for_word_screen_bitmap(raster.image, (width, height));
      }
    }
    return export_decoded_image(
      raster,
      RasterImageFormat::Png,
      export_options.without_downsampling(),
      owner,
    );
  }
  let powerpoint_text_scene = content_type
    .is_some_and(|ty| ty.eq_ignore_ascii_case("application/vnd.ooxmlsdk.powerpoint-text-3d+png"));
  let powerpoint_shape_overlay = content_type == Some(POWERPOINT_SHAPE_OVERLAY_BITMAP_CONTENT_TYPE);
  if powerpoint_text_scene
    && matches!(
      export_options.profile,
      RasterExportProfile::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Pptx,
        ..
      }
    )
  {
    let mut raster = decode_dynamic_image(data, RasterImageFormat::Png)?;
    if let Some(size) = export_options.downsample_size(raster.image.dimensions()) {
      // A small glyph surface arrives at printer density. Reduce its color
      // and coverage together before selecting the final representation.
      raster.image = resize_for_word_screen_bitmap(raster.image, size);
    }
    if export_options.profile.is_power_point_screen() {
      return export_decoded_image(
        raster,
        RasterImageFormat::Png,
        export_options.without_downsampling(),
        RasterOwner::PowerPointStatic3d,
      );
    }
    return prepare_completed_scene_image(raster, export_options, true);
  }
  if powerpoint_text_scene
    || powerpoint_shape_overlay
    || content_type
      .is_some_and(|ty| ty.eq_ignore_ascii_case("application/vnd.ooxmlsdk.powerpoint-scene+png"))
  {
    // The completed scene is already at the configured output density.
    // PowerPoint stores independent A8 and black-associated RGB;
    // lossless surfaces disable interpolation, textured ones may select DCT.
    return prepare_completed_scene_image(
      decode_dynamic_image(data, RasterImageFormat::Png)?,
      RasterExportOptions {
        allow_interpolation: export_options.allow_interpolation && !powerpoint_shape_overlay,
        ..export_options
      },
      powerpoint_text_scene && export_options.profile.is_excel_print(),
    );
  }
  if owner == RasterOwner::PowerPointStatic3d {
    // Layout has already realized the configured scene grid. Transparent
    // working padding is not source-picture content and must not drive a
    // second resample or the color classifier.
    return export_decoded_image(
      decode_dynamic_image(data, RasterImageFormat::Png)?,
      RasterImageFormat::Png,
      export_options.without_downsampling(),
      owner,
    );
  }
  if owner == RasterOwner::MaterializedSourceRectangleCrop {
    // Materializing srcRect chooses the visible source pixels; it does not
    // establish the final fixed-output grid. Native Word Screen controls with
    // cropped JPEG/PNG, with and without luminance effects, still reduce a
    // high-density rectangle through the ordinary source-bitmap policy.
    // That policy retains low-density rectangles. Other owners/profiles keep
    // their independently established native-count contract.
    let (export_options, owner) =
      if export_options.profile.is_word() && export_options.profile.is_office_screen() {
        (export_options, RasterOwner::Source)
      } else {
        (export_options.without_downsampling(), owner)
      };
    return export_decoded_image(
      decode_dynamic_image(data, RasterImageFormat::Png)?,
      RasterImageFormat::Png,
      export_options,
      owner,
    );
  }

  if owner == RasterOwner::WordShapeStory {
    return export_wordprocessing_shape_story_image(
      decode_dynamic_image(data, RasterImageFormat::Png)?,
      export_options,
    );
  }

  if matches!(
    owner,
    RasterOwner::WordGroupGlow | RasterOwner::WordShapeGlow | RasterOwner::WordShapeShadow
  ) {
    return export_wordprocessing_black_matte_effect_image(decode_dynamic_image(
      data,
      RasterImageFormat::Png,
    )?);
  }

  if owner == RasterOwner::WordLockedCanvas {
    return export_wordprocessing_locked_canvas_image(
      decode_dynamic_image(data, RasterImageFormat::Png)?,
      export_options,
    );
  }
  if owner == RasterOwner::WordLockedCanvasDevice {
    return export_wordprocessing_locked_canvas_device_image(
      decode_dynamic_image(data, RasterImageFormat::Png)?,
      export_options,
    );
  }

  if owner == RasterOwner::WordStatic3d {
    let raster = decode_dynamic_image(data, RasterImageFormat::Png)?;
    if export_options.profile.is_office_fixed_output()
      && let Some(size) = decode_wordprocessing_static_3d_output_size(data)
    {
      return export_wordprocessing_static_3d_reference_image(raster, export_options, size);
    }
    let layers = decode_wordprocessing_static_3d_layers(data);
    return export_wordprocessing_static_3d_image(raster, export_options, layers);
  }

  if owner == RasterOwner::WordShapeSoftEdge {
    // Soft edges keep the completed grid, independent A8 plane and no
    // interpolation. Word Print trials the straight colors before applying
    // the black matte. Screen compares the associated color streams.
    return prepare_completed_scene_image(
      decode_dynamic_image(data, RasterImageFormat::Png)?,
      RasterExportOptions {
        allow_interpolation: false,
        ..export_options
      },
      export_options.profile.is_word() && !export_options.profile.is_office_screen(),
    );
  }

  if matches!(
    owner,
    RasterOwner::WordStrokedBorder | RasterOwner::WordWaveBorder
  ) {
    let raster = decode_dynamic_image(data, RasterImageFormat::Png)?;
    let source = raster.image.to_rgba8();
    let wave_dpi = (owner == RasterOwner::WordWaveBorder)
      .then(|| export_options.profile.word_bitmap_dpi())
      .flatten();
    let sampled = if let Some(dpi) = wave_dpi {
      // A wave bitmap keeps its nominal printer-dot extent at every page
      // position. The same full period at six indents exports at 8 × 4
      // (Screen) or 16 × 8 (Print), including fractional device placements.
      let samples = |dots: u32| ((u64::from(dots) * u64::from(dpi) / 600) as u32).max(1);
      sample_word_stroked_border(&source, samples(source.width()), samples(source.height()))
    } else if let Some(size) = export_options.stroked_border_size {
      let (width, height) = size.pixels(source.dimensions());
      sample_word_stroked_border(&source, width, height)
    } else if let Some(limit) = export_options.max_size_px {
      let (width, height) = limit.pixels();
      let width = (width as u32).clamp(1, source.width());
      let height = (height as u32).clamp(1, source.height());
      sample_word_stroked_border(&source, width, height)
    } else {
      source
    };
    return prepare_sampled_image(
      PdfRasterImage::from_dynamic_preserving_hidden_rgb(
        DynamicImage::ImageRgba8(sampled),
        raster.icc_profile,
      ),
      false,
      None,
    );
  }

  if matches!(
    owner,
    RasterOwner::WordShapeStoryPaint | RasterOwner::WordTableBorder
  ) {
    let data = if owner == RasterOwner::WordTableBorder && export_options.profile.is_office_screen()
    {
      png_chunk_data(data, *b"oxDr").unwrap_or(data)
    } else {
      data
    };
    let raster = decode_dynamic_image(data, RasterImageFormat::Png)?;
    return prepare_sampled_image(
      PdfRasterImage::from_dynamic_preserving_hidden_rgb(raster.image, raster.icc_profile),
      false,
      None,
    );
  }

  let replay = metafile_render_options
    .map(|opts| opts.replay)
    .unwrap_or_default();
  if let Some(raster) = emfsdk_render::render_metafile(data, content_type, replay)
    .map_err(|err| PdfError::Image(format!("failed to decode EMF/WMF image: {err}")))?
  {
    use emfsdk::EmbeddedBitmapFormat;
    use emfsdk_render::MetafileRaster;
    let crop = metafile_render_options.and_then(|opts| opts.crop);
    let pixels = |image: DynamicImage, profile| {
      let image = match crop {
        Some([x, y, w, h]) => image.crop_imm(x, y, w, h),
        None => image,
      };
      PdfRasterImage::from_dynamic_with_icc(image, profile)
    };
    let image = match raster {
      MetafileRaster::Embedded {
        format: EmbeddedBitmapFormat::Jpeg,
        data,
      } => {
        if export_options.use_lossless_compression || export_options.jpeg_quality.is_some() {
          return export_decoded_image(
            decode_dynamic_image(data, RasterImageFormat::Jpeg)?,
            RasterImageFormat::Jpeg,
            export_options.for_raster_format(RasterImageFormat::Jpeg, RasterOwner::MetafilePreview),
            RasterOwner::MetafilePreview,
          );
        }
        return prepare_native_jpeg_image(data.to_vec(), export_options.allow_interpolation);
      }
      MetafileRaster::Embedded {
        format: EmbeddedBitmapFormat::Png,
        data,
      } => {
        if crop.is_some() {
          let bitmap = decode_dynamic_image(data, RasterImageFormat::Png)?;
          pixels(bitmap.image, bitmap.icc_profile)
        } else {
          decode_png_relaxed(data)
            .map_err(|err| PdfError::Image(format!("failed to decode EMF/WMF PNG: {err}")))?
        }
      }
      MetafileRaster::Rgb(rgb) => pixels(DynamicImage::ImageRgb8(rgb), None),
      MetafileRaster::Rgba(rgba) => pixels(DynamicImage::ImageRgba8(rgba), None),
    };
    // Keep the completed device grid and its independent soft mask.
    let use_preview_codec = match export_options.profile {
      RasterExportProfile::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Docx,
        ..
      } => emfsdk::emf::looks_like_emf(data),
      RasterExportProfile::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Xlsx,
        ..
      } => metafile_render_options.is_some_and(|options| options.excel_vml_control),
      _ => false,
    };
    return prepare_metafile_preview(image, export_options, use_preview_codec);
  }

  let format = raster_format(data, content_type);

  if let Some(format) = format {
    let format_export_options = export_options.for_raster_format(format, owner);
    let metadata = raster_metadata(data, format)?;
    let plan = RasterPlan::new(format, metadata, owner, format_export_options);
    match plan.realization {
      RasterRealization::Decoded => {
        let mut raster = if format == RasterImageFormat::Jpeg
          && (format_export_options.use_gdiplus_jpeg_resampler
            || (format_export_options.profile.is_word()
              && direct_jpeg_metadata(data)
                .is_ok_and(|metadata| metadata.color_space == DirectRasterColorSpace::Gray)))
        {
          decode_gdiplus_jpeg(data)?
        } else if owner == RasterOwner::Source
          && format == RasterImageFormat::Png
          && format_export_options.profile.is_power_point()
          && let Some(image) = ooxmlsdk_layout::render::png::powerpoint_rgb(data)
        {
          DecodedRasterImage {
            image: DynamicImage::ImageRgb8(image),
            icc_profile: None,
            jpeg_has_real_physical_resolution: false,
          }
        } else {
          decode_dynamic_image(data, format)?
        };
        if owner == RasterOwner::Source
          && format == RasterImageFormat::Png
          && (format_export_options.profile.is_word_print()
            || format_export_options.profile.is_power_point_print())
        {
          // Word and PowerPoint Print emit decoded source PNG color planes
          // as DeviceRGB. The profile-only controls preserve RGB and mask
          // samples at both retained and reduced resolution.
          raster.icc_profile = None;
        }
        if owner == RasterOwner::Source
          && format_export_options.profile.is_word()
          && format_export_options.profile.is_office_screen()
          && metadata.and_then(|value| value.png).is_some_and(|png| {
            png.grayscale_palette && !png.has_transparency && png.bit_depth != png::BitDepth::One
          })
          && let Some(size) =
            format_export_options.downsample_source_size(raster.image.dimensions(), format, owner)
        {
          return prepare_word_screen_gray_palette(raster.image, size, format_export_options);
        }
        // PNG grayscale below eight bits also decodes to L8. Keep its
        // separate monochrome owner by checking the authored sample model.
        if owner == RasterOwner::EmfPrintBitmap
          && format == RasterImageFormat::Png
          && metadata
            .and_then(|m| m.png)
            .is_some_and(|p| p.color_type == png::ColorType::Indexed && !p.has_transparency)
          && let Some((w, h)) = format_export_options.print_bitmap_size(raster.image.dimensions())
          && (w == raster.image.width() || h == raster.image.height())
        {
          return export_office_print_rgb_image(raster, format_export_options, 0, false);
        }
        // GDI+ expands grayscale + alpha into ARGB before classifying
        // a bitmap drawn from an EMF+ image object.
        if owner == RasterOwner::EmfPrintBitmap && raster.image.color() == image::ColorType::La8 {
          raster.image = DynamicImage::ImageRgba8(raster.image.into_rgba8());
        }
        let opaque_gray8_png = raster.image.color() == image::ColorType::L8
          && metadata.and_then(|value| value.png).is_some_and(|png| {
            png.color_type == png::ColorType::Grayscale
              && png.bit_depth == png::BitDepth::Eight
              && !png.has_transparency
          });
        if matches!(owner, RasterOwner::Source | RasterOwner::EmfPrintBitmap)
          && (owner == RasterOwner::EmfPrintBitmap
            || format_export_options.profile.is_word_print()
            || (format == RasterImageFormat::Png
              && format_export_options.profile.is_power_point_print()))
          && should_try_jpeg(format, format_export_options, owner)
          && (matches!(
            raster.image.color(),
            image::ColorType::Rgb8 | image::ColorType::Rgba8
          ) || opaque_gray8_png)
          && metadata.is_some_and(|value| value.orientation == Orientation::NoTransforms)
        {
          let target_size =
            format_export_options.downsample_source_size(raster.image.dimensions(), format, owner);
          let trial_metadata_bytes = match (format, target_size, raster.image.color()) {
            // Word classifies the realized bitmap, including a reduced PNG,
            // with the same Print score and bounded compression estimate.
            // Bitmap(Image,width,height) creates a surface without source
            // properties, so its JPEG trial has no source Exif overhead.
            // Native sRGB/plain PNG pairs retain identical decisions/pixels.
            (
              RasterImageFormat::Png,
              Some(_),
              image::ColorType::L8 | image::ColorType::Rgb8 | image::ColorType::Rgba8,
            ) => Some(0),
            (_, None, image::ColorType::L8 | image::ColorType::Rgb8) => {
              word_print_codec::trial_metadata_size(data, format)
            }
            (RasterImageFormat::Png, None, image::ColorType::Rgba8)
              if metadata.and_then(|value| value.png).is_some_and(|png| {
                png.bit_depth == png::BitDepth::Eight
                  && (png.color_type == png::ColorType::Rgba
                    || (owner == RasterOwner::EmfPrintBitmap
                      && matches!(
                        png.color_type,
                        png::ColorType::GrayscaleAlpha | png::ColorType::Indexed
                      ))
                    || (format_export_options.profile.is_power_point_print()
                      && png.color_type == png::ColorType::Rgb
                      && png.has_transparency))
              }) =>
            {
              // PowerPoint also decodes RGB with a transparent color key
              // into the same straight RGBA classifier input. Below
              // the 64 KiB trial boundary, even a PNG with unrecognized text
              // properties has a definite choice before metadata is counted.
              if word_print_codec::below_trial_size(raster.image.dimensions()) {
                Some(0)
              } else if owner == RasterOwner::EmfPrintBitmap {
                word_print_codec::png_trial_metadata_size(data, true).or(Some(0))
              } else if format_export_options.profile.is_power_point_print() {
                word_print_codec::png_trial_metadata_size(data, true)
              } else {
                word_print_codec::trial_metadata_size(data, format)
              }
            }
            _ => None,
          };
          if let Some(trial_metadata_bytes) = trial_metadata_bytes {
            if let Some(target_size) = target_size {
              raster.image = resize_for_gdiplus_argb_bitmap(raster.image, target_size);
            }
            return export_office_print_rgb_image(
              raster,
              format_export_options,
              trial_metadata_bytes,
              target_size.is_none() && content_type == Some(EMF_ALPHA_BLEND_CONTENT_TYPE),
            );
          }
        }
        let target_size = if owner == RasterOwner::Source
          && format == RasterImageFormat::Tiff
          && format_export_options.profile.is_word()
          && format_export_options.profile.is_office_screen()
          && metadata.is_some_and(|value| {
            value.original_color_type == image::ExtendedColorType::Rgb8
              && value.orientation == Orientation::NoTransforms
          }) {
          // Native same-pixel TIFF/PNG controls share independent 150-DPI
          // axis triggers, including sources smaller than 50 pixels. TIFF
          // monochrome controls have a separate density policy; decoded L8
          // alone cannot distinguish an authored one-bit source from Gray8.
          format_export_options.word_screen_source_size(raster.image.dimensions())
        } else {
          format_export_options.downsample_source_size(raster.image.dimensions(), format, owner)
        };
        return export_decoded_image_with_target_size(
          raster,
          format,
          format_export_options,
          owner,
          target_size,
          Some(data),
        );
      }
      RasterRealization::NativeJpeg => {
        if let Ok(image) =
          prepare_native_jpeg_image(data.to_vec(), format_export_options.allow_interpolation)
        {
          // Preserve the native ICC profile and compressed JPEG stream.
          return Ok(image);
        }
      }
      RasterRealization::NativePng | RasterRealization::ReducedGrayPng(_) => {
        let native = format_export_options
          .profile
          .is_office_fixed_output()
          .then(|| NativePng::parse(data))
          .flatten();
        let target = match plan.realization {
          RasterRealization::ReducedGrayPng(size) => Some(size),
          _ => None,
        };
        if let Ok(image) = prepare_native_png_image(data, format_export_options, native, target) {
          return Ok(image);
        }
      }
    }
  }
  if matches!(format, Some(RasterImageFormat::Png))
    && let Ok(image) = decode_png_relaxed(data)
  {
    return prepare_sampled_image(image, false, None);
  }

  let format = format.ok_or_else(|| PdfError::Image("unknown raster image format".to_string()))?;
  let raster = decode_dynamic_image(data, format)?;
  export_decoded_image(
    raster,
    format,
    export_options.for_raster_format(format, RasterOwner::Source),
    RasterOwner::Source,
  )
}

fn sample_word_stroked_border(
  source: &image::RgbaImage,
  width: u32,
  height: u32,
) -> image::RgbaImage {
  // Word filters the 600-DPI cosmetic pen, then quantizes its coverage to
  // one bit. Native Screen/Print phase controls distinguish this from nearest
  // sampling: both neighbours survive an exact half sample. Integer weights
  // preserve that inclusive 50% threshold without floating-point tie drift.
  image::RgbaImage::from_fn(width, height, |x, y| {
    let sx = u64::from(x) * u64::from(source.width());
    let sy = u64::from(y) * u64::from(source.height());
    let w = u64::from(width);
    let h = u64::from(height);
    let fx = sx % w;
    let fy = sy % h;
    let x0 = (sx / w) as u32;
    let y0 = (sy / h) as u32;
    let x1 = (x0 + 1).min(source.width() - 1);
    let y1 = (y0 + 1).min(source.height() - 1);
    let mut pixel = *source.get_pixel(x0, y0);
    let alpha = |x, y| u64::from(source.get_pixel(x, y)[3]);
    let coverage = (h - fy) * ((w - fx) * alpha(x0, y0) + fx * alpha(x1, y0))
      + fy * ((w - fx) * alpha(x0, y1) + fx * alpha(x1, y1));
    pixel[3] = if coverage * 2 >= 255 * w * h { 255 } else { 0 };
    pixel
  })
}

fn raster_interpolation(format: RasterImageFormat, export_options: RasterExportOptions) -> bool {
  // Word's fixed-format output marks photographic JPEG XObjects for smooth
  // interpolation while leaving lossless pixel graphics such as PNG
  // placeholders un-interpolated. Make that choice explicit instead of
  // inheriting one blanket backend default for every raster format.
  format == RasterImageFormat::Jpeg && export_options.allow_interpolation
}

fn prepare_metafile_preview(
  mut image: PdfRasterImage,
  export_options: RasterExportOptions,
  use_preview_codec: bool,
) -> Result<PreparedRasterImage> {
  let associate_with_black =
    export_options.profile.is_office_fixed_output() && image.pixels.alpha.is_some();
  if associate_with_black {
    let mut pixels = Arc::unwrap_or_clone(image.pixels);
    if let Some(alpha) = &pixels.alpha {
      for (rgb, alpha) in pixels.rgb.as_chunks_mut::<3>().0.iter_mut().zip(alpha) {
        for channel in rgb {
          *channel = ((u16::from(*channel) * u16::from(*alpha) + 127) / 255) as u8;
        }
      }
    }
    image.pixels = Arc::new(pixels);
  }
  let word_screen = export_options.profile.is_word() && export_options.profile.is_office_screen();
  let print_preview = (export_options.profile.is_power_point()
    || (export_options.profile.is_word() && use_preview_codec))
    && !export_options.profile.is_office_screen();
  if (word_screen || print_preview || use_preview_codec)
    && !export_options.use_lossless_compression
    && let Some(quality) = export_options.jpeg_quality
  {
    let pixels = &image.pixels;
    let raw_bytes = u64::from(pixels.width) * u64::from(pixels.height) * 3;
    // The native wrapper rejects surfaces smaller than the JPEG header.
    if raw_bytes >= OFFICE_MIN_JPEG_SOURCE_BYTES {
      let rgba = image::RgbaImage::from_fn(pixels.width, pixels.height, |x, y| {
        let index = (y as usize * pixels.width as usize + x as usize) * 3;
        Rgba([
          pixels.rgb[index],
          pixels.rgb[index + 1],
          pixels.rgb[index + 2],
          255,
        ])
      });
      let jpeg_limit = if print_preview {
        // Office Print classifies completed OLE previews and ordinary
        // metafiles using the bounded BGR estimate on the associated plane.
        word_print_codec::select(&rgba).jpeg_limit()
      } else {
        let estimated_photographic = raw_bytes > 128 * 1024
          && word_print_codec::estimated_lossless_size(&rgba)
            .is_some_and(|estimate| estimate as f32 > raw_bytes as f32 * 0.2);
        // The generated bitmap has no authored PNG's Exif overhead. Compare
        // with the BGR scanline trial used by the fixed-output host.
        Some(if estimated_photographic {
          usize::MAX
        } else {
          office_png_trial_deflate_size(&rgba).unwrap_or(usize::MAX)
        })
      };
      if let Some(limit) = jpeg_limit {
        let jpeg = encode_office_h2v2_jpeg(&rgba, quality)?;
        if jpeg.len() < limit {
          let pixels = Arc::unwrap_or_clone(image.pixels);
          let direct = DirectRasterImage {
            width: pixels.width,
            height: pixels.height,
            color_space: DirectRasterColorSpace::Rgb,
            bits_per_component: 8,
            encoding: DirectRasterEncoding::Dct {
              data: jpeg.into(),
              icc_profile: pixels.icc_profile.map(Into::into),
              invert_cmyk: false,
              alpha: pixels.alpha.map(Into::into),
            },
            interpolate: export_options.allow_interpolation,
            soft_mask_interpolate: false,
            matte: associate_with_black.then_some([0.0; 3]),
          };
          return Ok(PreparedRasterImage::new(direct));
        }
      }
    }
  }
  prepare_sampled_image(image, false, associate_with_black.then_some([0.0; 3]))
}

fn raster_compression_change_requested(
  format: RasterImageFormat,
  export_options: RasterExportOptions,
  owner: RasterOwner,
) -> bool {
  (format == RasterImageFormat::Jpeg && export_options.use_lossless_compression)
    || should_try_jpeg(format, export_options, owner)
}

fn should_try_jpeg(
  format: RasterImageFormat,
  export_options: RasterExportOptions,
  owner: RasterOwner,
) -> bool {
  let has_jpeg_profile =
    !export_options.use_lossless_compression && export_options.jpeg_quality.is_some();
  if !has_jpeg_profile {
    return false;
  }

  match export_options.profile {
    RasterExportProfile::Requested => true,
    RasterExportProfile::MicrosoftOfficeFixedOutput { .. } => match owner {
      // Office owns the decoded representation for ordinary sources which
      // were not selected by the native-image plan. Controlled opaque,
      // transparent, physical-resolution, and no-resolution PNG matrices all
      // use the same content-sensitive JPEG-versus-Flate comparison.
      RasterOwner::Source
      | RasterOwner::EmfPrintBitmap
      | RasterOwner::ExcelPictureEffect
      | RasterOwner::WordChart3d
      | RasterOwner::MaterializedSourceRectangleCrop
      | RasterOwner::PowerPointMetafileDib
      | RasterOwner::PowerPointStatic3d => true,
      // Completed metafile surfaces select their own encoding in
      // prepare_metafile_preview. An existing JPEG uses this source plan.
      RasterOwner::MetafilePreview => format == RasterImageFormat::Jpeg,
      RasterOwner::WordGroupGlow
      | RasterOwner::OfficeChartMarker
      | RasterOwner::ExcelOleBitmap
      | RasterOwner::OfficeBlackMattedPng
      | RasterOwner::EmfIndexedDib
      | RasterOwner::ExcelPrinterBitmap
      | RasterOwner::ExcelSparkline
      | RasterOwner::WordShapeGlow
      | RasterOwner::WordShapeShadow
      | RasterOwner::WordLockedCanvas
      | RasterOwner::WordLockedCanvasDevice
      | RasterOwner::WordShapeStory
      | RasterOwner::WordShapeStoryPaint
      | RasterOwner::WordShapeSoftEdge
      | RasterOwner::WordStatic3d
      | RasterOwner::PowerPointGrayMetafileDib
      | RasterOwner::WordTableBorder
      | RasterOwner::WordStrokedBorder
      | RasterOwner::WordWaveBorder => false,
    },
  }
}

#[derive(Clone, Copy, Debug)]
struct RasterMetadata {
  original_color_type: image::ExtendedColorType,
  size: (u32, u32),
  orientation: Orientation,
  png: Option<PngMetadata>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PngMetadata {
  color_type: png::ColorType,
  bit_depth: png::BitDepth,
  has_transparency: bool,
  has_real_physical_resolution: bool,
  grayscale_palette: bool,
}

impl PngMetadata {
  fn is_opaque_one_bit_indexed(self) -> bool {
    self.color_type == png::ColorType::Indexed
      && self.bit_depth == png::BitDepth::One
      && !self.has_transparency
  }

  fn is_proven_office_native_indexed(self) -> bool {
    self.is_opaque_one_bit_indexed() && self.has_real_physical_resolution
  }

  fn keep_indexed_samples(
    self,
    source: (u32, u32),
    target: Option<(u32, u32)>,
    allow_eight_bit: bool,
  ) -> bool {
    if self.color_type != png::ColorType::Indexed || self.has_transparency || self.grayscale_palette
    {
      return false;
    }
    // Compare the indexed plane and its RGBQUAD table with the reduced
    // 32-bit bitmap. A 260x114 source in Word Screen reduces to 132x58 at
    // 51% and stays indexed at 51.5%, independently of pHYs and gAMA.
    let (pixels_per_word, palette_slots) = match self.bit_depth {
      png::BitDepth::Four => (8, 16),
      png::BitDepth::Eight if allow_eight_bit => (4, 256),
      _ => return false,
    };
    target.is_none_or(|(width, height)| {
      let source_pixels = u64::from(source.0) * u64::from(source.1);
      let target_pixels = u64::from(width) * u64::from(height);
      target_pixels > source_pixels / pixels_per_word + palette_slots
    })
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct JpegMetadata {
  density_unit: u8,
  density_x: u16,
  density_y: u16,
}

impl JpegMetadata {
  fn has_real_physical_resolution(self) -> bool {
    matches!(self.density_unit, 1 | 2) && self.density_x != 0 && self.density_y != 0
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RasterRealization {
  NativeJpeg,
  NativePng,
  ReducedGrayPng((u32, u32)),
  Decoded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RasterPlan {
  realization: RasterRealization,
}

impl RasterPlan {
  fn new(
    format: RasterImageFormat,
    metadata: Option<RasterMetadata>,
    owner: RasterOwner,
    export_options: RasterExportOptions,
  ) -> Self {
    let needs_orientation =
      metadata.is_some_and(|value| value.orientation != Orientation::NoTransforms);
    if !needs_orientation
      && owner == RasterOwner::Source
      && export_options.profile.is_word()
      && let Some(metadata) = metadata
      && metadata.png.is_some_and(|png| {
        png.color_type == png::ColorType::Grayscale
          && png.bit_depth == png::BitDepth::One
          && !png.has_transparency
      })
    {
      return Self {
        realization: export_options
          .word_one_bit_grayscale_size(metadata.size)
          .map_or(
            RasterRealization::NativePng,
            RasterRealization::ReducedGrayPng,
          ),
      };
    }
    let target =
      metadata.and_then(|value| export_options.downsample_source_size(value.size, format, owner));

    // Excel Print also compares storage costs. The 4-bit and 8-bit
    // controls switch independently at the packed surface thresholds,
    // while a 2-bit palette is always expanded when reduced.
    let profile = export_options.profile;
    let office_native_png = owner == RasterOwner::Source
      && profile.is_office_fixed_output()
      && metadata.is_some_and(|value| {
        value.png.is_some_and(|png| {
          png.is_proven_office_native_indexed()
            || (profile.is_word() && png.is_opaque_one_bit_indexed())
            || ((profile.is_word() || profile.is_power_point() || profile.is_excel_print())
              && png.keep_indexed_samples(
                value.size,
                target,
                profile.is_excel_print() || profile.trials_indexed_screen_jpeg(),
              ))
        })
      });
    let needs_compression_change =
      raster_compression_change_requested(format, export_options, owner);
    let transparent_png = metadata
      .and_then(|value| value.png)
      .is_some_and(|value| value.has_transparency);

    let realization = if !needs_orientation && office_native_png {
      RasterRealization::NativePng
    } else if needs_orientation || target.is_some() || needs_compression_change {
      RasterRealization::Decoded
    } else if format == RasterImageFormat::Jpeg {
      RasterRealization::NativeJpeg
    } else if format == RasterImageFormat::Png && !transparent_png {
      RasterRealization::NativePng
    } else {
      // Decode transparent PNGs even when no other transform is active.
      // Office and Cairo normalize RGB beneath alpha-zero to black before
      // emitting the separate SMask; raw IDAT embedding would preserve hidden
      // colors and expose viewer-dependent resampling halos.
      RasterRealization::Decoded
    };
    Self { realization }
  }
}

fn raster_metadata(data: &[u8], format: RasterImageFormat) -> Result<Option<RasterMetadata>> {
  let mut decoder = match ImageReader::with_format(Cursor::new(data), format).into_decoder() {
    Ok(decoder) => decoder,
    Err(_) => return Ok(None),
  };
  let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
  let mut size = decoder.dimensions();
  if matches!(
    orientation,
    Orientation::Rotate90
      | Orientation::Rotate270
      | Orientation::Rotate90FlipH
      | Orientation::Rotate270FlipH
  ) {
    size = (size.1, size.0);
  }
  let png = (format == RasterImageFormat::Png)
    .then(|| png_metadata(data))
    .flatten();
  Ok(Some(RasterMetadata {
    original_color_type: decoder.original_color_type(),
    size,
    orientation,
    png,
  }))
}

pub(super) fn source_crop_has_pixels(
  data: &[u8],
  format: RasterImageFormat,
  crop: ImageCrop,
) -> bool {
  raster_metadata(data, format)
    .ok()
    .flatten()
    .is_some_and(|metadata| {
      let [_, _, width, height] = crop.source_pixel_rect(metadata.size);
      width > 0 && height > 0
    })
}

fn png_metadata(data: &[u8]) -> Option<PngMetadata> {
  let reader = png::Decoder::new(Cursor::new(data)).read_info().ok()?;
  let info = reader.info();
  let has_transparency = matches!(
    info.color_type,
    png::ColorType::GrayscaleAlpha | png::ColorType::Rgba
  ) || info.trns.is_some();
  let has_real_physical_resolution = info.pixel_dims.is_some_and(|dimensions| {
    dimensions.unit == png::Unit::Meter && dimensions.xppu > 0 && dimensions.yppu > 0
  });
  Some(PngMetadata {
    color_type: info.color_type,
    bit_depth: info.bit_depth,
    has_transparency,
    has_real_physical_resolution,
    grayscale_palette: info.color_type == png::ColorType::Indexed
      && info.palette.as_deref().is_some_and(|palette| {
        let (colors, remainder) = palette.as_chunks::<3>();
        !colors.is_empty()
          && remainder.is_empty()
          && colors.iter().all(|[r, g, b]| r == g && g == b)
      }),
  })
}

fn jpeg_metadata(data: &[u8]) -> Option<JpegMetadata> {
  if !data.starts_with(&[0xff, 0xd8]) {
    return None;
  }

  let mut offset = 2;
  while offset < data.len() {
    while data.get(offset) == Some(&0xff) {
      offset += 1;
    }
    let marker = *data.get(offset)?;
    offset += 1;
    if marker == 0xda || marker == 0xd9 {
      break;
    }
    if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
      continue;
    }

    let length = usize::from(u16::from_be_bytes([
      *data.get(offset)?,
      *data.get(offset + 1)?,
    ]));
    if length < 2 {
      return None;
    }
    let end = offset.checked_add(length)?;
    let payload = data.get(offset + 2..end)?;
    if marker == 0xe0 && payload.starts_with(b"JFIF\0") && payload.len() >= 12 {
      return Some(JpegMetadata {
        density_unit: payload[7],
        density_x: u16::from_be_bytes([payload[8], payload[9]]),
        density_y: u16::from_be_bytes([payload[10], payload[11]]),
      });
    }
    offset = end;
  }
  None
}

pub(super) struct DecodedRasterImage {
  pub(super) image: DynamicImage,
  pub(super) icc_profile: Option<Vec<u8>>,
  pub(super) jpeg_has_real_physical_resolution: bool,
}

fn decode_dynamic_image(data: &[u8], format: RasterImageFormat) -> Result<DecodedRasterImage> {
  if format == RasterImageFormat::Tiff
    && let Some(image) = super::tiff_palette::decode(data)?
  {
    return Ok(image);
  }
  let mut decoder = ImageReader::with_format(Cursor::new(data), format)
    .into_decoder()
    .map_err(|err| PdfError::Image(format!("failed to open raster image: {err}")))?;
  let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
  let icc_profile = decoder.icc_profile().unwrap_or_default();
  let mut image = DynamicImage::from_decoder(decoder)
    .map_err(|err| PdfError::Image(format!("failed to decode raster image: {err}")))?;
  image.apply_orientation(orientation);
  let jpeg_has_real_physical_resolution = format == RasterImageFormat::Jpeg
    && jpeg_metadata(data).is_some_and(JpegMetadata::has_real_physical_resolution);
  Ok(DecodedRasterImage {
    image,
    icc_profile,
    jpeg_has_real_physical_resolution,
  })
}

fn decode_gdiplus_jpeg(data: &[u8]) -> Result<DecodedRasterImage> {
  let (mut decoder, metadata) = open_jpeg(data)?;
  let orientation = decoder
    .exif()
    .and_then(|exif| Orientation::from_exif_chunk(exif))
    .unwrap_or(Orientation::NoTransforms);
  let DirectJpegMetadata {
    width,
    height,
    color_space,
    mut icc_profile,
    ..
  } = metadata;
  let baseline = match color_space {
    DirectRasterColorSpace::Gray => {
      super::jpeg_islow::decode_gray(data).map(DynamicImage::ImageLuma8)
    }
    DirectRasterColorSpace::Rgb => super::jpeg_islow::decode_rgb(data).map(DynamicImage::ImageRgb8),
    DirectRasterColorSpace::Cmyk => None,
  };
  let mut image = if let Some(image) = baseline {
    image
  } else {
    // Request the original component count. In particular, converting to RGB
    // inside the decoder would skip the Office CMYK color transform.
    let output = match color_space {
      DirectRasterColorSpace::Gray => ColorSpace::Luma,
      DirectRasterColorSpace::Rgb => ColorSpace::RGB,
      DirectRasterColorSpace::Cmyk => ColorSpace::CMYK,
    };
    decoder.set_options(decoder.options().jpeg_set_out_colorspace(output));
    let bytes = decoder
      .output_buffer_size()
      .ok_or_else(|| PdfError::Image("invalid Office JPEG output dimensions".into()))?;
    image::Limits::default()
      .reserve(bytes as u64)
      .map_err(|err| PdfError::Image(format!("Office JPEG output exceeds image limits: {err}")))?;
    let mut pixels = decoder
      .decode()
      .map_err(|err| PdfError::Image(format!("failed to decode Office JPEG image: {err}")))?;
    match color_space {
      DirectRasterColorSpace::Gray => {
        image::GrayImage::from_raw(width, height, pixels).map(DynamicImage::ImageLuma8)
      }
      DirectRasterColorSpace::Rgb => {
        image::RgbImage::from_raw(width, height, pixels).map(DynamicImage::ImageRgb8)
      }
      DirectRasterColorSpace::Cmyk => {
        // Both Adobe CMYK and decoded YCCK store inverted ink values.
        // The source four-channel profile does not describe the RGB output.
        icc_profile = None;
        for channel in &mut pixels {
          *channel = !*channel;
        }
        image::RgbImage::from_raw(width, height, cmyk::to_rgb(&pixels)).map(DynamicImage::ImageRgb8)
      }
    }
    .ok_or_else(|| PdfError::Image("Office JPEG has an invalid pixel buffer".to_string()))?
  };

  // System.Drawing's default Bitmap resize matches libjpeg's accurate integer
  // decoded source plane in the controlled JPEG matrix. Apply the package's
  // EXIF transform before that already-proven resize, as the ordinary decoder
  // does, while retaining its ICC ownership.
  image.apply_orientation(orientation);
  Ok(DecodedRasterImage {
    image,
    icc_profile,
    jpeg_has_real_physical_resolution: jpeg_metadata(data)
      .is_some_and(JpegMetadata::has_real_physical_resolution),
  })
}

fn prepare_sampled_image(
  image: PdfRasterImage,
  interpolate: bool,
  matte: Option<[f32; 3]>,
) -> Result<PreparedRasterImage> {
  // Fully opaque samples no longer have a soft mask after normalization.
  // Association with a matte is then an identity operation; PDF's Matte
  // entry belongs to the soft mask and must disappear with that mask.
  let matte = matte.filter(|_| image.pixels.alpha.is_some());
  let direct = DirectRasterImage {
    width: image.pixels.width,
    height: image.pixels.height,
    color_space: DirectRasterColorSpace::Rgb,
    bits_per_component: 8,
    encoding: DirectRasterEncoding::Sampled {
      pixels: image.pixels.clone(),
    },
    interpolate,
    soft_mask_interpolate: interpolate,
    matte,
  };
  Ok(PreparedRasterImage::new(direct))
}

fn resample_word_one_bit_png(
  source: &[u8],
  source_stride: usize,
  source_size: (u32, u32),
  target_size: (u32, u32),
) -> Result<Vec<u8>> {
  let (width, height) = target_size;
  // PDF's PNG predictor accepts an unfiltered row (filter byte zero)
  // followed by grayscale samples packed most-significant bit first.
  let stride = 1 + width.div_ceil(8) as usize;
  let mut rows = vec![0; stride * height as usize];
  let sample =
    |x: u32, y: u32| (source[y as usize * source_stride + (x / 8) as usize] >> (7 - x % 8)) & 1;
  let mut store = |x: u32, y: u32, white: bool| {
    rows[y as usize * stride + 1 + (x / 8) as usize] |= u8::from(white) << (7 - x % 8);
  };
  // Word thresholds the grayscale result of the same GDI+ resampler used
  // for color images. The source stays packed, including on the area path.
  if source_size.0.max(source_size.1) < GDIPLUS_BITMAP_AREA_THRESHOLD {
    let [horizontal, vertical] = gdiplus_bilinear_axes(source_size, target_size);
    let one = GDIPLUS_BILINEAR_ONE;
    for (y, &(top, bottom, fy)) in (0..height).zip(&vertical) {
      for (x, &(left, right, fx)) in (0..width).zip(&horizontal) {
        let at_top = u32::from(sample(left, top)) * (one - fx) + u32::from(sample(right, top)) * fx;
        let at_bottom =
          u32::from(sample(left, bottom)) * (one - fx) + u32::from(sample(right, bottom)) * fx;
        store(x, y, at_top * (one - fy) + at_bottom * fy >= one * one / 2);
      }
    }
  } else if !gdiplus_filter_area(
    source_size,
    target_size,
    |x, y| [255 * sample(x, y)],
    |x, y, [value]| store(x, y, value >= 128),
  ) {
    return Err(PdfError::Image(
      "invalid monochrome resampling dimensions".into(),
    ));
  }
  let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
  encoder
    .write_all(&rows)
    .and_then(|()| encoder.finish())
    .map_err(|e| PdfError::Image(format!("failed to encode monochrome image: {e}")))
}

/// The Word screen exporter resamples the palette colors first, then
/// replicates the high nibble of each intensity into an eight-bit gray
/// sample. An unchanged indexed bitmap retains its original palette.
fn prepare_word_screen_gray_palette(
  image: DynamicImage,
  size: (u32, u32),
  options: RasterExportOptions,
) -> Result<PreparedRasterImage> {
  let mut gray = resize_for_word_screen_bitmap(image, size).into_luma8();
  for value in gray.as_mut() {
    *value = (*value >> 4) * 17;
  }
  if let Some(quality) = options.jpeg_quality
    && let Some(jpeg) = encode_office_screen_gray_jpeg(&gray, quality, 60)?
  {
    return prepare_encoded_jpeg_image(jpeg, None, options.allow_interpolation);
  }
  prepare_flate_gray_samples(&gray)
}

fn prepare_flate_gray_samples(gray: &image::GrayImage) -> Result<PreparedRasterImage> {
  let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
  let data = gray
    .as_raw()
    .chunks_exact(gray.width() as usize)
    .try_for_each(|row| {
      encoder.write_all(&[0])?;
      encoder.write_all(row)
    })
    .and_then(|()| encoder.finish())
    .map_err(|err| PdfError::Image(format!("failed to encode grayscale image: {err}")))?;
  Ok(PreparedRasterImage::new(DirectRasterImage {
    width: gray.width(),
    height: gray.height(),
    color_space: DirectRasterColorSpace::Gray,
    bits_per_component: 8,
    encoding: DirectRasterEncoding::GrayPng {
      data: data.into(),
      icc_profile: None,
    },
    interpolate: false,
    soft_mask_interpolate: false,
    matte: None,
  }))
}

fn encode_office_screen_gray_jpeg(
  gray: &image::GrayImage,
  quality: u8,
  metadata_bytes: usize,
) -> Result<Option<Vec<u8>>> {
  let jpeg = super::jpeg_islow_encoder::encode_gray(gray, quality)
    .ok_or_else(|| PdfError::Image("failed to encode Office grayscale JPEG".into()))?;
  let rgb_trial = DynamicImage::ImageLuma8(gray.clone()).into_rgba8();
  Ok(
    office_png_trial_deflate_size(&rgb_trial)
      .is_some_and(|trial| jpeg.len().saturating_add(metadata_bytes) < trial)
      .then_some(jpeg),
  )
}

fn prepare_native_png_image(
  data: &[u8],
  options: RasterExportOptions,
  mut native: Option<NativePng>,
  target: Option<(u32, u32)>,
) -> Result<PreparedRasterImage> {
  let interpolate = false;
  if let Some(native) = native.take_if(|png| png.color_type == png::ColorType::Grayscale) {
    // Validate the packed stream without expanding a monochrome page to RGB.
    // PDF's PNG predictor consumes the same one-bit, high-bit-first scanlines.
    let mut reader = png::Decoder::new(Cursor::new(data))
      .read_info()
      .map_err(|err| PdfError::Image(format!("failed to read grayscale PNG: {err}")))?;
    let size = reader
      .output_buffer_size()
      .ok_or_else(|| PdfError::Image("grayscale PNG output size is unavailable".to_string()))?;
    let mut samples = vec![0; size];
    let frame = reader
      .next_frame(&mut samples)
      .map_err(|err| PdfError::Image(format!("failed to decode grayscale PNG: {err}")))?;
    let icc_profile = reader.info().icc_profile.as_deref().map(Arc::from);
    let (width, height, idat) = if let Some((width, height)) = target {
      let data = resample_word_one_bit_png(
        &samples,
        frame.line_size,
        (native.width, native.height),
        (width, height),
      )?;
      (width, height, data)
    } else {
      (native.width, native.height, native.idat)
    };
    return Ok(PreparedRasterImage::new(DirectRasterImage {
      width,
      height,
      color_space: DirectRasterColorSpace::Gray,
      bits_per_component: native.bit_depth as u8,
      encoding: DirectRasterEncoding::GrayPng {
        data: idat.into(),
        icc_profile,
      },
      interpolate,
      soft_mask_interpolate: false,
      matte: None,
    }));
  }
  if let Some(indexed) = native {
    return prepare_indexed_png(data, indexed, options, None);
  }
  let decoded = decode_dynamic_image(data, RasterImageFormat::Png)?;
  prepare_sampled_image(
    PdfRasterImage::from_dynamic_with_icc(decoded.image, decoded.icc_profile),
    interpolate,
    None,
  )
}

fn prepare_indexed_png(
  data: &[u8],
  indexed: NativePng,
  options: RasterExportOptions,
  alpha: Option<Arc<[u8]>>,
) -> Result<PreparedRasterImage> {
  // At screen quality Office compares JPEG with the expanded BGR plane
  // at the retained resolution. A separate one-bit mask never contributes
  // a black matte, including at transparent palette entries.
  let quality = options.jpeg_quality.filter(|_| {
    indexed.bit_depth == png::BitDepth::Eight
      && options.profile.trials_indexed_screen_jpeg()
      && !options.use_lossless_compression
  });
  // Validate an external PNG and read its ICC profile. The SDK already
  // validated a masked DIB, so a lossless transfer needs no decoded copy.
  let (jpeg, icc_profile) = if alpha.is_some() && quality.is_none() {
    (None, None)
  } else {
    let decoded = decode_dynamic_image(data, RasterImageFormat::Png)?;
    let jpeg = match quality {
      Some(quality) => {
        encode_office_screen_rgb_jpeg(&decoded.image.into_rgba8(), false, quality, 60, 0)?
      }
      None => None,
    };
    (jpeg, decoded.icc_profile.map(Into::into))
  };
  let interpolate = jpeg.is_some() && options.allow_interpolation;
  let encoding = if let Some(jpeg) = jpeg {
    DirectRasterEncoding::Dct {
      data: jpeg.into(),
      icc_profile,
      invert_cmyk: false,
      alpha,
    }
  } else {
    DirectRasterEncoding::IndexedPng {
      alpha,
      data: indexed.idat.into(),
      palette: indexed.palette.into(),
      icc_profile,
    }
  };
  Ok(PreparedRasterImage::new(DirectRasterImage {
    width: indexed.width,
    height: indexed.height,
    color_space: DirectRasterColorSpace::Rgb,
    bits_per_component: indexed.bit_depth as u8,
    encoding,
    interpolate,
    soft_mask_interpolate: false,
    matte: None,
  }))
}

#[derive(Debug)]
struct DirectJpegMetadata {
  width: u32,
  height: u32,
  color_space: DirectRasterColorSpace,
  invert_cmyk: bool,
  icc_profile: Option<Vec<u8>>,
}

fn direct_jpeg_metadata(data: &[u8]) -> Result<DirectJpegMetadata> {
  open_jpeg(data).map(|(_, metadata)| metadata)
}

fn open_jpeg(data: &[u8]) -> Result<(JpegDecoder<Cursor<&[u8]>>, DirectJpegMetadata)> {
  // Match the image reader for wide, short scans. Bound decoded bytes
  // separately so passing through the compressed JPEG needs no pixel buffer.
  let options = zune_jpeg::zune_core::options::DecoderOptions::default()
    .set_strict_mode(false)
    .set_max_width(usize::from(u16::MAX))
    .set_max_height(usize::from(u16::MAX));
  let mut decoder = JpegDecoder::new_with_options(Cursor::new(data), options);
  decoder
    .decode_headers()
    .map_err(|error| PdfError::Image(format!("failed to read JPEG headers: {error}")))?;
  let (width, height) = decoder
    .dimensions()
    .ok_or_else(|| PdfError::Image("JPEG has no dimensions".to_string()))?;
  let input = decoder
    .input_colorspace()
    .ok_or_else(|| PdfError::Image("JPEG has no input color space".to_string()))?;
  let (color_space, invert_cmyk) = match input {
    ColorSpace::Luma => (DirectRasterColorSpace::Gray, false),
    ColorSpace::RGB | ColorSpace::YCbCr => (DirectRasterColorSpace::Rgb, false),
    ColorSpace::CMYK | ColorSpace::YCCK => (DirectRasterColorSpace::Cmyk, true),
    _ => {
      return Err(PdfError::Image(format!(
        "unsupported JPEG input color space {input:?}"
      )));
    }
  };
  let metadata = DirectJpegMetadata {
    width: u32::try_from(width)
      .map_err(|_| PdfError::Image("JPEG width exceeds u32".to_string()))?,
    height: u32::try_from(height)
      .map_err(|_| PdfError::Image("JPEG height exceeds u32".to_string()))?,
    color_space,
    invert_cmyk,
    icc_profile: decoder.icc_profile(),
  };
  Ok((decoder, metadata))
}

fn prepare_native_jpeg_image(data: Vec<u8>, interpolate: bool) -> Result<PreparedRasterImage> {
  let metadata = direct_jpeg_metadata(&data)?;
  let direct = DirectRasterImage {
    width: metadata.width,
    height: metadata.height,
    color_space: metadata.color_space,
    bits_per_component: 8,
    encoding: DirectRasterEncoding::Dct {
      data: data.into(),
      icc_profile: metadata.icc_profile.map(Into::into),
      invert_cmyk: metadata.invert_cmyk,
      alpha: None,
    },
    interpolate,
    soft_mask_interpolate: false,
    matte: None,
  };
  Ok(PreparedRasterImage::new(direct))
}

fn prepare_encoded_jpeg_image(
  data: Vec<u8>,
  icc_profile: Option<Vec<u8>>,
  interpolate: bool,
) -> Result<PreparedRasterImage> {
  let metadata = direct_jpeg_metadata(&data)?;
  let direct = DirectRasterImage {
    width: metadata.width,
    height: metadata.height,
    color_space: metadata.color_space,
    bits_per_component: 8,
    encoding: DirectRasterEncoding::Dct {
      data: data.into(),
      icc_profile: icc_profile.map(Into::into),
      invert_cmyk: metadata.invert_cmyk,
      alpha: None,
    },
    interpolate,
    soft_mask_interpolate: false,
    matte: None,
  };
  Ok(PreparedRasterImage::new(direct))
}

fn prepare_encoded_jpeg_image_with_soft_mask(
  data: Vec<u8>,
  icc_profile: Option<Vec<u8>>,
  alpha_source: &image::RgbaImage,
  interpolate: bool,
  soft_mask_interpolate: bool,
  matte: Option<[f32; 3]>,
) -> Result<PreparedRasterImage> {
  let metadata = direct_jpeg_metadata(&data)?;
  if metadata.color_space != DirectRasterColorSpace::Rgb {
    return Err(PdfError::Image(
      "JPEG with a soft mask must use an RGB color space".to_string(),
    ));
  }
  if (metadata.width, metadata.height) != alpha_source.dimensions() {
    return Err(PdfError::Image(format!(
      "JPEG and soft-mask dimensions differ: {}x{} versus {}x{}",
      metadata.width,
      metadata.height,
      alpha_source.width(),
      alpha_source.height()
    )));
  }
  let alpha = alpha_source
    .pixels()
    .map(|pixel| pixel[3])
    .collect::<Vec<_>>();
  Ok(PreparedRasterImage::new(DirectRasterImage {
    width: metadata.width,
    height: metadata.height,
    color_space: metadata.color_space,
    bits_per_component: 8,
    encoding: DirectRasterEncoding::Dct {
      data: data.into(),
      icc_profile: icc_profile.map(Into::into),
      invert_cmyk: metadata.invert_cmyk,
      alpha: Some(alpha.into()),
    },
    interpolate,
    soft_mask_interpolate,
    matte,
  }))
}

fn export_office_print_rgb_image(
  raster: DecodedRasterImage,
  export_options: RasterExportOptions,
  trial_metadata_bytes: usize,
  premultiplied_source: bool,
) -> Result<PreparedRasterImage> {
  let rgba = raster.image.to_rgba8();
  // Print classifies straight RGB and carries A8 separately. Ordinary
  // sources and resized pictures truncate when adding the black matte.
  // EMR_ALPHABLEND already supplied associated bytes. Nearest rounding
  // inverts the straight PNG conversion exactly for each valid sample.
  // EMR_ALPHABLEND leaves white under clear samples. Apply this
  // before choosing a codec. JPEG shares chroma across the mask edge.
  let (bias, clear) = if premultiplied_source {
    (127, 255)
  } else {
    (0, 0)
  };
  let associated = rgba
    .pixels()
    .any(|pixel| pixel[3] != 255)
    .then(|| associated_plane(&rgba, bias, clear));
  let selection = word_print_codec::select(&rgba);
  if selection != word_print_codec::Selection::Lossless {
    let jpeg = encode_office_h2v2_jpeg(
      associated.as_ref().unwrap_or(&rgba),
      export_options.jpeg_quality.unwrap_or(90),
    )?;
    let keep_jpeg = match selection {
      word_print_codec::Selection::Jpeg => true,
      word_print_codec::Selection::JpegTrial { limit } => jpeg
        .len()
        .checked_add(trial_metadata_bytes)
        .is_some_and(|bytes| bytes < limit),
      word_print_codec::Selection::Lossless => false,
    };
    if keep_jpeg {
      if associated.is_some() {
        return prepare_encoded_jpeg_image_with_soft_mask(
          jpeg,
          raster.icc_profile,
          &rgba,
          export_options.allow_interpolation,
          false,
          Some([0.0; 3]),
        );
      }
      return prepare_encoded_jpeg_image(
        jpeg,
        raster.icc_profile,
        export_options.allow_interpolation,
      );
    }
  }
  let matte = associated.as_ref().map(|_| [0.0; 3]);
  let image = associated.map_or(raster.image, DynamicImage::ImageRgba8);
  prepare_sampled_image(
    PdfRasterImage::from_dynamic_preserving_hidden_rgb(image, raster.icc_profile),
    false,
    matte,
  )
}

fn export_decoded_image(
  raster: DecodedRasterImage,
  format: RasterImageFormat,
  export_options: RasterExportOptions,
  owner: RasterOwner,
) -> Result<PreparedRasterImage> {
  let target_size = export_options.downsample_source_size(raster.image.dimensions(), format, owner);
  export_decoded_image_with_target_size(raster, format, export_options, owner, target_size, None)
}

fn export_bitmap_source_crop(
  data: &[u8],
  format: RasterImageFormat,
  crop: ImageCrop,
  options: RasterExportOptions,
) -> Result<PreparedRasterImage> {
  let owner = RasterOwner::Source;
  let source_options = options.for_raster_format(format, owner);
  let mut raster = if format == RasterImageFormat::Jpeg {
    decode_gdiplus_jpeg(data)?
  } else {
    decode_dynamic_image(data, format)?
  };
  let source = raster.image.dimensions();
  let source_rect @ [left, top, width, height] = crop.source_pixel_rect(source);
  if width == 0 || height == 0 {
    return Err(PdfError::Image("empty bitmap source rectangle".to_string()));
  }
  let uses_rgb_window = options.profile.is_power_point_screen()
    || (options.profile.is_excel_screen() && format == RasterImageFormat::Png);
  if uses_rgb_window
    && source.0.max(source.1) >= GDIPLUS_BITMAP_AREA_THRESHOLD
    && let Some(size) = source_options.downsample_source_size((width, height), format, owner)
    // PNGs with transparency use the separate alpha surface and crop first.
    && (!raster.image.color().has_alpha()
      || raster.image.pixels().all(|(_, _, pixel)| pixel[3] == u8::MAX))
  {
    raster.image = resize_gdiplus_rgb_window(raster.image, source_rect, size);
    if options.profile.is_excel_screen() {
      raster.icc_profile = None;
    }
    return export_decoded_image_with_target_size(
      raster,
      format,
      source_options,
      owner,
      None,
      None,
    );
  }
  if format == RasterImageFormat::Jpeg
    && (options.profile.is_word()
      || options.profile.is_power_point_print()
      || options.profile.is_excel_print())
  {
    // Preserve the JPEG component model through extraction. Word Screen
    // tests each cropped axis even when the window is under 50 pixels.
    raster.image = raster.image.crop_imm(left, top, width, height);
    if options.profile.is_office_screen() {
      let size = source_options.word_screen_source_size((width, height));
      return export_decoded_image_with_target_size(
        raster,
        format,
        source_options,
        owner,
        size,
        None,
      );
    }
    return export_decoded_image(raster, format, source_options, owner);
  }

  // These pictures still use the ordinary materialized-crop bitmap policy.
  let cropped = image::imageops::crop_imm(&raster.image, left, top, width, height).to_image();
  raster.image = DynamicImage::ImageRgba8(cropped);
  raster.icc_profile = None;
  raster.jpeg_has_real_physical_resolution = false;
  export_decoded_image(raster, RasterImageFormat::Png, options, owner)
}

fn export_decoded_image_with_target_size(
  mut raster: DecodedRasterImage,
  format: RasterImageFormat,
  export_options: RasterExportOptions,
  owner: RasterOwner,
  target_size: Option<(u32, u32)>,
  source: Option<&[u8]>,
) -> Result<PreparedRasterImage> {
  let source_gif = owner == RasterOwner::Source && format == RasterImageFormat::Gif;
  let word_blip_gif = source_gif
    && export_options.profile.is_word()
    && export_options.blip_compression_state != BlipCompressionState::NotApplicable;
  let powerpoint_gif = source_gif && export_options.profile.is_power_point();
  let slide_or_sheet_screen_png = owner == RasterOwner::Source
    && format == RasterImageFormat::Png
    && (export_options.profile.is_power_point_screen() || export_options.profile.is_excel_screen());
  let excel_screen_picture_effect =
    owner == RasterOwner::ExcelPictureEffect && export_options.profile.is_excel_screen();
  let excel_screen_chart =
    owner == RasterOwner::WordChart3d && export_options.profile.is_excel_screen();
  let office_source_jpeg = format == RasterImageFormat::Jpeg
    && owner == RasterOwner::Source
    && (export_options.profile.is_office_fixed_output()
      || export_options.texture_samples.is_some())
    && matches!(
      raster.image.color(),
      image::ColorType::L8 | image::ColorType::Rgb8
    );
  // The resampler can materialize a grayscale source as RGBA. Its temporary
  // surface does not change the source JPEG's component model.
  let office_gray_jpeg = office_source_jpeg && raster.image.color() == image::ColorType::L8;
  let mut resized = false;
  if let Some(target_size) = target_size {
    let (source_width, source_height) = raster.image.dimensions();
    raster.image = if slide_or_sheet_screen_png
      || excel_screen_picture_effect
        && source_width.max(source_height) >= GDIPLUS_BITMAP_AREA_THRESHOLD
    {
      resize_for_gdiplus_argb_bitmap(raster.image, target_size)
    } else if export_options.profile.is_office_screen()
      && (matches!(format, RasterImageFormat::Png | RasterImageFormat::Tiff)
        && owner == RasterOwner::Source
        && export_options.profile.is_word()
        || word_blip_gif
          && raster
            .image
            .as_rgba8()
            .is_some_and(|rgba| rgba.pixels().any(|pixel| pixel[3] != u8::MAX)))
    {
      resize_for_word_screen_bitmap(raster.image, target_size)
    } else if format == RasterImageFormat::Png
      && owner == RasterOwner::Source
      && export_options.profile.is_word_print()
      && (!raster.image.color().has_alpha()
        || raster
          .image
          .pixels()
          .all(|(_, _, pixel)| pixel[3] == u8::MAX))
    {
      // Native Word Print PNG controls reproduce Bitmap(Image,width,height),
      // including opaque RGBA and the 419/420 kernel boundary.
      resize_for_gdiplus_bitmap(raster.image, target_size)
    } else {
      resize_for_export(raster.image, target_size, export_options)
    };
    resized = true;
  }
  if owner == RasterOwner::ExcelPictureEffect
    && export_options.profile.is_excel_print()
    && should_try_jpeg(format, export_options, owner)
  {
    // Excel classifies the materialized duotone as a Print bitmap. The
    // authored JPEG or PNG no longer contributes metadata to the trial.
    return export_office_print_rgb_image(raster, export_options, 0, false);
  }
  if format == RasterImageFormat::Jpeg
    && export_options.profile.is_office_fixed_output()
    && (resized || (office_source_jpeg && !office_gray_jpeg))
  {
    // Controlled Word Print/Screen matrices vary ICC, Photoshop 8BIM, JFIF
    // density, and the display-DPI boundary while keeping the JPEG scan bytes
    // fixed. Every reduced result discards the source profile. Word also
    // declares retained RGB source JPEGs as DeviceRGB: their ICC metadata can
    // remain inside the JPEG, but it is not the PDF image's color space.
    // Independent profile-only pairs retain identical decoded RGB samples;
    // binding ICCBased would apply a conversion that Word never made.
    // Requested exports still preserve the caller's profile below.
    raster.icc_profile = None;
  }
  let word_screen_source_png = owner == RasterOwner::Source
    && format == RasterImageFormat::Png
    && export_options.profile.is_word()
    && export_options.profile.is_office_screen();
  let png_trial_metadata_bytes = if excel_screen_chart && !resized {
    // The fixed-output chart JPEG retains the PNG density, gamma and
    // rendering intent properties in its 92-byte Exif segment.
    word_print_codec::png_exif_size(true, true)
  } else if (slide_or_sheet_screen_png || word_screen_source_png) && !resized {
    match raster.icc_profile.as_ref() {
      Some(profile) if !profile.is_empty() => {
        // Each APP2 segment carries an ICC identifier and sequence numbers.
        // On profiled PNGs GDI+ also keeps the corresponding Exif properties.
        84 + profile.len() + 18 * profile.len().div_ceil(65_519)
      }
      _ if word_screen_source_png => source
        .and_then(|data| word_print_codec::png_trial_metadata_size(data, true))
        .unwrap_or(60),
      _ => 60,
    }
  } else {
    0
  };
  if slide_or_sheet_screen_png
    || (owner == RasterOwner::Source
      && format == RasterImageFormat::Tiff
      && export_options.profile.is_power_point())
  {
    // Excel and PowerPoint Screen PNGs and PowerPoint TIFFs use DeviceRGB.
    // The source profile can remain as inert JPEG APP
    // metadata. A blip effect that materializes new pixels has already made
    // its color conversion before this step.
    raster.icc_profile = None;
  }
  if excel_screen_chart && let Some(scene) = raster.image.as_mut_rgba8() {
    read_gdiplus_scene(scene);
  }
  let mut interpolate = raster_interpolation(format, export_options);
  if should_try_jpeg(format, export_options, owner) {
    let quality = export_options.jpeg_quality.unwrap_or(90);
    if office_source_jpeg {
      // Word, Excel and PowerPoint retain the source JPEG's component
      // model and DCT representation. Print/Screen controls keep JPEG
      // even for an 8x8 flat RGB image whose stream exceeds its raw samples,
      // independently of JFIF density and blip compression state. The bitmap
      // content classifier and final Flate-size contest belong to other
      // source formats; applying them here discards this source ownership.
      let jpeg = if office_gray_jpeg {
        super::jpeg_islow_encoder::encode_gray(&raster.image.to_luma8(), quality).ok_or_else(
          || PdfError::Image("failed to encode bounded Office grayscale JPEG image".to_string()),
        )?
      } else {
        encode_office_h2v2_jpeg(&raster.image.to_rgba8(), quality)?
      };
      return prepare_encoded_jpeg_image(
        jpeg,
        raster.icc_profile,
        export_options.allow_interpolation,
      );
    }
    let rgba = raster.image.to_rgba8();
    let has_alpha = rgba.pixels().any(|pixel| pixel[3] != u8::MAX);
    let jpeg = if slide_or_sheet_screen_png
      || excel_screen_chart
      || (word_screen_source_png && !resized && has_alpha)
    {
      // In Word an unchanged transparent PNG palette entry still counts in
      // the straight BGR trial. Only the chosen codec sees the black matte.
      // Chart bitmaps have no authored PNG metadata.
      encode_office_screen_rgb_jpeg(
        &rgba,
        has_alpha,
        quality,
        png_trial_metadata_bytes,
        if slide_or_sheet_screen_png || excel_screen_chart {
          0
        } else {
          127
        },
      )?
    } else {
      let bias = if excel_screen_picture_effect { 0 } else { 127 };
      let associated = has_alpha.then(|| black_matte_with_bias(&rgba, bias));
      let jpeg_rgba = associated.as_ref().unwrap_or(&rgba);
      if office_fixed_output_prefers_lossless(
        jpeg_rgba,
        export_options,
        owner,
        raster.jpeg_has_real_physical_resolution,
      ) {
        None
      } else {
        let jpeg = if export_options.profile.is_office_fixed_output() {
          // The size trial compares the box-filtered h2v2 bytes Office could
          // emit. A point-sampled encoder can incorrectly favor DCT.
          encode_office_h2v2_jpeg(jpeg_rgba, quality)?
        } else if let Some(associated) = associated {
          encode_jpeg(&DynamicImage::ImageRgba8(associated), quality)?
        } else {
          encode_jpeg(&raster.image, quality)?
        };
        let keep_jpeg = if !has_alpha && word_screen_source_png {
          jpeg.len().saturating_add(png_trial_metadata_bytes)
            < office_png_trial_deflate_size(&rgba).unwrap_or(usize::MAX)
        } else {
          jpeg.len() < deflated_rgb_size(&rgba)
        };
        keep_jpeg.then_some(jpeg)
      }
    };
    if let Some(jpeg) = jpeg {
      if has_alpha {
        if matches!(
          owner,
          RasterOwner::PowerPointStatic3d | RasterOwner::WordChart3d
        ) || word_blip_gif
          || slide_or_sheet_screen_png
          || excel_screen_picture_effect
          || format == RasterImageFormat::Png
            && owner == RasterOwner::Source
            && export_options.profile.is_word()
        {
          // The native output keeps associated JPEG and an independent A8
          // plane. Only the color plane interpolates before unassociation.
          return prepare_encoded_jpeg_image_with_soft_mask(
            jpeg,
            raster.icc_profile,
            &rgba,
            export_options.allow_interpolation,
            false,
            Some([0.0, 0.0, 0.0]),
          );
        }
        let compressed_rgb = decode_dynamic_image(&jpeg, RasterImageFormat::Jpeg)?
          .image
          .to_rgb8();
        let rgb = remove_black_matte(compressed_rgb, &rgba);
        return prepare_sampled_image(
          PdfRasterImage::from_rgb_with_alpha(rgb, &rgba, raster.icc_profile),
          export_options.allow_interpolation,
          None,
        );
      }
      return prepare_encoded_jpeg_image(
        jpeg,
        raster.icc_profile,
        export_options.allow_interpolation,
      );
    }

    // Word fixed output does not pay the JPEG header/DCT overhead for tiny
    // rasters when it is larger than the decoded color plane. Its independent
    // 2x2 JPEG fixtures become 12-byte RGB XObjects with `/Interpolate false`,
    // while a 14x22 JPEG whose compressed stream is smaller remains DCT data.
    // The same filter-level policy applies to ordinary PNG color planes:
    // testWPGtextboxes' 39x29 opaque PNG becomes a quality-60 JPEG in Office.
    interpolate = false;
  }

  // The lossless branch uses the same truncated black-matte association
  // as the JPEG trial. PowerPoint Print also does this for retained PNGs.
  let truncated_png_matte = slide_or_sheet_screen_png
    || excel_screen_chart
    || (!resized
      && owner == RasterOwner::Source
      && format == RasterImageFormat::Png
      && export_options.profile.is_power_point_print());
  let associated_alpha = (resized && export_options.profile.is_office_screen()
    || truncated_png_matte
    || excel_screen_picture_effect
    || word_blip_gif
    // PowerPoint retains the black matte even at the GIF's original
    // resolution. It changes color interpolation at transparent edges
    // for ordinary pictures and tiled fills alike.
    || powerpoint_gif
    || matches!(
      owner,
      RasterOwner::PowerPointStatic3d | RasterOwner::WordChart3d
    )
    || owner == RasterOwner::Source
      && format == RasterImageFormat::Png
      && export_options.profile.is_word())
    && raster.image.color().has_alpha()
    && raster
      .image
      .pixels()
      .any(|(_, _, pixel)| pixel[3] != u8::MAX);
  let image = if associated_alpha {
    // GDI+ samples transparent bitmaps in associated-alpha space. Office
    // keeps those black-preblended color samples and records the association
    // with SMask/Matte. Earlier we unassociated the samples solely because
    // the backend could not write Matte; the direct image now carries that
    // association without a post-serialization dictionary replacement.
    // PowerPoint's static-3D Flate surfaces use the same independent RGB/A8
    // association as its JPEG surfaces (Scene3d_shape_rotation and the
    // opaque-picture controls). Compression choice cannot change that order.
    // Word also associates ordinary PNGs without downsampling: native binary
    // and partial-alpha controls retain A8 and premultiply RGB against black.
    let rgba = raster.image.into_rgba8();
    let bias = if truncated_png_matte || powerpoint_gif || excel_screen_picture_effect {
      0
    } else {
      127
    };
    DynamicImage::ImageRgba8(black_matte_with_bias(&rgba, bias))
  } else {
    raster.image
  };
  let pdf_raster = if source_gif && export_options.profile.is_word() && !word_blip_gif && !resized {
    // Native Word GIF controls with black/green/pink transparent palette
    // entries all export white RGB beneath their unchanged binary masks.
    // Clearing it to black changes edge sampling in PDF viewers even though
    // the fully transparent sample points themselves paint no color.
    let mut rgba = image.into_rgba8();
    for pixel in rgba.pixels_mut() {
      if pixel[3] == 0 {
        pixel.0[..3].fill(255);
      }
    }
    PdfRasterImage::from_dynamic_preserving_hidden_rgb(
      DynamicImage::ImageRgba8(rgba),
      raster.icc_profile,
    )
  } else {
    PdfRasterImage::from_dynamic_with_icc(image, raster.icc_profile)
  };
  prepare_sampled_image(
    pdf_raster,
    interpolate,
    associated_alpha.then_some([0.0, 0.0, 0.0]),
  )
}

fn export_wordprocessing_locked_canvas_image(
  mut raster: DecodedRasterImage,
  export_options: RasterExportOptions,
) -> Result<PreparedRasterImage> {
  // Layout supplies a 200-DPI working canvas; the export profile owns the
  // final device grid. Honor that grid before either compression branch.
  // In particular, Screen's target must not be lost for lossless canvases.
  if let Some(target_size) = export_options.downsample_size(raster.image.dimensions()) {
    raster.image = resize_for_export(raster.image, target_size, export_options);
  }
  export_wordprocessing_locked_canvas_resolved(raster, export_options, false)
}

fn export_wordprocessing_locked_canvas_device_image(
  mut raster: DecodedRasterImage,
  export_options: RasterExportOptions,
) -> Result<PreparedRasterImage> {
  // The native canvas is the working surface, not an already reduced
  // 200-DPI preview. Resolve exactly once to the configured output grid.
  // Actual Office source/PDF captures across17 widths give exact A8 for this
  // fixed-area resolve; associated RGB differs by at most2 byte levels from
  // its additional native ARGB/PARGB conversions, not a second resize kernel.
  raster.image = DynamicImage::ImageRgba8(apply_black_matte(&raster.image.to_rgba8()));
  if let Some(target_size) = export_options.downsample_size(raster.image.dimensions()) {
    raster.image = resize_for_gdiplus_fixed_area(raster.image, target_size);
  }
  export_wordprocessing_locked_canvas_resolved(raster, export_options, true)
}

fn export_wordprocessing_locked_canvas_resolved(
  raster: DecodedRasterImage,
  export_options: RasterExportOptions,
  associated: bool,
) -> Result<PreparedRasterImage> {
  if export_options.use_lossless_compression || export_options.jpeg_quality.is_none() {
    return prepare_sampled_image(
      PdfRasterImage::from_dynamic_with_icc(raster.image, raster.icc_profile),
      false,
      associated.then_some([0.0, 0.0, 0.0]),
    );
  }

  let rgba = raster.image.into_rgba8();
  let associated_color = (!associated).then(|| apply_black_matte(&rgba));
  let color = associated_color.as_ref().unwrap_or(&rgba);
  // A locked canvas reaches Print as a completed bitmap. The counting
  // stream uses the same bounded trial as other Word bitmap producers.
  let quality = export_options.jpeg_quality.unwrap_or(75);
  let limit = if export_options.profile.is_word_print() {
    word_print_codec::select(color).jpeg_limit()
  } else {
    Some(deflated_rgb_size(color))
  };
  if let Some(limit) = limit {
    let jpeg = encode_office_h2v2_jpeg(color, quality)?;
    if jpeg.len() < limit {
      return prepare_encoded_jpeg_image_with_soft_mask(
        jpeg,
        raster.icc_profile,
        &rgba,
        export_options.allow_interpolation,
        false,
        Some([0.0; 3]),
      );
    }
  }
  prepare_sampled_image(
    PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(rgba), raster.icc_profile),
    false,
    associated.then_some([0.0; 3]),
  )
}

fn export_wordprocessing_black_matte_effect_image(
  raster: DecodedRasterImage,
) -> Result<PreparedRasterImage> {
  // Adobe PDF Reference 1.6, soft-mask images, requires a Matte entry when
  // the parent color samples are preblended. Word's independently controlled
  // WPG/WPS glow and WPS outer-shadow outputs supply black-associated RGB,
  // the unchanged A8 mask, `/Interpolate false`, and `/Matte [0 0 0]`. The
  // layout transport is already associated, so preserve it without a second
  // premultiply or source-image resampling.
  let pdf_raster = PdfRasterImage::from_dynamic_with_icc(raster.image, raster.icc_profile);
  prepare_sampled_image(pdf_raster, false, Some([0.0, 0.0, 0.0]))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct WordStatic3dPhysicalMapping {
  source_offset_x: f64,
  source_offset_y: f64,
  source_scale_x: f64,
  source_scale_y: f64,
}

impl Default for WordStatic3dPhysicalMapping {
  fn default() -> Self {
    Self {
      source_offset_x: 0.0,
      source_offset_y: 0.0,
      source_scale_x: 1.0,
      source_scale_y: 1.0,
    }
  }
}

impl WordStatic3dPhysicalMapping {
  fn decode(encoded: &[u8]) -> Option<Self> {
    const VERSION: u8 = 1;
    const ENCODED_LENGTH: usize = 1 + 4 * std::mem::size_of::<f32>();
    if encoded.len() != ENCODED_LENGTH || encoded[0] != VERSION {
      return None;
    }
    let value = |index: usize| {
      let start = 1 + index * std::mem::size_of::<f32>();
      let bytes: [u8; 4] = encoded
        .get(start..start + std::mem::size_of::<f32>())?
        .try_into()
        .ok()?;
      Some(f64::from(f32::from_be_bytes(bytes)))
    };
    let mapping = Self {
      source_offset_x: value(0)?,
      source_offset_y: value(1)?,
      source_scale_x: value(2)?,
      source_scale_y: value(3)?,
    };
    (mapping.source_offset_x.is_finite()
      && mapping.source_offset_y.is_finite()
      && mapping.source_scale_x.is_finite()
      && mapping.source_scale_y.is_finite()
      && mapping.source_scale_x > f64::EPSILON
      && mapping.source_scale_y > f64::EPSILON)
      .then_some(mapping)
  }
}

#[derive(Debug)]
struct WordStatic3dLayers {
  physical: image::RgbaImage,
  effects: Option<image::RgbaImage>,
  physical_mapping: WordStatic3dPhysicalMapping,
  final_grid: Option<image::RgbaImage>,
  backdrop_grid: Option<image::RgbaImage>,
}

fn decode_wordprocessing_static_3d_output_size(data: &[u8]) -> Option<(u32, u32)> {
  let encoded: &[u8; 8] = png_chunk_data(data, WORD_STATIC_3D_OUTPUT_SIZE_CHUNK)?
    .try_into()
    .ok()?;
  let width = u32::from_be_bytes(encoded[..4].try_into().ok()?);
  let height = u32::from_be_bytes(encoded[4..].try_into().ok()?);
  (width != 0 && height != 0).then_some((width, height))
}

fn decode_wordprocessing_static_3d_layers(data: &[u8]) -> Option<WordStatic3dLayers> {
  let decode_rgba = |chunk| {
    image::load_from_memory_with_format(chunk, RasterImageFormat::Png)
      .ok()
      .map(DynamicImage::into_rgba8)
  };
  let physical = decode_rgba(png_chunk_data(data, WORD_STATIC_3D_PHYSICAL_RGBA_CHUNK)?)?;
  let effects = match png_chunk_data(data, WORD_STATIC_3D_EFFECT_RGBA_CHUNK) {
    Some(chunk) => Some(decode_rgba(chunk)?),
    None => None,
  };
  if effects
    .as_ref()
    .is_some_and(|effects| effects.dimensions() != physical.dimensions())
  {
    return None;
  }
  let physical_mapping = match png_chunk_data(data, WORD_STATIC_3D_PHYSICAL_MAPPING_CHUNK) {
    Some(encoded) => WordStatic3dPhysicalMapping::decode(encoded)?,
    None => WordStatic3dPhysicalMapping::default(),
  };
  let final_grid = match png_chunk_data(data, WORD_STATIC_3D_FINAL_GRID_RGBA_CHUNK) {
    Some(chunk) => Some(decode_rgba(chunk)?),
    None => None,
  };
  let backdrop_grid = match png_chunk_data(data, WORD_STATIC_3D_BACKDROP_GRID_RGBA_CHUNK) {
    Some(chunk) => Some(decode_rgba(chunk)?),
    None => None,
  };
  if backdrop_grid.as_ref().is_some_and(|backdrop| {
    final_grid
      .as_ref()
      .is_some_and(|physical| physical.dimensions() != backdrop.dimensions())
  }) {
    return None;
  }
  Some(WordStatic3dLayers {
    physical,
    effects,
    physical_mapping,
    final_grid,
    backdrop_grid,
  })
}

fn bilinear_premultiplied_rgba_sample(source: &image::RgbaImage, x: f64, y: f64) -> [f64; 4] {
  if source.width() == 0 || source.height() == 0 {
    return [0.0; 4];
  }
  let floor_x = x.floor();
  let floor_y = y.floor();
  let horizontal = x - floor_x;
  let vertical = y - floor_y;
  let left = floor_x.clamp(0.0, f64::from(source.width() - 1)) as u32;
  let top = floor_y.clamp(0.0, f64::from(source.height() - 1)) as u32;
  // Clamp the neighbors independently. Computing the next index from an
  // already-clamped negative index incorrectly blends the first interior
  // column/row into samples outside the leading edge.
  let right = (floor_x + 1.0).clamp(0.0, f64::from(source.width() - 1)) as u32;
  let bottom = (floor_y + 1.0).clamp(0.0, f64::from(source.height() - 1)) as u32;
  let samples = [
    source.get_pixel(left, top),
    source.get_pixel(right, top),
    source.get_pixel(left, bottom),
    source.get_pixel(right, bottom),
  ];
  let weights = [
    (1.0 - horizontal) * (1.0 - vertical),
    horizontal * (1.0 - vertical),
    (1.0 - horizontal) * vertical,
    horizontal * vertical,
  ];
  let mut result = [0.0; 4];
  for (sample, weight) in samples.into_iter().zip(weights) {
    let alpha = f64::from(sample[3]);
    for channel in 0..3 {
      result[channel] += f64::from(sample[channel]) * alpha / 255.0 * weight;
    }
    result[3] += alpha * weight;
  }
  result
}

struct ResolvedWordStatic3dImage {
  image: image::RgbaImage,
}

fn resolve_wordprocessing_static_3d_screen_image(
  layers: &WordStatic3dLayers,
  target_size: (u32, u32),
) -> Option<ResolvedWordStatic3dImage> {
  let (target_width, target_height) = target_size;
  let (source_width, source_height) = layers.physical.dimensions();
  let direct_final_grid = match layers.final_grid.as_ref() {
    Some(grid) if grid.dimensions() != target_size => return None,
    grid => grid.cloned(),
  };
  if layers
    .backdrop_grid
    .as_ref()
    .is_some_and(|backdrop| backdrop.dimensions() != target_size)
  {
    return None;
  }
  if source_width == 0
    || source_height == 0
    || target_width == 0
    || target_height == 0
    || (direct_final_grid.is_none()
      && (target_width > source_width || target_height > source_height))
  {
    return None;
  }

  // D3D9's standard eight-position pattern. The 48-cell fixed-CTM phase
  // matrix selects this exact x/y pairing over six independent alternatives,
  // and a separate 256-cell physical-surface validation keeps it uniquely
  // best across glyph, phase, camera, depth, bevel, and contour controls.
  const SAMPLES: [(f64, f64); 8] = [
    (9.0 / 16.0, 5.0 / 16.0),
    (7.0 / 16.0, 11.0 / 16.0),
    (13.0 / 16.0, 9.0 / 16.0),
    (5.0 / 16.0, 3.0 / 16.0),
    (3.0 / 16.0, 13.0 / 16.0),
    (1.0 / 16.0, 7.0 / 16.0),
    (11.0 / 16.0, 15.0 / 16.0),
    (15.0 / 16.0, 1.0 / 16.0),
  ];
  // The source mask addresses high-density pixel centers. Exact horizontal
  // and diagonal controls pin the conversion to a -1/2 center transform plus
  // a -1/4 source-pixel registration; the vertical registration cancels its
  // center transform. These values were frozen before the independent
  // physical-surface validation and are not fitted to the target document.
  const SOURCE_PHASE_X: f64 = -0.75;
  const SOURCE_PHASE_Y: f64 = 0.0;
  let mut physical = direct_final_grid.unwrap_or_else(|| {
    let mapping = layers.physical_mapping;
    let mut physical = image::RgbaImage::new(target_width, target_height);
    for y in 0..target_height {
      for x in 0..target_width {
        let mut covered = 0_u16;
        let mut accumulated_rgb = [0.0_f64; 3];
        for (sample_x, sample_y) in SAMPLES {
          let normalized_x = mapping.source_offset_x
            + (f64::from(x) + sample_x) / f64::from(target_width) * mapping.source_scale_x;
          let normalized_y = mapping.source_offset_y
            + (f64::from(y) + sample_y) / f64::from(target_height) * mapping.source_scale_y;
          let source_x = normalized_x * f64::from(source_width) + SOURCE_PHASE_X;
          let source_y = normalized_y * f64::from(source_height) + SOURCE_PHASE_Y;
          let sample = bilinear_premultiplied_rgba_sample(&layers.physical, source_x, source_y);
          if sample[3] >= 128.0 {
            covered += 1;
            for channel in 0..3 {
              accumulated_rgb[channel] += sample[channel];
            }
          }
        }
        let alpha = ((covered * 255 + 4) / 8) as u8;
        let mut pixel = [0_u8; 4];
        pixel[3] = alpha;
        if alpha != 0 {
          for channel in 0..3 {
            let premultiplied = accumulated_rgb[channel] / SAMPLES.len() as f64;
            pixel[channel] = (premultiplied * 255.0 / f64::from(alpha))
              .round()
              .clamp(0.0, 255.0) as u8;
          }
        }
        physical.put_pixel(x, y, Rgba(pixel));
      }
    }
    physical
  });

  // A completed scene-target plane has already sampled its independent source
  // texture. Reapplying the ordinary bitmap resizer would introduce another
  // filter and a different lattice. Legacy transports keep their old path.
  let effects = layers.backdrop_grid.clone().or_else(|| {
    layers.effects.as_ref().map(|effects| {
      resize_for_office_screen(DynamicImage::ImageRgba8(effects.clone()), target_size).to_rgba8()
    })
  });
  if let Some(effects) = effects.as_ref() {
    for (physical, effect) in physical.pixels_mut().zip(effects.pixels()) {
      let foreground_alpha = f64::from(physical[3]) / 255.0;
      let backdrop_alpha = f64::from(effect[3]) / 255.0;
      let output_alpha = foreground_alpha + backdrop_alpha * (1.0 - foreground_alpha);
      let mut output = [0_u8; 4];
      output[3] = (output_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
      if output_alpha > f64::EPSILON {
        for channel in 0..3 {
          let premultiplied = f64::from(physical[channel]) * foreground_alpha
            + f64::from(effect[channel]) * backdrop_alpha * (1.0 - foreground_alpha);
          output[channel] = (premultiplied / output_alpha).round().clamp(0.0, 255.0) as u8;
        }
      }
      *physical = Rgba(output);
    }
  }
  Some(ResolvedWordStatic3dImage { image: physical })
}

fn export_wordprocessing_static_3d_image(
  mut raster: DecodedRasterImage,
  export_options: RasterExportOptions,
  layers: Option<WordStatic3dLayers>,
) -> Result<PreparedRasterImage> {
  let resolved = export_options
    .profile
    .is_office_screen()
    .then(|| {
      let layers = layers.as_ref()?;
      // The physical surface is already sampled on layout's final lattice.
      // Its integer allocation and the PDF image matrix are separate domains;
      // a display-derived size or ordinary-image downsampling threshold must
      // neither replace the allocation nor bypass deferred effect composition.
      let target_size = layers
        .final_grid
        .as_ref()
        .or(layers.backdrop_grid.as_ref())
        .map(image::RgbaImage::dimensions)
        .or_else(|| export_options.downsample_size(raster.image.dimensions()))?;
      resolve_wordprocessing_static_3d_screen_image(layers, target_size)
    })
    .flatten();
  if let Some(resolved) = resolved {
    // A hosted Word screen scene arrives through GDI+ PARGB. The JPEG
    // producer reads straight color with the Q15 reciprocal and truncates
    // its new black association. A8 is carried unchanged into the soft mask.
    let mut associated = apply_black_matte(&resolved.image);
    reassociate_gdiplus_scene(&mut associated);
    return encode_completed_scene(
      &resolved.image,
      associated,
      raster.icc_profile,
      export_options,
      false,
    );
  }
  if let Some(target_size) = export_options.downsample_size(raster.image.dimensions()) {
    raster.image = resize_for_export(raster.image, target_size, export_options);
  }

  prepare_completed_scene_image(raster, export_options, false)
}

fn export_wordprocessing_static_3d_reference_image(
  mut raster: DecodedRasterImage,
  export_options: RasterExportOptions,
  target_size: (u32, u32),
) -> Result<PreparedRasterImage> {
  // Both export profiles reduce the completed printer image. Print
  // reads the PARGB surface as straight color before GDI+ resampling,
  // trials the straight output, then truncates its PDF black association.
  if export_options.profile.is_word_print() {
    let mut source = raster.image.into_rgba8();
    read_gdiplus_scene(&mut source);
    let rgba =
      resize_for_gdiplus_argb_bitmap(DynamicImage::ImageRgba8(source), target_size).into_rgba8();
    return encode_completed_scene(
      &rgba,
      black_matte_with_bias(&rgba, 0),
      raster.icc_profile,
      export_options,
      true,
    );
  }
  raster.image = resize_for_word_screen_bitmap(raster.image, target_size);
  prepare_completed_scene_image(raster, export_options, false)
}

// A rendered scene passes through an eight-bit PARGB bitmap before
// GDI+ reads the straight channels for resampling or the codec trial.
fn read_gdiplus_scene(source: &mut image::RgbaImage) {
  for pixel in source.pixels_mut() {
    let [r, g, b, alpha] = pixel.0;
    let associated = associate_black_rgb([r, g, b], alpha, 127);
    let rgb = gdiplus_unassociate_rgb(associated, alpha);
    pixel.0[..3].copy_from_slice(&rgb);
  }
}

fn reassociate_gdiplus_scene(premultiplied: &mut image::RgbaImage) {
  for pixel in premultiplied.pixels_mut() {
    let [r, g, b, alpha] = pixel.0;
    if alpha != 0 && alpha != u8::MAX {
      let rgb = gdiplus_unassociate_rgb([r, g, b], alpha);
      pixel.0[..3].copy_from_slice(&associate_black_rgb(rgb, alpha, 0));
    }
  }
}

fn prepare_completed_scene_image(
  raster: DecodedRasterImage,
  export_options: RasterExportOptions,
  print_rgb_trial: bool,
) -> Result<PreparedRasterImage> {
  let mut rgba = raster.image.into_rgba8();
  let premultiplied = apply_black_matte(&rgba);
  if print_rgb_trial && export_options.profile.is_power_point_print() {
    // PowerPoint reads its 3-D text bitmap as 24-bit RGB through GDI+.
    // Both compression estimates see the Q15 conversion from PARGB.
    // The final JPEG still uses the original associated color plane.
    read_gdiplus_scene(&mut rgba);
  }
  encode_completed_scene(
    &rgba,
    premultiplied,
    raster.icc_profile,
    export_options,
    print_rgb_trial,
  )
}

fn encode_completed_scene(
  rgba: &image::RgbaImage,
  mut premultiplied: image::RgbaImage,
  icc_profile: Option<Vec<u8>>,
  export_options: RasterExportOptions,
  print_rgb_trial: bool,
) -> Result<PreparedRasterImage> {
  let quality = export_options.jpeg_quality.unwrap_or(75);
  let powerpoint_print = export_options.profile.is_power_point_print();
  let jpeg = if export_options.use_lossless_compression
    || (!print_rgb_trial
      && export_options.profile.is_office_fixed_output()
      && !export_options.profile.is_office_screen()
      && office_static_3d_prefers_lossless(&premultiplied, powerpoint_print))
  {
    None
  } else if powerpoint_print || print_rgb_trial {
    // Office analyzes straight RGB from the completed surface and counts
    // a JPEG trial against its bounded Flate estimate. The
    // gradient on a beveled card can fall outside the small-palette gate
    // but still compress cheaply. Association with black takes place when
    // writing the approved color stream.
    let selected = u64::from(rgba.width()) * u64::from(rgba.height()) * 3
      >= OFFICE_MIN_JPEG_SOURCE_BYTES
      && match word_print_codec::select(rgba) {
        word_print_codec::Selection::Lossless => false,
        word_print_codec::Selection::Jpeg => true,
        word_print_codec::Selection::JpegTrial { limit } => {
          encode_office_h2v2_jpeg(rgba, quality)?.len() < limit
        }
      };
    selected
      .then(|| encode_office_h2v2_jpeg(&premultiplied, quality))
      .transpose()?
  } else {
    // Screen and the remaining scene producers compare the completed color
    // representations. Ordinary Word Print sources have their own policy.
    let jpeg = encode_office_h2v2_jpeg(&premultiplied, quality)?;
    (jpeg.len() < deflated_rgb_size(&premultiplied)).then_some(jpeg)
  };
  let Some(jpeg) = jpeg else {
    if powerpoint_print || export_options.profile.is_power_point_screen() {
      // The PowerPoint Flate writer reads straight RGB from the completed
      // GDI+ premultiplied bitmap, then truncates its black association.
      // The soft mask comes from the original A8 plane.
      reassociate_gdiplus_scene(&mut premultiplied);
    }
    return prepare_sampled_image(
      PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(premultiplied), icc_profile),
      false,
      Some([0.0, 0.0, 0.0]),
    );
  };
  // Keep Office's encoded, black-associated color plane intact. The direct
  // writer carries the original A8 samples in an independent SMask and writes
  // `/Matte [0 0 0]`, so PDF readers undo the association after decoding and
  // interpolation instead of amplifying JPEG error through a CPU-side divide.
  prepare_encoded_jpeg_image_with_soft_mask(
    jpeg,
    icc_profile,
    rgba,
    export_options.allow_interpolation,
    false,
    Some([0.0, 0.0, 0.0]),
  )
}

fn export_wordprocessing_shape_story_image(
  mut raster: DecodedRasterImage,
  export_options: RasterExportOptions,
) -> Result<PreparedRasterImage> {
  if let Some(max_size) = export_options.max_size_px
    && let Some(target_size) = downsample_size(raster.image.dimensions(), max_size)
  {
    raster.image = resize_for_export(raster.image, target_size, export_options);
  }

  let rgba = resample_wordprocessing_shape_story_bitmap(&raster.image.to_rgba8());
  if export_options.use_lossless_compression {
    return prepare_sampled_image(
      PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(rgba), raster.icc_profile),
      export_options.allow_interpolation,
      None,
    );
  }

  let premultiplied = apply_black_matte(&rgba);
  let quality = export_options.jpeg_quality.unwrap_or(75);
  let jpeg = encode_office_h2v2_jpeg(&premultiplied, quality)?;
  let lossless_color_bytes = u64::from(rgba.width()) * u64::from(rgba.height()) * 3;
  if (jpeg.len() as u64) < lossless_color_bytes {
    // Office keeps the WPG color plane as DCT and associates its independent
    // A8 mask with black Matte (testWPGtextboxes objects 15/16). Preserve the
    // encoded samples: CPU-side unassociation would clip JPEG ringing before
    // the PDF reader can apply the mask and its interpolation contract.
    return prepare_encoded_jpeg_image_with_soft_mask(
      jpeg,
      raster.icc_profile,
      &rgba,
      export_options.allow_interpolation,
      false,
      Some([0.0, 0.0, 0.0]),
    );
  }

  prepare_sampled_image(
    PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(rgba), raster.icc_profile),
    false,
    None,
  )
}

fn resample_wordprocessing_shape_story_bitmap(source: &image::RgbaImage) -> image::RgbaImage {
  // testWPGtextboxes' opaque 39x29 PNG acquires an alpha ramp of 167/191/223
  // at the top-left/top/left edges in both Word's 96-DPI screen export and its
  // independent 200-DPI print export. That is rectangular WPG coverage at a
  // 1/8px horizontal and 1/4px vertical phase, not transparent source-image
  // padding: the print image is rescaled to 81x60 while retaining the same
  // three coverage values. Keep source sampling edge-clamped and apply the
  // geometric coverage separately.
  //
  // Word's screen export does not sample this WPG picture directly at 96 DPI.
  // Controlled print exports expose a 200-DPI color surface; feeding that
  // surface through Windows GDI+ bilinear scaling reproduces the screen color
  // plane substantially more closely than a one-stage draw. Recreate the same
  // two resolutions here. Lanczos3 is the closest available premultiplied
  // approximation to the first high-quality Windows resample; the second pass
  // is the observed bilinear reduction.
  let intermediate_width = (u64::from(source.width()) * 200 / 96).max(1) as u32;
  let intermediate_height = (u64::from(source.height()) * 200 / 96).max(1) as u32;
  let intermediate = resize_for_pdf(
    DynamicImage::ImageRgba8(source.clone()),
    (intermediate_width, intermediate_height),
  )
  .to_rgba8();

  // The color plane and the WPG surface coverage are independent. A GDI+
  // control sweep places the 200-to-96-DPI color reduction at 3/8 pixel on
  // both axes, while Word's alpha mask retains the original 1/8-by-1/4 edge
  // coverage measured above.
  const COLOR_PHASE: f64 = 3.0 / 8.0;
  const COVERAGE_DENOMINATOR: f64 = 32.0;
  image::RgbaImage::from_fn(source.width(), source.height(), |x, y| {
    let axis = |index: u32, target_size: u32, source_size: u32| {
      let position = ((f64::from(index) + 0.5 - COLOR_PHASE) * f64::from(source_size)
        / f64::from(target_size)
        - 0.5)
        .clamp(0.0, f64::from(source_size.saturating_sub(1)));
      let lower = position.floor() as u32;
      let upper = lower.saturating_add(1).min(source_size.saturating_sub(1));
      (lower, upper, position - f64::from(lower))
    };
    let (left, right, horizontal) = axis(x, source.width(), intermediate.width());
    let (top, bottom, vertical) = axis(y, source.height(), intermediate.height());
    let samples = [
      ((1.0 - horizontal) * (1.0 - vertical), (left, top)),
      (horizontal * (1.0 - vertical), (right, top)),
      ((1.0 - horizontal) * vertical, (left, bottom)),
      (horizontal * vertical, (right, bottom)),
    ];
    let mut weighted_alpha = 0.0;
    let mut weighted_premultiplied = [0.0; 3];
    for (weight, (sample_x, sample_y)) in samples {
      let pixel = intermediate.get_pixel(sample_x, sample_y);
      let alpha = f64::from(pixel[3]);
      weighted_alpha += weight * alpha;
      for (channel, sum) in weighted_premultiplied.iter_mut().enumerate() {
        *sum += weight * alpha * f64::from(pixel[channel]);
      }
    }
    if weighted_alpha <= f64::EPSILON {
      return Rgba([0, 0, 0, 0]);
    }
    let coverage_x = if x == 0 { 28.0 } else { COVERAGE_DENOMINATOR };
    let coverage_y = if y == 0 { 24.0 } else { COVERAGE_DENOMINATOR };
    let alpha = (weighted_alpha * coverage_x * coverage_y / COVERAGE_DENOMINATOR.powi(2))
      .round()
      .clamp(0.0, 255.0) as u8;
    let color =
      weighted_premultiplied.map(|sum| (sum / weighted_alpha).round().clamp(0.0, 255.0) as u8);
    Rgba([color[0], color[1], color[2], alpha])
  })
}

fn apply_black_matte(image: &image::RgbaImage) -> image::RgbaImage {
  black_matte_with_bias(image, 127)
}

fn black_matte_with_bias(image: &image::RgbaImage, rounding_bias: u16) -> image::RgbaImage {
  associated_plane(image, rounding_bias, 0)
}

fn associated_plane(image: &image::RgbaImage, rounding_bias: u16, clear: u8) -> image::RgbaImage {
  image::RgbaImage::from_fn(image.width(), image.height(), |x, y| {
    let [r, g, b, alpha] = image.get_pixel(x, y).0;
    if alpha == 0 {
      return Rgba([clear, clear, clear, 0]);
    }
    let [r, g, b] = associate_black_rgb([r, g, b], alpha, rounding_bias);
    Rgba([r, g, b, alpha])
  })
}

fn associate_black_rgb(rgb: [u8; 3], alpha: u8, rounding_bias: u16) -> [u8; 3] {
  rgb.map(|channel| ((u16::from(channel) * u16::from(alpha) + rounding_bias) / 255) as u8)
}

fn remove_black_matte_component(matted: u8, alpha: u8) -> u8 {
  // A black Matte associates a color sample with its soft-mask sample:
  // `matted = straight * alpha`. Undo that association before handing the
  // image to a backend that only accepts ordinary straight RGB plus SMask.
  // The alpha-zero color is unobservable, so choose zero deterministically.
  // This is the same rounded integer form used by Cairo's PDF image path.
  let alpha = u16::from(alpha);
  (u16::from(matted) * 255 + alpha / 2)
    .checked_div(alpha)
    .unwrap_or_default()
    .min(255) as u8
}

fn remove_black_matte(
  mut image: image::RgbImage,
  alpha_source: &image::RgbaImage,
) -> image::RgbImage {
  assert_eq!(image.dimensions(), alpha_source.dimensions());
  for (pixel, source) in image.pixels_mut().zip(alpha_source.pixels()) {
    for channel in &mut pixel.0 {
      *channel = remove_black_matte_component(*channel, source[3]);
    }
  }
  image
}

/// MSO's opaque source-PNG trial cost: independent classic-zlib streams over
/// packed BGR scanline groups. A group is flushed when appending another full
/// row would reach (not just exceed) the 128 KiB scratch buffer. The final PDF
/// instead writes a single RGB stream, so its length is not this decision cost.
fn office_png_trial_deflate_size(image: &image::RgbaImage) -> Option<usize> {
  const BUFFER_BYTES: usize = 128 * 1024;
  let row_bytes = (image.width() as usize).checked_mul(3)?;
  if row_bytes == 0 || row_bytes >= BUFFER_BYTES || image.height() == 0 {
    // The native estimator fails on an invalid/oversized row; its caller then
    // keeps JPEG. Return an explicit failed estimate, not an invented size.
    return None;
  }
  let buffer_bytes = row_bytes
    .checked_mul(image.height() as usize)?
    .min(BUFFER_BYTES);
  let mut bgr = Vec::with_capacity(buffer_bytes);
  let mut size = 0usize;
  for row in image.rows() {
    for pixel in row {
      bgr.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
    }
    if bgr.len() + row_bytes >= buffer_bytes {
      size = size.checked_add(office_deflate_size::compressed_size(&bgr))?;
      bgr.clear();
    }
  }
  if !bgr.is_empty() {
    size = size.checked_add(office_deflate_size::compressed_size(&bgr))?;
  }
  Some(size)
}

fn encode_office_screen_rgb_jpeg(
  straight: &image::RgbaImage,
  has_alpha: bool,
  quality: u8,
  jpeg_metadata_bytes: usize,
  matte_bias: u16,
) -> Result<Option<Vec<u8>>> {
  // The same BGR sample estimator also serves the Print classifier. Above
  // 128 KiB, Screen can choose DCT directly when the estimate exceeds 20%.
  let rgb_bytes = u64::from(straight.width()) * u64::from(straight.height()) * 3;
  let photographic = rgb_bytes > 128 * 1024
    && word_print_codec::estimated_lossless_size(straight)
      .is_some_and(|estimate| estimate as f32 > rgb_bytes as f32 * 0.2);
  let trial = if photographic {
    None
  } else {
    let lossless = office_png_trial_deflate_size(straight).unwrap_or(usize::MAX);
    let jpeg = encode_office_h2v2_jpeg(straight, quality)?;
    if jpeg.len().saturating_add(jpeg_metadata_bytes) >= lossless {
      return Ok(None);
    }
    Some(jpeg)
  };
  // The final color plane is encoded after association with its host's matte.
  if has_alpha {
    return encode_office_h2v2_jpeg(&black_matte_with_bias(straight, matte_bias), quality)
      .map(Some);
  }
  match trial {
    Some(jpeg) => Ok(Some(jpeg)),
    None => encode_office_h2v2_jpeg(straight, quality).map(Some),
  }
}

fn deflated_rgb_size(image: &image::RgbaImage) -> usize {
  let mut rgb = Vec::with_capacity(image.width() as usize * image.height() as usize * 3);
  for pixel in image.pixels() {
    rgb.extend_from_slice(&pixel.0[..3]);
  }

  // The direct writer's actual competing representation for ordinary exports.
  let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(6));
  encoder
    .write_all(&rgb)
    .expect("writing RGB bytes to an in-memory zlib stream cannot fail");
  encoder
    .finish()
    .expect("finishing an in-memory zlib stream cannot fail")
    .len()
}

fn office_fixed_output_prefers_lossless(
  image: &image::RgbaImage,
  export_options: RasterExportOptions,
  owner: RasterOwner,
  jpeg_has_real_physical_resolution: bool,
) -> bool {
  if !export_options.profile.is_office_fixed_output()
    || (export_options.profile.is_office_screen()
      && !export_options.profile.is_power_point_screen())
    || !matches!(
      owner,
      RasterOwner::Source
        | RasterOwner::MaterializedSourceRectangleCrop
        | RasterOwner::PowerPointStatic3d
    )
  {
    return false;
  }

  // WIC/GDI+ treats JFIF unit 0 as an aspect ratio only. Exact-config Office
  // matrices which changed only that byte show that a real DPI declaration
  // enters the photographic owner, while unit 0 and absent JFIF metadata keep
  // the same small logo in the content classifier.
  if jpeg_has_real_physical_resolution {
    return false;
  }

  // The transparent PowerPoint Screen source PNG path has already compared
  // its native trial sizes. This palette check serves the other raster owners.
  if export_options.profile.is_power_point_screen()
    && export_options.blip_compression_state != BlipCompressionState::Print
  {
    return false;
  }

  let metrics = if owner == RasterOwner::PowerPointStatic3d {
    // Scene3d_cropped_image exports DCT even though its transparent canvas
    // makes the full plane look like a >95% palette image. Only covered
    // samples describe the projected scene's color content.
    office_rgb_histogram_metrics_from_pixels(
      image
        .pixels()
        .filter(|pixel| pixel[3] != 0)
        .map(|pixel| [pixel[0], pixel[1], pixel[2]]),
    )
  } else {
    office_rgb_histogram_metrics(image)
  };
  // Microsoft's document-image compression algorithm first keeps images whose
  // 256 most common exact colors cover at least 95% of the samples on the
  // palette/lossless path. Indexed and true-color encodings of the same 254
  // colors produce the same Office PDF decision, so this is a pixel property,
  // not a PNG-format exception.
  if office_top_256_palette_gate_from_metrics(metrics) {
    return true;
  }

  // Non-palette PowerPoint Screen sources still use its JPEG path. The
  // small-raster and per-channel gates below are established by Print controls
  // and must not reclassify Screen images.
  if export_options.profile.is_power_point_screen() {
    return false;
  }

  // This is a preliminary gate for the remaining legacy owners. The complete
  // Word Print RGB policy is dispatched above: crossing 64 KiB starts a
  // bounded compression estimate and does not by itself select JPEG.
  // Unlike the color histogram, this gate owns the complete stored plane.
  let stored_samples = u64::from(image.width()) * u64::from(image.height());
  if stored_samples.saturating_mul(3) > OFFICE_SMALL_RASTER_UNCOMPRESSED_RGB_BYTES {
    return false;
  }

  // For the remaining small non-palette bitmaps, Office uses the three-channel
  // histogram described by Microsoft's document compression algorithm. A
  // controlled 138x126 interpolation matrix holds size and palette coverage
  // fixed: 60.3136% in the per-channel top ten stays Flate, while 59.6599%
  // switches to JPEG. Compare as exact integers at the 60% boundary.
  office_per_channel_top_10_gate_from_metrics(metrics)
}

fn office_static_3d_prefers_lossless(image: &image::RgbaImage, powerpoint_print: bool) -> bool {
  let stored_sample_count = u64::from(image.width()) * u64::from(image.height());
  if stored_sample_count.saturating_mul(3) <= OFFICE_SMALL_RASTER_UNCOMPRESSED_RGB_BYTES {
    return true;
  }
  // In PowerPoint Print the complete RGB plane participates in the palette
  // gate. A rotated line and its reflection occupy under 2% of the image:
  // its native Flate stream is larger than JPEG, and only the full plane
  // reaches 95% coverage by 256 colors. Screen still runs the size trial.
  // The size gate owns the complete stored RGB plane. Word's color classifier,
  // however, owns only samples which contribute to the independently stored
  // SMask: counting black-associated, fully transparent padding as image
  // content turns every sparse 3-D text surface into a false monochrome
  // positive. Exact-config Word controls with 44%--64% transparent padding
  // retain the full plane dimensions but select DCT from the covered colors.
  let metrics = office_rgb_histogram_with_canvas(
    image
      .pixels()
      .filter(|pixel| pixel[3] != 0)
      .map(|pixel| [pixel[0], pixel[1], pixel[2]]),
    powerpoint_print.then_some(stored_sample_count),
  );
  office_top_256_palette_gate_from_metrics(metrics)
    || office_per_channel_top_10_gate_from_metrics(metrics)
}

fn office_top_256_palette_gate_from_metrics(metrics: OfficeRgbHistogramMetrics) -> bool {
  metrics.top_256_color_samples.saturating_mul(100)
    >= metrics.palette_sample_count.saturating_mul(95)
}

fn office_per_channel_top_10_gate_from_metrics(metrics: OfficeRgbHistogramMetrics) -> bool {
  metrics.per_channel_top_10_samples.saturating_mul(5) >= metrics.sample_count.saturating_mul(9)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OfficeRgbHistogramMetrics {
  sample_count: u64,
  palette_sample_count: u64,
  top_256_color_samples: u64,
  per_channel_top_10_samples: u64,
}

fn office_rgb_histogram_metrics(image: &image::RgbaImage) -> OfficeRgbHistogramMetrics {
  office_rgb_histogram_metrics_from_pixels(
    image.pixels().map(|pixel| [pixel[0], pixel[1], pixel[2]]),
  )
}

fn office_rgb_histogram_metrics_from_pixels(
  pixels: impl Iterator<Item = [u8; 3]>,
) -> OfficeRgbHistogramMetrics {
  office_rgb_histogram_with_canvas(pixels, None)
}

fn office_rgb_histogram_with_canvas(
  pixels: impl Iterator<Item = [u8; 3]>,
  canvas_samples: Option<u64>,
) -> OfficeRgbHistogramMetrics {
  let mut sample_count = 0_u64;
  let mut channel_histograms = [[0_u64; 256]; 3];
  let mut exact_colors: HashMap<u32, u64> = HashMap::default();
  for pixel in pixels {
    sample_count += 1;
    for channel in 0..3 {
      channel_histograms[channel][usize::from(pixel[channel])] += 1;
    }
    let color = (u32::from(pixel[0]) << 16) | (u32::from(pixel[1]) << 8) | u32::from(pixel[2]);
    *exact_colors.entry(color).or_default() += 1;
  }

  let palette_sample_count = canvas_samples.unwrap_or(sample_count);
  if palette_sample_count > sample_count {
    *exact_colors.entry(0).or_default() += palette_sample_count - sample_count;
  }
  let per_channel_top_10_samples = channel_histograms
    .iter_mut()
    .map(|histogram| {
      histogram.sort_unstable();
      histogram[histogram.len() - 10..].iter().sum::<u64>()
    })
    .sum();
  let mut exact_counts = exact_colors.into_values().collect::<Vec<_>>();
  let top_256_color_samples = if exact_counts.len() <= 256 {
    palette_sample_count
  } else {
    let top_start = exact_counts.len() - 256;
    let _ = exact_counts.select_nth_unstable(top_start);
    exact_counts[top_start..].iter().sum()
  };

  OfficeRgbHistogramMetrics {
    sample_count,
    palette_sample_count,
    top_256_color_samples,
    per_channel_top_10_samples,
  }
}

fn downsample_size(size: (u32, u32), max_size: RasterPixelLimits) -> Option<(u32, u32)> {
  let (width, height) = size;
  let (max_width, max_height) = max_size.pixels();
  if width <= 50
    || height <= 50
    || (f64::from(width) <= max_width + 4.0 && f64::from(height) <= max_height + 4.0)
  {
    return None;
  }

  let scale = (max_width / f64::from(width)).min(max_height / f64::from(height));
  let target_width = (f64::from(width) * scale).round() as u32;
  let target_height = (f64::from(height) * scale).round() as u32;
  (target_width > 0 && target_height > 0).then_some((target_width, target_height))
}

fn downsample_office_fixed_output(
  size: (u32, u32),
  display_surface: RasterPixelLimits,
  allocation_tolerance: u32,
) -> Option<(u32, u32)> {
  let (width, height) = size;
  let (surface_width, surface_height) = display_surface.pixels();
  if width <= 50
    || height <= 50
    || (f64::from(width) <= surface_width + f64::from(allocation_tolerance)
      && f64::from(height) <= surface_height + f64::from(allocation_tolerance))
  {
    return None;
  }

  // The DrawingML/VML display frame owns Office's fixed-output bitmap surface.
  // Its axes can intentionally differ from the embedded source aspect ratio;
  // fitting the source proportionally a second time changes the device width.
  // Never enlarge a source axis, but otherwise allocate both frame axes
  // independently at the profile's device density.
  let target_width = (surface_width.round() as u32).clamp(1, width);
  let target_height = (surface_height.round() as u32).clamp(1, height);
  (target_width != width || target_height != height).then_some((target_width, target_height))
}

fn resize_for_export(
  image: DynamicImage,
  target_size: (u32, u32),
  export_options: RasterExportOptions,
) -> DynamicImage {
  if export_options.use_gdiplus_jpeg_resampler {
    resize_for_gdiplus_bitmap(image, target_size)
  } else if export_options.profile.is_office_screen() {
    resize_for_office_screen(image, target_size)
  } else {
    resize_for_pdf(image, target_size)
  }
}

const GDIPLUS_FIXED_ONE: i64 = 1 << 16;
const GDIPLUS_FIXED_HALF: i64 = GDIPLUS_FIXED_ONE / 2;

#[derive(Clone, Copy, Debug)]
struct GdiplusAreaSpan {
  left: i64,
  right: i64,
  first: u32,
  last: u32,
}

#[derive(Debug)]
struct GdiplusAreaAxis {
  spans: Vec<GdiplusAreaSpan>,
  reciprocal: u64,
}

fn resize_for_gdiplus_bitmap(image: DynamicImage, target_size: (u32, u32)) -> DynamicImage {
  let source_size = image.dimensions();
  if source_size.0.max(source_size.1) < GDIPLUS_BITMAP_AREA_THRESHOLD {
    let source = image.into_rgba8();
    if source.pixels().all(|pixel| pixel[3] == 255) {
      return DynamicImage::ImageRgba8(resize_gdiplus_bilinear(source, target_size));
    }
    return resize_for_office_screen(DynamicImage::ImageRgba8(source), target_size);
  }
  resize_for_gdiplus_fixed_area(image, target_size)
}

fn resize_for_gdiplus_argb_bitmap(image: DynamicImage, target_size: (u32, u32)) -> DynamicImage {
  if !image.color().has_alpha() {
    return resize_for_gdiplus_bitmap(image, target_size);
  }
  let source = image.into_rgba8();
  if source.pixels().all(|pixel| pixel[3] == u8::MAX) {
    return resize_for_gdiplus_bitmap(DynamicImage::ImageRgba8(source), target_size);
  }
  // Bitmap(Image,w,h) filters associated color and alpha with its bilinear
  // or area kernel, then exposes straight RGB through GDI+'s truncated Q15
  // reciprocal. The same 419/420 boundary applies to transparent sources.
  // Wine gdiplus/image.c getpixel_32bppPARGB documents the same conversion.
  // Native Word Print, PowerPoint Screen and Excel Screen captures verify the samples.
  if source.width().max(source.height()) < GDIPLUS_BITMAP_AREA_THRESHOLD {
    return DynamicImage::ImageRgba8(resize_gdiplus_straight_rgba_bilinear(source, target_size));
  }
  let associated = apply_black_matte(&source);
  let mut resized =
    resize_for_gdiplus_fixed_area(DynamicImage::ImageRgba8(associated), target_size).into_rgba8();
  for pixel in resized.pixels_mut() {
    let [r, g, b, alpha] = pixel.0;
    let rgb = gdiplus_unassociate_rgb([r, g, b], alpha);
    pixel.0[..3].copy_from_slice(&rgb);
  }
  DynamicImage::ImageRgba8(resized)
}

fn resize_for_word_screen_bitmap(image: DynamicImage, target_size: (u32, u32)) -> DynamicImage {
  let source_size = image.dimensions();
  if source_size.0.max(source_size.1) < GDIPLUS_BITMAP_AREA_THRESHOLD {
    if image.color() == image::ColorType::Rgb8 {
      return DynamicImage::ImageRgba8(resize_gdiplus_bilinear(image.into_rgba8(), target_size));
    }
    return resize_for_office_screen(image, target_size);
  }
  if !image.color().has_alpha() {
    return resize_for_gdiplus_fixed_area(image, target_size);
  }

  // PNG controls at 419/420 on either axis expose the same Q16 area kernel
  // as large Word Print JPEGs; reduced palette TIFF RGB also matches exactly.
  // Filter associated color and coverage together;
  // hidden RGB must not leak through a transparent sample. This helper keeps
  // the caller's straight-alpha contract: its later black-matte association
  // exactly recovers every filtered associated byte (including partial alpha).
  let associated = apply_black_matte(&image.to_rgba8());
  let mut resized =
    resize_for_gdiplus_fixed_area(DynamicImage::ImageRgba8(associated), target_size).to_rgba8();
  for pixel in resized.pixels_mut() {
    let alpha = pixel[3];
    for channel in &mut pixel.0[..3] {
      *channel = remove_black_matte_component(*channel, alpha);
    }
  }
  DynamicImage::ImageRgba8(resized)
}

fn resize_for_gdiplus_fixed_area(image: DynamicImage, target_size: (u32, u32)) -> DynamicImage {
  let source = image.into_rgba8();
  let (width, height) = target_size;
  let mut output = image::RgbaImage::new(width, height);
  if !gdiplus_filter_area(
    source.dimensions(),
    target_size,
    |x, y| source.get_pixel(x, y).0,
    |x, y, sample| output.put_pixel(x, y, Rgba(sample)),
  ) {
    return DynamicImage::ImageRgba8(source);
  }
  DynamicImage::ImageRgba8(output)
}

fn resize_gdiplus_rgb_window(
  image: DynamicImage,
  [left, top, width, height]: [u32; 4],
  target: (u32, u32),
) -> DynamicImage {
  // Excel and PowerPoint Screen crop controls match GDI+ DrawImage with an
  // integer source rectangle. The large-bitmap path area-filters the whole
  // source before bilinear placement of the window on the 24-bit destination.
  let source = image.dimensions();
  let axis = |full: u32, start: u32, extent: u32, samples: u32| {
    let scale = gdiplus_round_down_f32(f64::from(samples) / f64::from(extent));
    let scaled = gdiplus_round_down_f32(f64::from(full) * f64::from(scale));
    let origin = gdiplus_round_down_f32(f64::from(start) * f64::from(scale));
    let inverse = gdiplus_round_down_f32(f64::from(extent) / f64::from(samples));
    let step = gdiplus_round_down_f32(f64::from(scale) * f64::from(inverse));
    ((scaled.round() as u32).clamp(1, full), origin, step)
  };
  let (prescaled_width, x, step_x) = axis(source.0, left, width, target.0);
  let (prescaled_height, y, step_y) = axis(source.1, top, height, target.1);
  let grayscale = image.color() == ColorType::L8;
  let reduced =
    resize_for_gdiplus_fixed_area(image, (prescaled_width, prescaled_height)).into_rgba8();
  let window = DynamicImage::ImageRgba8(gdiplus_bilinear_rgb_window(
    &reduced,
    target,
    [x, y],
    [step_x, step_y],
  ));
  if grayscale {
    DynamicImage::ImageLuma8(window.into_luma8())
  } else {
    DynamicImage::ImageRgb8(window.into_rgb8())
  }
}

fn gdiplus_filter_area<const CHANNELS: usize>(
  (source_width, source_height): (u32, u32),
  (target_width, target_height): (u32, u32),
  source: impl Fn(u32, u32) -> [u8; CHANNELS],
  mut output: impl FnMut(u32, u32, [u8; CHANNELS]),
) -> bool {
  let Some(horizontal_axis) = gdiplus_area_axis(source_width, target_width) else {
    return false;
  };
  let Some(vertical_axis) = gdiplus_area_axis(source_height, target_height) else {
    return false;
  };
  // `Bitmap(Image, width, height)` is the byte-exact producer for every
  // reduced Word Print JPEG in the controlled host/content/scale matrix. Its
  // large-bitmap path is a separable pixel-area scaler, implemented with two
  // independently truncated 16.16 factors. An exact impulse/ramp/checker
  // matrix fixes all observable arithmetic below: source coverage uses
  // `floor(src * 2^16 / dst)`, normalization uses
  // `floor(dst * 2^16 / src)`, and each pass rounds the Q32 product once.
  let mut horizontal = Vec::with_capacity(target_width as usize * source_height as usize);
  for y in 0..source_height {
    for span in &horizontal_axis.spans {
      let mut components = [0_u128; CHANNELS];
      for source_x in span.first..=span.last {
        let weight = gdiplus_area_overlap(*span, source_x);
        for (component, sample) in components.iter_mut().zip(source(source_x, y)) {
          *component += u128::from(sample) * u128::from(weight);
        }
      }
      horizontal
        .push(components.map(|sum| gdiplus_area_component(sum, horizontal_axis.reciprocal)));
    }
  }
  for (y, span) in (0..target_height).zip(&vertical_axis.spans) {
    for x in 0..target_width {
      let mut components = [0_u128; CHANNELS];
      for source_y in span.first..=span.last {
        let weight = gdiplus_area_overlap(*span, source_y);
        let pixel = horizontal[source_y as usize * target_width as usize + x as usize];
        for (component, sample) in components.iter_mut().zip(pixel) {
          *component += u128::from(sample) * u128::from(weight);
        }
      }
      output(
        x,
        y,
        components.map(|sum| gdiplus_area_component(sum, vertical_axis.reciprocal)),
      );
    }
  }
  true
}

fn gdiplus_area_axis(source: u32, target: u32) -> Option<GdiplusAreaAxis> {
  if source == 0 || target == 0 || target > source {
    return None;
  }
  let fixed_one = u64::try_from(GDIPLUS_FIXED_ONE).ok()?;
  let step = u64::from(source).checked_mul(fixed_one)? / u64::from(target);
  let reciprocal = u64::from(target).checked_mul(fixed_one)? / u64::from(source);
  let step = i64::try_from(step).ok()?;
  if step <= 0 || reciprocal == 0 {
    return None;
  }

  let mut spans = Vec::with_capacity(usize::try_from(target).ok()?);
  for destination in 0..target {
    let left = (-GDIPLUS_FIXED_HALF).checked_add(i64::from(destination).checked_mul(step)?)?;
    let right = left.checked_add(step)?;
    let first = (left + GDIPLUS_FIXED_HALF)
      .div_euclid(GDIPLUS_FIXED_ONE)
      .clamp(0, i64::from(source - 1)) as u32;
    let last = (right + GDIPLUS_FIXED_HALF - 1)
      .div_euclid(GDIPLUS_FIXED_ONE)
      .clamp(0, i64::from(source - 1)) as u32;
    spans.push(GdiplusAreaSpan {
      left,
      right,
      first,
      last,
    });
  }
  Some(GdiplusAreaAxis { spans, reciprocal })
}

fn gdiplus_area_overlap(span: GdiplusAreaSpan, sample: u32) -> u64 {
  let center = i64::from(sample) * GDIPLUS_FIXED_ONE;
  let left = span.left.max(center - GDIPLUS_FIXED_HALF);
  let right = span.right.min(center + GDIPLUS_FIXED_HALF);
  u64::try_from((right - left).max(0)).unwrap_or(0)
}

fn gdiplus_area_component(accumulated: u128, reciprocal: u64) -> u8 {
  let value = (accumulated * u128::from(reciprocal) + (1_u128 << 31)) >> 32;
  u8::try_from(value).unwrap_or(u8::MAX)
}

fn resize_for_office_screen(image: DynamicImage, target_size: (u32, u32)) -> DynamicImage {
  let source = image.to_rgba8();
  let (source_width, source_height) = source.dimensions();
  let (target_width, target_height) = target_size;
  if source_width == 0 || source_height == 0 || target_width == 0 || target_height == 0 {
    return DynamicImage::ImageRgba8(source);
  }

  // GDI+ DrawImage maps integer destination coordinates through the inverse
  // transform without adding a half pixel. Its default Graphics state uses
  // bilinear interpolation; Wine and libgdiplus preserve the same contract.
  // Controlled Office screen exports make both parts observable: a 116x72
  // alpha impulse reduced to 55x34 yields alpha 97 at x=24 and 165 at y=14,
  // exactly the four-point weights for 24*116/55 and 14*72/34.
  DynamicImage::ImageRgba8(image::RgbaImage::from_fn(
    target_width,
    target_height,
    |x, y| {
      let source_x = x as f64 * f64::from(source_width) / f64::from(target_width);
      let source_y = y as f64 * f64::from(source_height) / f64::from(target_height);
      gdiplus_bilinear_sample(&source, source_x, source_y)
    },
  ))
}

fn gdiplus_bilinear_sample(source: &image::RgbaImage, x: f64, y: f64) -> Rgba<u8> {
  let left = x.floor() as u32;
  let top = y.floor() as u32;
  let right = x.ceil() as u32;
  let bottom = y.ceil() as u32;
  let horizontal = x - x.floor();
  let vertical = y - y.floor();
  let sample = |sample_x: u32, sample_y: u32| {
    source
      .get_pixel(
        sample_x.min(source.width().saturating_sub(1)),
        sample_y.min(source.height().saturating_sub(1)),
      )
      .0
  };
  let samples = [
    sample(left, top),
    sample(right, top),
    sample(left, bottom),
    sample(right, bottom),
  ];
  let weights = [
    (1.0 - horizontal) * (1.0 - vertical),
    horizontal * (1.0 - vertical),
    (1.0 - horizontal) * vertical,
    horizontal * vertical,
  ];
  let alpha = samples
    .iter()
    .zip(weights)
    .map(|(sample, weight)| f64::from(sample[3]) * weight)
    .sum::<f64>();
  if alpha <= f64::EPSILON {
    return Rgba([0; 4]);
  }
  let mut result = [0_u8; 4];
  result[3] = alpha.round().clamp(0.0, 255.0) as u8;
  for channel in 0..3 {
    let premultiplied = samples
      .iter()
      .zip(weights)
      .map(|(sample, weight)| f64::from(sample[channel]) * f64::from(sample[3]) / 255.0 * weight)
      .sum::<f64>();
    result[channel] = (premultiplied * 255.0 / alpha).round().clamp(0.0, 255.0) as u8;
  }
  Rgba(result)
}

fn resize_for_pdf(image: DynamicImage, target_size: (u32, u32)) -> DynamicImage {
  if !image.color().has_alpha() {
    return image.resize_exact(target_size.0, target_size.1, FilterType::Lanczos3);
  }

  let source = image.to_rgba8();
  if source.pixels().all(|pixel| pixel[3] == 255) {
    return DynamicImage::ImageRgba8(source).resize_exact(
      target_size.0,
      target_size.1,
      FilterType::Lanczos3,
    );
  }

  // LibreOffice's convolution scaler operates N32BitTcRgba in premultiplied
  // space. This also matches Word's transparent bitmap XObjects: hidden RGB
  // samples cannot bleed into a partially covered edge during downsampling.
  let premultiplied = apply_black_matte(&source);
  let mut resized = DynamicImage::ImageRgba8(premultiplied)
    .resize_exact(target_size.0, target_size.1, FilterType::Lanczos3)
    .to_rgba8();
  for pixel in resized.pixels_mut() {
    let alpha = pixel[3];
    for channel in &mut pixel.0[..3] {
      *channel = remove_black_matte_component(*channel, alpha);
    }
  }
  DynamicImage::ImageRgba8(resized)
}

fn encode_jpeg(image: &image::DynamicImage, quality: u8) -> Result<Vec<u8>> {
  match image {
    DynamicImage::ImageRgba8(rgba) => encode_office_h2v2_jpeg(rgba, quality),
    DynamicImage::ImageRgb8(rgb) => super::jpeg_islow_encoder::encode_rgb_h2v2(rgb, quality)
      .ok_or_else(|| PdfError::Image("failed to encode RGB JPEG image".into())),
    _ => encode_office_h2v2_jpeg(&image.to_rgba8(), quality),
  }
}

fn encode_office_h2v2_jpeg(image: &image::RgbaImage, quality: u8) -> Result<Vec<u8>> {
  super::jpeg_islow_encoder::encode_rgba_h2v2(image, quality).ok_or_else(|| {
    PdfError::Image("failed to encode bounded Office baseline JPEG image".to_string())
  })
}

/// Reproduce PowerPoint's fixed-output treatment of bitmap pixels lifted from
/// an ActiveX WMF preview: JPEG-compress the WMF DIB color plane while
/// preserving its alpha plane exactly.
pub(super) fn recompress_metafile_bitmap_png(data: &[u8], quality: u8) -> Result<Vec<u8>> {
  let original = decode_dynamic_image(data, RasterImageFormat::Png)?
    .image
    .to_rgba8();
  let (width, height) = original.dimensions();
  let jpeg = encode_office_h2v2_jpeg(&original, quality)?;
  let recompressed = decode_dynamic_image(&jpeg, RasterImageFormat::Jpeg)?
    .image
    .to_rgb8();
  let opaque = original.pixels().all(|pixel| pixel[3] == u8::MAX);
  let mut output = Vec::new();
  if opaque {
    PngEncoder::new(&mut output)
      .write_image(recompressed.as_raw(), width, height, ColorType::Rgb8.into())
      .map_err(|err| PdfError::Image(format!("failed to encode ActiveX bitmap PNG: {err}")))?;
  } else {
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for (color, source) in recompressed.pixels().zip(original.pixels()) {
      rgba.extend_from_slice(&[color[0], color[1], color[2], source[3]]);
    }
    PngEncoder::new(&mut output)
      .write_image(&rgba, width, height, ColorType::Rgba8.into())
      .map_err(|err| PdfError::Image(format!("failed to encode ActiveX bitmap PNG: {err}")))?;
  }
  Ok(output)
}

fn decode_png_relaxed(data: &[u8]) -> std::result::Result<PdfRasterImage, String> {
  let mut decoder = png::Decoder::new(Cursor::new(data));
  decoder.ignore_checksums(true);
  decoder.set_transformations(png::Transformations::normalize_to_color8());
  let mut reader = decoder.read_info().map_err(|err| err.to_string())?;
  let buffer_size = reader
    .output_buffer_size()
    .ok_or_else(|| "PNG output buffer size is unavailable".to_string())?;
  let mut buffer = vec![0; buffer_size];
  let info = reader
    .next_frame(&mut buffer)
    .map_err(|err| err.to_string())?;
  buffer.truncate(info.buffer_size());
  Ok(PdfRasterImage::from_png_frame(
    info.width,
    info.height,
    info.color_type,
    &buffer,
  ))
}

fn image_format_from_content_type(content_type: &str) -> Option<RasterImageFormat> {
  match content_type {
    "image/png" => Some(RasterImageFormat::Png),
    "image/jpeg" | "image/jpg" => Some(RasterImageFormat::Jpeg),
    "image/gif" => Some(RasterImageFormat::Gif),
    "image/bmp" | "image/x-bmp" | "image/x-ms-bmp" => Some(RasterImageFormat::Bmp),
    "image/tif" | "image/tiff" => Some(RasterImageFormat::Tiff),
    "image/webp" => Some(RasterImageFormat::WebP),
    _ => None,
  }
}

pub(super) fn raster_format(data: &[u8], content_type: Option<&str>) -> Option<RasterImageFormat> {
  // Office and LibreOffice discover an image decoder from the stream's
  // identifying bytes. The package media type remains the fallback for
  // formats whose bytes are not recognized, so malformed declared PNGs still
  // fail through the PNG decoder instead of being accepted as unknown data.
  image::guess_format(data)
    .ok()
    .or_else(|| content_type.and_then(image_format_from_content_type))
}

#[derive(Clone, Debug)]
struct PdfRasterImage {
  pixels: Arc<PdfRasterPixels>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PdfRasterPixels {
  pub(super) width: u32,
  pub(super) height: u32,
  pub(super) rgb: Vec<u8>,
  pub(super) alpha: Option<Vec<u8>>,
  pub(super) icc_profile: Option<Vec<u8>>,
}

impl PdfRasterImage {
  fn from_dynamic_with_icc(image: image::DynamicImage, icc_profile: Option<Vec<u8>>) -> Self {
    Self::from_dynamic_with_icc_and_hidden_rgb(image, icc_profile, Some([0; 3]))
  }

  fn from_dynamic_preserving_hidden_rgb(
    image: image::DynamicImage,
    icc_profile: Option<Vec<u8>>,
  ) -> Self {
    Self::from_dynamic_with_icc_and_hidden_rgb(image, icc_profile, None)
  }

  fn from_dynamic_with_icc_and_hidden_rgb(
    image: image::DynamicImage,
    icc_profile: Option<Vec<u8>>,
    hidden_rgb: Option<[u8; 3]>,
  ) -> Self {
    let (width, height) = image.dimensions();
    if let DynamicImage::ImageRgb8(rgb) = image {
      return Self {
        pixels: Arc::new(PdfRasterPixels {
          width,
          height,
          rgb: rgb.into_raw(),
          alpha: None,
          icc_profile,
        }),
      };
    }
    let rgba = image.into_rgba8();
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    let mut alpha = Vec::with_capacity(width as usize * height as usize);
    let mut opaque = true;

    for Rgba([r, g, b, a]) in rgba.pixels() {
      let sample = if *a == 0
        && let Some(hidden) = hidden_rgb
      {
        hidden
      } else {
        [*r, *g, *b]
      };
      rgb.extend_from_slice(&sample);
      alpha.push(*a);
      opaque &= *a == u8::MAX;
    }

    Self {
      pixels: Arc::new(PdfRasterPixels {
        width,
        height,
        rgb,
        alpha: (!opaque).then_some(alpha),
        icc_profile,
      }),
    }
  }

  fn from_png_frame(width: u32, height: u32, color_type: png::ColorType, data: &[u8]) -> Self {
    let pixel_count = width as usize * height as usize;
    let mut rgb = Vec::with_capacity(pixel_count * 3);
    let mut alpha = Vec::with_capacity(pixel_count);
    let mut opaque = true;

    match color_type {
      png::ColorType::Grayscale => {
        for value in data {
          rgb.extend_from_slice(&[*value, *value, *value]);
        }
      }
      png::ColorType::GrayscaleAlpha => {
        for pixel in data.as_chunks::<2>().0.iter() {
          rgb.extend_from_slice(&visible_rgb(pixel[0], pixel[0], pixel[0], pixel[1]));
          alpha.push(pixel[1]);
          opaque &= pixel[1] == u8::MAX;
        }
      }
      png::ColorType::Rgb => {
        rgb.extend_from_slice(data);
      }
      png::ColorType::Rgba => {
        for pixel in data.as_chunks::<4>().0.iter() {
          rgb.extend_from_slice(&visible_rgb(pixel[0], pixel[1], pixel[2], pixel[3]));
          alpha.push(pixel[3]);
          opaque &= pixel[3] == u8::MAX;
        }
      }
      png::ColorType::Indexed => {}
    }

    Self {
      pixels: Arc::new(PdfRasterPixels {
        width,
        height,
        rgb,
        alpha: (!opaque && !alpha.is_empty()).then_some(alpha),
        icc_profile: None,
      }),
    }
  }

  fn from_rgb_with_alpha(
    mut rgb: image::RgbImage,
    alpha_source: &image::RgbaImage,
    icc_profile: Option<Vec<u8>>,
  ) -> Self {
    debug_assert_eq!(rgb.dimensions(), alpha_source.dimensions());
    let (width, height) = rgb.dimensions();
    for (pixel, alpha) in rgb.pixels_mut().zip(alpha_source.pixels()) {
      pixel.0 = visible_rgb(pixel[0], pixel[1], pixel[2], alpha[3]);
    }
    let alpha = alpha_source
      .pixels()
      .map(|pixel| pixel[3])
      .collect::<Vec<_>>();
    let opaque = alpha.iter().all(|alpha| *alpha == u8::MAX);
    Self {
      pixels: Arc::new(PdfRasterPixels {
        width,
        height,
        rgb: rgb.into_raw(),
        alpha: (!opaque).then_some(alpha),
        icc_profile,
      }),
    }
  }
}

fn visible_rgb(red: u8, green: u8, blue: u8, alpha: u8) -> [u8; 3] {
  if alpha == 0 {
    [0, 0, 0]
  } else {
    [red, green, blue]
  }
}

impl Hash for PdfRasterImage {
  fn hash<H: Hasher>(&self, state: &mut H) {
    self.pixels.width.hash(state);
    self.pixels.height.hash(state);
    self.pixels.rgb.hash(state);
    self.pixels.alpha.hash(state);
    self.pixels.icc_profile.hash(state);
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use image::codecs::{jpeg::JpegEncoder as ImageJpegEncoder, tiff::TiffEncoder};
  use libjpeg_turbo_rs::{PixelFormat, Subsampling, compress, compress_progressive};

  #[test]
  fn word_border_tile_resolution_is_shared_only_within_a_page_and_brush() {
    let kind = Some("application/vnd.ooxmlsdk.wordprocessing-stroked-border+png");
    let mut set = ImageSet::default();
    let smaller = (5.76, 2.999_98);
    let larger = (5.76, 3.0);
    set.observe_word_border_tile(0, b"black", kind, smaller);
    set.observe_word_border_tile(0, b"red", kind, smaller);
    set.observe_word_border_tile(1, b"black", kind, smaller);
    set.observe_word_border_tile(0, b"black", kind, larger);
    set.observe_word_border_tile(0, b"red", Some("image/png"), larger);
    assert_eq!(set.word_border_tiles[&0][b"black".as_slice()], larger);
    assert_eq!(set.word_border_tiles[&0][b"red".as_slice()], smaller);
    assert_eq!(set.word_border_tiles[&1][b"black".as_slice()], smaller);
  }

  #[test]
  fn office_jpeg_keeps_cmyk_ink_polarity_and_uses_the_office_color_table() {
    // Supply four constant planes directly. APP14 transform 2 marks YCCK,
    // whose first three channels are the YCbCr representation of the inks.
    for (transform, samples, inks) in [
      (0, [255, 255, 255, 255], [0, 0, 0, 0]),
      (0, [255, 127, 0, 191], [0, 128, 255, 64]),
      (2, [0, 128, 128, 0], [0, 0, 0, 255]),
      (2, [76, 85, 255, 255], [255, 0, 0, 0]),
    ] {
      let mut data = compress(
        &samples.repeat(64),
        8,
        8,
        PixelFormat::Cmyk,
        100,
        Subsampling::S444,
      )
      .unwrap();
      let app14 = data.windows(5).position(|part| part == b"Adobe").unwrap();
      data[app14 + 11] = transform;
      let expected_space = if transform == 2 {
        ColorSpace::YCCK
      } else {
        ColorSpace::CMYK
      };
      assert_eq!(
        open_jpeg(&data).unwrap().0.input_colorspace(),
        Some(expected_space)
      );
      let decoded = decode_gdiplus_jpeg(&data).unwrap();
      assert!(decoded.icc_profile.is_none());
      let expected = cmyk::to_rgb(&inks);
      for pixel in decoded.image.as_rgb8().unwrap().pixels() {
        for (&sample, &reference) in pixel.0.iter().zip(&expected) {
          assert!(
            sample.abs_diff(reference) <= 2,
            "{inks:?}: {pixel:?} vs {expected:?}"
          );
        }
      }
    }
  }

  #[test]
  fn lossless_office_jpeg_preserves_wide_grayscale_rows() {
    let samples: Vec<_> = (0..16_385).map(|x| (x % 251) as u8).collect();
    let data =
      libjpeg_turbo_rs::compress_lossless(&samples, samples.len(), 1, PixelFormat::Grayscale)
        .unwrap();
    let decoded = decode_gdiplus_jpeg(&data).unwrap();
    assert_eq!(decoded.image.dimensions(), (16_385, 1));
    assert_eq!(decoded.image.as_bytes(), samples);
  }

  #[test]
  fn progressive_office_jpeg_preserves_gray_and_rgb_dimensions() {
    for (color, samples, expected) in [
      (PixelFormat::Grayscale, vec![95], ColorType::L8),
      (PixelFormat::Rgb, vec![24, 80, 139], ColorType::Rgb8),
    ] {
      let data = compress_progressive(
        &samples.repeat(13 * 7),
        13,
        7,
        color,
        100,
        Subsampling::S444,
      )
      .unwrap();
      let decoded = decode_gdiplus_jpeg(&data).unwrap();
      assert_eq!(decoded.image.dimensions(), (13, 7));
      assert_eq!(decoded.image.color(), expected);
      for (&actual, &reference) in decoded.image.as_bytes().iter().zip(samples.iter().cycle()) {
        assert!(actual.abs_diff(reference) <= 1);
      }
    }
  }

  #[test]
  fn stroked_border_sampling_matches_native_screen_and_print_masks() {
    let source = image::RgbaImage::from_fn(48, 25, |x, y| {
      let covered = y < 24 && matches!((683 + x + y + 6) % 48, 0 | 6 | 12 | 18 | 24 | 36);
      Rgba([0, 0, 0, if covered { 255 } else { 0 }])
    });
    // Independent Office PDF masks for the same 600-DPI source brush.
    for (width, expected) in [
      (7, vec![".#.....", ".......", ".#.....", "#......"]),
      (
        16,
        vec![
          "................",
          "................",
          "................",
          "................",
          "..#...#.#.#.#.#.",
          ".#...#.#.#.#.#..",
          "#...#.#.#.#.#...",
          "...#.#.#.#.#...#",
        ],
      ),
    ] {
      let sampled = sample_word_stroked_border(&source, width, expected.len() as u32);
      for (row, expected) in sampled.rows().zip(expected) {
        let actual: String = row
          .map(|pixel| if pixel[3] == 255 { '#' } else { '.' })
          .collect();
        assert_eq!(actual, expected);
      }
    }
  }

  #[test]
  fn stroked_border_allocation_keeps_native_float_resolution_boundaries() {
    // Independent MSO entry/final captures: identical 25x25 corner sources,
    // varied page phases, Screen/Print. Display extents are captured FLOAT
    // bits, not decimal PDF bounds or inferred transparent-resource sizes.
    for (width_bits, height_bits, expected) in [
      (0x403f_ffe0, 0x403f_ffe0, (3, 3)),
      (0x4041_8980, 0x403f_ffe0, (4, 3)),
      (0x403f_ffe0, 0x4040_0040, (3, 4)),
      (0x4041_8980, 0x4040_0040, (4, 4)),
      (0x403f_ffe0, 0x4040_0000, (3, 4)),
    ] {
      let size = WordStrokedBorderSize {
        width_bits,
        height_bits,
        dpi: 96,
      };
      assert_eq!(size.pixels((25, 25)), expected);
      assert_eq!(
        WordStrokedBorderSize { dpi: 200, ..size }.pixels((25, 25)),
        (8, 8)
      );
    }
  }

  #[test]
  fn sampled_matte_follows_normalized_soft_mask_presence() {
    for alpha in [0, 128, 255] {
      let rgba = image::RgbaImage::from_pixel(2, 1, Rgba([40, 80, 120, alpha]));
      let image = PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(rgba), None);
      let expected = image.clone();
      let prepared = prepare_sampled_image(image, false, Some([0.0; 3])).unwrap();
      assert_sampled_image(&prepared, &expected, false);
      assert_eq!(prepared.direct().matte, (alpha != 255).then_some([0.0; 3]));
      assert_eq!(prepared.direct().alpha().is_some(), alpha != 255);
    }
  }

  fn metafile_test_options() -> RasterExportOptions {
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    RasterExportOptions::new(&options, 72.0, 72.0)
  }

  #[test]
  fn word_screen_metafile_keeps_its_device_grid_and_independent_alpha() {
    let mut options = metafile_test_options();
    options.profile = RasterExportProfile::MicrosoftOfficeFixedOutput {
      document_kind: PdfDocumentKind::Docx,
      optimize_for: PdfOptimizeFor::Screen,
    };
    options.jpeg_quality = Some(59);
    let source = image::RgbaImage::from_fn(102, 65, |x, y| {
      Rgba([(x * 2) as u8, (y * 3) as u8, (x + y) as u8, 128])
    });
    let image = PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(source), None);
    let expected_alpha = image.pixels.alpha.clone();
    let prepared = prepare_metafile_preview(image.clone(), options, false).unwrap();
    assert_eq!(
      (prepared.direct().width, prepared.direct().height),
      (102, 65)
    );
    assert!(matches!(
      prepared.direct().encoding,
      DirectRasterEncoding::Dct { .. }
    ));
    assert_eq!(prepared.direct().alpha(), expected_alpha.as_deref());
    assert!(prepared.direct().interpolate);
    assert!(!prepared.direct().soft_mask_interpolate);
    assert_eq!(prepared.direct().matte, Some([0.0; 3]));
    // Print retains its independently established lossless preview policy.
    let print = prepare_metafile_preview(image, metafile_test_options(), false).unwrap();
    assert!(matches!(
      print.direct().encoding,
      DirectRasterEncoding::Sampled { .. }
    ));
    let flat = PdfRasterImage::from_dynamic_with_icc(
      DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        102,
        65,
        Rgba([200, 50, 150, 128]),
      )),
      None,
    );
    let flat = prepare_metafile_preview(flat, options, false).unwrap();
    assert!(matches!(
      flat.direct().encoding,
      DirectRasterEncoding::Sampled { .. }
    ));
    assert!(!flat.direct().interpolate);
  }

  #[test]
  fn metafile_preview_associates_color_and_declares_matte_together() {
    let rgba = image::RgbaImage::from_raw(
      4,
      1,
      vec![
        200, 100, 50, 255, 200, 100, 50, 128, 200, 100, 50, 1, 200, 100, 50, 0,
      ],
    )
    .unwrap();
    let source = PdfRasterImage::from_dynamic_with_icc(
      DynamicImage::ImageRgba8(rgba.clone()),
      Some(vec![1, 2, 3]),
    );
    let shared_pixels = source.pixels.clone();
    let office = prepare_metafile_preview(source, metafile_test_options(), false).unwrap();
    let expected = PdfRasterImage::from_dynamic_with_icc(
      DynamicImage::ImageRgba8(apply_black_matte(&rgba)),
      Some(vec![1, 2, 3]),
    );
    assert_sampled_image(&office, &expected, false);
    assert_eq!(office.direct().matte, Some([0.0; 3]));
    assert!(!office.direct().soft_mask_interpolate);
    assert_eq!(shared_pixels.rgb[3..6], [200, 100, 50]);
    assert_eq!(office.direct().alpha(), Some([255, 128, 1, 0].as_slice()));

    let requested = prepare_metafile_preview(
      PdfRasterImage {
        pixels: shared_pixels,
      },
      RasterExportOptions::new(&PdfOptions::default(), 72.0, 72.0),
      false,
    )
    .unwrap();
    assert!(requested.direct().matte.is_none());
    let DirectRasterEncoding::Sampled { pixels } = &requested.direct().encoding else {
      panic!("metafile preview must remain sampled");
    };
    assert_eq!(pixels.rgb[3..6], [200, 100, 50]);
  }

  #[test]
  fn metafile_preview_binary_mask_retains_matte_but_opaque_preview_does_not() {
    for alpha in [vec![0, 255], vec![255, 255]] {
      let opaque = alpha.iter().all(|value| *value == 255);
      let source = PdfRasterImage {
        pixels: Arc::new(PdfRasterPixels {
          width: 2,
          height: 1,
          rgb: vec![0, 0, 0, 200, 100, 50],
          alpha: (!opaque).then_some(alpha),
          icc_profile: None,
        }),
      };
      let expected = source.clone();
      let actual = prepare_metafile_preview(source, metafile_test_options(), false).unwrap();
      assert_sampled_image(&actual, &expected, false);
      assert_eq!(actual.direct().matte, (!opaque).then_some([0.0; 3]));
    }
  }

  fn indexed_test_png(unit: Option<png::Unit>, transparent: bool) -> Vec<u8> {
    const WIDTH: u32 = 300;
    const HEIGHT: u32 = 300;
    let mut encoded = Vec::new();
    {
      let mut encoder = png::Encoder::new(&mut encoded, WIDTH, HEIGHT);
      encoder.set_color(png::ColorType::Indexed);
      encoder.set_depth(png::BitDepth::One);
      encoder.set_palette(vec![20, 120, 40, 240, 20, 10]);
      if transparent {
        encoder.set_trns(vec![0, 255]);
      }
      encoder.set_pixel_dims(unit.map(|unit| png::PixelDimensions {
        xppu: 3_780,
        yppu: 3_780,
        unit,
      }));
      let mut writer = encoder.write_header().unwrap();
      let row_bytes = WIDTH.div_ceil(8) as usize;
      writer
        .write_image_data(&vec![0; row_bytes * HEIGHT as usize])
        .unwrap();
    }
    encoded
  }

  fn assert_sampled_image(
    actual: &PreparedRasterImage,
    expected: &PdfRasterImage,
    interpolate: bool,
  ) {
    let direct = actual.direct();
    assert_eq!(direct.width, expected.pixels.width);
    assert_eq!(direct.height, expected.pixels.height);
    assert_eq!(direct.color_space, DirectRasterColorSpace::Rgb);
    assert_eq!(direct.bits_per_component, 8);
    assert_eq!(direct.interpolate, interpolate);
    let DirectRasterEncoding::Sampled { pixels } = &direct.encoding else {
      panic!("expected sampled raster, got {:?}", direct.encoding);
    };
    assert_eq!(pixels.as_ref(), expected.pixels.as_ref());
  }

  fn assert_dct_image(actual: &PreparedRasterImage, expected: &[u8], interpolate: bool) {
    let direct = actual.direct();
    assert_eq!(direct.interpolate, interpolate);
    let DirectRasterEncoding::Dct { data, .. } = &direct.encoding else {
      panic!("expected DCT raster, got {:?}", direct.encoding);
    };
    assert_eq!(data.as_ref(), expected);
  }

  #[test]
  fn office_gray_jpeg_preserves_components_across_size_and_density() {
    for optimize_for in [PdfOptimizeFor::Print, PdfOptimizeFor::Screen] {
      let mut options = PdfOptions {
        optimize_for,
        ..PdfOptions::default()
      };
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
      let export_options = RasterExportOptions::new(&options, 270.0, 270.0);
      for (width, height) in [(2, 2), (8, 8), (14, 22), (32, 32), (64, 64), (128, 128)] {
        let image =
          image::GrayImage::from_fn(width, height, |x, y| image::Luma([(x * 13 + y * 29) as u8]));
        let encoded = super::super::jpeg_islow_encoder::encode_gray(&image, 90).unwrap();
        for density_unit in [0, 1, 2] {
          let mut encoded = encoded.clone();
          encoded[13] = density_unit;
          let decoded = super::super::jpeg_islow::decode_gray(&encoded).unwrap();
          let quality = export_options.jpeg_quality.unwrap();
          let expected = super::super::jpeg_islow_encoder::encode_gray(&decoded, quality).unwrap();
          let actual = decode_image(&encoded, Some("image/jpeg"), export_options, None).unwrap();
          assert_eq!(actual.direct().color_space, DirectRasterColorSpace::Gray);
          assert_dct_image(&actual, &expected, true);
        }
      }
    }
  }

  #[test]
  fn office_gray_jpeg_retains_gray_components_after_reduction() {
    let source = image::GrayImage::from_fn(64, 64, |x, y| image::Luma([(x * 13 + y * 29) as u8]));
    let encoded = super::super::jpeg_islow_encoder::encode_gray(&source, 90).unwrap();
    for optimize_for in [PdfOptimizeFor::Print, PdfOptimizeFor::Screen] {
      let mut options = PdfOptions {
        optimize_for,
        ..PdfOptions::default()
      };
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
      let actual = decode_image(
        &encoded,
        Some("image/jpeg"),
        RasterExportOptions::new(&options, 10.0, 10.0),
        None,
      )
      .unwrap();
      let direct = actual.direct();
      assert!(direct.width < 64 && direct.height < 64);
      assert_eq!(direct.color_space, DirectRasterColorSpace::Gray);
      let DirectRasterEncoding::Dct { data, .. } = &direct.encoding else {
        panic!("expected reduced source JPEG to retain DCT");
      };
      let decoded = super::super::jpeg_islow::decode_gray(data).unwrap();
      assert_eq!(decoded.dimensions(), (direct.width, direct.height));
    }
  }

  #[test]
  fn office_rgb_jpeg_keeps_dct_when_lossless_samples_are_smaller() {
    for (kind, optimize_for) in [
      (PdfDocumentKind::Docx, PdfOptimizeFor::Print),
      (PdfDocumentKind::Docx, PdfOptimizeFor::Screen),
      (PdfDocumentKind::Xlsx, PdfOptimizeFor::Print),
      (PdfDocumentKind::Xlsx, PdfOptimizeFor::Screen),
    ] {
      let mut options = PdfOptions {
        optimize_for,
        ..PdfOptions::default()
      };
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(kind);
      let export_options = RasterExportOptions::new(&options, 270.0, 270.0);
      for size in [2, 8, 32] {
        let source = image::RgbaImage::from_pixel(size, size, image::Rgba([64, 64, 64, 255]));
        let encoded = encode_office_h2v2_jpeg(&source, 90).unwrap();
        for (unit, density) in [(0, 1_u16), (0, 96), (1, 96), (2, 96), (1, 0)] {
          let mut encoded = encoded.clone();
          assert_eq!(&encoded[6..11], b"JFIF\0");
          encoded[13] = unit;
          encoded[14..16].copy_from_slice(&density.to_be_bytes());
          encoded[16..18].copy_from_slice(&density.to_be_bytes());
          let decoded = decode_gdiplus_jpeg(&encoded).unwrap().image.to_rgba8();
          let expected =
            encode_office_h2v2_jpeg(&decoded, export_options.jpeg_quality.unwrap()).unwrap();
          assert!(expected.len() > deflated_rgb_size(&decoded));
          for state in [
            BlipCompressionState::NotApplicable,
            BlipCompressionState::Unspecified,
            BlipCompressionState::Print,
            BlipCompressionState::Screen,
            BlipCompressionState::None,
          ] {
            let actual = decode_image(
              &encoded,
              Some("image/jpeg"),
              export_options.for_blip_compression_state(state),
              None,
            )
            .unwrap();
            assert_eq!(actual.direct().color_space, DirectRasterColorSpace::Rgb);
            assert_dct_image(&actual, &expected, true);
          }
        }
      }
    }
  }

  #[test]
  fn word_retained_rgb_jpeg_ignores_pdf_icc_without_changing_encoded_samples() {
    let source = image::RgbaImage::from_fn(87, 41, |x, y| {
      Rgba([
        (x * 3 + y * 7) as u8,
        (x * 11 + y * 2) as u8,
        (x * 5 + y * 13) as u8,
        255,
      ])
    });
    let jpeg = encode_office_h2v2_jpeg(&source, 91).unwrap();
    let mut profile = vec![0_u8; 132];
    profile[..4].copy_from_slice(&132_u32.to_be_bytes());
    profile[16..20].copy_from_slice(b"RGB ");
    profile[36..40].copy_from_slice(b"acsp");
    // Add only an ICC APP2 segment; the JPEG scan and quantizers stay exact.
    let mut profiled = jpeg[..2].to_vec();
    profiled.extend_from_slice(&[0xff, 0xe2]);
    profiled.extend_from_slice(&((profile.len() + 16) as u16).to_be_bytes());
    profiled.extend_from_slice(b"ICC_PROFILE\0\x01\x01");
    profiled.extend_from_slice(&profile);
    profiled.extend_from_slice(&jpeg[2..]);

    for optimize_for in [PdfOptimizeFor::Print, PdfOptimizeFor::Screen] {
      for archival in [false, true] {
        let mut options = PdfOptions {
          optimize_for,
          ..PdfOptions::default()
        };
        if archival {
          options.standards = vec![crate::options::PdfStandard::PdfA3b];
        }
        options.images.optimization_policy =
          PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
        let export_options = RasterExportOptions::new(&options, 144.0, 72.0);
        let plain = decode_image(&jpeg, Some("image/jpeg"), export_options, None).unwrap();
        let actual = decode_image(&profiled, Some("image/jpeg"), export_options, None).unwrap();
        assert_eq!(plain.size(), (87, 41));
        assert_eq!(actual.size(), plain.size());
        assert!(actual.direct().icc_profile().is_none());
        let DirectRasterEncoding::Dct { data, .. } = &plain.direct().encoding else {
          panic!("Word retains the source JPEG's DCT owner");
        };
        assert_dct_image(&actual, data, plain.direct().interpolate);
      }
    }

    let requested = decode_image(
      &profiled,
      Some("image/jpeg"),
      RasterExportOptions::new(&PdfOptions::default(), 144.0, 72.0),
      None,
    )
    .unwrap();
    assert_eq!(requested.direct().icc_profile(), Some(profile.as_slice()));
    assert_dct_image(&requested, &profiled, true);
  }

  #[test]
  fn tiff_content_types_route_to_the_enabled_decoder() {
    let pixels = [0_u8, 64, 128, 255];
    let mut encoded = Cursor::new(Vec::new());
    TiffEncoder::new(&mut encoded)
      .write_image(&pixels, 2, 2, ColorType::L8.into())
      .unwrap();
    let encoded = encoded.into_inner();

    assert_eq!(
      image_format_from_content_type("image/tif"),
      Some(RasterImageFormat::Tiff)
    );
    assert_eq!(
      image_format_from_content_type("image/tiff"),
      Some(RasterImageFormat::Tiff)
    );
    let decoded = decode_dynamic_image(&encoded, RasterImageFormat::Tiff).unwrap();
    assert_eq!(decoded.image.to_luma8().as_raw(), &pixels);
  }

  #[test]
  fn word_screen_rgb_tiff_reduces_independent_axes_including_small_sources() {
    let mut encoded = Cursor::new(Vec::new());
    TiffEncoder::new(&mut encoded)
      .write_image(&[128; 35 * 38 * 3], 35, 38, ColorType::Rgb8.into())
      .unwrap();
    let encoded = encoded.into_inner();
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    // Native same-pixel TIFF/PNG controls: each high-density axis reduces;
    // the other axis keeps its authored samples. Print has a separate policy.
    for (dpi, expected) in [
      ((149.0, 149.0), (35, 38)),
      ((150.0, 150.0), (22, 24)),
      ((151.0, 151.0), (22, 24)),
      ((220.0, 220.0), (15, 16)),
      ((149.0, 220.0), (35, 16)),
      ((220.0, 149.0), (15, 38)),
      ((100.0, 300.0), (35, 12)),
      ((300.0, 100.0), (11, 38)),
    ] {
      let points =
        |pixels: u32, dpi: f64| ((f64::from(pixels) * 914_400.0 / dpi).round() / 12_700.0) as f32;
      for optimize_for in [PdfOptimizeFor::Screen, PdfOptimizeFor::Print] {
        options.optimize_for = optimize_for;
        let image = decode_image(
          &encoded,
          Some("image/tiff"),
          RasterExportOptions::new(&options, points(35, dpi.0), points(38, dpi.1)),
          None,
        )
        .unwrap();
        assert_eq!(
          image.size(),
          if optimize_for == PdfOptimizeFor::Screen {
            expected
          } else {
            (35, 38)
          },
          "{dpi:?}/{optimize_for:?}",
        );
      }
    }
  }

  #[test]
  fn raster_signature_precedes_a_conflicting_package_media_type() {
    let source = image::RgbImage::from_fn(8, 8, |x, y| {
      image::Rgb([(x * 31) as u8, (y * 31) as u8, ((x + y) * 15) as u8])
    });
    let mut jpeg = Vec::new();
    ImageJpegEncoder::new(&mut jpeg)
      .write_image(source.as_raw(), 8, 8, ColorType::Rgb8.into())
      .unwrap();
    let png = indexed_test_png(None, false);

    assert_eq!(
      raster_format(&jpeg, Some("image/png")),
      Some(RasterImageFormat::Jpeg)
    );
    assert_eq!(
      raster_format(&png, Some("image/jpeg")),
      Some(RasterImageFormat::Png)
    );

    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    let decoded = decode_image(
      &jpeg,
      Some("image/png"),
      RasterExportOptions::new(&options, 72.0, 72.0),
      None,
    )
    .unwrap();
    assert_eq!((decoded.direct().width, decoded.direct().height), (8, 8));
  }

  #[test]
  fn raster_media_type_remains_the_fallback_when_no_signature_matches() {
    let unrecognized = b"not an image signature";
    assert_eq!(
      raster_format(unrecognized, Some("image/png")),
      Some(RasterImageFormat::Png)
    );
    assert_eq!(raster_format(unrecognized, None), None);

    let error = match decode_dynamic_image(unrecognized, RasterImageFormat::Png) {
      Ok(_) => panic!("unrecognized bytes unexpectedly decoded as PNG"),
      Err(error) => error.to_string(),
    };
    assert!(error.contains("Png"), "unexpected decoder error: {error}");
  }

  #[test]
  fn archival_raster_options_disable_pdf_image_interpolation() {
    let ordinary = RasterExportOptions::new(&PdfOptions::default(), 72.0, 72.0);
    assert!(ordinary.allow_interpolation);
    assert!(raster_interpolation(RasterImageFormat::Jpeg, ordinary));

    let mut archival = PdfOptions::default();
    archival.standards.push(crate::options::PdfStandard::PdfA3a);
    let archival = RasterExportOptions::new(&archival, 72.0, 72.0);
    assert!(!archival.allow_interpolation);
    assert!(!raster_interpolation(RasterImageFormat::Jpeg, archival));
  }

  #[test]
  fn requested_screen_intent_does_not_invent_an_image_resolution_cap() {
    let mut screen = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    let export = RasterExportOptions::new(&screen, 41.4, 25.68);
    assert!(export.max_size_px.is_none());

    screen.images.reduce_resolution = true;
    screen.images.max_resolution_dpi = Some(72);
    let export = RasterExportOptions::new(&screen, 41.4, 25.68);
    let (width, height) = export.max_size_px.unwrap().pixels();
    assert!((width - 41.4).abs() < 0.001);
    assert!((height - 25.68).abs() < 0.001);

    assert!(
      RasterExportOptions::new(&PdfOptions::default(), 41.4, 25.68)
        .max_size_px
        .is_none()
    );
  }

  #[test]
  fn microsoft_office_fixed_output_profile_owns_raster_quality_and_density() {
    let mut options = PdfOptions::default();
    options.images.use_lossless_compression = true;
    options.images.jpeg_quality = Some(90);
    options.images.reduce_resolution = true;
    options.images.max_resolution_dpi = Some(96);
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);

    let print = RasterExportOptions::new(&options, 72.0, 72.0);
    assert!(!print.use_lossless_compression);
    assert_eq!(print.jpeg_quality, Some(75));
    assert_eq!(print.max_size_px.unwrap().pixels(), (199.0, 199.0));
    assert_eq!(print.downsample_size((295, 295)), None);
    assert_eq!(print.downsample_size((300, 300)), Some((199, 199)));
    assert!(!print.use_gdiplus_jpeg_resampler);
    let print_gif = print.for_raster_format(RasterImageFormat::Gif, RasterOwner::Source);
    assert!(!print_gif.use_gdiplus_jpeg_resampler);
    assert_eq!(print_gif.downsample_size((295, 295)), None);
    assert_eq!(print_gif.downsample_size((300, 300)), Some((199, 199)));
    let print_jpeg = print.for_raster_format(RasterImageFormat::Jpeg, RasterOwner::Source);
    assert!(print_jpeg.use_gdiplus_jpeg_resampler);
    let (jpeg_width, jpeg_height) = print_jpeg.max_size_px.unwrap().pixels();
    assert_eq!((jpeg_width, jpeg_height), (199.0, 199.0));
    assert_eq!(print_jpeg.downsample_size((274, 274)), None);
    assert_eq!(print_jpeg.downsample_size((275, 275)), Some((199, 199)));

    options.optimize_for = PdfOptimizeFor::Screen;
    let screen = RasterExportOptions::new(&options, 72.0, 72.0);
    assert_eq!(screen.jpeg_quality, Some(59));
    assert_eq!(screen.max_size_px.unwrap().pixels(), (95.0, 95.0));
    assert_eq!(screen.downsample_size((144, 144)), None);
    assert_eq!(screen.downsample_size((150, 150)), Some((95, 95)));
    let screen_jpeg = screen.for_raster_format(RasterImageFormat::Jpeg, RasterOwner::Source);
    assert!(screen_jpeg.use_gdiplus_jpeg_resampler);
    assert_eq!(screen_jpeg.downsample_size((149, 149)), None);
    assert_eq!(screen_jpeg.downsample_size((150, 150)), Some((95, 95)));
    assert!(
      screen
        .for_raster_format(RasterImageFormat::Gif, RasterOwner::Source)
        .use_gdiplus_jpeg_resampler
    );

    let frame_surface = RasterExportOptions::new(&options, 103.75, 19.0);
    assert_eq!(frame_surface.downsample_size((316, 58)), Some((138, 25)));

    options.optimize_for = PdfOptimizeFor::Print;
    for document_kind in [PdfDocumentKind::Xlsx, PdfDocumentKind::Pptx] {
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(document_kind);
      let print = RasterExportOptions::new(&options, 72.0, 72.0)
        .for_raster_format(RasterImageFormat::Jpeg, RasterOwner::Source);
      assert_eq!(print.jpeg_quality, Some(75));
      assert_eq!(print.max_size_px.unwrap().pixels(), (199.0, 199.0));
      assert_eq!(
        print.use_gdiplus_jpeg_resampler,
        document_kind == PdfDocumentKind::Pptx
      );
    }

    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    options.standards.push(crate::options::PdfStandard::PdfA3a);
    let archival_print = RasterExportOptions::new(&options, 72.0, 72.0);
    assert_eq!(archival_print.jpeg_quality, Some(89));
    assert!(!archival_print.allow_interpolation);

    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let archival_word_print = RasterExportOptions::new(&options, 72.0, 72.0);
    assert_eq!(archival_word_print.jpeg_quality, Some(89));

    options.optimize_for = PdfOptimizeFor::Screen;
    let archival_screen = RasterExportOptions::new(&options, 72.0, 72.0);
    assert_eq!(archival_screen.jpeg_quality, Some(59));
    assert!(!archival_screen.allow_interpolation);
  }

  #[test]
  fn office_fixed_output_classifies_ordinary_sources_by_sourced_histogram_gates() {
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let export_options = RasterExportOptions::new(&options, 72.0, 72.0);

    let palette = image::RgbaImage::from_fn(320, 292, |x, y| {
      Rgba([(x % 16) as u8, (y % 16) as u8, 0, 255])
    });
    let palette_metrics = office_rgb_histogram_metrics(&palette);
    assert_eq!(palette_metrics.top_256_color_samples, 320 * 292);
    assert!(office_fixed_output_prefers_lossless(
      &palette,
      export_options,
      RasterOwner::Source,
      false,
    ));

    let line_art = |width, height| {
      image::RgbaImage::from_fn(width, height, |x, y| {
        let index = x + y * width;
        let value = index.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let red = if index % 10 == 0 { value as u8 } else { 32 };
        let green = if (index / 10) % 10 == 0 {
          (value >> 8) as u8
        } else {
          96
        };
        Rgba([red, green, (value >> 16) as u8, 255])
      })
    };
    let small_line_art = line_art(154, 141);
    let small_metrics = office_rgb_histogram_metrics(&small_line_art);
    assert!(small_metrics.top_256_color_samples * 100 < small_metrics.sample_count * 95);
    assert!(small_metrics.per_channel_top_10_samples * 5 >= small_metrics.sample_count * 9);
    assert!(office_fixed_output_prefers_lossless(
      &small_line_art,
      export_options,
      RasterOwner::MaterializedSourceRectangleCrop,
      false,
    ));

    let large_line_art = line_art(155, 142);
    assert_eq!(154_u64 * 141 * 3, 65_142);
    assert_eq!(155_u64 * 142 * 3, 66_030);
    assert!(!office_fixed_output_prefers_lossless(
      &large_line_art,
      export_options,
      RasterOwner::Source,
      false,
    ));
    assert!(!office_fixed_output_prefers_lossless(
      &small_line_art,
      export_options,
      RasterOwner::Source,
      true,
    ));

    options.optimize_for = PdfOptimizeFor::Screen;
    let screen = RasterExportOptions::new(&options, 72.0, 72.0);
    assert!(!office_fixed_output_prefers_lossless(
      &small_line_art,
      screen,
      RasterOwner::Source,
      false,
    ));

    let requested = RasterExportOptions {
      profile: RasterExportProfile::Requested,
      ..export_options
    };
    assert!(!office_fixed_output_prefers_lossless(
      &small_line_art,
      requested,
      RasterOwner::Source,
      false,
    ));
    assert!(!office_fixed_output_prefers_lossless(
      &small_line_art,
      export_options,
      RasterOwner::MetafilePreview,
      false,
    ));
  }

  #[test]
  fn power_point_screen_preserves_print_state_palette_sources() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    let screen_source = RasterExportOptions::new(&options, 182.0, 61.0);
    let print_source = screen_source.for_blip_compression_state(BlipCompressionState::Print);

    let palette = image::RgbaImage::from_fn(319, 107, |x, y| {
      let alpha = (x + y) as u8;
      Rgba([242, 47, 57, alpha])
    });
    let palette = apply_black_matte(&palette);
    assert!(office_top_256_palette_gate_from_metrics(
      office_rgb_histogram_metrics(&palette)
    ));
    assert!(office_fixed_output_prefers_lossless(
      &palette,
      print_source,
      RasterOwner::Source,
      false,
    ));
    assert!(!office_fixed_output_prefers_lossless(
      &palette,
      screen_source,
      RasterOwner::Source,
      false,
    ));

    let complex_small = image::RgbaImage::from_fn(100, 100, |x, y| {
      let index = x + y * 100;
      let value = index.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
      Rgba([value as u8, (value >> 8) as u8, (value >> 16) as u8, 255])
    });
    assert!(!office_top_256_palette_gate_from_metrics(
      office_rgb_histogram_metrics(&complex_small)
    ));
    assert!(!office_fixed_output_prefers_lossless(
      &complex_small,
      print_source,
      RasterOwner::Source,
      false,
    ));
  }

  #[test]
  fn office_bitmap_integer_twips_survive_point_transport_without_losing_a_column() {
    use ooxmlsdk_layout::units::{emu_to_points, twips_to_points};

    // Office PDF observations: 330/331/361twips +/-1EMU, with and without
    // washout, distinguish a real fractional extent from f32 roundoff.
    for twips in [330_i64, 331, 361] {
      for delta_emu in [-1, 0, 1] {
        let emu = twips * 635 + delta_emu;
        let whole_twips = emu / 635;
        let expected_width = ((whole_twips * 96 + 1439) / 1440 - 1) as f64;
        for points in [emu_to_points(emu), twips_to_points(whole_twips as f32)] {
          for transpose in [false, true] {
            let (width, height, expected) = if transpose {
              (92.15, points, (122.0, expected_width))
            } else {
              (points, 92.15, (expected_width, 122.0))
            };
            assert_eq!(
              RasterPixelLimits::from_office_fixed_output_display_size(width, height, 96)
                .unwrap()
                .pixels(),
              expected,
              "{twips}twips {delta_emu:+}EMU, transpose={transpose}"
            );
          }
        }
      }
    }
  }

  #[test]
  fn microsoft_office_bitmap_targets_quantize_twips_and_count_inclusive_endpoints() {
    let pixels = |points, dpi| {
      RasterPixelLimits::from_office_fixed_output_display_size(points, points, dpi)
        .unwrap()
        .pixels()
        .0
    };

    assert_eq!(pixels(35.64, 200), 98.0);
    assert_eq!(pixels(35.676, 200), 99.0);
    assert_eq!(pixels(35.82, 200), 99.0);
    assert_eq!(pixels(35.964, 200), 99.0);
    assert_eq!(pixels(36.0, 200), 99.0);
    assert_eq!(pixels(36.036, 200), 99.0);
    assert_eq!(pixels(35.25, 96), 46.0);
    assert_eq!(pixels(35.325, 96), 47.0);
    assert_eq!(pixels(35.625, 96), 47.0);
    assert_eq!(pixels(35.925, 96), 47.0);
    assert_eq!(pixels(36.0, 96), 47.0);
    assert_eq!(pixels(36.075, 96), 48.0);
    assert_eq!(pixels(60.0, 200), 166.0);
  }

  #[test]
  fn microsoft_office_fixed_output_converts_only_decoded_raster_owners() {
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let print = RasterExportOptions::new(&options, 72.0, 72.0);

    assert!(should_try_jpeg(
      RasterImageFormat::Png,
      print,
      RasterOwner::Source,
    ));
    assert!(should_try_jpeg(
      RasterImageFormat::Gif,
      print,
      RasterOwner::Source,
    ));
    assert!(should_try_jpeg(
      RasterImageFormat::Png,
      print,
      RasterOwner::MaterializedSourceRectangleCrop,
    ));
    assert!(!should_try_jpeg(
      RasterImageFormat::Png,
      print,
      RasterOwner::MetafilePreview,
    ));
    assert!(should_try_jpeg(
      RasterImageFormat::Jpeg,
      print,
      RasterOwner::MetafilePreview,
    ));

    let requested = RasterExportOptions {
      profile: RasterExportProfile::Requested,
      ..print
    };
    assert!(should_try_jpeg(
      RasterImageFormat::Png,
      requested,
      RasterOwner::Source,
    ));
  }

  #[test]
  fn powerpoint_native_png_plan_requires_opaque_indexed_pixels_and_metric_phys() {
    let physical = indexed_test_png(Some(png::Unit::Meter), false);
    let unspecified = indexed_test_png(Some(png::Unit::Unspecified), false);
    let absent = indexed_test_png(None, false);
    let transparent = indexed_test_png(Some(png::Unit::Meter), true);

    let physical_metadata = raster_metadata(&physical, RasterImageFormat::Png)
      .unwrap()
      .unwrap();
    assert_eq!(
      physical_metadata.png,
      Some(PngMetadata {
        grayscale_palette: false,
        color_type: png::ColorType::Indexed,
        bit_depth: png::BitDepth::One,
        has_transparency: false,
        has_real_physical_resolution: true,
      })
    );

    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    let export_options = RasterExportOptions::new(&options, 72.0, 72.0);
    let plan = |data: &[u8]| {
      RasterPlan::new(
        RasterImageFormat::Png,
        raster_metadata(data, RasterImageFormat::Png).unwrap(),
        RasterOwner::Source,
        export_options,
      )
      .realization
    };

    // A 300x300 source reaches the Print trigger and would normally reduce to
    // the 199x199 inclusive-endpoint surface. Real-DPI indexed input is the
    // independently proven native exception.
    assert_eq!(plan(&physical), RasterRealization::NativePng);
    assert_eq!(plan(&unspecified), RasterRealization::Decoded);
    assert_eq!(plan(&absent), RasterRealization::Decoded);
    assert_eq!(plan(&transparent), RasterRealization::Decoded);

    let actual = decode_image(&physical, Some("image/png"), export_options, None).unwrap();
    let expected = NativePng::parse(&physical).unwrap();
    let direct = actual.direct();
    assert_eq!(
      (direct.width, direct.height),
      (expected.width, expected.height)
    );
    assert_eq!(direct.bits_per_component, expected.bit_depth as u8);
    assert!(!direct.interpolate);
    let DirectRasterEncoding::IndexedPng { data, palette, .. } = &direct.encoding else {
      panic!("expected indexed PNG, got {:?}", direct.encoding);
    };
    assert_eq!(data.as_ref(), expected.idat.as_slice());
    assert_eq!(palette.as_ref(), expected.palette.as_slice());
  }

  #[test]
  fn office_indexed_color_compares_source_and_reduced_surface_costs() {
    let png = PngMetadata {
      color_type: png::ColorType::Indexed,
      bit_depth: png::BitDepth::Four,
      has_transparency: false,
      has_real_physical_resolution: false,
      grayscale_palette: false,
    };
    let source = (96, 64);
    assert!(!png.keep_indexed_samples(source, Some((28, 28)), false));
    assert!(png.keep_indexed_samples(source, Some((33, 24)), false));
    assert!(png.keep_indexed_samples(source, None, false));
    for decoded in [
      PngMetadata {
        has_transparency: true,
        ..png
      },
      PngMetadata {
        grayscale_palette: true,
        ..png
      },
      PngMetadata {
        bit_depth: png::BitDepth::Two,
        ..png
      },
      PngMetadata {
        bit_depth: png::BitDepth::Eight,
        ..png
      },
    ] {
      assert!(!decoded.keep_indexed_samples(source, Some((33, 24)), false));
    }
    let eight_bit = PngMetadata {
      bit_depth: png::BitDepth::Eight,
      ..png
    };
    assert!(!eight_bit.keep_indexed_samples((260, 114), Some((132, 58)), true));
    assert!(eight_bit.keep_indexed_samples((260, 114), Some((133, 58)), true));
  }

  #[test]
  fn word_screen_retained_palette_compares_jpeg_at_source_resolution() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let palette: Vec<u8> = (0..=255u8)
      .flat_map(|value| [value, 255 - value, 80])
      .collect();
    for textured in [false, true] {
      let mut random = 42_u32;
      let samples: Vec<u8> = (0..256 * 128)
        .map(|_| {
          random = random.wrapping_mul(1664525).wrapping_add(1013904223);
          if textured { (random >> 24) as u8 } else { 0 }
        })
        .collect();
      let mut data = Vec::new();
      {
        let mut encoder = png::Encoder::new(&mut data, 256, 128);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_palette(palette.as_slice());
        encoder
          .write_header()
          .unwrap()
          .write_image_data(&samples)
          .unwrap();
      }
      let mask: Arc<[u8]> = (0..samples.len())
        .map(|i| if i.is_multiple_of(2) { 0 } else { 255 })
        .collect();
      for width in [110.0, 180.0] {
        let export = RasterExportOptions::new(&options, width, width / 2.0);
        let image = decode_image(&data, Some("image/png"), export, None).unwrap();
        assert_eq!(image.size(), (256, 128));
        assert_eq!(
          matches!(image.direct().encoding, DirectRasterEncoding::Dct { .. }),
          textured
        );
        assert_eq!(
          matches!(
            image.direct().encoding,
            DirectRasterEncoding::IndexedPng { .. }
          ),
          !textured
        );
        // Word's screen PDF encodes the same color plane for the
        // ordinary picture and a DIB with an independent SRCAND mask.
        let masked =
          PreparedRasterImage::masked_indexed(&data, mask.clone(), &options, (width, width / 2.0))
            .unwrap();
        assert!(masked.binary_soft_mask());
        assert_eq!(masked.direct().alpha(), Some(mask.as_ref()));
        assert_eq!(masked.direct().matte, None);
        assert_eq!(masked.direct().interpolate, image.direct().interpolate);
        match (&image.direct().encoding, &masked.direct().encoding) {
          (
            DirectRasterEncoding::Dct { data: a, .. },
            DirectRasterEncoding::Dct { data: b, .. },
          )
          | (
            DirectRasterEncoding::IndexedPng { data: a, .. },
            DirectRasterEncoding::IndexedPng { data: b, .. },
          ) => assert_eq!(a, b),
          _ => panic!("mask changed the palette encoding"),
        }
      }
    }
  }

  #[test]
  fn word_preserves_opaque_one_bit_indexed_png_without_phys() {
    let absent = indexed_test_png(None, false);
    let transparent = indexed_test_png(None, true);
    for optimize_for in [PdfOptimizeFor::Print, PdfOptimizeFor::Screen] {
      let mut options = PdfOptions {
        optimize_for,
        ..PdfOptions::default()
      };
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
      let export_options = RasterExportOptions::new(&options, 72.0, 72.0);
      for (data, expected) in [
        (&absent, RasterRealization::NativePng),
        (&transparent, RasterRealization::Decoded),
      ] {
        let realization = RasterPlan::new(
          RasterImageFormat::Png,
          raster_metadata(data, RasterImageFormat::Png).unwrap(),
          RasterOwner::Source,
          export_options,
        )
        .realization;
        assert_eq!(realization, expected, "{optimize_for:?}");
      }
      let image = decode_image(&absent, Some("image/png"), export_options, None).unwrap();
      assert_eq!(image.size(), (300, 300));
      assert_eq!(image.direct().bits_per_component, 1);
    }
  }

  #[test]
  fn word_preserves_one_bit_grayscale_samples_without_rgb_expansion() {
    // Odd width exercises row padding independently of the retained samples.
    let samples = [0xaa, 0x55, 0x80, 0x12, 0x34, 0x00, 0xff, 0x00, 0x80];
    for physical in [false, true] {
      let mut encoded = Vec::new();
      {
        let mut encoder = png::Encoder::new(&mut encoded, 17, 3);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::One);
        if physical {
          encoder.set_pixel_dims(Some(png::PixelDimensions {
            xppu: 11_811,
            yppu: 11_811,
            unit: png::Unit::Meter,
          }));
        }
        encoder
          .write_header()
          .unwrap()
          .write_image_data(&samples)
          .unwrap();
      }
      let native = NativePng::parse(&encoded).unwrap();
      assert!(native.palette.is_empty());
      for optimize_for in [PdfOptimizeFor::Screen, PdfOptimizeFor::Print] {
        let mut options = PdfOptions {
          optimize_for,
          ..PdfOptions::default()
        };
        options.images.optimization_policy =
          PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
        let actual = decode_image(
          &encoded,
          Some("image/png"),
          RasterExportOptions::new(&options, 17.0 * 72.0 / 400.0, 3.0 * 72.0 / 400.0),
          None,
        )
        .unwrap();
        let direct = actual.direct();
        assert_eq!(actual.size(), (17, 3));
        assert_eq!(direct.color_space, DirectRasterColorSpace::Gray);
        assert_eq!(direct.bits_per_component, 1);
        assert!(!direct.interpolate);
        assert!(direct.alpha().is_none());
        let DirectRasterEncoding::GrayPng { data, .. } = &direct.encoding else {
          panic!("expected native grayscale PNG, got {:?}", direct.encoding);
        };
        assert_eq!(data.as_ref(), native.idat);
      }
    }
  }

  #[test]
  fn word_grayscale_native_plan_respects_monochrome_density_and_alpha() {
    let metadata = RasterMetadata {
      original_color_type: image::ExtendedColorType::L1,
      size: (900, 900),
      orientation: Orientation::NoTransforms,
      png: Some(PngMetadata {
        grayscale_palette: false,
        color_type: png::ColorType::Grayscale,
        bit_depth: png::BitDepth::One,
        has_transparency: false,
        has_real_physical_resolution: false,
      }),
    };
    for (optimize_for, threshold) in [
      (PdfOptimizeFor::Screen, 450.0),
      (PdfOptimizeFor::Print, 750.0),
    ] {
      let mut options = PdfOptions {
        optimize_for,
        ..PdfOptions::default()
      };
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
      let fractional = RasterExportOptions::new(&options, 12.05, 9.65);
      assert_eq!(
        fractional.word_one_bit_grayscale_size((158, 134)),
        Some(match optimize_for {
          PdfOptimizeFor::Screen => (50, 40),
          PdfOptimizeFor::Print => (100, 80),
        })
      );
      for (dpi, reduced_axes) in [
        ((threshold - 1.0, threshold - 1.0), [false, false]),
        ((threshold - 1.0, threshold), [false, true]),
        ((threshold, threshold - 1.0), [true, false]),
        ((threshold - 0.01, threshold - 0.01), [true, true]),
        ((threshold + 1.0, threshold + 1.0), [true, true]),
      ] {
        let export = RasterExportOptions::new(&options, 900.0 * 72.0 / dpi.0, 900.0 * 72.0 / dpi.1);
        let plan = RasterPlan::new(
          RasterImageFormat::Png,
          Some(metadata),
          RasterOwner::Source,
          export,
        );
        let axes = match plan.realization {
          RasterRealization::NativePng => [false, false],
          RasterRealization::ReducedGrayPng((w, h)) => [w < 900, h < 900],
          other => panic!("expected one-bit grayscale output, got {other:?}"),
        };
        assert_eq!(axes, reduced_axes);
      }
      let export = RasterExportOptions::new(&options, 162.0, 162.0);
      for (depth, transparent) in [(png::BitDepth::Eight, false), (png::BitDepth::One, true)] {
        let mut other = metadata;
        let png = other.png.as_mut().unwrap();
        png.bit_depth = depth;
        png.has_transparency = transparent;
        assert_eq!(
          RasterPlan::new(
            RasterImageFormat::Png,
            Some(other),
            RasterOwner::Source,
            export
          )
          .realization,
          RasterRealization::Decoded
        );
      }
    }
  }

  #[test]
  fn powerpoint_retained_gif_associates_the_palette_with_its_soft_mask() {
    let rgba = image::RgbaImage::from_fn(3, 4, |x, y| {
      if x == y {
        Rgba([180, 180, 180, 255])
      } else {
        Rgba([250, 40, 90, 0])
      }
    });
    let mut gif = Vec::new();
    image::codecs::gif::GifEncoder::new(&mut gif)
      .encode_frame(image::Frame::new(rgba))
      .unwrap();
    for optimize_for in [PdfOptimizeFor::Screen, PdfOptimizeFor::Print] {
      let mut options = PdfOptions {
        optimize_for,
        ..PdfOptions::default()
      };
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
      let actual = decode_image(
        &gif,
        Some("image/gif"),
        RasterExportOptions::new(&options, 2.25, 3.0),
        None,
      )
      .unwrap();
      let DirectRasterEncoding::Sampled { pixels } = &actual.direct().encoding else {
        panic!("native GIF samples")
      };
      assert_eq!(&pixels.rgb[..6], &[180, 180, 180, 0, 0, 0]);
      assert_eq!(&pixels.alpha.as_deref().unwrap()[..2], &[255, 0]);
      assert_eq!(actual.direct().matte, Some([0.0; 3]));
    }
  }

  #[test]
  fn word_gif_transparent_palette_entries_export_white_with_a_binary_mask() {
    // Independent Native Word black/green/pink transparent-palette controls
    // all retain white hidden RGB. Opaque color and the mask are unchanged.
    for hidden in [[0, 0, 0], [0, 255, 0], [250, 40, 90]] {
      let rgba = image::RgbaImage::from_fn(3, 1, |x, _| {
        if x == 1 {
          Rgba([20, 120, 40, 255])
        } else {
          Rgba([hidden[0], hidden[1], hidden[2], 0])
        }
      });
      let mut gif = Vec::new();
      image::codecs::gif::GifEncoder::new(&mut gif)
        .encode_frame(image::Frame::new(rgba))
        .unwrap();
      let mut options = PdfOptions::default();
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
      let actual = decode_image(
        &gif,
        Some("image/gif"),
        RasterExportOptions::new(&options, 72.0, 72.0),
        None,
      )
      .unwrap();
      let DirectRasterEncoding::Sampled { pixels } = &actual.direct().encoding else {
        panic!("native GIF samples")
      };
      assert_eq!(pixels.rgb, [255, 255, 255, 20, 120, 40, 255, 255, 255]);
      assert_eq!(pixels.alpha.as_deref(), Some([0, 255, 0].as_slice()));
      assert_eq!(actual.direct().matte, None);
    }
  }

  #[test]
  fn word_gif_cache_separates_a_drawingml_blip_from_a_legacy_producer() {
    let source = image::RgbaImage::from_fn(3, 1, |x, _| {
      if x == 1 {
        Rgba([20, 120, 40, 255])
      } else {
        Rgba([0, 0, 0, 0])
      }
    });
    let mut gif = Vec::new();
    image::codecs::gif::GifEncoder::new(&mut gif)
      .encode_frame(image::Frame::new(source))
      .unwrap();
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    for states in [
      [
        BlipCompressionState::NotApplicable,
        BlipCompressionState::Unspecified,
      ],
      [
        BlipCompressionState::Unspecified,
        BlipCompressionState::NotApplicable,
      ],
    ] {
      let mut images = ImageSet::default();
      for state in states.into_iter().cycle().take(4) {
        let actual = images
          .raster_direct(&gif, Some("image/gif"), &options, None, (72.0, 24.0), state)
          .unwrap();
        let DirectRasterEncoding::Sampled { pixels } = &actual.direct().encoding else {
          panic!("tiny GIF stays lossless");
        };
        assert_eq!(pixels.alpha.as_deref(), Some([0, 255, 0].as_slice()));
        if state == BlipCompressionState::NotApplicable {
          assert_eq!(actual.direct().matte, None);
          assert_eq!(pixels.rgb, [255, 255, 255, 20, 120, 40, 255, 255, 255]);
        } else {
          assert_eq!(actual.direct().matte, Some([0.0, 0.0, 0.0]));
          assert_eq!(pixels.rgb, [0, 0, 0, 20, 120, 40, 0, 0, 0]);
        }
      }
      assert_eq!(images.rasters[&image_data_key(&gif)].len(), 2);
    }
  }

  #[test]
  fn word_screen_drawingml_gif_retains_the_same_color_and_mask_as_png() {
    let source = image::RgbaImage::from_fn(420, 270, |x, y| {
      Rgba([
        (x * 17 + y * 5) as u8,
        (x * 3 + y * 19) as u8,
        (x * 11 + y * 7) as u8,
        if x % 7 < 3 { 0 } else { 255 },
      ])
    });
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let prepare = |format| {
      export_decoded_image(
        DecodedRasterImage {
          image: DynamicImage::ImageRgba8(source.clone()),
          icc_profile: None,
          jpeg_has_real_physical_resolution: false,
        },
        format,
        RasterExportOptions::new(&options, 41.25, 25.5)
          .for_raster_format(format, RasterOwner::Source)
          .for_blip_compression_state(BlipCompressionState::Print),
        RasterOwner::Source,
      )
      .unwrap()
    };
    let png = prepare(RasterImageFormat::Png);
    let gif = prepare(RasterImageFormat::Gif);
    let DirectRasterEncoding::Dct { data, .. } = &png.direct().encoding else {
      panic!("complex reduced image selects JPEG");
    };
    assert_dct_image(&gif, data, true);
    assert_eq!(gif.size(), png.size());
    assert_eq!(gif.direct().alpha(), png.direct().alpha());
    assert_eq!(gif.direct().matte, Some([0.0, 0.0, 0.0]));
    assert!(!gif.direct().soft_mask_interpolate);
  }

  #[test]
  fn word_screen_unreduced_transparent_png_retains_jpeg_and_independent_alpha() {
    let source = image::RgbaImage::from_fn(256, 128, |x, y| {
      let value = (x + y * 256)
        .wrapping_mul(1_664_525)
        .wrapping_add(1_013_904_223);
      Rgba([
        value as u8,
        (value >> 8) as u8,
        (value >> 16) as u8,
        [0, 128, 255, 255][((x + y) % 4) as usize],
      ])
    });
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let export_options = RasterExportOptions::new(&options, 200.0, 120.0);
    assert_eq!(export_options.downsample_size(source.dimensions()), None);
    let actual = export_decoded_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(source.clone()),
        icc_profile: None,
        jpeg_has_real_physical_resolution: false,
      },
      RasterImageFormat::Png,
      export_options,
      RasterOwner::Source,
    )
    .unwrap();
    let jpeg = encode_office_h2v2_jpeg(&apply_black_matte(&source), 59).unwrap();
    assert_dct_image(&actual, &jpeg, true);
    assert_eq!(
      actual.direct().alpha().unwrap(),
      source.pixels().map(|p| p[3]).collect::<Vec<_>>()
    );
    assert_eq!(actual.direct().matte, Some([0.0; 3]));
    assert!(!actual.direct().soft_mask_interpolate);
  }

  #[test]
  fn microsoft_word_fixed_output_preserves_unscaled_binary_alpha_png_losslessly() {
    let source = image::RgbaImage::from_fn(64, 64, |x, y| {
      if (12..52).contains(&x) && (12..52).contains(&y) {
        Rgba([20, 120, 40, 255])
      } else {
        Rgba([255, 255, 255, 0])
      }
    });
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 64, 64, ColorType::Rgba8.into())
      .unwrap();
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let export_options = RasterExportOptions::new(&options, 72.0, 72.0);

    assert_eq!(export_options.downsample_size((64, 64)), None);
    let actual = decode_image(&png, Some("image/png"), export_options, None).unwrap();
    let expected = PdfRasterImage::from_dynamic_with_icc(
      DynamicImage::ImageRgba8(apply_black_matte(&source)),
      None,
    );
    assert_sampled_image(&actual, &expected, false);
    assert!(!actual.direct().soft_mask_interpolate);
    assert_eq!(actual.direct().matte, Some([0.0, 0.0, 0.0]));
  }

  #[test]
  fn microsoft_word_fixed_output_uses_the_shared_office_h2v2_jpeg_owner() {
    let source = image::RgbaImage::from_fn(64, 64, |x, y| {
      let value = (x + y * 64)
        .wrapping_mul(1_664_525)
        .wrapping_add(1_013_904_223);
      Rgba([value as u8, (value >> 8) as u8, (value >> 16) as u8, 255])
    });
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let export_options = RasterExportOptions::new(&options, 72.0, 72.0)
      .for_raster_format(RasterImageFormat::Jpeg, RasterOwner::Source);
    let actual = export_decoded_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(source.clone()),
        icc_profile: None,
        jpeg_has_real_physical_resolution: false,
      },
      RasterImageFormat::Jpeg,
      export_options,
      RasterOwner::Source,
    )
    .unwrap();
    let expected = encode_office_h2v2_jpeg(&source, 75).unwrap();
    assert_dct_image(&actual, &expected, true);
  }

  #[test]
  fn excel_print_keeps_indexed_png_when_packed_storage_is_smaller() {
    use RasterRealization::{Decoded, NativePng};
    use png::BitDepth::{Eight, Four, Two};

    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx);
    for (size, bit_depth, points, expected) in [
      ((324, 216), Four, 33.4, Decoded),
      ((324, 216), Four, 34.4, NativePng),
      ((324, 216), Two, 34.4, Decoded),
      ((170, 113), Eight, 25.5, Decoded),
      ((170, 113), Eight, 26.5, NativePng),
    ] {
      let metadata = RasterMetadata {
        original_color_type: image::ExtendedColorType::Rgb8,
        size,
        orientation: Orientation::NoTransforms,
        png: Some(PngMetadata {
          color_type: png::ColorType::Indexed,
          bit_depth,
          has_transparency: false,
          has_real_physical_resolution: false,
          grayscale_palette: false,
        }),
      };
      let owner = RasterOwner::Source;
      let format = RasterImageFormat::Png;
      let policy = RasterExportOptions::new(&options, points, points).for_source_format(
        owner,
        Some(format),
        points,
        points,
      );
      assert_eq!(
        RasterPlan::new(format, Some(metadata), owner, policy).realization,
        expected,
        "{size:?} {bit_depth:?} {points}"
      );
    }
  }

  #[test]
  fn excel_print_source_png_reduces_only_high_density_axes_without_short_axis_exemption() {
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx);
    // Native Excel Print controls retain the physical viewport while varying
    // only source PNG pixels. Both one-axis reductions and heights<=50 are
    // covered by observed outputs, independently of this implementation.
    for (source, expected) in [
      ((120, 31), None),
      ((166, 43), None),
      ((168, 44), None),
      ((170, 44), Some((123, 44))),
      ((168, 45), Some((168, 32))),
      ((172, 45), Some((123, 32))),
      ((180, 47), Some((123, 32))),
      ((192, 50), Some((123, 32))),
      ((195, 51), Some((123, 32))),
    ] {
      let policy = RasterExportOptions::new(&options, 44.321, 11.575).for_source_format(
        RasterOwner::Source,
        Some(RasterImageFormat::Png),
        44.321,
        11.575,
      );
      assert_eq!(
        policy.downsample_source_size(source, RasterImageFormat::Png, RasterOwner::Source),
        expected,
        "source={source:?}"
      );
    }
  }

  #[test]
  fn excel_print_picture_policy_keeps_fractional_allocation_and_other_owners_independent() {
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx);
    let base = RasterExportOptions::new(&options, 44.291536, 11.674561);
    let source = base.for_source_format(
      RasterOwner::Source,
      Some(RasterImageFormat::Png),
      44.291536,
      11.674561,
    );
    assert_eq!(
      source.downsample_source_size((180, 47), RasterImageFormat::Png, RasterOwner::Source),
      Some((123, 32))
    );
    assert!(source.use_gdiplus_jpeg_resampler);
    let jpeg = base.for_source_format(
      RasterOwner::Source,
      Some(RasterImageFormat::Jpeg),
      44.291536,
      11.674561,
    );
    assert_eq!(jpeg, source);
    assert_eq!(
      jpeg.downsample_source_size((168, 47), RasterImageFormat::Jpeg, RasterOwner::Source),
      Some((168, 32))
    );
    for (owner, format) in [
      (RasterOwner::Source, RasterImageFormat::Gif),
      (RasterOwner::WordStatic3d, RasterImageFormat::Png),
      (RasterOwner::OfficeChartMarker, RasterImageFormat::Png),
      (RasterOwner::ExcelOleBitmap, RasterImageFormat::Png),
    ] {
      assert_eq!(
        base.for_source_format(owner, Some(format), 44.291536, 11.674561),
        base
      );
    }
    for kind in [PdfDocumentKind::Docx, PdfDocumentKind::Pptx] {
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(kind);
      let base = RasterExportOptions::new(&options, 44.291536, 11.674561);
      assert_eq!(
        base.for_source_format(
          RasterOwner::Source,
          Some(RasterImageFormat::Png),
          44.291536,
          11.674561
        ),
        base
      );
    }
  }

  #[test]
  fn office_screen_reduction_uses_the_gdiplus_bilinear_phase() {
    let vertical = image::RgbaImage::from_fn(116, 72, |x, _| {
      if x == 50 {
        Rgba([238, 238, 238, 255])
      } else {
        Rgba([238, 238, 238, 0])
      }
    });
    let reduced = resize_for_office_screen(DynamicImage::ImageRgba8(vertical), (55, 34)).to_rgba8();
    assert_eq!(reduced.get_pixel(24, 17)[3], 97);
    assert_eq!(reduced.get_pixel(23, 17)[3], 0);
    assert_eq!(reduced.get_pixel(25, 17)[3], 0);

    let horizontal = image::RgbaImage::from_fn(116, 72, |_, y| {
      if y == 30 {
        Rgba([238, 238, 238, 255])
      } else {
        Rgba([238, 238, 238, 0])
      }
    });
    let reduced =
      resize_for_office_screen(DynamicImage::ImageRgba8(horizontal), (55, 34)).to_rgba8();
    assert_eq!(reduced.get_pixel(27, 14)[3], 165);
    assert_eq!(reduced.get_pixel(27, 13)[3], 0);
    assert_eq!(reduced.get_pixel(27, 15)[3], 0);
  }

  #[test]
  fn word_screen_png_area_boundary_preserves_opaque_color_and_hidden_rgb() {
    for (width, height) in [(419, 270), (420, 270), (270, 419), (270, 420)] {
      let source = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(width, height, |x, y| {
        Rgba([
          (x * 17 + y * 5) as u8,
          (x * 3 + y * 19) as u8,
          (x * 11 + y * 7) as u8,
          255,
        ])
      }));
      let expected = if width.max(height) < GDIPLUS_BITMAP_AREA_THRESHOLD {
        resize_for_office_screen(source.clone(), (55, 34))
      } else {
        resize_for_gdiplus_fixed_area(source.clone(), (55, 34))
      };
      assert_eq!(
        resize_for_word_screen_bitmap(source, (55, 34)).to_rgba8(),
        expected.to_rgba8()
      );
    }
    for hidden in [[0, 0, 0, 0], [0, 0, 255, 0], [255, 255, 255, 0]] {
      let source = image::RgbaImage::from_fn(420, 2, |x, _| {
        if x % 2 == 0 {
          Rgba([200, 0, 0, 255])
        } else {
          Rgba(hidden)
        }
      });
      let resized =
        resize_for_word_screen_bitmap(DynamicImage::ImageRgba8(source), (210, 1)).to_rgba8();
      assert!(resized.pixels().all(|pixel| pixel.0 == [199, 0, 0, 128]));
      assert!(
        apply_black_matte(&resized)
          .pixels()
          .all(|pixel| pixel.0 == [100, 0, 0, 128])
      );
    }
  }

  #[test]
  fn power_point_screen_source_density_triggers_each_axis_independently() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    for format in [RasterImageFormat::Png, RasterImageFormat::Jpeg] {
      for axis in [0, 1] {
        for (dpi, reduced) in [
          (149.0, None),
          (149.987, None),
          (150.0, Some((558, 303))),
          (150.1, Some((557, 303))),
          (150.5, Some((556, 302))),
          (151.0, Some((554, 301))),
        ] {
          let mut density = [149.0, 149.0];
          density[axis] = dpi;
          // Controls vary integer-EMU extents, not rounded pixel dimensions.
          let points = |pixels: f64, dpi: f64| ((pixels * 914400.0 / dpi).round() / 12700.0) as f32;
          let export = RasterExportOptions::new(
            &options,
            points(872.0, density[0]),
            points(475.0, density[1]),
          );
          let expected = reduced.map(|(width, height)| {
            if axis == 0 {
              (width, 475)
            } else {
              (872, height)
            }
          });
          assert_eq!(
            export.downsample_source_size((872, 475), format, RasterOwner::Source),
            expected,
            "{format:?}, axis {axis}, {dpi} DPI",
          );
        }
      }
    }
    // Word floors to whole twips before testing density.
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let export = RasterExportOptions::new(&options, 418.5963, 228.01976);
    assert_eq!(
      export.downsample_source_size((872, 475), RasterImageFormat::Png, RasterOwner::Source),
      export.downsample_size((872, 475)),
    );
  }

  #[test]
  fn word_screen_png_reduction_uses_the_floor_twip_density_boundary() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let points_for_density = |dpi: f64| ((64.0 * 914_400.0 / dpi).round() / 12_700.0) as f32;

    for (dpi, expected) in [
      (146.0, None),
      (149.0, None),
      (149.987, Some((40, 40))),
      (150.0, Some((40, 40))),
      (151.0, Some((40, 40))),
    ] {
      let extent_pt = points_for_density(dpi);
      let export = RasterExportOptions::new(&options, extent_pt, extent_pt);
      assert_eq!(
        export.downsample_source_size((64, 64), RasterImageFormat::Png, RasterOwner::Source,),
        expected,
        "{dpi} DPI",
      );
    }
  }

  #[test]
  fn word_screen_png_reduction_tests_each_axis_including_small_sources() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    // Native Word Screen exports: varying either density must preserve the
    // other axis, and 50 pixels is not a source-picture reduction boundary.
    for (size, dpi, expected) in [
      ((64, 39), (149.0, 100.0), None),
      ((64, 39), (150.0, 100.0), Some((40, 39))),
      ((64, 39), (100.0, 300.0), Some((64, 12))),
      ((64, 39), (300.0, 300.0), Some((20, 12))),
      ((64, 39), (149.987, 151.0), Some((40, 24))),
      ((39, 64), (150.0, 100.0), Some((24, 64))),
      ((128, 78), (300.0, 100.0), Some((40, 78))),
      ((50, 50), (300.0, 300.0), Some((15, 15))),
      ((50, 51), (300.0, 300.0), Some((15, 16))),
      ((51, 50), (300.0, 300.0), Some((16, 15))),
      ((51, 51), (300.0, 300.0), Some((16, 16))),
    ] {
      let points =
        |pixels: u32, dpi: f64| ((f64::from(pixels) * 914_400.0 / dpi).round() / 12_700.0) as f32;
      let export = RasterExportOptions::new(&options, points(size.0, dpi.0), points(size.1, dpi.1));
      assert_eq!(
        export.downsample_source_size(size, RasterImageFormat::Png, RasterOwner::Source),
        expected,
        "{size:?} at {dpi:?} DPI",
      );
    }
  }

  #[test]
  fn power_point_picture_jpeg_uses_independent_density_triggers() {
    for optimize_for in [PdfOptimizeFor::Screen, PdfOptimizeFor::Print] {
      let mut options = PdfOptions {
        optimize_for,
        ..Default::default()
      };
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
      let base = RasterExportOptions::new(&options, 72., 72.);
      let jpeg = base.for_raster_format(RasterImageFormat::Jpeg, RasterOwner::Source);
      let (threshold, target) = match optimize_for {
        PdfOptimizeFor::Screen => (150, 95),
        PdfOptimizeFor::Print => (275, 199),
      };
      let reduced =
        |size| jpeg.downsample_source_size(size, RasterImageFormat::Jpeg, RasterOwner::Source);
      assert_eq!(reduced((threshold - 1, 47)), None);
      assert_eq!(reduced((threshold, 47)), Some((target, 47)));
      assert_eq!(reduced((47, threshold)), Some((47, target)));
      assert!(jpeg.use_gdiplus_jpeg_resampler);
      assert!(!jpeg.without_downsampling().use_gdiplus_jpeg_resampler);
      if optimize_for == PdfOptimizeFor::Print {
        assert_eq!(
          base.for_raster_format(RasterImageFormat::Jpeg, RasterOwner::MetafilePreview),
          base
        );
      }
    }
  }

  #[test]
  fn power_point_screen_opaque_png_uses_bitmap_area_on_either_axis() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    let export = RasterExportOptions::new(&options, 42.0, 26.25);
    for (width, height) in [
      (419, 317),
      (420, 317),
      (421, 317),
      (317, 419),
      (317, 420),
      (317, 421),
    ] {
      let source = image::RgbaImage::from_fn(width, height, |x, y| {
        Rgba([
          (x * 17 + y * 5) as u8,
          (x * 3 + y * 19) as u8,
          (x * 11 + y * 7) as u8,
          255,
        ])
      });
      // Both original RGB PNG and opaque RGBA from blip effects select this
      // realization. Alpha-bearing PowerPoint sources are not reclassified.
      for dynamic in [
        DynamicImage::ImageRgba8(source.clone()),
        DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(source.clone()).to_rgb8()),
      ] {
        let mut png = Vec::new();
        dynamic
          .write_to(&mut Cursor::new(&mut png), RasterImageFormat::Png)
          .unwrap();
        let actual = decode_image(&png, Some("image/png"), export, None).unwrap();
        let expected = if width.max(height) < GDIPLUS_BITMAP_AREA_THRESHOLD {
          DynamicImage::ImageRgba8(resize_gdiplus_bilinear(dynamic.into_rgba8(), (55, 34)))
        } else {
          resize_for_gdiplus_fixed_area(dynamic, (55, 34))
        };
        let jpeg = encode_office_h2v2_jpeg(&expected.to_rgba8(), 59).unwrap();
        assert_dct_image(&actual, &jpeg, true);
      }
    }
  }

  #[test]
  fn word_print_png_preserves_dct_and_independent_mask_without_resizing() {
    let source = image::RgbaImage::from_fn(80, 52, |x, y| {
      Rgba([
        (x * 17 + y * 5) as u8,
        (x * 3 + y * 19) as u8,
        (x * 11 + y * 7) as u8,
        (x * 7 + y * 3) as u8,
      ])
    });
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 80, 52, ColorType::Rgba8.into())
      .unwrap();
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Print,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let export = RasterExportOptions::new(&options, 80.0, 52.0);
    let actual = decode_image(&png, Some("image/png"), export, None).unwrap();
    // Word's 80x52 export matches the complete JPEG scan when each
    // associated component is truncated before chroma subsampling.
    let expected = encode_office_h2v2_jpeg(&black_matte_with_bias(&source, 0), 75).unwrap();
    assert_dct_image(&actual, &expected, true);
    assert_eq!(actual.direct().matte, Some([0.0; 3]));
    assert!(!actual.direct().soft_mask_interpolate);
    let alpha = source.pixels().map(|pixel| pixel[3]).collect::<Vec<_>>();
    assert_eq!(actual.direct().alpha(), Some(alpha.as_slice()));
  }

  #[test]
  fn word_screen_png_reduction_preserves_dct_and_independent_soft_mask() {
    let source = image::RgbaImage::from_fn(420, 270, |x, y| {
      Rgba([
        (x * 17 + y * 5) as u8,
        (x * 3 + y * 19) as u8,
        (x * 11 + y * 7) as u8,
        (x * 7 + y * 3) as u8,
      ])
    });
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 420, 270, ColorType::Rgba8.into())
      .unwrap();
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let export_options = RasterExportOptions::new(&options, 42.0, 26.25);
    let actual = decode_image(&png, Some("image/png"), export_options, None).unwrap();
    let sampled =
      resize_for_word_screen_bitmap(DynamicImage::ImageRgba8(source), (55, 34)).to_rgba8();
    let expected = encode_office_h2v2_jpeg(
      &apply_black_matte(&sampled),
      export_options.jpeg_quality.unwrap(),
    )
    .unwrap();
    assert_dct_image(&actual, &expected, true);
    assert_eq!(actual.direct().matte, Some([0.0, 0.0, 0.0]));
    assert!(!actual.direct().soft_mask_interpolate);
    let DirectRasterEncoding::Dct {
      alpha: Some(alpha), ..
    } = &actual.direct().encoding
    else {
      panic!("expected the independently sampled mask");
    };
    assert_eq!(
      alpha.as_ref(),
      sampled.pixels().map(|pixel| pixel[3]).collect::<Vec<_>>()
    );
  }

  #[test]
  fn excel_screen_png_allocates_before_twip_rounding() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx);
    for (width, height, samples) in [
      (96.0, 92.25, (127, 122)),
      (96.0, 92.28, (127, 123)),
      (93.79, 87.79, (125, 117)),
      (44.291536, 11.674561, (59, 15)),
    ] {
      let base = RasterExportOptions::new(&options, width, height);
      let policy = base.for_source_format(
        RasterOwner::Source,
        Some(RasterImageFormat::Png),
        width,
        height,
      );
      assert_eq!(
        policy,
        RasterExportOptions {
          max_size_px: policy.max_size_px,
          ..base
        }
      );
      assert_eq!(
        policy.downsample_source_size((500, 500), RasterImageFormat::Png, RasterOwner::Source),
        Some(samples)
      );
    }
  }

  #[test]
  fn excel_screen_reduces_png_axes_independently_at_their_physical_density() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx);
    let format = RasterImageFormat::Png;
    for (source, width, height, samples) in [
      ((36, 36), 13.13, 14.05, Some((17, 18))),
      ((36, 36), 17.50, 17.287, None),
      ((36, 36), 10.56, 21.77, Some((14, 36))),
      ((36, 36), 17.34, 8.91, Some((36, 11))),
      // Excel keeps the fractional extent. The 872-pixel axis crosses
      // 150 dpi at 418.56 pt, independently of the 475-pixel axis.
      ((872, 475), 418.44, 232.92, Some((557, 475))),
      ((872, 475), 418.5963, 228.01976, None),
      ((872, 475), 418.69, 232.92, None),
      ((872, 475), 419.16, 204.24, Some((872, 272))),
    ] {
      let policy = RasterExportOptions::new(&options, width, height).for_source_format(
        RasterOwner::Source,
        Some(format),
        width,
        height,
      );
      assert_eq!(
        policy.downsample_source_size(source, format, RasterOwner::Source),
        samples
      );
    }
  }

  #[test]
  fn office_print_keeps_a_monochrome_emf_bitmap_packed() {
    let mut png = Vec::new();
    let mut enc = png::Encoder::new(&mut png, 17, 2);
    enc.set_color(png::ColorType::Indexed);
    enc.set_depth(png::BitDepth::One);
    enc.set_palette([0, 0, 0, 255, 255, 255].as_slice());
    enc
      .write_header()
      .unwrap()
      .write_image_data(&[0xAA, 0x55, 0x80, 0, 0xFF, 0])
      .unwrap();
    let native = NativePng::parse(&png).unwrap();
    for kind in [
      PdfDocumentKind::Docx,
      PdfDocumentKind::Pptx,
      PdfDocumentKind::Xlsx,
    ] {
      let mut options = PdfOptions::default();
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(kind);
      let actual = decode_image(
        &png,
        Some(EMF_INDEXED_DIB_CONTENT_TYPE),
        RasterExportOptions::new(&options, 17., 2.),
        None,
      )
      .unwrap();
      let image = actual.direct();
      assert_eq!(image.bits_per_component, 1);
      let DirectRasterEncoding::GrayPng { data, .. } = &image.encoding else {
        panic!("expected one-bit grayscale")
      };
      assert_eq!(data.as_ref(), native.idat);
    }
  }

  #[test]
  fn excel_screen_reuses_the_first_emf_bitmap_at_later_sizes() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx);
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(&[128; 36 * 36 * 4], 36, 36, ColorType::Rgba8.into())
      .unwrap();
    for (first, expected) in [(8.0, (10, 10)), (28.0, (36, 36))] {
      let mut images = ImageSet::default();
      let mut draw = |kind, side| {
        let data = images.retain_metafile_stream(&png);
        images
          .raster_direct(
            &data,
            Some(kind),
            &options,
            None,
            (side, side),
            BlipCompressionState::Unspecified,
          )
          .unwrap()
          .size()
      };
      assert_eq!(draw(EXCEL_EMF_BITMAP_CONTENT_TYPE, first), expected);
      assert_eq!(draw(EXCEL_EMF_BITMAP_CONTENT_TYPE, 14.8), expected);
      assert_eq!(draw("image/png", 14.8), (19, 19));
    }
  }

  #[test]
  fn excel_screen_stretched_reductions_are_page_local_until_source_size_is_used() {
    let mut plan = ExcelScreenPicturePlan {
      source: (0, 0),
      dimensions: (960, 480),
      full_resolution: None,
      stretched_displays: HashMap::default(),
    };
    let larger = (108.0, 51.0);
    let small = (81.0, 38.0);
    plan.stretched_displays.insert(
      0,
      vec![RasterDisplay {
        size_pt: larger,
        samples: None,
        source_crop: None,
      }],
    );
    assert_eq!(plan.display_size(small, 0), larger);
    assert_eq!(plan.display_size(small, 1), small);
    let original = (720.0, 360.0);
    plan.full_resolution = Some(original);
    assert_eq!(plan.display_size(small, 1), original);
    let proportional = (80.0, 40.0);
    assert_eq!(plan.display_size(proportional, 1), proportional);
  }

  #[test]
  fn powerpoint_and_excel_screen_png_preserve_dct_and_independent_soft_mask() {
    let source = image::RgbaImage::from_fn(420, 270, |x, y| {
      Rgba([
        (x * 17 + y * 5) as u8,
        (x * 3 + y * 19) as u8,
        (x * 11 + y * 7) as u8,
        (x * 7 + y * 3) as u8,
      ])
    });
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 420, 270, ColorType::Rgba8.into())
      .unwrap();
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    for kind in [PdfDocumentKind::Pptx, PdfDocumentKind::Xlsx] {
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(kind);
      for (width_pt, height_pt) in [(420.0, 270.0), (42.0, 26.25)] {
        let export_options = RasterExportOptions::new(&options, width_pt, height_pt);
        let actual = decode_image(&png, Some("image/png"), export_options, None).unwrap();
        let sampled = match export_options.downsample_size(source.dimensions()) {
          Some(size) => {
            resize_for_gdiplus_argb_bitmap(DynamicImage::ImageRgba8(source.clone()), size)
              .into_rgba8()
          }
          None => source.clone(),
        };
        let expected = encode_office_h2v2_jpeg(
          &black_matte_with_bias(&sampled, 0),
          export_options.jpeg_quality.unwrap(),
        )
        .unwrap();
        assert_dct_image(&actual, &expected, true);
        assert_eq!(actual.direct().matte, Some([0.0; 3]));
        assert!(!actual.direct().soft_mask_interpolate);
        let DirectRasterEncoding::Dct {
          alpha: Some(alpha), ..
        } = &actual.direct().encoding
        else {
          panic!("expected the independently sampled mask");
        };
        assert_eq!(
          alpha.as_ref(),
          sampled.pixels().map(|pixel| pixel[3]).collect::<Vec<_>>()
        );
      }
    }
  }

  #[test]
  fn powerpoint_screen_png_counts_retained_metadata_in_the_jpeg_trial() {
    for alpha in [133, 255] {
      let straight = image::RgbaImage::from_fn(59, 28, |x, y| {
        let value = x.wrapping_add(59 * y).wrapping_mul(1_664_525);
        Rgba([value as u8, (value >> 8) as u8, (value >> 16) as u8, alpha])
      });
      let has_alpha = alpha != u8::MAX;
      assert!(
        encode_office_screen_rgb_jpeg(&straight, has_alpha, 59, 0, 0)
          .unwrap()
          .is_some()
      );
      assert!(
        encode_office_screen_rgb_jpeg(&straight, has_alpha, 59, 6_398, 0)
          .unwrap()
          .is_none()
      );
    }
  }

  #[test]
  fn word_print_jpeg_large_bitmap_scaler_matches_gdiplus_q16_area_coverage() {
    let mut source = image::RgbaImage::from_pixel(443, 1, Rgba([0, 0, 0, 255]));
    source.put_pixel(100, 0, Rgba([255, 0, 0, 255]));
    source.put_pixel(101, 0, Rgba([0, 255, 0, 255]));
    source.put_pixel(102, 0, Rgba([0, 0, 255, 255]));

    let reduced = resize_for_gdiplus_bitmap(DynamicImage::ImageRgba8(source), (315, 1)).to_rgba8();
    let non_black = reduced
      .enumerate_pixels()
      .filter(|(_, _, pixel)| pixel.0[..3] != [0, 0, 0])
      .map(|(x, y, pixel)| (x, y, pixel.0))
      .collect::<Vec<_>>();
    assert_eq!(
      non_black,
      vec![
        (71, 0, [181, 47, 0, 255]),
        (72, 0, [0, 135, 120, 255]),
        (73, 0, [0, 0, 61, 255]),
      ]
    );
    assert!(reduced.pixels().all(|pixel| pixel[3] == 255));
  }

  #[test]
  fn gdiplus_opaque_bilinear_matches_native_color_samples() {
    // Native Bilinear/PixelOffsetDefault output for an independently generated
    // RGB pattern, including both integer and fractional source coordinates.
    let source = image::RgbaImage::from_fn(7, 5, |x, y| {
      Rgba([
        ((37 * x + 19 * y + 11) % 256) as u8,
        ((13 * x + 29 * y + 37) % 256) as u8,
        ((71 * x + 7 * y + 83) % 256) as u8,
        255,
      ])
    });
    let reduced = resize_for_gdiplus_bitmap(DynamicImage::ImageRgba8(source), (4, 3)).to_rgba8();
    let expected = [
      [11, 37, 83],
      [76, 60, 207],
      [141, 83, 76],
      [205, 105, 200],
      [43, 85, 95],
      [107, 108, 219],
      [172, 131, 87],
      [194, 154, 147],
      [74, 134, 106],
      [139, 156, 231],
      [204, 179, 99],
      [141, 202, 159],
    ];
    for (actual, expected) in reduced.pixels().zip(expected) {
      assert_eq!(actual.0, [expected[0], expected[1], expected[2], 255]);
    }
  }

  #[test]
  fn word_print_jpeg_bitmap_scaler_switches_on_either_420_pixel_axis() {
    let target = (298, 1);
    let below = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(419, 1, |x, _| {
      Rgba([(x & 1) as u8 * 255, (x % 7) as u8 * 31, 19, 255])
    }));
    let reduced = resize_for_gdiplus_bitmap(below, target).to_rgba8();
    // Native 419x1 to298x1 samples distinguish the small-bitmap bilinear
    // owner from the floating approximation used by the Screen alpha path.
    for (x, expected) in [
      (0, [0, 0, 19, 255]),
      (1, [152, 44, 19, 255]),
      (16, [127, 46, 19, 255]),
      (73, [163, 144, 19, 255]),
      (149, [128, 93, 19, 255]),
      (297, [104, 142, 19, 255]),
    ] {
      assert_eq!(reduced.get_pixel(x, 0).0, expected);
    }

    let wide = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(420, 1, |x, _| {
      Rgba([(x & 1) as u8 * 255, (x % 7) as u8 * 31, 19, 255])
    }));
    assert_eq!(
      resize_for_gdiplus_bitmap(wide.clone(), target).to_rgba8(),
      resize_for_gdiplus_fixed_area(wide, target).to_rgba8()
    );

    let tall = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(1, 420, |_, y| {
      Rgba([(y & 1) as u8 * 255, (y % 7) as u8 * 31, 19, 255])
    }));
    assert_eq!(
      resize_for_gdiplus_bitmap(tall.clone(), (1, 298)).to_rgba8(),
      resize_for_gdiplus_fixed_area(tall, (1, 298)).to_rgba8()
    );
  }

  #[test]
  fn configured_jpeg_policy_reencodes_an_ordinary_opaque_png_color_plane() {
    let source = image::RgbImage::from_fn(39, 29, |x, y| {
      let value = (x + y * 39)
        .wrapping_mul(1_664_525)
        .wrapping_add(1_013_904_223);
      image::Rgb([value as u8, (value >> 8) as u8, (value >> 16) as u8])
    });
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 39, 29, ColorType::Rgb8.into())
      .unwrap();
    let export_options = RasterExportOptions {
      use_lossless_compression: false,
      jpeg_quality: Some(60),
      max_size_px: None,
      downsample_trigger_px: None,
      print_picture_downsample_trigger_px: None,
      stroked_border_size: None,
      word_screen_samples: None,
      texture_samples: None,
      exact_downsample_trigger: false,
      use_gdiplus_jpeg_resampler: false,
      allow_interpolation: false,
      blip_compression_state: BlipCompressionState::NotApplicable,
      profile: RasterExportProfile::Requested,
    };

    assert!(raster_compression_change_requested(
      RasterImageFormat::Png,
      export_options,
      RasterOwner::Source,
    ));
    let actual = decode_image(&png, Some("image/png"), export_options, None).unwrap();
    let expected = encode_jpeg(&DynamicImage::ImageRgb8(source), 60).unwrap();
    assert_dct_image(&actual, &expected, false);

    let lossless = RasterExportOptions {
      use_lossless_compression: true,
      jpeg_quality: None,
      ..export_options
    };
    assert!(!raster_compression_change_requested(
      RasterImageFormat::Png,
      lossless,
      RasterOwner::Source,
    ));
  }

  #[test]
  fn configured_jpeg_policy_keeps_a_compressible_small_surface_lossless() {
    let source = image::RgbImage::from_pixel(55, 34, image::Rgb([238, 238, 238]));
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 55, 34, ColorType::Rgb8.into())
      .unwrap();
    let export_options = RasterExportOptions {
      use_lossless_compression: false,
      jpeg_quality: Some(75),
      max_size_px: None,
      downsample_trigger_px: None,
      print_picture_downsample_trigger_px: None,
      stroked_border_size: None,
      word_screen_samples: None,
      texture_samples: None,
      exact_downsample_trigger: false,
      use_gdiplus_jpeg_resampler: false,
      allow_interpolation: true,
      blip_compression_state: BlipCompressionState::NotApplicable,
      profile: RasterExportProfile::Requested,
    };

    let actual = decode_image(&png, Some("image/png"), export_options, None).unwrap();
    let expected = PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgb8(source), None);
    assert_sampled_image(&actual, &expected, false);
  }

  #[test]
  fn word_shape_story_jpeg_preserves_encoded_color_and_independent_soft_mask() {
    // Office testWPGtextboxes: RGB DCT object 15, A8 SMask object 16,
    // black Matte and no mask interpolation. Keep the WPG sampling contract
    // independent of how its completed surface is serialized.
    let source = image::RgbaImage::from_fn(39, 29, |x, y| {
      let value = (x + y * 39)
        .wrapping_mul(1_664_525)
        .wrapping_add(1_013_904_223);
      Rgba([value as u8, (value >> 8) as u8, (value >> 16) as u8, 255])
    });
    let sampled = resample_wordprocessing_shape_story_bitmap(&source);
    let expected = encode_office_h2v2_jpeg(&apply_black_matte(&sampled), 60).unwrap();
    assert!(expected.len() < sampled.as_raw().len() / 4 * 3);
    let alpha = sampled.pixels().map(|pixel| pixel[3]).collect::<Vec<_>>();
    for interpolate in [false, true] {
      let options = RasterExportOptions {
        use_lossless_compression: false,
        jpeg_quality: Some(60),
        max_size_px: None,
        downsample_trigger_px: None,
        print_picture_downsample_trigger_px: None,
        stroked_border_size: None,
        word_screen_samples: None,
        texture_samples: None,
        exact_downsample_trigger: false,
        use_gdiplus_jpeg_resampler: false,
        allow_interpolation: interpolate,
        blip_compression_state: BlipCompressionState::NotApplicable,
        profile: RasterExportProfile::MicrosoftOfficeFixedOutput {
          document_kind: PdfDocumentKind::Docx,
          optimize_for: PdfOptimizeFor::Screen,
        },
      };
      let actual = export_wordprocessing_shape_story_image(
        DecodedRasterImage {
          image: DynamicImage::ImageRgba8(source.clone()),
          icc_profile: None,
          jpeg_has_real_physical_resolution: false,
        },
        options,
      )
      .unwrap();
      assert!(matches!(
        actual.direct().encoding,
        DirectRasterEncoding::Dct { .. }
      ));
      assert_dct_image(&actual, &expected, interpolate);
      assert_eq!(actual.direct().alpha(), Some(alpha.as_slice()));
      assert_eq!(actual.direct().matte, Some([0.0, 0.0, 0.0]));
      assert!(!actual.direct().soft_mask_interpolate);
    }
  }

  #[test]
  fn word_locked_canvas_print_keeps_flat_colors_and_encoded_photo_samples() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Print,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let export = |rgba| {
      export_wordprocessing_locked_canvas_device_image(
        DecodedRasterImage {
          image: DynamicImage::ImageRgba8(rgba),
          icc_profile: None,
          jpeg_has_real_physical_resolution: false,
        },
        RasterExportOptions {
          use_lossless_compression: false,
          jpeg_quality: Some(75),
          allow_interpolation: true,
          ..RasterExportOptions::new(&options, 144.0, 144.0)
        },
      )
      .unwrap()
    };
    let flat = export(image::RgbaImage::from_pixel(
      256,
      256,
      Rgba([20, 50, 80, 128]),
    ));
    assert!(matches!(
      flat.direct().encoding,
      DirectRasterEncoding::Sampled { .. }
    ));
    let photo = image::RgbaImage::from_fn(256, 256, |x, y| {
      Rgba([x as u8, y as u8, (x ^ y) as u8, 192])
    });
    let expected = encode_office_h2v2_jpeg(&apply_black_matte(&photo), 75).unwrap();
    let actual = export(photo);
    assert_dct_image(&actual, &expected, true);
    assert!(!actual.direct().soft_mask_interpolate);
    assert_eq!(actual.direct().matte, Some([0.0; 3]));
    assert!(actual.direct().alpha().unwrap().iter().all(|&a| a == 192));
  }

  #[test]
  fn word_locked_canvas_device_resolves_associated_color_once() {
    let source = image::RgbaImage::from_fn(640, 320, |x, _| {
      if x % 2 == 0 {
        Rgba([255, 0, 0, 128])
      } else {
        Rgba([0, 0, 255, 0])
      }
    });
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let options = RasterExportOptions {
      use_lossless_compression: true,
      // Isolate association/resolve from the separately tested Office
      // inclusive-endpoint conversion of a physical display extent.
      max_size_px: RasterPixelLimits::from_pixels(160.0, 80.0),
      ..RasterExportOptions::new(&options, 120.0, 60.0)
    };
    let actual = export_wordprocessing_locked_canvas_device_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(source),
        icc_profile: None,
        jpeg_has_real_physical_resolution: false,
      },
      options,
    )
    .unwrap();
    assert_eq!(actual.size(), (160, 80));
    assert_eq!(actual.direct().matte, Some([0.0, 0.0, 0.0]));
    assert!(!actual.direct().interpolate);
    let DirectRasterEncoding::Sampled { pixels } = &actual.direct().encoding else {
      panic!("lossless canvas");
    };
    assert!(
      pixels
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .all(|rgb| *rgb == [64, 0, 0])
    );
    assert!(
      actual
        .direct()
        .alpha()
        .unwrap()
        .iter()
        .all(|alpha| *alpha == 64)
    );
    assert_eq!(
      RasterOwner::from_content_type(Some(WORD_LOCKED_CANVAS_DEVICE_BITMAP_CONTENT_TYPE)),
      RasterOwner::WordLockedCanvasDevice
    );
  }

  #[test]
  fn word_locked_canvas_consumes_configured_downsampling_before_compression() {
    // The working canvas is 200 DPI; the fixed-output profile independently
    // selects its final size. Lossless compression must not bypass that step.
    let source = image::RgbaImage::from_pixel(383, 164, Rgba([30, 70, 110, 255]));
    for optimize_for in [PdfOptimizeFor::Screen, PdfOptimizeFor::Print] {
      let mut options = PdfOptions {
        optimize_for,
        ..PdfOptions::default()
      };
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
      let base = RasterExportOptions::new(&options, 138.103, 59.35244);
      let expected_size = match optimize_for {
        PdfOptimizeFor::Screen => (184, 79),
        PdfOptimizeFor::Print => (383, 164),
      };
      assert_eq!(
        base
          .downsample_size(source.dimensions())
          .unwrap_or(source.dimensions()),
        expected_size
      );
      for use_lossless_compression in [false, true] {
        let actual = export_wordprocessing_locked_canvas_image(
          DecodedRasterImage {
            image: DynamicImage::ImageRgba8(source.clone()),
            icc_profile: None,
            jpeg_has_real_physical_resolution: false,
          },
          RasterExportOptions {
            use_lossless_compression,
            ..base
          },
        )
        .unwrap();
        assert_eq!(actual.size(), expected_size);
      }
    }
  }

  #[test]
  fn word_shape_story_bitmap_uses_the_wpg_subpixel_phase() {
    let source = image::RgbaImage::from_pixel(3, 3, Rgba([40, 80, 160, 255]));

    let sampled = resample_wordprocessing_shape_story_bitmap(&source);

    assert_eq!(sampled.get_pixel(0, 0).0, [40, 80, 160, 167]);
    assert_eq!(sampled.get_pixel(2, 0).0, [40, 80, 160, 191]);
    assert_eq!(sampled.get_pixel(0, 2).0, [40, 80, 160, 223]);
    assert_eq!(sampled.get_pixel(2, 2).0, [40, 80, 160, 255]);

    let hidden_color =
      image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 0]).unwrap();
    let sampled = resample_wordprocessing_shape_story_bitmap(&hidden_color);
    assert_eq!(sampled.get_pixel(1, 0).0, [255, 0, 0, 70]);
  }

  #[test]
  fn custom_raster_preserves_icc_profile() {
    let profile = vec![0_u8; 128];
    let image =
      PdfRasterImage::from_dynamic_with_icc(DynamicImage::new_rgb8(1, 1), Some(profile.clone()));

    assert_eq!(
      image.pixels.icc_profile.as_deref(),
      Some(profile.as_slice())
    );
  }

  #[test]
  fn word_print_reduced_rgba_keeps_native_color_and_alpha_planes() {
    // Independent 707x707 -> 171x171 Office controls, with/without alpha.
    // This catches both the old JPEG choice and the missing GDI+ reciprocal
    // conversion between area sampling and the final PDF matte association.
    for (alpha, expected_rgb_crc, expected_alpha_crc) in [
      (128, 2_802_681_996, Some(1_342_016_648)),
      (255, 1_397_335_623, None),
    ] {
      let source = image::RgbaImage::from_pixel(707, 707, Rgba([200, 50, 150, alpha]));
      let mut png = Vec::new();
      PngEncoder::new(&mut png)
        .write_image(source.as_raw(), 707, 707, ColorType::Rgba8.into())
        .unwrap();
      let mut options = PdfOptions {
        optimize_for: PdfOptimizeFor::Print,
        ..PdfOptions::default()
      };
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
      let actual = decode_image(
        &png,
        Some("image/png"),
        RasterExportOptions::new(&options, 61.7, 61.7),
        None,
      )
      .unwrap();
      assert_eq!(actual.size(), (171, 171));
      let DirectRasterEncoding::Sampled { pixels } = &actual.direct().encoding else {
        panic!("native Print controls keep this color plane lossless");
      };
      let mut crc = flate2::Crc::new();
      crc.update(&pixels.rgb);
      assert_eq!(crc.sum(), expected_rgb_crc);
      let actual_alpha_crc = actual.direct().alpha().map(|alpha| {
        let mut crc = flate2::Crc::new();
        crc.update(alpha);
        crc.sum()
      });
      assert_eq!(actual_alpha_crc, expected_alpha_crc);
      assert_eq!(actual.direct().matte, expected_alpha_crc.map(|_| [0.0; 3]));
      assert!(!actual.direct().interpolate);
      assert!(!actual.direct().soft_mask_interpolate);
    }
  }

  #[test]
  fn word_print_png_opaque_resampling_matches_native_color_planes() {
    // Independent Word exports cover three patterns across the small/large
    // GDI+ bitmap boundary. CRC32 pins every RGB sample, not just dimensions.
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    for (width, pattern, expected_crc) in [
      (299, "impulse", 0x2b8e9da4),
      (299, "checker", 0xec0389f4),
      (299, "step", 0x57524057),
      (419, "impulse", 0xa5809652),
      (419, "checker", 0x98dab377),
      (419, "step", 0x6a85295c),
      (420, "impulse", 0xd4df3286),
      (420, "checker", 0x794cfda7),
      (420, "step", 0x695f6525),
      (435, "impulse", 0xc82aa3b0),
      (435, "checker", 0x001b28be),
      (435, "step", 0x83260d35),
    ] {
      for rgba_storage in [false, true] {
        let source = image::RgbImage::from_fn(width, 205, |x, y| {
          let black = match pattern {
            "impulse" => x % 17 == 3 && y % 19 == 7,
            "checker" => (x / 7 + y / 11) % 2 == 0,
            "step" => (x < width / 2 && y < 103) || (x >= width / 2 && y >= 103),
            _ => unreachable!(),
          };
          image::Rgb([if black { 0 } else { 255 }; 3])
        });
        let source = if rgba_storage {
          DynamicImage::ImageRgba8(DynamicImage::ImageRgb8(source).to_rgba8())
        } else {
          DynamicImage::ImageRgb8(source)
        };
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
          .write_image(source.as_bytes(), width, 205, source.color().into())
          .unwrap();
        let output = decode_image(
          &png,
          Some("image/png"),
          RasterExportOptions::new(&options, 63.35, 27.35),
          None,
        )
        .unwrap();
        assert_eq!(output.size(), (175, 75));
        let DirectRasterEncoding::Sampled { pixels } = &output.direct().encoding else {
          panic!("native PNG planes are lossless");
        };
        let mut crc = flate2::Crc::new();
        crc.update(&pixels.rgb);
        assert_eq!(
          crc.sum(),
          expected_crc,
          "width={width}, pattern={pattern}, RGBA={rgba_storage}"
        );
      }
    }
  }

  #[test]
  fn word_print_small_png_bilinear_matches_native_color_and_alpha() {
    // Complete GDI+ Bitmap(Image,w,h) planes, independently observed for
    // ramp/noise/edge PNGs, opaque/partial alpha, and two reduction ratios.
    let native_crc = [
      1_800_669_230,
      32_924_228,
      2_162_849_741,
      2_004_040_249,
      3_837_293_241,
      4_016_153_602,
      2_482_989_404,
      157_299_024,
      2_257_517_118,
      180_352_580,
      1_742_168_475,
      1_206_199_699,
    ];
    let mut case = 0;
    for pattern in 0..3 {
      for partial in [false, true] {
        for size in [22, 39] {
          let source = image::RgbaImage::from_fn(256, 256, |x, y| {
            let rgb = match pattern {
              0 => [(x * 3 + y * 5) % 256, (x + y * 2) % 256, (x * 7 + y) % 256],
              1 => {
                let mut state = x + y * 256 + 1;
                state = (state ^ (state >> 16)).wrapping_mul(0x7feb_352d);
                state = (state ^ (state >> 15)).wrapping_mul(0x846c_a68b);
                state ^= state >> 16;
                [state & 255, (state >> 8) & 255, (state >> 16) & 255]
              }
              _ => {
                let value = if (x / 7 + y / 11) % 2 == 0 { 255 } else { 0 };
                [value, 255 - value, (x * 13 + y * 3) % 256]
              }
            };
            Rgba([
              rgb[0] as u8,
              rgb[1] as u8,
              rgb[2] as u8,
              if partial {
                ((x * 37 + y * 11) % 256) as u8
              } else {
                255
              },
            ])
          });
          let resized =
            resize_for_gdiplus_argb_bitmap(DynamicImage::ImageRgba8(source), (size, size));
          let mut crc = flate2::Crc::new();
          crc.update(resized.to_rgba8().as_raw());
          assert_eq!(
            crc.sum(),
            native_crc[case],
            "pattern={pattern}, partial={partial}, size={size}"
          );
          case += 1;
        }
      }
    }
    assert_eq!(case, native_crc.len());
  }

  #[test]
  fn word_print_decoded_png_discards_source_icc_and_requested_keeps_it() {
    let mut profile = vec![0_u8; 132];
    profile[..4].copy_from_slice(&132_u32.to_be_bytes());
    profile[16..20].copy_from_slice(b"RGB ");
    profile[36..40].copy_from_slice(b"acsp");
    let mut office = PdfOptions::default();
    office.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    for (width, height) in [(87, 41), (435, 205)] {
      for partial_alpha in [false, true] {
        let source = image::RgbaImage::from_fn(width, height, |x, y| {
          Rgba([
            24,
            180,
            90,
            if partial_alpha {
              ((x * 37 + y * 11) % 256) as u8
            } else {
              255
            },
          ])
        });
        let mut png = Vec::new();
        let mut encoder = PngEncoder::new(&mut png);
        encoder.set_icc_profile(profile.clone()).unwrap();
        encoder
          .write_image(source.as_raw(), width, height, ColorType::Rgba8.into())
          .unwrap();
        for (options, keeps_profile) in [(&office, false), (&PdfOptions::default(), true)] {
          let output = decode_image(
            &png,
            Some("image/png"),
            RasterExportOptions::new(options, 63.35, 27.35),
            None,
          )
          .unwrap();
          assert_eq!(
            output.direct().icc_profile(),
            keeps_profile.then_some(profile.as_slice())
          );
        }
      }
    }
  }

  #[test]
  fn power_point_screen_png_surfaces_use_device_rgb_in_both_compression_paths() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    let profile = vec![23_u8; 132];

    let palette = image::RgbaImage::from_fn(319, 107, |x, y| Rgba([242, 47, 57, (x + y) as u8]));
    let lossless = export_decoded_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(palette),
        icc_profile: Some(profile.clone()),
        jpeg_has_real_physical_resolution: false,
      },
      RasterImageFormat::Png,
      RasterExportOptions::new(&options, 239.25, 80.25),
      RasterOwner::Source,
    )
    .unwrap();
    let DirectRasterEncoding::Sampled { pixels } = &lossless.direct().encoding else {
      panic!(
        "expected sampled raster, got {:?}",
        lossless.direct().encoding
      );
    };
    assert!(pixels.icc_profile.is_none());

    let gradient = image::RgbaImage::from_fn(721, 18, |x, y| {
      Rgba([
        (57 + x * 183 / 720) as u8,
        (50 + x * 182 / 720 + y % 3) as u8,
        (60 + x * 158 / 720 + y % 5) as u8,
        (144 + (x + y) % 112) as u8,
      ])
    });
    let lossy = export_decoded_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(gradient),
        icc_profile: Some(profile),
        jpeg_has_real_physical_resolution: false,
      },
      RasterImageFormat::Png,
      RasterExportOptions::new(&options, 540.75, 13.5),
      RasterOwner::Source,
    )
    .unwrap();
    let DirectRasterEncoding::Dct { icc_profile, .. } = &lossy.direct().encoding else {
      panic!("expected DCT raster, got {:?}", lossy.direct().encoding);
    };
    assert!(icc_profile.is_none());
  }

  #[test]
  fn office_reduced_jpeg_discards_pdf_icc_but_requested_export_preserves_it() {
    let source = image::RgbImage::from_fn(300, 300, |x, y| {
      let value = (x + y * 300)
        .wrapping_mul(1_664_525)
        .wrapping_add(1_013_904_223);
      image::Rgb([value as u8, (value >> 8) as u8, (value >> 16) as u8])
    });
    let mut profile = vec![0_u8; 132];
    profile[..4].copy_from_slice(&132_u32.to_be_bytes());
    profile[16..20].copy_from_slice(b"RGB ");
    profile[36..40].copy_from_slice(b"acsp");
    let raster = || DecodedRasterImage {
      image: DynamicImage::ImageRgb8(source.clone()),
      icc_profile: Some(profile.clone()),
      jpeg_has_real_physical_resolution: false,
    };

    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let office = RasterExportOptions::new(&options, 72.0, 72.0)
      .for_raster_format(RasterImageFormat::Jpeg, RasterOwner::Source);
    let reduced = export_decoded_image(
      raster(),
      RasterImageFormat::Jpeg,
      office,
      RasterOwner::Source,
    )
    .unwrap();
    assert_eq!(reduced.size(), (199, 199));
    let DirectRasterEncoding::Dct { icc_profile, .. } = &reduced.direct().encoding else {
      panic!("expected DCT raster, got {:?}", reduced.direct().encoding);
    };
    assert!(icc_profile.is_none());

    let requested = RasterExportOptions {
      use_lossless_compression: false,
      jpeg_quality: Some(75),
      max_size_px: None,
      downsample_trigger_px: None,
      print_picture_downsample_trigger_px: None,
      stroked_border_size: None,
      word_screen_samples: None,
      texture_samples: None,
      exact_downsample_trigger: false,
      use_gdiplus_jpeg_resampler: false,
      allow_interpolation: true,
      blip_compression_state: BlipCompressionState::NotApplicable,
      profile: RasterExportProfile::Requested,
    };
    let preserved = export_decoded_image(
      raster(),
      RasterImageFormat::Jpeg,
      requested,
      RasterOwner::Source,
    )
    .unwrap();
    let DirectRasterEncoding::Dct { icc_profile, .. } = &preserved.direct().encoding else {
      panic!("expected DCT raster, got {:?}", preserved.direct().encoding);
    };
    assert_eq!(icc_profile.as_deref(), Some(profile.as_slice()));
  }

  #[test]
  fn word_static_3d_black_matte_round_trip_preserves_alpha_contract() {
    let source = image::RgbaImage::from_raw(2, 1, vec![146, 208, 80, 92, 255, 127, 64, 0]).unwrap();

    let premultiplied = apply_black_matte(&source);
    assert_eq!(premultiplied.get_pixel(0, 0).0, [53, 75, 29, 92]);
    assert_eq!(premultiplied.get_pixel(1, 0).0, [0, 0, 0, 0]);

    let restored = remove_black_matte(
      image::RgbImage::from_fn(2, 1, |x, _| {
        let pixel = premultiplied.get_pixel(x, 0);
        image::Rgb([pixel[0], pixel[1], pixel[2]])
      }),
      &source,
    );
    assert_eq!(restored.get_pixel(0, 0).0, [147, 208, 80]);
    assert_eq!(restored.get_pixel(1, 0).0, [0, 0, 0]);
  }

  #[test]
  fn premultiplied_bilinear_sampling_clamps_each_source_neighbor() {
    let source = image::RgbaImage::from_raw(
      2,
      2,
      vec![
        255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 64, 255, 255, 255, 0,
      ],
    )
    .unwrap();
    // Interior interpolation stays premultiplied; transparent white contributes
    // no RGB. Clamping outside an edge must not pull in the next interior row.
    assert_eq!(
      bilinear_premultiplied_rgba_sample(&source, 0.5, 0.5),
      [63.75, 32.0, 16.0, 111.75]
    );
    let coordinates: [f64; 10] = [-2.75, -1.25, -0.75, -0.25, 0.0, 0.25, 0.75, 1.0, 1.25, 2.75];
    for x in coordinates {
      for y in coordinates {
        assert_eq!(
          bilinear_premultiplied_rgba_sample(&source, x, y),
          bilinear_premultiplied_rgba_sample(&source, x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)),
          "source sample ({x}, {y})"
        );
      }
    }
  }

  #[test]
  fn word_static_3d_legacy_screen_size_is_retained_without_a_final_grid() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let ordinary = RasterExportOptions::new(&options, 212.28, 133.68);
    assert_eq!(ordinary.max_size_px.unwrap().pixels(), (282.0, 178.0));

    let static_3d = ordinary.for_owner(RasterOwner::WordStatic3d, 212.28, 133.68);
    assert_eq!(static_3d.max_size_px.unwrap().pixels(), (285.0, 180.0));
    assert_eq!(static_3d.downsample_size((589, 371)), Some((285, 180)));
  }

  #[test]
  fn word_static_3d_final_grid_owns_allocation_and_effect_composition() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let mut export_options =
      RasterExportOptions::new(&options, 3.0, 3.0).for_owner(RasterOwner::WordStatic3d, 3.0, 3.0);
    export_options.use_lossless_compression = true;
    // The compatibility estimate is 5x5, intentionally not the 3x2 grid.
    assert_eq!(export_options.max_size_px.unwrap().pixels(), (5.0, 5.0));
    let final_grid = image::RgbaImage::from_fn(3, 2, |x, y| {
      if x == 0 && y == 0 {
        Rgba([0, 0, 0, 0])
      } else {
        Rgba([20 + x as u8, 40 + y as u8, 60, 255])
      }
    });
    for source_size in [(12, 10), (3, 2), (1, 1)] {
      for with_effects in [false, true] {
        let source =
          image::RgbaImage::from_pixel(source_size.0, source_size.1, Rgba([255, 0, 0, 255]));
        let effect = Rgba([200, 100, 50, 128]);
        let layers = WordStatic3dLayers {
          physical: source.clone(),
          effects: with_effects
            .then(|| image::RgbaImage::from_pixel(source_size.0, source_size.1, effect)),
          physical_mapping: WordStatic3dPhysicalMapping::default(),
          final_grid: Some(final_grid.clone()),
          backdrop_grid: None,
        };
        // A contradictory explicit target is invalid, never permission to
        // discard final geometry and silently resolve the red source instead.
        assert!(resolve_wordprocessing_static_3d_screen_image(&layers, (5, 5)).is_none());
        let mut expected = final_grid.clone();
        if with_effects {
          expected.put_pixel(0, 0, effect);
        }
        assert_eq!(
          resolve_wordprocessing_static_3d_screen_image(&layers, (3, 2))
            .unwrap()
            .image,
          expected,
        );
        let actual = export_wordprocessing_static_3d_image(
          DecodedRasterImage {
            image: DynamicImage::ImageRgba8(source),
            icc_profile: None,
            jpeg_has_real_physical_resolution: false,
          },
          export_options,
          Some(layers),
        )
        .unwrap();
        // At A8=128 the Word screen writer reads PARGB [100,50,25]
        // back as [199,99,49] before truncating the PDF black matte.
        if with_effects {
          expected.put_pixel(0, 0, Rgba([99, 49, 24, 128]));
        }
        let expected =
          PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(expected), None);
        assert_sampled_image(&actual, &expected, false);
      }
    }
  }

  #[test]
  fn word_static_3d_backdrop_grid_bypasses_legacy_resampling() {
    let backdrop = image::RgbaImage::from_raw(
      3,
      2,
      vec![
        200, 10, 30, 255, 0, 180, 80, 128, 30, 60, 90, 64, 0, 0, 0, 0, 90, 180, 0, 200, 60, 40, 20,
        255,
      ],
    )
    .unwrap();
    let mut layers = WordStatic3dLayers {
      physical: image::RgbaImage::from_pixel(12, 10, Rgba([255, 0, 0, 255])),
      effects: Some(image::RgbaImage::from_pixel(12, 10, Rgba([0, 0, 255, 255]))),
      physical_mapping: WordStatic3dPhysicalMapping::default(),
      final_grid: Some(image::RgbaImage::new(3, 2)),
      backdrop_grid: Some(backdrop.clone()),
    };
    assert_eq!(
      resolve_wordprocessing_static_3d_screen_image(&layers, (3, 2))
        .unwrap()
        .image,
      backdrop
    );
    assert!(resolve_wordprocessing_static_3d_screen_image(&layers, (3, 3)).is_none());
    layers.backdrop_grid = Some(image::RgbaImage::new(2, 3));
    assert!(resolve_wordprocessing_static_3d_screen_image(&layers, (3, 2)).is_none());
    layers.final_grid = None;
    let independent = resolve_wordprocessing_static_3d_screen_image(&layers, (2, 3)).unwrap();
    assert!(
      independent
        .image
        .pixels()
        .all(|pixel| pixel.0 == [255, 0, 0, 255])
    );
    layers.backdrop_grid = None;
    assert!(resolve_wordprocessing_static_3d_screen_image(&layers, (3, 2)).is_some());
  }

  #[test]
  fn word_static_3d_backdrop_grid_owns_allocation_without_a_physical_final_grid() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let mut export_options =
      RasterExportOptions::new(&options, 3.0, 3.0).for_owner(RasterOwner::WordStatic3d, 3.0, 3.0);
    export_options.use_lossless_compression = true;
    assert_eq!(export_options.max_size_px.unwrap().pixels(), (5.0, 5.0));
    let physical = image::RgbaImage::new(12, 10);
    let backdrop = image::RgbaImage::from_fn(3, 2, |x, y| {
      Rgba([40 + x as u8 * 60, 30 + y as u8 * 80, 20, 128])
    });
    // Each even channel at half alpha loses one unit when Word
    // reassociates the completed scene for the PDF color stream.
    let expected = image::RgbaImage::from_fn(3, 2, |x, y| {
      Rgba([19 + x as u8 * 30, 14 + y as u8 * 40, 9, 128])
    });
    let actual = export_wordprocessing_static_3d_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(physical.clone()),
        icc_profile: None,
        jpeg_has_real_physical_resolution: false,
      },
      export_options,
      Some(WordStatic3dLayers {
        physical,
        effects: Some(image::RgbaImage::from_pixel(12, 10, Rgba([0, 255, 0, 255]))),
        physical_mapping: WordStatic3dPhysicalMapping::default(),
        final_grid: None,
        backdrop_grid: Some(backdrop),
      }),
    )
    .unwrap();
    assert_sampled_image(
      &actual,
      &PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(expected), None),
      false,
    );
  }

  #[test]
  fn word_static_3d_allocation_survives_transport_without_a_final_plane() {
    // Coverage below one half remains visible after ordinary bitmap filtering;
    // it must not be thresholded into a new mesh's binary coverage samples.
    let source = image::RgbaImage::from_pixel(12, 10, Rgba([255, 0, 0, 127]));
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let mut export_options =
      RasterExportOptions::new(&options, 3.0, 3.0).for_owner(RasterOwner::WordStatic3d, 3.0, 3.0);
    export_options.use_lossless_compression = true;
    assert_eq!(export_options.max_size_px.unwrap().pixels(), (5.0, 5.0));

    for size in [(3_u32, 2_u32), (4, 3), (0, 2)] {
      let mut encoded = Vec::new();
      {
        let mut encoder = png::Encoder::new(&mut encoded, 12, 10);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let mut allocation = [0; 8];
        allocation[..4].copy_from_slice(&size.0.to_be_bytes());
        allocation[4..].copy_from_slice(&size.1.to_be_bytes());
        writer
          .write_chunk(
            png::chunk::ChunkType(WORD_STATIC_3D_OUTPUT_SIZE_CHUNK),
            &allocation,
          )
          .unwrap();
        writer.write_image_data(source.as_raw()).unwrap();
      }
      let allocation = decode_wordprocessing_static_3d_output_size(&encoded);
      if size.0 == 0 {
        assert!(allocation.is_none());
        continue;
      }
      assert_eq!(allocation, Some(size));
      assert!(decode_wordprocessing_static_3d_layers(&encoded).is_none());
      let actual = decode_image(
        &encoded,
        Some(WORD_STATIC_3D_BITMAP_CONTENT_TYPE),
        export_options,
        None,
      )
      .unwrap();
      let expected = image::RgbaImage::from_pixel(size.0, size.1, Rgba([127, 0, 0, 127]));
      assert_sampled_image(
        &actual,
        &PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(expected), None),
        false,
      );
    }
  }

  #[test]
  fn word_static_3d_backdrop_transport_validates_both_final_planes() {
    let plane = |width, height, color| {
      let image = image::RgbaImage::from_pixel(width, height, Rgba(color));
      let mut bytes = Vec::new();
      PngEncoder::new(&mut bytes)
        .write_image(image.as_raw(), width, height, ColorType::Rgba8.into())
        .unwrap();
      bytes
    };
    let physical = plane(12, 10, [255, 0, 0, 255]);
    let solid = plane(3, 2, [0; 4]);
    let backdrop = plane(3, 2, [30, 80, 120, 160]);
    let wrong = plane(2, 3, [0; 4]);
    for (solid_chunk, backdrop_chunk, valid) in [
      (Some(solid.as_slice()), Some(backdrop.as_slice()), true),
      (Some(solid.as_slice()), None, true),
      (None, None, true),
      (None, Some(backdrop.as_slice()), true),
      (Some(wrong.as_slice()), Some(backdrop.as_slice()), false),
      (Some(solid.as_slice()), Some(&b"invalid png"[..]), false),
    ] {
      let mut bytes = Vec::new();
      {
        let mut encoder = png::Encoder::new(&mut bytes, 12, 10);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer
          .write_chunk(
            png::chunk::ChunkType(WORD_STATIC_3D_PHYSICAL_RGBA_CHUNK),
            &physical,
          )
          .unwrap();
        if let Some(chunk) = solid_chunk {
          writer
            .write_chunk(
              png::chunk::ChunkType(WORD_STATIC_3D_FINAL_GRID_RGBA_CHUNK),
              chunk,
            )
            .unwrap();
        }
        if let Some(chunk) = backdrop_chunk {
          writer
            .write_chunk(
              png::chunk::ChunkType(WORD_STATIC_3D_BACKDROP_GRID_RGBA_CHUNK),
              chunk,
            )
            .unwrap();
        }
        writer.write_image_data(&vec![0; 12 * 10 * 4]).unwrap();
      }
      let decoded = decode_wordprocessing_static_3d_layers(&bytes);
      assert_eq!(decoded.is_some(), valid);
      if valid && backdrop_chunk.is_some() {
        let result =
          resolve_wordprocessing_static_3d_screen_image(&decoded.unwrap(), (3, 2)).unwrap();
        let expected = if solid_chunk.is_some() {
          [30, 80, 120, 160]
        } else {
          [255, 0, 0, 255]
        };
        assert!(result.image.pixels().all(|p| p.0 == expected));
      }
    }
  }

  #[test]
  fn word_static_3d_screen_final_grid_does_not_override_other_export_profiles() {
    let source = image::RgbaImage::from_pixel(3, 2, Rgba([255, 0, 0, 255]));
    for office_print in [false, true] {
      let mut options = PdfOptions::default();
      if office_print {
        options.images.optimization_policy =
          PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
      }
      let mut export_options = RasterExportOptions::new(&options, 72.0, 72.0).for_owner(
        RasterOwner::WordStatic3d,
        72.0,
        72.0,
      );
      export_options.use_lossless_compression = true;
      assert!(!export_options.profile.is_office_screen());
      assert!(
        export_options
          .downsample_size(source.dimensions())
          .is_none()
      );
      let actual = export_wordprocessing_static_3d_image(
        DecodedRasterImage {
          image: DynamicImage::ImageRgba8(source.clone()),
          icc_profile: None,
          jpeg_has_real_physical_resolution: false,
        },
        export_options,
        Some(WordStatic3dLayers {
          physical: source.clone(),
          effects: None,
          physical_mapping: WordStatic3dPhysicalMapping::default(),
          final_grid: Some(image::RgbaImage::from_pixel(1, 1, Rgba([0, 255, 0, 255]))),
          backdrop_grid: Some(image::RgbaImage::from_pixel(1, 1, Rgba([0, 0, 255, 255]))),
        }),
      )
      .unwrap();
      let expected =
        PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(source.clone()), None);
      assert_sampled_image(&actual, &expected, false);
    }
  }

  #[test]
  fn word_static_3d_screen_downsampling_owns_frame_axes_independently() {
    let source = image::RgbaImage::from_pixel(594, 380, Rgba([146, 208, 80, 192]));
    let export_options = RasterExportOptions {
      use_lossless_compression: true,
      jpeg_quality: None,
      max_size_px: RasterPixelLimits::from_pixels(285.0, 182.0),
      downsample_trigger_px: RasterPixelLimits::from_pixels(445.5, 285.0),
      print_picture_downsample_trigger_px: None,
      stroked_border_size: None,
      word_screen_samples: None,
      texture_samples: None,
      exact_downsample_trigger: false,
      use_gdiplus_jpeg_resampler: false,
      allow_interpolation: true,
      blip_compression_state: BlipCompressionState::NotApplicable,
      profile: RasterExportProfile::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Docx,
        optimize_for: PdfOptimizeFor::Screen,
      },
    };

    let actual = export_wordprocessing_static_3d_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(source),
        icc_profile: None,
        jpeg_has_real_physical_resolution: false,
      },
      export_options,
      None,
    )
    .unwrap();

    assert_eq!((actual.direct().width, actual.direct().height), (285, 182));
  }

  #[test]
  fn black_matte_cpu_emulation_preserves_every_associated_sample() {
    for alpha in 0_u16..=255 {
      for straight in 0_u16..=255 {
        let matted = ((straight * alpha + 127) / 255) as u8;
        let restored = remove_black_matte_component(matted, alpha as u8);
        let rematted = ((u16::from(restored) * alpha + 127) / 255) as u8;

        assert_eq!(rematted, matted, "alpha={alpha}, straight={straight}");
      }
    }
  }

  #[test]
  fn word_static_3d_keeps_a_compressible_surface_lossless_and_uninterpolated() {
    let mut source = image::RgbaImage::from_pixel(55, 34, Rgba([238, 238, 238, 255]));
    source.put_pixel(0, 0, Rgba([238, 238, 238, 0]));
    let export_options = RasterExportOptions {
      use_lossless_compression: false,
      jpeg_quality: Some(75),
      max_size_px: None,
      downsample_trigger_px: None,
      print_picture_downsample_trigger_px: None,
      stroked_border_size: None,
      word_screen_samples: None,
      texture_samples: None,
      exact_downsample_trigger: false,
      use_gdiplus_jpeg_resampler: false,
      allow_interpolation: true,
      blip_compression_state: BlipCompressionState::NotApplicable,
      profile: RasterExportProfile::Requested,
    };

    let actual = export_wordprocessing_static_3d_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(source.clone()),
        icc_profile: None,
        jpeg_has_real_physical_resolution: false,
      },
      export_options,
      None,
    )
    .unwrap();
    let expected = PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(source), None);
    assert_sampled_image(&actual, &expected, false);
  }

  #[test]
  fn word_soft_edge_preserves_final_grid_and_independent_mask() {
    let source = image::RgbaImage::from_fn(160, 120, |x, y| {
      let mixed = (x + y * 160)
        .wrapping_mul(1_664_525)
        .wrapping_add(1_013_904_223);
      Rgba([
        mixed as u8,
        (mixed >> 8) as u8,
        (mixed >> 16) as u8,
        (x + y) as u8,
      ])
    });
    let mut png = Vec::new();
    DynamicImage::ImageRgba8(source.clone())
      .write_to(&mut Cursor::new(&mut png), RasterImageFormat::Png)
      .unwrap();
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    // A small PDF rectangle would resample an ordinary source. This is
    // already the final generated effect grid; only its color codec changes.
    let actual = decode_image(
      &png,
      Some(WORD_SHAPE_SOFT_EDGE_BITMAP_CONTENT_TYPE),
      RasterExportOptions::new(&options, 10.0, 10.0),
      None,
    )
    .unwrap();
    let direct = actual.direct();
    assert_eq!((direct.width, direct.height), source.dimensions());
    assert!(matches!(direct.encoding, DirectRasterEncoding::Dct { .. }));
    let alpha = source.pixels().map(|pixel| pixel.0[3]).collect::<Vec<_>>();
    assert_eq!(direct.alpha(), Some(alpha.as_slice()));
    assert_eq!(direct.matte, Some([0.0, 0.0, 0.0]));
    assert!(!direct.interpolate);
    assert!(!direct.soft_mask_interpolate);
  }

  #[test]
  fn word_static_3d_small_complex_surface_codec_belongs_to_its_export_profile() {
    let source = image::RgbaImage::from_fn(160, 120, |x, y| {
      let linear = x + y * 160;
      let mixed = linear.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
      Rgba([
        mixed as u8,
        (mixed >> 8) as u8,
        (mixed >> 16) as u8,
        if linear == 0 { 0 } else { 255 },
      ])
    });
    let premultiplied = apply_black_matte(&source);
    let metrics = office_rgb_histogram_metrics(&premultiplied);
    assert!(metrics.sample_count * 3 <= OFFICE_SMALL_RASTER_UNCOMPRESSED_RGB_BYTES);
    assert!(!office_top_256_palette_gate_from_metrics(metrics));
    assert!(!office_per_channel_top_10_gate_from_metrics(metrics));
    let jpeg = encode_office_h2v2_jpeg(&premultiplied, 75).unwrap();
    assert!(jpeg.len() < deflated_rgb_size(&premultiplied));

    // Native paired exports: small complex Screen surfaces use the JPEG
    // trial while Print retains its separate small-raster shortcut.
    for optimize_for in [PdfOptimizeFor::Print, PdfOptimizeFor::Screen] {
      let actual = export_wordprocessing_static_3d_image(
        DecodedRasterImage {
          image: DynamicImage::ImageRgba8(source.clone()),
          icc_profile: None,
          jpeg_has_real_physical_resolution: false,
        },
        RasterExportOptions {
          use_lossless_compression: false,
          jpeg_quality: Some(75),
          max_size_px: None,
          downsample_trigger_px: None,
          print_picture_downsample_trigger_px: None,
          stroked_border_size: None,
          word_screen_samples: None,
          texture_samples: None,
          exact_downsample_trigger: false,
          use_gdiplus_jpeg_resampler: false,
          allow_interpolation: true,
          blip_compression_state: BlipCompressionState::NotApplicable,
          profile: RasterExportProfile::MicrosoftOfficeFixedOutput {
            document_kind: PdfDocumentKind::Docx,
            optimize_for,
          },
        },
        None,
      )
      .unwrap();
      if optimize_for == PdfOptimizeFor::Screen {
        assert_dct_image(&actual, &jpeg, true);
      } else {
        let expected = PdfRasterImage::from_dynamic_with_icc(
          DynamicImage::ImageRgba8(premultiplied.clone()),
          None,
        );
        assert_sampled_image(&actual, &expected, false);
      }
    }
  }

  #[test]
  fn word_static_3d_applies_the_large_surface_channel_histogram_gate() {
    let source = image::RgbaImage::from_fn(234, 118, |x, y| {
      let linear = x + y * 234;
      let mixed = linear.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
      let common = linear % 4 != 0;
      let channel = |value: u8| {
        if common { value % 10 * 25 } else { value }
      };
      Rgba([
        channel(mixed as u8),
        channel((mixed >> 8) as u8),
        channel((mixed >> 16) as u8),
        if linear == 0 { 0 } else { 255 },
      ])
    });
    let premultiplied = apply_black_matte(&source);
    let metrics = office_rgb_histogram_metrics(&premultiplied);
    assert!(metrics.sample_count * 3 > OFFICE_SMALL_RASTER_UNCOMPRESSED_RGB_BYTES);
    assert!(!office_top_256_palette_gate_from_metrics(metrics));
    assert!(office_per_channel_top_10_gate_from_metrics(metrics));
    let jpeg = encode_office_h2v2_jpeg(&premultiplied, 75).unwrap();
    assert!(jpeg.len() < deflated_rgb_size(&premultiplied));

    let actual = export_wordprocessing_static_3d_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(source),
        icc_profile: None,
        jpeg_has_real_physical_resolution: false,
      },
      RasterExportOptions {
        use_lossless_compression: false,
        jpeg_quality: Some(75),
        max_size_px: None,
        downsample_trigger_px: None,
        print_picture_downsample_trigger_px: None,
        stroked_border_size: None,
        word_screen_samples: None,
        texture_samples: None,
        exact_downsample_trigger: false,
        use_gdiplus_jpeg_resampler: false,
        allow_interpolation: true,
        blip_compression_state: BlipCompressionState::NotApplicable,
        profile: RasterExportProfile::MicrosoftOfficeFixedOutput {
          document_kind: PdfDocumentKind::Docx,
          optimize_for: PdfOptimizeFor::Print,
        },
      },
      None,
    )
    .unwrap();
    let expected =
      PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(premultiplied), None);
    assert_sampled_image(&actual, &expected, false);
  }

  #[test]
  fn powerpoint_print_counts_transparent_black_only_in_the_scene_palette() {
    let image = image::RgbaImage::from_fn(256, 256, |x, y| {
      if y >= 8 {
        return Rgba([0; 4]);
      }
      Rgba([x as u8, (x + y) as u8, (x ^ y) as u8, 255])
    });
    assert!(office_static_3d_prefers_lossless(&image, true));
    assert!(!office_static_3d_prefers_lossless(&image, false));
    let visible = image
      .pixels()
      .filter(|p| p[3] > 0)
      .map(|p| [p[0], p[1], p[2]]);
    let metrics = office_rgb_histogram_with_canvas(visible, Some(256 * 256));
    let full = office_rgb_histogram_metrics(&image);
    assert_eq!(metrics.top_256_color_samples, full.top_256_color_samples);
    assert!(!office_per_channel_top_10_gate_from_metrics(metrics));
  }

  #[test]
  fn word_static_3d_color_classifier_excludes_fully_transparent_padding() {
    let source = image::RgbaImage::from_fn(227, 262, |x, y| {
      if x < 140 {
        return Rgba([193, 71, 29, 0]);
      }
      let linear = (x - 140) + y * 87;
      let mixed = linear.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
      Rgba([mixed as u8, (mixed >> 8) as u8, (mixed >> 16) as u8, 255])
    });
    let premultiplied = apply_black_matte(&source);
    let complete_metrics = office_rgb_histogram_metrics(&premultiplied);
    let visible_metrics = office_rgb_histogram_metrics_from_pixels(
      premultiplied
        .pixels()
        .filter(|pixel| pixel[3] != 0)
        .map(|pixel| [pixel[0], pixel[1], pixel[2]]),
    );

    assert!(complete_metrics.sample_count * 3 > OFFICE_SMALL_RASTER_UNCOMPRESSED_RGB_BYTES);
    assert!(office_per_channel_top_10_gate_from_metrics(
      complete_metrics
    ));
    assert!(!office_per_channel_top_10_gate_from_metrics(
      visible_metrics
    ));
    assert!(!office_static_3d_prefers_lossless(&premultiplied, false));

    let export_options = RasterExportOptions {
      use_lossless_compression: false,
      jpeg_quality: Some(75),
      max_size_px: None,
      downsample_trigger_px: None,
      print_picture_downsample_trigger_px: None,
      stroked_border_size: None,
      word_screen_samples: None,
      texture_samples: None,
      exact_downsample_trigger: false,
      use_gdiplus_jpeg_resampler: false,
      allow_interpolation: true,
      blip_compression_state: BlipCompressionState::NotApplicable,
      profile: RasterExportProfile::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Docx,
        optimize_for: PdfOptimizeFor::Print,
      },
    };
    let actual = export_wordprocessing_static_3d_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(source.clone()),
        icc_profile: None,
        jpeg_has_real_physical_resolution: false,
      },
      export_options,
      None,
    )
    .unwrap();
    let jpeg = encode_office_h2v2_jpeg(&premultiplied, 75).unwrap();
    assert!(jpeg.len() < deflated_rgb_size(&premultiplied));
    assert_dct_image(&actual, &jpeg, true);
    assert_eq!(
      actual.direct().alpha(),
      Some(
        source
          .pixels()
          .map(|pixel| pixel[3])
          .collect::<Vec<_>>()
          .as_slice()
      )
    );
    assert!(!actual.direct().soft_mask_interpolate);
    assert_eq!(actual.direct().matte, Some([0.0, 0.0, 0.0]));
  }

  #[test]
  fn word_static_3d_applies_the_office_palette_gate_before_stream_size() {
    let source = image::RgbaImage::from_fn(431, 121, |x, y| {
      let linear = x + y * 431;
      let mixed = linear.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
      let index = (mixed ^ (mixed >> 16)) as u8;
      Rgba([index, index.wrapping_mul(73), index.wrapping_mul(151), 255])
    });
    let metrics = office_rgb_histogram_metrics(&source);
    assert_eq!(metrics.top_256_color_samples, metrics.sample_count);
    let jpeg = encode_office_h2v2_jpeg(&source, 75).unwrap();
    assert!(jpeg.len() < deflated_rgb_size(&source));
    let export_options = RasterExportOptions {
      use_lossless_compression: false,
      jpeg_quality: Some(75),
      max_size_px: None,
      downsample_trigger_px: None,
      print_picture_downsample_trigger_px: None,
      stroked_border_size: None,
      word_screen_samples: None,
      texture_samples: None,
      exact_downsample_trigger: false,
      use_gdiplus_jpeg_resampler: false,
      allow_interpolation: true,
      blip_compression_state: BlipCompressionState::NotApplicable,
      profile: RasterExportProfile::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Docx,
        optimize_for: PdfOptimizeFor::Print,
      },
    };

    let actual = export_wordprocessing_static_3d_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(source.clone()),
        icc_profile: None,
        jpeg_has_real_physical_resolution: false,
      },
      export_options,
      None,
    )
    .unwrap();
    let expected = PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(source), None);
    assert_sampled_image(&actual, &expected, false);
  }

  #[test]
  fn word_static_3d_shadow_does_not_reclassify_complex_material_as_monochrome() {
    let physical = image::RgbaImage::from_fn(360, 240, |x, y| {
      if x >= 160 || y >= 159 {
        return Rgba([0; 4]);
      }
      let value = (x + y * 160)
        .wrapping_mul(1_664_525)
        .wrapping_add(1_013_904_223);
      Rgba([value as u8, (value >> 8) as u8, (value >> 16) as u8, 255])
    });
    assert!(!office_static_3d_prefers_lossless(&physical, false));
    for color in [[0, 0, 0], [255, 0, 0], [255, 255, 255]] {
      let backdrop =
        image::RgbaImage::from_pixel(360, 240, Rgba([color[0], color[1], color[2], 128]));
      let layers = WordStatic3dLayers {
        physical: physical.clone(),
        effects: None,
        physical_mapping: WordStatic3dPhysicalMapping::default(),
        final_grid: Some(physical.clone()),
        backdrop_grid: Some(backdrop),
      };
      let resolved = resolve_wordprocessing_static_3d_screen_image(&layers, (360, 240)).unwrap();
      let premultiplied = apply_black_matte(&resolved.image);
      // The broad one-color shadow passes the completed-surface histogram,
      // while the authored material remains a complex RGB surface.
      assert!(office_static_3d_prefers_lossless(&premultiplied, false));
      let options = RasterExportOptions {
        use_lossless_compression: false,
        jpeg_quality: Some(59),
        max_size_px: None,
        downsample_trigger_px: None,
        print_picture_downsample_trigger_px: None,
        stroked_border_size: None,
        word_screen_samples: None,
        texture_samples: None,
        exact_downsample_trigger: false,
        use_gdiplus_jpeg_resampler: false,
        allow_interpolation: true,
        blip_compression_state: BlipCompressionState::NotApplicable,
        profile: RasterExportProfile::MicrosoftOfficeFixedOutput {
          document_kind: PdfDocumentKind::Docx,
          optimize_for: PdfOptimizeFor::Screen,
        },
      };
      let expected_alpha = resolved.image.pixels().map(|p| p[3]).collect::<Vec<_>>();
      let actual = export_wordprocessing_static_3d_image(
        DecodedRasterImage {
          image: DynamicImage::ImageRgba8(resolved.image),
          icc_profile: None,
          jpeg_has_real_physical_resolution: false,
        },
        options,
        Some(layers),
      )
      .unwrap();
      let jpeg = encode_office_h2v2_jpeg(&premultiplied, 59).unwrap();
      assert!(jpeg.len() < deflated_rgb_size(&premultiplied));
      assert_dct_image(&actual, &jpeg, true);
      assert_eq!(actual.direct().alpha(), Some(expected_alpha.as_slice()));
    }
  }

  #[test]
  fn word_static_3d_uses_interpolated_jpeg_for_a_complex_color_surface() {
    let source = image::RgbaImage::from_fn(160, 159, |x, y| {
      let value = (x + y * 160)
        .wrapping_mul(1_664_525)
        .wrapping_add(1_013_904_223);
      Rgba([
        value as u8,
        (value >> 8) as u8,
        (value >> 16) as u8,
        64 + (value >> 24) as u8 / 2,
      ])
    });
    let premultiplied = apply_black_matte(&source);
    assert!(!office_static_3d_prefers_lossless(&premultiplied, false));
    let export_options = RasterExportOptions {
      use_lossless_compression: false,
      jpeg_quality: Some(75),
      max_size_px: None,
      downsample_trigger_px: None,
      print_picture_downsample_trigger_px: None,
      stroked_border_size: None,
      word_screen_samples: None,
      texture_samples: None,
      exact_downsample_trigger: false,
      use_gdiplus_jpeg_resampler: false,
      allow_interpolation: true,
      blip_compression_state: BlipCompressionState::NotApplicable,
      profile: RasterExportProfile::MicrosoftOfficeFixedOutput {
        document_kind: PdfDocumentKind::Docx,
        optimize_for: PdfOptimizeFor::Print,
      },
    };

    let actual = export_wordprocessing_static_3d_image(
      DecodedRasterImage {
        image: DynamicImage::ImageRgba8(source.clone()),
        icc_profile: None,
        jpeg_has_real_physical_resolution: false,
      },
      export_options,
      None,
    )
    .unwrap();
    let jpeg = encode_office_h2v2_jpeg(&premultiplied, 75).unwrap();
    assert!(jpeg.len() < deflated_rgb_size(&premultiplied));
    assert_dct_image(&actual, &jpeg, true);
    assert_eq!(
      actual.direct().alpha(),
      Some(
        source
          .pixels()
          .map(|pixel| pixel[3])
          .collect::<Vec<_>>()
          .as_slice()
      )
    );
    assert!(!actual.direct().soft_mask_interpolate);
    assert_eq!(actual.direct().matte, Some([0.0, 0.0, 0.0]));
  }

  #[test]
  fn metafile_jpeg_round_trip_preserves_binary_alpha() {
    let source = [
      240, 20, 10, 255, // opaque red
      10, 220, 30, 0, // transparent green
    ];
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(&source, 2, 1, ColorType::Rgba8.into())
      .unwrap();

    let output = recompress_metafile_bitmap_png(&png, 75).unwrap();
    let output = image::load_from_memory_with_format(&output, RasterImageFormat::Png)
      .unwrap()
      .to_rgba8();

    assert_eq!(output.dimensions(), (2, 1));
    assert_eq!(output.get_pixel(0, 0)[3], 255);
    assert_eq!(output.get_pixel(1, 0)[3], 0);
  }

  #[test]
  fn word_print_retained_rgba_ramp_uses_truncated_lossless_color() {
    // A JPEG would be smaller for this 32px ramp. Print classifies straight
    // RGB first, then truncates the association with the independent mask.
    let source = image::RgbaImage::from_fn(32, 32, |x, y| {
      let ramp = |v: u32| (v * 255 / 32) as u8;
      Rgba([ramp(x), ramp(y), 210, ramp(x)])
    });
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 32, 32, ColorType::Rgba8.into())
      .unwrap();
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let export = RasterExportOptions::new(&options, 144.0, 144.0);
    let actual = decode_image(&png, Some("image/png"), export, None).unwrap();
    let expected = DynamicImage::ImageRgba8(black_matte_with_bias(&source, 0));
    assert_sampled_image(
      &actual,
      &PdfRasterImage::from_dynamic_with_icc(expected, None),
      false,
    );
  }

  #[test]
  fn word_source_png_preserves_native_associated_alpha_without_resizing() {
    // Word's native 16x16 PNG control has RGB (160, 80, 40) and four alpha
    // stripes. Its lossless PDF planes contain the values below and black
    // SMask/Matte, even when the picture is enlarged rather than reduced.
    let source = image::RgbaImage::from_fn(16, 16, |x, _| {
      Rgba([160, 80, 40, [0, 64, 128, 255][(x / 4) as usize]])
    });
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 16, 16, ColorType::Rgba8.into())
      .unwrap();
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let actual = decode_image(
      &png,
      Some("image/png"),
      RasterExportOptions::new(&options, 293.25, 45.0),
      None,
    )
    .unwrap();
    let expected = image::RgbaImage::from_fn(16, 16, |x, _| {
      Rgba([
        [0, 40, 80, 160][(x / 4) as usize],
        [0, 20, 40, 80][(x / 4) as usize],
        [0, 10, 20, 40][(x / 4) as usize],
        [0, 64, 128, 255][(x / 4) as usize],
      ])
    });
    assert_sampled_image(
      &actual,
      &PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(expected), None),
      false,
    );
    assert_eq!(actual.direct().matte, Some([0.0; 3]));
    assert!(!actual.direct().soft_mask_interpolate);
  }

  #[test]
  fn word_chart_scene_uses_device_allocation_instead_of_shortened_pdf_bounds() {
    let source = image::RgbaImage::from_pixel(430, 60, Rgba([80, 100, 150, 255]));
    for target in [(207_u32, 29_u32), (430, 60)] {
      let mut encoded = Vec::new();
      {
        let mut encoder = png::Encoder::new(&mut encoded, 430, 60);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(source.as_raw()).unwrap();
        let mut allocation = [0_u8; 8];
        allocation[..4].copy_from_slice(&target.0.to_be_bytes());
        allocation[4..].copy_from_slice(&target.1.to_be_bytes());
        writer
          .write_chunk(png::chunk::ChunkType(*b"oxCg"), &allocation)
          .unwrap();
        writer.finish().unwrap();
      }
      let mut options = PdfOptions::default();
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
      let actual = decode_image(
        &encoded,
        Some("application/vnd.ooxmlsdk.wordprocessing-chart-3d+png"),
        RasterExportOptions::new(&options, 12.0, 12.0),
        None,
      )
      .unwrap();
      assert_eq!(
        actual.size(),
        target,
        "allocation owns both Screen and Print grids"
      );
    }
  }

  #[test]
  fn powerpoint_static_3d_preserves_scene_grid_and_independent_jpeg_alpha() {
    let source = image::RgbaImage::from_fn(300, 300, |x, y| {
      if x >= 60 || y >= 60 {
        return Rgba([19, 83, 117, 0]);
      }
      let v = (x + y * 60)
        .wrapping_mul(1_664_525)
        .wrapping_add(1_013_904_223);
      Rgba([
        v as u8,
        (v >> 8) as u8,
        (v >> 16) as u8,
        128 + (v >> 25) as u8,
      ])
    });
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 300, 300, ColorType::Rgba8.into())
      .unwrap();
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    let export = RasterExportOptions::new(&options, 12.0, 12.0);
    let premultiplied = apply_black_matte(&source);
    assert!(office_fixed_output_prefers_lossless(
      &premultiplied,
      export,
      RasterOwner::Source,
      false
    ));
    assert!(!office_fixed_output_prefers_lossless(
      &premultiplied,
      export,
      RasterOwner::PowerPointStatic3d,
      false
    ));
    let actual = decode_image(
      &png,
      Some(POWERPOINT_STATIC_3D_BITMAP_CONTENT_TYPE),
      export,
      None,
    )
    .unwrap();
    assert_eq!(actual.size(), (300, 300));
    let jpeg = encode_office_h2v2_jpeg(&premultiplied, export.jpeg_quality.unwrap()).unwrap();
    assert_dct_image(&actual, &jpeg, true);
    assert_eq!(
      actual.direct().alpha().unwrap(),
      source.pixels().map(|p| p[3]).collect::<Vec<_>>()
    );
    assert_eq!(actual.direct().matte, Some([0.0; 3]));
    assert!(!actual.direct().soft_mask_interpolate);

    // A flat projected shape remains palette/lossless under the same owner.
    let flat = image::RgbaImage::from_fn(300, 300, |x, y| {
      if x < 60 && y < 60 {
        Rgba([80, 100, 150, 255])
      } else {
        Rgba([0; 4])
      }
    });
    assert!(office_fixed_output_prefers_lossless(
      &flat,
      export,
      RasterOwner::PowerPointStatic3d,
      false
    ));
    let mut flat = flat;
    flat.put_pixel(0, 0, Rgba([80, 100, 150, 128]));
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(flat.as_raw(), 300, 300, ColorType::Rgba8.into())
      .unwrap();
    let actual = decode_image(
      &png,
      Some(POWERPOINT_STATIC_3D_BITMAP_CONTENT_TYPE),
      export,
      None,
    )
    .unwrap();
    let expected = PdfRasterImage::from_dynamic_with_icc(
      DynamicImage::ImageRgba8(apply_black_matte(&flat)),
      None,
    );
    assert_sampled_image(&actual, &expected, false);
    assert_eq!(actual.direct().matte, Some([0.0; 3]));
    assert!(!actual.direct().soft_mask_interpolate);
    assert_eq!(
      actual.direct().alpha().unwrap(),
      flat.pixels().map(|p| p[3]).collect::<Vec<_>>()
    );
  }

  #[test]
  fn image_set_reuses_matching_rasters_and_separates_metafile_options() {
    let mut jpeg = Vec::new();
    ImageJpegEncoder::new(&mut jpeg)
      .encode(&[255, 0, 0], 1, 1, image::ExtendedColorType::Rgb8)
      .unwrap();
    let options = PdfOptions::default();
    let first = MetafileRasterOptions {
      replay: emf_wmf::RenderOptions {
        max_pixels: Some(1_000_000),
        ..emf_wmf::RenderOptions::default()
      },
      excel_vml_control: false,
      crop: None,
    };
    let second = MetafileRasterOptions {
      replay: emf_wmf::RenderOptions {
        max_pixels: Some(2_000_000),
        ..first.replay
      },
      ..first
    };
    let mut images = ImageSet::default();

    let stream = images.retain_metafile_stream(&jpeg);
    let mut extracted = jpeg.clone();
    let repeated = images.retain_metafile_stream(&extracted);
    extracted[0] ^= 1;
    let different = images.retain_metafile_stream(&extracted);
    assert!(Arc::ptr_eq(&stream, &repeated));
    assert!(!Arc::ptr_eq(&stream, &different));

    images
      .raster_direct(
        &stream,
        Some("image/jpeg"),
        &options,
        Some(first),
        (72.0, 72.0),
        BlipCompressionState::Unspecified,
      )
      .unwrap();
    images
      .raster_direct(
        &repeated,
        Some("image/jpeg"),
        &options,
        Some(first),
        (72.0, 72.0),
        BlipCompressionState::Unspecified,
      )
      .unwrap();
    assert_eq!(images.rasters.values().map(Vec::len).sum::<usize>(), 1);

    images
      .raster_direct(
        &repeated,
        Some("image/jpeg"),
        &options,
        Some(second),
        (72.0, 72.0),
        BlipCompressionState::Unspecified,
      )
      .unwrap();
    assert_eq!(images.rasters.values().map(Vec::len).sum::<usize>(), 2);

    images
      .raster_direct(
        &repeated,
        Some("image/jpeg"),
        &options,
        Some(MetafileRasterOptions {
          excel_vml_control: true,
          ..first
        }),
        (72.0, 72.0),
        BlipCompressionState::Unspecified,
      )
      .unwrap();
    assert_eq!(images.rasters.values().map(Vec::len).sum::<usize>(), 3);
  }

  #[test]
  fn excel_print_png_shares_reductions_by_sample_extent_in_either_page_order() {
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx);
    let display = |w, h| {
      RasterExportOptions::new(&options, w, h).for_source_format(
        RasterOwner::Source,
        Some(RasterImageFormat::Png),
        w,
        h,
      )
    };
    let original = display(229.66, 89.712);
    let wide = display(144.47, 55.92);
    let tall = display(144.32, 56.514);
    let large = display(144.68, 56.508);
    for order in [[original, wide, tall], [tall, wide, original]] {
      let mut plan = ExcelPrintPngPlan {
        source: (711, 292),
        ..Default::default()
      };
      for policy in order {
        plan.observe(policy);
      }
      assert_eq!(plan.target(plan.resolve(original)), None);
      assert_eq!(plan.target(plan.resolve(wide)), Some((401, 155)));
      assert_eq!(plan.target(plan.resolve(tall)), Some((400, 156)));
      plan.observe(large);
      assert_eq!(plan.target(plan.resolve(wide)), Some((401, 156)));
      assert_eq!(plan.resolve(wide), plan.resolve(tall));
    }
  }

  #[test]
  fn excel_print_png_reuses_source_resolution_on_selected_pages() {
    let source = image::RgbImage::from_fn(41, 39, |x, y| {
      image::Rgb([x.wrapping_mul(17) as u8, y.wrapping_mul(29) as u8, 127])
    });
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 41, 39, ColorType::Rgb8.into())
      .unwrap();
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx);
    // Native page-range controls: P4 and P5 share the full 41x39 source;
    // exporting only P5 yields 41x24, even if P4 exists in the workbook.
    // Repeating a full export on the same workbook shares 41x39 on every
    // occurrence. The prepass chooses that warmed-cache realization.
    let smaller = (10.832, 8.8344);
    let larger = (10.832, 11.299);
    for (include_larger, expected) in [(false, (41, 24)), (true, (41, 39))] {
      let mut images = ImageSet::default();
      images.observe_excel_picture_display(
        &png,
        Some("image/png"),
        &options,
        smaller,
        BlipCompressionState::Unspecified,
      );
      if include_larger {
        images.observe_excel_picture_display(
          &png,
          Some("image/png"),
          &options,
          larger,
          BlipCompressionState::Unspecified,
        );
      }
      let image = images
        .raster_direct(
          &png,
          Some("image/png"),
          &options,
          None,
          smaller,
          BlipCompressionState::Unspecified,
        )
        .unwrap();
      assert_eq!(image.size(), expected, "larger selected: {include_larger}");
    }
  }

  #[test]
  fn image_set_separates_resolution_requests() {
    let mut jpeg = Vec::new();
    ImageJpegEncoder::new(&mut jpeg)
      .encode(
        &vec![127; 60 * 60 * 3],
        60,
        60,
        image::ExtendedColorType::Rgb8,
      )
      .unwrap();
    let mut options = PdfOptions::default();
    options.images.reduce_resolution = true;
    options.images.max_resolution_dpi = Some(72);
    let mut images = ImageSet::default();

    let full = images
      .raster_direct(
        &jpeg,
        Some("image/jpeg"),
        &options,
        None,
        (60.0, 60.0),
        BlipCompressionState::Unspecified,
      )
      .unwrap();
    let reduced = images
      .raster_direct(
        &jpeg,
        Some("image/jpeg"),
        &options,
        None,
        (30.0, 30.0),
        BlipCompressionState::Unspecified,
      )
      .unwrap();

    assert_eq!(full.size(), (60, 60));
    assert_eq!(reduced.size(), (30, 30));
    assert_eq!(images.rasters.values().map(Vec::len).sum::<usize>(), 2);
  }

  #[test]
  fn word_print_jpeg_tests_each_source_axis_at_275_dpi() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Print,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let export = RasterExportOptions::new(&options, 29.4, 29.4)
      .for_raster_format(RasterImageFormat::Jpeg, RasterOwner::Source);
    for (source, expected) in [
      ((110, 110), None),
      ((112, 140), Some((112, 81))),
      ((113, 140), Some((81, 81))),
      ((140, 112), Some((81, 112))),
      ((49, 140), Some((49, 81))),
      ((140, 49), Some((81, 49))),
    ] {
      assert_eq!(
        export.downsample_source_size(source, RasterImageFormat::Jpeg, RasterOwner::Source),
        expected
      );
    }
  }

  #[test]
  fn word_screen_print_state_jpeg_retains_sources_below_the_density_trigger() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    // Native Screen exports of the same print-state JPEG preserve every
    // source sample through 149 DPI and reduce at 150 DPI. Exact 96-DPI
    // extents must not enter the inclusive-device allocation path.
    for dpi in [94.0, 96.0, 97.0, 101.0, 149.0, 150.0] {
      let policy = RasterExportOptions::new(&options, 206.0 * 72.0 / dpi, 54.0 * 72.0 / dpi)
        .for_blip_compression_state(BlipCompressionState::Print)
        .for_raster_format(RasterImageFormat::Jpeg, RasterOwner::Source);
      assert_eq!(
        policy.downsample_size((206, 54)),
        if dpi < 150.0 { None } else { Some((131, 34)) },
        "{dpi} DPI"
      );
    }
  }

  #[test]
  fn word_screen_rgb_uses_both_transformed_page_endpoints() {
    for (origin, extent, samples, expected) in [
      (72.0, 98.25, 208, 130),
      (72.0, 99.0, 208, 132),
      (72.0, 99.75, 208, 132),
      (72.0, 89.25, 208, 119),
      (31.7, 89.25, 208, 118),
      (90.0, 81.0, 141, 141),
    ] {
      assert_eq!(
        word_screen_picture_axis(origin, extent, samples),
        Some(expected)
      );
    }
  }

  #[test]
  fn word_screen_floating_picture_uses_both_corners_of_the_centered_frame() {
    for (origin, pixels, expected) in [
      (72.0, 1024, 156),
      (72.05, 1024, 157),
      (72.4, 1024, 156),
      (157.8, 1024, 157),
      (90.6, 512, 157),
      (90.6, 400, 156),
      (90.6, 245, 245),
      (90.6, 246, 156),
    ] {
      assert_eq!(
        word_screen_floating_axis(origin, 117.75, pixels),
        Some(expected)
      );
    }
  }

  #[test]
  fn word_screen_png_outsets_keep_subtwip_density_after_frame_rounding() {
    let source = image::RgbaImage::new(2, 240);
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 2, 240, ColorType::Rgba8.into())
      .unwrap();
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    for (bottom, rows) in [(-3073., 153), (-3072., 240)] {
      let mut images = ImageSet::default();
      let crop = ImageCrop {
        top: -3555. / 65536.,
        bottom: bottom / 65536.,
        ..Default::default()
      };
      let size = (12., 126.85 / (1. - crop.top - crop.bottom));
      images.observe_word_screen_display(
        &png,
        Some("image/png"),
        &options,
        size,
        crop,
        Some(WordPictureOrigin {
          x_pt: 63.6,
          y_pt: 198.6,
          floating_vml: false,
        }),
      );
      assert_eq!(
        images.word_screen_displays[&image_data_key(&png)][0].samples,
        Some((2, rows))
      );
    }
  }

  #[test]
  fn word_screen_png_references_share_larger_surfaces_in_either_order() {
    let source = image::RgbaImage::from_fn(313, 375, |x, y| Rgba([x as u8, y as u8, 83, 127]));
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 313, 375, ColorType::Rgba8.into())
      .unwrap();
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let small = (7.55, 9.0);
    let large = (38.4, 45.95);
    for order in [[small, large], [large, small]] {
      let mut images = ImageSet::default();
      for size in order {
        images.observe_word_screen_display(
          &png,
          Some("image/png"),
          &options,
          size,
          ImageCrop::default(),
          None,
        );
      }
      let first = images
        .raster_direct(
          &png,
          Some("image/png"),
          &options,
          None,
          small,
          BlipCompressionState::NotApplicable,
        )
        .unwrap();
      let second = images
        .raster_direct(
          &png,
          Some("image/png"),
          &options,
          None,
          large,
          BlipCompressionState::NotApplicable,
        )
        .unwrap();
      assert_eq!(first.size(), (51, 61));
      assert_eq!(first.identity(), second.identity());

      // A crop has a distinct native source rectangle; it cannot cause a
      // full-source occurrence to inherit a different resolution here.
      images.observe_word_screen_display(
        &png,
        Some("image/png"),
        &options,
        large,
        ImageCrop {
          left: 0.1,
          ..Default::default()
        },
        None,
      );
      assert!(
        !images
          .word_screen_displays
          .contains_key(&image_data_key(&png))
      );
    }
    let mut images = ImageSet::default();
    for size in [(72.0, 36.0), (36.0, 72.0)] {
      images.observe_word_screen_display(
        &png,
        Some("image/png"),
        &options,
        size,
        ImageCrop::default(),
        None,
      );
    }
    assert_eq!(images.word_screen_displays[&image_data_key(&png)].len(), 2);
    let mut print = options.clone();
    print.optimize_for = PdfOptimizeFor::Print;
    let mut print_images = ImageSet::default();
    print_images.observe_word_screen_display(
      &png,
      Some("image/png"),
      &print,
      large,
      ImageCrop::default(),
      None,
    );
    assert!(print_images.word_screen_displays.is_empty());
  }

  #[test]
  fn word_screen_omitted_state_reuses_the_largest_print_jpeg_surface() {
    let source = image::RgbImage::from_fn(1024, 768, |x, y| {
      image::Rgb([
        x.wrapping_mul(17) as u8,
        y.wrapping_mul(29) as u8,
        x.wrapping_add(y).wrapping_mul(11) as u8,
      ])
    });
    let mut jpeg = Vec::new();
    ImageJpegEncoder::new(&mut jpeg)
      .write_image(source.as_raw(), 1024, 768, ColorType::Rgb8.into())
      .unwrap();
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..Default::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let mut images = ImageSet::default();

    images.observe_word_jpeg_display(
      &jpeg,
      Some("image/jpeg"),
      &options,
      (2_631_871.0 / 12_700.0, 1_971_798.0 / 12_700.0),
      BlipCompressionState::Print,
    );
    images.observe_word_jpeg_display(
      &jpeg,
      Some("image/jpeg"),
      &options,
      (2_659_310.0 / 12_700.0, 1_992_355.0 / 12_700.0),
      BlipCompressionState::Print,
    );
    assert_eq!(
      images
        .jpeg_source_displays
        .get(&image_data_key(&jpeg))
        .copied(),
      Some((2_659_310.0 / 12_700.0, 1_992_355.0 / 12_700.0))
    );

    let header = images
      .raster_direct(
        &jpeg,
        Some("image/jpeg"),
        &options,
        None,
        (1_458_239.0 / 12_700.0, 1_092_512.0 / 12_700.0),
        BlipCompressionState::Unspecified,
      )
      .unwrap();
    let smaller_body = images
      .raster_direct(
        &jpeg,
        Some("image/jpeg"),
        &options,
        None,
        (2_631_871.0 / 12_700.0, 1_971_798.0 / 12_700.0),
        BlipCompressionState::Print,
      )
      .unwrap();
    let larger_body = images
      .raster_direct(
        &jpeg,
        Some("image/jpeg"),
        &options,
        None,
        (2_659_310.0 / 12_700.0, 1_992_355.0 / 12_700.0),
        BlipCompressionState::Print,
      )
      .unwrap();

    assert_eq!(header.size(), (279, 209));
    assert_eq!(smaller_body.size(), (276, 206));
    assert_eq!(larger_body.size(), (279, 209));
  }

  #[test]
  fn downsampling_uses_office_small_image_and_rounding_tolerances() {
    let limits = |width, height| RasterPixelLimits::from_pixels(width, height).unwrap();
    assert_eq!(downsample_size((50, 200), limits(25.0, 100.0)), None);
    assert_eq!(downsample_size((104, 104), limits(100.0, 100.0)), None);
    assert_eq!(
      downsample_size((105, 210), limits(100.0, 100.0)),
      Some((50, 100))
    );
  }

  #[test]
  fn downsampling_rounds_only_after_aspect_fit() {
    let limits = RasterPixelLimits::from_display_size(103.75, 19.0, 96).unwrap();

    // LibreOffice PDFWriter keeps the physical-size limits fractional while
    // selecting one aspect-preserving scale, then rounds the final bitmap.
    // Rounding the 25.333px height limit first would incorrectly produce
    // 136x25 for content-control-header.docx instead of Word's 138x25.
    assert_eq!(downsample_size((316, 58), limits), Some((138, 25)));
  }

  #[test]
  fn word_screen_cropped_jpeg_keeps_dct_and_tests_each_axis() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let source = RgbaImage::from_pixel(64, 60, Rgba([64, 64, 64, 255]));
    let data = encode_office_h2v2_jpeg(&source, 90).unwrap();
    // A 42 × 45 source window. At 20 pt only its width crosses 150 dpi.
    let crop = ImageCrop {
      left: 0.12,
      right: 0.23,
      top: 0.17,
      bottom: 0.08,
    };
    for (height, expected) in [(30.0, (26, 45)), (9.8, (26, 13))] {
      let result = export_bitmap_source_crop(
        &data,
        RasterImageFormat::Jpeg,
        crop,
        RasterExportOptions::new(&options, 20.0, height),
      )
      .unwrap();
      assert_eq!(result.size(), expected);
      assert!(matches!(
        result.direct().encoding,
        DirectRasterEncoding::Dct { .. }
      ));
    }
  }

  #[test]
  fn word_screen_source_rectangle_crop_retains_low_density_and_reduces_high_density() {
    let mut options = PdfOptions {
      optimize_for: PdfOptimizeFor::Screen,
      ..PdfOptions::default()
    };
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    // Low-density native-count counterexample and the independent cropped
    // JPEG/PNG Office controls, including zero/positive luminance effects.
    for (width, height, display_width, display_height, expected) in [
      (440, 356, 263.25, 213.0, (440, 356)),
      (1511, 627, 494.75, 205.0, (659, 273)),
    ] {
      let source = image::RgbImage::from_pixel(width, height, image::Rgb([120, 140, 160]));
      let mut png = Vec::new();
      PngEncoder::new(&mut png)
        .write_image(source.as_raw(), width, height, ColorType::Rgb8.into())
        .unwrap();
      let cropped = decode_image(
        &png,
        Some(SOURCE_RECTANGLE_CROP_BITMAP_CONTENT_TYPE),
        RasterExportOptions::new(&options, display_width, display_height),
        None,
      )
      .unwrap();
      assert_eq!(cropped.size(), expected);
    }
  }

  #[test]
  fn materialized_source_rectangle_crop_bypasses_second_downsampling() {
    let source = image::RgbImage::from_pixel(440, 356, image::Rgb([120, 140, 160]));
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 440, 356, ColorType::Rgb8.into())
      .unwrap();
    let export_options = RasterExportOptions {
      use_lossless_compression: true,
      jpeg_quality: None,
      max_size_px: RasterPixelLimits::from_display_size(263.25, 213.0, 96),
      downsample_trigger_px: None,
      print_picture_downsample_trigger_px: None,
      stroked_border_size: None,
      word_screen_samples: None,
      texture_samples: None,
      exact_downsample_trigger: false,
      use_gdiplus_jpeg_resampler: false,
      allow_interpolation: true,
      blip_compression_state: BlipCompressionState::NotApplicable,
      profile: RasterExportProfile::Requested,
    };

    let ordinary = decode_image(&png, Some("image/png"), export_options, None).unwrap();
    assert_eq!(ordinary.size(), (351, 284));

    let cropped = decode_image(
      &png,
      Some(SOURCE_RECTANGLE_CROP_BITMAP_CONTENT_TYPE),
      export_options,
      None,
    )
    .unwrap();
    assert_eq!(cropped.size(), (440, 356));
  }

  #[test]
  fn transparent_downsampling_ignores_hidden_rgb_samples() {
    let image_with_blue_transparency =
      image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 0]).unwrap();
    let image_with_green_transparency =
      image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 0]).unwrap();

    let blue = resize_for_pdf(
      DynamicImage::ImageRgba8(image_with_blue_transparency),
      (1, 1),
    );
    let green = resize_for_pdf(
      DynamicImage::ImageRgba8(image_with_green_transparency),
      (1, 1),
    );

    assert_eq!(blue.to_rgba8(), green.to_rgba8());
  }

  #[test]
  fn pdf_soft_masks_zero_only_fully_transparent_hidden_rgb() {
    let source =
      image::RgbaImage::from_raw(3, 1, vec![10, 20, 30, 255, 40, 50, 60, 1, 70, 80, 90, 0])
        .unwrap();
    let expected_rgb = vec![10, 20, 30, 40, 50, 60, 0, 0, 0];
    let expected_alpha = vec![255, 1, 0];

    let dynamic =
      PdfRasterImage::from_dynamic_with_icc(DynamicImage::ImageRgba8(source.clone()), None);
    assert_eq!(dynamic.pixels.rgb, expected_rgb);
    assert_eq!(
      dynamic.pixels.alpha.as_deref(),
      Some(expected_alpha.as_slice())
    );

    let frame = PdfRasterImage::from_png_frame(3, 1, png::ColorType::Rgba, source.as_raw());
    assert_eq!(frame.pixels.rgb, expected_rgb);
    assert_eq!(
      frame.pixels.alpha.as_deref(),
      Some(expected_alpha.as_slice())
    );

    let separate = PdfRasterImage::from_rgb_with_alpha(
      DynamicImage::ImageRgba8(source.clone()).to_rgb8(),
      &source,
      None,
    );
    assert_eq!(separate.pixels.rgb, expected_rgb);
    assert_eq!(
      separate.pixels.alpha.as_deref(),
      Some(expected_alpha.as_slice())
    );
  }

  #[test]
  fn word_table_border_preserves_fully_transparent_hidden_rgb() {
    let source = image::RgbaImage::from_raw(
      3,
      1,
      vec![0, 112, 192, 255, 0, 112, 192, 0, 0, 112, 192, 255],
    )
    .unwrap();
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 3, 1, ColorType::Rgba8.into())
      .unwrap();

    let actual = decode_image(
      &png,
      Some(WORD_TABLE_BORDER_BITMAP_CONTENT_TYPE),
      RasterExportOptions::new(&PdfOptions::default(), 1.2, 0.48),
      None,
    )
    .unwrap();
    let direct = actual.direct();
    assert!(!direct.interpolate);
    let DirectRasterEncoding::Sampled { pixels } = &direct.encoding else {
      panic!(
        "expected sampled table-border raster, got {:?}",
        direct.encoding
      );
    };
    assert_eq!(pixels.rgb, vec![0, 112, 192, 0, 112, 192, 0, 112, 192]);
    assert_eq!(pixels.alpha.as_deref(), Some([255, 0, 255].as_slice()));
    assert_eq!(
      RasterOwner::from_content_type(Some(WORD_TABLE_BORDER_BITMAP_CONTENT_TYPE)),
      RasterOwner::WordTableBorder
    );
  }

  #[test]
  fn word_black_matte_effect_transports_preserve_their_associated_planes() {
    assert_eq!(
      RasterOwner::from_content_type(Some(WORD_GROUP_GLOW_BITMAP_CONTENT_TYPE)),
      RasterOwner::WordGroupGlow
    );
    assert_eq!(
      RasterOwner::from_content_type(Some(WORD_SHAPE_GLOW_BITMAP_CONTENT_TYPE)),
      RasterOwner::WordShapeGlow
    );
    assert_eq!(
      RasterOwner::from_content_type(Some(WORD_SHAPE_SHADOW_BITMAP_CONTENT_TYPE)),
      RasterOwner::WordShapeShadow
    );
    assert_eq!(
      RasterOwner::from_content_type(Some("image/png")),
      RasterOwner::Source
    );

    let rgba = image::RgbaImage::from_raw(2, 1, vec![0, 0, 0, 0, 40, 50, 60, 128]).unwrap();
    let actual = export_wordprocessing_black_matte_effect_image(DecodedRasterImage {
      image: DynamicImage::ImageRgba8(rgba),
      icc_profile: None,
      jpeg_has_real_physical_resolution: false,
    })
    .unwrap();

    let direct = actual.direct();
    let DirectRasterEncoding::Sampled { pixels } = &direct.encoding else {
      panic!("expected sampled effect plane");
    };
    assert_eq!((direct.width, direct.height), (2, 1));
    assert_eq!(pixels.rgb, [0, 0, 0, 40, 50, 60]);
    assert_eq!(direct.alpha(), Some([0, 128].as_slice()));
    assert_eq!(direct.matte, Some([0.0, 0.0, 0.0]));
    assert!(!direct.interpolate);
    assert!(!direct.soft_mask_interpolate);
  }

  #[test]
  fn print_scales_a_masked_dib_on_the_placed_axes_and_keeps_one_bit_coverage() {
    // The 13-pixel radio button in PowerPoint 16.0.20625 keeps a binary
    // mask even where reducing to nine columns leaves color under a clear bit.
    let mut row = [0_u8; 13 * 4];
    row[5 * 4..9 * 4].fill(255);
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(&row, 13, 1, ColorType::Rgba8.into())
      .unwrap();
    for kind in [PdfDocumentKind::Pptx, PdfDocumentKind::Docx] {
      let mut options = PdfOptions {
        optimize_for: PdfOptimizeFor::Print,
        ..Default::default()
      };
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(kind);
      let image = ImageSet::default()
        .raster_direct(
          &png,
          Some(EMF_MASKED_DIB_CONTENT_TYPE),
          &options,
          None,
          (3.3, 1.),
          BlipCompressionState::Unspecified,
        )
        .unwrap();
      assert!(image.binary_soft_mask());
      let direct = image.direct();
      let DirectRasterEncoding::Sampled { pixels } = &direct.encoding else {
        panic!("expected a lossless DIB")
      };
      assert_eq!((direct.width, direct.height), (9, 1));
      assert_eq!(direct.matte, None);
      assert_eq!(direct.alpha().unwrap(), &[0, 0, 0, 0, 255, 255, 0, 0, 0]);
      assert_eq!(&pixels.rgb[9..12], &[85; 3]);
    }
  }

  #[test]
  fn print_recovers_native_emf_alpha_samples_without_rounding_an_ordinary_png() {
    // The first channel is the unassociated representation of 101 at alpha
    // 128. Truncation after PNG decode turns that original 101 into 100.
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(
        &[201, 94, 56, 128, 0, 0, 0, 0].repeat(100 * 120),
        200,
        120,
        ColorType::Rgba8.into(),
      )
      .unwrap();
    for kind in [PdfDocumentKind::Pptx, PdfDocumentKind::Docx] {
      let mut options = PdfOptions {
        optimize_for: PdfOptimizeFor::Print,
        ..Default::default()
      };
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(kind);
      for (source, r, clear) in [
        ("image/png", 100, 0),
        (EMF_ALPHA_BLEND_CONTENT_TYPE, 101, 255),
      ] {
        let image = decode_image(
          &png,
          Some(source),
          RasterExportOptions::new(&options, 300., 180.),
          None,
        )
        .unwrap();
        let direct = image.direct();
        let DirectRasterEncoding::Sampled { pixels } = &direct.encoding else {
          panic!("expected solid, lossless color plane")
        };
        assert!(
          pixels
            .rgb
            .as_chunks::<6>()
            .0
            .iter()
            .all(|v| *v == [r, 47, 28, clear, clear, clear])
        );
        assert!(
          direct
            .alpha()
            .unwrap()
            .as_chunks::<2>()
            .0
            .iter()
            .all(|v| *v == [128, 0])
        );
        assert_eq!(direct.matte, Some([0.; 3]));
      }
    }
  }

  #[test]
  fn office_matted_bitmaps_keep_their_color_and_alpha_planes() {
    let rgba = image::RgbaImage::from_raw(2, 1, vec![200, 100, 50, 128, 255, 255, 255, 0]).unwrap();
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(rgba.as_raw(), 2, 1, ColorType::Rgba8.into())
      .unwrap();
    for (content_type, expected_rgb) in [
      (
        OFFICE_CHART_MARKER_BITMAP_CONTENT_TYPE,
        [100, 50, 25, 0, 0, 0],
      ),
      (EXCEL_OLE_BITMAP_CONTENT_TYPE, [100, 50, 25, 255, 255, 255]),
      (
        EXCEL_CHART_EFFECT_BITMAP_CONTENT_TYPE,
        [200, 100, 50, 255, 255, 255],
      ),
      (
        OFFICE_BLACK_MATTED_PNG_CONTENT_TYPE,
        [200, 100, 50, 255, 255, 255],
      ),
      (
        EXCEL_MATTED_CONTROL_CONTENT_TYPE,
        [200, 100, 50, 255, 255, 255],
      ),
    ] {
      let image = decode_image(
        &png,
        Some(content_type),
        RasterExportOptions::new(&PdfOptions::default(), 1.0, 1.0),
        None,
      )
      .unwrap();
      let direct = image.direct();
      let DirectRasterEncoding::Sampled { pixels } = &direct.encoding else {
        panic!("expected lossless bitmap samples");
      };
      assert_eq!(pixels.rgb, expected_rgb);
      assert_eq!(direct.alpha(), Some([128, 0].as_slice()));
      assert_eq!(direct.matte, Some([0.0, 0.0, 0.0]));
      assert!(!direct.interpolate);
      assert!(!direct.soft_mask_interpolate);
    }
  }

  #[test]
  fn jpeg_exif_orientation_is_applied_by_both_decoded_export_paths() {
    let mut jpeg = Vec::new();
    ImageJpegEncoder::new(&mut jpeg)
      .encode(
        &[255, 0, 0, 0, 0, 255],
        2,
        1,
        image::ExtendedColorType::Rgb8,
      )
      .unwrap();
    let exif = [
      b'E', b'x', b'i', b'f', 0, 0, b'I', b'I', 0x2a, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0, 1, 0, 0,
      0, 6, 0, 0, 0, 0, 0, 0, 0,
    ];
    let mut oriented = Vec::with_capacity(jpeg.len() + exif.len() + 4);
    oriented.extend_from_slice(&jpeg[..2]);
    oriented.extend_from_slice(&[0xff, 0xe1]);
    oriented.extend_from_slice(&u16::try_from(exif.len() + 2).unwrap().to_be_bytes());
    oriented.extend_from_slice(&exif);
    oriented.extend_from_slice(&jpeg[2..]);

    let image = decode_dynamic_image(&oriented, RasterImageFormat::Jpeg).unwrap();
    let word_print_image = decode_gdiplus_jpeg(&oriented).unwrap();

    assert_eq!(image.image.dimensions(), (1, 2));
    assert_eq!(word_print_image.image.dimensions(), (1, 2));
  }

  #[test]
  fn jpeg_jfif_density_requires_a_real_unit_and_nonzero_axes() {
    let mut jpeg = encode_jpeg(&DynamicImage::new_rgb8(16, 16), 75).unwrap();
    let jfif = jpeg
      .windows(5)
      .position(|window| window == b"JFIF\0")
      .expect("JPEG encoder emits an APP0/JFIF header");

    assert_eq!(jpeg_metadata(&jpeg).unwrap().density_unit, 0);
    assert!(!jpeg_metadata(&jpeg).unwrap().has_real_physical_resolution());

    jpeg[jfif + 7] = 1;
    jpeg[jfif + 8..jfif + 10].copy_from_slice(&96_u16.to_be_bytes());
    jpeg[jfif + 10..jfif + 12].copy_from_slice(&96_u16.to_be_bytes());
    assert!(jpeg_metadata(&jpeg).unwrap().has_real_physical_resolution());

    jpeg[jfif + 8..jfif + 10].copy_from_slice(&0_u16.to_be_bytes());
    assert!(!jpeg_metadata(&jpeg).unwrap().has_real_physical_resolution());

    jpeg[jfif + 8..jfif + 10].copy_from_slice(&38_u16.to_be_bytes());
    jpeg[jfif + 7] = 2;
    assert!(jpeg_metadata(&jpeg).unwrap().has_real_physical_resolution());
  }

  #[test]
  fn jpeg_export_uses_office_four_two_zero_sampling() {
    let jpeg = encode_jpeg(&DynamicImage::new_rgb8(16, 16), 75).unwrap();
    let sof = jpeg
      .windows(2)
      .position(|marker| marker == [0xff, 0xc0])
      .expect("baseline JPEG start-of-frame marker");

    assert_eq!(jpeg[sof + 11], 0x22, "luma sampling factors");
    assert_eq!(jpeg[sof + 14], 0x11, "Cb sampling factors");
    assert_eq!(jpeg[sof + 17], 0x11, "Cr sampling factors");
  }

  #[test]
  fn office_png_trial_counts_bgr_row_blocks_and_rejects_oversized_rows() {
    // Independent classic-zlib oracle over BGR groups; includes a short image
    // whose last row is a separate trial stream and both sides of 128 KiB.
    for (width, height, expected) in [
      (1, 1, Some(11)),
      (1, 2, Some(22)),
      (31, 3, Some(293)),
      (595, 2, Some(3559)),
      (595, 40, Some(70520)),
      (595, 73, Some(128965)),
      (595, 74, Some(130734)),
      (595, 220, Some(388630)),
      (220, 595, Some(381501)),
      (43690, 1, Some(6497)),
      (43691, 1, None),
    ] {
      let image = image::RgbaImage::from_fn(width, height, |x, y| {
        Rgba([
          (x * 5 + y * 11) as u8,
          (x / 7 + y) as u8,
          (x + y * 3) as u8,
          255,
        ])
      });
      assert_eq!(
        office_png_trial_deflate_size(&image),
        expected,
        "width={width}, height={height}"
      );
    }
  }
}
