use std::cmp::Reverse;

const LEVEL_COUNT: usize = 9;
const RGB_CHANNELS: usize = 3;
const STEP: usize = 32;
const LAST_STEP: usize = 31;
const WEIGHT_ONE: i32 = (STEP * LAST_STEP) as i32;
const STRIDES: [usize; 4] = [
  LEVEL_COUNT.pow(3) * RGB_CHANNELS,
  LEVEL_COUNT.pow(2) * RGB_CHANNELS,
  LEVEL_COUNT * RGB_CHANNELS,
  RGB_CHANNELS,
];
const SAMPLES: &[u8; LEVEL_COUNT.pow(4) * RGB_CHANNELS] =
  include_bytes!("../../../assets/color/office-cmyk-to-srgb.bin");

pub(super) fn to_rgb(cmyk: &[u8]) -> Vec<u8> {
  cmyk
    .as_chunks::<4>()
    .0
    .iter()
    .flat_map(convert_pixel)
    .collect()
}

fn convert_pixel(pixel: &[u8; 4]) -> [u8; RGB_CHANNELS] {
  let mut corner = 0;
  let mut axes = std::array::from_fn::<_, 4, _>(|axis| {
    let component = usize::from(pixel[axis]);
    let last_cell = LEVEL_COUNT - 2;
    let cell = (component / STEP).min(last_cell);
    let step = if cell == last_cell { LAST_STEP } else { STEP };
    let weight = (component - cell * STEP) as i32 * (WEIGHT_ONE / step as i32);
    let stride = STRIDES[axis];
    corner += cell * stride;
    (weight, stride)
  });

  // Walk the five vertices of the 4D simplex containing the sample, starting
  // along the axis with the largest fractional coordinate.
  axes.sort_unstable_by_key(|&(weight, _)| Reverse(weight));
  let mut rgb = std::array::from_fn::<_, RGB_CHANNELS, _>(|channel| {
    i32::from(SAMPLES[corner + channel]) * WEIGHT_ONE
  });
  for (weight, stride) in axes {
    let next = corner + stride;
    for (channel, output) in rgb.iter_mut().enumerate() {
      *output +=
        (i32::from(SAMPLES[next + channel]) - i32::from(SAMPLES[corner + channel])) * weight;
    }
    corner = next;
  }
  rgb.map(|channel| ((channel + WEIGHT_ONE / 2) / WEIGHT_ONE) as u8)
}
