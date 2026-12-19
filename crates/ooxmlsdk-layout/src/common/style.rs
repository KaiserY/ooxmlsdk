use std::borrow::Cow;

use emfsdk::emfplus::EmfPlusHatchStyle;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk_fonts::{FontRequest, TextScript, ThemeFontKind};

use crate::common::{Point, Pt};

// PowerPoint and Excel substitute this legacy family in OfficeArt text.
// Excel worksheet cells resolve the same name through a different font path.
pub(crate) fn resolve_office_art_font(family: &mut String) {
  if family.eq_ignore_ascii_case("Palatino") {
    "Palatino Linotype".clone_into(family);
  }
}

/// Drawing effect source retained across all host lowerers.
///
/// DOCX, PPTX, XLSX, charts, and diagrams use host-specific `spPr` wrapper
/// types, but the effect payload itself is always the shared DrawingML type.
/// Keeping this enum in the common model prevents non-Presentation hosts from
/// silently dropping ordered DAGs before paint. Legacy formats retain their
/// own source semantics alongside the normalized effect graph.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DrawingEffectSource {
  List {
    source: Box<a::EffectList>,
    resolved: Option<super::drawingml_image_effects::ImageEffectContainer>,
  },
  Dag {
    source: Box<a::EffectDag>,
    resolved: Option<super::drawingml_image_effects::ImageEffectContainer>,
  },
  /// VML's hard shadow belongs to the shape silhouette, not to the alpha of
  /// its combined fill and stroke. Retain this provenance across lowering.
  VmlShapeShadow {
    effects: super::drawingml_image_effects::ImageEffectContainer,
    obscured: bool,
    projection: Option<Box<VmlShadowLayer>>,
  },
  /// A VML textpath shadow follows the warped glyph outline, rather than the
  /// unpainted host rectangle used to lay out WordArt.
  VmlTextShadow(VmlTextShadowSource),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct VmlTextShadowSource {
  pub primary: VmlShadowLayer,
  pub secondary: Option<Box<VmlShadowLayer>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VmlShadowLayer {
  pub color: Color,
  pub offset_x_pt: f32,
  pub offset_y_pt: f32,
  /// Single-shadow offsets belong to the axis-aligned drawing space, after
  /// shape rotation (MS-ODRAW shadowOffsetX/Y). Perspective maps stay local.
  pub offset_is_page_relative: bool,
  /// VML matrix order: sxx, sxy, syx, syy.
  pub matrix: [f32; 4],
  /// Perspective coefficients in inverse EMUs when the offset has absolute
  /// units. Their numeric values can be tiny while their effect is visible
  /// across a shape spanning hundreds of thousands of EMUs.
  pub perspective_per_emu: [f32; 2],
  /// Fractions of the shape extent measured from its center.
  pub origin: (f32, f32),
}

impl VmlShadowLayer {
  pub(crate) fn perspective_per_pt(self) -> [f32; 2] {
    self
      .perspective_per_emu
      .map(|v| v * ooxmlsdk::units::EMUS_PER_POINT as f32)
  }

  pub(crate) fn at(self, x: f32, y: f32, dx: f32, dy: f32) -> super::VmlTextShadow {
    let [m11, m21, m12, m22] = self.matrix;
    super::VmlTextShadow {
      color: self.color,
      transform: super::Transform {
        m11,
        m12,
        m21,
        m22,
        dx: super::Pt(x + dx - m11 * x - m21 * y),
        dy: super::Pt(y + dy - m12 * x - m22 * y),
      },
      perspective_per_pt: self.perspective_per_pt(),
      origin: super::Point {
        x: super::Pt(x),
        y: super::Pt(y),
      },
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Color {
  pub r: u8,
  pub g: u8,
  pub b: u8,
  pub a: u8,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stroke<'doc> {
  pub width: Pt,
  /// Original DrawingML pen frame, retained for device-space realization.
  /// Ordinary vector output consumes `width`; legacy device rasterization
  /// must not reconstruct integer EMUs from that rounded point value.
  pub drawingml_device: Option<Box<DrawingMlDeviceStroke>>,
  pub color: Color,
  /// Explicit physical dash lengths. DrawingML preset dash names are retained
  /// separately because their expansion depends on line width and cap style.
  pub dash: Option<Vec<Pt>>,
  pub preset_dash: Option<StrokeDashPreset>,
  pub dash_offset: Pt,
  pub cap: Option<StrokeCap>,
  pub join: Option<StrokeJoin>,
  pub compound: Option<StrokeCompound>,
  pub alignment: Option<StrokeAlignment>,
  pub head_end: Option<StrokeEnd>,
  pub tail_end: Option<StrokeEnd>,
  /// Pattern paint for DrawingML outlines. The solid `color` remains the
  /// fallback used by consumers that cannot paint a tiling pattern.
  pub pattern: Option<PatternFill>,
  /// Gradient paint for DrawingML outlines, resolved in the same page-space
  /// coordinate system as the owning path.
  pub gradient: Option<GradientFill<'doc>>,
  pub source_style_id: Option<Cow<'doc, str>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DrawingMlDeviceStroke {
  pub width_emu: i64,
  /// Linear mapping from authored EMUs to page points, before device rounding.
  /// Translation is irrelevant to pen realization and remains with geometry.
  pub emu_to_points: [f64; 4],
  pub snap: bool,
  /// Set only by the source-surface owner, using its actual device transform.
  pub realized_width_emu: Option<f64>,
}

/// One authored DrawingML shape-style component after host color resolution.
///
/// `Unspecified` is deliberately distinct from `NoPaint`: chart series and
/// data points inherit omitted fill/outline components from their parent
/// style, while an explicit `a:noFill` suppresses that inherited paint.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum ShapeStyleValue<T> {
  #[default]
  Unspecified,
  NoPaint,
  Paint(T),
}

impl<T> ShapeStyleValue<T> {
  pub(crate) fn resolve_over<'a>(&'a self, inherited: &'a Self) -> &'a Self {
    if matches!(self, Self::Unspecified) {
      inherited
    } else {
      self
    }
  }
}

/// Resolved, inheritance-aware fill and outline authored on a DrawingML
/// `spPr` wrapper. Hosts retain this pair instead of flattening chart paint
/// to one solid RGB value during import.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ShapeStyle<'doc> {
  pub fill: ShapeStyleValue<Fill<'doc>>,
  pub stroke: ShapeStyleValue<Stroke<'doc>>,
}

impl Stroke<'_> {
  /// Returns the authored physical dash array, expanding a DrawingML preset
  /// relative to the resolved line width when necessary.
  ///
  /// The preset multipliers follow LibreOffice
  /// `oox/source/drawingml/lineproperties.cxx`; keeping the expansion here
  /// gives vector paint and effect-mask geometry one source of truth.
  pub fn resolved_dash(&self) -> Option<Vec<Pt>> {
    if let Some(dash) = &self.dash {
      return Some(dash.clone());
    }
    // Some consumers interpret a zero-length dash as a full-width dash.
    // Keep 1% of the pen width in the generic preset expansion.
    self.preset_dash_lengths(self.preset_dash?, 0.99)
  }

  pub(crate) fn preset_dash_lengths(
    &self,
    preset: StrokeDashPreset,
    cap_extension: f32,
  ) -> Option<Vec<Pt>> {
    let multipliers: &[f32] = match preset {
      StrokeDashPreset::Solid => return None,
      StrokeDashPreset::Dot => &[1.0, 3.0],
      StrokeDashPreset::Dash => &[4.0, 3.0],
      StrokeDashPreset::LargeDash => &[8.0, 3.0],
      StrokeDashPreset::DashDot => &[4.0, 3.0, 1.0, 3.0],
      StrokeDashPreset::LargeDashDot => &[8.0, 3.0, 1.0, 3.0],
      StrokeDashPreset::LargeDashDotDot => &[8.0, 3.0, 1.0, 3.0, 1.0, 3.0],
      StrokeDashPreset::SystemDash => &[3.0, 1.0],
      StrokeDashPreset::SystemDot => &[1.0, 1.0],
      StrokeDashPreset::SystemDashDot => &[3.0, 1.0, 1.0, 1.0],
      StrokeDashPreset::SystemDashDotDot => &[3.0, 1.0, 1.0, 1.0, 1.0, 1.0],
    };
    Some(self.dash_lengths(multipliers, cap_extension))
  }

  // Both Office presets and EMF+ custom dashes include the end caps.
  // PDF and Kurbo add them around the centerline.
  pub(crate) fn dash_lengths(&self, multipliers: &[f32], cap_extension: f32) -> Vec<Pt> {
    let extension = if matches!(self.cap, Some(StrokeCap::Round | StrokeCap::Square)) {
      cap_extension
    } else {
      0.0
    };
    multipliers
      .iter()
      .enumerate()
      .map(|(index, &multiple)| {
        let adjusted = if index % 2 == 0 {
          multiple - extension
        } else {
          multiple + extension
        };
        Pt(adjusted * self.width.0)
      })
      .collect()
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeCap {
  Round,
  Square,
  Flat,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StrokeJoin {
  Round,
  Bevel,
  Miter { limit: Option<f32> },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeCompound {
  Single,
  Double,
  ThickThin,
  ThinThick,
  Triple,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeAlignment {
  Center,
  Inside,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeDashPreset {
  Solid,
  Dot,
  Dash,
  LargeDash,
  DashDot,
  LargeDashDot,
  LargeDashDotDot,
  SystemDash,
  SystemDot,
  SystemDashDot,
  SystemDashDotDot,
}

impl StrokeDashPreset {
  /// MS-ODRAW §2.4.15 uses the same repeating units as DrawingML.
  pub(crate) fn from_office_art(value: u32) -> Option<Self> {
    Some(match value {
      0 => Self::Solid,
      1 => Self::SystemDash,
      2 => Self::SystemDot,
      3 => Self::SystemDashDot,
      4 => Self::SystemDashDotDot,
      5 => Self::Dot,
      6 => Self::Dash,
      7 => Self::LargeDash,
      8 => Self::DashDot,
      9 => Self::LargeDashDot,
      10 => Self::LargeDashDotDot,
      _ => return None,
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn round_system_dot_compensates_for_the_cap_extension() {
    let stroke = Stroke {
      width: Pt(1.8),
      preset_dash: Some(StrokeDashPreset::SystemDot),
      cap: Some(StrokeCap::Round),
      ..Stroke::default()
    };

    assert_eq!(
      stroke.resolved_dash(),
      Some(vec![Pt((1.0 - 0.99) * 1.8), Pt((1.0 + 0.99) * 1.8)])
    );
  }

  #[test]
  fn office_art_dash_dot_uses_the_full_protruding_cap() {
    let preset = StrokeDashPreset::from_office_art(3).unwrap();
    for cap in [StrokeCap::Round, StrokeCap::Square, StrokeCap::Flat] {
      let stroke = Stroke {
        width: Pt(0.75),
        cap: Some(cap),
        ..Stroke::default()
      };
      let expected = if cap == StrokeCap::Flat {
        [2.25, 0.75, 0.75, 0.75]
      } else {
        [1.5, 1.5, 0.0, 1.5]
      };
      assert_eq!(
        stroke.preset_dash_lengths(preset, 1.0).unwrap(),
        expected.map(Pt)
      );
    }
  }

  #[test]
  fn round_custom_dashes_include_a_full_pen_width() {
    let stroke = Stroke {
      width: Pt(0.25),
      cap: Some(StrokeCap::Round),
      ..Stroke::default()
    };
    assert_eq!(stroke.dash_lengths(&[16.0, 8.0], 1.0), [Pt(3.75), Pt(2.25)]);
  }

  #[test]
  fn flat_system_dot_keeps_the_authored_binary_pattern() {
    let stroke = Stroke {
      width: Pt(1.8),
      preset_dash: Some(StrokeDashPreset::SystemDot),
      cap: Some(StrokeCap::Flat),
      ..Stroke::default()
    };

    assert_eq!(stroke.resolved_dash(), Some(vec![Pt(1.8), Pt(1.8)]));
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StrokeEnd {
  pub kind: StrokeEndKind,
  pub width: StrokeEndSize,
  pub length: StrokeEndSize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeEndKind {
  None,
  Triangle,
  Stealth,
  Diamond,
  Oval,
  Arrow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeEndSize {
  Small,
  Medium,
  Large,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Fill<'doc> {
  #[default]
  None,
  Solid(Color),
  Theme(Cow<'doc, str>),
  Gradient(GradientFill<'doc>),
  Image {
    relationship_id: Option<Cow<'doc, str>>,
    tile: bool,
  },
  Pattern(PatternFill),
  /// A resolved full-color image brush, distinct from a two-color hatch.
  Texture(Box<TextureFill>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextureFill {
  pub bytes: bytes::Bytes,
  pub content_type: Option<String>,
  pub tile_size: super::Size,
  /// Sample grid selected by the fixed-output host for one physical tile.
  pub raster_sample_size: Option<(u32, u32)>,
  /// Top-left of one cell before the brush transform.
  pub origin: super::Point,
  pub transform: super::Transform,
  pub alt_text: Option<String>,
  pub blip_compression_state: super::BlipCompressionState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PatternFill {
  pub mask: PatternMask,
  /// Anchor the brush to the page so its tiles remain aligned across cells.
  pub page_origin: bool,
  /// An explicit tile origin in local drawing coordinates, in thousandths of a point.
  pub origin_milli_points: Option<[i32; 2]>,
  /// Physical width and height of one semantic 8×8 period, in thousandths of a point.
  ///
  /// DrawingML preset patterns and WordprocessingML shading use different
  /// host brushes even when their names look similar. Keeping the authored
  /// mask and tile size together prevents one host's scale from leaking into
  /// the other.
  pub tile_size_milli_points: u16,
  /// Lossless bitmap sampling topology for renderers that preserve the
  /// source application's fixed-output lattice.
  ///
  /// This is separate from the semantic period above. For example, Word may
  /// repeat an 8×8 mask four times in one 32×32 encoded tile, or reduce a
  /// block-constant 8×8 mask to a 2×2 encoded tile. Both representations have
  /// the same ideal brush but rasterize differently at device boundaries.
  pub bitmap_sampling: PatternBitmapSampling,
  pub foreground: Color,
  pub background: Color,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PatternBitmapSampling {
  image_size_px: u8,
  tile_repetitions: u8,
  /// Reversed worksheet brush axes retain their final sample in screen output.
  pub reflected_axes: [bool; 2],
}

impl PatternBitmapSampling {
  pub const NATIVE_8X8: Self = Self {
    image_size_px: 8,
    tile_repetitions: 1,
    reflected_axes: [false; 2],
  };

  pub(crate) const fn from_lattice(image_size_px: u8, tile_repetitions: u8) -> Self {
    Self {
      image_size_px: if image_size_px == 0 { 1 } else { image_size_px },
      reflected_axes: [false; 2],
      tile_repetitions: if tile_repetitions == 0 {
        1
      } else {
        tile_repetitions
      },
    }
  }

  pub const fn image_size_px(self) -> u8 {
    self.image_size_px
  }

  pub const fn tile_repetitions(self) -> u8 {
    self.tile_repetitions
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PatternMask {
  EmfPlusHatch(EmfPlusHatchStyle),
  Bitmap8([u8; 8]),
}

impl PatternFill {
  pub const DRAWINGML_TILE_SIZE_MILLI_POINTS: u16 = 6_000;
  const DRAWINGML_BITMAP_SAMPLING: PatternBitmapSampling =
    PatternBitmapSampling::from_lattice(16, 1);

  pub const fn drawingml(
    hatch_style: EmfPlusHatchStyle,
    foreground: Color,
    background: Color,
  ) -> Self {
    Self {
      mask: PatternMask::EmfPlusHatch(hatch_style),
      page_origin: false,
      origin_milli_points: None,
      tile_size_milli_points: Self::DRAWINGML_TILE_SIZE_MILLI_POINTS,
      // Word fixed output preserves the canonical 8×8 EMF+ mask as a
      // non-interpolated 16×16 image over one 6pt period. This 2× sampling
      // lattice is visible independently in relorientation.docx, dkvert.docx,
      // tdf167527_title_letters_cut_from_below.docx, and
      // dml-shape-fillpattern.docx PDFs: /BBox and /XStep are 16 while the
      // pattern matrix scales by 0.375pt. Retaining the lattice avoids device
      // antialiasing differences from vectorized 0.75pt mask cells.
      bitmap_sampling: Self::DRAWINGML_BITMAP_SAMPLING,
      foreground,
      background,
    }
  }

  pub const fn bitmap8(
    rows: [u8; 8],
    tile_size_milli_points: u16,
    foreground: Color,
    background: Color,
  ) -> Self {
    Self::bitmap8_sampled(
      rows,
      tile_size_milli_points,
      PatternBitmapSampling::NATIVE_8X8,
      foreground,
      background,
    )
  }

  pub(crate) const fn bitmap8_sampled(
    rows: [u8; 8],
    tile_size_milli_points: u16,
    bitmap_sampling: PatternBitmapSampling,
    foreground: Color,
    background: Color,
  ) -> Self {
    Self {
      mask: PatternMask::Bitmap8(rows),
      page_origin: false,
      origin_milli_points: None,
      tile_size_milli_points,
      bitmap_sampling,
      foreground,
      background,
    }
  }

  pub fn tile_size_points(self) -> f32 {
    f32::from(self.tile_size_milli_points) / 1_000.0
  }

  pub fn origin_points(self) -> Option<[f32; 2]> {
    self
      .origin_milli_points
      .map(|origin| origin.map(|coordinate| coordinate as f32 / 1_000.0))
  }

  pub(crate) fn anchor_to_tile_grid(&mut self, near: Point, translation: Point) {
    let period = self.tile_size_points();
    let origin = |edge: f32, offset: f32| {
      let aligned = ((edge + offset) / period).trunc() * period - offset;
      (aligned * 1_000.0).round() as i32
    };
    self.origin_milli_points = Some([
      origin(near.x.0, translation.x.0),
      origin(near.y.0, translation.y.0),
    ]);
  }

  pub fn bitmap_tile_size_points(self) -> f32 {
    self.tile_size_points() * f32::from(self.bitmap_sampling.tile_repetitions())
  }

  pub const fn pattern_rows(&self) -> &[u8; 8] {
    match &self.mask {
      PatternMask::EmfPlusHatch(style) => style.pattern_rows(),
      PatternMask::Bitmap8(rows) => rows,
    }
  }

  pub fn is_foreground(self, x: i32, y: i32) -> bool {
    let column = x.rem_euclid(8) as usize;
    let row = y.rem_euclid(8) as usize;
    self.pattern_rows()[row] & (0x80_u8 >> column) != 0
  }

  pub fn bitmap_sample_is_foreground(self, x: u32, y: u32) -> bool {
    let image_size = u32::from(self.bitmap_sampling.image_size_px());
    let mask_scale = 8 * u32::from(self.bitmap_sampling.tile_repetitions());
    let column = x.saturating_mul(mask_scale) / image_size;
    let row = y.saturating_mul(mask_scale) / image_size;
    self.is_foreground(column as i32, row as i32)
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GradientFill<'doc> {
  pub stops: Vec<GradientStop<'doc>>,
  pub angle_degrees: Option<f32>,
  /// Coordinate space used to define the gradient. When absent, the painted
  /// path bounds are used. Slide-background fills set this to the page bounds
  /// so clipping a shape does not restart the gradient inside that shape.
  pub definition_bounds: Option<super::Rect>,
  /// Resolved page-space endpoints for a transformed linear gradient. This
  /// keeps the gradient in the same local-to-page transform as its shape
  /// without forcing PDF backends to reconstruct DrawingML shape transforms.
  pub line: Option<(super::Point, super::Point)>,
  pub interpolation: GradientInterpolation,
  /// Paint this gradient without stop opacity in the final PDF. Keep the
  /// authored stop alpha for effect sampling: Word's archival output still
  /// derives a shape's shadow from its transparent source material.
  pub opaque_for_pdf: bool,
  /// Include the preceding reflected tile in the PDF axial shading. Excel
  /// chart brushes retain it even when clipping only exposes the next tile.
  pub reflect_linear_tile_for_pdf: bool,
  pub scaled: bool,
  /// Legacy VML maps the gradient normal through the inverse transpose of
  /// the host transform. Transforming endpoints instead changes the color
  /// planes when a nonsquare shape is resized.
  pub transform_as_normal: bool,
  /// Unresolved DrawingML `rotWithShape` intent. Hosts that lower a shape
  /// before its final page transform retain this until they can resolve the
  /// gradient line/path into page coordinates.
  pub rotate_with_shape: Option<bool>,
  /// Resolved path-gradient geometry. DrawingML defines this independently
  /// from the painted shape path; the latter remains on [`super::PathItem`]
  /// and acts as the final clip.
  pub path: Option<GradientPath>,
}

/// Static DrawingML path-gradient geometry after host inheritance and defaults
/// have been resolved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GradientPath {
  pub kind: GradientPathKind,
  /// Producer/host context needed when fixed-output implementations lower
  /// path gradients differently for text and drawing objects.
  pub context: GradientPathContext,
  /// Insets from the corresponding sides of the shape bounds, expressed as
  /// ratios. Positive values inset and negative values outset the focus path.
  pub fill_to: RelativeRect,
  /// Maps the unit shape bounds to page space. Keeping the full affine retains
  /// `rotWithShape`, flips, and non-square circle gradients without asking the
  /// PDF backend to reconstruct host shape transforms.
  pub transform: super::Transform,
  /// The authored tile rectangle is smaller than the owning shape, so Office
  /// mirrors successive copies in both axes while covering the shape.
  pub mirror_tile: bool,
}

/// Expands a DrawingML circle-gradient rectangle to its circumscribed circle.
///
/// PowerPoint uses half of the transformed rectangle's diagonal as the outer
/// radius. LibreOffice tracks the smaller-rendering interoperability gap as
/// tdf#166140 in `oox/source/drawingml/fillproperties.cxx`.
pub fn office_circle_gradient_transform(transform: super::Transform) -> super::Transform {
  let width = transform.m11.hypot(transform.m12);
  let height = transform.m21.hypot(transform.m22);
  let diameter = width.hypot(height);
  if width <= f32::EPSILON || height <= f32::EPSILON || diameter <= f32::EPSILON {
    return transform;
  }

  let m11 = transform.m11 / width * diameter;
  let m12 = transform.m12 / width * diameter;
  let m21 = transform.m21 / height * diameter;
  let m22 = transform.m22 / height * diameter;
  let center_x = transform.dx.0 + (transform.m11 + transform.m21) * 0.5;
  let center_y = transform.dy.0 + (transform.m12 + transform.m22) * 0.5;
  super::Transform {
    m11,
    m12,
    m21,
    m22,
    dx: Pt(center_x - (m11 + m21) * 0.5),
    dy: Pt(center_y - (m12 + m22) * 0.5),
  }
}

/// Resolves the fixed-output circle used for a path-gradient owner.
///
/// Drawing objects use the circumscribed circle centered on their transformed
/// rectangle. Wordprocessing text instead places the circle at the center of
/// `fillToRect` and grows it to the farthest transformed container corner.
/// The latter is observable in Word's PDF output even when the focus point is
/// outside the text container.
pub fn office_circle_gradient_path(mut path: GradientPath) -> GradientPath {
  if path.kind != GradientPathKind::Circle || path.mirror_tile {
    return path;
  }
  if path.context != GradientPathContext::WordprocessingText {
    path.transform = office_circle_gradient_transform(path.transform);
    return path;
  }

  let right = (1.0 - path.fill_to.right).max(path.fill_to.left);
  let bottom = (1.0 - path.fill_to.bottom).max(path.fill_to.top);
  let focus_x = (path.fill_to.left + right) * 0.5;
  let focus_y = (path.fill_to.top + bottom) * 0.5;
  let transform_point = |x: f32, y: f32| super::Point {
    x: Pt(
      path
        .transform
        .m11
        .mul_add(x, path.transform.m21.mul_add(y, path.transform.dx.0)),
    ),
    y: Pt(
      path
        .transform
        .m12
        .mul_add(x, path.transform.m22.mul_add(y, path.transform.dy.0)),
    ),
  };
  let focus = transform_point(focus_x, focus_y);
  let radius = [
    transform_point(0.0, 0.0),
    transform_point(1.0, 0.0),
    transform_point(1.0, 1.0),
    transform_point(0.0, 1.0),
  ]
  .into_iter()
  .map(|corner| (corner.x.0 - focus.x.0).hypot(corner.y.0 - focus.y.0))
  .max_by(f32::total_cmp)
  .unwrap_or_default();
  if !focus.x.0.is_finite()
    || !focus.y.0.is_finite()
    || !radius.is_finite()
    || radius <= f32::EPSILON
  {
    path.transform = office_circle_gradient_transform(path.transform);
    return path;
  }

  let diameter = radius * 2.0;
  path.fill_to = RelativeRect {
    left: 0.5,
    top: 0.5,
    right: 0.5,
    bottom: 0.5,
  };
  path.transform = super::Transform {
    m11: diameter,
    m12: 0.0,
    m21: 0.0,
    m22: diameter,
    dx: Pt(focus.x.0 - radius),
    dy: Pt(focus.y.0 - radius),
  };
  path
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GradientPathContext {
  #[default]
  DrawingObject,
  WordVmlShape,
  WordprocessingText,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GradientPathKind {
  #[default]
  Shape,
  Circle,
  Rectangle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RelativeRect {
  pub left: f32,
  pub top: f32,
  pub right: f32,
  pub bottom: f32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GradientInterpolation {
  #[default]
  LinearSrgb,
  /// Fixed-function scene vertex colors on a normalized 1/128 lattice.
  /// Stop RGB bytes encode the nearest 8-bit representation of each vertex;
  /// reconstruct the lattice value before interpolation, then round only
  /// when storing the raster sample.
  FixedGouraud7,
  /// VML's explicit sigma method uses the GDI+ sigma position falloff
  /// while interpolating the authored sRGB channel values directly.
  SigmaSrgb,
  /// Microsoft Office's fixed-format path for a two-stop DrawingML gradient
  /// uses the same gamma-correct sigma falloff exposed by the Windows GDI+
  /// linear gradient brush.
  PowerPointGammaSigma,
  /// PowerPoint's translucent linear brush inserts two byte-valued preset colors
  /// between authored stops, including in the separately painted opacity plane.
  PowerPointPreset,
  /// OfficeArt interpolates each RGB channel toward its brighter endpoint
  /// using a directional 1.875 power curve. This differs from a GDI+ gamma
  /// corrected sigma brush, especially when neither endpoint is black.
  OfficeArtPerChannelGamma,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GradientStop<'doc> {
  pub position: f32,
  pub color: Color,
  pub scheme: Option<Cow<'doc, str>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutFontRequest<'doc> {
  pub base: FontRequest<'doc>,
  pub families: ScriptFontFamilies<'doc>,
  pub small_caps: bool,
  pub character_spacing: Pt,
}

impl<'doc> LayoutFontRequest<'doc> {
  pub fn from_font_request(base: FontRequest<'doc>) -> Self {
    Self {
      families: ScriptFontFamilies {
        latin: base.family.clone(),
        high_ansi: base.family.clone(),
        ..ScriptFontFamilies::default()
      },
      base,
      small_caps: false,
      character_spacing: Pt::default(),
    }
  }

  pub fn for_script(&self, script: TextScript) -> FontRequest<'doc> {
    let mut request = self.base.clone();
    request.script = Some(script);
    if let Some(family) = self.families.family_for_script(script).cloned() {
      request.family = Some(family);
      request.theme_family = None;
    } else if let Some(theme_family) = self.families.theme_for_script(script) {
      request.theme_family = Some(theme_family);
    }
    request
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScriptFontFamilies<'doc> {
  pub latin: Option<Cow<'doc, str>>,
  pub high_ansi: Option<Cow<'doc, str>>,
  pub east_asian: Option<Cow<'doc, str>>,
  pub complex_script: Option<Cow<'doc, str>>,
  pub symbol: Option<Cow<'doc, str>>,
  pub latin_theme: Option<ThemeFontKind>,
  pub east_asian_theme: Option<ThemeFontKind>,
  pub complex_script_theme: Option<ThemeFontKind>,
}

impl<'doc> ScriptFontFamilies<'doc> {
  pub fn family_for_script(&self, script: TextScript) -> Option<&Cow<'doc, str>> {
    match script {
      TextScript::Han | TextScript::Hiragana | TextScript::Katakana | TextScript::Hangul => self
        .east_asian
        .as_ref()
        .or(self.high_ansi.as_ref())
        .or(self.latin.as_ref()),
      TextScript::Arabic | TextScript::Hebrew | TextScript::Devanagari | TextScript::Thai => self
        .complex_script
        .as_ref()
        .or(self.high_ansi.as_ref())
        .or(self.latin.as_ref()),
      TextScript::Common => self
        .symbol
        .as_ref()
        .or(self.high_ansi.as_ref())
        .or(self.latin.as_ref()),
      _ => self.high_ansi.as_ref().or(self.latin.as_ref()),
    }
  }

  pub fn theme_for_script(&self, script: TextScript) -> Option<ThemeFontKind> {
    match script {
      TextScript::Han | TextScript::Hiragana | TextScript::Katakana | TextScript::Hangul => {
        self.east_asian_theme.or(self.latin_theme)
      }
      TextScript::Arabic | TextScript::Hebrew | TextScript::Devanagari | TextScript::Thai => {
        self.complex_script_theme.or(self.latin_theme)
      }
      _ => self.latin_theme,
    }
  }
}
