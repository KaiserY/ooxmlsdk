use kurbo::Affine;

use crate::common::{BlendMode, GroupClip};
use crate::model::{PageItem, common_rect};
use crate::pptx::drawingml::shape::{Point, Shape, ShapeService, Size};
use crate::pptx::drawingml::text_body::TextBody;
use crate::pptx::shape::PptShape;
use crate::pptx::shape_group_context::{apply_chart_shape_properties, apply_transform_2d};
use crate::pptx::slide::{ChartDrawingResource, ShapeLocation};
use crate::render::chart_user_shapes::{ChartShapeAnchor, anchored_shapes};

use super::{DisplayOffset, GroupPlacement, PptxLoweringContext, lower_shape, slide_theme};

pub(super) fn lower(
  context: PptxLoweringContext<'_>,
  chart: &Shape,
  offset: DisplayOffset,
  drawing: &ChartDrawingResource,
  source_path: &[usize],
  items: &mut Vec<PageItem>,
) {
  let width = offset.width_pt(chart.size.cx);
  let height = offset.height_pt(chart.size.cy);
  if width <= 0.0 || height <= 0.0 {
    return;
  }
  let theme = slide_theme(context.import, context.slide).map(|theme| &theme.format_scheme);
  let origin = offset.0 * kurbo::Point::new(chart.position.x as f64, chart.position.y as f64);
  let placement = GroupPlacement {
    layout: DisplayOffset(Affine::translate(origin.to_vec2())),
    ..Default::default()
  };
  let frame_size = (
    (chart.size.cx as f64) * f64::from(offset.scale_x()),
    (chart.size.cy as f64) * f64::from(offset.scale_y()),
  );
  let mut overlay = Vec::new();
  let mut path = source_path.to_vec();
  let slot = path.len();
  path.push(0);
  for (index, (anchor, source)) in anchored_shapes(&drawing.user_shapes).enumerate() {
    let transform = source.shape_properties.transform2_d.as_deref();
    let mut shape = PptShape::new(ShapeService::Custom, ShapeLocation::Slide);
    apply_transform_2d(&mut shape.shape, transform);
    let Some((position, size)) = anchor_geometry(anchor, frame_size, shape.shape.rotation) else {
      continue;
    };
    let non_visual = &source
      .non_visual_shape_properties
      .non_visual_drawing_properties;
    shape.shape.hidden = non_visual
      .hidden
      .as_ref()
      .is_some_and(|value| value.as_bool());
    shape.shape.id = Some(non_visual.id);
    shape.shape.name = Some(non_visual.name.clone());
    shape.shape.description.clone_from(&non_visual.description);
    shape.shape.title.clone_from(&non_visual.title);
    shape.shape.position = position;
    shape.shape.size = size;
    apply_chart_shape_properties(&mut shape.shape, &source.shape_properties);
    if let Some(fill) = shape.shape.fill_properties.as_mut() {
      fill.bind_bitmap(&drawing.image_resources);
    }
    if let Some(style) = &source.style {
      shape.shape.set_dml_style_references(
        &style.line_reference,
        &style.fill_reference,
        &style.effect_reference,
        &style.font_reference,
      );
    }
    if let Some(source) = &source.text_body {
      let mut body = TextBody::from_chart_drawing(source);
      if let Some(defaults) = &context.slide.theme_text_body_defaults {
        body.inherit_theme_body_properties(defaults);
      }
      shape.shape.set_text_body(body);
    }
    let mut shape = shape.into_shape(context.slide);
    shape.apply_text_styles();
    shape.create_and_insert(theme);
    path[slot] = index;
    lower_shape(context, &shape, placement, &path, &mut overlay, None);
  }
  if !overlay.is_empty() {
    items.push(PageItem::Group {
      mask: None,
      clip: Some(GroupClip::Rect(common_rect(
        offset.x_pt(chart.position.x),
        offset.y_pt(chart.position.y),
        width,
        height,
      ))),
      transform: None,
      blend_mode: BlendMode::Normal,
      opacity: 1.0,
      items: overlay,
    });
  }
}

fn anchor_geometry(
  anchor: ChartShapeAnchor,
  frame_size: (f64, f64),
  rotation: f64,
) -> Option<(Point, Size)> {
  let bounds = anchor.bounds(frame_size, 1.0)?;
  let (mut width, mut height) = (bounds.width(), bounds.height());
  let center = bounds.center();
  // PowerPoint keeps the anchor center and exchanges the unrotated shape
  // dimensions when the rotation is closer to vertical than horizontal.
  if (45.0..135.0).contains(&rotation.rem_euclid(180.0)) {
    std::mem::swap(&mut width, &mut height);
  }
  Some((
    Point {
      x: (center.x - width * 0.5).round() as i64,
      y: (center.y - height * 0.5).round() as i64,
    },
    Size {
      cx: width.round() as i64,
      cy: height.round() as i64,
    },
  ))
}
