//! Bitmap output from a normalized SVG tree.

use kurbo::{Affine, BezPath};
use tiny_skia_path::{PathStroker, Transform};
use vello_cpu::color::{AlphaColor, ColorSpaceTag, Srgb};
use vello_cpu::peniko::{
  BlendMode, ColorStop, Compose, Extend, Fill, Gradient, ImageAlphaType, InterpolationAlphaSpace,
  Mix,
};
use vello_cpu::{Pixmap, RenderContext, Resources};

use crate::raster::{affine, bezier, render_context, render_pixmap};

mod filters;
mod images;
mod masks;

/// Rasterizes a normalized SVG into premultiplied sRGB RGBA8.
pub fn rasterize(tree: &usvg::Tree, width: u32, height: u32) -> Option<Vec<u8>> {
  let target = raster_size(width, height)?;
  let (width, height) = target;
  let size = tree.size();
  let transform = Affine::scale_non_uniform(
    f64::from(f32::from(width) / size.width()),
    f64::from(f32::from(height) / size.height()),
  );
  let mut resources = Resources::new();
  let pixmap = render_svg_layer(&mut resources, target, |ctx, resources| {
    draw_group(ctx, resources, tree.root(), transform)
  })?;
  Some(pixmap.take_rgba8(ImageAlphaType::AlphaPremultiplied))
}

fn raster_size(width: u32, height: u32) -> Option<(u16, u16)> {
  (width != 0 && height != 0 && u64::from(width) * u64::from(height) <= 16_777_216)
    .then_some((u16::try_from(width).ok()?, u16::try_from(height).ok()?))
}

fn render_svg_layer(
  resources: &mut Resources,
  (width, height): (u16, u16),
  draw: impl FnOnce(&mut RenderContext, &mut Resources) -> Option<()>,
) -> Option<Pixmap> {
  let mut ctx = render_context(width, height);
  draw(&mut ctx, resources)?;
  Some(render_pixmap(ctx, resources))
}

fn draw_group(
  ctx: &mut RenderContext,
  resources: &mut Resources,
  group: &usvg::Group,
  transform: Affine,
) -> Option<()> {
  if group.opacity().get() == 0.0 {
    return Some(());
  }
  let transform = transform * affine(group.transform());
  let target = (ctx.width(), ctx.height());
  if group.should_isolate() {
    let mut outline = None;
    let mut clip_mask = None;
    if let Some(clip) = group.clip_path() {
      if let Some((path, rule)) = clip_outline(clip) {
        ctx.set_fill_rule(rule);
        outline = Some(path);
      } else {
        clip_mask = Some(masks::clip_mask(resources, target, clip, transform)?);
      }
    }
    ctx.set_transform(transform);
    ctx.set_aliasing_threshold(None);
    ctx.push_layer(
      outline.as_ref(),
      Some(blend_mode(group.blend_mode())),
      Some(group.opacity().get()),
      clip_mask,
      None,
    );
    if let Some(mask) = group.mask() {
      ctx.push_mask_layer(masks::svg_mask(resources, target, mask, transform)?);
    }
  }

  if group.filters().is_empty() {
    draw_children(ctx, resources, group, transform)?;
  } else {
    filters::draw_filtered_group(ctx, resources, group, transform)?;
  }

  if group.should_isolate() {
    if group.mask().is_some() {
      ctx.pop_layer();
    }
    ctx.pop_layer();
  }
  Some(())
}

fn draw_children(
  ctx: &mut RenderContext,
  resources: &mut Resources,
  group: &usvg::Group,
  transform: Affine,
) -> Option<()> {
  for node in group.children() {
    match node {
      usvg::Node::Group(group) => draw_group(ctx, resources, group, transform)?,
      usvg::Node::Text(text) => draw_group(ctx, resources, text.flattened(), transform)?,
      usvg::Node::Path(path) => draw_path(ctx, resources, path, transform)?,
      usvg::Node::Image(image) => images::draw_image(ctx, resources, image, transform)?,
    }
  }
  Some(())
}

fn clip_outline(clip: &usvg::ClipPath) -> Option<(BezPath, Fill)> {
  // Multiple clip shapes form a union. Concatenating their outlines can
  // cancel overlapping contours, so only lower a single outline here.
  if clip.clip_path().is_some() {
    return None;
  }
  let mut group = clip.root();
  let mut transform = affine(clip.transform());
  loop {
    transform *= affine(group.transform());
    if group.clip_path().is_some() {
      return None;
    }
    match group.children() {
      [usvg::Node::Group(child)] => group = child,
      [usvg::Node::Path(path)] if path.is_visible() => {
        let fill = path
          .fill()
          .map_or(Fill::NonZero, |fill| fill_rule(fill.rule()));
        return Some((transform * bezier(path.data()), fill));
      }
      _ => return None,
    }
  }
}

fn draw_path(
  ctx: &mut RenderContext,
  resources: &mut Resources,
  path: &usvg::Path,
  transform: Affine,
) -> Option<()> {
  if !path.is_visible() {
    return Some(());
  }
  ctx.set_transform(transform);
  ctx.set_aliasing_threshold((!path.rendering_mode().use_shape_antialiasing()).then_some(127));
  let fill = |ctx: &mut RenderContext, resources: &mut Resources| {
    if let Some(fill) = path.fill() {
      set_paint(
        ctx,
        resources,
        fill.paint(),
        fill.opacity().get(),
        transform,
      )?;
      ctx.set_fill_rule(fill_rule(fill.rule()));
      ctx.fill_path(&bezier(path.data()));
    }
    Some(())
  };
  let stroke = |ctx: &mut RenderContext, resources: &mut Resources| {
    if let Some(stroke) = path.stroke() {
      set_paint(
        ctx,
        resources,
        stroke.paint(),
        stroke.opacity().get(),
        transform,
      )?;
      let style = stroke.to_tiny_skia();
      let [a, b, c, d, e, f] = transform.as_coeffs();
      let scale = PathStroker::compute_resolution_scale(&Transform::from_row(
        a as f32, b as f32, c as f32, d as f32, e as f32, f as f32,
      ));
      let dashed;
      let data = if let Some(dash) = &style.dash {
        let Some(dashed_path) = path.data().dash(dash, scale) else {
          return Some(());
        };
        dashed = dashed_path;
        &dashed
      } else {
        path.data()
      };
      if let Some(outline) = data.stroke(&style, scale) {
        ctx.set_fill_rule(Fill::NonZero);
        ctx.fill_path(&bezier(&outline));
      }
    }
    Some(())
  };
  match path.paint_order() {
    usvg::PaintOrder::FillAndStroke => {
      fill(ctx, resources)?;
      stroke(ctx, resources)?;
    }
    usvg::PaintOrder::StrokeAndFill => {
      stroke(ctx, resources)?;
      fill(ctx, resources)?;
    }
  }
  Some(())
}

fn set_paint(
  ctx: &mut RenderContext,
  resources: &mut Resources,
  paint: &usvg::Paint,
  opacity: f32,
  transform: Affine,
) -> Option<()> {
  let (gradient, base) = match paint {
    usvg::Paint::Color(color) => {
      ctx.reset_paint_transform();
      ctx.set_paint(svg_color(*color, opacity));
      return Some(());
    }
    usvg::Paint::LinearGradient(gradient) => (
      Gradient::new_linear(
        (f64::from(gradient.x1()), f64::from(gradient.y1())),
        (f64::from(gradient.x2()), f64::from(gradient.y2())),
      ),
      &***gradient,
    ),
    usvg::Paint::RadialGradient(gradient) => (
      Gradient::new_two_point_radial(
        (f64::from(gradient.fx()), f64::from(gradient.fy())),
        gradient.fr().get(),
        (f64::from(gradient.cx()), f64::from(gradient.cy())),
        gradient.r().get(),
      ),
      &***gradient,
    ),
    usvg::Paint::Pattern(pattern) => {
      return images::set_pattern(ctx, resources, pattern, opacity, transform);
    }
  };
  let extend = match base.spread_method() {
    usvg::SpreadMethod::Pad => Extend::Pad,
    usvg::SpreadMethod::Reflect => Extend::Reflect,
    usvg::SpreadMethod::Repeat => Extend::Repeat,
  };
  let stops = base
    .stops()
    .iter()
    .map(|stop| {
      ColorStop::from((
        stop.offset().get(),
        svg_color(stop.color(), stop.opacity().get() * opacity),
      ))
    })
    .collect::<Vec<_>>();
  let color_space = match base.color_interpolation() {
    usvg::ColorInterpolation::SRGB => ColorSpaceTag::Srgb,
    usvg::ColorInterpolation::LinearRGB => ColorSpaceTag::LinearSrgb,
  };
  ctx.set_paint_transform(affine(base.transform()));
  ctx.set_paint(
    gradient
      .with_extend(extend)
      .with_interpolation_cs(color_space)
      .with_interpolation_alpha_space(InterpolationAlphaSpace::Unpremultiplied)
      .with_stops(stops.as_slice()),
  );
  Some(())
}

fn svg_color(color: usvg::Color, opacity: f32) -> AlphaColor<Srgb> {
  AlphaColor::from_rgba8(color.red, color.green, color.blue, 255).with_alpha(opacity)
}

fn fill_rule(rule: usvg::FillRule) -> Fill {
  match rule {
    usvg::FillRule::NonZero => Fill::NonZero,
    usvg::FillRule::EvenOdd => Fill::EvenOdd,
  }
}

fn blend_mode(mode: usvg::BlendMode) -> BlendMode {
  let mix = match mode {
    usvg::BlendMode::Normal => Mix::Normal,
    usvg::BlendMode::Multiply => Mix::Multiply,
    usvg::BlendMode::Screen => Mix::Screen,
    usvg::BlendMode::Overlay => Mix::Overlay,
    usvg::BlendMode::Darken => Mix::Darken,
    usvg::BlendMode::Lighten => Mix::Lighten,
    usvg::BlendMode::ColorDodge => Mix::ColorDodge,
    usvg::BlendMode::ColorBurn => Mix::ColorBurn,
    usvg::BlendMode::HardLight => Mix::HardLight,
    usvg::BlendMode::SoftLight => Mix::SoftLight,
    usvg::BlendMode::Difference => Mix::Difference,
    usvg::BlendMode::Exclusion => Mix::Exclusion,
    usvg::BlendMode::Hue => Mix::Hue,
    usvg::BlendMode::Saturation => Mix::Saturation,
    usvg::BlendMode::Color => Mix::Color,
    usvg::BlendMode::Luminosity => Mix::Luminosity,
    usvg::BlendMode::PlusLighter => return BlendMode::new(Mix::Normal, Compose::PlusLighter),
  };
  BlendMode::new(mix, Compose::SrcOver)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn parse(svg: &[u8]) -> usvg::Tree {
    usvg::Tree::from_data(svg, &usvg::Options::default(), &usvg::Resolvers::default()).unwrap()
  }

  #[test]
  fn clip_and_opacity_apply_to_the_composited_group() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="6" height="4">
      <defs><clipPath id="c"><rect x="2" y="1" width="3" height="2"/></clipPath></defs>
      <g clip-path="url(#c)" opacity=".5">
        <rect width="4" height="4" fill="#ff0000"/>
        <rect x="3" width="3" height="4" fill="#0000ff"/>
      </g>
    </svg>"##;
    let tree = parse(svg);
    let rgba = rasterize(&tree, 6, 4).unwrap();
    let row = &rgba[24..48];
    assert_eq!(&row[..8], &[0; 8]);
    assert_eq!(&row[8..12], &[128, 0, 0, 128]);
    assert_eq!(&row[12..20], &[0, 0, 128, 128, 0, 0, 128, 128]);
    assert_eq!(&row[20..], &[0; 4]);
  }

  #[test]
  fn clip_shapes_union_before_luminance_mask_and_group_opacity() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4">
      <defs>
        <clipPath id="c" clip-path="url(#limit)">
          <rect x="1" width="4" height="4"/>
          <rect x="3" width="4" height="4"/>
        </clipPath>
        <clipPath id="limit"><rect width="6" height="4"/></clipPath>
        <mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="8" height="4">
          <rect width="8" height="4" fill="black"/>
          <rect x="2" width="6" height="4" fill="white"/>
        </mask>
      </defs>
      <g clip-path="url(#c)" mask="url(#m)" opacity=".5">
        <rect width="8" height="4" fill="blue"/>
      </g>
    </svg>"##;
    let tree = parse(svg);
    let rgba = rasterize(&tree, 8, 4).unwrap();
    let row = &rgba[32..64];
    assert_eq!(&row[..8], &[0; 8]);
    assert_eq!(&row[8..24], &[0, 0, 128, 128].repeat(4));
    assert_eq!(&row[24..], &[0; 8]);
  }

  #[test]
  fn embedded_bitmap_reuses_its_alpha_inside_a_repeating_pattern() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="4">
      <defs>
        <pattern id="p" patternUnits="userSpaceOnUse" x="1" width="4" height="4">
          <image href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAAEUlEQVR4nGP4z8DQwMDw/z8ADX4DfuoeFyEAAAAASUVORK5CYII="
                 width="4" height="4" preserveAspectRatio="none" image-rendering="optimizeSpeed"/>
        </pattern>
      </defs>
      <rect width="12" height="4" fill="url(#p)"/>
    </svg>"##;
    let tree = parse(svg);
    let rgba = rasterize(&tree, 12, 4).unwrap();
    let row = &rgba[48..96];
    assert!(row[0] < row[2]);
    assert!(row[4] > row[6] && (128..=144).contains(&row[7]));
    assert!(row[12] < row[14] && row[15] > 239);
    assert_eq!(&row[..16], &row[16..32]);
    assert_eq!(&row[16..32], &row[32..48]);
  }

  #[test]
  fn filter_graph_retains_outside_ink_and_feeds_referenced_alpha() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">
      <defs>
        <filter id="f" filterUnits="userSpaceOnUse" x="-10" y="0" width="50" height="40">
          <feOffset in="SourceAlpha" dx="8" result="shifted"/>
          <feGaussianBlur in="shifted" stdDeviation="1" result="shadow"/>
          <feMerge><feMergeNode in="shadow"/><feMergeNode in="SourceGraphic"/></feMerge>
        </filter>
      </defs>
      <rect x="-5" y="5" width="10" height="20" fill="red" filter="url(#f)"/>
    </svg>"##;
    let rgba = rasterize(&parse(svg), 40, 40).unwrap();
    let row = &rgba[15 * 160..16 * 160];
    assert_eq!(&row[..4], &[255, 0, 0, 255]);
    assert!(row[7 * 4 + 3] > 240);
    assert_eq!(&row[7 * 4..7 * 4 + 3], &[0; 3]);
    assert!(row[13 * 4 + 3] > 0 && row[13 * 4 + 3] < 128);
    assert_eq!(&row[20 * 4..20 * 4 + 4], &[0; 4]);
  }
}
