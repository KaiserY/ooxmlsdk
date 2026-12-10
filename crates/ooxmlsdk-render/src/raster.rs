//! Device-space paths and premultiplied bitmap rendering.

use kurbo::{Affine, BezPath};
use tiny_skia_path::{Path, PathSegment, Point, Transform};
use vello_cpu::{Pixmap, RenderContext, RenderSettings, Resources};

mod surface;

pub use surface::{RasterPaint, Surface, associate, path_coverage, unassociate};
pub use vello_cpu::color::{AlphaColor, Srgb};
pub use vello_cpu::peniko::{ColorStop, Extend, Gradient, ImageQuality, InterpolationAlphaSpace};

/// Widens a six-element f32 transform without changing its axis order.
pub fn affine(transform: Transform) -> Affine {
  Affine::new(
    [
      transform.sx,
      transform.ky,
      transform.kx,
      transform.sy,
      transform.tx,
      transform.ty,
    ]
    .map(f64::from),
  )
}

/// Copies an outline into kurbo, keeping its original Bézier segments.
pub fn bezier(path: &Path) -> BezPath {
  let mut outline = BezPath::new();
  let point = |p: Point| (f64::from(p.x), f64::from(p.y));
  for segment in path.segments() {
    match segment {
      PathSegment::MoveTo(p) => outline.move_to(point(p)),
      PathSegment::LineTo(p) => outline.line_to(point(p)),
      PathSegment::QuadTo(p, q) => outline.quad_to(point(p), point(q)),
      PathSegment::CubicTo(p, q, r) => outline.curve_to(point(p), point(q), point(r)),
      PathSegment::Close => outline.close_path(),
    }
  }
  outline
}

pub(crate) fn render_context(width: u16, height: u16) -> RenderContext {
  // Fixed-output documents already parallelize separate conversions.
  RenderContext::new_with(
    width,
    height,
    RenderSettings {
      num_threads: 0,
      ..RenderSettings::default()
    },
  )
}

pub(crate) fn render_pixmap(mut ctx: RenderContext, resources: &mut Resources) -> Pixmap {
  ctx.flush();
  let mut pixmap = Pixmap::new(ctx.width(), ctx.height());
  ctx.render(&mut pixmap, resources);
  pixmap
}
