//! Office baseline JPEGs use the accurate integer DCT, exact quantization
//! and 4:2:0 chroma sampling. Keep the encoder on the scalar path verified
//! against the captured Office scans, including partial MCU rows.

use image::{GrayImage, RgbaImage};
use libjpeg_turbo_rs::{PixelFormat, Subsampling, compress};

pub(super) fn encode_gray(image: &GrayImage, quality: u8) -> Option<Vec<u8>> {
  encode(
    image.as_raw(),
    image.dimensions(),
    PixelFormat::Grayscale,
    quality,
  )
}

pub(super) fn encode_rgba_h2v2(image: &RgbaImage, quality: u8) -> Option<Vec<u8>> {
  encode(
    image.as_raw(),
    image.dimensions(),
    PixelFormat::Rgba,
    quality,
  )
}

pub(super) fn encode_rgb_h2v2(image: &image::RgbImage, quality: u8) -> Option<Vec<u8>> {
  encode(
    image.as_raw(),
    image.dimensions(),
    PixelFormat::Rgb,
    quality,
  )
}

fn encode(
  pixels: &[u8],
  (width, height): (u32, u32),
  format: PixelFormat,
  quality: u8,
) -> Option<Vec<u8>> {
  let width = u16::try_from(width).ok()?;
  let height = u16::try_from(height).ok()?;
  if width == 0 || height == 0 {
    return None;
  }
  let sampling = if format == PixelFormat::Grayscale {
    Subsampling::S444
  } else {
    Subsampling::S420
  };
  compress(
    pixels,
    width.into(),
    height.into(),
    format,
    quality.clamp(1, 100),
    sampling,
  )
  .ok()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn chroma_bottom_padding_matches_native_row_group_output() {
    // Independent GDI+ JPEG75 captures use exactly these generated RGB
    // samples. Check the complete entropy scan, including partial iMCUs;
    // JFIF density metadata has a separate owner.
    for (width, height, scan_length, scan_crc32) in [
      (8, 2, 44, 0xef9c28d6),
      (16, 10, 137, 0xa70847ec),
      (9, 3, 68, 0xaa988475),
      (15, 16, 144, 0xdf13d456),
      (17, 24, 314, 0xc9e8257a),
      (41, 39, 1052, 0xec3d7c0b),
      (13, 8, 98, 0x97657507),
      (7, 1, 31, 0x8bf86cb3),
    ] {
      let source = RgbaImage::from_fn(width, height, |x, y| {
        image::Rgba([
          (x * 17 + y * 131) as u8,
          (x * 37 + y * 61) as u8,
          (x * 71 + y * 23) as u8,
          255,
        ])
      });
      let jpeg = encode_rgba_h2v2(&source, 75).unwrap();
      let sos = jpeg
        .windows(2)
        .position(|bytes| bytes == [0xff, 0xda])
        .unwrap();
      let header_length = usize::from(u16::from_be_bytes([jpeg[sos + 2], jpeg[sos + 3]]));
      let scan = &jpeg[sos + 2 + header_length..jpeg.len() - 2];
      let mut crc = flate2::Crc::new();
      crc.update(scan);
      assert_eq!(
        (scan.len(), crc.sum()),
        (scan_length, scan_crc32),
        "{width}x{height}"
      );
    }
  }

  #[test]
  fn gray_scan_has_no_chroma_or_interleaved_padding() {
    for (width, height) in [(1, 1), (2, 2), (8, 8), (9, 17), (19, 7)] {
      for value in [0, 64, 128, 255] {
        let source = GrayImage::from_pixel(width, height, image::Luma([value]));
        let encoded = encode_gray(&source, 100).unwrap();
        let decoded = super::super::jpeg_islow::decode_gray(&encoded).unwrap();
        assert_eq!(decoded, source);
        assert!(super::super::jpeg_islow::decode_rgb(&encoded).is_none());
        // An independent decoder also sees a single component and correct
        // dimensions, including the partial final block in each axis.
        let independent =
          image::load_from_memory_with_format(&encoded, image::ImageFormat::Jpeg).unwrap();
        assert_eq!(independent.as_luma8(), Some(&source));

        // Sampling factors do not multiply MCUs in a noninterleaved scan.
        let mut nonunit_sampling = encoded.clone();
        let sof = nonunit_sampling
          .windows(2)
          .position(|v| v == [0xff, 0xc0])
          .unwrap();
        nonunit_sampling[sof + 11] = 0x22;
        assert_eq!(
          super::super::jpeg_islow::decode_gray(&nonunit_sampling).unwrap(),
          source
        );
      }
    }
    assert!(encode_gray(&GrayImage::new(0, 1), 75).is_none());
    assert!(encode_gray(&GrayImage::new(1, 0), 75).is_none());
    assert!(encode_gray(&GrayImage::new(65536, 1), 75).is_none());
    assert!(super::super::jpeg_islow::decode_gray(&[]).is_none());
  }

  #[test]
  fn early_eoi_preserves_decoded_blocks_and_neutralizes_the_missing_tail() {
    let image = GrayImage::from_pixel(8, 80, image::Luma([192]));
    let mut jpeg = encode_gray(&image, 90).unwrap();
    jpeg.truncate(jpeg.len() - 5);
    assert!(super::super::jpeg_islow::decode_gray(&jpeg).is_none());
    jpeg.extend_from_slice(&[0xff, 0xd9]);
    let decoded = super::super::jpeg_islow::decode_gray(&jpeg).unwrap();
    assert_eq!(decoded.get_pixel(0, 0), image.get_pixel(0, 0));
    assert_eq!(decoded.get_pixel(0, 79), &image::Luma([128]));
  }

  #[test]
  fn encoded_baseline_round_trips_through_islow_decoder() {
    let image = RgbaImage::from_fn(19, 17, |x, y| {
      image::Rgba([
        (x * 11 + y * 3) as u8,
        (x * 5 + y * 13) as u8,
        (x * 7 + y * 17) as u8,
        255,
      ])
    });
    let jpeg = encode_rgba_h2v2(&image, 75).unwrap();
    let decoded = super::super::jpeg_islow::decode_rgb(&jpeg).unwrap();
    assert_eq!(decoded.dimensions(), image.dimensions());
  }
}
