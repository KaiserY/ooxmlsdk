//! Word's integer line metrics and positioned printer baseline.
use crate::common;

const IDEAL: f64 = 4096.0;
const SOURCE_DPI: i64 = 294_912;
const TARGET_DPI: i64 = 600;

fn mul_div(value: i64, multiplier: i64, divisor: i64) -> i64 {
  value.signum() * ((value.abs() * multiplier + divisor / 2) / divisor)
}

fn device(value: i64) -> i64 {
  mul_div(value, TARGET_DPI, SOURCE_DPI)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Line {
  height: i64,
  before: i64,
  after: i64,
  ascent: i64,
  descent: i64,
}

fn fit(height: i64, below: i64, before: i64, after: i64) -> Line {
  let mut line = Line {
    height: device(height),
    before: device(before),
    after: device(after),
    ascent: device(height - before - below),
    descent: device(below - after),
  };
  let mut remainder = line.height - line.before - line.after - line.ascent - line.descent;
  // Word realizes the individual components, then distributes their rounding
  // residue. Native WWLIB 34144 / 2f8200 observations distinguish the order:
  // shrink trailing spacing, leading spacing, then the font component with
  // the larger round-trip excess. Growth starts with ascent, then descent.
  let shrink_font = |line: &mut Line| {
    let restore = |value| mul_div(value, SOURCE_DPI, TARGET_DPI);
    if line.descent > 0 && restore(line.descent) - below >= restore(line.ascent) + below - height {
      line.descent -= 1;
    } else {
      line.ascent -= 1;
    }
  };
  if remainder > 0 {
    line.ascent += 1;
    remainder -= 1;
    if remainder > 0 {
      line.descent += 1;
      remainder -= 1;
    }
    line.ascent += remainder;
  } else if remainder < 0 {
    if line.after > 0 {
      line.after -= 1;
    } else if line.before > 0 {
      line.before -= 1;
    } else {
      shrink_font(&mut line);
    }
    remainder += 1;
    if remainder < 0 {
      if line.before > 0 {
        line.before -= 1;
      } else if line.after > 0 {
        line.after -= 1;
      } else {
        shrink_font(&mut line);
      }
      remainder += 1;
    }
    // The independent nearest conversions above differ by at most two cells;
    // retain the native order for a larger imposed compression as well.
    if remainder < 0 {
      for value in [
        &mut line.after,
        &mut line.before,
        &mut line.descent,
        &mut line.ascent,
      ] {
        let consumed = (*value).min(-remainder);
        *value -= consumed;
        remainder += consumed;
      }
    }
  }
  line
}

fn ideal(value: f64) -> Option<i64> {
  let units = (value * IDEAL).round();
  (units.is_finite() && units.abs() <= f64::from(i32::MAX)).then_some(units as i64)
}

struct PositionedLine {
  line: Line,
  bottom: i64,
  height: i64,
  below: i64,
  ideal_bottom: i64,
  ideal_height: i64,
  ideal_below: i64,
  ideal_before: i64,
  ideal_after: i64,
}

fn position(metrics: common::WordprocessingLineMetrics, origin_y: f32) -> Option<PositionedLine> {
  let height = ideal(f64::from(metrics.height_pt))?;
  let below = ideal(f64::from(metrics.baseline_from_bottom_pt))?;
  let before = ideal(f64::from(metrics.spacing_before_pt))?;
  let after = ideal(f64::from(metrics.spacing_after_pt))?;
  if [before, after, height - before - below, below - after]
    .into_iter()
    .any(|v| v < 0)
  {
    return None;
  }
  let bottom = ideal(f64::from(origin_y) + f64::from(metrics.bottom_offset_pt))?;
  let line = fit(height, below, before, after);
  // At paint Word measures the actual line interval by converting both ends.
  // Its height correction changes the distance below the baseline, capped by
  // the remaining trailing spacing (WWLIB bd72b4), before subtracting that
  // distance from the independently converted absolute bottom (267e95).
  let positioned_height = device(bottom) - device(bottom - height);
  let adjusted_below =
    line.descent + line.after + (positioned_height - line.height).max(-line.after);
  Some(PositionedLine {
    line,
    bottom: device(bottom),
    height: positioned_height,
    below: adjusted_below,
    ideal_bottom: bottom,
    ideal_height: height,
    ideal_below: below,
    ideal_before: before,
    ideal_after: after,
  })
}

/// A WPS scene stores the local line origin relative to the ideal baseline.
/// Recover that origin before balancing the printer ascent. The first line
/// also sets the upper clipping edge of the complete orthographic surface.
pub(crate) fn scene_line(
  metrics: common::WordprocessingLineMetrics,
  origin_y: f32,
) -> Option<(i64, f32)> {
  let line = position(metrics, origin_y)?;
  let top =
    device(line.ideal_bottom - line.ideal_below) - device(line.ideal_height - line.ideal_below);
  let baseline = top + line.line.before + line.line.ascent;
  Some((top, (baseline as f64 * 72.0 / TARGET_DPI as f64) as f32))
}

pub fn realize(metrics: common::WordprocessingLineMetrics, origin_y: f32) -> Option<f32> {
  let line = position(metrics, origin_y)?;
  Some(((line.bottom - line.below) as f64 * 72.0 / TARGET_DPI as f64) as f32)
}

/// Realize an enclosing paragraph box from the same completed line as its text.
/// Native Word metric/PatBlt observations retain balanced upper/lower spacing,
/// then add local enclosure distances (including Auto-line leading) separately.
pub fn frame(
  metrics: common::WordprocessingLineMetrics,
  origin_y: f32,
  bounds: (f32, f32),
) -> Option<(f32, f32)> {
  let line = position(metrics, origin_y)?;
  let local_top =
    ideal(f64::from(bounds.0))? - (line.ideal_bottom - line.ideal_height + line.ideal_before);
  let local_bottom = ideal(f64::from(bounds.1))? - (line.ideal_bottom - line.ideal_after);
  let top = line.bottom - line.height + line.line.before + device(local_top);
  let bottom = line.bottom - line.line.after + device(local_bottom);
  (bottom >= top).then_some((
    (top as f64 * 72.0 / TARGET_DPI as f64) as f32,
    (bottom as f64 * 72.0 / TARGET_DPI as f64) as f32,
  ))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn bordered_line_frame_reuses_balanced_components_and_local_leading() {
    // Native first-page Times8 single/double-shadow boxes. Source frame top
    // is72pt; font/BRC components remain independent before device rounding.
    // Auto2 extends the enclosure by its separately realized lower leading.
    for (height, below, before, after, origin, logical_height, expected) in [
      (52016, 14256, 7168, 7168, 73.75, 37680, (615, 691)),
      (82736, 29616, 22528, 22528, 77.5, 37680, (646, 722)),
      (89696, 51936, 7168, 44848, 73.75, 75360, (615, 768)),
    ] {
      let metrics = common::WordprocessingLineMetrics {
        frame_origin_offset_x_pt: 0.0,
        frame_width_pt: 0.0,
        alignment: None,
        bottom_offset_pt: (height - before) as f32 / 4096.0,
        height_pt: height as f32 / 4096.0,
        baseline_from_bottom_pt: below as f32 / 4096.0,
        spacing_before_pt: before as f32 / 4096.0,
        spacing_after_pt: after as f32 / 4096.0,
      };
      assert_eq!(
        frame(
          metrics,
          origin,
          (origin, origin + logical_height as f32 / 4096.0)
        ),
        Some((
          (expected.0 as f64 * 72.0 / 600.0) as f32,
          (expected.1 as f64 * 72.0 / 600.0) as f32
        )),
      );
    }
  }

  #[test]
  fn word_line_metric_components_match_native_controls() {
    // Native Word readbacks: Times New Roman, Arial and Calibri, four sizes,
    // five independent paragraph-margin pairs, and 120/192/240/360/480 spacing.
    // Inputs use Word's 1/4096pt reference device; expectations are 600-DPI cells.
    for (input, expected) in [
      ([21195, 3906, 0, 0], [43, 0, 0, 35, 8]),
      ([21195, 3987, 0, 0], [43, 0, 0, 35, 8]),
      ([22500, 4950, 0, 0], [46, 0, 0, 36, 10]),
      ([28465, 5413, 0, 205], [58, 0, 0, 47, 11]),
      ([28465, 5521, 0, 205], [58, 0, 0, 47, 11]),
      ([30205, 6805, 0, 205], [61, 0, 0, 48, 13]),
      ([33278, 11893, 4096, 7987], [68, 8, 16, 36, 8]),
      ([33278, 11974, 4096, 7987], [68, 8, 16, 36, 8]),
      ([34583, 12937, 4096, 7987], [70, 8, 16, 36, 10]),
      ([39114, 8378, 0, 1434], [80, 0, 3, 63, 14]),
      ([39114, 8522, 0, 1434], [80, 0, 3, 63, 14]),
      ([41434, 10234, 0, 1434], [84, 0, 3, 63, 18]),
      ([42390, 7812, 0, 0], [86, 0, 0, 70, 16]),
      ([42390, 7974, 0, 0], [86, 0, 0, 70, 16]),
      ([42595, 8017, 0, 205], [87, 0, 0, 71, 16]),
      ([42595, 8179, 0, 205], [87, 0, 0, 71, 16]),
      ([43824, 9246, 0, 1434], [89, 0, 3, 70, 16]),
      ([43824, 9408, 0, 1434], [89, 0, 3, 70, 16]),
      ([45000, 9900, 0, 0], [92, 0, 0, 72, 20]),
      ([45205, 10105, 0, 205], [92, 0, 0, 72, 20]),
      ([45216, 8333, 0, 0], [92, 0, 0, 75, 17]),
      ([45216, 8506, 0, 0], [92, 0, 0, 75, 17]),
      ([46434, 11334, 0, 1434], [94, 0, 3, 71, 20]),
      ([48000, 10560, 0, 0], [98, 0, 0, 77, 21]),
      ([54473, 15799, 4096, 7987], [111, 8, 16, 71, 16]),
      ([54473, 15961, 4096, 7987], [111, 8, 16, 71, 16]),
      ([56520, 10416, 0, 0], [115, 0, 0, 94, 21]),
      ([56520, 10632, 0, 0], [115, 0, 0, 93, 22]),
      ([56725, 10621, 0, 205], [115, 0, 0, 94, 21]),
      ([56725, 10837, 0, 205], [115, 0, 0, 93, 22]),
      ([57083, 17887, 4096, 7987], [116, 8, 16, 72, 20]),
      ([57299, 16320, 4096, 7987], [117, 8, 16, 76, 17]),
      ([57299, 16493, 4096, 7987], [117, 8, 16, 76, 17]),
      ([57954, 11850, 0, 1434], [118, 0, 3, 94, 21]),
      ([57954, 12066, 0, 1434], [118, 0, 3, 93, 22]),
      ([60000, 13200, 0, 0], [122, 0, 0, 95, 27]),
      ([60083, 18547, 4096, 7987], [122, 8, 16, 77, 21]),
      ([60205, 13405, 0, 205], [122, 0, 0, 95, 27]),
      ([60493, 11315, 0, 205], [123, 0, 0, 100, 23]),
      ([60493, 11546, 0, 205], [123, 0, 0, 100, 23]),
      ([61434, 14634, 0, 1434], [125, 0, 3, 95, 27]),
      ([64205, 14285, 0, 205], [131, 0, 0, 102, 29]),
      ([65019, 30441, 0, 22629], [132, 0, 46, 70, 16]),
      ([65019, 30603, 0, 22629], [132, 0, 46, 70, 16]),
      ([68603, 18403, 4096, 7987], [140, 8, 16, 95, 21]),
      ([68603, 18619, 4096, 7987], [140, 8, 16, 94, 22]),
      ([68934, 33834, 0, 23934], [140, 0, 49, 71, 20]),
      ([70776, 24682, 18432, 18432], [144, 38, 37, 56, 13]),
      ([70776, 24811, 18432, 18432], [144, 38, 37, 56, 13]),
      ([72083, 21187, 4096, 7987], [147, 8, 16, 96, 27]),
      ([72864, 26352, 18432, 18432], [148, 38, 37, 57, 16]),
      ([74952, 10632, 18432, 0], [152, 37, 0, 93, 22]),
      ([74952, 29064, 0, 18432], [152, 0, 37, 93, 22]),
      ([75360, 13888, 0, 0], [153, 0, 0, 125, 28]),
      ([75360, 14176, 0, 0], [153, 0, 0, 124, 29]),
      ([75565, 14093, 0, 205], [154, 0, 0, 126, 28]),
      ([75565, 14381, 0, 205], [154, 0, 0, 125, 29]),
      ([76794, 15322, 0, 1434], [156, 0, 3, 125, 28]),
      ([76794, 15610, 0, 1434], [156, 0, 3, 124, 29]),
      ([79254, 26244, 18432, 18432], [161, 38, 37, 70, 16]),
      ([79254, 26406, 18432, 18432], [161, 38, 37, 70, 16]),
      ([80000, 17600, 0, 0], [163, 0, 0, 127, 36]),
      ([80205, 17805, 0, 205], [163, 0, 0, 127, 36]),
      ([81434, 19034, 0, 1434], [166, 0, 3, 127, 36]),
      ([81864, 28332, 18432, 18432], [167, 38, 38, 71, 20]),
      ([84985, 50407, 0, 42595], [173, 0, 87, 70, 16]),
      ([84985, 50569, 0, 42595], [173, 0, 87, 70, 16]),
      ([87443, 21875, 4096, 7987], [178, 8, 16, 126, 28]),
      ([87443, 22163, 4096, 7987], [178, 8, 16, 125, 29]),
      ([90205, 55105, 0, 45205], [184, 0, 92, 72, 20]),
      ([91866, 18100, 0, 1434], [187, 0, 3, 150, 34]),
      ([91866, 18445, 0, 1434], [187, 0, 3, 149, 35]),
      ([92083, 25587, 4096, 7987], [187, 8, 16, 127, 36]),
      ([93384, 28848, 18432, 18432], [190, 38, 37, 94, 21]),
      ([93384, 29064, 18432, 18432], [190, 38, 37, 93, 22]),
      ([96864, 31632, 18432, 18432], [197, 38, 37, 95, 27]),
      ([97434, 22554, 0, 1434], [198, 0, 3, 152, 43]),
      ([104210, 61310, 0, 49210], [212, 0, 100, 87, 25]),
      ([112224, 32320, 18432, 18432], [228, 38, 37, 125, 28]),
      ([112224, 32608, 18432, 18432], [228, 38, 37, 124, 29]),
      ([113040, 20832, 0, 0], [230, 0, 0, 188, 42]),
      ([113040, 21264, 0, 0], [230, 0, 0, 187, 43]),
      ([113040, 51568, 0, 37680], [230, 0, 77, 125, 28]),
      ([113040, 51856, 0, 37680], [230, 0, 77, 124, 29]),
      ([113245, 21037, 0, 205], [230, 0, 0, 188, 42]),
      ([113245, 21469, 0, 205], [230, 0, 0, 187, 43]),
      ([114474, 22266, 0, 1434], [233, 0, 3, 188, 42]),
      ([114474, 22698, 0, 1434], [233, 0, 3, 187, 43]),
      ([114474, 68370, 0, 57954], [233, 0, 118, 94, 21]),
      ([114474, 68586, 0, 57954], [233, 0, 118, 93, 22]),
      ([116864, 36032, 18432, 18432], [238, 38, 37, 127, 36]),
      ([120000, 26400, 0, 0], [244, 0, 0, 190, 54]),
      ([120000, 57600, 0, 40000], [244, 0, 81, 127, 36]),
      ([120205, 26605, 0, 205], [245, 0, 0, 191, 54]),
      ([121434, 27834, 0, 1434], [247, 0, 3, 190, 54]),
      ([121434, 74634, 0, 61434], [247, 0, 125, 95, 27]),
      ([121644, 57108, 18432, 46692], [247, 38, 94, 94, 21]),
      ([121644, 57324, 18432, 46692], [247, 38, 94, 93, 22]),
      ([125123, 28819, 4096, 7987], [255, 8, 16, 189, 42]),
      ([125123, 29251, 4096, 7987], [255, 8, 16, 188, 43]),
      ([125123, 59555, 4096, 45667], [255, 8, 93, 126, 28]),
      ([125123, 59843, 4096, 45667], [255, 8, 93, 125, 29]),
      ([126864, 61632, 18432, 48432], [258, 38, 98, 95, 27]),
      ([127624, 66440, 0, 52264], [260, 0, 106, 125, 29]),
      ([132083, 34387, 4096, 7987], [269, 8, 16, 191, 54]),
      ([132083, 65587, 4096, 47987], [269, 8, 98, 127, 36]),
      ([149904, 39264, 18432, 18432], [305, 38, 37, 188, 42]),
      ([149904, 39696, 18432, 18432], [305, 38, 37, 187, 43]),
      ([156864, 44832, 18432, 18432], [319, 38, 37, 190, 54]),
      ([169765, 77557, 0, 56725], [345, 0, 115, 188, 42]),
      ([169765, 77989, 0, 56725], [345, 0, 115, 187, 43]),
      ([180205, 86605, 0, 60205], [367, 0, 122, 191, 54]),
      ([187584, 107680, 18432, 93792], [382, 38, 191, 125, 28]),
      ([187584, 107968, 18432, 93792], [382, 38, 191, 124, 29]),
      ([196864, 116032, 18432, 98432], [401, 38, 200, 127, 36]),
      ([226080, 133872, 0, 113040], [460, 0, 230, 188, 42]),
      ([226080, 134304, 0, 113040], [460, 0, 230, 187, 43]),
      ([238163, 141859, 4096, 121027], [485, 8, 246, 189, 42]),
      ([238163, 142291, 4096, 121027], [485, 8, 246, 188, 43]),
      ([240000, 146400, 0, 120000], [488, 0, 244, 190, 54]),
      ([252083, 154387, 4096, 127987], [513, 8, 260, 191, 54]),
      ([288363, 101945, 0, 37613], [587, 0, 77, 379, 131]),
      ([646335, 459917, 0, 395585], [1315, 0, 805, 379, 131]),
    ] {
      let line = fit(input[0], input[1], input[2], input[3]);
      assert_eq!(
        [
          line.height,
          line.before,
          line.after,
          line.ascent,
          line.descent
        ],
        expected,
        "{input:?}"
      );
    }
  }

  #[test]
  fn word_line_positioned_baselines_match_native_origins() {
    // The same metric tuple can produce different baseline offsets when a
    // line is translated across the device grid. These native positions
    // distinguish complete-endpoint conversion from snapping the baseline.
    for (bottom, height, below, before, after, expected) in [
      (359867, 127624, 66440, 0, 52264, 597),
      (649399, 93384, 29064, 18432, 18432, 1262),
      (1611499, 74952, 10632, 18432, 0, 3256),
      (2694019, 93384, 29064, 18432, 18432, 5422),
      (841699, 93384, 29064, 18432, 18432, 1653),
      (1962307, 93384, 29064, 18432, 18432, 3933),
      (3111175, 93384, 29064, 18432, 18432, 6271),
      (1233667, 93384, 29064, 18432, 18432, 2451),
      (2242459, 74952, 29064, 0, 18432, 4503),
      (506251, 93384, 29064, 18432, 18432, 971),
      (1551907, 74952, 10632, 18432, 0, 3135),
      (2719207, 93384, 29064, 18432, 18432, 5473),
      (898219, 93384, 29064, 18432, 18432, 1768),
      (1905787, 93384, 29064, 18432, 18432, 3818),
      (2971099, 93384, 29064, 18432, 18432, 5986),
      (1178371, 93384, 29064, 18432, 18432, 2338),
      (2243683, 74952, 29064, 0, 18432, 4505),
      (449731, 93384, 29064, 18432, 18432, 856),
      (1598599, 93384, 29064, 18432, 18432, 3193),
      (2635651, 74952, 29064, 0, 18432, 5303),
      (871183, 93384, 29064, 18432, 18432, 1713),
      (1908235, 93384, 29064, 18432, 18432, 3823),
      (2972323, 74952, 29064, 0, 18432, 5988),
      (1178371, 93384, 29064, 18432, 18432, 2338),
      (2298979, 93384, 29064, 18432, 18432, 4618),
      (394435, 74952, 29064, 0, 18432, 743),
      (1440091, 74952, 10632, 18432, 0, 2907),
      (2692171, 93384, 29064, 18432, 18432, 5418),
      (842923, 93384, 29064, 18432, 18432, 1656),
      (1832059, 74952, 10632, 18432, 0, 3705),
      (2897371, 56520, 10632, 0, 0, 5873),
      (1011259, 93384, 29064, 18432, 18432, 1998),
      (2133091, 93384, 29064, 18432, 18432, 4281),
      (3141883, 93384, 29064, 18432, 18432, 6333),
      (1291411, 74952, 29064, 0, 18432, 2568),
      (2337067, 74952, 10632, 18432, 0, 4732),
      (449731, 93384, 29064, 18432, 18432, 856),
      (1513819, 93384, 29064, 18432, 18432, 3021),
      (2634427, 93384, 29064, 18432, 18432, 5301),
      (2214199, 93384, 29064, 18432, 18432, 4446),
      (2335843, 74952, 10632, 18432, 0, 4730),
      (2410795, 74952, 29064, 0, 18432, 4845),
      (2382535, 93384, 29064, 18432, 18432, 4788),
      (2522611, 93384, 29064, 18432, 18432, 5073),
      (2522611, 93384, 29064, 18432, 18432, 5073),
      (2634427, 93384, 29064, 18432, 18432, 5301),
      (2634427, 93384, 29064, 18432, 18432, 5301),
      (2777411, 127624, 66440, 0, 52264, 5516),
      (2881621, 104210, 61310, 0, 49210, 5738),
    ] {
      let metrics = common::WordprocessingLineMetrics {
        frame_origin_offset_x_pt: 0.0,
        frame_width_pt: 0.0,
        alignment: None,
        bottom_offset_pt: 0.0,
        height_pt: height as f32 / 4096.0,
        baseline_from_bottom_pt: below as f32 / 4096.0,
        spacing_before_pt: before as f32 / 4096.0,
        spacing_after_pt: after as f32 / 4096.0,
      };
      assert_eq!(
        realize(metrics, bottom as f32 / 4096.0),
        Some((expected as f64 * 72.0 / 600.0) as f32),
        "{bottom}"
      );
    }
  }
}
