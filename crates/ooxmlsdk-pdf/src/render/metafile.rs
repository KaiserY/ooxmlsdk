use super::paint::{ImageCrop, ImageItem};
use crate::options::{PdfDocumentKind, PdfImageOptimizationPolicy, PdfOptimizeFor, PdfOptions};
use ooxmlsdk_layout::{common, units};

pub(super) const MAX_METAFILE_PIXELS: u32 = 16_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FixedOutputRasterAllocation {
  FloorExtent,
  OfficeExclusiveEndpoints,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MetafilePlaybackRectangle {
  Canvas,
  OfficeExclusiveEndpoints,
  GdiPlusHeader,
  ExcelVmlPicture,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MetafileFixedOutputRasterProfile {
  raster_dpi: u32,
  allocation: FixedOutputRasterAllocation,
  playback_rectangle: MetafilePlaybackRectangle,
}

// The configured Office reference environment uses Windows ClearType
// contrast 1200. GDI applies SPI_GETFONTSMOOTHINGCONTRAST / 1000 as the
// device-space gamma when classic EMF/WMF text is replayed into a color DIB.
const OFFICE_REFERENCE_GDI_FONT_SMOOTHING_CONTRAST: u16 = 1200;
pub(super) use ooxmlsdk_layout::render::emf_wmf::OFFICE_REFERENCE_WMF_CONVERSION;

// The EMF recorder starts with DEVICE_DEFAULT_FONT. On the reference
// printer DC it has the same 20-pixel strike as SYSTEM_FONT. Word's
// WMF playback DC selects a separate 16-pixel strike after conversion.
pub(super) const OFFICE_REFERENCE_EMF_RECORDING: emfsdk_render::MetafileConversionProfile = {
  let mut profile = OFFICE_REFERENCE_WMF_CONVERSION;
  if let Some(mut font) = profile.initial_system_font {
    font.playback_height_px = font.conversion_height_px;
    profile.initial_system_font = Some(font);
  }
  profile
};

const WMF_UNITS_PER_PIXEL: f64 = emfsdk_render::WmfControlFrame::RECORD_UNITS_PER_PIXEL;

// GDI realizes the coordinate in 28.4 fixed point before rounding to the
// integer record coordinate, for both controls and Word OLE presentations.
fn gdi_record_coordinate(coordinate: f64) -> f64 {
  ((coordinate * 16.0).round() / 16.0 + 0.5).floor()
}

fn wmf_pixel_pitch(index: usize) -> f64 {
  let device = OFFICE_REFERENCE_WMF_CONVERSION;
  f64::from(device.device_millimeters[index]) * f64::from(units::POINTS_PER_INCH)
    / (25.4 * f64::from(device.device_pixels[index]))
}

#[derive(Clone, Copy)]
struct RecordingAxis {
  pixels: f64,
  units_per_pixel: f64,
  pitch: f64,
  viewport: f32,
  matrix: f32,
  extent: f32,
}

impl RecordingAxis {
  fn new(i: usize, logical: i32, inch: u16, size: f32, viewport: f32) -> Self {
    let pitch = wmf_pixel_pitch(i);
    let source =
      f64::from(logical.unsigned_abs()) * f64::from(units::POINTS_PER_INCH) / f64::from(inch);
    // The placeable bounds include the far reference pixel.
    let pixels = (source / pitch).round() + 1.0;
    Self::from_pixels(pixels, pitch, size, viewport)
  }

  fn from_pixels(pixels: f64, pitch: f64, size: f32, viewport: f32) -> Self {
    Self {
      pixels,
      units_per_pixel: WMF_UNITS_PER_PIXEL,
      pitch,
      viewport,
      matrix: recording_form_matrix(size, pitch * pixels),
      extent: size * viewport,
    }
  }

  fn record(self, fraction: f32) -> f64 {
    let units = self.pixels.round() * self.units_per_pixel * f64::from(self.viewport);
    gdi_record_coordinate(f64::from(fraction) * units) / self.units_per_pixel
  }

  fn fraction(self, pixels: f64, pitch: f64) -> f32 {
    units::office_pdf_matrix_number((pixels * pitch) as f32) * self.matrix / self.extent
  }
}

#[derive(Clone, Copy)]
pub(super) struct RecordingForm {
  axes: [RecordingAxis; 2],
  emf: bool,
}

impl RecordingForm {
  /// GDI+ replays the integer header into a form sized from the floating
  /// source. A GetDC recording uses the EMF+ logical resolution, whereas a
  /// classic EMF keeps the two physical pitches of its reference device.
  pub(super) fn powerpoint_emf(
    image: &ImageItem<'_>,
    physical: emfsdk_render::MetafilePhysicalSize,
  ) -> Option<Self> {
    use emfsdk::emfplus::{EmfPlusRecordData, EmfPlusStreamRef};
    let form = EmfForm::new(image, physical)?;
    let file = emfsdk::emf::EmfMetafileRef::from_bytes(&image.data).ok()?;
    let mut pitch = form.pitch_pt.map(f64::from);
    if let Some(data) = file.records().find_map(|record| record.emf_plus_payload()) {
      let stream = EmfPlusStreamRef::from_bytes(data).ok()?;
      let EmfPlusRecordData::Header(header) = stream.records().next()?.parse_data().ok()? else {
        return None;
      };
      let dpi = [header.logical_dpi_x, header.logical_dpi_y];
      if dpi.contains(&0) {
        return None;
      }
      pitch = dpi.map(|v| f64::from(units::POINTS_PER_INCH) / f64::from(v));
    }
    let size = [image.width_pt, image.height_pt];
    if !size.iter().all(|v| v.is_finite() && *v > 0.) {
      return None;
    }
    let [_, _, w, h] = form.bounds.source;
    Some(Self::from_emf_axes([w, h], pitch, size))
  }

  fn from_emf_axes(source: [f32; 2], pitch: [f64; 2], size: [f32; 2]) -> Self {
    // Use a shared integral subdivision along both axes. Each recording
    // unit covers at most half a twip even for non-square reference pixels.
    let units_per_pixel = (pitch[0].max(pitch[1]) * 2. * f64::from(units::TWIPS_PER_POINT)).ceil();
    Self {
      emf: true,
      axes: std::array::from_fn(|i| RecordingAxis {
        units_per_pixel,
        ..RecordingAxis::from_pixels(f64::from(source[i]), pitch[i], size[i], 1.)
      }),
    }
  }

  pub(super) fn from_frame(image: &ImageItem<'_>, frame: emfsdk_render::WmfControlFrame) -> Self {
    let size = [image.width_pt, image.height_pt];
    Self {
      emf: false,
      axes: std::array::from_fn(|i| {
        RecordingAxis::from_pixels(
          f64::from(frame.form_size_pixels[i]),
          wmf_pixel_pitch(i),
          size[i],
          frame.viewport_scale[i],
        )
      }),
    }
  }

  pub(super) fn from_wmf(image: &ImageItem<'_>, viewport: Option<[f32; 2]>) -> Option<Self> {
    let metafile = emfsdk::wmf::WmfMetafileRef::from_bytes(&image.data).ok()?;
    if image.width_pt <= 0.0 || image.height_pt <= 0.0 {
      return None;
    }
    let Some(viewport) = viewport else {
      let frame =
        wmf_picture_reference(image.metafile_fixed_output_profile).picture_frame(&metafile)?;
      return Some(Self::from_frame(image, frame));
    };
    let header = metafile.placeable_header?;
    if header.inch == 0 {
      return None;
    }
    Some(Self {
      emf: false,
      axes: [
        RecordingAxis::new(
          0,
          header.bounding_box_width(),
          header.inch,
          image.width_pt,
          viewport[0],
        ),
        RecordingAxis::new(
          1,
          header.bounding_box_height(),
          header.inch,
          image.height_pt,
          viewport[1],
        ),
      ],
    })
  }

  pub(super) fn is_emf(self) -> bool {
    self.emf
  }

  pub(super) fn viewport_scale(self) -> [f32; 2] {
    self.axes.map(|axis| axis.viewport)
  }
  pub(super) fn canvas_pt(self) -> [f32; 2] {
    self.axes.map(|axis| (axis.pixels * axis.pitch) as f32)
  }
  pub(super) fn realize_picture(&self, drawing: &mut emfsdk_render::MetafileVectorDrawing) {
    use emfsdk_render::{MetafileVectorDraw as Draw, MetafileVectorPoint};
    let [x, y] = self.axes;
    for op in &mut drawing.operations {
      let (paths, filled) = match op {
        Draw::Fill { fill, .. } | Draw::Pattern { fill, .. } => (&mut fill.subpaths, true),
        Draw::Stroke {
          subpaths,
          width,
          interior_clip,
          ..
        } => {
          // GDI realizes a pen from its logical X width. PowerPoint
          // draws it circular in the form before the two host scales.
          // PS_INSIDEFRAME doubles the recorded pen for interior clipping.
          let factor = if interior_clip.is_some() { 2. } else { 1. };
          let pixels = x.record(width[0] / factor) * f64::from(factor);
          let pixels = pixels.max(0.14 / x.pitch);
          *width = self.axes.map(|axis| axis.fraction(pixels, x.pitch));
          (subpaths, false)
        }
        _ => continue,
      };
      for path in paths {
        // An EMF PATCOPY is a PDF rectangle. Its origin and dimensions
        // are rounded independently, and a one-pixel strip stays a rectangle.
        let rectangle = filled
          && matches!(path.as_slice(), [a,b,c,d]
          if a.x == d.x && b.x == c.x && a.y == b.y && d.y == c.y);
        if self.emf
          && rectangle
          && let [a, b, c, d] = path.as_mut_slice()
        {
          let (left, width) = self.interval(0, a.x, b.x - a.x);
          let (top, height) = self.interval(1, a.y, d.y - a.y);
          a.x = left;
          d.x = left;
          b.x = left + width;
          c.x = b.x;
          a.y = top;
          b.y = top;
          c.y = top + height;
          d.y = c.y;
          continue;
        }
        for point in &mut *path {
          point.x = x.fraction(x.record(point.x), x.pitch);
          point.y = 1.0 / y.viewport - y.fraction(y.pixels - y.record(point.y), y.pitch);
        }
        // Preserve fractional coverage for PATCOPY rules narrower than a
        // reference pixel after placement. Larger strips retain Office's
        // rectangular path so the viewer snaps their edges as a unit.
        if rectangle
          && let [a, b, _, d] = path.as_slice()
          && (f64::from((b.x - a.x).abs() * x.extent) < x.pitch
            || f64::from((d.y - a.y).abs() * y.extent) < y.pitch)
        {
          path.push(MetafileVectorPoint {
            x: a.x,
            y: (a.y + d.y) * 0.5,
          });
        }
      }
    }
  }

  // Office serializes the form matrix independently of the recording DC.
  // Undo that matrix for the local frame so glyph sizes and Dx values
  // share one scale even when horizontal and vertical pixel pitches differ.
  pub(super) fn recording_frame(self) -> [f32; 2] {
    self.axes.map(|axis| axis.extent / axis.matrix)
  }

  /// The integral viewport can project past the physical form boundary.
  pub(super) fn recording_overflows_form(self) -> bool {
    self.axes.iter().any(|axis| axis.record(1.0) > axis.pixels)
  }

  pub(super) fn interval(self, axis: usize, start: f32, length: f32) -> (f32, f32) {
    let a = self.axes[axis];
    let near = a.record(start);
    let far = a.record(start + length);
    let length = a.fraction(far - near, a.pitch);
    let start = if axis == 0 {
      a.fraction(near, a.pitch)
    } else {
      1.0 / a.viewport - a.fraction(a.pixels - far, a.pitch) - length
    };
    (start, length)
  }

  pub(super) fn realize_advances(self, advances: &mut [f32]) {
    let x = self.axes[0];
    for advance in advances {
      *advance = x.fraction(x.record(*advance), x.pitch);
    }
  }

  pub(super) fn realize_text(self, run: &mut ooxmlsdk_layout::render::emf_wmf::MetafileTextRun) {
    let [x, y] = self.axes;
    // The PDF form records y from its bottom edge. Retain the existing
    // viewport transform for the outlines, Dx advances and clipping.
    run.x = x.fraction(x.record(run.x), x.pitch);
    run.y = 1.0 / y.viewport - y.fraction(y.pixels - y.record(run.y), y.pitch);
    if let Some(size) = &mut run.font_size {
      *size = y.fraction(y.record(*size), x.pitch);
    }
  }
}

fn recording_form_matrix(size: f32, span: f64) -> f32 {
  use units::{POINTS_PER_INCH, office_pdf_matrix_number as pdf};
  pdf((f64::from(POINTS_PER_INCH) / span) as f32) * pdf(size / POINTS_PER_INCH)
}

pub(super) fn wmf_picture_reference(
  profile: common::MetafileFixedOutputProfile,
) -> emfsdk_render::WmfImageReference {
  use common::MetafileFixedOutputProfile;
  let mut reference = emfsdk_render::WmfImageReference::from(OFFICE_REFERENCE_WMF_CONVERSION);
  // The VML preview uses CSS pixels. DrawingML uses the display density.
  if profile == MetafileFixedOutputProfile::PowerPointOlePreview {
    reference.fallback_units_per_inch = units::CSS_PIXELS_PER_INCH as u32;
  }
  reference.alpha_from_scratch_dc =
    profile == MetafileFixedOutputProfile::PowerPointDrawingMlOlePreview;
  reference
}

/// GDI+ records a paint-only WMF on an integral viewport. The PDF form
/// retains the fractional final pixel of the converted surface.
#[derive(Clone, Copy, Debug)]
pub(super) struct WmfVectorForm {
  pub(super) viewport_pt: [f32; 2],
  pub(super) size_pt: [f32; 2],
  pub(super) scale: [f32; 2],
  logical: [u32; 2],
}

impl WmfVectorForm {
  pub(super) fn wmf_control(
    image: &ImageItem<'_>,
    control: emfsdk_render::WmfControlFrame,
    options: emfsdk_render::RenderOptions,
  ) -> Option<super::paint::MetafileDrawingLayer> {
    use emfsdk_render::MetafileVectorDraw;
    use units::{POINTS_PER_INCH, office_pdf_matrix_number as pdf};
    let reference = wmf_picture_reference(image.metafile_fixed_output_profile);
    let drawing = emfsdk_render::extract_powerpoint_wmf_picture_drawing(
      &image.data,
      emfsdk_render::RenderOptions {
        wmf: emfsdk_render::WmfOptions {
          image_reference: Some(reference),
          ..options.wmf
        },
        ..options
      },
    )
    .ok()??;
    if drawing.operations.is_empty()
      || !drawing.operations.iter().all(|op| {
        matches!(
          op,
          MetafileVectorDraw::Fill { .. } | MetafileVectorDraw::Pattern { .. }
        )
      })
    {
      return None;
    }
    let logical = control.logical_size;
    let (corner, viewport) = reference.control_vector_frame(logical)?;
    let dpi = OFFICE_REFERENCE_WMF_CONVERSION.dpi.map(|v| v as f32);
    // GDI+ maps the EMF's final pixel in physical inches, then adds
    // the inclusive pixel. Normalize the PDF form before decimal rounding.
    let span: [f32; 2] = std::array::from_fn(|i| {
      use units::gdiplus_round_down_f32 as down;
      let pixels = f64::from(reference.device_pixels[i]);
      let mm100 = f64::from(reference.device_millimeters[i]) * 100.;
      let far = f64::from(corner[i]);
      let fraction = down(far / 2540. * f64::from(down(2540. / mm100)));
      let size = down(f64::from(down(f64::from(fraction) * pixels)) + 1.);
      down(f64::from(size) * f64::from(down(f64::from(POINTS_PER_INCH) / f64::from(dpi[i]))))
    });
    let form = Self {
      logical,
      size_pt: span.map(pdf),
      viewport_pt: std::array::from_fn(|i| viewport[i] as f32 * POINTS_PER_INCH / dpi[i]),
      scale: span.map(|size| pdf(POINTS_PER_INCH / size)),
    };
    Some(super::paint::MetafileDrawingLayer {
      drawing,
      display_size_pt: None,
      form: Some(DrawingForm::WmfControl(form)),
      fractional_clip: false,
    })
  }

  pub(super) fn placement(self, image: &ImageItem<'_>, page_height: f32) -> [f32; 6] {
    let emu = |pt: f32| {
      let units = ooxmlsdk::units::EMUS_PER_POINT as f64;
      (f64::from(pt) * units).round() / units
    };
    let origin = [image.x_pt, image.y_pt].map(emu);
    let extent = [image.width_pt, image.height_pt].map(emu);
    let [left, _, _, bottom] = units::office_raster_edges(origin, extent, self.logical);
    metafile_placement(
      [left, page_height - bottom],
      [image.width_pt, image.height_pt],
    )
  }
}

/// Standalone pictures own their placement. A group with interleaved text
/// and graphics shares one recording across all its drawing layers.
#[derive(Debug, Clone)]
pub(super) enum DrawingForm {
  WmfControl(WmfVectorForm),
  Group(Recording),
  EmfPicture(std::sync::Arc<EmfDrawingForm>),
}

/// The recording belongs to the group, even if every operation in it
/// draws another metafile and there is no local layer or text run.
#[derive(Clone, Debug)]
pub(super) enum Recording {
  WordPattern(WordPatternForm),
  Emf(std::sync::Arc<EmfDrawingForm>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct EnclosingEmf {
  pub size_pt: [f32; 2],
  pub scale: [f32; 2],
  pub child_edges: [f32; 4],
  /// The outer recording holds just one image and is emitted with that
  /// image. A mixed recording has its own group of text and drawing spans.
  pub single: bool,
}

/// The printer's text output mode belongs to a run. GetDC and
/// DrawDriverString can share the same picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum EmfTextEncoding {
  /// ASCII ExtTextOutA. The PDF uses the selected font's natural widths.
  Ansi,
  WinAnsi,
  Unicode,
  Driver {
    em_size: f32,
  },
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct EmfTextFrame {
  pub form: std::sync::Arc<EmfDrawingForm>,
  pub encoding: EmfTextEncoding,
  pub recording_step: Option<f32>,
  pub glyph_indices: Option<std::sync::Arc<[u16]>>,
  pub vertical_advances: Option<std::sync::Arc<[f32]>>,
}

#[derive(Debug, PartialEq)]
pub(super) struct EmfDrawingForm {
  pub(super) outer_clip: Option<[f32; 4]>,
  pub(super) enclosing: Option<EnclosingEmf>,
  /// The first placement of a repeated EMF supplies its bitmap samples.
  pub(super) sample_size: [f32; 2],
  pub(super) frame: emfsdk_render::OfficeEmfFrame,
  pub(super) recorded_gdi: bool,
  pub(super) emf_plus: bool,
  pub(super) edges: [f32; 4],
}

fn picture_destination(destination: [f32; 4], word_drawingml: bool) -> [f64; 4] {
  let emus = ooxmlsdk::units::EMUS_PER_POINT as f64;
  let mut rect = destination.map(|v| (f64::from(v) * emus).round() / emus);
  if word_drawingml {
    for origin in &mut rect[..2] {
      *origin = super::image::word_picture_origin_emu(*origin) / emus;
    }
  }
  rect
}

impl EmfDrawingForm {
  // Widening flattens curves in the same display frame used for the PDF
  // form. Its fractional origin must participate in printer quantization.
  pub(super) fn drawing(
    source: emfsdk_render::EmfPicture<'_>,
    mut options: emfsdk_render::RenderOptions,
  ) -> Option<emfsdk_render::MetafileVectorDrawing> {
    options.wmf.conversion_profile = Some(OFFICE_REFERENCE_WMF_CONVERSION);
    source.office_drawing(options).ok().flatten()
  }

  pub(super) fn new(
    image: &ImageItem<'_>,
    source: emfsdk_render::EmfPicture<'_>,
    word_drawingml: bool,
  ) -> Option<Self> {
    Self::from_frame(
      image,
      source.office_frame(OFFICE_REFERENCE_WMF_CONVERSION)?,
      source.has_emf_plus(),
      source.has_classic_text() || source.get_dc_only_dpi().is_some(),
      word_drawingml,
    )
  }

  pub(super) fn placeable(
    image: &ImageItem<'_>,
    recording: &emfsdk_render::MetafileRecording,
    word_drawingml: bool,
  ) -> Option<Self> {
    Self::from_frame(
      image,
      recording.frame,
      recording.emf_plus,
      true,
      word_drawingml,
    )
  }

  fn from_frame(
    image: &ImageItem<'_>,
    frame: emfsdk_render::OfficeEmfFrame,
    emf_plus: bool,
    recorded_gdi: bool,
    word_drawingml: bool,
  ) -> Option<Self> {
    if !Self::can_paint(image) {
      return None;
    }
    let destination = if image.metafile_fixed_output_profile
      == common::MetafileFixedOutputProfile::WordInlineVmlPicture
    {
      let (x, width) = units::word_inline_metafile_axis_pt(image.x_pt, image.width_pt);
      let (y, height) = units::word_inline_metafile_axis_pt(image.y_pt, image.height_pt);
      [x, y, width, height]
    } else {
      [image.x_pt, image.y_pt, image.width_pt, image.height_pt]
    };
    let edges = if matches!(
      image.metafile_fixed_output_profile,
      common::MetafileFixedOutputProfile::WordFloatingVmlEmfPicture
        | common::MetafileFixedOutputProfile::WordFloatingVmlPicture
    ) {
      let twips = f64::from(units::TWIPS_PER_POINT);
      frame.word_vml_edges_pt(
        destination.map(|v| (f64::from(v) * twips).round() / twips),
        units::OFFICE_FIXED_OUTPUT_DPI,
      )?
    } else {
      let rect = picture_destination(destination, word_drawingml);
      frame.placement_edges_pt(rect, units::OFFICE_FIXED_OUTPUT_DPI)?
    };
    Some(Self {
      enclosing: None,
      outer_clip: None,
      sample_size: [edges[2] - edges[0], edges[3] - edges[1]],
      frame,
      edges,
      emf_plus,
      recorded_gdi,
    })
  }

  pub(super) fn nested_metafile(
    image: &ImageItem<'_>,
    source: emfsdk_render::EmfPicture<'_>,
    embedded: &emfsdk_render::EmbeddedMetafileDrawing,
    word_drawingml: bool,
  ) -> Option<Self> {
    let mut form = Self::new(image, source, word_drawingml)?;
    form.attach_child(embedded, true);
    let [left, top, right, bottom] = form.enclosing?.child_edges;
    if !(left < right && top < bottom) {
      return None;
    }
    Some(form)
  }

  pub(super) fn child(&self, embedded: &emfsdk_render::EmbeddedMetafileDrawing) -> Self {
    // Each child inherits the displayed extent after all ancestor
    // placements, including a cropped source window.
    let mut form = Self {
      enclosing: None,
      outer_clip: None,
      sample_size: self.display_size(),
      frame: self.frame,
      emf_plus: self.emf_plus,
      recorded_gdi: true,
      edges: self.edges,
    };
    form.attach_child(embedded, false);
    form
  }

  fn attach_child(&mut self, embedded: &emfsdk_render::EmbeddedMetafileDrawing, single: bool) {
    let child_edges = self.frame.image_edges_pt(embedded);
    let size_pt = self.frame.size_pt();
    self.enclosing = Some(EnclosingEmf {
      single,
      size_pt,
      scale: self.frame.inch_scale(),
      child_edges,
    });
    self.frame = embedded.recording.frame;
    self.emf_plus = embedded.recording.emf_plus;
  }

  pub(super) fn display_size(&self) -> [f32; 2] {
    let mut size = self.sample_size;
    if let Some(outer) = self.enclosing {
      let [left, top, right, bottom] = outer.child_edges;
      size[0] *= (right - left) / outer.size_pt[0];
      size[1] *= (bottom - top) / outer.size_pt[1];
    }
    size
  }

  pub(super) fn bitmap_extent(&self, picture: &emfsdk_render::MetafileBitmapPicture) -> (f32, f32) {
    let [width, height] = self.display_size();
    if picture.samples.is_stretched_dib() {
      // Classic recordings map the DIB edges through the integer device.
      // The resulting extent also controls reuse between different forms.
      let b = &picture.bitmap;
      let [x0, y0] = self.frame.text_point_pt([b.x, b.y]);
      let [x1, y1] = self.frame.text_point_pt([b.x + b.width, b.y + b.height]);
      let [w, h] = self.frame.size_pt();
      return ((x1 - x0).abs() / w * width, (y1 - y0).abs() / h * height);
    }
    let [sx, sy] = picture.sample_fraction();
    if self.frame.units_per_pixel().is_none() {
      // A DrawImagePoints source can crop the device canvas between
      // pixels. Sample the painted extent relative to that window.
      let [px, py] = self.frame.pixel_pitch_pt();
      let [nx, ny] = self.frame.logical_size();
      let [w, h] = self.frame.size_pt();
      return (
        width * sx * picture.bitmap.width * (nx + 1) as f32 * px / w,
        height * sy * picture.bitmap.height * (ny + 1) as f32 * py / h,
      );
    }
    (
      width * sx * picture.bitmap.width,
      height * sy * picture.bitmap.height,
    )
  }

  /// Return the form baseline and convert font size and advances to points.
  /// Keep them in points through TJ construction. Round-tripping via relative
  /// image coordinates can move a delta across the three-unit threshold.
  pub(super) fn realize_text(
    &self,
    run: &mut ooxmlsdk_layout::render::emf_wmf::MetafileTextRun,
    source: emfsdk_render::MetafileTextSource,
  ) -> [f32; 2] {
    // An EMF+ form can also contain classic text from a GetDC interval.
    // Only native driver runs have their origins on the continuous grid.
    if matches!(
      source,
      emfsdk_render::MetafileTextSource::DriverString { .. }
    ) {
      // DriverString is measured on the floating GDI+ canvas. Rounding
      // its glyphs on the recording DC would displace the whole run.
      let [px, py] = self.frame.pixel_pitch_pt();
      let [width, height] = self.frame.logical_size().map(|n| (n + 1) as f32);
      if let Some(size) = &mut run.font_size {
        *size = *size * height * py;
      }
      if let Some(advances) = &mut run.advances {
        for advance in advances {
          *advance = *advance * width * px;
        }
      }
      return self.frame.point_pt([run.x, run.y]);
    }
    if let Some(size) = &mut run.font_size {
      *size = self.frame.text_em_pt(*size);
    }
    if let Some(advances) = &mut run.advances {
      for a in advances {
        *a = self.frame.text_size_pt([*a, 0.])[0];
      }
    }
    // Return the form-space baseline directly. A divide and multiply
    // through normalized coordinates can shift a rounded PDF operand.
    self.frame.text_point_pt([run.x, run.y])
  }

  pub(super) fn recording_clip(
    &self,
    drawing: &emfsdk_render::MetafileTextDrawing,
  ) -> Option<[f32; 4]> {
    let outer @ [l, t, r, b] = drawing.enclosing_clip?;
    if self.emf_plus || !self.recorded_gdi || !(l < r && t < b) {
      return None;
    }
    let [width, height] = self.frame.size_pt();
    let [left, top] = self.frame.clip_point_pt([l, t]);
    let [right, bottom] = self.frame.clip_point_pt([r, b]);
    (!(left <= 0. && top <= 0. && right >= width && bottom >= height)).then_some(outer)
  }

  pub(super) fn text_clip(&self, [l, t, r, b]: [f32; 4]) -> [f32; 4] {
    let [w, h] = self.frame.size_pt();
    let point = |p| {
      if self.emf_plus {
        self.frame.point_pt(p)
      } else {
        self.frame.clip_point_pt(p)
      }
    };
    let [x0, y0] = point([l, t]);
    let [x1, y1] = point([r, b]);
    [x0 / w, y0 / h, x1 / w, y1 / h]
  }

  fn can_paint(image: &ImageItem<'_>) -> bool {
    image.x_pt.is_finite()
      && image.y_pt.is_finite()
      && [image.width_pt, image.height_pt]
        .iter()
        .all(|v| v.is_finite() && *v > 0.)
      && image.rotation_deg == 0.
      && !image.flip_horizontal
      && !image.flip_vertical
      && image.crop == ImageCrop::default()
  }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct WordPatternForm {
  pub(super) size: [f32; 2],
  pub(super) scale: [f32; 2],
  pub(super) local_height: f32,
  extent: [f32; 2],
  rows: u32,
}

impl RecordingForm {
  pub(super) fn word_pattern(self) -> WordPatternForm {
    use units::{POINTS_PER_INCH, office_pdf_matrix_number as pdf};
    let span = self.canvas_pt();
    let extent = self.axes.map(|a| a.extent / a.viewport);
    WordPatternForm {
      size: span.map(pdf),
      scale: span.map(|v| pdf(POINTS_PER_INCH / v)),
      extent,
      rows: self.axes[1].pixels as u32,
      local_height: extent[1] / self.axes[1].matrix,
    }
  }
}

impl WordPatternForm {
  pub(super) fn placement(self, origin: [f32; 2], page_height: f32) -> [f32; 6] {
    fn round_down(value: f64) -> f64 {
      f64::from(units::gdiplus_round_down_f32(value))
    }
    use units::{
      OFFICE_FIXED_OUTPUT_DPI as DPI, POINTS_PER_INCH as INCH, gdiplus_round_down_f32 as down,
    };
    // Reconstruct the VML twip endpoints before mapping to the recording.
    // GDI+ realizes the destination on the printer DC before applying its
    // pixel-to-device transform. Keep intermediate FLOAT rounding here.
    let twips = f64::from(units::TWIPS_PER_POINT);
    let half_dot = f64::from(INCH) / (2. * f64::from(DPI));
    let dots_per_pt = round_down(f64::from(DPI) / f64::from(INCH));
    let dots = |pt: f32, offset: f64| {
      let value = ((f64::from(pt) - offset) * twips).round() / twips + offset;
      round_down(round_down(value) * dots_per_pt)
    };
    let [left, top] = origin.map(|v| dots(v, half_dot));
    let height = dots(self.extent[1], 0.);
    let span = round_down(round_down(top + height) - top);
    let rows = f64::from(self.rows);
    let realized = round_down(round_down(span / rows) * rows);
    let to_pt = |v: f64| down(v * f64::from(INCH / DPI));
    let left = to_pt(left);
    let bottom = to_pt(round_down(top + realized));
    metafile_placement([left, page_height - bottom], self.extent)
  }
}

fn metafile_placement([left, y]: [f32; 2], [width, height]: [f32; 2]) -> [f32; 6] {
  use units::{
    POINTS_PER_INCH as INCH, gdiplus_round_down_f32 as down, office_pdf_matrix_number as pdf,
  };
  // CPdfPage's three-point placement maps a one-inch square. GDI+
  // evaluates the two signed products separately under round-down.
  // Even an axis-aligned transform can have nonzero cross terms, which
  // affect the sampling phase of a PDF tiling pattern.
  let cross = |v: f32| {
    let product = f64::from(v) * f64::from(INCH);
    let term = (down(product) + down(-product)) / (INCH * INCH);
    (term * 1e9).round() / 1e9
  };
  [
    pdf(width / INCH),
    cross(y),
    cross(left),
    pdf(height / INCH),
    pdf(left),
    pdf(y),
  ]
}

pub(super) fn word_wmf_conversion_profile(
  options: &PdfOptions,
) -> Option<ooxmlsdk_layout::render::emf_wmf::WmfConversionProfile> {
  matches!(
    options.images.optimization_policy,
    PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx)
  )
  .then(|| {
    let mut profile = OFFICE_REFERENCE_WMF_CONVERSION;
    if let Some(font) = options.word_wmf_system_font {
      profile.initial_system_font = Some(font);
    }
    profile
  })
}

/// PowerPoint paints the brush in the local recording form, before its
/// placement on the slide. Word normalizes the form to one inch first.
/// The tile retains its physical device pitch. The bounds, form matrix
/// and placement matrix each use Office's five significant digits.
pub(super) fn wmf_pattern_geometry(
  image: &ImageItem<'_>,
  size: [f32; 2],
  pixels: [u32; 2],
) -> ([f32; 2], [f32; 2]) {
  use units::office_pdf_matrix_number as pdf;
  if image
    .metafile_drawing
    .as_ref()
    .is_some_and(|l| l.word_pattern().is_some())
  {
    return ([0.; 2], std::array::from_fn(|i| wmf_pixel_pitch(i) as f32));
  }
  if image.metafile_fixed_output_profile.is_powerpoint_picture() {
    if image
      .metafile_drawing
      .as_ref()
      .is_some_and(|layer| layer.control().is_some())
    {
      return (
        [0.; 2],
        std::array::from_fn(|i| pdf(size[i] / pixels[i] as f32)),
      );
    }
    return (
      [image.x_pt, image.y_pt],
      std::array::from_fn(|i| wmf_pixel_pitch(i) as f32),
    );
  }
  let axis = |index: usize| {
    let step = wmf_pixel_pitch(index);
    let span = step * f64::from(pixels[index]);
    let matrix = recording_form_matrix(size[index], span);
    (step as f32 * matrix, pdf(span as f32) * matrix)
  };
  let (sx, _) = axis(0);
  let (sy, height) = axis(1);
  ([image.x_pt, image.y_pt + (size[1] - height)], [sx, sy])
}

impl MetafileFixedOutputRasterProfile {
  fn playback_size(self, canvas_width: u32, canvas_height: u32) -> (u32, u32) {
    match self.playback_rectangle {
      MetafilePlaybackRectangle::Canvas => (canvas_width, canvas_height),
      MetafilePlaybackRectangle::OfficeExclusiveEndpoints
      | MetafilePlaybackRectangle::GdiPlusHeader => (
        canvas_width.saturating_sub(1).max(1),
        canvas_height.saturating_sub(1).max(1),
      ),
      MetafilePlaybackRectangle::ExcelVmlPicture => (canvas_width, canvas_height),
    }
  }

  fn text_playback_size(self, canvas_width: u32, canvas_height: u32) -> (u32, u32) {
    let playback = self.playback_size(canvas_width, canvas_height);
    match self.playback_rectangle {
      // Excel allocates N color pixels but exposes the inclusive right
      // endpoint to the GDI font mapper for VML pictures.
      MetafilePlaybackRectangle::ExcelVmlPicture => (canvas_width.saturating_add(1), playback.1),
      _ => playback,
    }
  }

  fn monochrome_text_playback_size(self, canvas_width: u32, canvas_height: u32) -> (u32, u32) {
    match self.playback_rectangle {
      // The one-bit transparency surface retains the ordinary destination
      // rectangle even when the Excel color plane uses the inclusive axis.
      MetafilePlaybackRectangle::ExcelVmlPicture => self.playback_size(canvas_width, canvas_height),
      _ => self.text_playback_size(canvas_width, canvas_height),
    }
  }
}

fn fixed_output_raster_pixels(
  points: f32,
  visible_fraction: f32,
  raster_dpi: u32,
  allocation: FixedOutputRasterAllocation,
) -> u32 {
  let print_dots =
    (points.max(0.0) / visible_fraction) * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH;
  let nearest_print_dot = print_dots.round();
  let print_grid_slack = f32::EPSILON * print_dots.abs().max(1.0) * 8.0;
  let print_dots = if (print_dots - nearest_print_dot).abs() <= print_grid_slack {
    nearest_print_dot
  } else {
    print_dots
  };
  let raster_pixels = print_dots * raster_dpi as f32 / units::OFFICE_FIXED_OUTPUT_DPI;
  let raster_pixels = match allocation {
    FixedOutputRasterAllocation::FloorExtent => raster_pixels.floor(),
    FixedOutputRasterAllocation::OfficeExclusiveEndpoints => raster_pixels.ceil() - 1.0,
  };
  raster_pixels.clamp(1.0, u32::MAX as f32) as u32
}

fn word_drawingml_wmf(image: &ImageItem<'_>, options: &PdfOptions) -> bool {
  options.is_word_fixed_output()
    && options.optimize_for == PdfOptimizeFor::Print
    && image.metafile_fixed_output_profile == common::MetafileFixedOutputProfile::Default
    && image
      .data
      .starts_with(&emfsdk::wmf::PLACEABLE_KEY.to_le_bytes())
}

fn fixed_output_raster_profile(
  image: &ImageItem<'_>,
  options: &PdfOptions,
) -> MetafileFixedOutputRasterProfile {
  let emf = emfsdk::detect_format(&image.data) == Some(emfsdk::Format::Emf);
  let word_emf_preview = emf && options.is_word_fixed_output();
  let print_emf = emf
    && matches!(
      options.office_fixed_output_kind(),
      Some(PdfDocumentKind::Docx | PdfDocumentKind::Pptx)
    );
  // PowerPoint rasterizes classic WMF pictures and OLE previews with an
  // exclusive far endpoint at both output resolutions. The playback DC
  // excludes the last sample of the allocated surface.
  let powerpoint_wmf = options.optimize_for == PdfOptimizeFor::Print
    && matches!(
      options.images.optimization_policy,
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx)
    )
    && image.metafile_fixed_output_profile.is_powerpoint_picture()
    && emfsdk::wmf::looks_like_wmf(&image.data);
  if powerpoint_wmf || word_drawingml_wmf(image, options) {
    return MetafileFixedOutputRasterProfile {
      raster_dpi: units::OFFICE_FIXED_OUTPUT_RASTER_DPI as u32,
      allocation: FixedOutputRasterAllocation::OfficeExclusiveEndpoints,
      playback_rectangle: MetafilePlaybackRectangle::OfficeExclusiveEndpoints,
    };
  }
  match options.images.optimization_policy {
    PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx) => {
      let vml_picture = image.metafile_fixed_output_profile.is_excel_vml_picture();
      let screen_vml = vml_picture && options.optimize_for == PdfOptimizeFor::Screen;
      // Excel draws its rasterized VML EMF previews from the integer
      // MetafileHeader, at either quality. The destination endpoints can
      // therefore differ from the allocated bitmap on each axis.
      let playback_rectangle =
        if vml_picture && emfsdk::detect_format(&image.data) == Some(emfsdk::Format::Emf) {
          MetafilePlaybackRectangle::GdiPlusHeader
        } else if screen_vml {
          MetafilePlaybackRectangle::ExcelVmlPicture
        } else {
          MetafilePlaybackRectangle::Canvas
        };
      MetafileFixedOutputRasterProfile {
        raster_dpi: if screen_vml {
          units::CSS_PIXELS_PER_INCH as u32
        } else {
          units::OFFICE_FIXED_OUTPUT_RASTER_DPI as u32
        },
        allocation: FixedOutputRasterAllocation::FloorExtent,
        playback_rectangle,
      }
    }
    PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(_) => match options.optimize_for {
      PdfOptimizeFor::Print => MetafileFixedOutputRasterProfile {
        raster_dpi: units::OFFICE_FIXED_OUTPUT_RASTER_DPI as u32,
        // Word and PowerPoint exclude the far endpoint in the temporary
        // EMF bitmap. Its playback still uses the integer source header.
        allocation: if print_emf {
          FixedOutputRasterAllocation::OfficeExclusiveEndpoints
        } else {
          FixedOutputRasterAllocation::FloorExtent
        },
        playback_rectangle: if print_emf {
          MetafilePlaybackRectangle::GdiPlusHeader
        } else {
          MetafilePlaybackRectangle::Canvas
        },
      },
      PdfOptimizeFor::Screen => MetafileFixedOutputRasterProfile {
        raster_dpi: units::CSS_PIXELS_PER_INCH as u32,
        allocation: FixedOutputRasterAllocation::OfficeExclusiveEndpoints,
        // Word's generated EMF preview uses the integer source image frame.
        // Realize its destination endpoints below, after resolving the
        // floating source extent. WMF and PowerPoint have separate profiles.
        playback_rectangle: if word_emf_preview {
          MetafilePlaybackRectangle::GdiPlusHeader
        } else {
          MetafilePlaybackRectangle::OfficeExclusiveEndpoints
        },
      },
    },
    PdfImageOptimizationPolicy::Requested if options.images.reduce_resolution => {
      MetafileFixedOutputRasterProfile {
        raster_dpi: options
          .images
          .max_resolution_dpi
          .unwrap_or(units::OFFICE_FIXED_OUTPUT_RASTER_DPI as u32)
          .clamp(72, units::OFFICE_FIXED_OUTPUT_RASTER_DPI as u32),
        allocation: FixedOutputRasterAllocation::FloorExtent,
        playback_rectangle: MetafilePlaybackRectangle::Canvas,
      }
    }
    PdfImageOptimizationPolicy::Requested => MetafileFixedOutputRasterProfile {
      raster_dpi: units::OFFICE_FIXED_OUTPUT_RASTER_DPI as u32,
      allocation: FixedOutputRasterAllocation::FloorExtent,
      playback_rectangle: MetafilePlaybackRectangle::Canvas,
    },
  }
}

pub(super) fn fixed_output_paint_image<'a>(
  image: &ImageItem<'a>,
  options: &PdfOptions,
) -> Option<ImageItem<'a>> {
  if image.metafile_fixed_output_profile != common::MetafileFixedOutputProfile::WordInlineVmlPicture
    || !matches!(
      options.images.optimization_policy,
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx)
    )
    || image.rotation_deg.abs() > f32::EPSILON
    || image.crop != ImageCrop::default()
    || image.metafile_semantic_text_includes_raster_backdrop
  {
    return None;
  }
  // Native Word PDF and XPS agree: inline VML uses integer printer origins
  // and extents, converts each edge to twips, then paints at the half-dot
  // offset. The DrawingML control keeps its authored rectangle instead.
  // Realize paint geometry independently of paragraph advance. Screen-output
  // metafile raster allocation follows the realized rectangle (below); the
  // authored inline frame still owns layout.
  let mut painted = image.clone();
  realize_inline_vml_printer_frame(&mut painted);
  Some(painted)
}

pub(super) fn realize_inline_vml_printer_frame(image: &mut ImageItem<'_>) {
  (image.x_pt, image.width_pt) = units::word_inline_metafile_axis_pt(image.x_pt, image.width_pt);
  (image.y_pt, image.height_pt) = units::word_inline_metafile_axis_pt(image.y_pt, image.height_pt);
}

/// A classic EMF containing only one SRCCOPY is a picture in Word's PDF
/// exporter. Keep the DIB samples for the document's resolution and JPEG
/// policy. Mixed recordings still need their ordered playback.
pub(super) fn inline_emf_bitmap(
  image: &ImageItem<'_>,
  mut options: emfsdk_render::RenderOptions,
) -> Option<emfsdk_render::MetafileBitmapPicture> {
  use emfsdk::emf::{EmfMetafileRef, EmfRecordType};
  use emfsdk_render::MetafilePictureLayer;

  if image.metafile_fixed_output_profile != common::MetafileFixedOutputProfile::WordInlineVmlPicture
    || image.rotation_deg.abs() > f32::EPSILON
    || image.metafile_semantic_text_includes_raster_backdrop
  {
    return None;
  }
  let file = EmfMetafileRef::from_bytes(&image.data).ok()?;
  let mut found = false;
  for record in file.records() {
    if record.emf_plus_payload().is_some() {
      return None;
    }
    if record.record_kind() == Some(EmfRecordType::StretchDiBits) {
      if found {
        return None;
      }
      found = true;
    }
  }
  if !found {
    return None;
  }
  // The DPI-specific budget limits a replay surface. Source samples
  // precede that reduction, so use the absolute cap for this one DIB.
  options.max_pixels = Some(MAX_METAFILE_PIXELS);
  let mut layers = emfsdk_render::extract_word_emf_picture_layers(&image.data, options).ok()??;
  let MetafilePictureLayer::Bitmap(mut picture) = layers.pop()? else {
    return None;
  };
  if !layers.is_empty() {
    return None;
  }
  // PlayEnhMetaFile places the DIB on the recording frame. Word embeds
  // that integer form inside the fractional GDI+ source rectangle before
  // clipping the picture to its visible area.
  let physical = emfsdk_render::metafile_physical_size(&image.data, image.content_type.as_deref())?;
  let [sx, sy] = EmfForm::new(image, physical)?.viewport_scale();
  picture.bitmap.x *= sx;
  picture.bitmap.width *= sx;
  picture.bitmap.y *= sy;
  picture.bitmap.height *= sy;
  Some(picture)
}

pub(super) fn floating_vml_raster_frame(
  image: &ImageItem<'_>,
  options: &PdfOptions,
) -> Option<[f32; 4]> {
  if image.metafile_fixed_output_profile
    != common::MetafileFixedOutputProfile::WordFloatingVmlPicture
    || !matches!(
      options.images.optimization_policy,
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx)
    )
    || image.rotation_deg.abs() > f32::EPSILON
    || image.flip_horizontal
    || image.flip_vertical
    || image.crop != ImageCrop::default()
    || image.metafile_semantic_text_includes_raster_backdrop
  {
    return None;
  }
  let half_dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI / 2.0;
  clipped_metafile_raster_frame(image, [image.x_pt + half_dot, image.y_pt + half_dot])
}

fn clipped_metafile_raster_frame(image: &ImageItem<'_>, positions: [f32; 2]) -> Option<[f32; 4]> {
  let bounds = ooxmlsdk_layout::render::emf_wmf::metafile_image_bounds(&image.data)?;
  let mut frame = [0.0; 4];
  let extents = [image.width_pt, image.height_pt];
  for axis in 0..2 {
    let source_near = bounds.source[axis];
    let source_extent = bounds.source[axis + 2];
    let near = source_near.max(bounds.pixels[axis] as f32);
    let far = (source_near + source_extent)
      .min(bounds.pixels[axis] as f32 + bounds.pixels[axis + 2] as f32);
    if far <= near {
      return None;
    }
    // GDI+ keeps fractional GetImageBounds, but the exported bitmap is clipped
    // to its integer MetafileHeader. Apply the intersection to paint only:
    // authored layout, the host fill and the replay allocation stay separate.
    frame[axis] = positions[axis] + (near - source_near) / source_extent * extents[axis];
    frame[axis + 2] = (far - near) / source_extent * extents[axis];
  }
  Some(frame)
}

pub(super) fn inline_raster_paint_image<'a>(
  image: &ImageItem<'a>,
  options: &PdfOptions,
) -> Option<ImageItem<'a>> {
  let mut painted = fixed_output_paint_image(image, options);
  let uses_header_clip = match options.office_fixed_output_kind() {
    Some(PdfDocumentKind::Docx) => matches!(
      image.metafile_fixed_output_profile,
      common::MetafileFixedOutputProfile::Default
        | common::MetafileFixedOutputProfile::WordInlineVmlPicture
    ),
    Some(PdfDocumentKind::Pptx) => options.optimize_for == PdfOptimizeFor::Print,
    Some(PdfDocumentKind::Xlsx) => image.metafile_fixed_output_profile.is_excel_vml_picture(),
    _ => false,
  };
  if !uses_header_clip
    || emfsdk::detect_format(&image.data) != Some(emfsdk::Format::Emf)
    || image.rotation_deg.abs() > f32::EPSILON
    || image.flip_horizontal
    || image.flip_vertical
    || image.crop != ImageCrop::default()
    || image.metafile_semantic_text_includes_raster_backdrop
  {
    return painted;
  }
  let frame = painted.as_ref().unwrap_or(image);
  if let Some([x, y, width, height]) =
    clipped_metafile_raster_frame(frame, [frame.x_pt, frame.y_pt])
  {
    // Native OLE, VML and DrawingML controls share this source intersection
    // in both output qualities. Inline VML's printer snapping precedes it;
    // DrawingML keeps its own origin. Apply only at final raster paint so
    // neither layout nor preview allocation inherits the clipped extent.
    let painted = painted.get_or_insert_with(|| image.clone());
    painted.x_pt = x;
    painted.y_pt = y;
    painted.width_pt = width;
    painted.height_pt = height;
    painted.metafile_native_size = false;
  }
  painted
}

// PowerPoint allocates the visible picture first. Map both edges of
// the full WMF to that integer grid, rounding the signed coordinates
// towards positive infinity. A leading crop therefore rounds down in
// magnitude, and a trailing crop rounds up.
fn wmf_crop_axis(visible: u32, near: f32, far: f32) -> Option<(u32, u32)> {
  let fraction = 1. - f64::from(near) - f64::from(far);
  if near < 0. || far < 0. || !fraction.is_finite() || fraction <= 0. {
    return None;
  }
  let span = f64::from(visible) / fraction;
  let start = (span * f64::from(near)).floor() as u32;
  let end = (span * f64::from(far)).ceil() as u32;
  Some((start, start.checked_add(visible)?.checked_add(end)?))
}

fn wmf_raster_crop(
  image: &ImageItem<'_>,
  profile: MetafileFixedOutputRasterProfile,
) -> Option<((u32, u32), [u32; 4])> {
  let crop = image.crop;
  if crop == ImageCrop::default()
    || image.metafile_fixed_output_profile
      != common::MetafileFixedOutputProfile::PowerPointWmfPicture
    || image.metafile_semantic_text_includes_raster_backdrop
  {
    return None;
  }
  let pixels = |pt| fixed_output_raster_pixels(pt, 1., profile.raster_dpi, profile.allocation);
  let (width, height) = (pixels(image.width_pt), pixels(image.height_pt));
  let (x, w) = wmf_crop_axis(width, crop.left, crop.right)?;
  let (y, h) = wmf_crop_axis(height, crop.top, crop.bottom)?;
  (w.checked_mul(h)? <= MAX_METAFILE_PIXELS).then_some(((w, h), [x, y, width, height]))
}

#[cfg(test)]
pub(super) fn render_options_for_image(
  image: &ImageItem<'_>,
  options: &PdfOptions,
) -> ooxmlsdk_layout::render::emf_wmf::RenderOptions {
  raster_options_for_image(image, options).replay
}

pub(super) fn raster_options_for_image(
  image: &ImageItem<'_>,
  options: &PdfOptions,
) -> super::image::MetafileRasterOptions {
  let raster_profile = fixed_output_raster_profile(image, options);
  let raster_dpi = raster_profile.raster_dpi;
  // Word rasterizes inline VML on the same snapped printer rectangle it
  // paints. At a 38.25 pt authored height, a 38.30 pt painted rectangle crosses
  // the screen raster's 50/51-pixel endpoint boundary.
  let inline_wmf = options.optimize_for == PdfOptimizeFor::Print
    && options.is_word_fixed_output()
    && image.metafile_fixed_output_profile
      == common::MetafileFixedOutputProfile::WordInlineVmlPicture
    && emfsdk::wmf::looks_like_wmf(&image.data);
  let word_print_wmf = inline_wmf || word_drawingml_wmf(image, options);
  let raster_painted_image = (options.optimize_for == PdfOptimizeFor::Screen || word_print_wmf)
    .then(|| fixed_output_paint_image(image, options))
    .flatten();
  let raster_image = raster_painted_image.as_ref().unwrap_or(image);
  let visible_width = (1.0 - image.crop.left - image.crop.right).max(f32::EPSILON);
  let visible_height = (1.0 - image.crop.top - image.crop.bottom).max(f32::EPSILON);
  let crop = if options.office_fixed_output_kind() == Some(PdfDocumentKind::Pptx) {
    wmf_raster_crop(raster_image, raster_profile)
  } else {
    None
  };
  let gdi_plus_header =
    raster_profile.playback_rectangle == MetafilePlaybackRectangle::GdiPlusHeader;
  let preview_bounds = gdi_plus_header
    .then(|| ooxmlsdk_layout::render::emf_wmf::metafile_image_bounds(&image.data))
    .flatten();
  let print_picture = options.optimize_for == PdfOptimizeFor::Print
    && matches!(
      options.office_fixed_output_kind(),
      Some(PdfDocumentKind::Docx | PdfDocumentKind::Pptx)
    )
    && image.crop == ImageCrop::default()
    && image.rotation_deg.abs() <= f32::EPSILON;
  let target_size = if let Some((size, _)) = crop {
    Some(size)
  } else if image.metafile_semantic_text_includes_raster_backdrop {
    None
  } else if print_picture
    && let Some([l, t, r, b]) = preview_bounds.and_then(|bounds| {
      let destination = picture_destination(
        [image.x_pt, image.y_pt, image.width_pt, image.height_pt],
        options.is_word_fixed_output(),
      );
      bounds.placement_edges_pt(destination, units::OFFICE_FIXED_OUTPUT_DPI)
    })
  {
    // Office sizes the bitmap from the length of the two projected
    // sides before clipping the picture to its integer MetafileHeader.
    let samples = |pt: f32| ((pt / units::POINTS_PER_INCH * raster_dpi as f32) as u32).max(1);
    Some((samples(r - l), samples(b - t)))
  } else {
    Some((
      fixed_output_raster_pixels(
        raster_image.width_pt,
        visible_width,
        raster_dpi,
        raster_profile.allocation,
      ),
      fixed_output_raster_pixels(
        raster_image.height_pt,
        visible_height,
        raster_dpi,
        raster_profile.allocation,
      ),
    ))
  };
  let target_pixels = target_size
    .map(|(width, height)| width.saturating_mul(height))
    .unwrap_or_default();
  let raster_budget_pixels = raster_dpi
    .saturating_mul(raster_dpi)
    .saturating_mul(64)
    .max(target_pixels)
    .min(MAX_METAFILE_PIXELS);
  let exclusive_playback =
    raster_profile.playback_rectangle == MetafilePlaybackRectangle::OfficeExclusiveEndpoints;
  let powerpoint_fixed_output = matches!(
    options.images.optimization_policy,
    PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx)
  );
  let powerpoint_wmf_picture = powerpoint_fixed_output
    && image.metafile_fixed_output_profile.is_powerpoint_picture()
    && emfsdk::wmf::looks_like_wmf(&image.data);
  let powerpoint_drawingml_ole_wmf = powerpoint_wmf_picture
    && image.metafile_fixed_output_profile
      == common::MetafileFixedOutputProfile::PowerPointDrawingMlOlePreview;
  // Word and Excel VML retain the coverage of their EMF scratch surface
  // even for a text-free picture. Flattening onto white changes the edges
  // when PDF viewers resample the colour and mask planes separately.
  let excel_drawingml = image.metafile_fixed_output_profile
    == common::MetafileFixedOutputProfile::ExcelDrawingMlEmfPicture;
  let transparent_background = word_print_wmf
    || gdi_plus_header
    || excel_drawingml
    || (exclusive_playback && powerpoint_fixed_output)
    || image.metafile_background_color.is_some()
    || image.metafile_semantic_text_includes_raster_backdrop
    || (image.semantic_metafile_text
      && ooxmlsdk_layout::render::emf_wmf::metafile_text_requires_raster_backdrop(
        &image.data,
        image.content_type.as_deref(),
      ));
  let playback_size = target_size.map(|(width, height)| {
    let fallback = raster_profile.playback_size(width, height);
    let Some(bounds) = preview_bounds else {
      return fallback;
    };
    if print_picture {
      let [w, h] = bounds.clipped_playback_size([width, height]);
      return (w, h);
    }
    let [w, h] = bounds.playback_size([width, height]);
    if options.optimize_for == PdfOptimizeFor::Print
      && options.office_fixed_output_kind() != Some(PdfDocumentKind::Xlsx)
    {
      // Intersect the requested source with the integral header. A
      // smaller visible source already occupies the complete bitmap.
      (
        w.max(width.saturating_sub(1)),
        h.max(height.saturating_sub(1)),
      )
    } else {
      (w, h)
    }
  });
  let word_inline_vml_screen = !gdi_plus_header
    && options.optimize_for == PdfOptimizeFor::Screen
    && matches!(
      options.images.optimization_policy,
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx)
    )
    && image.metafile_fixed_output_profile
      == common::MetafileFixedOutputProfile::WordInlineVmlPicture;
  // The color bitmap keeps its inclusive far-edge playback rectangle, while
  // Word's WMF-imported text is realized against the full raster surface.
  let text_playback_size = if word_inline_vml_screen {
    target_size
  } else if gdi_plus_header {
    playback_size
  } else {
    target_size.map(|(width, height)| raster_profile.text_playback_size(width, height))
  };
  let monochrome_text_playback_size = if word_inline_vml_screen {
    target_size
  } else if gdi_plus_header {
    playback_size
  } else {
    target_size.map(|(width, height)| raster_profile.monochrome_text_playback_size(width, height))
  };

  let replay = ooxmlsdk_layout::render::emf_wmf::RenderOptions {
    target_width_px: target_size.map(|size| size.0),
    target_height_px: target_size.map(|size| size.1),
    max_pixels: Some(raster_budget_pixels),
    transparent_background,
    background_color: None,
    monochrome_dib_palette_override: image.metafile_monochrome_dib_palette_override,
    filter_high_frequency_pattern_brushes: matches!(
      options.images.optimization_policy,
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx)
    ) || image
      .metafile_semantic_text_includes_raster_backdrop
      || !matches!(
        options.images.optimization_policy,
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(_)
      )
      || (options.optimize_for != PdfOptimizeFor::Screen && !exclusive_playback),
    device: emfsdk_render::PlaybackDevice {
      font_smoothing_contrast: matches!(
        options.images.optimization_policy,
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(_)
      )
      .then_some(OFFICE_REFERENCE_GDI_FONT_SMOOTHING_CONTRAST),
      width_px: playback_size.map(|size| size.0),
      height_px: playback_size.map(|size| size.1),
      text_width_px: text_playback_size.map(|size| size.0),
      text_height_px: text_playback_size.map(|size| size.1),
      monochrome_text_width_px: monochrome_text_playback_size.map(|size| size.0),
      monochrome_text_height_px: monochrome_text_playback_size.map(|size| size.1),
    },
    lifted: emfsdk_render::LiftedLayers {
      text: image.metafile_semantic_text_includes_raster_backdrop,
      solid_pattern_rects: image.metafile_semantic_text_includes_raster_backdrop,
      bitmaps: image.metafile_semantic_text_includes_raster_backdrop,
    },
    wmf: emfsdk_render::WmfOptions {
      external_header: image.metafile_external_header,
      ansi_code_page: options.windows_ansi_code_page,
      conversion_profile: if powerpoint_drawingml_ole_wmf {
        Some(ooxmlsdk_layout::render::emf_wmf::WmfConversionProfile {
          initial_system_font: None,
          ..OFFICE_REFERENCE_WMF_CONVERSION
        })
      } else {
        word_wmf_conversion_profile(options)
      },
      // DrawImage maps the WMF through its reference device. The fractional
      // source bounds and integer header determine the two far endpoints
      // independently of the number of samples in the allocated bitmap.
      image_reference: (powerpoint_wmf_picture || word_print_wmf)
        .then(|| wmf_picture_reference(image.metafile_fixed_output_profile)),
    },
    office: emfsdk_render::OfficePlayback {
      word_vector_pens: image.metafile_fixed_output_profile.is_word_emf_picture(),
      ..Default::default()
    },
  };
  super::image::MetafileRasterOptions {
    replay,
    excel_vml_control: image.metafile_fixed_output_profile
      == common::MetafileFixedOutputProfile::ExcelVmlControl,
    crop: crop.map(|(_, rect)| rect),
  }
}

pub(super) fn is_metafile_image(image: &ImageItem<'_>) -> bool {
  image.content_type.as_deref().is_some_and(|content_type| {
    let content_type = content_type.to_ascii_lowercase();
    content_type.contains("emf") || content_type.contains("wmf")
  }) || image.metafile_monochrome_dib_palette_override.is_some()
    || image.metafile_background_color.is_some()
    || image.metafile_external_header.is_some()
    || image.semantic_metafile_text
    || image.metafile_semantic_text_includes_raster_backdrop
    || ooxmlsdk_layout::render::emf_wmf::metafile_physical_size(
      &image.data,
      image.content_type.as_deref(),
    )
    .is_some()
}

/// GDI+ includes one more device pixel on each axis of Header.Frame. The
/// floating source determines the form size, the integer header its playback
/// rectangle. The recording device need not have square pixels.
#[derive(Clone, Copy)]
pub(super) struct EmfForm {
  bounds: emfsdk_render::MetafileImageBounds,
  pitch_pt: [f32; 2],
}

impl EmfForm {
  pub(super) fn new(
    image: &ImageItem<'_>,
    physical: emfsdk_render::MetafilePhysicalSize,
  ) -> Option<Self> {
    let bounds = emfsdk_render::metafile_image_bounds(&image.data)?;
    let pitch_pt = [
      physical.width_pt / (bounds.source[2] - 1.0),
      physical.height_pt / (bounds.source[3] - 1.0),
    ];
    pitch_pt
      .iter()
      .all(|pitch| pitch.is_finite() && *pitch > 0.0)
      .then_some(Self { bounds, pitch_pt })
  }

  pub(super) fn canvas_pt(self) -> [f32; 2] {
    std::array::from_fn(|i| self.bounds.pixels[i + 2] as f32 * self.pitch_pt[i])
  }

  pub(super) fn source_pt(self) -> [f32; 2] {
    std::array::from_fn(|i| self.bounds.source[i + 2] * self.pitch_pt[i])
  }

  pub(super) fn pixel_aspect(self) -> f32 {
    self.pitch_pt[0] / self.pitch_pt[1]
  }

  pub(super) fn printer_dot(self) -> [f32; 2] {
    self
      .pitch_pt
      .map(|pitch| units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI / pitch)
  }

  pub(super) fn viewport_scale(self) -> [f32; 2] {
    std::array::from_fn(|i| self.bounds.pixels[i + 2] as f32 / self.bounds.source[i + 2])
  }

  // Word's static OLE form records coordinates in thirtieths of a
  // reference pixel. LOGFONT height is realized vertically, then the
  // PDF font uses the horizontal pitch on both axes.
  pub(super) fn realize_word_text(
    self,
    run: &mut ooxmlsdk_layout::render::emf_wmf::MetafileTextRun,
  ) {
    const RECORD_UNITS_PER_PIXEL: f32 = 30.0;
    let [_, _, width, height] = self.bounds.pixels;
    let x_units = width as f32 * RECORD_UNITS_PER_PIXEL;
    let y_units = height as f32 * RECORD_UNITS_PER_PIXEL;
    run.x = (run.x * x_units).round() / x_units;
    run.y = (run.y * y_units).round() / y_units;
    if let Some(size) = &mut run.font_size {
      *size = (*size * y_units).round() / y_units * self.pixel_aspect();
    }
  }
}

/// The Excel Forms preview keeps the recording device's horizontal font
/// pitch on both axes. Its image and text coordinates use the full frame.
pub(super) fn excel_control_font_scale(image: &ImageItem<'_>) -> Option<[f32; 2]> {
  let physical = emfsdk_render::metafile_physical_size(&image.data, image.content_type.as_deref())?;
  let form = EmfForm::new(image, physical)?;
  let [_, _, width, height] = form.bounds.source;
  let vertical = form.pixel_aspect();
  let horizontal = (height / (height - 1.0)) / (width / (width - 1.0));
  Some([horizontal, vertical])
}

pub(super) fn native_paint_size(image: &ImageItem<'_>) -> Option<(f32, f32)> {
  if !image.metafile_native_size
    || image.metafile_background_color.is_some()
    || image.crop != ImageCrop::default()
  {
    return None;
  }
  let physical = ooxmlsdk_layout::render::emf_wmf::metafile_physical_size(
    &image.data,
    image.content_type.as_deref(),
  )?;
  let width_pixel_pt = physical.width_pt / physical.natural_width_px.max(1) as f32;
  let height_pixel_pt = physical.height_pt / physical.natural_height_px.max(1) as f32;
  ((image.width_pt - physical.width_pt).abs() <= width_pixel_pt
    && (image.height_pt - physical.height_pt).abs() <= height_pixel_pt)
    .then_some((physical.width_pt, physical.height_pt))
}

#[cfg(test)]
mod tests {
  use std::borrow::Cow;

  use super::*;

  fn test_image() -> ImageItem<'static> {
    ImageItem {
      font_bitmap: None,
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 72.0,
      height_pt: 36.0,
      crop: ImageCrop {
        left: 0.25,
        right: 0.25,
        ..ImageCrop::default()
      },
      clip_path: &[],
      rotation_deg: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      data: Cow::Borrowed(&[]),
      content_type: Some(Cow::Borrowed("image/emf")),
      blip_compression_state: common::BlipCompressionState::NotApplicable,
      metafile_monochrome_dib_palette_override: None,
      metafile_background_color: None,
      metafile_external_header: None,
      metafile_fixed_output_profile: common::MetafileFixedOutputProfile::Default,
      alt_text: None,
      hyperlink_url: None,
      semantic_metafile_text: false,
      metafile_semantic_text_includes_raster_backdrop: false,
      signature_line: None,
      metafile_native_size: true,
      metafile_drawing: None,
    }
  }

  #[test]
  fn word_pattern_uses_recording_units_before_page_placement() {
    let mut image = test_image();
    image.width_pt = 465.95;
    image.height_pt = 408.95;
    let form = RecordingForm::from_frame(
      &image,
      emfsdk_render::WmfControlFrame {
        logical_size: [9320, 8180],
        form_size_pixels: [907, 796],
        viewport_size_pixels: [906, 795],
        viewport_scale: [1.; 2],
      },
    )
    .word_pattern();
    assert_eq!(form.size, [466.67, 409.49]);
    assert_eq!(form.scale, [0.15429, 0.17583]);
    assert_eq!(
      form.placement([90.06, 138.41], 792.),
      [6.4715, -0.000000377, -0.000000094, 5.6799, 90.06, 244.64],
    );
  }

  #[test]
  fn wmf_tile_keeps_device_pitch_and_the_normalized_form_origin() {
    let mut image = test_image();
    image.x_pt = 90.06;
    image.y_pt = 161.11;
    let (origin, pitch) = wmf_pattern_geometry(&image, [443.05, 182.05], [862, 355]);
    assert_eq!(origin[0], image.x_pt);
    assert!((origin[1] - 161.11323).abs() < 0.00004);
    assert!((pitch[0] * 8.0 - 4.111857).abs() < 0.000002);
    assert!((pitch[1] * 8.0 - 4.102568).abs() < 0.000002);

    image.metafile_fixed_output_profile = common::MetafileFixedOutputProfile::PowerPointWmfPicture;
    let (origin, pitch) = wmf_pattern_geometry(&image, [443.05, 182.05], [862, 355]);
    assert_eq!(origin, [image.x_pt, image.y_pt]);
    assert!((pitch[0] * 8.0 - 4.116142).abs() < 0.000001);
    assert!((pitch[1] * 8.0 - 4.115486).abs() < 0.000001);
  }

  #[test]
  fn control_matrix_keeps_the_native_cross_terms_and_bottom_origin() {
    let mut image = test_image();
    image.x_pt = 128.;
    image.y_pt = 176.;
    image.width_pt = 24.576063;
    image.height_pt = 171.07607;
    let form = WmfVectorForm {
      viewport_pt: [16.971428, 118.28571],
      size_pt: [17.089, 118.06],
      scale: [4.2131, 0.60985],
      logical: [33, 228],
    };
    assert_eq!(
      form.placement(&image, 540.),
      [0.34133, -0.000000188, -0.000000188, 2.3761, 128., 192.92]
    );
    image.x_pt = 0.;
    assert_eq!(form.placement(&image, 540.)[2], 0.);
  }

  #[test]
  fn wmf_crop_rounds_the_two_signed_edges_on_the_visible_grid() {
    let margin = 20696. / 65536.;
    assert_eq!(wmf_crop_axis(72, 0., margin), Some((0, 106)));
    assert_eq!(wmf_crop_axis(72, margin, 0.), Some((33, 105)));
    assert_eq!(wmf_crop_axis(72, 0.25, 0.25), Some((36, 144)));
    assert_eq!(wmf_crop_axis(72, 0.5, 0.5), None);
  }

  #[test]
  fn emf_records_on_the_integral_viewport_before_scaling_the_form() {
    let source = [1569.986, 838.979];
    let size = [844.7877, 451.1667];
    let form = RecordingForm::from_emf_axes(source, [0.6; 2], size);
    let [x, y] = form.axes;
    assert_eq!(x.units_per_pixel, 24.);
    let [width, height] = form.recording_frame();
    let (left, span) = form.interval(0, 11. / (source[0] - 1.), 158. / (source[0] - 1.));
    assert!((left * width - 6.6).abs() < 0.0001);
    assert!((span * width - 94.875).abs() < 0.0001);
    let em = y.fraction(y.record(18. / (source[1] - 1.)), x.pitch);
    assert!((em * height - 10.825).abs() < 0.0001);
    let classic = RecordingForm::from_emf_axes(source, [0.5, 0.501], size);
    assert_eq!(classic.axes.map(|axis| axis.units_per_pixel), [21.; 2]);
  }

  #[test]
  fn wmf_object_records_glyph_origins_and_sizes_before_placement() {
    let x = RecordingAxis::new(0, 5216, 2304, 106.30, 1.0006748);
    let y = RecordingAxis::new(1, 1216, 2304, 24.85, 1.0022112);
    // Word's native form uses the inclusive device bounds and positions
    // measured from the lower left. The font pitch belongs to the x axis.
    assert_eq!((x.pixels, y.pixels), (318., 75.));
    let top = y.pixels - y.record(435.0 / 1216.0);
    assert_eq!(
      units::office_pdf_matrix_number((top * y.pitch) as f32),
      24.742
    );
    let em = y.record(384.0 / 1216.0);
    assert_eq!(
      units::office_pdf_matrix_number((em * x.pitch) as f32),
      12.201
    );
    assert_eq!(
      units::office_pdf_matrix_number((x.record(5048.0 / 5216.0) * x.pitch) as f32),
      158.45
    );
  }

  #[test]
  fn word_ole_form_uses_device_pitch_and_inclusive_playback_edges() {
    let mut image = test_image();
    let mut data = vec![0u8; 88];
    for (offset, value) in [
      (0, 1),
      (4, 88),
      (40, 0x464d4520),
      (32, 3035),
      (36, 526),
      (72, 115),
      (76, 20),
      (80, 30),
      (84, 5),
    ] {
      data[offset..offset + 4].copy_from_slice(&i32::to_le_bytes(value));
    }
    image.data = Cow::Owned(data);
    image.content_type = Some("image/x-emf".into());
    let physical =
      emfsdk_render::metafile_physical_size(&image.data, image.content_type.as_deref()).unwrap();
    let form = EmfForm::new(&image, physical).unwrap();
    let [width, height] = form.canvas_pt();
    let [sx, sy] = form.viewport_scale();
    // Native Word form dimensions, first italic baseline and em. The EMF
    // records in hundredths of a millimeter at a 96 dpi viewport.
    let mut run = ooxmlsdk_layout::render::emf_wmf::MetafileTextRun {
      text: "a".into(),
      x: 106.0 * 96.0 / 2540.0 / (form.bounds.source[2] - 1.0),
      y: 423.0 * 96.0 / 2540.0 / (form.bounds.source[3] - 1.0),
      font_width_scale: None,
      font_size: Some(422.0 * 96.0 / 2540.0 / (form.bounds.source[3] - 1.0)),
      rotation_degrees: 0.0,
      font_family: None,
      font_charset: 0,
      bold: false,
      italic: true,
      color: [0; 3],
      clip: None,
      width: None,
      advances: None,
    };
    form.realize_word_text(&mut run);
    assert!((width / sx - 86.771).abs() < 0.001);
    assert!((height / sy - 15.619).abs() < 0.001);
    assert!((run.x * width - 2.9825).abs() < 0.001);
    assert!((height / sy - run.y * height - 3.7606).abs() < 0.001);
    assert!((run.font_size.unwrap() * height - 12.325).abs() < 0.001);
  }

  #[test]
  fn floating_vml_metafile_clips_fractional_source_against_integer_header() {
    let mut data = vec![0_u8; 108];
    for (offset, value) in [
      (0, 1),
      (4, 108),
      (40, 0x464d4520),
      (44, 0x10000),
      (48, 108),
      (52, 1),
      (56, 1),
      (72, 1920),
      (76, 1080),
      (80, 480),
      (84, 260),
    ] {
      data[offset..offset + 4].copy_from_slice(&i32::to_le_bytes(value));
    }
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    // Native Office pairs vary independent fractional extents and both signs
    // of source origin. These are frame metadata, not a fitted scale factor.
    for (source, expected) in [
      ([0, 0, 2552, 1586], [70.56, 71.31, 77.19, 49.5]),
      ([0, 0, 2565, 1597], [70.56, 71.308, 77.25, 49.252]),
      ([0, 0, 2573, 1607], [70.56, 71.31, 77.25, 49.5]),
      ([-12, -12, 2553, 1585], [70.918, 71.676, 76.892, 49.134]),
      ([12, 12, 2577, 1609], [70.56, 71.314, 77.19, 48.886]),
      ([25, 25, 2590, 1622], [70.56, 71.306, 77.25, 49.224]),
    ] {
      for (index, value) in source.into_iter().enumerate() {
        data[24 + index * 4..28 + index * 4].copy_from_slice(&i32::to_le_bytes(value));
      }
      let mut image = test_image();
      image.data = Cow::Borrowed(&data);
      image.crop = ImageCrop::default();
      image.x_pt = 70.5;
      image.y_pt = 71.25;
      image.width_pt = 77.25;
      image.height_pt = 49.5;
      image.metafile_fixed_output_profile =
        common::MetafileFixedOutputProfile::WordFloatingVmlPicture;
      for quality in [PdfOptimizeFor::Screen, PdfOptimizeFor::Print] {
        options.optimize_for = quality;
        let actual = floating_vml_raster_frame(&image, &options).unwrap();
        for (a, e) in actual.into_iter().zip(expected) {
          assert!((a - e).abs() < 0.006, "source={source:?}: {actual:?}");
        }
      }
      image.rotation_deg = 20.0;
      assert!(floating_vml_raster_frame(&image, &options).is_none());
      image.rotation_deg = 0.0;
      image.metafile_fixed_output_profile = common::MetafileFixedOutputProfile::Default;
      assert!(floating_vml_raster_frame(&image, &options).is_none());
    }
  }

  #[test]
  fn word_inline_vml_paint_uses_printer_and_twip_edges() {
    let mut image = test_image();
    image.crop = ImageCrop::default();
    image.metafile_fixed_output_profile = common::MetafileFixedOutputProfile::WordInlineVmlPicture;
    image.width_pt = 68.25;
    image.height_pt = 38.25;
    image.y_pt = 56.699_997;
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    for (x, left, width) in [
      (72.0, 72.06, 68.30),
      (72.05, 72.06, 68.30),
      (72.1, 72.16, 68.30),
      (72.15, 72.16, 68.30),
      (72.2, 72.31, 68.25),
      (72.25, 72.31, 68.25),
      (72.3, 72.41, 68.30),
      (72.4, 72.41, 68.30),
      (72.5, 72.56, 68.25),
      (73.0, 73.01, 68.30),
      (73.25, 73.26, 68.30),
      (73.5, 73.61, 68.30),
      (80.0, 80.11, 68.25),
      (85.05, 85.16, 68.25),
    ] {
      image.x_pt = x;
      let painted = fixed_output_paint_image(&image, &options).unwrap();
      assert!(
        (painted.x_pt - left).abs() < 0.0001,
        "x={x}: {}",
        painted.x_pt
      );
      assert!((painted.width_pt - width).abs() < 0.0001);
      assert!((painted.y_pt - 56.71).abs() < 0.0001);
      assert!((painted.height_pt - 38.25).abs() < 0.0001);
      assert_eq!(image.width_pt, 68.25);
    }
    image.y_pt = 430.24567;
    let painted = fixed_output_paint_image(&image, &options).unwrap();
    assert!((painted.y_pt - 430.26).abs() < 0.0001);
    assert!((painted.height_pt - 38.30).abs() < 0.0001);
    image.metafile_fixed_output_profile = common::MetafileFixedOutputProfile::Default;
    assert!(fixed_output_paint_image(&image, &options).is_none());
    image.metafile_fixed_output_profile = common::MetafileFixedOutputProfile::WordInlineVmlPicture;
    image.rotation_deg = 30.0;
    assert!(fixed_output_paint_image(&image, &options).is_none());
    image.rotation_deg = 0.0;
    assert!(fixed_output_paint_image(&image, &PdfOptions::default()).is_none());
  }

  #[test]
  fn word_print_wmf_uses_the_painted_extent_and_selected_system_font() {
    let mut image = test_image();
    image.crop = ImageCrop::default();
    image.metafile_fixed_output_profile = common::MetafileFixedOutputProfile::WordInlineVmlPicture;
    image.x_pt = 56.15;
    image.width_pt = 140.0;
    image.content_type = Some(Cow::Borrowed("image/wmf"));
    // A standard WMF header with a single META_EOF.
    image.data = Cow::Owned(
      [1_u16, 9, 0x0300, 12, 0, 0, 3, 0, 0, 3, 0, 0]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect(),
    );
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    let raster = render_options_for_image(&image, &options);
    assert_eq!(raster.target_width_px, Some(389));
    assert!(raster.wmf.image_reference.is_some());
    assert!(raster.transparent_background);
    let mut font = raster
      .wmf
      .conversion_profile
      .unwrap()
      .initial_system_font
      .unwrap();
    assert_eq!(
      (font.conversion_height_px, font.playback_height_px),
      (20, 16)
    );
    font.playback_height_px = 20;
    options.word_wmf_system_font = Some(font);
    assert_eq!(
      render_options_for_image(&image, &options)
        .wmf
        .conversion_profile
        .unwrap()
        .initial_system_font,
      Some(font)
    );
  }

  #[test]
  fn word_inline_vml_screen_raster_uses_painted_extent() {
    let mut image = test_image();
    image.crop = ImageCrop::default();
    image.metafile_fixed_output_profile = common::MetafileFixedOutputProfile::WordInlineVmlPicture;
    image.x_pt = 85.05;
    image.y_pt = 430.245_67;
    image.width_pt = 54.0;
    image.height_pt = 38.25;
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    options.optimize_for = PdfOptimizeFor::Screen;

    let painted = fixed_output_paint_image(&image, &options).unwrap();
    assert!((painted.height_pt - 38.3).abs() < 0.0001);
    let raster = render_options_for_image(&image, &options);
    assert_eq!(raster.target_width_px, Some(71));
    assert_eq!(raster.target_height_px, Some(51));
    assert_eq!(raster.device.width_px, Some(70));
    assert_eq!(raster.device.height_px, Some(50));
    assert_eq!(raster.device.text_width_px, Some(71));
    assert_eq!(raster.device.text_height_px, Some(51));
  }

  #[test]
  fn word_emf_preview_keeps_source_mapping_separate_from_paint_and_allocation() {
    let mut data = vec![0_u8; 108];
    for (offset, value) in [
      (0, 1),
      (4, 108),
      (32, 2565),
      (36, 1552),
      (40, 0x464d4520),
      (44, 0x10000),
      (48, 108),
      (52, 1),
      (56, 1),
      (72, 1280),
      (76, 1024),
      (80, 320),
      (84, 240),
    ] {
      data[offset..offset + 4].copy_from_slice(&i32::to_le_bytes(value));
    }
    let mut image = test_image();
    image.data = Cow::Owned(data);
    image.crop = ImageCrop::default();
    image.x_pt = 118.43;
    image.y_pt = 223.45;
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    // Native Print RGB/alpha and Screen alpha agree across three sizes and
    // all three hosts. X's fractional extent is below the integer header;
    // Y's is above it. Their independent endpoints prohibit a fixed +/-1.
    for profile in [
      common::MetafileFixedOutputProfile::Default,
      common::MetafileFixedOutputProfile::WordInlineVmlPicture,
    ] {
      image.metafile_fixed_output_profile = profile;
      for (width, height, print, screen) in [
        (54.9, 32.65, (152, 90), (73, 43)),
        (73.2, 43.55, (203, 120), (97, 58)),
        (91.55, 54.5, (254, 151), (122, 72)),
      ] {
        image.width_pt = width;
        image.height_pt = height;
        for (quality, (w, h)) in [
          (PdfOptimizeFor::Print, print),
          (PdfOptimizeFor::Screen, screen),
        ] {
          options.optimize_for = quality;
          let raster = render_options_for_image(&image, &options);
          assert!(raster.transparent_background);
          assert_eq!(
            (raster.target_width_px, raster.target_height_px),
            (Some(w), Some(h))
          );
          assert_eq!(
            (raster.device.width_px, raster.device.height_px),
            (Some(w - 1), Some(h))
          );
          assert_eq!(raster.device.text_width_px, raster.device.width_px);
          assert_eq!(raster.device.text_height_px, raster.device.height_px);
          assert_eq!(
            raster.device.monochrome_text_width_px,
            raster.device.width_px
          );
          let painted = inline_raster_paint_image(&image, &options).unwrap();
          let host = fixed_output_paint_image(&image, &options).unwrap_or_else(|| image.clone());
          assert_eq!(painted.x_pt, host.x_pt);
          assert_eq!(painted.y_pt, host.y_pt);
          assert_eq!(painted.width_pt, host.width_pt);
          assert!((painted.height_pt / host.height_pt - 0.9967472).abs() < 0.000001);
          assert!(!painted.metafile_native_size);
          assert_eq!(image.width_pt, width);
          assert_eq!(image.height_pt, height);
        }
      }
    }
    image.metafile_fixed_output_profile = common::MetafileFixedOutputProfile::Default;
    // PowerPoint shares Word's clipped source for Print, including
    // the exclusive X endpoint. Excel uses the entire default canvas.
    for (kind, playback_width) in [(PdfDocumentKind::Pptx, 253), (PdfDocumentKind::Xlsx, 254)] {
      options.images.optimization_policy =
        PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(kind);
      options.optimize_for = PdfOptimizeFor::Screen;
      assert!(inline_raster_paint_image(&image, &options).is_none());
      options.optimize_for = PdfOptimizeFor::Print;
      let painted = inline_raster_paint_image(&image, &options);
      if kind == PdfDocumentKind::Pptx {
        let frame = painted.unwrap();
        assert_eq!(frame.width_pt, image.width_pt);
        assert!((frame.height_pt / image.height_pt - 0.9967472).abs() < 0.000001);
      } else {
        assert!(painted.is_none());
      }
      let raster = render_options_for_image(&image, &options);
      assert_eq!(
        (raster.target_width_px, raster.target_height_px),
        (Some(254), Some(151))
      );
      assert_eq!(
        (raster.device.width_px, raster.device.height_px),
        (Some(playback_width), Some(151))
      );
    }
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    image.flip_horizontal = true;
    assert!(inline_raster_paint_image(&image, &options).is_none());
    image.flip_horizontal = false;
    image.metafile_semantic_text_includes_raster_backdrop = true;
    assert!(inline_raster_paint_image(&image, &options).is_none());
  }

  #[test]
  fn word_screen_emf_playback_retains_the_outer_endpoint() {
    let mut image = test_image();
    image.crop = ImageCrop::default();
    let mut data = vec![0_u8; 88];
    data[..4].copy_from_slice(&1_u32.to_le_bytes());
    data[4..8].copy_from_slice(&88_u32.to_le_bytes());
    data[40..44].copy_from_slice(&emfsdk::emf::EMF_SIGNATURE.to_le_bytes());
    for offset in [32, 36] {
      data[offset..offset + 4].copy_from_slice(&2002_i32.to_le_bytes());
    }
    for offset in [72, 76] {
      data[offset..offset + 4].copy_from_slice(&76_i32.to_le_bytes());
    }
    for offset in [80, 84] {
      data[offset..offset + 4].copy_from_slice(&20_i32.to_le_bytes());
    }
    image.data = Cow::Owned(data);
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    options.optimize_for = PdfOptimizeFor::Screen;
    // Native Office DrawingML/VML derivatives and independent GDI+ replay:
    // N color samples, with logical endpoints spanning N device units.
    for (size, pixels) in [(44.25, 58), (56.8, 75), (80.5, 107)] {
      image.width_pt = size;
      image.height_pt = size;
      let raster = render_options_for_image(&image, &options);
      assert_eq!(raster.target_width_px, Some(pixels));
      assert_eq!(raster.target_height_px, Some(pixels));
      assert_eq!(raster.device.width_px, Some(pixels));
      assert_eq!(raster.device.height_px, Some(pixels));
    }
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    let powerpoint = render_options_for_image(&image, &options);
    assert_eq!(powerpoint.target_width_px, Some(107));
    assert_eq!(powerpoint.device.width_px, Some(106));
  }

  #[test]
  fn word_screen_emf_maps_fractional_source_to_integer_preview() {
    let mut image = test_image();
    image.crop = ImageCrop::default();
    image.width_pt = 56.8;
    image.height_pt = 56.8;
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Docx);
    options.optimize_for = PdfOptimizeFor::Screen;
    // Eight native Office variants agree pixel-for-pixel with source-header
    // GDI+ replay. The two mixed axes prohibit treating N/N-1 as a file flag.
    for (frame, playback) in [
      ([7610, 7610], [75, 75]),
      ([7630, 7630], [75, 75]),
      ([7649, 7649], [75, 75]),
      ([7650, 7650], [75, 75]),
      ([7670, 7670], [74, 74]),
      ([7690, 7690], [74, 74]),
      ([7630, 7670], [75, 74]),
      ([7670, 7630], [74, 75]),
    ] {
      let mut data = vec![0_u8; 88];
      data[..4].copy_from_slice(&1_u32.to_le_bytes());
      data[4..8].copy_from_slice(&88_u32.to_le_bytes());
      data[40..44].copy_from_slice(&emfsdk::emf::EMF_SIGNATURE.to_le_bytes());
      for (axis, extent) in frame.into_iter().enumerate() {
        data[32 + axis * 4..36 + axis * 4].copy_from_slice(&i32::to_le_bytes(extent));
      }
      for offset in [72, 76, 80, 84] {
        data[offset..offset + 4].copy_from_slice(&1000_i32.to_le_bytes());
      }
      image.data = Cow::Owned(data);
      let raster = render_options_for_image(&image, &options);
      assert_eq!(
        (raster.target_width_px, raster.target_height_px),
        (Some(75), Some(75))
      );
      assert_eq!(
        (raster.device.width_px, raster.device.height_px),
        (Some(playback[0]), Some(playback[1]))
      );
      assert_eq!(raster.device.text_width_px, raster.device.width_px);
      assert_eq!(raster.device.text_height_px, raster.device.height_px);
    }
  }

  #[test]
  fn excel_vml_emf_uses_the_header_endpoints_at_both_qualities() {
    let mut data = vec![0_u8; 88];
    for (offset, value) in [
      (0, 1),
      (4, 88),
      (32, 1323),
      (36, 1349),
      (40, 0x464d4520),
      (72, 1024),
      (76, 764),
      (80, 320),
      (84, 240),
    ] {
      data[offset..offset + 4].copy_from_slice(&i32::to_le_bytes(value));
    }
    let mut image = test_image();
    image.data = Cow::Owned(data);
    image.crop = ImageCrop::default();
    image.width_pt = 14.82;
    image.height_pt = 26.82;
    image.metafile_fixed_output_profile = common::MetafileFixedOutputProfile::ExcelVmlPicture;
    let mut options = PdfOptions::default();
    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx);
    for (quality, width, height) in [
      (PdfOptimizeFor::Print, 41, 74),
      (PdfOptimizeFor::Screen, 19, 35),
    ] {
      options.optimize_for = quality;
      let raster = render_options_for_image(&image, &options);
      assert!(raster.transparent_background);
      assert_eq!(raster.target_width_px, Some(width));
      assert_eq!(raster.target_height_px, Some(height));
      assert_eq!(raster.device.width_px, Some(width));
      assert_eq!(raster.device.height_px, Some(height - 1));
      assert_eq!(raster.device.text_height_px, raster.device.height_px);
      assert_eq!(
        raster.device.monochrome_text_height_px,
        raster.device.height_px
      );
      let paint = inline_raster_paint_image(&image, &options).unwrap();
      assert!((paint.width_pt - 14.705).abs() < 0.001);
      assert_eq!(paint.height_pt, image.height_pt);
    }
  }

  #[test]
  fn metafile_raster_size_preserves_every_office_fixed_output_profile() {
    let image = test_image();
    let fixed_output = render_options_for_image(&image, &PdfOptions::default());
    assert_eq!(fixed_output.target_width_px, Some(400));
    assert_eq!(fixed_output.target_height_px, Some(100));
    assert_eq!(fixed_output.device.width_px, Some(400));
    assert_eq!(fixed_output.device.height_px, Some(100));
    assert_eq!(fixed_output.device.font_smoothing_contrast, None);
    assert!(!fixed_output.transparent_background);

    let mut options = PdfOptions::default();
    options.images.reduce_resolution = true;
    let reduced = render_options_for_image(&image, &options);
    assert_eq!(reduced.target_width_px, Some(400));
    assert_eq!(reduced.target_height_px, Some(100));

    options.images.max_resolution_dpi = Some(96);
    let low_ceiling = render_options_for_image(&image, &options);
    assert_eq!(low_ceiling.target_width_px, Some(192));
    assert_eq!(low_ceiling.target_height_px, Some(48));
    assert_eq!(low_ceiling.device.width_px, Some(192));
    assert_eq!(low_ceiling.device.height_px, Some(48));

    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Pptx);
    options.optimize_for = PdfOptimizeFor::Screen;
    let powerpoint_screen = render_options_for_image(&image, &options);
    assert_eq!(powerpoint_screen.target_width_px, Some(191));
    assert_eq!(powerpoint_screen.target_height_px, Some(47));
    assert_eq!(powerpoint_screen.device.width_px, Some(190));
    assert_eq!(powerpoint_screen.device.height_px, Some(46));
    assert_eq!(powerpoint_screen.device.font_smoothing_contrast, Some(1200));
    assert!(powerpoint_screen.transparent_background);
    assert!(!powerpoint_screen.filter_high_frequency_pattern_brushes);

    let mut full_slide = image.clone();
    full_slide.width_pt = 720.0;
    full_slide.height_pt = 540.0;
    full_slide.crop = ImageCrop::default();
    let full_slide = render_options_for_image(&full_slide, &options);
    assert_eq!(full_slide.target_width_px, Some(959));
    assert_eq!(full_slide.target_height_px, Some(719));
    assert_eq!(full_slide.device.width_px, Some(958));
    assert_eq!(full_slide.device.height_px, Some(718));

    options.optimize_for = PdfOptimizeFor::Print;
    let powerpoint_print = render_options_for_image(&image, &options);
    assert_eq!(powerpoint_print.target_width_px, Some(400));
    assert_eq!(powerpoint_print.target_height_px, Some(100));
    assert_eq!(powerpoint_print.device.font_smoothing_contrast, Some(1200));
    assert!(!powerpoint_print.transparent_background);
    assert!(powerpoint_print.filter_high_frequency_pattern_brushes);

    options.images.optimization_policy =
      PdfImageOptimizationPolicy::MicrosoftOfficeFixedOutput(PdfDocumentKind::Xlsx);
    options.optimize_for = PdfOptimizeFor::Screen;
    let excel_screen = render_options_for_image(&image, &options);
    assert_eq!(excel_screen.target_width_px, Some(400));
    assert_eq!(excel_screen.target_height_px, Some(100));
    assert_eq!(excel_screen.device.width_px, Some(400));
    assert_eq!(excel_screen.device.height_px, Some(100));

    let mut excel_vml = image.clone();
    excel_vml.metafile_fixed_output_profile = common::MetafileFixedOutputProfile::ExcelVmlPicture;
    let excel_vml = render_options_for_image(&excel_vml, &options);
    assert_eq!(excel_vml.target_width_px, Some(192));
    assert_eq!(excel_vml.target_height_px, Some(48));
    assert_eq!(excel_vml.device.text_width_px, Some(193));
    assert_eq!(excel_vml.device.monochrome_text_width_px, Some(192));

    let mut vml = image;
    vml.width_pt = 77.25;
    vml.height_pt = 49.5;
    vml.crop = ImageCrop::default();
    vml.metafile_background_color = Some([255, 0, 0]);
    let vml_options = render_options_for_image(&vml, &PdfOptions::default());
    assert_eq!(vml_options.target_width_px, Some(214));
    assert_eq!(vml_options.target_height_px, Some(137));
    assert!(vml_options.transparent_background);

    vml.width_pt = 14.76;
    vml.height_pt = 26.76;
    let printer_grid = render_options_for_image(&vml, &PdfOptions::default());
    assert_eq!(printer_grid.target_width_px, Some(41));
    assert_eq!(printer_grid.target_height_px, Some(74));

    vml.width_pt = 14.759;
    let below_grid = render_options_for_image(&vml, &PdfOptions::default());
    assert_eq!(below_grid.target_width_px, Some(40));
  }
}
