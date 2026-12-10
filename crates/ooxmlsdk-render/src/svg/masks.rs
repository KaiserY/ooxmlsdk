use kurbo::{Affine, Rect, Shape};
use vello_cpu::color::palette::css::WHITE;
use vello_cpu::color::{LinearSrgb, PremulColor, Srgb};
use vello_cpu::peniko::Fill;
use vello_cpu::{Mask, RenderContext, Resources};

use super::{affine, bezier, draw_group, fill_rule, render_svg_layer};

pub(super) fn clip_mask(
  resources: &mut Resources,
  target: (u16, u16),
  clip: &usvg::ClipPath,
  transform: Affine,
) -> Option<Mask> {
  let parent = if let Some(parent) = clip.clip_path() {
    Some(clip_mask(resources, target, parent, transform)?)
  } else {
    None
  };
  let clipped = parent.is_some();
  let pixmap = render_svg_layer(resources, target, |ctx, resources| {
    if let Some(mask) = parent {
      ctx.push_mask_layer(mask);
    }
    draw_clip_group(
      ctx,
      resources,
      clip.root(),
      transform * affine(clip.transform()),
    )?;
    if clipped {
      ctx.pop_layer();
    }
    Some(())
  })?;
  Some(Mask::new_alpha(&pixmap))
}

fn draw_clip_group(
  ctx: &mut RenderContext,
  resources: &mut Resources,
  group: &usvg::Group,
  transform: Affine,
) -> Option<()> {
  let transform = transform * affine(group.transform());
  if let Some(clip) = group.clip_path() {
    let target = (ctx.width(), ctx.height());
    ctx.push_mask_layer(clip_mask(resources, target, clip, transform)?);
  }
  for node in group.children() {
    match node {
      usvg::Node::Group(child) => draw_clip_group(ctx, resources, child, transform)?,
      usvg::Node::Text(text) => draw_clip_group(ctx, resources, text.flattened(), transform)?,
      usvg::Node::Path(path) if path.is_visible() => {
        // Clip outlines form a union, independently of each outline's fill rule.
        ctx.set_transform(transform);
        ctx
          .set_aliasing_threshold((!path.rendering_mode().use_shape_antialiasing()).then_some(127));
        ctx.set_fill_rule(
          path
            .fill()
            .map_or(Fill::NonZero, |fill| fill_rule(fill.rule())),
        );
        ctx.set_paint(WHITE);
        ctx.fill_path(&bezier(path.data()));
      }
      _ => {}
    }
  }
  if group.clip_path().is_some() {
    ctx.pop_layer();
  }
  Some(())
}

pub(super) fn svg_mask(
  resources: &mut Resources,
  target: (u16, u16),
  mask: &usvg::Mask,
  transform: Affine,
) -> Option<Mask> {
  let rect = mask.rect();
  let region = Rect::new(
    f64::from(rect.left()),
    f64::from(rect.top()),
    f64::from(rect.right()),
    f64::from(rect.bottom()),
  );
  let pixmap = render_svg_layer(resources, target, |ctx, resources| {
    let parent = if let Some(parent) = mask.mask() {
      Some(svg_mask(resources, target, parent, transform)?)
    } else {
      None
    };
    ctx.set_transform(transform);
    ctx.push_layer(Some(&region.to_path(0.1)), None, None, parent, None);
    draw_group(ctx, resources, mask.root(), transform)?;
    ctx.pop_layer();
    Some(())
  })?;
  Some(match mask.kind() {
    usvg::MaskType::Alpha => Mask::new_alpha(&pixmap),
    usvg::MaskType::Luminance
      if mask.color_interpolation() == usvg::ColorInterpolation::LinearRGB =>
    {
      let alpha = pixmap
        .data()
        .iter()
        .map(|pixel| {
          let encoded =
            [pixel.r, pixel.g, pixel.b, pixel.a].map(|channel| f32::from(channel) / 255.0);
          let [r, g, b, _] = PremulColor::<Srgb>::new(encoded)
            .convert::<LinearSrgb>()
            .components;
          ((r * 0.2126 + g * 0.7152 + b * 0.0722) * 255.0).round() as u8
        })
        .collect();
      Mask::from_parts(alpha, target.0, target.1)
    }
    usvg::MaskType::Luminance => Mask::new_luminance(&pixmap),
  })
}
