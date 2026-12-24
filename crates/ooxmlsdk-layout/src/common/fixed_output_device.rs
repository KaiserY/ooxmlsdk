//! Office fixed-output paint replays a 600-DPI EMF at 3000 DPI.
//!
//! Native Word and Excel EnumEnhMetaFile/GetWorldTransform/LPtoDP captures
//! establish the exclusive EMF frame, FLOAT arithmetic and POINTFIX rounding.
//! This conversion belongs to paint output; it does not change source layout,
//! printer-font realization, font advances or pagination.

#[cfg(test)]
use crate::model::PageSetup;

pub(super) const SOURCE_DPI: f64 = 600.0;
const OUTPUT_DPI: f64 = 3000.0;

/// Excel links consecutive DELs together when a linked control borders
/// the run. Layout sees the complete cell. Rasterization sees only the
/// resulting text operation after the first DEL splits it.
pub fn excel_del_linking(text: &str) -> impl FnMut(usize) -> bool + '_ {
  let linked = |byte: &u8| matches!(byte, 1..=8 | 14..=27);
  excel_control_runs(text, 0x7f, move |left, right| {
    left.as_bytes().last().is_some_and(linked) || right.as_bytes().first().is_some_and(linked)
  })
}

// Excel resolves adjacent DELs or form feeds as one run. Cache its
// classification so sequential glyph lookups stay linear.
pub(crate) fn excel_control_runs<'a, T: Copy + Default + 'a>(
  text: &'a str,
  control: u8,
  classify: impl Fn(&str, &str) -> T + 'a,
) -> impl FnMut(usize) -> T + 'a {
  debug_assert!(control.is_ascii_control());
  let bytes = text.as_bytes();
  let mut run = 0..0;
  let mut result = T::default();
  move |offset| {
    if bytes.get(offset) != Some(&control) {
      return T::default();
    }
    if !run.contains(&offset) {
      let left = bytes[..offset].iter().rposition(|&b| b != control);
      let right = offset
        + bytes[offset..]
          .iter()
          .take_while(|&&b| b == control)
          .count();
      run = left.map_or(0, |i| i + 1)..right;
      result = classify(&text[..run.start], &text[run.end..]);
    }
    result
  }
}

const A4_REFERENCE: ([i32; 2], [i32; 2]) = ([4961, 7016], [210, 297]);

// Reference DC sizes from the configured Office printer, in portrait order.
pub(super) const STANDARD_REFERENCES: [([i32; 2], [i32; 2]); 7] = [
  ([5100, 6600], [216, 279]),
  ([5100, 8400], [216, 356]),
  ([7016, 9921], [297, 420]),
  A4_REFERENCE,
  ([3496, 4961], [148, 210]),
  ([2480, 3496], [105, 148]),
  ([4299, 6071], [182, 257]),
];

#[derive(Clone, Copy, Debug)]
struct Axis {
  scale: f32,
}

/// One EMF text origin before the final 3000-DPI device rounding.
#[derive(Clone, Copy)]
pub struct TextAxisOrigin {
  axis: Axis,
  fixed: f64,
  device: f64,
}

impl TextAxisOrigin {
  fn length_in_output_dots(self, points: f32) -> f64 {
    let length = self
      .axis
      .pointfix((f64::from(points) * SOURCE_DPI / 72.0) as f32);
    Axis::device_integer(self.fixed + length) - self.device
  }

  pub fn glyph_advance(self, points: f32) -> f32 {
    // Native text-array accumulation uses the FLOAT device-to-inch and
    // inch-to-point conversions separately. One ULP can move a TJ boundary.
    output_dots_to_paint_points(self.length_in_output_dots(points))
  }
}

fn output_dots_to_paint_points(dots: f64) -> f32 {
  dots as f32 / OUTPUT_DPI as f32 * 72.0
}

impl Axis {
  fn frame(viewport_dots: i32, reference_dots: i32, reference_mm: i32) -> f32 {
    ((f64::from(viewport_dots) - 1.0) * 100.0 * f64::from(reference_mm) / f64::from(reference_dots))
      .round() as f32
  }

  fn new(viewport_dots: i32, reference_dots: i32, reference_mm: i32) -> Self {
    let frame = Self::frame(viewport_dots, reference_dots, reference_mm);
    // Preserve Windows' separate FLOAT divisions and multiplication. Computing
    // the equivalent ratio in f64 changes the A4 vertical matrix by two ULPs,
    // and changes an observed 31-output-dot border into a 30-dot border.
    let frame_ratio = (viewport_dots * 5) as f32 / frame;
    let reference_pitch = (reference_mm as f32 * 100.0) / reference_dots as f32;
    Self {
      scale: frame_ratio * reference_pitch,
    }
  }

  fn pointfix(self, source_dots: f32) -> f64 {
    let mapped = source_dots * self.scale;
    (f64::from(mapped) * 16.0).round()
  }

  fn device_integer(fixed: f64) -> f64 {
    // Keep GDI's POINTFIX-to-integer rounding, including negative ties.
    ((fixed + 8.0) / 16.0).floor()
  }

  fn output_dots(self, source_dots: f32) -> f64 {
    Self::device_integer(self.pointfix(source_dots))
  }

  fn text_origin(self, points: f32) -> TextAxisOrigin {
    let fixed = self.pointfix((f64::from(points) * SOURCE_DPI / 72.0) as f32);
    TextAxisOrigin {
      axis: self,
      fixed,
      device: Self::device_integer(fixed),
    }
  }

  fn map_source(self, source_dots: f32) -> f32 {
    (self.output_dots(source_dots) * 72.0 / OUTPUT_DPI) as f32
  }

  fn bitmap_point(self, source_dots: i64) -> f32 {
    // Native bitmap replay divides the device coordinate by its DPI before
    // multiplying by 72, both in FLOAT. Widening or replacing the division
    // with a precomputed scale can change the eventual bitmap allocation.
    output_dots_to_paint_points(self.output_dots(source_dots as f32))
  }

  fn map_points(self, points: f32) -> f32 {
    self.map_source((f64::from(points) * SOURCE_DPI / 72.0) as f32)
  }
}

#[derive(Clone, Copy, Debug)]
pub struct PageCoordinates {
  x: Axis,
  y: Axis,
}

impl PageCoordinates {
  pub(super) fn from_reference(
    viewport: [i32; 2],
    reference_dots: [i32; 2],
    reference_mm: [i32; 2],
  ) -> Self {
    Self {
      x: Axis::new(viewport[0], reference_dots[0], reference_mm[0]),
      y: Axis::new(viewport[1], reference_dots[1], reference_mm[1]),
    }
  }

  /// PowerPoint records slides on the configured portrait A4 reference DC.
  /// The viewport follows the slide size in printer dots even for landscape
  /// slides and custom paper. The reference device and millimeters come from
  /// the PowerPoint EMF header, independently of the presentation dimensions.
  pub fn for_powerpoint_slide(width_pt: f32, height_pt: f32) -> Option<Self> {
    Self::for_a4_reference_viewport(width_pt, height_pt)
  }

  /// A recorded scene's viewport can have different dimensions from its
  /// portrait A4 reference device.
  pub(crate) fn for_a4_reference_viewport(width_pt: f32, height_pt: f32) -> Option<Self> {
    let viewport =
      [width_pt, height_pt].map(|pt| (f64::from(pt) * SOURCE_DPI / 72.0).round() as i32);
    viewport
      .iter()
      .all(|&dots| (2..=i32::MAX / 5).contains(&dots))
      .then(|| Self::from_reference(viewport, A4_REFERENCE.0, A4_REFERENCE.1))
  }

  /// Recover the physical size from the EMF frame in hundredths of a
  /// millimeter. The exclusive frame leaves one device sample to restore.
  pub(crate) fn a4_recorded_extent(size: [f32; 2]) -> [f32; 2] {
    let (dots, mm) = A4_REFERENCE;
    std::array::from_fn(|i| {
      let viewport = (f64::from(size[i]) * SOURCE_DPI / 72.0).round() as i32;
      let frame = Axis::frame(viewport, dots[i], mm[i]);
      (frame * dots[i] as f32 / (100 * mm[i]) as f32 + 1.0) * (72.0 / SOURCE_DPI) as f32
    })
  }

  pub fn for_standard_size(width_pt: f32, height_pt: f32) -> Option<Self> {
    let viewport =
      [width_pt, height_pt].map(|pt| (f64::from(pt) * SOURCE_DPI / 72.0).round() as i32);
    // Reference DC sizes from the configured Office printer: Letter, Legal,
    // A3, A4, A5, A6 and JIS B5, in either orientation. Only select a profile when
    // the actual page has its device extent. Other/custom paper keeps its
    // existing paint path until its reference-DC selection is established;
    // deriving a reference DC from arbitrary page millimeters is incorrect.
    for (dots, mm) in STANDARD_REFERENCES {
      for (dots, mm) in [(dots, mm), ([dots[1], dots[0]], [mm[1], mm[0]])] {
        if viewport == dots {
          return Some(Self::from_reference(viewport, dots, mm));
        }
      }
    }
    None
  }

  /// Replay an integral source printer reference without a point round trip.
  pub fn map_device_point(&self, x: i64, y: i64) -> (f32, f32) {
    (self.x.map_source(x as f32), self.y.map_source(y as f32))
  }

  /// Map a paint origin through the final PDF device transform. Source layout
  /// coordinates remain independent: this does not guess their earlier
  /// integer-device quantization or change font size, advances or line flow.
  pub fn map_point(&self, x: f32, y: f32) -> (f32, f32) {
    (self.x.map_points(x), self.y.map_points(y))
  }

  /// PowerPoint realizes a PDF font height between two vertical device
  /// points. The same source font can gain one output dot on a later line.
  pub fn map_font_height_at_baseline(&self, baseline: f32, height: f32) -> f32 {
    // The font vector and text origin enter device space independently.
    // Add their 28.4 values before converting the two ends to device dots.
    (self.y.text_origin(baseline).length_in_output_dots(height) * 72.0 / OUTPUT_DPI) as f32
  }

  /// PowerPoint replays each horizontal glyph advance at the run's initial
  /// origin. A sub-dot translation can therefore change TJ or Tc even when
  /// the PDF text matrix and font size serialize to the same values.
  pub fn horizontal_text_origin(&self, x: f32) -> TextAxisOrigin {
    self.x.text_origin(x)
  }

  pub fn map_rectangle(&self, rect: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let (x, y, width, height) = rect;
    let left = self.x.map_points(x);
    let top = self.y.map_points(y);
    let right = self.x.map_points(x + width);
    let bottom = self.y.map_points(y + height);
    (left, top, right - left, bottom - top)
  }

  /// Replay integral printer endpoints without a point-coordinate round trip.
  pub fn map_device_rectangle(&self, rect: (i64, i64, i64, i64)) -> (f32, f32, f32, f32) {
    let (x, y, width, height) = rect;
    let left = self.x.map_source(x as f32);
    let top = self.y.map_source(y as f32);
    let right = self.x.map_source((x + width) as f32);
    let bottom = self.y.map_source((y + height) as f32);
    (left, top, right - left, bottom - top)
  }

  /// Preserve the FLOAT endpoint conversion used to allocate a replayed bitmap.
  /// This is distinct from the point conversion for vector paint.
  pub fn map_device_bitmap_rectangle(&self, rect: (i64, i64, i64, i64)) -> (f32, f32, f32, f32) {
    let (x, y, width, height) = rect;
    let left = self.x.bitmap_point(x);
    let top = self.y.bitmap_point(y);
    let right = self.x.bitmap_point(x + width);
    let bottom = self.y.bitmap_point(y + height);
    (left, top, right - left, bottom - top)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn excel_del_linking_respects_the_printer_operation_boundary() {
    let cell = "A\x07\x7fB\x02\x7f中";
    assert!(excel_del_linking(cell)(2));
    let mut operation = excel_del_linking(&cell[2..]);
    assert!(!operation(0));
    assert!(operation(3));
    let mut repeated = excel_del_linking("\x7f\x7f\x7f\x15");
    assert!(repeated(0) && repeated(1) && repeated(2));
    assert!(!excel_del_linking("\x1c\x7f\x0b")(1));
  }

  #[test]
  fn powerpoint_replays_each_glyph_advance_at_the_run_origin() {
    let slide = PageCoordinates::for_powerpoint_slide(720.0, 540.0).unwrap();
    for (x, expected) in [
      (204.170, [9.984, 13.344, 20.064, 22.224]),
      (204.175, [9.960, 13.320, 20.040, 22.200]),
      (204.240, [9.960, 13.320, 20.064, 22.224]),
    ] {
      let origin = slide.horizontal_text_origin(x);
      for (dots, mapped) in [83.0, 111.0, 167.0, 185.0].into_iter().zip(expected) {
        assert!((origin.glyph_advance(dots * 0.12) - mapped).abs() < 0.0001);
      }
    }
    // First advance of "Antonio Vives". The extra ULP from a single f64
    // conversion suppresses Office's three-unit adjustment after "An".
    let origin = slide.horizontal_text_origin(288.1725);
    assert_eq!(origin.glyph_advance(17.28), 720.0_f32 / 3000.0 * 72.0);
  }

  #[test]
  fn powerpoint_replays_the_font_height_at_each_baseline() {
    let slide = PageCoordinates::for_powerpoint_slide(720.0, 540.0).unwrap();
    // A 32 pt Times New Roman run at two positions in the same native PDF.
    assert!((slide.map_font_height_at_baseline(27.12, 32.04) - 32.064).abs() < 0.0001);
    assert!((slide.map_font_height_at_baseline(186.745, 32.04) - 32.04).abs() < 0.0001);
    // The separate 267-printer-dot font vector reaches the next output dot
    // on the wrapped body line of 45541_Footer slide 5.
    assert!((slide.map_font_height_at_baseline(436.345, 32.04) - 32.064).abs() < 0.0001);
    assert_eq!(slide.map_point(61.25, 186.745), (61.272, 186.792));
  }

  #[test]
  fn word_bitmap_replay_preserves_native_float_endpoint_subtraction() {
    let device = PageCoordinates::for_standard_size(612.0, 792.0).unwrap();
    // Native Word's 600-DPI corner is replayed at (3291,4336)..(3416,4461)
    // in the 3000-DPI output DC. MSO's observed FLOAT endpoints, before PDF
    // decimal serialization, leave both extents just below three points.
    let (left, top, width, height) = device.map_device_bitmap_rectangle((658, 867, 25, 25));
    assert_eq!(left, 3291.0_f32 / 3000.0 * 72.0);
    assert_eq!(top, 4336.0_f32 / 3000.0 * 72.0);
    assert_eq!(width.to_bits(), 0x403f_ffe0);
    assert_eq!(height.to_bits(), 0x403f_ffe0);
  }

  #[test]
  fn word_text_device_matches_native_emf_run_origins() {
    let device = PageCoordinates::for_standard_size(595.32, 841.92).unwrap();
    // Actual EMR_EXTTEXTOUTW references and PDF text matrices, independently
    // replayed across 1,105 ordinary runs. PDF decimal serialization is a
    // later boundary; retain the exact 3000-DPI point here.
    for (source, expected) in [
      ([2459.0, 628.0], [295.128, 75.36]),
      ([794.0, 856.0], [95.304, 102.744]),
      ([1213.0, 856.0], [145.584, 102.744]),
    ] {
      let actual = device.map_point(source[0] * 0.12, source[1] * 0.12);
      assert!((actual.0 - expected[0]).abs() < 0.00005);
      assert!((actual.1 - expected[1]).abs() < 0.00005);
    }
  }

  #[test]
  fn table_device_matches_native_float_matrix_and_endpoint_phase() {
    let x = Axis::new(4961, 4961, 210);
    let y = Axis::new(7016, 7016, 297);
    assert_eq!(x.scale, 5.0009527_f32);
    assert_eq!(y.scale, 5.000674_f32);
    // Actual Windows LPtoDP: the endpoints of this six-source-dot border
    // are 25,708 and 25,739, rather than an independently rounded width30.
    assert!((y.map_source(5141.0) - 616.992).abs() < 0.0001);
    assert!((y.map_source(5147.0) - y.map_source(5141.0) - 0.744).abs() < 0.0001);
    assert!((x.map_source(725.0) - 87.024).abs() < 0.00001);
  }

  #[test]
  fn table_device_custom_frame_retains_reference_device_pitch() {
    // A 600x800pt native control uses a Letter DC, not the page's own mm.
    let x = Axis::new(5000, 5100, 216);
    let y = Axis::new(6667, 6600, 279);
    assert_eq!(x.scale, 5.001056_f32);
    assert_eq!(y.scale, 5.00075_f32);
  }

  #[test]
  fn table_device_standard_profile_rotates_both_reference_axes() {
    let portrait = PageCoordinates::for_standard_size(
      PageSetup::default().width_pt,
      PageSetup::default().height_pt,
    )
    .unwrap();
    let mut setup = PageSetup::default();
    std::mem::swap(&mut setup.width_pt, &mut setup.height_pt);
    let landscape = PageCoordinates::for_standard_size(setup.width_pt, setup.height_pt).unwrap();
    assert_eq!(portrait.x.scale, landscape.y.scale);
    assert_eq!(portrait.y.scale, landscape.x.scale);
    setup.width_pt = 600.0;
    setup.height_pt = 800.0;
    assert!(PageCoordinates::for_standard_size(setup.width_pt, setup.height_pt).is_none());
  }
}
