//! Word's fixed-output paint coordinates travel through a 600-DPI EMF.
//!
//! The PDF exporter replays that EMF at 3000 DPI. Its frame excludes the last
//! source device dot; `Page.EnhMetaFileBits` instead exposes an inclusive frame.
//! Native EnumEnhMetaFile/GetWorldTransform/LPtoDP readbacks establish the FLOAT
//! arithmetic and POINTFIX conversion below. This is a paint transform, not a
//! correction to row heights or table placement.

// Share replay arithmetic with Excel; Word selects its reference DC separately.
pub use super::fixed_output_device::PageCoordinates;

mod line_baseline;
pub(crate) use line_baseline::scene_line;
pub use line_baseline::{frame as line_frame, realize as line_baseline};

mod line_advances;
pub use line_advances::{MAX_IDEAL_ADVANCE, balance_advances, balance_complex_advances};

const WORD97_MEASUREMENT_EM: f64 = 1000.0;

pub(crate) fn legacy_measurement_line_cell(
  mut metrics: ooxmlsdk_fonts::VerticalMetrics,
  size_pt: f32,
) -> ooxmlsdk_fonts::VerticalMetrics {
  if !size_pt.is_finite() || size_pt <= 0.0 || metrics.font_design_unit_pt <= 0.0 {
    return metrics;
  }
  // Word's legacy measurement font has its own GDI cell. Native repeated
  // lines and TEXTMETRIC at 1000 ppem agree on independently rounded
  // ascent, descent and external leading. Paint still uses the real font.
  let unit = f64::from(size_pt) / WORD97_MEASUREMENT_EM;
  let measure = |pt: f32| ((f64::from(pt) / unit).round() * unit) as f32;
  // The layout height may already include hhea's taller box. Rebuild the
  // GDI cell from its own internal leading before adding external leading.
  let windows_height = size_pt + metrics.internal_leading_pt;
  let ascent = measure(metrics.baseline_offset_pt);
  let descent = measure((windows_height - metrics.baseline_offset_pt).max(0.0));
  let gap = measure(metrics.external_leading_pt);
  metrics.font_design_unit_pt = unit as f32;
  metrics.ascent_pt = ascent;
  metrics.descent_pt = descent;
  metrics.windows_line_height_pt = ascent + descent;
  metrics.internal_leading_pt = ascent + descent - size_pt;
  metrics.external_leading_pt = gap;
  metrics.line_gap_pt = gap;
  metrics.ink_height_pt = ascent + descent;
  metrics.baseline_offset_pt = ascent;
  metrics.directwrite_baseline_offset_pt = ascent + gap;
  metrics
}

/// Select a verified standard reference DC without replacing the page viewport.
/// Word retains that DC when the authored size rounds to the same whole-mm
/// dimensions. Native controls cover the supported stocks in both orientations.
/// This conservative recognition does not infer other custom-paper profiles.
pub fn page_coordinates(width_pt: f32, height_pt: f32) -> Option<PageCoordinates> {
  let (dots, mm) = page_reference([width_pt, height_pt])?;
  let viewport = [width_pt, height_pt]
    .map(|pt| (f64::from(pt) * super::fixed_output_device::SOURCE_DPI / 72.0).round() as i32);
  Some(PageCoordinates::from_reference(viewport, dots, mm))
}

fn page_reference(size: [f32; 2]) -> Option<([i32; 2], [i32; 2])> {
  let millimeters = size.map(|pt| (f64::from(pt) * 25.4 / 72.0).round() as i32);
  let references = super::fixed_output_device::STANDARD_REFERENCES
    .into_iter()
    .map(|(dots, mm)| (dots, mm, mm))
    // Native Folio PDF EMFs retain the A3 reference DC, independently of
    // their 8.5x13in viewport. Exact/rounded sizes and both orientations
    // agree, including absent or conflicting pgSz/@code. Do not manufacture
    // reference-device pixels or millimeters from the Folio paper size.
    .chain([([7016, 9921], [297, 420], [216, 330])]);
  for (dots, mm, paper_mm) in references {
    for (dots, mm, paper_mm) in [
      (dots, mm, paper_mm),
      (
        [dots[1], dots[0]],
        [mm[1], mm[0]],
        [paper_mm[1], paper_mm[0]],
      ),
    ] {
      if millimeters == paper_mm {
        return Some((dots, mm));
      }
    }
  }
  None
}

/// Fractional origin and size of an SVG canvas in Word's fixed-output picture.
/// The recording frame spans pixel centers in integer hundredths of a mm,
/// including a half-pixel at the leading edge. GDI+ playback includes the
/// final pixel. A square canvas can therefore have different axis scales.
pub fn svg_picture_frame(page_pt: [f32; 2], canvas_px: [f32; 2]) -> Option<[f32; 4]> {
  let (dots, mm) = page_reference(page_pt)?;
  let axis = |i: usize| {
    let pitch = f64::from(mm[i] * 100) / f64::from(dots[i]);
    let pixels = f64::from(canvas_px[i]);
    let start = (-0.5 * pitch).floor();
    let end = ((pixels - 0.5) * pitch).floor();
    let span = end - start + pitch;
    ((-start / span) as f32, (pixels * pitch / span) as f32)
  };
  let (x, width) = axis(0);
  let (y, height) = axis(1);
  Some([x, y, width, height])
}

/// Recover an authored twip box only when its f32 representation is exact.
/// An already resolved 1/4096pt box and non-twip geometry keep their owner.
pub(crate) fn authored_points(value: f32) -> f64 {
  let points = f64::from(value);
  let twip_points = (points * 20.0).round() / 20.0;
  if (points * 4096.0).fract() != 0.0 && twip_points as f32 == value {
    twip_points
  } else {
    points
  }
}

/// Convert one integral Word layout point to the source printer coordinate.
/// Frame points and paragraph-local distances retain independent ownership.
pub fn source_coordinate(pt: f32) -> i64 {
  source_coordinate_precise(f64::from(pt))
}

/// Preserve a frame and its local distances through floating-point movement.
pub fn source_coordinate_precise(pt: f64) -> i64 {
  let reference = (pt * 4096.0).round() as i64;
  let product = i128::from(reference) * 600;
  ((product + product.signum() * (294912 / 2)) / 294912) as i64
}

/// Realize the containing frame before its paragraph-local line offset.
/// Positioned tab portions and the PDF painter share this source origin.
pub fn line_origin(
  source: f32,
  frame_offset: f64,
  alignment: Option<super::WordprocessingLineAlignment>,
) -> f32 {
  let frame = f64::from(source) + frame_offset;
  let (local, alignment_offset) = alignment.map_or((-frame_offset, 0), |alignment| {
    (
      -frame_offset - alignment.logical_offset_pt,
      alignment.device_offset_px,
    )
  });
  ((source_coordinate_precise(frame)
    + source_coordinate_precise(local)
    + i64::from(alignment_offset)) as f64
    * 72.0
    / 600.0) as f32
}

/// Unserialized Word LOGFONT width ratio on the selected physical face.
/// Native font-creation probes establish integer average-width ownership.
pub fn font_width_ratio(
  face: &crate::fonts::FontFaceData,
  font_size_pt: f32,
  percent: u16,
) -> Option<f64> {
  use skrifa::{FontRef, raw::TableProvider};
  if !(1..=600).contains(&percent)
    || !font_size_pt.is_finite()
    || font_size_pt <= 0.0
    || face.synthetic_bold
  {
    return None;
  }
  if percent == 100 {
    return Some(1.0);
  }
  let font = FontRef::from_index(face.data.as_slice(), face.index).ok()?;
  // GDI's synthesized italic slants the outline without changing the
  // average character width. Native font creation and TEXTMETRIC readbacks
  // retain the same lfWidth/tmAveCharWidth pair for regular and italic faces.
  // Synthetic bold keeps its separate advance/average-width policy.
  let units = font.head().ok()?.units_per_em();
  let average = font.os2().ok()?.x_avg_char_width();
  if units == 0 || average <= 0 {
    return None;
  }
  let pixels = (f64::from(font_size_pt) * 600.0 / 72.0).round();
  let average_pixels = (f64::from(average) * pixels / f64::from(units))
    .round()
    .max(1.0);
  if average_pixels > f64::from(u32::MAX / 600) {
    return None;
  }
  font_width_ratio_from_average(average_pixels as u32, percent)
}

/// Ratio before PDF transform serialization or device-advance rounding.
pub fn font_width_ratio_from_average(average_pixels: u32, percent: u16) -> Option<f64> {
  if average_pixels == 0 || !(1..=600).contains(&percent) {
    return None;
  }
  let width = (average_pixels.checked_mul(u32::from(percent))? / 100).max(1);
  Some(f64::from(width) / f64::from(average_pixels))
}

/// Word's fixed-output font matrix retains five significant decimal digits.
/// Upright vertical glyphs use the inverse of the same logical-width ratio.
pub fn serialize_font_width_ratio(ratio: f64) -> f32 {
  let decimal_scale = 10.0_f64.powi(4 - ratio.log10().floor() as i32);
  ((ratio * decimal_scale).round() / decimal_scale) as f32
}

/// Word's shaped advances retain signed GPOS adjustments. Native call/return
/// observations establish addition of 0.5 followed by truncation, including
/// negative cursive advances; rounding away from zero changes whole lines.
pub(crate) fn glyph_advance(value: f64) -> f64 {
  (value + 0.5).trunc()
}

/// Source printer ownership retained by a generated Word tab leader.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabLeader {
  pub source_advance_pt: f32,
  pub paragraph_bidi: bool,
}

/// Glyph advances in Word's document measurement font.
/// This is independent of the 600-DPI font used to paint the resulting line.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MeasurementFont {
  units_per_em: f64,
  measurement_em: f64,
  width_ratio: f64,
}

impl MeasurementFont {
  pub(crate) fn new(
    face: &crate::fonts::FontFaceData,
    legacy_font_measurement: bool,
    percent: u16,
  ) -> Option<Self> {
    use skrifa::{FontRef, raw::TableProvider};
    // Word's regular/synthesized-italic controls retain identical ideal
    // arrays as well as identical device arrays. The slant is paint state;
    // it does not change the measurement font's advances or average width.
    if face.synthetic_bold {
      return None;
    }
    let font = FontRef::from_index(face.data.as_slice(), face.index).ok()?;
    font.glyf().ok()?;
    if font.fvar().is_ok() {
      return None;
    }
    Self::from_metrics(
      font.head().ok()?.units_per_em(),
      font.os2().ok()?.x_avg_char_width(),
      legacy_font_measurement,
      percent,
    )
  }

  fn from_metrics(
    units_per_em: u16,
    average_width: i16,
    legacy_font_measurement: bool,
    percent: u16,
  ) -> Option<Self> {
    if units_per_em == 0 || average_width <= 0 || !(1..=600).contains(&percent) {
      return None;
    }
    let units_per_em = f64::from(units_per_em);
    // Configured Word font-creation and MSLS ideal-array probes establish
    // 1000-pixel measurement fonts for useWord97LineBreakRules before mode15.
    // With that flag disabled (or mode15), the font uses design-unit height.
    // Each face owns its rounded average and integer lfWidth independently.
    let measurement_em = if legacy_font_measurement {
      WORD97_MEASUREMENT_EM
    } else {
      units_per_em
    };
    let average = (f64::from(average_width) * measurement_em / units_per_em)
      .round()
      .max(1.0) as u32;
    Some(Self {
      units_per_em,
      measurement_em,
      width_ratio: font_width_ratio_from_average(average, percent)?,
    })
  }

  fn advance_pt(self, design_advance: f64, font_size_pt: f64) -> f32 {
    let measured =
      glyph_advance(design_advance * self.measurement_em / self.units_per_em * self.width_ratio);
    // MSLS receives integral 1/4096-point widths. Native readbacks establish
    // truncation after conversion, independently for each shaped glyph.
    ((measured * font_size_pt * 4096.0 / self.measurement_em).trunc() / 4096.0) as f32
  }

  pub(crate) fn apply(
    self,
    run: &mut ooxmlsdk_fonts::ShapedRun<'_, '_>,
    scale: f32,
    character_spacing_pt: f32,
  ) {
    self.apply_with(run, scale, character_spacing_pt, Self::advance_pt);
  }

  /// The legacy simple-character path quantizes the measurement width at
  /// 1/16 pixel before its integer conversion. Native MSLS arrays cover all
  /// 95 printable ASCII characters in Arial, Times New Roman and Calibri,
  /// six font sizes, modes 11/12/14/15 and Word97 on/off. Calibri S distinguishes
  /// this from rounding the design advance directly (460 versus 459).
  /// Keep the shaped Arabic path's separately verified conversion unchanged.
  pub(crate) fn apply_simple_latin(self, run: &mut ooxmlsdk_fonts::ShapedRun<'_, '_>) {
    self.apply_with(run, 1.0, 0.0, |font, advance, size| {
      let pixels = advance * font.measurement_em / font.units_per_em;
      let measured = glyph_advance(glyph_advance(pixels * 16.0) / 16.0);
      ((measured * size * 4096.0 / font.measurement_em).trunc() / 4096.0) as f32
    });
  }

  fn apply_with(
    self,
    run: &mut ooxmlsdk_fonts::ShapedRun<'_, '_>,
    scale: f32,
    character_spacing_pt: f32,
    realize: impl Fn(Self, f64, f64) -> f32,
  ) {
    let size = f64::from(run.font_size_pt.0);
    if run.approximate
      || !size.is_finite()
      || size <= 0.0
      || !scale.is_finite()
      || scale <= 0.0
      || !character_spacing_pt.is_finite()
      || run
        .glyphs
        .iter()
        .any(|glyph| !glyph.x_advance_pt.is_finite())
    {
      return;
    }
    let recover_design_units = self.units_per_em / (size * f64::from(scale));
    let mut total = 0.0;
    let glyphs = run.glyphs.to_mut();
    for index in 0..glyphs.len() {
      // The shaper's authored pitch follows source clusters. Font realization
      // owns only the natural advance; keep that pitch outside its integer
      // measurement font and restore it after conversion to document units.
      let pitch =
        if index + 1 == glyphs.len() || glyphs[index].text_range != glyphs[index + 1].text_range {
          character_spacing_pt
        } else {
          0.0
        };
      let glyph = &mut glyphs[index];
      // HarfRust's untracked positions are integral design units. Recover
      // those inputs before realization, avoiding a second f32 half-tie.
      let design_advance =
        ((f64::from(glyph.x_advance_pt) - f64::from(pitch)) * recover_design_units).round();
      glyph.x_advance_pt = realize(self, design_advance, size) + pitch;
      total += glyph.x_advance_pt;
    }
    run.advance_pt = total;
  }
}

#[cfg(test)]
mod tests {
  use super::{MeasurementFont, PageCoordinates, page_coordinates};

  #[test]
  fn word_svg_playback_uses_independent_reference_axes() {
    // 198.75pt square pictures in native landscape A5 output. A 112px
    // square records 474 by 475 hundredths of a millimeter on that DC.
    let page = [595.32, 419.52];
    let [x, y, w, h] = super::svg_picture_frame(page, [32.0, 16.0]).unwrap();
    for (axis, expected) in [x, y, x + w, y + h]
      .into_iter()
      .zip([76.252, 80.258, 268.227, 266.626])
    {
      assert!((72.0 + axis * 198.75 - expected).abs() < 0.01);
    }
    let [_, _, w, h] = super::svg_picture_frame(page, [112.0; 2]).unwrap();
    assert!(w > h);
    assert!(super::svg_picture_frame([432.0, 432.0], [32.0; 2]).is_none());
  }

  #[test]
  fn folio_word_pages_retain_the_a3_reference_dc_and_their_own_viewport() {
    // Actual PDF-export EMF BitBlt source rectangle (833,3333,1667,334),
    // independently replayed against native PDF geometry. Folio uses the
    // A3 DC (7016x9921 at297x420mm), with landscape axes swapped. Its
    // rounded viewport remains5100x7800 or5101x7801, not that reference size.
    for (size, expected) in [
      ([612.0, 936.0], [99.984, 400.008, 200.064, 40.08]),
      ([936.0, 612.0], [99.984, 400.032, 200.04, 40.104]),
      ([612.1, 936.1], [99.984, 400.008, 200.088, 40.08]),
      ([936.1, 612.1], [99.984, 400.032, 200.064, 40.104]),
    ] {
      let device = page_coordinates(size[0], size[1]).unwrap();
      let (x, y, width, height) = device.map_device_rectangle((833, 3333, 1667, 334));
      for (actual, expected) in [x, y, width, height].into_iter().zip(expected) {
        assert!((actual - expected).abs() < 0.0001, "{size:?}: {actual}");
      }
      assert!(PageCoordinates::for_standard_size(size[0], size[1]).is_none());
    }
  }

  #[test]
  fn a6_word_pages_retain_the_native_reference_dc_and_rounded_viewport() {
    // Current Word PDF EMF: landscape viewport3497x2481, reference3496x2480
    // dots at148x105mm, frame14800x10500. Portrait is independently captured
    // by the standard-paper controls. These are output-device observations.
    for (size, source, expected) in [
      ([419.6, 297.7], [2006, 960], [240.792, 115.248]),
      ([297.7, 419.6], [960, 2006], [115.248, 240.792]),
    ] {
      let device = page_coordinates(size[0], size[1]).unwrap();
      let (x, y) = device.map_device_point(source[0], source[1]);
      assert!((x - expected[0]).abs() < 0.0001);
      assert!((y - expected[1]).abs() < 0.0001);
    }
    assert!(PageCoordinates::for_standard_size(297.7, 419.6).is_none());
  }

  #[test]
  fn rounded_standard_pages_retain_native_reference_device_and_viewport() {
    // Actual Word EMF/PDF controls: source page sizes in twips and integral
    // printer references. The page viewport differs from its reference DC.
    for (twips, source, expected) in [
      ([23814, 16840], [1078, 331], [129.384, 39.72]),
      ([11926, 16858], [761, 331], [91.344, 39.72]),
      ([12218, 15790], [769, 331], [92.304, 39.72]),
      ([20210, 12273], [981, 331], [117.744, 39.72]),
      ([8418, 11933], [667, 331], [80.064, 39.72]),
      ([14542, 10290], [830, 331], [99.624, 39.72]),
    ] {
      let device = page_coordinates(twips[0] as f32 / 20.0, twips[1] as f32 / 20.0).unwrap();
      let (x, y) = device.map_device_point(source[0], source[1]);
      assert!((x - expected[0]).abs() < 0.0001, "{twips:?}: {x}");
      assert!((y - expected[1]).abs() < 0.0001, "{twips:?}: {y}");
    }
    let device = page_coordinates(1190.7, 842.0).unwrap();
    let (x, y, width, height) = device.map_device_rectangle((482, 331, 596, 2));
    for (actual, expected) in [x, y, width, height]
      .into_iter()
      .zip([57.84, 39.72, 71.544, 0.24])
    {
      assert!((actual - expected).abs() < 0.0001);
    }
    // Excel's existing exact-profile policy remains independently selected.
    assert!(PageCoordinates::for_standard_size(1190.7, 842.0).is_none());
  }

  #[test]
  fn word_reference_selection_preserves_known_pages_and_unknown_custom_path() {
    for size in [
      [612.0, 792.0],
      [612.0, 1008.0],
      [595.32, 841.92],
      [841.92, 1190.52],
      [297.6, 419.52],
    ] {
      for [width, height] in [size, [size[1], size[0]]] {
        let original = PageCoordinates::for_standard_size(width, height).unwrap();
        let selected = page_coordinates(width, height).unwrap();
        for source in [[481, 331], [2459, 5141], [5000, 7000]] {
          assert_eq!(
            selected.map_device_point(source[0], source[1]),
            original.map_device_point(source[0], source[1]),
          );
        }
      }
    }
    for size in [[600.0, 800.0], [1214.55, 841.9], [f32::NAN, 842.0]] {
      assert!(page_coordinates(size[0], size[1]).is_none());
    }
  }

  #[test]
  fn word_arabic_measurement_uses_compatibility_font_and_native_ideal_units() {
    // Read-only configured Word MSLS input arrays: Traditional Arabic,
    // upem2048, average942, shaped advances799/613/500 (baa-alef/hamza/space).
    // No font bytes or SDK-generated expectations are used here.
    for (legacy, size, expected) in [
      (true, 5.0, [8212, 6307, 5140]),
      (true, 15.0, [24637, 18923, 15421]),
      (true, 19.0, [31207, 23969, 19533]),
      (false, 5.0, [8230, 6310, 5150]),
      (false, 15.0, [24690, 18930, 15450]),
    ] {
      let measurement = MeasurementFont::from_metrics(2048, 942, legacy, 103).unwrap();
      assert_eq!(
        [799.0, 613.0, 500.0]
          .map(|advance| (measurement.advance_pt(advance, size) * 4096.0) as i32),
        expected,
        "legacy {legacy}, size {size}"
      );
    }
    let legacy = MeasurementFont::from_metrics(2048, 942, true, 100).unwrap();
    let modern = MeasurementFont::from_metrics(2048, 942, false, 100).unwrap();
    assert_eq!(legacy.advance_pt(500.0, 15.0) * 4096.0, 14991.0);
    assert_eq!(modern.advance_pt(500.0, 15.0) * 4096.0, 15000.0);

    // Native Traditional Arabic cursive attachment: the placement API
    // returns -6.024966 measurement pixels, converted to -5, not -6.
    // The 13/15pt printer equivalents -0.6454687/-0.74527144 become zero.
    let legacy = MeasurementFont::from_metrics(2048, 942, true, 103).unwrap();
    assert_eq!(legacy.advance_pt(-12.0, 13.0) * 4096.0, -266.0);
    assert_eq!(legacy.advance_pt(-12.0, 15.0) * 4096.0, -307.0);
    assert_eq!(super::glyph_advance(-6.024966), -5.0);
    assert_eq!(super::glyph_advance(-0.6454687), 0.0);
    assert_eq!(super::glyph_advance(-0.74527144), 0.0);
  }
}
