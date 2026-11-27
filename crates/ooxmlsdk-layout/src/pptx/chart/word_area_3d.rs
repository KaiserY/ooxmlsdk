//! Word perspective area charts use category slots for the camera volume and
//! a depth-tested solid with physical outlines for each series.

use super::*;

pub(super) fn model(
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  category_count: usize,
) -> Option<(f32, f32)> {
  let first = chart.series.first()?;
  if style.layout_profile != ChartLayoutProfile::Word
    || chart.view_3d.is_none_or(|view| view.right_angle_axes)
    || category_count < 2
    || chart.category_axis.is_none()
    || chart.axis_sets.len() != 1
    || chart.axis_sets[0].series_axis.is_some()
    || chart.plot_layout.is_some()
    || chart.data_table.is_some()
    || chart.category_axis_title.is_some()
    || chart.value_axis_title.is_some()
    || chart.category_hierarchy.is_some()
    || chart.legend_layout.is_some()
    || !matches!(
      chart.legend_position,
      None | Some(ChartLegendPosition::Bottom | ChartLegendPosition::Right)
    )
    || !chart.series.iter().all(|series| {
      series.is_3d && series.kind == ChartSeriesKind::Area && series.grouping == first.grouping
    })
  {
    return None;
  }
  // Standard areas have one logical row per series. Stacked areas share a
  // row, and their thickness includes the authored gap on either side.
  // Word's automatic height uses category intervals for a stack and an
  // integer average of rows and intervals for a standard area.
  let intervals = category_count - usize::from(!chart.category_axis_shifted);
  let n = category_count as f32;
  Some(if first.grouping == ChartSeriesGrouping::Standard {
    (
      ((chart.series.len() + intervals) / 2) as f32 / n,
      chart.series.len() as f32 / n,
    )
  } else {
    (
      intervals as f32 / n,
      word_category_slot_model_depth(chart, category_count),
    )
  })
}

pub(super) fn runs(
  chart: &ClusteredColumnChart<'_>,
  series_index: usize,
  plot: PlotRect,
  scale: crate::render::chart::LinearAxisScale,
  category_count: usize,
) -> Vec<Vec<[(f32, f32); 2]>> {
  let series = &chart.series[series_index];
  let stacked = matches!(
    series.grouping,
    ChartSeriesGrouping::Stacked | ChartSeriesGrouping::PercentStacked
  );
  let mut runs = Vec::new();
  let mut run = Vec::new();
  for (index, value) in series.values.iter().enumerate() {
    let Some(value) = value.filter(|v| v.is_finite()) else {
      if run.len() >= 2 {
        runs.push(std::mem::take(&mut run));
      } else {
        run.clear();
      }
      continue;
    };
    let x = series_category_point_x(
      chart,
      series.kind,
      category_display_index(chart, index, category_count),
      category_count,
      plot,
    );
    let (bottom, top) = if stacked {
      stacked_value_bounds(chart, series_index, index, value)
    } else {
      (scale.minimum, value)
    };
    run.push([top, bottom].map(|v| (x, value_y(v, scale, plot.top, plot.height))));
  }
  if run.len() >= 2 {
    runs.push(run);
  }
  runs
}

type Vertex = [f32; 3];

struct AreaMesh {
  scene: word_pie_scene::Scene,
  projection: Chart3DProjection,
}

impl AreaMesh {
  fn triangle(&mut self, vertices: [Vertex; 3], color: RgbColor) {
    let p = self.projection;
    let points = vertices.map(|v| {
      let (x, y) = p.project_model(v);
      [f64::from(x), f64::from(y)]
    });
    let depth = vertices.map(|v| {
      let rotated = rotate_chart_model_point(p.rotate_x_rad, p.rotate_y_rad, v);
      1.0 / f64::from(p.camera_distance.unwrap_or(0.0) + rotated[2])
    });
    self.scene.projected_triangle(points, depth, color);
  }

  fn face(&mut self, corners: [Vertex; 4], color: RgbColor, normal: Vertex) {
    let color = office_chart_surface_color(color, normal, [0.0, 0.0, 1.0], false);
    let [a, b, c, d] = corners;
    self.triangle([a, b, c], color);
    self.triangle([a, c, d], color);
  }

  fn edge(&mut self, a: Vertex, b: Vertex, stroke: Option<(RgbColor, f32)>) {
    if let Some((pen, radius)) = stroke {
      for tri in word_parallel_lines::tube(&[a, b], radius) {
        self.triangle(tri, pen);
      }
    }
  }

  fn run(
    &mut self,
    run: &[[(f32, f32); 2]],
    depths: [f32; 2],
    fill: Option<RgbColor>,
    stroke: Option<(RgbColor, f32)>,
  ) {
    let p = self.projection;
    let sections = run
      .iter()
      .map(|section| {
        let vertex = |i: usize, d: f32| p.model_point(section[i].0, section[i].1, d);
        [
          vertex(0, depths[0]),
          vertex(1, depths[0]),
          vertex(1, depths[1]),
          vertex(0, depths[1]),
        ]
      })
      .collect::<Vec<_>>();
    let sign = if sections[0][0][0] <= sections[sections.len() - 1][0][0] {
      1.0
    } else {
      -1.0
    };
    for (i, section) in sections.iter().enumerate() {
      let end = i == 0 || i + 1 == sections.len();
      self.edge(section[0], section[3], stroke);
      self.edge(section[1], section[2], stroke);
      if end {
        self.edge(section[0], section[1], stroke);
        self.edge(section[3], section[2], stroke);
        if let Some(color) = fill {
          self.face(
            *section,
            color,
            [if i == 0 { -sign } else { sign }, 0.0, 0.0],
          );
        }
      }
      let Some(next) = sections.get(i + 1) else {
        break;
      };
      for edge in 0..4 {
        let j = (edge + 1) % 4;
        self.edge(section[edge], next[edge], stroke);
        if let Some(color) = fill {
          let normal = match edge {
            0 => [0.0, 0.0, 1.0],
            2 => [0.0, 0.0, -1.0],
            _ => {
              let dx = next[edge][0] - section[edge][0];
              let dy = next[edge][1] - section[edge][1];
              let length = dx.hypot(dy);
              if length <= f32::EPSILON {
                continue;
              }
              let side = if edge == 3 { sign } else { -sign };
              [side * dy / length, side * dx / length, 0.0]
            }
          };
          self.face(
            [section[edge], next[edge], next[j], section[j]],
            color,
            normal,
          );
        }
      }
    }
  }
}

pub(super) fn mesh(
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  geometry: SeriesPlotGeometry<'_>,
) -> Option<word_pie_scene::Scene> {
  let projection = geometry.projection_3d?;
  let mut mesh = AreaMesh {
    scene: Default::default(),
    projection,
  };
  for (index, series) in chart.series.iter().enumerate() {
    let shape = style.series_styles.get(index)?;
    let color = match &shape.fill {
      crate::common::ShapeStyleValue::NoPaint
      | crate::common::ShapeStyleValue::Paint(crate::common::Fill::None) => None,
      crate::common::ShapeStyleValue::Unspecified => Some(*style.series_colors.get(index)?),
      crate::common::ShapeStyleValue::Paint(crate::common::Fill::Solid(color))
        if color.a == 255 =>
      {
        Some(chart_common_color(*color))
      }
      _ => return None,
    };
    let stroke = chart_style_stroke_fallback(shape).map(|(color, width)| {
      (
        projection.unlit_pen_color(color),
        width.max(1.0) * style.stroke_scale * projection.model_width
          / (2.0 * projection.input.width),
      )
    });
    let slots = if series.grouping == ChartSeriesGrouping::Standard {
      chart.series.len()
    } else {
      1
    };
    let slot = if slots == 1 { 0 } else { index };
    let thickness = 1.0 / (1.0 + series.gap_depth_percent as f32 / 100.0);
    let front = (slot as f32 + (1.0 - thickness) * 0.5) / slots as f32;
    let depths = [front, front + thickness / slots as f32];
    let scale = geometry.axis_scales.get(series.axis_set_index)?.y;
    for run in runs(chart, index, geometry.plot, scale, geometry.category_count) {
      mesh.run(&run, depths, color, stroke);
    }
  }
  Some(mesh.scene)
}

// Try both end captions horizontally in the nominal plot. Word tests the
// first projected slot against the unwrapped caption and its text padding.
// Resizing the chart, shifting the category axis or adding a deep series
// changes this decision before the final camera fits the rotated captions.
pub(super) fn labels(
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  frame: ChartFrame,
  plot: PlotRect,
  model: (f32, f32),
  category_count: usize,
  metrics: &mut TextMetrics,
) -> Option<WordHorizontalCategoryLabels> {
  let axis = chart.category_axis?;
  let view = chart.view_3d?;
  let device = style.stroke_scale;
  let horizontal_margin = |text: Option<&String>, metrics: &mut TextMetrics| {
    let width = text.map_or(0.0, |text| {
      word_chart_tick_label_width(text, &style.category_label, metrics)
    });
    let half_slot = if chart.category_axis_shifted {
      (frame.width_pt - 10.0 * device) / category_count as f32 * 0.5
    } else {
      0.0
    };
    11.0 * device + (width * 0.5 - half_slot).max(0.0)
  };
  let (first, last) = if chart.category_axis_reversed {
    (chart.categories.last(), chart.categories.first())
  } else {
    (chart.categories.first(), chart.categories.last())
  };
  let left = plot
    .left
    .max(frame.x_pt + horizontal_margin(first, metrics));
  let right =
    (plot.left + plot.width).min(frame.x_pt + frame.width_pt - horizontal_margin(last, metrics));
  let trial = PlotRect {
    left,
    top: plot.top,
    width: right - left,
    height: plot.height,
  };
  let spacing = if trial.width > 0.0 && trial.height > 0.0 {
    let projection =
      Chart3DProjection::perspective_grid(view, trial, trial.height / trial.width, model);
    let intervals = category_count - usize::from(!chart.category_axis_shifted);
    let y = trial.top + trial.height;
    let first = projection.project(left, y, 0.0);
    let second = projection.project(left + trial.width / intervals as f32, y, 0.0);
    (second.0 - first.0).abs() - style.category_label.font_size_pt * 0.6
  } else {
    0.0
  };
  Some(word_horizontal_category_label_layout_with_padding(
    axis,
    &chart.categories,
    spacing.max(0.0),
    None,
    None,
    &style.category_label,
    metrics,
  ))
}
