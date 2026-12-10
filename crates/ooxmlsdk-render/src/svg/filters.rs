use filtra::cpu::{BufferPool, PixmapMut};
use kurbo::{Affine, Rect};
use vello_cpu::{RenderContext, Resources, peniko::ImageQuality};

use super::{draw_children, draw_group, images::image_paint, raster_size, render_svg_layer};

pub(super) fn draw_filtered_group(
  ctx: &mut RenderContext,
  resources: &mut Resources,
  group: &usvg::Group,
  transform: Affine,
) -> Option<()> {
  let Some(bounds) = group.layer_bounding_box() else {
    return Some(());
  };
  if !transform.is_finite() || transform.determinant() == 0.0 {
    return Some(());
  }

  let [a, b, c, d, _, _] = transform.as_coeffs();
  // Filter radii and offsets are defined in user space. Leave rotation and
  // shear for the final image draw while keeping exact axis-aligned placement.
  let (local, to_device) = if b == 0.0 && c == 0.0 {
    (transform, Affine::IDENTITY)
  } else {
    let local = Affine::scale_non_uniform(a.hypot(b), c.hypot(d));
    (local, transform * local.inverse())
  };
  let viewport = to_device.inverse().transform_rect_bbox(Rect::new(
    0.0,
    0.0,
    f64::from(ctx.width()),
    f64::from(ctx.height()),
  ));
  let bounds = local.transform_rect_bbox(Rect::new(
    f64::from(bounds.left()),
    f64::from(bounds.top()),
    f64::from(bounds.right()),
    f64::from(bounds.bottom()),
  ));
  if bounds.intersect(viewport).area() <= 0.0 {
    return Some(());
  }
  // Pixels just outside the viewport can feed a visible offset or blur.
  let bounds = bounds
    .intersect(viewport.inflate(viewport.width() * 2.0, viewport.height() * 2.0))
    .expand();
  let (width, height) = raster_size(bounds.width() as u32, bounds.height() as u32)?;
  let origin = bounds.origin().to_vec2();
  let local = Affine::translate(-origin) * local;
  let mut pixmap = render_svg_layer(resources, (width, height), |ctx, resources| {
    draw_children(ctx, resources, group, local)
  })?;
  let [sx, _, _, sy, tx, ty] = local.as_coeffs();
  let filter_transform = filtra::Transform::new(sx as f32, sy as f32, tx as f32, ty as f32);
  let (width, height) = (u32::from(width), u32::from(height));
  let mut pool = BufferPool::new(4);
  for filter in group.filters() {
    let target = PixmapMut::from_data(pixmap.data_as_u8_slice_mut(), width, height);
    let mut rendered_inputs = Some(());
    filtra::apply(
      filter,
      target,
      &mut pool,
      filter_transform,
      |image, region, pixels, bytes| {
        let result = (|| {
          let size = raster_size(pixels.width(), pixels.height())?;
          let transform = local.with_translation(kurbo::Vec2::new(
            f64::from(region.x) * sx + tx - f64::from(pixels.x0),
            f64::from(region.y) * sy + ty - f64::from(pixels.y0),
          ));
          let input = render_svg_layer(resources, size, |ctx, resources| {
            draw_group(ctx, resources, image, transform)
          })?;
          bytes.copy_from_slice(input.data_as_u8_slice());
          Some(())
        })();
        rendered_inputs = rendered_inputs.and(result);
      },
    );
    rendered_inputs?;
  }
  ctx.set_transform(to_device * Affine::translate(origin));
  ctx.reset_paint_transform();
  ctx.set_aliasing_threshold(None);
  let quality = if to_device == Affine::IDENTITY {
    ImageQuality::Low
  } else {
    ImageQuality::Medium
  };
  ctx.set_paint(image_paint(pixmap).with_quality(quality));
  ctx.fill_rect(&Rect::new(0.0, 0.0, f64::from(width), f64::from(height)));
  Some(())
}
