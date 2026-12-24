use ooxmlsdk::units as sdk_units;

pub const POINTS_PER_INCH: f32 = 72.0;
pub const MILLIMETERS_PER_INCH: f32 = 25.4;
pub const CENTIMETERS_PER_INCH: f32 = 2.54;
pub const POINTS_PER_CENTIMETER: f32 = POINTS_PER_INCH / CENTIMETERS_PER_INCH;
pub const CSS_PIXELS_PER_INCH: f32 = 96.0;
pub const POINTS_PER_CSS_PIXEL: f32 = POINTS_PER_INCH / CSS_PIXELS_PER_INCH;
/// PowerPoint master units are 1/576 inch ([MS-PPTX] §1.1).
pub(crate) const POWERPOINT_MASTER_UNIT_PT: f32 = POINTS_PER_INCH / 576.0;
// Word, Excel, and PowerPoint fixed-output geometry is quantized on the
// 600dpi printer-device grid used by the reference Office environment.
pub const OFFICE_FIXED_OUTPUT_DPI: f32 = 600.0;

/// PICMID scales twips by thousandths. A half-dot height such as 9.78 pt
/// need not be a whole twip. Compare the midpoint in the same precision
/// as the stored extent so widening it cannot move a tie down one dot.
pub(crate) fn word_picture_dots(extent: f32) -> f64 {
  const PRINTER_DOT_PT: f64 = POINTS_PER_INCH as f64 / OFFICE_FIXED_OUTPUT_DPI as f64;
  let lower = (f64::from(extent) / PRINTER_DOT_PT).floor();
  let midpoint = ((lower + 0.5) * PRINTER_DOT_PT) as f32;
  if extent < midpoint {
    lower
  } else {
    lower + 1.0
  }
}

/// Word maps the near edge and extent of a metafile to printer dots, then
/// emits the two endpoints in twips, measured from the first dot's center.
pub fn word_inline_metafile_axis_pt(position: f32, extent: f32) -> (f32, f32) {
  let dot = f64::from(POINTS_PER_INCH) / f64::from(OFFICE_FIXED_OUTPUT_DPI);
  let origin = (f64::from(position) / dot).round();
  let extent = word_picture_dots(extent);
  let edge = |dots: f64| (dots * dot * 20.0).round() / 20.0 + dot / 2.0;
  let near = edge(origin);
  (near as f32, (edge(origin + extent) - near) as f32)
}

// Office materializes bitmap-backed fixed-output effects and legacy control
// hosts at 200 pixels per inch, then positions those images on the 600dpi
// printer-device grid above. Keep the two grids distinct: one owns raster
// allocation and sampling, the other owns PDF coordinates.
pub const OFFICE_FIXED_OUTPUT_RASTER_DPI: f32 = 200.0;

pub(crate) fn office_fixed_output_reduce_bitmap_axis(
  source_pixels: u32,
  physical_extent_pt: f32,
  target_dpi: f32,
  trigger_dpi: f32,
) -> u32 {
  // Keep the native f32 operation order at integer bitmap-size boundaries.
  let effective_dpi = source_pixels as f32 / (physical_extent_pt / POINTS_PER_INCH);
  if effective_dpi > trigger_dpi {
    (source_pixels as f32 * target_dpi / effective_dpi)
      .trunc()
      .max(1.0) as u32
  } else {
    source_pixels
  }
}

// Word WPS, VML and PowerPoint use the same minimum printable pen.
pub(crate) const OFFICE_FIXED_OUTPUT_HAIRLINE_PT: f32 = 0.14;

// Word's fixed-output VML path writes an authored `strokeweight="0"` as a
// printable hairline.  The Office reference PDFs serialize that hairline as
// 0.14pt; keep this separate from the 0.75pt Office default used when the
// VML weight is omitted ([MS-OI29500] §19.1, strokeweight note).
pub const OFFICE_VML_HAIRLINE_WIDTH_PT: f32 = OFFICE_FIXED_OUTPUT_HAIRLINE_PT;
pub const TWIPS_PER_POINT: f32 = sdk_units::TWIPS_PER_POINT as f32;
pub const MM100_PER_MILLIMETER: f32 = sdk_units::MM100_PER_MILLIMETER as f32;
pub const DRAWINGML_MAX_FRACTION_BELOW_ONE: f32 = 0.999;
pub const BYTE_MAX_AS_FLOAT: f32 = u8::MAX as f32;
pub const WORD_BORDER_SIZE_UNITS_PER_POINT: f32 = 8.0;
pub const WORD_LINE_HEIGHT_UNITS_PER_LINE: f32 = 240.0;

pub(crate) fn vml_stroke_miter_limit(value: &str) -> Option<f32> {
  // MS-OI29500 Part 4 §19.1.2.21 uses a signed 16.16 fraction. Word also
  // accepts percentages and emits at least one pen width in fixed output.
  let value = value.trim();
  let limit = if let Some(fixed) = value.strip_suffix('f') {
    sdk_units::vml_fixed_to_ratio(fixed.trim().parse().ok()?)
  } else {
    let (number, divisor) = value.strip_suffix('%').map_or((value, 1.0), |n| (n, 100.0));
    let ratio = number.trim().parse::<f64>().ok()? / divisor;
    if !(-32768.0..32768.0).contains(&ratio) {
      return None;
    }
    ratio
  };
  Some(limit.max(1.0) as f32)
}

#[inline]
pub fn twips_to_points(value: f32) -> f32 {
  value / TWIPS_PER_POINT
}

#[inline]
pub fn emu_to_points(value: i64) -> f32 {
  sdk_units::emu_to_points(value) as f32
}

#[inline]
pub fn emu_to_points_f32(value: f32) -> f32 {
  value / sdk_units::EMUS_PER_POINT as f32
}

#[inline]
pub fn millimeters_to_points(value: f32) -> f32 {
  value * POINTS_PER_INCH / MILLIMETERS_PER_INCH
}

/// Converts a VML `strokeweight`/`v:stroke@weight` markup value to points.
///
/// Unitless markup values are EMUs. This is deliberately distinct from VML
/// CSS dimensions, whose omitted unit is pixels, and from scripted
/// `strokeweight` assignment, whose omitted unit is points.
pub fn vml_stroke_weight_to_points(value: &str) -> Option<f32> {
  let value = value.trim();
  if value.is_empty() {
    return None;
  }

  let (number, multiplier) = if let Some(number) = value.strip_suffix("emu") {
    (number, 1.0 / sdk_units::EMUS_PER_POINT as f32)
  } else if let Some(number) = value.strip_suffix("pt") {
    (number, 1.0)
  } else if let Some(number) = value.strip_suffix("in") {
    (number, POINTS_PER_INCH)
  } else if let Some(number) = value.strip_suffix("cm") {
    (number, POINTS_PER_INCH / CENTIMETERS_PER_INCH)
  } else if let Some(number) = value.strip_suffix("mm") {
    (number, POINTS_PER_INCH / MILLIMETERS_PER_INCH)
  } else if let Some(number) = value.strip_suffix("pc") {
    (number, 12.0)
  } else if let Some(number) = value.strip_suffix("px") {
    (number, POINTS_PER_CSS_PIXEL)
  } else {
    (value, 1.0 / sdk_units::EMUS_PER_POINT as f32)
  };

  number
    .trim()
    .parse::<f32>()
    .ok()
    .map(|value| value * multiplier)
}

/// Resolves an authored VML stroke weight using Word's fixed-output defaults.
///
/// An omitted/invalid weight keeps the Office VML default supplied by the
/// caller.  An authored zero is a visible hairline in Word's PDF output, not
/// an invisible stroke and not the omitted-weight default.
#[inline]
pub fn office_vml_stroke_weight_to_points(value: Option<&str>, default: f32) -> f32 {
  match value.and_then(vml_stroke_weight_to_points) {
    Some(0.0) => OFFICE_VML_HAIRLINE_WIDTH_PT,
    Some(width) => width,
    None => default,
  }
}

#[inline]
pub fn quantize_points_to_office_print_grid(value: f32) -> f32 {
  (value * OFFICE_FIXED_OUTPUT_DPI / POINTS_PER_INCH).round() * POINTS_PER_INCH
    / OFFICE_FIXED_OUTPUT_DPI
}

pub use ooxmlsdk_render::gdiplus_resample::gdiplus_round_down_f32;

const GDIPLUS_DOTS_PER_POINT: f64 = (600.0_f64 / 72.0).next_down();
const GDIPLUS_POINTS_PER_DOT: f64 = (72.0_f32 / 600.0) as f64;

/// PowerPoint allocates metafile effects in the GDI+ printer transform.
/// Its scale places exact half-dot extents just below the rounding boundary.
pub(crate) fn gdiplus_printer_extent(extent_pt: f32) -> u32 {
  (f64::from(extent_pt) * GDIPLUS_DOTS_PER_POINT)
    .round()
    .max(1.) as u32
}

fn office_raster_origin_points(origin_dots: f64) -> f32 {
  gdiplus_round_down_f32(f64::from(gdiplus_round_down_f32(origin_dots)) * GDIPLUS_POINTS_PER_DOT)
}

/// Applies the GDI+ 600-dpi image transform to the ends of a raster axis.
pub fn office_raster_axis_points(
  origin_dots: f64,
  extent_pt: f64,
  source_pixels: u32,
) -> (f32, f32) {
  let start = office_raster_origin_points(origin_dots);
  let pixels = f64::from(source_pixels);
  let device_scale = gdiplus_round_down_f32(extent_pt * GDIPLUS_DOTS_PER_POINT / pixels);
  let scale = gdiplus_round_down_f32(f64::from(device_scale) * GDIPLUS_POINTS_PER_DOT);
  let span = gdiplus_round_down_f32(f64::from(scale) * pixels);
  (
    start,
    gdiplus_round_down_f32(f64::from(span) + f64::from(start)),
  )
}

/// Realizes the edges of a placed bitmap in the fixed-output printer transform.
pub fn office_raster_edges(origin_pt: [f64; 2], extent_pt: [f64; 2], pixels: [u32; 2]) -> [f32; 4] {
  let axis = |i: usize| {
    office_raster_axis_points(
      origin_pt[i] * GDIPLUS_DOTS_PER_POINT,
      extent_pt[i],
      pixels[i],
    )
  };
  let (left, right) = axis(0);
  let (top, bottom) = axis(1);
  [left, top, right, bottom]
}

/// Office fixed-output PDF matrices retain five significant decimal digits.
pub fn office_pdf_matrix_number(value: f32) -> f32 {
  if value == 0.0 || !value.is_finite() {
    return value;
  }
  let value = f64::from(value);
  let scale = 10.0_f64.powi(4 - value.abs().log10().floor() as i32);
  ((value * scale).round() / scale) as f32
}

/// Realize the Office PDF writer's five-significant-digit rectangle operands
/// and return to page-top coordinates. Image matrices use the same rounding.
pub fn office_image_matrix_bounds(
  page_height: f32,
  left: f32,
  pdf_bottom: f32,
  width: f32,
  height: f32,
) -> [f32; 4] {
  let height = office_pdf_matrix_number(height);
  [
    office_pdf_matrix_number(left),
    page_height - office_pdf_matrix_number(pdf_bottom) - height,
    office_pdf_matrix_number(width),
    height,
  ]
}

/// Positions a PowerPoint bitmap after its GDI+ span and PDF image matrix
/// have each been realized on the printer page.
pub fn powerpoint_raster_image_bounds(
  page_height: f32,
  origin: [f64; 2],
  extent: [f64; 2],
  pixels: [u32; 2],
) -> [f32; 4] {
  let [left, pdf_bottom, width, height] =
    powerpoint_raster_image_transform(page_height, origin, extent, pixels);
  office_image_matrix_bounds(
    quantize_points_to_office_print_grid(page_height),
    left,
    pdf_bottom,
    width,
    height,
  )
}

/// Returns the printer-space image matrix before PDF coefficient rounding.
pub(crate) fn powerpoint_raster_image_transform(
  page_height: f32,
  origin: [f64; 2],
  extent: [f64; 2],
  pixels: [u32; 2],
) -> [f32; 4] {
  let paper = quantize_points_to_office_print_grid(page_height);
  // PowerPoint preserves the source pixel spans when both axis scales are
  // sufficiently close to one point per pixel. The origins still follow the
  // printer transform, so signed sub-point translations retain their phase.
  const NATIVE_SCALE_TOLERANCE: f32 = 5000.0 * f32::EPSILON;
  if extent.into_iter().zip(pixels).all(|(extent, pixels)| {
    let scale = gdiplus_round_down_f32(extent / f64::from(pixels));
    (scale - 1.0).abs() < NATIVE_SCALE_TOLERANCE
  }) {
    let [left, top] =
      origin.map(|value| office_raster_origin_points(value * GDIPLUS_DOTS_PER_POINT));
    let [width, height] = pixels.map(|pixels| pixels as f32);
    let bottom = gdiplus_round_down_f32(f64::from(top) + f64::from(height));
    return [left, paper - bottom, width, height];
  }
  let [left, top, right, bottom] = office_raster_edges(origin, extent, pixels);
  [left, paper - bottom, right - left, bottom - top]
}

/// A device-space allocation for a Word static-3-D bitmap.
///
/// Keep the origin as well as the dimensions: independently rounded edges
/// depend on the rectangle's position on the device lattice. The PDF image
/// rectangle is a separate, possibly inset rectangle and is not this input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WordStatic3dDeviceRasterRect {
  pub left: i32,
  pub top: i32,
  pub right: i32,
  pub bottom: i32,
}

/// Resolves one natural physical interval on Word's target-device grid.
/// Keep both edges: equal lengths at different origins can allocate differently.
pub(crate) fn word_static_3d_natural_raster_axis(
  bounds_pt: [f64; 2],
  dpi: u32,
) -> Option<(i32, i32)> {
  if dpi == 0 || bounds_pt.iter().any(|value| !value.is_finite()) || bounds_pt[1] <= bounds_pt[0] {
    return None;
  }
  let scale = f64::from(dpi) / f64::from(POINTS_PER_INCH);
  const SAMPLE_GUARD: f64 = 1.0 / 16.0;
  let near = (bounds_pt[0] * scale + SAMPLE_GUARD).floor();
  let far = (bounds_pt[1] * scale - SAMPLE_GUARD).ceil();
  (near >= f64::from(i32::MIN)
    && near <= f64::from(i32::MAX)
    && far >= f64::from(i32::MIN)
    && far <= f64::from(i32::MAX)
    && far > near)
    .then_some((near as i32, far as i32))
}

impl WordStatic3dDeviceRasterRect {
  /// Converts a natural physical rectangle `[left, top, right, bottom]` in
  /// points to its target-device allocation. Empty or unrepresentable
  /// rectangles are rejected rather than wrapped or silently saturated.
  ///
  /// Office's GEL bitmap tiler converts the rectangle through the device
  /// transform, then uses floor(near + 1/16) and ceil(far - 1/16).
  /// Actual Rasterizer construction and 318 exact-config Word controls cover
  /// this boundary; a length-only ceil + 1 misses 22 of those controls.
  pub fn from_natural_bounds(bounds_pt: [f64; 4], dpi: u32) -> Option<Self> {
    let (left, right) = word_static_3d_natural_raster_axis([bounds_pt[0], bounds_pt[2]], dpi)?;
    let (top, bottom) = word_static_3d_natural_raster_axis([bounds_pt[1], bounds_pt[3]], dpi)?;
    let rect = Self {
      left,
      top,
      right,
      bottom,
    };
    rect.dimensions()?;
    Some(rect)
  }

  pub fn dimensions(self) -> Option<(u32, u32)> {
    let width = u32::try_from(i64::from(self.right) - i64::from(self.left)).ok()?;
    let height = u32::try_from(i64::from(self.bottom) - i64::from(self.top)).ok()?;
    (width > 0 && height > 0).then_some((width, height))
  }
}

/// Compatibility allocation for callers which only retain PDF image extents.
///
/// This length-only approximation is not the general Office allocation rule.
/// New owners must retain the natural rectangle and use
/// [`WordStatic3dDeviceRasterRect`] instead. Do not feed an inset PDF rectangle
/// to that constructor to replace this formula without restoring its origin.
pub fn word_static_3d_fixed_output_raster_dimensions(
  width_pt: f32,
  height_pt: f32,
  dpi: u32,
) -> Option<(u32, u32)> {
  if !width_pt.is_finite()
    || width_pt <= 0.0
    || !height_pt.is_finite()
    || height_pt <= 0.0
    || dpi == 0
  {
    return None;
  }
  let dimension = |points: f32| {
    let pixels = (f64::from(points) * f64::from(dpi) / f64::from(POINTS_PER_INCH)).ceil() + 1.0;
    (pixels.is_finite() && pixels >= 1.0 && pixels <= f64::from(u32::MAX)).then_some(pixels as u32)
  };
  Some((dimension(width_pt)?, dimension(height_pt)?))
}

/// Ordinary W14 text's export bitmap, after resolving its printer rectangle.
///
/// Native Screen/Print pairs and independent character-size, effect, camera
/// and paragraph-origin controls establish exclusive far samples here. This
/// is distinct from a WPS scene's natural, origin-dependent raster window.
pub(crate) fn word_unhosted_3d_raster_dimensions(
  width_pt: f32,
  height_pt: f32,
  dpi: u32,
) -> Option<(u32, u32)> {
  if dpi == 0 {
    return None;
  }
  let dimension = |points: f32| {
    if !points.is_finite() || points <= 0.0 {
      return None;
    }
    // Recover the already resolved 600-DPI extent before changing devices;
    // f32 PDF widths can otherwise cross a device sample boundary.
    let printer_dots = (f64::from(points) * 600.0 / 72.0).round();
    if printer_dots > f64::from(i32::MAX) {
      return None;
    }
    let samples = (printer_dots as u64 * u64::from(dpi))
      .div_ceil(600)
      .saturating_sub(1)
      .max(1);
    u32::try_from(samples).ok()
  };
  Some((dimension(width_pt)?, dimension(height_pt)?))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn metafile_printer_extent_rounds_half_dots_down() {
    assert_eq!(
      [49.5, 50., 52.5, 97.5].map(gdiplus_printer_extent),
      [412, 417, 437, 812]
    );
  }

  #[test]
  fn word_metafile_keeps_a_half_dot_extent_after_f32_storage() {
    let (top, height) = word_inline_metafile_axis_pt(138.36, 408.90);
    assert_eq!((top, height), (138.41, 408.95));
  }

  fn assert_close(actual: Option<f32>, expected: f32) {
    let actual = actual.expect("VML stroke weight");
    assert!(
      (actual - expected).abs() < 0.000_01,
      "actual={actual}, expected={expected}"
    );
  }

  #[test]
  fn unitless_vml_stroke_weight_defaults_to_emu() {
    assert_close(vml_stroke_weight_to_points("12700"), 1.0);
    assert_close(vml_stroke_weight_to_points("28440"), 28440.0 / 12700.0);
    assert_close(vml_stroke_weight_to_points("720"), 720.0 / 12700.0);
  }

  #[test]
  fn explicit_vml_stroke_units_do_not_use_the_emu_default() {
    assert_close(vml_stroke_weight_to_points("1pt"), 1.0);
    assert_close(vml_stroke_weight_to_points("0.5pt"), 0.5);
    assert_close(vml_stroke_weight_to_points("1in"), 72.0);
    assert_close(vml_stroke_weight_to_points("2.54cm"), 72.0);
    assert_close(vml_stroke_weight_to_points("25.4mm"), 72.0);
    assert_close(vml_stroke_weight_to_points("1pc"), 12.0);
    assert_close(vml_stroke_weight_to_points("96px"), 72.0);
    assert_close(vml_stroke_weight_to_points("12700emu"), 1.0);
    assert_eq!(vml_stroke_weight_to_points(""), None);
    assert_eq!(vml_stroke_weight_to_points("auto"), None);
  }

  #[test]
  fn office_vml_zero_weight_is_a_fixed_output_hairline() {
    assert_eq!(
      office_vml_stroke_weight_to_points(Some("0"), 0.75),
      OFFICE_VML_HAIRLINE_WIDTH_PT
    );
    assert_eq!(office_vml_stroke_weight_to_points(None, 0.75), 0.75);
    assert_eq!(office_vml_stroke_weight_to_points(Some("auto"), 0.75), 0.75);
  }

  #[test]
  fn vml_miter_limit_uses_the_signed_fixed_point_range() {
    for value in ["1.5", "98304f", "150%"] {
      assert_eq!(super::vml_stroke_miter_limit(value), Some(1.5));
    }
    assert_eq!(super::vml_stroke_miter_limit("-2"), Some(1.0));
    assert_eq!(super::vml_stroke_miter_limit("2147483647f"), Some(32768.0));
    assert_eq!(super::vml_stroke_miter_limit("32768"), None);
  }

  #[test]
  fn word_static_3d_compatibility_allocation_retains_existing_output() {
    assert_eq!(
      word_static_3d_fixed_output_raster_dimensions(212.265, 133.8, 96),
      Some((285, 180))
    );
  }

  #[test]
  fn ordinary_word_3d_print_allocation_excludes_the_far_sample() {
    // Word Print at 200 DPI with a 600 DPI source and varying contour widths.
    for (w, h, expected) in [
      (1279, 348, (426, 115)),
      (1287, 356, (428, 118)),
      (1295, 364, (431, 121)),
      (1303, 372, (434, 123)),
    ] {
      assert_eq!(
        word_unhosted_3d_raster_dimensions(w as f32 * 0.12, h as f32 * 0.12, 200),
        Some(expected)
      );
    }
    assert!(word_unhosted_3d_raster_dimensions(1.0, 1.0, 0).is_none());
  }

  #[test]
  fn ordinary_word_3d_screen_allocation_matches_native_printer_rectangles() {
    // Distinct actual Word Screen rectangles from source-derived 18/24/36/
    // 48/72/96pt gradient, solid and spatial-effect controls. The exact68-
    // sample height is a stopping counterexample to floor(extent) and +1.
    for (width, height, expected) in [
      (41.28, 39.6, (55, 52)),
      (32.88, 14.04, (43, 18)),
      (53.28, 51.0, (71, 67)),
      (43.44, 18.24, (57, 24)),
      (77.16, 72.96, (102, 97)),
      (64.2, 26.4, (85, 35)),
      (100.44, 94.44, (133, 125)),
      (85.08, 34.68, (113, 46)),
      (146.76, 137.16, (195, 182)),
      (126.72, 51.24, (168, 68)),
      (192.72, 179.16, (256, 238)),
      (168.48, 67.8, (224, 90)),
    ] {
      assert_eq!(
        word_unhosted_3d_raster_dimensions(width, height, 96),
        Some(expected),
      );
    }
    assert_eq!(
      word_unhosted_3d_raster_dimensions(0.01, 0.01, 96),
      Some((1, 1))
    );
    assert!(word_unhosted_3d_raster_dimensions(f32::NAN, 1.0, 96).is_none());
    assert!(word_unhosted_3d_raster_dimensions(0.0, 1.0, 96).is_none());
    assert!(word_unhosted_3d_raster_dimensions(f32::MAX, 1.0, 96).is_none());
  }

  #[test]
  fn word_static_3d_device_allocation_matches_office_rectangles() {
    // The 26 distinct rectangles from 318 exact-config controls: original,
    // yaw 10/30 degrees, alphabet, glow, shadow, scale, and reflection.
    // Inputs are natural 600-DPI rectangles, not rounded PDF image extents.
    let cases = [
      ([177.60, 159.36, 212.64, 134.16], (285, 180)),
      ([171.00, 160.44, 222.36, 132.24], (297, 178)),
      ([186.96, 158.16, 196.44, 136.08], (263, 183)),
      ([177.60, 159.48, 212.64, 123.84], (285, 166)),
      ([177.60, 159.48, 212.64, 125.40], (285, 168)),
      ([177.60, 159.48, 212.64, 125.28], (285, 168)),
      ([177.60, 159.48, 212.64, 124.92], (285, 168)),
      ([177.60, 159.36, 212.64, 130.44], (285, 175)),
      ([177.60, 159.48, 212.64, 124.80], (285, 167)),
      ([177.60, 159.48, 212.64, 124.20], (285, 167)),
      ([177.60, 159.24, 212.64, 136.08], (285, 182)),
      ([177.60, 159.48, 212.64, 124.68], (285, 167)),
      ([177.60, 159.36, 212.64, 130.20], (285, 175)),
      ([177.60, 159.36, 212.64, 134.04], (285, 180)),
      ([177.60, 159.36, 212.64, 134.40], (285, 180)),
      ([177.60, 159.36, 212.64, 134.76], (285, 181)),
      ([177.60, 159.36, 212.64, 133.80], (285, 179)),
      ([177.60, 159.36, 212.64, 133.92], (285, 179)),
      ([177.60, 159.36, 212.64, 134.52], (285, 180)),
      ([177.60, 159.48, 212.64, 127.80], (285, 171)),
      ([177.60, 159.48, 212.64, 125.04], (285, 168)),
      ([177.60, 159.48, 212.64, 127.56], (285, 171)),
      ([177.60, 159.00, 212.64, 149.40], (285, 200)),
      ([177.60, 158.88, 212.64, 157.92], (285, 212)),
      ([177.60, 159.48, 212.64, 128.52], (285, 172)),
      ([177.60, 159.48, 212.64, 128.16], (285, 172)),
    ];
    for ([x, y, width, height], expected) in cases {
      let actual =
        WordStatic3dDeviceRasterRect::from_natural_bounds([x, y, x + width, y + height], 96)
          .unwrap();
      assert_eq!(actual.dimensions(), Some(expected));
    }
    // The old length-only formula is a genuine stopping counterexample.
    assert_eq!(
      word_static_3d_fixed_output_raster_dimensions(221.99, 131.87, 96),
      Some((297, 177))
    );
  }

  #[test]
  fn word_static_3d_device_allocation_retains_position_and_rounding_boundaries() {
    let rect = |left, right| {
      WordStatic3dDeviceRasterRect::from_natural_bounds([left, 0.0, right, 1.0], 72).unwrap()
    };
    // Equal widths can allocate differently when their origins differ.
    assert_eq!(rect(0.0, 1.0).dimensions(), Some((1, 1)));
    assert_eq!(rect(0.5, 1.5).dimensions(), Some((2, 1)));
    for shift in [-100.0, 0.0, 100.0] {
      let near = rect(shift + 0.9375, shift + 3.0);
      assert_eq!(near.left, shift as i32 + 1);
      assert_eq!(rect(shift + 0.9374, shift + 3.0).left, shift as i32);
      assert_eq!(rect(shift, shift + 2.0625).right, shift as i32 + 2);
      assert_eq!(rect(shift, shift + 2.0626).right, shift as i32 + 3);
    }
  }

  #[test]
  fn word_static_3d_device_allocation_rejects_invalid_and_empty_rectangles() {
    for bounds in [
      [0.0, 0.0, 0.0, 1.0],
      [1.0, 0.0, 0.0, 1.0],
      [0.0, 1.0, 1.0, 0.0],
      [0.0, 0.0, f64::NAN, 1.0],
      [f64::NEG_INFINITY, 0.0, 1.0, 1.0],
      [0.0, 0.0, f64::MAX, 1.0],
      [0.99, 0.0, 1.01, 1.0],
    ] {
      assert_eq!(
        WordStatic3dDeviceRasterRect::from_natural_bounds(bounds, 72),
        None
      );
    }
    assert_eq!(
      WordStatic3dDeviceRasterRect::from_natural_bounds([0.0, 0.0, 1.0, 1.0], 0),
      None
    );
  }
}
