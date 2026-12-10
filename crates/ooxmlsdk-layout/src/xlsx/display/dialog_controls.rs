use super::*;
use crate::xlsx::object_resources::VmlShapeModel;

// Excel prints the dialog frame in the classic button-face and inactive
// caption colors, even when the VML shape has an explicit fill.
const FACE: RgbColor = RgbColor {
  r: 240,
  g: 240,
  b: 240,
};
const CAPTION: RgbColor = RgbColor {
  r: 191,
  g: 205,
  b: 219,
};
const BLACK: RgbColor = RgbColor { r: 0, g: 0, b: 0 };
const DOT: f32 = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;

pub(super) fn push_dialog(
  items: &mut Vec<PageItem>,
  shape: &VmlShapeModel,
  rect: CellRect,
  scale: f32,
) {
  let frame = units::quantize_points_to_office_print_grid(scale);
  let background = RectItem {
    x_pt: rect.x_pt,
    y_pt: rect.y_pt,
    width_pt: rect.width_pt,
    height_pt: rect.height_pt,
    fill_color: Some(FACE),
    fill_opacity: 1.0,
    stroke: Some(BorderStyle {
      width_pt: frame,
      ..Default::default()
    }),
    stroke_opacity: 1.0,
  };
  let title = RectItem {
    x_pt: rect.x_pt + DOT,
    y_pt: rect.y_pt + DOT,
    width_pt: (rect.width_pt - DOT).max(0.0),
    height_pt: (15.0 * scale).min((rect.height_pt - DOT).max(0.0)),
    fill_color: Some(CAPTION),
    stroke: None,
    ..background
  };
  let title_bottom = title.y_pt + title.height_pt;
  items.push(PageItem::Rect(background));
  items.push(PageItem::Rect(RectItem {
    y_pt: title_bottom,
    height_pt: (rect.y_pt + rect.height_pt - title_bottom).clamp(0.0, 8.0 * DOT),
    fill_color: Some(BLACK),
    ..title
  }));
  items.push(PageItem::Rect(title));
  let title_rect = CellRect {
    height_pt: title_bottom + 8.0 * DOT - rect.y_pt,
    ..rect
  };
  push_caption(items, shape, title_rect, scale, true);
}

pub(super) fn push_button(
  items: &mut Vec<PageItem>,
  shape: &VmlShapeModel,
  rect: CellRect,
  scale: f32,
) {
  // The printed rounding is 41 printer dots on each axis, capped separately
  // at half the width/height. Print scaling resizes the anchor, not the arc.
  let radius = 41.0 * DOT;
  let commands = rounded_rectangle_commands(
    rect.width_pt,
    rect.height_pt,
    radius.min(rect.width_pt * 0.5),
    radius.min(rect.height_pt * 0.5),
  );
  let translation = Affine::translate((f64::from(rect.x_pt), f64::from(rect.y_pt)));
  items.push(PageItem::Path(common::PathItem {
    bounds: common_rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt),
    points: Vec::new(),
    commands: common::drawingml_geometry::transform_commands(commands, translation),
    closed: true,
    fill: common::Fill::Solid(common_rgb(
      RgbColor {
        r: 255,
        g: 255,
        b: 255,
      },
      1.0,
    )),
    stroke: Some(common_stroke_from_border(
      BorderStyle {
        width_pt: XLSX_DRAWINGML_HAIRLINE_WIDTH_PT,
        ..Default::default()
      },
      1.0,
    )),
  }));
  push_caption(items, shape, rect, scale, false);
}

fn push_caption(
  items: &mut Vec<PageItem>,
  shape: &VmlShapeModel,
  rect: CellRect,
  scale: f32,
  title: bool,
) {
  if shape.text.is_empty() {
    return;
  }
  let mut style = vml_shape_text_style(shape, 8.0, scale);
  apply_legacy_vml_gdi_text_metrics(&mut TextMetrics::new(), &shape.text, &mut style);
  // A fixed eight-dot margin sits inside the scaled frame inset.
  let frame_inset = units::quantize_points_to_office_print_grid(0.375 * scale);
  let inset = 8.0 * DOT + frame_inset;
  let top = if title { frame_inset } else { inset };
  let right = if title { frame_inset } else { inset };
  let bottom = if title { 0.0 } else { inset };
  let clip = common_rect(
    rect.x_pt + inset,
    rect.y_pt + top,
    (rect.width_pt - inset - right).max(0.0),
    (rect.height_pt - top - bottom).max(0.0),
  );
  let layout = DrawingTextLayout {
    alignment: match shape.text_horizontal_alignment.as_deref() {
      Some("Center") => a::TextAlignmentTypeValues::Center,
      Some("Right") => a::TextAlignmentTypeValues::Right,
      _ => a::TextAlignmentTypeValues::Left,
    },
    anchor: match shape.text_vertical_alignment.as_deref() {
      Some("Center") => a::TextAnchoringTypeValues::Center,
      Some("Bottom") => a::TextAnchoringTypeValues::Bottom,
      _ => a::TextAnchoringTypeValues::Top,
    },
    left_inset_pt: inset,
    right_inset_pt: right,
    top_inset_pt: top,
    // Excel reserves one scaled point below a button's line box when
    // centering or bottom-aligning its caption within this same clip.
    bottom_inset_pt: bottom + units::quantize_points_to_office_print_grid(scale),
    ..Default::default()
  };
  let start = items.len();
  render_drawing_text(
    items,
    &shape.text,
    rect,
    Some(style),
    Some(layout),
    None,
    None,
  );
  for item in &mut items[start..] {
    if let PageItem::Text(text) = item {
      text.paint_clip = Some(clip);
    }
  }
}
