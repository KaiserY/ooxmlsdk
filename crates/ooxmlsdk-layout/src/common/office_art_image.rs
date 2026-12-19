//! Shared decoding of binary OfficeArt BLIPs into self-contained images.
use bytes::Bytes;
use olecfsdk::office_art::{OfficeArtImage, OfficeArtImageFormat, OfficeArtMetafileHeader};
use std::borrow::Cow;

pub(crate) fn office_art_media(media: OfficeArtImage<'_>) -> Option<(&'static str, Bytes)> {
  let original = |data: Cow<'_, [u8]>| match data {
    Cow::Borrowed(bytes) => Bytes::copy_from_slice(bytes),
    Cow::Owned(bytes) => Bytes::from(bytes),
  };
  Some(match media.format {
    OfficeArtImageFormat::Wmf => (
      "image/x-wmf",
      media
        .metafile_header
        .and_then(|header| placeable_wmf(&media.data, header))
        .unwrap_or_else(|| original(media.data)),
    ),
    OfficeArtImageFormat::Emf => ("image/x-emf", original(media.data)),
    // An OfficeArt BLIP may carry an animation in msOG. Its logical
    // screen, first-frame offset and transparency belong to the GIF.
    OfficeArtImageFormat::Png => match crate::render::png::office_gif(&media.data) {
      Some(gif) => ("image/gif", Bytes::copy_from_slice(gif)),
      None => {
        let data = crate::render::png::incomplete_indexed_preview(&media.data)
          .map(Bytes::from)
          .unwrap_or_else(|| original(media.data));
        ("image/png", data)
      }
    },
    OfficeArtImageFormat::Jpeg => ("image/jpeg", original(media.data)),
    OfficeArtImageFormat::Tiff => ("image/tiff", original(media.data)),
    OfficeArtImageFormat::Dib => ("image/bmp", packed_dib_bmp(&media.data)?),
    OfficeArtImageFormat::Pict => return None,
  })
}

// MS-ODRAW 2.2.29 stores a packed DIB. Add only BITMAPFILEHEADER so the
// shared decoder sees the original pixels, including palettes and masks.
fn packed_dib_bmp(data: &[u8]) -> Option<Bytes> {
  const HEADER: u32 = 14;
  let (_, prefix) =
    emfsdk::DibBitmapInfo::read_packed_prefix_from_slice(data, emfsdk::DibColorUsage::RgbColors)
      .ok()?;
  let size = HEADER.checked_add(u32::try_from(data.len()).ok()?)?;
  let offset = HEADER.checked_add(u32::try_from(prefix).ok()?)?;
  let mut bmp = Vec::with_capacity(size as usize);
  bmp.extend_from_slice(b"BM");
  bmp.extend_from_slice(&size.to_le_bytes());
  bmp.extend_from_slice(&[0; 4]);
  bmp.extend_from_slice(&offset.to_le_bytes());
  bmp.extend_from_slice(data);
  Some(bmp.into())
}

fn placeable_wmf(data: &[u8], header: OfficeArtMetafileHeader) -> Option<Bytes> {
  use emfsdk::wmf::{PLACEABLE_HEADER_SIZE, PLACEABLE_KEY, WmfPlaceableHeader};
  if data.starts_with(&PLACEABLE_KEY.to_le_bytes())
    || header.render_size.x <= 0
    || header.render_size.y <= 0
  {
    return None;
  }
  let bounds = header.bounds;
  let width = bounds.right.checked_sub(bounds.left)?;
  let height = bounds.bottom.checked_sub(bounds.top)?;
  // Word materializes a placeable WMF from the OfficeArt bounds and EMU
  // render sizes. Combine the extents before rounding the common resolution.
  // Averaging two ratios overweights a short, quantized axis.
  let extent = f64::from(width) + f64::from(height);
  let emu = f64::from(header.render_size.x) + f64::from(header.render_size.y);
  let inch = (extent * ooxmlsdk::units::EMUS_PER_INCH as f64 / emu).round();
  let (left, top, width, height, inch) = if inch <= 0.0 {
    // A provisional window can round to zero units per inch. Office
    // rebuilds the frame from the physical size on a 96 dpi grid and
    // leaves the WMF's own window changes intact for playback.
    let pixels =
      |size: i32| (f64::from(size) / ooxmlsdk::units::EMUS_PER_CSS_PIXEL as f64).round() as i32;
    (
      0,
      0,
      pixels(header.render_size.x),
      pixels(header.render_size.y),
      crate::units::CSS_PIXELS_PER_INCH as u16,
    )
  } else {
    if inch > f64::from(u16::MAX) {
      return None;
    }
    (bounds.left, bounds.top, width, height, inch as u16)
  };
  if width <= 0 || height <= 0 {
    return None;
  }
  // Do not wrap out-of-range OfficeArt LONGs to signed placeable
  // coordinates. The unframed WMF retains its original mapping records.
  let placeable = WmfPlaceableHeader {
    key: PLACEABLE_KEY,
    handle: 0,
    left: i16::try_from(left).ok()?,
    top: i16::try_from(top).ok()?,
    right: i16::try_from(left.checked_add(width)?).ok()?,
    bottom: i16::try_from(top.checked_add(height)?).ok()?,
    inch,
    reserved: 0,
    checksum: 0,
  }
  .with_computed_checksum();
  let mut framed = Vec::with_capacity(PLACEABLE_HEADER_SIZE.checked_add(data.len())?);
  placeable
    .write_to(&mut emfsdk::Writer::new(&mut framed))
    .ok()?;
  framed.extend_from_slice(data);
  Some(framed.into())
}

#[cfg(test)]
mod tests {
  #[test]
  fn wmf_zero_resolution_uses_the_render_size_on_the_office_pixel_grid() {
    use emfsdk::wmf::WmfMetafileRef;
    use olecfsdk::office_art::{OfficeArtMetafileHeader, OfficeArtPoint, OfficeArtRect};
    // MM_ANISOTROPIC, a provisional unit window, then a 600 × 300 logical window.
    let words = [
      1u16, 9, 0x300, 26, 0, 0, 5, 0, 0, 4, 0, 0x103, 8, 5, 0, 0x20c, 1, 1, 5, 0, 0x20c, 300, 600,
      3, 0, 0,
    ];
    let data = words
      .into_iter()
      .flat_map(u16::to_le_bytes)
      .collect::<Vec<_>>();
    let header = OfficeArtMetafileHeader {
      uncompressed_size: data.len() as u32,
      bounds: OfficeArtRect {
        left: 0,
        top: 0,
        right: 1,
        bottom: 1,
      },
      render_size: OfficeArtPoint {
        x: 3_900_000,
        y: 1_910_000,
      },
      saved_size: data.len() as u32,
      compression: 0xfe,
      filter: 0xfe,
    };
    let framed = super::placeable_wmf(&data, header).unwrap();
    let frame = WmfMetafileRef::from_bytes(&framed)
      .unwrap()
      .placeable_header
      .unwrap();
    assert_eq!((frame.right, frame.bottom, frame.inch), (409, 201, 96));
    assert_eq!(&framed[emfsdk::wmf::PLACEABLE_HEADER_SIZE..], data);
  }

  #[test]
  fn packed_dib_preserves_palette_and_pixel_offset() {
    // A 2 × 1 monochrome DIB with red and blue RGBQUAD entries.
    let mut dib = vec![0u8; 40];
    dib[0] = 40;
    dib[4] = 2;
    dib[8] = 1;
    dib[12] = 1;
    dib[14] = 1;
    dib.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
    assert!(super::packed_dib_bmp(&dib[..47]).is_none());
    dib.extend_from_slice(&[0x40, 0, 0, 0]);
    let bmp = super::packed_dib_bmp(&dib).unwrap();
    assert_eq!(&bmp[14..], dib);
    let decoded = image::load_from_memory(&bmp).unwrap().into_rgb8();
    assert_eq!(decoded.dimensions(), (2, 1));
    assert_eq!(decoded.as_raw(), &[255, 0, 0, 0, 0, 255]);
  }
}
