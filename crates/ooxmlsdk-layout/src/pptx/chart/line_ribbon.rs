//! Physical ribbons in perspective line charts.
use super::*;
use crate::common::{Fill, GradientFill, ShapeStyleValue};
use crate::render::chart::LinearAxisScale;

pub(super) fn runs(
  chart: &ClusteredColumnChart<'_>,
  series_index: usize,
  plot: PlotRect,
  scale: LinearAxisScale,
  categories: usize,
) -> impl Iterator<Item = Vec<(f32, f32)>> {
  let series = &chart.series[series_index];
  series
    .values
    .split_inclusive(|value| value.is_none_or(|value| !value.is_finite()))
    .scan(0, move |start, values| {
      let first = *start;
      *start += values.len();
      Some((first, values))
    })
    .filter_map(move |(first, values)| {
      let points = values
        .iter()
        .enumerate()
        .filter_map(|(offset, value)| {
          let index = first + offset;
          let value = value.filter(|value| value.is_finite())?;
          let value = if matches!(
            series.grouping,
            ChartSeriesGrouping::Stacked | ChartSeriesGrouping::PercentStacked
          ) {
            stacked_value_bounds(chart, series_index, index, value).1
          } else {
            value
          };
          let display_index = category_display_index(chart, index, categories);
          Some((
            category_point_x_with_date_shift(
              chart,
              display_index,
              categories,
              plot,
              chart.host == crate::render::chart::ChartHostApplication::Spreadsheet,
            ),
            value_y(value, scale, plot.top, plot.height),
            index,
          ))
        })
        .collect::<Vec<_>>();
      (points.len() >= 2).then(|| {
        if series.smooth == Some(true) {
          sample_cardinal_chart_line(&points, 12)
        } else {
          points.into_iter().map(|(x, y, _)| (x, y)).collect()
        }
      })
    })
}

enum Paint<'a> {
  Solid(RgbColor),
  Linear(&'a GradientFill<'static>),
}

pub(super) fn mesh(
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  geometry: SeriesPlotGeometry<'_>,
) -> Option<cartesian_prism::PrismMesh> {
  let projection = geometry.projection_3d?;
  let supported = match style.layout_profile {
    ChartLayoutProfile::Excel => {
      chart.date_axis.is_some() || (!style.chartsheet && chart.category_axis.is_some())
    }
    ChartLayoutProfile::PowerPoint => chart.category_axis.is_some(),
    _ => false,
  };
  if !supported
    || projection.camera_distance.is_none()
    || !chart.series.iter().all(|series| {
      series.is_3d
        && series.kind == ChartSeriesKind::Line
        && series.grouping == ChartSeriesGrouping::Standard
    })
  {
    return None;
  }
  let mut mesh = cartesian_prism::PrismMesh::new(projection, ChartSpecular::None);
  mesh.scene.snap_to_subpixels =
    style.layout_profile == ChartLayoutProfile::PowerPoint || chart.date_axis.is_some();
  for (index, series) in chart.series.iter().enumerate() {
    let fill = style.series_styles.get(index).map(|style| &style.fill);
    let paint = match fill {
      Some(ShapeStyleValue::NoPaint | ShapeStyleValue::Paint(Fill::None)) => continue,
      Some(ShapeStyleValue::Paint(Fill::Solid(color))) if color.a == 255 => {
        Paint::Solid(chart_common_color(*color))
      }
      Some(ShapeStyleValue::Paint(Fill::Gradient(gradient)))
        if gradient.path.is_none() && gradient.stops.iter().all(|stop| stop.color.a == 255) =>
      {
        Paint::Linear(gradient)
      }
      Some(ShapeStyleValue::Paint(_)) => return None,
      _ if series.line_hidden => continue,
      _ => Paint::Solid(*style.series_colors.get(index)?),
    };
    let scale = geometry.axis_scales.get(series.axis_set_index)?.y;
    let (front, back) = chart_3d_series_depth_slot(chart, index);
    for run in runs(chart, index, geometry.plot, scale, geometry.category_count) {
      for pair in run.windows(2) {
        let a = projection.model_point(pair[0].0, pair[0].1, front);
        let b = projection.model_point(pair[1].0, pair[1].1, front);
        let back_z = (back - 0.5) * projection.model_depth;
        segment(&mut mesh, a, b, back_z, projection.model_width, &paint);
      }
    }
  }
  Some(mesh)
}

fn segment(
  mesh: &mut cartesian_prism::PrismMesh,
  a: [f32; 3],
  b: [f32; 3],
  back_z: f32,
  model_width: f32,
  paint: &Paint<'_>,
) {
  let dx = b[0] - a[0];
  let dy = b[1] - a[1];
  let length = dx.hypot(dy);
  if length <= f32::EPSILON {
    return;
  }
  let tangent = [dx / length, dy / length];
  let normal = [-tangent[1], tangent[0]];
  // Excel's segment outline is 0.28 units wide on the width-100 chart grid.
  // Each segment closes both ends and maps the fill through its own XY bounds.
  let radius = model_width * 0.0014;
  let offset = |mut point: [f32; 3], side| {
    point[0] += side * radius * normal[0];
    point[1] += side * radius * normal[1];
    point
  };
  let front = [
    offset(a, 1.0),
    offset(b, 1.0),
    offset(b, -1.0),
    offset(a, -1.0),
  ];
  let back = front.map(|[x, y, _]| [x, y, back_z]);
  let [left, top]: [f64; 2] =
    std::array::from_fn(|axis| f64::from(a[axis].min(b[axis]) - radius * normal[axis].abs()));
  let [width, height]: [f64; 2] = std::array::from_fn(|axis| {
    f64::from((a[axis] - b[axis]).abs() + 2.0 * radius * normal[axis].abs())
  });
  let material = match paint {
    Paint::Linear(gradient) => mesh
      .scene
      .linear_material(gradient, [0.0, 0.0, width, height]),
    Paint::Solid(_) => 0,
  };
  let mut face = |vertices, normal| match paint {
    Paint::Solid(color) => {
      let light = office_chart_lit_color(*color, normal, ChartSpecular::None);
      mesh.face(vertices, [light; 2]);
    }
    Paint::Linear(_) => {
      let uv =
        vertices.map(|[x, y, _]| [(f64::from(x) - left) / width, (f64::from(y) - top) / height]);
      let white = RgbColor {
        r: 255,
        g: 255,
        b: 255,
      };
      let light = office_chart_lit_color(white, normal, ChartSpecular::None);
      mesh.material_face(vertices, uv, material, f32::from(light.r) / 255.0, [0.0; 4]);
    }
  };
  face(front, [0.0, 0.0, 1.0]);
  face(back, [0.0, 0.0, -1.0]);
  let side_normals = [normal, tangent, normal.map(|v| -v), tangent.map(|v| -v)];
  for (i, [x, y]) in side_normals.into_iter().enumerate() {
    let next = (i + 1) % 4;
    face([front[i], front[next], back[next], back[i]], [x, -y, 0.0]);
  }
}
