use std::io::Write;
use std::sync::Arc;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use pdf_writer::types::{PaintType, TilingType};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref, Settings};

use super::direct::RefAllocator;
use super::direct_image::{DirectImageSet, RegisteredImage};
use super::image::{
  DirectRasterColorSpace, DirectRasterEncoding, DirectRasterImage, PdfRasterPixels,
  PreparedRasterImage,
};
use crate::error::{PdfError, Result};
use crate::options::PdfOptimizeFor;
use ooxmlsdk_layout::common;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RegisteredTilingPattern {
  pub(super) name: Vec<u8>,
  pub(super) id: Ref,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum PatternKey {
  Hatch {
    fill: common::PatternFill,
    sampling: PatternSampling,
    cell_bits: [u32; 4],
    matrix_bits: [u32; 6],
  },
  Texture {
    image_id: Ref,
    matrix_bits: [u32; 6],
  },
}

pub(super) enum MetafileTileOrigin {
  Page([f32; 2]),
  Physical(f32),
  Hatch(f32),
  Scaled(f32),
  Display { height: f32, sample_pitch: [f32; 2] },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PatternSampling {
  image_size_px: [u8; 2],
  tile_repetitions: u8,
}

struct TileGeometry {
  period: [f32; 2],
  image: [f32; 2],
  matrix: [f32; 6],
}

impl TileGeometry {
  fn new(period: [f32; 2], matrix: [f32; 6]) -> Self {
    Self {
      period,
      image: period,
      matrix,
    }
  }

  fn powerpoint_wmf([x, y]: [f32; 2], pitch: [f32; 2]) -> Self {
    // PowerPoint writes the physical tile size in the image transform
    // and a five-significant-digit period in the tiling dictionary.
    // Cover the closed far edge even when the period rounded up. The
    // pattern BBox clips the image at the repeat boundary.
    let mut tile = Self::physical_metafile([1., 0., 0., -1., x, y], pitch);
    tile.image = std::array::from_fn(|i| tile.image[i].max(tile.period[i].next_up()));
    tile
  }

  fn physical_metafile(matrix: [f32; 6], pitch: [f32; 2]) -> Self {
    let image = pitch.map(|step| step * 8.);
    let period = image.map(ooxmlsdk_layout::units::office_pdf_matrix_number);
    Self {
      period,
      image,
      matrix,
    }
  }
}

#[derive(Debug)]
struct PatternImage {
  fill: common::PatternFill,
  sampling: PatternSampling,
  registered: RegisteredImage,
}

#[derive(Debug)]
struct PatternObject {
  key: PatternKey,
  registered: RegisteredTilingPattern,
  image: RegisteredImage,
  pattern_width: f32,
  pattern_height: f32,
  matrix: [f32; 6],
  content: Vec<u8>,
}

/// Document-wide colored tiling-pattern registry.
///
/// The layout layer preserves both the semantic 8x8 period and Office's
/// authored bitmap sampling lattice. The PDF object keeps that sampled tile
/// as a non-interpolated image and maps it into page space with a pattern
/// matrix. Pages and isolated form XObjects own only resource-name mappings.
#[derive(Debug)]
pub(super) struct DirectPatternSet {
  compress_streams: bool,
  engine_kind: common::LayoutEngineKind,
  optimize_for: PdfOptimizeFor,
  images: Vec<PatternImage>,
  patterns: Vec<PatternObject>,
}

impl DirectPatternSet {
  pub(super) fn new(
    compress_streams: bool,
    engine_kind: common::LayoutEngineKind,
    optimize_for: PdfOptimizeFor,
  ) -> Self {
    Self {
      compress_streams,
      engine_kind,
      optimize_for,
      images: Vec::new(),
      patterns: Vec::new(),
    }
  }

  /// A PowerPoint line widened with the stock flat cap has two parallel
  /// edges. At an exact decimal tie the near and far ends round on opposite
  /// sides in PDF page space. Quantize the two ends independently. A
  /// single rounded rectangle loses the fractional edge coverage.
  pub(super) fn slide_pattern_band(
    &self,
    outline: &[common::PathCommand],
    page_height: f32,
  ) -> Option<[common::PathCommand; 5]> {
    use common::PathCommand::{Close, LineTo, MoveTo};
    use ooxmlsdk_layout::units::office_pdf_matrix_number;
    if self.engine_kind != common::LayoutEngineKind::Pptx {
      return None;
    }
    let &[
      MoveTo(mut a),
      LineTo(mut b),
      LineTo(mut c),
      LineTo(mut d),
      Close,
    ] = outline
    else {
      return None;
    };
    let pair = |v: f32| {
      [
        office_pdf_matrix_number(v.next_down()),
        office_pdf_matrix_number(v.next_up()),
      ]
    };
    if a.y == b.y && b.x == c.x && c.y == d.y && d.x == a.x {
      let y_pair = |y: f32| pair(page_height - y).map(|n| page_height - n);
      [b.y.0, a.y.0] = y_pair(a.y.0);
      [c.y.0, d.y.0] = y_pair(d.y.0);
    } else if a.x == b.x && b.y == c.y && c.x == d.x && d.y == a.y {
      [a.x.0, b.x.0] = pair(a.x.0);
      [d.x.0, c.x.0] = pair(d.x.0);
    } else {
      return None;
    }
    Some([MoveTo(a), LineTo(b), LineTo(c), LineTo(d), Close])
  }

  pub(super) fn validate(fill: common::PatternFill) -> Result<()> {
    let tile_size_pt = fill.bitmap_tile_size_points();
    let pattern_units = f32::from(fill.bitmap_sampling.image_size_px());
    let scale = tile_size_pt / pattern_units;
    if !tile_size_pt.is_finite() || tile_size_pt <= 0.0 {
      return Err(PdfError::Writer(
        "tiling-pattern cell size must be positive".to_string(),
      ));
    }
    if !pattern_units.is_finite() || pattern_units <= 0.0 || !scale.is_finite() || scale <= 0.0 {
      return Err(PdfError::Writer(
        "tiling-pattern sampling lattice must be positive".to_string(),
      ));
    }
    Ok(())
  }

  pub(super) fn register(
    &mut self,
    fill: common::PatternFill,
    origin_x_pt: f32,
    origin_y_pt: f32,
    page_height_pt: impl Into<Option<f32>>,
    images: &mut DirectImageSet,
    refs: &mut RefAllocator,
  ) -> Result<RegisteredTilingPattern> {
    Self::validate(fill)?;
    let sampling = self.resolved_sampling(fill);
    let (pattern_units, matrix) =
      resolved_pattern_geometry(fill, sampling, origin_x_pt, origin_y_pt, page_height_pt)?;
    self.register_tile(
      fill,
      sampling,
      TileGeometry::new(pattern_units, matrix),
      images,
      refs,
    )
  }

  pub(super) fn register_metafile_tile(
    &mut self,
    fill: common::PatternFill,
    origin: MetafileTileOrigin,
    pitch: [f32; 2],
    images: &mut DirectImageSet,
    refs: &mut RefAllocator,
  ) -> Result<RegisteredTilingPattern> {
    // A normalized PDF form has its own bottom-left pattern origin.
    // Other drawings retain the page's top-down coordinate system.
    let [sx, sy] = pitch;
    if pitch.iter().any(|v| !v.is_finite() || *v <= 0.0) {
      return Err(PdfError::Writer("invalid metafile tile geometry".into()));
    }
    let mut sampling = self.resolved_sampling(fill);
    let geometry = match origin {
      MetafileTileOrigin::Hatch(height) => {
        sampling = PatternSampling {
          image_size_px: [32; 2],
          tile_repetitions: 4,
        };
        TileGeometry::physical_metafile([1., 0., 0., 1., 0., height], pitch.map(|v| v * 4.))
      }
      MetafileTileOrigin::Physical(height) => {
        TileGeometry::physical_metafile([1., 0., 0., 1., 0., height], pitch)
      }
      MetafileTileOrigin::Scaled(height) => {
        TileGeometry::new([8.; 2], [sx, 0., 0., sy, 0., height])
      }
      MetafileTileOrigin::Display {
        height,
        sample_pitch,
      } => {
        // A display DC converts a monochrome brush to a texture. The
        // fixed-output filter reduces each axis separately before tiling.
        let (limit, target) = match self.optimize_for {
          PdfOptimizeFor::Print => (275., 200.),
          PdfOptimizeFor::Screen => (150., 96.),
        };
        let samples = |pitch: [f32; 2]| {
          pitch.map(|p| {
            if p * limit <= 72. {
              ((8. * p * target / 72.) as u8).clamp(1, 8)
            } else {
              8
            }
          })
        };
        // The picture resource can be shared with a larger tile. Its
        // placement and repeat period still belong to this particular fill.
        sampling.image_size_px = samples(sample_pitch);
        let cell = samples(pitch).map(f32::from);
        let [x, y]: [f32; 2] = std::array::from_fn(|i| {
          ooxmlsdk_layout::units::office_pdf_matrix_number(pitch[i] * 8. / cell[i])
        });
        TileGeometry::new(cell, [x, 0., 0., y, 0., height])
      }
      MetafileTileOrigin::Page([x, y]) => {
        if !x.is_finite() || !y.is_finite() {
          return Err(PdfError::Writer("invalid metafile tile origin".into()));
        }
        if self.engine_kind == common::LayoutEngineKind::Pptx {
          TileGeometry::powerpoint_wmf([x, y], pitch)
        } else {
          TileGeometry::new([8.; 2], [sx, 0.0, 0.0, -sy, x, y])
        }
      }
    };
    self.register_tile(fill, sampling, geometry, images, refs)
  }

  fn register_tile(
    &mut self,
    fill: common::PatternFill,
    sampling: PatternSampling,
    geometry: TileGeometry,
    images: &mut DirectImageSet,
    refs: &mut RefAllocator,
  ) -> Result<RegisteredTilingPattern> {
    let TileGeometry {
      period,
      image: [width, height],
      matrix,
    } = geometry;
    let fill = common::PatternFill {
      origin_milli_points: None,
      ..fill
    };
    let key = PatternKey::Hatch {
      fill,
      sampling,
      cell_bits: [period[0], period[1], width, height].map(f32::to_bits),
      matrix_bits: matrix.map(f32::to_bits),
    };
    if let Some(pattern) = self.patterns.iter().find(|pattern| pattern.key == key) {
      return Ok(pattern.registered.clone());
    }

    let image = if let Some(image) = self
      .images
      .iter()
      .find(|image| image.fill == fill && image.sampling == sampling)
    {
      image.registered.clone()
    } else {
      let prepared = pattern_tile_image(fill, sampling)?;
      let registered = images.register(prepared, || refs.alloc())?;
      self.images.push(PatternImage {
        fill,
        sampling,
        registered: registered.clone(),
      });
      registered
    };

    let index = self.patterns.len();
    let registered = RegisteredTilingPattern {
      name: format!("TP{index}").into_bytes(),
      id: refs.alloc()?,
    };
    let mut content = Content::with_settings(Settings { pretty: false });
    content
      .save_state()
      .transform([width, 0.0, 0.0, height, 0.0, 0.0])
      .x_object(Name(&image.name))
      .restore_state();
    self.patterns.push(PatternObject {
      key,
      registered: registered.clone(),
      image,
      pattern_width: period[0],
      pattern_height: period[1],
      matrix,
      content: content.finish().into_vec(),
    });
    Ok(registered)
  }

  pub(super) fn validate_texture(texture: &common::TextureFill) -> Result<()> {
    let size = texture.tile_size;
    if !size.width.0.is_finite()
      || size.width.0 <= 0.0
      || !size.height.0.is_finite()
      || size.height.0 <= 0.0
      || !texture.origin.x.0.is_finite()
      || !texture.origin.y.0.is_finite()
      || ![
        texture.transform.m11,
        texture.transform.m12,
        texture.transform.m21,
        texture.transform.m22,
        texture.transform.dx.0,
        texture.transform.dy.0,
      ]
      .into_iter()
      .all(f32::is_finite)
    {
      return Err(PdfError::Writer("invalid image texture geometry".into()));
    }
    Ok(())
  }

  pub(super) fn register_texture(
    &mut self,
    texture: &common::TextureFill,
    prepared: PreparedRasterImage,
    page_height_pt: f32,
    images: &mut DirectImageSet,
    refs: &mut RefAllocator,
  ) -> Result<RegisteredTilingPattern> {
    Self::validate_texture(texture)?;
    let width = prepared.direct().width as f32;
    let height = prepared.direct().height as f32;
    let image = images.register(prepared, || refs.alloc())?;
    // PDF pattern space is y-up. Anchoring a cell's bottom at the page top
    // is equivalent to anchoring the adjacent cell's top there. This is the
    // Word texture brush representation, including its intrinsic pixel grid.
    let sx = texture_matrix_scale(self.engine_kind, texture.tile_size.width.0 / width);
    let sy = texture_matrix_scale(self.engine_kind, texture.tile_size.height.0 / height);
    let t = texture.transform;
    let x = texture.origin.x.0;
    let y = texture.origin.y.0;
    let matrix = [
      t.m11 * sx,
      -t.m12 * sx,
      -t.m21 * sy,
      t.m22 * sy,
      t.m11 * x + t.m21 * y + t.dx.0,
      page_height_pt - (t.m12 * x + t.m22 * y + t.dy.0),
    ];
    let matrix = if self.engine_kind == common::LayoutEngineKind::Pptx {
      matrix.map(ooxmlsdk_layout::units::office_pdf_matrix_number)
    } else {
      matrix
    };
    self.register_image_pattern(image, [width, height], matrix, refs)
  }

  pub(super) fn register_outline_gradient(
    &mut self,
    raster: super::direct_path_gradient::RasterGradient,
    page_height_pt: f32,
    images: &mut DirectImageSet,
    refs: &mut RefAllocator,
  ) -> Result<RegisteredTilingPattern> {
    let width = raster.image.direct().width as f32;
    let height = raster.image.direct().height as f32;
    let image = images.register(raster.image, || refs.alloc())?;
    // Anchor the repeating image at the contour's top left. Convert the
    // unit image axes and the page origin to PDF pattern space together.
    let [a, b, c, d, x, y] = raster.matrix;
    // Cancel floating-point residue on exact quarter turns. PDF viewers
    // use a different sampling path for a sheared pattern cell.
    let axis = |a: f32, b: f32| {
      if a.abs() <= f32::EPSILON * b.abs() {
        0.
      } else {
        a
      }
    };
    let [a, b, c, d] = [axis(a, b), axis(b, a), axis(c, d), axis(d, c)];
    let matrix = [
      a / width,
      -b / width,
      c / height,
      -d / height,
      x + c,
      page_height_pt - (y + d),
    ]
    .map(ooxmlsdk_layout::units::office_pdf_matrix_number);
    self.register_image_pattern(image, [width, height], matrix, refs)
  }

  pub(super) fn register_image_pattern(
    &mut self,
    image: RegisteredImage,
    [width, height]: [f32; 2],
    matrix: [f32; 6],
    refs: &mut RefAllocator,
  ) -> Result<RegisteredTilingPattern> {
    let key = PatternKey::Texture {
      image_id: image.id,
      matrix_bits: matrix.map(f32::to_bits),
    };
    if let Some(pattern) = self.patterns.iter().find(|pattern| pattern.key == key) {
      return Ok(pattern.registered.clone());
    }
    let registered = RegisteredTilingPattern {
      name: format!("TP{}", self.patterns.len()).into_bytes(),
      id: refs.alloc()?,
    };
    let mut content = Content::with_settings(Settings { pretty: false });
    content
      .save_state()
      .transform([width, 0.0, 0.0, height, 0.0, 0.0])
      .x_object(Name(&image.name))
      .restore_state();
    self.patterns.push(PatternObject {
      key,
      registered: registered.clone(),
      image,
      pattern_width: width,
      pattern_height: height,
      matrix,
      content: content.finish().into_vec(),
    });
    Ok(registered)
  }

  fn resolved_sampling(&self, fill: common::PatternFill) -> PatternSampling {
    if matches!(
      self.engine_kind,
      common::LayoutEngineKind::Docx | common::LayoutEngineKind::Xlsx
    ) && self.optimize_for == PdfOptimizeFor::Screen
      && matches!(fill.mask, common::PatternMask::EmfPlusHatch(_))
    {
      // Word and Excel sample one semantic 6pt hatch cell into a 7x7 bitmap
      // for screen output and a 16x16 bitmap for print output.
      // An exact-config Office matrix covering foreground/background alpha at
      // 0%, 50%, 80%, 99.999%, and 100% keeps this topology invariant: output
      // quality, not transparency, owns the branch. VML Bitmap8 brushes keep
      // their separately authored sampling topology.
      PatternSampling {
        // Excel samples a reflected worksheet axis at its full eight pixels.
        image_size_px: fill
          .bitmap_sampling
          .reflected_axes
          .map(|flip| 7 + u8::from(flip)),
        tile_repetitions: 1,
      }
    } else {
      PatternSampling {
        image_size_px: [fill.bitmap_sampling.image_size_px(); 2],
        tile_repetitions: fill.bitmap_sampling.tile_repetitions(),
      }
    }
  }

  pub(super) fn write_objects(&self, pdf: &mut Pdf) -> Result<()> {
    for pattern in &self.patterns {
      let compressed;
      let content = if self.compress_streams {
        compressed = deflate(&pattern.content)?;
        compressed.as_slice()
      } else {
        pattern.content.as_slice()
      };
      i32::try_from(content.len()).map_err(|_| {
        PdfError::Writer("tiling-pattern stream exceeds the PDF integer range".to_string())
      })?;

      let mut object = pdf.tiling_pattern(pattern.registered.id, content);
      if self.compress_streams {
        object.filter(Filter::FlateDecode);
      }
      object
        .paint_type(PaintType::Colored)
        .tiling_type(TilingType::NoDistortion)
        .bbox(Rect::new(
          0.0,
          0.0,
          pattern.pattern_width,
          pattern.pattern_height,
        ))
        .x_step(pattern.pattern_width)
        .y_step(pattern.pattern_height)
        .matrix(pattern.matrix);
      {
        let mut resources = object.resources();
        resources
          .x_objects()
          .pair(Name(&pattern.image.name), pattern.image.id);
        resources.finish();
      }
      object.finish();
    }
    Ok(())
  }
}

fn texture_matrix_scale(engine: common::LayoutEngineKind, scale: f32) -> f32 {
  if engine != common::LayoutEngineKind::Docx {
    return scale;
  }
  // Word serializes texture scales to five decimal places, as for its 6/7
  // hatch lattice. Native image controls include 90/128 -> .70312 (ties-even)
  // and radial page brushes 61.44/81 -> .75852. Retaining the longer binary
  // quotient changes PDFium's discrete tile sampling, even when the nominal
  // physical period differs by much less than a pixel. Keep the writer's
  // precision at this owner; do not adjust the authored tile or its image.
  let rounded = ((f64::from(scale) * 100_000.0).round_ties_even() / 100_000.0) as f32;
  if rounded > 0.0 { rounded } else { scale }
}

fn resolved_pattern_geometry(
  fill: common::PatternFill,
  sampling: PatternSampling,
  origin_x_pt: f32,
  origin_y_pt: f32,
  page_height_pt: impl Into<Option<f32>>,
) -> Result<([f32; 2], [f32; 6])> {
  let page_height_pt = page_height_pt.into();
  if !origin_x_pt.is_finite()
    || !origin_y_pt.is_finite()
    || page_height_pt.is_some_and(|height| !height.is_finite())
  {
    return Err(PdfError::Writer(
      "tiling-pattern origin and page height must be finite".to_string(),
    ));
  }
  if page_height_pt.is_some_and(|height| height <= 0.0) {
    return Err(PdfError::Writer(
      "tiling-pattern page height must be positive".to_string(),
    ));
  }

  let tile_size_pt = fill.tile_size_points() * f32::from(sampling.tile_repetitions);
  let pattern_units = sampling.image_size_px.map(f32::from);
  // Office serializes the screen pitch 6/7 at five decimal places.
  let [sx, sy] = sampling.image_size_px.map(|size| {
    if size == 7 && sampling.tile_repetitions == 1 {
      0.857_14
    } else {
      tile_size_pt / f32::from(size)
    }
  });
  let [phase_x, phase_y] = fill.origin_points().unwrap_or_else(|| {
    if fill.page_origin {
      [0.0, 0.0]
    } else {
      [origin_x_pt, origin_y_pt].map(|coordinate| pattern_origin(coordinate, tile_size_pt))
    }
  });
  // Layout coordinates are y-down, but PDF pattern matrices are expressed in
  // the parent stream's default y-up user space. This is the same boundary as
  // the page-root reflection and matches Office's fixed-output matrices.
  // A worksheet capture has its own y-down space without the page flip.
  let phase_y = page_height_pt.map_or(phase_y, |height| height - phase_y);
  let matrix = [sx, 0.0, 0.0, sy, phase_x, phase_y];
  if matrix.into_iter().any(|value| !value.is_finite()) {
    return Err(PdfError::Writer(
      "tiling-pattern matrix contains a non-finite value".to_string(),
    ));
  }
  Ok((pattern_units, matrix))
}

fn pattern_origin(value: f32, tile_size_pt: f32) -> f32 {
  (value / tile_size_pt).floor() * tile_size_pt
}

// Office preserves the one-bit plane when repeating an 8x8 hatch in
// a 32x32 tile. PDF viewers downsample indexed and RGB images differently.
// Write filter-zero scanlines directly for the indexed PNG predictor.
fn metafile_hatch_image(
  rows: [u8; 8],
  foreground: common::Color,
  background: common::Color,
) -> Result<PreparedRasterImage> {
  let mut plane = [[0u8; 5]; 32];
  for (y, line) in plane.iter_mut().enumerate() {
    line[1..].fill(rows[y % 8]);
  }
  let [fg, bg] = [foreground.a, background.a];
  let alpha = ([fg, bg] != [255; 2]).then(|| {
    (0..1024)
      .map(|i| {
        if rows[(i / 32) % 8] & (0x80 >> (i % 8)) != 0 {
          fg
        } else {
          bg
        }
      })
      .collect()
  });
  let prepared = PreparedRasterImage::new(DirectRasterImage {
    width: 32,
    height: 32,
    color_space: DirectRasterColorSpace::Rgb,
    bits_per_component: 1,
    encoding: DirectRasterEncoding::IndexedPng {
      alpha,
      data: deflate(plane.as_flattened())?.into(),
      palette: Arc::new([
        background.r,
        background.g,
        background.b,
        foreground.r,
        foreground.g,
        foreground.b,
      ]),
      icc_profile: None,
    },
    interpolate: false,
    soft_mask_interpolate: false,
    matte: None,
  });
  Ok(if matches!([fg, bg], [0, 255] | [255, 0] | [0, 0]) {
    prepared.with_binary_soft_mask()
  } else {
    prepared
  })
}

fn pattern_tile_image(
  fill: common::PatternFill,
  sampling: PatternSampling,
) -> Result<PreparedRasterImage> {
  if sampling.image_size_px == [32; 2]
    && sampling.tile_repetitions == 4
    && let common::PatternMask::Bitmap8(rows) = fill.mask
  {
    return metafile_hatch_image(rows, fill.foreground, fill.background);
  }
  let [width, height] = sampling.image_size_px.map(u32::from);
  let pixel_count = usize::try_from(width * height)
    .map_err(|_| PdfError::Writer("tiling-pattern sample count overflows usize".to_string()))?;
  let mut rgb = Vec::with_capacity(pixel_count * 3);
  let has_alpha = fill.foreground.a != u8::MAX || fill.background.a != u8::MAX;
  let mut alpha = has_alpha.then(|| Vec::with_capacity(pixel_count));
  let mask_scale = 8 * u32::from(sampling.tile_repetitions);
  if matches!(fill.mask, common::PatternMask::Bitmap8(_)) && !has_alpha && (width < 8 || height < 8)
  {
    let source = image::RgbaImage::from_fn(8, 8, |x, y| {
      let c = if fill.is_foreground(x as i32, y as i32) {
        fill.foreground
      } else {
        fill.background
      };
      image::Rgba([c.r, c.g, c.b, 255])
    });
    let tile = ooxmlsdk_render::gdiplus_resample::gdiplus_bilinear_rgb_window(
      &source,
      (width, height),
      [0.; 2],
      [8. / width as f32, 8. / height as f32],
    );
    for c in tile.pixels() {
      rgb.extend_from_slice(&c.0[..3]);
    }
  } else {
    for y in 0..height {
      for x in 0..width {
        let column = x.saturating_mul(mask_scale) / width;
        let row = y.saturating_mul(mask_scale) / height;
        let color = if fill.is_foreground(column as i32, row as i32) {
          fill.foreground
        } else {
          fill.background
        };
        rgb.extend_from_slice(&[color.r, color.g, color.b]);
        if let Some(alpha) = &mut alpha {
          alpha.push(color.a);
        }
      }
    }
  }

  Ok(PreparedRasterImage::new(DirectRasterImage {
    width,
    height,
    color_space: DirectRasterColorSpace::Rgb,
    bits_per_component: 8,
    encoding: DirectRasterEncoding::Sampled {
      pixels: Arc::new(PdfRasterPixels {
        width,
        height,
        rgb,
        alpha,
        icc_profile: None,
      }),
    },
    // Office preserves the authored hatch lattice. Interpolation would blend
    // foreground and background cells and alter both density and RGB output.
    interpolate: false,
    soft_mask_interpolate: false,
    matte: None,
  }))
}

fn deflate(content: &[u8]) -> Result<Vec<u8>> {
  let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
  encoder
    .write_all(content)
    .map_err(|error| PdfError::Writer(format!("tiling-pattern compression failed: {error}")))?;
  encoder
    .finish()
    .map_err(|error| PdfError::Writer(format!("tiling-pattern compression failed: {error}")))
}

#[cfg(test)]
mod tests {
  use super::*;
  use emfsdk::emfplus::EmfPlusHatchStyle;

  fn color(r: u8, g: u8, b: u8, a: u8) -> common::Color {
    common::Color { r, g, b, a }
  }

  #[test]
  fn word_texture_matrix_matches_native_decimal_sampling() {
    // Independent native controls: a gradient tile, an explicit-size bitmap,
    // and the general radial tile. Decimal ties belong to the PDF serializer.
    for (period, pixels, expected) in [
      (61.44, 81.0, 0.758_52),
      (46.08, 61.0, 0.755_41),
      (90.0, 128.0, 0.703_12),
      (92.28, 123.0, 0.750_24),
    ] {
      let scale = period / pixels;
      assert_eq!(
        texture_matrix_scale(common::LayoutEngineKind::Docx, scale),
        expected
      );
      for engine in [
        common::LayoutEngineKind::Xlsx,
        common::LayoutEngineKind::Pptx,
      ] {
        assert_eq!(texture_matrix_scale(engine, scale), scale);
      }
    }
    // Preserve a valid nonzero transform below the legacy decimal lattice.
    assert_eq!(
      texture_matrix_scale(common::LayoutEngineKind::Docx, 1e-7),
      1e-7
    );
  }

  #[test]
  fn drawingml_pattern_matches_office_sampling_and_page_phase() {
    let fill = common::PatternFill::drawingml(
      EmfPlusHatchStyle::LightHorizontal,
      color(153, 255, 102, 255),
      color(255, 255, 255, 255),
    );
    let mut refs = RefAllocator::default();
    let mut images = DirectImageSet::default();
    let mut patterns =
      DirectPatternSet::new(false, common::LayoutEngineKind::Docx, PdfOptimizeFor::Print);

    let registered = patterns
      .register(fill, 243.125, 101.681_526, 792.0, &mut images, &mut refs)
      .unwrap();
    let same_cell = patterns
      .register(fill, 245.0, 101.9, 792.0, &mut images, &mut refs)
      .unwrap();
    assert_eq!(registered, same_cell);

    let mut pdf = Pdf::new();
    patterns.write_objects(&mut pdf).unwrap();
    images.write_objects(&mut pdf).unwrap();
    let bytes = pdf.finish();
    let source = String::from_utf8_lossy(&bytes);
    assert!(source.contains("/PatternType 1"));
    assert!(source.contains("/PaintType 1"));
    assert!(source.contains("/TilingType 2"));
    assert!(source.contains("/BBox [0 0 16 16]"));
    assert!(source.contains("/XStep 16"));
    assert!(source.contains("/YStep 16"));
    assert!(source.contains("/Matrix [0.375 0 0 0.375 240 696]"));
    assert!(source.contains("q 16 0 0 16 0 0 cm/Im0 Do\nQ"));
    assert!(!source.contains("/Interpolate true"));
  }

  #[test]
  fn word_screen_pattern_uses_the_quality_owned_seven_pixel_lattice() {
    let fill = common::PatternFill::drawingml(
      EmfPlusHatchStyle::LightVertical,
      color(155, 187, 89, 204),
      color(255, 255, 255, 204),
    );
    let mut refs = RefAllocator::default();
    let mut images = DirectImageSet::default();
    let mut patterns = DirectPatternSet::new(
      false,
      common::LayoutEngineKind::Docx,
      PdfOptimizeFor::Screen,
    );
    patterns
      .register(fill, 367.197_72, 0.4, 792.0, &mut images, &mut refs)
      .unwrap();

    let mut pdf = Pdf::new();
    patterns.write_objects(&mut pdf).unwrap();
    images.write_objects(&mut pdf).unwrap();
    let bytes = pdf.finish();
    let source = String::from_utf8_lossy(&bytes);
    assert!(source.contains("/BBox [0 0 7 7]"));
    assert!(source.contains("/XStep 7"));
    assert!(source.contains("/YStep 7"));
    assert!(source.contains("/Matrix [0.85714 0 0 0.85714 366 792]"));
    assert!(source.contains("q 7 0 0 7 0 0 cm/Im0 Do\nQ"));

    let pptx_screen = DirectPatternSet::new(
      false,
      common::LayoutEngineKind::Pptx,
      PdfOptimizeFor::Screen,
    );
    assert_eq!(
      pptx_screen.resolved_sampling(fill),
      PatternSampling {
        image_size_px: [16; 2],
        tile_repetitions: 1,
      }
    );
    let bitmap = common::PatternFill::bitmap8(
      [0xAA; 8],
      8_000,
      color(0, 0, 0, 255),
      color(255, 255, 255, 255),
    );
    assert_eq!(
      patterns.resolved_sampling(bitmap),
      PatternSampling {
        image_size_px: [8; 2],
        tile_repetitions: 1,
      }
    );
  }

  #[test]
  fn worksheet_screen_hatch_keeps_the_last_sample_on_each_reflected_axis() {
    let mut fill = common::PatternFill::drawingml(
      EmfPlusHatchStyle::Weave,
      color(0, 0, 0, 255),
      color(255, 255, 255, 255),
    );
    let screen = DirectPatternSet::new(
      false,
      common::LayoutEngineKind::Xlsx,
      PdfOptimizeFor::Screen,
    );
    let print = DirectPatternSet::new(false, common::LayoutEngineKind::Xlsx, PdfOptimizeFor::Print);
    for (axes, size) in [
      ([false, false], [7, 7]),
      ([true, false], [8, 7]),
      ([false, true], [7, 8]),
    ] {
      fill.bitmap_sampling.reflected_axes = axes;
      assert_eq!(print.resolved_sampling(fill).image_size_px, [16; 2]);
      let sampling = screen.resolved_sampling(fill);
      let image = pattern_tile_image(fill, sampling).unwrap();
      assert_eq!([image.direct().width, image.direct().height], size);
      let (units, matrix) = resolved_pattern_geometry(fill, sampling, 0., 0., 792.).unwrap();
      assert_eq!(units, size.map(|n| n as f32));
      assert!((matrix[0] * units[0] - 6.).abs() < 0.0001);
      assert!((matrix[3] * units[1] - 6.).abs() < 0.0001);
    }
  }

  #[test]
  fn worksheet_pattern_keeps_page_phase_across_cell_origins() {
    let mut fill = common::PatternFill::bitmap8(
      [0x18, 0x30, 0x60, 0xc0, 0x81, 0x03, 0x06, 0x0c],
      960,
      color(0, 0, 0, 255),
      color(255, 255, 255, 255),
    );
    let sampling = PatternSampling {
      image_size_px: [8; 2],
      tile_repetitions: 1,
    };
    let local = resolved_pattern_geometry(fill, sampling, 54.0, 87.3, 841.92).unwrap();
    fill.page_origin = true;
    let first = resolved_pattern_geometry(fill, sampling, 54.0, 87.3, 841.92).unwrap();
    let second = resolved_pattern_geometry(fill, sampling, 106.32, 103.68, 841.92).unwrap();
    assert_eq!(first, second);
    assert_eq!(first, ([8.0; 2], [0.12, 0.0, 0.0, 0.12, 0.0, 841.92]));
    assert_ne!(first, local);
  }

  #[test]
  fn pattern_alpha_is_owned_by_the_tile_image_soft_mask() {
    let fill = common::PatternFill::bitmap8(
      [0xAA; 8],
      8_000,
      color(255, 0, 0, 128),
      color(0, 0, 255, 64),
    );
    let mut refs = RefAllocator::default();
    let mut images = DirectImageSet::default();
    let mut patterns =
      DirectPatternSet::new(false, common::LayoutEngineKind::Docx, PdfOptimizeFor::Print);
    patterns
      .register(fill, 0.0, 0.0, 792.0, &mut images, &mut refs)
      .unwrap();

    let mut pdf = Pdf::new();
    patterns.write_objects(&mut pdf).unwrap();
    images.write_objects(&mut pdf).unwrap();
    let bytes = pdf.finish();
    let source = String::from_utf8_lossy(&bytes);
    assert!(source.contains("/SMask"));
    assert!(source.contains("/DeviceGray"));
  }

  #[test]
  fn invalid_zero_sized_pattern_is_rejected_before_pdf_writer() {
    let fill =
      common::PatternFill::bitmap8([0; 8], 0, color(0, 0, 0, 255), color(255, 255, 255, 255));
    assert!(matches!(
      DirectPatternSet::validate(fill),
      Err(PdfError::Writer(message)) if message.contains("cell size")
    ));
  }
}
