mod circular_connector;
mod composite;
mod font_height;
mod hierarchy;
mod linear;
mod linear_nested;
mod linear_overlay;
mod radial;
mod snake;

use radial::{fit_radial_spokes, has_radial_spokes, radial_label_scale};

use std::collections::{HashMap, HashSet};

use kurbo::Affine;
use ooxmlsdk::schemas::{
  schemas_microsoft_com_office_drawing_2008_diagram as dsp,
  schemas_openxmlformats_org_drawingml_2006_diagram as dgm,
  schemas_openxmlformats_org_drawingml_2006_main as a,
};
use ooxmlsdk::simple_type::{Coordinate32Value, CoordinateValue};

use crate::common::{
  DrawingPath, drawingml_custom_geometry, drawingml_geometry, drawingml_preset_data,
  drawingml_preset_geometry,
};
use crate::model::RgbColor;
use crate::model::common_point;
use crate::render::math::text_math_text;
use crate::units::{MILLIMETERS_PER_INCH, POINTS_PER_INCH, millimeters_to_points};

// LibreOffice DiagramLayoutAtom::layoutShape() synthesizes this DrawingML
// hanging indent when stBulletLvl turns a SmartArt tx paragraph into a bullet.
pub(crate) const SMARTART_TX_BULLET_INDENT_EMU: i32 = 285_750;

pub(crate) fn smartart_bullet_indent_steps(font_size_hundredths: i32) -> i32 {
  match font_size_hundredths {
    ..=1_199 => 1,
    1_200..=1_599 => 2,
    1_600..=1_999 => 3,
    2_000..=2_799 => 4,
    _ => 5,
  }
}

// Microsoft's SmartArt layout documentation defines the default secondary
// font size used by bulleted lines as 78 percent of the primary font size.
const SMARTART_DEFAULT_SECONDARY_FONT_SCALE: f32 = 0.78;
// ECMA-376 preset shape adjustments use 100000 as the full guide scale,
// while diagram layout shape adjustments are stored as normalized doubles.
const DRAWINGML_ADJUST_FULL_SCALE: f64 = 100_000.0;
// SmartArt geometry references enter text-inset constraints as millimetres.
const GEOMETRY_TO_TEXT_MARGIN: f32 = MILLIMETERS_PER_INCH / POINTS_PER_INCH;

#[derive(Clone, Debug)]
pub struct DiagramShape {
  pub x: f32,
  pub y: f32,
  pub width: f32,
  pub height: f32,
  pub text_body: DiagramTextBody,
  pub preset_geometry: Option<Box<a::PresetGeometry>>,
  pub shape_properties: Option<Box<dgm::ShapeProperties>>,
  pub style: Option<Box<dgm::Style>>,
  pub line_fill: Option<RgbColor>,
  pub line_opacity: f32,
  pub text_fill: Option<RgbColor>,
  pub shape_rotation_deg: f32,
  pub text_rotation_deg: f32,
  pub draw_geometry: bool,
  pub is_connector: bool,
  pub connector_angle_deg: f32,
  pub connector_route: DiagramConnectorRoute,
  pub connector_dimension: dgm::ConnectorDimensionValues,
  pub connector_bend_at_end: bool,
  pub connector_begin_arrow: bool,
  pub connector_end_arrow: bool,
  pub connector_begin_points: Option<String>,
  pub connector_end_points: Option<String>,
  pub connector_beginning_padding: f32,
  pub connector_end_padding: f32,
  pub connector_bending_distance: f32,
  pub connector_start_override: Option<(f32, f32)>,
  pub connector_end_override: Option<(f32, f32)>,
  pub is_blip_placeholder: bool,
  pub fill: RgbColor,
  pub fill_opacity: f32,
  pub text_order: usize,
  pub font_size_pt: Option<f32>,
  pub minimum_font_size_pt: Option<f32>,
  pub font_sync_group: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiagramConnectorRoute {
  #[default]
  Straight,
  Bend,
  Curve,
  LongCurve,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ConnectorPointSet {
  #[default]
  Auto,
  TopCenter,
  BottomCenter,
  Center,
  MiddleLeft,
  MiddleRight,
  MiddleLeftOrRight,
  BottomLeft,
  BottomRight,
  TopLeft,
  TopRight,
  Radial,
}

impl DiagramShape {
  pub(crate) fn model_drawing_paths(&self) -> Option<Vec<DrawingPath>> {
    let mut paths = match self
      .shape_properties
      .as_deref()
      .and_then(|properties| properties.shape_properties_choice1.as_ref())
    {
      Some(dgm::ShapePropertiesChoice::PresetGeometry(preset)) => {
        drawingml_preset_geometry::paths(Some(preset), self.x, self.y, self.width, self.height)
      }
      Some(dgm::ShapePropertiesChoice::CustomGeometry(geometry)) => {
        drawingml_custom_geometry::paths(geometry, self.x, self.y, self.width, self.height)
      }
      None if self.is_connector => drawingml_preset_geometry::paths_with_quarter_turn_arcs(
        self.preset_geometry.as_deref()?,
        self.x,
        self.y,
        self.width,
        self.height,
      ),
      None => drawingml_preset_geometry::paths(
        Some(self.preset_geometry.as_deref()?),
        self.x,
        self.y,
        self.width,
        self.height,
      ),
    }?;
    reflect_diagram_paths(
      &mut paths,
      self
        .shape_properties
        .as_deref()
        .and_then(|properties| properties.transform2_d.as_deref()),
      DiagramBounds {
        x: self.x,
        y: self.y,
        width: self.width,
        height: self.height,
      },
    );
    Some(paths)
  }

  pub(crate) fn drawing_paths(&self) -> Option<Vec<DrawingPath>> {
    let mut paths = self.model_drawing_paths()?;
    let transform = Affine::rotate_about(
      f64::from(self.shape_rotation_deg.to_radians()),
      (
        f64::from(self.x + self.width / 2.0),
        f64::from(self.y + self.height / 2.0),
      ),
    );
    for path in &mut paths {
      path.commands =
        drawingml_geometry::transform_commands(std::mem::take(&mut path.commands), transform);
    }
    Some(paths)
  }

  pub(crate) fn connector_commands(&self) -> Vec<crate::common::PathCommand> {
    if self
      .preset_geometry
      .as_ref()
      .is_some_and(|g| g.preset == a::ShapeTypeValues::Arc)
      && let Some(path) = self
        .drawing_paths()
        .and_then(|paths| paths.into_iter().find(|p| p.stroke))
    {
      return path.commands;
    }
    let center_x = self.x + self.width / 2.0;
    let center_y = self.y + self.height / 2.0;
    let length = self.width.max(self.height).max(1.0);
    let radians = self.connector_angle_deg.to_radians();
    let delta = (radians.cos() * length / 2.0, radians.sin() * length / 2.0);
    let automatic_start = (center_x - delta.0, center_y - delta.1);
    let automatic_end = (center_x + delta.0, center_y + delta.1);
    let start = self.connector_start_override.unwrap_or_else(|| {
      diagram_connector_point(
        self.connector_begin_points.as_deref(),
        self,
        automatic_start,
        delta.0 >= 0.0,
      )
    });
    let end = self.connector_end_override.unwrap_or_else(|| {
      diagram_connector_point(
        self.connector_end_points.as_deref(),
        self,
        automatic_end,
        delta.0 < 0.0,
      )
    });
    let (start, end) = padded_connector_segment(
      start,
      end,
      self.connector_beginning_padding,
      self.connector_end_padding,
    );
    let mut commands = vec![crate::common::PathCommand::MoveTo(common_point(
      start.0, start.1,
    ))];
    match self.connector_route {
      DiagramConnectorRoute::Straight => {
        commands.push(crate::common::PathCommand::LineTo(common_point(
          end.0, end.1,
        )));
      }
      DiagramConnectorRoute::Bend => {
        let dx = end.0 - start.0;
        let dy = end.1 - start.1;
        let authored_distance = self.connector_bending_distance.min(dx.abs().max(dy.abs()));
        let (bend1, bend2) = if authored_distance > f32::EPSILON
          && (dy.abs() >= dx.abs()
            || matches!(
              self.connector_begin_points.as_deref(),
              Some("bCtr" | "tCtr")
            ) && matches!(self.connector_end_points.as_deref(), Some("bCtr" | "tCtr")))
        {
          // ECMA-376 defines bendDist from the connector's beginning,
          // independent of whether the routing algorithm chooses the
          // beginning or ending side as its preferred bend point.
          let bend_y = start.1 + dy.signum() * authored_distance;
          ((start.0, bend_y), (end.0, bend_y))
        } else if authored_distance > f32::EPSILON {
          let bend_x = start.0 + dx.signum() * authored_distance;
          ((bend_x, start.1), (bend_x, end.1))
        } else if self.connector_bend_at_end {
          ((start.0, end.1), (start.0, end.1))
        } else {
          ((end.0, start.1), (end.0, start.1))
        };
        if (bend1.0 - start.0).abs() > f32::EPSILON || (bend1.1 - start.1).abs() > f32::EPSILON {
          commands.push(crate::common::PathCommand::LineTo(common_point(
            bend1.0, bend1.1,
          )));
        }
        if (bend2.0 - bend1.0).abs() > f32::EPSILON || (bend2.1 - bend1.1).abs() > f32::EPSILON {
          commands.push(crate::common::PathCommand::LineTo(common_point(
            bend2.0, bend2.1,
          )));
        }
        commands.push(crate::common::PathCommand::LineTo(common_point(
          end.0, end.1,
        )));
      }
      DiagramConnectorRoute::Curve => {
        let control1 = if self.connector_bend_at_end {
          (start.0, (start.1 + end.1) / 2.0)
        } else {
          ((start.0 + end.0) / 2.0, start.1)
        };
        let control2 = if self.connector_bend_at_end {
          (end.0, (start.1 + end.1) / 2.0)
        } else {
          ((start.0 + end.0) / 2.0, end.1)
        };
        commands.push(crate::common::PathCommand::CubicTo {
          control1: common_point(control1.0, control1.1),
          control2: common_point(control2.0, control2.1),
          end: common_point(end.0, end.1),
        });
      }
      DiagramConnectorRoute::LongCurve => {
        let dx = end.0 - start.0;
        let dy = end.1 - start.1;
        let distance = dx.hypot(dy).max(1.0);
        let authored_sweep = self.connector_bending_distance.abs();
        let sweep = authored_sweep.max(distance / 2.0);
        let side = if self.connector_bend_at_end {
          1.0
        } else {
          -1.0
        };
        let normal = (-dy / distance * sweep * side, dx / distance * sweep * side);
        commands.push(crate::common::PathCommand::CubicTo {
          control1: common_point(start.0 + dx / 3.0 + normal.0, start.1 + dy / 3.0 + normal.1),
          control2: common_point(
            start.0 + dx * 2.0 / 3.0 + normal.0,
            start.1 + dy * 2.0 / 3.0 + normal.1,
          ),
          end: common_point(end.0, end.1),
        });
      }
    }
    commands
  }

  pub(crate) fn apply_connector_ends(&self, stroke: &mut crate::common::Stroke<'static>) {
    let arrow = crate::common::StrokeEnd {
      kind: crate::common::StrokeEndKind::Arrow,
      width: crate::common::StrokeEndSize::Medium,
      length: crate::common::StrokeEndSize::Medium,
    };
    if self.connector_begin_arrow {
      stroke.head_end = Some(arrow);
    }
    if self.connector_end_arrow {
      stroke.tail_end = Some(arrow);
    }
  }
}

fn padded_connector_segment(
  start: (f32, f32),
  end: (f32, f32),
  beginning_padding: f32,
  end_padding: f32,
) -> ((f32, f32), (f32, f32)) {
  let dx = end.0 - start.0;
  let dy = end.1 - start.1;
  let length = dx.hypot(dy);
  if length <= f32::EPSILON {
    return (start, end);
  }
  let beginning_padding = beginning_padding.max(0.0).min(length);
  let end_padding = end_padding.max(0.0).min(length - beginning_padding);
  let unit = (dx / length, dy / length);
  (
    (
      start.0 + unit.0 * beginning_padding,
      start.1 + unit.1 * beginning_padding,
    ),
    (end.0 - unit.0 * end_padding, end.1 - unit.1 * end_padding),
  )
}

fn diagram_connector_point(
  authored: Option<&str>,
  shape: &DiagramShape,
  automatic: (f32, f32),
  prefer_left: bool,
) -> (f32, f32) {
  match authored {
    Some("tCtr") => (shape.x + shape.width / 2.0, shape.y),
    Some("bCtr") => (shape.x + shape.width / 2.0, shape.y + shape.height),
    Some("ctr") => (shape.x + shape.width / 2.0, shape.y + shape.height / 2.0),
    Some("midL") => (shape.x, shape.y + shape.height / 2.0),
    Some("midR") => (shape.x + shape.width, shape.y + shape.height / 2.0),
    Some("midL midR") if prefer_left => (shape.x, shape.y + shape.height / 2.0),
    Some("midL midR") => (shape.x + shape.width, shape.y + shape.height / 2.0),
    Some("bL") => (shape.x, shape.y + shape.height),
    Some("bR") => (shape.x + shape.width, shape.y + shape.height),
    Some("tL") => (shape.x, shape.y),
    Some("tR") => (shape.x + shape.width, shape.y),
    Some("radial") | None => automatic,
    Some(_) => automatic,
  }
}

pub(crate) fn drawing_shape_paths(
  properties: &dsp::ShapeProperties,
  bounds: DiagramBounds,
) -> Option<Vec<DrawingPath>> {
  let mut paths = drawing_shape_model_paths(properties, bounds)?;
  let rotation = properties
    .transform2_d
    .as_deref()
    .and_then(|transform| transform.rotation)
    .unwrap_or_default() as f64
    / 60_000.0;
  if rotation != 0.0 {
    let transform = Affine::rotate_about(
      rotation.to_radians(),
      (
        f64::from(bounds.x + bounds.width / 2.0),
        f64::from(bounds.y + bounds.height / 2.0),
      ),
    );
    for path in &mut paths {
      path.commands =
        drawingml_geometry::transform_commands(std::mem::take(&mut path.commands), transform);
    }
  }
  Some(paths)
}

pub(crate) fn drawing_shape_model_paths(
  properties: &dsp::ShapeProperties,
  bounds: DiagramBounds,
) -> Option<Vec<DrawingPath>> {
  let mut paths = match properties.shape_properties_choice1.as_ref()? {
    dsp::ShapePropertiesChoice::PresetGeometry(preset) => drawingml_preset_geometry::paths(
      Some(preset),
      bounds.x,
      bounds.y,
      bounds.width,
      bounds.height,
    ),
    dsp::ShapePropertiesChoice::CustomGeometry(geometry) => {
      // Saved SmartArt connections commonly omit a:path/@w and @h. Their
      // coordinates use the source transform's EMU viewport.
      let viewport = properties
        .transform2_d
        .as_deref()
        .and_then(|transform| transform.extents.as_ref())
        .map(|extent| (extent.cx.to_emu() as f64, extent.cy.to_emu() as f64));
      drawingml_custom_geometry::paths_with_source_viewport(
        geometry,
        bounds.x,
        bounds.y,
        bounds.width,
        bounds.height,
        viewport,
      )
    }
  }?;
  reflect_diagram_paths(&mut paths, properties.transform2_d.as_deref(), bounds);
  Some(paths)
}

pub(crate) fn diagram_shape_reflection(
  transform: Option<&a::Transform2D>,
  center: kurbo::Point,
) -> Affine {
  let Some(transform) = transform else {
    return Affine::IDENTITY;
  };
  let sign = |flip: Option<ooxmlsdk::simple_type::BooleanValue>| {
    if flip.is_some_and(bool::from) {
      -1.0
    } else {
      1.0
    }
  };
  let sx = sign(transform.horizontal_flip);
  let sy = sign(transform.vertical_flip);
  Affine::new([
    sx,
    0.0,
    0.0,
    sy,
    (1.0 - sx) * center.x,
    (1.0 - sy) * center.y,
  ])
}

fn reflect_diagram_paths(
  paths: &mut [DrawingPath],
  transform: Option<&a::Transform2D>,
  bounds: DiagramBounds,
) {
  let center = kurbo::Point::new(
    f64::from(bounds.x) + f64::from(bounds.width) * 0.5,
    f64::from(bounds.y) + f64::from(bounds.height) * 0.5,
  );
  let reflection = diagram_shape_reflection(transform, center);
  if reflection != Affine::IDENTITY {
    for path in paths {
      path.commands =
        drawingml_geometry::transform_commands(std::mem::take(&mut path.commands), reflection);
    }
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiagramFontMargin {
  factor: f32,
  font_scale: Option<f32>,
}

impl DiagramFontMargin {
  pub(crate) fn points(self, size: f32) -> f32 {
    self.font_scale.map_or(size, |scale| (size * scale).round()) * self.factor
  }
}

#[derive(Clone, Copy, Debug)]
enum SecondaryFontSize {
  Points(f32),
  Relative(f32),
}

impl Default for SecondaryFontSize {
  fn default() -> Self {
    Self::Relative(SMARTART_DEFAULT_SECONDARY_FONT_SCALE)
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum DiagramBranchText {
  #[default]
  Independent,
  Descendants,
  RootAndDescendants,
}

#[derive(Clone, Debug, Default)]
pub struct DiagramTextBody {
  pub body_properties: Option<Box<a::BodyProperties>>,
  pub list_style: Option<Box<a::ListStyle>>,
  pub auto_fit: bool,
  pub(crate) layout_font_fixed: bool,
  pub(crate) maximum_layout_font_size_pt: Option<f32>,
  branch_text: DiagramBranchText,
  /// Insets resolved from font-size constraints must follow the fitted font;
  /// authored point/shape-relative distances retain their own owners.
  pub fitted_margins: [Option<DiagramFontMargin>; 4],
  pub paragraphs: Vec<DiagramTextParagraph>,
  custom_text: bool,
  descendant_text: bool,
}

impl DiagramTextBody {
  pub(crate) fn uses_font_based_bullet_indent(&self, paragraph: &DiagramTextParagraph) -> bool {
    self.branch_text != DiagramBranchText::Independent && paragraph.descendant_text
  }

  fn set_missing_layout_inset(&mut self, target: dgm::ConstraintValues, length_pt: f32) {
    use dgm::ConstraintValues as C;
    let body = self.body_properties.get_or_insert_with(Default::default);
    let inset = match target {
      C::LeftMargin => &mut body.left_inset,
      C::TopMargin => &mut body.top_inset,
      C::RightMargin => &mut body.right_inset,
      C::BottomMargin => &mut body.bottom_inset,
      _ => return,
    };
    inset.get_or_insert(Coordinate32Value::Emu(points_to_emu(length_pt)));
  }

  pub fn is_empty(&self) -> bool {
    self.paragraphs.iter().all(DiagramTextParagraph::is_empty)
  }

  fn source_order(&self) -> Option<usize> {
    self
      .paragraphs
      .iter()
      .filter_map(|paragraph| paragraph.source_order)
      .min()
  }

  fn uses_secondary_font_size(&self) -> bool {
    // Mixed parent/descendant bodies still own a primary font variable. The
    // body's aggregate descendant flag records any child text for anchoring;
    // only an entirely secondary body selects a secFontSz synchronization
    // group. Preserve the semantic binding even when child bullets are hidden.
    !self.paragraphs.is_empty()
      && self.paragraphs.iter().all(|paragraph| {
        paragraph.descendant_text
          || paragraph
            .paragraph_properties
            .as_deref()
            .and_then(|properties| properties.paragraph_properties_choice4.as_ref())
            .is_some_and(|bullet| !matches!(bullet, a::ParagraphPropertiesChoice4::NoBullet))
      })
  }

  fn append_point(&mut self, point: &dgm::Point, depth: i32) {
    let Some(text_body) = point.text_body.as_deref() else {
      return;
    };
    // Empty semantic paragraphs still occupy a line in a multi-point
    // text body. Presentation and transition points can also carry an
    // empty placeholder paragraph, which has no semantic line of its own.
    if text_body.paragraph.is_empty()
      || (!matches!(
        point.r#type.unwrap_or_default(),
        dgm::PointValues::Node | dgm::PointValues::Assistant
      ) && text_body
        .paragraph
        .iter()
        .all(|p| p.paragraph_choice.is_empty()))
    {
      return;
    }
    let custom_text = point
      .property_set
      .as_deref()
      .and_then(|properties| properties.text_changed)
      .is_some_and(|value| value.as_bool());
    if self.body_properties.is_none() {
      self.body_properties = Some(text_body.body_properties.clone());
      self.list_style = text_body.list_style.clone();
      self.custom_text = custom_text;
    }
    for paragraph in &text_body.paragraph {
      let mut diagram_paragraph = DiagramTextParagraph::from_dml_runs(paragraph);
      // When a semantic point has no custT, Word regenerates the run size
      // from the layout even if the data part contains a previous size.
      if !custom_text {
        for properties in diagram_paragraph
          .runs
          .iter_mut()
          .filter_map(|r| r.run_properties.as_mut())
        {
          properties.font_size = None;
        }
      }
      if depth != -1 {
        diagram_paragraph.apply_binding_depth(depth);
      }
      self.paragraphs.push(diagram_paragraph);
    }
  }

  fn apply_font_sizes(&mut self, primary_font_size_pt: f32, secondary_font_size_pt: f32) {
    let primary_font_size = (primary_font_size_pt * 100.0).round() as i32;
    let secondary_font_size = (secondary_font_size_pt * 100.0).round() as i32;
    for paragraph in &mut self.paragraphs {
      let uses_secondary_font_size = paragraph
        .paragraph_properties
        .as_deref()
        .and_then(|properties| properties.paragraph_properties_choice4.as_ref())
        .is_some_and(|bullet| !matches!(bullet, a::ParagraphPropertiesChoice4::NoBullet));
      let font_size = if uses_secondary_font_size {
        secondary_font_size
      } else {
        primary_font_size
      };
      if self.layout_font_fixed
        && let Some(properties) = paragraph.paragraph_properties.as_mut()
      {
        // For a fitted composite, the generated indent follows the final
        // paragraph size in 4.5 pt steps. Leave authored indents in place.
        let steps = smartart_bullet_indent_steps(font_size);
        let indent = (SMARTART_TX_BULLET_INDENT_EMU / 5) * steps;
        if paragraph.synthesized_bullet_left_margin {
          properties.left_margin = properties
            .left_margin
            .map(|margin| (margin / SMARTART_TX_BULLET_INDENT_EMU) * indent);
        }
        if paragraph.synthesized_bullet_indent {
          properties.indent = Some(-indent);
        }
      }
      if self.auto_fit
        && (paragraph.runs.is_empty() || paragraph.end_paragraph_run_properties.is_some())
      {
        // The paragraph mark occupies a full line in an empty bound point.
        // Word fits it at the same trial size as the other generated text.
        paragraph
          .end_paragraph_run_properties
          .get_or_insert_with(Default::default)
          .font_size = Some(font_size);
      }
      for run in &mut paragraph.runs {
        run.apply_layout_font_size(font_size);
      }
    }
  }

  fn enable_auto_fit_if_default_text(&mut self, has_direct_font_size: bool) {
    if !self.custom_text && !has_direct_font_size {
      self.auto_fit = true;
    }
  }

  fn has_direct_font_size(&self) -> bool {
    self
      .paragraphs
      .iter()
      .flat_map(|paragraph| &paragraph.runs)
      .any(|run| {
        run
          .run_properties
          .as_ref()
          .and_then(|properties| properties.font_size)
          .is_some()
      })
  }

  fn direct_primary_font_size_pt(&self) -> Option<f32> {
    let parent_level = self
      .paragraphs
      .iter()
      .filter_map(|paragraph| paragraph.level)
      .min()
      .unwrap_or(0);
    self
      .paragraphs
      .iter()
      .filter(|paragraph| paragraph.level.unwrap_or(parent_level) == parent_level)
      .flat_map(|paragraph| &paragraph.runs)
      .filter_map(|run| {
        run
          .run_properties
          .as_ref()
          .and_then(|properties| properties.font_size)
      })
      .max()
      .map(|font_size| font_size as f32 / 100.0)
  }

  fn apply_text_margins(
    &mut self,
    shape_width_pt: f32,
    shape_height_pt: f32,
    primary_font_size_pt: Option<f32>,
    secondary: SecondaryFontSize,
    data_node_type: Option<dgm::ElementValues>,
    constraints: &[DiagramConstraint],
  ) {
    let authored = self.body_properties.as_ref().map_or([false; 4], |p| {
      [p.left_inset, p.top_inset, p.right_inset, p.bottom_inset].map(|value| value.is_some())
    });
    let direct = self
      .direct_primary_font_size_pt()
      .filter(|size| *size > 0.0);
    let secondary_body = self.uses_secondary_font_size();
    if let Some(font_size_pt) = direct {
      // Native SmartArt uses 0.56 em on every side, based on the parent
      // text's primary size even when a descendant has larger type. An
      // authored body inset or a layout margin constraint overrides it.
      // AutoFit has no resolved primary size here; its defaults belong to
      // the later fitting owner, not the requested layout font-size limit.
      let margin = Coordinate32Value::Emu(points_to_emu(font_size_pt * 0.56));
      let properties = self
        .body_properties
        .get_or_insert_with(|| Box::new(a::BodyProperties::default()));
      properties.left_inset.get_or_insert(margin);
      properties.right_inset.get_or_insert(margin);
      properties.top_inset.get_or_insert(margin);
      properties.bottom_inset.get_or_insert(margin);
    } else if !self.custom_text
      && (!self.is_empty() || self.layout_font_fixed && !self.paragraphs.is_empty())
      && primary_font_size_pt.is_some()
    {
      // The default margin follows the fitted primary size. In an all-child
      // text body the formatter tries the secondary size, so recover its
      // primary variable before converting the margin to points.
      let primary_scale = match (secondary_body, secondary) {
        (true, SecondaryFontSize::Relative(scale)) => Some(scale.recip()),
        _ => None,
      };
      for (margin, authored) in self.fitted_margins.iter_mut().zip(authored) {
        if !authored {
          *margin = Some(DiagramFontMargin {
            factor: 0.56,
            font_scale: primary_scale,
          });
        }
      }
    }
    for constraint in constraints {
      if !constraint.for_name.is_empty()
        || constraint
          .point_type
          .is_some_and(|point_type| !diagram_element_type_matches(data_node_type, point_type))
        || !matches!(
          constraint.target,
          dgm::ConstraintValues::LeftMargin
            | dgm::ConstraintValues::RightMargin
            | dgm::ConstraintValues::TopMargin
            | dgm::ConstraintValues::BottomMargin
        )
      {
        continue;
      }
      // A customized run owns primFontSz. Its secondary variable can still
      // be supplied by the layout, independently of the actual glyph size.
      let font_margin = DiagramFontMargin {
        factor: constraint.factor,
        font_scale: None,
      };
      let (points, fitted) = match constraint.reference {
        dgm::ConstraintValues::Width => (
          Some(shape_width_pt * constraint.factor * GEOMETRY_TO_TEXT_MARGIN),
          None,
        ),
        dgm::ConstraintValues::Height => (
          Some(shape_height_pt * constraint.factor * GEOMETRY_TO_TEXT_MARGIN),
          None,
        ),
        dgm::ConstraintValues::PrimaryFontSize => (
          direct
            .or(primary_font_size_pt)
            .map(|size| font_margin.points(size)),
          direct.is_none().then_some(font_margin),
        ),
        dgm::ConstraintValues::SecondaryFontSize if secondary_body => (
          primary_font_size_pt.map(|size| font_margin.points(size)),
          Some(font_margin),
        ),
        dgm::ConstraintValues::SecondaryFontSize => match secondary {
          SecondaryFontSize::Points(size) => (Some(size * constraint.factor), None),
          SecondaryFontSize::Relative(scale) => {
            let margin = DiagramFontMargin {
              font_scale: Some(scale),
              ..font_margin
            };
            (
              direct
                .or(primary_font_size_pt)
                .map(|size| margin.points(size)),
              direct.is_none().then_some(margin),
            )
          }
        },
        reference @ (dgm::ConstraintValues::LeftMargin
        | dgm::ConstraintValues::TopMargin
        | dgm::ConstraintValues::RightMargin
        | dgm::ConstraintValues::BottomMargin)
          if constraint.ref_for_name.is_empty() =>
        {
          use dgm::ConstraintValues as C;
          let index = match reference {
            C::LeftMargin => 0,
            C::TopMargin => 1,
            C::RightMargin => 2,
            _ => 3,
          };
          let points = self
            .body_properties
            .as_ref()
            .and_then(|properties| {
              [
                properties.left_inset,
                properties.top_inset,
                properties.right_inset,
                properties.bottom_inset,
              ][index]
            })
            .map(|length| crate::units::emu_to_points(length.to_emu()) * constraint.factor);
          let fitted = self.fitted_margins[index].map(|mut margin| {
            margin.factor *= constraint.factor;
            margin
          });
          (points, fitted)
        }
        // A margin with neither a reference nor a comparison has the
        // CT_Constraint default val=0. Omitting the margin element entirely
        // leaves the text body's default inset in place.
        dgm::ConstraintValues::None
          if constraint.has_value
            || constraint.operator.unwrap_or_default() == dgm::BoolOperatorValues::None =>
        {
          (Some(constraint.value * constraint.factor), None)
        }
        _ => continue,
      };
      let Some(margin_pt) = points else { continue };
      let margin = Coordinate32Value::Emu(points_to_emu(margin_pt));
      let properties = self.body_properties.get_or_insert_with(Default::default);
      let (index, inset) = match constraint.target {
        dgm::ConstraintValues::LeftMargin => (0, &mut properties.left_inset),
        dgm::ConstraintValues::TopMargin => (1, &mut properties.top_inset),
        dgm::ConstraintValues::RightMargin => (2, &mut properties.right_inset),
        dgm::ConstraintValues::BottomMargin => (3, &mut properties.bottom_inset),
        _ => unreachable!("filtered to text margins"),
      };
      if authored[index] {
        continue;
      }
      self.fitted_margins[index] = fitted;
      *inset = Some(margin);
    }
  }

  fn set_default_vertical_anchor(&mut self, anchor: a::TextAnchoringTypeValues) {
    self
      .body_properties
      .get_or_insert_with(Default::default)
      .anchor
      .get_or_insert(anchor);
  }

  fn set_horizontal_anchor_center(&mut self, centered: bool) {
    self
      .body_properties
      .get_or_insert_with(Default::default)
      .anchor_center = Some(centered.into());
  }

  fn has_child_text(&self) -> bool {
    let Some(base_level) = self
      .paragraphs
      .iter()
      .filter_map(|paragraph| paragraph.level)
      .min()
    else {
      return false;
    };
    self
      .paragraphs
      .iter()
      .filter_map(|paragraph| paragraph.level)
      .any(|level| level > base_level)
  }

  fn is_right_to_left(&self) -> bool {
    self.paragraphs.iter().any(|paragraph| {
      paragraph
        .paragraph_properties
        .as_deref()
        .and_then(|properties| properties.right_to_left)
        .is_some_and(|value| value.as_bool())
    })
  }

  fn apply_text_algorithm_paragraph_rules(
    &mut self,
    start_bullets_at_level: i32,
    alignment: Option<a::TextAlignmentTypeValues>,
  ) {
    let Some(base_level) = self
      .paragraphs
      .iter()
      .filter_map(|paragraph| paragraph.level)
      .min()
    else {
      return;
    };
    let start_bullets_at_level = (start_bullets_at_level - 1).max(0) as u8;
    let mut is_bullet_list = false;
    for paragraph in &mut self.paragraphs {
      let normalized_level = paragraph
        .level
        .unwrap_or(base_level)
        .saturating_sub(base_level);
      paragraph.level = Some(normalized_level);
      let mut properties = paragraph.paragraph_properties.clone().unwrap_or_default();
      properties.level = Some(i32::from(normalized_level));
      if normalized_level >= start_bullets_at_level
        && !matches!(
          properties.paragraph_properties_choice4.as_ref(),
          Some(a::ParagraphPropertiesChoice4::NoBullet)
        )
      {
        if properties.left_margin.is_none() {
          properties.left_margin = Some(
            SMARTART_TX_BULLET_INDENT_EMU
              * i32::from(normalized_level - start_bullets_at_level + 1),
          );
          paragraph.synthesized_bullet_left_margin = true;
        }
        if properties.indent.is_none() {
          properties.indent = Some(-SMARTART_TX_BULLET_INDENT_EMU);
          paragraph.synthesized_bullet_indent = true;
        }
        properties
          .paragraph_properties_choice4
          .get_or_insert_with(|| {
            a::ParagraphPropertiesChoice4::CharacterBullet(a::CharacterBullet {
              char: "\u{2022}".to_string(),
            })
          });
        is_bullet_list = true;
      } else if properties.paragraph_properties_choice4.is_none() {
        properties.paragraph_properties_choice4 = Some(a::ParagraphPropertiesChoice4::NoBullet);
      }
      paragraph.paragraph_properties = Some(properties);
    }

    let alignment = alignment.or((!is_bullet_list).then_some(a::TextAlignmentTypeValues::Center));
    if let Some(alignment) = alignment {
      for paragraph in &mut self.paragraphs {
        let mut properties = paragraph.paragraph_properties.clone().unwrap_or_default();
        properties.alignment.get_or_insert(alignment);
        paragraph.paragraph_properties = Some(properties);
      }
    }
  }

  fn apply_algorithm_spacing(&mut self, algorithm: &LayoutAlgorithm) {
    let Some(base_level) = self
      .paragraphs
      .iter()
      .filter_map(|paragraph| paragraph.level)
      .min()
    else {
      return;
    };
    for paragraph in &mut self.paragraphs {
      // A presentation node can bind only descendants of its associated
      // semantic point. Their first displayed level is still child text;
      // normalizing that level must not select the parent spacing defaults
      // (ECMA-376 L.4.15.6.1.8, lnSpCh/lnSpAfChP). Keep the binding on each
      // paragraph so a mixed parent/descendant body retains both owners.
      let child = paragraph.descendant_text || paragraph.level.unwrap_or(base_level) > base_level;
      // MS-OI29500 §21.4.7.49: omitted tx parameters use 90% line
      // spacing and 35%/15% spacing after parent/child paragraphs. These
      // are layout defaults; authored paragraph spacing remains authoritative.
      let line_spacing = if child {
        algorithm.line_spacing_children
      } else {
        algorithm.line_spacing_parent
      }
      .unwrap_or(DEFAULT_TEXT_LINE_SPACING);
      let space_after = if child {
        algorithm.line_spacing_after_children
      } else {
        algorithm.line_spacing_after_parent
      }
      .unwrap_or(if child { 15.0 } else { 35.0 });
      let mut properties = paragraph.paragraph_properties.clone().unwrap_or_default();
      if properties.line_spacing.is_none() {
        properties.line_spacing = Some(Box::new(algorithm_line_spacing(line_spacing)));
      }
      if properties.space_after.is_none() {
        properties.space_after = Some(Box::new(a::SpaceAfter {
          space_after_choice: Some(a::SpaceAfterChoice::SpacingPercent(a::SpacingPercent {
            val: ooxmlsdk::units::DrawingmlPercentageValue::Decimal(
              (space_after * 1_000.0).round().clamp(0.0, 13_200_000.0) as i32,
            ),
          })),
        }));
      }
      paragraph.paragraph_properties = Some(properties);
    }
  }
}

#[derive(Clone, Debug, Default)]
pub struct DiagramTextParagraph {
  pub source_order: Option<usize>,
  pub level: Option<u8>,
  pub descendant_text: bool,
  pub paragraph_properties: Option<Box<a::ParagraphProperties>>,
  pub end_paragraph_run_properties: Option<Box<a::EndParagraphRunProperties>>,
  pub runs: Vec<DiagramTextRun>,
  pub synthesized_bullet_left_margin: bool,
  pub synthesized_bullet_indent: bool,
}

impl DiagramTextParagraph {
  fn from_dml_runs(source: &a::Paragraph) -> Self {
    let paragraph_properties = source.paragraph_properties.clone();
    let level = paragraph_properties
      .as_ref()
      .and_then(|properties| properties.level)
      .map(|level| level as u8);
    Self {
      source_order: None,
      level,
      descendant_text: false,
      paragraph_properties,
      end_paragraph_run_properties: source.end_paragraph_run_properties.clone(),
      runs: source
        .paragraph_choice
        .iter()
        .filter_map(DiagramTextRun::from_dml)
        .collect(),
      synthesized_bullet_left_margin: false,
      synthesized_bullet_indent: false,
    }
  }

  fn is_empty(&self) -> bool {
    self.runs.iter().all(|run| run.text.trim().is_empty())
  }

  fn apply_binding_depth(&mut self, depth: i32) {
    let clamped_depth = depth.clamp(0, 8);
    if self
      .paragraph_properties
      .as_ref()
      .and_then(|properties| properties.level)
      .is_none()
    {
      self.level = Some(clamped_depth as u8);
      let mut properties = self.paragraph_properties.clone().unwrap_or_default();
      properties.level = Some(clamped_depth);
      self.paragraph_properties = Some(properties);
    }
  }
}

#[derive(Clone, Debug)]
pub struct DiagramTextRun {
  pub text: String,
  pub kind: DiagramTextRunKind,
  pub field_type: Option<String>,
  pub run_properties: Option<Box<a::RunProperties>>,
  pub field_paragraph_properties: Option<Box<a::ParagraphProperties>>,
}

impl DiagramTextRun {
  fn from_dml(choice: &a::ParagraphChoice) -> Option<Self> {
    match choice {
      a::ParagraphChoice::Run(run) => Some(Self {
        text: run.text.clone(),
        kind: DiagramTextRunKind::Run,
        field_type: None,
        run_properties: run.run_properties.clone(),
        field_paragraph_properties: None,
      }),
      a::ParagraphChoice::Break(line_break) => Some(Self {
        text: "\n".to_string(),
        kind: DiagramTextRunKind::Break,
        field_type: None,
        run_properties: line_break.run_properties.clone(),
        field_paragraph_properties: None,
      }),
      a::ParagraphChoice::Field(field) => field.text.as_ref().map(|text| Self {
        text: text.clone(),
        kind: DiagramTextRunKind::Field,
        field_type: field.r#type.clone(),
        run_properties: field.run_properties.clone(),
        field_paragraph_properties: field.paragraph_properties.clone(),
      }),
      a::ParagraphChoice::TextMath(math) => Some(Self {
        text: text_math_text(math),
        kind: DiagramTextRunKind::Math,
        field_type: None,
        run_properties: None,
        field_paragraph_properties: None,
      }),
      a::ParagraphChoice::AlternateContent(_) => None,
    }
  }

  fn apply_layout_font_size(&mut self, font_size: i32) {
    if matches!(
      self.kind,
      DiagramTextRunKind::Run | DiagramTextRunKind::Field | DiagramTextRunKind::Math
    ) {
      let mut properties = self.run_properties.clone().unwrap_or_default();
      if properties.font_size.is_none() {
        properties.font_size = Some(font_size);
      }
      self.run_properties = Some(properties);
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DiagramTextRunKind {
  #[default]
  Run,
  Break,
  Field,
  Math,
}

#[derive(Clone, Debug)]
struct DiagramColorList {
  method: dgm::ColorApplicationMethodValues,
  colors: Vec<(RgbColor, f32)>,
}

impl DiagramColorList {
  fn sample(
    &self,
    properties: Option<&dgm::PropertySet>,
    fallback_index: usize,
  ) -> Option<(RgbColor, f32)> {
    use crate::common::color_math::HslColor;
    let index = properties
      .and_then(|p| p.presentation_style_index)
      .map_or(fallback_index, |i| i.max(0) as usize);
    let count = properties
      .and_then(|p| p.presentation_style_count)
      .unwrap_or_default()
      .max(0) as usize;
    let last = self.colors.len().checked_sub(1)?;
    let position = match self.method {
      dgm::ColorApplicationMethodValues::Span if count > 1 => {
        index.min(count - 1) as f32 * last as f32 / (count - 1) as f32
      }
      dgm::ColorApplicationMethodValues::Cycle if count > 0 => {
        let distance = index.min(count - 1) as f32 * (2 * last) as f32 / count as f32;
        last as f32 - (last as f32 - distance).abs()
      }
      _ => return Some(self.colors[index % self.colors.len()]),
    };
    let i = position.floor() as usize;
    let t = position.fract();
    let (first, alpha) = self.colors[i.min(last)];
    if t == 0.0 || i >= last {
      return Some((first, alpha));
    }
    let (next, next_alpha) = self.colors[i + 1];
    let a = HslColor::from_srgb8([first.r, first.g, first.b]);
    let b = HslColor::from_srgb8([next.r, next.g, next.b]);
    // Office interpolates the numeric HSL components between palette entries,
    // including descending hues. It ignores hueDir (MS-OI29500 §2.1.1630).
    let lerp = |x: f32, y: f32| x + (y - x) * t;
    let hue = |h: f32| if h.is_finite() { h } else { 0.0 };
    let [r, g, b] = HslColor {
      hue_degrees: lerp(hue(a.hue_degrees), hue(b.hue_degrees)),
      saturation: lerp(a.saturation, b.saturation),
      lightness: lerp(a.lightness, b.lightness),
    }
    .to_srgb8();
    Some((RgbColor { r, g, b }, lerp(alpha, next_alpha)))
  }
}

#[derive(Clone, Debug, Default)]
pub struct DiagramStyleColors {
  pub fill_by_label: HashMap<String, Vec<RgbColor>>,
  pub fill_opacity_by_label: HashMap<String, Vec<f32>>,
  pub line_by_label: HashMap<String, Vec<RgbColor>>,
  pub line_opacity_by_label: HashMap<String, Vec<f32>>,
  pub text_fill_by_label: HashMap<String, Vec<RgbColor>>,
}

#[derive(Clone, Copy)]
pub(crate) enum DiagramPaintChannel {
  Fill,
  Line,
  Effect,
  Text,
}

pub(crate) trait DiagramPalette {
  fn paint(
    &self,
    channel: DiagramPaintChannel,
    label: &str,
    properties: Option<&dgm::PropertySet>,
    iteration_index: usize,
  ) -> (Option<RgbColor>, f32);
}

impl DiagramPalette for DiagramStyleColors {
  fn paint(
    &self,
    channel: DiagramPaintChannel,
    label: &str,
    properties: Option<&dgm::PropertySet>,
    iteration_index: usize,
  ) -> (Option<RgbColor>, f32) {
    let (colors, opacities, index) = match channel {
      DiagramPaintChannel::Fill => (
        &self.fill_by_label,
        Some(&self.fill_opacity_by_label),
        properties
          .and_then(|p| p.presentation_style_index)
          .unwrap_or_default()
          .max(0) as usize,
      ),
      DiagramPaintChannel::Line => (
        &self.line_by_label,
        Some(&self.line_opacity_by_label),
        iteration_index,
      ),
      DiagramPaintChannel::Effect => return (None, 1.0),
      DiagramPaintChannel::Text => (&self.text_fill_by_label, None, iteration_index),
    };
    let rgb = colors
      .get(label)
      .filter(|v| !v.is_empty())
      .map(|v| v[index % v.len()]);
    let alpha = opacities
      .and_then(|labels| labels.get(label))
      .filter(|v| !v.is_empty())
      .map_or(1.0, |v| v[index % v.len()]);
    (rgb, alpha)
  }
}

impl DiagramPalette for DiagramColorPalette {
  fn paint(
    &self,
    channel: DiagramPaintChannel,
    label: &str,
    properties: Option<&dgm::PropertySet>,
    iteration_index: usize,
  ) -> (Option<RgbColor>, f32) {
    let lists = match channel {
      DiagramPaintChannel::Fill => &self.fill_by_label,
      DiagramPaintChannel::Line => &self.line_by_label,
      DiagramPaintChannel::Effect => &self.effect_by_label,
      DiagramPaintChannel::Text => &self.text_fill_by_label,
    };
    lists
      .get(label)
      .and_then(|list| list.sample(properties, iteration_index))
      .map_or((None, 1.0), |(rgb, alpha)| (Some(rgb), alpha))
  }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DiagramColorPalette {
  fill_by_label: HashMap<String, DiagramColorList>,
  line_by_label: HashMap<String, DiagramColorList>,
  effect_by_label: HashMap<String, DiagramColorList>,
  text_fill_by_label: HashMap<String, DiagramColorList>,
}

impl DiagramColorPalette {
  pub(crate) fn from_definition(
    definition: &dgm::ColorsDefinition,
    resolve: impl Fn(crate::pptx::drawingml::color::Color) -> Option<(RgbColor, f32)>,
  ) -> Self {
    use crate::pptx::drawingml::color::Color;
    let mut result = Self::default();
    for label in &definition.color_transform_style_label {
      if let Some(list) = &label.fill_color_list {
        let colors = list
          .fill_color_list_choice
          .iter()
          .filter_map(Color::from_diagram_fill_color_choice)
          .filter_map(&resolve)
          .collect();
        result.fill_by_label.insert(
          label.name.clone(),
          DiagramColorList {
            method: list.method.unwrap_or_default(),
            colors,
          },
        );
      }
      if let Some(list) = &label.line_color_list {
        let colors = list
          .line_color_list_choice
          .iter()
          .filter_map(Color::from_diagram_line_color_choice)
          .filter_map(&resolve)
          .collect();
        result.line_by_label.insert(
          label.name.clone(),
          DiagramColorList {
            method: list.method.unwrap_or_default(),
            colors,
          },
        );
      }
      if let Some(list) = &label.effect_color_list {
        let colors = list
          .effect_color_list_choice
          .iter()
          .map(Color::from_diagram_effect_color_choice)
          .filter_map(&resolve)
          .collect();
        result.effect_by_label.insert(
          label.name.clone(),
          DiagramColorList {
            method: list.method.unwrap_or_default(),
            colors,
          },
        );
      }
      if let Some(list) = &label.text_fill_color_list {
        let colors = list
          .text_fill_color_list_choice
          .iter()
          .filter_map(Color::from_diagram_text_fill_color_choice)
          .filter_map(&resolve)
          .collect();
        result.text_fill_by_label.insert(
          label.name.clone(),
          DiagramColorList {
            method: list.method.unwrap_or_default(),
            colors,
          },
        );
      }
    }
    result
  }
}

#[derive(Clone, Debug, Default)]
pub struct DiagramStyles {
  pub style_by_label: HashMap<String, Box<dgm::Style>>,
}

pub(crate) enum DiagramStyleSource<'a> {
  References(&'a DiagramStyles),
  Labels(HashMap<&'a str, &'a dgm::StyleLabel>),
}

impl<'a> DiagramStyleSource<'a> {
  pub(crate) fn from_definition(definition: &'a dgm::StyleDefinition) -> Self {
    Self::Labels(
      definition
        .style_label
        .iter()
        .map(|label| (label.name.as_str(), label))
        .collect(),
    )
  }

  pub(crate) fn lookup(&self, name: &str) -> (Option<&dgm::Style>, Option<&dgm::StyleLabel>) {
    match self {
      Self::References(styles) => (styles.style_by_label.get(name).map(Box::as_ref), None),
      Self::Labels(labels) => {
        let label = labels.get(name).copied();
        (label.and_then(|label| label.style.as_deref()), label)
      }
    }
  }
}

pub(crate) fn diagram_scene(scene: &dgm::Scene3D) -> a::Scene3DType {
  a::Scene3DType {
    camera: scene.camera.clone(),
    light_rig: scene.light_rig.clone(),
    backdrop: scene.backdrop.clone(),
    extension_list: scene.extension_list.clone(),
    ..Default::default()
  }
}

pub(crate) fn nondefault_scene(scene: &dgm::Scene3D) -> bool {
  let default_camera = a::Camera {
    preset: a::PresetCameraValues::OrthographicFront,
    ..Default::default()
  };
  let default_light = a::LightRig {
    rig: a::LightRigValues::ThreePoints,
    direction: a::LightRigDirectionValues::Top,
    ..Default::default()
  };
  *scene.camera != default_camera || *scene.light_rig != default_light || scene.backdrop.is_some()
}

fn inherit_shape_3d(properties: &mut Option<Box<dgm::ShapeProperties>>, label: &dgm::StyleLabel) {
  if let Some(scene) = label.scene3_d.as_deref().filter(|s| nondefault_scene(s)) {
    let properties = properties.get_or_insert_with(Default::default);
    properties
      .scene3_d_type
      .get_or_insert_with(|| Box::new(diagram_scene(scene)));
  }
  let Some(surface) = label
    .shape3_d
    .as_deref()
    .filter(|s| **s != dgm::Shape3D::default())
  else {
    return;
  };
  properties
    .get_or_insert_with(Default::default)
    .shape3_d_type
    .get_or_insert_with(|| {
      Box::new(a::Shape3DType {
        z: surface.z.map(CoordinateValue::Emu),
        extrusion_height: surface.extrusion_height.map(CoordinateValue::Emu),
        contour_width: surface.contour_width.map(CoordinateValue::Emu),
        preset_material: surface.preset_material,
        bevel_top: surface.bevel_top.clone(),
        bevel_bottom: surface.bevel_bottom.clone(),
        extrusion_color: surface.extrusion_color.clone(),
        contour_color: surface.contour_color.clone(),
        extension_list: surface.extension_list.clone(),
        ..Default::default()
      })
    });
}

fn inherit_text_3d(body: &mut DiagramTextBody, label: &dgm::StyleLabel) {
  let Some(choice) = label
    .text_properties
    .as_ref()
    .and_then(|p| p.text_properties_choice.as_ref())
  else {
    return;
  };
  let body = body.body_properties.get_or_insert_with(Default::default);
  body
    .body_properties_choice2
    .get_or_insert_with(|| match choice {
      dgm::TextPropertiesChoice::Shape3DType(surface) => {
        a::BodyPropertiesChoice2::Shape3DType(surface.clone())
      }
      dgm::TextPropertiesChoice::FlatText(flat) => a::BodyPropertiesChoice2::FlatText(flat.clone()),
    });
  if let Some(scene) = label.scene3_d.as_deref().filter(|s| nondefault_scene(s)) {
    body
      .scene3_d_type
      .get_or_insert_with(|| Box::new(diagram_scene(scene)));
  }
}

#[derive(Clone, Copy, Debug)]
pub struct DiagramBounds {
  pub x: f32,
  pub y: f32,
  pub width: f32,
  pub height: f32,
}

pub fn layout_shapes(
  data: &dgm::DataModelRoot,
  layout: Option<&dgm::LayoutDefinition>,
  styles: Option<&DiagramStyles>,
  colors: Option<&DiagramStyleColors>,
  bounds: DiagramBounds,
  accent_fill: RgbColor,
) -> Vec<DiagramShape> {
  layout_shapes_with_palette(
    data,
    layout,
    styles.map(DiagramStyleSource::References).as_ref(),
    colors.map(|p| p as &dyn DiagramPalette),
    bounds,
    accent_fill,
    &mut |_, _| None,
  )
  .into_iter()
  .map(|entry| entry.shape)
  .collect()
}

#[derive(Clone, Copy)]
pub(crate) enum DiagramLabelMeasure {
  FitScale { shape_local_extents: bool },
  RequiredHeight { font_linked: bool },
  WidthFitScale { wrap: bool },
}

type DiagramLabelFit<'a> = dyn FnMut(&DiagramShape, DiagramLabelMeasure) -> Option<f32> + 'a;

struct DiagramLayoutMeasurements<'a, 'fit> {
  assigned_height: f32,
  parent_algorithm: Option<dgm::AlgorithmValues>,
  sibling_font_heights: &'a mut HashMap<String, font_height::Layout>,
  label_fit: &'a mut DiagramLabelFit<'fit>,
}

impl DiagramLayoutMeasurements<'_, '_> {
  fn owns_composite_frame(&self) -> bool {
    self
      .parent_algorithm
      .is_none_or(|kind| kind == dgm::AlgorithmValues::Composite)
  }
}

pub(crate) struct PlacedDiagramShape {
  pub(crate) shape: DiagramShape,
  /// The layout algorithm has converted the visual slot to shape axes.
  pub(crate) shape_local_extents: bool,
  pub(crate) has_palette_fill: bool,
  pub(crate) palette_effect_color: Option<(RgbColor, f32)>,
}

pub(crate) fn layout_shapes_with_palette(
  data: &dgm::DataModelRoot,
  layout: Option<&dgm::LayoutDefinition>,
  styles: Option<&DiagramStyleSource<'_>>,
  colors: Option<&dyn DiagramPalette>,
  bounds: DiagramBounds,
  accent_fill: RgbColor,
  label_fit: &mut DiagramLabelFit<'_>,
) -> Vec<PlacedDiagramShape> {
  // SmartArtDiagram::createShapeHierarchyFromModel() creates shapes from the
  // diagram data model, then applies layout atoms. This is the shared entry
  // point for that same model-to-shapes stage.
  if let Some(layout) = layout
    && let Some(mut tree) =
      build_diagram_shape_tree(data, layout, styles, colors, accent_fill, bounds)
  {
    layout_diagram_shape_tree(&mut tree, label_fit);
    let mut entries = Vec::new();
    collect_diagram_paint_entries(&tree, bounds.x, bounds.y, &mut entries);
    return entries
      .into_iter()
      .filter(|entry| !entry.is_text || !entry.node.draws_geometry())
      .map(|entry| PlacedDiagramShape {
        shape: diagram_shape(entry.node, entry.x, entry.y),
        shape_local_extents: entry.node.shape_local_extents,
        has_palette_fill: entry.node.has_palette_fill,
        palette_effect_color: entry.node.palette_effect_color,
      })
      .collect();
  }

  Vec::new()
}

#[derive(Clone, Debug)]
struct DiagramShapeNode {
  internal_name: String,
  text_body: DiagramTextBody,
  fill: RgbColor,
  fill_opacity: f32,
  has_palette_fill: bool,
  palette_effect_color: Option<(RgbColor, f32)>,
  x: f32,
  y: f32,
  width: f32,
  height: f32,
  hierarchy_children_placed: bool,
  linear_children_placed: bool,
  hierarchy_connector: Option<hierarchy::Connector>,
  position_offset_fraction: (f32, f32),
  neighbor_offset_fraction: (f32, f32),
  position_reference_size: (f32, f32),
  move_with: Option<String>,
  custom_scale: (f32, f32),
  algorithms: Vec<LayoutAlgorithm>,
  child_order: dgm::ChildOrderValues,
  has_geometry: bool,
  hidden_geometry: bool,
  is_connector: bool,
  shape_rotation_deg: f32,
  shape_local_extents: bool,
  connector_angle_deg: f32,
  connector_route: DiagramConnectorRoute,
  connector_dimension: dgm::ConnectorDimensionValues,
  connector_bend_at_end: bool,
  connector_begin_arrow: bool,
  connector_end_arrow: bool,
  connector_begin_points: Option<String>,
  connector_end_points: Option<String>,
  connector_beginning_padding: f32,
  connector_end_padding: f32,
  connector_bending_distance: f32,
  connector_source_node: Option<String>,
  connector_destination_node: Option<String>,
  connector_route_shortest_distance: bool,
  connector_start_override: Option<(f32, f32)>,
  connector_end_override: Option<(f32, f32)>,
  is_blip_placeholder: bool,
  z_order_offset: i32,
  shape_properties: Option<Box<dgm::ShapeProperties>>,
  preset_geometry: Option<Box<a::PresetGeometry>>,
  style: Option<Box<dgm::Style>>,
  line_fill: Option<RgbColor>,
  line_opacity: f32,
  text_fill: Option<RgbColor>,
  text_rotation_deg: f32,
  aspect_ratio: f32,
  data_node_type: Option<dgm::ElementValues>,
  font_size_pt: Option<f32>,
  resolved_layout_fonts: Option<(f32, SecondaryFontSize)>,
  minimum_font_size_pt: Option<f32>,
  font_sync_group: Option<String>,
  text_order: usize,
  constraints: Vec<DiagramConstraint>,
  direct_constraints: Vec<DiagramConstraint>,
  size_constraints_applied: bool,
  composite_anchor_scale: Option<f32>,
  outer_linear_size: [Option<f32>; 2],
  outer_user_values: Vec<(dgm::ConstraintValues, f32)>,
  linear_geometry_scale: (f32, f32),
  linear_connector_slot: bool,
  linear_connector: Option<Box<linear::NamedConnector>>,
  radial_connector: Option<RadialConnector>,
  circular_connector: Option<circular_connector::Dimensions>,
  rules: Vec<DiagramRule>,
  children: Vec<DiagramShapeNode>,
}

#[derive(Clone, Copy, Debug)]
enum RadialConnector {
  Fitted {
    label_scale: f32,
    connection_distance: f32,
  },
  BetweenGroups,
}

// Word measures automatic block-arrow clearances from the source and
// destination ellipse boundaries, respectively.
const RADIAL_BEGIN_PAD: f32 = 0.22;
const RADIAL_END_PAD: f32 = 0.25;

#[derive(Clone, Copy, Debug)]
struct PresentationDataBinding<'a> {
  point: &'a dgm::Point,
  depth: i32,
  source_order: usize,
}

#[derive(Clone, Debug)]
struct DiagramConstraint {
  for_name: String,
  ref_for_name: String,
  factor: f32,
  value: f32,
  has_value: bool,
  target: dgm::ConstraintValues,
  reference: dgm::ConstraintValues,
  relationship: Option<dgm::ConstraintRelationshipValues>,
  reference_relationship: Option<dgm::ConstraintRelationshipValues>,
  operator: Option<dgm::BoolOperatorValues>,
  point_type: Option<dgm::ElementValues>,
  reference_point_type: Option<dgm::ElementValues>,
}

#[derive(Clone, Debug)]
struct DiagramRule {
  for_name: String,
  target: dgm::ConstraintValues,
  point_type: Option<dgm::ElementValues>,
  value: f32,
  child_factor: Option<f32>,
  self_growth_factor: Option<f32>,
}

#[derive(Clone, Debug)]
struct LayoutAlgorithm {
  kind: dgm::AlgorithmValues,
  linear_direction: LinearDirection,
  secondary_linear_direction: LinearDirection,
  child_direction: Option<dgm::ChildDirectionValues>,
  child_alignment: Option<ChildAlignment>,
  secondary_child_alignment: Option<ChildAlignment>,
  horizontal_alignment: Option<AxisAlignment>,
  vertical_alignment: Option<AxisAlignment>,
  node_horizontal_alignment: Option<AxisAlignment>,
  node_vertical_alignment: Option<AxisAlignment>,
  hierarchy_alignment: Option<dgm::HierarchyAlignmentValues>,
  grow_direction: GrowDirection,
  continue_direction: ContinueDirection,
  flow_direction: dgm::FlowDirectionValues,
  breakpoint: dgm::BreakpointValues,
  breakpoint_fixed_value: usize,
  offset: dgm::OffsetValues,
  start_angle: f32,
  span_angle: f32,
  start_element: dgm::StartingElementValues,
  center_shape_mapping_first_node: bool,
  rotation_path_along_path: bool,
  aspect_ratio: Option<f32>,
  auto_text_rotation: Option<dgm::AutoTextRotationValues>,
  text_anchor_horizontal_center: Option<bool>,
  text_anchor_vertical: Option<dgm::TextAnchorVerticalValues>,
  text_anchor_horizontal_with_children_center: Option<bool>,
  text_anchor_vertical_with_children: Option<dgm::TextAnchorVerticalValues>,
  start_bullets_at_level: i32,
  parent_text_left_to_right_alignment: Option<dgm::TextAlignmentValues>,
  parent_text_right_to_left_alignment: Option<dgm::TextAlignmentValues>,
  shape_text_left_to_right_alignment_with_children: Option<dgm::TextAlignmentValues>,
  shape_text_right_to_left_alignment_with_children: Option<dgm::TextAlignmentValues>,
  text_alignment: Option<dgm::TextAlignmentValues>,
  text_direction: dgm::TextDirectionValues,
  text_block_direction: dgm::TextBlockDirectionValues,
  fallback_dimension: dgm::FallbackDimensionValues,
  pyramid_accent_position: dgm::PyramidAccentPositionValues,
  pyramid_accent_text_margin: dgm::PyramidAccentTextMarginValues,
  pyramid_level_node: Option<String>,
  pyramid_accent_background_node: Option<String>,
  pyramid_accent_text_node: Option<String>,
  line_spacing_parent: Option<f32>,
  line_spacing_after_parent: Option<f32>,
  line_spacing_children: Option<f32>,
  line_spacing_after_children: Option<f32>,
  connector_route: DiagramConnectorRoute,
  connector_dimension: Option<dgm::ConnectorDimensionValues>,
  connector_bend_at_end: bool,
  connector_begin_arrow: bool,
  connector_end_arrow: Option<bool>,
  connector_begin_points: ConnectorPointSet,
  connector_end_points: ConnectorPointSet,
  connector_source_node: Option<String>,
  connector_destination_node: Option<String>,
  connector_route_shortest_distance: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LinearDirection {
  #[default]
  Left,
  Right,
  Top,
  Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GrowDirection {
  #[default]
  TopLeft,
  TopRight,
  BottomLeft,
  BottomRight,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ContinueDirection {
  #[default]
  SameDirection,
  ReverseDirection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChildAlignment {
  Top,
  Bottom,
  Left,
  Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AxisAlignment {
  Start,
  Center,
  End,
  None,
}

pub fn presentation_point_list_orders(data: &dgm::DataModelRoot) -> HashMap<String, usize> {
  let points = diagram_points(data);
  let data_orders: HashMap<&str, usize> = points
    .iter()
    .enumerate()
    .filter(|(_, point)| {
      point
        .r#type
        .is_none_or(|kind| matches!(kind, dgm::PointValues::Node | dgm::PointValues::Assistant))
    })
    .map(|(order, point)| (point.model_id.as_str(), order))
    .collect();
  let Some(connections) = data.connection_list.as_ref() else {
    return HashMap::new();
  };
  connections
    .connection
    .iter()
    .filter(|connection| connection.r#type == Some(dgm::ConnectionValues::PresentationOf))
    .filter_map(|connection| {
      data_orders
        .get(connection.source_id.as_str())
        .map(|order| (connection.destination_id.clone(), *order))
    })
    .collect()
}

pub fn presentation_point_text_fills(
  data: &dgm::DataModelRoot,
  colors: Option<&DiagramStyleColors>,
) -> HashMap<String, RgbColor> {
  presentation_point_palette_fills(data, colors.map(|p| p as &dyn DiagramPalette))
}

pub(crate) fn presentation_point_palette_fills(
  data: &dgm::DataModelRoot,
  colors: Option<&dyn DiagramPalette>,
) -> HashMap<String, RgbColor> {
  let Some(colors) = colors else {
    return HashMap::new();
  };
  diagram_points(data)
    .into_iter()
    .filter_map(|point| {
      let properties = point.property_set.as_deref()?;
      let label = properties.presentation_style_label.as_deref()?;
      let index = properties
        .presentation_style_index
        .unwrap_or_default()
        .max(0) as usize;
      let (color, _) = colors.paint(DiagramPaintChannel::Text, label, Some(properties), index);
      color.map(|rgb| (point.model_id.clone(), rgb))
    })
    .collect()
}

// MS-OI29500 §21.4.7.49 gives both levels the same default.
const DEFAULT_TEXT_LINE_SPACING: f32 = 90.0;

fn algorithm_line_spacing(percent: f32) -> a::LineSpacing {
  a::LineSpacing {
    line_spacing_choice: Some(a::LineSpacingChoice::SpacingPercent(a::SpacingPercent {
      val: ooxmlsdk::units::DrawingmlPercentageValue::Decimal(
        (percent * 1_000.0).round().clamp(0.0, 13_200_000.0) as i32,
      ),
    })),
  }
}

/// MS-ODRAWXML §1.3.4 joins a cached shape's presentation ID to the
/// text-algorithm node sharing its semantic association. A shape can also
/// be its own text node. Keep ambiguous sibling associations unresolved.
pub(crate) struct CachedTextNode<'a> {
  pub label: Option<&'a str>,
  properties: &'a dgm::PropertySet,
  pub separate_geometry: Option<&'a dgm::PropertySet>,
  pub body: Option<&'a dgm::TextBody>,
  text_algorithm: Option<&'a dgm::Algorithm>,
}

impl CachedTextNode<'_> {
  pub(crate) fn needs_scaled_text_layout(&self, layout: &dgm::LayoutDefinition) -> bool {
    use dgm::LayoutNodeChoice as Choice;

    // Only the composite's own children have a frame expressed directly
    // in the canvas. Nested and linked text slots have a different owner.
    let Some(name) = self.properties.presentation_name.as_deref() else {
      return false;
    };
    let scaled = [self.properties.width_scale, self.properties.height_scale]
      .into_iter()
      .flatten()
      .any(|value| value >= 0 && value != 100_000);
    if !scaled
      || self.body.is_none()
      || self.text_algorithm.is_none()
      || self.separate_geometry.is_some()
    {
      return false;
    }
    let root = &layout.layout_node;
    let composite = root.layout_node_choice.iter().any(|choice| {
      matches!(choice, Choice::Algorithm(algorithm) if algorithm.r#type == dgm::AlgorithmValues::Composite)
    });
    composite
      && direct_constraints(root).iter().any(|constraint| {
        constraint.for_name == name
          && matches!(
            constraint.target,
            dgm::ConstraintValues::Width | dgm::ConstraintValues::Height
          )
      })
  }

  pub(crate) fn line_spacing(&self, child: bool) -> Option<a::LineSpacing> {
    let parameter = if child {
      dgm::ParameterIdValues::LineSpacingChildren
    } else {
      dgm::ParameterIdValues::LineSpacingParent
    };
    Some(algorithm_line_spacing(
      algorithm_parameter_f32(self.text_algorithm?, parameter).unwrap_or(DEFAULT_TEXT_LINE_SPACING),
    ))
  }

  pub(crate) fn geometry_properties(&self) -> &dgm::PropertySet {
    self.separate_geometry.unwrap_or(self.properties)
  }

  pub(crate) fn palette_fill(&self, palette: &dyn DiagramPalette) -> Option<(RgbColor, f32)> {
    let (color, opacity) = palette.paint(
      DiagramPaintChannel::Text,
      self.label?,
      Some(self.properties),
      0,
    );
    color.map(|color| (color, opacity))
  }
}

pub(crate) fn cached_text_nodes<'a>(
  data: &'a dgm::DataModelRoot,
  layout: Option<&'a dgm::LayoutDefinition>,
) -> impl Iterator<Item = (&'a str, CachedTextNode<'a>)> {
  let points = diagram_points(data);
  let mut text_layouts = HashMap::new();
  if let Some(layout) = layout {
    visit_layout_atoms(&layout.layout_node, &mut |node, atom| {
      if let LayoutAtom::Algorithm(alg) = atom
        && alg.r#type == dgm::AlgorithmValues::Text
        && let Some(name) = node.name.as_deref()
      {
        text_layouts.insert(name, (node, alg));
      }
    });
  }
  let mut text_by_association = HashMap::new();
  for point in &points {
    if let Some(layout) = presentation_name(point).and_then(|name| text_layouts.get(name))
      && let Some(association) = presentation_association_id(point)
    {
      let binding = (*point, *layout);
      text_by_association
        .entry(association)
        .and_modify(|v| *v = None)
        .or_insert(Some(binding));
    }
  }
  let source_bodies: HashMap<_, _> = points
    .iter()
    .filter_map(|p| Some((p.model_id.as_str(), p.text_body.as_deref()?)))
    .collect();
  let mut body_by_presentation = HashMap::new();
  if let Some(connections) = &data.connection_list {
    for connection in &connections.connection {
      if connection.r#type == Some(dgm::ConnectionValues::PresentationOf)
        && let Some(body) = source_bodies.get(connection.source_id.as_str())
      {
        body_by_presentation
          .entry(connection.destination_id.as_str())
          .and_modify(|v| *v = None)
          .or_insert(Some(*body));
      }
    }
  }
  points.into_iter().filter_map(move |point| {
    let binding = presentation_name(point)
      .and_then(|name| text_layouts.get(name))
      .map(|layout| (point, *layout))
      .or_else(|| {
        text_by_association
          .get(presentation_association_id(point)?)
          .copied()
          .flatten()
      });
    let properties = binding
      .map_or(point, |(text, _)| text)
      .property_set
      .as_deref()?;
    let label = binding
      .and_then(|(_, (layout, _))| layout.style_label.as_deref())
      .or(properties.presentation_style_label.as_deref());
    let separate_geometry = binding
      .filter(|(text, _)| text.model_id != point.model_id)
      .and(point.property_set.as_deref());
    let body = binding.and_then(|(text, _)| {
      body_by_presentation
        .get(text.model_id.as_str())
        .copied()
        .flatten()
    });
    Some((
      point.model_id.as_str(),
      CachedTextNode {
        label,
        properties,
        separate_geometry,
        body,
        text_algorithm: binding.map(|(_, (_, algorithm))| algorithm),
      },
    ))
  })
}

pub(crate) fn diagram_root_scene(data: &dgm::DataModelRoot) -> Option<&a::Scene3DType> {
  diagram_points(data)
    .into_iter()
    .find(|point| point.r#type == Some(dgm::PointValues::Document))?
    .shape_properties
    .as_deref()?
    .scene3_d_type
    .as_deref()
}

fn diagram_points(data: &dgm::DataModelRoot) -> Vec<&dgm::Point> {
  data
    .point_list
    .xml_children
    .iter()
    .filter_map(|child| match child {
      dgm::PointListChoice::Point(point) => Some(point.as_ref()),
      dgm::PointListChoice::AlternateContent(_) => None,
    })
    .collect()
}

fn build_diagram_shape_tree(
  data: &dgm::DataModelRoot,
  layout: &dgm::LayoutDefinition,
  styles: Option<&DiagramStyleSource<'_>>,
  colors: Option<&dyn DiagramPalette>,
  fallback_fill: RgbColor,
  bounds: DiagramBounds,
) -> Option<DiagramShapeNode> {
  let connections = data.connection_list.as_ref()?;
  let points = diagram_points(data);
  let metrics = layout_node_metrics(Some(layout));
  let point_by_id: HashMap<&str, &dgm::Point> = points
    .iter()
    .copied()
    .map(|point| (point.model_id.as_str(), point))
    .collect();
  let mut data_by_presentation: HashMap<&str, Vec<(u32, PresentationDataBinding<'_>)>> =
    HashMap::new();
  let point_orders: HashMap<&str, usize> = points
    .iter()
    .enumerate()
    .map(|(index, point)| (point.model_id.as_str(), index))
    .collect();
  let mut points_by_presentation_name: HashMap<&str, Vec<&dgm::Point>> = HashMap::new();
  for point in &points {
    if let Some(name) = presentation_name(point) {
      points_by_presentation_name
        .entry(name)
        .or_default()
        .push(point);
    }
  }
  for connection in &connections.connection {
    if connection.r#type == Some(dgm::ConnectionValues::PresentationOf)
      && let (Some(data_point), Some(presentation_point)) = (
        point_by_id.get(connection.source_id.as_str()),
        point_by_id.get(connection.destination_id.as_str()),
      )
    {
      data_by_presentation
        .entry(presentation_point.model_id.as_str())
        .or_default()
        .push((
          connection.destination_position,
          PresentationDataBinding::new(data_point, connections, &point_orders),
        ));
    }
  }
  let data_by_presentation: HashMap<&str, Vec<PresentationDataBinding<'_>>> = data_by_presentation
    .into_iter()
    .map(|(presentation_id, mut data_points)| {
      data_points.sort_by_key(|(position, _)| *position);
      (
        presentation_id,
        data_points
          .into_iter()
          .map(|(_, data_point)| data_point)
          .collect(),
      )
    })
    .collect();
  // PowerPoint can regenerate a diagram from just its semantic graph.
  // If a presentation is present, preserve its associations and ordering.
  let rebuild_presentation = !points
    .iter()
    .any(|point| point.r#type == Some(dgm::PointValues::Presentation));
  let root_point = points
    .iter()
    .copied()
    .filter_map(|point| {
      if rebuild_presentation {
        Some(point)
      } else if point.r#type == Some(dgm::PointValues::Presentation) {
        associated_data_point(point, &point_by_id)
      } else {
        None
      }
    })
    .find(|point| point.r#type == Some(dgm::PointValues::Document))?;
  let mut for_each_by_name = HashMap::new();
  visit_layout_atoms(&layout.layout_node, &mut |_, atom| {
    if let LayoutAtom::ForEach(iter) = atom
      && let Some(name) = iter.name.as_deref()
    {
      for_each_by_name.insert(name, iter);
    }
  });
  let mut visitor = DiagramShapeCreationVisitor {
    rebuild_presentation,
    point_by_id: &point_by_id,
    point_orders: &point_orders,
    points_by_presentation_name: &points_by_presentation_name,
    data_by_presentation: &data_by_presentation,
    for_each_by_name: &for_each_by_name,
    connections,
    metrics: &metrics,
    styles,
    colors,
    fallback_fill,
    current_point: root_point,
    direction: dgm::DirectionValues::Normal,
    iteration_point: None,
    current_index: 0,
    current_step: 1,
    current_count: 1,
    tree: Some(DiagramShapeNode {
      internal_name: String::new(),
      text_body: DiagramTextBody::default(),
      fill: fallback_fill,
      fill_opacity: 1.0,
      has_palette_fill: false,
      palette_effect_color: None,
      x: 0.0,
      y: 0.0,
      width: bounds.width,
      height: bounds.height,
      hierarchy_children_placed: false,
      linear_children_placed: false,
      hierarchy_connector: None,
      position_offset_fraction: (0.0, 0.0),
      neighbor_offset_fraction: (0.0, 0.0),
      position_reference_size: (0.0, 0.0),
      move_with: None,
      custom_scale: (1.0, 1.0),
      algorithms: Vec::new(),
      child_order: dgm::ChildOrderValues::Bottom,
      has_geometry: false,
      hidden_geometry: false,
      is_connector: false,
      shape_rotation_deg: 0.0,
      shape_local_extents: false,
      connector_angle_deg: 0.0,
      connector_route: DiagramConnectorRoute::Straight,
      connector_dimension: dgm::ConnectorDimensionValues::OneDimension,
      connector_bend_at_end: true,
      connector_begin_arrow: false,
      connector_end_arrow: false,
      connector_begin_points: None,
      connector_end_points: None,
      connector_beginning_padding: 0.0,
      connector_end_padding: 0.0,
      connector_bending_distance: 0.0,
      connector_source_node: None,
      connector_destination_node: None,
      connector_route_shortest_distance: false,
      connector_start_override: None,
      connector_end_override: None,
      is_blip_placeholder: false,
      z_order_offset: 0,
      shape_properties: None,
      preset_geometry: None,
      style: None,
      line_fill: None,
      line_opacity: 1.0,
      text_fill: None,
      text_rotation_deg: 0.0,
      aspect_ratio: 0.0,
      data_node_type: None,
      font_size_pt: None,
      resolved_layout_fonts: None,
      minimum_font_size_pt: None,
      font_sync_group: None,
      text_order: usize::MAX,
      constraints: Vec::new(),
      direct_constraints: Vec::new(),
      size_constraints_applied: false,
      composite_anchor_scale: None,
      outer_linear_size: [None; 2],
      outer_user_values: Vec::new(),
      linear_geometry_scale: (1.0, 1.0),
      linear_connector_slot: false,
      linear_connector: None,
      radial_connector: None,
      circular_connector: None,
      rules: Vec::new(),
      children: Vec::new(),
    }),
    parent_path: Vec::new(),
    tree_root_mapped: false,
  };
  visitor.visit_layout_node(&layout.layout_node);
  visitor.tree
}

// Node, iterator and conditional children share the same layout vocabulary,
// expressed by four different generated choice enums.
enum LayoutAtom<'a> {
  ForEach(&'a dgm::ForEach),
  Algorithm(&'a dgm::Algorithm),
}

fn visit_layout_atoms<'a>(
  node: &'a dgm::LayoutNode,
  visit: &mut impl FnMut(&'a dgm::LayoutNode, LayoutAtom<'a>),
) {
  macro_rules! walk {
    ($owner:expr, $choices:expr, $kind:ident, $visit:expr) => {
      for choice in $choices {
        match choice {
          dgm::$kind::Algorithm(alg) => $visit($owner, LayoutAtom::Algorithm(alg)),
          dgm::$kind::ForEach(iter) => walk_iterator($owner, iter, $visit),
          dgm::$kind::LayoutNode(child) => visit_layout_atoms(child, $visit),
          dgm::$kind::Choose(choose) => walk_choose($owner, choose, $visit),
          _ => {}
        }
      }
    };
  }
  fn walk_iterator<'a>(
    owner: &'a dgm::LayoutNode,
    iter: &'a dgm::ForEach,
    visit: &mut impl FnMut(&'a dgm::LayoutNode, LayoutAtom<'a>),
  ) {
    visit(owner, LayoutAtom::ForEach(iter));
    walk!(owner, &iter.for_each_choice, ForEachChoice, visit);
  }
  fn walk_choose<'a>(
    owner: &'a dgm::LayoutNode,
    choose: &'a dgm::Choose,
    visit: &mut impl FnMut(&'a dgm::LayoutNode, LayoutAtom<'a>),
  ) {
    for branch in &choose.diagram_choose_if {
      walk!(
        owner,
        &branch.diagram_choose_if_choice,
        DiagramChooseIfChoice,
        visit
      );
    }
    if let Some(branch) = &choose.diagram_choose_else {
      walk!(
        owner,
        &branch.diagram_choose_else_choice,
        DiagramChooseElseChoice,
        visit
      );
    }
  }
  walk!(node, &node.layout_node_choice, LayoutNodeChoice, visit);
}

/// Selects zero-based entries using DrawingML's one-based iterator syntax.
///
/// ECMA-376 Part 1 §21.4.2.14 and `AG_IteratorAttributes` define `st=1`,
/// `cnt=0`, and `step=1` as the defaults. A zero count means that the
/// iterator is not count-limited. Negative starts and steps are used by
/// Office SmartArt layouts to walk a set from its last entry.
fn iterator_indices(available: usize, start: i32, count: usize, step: i32) -> Vec<usize> {
  if available == 0 || step == 0 {
    return Vec::new();
  }
  let available = available.min(i32::MAX as usize) as i32;
  let mut index = match start.cmp(&0) {
    std::cmp::Ordering::Greater => start - 1,
    std::cmp::Ordering::Equal => 0,
    std::cmp::Ordering::Less => available.saturating_add(start),
  };
  let limit = if count == 0 { usize::MAX } else { count };
  let mut indices = Vec::new();
  while index >= 0 && index < available && indices.len() < limit {
    indices.push(index as usize);
    let Some(next) = index.checked_add(step) else {
      break;
    };
    index = next;
  }
  indices
}

fn point_matches_element_type(point: &dgm::Point, point_type: dgm::ElementValues) -> bool {
  let kind = point.r#type.unwrap_or(dgm::PointValues::Node);
  diagram_element_type_matches(point_type_to_element_type(kind), point_type)
}

fn diagram_element_type_matches(
  actual: Option<dgm::ElementValues>,
  requested: dgm::ElementValues,
) -> bool {
  let actual = actual.unwrap_or(dgm::ElementValues::Node);
  match requested {
    dgm::ElementValues::All => true,
    dgm::ElementValues::Node => {
      matches!(
        actual,
        dgm::ElementValues::Node | dgm::ElementValues::Assistant
      )
    }
    dgm::ElementValues::Normal => actual == dgm::ElementValues::Node,
    dgm::ElementValues::NonNormal => actual == dgm::ElementValues::Assistant,
    dgm::ElementValues::NonAssistant => actual != dgm::ElementValues::Assistant,
    dgm::ElementValues::Document
    | dgm::ElementValues::Assistant
    | dgm::ElementValues::ParentTransition
    | dgm::ElementValues::Presentation
    | dgm::ElementValues::SiblingTransition => actual == requested,
  }
}

struct DiagramShapeCreationVisitor<'a> {
  rebuild_presentation: bool,
  point_by_id: &'a HashMap<&'a str, &'a dgm::Point>,
  point_orders: &'a HashMap<&'a str, usize>,
  points_by_presentation_name: &'a HashMap<&'a str, Vec<&'a dgm::Point>>,
  data_by_presentation: &'a HashMap<&'a str, Vec<PresentationDataBinding<'a>>>,
  for_each_by_name: &'a HashMap<&'a str, &'a dgm::ForEach>,
  connections: &'a dgm::ConnectionList,
  metrics: &'a LayoutNodeMetrics,
  styles: Option<&'a DiagramStyleSource<'a>>,
  colors: Option<&'a dyn DiagramPalette>,
  fallback_fill: RgbColor,
  current_point: &'a dgm::Point,
  direction: dgm::DirectionValues,
  iteration_point: Option<&'a dgm::Point>,
  current_index: usize,
  current_step: usize,
  current_count: usize,
  tree: Option<DiagramShapeNode>,
  parent_path: Vec<usize>,
  tree_root_mapped: bool,
}

impl<'a> DiagramShapeCreationVisitor<'a> {
  fn presentation_for_node(&self, node: &'a dgm::LayoutNode, name: &str) -> Option<&'a dgm::Point> {
    let points = self
      .points_by_presentation_name
      .get(name)
      .map(Vec::as_slice)
      .unwrap_or_default();
    self
      .iteration_point
      .and_then(|data_point| {
        points.iter().copied().find(|point| {
          self.has_connection(self.current_point, point)
            && presentation_association_id(point) == Some(data_point.model_id.as_str())
        })
      })
      .or_else(|| {
        self.iteration_point.is_none().then(|| {
          points
            .get(self.current_index)
            .copied()
            .filter(|point| self.has_connection(self.current_point, point))
        })?
      })
      .or_else(|| {
        let current_association = presentation_association_id(self.current_point)?;
        let mut connected = points.iter().copied().filter(|point| {
          self.has_connection(self.current_point, point)
            && presentation_association_id(point) == Some(current_association)
        });
        let point = connected.next()?;
        connected.next().is_none().then_some(point)
      })
      .or_else(|| self.rebind_parent_transition(node))
  }

  fn visit_layout_node(&mut self, node: &'a dgm::LayoutNode) {
    let Some(name) = node.name.as_deref() else {
      self.visit_layout_node_children(node);
      return;
    };
    let new_point = if self.rebuild_presentation {
      self.active_data_point()
    } else {
      self.presentation_for_node(node, name)
    };
    let Some(new_point) = new_point else {
      return;
    };
    let previous_point = self.current_point;
    let previous_direction = self.direction;
    let previous_path = self.parent_path.clone();
    self.current_point = new_point;
    if let Some(direction) = new_point
      .property_set
      .as_deref()
      .and_then(|p| p.presentation_layout_variables.as_deref())
      .and_then(|vars| vars.direction.as_ref())
      .and_then(|dir| dir.val)
    {
      self.direction = direction;
    }
    if let Some(path) = self.append_shape_for_layout_node(node, name, new_point) {
      self.parent_path = path;
    }
    self.visit_layout_node_children(node);
    self.parent_path = previous_path;
    self.current_point = previous_point;
    self.direction = previous_direction;
  }

  fn rebind_parent_transition(&self, node: &'a dgm::LayoutNode) -> Option<&'a dgm::Point> {
    let transition = self
      .iteration_point
      .filter(|point| point.r#type == Some(dgm::PointValues::ParentTransition))?;
    if self.active_shape_atom(node)?.r#type.as_deref() != Some("conn") {
      return None;
    }
    // A changed hierarchy branch can select a new connector template while
    // its stored presentation still carries the former template's name.
    let mut presentations = self
      .connections
      .connection
      .iter()
      .filter(|connection| {
        connection.r#type == Some(dgm::ConnectionValues::PresentationParentOf)
          && connection.source_id == self.current_point.model_id
      })
      .filter_map(|connection| {
        self
          .point_by_id
          .get(connection.destination_id.as_str())
          .copied()
      })
      .filter(|point| {
        point.r#type == Some(dgm::PointValues::Presentation)
          && presentation_association_id(point) == Some(transition.model_id.as_str())
      });
    let point = presentations.next()?;
    presentations.next().is_none().then_some(point)
  }

  fn visit_layout_node_children(&mut self, node: &'a dgm::LayoutNode) {
    for choice in &node.layout_node_choice {
      match choice {
        dgm::LayoutNodeChoice::ForEach(for_each) => self.visit_for_each(for_each),
        dgm::LayoutNodeChoice::LayoutNode(child) => self.visit_layout_node(child),
        dgm::LayoutNodeChoice::Choose(choose) => self.visit_choose(choose),
        _ => {}
      }
    }
  }

  fn visit_for_each(&mut self, for_each: &'a dgm::ForEach) {
    if let Some(reference) = for_each.reference.as_deref() {
      if let Some(reference_atom) = self.for_each_by_name.get(reference) {
        self.visit_for_each(reference_atom);
      }
      return;
    }
    // ECMA-376 21.4.2.14 / L.4.15.2.1: forEach selects data points;
    // presName and presAssocID together identify their presentation. Different
    // choose branches can have different names, so a position in the data
    // sequence is not an index in each per-name presentation vector.
    // Use the complete associated presentation graph when it is available.
    // Older/sample models without that graph retain the template traversal.
    if let Some(points) = self.for_each_data_points(for_each) {
      let old_point = self.iteration_point;
      let old_index = self.current_index;
      let old_step = self.current_step;
      let old_count = self.current_count;
      self.current_step = 1;
      self.current_count = points.len();
      for (index, point) in points.into_iter().enumerate() {
        self.current_index = index;
        self.iteration_point = Some(point);
        for choice in &for_each.for_each_choice {
          self.visit_for_each_choice(choice);
        }
      }
      self.iteration_point = old_point;
      self.current_index = old_index;
      self.current_step = old_step;
      self.current_count = old_count;
      return;
    }
    // Only template traversal has to approximate the last transition from
    // the loop position. A bound axis can still follow the last point
    // selected by a stride or count to a sibling outside that selection.
    let hide_last_transition = for_each
      .hide_last_trans
      .as_ref()
      .and_then(|values| values.first())
      .copied()
      .map(bool::from)
      .unwrap_or(true);
    if hide_last_transition
      && for_each
        .axis
        .as_deref()
        .and_then(|axes| axes.first())
        .is_some_and(|axis| *axis == dgm::AxisValues::FollowSibling)
      && self.current_index.saturating_add(self.current_step) >= self.current_count
    {
      return;
    }
    let point_type = for_each
      .point_type
      .as_ref()
      .and_then(|types| types.first())
      .copied()
      .unwrap_or_default();
    let requested_count = for_each
      .count
      .as_ref()
      .and_then(|counts| counts.first())
      .map(|count| *count as usize)
      .unwrap_or_default();
    let step = for_each
      .step
      .as_ref()
      .and_then(|steps| steps.first())
      .copied()
      .unwrap_or(1);
    let start = for_each
      .start
      .as_ref()
      .and_then(|starts| starts.first())
      .copied()
      .unwrap_or(1);
    let assistant_indices = (point_type == dgm::ElementValues::Assistant)
      .then(|| self.connected_assistant_template_indices());
    let mut children = 1usize;
    if matches!(
      point_type,
      dgm::ElementValues::Node | dgm::ElementValues::NonAssistant
    ) {
      children = self.shallow_presentation_name_count(&for_each.for_each_choice);
    }
    // LibreOffice's `LayoutAtomVisitorBase::visit(ForEachAtom&)` applies
    // `st` while selecting data through `presOf`, but intentionally starts
    // shape-template traversal at index zero. Some built-in layouts (notably
    // `hList3`) use `st="2"` with a single presentation point named
    // `pillarX`; applying that start to the presentation-name vector drops
    // the second data-bound shape entirely.
    let template_count = if requested_count == 0 {
      children
    } else {
      children.min(requested_count)
    };
    let iteration_count = assistant_indices
      .as_ref()
      .and_then(|indices| indices.last().copied())
      .map(|index| index.saturating_add(1))
      .unwrap_or(template_count);
    let indices = if let Some(assistant_indices) = assistant_indices {
      iterator_indices(assistant_indices.len(), start, requested_count, step)
        .into_iter()
        .filter_map(|index| assistant_indices.get(index).copied())
        .collect()
    } else {
      iterator_indices(template_count, 1, 0, step)
    };
    let old_index = self.current_index;
    let old_step = self.current_step;
    let old_count = self.current_count;
    let old_point = self.iteration_point.take();
    self.current_step = step.unsigned_abs() as usize;
    self.current_count = iteration_count;
    for index in indices {
      self.current_index = index;
      for choice in &for_each.for_each_choice {
        self.visit_for_each_choice(choice);
      }
    }
    self.current_index = old_index;
    self.current_step = old_step;
    self.current_count = old_count;
    self.iteration_point = old_point;
  }

  fn for_each_data_points(&self, for_each: &dgm::ForEach) -> Option<Vec<&'a dgm::Point>> {
    let axes = for_each.axis.as_deref().filter(|axes| !axes.is_empty())?;
    let points = self.select_axis_points(
      axes,
      for_each.point_type.as_deref(),
      for_each.hide_last_trans.as_deref(),
      for_each.start.as_deref(),
      for_each.count.as_deref(),
      for_each.step.as_deref(),
    )?;
    if self.rebuild_presentation {
      return Some(points);
    }
    // Resolve this parent's associations once. Re-scanning every connection
    // for every presentation and semantic point makes repeated layouts cubic.
    let associations: HashSet<_> = self
      .connections
      .connection
      .iter()
      .filter(|connection| connection.source_id == self.current_point.model_id)
      .filter_map(|connection| self.point_by_id.get(connection.destination_id.as_str()))
      .filter(|point| presentation_name(point).is_some())
      .filter_map(|point| presentation_association_id(point))
      .collect();
    // Some producers retain presentation shapes whose semantic point was
    // removed. Their visible cached model must not be shortened to the
    // surviving data sequence. Likewise, a transition can have a presentation
    // association without the semantic sibling-transition connection.
    if associations
      .iter()
      .any(|id| !self.point_by_id.contains_key(id))
    {
      return None;
    }
    // A bound iterator already has its data context. An empty axis selection
    // (for example, no preceding sibling) should emit no presentation node.
    if self.iteration_point.is_some() && (points.is_empty() || axes == [dgm::AxisValues::_Self]) {
      return Some(points);
    }
    if points.is_empty() {
      return None;
    }
    // An outer loop containing only nested iterators can visit points for
    // which none of those iterators creates a presentation (e.g. sibTrans).
    let nested_iterators = for_each
      .for_each_choice
      .iter()
      .all(|choice| matches!(choice, dgm::ForEachChoice::ForEach(_)));
    (nested_iterators
      || points
        .iter()
        .all(|point| associations.contains(point.model_id.as_str())))
    .then_some(points)
  }

  fn connected_assistant_template_indices(&self) -> Vec<usize> {
    let mut indices = Vec::new();
    for points in self.points_by_presentation_name.values() {
      for (index, point) in points.iter().copied().enumerate() {
        if self.has_connection(self.current_point, point)
          && associated_data_point(point, self.point_by_id)
            .is_some_and(|data_point| data_point.r#type == Some(dgm::PointValues::Assistant))
        {
          indices.push(index);
        }
      }
    }
    indices.sort_unstable();
    indices.dedup();
    indices
  }

  fn visit_for_each_choice(&mut self, choice: &'a dgm::ForEachChoice) {
    match choice {
      dgm::ForEachChoice::ForEach(for_each) => self.visit_for_each(for_each),
      dgm::ForEachChoice::LayoutNode(node) => self.visit_layout_node(node),
      dgm::ForEachChoice::Choose(choose) => self.visit_choose(choose),
      _ => {}
    }
  }

  fn visit_choose(&mut self, choose: &'a dgm::Choose) {
    for branch in &choose.diagram_choose_if {
      if self.choose_if_decision(branch) {
        for choice in &branch.diagram_choose_if_choice {
          self.visit_choose_if_choice(choice);
        }
        return;
      }
    }
    if let Some(branch) = choose.diagram_choose_else.as_ref() {
      for choice in &branch.diagram_choose_else_choice {
        self.visit_choose_else_choice(choice);
      }
    }
  }

  fn choose_if_decision(&self, branch: &dgm::DiagramChooseIf) -> bool {
    match branch.function {
      dgm::FunctionValues::Variable => match branch.argument.as_deref() {
        Some("dir") => self.compare_condition(
          branch.operator,
          direction_condition_value(self.direction),
          parse_direction_condition_value(branch.val.as_str()),
        ),
        Some("hierBranch") => {
          let hierarchy_branch = self.presentation_hierarchy_branch(self.current_point);
          self.compare_condition(
            branch.operator,
            hierarchy_branch_condition_value(hierarchy_branch),
            parse_hierarchy_branch_condition_value(branch.val.as_str()),
          )
        }
        Some("orgChart") => self.compare_condition(
          branch.operator,
          i32::from(
            self
              .presentation_layout_variables(self.current_point)
              .and_then(|variables| variables.organization_chart.as_ref())
              .and_then(|value| value.val.as_ref())
              .is_some_and(|value| value.as_bool()),
          ),
          parse_boolean_condition_value(branch.val.as_str()),
        ),
        Some("chMax") => self.compare_condition(
          branch.operator,
          self
            .presentation_layout_variables(self.current_point)
            .and_then(|variables| variables.max_number_of_children.as_ref())
            .and_then(|value| value.val)
            .unwrap_or(-1),
          branch.val.parse::<i32>().unwrap_or(-1),
        ),
        Some("chPref") => self.compare_condition(
          branch.operator,
          self
            .presentation_layout_variables(self.current_point)
            .and_then(|variables| variables.preferred_number_of_children.as_ref())
            .and_then(|value| value.val)
            .unwrap_or(-1),
          branch.val.parse::<i32>().unwrap_or(-1),
        ),
        Some("bulletEnabled") => self.compare_condition(
          branch.operator,
          i32::from(
            self
              .presentation_layout_variables(self.current_point)
              .and_then(|variables| variables.bullet_enabled.as_ref())
              .and_then(|value| value.val.as_ref())
              .is_some_and(|value| value.as_bool()),
          ),
          parse_boolean_condition_value(branch.val.as_str()),
        ),
        Some("animOne") => self.compare_condition(
          branch.operator,
          animate_one_condition_value(
            self
              .presentation_layout_variables(self.current_point)
              .and_then(|variables| variables.animate_one_by_one.as_ref())
              .and_then(|value| value.val)
              .unwrap_or_default(),
          ),
          parse_animate_one_condition_value(branch.val.as_str()),
        ),
        Some("animLvl") => self.compare_condition(
          branch.operator,
          animation_level_condition_value(
            self
              .presentation_layout_variables(self.current_point)
              .and_then(|variables| variables.animation_level.as_ref())
              .and_then(|value| value.val)
              .unwrap_or_default(),
          ),
          parse_animation_level_condition_value(branch.val.as_str()),
        ),
        Some("resizeHandles") => self.compare_condition(
          branch.operator,
          resize_handles_condition_value(
            self
              .presentation_layout_variables(self.current_point)
              .and_then(|variables| variables.resize_handles.as_ref())
              .and_then(|value| value.val)
              .unwrap_or_default(),
          ),
          parse_resize_handles_condition_value(branch.val.as_str()),
        ),
        _ => false,
      },
      dgm::FunctionValues::Count => self.compare_condition(
        branch.operator,
        self.node_count_for_condition(branch),
        branch.val.parse::<i32>().unwrap_or_default(),
      ),
      dgm::FunctionValues::MaxDepth => self.compare_condition(
        branch.operator,
        self.max_depth_for_condition(branch),
        branch.val.parse::<i32>().unwrap_or_default(),
      ),
      dgm::FunctionValues::Depth => self.compare_condition(
        branch.operator,
        self.depth_for_condition(self.current_point),
        branch.val.parse::<i32>().unwrap_or_default(),
      ),
      dgm::FunctionValues::Position
      | dgm::FunctionValues::ReversePosition
      | dgm::FunctionValues::PositionEven
      | dgm::FunctionValues::PositionOdd => {
        let (index, count) = self.condition_position(branch);
        let position = index.saturating_add(1);
        let value = match branch.function {
          dgm::FunctionValues::ReversePosition => count.saturating_sub(index) as i32,
          dgm::FunctionValues::PositionEven => i32::from(position.is_multiple_of(2)),
          dgm::FunctionValues::PositionOdd => i32::from(!position.is_multiple_of(2)),
          _ => position as i32,
        };
        self.compare_condition(
          branch.operator,
          value,
          branch.val.parse::<i32>().unwrap_or_default(),
        )
      }
    }
  }

  fn condition_position(&self, branch: &dgm::DiagramChooseIf) -> (usize, usize) {
    // A condition on the bound point reads the semantic sibling order even
    // when the enclosing forEach visits that order in reverse.
    if branch.axis.as_deref() == Some(&[dgm::AxisValues::_Self])
      && let Some(point) = self.iteration_point
      && let Some(parent) = self.parent_connection_for_point(point)
    {
      let index = parent.source_position as usize;
      let mut count = self
        .connections
        .connection
        .iter()
        .filter(|connection| {
          connection
            .r#type
            .is_none_or(|kind| kind == dgm::ConnectionValues::ParentOf)
            && connection.source_id == parent.source_id
        })
        .count();
      if count > 1 && point.r#type == Some(dgm::PointValues::SiblingTransition) {
        count -= 1;
      }
      if index < count {
        return (index, count);
      }
    }
    (self.current_index, self.current_count)
  }

  fn compare_condition(
    &self,
    operator: dgm::FunctionOperatorValues,
    left: i32,
    right: i32,
  ) -> bool {
    match operator {
      dgm::FunctionOperatorValues::Equal => left == right,
      dgm::FunctionOperatorValues::NotEqualTo => left != right,
      dgm::FunctionOperatorValues::GreaterThan => left > right,
      dgm::FunctionOperatorValues::LessThan => left < right,
      dgm::FunctionOperatorValues::GreaterThanOrEqualTo => left >= right,
      dgm::FunctionOperatorValues::LessThanOrEqualTo => left <= right,
    }
  }

  fn node_count_for_condition(&self, branch: &dgm::DiagramChooseIf) -> i32 {
    self.condition_axis_points(branch).len() as i32
  }

  fn condition_axis_points(&self, branch: &dgm::DiagramChooseIf) -> Vec<&'a dgm::Point> {
    self
      .select_axis_points(
        branch.axis.as_deref().unwrap_or_default(),
        branch.point_type.as_deref(),
        branch.hide_last_trans.as_deref(),
        branch.start.as_deref(),
        branch.count.as_deref(),
        branch.step.as_deref(),
      )
      .unwrap_or_default()
  }

  // forEach, if and presOf use the same ordered list of axis steps.
  fn select_axis_points(
    &self,
    axes: &[dgm::AxisValues],
    types: Option<&[dgm::ElementValues]>,
    hide_last: Option<&[ooxmlsdk::simple_type::BooleanValue]>,
    starts: Option<&[i32]>,
    counts: Option<&[u32]>,
    steps: Option<&[i32]>,
  ) -> Option<Vec<&'a dgm::Point>> {
    if axes.is_empty() {
      return Some(Vec::new());
    }
    let mut points = vec![self.active_data_point()?];
    for (level, axis) in axes.iter().copied().enumerate() {
      let point_type = types
        .and_then(|v| v.get(level))
        .copied()
        .unwrap_or_default();
      let hide_last = hide_last
        .and_then(|v| v.get(level))
        .copied()
        .is_none_or(bool::from);
      points = self.points_on_axis(&points, axis, point_type, hide_last);
      let start = starts.and_then(|v| v.get(level)).copied().unwrap_or(1);
      let count = counts
        .and_then(|v| v.get(level))
        .copied()
        .unwrap_or_default() as usize;
      let step = steps.and_then(|v| v.get(level)).copied().unwrap_or(1);
      points = iterator_indices(points.len(), start, count, step)
        .into_iter()
        .filter_map(|index| points.get(index).copied())
        .collect();
    }
    Some(points)
  }

  fn points_on_axis(
    &self,
    points: &[&'a dgm::Point],
    axis: dgm::AxisValues,
    point_type: dgm::ElementValues,
    hide_last: bool,
  ) -> Vec<&'a dgm::Point> {
    let mut selected = Vec::new();
    for point in points {
      match axis {
        dgm::AxisValues::_Self => self.push_matching_point(&mut selected, point, point_type),
        dgm::AxisValues::Child => {
          self.push_children_on_axis(&mut selected, point, point_type, false);
        }
        dgm::AxisValues::Descendant => {
          self.push_descendants_on_axis(&mut selected, point, point_type, &mut HashSet::new());
        }
        dgm::AxisValues::DescendantOrSelf => {
          self.push_matching_point(&mut selected, point, point_type);
          self.push_descendants_on_axis(&mut selected, point, point_type, &mut HashSet::new());
        }
        dgm::AxisValues::Parent => {
          if let Some(parent) = self.parent_data_point(point) {
            self.push_matching_point(&mut selected, parent, point_type);
          }
        }
        dgm::AxisValues::Ancestor => {
          self.push_ancestors_on_axis(&mut selected, point, point_type, false);
        }
        dgm::AxisValues::AncestorOrSelf => {
          self.push_matching_point(&mut selected, point, point_type);
          self.push_ancestors_on_axis(&mut selected, point, point_type, false);
        }
        dgm::AxisValues::FollowSibling => {
          self.push_siblings_on_axis(&mut selected, point, point_type, true, false, hide_last);
        }
        dgm::AxisValues::PrecedingSibling => {
          self.push_siblings_on_axis(&mut selected, point, point_type, false, false, hide_last);
        }
        dgm::AxisValues::Follow => {
          self.push_siblings_on_axis(&mut selected, point, point_type, true, true, hide_last);
        }
        dgm::AxisValues::Preceding => {
          self.push_siblings_on_axis(&mut selected, point, point_type, false, true, hide_last);
        }
        dgm::AxisValues::Root => {
          let mut root = *point;
          let mut visited = HashSet::new();
          while visited.insert(root.model_id.to_string()) {
            let Some(parent) = self.parent_data_point(root) else {
              break;
            };
            root = parent;
          }
          self.push_matching_point(&mut selected, root, point_type);
        }
        dgm::AxisValues::None => {}
      }
    }
    selected
  }

  fn push_children_on_axis(
    &self,
    selected: &mut Vec<&'a dgm::Point>,
    point: &dgm::Point,
    point_type: dgm::ElementValues,
    include_descendants: bool,
  ) {
    let mut child_connections: Vec<&dgm::Connection> = self
      .connections
      .connection
      .iter()
      .filter(|connection| {
        connection
          .r#type
          .is_none_or(|kind| kind == dgm::ConnectionValues::ParentOf)
          && connection.source_id == point.model_id
      })
      .collect();
    child_connections.sort_by_key(|connection| connection.source_position);
    for connection in child_connections {
      if matches!(
        point_type,
        dgm::ElementValues::All | dgm::ElementValues::ParentTransition
      ) && let Some(transition) = connection
        .parent_transition_id
        .as_deref()
        .and_then(|id| self.point_by_id.get(id))
        .copied()
      {
        self.push_unique_point(selected, transition);
      }
      if let Some(child) = self
        .point_by_id
        .get(connection.destination_id.as_str())
        .copied()
      {
        self.push_matching_point(selected, child, point_type);
        if include_descendants {
          self.push_descendants_on_axis(selected, child, point_type, &mut HashSet::new());
        }
      }
      if matches!(
        point_type,
        dgm::ElementValues::All | dgm::ElementValues::SiblingTransition
      ) && let Some(transition) = connection
        .sibling_transition_id
        .as_deref()
        .and_then(|id| self.point_by_id.get(id))
        .copied()
      {
        self.push_unique_point(selected, transition);
      }
    }
  }

  fn push_descendants_on_axis(
    &self,
    selected: &mut Vec<&'a dgm::Point>,
    point: &dgm::Point,
    point_type: dgm::ElementValues,
    visited: &mut HashSet<String>,
  ) {
    if !visited.insert(point.model_id.to_string()) {
      return;
    }
    let mut child_connections: Vec<&dgm::Connection> = self
      .connections
      .connection
      .iter()
      .filter(|connection| {
        connection
          .r#type
          .is_none_or(|kind| kind == dgm::ConnectionValues::ParentOf)
          && connection.source_id == point.model_id
      })
      .collect();
    child_connections.sort_by_key(|connection| connection.source_position);
    for connection in child_connections {
      if matches!(
        point_type,
        dgm::ElementValues::All | dgm::ElementValues::ParentTransition
      ) && let Some(transition) = connection
        .parent_transition_id
        .as_deref()
        .and_then(|id| self.point_by_id.get(id))
        .copied()
      {
        self.push_unique_point(selected, transition);
      }
      if let Some(child) = self
        .point_by_id
        .get(connection.destination_id.as_str())
        .copied()
      {
        self.push_matching_point(selected, child, point_type);
        self.push_descendants_on_axis(selected, child, point_type, visited);
      }
      if matches!(
        point_type,
        dgm::ElementValues::All | dgm::ElementValues::SiblingTransition
      ) && let Some(transition) = connection
        .sibling_transition_id
        .as_deref()
        .and_then(|id| self.point_by_id.get(id))
        .copied()
      {
        self.push_unique_point(selected, transition);
      }
    }
    visited.remove(point.model_id.as_str());
  }

  fn push_ancestors_on_axis(
    &self,
    selected: &mut Vec<&'a dgm::Point>,
    point: &'a dgm::Point,
    point_type: dgm::ElementValues,
    include_self: bool,
  ) {
    let mut current = point;
    let mut visited = HashSet::new();
    if include_self {
      self.push_matching_point(selected, current, point_type);
    }
    while visited.insert(current.model_id.to_string()) {
      let Some(parent) = self.parent_data_point(current) else {
        break;
      };
      self.push_matching_point(selected, parent, point_type);
      current = parent;
    }
  }

  fn push_siblings_on_axis(
    &self,
    selected: &mut Vec<&'a dgm::Point>,
    point: &dgm::Point,
    point_type: dgm::ElementValues,
    following: bool,
    include_descendants: bool,
    hide_last: bool,
  ) {
    let Some(parent) = self.parent_data_point(point) else {
      return;
    };
    let mut siblings = Vec::new();
    self.push_children_on_axis(&mut siblings, parent, dgm::ElementValues::All, false);
    let Some(index) = siblings
      .iter()
      .position(|sibling| sibling.model_id == point.model_id)
    else {
      return;
    };
    // A sibling transition follows its data node. The terminal transition has
    // no following node and hideLastTrans excludes it before applying cnt/st.
    let end = siblings.len()
      - usize::from(
        hide_last
          && siblings
            .last()
            .is_some_and(|p| p.r#type == Some(dgm::PointValues::SiblingTransition)),
      );
    let mut select = |sibling| {
      self.push_matching_point(selected, sibling, point_type);
      if include_descendants {
        self.push_descendants_on_axis(selected, sibling, point_type, &mut HashSet::new());
      }
    };
    if following {
      for sibling in siblings.iter().take(end).skip(index + 1) {
        select(sibling);
      }
    } else {
      for sibling in &siblings[..index] {
        select(sibling);
      }
    }
  }

  fn parent_connection_for_point(&self, point: &dgm::Point) -> Option<&'a dgm::Connection> {
    if matches!(
      point.r#type,
      Some(dgm::PointValues::ParentTransition | dgm::PointValues::SiblingTransition)
    ) {
      let connection_id = point.connection_id.as_deref()?;
      return self
        .connections
        .connection
        .iter()
        .find(|connection| connection.model_id == connection_id);
    }
    self.connections.connection.iter().find(|connection| {
      connection
        .r#type
        .is_none_or(|kind| kind == dgm::ConnectionValues::ParentOf)
        && connection.destination_id == point.model_id
    })
  }

  fn parent_data_point(&self, point: &dgm::Point) -> Option<&'a dgm::Point> {
    let connection = self.parent_connection_for_point(point)?;
    self.point_by_id.get(connection.source_id.as_str()).copied()
  }

  fn push_matching_point(
    &self,
    selected: &mut Vec<&'a dgm::Point>,
    point: &'a dgm::Point,
    point_type: dgm::ElementValues,
  ) {
    if point_matches_element_type(point, point_type) {
      self.push_unique_point(selected, point);
    }
  }

  fn push_unique_point(&self, selected: &mut Vec<&'a dgm::Point>, point: &'a dgm::Point) {
    if !selected
      .iter()
      .any(|existing| existing.model_id == point.model_id)
    {
      selected.push(point);
    }
  }

  fn depth_for_condition(&self, point: &dgm::Point) -> i32 {
    let Some(node_id) = self.condition_data_node_id(point) else {
      return 0;
    };
    self.depth_from_node(node_id, &mut HashSet::new())
  }

  fn depth_from_node(&self, node_id: &str, visited: &mut HashSet<String>) -> i32 {
    if !visited.insert(node_id.to_string()) {
      return 0;
    }
    let depth = self
      .connections
      .connection
      .iter()
      .find(|connection| {
        connection
          .r#type
          .is_none_or(|kind| kind == dgm::ConnectionValues::ParentOf)
          && connection.destination_id == node_id
      })
      .map(|connection| self.depth_from_node(connection.source_id.as_str(), visited) + 1)
      .unwrap_or_default();
    visited.remove(node_id);
    depth
  }

  fn max_depth_for_condition(&self, branch: &dgm::DiagramChooseIf) -> i32 {
    let Some(mut node_id) = self.condition_data_node_id(self.current_point) else {
      return 0;
    };
    if let Some(first_axis) = branch.axis.as_ref().and_then(|axes| axes.first()) {
      match first_axis {
        dgm::AxisValues::Parent => {
          if let Some(parent_id) =
            self.navigate_connection(dgm::ConnectionValues::ParentOf, node_id, false)
          {
            node_id = parent_id;
          }
        }
        dgm::AxisValues::Root => {
          while let Some(parent_id) =
            self.navigate_connection(dgm::ConnectionValues::ParentOf, node_id, false)
          {
            node_id = parent_id;
          }
        }
        _ => {}
      }
    }
    self.max_depth_from_node(node_id, &mut HashSet::new())
  }

  fn condition_data_node_id(&self, point: &dgm::Point) -> Option<&'a str> {
    let data_point = self.condition_data_point(point)?;
    if matches!(
      data_point.r#type,
      Some(dgm::PointValues::ParentTransition | dgm::PointValues::SiblingTransition)
    ) && let Some(connection_id) = data_point.connection_id.as_deref()
      && let Some(connection) = self
        .connections
        .connection
        .iter()
        .find(|connection| connection.model_id == connection_id)
    {
      return Some(connection.destination_id.as_str());
    }
    Some(data_point.model_id.as_str())
  }

  fn condition_data_point(&self, point: &dgm::Point) -> Option<&'a dgm::Point> {
    let point_id = presentation_association_id(point).unwrap_or(point.model_id.as_str());
    self.point_by_id.get(point_id).copied()
  }

  fn active_data_point(&self) -> Option<&'a dgm::Point> {
    // A choose directly inside forEach runs before a layout node binds
    // the selected point to a presentation node.
    self
      .iteration_point
      .or_else(|| self.condition_data_point(self.current_point))
  }

  fn max_depth_from_node(&self, node_id: &str, visited: &mut HashSet<String>) -> i32 {
    if !visited.insert(node_id.to_string()) {
      return 0;
    }
    let max_depth = self
      .connections
      .connection
      .iter()
      .filter(|connection| {
        connection
          .r#type
          .is_none_or(|kind| kind == dgm::ConnectionValues::ParentOf)
          && connection.source_id == node_id
      })
      .map(|connection| self.max_depth_from_node(connection.destination_id.as_str(), visited) + 1)
      .max()
      .unwrap_or_default();
    visited.remove(node_id);
    max_depth
  }

  fn presentation_layout_variables(
    &self,
    point: &'a dgm::Point,
  ) -> Option<&'a dgm::PresentationLayoutVariables> {
    let direct = point
      .property_set
      .as_deref()
      .and_then(|properties| properties.presentation_layout_variables.as_deref());
    if direct.is_some() {
      return direct;
    }
    self
      .navigate_connection(
        dgm::ConnectionValues::PresentationParentOf,
        point.model_id.as_str(),
        false,
      )
      .and_then(|parent_id| self.point_by_id.get(parent_id).copied())
      .and_then(|parent| parent.property_set.as_deref())
      .and_then(|properties| properties.presentation_layout_variables.as_deref())
  }

  fn presentation_hierarchy_branch(&self, point: &dgm::Point) -> dgm::HierarchyBranchStyleValues {
    if let Some(hierarchy_branch) = point
      .property_set
      .as_deref()
      .and_then(|properties| properties.presentation_layout_variables.as_deref())
      .and_then(|variables| variables.hierarchy_branch.as_ref())
      .and_then(|hierarchy_branch| hierarchy_branch.val)
    {
      return hierarchy_branch;
    }
    if let Some(parent_id) = self.navigate_connection(
      dgm::ConnectionValues::PresentationParentOf,
      point.model_id.as_str(),
      false,
    ) && let Some(parent) = self.point_by_id.get(parent_id).copied()
      && let Some(hierarchy_branch) = parent
        .property_set
        .as_deref()
        .and_then(|properties| properties.presentation_layout_variables.as_deref())
        .and_then(|variables| variables.hierarchy_branch.as_ref())
        .and_then(|hierarchy_branch| hierarchy_branch.val)
    {
      return hierarchy_branch;
    }
    dgm::HierarchyBranchStyleValues::Standard
  }

  fn navigate_connection(
    &self,
    kind: dgm::ConnectionValues,
    from: &str,
    source_to_destination: bool,
  ) -> Option<&'a str> {
    self.connections.connection.iter().find_map(|connection| {
      let matches_type = if kind == dgm::ConnectionValues::ParentOf {
        connection
          .r#type
          .is_none_or(|connection_kind| connection_kind == kind)
      } else {
        connection.r#type == Some(kind)
      };
      if !matches_type {
        return None;
      }
      if source_to_destination {
        (connection.source_id == from).then_some(connection.destination_id.as_str())
      } else {
        (connection.destination_id == from).then_some(connection.source_id.as_str())
      }
    })
  }

  fn visit_choose_if_choice(&mut self, choice: &'a dgm::DiagramChooseIfChoice) {
    match choice {
      dgm::DiagramChooseIfChoice::ForEach(for_each) => self.visit_for_each(for_each),
      dgm::DiagramChooseIfChoice::LayoutNode(node) => self.visit_layout_node(node),
      dgm::DiagramChooseIfChoice::Choose(choose) => self.visit_choose(choose),
      _ => {}
    }
  }

  fn visit_choose_else_choice(&mut self, choice: &'a dgm::DiagramChooseElseChoice) {
    match choice {
      dgm::DiagramChooseElseChoice::ForEach(for_each) => self.visit_for_each(for_each),
      dgm::DiagramChooseElseChoice::LayoutNode(node) => self.visit_layout_node(node),
      dgm::DiagramChooseElseChoice::Choose(choose) => self.visit_choose(choose),
      _ => {}
    }
  }

  fn shallow_presentation_name_count(&self, choices: &'a [dgm::ForEachChoice]) -> usize {
    let mut count = 1usize;
    for choice in choices {
      match choice {
        dgm::ForEachChoice::ForEach(for_each) => {
          count = count.max(self.shallow_presentation_name_count(&for_each.for_each_choice));
        }
        dgm::ForEachChoice::LayoutNode(node) => {
          if let Some(name) = node.name.as_deref()
            && let Some(points) = self.points_by_presentation_name.get(name)
          {
            count = count.max(points.len());
          }
        }
        dgm::ForEachChoice::Choose(choose) => {
          count = count.max(self.shallow_choose_count(choose));
        }
        _ => {}
      }
    }
    count
  }

  fn shallow_choose_count(&self, choose: &'a dgm::Choose) -> usize {
    let mut count = 1usize;
    for branch in &choose.diagram_choose_if {
      if self.choose_if_decision(branch) {
        for choice in &branch.diagram_choose_if_choice {
          count = count.max(self.shallow_choose_if_choice_count(choice));
        }
        return count;
      }
    }
    if let Some(branch) = choose.diagram_choose_else.as_ref() {
      for choice in &branch.diagram_choose_else_choice {
        count = count.max(self.shallow_choose_else_choice_count(choice));
      }
    }
    count
  }

  fn shallow_choose_if_choice_count(&self, choice: &'a dgm::DiagramChooseIfChoice) -> usize {
    match choice {
      dgm::DiagramChooseIfChoice::ForEach(for_each) => {
        self.shallow_presentation_name_count(&for_each.for_each_choice)
      }
      dgm::DiagramChooseIfChoice::LayoutNode(node) => node
        .name
        .as_deref()
        .and_then(|name| self.points_by_presentation_name.get(name))
        .map(Vec::len)
        .unwrap_or(1),
      dgm::DiagramChooseIfChoice::Choose(choose) => self.shallow_choose_count(choose),
      _ => 1,
    }
  }

  fn shallow_choose_else_choice_count(&self, choice: &'a dgm::DiagramChooseElseChoice) -> usize {
    match choice {
      dgm::DiagramChooseElseChoice::ForEach(for_each) => {
        self.shallow_presentation_name_count(&for_each.for_each_choice)
      }
      dgm::DiagramChooseElseChoice::LayoutNode(node) => node
        .name
        .as_deref()
        .and_then(|name| self.points_by_presentation_name.get(name))
        .map(Vec::len)
        .unwrap_or(1),
      dgm::DiagramChooseElseChoice::Choose(choose) => self.shallow_choose_count(choose),
      _ => 1,
    }
  }

  fn layout_bindings(&self, node: &dgm::LayoutNode) -> Vec<PresentationDataBinding<'a>> {
    let mut bindings = Vec::new();
    for choice in &node.layout_node_choice {
      let dgm::LayoutNodeChoice::PresentationOf(binding) = choice else {
        continue;
      };
      let Some(axes) = binding.axis.as_deref() else {
        continue;
      };
      if let Some(points) = self.select_axis_points(
        axes,
        binding.point_type.as_deref(),
        binding.hide_last_trans.as_deref(),
        binding.start.as_deref(),
        binding.count.as_deref(),
        binding.step.as_deref(),
      ) {
        bindings.extend(
          points
            .into_iter()
            .map(|point| PresentationDataBinding::new(point, self.connections, self.point_orders)),
        );
      }
    }
    bindings
  }

  fn append_shape_for_layout_node(
    &mut self,
    layout_node: &'a dgm::LayoutNode,
    name: &str,
    presentation_point: &'a dgm::Point,
  ) -> Option<Vec<usize>> {
    let shape_atom = self.active_shape_atom(layout_node);
    let active_algorithms = self.active_algorithms(layout_node);
    let cached = (!self.rebuild_presentation).then_some(presentation_point);
    let rebuilt = self
      .rebuild_presentation
      .then(|| self.layout_bindings(layout_node));
    let data_points = rebuilt.as_ref().or_else(|| {
      self
        .data_by_presentation
        .get(presentation_point.model_id.as_str())
    });
    let mut text_body = DiagramTextBody::default();
    // Presentation-only shapes (for example a process marker or background)
    // own their authored fill, outline and effects just as they own blipFill.
    // A presAssocID alone does not bind the semantic point's shape formatting;
    // the explicit data bindings below retain that separate ownership.
    let mut shape_properties = cached
      .and_then(|point| point.shape_properties.as_ref())
      .filter(|properties| properties.as_ref() != &dgm::ShapeProperties::default())
      .cloned();
    // Word refreshes presStyleLbl from the active layout when regenerating a
    // presentation point. The stored label can belong to an earlier layout.
    let style_label = layout_node.style_label.as_deref().or_else(|| {
      presentation_point
        .property_set
        .as_deref()
        .and_then(|property_set| property_set.presentation_style_label.as_deref())
        .map(|label| {
          if label == "sibTrans2D1"
            && shape_atom.and_then(|shape| shape.r#type.as_deref()) == Some("conn")
            && active_algorithms.iter().any(|algorithm| {
              algorithm.kind == dgm::AlgorithmValues::Connector
                && algorithm.connector_dimension
                  == Some(dgm::ConnectorDimensionValues::OneDimension)
            })
          {
            "sibTrans1D1"
          } else {
            label
          }
        })
    });
    let (style, quick_style_label) = self
      .styles
      .zip(style_label)
      .map(|(styles, label)| styles.lookup(label))
      .unwrap_or_default();
    let style = style.cloned().map(Box::new);
    let properties = cached.and_then(|point| point.property_set.as_deref());
    let paint = |channel| {
      self
        .colors
        .zip(style_label)
        .map_or((None, 1.0), |(colors, label)| {
          colors.paint(channel, label, properties, self.current_index)
        })
    };
    let (fill, fill_opacity) = paint(DiagramPaintChannel::Fill);
    let (line_fill, line_opacity) = paint(DiagramPaintChannel::Line);
    let (effect_color, effect_opacity) = paint(DiagramPaintChannel::Effect);
    let (text_fill, _) = paint(DiagramPaintChannel::Text);
    // ECMA-376 §21.4.3.4 / L.4.15.2.1: presAssocID identifies the
    // semantic point even when an empty transition has no presOf content.
    let association = if self.rebuild_presentation {
      Some(presentation_point)
    } else {
      associated_data_point(presentation_point, self.point_by_id)
    };
    // A binding can walk from the document into a branch or start on its
    // semantic subject. Keep descendant-only slots distinct from mixed ones.
    let branch_text = association
      .and_then(|owner| {
        let document = owner.r#type == Some(dgm::PointValues::Document);
        layout_node.layout_node_choice.iter().find_map(|choice| {
          let dgm::LayoutNodeChoice::PresentationOf(binding) = choice else {
            return None;
          };
          use dgm::AxisValues::{Child, Descendant, DescendantOrSelf};
          match binding.axis.as_deref()? {
            [Child, Descendant] if document => Some(DiagramBranchText::Descendants),
            [Descendant] if !document => Some(DiagramBranchText::Descendants),
            [Child, DescendantOrSelf] if document => Some(DiagramBranchText::RootAndDescendants),
            [DescendantOrSelf] if !document => Some(DiagramBranchText::RootAndDescendants),
            _ => None,
          }
        })
      })
      .unwrap_or_default();
    let descendant_slot = branch_text == DiagramBranchText::Descendants;
    let data_node_type = data_points
      .and_then(|points| points.first())
      .map(|binding| binding.point)
      .or(association)
      .map(|point| point.r#type.unwrap_or_default())
      .and_then(point_type_to_element_type);
    let mut text_order = usize::MAX;
    if let Some(data_points) = data_points {
      let min_depth = data_points
        .iter()
        .map(|binding| binding.depth)
        .min()
        .unwrap_or_default();
      for binding in data_points {
        let data_point = binding.point;
        let first_new_paragraph = text_body.paragraphs.len();
        text_body.append_point(data_point, binding.depth);
        if text_body.paragraphs.len() > first_new_paragraph
          && let Some(owner) = association
          && data_point.model_id != owner.model_id
          && (descendant_slot
            || owner.r#type != Some(dgm::PointValues::Document)
            || data_points.len() > 1)
        {
          let mut current = data_point;
          let mut visited = HashSet::new();
          while visited.insert(current.model_id.as_str()) {
            let Some(parent) = self.parent_data_point(current) else {
              break;
            };
            // A document-associated presOf can select a branch head as its
            // primary label. Only a semantic parent supplies child text.
            if parent.r#type == Some(dgm::PointValues::Document) {
              break;
            }
            if parent.model_id == owner.model_id
              || (owner.r#type == Some(dgm::PointValues::Document)
                && (descendant_slot
                  || data_points
                    .iter()
                    .any(|binding| binding.point.model_id == parent.model_id)))
            {
              text_body.descendant_text = true;
              text_body.branch_text = branch_text;
              for paragraph in &mut text_body.paragraphs[first_new_paragraph..] {
                paragraph.descendant_text = true;
              }
              break;
            }
            current = parent;
          }
        }
        for paragraph in &mut text_body.paragraphs[first_new_paragraph..] {
          paragraph.source_order = Some(binding.source_order);
        }
        text_order = text_order.min(binding.source_order);
        if binding.depth == 0 || (shape_properties.is_none() && binding.depth == min_depth) {
          shape_properties = data_point.shape_properties.clone();
        }
      }
    } else {
      let first_new_paragraph = text_body.paragraphs.len();
      text_body.append_point(presentation_point, 0);
      if let Some(source_order) = self.point_orders.get(presentation_point.model_id.as_str()) {
        for paragraph in &mut text_body.paragraphs[first_new_paragraph..] {
          paragraph.source_order = Some(*source_order);
        }
        text_order = *source_order;
      }
    }
    self.tree.as_ref()?;
    let has_geometry = shape_atom
      .and_then(|shape| shape.r#type.as_deref())
      .is_some_and(|shape_type| !shape_type.is_empty());
    let hidden_geometry = shape_atom
      .and_then(|shape| shape.hide_geometry)
      .map(bool::from)
      .unwrap_or(false);
    let text_order = text_body.source_order().unwrap_or(text_order);
    let is_connector = shape_atom
      .and_then(|shape| shape.r#type.as_deref())
      .is_some_and(|shape_type| shape_type == "conn");
    if !text_body.is_empty()
      && let Some(label) = quick_style_label
    {
      inherit_text_3d(&mut text_body, label);
    }
    if has_geometry
      && !hidden_geometry
      && let Some(label) = quick_style_label
    {
      inherit_shape_3d(&mut shape_properties, label);
    }
    if let Some(properties) = properties {
      let (horizontal, vertical) = (properties.horizontal_flip, properties.vertical_flip);
      let has_transform = shape_properties
        .as_deref()
        .is_some_and(|properties| properties.transform2_d.is_some());
      if horizontal.is_some_and(bool::from)
        || vertical.is_some_and(bool::from)
        || (has_transform && (horizontal.is_some() || vertical.is_some()))
      {
        // Regeneration records each presentation override in the shape's
        // transform, where the geometry and picture paths already read it.
        let transform = shape_properties
          .get_or_insert_with(Default::default)
          .transform2_d
          .get_or_insert_with(Default::default);
        transform.horizontal_flip = horizontal.or(transform.horizontal_flip);
        transform.vertical_flip = vertical.or(transform.vertical_flip);
      }
    }
    let preset_geometry = shape_atom.and_then(diagram_layout_preset_geometry);
    let offset = |value: Option<i32>| value.unwrap_or_default() as f32 / 100_000.0;
    let child = DiagramShapeNode {
      internal_name: name.to_string(),
      text_body,
      fill: fill.unwrap_or(self.fallback_fill),
      fill_opacity,
      has_palette_fill: fill.is_some(),
      palette_effect_color: effect_color.map(|color| (color, effect_opacity)),
      x: 0.0,
      y: 0.0,
      width: 0.0,
      height: 0.0,
      hierarchy_children_placed: false,
      linear_children_placed: false,
      hierarchy_connector: None,
      position_offset_fraction: properties.map_or((0.0, 0.0), |p| {
        (offset(p.factor_width), offset(p.factor_height))
      }),
      neighbor_offset_fraction: properties.map_or((0.0, 0.0), |p| {
        (
          offset(p.neighbor_offset_width),
          offset(p.neighbor_offset_height),
        )
      }),
      position_reference_size: (0.0, 0.0),
      move_with: layout_node.move_with.clone(),
      custom_scale: presentation_point
        .property_set
        .as_ref()
        .map_or((1.0, 1.0), |properties| {
          // ECMA-376 L.4.15.2.4: these are thousandths of a percent,
          // independently of the EMU-valued fixed-size customizations.
          let scale = |value: Option<i32>| {
            value
              .filter(|value| *value >= 0)
              .map_or(1.0, |value| value as f32 / 100_000.0)
          };
          (
            scale(properties.width_scale),
            scale(properties.height_scale),
          )
        }),
      algorithms: active_algorithms.clone(),
      child_order: layout_node.child_order.unwrap_or_default(),
      has_geometry,
      hidden_geometry,
      is_connector,
      shape_rotation_deg: shape_atom
        .and_then(|shape| shape.rotation)
        .unwrap_or_default() as f32,
      shape_local_extents: false,
      connector_angle_deg: 0.0,
      connector_route: DiagramConnectorRoute::Straight,
      connector_dimension: dgm::ConnectorDimensionValues::OneDimension,
      connector_bend_at_end: true,
      connector_begin_arrow: false,
      connector_end_arrow: false,
      connector_begin_points: None,
      connector_end_points: None,
      connector_beginning_padding: 0.0,
      connector_end_padding: 0.0,
      connector_bending_distance: 0.0,
      connector_source_node: None,
      connector_destination_node: None,
      connector_route_shortest_distance: false,
      connector_start_override: None,
      connector_end_override: None,
      is_blip_placeholder: shape_atom
        .and_then(|shape| shape.blip_placeholder)
        .map(bool::from)
        .unwrap_or(false),
      z_order_offset: shape_atom
        .and_then(|shape| shape.z_order_offset)
        .unwrap_or_default(),
      shape_properties,
      preset_geometry,
      style,
      line_fill,
      line_opacity,
      text_fill,
      text_rotation_deg: 0.0,
      aspect_ratio: active_algorithms
        .iter()
        .rev()
        .find_map(|algorithm| algorithm.aspect_ratio)
        .unwrap_or_default(),
      data_node_type,
      font_size_pt: self.metrics.font_sizes.get(name).copied(),
      resolved_layout_fonts: None,
      minimum_font_size_pt: None,
      font_sync_group: None,
      text_order,
      constraints: self.active_constraints(layout_node),
      direct_constraints: self.active_constraints_unfiltered(layout_node),
      size_constraints_applied: false,
      composite_anchor_scale: None,
      outer_linear_size: [None; 2],
      outer_user_values: Vec::new(),
      linear_geometry_scale: (1.0, 1.0),
      linear_connector_slot: false,
      linear_connector: None,
      radial_connector: None,
      circular_connector: None,
      rules: self.active_rules(layout_node),
      children: Vec::new(),
    };
    if self.parent_path.is_empty() && !self.tree_root_mapped {
      let tree = self.tree.as_mut().expect("tree exists");
      let width = tree.width;
      let height = tree.height;
      *tree = DiagramShapeNode {
        x: 0.0,
        y: 0.0,
        width,
        height,
        ..child
      };
      self.tree_root_mapped = true;
      return Some(Vec::new());
    }
    Some(self.push_tree_child(child))
  }

  fn push_tree_child(&mut self, child: DiagramShapeNode) -> Vec<usize> {
    let tree = self.tree.as_mut().expect("tree exists");
    let parent = diagram_shape_node_mut(tree, &self.parent_path);
    parent.children.push(child);
    let mut path = self.parent_path.clone();
    path.push(parent.children.len() - 1);
    path
  }

  fn active_shape_atom(&self, node: &'a dgm::LayoutNode) -> Option<&'a dgm::Shape> {
    for choice in &node.layout_node_choice {
      match choice {
        dgm::LayoutNodeChoice::Shape(shape) => return Some(shape),
        dgm::LayoutNodeChoice::Choose(choose) => {
          if let Some(shape) = self.active_shape_atom_in_choose(choose) {
            return Some(shape);
          }
        }
        _ => {}
      }
    }
    None
  }

  fn active_algorithms(&self, node: &'a dgm::LayoutNode) -> Vec<LayoutAlgorithm> {
    let mut active = Vec::new();
    for choice in &node.layout_node_choice {
      match choice {
        dgm::LayoutNodeChoice::Algorithm(algorithm) => active.push(layout_algorithm(algorithm)),
        dgm::LayoutNodeChoice::Choose(choose) => {
          self.collect_active_algorithms_from_choose(choose, &mut active);
        }
        _ => {}
      }
    }
    active
  }

  fn collect_active_algorithms_from_choose(
    &self,
    choose: &'a dgm::Choose,
    active: &mut Vec<LayoutAlgorithm>,
  ) {
    for branch in &choose.diagram_choose_if {
      if self.choose_if_decision(branch) {
        for choice in &branch.diagram_choose_if_choice {
          match choice {
            dgm::DiagramChooseIfChoice::Algorithm(algorithm) => {
              active.push(layout_algorithm(algorithm));
            }
            dgm::DiagramChooseIfChoice::Choose(choose) => {
              self.collect_active_algorithms_from_choose(choose, active);
            }
            _ => {}
          }
        }
        return;
      }
    }
    if let Some(branch) = choose.diagram_choose_else.as_ref() {
      for choice in &branch.diagram_choose_else_choice {
        match choice {
          dgm::DiagramChooseElseChoice::Algorithm(algorithm) => {
            active.push(layout_algorithm(algorithm));
          }
          dgm::DiagramChooseElseChoice::Choose(choose) => {
            self.collect_active_algorithms_from_choose(choose, active);
          }
          _ => {}
        }
      }
    }
  }

  fn active_shape_atom_in_choose(&self, choose: &'a dgm::Choose) -> Option<&'a dgm::Shape> {
    for branch in &choose.diagram_choose_if {
      if self.choose_if_decision(branch) {
        for choice in &branch.diagram_choose_if_choice {
          match choice {
            dgm::DiagramChooseIfChoice::Shape(shape) => return Some(shape),
            dgm::DiagramChooseIfChoice::Choose(choose) => {
              if let Some(shape) = self.active_shape_atom_in_choose(choose) {
                return Some(shape);
              }
            }
            _ => {}
          }
        }
        return None;
      }
    }
    if let Some(branch) = choose.diagram_choose_else.as_ref() {
      for choice in &branch.diagram_choose_else_choice {
        match choice {
          dgm::DiagramChooseElseChoice::Shape(shape) => return Some(shape),
          dgm::DiagramChooseElseChoice::Choose(choose) => {
            if let Some(shape) = self.active_shape_atom_in_choose(choose) {
              return Some(shape);
            }
          }
          _ => {}
        }
      }
    }
    None
  }

  fn active_constraints(&self, node: &'a dgm::LayoutNode) -> Vec<DiagramConstraint> {
    let mut constraints = direct_constraints(node);
    self.collect_active_constraints_from_choices(&node.layout_node_choice, &mut constraints);
    constraints
  }

  fn active_constraints_unfiltered(&self, node: &'a dgm::LayoutNode) -> Vec<DiagramConstraint> {
    let mut constraints = direct_constraints_unfiltered(node);
    self.collect_active_constraints_unfiltered_from_choices(
      &node.layout_node_choice,
      &mut constraints,
    );
    constraints
  }

  fn collect_active_constraints_from_choices(
    &self,
    choices: &'a [dgm::LayoutNodeChoice],
    constraints: &mut Vec<DiagramConstraint>,
  ) {
    for choice in choices {
      if let dgm::LayoutNodeChoice::Choose(choose) = choice {
        self.collect_active_constraints_from_choose(choose, constraints);
      }
    }
  }

  fn collect_active_constraints_from_choose(
    &self,
    choose: &'a dgm::Choose,
    constraints: &mut Vec<DiagramConstraint>,
  ) {
    for branch in &choose.diagram_choose_if {
      if self.choose_if_decision(branch) {
        for choice in &branch.diagram_choose_if_choice {
          match choice {
            dgm::DiagramChooseIfChoice::Constraints(list) => {
              constraints.extend(parse_constraints(list, true));
            }
            dgm::DiagramChooseIfChoice::Choose(choose) => {
              self.collect_active_constraints_from_choose(choose, constraints);
            }
            _ => {}
          }
        }
        return;
      }
    }
    if let Some(branch) = choose.diagram_choose_else.as_ref() {
      for choice in &branch.diagram_choose_else_choice {
        match choice {
          dgm::DiagramChooseElseChoice::Constraints(list) => {
            constraints.extend(parse_constraints(list, true));
          }
          dgm::DiagramChooseElseChoice::Choose(choose) => {
            self.collect_active_constraints_from_choose(choose, constraints);
          }
          _ => {}
        }
      }
    }
  }

  fn collect_active_constraints_unfiltered_from_choices(
    &self,
    choices: &'a [dgm::LayoutNodeChoice],
    constraints: &mut Vec<DiagramConstraint>,
  ) {
    for choice in choices {
      if let dgm::LayoutNodeChoice::Choose(choose) = choice {
        self.collect_active_constraints_unfiltered_from_choose(choose, constraints);
      }
    }
  }

  fn collect_active_constraints_unfiltered_from_choose(
    &self,
    choose: &'a dgm::Choose,
    constraints: &mut Vec<DiagramConstraint>,
  ) {
    for branch in &choose.diagram_choose_if {
      if self.choose_if_decision(branch) {
        for choice in &branch.diagram_choose_if_choice {
          match choice {
            dgm::DiagramChooseIfChoice::Constraints(list) => {
              constraints.extend(parse_constraints_unfiltered(list));
            }
            dgm::DiagramChooseIfChoice::Choose(choose) => {
              self.collect_active_constraints_unfiltered_from_choose(choose, constraints);
            }
            _ => {}
          }
        }
        return;
      }
    }
    if let Some(branch) = choose.diagram_choose_else.as_ref() {
      for choice in &branch.diagram_choose_else_choice {
        match choice {
          dgm::DiagramChooseElseChoice::Constraints(list) => {
            constraints.extend(parse_constraints_unfiltered(list));
          }
          dgm::DiagramChooseElseChoice::Choose(choose) => {
            self.collect_active_constraints_unfiltered_from_choose(choose, constraints);
          }
          _ => {}
        }
      }
    }
  }

  fn active_rules(&self, node: &'a dgm::LayoutNode) -> Vec<DiagramRule> {
    let mut rules = direct_rules(node);
    self.collect_active_rules_from_choices(&node.layout_node_choice, &mut rules);
    rules
  }

  fn collect_active_rules_from_choices(
    &self,
    choices: &'a [dgm::LayoutNodeChoice],
    rules: &mut Vec<DiagramRule>,
  ) {
    for choice in choices {
      if let dgm::LayoutNodeChoice::Choose(choose) = choice {
        self.collect_active_rules_from_choose(choose, rules);
      }
    }
  }

  fn collect_active_rules_from_choose(
    &self,
    choose: &'a dgm::Choose,
    rules: &mut Vec<DiagramRule>,
  ) {
    for branch in &choose.diagram_choose_if {
      if self.choose_if_decision(branch) {
        for choice in &branch.diagram_choose_if_choice {
          match choice {
            dgm::DiagramChooseIfChoice::RuleList(list) => rules.extend(parse_rules(list)),
            dgm::DiagramChooseIfChoice::Choose(choose) => {
              self.collect_active_rules_from_choose(choose, rules);
            }
            _ => {}
          }
        }
        return;
      }
    }
    if let Some(branch) = choose.diagram_choose_else.as_ref() {
      for choice in &branch.diagram_choose_else_choice {
        match choice {
          dgm::DiagramChooseElseChoice::RuleList(list) => rules.extend(parse_rules(list)),
          dgm::DiagramChooseElseChoice::Choose(choose) => {
            self.collect_active_rules_from_choose(choose, rules);
          }
          _ => {}
        }
      }
    }
  }

  fn has_connection(&self, source: &dgm::Point, destination: &dgm::Point) -> bool {
    self.connections.connection.iter().any(|connection| {
      connection.source_id == source.model_id && connection.destination_id == destination.model_id
    })
  }
}

fn presentation_name(point: &dgm::Point) -> Option<&str> {
  point
    .property_set
    .as_deref()
    .and_then(|properties| properties.presentation_name.as_deref())
}

fn presentation_association_id(point: &dgm::Point) -> Option<&str> {
  point
    .property_set
    .as_deref()
    .and_then(|properties| properties.presentation_element_id.as_deref())
}

fn associated_data_point<'a>(
  presentation_point: &dgm::Point,
  point_by_id: &HashMap<&'a str, &'a dgm::Point>,
) -> Option<&'a dgm::Point> {
  presentation_association_id(presentation_point)
    .and_then(|id| point_by_id.get(id))
    .copied()
}

impl<'a> PresentationDataBinding<'a> {
  fn new(
    point: &'a dgm::Point,
    connections: &dgm::ConnectionList,
    orders: &HashMap<&str, usize>,
  ) -> Self {
    let mut id = point.model_id.as_str();
    let mut depth = 0;
    let mut visited = HashSet::new();
    while visited.insert(id) {
      let Some(parent) = connections.connection.iter().find(|c| {
        c.destination_id == id
          && c.parent_transition_id.is_some()
          && c.sibling_transition_id.is_some()
          && c
            .r#type
            .is_none_or(|kind| kind == dgm::ConnectionValues::ParentOf)
      }) else {
        break;
      };
      id = parent.source_id.as_str();
      depth += 1;
    }
    Self {
      point,
      depth: if depth == 0 { -1 } else { depth },
      source_order: orders
        .get(point.model_id.as_str())
        .copied()
        .unwrap_or_default(),
    }
  }
}

fn direction_condition_value(direction: dgm::DirectionValues) -> i32 {
  match direction {
    dgm::DirectionValues::Normal => 0,
    dgm::DirectionValues::Reversed => 1,
  }
}

fn parse_direction_condition_value(value: &str) -> i32 {
  match value {
    "rev" => direction_condition_value(dgm::DirectionValues::Reversed),
    _ => direction_condition_value(dgm::DirectionValues::Normal),
  }
}

fn hierarchy_branch_condition_value(hierarchy_branch: dgm::HierarchyBranchStyleValues) -> i32 {
  match hierarchy_branch {
    dgm::HierarchyBranchStyleValues::Left => 0,
    dgm::HierarchyBranchStyleValues::Right => 1,
    dgm::HierarchyBranchStyleValues::Hanging => 2,
    dgm::HierarchyBranchStyleValues::Standard => 3,
    dgm::HierarchyBranchStyleValues::Initial => 4,
  }
}

fn parse_hierarchy_branch_condition_value(value: &str) -> i32 {
  match value {
    "l" => hierarchy_branch_condition_value(dgm::HierarchyBranchStyleValues::Left),
    "r" => hierarchy_branch_condition_value(dgm::HierarchyBranchStyleValues::Right),
    "hang" => hierarchy_branch_condition_value(dgm::HierarchyBranchStyleValues::Hanging),
    "init" => hierarchy_branch_condition_value(dgm::HierarchyBranchStyleValues::Initial),
    _ => hierarchy_branch_condition_value(dgm::HierarchyBranchStyleValues::Standard),
  }
}

fn parse_boolean_condition_value(value: &str) -> i32 {
  i32::from(matches!(value, "1" | "true" | "on"))
}

fn animate_one_condition_value(value: dgm::AnimateOneByOneValues) -> i32 {
  match value {
    dgm::AnimateOneByOneValues::None => 0,
    dgm::AnimateOneByOneValues::One => 1,
    dgm::AnimateOneByOneValues::Branch => 2,
  }
}

fn parse_animate_one_condition_value(value: &str) -> i32 {
  match value {
    "one" => animate_one_condition_value(dgm::AnimateOneByOneValues::One),
    "branch" => animate_one_condition_value(dgm::AnimateOneByOneValues::Branch),
    _ => animate_one_condition_value(dgm::AnimateOneByOneValues::None),
  }
}

fn animation_level_condition_value(value: dgm::AnimationLevelStringValues) -> i32 {
  match value {
    dgm::AnimationLevelStringValues::None => 0,
    dgm::AnimationLevelStringValues::Level => 1,
    dgm::AnimationLevelStringValues::Center => 2,
  }
}

fn parse_animation_level_condition_value(value: &str) -> i32 {
  match value {
    "lvl" => animation_level_condition_value(dgm::AnimationLevelStringValues::Level),
    "ctr" => animation_level_condition_value(dgm::AnimationLevelStringValues::Center),
    _ => animation_level_condition_value(dgm::AnimationLevelStringValues::None),
  }
}

fn resize_handles_condition_value(value: dgm::ResizeHandlesStringValues) -> i32 {
  match value {
    dgm::ResizeHandlesStringValues::Exact => 0,
    dgm::ResizeHandlesStringValues::Relative => 1,
  }
}

fn parse_resize_handles_condition_value(value: &str) -> i32 {
  match value {
    "rel" => resize_handles_condition_value(dgm::ResizeHandlesStringValues::Relative),
    _ => resize_handles_condition_value(dgm::ResizeHandlesStringValues::Exact),
  }
}

fn point_type_to_element_type(point_type: dgm::PointValues) -> Option<dgm::ElementValues> {
  match point_type {
    dgm::PointValues::Node => Some(dgm::ElementValues::Node),
    dgm::PointValues::Assistant => Some(dgm::ElementValues::Assistant),
    dgm::PointValues::Document => Some(dgm::ElementValues::Document),
    dgm::PointValues::Presentation => Some(dgm::ElementValues::Presentation),
    dgm::PointValues::ParentTransition => Some(dgm::ElementValues::ParentTransition),
    dgm::PointValues::SiblingTransition => Some(dgm::ElementValues::SiblingTransition),
  }
}

fn diagram_shape_node_mut<'a>(
  node: &'a mut DiagramShapeNode,
  path: &[usize],
) -> &'a mut DiagramShapeNode {
  let mut current = node;
  for index in path {
    current = &mut current.children[*index];
  }
  current
}

fn direct_constraints(node: &dgm::LayoutNode) -> Vec<DiagramConstraint> {
  node
    .layout_node_choice
    .iter()
    .filter_map(|choice| match choice {
      dgm::LayoutNodeChoice::Constraints(constraints) => Some(constraints),
      _ => None,
    })
    .flat_map(|constraints| parse_constraints(constraints, true))
    .collect()
}

fn direct_constraints_unfiltered(node: &dgm::LayoutNode) -> Vec<DiagramConstraint> {
  node
    .layout_node_choice
    .iter()
    .filter_map(|choice| match choice {
      dgm::LayoutNodeChoice::Constraints(constraints) => Some(constraints),
      _ => None,
    })
    .flat_map(parse_constraints_unfiltered)
    .collect()
}

fn parse_constraints(
  constraints: &dgm::Constraints,
  require_for_name: bool,
) -> Vec<DiagramConstraint> {
  constraints
    .constraint
    .iter()
    .filter_map(|constraint| parse_constraint(constraint, require_for_name))
    .collect()
}

fn parse_constraints_unfiltered(constraints: &dgm::Constraints) -> Vec<DiagramConstraint> {
  constraints
    .constraint
    .iter()
    .filter_map(parse_constraint_unfiltered)
    .collect()
}

fn is_user_defined_constraint(value: dgm::ConstraintValues) -> bool {
  matches!(
    value,
    dgm::ConstraintValues::UserDefinedA
      | dgm::ConstraintValues::UserDefinedB
      | dgm::ConstraintValues::UserDefinedC
      | dgm::ConstraintValues::UserDefinedD
      | dgm::ConstraintValues::UserDefinedE
      | dgm::ConstraintValues::UserDefinedF
      | dgm::ConstraintValues::UserDefinedG
      | dgm::ConstraintValues::UserDefinedH
      | dgm::ConstraintValues::UserDefinedI
      | dgm::ConstraintValues::UserDefinedJ
      | dgm::ConstraintValues::UserDefinedK
      | dgm::ConstraintValues::UserDefinedL
      | dgm::ConstraintValues::UserDefinedM
      | dgm::ConstraintValues::UserDefinedN
      | dgm::ConstraintValues::UserDefinedO
      | dgm::ConstraintValues::UserDefinedP
      | dgm::ConstraintValues::UserDefinedQ
      | dgm::ConstraintValues::UserDefinedR
      | dgm::ConstraintValues::UserDefinedS
      | dgm::ConstraintValues::UserDefinedT
      | dgm::ConstraintValues::UserDefinedU
      | dgm::ConstraintValues::UserDefinedV
      | dgm::ConstraintValues::UserDefinedW
      | dgm::ConstraintValues::UserDefinedX
      | dgm::ConstraintValues::UserDefinedY
      | dgm::ConstraintValues::UserDefinedZ
  )
}

fn parse_constraint(
  constraint: &dgm::Constraint,
  require_for_name: bool,
) -> Option<DiagramConstraint> {
  let mut require_for_name = require_for_name;
  if require_for_name {
    // ECMA-376 §21.4.2.8/§21.4.7.21: userA..userZ can store a
    // scalar on the current layout node for later child references. Such a
    // self constraint has neither a named child nor a point-type selector.
    if is_user_defined_constraint(constraint.r#type)
      || (constraint.r#type == dgm::ConstraintValues::Diameter
        && constraint.r#for.unwrap_or_default() == dgm::ConstraintRelationshipValues::_Self)
      || matches!(
        constraint.r#type,
        dgm::ConstraintValues::Spacing
          | dgm::ConstraintValues::SiblingSpacing
          | dgm::ConstraintValues::SecondarySiblingSpacing
          | dgm::ConstraintValues::LeftMargin
          | dgm::ConstraintValues::RightMargin
          | dgm::ConstraintValues::TopMargin
          | dgm::ConstraintValues::BottomMargin
          | dgm::ConstraintValues::PrimaryFontSize
          | dgm::ConstraintValues::SecondaryFontSize
      )
    {
      require_for_name = false;
    }
    if constraint.point_type == Some(dgm::ElementValues::SiblingTransition) {
      require_for_name = false;
    }
  }
  // ECMA-376 §21.4.2.8 permits a constraint target to be selected by
  // `forName`, by `ptType`, or by both.  Requiring a name here discarded the
  // common cycle/linear form `for="ch" ptType="node"` before any layout
  // algorithm could see it.
  if require_for_name
    && constraint.point_type.is_none()
    && constraint
      .for_name
      .as_deref()
      .unwrap_or_default()
      .is_empty()
  {
    return None;
  }
  parse_constraint_unfiltered(constraint)
}

fn parse_constraint_unfiltered(constraint: &dgm::Constraint) -> Option<DiagramConstraint> {
  (constraint.r#type != dgm::ConstraintValues::None).then(|| DiagramConstraint {
    for_name: constraint.for_name.clone().unwrap_or_default(),
    ref_for_name: constraint.reference_for_name.clone().unwrap_or_default(),
    factor: constraint.fact.unwrap_or(1.0) as f32,
    value: constraint.val.unwrap_or_default() as f32,
    has_value: constraint.val.is_some(),
    target: constraint.r#type,
    reference: constraint.reference_type.unwrap_or_default(),
    relationship: constraint.r#for,
    reference_relationship: constraint.reference_for,
    operator: constraint.operator,
    point_type: constraint.point_type,
    reference_point_type: constraint.reference_point_type,
  })
}

fn direct_rules(node: &dgm::LayoutNode) -> Vec<DiagramRule> {
  node
    .layout_node_choice
    .iter()
    .filter_map(|choice| match choice {
      dgm::LayoutNodeChoice::RuleList(rules) => Some(rules),
      _ => None,
    })
    .flat_map(parse_rules)
    .collect()
}

fn parse_rules(rules: &dgm::RuleList) -> Vec<DiagramRule> {
  rules
    .rule
    .iter()
    .filter(|rule| rule.r#type != dgm::ConstraintValues::None)
    .map(|rule| DiagramRule {
      for_name: rule.for_name.clone().unwrap_or_default(),
      target: rule.r#type,
      point_type: rule.point_type,
      value: rule.val.unwrap_or_default() as f32,
      child_factor: rule
        .fact
        .filter(|factor| {
          rule.r#for == Some(dgm::ConstraintRelationshipValues::Child) && factor.is_finite()
        })
        .map(|factor| factor as f32),
      self_growth_factor: (rule
        .r#for
        .is_none_or(|scope| scope == dgm::ConstraintRelationshipValues::_Self)
        && rule.val.is_some_and(f64::is_nan)
        && rule.max.is_none_or(f64::is_nan))
      .then(|| rule.fact.unwrap_or(1.0) as f32)
      .filter(|factor| factor.is_finite() && *factor >= 0.0),
    })
    .collect()
}

#[derive(Clone, Debug, Default)]
struct LayoutNodeMetrics {
  font_sizes: HashMap<String, f32>,
}

fn layout_node_metrics(layout: Option<&dgm::LayoutDefinition>) -> LayoutNodeMetrics {
  let mut metrics = LayoutNodeMetrics::default();
  if let Some(layout) = layout {
    collect_layout_node_metrics(&layout.layout_node, &mut metrics);
  }
  metrics
}

fn collect_layout_node_metrics(node: &dgm::LayoutNode, metrics: &mut LayoutNodeMetrics) {
  collect_constraints(node, metrics);
  for choice in &node.layout_node_choice {
    match choice {
      dgm::LayoutNodeChoice::LayoutNode(child) => collect_layout_node_metrics(child, metrics),
      dgm::LayoutNodeChoice::ForEach(for_each) => collect_for_each_metrics(for_each, metrics),
      dgm::LayoutNodeChoice::Choose(choose) => collect_choose_metrics(choose, metrics),
      _ => {}
    }
  }
}

fn collect_for_each_metrics(for_each: &dgm::ForEach, metrics: &mut LayoutNodeMetrics) {
  for choice in &for_each.for_each_choice {
    match choice {
      dgm::ForEachChoice::LayoutNode(node) => collect_layout_node_metrics(node, metrics),
      dgm::ForEachChoice::ForEach(child) => collect_for_each_metrics(child, metrics),
      dgm::ForEachChoice::Choose(choose) => collect_choose_metrics(choose, metrics),
      _ => {}
    }
  }
}

fn collect_choose_metrics(choose: &dgm::Choose, metrics: &mut LayoutNodeMetrics) {
  for branch in &choose.diagram_choose_if {
    for choice in &branch.diagram_choose_if_choice {
      match choice {
        dgm::DiagramChooseIfChoice::LayoutNode(node) => collect_layout_node_metrics(node, metrics),
        dgm::DiagramChooseIfChoice::ForEach(for_each) => {
          collect_for_each_metrics(for_each, metrics)
        }
        _ => {}
      }
    }
  }
  if let Some(branch) = choose.diagram_choose_else.as_ref() {
    for choice in &branch.diagram_choose_else_choice {
      match choice {
        dgm::DiagramChooseElseChoice::LayoutNode(node) => {
          collect_layout_node_metrics(node.as_ref(), metrics)
        }
        dgm::DiagramChooseElseChoice::ForEach(for_each) => {
          collect_for_each_metrics(for_each.as_ref(), metrics);
        }
        _ => {}
      }
    }
  }
}

fn collect_constraints(node: &dgm::LayoutNode, metrics: &mut LayoutNodeMetrics) {
  for choice in &node.layout_node_choice {
    let dgm::LayoutNodeChoice::Constraints(constraints) = choice else {
      continue;
    };
    for constraint in &constraints.constraint {
      if constraint.r#type == dgm::ConstraintValues::PrimaryFontSize
        && let (Some(name), Some(value)) = (constraint.for_name.as_deref(), constraint.val)
      {
        metrics.font_sizes.insert(name.to_string(), value as f32);
      }
    }
  }
}

fn layout_algorithm(algorithm: &dgm::Algorithm) -> LayoutAlgorithm {
  let linear_direction = algorithm
    .parameter
    .iter()
    .find(|parameter| parameter.r#type == dgm::ParameterIdValues::LinearDirection)
    .and_then(|parameter| parameter.val.as_deref())
    .map(linear_direction_from_value)
    .unwrap_or_default();
  let secondary_linear_direction = algorithm
    .parameter
    .iter()
    .find(|parameter| parameter.r#type == dgm::ParameterIdValues::SecondaryLinearDirection)
    .and_then(|parameter| parameter.val.as_deref())
    .and_then(|value| (value != "none").then(|| linear_direction_from_value(value)))
    .unwrap_or_default();
  let grow_direction = algorithm
    .parameter
    .iter()
    .find(|parameter| parameter.r#type == dgm::ParameterIdValues::GrowDirection)
    .and_then(|parameter| parameter.val.as_deref())
    .map(grow_direction_from_value)
    .unwrap_or_default();
  let continue_direction = algorithm
    .parameter
    .iter()
    .find(|parameter| parameter.r#type == dgm::ParameterIdValues::ContinueDirection)
    .and_then(|parameter| parameter.val.as_deref())
    .map(continue_direction_from_value)
    .unwrap_or_default();
  LayoutAlgorithm {
    kind: algorithm.r#type,
    linear_direction,
    secondary_linear_direction,
    child_direction: algorithm_parameter_value(algorithm, dgm::ParameterIdValues::ChildDirection)
      .map(|value| {
        if value == "vert" {
          dgm::ChildDirectionValues::Vertical
        } else {
          dgm::ChildDirectionValues::Horizontal
        }
      }),
    child_alignment: algorithm_parameter_value(algorithm, dgm::ParameterIdValues::ChildAlignment)
      .and_then(child_alignment_from_value),
    secondary_child_alignment: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::SecondaryChildAlignment,
    )
    .and_then(child_alignment_from_value),
    horizontal_alignment: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::HorizontalAlignment,
    )
    .map(axis_alignment_from_value),
    vertical_alignment: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::VerticalAlignment,
    )
    .map(axis_alignment_from_value),
    node_horizontal_alignment: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::NodeHorizontalAlignment,
    )
    .map(axis_alignment_from_value),
    node_vertical_alignment: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::NodeVerticalAlignment,
    )
    .map(axis_alignment_from_value),
    hierarchy_alignment: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::HierarchyAlignment,
    )
    .and_then(|value| value.parse().ok()),
    grow_direction,
    continue_direction,
    flow_direction: match algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::FlowDirection,
    ) {
      Some("col") => dgm::FlowDirectionValues::Column,
      _ => dgm::FlowDirectionValues::Row,
    },
    breakpoint: match algorithm_parameter_value(algorithm, dgm::ParameterIdValues::Breakpoint) {
      Some("bal") => dgm::BreakpointValues::Balanced,
      Some("fixed") => dgm::BreakpointValues::Fixed,
      _ => dgm::BreakpointValues::EndCanvas,
    },
    breakpoint_fixed_value: algorithm_parameter_f32(
      algorithm,
      dgm::ParameterIdValues::BreakpointFixedValue,
    )
    .unwrap_or(1.0)
    .round()
    .max(1.0) as usize,
    offset: match algorithm_parameter_value(algorithm, dgm::ParameterIdValues::Offset) {
      Some("off") => dgm::OffsetValues::Offset,
      _ => dgm::OffsetValues::Center,
    },
    start_angle: algorithm_parameter_f32(algorithm, dgm::ParameterIdValues::StartAngle)
      .unwrap_or_default(),
    span_angle: algorithm_parameter_f32(algorithm, dgm::ParameterIdValues::SpanAngle)
      .unwrap_or(360.0),
    start_element: if algorithm_parameter_value(algorithm, dgm::ParameterIdValues::StartElement)
      == Some("trans")
    {
      dgm::StartingElementValues::Transition
    } else {
      dgm::StartingElementValues::Node
    },
    center_shape_mapping_first_node: algorithm
      .parameter
      .iter()
      .find(|parameter| parameter.r#type == dgm::ParameterIdValues::CenterShapeMapping)
      .and_then(|parameter| parameter.val.as_deref())
      == Some("fNode"),
    rotation_path_along_path: algorithm
      .parameter
      .iter()
      .find(|parameter| parameter.r#type == dgm::ParameterIdValues::RotationPath)
      .and_then(|parameter| parameter.val.as_deref())
      == Some("alongPath"),
    aspect_ratio: algorithm_parameter_f32(algorithm, dgm::ParameterIdValues::AspectRatio),
    auto_text_rotation: algorithm
      .parameter
      .iter()
      .find(|parameter| parameter.r#type == dgm::ParameterIdValues::AutoTextRotation)
      .and_then(|parameter| parameter.val.as_deref())
      .map(auto_text_rotation_from_value),
    text_anchor_horizontal_center: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::TextAnchorHorizontal,
    )
    .map(text_anchor_horizontal_center_from_value),
    text_anchor_vertical: algorithm
      .parameter
      .iter()
      .find(|parameter| parameter.r#type == dgm::ParameterIdValues::TextAnchorVertical)
      .and_then(|parameter| parameter.val.as_deref())
      .map(text_anchor_vertical_from_value),
    text_anchor_horizontal_with_children_center: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::TextAnchorHorizontalWithChildren,
    )
    .map(text_anchor_horizontal_center_from_value),
    text_anchor_vertical_with_children: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::TextAnchorVerticalWithChildren,
    )
    .map(text_anchor_vertical_from_value),
    start_bullets_at_level: algorithm_parameter_f32(
      algorithm,
      dgm::ParameterIdValues::StartBulletsAtLevel,
    )
    .unwrap_or(2.0)
    .round() as i32,
    parent_text_left_to_right_alignment: algorithm
      .parameter
      .iter()
      .find(|parameter| parameter.r#type == dgm::ParameterIdValues::ParentTextLeftToRightAlignment)
      .and_then(|parameter| parameter.val.as_deref())
      .map(text_alignment_from_value),
    parent_text_right_to_left_alignment: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::ParentTextRightToLeftAlignment,
    )
    .map(text_alignment_from_value),
    shape_text_left_to_right_alignment_with_children: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::ShapeTextLeftToRightAlignment,
    )
    .map(text_alignment_from_value),
    shape_text_right_to_left_alignment_with_children: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::ShapeTextRightToLeftAlignment,
    )
    .map(text_alignment_from_value),
    text_alignment: algorithm_parameter_value(algorithm, dgm::ParameterIdValues::TextAlignment)
      .map(text_alignment_from_value),
    text_direction: if algorithm_parameter_value(algorithm, dgm::ParameterIdValues::TextDirection)
      == Some("fromB")
    {
      dgm::TextDirectionValues::FromBottom
    } else {
      dgm::TextDirectionValues::FromTop
    },
    text_block_direction: if algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::TextBlockDirection,
    ) == Some("vert")
    {
      dgm::TextBlockDirectionValues::Vertical
    } else {
      dgm::TextBlockDirectionValues::Horizontal
    },
    fallback_dimension: if algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::FallbackScale,
    ) == Some("2D")
    {
      dgm::FallbackDimensionValues::TwoDimension
    } else {
      dgm::FallbackDimensionValues::OneDimension
    },
    pyramid_accent_position: if algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::PyramidAccentPosition,
    ) == Some("aft")
    {
      dgm::PyramidAccentPositionValues::After
    } else {
      dgm::PyramidAccentPositionValues::Before
    },
    pyramid_accent_text_margin: if algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::PyramidAccentTextMargin,
    ) == Some("stack")
    {
      dgm::PyramidAccentTextMarginValues::Stack
    } else {
      dgm::PyramidAccentTextMarginValues::Step
    },
    pyramid_level_node: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::PyramidLevelNode,
    )
    .map(ToString::to_string),
    pyramid_accent_background_node: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::PyramidAccentBackgroundNode,
    )
    .map(ToString::to_string),
    pyramid_accent_text_node: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::PyramidAccentTextNode,
    )
    .map(ToString::to_string),
    line_spacing_parent: algorithm_parameter_f32(
      algorithm,
      dgm::ParameterIdValues::LineSpacingParent,
    ),
    line_spacing_after_parent: algorithm_parameter_f32(
      algorithm,
      dgm::ParameterIdValues::LineSpacingAfterParentParagraph,
    ),
    line_spacing_children: algorithm_parameter_f32(
      algorithm,
      dgm::ParameterIdValues::LineSpacingChildren,
    ),
    line_spacing_after_children: algorithm_parameter_f32(
      algorithm,
      dgm::ParameterIdValues::LineSpacingAfterChildrenParagraph,
    ),
    connector_route: match algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::ConnectionRoute,
    ) {
      Some("bend") => DiagramConnectorRoute::Bend,
      Some("curve") => DiagramConnectorRoute::Curve,
      Some("longCurve") => DiagramConnectorRoute::LongCurve,
      _ => DiagramConnectorRoute::Straight,
    },
    connector_dimension: match algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::ConnectorDimension,
    ) {
      Some("1D") => Some(dgm::ConnectorDimensionValues::OneDimension),
      Some("2D") => Some(dgm::ConnectorDimensionValues::TwoDimension),
      Some("cust") => Some(dgm::ConnectorDimensionValues::Custom),
      _ => None,
    },
    connector_bend_at_end: algorithm_parameter_value(algorithm, dgm::ParameterIdValues::BendPoint)
      .is_none_or(|value| value == "end"),
    connector_begin_arrow: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::BeginningArrowheadStyle,
    ) == Some("arr"),
    connector_end_arrow: match algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::EndStyle,
    ) {
      Some("arr") => Some(true),
      Some("noArr") => Some(false),
      _ => None,
    },
    connector_begin_points: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::BeginningPoints,
    )
    .map(connector_point_set_from_value)
    .unwrap_or_default(),
    connector_end_points: algorithm_parameter_value(algorithm, dgm::ParameterIdValues::EndPoints)
      .map(connector_point_set_from_value)
      .unwrap_or_default(),
    connector_source_node: algorithm_parameter_value(algorithm, dgm::ParameterIdValues::SourceNode)
      .map(ToString::to_string),
    connector_destination_node: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::DestinationNode,
    )
    .map(ToString::to_string),
    connector_route_shortest_distance: algorithm_parameter_value(
      algorithm,
      dgm::ParameterIdValues::RouteShortestDistance,
    )
    .is_some_and(|value| matches!(value, "true" | "1" | "t")),
  }
}

fn algorithm_parameter_value(
  algorithm: &dgm::Algorithm,
  kind: dgm::ParameterIdValues,
) -> Option<&str> {
  algorithm
    .parameter
    .iter()
    .find(|parameter| parameter.r#type == kind)
    .and_then(|parameter| parameter.val.as_deref())
}

fn text_alignment_from_value(value: &str) -> dgm::TextAlignmentValues {
  match value {
    "ctr" => dgm::TextAlignmentValues::Center,
    "r" => dgm::TextAlignmentValues::Right,
    _ => dgm::TextAlignmentValues::Left,
  }
}

fn drawingml_alignment_from_diagram(value: dgm::TextAlignmentValues) -> a::TextAlignmentTypeValues {
  match value {
    dgm::TextAlignmentValues::Center => a::TextAlignmentTypeValues::Center,
    dgm::TextAlignmentValues::Right => a::TextAlignmentTypeValues::Right,
    dgm::TextAlignmentValues::Left => a::TextAlignmentTypeValues::Left,
  }
}

fn auto_text_rotation_from_value(value: &str) -> dgm::AutoTextRotationValues {
  match value {
    "grav" => dgm::AutoTextRotationValues::Gravity,
    "none" => dgm::AutoTextRotationValues::None,
    _ => dgm::AutoTextRotationValues::Upright,
  }
}

fn text_anchor_vertical_from_value(value: &str) -> dgm::TextAnchorVerticalValues {
  match value {
    "t" => dgm::TextAnchorVerticalValues::Top,
    "b" => dgm::TextAnchorVerticalValues::Bottom,
    _ => dgm::TextAnchorVerticalValues::Middle,
  }
}

fn text_anchor_horizontal_center_from_value(value: &str) -> bool {
  matches!(value, "ctr" | "mid")
}

fn child_alignment_from_value(value: &str) -> Option<ChildAlignment> {
  Some(match value {
    "t" => ChildAlignment::Top,
    "b" => ChildAlignment::Bottom,
    "l" => ChildAlignment::Left,
    "r" => ChildAlignment::Right,
    "none" => return None,
    _ => return None,
  })
}

fn axis_alignment_from_value(value: &str) -> AxisAlignment {
  match value {
    "l" | "t" => AxisAlignment::Start,
    "ctr" | "mid" => AxisAlignment::Center,
    "r" | "b" => AxisAlignment::End,
    _ => AxisAlignment::None,
  }
}

fn hierarchy_axis_alignments(
  value: dgm::HierarchyAlignmentValues,
) -> (Option<AxisAlignment>, Option<AxisAlignment>) {
  use AxisAlignment::{Center, End, Start};
  use dgm::HierarchyAlignmentValues::*;
  match value {
    TopLeft | BottomLeft => (Some(Start), None),
    TopRight | BottomRight => (Some(End), None),
    TopCenterChildren | TopCenterDescendants | BottomCenterChild | BottomCenterDescendant => {
      (Some(Center), None)
    }
    LeftTop | RightTop => (None, Some(Start)),
    LeftBottom | RightBottom => (None, Some(End)),
    LeftCenterChild | LeftCenterDescendant | RightCenterChildren | RightCenterDescendants => {
      (None, Some(Center))
    }
  }
}

fn connector_point_set_from_value(value: &str) -> ConnectorPointSet {
  match value {
    "tCtr" => ConnectorPointSet::TopCenter,
    "bCtr" => ConnectorPointSet::BottomCenter,
    "ctr" => ConnectorPointSet::Center,
    "midL" => ConnectorPointSet::MiddleLeft,
    "midR" => ConnectorPointSet::MiddleRight,
    "midL midR" | "midR midL" => ConnectorPointSet::MiddleLeftOrRight,
    "bL" => ConnectorPointSet::BottomLeft,
    "bR" => ConnectorPointSet::BottomRight,
    "tL" => ConnectorPointSet::TopLeft,
    "tR" => ConnectorPointSet::TopRight,
    "radial" => ConnectorPointSet::Radial,
    _ => ConnectorPointSet::Auto,
  }
}

fn connector_point_set_name(value: ConnectorPointSet) -> Option<String> {
  Some(
    match value {
      ConnectorPointSet::Auto => return None,
      ConnectorPointSet::TopCenter => "tCtr",
      ConnectorPointSet::BottomCenter => "bCtr",
      ConnectorPointSet::Center => "ctr",
      ConnectorPointSet::MiddleLeft => "midL",
      ConnectorPointSet::MiddleRight => "midR",
      ConnectorPointSet::MiddleLeftOrRight => "midL midR",
      ConnectorPointSet::BottomLeft => "bL",
      ConnectorPointSet::BottomRight => "bR",
      ConnectorPointSet::TopLeft => "tL",
      ConnectorPointSet::TopRight => "tR",
      ConnectorPointSet::Radial => "radial",
    }
    .to_string(),
  )
}

fn linear_direction_from_value(value: &str) -> LinearDirection {
  match value {
    "fromR" => LinearDirection::Right,
    "fromT" => LinearDirection::Top,
    "fromB" => LinearDirection::Bottom,
    _ => LinearDirection::Left,
  }
}

fn grow_direction_from_value(value: &str) -> GrowDirection {
  match value {
    "tR" => GrowDirection::TopRight,
    "bL" => GrowDirection::BottomLeft,
    "bR" => GrowDirection::BottomRight,
    _ => GrowDirection::TopLeft,
  }
}

fn continue_direction_from_value(value: &str) -> ContinueDirection {
  match value {
    "revDir" => ContinueDirection::ReverseDirection,
    _ => ContinueDirection::SameDirection,
  }
}

fn algorithm_parameter_f32(
  algorithm: &dgm::Algorithm,
  parameter_type: dgm::ParameterIdValues,
) -> Option<f32> {
  algorithm
    .parameter
    .iter()
    .find(|parameter| parameter.r#type == parameter_type)
    .and_then(|parameter| parameter.val.as_deref())
    .and_then(|value| value.parse::<f32>().ok())
}

fn layout_diagram_shape_tree(root: &mut DiagramShapeNode, label_fit: &mut DiagramLabelFit<'_>) {
  assign_diagram_font_sync_groups(root, &[]);
  layout_diagram_shape_node(root, None, &[], &[], None, label_fit, &mut HashMap::new());
  apply_diagram_pyramid_adjustments(root);
  composite::center_customized_descendants(root);
  apply_diagram_position_offsets(root, 0.0, 0.0, root.width, root.height);
  resolve_diagram_connector_targets(root);
}

// Position offsets use the original layout slots and clamp against the
// painted extents. Propagate them to moveWith siblings before connecting
// arrows to their endpoints.
fn apply_diagram_position_offsets(node: &mut DiagramShapeNode, x: f32, y: f32, w: f32, h: f32) {
  if node.children.iter().any(|child| {
    child.position_offset_fraction != (0.0, 0.0) || child.neighbor_offset_fraction != (0.0, 0.0)
  }) {
    let limit = |delta: f32, start: f32, size: f32, canvas: f32| {
      if delta < 0.0 {
        delta.max((-start).min(0.0))
      } else {
        delta.min((canvas - start - size).max(0.0))
      }
    };
    let linear_algorithm = node
      .algorithms
      .iter()
      .rev()
      .find(|algorithm| algorithm.kind == dgm::AlgorithmValues::Linear);
    let offsets: Vec<_> = node
      .children
      .iter()
      .enumerate()
      .map(|(index, child)| {
        let (own_width, own_height) = child.position_reference_size;
        let (neighbor_width, neighbor_height) = linear_algorithm
          .map(|algorithm| linear::neighbor_position_size(node, index, algorithm))
          .unwrap_or(child.position_reference_size);
        let dx = child.position_offset_fraction.0 * own_width
          + child.neighbor_offset_fraction.0 * neighbor_width;
        let dy = child.position_offset_fraction.1 * own_height
          + child.neighbor_offset_fraction.1 * neighbor_height;
        if (dx, dy) == (0.0, 0.0) {
          return (dx, dy);
        }
        let (width, height) = child.visual_size();
        let left = x + child.x + (child.width - width) * 0.5;
        let top = y + child.y + (child.height - height) * 0.5;
        (limit(dx, left, width, w), limit(dy, top, height, h))
      })
      .collect();
    for index in 0..node.children.len() {
      let target = move_with_target(&node.children, index).unwrap_or(index);
      let (dx, dy) = offsets[target];
      node.children[index].x += dx;
      node.children[index].y += dy;
    }
  }
  for child in &mut node.children {
    apply_diagram_position_offsets(child, x + child.x, y + child.y, w, h);
  }
}

fn move_with_target(children: &[DiagramShapeNode], index: usize) -> Option<usize> {
  let name = children[index].move_with.as_deref()?;
  children
    .iter()
    .enumerate()
    .filter(|(_, child)| child.internal_name == name)
    .min_by_key(|(position, _)| index.abs_diff(*position))
    .map(|(position, _)| position)
}

fn apply_diagram_pyramid_adjustments(node: &mut DiagramShapeNode) {
  for child in &mut node.children {
    apply_diagram_pyramid_adjustments(child);
  }
  let Some(algorithm) = node
    .algorithms
    .iter()
    .rev()
    .find(|algorithm| algorithm.kind == dgm::AlgorithmValues::Pyramid)
    .cloned()
  else {
    return;
  };
  let Some(level_name) = algorithm.pyramid_level_node.as_deref() else {
    return;
  };
  let accent_background_name = algorithm.pyramid_accent_background_node.as_deref();
  let accent_text_name = algorithm.pyramid_accent_text_node.as_deref();
  let has_accent = node.children.iter().any(|level| {
    level.children.iter().any(|child| {
      accent_background_name == Some(child.internal_name.as_str())
        || accent_text_name == Some(child.internal_name.as_str())
    })
  });
  let accent_ratio = node
    .constraints
    .iter()
    .chain(&node.direct_constraints)
    .rev()
    .find(|constraint| constraint.target == dgm::ConstraintValues::PyramidAccentRatio)
    .map(|constraint| constraint.value)
    .filter(|value| *value > 0.0)
    .unwrap_or(if has_accent { 0.32 } else { 0.0 })
    .clamp(0.0, 0.8);
  let pyramid_width = node.width * (1.0 - accent_ratio);
  for level in &mut node.children {
    let physical_top = level.y.clamp(0.0, node.height);
    let physical_bottom = (level.y + level.height).clamp(0.0, node.height);
    let level_width =
      (pyramid_width * physical_bottom / node.height.max(f32::EPSILON)).max(level.height * 0.25);
    let level_top_width = pyramid_width * physical_top / node.height.max(f32::EPSILON);
    // DrawingML's trapezoid guide defines x2 as `ss * adj / 100000`,
    // where ss is the shorter side.
    let trapezoid_adjustment =
      (level_width - level_top_width) / (2.0 * level_width.min(level.height).max(f32::EPSILON));
    let pyramid_origin =
      if algorithm.pyramid_accent_position == dgm::PyramidAccentPositionValues::Before {
        node.width - pyramid_width
      } else {
        0.0
      };
    let level_x = pyramid_origin + (pyramid_width - level_width) / 2.0;
    let step_accent =
      algorithm.pyramid_accent_text_margin == dgm::PyramidAccentTextMarginValues::Step;
    for child in &mut level.children {
      let is_level = child.internal_name == level_name
        || child.internal_name.starts_with(&format!("{level_name}Tx"));
      let is_accent = accent_background_name == Some(child.internal_name.as_str())
        || accent_text_name == Some(child.internal_name.as_str());
      if is_level {
        child.x = level_x;
        child.y = 0.0;
        child.width = level_width;
        child.height = level.height;
        set_pyramid_trapezoid_adjustment(child, trapezoid_adjustment);
      } else if is_accent {
        let (accent_x, accent_width) = match algorithm.pyramid_accent_position {
          dgm::PyramidAccentPositionValues::Before => {
            let right = if step_accent { level_x } else { pyramid_origin };
            (0.0, right.max(0.0))
          }
          dgm::PyramidAccentPositionValues::After => {
            let left = if step_accent {
              level_x + level_width
            } else {
              pyramid_origin + pyramid_width
            };
            (left, (node.width - left).max(0.0))
          }
        };
        child.x = accent_x;
        child.y = 0.0;
        child.width = accent_width;
        child.height = level.height;
      }
    }
  }
}

fn set_pyramid_trapezoid_adjustment(node: &mut DiagramShapeNode, adjustment: f32) {
  let adjustment = (adjustment * DRAWINGML_ADJUST_FULL_SCALE as f32).round();
  let set_adjustment = |preset: &mut a::PresetGeometry| {
    if preset.preset != a::ShapeTypeValues::Trapezoid {
      return;
    }
    preset.adjust_value_list = Some(a::AdjustValueList {
      shape_guide: vec![a::ShapeGuide {
        name: "adj".into(),
        formula: format!("val {adjustment}"),
      }],
    });
  };
  if let Some(preset) = node.preset_geometry.as_deref_mut() {
    set_adjustment(preset);
  }
  if let Some(dgm::ShapePropertiesChoice::PresetGeometry(preset)) = node
    .shape_properties
    .as_deref_mut()
    .and_then(|properties| properties.shape_properties_choice1.as_mut())
  {
    set_adjustment(preset);
  }
}

#[derive(Clone)]
struct DiagramFontSyncGroup {
  key: String,
  target: dgm::ConstraintValues,
  for_name: String,
  point_type: Option<dgm::ElementValues>,
}

fn assign_diagram_font_sync_groups(
  node: &mut DiagramShapeNode,
  inherited_groups: &[DiagramFontSyncGroup],
) {
  let target = if node.text_body.uses_secondary_font_size() {
    dgm::ConstraintValues::SecondaryFontSize
  } else {
    dgm::ConstraintValues::PrimaryFontSize
  };
  let find_group = |target, named_only: bool| {
    inherited_groups.iter().rev().find(|group| {
      group.target == target
        && (group.for_name == node.internal_name || (!named_only && group.for_name.is_empty()))
        && group
          .point_type
          .is_none_or(|kind| diagram_element_type_matches(node.data_node_type, kind))
    })
  };
  node.font_sync_group = if let Some(group) = find_group(target, false) {
    Some(group.key.clone())
  } else if target == dgm::ConstraintValues::SecondaryFontSize {
    // A named primary group and one shared by dedicated descendant slots
    // both synchronize the secondary sizes derived from that variable.
    // An explicit secondary equality takes precedence.
    find_group(
      dgm::ConstraintValues::PrimaryFontSize,
      node.text_body.branch_text != DiagramBranchText::Descendants,
    )
    .map(|group| format!("{}:secondary", group.key))
  } else {
    None
  };

  let mut descendant_groups = inherited_groups.to_vec();
  for (index, constraint) in node.direct_constraints.iter().enumerate() {
    if matches!(
      constraint.target,
      dgm::ConstraintValues::PrimaryFontSize | dgm::ConstraintValues::SecondaryFontSize
    ) && constraint.relationship == Some(dgm::ConstraintRelationshipValues::Descendant)
      && constraint.operator == Some(dgm::BoolOperatorValues::Equal)
    {
      descendant_groups.push(DiagramFontSyncGroup {
        key: format!("{}:{index}", node.internal_name),
        target: constraint.target,
        for_name: constraint.for_name.clone(),
        point_type: constraint.point_type,
      });
    }
  }
  let inherited_count = descendant_groups.len();
  for child in &mut node.children {
    for (index, constraint) in node.direct_constraints.iter().enumerate() {
      if matches!(
        constraint.target,
        dgm::ConstraintValues::PrimaryFontSize | dgm::ConstraintValues::SecondaryFontSize
      ) && constraint.relationship == Some(dgm::ConstraintRelationshipValues::Child)
        && constraint.operator == Some(dgm::BoolOperatorValues::Equal)
        && (constraint.for_name.is_empty() || constraint.for_name == child.internal_name)
        && constraint
          .point_type
          .is_none_or(|point_type| diagram_element_type_matches(child.data_node_type, point_type))
      {
        // A selected child owns the requested font variable throughout its
        // text subtree. Primary and secondary variables remain independent.
        descendant_groups.push(DiagramFontSyncGroup {
          key: format!("{}:{index}", node.internal_name),
          target: constraint.target,
          for_name: String::new(),
          point_type: None,
        });
      }
    }
    assign_diagram_font_sync_groups(child, &descendant_groups);
    descendant_groups.truncate(inherited_count);
  }
}

fn apply_direct_node_size_constraints(node: &mut DiagramShapeNode) {
  if node.size_constraints_applied {
    return;
  }
  let original_width = node.width;
  let original_height = node.height;
  let mut width = original_width;
  let mut height = original_height;

  for constraint in &node.direct_constraints {
    if !matches!(
      constraint.target,
      dgm::ConstraintValues::Width | dgm::ConstraintValues::Height
    ) || (node.linear_connector_slot && constraint.target == dgm::ConstraintValues::Width)
      || !constraint
        .relationship
        .is_none_or(|relationship| relationship == dgm::ConstraintRelationshipValues::_Self)
      || (!constraint.for_name.is_empty() && constraint.for_name != node.internal_name)
      || (!constraint.ref_for_name.is_empty() && constraint.ref_for_name != node.internal_name)
      || constraint
        .point_type
        .is_some_and(|point_type| !diagram_element_type_matches(node.data_node_type, point_type))
    {
      continue;
    }

    let reference = match constraint.reference {
      dgm::ConstraintValues::Width => width,
      dgm::ConstraintValues::Height => height,
      dgm::ConstraintValues::None if constraint.has_value => constraint_value_points(constraint),
      _ => continue,
    };
    let desired = if constraint.reference == dgm::ConstraintValues::None {
      reference
    } else {
      reference * constraint.factor
    };
    if !desired.is_finite() || desired < 0.0 {
      continue;
    }

    let current = match constraint.target {
      dgm::ConstraintValues::Width => width,
      dgm::ConstraintValues::Height => height,
      _ => unreachable!("filtered to diagram size constraints"),
    };
    let constrained = match constraint.operator.unwrap_or_default() {
      dgm::BoolOperatorValues::None | dgm::BoolOperatorValues::Equal => desired,
      dgm::BoolOperatorValues::GreaterThanOrEqualTo => current.max(desired),
      dgm::BoolOperatorValues::LessThanOrEqualTo => current.min(desired),
    };
    match constraint.target {
      dgm::ConstraintValues::Width => width = constrained,
      dgm::ConstraintValues::Height => height = constrained,
      _ => unreachable!("filtered to diagram size constraints"),
    }
  }

  // The parent algorithm has already assigned this node's slot. Applying a
  // self width/height constraint changes the extent around that slot's center,
  // matching DrawingML's shape-centered layout model.
  node.resize_about_center(width, height);
}

fn layout_diagram_shape_node(
  node: &mut DiagramShapeNode,
  parent_algorithm: Option<dgm::AlgorithmValues>,
  inherited_constraints: &[DiagramConstraint],
  inherited_rules: &[DiagramRule],
  inherited_vertical_alignment: Option<dgm::TextAnchorVerticalValues>,
  label_fit: &mut DiagramLabelFit<'_>,
  sibling_font_heights: &mut HashMap<String, font_height::Layout>,
) {
  if !node.shape_local_extents
    && (node.outer_linear_size.iter().any(Option::is_some)
      || (parent_algorithm == Some(dgm::AlgorithmValues::Linear)
        && node.draws_geometry()
        && !node.is_connector))
    && node.children.is_empty()
    && (node.shape_rotation_deg.abs() % 180.0 - 90.0).abs() < 0.001
  {
    // The linear allocator aligns the visual slot before the preset is
    // rotated. Keep its center when switching to the local geometry frame.
    node.resize_about_center(node.height, node.width);
    node.shape_local_extents = true;
  }
  let (mut scale_x, mut scale_y) = node.custom_scale;
  if node.shape_local_extents && shape_rotation_degrees(node).rem_euclid(180.0) == 90.0 {
    // The presentation scale is in the visual slot axes. The preset uses
    // swapped geometry axes after a quarter turn.
    std::mem::swap(&mut scale_x, &mut scale_y);
  }
  let assigned_height = node.height * scale_y;
  apply_direct_node_size_constraints(node);
  if parent_algorithm == Some(dgm::AlgorithmValues::Linear)
    || node.position_offset_fraction != (0.0, 0.0)
    || node.neighbor_offset_fraction != (0.0, 0.0)
  {
    node.position_reference_size = node.visual_size();
  }
  // Presentation customizations resize about the constraint-selected center.
  // Apply before the text algorithm so wrapping sees the customized frame.
  let width = node.width * scale_x;
  let height = node.height * scale_y;
  node.resize_about_center(width, height);
  let mut constraints = inherited_constraints.to_vec();
  constraints.extend(node.constraints.clone());
  let mut rules = inherited_rules.to_vec();
  rules.extend(node.rules.clone());
  let vertical_alignment = node
    .algorithms
    .iter()
    .rev()
    .find_map(|algorithm| algorithm.text_anchor_vertical)
    .or(inherited_vertical_alignment);
  for algorithm in node.algorithms.clone() {
    layout_shape_children(
      node,
      algorithm,
      &constraints,
      &rules,
      vertical_alignment,
      &mut DiagramLayoutMeasurements {
        assigned_height,
        parent_algorithm,
        sibling_font_heights,
        label_fit,
      },
    );
  }
  let placement = node.algorithms.iter().rev().find(|algorithm| {
    !matches!(
      algorithm.kind,
      dgm::AlgorithmValues::Text | dgm::AlgorithmValues::Space | dgm::AlgorithmValues::Connector
    )
  });
  if placement.is_some_and(|algorithm| algorithm.kind == dgm::AlgorithmValues::Composite)
    && parent_algorithm.is_none_or(|kind| {
      matches!(
        kind,
        dgm::AlgorithmValues::Composite | dgm::AlgorithmValues::Linear
      )
    })
  {
    // The containing layout measures and aligns the visual slots first.
    // Text and paint then consume each leaf in its local geometry axes.
    for child in &mut node.children {
      if child.children.is_empty() && child.draws_geometry() && !child.is_connector {
        let (width, height) =
          composite::rotated_size(child.width, child.height, shape_rotation_degrees(child));
        if width != child.width || height != child.height {
          child.resize_about_center(width, height);
          child.size_constraints_applied = true;
          child.shape_local_extents = true;
        }
      }
    }
  }
  let parent_algorithm = placement.map(|algorithm| algorithm.kind);
  let mut font_heights = HashMap::new();
  for child in &mut node.children {
    layout_diagram_shape_node(
      child,
      parent_algorithm,
      &constraints,
      &rules,
      vertical_alignment,
      label_fit,
      &mut font_heights,
    );
  }
  if let Some(algorithm) =
    placement.filter(|algorithm| algorithm.kind == dgm::AlgorithmValues::Linear)
    && !node.linear_children_placed
  {
    linear::align_nested_rows(&mut node.children, node.width, algorithm);
  }
  font_height::limit_placed_labels(
    node,
    parent_algorithm == Some(dgm::AlgorithmValues::Linear),
    label_fit,
  );
}

fn layout_shape_children(
  node: &mut DiagramShapeNode,
  algorithm: LayoutAlgorithm,
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
  inherited_vertical_alignment: Option<dgm::TextAnchorVerticalValues>,
  measurements: &mut DiagramLayoutMeasurements<'_, '_>,
) {
  node.children.retain(|child| {
    matches!(
      algorithm.kind,
      dgm::AlgorithmValues::Linear | dgm::AlgorithmValues::Snake
    ) || !child.is_empty_group()
      || (algorithm.kind == dgm::AlgorithmValues::Composite
        && child.has_spatial_constraint(constraints))
  });
  let mut linear_bounds = None;
  let mut vertical_alignment = algorithm.vertical_alignment;
  match algorithm.kind {
    dgm::AlgorithmValues::Composite => {
      let centered = composite_layout_tree(
        node,
        algorithm.clone(),
        constraints,
        rules,
        Some(measurements),
      );
      if centered && vertical_alignment == Some(AxisAlignment::Center) {
        vertical_alignment = None;
      }
    }
    dgm::AlgorithmValues::Linear => {
      if node.linear_children_placed
        || linear_nested::fit(node, &algorithm, constraints, rules, measurements.label_fit)
          .is_some()
      {
        return;
      }
      linear_bounds = linear_layout_tree(
        node,
        algorithm.clone(),
        constraints,
        rules,
        measurements.label_fit,
      );
    }
    dgm::AlgorithmValues::Cycle => cycle_layout_tree(
      node,
      algorithm.clone(),
      constraints,
      rules,
      measurements.label_fit,
    ),
    dgm::AlgorithmValues::HierarchyRoot | dgm::AlgorithmValues::HierarchyChild => {
      if node.hierarchy_children_placed
        || (algorithm.kind == dgm::AlgorithmValues::HierarchyChild
          && hierarchy::fit(node, constraints, measurements.label_fit))
      {
        // The fitter has already centered the occupied extent. The
        // algorithm's child alignment cannot reposition its fitted branches.
        return;
      }
      hierarchy_layout_tree(node, algorithm.clone(), constraints)
    }
    dgm::AlgorithmValues::Snake => snake_layout_tree(node, algorithm.clone(), constraints),
    dgm::AlgorithmValues::Text => apply_text_algorithm(
      node,
      algorithm.clone(),
      constraints,
      rules,
      inherited_vertical_alignment,
    ),
    dgm::AlgorithmValues::Space => {
      // ECMA-376 §21.4.7.1 assigns `sp` only spacing/no-op layout duties;
      // text layout belongs to `tx`. LibreOffice's DiagramLayoutAtom::layoutShape
      // likewise clears the `sp` shape text before the `tx` atom lays it out.
      node.text_body = DiagramTextBody::default();
    }
    dgm::AlgorithmValues::Connector => connector_layout_tree(node, algorithm.clone(), constraints),
    dgm::AlgorithmValues::Pyramid => pyramid_layout_tree(node, algorithm.clone()),
  }
  align_children_in_parent(
    node,
    algorithm.horizontal_alignment.or_else(|| {
      ((algorithm.kind == dgm::AlgorithmValues::Composite
        && measurements.parent_algorithm.is_none())
        || (algorithm.kind == dgm::AlgorithmValues::Linear
          && matches!(
            algorithm.linear_direction,
            LinearDirection::Left | LinearDirection::Right
          )))
      .then_some(AxisAlignment::Center)
    }),
    vertical_alignment.or_else(|| {
      (algorithm.kind == dgm::AlgorithmValues::Linear
        && matches!(
          algorithm.linear_direction,
          LinearDirection::Top | LinearDirection::Bottom
        ))
      .then_some(AxisAlignment::Center)
    }),
    None,
    linear_bounds,
  );
}

// Format the label in design coordinates before its containing algorithm fits
// the drawing. The host measures exactly the paragraph, insets and font that
// will later be painted. Printed font floors only apply after canvas fitting.
fn design_label(
  node: &DiagramShapeNode,
  alg: &LayoutAlgorithm,
  size: (f32, f32),
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
) -> Option<DiagramShape> {
  if node.text_body.is_empty() {
    return None;
  }
  let mut probe = node.clone();
  (probe.width, probe.height) = size;
  apply_text_algorithm(&mut probe, alg.clone(), constraints, rules, None);
  if !probe.text_body.auto_fit {
    return None;
  }
  let mut label = diagram_shape(&probe, 0.0, 0.0);
  label.minimum_font_size_pt = None;
  Some(label)
}

fn apply_text_algorithm(
  node: &mut DiagramShapeNode,
  algorithm: LayoutAlgorithm,
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
  inherited_vertical_alignment: Option<dgm::TextAnchorVerticalValues>,
) {
  if algorithm.text_direction == dgm::TextDirectionValues::FromBottom {
    node.text_body.paragraphs.reverse();
  }
  if algorithm.text_block_direction == dgm::TextBlockDirectionValues::Vertical {
    node
      .text_body
      .body_properties
      .get_or_insert_with(|| Box::new(a::BodyProperties::default()))
      .vertical = Some(a::TextVerticalValues::Vertical);
  }
  let has_child_text = node.text_body.has_child_text();
  let anchor_child_text = has_child_text
    || (node.text_body.descendant_text
      && node.text_body.branch_text == DiagramBranchText::Descendants);
  let right_to_left = node.text_body.is_right_to_left();
  let has_direct_font_size = node.text_body.has_direct_font_size();
  let font_constraint = |target| {
    constraints.iter().rev().find(|constraint| {
      constraint.target == target
        // A relative cap is evaluated after its referenced label fits. The
        // preferred font still supplies the primary and secondary trial sizes.
        && !font_height::is_font_limit(constraint)
        && (constraint.for_name.is_empty() || constraint.for_name == node.internal_name)
        && constraint
          .point_type
          .is_none_or(|point_type| diagram_element_type_matches(node.data_node_type, point_type))
    })
  };
  let font_size = node
    .resolved_layout_fonts
    .map(|(primary, _)| primary)
    .or_else(|| {
      font_constraint(dgm::ConstraintValues::PrimaryFontSize).and_then(|constraint| {
        if let Some(size) = font_height::preferred_primary_font_size(constraint, constraints) {
          Some(size)
        } else if constraint.reference == dgm::ConstraintValues::SecondaryFontSize {
          font_constraint(dgm::ConstraintValues::SecondaryFontSize)
            .map(|secondary| secondary.value * constraint.factor)
            .filter(|value| *value > 0.0)
        } else {
          None
        }
      })
    });
  if let Some(font_size) = font_size {
    node.font_size_pt = Some(font_size);
  }
  // ECMA-376 Part 1 §21.4.2.24 defines a primFontSz rule value as the
  // lower limit used while the tx algorithm shrinks text to fit.
  let minimum_font_target = if node.text_body.uses_secondary_font_size() {
    dgm::ConstraintValues::SecondaryFontSize
  } else {
    dgm::ConstraintValues::PrimaryFontSize
  };
  node.minimum_font_size_pt = rules
    .iter()
    .rev()
    .find(|rule| {
      rule.target == minimum_font_target
        && (rule.for_name.is_empty() || rule.for_name == node.internal_name)
        && rule
          .point_type
          .is_none_or(|point_type| diagram_element_type_matches(node.data_node_type, point_type))
    })
    .map(|rule| rule.value)
    .filter(|value| *value > 0.0);
  let secondary = node
    .resolved_layout_fonts
    .map(|(_, secondary)| secondary)
    .unwrap_or_else(
      || match font_constraint(dgm::ConstraintValues::SecondaryFontSize) {
        Some(c) if c.value > 0.0 => SecondaryFontSize::Points(c.value),
        Some(c) if c.reference == dgm::ConstraintValues::PrimaryFontSize && c.factor > 0.0 => {
          SecondaryFontSize::Relative(c.factor)
        }
        _ => SecondaryFontSize::default(),
      },
    );
  node.text_body.layout_font_fixed = node.resolved_layout_fonts.is_some();
  node.text_body.apply_text_margins(
    node.width,
    node.height,
    font_size.or(node.font_size_pt),
    secondary,
    node.data_node_type,
    constraints,
  );
  node
    .text_body
    .enable_auto_fit_if_default_text(has_direct_font_size);
  let shape_rotation = shape_rotation_degrees(node);
  node.text_rotation_deg = shape_rotation
    + text_pre_rotation_degrees(
      node
        .algorithms
        .iter()
        .rev()
        .find_map(|algorithm| algorithm.auto_text_rotation)
        .unwrap_or(dgm::AutoTextRotationValues::Upright),
      shape_rotation,
    );
  node.text_body.set_default_vertical_anchor(
    match node
      .algorithms
      .iter()
      .rev()
      .find_map(|algorithm| {
        if anchor_child_text {
          algorithm.text_anchor_vertical_with_children
        } else {
          algorithm.text_anchor_vertical
        }
      })
      .or(if anchor_child_text {
        None
      } else {
        inherited_vertical_alignment
      })
      // MS-OI29500 §21.4.7.49 defines separate defaults: child text is
      // top-anchored, parent text is centered. A descendant-only list can
      // contain child text at a single outline level. An independent label
      // can select a single descendant as its own subject.
      .unwrap_or(if anchor_child_text {
        dgm::TextAnchorVerticalValues::Top
      } else {
        dgm::TextAnchorVerticalValues::Middle
      }) {
      dgm::TextAnchorVerticalValues::Top => a::TextAnchoringTypeValues::Top,
      dgm::TextAnchorVerticalValues::Bottom => a::TextAnchoringTypeValues::Bottom,
      dgm::TextAnchorVerticalValues::Middle => a::TextAnchoringTypeValues::Center,
    },
  );
  if let Some(centered) = node.algorithms.iter().rev().find_map(|algorithm| {
    has_child_text
      .then_some(algorithm.text_anchor_horizontal_with_children_center)
      .flatten()
      .or(algorithm.text_anchor_horizontal_center)
  }) {
    node.text_body.set_horizontal_anchor_center(centered);
  }
  node.text_body.apply_algorithm_spacing(&algorithm);
  let start_bullets_at_level = node
    .algorithms
    .last()
    .map_or(2, |algorithm| algorithm.start_bullets_at_level);
  let descendant_bullets =
    node.text_body.branch_text == DiagramBranchText::Descendants && start_bullets_at_level == 1;
  let alignment = node
    .algorithms
    .iter()
    .rev()
    .find_map(|algorithm| {
      let directional = match (has_child_text || descendant_bullets, right_to_left) {
        (true, true) => algorithm.shape_text_right_to_left_alignment_with_children,
        (true, false) => algorithm.shape_text_left_to_right_alignment_with_children,
        (false, true) => algorithm.parent_text_right_to_left_alignment,
        (false, false) => algorithm.parent_text_left_to_right_alignment,
      };
      directional.or(algorithm.text_alignment)
    })
    .map(drawingml_alignment_from_diagram)
    .or_else(|| {
      // MS-OI29500 §21.4.7.49 gives child text a direction-specific default.
      descendant_bullets.then_some(if right_to_left {
        a::TextAlignmentTypeValues::Right
      } else {
        a::TextAlignmentTypeValues::Left
      })
    });
  node
    .text_body
    .apply_text_algorithm_paragraph_rules(start_bullets_at_level, alignment);
  if let Some(primary_font_size) = font_size {
    let secondary_font_size = match secondary {
      SecondaryFontSize::Points(size) => size,
      SecondaryFontSize::Relative(scale) if node.text_body.layout_font_fixed => {
        (primary_font_size * scale).round()
      }
      SecondaryFontSize::Relative(scale) => primary_font_size * scale,
    };
    node
      .text_body
      .apply_font_sizes(primary_font_size, secondary_font_size);
  }
}

fn points_to_emu(value: f32) -> i32 {
  (value * 12_700.0).round() as i32
}

fn diagram_layout_preset_geometry(shape: &dgm::Shape) -> Option<Box<a::PresetGeometry>> {
  let preset = shape.r#type.as_deref()?.parse().ok()?;
  let mut adjustments = shape
    .adjust_list
    .as_ref()
    .map(|list| list.adjust.clone())
    .unwrap_or_default();
  adjustments.sort_by_key(|adjustment| adjustment.index);
  let adjust_value_list = (!adjustments.is_empty()).then(|| a::AdjustValueList {
    shape_guide: adjustments
      .into_iter()
      .filter_map(|adjustment| {
        drawingml_preset_data::normalized_adjustment(
          preset,
          adjustment.index as usize,
          adjustment.val,
        )
      })
      .collect(),
  });
  Some(Box::new(a::PresetGeometry {
    xmlns: Vec::new(),
    preset,
    adjust_value_list,
  }))
}

fn shape_rotation_degrees(node: &DiagramShapeNode) -> f32 {
  node.shape_rotation_deg
    + node
      .shape_properties
      .as_deref()
      .and_then(|properties| properties.transform2_d.as_deref())
      .and_then(|transform| transform.rotation)
      .map(|rotation| rotation as f32 / 60_000.0)
      .unwrap_or_default()
}

fn text_pre_rotation_degrees(
  auto_text_rotation: dgm::AutoTextRotationValues,
  shape_rotation: f32,
) -> f32 {
  let mut normalized = shape_rotation;
  while normalized < 0.0 {
    normalized += 360.0;
  }
  while normalized > 360.0 {
    normalized -= 360.0;
  }
  match auto_text_rotation {
    dgm::AutoTextRotationValues::Upright => {
      if normalized >= 315.0 {
        0.0
      } else if normalized > 225.0 {
        -270.0
      } else if normalized >= 135.0 {
        -180.0
      } else if normalized > 45.0 {
        -90.0
      } else {
        0.0
      }
    }
    dgm::AutoTextRotationValues::Gravity if normalized > 90.0 && normalized < 270.0 => -180.0,
    dgm::AutoTextRotationValues::Gravity | dgm::AutoTextRotationValues::None => 0.0,
  }
}

impl DiagramShapeNode {
  fn resize_about_center(&mut self, width: f32, height: f32) {
    let dx = (self.width - width) * 0.5;
    let dy = (self.height - height) * 0.5;
    self.x += dx;
    self.y += dy;
    self.width = width;
    self.height = height;
    for point in [
      &mut self.connector_start_override,
      &mut self.connector_end_override,
    ]
    .into_iter()
    .flatten()
    {
      point.0 -= dx;
      point.1 -= dy;
    }
  }

  fn custom_scale_along(&self, horizontal: bool) -> f32 {
    if horizontal {
      self.custom_scale.0
    } else {
      self.custom_scale.1
    }
  }

  fn customized_slot_scale(&self, horizontal: bool) -> f32 {
    let own_scale = self.custom_scale_along(horizontal);
    let mut descendant_scale = 1.0_f32;
    if self
      .algorithms
      .iter()
      .any(|algorithm| algorithm.kind == dgm::AlgorithmValues::Composite)
    {
      let dimension = if horizontal {
        dgm::ConstraintValues::Width
      } else {
        dgm::ConstraintValues::Height
      };
      for child in &self.children {
        // A full-axis composite child shares the parent's scalable extent.
        // Its customized width/height therefore participates in linear fit.
        // Cross-axis references (e.g. circle.w=circle.h) retain their own
        // size; they must not become another multiplier on the text slot.
        let shares_extent = self.constraints.iter().any(|constraint| {
          constraint.for_name == child.internal_name
            && constraint.target == dimension
            && constraint.reference == dimension
            && constraint.ref_for_name.is_empty()
            && constraint.factor == 1.0
            && constraint
              .reference_relationship
              .is_none_or(|relationship| relationship == dgm::ConstraintRelationshipValues::_Self)
            && constraint.operator.is_none_or(|operator| {
              matches!(
                operator,
                dgm::BoolOperatorValues::None | dgm::BoolOperatorValues::Equal
              )
            })
        });
        if shares_extent {
          descendant_scale = descendant_scale.max(child.customized_slot_scale(horizontal));
        }
      }
    }
    // Shrinking a customized child leaves the original algorithm slot in
    // place, as do the unmodified/invisible siblings in a composite.
    (own_scale * descendant_scale).max(1.0)
  }

  fn is_empty_group(&self) -> bool {
    self.text_body.is_empty() && self.children.is_empty() && !self.has_geometry
  }

  fn has_spatial_constraint(&self, constraints: &[DiagramConstraint]) -> bool {
    constraints.iter().any(|constraint| {
      constraint.for_name == self.internal_name
        && matches!(
          constraint.target,
          dgm::ConstraintValues::Width
            | dgm::ConstraintValues::Height
            | dgm::ConstraintValues::Left
            | dgm::ConstraintValues::Right
            | dgm::ConstraintValues::Top
            | dgm::ConstraintValues::Bottom
            | dgm::ConstraintValues::CenterHeight
            | dgm::ConstraintValues::CenterWidth
        )
    })
  }
}

fn collect_matching_diagram_descendant_names(
  node: &DiagramShapeNode,
  point_type: Option<dgm::ElementValues>,
  names: &mut Vec<String>,
) {
  for child in &node.children {
    if point_type
      .is_none_or(|point_type| diagram_element_type_matches(child.data_node_type, point_type))
    {
      names.push(child.internal_name.clone());
    }
    collect_matching_diagram_descendant_names(child, point_type, names);
  }
}

fn diagram_descendant_by_name<'a>(
  node: &'a DiagramShapeNode,
  name: &str,
) -> Option<&'a DiagramShapeNode> {
  node.children.iter().find_map(|child| {
    (child.internal_name == name)
      .then_some(child)
      .or_else(|| diagram_descendant_by_name(child, name))
  })
}

fn constraint_reference_name(
  node: &DiagramShapeNode,
  constraint: &DiagramConstraint,
  target_name: Option<&str>,
) -> Option<String> {
  if !constraint.ref_for_name.is_empty() {
    return Some(constraint.ref_for_name.clone());
  }
  let reference_matches = |candidate: &DiagramShapeNode| {
    constraint
      .reference_point_type
      .is_none_or(|point_type| diagram_element_type_matches(candidate.data_node_type, point_type))
  };
  match constraint
    .reference_relationship
    .unwrap_or(dgm::ConstraintRelationshipValues::_Self)
  {
    dgm::ConstraintRelationshipValues::_Self => constraint
      .reference_point_type
      .is_none_or(|point_type| diagram_element_type_matches(node.data_node_type, point_type))
      .then(String::new),
    dgm::ConstraintRelationshipValues::Child => node
      .children
      .iter()
      .filter(|child| reference_matches(child))
      // Empty spacing atoms can share presAssocID with a drawn transition.
      // refPtType names the transition's presentation size, including when a
      // spacer itself is the target of the constraint.
      .min_by_key(|child| {
        (
          constraint.reference_point_type.is_some() && is_pure_sibling_space(child),
          Some(child.internal_name.as_str()) != target_name,
        )
      })
      .map(|child| child.internal_name.clone()),
    dgm::ConstraintRelationshipValues::Descendant => target_name
      .and_then(|target_name| diagram_descendant_by_name(node, target_name))
      .filter(|child| reference_matches(child))
      .or_else(|| {
        let mut stack: Vec<_> = node.children.iter().collect();
        let mut found = None;
        while let Some(candidate) = stack.pop() {
          if reference_matches(candidate) {
            found = Some(candidate);
            break;
          }
          stack.extend(candidate.children.iter());
        }
        found
      })
      .map(|child| child.internal_name.clone()),
  }
}

fn expand_constraints_for_children(
  node: &DiagramShapeNode,
  constraints: &[DiagramConstraint],
) -> Vec<DiagramConstraint> {
  let mut expanded = Vec::new();
  for constraint in constraints {
    let relationship = constraint
      .relationship
      .unwrap_or(dgm::ConstraintRelationshipValues::_Self);
    let mut target_names = if !constraint.for_name.is_empty() {
      vec![constraint.for_name.clone()]
    } else {
      match relationship {
        dgm::ConstraintRelationshipValues::_Self => Vec::new(),
        dgm::ConstraintRelationshipValues::Child => node
          .children
          .iter()
          .filter(|child| {
            constraint.point_type.is_none_or(|point_type| {
              diagram_element_type_matches(child.data_node_type, point_type)
            })
          })
          .map(|child| child.internal_name.clone())
          .collect(),
        dgm::ConstraintRelationshipValues::Descendant => {
          let mut names = Vec::new();
          collect_matching_diagram_descendant_names(node, constraint.point_type, &mut names);
          names
        }
      }
    };
    target_names.sort();
    target_names.dedup();
    if target_names.is_empty() {
      // A child/descendant selector that has no match in this layout scope is
      // inapplicable.  Keeping its empty `forName` would retarget it to the
      // current canvas: a `sibTrans` width of 0.1, for example, would then
      // shrink the parent on every solver pass.
      if relationship != dgm::ConstraintRelationshipValues::_Self {
        continue;
      }
      let mut constraint = constraint.clone();
      if let Some(reference_name) = constraint_reference_name(node, &constraint, None) {
        constraint.ref_for_name = reference_name;
      }
      expanded.push(constraint);
      continue;
    }
    for target_name in target_names {
      let mut constraint = constraint.clone();
      constraint.for_name = target_name.clone();
      if let Some(reference_name) =
        constraint_reference_name(node, &constraint, Some(target_name.as_str()))
      {
        constraint.ref_for_name = reference_name;
      }
      expanded.push(constraint);
    }
  }
  expanded
}

fn direct_constraint_applies_to_node(
  constraint: &DiagramConstraint,
  node: &DiagramShapeNode,
) -> bool {
  constraint
    .relationship
    .is_none_or(|relationship| relationship == dgm::ConstraintRelationshipValues::_Self)
    && (constraint.for_name.is_empty() || constraint.for_name == node.internal_name)
    && constraint
      .point_type
      .is_none_or(|point_type| diagram_element_type_matches(node.data_node_type, point_type))
}

fn child_rule_factor(
  rules: &[DiagramRule],
  axis: dgm::ConstraintValues,
  child: &DiagramShapeNode,
) -> Option<f32> {
  rules.iter().find_map(|rule| {
    (rule.target == axis
      && rule.for_name == child.internal_name
      && rule
        .point_type
        .is_none_or(|ty| diagram_element_type_matches(child.data_node_type, ty)))
    .then_some(rule.child_factor)
    .flatten()
  })
}

fn is_font_height_constraint(constraint: &DiagramConstraint) -> bool {
  use dgm::ConstraintValues as C;
  constraint.target == C::Height
    && matches!(
      constraint.reference,
      C::PrimaryFontSize | C::SecondaryFontSize
    )
}

fn fit_composite_font_height(
  child: &DiagramShapeNode,
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
  preferred: f32,
  available: f32,
) -> Option<f32> {
  use dgm::ConstraintValues as C;

  const EMU_PT: f32 = 1.0 / 12_700.0;
  if preferred - available <= EMU_PT
    || !child.rules.iter().any(|rule| {
      rule.target == C::Height
        && rule.value.is_infinite()
        && (rule.for_name.is_empty() || rule.for_name == child.internal_name)
    })
  {
    return None;
  }
  let bound = constraints.iter().rev().find(|constraint| {
    constraint.for_name == child.internal_name
      && constraint.target == C::Height
      && (constraint.reference != C::None || constraint.has_value)
  })?;
  if !is_font_height_constraint(bound)
    || !bound.factor.is_finite()
    || bound.factor <= 0.0
    || !matches!(
      bound.operator.unwrap_or_default(),
      dgm::BoolOperatorValues::None | dgm::BoolOperatorValues::Equal
    )
  {
    return None;
  }
  let rule = rules.iter().rev().find(|rule| {
    rule.target == bound.reference
      && (rule.for_name.is_empty() || rule.for_name == bound.ref_for_name)
      && rule.point_type.is_none()
      && rule.value.is_finite()
  })?;
  // Office reduces the design font size to an integral number of points.
  // The same scale keeps the dependent geometry on its millimetre step.
  let points_per_step = millimeters_to_points(bound.factor);
  let font_points = ((available + EMU_PT) / points_per_step).floor();
  (font_points >= rule.value.round()).then(|| millimeters_to_points(font_points * bound.factor))
}

/// Fits a composite child in 32 equal intervals between its preferred size
/// factor and its rule factor, as in Word's composite layout.
fn fit_composite_child_extent(
  child: &DiagramShapeNode,
  rules: &[DiagramRule],
  constraints: &[DiagramConstraint],
  axis: dgm::ConstraintValues,
  preferred: f32,
  available: f32,
) -> f32 {
  const EMU_PT: f32 = 1.0 / 12_700.0;
  let available = available.max(0.0);
  // Coordinates go back to integral EMUs. An f32 rounding residue at
  // an exact boundary must not consume an entire relaxation step.
  if preferred - available <= EMU_PT {
    return preferred.max(0.0);
  }
  let Some(bound) = constraints.iter().rev().find(|c| {
    c.target == axis
      && c.for_name == child.internal_name
      && c.ref_for_name.is_empty()
      && c.reference == axis
      && c.factor > 0.0
      && matches!(
        c.operator.unwrap_or_default(),
        dgm::BoolOperatorValues::None | dgm::BoolOperatorValues::Equal
      )
  }) else {
    return available;
  };
  let minimum_factor = child_rule_factor(rules, axis, child);
  let Some(factor) = minimum_factor else {
    // With no relaxation rule, a child anchored to its sibling retains
    // its authored extent. Its parent can fit the complete arrangement.
    let start = if axis == dgm::ConstraintValues::Width {
      dgm::ConstraintValues::Left
    } else {
      dgm::ConstraintValues::Top
    };
    let sibling_anchor = constraints.iter().any(|c| {
      c.for_name == child.internal_name
        && c.target == start
        && !c.ref_for_name.is_empty()
        && c.ref_for_name != child.internal_name
    });
    return if sibling_anchor { preferred } else { available };
  };
  let minimum = preferred * (factor / bound.factor);
  if minimum < 0.0 || minimum > available || minimum >= preferred {
    return available;
  }
  let step = (preferred - minimum) / 32.0;
  let steps = ((preferred - available - EMU_PT) / step).ceil();
  (preferred - steps * step).max(minimum)
}

fn composite_layout_tree(
  node: &mut DiagramShapeNode,
  algorithm: LayoutAlgorithm,
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
  measurements: Option<&mut DiagramLayoutMeasurements<'_, '_>>,
) -> bool {
  use dgm::ConstraintValues as C;

  let mut constraints = expand_constraints_for_children(node, constraints);
  if constraints.iter().any(is_font_height_constraint) {
    for child in &mut node.children {
      let is_inherited_height = |constraint: &DiagramConstraint| {
        constraint.for_name == child.internal_name
          && is_font_height_constraint(constraint)
          && constraint.relationship == Some(dgm::ConstraintRelationshipValues::Descendant)
      };
      let has_height_group = constraints.iter().any(|constraint| {
        constraint.for_name == child.internal_name
          && constraint.target == C::Height
          && constraint.reference == C::None
          && !constraint.has_value
          && constraint.operator == Some(dgm::BoolOperatorValues::Equal)
      });
      if !has_height_group || !constraints.iter().any(is_inherited_height) {
        continue;
      }
      let owns_height = |constraint: &DiagramConstraint| {
        constraint.target == C::Height
          && constraint.for_name.is_empty()
          && constraint
            .relationship
            .is_none_or(|relation| relation == dgm::ConstraintRelationshipValues::_Self)
          && constraint
            .point_type
            .is_none_or(|ty| diagram_element_type_matches(child.data_node_type, ty))
      };
      // A dimension declared on the child takes its group's transferred value.
      // Keep local proportional limits for the child algorithm to apply.
      if child.direct_constraints.iter().any(owns_height) {
        child.direct_constraints.retain(|constraint| {
          !(owns_height(constraint)
            && constraint.reference == C::None
            && matches!(
              constraint.operator.unwrap_or_default(),
              dgm::BoolOperatorValues::None | dgm::BoolOperatorValues::Equal
            ))
        });
      } else {
        constraints.retain(|constraint| !is_inherited_height(constraint));
      }
    }
  }
  let fit_canvas = measurements
    .as_deref()
    .is_none_or(DiagramLayoutMeasurements::owns_composite_frame);
  let fit_by_parent = node.composite_anchor_scale.is_some();
  let ratio = algorithm
    .aspect_ratio
    .filter(|&ratio| ratio.is_finite() && ratio > 0.0 && (fit_canvas || ratio == 1.0));
  let fit_root_width = ratio.is_none()
    && algorithm.horizontal_alignment != Some(AxisAlignment::None)
    && measurements
      .as_deref()
      .is_some_and(|measurements| measurements.parent_algorithm.is_none());
  let (mut parent_width, mut parent_height) = composite::fit_aspect(node.width, node.height, ratio);
  for child in &node.children {
    for direct in &child.direct_constraints {
      if !direct_constraint_applies_to_node(direct, child) {
        continue;
      }
      let mut direct = direct.clone();
      if direct.for_name.is_empty() {
        direct.for_name.clone_from(&child.internal_name);
      }
      if direct.ref_for_name.is_empty() && direct.reference != dgm::ConstraintValues::None {
        direct.ref_for_name.clone_from(&child.internal_name);
      }
      constraints.push(direct);
    }
  }
  let mut properties = composite::properties(node, (parent_width, parent_height), &constraints);
  solve_layout_constraints(&constraints, &mut properties);
  if fit_canvas && ratio.is_some() {
    let scale = composite::scale_to_fit(node, &properties, (parent_width, parent_height));
    if scale < 1.0 {
      parent_width *= scale;
      parent_height *= scale;
      properties = composite::properties(node, (parent_width, parent_height), &constraints);
      solve_layout_constraints(&constraints, &mut properties);
    }
  }
  let parent_x_offset = (node.width - parent_width) / 2.0;
  let parent_y_offset = if fit_canvas {
    (node.height - parent_height) / 2.0
  } else {
    0.0
  };
  let font_heights = measurements.and_then(|measurements| {
    font_height::layout(node, &mut constraints, rules, &mut properties, measurements)
  });
  if font_heights.is_some() {
    solve_layout_constraints(&constraints, &mut properties);
  }
  // A size constraint declared on the composite reads its canvas even if
  // its target is placed later by a nested row or column.
  let descendant_sizes: Vec<_> = node
    .direct_constraints
    .iter()
    .filter(|constraint| {
      use dgm::ConstraintRelationshipValues as Scope;
      constraint.relationship == Some(Scope::Descendant)
        && constraint.reference_relationship.unwrap_or_default() == Scope::_Self
        && constraint.ref_for_name.is_empty()
        && matches!(constraint.target, C::Width | C::Height)
        && matches!(constraint.reference, C::Width | C::Height)
    })
    .cloned()
    .collect();
  if !descendant_sizes.is_empty() {
    let sizes = expand_constraints_for_children(node, &descendant_sizes);
    linear::assign_descendant_sizes(node, &sizes, &properties);
  }
  let mut vertical_min = f32::MAX;
  let mut vertical_max = 0.0_f32;
  for child in &mut node.children {
    // Composite constraints are order-sensitive. Re-apply the constraints for
    // the current child after earlier children have accepted their local
    // limits, so a stacked child's `t=previous.h` observes that final height.
    // Microsoft documents this ordering requirement for composite layouts,
    // and LibreOffice applies the parent constraints once per child for the
    // same reason.
    for constraint in constraints
      .iter()
      .filter(|constraint| constraint.for_name == child.internal_name)
    {
      apply_constraint_to_layout(constraint, &mut properties);
    }
    // Constraints declared on the child layout node refine the slot selected
    // by this composite algorithm.  In particular, an `lte` size constraint
    // together with an unbounded growth rule selects the boundary value; it
    // is not a request to keep an earlier, smaller inherited size.  Apply
    // these local constraints last, as CompositeAlg does in LibreOffice.
    for direct in &child.direct_constraints {
      if !direct_constraint_applies_to_node(direct, child)
        || !direct.ref_for_name.is_empty()
        || (direct.target == C::Height
          && font_heights
            .as_ref()
            .is_some_and(|layout| layout.has_height(&child.internal_name)))
      {
        continue;
      }
      if direct.reference == dgm::ConstraintValues::None && !direct.has_value {
        continue;
      }
      let mut direct = direct.clone();
      direct.for_name.clone_from(&child.internal_name);
      if direct.reference != dgm::ConstraintValues::None {
        direct.ref_for_name.clone_from(&child.internal_name);
      }
      // A local boundary supersedes the inherited approximation.  The
      // constraint itself remains authoritative; rules decide which
      // constraints may move when the containing algorithm later scales.
      direct.operator = Some(dgm::BoolOperatorValues::Equal);
      apply_constraint_to_layout(&direct, &mut properties);
    }
    // A bound on the other axis uses the final width or height, including
    // limits authored later in the list. Word keeps h <= w square when
    // the independently capped width is smaller. The following sibling's
    // top anchor also references that fitted height.
    for bound in constraints.iter().filter(|c| {
      use dgm::ConstraintValues::{Height, Width};
      c.for_name == child.internal_name
        && c.ref_for_name == child.internal_name
        && c.operator == Some(dgm::BoolOperatorValues::LessThanOrEqualTo)
        && matches!((c.target, c.reference), (Width, Height) | (Height, Width))
    }) {
      apply_constraint_to_layout(bound, &mut properties);
    }
    let properties_for_child = properties.get(child.internal_name.as_str());
    let mut width = parent_width;
    let mut height = parent_height;
    let mut x = 0.0;
    let mut y = 0.0;
    let mut fitted_aspect = false;
    if let Some(properties_for_child) = properties_for_child {
      child
        .outer_user_values
        .extend(properties_for_child.iter().filter_map(|(&target, &value)| {
          is_user_defined_constraint(target).then_some((target, value))
        }));
      composite::apply_resolved_text_insets(child, &constraints, properties_for_child);
      // Only authored/resolved anchor properties constrain placement. A top
      // inferred from ctrY and the old height is not a second top anchor when
      // the canvas bounds an explicitly proportional slot.
      let anchor = |property| {
        properties_for_child
          .get(&property)
          .and_then(|_| layout_property_value(properties_for_child, property))
      };
      if child.is_connector {
        child.circular_connector =
          circular_connector::Dimensions::from_properties(properties_for_child);
      }
      let left = anchor(dgm::ConstraintValues::Left);
      let right = anchor(dgm::ConstraintValues::Right);
      let top = anchor(dgm::ConstraintValues::Top);
      let bottom = anchor(dgm::ConstraintValues::Bottom);
      if let Some(value) = layout_property_value(properties_for_child, dgm::ConstraintValues::Width)
      {
        width = value;
      }
      if let Some(value) =
        layout_property_value(properties_for_child, dgm::ConstraintValues::Height)
      {
        height = value;
      }
      if let (Some(left), Some(right)) = (left, right) {
        width = right - left;
      }
      if let (Some(top), Some(bottom)) = (top, bottom) {
        height = bottom - top;
      }
      let center_x =
        layout_property_value(properties_for_child, dgm::ConstraintValues::CenterHeight);
      let center_y =
        layout_property_value(properties_for_child, dgm::ConstraintValues::CenterWidth);
      let position = |width, height| {
        (
          left
            .or_else(|| center_x.map(|center| center - width / 2.0))
            .or_else(|| right.map(|right| right - width))
            .unwrap_or_default(),
          top
            .or_else(|| center_y.map(|center| center - height / 2.0))
            .or_else(|| bottom.map(|bottom| bottom - height))
            .unwrap_or_default(),
        )
      };
      (x, y) = position(width, height);
      if let Some(aspect) = composite::constraint_aspect(&child.internal_name, &constraints)
        && width > 0.0
        && height > 0.0
      {
        // A size cap can cut one dimension of an explicit aspect constraint.
        // Keep the ratio inside both limits and resolve its anchor again.
        let available_width = (node.width - (x + parent_x_offset).max(0.0)).max(0.0);
        let available_height = (node.height - (y + parent_y_offset).max(0.0)).max(0.0);
        let (fitted_width, fitted_height) = composite::fit_aspect(
          width.min(available_width),
          height.min(available_height),
          Some(aspect),
        );
        if fitted_width != width || fitted_height != height {
          width = fitted_width;
          height = fitted_height;
          (x, y) = position(width, height);
          fitted_aspect = true;
        }
      }
      let (fitted_width, fitted_height) =
        composite::fit_aspect(width, height, composite::child_aspect(child));
      if fitted_width != width || fitted_height != height {
        x += (width - fitted_width) / 2.0;
        y += (height - fitted_height) / 2.0;
        width = fitted_width;
        height = fitted_height;
        fitted_aspect = true;
      }
    }
    let anchor_scale = node.composite_anchor_scale.unwrap_or(1.0);
    x = x * anchor_scale + parent_x_offset;
    y = y * anchor_scale + parent_y_offset;
    child.x = if x.is_finite() { x } else { 0.0 };
    child.y = if y.is_finite() { y } else { 0.0 };
    child.width = if width.is_finite() {
      if fit_root_width || fit_by_parent {
        width.max(0.0)
      } else {
        fit_composite_child_extent(
          child,
          &node.rules,
          &constraints,
          dgm::ConstraintValues::Width,
          width,
          node.width - child.x.max(0.0),
        )
      }
    } else {
      parent_width
    };
    child.height = if height.is_finite() && fit_by_parent {
      height.max(0.0)
    } else if height.is_finite() {
      let available = node.height - child.y.max(0.0);
      fit_composite_font_height(child, &constraints, rules, height, available).unwrap_or_else(
        || {
          fit_composite_child_extent(
            child,
            &node.rules,
            &constraints,
            dgm::ConstraintValues::Height,
            height,
            available,
          )
        },
      )
    } else {
      parent_height
    };
    if fitted_aspect
      && let Some(properties_for_child) = properties.get_mut(child.internal_name.as_str())
    {
      // Later siblings reference the bounded slot, not the discarded larger
      // approximation. Keep its independently authored offsets as offsets.
      for (dimension, offset, value) in [
        (
          dgm::ConstraintValues::Width,
          dgm::ConstraintValues::WidthOffset,
          child.width,
        ),
        (
          dgm::ConstraintValues::Height,
          dgm::ConstraintValues::HeightOffset,
          child.height,
        ),
      ] {
        let offset = properties_for_child
          .get(&offset)
          .copied()
          .unwrap_or_default();
        properties_for_child.insert(dimension, value - offset);
      }
    }
    // Composite centering uses the child's customized extent. A centered
    // resize of the outermost label shifts its siblings before any moves.
    let inset = child.height * (1.0 - child.custom_scale.1) * 0.5;
    vertical_min = vertical_min.min(child.y + inset);
    vertical_max = vertical_max.max(child.y + child.height - inset);
  }
  linear::position_move_with_labels(node);
  if fit_root_width {
    composite::fit_occupied_width(node);
  }
  // Office centers the complete extent by default, including composites
  // with internal top or bottom anchors. An explicit vertAlign="none"
  // preserves the vertical coordinates supplied by the constraints.
  let centered = !fit_by_parent
    && algorithm.vertical_alignment != Some(AxisAlignment::None)
    && vertical_min >= 0.0
    && vertical_min <= vertical_max
    && vertical_max <= node.height;
  if centered {
    // The children may already have a nonzero, centered origin from ctrY.
    // Center their full extent, not just its height: adding half the spare
    // height again would translate an already centered layout a second time.
    let offset = (node.height - (vertical_max - vertical_min)) / 2.0 - vertical_min;
    if offset != 0.0 {
      for child in &mut node.children {
        child.y += offset;
      }
    }
  }
  hierarchy::layout_composite_rows(
    node,
    &constraints,
    &properties,
    parent_x_offset,
    parent_width,
  );
  composite::place_shape_labels(node, &constraints, algorithm.horizontal_alignment);
  centered
}

fn apply_constraint_to_layout(
  constraint: &DiagramConstraint,
  properties: &mut HashMap<String, HashMap<dgm::ConstraintValues, f32>>,
) -> bool {
  let reference = properties.get(constraint.ref_for_name.as_str());
  let value = if constraint.reference == dgm::ConstraintValues::None {
    // A user variable can be declared locally and assigned by an enclosing
    // layout. The declaration supplies zero only before a value is in scope.
    if !constraint.has_value
      && is_user_defined_constraint(constraint.target)
      && properties
        .get(&constraint.for_name)
        .is_some_and(|values| values.contains_key(&constraint.target))
    {
      return false;
    }
    // CT_Constraint.val defaults to zero when there is no reference or
    // comparison operator: a zero-width spacer still owns its position.
    // A no-value `op="equ"` instead keeps a relationship set uniform after
    // measuring its members (for example, equal-height SmartArt siblings).
    // Preserve that measured-group owner, and unresolved comparisons.
    if !constraint.has_value
      && constraint.operator.unwrap_or_default() != dgm::BoolOperatorValues::None
    {
      return false;
    }
    constraint_value_points(constraint)
  } else {
    let value = reference
      .and_then(|properties| layout_constraint_reference_value(properties, constraint.reference))
      .map(|value| {
        if is_font_height_constraint(constraint) {
          // Font sizes are in points. A shape height treats the rounded
          // font value as a scalar and applies the factor in millimetres.
          millimeters_to_points(value.round() * constraint.factor)
        } else {
          value * constraint.factor
        }
      });
    match value {
      Some(value) => value,
      None if constraint.has_value => constraint_value_points(constraint),
      None => {
        // Layout definitions routinely reference a sibling declared later in
        // the constraint list. Leave it unresolved for the next solver pass;
        // substituting the default literal zero collapses the target shape.
        return false;
      }
    }
  };
  if !value.is_finite() {
    return false;
  }
  let properties = properties.entry(constraint.for_name.clone()).or_default();
  let value = match (
    constraint.operator.unwrap_or_default(),
    properties.get(&constraint.target).copied(),
  ) {
    (dgm::BoolOperatorValues::GreaterThanOrEqualTo, Some(current)) => current.max(value),
    (dgm::BoolOperatorValues::LessThanOrEqualTo, Some(current)) => current.min(value),
    _ => value,
  };
  let changed = properties
    .get(&constraint.target)
    .is_none_or(|current| (*current - value).abs() > f32::EPSILON);
  properties.insert(constraint.target, value);
  changed
}

fn solve_layout_constraints(
  constraints: &[DiagramConstraint],
  properties: &mut HashMap<String, HashMap<dgm::ConstraintValues, f32>>,
) {
  // A complete pass can unlock at least one forward reference. The extra
  // pass propagates offset-derived geometry (for example r + rOff -> l).
  for _ in 0..=constraints.len().min(256) {
    let mut changed = false;
    for constraint in constraints {
      changed |= apply_constraint_to_layout(constraint, properties);
    }
    if !changed {
      break;
    }
  }
}

fn layout_constraint_reference_value(
  properties: &HashMap<dgm::ConstraintValues, f32>,
  property: dgm::ConstraintValues,
) -> Option<f32> {
  let span = match property {
    dgm::ConstraintValues::Width => {
      Some((dgm::ConstraintValues::Left, dgm::ConstraintValues::Right))
    }
    dgm::ConstraintValues::Height => {
      Some((dgm::ConstraintValues::Top, dgm::ConstraintValues::Bottom))
    }
    _ => None,
  };
  if span.is_some_and(|(near, far)| properties.contains_key(&near) && properties.contains_key(&far))
  {
    return layout_property_value(properties, property);
  }
  // h/w and hOff/wOff are independent constraint properties. Referencing h
  // copies its base value; applying a target hOff must not charge the source
  // hOff again. Missing positions can still be derived from completed bounds.
  properties
    .get(&property)
    .copied()
    .or_else(|| layout_property_value(properties, property))
}

fn layout_property_value(
  properties: &HashMap<dgm::ConstraintValues, f32>,
  property: dgm::ConstraintValues,
) -> Option<f32> {
  let offset_for = |property| match property {
    dgm::ConstraintValues::Left => Some(dgm::ConstraintValues::LeftOffset),
    dgm::ConstraintValues::Right => Some(dgm::ConstraintValues::RightOffset),
    dgm::ConstraintValues::Top => Some(dgm::ConstraintValues::TopOffset),
    dgm::ConstraintValues::Bottom => Some(dgm::ConstraintValues::BottomOffset),
    dgm::ConstraintValues::CenterHeight => Some(dgm::ConstraintValues::CenterXOffset),
    dgm::ConstraintValues::CenterWidth => Some(dgm::ConstraintValues::CenterYOffset),
    dgm::ConstraintValues::Width => Some(dgm::ConstraintValues::WidthOffset),
    dgm::ConstraintValues::Height => Some(dgm::ConstraintValues::HeightOffset),
    _ => None,
  };
  let get = |property| {
    properties.get(&property).copied().map(|value| {
      value
        + offset_for(property)
          .and_then(|offset| properties.get(&offset))
          .copied()
          .unwrap_or_default()
    })
  };
  // Opposed anchors prescribe the same span used by composite placement.
  // A provisional seeded width/height must not hide that resolved extent.
  match property {
    dgm::ConstraintValues::Width
      if properties.contains_key(&dgm::ConstraintValues::Left)
        && properties.contains_key(&dgm::ConstraintValues::Right) =>
    {
      return get(dgm::ConstraintValues::Right)
        .zip(get(dgm::ConstraintValues::Left))
        .map(|(right, left)| right - left);
    }
    dgm::ConstraintValues::Height
      if properties.contains_key(&dgm::ConstraintValues::Top)
        && properties.contains_key(&dgm::ConstraintValues::Bottom) =>
    {
      return get(dgm::ConstraintValues::Bottom)
        .zip(get(dgm::ConstraintValues::Top))
        .map(|(bottom, top)| bottom - top);
    }
    _ => {}
  }
  if let Some(value) = get(property) {
    return Some(value);
  }
  match property {
    dgm::ConstraintValues::Left => get(dgm::ConstraintValues::Right)
      .zip(get(dgm::ConstraintValues::Width))
      .map(|(right, width)| right - width)
      .or_else(|| {
        get(dgm::ConstraintValues::CenterHeight)
          .zip(get(dgm::ConstraintValues::Width))
          .map(|(center, width)| center - width / 2.0)
      }),
    dgm::ConstraintValues::Right => get(dgm::ConstraintValues::Left)
      .zip(get(dgm::ConstraintValues::Width))
      .map(|(left, width)| left + width)
      .or_else(|| {
        get(dgm::ConstraintValues::CenterHeight)
          .zip(get(dgm::ConstraintValues::Width))
          .map(|(center, width)| center + width / 2.0)
      }),
    // The generated enum names follow the schema documentation's historical
    // labels: CenterHeight is `ctrX`, and CenterWidth is `ctrY`.
    dgm::ConstraintValues::CenterHeight => get(dgm::ConstraintValues::Left)
      .zip(get(dgm::ConstraintValues::Width))
      .map(|(left, width)| left + width / 2.0)
      .or_else(|| {
        get(dgm::ConstraintValues::Right)
          .zip(get(dgm::ConstraintValues::Width))
          .map(|(right, width)| right - width / 2.0)
      }),
    dgm::ConstraintValues::Top => get(dgm::ConstraintValues::Bottom)
      .zip(get(dgm::ConstraintValues::Height))
      .map(|(bottom, height)| bottom - height)
      .or_else(|| {
        get(dgm::ConstraintValues::CenterWidth)
          .zip(get(dgm::ConstraintValues::Height))
          .map(|(center, height)| center - height / 2.0)
      }),
    dgm::ConstraintValues::Bottom => get(dgm::ConstraintValues::Top)
      .zip(get(dgm::ConstraintValues::Height))
      .map(|(top, height)| top + height)
      .or_else(|| {
        get(dgm::ConstraintValues::CenterWidth)
          .zip(get(dgm::ConstraintValues::Height))
          .map(|(center, height)| center + height / 2.0)
      }),
    dgm::ConstraintValues::CenterWidth => get(dgm::ConstraintValues::Top)
      .zip(get(dgm::ConstraintValues::Height))
      .map(|(top, height)| top + height / 2.0)
      .or_else(|| {
        get(dgm::ConstraintValues::Bottom)
          .zip(get(dgm::ConstraintValues::Height))
          .map(|(bottom, height)| bottom - height / 2.0)
      }),
    dgm::ConstraintValues::Width => get(dgm::ConstraintValues::Left)
      .zip(get(dgm::ConstraintValues::Right))
      .map(|(left, right)| right - left),
    dgm::ConstraintValues::Height => get(dgm::ConstraintValues::Top)
      .zip(get(dgm::ConstraintValues::Bottom))
      .map(|(top, bottom)| bottom - top),
    dgm::ConstraintValues::Diameter => get(dgm::ConstraintValues::Width)
      .zip(get(dgm::ConstraintValues::Height))
      .map(|(width, height)| width.min(height)),
    _ => None,
  }
}

fn constraint_value_points(constraint: &DiagramConstraint) -> f32 {
  if is_user_defined_constraint(constraint.target)
    || matches!(
      constraint.target,
      dgm::ConstraintValues::PrimaryFontSize
        | dgm::ConstraintValues::SecondaryFontSize
        | dgm::ConstraintValues::PyramidAccentRatio
        | dgm::ConstraintValues::AlignmentOffset
    )
    || matches!(
      constraint.reference,
      dgm::ConstraintValues::PrimaryFontSize | dgm::ConstraintValues::SecondaryFontSize
    )
  {
    constraint.value
  } else {
    constraint.value * 72.0 / 25.4
  }
}

#[derive(Clone, Copy)]
enum LinearCompositeMeasure {
  Anchored(usize),
  BoundedAspect(usize),
  Visible(usize),
}

fn content_sized_composite(
  node: &DiagramShapeNode,
  horizontal: bool,
) -> Option<LinearCompositeMeasure> {
  use dgm::ConstraintValues as C;

  if node.has_geometry || node.children.is_empty() {
    return None;
  }
  let algorithm = node
    .algorithms
    .iter()
    .position(|a| a.kind == dgm::AlgorithmValues::Composite)?;
  let (primary, cross) = if horizontal {
    (C::Width, C::Height)
  } else {
    (C::Height, C::Width)
  };
  let anchored = node.constraints.iter().any(|anchor| {
    let edge = if horizontal {
      matches!(
        anchor.target,
        C::Left | C::Right | C::LeftOffset | C::RightOffset
      )
    } else {
      matches!(
        anchor.target,
        C::Top | C::Bottom | C::TopOffset | C::BottomOffset
      )
    };
    edge
      && anchor.reference == primary
      && !anchor.ref_for_name.is_empty()
      && anchor.for_name != anchor.ref_for_name
      && node.constraints.iter().any(|bound| {
        bound.for_name == anchor.ref_for_name
          && bound.ref_for_name == bound.for_name
          && bound.target == primary
          && bound.reference == cross
      })
  });
  if anchored {
    // A sibling anchored to a shape sized across both axes can extend past
    // its proposed canvas.
    return Some(LinearCompositeMeasure::Anchored(algorithm));
  }
  if node.children.iter().any(|child| {
    child.draws_geometry()
      && composite::constraint_aspect(&child.internal_name, &node.constraints).is_some()
      && node.constraints.iter().any(|cap| {
        cap.for_name == child.internal_name
          && cap.target == primary
          && cap.reference == primary
          && cap.ref_for_name.is_empty()
          && cap.operator == Some(dgm::BoolOperatorValues::LessThanOrEqualTo)
      })
  }) {
    return Some(LinearCompositeMeasure::BoundedAspect(algorithm));
  }
  if !horizontal
    && node.children.iter().any(|child| !child.children.is_empty())
    && let Some(geometry) = linear::composite_geometry(node)
    && node.children[geometry].custom_scale_along(horizontal) < 1.0
  {
    // A shrunk backplate and its visible annotation row occupy only their
    // combined extent. Both still read the unshrunk constraint canvas.
    return Some(LinearCompositeMeasure::Visible(algorithm));
  }
  None
}

fn composite_primary_bounds(
  child: &DiagramShapeNode,
  measure: LinearCompositeMeasure,
  inherited: &[DiagramConstraint],
  width: f32,
  height: f32,
  horizontal: bool,
) -> std::ops::Range<f32> {
  let (index, visible) = match measure {
    LinearCompositeMeasure::Anchored(index) => (index, false),
    LinearCompositeMeasure::BoundedAspect(index) | LinearCompositeMeasure::Visible(index) => {
      (index, true)
    }
  };
  let mut probe = child.clone();
  probe.width = width;
  probe.height = height;
  let mut constraints = inherited.to_vec();
  constraints.extend_from_slice(&child.constraints);
  layout_shape_children(
    &mut probe,
    child.algorithms[index].clone(),
    &constraints,
    &[],
    None,
    &mut DiagramLayoutMeasurements {
      assigned_height: height,
      parent_algorithm: Some(dgm::AlgorithmValues::Linear),
      sibling_font_heights: &mut HashMap::new(),
      label_fit: &mut |_, _| None,
    },
  );
  let mut bounds = f32::INFINITY..f32::NEG_INFINITY;
  for part in &probe.children {
    if visible && !part.draws_geometry() && part.children.is_empty() {
      continue;
    }
    let (mut start, mut extent) = if horizontal {
      (part.x, part.width)
    } else {
      (part.y, part.height)
    };
    if visible {
      let scaled = extent * part.custom_scale_along(horizontal);
      start += (extent - scaled) * 0.5;
      extent = scaled;
    }
    bounds.start = bounds.start.min(start);
    bounds.end = bounds.end.max(start + extent);
  }
  if bounds.start < bounds.end {
    bounds
  } else {
    0.0..if horizontal { width } else { height }
  }
}

struct LinearBounds {
  horizontal: bool,
  span: std::ops::Range<f32>,
}

fn linear_layout_tree(
  node: &mut DiagramShapeNode,
  algorithm: LayoutAlgorithm,
  inherited: &[DiagramConstraint],
  rules: &[DiagramRule],
  label_fit: &mut DiagramLabelFit<'_>,
) -> Option<LinearBounds> {
  if node.children.is_empty() || node.width == 0.0 || node.height == 0.0 {
    return None;
  }
  let horizontal = linear::is_horizontal(&algorithm);
  let reverse = matches!(
    algorithm.linear_direction,
    LinearDirection::Right | LinearDirection::Bottom
  );
  // Aspect-constrained compound panels use the row height to set their
  // nominal widths. The connecting slots retain their own widths before
  // the whole row is fitted uniformly.
  let fit_composite_aspects = horizontal
    && node.children.iter().all(|child| {
      child.is_connector || composite::child_aspect(child).is_some_and(|ratio| ratio > 0.0)
    })
    && node.children.iter().any(|child| {
      child.is_connector
        && child.direct_constraints.iter().any(|c| {
          c.target == dgm::ConstraintValues::Diameter
            && c.reference == dgm::ConstraintValues::ConnectionDistance
        })
    });
  if horizontal
    && !reverse
    && let Some(bounds) = linear_overlay::layout(node)
  {
    return Some(bounds);
  }
  if let Some(bounds) =
    linear::layout_linked_dimensions(node, &algorithm, horizontal, reverse, label_fit)
  {
    return Some(bounds);
  }
  let connector_angle = match algorithm.linear_direction {
    LinearDirection::Left => 0.0,
    LinearDirection::Right => 180.0,
    LinearDirection::Top => 270.0,
    LinearDirection::Bottom => 90.0,
  };
  let mut properties: HashMap<String, HashMap<dgm::ConstraintValues, f32>> = HashMap::from([(
    String::new(),
    HashMap::from([
      (dgm::ConstraintValues::Width, node.width),
      (dgm::ConstraintValues::Height, node.height),
      (dgm::ConstraintValues::Left, 0.0),
      (dgm::ConstraintValues::Top, 0.0),
      (dgm::ConstraintValues::Right, node.width),
      (dgm::ConstraintValues::Bottom, node.height),
    ]),
  )]);
  let mut constraints = expand_constraints_for_children(node, inherited);
  let scoped_count = constraints.len();
  let primary_dimension = if horizontal {
    dgm::ConstraintValues::Width
  } else {
    dgm::ConstraintValues::Height
  };
  let literal_slots: HashSet<_> = node
    .children
    .iter()
    .filter(|child| linear::has_equal_literal_extent(child, &constraints, primary_dimension))
    .map(|child| child.internal_name.clone())
    .collect();
  for child in &mut node.children {
    child.linear_connector_slot =
      horizontal && linear::has_proportional_connector_slot(child, &constraints[..scoped_count]);
    properties.entry(child.internal_name.clone()).or_default();
    for direct in &child.direct_constraints {
      if !direct_constraint_applies_to_node(direct, child)
        || (child.linear_connector_slot && direct.target == dgm::ConstraintValues::Width)
        || (is_layout_space(child)
          && constraints.iter().any(|constraint| {
            constraint.target == direct.target
              && linear::is_negative_space_preference(constraint, &child.internal_name)
          }))
      {
        continue;
      }
      let mut direct = direct.clone();
      if direct.for_name.is_empty() {
        direct.for_name.clone_from(&child.internal_name);
      }
      if direct.ref_for_name.is_empty() && direct.reference != dgm::ConstraintValues::None {
        direct.ref_for_name.clone_from(&child.internal_name);
      }
      constraints.push(direct);
    }
  }
  solve_layout_constraints(&constraints, &mut properties);
  // Linear layout constraints are normalized against the current algorithm
  // canvas before overflow scaling.  Keeping this explicit slot pass is
  // important for repeated layout names: every `compNode` instance receives
  // the same pre-scale width instead of inheriting a partially solved value
  // from another instance with that name.  This mirrors LinearLayout's first
  // approximation in LibreOffice and leaves the general solver available for
  // offsets and cross-name references.
  for constraint in &constraints {
    if constraint.reference_relationship == Some(dgm::ConstraintRelationshipValues::Child)
      && !constraint.ref_for_name.is_empty()
      && (constraint.ref_for_name != constraint.for_name
        || constraint.reference_point_type.is_some())
    {
      continue;
    }
    if !matches!(
      constraint.target,
      dgm::ConstraintValues::Width | dgm::ConstraintValues::Height
    ) {
      continue;
    }
    let Some(child) = node
      .children
      .iter()
      .find(|child| child.internal_name == constraint.for_name)
    else {
      continue;
    };
    // A spacer's signed extent and a leaf's authored equal slot both enter
    // the fit as lengths. An unqualified equality supplies no new length.
    if (is_layout_space(child)
      || (constraint.target == primary_dimension && literal_slots.contains(&constraint.for_name)))
      && properties
        .get(&constraint.for_name)
        .is_some_and(|values| values.contains_key(&constraint.target))
    {
      continue;
    }
    let canvas_extent = if constraint.target == dgm::ConstraintValues::Width {
      node.width
    } else {
      node.height
    };
    let value = (canvas_extent * constraint.factor)
      .max(0.0)
      .min(canvas_extent);
    properties
      .entry(constraint.for_name.clone())
      .or_default()
      .insert(constraint.target, value);
  }
  let mut space_width = 0.0;
  let mut space_height = 0.0;
  for constraint in &constraints {
    if matches!(constraint.for_name.as_str(), "sp" | "space" | "sibTrans") {
      // A materialized spacing/transition layout node already consumes its
      // constrained width or height in the linear child sequence. Adding the
      // same value again between every child double-counts sibling spacing.
      let has_explicit_spacing_child = node
        .children
        .iter()
        .any(|child| child.internal_name == constraint.for_name);
      if has_explicit_spacing_child {
        continue;
      }
      if constraint.target == dgm::ConstraintValues::Width {
        space_width = properties
          .get(constraint.for_name.as_str())
          .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::Width))
          .unwrap_or(node.width * constraint.factor);
      }
      if constraint.target == dgm::ConstraintValues::Height {
        space_height = properties
          .get(constraint.for_name.as_str())
          .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::Height))
          .unwrap_or(node.height * constraint.factor);
      }
    }
    if constraint.for_name.is_empty()
      && matches!(
        constraint.target,
        dgm::ConstraintValues::Spacing | dgm::ConstraintValues::SiblingSpacing
      )
    {
      let value = properties
        .get("")
        .and_then(|properties| layout_property_value(properties, constraint.target))
        .unwrap_or({
          if horizontal {
            node.width * constraint.factor
          } else {
            node.height * constraint.factor
          }
        });
      if horizontal {
        space_width = value;
      } else {
        space_height = value;
      }
    }
  }
  let mut shrink_names: HashSet<String> = rules
    .iter()
    .filter(|rule| !rule.for_name.is_empty())
    .map(|rule| rule.for_name.clone())
    .collect();
  if !horizontal {
    shrink_names.clear();
  }
  if shrink_names.is_empty() {
    // A no-geometry `sp` node still occupies its constrained slot. Removing
    // it here loses linear gaps; removing it from a composite also changes
    // the extent that the algorithm centers inside its parent.
    node
      .children
      .retain(|child| !child.is_empty_group() || child.has_spatial_constraint(&constraints));
  }

  let mut count = node.children.len() as f32;
  if !shrink_names.is_empty() {
    let mut shrink_dependencies = HashSet::new();
    for child in &node.children {
      if shrink_names.contains(child.internal_name.as_str()) {
        continue;
      }
      if count > 1.0 {
        count -= 1.0;
        let mut dependency = false;
        let mut factor = 0.0;
        for constraint in constraints
          .iter()
          .filter(|constraint| constraint.for_name == child.internal_name)
        {
          if horizontal && constraint.target != dgm::ConstraintValues::Width {
            continue;
          }
          if !horizontal && constraint.target != dgm::ConstraintValues::Height {
            continue;
          }
          factor = constraint.factor;
          if !shrink_names.contains(constraint.ref_for_name.as_str()) {
            continue;
          }
          count += constraint.factor;
          shrink_dependencies.insert(child.internal_name.clone());
          dependency = true;
          break;
        }
        if !dependency && (child.is_empty_group() || linear::is_invisible_space(child)) {
          let scale_down_empty_spacing = if horizontal {
            properties
              .get(child.internal_name.as_str())
              .and_then(|properties| properties.get(&dgm::ConstraintValues::Width))
              .is_some_and(|width| *width > 0.0)
          } else {
            properties
              .get(child.internal_name.as_str())
              .and_then(|properties| properties.get(&dgm::ConstraintValues::Height))
              .is_some_and(|height| *height > 0.0)
          };
          if scale_down_empty_spacing {
            count += factor;
            shrink_dependencies.insert(child.internal_name.clone());
          }
        }
      }
    }
    shrink_names.extend(shrink_dependencies);
    space_width = 0.0;
    space_height = 0.0;
  }

  let count = count.max(1.0);
  let base_width = if horizontal {
    node.width / count
  } else {
    node.width
  };
  let base_height = if horizontal {
    node.height
  } else {
    node.height / count
  };
  let mut total_primary = 0.0;
  let mut slots = Vec::with_capacity(node.children.len());
  let mut fitted_shape_groups = 0;
  let mut shape_group_column = !horizontal;
  let text_width = if horizontal
    && shrink_names.is_empty()
    && algorithm.fallback_dimension != dgm::FallbackDimensionValues::TwoDimension
  {
    linear::preferred_equal_text_width(node, &constraints, &properties, label_fit)
  } else {
    None
  };
  for child in &node.children {
    let child_properties = properties.get(child.internal_name.as_str());
    let width = text_width
      .as_ref()
      .filter(|fit| fit.name == child.internal_name)
      .map(|fit| fit.preferred)
      .or(child.outer_linear_size[0])
      .or_else(|| {
        child_properties
          .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::Width))
      })
      .unwrap_or(base_width);
    let height = child.outer_linear_size[1]
      .or_else(|| {
        child_properties
          .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::Height))
      })
      .unwrap_or(base_height);
    let (width, height) = composite::fit_aspect(
      width,
      height,
      fit_composite_aspects
        .then(|| composite::child_aspect(child))
        .flatten(),
    );
    let measure = content_sized_composite(child, horizontal);
    let mut primary = if horizontal { width } else { height };
    if let Some(measure) = measure {
      let bounds = composite_primary_bounds(child, measure, inherited, width, height, horizontal);
      primary = bounds.end - bounds.start;
    }
    let sole_shape = match child.children.as_slice() {
      [shape]
        if !horizontal
          && !child.has_geometry
          && shape.children.is_empty()
          && composite::child_aspect(child).is_none()
          && linear::composite_geometry(child).is_some() =>
      {
        Some(shape)
      }
      _ => None,
    };
    if sole_shape.is_some() {
      fitted_shape_groups += 1;
    } else if !is_pure_sibling_space(child) {
      shape_group_column = false;
    }
    let slot_scale = if let Some(shape) = sole_shape {
      child.custom_scale_along(horizontal) * shape.custom_scale_along(horizontal)
    } else if child.children.is_empty() && child.draws_geometry() && !child.is_connector {
      // A directly painted leaf advances by its customized extent, including
      // when it shrinks. A composite can still occupy its full group slot.
      child.custom_scale_along(horizontal)
    } else if let Some(scale) = linear::customized_cross_scale(child, [width, height], horizontal) {
      scale
    } else {
      child.customized_slot_scale(horizontal)
    };
    total_primary += f64::from(primary) * f64::from(slot_scale);
    let (width, height) = if matches!(measure, Some(LinearCompositeMeasure::Visible(_))) {
      (width, height)
    } else if horizontal {
      (primary, height)
    } else {
      (width, primary)
    };
    slots.push((width, height, slot_scale, measure));
  }
  total_primary += if horizontal {
    f64::from((count - 1.0).max(0.0)) * f64::from(space_width)
  } else {
    f64::from((count - 1.0).max(0.0)) * f64::from(space_height)
  };
  let mut width_scale = if horizontal {
    layout_fit_scale(node.width, total_primary)
  } else {
    1.0
  };
  let mut height_scale = if !horizontal {
    layout_fit_scale(node.height, total_primary)
  } else {
    1.0
  };
  const MAX_FALLBACK_SCALE: f32 = 1023.0 / 1024.0;
  if shape_group_column && fitted_shape_groups > 0 {
    // The column's fitted slots use the full-size shape's customized extent.
    // The search retains one of its 1024 steps even when those extents fit.
    height_scale = height_scale.min(MAX_FALLBACK_SCALE);
  } else if height_scale < 1.0
    && slots
      .iter()
      .zip(&node.children)
      .any(|((_, _, _, measure), child)| {
        matches!(measure, Some(LinearCompositeMeasure::Anchored(_)))
          && child.children.iter().any(|part| {
            part.text_body.branch_text == DiagramBranchText::Descendants
              && part.text_body.paragraphs.len() > 1
              && !part.text_body.is_empty()
          })
      })
  {
    // A fitted composite column repeats its geometry fit when an anchored
    // descendant label contains several paragraphs. This pass uses the fitted
    // slots as its inputs and retains the same final search step.
    height_scale *= MAX_FALLBACK_SCALE;
  }
  if fit_composite_aspects
    || algorithm.fallback_dimension == dgm::FallbackDimensionValues::TwoDimension
  {
    if horizontal {
      height_scale = width_scale;
    } else {
      width_scale = height_scale;
    }
  }
  space_width *= width_scale;
  space_height *= height_scale;
  let restored_text_width = text_width.as_ref().and_then(|fit| {
    fit
      .restore_width(node, width_scale, &constraints, label_fit)
      .map(|width| (fit.name, width))
  });
  let mut cursor = if reverse {
    if horizontal { node.width } else { node.height }
  } else {
    0.0
  };
  let proportional_connectors = node
    .children
    .iter()
    .any(|child| child.linear_connector_slot);
  let align_to_slots = proportional_connectors
    || slots
      .iter()
      .any(|(_, _, slot_scale, measurement)| *slot_scale < 1.0 || measurement.is_some());
  let mut span = f32::INFINITY..f32::NEG_INFINITY;
  for (child, (mut width, mut height, slot_scale, measure)) in node.children.iter_mut().zip(slots) {
    let child_properties = properties.get(child.internal_name.as_str());
    if shrink_names.is_empty() || shrink_names.contains(child.internal_name.as_str()) {
      width *= width_scale;
      height *= height_scale;
    }
    if let Some((_, restored)) =
      restored_text_width.filter(|(name, _)| *name == child.internal_name)
    {
      width = restored;
    }
    let mut occupied = 0.0..if horizontal { width } else { height };
    if let Some(measure) = measure {
      let canvas = occupied.end;
      occupied = composite_primary_bounds(child, measure, inherited, width, height, horizontal);
      let extent = occupied.end - occupied.start;
      // A rigid sibling may extend beyond its slot even after fitting the
      // whole row. Fit that composite again without resizing its neighbours.
      if matches!(measure, LinearCompositeMeasure::Anchored(_)) && extent - canvas > 1.0 / 12_700.0
      {
        if horizontal {
          width *= canvas / extent;
        } else {
          height *= canvas / extent;
        }
        occupied = composite_primary_bounds(child, measure, inherited, width, height, horizontal);
      }
    }
    let extent = occupied.end - occupied.start;
    let slot_extent = extent * slot_scale;
    let start = if reverse {
      cursor -= slot_extent;
      cursor
    } else {
      let start = cursor;
      cursor += slot_extent;
      start
    }
    .max(0.0);
    span.start = span.start.min(start);
    span.end = span.end.max(start + slot_extent);
    let origin = start + (slot_extent - extent) / 2.0 - occupied.start;
    if horizontal {
      child.x = origin;
      let default_y = child_cross_axis_offset(
        node.height,
        height,
        algorithm
          .child_alignment
          .or(algorithm.secondary_child_alignment),
        algorithm.node_vertical_alignment,
        true,
      );
      child.y = child_properties
        .map(|properties| {
          constrained_axis_position(
            properties,
            dgm::ConstraintValues::Top,
            dgm::ConstraintValues::Bottom,
            dgm::ConstraintValues::CenterWidth,
            dgm::ConstraintValues::TopOffset,
            height,
            default_y,
          )
        })
        .unwrap_or(default_y);
    } else {
      let default_x = child_cross_axis_offset(
        node.width,
        width,
        algorithm
          .child_alignment
          .or(algorithm.secondary_child_alignment),
        algorithm.node_horizontal_alignment,
        false,
      );
      child.x = child_properties
        .map(|properties| {
          constrained_axis_position(
            properties,
            dgm::ConstraintValues::Left,
            dgm::ConstraintValues::Right,
            dgm::ConstraintValues::CenterHeight,
            dgm::ConstraintValues::LeftOffset,
            width,
            default_x,
          )
        })
        .unwrap_or(default_x);
      child.y = origin;
    }
    child.width = width.max(0.0);
    child.height = height.max(0.0);
    if (fit_composite_aspects && !child.is_connector)
      || literal_slots.contains(&child.internal_name)
    {
      // The literal width belonged to the row. After fitting and swapping
      // axes for a quarter turn, applying it again would shorten the shape.
      child.size_constraints_applied = true;
    }
    if child.is_connector {
      child.connector_angle_deg = connector_angle;
    }
    let spacing = if horizontal {
      space_width
    } else {
      space_height
    };
    cursor += if reverse { -spacing } else { spacing };
  }
  if proportional_connectors {
    font_height::fit_equal_height_labels(node, &constraints[..scoped_count], rules, label_fit);
  }
  align_to_slots.then_some(LinearBounds { horizontal, span })
}

fn layout_fit_scale(available: f32, preferred: f64) -> f32 {
  if preferred <= f64::from(available) {
    return 1.0;
  }
  let scale = (f64::from(available) / preferred) as f32;
  if !scale.is_finite() || scale <= 0.0 {
    return scale;
  }
  // SmartArt fitting retains ten significant binary digits,
  // rounding toward the fitting side. Configured COM controls across adjacent
  // exponent intervals distinguish this from a fixed position grid or a
  // relative-error cutoff. Keep the resulting slack for ordinary alignment;
  // expanding to the exact quotient moves the two ends in opposite directions.
  // Accumulate preferred extents in f64 above so repeated f32 addition does not
  // turn an exactly fitting boundary into the preceding quantization step.
  f32::from_bits(scale.to_bits() & !((1 << (f32::MANTISSA_DIGITS - 10)) - 1))
}

fn constrained_axis_position(
  properties: &HashMap<dgm::ConstraintValues, f32>,
  start: dgm::ConstraintValues,
  end: dgm::ConstraintValues,
  center: dgm::ConstraintValues,
  offset: dgm::ConstraintValues,
  extent: f32,
  default: f32,
) -> f32 {
  layout_property_value(properties, start)
    .or_else(|| layout_property_value(properties, center).map(|center| center - extent / 2.0))
    .or_else(|| layout_property_value(properties, end).map(|end| end - extent))
    .unwrap_or_else(|| default + properties.get(&offset).copied().unwrap_or_default())
}

fn child_cross_axis_offset(
  available: f32,
  extent: f32,
  child_alignment: Option<ChildAlignment>,
  node_alignment: Option<AxisAlignment>,
  vertical_axis: bool,
) -> f32 {
  let alignment = child_alignment
    .and_then(|alignment| match (vertical_axis, alignment) {
      (true, ChildAlignment::Top) | (false, ChildAlignment::Left) => Some(AxisAlignment::Start),
      (true, ChildAlignment::Bottom) | (false, ChildAlignment::Right) => Some(AxisAlignment::End),
      _ => None,
    })
    .or(node_alignment)
    .unwrap_or(AxisAlignment::Center);
  axis_alignment_offset(available, extent, alignment)
}

fn axis_alignment_offset(available: f32, extent: f32, alignment: AxisAlignment) -> f32 {
  let slack = (available - extent).max(0.0);
  match alignment {
    AxisAlignment::Start | AxisAlignment::None => 0.0,
    AxisAlignment::Center => slack / 2.0,
    AxisAlignment::End => slack,
  }
}

fn align_children_in_parent(
  node: &mut DiagramShapeNode,
  horizontal: Option<AxisAlignment>,
  vertical: Option<AxisAlignment>,
  alignment_offset: Option<f32>,
  linear_bounds: Option<LinearBounds>,
) {
  if node.children.is_empty() {
    return;
  }
  let (mut left, mut top, mut right, mut bottom) = node.children.iter().fold(
    (
      f32::INFINITY,
      f32::INFINITY,
      f32::NEG_INFINITY,
      f32::NEG_INFINITY,
    ),
    |(left, top, right, bottom), child| {
      let dx = child.width * (child.customized_slot_scale(true) - 1.0) / 2.0;
      let dy = child.height * (child.customized_slot_scale(false) - 1.0) / 2.0;
      (
        left.min(child.x - dx),
        top.min(child.y - dy),
        right.max(child.x + child.width + dx),
        bottom.max(child.y + child.height + dy),
      )
    },
  );
  if let Some(LinearBounds { horizontal, span }) = linear_bounds {
    if horizontal {
      (left, right) = (span.start, span.end);
    } else {
      (top, bottom) = (span.start, span.end);
    }
  }
  let dx = horizontal
    .filter(|alignment| *alignment != AxisAlignment::None)
    .map(|alignment| {
      let slack = (node.width - (right - left)).max(0.0);
      let aligned = match (alignment, alignment_offset) {
        (AxisAlignment::Start, Some(offset)) => slack * (1.0 - offset),
        (AxisAlignment::End, Some(offset)) => slack * offset,
        _ => axis_alignment_offset(node.width, right - left, alignment),
      };
      aligned - left
    })
    .unwrap_or(0.0);
  let dy = vertical
    .filter(|alignment| *alignment != AxisAlignment::None)
    .map(|alignment| {
      let slack = (node.height - (bottom - top)).max(0.0);
      let aligned = match (alignment, alignment_offset) {
        (AxisAlignment::Start, Some(offset)) => slack * (1.0 - offset),
        (AxisAlignment::End, Some(offset)) => slack * offset,
        _ => axis_alignment_offset(node.height, bottom - top, alignment),
      };
      aligned - top
    })
    .unwrap_or(0.0);
  if dx == 0.0 && dy == 0.0 {
    return;
  }
  for child in &mut node.children {
    child.x += dx;
    child.y += dy;
  }
}

fn cycle_layout_tree(
  node: &mut DiagramShapeNode,
  algorithm: LayoutAlgorithm,
  constraints: &[DiagramConstraint],
  rules: &[DiagramRule],
  label_fit: &mut DiagramLabelFit<'_>,
) {
  if node.children.is_empty() {
    return;
  }
  if algorithm.start_element == dgm::StartingElementValues::Transition
    && let Some(index) = node.children.iter().position(|child| {
      matches!(
        child.data_node_type,
        Some(dgm::ElementValues::ParentTransition | dgm::ElementValues::SiblingTransition)
      )
    })
  {
    node.children.rotate_left(index);
  }
  let mut cycle_constraints = expand_constraints_for_children(node, constraints);
  let mut properties = HashMap::from([(
    String::new(),
    HashMap::from([
      (dgm::ConstraintValues::Width, node.width),
      (dgm::ConstraintValues::Height, node.height),
      (dgm::ConstraintValues::Left, 0.0),
      (dgm::ConstraintValues::Top, 0.0),
      (dgm::ConstraintValues::Right, node.width),
      (dgm::ConstraintValues::Bottom, node.height),
      (dgm::ConstraintValues::CenterHeight, node.width / 2.0),
      (dgm::ConstraintValues::CenterWidth, node.height / 2.0),
      (dgm::ConstraintValues::Diameter, node.width.min(node.height)),
    ]),
  )]);
  for child in &node.children {
    properties.insert(
      child.internal_name.clone(),
      HashMap::from([
        (
          dgm::ConstraintValues::Width,
          if child.width > 0.0 {
            child.width
          } else {
            node.width
          },
        ),
        (
          dgm::ConstraintValues::Height,
          if child.height > 0.0 {
            child.height
          } else {
            node.height
          },
        ),
      ]),
    );
    for direct in child
      .direct_constraints
      .iter()
      .filter(|constraint| direct_constraint_applies_to_node(constraint, child))
    {
      let mut direct = direct.clone();
      if direct.for_name.is_empty() {
        direct.for_name.clone_from(&child.internal_name);
      }
      if direct.ref_for_name.is_empty() && direct.reference != dgm::ConstraintValues::None {
        direct.ref_for_name.clone_from(&child.internal_name);
      }
      cycle_constraints.push(direct);
    }
  }
  solve_layout_constraints(&cycle_constraints, &mut properties);

  let parent_properties = properties.get("");
  let diameter = parent_properties
    .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::Diameter))
    .unwrap_or_else(|| node.width.min(node.height))
    .max(0.0);
  let center_x = parent_properties
    .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::CenterHeight))
    .unwrap_or(node.width / 2.0);
  let center_y = parent_properties
    .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::CenterWidth))
    .unwrap_or(node.height / 2.0);
  let default_child_width = node.width / 4.0;
  let default_child_height = node.height / 4.0;
  let default_connector_width = node.width / 12.0;
  let default_connector_height = node.height / 12.0;
  let raw_child_size = |child: &DiagramShapeNode| {
    let child_properties = properties.get(child.internal_name.as_str());
    let width = child_properties
      .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::Width))
      .unwrap_or(if child.is_connector {
        default_connector_width
      } else {
        default_child_width
      });
    let height = child_properties
      .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::Height))
      .unwrap_or(if child.is_connector {
        default_connector_height
      } else {
        default_child_height
      });
    (width.max(0.0), height.max(0.0))
  };
  let has_diameter = cycle_constraints
    .iter()
    .any(|c| c.target == dgm::ConstraintValues::Diameter && c.for_name.is_empty());
  if algorithm.center_shape_mapping_first_node
    && let Some(canvas) =
      parent_properties.filter(|p| p.contains_key(&dgm::ConstraintValues::Spacing))
    && radial::fit_grouped_spokes(
      node,
      &algorithm,
      raw_child_size,
      canvas,
      has_diameter,
      constraints,
      rules,
    )
  {
    return;
  }
  if !algorithm.center_shape_mapping_first_node
    && let Some(canvas) =
      parent_properties.filter(|p| p.contains_key(&dgm::ConstraintValues::SiblingSpacing))
  {
    let sizes: Vec<_> = node.children.iter().map(raw_child_size).collect();
    let center = kurbo::Point::new(center_x.into(), center_y.into());
    let frame = kurbo::Rect::from_center_size(
      center,
      kurbo::Size::new(node.width.into(), node.height.into()),
    );
    let sibling_spacing = canvas[&dgm::ConstraintValues::SiblingSpacing];
    if radial::fit_cycle_transitions(node, &algorithm, &sizes, canvas, has_diameter)
      || radial::fit_box_transitions(
        node,
        &algorithm,
        &sizes,
        frame,
        &properties,
        has_diameter,
        constraints,
      )
    {
      return;
    }
    if !has_diameter && radial::fit_sibling_boxes(node, &algorithm, &sizes, center, sibling_spacing)
    {
      return;
    }
  }
  if algorithm.center_shape_mapping_first_node
    && let Some(canvas) =
      parent_properties.filter(|p| p.contains_key(&dgm::ConstraintValues::Spacing))
    && radial::has_radial_ellipses(node)
  {
    let sizes: Vec<_> = node.children.iter().map(raw_child_size).collect();
    if radial::fit_radial_ellipses(node, &algorithm, &sizes, canvas, has_diameter) {
      font_height::fit_linked_label_fonts(
        node,
        &cycle_constraints,
        &properties,
        constraints,
        rules,
        label_fit,
        1.0,
      );
      return;
    }
  }
  if algorithm.center_shape_mapping_first_node
    && parent_properties.is_some_and(|props| props.contains_key(&dgm::ConstraintValues::Spacing))
    && has_radial_spokes(node)
  {
    let sizes: Vec<_> = node.children.iter().map(raw_child_size).collect();
    // Start at the parent width rule. If an eligible label needs to grow,
    // Word restores the preferred widths before fitting the cycle as a group.
    let mut relaxed_constraints = cycle_constraints.clone();
    let mut changed = false;
    for constraint in &mut relaxed_constraints {
      if constraint.target == dgm::ConstraintValues::Width
        && constraint.reference == dgm::ConstraintValues::Width
        && matches!(
          constraint.operator.unwrap_or_default(),
          dgm::BoolOperatorValues::None | dgm::BoolOperatorValues::Equal
        )
        && let Some(child) = node
          .children
          .iter()
          .find(|child| child.internal_name == constraint.for_name)
        && let Some(factor) = child_rule_factor(rules, constraint.target, child)
        && factor != constraint.factor
      {
        constraint.factor = factor;
        changed = true;
      }
    }
    if changed {
      let mut relaxed = properties.clone();
      solve_layout_constraints(&relaxed_constraints, &mut relaxed);
      let relaxed_sizes: Vec<_> = node
        .children
        .iter()
        .zip(&sizes)
        .map(|(child, &(w, h))| {
          let p = &relaxed[&child.internal_name];
          (
            layout_property_value(p, dgm::ConstraintValues::Width).unwrap_or(w),
            layout_property_value(p, dgm::ConstraintValues::Height).unwrap_or(h),
          )
        })
        .collect();
      if radial_label_scale(node, &relaxed_sizes, constraints, rules, label_fit) == Some(1.0)
        && fit_radial_spokes(
          node,
          &algorithm,
          &relaxed_sizes,
          &relaxed[""],
          has_diameter,
          1.0,
        )
      {
        return;
      }
    }
    let scale = radial_label_scale(node, &sizes, constraints, rules, label_fit).unwrap_or(1.0);
    if fit_radial_spokes(
      node,
      &algorithm,
      &sizes,
      &properties[""],
      has_diameter,
      scale,
    ) {
      return;
    }
  }
  let max_raw_width = node
    .children
    .iter()
    .filter(|child| !child.is_connector)
    .map(|child| raw_child_size(child).0)
    .fold(0.0_f32, f32::max);
  let max_raw_height = node
    .children
    .iter()
    .filter(|child| !child.is_connector)
    .map(|child| raw_child_size(child).1)
    .fold(0.0_f32, f32::max);
  let normalized_fraction = if algorithm.center_shape_mapping_first_node {
    0.5
  } else {
    0.25
  };
  let width_scale =
    if max_raw_width > node.width * normalized_fraction && max_raw_width > f32::EPSILON {
      node.width * normalized_fraction / max_raw_width
    } else {
      1.0
    };
  let height_scale =
    if max_raw_height > node.height * normalized_fraction && max_raw_height > f32::EPSILON {
      node.height * normalized_fraction / max_raw_height
    } else {
      1.0
    };
  let uniform_scale = width_scale.min(height_scale);
  let scaled_child_size = |child: &DiagramShapeNode| {
    let (width, height) = raw_child_size(child);
    (
      lo_i32(width * uniform_scale),
      lo_i32(height * uniform_scale),
    )
  };
  let sibling_spacing = parent_properties
    .and_then(|properties| {
      layout_property_value(properties, dgm::ConstraintValues::SiblingSpacing)
        .or_else(|| layout_property_value(properties, dgm::ConstraintValues::Spacing))
    })
    .unwrap_or_default()
    * uniform_scale;
  let max_orbit_width = node
    .children
    .iter()
    .skip(usize::from(algorithm.center_shape_mapping_first_node))
    .filter(|child| !child.is_connector)
    .map(|child| scaled_child_size(child).0)
    .fold(0.0_f32, f32::max)
    .max(default_child_width * uniform_scale);
  let max_orbit_height = node
    .children
    .iter()
    .skip(usize::from(algorithm.center_shape_mapping_first_node))
    .filter(|child| !child.is_connector)
    .map(|child| scaled_child_size(child).1)
    .fold(0.0_f32, f32::max)
    .max(default_child_height * uniform_scale);
  let radius = lo_i32(
    ((diameter - max_orbit_width - sibling_spacing) / 2.0)
      .min((diameter - max_orbit_height - sibling_spacing) / 2.0)
      .max(0.0),
  );
  let mut start = 0usize;
  if algorithm.center_shape_mapping_first_node
    && let Some(center) = node.children.first_mut()
  {
    let (width, height) = scaled_child_size(center);
    center.x = lo_i32(center_x - width / 2.0);
    center.y = lo_i32(center_y - height / 2.0);
    center.width = width;
    center.height = height;
    start = 1;
  }
  let count = node.children.len().saturating_sub(start);
  if count == 0 {
    return;
  }
  let connector_radius = lo_i32(
    radius
      * (algorithm.span_angle / count as f32 / 2.0)
        .to_radians()
        .cos(),
  );
  let connector_angle = if algorithm.span_angle > 0.0 {
    0.0
  } else {
    180.0
  };
  for (index, child) in node.children.iter_mut().skip(start).enumerate() {
    let angle = (index as f32) * algorithm.span_angle / count as f32 + algorithm.start_angle;
    let radians = angle.to_radians();
    let (width, height) = scaled_child_size(child);
    let connection_distance = properties
      .get(child.internal_name.as_str())
      .and_then(|properties| {
        layout_property_value(properties, dgm::ConstraintValues::ConnectionDistance)
      })
      .unwrap_or_default()
      * uniform_scale;
    let current_radius = if child.is_connector {
      connector_radius + connection_distance
    } else {
      radius + connection_distance
    };
    child.x = lo_i32(center_x + current_radius * radians.sin() - lo_i32(width / 2.0));
    // DrawingML cycle angles start at the top of the canvas and advance
    // clockwise in the slide coordinate system.  Y grows downwards, so the
    // cosine component is subtracted (LibreOffice's SmartArt cycle importer
    // uses the same centerY - radius * cos(angle) mapping).
    child.y = lo_i32(center_y - current_radius * radians.cos() - lo_i32(height / 2.0));
    child.width = width;
    child.height = height;
    if algorithm.rotation_path_along_path {
      child.shape_rotation_deg = angle;
    }
    if child.is_connector {
      child.shape_rotation_deg = connector_angle + angle;
      child.connector_angle_deg = connector_angle + angle;
    }
  }
}

fn connector_layout_tree(
  node: &mut DiagramShapeNode,
  algorithm: LayoutAlgorithm,
  constraints: &[DiagramConstraint],
) {
  if !node.is_connector {
    return;
  }
  node.connector_route = algorithm.connector_route;
  // MS-OI29500 §2.1.1639 (ST_ParameterId) gives generated connectors a 2D
  // body and a destination arrow by default. A fitted slot supplies the
  // measured distance between the source and destination.
  let fitted = match node.radial_connector {
    Some(RadialConnector::Fitted {
      label_scale,
      connection_distance,
    }) => Some((connection_distance, label_scale)),
    _ if node.linear_connector_slot => Some((node.width, 1.0)),
    _ => None,
  };
  node.connector_dimension = algorithm
    .connector_dimension
    .unwrap_or(if fitted.is_some() {
      dgm::ConnectorDimensionValues::TwoDimension
    } else {
      dgm::ConnectorDimensionValues::OneDimension
    });
  node.connector_bend_at_end = algorithm.connector_bend_at_end;
  node.connector_begin_arrow = algorithm.connector_begin_arrow;
  node.connector_end_arrow = algorithm.connector_end_arrow.unwrap_or(fitted.is_some());
  node.connector_begin_points = connector_point_set_name(algorithm.connector_begin_points);
  node.connector_end_points = connector_point_set_name(algorithm.connector_end_points);
  node.connector_source_node = algorithm.connector_source_node;
  node.connector_destination_node = algorithm.connector_destination_node;
  node.connector_route_shortest_distance = algorithm.connector_route_shortest_distance;
  if node.linear_connector_slot {
    node.shape_rotation_deg += node.connector_angle_deg;
  }
  let node_name = node.internal_name.as_str();
  let mut applicable_constraints: Vec<_> = constraints
    .iter()
    .filter(|constraint| {
      (constraint.for_name.is_empty() || constraint.for_name == node_name)
        && (!node.linear_connector_slot || constraint.target != dgm::ConstraintValues::Width)
        && constraint
          .point_type
          .is_none_or(|point_type| diagram_element_type_matches(node.data_node_type, point_type))
        && constraint
          .relationship
          .is_none_or(|relationship| relationship != dgm::ConstraintRelationshipValues::Child)
    })
    .cloned()
    .collect();
  applicable_constraints.extend(
    node
      .direct_constraints
      .iter()
      .filter(|constraint| {
        direct_constraint_applies_to_node(constraint, node)
          && (!node.linear_connector_slot || constraint.target != dgm::ConstraintValues::Width)
      })
      .cloned(),
  );
  let resolved = connector_properties(node, &applicable_constraints, fitted.map(|(gap, _)| gap));
  let mut width = resolved(dgm::ConstraintValues::Width)
    .unwrap_or(node.width)
    .max(0.0);
  let height = resolved(dgm::ConstraintValues::Height)
    .unwrap_or(node.height)
    .max(0.0);
  let mut drawn_height = height;
  if let Some((gap, label_scale)) = fitted {
    let head = resolved(dgm::ConstraintValues::ArrowheadHeight).unwrap_or(height);
    let stem = resolved(dgm::ConstraintValues::StemThickness)
      .unwrap_or(0.6 * height)
      .max(0.0);
    let head_length = resolved(dgm::ConstraintValues::ArrowheadWidth)
      .unwrap_or(0.5 * height)
      .max(0.0);
    let begin = resolved(dgm::ConstraintValues::BeginningPadding)
      .unwrap_or(if node.linear_connector_slot {
        0.0
      } else {
        RADIAL_BEGIN_PAD * gap
      })
      .max(0.0);
    let end = resolved(dgm::ConstraintValues::EndPadding)
      .unwrap_or(if node.linear_connector_slot {
        0.0
      } else {
        RADIAL_END_PAD * gap
      })
      .max(0.0);
    width = (gap - begin - end).max(0.0);
    // Even when the two padded ends cross, Word places the zero-length
    // connector at their midpoint.
    let offset = 0.5 * (begin - end);
    let (sin, cos) = node.connector_angle_deg.to_radians().sin_cos();
    node.x += cos * offset;
    node.y += sin * offset;
    drawn_height = block_connector_geometry(
      node,
      width,
      head * label_scale,
      stem * label_scale,
      head_length * label_scale,
    );
  } else if matches!(node.radial_connector, Some(RadialConnector::BetweenGroups)) {
    width = node.width;
    drawn_height = node.height;
  }
  node.resize_about_center(width, drawn_height);
  if fitted.is_some() && node.connector_dimension == dgm::ConnectorDimensionValues::OneDimension {
    // The padded line runs along the slot's width, including when the head
    // makes the slot taller than it is wide.
    let (sin, cos) = node.connector_angle_deg.to_radians().sin_cos();
    let (dx, dy) = (width * cos, width * sin);
    node.connector_start_override = Some(((width - dx) / 2.0, (drawn_height - dy) / 2.0));
    node.connector_end_override = Some(((width + dx) / 2.0, (drawn_height + dy) / 2.0));
  } else {
    node.connector_beginning_padding = resolved(dgm::ConstraintValues::BeginningPadding)
      .unwrap_or_default()
      .max(0.0);
    node.connector_end_padding = resolved(dgm::ConstraintValues::EndPadding)
      .unwrap_or_default()
      .max(0.0);
  }
  node.connector_bending_distance = resolved(dgm::ConstraintValues::BendingDistance)
    .unwrap_or_default()
    .abs();
  drop(resolved);
  if fitted.is_some()
    && node.connector_dimension == dgm::ConnectorDimensionValues::TwoDimension
    && node.preset_geometry.is_some()
    && let Some(index) = connector_label_index(node)
  {
    let rotation = shape_rotation_degrees(node);
    // The child owns the text layout of this transition. Its preset frame
    // follows the fitted arrow and is laid out once with the child's tx.
    let label = &mut node.children[index];
    label.x = 0.0;
    label.y = 0.0;
    label.width = node.width;
    label.height = node.height;
    label.shape_rotation_deg = rotation;
    label.connector_dimension = node.connector_dimension;
    label.preset_geometry.clone_from(&node.preset_geometry);
    // Transition bindings have no semantic depth. The tx algorithm still
    // treats paragraphs without a level as level zero.
    for paragraph in &mut label.text_body.paragraphs {
      paragraph.apply_binding_depth(0);
    }
    node.text_body = DiagramTextBody::default();
  }
  // A fitted upright hierarchy supplies the physical gap. A spacing reference
  // follows that gap, while a literal bend distance stays in drawing units.
  if let Some(hierarchy::Connector::Bus { y: bus, gap }) = node.hierarchy_connector
    && node.size_constraints_applied
    && node.connector_route == DiagramConnectorRoute::Bend
    && node.connector_begin_points.as_deref() == Some("bCtr")
    && node.connector_end_points.as_deref() == Some("tCtr")
  {
    let gap = gap.abs();
    let bend = applicable_constraints
      .iter()
      .rev()
      .find(|c| c.target == dgm::ConstraintValues::BendingDistance);
    let distance = match bend {
      Some(c) if c.reference == dgm::ConstraintValues::Spacing && c.ref_for_name.is_empty() => {
        gap * c.factor
      }
      Some(_) => node.connector_bending_distance,
      None => gap,
    }
    .clamp(0.0, gap);
    node.connector_bending_distance = if node.connector_bend_at_end {
      gap - distance
    } else {
      distance
    };
    // Earlier rows can lie between the source panel and this group's gap.
    if let Some((_, start)) = node.connector_start_override {
      let gap_start = bus - gap * 0.5;
      node.connector_bending_distance += (gap_start - (node.y + start)).max(0.0);
    }
    // A resolved zero starts horizontally at the parent. The middle-of-gap
    // fallback only applies to connectors that still need an attachment.
    node.connector_bend_at_end = false;
    node.hierarchy_connector = None;
  }
  if node.data_node_type == Some(dgm::ElementValues::SiblingTransition)
    && node.draws_geometry()
    && (node.connector_route == DiagramConnectorRoute::Straight
      || (matches!(
        node.connector_route,
        DiagramConnectorRoute::Curve | DiagramConnectorRoute::LongCurve
      ) && applicable_constraints.iter().any(|c| {
        c.target == dgm::ConstraintValues::Diameter
          && c.reference == dgm::ConstraintValues::ConnectionDistance
      })))
    && node.connector_source_node.is_some()
    && node.connector_destination_node.is_some()
    && algorithm.connector_dimension != Some(dgm::ConnectorDimensionValues::Custom)
    && has_generated_connector_geometry(node)
  {
    node.linear_connector = Some(Box::new(linear::NamedConnector {
      constraints: applicable_constraints,
      dimension: algorithm
        .connector_dimension
        .unwrap_or(dgm::ConnectorDimensionValues::TwoDimension),
      end_arrow: algorithm.connector_end_arrow.unwrap_or(true),
    }));
  }
}

fn connector_label_index(node: &DiagramShapeNode) -> Option<usize> {
  node.children.iter().position(|label| {
    label.hidden_geometry
      && label.is_connector
      && label.text_order == node.text_order
      && !label.text_body.is_empty()
      && label
        .algorithms
        .iter()
        .any(|alg| alg.kind == dgm::AlgorithmValues::Text)
  })
}

fn connector_properties<'a>(
  node: &DiagramShapeNode,
  constraints: &'a [DiagramConstraint],
  connection_distance: Option<f32>,
) -> impl Fn(dgm::ConstraintValues) -> Option<f32> + use<'a> {
  use dgm::ConstraintValues as C;
  let node_name = node.internal_name.clone();
  let mut base_properties = HashMap::from([
    (dgm::ConstraintValues::Width, node.width),
    (dgm::ConstraintValues::Height, node.height),
    (dgm::ConstraintValues::Left, 0.0),
    (dgm::ConstraintValues::Top, 0.0),
    (dgm::ConstraintValues::Right, node.width),
    (dgm::ConstraintValues::Bottom, node.height),
  ]);
  let connection_distance = connection_distance.or(match node.radial_connector {
    Some(RadialConnector::Fitted {
      connection_distance,
      ..
    }) => Some(connection_distance),
    _ => None,
  });
  if let Some(gap) = connection_distance {
    base_properties.insert(C::ArrowheadHeight, node.height);
    base_properties.insert(C::ConnectionDistance, gap);
  }
  let mut properties = HashMap::from([
    (String::new(), base_properties.clone()),
    (node_name.clone(), base_properties),
  ]);
  let measured_distance = |c: &DiagramConstraint| {
    connection_distance.is_some()
      && c.target == C::ConnectionDistance
      && c.reference == C::None
      && !c.has_value
  };
  if constraints.iter().any(measured_distance) {
    // An empty connDist declaration makes the measured distance available.
    let authored: Vec<_> = constraints
      .iter()
      .filter(|c| !measured_distance(c))
      .cloned()
      .collect();
    solve_layout_constraints(&authored, &mut properties);
  } else {
    solve_layout_constraints(constraints, &mut properties);
  }
  move |target| {
    let named_target = constraints
      .iter()
      .any(|constraint| constraint.for_name == node_name && constraint.target == target);
    let named = properties
      .get(node_name.as_str())
      .and_then(|properties| layout_property_value(properties, target));
    let parent = properties
      .get("")
      .and_then(|properties| layout_property_value(properties, target));
    if named_target {
      named.or(parent)
    } else {
      parent.or(named)
    }
  }
}

fn has_generated_connector_geometry(node: &DiagramShapeNode) -> bool {
  node.preset_geometry.is_none()
    && node
      .shape_properties
      .as_deref()
      .is_none_or(|p| p.shape_properties_choice1.is_none())
}

fn block_connector_geometry(
  node: &mut DiagramShapeNode,
  width: f32,
  head: f32,
  stem: f32,
  head_length: f32,
) -> f32 {
  let block = node.connector_dimension == dgm::ConnectorDimensionValues::TwoDimension;
  let preset = if block {
    match (node.connector_begin_arrow, node.connector_end_arrow) {
      (true, true) => a::ShapeTypeValues::LeftRightArrow,
      (true, false) => a::ShapeTypeValues::LeftArrow,
      (false, true) => a::ShapeTypeValues::RightArrow,
      (false, false) => a::ShapeTypeValues::Rectangle,
    }
  } else {
    a::ShapeTypeValues::Rectangle
  };
  let height = if block && preset == a::ShapeTypeValues::Rectangle {
    stem
  } else {
    head.max(stem)
  };
  if node.connector_dimension != dgm::ConnectorDimensionValues::OneDimension
    && has_generated_connector_geometry(node)
  {
    let adjust_value_list = (preset != a::ShapeTypeValues::Rectangle && width.min(height) > 0.0)
      .then(|| {
        let tip = head_length.min(0.5 * width);
        let ratios = [stem / height, tip / width.min(height)];
        a::AdjustValueList {
          shape_guide: ratios
            .into_iter()
            .enumerate()
            .filter_map(|(i, value)| {
              drawingml_preset_data::normalized_adjustment(preset, i + 1, f64::from(value))
            })
            .collect(),
        }
      });
    node.preset_geometry = Some(Box::new(a::PresetGeometry {
      preset,
      adjust_value_list,
      ..Default::default()
    }));
  }
  height
}

fn pyramid_layout_tree(node: &mut DiagramShapeNode, algorithm: LayoutAlgorithm) {
  if node.children.is_empty() || node.width == 0.0 || node.height == 0.0 {
    return;
  }
  let count = node.children.len();
  let child_height = node.height / count as f32;
  for (index, child) in node.children.iter_mut().enumerate() {
    child.x = 0.0;
    child.y = if algorithm.linear_direction == LinearDirection::Bottom {
      node.height - (index + 1) as f32 * child_height
    } else {
      index as f32 * child_height
    };
    child.width = node.width;
    child.height = child_height;
  }
}

fn hierarchy_layout_tree(
  node: &mut DiagramShapeNode,
  algorithm: LayoutAlgorithm,
  constraints: &[DiagramConstraint],
) {
  if node.children.is_empty() || node.width == 0.0 || node.height == 0.0 {
    return;
  }

  let direction = if algorithm.kind == dgm::AlgorithmValues::HierarchyRoot
    || algorithm.child_direction == Some(dgm::ChildDirectionValues::Vertical)
  {
    LinearDirection::Top
  } else if algorithm.child_direction == Some(dgm::ChildDirectionValues::Horizontal)
    && matches!(
      algorithm.linear_direction,
      LinearDirection::Top | LinearDirection::Bottom
    )
  {
    LinearDirection::Left
  } else {
    algorithm.linear_direction
  };
  let mut count = node.children.len();
  if algorithm.kind == dgm::AlgorithmValues::HierarchyChild {
    count = node
      .children
      .iter()
      .filter(|child| !child.is_connector)
      .count();
  }
  if count == 0 {
    return;
  }

  let node_name = node.internal_name.clone();
  let mut constraint_properties = HashMap::from([(
    String::new(),
    HashMap::from([
      (dgm::ConstraintValues::Width, node.width),
      (dgm::ConstraintValues::Height, node.height),
    ]),
  )]);
  solve_layout_constraints(constraints, &mut constraint_properties);
  let resolved_constraint = |target| {
    constraint_properties
      .get(node_name.as_str())
      .and_then(|properties| layout_property_value(properties, target))
      .or_else(|| {
        constraint_properties
          .get("")
          .and_then(|properties| layout_property_value(properties, target))
      })
  };
  let reference_extent = constraint_properties
    .values()
    .flat_map(|properties| {
      [
        layout_property_value(properties, dgm::ConstraintValues::Width),
        layout_property_value(properties, dgm::ConstraintValues::Height),
      ]
    })
    .flatten()
    .filter(|value| value.is_finite() && *value > f32::EPSILON)
    .fold(node.width.max(node.height), f32::max);
  let spacing_ratio = |target, fallback: f32| {
    resolved_constraint(target)
      .or_else(|| resolved_constraint(dgm::ConstraintValues::Spacing))
      .map(|spacing| spacing / reference_extent)
      .or_else(|| {
        constraints.iter().rev().find_map(|constraint| {
          (constraint.target == target
            && (constraint.for_name.is_empty() || constraint.for_name == node_name)
            && matches!(
              constraint.reference,
              dgm::ConstraintValues::Width | dgm::ConstraintValues::Height
            )
            && constraint.factor.is_finite())
          .then_some(constraint.factor)
        })
      })
      .unwrap_or(fallback)
      .clamp(-0.9, 4.0)
  };
  let primary_spacing = spacing_ratio(dgm::ConstraintValues::SiblingSpacing, 0.1);
  let secondary_spacing = spacing_ratio(dgm::ConstraintValues::SecondarySiblingSpacing, 0.3);
  let (space_width, space_height) =
    if matches!(direction, LinearDirection::Left | LinearDirection::Right) {
      (primary_spacing, secondary_spacing)
    } else {
      (secondary_spacing, primary_spacing)
    };
  if algorithm.kind == dgm::AlgorithmValues::HierarchyRoot && count == 3 {
    let assistant_index = node
      .children
      .iter()
      .position(|child| child_contains_data_node_type(child, dgm::ElementValues::Assistant));
    if assistant_index == Some(2)
      && !child_contains_data_node_type(&node.children[1], dgm::ElementValues::Assistant)
    {
      node.children.swap(1, 2);
    }
  }

  let horizontal_shapes_count = if algorithm.secondary_linear_direction == LinearDirection::Top {
    2
  } else if matches!(direction, LinearDirection::Left | LinearDirection::Right) {
    count
  } else {
    1
  };
  let vertical_count = vertical_shapes_count(node).max(1);
  let mut child_width = lo_i32(
    node.width
      / (horizontal_shapes_count as f32 + (horizontal_shapes_count - 1) as f32 * space_width),
  );
  let child_height =
    lo_i32(node.height / (vertical_count as f32 + (vertical_count - 1) as f32 * space_height));
  let connector_width = 1.0;
  let connector_height = child_height;
  let mut x = 0.0;
  let mut y = 0.0;
  if algorithm.kind == dgm::AlgorithmValues::HierarchyChild && horizontal_shapes_count == 1 {
    let child_indent = 0.1;
    x = lo_i32(child_width * child_indent);
    child_width = lo_i32(child_width * (1.0 - 2.0 * child_indent));
  }

  let mut index = 0usize;
  let mut row_height = 0.0_f32;
  for child in &mut node.children {
    child.x = x;
    child.y = y;
    if algorithm.kind == dgm::AlgorithmValues::HierarchyChild && child.is_connector {
      child.width = connector_width;
      child.height = connector_height;
      continue;
    }

    let child_vertical_count = vertical_shapes_count(child).max(1);
    let height = lo_i32(
      child_height
        * (child_vertical_count as f32 + (child_vertical_count - 1) as f32 * space_height),
    );
    child.width = child_width;
    child.height = height;

    if matches!(direction, LinearDirection::Top | LinearDirection::Bottom) {
      child.x = child_cross_axis_offset(
        node.width,
        child.width,
        algorithm
          .child_alignment
          .or(algorithm.secondary_child_alignment),
        algorithm.node_horizontal_alignment,
        false,
      );
    } else {
      child.y = child_cross_axis_offset(
        node.height,
        child.height,
        algorithm
          .child_alignment
          .or(algorithm.secondary_child_alignment),
        algorithm.node_vertical_alignment,
        true,
      );
    }

    if matches!(direction, LinearDirection::Top | LinearDirection::Bottom) {
      y += lo_i32(height + child_height * space_height);
    } else {
      x += lo_i32(child_width + child_width * space_width);
    }
    row_height = row_height.max(height);

    if algorithm.secondary_linear_direction == LinearDirection::Top && index % 2 == 1 {
      x = 0.0;
      y += lo_i32(row_height + child_height * space_height);
      row_height = 0.0;
    }
    index += 1;
  }
  if direction == LinearDirection::Right {
    for child in &mut node.children {
      child.x = node.width - child.x - child.width;
    }
  }
  if direction == LinearDirection::Bottom {
    for child in &mut node.children {
      child.y = node.height - child.y - child.height;
    }
  }
  let alignment_offset = resolved_constraint(dgm::ConstraintValues::AlignmentOffset)
    .filter(|offset| offset.is_finite())
    .map(|offset| offset.clamp(0.0, 1.0));
  let (horizontal, vertical) = algorithm
    .hierarchy_alignment
    .map(hierarchy_axis_alignments)
    .unwrap_or_default();
  align_children_in_parent(node, horizontal, vertical, alignment_offset, None);
}

fn vertical_shapes_count(node: &DiagramShapeNode) -> usize {
  let Some(algorithm) = node.algorithms.last().cloned() else {
    return if node.is_connector { 0 } else { 1 };
  };
  if node.children.is_empty() {
    return if node.is_connector { 0 } else { 1 };
  }
  let direction = if algorithm.kind == dgm::AlgorithmValues::HierarchyRoot
    || algorithm.child_direction == Some(dgm::ChildDirectionValues::Vertical)
  {
    LinearDirection::Top
  } else if algorithm.child_direction == Some(dgm::ChildDirectionValues::Horizontal)
    && matches!(
      algorithm.linear_direction,
      LinearDirection::Top | LinearDirection::Bottom
    )
  {
    LinearDirection::Left
  } else {
    algorithm.linear_direction
  };
  if matches!(direction, LinearDirection::Top | LinearDirection::Bottom) {
    node.children.iter().map(vertical_shapes_count).sum()
  } else if matches!(direction, LinearDirection::Left | LinearDirection::Right)
    && algorithm.secondary_linear_direction == LinearDirection::Top
  {
    node
      .children
      .iter()
      .map(vertical_shapes_count)
      .sum::<usize>()
      .div_ceil(2)
  } else {
    node
      .children
      .iter()
      .map(vertical_shapes_count)
      .max()
      .unwrap_or(1)
  }
}

fn child_contains_data_node_type(
  node: &DiagramShapeNode,
  data_node_type: dgm::ElementValues,
) -> bool {
  node.data_node_type == Some(data_node_type)
    || node
      .children
      .iter()
      .any(|child| child_contains_data_node_type(child, data_node_type))
}

// Empty `sp` elements can own an authored inter-node width. An ordinary
// visible shape using `sp` is a no-op shape, not a spacer (ECMA §21.4.7.1).
fn is_pure_sibling_space(node: &DiagramShapeNode) -> bool {
  node.data_node_type == Some(dgm::ElementValues::SiblingTransition) && is_layout_space(node)
}

fn is_layout_space(node: &DiagramShapeNode) -> bool {
  node.is_empty_group()
    && node
      .algorithms
      .iter()
      .any(|algorithm| algorithm.kind == dgm::AlgorithmValues::Space)
}

fn authored_snake_slots(
  node: &DiagramShapeNode,
  algorithm: &LayoutAlgorithm,
  constraints: &[DiagramConstraint],
) -> Option<(Vec<(f32, f32)>, f32)> {
  // Solve explicit sizes for a single leaf or a row of leaves with authored
  // interstitial spaces. Padding and explicit alignments need their own bounds.
  if algorithm.flow_direction != dgm::FlowDirectionValues::Row
    || algorithm.horizontal_alignment.is_some()
    || algorithm.vertical_alignment.is_some()
    || (node.children.len() > 1 && algorithm.offset == dgm::OffsetValues::Offset)
    || !node.width.is_finite()
    || node.width <= 0.0
    || !node.height.is_finite()
    || node.height <= 0.0
    || node.children.len().is_multiple_of(2)
  {
    return None;
  }
  for (index, child) in node.children.iter().enumerate() {
    if index % 2 == 1 {
      if !is_pure_sibling_space(child) {
        return None;
      }
    } else if !child.has_geometry
      || !child.children.is_empty()
      || !diagram_element_type_matches(child.data_node_type, dgm::ElementValues::Node)
    {
      return None;
    }
    // A child-authored coordinate basis is handled by normalized_children
    // below. Do not change that path's parent/direct constraint precedence.
    if child.direct_constraints.iter().any(|constraint| {
      !matches!(
        constraint.target,
        dgm::ConstraintValues::PrimaryFontSize
          | dgm::ConstraintValues::SecondaryFontSize
          | dgm::ConstraintValues::LeftMargin
          | dgm::ConstraintValues::RightMargin
          | dgm::ConstraintValues::TopMargin
          | dgm::ConstraintValues::BottomMargin
      )
    }) {
      return None;
    }
  }
  let expanded = expand_constraints_for_children(node, constraints);
  if expanded.iter().any(|constraint| {
    !matches!(
      constraint.target,
      dgm::ConstraintValues::Width
        | dgm::ConstraintValues::Height
        | dgm::ConstraintValues::Spacing
        | dgm::ConstraintValues::PrimaryFontSize
        | dgm::ConstraintValues::SecondaryFontSize
        | dgm::ConstraintValues::LeftMargin
        | dgm::ConstraintValues::RightMargin
        | dgm::ConstraintValues::TopMargin
        | dgm::ConstraintValues::BottomMargin
    )
  }) {
    return None;
  }
  let constraints = expanded
    .into_iter()
    .filter(|constraint| {
      matches!(
        constraint.target,
        dgm::ConstraintValues::Width
          | dgm::ConstraintValues::Height
          | dgm::ConstraintValues::Spacing
      )
    })
    .collect::<Vec<_>>();
  // Start with only the actual canvas. Seeding missing child dimensions from
  // the canvas would let unresolved references masquerade as authored sizes.
  let mut properties = HashMap::from([(
    String::new(),
    HashMap::from([
      (dgm::ConstraintValues::Width, node.width),
      (dgm::ConstraintValues::Height, node.height),
    ]),
  )]);
  solve_layout_constraints(&constraints, &mut properties);
  let mut sizes = Vec::with_capacity(node.children.len());
  for child in &node.children {
    let values = properties.get(&child.internal_name)?;
    let width = layout_property_value(values, dgm::ConstraintValues::Width)?;
    if !width.is_finite() || width < 0.0 {
      return None;
    }
    if is_pure_sibling_space(child) {
      if layout_property_value(values, dgm::ConstraintValues::Height).is_some() {
        return None;
      }
      // The authored extent is along the row only. An invisible space must
      // not inherit the canvas height and enlarge the row's cross-axis bounds.
      sizes.push((width, 0.0));
    } else {
      let height = layout_property_value(values, dgm::ConstraintValues::Height)?;
      if width == 0.0 || !height.is_finite() || height <= 0.0 {
        return None;
      }
      sizes.push((width, height));
    }
  }
  if sizes.len() == 1 {
    return Some((sizes, 0.0));
  }
  let spacing = layout_property_value(properties.get("")?, dgm::ConstraintValues::Spacing)?;
  (spacing.is_finite() && spacing >= 0.0).then_some((sizes, spacing))
}

fn snake_layout_tree(
  node: &mut DiagramShapeNode,
  algorithm: LayoutAlgorithm,
  constraints: &[DiagramConstraint],
) {
  if snake::layout_composite_slots(node, &algorithm, constraints).is_some() {
    return;
  }
  if let Some((sizes, spacing)) = authored_snake_slots(node, &algorithm, constraints) {
    if let [(width, height)] = sizes.as_slice() {
      let scale = layout_fit_scale(node.width, f64::from(*width))
        .min(layout_fit_scale(node.height, f64::from(*height)));
      let child = &mut node.children[0];
      child.width = width * scale;
      child.height = height * scale;
      child.x = (node.width - child.width) * 0.5;
      child.y = (node.height - child.height) * 0.5;
      child.size_constraints_applied = true;
    } else {
      layout_normalized_snake_slots(node, &algorithm, &sizes, Some(spacing));
    }
    return;
  }
  // A rejected or unresolved spacer layout retains exactly the prior pruning
  // behavior; structural gaps must never become legacy equal-sized cells.
  node.children.retain(|child| !child.is_empty_group());
  if node.children.is_empty() || node.width == 0.0 || node.height == 0.0 {
    return;
  }

  let child_aspect_ratio = node
    .children
    .first()
    .map(|child| child.aspect_ratio)
    .unwrap_or(0.0);
  let mut shape_width = node.width;
  let shape_height = node.height;
  if child_aspect_ratio != 0.0
    && shape_height != 0.0
    && child_aspect_ratio < shape_width / shape_height
  {
    shape_width = shape_height * child_aspect_ratio;
  }

  let mut snake_constraints = expand_constraints_for_children(node, constraints);
  // A child can define its own coordinate basis (commonly w=1, h=w*ar)
  // while the containing snake constrains its allocated width. Resolve that
  // basis in the parent's units before choosing rows; it is not a 1 mm slot.
  let parent_sizes = snake_constraints
    .iter()
    .filter(|constraint| {
      matches!(
        constraint.target,
        dgm::ConstraintValues::Width | dgm::ConstraintValues::Height
      ) && (constraint.reference != dgm::ConstraintValues::None || constraint.has_value)
    })
    .map(|constraint| (constraint.for_name.clone(), constraint.target))
    .collect::<HashSet<_>>();
  let normalized_children = node.children.iter().any(|child| {
    child.direct_constraints.iter().any(|direct| {
      direct_constraint_applies_to_node(direct, child)
        && direct.reference == dgm::ConstraintValues::None
        && direct.has_value
        && parent_sizes.contains(&(child.internal_name.clone(), direct.target))
    })
  });
  let mut properties_by_name: HashMap<String, HashMap<dgm::ConstraintValues, f32>> = HashMap::new();
  properties_by_name.insert(
    String::new(),
    HashMap::from([
      (dgm::ConstraintValues::Width, shape_width),
      (dgm::ConstraintValues::Height, shape_height),
    ]),
  );
  for child in &node.children {
    properties_by_name
      .entry(child.internal_name.clone())
      .or_insert_with(|| {
        HashMap::from([
          (dgm::ConstraintValues::Width, shape_width),
          (dgm::ConstraintValues::Height, shape_height),
        ])
      });
    for direct in &child.direct_constraints {
      if normalized_children
        && (!direct_constraint_applies_to_node(direct, child)
          || !matches!(
            direct.target,
            dgm::ConstraintValues::Width | dgm::ConstraintValues::Height
          )
          || parent_sizes.contains(&(child.internal_name.clone(), direct.target)))
      {
        continue;
      }
      let mut direct = direct.clone();
      if direct.for_name.is_empty() {
        direct.for_name.clone_from(&child.internal_name);
      }
      if direct.ref_for_name.is_empty() && direct.reference != dgm::ConstraintValues::None {
        direct.ref_for_name.clone_from(&child.internal_name);
      }
      snake_constraints.push(direct);
    }
  }
  solve_layout_constraints(&snake_constraints, &mut properties_by_name);

  let shape_sizes: Vec<(f32, f32)> = node
    .children
    .iter()
    .map(|child| {
      let properties = properties_by_name.get(child.internal_name.as_str());
      (
        properties
          .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::Width))
          .unwrap_or(shape_width)
          .max(0.0),
        properties
          .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::Height))
          .unwrap_or(shape_height)
          .max(0.0),
      )
    })
    .collect();
  let shape_widths: Vec<f32> = shape_sizes.iter().map(|size| size.0).collect();

  let spacing_value = properties_by_name
    .get("")
    .and_then(|properties| layout_property_value(properties, dgm::ConstraintValues::Spacing));
  let normalized_spacing = spacing_value
    .map(|spacing| spacing / shape_width.max(f32::EPSILON))
    .filter(|spacing| spacing.is_finite())
    .map(|spacing| spacing.clamp(-0.9, 4.0));
  let space_from_constraints = normalized_spacing.is_some();
  let space_from_constraint = normalized_spacing.unwrap_or(1.0);
  if normalized_children {
    layout_normalized_snake_slots(
      node,
      &algorithm,
      &shape_sizes,
      normalized_spacing.map(|spacing| spacing * shape_width),
    );
    return;
  }
  let (increment_x, increment_y) = match algorithm.grow_direction {
    GrowDirection::TopLeft => (1.0, 1.0),
    GrowDirection::TopRight => (-1.0, 1.0),
    GrowDirection::BottomLeft => (1.0, -1.0),
    GrowDirection::BottomRight => (-1.0, -1.0),
  };

  let count = node.children.len();
  let space = if space_from_constraints {
    space_from_constraint
  } else {
    0.3
  };
  let grid_aspect_ratio = 0.54;
  let mut columns = 1usize;
  let mut rows = 1usize;
  if child_aspect_ratio != 0.0 && count as f32 <= child_aspect_ratio {
    rows = count;
  } else {
    for candidate_rows in 1..count {
      let candidate_columns = count.div_ceil(candidate_rows);
      rows = candidate_rows;
      columns = candidate_columns;
      let row_width: f32 = shape_widths.iter().take(candidate_columns).sum();
      if row_width != 0.0 && shape_height * candidate_rows as f32 / row_width >= grid_aspect_ratio {
        break;
      }
    }
  }
  match algorithm.breakpoint {
    dgm::BreakpointValues::Fixed => {
      columns = algorithm.breakpoint_fixed_value.min(count).max(1);
      rows = count.div_ceil(columns);
    }
    dgm::BreakpointValues::Balanced => {
      let canvas_aspect = (node.width / node.height.max(f32::EPSILON)).max(f32::EPSILON);
      columns = ((count as f32 * canvas_aspect).sqrt().ceil() as usize).clamp(1, count.max(1));
      rows = count.div_ceil(columns);
    }
    dgm::BreakpointValues::EndCanvas => {}
  }
  let max_row_width = shape_widths
    .chunks(columns.max(1))
    .map(|row| row.iter().sum())
    .fold(0.0_f32, f32::max);

  let mut child_width = lo_i32(node.width / (columns as f32 + (columns - 1) as f32 * space));
  let mut child_height = lo_i32(child_width * grid_aspect_ratio);
  if columns == 1 && rows > 1 {
    let mut num_spaces = -1.0;
    if space_from_constraints {
      num_spaces += 4.0;
    }
    child_height = lo_i32(node.height / (rows as f32 + (rows as f32 + num_spaces) * space));
    if child_aspect_ratio > 1.0 {
      child_width = node.width.min(lo_i32(child_height * child_aspect_ratio));
    }
  }

  let mut x = if increment_x == -1.0 {
    node.width - child_width
  } else {
    0.0
  };
  let mut y = if increment_y == -1.0 {
    node.height - child_height
  } else if space_from_constraints && algorithm.flow_direction == dgm::FlowDirectionValues::Column {
    child_height * space * 2.0
  } else {
    0.0
  };
  let start_x = x;
  let mut column_index = 0usize;
  let mut row_height = 0.0_f32;
  let widths_from_constraints = shape_widths
    .windows(2)
    .any(|widths| (widths[0] - widths[1]).abs() > f32::EPSILON);
  let row_width_sums: Vec<f32> = shape_widths
    .chunks(columns.max(1))
    .map(|row| row.iter().sum())
    .collect();
  for (index, child) in node.children.iter_mut().enumerate() {
    child.x = x;
    child.y = y;
    let mut current_width = child_width;
    let mut current_height = child_height;
    if widths_from_constraints && max_row_width != 0.0 {
      let row = index / columns.max(1);
      let row_length = count.saturating_sub(row * columns).min(columns);
      let gap = child_width * space;
      let available_width = (node.width - gap * row_length.saturating_sub(1) as f32).max(0.0);
      let row_width = row_width_sums.get(row).copied().unwrap_or(max_row_width);
      current_width = lo_i32(available_width * shape_widths[index] / row_width.max(f32::EPSILON));
      let raw_size = shape_sizes[index];
      if raw_size.0 > f32::EPSILON && raw_size.1 > f32::EPSILON {
        current_height = lo_i32(current_width * raw_size.1 / raw_size.0);
      }
    }
    if child_aspect_ratio != 0.0 {
      current_height = lo_i32(current_width / child_aspect_ratio).min(lo_i32(
        node.height / (rows as f32 + (rows - 1) as f32 * space),
      ));
    }
    row_height = row_height.max(current_height);
    child.width = current_width;
    child.height = current_height;

    let placed = index + 1;
    match algorithm.continue_direction {
      ContinueDirection::SameDirection => {
        if placed % columns == 0 || placed / columns + 1 != rows {
          x += increment_x * lo_i32(current_width + space * current_width);
        }
        column_index += 1;
        if column_index == columns {
          if (placed + 1) % columns != 0
            && placed + 1 >= 3
            && (placed + 1) / columns + 1 == rows
            && count != rows * columns
          {
            x = if widths_from_constraints {
              start_x
            } else {
              start_x + lo_i32(increment_x * (current_width + space * current_width)) / 2.0
            };
          } else {
            x = start_x;
          }
          y += increment_y * lo_i32(row_height + space * row_height);
          column_index = 0;
          row_height = 0.0;
        }
        if placed % columns != 0 && placed >= 3 && placed / columns + 1 == rows {
          x += increment_x * lo_i32(current_width + space * current_width);
        }
      }
      ContinueDirection::ReverseDirection => {
        if (placed % columns == 0 || placed / columns + 1 != rows)
          && !(placed / columns + 1).is_multiple_of(2)
        {
          x += lo_i32(current_width + space * current_width);
        } else if placed % columns != 0 && placed / columns + 1 != rows {
          x -= lo_i32(current_width + space * current_width);
        }
        column_index += 1;
        if column_index == columns {
          if (placed + 1) % columns != 0
            && placed + 1 >= 4
            && (placed + 1) / columns + 1 == rows
            && count != rows * columns
            && (placed / columns + 1).is_multiple_of(2)
          {
            x -= current_width * 3.0 / 2.0;
          } else if (placed + 1) % columns != 0
            && placed + 1 >= 4
            && (placed + 1) / columns + 1 == rows
            && count != rows * columns
            && !(placed / columns + 1).is_multiple_of(2)
          {
            x = start_x + lo_i32(increment_x * (current_width + space * current_width)) / 2.0;
          } else if !(placed / columns + 1).is_multiple_of(2) {
            x = start_x;
          }
          y += increment_y * lo_i32(child_height + space * child_height);
          column_index = 0;
        }
        if placed % columns != 0
          && placed >= 3
          && placed / columns + 1 == rows
          && (placed / columns + 1).is_multiple_of(2)
        {
          x -= increment_x * lo_i32(current_width + space * current_width);
        } else if placed % columns != 0
          && placed >= 3
          && placed / columns + 1 == rows
          && !(placed / columns + 1).is_multiple_of(2)
        {
          x += increment_x * lo_i32(current_width + space * current_width);
        }
      }
    }
  }
  if algorithm.offset == dgm::OffsetValues::Offset {
    for (index, child) in node.children.iter_mut().enumerate() {
      let line = index / columns.max(1);
      if line.is_multiple_of(2) {
        continue;
      }
      child.x += increment_x * child.width * 0.5;
    }
  }
  if algorithm.flow_direction == dgm::FlowDirectionValues::Column {
    for child in &mut node.children {
      let old_x = child.x;
      let old_y = child.y;
      let old_width = child.width;
      let old_height = child.height;
      child.x = old_y / node.height.max(f32::EPSILON) * node.width;
      child.y = old_x / node.width.max(f32::EPSILON) * node.height;
      child.width = old_height / node.height.max(f32::EPSILON) * node.width;
      child.height = old_width / node.width.max(f32::EPSILON) * node.height;
    }
  }
}

fn layout_normalized_snake_slots(
  node: &mut DiagramShapeNode,
  algorithm: &LayoutAlgorithm,
  shape_sizes: &[(f32, f32)],
  spacing: Option<f32>,
) {
  let is_spacer = |child: &DiagramShapeNode| {
    child.data_node_type == Some(dgm::ElementValues::SiblingTransition)
      && child
        .algorithms
        .iter()
        .any(|algorithm| algorithm.kind == dgm::AlgorithmValues::Space)
  };
  let content = node
    .children
    .iter()
    .enumerate()
    .filter_map(|(index, child)| (!is_spacer(child)).then_some(index))
    .collect::<Vec<_>>();
  if content.is_empty() {
    return;
  }
  let column_flow = algorithm.flow_direction == dgm::FlowDirectionValues::Column;
  let (available_main, available_cross) = if column_flow {
    (node.height, node.width)
  } else {
    (node.width, node.height)
  };
  let sizes = shape_sizes
    .iter()
    .map(|&(width, height)| {
      if column_flow {
        (height, width)
      } else {
        (width, height)
      }
    })
    .collect::<Vec<_>>();
  let has_spacers = content.len() != node.children.len();
  let main_gap = if has_spacers {
    0.0
  } else {
    spacing.unwrap_or_else(|| sizes.iter().map(|size| size.0).fold(0.0_f32, f32::max) * 0.3)
  };
  // The solver has already evaluated the constraint's reference dimension.
  // Keep that absolute scalar: sp=0.16*child.w is not 0.16*child.h, even
  // when the spacing separates rows rather than columns.
  let cross_gap = spacing.unwrap_or_else(|| {
    content
      .iter()
      .map(|&index| sizes[index].1)
      .fold(0.0_f32, f32::max)
      * 0.3
  });
  let make_lines = |columns: usize| {
    content
      .chunks(columns)
      .map(|line| {
        let start = line[0];
        let end = line[line.len() - 1] + 1;
        let width = sizes[start..end].iter().map(|size| size.0).sum::<f32>()
          + main_gap * (line.len() - 1) as f32;
        let height = line
          .iter()
          .map(|&index| sizes[index].1)
          .fold(0.0_f32, f32::max);
        (start, end, width, height)
      })
      .collect::<Vec<_>>()
  };
  let scale_for_lines = |lines: &[(usize, usize, f32, f32)]| {
    let width = lines.iter().map(|line| line.2).fold(0.0_f32, f32::max);
    let height = lines.iter().map(|line| line.3).sum::<f32>()
      + cross_gap * lines.len().saturating_sub(1) as f32;
    (available_main / width.max(f32::EPSILON)).min(available_cross / height.max(f32::EPSILON))
  };
  let columns = match algorithm.breakpoint {
    dgm::BreakpointValues::Fixed => algorithm.breakpoint_fixed_value.clamp(1, content.len()),
    dgm::BreakpointValues::Balanced => ((content.len() as f32 * available_main / available_cross)
      .sqrt()
      .ceil() as usize)
      .clamp(1, content.len()),
    dgm::BreakpointValues::EndCanvas => {
      // Fit one common scale to the complete two-dimensional layout. Counting
      // sibling transitions as full cells or scaling each row separately makes
      // equal children overlap or change size on the final row.
      (1..=content.len())
        .max_by(|&left, &right| {
          scale_for_lines(&make_lines(left)).total_cmp(&scale_for_lines(&make_lines(right)))
        })
        .unwrap_or(1)
    }
  };
  let lines = make_lines(columns);
  let scale = scale_for_lines(&lines);
  let total_height =
    lines.iter().map(|line| line.3).sum::<f32>() + cross_gap * lines.len().saturating_sub(1) as f32;
  let mut cross = (available_cross - total_height * scale) / 2.0;
  // A transition at a row break has no horizontal space to reserve. Keep its
  // layout node, and retain the authored transition widths inside each row.
  for child in &mut node.children {
    child.width = 0.0;
    child.height = 0.0;
    child.size_constraints_applied = true;
  }
  for (line_index, &(start, end, width, height)) in lines.iter().enumerate() {
    let reverse = algorithm.continue_direction == ContinueDirection::ReverseDirection
      && !line_index.is_multiple_of(2);
    let offset = if algorithm.offset == dgm::OffsetValues::Offset && !line_index.is_multiple_of(2) {
      sizes[start].0 * scale / 2.0
    } else {
      0.0
    };
    let line_start = (available_main - width * scale) / 2.0 + offset;
    let mut main = 0.0;
    for (index, &(raw_width, raw_height)) in sizes.iter().enumerate().take(end).skip(start) {
      let child = &mut node.children[index];
      let width = raw_width * scale;
      let height = raw_height * scale;
      let position = line_start
        + if reverse {
          (lines[line_index].2 - main - raw_width) * scale
        } else {
          main * scale
        };
      let (x, y, width, height) = if column_flow {
        (cross, position, height, width)
      } else {
        (position, cross, width, height)
      };
      child.x = if matches!(
        algorithm.grow_direction,
        GrowDirection::TopRight | GrowDirection::BottomRight
      ) {
        node.width - x - width
      } else {
        x
      };
      child.y = if matches!(
        algorithm.grow_direction,
        GrowDirection::BottomLeft | GrowDirection::BottomRight
      ) {
        node.height - y - height
      } else {
        y
      };
      child.width = width;
      child.height = height;
      main += raw_width + if has_spacers { 0.0 } else { main_gap };
    }
    cross += (height + cross_gap) * scale;
  }
}

fn lo_i32(value: f32) -> f32 {
  (value as i32) as f32
}

#[derive(Clone, Debug)]
struct DiagramNamedBounds {
  name: String,
  x: f32,
  y: f32,
  width: f32,
  height: f32,
}

fn resolve_diagram_connector_targets(root: &mut DiagramShapeNode) {
  let mut bounds = Vec::new();
  collect_diagram_named_bounds(root, 0.0, 0.0, &mut bounds);
  resolve_diagram_connector_targets_in_node(root, 0.0, 0.0, &bounds, false);
}

fn collect_diagram_named_bounds(
  node: &DiagramShapeNode,
  parent_x: f32,
  parent_y: f32,
  output: &mut Vec<DiagramNamedBounds>,
) {
  let x = parent_x + node.x;
  let y = parent_y + node.y;
  if !node.internal_name.is_empty() {
    output.push(DiagramNamedBounds::at(node, parent_x, parent_y));
  }
  for child in &node.children {
    collect_diagram_named_bounds(child, x, y, output);
  }
}

impl DiagramNamedBounds {
  fn at(node: &DiagramShapeNode, parent_x: f32, parent_y: f32) -> Self {
    Self {
      name: node.internal_name.clone(),
      x: parent_x + node.x,
      y: parent_y + node.y,
      width: node.width,
      height: node.height,
    }
  }
}

fn resolve_diagram_connector_targets_in_node(
  node: &mut DiagramShapeNode,
  parent_x: f32,
  parent_y: f32,
  bounds: &[DiagramNamedBounds],
  attached: bool,
) {
  let x = parent_x + node.x;
  let y = parent_y + node.y;
  let group_attached = matches!(node.radial_connector, Some(RadialConnector::BetweenGroups))
    && node.connector_start_override.is_some()
    && node.connector_end_override.is_some();
  if node.is_connector && !attached && !group_attached {
    let connector_center = (x + node.width / 2.0, y + node.height / 2.0);
    let source = node
      .connector_source_node
      .as_deref()
      .and_then(|name| nearest_diagram_named_bounds(name, connector_center, bounds));
    let destination = node
      .connector_destination_node
      .as_deref()
      .and_then(|name| nearest_diagram_named_bounds(name, connector_center, bounds));
    let (default_start, default_end) =
      default_diagram_connector_points(node, x, y, connector_center);
    let source_target = destination
      .map(diagram_bounds_center)
      .unwrap_or(default_end);
    let destination_target = source.map(diagram_bounds_center).unwrap_or(default_start);
    let source_bottom = source
      .map(|s| s.y + s.height)
      .or_else(|| node.connector_start_override.map(|p| y + p.1));
    if let (Some(hierarchy::Connector::Bus { y: bus, .. }), Some(bottom)) =
      (node.hierarchy_connector, source_bottom)
      && node.connector_route == DiagramConnectorRoute::Bend
      && node.connector_bending_distance == 0.0
      && node.connector_begin_points.as_deref() == Some("bCtr")
      && node.connector_end_points.as_deref() == Some("tCtr")
    {
      node.connector_bending_distance = (parent_y + bus - bottom).max(0.0);
    }
    if let Some(source) = source {
      let point = diagram_bounds_attachment(
        source,
        node.connector_begin_points.as_deref(),
        source_target,
        node.connector_route_shortest_distance,
      );
      node.connector_start_override = Some((point.0 - x, point.1 - y));
    }
    if let Some(destination) = destination {
      let point = diagram_bounds_attachment(
        destination,
        node.connector_end_points.as_deref(),
        destination_target,
        node.connector_route_shortest_distance,
      );
      node.connector_end_override = Some((point.0 - x, point.1 - y));
    }
    if source.is_some()
      && destination.is_some()
      && let Some(dimensions) = node.circular_connector
    {
      dimensions.place(node);
    }
  }
  radial::attach_grouped_spokes(node, x, y);
  if !node
    .children
    .iter()
    .any(|child| child.linear_connector.is_some())
    || !node
      .algorithms
      .iter()
      .any(|algorithm| algorithm.kind == dgm::AlgorithmValues::Linear)
  {
    for child in &mut node.children {
      resolve_diagram_connector_targets_in_node(child, x, y, bounds, false);
    }
  } else {
    for index in 0..node.children.len() {
      let (before, from_child) = node.children.split_at_mut(index);
      let (child, after) = from_child.split_first_mut().expect("current child");
      let attached = linear::attach_named_connector(child, before, after, (x, y));
      resolve_diagram_connector_targets_in_node(child, x, y, bounds, attached);
    }
  }
  hierarchy::attach_side_connectors(node);
}

fn nearest_diagram_named_bounds<'a>(
  name: &str,
  point: (f32, f32),
  bounds: &'a [DiagramNamedBounds],
) -> Option<&'a DiagramNamedBounds> {
  bounds
    .iter()
    .filter(|bounds| bounds.name == name)
    .min_by(|left, right| {
      let distance = |bounds: &DiagramNamedBounds| {
        let center = diagram_bounds_center(bounds);
        (center.0 - point.0).powi(2) + (center.1 - point.1).powi(2)
      };
      distance(left).total_cmp(&distance(right))
    })
}

fn diagram_bounds_center(bounds: &DiagramNamedBounds) -> (f32, f32) {
  (
    bounds.x + bounds.width / 2.0,
    bounds.y + bounds.height / 2.0,
  )
}

fn default_diagram_connector_points(
  node: &DiagramShapeNode,
  x: f32,
  y: f32,
  center: (f32, f32),
) -> ((f32, f32), (f32, f32)) {
  let length = node.width.max(node.height).max(1.0);
  let radians = node.connector_angle_deg.to_radians();
  let delta = (radians.cos() * length / 2.0, radians.sin() * length / 2.0);
  let bounds = DiagramNamedBounds {
    name: String::new(),
    x,
    y,
    width: node.width,
    height: node.height,
  };
  (
    diagram_bounds_attachment(
      &bounds,
      node.connector_begin_points.as_deref(),
      (center.0 - delta.0, center.1 - delta.1),
      false,
    ),
    diagram_bounds_attachment(
      &bounds,
      node.connector_end_points.as_deref(),
      (center.0 + delta.0, center.1 + delta.1),
      false,
    ),
  )
}

fn diagram_bounds_attachment(
  bounds: &DiagramNamedBounds,
  authored: Option<&str>,
  toward: (f32, f32),
  shortest: bool,
) -> (f32, f32) {
  let center = diagram_bounds_center(bounds);
  let top = (center.0, bounds.y);
  let bottom = (center.0, bounds.y + bounds.height);
  let left = (bounds.x, center.1);
  let right = (bounds.x + bounds.width, center.1);
  let top_left = (bounds.x, bounds.y);
  let top_right = (bounds.x + bounds.width, bounds.y);
  let bottom_left = (bounds.x, bounds.y + bounds.height);
  let bottom_right = (bounds.x + bounds.width, bounds.y + bounds.height);
  match authored {
    Some("tCtr") => top,
    Some("bCtr") => bottom,
    Some("ctr") => center,
    Some("midL") => left,
    Some("midR") => right,
    Some("tL") => top_left,
    Some("tR") => top_right,
    Some("bL") => bottom_left,
    Some("bR") => bottom_right,
    Some("midL midR") => {
      if (left.0 - toward.0).abs() <= (right.0 - toward.0).abs() {
        left
      } else {
        right
      }
    }
    Some("radial") | None if !shortest => {
      let dx = toward.0 - center.0;
      let dy = toward.1 - center.1;
      if dx.abs() <= f32::EPSILON && dy.abs() <= f32::EPSILON {
        return center;
      }
      let tx = if dx.abs() > f32::EPSILON {
        bounds.width.abs() / 2.0 / dx.abs()
      } else {
        f32::INFINITY
      };
      let ty = if dy.abs() > f32::EPSILON {
        bounds.height.abs() / 2.0 / dy.abs()
      } else {
        f32::INFINITY
      };
      let scale = tx.min(ty);
      (center.0 + dx * scale, center.1 + dy * scale)
    }
    Some("radial") | None | Some(_) => [
      top,
      bottom,
      left,
      right,
      top_left,
      top_right,
      bottom_left,
      bottom_right,
    ]
    .into_iter()
    .min_by(|left, right| {
      let distance =
        |point: (f32, f32)| (point.0 - toward.0).powi(2) + (point.1 - toward.1).powi(2);
      distance(*left).total_cmp(&distance(*right))
    })
    .unwrap_or(center),
  }
}

impl DiagramShapeNode {
  fn draws_geometry(&self) -> bool {
    self.has_geometry && !self.hidden_geometry
  }

  fn visual_size(&self) -> (f32, f32) {
    if !self.shape_local_extents {
      return (self.width, self.height);
    }
    let rotation = shape_rotation_degrees(self).rem_euclid(180.0);
    if rotation == 90.0 {
      return (self.height, self.width);
    }
    let (sin, cos) = rotation.to_radians().sin_cos();
    (
      self.width * cos.abs() + self.height * sin.abs(),
      self.width * sin.abs() + self.height * cos.abs(),
    )
  }

  fn fit_scale_request(&self) -> DiagramLabelMeasure {
    DiagramLabelMeasure::FitScale {
      shape_local_extents: self.shape_local_extents,
    }
  }
}

fn diagram_shape(node: &DiagramShapeNode, x: f32, y: f32) -> DiagramShape {
  DiagramShape {
    x,
    y,
    width: node.width,
    height: node.height,
    text_body: node.text_body.clone(),
    preset_geometry: node.preset_geometry.clone(),
    shape_properties: node.shape_properties.clone(),
    style: node.style.clone(),
    line_fill: node.line_fill,
    line_opacity: node.line_opacity,
    text_fill: node.text_fill,
    shape_rotation_deg: shape_rotation_degrees(node),
    text_rotation_deg: node.text_rotation_deg,
    draw_geometry: node.draws_geometry(),
    is_connector: node.is_connector,
    connector_angle_deg: node.connector_angle_deg,
    connector_route: node.connector_route,
    connector_dimension: node.connector_dimension,
    connector_bend_at_end: node.connector_bend_at_end,
    connector_begin_arrow: node.connector_begin_arrow,
    connector_end_arrow: node.connector_end_arrow,
    connector_begin_points: node.connector_begin_points.clone(),
    connector_end_points: node.connector_end_points.clone(),
    connector_beginning_padding: node.connector_beginning_padding,
    connector_end_padding: node.connector_end_padding,
    connector_bending_distance: node.connector_bending_distance,
    connector_start_override: node
      .connector_start_override
      .map(|point| (x + point.0, y + point.1)),
    connector_end_override: node
      .connector_end_override
      .map(|point| (x + point.0, y + point.1)),
    is_blip_placeholder: node.is_blip_placeholder,
    fill: node.fill,
    fill_opacity: node.fill_opacity,
    text_order: node.text_order,
    font_size_pt: node.font_size_pt,
    minimum_font_size_pt: node.minimum_font_size_pt,
    font_sync_group: node.font_sync_group.clone(),
  }
}

#[derive(Clone, Copy)]
struct DiagramPaintEntry<'a> {
  node: &'a DiagramShapeNode,
  x: f32,
  y: f32,
  offset: isize,
  is_text: bool,
}

fn collect_diagram_paint_entries<'a>(
  node: &'a DiagramShapeNode,
  offset_x: f32,
  offset_y: f32,
  entries: &mut Vec<DiagramPaintEntry<'a>>,
) -> bool {
  let x = offset_x + node.x;
  let y = offset_y + node.y;
  let geometry = node.draws_geometry();
  let text = !node.text_body.is_empty();
  let mut offset = node.z_order_offset as isize;
  // PowerPoint reserves one position for the shape and one for its label.
  // A forward move skips the other position of the pair. A back move clamps
  // to the number of preceding positions so the pair retains its order.
  if geometry && text {
    offset = if offset > 0 {
      offset.saturating_add(1)
    } else {
      offset.max(-(entries.len() as isize))
    };
  }
  let entry = DiagramPaintEntry {
    node,
    x,
    y,
    offset,
    is_text: false,
  };
  if geometry {
    entries.push(entry);
  }
  if text {
    entries.push(DiagramPaintEntry {
      is_text: true,
      ..entry
    });
  }
  let mut arrange = false;
  for child in &node.children {
    arrange |= collect_diagram_paint_entries(child, x, y, entries);
  }
  // Each parent applies its children's offsets to the accumulated paint
  // list. A move can therefore cross an earlier ancestor's shapes.
  if arrange {
    arrange_diagram_paint_entries(entries);
  }
  if node.child_order == dgm::ChildOrderValues::Top {
    entries.reverse();
    for group in entries.split_inclusive_mut(|entry| !entry.is_text) {
      group.rotate_right(1);
    }
  }
  offset != 0
}

fn arrange_diagram_paint_entries(entries: &mut [DiagramPaintEntry<'_>]) {
  let mut index = 0;
  while index < entries.len() {
    let target = index
      .saturating_add_signed(entries[index].offset)
      .min(entries.len() - 1);
    if target != index {
      entries[index].offset = 0;
      if target > index {
        entries[index..=target].rotate_left(1);
        continue;
      }
      entries[target..=index].rotate_right(1);
    }
    index += 1;
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn radial_connector_dimensions_and_ends_select_the_painted_geometry() {
    use a::ShapeTypeValues::{LeftArrow, LeftRightArrow, Rectangle, RightArrow};
    use ooxmlsdk::sdk::SdkType;
    let tree = spacer_snake_tree(1, 1.0, 0.0, true);
    for (dim, begin, end, preset, height) in [
      (None, None, None, Some(RightArrow), 7.5),
      (Some("2D"), Some("arr"), Some("noArr"), Some(LeftArrow), 7.5),
      (
        Some("2D"),
        Some("arr"),
        Some("arr"),
        Some(LeftRightArrow),
        7.5,
      ),
      (Some("2D"), None, Some("noArr"), Some(Rectangle), 4.5),
      (Some("cust"), Some("arr"), Some("arr"), Some(Rectangle), 7.5),
      (Some("1D"), None, None, None, 7.5),
    ] {
      let mut node = tree.children[0].clone();
      node.is_connector = true;
      node.preset_geometry = None;
      node.shape_properties = None;
      node.direct_constraints.clear();
      node.width = 12.0;
      node.height = 10.0;
      node.connector_angle_deg = 30.0;
      node.radial_connector = Some(RadialConnector::Fitted {
        label_scale: 0.75,
        connection_distance: 8.0,
      });
      let params: String = [("dim", dim), ("begSty", begin), ("endSty", end)]
        .into_iter()
        .filter_map(|(name, value)| {
          value.map(|v| format!(r#"<dgm:param type="{name}" val="{v}"/>"#))
        })
        .collect();
      let xml = format!(
        r#"<dgm:alg xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" type="conn">{params}</dgm:alg>"#
      );
      let alg = layout_algorithm(&dgm::Algorithm::from_bytes(xml.as_bytes()).unwrap());
      connector_layout_tree(&mut node, alg, &[]);
      assert_eq!(node.preset_geometry.as_deref().map(|p| p.preset), preset);
      assert_eq!(node.height, height);
      assert!((node.width - 4.24).abs() < 0.0001);
      if dim == Some("1D") {
        let (x0, y0) = node.connector_start_override.unwrap();
        let (x1, y1) = node.connector_end_override.unwrap();
        assert!(((x1 - x0).hypot(y1 - y0) - node.width).abs() < 0.0001);
        assert!(node.connector_end_arrow);
      }
    }
  }

  #[test]
  fn radial_cycle_uses_authored_diameter_when_the_satellites_fit() {
    // Three satellites do not occupy the extrema of their orbit. An explicit
    // diameter can exceed the canvas width while all three shapes still fit.
    let mut tree = spacer_snake_tree(4, 1.0, 0.0, true);
    tree.width = 100.0;
    tree.height = 120.0;
    let mut alg = tree.algorithms[0].clone();
    alg.kind = dgm::AlgorithmValues::Cycle;
    alg.center_shape_mapping_first_node = true;
    alg.span_angle = 360.0;
    alg.start_angle = 0.0;
    for connector in tree.children.iter_mut().skip(1).step_by(2) {
      connector.is_connector = true;
    }
    let mut sizes = vec![(8.0, 8.0); 7];
    sizes[2] = (10.0, 10.0);
    sizes[4] = sizes[2];
    sizes[6] = sizes[2];
    for (requested, expected) in [(0.70, 70.0), (1.03, 103.0), (1.08, 100.0 * 1023.0 / 1024.0)] {
      let mut properties = HashMap::from([(
        String::new(),
        HashMap::from([
          (dgm::ConstraintValues::Width, tree.width),
          (dgm::ConstraintValues::Spacing, 3.0),
        ]),
      )]);
      let constraint = parse_constraint(
        &dgm::Constraint {
          r#type: dgm::ConstraintValues::Diameter,
          reference_type: Some(dgm::ConstraintValues::Width),
          fact: Some(requested),
          ..Default::default()
        },
        true,
      )
      .expect("unnamed diameter belongs to the cycle");
      solve_layout_constraints(&[constraint], &mut properties);
      assert!(fit_radial_spokes(
        &mut tree,
        &alg,
        &sizes,
        &properties[""],
        true,
        1.0
      ));
      let center = &tree.children[0];
      let satellite = &tree.children[2];
      let orbit = 2.0 * ((center.y + center.height / 2.0) - (satellite.y + satellite.height / 2.0));
      assert!((orbit - expected).abs() < 0.0001, "{requested}: {orbit}");
      assert_eq!(center.width, 8.0);
      assert_eq!(satellite.width, 10.0);
    }
  }

  #[test]
  fn unnamed_parent_user_constraints_resolve_named_child_dimensions() {
    use ooxmlsdk::sdk::SdkType;
    for letter in 'A'..='Z' {
      for (source, expected) in [
        ("refType=\"w\" fact=\"0.2\"", 160.0),
        ("refType=\"w\" fact=\"0.3\"", 240.0),
        ("refType=\"w\" fact=\"0.4\"", 320.0),
        ("val=\"5.1\"", 10.2),
      ] {
        for parent_first in [false, true] {
          let parent = format!("<dgm:constr type=\"user{letter}\" {source}/>");
          let child = format!(
            "<dgm:constr type=\"w\" for=\"ch\" forName=\"circle\" refType=\"user{letter}\" fact=\"2\"/>\
             <dgm:constr type=\"h\" for=\"ch\" forName=\"circle\" refType=\"w\" refFor=\"ch\" refForName=\"circle\" op=\"equ\"/>"
          );
          let entries = if parent_first {
            format!("{parent}{child}")
          } else {
            format!("{child}{parent}")
          };
          let xml = format!(
            "<dgm:constrLst xmlns:dgm=\"http://schemas.openxmlformats.org/drawingml/2006/diagram\">{entries}</dgm:constrLst>"
          );
          let parsed = dgm::Constraints::from_bytes(xml.as_bytes()).unwrap();
          let constraints = parse_constraints(&parsed, true);
          assert_eq!(
            constraints.len(),
            3,
            "parent user{letter} must survive import"
          );
          let mut properties = HashMap::from([
            (
              String::new(),
              HashMap::from([(dgm::ConstraintValues::Width, 400.0)]),
            ),
            ("circle".into(), HashMap::new()),
          ]);
          solve_layout_constraints(&constraints, &mut properties);
          for dimension in [dgm::ConstraintValues::Width, dgm::ConstraintValues::Height] {
            assert!(
              (properties["circle"][&dimension] - expected).abs() < 0.0001,
              "user{letter}: {source}, parent_first={parent_first}"
            );
          }
        }
      }
    }
  }

  #[test]
  fn omitted_constraint_value_keeps_a_zero_width_spacer_and_measured_equality() {
    use ooxmlsdk::sdk::SdkType;
    for literal in ["", " val=\"0\""] {
      let xml = format!(
        "<dgm:constrLst xmlns:dgm=\"http://schemas.openxmlformats.org/drawingml/2006/diagram\">\
         <dgm:constr type=\"l\" forName=\"space\" refType=\"w\" fact=\"0.25\"/>\
         <dgm:constr type=\"w\" forName=\"space\"{literal}/>\
         <dgm:constr type=\"l\" forName=\"panel\" refType=\"r\" refForName=\"space\"/>\
         <dgm:constr type=\"r\" forName=\"panel\" refType=\"w\"/>\
         <dgm:constr type=\"h\" forName=\"panel\" op=\"equ\"/>\
         </dgm:constrLst>"
      );
      let parsed = dgm::Constraints::from_bytes(xml.as_bytes()).unwrap();
      let constraints = parse_constraints(&parsed, true);
      let mut properties = HashMap::from([
        (
          String::new(),
          HashMap::from([(dgm::ConstraintValues::Width, 400.0)]),
        ),
        (
          "space".into(),
          HashMap::from([(dgm::ConstraintValues::Width, 400.0)]),
        ),
        (
          "panel".into(),
          HashMap::from([(dgm::ConstraintValues::Height, 60.0)]),
        ),
      ]);
      solve_layout_constraints(&constraints, &mut properties);
      assert_eq!(properties["space"][&dgm::ConstraintValues::Width], 0.0);
      assert_eq!(
        layout_property_value(&properties["panel"], dgm::ConstraintValues::Left),
        Some(100.0)
      );
      assert_eq!(
        layout_property_value(&properties["panel"], dgm::ConstraintValues::Width),
        Some(300.0)
      );
      assert_eq!(properties["panel"][&dgm::ConstraintValues::Height], 60.0);
    }
  }

  #[test]
  fn composite_centering_retains_a_constraint_centered_child_origin() {
    for height in [100.0, 300.0] {
      for fraction in [0.2_f32, 0.5, 0.8] {
        let mut tree = spacer_snake_tree(1, 1.0, 0.0, true);
        tree.height = height;
        let mut algorithm = tree.algorithms[0].clone();
        algorithm.kind = dgm::AlgorithmValues::Composite;
        let constraints = [
          (dgm::ConstraintValues::Height, fraction),
          (dgm::ConstraintValues::CenterWidth, 0.5),
        ]
        .map(|(target, factor)| {
          parse_constraint_unfiltered(&dgm::Constraint {
            r#type: target,
            for_name: Some("item".into()),
            reference_type: Some(dgm::ConstraintValues::Height),
            fact: Some(f64::from(factor)),
            ..Default::default()
          })
          .unwrap()
        });
        composite_layout_tree(&mut tree, algorithm, &constraints, &[], None);
        assert_eq!(tree.children.len(), 1);
        let child = &tree.children[0];
        assert!((child.height - height * fraction).abs() < 0.0001);
        assert!((child.y + child.height / 2.0 - height / 2.0).abs() < 0.0001);
      }
    }
  }

  #[test]
  fn constraint_references_keep_dimension_offsets_and_anchor_spans_independent() {
    use ooxmlsdk::sdk::SdkType;
    let xml =
      br#"<dgm:constrLst xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram">
      <dgm:constr type="h" forName="circle" refType="h" fact="0.5"/>
      <dgm:constr type="hOff" forName="circle" refType="h" fact="-0.05"/>
      <dgm:constr type="w" forName="circle" refType="h" refForName="circle" op="equ"/>
      <dgm:constr type="wOff" forName="circle" refType="hOff" refForName="circle"/>
      <dgm:constr type="b" forName="circle" refType="h"/>
      <dgm:constr type="h" forName="panel" refType="h" refForName="circle"/>
      <dgm:constr type="hOff" forName="panel" refType="hOff" refForName="circle"/>
      <dgm:constr type="b" forName="panel" refType="b" refForName="circle"/>
      <dgm:constr type="l" forName="panel" refType="w" fact="0.25"/>
      <dgm:constr type="r" forName="panel" refType="w"/>
      <dgm:constr type="w" forName="text" refType="w" refForName="panel" fact="0.5"/>
      <dgm:constr type="t" forName="text" refType="t" refForName="panel"/>
    </dgm:constrLst>"#;
    let constraints = parse_constraints(&dgm::Constraints::from_bytes(xml).unwrap(), true);
    let mut properties = HashMap::from([
      (
        String::new(),
        HashMap::from([
          (dgm::ConstraintValues::Width, 400.0),
          (dgm::ConstraintValues::Height, 200.0),
        ]),
      ),
      ("circle".into(), HashMap::new()),
      (
        "panel".into(),
        HashMap::from([(dgm::ConstraintValues::Width, 400.0)]),
      ),
      ("text".into(), HashMap::new()),
    ]);
    solve_layout_constraints(&constraints, &mut properties);
    for (name, dimension, expected) in [
      ("circle", dgm::ConstraintValues::Width, 90.0),
      ("circle", dgm::ConstraintValues::Height, 90.0),
      ("panel", dgm::ConstraintValues::Height, 90.0),
      ("panel", dgm::ConstraintValues::Width, 300.0),
      ("text", dgm::ConstraintValues::Width, 150.0),
      ("text", dgm::ConstraintValues::Top, 110.0),
    ] {
      assert_eq!(
        layout_property_value(&properties[name], dimension),
        Some(expected)
      );
    }
  }

  #[test]
  fn composite_proportional_dimensions_fit_the_canvas_before_sibling_references() {
    for (width, height) in [(400.0_f32, 200.0_f32), (300.0, 400.0)] {
      let mut tree = spacer_snake_tree(1, 1.0, 0.0, true);
      tree.width = width;
      tree.height = height;
      tree.children[0].internal_name = "circle".into();
      let mut panel = tree.children[0].clone();
      panel.internal_name = "panel".into();
      tree.children.push(panel);
      let mut algorithm = tree.algorithms[0].clone();
      algorithm.kind = dgm::AlgorithmValues::Composite;
      let constraint = |name: &str, target, reference, reference_name: &str, factor, operator| {
        parse_constraint_unfiltered(&dgm::Constraint {
          for_name: Some(name.into()),
          r#type: target,
          reference_type: Some(reference),
          reference_for_name: Some(reference_name.into()),
          fact: Some(factor),
          operator,
          ..Default::default()
        })
        .unwrap()
      };
      use dgm::ConstraintValues::{CenterHeight, CenterWidth, Height, Left, None, Right, Width};
      let constraints = [
        constraint("circle", Width, Width, "", 0.75, std::option::Option::None),
        constraint(
          "circle",
          Height,
          Width,
          "circle",
          1.0,
          Some(dgm::BoolOperatorValues::Equal),
        ),
        constraint("circle", Left, None, "", 1.0, std::option::Option::None),
        constraint(
          "circle",
          CenterWidth,
          Height,
          "",
          0.5,
          std::option::Option::None,
        ),
        constraint(
          "panel",
          Left,
          CenterHeight,
          "circle",
          1.0,
          std::option::Option::None,
        ),
        constraint("panel", Right, Width, "", 1.0, std::option::Option::None),
        constraint(
          "panel",
          Height,
          Height,
          "circle",
          1.0,
          std::option::Option::None,
        ),
        constraint(
          "panel",
          CenterWidth,
          Height,
          "",
          0.5,
          std::option::Option::None,
        ),
      ];
      composite_layout_tree(
        &mut tree,
        algorithm,
        &constraints,
        &[],
        std::option::Option::None,
      );
      let circle = &tree.children[0];
      let panel = &tree.children[1];
      let diameter = (width * 0.75).min(height);
      assert!((circle.width - diameter).abs() < 0.0001);
      assert!((circle.height - diameter).abs() < 0.0001);
      assert!((circle.y + circle.height / 2.0 - height / 2.0).abs() < 0.0001);
      assert!((panel.x - diameter / 2.0).abs() < 0.0001);
      assert!((panel.width - (width - diameter / 2.0)).abs() < 0.0001);
      assert!((panel.height - diameter).abs() < 0.0001);
    }
  }

  #[test]
  fn child_font_equalities_retain_independent_primary_and_secondary_groups() {
    let mut tree = spacer_snake_tree(2, 1.0, 0.0, true);
    tree.direct_constraints = [
      dgm::ConstraintValues::PrimaryFontSize,
      dgm::ConstraintValues::SecondaryFontSize,
    ]
    .map(|target| {
      parse_constraint_unfiltered(&dgm::Constraint {
        r#type: target,
        r#for: Some(dgm::ConstraintRelationshipValues::Child),
        operator: Some(dgm::BoolOperatorValues::Equal),
        val: Some(65.0),
        ..Default::default()
      })
      .unwrap()
    })
    .to_vec();
    assign_diagram_font_sync_groups(&mut tree, &[]);
    let primary = tree.children[0].font_sync_group.clone();
    assert!(primary.is_some());
    assert_eq!(tree.children[2].font_sync_group, primary);
    tree.children[2].text_body.descendant_text = true;
    tree.children[2].text_body.paragraphs = vec![DiagramTextParagraph {
      descendant_text: true,
      ..Default::default()
    }];
    assign_diagram_font_sync_groups(&mut tree, &[]);
    assert_eq!(tree.children[0].font_sync_group, primary);
    assert!(tree.children[2].font_sync_group.is_some());
    assert_ne!(tree.children[2].font_sync_group, primary);
    tree.children[2]
      .text_body
      .paragraphs
      .insert(0, DiagramTextParagraph::default());
    assign_diagram_font_sync_groups(&mut tree, &[]);
    assert_eq!(
      tree.children[2].font_sync_group, primary,
      "a mixed parent/descendant body keeps the primary synchronization owner"
    );
  }

  #[test]
  fn node_font_equality_includes_assistants() {
    use dgm::ElementValues as Element;

    let mut tree = spacer_snake_tree(2, 1.0, 0.0, true);
    tree.children[2].data_node_type = Some(Element::Assistant);
    for (selector, includes_assistant) in [(Element::Node, true), (Element::Normal, false)] {
      tree.direct_constraints = vec![
        parse_constraint_unfiltered(&dgm::Constraint {
          r#type: dgm::ConstraintValues::PrimaryFontSize,
          r#for: Some(dgm::ConstraintRelationshipValues::Descendant),
          point_type: Some(selector),
          operator: Some(dgm::BoolOperatorValues::Equal),
          ..Default::default()
        })
        .unwrap(),
      ];
      assign_diagram_font_sync_groups(&mut tree, &[]);
      let group = tree.children[0].font_sync_group.as_ref();
      assert!(group.is_some());
      let assistant = tree.children[2].font_sync_group.as_ref();
      assert_eq!(assistant, if includes_assistant { group } else { None });
      assert!(tree.children[1].font_sync_group.is_none());
    }
  }

  #[test]
  fn linear_fit_matches_native_precision_and_exact_boundaries() {
    // Seven repeated composite slots, six 5% transitions. These are observed
    // Office COM widths; the controls span both sides of 1/8 and 1/16 and a
    // mixed customization, rather than asserting the implementation's bits.
    for (custom_scale, native_width) in [
      (1.0, 57.68874),
      (1.01, 57.64244),
      (1.1, 57.91496),
      (1.11, 57.927795),
      (1.2, 58.0589),
      (1.5, 58.46),
      (2.0, 58.81992),
      (2.3, 59.069214),
    ] {
      let extent = 421.2_f32;
      let preferred =
        f64::from(extent) * f64::from(custom_scale) * 7.0 + f64::from(extent * 0.05) * 6.0;
      let scale = layout_fit_scale(extent, preferred);
      assert!((extent * scale * custom_scale - native_width).abs() < 0.0002);
    }
    let custom_scales = [
      2.00218_f32,
      2.68571,
      1.72122,
      2.1198,
      2.2688,
      2.41642,
      2.31627,
    ];
    let preferred = custom_scales.iter().map(|v| f64::from(*v)).sum::<f64>() * f64::from(421.2_f32)
      + f64::from(421.2_f32 * 0.05) * 6.0;
    let scale = layout_fit_scale(421.2, preferred);
    assert!((421.2 * scale * custom_scales[0] - 53.222046).abs() < 0.0002);
    assert_eq!(layout_fit_scale(300.0, 300.0), 1.0);
    assert_eq!(layout_fit_scale(300.0, 250.0), 1.0);
    assert_eq!(layout_fit_scale(0.0, 300.0), 0.0);
  }

  #[test]
  fn customized_composite_slots_fit_without_resizing_cross_axis_markers() {
    let constraint = |name: &str, target, reference, factor| {
      parse_constraint_unfiltered(&dgm::Constraint {
        for_name: Some(name.into()),
        r#type: target,
        reference_type: Some(reference),
        fact: Some(factor),
        ..Default::default()
      })
      .unwrap()
    };
    use dgm::ConstraintValues::{CenterHeight, CenterWidth, Height, Width};
    for reverse in [false, true] {
      let mut tree = spacer_snake_tree(3, 0.6, 0.1, true);
      tree.children.retain(|child| child.internal_name == "item");
      tree.width = 300.0;
      tree.height = 60.0;
      tree.algorithms[0].kind = dgm::AlgorithmValues::Linear;
      tree.algorithms[0].linear_direction = if reverse {
        LinearDirection::Right
      } else {
        LinearDirection::Left
      };
      tree.constraints = vec![
        constraint("item", Width, Width, 1.0),
        constraint("item", Height, Height, 1.0),
      ];
      for (group, scale) in tree.children.iter_mut().zip([0.5, 1.5, 2.0]) {
        let mut label = group.clone();
        label.internal_name = "label".into();
        label.custom_scale = (scale, 1.0);
        label.direct_constraints.clear();
        let mut spacer = label.clone();
        spacer.internal_name = "spacer".into();
        spacer.custom_scale = (1.0, 1.0);
        spacer.has_geometry = false;
        spacer.algorithms[0].kind = dgm::AlgorithmValues::Space;
        let mut marker = spacer.clone();
        marker.internal_name = "marker".into();
        marker.has_geometry = true;
        group.has_geometry = false;
        group.algorithms[0].kind = dgm::AlgorithmValues::Composite;
        group.direct_constraints.clear();
        group.constraints = vec![
          constraint("label", Width, Width, 1.0),
          constraint("label", Height, Height, 0.4),
          constraint("spacer", Width, Width, 1.0),
          constraint("spacer", Height, Height, 1.0),
          constraint("marker", Width, Height, 0.1),
          constraint("marker", Height, Height, 0.1),
          constraint("marker", CenterHeight, Width, 0.5),
          constraint("marker", CenterWidth, Height, 0.5),
        ];
        group.children = vec![label, spacer, marker];
      }
      layout_diagram_shape_node(
        &mut tree,
        None,
        &[],
        &[],
        None,
        &mut |_, _| None,
        &mut HashMap::new(),
      );
      let base = 300.0 * (910.0 / 4096.0);
      let slack = 300.0 - base * 4.5;
      let mut cursor = if reverse {
        300.0 - slack / 2.0
      } else {
        slack / 2.0
      };
      for (group, scale) in tree.children.iter().zip([0.5_f32, 1.5, 2.0]) {
        let extent = base * scale.max(1.0);
        if reverse {
          cursor -= extent;
        }
        let label = &group.children[0];
        let marker = &group.children[2];
        assert!((label.width - base * scale).abs() < 0.001);
        assert!((marker.width - 6.0).abs() < 0.001);
        let expected_center = cursor + extent / 2.0;
        assert!((group.x + label.x + label.width / 2.0 - expected_center).abs() < 0.001);
        assert!((group.x + marker.x + marker.width / 2.0 - expected_center).abs() < 0.001);
        if !reverse {
          cursor += extent;
        }
      }
    }
  }

  #[test]
  fn invisible_constrained_slots_retain_linear_gaps_and_composite_extent() {
    let mut tree = spacer_snake_tree(3, 0.6, 0.1, true);
    let mut algorithm = tree.algorithms[0].clone();
    algorithm.kind = dgm::AlgorithmValues::Linear;
    tree.algorithms = vec![algorithm.clone()];
    // Replace type-selected snake constraints with named linear slots.
    tree.constraints = vec![
      parse_constraint_unfiltered(&dgm::Constraint {
        r#type: dgm::ConstraintValues::Width,
        for_name: Some("item".into()),
        reference_type: Some(dgm::ConstraintValues::Width),
        ..Default::default()
      })
      .unwrap(),
      parse_constraint_unfiltered(&dgm::Constraint {
        r#type: dgm::ConstraintValues::Width,
        for_name: Some("gap".into()),
        reference_type: Some(dgm::ConstraintValues::Width),
        reference_for_name: Some("item".into()),
        fact: Some(0.1),
        ..Default::default()
      })
      .unwrap(),
    ];
    let constraints = tree.constraints.clone();
    linear_layout_tree(
      &mut tree,
      algorithm.clone(),
      &constraints,
      &[],
      &mut |_, _| None,
    );
    assert_eq!(tree.children.len(), 5);
    let width = 300.0 / 3.2;
    for (i, child) in tree.children.iter().enumerate() {
      assert!((child.width - if i % 2 == 0 { width } else { width * 0.1 }).abs() < 0.0001);
    }

    tree.children.truncate(2);
    tree.algorithms[0].kind = dgm::AlgorithmValues::Composite;
    tree.width = 100.0;
    tree.height = 100.0;
    for child in &mut tree.children {
      child.width = 0.0;
      child.height = 0.0;
    }
    tree.constraints = [
      (
        "item",
        dgm::ConstraintValues::Height,
        dgm::ConstraintValues::Height,
        0.4,
      ),
      (
        "item",
        dgm::ConstraintValues::Top,
        dgm::ConstraintValues::Top,
        1.0,
      ),
      (
        "gap",
        dgm::ConstraintValues::Height,
        dgm::ConstraintValues::Height,
        0.4,
      ),
      (
        "gap",
        dgm::ConstraintValues::Bottom,
        dgm::ConstraintValues::Height,
        1.0,
      ),
    ]
    .into_iter()
    .map(|(name, target, reference, factor)| {
      parse_constraint_unfiltered(&dgm::Constraint {
        r#type: target,
        for_name: Some(name.into()),
        reference_type: Some(reference),
        fact: Some(factor),
        ..Default::default()
      })
      .unwrap()
    })
    .collect();
    layout_diagram_shape_node(
      &mut tree,
      None,
      &[],
      &[],
      None,
      &mut |_, _| None,
      &mut HashMap::new(),
    );
    assert_eq!(tree.children.len(), 2);
    assert!((tree.children[0].y).abs() < 0.0001);
    assert!((tree.children[1].y - 60.0).abs() < 0.0001);
  }

  #[test]
  fn data_iterations_bind_alternating_templates_and_each_following_transition() {
    use ooxmlsdk::sdk::SdkType;
    for count in 1..=8 {
      for (cached, reverse_presentation_order) in [(true, false), (true, true), (false, false)] {
        let mut points = vec![String::from(r#"<dgm:pt modelId="0" type="doc"/>"#)];
        let mut presentation = vec![String::from(
          r#"<dgm:pt modelId="100" type="pres"><dgm:prSet presAssocID="0" presName="root"/></dgm:pt>"#,
        )];
        let mut connections = String::from(
          r#"<dgm:cxn modelId="1000" type="presOf" srcId="0" destId="100" srcOrd="0" destOrd="0"/>"#,
        );
        for i in 1..=count {
          let name = if i % 2 == 1 { "odd" } else { "even" };
          let pres = 100 + i;
          let trans = 200 + i;
          let trans_pres = 300 + i;
          let parent_trans = 400 + i;
          let order = i - 1;
          points.push(format!(r#"<dgm:pt modelId="{i}"><dgm:t><a:bodyPr/><a:p><a:r><a:t>node{i}</a:t></a:r></a:p></dgm:t></dgm:pt><dgm:pt modelId="{parent_trans}" type="parTrans" cxnId="{i}"/><dgm:pt modelId="{trans}" type="sibTrans" cxnId="{i}"/>"#));
          presentation.push(format!(r#"<dgm:pt modelId="{pres}" type="pres"><dgm:prSet presAssocID="{i}" presName="{name}"/></dgm:pt><dgm:pt modelId="{trans_pres}" type="pres"><dgm:prSet presAssocID="{trans}" presName="transition"/></dgm:pt>"#));
          connections.push_str(&format!(r#"<dgm:cxn modelId="{i}" type="parOf" srcId="0" destId="{i}" srcOrd="{order}" destOrd="0" parTransId="{parent_trans}" sibTransId="{trans}"/><dgm:cxn modelId="{pres}" type="presOf" srcId="{i}" destId="{pres}" srcOrd="0" destOrd="0"/><dgm:cxn modelId="{}" type="presParOf" srcId="100" destId="{pres}" srcOrd="{}" destOrd="0"/><dgm:cxn modelId="{}" type="presParOf" srcId="100" destId="{trans_pres}" srcOrd="{}" destOrd="0"/>"#, 500 + i, 2 * order, 600 + i, 2 * order + 1));
        }
        if reverse_presentation_order {
          presentation.reverse();
        }
        points.extend(presentation);
        let mut data = dgm::DataModelRoot::from_bytes(format!(r#"<dgm:dataModel xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><dgm:ptLst>{}</dgm:ptLst><dgm:cxnLst>{connections}</dgm:cxnLst></dgm:dataModel>"#,points.join("")).as_bytes()).unwrap();
        if !cached {
          data.point_list.xml_children.retain(|child| {
            !matches!(child, dgm::PointListChoice::Point(point) if point.r#type == Some(dgm::PointValues::Presentation))
          });
          data
            .connection_list
            .as_mut()
            .unwrap()
            .connection
            .retain(|connection| connection.r#type == Some(dgm::ConnectionValues::ParentOf));
        }
        let layout = dgm::LayoutDefinition::from_bytes(br#"
          <dgm:layoutDef xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram">
            <dgm:layoutNode name="root"><dgm:alg type="lin"/><dgm:shape/><dgm:presOf/>
              <dgm:forEach axis="ch" ptType="node"><dgm:choose>
                <dgm:if axis="self" ptType="node" func="posOdd" op="equ" val="1">
                  <dgm:layoutNode name="odd"><dgm:alg type="tx"/><dgm:shape type="rect"/><dgm:presOf axis="self" ptType="node"/></dgm:layoutNode>
                </dgm:if><dgm:else>
                  <dgm:layoutNode name="even"><dgm:alg type="tx"/><dgm:shape type="ellipse"/><dgm:presOf axis="self" ptType="node"/></dgm:layoutNode>
                </dgm:else></dgm:choose>
                <dgm:forEach axis="followSib" ptType="sibTrans" cnt="1">
                  <dgm:layoutNode name="transition"><dgm:alg type="sp"/><dgm:shape/><dgm:presOf/></dgm:layoutNode>
                </dgm:forEach>
              </dgm:forEach>
            </dgm:layoutNode>
          </dgm:layoutDef>"#).unwrap();
        let tree = build_diagram_shape_tree(
          &data,
          &layout,
          None,
          None,
          RgbColor { r: 0, g: 0, b: 0 },
          DiagramBounds {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 100.0,
          },
        )
        .unwrap();
        assert_eq!(tree.children.len(), count * 2 - 1);
        let actual: Vec<_> = tree
          .children
          .iter()
          .filter(|child| child.internal_name != "transition")
          .map(|child| {
            child
              .text_body
              .paragraphs
              .iter()
              .flat_map(|p| &p.runs)
              .map(|r| r.text.as_str())
              .collect::<String>()
          })
          .collect();
        assert_eq!(
          actual,
          (1..=count).map(|i| format!("node{i}")).collect::<Vec<_>>()
        );
        for (i, child) in tree.children.iter().enumerate() {
          let expected = if i % 2 == 1 {
            "transition"
          } else if (i / 2) % 2 == 0 {
            "odd"
          } else {
            "even"
          };
          assert_eq!(child.internal_name, expected);
        }
      }
    }
  }

  #[test]
  fn direct_primary_text_margins_preserve_parent_owner_and_authored_overrides() {
    use ooxmlsdk::sdk::SdkType;
    let make_body = |parent: i32, child: i32| {
      DiagramTextBody {
      paragraphs: [parent, child].into_iter().enumerate().map(|(level, size)| {
        let source = a::Paragraph::from_bytes(format!(r#"<a:p xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:r><a:rPr sz="{}"/><a:t>content</a:t></a:r></a:p>"#, size * 100).as_bytes()).unwrap();
        let mut paragraph = DiagramTextParagraph::from_dml_runs(&source);
        paragraph.level = Some(level as u8);
        paragraph
      }).collect(),
      ..Default::default()
    }
    };
    for (parent, child) in [(8, 8), (12, 12), (16, 14), (24, 24), (40, 40), (12, 24)] {
      let mut body = make_body(parent, child);
      let primary = body.direct_primary_font_size_pt();
      assert_eq!(primary, Some(parent as f32));
      body.apply_text_margins(188.0, 234.0, primary, Default::default(), None, &[]);
      let p = body.body_properties.unwrap();
      let expected = Some(Coordinate32Value::Emu(points_to_emu(parent as f32 * 0.56)));
      assert_eq!(p.left_inset, expected);
      assert_eq!(p.right_inset, expected);
      assert_eq!(p.top_inset, expected);
      assert_eq!(p.bottom_inset, expected);
    }
    let mut body = make_body(16, 14);
    body.body_properties = Some(Box::new(a::BodyProperties::from_bytes(br#"<a:bodyPr xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" lIns="63500" tIns="76200" rIns="88900" bIns="101600"/>"#).unwrap()));
    body.apply_text_margins(188.0, 234.0, Some(16.0), Default::default(), None, &[]);
    let p = body.body_properties.as_ref().unwrap();
    assert_eq!(p.left_inset, Some(Coordinate32Value::Emu(63_500)));
    assert_eq!(p.top_inset, Some(Coordinate32Value::Emu(76_200)));
    assert_eq!(p.right_inset, Some(Coordinate32Value::Emu(88_900)));
    assert_eq!(p.bottom_inset, Some(Coordinate32Value::Emu(101_600)));
    let constraint = parse_constraint(&dgm::Constraint::from_bytes(br#"<dgm:constr xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" type="lMarg" refType="primFontSz" fact="0.2"/>"#).unwrap(),false).unwrap();
    let mut constrained = make_body(16, 14);
    constrained.apply_text_margins(
      188.0,
      234.0,
      Some(16.0),
      Default::default(),
      None,
      std::slice::from_ref(&constraint),
    );
    assert_eq!(
      constrained.body_properties.unwrap().left_inset,
      Some(Coordinate32Value::Emu(40_640))
    );
    assert_eq!(constrained.fitted_margins[0], None);
    body.apply_text_margins(
      188.0,
      234.0,
      Some(16.0),
      Default::default(),
      None,
      &[constraint],
    );
    assert_eq!(body.fitted_margins[0], None);
    assert_eq!(
      body.body_properties.unwrap().left_inset,
      Some(Coordinate32Value::Emu(63_500))
    );
    let mut automatic = DiagramTextBody::default();
    automatic.apply_text_margins(188.0, 234.0, Some(65.0), Default::default(), None, &[]);
    assert!(
      automatic.body_properties.is_none(),
      "requested AutoFit limit is not a resolved font size"
    );
  }

  #[test]
  fn text_algorithm_spacing_defaults_and_authored_paragraph_precedence() {
    use ooxmlsdk::sdk::SdkType;
    let make_body = || DiagramTextBody {
      paragraphs: [0, 1]
        .into_iter()
        .map(|level| DiagramTextParagraph {
          level: Some(level),
          ..Default::default()
        })
        .collect(),
      ..Default::default()
    };
    let spacing = |body: &DiagramTextBody| {
      body
        .paragraphs
        .iter()
        .map(|paragraph| {
          let properties = paragraph.paragraph_properties.as_ref().unwrap();
          let a::LineSpacingChoice::SpacingPercent(line) = properties
            .line_spacing
            .as_ref()
            .unwrap()
            .line_spacing_choice
            .as_ref()
            .unwrap()
          else {
            panic!("percentage line spacing")
          };
          let a::SpaceAfterChoice::SpacingPercent(after) = properties
            .space_after
            .as_ref()
            .unwrap()
            .space_after_choice
            .as_ref()
            .unwrap()
          else {
            panic!("percentage paragraph spacing")
          };
          (line.val, after.val)
        })
        .collect::<Vec<_>>()
    };
    let omitted = layout_algorithm(&dgm::Algorithm::from_bytes(br#"<dgm:alg xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" type="tx"/>"#).unwrap());
    let explicit = layout_algorithm(&dgm::Algorithm::from_bytes(br#"<dgm:alg xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" type="tx"><dgm:param type="lnSpPar" val="90"/><dgm:param type="lnSpCh" val="90"/><dgm:param type="lnSpAfParP" val="35"/><dgm:param type="lnSpAfChP" val="15"/></dgm:alg>"#).unwrap());
    let mut default_body = make_body();
    default_body.apply_algorithm_spacing(&omitted);
    let mut explicit_body = make_body();
    explicit_body.apply_algorithm_spacing(&explicit);
    assert_eq!(spacing(&default_body), spacing(&explicit_body));
    use ooxmlsdk::units::DrawingmlPercentageValue::Decimal;
    assert_eq!(
      spacing(&default_body),
      vec![
        (Decimal(90_000), Decimal(35_000)),
        (Decimal(90_000), Decimal(15_000))
      ]
    );
    let mut custom_body = make_body();
    custom_body.paragraphs[0].paragraph_properties = Some(Box::new(a::ParagraphProperties::from_bytes(br#"<a:pPr xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:lnSpc><a:spcPct val="120000"/></a:lnSpc><a:spcAft><a:spcPct val="70000"/></a:spcAft></a:pPr>"#).unwrap()));
    custom_body.apply_algorithm_spacing(&explicit);
    assert_eq!(
      spacing(&custom_body),
      vec![
        (Decimal(120_000), Decimal(70_000)),
        (Decimal(90_000), Decimal(15_000))
      ]
    );

    let distinct = layout_algorithm(&dgm::Algorithm::from_bytes(br#"<dgm:alg xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" type="tx"><dgm:param type="lnSpPar" val="110"/><dgm:param type="lnSpCh" val="80"/><dgm:param type="lnSpAfParP" val="40"/><dgm:param type="lnSpAfChP" val="20"/></dgm:alg>"#).unwrap());
    let mut descendants = make_body();
    for paragraph in &mut descendants.paragraphs {
      paragraph.descendant_text = true;
    }
    descendants.apply_algorithm_spacing(&distinct);
    assert_eq!(
      spacing(&descendants),
      vec![(Decimal(80_000), Decimal(20_000)); 2],
      "a descendant-only binding never promotes its first item to parent text"
    );
    let mut mixed = make_body();
    mixed.paragraphs[1].level = Some(0);
    mixed.paragraphs[1].descendant_text = true;
    mixed.apply_algorithm_spacing(&distinct);
    assert_eq!(
      spacing(&mixed),
      vec![
        (Decimal(110_000), Decimal(40_000)),
        (Decimal(80_000), Decimal(20_000))
      ],
      "semantic descendant ownership survives equal normalized list levels"
    );
    let mut authored_descendant = make_body();
    authored_descendant.paragraphs[0].descendant_text = true;
    authored_descendant.paragraphs[0].paragraph_properties =
      custom_body.paragraphs[0].paragraph_properties.clone();
    authored_descendant.apply_algorithm_spacing(&distinct);
    assert_eq!(
      spacing(&authored_descendant)[0],
      (Decimal(120_000), Decimal(70_000)),
      "authored spacing remains authoritative for a descendant binding"
    );
  }

  #[test]
  fn diagram_polar_angles_keep_degree_units_and_independent_radius_ratios() {
    use ooxmlsdk::sdk::SdkType;
    for name in ["pie", "arc", "chord", "blockArc"] {
      let shape = dgm::Shape::from_bytes(format!(
        r#"<dgm:shape xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" type="{name}"><dgm:adjLst><dgm:adj idx="1" val="90"/><dgm:adj idx="2" val="270"/><dgm:adj idx="3" val="0.1"/></dgm:adjLst></dgm:shape>"#
      ).as_bytes()).unwrap();
      let preset = diagram_layout_preset_geometry(&shape).unwrap();
      let guides = &preset.adjust_value_list.as_ref().unwrap().shape_guide;
      assert_eq!(guides[0].formula, "val 5400000");
      assert_eq!(guides[1].formula, "val 16200000");
      if name == "blockArc" {
        assert_eq!(guides[2].formula, "val 10000");
      } else {
        assert_eq!(guides.len(), 2);
      }
    }
  }

  #[test]
  fn diagram_adjustment_indices_use_preset_guide_names() {
    use ooxmlsdk::sdk::SdkType;
    for (name, expected) in [
      ("roundRect", vec!["adj"]),
      ("round2SameRect", vec!["adj1", "adj2"]),
      ("rect", vec![]),
    ] {
      let shape = dgm::Shape::from_bytes(format!(r#"<dgm:shape xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" type="{name}"><dgm:adjLst><dgm:adj idx="0" val="0.4"/><dgm:adj idx="3" val="0.4"/><dgm:adj idx="2" val="0.2"/><dgm:adj idx="1" val="0.1"/></dgm:adjLst></dgm:shape>"#).as_bytes()).unwrap();
      let preset = diagram_layout_preset_geometry(&shape).unwrap();
      let guides = &preset.adjust_value_list.as_ref().unwrap().shape_guide;
      assert_eq!(
        guides
          .iter()
          .map(|guide| guide.name.as_str())
          .collect::<Vec<_>>(),
        expected
      );
      if name == "roundRect" {
        assert_eq!(guides[0].formula, "val 10000");
        let rect = drawingml_preset_geometry::text_rectangle(&preset, 100.0, 200.0).unwrap();
        assert!((rect.x0 - 2.9289).abs() < 0.00001);
      }
    }
  }

  fn spacer_snake_tree(
    count: usize,
    aspect: f32,
    gap: f32,
    explicit_transition_binding: bool,
  ) -> DiagramShapeNode {
    spacer_snake_tree_with_orphan(count, aspect, gap, explicit_transition_binding, false)
  }

  fn spacer_snake_tree_with_orphan(
    count: usize,
    aspect: f32,
    gap: f32,
    explicit_transition_binding: bool,
    orphan_first_node: bool,
  ) -> DiagramShapeNode {
    use ooxmlsdk::sdk::SdkType;
    let mut points = String::from(
      r#"<dgm:pt modelId="0" type="doc"/><dgm:pt modelId="100" type="pres"><dgm:prSet presAssocID="0" presName="diagram"/></dgm:pt>"#,
    );
    let mut connections = String::from(
      r#"<dgm:cxn modelId="0" type="presOf" srcId="0" destId="100" srcOrd="0" destOrd="0"/>"#,
    );
    for i in 1..=count {
      let presentation = 100 + i;
      let transition = 300 + i;
      let parent_transition = 700 + i;
      let order = i - 1;
      if !orphan_first_node || i != 1 {
        points.push_str(&format!(r#"<dgm:pt modelId="{i}"/>"#));
      }
      points.push_str(&format!(
        r#"<dgm:pt modelId="{parent_transition}" type="parTrans" cxnId="{i}"/><dgm:pt modelId="{transition}" type="sibTrans" cxnId="{i}"/><dgm:pt modelId="{presentation}" type="pres"><dgm:prSet presAssocID="{i}" presName="item"/></dgm:pt>"#,
      ));
      connections.push_str(&format!(
        r#"<dgm:cxn modelId="{i}" type="parOf" srcId="0" destId="{i}" srcOrd="{order}" destOrd="0" parTransId="{parent_transition}" sibTransId="{transition}"/><dgm:cxn modelId="{presentation}" type="presOf" srcId="{i}" destId="{presentation}" srcOrd="0" destOrd="0"/><dgm:cxn modelId="{}" type="presParOf" srcId="100" destId="{presentation}" srcOrd="{}" destOrd="0"/>"#,
        200 + i,
        2 * order,
      ));
      if i < count {
        let transition_presentation = 400 + i;
        points.push_str(&format!(
          r#"<dgm:pt modelId="{transition_presentation}" type="pres"><dgm:prSet presAssocID="{transition}" presName="gap"/></dgm:pt>"#,
        ));
        connections.push_str(&format!(
          r#"<dgm:cxn modelId="{}" type="presParOf" srcId="100" destId="{transition_presentation}" srcOrd="{}" destOrd="0"/>"#,
          500 + i,
          2 * order + 1,
        ));
        if explicit_transition_binding {
          connections.push_str(&format!(
            r#"<dgm:cxn modelId="{}" type="presOf" srcId="{transition}" destId="{transition_presentation}" srcOrd="0" destOrd="0"/>"#,
            600 + i,
          ));
        }
      }
    }
    let data = dgm::DataModelRoot::from_bytes(format!(
      r#"<dgm:dataModel xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram"><dgm:ptLst>{points}</dgm:ptLst><dgm:cxnLst>{connections}</dgm:cxnLst></dgm:dataModel>"#,
    ).as_bytes()).expect("semantic and presentation nodes");
    let layout = dgm::LayoutDefinition::from_bytes(format!(r#"
      <dgm:layoutDef xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram">
        <dgm:layoutNode name="diagram"><dgm:alg type="snake"/><dgm:shape/><dgm:presOf/>
          <dgm:constrLst>
            <dgm:constr type="w" for="ch" ptType="node" refType="w"/>
            <dgm:constr type="h" for="ch" ptType="node" refType="w" refFor="ch" refPtType="node" fact="{aspect}"/>
            <dgm:constr type="w" for="ch" ptType="sibTrans" refType="w" refFor="ch" refPtType="node" fact="{gap}"/>
            <dgm:constr type="sp" refType="w" refFor="ch" refPtType="sibTrans"/>
          </dgm:constrLst>
          <dgm:forEach axis="ch" ptType="node">
            <dgm:layoutNode name="item"><dgm:alg type="tx"/><dgm:shape type="rect"/><dgm:presOf axis="self" ptType="node"/></dgm:layoutNode>
            <dgm:forEach axis="followSib" ptType="sibTrans" cnt="1"><dgm:layoutNode name="gap"><dgm:alg type="sp"/><dgm:shape/><dgm:presOf/></dgm:layoutNode></dgm:forEach>
          </dgm:forEach>
        </dgm:layoutNode>
      </dgm:layoutDef>"#).as_bytes()).expect("layout with sibling spaces");
    build_diagram_shape_tree(
      &data,
      &layout,
      None,
      None,
      RgbColor { r: 0, g: 0, b: 255 },
      DiagramBounds {
        x: 0.0,
        y: 0.0,
        width: 300.0,
        height: 150.0,
      },
    )
    .expect("diagram tree")
  }

  #[test]
  fn presentation_association_retains_spacer_type_without_pres_of_binding() {
    for count in [2, 4] {
      for explicit_binding in [false, true] {
        let tree = spacer_snake_tree(count, 0.6, 0.1, explicit_binding);
        assert_eq!(tree.children.len(), 2 * count - 1);
        for (index, child) in tree.children.iter().enumerate() {
          let expected = if index % 2 == 1 {
            assert!(is_pure_sibling_space(child));
            dgm::ElementValues::SiblingTransition
          } else {
            dgm::ElementValues::Node
          };
          assert_eq!(
            child.data_node_type,
            Some(expected),
            "count={count}, explicit={explicit_binding}"
          );
        }
      }
    }
  }

  #[test]
  fn parent_transition_uses_the_selected_connector_template() {
    use ooxmlsdk::sdk::SdkType;
    let layout = dgm::LayoutDefinition::from_bytes(br#"
      <dgm:layoutDef xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram">
        <dgm:layoutNode name="diagram"><dgm:alg type="hierChild"/>
          <dgm:forEach axis="ch" ptType="parTrans">
            <dgm:layoutNode name="active"><dgm:alg type="conn"/><dgm:shape type="conn"/></dgm:layoutNode>
          </dgm:forEach>
        </dgm:layoutNode>
      </dgm:layoutDef>"#).expect("layout");
    for (name, duplicate, expected) in [
      ("stored", false, 1),
      ("active", true, 1),
      ("stored", true, 0),
    ] {
      let data = dgm::DataModelRoot::from_bytes(format!(r#"
        <dgm:dataModel xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram">
          <dgm:ptLst>
            <dgm:pt modelId="1" type="doc"/>
            <dgm:pt modelId="2"/>
            <dgm:pt modelId="3" type="parTrans" cxnId="20"/>
            <dgm:pt modelId="10" type="pres"><dgm:prSet presAssocID="1" presName="diagram"/></dgm:pt>
            <dgm:pt modelId="11" type="pres"><dgm:prSet presAssocID="3" presName="{name}"/></dgm:pt>
            <dgm:pt modelId="12" type="pres"><dgm:prSet presAssocID="3" presName="other"/></dgm:pt>
          </dgm:ptLst>
          <dgm:cxnLst>
            <dgm:cxn modelId="20" type="parOf" srcId="1" destId="2" srcOrd="0" destOrd="0" parTransId="3"/>
            <dgm:cxn modelId="21" type="presOf" srcId="1" destId="10" srcOrd="0" destOrd="0"/>
            <dgm:cxn modelId="22" type="presParOf" srcId="10" destId="11" srcOrd="0" destOrd="0"/>
            <dgm:cxn modelId="23" type="presParOf" srcId="{}" destId="12" srcOrd="1" destOrd="0"/>
          </dgm:cxnLst>
        </dgm:dataModel>"#, if duplicate {10} else {11}).as_bytes()).expect("presentation graph");
      let tree = build_diagram_shape_tree(
        &data,
        &layout,
        None,
        None,
        RgbColor { r: 0, g: 0, b: 255 },
        DiagramBounds {
          x: 0.0,
          y: 0.0,
          width: 300.0,
          height: 150.0,
        },
      )
      .expect("diagram tree");
      assert_eq!(
        tree.children.len(),
        expected,
        "{name} with duplicate={duplicate}"
      );
      if let Some(wire) = tree.children.first() {
        assert_eq!(wire.internal_name, "active");
        assert!(wire.is_connector);
        assert_eq!(
          wire.data_node_type,
          Some(dgm::ElementValues::ParentTransition)
        );
      }
    }
  }

  #[test]
  fn authored_snake_spacing_keeps_orphan_presentation_node() {
    let mut tree = spacer_snake_tree_with_orphan(5, 0.6, 0.1, false, true);
    assert_eq!(tree.children.len(), 9);
    assert_eq!(tree.children[0].data_node_type, None);
    assert!(tree.children[0].has_geometry);
    let algorithm = tree.algorithms.last().expect("snake").clone();
    let constraints = tree.constraints.clone();
    assert!(authored_snake_slots(&tree, &algorithm, &constraints).is_some());
    snake_layout_tree(&mut tree, algorithm, &constraints);
    assert_eq!(tree.children.len(), 9);
    let first = &tree.children[0];
    assert!((first.height / first.width - 0.6).abs() < 0.00001);
    for child in tree.children.iter().step_by(2) {
      assert!((child.width - first.width).abs() < 0.0001);
      assert!((child.height - first.height).abs() < 0.0001);
    }
    assert!((tree.children[4].y - first.y).abs() < 0.0001);
    assert!(tree.children[6].y > first.y + first.height);
  }

  #[test]
  fn authored_snake_spacing_preserves_source_ratios_and_canvas_bounds() {
    for count in [2, 3, 4, 5, 6] {
      for aspect in [0.2, 0.6, 0.8] {
        for gap in [0.05, 0.15] {
          let mut tree = spacer_snake_tree(count, aspect, gap, false);
          let algorithm = tree.algorithms.last().expect("snake").clone();
          let constraints = tree.constraints.clone();
          assert!(authored_snake_slots(&tree, &algorithm, &constraints).is_some());
          snake_layout_tree(&mut tree, algorithm, &constraints);
          let content = tree
            .children
            .iter()
            .filter(|child| child.has_geometry)
            .collect::<Vec<_>>();
          assert_eq!(content.len(), count);
          let width = content[0].width;
          for child in &content {
            assert!((child.width - width).abs() < 0.001);
            assert!((child.height / child.width - aspect).abs() < 0.0001);
            assert!(child.x >= -0.001 && child.y >= -0.001);
            assert!(child.x + child.width <= tree.width + 0.001);
            assert!(child.y + child.height <= tree.height + 0.001);
          }
          for pair in content.windows(2) {
            let distance = if (pair[1].y - pair[0].y).abs() < 0.001 {
              pair[1].x - pair[0].x - pair[0].width
            } else {
              pair[1].y - pair[0].y - pair[0].height
            };
            assert!((distance / width - gap).abs() < 0.0001);
          }
          assert!(
            tree
              .children
              .iter()
              .filter(|child| is_pure_sibling_space(child))
              .all(|child| child.height == 0.0)
          );
        }
      }
    }
  }

  #[test]
  fn authored_snake_spacing_rejects_unresolved_or_non_spacer_layouts() {
    let tree = spacer_snake_tree(5, 0.6, 0.1, false);
    let algorithm = tree.algorithms.last().expect("snake").clone();
    assert!(authored_snake_slots(&tree, &algorithm, &tree.constraints).is_some());
    let mut missing_height = tree.clone();
    missing_height
      .constraints
      .retain(|constraint| constraint.target != dgm::ConstraintValues::Height);
    assert!(
      authored_snake_slots(&missing_height, &algorithm, &missing_height.constraints).is_none()
    );
    let constraints = missing_height.constraints.clone();
    snake_layout_tree(&mut missing_height, algorithm.clone(), &constraints);
    assert_eq!(
      missing_height.children.len(),
      5,
      "rejected spaces cannot become legacy cells"
    );
    let mut visible = tree.clone();
    visible.children[1].has_geometry = true;
    assert!(!is_pure_sibling_space(&visible.children[1]));
    assert!(authored_snake_slots(&visible, &algorithm, &visible.constraints).is_none());
    let mut ordinary = tree.clone();
    ordinary.children[1].data_node_type = Some(dgm::ElementValues::Node);
    assert!(authored_snake_slots(&ordinary, &algorithm, &ordinary.constraints).is_none());
    let mut unresolved = tree.clone();
    unresolved
      .constraints
      .iter_mut()
      .find(|constraint| constraint.target == dgm::ConstraintValues::Spacing)
      .unwrap()
      .ref_for_name = "absent".into();
    assert!(authored_snake_slots(&unresolved, &algorithm, &unresolved.constraints).is_none());
    let mut nonfinite = tree.clone();
    nonfinite
      .constraints
      .iter_mut()
      .find(|constraint| constraint.target == dgm::ConstraintValues::Height)
      .unwrap()
      .factor = f32::NAN;
    assert!(authored_snake_slots(&nonfinite, &algorithm, &nonfinite.constraints).is_none());
    let mut positioned = tree.clone();
    let mut position = positioned.constraints[0].clone();
    position.target = dgm::ConstraintValues::Left;
    positioned.constraints.push(position);
    assert!(authored_snake_slots(&positioned, &algorithm, &positioned.constraints).is_none());
    let mut child_sized = tree.clone();
    let mut child_width = child_sized.constraints[0].clone();
    child_width.for_name.clear();
    child_width.relationship = None;
    child_sized.children[0].direct_constraints.push(child_width);
    assert!(authored_snake_slots(&child_sized, &algorithm, &child_sized.constraints).is_none());
    let mut column = algorithm.clone();
    column.flow_direction = dgm::FlowDirectionValues::Column;
    assert!(authored_snake_slots(&tree, &column, &tree.constraints).is_none());
    let mut aligned = algorithm;
    aligned.vertical_alignment = Some(AxisAlignment::Center);
    assert!(authored_snake_slots(&tree, &aligned, &tree.constraints).is_none());
  }

  fn parameter(kind: dgm::ParameterIdValues, value: &str) -> dgm::Parameter {
    dgm::Parameter {
      r#type: kind,
      val: Some(value.to_string()),
    }
  }

  #[test]
  fn spatial_vertical_alignment_is_not_used_as_text_anchor() {
    let algorithm = dgm::Algorithm {
      r#type: dgm::AlgorithmValues::Linear,
      parameter: vec![
        parameter(dgm::ParameterIdValues::VerticalAlignment, "b"),
        parameter(dgm::ParameterIdValues::TextAnchorVertical, "t"),
      ],
      ..dgm::Algorithm::default()
    };
    let algorithm = layout_algorithm(&algorithm);
    assert_eq!(algorithm.vertical_alignment, Some(AxisAlignment::End));
    assert_eq!(
      algorithm.text_anchor_vertical,
      Some(dgm::TextAnchorVerticalValues::Top)
    );
  }

  #[test]
  fn connector_parameters_retain_route_ends_and_attachment_sets() {
    let algorithm = dgm::Algorithm {
      r#type: dgm::AlgorithmValues::Connector,
      parameter: vec![
        parameter(dgm::ParameterIdValues::ConnectionRoute, "curve"),
        parameter(dgm::ParameterIdValues::BendPoint, "beg"),
        parameter(dgm::ParameterIdValues::BeginningArrowheadStyle, "arr"),
        parameter(dgm::ParameterIdValues::EndStyle, "arr"),
        parameter(dgm::ParameterIdValues::BeginningPoints, "midL midR"),
        parameter(dgm::ParameterIdValues::EndPoints, "tCtr"),
        parameter(dgm::ParameterIdValues::SourceNode, "source"),
        parameter(dgm::ParameterIdValues::DestinationNode, "destination"),
        parameter(dgm::ParameterIdValues::ConnectorDimension, "2D"),
        parameter(dgm::ParameterIdValues::RouteShortestDistance, "true"),
      ],
      ..dgm::Algorithm::default()
    };
    let algorithm = layout_algorithm(&algorithm);
    assert_eq!(algorithm.connector_route, DiagramConnectorRoute::Curve);
    assert!(!algorithm.connector_bend_at_end);
    assert!(algorithm.connector_begin_arrow);
    assert_eq!(algorithm.connector_end_arrow, Some(true));
    assert_eq!(
      algorithm.connector_begin_points,
      ConnectorPointSet::MiddleLeftOrRight
    );
    assert_eq!(algorithm.connector_end_points, ConnectorPointSet::TopCenter);
    assert_eq!(algorithm.connector_source_node.as_deref(), Some("source"));
    assert_eq!(
      algorithm.connector_destination_node.as_deref(),
      Some("destination")
    );
    assert_eq!(
      algorithm.connector_dimension,
      Some(dgm::ConnectorDimensionValues::TwoDimension)
    );
    assert!(algorithm.connector_route_shortest_distance);
  }

  #[test]
  fn snake_parameters_retain_flow_breakpoint_and_offset() {
    let algorithm = dgm::Algorithm {
      r#type: dgm::AlgorithmValues::Snake,
      parameter: vec![
        parameter(dgm::ParameterIdValues::FlowDirection, "col"),
        parameter(dgm::ParameterIdValues::Breakpoint, "fixed"),
        parameter(dgm::ParameterIdValues::BreakpointFixedValue, "3"),
        parameter(dgm::ParameterIdValues::Offset, "off"),
        parameter(dgm::ParameterIdValues::ContinueDirection, "sameDir"),
      ],
      ..dgm::Algorithm::default()
    };
    let algorithm = layout_algorithm(&algorithm);
    assert_eq!(algorithm.flow_direction, dgm::FlowDirectionValues::Column);
    assert_eq!(algorithm.breakpoint, dgm::BreakpointValues::Fixed);
    assert_eq!(algorithm.breakpoint_fixed_value, 3);
    assert_eq!(algorithm.offset, dgm::OffsetValues::Offset);
    assert_eq!(
      algorithm.continue_direction,
      ContinueDirection::SameDirection
    );
  }

  #[test]
  fn named_connector_attachment_uses_the_requested_shape_edge() {
    let bounds = DiagramNamedBounds {
      name: "node".to_string(),
      x: 10.0,
      y: 20.0,
      width: 40.0,
      height: 30.0,
    };
    assert_eq!(
      diagram_bounds_attachment(&bounds, Some("bCtr"), (30.0, 100.0), false),
      (30.0, 50.0)
    );
    assert_eq!(
      diagram_bounds_attachment(&bounds, Some("midL midR"), (100.0, 35.0), true),
      (50.0, 35.0)
    );
  }
}
