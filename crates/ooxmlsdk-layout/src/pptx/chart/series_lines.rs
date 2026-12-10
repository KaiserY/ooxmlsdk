use super::{
  ChartAxisPen, ChartSeriesKind, PageItem, RgbColor, SeriesGeometryContext, common_point,
  push_chart_line_segments, stacked_value_bounds, value_x, value_y,
};
use crate::common::{ShapeStyleValue, Stroke};

pub(super) fn lower(
  items: &mut Vec<PageItem>,
  context: &SeriesGeometryContext<'_, '_>,
  series_index: usize,
  stroke: &ShapeStyleValue<Stroke<'static>>,
  scale: f32,
) {
  if matches!(stroke, ShapeStyleValue::NoPaint) {
    return;
  }
  let chart = context.chart;
  let series = &chart.series[series_index];
  let plot = context.plot;
  let horizontal = series.kind == ChartSeriesKind::Bar;
  // A connection joins the facing edges of consecutive painted bars.
  // Excel spans a missing category, and reverses the endpoints when the
  // physical category order is reversed. Width and gap come from the bars.
  let mut previous = None;
  let segments = series
    .values
    .iter()
    .enumerate()
    .filter_map(|(index, value)| {
      let value = (*value)?;
      let slot = context
        .peer_slot
        .at(chart, series.kind, index, context.category_count)?;
      let (_, end) = stacked_value_bounds(chart, series_index, index, value);
      let (origin, span, ordinate) = if horizontal {
        (plot.top, plot.height, value_x(end, context.scale, plot))
      } else {
        (
          plot.left,
          plot.width,
          value_y(end, context.scale, plot.top, plot.height),
        )
      };
      let near = origin + (slot.center - slot.width * 0.5) as f32 * span;
      let far = origin + (slot.center + slot.width * 0.5) as f32 * span;
      let (last_near, last_far, last_ordinate) = previous.replace((near, far, ordinate))?;
      let (current, last) = if near > last_near {
        (near, last_far)
      } else {
        (far, last_near)
      };
      let point = |position, value| {
        if horizontal {
          common_point(value, position)
        } else {
          common_point(position, value)
        }
      };
      Some((point(current, ordinate), point(last, last_ordinate)))
    });
  push_chart_line_segments(
    items,
    ChartAxisPen {
      stroke: Some(stroke),
      color: RgbColor::default(),
      width_pt: 0.5 * scale,
    },
    segments,
    scale,
    true,
  );
}
