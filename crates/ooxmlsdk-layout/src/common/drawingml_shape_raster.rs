use image::{
  GrayImage, RgbaImage,
  imageops::{FilterType, replace},
};
use kurbo::{
  Affine, BezPath, Cap as KurboCap, Join as KurboJoin, Point as KurboPoint, Shape as KurboShape,
  Stroke as KurboStroke, StrokeOpts, stroke as expand_stroke,
};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk_render::{
  coverage::{FillRule, empty_mask, point_sample_mask},
  raster::{
    AlphaColor, ColorStop, Extend, Gradient, ImageQuality, InterpolationAlphaSpace, RasterPaint,
    Surface, associate, bezier as raster_outline, path_coverage,
  },
};
use skrifa::{
  FontRef, GlyphId, MetadataProvider,
  instance::{LocationRef, Size},
  outline::{DrawSettings, HintingInstance, HintingOptions, OutlinePen, SmoothMode, Target},
  raw::TableProvider,
};
use tiny_skia_path::{
  LineCap, LineJoin, Path, PathBuilder, PathStroker, Point as SkPoint, Rect as SkRect,
  Stroke as SkStroke, StrokeDash, Transform as SkTransform,
};

use super::{
  Color, DisplayItem, Fill, GradientFill, ImageItem, LineItem, PathCommand, PathItem, PatternFill,
  Point, Pt, Rect, RectItem, Stroke, StrokeAlignment, TextRun,
};
use crate::text_metrics::TextMetrics;

mod bicubic;
mod fant;

const MAX_EFFECT_RASTER_PIXELS: f32 = 250_000.0;
// Fixed-format effects are output surfaces, not low-cost previews. Keep their
// resource guard separate from the optional supersampling/preview budget.
const MAX_FIXED_OUTPUT_EFFECT_RASTER_PIXELS: f32 = 16_000_000.0;
const MAX_NATIVE_SOURCE_PIXELS: u64 = 16_000_000;
const MAX_EFFECT_PIXELS_PER_POINT: f32 = 2.0;
const OFFICE_SHAPE_GLOW_MAX_REFERENCE_RADIUS_PX: f32 = 16.0;
const OFFICE_ANTIALIAS_8X4_HORIZONTAL_SAMPLES: u32 = 8;
const OFFICE_ANTIALIAS_8X4_VERTICAL_SAMPLES: u32 = 4;

/// Checks actual storage independently of the density policy's minimum tier.
pub(crate) fn fixed_output_effect_raster_size_fits(width: u32, height: u32) -> bool {
  u64::from(width) * u64::from(height) <= MAX_FIXED_OUTPUT_EFFECT_RASTER_PIXELS as u64
}

pub(crate) fn office_inner_shadow_overlay(
  casters: &[DisplayItem<'static>],
  bounds: kurbo::Rect,
  overlay: &super::drawingml_image_effects::ImageEffectContainer,
  density: f32,
  points_per_css_pixel: f32,
) -> Option<(RgbaImage, Rect)> {
  use super::drawingml_image_effects::{
    EffectRasterScale, ImageEffectContentBounds,
    apply_container_to_padded_image_with_sources_on_raster,
  };

  let guard = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
  let x = fixed_output_effect_axis(bounds.x0 as f32, bounds.x1 as f32, guard, density)?;
  let y = fixed_output_effect_axis(bounds.y0 as f32, bounds.y1 as f32, guard, density)?;
  if !fixed_output_effect_raster_size_fits(x.pixels, y.pixels) {
    return None;
  }
  let antialiasing = if fixed_output_effect_raster_size_fits(
    x.pixels
      .saturating_mul(OFFICE_ANTIALIAS_8X4_HORIZONTAL_SAMPLES),
    y.pixels
      .saturating_mul(OFFICE_ANTIALIAS_8X4_VERTICAL_SAMPLES),
  ) {
    RasterPrimitiveAntialiasing::OfficeAntiAlias8x4PixelOffsetHalf
  } else {
    RasterPrimitiveAntialiasing::PerPrimitive
  };
  let mut pixels = rasterize_vector_items_at_mapping(
    casters,
    PageToRasterMapping {
      width_px: x.pixels,
      height_px: y.pixels,
      scale_x: x.scale,
      scale_y: y.scale,
      translate_x: -x.near * x.scale,
      translate_y: -y.near * y.scale,
      text_hinting: None,
    },
    antialiasing,
  )?;
  apply_container_to_padded_image_with_sources_on_raster(
    &mut pixels,
    overlay,
    ImageEffectContentBounds {
      left_px: (bounds.x0 as f32 - x.near) / points_per_css_pixel,
      top_px: (bounds.y0 as f32 - y.near) / points_per_css_pixel,
      width_px: bounds.width() as f32 / points_per_css_pixel,
      height_px: bounds.height() as f32 / points_per_css_pixel,
    }
    .into(),
    Default::default(),
    EffectRasterScale {
      x: x.scale * points_per_css_pixel,
      y: y.scale * points_per_css_pixel,
    },
  )?;
  associate_effect_rgb_with_black_matte(&mut pixels);
  let bounds = crate::model::common_rect(x.near, y.near, x.display_span, y.display_span);
  Some((pixels, bounds))
}

pub(crate) struct FixedOutputEffectAxis {
  pub(crate) near: f32,
  pub(crate) pixels: u32,
  pub(crate) scale: f32,
  pub(crate) display_span: f32,
}

pub(crate) fn fixed_output_effect_axis(
  near: f32,
  far: f32,
  guard: f32,
  density: f32,
) -> Option<FixedOutputEffectAxis> {
  let snap = crate::units::quantize_points_to_office_print_grid;
  let near = snap(near) - guard;
  let span = snap(far) + guard - near;
  let pixels = (span * density).round() as u32;
  (pixels > 0).then(|| {
    let scale = pixels as f32 / span;
    FixedOutputEffectAxis {
      near,
      pixels,
      scale,
      display_span: span - 0.5 / scale,
    }
  })
}

/// Keep the effect surface's associated RGB alongside its independent alpha.
pub(crate) fn associate_effect_rgb_with_black_matte(image: &mut RgbaImage) {
  for pixel in image.pixels_mut() {
    let alpha = u16::from(pixel.0[3]);
    for channel in &mut pixel.0[..3] {
      *channel = (u16::from(*channel) * alpha / 255) as u8;
    }
  }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct FixedOutputMetafileEffectRaster {
  pub(crate) printer_size: [u32; 2],
  output_scale: f32,
  classic_emf_hairline_coverage: Option<u8>,
}

pub(crate) const EXCEL_EFFECT_HAIRLINE_COVERAGE: u8 = 124;

impl FixedOutputMetafileEffectRaster {
  pub(crate) fn new(extents_pt: [f32; 2], raster_dpi: f32) -> Option<Self> {
    let printer_dpi = crate::units::OFFICE_FIXED_OUTPUT_DPI;
    let printer_size = extents_pt.map(|extent| {
      (extent * printer_dpi / crate::units::POINTS_PER_INCH)
        .round()
        .max(1.0) as u32
    });
    Self::from_printer_size(printer_size, raster_dpi)
  }

  pub(crate) fn from_printer_size(printer_size: [u32; 2], raster_dpi: f32) -> Option<Self> {
    (u64::from(printer_size[0]) * u64::from(printer_size[1]) <= 16_777_216).then(|| Self {
      printer_size,
      output_scale: raster_dpi / crate::units::OFFICE_FIXED_OUTPUT_DPI,
      classic_emf_hairline_coverage: None,
    })
  }

  pub(crate) fn render(
    self,
    data: &[u8],
    content_type: Option<&str>,
    apply: impl FnOnce(&mut RgbaImage),
  ) -> Option<Vec<u8>> {
    let bitmap = if self.classic_emf_hairline_coverage.is_some() {
      self.emf_bitmap_surface(data)
    } else {
      let options = Self::wmf_effect_options(self.printer_render_options());
      emfsdk_render::extract_wmf_effect_bitmap_picture(data, options)
        .and_then(|picture| Self::bitmap_surface(self.printer_size, &picture))
    };
    if let Some(mut image) = bitmap {
      apply(&mut image);
      let [w, h] = self.printer_size.map(|dots| {
        (dots as f32 * self.output_scale)
          .next_down()
          .floor()
          .max(1.) as u32
      });
      let mut output = resize_printer_bitmap(image, (w, h));
      associate_effect_rgb_with_black_matte(&mut output);
      return super::drawingml_image_effects::encode_effect_png(&output);
    }
    self.encode_vector_effect(self.render_effect_samples(data, content_type)?, apply)
  }

  pub(crate) fn render_excel_control(
    self,
    data: &[u8],
    content_type: Option<&str>,
    apply: impl FnOnce(&mut RgbaImage),
  ) -> Option<Vec<u8>> {
    // Excel replays through the last printer coordinate on each axis.
    // The bitmap still includes the last dot. Keep the uncovered right
    // and bottom edges for the reduction of both color and opacity.
    let size = self.effect_size();
    let mut options = self.effect_options(size);
    let [w, h] = size.map(|n| n.saturating_sub(1).max(1));
    options.device.width_px = Some(w);
    options.device.height_px = Some(h);
    self.encode_vector_effect(Self::replay(data, content_type, options)?, apply)
  }

  fn encode_vector_effect(
    self,
    mut image: RgbaImage,
    apply: impl FnOnce(&mut RgbaImage),
  ) -> Option<Vec<u8>> {
    apply(&mut image);
    let horizontal_endpoint = if self.classic_emf_hairline_coverage.is_some() {
      0.5
    } else {
      0.0
    };
    let [width, height] = [
      self.printer_size[0] as f32 - horizontal_endpoint,
      self.printer_size[1] as f32,
    ]
    .map(|dots| (dots * self.output_scale).floor().max(1.0) as u32);
    let mut image = resize_premultiplied_rgba_area(&image, width, height);
    associate_effect_rgb_with_black_matte(&mut image);
    super::drawingml_image_effects::encode_effect_png(&image)
  }

  fn emf_bitmap_surface(self, data: &[u8]) -> Option<RgbaImage> {
    use emfsdk_render::{MetafilePictureLayer, extract_word_emf_picture_layers};

    // Like floating Word pictures, the Excel effect surface maps a
    // StretchDIBits record against the physical EMF frame. Leave mixed
    // vector and bitmap recordings to the complete interpreter.
    let layers = extract_word_emf_picture_layers(data, Default::default()).ok()??;
    let [MetafilePictureLayer::Bitmap(picture)] = layers.as_slice() else {
      return None;
    };
    Self::bitmap_surface(self.printer_size, picture)
  }

  fn bitmap_surface(
    [w, h]: [u32; 2],
    picture: &emfsdk_render::MetafileBitmapPicture,
  ) -> Option<RgbaImage> {
    use ooxmlsdk_render::gdiplus_resample::gdiplus_bilinear_rgba_window;

    let bitmap = &picture.bitmap;
    if bitmap.flip_horizontal || bitmap.flip_vertical || picture.half_pixel_offset {
      return None;
    }
    if w < 2 || h < 2 {
      return None;
    }
    let source = image::load_from_memory(&bitmap.data).ok()?.into_rgba8();
    // GDI+ plays to the last printer dot. Sample the source at the
    // mapped pixel center before applying a second, output-DPI filter.
    let axis = |dots: u32, start: f32, extent: f32, pixels: u32| {
      let scale = (dots - 1) as f32;
      let first = start * scale;
      let span = extent * scale;
      let step = pixels as f32 / span;
      ((0.5 - first) * step, step, first, first + span)
    };
    let (x, sx, left, right) = axis(w, bitmap.x, bitmap.width, source.width());
    let (y, sy, top, bottom) = axis(h, bitmap.y, bitmap.height, source.height());
    let mut surface = gdiplus_bilinear_rgba_window(&source, (w, h), [x, y], [sx, sy]);
    let coverage = |index: u32, near: f32, far: f32| {
      (far.min(index as f32 + 1.) - near.max(index as f32)).clamp(0., 1.)
    };
    for (i, j, pixel) in surface.enumerate_pixels_mut() {
      pixel[3] = (255. * coverage(i, left, right) * coverage(j, top, bottom)).round() as u8;
    }
    Some(surface)
  }

  pub(crate) fn render_effect_samples(
    self,
    data: &[u8],
    content_type: Option<&str>,
  ) -> Option<RgbaImage> {
    self.render_samples(data, content_type, self.effect_size())
  }

  fn effect_size(self) -> [u32; 2] {
    let longest = self.printer_size[0].max(self.printer_size[1]);
    let scale = if self.classic_emf_hairline_coverage.is_some() && longest > 1536 {
      1536.0 / longest as f32
    } else {
      1.0
    };
    self
      .printer_size
      .map(|dots| (dots as f32 * scale).round().max(1.0) as u32)
  }

  pub(crate) fn render_printer_samples(
    self,
    data: &[u8],
    content_type: Option<&str>,
  ) -> Option<RgbaImage> {
    self.render_samples(data, content_type, self.printer_size)
  }

  fn render_samples(
    self,
    data: &[u8],
    content_type: Option<&str>,
    size: [u32; 2],
  ) -> Option<RgbaImage> {
    let options = self.effect_options(size);
    let wmf_options = Self::wmf_effect_options(options);
    emfsdk_render::extract_wmf_effect_vector_scene(data, wmf_options, size)
      .ok()
      .flatten()
      .and_then(|(scene, playback_scale)| {
        rasterize_metafile_effect_vector_scene(scene, size, playback_scale)
      })
      .or_else(|| Self::replay(data, content_type, options))
  }

  fn replay(
    data: &[u8],
    content_type: Option<&str>,
    options: emfsdk_render::RenderOptions,
  ) -> Option<RgbaImage> {
    let dib = emfsdk_render::render_metafile(data, content_type, options).ok()??;
    Some(dib.into_image().ok()?.into_rgba8())
  }

  fn effect_options(self, size: [u32; 2]) -> emfsdk_render::RenderOptions {
    // Office applies the effect to the transparent printer DIB before
    // reducing associated RGB and coverage together for PDF storage.
    self.render_options(
      size,
      Some(emfsdk_render::ClassicEmfAntialiasing::EffectBitmap),
    )
  }

  fn wmf_effect_options(options: emfsdk_render::RenderOptions) -> emfsdk_render::RenderOptions {
    emfsdk_render::RenderOptions {
      wmf: emfsdk_render::WmfOptions {
        conversion_profile: Some(emfsdk_render::WmfConversionProfile {
          initial_system_font: None,
          ..crate::render::emf_wmf::OFFICE_REFERENCE_WMF_CONVERSION
        }),
        ..options.wmf
      },
      ..options
    }
  }

  fn printer_render_options(self) -> emfsdk_render::RenderOptions {
    self.render_options(self.printer_size, None)
  }

  fn render_options(
    self,
    [width, height]: [u32; 2],
    bitmap_policy: Option<emfsdk_render::ClassicEmfAntialiasing>,
  ) -> emfsdk_render::RenderOptions {
    use emfsdk_render::ClassicEmfAntialiasing;
    let classic_emf_antialiasing = self.classic_emf_hairline_coverage.map(|hairline_coverage| {
      bitmap_policy.unwrap_or(ClassicEmfAntialiasing::Printer {
        printer_dpi: crate::units::OFFICE_FIXED_OUTPUT_DPI as u32,
        hairline_coverage,
      })
    });
    emfsdk_render::RenderOptions {
      target_width_px: Some(width),
      target_height_px: Some(height),
      max_pixels: Some(width * height),
      transparent_background: true,
      device: emfsdk_render::PlaybackDevice {
        font_smoothing_contrast: (classic_emf_antialiasing
          == Some(ClassicEmfAntialiasing::EffectBitmap))
        .then_some(1200),
        ..Default::default()
      },
      office: emfsdk_render::OfficePlayback {
        classic_emf_antialiasing,
        ..Default::default()
      },
      ..Default::default()
    }
  }

  pub(crate) fn with_classic_emf_antialiasing(mut self, hairline_coverage: u8) -> Self {
    self.classic_emf_hairline_coverage = Some(hairline_coverage);
    self
  }
}

pub(crate) fn rasterize_metafile_effect_vector_scene(
  scene: emfsdk_render::MetafileVectorScene,
  [width, height]: [u32; 2],
  [scale_x, scale_y]: [f32; 2],
) -> Option<RgbaImage> {
  use emfsdk_render::MetafileVectorFillRule;
  use image::Pixel as _;

  let mut image = RgbaImage::new(width, height);
  for fill in scene.fills {
    if fill.fill_rule != MetafileVectorFillRule::Alternate {
      return None;
    }
    let mut path = kurbo::BezPath::new();
    let device = |point: &emfsdk_render::MetafileVectorPoint| {
      (f64::from(point.x * scale_x), f64::from(point.y * scale_y))
    };
    for subpath in fill.subpaths {
      if let Some((first, rest)) = subpath.split_first() {
        path.move_to(device(first));
        for point in rest {
          path.line_to(device(point));
        }
        path.close_path();
      }
    }
    let mask = super::drawingml_mil_raster::rasterize_even_odd_8x4_path(&path, width, height, 255)?;
    let [r, g, b] = fill.color;
    for (pixel, alpha) in image.pixels_mut().zip(mask) {
      if alpha != 0 {
        pixel.blend(&image::Rgba([r, g, b, alpha]));
      }
    }
  }
  Some(image)
}

/// Selects Office's fixed-output working density for a simple shape glow.
///
/// Office evaluates the authored radius against a 200-DPI reference surface,
/// then chooses the smallest integer divisor that keeps the radius at or
/// below 16 reference pixels. The divisor is applied to the configured output
/// density, so Print and Screen keep the same tier boundaries while producing
/// different bitmap densities.
pub(crate) fn office_simple_glow_pixels_per_point(output_dpi: f32, radius_pt: f32) -> f32 {
  let reference_radius_px = radius_pt.max(0.0) * crate::units::OFFICE_FIXED_OUTPUT_RASTER_DPI
    / crate::units::POINTS_PER_INCH;
  let tier_position = reference_radius_px / OFFICE_SHAPE_GLOW_MAX_REFERENCE_RADIUS_PX;
  let nearest_tier = tier_position.round();
  let integer_tolerance = f32::EPSILON * tier_position.abs().max(1.0) * 8.0;
  let divisor = if (tier_position - nearest_tier).abs() <= integer_tolerance {
    nearest_tier
  } else {
    tier_position.ceil()
  }
  .max(1.0);
  output_dpi / crate::units::POINTS_PER_INCH / divisor
}

/// Realizes Office's simple shape-shadow output range separately from its
/// working allocation. Word radius/phase controls and PowerPoint rectangle
/// radius/size/position controls share the printer guard and far sample inset.
/// PowerPoint picture reflections share this range as well: same-options
/// 0/.5/3/6pt blur and 78/156pt height controls retain all three density tiers.
pub(crate) fn office_shape_shadow_bitmap_sample_bounds(
  content_bounds: Rect,
  output_bounds: super::drawingml_image_effects::EffectOutputBounds,
  blur_radius_pt: f32,
  effect_pixels_per_point: f32,
) -> Rect {
  fn quantize_source_edge(value_pt: f32) -> f32 {
    let dot_position = f64::from(value_pt) * f64::from(crate::units::OFFICE_FIXED_OUTPUT_DPI)
      / f64::from(crate::units::POINTS_PER_INCH);
    let dots = dot_position.round();
    (dots * f64::from(crate::units::POINTS_PER_INCH)
      / f64::from(crate::units::OFFICE_FIXED_OUTPUT_DPI)) as f32
  }

  let printer_dot_pt = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
  // The WPS shadow surface owns one complete 600-DPI guard dot beyond the
  // upward-quantized DrawingML blur radius. The exact-config 0.1/1/2/2.88/
  // 3/4/5/6/8/9/12pt radius matrix keeps this rule across all five balanced
  // pre-scale tiers. A zero-radius shadow is emitted as vectors by Word and
  // never enters this bitmap path.
  let display_radius_pt = (office_printer_blur_dots(blur_radius_pt) + 1.0) * printer_dot_pt;
  let far_edge_inset_pt = 0.5 / effect_pixels_per_point.max(f32::EPSILON);

  // `output_bounds` already includes transform, alignment, rotation policy,
  // distance, and the authored blur radius. Remove only that continuous blur
  // to recover the moved source edges, quantize those edges on Office's printer
  // grid, then install the independently observed display radius. This keeps
  // local sample count separate from page/world phase.
  let moved_left = content_bounds.origin.x.0 + output_bounds.left_pt + blur_radius_pt;
  let moved_top = content_bounds.origin.y.0 + output_bounds.top_pt + blur_radius_pt;
  let moved_right = content_bounds.origin.x.0 + output_bounds.right_pt - blur_radius_pt;
  let moved_bottom = content_bounds.origin.y.0 + output_bounds.bottom_pt - blur_radius_pt;
  let left = quantize_source_edge(moved_left) - display_radius_pt;
  let top = quantize_source_edge(moved_top) - display_radius_pt;
  let right = quantize_source_edge(moved_right) + display_radius_pt - far_edge_inset_pt;
  let bottom = quantize_source_edge(moved_bottom) + display_radius_pt - far_edge_inset_pt;
  crate::model::common_rect(left, top, right - left, bottom - top)
}

pub(crate) fn office_printer_blur_dots(radius_pt: f32) -> f32 {
  let dot = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
  let dots = radius_pt.max(0.0) / dot;
  let nearest = dots.round();
  let tolerance = f32::EPSILON * dots.abs().max(1.0) * 8.0;
  if (dots - nearest).abs() <= tolerance {
    nearest
  } else {
    dots.ceil()
  }
}

/// Clip an effect surface to the visible region plus its blur margin,
/// retaining the terminal half sample inside that window.
pub(crate) fn clip_fixed_output_effect_sample(
  sample: Rect,
  blur_pt: f32,
  density: f32,
  clip: Rect,
) -> Rect {
  let dot = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
  let margin = office_printer_blur_dots(blur_pt) * dot;
  let half = 0.5 / density;
  let axis = |origin: f32, extent: f32, clip_origin: f32, clip_extent: f32| {
    let left = origin.max(clip_origin - margin);
    let far_limit = clip_origin + clip_extent + margin - half;
    let trimmed = (origin + extent - far_limit).max(0.0);
    (left, (extent - (left - origin) - trimmed).max(0.0))
  };
  let (left, width) = axis(
    sample.origin.x.0,
    sample.size.width.0,
    clip.origin.x.0,
    clip.size.width.0,
  );
  let (top, height) = axis(
    sample.origin.y.0,
    sample.size.height.0,
    clip.origin.y.0,
    clip.size.height.0,
  );
  crate::model::common_rect(left, top, width, height)
}

/// Encloses a caster and its intermediate blur while keeping the final
/// shadow's sample lattice fixed. Padding is an integral number of pixels,
/// so later cropping does not change source coverage or world placement.
pub(crate) fn office_shape_shadow_working_bounds(
  required: Rect,
  sample: Rect,
  pixels_per_point: f32,
) -> Rect {
  let axis = |near: f32, length: f32, origin: f32, sample_length: f32| {
    let scale = f64::from(pixels_per_point);
    let far =
      (f64::from(near) + f64::from(length)).max(f64::from(origin) + f64::from(sample_length));
    let near = f64::from(near).min(f64::from(origin));
    let first = ((near - f64::from(origin)) * scale).floor();
    let last = ((far - f64::from(origin)) * scale).ceil();
    (
      (f64::from(origin) + first / scale) as f32,
      ((last - first) / scale) as f32,
    )
  };
  let (left, width) = axis(
    required.origin.x.0,
    required.size.width.0,
    sample.origin.x.0,
    sample.size.width.0,
  );
  let (top, height) = axis(
    required.origin.y.0,
    required.size.height.0,
    sample.origin.y.0,
    sample.size.height.0,
  );
  crate::model::common_rect(left, top, width, height)
}

#[derive(Debug)]
pub(crate) struct DrawingRaster {
  pub(crate) image: RgbaImage,
  pub(crate) fill_image: Option<RgbaImage>,
  pub(crate) line_image: Option<RgbaImage>,
  pub(crate) fill_line_image: Option<RgbaImage>,
  pub(crate) children_image: Option<RgbaImage>,
  pub(crate) pixels_per_point: f32,
}

impl DrawingRaster {
  /// Crops an evaluated effect whose working padding is integral on Office's
  /// sample grid. The sample rectangle also supplies the independent PDF size.
  pub(crate) fn crop_to_office_sample(&mut self, sample: Rect, working: Rect) -> bool {
    let bounds = |rect: Rect| super::drawingml_image_effects::EffectOutputBounds {
      left_pt: rect.origin.x.0,
      top_pt: rect.origin.y.0,
      right_pt: rect.origin.x.0 + rect.size.width.0,
      bottom_pt: rect.origin.y.0 + rect.size.height.0,
    };
    let Some(target) = super::drawingml_image_effects::effect_bitmap_target_with_rounding_modes(
      bounds(sample),
      bounds(working),
      self.pixels_per_point,
      self.image.width(),
      self.image.height(),
      super::drawingml_image_effects::EffectBitmapTargetRounding {
        // Working padding is integral on this sample lattice. Recover that
        // integer after the f32 page-coordinate round trip; floor would turn
        // e.g. 2.99996 into a one-pixel crop displacement.
        offset_x: super::drawingml_image_effects::EffectBitmapOffsetRounding::Nearest,
        offset_y: super::drawingml_image_effects::EffectBitmapOffsetRounding::Nearest,
        extent: super::drawingml_image_effects::EffectBitmapExtentRounding::Ceil,
      },
    ) else {
      return false;
    };
    if target.left_px != 0
      || target.top_px != 0
      || target.width_px != self.image.width()
      || target.height_px != self.image.height()
    {
      self.image = image::imageops::crop_imm(
        &self.image,
        target.left_px,
        target.top_px,
        target.width_px,
        target.height_px,
      )
      .to_image();
    }
    true
  }

  /// Physical extent of an integer bitmap painted at uniform sample density.
  /// Callers using a custom `PageToRasterMapping` must retain that mapping's
  /// display transform instead; nominal density does not describe its axes.
  pub(crate) fn bounds_at_pixel_density(&self, origin: super::Point) -> Rect {
    Rect {
      origin,
      size: super::Size {
        width: Pt(self.image.width() as f32 / self.pixels_per_point),
        height: Pt(self.image.height() as f32 / self.pixels_per_point),
      },
    }
  }
}

/// Fixed-output straight, solid stroke source. Allocation may include a cap's
/// conservative range independently of the tight widened ink.
pub(crate) fn powerpoint_shadow_line<'a, 'data>(
  items: &'a [DisplayItem<'data>],
) -> Option<(super::Point, super::Point, &'a Stroke<'data>)> {
  let [item] = items else { return None };
  let (start, end, stroke) = match item {
    DisplayItem::Path(path) if !path.closed && matches!(path.fill, Fill::None) => {
      let [PathCommand::MoveTo(start), PathCommand::LineTo(end)] = path.commands.as_slice() else {
        return None;
      };
      (*start, *end, path.stroke.as_ref()?)
    }
    DisplayItem::Line(line) if line.kind == super::LineKind::Stroke => {
      (line.start, line.end, &line.stroke)
    }
    _ => return None,
  };
  let has_markers = [stroke.head_end, stroke.tail_end]
    .into_iter()
    .flatten()
    .any(|end| end.kind != super::StrokeEndKind::None);
  if !stroke.width.0.is_finite()
    || stroke.width.0 <= 0.0
    || stroke.resolved_dash().is_some()
    || !matches!(stroke.compound, None | Some(super::StrokeCompound::Single))
    || has_markers
    || stroke.color.a == 0 && stroke.gradient.is_none() && stroke.pattern.is_none()
    || ![start.x.0, start.y.0, end.x.0, end.y.0]
      .iter()
      .all(|v| v.is_finite())
    || start == end
  {
    return None;
  }
  Some((start, end, stroke))
}

/// Orthogonal solid lines are realized on the actual balanced-blur surface,
/// not a nominal-density image subsequently resized. The one-pixel pen is a
/// device-space cosmetic stroke; wider pens retain their local geometric width.
/// This owner is distinct from the sharp-shadow and image-reflection sources.
pub(crate) fn rasterize_powerpoint_blurred_line_source(
  items: &[DisplayItem<'static>],
  output_bounds: Rect,
  offset_pt: (f32, f32),
  pixels_per_point: f32,
) -> Option<(
  DrawingRaster,
  super::drawingml_image_effects::EffectRasterScale,
)> {
  use super::drawingml_device_stroke::{DeviceStrokeTransform, TransformPrecision};
  let (start, end, stroke) = powerpoint_shadow_line(items)?;
  if start.x != end.x && start.y != end.y || stroke.gradient.is_some() || stroke.pattern.is_some() {
    return None;
  }
  let mapping = powerpoint_effect_sample_mapping(output_bounds, offset_pt, pixels_per_point)?;
  let (width, height) = (mapping.width_px, mapping.height_px);
  // Recover the independently quantized printer edges before the f32 page
  // representation loses their exact phase. The terminal half sample belongs
  // to source coverage, not the smaller PDF placement rectangle.
  let printer_edge = |value: f64| (value / 0.12).round() * 0.12;
  let left = printer_edge(f64::from(output_bounds.origin.x.0));
  let top = printer_edge(f64::from(output_bounds.origin.y.0));
  let source_width =
    printer_edge(f64::from(output_bounds.size.width.0) + 0.5 / f64::from(pixels_per_point));
  let source_height =
    printer_edge(f64::from(output_bounds.size.height.0) + 0.5 / f64::from(pixels_per_point));
  if source_width <= 0.0 || source_height <= 0.0 {
    return None;
  }
  let scale_x = f64::from(width) / source_width;
  let scale_y = f64::from(height) / source_height;
  // Native width realization rounds the completed EMU-to-device transform,
  // not a nominal-DPI scale rounded before its unit conversion.
  let authored_emu = (f64::from(stroke.width.0) * 12_700.0).round();
  let pen_transform = DeviceStrokeTransform::new(
    [scale_x / 12_700.0, 0.0, 0.0, scale_y / 12_700.0],
    TransformPrecision::Paint,
  )?;
  let local_width = pen_transform.realize_width(authored_emu, true, 1.0, false)? / 12_700.0;
  let cosmetic = (local_width * scale_x).round() == 1.0;
  let vertical = start.x == end.x;
  let normal_scale = if vertical { scale_x } else { scale_y };
  let normal_width = if cosmetic {
    1.0
  } else {
    (local_width * normal_scale) as f32
  };
  let (cap_scale_x, cap_scale_y) = if cosmetic {
    (1.0, 1.0)
  } else {
    (
      (scale_x / normal_scale) as f32,
      (scale_y / normal_scale) as f32,
    )
  };
  let mut device_stroke = stroke.clone();
  device_stroke.width = Pt(normal_width);
  let point = |p: super::Point| super::Point {
    x: Pt(((f64::from(p.x.0) + f64::from(offset_pt.0) - left) * scale_x) as f32 / cap_scale_x),
    y: Pt(((f64::from(p.y.0) + f64::from(offset_pt.1) - top) * scale_y) as f32 / cap_scale_y),
  };
  let line = DisplayItem::Line(super::LineItem {
    start: point(start),
    end: point(end),
    stroke: device_stroke,
    kind: super::LineKind::Stroke,
  });
  let mut image = RgbaImage::new(width, height);
  let band_height = (262_144 / width.max(1)).clamp(1, 64);
  for band_top in (0..height).step_by(band_height as usize) {
    let band = rasterize_vector_items_at_mapping(
      std::slice::from_ref(&line),
      PageToRasterMapping {
        width_px: width,
        height_px: band_height.min(height - band_top),
        scale_x: cap_scale_x,
        scale_y: cap_scale_y,
        translate_x: -0.5,
        translate_y: -0.5 - band_top as f32,
        text_hinting: None,
      },
      RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
    )?;
    replace(&mut image, &band, 0, i64::from(band_top));
  }
  Some((
    DrawingRaster {
      image,
      fill_image: None,
      line_image: None,
      fill_line_image: None,
      children_image: None,
      pixels_per_point,
    },
    super::drawingml_image_effects::EffectRasterScale {
      x: (scale_x / f64::from(pixels_per_point)) as f32,
      y: (scale_y / f64::from(pixels_per_point)) as f32,
    },
  ))
}

pub(crate) fn realize_powerpoint_effect_strokes(
  items: &mut [DisplayItem<'static>],
  transform: super::drawingml_device_stroke::DeviceStrokeTransform,
  snap: bool,
) -> Option<()> {
  for item in items {
    let stroke = match item {
      DisplayItem::Path(path) => path.stroke.as_mut(),
      DisplayItem::Rect(rect) => rect.stroke.as_mut(),
      DisplayItem::Line(line) => Some(&mut line.stroke),
      DisplayItem::Group(group) => {
        realize_powerpoint_effect_strokes(&mut group.items, transform, snap)?;
        None
      }
      _ => None,
    };
    if let Some(stroke) = stroke {
      stroke.width.0 = transform.realize_width(f64::from(stroke.width.0), snap, 1.0, false)? as f32;
    }
  }
  Some(())
}

/// Evaluate device pens after allocating the shape's ink extent. A flat
/// arrow uses the same realized width for its shaft and round-ended cap.
pub(crate) fn realize_flat_slide_effect_pens(
  items: &mut [DisplayItem<'static>],
  scale_x: f32,
  scale_y: f32,
  snap_pen: bool,
) -> Option<()> {
  let pen_transform = super::drawingml_device_stroke::DeviceStrokeTransform::new(
    [f64::from(scale_x), 0.0, 0.0, f64::from(scale_y)],
    super::drawingml_device_stroke::TransformPrecision::Paint,
  )?;
  realize_powerpoint_effect_strokes(items, pen_transform, snap_pen)?;
  for item in items {
    if let DisplayItem::Path(path) = item {
      super::drawingml_stroke::realize_flat_arrow(path);
    }
  }
  Some(())
}

/// PowerPoint's sharp shape-shadow surface has an inclusive terminal sample,
/// independently of the smaller rectangle used to place its PDF image. Paint
/// into that source range, not an isotropic preview followed by image shifting.
pub(crate) fn rasterize_powerpoint_sharp_shadow_source(
  items: &[DisplayItem<'static>],
  output_bounds: Rect,
  offset_pt: (f32, f32),
  pixels_per_point: f32,
  snap_pen: bool,
) -> Option<DrawingRaster> {
  if !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
    return None;
  }
  let width = raster_pixel_extent(output_bounds.size.width.0, pixels_per_point);
  let height = raster_pixel_extent(output_bounds.size.height.0, pixels_per_point);
  if u64::from(width) * u64::from(height) > MAX_FIXED_OUTPUT_EFFECT_RASTER_PIXELS as u64 {
    return None;
  }
  let scale_x = width as f32 / (output_bounds.size.width.0 + 0.5 / pixels_per_point);
  let scale_y = height as f32 / (output_bounds.size.height.0 + 0.5 / pixels_per_point);
  let mut realized_items = items.to_vec();
  let transform = super::drawingml_device_stroke::DeviceStrokeTransform::new(
    [
      f64::from(pixels_per_point),
      0.0,
      0.0,
      f64::from(pixels_per_point),
    ],
    super::drawingml_device_stroke::TransformPrecision::Paint,
  )?;
  realize_powerpoint_effect_strokes(&mut realized_items, transform, snap_pen)?;
  let mut image = RgbaImage::new(width, height);
  let band_height = (262_144 / width.max(1)).clamp(1, 64);
  for top in (0..height).step_by(band_height as usize) {
    let band = rasterize_vector_items_at_mapping(
      &realized_items,
      PageToRasterMapping {
        width_px: width,
        height_px: band_height.min(height - top),
        scale_x,
        scale_y,
        // PixelOffsetModeHalf uses [0..7]/8 and [0..3]/4. Compensate
        // the shared GDI+ integer-centered sample storage, as for text.
        translate_x: -(output_bounds.origin.x.0 - offset_pt.0) * scale_x - 0.5,
        translate_y: -(output_bounds.origin.y.0 - offset_pt.1) * scale_y - 0.5 - top as f32,
        text_hinting: None,
      },
      RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
    )?;
    replace(&mut image, &band, 0, i64::from(top));
  }
  Some(DrawingRaster {
    image,
    fill_image: None,
    line_image: None,
    fill_line_image: None,
    children_image: None,
    pixels_per_point,
  })
}

/// Explicit page-to-device mapping for a fixed-output raster surface.
///
/// Most DrawingML effect surfaces use one isotropic page-space density and a
/// page-space bounding rectangle. Word's on-screen static-3-D surface and its
/// legacy locked canvas are exceptions: the former is tied to a separately
/// quantized PDF rectangle, while the latter fits an independently measured
/// source range to a fixed bitmap extent and can therefore have unequal axis
/// scales. Keep that mapping explicit instead of changing the authored
/// page-space display list.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PageToRasterMapping {
  pub(crate) width_px: u32,
  pub(crate) height_px: u32,
  pub(crate) scale_x: f32,
  pub(crate) scale_y: f32,
  pub(crate) translate_x: f32,
  pub(crate) translate_y: f32,
  pub(crate) text_hinting: Option<(RasterTextHinting, f32)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RasterTextHinting {
  RoundedDevicePpem,
  ExactDevicePpem,
  RoundedDevicePpemPreserveLinear,
  ExactDevicePpemPreserveLinear,
  ExactDevicePpemAsymmetric,
  ExactDevicePpemLight,
  ExactDevicePpemLcd,
  ExactDevicePpemMono,
  GdiDeviceAdvances,
  GdiDeviceAdvancesHinted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RasterResolveFilter {
  Native,
  Area,
  Nearest,
  Triangle,
  CatmullRom,
  Lanczos3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RasterSourceExtent {
  Outward,
  InclusiveFarEdge,
  Floor,
  Round,
}

/// Selects how non-text vector primitives contribute coverage to an effect
/// source bitmap.
///
/// Direct2D keeps primitive and text antialiasing as independent state.  The
/// aliased mode therefore applies to paths, rectangles, lines, markers, and
/// image clip geometry, while glyph outlines retain their text-specific
/// rasterization policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RasterPrimitiveAntialiasing {
  PerPrimitive,
  Aliased,
  /// Classify vector-fill boundaries at pixel centers before scanner rounding.
  ExactAliasedFill,
  /// Sample fills at pixel centers and realize widened strokes on the GDI+ device lattice.
  GdiPlusAliased,
  /// Resolve the standard four-sample lattice independently for each path.
  /// Text retains its separate rasterization policy.
  Direct2dStandard4,
  /// GDI+ `SmoothingModeAntiAlias8x4`: sample an aliased 8x4 source grid and
  /// average its 32 samples with a premultiplied box resolve.
  OfficeAntiAlias8x4,
  /// The same 8x4 filter with GDI+ `PixelOffsetModeHalf`: device pixels
  /// cover [0,1] instead of [-0.5,0.5]. This changes the source sampling
  /// coordinates, never the page-space geometry or output rectangle.
  OfficeAntiAlias8x4PixelOffsetHalf,
}

/// Host policy for realizing a standalone WordprocessingShape before a
/// fixed-output effect is evaluated.
///
/// Word's glow controls explicitly pin primitive coverage to pixel centers,
/// while an outer shadow consumes Direct2D's default per-primitive coverage.
/// Keep those independently observed source graphs separate even though both
/// later pass through the balanced-blur surface tiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WordShapeEffectSourceProfile {
  Glow,
  OuterShadow,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RasterSourceSurface {
  pub(crate) bounds: Rect,
  pub(crate) dpi: f64,
  pub(crate) extent: RasterSourceExtent,
  /// When present, enclose both edges on this host's device grid instead of
  /// rounding the extent independently of its fractional source origin.
  pub(crate) device_grid_origin: Option<Point>,
  pub(crate) text_hinting: Option<RasterTextHinting>,
  pub(crate) primitive_antialiasing: RasterPrimitiveAntialiasing,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RasterTargetSurface {
  pub(crate) width_px: u32,
  pub(crate) height_px: u32,
  pub(crate) filter: RasterResolveFilter,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct WordShapeEffectSurface {
  pub(crate) profile: WordShapeEffectSourceProfile,
  pub(crate) base_bounds: Rect,
  pub(crate) content_bounds: Rect,
  pub(crate) base_pixels_per_point: f32,
  pub(crate) target_width_px: u32,
  pub(crate) target_height_px: u32,
  pub(crate) target_pixels_per_point: f32,
}

impl RasterPrimitiveAntialiasing {
  fn realize_pixel_offset(self, mut mapping: PageToRasterMapping) -> (Self, PageToRasterMapping) {
    if self == Self::OfficeAntiAlias8x4PixelOffsetHalf {
      // The shared 8x4 scanner stores integer-centered GDI+ samples. A
      // Half-mode source uses half-integer centers (gdiplusenums.h), so
      // cancel that storage offset before supersampling. Word's observed
      // FillPath calls set Half and AntiAlias8x4 independently.
      mapping.translate_x -= 0.5;
      mapping.translate_y -= 0.5;
      (Self::OfficeAntiAlias8x4, mapping)
    } else {
      (self, mapping)
    }
  }

  fn enabled(self) -> bool {
    matches!(self, Self::PerPrimitive | Self::Direct2dStandard4)
  }

  fn sample_factors(self) -> (u32, u32) {
    match self {
      Self::OfficeAntiAlias8x4 | Self::OfficeAntiAlias8x4PixelOffsetHalf => (
        OFFICE_ANTIALIAS_8X4_HORIZONTAL_SAMPLES,
        OFFICE_ANTIALIAS_8X4_VERTICAL_SAMPLES,
      ),
      Self::PerPrimitive
      | Self::Aliased
      | Self::ExactAliasedFill
      | Self::GdiPlusAliased
      | Self::Direct2dStandard4 => (1, 1),
    }
  }
}

impl RasterResolveFilter {
  fn image_filter(self) -> Option<FilterType> {
    Some(match self {
      Self::Native | Self::Area => return None,
      Self::Nearest => FilterType::Nearest,
      Self::Triangle => FilterType::Triangle,
      Self::CatmullRom => FilterType::CatmullRom,
      Self::Lanczos3 => FilterType::Lanczos3,
    })
  }
}

/// Rasterizes one already-resolved 2-D Drawing shape for effects that require
/// full-color pixels.
///
/// The input contract is intentionally strict: only vector items whose paint
/// can be reproduced exactly here are accepted. Callers retain their vector
/// display list when this function returns `None`, so a gradient, image, text,
/// or group is never silently replaced by a rectangle or an alpha-only blur.
#[cfg(test)]
pub(crate) fn rasterize_vector_items(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
) -> Option<DrawingRaster> {
  rasterize_vector_items_impl(items, raster_bounds).map(|(image, pixels_per_point)| DrawingRaster {
    image,
    fill_image: None,
    line_image: None,
    fill_line_image: None,
    children_image: None,
    pixels_per_point,
  })
}

pub(crate) fn rasterize_vector_items_for_effects(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
) -> Option<DrawingRaster> {
  rasterize_vector_items_for_effects_impl(items, raster_bounds, effects, false)
}

pub(crate) fn rasterize_vector_items_for_effects_at_pixels_per_point(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  pixels_per_point: f32,
) -> Option<DrawingRaster> {
  rasterize_vector_items_for_effects_at_pixels_per_point_with_extent(
    items,
    raster_bounds,
    effects,
    pixels_per_point,
    RasterSourceExtent::Outward,
  )
}

pub(crate) fn rasterize_vector_items_for_effects_at_pixels_per_point_with_extent(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  pixels_per_point: f32,
  extent: RasterSourceExtent,
) -> Option<DrawingRaster> {
  rasterize_vector_items_for_effects_at_pixels_per_point_with_extent_and_antialiasing(
    items,
    raster_bounds,
    effects,
    pixels_per_point,
    extent,
    RasterPrimitiveAntialiasing::PerPrimitive,
  )
}

pub(crate) fn rasterize_vector_items_for_effects_at_pixels_per_point_with_extent_and_antialiasing(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  pixels_per_point: f32,
  extent: RasterSourceExtent,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<DrawingRaster> {
  rasterize_vector_items_for_effects_impl_at_pixels_per_point_with_antialiasing(
    items,
    raster_bounds,
    effects,
    false,
    pixels_per_point,
    extent,
    primitive_antialiasing,
  )
}

pub(crate) fn supports_powerpoint_blurred_vector_source(items: &[DisplayItem<'static>]) -> bool {
  !items.is_empty()
    && items.iter().all(|item| {
      matches!(
        item,
        DisplayItem::Path(_) | DisplayItem::Rect(_) | DisplayItem::Line(_)
      )
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PowerPointShadowSnap {
  None,
  Glyph,
  Pen,
  Underline,
}

/// A blurred vector shape is sampled on its actual effect-device grid. Unlike
/// the allocation bounds, the caster uses the pen width at this grid density.
pub(crate) fn rasterize_powerpoint_blurred_vector_source(
  items: &[DisplayItem<'static>],
  output_bounds: Rect,
  offset_pt: (f32, f32),
  pixels_per_point: f32,
  snap: PowerPointShadowSnap,
) -> Option<(
  DrawingRaster,
  super::drawingml_image_effects::EffectRasterScale,
)> {
  if !supports_powerpoint_blurred_vector_source(items) {
    return None;
  }
  let mapping = powerpoint_effect_sample_mapping(output_bounds, offset_pt, pixels_per_point)?;
  // A horizontal underline is recorded as a filled device rectangle.
  // Its mask has whole rows before the blur even at fractional font sizes.
  if snap == PowerPointShadowSnap::Underline
    && let [DisplayItem::Path(path)] = items
    && path.stroke.is_none()
    && let Fill::Solid(color) = path.fill
    && let Some(rect) =
      super::drawingml_geometry::axis_aligned_rectangle_path_bounds(&path.commands)
  {
    let x = |v: f32| (v * mapping.scale_x + mapping.translate_x).round() as u32;
    let y = |v: f32| (v * mapping.scale_y + mapping.translate_y).round() as u32;
    let columns = x(rect.origin.x.0)..x(rect.origin.x.0 + rect.size.width.0);
    let rows = y(rect.origin.y.0)..y(rect.origin.y.0 + rect.size.height.0);
    let mask = RgbaImage::from_fn(mapping.width_px, mapping.height_px, |x, y| {
      let alpha = if columns.contains(&x) && rows.contains(&y) {
        color.a
      } else {
        0
      };
      image::Rgba([color.r, color.g, color.b, alpha])
    });
    return Some(powerpoint_shadow_raster(mask, mapping, pixels_per_point));
  }
  let mut realized = items.to_vec();
  realize_flat_slide_effect_pens(
    &mut realized,
    mapping.scale_x,
    mapping.scale_y,
    matches!(
      snap,
      PowerPointShadowSnap::Pen | PowerPointShadowSnap::Underline
    ),
  )?;
  // Glyph components often overlap after synthetic bold expansion. Their
  // shared ink remains opaque, even where an even-odd shape would have a hole.
  let rule = if snap == PowerPointShadowSnap::Glyph {
    FillRule::Winding
  } else {
    FillRule::EvenOdd
  };
  let image = powerpoint_effect_paint(realized, mapping, rule)?;
  Some(powerpoint_shadow_raster(image, mapping, pixels_per_point))
}

pub(crate) fn powerpoint_effect_sample_mapping(
  output_bounds: Rect,
  offset_pt: (f32, f32),
  pixels_per_point: f32,
) -> Option<PageToRasterMapping> {
  if !pixels_per_point.is_finite()
    || pixels_per_point <= 0.0
    || !output_bounds.size.width.0.is_finite()
    || !output_bounds.size.height.0.is_finite()
    || output_bounds.size.width.0 <= 0.0
    || output_bounds.size.height.0 <= 0.0
    || ![
      output_bounds.origin.x.0,
      output_bounds.origin.y.0,
      offset_pt.0,
      offset_pt.1,
    ]
    .iter()
    .all(|value| value.is_finite())
  {
    return None;
  }
  // The PDF rectangle has a half-sample inset at the far edge. Allocate the
  // full printer span, rounding half a sample up even at a clipped slide edge.
  let sample_count = |length: f32| {
    let printer_dot =
      f64::from(crate::units::POINTS_PER_INCH) / f64::from(crate::units::OFFICE_FIXED_OUTPUT_DPI);
    let density = f64::from(pixels_per_point);
    let dots = ((f64::from(length) + 0.5 / density) / printer_dot).round();
    let samples = (dots * printer_dot * density) as f32;
    // The f32 density can put an exact half a single ULP below the tie.
    // Keep integral spans exact even when one ULP reaches an entire pixel.
    samples.next_up().round().min(samples.ceil()).max(1.0) as u32
  };
  let width = sample_count(output_bounds.size.width.0);
  let height = sample_count(output_bounds.size.height.0);
  if u64::from(width) * u64::from(height) > MAX_FIXED_OUTPUT_EFFECT_RASTER_PIXELS as u64 {
    return None;
  }
  let scale_x = width as f32 / (output_bounds.size.width.0 + 0.5 / pixels_per_point);
  let scale_y = height as f32 / (output_bounds.size.height.0 + 0.5 / pixels_per_point);
  Some(PageToRasterMapping {
    width_px: width,
    height_px: height,
    scale_x,
    scale_y,
    translate_x: -(output_bounds.origin.x.0 - offset_pt.0) * scale_x,
    translate_y: -(output_bounds.origin.y.0 - offset_pt.1) * scale_y,
    text_hinting: None,
  })
}

pub(crate) fn powerpoint_shadow_raster(
  image: RgbaImage,
  mapping: PageToRasterMapping,
  pixels_per_point: f32,
) -> (
  DrawingRaster,
  super::drawingml_image_effects::EffectRasterScale,
) {
  (
    DrawingRaster {
      image,
      fill_image: None,
      line_image: None,
      fill_line_image: None,
      children_image: None,
      pixels_per_point,
    },
    super::drawingml_image_effects::EffectRasterScale {
      x: mapping.scale_x / pixels_per_point,
      y: mapping.scale_y / pixels_per_point,
    },
  )
}

/// Rasterize the transformed glyph paint on the shadow's own sample lattice.
/// A uniform source only needs its alpha. Other brushes and pens are mapped
/// along with the outline so their local opacity survives the caster affine.
pub(crate) fn rasterize_powerpoint_text_shadow_source(
  mut path: PathItem<'static>,
  affine: kurbo::Affine,
  sample: Rect,
  pixels_per_point: f32,
) -> Option<(
  DrawingRaster,
  super::drawingml_image_effects::EffectRasterScale,
)> {
  let mapping = powerpoint_effect_sample_mapping(sample, (0.0, 0.0), pixels_per_point)?;
  let alpha = match &path.fill {
    Fill::None => Some(0),
    Fill::Solid(color) => Some(color.a),
    Fill::Gradient(gradient) => gradient.stops.first().and_then(|first| {
      let alpha = first.color.a;
      gradient
        .stops
        .iter()
        .all(|stop| stop.color.a == alpha)
        .then_some(alpha)
    }),
    _ => None,
  };
  let image = if let Some(alpha) = alpha.filter(|_| path.stroke.is_none()) {
    path.fill = Fill::Solid(Color {
      r: 0,
      g: 0,
      b: 0,
      a: alpha,
    });
    path.commands = super::drawingml_geometry::transform_commands(path.commands, affine);
    rasterize_powerpoint_effect_paint(vec![DisplayItem::Path(path)], mapping)?
  } else {
    let items = [DisplayItem::Path(path)];
    rasterize_powerpoint_effect_bands(mapping, |band| {
      rasterize_transformed_vector_items_at_mapping(
        &items,
        band,
        RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
        affine,
      )
    })?
  };
  Some(powerpoint_shadow_raster(image, mapping, pixels_per_point))
}

pub(crate) fn rasterize_powerpoint_effect_paint(
  realized: Vec<DisplayItem<'static>>,
  mapping: PageToRasterMapping,
) -> Option<RgbaImage> {
  powerpoint_effect_paint(realized, mapping, FillRule::EvenOdd)
}

fn powerpoint_effect_paint(
  realized: Vec<DisplayItem<'static>>,
  mapping: PageToRasterMapping,
  rule: FillRule,
) -> Option<RgbaImage> {
  let device = SkTransform::from_row(
    mapping.scale_x,
    0.0,
    0.0,
    mapping.scale_y,
    mapping.translate_x,
    mapping.translate_y,
  );
  let (width, height) = (mapping.width_px, mapping.height_px);
  let inverse = device.invert()?;
  let mut paint_calls = Vec::new();
  let single_paint = realized.len() == 1;
  for item in realized {
    match item {
      DisplayItem::Path(mut path) => {
        let transformed =
          path_from_commands(&path.commands, &path.points, path.closed)?.transform(device)?;
        // The 8×4 GDI+ coverage grid consumes the GDI+ rounded curve.
        // This conversion is in bitmap pixels, after the slide transform.
        let flattened = super::flatten_gdiplus_device_path(&raster_outline(&transformed))?;
        if single_paint
          && path.stroke.is_none()
          && let Fill::Solid(color) = path.fill
        {
          // A single uniform fill needs only its coverage. Scan the fixed
          // device edges directly, avoiding 32 RGBA samples per output pixel.
          let mask = super::drawingml_mil_raster::rasterize_8x4_path(
            &flattened, width, height, color.a, rule,
          )?;
          return Some(RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([
              color.r,
              color.g,
              color.b,
              mask[y as usize * width as usize + x as usize],
            ])
          }));
        }
        path.commands = flattened
          .elements()
          .iter()
          .map(|element| {
            let point = |point: kurbo::Point| {
              let mut p = SkPoint::from_xy(point.x as f32, point.y as f32);
              inverse.map_point(&mut p);
              super::Point {
                x: Pt(p.x),
                y: Pt(p.y),
              }
            };
            match *element {
              kurbo::PathEl::MoveTo(p) => PathCommand::MoveTo(point(p)),
              kurbo::PathEl::LineTo(p) => PathCommand::LineTo(point(p)),
              kurbo::PathEl::ClosePath => PathCommand::Close,
              _ => unreachable!("flattened paths have no curves"),
            }
          })
          .collect();
        let stroke = path.stroke.take();
        if !matches!(path.fill, Fill::None) {
          paint_calls.push(DisplayItem::Path(path.clone()));
        }
        if let Some(stroke) = stroke {
          path.fill = Fill::None;
          path.stroke = Some(stroke);
          paint_calls.push(DisplayItem::Path(path));
        }
      }
      DisplayItem::Rect(mut rect) => {
        let stroke = rect.stroke.take();
        if !matches!(rect.fill, Fill::None) {
          paint_calls.push(DisplayItem::Rect(rect.clone()));
        }
        if let Some(stroke) = stroke {
          rect.fill = Fill::None;
          rect.stroke = Some(stroke);
          paint_calls.push(DisplayItem::Rect(rect));
        }
      }
      DisplayItem::Line(line) => paint_calls.push(DisplayItem::Line(line)),
      _ => return None,
    }
  }
  rasterize_powerpoint_effect_bands(mapping, |mapping| {
    let mut band = RgbaImage::new(width, mapping.height_px);
    for call in &paint_calls {
      let paint = rasterize_vector_items_at_mapping(
        std::slice::from_ref(call),
        mapping,
        RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
      )?;
      image::imageops::overlay(&mut band, &paint, 0, 0);
    }
    Some(band)
  })
}

/// GDI+ ellipse coverage on an integer-centered marker surface.
pub(crate) fn office_ellipse_coverage(
  bounds: Rect,
  stroke_width: Option<f32>,
  width: u32,
  height: u32,
) -> Option<Vec<u8>> {
  // The coverage scanner's half-pixel lattice samples the same positions
  // after translating the integer-centered ellipse by half a pixel.
  let half_width = stroke_width.unwrap_or_default() * 0.5;
  let mut outline = kurbo::BezPath::new();
  for outset in [Some(half_width), stroke_width.map(|_| -half_width)]
    .into_iter()
    .flatten()
  {
    let width = bounds.size.width.0 + 2.0 * outset;
    let height = bounds.size.height.0 + 2.0 * outset;
    if width > 0.0 && height > 0.0 {
      outline.extend(office_ellipse_path(crate::model::common_rect(
        bounds.origin.x.0 + 0.5 - outset,
        bounds.origin.y.0 + 0.5 - outset,
        width,
        height,
      )));
    }
  }
  let outline = super::flatten_gdiplus_device_path(&outline)?;
  super::drawingml_mil_raster::rasterize_even_odd_8x4_path(&outline, width, height, 255)
}

pub(crate) fn office_ellipse_path(bounds: Rect) -> kurbo::BezPath {
  use kurbo::Shape;
  let rx = f64::from(bounds.size.width.0) * 0.5;
  let ry = f64::from(bounds.size.height.0) * 0.5;
  let center = (
    f64::from(bounds.origin.x.0) + rx,
    f64::from(bounds.origin.y.0) + ry,
  );
  let ellipse = kurbo::Ellipse::new(center, (rx, ry), 0.0);
  // GdipAddPathEllipse records four quarter-ellipse Bézier segments.
  let mut path = ellipse.to_path(rx.max(ry) * 0.001);
  path.close_path();
  path
}

fn rasterize_powerpoint_effect_bands(
  mapping: PageToRasterMapping,
  mut paint: impl FnMut(PageToRasterMapping) -> Option<RgbaImage>,
) -> Option<RgbaImage> {
  let (width, height) = (mapping.width_px, mapping.height_px);
  let mut image = RgbaImage::new(width, height);
  let band_height = (262_144 / width.max(1)).clamp(1, 64);
  for top in (0..height).step_by(band_height as usize) {
    let band = paint(PageToRasterMapping {
      height_px: band_height.min(height - top),
      translate_x: mapping.translate_x - 0.5,
      translate_y: mapping.translate_y - 0.5 - top as f32,
      ..mapping
    })?;
    replace(&mut image, &band, 0, i64::from(top));
  }
  Some(image)
}

/// Realize a transformed backdrop directly in its output coordinate system.
/// Keep native filtering to one source lookup rather than transforming an
/// already sampled canvas. Blur-tier resolution follows the configured source;
/// the allocated output dimensions own the physical mapping on each axis.
pub(crate) fn rasterize_powerpoint_transformed_backdrop_source(
  items: &[DisplayItem<'static>],
  output_bounds: Rect,
  transform: super::Transform,
  source_pixels_per_point: f32,
  target_pixels_per_point: f32,
) -> Option<(
  DrawingRaster,
  super::drawingml_image_effects::EffectRasterScale,
)> {
  if items.iter().any(|item| !supported_raster_item(item))
    || !source_pixels_per_point.is_finite()
    || !target_pixels_per_point.is_finite()
    || source_pixels_per_point <= 0.0
    || target_pixels_per_point <= 0.0
    || target_pixels_per_point > source_pixels_per_point
    || !output_bounds.size.width.0.is_finite()
    || !output_bounds.size.height.0.is_finite()
    || output_bounds.size.width.0 <= 0.0
    || output_bounds.size.height.0 <= 0.0
  {
    return None;
  }
  let target_width = raster_pixel_extent(output_bounds.size.width.0, target_pixels_per_point);
  let target_height = raster_pixel_extent(output_bounds.size.height.0, target_pixels_per_point);
  let divisor = source_pixels_per_point / target_pixels_per_point;
  let width = (target_width as f32 * divisor).ceil() as u32;
  let height = (target_height as f32 * divisor).ceil() as u32;
  if u64::from(width) * u64::from(height) > MAX_FIXED_OUTPUT_EFFECT_RASTER_PIXELS as u64 {
    return None;
  }
  let mut pixmap = Surface::new(width, height)?;
  // As with sharp shadows, the physical source window retains the terminal
  // half sample removed from the PDF placement rectangle. The allocated
  // image dimensions determine each axis scale independently.
  let source_width_pt = output_bounds.size.width.0 + 0.5 / target_pixels_per_point;
  let source_height_pt = output_bounds.size.height.0 + 0.5 / target_pixels_per_point;
  let scale_x = target_width as f32 * divisor / source_width_pt;
  let scale_y = target_height as f32 * divisor / source_height_pt;
  let mapping = SkTransform::from_row(
    transform.m11 * scale_x,
    transform.m12 * scale_y,
    transform.m21 * scale_x,
    transform.m22 * scale_y,
    (transform.dx.0 - output_bounds.origin.x.0) * scale_x,
    (transform.dy.0 - output_bounds.origin.y.0) * scale_y,
  );
  let mut metrics = TextMetrics::new();
  for item in items {
    draw_display_item(
      &mut pixmap,
      item,
      mapping,
      None,
      RasterPrimitiveAntialiasing::PerPrimitive,
      &mut metrics,
    )?;
  }
  let source = pixmap.into_rgba();
  let image = if source_pixels_per_point == target_pixels_per_point {
    source
  } else {
    super::drawingml_image_effects::dpi_compensate_linear_hard(
      &source,
      source_pixels_per_point,
      target_pixels_per_point,
      target_width,
      target_height,
    )?
  };
  Some((
    DrawingRaster {
      image,
      fill_image: None,
      line_image: None,
      fill_line_image: None,
      children_image: None,
      pixels_per_point: target_pixels_per_point,
    },
    super::drawingml_image_effects::EffectRasterScale {
      x: scale_x / source_pixels_per_point,
      y: scale_y / source_pixels_per_point,
    },
  ))
}

/// Realizes a vector effect input at one fixed-output density and resolves it
/// onto the lower-density effect surface through Direct2D-style DPI
/// compensation.
///
/// This is distinct from rasterizing the display list directly at the target
/// density: fractional vector coverage is first quantized on the source
/// surface, then the associated-alpha pixels are linearly sampled at physical
/// pixel centers. Every separately addressable effect source is resolved by
/// the same mapping so fill/line references cannot drift from the root input.
pub(crate) fn rasterize_vector_items_for_effects_via_dpi_compensated_source_surface(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  source_pixels_per_point: f32,
  target_pixels_per_point: f32,
  extent: RasterSourceExtent,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<DrawingRaster> {
  if !target_pixels_per_point.is_finite() || target_pixels_per_point <= 0.0 {
    return None;
  }
  let target_width_px =
    raster_source_extent(raster_bounds.size.width.0, target_pixels_per_point, extent);
  let target_height_px =
    raster_source_extent(raster_bounds.size.height.0, target_pixels_per_point, extent);
  let raster = rasterize_vector_items_for_effects_at_pixels_per_point_with_extent_and_antialiasing(
    items,
    raster_bounds,
    effects,
    source_pixels_per_point,
    extent,
    primitive_antialiasing,
  )?;
  let resolve = |image: RgbaImage| {
    if (source_pixels_per_point - target_pixels_per_point).abs() <= f32::EPSILON
      && image.dimensions() == (target_width_px, target_height_px)
    {
      Some(image)
    } else {
      super::drawingml_image_effects::dpi_compensate_linear_hard(
        &image,
        source_pixels_per_point,
        target_pixels_per_point,
        target_width_px,
        target_height_px,
      )
    }
  };
  let resolve_optional = |image: Option<RgbaImage>| match image {
    Some(image) => Some(Some(resolve(image)?)),
    None => Some(None),
  };

  Some(DrawingRaster {
    image: resolve(raster.image)?,
    fill_image: resolve_optional(raster.fill_image)?,
    line_image: resolve_optional(raster.line_image)?,
    fill_line_image: resolve_optional(raster.fill_line_image)?,
    children_image: resolve_optional(raster.children_image)?,
    pixels_per_point: target_pixels_per_point,
  })
}

fn rasterize_vector_items_for_effects_impl_at_pixels_per_point_with_antialiasing(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  items_are_children_source: bool,
  pixels_per_point: f32,
  extent: RasterSourceExtent,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<DrawingRaster> {
  let requirements = super::drawingml_image_effects::source_requirements(effects);
  // A logical children source can only be produced while retaining the host
  // group's child display list. A leaf-shape raster must fail strictly here so
  // callers keep the original vector content rather than substituting an
  // empty source.
  if requirements.children && !items_are_children_source {
    return None;
  }
  let (image, pixels_per_point) =
    rasterize_vector_items_impl_at_pixels_per_point_with_extent_and_antialiasing(
      items,
      raster_bounds,
      pixels_per_point,
      extent,
      primitive_antialiasing,
    )?;
  let fill_image = if requirements.fill && items_are_children_source {
    Some(empty_raster_at_pixels_per_point(raster_bounds, pixels_per_point, extent)?.0)
  } else if requirements.fill {
    Some(rasterize_source_layer_at_pixels_per_point(
      items,
      raster_bounds,
      SourceLayer::Fill,
      pixels_per_point,
      extent,
      primitive_antialiasing,
    )?)
    .map(|layer| layer.0)
  } else {
    None
  };
  let line_image = if requirements.line && items_are_children_source {
    Some(empty_raster_at_pixels_per_point(raster_bounds, pixels_per_point, extent)?.0)
  } else if requirements.line {
    Some(rasterize_source_layer_at_pixels_per_point(
      items,
      raster_bounds,
      SourceLayer::Line,
      pixels_per_point,
      extent,
      primitive_antialiasing,
    )?)
    .map(|layer| layer.0)
  } else {
    None
  };
  Some(DrawingRaster {
    children_image: (requirements.children && items_are_children_source).then(|| image.clone()),
    fill_line_image: if requirements.fill_line && items_are_children_source {
      Some(empty_raster_at_pixels_per_point(raster_bounds, pixels_per_point, extent)?.0)
    } else {
      None
    },
    image,
    fill_image,
    line_image,
    pixels_per_point,
  })
}

pub(crate) fn rasterize_vector_items_for_effects_with_mapping(
  items: &[DisplayItem<'static>],
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  pixels_per_point: f32,
  mapping: PageToRasterMapping,
) -> Option<DrawingRaster> {
  let requirements = super::drawingml_image_effects::source_requirements(effects);
  if requirements.children {
    return None;
  }
  let image = rasterize_vector_items_impl_with_mapping(items, mapping)?;
  let layer = |source_layer| {
    let mut layer_items = Vec::new();
    for item in items {
      collect_source_layer_item(item, source_layer, &mut layer_items);
    }
    if layer_items.is_empty() {
      Some(RgbaImage::new(mapping.width_px, mapping.height_px))
    } else {
      rasterize_vector_items_impl_with_mapping(&layer_items, mapping)
    }
  };
  Some(DrawingRaster {
    image,
    fill_image: requirements
      .fill
      .then(|| layer(SourceLayer::Fill))
      .flatten(),
    line_image: requirements
      .line
      .then(|| layer(SourceLayer::Line))
      .flatten(),
    fill_line_image: None,
    children_image: None,
    pixels_per_point,
  })
}

pub(crate) fn rasterize_powerpoint_texture_overlay(
  path: &PathItem<'static>,
  anchor: Rect,
  effect: &super::drawingml_image_effects::ImageEffect,
  mapping: PageToRasterMapping,
) -> Option<RgbaImage> {
  use super::drawingml_image_effects::{
    EffectRasterScale, ImageEffectContentBounds, apply_clipped_fill_overlay,
  };
  let Fill::Texture(texture) = &path.fill else {
    return None;
  };
  let transform = texture.transform;
  if !path.closed || path.stroke.is_some() || transform.m12 != 0.0 || transform.m21 != 0.0 {
    return None;
  }
  let source = decode_effect_source_image(
    &texture.bytes,
    texture.content_type.as_deref(),
    Default::default(),
  )?;
  let tile_axis = |span: f32, samples: u32| {
    if !span.is_finite() || span <= 0.0 || samples == 0 {
      return None;
    }
    // A shrinking texture is reduced to a whole number of device pixels.
    // The brush then samples the reduced cell with its fractional phase.
    let period = if span < samples as f32 {
      span.round().max(1.0)
    } else {
      span
    };
    Some(((period as u32).min(samples), period))
  };
  let (width, period_x) = tile_axis(
    texture.tile_size.width.0 * transform.m11 * mapping.scale_x,
    source.width(),
  )?;
  let (height, period_y) = tile_axis(
    texture.tile_size.height.0 * transform.m22 * mapping.scale_y,
    source.height(),
  )?;
  let source = if (width, height) == source.dimensions() {
    source
  } else {
    resize_premultiplied_rgba_area(&source, width, height)
  };
  let tile = Surface::from_rgba(source);
  let origin_x =
    (texture.origin.x.0 * transform.m11 + transform.dx.0) * mapping.scale_x + mapping.translate_x;
  let origin_y =
    (texture.origin.y.0 * transform.m22 + transform.dy.0) * mapping.scale_y + mapping.translate_y;
  let paint = RasterPaint::image(
    tile,
    Extend::Repeat,
    ImageQuality::Medium,
    SkTransform::from_row(
      period_x / width as f32,
      0.0,
      0.0,
      period_y / height as f32,
      origin_x,
      origin_y,
    ),
  )?;
  let mut image = Surface::new(mapping.width_px, mapping.height_px)?;
  let rect = SkRect::from_xywh(0.0, 0.0, mapping.width_px as f32, mapping.height_px as f32)?;
  image.fill_rect(rect, &paint, SkTransform::identity());
  let device = SkTransform::from_row(
    mapping.scale_x,
    0.0,
    0.0,
    mapping.scale_y,
    mapping.translate_x,
    mapping.translate_y,
  );
  let outline = path_from_commands(&path.commands, &path.points, path.closed)?.transform(device)?;
  let outline = super::flatten_gdiplus_device_path(&raster_outline(&outline))?;
  let coverage = super::drawingml_mil_raster::rasterize_even_odd_8x4_path(
    &outline,
    mapping.width_px,
    mapping.height_px,
    255,
  )?;
  let mut image = image.into_rgba();
  let pt = crate::units::POINTS_PER_CSS_PIXEL;
  let scale = EffectRasterScale {
    x: mapping.scale_x * pt,
    y: mapping.scale_y * pt,
  };
  // The two fills each receive the same geometric coverage before blending.
  // Semi-transparent texture therefore contributes to A8 along the contour.
  apply_clipped_fill_overlay(
    &mut image,
    effect,
    ImageEffectContentBounds {
      left_px: (anchor.origin.x.0 * mapping.scale_x + mapping.translate_x) / scale.x,
      top_px: (anchor.origin.y.0 * mapping.scale_y + mapping.translate_y) / scale.y,
      width_px: anchor.size.width.0 / pt,
      height_px: anchor.size.height.0 / pt,
    },
    scale,
    &coverage,
  )?;
  Some(image)
}

fn enclosing_source_grid_mapping(
  bounds: Rect,
  origin: Point,
  dpi: f64,
  text_hinting: Option<RasterTextHinting>,
) -> Option<PageToRasterMapping> {
  let scale = dpi / 72.0;
  let axis = |near: f32, length: f32, anchor: f32| {
    let local = (f64::from(near) - f64::from(anchor)) * scale;
    // Subtracting the page anchor from f32 page coordinates can leave an
    // integral printer edge just outside its dot. Account for the precision
    // of the operands before enclosing genuinely fractional edges.
    let tolerance =
      f64::from(near.abs() + anchor.abs() + length.abs()) * f64::from(f32::EPSILON) * scale;
    let integral = |value: f64| {
      if (value - value.round()).abs() <= tolerance {
        value.round()
      } else {
        value
      }
    };
    let first = integral(local).floor();
    let last = integral(local + f64::from(length) * scale).ceil();
    let size = last - first;
    let translation = -f64::from(anchor) * scale - first;
    (size.is_finite()
      && size >= 1.0
      && size <= f64::from(u32::MAX)
      && (translation as f32).is_finite())
    .then_some((size as u32, translation as f32))
  };
  if !scale.is_finite() || scale <= 0.0 {
    return None;
  }
  let (width_px, translate_x) = axis(bounds.origin.x.0, bounds.size.width.0, origin.x.0)?;
  let (height_px, translate_y) = axis(bounds.origin.y.0, bounds.size.height.0, origin.y.0)?;
  Some(PageToRasterMapping {
    width_px,
    height_px,
    scale_x: scale as f32,
    scale_y: scale as f32,
    translate_x,
    translate_y,
    text_hinting: text_hinting.map(|mode| (mode, scale as f32)),
  })
}

pub(crate) fn rasterize_vector_items_for_effects_via_source_surface(
  items: &[DisplayItem<'static>],
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  source_surface: RasterSourceSurface,
  target_surface: RasterTargetSurface,
) -> Option<DrawingRaster> {
  let RasterSourceSurface {
    bounds: source_bounds,
    dpi: source_dpi,
    extent,
    device_grid_origin,
    text_hinting,
    primitive_antialiasing,
  } = source_surface;
  let source_pixels_per_point = (source_dpi / 72.0) as f32;
  let RasterTargetSurface {
    width_px: target_width_px,
    height_px: target_height_px,
    filter,
  } = target_surface;
  let requirements = super::drawingml_image_effects::source_requirements(effects);
  if requirements.fill || requirements.line || requirements.children {
    return None;
  }
  if source_bounds.size.width.0 <= 0.0
    || source_bounds.size.height.0 <= 0.0
    || !source_pixels_per_point.is_finite()
    || source_pixels_per_point <= 0.0
    || target_width_px == 0
    || target_height_px == 0
    || items.iter().any(|item| !supported_raster_item(item))
  {
    return None;
  }

  let source_extent = |length_pt: f32| {
    let length_px = length_pt * source_pixels_per_point;
    match extent {
      RasterSourceExtent::Outward => raster_pixel_extent(length_pt, source_pixels_per_point),
      RasterSourceExtent::InclusiveFarEdge => {
        inclusive_far_edge_raster_pixel_extent(length_pt, source_pixels_per_point)
      }
      RasterSourceExtent::Floor => length_px.floor().max(1.0) as u32,
      RasterSourceExtent::Round => length_px.round().max(1.0) as u32,
    }
  };
  // Reject an unbounded source before allocating. Malformed/zero group extents
  // can leave an unfitted coordinate range here; the fixed-output owner can
  // still render it with its bounded viewport mapping. Never silently lower
  // the requested source density or label an upscaled image as native output.
  let source_mapping = if let Some(origin) = device_grid_origin {
    enclosing_source_grid_mapping(source_bounds, origin, source_dpi, text_hinting)?
  } else {
    PageToRasterMapping {
      width_px: source_extent(source_bounds.size.width.0),
      height_px: source_extent(source_bounds.size.height.0),
      scale_x: source_pixels_per_point,
      scale_y: source_pixels_per_point,
      translate_x: -source_bounds.origin.x.0 * source_pixels_per_point,
      translate_y: -source_bounds.origin.y.0 * source_pixels_per_point,
      text_hinting: text_hinting.map(|mode| (mode, source_pixels_per_point)),
    }
  };
  let source_width_px = source_mapping.width_px;
  let source_height_px = source_mapping.height_px;
  if u64::from(source_width_px) * u64::from(source_height_px) > MAX_NATIVE_SOURCE_PIXELS {
    // An opaque black rectangle surface needs coverage only. Keep the same
    // working-byte ceiling with an A8 mask instead of allocating RGBA plus
    // another full-size associated-color plane. This preserves source density
    // for large table grids without expanding other effect allocations.
    if primitive_antialiasing != RasterPrimitiveAntialiasing::Aliased {
      return None;
    }
    let image = rasterize_black_rectangles_via_mask(
      items,
      source_mapping,
      RasterTargetSurface {
        width_px: target_width_px,
        height_px: target_height_px,
        filter,
      },
    )?;
    return Some(DrawingRaster {
      image,
      fill_image: None,
      line_image: None,
      fill_line_image: None,
      children_image: None,
      pixels_per_point: source_pixels_per_point,
    });
  }
  let mut realized_items;
  let items = if primitive_antialiasing == RasterPrimitiveAntialiasing::Direct2dStandard4 {
    realized_items = items.to_vec();
    realize_source_device_strokes(&mut realized_items, source_dpi)?;
    realized_items.as_slice()
  } else {
    items
  };
  let mut source =
    rasterize_vector_items_at_mapping(items, source_mapping, primitive_antialiasing)?;
  if std::env::var("OOXMLSDK_LOCKED_CANVAS_SOURCE_ALPHA_PROBE").as_deref() == Ok("wpf-gamma") {
    apply_wpf_grayscale_alpha_correction(&mut source);
  }
  if let Ok(path) = std::env::var("OOXMLSDK_LOCKED_CANVAS_SOURCE_DUMP_PROBE") {
    let _ = source.save(path);
  }
  Some(DrawingRaster {
    image: if filter == RasterResolveFilter::Area {
      resize_premultiplied_rgba_area(&source, target_width_px, target_height_px)
    } else if let Some(filter) = filter.image_filter() {
      resize_premultiplied_rgba(&source, target_width_px, target_height_px, filter)
    } else {
      source
    },
    fill_image: None,
    line_image: None,
    fill_line_image: None,
    children_image: None,
    pixels_per_point: source_pixels_per_point,
  })
}

fn rasterize_black_rectangles_via_mask(
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
  target: RasterTargetSurface,
) -> Option<RgbaImage> {
  if items.is_empty()
    || u64::from(mapping.width_px) * u64::from(mapping.height_px) > MAX_NATIVE_SOURCE_PIXELS * 4
    || !fixed_output_effect_raster_size_fits(target.width_px, target.height_px)
    || target.filter == RasterResolveFilter::Native
    || !items.iter().all(|item| {
      matches!(
        item,
        DisplayItem::Rect(RectItem {
          fill: Fill::Solid(Color {
            r: 0,
            g: 0,
            b: 0,
            a: 255
          }),
          stroke: None,
          ..
        })
      )
    })
  {
    return None;
  }
  let transform = SkTransform::from_row(
    mapping.scale_x,
    0.0,
    0.0,
    mapping.scale_y,
    mapping.translate_x,
    mapping.translate_y,
  );
  let mut rectangles = PathBuilder::new();
  for item in items {
    let DisplayItem::Rect(item) = item else {
      return None;
    };
    let bounds = item.bounds;
    rectangles.push_rect(SkRect::from_xywh(
      bounds.origin.x.0,
      bounds.origin.y.0,
      bounds.size.width.0,
      bounds.size.height.0,
    )?);
  }
  let coverage = path_coverage(
    &rectangles.finish()?,
    (mapping.width_px, mapping.height_px),
    FillRule::Winding,
    false,
    transform,
  )?;
  let resolved = if target.filter == RasterResolveFilter::Area {
    resize_coverage_area(&coverage, target.width_px, target.height_px)
  } else {
    image::imageops::resize(
      &coverage,
      target.width_px,
      target.height_px,
      target.filter.image_filter()?,
    )
  };
  Some(RgbaImage::from_fn(
    target.width_px,
    target.height_px,
    |x, y| image::Rgba([0, 0, 0, resolved.get_pixel(x, y)[0]]),
  ))
}

fn realize_source_device_strokes(items: &mut [DisplayItem<'static>], dpi: f64) -> Option<()> {
  use super::drawingml_device_stroke::TransformPrecision;
  for item in items {
    let stroke = match item {
      DisplayItem::Path(path) => path.stroke.as_mut(),
      DisplayItem::Rect(rect) => rect.stroke.as_mut(),
      DisplayItem::Line(line) => Some(&mut line.stroke),
      DisplayItem::Group(group) => {
        realize_source_device_strokes(&mut group.items, dpi)?;
        None
      }
      _ => None,
    };
    if let Some(source) = stroke.and_then(|stroke| stroke.drawingml_device.as_mut()) {
      source.realize(dpi, TransformPrecision::Paint)?;
    }
  }
  Some(())
}

/// A Word shape shadow realizes an existing pen at no less than one pixel of
/// the effect's output device, even when its source is painted at a higher
/// density. Same-options Office controls at 96/48/24 DPI distinguish this
/// minimum from both the base-surface pixel and an absent (`noFill`) pen.
/// This does not implement the separate rounding of wider device pens.
fn realize_effect_minimum_strokes(items: &mut [DisplayItem<'static>], pixels_per_point: f32) {
  let minimum_width = pixels_per_point.recip();
  for item in items {
    let stroke = match item {
      DisplayItem::Path(path) => path.stroke.as_mut(),
      DisplayItem::Rect(rect) => rect.stroke.as_mut(),
      DisplayItem::Line(line) => Some(&mut line.stroke),
      DisplayItem::Group(group) => {
        // This rasterizer accepts only simple groups, with geometry already
        // in page coordinates; transformed groups are rejected before drawing.
        realize_effect_minimum_strokes(&mut group.items, pixels_per_point);
        None
      }
      _ => None,
    };
    if let Some(stroke) = stroke
      && stroke.width.0.is_finite()
      && stroke.width.0 >= 0.0
      && stroke
        .drawingml_device
        .as_ref()
        .is_none_or(|source| source.realized_width_emu.is_none())
    {
      stroke.width.0 = stroke.width.0.max(minimum_width);
    }
  }
}

/// Rasterizes a standalone WordprocessingShape backdrop on its effect surface.
///
/// A shadow retains its antialiased base-resolution source through the
/// balanced-blur pre-scale. A glow instead wraps the primitive in an aliased
/// effect: its coverage is realized after the reduced-surface transform. These
/// owners differ at fractional edges and narrow tips, even with the same blur.
pub(crate) fn rasterize_word_shape_effect_source_via_base_surface(
  items: &[DisplayItem<'static>],
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  surface: WordShapeEffectSurface,
) -> Option<DrawingRaster> {
  let WordShapeEffectSurface {
    profile,
    base_bounds: base_surface_bounds,
    content_bounds,
    base_pixels_per_point,
    target_width_px,
    target_height_px,
    target_pixels_per_point,
  } = surface;
  let requirements = super::drawingml_image_effects::source_requirements(effects);
  if requirements != super::drawingml_image_effects::ImageEffectSourceRequirements::default()
    || target_width_px == 0
    || target_height_px == 0
    || !target_pixels_per_point.is_finite()
    || target_pixels_per_point <= 0.0
  {
    return None;
  }

  if profile == WordShapeEffectSourceProfile::Glow
    && target_pixels_per_point + f32::EPSILON < base_pixels_per_point
  {
    // Native GFX IEffectAliased/Blur observations and independent Word
    // star/triangle/ellipse, radius, phase and Print/Screen controls separate
    // this from resizing an already painted base bitmap. Bilinear sampling
    // creates fractional coverage outside an aliased edge; alphaOutset then
    // ceilings every nonzero sample, enlarging thin tips and sloping edges.
    // Realize the primitive on the selected effect lattice instead. The
    // continuous base rectangle owns the transform, while the caller owns
    // the independently rounded reduced bitmap allocation.
    let scale_x = target_width_px as f32 / base_surface_bounds.size.width.0;
    let scale_y = target_height_px as f32 / base_surface_bounds.size.height.0;
    let mapping = PageToRasterMapping {
      width_px: target_width_px,
      height_px: target_height_px,
      scale_x,
      scale_y,
      translate_x: -base_surface_bounds.origin.x.0 * scale_x,
      translate_y: -base_surface_bounds.origin.y.0 * scale_y,
      text_hinting: None,
    };
    let image = rasterize_picture_at_mapping(
      items,
      mapping,
      RasterPrimitiveAntialiasing::ExactAliasedFill,
    )?;
    return Some(DrawingRaster {
      image,
      fill_image: None,
      line_image: None,
      fill_line_image: None,
      children_image: None,
      pixels_per_point: target_pixels_per_point,
    });
  }

  let primitive_antialiasing = match profile {
    WordShapeEffectSourceProfile::Glow => RasterPrimitiveAntialiasing::Aliased,
    WordShapeEffectSourceProfile::OuterShadow => RasterPrimitiveAntialiasing::PerPrimitive,
  };
  let mut source_items = std::borrow::Cow::Borrowed(items);
  if profile == WordShapeEffectSourceProfile::OuterShadow {
    realize_effect_minimum_strokes(source_items.to_mut(), target_pixels_per_point);
  }
  let (mut source, _) =
    rasterize_vector_items_impl_at_pixels_per_point_with_extent_and_antialiasing(
      &source_items,
      base_surface_bounds,
      base_pixels_per_point,
      RasterSourceExtent::InclusiveFarEdge,
      primitive_antialiasing,
    )?;
  if profile == WordShapeEffectSourceProfile::Glow {
    normalize_word_shape_uniform_rect_source(
      &mut source,
      base_surface_bounds,
      content_bounds,
      base_pixels_per_point,
    );
  }
  let image = if source.dimensions() == (target_width_px, target_height_px) {
    source
  } else {
    // Direct2D's official balanced Gaussian contract uses trilinear filtering
    // for its internal pre-scale. `image::FilterType::Triangle` is not that
    // filter: on minification it widens its reconstruction support by the
    // scale ratio. Use the four neighboring texels at mapped pixel centers,
    // matching Direct2D's linear sampling stage while preserving associated
    // alpha through the interpolation. The source was allocated with an
    // inclusive far edge, so its terminal sample owns half a pixel rather than
    // a complete interval. The independent WPS shadow phase controls select
    // this same `extent - 0.5` mapping on both axes.
    resize_inclusive_far_edge_premultiplied_linear(&source, target_width_px, target_height_px)
  };
  Some(DrawingRaster {
    image,
    fill_image: None,
    line_image: None,
    fill_line_image: None,
    children_image: None,
    pixels_per_point: target_pixels_per_point,
  })
}

fn resize_inclusive_far_edge_premultiplied_linear(
  source: &RgbaImage,
  width: u32,
  height: u32,
) -> RgbaImage {
  let scale_x = (source.width() as f32 - 0.5).max(0.0) / width as f32;
  let scale_y = (source.height() as f32 - 0.5).max(0.0) / height as f32;
  RgbaImage::from_fn(width, height, |x, y| {
    let source_x = (x as f32 + 0.5).mul_add(scale_x, -0.5);
    let source_y = (y as f32 + 0.5).mul_add(scale_y, -0.5);
    bilinear_sample(source, source_x, source_y)
  })
}

fn normalize_word_shape_uniform_rect_source(
  source: &mut RgbaImage,
  source_bounds: Rect,
  content_bounds: Rect,
  pixels_per_point: f32,
) {
  let Some(color) = uniform_nontransparent_rectangle_color(source) else {
    return;
  };
  let near_sample = |value: f32| {
    let boundary = f64::from(value) - 0.5;
    let nearest = boundary.round();
    let tolerance = f64::from(f32::EPSILON) * boundary.abs().max(1.0) * 16.0;
    if (boundary - nearest).abs() <= tolerance {
      nearest as i64
    } else {
      boundary.ceil() as i64
    }
  };
  let left = near_sample((content_bounds.origin.x.0 - source_bounds.origin.x.0) * pixels_per_point);
  let top = near_sample((content_bounds.origin.y.0 - source_bounds.origin.y.0) * pixels_per_point);
  let width = (content_bounds.size.width.0 * pixels_per_point)
    .round()
    .max(1.0) as i64;
  let height = (content_bounds.size.height.0 * pixels_per_point)
    .round()
    .max(1.0) as i64;
  let right = left.saturating_add(width);
  let bottom = top.saturating_add(height);
  for (x, y, pixel) in source.enumerate_pixels_mut() {
    *pixel = if i64::from(x) >= left
      && i64::from(x) < right
      && i64::from(y) >= top
      && i64::from(y) < bottom
    {
      color
    } else {
      image::Rgba([0; 4])
    };
  }
}

fn uniform_nontransparent_rectangle_color(source: &RgbaImage) -> Option<image::Rgba<u8>> {
  let mut left = source.width();
  let mut top = source.height();
  let mut right = 0;
  let mut bottom = 0;
  let mut color = None;
  for (x, y, pixel) in source.enumerate_pixels() {
    if pixel[3] == 0 {
      continue;
    }
    if color.is_some_and(|color| color != *pixel) {
      return None;
    }
    color = Some(*pixel);
    left = left.min(x);
    top = top.min(y);
    right = right.max(x);
    bottom = bottom.max(y);
  }
  let color = color?;
  for (x, y, pixel) in source.enumerate_pixels() {
    let inside = x >= left && x <= right && y >= top && y <= bottom;
    if inside != (*pixel == color) {
      return None;
    }
  }
  Some(color)
}

fn apply_wpf_grayscale_alpha_correction(image: &mut RgbaImage) {
  // WPF Gamma.cpp uses its hard-coded gamma 2.2 polynomial table for
  // software grayscale glyph painting. Keep this temporary whole-surface
  // probe beside the source-surface experiment; the retained implementation
  // will apply the table only to independently rendered glyph primitives.
  const G1: f32 = 0.2031;
  const G2: f32 = -1.3864;
  const G3: f32 = 1.9851;
  const G4: f32 = -0.3501;
  for pixel in image.pixels_mut() {
    let alpha = pixel[3];
    if matches!(alpha, 0 | 255) {
      continue;
    }
    let a = f32::from(alpha) / 255.0;
    let f1 = a + a * (1.0 - a) * (G2 * a + G4);
    let f2 = a * (1.0 - a) * (G1 * a + G3);
    let table_f1 = (f1 * 255.0).round().clamp(0.0, 255.0) as u16;
    let table_f2 = (f2 * 255.0).round().clamp(0.0, 255.0) as u16;
    let luminance = (u16::from(pixel[0]) + u16::from(pixel[1]) * 2 + u16::from(pixel[2])) >> 2;
    pixel[3] = (table_f1 + ((table_f2 * luminance) >> 8)).min(255) as u8;
  }
}

/// GDI+ switches kernels according to the original printer surface.
pub(crate) fn resize_printer_bitmap(image: RgbaImage, (width, height): (u32, u32)) -> RgbaImage {
  use ooxmlsdk_render::gdiplus_resample::{
    GDIPLUS_BITMAP_AREA_THRESHOLD, resize_gdiplus_straight_rgba_bilinear,
  };
  if image.dimensions() == (width, height) {
    image
  } else if image.width().max(image.height()) < GDIPLUS_BITMAP_AREA_THRESHOLD {
    resize_gdiplus_straight_rgba_bilinear(image, (width, height))
  } else {
    resize_premultiplied_rgba_area(&image, width, height)
  }
}

/// Resolves the exact source area of each destination pixel. Word's grouped
/// story surface uses this box integral for both Screen and Print output.
/// Integer overlap weights preserve fractional boundary samples without a
/// floating point phase or an intermediate full-size premultiplied allocation.
pub(crate) fn resize_premultiplied_rgba_area(
  source: &RgbaImage,
  width: u32,
  height: u32,
) -> RgbaImage {
  resolve_premultiplied_rgba_area(
    source,
    width,
    height,
    [0, 0, u64::from(source.width()), u64::from(source.height())],
    1,
  )
}

pub(crate) fn resize_premultiplied_rgba_area_window(
  source: &RgbaImage,
  width: u32,
  height: u32,
  window: kurbo::Rect,
) -> RgbaImage {
  // Printer crop boundaries require fractional source samples. The integer
  // integral shares the same alpha and RGB rounding as a complete bitmap.
  const SUBPIXELS: u64 = 256;
  let fixed =
    |edge: f64, limit: u32| (edge.clamp(0.0, f64::from(limit)) * SUBPIXELS as f64).round() as u64;
  resolve_premultiplied_rgba_area(
    source,
    width,
    height,
    [
      fixed(window.x0, source.width()),
      fixed(window.y0, source.height()),
      fixed(window.x1, source.width()),
      fixed(window.y1, source.height()),
    ],
    SUBPIXELS,
  )
}

fn resolve_premultiplied_rgba_area(
  source: &RgbaImage,
  width: u32,
  height: u32,
  [x0, y0, x1, y1]: [u64; 4],
  subpixels: u64,
) -> RgbaImage {
  if x1 <= x0 || y1 <= y0 || width == 0 || height == 0 {
    return RgbaImage::new(width, height);
  }
  let sw = x1 - x0;
  let sh = y1 - y0;
  let dw = u64::from(width) * subpixels;
  let dh = u64::from(height) * subpixels;
  let x_base = x0 * u64::from(width);
  let y_base = y0 * u64::from(height);
  let area = sw * sh;
  RgbaImage::from_fn(width, height, |x, y| {
    let left = x_base + u64::from(x) * sw;
    let right = left + sw;
    let top = y_base + u64::from(y) * sh;
    let bottom = top + sh;
    let mut alpha_sum = 0_u64;
    let mut color_sum = [0_u64; 3];
    for sy in top / dh..bottom.div_ceil(dh) {
      let wy = bottom.min((sy + 1) * dh) - top.max(sy * dh);
      for sx in left / dw..right.div_ceil(dw) {
        let wx = right.min((sx + 1) * dw) - left.max(sx * dw);
        let pixel = source.get_pixel(sx as u32, sy as u32);
        let weight = wx * wy * u64::from(pixel[3]);
        alpha_sum += weight;
        for channel in 0..3 {
          color_sum[channel] += weight * u64::from(pixel[channel]);
        }
      }
    }
    if alpha_sum == 0 {
      return image::Rgba([0; 4]);
    }
    let alpha = ((alpha_sum + area / 2) / area) as u8;
    let color = color_sum.map(|sum| ((sum + alpha_sum / 2) / alpha_sum) as u8);
    image::Rgba([color[0], color[1], color[2], alpha])
  })
}

/// The same integer area integral for a coverage-only working surface.
fn resize_coverage_area(source: &image::GrayImage, width: u32, height: u32) -> image::GrayImage {
  if source.width() == 0 || source.height() == 0 || width == 0 || height == 0 {
    return image::GrayImage::new(width, height);
  }
  let sw = u64::from(source.width());
  let sh = u64::from(source.height());
  let dw = u64::from(width);
  let dh = u64::from(height);
  let area = sw * sh;
  image::GrayImage::from_fn(width, height, |x, y| {
    let left = u64::from(x) * sw;
    let right = left + sw;
    let top = u64::from(y) * sh;
    let bottom = top + sh;
    let mut sum = 0_u64;
    for sy in top / dh..bottom.div_ceil(dh) {
      let wy = bottom.min((sy + 1) * dh) - top.max(sy * dh);
      for sx in left / dw..right.div_ceil(dw) {
        let wx = right.min((sx + 1) * dw) - left.max(sx * dw);
        sum += wx * wy * u64::from(source.get_pixel(sx as u32, sy as u32)[0]);
      }
    }
    image::Luma([((sum + area / 2) / area) as u8])
  })
}

pub(crate) fn resize_premultiplied_rgba(
  source: &RgbaImage,
  width: u32,
  height: u32,
  filter: FilterType,
) -> RgbaImage {
  let associated = RgbaImage::from_fn(source.width(), source.height(), |x, y| {
    let pixel = source.get_pixel(x, y);
    let alpha = u16::from(pixel[3]);
    image::Rgba([
      ((u16::from(pixel[0]) * alpha + 127) / 255) as u8,
      ((u16::from(pixel[1]) * alpha + 127) / 255) as u8,
      ((u16::from(pixel[2]) * alpha + 127) / 255) as u8,
      pixel[3],
    ])
  });
  let mut resized = image::imageops::resize(&associated, width, height, filter);
  for pixel in resized.pixels_mut() {
    let alpha = u16::from(pixel[3]);
    if alpha == 0 {
      pixel.0[..3].fill(0);
      continue;
    }
    for channel in &mut pixel.0[..3] {
      *channel = ((u16::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
    }
  }
  resized
}

pub(crate) fn rasterize_vector_items_for_effects_at_bounded_pixels_per_point(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  max_pixels_per_point: f32,
) -> Option<DrawingRaster> {
  rasterize_vector_items_for_effects_at_bounded_pixels_per_point_with_antialiasing(
    items,
    raster_bounds,
    effects,
    max_pixels_per_point,
    RasterPrimitiveAntialiasing::PerPrimitive,
  )
}

/// Fixed-output density is independent from the interactive preview budget.
/// Keep the source origin/extent policy unchanged, with a separate allocation
/// ceiling for unusually large authored canvases.
pub(crate) fn rasterize_vector_items_for_effects_at_fixed_output_pixels_per_point(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  requested_pixels_per_point: f32,
) -> Option<DrawingRaster> {
  if !requested_pixels_per_point.is_finite()
    || requested_pixels_per_point <= 0.0
    || !raster_bounds.size.width.0.is_finite()
    || !raster_bounds.size.height.0.is_finite()
    || raster_bounds.size.width.0 <= 0.0
    || raster_bounds.size.height.0 <= 0.0
  {
    return None;
  }
  let pixels_per_point = fixed_output_effect_pixels_per_point(
    raster_bounds.size.width.0,
    raster_bounds.size.height.0,
    requested_pixels_per_point,
  )
  .min(requested_pixels_per_point);
  let width = raster_pixel_extent(raster_bounds.size.width.0, pixels_per_point);
  let height = raster_pixel_extent(raster_bounds.size.height.0, pixels_per_point);
  if u64::from(width) * u64::from(height) > MAX_FIXED_OUTPUT_EFFECT_RASTER_PIXELS as u64 {
    return None;
  }
  rasterize_vector_items_for_effects_at_pixels_per_point(
    items,
    raster_bounds,
    effects,
    pixels_per_point,
  )
}

pub(crate) fn rasterize_vector_items_for_effects_at_bounded_pixels_per_point_with_antialiasing(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  max_pixels_per_point: f32,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<DrawingRaster> {
  let pixels_per_point = effect_pixels_per_point_with_max(
    raster_bounds.size.width.0,
    raster_bounds.size.height.0,
    max_pixels_per_point,
  );
  rasterize_vector_items_for_effects_at_pixels_per_point_with_extent_and_antialiasing(
    items,
    raster_bounds,
    effects,
    pixels_per_point,
    RasterSourceExtent::Outward,
    primitive_antialiasing,
  )
}

/// Rasterizes an effect source in its own stable coordinate system.
///
/// Direct2D effect inputs are images with local bounds.  Their pixels must not
/// inherit the origin of a later glow, shadow, or reflection output surface:
/// changing an effect radius would otherwise move the vector sample lattice
/// before the effect is evaluated.  The one-device-pixel guard reproduces the
/// source allocation used by Word's near-zero spatial-effect branch; the
/// caller-provided display bounds then select the local bitmap transported into
/// the independently allocated effect output.
pub(crate) fn rasterize_vector_items_for_effects_as_local_source_at_pixels_per_point_with_antialiasing(
  items: &[DisplayItem<'static>],
  source_bounds: Rect,
  source_display_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  pixels_per_point: f32,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<DrawingRaster> {
  if !pixels_per_point.is_finite()
    || pixels_per_point <= 0.0
    || source_bounds.size.width.0 <= 0.0
    || source_bounds.size.height.0 <= 0.0
    || source_display_bounds.size.width.0 <= 0.0
    || source_display_bounds.size.height.0 <= 0.0
  {
    return None;
  }

  // Allocate the guard in device pixels. Subtracting 1/scale in page-space
  // f32 and scaling that rounded origin back loses a fraction of a sample:
  // merely translating the same source can then change its edge coverage.
  let mapping = PageToRasterMapping {
    width_px: raster_source_extent(
      source_bounds.size.width.0,
      pixels_per_point,
      RasterSourceExtent::Outward,
    )
    .checked_add(2)?,
    height_px: raster_source_extent(
      source_bounds.size.height.0,
      pixels_per_point,
      RasterSourceExtent::Outward,
    )
    .checked_add(2)?,
    scale_x: pixels_per_point,
    scale_y: pixels_per_point,
    translate_x: 1.0 - source_bounds.origin.x.0 * pixels_per_point,
    translate_y: 1.0 - source_bounds.origin.y.0 * pixels_per_point,
    text_hinting: None,
  };
  let requirements = super::drawingml_image_effects::source_requirements(effects);
  if requirements.children {
    return None;
  }
  let render = |items: &[DisplayItem<'static>]| {
    rasterize_vector_items_at_mapping(items, mapping, primitive_antialiasing)
  };
  let layer = |kind| {
    let mut layer_items = Vec::new();
    for item in items {
      collect_source_layer_item(item, kind, &mut layer_items);
    }
    render(&layer_items)
  };
  let raster = DrawingRaster {
    image: render(items)?,
    fill_image: if requirements.fill {
      Some(layer(SourceLayer::Fill)?)
    } else {
      None
    },
    line_image: if requirements.line {
      Some(layer(SourceLayer::Line)?)
    } else {
      None
    },
    fill_line_image: None,
    children_image: None,
    pixels_per_point,
  };

  let rounded_nonnegative = |value: f32| {
    value
      .is_finite()
      .then(|| value.round())
      .filter(|value| *value >= 0.0)
      .map(|value| value as u32)
  };
  let crop_left = rounded_nonnegative(
    (source_display_bounds.origin.x.0 - source_bounds.origin.x.0) * pixels_per_point + 1.0,
  )?;
  let crop_top = rounded_nonnegative(
    (source_display_bounds.origin.y.0 - source_bounds.origin.y.0) * pixels_per_point + 1.0,
  )?;
  let crop_width =
    rounded_nonnegative(source_display_bounds.size.width.0 * pixels_per_point)?.max(1);
  let crop_height =
    rounded_nonnegative(source_display_bounds.size.height.0 * pixels_per_point)?.max(1);

  crop_drawing_raster(raster, crop_left, crop_top, crop_width, crop_height)
}

fn crop_drawing_raster(
  mut raster: DrawingRaster,
  left: u32,
  top: u32,
  width: u32,
  height: u32,
) -> Option<DrawingRaster> {
  let crop = |image: RgbaImage| {
    let right = left.checked_add(width)?;
    let bottom = top.checked_add(height)?;
    if right > image.width() || bottom > image.height() {
      return None;
    }
    Some(image::imageops::crop_imm(&image, left, top, width, height).to_image())
  };
  let crop_optional = |image: Option<RgbaImage>| match image {
    Some(image) => Some(Some(crop(image)?)),
    None => Some(None),
  };
  raster.image = crop(raster.image)?;
  raster.fill_image = crop_optional(raster.fill_image)?;
  raster.line_image = crop_optional(raster.line_image)?;
  raster.fill_line_image = crop_optional(raster.fill_line_image)?;
  raster.children_image = crop_optional(raster.children_image)?;
  Some(raster)
}

/// Places every logical source plane at the same coordinate on a transparent
/// effect working surface.  `replace` is intentional: the destination is an
/// allocation boundary, not another compositing operation.
pub(crate) fn place_drawing_raster_on_transparent_surface(
  mut raster: DrawingRaster,
  width: u32,
  height: u32,
  left: u32,
  top: u32,
) -> Option<DrawingRaster> {
  let place = |image: RgbaImage| {
    let right = left.checked_add(image.width())?;
    let bottom = top.checked_add(image.height())?;
    if width == 0 || height == 0 || right > width || bottom > height {
      return None;
    }
    let mut output = RgbaImage::new(width, height);
    replace(&mut output, &image, i64::from(left), i64::from(top));
    Some(output)
  };
  let place_optional = |image: Option<RgbaImage>| match image {
    Some(image) => Some(Some(place(image)?)),
    None => Some(None),
  };
  raster.image = place(raster.image)?;
  raster.fill_image = place_optional(raster.fill_image)?;
  raster.line_image = place_optional(raster.line_image)?;
  raster.fill_line_image = place_optional(raster.fill_line_image)?;
  raster.children_image = place_optional(raster.children_image)?;
  Some(raster)
}

/// The physical face and material paint of a single DrawingML solid. A picture
/// fill may lower to several clipped tiles beneath the vector outline.
#[derive(Clone, Copy)]
pub(crate) struct ShapeSurfacePaint<'a> {
  path: &'a PathItem<'static>,
  tiles: &'a [DisplayItem<'static>],
  paint_paths: &'a [DisplayItem<'static>],
  decoration: &'a [DisplayItem<'static>],
  decoration_to_page: Affine,
  flat_plane: bool,
  unlit_label: bool,
}

impl<'a> ShapeSurfacePaint<'a> {
  pub(crate) fn from_path(path: &'a PathItem<'static>) -> Self {
    Self {
      path,
      tiles: &[],
      paint_paths: &[],
      decoration: &[],
      decoration_to_page: Affine::IDENTITY,
      flat_plane: false,
      unlit_label: false,
    }
  }

  pub(crate) fn from_items(items: &'a [DisplayItem<'static>]) -> Option<Self> {
    let (DisplayItem::Path(path), tiles) = items.split_last()? else {
      return None;
    };
    if tiles.is_empty() {
      return Some(Self::from_path(path));
    }
    (path.closed
      && matches!(path.fill, Fill::None)
      && tiles.iter().all(|item| {
        matches!(item, DisplayItem::Image(image) if !image.clip_path.is_empty() && image.clip_path == path.commands)
      }))
      .then_some(Self { tiles, ..Self::from_path(path) })
  }

  /// A compound solid draws its original paths into one material texture.
  /// Its independently assembled silhouette supplies only the mesh.
  pub(crate) fn from_painted_paths(
    path: &'a PathItem<'static>,
    paint_paths: &'a [DisplayItem<'static>],
  ) -> Self {
    Self {
      paint_paths,
      ..Self::from_path(path)
    }
  }

  pub(crate) fn with_slide_label(
    self,
    decoration: &'a [DisplayItem<'static>],
    decoration_to_page: Affine,
    flat_plane: bool,
    prelit_label: bool,
  ) -> Self {
    Self {
      decoration,
      decoration_to_page,
      flat_plane,
      unlit_label: flat_plane || prelit_label,
      ..self
    }
  }

  pub(crate) fn unoutlined_caster(items: &'a [DisplayItem<'static>]) -> Option<&'a [PathCommand]> {
    let surface = Self::from_items(items)?;
    let path = surface.path;
    (path.closed
      && !path.commands.is_empty()
      && path.stroke.is_none()
      && (!surface.tiles.is_empty() || !matches!(path.fill, Fill::None)))
    .then_some(path.commands.as_slice())
  }

  pub(crate) fn uniform_opacity(self) -> Option<f32> {
    (self.tiles.is_empty() && self.path.stroke.is_none())
      .then(|| uniform_fill_opacity(&self.path.fill))
      .flatten()
  }

  /// A uniform opaque fill uses the solid's multisample mesh for its edge
  /// coverage. Clipping the material to the source path would apply the
  /// antialiased silhouette a second time along the bevel.
  pub(crate) fn unclipped_bevel_material_texture(
    self,
    plan: super::drawingml_3d::TextMaterialTexturePlan,
  ) -> Option<super::drawingml_3d::TextMaterialTexture> {
    let path = self.path;
    if !self.tiles.is_empty()
      || !self.paint_paths.is_empty()
      || !self.decoration.is_empty()
      || !path.closed
    {
      return None;
    }
    if path.stroke.is_none()
      && let Fill::Solid(Color { r, g, b, a: 255 }) = path.fill
    {
      return Some(super::drawingml_3d::TextMaterialTexture::from_opaque_color(
        crate::model::RgbColor { r, g, b },
      ));
    }
    // PowerPoint gives an opaque linear gradient the same silhouette as
    // a solid of the same shape. Let the bevel mesh clip the brush once,
    // including on sloping and curved edges. A rectangle already covers
    // its texture domain even when the paint itself is translucent.
    if self.uniform_opacity() != Some(1.0) {
      super::drawingml_geometry::axis_aligned_rectangle_path_bounds(&path.commands)?;
    }
    unclipped_fill_material_texture(path, plan)
  }

  pub(crate) fn has_picture_fill(self) -> bool {
    !self.tiles.is_empty()
  }

  pub(crate) fn mesh_path(self) -> std::borrow::Cow<'a, PathItem<'static>> {
    if self.tiles.is_empty() {
      return std::borrow::Cow::Borrowed(self.path);
    }
    // The closed image clip fills the mesh. Its opaque geometry marker is
    // never painted; the material samples the original tiles and outline.
    let mut face = self.path.clone();
    face.fill = Fill::Solid(Color {
      r: 0,
      g: 0,
      b: 0,
      a: 255,
    });
    std::borrow::Cow::Owned(face)
  }
}

/// The chart mesh clips its brush at each MSAA sample. Sampling a texture
/// that already contains the polygon's antialiased edge applies coverage
/// twice; a solid opaque series in Word has just nine distinct alpha values.
pub(crate) fn chart_fill_material_texture(
  path: &PathItem<'static>,
  plan: super::drawingml_3d::TextMaterialTexturePlan,
) -> Option<super::drawingml_3d::TextMaterialTexture> {
  unclipped_fill_material_texture(path, plan)
    .or_else(|| rasterize_shape_surface_material_texture(ShapeSurfacePaint::from_path(path), plan))
}

fn unclipped_fill_material_texture(
  path: &PathItem<'static>,
  plan: super::drawingml_3d::TextMaterialTexturePlan,
) -> Option<super::drawingml_3d::TextMaterialTexture> {
  let mut paint = match &path.fill {
    Fill::Solid(color) if path.stroke.is_none() => solid_paint(*color),
    Fill::Gradient(gradient) if path.stroke.is_none() && gradient.path.is_none() => {
      linear_gradient_paint(gradient, path.bounds)?
    }
    _ => return None,
  };
  let mut pixmap = Surface::new(plan.width, plan.height)?;
  let t = plan.page_to_texture;
  paint.transform(SkTransform::from_row(
    t.sx,
    t.ky,
    t.kx,
    t.sy,
    t.tx - 0.5,
    t.ty - 0.5,
  ));
  let rect = SkRect::from_xywh(0.0, 0.0, plan.width as f32, plan.height as f32)?;
  pixmap.fill_rect(rect, &paint, SkTransform::identity());
  plan.finish(pixmap)
}

/// Paint directly on the independently allocated 3-D material bitmap. This
/// does not resize a completed effect source or change the geometry grid.
pub(crate) fn rasterize_shape_surface_material_texture(
  surface: ShapeSurfacePaint<'_>,
  plan: super::drawingml_3d::TextMaterialTexturePlan,
) -> Option<super::drawingml_3d::TextMaterialTexture> {
  let mut pixmap = Surface::new(plan.width, plan.height)?;
  // The mesh already carries the full line and cap coverage. A uniform pen
  // supplies the same material at every surface sample, even on a hairline.
  if !surface.flat_plane
    && let [DisplayItem::Path(path)] = surface.paint_paths
    && surface.decoration.is_empty()
    && !path.closed
    && matches!(path.fill, Fill::None)
    && let Some(stroke) = &path.stroke
    && stroke.gradient.is_none()
    && stroke.pattern.is_none()
  {
    let color = stroke.color;
    pixmap.fill(AlphaColor::from_rgba8(color.r, color.g, color.b, color.a));
    return plan.finish(pixmap);
  }
  let t = plan.page_to_texture;
  let transform = SkTransform::from_row(t.sx, t.ky, t.kx, t.sy, t.tx, t.ty);
  for tile in surface.tiles {
    let DisplayItem::Image(image) = tile else {
      return None;
    };
    let source = decode_effect_image_item(image, None)?;
    draw_material_image(&mut pixmap, image, source, transform)?;
  }
  if surface.paint_paths.is_empty() {
    paint_surface_path(&mut pixmap, surface.path, plan, surface.flat_plane)?;
  } else {
    for item in surface.paint_paths {
      let DisplayItem::Path(path) = item else {
        return None;
      };
      paint_surface_path(&mut pixmap, path, plan, surface.flat_plane)?;
    }
  }
  if surface.decoration.is_empty() {
    return plan.finish(pixmap);
  }
  let mut label = if surface.unlit_label {
    Some(Surface::new(plan.width, plan.height)?)
  } else {
    None
  };
  let paint = label.as_mut().unwrap_or(&mut pixmap);

  let mut metrics = TextMetrics::new();
  if !surface.decoration.iter().all(supported_raster_item) {
    return None;
  }
  let [xx, yx, xy, yy, dx, dy] = surface.decoration_to_page.as_coeffs().map(|v| v as f32);
  let decoration_to_page = SkTransform::from_row(xx, yx, xy, yy, dx, dy);
  for top in (0..plan.height).step_by(64) {
    let rows = (plan.height - top).min(64);
    let mut samples = Surface::new(plan.width.checked_mul(8)?, rows * 4)?;
    let decoration_to_texture = material_band_transform(plan, top).pre_concat(decoration_to_page);
    for item in surface.decoration {
      samples.fill(AlphaColor::TRANSPARENT);
      draw_display_item(
        &mut samples,
        item,
        decoration_to_texture,
        None,
        RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
        &mut metrics,
      )?;
      composite_material_sample_band(paint, &samples, top);
    }
  }
  plan.finish_with_label(pixmap, label)
}

fn material_band_transform(
  plan: super::drawingml_3d::TextMaterialTexturePlan,
  top: u32,
) -> SkTransform {
  let t = plan.page_to_texture;
  SkTransform::from_row(
    t.sx * 8.0,
    t.ky * 4.0,
    t.kx * 8.0,
    t.sy * 4.0,
    t.tx * 8.0 - 4.0,
    t.ty * 4.0 - (top * 4) as f32 - 2.0,
  )
}

fn paint_surface_path(
  pixmap: &mut Surface,
  path: &PathItem<'static>,
  plan: super::drawingml_3d::TextMaterialTexturePlan,
  flat_plane: bool,
) -> Option<()> {
  if path.stroke.is_none() && matches!(path.fill, Fill::None) {
    return Some(());
  }
  let mut fill = path.clone();
  fill.stroke = None;
  let mut line = path.clone();
  line.fill = Fill::None;
  // The 3-D material brush grows the pen by one printer dot on each side.
  // The physical mesh and effect caster use the unexpanded pen.
  if !flat_plane
    && let Some(stroke) = line.stroke.as_mut()
    && stroke.width.0.is_finite()
    && stroke.width.0 > 0.0
  {
    stroke.width.0 += 2.0 * crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
  }
  let sample_width = plan.width.checked_mul(8)?;
  for top in (0..plan.height).step_by(64) {
    let rows = (plan.height - top).min(64);
    let mut samples = Surface::new(sample_width, rows * 4)?;
    let transform = material_band_transform(plan, top);
    for layer in [&fill, &line] {
      if layer.stroke.is_none() && matches!(layer.fill, Fill::None) {
        continue;
      }
      if layer.stroke.is_some() && !matches!(fill.fill, Fill::None) {
        samples.fill(AlphaColor::TRANSPARENT);
      }
      draw_path(
        &mut samples,
        layer,
        transform,
        RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
      )?;
      composite_material_sample_band(pixmap, &samples, top);
    }
  }
  Some(())
}

/// Paint an image on the allocated solid material. Word resolves each
/// minified source axis with WIC Fant before the texture brush samples it.
fn draw_material_image(
  pixmap: &mut Surface,
  image: &ImageItem<'static>,
  source: RgbaImage,
  transform: SkTransform,
) -> Option<()> {
  let region = image_raster_sample_region(image, transform, pixmap.width(), pixmap.height());
  if image
    .crop
    .is_some_and(|crop| crop != super::ImageCrop::default())
    || image.rotation_degrees.abs() > f32::EPSILON
  {
    return draw_decoded_image_on_sample_region(
      pixmap,
      image,
      transform,
      RasterPrimitiveAntialiasing::PerPrimitive,
      region,
      &source,
      (source.width() as f32, source.height() as f32),
    );
  }
  let frame_width = image.bounds.size.width.0 * transform.sx;
  let frame_height = image.bounds.size.height.0 * transform.sy;
  let width = frame_width.round().clamp(1.0, source.width() as f32) as u32;
  let height = frame_height.round().clamp(1.0, source.height() as f32) as u32;
  // WIC resolves a minified axis to whole texels. The texture brush places
  // those texels at unit pitch from the fractional start of the image frame.
  // Scaling them back to its fractional width would resample a second time.
  let sample_span = (
    if width < source.width() {
      frame_width
    } else {
      source.width() as f32
    },
    if height < source.height() {
      frame_height
    } else {
      source.height() as f32
    },
  );
  let source = if (width, height) == source.dimensions() {
    source
  } else {
    fant::resize_premultiplied_rgba_fant(&source, width, height)?
  };
  draw_decoded_image_on_sample_region(
    pixmap,
    image,
    transform,
    RasterPrimitiveAntialiasing::PerPrimitive,
    region,
    &source,
    sample_span,
  )
}

/// GDI+ draws a closed solid pen as a one-device-pixel stroke when both
/// transformed pen axes are at most 1.5 pixels. Public DrawPath controls
/// reproduce the same surface down to zero width at nine anisotropic scales.
/// The material outline fits its own painted bounds, independently of the
/// wider flat quad used to place the picture brush.
fn picture_material_hairline(
  outline: &PathItem<'static>,
  width: u32,
  height: u32,
) -> Option<(Path, Color)> {
  let stroke = outline.stroke.as_ref()?;
  if stroke.resolved_dash().is_some()
    || stroke.pattern.is_some()
    || stroke.gradient.is_some()
    || stroke.alignment == Some(super::StrokeAlignment::Inside)
    || stroke
      .compound
      .is_some_and(|value| value != super::StrokeCompound::Single)
  {
    return None;
  }
  let bounds = super::drawingml_stroke::path_stroke_bounds(outline, stroke)?;
  let sx = width as f32 / bounds.size.width.0;
  let sy = height as f32 / bounds.size.height.0;
  if stroke.width.0 * sx.max(sy) > 1.5 {
    return None;
  }
  let centerline = path_from_commands(&outline.commands, &outline.points, true)?.transform(
    SkTransform::from_row(
      sx,
      0.0,
      0.0,
      sy,
      -bounds.origin.x.0 * sx,
      -bounds.origin.y.0 * sy,
    ),
  )?;
  let pen = SkStroke {
    width: 1.0,
    ..resolved_sk_stroke(stroke)
  };
  let path = expanded_stroke_path(&centerline, &pen, SkTransform::from_scale(8.0, 4.0))?;
  Some((path, stroke.color))
}

/// PowerPoint paints a flat picture's pen outside its clip. Realize its
/// centerline before rasterizing so the material, silhouette and shadow caster
/// all consume the same frame.
pub(crate) fn realize_flat_slide_picture_outline(
  items: &mut [DisplayItem<'static>],
  shape: &a::Shape3DType,
) {
  if !picture_has_flat_surface(shape) {
    return;
  }
  let Some(DisplayItem::Path(outline)) = items.last_mut() else {
    return;
  };
  if matches!(outline.fill, Fill::None)
    && let Some((commands, bounds)) =
      super::drawingml_stroke::closed_shape_pen_geometry(outline, true)
  {
    outline.commands = commands;
    outline.points.clear();
    outline.bounds = bounds;
  }
}

/// Beyond eight pixels of Gaussian sigma the picture's inset mask is painted
/// on a reduced grid. The unfiltered blip still owns color and final alpha.
/// A moving interior edge advances in pairs of output pixels, with opposite
/// phases for even and odd supports. The blur's input padding sets that phase.
pub(crate) fn apply_word_picture_soft_edge(
  image: &mut RgbaImage,
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
  radius_pt: f32,
  pixels_per_point: f32,
) {
  use super::drawingml_image_effects::{
    EffectRasterScale, apply_soft_edge_on_raster, bilinear_sample_gray, soft_edge_mask,
  };

  let radius = radius_pt * pixels_per_point;
  let support_x = radius_pt * mapping.scale_x;
  let support_y = radius_pt * mapping.scale_y;
  if support_x.max(support_y) <= 24.0
    || radius > image.width().min(image.height()) as f32
    || !radius.is_finite()
  {
    apply_soft_edge_on_raster(image, radius, EffectRasterScale::default());
    return;
  }
  let (width_px, sx, left) = reduced_soft_edge_axis(mapping.width_px, support_x);
  let (height_px, sy, top) = reduced_soft_edge_axis(mapping.height_px, support_y);
  let reduced = PageToRasterMapping {
    width_px,
    height_px,
    scale_x: mapping.scale_x * sx,
    scale_y: mapping.scale_y * sy,
    translate_x: (mapping.translate_x + left) * sx,
    translate_y: (mapping.translate_y + top) * sy,
    text_hinting: None,
  };
  if fixed_output_effect_raster_size_fits(width_px, height_px)
    && let Some(source) =
      rasterize_picture_at_mapping(items, reduced, RasterPrimitiveAntialiasing::PerPrimitive)
  {
    let mask = soft_edge_mask(
      &source,
      radius_pt,
      EffectRasterScale {
        x: reduced.scale_x,
        y: reduced.scale_y,
      },
    );
    for (x, y, pixel) in image.enumerate_pixels_mut() {
      let sample = bilinear_sample_gray(
        &mask,
        (x as f32 + left + 0.5).mul_add(sx, -0.5),
        (y as f32 + top + 0.5).mul_add(sy, -0.5),
      );
      pixel[3] = ((u16::from(pixel[3]) * u16::from(sample[0]) + 127) / 255) as u8;
    }
  } else {
    apply_soft_edge_on_raster(image, radius, EffectRasterScale::default());
  }
}

fn reduced_soft_edge_axis(length: u32, support: f32) -> (u32, f32, f32) {
  let guard = support.floor() + 1.0;
  let extent = length as f32 + 2.0 * guard;
  let reduced = (extent * 0.5).ceil() as u32;
  (reduced, reduced as f32 / extent, guard)
}

fn supports_bicubic_picture(image: &ImageItem<'_>) -> bool {
  image.rotation_degrees.abs() <= f32::EPSILON
    && image
      .crop
      .is_none_or(|crop| crop == super::ImageCrop::default())
}

/// A flat Word picture samples its texture on the completed filter grid.
/// The GDI+ scanline phase applies to the picture, independently of its mask.
pub(crate) fn rasterize_picture_at_mapping(
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
  fallback: RasterPrimitiveAntialiasing,
) -> Option<RgbaImage> {
  if let [DisplayItem::Image(image)] = items
    && supports_bicubic_picture(image)
  {
    let source = decode_effect_image_item(image, Some([mapping.width_px, mapping.height_px]))?;
    let mut target = Surface::new(mapping.width_px, mapping.height_px)?;
    let transform = SkTransform::from_row(
      mapping.scale_x,
      0.0,
      0.0,
      mapping.scale_y,
      mapping.translate_x,
      mapping.translate_y,
    );
    bicubic::draw_picture(
      &mut target,
      &source,
      image,
      transform,
      0.0,
      bicubic::PictureBoundary::Effect,
    )?;
    return Some(target.into_rgba());
  }
  rasterize_vector_items_at_mapping(items, mapping, fallback)
}

/// Paint layers making up a picture's 3-D face, in DrawingML paint order.
#[derive(Clone, Copy)]
pub(crate) struct PictureSurfacePaint<'a> {
  image: &'a ImageItem<'static>,
  background: Option<&'a PathItem<'static>>,
  outline: Option<&'a PathItem<'static>>,
}

impl<'a> PictureSurfacePaint<'a> {
  pub(crate) fn from_items(items: &'a [DisplayItem<'static>]) -> Option<Self> {
    use DisplayItem::{Image, Path};
    let (background, image, outline) = match items {
      [Image(image)] => (None, image, None),
      [Path(fill), Image(image)] => (Some(fill), image, None),
      [Image(image), Path(line)] => (None, image, Some(line)),
      [Path(fill), Image(image), Path(line)] => (Some(fill), image, Some(line)),
      _ => return None,
    };
    if background.is_some_and(|path| !path.closed || path.stroke.is_some())
      || outline.is_some_and(|path| !path.closed || !matches!(path.fill, Fill::None))
    {
      return None;
    }
    Some(Self {
      image,
      background,
      outline,
    })
  }

  pub(crate) fn slide_face(
    self,
    path: &[PathCommand],
    shape: &a::Shape3DType,
  ) -> Option<(Vec<PathCommand>, Rect)> {
    let pen = self.outline.and_then(|path| path.stroke.as_ref());
    if let Some(quad) = flat_picture_quad(self.image, pen, shape) {
      return Some(quad);
    }
    match self.outline {
      Some(outline) if super::drawingml_3d::shape_has_bevel_height(shape) => {
        super::drawingml_stroke::beveled_picture_pen_geometry(outline)
      }
      Some(outline) => super::drawingml_stroke::closed_shape_pen_geometry(outline, true),
      None => Some((path.to_vec(), self.image.bounds)),
    }
  }

  pub(crate) fn supports_material_texture(self) -> bool {
    supports_bicubic_picture(self.image)
  }

  pub(crate) fn slide_texture(
    self,
    plan: super::drawingml_3d::TextMaterialTexturePlan,
    shape: &a::Shape3DType,
  ) -> Option<super::drawingml_3d::TextMaterialTexture> {
    // The bitmap under a solid frame bleeds one printer dot into the pen
    // on each edge. Its outline retains the authored centerline.
    let outset = if self.outline.is_some() && !picture_has_flat_surface(shape) {
      crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI
    } else {
      0.0
    };
    let boundary = if self.outline.is_some() || self.background.is_some() {
      bicubic::PictureBoundary::PaintedFrame
    } else if picture_has_flat_surface(shape) {
      bicubic::PictureBoundary::FlatPicture
    } else {
      // The solid already clips the front at its physical mesh. Applying
      // the same edge to the material alpha would multiply its coverage.
      bicubic::PictureBoundary::SolidMesh
    };
    self.material_texture(plan, Some((outset, boundary)))
  }

  fn material_texture(
    self,
    plan: super::drawingml_3d::TextMaterialTexturePlan,
    bicubic_picture: Option<(f32, bicubic::PictureBoundary)>,
  ) -> Option<super::drawingml_3d::TextMaterialTexture> {
    let image = self.image;
    if !self.supports_material_texture() {
      return None;
    }
    let t = plan.page_to_texture;
    let source = decode_effect_image_item(image, Some([plan.width, plan.height]))?;
    let mut pixmap = Surface::new(plan.width, plan.height)?;
    let transform = SkTransform::from_row(t.sx, t.ky, t.kx, t.sy, t.tx, t.ty);
    if let Some(fill) = self.background {
      draw_path(
        &mut pixmap,
        fill,
        transform,
        RasterPrimitiveAntialiasing::PerPrimitive,
      )?;
    }
    if let Some((outset, boundary)) = bicubic_picture {
      if self
        .background
        .is_some_and(|path| !matches!(path.fill, Fill::None))
      {
        let mut layer = Surface::new(plan.width, plan.height)?;
        bicubic::draw_picture(&mut layer, &source, image, transform, outset, boundary)?;
        pixmap.composite(&layer, None);
      } else {
        bicubic::draw_picture(&mut pixmap, &source, image, transform, outset, boundary)?;
      }
    } else {
      draw_material_image(&mut pixmap, image, source, transform)?;
    }
    let Some(outline) = self.outline else {
      return plan.finish(pixmap);
    };
    let hairline = picture_material_hairline(outline, plan.width, plan.height);
    let sample_width = plan.width.checked_mul(8)?;
    for top in (0..plan.height).step_by(64) {
      let rows = (plan.height - top).min(64);
      let mut samples = Surface::new(sample_width, rows * 4)?;
      let band_y = (top * 4) as f32 + 2.0;
      if let Some((path, color)) = &hairline {
        let band = SkTransform::from_row(8.0, 0.0, 0.0, 4.0, -4.0, -band_y);
        let mask = office_8x4_sample_mask(&samples, path, FillRule::Winding, band)?;
        paint_sample_mask(&mut samples, &mask, solid_paint(*color), band)?;
      } else {
        draw_path(
          &mut samples,
          outline,
          SkTransform::from_row(
            t.sx * 8.0,
            t.ky * 4.0,
            t.kx * 8.0,
            t.sy * 4.0,
            t.tx * 8.0 - 4.0,
            t.ty * 4.0 - band_y,
          ),
          RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
        )?;
      }
      composite_material_sample_band(&mut pixmap, &samples, top);
    }
    plan.finish(pixmap)
  }
}

pub(crate) fn rasterize_picture_surface_material_texture(
  items: &[DisplayItem<'static>],
  plan: super::drawingml_3d::TextMaterialTexturePlan,
  flat_rectangular_frame: bool,
) -> Option<super::drawingml_3d::TextMaterialTexture> {
  let paint = PictureSurfacePaint::from_items(items)?;
  paint.outline?;
  if paint.background.is_some() {
    return None;
  }
  paint.material_texture(
    plan,
    flat_rectangular_frame.then_some((0.0, bicubic::PictureBoundary::PaintedFrame)),
  )
}

/// Text paint retains its separate inner-outline material rule.
pub(crate) fn rasterize_text_surface_material_texture(
  item: &TextRun<'static>,
  plan: super::drawingml_3d::TextMaterialTexturePlan,
) -> Option<super::drawingml_3d::TextMaterialTexture> {
  let mut pixmap = Surface::new(plan.width, plan.height)?;
  let mut text_metrics = TextMetrics::new();
  let outline = text_outline(item, None, &mut text_metrics)?;
  let clip_path = path_from_commands(&outline.commands, &[], true)?;
  let fill = text_fill_material_item(item);
  let line = text_surface_outline_item(item);
  // GDI+ resolves coverage for FillPath and DrawPath independently, then
  // composites them. Resolving after both draws instead correlates their
  // samples and gives the wrong alpha along their shared boundary.
  // Bands bound temporary memory without reducing the requested density.
  let sample_width = plan.width.checked_mul(8)?;
  for top in (0..plan.height).step_by(64) {
    let rows = (plan.height - top).min(64);
    let mut samples = Surface::new(sample_width, rows * 4)?;
    let t = plan.page_to_texture;
    // This GDI+ target explicitly selects PixelOffsetModeHalf. The shared
    // 8x4 helpers store PixelOffsetModeNone's integer-centered samples, so
    // compensate their half-pixel storage origin here, not in glyph/page UV.
    // Other effect sources retain their independently observed pixel mode.
    let transform = SkTransform::from_row(
      t.sx * 8.0,
      t.ky * 4.0,
      t.kx * 8.0,
      t.sy * 4.0,
      t.tx * 8.0 - 4.0,
      t.ty * 4.0 - (top * 4) as f32 - 2.0,
    );
    draw_text(
      &mut samples,
      &fill,
      transform,
      None,
      RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
      &mut text_metrics,
    )?;
    composite_material_sample_band(&mut pixmap, &samples, top);
    samples.fill(AlphaColor::TRANSPARENT);
    draw_text(
      &mut samples,
      &line,
      transform,
      None,
      RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
      &mut text_metrics,
    )?;
    let mask = office_8x4_sample_mask(&samples, &clip_path, FillRule::EvenOdd, transform)?;
    samples.apply_mask(&mask);
    composite_material_sample_band(&mut pixmap, &samples, top);
  }
  plan.finish(pixmap)
}

fn text_surface_outline_item(item: &TextRun<'static>) -> TextRun<'static> {
  let mut line = item.clone();
  let options = line
    .style
    .pdf_glyph_outline_options
    .get_or_insert_with(|| std::sync::Arc::new(Default::default()));
  let options = std::sync::Arc::make_mut(options);
  options.fill = Some(Fill::None);
  if matches!(options.outline_fill, Some(Fill::None)) {
    options.outline_stroke = None;
    line.style.outline_color = None;
    line.style.outline_width = Pt(0.0);
    return line;
  }
  // Word expands the positive source-paint pen BEFORE constructing the GDI+
  // pen and applying its inner-half compound band. Exact-option controls span
  // Example/E/HIl, 18..48pt fonts, .5..6pt widths, centered/inset alignment,
  // and zero/noFill stopping cases. Both the physical material texture and
  // the independent reflection source use this paint; ordinary glyph strokes
  // and solid 3-D contour geometry must retain their authored widths.
  // This is a source-space paint allowance, not a final-raster pixel or a
  // texture-size adjustment. The actual pen normalizer leaves it unchanged.
  const SOURCE_PAINT_EXPANSION_PT: f32 = 0.12;
  if line.style.outline_width.0.is_finite() && line.style.outline_width.0 > 0.0 {
    line.style.outline_width.0 += SOURCE_PAINT_EXPANSION_PT;
  }
  // Office's material pen uses an inner-half compound band on the original
  // closed glyph path, despite PenAlignmentCenter. A centered full stroke
  // incorrectly introduces translucent material outside the glyph. An
  // explicitly inset authored outline keeps its complete width inside.
  if let Some(stroke) = options.outline_stroke.as_mut() {
    if stroke.width.0.is_finite() && stroke.width.0 > 0.0 {
      stroke.width.0 += SOURCE_PAINT_EXPANSION_PT;
    }
    if stroke.alignment == Some(StrokeAlignment::Inside) {
      stroke.width.0 *= 2.0;
    }
  }
  line
}

fn composite_material_sample_band(pixmap: &mut Surface, samples: &Surface, top: u32) {
  composite_raster_sample_band(pixmap, samples, top, 8, 4);
}

fn composite_raster_sample_band(
  pixmap: &mut Surface,
  samples: &Surface,
  top: u32,
  horizontal_samples: u32,
  vertical_samples: u32,
) {
  let sample_width = samples.width();
  let rows = samples.height() / vertical_samples;
  let sample_count = horizontal_samples * vertical_samples;
  for y in 0..rows {
    for x in 0..pixmap.width() {
      let mut sum = [0_u32; 4];
      for dy in 0..vertical_samples {
        for dx in 0..horizontal_samples {
          let offset = (((y * vertical_samples + dy) * sample_width + x * horizontal_samples + dx)
            * 4) as usize;
          for (total, byte) in sum.iter_mut().zip(&samples.data()[offset..offset + 4]) {
            *total += u32::from(*byte);
          }
        }
      }
      let source = sum.map(|value| ((value + sample_count / 2) / sample_count) as u8);
      let inverse_alpha = 255 - u32::from(source[3]);
      let offset = (((top + y) * pixmap.width() + x) * 4) as usize;
      for (byte, source) in pixmap.data_mut()[offset..offset + 4].iter_mut().zip(source) {
        *byte = (u32::from(source) + (u32::from(*byte) * inverse_alpha + 127) / 255).min(255) as u8;
      }
    }
  }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum GlowPathProfile {
  PowerPoint,
  Word,
  WordRotated,
}

pub(crate) struct WordGlowSource {
  pub(crate) image: RgbaImage,
  pub(crate) local_outset: bool,
}

pub(crate) fn rasterize_word_glow_source(
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
  angle_degrees: f32,
  radius_pt: f32,
) -> Option<WordGlowSource> {
  if let Some(image) = rotated_word_glow_outset(items, mapping, angle_degrees, radius_pt) {
    return Some(WordGlowSource {
      image,
      local_outset: true,
    });
  }
  let profile = if angle_degrees.abs() > f32::EPSILON {
    GlowPathProfile::WordRotated
  } else {
    GlowPathProfile::Word
  };
  let mut image = rasterize_glow_source(items, mapping, profile)?;
  if profile == GlowPathProfile::WordRotated
    && matches!(items,[DisplayItem::Path(path)] if path.stroke.is_some())
  {
    // The path is drawn into the source before Word reserves the border
    // for both filters. Clip projecting miters to that source rectangle.
    let inset = |scale: f32, size: u32| {
      ((radius_pt * scale * 0.5).floor() as u32)
        .saturating_mul(2)
        .min(size / 2)
    };
    let dx = inset(mapping.scale_x, image.width()) as usize;
    let dy = inset(mapping.scale_y, image.height()) as usize;
    let bottom = image.height() as usize - dy;
    let stride = image.width() as usize * 4;
    for (y, row) in image.as_mut().chunks_exact_mut(stride).enumerate() {
      if y < dy || y >= bottom {
        row.fill(0);
      } else {
        row[..4 * dx].fill(0);
        row[stride - 4 * dx..].fill(0);
      }
    }
  }
  Some(WordGlowSource {
    image,
    local_outset: false,
  })
}

/// When rotation and the two bitmap scales do not commute, Word draws
/// the aliased path on its own axes. It rotates the byte-valued box blur
/// into the target before thresholding it for the final Gaussian.
fn rotated_word_glow_outset(
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
  angle_degrees: f32,
  radius_pt: f32,
) -> Option<RgbaImage> {
  use super::drawingml_image_effects::{alpha_outset_blur, bilinear_sample_gray};

  let [DisplayItem::Path(path)] = items else {
    return None;
  };
  if angle_degrees.rem_euclid(90.0) == 0.0
    || (mapping.scale_x - mapping.scale_y).abs() <= f32::EPSILON
    || !valid_raster_mapping(mapping)
    || !fixed_output_effect_raster_size_fits(mapping.width_px, mapping.height_px)
  {
    return None;
  }
  let unrotate = Affine::rotate(-f64::from(angle_degrees).to_radians());
  let outline = path_from_commands(&path.commands, &path.points, path.closed)?;
  let bounds = (unrotate * raster_outline(&outline)).bounding_box();
  let sx = f64::from(mapping.scale_x);
  let sy = f64::from(mapping.scale_y);
  let rx = radius_pt * mapping.scale_x * 0.5;
  let ry = radius_pt * mapping.scale_y * 0.5;
  // One transparent pixel for bilinear sampling beyond the blur support.
  let padding_x = f64::from(rx.floor()) + 2.0;
  let padding_y = f64::from(ry.floor()) + 2.0;
  let local = PageToRasterMapping {
    width_px: (bounds.width() * sx + 2.0 * padding_x).ceil() as u32,
    height_px: (bounds.height() * sy + 2.0 * padding_y).ceil() as u32,
    translate_x: (padding_x - bounds.x0 * sx) as f32,
    translate_y: (padding_y - bounds.y0 * sy) as f32,
    ..mapping
  };
  if !valid_raster_mapping(local)
    || !fixed_output_effect_raster_size_fits(local.width_px, local.height_px)
  {
    return None;
  }
  let image = rasterize_aliased_glow_path(path, local, GlowPathProfile::Word, unrotate)?;
  let alpha = GrayImage::from_fn(local.width_px, local.height_px, |x, y| {
    image::Luma([image.get_pixel(x, y).0[3]])
  });
  let blur = alpha_outset_blur(&alpha, rx, ry);
  let to_local = Affine::translate((
    0.5 - f64::from(mapping.translate_x),
    0.5 - f64::from(mapping.translate_y),
  ))
  .then_scale_non_uniform(sx.recip(), sy.recip())
  .then_rotate(-f64::from(angle_degrees).to_radians())
  .then_scale_non_uniform(sx, sy)
  .then_translate(
    (
      f64::from(local.translate_x) - 0.5,
      f64::from(local.translate_y) - 0.5,
    )
      .into(),
  );
  Some(RgbaImage::from_fn(
    mapping.width_px,
    mapping.height_px,
    |x, y| {
      let p = to_local * KurboPoint::new(f64::from(x), f64::from(y));
      let alpha = bilinear_sample_gray(&blur, p.x as f32, p.y as f32).0[0];
      image::Rgba([0, 0, 0, alpha])
    },
  ))
}

pub(crate) fn rasterize_powerpoint_glow_source(
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
) -> Option<RgbaImage> {
  rasterize_glow_source(items, mapping, GlowPathProfile::PowerPoint)
}

fn rasterize_glow_source(
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
  profile: GlowPathProfile,
) -> Option<RgbaImage> {
  if let [DisplayItem::Path(path)] = items
    && let Some(image) = rasterize_aliased_glow_path(path, mapping, profile, Affine::IDENTITY)
  {
    return Some(image);
  }
  match profile {
    // Word has already resolved the pen on the physical effect grid.
    GlowPathProfile::Word | GlowPathProfile::WordRotated => {
      rasterize_vector_items_at_mapping(items, mapping, RasterPrimitiveAntialiasing::GdiPlusAliased)
    }
    GlowPathProfile::PowerPoint => {
      let mut items = items.to_vec();
      realize_effect_minimum_strokes(&mut items, mapping.scale_x);
      rasterize_vector_items_at_mapping(
        &items,
        mapping,
        RasterPrimitiveAntialiasing::ExactAliasedFill,
      )
    }
  }
}

fn rasterize_aliased_glow_path(
  item: &PathItem<'static>,
  mapping: PageToRasterMapping,
  profile: GlowPathProfile,
  source_transform: Affine,
) -> Option<RgbaImage> {
  if item.stroke.as_ref().is_some_and(|pen| {
    (pen.width.0 * mapping.scale_x).round() > 1.0
      || !super::drawingml_stroke::closed_shape_has_solid_pen(item)
  }) {
    return None;
  }
  let [xx, yx, xy, yy, dx, dy] = source_transform.as_coeffs().map(|v| v as f32);
  let transform = SkTransform::from_row(
    mapping.scale_x,
    0.0,
    0.0,
    mapping.scale_y,
    mapping.translate_x,
    mapping.translate_y,
  )
  .pre_concat(SkTransform::from_row(xx, yx, xy, yy, dx, dy));
  let source = path_from_commands(&item.commands, &item.points, item.closed)?;
  let device = raster_outline(&source.transform(transform)?);
  // Straight WPS contours round to the nearest sixteenth of a pixel.
  // Curves first pass through the GDI+ cubic flattening grid.
  let curved = device
    .elements()
    .iter()
    .any(|p| matches!(p, kurbo::PathEl::CurveTo(..) | kurbo::PathEl::QuadTo(..)));
  let flattened = if profile != GlowPathProfile::PowerPoint && !curved {
    super::drawingml_mil_raster::flatten_device_path_at_origin(&device, 0.5)?
  } else {
    super::flatten_gdiplus_device_path(&device)?
  };
  let mut pixmap = Surface::new(mapping.width_px, mapping.height_px)?;
  if !matches!(item.fill, Fill::None) {
    let commands = super::drawingml_geometry::path_elements_to_commands(flattened.iter());
    let polygon = path_from_commands(&commands, &[], false)?;
    let coverage = exact_aliased_sample_mask(&pixmap, &polygon, FillRule::EvenOdd, 0.5)?;
    paint_fill_mask(
      &mut pixmap,
      &coverage,
      &item.fill,
      item.bounds,
      Some(&item.commands),
      transform,
    )?;
  }
  if let Some(stroke) = &item.stroke {
    let coverage = if profile == GlowPathProfile::WordRotated
      && curved
      && matches!(stroke.join, Some(super::StrokeJoin::Miter { .. }) | None)
    {
      // GDI+ joins the segments of the flattened device path. The
      // widened contour is quantized again before sampling its fill.
      let pen = super::drawingml_stroke::kurbo_stroke_style(stroke, mapping.scale_x);
      let outline = expand_stroke(flattened.iter(), &pen, &StrokeOpts::default(), 0.01);
      let outline = super::flatten_gdiplus_device_path(&outline)?;
      point_sample_mask(
        &outline,
        mapping.width_px,
        mapping.height_px,
        FillRule::Winding,
        [0.5; 2],
      )?
    } else {
      let mut coverage = empty_mask(mapping.width_px, mapping.height_px)?;
      for segment in flattened.segments() {
        if let kurbo::PathSeg::Line(line) = segment {
          paint_aliased_hairline_coverage(&mut coverage, line, profile);
        }
      }
      coverage
    };
    paint_stroke_mask(
      &mut pixmap,
      &coverage,
      stroke,
      item.bounds,
      Some(&item.commands),
      transform,
    )?;
  }
  Some(pixmap.into_rgba())
}

/// A one-pixel aliased GDI+ pen marks the pixel diamonds touched by each
/// flattened segment. The x range over one row needs only the endpoints
/// clipped to that row and the crossing of its center.
fn paint_aliased_hairline_coverage(
  mask: &mut GrayImage,
  line: kurbo::Line,
  profile: GlowPathProfile,
) {
  // At exact diamond contacts Word excludes the far column and row.
  // PowerPoint covers both sides of the boundary.
  let end_exclusive = |v: f64| match profile {
    GlowPathProfile::Word | GlowPathProfile::WordRotated => v.ceil(),
    GlowPathProfile::PowerPoint => v.floor() + 1.0,
  };
  let (top, bottom) = if line.p0.y <= line.p1.y {
    (line.p0, line.p1)
  } else {
    (line.p1, line.p0)
  };
  let first_row = (top.y - 1.0).ceil().max(0.0) as usize;
  let last_row = (end_exclusive(bottom.y) - 1.0).min(f64::from(mask.height()) - 1.0);
  if last_row < first_row as f64 {
    return;
  }
  let width = mask.width() as usize;
  for row in first_row..=last_row as usize {
    let center = row as f64 + 0.5;
    let near = top.y.max(row as f64);
    let far = bottom.y.min(row as f64 + 1.0);
    let (left, right) = if top.y == bottom.y {
      let allowance = 0.5 - (top.y - center).abs();
      (
        top.x.min(bottom.x) - allowance,
        top.x.max(bottom.x) + allowance,
      )
    } else {
      let slope = (bottom.x - top.x) / (bottom.y - top.y);
      let mut left = f64::INFINITY;
      let mut right = f64::NEG_INFINITY;
      for y in [near, center.clamp(near, far), far] {
        let x = top.x + (y - top.y) * slope;
        let allowance = 0.5 - (y - center).abs();
        left = left.min(x - allowance);
        right = right.max(x + allowance);
      }
      (left, right)
    };
    let start = (left - 0.5).ceil().clamp(0.0, width as f64) as usize;
    let end = end_exclusive(right - 0.5).clamp(0.0, width as f64) as usize;
    if start < end {
      mask.as_mut()[row * width + start..row * width + end].fill(255);
    }
  }
}

/// Paints the glyph interior with the authored character-outline material.
///
/// Word's effective W14 static-3-D path has one deliberately narrow material
/// exception: `textFill/noFill` plus a fully opaque positive-width outline
/// colors the complete raw-glyph face. This helper changes paint ownership
/// only; the caller still supplies the original glyph geometry to the 3-D
/// tessellator, so the outline never widens the physical solid.
pub(crate) fn rasterize_text_outline_material_layer_at_pixels_per_point(
  item: &TextRun<'static>,
  raster_bounds: Rect,
  pixels_per_point: f32,
) -> Option<DrawingRaster> {
  let material = text_outline_material_item(item)?;
  let (image, pixels_per_point) = rasterize_vector_items_impl_at_pixels_per_point(
    &[DisplayItem::Text(Box::new(material))],
    raster_bounds,
    pixels_per_point,
  )?;
  Some(DrawingRaster {
    image,
    fill_image: None,
    line_image: None,
    fill_line_image: None,
    children_image: None,
    pixels_per_point,
  })
}

/// Rasterizes only the character-outline geometry with opaque white paint.
///
/// The alpha channel is a paint-independent coverage attribute for W14's
/// text material mesh. Keeping authored opacity in the separate outline
/// material layer avoids multiplying transparency twice when the line is
/// composited over `textFill` on a bevel vertex.
pub(crate) fn rasterize_text_outline_coverage_layer_at_pixels_per_point(
  item: &TextRun<'static>,
  raster_bounds: Rect,
  pixels_per_point: f32,
) -> Option<DrawingRaster> {
  let material = text_outline_coverage_item(item)?;
  if !pixels_per_point.is_finite()
    || pixels_per_point <= 0.0
    || raster_bounds.size.width.0 <= 0.0
    || raster_bounds.size.height.0 <= 0.0
  {
    return None;
  }
  // This is a material coverage attribute, subsequently interpolated by the
  // static-3-D renderer. Preserve subpixel edge differences with the same
  // bounded high-resolution realization as other explicitly mapped surfaces;
  // the ordinary 4x4 scanner can quantize distinct edges to the same alpha.
  // Keep its conventional pixel-centre mapping (not GDI+ sample storage).
  let image = rasterize_vector_items_impl_with_mapping(
    &[DisplayItem::Text(Box::new(material))],
    PageToRasterMapping {
      width_px: raster_pixel_extent(raster_bounds.size.width.0, pixels_per_point),
      height_px: raster_pixel_extent(raster_bounds.size.height.0, pixels_per_point),
      scale_x: pixels_per_point,
      scale_y: pixels_per_point,
      translate_x: -raster_bounds.origin.x.0 * pixels_per_point,
      translate_y: -raster_bounds.origin.y.0 * pixels_per_point,
      text_hinting: None,
    },
  )?;
  Some(DrawingRaster {
    image,
    fill_image: None,
    line_image: None,
    fill_line_image: None,
    children_image: None,
    pixels_per_point,
  })
}

/// Paints the raw glyph interior with `textFill` while omitting the
/// independently authored character outline.
///
/// Word maps fill and outline to separate fixed-width regions of a W14 text
/// bevel. Keeping this layer independent prevents the outline antialias fringe
/// from becoming an implicit, bevel-width-dependent fill texture.
pub(crate) fn rasterize_text_fill_material_layer_at_pixels_per_point(
  item: &TextRun<'static>,
  raster_bounds: Rect,
  pixels_per_point: f32,
) -> Option<DrawingRaster> {
  let material = text_fill_material_item(item);
  let (image, pixels_per_point) = rasterize_vector_items_impl_at_pixels_per_point(
    &[DisplayItem::Text(Box::new(material))],
    raster_bounds,
    pixels_per_point,
  )?;
  Some(DrawingRaster {
    image,
    fill_image: None,
    line_image: None,
    fill_line_image: None,
    children_image: None,
    pixels_per_point,
  })
}

fn text_fill_material_item(item: &TextRun<'static>) -> TextRun<'static> {
  let mut material = item.clone();
  material.style.outline_color = None;
  material.style.outline_width = Pt(0.0);
  if let Some(options) = material.style.pdf_glyph_outline_options.as_mut() {
    let options = std::sync::Arc::make_mut(options);
    options.outline_fill = None;
    options.outline_stroke = None;
    options.outline_has_authored_transparency = false;
  }
  material
}

/// The unlit reflection source includes its own 3-D contour paint. It is not
/// the shaded/extruded foreground, nor the white coverage-only shadow caster.
/// The raw-glyph interior owns fill and the inward part of the character
/// outline; the exterior owns the outward part of the 3-D contour. Exact
/// zero-blur Office reflection controls distinguish these regions from a
/// centered contour painted over an ordinary, outward-growing text outline.
pub(crate) fn rasterize_static_3d_text_reflection_source(
  item: &TextRun<'static>,
  raster_bounds: Rect,
  pixels_per_point: f32,
  contour_width: Pt,
  contour_color: Color,
  antialiasing: RasterPrimitiveAntialiasing,
) -> Option<RgbaImage> {
  if !pixels_per_point.is_finite()
    || pixels_per_point <= 0.0
    || raster_bounds.size.width.0 <= 0.0
    || raster_bounds.size.height.0 <= 0.0
  {
    return None;
  }
  let width = raster_source_extent(
    raster_bounds.size.width.0,
    pixels_per_point,
    RasterSourceExtent::Outward,
  );
  let height = raster_source_extent(
    raster_bounds.size.height.0,
    pixels_per_point,
    RasterSourceExtent::Outward,
  );
  rasterize_static_3d_text_reflection_source_with_mapping(
    item,
    PageToRasterMapping {
      width_px: width,
      height_px: height,
      scale_x: pixels_per_point,
      scale_y: pixels_per_point,
      translate_x: -raster_bounds.origin.x.0 * pixels_per_point,
      translate_y: -raster_bounds.origin.y.0 * pixels_per_point,
      text_hinting: None,
    },
    contour_width,
    contour_color,
    antialiasing,
  )
}

/// Realizes reflection paint directly on its source texture lattice. Each
/// axis, the page origin, and the sample-coverage policy are independent of
/// the final scene bitmap. Do not implement this by resizing an isotropic
/// glyph bitmap: material/contour intersection precedes coverage resolve.
pub(crate) fn rasterize_static_3d_text_reflection_source_with_mapping(
  item: &TextRun<'static>,
  mapping: PageToRasterMapping,
  contour_width: Pt,
  contour_color: Color,
  antialiasing: RasterPrimitiveAntialiasing,
) -> Option<RgbaImage> {
  let (antialiasing, mapping) = antialiasing.realize_pixel_offset(mapping);
  if !valid_raster_mapping(mapping) || mapping.text_hinting.is_some() {
    // This source partitions continuous, unhinted raw-glyph geometry.
    // A hinted font bitmap cannot substitute for that geometry contract.
    return None;
  }
  let (width, height) = (mapping.width_px, mapping.height_px);
  let mut output = Surface::new(width, height)?;
  let mut text_metrics = TextMetrics::new();
  let outline = text_outline(item, None, &mut text_metrics)?;
  let path = path_from_commands(&outline.commands, &[], true)?;
  let fill = text_fill_material_item(item);
  let line = text_surface_outline_item(item);
  let contour = static_3d_text_reflection_contour_item(item, contour_width, contour_color);
  let (sx, sy, sample_mode) = match antialiasing {
    // Preserve the ordinary scanner's 4x4 pixel-centred coverage contract,
    // but intersect geometry at sample resolution, not two resolved alphas.
    RasterPrimitiveAntialiasing::PerPrimitive | RasterPrimitiveAntialiasing::Direct2dStandard4 => {
      (4, 4, RasterPrimitiveAntialiasing::Aliased)
    }
    RasterPrimitiveAntialiasing::Aliased
    | RasterPrimitiveAntialiasing::ExactAliasedFill
    | RasterPrimitiveAntialiasing::GdiPlusAliased => (1, 1, antialiasing),
    RasterPrimitiveAntialiasing::OfficeAntiAlias8x4
    | RasterPrimitiveAntialiasing::OfficeAntiAlias8x4PixelOffsetHalf => (8, 4, antialiasing),
  };
  for top in (0..height).step_by(64) {
    let rows = (height - top).min(64);
    let mut samples = Surface::new(width.checked_mul(sx)?, rows * sy)?;
    let transform = SkTransform::from_row(
      mapping.scale_x * sx as f32,
      0.0,
      0.0,
      mapping.scale_y * sy as f32,
      mapping.translate_x * sx as f32,
      mapping.translate_y * sy as f32 - (top * sy) as f32,
    );
    let inside = if sample_mode == RasterPrimitiveAntialiasing::OfficeAntiAlias8x4 {
      office_8x4_sample_mask(&samples, &path, FillRule::EvenOdd, transform)?
    } else {
      path_coverage(
        &path,
        (samples.width(), samples.height()),
        FillRule::EvenOdd,
        false,
        transform,
      )?
    };
    let mut outside = inside.clone();
    for value in outside.as_mut() {
      *value = 255 - *value;
    }
    for (paint, clip) in [
      (Some(&fill), None),
      (Some(&line), Some(&inside)),
      (contour.as_ref(), Some(&outside)),
    ] {
      let Some(paint) = paint else {
        continue;
      };
      samples.fill(AlphaColor::TRANSPARENT);
      draw_text(
        &mut samples,
        paint,
        transform,
        None,
        sample_mode,
        &mut text_metrics,
      )?;
      if let Some(clip) = clip {
        samples.apply_mask(clip);
      }
      composite_raster_sample_band(&mut output, &samples, top, sx, sy);
    }
  }
  Some(output.into_rgba())
}

pub(crate) fn static_3d_text_reflection_contour_item(
  item: &TextRun<'static>,
  width: Pt,
  color: Color,
) -> Option<TextRun<'static>> {
  if !width.0.is_finite() || width.0 <= 0.0 || color.a == 0 {
    return None;
  }
  let mut contour = item.clone();
  contour.style.outline_color = Some(color);
  contour.style.outline_width = width;
  let options = contour
    .style
    .pdf_glyph_outline_options
    .get_or_insert_with(Default::default);
  let options = std::sync::Arc::make_mut(options);
  options.fill = Some(Fill::None);
  options.outline_fill = Some(Fill::Solid(color));
  options.outline_stroke = Some(Stroke {
    width,
    color,
    alignment: Some(StrokeAlignment::Center),
    join: Some(super::StrokeJoin::Round),
    ..Stroke::default()
  });
  options.outline_has_authored_transparency = color.a < 255;
  Some(contour)
}

/// Boundary paint for the existing root effect source. Its full centered
/// coverage must not be replaced by the reflected material's exterior clip.
pub(crate) fn rasterize_static_3d_text_contour_effect_source(
  item: &TextRun<'static>,
  raster_bounds: Rect,
  pixels_per_point: f32,
  width: Pt,
  color: Color,
  antialiasing: RasterPrimitiveAntialiasing,
) -> Option<RgbaImage> {
  let contour = static_3d_text_reflection_contour_item(item, width, color)?;
  rasterize_vector_items_impl_at_pixels_per_point_with_extent_and_antialiasing(
    &[DisplayItem::Text(Box::new(contour))],
    raster_bounds,
    pixels_per_point,
    RasterSourceExtent::Outward,
    antialiasing,
  )
  .map(|(image, _)| image)
}

/// Realizes the opaque front-plane caster of effective W14 3-D text.
///
/// Character outline paint is an interior material of the solid, whereas
/// `contourW` contributes a separate solid boundary (MS-OI29500 20.1.5.6).
/// Native Word shadow-colour pairs over two texts, four contour widths and
/// three character-outline opacities distinguish these two sources: changing
/// contour width grows the caster; changing character-outline opacity does
/// not introduce a translucent ring around the opaque face. Extrusion-depth
/// controls keep that front-plane silhouette, apart from foreground occlusion.
///
/// This contract is established for opaque fills. Retain the existing source
/// for nonuniform/translucent or missing fills until their material ownership
/// is established independently; do not infer opacity from coverage pixels.
pub(crate) fn rasterize_opaque_static_3d_text_shadow_source(
  item: &TextRun<'static>,
  raster_bounds: Rect,
  pixels_per_point: f32,
  contour_width: Pt,
  contour_alpha: u8,
) -> Option<DrawingRaster> {
  let material = opaque_static_3d_text_effect_item(item, contour_width, contour_alpha)?;
  rasterize_static_3d_text_effect_mask(&material, raster_bounds, pixels_per_point)
}

/// Realizes a prepared glyph/contour mask without invoking 3-D material paint.
pub(crate) fn rasterize_static_3d_text_effect_mask(
  material: &TextRun<'static>,
  raster_bounds: Rect,
  pixels_per_point: f32,
) -> Option<DrawingRaster> {
  // Coverage filters read alpha only; retain the authored fill so gradient
  // realization, font selection and source-grid policy stay unchanged.
  let (image, pixels_per_point) = rasterize_vector_items_impl_at_pixels_per_point(
    &[DisplayItem::Text(Box::new(material.clone()))],
    raster_bounds,
    pixels_per_point,
  )?;
  Some(DrawingRaster {
    image,
    fill_image: None,
    line_image: None,
    fill_line_image: None,
    children_image: None,
    pixels_per_point,
  })
}

pub(crate) fn opaque_static_3d_text_effect_item(
  item: &TextRun<'static>,
  contour_width: Pt,
  contour_alpha: u8,
) -> Option<TextRun<'static>> {
  let fill_opacity = item
    .style
    .pdf_glyph_outline_options
    .as_deref()
    .and_then(|options| options.fill.as_ref())
    .map_or(Some(f32::from(item.color.a) / 255.0), uniform_fill_opacity);
  if fill_opacity != Some(1.0) || !contour_width.0.is_finite() {
    return None;
  }
  let mut material = text_fill_material_item(item);
  if contour_width.0 > 0.0 && contour_alpha != 0 {
    let color = Color {
      r: 255,
      g: 255,
      b: 255,
      a: contour_alpha,
    };
    material.style.outline_color = Some(color);
    material.style.outline_width = contour_width;
    let options = material
      .style
      .pdf_glyph_outline_options
      .get_or_insert_with(Default::default);
    let options = std::sync::Arc::make_mut(options);
    options.outline_fill = Some(Fill::Solid(color));
    options.outline_stroke = Some(Stroke {
      width: contour_width,
      color,
      alignment: Some(StrokeAlignment::Center),
      join: Some(super::StrokeJoin::Round),
      ..Stroke::default()
    });
    options.outline_has_authored_transparency = contour_alpha < 255;
  }
  Some(material)
}

fn text_outline_coverage_item(item: &TextRun<'static>) -> Option<TextRun<'static>> {
  let mut material = item.clone();
  let mut options = material.style.pdf_glyph_outline_options.as_deref()?.clone();
  let mut stroke = options.outline_stroke.clone().or_else(|| {
    material
      .style
      .outline_color
      .filter(|_| material.style.outline_width.0 > f32::EPSILON)
      .map(|color| Stroke {
        width: material.style.outline_width,
        color,
        ..Stroke::default()
      })
  })?;
  if stroke.width.0 <= f32::EPSILON {
    return None;
  }
  let authored_fill = options.outline_fill.as_ref().cloned().unwrap_or_else(|| {
    if let Some(gradient) = stroke.gradient.clone() {
      Fill::Gradient(gradient)
    } else if let Some(pattern) = stroke.pattern {
      Fill::Pattern(pattern)
    } else {
      Fill::Solid(stroke.color)
    }
  });
  if !fill_has_visible_alpha(&authored_fill) {
    return None;
  }

  let opaque = Color {
    r: 255,
    g: 255,
    b: 255,
    a: 255,
  };
  stroke.color = opaque;
  stroke.gradient = None;
  stroke.pattern = None;
  material.color = opaque;
  material.style.outline_color = Some(opaque);
  material.style.outline_width = stroke.width;
  options.fill = Some(Fill::None);
  options.fill_has_authored_transparency = false;
  options.outline_fill = Some(Fill::Solid(opaque));
  options.outline_stroke = Some(stroke);
  options.outline_has_authored_transparency = false;
  material.style.pdf_glyph_outline_options = Some(std::sync::Arc::new(options));
  Some(material)
}

fn text_outline_material_item(item: &TextRun<'static>) -> Option<TextRun<'static>> {
  let mut material = item.clone();
  let mut options = material.style.pdf_glyph_outline_options.as_deref()?.clone();
  let stroke = options.outline_stroke.clone().or_else(|| {
    material
      .style
      .outline_color
      .filter(|_| material.style.outline_width.0 > f32::EPSILON)
      .map(|color| Stroke {
        width: material.style.outline_width,
        color,
        ..Stroke::default()
      })
  })?;
  if stroke.width.0 <= f32::EPSILON {
    return None;
  }
  let fill = options.outline_fill.clone().unwrap_or_else(|| {
    if let Some(gradient) = stroke.gradient.clone() {
      Fill::Gradient(gradient)
    } else if let Some(pattern) = stroke.pattern {
      Fill::Pattern(pattern)
    } else {
      Fill::Solid(stroke.color)
    }
  });
  if matches!(fill, Fill::None) {
    return None;
  }

  material.color = stroke.color;
  material.style.outline_color = None;
  material.style.outline_width = Pt(0.0);
  options.fill = Some(fill);
  options.fill_has_authored_transparency = options.outline_has_authored_transparency;
  options.outline_fill = None;
  options.outline_stroke = None;
  options.outline_has_authored_transparency = false;
  material.style.pdf_glyph_outline_options = Some(std::sync::Arc::new(options));
  Some(material)
}

pub(crate) fn text_geometry_commands(
  item: &TextRun<'static>,
  metrics: &mut TextMetrics,
) -> Option<Vec<PathCommand>> {
  Some(text_outline(item, None, metrics)?.commands)
}

/// PowerPoint obtains the shadow caster with GetGlyphOutlineW(GGO_NATIVE)
/// at the design em. Even there, TrueType instructions can move a stem by
/// one or two units. The printer advances still belong to the original run.
pub(crate) fn powerpoint_text_shadow_commands(
  item: &TextRun<'static>,
  metrics: &mut TextMetrics,
) -> Option<Vec<PathCommand>> {
  Some(text_outline_with_gdi_contours(item, None, metrics, true)?.commands)
}

/// A character pen turns the run into vector geometry before PowerPoint
/// allocates its effect bitmap. Its fill and stroke both contribute alpha.
pub(crate) fn outlined_text_effect_source(
  item: &TextRun<'static>,
  metrics: &mut TextMetrics,
) -> Option<PathItem<'static>> {
  if item.style.outline_width.0 <= 0.0 || item.style.pdf_glyph_outline_options.is_none() {
    return None;
  }
  text_effect_path(item, metrics).filter(|path| path.stroke.is_some())
}

pub(crate) fn text_effect_path(
  item: &TextRun<'static>,
  metrics: &mut TextMetrics,
) -> Option<PathItem<'static>> {
  let options = item.style.pdf_glyph_outline_options.as_deref();
  if options.is_some_and(|options| {
    options.image_fill.is_some() || options.transform.is_some() || options.text_warp.is_some()
  }) {
    return None;
  }
  let outline = text_outline(item, None, metrics)?;
  if outline.commands.is_empty() {
    return None;
  }
  let ink =
    super::text_warp_projection::common_commands_to_bez_path(&outline.commands).bounding_box();
  let bounds = crate::model::common_rect(
    ink.x0 as f32,
    ink.y0 as f32,
    ink.width() as f32,
    ink.height() as f32,
  );
  let brush = crate::model::common_rect(
    item.origin.x.0,
    item.origin.y.0,
    outline.width_pt,
    item.line_height.0,
  );
  let (fill, stroke) = text_raster_paint(item, brush);
  Some(PathItem {
    bounds,
    commands: outline.commands,
    closed: true,
    fill,
    stroke,
    ..Default::default()
  })
}

pub(crate) fn static_3d_text_geometry(
  item: &TextRun<'static>,
  raster_bounds: Rect,
  pixels_per_point: f32,
  gdi_design_em: bool,
) -> Option<super::drawingml_3d::Static3dTextGeometryPaths> {
  let mut text_metrics = TextMetrics::new();
  let outline = text_outline_with_gdi_contours(item, None, &mut text_metrics, gdi_design_em)?;
  let geometry = super::drawingml_3d::Static3dTextGeometryPaths::from_page_path_for_direct3d9(
    &outline.commands,
    raster_bounds,
    pixels_per_point,
  )?;
  let outline_material_inset_px = static_3d_text_outline_material_inset_px(item, pixels_per_point);
  let outline_has_authored_transparency = item
    .style
    .pdf_glyph_outline_options
    .as_deref()
    .is_some_and(|options| options.outline_has_authored_transparency);
  let fill_has_authored_transparency = item
    .style
    .pdf_glyph_outline_options
    .as_deref()
    .is_some_and(|options| options.fill_has_authored_transparency);
  let (fill_uniform_paint_opacity, outline_uniform_paint_opacity) =
    static_3d_text_material_opacities(item);
  Some(
    geometry
      .with_uniform_paint_opacity(uniform_unstroked_text_opacity(item))
      .with_front_material_opacities(fill_uniform_paint_opacity, outline_uniform_paint_opacity)
      .with_front_outline_material_inset_px(outline_material_inset_px)
      .with_front_fill_authored_transparency(fill_has_authored_transparency)
      .with_front_outline_authored_transparency(outline_has_authored_transparency),
  )
}

/// Resolves the inward material region contributed by a visible W14 text
/// outline on Word's raw-glyph static-3-D solid.
///
/// [MS-DOCX] 2.6.3.36 makes a missing `algn` centered by default, while
/// 2.6.4.11 defines `ctr` around the source path and `in` wholly inside it.
/// Word clips the centered line's outward half to the raw glyph solid, so its
/// bevel material boundary is one half of the authored width. Exact-config
/// Office controls independently hold the physical glyph support fixed while
/// moving this material boundary with outline width. An entirely transparent
/// outline is the negative control and must not split the fill material.
fn static_3d_text_outline_material_inset_px(
  item: &TextRun<'static>,
  pixels_per_point: f32,
) -> Option<f32> {
  if !pixels_per_point.is_finite() || pixels_per_point <= f32::EPSILON {
    return None;
  }
  let options = item.style.pdf_glyph_outline_options.as_deref();
  let stroke = options
    .and_then(|value| value.outline_stroke.as_ref())
    .cloned()
    .or_else(|| {
      item
        .style
        .outline_color
        .filter(|_| item.style.outline_width.0 > f32::EPSILON)
        .map(|color| Stroke {
          width: item.style.outline_width,
          color,
          ..Stroke::default()
        })
    })?;
  if !stroke.width.0.is_finite() || stroke.width.0 <= f32::EPSILON {
    return None;
  }

  let outline_fill = options
    .and_then(|value| value.outline_fill.as_ref())
    .cloned()
    .unwrap_or_else(|| {
      if let Some(gradient) = stroke.gradient.clone() {
        Fill::Gradient(gradient)
      } else if let Some(pattern) = stroke.pattern {
        Fill::Pattern(pattern)
      } else {
        Fill::Solid(stroke.color)
      }
    });
  if !fill_has_visible_alpha(&outline_fill) {
    return None;
  }

  let inward_fraction = match stroke.alignment {
    Some(StrokeAlignment::Inside) => 1.0,
    Some(StrokeAlignment::Center) | None => 0.5,
  };
  Some(stroke.width.0 * pixels_per_point * inward_fraction)
}

fn fill_has_visible_alpha(fill: &Fill<'_>) -> bool {
  match fill {
    Fill::None => false,
    Fill::Solid(color) => color.a != 0,
    Fill::Gradient(gradient) => gradient.stops.iter().any(|stop| stop.color.a != 0),
    Fill::Pattern(pattern) => pattern.foreground.a != 0 || pattern.background.a != 0,
    // Theme and image fills cannot occur in CT_TextOutlineEffect, but retain
    // their conservative visible-paint semantics for legacy callers.
    Fill::Theme(_) | Fill::Image { .. } | Fill::Texture(_) => true,
  }
}

/// Returns a paint's authored opacity when it is constant over the complete
/// material. Coverage is deliberately absent from this value: the WPF glyph
/// painter applies coverage after selecting BGR/PBGRA from the authored paint
/// state, so recovering opacity from an antialiased material bitmap would
/// multiply coverage from two independently rasterized paths.
pub(crate) fn uniform_fill_opacity(fill: &Fill<'_>) -> Option<f32> {
  let alpha = match fill {
    Fill::None => 0,
    Fill::Solid(color) => color.a,
    Fill::Gradient(gradient) => {
      let alpha = gradient.stops.first()?.color.a;
      gradient
        .stops
        .iter()
        .all(|stop| stop.color.a == alpha)
        .then_some(alpha)?
    }
    Fill::Pattern(pattern) => {
      (pattern.foreground.a == pattern.background.a).then_some(pattern.foreground.a)?
    }
    Fill::Theme(_) | Fill::Image { .. } | Fill::Texture(_) => return None,
  };
  Some(f32::from(alpha) / 255.0)
}

/// Carries independently authored fill and outline opacity into the W14 text
/// material mesh whenever each paint is position-independent in alpha. The
/// paint selection mirrors `draw_text` and `text_outline_material_item`.
fn static_3d_text_material_opacities(item: &TextRun<'static>) -> (Option<f32>, Option<f32>) {
  let options = item.style.pdf_glyph_outline_options.as_deref();
  let fill_opacity = options
    .and_then(|value| value.fill.as_ref())
    .map_or(Some(f32::from(item.color.a) / 255.0), uniform_fill_opacity);

  let stroke = options
    .and_then(|value| value.outline_stroke.clone())
    .or_else(|| {
      item
        .style
        .outline_color
        .filter(|_| item.style.outline_width.0 > f32::EPSILON)
        .map(|color| Stroke {
          width: item.style.outline_width,
          color,
          ..Stroke::default()
        })
    });
  let outline_opacity = stroke
    .filter(|stroke| stroke.width.0 > f32::EPSILON)
    .and_then(|stroke| {
      if let Some(fill) = options.and_then(|value| value.outline_fill.as_ref()) {
        uniform_fill_opacity(fill)
      } else if let Some(gradient) = stroke.gradient.as_ref() {
        uniform_fill_opacity(&Fill::Gradient(gradient.clone()))
      } else if let Some(pattern) = stroke.pattern {
        uniform_fill_opacity(&Fill::Pattern(pattern))
      } else {
        Some(f32::from(stroke.color.a) / 255.0)
      }
    });

  (fill_opacity, outline_opacity)
}

/// Returns authored opacity only when it is independent of position and of
/// a second text paint. `draw_text` uses this same fill-selection rule. More
/// complex sources retain the raster recovery path until their opacity map is
/// produced by the same renderer as their RGBA material bitmap.
pub(crate) fn uniform_unstroked_text_opacity(item: &TextRun<'static>) -> Option<f32> {
  let options = item.style.pdf_glyph_outline_options.as_deref();
  let has_outline = options
    .and_then(|value| value.outline_stroke.as_ref())
    .is_some_and(|stroke| stroke.width.0 > f32::EPSILON)
    || (item.style.outline_width.0 > f32::EPSILON && item.style.outline_color.is_some());
  if has_outline {
    return None;
  }
  let color = match options.and_then(|value| value.fill.as_ref()) {
    Some(Fill::Solid(color)) => *color,
    Some(Fill::None) => return Some(0.0),
    Some(
      Fill::Theme(_) | Fill::Gradient(_) | Fill::Image { .. } | Fill::Texture(_) | Fill::Pattern(_),
    ) => {
      return None;
    }
    None => item.color,
  };
  Some(f32::from(color.a) / 255.0)
}

/// Retains normals of the actual painted source, including widened/dashed
/// strokes. Coverage and projection still use the source raster. Sources with
/// position-dependent opacity or compositing need their alpha boundary, not
/// the union of opaque vector paths.
pub(crate) fn static_3d_raster_source_boundary(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  pixels_per_point: f32,
) -> Option<super::drawingml_3d::RasterSourceBoundary> {
  let mapping = SkTransform::from_row(
    pixels_per_point,
    0.0,
    0.0,
    pixels_per_point,
    -raster_bounds.origin.x.0 * pixels_per_point,
    -raster_bounds.origin.y.0 * pixels_per_point,
  );
  let mut boundary = super::drawingml_3d::RasterSourceBoundary::default();
  for item in items {
    let (path, fill, stroke) = match item {
      DisplayItem::Path(item) => {
        // Markers shorten the shaft and contribute separate painted shapes.
        // Do not silently retain the unshortened centerline as their boundary.
        if item.stroke.as_ref().is_some_and(|stroke| {
          shortened_straight_stroke_path(item, stroke).is_some()
            || super::drawingml_stroke::path_markers(item, stroke)
              .iter()
              .any(Option::is_some)
        }) {
          return None;
        }
        (
          path_from_commands(&item.commands, &item.points, item.closed)?,
          &item.fill,
          item.stroke.as_ref(),
        )
      }
      DisplayItem::Rect(item) => (
        PathBuilder::from_rect(SkRect::from_xywh(
          item.bounds.origin.x.0,
          item.bounds.origin.y.0,
          item.bounds.size.width.0,
          item.bounds.size.height.0,
        )?),
        &item.fill,
        item.stroke.as_ref(),
      ),
      DisplayItem::Line(item) => {
        let mut builder = PathBuilder::new();
        builder.move_to(item.start.x.0, item.start.y.0);
        builder.line_to(item.end.x.0, item.end.y.0);
        (builder.finish()?, &Fill::None, Some(&item.stroke))
      }
      DisplayItem::LinkArea(_) | DisplayItem::AnnotationHint(_) => continue,
      _ => return None,
    };
    match fill {
      Fill::None => {}
      Fill::Solid(color) if color.a == 0 => {}
      Fill::Solid(color) if color.a == 255 => boundary.push(
        raster_outline(&path.clone().transform(mapping)?),
        FillRule::EvenOdd,
      ),
      _ => return None,
    }
    if let Some(stroke) = stroke {
      if stroke.gradient.is_some() || stroke.pattern.is_some() {
        return None;
      }
      if stroke.width.0 <= 0.0 || stroke.color.a == 0 {
        continue;
      }
      if stroke.color.a != 255 {
        return None;
      }
      let expanded = expanded_stroke_path(&path, &resolved_sk_stroke(stroke), mapping)?;
      boundary.push(
        raster_outline(&expanded.transform(mapping)?),
        FillRule::Winding,
      );
    }
  }
  (!boundary.is_empty()).then_some(boundary)
}

fn picture_has_flat_surface(shape: &a::Shape3DType) -> bool {
  shape
    .extrusion_height
    .is_none_or(|value| value.to_emu() == 0)
    && shape.contour_width.is_none_or(|value| value.to_emu() == 0)
    && shape.bevel_top.is_none()
    && shape.bevel_bottom.is_none()
}

/// Flat Office pictures use a rectangular mesh with the clip in the material.
pub(crate) fn flat_picture_quad(
  image: &ImageItem<'_>,
  pen: Option<&Stroke<'_>>,
  shape: &a::Shape3DType,
) -> Option<(Vec<PathCommand>, Rect)> {
  if !picture_has_flat_surface(shape) || image.rotation_degrees.abs() > f32::EPSILON {
    return None;
  }
  let outset = pen.map_or(0.0, |stroke| stroke.width.0.max(0.0));
  let bounds = crate::model::common_rect(
    image.bounds.origin.x.0 - outset,
    image.bounds.origin.y.0 - outset,
    image.bounds.size.width.0 + 2.0 * outset,
    image.bounds.size.height.0 + 2.0 * outset,
  );
  Some((
    super::drawingml_geometry::rectangle_path_commands(bounds),
    bounds,
  ))
}

/// A picture's physical frame is independent of transparent texels and crop.
/// An authored page-space clip, when present, supplies the geometry instead.
pub(crate) fn static_3d_picture_frame(bounds: Rect, rotation_degrees: f32) -> Vec<PathCommand> {
  let center_x = bounds.origin.x.0 + bounds.size.width.0 * 0.5;
  let center_y = bounds.origin.y.0 + bounds.size.height.0 * 0.5;
  let (sin, cos) = rotation_degrees.to_radians().sin_cos();
  let mut commands = Vec::with_capacity(5);
  for (index, (u, v)) in [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)]
    .into_iter()
    .enumerate()
  {
    let x = u * bounds.size.width.0;
    let y = v * bounds.size.height.0;
    let point = super::Point {
      x: Pt(cos.mul_add(x, -sin * y) + center_x),
      y: Pt(sin.mul_add(x, cos * y) + center_y),
    };
    commands.push(if index == 0 {
      PathCommand::MoveTo(point)
    } else {
      PathCommand::LineTo(point)
    });
  }
  commands.push(PathCommand::Close);
  commands
}

pub(crate) fn static_3d_shape_geometry(
  commands: &[PathCommand],
  raster_bounds: Rect,
  pixels_per_point: f32,
) -> Option<super::drawingml_3d::Static3dTextGeometry> {
  super::drawingml_3d::Static3dTextGeometry::from_page_path(
    commands,
    raster_bounds,
    pixels_per_point,
  )
}

pub(crate) fn static_3d_shape_geometry_with_mapping(
  commands: &[PathCommand],
  mapping: PageToRasterMapping,
) -> Option<super::drawingml_3d::Static3dTextGeometry> {
  super::drawingml_3d::Static3dTextGeometry::from_page_path_with_mapping(
    commands,
    mapping.scale_x,
    mapping.scale_y,
    mapping.translate_x,
    mapping.translate_y,
  )
}

pub(crate) fn rasterize_group_items_for_effects(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
) -> Option<DrawingRaster> {
  rasterize_vector_items_for_effects_impl(items, raster_bounds, effects, true)
}

pub(crate) fn rasterize_group_items_for_effects_at_pixels_per_point(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  pixels_per_point: f32,
) -> Option<DrawingRaster> {
  rasterize_group_items_for_effects_at_pixels_per_point_with_extent(
    items,
    raster_bounds,
    effects,
    pixels_per_point,
    RasterSourceExtent::Outward,
  )
}

/// Word's simple WPG glow evaluates an aliased source on its actual bitmap
/// axes. The group surface retains rounded dimensions; its nominal density
/// selects that surface but does not replace the resulting per-axis mapping.
/// Native GFX CreateGlowEffect wraps the input in IEffectAliased before blur.
pub(crate) fn rasterize_word_group_glow_source(
  items: &[DisplayItem<'static>],
  bounds: Rect,
  pixels_per_point: f32,
) -> Option<DrawingRaster> {
  let width_px = raster_source_extent(
    bounds.size.width.0,
    pixels_per_point,
    RasterSourceExtent::Round,
  );
  let height_px = raster_source_extent(
    bounds.size.height.0,
    pixels_per_point,
    RasterSourceExtent::Round,
  );
  let scale_x = width_px as f32 / bounds.size.width.0;
  let scale_y = height_px as f32 / bounds.size.height.0;
  // As in Word's shape shadows, a present pen retains at least one
  // effect-device pixel. Native zero/.1/.5/1/2/4/8pt and noFill controls
  // distinguish the device hairline from an absent pen. The inverse device
  // x-axis owns this width; keep source allocation and vector paint intact.
  let mut source_items = items.to_vec();
  realize_effect_minimum_strokes(&mut source_items, scale_x);
  let image = rasterize_vector_items_at_mapping(
    &source_items,
    PageToRasterMapping {
      width_px,
      height_px,
      scale_x,
      scale_y,
      translate_x: -bounds.origin.x.0 * scale_x,
      translate_y: -bounds.origin.y.0 * scale_y,
      text_hinting: None,
    },
    RasterPrimitiveAntialiasing::Aliased,
  )?;
  Some(DrawingRaster {
    children_image: Some(image.clone()),
    image,
    fill_image: None,
    line_image: None,
    fill_line_image: None,
    pixels_per_point,
  })
}

pub(crate) fn rasterize_group_items_for_effects_at_pixels_per_point_with_extent(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  pixels_per_point: f32,
  extent: RasterSourceExtent,
) -> Option<DrawingRaster> {
  rasterize_vector_items_for_effects_impl_at_pixels_per_point(
    items,
    raster_bounds,
    effects,
    true,
    pixels_per_point,
    extent,
  )
}

fn rasterize_vector_items_for_effects_impl(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  items_are_children_source: bool,
) -> Option<DrawingRaster> {
  let pixels_per_point =
    effect_pixels_per_point(raster_bounds.size.width.0, raster_bounds.size.height.0);
  rasterize_vector_items_for_effects_impl_at_pixels_per_point(
    items,
    raster_bounds,
    effects,
    items_are_children_source,
    pixels_per_point,
    RasterSourceExtent::Outward,
  )
}

fn rasterize_vector_items_for_effects_impl_at_pixels_per_point(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  effects: &super::drawingml_image_effects::ImageEffectContainer,
  items_are_children_source: bool,
  pixels_per_point: f32,
  extent: RasterSourceExtent,
) -> Option<DrawingRaster> {
  rasterize_vector_items_for_effects_impl_at_pixels_per_point_with_antialiasing(
    items,
    raster_bounds,
    effects,
    items_are_children_source,
    pixels_per_point,
    extent,
    RasterPrimitiveAntialiasing::PerPrimitive,
  )
}

#[derive(Clone, Copy)]
enum SourceLayer {
  Fill,
  Line,
}

fn rasterize_source_layer_at_pixels_per_point(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  layer: SourceLayer,
  pixels_per_point: f32,
  extent: RasterSourceExtent,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<(RgbaImage, f32)> {
  let mut layer_items = Vec::new();
  for item in items {
    collect_source_layer_item(item, layer, &mut layer_items);
  }
  if layer_items.is_empty() {
    let (image, pixels_per_point) =
      empty_raster_at_pixels_per_point(raster_bounds, pixels_per_point, extent)?;
    return Some((image, pixels_per_point));
  }
  rasterize_vector_items_impl_at_pixels_per_point_with_extent_and_antialiasing(
    &layer_items,
    raster_bounds,
    pixels_per_point,
    extent,
    primitive_antialiasing,
  )
}

fn collect_source_layer_item(
  item: &DisplayItem<'static>,
  layer: SourceLayer,
  output: &mut Vec<DisplayItem<'static>>,
) {
  let selected = match (layer, item) {
    (SourceLayer::Fill, DisplayItem::Image(image)) => Some(DisplayItem::Image(image.clone())),
    (SourceLayer::Fill, DisplayItem::Path(path)) => {
      let mut path = path.clone();
      path.stroke = None;
      Some(DisplayItem::Path(path))
    }
    (SourceLayer::Fill, DisplayItem::Rect(rect)) => {
      let mut rect = rect.clone();
      rect.stroke = None;
      Some(DisplayItem::Rect(rect))
    }
    (SourceLayer::Fill, DisplayItem::Text(text)) => {
      Some(DisplayItem::Text(Box::new(text_fill_material_item(text))))
    }
    (SourceLayer::Line, DisplayItem::Path(path)) if path.stroke.is_some() => {
      let mut path = path.clone();
      path.fill = Fill::None;
      Some(DisplayItem::Path(path))
    }
    (SourceLayer::Line, DisplayItem::Rect(rect)) if rect.stroke.is_some() => {
      let mut rect = rect.clone();
      rect.fill = Fill::None;
      Some(DisplayItem::Rect(rect))
    }
    (SourceLayer::Line, DisplayItem::Text(text)) => {
      let mut text = text.clone();
      let options = text
        .style
        .pdf_glyph_outline_options
        .get_or_insert_with(|| std::sync::Arc::new(Default::default()));
      std::sync::Arc::make_mut(options).fill = Some(Fill::None);
      Some(DisplayItem::Text(text))
    }
    (SourceLayer::Line, DisplayItem::Line(line)) => Some(DisplayItem::Line(line.clone())),
    _ => None,
  };
  if let Some(selected) = selected {
    output.push(selected);
  } else if let DisplayItem::Group(group) = item
    && simple_raster_group(group)
  {
    let start = output.len();
    for child in &group.items {
      collect_source_layer_item(child, layer, output);
    }
    // A parent effect can request just the fill or line of a clipped child.
    // Preserve that clip when extracting the individual paint operations.
    if group.clip.is_some() && start < output.len() {
      let items = output.split_off(start);
      output.push(DisplayItem::Group(super::CompositingGroup {
        mask: None,
        clip: group.clip.clone(),
        transform: None,
        blend_mode: group.blend_mode,
        opacity: group.opacity,
        flatten_identity: group.flatten_identity,
        inherit_text_line_owner: group.inherit_text_line_owner,
        items,
      }));
    }
  }
}

fn empty_raster_at_pixels_per_point(
  raster_bounds: Rect,
  pixels_per_point: f32,
  extent: RasterSourceExtent,
) -> Option<(RgbaImage, f32)> {
  let width_pt = raster_bounds.size.width.0;
  let height_pt = raster_bounds.size.height.0;
  if width_pt <= 0.0 || height_pt <= 0.0 || !pixels_per_point.is_finite() || pixels_per_point <= 0.0
  {
    return None;
  }
  Some((
    RgbaImage::new(
      raster_source_extent(width_pt, pixels_per_point, extent),
      raster_source_extent(height_pt, pixels_per_point, extent),
    ),
    pixels_per_point,
  ))
}

pub(crate) fn raster_pixel_extent(length_pt: f32, pixels_per_point: f32) -> u32 {
  let extent_px = length_pt * pixels_per_point;
  let nearest_px = extent_px.round();
  // Pixel-aligned bounds are divided by the density in
  // `align_rect_to_pixel_grid` and multiplied back here.  The f32 round trip
  // can leave an integer extent a few ULPs above its source value (for
  // example 116.00002), and a second unconditional ceil would allocate a
  // spurious row or column.  Snap only representationally-near integers;
  // genuine fractional coverage still rounds outward.
  let rounding_tolerance = f32::EPSILON * extent_px.abs().max(1.0) * 4.0;
  let outward_px = if (extent_px - nearest_px).abs() <= rounding_tolerance {
    nearest_px
  } else {
    extent_px.ceil()
  };
  outward_px.max(1.0) as u32
}

pub(crate) fn inclusive_far_edge_raster_pixel_extent(length_pt: f32, pixels_per_point: f32) -> u32 {
  // Word's standalone-WPS effect surface includes the sample on an exactly
  // aligned terminal boundary. The radius-6 width/height sweeps distinguish
  // this from both ordinary outward ceil and round: 294.48pt at 100 DPI is
  // exactly 409 pixels logically but allocates 410, and 54pt allocates 76.
  let extent_px = length_pt * pixels_per_point;
  let nearest_px = extent_px.round();
  let rounding_tolerance = f32::EPSILON * extent_px.abs().max(1.0) * 4.0;
  let stable_extent_px = if (extent_px - nearest_px).abs() <= rounding_tolerance {
    nearest_px
  } else {
    extent_px
  };
  (stable_extent_px.floor() + 1.0).max(1.0) as u32
}

fn raster_source_extent(length_pt: f32, pixels_per_point: f32, extent: RasterSourceExtent) -> u32 {
  let length_px = length_pt * pixels_per_point;
  match extent {
    RasterSourceExtent::Outward => raster_pixel_extent(length_pt, pixels_per_point),
    RasterSourceExtent::InclusiveFarEdge => {
      inclusive_far_edge_raster_pixel_extent(length_pt, pixels_per_point)
    }
    RasterSourceExtent::Floor => length_px.floor().max(1.0) as u32,
    RasterSourceExtent::Round => length_px.round().max(1.0) as u32,
  }
}

fn effect_pixels_per_point(width_pt: f32, height_pt: f32) -> f32 {
  effect_pixels_per_point_with_max(width_pt, height_pt, MAX_EFFECT_PIXELS_PER_POINT)
}

pub(crate) fn effect_pixels_per_point_with_max(
  width_pt: f32,
  height_pt: f32,
  max_pixels_per_point: f32,
) -> f32 {
  effect_pixels_per_point_with_budget(
    width_pt,
    height_pt,
    max_pixels_per_point,
    MAX_EFFECT_RASTER_PIXELS,
  )
}

/// Preserve a fixed-output effect's requested source density independently
/// of the preview budget, while retaining the output allocation ceiling.
pub(crate) fn fixed_output_effect_pixels_per_point(
  width_pt: f32,
  height_pt: f32,
  requested_pixels_per_point: f32,
) -> f32 {
  effect_pixels_per_point_with_budget(
    width_pt,
    height_pt,
    requested_pixels_per_point,
    MAX_FIXED_OUTPUT_EFFECT_RASTER_PIXELS,
  )
}

fn effect_pixels_per_point_with_budget(
  width_pt: f32,
  height_pt: f32,
  max_pixels_per_point: f32,
  max_pixels: f32,
) -> f32 {
  (max_pixels / (width_pt * height_pt))
    .sqrt()
    .clamp(0.25, max_pixels_per_point.max(0.25))
    // A blur can explicitly request a tier below the preview density floor.
    // The allocation safeguard may reduce that density, but must not raise
    // it: doing so changes source coverage and the completed effect kernel.
    .min(max_pixels_per_point)
}

/// Selects the bounded effect density and encloses a logical output rectangle
/// on that device-pixel grid.
///
/// Microsoft's Direct2D geometry-realization sample applies `floor` to the
/// left/top widened bounds and `ceil` to right/bottom before allocating an
/// opacity bitmap.  Doing this after density selection preserves the logical
/// effect range while ensuring fractional strokes and antialiasing are not
/// clipped at the source edge.  The density is rechecked after alignment so
/// the shared 250,000-pixel budget remains an actual upper bound.
pub(crate) fn bounded_effect_raster_grid(bounds: Rect, max_pixels_per_point: f32) -> (Rect, f32) {
  effect_raster_grid_with_budget(bounds, max_pixels_per_point, MAX_EFFECT_RASTER_PIXELS)
}

/// Word's two-dimensional fixed-output effects retain their requested device
/// density across the preview budget boundary. Twelve independently exported
/// picture/shadow size controls retain 200 DPI above one million pixels. The
/// larger cap here is our allocation safeguard, not an inferred Office limit.
pub(crate) fn fixed_output_effect_raster_grid(
  bounds: Rect,
  max_pixels_per_point: f32,
) -> (Rect, f32) {
  effect_raster_grid_with_budget(
    bounds,
    max_pixels_per_point,
    MAX_FIXED_OUTPUT_EFFECT_RASTER_PIXELS,
  )
}

fn effect_raster_grid_with_budget(
  bounds: Rect,
  max_pixels_per_point: f32,
  max_pixels: f32,
) -> (Rect, f32) {
  let mut pixels_per_point = effect_pixels_per_point_with_budget(
    bounds.size.width.0,
    bounds.size.height.0,
    max_pixels_per_point,
    max_pixels,
  );
  for _ in 0..3 {
    let aligned = align_rect_to_pixel_grid(bounds, pixels_per_point);
    let bounded = effect_pixels_per_point_with_budget(
      aligned.size.width.0,
      aligned.size.height.0,
      max_pixels_per_point,
      max_pixels,
    )
    .min(pixels_per_point);
    if (bounded - pixels_per_point).abs() <= f32::EPSILON {
      return (aligned, pixels_per_point);
    }
    pixels_per_point = bounded;
  }
  (
    align_rect_to_pixel_grid(bounds, pixels_per_point),
    pixels_per_point,
  )
}

fn align_rect_to_pixel_grid(bounds: Rect, pixels_per_point: f32) -> Rect {
  let left = (bounds.origin.x.0 * pixels_per_point).floor() / pixels_per_point;
  let top = (bounds.origin.y.0 * pixels_per_point).floor() / pixels_per_point;
  let right =
    ((bounds.origin.x.0 + bounds.size.width.0) * pixels_per_point).ceil() / pixels_per_point;
  let bottom =
    ((bounds.origin.y.0 + bounds.size.height.0) * pixels_per_point).ceil() / pixels_per_point;
  Rect {
    origin: super::Point {
      x: Pt(left),
      y: Pt(top),
    },
    size: super::Size {
      width: Pt(right - left),
      height: Pt(bottom - top),
    },
  }
}

#[cfg(test)]
fn rasterize_vector_items_impl(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
) -> Option<(RgbaImage, f32)> {
  let width_pt = raster_bounds.size.width.0;
  let height_pt = raster_bounds.size.height.0;
  if width_pt <= 0.0 || height_pt <= 0.0 {
    return None;
  }
  if items.iter().any(|item| !supported_raster_item(item)) {
    return None;
  }

  let pixels_per_point = effect_pixels_per_point(width_pt, height_pt);
  rasterize_vector_items_impl_at_pixels_per_point(items, raster_bounds, pixels_per_point)
}

fn rasterize_vector_items_impl_at_pixels_per_point(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  pixels_per_point: f32,
) -> Option<(RgbaImage, f32)> {
  rasterize_vector_items_impl_at_pixels_per_point_with_extent(
    items,
    raster_bounds,
    pixels_per_point,
    RasterSourceExtent::Outward,
  )
}

fn rasterize_vector_items_impl_at_pixels_per_point_with_extent(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  pixels_per_point: f32,
  extent: RasterSourceExtent,
) -> Option<(RgbaImage, f32)> {
  rasterize_vector_items_impl_at_pixels_per_point_with_extent_and_antialiasing(
    items,
    raster_bounds,
    pixels_per_point,
    extent,
    RasterPrimitiveAntialiasing::PerPrimitive,
  )
}

fn rasterize_vector_items_impl_at_pixels_per_point_with_extent_and_antialiasing(
  items: &[DisplayItem<'static>],
  raster_bounds: Rect,
  pixels_per_point: f32,
  extent: RasterSourceExtent,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<(RgbaImage, f32)> {
  let width_pt = raster_bounds.size.width.0;
  let height_pt = raster_bounds.size.height.0;
  if width_pt <= 0.0
    || height_pt <= 0.0
    || !pixels_per_point.is_finite()
    || pixels_per_point <= 0.0
    || items.iter().any(|item| !supported_raster_item(item))
  {
    return None;
  }
  let width_px = raster_source_extent(width_pt, pixels_per_point, extent);
  let height_px = raster_source_extent(height_pt, pixels_per_point, extent);
  let image = rasterize_vector_items_at_mapping(
    items,
    PageToRasterMapping {
      width_px,
      height_px,
      scale_x: pixels_per_point,
      scale_y: pixels_per_point,
      translate_x: -raster_bounds.origin.x.0 * pixels_per_point,
      translate_y: -raster_bounds.origin.y.0 * pixels_per_point,
      text_hinting: None,
    },
    primitive_antialiasing,
  )?;
  Some((image, pixels_per_point))
}

fn valid_raster_mapping(mapping: PageToRasterMapping) -> bool {
  mapping.width_px > 0
    && mapping.height_px > 0
    && mapping.scale_x.is_finite()
    && mapping.scale_x > 0.0
    && mapping.scale_y.is_finite()
    && mapping.scale_y > 0.0
    && mapping.translate_x.is_finite()
    && mapping.translate_y.is_finite()
}

/// Resolve a complete, painter-ordered vector scene once, rather than resolving
/// coverage independently for its adjoining faces. Independent source-over AA
/// exposes the background at an otherwise completely covered internal edge.
pub(crate) fn rasterize_vector_scene_at_mapping(
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
) -> Option<RgbaImage> {
  if !valid_raster_mapping(mapping) || items.iter().any(|item| !supported_raster_item(item)) {
    return None;
  }
  let mut pixmap = Surface::new(mapping.width_px, mapping.height_px)?;
  let mut sums = vec![[0_u16; 4]; pixmap.pixels().len()];
  let mut text_metrics = TextMetrics::new();
  for (sample_x, sample_y) in super::drawingml_3d::DIRECT3D_STANDARD_8_SAMPLES {
    pixmap.fill(AlphaColor::TRANSPARENT);
    let transform = SkTransform::from_row(
      mapping.scale_x,
      0.0,
      0.0,
      mapping.scale_y,
      mapping.translate_x + 0.5 - sample_x,
      mapping.translate_y + 0.5 - sample_y,
    );
    for item in items {
      let item = scene_pixel_center_gradient(
        item,
        (sample_x - 0.5) / mapping.scale_x,
        (sample_y - 0.5) / mapping.scale_y,
      );
      draw_display_item(
        &mut pixmap,
        &item,
        transform,
        mapping.text_hinting,
        RasterPrimitiveAntialiasing::Aliased,
        &mut text_metrics,
      )?;
    }
    for (sum, pixel) in sums.iter_mut().zip(pixmap.data().as_chunks::<4>().0.iter()) {
      for (total, value) in sum.iter_mut().zip(pixel) {
        *total += u16::from(*value);
      }
    }
  }
  let mut output = RgbaImage::new(mapping.width_px, mapping.height_px);
  for (pixel, sum) in output.pixels_mut().zip(sums) {
    let alpha = u32::from(sum[3]);
    if alpha == 0 {
      continue;
    }
    for channel in 0..3 {
      pixel[channel] = ((u32::from(sum[channel]) * 255 + alpha / 2) / alpha).min(255) as u8;
    }
    pixel[3] = ((alpha + 4) / 8) as u8;
  }
  Some(output)
}

fn scene_pixel_center_gradient<'a>(
  item: &'a DisplayItem<'static>,
  dx: f32,
  dy: f32,
) -> std::borrow::Cow<'a, DisplayItem<'static>> {
  let (fill, bounds) = match item {
    DisplayItem::Path(path) => (&path.fill, path.bounds),
    DisplayItem::Rect(rect) => (&rect.fill, rect.bounds),
    _ => return std::borrow::Cow::Borrowed(item),
  };
  let Fill::Gradient(gradient) = fill else {
    return std::borrow::Cow::Borrowed(item);
  };
  if gradient.path.is_some() {
    return std::borrow::Cow::Borrowed(item);
  }
  // Direct3D MSAA evaluates interpolated color once at the pixel center;
  // only coverage varies across samples. Cancel the coverage translation
  // in the gradient's coordinate system to avoid supersampling its color.
  // This matches the separate attribute/coverage paths of drawingml_3d.
  let (mut start, mut end) = gradient.line.unwrap_or_else(|| {
    linear_gradient_line(
      gradient.definition_bounds.unwrap_or(bounds),
      gradient.angle_degrees,
      gradient.scaled,
    )
  });
  start.x.0 += dx;
  start.y.0 += dy;
  end.x.0 += dx;
  end.y.0 += dy;
  let mut item = item.clone();
  let fill = match &mut item {
    DisplayItem::Path(path) => &mut path.fill,
    DisplayItem::Rect(rect) => &mut rect.fill,
    _ => unreachable!(),
  };
  if let Fill::Gradient(gradient) = fill {
    gradient.line = Some((start, end));
  }
  std::borrow::Cow::Owned(item)
}

/// Paints vectors on exactly the supplied lattice and primitive sample grid.
/// Unlike the high-density convenience entry point, this does not choose an
/// extra supersampling factor or resize a previously realized bitmap. Surface
/// allocation/budget policy belongs to the caller that selected this mapping.
pub(crate) fn rasterize_vector_items_at_mapping(
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<RgbaImage> {
  rasterize_transformed_vector_items_at_mapping(
    items,
    mapping,
    primitive_antialiasing,
    kurbo::Affine::IDENTITY,
  )
}

pub(crate) fn rasterize_transformed_vector_items_at_mapping(
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
  source: kurbo::Affine,
) -> Option<RgbaImage> {
  let (primitive_antialiasing, mapping) = primitive_antialiasing.realize_pixel_offset(mapping);
  if !valid_raster_mapping(mapping) || items.iter().any(|item| !supported_raster_item(item)) {
    return None;
  }
  let (width_px, height_px) = (mapping.width_px, mapping.height_px);
  let (horizontal_sample_factor, vertical_sample_factor) = primitive_antialiasing.sample_factors();
  let source_width_px = width_px.checked_mul(horizontal_sample_factor)?;
  let source_height_px = height_px.checked_mul(vertical_sample_factor)?;
  let horizontal_scale = horizontal_sample_factor as f32;
  let vertical_scale = vertical_sample_factor as f32;
  let mut pixmap = Surface::new(source_width_px, source_height_px)?;
  let mut text_metrics = TextMetrics::new();
  let [xx, yx, xy, yy, dx, dy] = source.as_coeffs().map(|v| v as f32);
  let page_to_raster = SkTransform::from_row(
    mapping.scale_x * horizontal_scale,
    0.0,
    0.0,
    mapping.scale_y * vertical_scale,
    mapping.translate_x * horizontal_scale,
    mapping.translate_y * vertical_scale,
  )
  .pre_concat(SkTransform::from_row(xx, yx, xy, yy, dx, dy));

  for item in items {
    draw_display_item(
      &mut pixmap,
      item,
      page_to_raster,
      mapping.text_hinting,
      primitive_antialiasing,
      &mut text_metrics,
    )?;
  }

  let image = pixmap.into_rgba();
  let image = if horizontal_sample_factor == 1 && vertical_sample_factor == 1 {
    image
  } else {
    resolve_box_filtered_rgba(
      &image,
      width_px,
      height_px,
      horizontal_sample_factor,
      vertical_sample_factor,
    )
  };
  Some(image)
}

fn rasterize_vector_items_impl_with_mapping(
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
) -> Option<RgbaImage> {
  if mapping.width_px == 0
    || mapping.height_px == 0
    || !mapping.scale_x.is_finite()
    || !mapping.scale_y.is_finite()
    || !mapping.translate_x.is_finite()
    || !mapping.translate_y.is_finite()
    || mapping.scale_x <= 0.0
    || mapping.scale_y <= 0.0
    || items.iter().any(|item| !supported_raster_item(item))
  {
    return None;
  }

  // tiny-skia's path scanner uses a 4x4 coverage grid. Word's fixed-output
  // static-3-D surface exposes finer AntiAlias8x coverage (the controlled
  // tdf97371 target has 112/105 alpha edges, neither representable by the
  // native 4x4 grid). Realize this explicitly mapped, typically tiny surface
  // at a bounded higher resolution and resolve premultiplied coverage. The
  // shared effect-pixel budget keeps large shapes from multiplying memory.
  let final_pixels = u64::from(mapping.width_px) * u64::from(mapping.height_px);
  let budget_factor = ((f64::from(MAX_EFFECT_RASTER_PIXELS) / final_pixels as f64)
    .sqrt()
    .floor() as u32)
    .clamp(1, 8);
  if budget_factor > 1 {
    let scale = budget_factor as f32;
    let supersampled = rasterize_vector_items_impl_with_mapping_at_resolution(
      items,
      PageToRasterMapping {
        width_px: mapping.width_px.checked_mul(budget_factor)?,
        height_px: mapping.height_px.checked_mul(budget_factor)?,
        scale_x: mapping.scale_x * scale,
        scale_y: mapping.scale_y * scale,
        translate_x: mapping.translate_x * scale,
        translate_y: mapping.translate_y * scale,
        text_hinting: mapping.text_hinting,
      },
    )?;
    return Some(resolve_box_filtered_rgba(
      &supersampled,
      mapping.width_px,
      mapping.height_px,
      budget_factor,
      budget_factor,
    ));
  }

  rasterize_vector_items_impl_with_mapping_at_resolution(items, mapping)
}

fn rasterize_vector_items_impl_with_mapping_at_resolution(
  items: &[DisplayItem<'static>],
  mapping: PageToRasterMapping,
) -> Option<RgbaImage> {
  let mut pixmap = Surface::new(mapping.width_px, mapping.height_px)?;
  let mut text_metrics = TextMetrics::new();
  let page_to_raster = SkTransform::from_row(
    mapping.scale_x,
    0.0,
    0.0,
    mapping.scale_y,
    mapping.translate_x,
    mapping.translate_y,
  );
  for item in items {
    draw_display_item(
      &mut pixmap,
      item,
      page_to_raster,
      mapping.text_hinting,
      RasterPrimitiveAntialiasing::PerPrimitive,
      &mut text_metrics,
    )?;
  }

  Some(pixmap.into_rgba())
}

fn resolve_box_filtered_rgba(
  source: &RgbaImage,
  width: u32,
  height: u32,
  horizontal_factor: u32,
  vertical_factor: u32,
) -> RgbaImage {
  debug_assert!(horizontal_factor > 0);
  debug_assert!(vertical_factor > 0);
  debug_assert_eq!(source.width(), width * horizontal_factor);
  debug_assert_eq!(source.height(), height * vertical_factor);
  let sample_count = u64::from(horizontal_factor) * u64::from(vertical_factor);
  RgbaImage::from_fn(width, height, |x, y| {
    let mut alpha_sum = 0_u64;
    let mut premultiplied_sum = [0_u64; 3];
    for sample_y in y * vertical_factor..(y + 1) * vertical_factor {
      for sample_x in x * horizontal_factor..(x + 1) * horizontal_factor {
        let pixel = source.get_pixel(sample_x, sample_y);
        let alpha = u64::from(pixel[3]);
        alpha_sum += alpha;
        for channel in 0..3 {
          premultiplied_sum[channel] += u64::from(pixel[channel]) * alpha;
        }
      }
    }
    if alpha_sum == 0 {
      return image::Rgba([0; 4]);
    }
    let alpha = ((alpha_sum + sample_count / 2) / sample_count).min(255) as u8;
    let color = premultiplied_sum.map(|sum| ((sum + alpha_sum / 2) / alpha_sum).min(255) as u8);
    image::Rgba([color[0], color[1], color[2], alpha])
  })
}

fn supported_raster_item(item: &DisplayItem<'static>) -> bool {
  match item {
    DisplayItem::Text(_)
    | DisplayItem::Image(_)
    | DisplayItem::Path(_)
    | DisplayItem::Rect(_)
    | DisplayItem::Line(_) => true,
    DisplayItem::Group(group) => {
      simple_raster_group(group) && group.items.iter().all(supported_raster_item)
    }
    DisplayItem::Glyphs(_)
    | DisplayItem::LinkArea(_)
    | DisplayItem::AnnotationHint(_)
    | DisplayItem::Clip(_)
    | DisplayItem::Transform(_) => false,
  }
}

fn simple_raster_group(group: &super::CompositingGroup<'static>) -> bool {
  group.mask.is_none()
    && group.transform.is_none()
    && group.blend_mode == super::BlendMode::Normal
    && (group.opacity - 1.0).abs() <= f32::EPSILON
}

fn draw_display_item(
  pixmap: &mut Surface,
  item: &DisplayItem<'static>,
  page_to_raster: SkTransform,
  text_hinting: Option<(RasterTextHinting, f32)>,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
  text_metrics: &mut TextMetrics,
) -> Option<()> {
  match item {
    DisplayItem::Text(text) => draw_text(
      pixmap,
      text,
      page_to_raster,
      text_hinting,
      primitive_antialiasing,
      text_metrics,
    )?,
    DisplayItem::Image(image) => draw_image(pixmap, image, page_to_raster, primitive_antialiasing)?,
    DisplayItem::Path(path) => draw_path(pixmap, path, page_to_raster, primitive_antialiasing)?,
    DisplayItem::Rect(rect) => draw_rect(pixmap, rect, page_to_raster, primitive_antialiasing)?,
    DisplayItem::Line(line) => draw_line(pixmap, line, page_to_raster, primitive_antialiasing)?,
    DisplayItem::Group(group) => {
      let clip = match &group.clip {
        Some(super::GroupClip::EvenOddPath(commands)) => {
          if commands.is_empty() {
            return Some(());
          }
          Some(path_from_commands(commands, &[], true)?)
        }
        Some(super::GroupClip::Rect(r)) if r.size.width.0 > 0.0 && r.size.height.0 > 0.0 => {
          Some(PathBuilder::from_rect(SkRect::from_xywh(
            r.origin.x.0,
            r.origin.y.0,
            r.size.width.0,
            r.size.height.0,
          )?))
        }
        _ => None,
      };
      let mut clipped = if let Some(path) = clip {
        let mask = path_coverage(
          &path,
          (pixmap.width(), pixmap.height()),
          FillRule::EvenOdd,
          primitive_antialiasing.enabled(),
          page_to_raster,
        )?;
        Some((mask, Surface::new(pixmap.width(), pixmap.height())?))
      } else {
        None
      };
      for child in &group.items {
        let target = match &mut clipped {
          Some((_, layer)) => {
            layer.fill(AlphaColor::TRANSPARENT);
            &mut *layer
          }
          None => &mut *pixmap,
        };
        draw_display_item(
          target,
          child,
          page_to_raster,
          text_hinting,
          primitive_antialiasing,
          text_metrics,
        )?;
        if let Some((mask, layer)) = &clipped {
          pixmap.composite(layer, Some(mask));
        }
      }
    }
    DisplayItem::Glyphs(_)
    | DisplayItem::LinkArea(_)
    | DisplayItem::AnnotationHint(_)
    | DisplayItem::Clip(_)
    | DisplayItem::Transform(_) => {
      unreachable!("unsupported drawing item rejected before rasterization")
    }
  }
  Some(())
}

fn draw_text(
  pixmap: &mut Surface,
  item: &TextRun<'static>,
  page_to_raster: SkTransform,
  text_hinting: Option<(RasterTextHinting, f32)>,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
  text_metrics: &mut TextMetrics,
) -> Option<()> {
  let primitive_antialiasing = match primitive_antialiasing {
    RasterPrimitiveAntialiasing::Direct2dStandard4 => RasterPrimitiveAntialiasing::PerPrimitive,
    other => other,
  };
  if item.style.semantic_only || item.style.hidden || item.text.is_empty() {
    return Some(());
  }
  if item
    .style
    .pdf_glyph_outline_options
    .as_deref()
    .is_some_and(|options| options.text_warp.is_some())
    && let Some(path) = warped_text_effect_source(item, text_metrics)
  {
    // The foreground and its effect mask share the same completed WordArt
    // envelope. Painting the ordinary glyph outline here loses prstTxWarp
    // when the drawing is flattened into a canvas bitmap.
    let page_to_raster = text_rotation_transform(item, text_metrics)
      .map_or(page_to_raster, |rotation| {
        page_to_raster.pre_concat(rotation)
      });
    return draw_path(pixmap, &path, page_to_raster, primitive_antialiasing);
  }
  let outline = text_outline(item, text_hinting, text_metrics)?;
  let commands = outline.commands;
  if commands.is_empty() {
    return Some(());
  }
  let path = path_from_commands(&commands, &[], true)?;
  let definition_width = item.style.pdf_glyph_outline_options.as_ref().map_or(
    super::Pt(outline.width_pt.max(item.style.font_size.0)),
    |options| {
      options.unresolved_definition_width(super::Pt(outline.width_pt), item.style.font_size)
    },
  );
  let bounds = Rect {
    origin: super::Point {
      x: item.origin.x,
      y: item.origin.y,
    },
    size: super::Size {
      width: definition_width,
      height: super::Pt(item.line_height.0.max(item.style.font_size.0)),
    },
  };
  let (fill, stroke) = text_raster_paint(item, bounds);
  if primitive_antialiasing == RasterPrimitiveAntialiasing::OfficeAntiAlias8x4 {
    draw_office_8x4_fill(
      pixmap,
      &path,
      &fill,
      bounds,
      Some(&commands),
      page_to_raster,
    )?;
  } else {
    draw_fill(
      pixmap,
      &path,
      &fill,
      bounds,
      Some(&commands),
      page_to_raster,
      primitive_antialiasing,
    )?;
  }
  if let Some(stroke) = &stroke {
    if primitive_antialiasing == RasterPrimitiveAntialiasing::OfficeAntiAlias8x4 {
      draw_office_8x4_stroke(
        pixmap,
        &path,
        stroke,
        bounds,
        Some(&commands),
        page_to_raster,
      )?;
    } else {
      draw_stroke(
        pixmap,
        &path,
        stroke,
        bounds,
        Some(&commands),
        page_to_raster,
        primitive_antialiasing,
      )?;
    }
  }
  Some(())
}

fn text_raster_paint(
  item: &TextRun<'static>,
  bounds: Rect,
) -> (Fill<'static>, Option<Stroke<'static>>) {
  let mut fill = item
    .style
    .pdf_glyph_outline_options
    .as_ref()
    .and_then(|options| options.fill.clone())
    .unwrap_or(Fill::Solid(item.color));
  resolve_text_raster_fill(&mut fill, bounds);
  let mut stroke = item
    .style
    .pdf_glyph_outline_options
    .as_ref()
    .and_then(|options| options.outline_stroke.clone())
    .or_else(|| {
      item
        .style
        .outline_color
        .filter(|_| item.style.outline_width.0 > f32::EPSILON)
        .map(|color| Stroke {
          width: item.style.outline_width,
          color,
          ..Default::default()
        })
    });
  if let Some(outline_fill) = item
    .style
    .pdf_glyph_outline_options
    .as_ref()
    .and_then(|options| options.outline_fill.clone())
    && item.style.outline_width.0 > f32::EPSILON
  {
    let mut outline_fill = outline_fill;
    resolve_text_raster_fill(&mut outline_fill, bounds);
    let resolved = stroke.get_or_insert_with(|| Stroke {
      width: item.style.outline_width,
      color: Color {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
      },
      ..Default::default()
    });
    match outline_fill {
      Fill::Solid(color) => resolved.color = color,
      Fill::Gradient(gradient) => resolved.gradient = Some(gradient),
      Fill::Pattern(pattern) => resolved.pattern = Some(pattern),
      Fill::None | Fill::Theme(_) | Fill::Image { .. } | Fill::Texture(_) => {}
    }
  }
  (fill, stroke)
}

/// The effect source is the completed warped paint, including an outline when
/// the glyph fill is absent. Reuse the PDF projection's seam splitting and
/// boundary sampler, then let the ordinary raster paint own its fill/stroke.
pub(crate) fn warped_text_effect_source(
  item: &TextRun<'static>,
  text_metrics: &mut TextMetrics,
) -> Option<PathItem<'static>> {
  let options = item.style.pdf_glyph_outline_options.as_deref()?;
  let warp = options.text_warp.as_deref()?;
  if warp.boundaries.len() < 2 && warp.follow_path.is_none() {
    return None;
  }
  let path = warped_text_outline(item, warp, text_metrics)?;
  if path.is_empty() {
    return None;
  }
  let bounds = path.bounding_box();
  let (fill, stroke) = text_raster_paint(item, warp.paint_bounds);
  Some(PathItem {
    bounds: Rect {
      origin: super::Point {
        x: super::Pt(bounds.x0 as f32),
        y: super::Pt(bounds.y0 as f32),
      },
      size: super::Size {
        width: super::Pt(bounds.width() as f32),
        height: super::Pt(bounds.height() as f32),
      },
    },
    points: Vec::new(),
    commands: super::drawingml_geometry::bez_path_commands(path),
    closed: true,
    fill,
    stroke,
  })
}

fn text_rotation_transform(
  item: &TextRun<'static>,
  text_metrics: &mut TextMetrics,
) -> Option<SkTransform> {
  if item.style.rotation_degrees.abs() <= f32::EPSILON {
    return None;
  }
  let center = item.rotation_center.unwrap_or_else(|| super::Point {
    x: item.origin.x,
    y: super::Pt(text_baseline_y(item, text_metrics)),
  });
  Some(SkTransform::from_rotate_at(
    item.style.rotation_degrees,
    center.x.0,
    center.y.0,
  ))
}

/// Page-space geometry for effect allocation, including the glyph rotation.
/// Paint rotated sources through `draw_text`, which transforms their brushes
/// together with their contours. This path is only the allocation/stroke owner.
pub(crate) fn warped_text_effect_geometry(
  item: &TextRun<'static>,
  text_metrics: &mut TextMetrics,
) -> Option<PathItem<'static>> {
  let mut source = warped_text_effect_source(item, text_metrics)?;
  if let Some(rotation) = text_rotation_transform(item, text_metrics) {
    let transform = Affine::new([
      f64::from(rotation.sx),
      f64::from(rotation.ky),
      f64::from(rotation.kx),
      f64::from(rotation.sy),
      f64::from(rotation.tx),
      f64::from(rotation.ty),
    ]);
    let path =
      transform * super::text_warp_projection::common_commands_to_bez_path(&source.commands);
    let bounds = path.bounding_box();
    source.bounds = Rect {
      origin: super::Point {
        x: super::Pt(bounds.x0 as f32),
        y: super::Pt(bounds.y0 as f32),
      },
      size: super::Size {
        width: super::Pt(bounds.width() as f32),
        height: super::Pt(bounds.height() as f32),
      },
    };
    source.commands = super::drawingml_geometry::bez_path_commands(path);
  }
  Some(source)
}

struct RasterTextOutline {
  commands: Vec<PathCommand>,
  width_pt: f32,
}

fn replay_glyph_outline(path: &BezPath, pen: &mut impl OutlinePen) {
  for element in path.elements() {
    match *element {
      kurbo::PathEl::MoveTo(p) => pen.move_to(p.x as f32, p.y as f32),
      kurbo::PathEl::LineTo(p) => pen.line_to(p.x as f32, p.y as f32),
      kurbo::PathEl::QuadTo(c, p) => {
        pen.quad_to(c.x as f32, c.y as f32, p.x as f32, p.y as f32);
      }
      kurbo::PathEl::CurveTo(a, b, p) => pen.curve_to(
        a.x as f32, a.y as f32, b.x as f32, b.y as f32, p.x as f32, p.y as f32,
      ),
      kurbo::PathEl::ClosePath => pen.close(),
    }
  }
}

fn text_baseline_y(item: &TextRun<'static>, text_metrics: &mut TextMetrics) -> f32 {
  if item.origin_is_baseline {
    // Nested stories can retain a formatter-resolved baseline after losing
    // their line frame. Effects must use the same origin as vector PDF paint,
    // applying the run's escapement without adding the font ascent again.
    return item.origin.y.0 - item.style.baseline_shift.0;
  }
  let offset = if item.style.use_windows_font_metrics {
    text_metrics.baseline_offset_in_line_with_windows_metrics_for_text(
      item.text.as_ref(),
      &item.style,
      item.line_height.0,
    )
  } else {
    text_metrics.baseline_offset_in_line_for_text(
      item.text.as_ref(),
      &item.style,
      item.line_height.0,
    )
  };
  item.origin.y.0 + offset
}

fn text_outline(
  item: &TextRun<'static>,
  text_hinting: Option<(RasterTextHinting, f32)>,
  text_metrics: &mut TextMetrics,
) -> Option<RasterTextOutline> {
  text_outline_with_gdi_contours(item, text_hinting, text_metrics, false)
}

fn text_outline_with_gdi_contours(
  item: &TextRun<'static>,
  text_hinting: Option<(RasterTextHinting, f32)>,
  text_metrics: &mut TextMetrics,
  gdi_design_em: bool,
) -> Option<RasterTextOutline> {
  if item.style.semantic_only || item.style.hidden || item.text.is_empty() {
    return Some(RasterTextOutline {
      commands: Vec::new(),
      width_pt: 0.0,
    });
  }
  let mut shaped =
    text_shaped_with_layout_positions(item.text.as_ref(), &item.style, text_metrics)?;
  let explicit_advances = apply_explicit_character_advances(
    &mut shaped,
    item.text.as_ref(),
    item.style.semantic_character_advances_pt.as_deref(),
  )?;
  let baseline_y = text_baseline_y(item, text_metrics);
  let horizontal_scale = item.style.horizontal_scale.unwrap_or(1.0);
  let gdi_device_advances = text_hinting
    .filter(|(mode, _)| {
      !explicit_advances
        && !item.paragraph_bidi
        && matches!(
          mode,
          RasterTextHinting::GdiDeviceAdvances | RasterTextHinting::GdiDeviceAdvancesHinted
        )
    })
    .and_then(|(_, device_pixels_per_point)| {
      text_metrics.gdi_device_character_advances_pt(
        item.text.as_ref(),
        &item.style,
        device_pixels_per_point * crate::units::POINTS_PER_INCH,
      )
    });
  let mut commands = Vec::new();
  let mut cursor_x = item.origin.x.0;
  for (glyph_index, glyph) in shaped.glyphs.iter().enumerate() {
    let face_data = shaped.font_faces.get(glyph.font_index)?;
    let face = FontRef::from_index(face_data.data.as_ref(), face_data.index).ok()?;
    let units_per_em = face
      .head()
      .map(|head| f32::from(head.units_per_em()))
      .ok()?;
    if units_per_em <= f32::EPSILON {
      return None;
    }
    let origin_x = cursor_x + glyph.x_offset_em * glyph.font_size_pt;
    let origin_y = baseline_y - glyph.y_offset_em * glyph.font_size_pt;
    let hinted_ppem = text_hinting.and_then(|(mode, device_pixels_per_point)| {
      let ppem = glyph.font_size_pt * device_pixels_per_point;
      Some(match mode {
        RasterTextHinting::RoundedDevicePpem
        | RasterTextHinting::RoundedDevicePpemPreserveLinear => ppem.round(),
        RasterTextHinting::ExactDevicePpem
        | RasterTextHinting::ExactDevicePpemPreserveLinear
        | RasterTextHinting::ExactDevicePpemAsymmetric
        | RasterTextHinting::ExactDevicePpemLight
        | RasterTextHinting::ExactDevicePpemLcd
        | RasterTextHinting::ExactDevicePpemMono
        | RasterTextHinting::GdiDeviceAdvancesHinted => ppem,
        RasterTextHinting::GdiDeviceAdvances => return None,
      })
    });
    let mut outline = RasterGlyphOutline {
      commands: &mut commands,
      origin_x,
      origin_y,
      scale: hinted_ppem.map_or(glyph.font_size_pt / units_per_em, |ppem| {
        glyph.font_size_pt / ppem
      }),
      horizontal_scale,
      synthetic_italic: face_data.synthetic_italic,
      rotation_degrees: item.style.rotation_degrees,
      rotation_center: item.rotation_center,
      current: None,
    };
    if item
      .style
      .pdf_glyph_outline_options
      .as_ref()
      .is_some_and(|options| options.gdi_synthetic_bold)
      && let Some(path) = (if gdi_design_em {
        text_metrics.gdi_design_bold_outline(face_data, &face, glyph.glyph_id)
      } else {
        text_metrics.gdi_synthetic_bold_outline(face_data, glyph.glyph_id)
      })
    {
      // The native glyph path is built at the design em, even when the
      // surrounding bitmap uses a different sampling density.
      outline.scale = glyph.font_size_pt / units_per_em;
      replay_glyph_outline(path, &mut outline);
    } else if let Some(glyph_outline) = face.outline_glyphs().get(GlyphId::new(glyph.glyph_id)) {
      if gdi_design_em
        && let Some(instance) = text_metrics.gdi_design_outline_hinting(face_data, &face)
      {
        let _ = glyph_outline.draw(DrawSettings::hinted(instance, false), &mut outline);
      } else if let Some(ppem) = hinted_ppem {
        let outlines = face.outline_glyphs();
        let preserve_linear_metrics = text_hinting.is_some_and(|(mode, _)| {
          matches!(
            mode,
            RasterTextHinting::RoundedDevicePpemPreserveLinear
              | RasterTextHinting::ExactDevicePpemPreserveLinear
          )
        });
        let target = match text_hinting.map(|(mode, _)| mode) {
          Some(RasterTextHinting::ExactDevicePpemAsymmetric) => Target::Smooth {
            mode: SmoothMode::Normal,
            symmetric_rendering: false,
            preserve_linear_metrics: false,
          },
          Some(RasterTextHinting::ExactDevicePpemLight) => Target::Smooth {
            mode: SmoothMode::Light,
            symmetric_rendering: true,
            preserve_linear_metrics: false,
          },
          Some(RasterTextHinting::ExactDevicePpemLcd) => Target::Smooth {
            mode: SmoothMode::Lcd,
            symmetric_rendering: true,
            preserve_linear_metrics: false,
          },
          Some(RasterTextHinting::ExactDevicePpemMono) => Target::Mono,
          _ => Target::Smooth {
            mode: SmoothMode::Normal,
            symmetric_rendering: true,
            preserve_linear_metrics,
          },
        };
        let instance = HintingInstance::new(
          &outlines,
          Size::new(ppem),
          LocationRef::default(),
          HintingOptions {
            target,
            ..HintingOptions::default()
          },
        )
        .ok()?;
        let _ = glyph_outline.draw(DrawSettings::hinted(&instance, false), &mut outline);
      } else {
        let _ = glyph_outline.draw(
          DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
          &mut outline,
        );
      }
    }
    cursor_x += gdi_device_advances
      .as_deref()
      .and_then(|advances| advances.get(glyph_index))
      .copied()
      .unwrap_or(glyph.x_advance_em * glyph.font_size_pt);
    if !explicit_advances
      && item
        .text
        .get(glyph.text_range.clone())
        .is_some_and(|cluster| cluster.contains(' '))
    {
      cursor_x += item.word_spacing_pt;
    }
  }
  Some(RasterTextOutline {
    commands,
    width_pt: shaped.width_pt,
  })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct VmlWordartPaintBounds {
  pub host: Rect,
  pub flat: bool,
  pub foreground: Rect,
  pub shadow: Option<Rect>,
  pub layout_bounds: Option<Rect>,
}

/// Reference-device enclosure of a fitted VML envelope, before page placement.
/// The caller supplies the authored-frame transform: printer realization and
/// page coordinates must not determine the legacy 96-DPI layout enclosure.
pub(crate) fn vml_fitted_text_layout_bounds(
  item: &TextRun<'static>,
  transform: Affine,
  pen: f32,
  text_metrics: &mut TextMetrics,
) -> Option<kurbo::Rect> {
  let options = item.style.pdf_glyph_outline_options.as_deref()?;
  let warp = options.text_warp.as_deref()?;
  if !options.vml_fitted_text || !matches!(warp.boundaries.len(), 1 | 2) {
    return None;
  }
  let path = transform * warped_text_outline(item, warp, text_metrics)?;
  // Collect cubic control points and project any miters at the layout pen width.
  super::vml_path_bounds::stroked_bounds(&path, pen, 8.0)
}

/// Unstroked warped glyph bounds, shared by all lines of a legacy text brush.
pub(crate) fn vml_text_warp_glyph_bounds(
  item: &TextRun<'static>,
  text_metrics: &mut TextMetrics,
) -> Option<kurbo::Rect> {
  let options = item.style.pdf_glyph_outline_options.as_deref()?;
  let warp = options.text_warp.as_deref()?;
  warp.vml_fit_path.as_ref()?;
  warped_text_glyph_bounds(item, text_metrics)
}

pub(crate) fn warped_text_glyph_bounds(
  item: &TextRun<'static>,
  text_metrics: &mut TextMetrics,
) -> Option<kurbo::Rect> {
  let warp = item
    .style
    .pdf_glyph_outline_options
    .as_deref()?
    .text_warp
    .as_deref()?;
  let path = warped_text_outline(item, warp, text_metrics)?;
  (!path.is_empty()).then(|| path.bounding_box())
}

/// Painted bounds of a legacy VML WordArt envelope. Word's inline formatter
/// encloses the outline and effects. Curved envelopes retain raw quadratic
/// segments until seam splitting and deformation, using the direct writer's
/// exact arclength sampler and mapped path commands.
pub(crate) fn vml_wordart_paint_bounds(
  item: &TextRun<'static>,
  text_metrics: &mut TextMetrics,
) -> Option<VmlWordartPaintBounds> {
  let options = item.style.pdf_glyph_outline_options.as_deref()?;
  let warp = options.text_warp.as_deref()?;
  // VML uses either a single centerline (rigid glyphs fitted to a path) or
  // one boundary pair per envelope band. Both need the complete glyph and
  // effect enclosure; rejecting the centerline loses its inline outsets.
  if warp.vml_fit_path.is_none()
    || warp.boundaries.is_empty()
    || (warp.boundaries.len() != 1 && !warp.boundaries.len().is_multiple_of(2))
  {
    return None;
  }
  let straight = |commands: &[PathCommand]| match commands {
    [PathCommand::MoveTo(start), PathCommand::LineTo(end)] => Some((*start, *end)),
    _ => None,
  };
  let flat =
    warp.boundaries.len() == 2 && warp.boundaries.iter().all(|path| straight(path).is_some());
  let path = if flat
    && let (Some((upper_start, upper_end)), Some((lower_start, lower_end))) =
      (straight(&warp.boundaries[0]), straight(&warp.boundaries[1]))
  {
    let source = warp.source_bounds;
    let source_width = source.size.width.0;
    let source_height = source.size.height.0;
    if source_width <= f32::EPSILON || source_height <= f32::EPSILON {
      return None;
    }
    let map = |point: super::Point| {
      let u = ((point.x.0 - source.origin.x.0) / source_width).clamp(0.0, 1.0);
      let v = ((point.y.0 - source.origin.y.0) / source_height).clamp(0.0, 1.0);
      let upper_x = upper_start.x.0 + (upper_end.x.0 - upper_start.x.0) * u;
      let upper_y = upper_start.y.0 + (upper_end.y.0 - upper_start.y.0) * u;
      let lower_x = lower_start.x.0 + (lower_end.x.0 - lower_start.x.0) * u;
      let lower_y = lower_start.y.0 + (lower_end.y.0 - lower_start.y.0) * u;
      KurboPoint::new(
        f64::from(upper_x + (lower_x - upper_x) * v),
        f64::from(upper_y + (lower_y - upper_y) * v),
      )
    };
    let mut path = BezPath::new();
    for command in text_outline(item, None, text_metrics)?.commands {
      match command {
        PathCommand::MoveTo(point) => path.move_to(map(point)),
        PathCommand::LineTo(point) => path.line_to(map(point)),
        PathCommand::CubicTo {
          control1,
          control2,
          end,
        } => path.curve_to(map(control1), map(control2), map(end)),
        PathCommand::Close => path.close_path(),
      }
    }
    path
  } else {
    warped_text_outline(item, warp, text_metrics)?
  };
  if path.is_empty() {
    return None;
  }
  let shadow = options
    .vml_text_shadows()
    .filter_map(|shadow| shadow.project_path(&path))
    .map(|path| path.bounding_box())
    .reduce(|bounds, shadow| bounds.union(shadow));
  let mut bounds = path.bounding_box();
  let stroke = options.outline_stroke.as_ref();
  let width = stroke.map_or(item.style.outline_width.0, |stroke| stroke.width.0);
  let stroked = width > f32::EPSILON;
  let paired = warp.boundaries.len() == 2
    && warp
      .vml_fit_path
      .as_ref()
      .is_some_and(|fit| fit.authored_path.is_some());
  let layout_bounds = if stroked || paired {
    // The inline formatter measures its path on a 96-DPI device, retaining
    // fractional pen widths above its one-pixel minimum (native 1pt is
    // 4/3px). Only the final enclosure is integral; its bounds are
    // independent of the PDF's painted joins.
    let host = warp.paint_bounds;
    let local_device = Affine::scale(1.0 / 0.75)
      * Affine::translate((-f64::from(host.origin.x.0), -f64::from(host.origin.y.0)));
    let device_path = local_device * &path;
    let pen = if stroked {
      (width / 0.75).max(1.0)
    } else {
      0.0
    };
    super::vml_path_bounds::stroked_bounds(&device_path, pen, 8.0).map(|mut bounds| {
      if !stroked {
        // The unoutlined envelope includes the preceding normalized path
        // unit on its near edges. At the origin this reserves one device
        // pixel, even for a flat path with no painted pen.
        let unit = f64::from(host.size.width.0.max(host.size.height.0)) / (65536.0 * 0.75);
        bounds.x0 -= unit;
        bounds.y0 -= unit;
      }
      // The shadow also belongs to the device enclosure. Combining its
      // fractional painted extent after snapping the foreground loses a
      // device row and moves subsequent paragraphs upwards.
      let bounds = shadow.map_or(bounds, |shadow| {
        bounds.union(local_device.transform_rect_bbox(shadow))
      });
      let left = bounds.x0.floor() as f32 * 0.75;
      let top = bounds.y0.floor() as f32 * 0.75;
      let right = bounds.x1.ceil() as f32 * 0.75;
      let bottom = bounds.y1.ceil() as f32 * 0.75;
      super::Rect {
        origin: super::Point {
          x: super::Pt(host.origin.x.0 + left),
          y: super::Pt(host.origin.y.0 + top),
        },
        size: super::Size {
          width: super::Pt(right - left),
          height: super::Pt(bottom - top),
        },
      }
    })
  } else {
    None
  };
  if width > f32::EPSILON {
    let (join, limit) = match stroke.and_then(|stroke| stroke.join) {
      Some(super::StrokeJoin::Round) => (KurboJoin::Round, 10.0),
      Some(super::StrokeJoin::Bevel) => (KurboJoin::Bevel, 10.0),
      Some(super::StrokeJoin::Miter { limit }) => {
        (KurboJoin::Miter, f64::from(limit.unwrap_or(10.0)))
      }
      None => (KurboJoin::Miter, 10.0),
    };
    let cap = match stroke.and_then(|stroke| stroke.cap) {
      Some(super::StrokeCap::Round) => KurboCap::Round,
      Some(super::StrokeCap::Square) => KurboCap::Square,
      Some(super::StrokeCap::Flat) | None => KurboCap::Butt,
    };
    let style = KurboStroke::new(f64::from(width))
      .with_join(join)
      .with_caps(cap)
      .with_miter_limit(limit);
    bounds =
      bounds.union(expand_stroke(path.iter(), &style, &StrokeOpts::default(), 0.02).bounding_box());
  }
  let to_rect = |bounds: kurbo::Rect| {
    let [left, top, right, bottom] = [bounds.x0, bounds.y0, bounds.x1, bounds.y1];
    [left, top, right, bottom]
      .into_iter()
      .all(f64::is_finite)
      .then_some(super::Rect {
        origin: super::Point {
          x: super::Pt(left as f32),
          y: super::Pt(top as f32),
        },
        size: super::Size {
          width: super::Pt((right - left) as f32),
          height: super::Pt((bottom - top) as f32),
        },
      })
  };
  Some(VmlWordartPaintBounds {
    host: warp.paint_bounds,
    flat,
    foreground: to_rect(bounds)?,
    shadow: shadow.and_then(to_rect),
    layout_bounds,
  })
}

/// Completed text retains logical positions while its glyph outlines use the
/// realized output em. This is shared by ordinary canvas paths and envelopes;
/// consuming only the paint size loses the separate layout-size contract.
fn text_shaped_with_layout_positions(
  text: &str,
  style: &super::TextStyle<'_>,
  text_metrics: &mut TextMetrics,
) -> Option<crate::text_metrics::ShapedText> {
  let mut paint = text_metrics.shape_text(text, style)?;
  if let Some(sizes) = style.layout_font_sizes
    && (sizes.primary != style.font_size || sizes.complex != style.complex_font_size)
  {
    let mut logical_style = style.clone();
    logical_style.font_size = sizes.primary;
    logical_style.complex_font_size = sizes.complex;
    let logical = text_metrics.shape_text(text, &logical_style)?;
    // Reject a changed shaping topology rather than transferring another
    // cluster's origin or advance. Absolute spacing remains in point units.
    if paint.glyphs.len() == logical.glyphs.len()
      && paint
        .glyphs
        .iter()
        .zip(&logical.glyphs)
        .all(|(paint_glyph, logical_glyph)| {
          paint.font_faces.get(paint_glyph.font_index)
            == logical.font_faces.get(logical_glyph.font_index)
            && paint_glyph.glyph_id == logical_glyph.glyph_id
            && paint_glyph.text_range == logical_glyph.text_range
            && paint_glyph.font_size_pt > f32::EPSILON
        })
    {
      for (paint_glyph, logical_glyph) in paint.glyphs.iter_mut().zip(&logical.glyphs) {
        let scale = logical_glyph.font_size_pt / paint_glyph.font_size_pt;
        paint_glyph.x_advance_em = logical_glyph.x_advance_em * scale;
        paint_glyph.y_advance_em = logical_glyph.y_advance_em * scale;
        paint_glyph.x_offset_em = logical_glyph.x_offset_em * scale;
        paint_glyph.y_offset_em = logical_glyph.y_offset_em * scale;
      }
      paint.width_pt = logical.width_pt;
    }
  }
  Some(paint)
}

fn shape_text_for_warp(
  text: &str,
  style: &super::TextStyle<'_>,
  text_metrics: &mut TextMetrics,
) -> Option<crate::text_metrics::ShapedText> {
  let mut paint = text_shaped_with_layout_positions(text, style, text_metrics)?;
  apply_explicit_character_advances(
    &mut paint,
    text,
    style.semantic_character_advances_pt.as_deref(),
  )?;
  Some(paint)
}

// Completed GDI/Word line cells already own the distances between source
// characters. Both rigid shape outlines and WordArt effect sources must use
// those cells just as the PDF foreground does, including multi-byte clusters.
pub(crate) fn apply_explicit_character_advances(
  paint: &mut crate::text_metrics::ShapedText,
  text: &str,
  advances: Option<&[f32]>,
) -> Option<bool> {
  if let Some(advances) = advances
    && advances.len() == text.chars().count()
  {
    let mut offsets: Vec<_> = text.char_indices().map(|(index, _)| index).collect();
    offsets.push(text.len());
    let mut prefix = Vec::with_capacity(advances.len() + 1);
    prefix.push(0.0);
    for &advance in advances {
      prefix.push(prefix.last().copied().unwrap_or(0.0) + advance);
    }
    for glyph in &mut paint.glyphs {
      let start = offsets.binary_search(&glyph.text_range.start).ok()?;
      let end = offsets.binary_search(&glyph.text_range.end).ok()?;
      glyph.x_advance_em = (prefix[end] - prefix[start]) / glyph.font_size_pt;
    }
    paint.width_pt = prefix.last().copied().unwrap_or(0.0);
    return Some(true);
  }
  Some(false)
}

pub(crate) fn warped_text_outline(
  item: &TextRun<'static>,
  warp: &super::TextWarp,
  text_metrics: &mut TextMetrics,
) -> Option<BezPath> {
  use super::text_warp_projection::{
    GlyphOutlinePath, TextFollowPathFontCell, TextWarpBoundary, append_mapped_outline,
    common_commands_to_bez_path, split_outline_at_warp_seams, text_follow_path_glyph_transform,
    text_warp_point, text_warp_source_seams, vml_fit_path_centerline_offset,
    vml_fit_path_glyph_point,
  };

  let boundaries = warp
    .boundaries
    .iter()
    .filter(|_| warp.follow_path.is_none())
    .map(|commands| TextWarpBoundary::for_warp(commands, warp).ok())
    .collect::<Option<Vec<_>>>()?;
  let fit_path = (boundaries.len() == 1)
    .then_some(warp.vml_fit_path.as_ref())
    .flatten();
  let authored_path = fit_path.and_then(|fit| fit.authored_path.as_ref());
  let seams = if warp.vml_trim_band.is_none() && warp.follow_path.is_none() && fit_path.is_none() {
    text_warp_source_seams(warp, &boundaries)
  } else {
    Vec::new()
  };
  let shaped = shape_text_for_warp(item.text.as_ref(), &item.style, text_metrics)?;
  let authored_metrics = authored_path.map(|_| {
    shaped
      .font_faces
      .iter()
      .map(|data| {
        FontRef::from_index(data.data.as_ref(), data.index)
          .ok()
          .map(|face| face.glyph_metrics(Size::unscaled(), LocationRef::default()))
      })
      .collect::<Vec<_>>()
  });
  let baseline_y = text_baseline_y(item, text_metrics);
  let horizontal_scale = item.style.horizontal_scale.unwrap_or(1.0);
  let mut cursor_x = item.origin.x.0;
  let mut commands = Vec::new();
  for glyph in &shaped.glyphs {
    let face_data = shaped.font_faces.get(glyph.font_index)?;
    let face = FontRef::from_index(face_data.data.as_ref(), face_data.index).ok()?;
    let units_per_em = f32::from(face.head().ok()?.units_per_em());
    if units_per_em <= f32::EPSILON {
      return None;
    }
    let origin_x = cursor_x + glyph.x_offset_em * glyph.font_size_pt;
    let origin_y = baseline_y - glyph.y_offset_em * glyph.font_size_pt;
    if let Some(outline) = face.outline_glyphs().get(GlyphId::new(glyph.glyph_id)) {
      let mut raw = GlyphOutlinePath::default();
      if item
        .style
        .pdf_glyph_outline_options
        .as_ref()
        .is_some_and(|options| options.gdi_synthetic_bold)
        && let Some(path) = text_metrics.gdi_synthetic_bold_outline(face_data, glyph.glyph_id)
      {
        replay_glyph_outline(path, &mut raw);
      } else {
        outline
          .draw(
            DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
            &mut raw,
          )
          .ok()?;
      }
      let scale = glyph.font_size_pt / units_per_em;
      let glyph_to_page = |point: KurboPoint| {
        let x = if face_data.synthetic_italic {
          point.x + point.y / 3.0
        } else {
          point.x
        };
        KurboPoint::new(
          f64::from(origin_x) + x * f64::from(scale * horizontal_scale),
          f64::from(origin_y) - point.y * f64::from(scale),
        )
      };
      let follow_path_transform = if warp.follow_path.is_some() {
        let cell = TextFollowPathFontCell::from_font(&face, glyph.font_size_pt)?;
        Some(text_follow_path_glyph_transform(
          warp,
          KurboPoint::new(f64::from(origin_x), f64::from(origin_y)),
          f64::from(glyph.x_advance_em * glyph.font_size_pt),
          cell,
        )?)
      } else {
        None
      };
      let glyph_center_x = f64::from(origin_x)
        + authored_metrics
          .as_ref()
          .and_then(|metrics| metrics.get(glyph.font_index)?.as_ref())
          .and_then(|metrics| metrics.bounds(GlyphId::new(glyph.glyph_id)))
          .map_or_else(
            || f64::from(glyph.x_advance_em * glyph.font_size_pt) / 2.0,
            |bounds| {
              (f64::from(bounds.x_min) + f64::from(bounds.x_max) + 1.0) / 2.0
                * f64::from(scale * horizontal_scale)
            },
          );
      let centerline_y = f64::from(origin_y)
        - fit_path.map_or(0.0, |_| {
          vml_fit_path_centerline_offset(&face, units_per_em, scale, authored_path.is_some())
        });
      let vml_transform = fit_path.zip(authored_path).and_then(|(fit, path)| {
        path.glyph_transform(
          f64::from(fit.start_x.0),
          f64::from(fit.advance_width.0),
          glyph_center_x,
          centerline_y,
        )
      });
      if warp.word_envelope {
        super::text_warp_projection::append_word_envelope_outline(
          &raw.path,
          glyph_to_page,
          warp,
          &boundaries,
          &mut commands,
        )
        .ok()?;
      } else {
        let split = split_outline_at_warp_seams(&raw.path, glyph_to_page, &seams);
        append_mapped_outline(
          split.as_ref().unwrap_or(&raw.path),
          |point| {
            let point = glyph_to_page(point);
            if let Some(transform) = follow_path_transform.or(vml_transform) {
              transform * point
            } else if let (Some(fit), [boundary]) = (fit_path, boundaries.as_slice()) {
              vml_fit_path_glyph_point(fit, boundary, glyph_center_x, centerline_y, point)
            } else {
              text_warp_point(warp, &boundaries, point)
            }
          },
          &mut commands,
        )
        .ok()?;
      }
    }
    cursor_x += glyph.x_advance_em * glyph.font_size_pt;
    if item
      .text
      .get(glyph.text_range.clone())
      .is_some_and(|cluster| cluster.contains(' '))
    {
      cursor_x += item.word_spacing_pt;
    }
  }
  Some(common_commands_to_bez_path(&commands))
}

fn resolve_text_raster_fill(fill: &mut Fill<'static>, bounds: Rect) {
  let Fill::Gradient(gradient) = fill else {
    return;
  };
  let unresolved = gradient.definition_bounds.is_none();
  gradient.definition_bounds.get_or_insert(bounds);
  if let Some(path) = &mut gradient.path
    && unresolved
  {
    path.transform =
      super::drawingml_gradient::bind_path_transform_to_bounds(path.transform, bounds);
    if path.kind == super::GradientPathKind::Circle {
      *path = super::office_circle_gradient_path(*path);
    }
  }
}

struct RasterGlyphOutline<'a> {
  commands: &'a mut Vec<PathCommand>,
  origin_x: f32,
  origin_y: f32,
  scale: f32,
  horizontal_scale: f32,
  synthetic_italic: bool,
  rotation_degrees: f32,
  rotation_center: Option<super::Point>,
  current: Option<super::Point>,
}

impl RasterGlyphOutline<'_> {
  fn point(&self, x: f32, y: f32) -> super::Point {
    let x = if self.synthetic_italic {
      x + y / 3.0
    } else {
      x
    };
    let mut point = super::Point {
      x: super::Pt(self.origin_x + x * self.scale * self.horizontal_scale),
      y: super::Pt(self.origin_y - y * self.scale),
    };
    if self.rotation_degrees.abs() > f32::EPSILON {
      let center = self.rotation_center.unwrap_or(super::Point {
        x: super::Pt(self.origin_x),
        y: super::Pt(self.origin_y),
      });
      let (sin, cos) = self.rotation_degrees.to_radians().sin_cos();
      let x = point.x.0 - center.x.0;
      let y = point.y.0 - center.y.0;
      point.x.0 = center.x.0 + cos.mul_add(x, -sin * y);
      point.y.0 = center.y.0 + sin.mul_add(x, cos * y);
    }
    point
  }
}

impl OutlinePen for RasterGlyphOutline<'_> {
  fn move_to(&mut self, x: f32, y: f32) {
    let point = self.point(x, y);
    self.commands.push(PathCommand::MoveTo(point));
    self.current = Some(point);
  }

  fn line_to(&mut self, x: f32, y: f32) {
    let point = self.point(x, y);
    self.commands.push(PathCommand::LineTo(point));
    self.current = Some(point);
  }

  fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
    let control = self.point(x1, y1);
    let end = self.point(x, y);
    if let Some(start) = self.current {
      self.commands.push(PathCommand::CubicTo {
        control1: super::Point {
          x: super::Pt(start.x.0 + (control.x.0 - start.x.0) * (2.0 / 3.0)),
          y: super::Pt(start.y.0 + (control.y.0 - start.y.0) * (2.0 / 3.0)),
        },
        control2: super::Point {
          x: super::Pt(end.x.0 + (control.x.0 - end.x.0) * (2.0 / 3.0)),
          y: super::Pt(end.y.0 + (control.y.0 - end.y.0) * (2.0 / 3.0)),
        },
        end,
      });
    }
    self.current = Some(end);
  }

  fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
    let control1 = self.point(x1, y1);
    let control2 = self.point(x2, y2);
    let end = self.point(x, y);
    self.commands.push(PathCommand::CubicTo {
      control1,
      control2,
      end,
    });
    self.current = Some(end);
  }

  fn close(&mut self) {
    self.commands.push(PathCommand::Close);
    self.current = None;
  }
}

fn decode_effect_image_item(
  image: &ImageItem<'_>,
  material_size: Option<[u32; 2]>,
) -> Option<RgbaImage> {
  let mut options = emfsdk_render::RenderOptions::default();
  if image.metafile_fixed_output_profile
    == super::MetafileFixedOutputProfile::ExcelDrawingMlEmfPicture
  {
    options.transparent_background = true;
    if let Some(raster) = FixedOutputMetafileEffectRaster::new(
      [image.bounds.size.width.0, image.bounds.size.height.0],
      crate::units::OFFICE_FIXED_OUTPUT_RASTER_DPI,
    ) {
      let raster = raster.with_classic_emf_antialiasing(EXCEL_EFFECT_HAIRLINE_COVERAGE);
      if let Some(size) = material_size {
        options = raster.render_options(
          size,
          Some(emfsdk_render::ClassicEmfAntialiasing::MaterialTexture),
        );
      } else {
        options = raster.printer_render_options();
      }
    }
  }
  decode_effect_source_image(&image.bytes, Some(image.content_type.as_ref()), options)
}

fn decode_effect_source_image(
  data: &[u8],
  content_type: Option<&str>,
  options: emfsdk_render::RenderOptions,
) -> Option<RgbaImage> {
  super::drawingml_image_effects::effect_source_samples(
    data,
    content_type,
    options,
    super::drawingml_image_effects::ImageEffectColorSpace::FixedOutputSamples,
  )
}

fn texture_source_pixmap(texture: &super::TextureFill) -> Option<Surface> {
  let source = decode_effect_source_image(
    &texture.bytes,
    texture.content_type.as_deref(),
    Default::default(),
  )?;
  Some(Surface::from_rgba(source))
}

fn texture_paint(texture: &super::TextureFill, tile: Surface) -> Option<RasterPaint> {
  let width = texture.tile_size.width.0;
  let height = texture.tile_size.height.0;
  if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
    return None;
  }
  let transform = SkTransform::from_row(
    width / tile.width() as f32,
    0.0,
    0.0,
    height / tile.height() as f32,
    texture.origin.x.0,
    texture.origin.y.0,
  )
  .post_concat(SkTransform::from_row(
    texture.transform.m11,
    texture.transform.m12,
    texture.transform.m21,
    texture.transform.m22,
    texture.transform.dx.0,
    texture.transform.dy.0,
  ));
  RasterPaint::image(tile, Extend::Repeat, ImageQuality::Medium, transform)
}

fn draw_image(
  pixmap: &mut Surface,
  item: &ImageItem<'static>,
  page_to_raster: SkTransform,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<()> {
  let region = image_raster_sample_region(item, page_to_raster, pixmap.width(), pixmap.height());
  draw_image_on_sample_region(pixmap, item, page_to_raster, primitive_antialiasing, region)
}

/// Conservative device bounds limit sampling, while the inverse-map test below
/// still owns exact coverage. Include a pixel of float/edge enclosure, as with
/// ordinary clipped raster primitives; no resampling or source grid changes.
fn image_raster_sample_region(
  item: &ImageItem<'static>,
  page_to_raster: SkTransform,
  width: u32,
  height: u32,
) -> (u32, u32, u32, u32) {
  let half_width = item.bounds.size.width.0 * 0.5;
  let half_height = item.bounds.size.height.0 * 0.5;
  let center_x = item.bounds.origin.x.0 + half_width;
  let center_y = item.bounds.origin.y.0 + half_height;
  let (sin, cos) = item.rotation_degrees.to_radians().sin_cos();
  let mut corners = [
    (-half_width, -half_height),
    (half_width, -half_height),
    (half_width, half_height),
    (-half_width, half_height),
  ]
  .map(|(x, y)| {
    SkPoint::from_xy(
      cos.mul_add(x, (-sin).mul_add(y, center_x)),
      sin.mul_add(x, cos.mul_add(y, center_y)),
    )
  });
  page_to_raster.map_points(&mut corners);
  if corners.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
    return (0, 0, width, height);
  }
  let left = corners.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
  let top = corners.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
  let right = corners
    .iter()
    .map(|p| p.x)
    .fold(f32::NEG_INFINITY, f32::max);
  let bottom = corners
    .iter()
    .map(|p| p.y)
    .fold(f32::NEG_INFINITY, f32::max);
  (
    (left.floor() - 1.0).clamp(0.0, width as f32) as u32,
    (top.floor() - 1.0).clamp(0.0, height as f32) as u32,
    (right.ceil() + 1.0).clamp(0.0, width as f32) as u32,
    (bottom.ceil() + 1.0).clamp(0.0, height as f32) as u32,
  )
}

fn draw_image_on_sample_region(
  pixmap: &mut Surface,
  item: &ImageItem<'static>,
  page_to_raster: SkTransform,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
  (left, top, right, bottom): (u32, u32, u32, u32),
) -> Option<()> {
  let source = decode_effect_image_item(item, None)?;
  draw_decoded_image_on_sample_region(
    pixmap,
    item,
    page_to_raster,
    primitive_antialiasing,
    (left, top, right, bottom),
    &source,
    (source.width() as f32, source.height() as f32),
  )
}

fn draw_decoded_image_on_sample_region(
  pixmap: &mut Surface,
  item: &ImageItem<'static>,
  page_to_raster: SkTransform,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
  (left, top, right, bottom): (u32, u32, u32, u32),
  source: &RgbaImage,
  (source_width, source_height): (f32, f32),
) -> Option<()> {
  let crop = item.crop.unwrap_or_default();
  let visible_width = 1.0 - crop.left - crop.right;
  let visible_height = 1.0 - crop.top - crop.bottom;
  let width_pt = item.bounds.size.width.0;
  let height_pt = item.bounds.size.height.0;
  if visible_width <= f32::EPSILON
    || visible_height <= f32::EPSILON
    || width_pt <= f32::EPSILON
    || height_pt <= f32::EPSILON
  {
    return None;
  }

  let mask = if item.clip_path.is_empty() {
    None
  } else {
    let clip_path = path_from_commands(&item.clip_path, &[], true)?;
    let coverage = if primitive_antialiasing == RasterPrimitiveAntialiasing::Direct2dStandard4 {
      direct2d_four_sample_mask(pixmap, &clip_path, FillRule::EvenOdd, page_to_raster)?
    } else {
      path_coverage(
        &clip_path,
        (pixmap.width(), pixmap.height()),
        FillRule::EvenOdd,
        primitive_antialiasing.enabled(),
        page_to_raster,
      )?
    };
    Some(coverage)
  };

  let raster_to_page = page_to_raster.invert()?;
  let center_x = item.bounds.origin.x.0 + width_pt * 0.5;
  let center_y = item.bounds.origin.y.0 + height_pt * 0.5;
  let angle = item.rotation_degrees.to_radians();
  let (sin, cos) = angle.sin_cos();

  for y in top..bottom {
    for x in left..right {
      let mask_alpha = match &mask {
        Some(mask) => mask.get_pixel_checked(x, y)?[0],
        None => 255,
      };
      if mask_alpha == 0 {
        continue;
      }
      let page = raster_pixel_center_in_page(raster_to_page, x, y);
      let page_x = page.x;
      let page_y = page.y;
      let offset_x = page_x - center_x;
      let offset_y = page_y - center_y;
      let local_x = cos.mul_add(offset_x, sin * offset_y) + width_pt * 0.5;
      let local_y = (-sin).mul_add(offset_x, cos * offset_y) + height_pt * 0.5;
      if local_x < 0.0 || local_y < 0.0 || local_x > width_pt || local_y > height_pt {
        continue;
      }
      let mut u = local_x / width_pt;
      let mut v = local_y / height_pt;
      if item.flip_horizontal {
        u = 1.0 - u;
      }
      if item.flip_vertical {
        v = 1.0 - v;
      }
      u = crop.left + u * visible_width;
      v = crop.top + v * visible_height;
      let sample = bilinear_sample(
        source,
        u.mul_add(source_width, -0.5),
        v.mul_add(source_height, -0.5),
      );
      composite_straight_rgba_over_pixmap(pixmap, x, y, sample.0, mask_alpha)?;
    }
  }
  Some(())
}

#[inline]
fn raster_pixel_center_in_page(raster_to_page: SkTransform, x: u32, y: u32) -> SkPoint {
  let raster_x = x as f32 + 0.5;
  let raster_y = y as f32 + 0.5;
  SkPoint::from_xy(
    raster_to_page.sx.mul_add(
      raster_x,
      raster_to_page.kx.mul_add(raster_y, raster_to_page.tx),
    ),
    raster_to_page.ky.mul_add(
      raster_x,
      raster_to_page.sy.mul_add(raster_y, raster_to_page.ty),
    ),
  )
}

pub(crate) fn composite_label_on_raster(
  destination: &mut RgbaImage,
  label: &RgbaImage,
  bounds: Rect,
  mapping: PageToRasterMapping,
) {
  use image::Pixel as _;

  let left = bounds.origin.x.0 * mapping.scale_x + mapping.translate_x;
  let top = bounds.origin.y.0 * mapping.scale_y + mapping.translate_y;
  let width = bounds.size.width.0 * mapping.scale_x;
  let height = bounds.size.height.0 * mapping.scale_y;
  let right = (left + width).ceil() as u32;
  let bottom = (top + height).ceil() as u32;
  for y in top.floor() as u32..bottom.min(destination.height()) {
    for x in left.floor() as u32..right.min(destination.width()) {
      let target = destination.get_pixel_mut(x, y);
      let coverage = target[3];
      if coverage == 0 {
        continue;
      }
      let sample_x = (x as f32 + 0.5 - left) * label.width() as f32 / width - 0.5;
      let sample_y = (y as f32 + 0.5 - top) * label.height() as f32 / height - 0.5;
      target[3] = u8::MAX;
      target.blend(&bilinear_sample(label, sample_x, sample_y));
      target[3] = coverage;
    }
  }
}

fn bilinear_sample(source: &image::RgbaImage, x: f32, y: f32) -> image::Rgba<u8> {
  let x = x.clamp(-0.5, source.width() as f32 - 0.5);
  let y = y.clamp(-0.5, source.height() as f32 - 0.5);
  let x0 = x.floor() as i64;
  let y0 = y.floor() as i64;
  let x_amount = x - x.floor();
  let y_amount = y - y.floor();
  let sample = |sample_x: i64, sample_y: i64| {
    let sample_x = sample_x.clamp(0, i64::from(source.width()) - 1) as u32;
    let sample_y = sample_y.clamp(0, i64::from(source.height()) - 1) as u32;
    source.get_pixel(sample_x, sample_y).0
  };
  let top_left = sample(x0, y0);
  let top_right = sample(x0 + 1, y0);
  let bottom_left = sample(x0, y0 + 1);
  let bottom_right = sample(x0 + 1, y0 + 1);
  let weights = [
    (1.0 - x_amount) * (1.0 - y_amount),
    x_amount * (1.0 - y_amount),
    (1.0 - x_amount) * y_amount,
    x_amount * y_amount,
  ];
  let samples = [top_left, top_right, bottom_left, bottom_right];
  let alpha = samples
    .iter()
    .zip(weights)
    .map(|(sample, weight)| f32::from(sample[3]) * weight)
    .sum::<f32>();
  if alpha <= f32::EPSILON {
    return image::Rgba([0; 4]);
  }
  let mut result = [0_u8; 4];
  result[3] = alpha.round().clamp(0.0, 255.0) as u8;
  for channel in 0..3 {
    let premultiplied = samples
      .iter()
      .zip(weights)
      .map(|(sample, weight)| f32::from(sample[channel]) * f32::from(sample[3]) / 255.0 * weight)
      .sum::<f32>();
    result[channel] = (premultiplied * 255.0 / alpha).round().clamp(0.0, 255.0) as u8;
  }
  image::Rgba(result)
}

fn composite_straight_rgba_over_pixmap(
  pixmap: &mut Surface,
  x: u32,
  y: u32,
  source: [u8; 4],
  mask_alpha: u8,
) -> Option<()> {
  let source_alpha = (u32::from(source[3]) * u32::from(mask_alpha) + 127) / 255;
  if source_alpha == 0 {
    return Some(());
  }
  let offset = (y as usize * pixmap.width() as usize + x as usize) * 4;
  let destination = &mut pixmap.data_mut()[offset..offset + 4];
  if source_alpha == 255 {
    destination.copy_from_slice(&source);
    return Some(());
  }
  let inverse_source_alpha = 255 - source_alpha;
  for channel in 0..3 {
    let source_premultiplied = (u32::from(source[channel]) * source_alpha + 127) / 255;
    destination[channel] = (source_premultiplied
      + (u32::from(destination[channel]) * inverse_source_alpha + 127) / 255)
      .min(255) as u8;
  }
  destination[3] =
    (source_alpha + (u32::from(destination[3]) * inverse_source_alpha + 127) / 255).min(255) as u8;
  Some(())
}

fn draw_path(
  pixmap: &mut Surface,
  item: &PathItem<'static>,
  page_to_raster: SkTransform,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<()> {
  let path = path_from_commands(&item.commands, &item.points, item.closed)?;
  draw_fill(
    pixmap,
    &path,
    &item.fill,
    item.bounds,
    Some(&item.commands),
    page_to_raster,
    primitive_antialiasing,
  )?;
  if let Some(stroke) = &item.stroke {
    if primitive_antialiasing == RasterPrimitiveAntialiasing::Direct2dStandard4
      && stroke
        .drawingml_device
        .as_ref()
        .is_some_and(|source| source.realized_width_emu.is_some())
    {
      return draw_device_stroke(
        pixmap,
        &path,
        stroke,
        item.bounds,
        Some(&item.commands),
        Some(item),
        page_to_raster,
      );
    }
    if let Some(commands) = super::drawingml_stroke::drawingml_triangle_stroke_outline(
      &item.commands,
      &item.points,
      item.closed,
      stroke,
    ) {
      let outline = path_from_commands(&commands, &[], false)?;
      let mut paint = solid_paint(stroke.color);
      paint.anti_alias = primitive_antialiasing.enabled();
      if primitive_antialiasing == RasterPrimitiveAntialiasing::Direct2dStandard4 {
        let mask = direct2d_four_sample_mask(pixmap, &outline, FillRule::Winding, page_to_raster)?;
        paint_sample_mask(pixmap, &mask, paint, page_to_raster)?;
      } else {
        pixmap.fill_path(&outline, &paint, FillRule::Winding, page_to_raster);
      }
      return Some(());
    }
    let shortened_path = shortened_straight_stroke_path(item, stroke);
    draw_stroke(
      pixmap,
      shortened_path.as_ref().unwrap_or(&path),
      stroke,
      item.bounds,
      Some(&item.commands),
      page_to_raster,
      primitive_antialiasing,
    )?;
    draw_stroke_end_markers(pixmap, item, stroke, page_to_raster, primitive_antialiasing)?;
  }
  Some(())
}

fn draw_stroke_end_markers(
  pixmap: &mut Surface,
  item: &PathItem<'static>,
  stroke: &Stroke<'static>,
  page_to_raster: SkTransform,
  antialiasing: RasterPrimitiveAntialiasing,
) -> Option<()> {
  let mut paint = solid_paint(stroke.color);
  paint.anti_alias = antialiasing.enabled();
  let markers = super::drawingml_stroke::path_markers(item, stroke);
  for marker in markers.iter().flatten() {
    let super::StrokeMarkerGeometry::Filled { points: polygon } = marker else {
      continue;
    };
    let [first, rest @ ..] = polygon.as_slice() else {
      continue;
    };
    let mut builder = PathBuilder::new();
    builder.move_to(first.x.0, first.y.0);
    for point in rest {
      builder.line_to(point.x.0, point.y.0);
    }
    builder.close();
    let path = builder.finish()?;
    if antialiasing == RasterPrimitiveAntialiasing::Direct2dStandard4 {
      let mask = direct2d_four_sample_mask(pixmap, &path, FillRule::EvenOdd, page_to_raster)?;
      paint_sample_mask(pixmap, &mask, paint.clone(), page_to_raster)?;
    } else {
      pixmap.fill_path(&path, &paint, FillRule::EvenOdd, page_to_raster);
    }
  }
  for marker in markers.into_iter().flatten() {
    let super::StrokeMarkerGeometry::StrokedOpen {
      points: [first, middle, last],
      width,
      ..
    } = marker
    else {
      continue;
    };
    let mut builder = PathBuilder::new();
    builder.move_to(first.x.0, first.y.0);
    builder.line_to(middle.x.0, middle.y.0);
    builder.line_to(last.x.0, last.y.0);
    let path = builder.finish()?;
    let sk_stroke = SkStroke {
      width: width.0,
      line_cap: LineCap::Round,
      line_join: LineJoin::Miter,
      ..SkStroke::default()
    };
    if antialiasing == RasterPrimitiveAntialiasing::Direct2dStandard4 {
      let expanded = expanded_stroke_path(&path, &sk_stroke, page_to_raster)?;
      let mask = direct2d_four_sample_mask(pixmap, &expanded, FillRule::Winding, page_to_raster)?;
      paint_sample_mask(pixmap, &mask, paint.clone(), page_to_raster)?;
    } else {
      pixmap.stroke_path(&path, &paint, &sk_stroke, page_to_raster);
    }
  }
  Some(())
}

fn shortened_straight_stroke_path(
  item: &PathItem<'static>,
  stroke: &Stroke<'static>,
) -> Option<Path> {
  let (start, end) = super::drawingml_stroke::shortened_straight_shaft(
    &item.commands,
    &item.points,
    item.closed,
    stroke,
  )?;
  let mut builder = PathBuilder::new();
  builder.move_to(start.x.0, start.y.0);
  builder.line_to(end.x.0, end.y.0);
  builder.finish()
}

fn draw_rect(
  pixmap: &mut Surface,
  item: &RectItem<'static>,
  page_to_raster: SkTransform,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<()> {
  let left = item.bounds.origin.x.0;
  let top = item.bounds.origin.y.0;
  let right = left + item.bounds.size.width.0;
  let bottom = top + item.bounds.size.height.0;
  let mut builder = PathBuilder::new();
  builder.move_to(left, top);
  builder.line_to(right, top);
  builder.line_to(right, bottom);
  builder.line_to(left, bottom);
  builder.close();
  let path = builder.finish()?;
  draw_fill(
    pixmap,
    &path,
    &item.fill,
    item.bounds,
    None,
    page_to_raster,
    primitive_antialiasing,
  )?;
  if let Some(stroke) = &item.stroke {
    draw_stroke(
      pixmap,
      &path,
      stroke,
      item.bounds,
      None,
      page_to_raster,
      primitive_antialiasing,
    )?;
  }
  Some(())
}

fn draw_line(
  pixmap: &mut Surface,
  item: &LineItem<'static>,
  page_to_raster: SkTransform,
  primitive_antialiasing: RasterPrimitiveAntialiasing,
) -> Option<()> {
  let mut builder = PathBuilder::new();
  builder.move_to(item.start.x.0, item.start.y.0);
  builder.line_to(item.end.x.0, item.end.y.0);
  let path = builder.finish()?;
  let bounds = Rect {
    origin: super::Point {
      x: super::Pt(item.start.x.0.min(item.end.x.0)),
      y: super::Pt(item.start.y.0.min(item.end.y.0)),
    },
    size: super::Size {
      width: super::Pt((item.end.x.0 - item.start.x.0).abs()),
      height: super::Pt((item.end.y.0 - item.start.y.0).abs()),
    },
  };
  draw_stroke(
    pixmap,
    &path,
    &item.stroke,
    bounds,
    None,
    page_to_raster,
    primitive_antialiasing,
  )
}

fn path_from_commands(
  commands: &[PathCommand],
  points: &[super::Point],
  closed: bool,
) -> Option<Path> {
  let mut builder = PathBuilder::new();
  if commands.is_empty() {
    let first = points.first()?;
    builder.move_to(first.x.0, first.y.0);
    for point in &points[1..] {
      builder.line_to(point.x.0, point.y.0);
    }
    if closed {
      builder.close();
    }
  } else {
    for command in commands {
      match command {
        PathCommand::MoveTo(point) => builder.move_to(point.x.0, point.y.0),
        PathCommand::LineTo(point) => builder.line_to(point.x.0, point.y.0),
        PathCommand::CubicTo {
          control1,
          control2,
          end,
        } => builder.cubic_to(
          control1.x.0,
          control1.y.0,
          control2.x.0,
          control2.y.0,
          end.x.0,
          end.y.0,
        ),
        PathCommand::Close => builder.close(),
      }
    }
  }
  builder.finish()
}

fn draw_fill(
  pixmap: &mut Surface,
  path: &Path,
  fill: &Fill<'static>,
  bounds: Rect,
  commands: Option<&[PathCommand]>,
  page_to_raster: SkTransform,
  antialiasing: RasterPrimitiveAntialiasing,
) -> Option<()> {
  if antialiasing == RasterPrimitiveAntialiasing::OfficeAntiAlias8x4 {
    return draw_office_8x4_fill(pixmap, path, fill, bounds, commands, page_to_raster);
  }
  if matches!(
    antialiasing,
    RasterPrimitiveAntialiasing::ExactAliasedFill | RasterPrimitiveAntialiasing::GdiPlusAliased
  ) {
    if matches!(fill, Fill::None) {
      return Some(());
    }
    let transformed = path.clone().transform(page_to_raster)?;
    let mask = exact_aliased_sample_mask(pixmap, &transformed, FillRule::EvenOdd, 0.5)?;
    return paint_fill_mask(pixmap, &mask, fill, bounds, commands, page_to_raster);
  }
  if antialiasing == RasterPrimitiveAntialiasing::Direct2dStandard4 {
    if matches!(fill, Fill::None) {
      return Some(());
    }
    let mask = direct2d_four_sample_mask(pixmap, path, FillRule::EvenOdd, page_to_raster)?;
    return paint_fill_mask(pixmap, &mask, fill, bounds, commands, page_to_raster);
  }
  let anti_alias = antialiasing.enabled();
  match fill {
    Fill::None => Some(()),
    Fill::Solid(color) => {
      let mut paint = solid_paint(*color);
      paint.anti_alias = anti_alias;
      pixmap.fill_path(path, &paint, FillRule::EvenOdd, page_to_raster);
      Some(())
    }
    Fill::Gradient(gradient) if gradient.path.is_none() => {
      let mut paint = linear_gradient_paint(gradient, bounds)?;
      paint.anti_alias = anti_alias;
      pixmap.fill_path(path, &paint, FillRule::EvenOdd, page_to_raster);
      Some(())
    }
    Fill::Gradient(gradient) => {
      draw_path_gradient(pixmap, path, gradient, commands, page_to_raster, anti_alias)
    }
    Fill::Pattern(pattern) => {
      let mut paint = pattern_paint(*pattern, bounds.origin, page_to_raster.sx)?;
      paint.anti_alias = anti_alias;
      pixmap.fill_path(path, &paint, FillRule::EvenOdd, page_to_raster);
      Some(())
    }
    Fill::Texture(texture) => {
      let tile = texture_source_pixmap(texture)?;
      let mut paint = texture_paint(texture, tile)?;
      paint.anti_alias = anti_alias;
      pixmap.fill_path(path, &paint, FillRule::EvenOdd, page_to_raster);
      Some(())
    }
    Fill::Theme(_) | Fill::Image { .. } => None,
  }
}

/// Rasterizes Word's `PixelOffsetModeNone` samples on the 8x4 GDI+ grid.
fn office_8x4_sample_mask(
  pixmap: &Surface,
  path: &Path,
  fill_rule: FillRule,
  page_to_raster: SkTransform,
) -> Option<GrayImage> {
  let transformed = path
    .clone()
    .transform(office_8x4_storage_transform(page_to_raster))?;
  exact_aliased_sample_mask(pixmap, &transformed, fill_rule, 0.0)
}

fn exact_aliased_sample_mask(
  pixmap: &Surface,
  transformed: &Path,
  fill_rule: FillRule,
  sample_offset: f64,
) -> Option<GrayImage> {
  point_sample_mask(
    &raster_outline(transformed),
    pixmap.width(),
    pixmap.height(),
    fill_rule,
    [sample_offset; 2],
  )
}

fn office_8x4_storage_transform(mut page_to_raster: SkTransform) -> SkTransform {
  // A GDI+ device pixel is centered on its integer coordinate.  Its 8x4 box
  // therefore spans samples [-4..3] x [-2..1] in the high-resolution storage
  // grid, while a conventional array block spans [0..7] x [0..3].
  page_to_raster.tx += OFFICE_ANTIALIAS_8X4_HORIZONTAL_SAMPLES as f32 * 0.5;
  page_to_raster.ty += OFFICE_ANTIALIAS_8X4_VERTICAL_SAMPLES as f32 * 0.5;
  page_to_raster
}

fn office_8x4_sample_transform(mut page_to_raster: SkTransform) -> SkTransform {
  page_to_raster = office_8x4_storage_transform(page_to_raster);
  // tiny-skia shades storage pixels at their centers; the extra half sample
  // evaluates paint at the integer-coordinate GDI+ sample represented there.
  page_to_raster.tx += 0.5;
  page_to_raster.ty += 0.5;
  page_to_raster
}

fn paint_sample_mask(
  pixmap: &mut Surface,
  mask: &GrayImage,
  mut paint: RasterPaint,
  page_to_raster: SkTransform,
) -> Option<()> {
  paint.transform(page_to_raster);
  pixmap.paint_mask(mask, &paint);
  Some(())
}

fn draw_office_8x4_fill(
  pixmap: &mut Surface,
  path: &Path,
  fill: &Fill<'static>,
  bounds: Rect,
  commands: Option<&[PathCommand]>,
  page_to_raster: SkTransform,
) -> Option<()> {
  if matches!(fill, Fill::None) {
    return Some(());
  }
  let mask = office_8x4_sample_mask(pixmap, path, FillRule::EvenOdd, page_to_raster)?;
  paint_fill_mask(
    pixmap,
    &mask,
    fill,
    bounds,
    commands,
    office_8x4_sample_transform(page_to_raster),
  )
}

fn direct2d_four_sample_mask(
  pixmap: &Surface,
  path: &Path,
  fill_rule: FillRule,
  page_to_raster: SkTransform,
) -> Option<GrayImage> {
  let transformed = path.clone().transform(page_to_raster)?;
  ooxmlsdk_render::direct2d::standard_four_sample_mask(
    &raster_outline(&transformed),
    pixmap.width(),
    pixmap.height(),
    fill_rule,
  )
}

fn paint_fill_mask(
  pixmap: &mut Surface,
  mask: &GrayImage,
  fill: &Fill<'static>,
  bounds: Rect,
  commands: Option<&[PathCommand]>,
  page_to_raster: SkTransform,
) -> Option<()> {
  match fill {
    Fill::None => Some(()),
    Fill::Solid(color) => paint_sample_mask(pixmap, mask, solid_paint(*color), page_to_raster),
    Fill::Gradient(gradient) if gradient.path.is_none() => paint_sample_mask(
      pixmap,
      mask,
      linear_gradient_paint(gradient, bounds)?,
      page_to_raster,
    ),
    Fill::Gradient(gradient) => {
      composite_path_gradient_mask(pixmap, mask, gradient, commands, page_to_raster)
    }
    Fill::Pattern(pattern) => {
      let paint = pattern_paint(*pattern, bounds.origin, page_to_raster.sx)?;
      paint_sample_mask(pixmap, mask, paint, page_to_raster)
    }
    Fill::Texture(texture) => {
      let tile = texture_source_pixmap(texture)?;
      paint_sample_mask(pixmap, mask, texture_paint(texture, tile)?, page_to_raster)
    }
    Fill::Theme(_) | Fill::Image { .. } => None,
  }
}

fn draw_path_gradient(
  pixmap: &mut Surface,
  clip_path: &Path,
  gradient: &GradientFill<'static>,
  commands: Option<&[PathCommand]>,
  page_to_raster: SkTransform,
  anti_alias: bool,
) -> Option<()> {
  let mask = path_coverage(
    clip_path,
    (pixmap.width(), pixmap.height()),
    FillRule::EvenOdd,
    anti_alias,
    page_to_raster,
  )?;
  composite_path_gradient_mask(pixmap, &mask, gradient, commands, page_to_raster)
}

fn composite_path_gradient_mask(
  pixmap: &mut Surface,
  mask: &GrayImage,
  gradient: &GradientFill<'static>,
  commands: Option<&[PathCommand]>,
  page_to_raster: SkTransform,
) -> Option<()> {
  composite_path_gradient_with_alpha(pixmap, gradient, commands, page_to_raster, |x, y| {
    mask.get_pixel_checked(x, y).map(|pixel| pixel[0])
  })
}

fn composite_path_gradient_with_alpha(
  pixmap: &mut Surface,
  gradient: &GradientFill<'static>,
  commands: Option<&[PathCommand]>,
  page_to_raster: SkTransform,
  mut mask_alpha_at: impl FnMut(u32, u32) -> Option<u8>,
) -> Option<()> {
  let gradient_path = gradient.path?;
  if gradient.stops.is_empty() {
    return None;
  }
  let default_shape = vec![vec![
    kurbo::Point::new(0.0, 0.0),
    kurbo::Point::new(1.0, 0.0),
    kurbo::Point::new(1.0, 1.0),
    kurbo::Point::new(0.0, 1.0),
    kurbo::Point::new(0.0, 0.0),
  ]];
  let shape = if gradient_path.kind == super::GradientPathKind::Shape {
    commands
      .filter(|commands| !commands.is_empty())
      .and_then(|commands| {
        super::drawingml_gradient::shape_polygons(commands, gradient_path.transform)
      })
      .unwrap_or(default_shape)
  } else {
    Vec::new()
  };
  let stops = super::drawingml_gradient::resolved_stops(gradient);
  let ramp = super::drawingml_gradient::PathGradientRamp::new(gradient_path, &stops);
  let raster_to_page = page_to_raster.invert()?;
  for y in 0..pixmap.height() {
    for x in 0..pixmap.width() {
      let mask_alpha = mask_alpha_at(x, y)?;
      if mask_alpha == 0 {
        continue;
      }
      let page = raster_pixel_center_in_page(raster_to_page, x, y);
      let point = super::drawingml_gradient::inverse_point(
        gradient_path.transform,
        f64::from(page.x),
        f64::from(page.y),
      )?;
      let color = ramp.color_at(point, &shape);
      composite_straight_rgba_over_pixmap(
        pixmap,
        x,
        y,
        [color.r, color.g, color.b, color.a],
        mask_alpha,
      )?;
    }
  }
  Some(())
}

fn draw_stroke(
  pixmap: &mut Surface,
  path: &Path,
  stroke: &Stroke<'static>,
  bounds: Rect,
  commands: Option<&[PathCommand]>,
  page_to_raster: SkTransform,
  antialiasing: RasterPrimitiveAntialiasing,
) -> Option<()> {
  if antialiasing == RasterPrimitiveAntialiasing::OfficeAntiAlias8x4 {
    return draw_office_8x4_stroke(pixmap, path, stroke, bounds, commands, page_to_raster);
  }
  if antialiasing == RasterPrimitiveAntialiasing::Direct2dStandard4
    && stroke
      .drawingml_device
      .as_ref()
      .is_some_and(|source| source.realized_width_emu.is_some())
  {
    return draw_device_stroke(pixmap, path, stroke, bounds, commands, None, page_to_raster);
  }
  if stroke.width.0 <= 0.0
    || stroke.color.a == 0 && stroke.pattern.is_none() && stroke.gradient.is_none()
  {
    return Some(());
  }
  let sk_stroke = resolved_sk_stroke(stroke);
  if antialiasing == RasterPrimitiveAntialiasing::GdiPlusAliased {
    let Some(outline) = expanded_stroke_path(path, &sk_stroke, page_to_raster) else {
      return Some(());
    };
    let outline = outline.transform(page_to_raster)?;
    // The soft-edge inset starts from binary coverage of the realized pen.
    // A single changed boundary sample can affect a whole blur neighborhood.
    let device_outline = super::flatten_gdiplus_device_path(&raster_outline(&outline))?;
    let mask = point_sample_mask(
      &device_outline,
      pixmap.width(),
      pixmap.height(),
      FillRule::Winding,
      [0.5; 2],
    )?;
    return paint_stroke_mask(pixmap, &mask, stroke, bounds, commands, page_to_raster);
  }
  if antialiasing == RasterPrimitiveAntialiasing::Direct2dStandard4 {
    let expanded = expanded_stroke_path(path, &sk_stroke, page_to_raster)?;
    let mask = direct2d_four_sample_mask(pixmap, &expanded, FillRule::Winding, page_to_raster)?;
    return paint_stroke_mask(pixmap, &mask, stroke, bounds, commands, page_to_raster);
  }
  let anti_alias = antialiasing.enabled();
  if let Some(gradient) = stroke.gradient.as_ref() {
    if gradient.path.is_some() {
      let expanded = expanded_stroke_path(path, &sk_stroke, page_to_raster)?;
      let mask = path_coverage(
        &expanded,
        (pixmap.width(), pixmap.height()),
        FillRule::Winding,
        anti_alias,
        page_to_raster,
      )?;
      composite_path_gradient_mask(pixmap, &mask, gradient, commands, page_to_raster)?;
    } else {
      let mut paint = linear_gradient_paint(gradient, bounds)?;
      paint.anti_alias = anti_alias;
      pixmap.stroke_path(path, &paint, &sk_stroke, page_to_raster);
    }
  } else if let Some(pattern) = stroke.pattern {
    let mut paint = pattern_paint(pattern, bounds.origin, page_to_raster.sx)?;
    paint.anti_alias = anti_alias;
    pixmap.stroke_path(path, &paint, &sk_stroke, page_to_raster);
  } else {
    let mut paint = solid_paint(stroke.color);
    paint.anti_alias = anti_alias;
    pixmap.stroke_path(path, &paint, &sk_stroke, page_to_raster);
  }
  Some(())
}

/// Widen in the original pen frame, resolve its mask on the device lattice,
/// then paint in the original page frame. This retains anisotropic pens
/// without moving gradients/patterns or inferring a shape axis from its path.
fn draw_device_stroke(
  pixmap: &mut Surface,
  path: &Path,
  stroke: &Stroke<'static>,
  bounds: Rect,
  commands: Option<&[PathCommand]>,
  item: Option<&PathItem<'static>>,
  page_to_raster: SkTransform,
) -> Option<()> {
  if stroke.color.a == 0 && stroke.pattern.is_none() && stroke.gradient.is_none() {
    return Some(());
  }
  let source = stroke.drawingml_device.as_ref()?;
  let [a, b, c, d] = source.emu_to_points.map(|value| value * 12_700.0);
  let local_to_page = Affine::new([a, b, c, d, 0.0, 0.0]);
  if local_to_page.determinant() == 0.0 || !local_to_page.is_finite() {
    return None;
  }
  let page_to_local = local_to_page.inverse();
  let local_to_raster = page_to_raster.pre_concat(SkTransform::from_row(
    a as f32, b as f32, c as f32, d as f32, 0.0, 0.0,
  ));
  let mut realized = stroke.clone();
  // The native paint object stores the helper's result in f32 EMUs before
  // widening. Preserve that boundary before converting to local point units.
  realized.width = super::Pt(source.realized_width_emu? as f32 / 12_700.0);
  realized.drawingml_device = None;
  let local_commands = super::drawingml_geometry::path_elements_to_commands(
    (page_to_local * raster_outline(path)).iter(),
  );
  let local_path = path_from_commands(&local_commands, &[], false)?;
  let local_item = item.map(|item| {
    let mut local = item.clone();
    local.commands =
      super::drawingml_geometry::transform_commands(item.commands.clone(), page_to_local);
    local.points = item
      .points
      .iter()
      .map(|point| super::drawingml_geometry::transform_point(*point, page_to_local))
      .collect();
    local.stroke = Some(realized.clone());
    local
  });
  if let Some(outline_commands) = local_item.as_ref().and_then(|item| {
    super::drawingml_stroke::drawingml_triangle_stroke_outline(
      &item.commands,
      &item.points,
      item.closed,
      &realized,
    )
  }) {
    let outline = path_from_commands(&outline_commands, &[], false)?;
    let mask = direct2d_four_sample_mask(pixmap, &outline, FillRule::Winding, local_to_raster)?;
    paint_stroke_mask(pixmap, &mask, stroke, bounds, commands, page_to_raster)?;
    return Some(());
  }
  let shortened = local_item
    .as_ref()
    .and_then(|item| shortened_straight_stroke_path(item, &realized));
  let expanded = expanded_stroke_path(
    shortened.as_ref().unwrap_or(&local_path),
    &resolved_sk_stroke(&realized),
    local_to_raster,
  )?;
  let mask = direct2d_four_sample_mask(pixmap, &expanded, FillRule::Winding, local_to_raster)?;
  paint_stroke_mask(pixmap, &mask, stroke, bounds, commands, page_to_raster)?;
  if let Some(item) = local_item.as_ref() {
    draw_stroke_end_markers(
      pixmap,
      item,
      &realized,
      local_to_raster,
      RasterPrimitiveAntialiasing::Direct2dStandard4,
    )?;
  }
  Some(())
}

fn resolved_sk_stroke(stroke: &Stroke<'static>) -> SkStroke {
  let dash = stroke.resolved_dash().and_then(|values| {
    StrokeDash::new(
      values.into_iter().map(|value| value.0).collect(),
      stroke.dash_offset.0,
    )
  });
  SkStroke {
    width: stroke.width.0,
    miter_limit: match stroke.join {
      Some(super::StrokeJoin::Miter { limit: Some(limit) }) => limit,
      _ => SkStroke::default().miter_limit,
    },
    line_cap: match stroke.cap {
      Some(super::StrokeCap::Round) => LineCap::Round,
      Some(super::StrokeCap::Square) => LineCap::Square,
      Some(super::StrokeCap::Flat) | None => LineCap::Butt,
    },
    line_join: match stroke.join {
      Some(super::StrokeJoin::Round) => LineJoin::Round,
      Some(super::StrokeJoin::Bevel) => LineJoin::Bevel,
      Some(super::StrokeJoin::Miter { .. }) | None => LineJoin::Miter,
    },
    dash,
  }
}

fn expanded_stroke_path(
  path: &Path,
  stroke: &SkStroke,
  page_to_raster: SkTransform,
) -> Option<Path> {
  let resolution_scale = PathStroker::compute_resolution_scale(&page_to_raster);
  let dashed;
  let centerline = if let Some(dash) = stroke.dash.as_ref() {
    dashed = path.dash(dash, resolution_scale)?;
    &dashed
  } else {
    path
  };
  PathStroker::new().stroke(centerline, stroke, resolution_scale)
}

fn draw_office_8x4_stroke(
  pixmap: &mut Surface,
  path: &Path,
  stroke: &Stroke<'static>,
  bounds: Rect,
  commands: Option<&[PathCommand]>,
  page_to_raster: SkTransform,
) -> Option<()> {
  if stroke.width.0 <= 0.0
    || stroke.color.a == 0 && stroke.pattern.is_none() && stroke.gradient.is_none()
  {
    return Some(());
  }
  let sk_stroke = resolved_sk_stroke(stroke);
  let stroked_path = expanded_stroke_path(path, &sk_stroke, page_to_raster)?;
  let mask = office_8x4_sample_mask(pixmap, &stroked_path, FillRule::Winding, page_to_raster)?;
  paint_stroke_mask(
    pixmap,
    &mask,
    stroke,
    bounds,
    commands,
    office_8x4_sample_transform(page_to_raster),
  )
}

fn paint_stroke_mask(
  pixmap: &mut Surface,
  mask: &GrayImage,
  stroke: &Stroke<'static>,
  bounds: Rect,
  commands: Option<&[PathCommand]>,
  page_to_raster: SkTransform,
) -> Option<()> {
  if let Some(gradient) = stroke.gradient.as_ref() {
    if gradient.path.is_some() {
      composite_path_gradient_mask(pixmap, mask, gradient, commands, page_to_raster)?;
    } else {
      paint_sample_mask(
        pixmap,
        mask,
        linear_gradient_paint(gradient, bounds)?,
        page_to_raster,
      )?;
    }
  } else if let Some(pattern) = stroke.pattern {
    let paint = pattern_paint(pattern, bounds.origin, page_to_raster.sx)?;
    paint_sample_mask(pixmap, mask, paint, page_to_raster)?;
  } else {
    paint_sample_mask(pixmap, mask, solid_paint(stroke.color), page_to_raster)?;
  }
  Some(())
}

fn solid_paint(color: Color) -> RasterPaint {
  RasterPaint::rgba8([color.r, color.g, color.b, color.a])
}

fn linear_gradient_paint(
  gradient: &GradientFill<'static>,
  painted_bounds: Rect,
) -> Option<RasterPaint> {
  if gradient.stops.is_empty() {
    return None;
  }
  let bounds = gradient.definition_bounds.unwrap_or(painted_bounds);
  let (start, end) = gradient
    .line
    .unwrap_or_else(|| linear_gradient_line(bounds, gradient.angle_degrees, gradient.scaled));
  let resolved_stops = super::drawingml_gradient::resolved_stops(gradient);
  let stops = resolved_stops
    .iter()
    .map(|stop| {
      let color = if gradient.interpolation == super::GradientInterpolation::FixedGouraud7 {
        let channel = |value: u8| (f32::from(value) * 128.0 / 255.0).round() / 128.0;
        AlphaColor::new([
          channel(stop.color.r),
          channel(stop.color.g),
          channel(stop.color.b),
          f32::from(stop.color.a) / 255.0,
        ])
      } else {
        AlphaColor::from_rgba8(stop.color.r, stop.color.g, stop.color.b, stop.color.a)
      };
      ColorStop::from((stop.position.clamp(0.0, 1.0), color))
    })
    .collect::<Vec<_>>();
  let paint = Gradient::new_linear(
    (f64::from(start.x.0), f64::from(start.y.0)),
    (f64::from(end.x.0), f64::from(end.y.0)),
  )
  .with_interpolation_alpha_space(InterpolationAlphaSpace::Unpremultiplied)
  .with_stops(stops.as_slice());
  Some(RasterPaint::linear_gradient(paint))
}

fn linear_gradient_line(
  bounds: Rect,
  angle_degrees: Option<f32>,
  scaled: bool,
) -> (super::Point, super::Point) {
  let angle = angle_degrees.unwrap_or(0.0).to_radians();
  let mut direction_x = angle.cos();
  let mut direction_y = angle.sin();
  if scaled {
    direction_x *= bounds.size.width.0;
    direction_y *= bounds.size.height.0;
  }
  let length = direction_x.hypot(direction_y).max(f32::EPSILON);
  direction_x /= length;
  direction_y /= length;
  let half_span =
    (direction_x.abs() * bounds.size.width.0 + direction_y.abs() * bounds.size.height.0) / 2.0;
  let center_x = bounds.origin.x.0 + bounds.size.width.0 / 2.0;
  let center_y = bounds.origin.y.0 + bounds.size.height.0 / 2.0;
  (
    super::Point {
      x: super::Pt(center_x - direction_x * half_span),
      y: super::Pt(center_y - direction_y * half_span),
    },
    super::Point {
      x: super::Pt(center_x + direction_x * half_span),
      y: super::Pt(center_y + direction_y * half_span),
    },
  )
}

fn pattern_tile(pattern: PatternFill, pixels_per_point: f32) -> Option<Surface> {
  let minimum_tile_px = match pattern.mask {
    super::PatternMask::EmfPlusHatch(_) => 8.0,
    super::PatternMask::Bitmap8(_) => 1.0,
  };
  let tile_px = (pattern.tile_size_points() * pixels_per_point)
    .round()
    .max(minimum_tile_px) as u32;
  let mut pixmap = Surface::new(tile_px, tile_px)?;
  for y in 0..tile_px {
    for x in 0..tile_px {
      let hatch_x = (u64::from(x) * 8 / u64::from(tile_px)) as i32;
      let hatch_y = (u64::from(y) * 8 / u64::from(tile_px)) as i32;
      let color = if pattern.is_foreground(hatch_x, hatch_y) {
        pattern.foreground
      } else {
        pattern.background
      };
      pixmap.pixels_mut()[y as usize * tile_px as usize + x as usize] =
        associate([color.r, color.g, color.b, color.a]);
    }
  }
  Some(pixmap)
}

fn pattern_paint(pattern: PatternFill, origin: Point, density: f32) -> Option<RasterPaint> {
  RasterPaint::image(
    pattern_tile(pattern, density)?,
    Extend::Repeat,
    ImageQuality::Low,
    pattern_transform(pattern, origin),
  )
}

fn pattern_transform(pattern: PatternFill, bounds_origin: super::Point) -> SkTransform {
  let [x, y] = pattern.origin_points().unwrap_or_else(|| {
    let period = pattern.tile_size_points();
    [bounds_origin.x.0, bounds_origin.y.0].map(|coordinate| (coordinate / period).floor() * period)
  });
  SkTransform::from_translate(x, y)
}

#[cfg(test)]
mod tests {
  use super::{SkTransform, Surface};

  #[test]
  fn glow_hairline_uses_the_host_rule_at_pixel_diamond_contacts() {
    use super::{GlowPathProfile, paint_aliased_hairline_coverage};
    for (profile, both) in [
      (GlowPathProfile::Word, false),
      (GlowPathProfile::PowerPoint, true),
    ] {
      for horizontal in [true, false] {
        let point = |t| if horizontal { (t, 2.0) } else { (2.0, t) };
        let line = kurbo::Line::new(point(0.25), point(3.75));
        let mut mask = image::GrayImage::new(4, 4);
        paint_aliased_hairline_coverage(&mut mask, line, profile);
        assert_eq!(mask.get_pixel(1, 1)[0], 255);
        assert_eq!(mask.get_pixel(2, 2)[0] == 255, both);
      }
    }
  }

  #[test]
  fn soft_edge_reduction_pads_before_halving_the_bitmap() {
    for (support, guard, width) in [(24.5, 25.0, 220), (25.5, 26.0, 221)] {
      let (pixels, scale, offset) = super::reduced_soft_edge_axis(389, support);
      assert_eq!((pixels, offset), (width, guard));
      assert_eq!(scale, width as f32 / (389.0 + 2.0 * guard));
    }
  }

  #[test]
  fn triangle_stroke_applies_translucent_paint_once_including_device_masks() {
    use crate::common::{
      DrawingMlDeviceStroke, StrokeCap, StrokeEnd, StrokeEndKind, StrokeEndSize,
    };

    for device in [false, true] {
      for antialiasing in [
        RasterPrimitiveAntialiasing::PerPrimitive,
        RasterPrimitiveAntialiasing::Direct2dStandard4,
      ] {
        let mut pixmap = Surface::new(160, 60).unwrap();
        let item = crate::common::PathItem {
          bounds: rect(10.0, 15.0, 130.0, 30.0),
          commands: Vec::new(),
          points: vec![
            Point {
              x: Pt(10.0),
              y: Pt(30.0),
            },
            Point {
              x: Pt(140.0),
              y: Pt(30.0),
            },
          ],
          closed: false,
          fill: Fill::None,
          stroke: Some(Stroke {
            width: Pt(6.0),
            color: Color {
              r: 0,
              g: 0,
              b: 0,
              a: 128,
            },
            cap: Some(StrokeCap::Flat),
            tail_end: Some(StrokeEnd {
              kind: StrokeEndKind::Triangle,
              width: StrokeEndSize::Medium,
              length: StrokeEndSize::Medium,
            }),
            drawingml_device: device.then(|| {
              Box::new(DrawingMlDeviceStroke {
                width_emu: 76_200,
                emu_to_points: [1.0 / 12_700.0, 0.0, 0.0, 1.0 / 12_700.0],
                snap: false,
                realized_width_emu: Some(76_200.0),
              })
            }),
            ..Stroke::default()
          }),
        };
        super::draw_path(&mut pixmap, &item, SkTransform::identity(), antialiasing).unwrap();
        assert_eq!(pixmap.pixel(60, 30).unwrap()[3], 128, "shaft");
        assert_eq!(
          pixmap.pixel(123, 30).unwrap()[3],
          128,
          "overlap must not overpaint to 192"
        );
        assert_eq!(
          pixmap.pixel(139, 32).unwrap()[3],
          0,
          "triangle tip has no square shaft corner"
        );
      }
    }
  }

  #[test]
  fn vml_envelope_preview_preserves_logical_positions_and_realized_outlines() {
    use std::borrow::Cow;

    use super::super::{LayoutFontSizes, Pt, TextStyle};
    use crate::text_metrics::TextMetrics;

    let mut metrics = TextMetrics::new();
    for text in ["abc Transform ", "אב i Wm"] {
      for family in ["Arial", "Times New Roman"] {
        for spacing in [0.0, 1.5] {
          for horizontal_scale in [0.8, 1.0, 1.2] {
            let style = TextStyle {
              font_family: Some(Cow::Borrowed(family)),
              complex_font_family: Some(Cow::Borrowed(family)),
              font_size: Pt(11.04),
              complex_font_size: Some(Pt(14.04)),
              character_spacing: Pt(spacing),
              horizontal_scale: Some(horizontal_scale),
              layout_font_sizes: Some(LayoutFontSizes {
                primary: Pt(11.0),
                complex: Some(Pt(14.0)),
              }),
              ..TextStyle::default()
            };
            let paint = metrics.shape_text(text, &style).unwrap();
            let mut logical_style = style.clone();
            logical_style.font_size = Pt(11.0);
            logical_style.complex_font_size = Some(Pt(14.0));
            let logical = metrics.shape_text(text, &logical_style).unwrap();
            let preview = super::shape_text_for_warp(text, &style, &mut metrics).unwrap();
            assert_eq!(preview.width_pt, logical.width_pt);
            assert_eq!(preview.glyphs.len(), logical.glyphs.len());
            for ((actual, painted), expected) in preview
              .glyphs
              .iter()
              .zip(&paint.glyphs)
              .zip(&logical.glyphs)
            {
              assert_eq!(actual.font_size_pt, painted.font_size_pt);
              assert_eq!(actual.bounds_em, painted.bounds_em);
              assert!(
                (actual.x_advance_em * actual.font_size_pt
                  - expected.x_advance_em * expected.font_size_pt)
                  .abs()
                  < 0.00001
              );
              assert!(
                (actual.x_offset_em * actual.font_size_pt
                  - expected.x_offset_em * expected.font_size_pt)
                  .abs()
                  < 0.00001
              );
              assert!(
                (actual.y_offset_em * actual.font_size_pt
                  - expected.y_offset_em * expected.font_size_pt)
                  .abs()
                  < 0.00001
              );
            }
          }
        }
      }
    }
  }

  #[test]
  fn vector_scene_interpolates_fixed_gouraud_before_rounding_to_bytes() {
    let gradient = super::GradientFill {
      stops: [(0.0, 128), (1.0, 131)]
        .into_iter()
        .map(|(position, gray)| super::super::GradientStop {
          position,
          color: super::Color {
            r: gray,
            g: gray,
            b: gray,
            a: 255,
          },
          scheme: None,
        })
        .collect(),
      interpolation: super::super::GradientInterpolation::FixedGouraud7,
      line: Some((
        crate::model::common_point(0.0, 0.0),
        crate::model::common_point(1.0, 0.0),
      )),
      ..Default::default()
    };
    let items = [super::DisplayItem::Rect(super::RectItem {
      bounds: crate::model::common_rect(0.0, 0.0, 1.0, 1.0),
      fill: super::Fill::Gradient(gradient),
      stroke: None,
    })];
    let image = super::rasterize_vector_scene_at_mapping(
      &items,
      super::PageToRasterMapping {
        width_px: 1,
        height_px: 1,
        scale_x: 1.0,
        scale_y: 1.0,
        translate_x: 0.0,
        translate_y: 0.0,
        text_hinting: None,
      },
    )
    .unwrap();
    // Native vertex levels64/128 and66/128 interpolate to65/128, which
    // rounds to129. Interpolating their already rounded RGB8 yields130.
    assert_eq!(image.as_raw(), &[129, 129, 129, 255]);
  }

  #[test]
  fn vector_scene_samples_gradient_color_at_pixel_center_even_on_partial_coverage() {
    let items = [super::DisplayItem::Rect(super::RectItem {
      bounds: crate::model::common_rect(0.0, 0.0, 1.6, 2.0),
      fill: super::Fill::Gradient(super::GradientFill {
        stops: [
          (
            0.0,
            super::Color {
              r: 0,
              g: 0,
              b: 0,
              a: 255,
            },
          ),
          (
            1.0,
            super::Color {
              r: 255,
              g: 255,
              b: 255,
              a: 255,
            },
          ),
        ]
        .into_iter()
        .map(|(position, color)| super::super::GradientStop {
          position,
          color,
          scheme: None,
        })
        .collect(),
        line: Some((
          crate::model::common_point(1.2, 0.0),
          crate::model::common_point(1.4, 0.0),
        )),
        ..Default::default()
      }),
      stroke: None,
    })];
    let image = super::rasterize_vector_scene_at_mapping(
      &items,
      super::PageToRasterMapping {
        width_px: 2,
        height_px: 2,
        scale_x: 1.0,
        scale_y: 1.0,
        translate_x: 0.0,
        translate_y: 0.0,
        text_hinting: None,
      },
    )
    .unwrap();
    let pixel = image.get_pixel(1, 0);
    assert!(pixel[3] > 0 && pixel[3] < 255);
    assert_eq!(&pixel.0[..3], &[255, 255, 255]);
  }

  #[test]
  fn vector_scene_resolves_shared_face_coverage_without_background_seams() {
    let rect = |x, width, color| {
      super::DisplayItem::Rect(super::RectItem {
        bounds: crate::model::common_rect(x, 0.0, width, 4.0),
        fill: super::Fill::Solid(color),
        stroke: None,
      })
    };
    let red = crate::model::common_rgb(crate::model::RgbColor { r: 255, g: 0, b: 0 }, 1.0);
    let blue = crate::model::common_rgb(crate::model::RgbColor { r: 0, g: 0, b: 255 }, 1.0);
    let items = [rect(0.0, 3.4, red), rect(3.4, 4.6, blue)];
    let mapping = super::PageToRasterMapping {
      width_px: 8,
      height_px: 4,
      scale_x: 1.0,
      scale_y: 1.0,
      translate_x: 0.0,
      translate_y: 0.0,
      text_hinting: None,
    };
    let image = super::rasterize_vector_scene_at_mapping(&items, mapping).unwrap();
    assert!(image.pixels().all(|pixel| pixel[3] == 255));
    assert!(image.get_pixel(3, 1)[0] > 0 && image.get_pixel(3, 1)[2] > 0);
    let independent = super::rasterize_vector_items_at_mapping(
      &items,
      mapping,
      super::RasterPrimitiveAntialiasing::PerPrimitive,
    )
    .unwrap();
    assert!(independent.get_pixel(3, 1)[3] < 255);
  }

  #[test]
  fn material_texture_resolves_each_paint_before_source_over() {
    let mut result = Surface::new(1, 2).unwrap();
    let mut samples = Surface::new(8, 4).unwrap();
    // Half-covered opaque fill, then the same half-covered 60%-opaque
    // outline. Correlated sample composition would incorrectly give 128.
    for pixel in samples.data_mut()[..16 * 4]
      .as_chunks_mut::<4>()
      .0
      .iter_mut()
    {
      pixel.copy_from_slice(&[128, 64, 32, 255]);
    }
    super::composite_material_sample_band(&mut result, &samples, 1);
    assert_eq!(result.pixel(0, 1).unwrap()[3], 128);
    for pixel in samples.data_mut()[..16 * 4]
      .as_chunks_mut::<4>()
      .0
      .iter_mut()
    {
      pixel.copy_from_slice(&[120, 60, 12, 153]);
    }
    super::composite_material_sample_band(&mut result, &samples, 1);
    assert_eq!(result.pixel(0, 1).unwrap()[3], 166);
    assert_eq!(result.pixel(0, 0).unwrap()[3], 0);
  }

  #[test]
  fn story_area_resolve_weights_fractional_edges_and_premultiplied_colors() {
    let source =
      image::RgbaImage::from_raw(3, 1, vec![255, 0, 0, 255, 0, 0, 255, 255, 0, 255, 0, 0]).unwrap();
    let resolved = super::resize_premultiplied_rgba_area(&source, 2, 1);
    assert_eq!(resolved.get_pixel(0, 0).0, [170, 0, 85, 255]);
    assert_eq!(resolved.get_pixel(1, 0).0, [0, 0, 255, 85]);
    let vertical = image::imageops::rotate90(&source);
    assert_eq!(
      super::resize_premultiplied_rgba_area(&vertical, 1, 2),
      image::imageops::rotate90(&resolved),
    );
    let identity = super::resize_premultiplied_rgba_area(&source, 3, 1);
    assert_eq!(identity.get_pixel(0, 0), source.get_pixel(0, 0));
    assert_eq!(identity.get_pixel(1, 0), source.get_pixel(1, 0));
    assert_eq!(identity.get_pixel(2, 0).0, [0; 4]);
  }

  use super::{FillRule as SkFillRule, Surface as SkPixmap};
  use super::{
    MAX_EFFECT_RASTER_PIXELS, PageToRasterMapping, RasterPrimitiveAntialiasing, RasterSourceExtent,
    SourceLayer, WordShapeEffectSourceProfile, bounded_effect_raster_grid,
    collect_source_layer_item, effect_pixels_per_point_with_max, office_8x4_sample_mask,
    office_simple_glow_pixels_per_point, place_drawing_raster_on_transparent_surface,
    raster_pixel_extent, rasterize_group_items_for_effects,
    rasterize_group_items_for_effects_at_pixels_per_point,
    rasterize_group_items_for_effects_at_pixels_per_point_with_extent, rasterize_vector_items,
    rasterize_vector_items_for_effects,
    rasterize_vector_items_for_effects_as_local_source_at_pixels_per_point_with_antialiasing,
    rasterize_vector_items_for_effects_at_pixels_per_point_with_extent_and_antialiasing,
    rasterize_vector_items_for_effects_via_dpi_compensated_source_surface,
    rasterize_vector_items_for_effects_with_mapping,
    rasterize_word_shape_effect_source_via_base_surface,
    resize_inclusive_far_edge_premultiplied_linear, resolve_box_filtered_rgba,
    resolve_text_raster_fill, static_3d_text_outline_material_inset_px, text_outline_material_item,
  };
  use bytes::Bytes;
  use image::codecs::png::PngEncoder;
  use image::{ColorType, ImageEncoder, Rgba, RgbaImage};
  use std::borrow::Cow;
  use std::sync::Arc;
  use tiny_skia_path::PathBuilder as SkPathBuilder;

  #[test]
  fn black_rectangle_mask_preserves_rgba_coverage_and_filtering() {
    let items: Vec<_> = [
      (0.12, 0.37, 23.8, 0.48),
      (314.0 / 100.0, -0.25, 0.5, 35.0),
      (3.2, 7.1, 18.0, 0.5),
      (8.31, 2.35, 0.36, 28.4),
      (17.0, 30.2, 11.0, 5.5),
    ]
    .into_iter()
    .map(|(x, y, width, height)| {
      DisplayItem::Rect(RectItem {
        bounds: rect(x, y, width, height),
        fill: Fill::Solid(Color {
          r: 0,
          g: 0,
          b: 0,
          a: 255,
        }),
        stroke: None,
      })
    })
    .collect();
    for phase in [0.0, 0.3, 0.5, 0.75] {
      let mapping = PageToRasterMapping {
        width_px: 257,
        height_px: 311,
        scale_x: 600.0 / 72.0,
        scale_y: 600.0 / 72.0,
        translate_x: phase,
        translate_y: -phase,
        text_hinting: None,
      };
      let rgba = super::rasterize_vector_items_at_mapping(
        &items,
        mapping,
        RasterPrimitiveAntialiasing::Aliased,
      )
      .unwrap();
      for (width_px, height_px) in [(41, 49), (85, 103)] {
        for filter in [
          super::RasterResolveFilter::Triangle,
          super::RasterResolveFilter::Area,
        ] {
          let target = super::RasterTargetSurface {
            width_px,
            height_px,
            filter,
          };
          let actual = super::rasterize_black_rectangles_via_mask(&items, mapping, target).unwrap();
          let expected = if filter == super::RasterResolveFilter::Area {
            super::resize_premultiplied_rgba_area(&rgba, width_px, height_px)
          } else {
            super::resize_premultiplied_rgba(
              &rgba,
              width_px,
              height_px,
              image::imageops::FilterType::Triangle,
            )
          };
          assert_eq!(
            actual, expected,
            "phase={phase}, target={width_px}x{height_px}, {filter:?}"
          );
        }
      }
    }
  }

  #[test]
  fn locked_canvas_integral_stroke_bounds_do_not_gain_an_extra_pixel() {
    let origin = Point {
      x: Pt(90.0),
      y: Pt(143.77),
    };
    let bounds = rect(origin.x.0 - 0.36, origin.y.0 - 0.36, 428.28, 315.72);
    let mapping = super::enclosing_source_grid_mapping(bounds, origin, 600.0, None).unwrap();
    assert_eq!((mapping.width_px, mapping.height_px), (3569, 2631));
    let wider = rect(bounds.origin.x.0, bounds.origin.y.0, 428.281, 315.72);
    let mapping = super::enclosing_source_grid_mapping(wider, origin, 600.0, None).unwrap();
    assert_eq!((mapping.width_px, mapping.height_px), (3570, 2631));
  }

  #[test]
  fn locked_canvas_source_grid_matches_native_rotated_phase_controls() {
    // Actual 30-degree rectangles: six positive/negative phases, no pen or
    // a 0.75pt miter pen, at 192 and 600 DPI. Native page-anchor controls keep
    // these local device rectangles unchanged. Bounds and grid are distinct
    // owners: axis-aligned primitives may realize their geometry beforehand.
    let native: [(f64, [f32; 4], [i32; 4]); 24] = [
      (
        192.0,
        [-29.227_293, -7.395_378_6, 114.764_3, 121.968_37],
        [-78, -20, 307, 326],
      ),
      (
        600.0,
        [-29.227_293, -7.395_378_6, 114.764_3, 121.968_37],
        [-244, -62, 957, 1017],
      ),
      (
        192.0,
        [-12.007_293, -24.615_38, 131.984_3, 104.748_37],
        [-33, -66, 352, 280],
      ),
      (
        600.0,
        [-12.007_293, -24.615_38, 131.984_3, 104.748_37],
        [-101, -206, 1100, 873],
      ),
      (
        192.0,
        [-11.977_293, -24.645_378, 132.014_3, 104.718_37],
        [-32, -66, 353, 280],
      ),
      (
        600.0,
        [-11.977_293, -24.645_378, 132.014_3, 104.718_37],
        [-100, -206, 1101, 873],
      ),
      (
        192.0,
        [-11.947_293, -24.675_379, 132.044_3, 104.688_37],
        [-32, -66, 353, 280],
      ),
      (
        600.0,
        [-11.947_293, -24.675_379, 132.044_3, 104.688_37],
        [-100, -206, 1101, 873],
      ),
      (
        192.0,
        [-11.847_293, -24.775_38, 132.144_3, 104.588_37],
        [-32, -67, 353, 279],
      ),
      (
        600.0,
        [-11.847_293, -24.775_38, 132.144_3, 104.588_37],
        [-99, -207, 1102, 872],
      ),
      (
        192.0,
        [5.272_707, -41.895_38, 149.264_3, 87.468_37],
        [14, -112, 399, 234],
      ),
      (
        600.0,
        [5.272_707, -41.895_38, 149.264_3, 87.468_37],
        [43, -350, 1244, 729],
      ),
      (
        192.0,
        [-29.739_553, -7.907_638, 115.276_56, 122.480_63],
        [-80, -22, 308, 327],
      ),
      (
        600.0,
        [-29.739_553, -7.907_638, 115.276_56, 122.480_63],
        [-248, -66, 961, 1021],
      ),
      (
        192.0,
        [-12.519_553, -25.127_638, 132.496_57, 105.260_63],
        [-34, -68, 354, 281],
      ),
      (
        600.0,
        [-12.519_553, -25.127_638, 132.496_57, 105.260_63],
        [-105, -210, 1105, 878],
      ),
      (
        192.0,
        [-12.489_552_5, -25.157_639, 132.526_57, 105.230_63],
        [-34, -68, 354, 281],
      ),
      (
        600.0,
        [-12.489_552_5, -25.157_639, 132.526_57, 105.230_63],
        [-105, -210, 1105, 877],
      ),
      (
        192.0,
        [-12.459_553, -25.187_637, 132.556_56, 105.200_63],
        [-34, -68, 354, 281],
      ),
      (
        600.0,
        [-12.459_553, -25.187_637, 132.556_56, 105.200_63],
        [-104, -210, 1105, 877],
      ),
      (
        192.0,
        [-12.359_552, -25.287_638, 132.656_56, 105.100_63],
        [-33, -68, 354, 281],
      ),
      (
        600.0,
        [-12.359_552, -25.287_638, 132.656_56, 105.100_63],
        [-103, -211, 1106, 876],
      ),
      (
        192.0,
        [4.760_447_5, -42.407_64, 149.776_57, 87.980_63],
        [12, -114, 400, 235],
      ),
      (
        600.0,
        [4.760_447_5, -42.407_64, 149.776_57, 87.980_63],
        [39, -354, 1249, 734],
      ),
    ];
    for (dpi, [left, top, right, bottom], [x0, y0, x1, y1]) in native {
      for (x, y) in [(0.0, 0.0), (151.7, 108.333_79), (151.85, 108.483_79)] {
        let origin = Point { x: Pt(x), y: Pt(y) };
        let mapping = super::enclosing_source_grid_mapping(
          rect(x + left, y + top, right - left, bottom - top),
          origin,
          dpi,
          None,
        )
        .unwrap();
        assert_eq!(mapping.width_px, (x1 - x0) as u32);
        assert_eq!(mapping.height_px, (y1 - y0) as u32);
        let scale = dpi as f32 / 72.0;
        assert!((x * scale + mapping.translate_x + x0 as f32).abs() < 0.0002);
        assert!((y * scale + mapping.translate_y + y0 as f32).abs() < 0.0002);
      }
    }
    assert!(
      super::enclosing_source_grid_mapping(
        rect(0.0, 0.0, f32::INFINITY, 1.0),
        Point {
          x: Pt(0.0),
          y: Pt(0.0)
        },
        600.0,
        None,
      )
      .is_none()
    );
  }

  #[test]
  fn large_black_rectangle_surface_retains_density_with_bounded_mask_storage() {
    let mut items = vec![DisplayItem::Rect(RectItem {
      bounds: rect(20.0, 20.0, 0.5, 580.0),
      fill: Fill::Solid(Color {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
      }),
      stroke: None,
    })];
    let effects = crate::common::drawingml_image_effects::ImageEffectContainer {
      kind: crate::common::drawingml_image_effects::ImageEffectContainerKind::Sibling,
      effects: Vec::new(),
    };
    let source = super::RasterSourceSurface {
      bounds: rect(0.0, 0.0, 384.0, 601.2),
      dpi: 600.0,
      extent: RasterSourceExtent::Round,
      device_grid_origin: None,
      text_hinting: None,
      primitive_antialiasing: RasterPrimitiveAntialiasing::Aliased,
    };
    let target = super::RasterTargetSurface {
      width_px: 64,
      height_px: 100,
      filter: super::RasterResolveFilter::Area,
    };
    let raster = super::rasterize_vector_items_for_effects_via_source_surface(
      &items, &effects, source, target,
    )
    .expect("a black grid needs one coverage byte per source pixel");
    assert_eq!(raster.image.dimensions(), (64, 100));
    assert_eq!(raster.pixels_per_point, 600.0 / 72.0);
    assert!(raster.image.pixels().any(|pixel| pixel[3] > 0));
    assert!(raster.image.pixels().all(|pixel| pixel.0[..3] == [0; 3]));
    let DisplayItem::Rect(item) = &mut items[0] else {
      unreachable!()
    };
    item.fill = Fill::Solid(Color {
      r: 255,
      g: 0,
      b: 0,
      a: 255,
    });
    assert!(
      super::rasterize_vector_items_for_effects_via_source_surface(
        &items, &effects, source, target,
      )
      .is_none(),
      "other materials retain the existing RGBA allocation guard"
    );
  }

  #[test]
  fn texture_effect_source_preserves_physical_period_phase_alpha_and_clip() {
    let pixels = [
      255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 255, 255, 255, 255, 0,
    ];
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(&pixels, 2, 2, ColorType::Rgba8.into())
      .unwrap();
    let rectangle = RectItem {
      bounds: rect(1.0, 1.0, 12.0, 12.0),
      fill: Fill::Texture(Box::new(crate::common::TextureFill {
        transform: Default::default(),
        alt_text: None,
        bytes: png.into(),
        content_type: Some("image/png".into()),
        tile_size: crate::common::Size {
          width: Pt(4.0),
          height: Pt(4.0),
        },
        raster_sample_size: None,
        origin: crate::common::Point {
          x: Pt(0.25),
          y: Pt(0.5),
        },
        blip_compression_state: crate::common::BlipCompressionState::NotApplicable,
      })),
      stroke: None,
    };
    for antialiasing in [
      RasterPrimitiveAntialiasing::PerPrimitive,
      RasterPrimitiveAntialiasing::Direct2dStandard4,
      RasterPrimitiveAntialiasing::ExactAliasedFill,
    ] {
      let mut canvas = SkPixmap::new(16, 16).unwrap();
      super::draw_rect(
        &mut canvas,
        &rectangle,
        super::SkTransform::identity(),
        antialiasing,
      )
      .expect("texture paint remains an effect source");
      assert_eq!(canvas.pixel(0, 0).unwrap()[3], 0);
      assert!(canvas.pixel(2, 2).unwrap()[3] > 0);
      assert_ne!(canvas.pixel(2, 2), canvas.pixel(4, 2));
      for y in 2..8 {
        for x in 2..8 {
          assert_eq!(canvas.pixel(x, y), canvas.pixel(x + 4, y));
          assert_eq!(canvas.pixel(x, y), canvas.pixel(x, y + 4));
        }
      }
    }
  }

  #[test]
  fn native_source_rejects_unbounded_group_coordinates_before_allocation() {
    let effects = ImageEffectContainer {
      kind: ImageEffectContainerKind::Tree,
      effects: vec![ImageEffect::Identity],
    };
    for (width, height) in [(2_143_141.5, 1_428_761.4), (f32::INFINITY, 100.0)] {
      assert!(
        super::rasterize_vector_items_for_effects_via_source_surface(
          &[],
          &effects,
          super::RasterSourceSurface {
            bounds: rect(0.0, 0.0, width, height),
            dpi: 600.0,
            extent: RasterSourceExtent::Outward,
            device_grid_origin: None,
            text_hinting: None,
            primitive_antialiasing: RasterPrimitiveAntialiasing::Direct2dStandard4,
          },
          super::RasterTargetSurface {
            width_px: 468,
            height_px: 312,
            filter: super::RasterResolveFilter::Native,
          },
        )
        .is_none()
      );
    }
  }

  #[test]
  fn rgba_transfer_reuses_the_surface_buffer_and_unassociates_channels() {
    let mut surface = SkPixmap::new(3, 1).unwrap();
    surface
      .pixels_mut()
      .copy_from_slice(&[[63, 39, 100, 125], [125, 22, 75, 255], [0; 4]]);
    let original_buffer = surface.data().as_ptr();
    let rgba = surface.into_rgba();
    assert_eq!(rgba.as_raw().as_ptr(), original_buffer);
    assert_eq!(
      rgba.as_raw(),
      &[129, 80, 204, 125, 125, 22, 75, 255, 0, 0, 0, 0]
    );
  }

  use crate::common::drawingml_image_effects::{
    ImageEffect, ImageEffectContainer, ImageEffectContainerKind, ImageEffectSourceReference,
  };
  use crate::common::{
    Color, DisplayItem, Fill, GradientFill, GradientPath, GradientPathContext, GradientPathKind,
    GradientStop, ImageCrop, ImageItem, PathCommand, PathItem, PdfGlyphOutlineOptions, Point, Pt,
    Rect, RectItem, RelativeRect, Size, Stroke, StrokeAlignment, TextRun, TextStyle, Transform,
  };

  fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
    Rect {
      origin: Point { x: Pt(x), y: Pt(y) },
      size: Size {
        width: Pt(width),
        height: Pt(height),
      },
    }
  }

  #[test]
  fn powerpoint_blurred_line_source_realizes_actual_grid_and_cosmetic_pen() {
    use crate::common::drawingml_image_effects::EffectOutputBounds;
    for (pen, expected) in [
      (2.0, vec![0, 0, 64, 191, 0, 0]),
      (2.25, vec![0, 0, 64, 191, 0, 0]),
      (2.28, vec![0, 0, 255, 255, 0, 0]),
      (3.75, vec![0, 0, 191, 255, 255, 0, 0]),
      (6.0, vec![0, 0, 191, 255, 255, 255, 0, 0]),
    ] {
      for additional_distance in [0.0, 3.0, 15.0] {
        let frame = rect(96.0, 252.0, 120.0, 0.0);
        let item = DisplayItem::Line(crate::common::LineItem {
          start: frame.origin,
          end: Point {
            x: Pt(216.0),
            y: Pt(252.0),
          },
          kind: crate::common::LineKind::Stroke,
          stroke: Stroke {
            width: Pt(pen),
            color: Color {
              a: 255,
              ..Default::default()
            },
            cap: Some(crate::common::StrokeCap::Flat),
            ..Default::default()
          },
        });
        let radius = 40000.0 / 12700.0;
        let offset = 20000.0 / 12700.0 + additional_distance;
        let ppp = 48.0 / 72.0;
        let sample = super::office_shape_shadow_bitmap_sample_bounds(
          frame,
          EffectOutputBounds {
            left_pt: -radius,
            top_pt: offset - pen * 0.5 - radius,
            right_pt: 120.0 + pen * 0.5 + radius,
            bottom_pt: offset + pen * 0.5 + radius,
          },
          radius,
          ppp,
        );
        let (raster, scale) =
          super::rasterize_powerpoint_blurred_line_source(&[item], sample, (0.0, offset), ppp)
            .unwrap();
        let column = (0..raster.image.height())
          .map(|y| raster.image.get_pixel(raster.image.width() / 2, y)[3])
          .collect::<Vec<_>>();
        assert_eq!(column, expected, "pen={pen} offset={offset}");
        assert!(scale.x.is_finite() && scale.y.is_finite());
      }
    }
  }

  #[test]
  fn powerpoint_sharp_shadow_source_keeps_inclusive_range_and_device_pen() {
    use crate::common::drawingml_image_effects::EffectOutputBounds;
    let ppp = 200.0 / 72.0;
    for height in [30.0, 30.12] {
      for width in [0.0, 0.72, 0.75] {
        for offset in [0.0, 11.0 / 2.0_f32.sqrt()] {
          let frame = rect(96.0, 120.0, 120.0, height);
          let item = DisplayItem::Rect(RectItem {
            bounds: frame,
            fill: Fill::Solid(Color {
              a: 255,
              ..Default::default()
            }),
            stroke: (width > 0.0).then_some(Stroke {
              width: Pt(width),
              color: Color {
                a: 255,
                ..Default::default()
              },
              ..Default::default()
            }),
          });
          let output = super::office_shape_shadow_bitmap_sample_bounds(
            frame,
            EffectOutputBounds {
              left_pt: offset - width / 2.0,
              top_pt: offset - width / 2.0,
              right_pt: 120.0 + offset + width / 2.0,
              bottom_pt: height + offset + width / 2.0,
            },
            0.0,
            ppp,
          );
          let raster = super::rasterize_powerpoint_sharp_shadow_source(
            &[item],
            output,
            (offset, offset),
            ppp,
            true,
          )
          .unwrap();
          let image = raster.image;
          let (w, h) = image.dimensions();
          assert_eq!((w, h), if width == 0.0 { (334, 84) } else { (336, 86) });
          assert_eq!(image.get_pixel(w / 2, 0)[3], 128);
          assert_eq!(image.get_pixel(w / 2, h - 1)[3], 191);
          assert!((1..h - 1).all(|y| image.get_pixel(w / 2, y)[3] == 255));
          assert_eq!(image.get_pixel(0, h / 2)[3], 159);
          assert_eq!(
            image.get_pixel(w - 1, h / 2)[3],
            if offset == 0.0 { 191 } else { 159 }
          );
        }
      }
    }
  }

  #[test]
  fn powerpoint_reflection_source_retains_terminal_half_sample_on_each_axis() {
    for (width, height, divisor, dimensions) in [
      (84.345, 77.865, 1.0, (113, 104)),
      (85.545, 79.065, 1.0, (115, 106)),
      (89.970, 83.490, 2.0, (60, 56)),
      (95.595, 89.115, 3.0, (43, 40)),
    ] {
      let nominal = 96.0 / 72.0 / divisor;
      let (raster, scale) = super::rasterize_powerpoint_transformed_backdrop_source(
        &[],
        rect(0.0, 0.0, width, height),
        crate::common::Transform::default(),
        96.0 / 72.0,
        nominal,
      )
      .unwrap();
      assert_eq!(raster.image.dimensions(), dimensions);
      assert!((scale.x * nominal * (width + 0.5 / nominal) - dimensions.0 as f32).abs() < 0.0001);
      assert!((scale.y * nominal * (height + 0.5 / nominal) - dimensions.1 as f32).abs() < 0.0001);
    }
    assert!(
      super::rasterize_powerpoint_transformed_backdrop_source(
        &[],
        rect(0.0, 0.0, 100000.0, 100000.0),
        crate::common::Transform::default(),
        96.0 / 72.0,
        96.0 / 72.0,
      )
      .is_none()
    );
  }

  #[test]
  fn powerpoint_sharp_shadow_rejects_unbounded_source_allocation() {
    assert!(
      super::rasterize_powerpoint_sharp_shadow_source(
        &[],
        rect(0.0, 0.0, 1_000_000.0, 1_000_000.0),
        (0.0, 0.0),
        200.0 / 72.0,
        true,
      )
      .is_none()
    );
  }

  #[test]
  fn text_raster_fill_uses_word_focus_and_farthest_container_corner() {
    let bounds = rect(20.0, 30.0, 100.0, 50.0);
    let mut fill = Fill::Gradient(GradientFill {
      path: Some(GradientPath {
        kind: GradientPathKind::Circle,
        context: GradientPathContext::WordprocessingText,
        fill_to: RelativeRect {
          left: 0.5,
          top: 1.3,
          right: 0.5,
          bottom: -0.3,
        },
        transform: Transform::default(),
        mirror_tile: false,
      }),
      ..Default::default()
    });

    resolve_text_raster_fill(&mut fill, bounds);

    let Fill::Gradient(gradient) = fill else {
      unreachable!();
    };
    let path = gradient.path.unwrap();
    let radius = 65.0_f32.hypot(50.0);
    assert_eq!(gradient.definition_bounds, Some(bounds));
    assert_eq!(path.fill_to.left, 0.5);
    assert_eq!(path.fill_to.top, 0.5);
    assert!((path.transform.m11 - radius * 2.0).abs() < 1.0e-4);
    assert!((path.transform.dx.0 + radius - 70.0).abs() < 1.0e-4);
    assert!((path.transform.dy.0 + radius - 95.0).abs() < 1.0e-4);
  }

  #[test]
  fn specialized_raster_cap_keeps_the_shared_pixel_budget() {
    let small = effect_pixels_per_point_with_max(70.0, 72.0, 200.0 / 72.0);
    assert!((small - 200.0 / 72.0).abs() < 0.001);

    let large = effect_pixels_per_point_with_max(500.0, 500.0, 200.0 / 72.0);
    assert!(large < 200.0 / 72.0);
    assert!(500.0 * 500.0 * large * large <= MAX_EFFECT_RASTER_PIXELS + 1.0);
  }

  #[test]
  fn fixed_output_effect_raster_size_guard_checks_actual_area_without_overflow() {
    assert!(super::fixed_output_effect_raster_size_fits(4000, 4000));
    assert!(super::fixed_output_effect_raster_size_fits(8000, 2000));
    assert!(!super::fixed_output_effect_raster_size_fits(4001, 4001));
    assert!(!super::fixed_output_effect_raster_size_fits(8000, 2001));
    assert!(!super::fixed_output_effect_raster_size_fits(
      u32::MAX,
      u32::MAX
    ));
  }

  #[test]
  fn fixed_output_effect_grid_does_not_inherit_the_preview_budget() {
    let density = 200.0 / 72.0;
    for scale in [0.25, 0.4, 0.5, 0.75, 1.0, 1.25] {
      for shadow_scale in [1.0, 2.0] {
        let bounds = rect(
          70.85,
          70.85,
          246.75 * scale * shadow_scale,
          139.5 * scale * shadow_scale,
        );
        let (aligned, actual) = super::fixed_output_effect_raster_grid(bounds, density);
        assert_eq!(actual, density);
        assert_eq!(aligned, super::align_rect_to_pixel_grid(bounds, density));
      }
    }
    // The caller's actual blur/output tier still owns the upper density.
    for requested in [0.5, 0.25, (96.0 / 72.0) / 7.0, (96.0 / 72.0) / 9.0] {
      let (_, blurred) =
        super::fixed_output_effect_raster_grid(rect(0.0, 0.0, 500.0, 500.0), requested);
      assert_eq!(blurred, requested);
      let source = super::fixed_output_effect_pixels_per_point(500.0, 500.0, requested);
      assert_eq!(source, requested);
    }
    // Allocation protection is independent of that tier; it is not removed.
    let (large, capped) =
      super::fixed_output_effect_raster_grid(rect(0.0, 0.0, 4000.0, 4000.0), density);
    assert!(capped < density);
    assert!(
      large.size.width.0 * large.size.height.0 * capped * capped
        <= super::MAX_FIXED_OUTPUT_EFFECT_RASTER_PIXELS + 1.0
    );
  }

  #[test]
  fn fixed_output_source_density_survives_preview_budget_boundary() {
    let effects = super::super::drawingml_image_effects::ImageEffectContainer {
      kind: super::super::drawingml_image_effects::ImageEffectContainerKind::Sibling,
      effects: Vec::new(),
    };
    for density in [96.0 / 72.0, 200.0 / 72.0] {
      for size in [100.0, 400.0] {
        let raster = super::rasterize_vector_items_for_effects_at_fixed_output_pixels_per_point(
          &[],
          rect(3.25, 7.5, size, size),
          &effects,
          density,
        )
        .unwrap();
        assert_eq!(raster.pixels_per_point, density);
        let extent = super::raster_pixel_extent(size, density);
        assert_eq!(raster.image.dimensions(), (extent, extent));
        let requested = rect(3.25, 7.5, size, size);
        let displayed = raster.bounds_at_pixel_density(requested.origin);
        assert_eq!(displayed.origin, requested.origin);
        assert!((displayed.size.width.0 * density - extent as f32).abs() < 0.001);
        assert!((displayed.size.height.0 * density - extent as f32).abs() < 0.001);
        assert!(displayed.size.width.0 + 0.0001 >= size);
        assert!(displayed.size.width.0 < size + 1.0 / density + 0.0001);
      }
    }
    for (size, density) in [
      (1.0e9, 200.0 / 72.0),
      (10.0, f32::NAN),
      (10.0, 0.0),
      (f32::INFINITY, 1.0),
    ] {
      assert!(
        super::rasterize_vector_items_for_effects_at_fixed_output_pixels_per_point(
          &[],
          rect(0.0, 0.0, size, size),
          &effects,
          density,
        )
        .is_none()
      );
    }
  }

  #[test]
  fn uniform_raster_display_does_not_compress_fractional_requested_extents() {
    for density in [96.0 / 72.0, 200.0 / 72.0] {
      for width in [29.999, 30.0, 30.001, 248.44318] {
        let requested = rect(-7.25, 155.90796, width, 143.23581);
        let raster = super::rasterize_vector_items_for_effects_at_fixed_output_pixels_per_point(
          &[],
          requested,
          &super::super::drawingml_image_effects::ImageEffectContainer {
            kind: super::super::drawingml_image_effects::ImageEffectContainerKind::Sibling,
            effects: Vec::new(),
          },
          density,
        )
        .unwrap();
        let displayed = raster.bounds_at_pixel_density(requested.origin);
        assert_eq!(displayed.origin, requested.origin);
        for (physical, pixels) in [
          (displayed.size.width.0, raster.image.width()),
          (displayed.size.height.0, raster.image.height()),
        ] {
          assert!((physical / pixels as f32 - 1.0 / density).abs() < 0.000001);
        }
      }
    }
  }

  #[test]
  fn office_simple_glow_density_keeps_exact_reference_tier_edges() {
    let print = crate::units::OFFICE_FIXED_OUTPUT_RASTER_DPI;
    let samples = [
      (5.75, 200.0),
      (5.76, 200.0),
      (5.77, 100.0),
      (11.51, 100.0),
      (11.52, 100.0),
      (11.53, 200.0 / 3.0),
      (17.27, 200.0 / 3.0),
      (17.28, 200.0 / 3.0),
      (17.29, 50.0),
      (34.55, 200.0 / 6.0),
      (34.56, 200.0 / 6.0),
      (34.57, 200.0 / 7.0),
      (36.0, 200.0 / 7.0),
      (48.0, 200.0 / 9.0),
    ];
    for (radius_pt, expected_dpi) in samples {
      let actual_dpi =
        office_simple_glow_pixels_per_point(print, radius_pt) * crate::units::POINTS_PER_INCH;
      assert!(
        (actual_dpi - expected_dpi).abs() < 0.0001,
        "radius={radius_pt}, actual_dpi={actual_dpi}"
      );
    }
  }

  #[test]
  fn effect_grid_encloses_fractional_and_negative_logical_bounds() {
    let (aligned, pixels_per_point) = bounded_effect_raster_grid(rect(10.3, -2.1, 5.2, 3.0), 2.0);

    assert!((pixels_per_point - 2.0).abs() < f32::EPSILON);
    assert_eq!(aligned, rect(10.0, -2.5, 5.5, 3.5));
    assert!(aligned.origin.x.0 <= 10.3);
    assert!(aligned.origin.y.0 <= -2.1);
    assert!(aligned.origin.x.0 + aligned.size.width.0 >= 15.5);
    assert!(aligned.origin.y.0 + aligned.size.height.0 >= 0.9);
  }

  #[test]
  fn pixel_extent_does_not_ceil_an_aligned_integer_twice() {
    let pixels_per_point = 200.0 / 72.0;

    // The values are the 116-pixel Word static-3D target after an absolute
    // page-space grid alignment.  Their f32 product lands just above 116.
    assert_eq!(raster_pixel_extent(41.76001, pixels_per_point), 116);
    assert_eq!(raster_pixel_extent(41.77, pixels_per_point), 117);
  }

  #[test]
  fn device_stroke_source_consumer_matches_office_width_plateaus() {
    for (width_emu, row_mass) in [
      (0, 383),
      (1270, 383),
      (3810, 637),
      (9525, 2041),
      (19050, 4207),
    ] {
      let mut items = vec![DisplayItem::Path(PathItem {
        bounds: rect(1.2, 0.0, 4.8, 4.8),
        points: vec![
          super::super::Point {
            x: Pt(1.2),
            y: Pt(0.0),
          },
          super::super::Point {
            x: Pt(6.0),
            y: Pt(4.8),
          },
        ],
        stroke: Some(Stroke {
          width: Pt(width_emu as f32 / 12_700.0),
          color: Color {
            a: 255,
            ..Default::default()
          },
          drawingml_device: Some(Box::new(super::super::DrawingMlDeviceStroke {
            width_emu,
            emu_to_points: [0.0, 1.0 / 12_700.0, 1.0 / 12_700.0, 0.0],
            snap: true,
            realized_width_emu: None,
          })),
          ..Default::default()
        }),
        ..Default::default()
      })];
      super::realize_source_device_strokes(&mut items, 600.0).unwrap();
      let image = super::rasterize_vector_items_at_mapping(
        &items,
        PageToRasterMapping {
          width_px: 64,
          height_px: 40,
          scale_x: 600.0 / 72.0,
          scale_y: 600.0 / 72.0,
          translate_x: 0.0,
          translate_y: 0.0,
          text_hinting: None,
        },
        RasterPrimitiveAntialiasing::Direct2dStandard4,
      )
      .unwrap();
      assert_eq!(
        (0..64)
          .map(|x| u32::from(image.get_pixel(x, 20)[3]))
          .sum::<u32>(),
        row_mass,
        "width {width_emu} EMU"
      );
    }
  }

  #[test]
  fn direct2d_four_sample_resolves_each_path_before_compositing() {
    let item = DisplayItem::Rect(RectItem {
      bounds: rect(0.0, 0.0, 0.5, 1.0),
      fill: Fill::Solid(Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
      }),
      stroke: None,
    });
    let mapping = PageToRasterMapping {
      width_px: 1,
      height_px: 1,
      scale_x: 1.0,
      scale_y: 1.0,
      translate_x: 0.0,
      translate_y: 0.0,
      text_hinting: None,
    };
    let single = super::rasterize_vector_items_at_mapping(
      std::slice::from_ref(&item),
      mapping,
      RasterPrimitiveAntialiasing::Direct2dStandard4,
    )
    .unwrap();
    let repeated = super::rasterize_vector_items_at_mapping(
      &[item.clone(), item],
      mapping,
      RasterPrimitiveAntialiasing::Direct2dStandard4,
    )
    .unwrap();
    assert_eq!(single.get_pixel(0, 0)[3], 128);
    // Once-per-scene sample resolve would incorrectly remain 128.
    assert_eq!(repeated.get_pixel(0, 0)[3], 192);
  }

  #[test]
  fn exact_mapping_raster_preserves_axis_scales_origin_and_sample_policy() {
    let item = DisplayItem::Rect(RectItem {
      bounds: rect(2.0, 3.0, 4.0, 5.0),
      fill: Fill::Solid(Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
      }),
      stroke: None,
    });
    for (scale_x, scale_y) in [(2.0, 3.0), (3.0, 2.0)] {
      for antialiasing in [
        RasterPrimitiveAntialiasing::Aliased,
        RasterPrimitiveAntialiasing::PerPrimitive,
        RasterPrimitiveAntialiasing::Direct2dStandard4,
        RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
        RasterPrimitiveAntialiasing::OfficeAntiAlias8x4PixelOffsetHalf,
      ] {
        let mapping = PageToRasterMapping {
          width_px: 32,
          height_px: 32,
          scale_x,
          scale_y,
          translate_x: 1.0,
          translate_y: 2.0,
          text_hinting: None,
        };
        let image = super::rasterize_vector_items_at_mapping(
          std::slice::from_ref(&item),
          mapping,
          antialiasing,
        )
        .unwrap();
        for (x, y, pixel) in image.enumerate_pixels() {
          let left = 1.0 + 2.0 * scale_x;
          let right = 1.0 + 6.0 * scale_x;
          let top = 2.0 + 3.0 * scale_y;
          let bottom = 2.0 + 8.0 * scale_y;
          let expected = if antialiasing == RasterPrimitiveAntialiasing::OfficeAntiAlias8x4 {
            // GDI+ samples around integer device centers: an integer edge
            // bisects a pixel, including the far edge. A corner has 1/4 coverage.
            let axis = |value: f32, near, far| {
              if value == near || value == far {
                1_u32
              } else if value > near && value < far {
                2
              } else {
                0
              }
            };
            ((axis(x as f32, left, right) * axis(y as f32, top, bottom) * 255 + 2) / 4) as u8
          } else if (left..right).contains(&(x as f32)) && (top..bottom).contains(&(y as f32)) {
            255
          } else {
            0
          };
          assert_eq!(pixel[3], expected, "{antialiasing:?}: {x},{y}");
        }
      }
    }
    let valid = PageToRasterMapping {
      width_px: 32,
      height_px: 32,
      scale_x: 2.0,
      scale_y: 3.0,
      translate_x: 1.0,
      translate_y: 2.0,
      text_hinting: None,
    };
    for invalid in [
      PageToRasterMapping {
        width_px: 0,
        ..valid
      },
      PageToRasterMapping {
        height_px: 0,
        ..valid
      },
      PageToRasterMapping {
        scale_x: 0.0,
        ..valid
      },
      PageToRasterMapping {
        scale_y: -1.0,
        ..valid
      },
      PageToRasterMapping {
        scale_x: f32::NAN,
        ..valid
      },
      PageToRasterMapping {
        scale_y: f32::INFINITY,
        ..valid
      },
      PageToRasterMapping {
        translate_x: f32::NAN,
        ..valid
      },
      PageToRasterMapping {
        translate_y: f32::INFINITY,
        ..valid
      },
    ] {
      assert!(
        super::rasterize_vector_items_at_mapping(
          std::slice::from_ref(&item),
          invalid,
          RasterPrimitiveAntialiasing::Aliased,
        )
        .is_none()
      );
    }
  }

  #[test]
  fn aliased_effect_source_uses_pixel_center_and_excludes_the_far_edge() {
    let surface = rect(188.4, 116.16, 292.98, 52.02);
    let item = DisplayItem::Rect(RectItem {
      bounds: rect(193.5, 121.3, 282.95, 41.85),
      fill: Fill::Solid(Color {
        r: 255,
        g: 255,
        b: 255,
        a: 51,
      }),
      stroke: None,
    });
    let effects = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: Vec::new(),
    };

    let raster =
      rasterize_vector_items_for_effects_at_pixels_per_point_with_extent_and_antialiasing(
        &[item],
        surface,
        &effects,
        200.0 / 72.0,
        RasterSourceExtent::InclusiveFarEdge,
        RasterPrimitiveAntialiasing::Aliased,
      )
      .unwrap();

    assert_eq!((raster.image.width(), raster.image.height()), (814, 145));
    assert_eq!(
      [
        raster.image.get_pixel(13, 72)[3],
        raster.image.get_pixel(14, 72)[3],
        raster.image.get_pixel(799, 72)[3],
        raster.image.get_pixel(800, 72)[3],
      ],
      [0, 51, 51, 0]
    );
  }

  #[test]
  fn local_effect_source_is_independent_of_page_translation() {
    let pixels_per_point = 200.0 / 72.0;
    let effects = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: vec![ImageEffect::SourceReference(
        ImageEffectSourceReference::Fill,
      )],
    };
    let raster = |dx: f32, dy: f32| {
      let source = rect(10.13 + dx, 20.17 + dy, 4.2, 3.3);
      let display = rect(10.01 + dx, 20.05 + dy, 4.44, 3.54);
      let item = DisplayItem::Rect(RectItem {
        bounds: source,
        fill: Fill::Solid(Color {
          r: 240,
          g: 80,
          b: 20,
          a: 255,
        }),
        stroke: None,
      });
      let raster =
        rasterize_vector_items_for_effects_as_local_source_at_pixels_per_point_with_antialiasing(
          &[item],
          source,
          display,
          &effects,
          pixels_per_point,
          RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
        )
        .unwrap();
      assert_eq!(raster.fill_image.as_ref(), Some(&raster.image));
      assert!(raster.line_image.is_none());
      raster.image
    };

    let original = raster(0.0, 0.0);
    assert_eq!(original.get_pixel(0, 0)[3], 64);
    for (dx, dy) in [(0.12, 0.24), (-0.12, -0.24), (64.0, 32.0), (-10.13, -20.17)] {
      assert_eq!(original, raster(dx, dy), "translation {dx},{dy}");
    }
  }

  #[test]
  fn local_effect_source_padding_leaves_odd_terminal_pixel_on_far_edge() {
    let source = RgbaImage::from_pixel(2, 2, Rgba([10, 20, 30, 40]));
    let raster = super::DrawingRaster {
      image: source.clone(),
      fill_image: Some(source),
      line_image: None,
      fill_line_image: None,
      children_image: None,
      pixels_per_point: 1.0,
    };

    let padded = place_drawing_raster_on_transparent_surface(raster, 5, 4, 1, 1).unwrap();

    assert_eq!(padded.image.get_pixel(0, 1), &Rgba([0, 0, 0, 0]));
    assert_eq!(padded.image.get_pixel(1, 1), &Rgba([10, 20, 30, 40]));
    assert_eq!(padded.image.get_pixel(2, 2), &Rgba([10, 20, 30, 40]));
    assert_eq!(padded.image.get_pixel(3, 2), &Rgba([0, 0, 0, 0]));
    assert_eq!(padded.fill_image.as_ref().unwrap(), &padded.image);
  }

  #[test]
  fn word_shadow_minimum_pen_uses_output_density_without_changing_foreground() {
    for dpi in [96.0, 48.0, 24.0] {
      let minimum = 72.0 / dpi;
      for width in [0.0, 0.25, 0.75, 1.5, 3.0, 5.0] {
        let original = DisplayItem::Rect(RectItem {
          bounds: rect(2.0, 2.0, 8.0, 6.0),
          fill: Fill::None,
          stroke: Some(Stroke {
            width: Pt(width),
            color: Color {
              a: 255,
              ..Color::default()
            },
            ..Stroke::default()
          }),
        });
        let mut source = vec![original.clone()];
        super::realize_effect_minimum_strokes(&mut source, dpi / 72.0);
        let DisplayItem::Rect(actual) = &source[0] else {
          unreachable!()
        };
        assert_eq!(actual.stroke.as_ref().unwrap().width.0, width.max(minimum));
        let DisplayItem::Rect(original) = original else {
          unreachable!()
        };
        assert_eq!(original.stroke.unwrap().width.0, width);
      }
    }
    let mut no_line = [DisplayItem::Rect(RectItem {
      bounds: rect(2.0, 2.0, 8.0, 6.0),
      fill: Fill::None,
      stroke: None,
    })];
    super::realize_effect_minimum_strokes(&mut no_line, 48.0 / 72.0);
    let DisplayItem::Rect(actual) = &no_line[0] else {
      unreachable!()
    };
    assert!(actual.stroke.is_none());
    let width = 1.492_683;
    let mut realized = [DisplayItem::Rect(RectItem {
      bounds: rect(2.0, 2.0, 8.0, 6.0),
      fill: Fill::None,
      stroke: Some(Stroke {
        width: Pt(width),
        drawingml_device: Some(Box::new(super::super::DrawingMlDeviceStroke {
          width_emu: 12_700,
          emu_to_points: [1.0 / 12_700.0, 0.0, 0.0, 1.0 / 12_700.0],
          snap: true,
          realized_width_emu: Some(f64::from(width) * 12_700.0),
        })),
        ..Stroke::default()
      }),
    })];
    super::realize_effect_minimum_strokes(&mut realized, 48.0 / 72.0);
    let DisplayItem::Rect(actual) = &realized[0] else {
      unreachable!()
    };
    assert_eq!(actual.stroke.as_ref().unwrap().width.0, width);
  }

  #[test]
  fn word_shadow_source_keeps_zero_pen_distinct_from_no_pen() {
    let effects = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: Vec::new(),
    };
    let surface = rect(0.0, 0.0, 18.0, 16.0);
    let content = rect(4.0, 4.0, 8.0, 6.0);
    let raster = |profile, width: Option<f32>, target_pixels_per_point| {
      let item = DisplayItem::Rect(RectItem {
        bounds: content,
        fill: Fill::None,
        stroke: width.map(|width| Stroke {
          width: Pt(width),
          color: Color {
            a: 255,
            ..Color::default()
          },
          ..Stroke::default()
        }),
      });
      rasterize_word_shape_effect_source_via_base_surface(
        &[item],
        &effects,
        super::WordShapeEffectSurface {
          profile,
          base_bounds: surface,
          content_bounds: content,
          base_pixels_per_point: 96.0 / 72.0,
          target_width_px: super::inclusive_far_edge_raster_pixel_extent(
            surface.size.width.0,
            target_pixels_per_point,
          ),
          target_height_px: super::inclusive_far_edge_raster_pixel_extent(
            surface.size.height.0,
            target_pixels_per_point,
          ),
          target_pixels_per_point,
        },
      )
      .unwrap()
      .image
    };
    for dpi in [96.0, 48.0, 24.0] {
      let scale = dpi / 72.0;
      let zero = raster(WordShapeEffectSourceProfile::OuterShadow, Some(0.0), scale);
      let hairline = raster(
        WordShapeEffectSourceProfile::OuterShadow,
        Some(72.0 / dpi),
        scale,
      );
      let absent = raster(WordShapeEffectSourceProfile::OuterShadow, None, scale);
      assert_eq!(zero, hairline);
      assert!(zero.pixels().any(|pixel| pixel[3] != 0));
      assert!(absent.pixels().all(|pixel| pixel[3] == 0));
      assert!(
        raster(WordShapeEffectSourceProfile::Glow, Some(0.0), scale)
          .pixels()
          .all(|pixel| pixel[3] == 0)
      );
    }
  }

  #[test]
  fn powerpoint_blurred_vector_source_keeps_pen_presence_and_device_minimum() {
    let surface = rect(0.0, 0.0, 8.25, 8.25);
    let sample = |width: Option<f32>| {
      DisplayItem::Rect(RectItem {
        bounds: rect(2.25, 2.25, 3.0, 3.0),
        fill: Fill::Solid(Color {
          r: 0,
          g: 0,
          b: 0,
          a: 255,
        }),
        stroke: width.map(|width| Stroke {
          width: Pt(width),
          color: Color {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
          },
          ..Default::default()
        }),
      })
    };
    let render = |item: &DisplayItem<'static>, bounds, offset, density| {
      super::rasterize_powerpoint_blurred_vector_source(
        std::slice::from_ref(item),
        bounds,
        offset,
        density,
        super::PowerPointShadowSnap::Pen,
      )
    };
    let zero = sample(Some(0.0));
    let thin = sample(Some(0.25));
    let zero_image = render(&zero, surface, (0.0, 0.0), 1.0).unwrap().0.image;
    let thin_image = render(&thin, surface, (0.0, 0.0), 1.0).unwrap().0.image;
    assert_eq!(zero_image, thin_image);
    assert_ne!(
      thin_image,
      render(&sample(None), surface, (0.0, 0.0), 1.0)
        .unwrap()
        .0
        .image
    );
    assert_ne!(
      thin_image,
      render(&sample(Some(2.0)), surface, (0.0, 0.0), 1.0)
        .unwrap()
        .0
        .image
    );
    assert_eq!(
      thin_image,
      render(&thin, rect(1.0, 2.0, 8.25, 8.25), (1.0, 2.0), 1.0)
        .unwrap()
        .0
        .image
    );
    let DisplayItem::Rect(original) = thin else {
      unreachable!()
    };
    assert_eq!(original.stroke.unwrap().width, Pt(0.25));
    for invalid in [0.0, -1.0, f32::NAN, f32::INFINITY] {
      assert!(render(&zero, surface, (0.0, 0.0), invalid).is_none());
    }
    assert!(render(&zero, surface, (f32::NAN, 0.0), 1.0).is_none());
    assert!(render(&zero, rect(0.0, 0.0, 100_000.0, 100_000.0), (0.0, 0.0), 1.0).is_none());
  }

  #[test]
  fn exact_aliased_fill_does_not_move_a_sloping_edge_onto_a_pixel_center() {
    let mut builder = SkPathBuilder::new();
    builder.move_to(0.0, 0.0);
    builder.line_to(2.99, 0.999);
    builder.line_to(0.0, 2.0);
    builder.close();
    let path = builder.finish().unwrap();
    let pixmap = SkPixmap::new(3, 2).unwrap();
    let mask = super::exact_aliased_sample_mask(&pixmap, &path, SkFillRule::EvenOdd, 0.5).unwrap();
    // At y=0.5 the right edge is x=2.99*0.5/0.999 < 1.5.
    // Truncating its endpoints to 1/64 pixel reverses that classification.
    assert_eq!(mask.as_raw(), &[255, 0, 0, 255, 0, 0]);
  }

  #[test]
  fn exact_aliased_fill_keeps_a_tip_missing_from_the_scanner_neighborhood() {
    let mut builder = SkPathBuilder::new();
    builder.move_to(0.0, 3.7);
    builder.line_to(8.9, 0.34);
    builder.line_to(0.0, 4.0);
    builder.close();
    let path = builder.finish().unwrap();
    let pixmap = SkPixmap::new(10, 4).unwrap();
    let mask = super::exact_aliased_sample_mask(&pixmap, &path, SkFillRule::EvenOdd, 0.5).unwrap();
    // At y=0.5 the two edges cross near x=8.476 and x=8.511, so the
    // isolated sample at (8.5, 0.5) lies inside the continuous triangle.
    assert_eq!(mask.as_raw()[8], 255);
  }

  #[test]
  fn word_glow_prescale_realizes_aliased_coverage_on_the_reduced_surface() {
    let surface = rect(0.0, 0.0, 18.25, 16.25);
    let content = rect(3.2, 3.3, 10.4, 8.6);
    let item = DisplayItem::Path(PathItem {
      bounds: content,
      points: Vec::new(),
      commands: vec![
        PathCommand::MoveTo(super::super::Point {
          x: Pt(8.4),
          y: Pt(3.3),
        }),
        PathCommand::LineTo(super::super::Point {
          x: Pt(13.6),
          y: Pt(11.9),
        }),
        PathCommand::LineTo(super::super::Point {
          x: Pt(3.2),
          y: Pt(11.9),
        }),
        PathCommand::Close,
      ],
      closed: true,
      fill: Fill::Solid(Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
      }),
      stroke: None,
    });
    let effects = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: Vec::new(),
    };
    for divisor in [2.0, 3.0, 5.0] {
      let target_pixels_per_point = (96.0 / 72.0) / divisor;
      let raster = |profile| {
        rasterize_word_shape_effect_source_via_base_surface(
          std::slice::from_ref(&item),
          &effects,
          super::WordShapeEffectSurface {
            profile,
            base_bounds: surface,
            content_bounds: content,
            base_pixels_per_point: 96.0 / 72.0,
            target_width_px: super::inclusive_far_edge_raster_pixel_extent(
              surface.size.width.0,
              target_pixels_per_point,
            ),
            target_height_px: super::inclusive_far_edge_raster_pixel_extent(
              surface.size.height.0,
              target_pixels_per_point,
            ),
            target_pixels_per_point,
          },
        )
        .unwrap()
        .image
      };
      let glow = raster(WordShapeEffectSourceProfile::Glow);
      let shadow = raster(WordShapeEffectSourceProfile::OuterShadow);
      assert!(glow.pixels().all(|pixel| matches!(pixel[3], 0 | 255)));
      assert!(glow.pixels().any(|pixel| pixel[3] == 255));
      assert!(shadow.pixels().any(|pixel| (1..=254).contains(&pixel[3])));
      assert_ne!(glow, shadow);
    }
  }

  #[test]
  fn word_shape_glow_and_shadow_keep_independent_primitive_coverage() {
    let surface = rect(0.0, 0.0, 4.0, 3.0);
    let content = rect(0.2, 0.2, 2.5, 1.5);
    let item = DisplayItem::Rect(RectItem {
      bounds: content,
      fill: Fill::Solid(Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
      }),
      stroke: None,
    });
    let effects = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: Vec::new(),
    };
    let pixels_per_point = 4.0;
    let width =
      super::inclusive_far_edge_raster_pixel_extent(surface.size.width.0, pixels_per_point);
    let height =
      super::inclusive_far_edge_raster_pixel_extent(surface.size.height.0, pixels_per_point);
    let raster = |profile| {
      rasterize_word_shape_effect_source_via_base_surface(
        std::slice::from_ref(&item),
        &effects,
        super::WordShapeEffectSurface {
          profile,
          base_bounds: surface,
          content_bounds: content,
          base_pixels_per_point: pixels_per_point,
          target_width_px: width,
          target_height_px: height,
          target_pixels_per_point: pixels_per_point,
        },
      )
      .unwrap()
      .image
    };
    let glow = raster(WordShapeEffectSourceProfile::Glow);
    let shadow = raster(WordShapeEffectSourceProfile::OuterShadow);

    assert!(glow.pixels().all(|pixel| matches!(pixel[3], 0 | 255)));
    assert!(shadow.pixels().any(|pixel| (1..=254).contains(&pixel[3])));
    assert_ne!(glow, shadow);
  }

  #[test]
  fn inclusive_far_edge_linear_resize_uses_half_terminal_sample() {
    let source = RgbaImage::from_fn(5, 1, |x, _| {
      let alpha = [0, 64, 128, 192, 255][x as usize];
      Rgba([255, 255, 255, alpha])
    });

    let resized = resize_inclusive_far_edge_premultiplied_linear(&source, 2, 1);

    assert_eq!(resized.get_pixel(0, 0)[3], 40);
    assert_eq!(resized.get_pixel(1, 0)[3], 184);
  }

  #[test]
  fn dpi_compensated_effect_source_preserves_physical_pixel_center_mapping() {
    let bounds = rect(0.0, 0.0, 2.0, 1.0);
    let item = DisplayItem::Rect(RectItem {
      bounds: rect(0.25, 0.0, 1.0, 1.0),
      fill: Fill::Solid(Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
      }),
      stroke: None,
    });
    let effects = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: Vec::new(),
    };

    let source =
      rasterize_vector_items_for_effects_at_pixels_per_point_with_extent_and_antialiasing(
        std::slice::from_ref(&item),
        bounds,
        &effects,
        2.0,
        RasterSourceExtent::Outward,
        RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
      )
      .unwrap();
    let expected = crate::common::drawingml_image_effects::dpi_compensate_linear_hard(
      &source.image,
      2.0,
      1.0,
      2,
      1,
    )
    .unwrap();
    let resolved = rasterize_vector_items_for_effects_via_dpi_compensated_source_surface(
      &[item],
      bounds,
      &effects,
      2.0,
      1.0,
      RasterSourceExtent::Outward,
      RasterPrimitiveAntialiasing::OfficeAntiAlias8x4,
    )
    .unwrap();

    assert_eq!(resolved.image, expected);
    assert_eq!(resolved.image.dimensions(), (2, 1));
    assert!((resolved.pixels_per_point - 1.0).abs() < f32::EPSILON);
  }

  #[test]
  fn horizontal_box_resolve_averages_in_premultiplied_color_space() {
    let source = RgbaImage::from_raw(
      4,
      1,
      vec![255, 0, 0, 255, 0, 255, 0, 0, 255, 0, 0, 64, 0, 0, 255, 192],
    )
    .unwrap();

    let resolved = resolve_box_filtered_rgba(&source, 2, 1, 2, 1);

    assert_eq!(resolved.get_pixel(0, 0), &Rgba([255, 0, 0, 128]));
    assert_eq!(resolved.get_pixel(1, 0), &Rgba([64, 0, 191, 128]));
  }

  #[test]
  fn office_8x4_samples_include_near_grid_edges_and_exclude_far_edges() {
    let mut builder = SkPathBuilder::new();
    builder.move_to(-4.0, -2.0);
    builder.line_to(4.0, -2.0);
    builder.line_to(4.0, 2.0);
    builder.line_to(-4.0, 2.0);
    builder.close();
    let path = builder.finish().unwrap();
    let pixmap = SkPixmap::new(10, 6).unwrap();

    let mask =
      office_8x4_sample_mask(&pixmap, &path, SkFillRule::EvenOdd, SkTransform::identity()).unwrap();

    assert_eq!(mask.as_raw()[0], 255);
    assert_eq!(mask.as_raw()[3 * 10 + 7], 255);
    assert_eq!(mask.as_raw()[8], 0);
    assert_eq!(mask.as_raw()[4 * 10], 0);
  }

  #[test]
  fn screen_static_3d_mapping_matches_office_foreground_edge_coverage() {
    let content = rect(0.0, 0.0, 34.5, 18.75);
    let width_px = 46.0;
    let height_px = 24.84375;
    let mapping = PageToRasterMapping {
      width_px: 55,
      height_px: 34,
      scale_x: width_px / content.size.width.0,
      scale_y: height_px / content.size.height.0,
      translate_x: 5.0,
      translate_y: 2.5625,
      text_hinting: None,
    };
    let items = [DisplayItem::Rect(RectItem {
      bounds: content,
      fill: Fill::Solid(Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
      }),
      stroke: None,
    })];
    let effects = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: Vec::new(),
    };

    let raster =
      rasterize_vector_items_for_effects_with_mapping(&items, &effects, 96.0 / 72.0, mapping)
        .unwrap();

    assert_eq!(
      [
        raster.image.get_pixel(4, 15)[3],
        raster.image.get_pixel(5, 15)[3],
        raster.image.get_pixel(50, 15)[3],
        raster.image.get_pixel(51, 15)[3],
        raster.image.get_pixel(27, 2)[3],
        raster.image.get_pixel(27, 3)[3],
        raster.image.get_pixel(27, 26)[3],
        raster.image.get_pixel(27, 27)[3],
      ],
      // Office's final bottom-edge byte is 105; 104 is the nearest value on
      // the bounded 32-sample coverage grid used here.
      [0, 255, 255, 0, 112, 255, 255, 104]
    );
  }

  #[test]
  fn picture_material_hairline_uses_device_coverage_on_both_axes() {
    let bounds = rect(20.0, 10.0, 317.05, 238.337_86);
    let mut outline = PathItem {
      bounds,
      commands: super::static_3d_picture_frame(bounds, 0.0),
      closed: true,
      stroke: Some(Stroke {
        width: Pt(0.5),
        color: Color {
          r: 0,
          g: 0,
          b: 0,
          a: 255,
        },
        ..Default::default()
      }),
      ..Default::default()
    };
    let (path, _) = super::picture_material_hairline(&outline, 512, 256).unwrap();
    // Straight portions of the native roundRect have the same pen samples.
    let coverage = |x: u32, y: u32| {
      let grid = super::Surface::new(8, 4).unwrap();
      let band = super::SkTransform::from_row(
        8.0,
        0.0,
        0.0,
        4.0,
        -(x as f32 * 8.0 + 4.0),
        -(y as f32 * 4.0 + 2.0),
      );
      let mask =
        super::office_8x4_sample_mask(&grid, &path, super::FillRule::Winding, band).unwrap();
      (mask.as_raw().iter().map(|&v| u32::from(v)).sum::<u32>() + 16) / 32
    };
    assert_eq!(
      [
        coverage(256, 0),
        coverage(256, 255),
        coverage(0, 128),
        coverage(511, 128)
      ],
      [255, 191, 255, 223]
    );
    outline.stroke.as_mut().unwrap().width = Pt(1.0);
    assert!(super::picture_material_hairline(&outline, 512, 256).is_none());
  }

  #[test]
  fn static_3d_picture_frame_retains_rectangular_surface_and_rotation() {
    for (angle, expected) in [(0.0, (10.0, 20.0)), (90.0, (25.0, 15.0))] {
      let path = super::static_3d_picture_frame(rect(10.0, 20.0, 20.0, 10.0), angle);
      assert_eq!(path.len(), 5);
      assert_eq!(path[4], PathCommand::Close);
      let PathCommand::MoveTo(first) = path[0] else {
        panic!("closed frame starts with MoveTo")
      };
      assert!((first.x.0 - expected.0).abs() < 0.0001);
      assert!((first.y.0 - expected.1).abs() < 0.0001);
    }
  }

  #[test]
  fn anisotropic_mapping_uses_both_axes_when_sampling_images() {
    let source = RgbaImage::from_pixel(1, 1, Rgba([240, 80, 20, 255]));
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 1, 1, ColorType::Rgba8.into())
      .unwrap();
    let item = DisplayItem::Image(ImageItem {
      bounds: rect(0.0, 0.0, 10.0, 10.0),
      crop: Some(ImageCrop::default()),
      clip_path: Vec::new(),
      rotation_degrees: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      content_type: Cow::Borrowed("image/png"),
      bytes: Bytes::from(png),
      blip_compression_state: crate::common::BlipCompressionState::Unspecified,
      metafile_monochrome_dib_palette_override: None,
      metafile_background_color: None,
      metafile_external_header: None,
      metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
      relationship_id: None,
      alt_text: None,
      hyperlink_url: None,
      semantic_metafile_text: false,
      metafile_semantic_text_includes_raster_backdrop: false,
      signature_line: None,
      metafile_native_size: false,
      floating: false,
      behind_text: false,
    });
    let effects = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: Vec::new(),
    };
    let raster = rasterize_vector_items_for_effects_with_mapping(
      &[item],
      &effects,
      1.0,
      PageToRasterMapping {
        width_px: 20,
        height_px: 30,
        scale_x: 2.0,
        scale_y: 3.0,
        translate_x: 0.0,
        translate_y: 0.0,
        text_hinting: None,
      },
    )
    .unwrap();

    assert_eq!((raster.image.width(), raster.image.height()), (20, 30));
    assert!(raster.image.pixels().all(|pixel| pixel[3] == 255));
  }

  #[test]
  fn text_effect_sources_preserve_resolved_baselines_and_escapement() {
    let effects = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: vec![
        ImageEffect::SourceReference(ImageEffectSourceReference::Fill),
        ImageEffect::SourceReference(ImageEffectSourceReference::Line),
      ],
    };
    let mapping = PageToRasterMapping {
      width_px: 160,
      height_px: 80,
      scale_x: 2.0,
      scale_y: 2.0,
      translate_x: 0.0,
      translate_y: 0.0,
      text_hinting: None,
    };
    for windows_metrics in [false, true] {
      for shift in [-2.0, 0.0, 2.0] {
        let top = TextRun {
          text: Cow::Borrowed("Hg 12"),
          origin: Point {
            x: Pt(8.0),
            y: Pt(8.0),
          },
          origin_is_baseline: false,
          line_height: Pt(18.0),
          wordprocessing_line_metrics: None,
          line_metrics_participant: true,
          paint_clip: None,
          page_culling_bounds: None,
          style: TextStyle {
            font_family: Some("Liberation Serif".into()),
            font_size: Pt(12.0),
            baseline_shift: Pt(shift),
            use_windows_font_metrics: windows_metrics,
            outline_width: Pt(0.5),
            outline_color: Some(Color {
              r: 20,
              g: 80,
              b: 220,
              a: 180,
            }),
            ..TextStyle::default()
          },
          color: Color {
            r: 220,
            g: 80,
            b: 20,
            a: 180,
          },
          font_id: None,
          rotation_center: None,
          hyperlink_url: None,
          dynamic_field: None,
          form_widget_id: None,
          paragraph_bidi: false,
          word_spacing_pt: 0.0,
          preserve_text_portion: false,
          pdf_text_segmentation: Default::default(),
          decoration_span_start_x: None,
          source: None,
        };
        let mut metrics = crate::text_metrics::TextMetrics::new();
        let offset = if windows_metrics {
          metrics.baseline_offset_in_line_with_windows_metrics_for_text(
            &top.text,
            &top.style,
            top.line_height.0,
          )
        } else {
          metrics.baseline_offset_in_line_for_text(&top.text, &top.style, top.line_height.0)
        };
        let mut baseline = top.clone();
        baseline.origin.y = Pt(top.origin.y.0 + offset + shift);
        baseline.origin_is_baseline = true;
        let render = |text| {
          rasterize_vector_items_for_effects_with_mapping(
            &[DisplayItem::Text(Box::new(text))],
            &effects,
            2.0,
            mapping,
          )
          .unwrap()
        };
        let top = render(top);
        let baseline = render(baseline);
        assert!(top.image.pixels().any(|pixel| pixel[3] > 0));
        assert_eq!(top.image, baseline.image);
        for (top, baseline) in [
          (top.fill_image, baseline.fill_image),
          (top.line_image, baseline.line_image),
        ] {
          let top = top.expect("effect source must be present");
          assert!(top.pixels().any(|pixel| pixel[3] > 0));
          assert_eq!(top, baseline.unwrap());
        }
      }
    }
  }

  #[test]
  fn text_effect_sources_preserve_explicit_character_cells_before_rotation() {
    let mut metrics = crate::text_metrics::TextMetrics::new();
    for (source, advances, rotation) in [
      (
        "textbox",
        vec![3.72, 5.52, 4.8, 3.72, 5.64, 5.88, 4.68],
        32.8283,
      ),
      ("té", vec![3.72, 5.52], 32.8283),
      ("t t", vec![3.72, 2.52, 3.72], 32.8283),
      // Axis-aligned Native GFX input has these same glyph origins. This
      // ordinary text source is consumed by reflection before PDF emission;
      // neither rotation nor PDF outline mode should be needed to use cells.
      (
        "[Grab your reader’s",
        [
          28, 58, 32, 44, 48, 21, 42, 49, 48, 31, 21, 32, 46, 44, 48, 46, 31, 23, 35,
        ]
        .map(|advance| (f64::from(advance) * 72.0 / 600.0) as f32)
        .to_vec(),
        0.0,
      ),
    ] {
      let text = TextRun {
        text: Cow::Borrowed(source),
        origin: Point {
          x: Pt(99.8),
          y: Pt(173.04),
        },
        origin_is_baseline: true,
        line_height: Pt(13.427734),
        wordprocessing_line_metrics: None,
        line_metrics_participant: true,
        paint_clip: None,
        page_culling_bounds: None,
        style: TextStyle {
          font_family: Some("Calibri".into()),
          font_size: Pt(11.04),
          use_windows_font_metrics: true,
          wordprocessingml_font_slots: true,
          kerning_minimum_size: Some(Pt(f32::INFINITY)),
          ligatures: Some(crate::common::OpenTypeLigatures::default()),
          rotation_degrees: rotation,
          pdf_glyph_outlines: rotation != 0.0,
          semantic_character_advances_pt: Some(advances.clone().into()),
          ..TextStyle::default()
        },
        color: Color {
          r: 0,
          g: 0,
          b: 0,
          a: 255,
        },
        font_id: None,
        rotation_center: (rotation != 0.0).then_some(Point {
          x: Pt(143.125),
          y: Pt(148.04076),
        }),
        hyperlink_url: None,
        dynamic_field: None,
        form_widget_id: None,
        paragraph_bidi: false,
        // Explicit cells already include spacing; it must not be added again.
        word_spacing_pt: 2.0,
        preserve_text_portion: false,
        pdf_text_segmentation: Default::default(),
        decoration_span_start_x: None,
        source: None,
      };
      let actual = super::text_outline(&text, None, &mut metrics).unwrap();
      assert!((actual.width_pt - advances.iter().sum::<f32>()).abs() < 0.0001);
      let mut expected = Vec::new();
      let mut x = text.origin.x.0;
      for (ch, advance) in source.chars().zip(&advances) {
        let mut single = text.clone();
        single.text = Cow::Owned(ch.to_string());
        single.origin.x = Pt(x);
        single.style.semantic_character_advances_pt = None;
        single.word_spacing_pt = 0.0;
        expected.extend(
          super::text_outline(&single, None, &mut metrics)
            .unwrap()
            .commands,
        );
        x += advance;
      }
      assert_eq!(actual.commands.len(), expected.len());
      let points = |command: &PathCommand| match *command {
        PathCommand::MoveTo(point) | PathCommand::LineTo(point) => vec![point],
        PathCommand::CubicTo {
          control1,
          control2,
          end,
        } => vec![control1, control2, end],
        PathCommand::Close => Vec::new(),
      };
      for (actual, expected) in actual.commands.iter().zip(&expected) {
        assert_eq!(
          std::mem::discriminant(actual),
          std::mem::discriminant(expected)
        );
        for (actual, expected) in points(actual).into_iter().zip(points(expected)) {
          assert!((actual.x.0 - expected.x.0).abs() < 0.0001);
          assert!((actual.y.0 - expected.y.0).abs() < 0.0001);
        }
      }
      // The existing WordArt consumer shares the same cells, while ordinary
      // shapes and invalid-length metadata retain their unpositioned route.
      let warped = super::shape_text_for_warp(source, &text.style, &mut metrics).unwrap();
      assert!((warped.width_pt - actual.width_pt).abs() < 0.0001);
      let mut ordinary = text.clone();
      ordinary.style.semantic_character_advances_pt = None;
      let natural = super::text_outline(&ordinary, None, &mut metrics).unwrap();
      ordinary.style.semantic_character_advances_pt = Some(vec![20.0].into());
      let mismatched = super::text_outline(&ordinary, None, &mut metrics).unwrap();
      assert_eq!(natural.commands, mismatched.commands);
      assert_eq!(natural.width_pt, mismatched.width_pt);
    }
  }

  #[test]
  fn text_source_layers_keep_fill_and_outline_independent() {
    let fill_color = Color {
      r: 220,
      g: 80,
      b: 20,
      a: 255,
    };
    let outline_color = Color {
      r: 20,
      g: 80,
      b: 220,
      a: 180,
    };
    let style = TextStyle {
      font_family: Some("Liberation Serif".into()),
      font_size: Pt(12.0),
      outline_color: Some(outline_color),
      outline_width: Pt(2.0),
      pdf_glyph_outline_options: Some(Arc::new(PdfGlyphOutlineOptions {
        fill: Some(Fill::Solid(fill_color)),
        outline_fill: Some(Fill::Solid(outline_color)),
        outline_stroke: Some(Stroke {
          width: Pt(2.0),
          color: outline_color,
          ..Stroke::default()
        }),
        ..PdfGlyphOutlineOptions::default()
      })),
      ..TextStyle::default()
    };
    let item = DisplayItem::Text(Box::new(TextRun {
      text: Cow::Borrowed("Example"),
      origin: Point {
        x: Pt(0.0),
        y: Pt(0.0),
      },
      line_height: Pt(12.0),
      wordprocessing_line_metrics: None,
      origin_is_baseline: false,
      line_metrics_participant: true,
      paint_clip: None,
      page_culling_bounds: None,
      style,
      font_id: None,
      color: fill_color,
      rotation_center: None,
      hyperlink_url: None,
      dynamic_field: None,
      form_widget_id: None,
      paragraph_bidi: false,
      word_spacing_pt: 0.0,
      preserve_text_portion: false,
      pdf_text_segmentation: Default::default(),
      decoration_span_start_x: None,
      source: None,
    }));

    let mut fill_layer = Vec::new();
    collect_source_layer_item(&item, SourceLayer::Fill, &mut fill_layer);
    let DisplayItem::Text(fill_text) = &fill_layer[0] else {
      panic!("text fill source must remain a text item");
    };
    assert_eq!(fill_text.style.outline_color, None);
    assert_eq!(fill_text.style.outline_width, Pt(0.0));
    let fill_options = fill_text.style.pdf_glyph_outline_options.as_ref().unwrap();
    assert_eq!(fill_options.fill, Some(Fill::Solid(fill_color)));
    assert_eq!(fill_options.outline_fill, None);
    assert_eq!(fill_options.outline_stroke, None);

    let DisplayItem::Text(authored) = &item else {
      unreachable!()
    };
    for width in [0.0, -1.0, f32::NAN, f32::INFINITY] {
      assert!(
        super::static_3d_text_reflection_contour_item(authored, Pt(width), outline_color).is_none()
      );
    }
    for width in [0.5, 1.0, 2.0] {
      for alpha in [0, 64, 255] {
        let color = Color {
          a: alpha,
          ..outline_color
        };
        let contour = super::static_3d_text_reflection_contour_item(authored, Pt(width), color);
        if alpha == 0 {
          assert!(contour.is_none());
          continue;
        }
        let contour = contour.unwrap();
        assert_eq!(contour.origin, authored.origin);
        assert_eq!(contour.text, authored.text);
        let options = contour.style.pdf_glyph_outline_options.as_ref().unwrap();
        assert_eq!(options.fill, Some(Fill::None));
        assert_eq!(options.outline_fill, Some(Fill::Solid(color)));
        let stroke = options.outline_stroke.as_ref().unwrap();
        assert_eq!(stroke.width, Pt(width));
        assert_eq!(stroke.color, color);
        assert_eq!(
          stroke.alignment,
          Some(super::super::StrokeAlignment::Center)
        );
        assert_eq!(stroke.join, Some(super::super::StrokeJoin::Round));
      }
    }
    for width in [0.0, 0.5, 1.0, 2.0] {
      let caster = super::opaque_static_3d_text_effect_item(authored, Pt(width), 255).unwrap();
      assert_eq!(caster.style.outline_width, Pt(width));
      assert_eq!(caster.origin, authored.origin);
      assert_eq!(caster.text, authored.text);
      let options = caster.style.pdf_glyph_outline_options.as_ref().unwrap();
      assert_eq!(options.fill, Some(Fill::Solid(fill_color)));
      if width == 0.0 {
        assert!(options.outline_stroke.is_none());
      } else {
        let stroke = options.outline_stroke.as_ref().unwrap();
        assert_eq!(stroke.color.a, 255);
        assert_eq!(stroke.join, Some(super::super::StrokeJoin::Round));
        assert_eq!(stroke.width, Pt(width));
      }
    }
    let mut translucent = authored.clone();
    for fill in [Fill::None, Fill::Solid(outline_color)] {
      let options = Arc::make_mut(
        translucent
          .style
          .pdf_glyph_outline_options
          .as_mut()
          .unwrap(),
      );
      options.fill = Some(fill);
      // Non-opaque ownership is not inferred from the opaque caster rule.
      assert!(super::opaque_static_3d_text_effect_item(&translucent, Pt(1.0), 255).is_none());
    }
    assert!(super::opaque_static_3d_text_effect_item(authored, Pt(f32::NAN), 255).is_none());
    // Independent construction must not modify the original character paint.
    assert_eq!(authored.style.outline_width, Pt(2.0));
    assert_eq!(authored.style.outline_color, Some(outline_color));

    // The reflected raw-glyph interior must never acquire contour colour,
    // including through a translucent character outline. Check the partition
    // on aliased samples so coverage interpolation cannot hide an overlap.
    let reflection_bounds = rect(-3.0, -3.0, 84.0, 24.0);
    for (scale_x, scale_y) in [(4.0, 4.0), (2.0, 5.0), (5.0, 2.0)] {
      let mapping = PageToRasterMapping {
        width_px: (84.0 * scale_x) as u32,
        height_px: (24.0 * scale_y) as u32,
        scale_x,
        scale_y,
        translate_x: -reflection_bounds.origin.x.0 * scale_x,
        translate_y: -reflection_bounds.origin.y.0 * scale_y,
        text_hinting: None,
      };
      // Use the source's same clipping bands for this ownership oracle.
      // A whole-canvas scan is not a pixel-exact oracle for a clipped scan:
      // the scanner can split curves differently at the band boundary.
      // This checks material/contour ownership, not band-size invariance.
      let mut glyph = RgbaImage::new(mapping.width_px, mapping.height_px);
      for top in (0..mapping.height_px).step_by(64) {
        let band = super::rasterize_vector_items_at_mapping(
          &[DisplayItem::Text(Box::new(super::text_fill_material_item(
            authored,
          )))],
          PageToRasterMapping {
            height_px: (mapping.height_px - top).min(64),
            translate_y: mapping.translate_y - top as f32,
            ..mapping
          },
          RasterPrimitiveAntialiasing::Aliased,
        )
        .unwrap();
        image::imageops::replace(&mut glyph, &band, 0, i64::from(top));
      }
      for width in [0.0, 0.5, 1.0, 2.0] {
        let make = |value| {
          super::rasterize_static_3d_text_reflection_source_with_mapping(
            authored,
            mapping,
            Pt(width),
            Color {
              r: value,
              g: value,
              b: value,
              a: 255,
            },
            super::RasterPrimitiveAntialiasing::Aliased,
          )
          .unwrap()
        };
        let black = make(0);
        let white = make(255);
        let mut exterior_response = 0;
        for (index, ((b, w), g)) in black
          .pixels()
          .zip(white.pixels())
          .zip(glyph.pixels())
          .enumerate()
        {
          assert_eq!(b.0[3], w.0[3]);
          if g.0[3] != 0 {
            assert_eq!(
              b,
              w,
              "contour must not recolor the raw glyph interior: scale={scale_x},{scale_y}, width={width}, pixel={},{}",
              index as u32 % glyph.width(),
              index as u32 / glyph.width()
            );
          } else if width == 0.0 {
            assert_eq!(
              b.0[3], 0,
              "character material cannot grow outside its solid"
            );
          } else if b != w {
            exterior_response += 1;
          }
        }
        if width == 0.0 {
          assert_eq!(black, white);
        } else {
          assert!(exterior_response > 0);
        }
      }
    }

    let mut line_layer = Vec::new();
    collect_source_layer_item(&item, SourceLayer::Line, &mut line_layer);
    let DisplayItem::Text(line_text) = &line_layer[0] else {
      panic!("text line source must remain a text item");
    };
    assert_eq!(line_text.style.outline_color, Some(outline_color));
    assert_eq!(line_text.style.outline_width, Pt(2.0));
    let line_options = line_text.style.pdf_glyph_outline_options.as_ref().unwrap();
    assert_eq!(line_options.fill, Some(Fill::None));
    assert_eq!(line_options.outline_fill, Some(Fill::Solid(outline_color)));
    assert!(line_options.outline_stroke.is_some());

    let material = text_outline_material_item(match &item {
      DisplayItem::Text(text) => text,
      _ => unreachable!(),
    })
    .expect("positive text outline material");
    assert_eq!(material.style.outline_color, None);
    assert_eq!(material.style.outline_width, Pt(0.0));
    let material_options = material.style.pdf_glyph_outline_options.as_ref().unwrap();
    assert_eq!(material_options.fill, Some(Fill::Solid(outline_color)));
    assert_eq!(material_options.outline_fill, None);
    assert_eq!(material_options.outline_stroke, None);

    let DisplayItem::Text(text) = &item else {
      unreachable!();
    };
    let bounds = rect(-2.0, -2.0, 80.0, 20.0);
    let coverage =
      super::rasterize_text_outline_coverage_layer_at_pixels_per_point(text, bounds, 2.0).unwrap();
    // Coverage is a geometric attribute: authored RGB and partial opacity
    // must not change it, while a wholly invisible outline has no layer.
    for alpha in [1, 127, 255] {
      let mut recolored = text.clone();
      let options = Arc::make_mut(recolored.style.pdf_glyph_outline_options.as_mut().unwrap());
      options.outline_fill = Some(Fill::Solid(Color {
        r: 240,
        g: 20,
        b: 90,
        a: alpha,
      }));
      let actual =
        super::rasterize_text_outline_coverage_layer_at_pixels_per_point(&recolored, bounds, 2.0)
          .unwrap();
      assert_eq!(coverage.image, actual.image);
    }
    let mut invisible = text.clone();
    Arc::make_mut(invisible.style.pdf_glyph_outline_options.as_mut().unwrap()).outline_fill =
      Some(Fill::None);
    assert!(
      super::rasterize_text_outline_coverage_layer_at_pixels_per_point(&invisible, bounds, 2.0,)
        .is_none()
    );
    assert!(
      coverage.image.pixels().any(|pixel| {
        let alpha = f32::from(pixel[3]);
        let grid_alpha = (alpha * 16.0 / 255.0).round() * 255.0 / 16.0;
        (alpha - grid_alpha).abs() > 2.0
      }),
      "material coverage must retain more than 4x4 quantized edge levels"
    );
  }

  #[test]
  fn static_3d_text_outline_material_keeps_geometry_and_source_paint_separate() {
    let outline_color = Color {
      r: 20,
      g: 80,
      b: 220,
      a: 153,
    };
    let mut item = TextRun {
      text: Cow::Borrowed("III"),
      origin: Point::default(),
      line_height: Pt(12.0),
      wordprocessing_line_metrics: None,
      origin_is_baseline: false,
      line_metrics_participant: true,
      paint_clip: None,
      page_culling_bounds: None,
      style: TextStyle {
        outline_color: Some(outline_color),
        outline_width: Pt(2.0),
        pdf_glyph_outline_options: Some(Arc::new(PdfGlyphOutlineOptions {
          outline_fill: Some(Fill::Solid(outline_color)),
          outline_stroke: Some(Stroke {
            width: Pt(2.0),
            color: outline_color,
            ..Stroke::default()
          }),
          ..PdfGlyphOutlineOptions::default()
        })),
        ..TextStyle::default()
      },
      font_id: None,
      color: Color::default(),
      rotation_center: None,
      hyperlink_url: None,
      dynamic_field: None,
      form_widget_id: None,
      paragraph_bidi: false,
      word_spacing_pt: 0.0,
      preserve_text_portion: false,
      pdf_text_segmentation: Default::default(),
      decoration_span_start_x: None,
      source: None,
    };
    let pixels_per_point = 200.0 / 72.0;

    // Paint realization must not alter the input used by physical geometry.
    // The inset operation follows expansion, not the other way around.
    for size in [18.0, 24.0, 36.0, 48.0] {
      for width in [0.0, 0.5, 1.0, 2.0, 4.0, 4.4, 4.6, 5.0, 6.0] {
        for alignment in [
          None,
          Some(StrokeAlignment::Center),
          Some(StrokeAlignment::Inside),
        ] {
          let mut input = item.clone();
          input.style.font_size = Pt(size);
          input.style.outline_width = Pt(width);
          let options = Arc::make_mut(input.style.pdf_glyph_outline_options.as_mut().unwrap());
          let stroke = options.outline_stroke.as_mut().unwrap();
          stroke.width = Pt(width);
          stroke.alignment = alignment;
          let result = super::text_surface_outline_item(&input);
          let options = result.style.pdf_glyph_outline_options.as_ref().unwrap();
          let expanded = if width == 0.0 { 0.0 } else { width + 0.12 };
          let expected = if alignment == Some(StrokeAlignment::Inside) {
            2.0 * expanded
          } else {
            expanded
          };
          assert_eq!(options.fill, Some(Fill::None));
          assert_eq!(options.outline_stroke.as_ref().unwrap().width, Pt(expected));
          assert_eq!(result.style.outline_width, Pt(expanded));
          assert_eq!(input.style.outline_width, Pt(width));
          assert_eq!(
            input
              .style
              .pdf_glyph_outline_options
              .as_ref()
              .unwrap()
              .outline_stroke
              .as_ref()
              .unwrap()
              .width,
            Pt(width)
          );
        }
      }
    }
    let mut no_fill = item.clone();
    Arc::make_mut(no_fill.style.pdf_glyph_outline_options.as_mut().unwrap()).outline_fill =
      Some(Fill::None);
    let suppressed = super::text_surface_outline_item(&no_fill);
    assert!(suppressed.style.outline_color.is_none());
    assert_eq!(suppressed.style.outline_width, Pt(0.0));
    assert!(
      suppressed
        .style
        .pdf_glyph_outline_options
        .as_ref()
        .unwrap()
        .outline_stroke
        .is_none()
    );
    let mut fallback = item.clone();
    fallback.style.pdf_glyph_outline_options = None;
    let expanded_fallback = super::text_surface_outline_item(&fallback);
    assert_eq!(expanded_fallback.style.outline_width, Pt(2.12));
    assert_eq!(fallback.style.outline_width, Pt(2.0));

    assert_eq!(
      super::static_3d_text_material_opacities(&item),
      (Some(f32::from(item.color.a) / 255.0), Some(153.0 / 255.0))
    );
    assert_eq!(super::uniform_unstroked_text_opacity(&item), None);

    // [MS-DOCX] makes an omitted alignment centered, so only half of the
    // authored two-point line lies inside the physical glyph face.
    let centered = static_3d_text_outline_material_inset_px(&item, pixels_per_point).unwrap();
    assert!((centered - pixels_per_point).abs() < 0.000_1);

    let options = Arc::make_mut(item.style.pdf_glyph_outline_options.as_mut().unwrap());
    options.outline_stroke.as_mut().unwrap().alignment = Some(StrokeAlignment::Inside);
    let inside = static_3d_text_outline_material_inset_px(&item, pixels_per_point).unwrap();
    assert!((inside - 2.0 * pixels_per_point).abs() < 0.000_1);

    let options = Arc::make_mut(item.style.pdf_glyph_outline_options.as_mut().unwrap());
    options.outline_fill = Some(Fill::Solid(Color {
      a: 0,
      ..outline_color
    }));
    assert_eq!(
      static_3d_text_outline_material_inset_px(&item, pixels_per_point),
      None
    );
    assert_eq!(super::static_3d_text_material_opacities(&item).1, Some(0.0));
  }

  #[test]
  fn uniform_material_opacity_is_independent_of_gradient_rgb_and_coverage() {
    for alpha in [0, 1, 102, 153, 254, 255] {
      let mut gradient = GradientFill {
        stops: vec![
          GradientStop {
            position: 0.0,
            color: Color {
              r: 0,
              g: 80,
              b: 255,
              a: alpha,
            },
            scheme: None,
          },
          GradientStop {
            position: 1.0,
            color: Color {
              r: 255,
              g: 20,
              b: 0,
              a: alpha,
            },
            scheme: None,
          },
        ],
        ..GradientFill::default()
      };
      assert_eq!(
        super::uniform_fill_opacity(&Fill::Gradient(gradient.clone())),
        Some(f32::from(alpha) / 255.0)
      );
      gradient.stops[1].color.a = alpha.wrapping_add(1);
      assert_eq!(super::uniform_fill_opacity(&Fill::Gradient(gradient)), None);
    }
    assert_eq!(super::uniform_fill_opacity(&Fill::None), Some(0.0));
    assert_eq!(
      super::uniform_fill_opacity(&Fill::Gradient(GradientFill::default())),
      None
    );
  }

  #[test]
  fn source_boundary_uses_widened_strokes_and_source_coordinates() {
    for density in [1.0, 96.0 / 72.0, 200.0 / 72.0] {
      for fill in [
        Fill::None,
        Fill::Solid(Color {
          a: 255,
          ..Color::default()
        }),
      ] {
        let item = DisplayItem::Rect(RectItem {
          bounds: rect(10.0, 20.0, 12.0, 8.0),
          fill: fill.clone(),
          stroke: Some(Stroke {
            width: Pt(2.0),
            color: Color {
              a: 255,
              ..Color::default()
            },
            ..Stroke::default()
          }),
        });
        let boundary =
          super::static_3d_raster_source_boundary(&[item], rect(8.0, 18.0, 16.0, 12.0), density)
            .unwrap();
        assert_eq!(
          boundary.normal_at((density - 0.2, 5.0 * density), [-1.0, 0.0]),
          Some([-1.0, 0.0])
        );
        let inside = boundary.normal_at((3.0 * density + 0.2, 5.0 * density), [1.0, 0.0]);
        assert_eq!(
          inside,
          if matches!(fill, Fill::None) {
            Some([1.0, 0.0])
          } else {
            None
          }
        );
      }
    }
    let translucent = DisplayItem::Rect(RectItem {
      bounds: rect(0.0, 0.0, 10.0, 10.0),
      fill: Fill::Solid(Color {
        a: 128,
        ..Color::default()
      }),
      stroke: None,
    });
    assert!(
      super::static_3d_raster_source_boundary(&[translucent], rect(0.0, 0.0, 10.0, 10.0), 1.0)
        .is_none()
    );
  }

  #[test]
  fn solid_vector_shape_raster_preserves_fill_and_stroke() {
    let bounds = rect(10.0, 20.0, 12.0, 8.0);
    let item = DisplayItem::Rect(RectItem {
      bounds,
      fill: Fill::Solid(Color {
        r: 220,
        g: 20,
        b: 30,
        a: 255,
      }),
      stroke: Some(Stroke {
        width: Pt(1.0),
        color: Color {
          r: 10,
          g: 20,
          b: 200,
          a: 255,
        },
        ..Stroke::default()
      }),
    });
    let raster = rasterize_vector_items(&[item], bounds).unwrap();
    let center = raster
      .image
      .get_pixel(raster.image.width() / 2, raster.image.height() / 2)
      .0;
    let edge = raster.image.get_pixel(0, raster.image.height() / 2).0;
    assert_eq!(center, [220, 20, 30, 255]);
    assert!(edge[2] > edge[0]);
  }

  #[test]
  fn gradient_outline_is_preserved_in_effect_raster() {
    let bounds = rect(0.0, 0.0, 20.0, 10.0);
    let item = DisplayItem::Rect(RectItem {
      bounds,
      fill: Fill::None,
      stroke: Some(Stroke {
        width: Pt(2.0),
        color: Color {
          r: 255,
          g: 0,
          b: 0,
          a: 255,
        },
        gradient: Some(GradientFill {
          stops: vec![
            GradientStop {
              position: 0.0,
              color: Color {
                r: 255,
                g: 0,
                b: 0,
                a: 255,
              },
              scheme: None,
            },
            GradientStop {
              position: 1.0,
              color: Color {
                r: 0,
                g: 0,
                b: 255,
                a: 255,
              },
              scheme: None,
            },
          ],
          angle_degrees: Some(0.0),
          definition_bounds: Some(bounds),
          ..GradientFill::default()
        }),
        ..Stroke::default()
      }),
    });

    let raster = rasterize_vector_items(&[item], bounds).unwrap();
    let left = raster.image.get_pixel(0, 0).0;
    let right = raster.image.get_pixel(raster.image.width() - 1, 0).0;
    assert!(left[0] > left[2], "{left:?}");
    assert!(right[2] > right[0], "{right:?}");
  }

  #[test]
  fn group_raster_exposes_children_without_reusing_them_as_group_fill() {
    let bounds = Rect {
      origin: Point {
        x: Pt(0.0),
        y: Pt(0.0),
      },
      size: Size {
        width: Pt(10.0),
        height: Pt(10.0),
      },
    };
    let item = DisplayItem::Rect(RectItem {
      bounds,
      fill: Fill::Solid(Color {
        r: 255,
        g: 0,
        b: 0,
        a: 255,
      }),
      stroke: None,
    });
    let effects = ImageEffectContainer {
      kind: ImageEffectContainerKind::Sibling,
      effects: vec![
        ImageEffect::SourceReference(ImageEffectSourceReference::Fill),
        ImageEffect::SourceReference(ImageEffectSourceReference::Children),
      ],
    };

    assert!(
      rasterize_vector_items_for_effects(std::slice::from_ref(&item), bounds, &effects).is_none()
    );
    let raster =
      rasterize_group_items_for_effects(std::slice::from_ref(&item), bounds, &effects).unwrap();
    assert_eq!(raster.fill_image.unwrap().get_pixel(5, 5).0, [0, 0, 0, 0]);
    assert_eq!(
      raster.children_image.unwrap().get_pixel(5, 5).0,
      [255, 0, 0, 255]
    );

    let raster = rasterize_group_items_for_effects_at_pixels_per_point(
      std::slice::from_ref(&item),
      bounds,
      &effects,
      3.0,
    )
    .unwrap();
    assert_eq!((raster.image.width(), raster.image.height()), (30, 30));
    assert_eq!(
      raster
        .fill_image
        .as_ref()
        .map(|image| (image.width(), image.height())),
      Some((30, 30))
    );
    assert_eq!(
      raster
        .children_image
        .as_ref()
        .map(|image| (image.width(), image.height())),
      Some((30, 30))
    );

    let office_glow_bounds = Rect {
      origin: Point::default(),
      size: Size {
        width: Pt(164.000_02),
        height: Pt(138.5),
      },
    };
    let office_glow_density = 200.0 / 72.0 / 7.0;
    let outward = rasterize_group_items_for_effects_at_pixels_per_point(
      std::slice::from_ref(&item),
      office_glow_bounds,
      &effects,
      office_glow_density,
    )
    .unwrap();
    assert_eq!((outward.image.width(), outward.image.height()), (66, 55));
    let rounded = rasterize_group_items_for_effects_at_pixels_per_point_with_extent(
      std::slice::from_ref(&item),
      office_glow_bounds,
      &effects,
      office_glow_density,
      RasterSourceExtent::Round,
    )
    .unwrap();
    assert_eq!((rounded.image.width(), rounded.image.height()), (65, 55));
    assert_eq!(
      rounded
        .children_image
        .as_ref()
        .map(|image| (image.width(), image.height())),
      Some((65, 55))
    );
  }

  #[test]
  fn image_raster_honors_crop_and_flip() {
    let source = RgbaImage::from_fn(2, 1, |x, _| {
      if x == 0 {
        Rgba([240, 10, 20, 255])
      } else {
        Rgba([20, 30, 240, 255])
      }
    });
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
      .write_image(source.as_raw(), 2, 1, ColorType::Rgba8.into())
      .unwrap();
    let bounds = rect(0.0, 0.0, 10.0, 10.0);
    let item = DisplayItem::Image(ImageItem {
      bounds,
      crop: Some(ImageCrop {
        left: 0.5,
        ..ImageCrop::default()
      }),
      clip_path: Vec::new(),
      rotation_degrees: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      content_type: Cow::Borrowed("image/png"),
      bytes: Bytes::from(png),
      blip_compression_state: crate::common::BlipCompressionState::Unspecified,
      metafile_monochrome_dib_palette_override: None,
      metafile_background_color: None,
      metafile_external_header: None,
      metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
      relationship_id: None,
      alt_text: None,
      hyperlink_url: None,
      semantic_metafile_text: false,
      metafile_semantic_text_includes_raster_backdrop: false,
      signature_line: None,
      metafile_native_size: false,
      floating: false,
      behind_text: false,
    });
    let DisplayItem::Image(template) = &item else {
      unreachable!();
    };
    // Differential oracle: retain the complete pre-optimization sample region.
    // Exercise crop, both flips, rotation, shear, reflected axes, clipping,
    // fractional phase and partial/offscreen intersections on a colored target.
    for transform in [
      super::SkTransform::from_row(2.0, 0.0, 0.0, 1.5, 1.1, 2.4),
      super::SkTransform::from_row(1.5, 0.2, 0.3, 0.75, 1.1, 2.4),
      super::SkTransform::from_row(-1.5, 0.2, 0.3, 1.25, 48.0, 4.0),
    ] {
      for rotation in [0.0, 17.0, 90.0, 213.0] {
        for flip in [false, true] {
          for clipped in [false, true] {
            for offset in [0.0, -30.0, 100.0] {
              let mut image = template.clone();
              image.bounds = rect(5.2 + offset, 7.4, 8.9, 6.3);
              image.rotation_degrees = rotation;
              image.flip_horizontal = flip;
              image.flip_vertical = !flip;
              if clipped {
                image.clip_path = vec![
                  PathCommand::MoveTo(Point {
                    x: Pt(2.0),
                    y: Pt(1.0),
                  }),
                  PathCommand::LineTo(Point {
                    x: Pt(12.0),
                    y: Pt(3.0),
                  }),
                  PathCommand::LineTo(Point {
                    x: Pt(8.0),
                    y: Pt(13.0),
                  }),
                  PathCommand::Close,
                ];
              }
              let mut bounded = SkPixmap::new(64, 48).unwrap();
              bounded.fill(super::AlphaColor::from_rgba8(17, 29, 81, 170));
              let mut full = SkPixmap::new(64, 48).unwrap();
              full.data_mut().copy_from_slice(bounded.data());
              let antialiasing = super::RasterPrimitiveAntialiasing::PerPrimitive;
              super::draw_image(&mut bounded, &image, transform, antialiasing).unwrap();
              super::draw_image_on_sample_region(
                &mut full,
                &image,
                transform,
                antialiasing,
                (0, 0, 64, 48),
              )
              .unwrap();
              assert_eq!(
                bounded.data(),
                full.data(),
                "rotation={rotation}, transform={transform:?}, flip={flip}, clip={clipped}, offset={offset}"
              );
            }
          }
        }
      }
    }
    let raster = rasterize_vector_items(&[item], bounds).unwrap();
    let center = raster
      .image
      .get_pixel(raster.image.width() / 2, raster.image.height() / 2)
      .0;
    assert!(center[2] > center[0]);
  }

  #[test]
  fn path_gradient_raster_uses_focus_path_direction() {
    let bounds = rect(0.0, 0.0, 10.0, 10.0);
    let commands = vec![
      PathCommand::MoveTo(Point {
        x: Pt(0.0),
        y: Pt(0.0),
      }),
      PathCommand::LineTo(Point {
        x: Pt(10.0),
        y: Pt(0.0),
      }),
      PathCommand::LineTo(Point {
        x: Pt(10.0),
        y: Pt(10.0),
      }),
      PathCommand::LineTo(Point {
        x: Pt(0.0),
        y: Pt(10.0),
      }),
      PathCommand::Close,
    ];
    let item = DisplayItem::Path(PathItem {
      bounds,
      points: Vec::new(),
      commands,
      closed: true,
      fill: Fill::Gradient(GradientFill {
        stops: vec![
          GradientStop {
            position: 0.0,
            color: Color {
              r: 240,
              g: 10,
              b: 20,
              a: 255,
            },
            scheme: None,
          },
          GradientStop {
            position: 1.0,
            color: Color {
              r: 20,
              g: 30,
              b: 240,
              a: 255,
            },
            scheme: None,
          },
        ],
        path: Some(GradientPath {
          kind: GradientPathKind::Rectangle,
          context: GradientPathContext::DrawingObject,
          fill_to: RelativeRect {
            left: 0.4,
            top: 0.4,
            right: 0.4,
            bottom: 0.4,
          },
          transform: Transform {
            m11: 10.0,
            m22: 10.0,
            ..Transform::default()
          },
          mirror_tile: false,
        }),
        ..GradientFill::default()
      }),
      stroke: None,
    });
    let raster = rasterize_vector_items(&[item], bounds).unwrap();
    let edge = raster.image.get_pixel(0, raster.image.height() / 2).0;
    let center = raster
      .image
      .get_pixel(raster.image.width() / 2, raster.image.height() / 2)
      .0;
    assert!(edge[2] > edge[0]);
    assert!(center[0] > center[2]);
  }
}
