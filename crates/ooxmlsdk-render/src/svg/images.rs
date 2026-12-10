use std::{io::Cursor, sync::Arc};

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use kurbo::{Affine, Rect};
use vello_cpu::peniko::{Extend, Fill, ImageAlphaType, ImageQuality, ImageSampler};
use vello_cpu::{Image, ImageSource, PixelMetadata, Pixmap, RenderContext, Resources};

use super::{affine, draw_group, raster_size, render_svg_layer};

pub(super) fn draw_image(
  ctx: &mut RenderContext,
  resources: &mut Resources,
  image: &usvg::Image,
  transform: Affine,
) -> Option<()> {
  if !image.is_visible() {
    return Some(());
  }
  if let usvg::ImageKind::SVG(tree) = image.kind() {
    // The contents of an embedded SVG share their own blending backdrop.
    ctx.push_blend_layer(Default::default());
    draw_group(ctx, resources, tree.root(), transform)?;
    ctx.pop_layer();
    return Some(());
  }

  let Some(pixmap) = decode_image(image.kind()) else {
    return Some(());
  };
  let quality = match image.rendering_mode() {
    usvg::ImageRendering::OptimizeSpeed
    | usvg::ImageRendering::CrispEdges
    | usvg::ImageRendering::Pixelated => ImageQuality::Low,
    usvg::ImageRendering::Smooth => ImageQuality::Medium,
    usvg::ImageRendering::OptimizeQuality | usvg::ImageRendering::HighQuality => ImageQuality::High,
  };
  let image_rect = Rect::new(
    0.0,
    0.0,
    f64::from(pixmap.width()),
    f64::from(pixmap.height()),
  );
  ctx.set_transform(transform);
  ctx.reset_paint_transform();
  ctx.set_aliasing_threshold(None);
  ctx.set_fill_rule(Fill::NonZero);
  ctx.set_paint(image_paint(pixmap).with_quality(quality));
  ctx.fill_rect(&image_rect);
  Some(())
}

fn decode_image(kind: &usvg::ImageKind) -> Option<Pixmap> {
  let (data, format) = match kind {
    usvg::ImageKind::JPEG(data) => (data, ImageFormat::Jpeg),
    usvg::ImageKind::PNG(data) => (data, ImageFormat::Png),
    usvg::ImageKind::GIF(data) => (data, ImageFormat::Gif),
    usvg::ImageKind::WEBP(data) => (data, ImageFormat::WebP),
    usvg::ImageKind::SVG(_) => return None,
  };
  let decoder = ImageReader::with_format(Cursor::new(data.as_slice()), format)
    .into_decoder()
    .ok()?;
  let (width, height) = decoder.dimensions();
  let (width, height) = raster_size(width, height)?;
  let rgba = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
  let bytes = rgba.into_raw().into_boxed_slice().into_vec();
  Some(Pixmap::from_parts(
    bytes,
    width,
    height,
    PixelMetadata::new(ImageAlphaType::Alpha, true),
  ))
}

pub(super) fn set_pattern(
  ctx: &mut RenderContext,
  resources: &mut Resources,
  pattern: &usvg::Pattern,
  opacity: f32,
  transform: Affine,
) -> Option<()> {
  let tile_transform = affine(pattern.transform());
  let [a, b, c, d, _, _] = (transform * tile_transform).as_coeffs();
  let rect = pattern.rect();
  let tile_width = f64::from(rect.width());
  let tile_height = f64::from(rect.height());
  let (width, height) = raster_size(
    (tile_width * a.hypot(b)).round().max(1.0) as u32,
    (tile_height * c.hypot(d)).round().max(1.0) as u32,
  )?;
  // Keep the repeated tile's period in SVG units even if its raster size
  // rounded to a different device-pixel boundary.
  let sx = f64::from(width) / tile_width;
  let sy = f64::from(height) / tile_height;
  let tile = render_svg_layer(resources, (width, height), |ctx, resources| {
    draw_group(
      ctx,
      resources,
      pattern.root(),
      Affine::scale_non_uniform(sx, sy),
    )
  })?;
  ctx.set_paint_transform(
    tile_transform
      * Affine::translate((f64::from(rect.x()), f64::from(rect.y())))
      * Affine::scale_non_uniform(sx.recip(), sy.recip()),
  );
  ctx.set_paint(
    image_paint(tile)
      .with_extend(Extend::Repeat)
      .with_quality(ImageQuality::High)
      .with_alpha(opacity),
  );
  Some(())
}

pub(super) fn image_paint(pixmap: Pixmap) -> Image {
  Image {
    image: ImageSource::Pixmap(Arc::new(pixmap)),
    sampler: ImageSampler::default(),
  }
}
