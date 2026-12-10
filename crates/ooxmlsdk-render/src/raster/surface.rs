use std::sync::Arc;

use image::{GrayImage, RgbaImage};
use kurbo::{Affine, BezPath, Rect as DeviceRect};
use tiny_skia_path::{Path, PathBuilder, PathStroker, Rect, Stroke, Transform};
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::peniko::{Extend, Fill, Gradient, ImageAlphaType, ImageQuality, ImageSampler};
use vello_cpu::{
  Image, ImageSource, PaintType, PixelMetadata, Pixmap, PixmapMut, RasterizerSettings,
  RenderContext, Resources, TargetInit,
};

use super::{affine, bezier, render_context, render_pixmap};
use crate::coverage::{FillRule, empty_mask, point_sample_mask};

const TILE_SIDE: u32 = 2048;

/// Associated sRGB paint with a local paint-to-path transform.
#[derive(Clone, Debug)]
pub struct RasterPaint {
  brush: PaintType,
  transform: Affine,
  pub anti_alias: bool,
}

impl RasterPaint {
  pub fn rgba8([r, g, b, a]: [u8; 4]) -> Self {
    Self::solid(AlphaColor::from_rgba8(r, g, b, a))
  }

  pub fn solid(color: AlphaColor<Srgb>) -> Self {
    Self {
      brush: PaintType::Solid(color),
      transform: Affine::IDENTITY,
      anti_alias: true,
    }
  }

  pub fn linear_gradient(gradient: Gradient) -> Self {
    Self {
      brush: gradient.into(),
      transform: Affine::IDENTITY,
      anti_alias: true,
    }
  }

  pub fn image(
    surface: Surface,
    extend: Extend,
    quality: ImageQuality,
    transform: Transform,
  ) -> Option<Self> {
    let image = Image {
      image: ImageSource::Pixmap(Arc::new(surface.into_pixmap()?)),
      sampler: ImageSampler::default()
        .with_extend(extend)
        .with_quality(quality),
    };
    Some(Self {
      brush: image.into(),
      transform: affine(transform),
      anti_alias: true,
    })
  }

  pub fn transform(&mut self, transform: Transform) {
    self.transform = affine(transform) * self.transform;
  }
}

/// A row-major premultiplied sRGB bitmap that allows CPU pixel edits between draws.
pub struct Surface {
  width: u32,
  height: u32,
  bytes: Vec<u8>,
}

impl Surface {
  pub fn new(width: u32, height: u32) -> Option<Self> {
    if width == 0 || height == 0 {
      return None;
    }
    let len = (width as usize)
      .checked_mul(height as usize)?
      .checked_mul(4)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).ok()?;
    bytes.resize(len, 0);
    Some(Self {
      width,
      height,
      bytes,
    })
  }

  pub fn from_rgba(rgba: RgbaImage) -> Self {
    let (width, height) = rgba.dimensions();
    let mut bytes = rgba.into_raw();
    for pixel in bytes.as_chunks_mut::<4>().0 {
      *pixel = associate(*pixel);
    }
    Self {
      width,
      height,
      bytes,
    }
  }

  pub fn width(&self) -> u32 {
    self.width
  }

  pub fn height(&self) -> u32 {
    self.height
  }

  pub fn data(&self) -> &[u8] {
    &self.bytes
  }

  pub fn data_mut(&mut self) -> &mut [u8] {
    &mut self.bytes
  }

  pub fn pixels(&self) -> &[[u8; 4]] {
    self.bytes.as_chunks::<4>().0
  }

  pub fn pixels_mut(&mut self) -> &mut [[u8; 4]] {
    self.bytes.as_chunks_mut::<4>().0
  }

  pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
    if x >= self.width || y >= self.height {
      return None;
    }
    self
      .pixels()
      .get(y as usize * self.width as usize + x as usize)
      .copied()
  }

  pub fn into_premultiplied(self) -> Vec<u8> {
    self.bytes
  }

  pub fn into_rgba(mut self) -> RgbaImage {
    for pixel in self.pixels_mut() {
      *pixel = unassociate(*pixel);
    }
    RgbaImage::from_raw(self.width, self.height, self.bytes)
      .expect("surface has exactly four bytes per pixel")
  }

  fn into_pixmap(self) -> Option<Pixmap> {
    if self.width == 0 || self.height == 0 {
      return None;
    }
    Some(Pixmap::from_parts(
      self.bytes.into_boxed_slice().into_vec(),
      u16::try_from(self.width).ok()?,
      u16::try_from(self.height).ok()?,
      PixelMetadata::new(ImageAlphaType::AlphaPremultiplied, true),
    ))
  }

  pub fn fill(&mut self, color: AlphaColor<Srgb>) {
    let rgba = color.premultiply().to_rgba8().to_u8_array();
    self.pixels_mut().fill(rgba);
  }

  pub fn fill_path(
    &mut self,
    path: &Path,
    paint: &RasterPaint,
    rule: FillRule,
    transform: Transform,
  ) {
    let Some(path) = path.clone().transform(transform) else {
      return;
    };
    self.fill_outline(&bezier(&path), paint, rule, affine(transform));
  }

  pub fn stroke_path(
    &mut self,
    path: &Path,
    paint: &RasterPaint,
    stroke: &Stroke,
    transform: Transform,
  ) {
    let scale = PathStroker::compute_resolution_scale(&transform);
    let dashed;
    let path = if let Some(dash) = &stroke.dash {
      let Some(path) = path.dash(dash, scale) else {
        return;
      };
      dashed = path;
      &dashed
    } else {
      path
    };
    if let Some(outline) = path.stroke(stroke, scale) {
      self.fill_path(&outline, paint, FillRule::Winding, transform);
    }
  }

  pub fn fill_rect(&mut self, rect: Rect, paint: &RasterPaint, transform: Transform) {
    self.fill_path(
      &PathBuilder::from_rect(rect),
      paint,
      FillRule::Winding,
      transform,
    );
  }

  /// Draws device-space quads in painter order with one scene per surface tile.
  pub fn fill_quads(&mut self, quads: impl Iterator<Item = ([(f32, f32); 4], [u8; 4])> + Clone) {
    let bounds = DeviceRect::new(0.0, 0.0, f64::from(self.width), f64::from(self.height));
    self.draw_regions(bounds, None, |ctx, shift| {
      ctx.set_transform(shift);
      let mut path = BezPath::new();
      for ([first, rest @ ..], [r, g, b, a]) in quads.clone() {
        path.truncate(0);
        path.move_to((f64::from(first.0), f64::from(first.1)));
        for point in rest {
          path.line_to((f64::from(point.0), f64::from(point.1)));
        }
        path.close_path();
        ctx.set_paint(AlphaColor::from_rgba8(r, g, b, a));
        ctx.fill_path(&path);
      }
    });
  }

  pub fn paint_mask(&mut self, mask: &GrayImage, paint: &RasterPaint) {
    if mask.dimensions() != (self.width, self.height) {
      return;
    }
    self.paint_mask_at(mask, paint, 0, 0);
  }

  fn paint_mask_at(&mut self, mask: &GrayImage, paint: &RasterPaint, left: u32, top: u32) {
    let width = mask.width() as usize;
    if let PaintType::Solid(color) = paint.brush {
      let rgba = color.premultiply().to_rgba8().to_u8_array();
      let stride = self.width as usize;
      for (row, coverage) in mask.as_raw().chunks_exact(width).enumerate() {
        let start = (top as usize + row) * stride + left as usize;
        for (dst, &alpha) in self.pixels_mut()[start..start + width]
          .iter_mut()
          .zip(coverage)
        {
          source_over(dst, rgba, alpha);
        }
      }
      return;
    }
    let bounds = DeviceRect::new(
      f64::from(left),
      f64::from(top),
      f64::from(left + mask.width()),
      f64::from(top + mask.height()),
    );
    self.draw_regions(bounds, Some(mask), |ctx, shift| {
      ctx.set_paint(paint.brush.clone());
      ctx.set_paint_transform(shift * paint.transform);
      ctx.fill_rect(&DeviceRect::new(
        0.0,
        0.0,
        f64::from(ctx.width()),
        f64::from(ctx.height()),
      ));
    });
  }

  pub fn apply_mask(&mut self, mask: &GrayImage) {
    if mask.dimensions() != (self.width, self.height) {
      return;
    }
    for (pixel, &coverage) in self.pixels_mut().iter_mut().zip(mask.as_raw()) {
      *pixel = pixel.map(|channel| scale(channel, coverage));
    }
  }

  pub fn composite(&mut self, source: &Self, mask: Option<&GrayImage>) {
    if (self.width, self.height) != (source.width, source.height) {
      return;
    }
    if let Some(mask) = mask {
      if mask.dimensions() != (self.width, self.height) {
        return;
      }
      for ((dst, &src), &alpha) in self
        .pixels_mut()
        .iter_mut()
        .zip(source.pixels())
        .zip(mask.as_raw())
      {
        source_over(dst, src, alpha);
      }
    } else {
      for (dst, &src) in self.pixels_mut().iter_mut().zip(source.pixels()) {
        source_over(dst, src, 255);
      }
    }
  }

  fn fill_outline(
    &mut self,
    path: &BezPath,
    paint: &RasterPaint,
    rule: FillRule,
    user_to_device: Affine,
  ) {
    let bounds = path.control_box();
    let paint_transform = user_to_device * paint.transform;
    if paint.anti_alias {
      self.draw_regions(bounds, None, |ctx, shift| {
        ctx.set_transform(shift);
        ctx.set_fill_rule(vello_rule(rule));
        ctx.set_paint(paint.brush.clone());
        ctx.set_paint_transform(paint_transform);
        ctx.fill_path(path);
      });
    } else if let Some([left, top, right, bottom]) = self.pixel_bounds(bounds)
      && let Some(mask) = point_sample_mask(
        path,
        right - left,
        bottom - top,
        rule,
        [f64::from(left) + 0.5, f64::from(top) + 0.5],
      )
    {
      self.paint_mask_at(
        &mask,
        &RasterPaint {
          transform: paint_transform,
          ..paint.clone()
        },
        left,
        top,
      );
    }
  }

  fn pixel_bounds(&self, bounds: DeviceRect) -> Option<[u32; 4]> {
    if !bounds.is_finite() {
      return None;
    }
    let left = (bounds.x0.floor() as u32).min(self.width);
    let top = (bounds.y0.floor() as u32).min(self.height);
    let right = (bounds.x1.ceil() as u32).min(self.width);
    let bottom = (bounds.y1.ceil() as u32).min(self.height);
    (right > left && bottom > top).then_some([left, top, right, bottom])
  }

  fn draw_regions(
    &mut self,
    bounds: DeviceRect,
    mask: Option<&GrayImage>,
    mut draw: impl FnMut(&mut RenderContext, Affine),
  ) {
    let Some([left, top, right, bottom]) = self.pixel_bounds(bounds) else {
      return;
    };
    let stride = self.width as usize;
    let mut resources = Resources::new();
    for y in (top..bottom).step_by(TILE_SIDE as usize) {
      let height = (bottom - y).min(TILE_SIDE) as u16;
      for x in (left..right).step_by(TILE_SIDE as usize) {
        let width = (right - x).min(TILE_SIDE) as u16;
        let mut ctx = render_context(width, height);
        draw(&mut ctx, Affine::translate((-f64::from(x), -f64::from(y))));
        let first = y as usize * stride + x as usize;
        if x == 0 && u32::from(width) == self.width && mask.is_none() {
          let end = first + usize::from(height) * stride;
          let target = PixmapMut::new(width, height, &mut self.bytes[first * 4..end * 4])
            .expect("render region covers complete surface rows");
          ctx.flush();
          ctx.render_with(
            target,
            &mut resources,
            RasterizerSettings {
              target_init: TargetInit::SrcOver,
              ..RasterizerSettings::default()
            },
          );
          continue;
        }
        let layer = render_pixmap(ctx, &mut resources);
        for (line, pixels) in layer.data().chunks_exact(usize::from(width)).enumerate() {
          let start = first + line * stride;
          let destination = &mut self.pixels_mut()[start..start + pixels.len()];
          if let Some(mask) = mask {
            let mask_row = (y - top) as usize + line;
            let mask_start = mask_row * mask.width() as usize + (x - left) as usize;
            let coverage = &mask.as_raw()[mask_start..mask_start + pixels.len()];
            for ((dst, src), &alpha) in destination.iter_mut().zip(pixels).zip(coverage) {
              source_over(dst, src.to_u8_array(), alpha);
            }
          } else {
            for (dst, src) in destination.iter_mut().zip(pixels) {
              source_over(dst, src.to_u8_array(), 255);
            }
          }
        }
      }
    }
  }
}

pub fn associate([r, g, b, a]: [u8; 4]) -> [u8; 4] {
  [scale(r, a), scale(g, a), scale(b, a), a]
}

pub fn unassociate([r, g, b, a]: [u8; 4]) -> [u8; 4] {
  if matches!(a, 0 | 255) {
    return [r, g, b, a];
  }
  let alpha = f64::from(a) / 255.0;
  let [r, g, b] = [r, g, b].map(|channel| (f64::from(channel) / alpha + 0.5) as u8);
  [r, g, b, a]
}

fn scale(value: u8, alpha: u8) -> u8 {
  let product = u16::from(value) * u16::from(alpha) + 128;
  ((product + (product >> 8)) >> 8) as u8
}

fn source_over(destination: &mut [u8; 4], mut source: [u8; 4], mask: u8) {
  if mask == 0 || source[3] == 0 {
    return;
  }
  if mask != 255 {
    source = source.map(|value| scale(value, mask));
  }
  let inverse = 255 - source[3];
  for (dst, src) in destination.iter_mut().zip(source) {
    *dst = src.saturating_add(scale(*dst, inverse));
  }
}

fn vello_rule(rule: FillRule) -> Fill {
  match rule {
    FillRule::Winding => Fill::NonZero,
    FillRule::EvenOdd => Fill::EvenOdd,
  }
}

pub fn path_coverage(
  path: &Path,
  size: (u32, u32),
  rule: FillRule,
  antialias: bool,
  transform: Transform,
) -> Option<GrayImage> {
  let (width, height) = size;
  if antialias {
    let mut bitmap = Surface::new(width, height)?;
    bitmap.fill_path(
      path,
      &RasterPaint::solid(AlphaColor::BLACK),
      rule,
      transform,
    );
    let alpha = bitmap.pixels().iter().map(|pixel| pixel[3]).collect();
    GrayImage::from_raw(width, height, alpha)
  } else {
    let Some(path) = path.clone().transform(transform) else {
      return empty_mask(width, height);
    };
    point_sample_mask(&bezier(&path), width, height, rule, [0.5; 2])
  }
}
