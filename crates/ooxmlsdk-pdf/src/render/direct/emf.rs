//! GDI pictures recorded in their own PDF coordinate system.

use super::super::{
  direct_svg::append_mapped_path,
  metafile::{EmfDrawingForm as Form, EmfTextEncoding, EmfTextFrame},
  paint::ImageItem,
};
use super::{
  Content, GlyphWriteContext, MetafileTransform, Name, PdfError, PreparedGlyph, PreparedPageWriter,
  Result, Str, fill_metafile_path, metafile_line_cap, register_metafile_bitmap,
  set_metafile_line_join, validate_metafile_pen_width,
};
use emfsdk_render::{
  MetafileCurveStroke as Pen, MetafileOutline as Outline, MetafileOutlinePaint as Paint,
  MetafileVectorDash as Dash, MetafileVectorDraw as Draw, MetafileVectorDrawing,
  MetafileVectorFillRule as FillRule, MetafileVectorLineCap as Cap, MetafileVectorLineJoin as Join,
  MetafileVectorPoint as Point,
};

use ooxmlsdk_layout::units::POINTS_PER_INCH;

// The fixed-output writer adds the last half decimal unit in FLOAT and
// truncates. A decimal tie can fall on either side at single precision.
pub(super) fn pdf(value: f32) -> f32 {
  if value == 0. || !value.is_finite() {
    return value;
  }
  // Office retains hundredths even for canvases wider than 1,000 pt.
  // These powers of ten are exact as f32. Compare the *input* in
  // double precision: 0.01f32 falls just below the decimal boundary.
  let magnitude = f64::from(value.abs());
  let (scale, half): (f64, f32) = if magnitude >= 100. {
    (1e2, 5e-3)
  } else if magnitude >= 10. {
    (1e3, 5e-4)
  } else if magnitude >= 1. {
    (1e4, 5e-5)
  } else if magnitude >= 0.1 {
    (1e5, 5e-6)
  } else if magnitude >= 0.01 {
    (1e6, 5e-7)
  } else if magnitude >= 0.001 {
    (1e7, 5e-8)
  } else if magnitude >= 0.0001 {
    (1e8, 5e-9)
  } else {
    (1e9, 5e-10)
  };
  let shifted = value.abs() + half;
  // Integer and fractional digits are emitted separately.
  let fraction = (shifted.fract() * scale as f32).trunc();
  let rounded = f64::from(shifted.trunc()) + f64::from(fraction) / scale;
  (rounded as f32).copysign(value)
}

// A one-inch square maps to three points on the page. Keep the independent
// products and the vertical reflection in the same order as the exporter.
// Rounding them together erases small cross terms that affect PDF sampling.
pub(super) fn placement(
  [left, top, right, bottom]: [f32; 4],
  page_height: f32,
) -> Option<[f32; 6]> {
  let y = page_height - bottom;
  let reflected = page_height - (top - (top - bottom));
  emfsdk_render::gdiplus_image_matrix(
    [0., 0., POINTS_PER_INCH, POINTS_PER_INCH],
    [[left, y], [right, reflected], [left, page_height - top]],
  )
  .map(|matrix| matrix.map(pdf))
}

/// A GetDC TextOut rotates about the recording baseline. Project each
/// font run and positioned cluster onto the same axis before PDF rounding.
#[derive(Clone, Copy)]
pub(super) struct TextTransform<'a> {
  vertical_advances: Option<&'a [f32]>,
  pub(super) height: f32,
  pub(super) encoding: EmfTextEncoding,
  pub(super) spacing_tolerance: Option<f32>,
  origin: [f32; 2],
  sin: f32,
  cos: f32,
  shear: f32,
}

impl<'a> TextTransform<'a> {
  pub(super) fn new(text: &'a EmfTextFrame, degrees: f32, origin: [f32; 2]) -> Self {
    let frame = &text.form.frame;
    // Classic TextOut tolerates half a projected recording interval
    // in thousandths of a point. Use the DC before page placement.
    let spacing_tolerance = text
      .recording_step
      .map(|s| frame.text_size_pt([s, 0.])[0] * 0.5);
    Self {
      vertical_advances: text.vertical_advances.as_deref(),
      spacing_tolerance,
      ..Self::at(frame.size_pt()[1], text.encoding, degrees, origin)
    }
  }

  fn at(height: f32, encoding: EmfTextEncoding, degrees: f32, origin: [f32; 2]) -> Self {
    let (sin, cos) = degrees.to_radians().sin_cos();
    Self {
      height,
      encoding,
      spacing_tolerance: None,
      vertical_advances: None,
      origin,
      sin,
      cos,
      shear: 0.,
    }
  }

  pub(super) fn synthesized(mut self, italic: bool) -> Self {
    // Office records the slant with the text matrix in the glyph's
    // baseline coordinates. A page transform changes hinted edges.
    if italic {
      self.shear = 0.3333;
    }
    self
  }

  pub(super) fn uses_displacements(&self) -> bool {
    self.vertical_advances.is_some() || matches!(self.encoding, EmfTextEncoding::Driver { .. })
  }

  // Keep a single text matrix. Rounding every absolute origin loses the
  // fractional offsets of ETO_PDY. Driver strings retain their world-space
  // em and advances. Scale each matrix column before writing the font.
  pub(super) fn write_displaced_glyphs(
    self,
    content: &mut Content,
    glyphs: &[PreparedGlyph<'_>],
    x_pt: f32,
    context: &GlyphWriteContext<'_>,
  ) -> Result<f32> {
    let Some(first) = glyphs.first() else {
      return Ok(0.);
    };
    let invalid = || PdfError::Writer("invalid EMF text placement".to_string());
    let mut matrix = self.matrix(x_pt, context.baseline_y, context.font_horizontal_scale);
    let (em, unit) = if let EmfTextEncoding::Driver { em_size } = self.encoding {
      let scale = context.font_size_pt / em_size;
      for component in &mut matrix[..4] {
        *component = pdf(*component * scale);
      }
      (pdf(em_size), scale * context.font_horizontal_scale)
    } else {
      (pdf(context.font_size_pt), 1.)
    };
    if !em.is_finite()
      || em <= 0.
      || !unit.is_finite()
      || unit <= 0.
      || !matrix.iter().all(|v| v.is_finite())
    {
      return Err(invalid());
    }
    content
      .begin_text()
      .set_text_rendering_mode(context.rendering_mode)
      .set_font(Name(context.resource_name), em)
      .set_text_matrix(matrix);
    // ETO_PDY pairs are indexed by UTF-16 cell. The run can start in the
    // middle of the source after font fallback or an ActualText boundary.
    let mut cell = if self.vertical_advances.is_some() {
      context
        .source
        .get(..first.glyph.text_range.start)
        .ok_or_else(invalid)?
        .encode_utf16()
        .count()
    } else {
      0
    };
    let skip = usize::from(context.word_winansi_control.is_some());
    let mut total = 0.;
    for (index, prepared) in glyphs.iter().enumerate() {
      let bytes = prepared.registered.cid.to_be_bytes();
      content.show(Str(&bytes[skip..]));
      let advance = prepared.glyph.x_advance;
      total += advance;
      if !total.is_finite() {
        return Err(invalid());
      }
      if index + 1 == glyphs.len() {
        break;
      }
      let dy = if let Some(values) = self.vertical_advances {
        let source = context
          .source
          .get(prepared.glyph.text_range.clone())
          .ok_or_else(invalid)?;
        let start = cell;
        cell += source.encode_utf16().count().max(1);
        values.get(start..cell).unwrap_or_default().iter().sum()
      } else {
        0.
      };
      let dx = pdf(advance * context.font_size_pt * context.horizontal_scale / unit);
      let dy = pdf(dy);
      if !dx.is_finite() || !dy.is_finite() {
        return Err(invalid());
      }
      content.next_line_and_set_leading(dx, dy);
    }
    content.end_text();
    Ok(total)
  }

  pub(super) fn matrix(&self, x: f32, y: f32, scale: f32) -> [f32; 6] {
    let [ox, oy] = self.origin;
    let (dx, dy) = (x - ox, y - oy);
    // A separate page-space rotation moves hinted edges at small sizes.
    [
      self.cos * scale,
      -self.sin * scale,
      self.sin + self.cos * self.shear,
      self.cos - self.sin * self.shear,
      ox + self.cos * dx - self.sin * dy,
      self.height - (oy + self.sin * dx + self.cos * dy),
    ]
    .map(pdf)
  }
}

impl Form {
  pub(super) fn transform(&self, page_height: f32) -> Option<MetafileTransform> {
    let placement = if let Some(parent) = self.enclosing.filter(|p| !p.single) {
      placement(parent.child_edges, parent.size_pt[1])?
    } else {
      placement(self.edges, page_height)?
    };
    let size_pt = self.frame.size_pt();
    let scale = self.frame.inch_scale().map(pdf);
    if placement[0] <= 0.
      || placement[3] <= 0.
      || !placement.iter().all(|v| v.is_finite())
      || scale.iter().any(|v| !v.is_finite() || *v <= 0.)
    {
      return None;
    }
    let outer_clip = self.outer_clip.map(|[l, t, r, b]| {
      let [left, top] = self.frame.clip_point_pt([l, t]);
      let [right, bottom] = self.frame.clip_point_pt([r, b]);
      self.pdf_box([left, top], [right, bottom])
    });
    Some(MetafileTransform {
      outer_clip,
      enclosing: self.enclosing,
      size_pt: size_pt.map(pdf),
      scale,
      placement,
    })
  }

  fn is_display(&self) -> bool {
    self.frame.units_per_pixel().is_none()
  }

  fn point(&self, point: Point, cap: Cap) -> [f32; 2] {
    let [x, y] = self.frame.stroke_point_pt([point.x, point.y], cap);
    [pdf(x), pdf(self.frame.size_pt()[1] - y)]
  }

  fn rectangle(&self, left: f32, top: f32, right: f32, bottom: f32) -> [f32; 4] {
    self.path_rectangle([left, top], [right, bottom], Cap::Flat)
  }

  fn path_rectangle(&self, near: [f32; 2], far: [f32; 2], cap: Cap) -> [f32; 4] {
    let [l, t] = self.frame.stroke_point_pt(near, cap);
    let [r, b] = self.frame.stroke_point_pt(far, cap);
    self.pdf_box([l, t], [r, b])
  }

  fn pdf_box(&self, [l, t]: [f32; 2], [r, b]: [f32; 2]) -> [f32; 4] {
    // GDI paths store the top edge and height in FLOAT. The PDF writer
    // reflects the top edge before subtracting the height.
    let height = b - t;
    [l, self.frame.size_pt()[1] - t - height, r - l, height].map(pdf)
  }

  // Word discards a recorded path when even its widened bounds only
  // touch the frame. PowerPoint retains it. Relying on PDF clipping for
  // the former leaves a one-pixel antialiased edge at some page scales.
  fn disjoint(&self, paths: &[Vec<Point>], cap: Cap, width: f32) -> bool {
    // A one-pixel LineTo loses its far endpoint. Word still emits
    // these projecting dots, even just beyond the far edge.
    if cap == Cap::PixelSquare
      && let [path] = paths
      && let [a, b] = path.as_slice()
      && a == b
    {
      return false;
    }
    self.outside(paths.iter().flatten().map(|p| [p.x, p.y]), cap, width)
  }

  fn outside(&self, points: impl Iterator<Item = [f32; 2]>, cap: Cap, width: f32) -> bool {
    let [w, h] = self.frame.size_pt();
    let r = self.frame.stroke_width_pt(width, cap) * 0.5;
    let mut sides = 0xfu8;
    for point in points {
      let [x, y] = self.frame.stroke_point_pt(point, cap);
      sides &= u8::from(x <= -r)
        | (u8::from(y <= -r) << 1)
        | (u8::from(x >= w + r) << 2)
        | (u8::from(y >= h + r) << 3);
      if sides == 0 {
        return false;
      }
    }
    true
  }

  // Word clips only converted paths whose ink reaches the edge. A
  // second antialiased clip otherwise leaves a fringe on nearby shapes.
  fn inside_clip(&self, op: &Draw, [l, t, r, b]: [f32; 4]) -> bool {
    let Draw::Outline { outline, paint, .. } = op else {
      return false;
    };
    let radius = if let Paint::Stroke {
      pen, world_width, ..
    } = paint
    {
      self
        .frame
        .outline_stroke_width_pt(outline, pen, *world_width)
        * 0.5
    } else {
      0.
    };
    let transform = self.frame.outline_transform(outline);
    outline.path.points().iter().copied().all(|mut p| {
      transform.map_point(&mut p);
      p.x - radius > l && p.y - radius > t && p.x + radius < r && p.y + radius < b
    })
  }

  fn pen(&self, stream: &mut Content, pen: Pen) -> Result<()> {
    validate_metafile_pen_width(pen.width)?;
    let width = self.frame.stroke_width_pt(pen.width[0], pen.line_cap);
    let diameter = if pen.inside_frame { width * 2. } else { width };
    Self::set_pen(stream, pen.color, diameter, pen.line_cap, pen.line_join)?;
    if pen.dash != Dash::Solid {
      // Scale the dash lengths before rounding the width to PDF precision.
      stream.set_dash_pattern(
        pen.dash.lengths(pen.line_cap).map(|n| pdf(n * diameter)),
        0.,
      );
    }
    Ok(())
  }

  fn set_pen(
    stream: &mut Content,
    color: [u8; 3],
    width_pt: f32,
    cap: Cap,
    line_join: Join,
  ) -> Result<()> {
    validate_metafile_pen_width([width_pt; 2])?;
    let [r, g, b] = color.map(|c| f32::from(c) / 255.);
    stream
      .set_stroke_rgb(r, g, b)
      .set_line_width(pdf(width_pt))
      .set_line_cap(metafile_line_cap(cap));
    set_metafile_line_join(stream, line_join);
    Ok(())
  }
}

// EMF+ uses the fixed-output writer's precision for opacity too.
// Rounding a channel back to a byte after parsing the PDF can otherwise
// differ by one across the entire filled region.
pub(super) fn set_fill_alpha(
  stream: &mut Content,
  writer: &mut PreparedPageWriter<'_>,
  alpha: u8,
) -> Result<()> {
  if alpha != u8::MAX {
    let state = super::AlphaState {
      stroking: None,
      non_stroking: Some(pdf(super::normalized_alpha(alpha))),
    };
    let name = writer.resources.register_alpha(writer.refs, state)?;
    stream.set_parameters(Name(name));
  }
  Ok(())
}

pub(super) fn observe_displays(
  form: &Form,
  drawing: &MetafileVectorDrawing,
  images: &mut super::ImageSet,
) {
  use emfsdk_render::{
    MetafileBitmapSamples as Samples, MetafileCurveFill as Ink, MetafilePatternTile as Tile,
    MetafileVectorFill,
  };
  for op in &drawing.operations {
    match op {
      Draw::Bitmap { picture, .. }
        if picture.samples.is_stretched_dib()
          || (form.emf_plus && form.is_display() && picture.samples == Samples::Encoded) =>
      {
        images.observe_emf_bitmap(&picture.bitmap.data, form.bitmap_extent(picture));
      }
      Draw::Pattern {
        fill: MetafileVectorFill {
          color: foreground, ..
        },
        rows,
        tile: Tile::Bitmap {
          background, scale, ..
        },
        ..
      }
      | Draw::Curve {
        fill:
          Some(Ink::Pattern {
            foreground,
            rows,
            tile: Tile::Bitmap {
              background, scale, ..
            },
          }),
        ..
      } if form.is_display() => {
        let tile = super::super::image::MonoTile {
          rows: *rows,
          foreground: *foreground,
          background: *background,
        };
        let pitch = form.frame.pixel_pitch_pt();
        images.observe_emf_tile(tile, std::array::from_fn(|i| pitch[i] * scale[i]));
      }
      _ => {}
    }
  }
}

fn pattern(
  form: &Form,
  writer: &mut PreparedPageWriter<'_>,
  foreground: [u8; 3],
  rows: &[u8; 8],
  tile: &emfsdk_render::MetafilePatternTile,
) -> Result<super::super::direct_pattern::RegisteredTilingPattern> {
  use super::super::direct_pattern::MetafileTileOrigin as Origin;
  use emfsdk_render::MetafilePatternTile as Tile;
  let height = pdf(form.frame.size_pt()[1]);
  let pitch = form.frame.pixel_pitch_pt();
  let (origin, pitch, background) = match tile {
    Tile::Bitmap {
      background, scale, ..
    } if form.is_display() => {
      let pitch = std::array::from_fn(|i| pitch[i] * scale[i]);
      let tile = super::super::image::MonoTile {
        rows: *rows,
        foreground,
        background: *background,
      };
      let sample_pitch = writer.image_policy.emf_tile_pitch(tile, pitch);
      (
        Origin::Display {
          height,
          sample_pitch,
        },
        pitch,
        Some(*background),
      )
    }
    Tile::Bitmap { background, .. } => {
      (Origin::Physical(height), pitch.map(pdf), Some(*background))
    }
    // A hatch repeats four cells before tiling. Converted GDI+
    // hatches use one point per sample, independent of picture DPI.
    Tile::Hatch { background } => (
      Origin::Hatch(height),
      if form.is_display() { [1.; 2] } else { pitch },
      *background,
    ),
  };
  let mut brush = super::metafile_pattern_fill(*rows, pitch, foreground, background);
  if background.is_none() && !form.is_display() {
    // The recording DC emits one constant foreground image and
    // a separate hatch mask. A white matte leaks through at scaled
    // edges, even with interpolation disabled on both images.
    brush.background = super::common::Color {
      a: 0,
      ..brush.foreground
    };
  }
  writer
    .patterns
    .register_metafile_tile(brush, origin, pitch, writer.images, writer.refs)
}

pub(super) fn paint(
  stream: &mut Content,
  image: &ImageItem<'_>,
  drawing: &MetafileVectorDrawing,
  form: &Form,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<()> {
  let host = writer.options.office_fixed_output_kind();
  let powerpoint = host == Some(crate::PdfDocumentKind::Pptx);
  let trim = host == Some(crate::PdfDocumentKind::Docx) && !form.is_display();
  let fill_rect = |stream: &mut Content, near: [f32; 2], far: [f32; 2], color, rule| {
    let [w, h] = form.frame.size_pt();
    if !trim || (near[0] < w && near[1] < h && far[0] > 0. && far[1] > 0.) {
      let [x, y, w, h] = form.pdf_box(near, far);
      stream.rect(x, y, w, h);
      fill_metafile_path(stream, color, rule);
    }
  };
  // The fixed-output writer updates the PDF miter limit only on a
  // transition back to a miter join. A form starts at PDF's default
  // limit of ten. Wide pens have already been expanded into fills.
  let mut active_join = Join::Miter { limit: 10. };
  let mut join = |next| {
    if !matches!(
      (active_join, next),
      (Join::Miter { .. }, Join::Miter { .. })
    ) {
      active_join = next;
    }
    active_join
  };
  // A recorded DC can clip thousands of successive lines with one
  // rectangle. Keep that graphics state until the device clip changes.
  let mut active_clip = None;
  let mut ops = drawing.operations.iter().peekable();
  while let Some(op) = ops.next() {
    if trim
      && let Draw::Stroke {
        subpaths,
        line_cap,
        width,
        ..
      } = op
      && form.disjoint(subpaths, *line_cap, width[0])
    {
      continue;
    }
    if trim
      && let Draw::Curve {
        path,
        stroke: Some(pen),
        ..
      } = op
      && form.outside(
        path.points().iter().map(|p| [p.x, p.y]),
        pen.line_cap,
        pen.width[0],
      )
    {
      continue;
    }
    let clip = op.clip();
    let hole = match op {
      Draw::Fill { excluded_clip, .. }
      | Draw::Pattern { excluded_clip, .. }
      | Draw::Stroke { excluded_clip, .. } => *excluded_clip,
      _ => None,
    };
    let mut next_clip = None;
    if let Some([l, t, r, b]) = clip {
      if r <= l || b <= t {
        continue;
      }
      // GDI+ projects the clip as a path, even on a rectangular fill.
      // Word omits intersections covering the full recording.
      let [width, height] = form.frame.size_pt();
      let point = |xy| {
        if matches!(op, Draw::DeviceRect { .. }) {
          form.frame.device_point_pt(xy)
        } else if form.emf_plus {
          form.frame.point_pt(xy)
        } else {
          form.frame.clip_point_pt(xy)
        }
      };
      let [left, top] = point([l, t]);
      let [right, bottom] = point([r, b]);
      let covered =
        form.recorded_gdi && left <= 0. && top <= 0. && right >= width && bottom >= height;
      let contained = host == Some(crate::PdfDocumentKind::Docx)
        && form.inside_clip(op, [left, top, right, bottom]);
      if hole.is_some() || (clip != form.outer_clip && (powerpoint || !(covered || contained))) {
        next_clip = Some((
          [left, top, right, bottom],
          hole.map(|inner| ([l, t, r, b], inner)),
        ));
      }
    }
    if next_clip != active_clip {
      if active_clip.is_some() {
        stream.restore_state();
      }
      if let Some((outer, inner)) = next_clip {
        stream.save_state();
        if let Some((clip, excluded)) = inner {
          if let Some(path) = form.frame.projected_exclusion(clip, excluded) {
            append_projected(stream, form, &path, true, std::convert::identity)?;
          } else {
            stream.rect(0., 0., 0., 0.);
          }
        } else {
          let [left, top, right, bottom] = outer;
          let [x, y, w, h] = form.pdf_box([left, top], [right, bottom]);
          stream.rect(x, y, w, h);
        }
        stream.clip_even_odd().end_path();
      }
      active_clip = next_clip;
    }
    let fill_alpha = match op {
      Draw::Fill { fill_alpha, .. } | Draw::Curve { fill_alpha, .. } => *fill_alpha,
      _ => 255,
    };
    let scoped_pen = match op {
      Draw::Stroke {
        dash,
        interior_clip,
        ..
      } => *dash != Dash::Solid || interior_clip.is_some(),
      Draw::Curve {
        stroke: Some(pen), ..
      } => pen.dash != Dash::Solid || pen.inside_frame,
      _ => false,
    };
    let isolated = fill_alpha != 255 || scoped_pen;
    if isolated {
      stream.save_state();
    }
    set_fill_alpha(stream, writer, fill_alpha)?;
    match op {
      Draw::Embedded(_) => return super::unsupported("an unexpanded child recording"),
      Draw::Pattern {
        fill, rows, tile, ..
      } => {
        let tile = pattern(form, writer, fill.color, rows, tile)?;
        super::paint_pattern_tile(
          stream,
          &tile,
          writer.resources,
          |content| append(content, form, &fill.subpaths, true, Cap::Flat),
          fill.fill_rule == emfsdk_render::MetafileVectorFillRule::Alternate,
        );
      }
      Draw::DeviceRect {
        edges: [l, t, r, b],
        color,
        ..
      } => {
        let near = form.frame.device_point_pt([*l, *t]);
        let far = form.frame.device_point_pt([*r, *b]);
        fill_rect(
          stream,
          near,
          far,
          *color,
          emfsdk_render::MetafileVectorFillRule::Winding,
        );
      }
      Draw::Fill { fill, .. } => {
        // A single GDI polygon is one paint. Separate fill and stroke
        // composites give its antialiased boundary different coverage.
        if !form.is_display()
          && let Some(Draw::Stroke {
            subpaths,
            color,
            width,
            line_cap,
            line_join,
            closed: true,
            dash: Dash::Solid,
            interior_clip,
            clip: next_clip,
            excluded_clip: next_hole,
            ..
          }) = ops.peek().copied()
          && clip == *next_clip
          && hole == *next_hole
          && fill.subpaths == *subpaths
        {
          ops.next();
          if !trim || !form.disjoint(subpaths, *line_cap, width[0]) {
            if interior_clip.is_some() {
              stream.save_state();
            }
            form.pen(
              stream,
              Pen {
                color: *color,
                width: *width,
                line_cap: *line_cap,
                line_join: join(*line_join),
                inside_frame: interior_clip.is_some(),
                dash: Dash::Solid,
              },
            )?;
            if let Some(rule) = interior_clip {
              clip_to_polygon(stream, form, subpaths, *line_cap, *rule);
            }
            append(stream, form, subpaths, true, *line_cap);
            fill_and_stroke(stream, fill.color, fill.fill_rule);
            if interior_clip.is_some() {
              stream.restore_state();
            }
          }
        } else {
          if let [path] = fill.subpaths.as_slice()
            && let Some((near, far)) = rectangle_edges(path, true)
          {
            fill_rect(
              stream,
              form.frame.point_pt(near),
              form.frame.point_pt(far),
              fill.color,
              fill.fill_rule,
            );
          } else {
            append(stream, form, &fill.subpaths, true, Cap::Flat);
            fill_metafile_path(stream, fill.color, fill.fill_rule);
          }
        }
      }
      Draw::Stroke {
        subpaths,
        color,
        width,
        line_cap,
        line_join,
        dash,
        closed,
        interior_clip,
        ..
      } => {
        form.pen(
          stream,
          Pen {
            color: *color,
            width: *width,
            line_cap: *line_cap,
            line_join: join(*line_join),
            inside_frame: interior_clip.is_some(),
            dash: *dash,
          },
        )?;
        if let Some(rule) = interior_clip {
          clip_to_polygon(stream, form, subpaths, *line_cap, *rule);
        }
        append(stream, form, subpaths, *closed, *line_cap);
        stream.stroke();
      }
      Draw::Outline {
        outline,
        paint,
        path_clip,
        ..
      } => {
        let isolated = path_clip.is_some() || !matches!(paint, Paint::Fill { alpha: 255, .. });
        if isolated {
          stream.save_state();
        }
        if let Some(clip) = path_clip {
          let path = form.frame.projected_clip(clip, outline);
          // Compare unrounded transformed vertices. A clip coincident
          // with a gradient's coverage would antialias its edge twice.
          let covered = !clip.exclude
            && !matches!(paint, Paint::Stroke { .. })
            && path
              .as_ref()
              .and_then(|p| projected_rectangle(p, std::convert::identity))
              .is_some_and(|[l, t, r, b]| {
                let m = form.frame.outline_transform(outline);
                outline.path.points().iter().copied().all(|mut p| {
                  m.map_point(&mut p);
                  p.x >= l && p.y >= t && p.x <= r && p.y <= b
                })
              });
          if !covered {
            apply_path_clip(stream, form, clip, path)?;
          }
        }
        match paint {
          Paint::Fill {
            color,
            alpha,
            fill_rule,
          } => {
            set_fill_alpha(stream, writer, *alpha)?;
            append_outline(stream, form, outline, true)?;
            fill_metafile_path(stream, *color, *fill_rule);
          }
          Paint::Brush { brush, fill_rule } => {
            let name = brush_pattern(brush, outline, form, image, writer)?;
            stream
              .set_fill_color_space(Name(b"Pattern"))
              .set_fill_pattern(std::iter::empty(), Name(&name));
            append_outline(stream, form, outline, true)?;
            if *fill_rule == FillRule::Alternate {
              stream.fill_even_odd();
            } else {
              stream.fill_nonzero();
            }
          }
          Paint::Stroke {
            pen,
            alpha,
            world_width,
            dashes,
            dash_offset,
          } => {
            if *alpha != 255 {
              let state = super::AlphaState {
                stroking: Some(pdf(super::normalized_alpha(*alpha))),
                non_stroking: None,
              };
              stream.set_parameters(Name(writer.resources.register_alpha(writer.refs, state)?));
            }
            let width = form
              .frame
              .outline_stroke_width_pt(outline, pen, *world_width);
            Form::set_pen(stream, pen.color, width, pen.line_cap, join(pen.line_join))?;
            if !dashes.is_empty() {
              stream.set_dash_pattern(
                dashes.iter().map(|&n| pdf(n * width)),
                pdf(*dash_offset * width),
              );
            }
            append_outline(stream, form, outline, path_clip.is_none())?;
            stream.stroke();
          }
        }
        if isolated {
          stream.restore_state();
        }
      }
      Draw::Curve {
        path,
        fill,
        stroke,
        fill_rule,
        ..
      } => {
        let project = |stream: &mut Content| {
          append_mapped_path(stream, path, |mut point| {
            let xy = [point.x, point.y];
            let [x, y] = if !form.is_display()
              && let Some(pen) = stroke
            {
              form.frame.stroke_point_pt(xy, pen.line_cap)
            } else {
              form.frame.path_point_pt(xy)
            };
            point.x = pdf(x);
            point.y = pdf(form.frame.size_pt()[1] - y);
            point
          })
        };
        use emfsdk_render::MetafileCurveFill as Ink;
        let combined = !form.is_display() && stroke.is_some_and(|pen| !pen.inside_frame);
        let patterned = if let Some(Ink::Pattern {
          foreground,
          rows,
          tile,
        }) = fill
        {
          let tile = pattern(form, writer, *foreground, rows, tile)?;
          writer
            .resources
            .register_tiling_pattern(&tile.name, tile.id);
          stream
            .save_state()
            .set_fill_color_space(Name(b"Pattern"))
            .set_fill_pattern(std::iter::empty(), Name(&tile.name));
          true
        } else {
          false
        };
        if let Some(fill) = fill
          && !combined
        {
          project(stream)?;
          match fill {
            Ink::Solid(color) => fill_metafile_path(stream, *color, *fill_rule),
            Ink::Pattern { .. } => {
              match fill_rule {
                FillRule::Alternate => stream.fill_even_odd(),
                FillRule::Winding => stream.fill_nonzero(),
              };
            }
          }
        }
        if let Some(stroke) = stroke {
          form.pen(
            stream,
            Pen {
              line_join: join(stroke.line_join),
              ..*stroke
            },
          )?;
          if stroke.inside_frame {
            project(stream)?;
            stream.clip_even_odd().end_path();
          }
          project(stream)?;
          if let Some(fill) = fill
            && combined
          {
            match fill {
              Ink::Solid(color) => fill_and_stroke(stream, *color, *fill_rule),
              Ink::Pattern { .. } => finish_fill_and_stroke(stream, *fill_rule),
            }
          } else {
            stream.stroke();
          }
        }
        if patterned {
          stream.restore_state();
        }
      }
      Draw::Bitmap {
        picture,
        corners,
        path_clip,
        ..
      } => {
        let bitmap = &picture.bitmap;
        let registered = register_metafile_bitmap(
          image,
          picture,
          (image.width_pt, image.height_pt),
          Some(form),
          writer,
        )?;
        // Flip the original edges. Adding two rounded PDF operands can
        // move an entire row of a vertically inverted alpha DIB.
        let edges = |start: f32, length: f32, flip| {
          if flip {
            (start + length, start)
          } else {
            (start, start + length)
          }
        };
        let [sx, sy] = picture.sample_fraction();
        let (left, right) = edges(bitmap.x, bitmap.width * sx, bitmap.flip_horizontal);
        let (top, bottom) = edges(bitmap.y, bitmap.height * sy, bitmap.flip_vertical);
        let matrix = if let Some(corners) = corners {
          let [[x, y], [r, u], [l, b]] = corners.map(|p| form.frame.path_point_pt(p));
          let left = x + (l - x) * sy;
          let bottom = y + (b - y) * sy;
          [
            (r - x) * sx,
            (y - u) * sx,
            x - left,
            bottom - y,
            left,
            form.frame.size_pt()[1] - bottom,
          ]
          .map(pdf)
        } else {
          let [x, y, w, h] = if let Some([l, t, r, b]) = path_clip
            .as_ref()
            .and_then(|c| form.frame.projected_bitmap_bounds(c))
          {
            let (l, r) = edges(l, (r - l) * sx, bitmap.flip_horizontal);
            let (t, b) = edges(t, (b - t) * sy, bitmap.flip_vertical);
            [l, form.frame.size_pt()[1] - b, r - l, b - t].map(pdf)
          } else if form.is_display() {
            form.rectangle(left, top, right, bottom)
          } else {
            // BitBlt and TextOut convert dots to inches before points. The
            // path pen's precomputed point pitch moves some decimal ties.
            let [l, t] = form.frame.text_point_pt([left, top]);
            let [r, b] = form.frame.text_point_pt([right, bottom]);
            [l, form.frame.size_pt()[1] - b, r - l, b - t].map(pdf)
          };
          [w, 0., 0., h, x, y]
        };
        stream.save_state();
        if let Some(clip) = path_clip {
          apply_path_clip(
            stream,
            form,
            &clip.path,
            form.frame.projected_bitmap_clip(clip),
          )?;
        }
        stream
          .transform(matrix)
          .x_object(Name(&registered.name))
          .restore_state();
      }
    }
    if isolated {
      stream.restore_state();
    }
  }
  if active_clip.is_some() {
    stream.restore_state();
  }
  Ok(())
}

fn apply_path_clip(
  stream: &mut Content,
  form: &Form,
  clip: &emfsdk_render::MetafilePathClip,
  path: Option<usvg::tiny_skia_path::Path>,
) -> Result<()> {
  let path = path.ok_or_else(|| super::PdfError::Image("invalid EMF+ clipping path".to_owned()))?;
  append_projected(stream, form, &path, !clip.exclude, std::convert::identity)?;
  if clip.exclude || clip.fill_rule == FillRule::Alternate {
    stream.clip_even_odd();
  } else {
    stream.clip_nonzero();
  }
  stream.end_path();
  Ok(())
}

fn brush_pattern(
  brush: &emfsdk_render::MetafileBrush,
  outline: &Outline,
  form: &Form,
  image: &ImageItem<'_>,
  writer: &mut PreparedPageWriter<'_>,
) -> Result<Vec<u8>> {
  use super::super::direct_gradient::{ColorStop, FunctionGradientGeometry as Geometry};
  use emfsdk_render::MetafileBrush as Brush;
  let m = form.frame.outline_transform(outline);
  let position = |[x, y]: [f32; 2]| {
    let mut point = usvg::tiny_skia_path::Point::from_xy(x, y);
    m.map_point(&mut point);
    [point.x, form.frame.size_pt()[1] - point.y]
  };
  let (geometry, stops) = match brush {
    Brush::Hatch {
      rows,
      foreground,
      background,
    } => {
      use super::super::direct_pattern::MetafileTileOrigin;
      let color = |[r, g, b, a]: [u8; 4]| super::common::Color { r, g, b, a };
      let fill =
        super::common::PatternFill::bitmap8(*rows, 8000, color(*foreground), color(*background));
      let origin = MetafileTileOrigin::Hatch(pdf(form.frame.size_pt()[1]));
      let tile = writer.patterns.register_metafile_tile(
        fill,
        origin,
        [1.; 2],
        writer.images,
        writer.refs,
      )?;
      writer
        .resources
        .register_tiling_pattern(&tile.name, tile.id);
      return Ok(tile.name);
    }
    Brush::Texture { picture, transform } => {
      let [a, b, c, d, x, y] = form.frame.brush_transform(outline, *transform);
      let matrix = [a, -b, -c, d, x, form.frame.size_pt()[1] - y].map(pdf);
      let [w, h] = picture.source_size.map(|v| v as f32);
      let size = (a.hypot(b) * w, c.hypot(d) * h);
      let registered = register_metafile_bitmap(image, picture, size, None, writer)?;
      let tile = writer
        .patterns
        .register_image_pattern(registered, [w, h], matrix, writer.refs)?;
      writer
        .resources
        .register_tiling_pattern(&tile.name, tile.id);
      return Ok(tile.name);
    }
    Brush::Linear { axis, stops } => {
      let [[x0, y0], [x1, y1]] = axis.map(|xy| {
        let [x, y] = form.frame.brush_point_pt(outline, xy);
        [x, form.frame.size_pt()[1] - y]
      });
      (Geometry::Axial([x0, y0, x1, y1].map(pdf)), stops)
    }
    Brush::Elliptical {
      center,
      radii: [rx, ry],
      stops,
    } => {
      let [x, y] = position(*center);
      (
        Geometry::Elliptical([m.sx * rx, -m.ky * rx, -m.kx * ry, m.sy * ry, x, y].map(pdf)),
        stops,
      )
    }
    Brush::Tiled { origin, tile } => {
      let [dx, dy] = tile.pitch();
      let size = tile.size();
      let tile = super::super::direct_path_gradient::metafile_tile(tile);
      let registered = writer.images.register(tile, || writer.refs.alloc())?;
      let [iw, ih] = size.map(|v| v as f32);
      let [x, y] = position(*origin);
      let step = |factor: f32, pitch: f32| {
        ooxmlsdk_layout::units::gdiplus_round_down_f32(f64::from(factor) * f64::from(pitch))
      };
      let matrix = [
        step(m.sx, dx),
        -step(m.ky, dx),
        -step(m.kx, dy),
        step(m.sy, dy),
        x,
        y,
      ]
      .map(pdf);
      let pattern =
        writer
          .patterns
          .register_image_pattern(registered, [iw, ih], matrix, writer.refs)?;
      writer
        .resources
        .register_tiling_pattern(&pattern.name, pattern.id);
      return Ok(pattern.name);
    }
  };
  let colors = stops
    .iter()
    .map(|&(position, rgb)| ColorStop {
      position: if stops.len() >= 256 {
        position
      } else {
        pdf(position)
      },
      rgb: rgb.map(|v| pdf(f32::from(v) / 255.)),
      alpha: 255,
    })
    .collect();
  writer
    .resources
    .gradients
    .register_metafile_gradient(geometry, colors, writer.refs)
}

fn append_outline(
  stream: &mut Content,
  form: &Form,
  outline: &Outline,
  rectangles: bool,
) -> Result<()> {
  let transform = form.frame.outline_transform(outline);
  append_projected(stream, form, &outline.path, rectangles, |mut p| {
    transform.map_point(&mut p);
    p
  })
}

fn projected_rectangle(
  path: &usvg::tiny_skia_path::Path,
  map: impl Fn(usvg::tiny_skia_path::Point) -> usvg::tiny_skia_path::Point,
) -> Option<[f32; 4]> {
  use usvg::tiny_skia_path::PathVerb::{Close, Line, Move};
  // The fixed-output writer recognizes an axis-aligned rectangle before
  // decimal serialization. Reversing height after rounding changes its
  // top edge and changes the antialiasing of the entire outline.
  if matches!(
    path.verbs(),
    [Move, Line, Line, Line, Close] | [Move, Line, Line, Line, Line, Close]
  ) && let [a, b, c, d, rest @ ..] = path.points()
    && (rest.is_empty() || rest == [*a])
    && let [a, b, c, d] = [*a, *b, *c, *d].map(map)
    && ((a.x == b.x && c.x == d.x && a.y == d.y && b.y == c.y)
      || (a.x == d.x && b.x == c.x && a.y == b.y && c.y == d.y))
  {
    Some([a.x.min(c.x), a.y.min(c.y), a.x.max(c.x), a.y.max(c.y)])
  } else {
    None
  }
}

fn append_projected(
  stream: &mut Content,
  form: &Form,
  path: &usvg::tiny_skia_path::Path,
  rectangles: bool,
  map: impl Fn(usvg::tiny_skia_path::Point) -> usvg::tiny_skia_path::Point,
) -> Result<()> {
  if rectangles && let Some([l, t, r, b]) = projected_rectangle(path, &map) {
    stream.rect(
      pdf(l),
      pdf(form.frame.size_pt()[1] - b),
      pdf(r - l),
      pdf(b - t),
    );
    return Ok(());
  }
  append_mapped_path(stream, path, |p| {
    let mut p = map(p);
    p.x = pdf(p.x);
    p.y = pdf(form.frame.size_pt()[1] - p.y);
    p
  })
}

fn fill_and_stroke(stream: &mut Content, color: [u8; 3], rule: FillRule) {
  let [r, g, b] = color.map(|c| f32::from(c) / 255.);
  stream.set_fill_rgb(r, g, b);
  finish_fill_and_stroke(stream, rule);
}

fn finish_fill_and_stroke(stream: &mut Content, rule: FillRule) {
  match rule {
    FillRule::Alternate => stream.fill_even_odd_and_stroke(),
    FillRule::Winding => stream.fill_nonzero_and_stroke(),
  };
}

fn rectangle_edges(path: &[Point], isolated: bool) -> Option<([f32; 2], [f32; 2])> {
  let rect = match path {
    [a, .., z] if path.len() == 5 && a == z => &path[..4],
    _ => path,
  };
  let [a, b, c, d] = rect else {
    return None;
  };
  let horizontal = a.x == d.x && b.x == c.x && a.y == b.y && c.y == d.y;
  let vertical = a.x == b.x && c.x == d.x && a.y == d.y && b.y == c.y;
  if isolated && (horizontal || vertical) {
    // Normalize before rounding, whichever corner the path starts at.
    Some(([a.x.min(c.x), a.y.min(c.y)], [a.x.max(c.x), a.y.max(c.y)]))
  } else if horizontal {
    // Keep each contour's direction in compound winding fills.
    Some(([a.x, a.y], [c.x, c.y]))
  } else {
    None
  }
}

fn clip_to_polygon(
  stream: &mut Content,
  form: &Form,
  paths: &[Vec<Point>],
  cap: Cap,
  rule: FillRule,
) {
  append(stream, form, paths, true, cap);
  match rule {
    FillRule::Alternate => stream.clip_even_odd(),
    FillRule::Winding => stream.clip_nonzero(),
  }
  .end_path();
}

fn append(stream: &mut Content, form: &Form, paths: &[Vec<Point>], closed: bool, cap: Cap) {
  for path in paths {
    if closed && let Some((near, far)) = rectangle_edges(path, paths.len() == 1) {
      let [x, y, w, h] = form.path_rectangle(near, far, cap);
      stream.rect(x, y, w, h);
      continue;
    }
    if let Some((first, rest)) = path.split_first() {
      let [x, y] = form.point(*first, cap);
      stream.move_to(x, y);
      for &point in rest {
        let [x, y] = form.point(point, cap);
        stream.line_to(x, y);
      }
      if closed {
        stream.close_path();
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use ooxmlsdk_layout::units::gdiplus_round_down_f32 as down;

  #[test]
  fn recording_retains_signed_residuals_after_vertical_reflection() {
    // Image bounds measured from a negative-origin PowerPoint recording.
    let edges = [0x426f_fffd, 0x426f_fffe, 0x43b3_fffe, 0x436f_fffd].map(f32::from_bits);
    assert_eq!(
      placement(edges, 540.).unwrap(),
      [4.1667, -0.000_000_754, -0.000_000_094, 2.5, 60., 300.]
    );
  }

  #[test]
  fn word_chart_retains_printer_placement_and_rotated_run_origins() {
    let edges = [0x42ef_1eb6, 0x436c_28f2, 0x43f6_47ab, 0x43e0_9476].map(f32::from_bits);
    assert_eq!(
      placement(edges, 792.).unwrap(),
      [
        5.1806,
        -0.000_000_377,
        -0.000_000_188,
        2.9583,
        119.56,
        342.84
      ]
    );
    let diagonal = pdf(std::f32::consts::FRAC_1_SQRT_2);
    let text = TextTransform::at(
      229.493_96,
      super::EmfTextEncoding::Unicode,
      -45.,
      [19.55, 177.575_01],
    );
    assert_eq!(
      text.matrix(19.55, 177.575_01, 1.),
      [diagonal, diagonal, -diagonal, diagonal, 19.55, 51.919]
    );
    let vertical = TextTransform::at(200., super::EmfTextEncoding::Unicode, -90., [15., 80.]);
    assert_eq!(&vertical.matrix(27., 83., 1.)[4..], &[18., 132.]);
  }

  #[test]
  fn office_decimal_places_change_at_exact_powers_of_ten() {
    for exponent in -6..=4 {
      let boundary = 10_f32.powi(exponent);
      for value in [boundary.next_down(), boundary, boundary.next_up()] {
        let digits = (4 - f64::from(value).log10().floor() as i32).clamp(2, 9);
        let scale = 10_f64.powi(digits);
        let shifted = value + (0.5 / scale) as f32;
        let fraction = (shifted.fract() * scale as f32).trunc();
        let rounded = (f64::from(shifted.trunc()) + f64::from(fraction) / scale) as f32;
        assert_eq!(pdf(value), rounded);
        assert_eq!(pdf(-value), -rounded);
      }
    }
  }

  #[test]
  fn office_decimal_ties_round_in_the_recording_precision() {
    assert_eq!(pdf(super::super::normalized_alpha(128)), 0.50196);
    assert_eq!(
      [106.275, -114.325, down(-114.325), 0.666_685].map(pdf),
      [106.27, -114.32, -114.33, 0.666_69]
    );
  }
}
