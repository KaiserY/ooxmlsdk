//! BIFF line chart group adornments. The series order within a ChartFormat
//! selects the open and close values even when the chart has other groups.
use super::super::{printer, rgb};
use super::{ChartData, ExcelImport, Paint, Plot, fill, outline, rectangle, value};

pub(super) fn draw(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  plot: Plot,
  zoom: f32,
) {
  for group in &data.chart.line_extras {
    let members: Vec<_> = data
      .chart
      .series
      .iter()
      .filter(|s| s.group == group.group)
      .collect();
    let [first, .., last] = members.as_slice() else {
      continue;
    };
    let Some(scale) = data.scales[first.axis] else {
      continue;
    };
    let y = |v| printer(plot.y(v, scale));
    let bars = match group.bars.as_slice() {
      [up, down] => Some([up, down]),
      _ => None,
    };
    let high_low = group.high_low.and_then(|line| outline(Some(line), 0.25));
    let mut bodies = Vec::new();
    for i in 0..first.count {
      let Some(slot) = data.category_slot(import, first, i) else {
        continue;
      };
      let x = plot.x(slot);
      let at = |series: &super::Series| value(import, series, i as u16);
      if let Some((color, weight)) = high_low {
        let extent =
          crate::render::chart::linear_axis_source_extent(members.iter().filter_map(|s| at(s)));
        if let Some((lo, hi)) = extent {
          let x = printer(x);
          paint.line((x, y(hi)), (x, y(lo)), weight * zoom, color);
        }
      }
      let (Some(bars), Some(open), Some(close)) = (bars, at(first), at(last)) else {
        continue;
      };
      // An unchanged close is a one-dot down bar in Excel.
      let down = close <= open;
      let bar = bars[usize::from(down)];
      let half = plot.step * 50. / (100. + f32::from(bar.gap_percent.clamp(0, 500)));
      let top = y(open).min(y(close));
      let height = (y(close) - y(open))
        .abs()
        .max(crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI);
      let left = printer(x - half);
      bodies.push((down, bar, [left, top, printer(x + half) - left, height]));
    }
    // Office draws the stems first, then up bars and finally down bars.
    for down in [false, true] {
      for &(_, bar, rect) in bodies.iter().filter(|b| b.0 == down) {
        let color = fill(bar.area, Some(rgb(if down { 0 } else { 0xffffff })));
        let pen = outline(bar.line, 1.).map(|(c, w)| (c, w * zoom));
        rectangle(paint, rect, color, pen);
      }
    }
  }
}
