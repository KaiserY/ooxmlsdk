//! BIFF area groups. The stack is computed in source units, then the
//! worksheet printer grid positions the axes, filled contours and keys.
use olecfsdk::xls::ChartAreaRecordFlags as Flags;

use super::super::{PageItem, common_point, common_rect};
use super::{
  BLACK, CellRect, ChartData, ChartHost, ExcelImport, Paint, Plot, Series, axis_number_format,
  cartesian, classic, common, common_rgb, printer, rgb, shared_chart, value,
};
use crate::common::drawingml_image_effects as fx;
use crate::pptx::chart::{
  ChartFrame, excel_chart, word_chart_symbol_line_height, word_chart_tick_label_width,
  worksheet_area_shadow,
};
use crate::render::chart::LinearAxisScale;

pub(super) fn gel_fill(
  import: &ExcelImport,
  brush: &super::GelFill,
) -> Option<common::Fill<'static>> {
  match brush {
    super::GelFill::Solid(c) => Some(common::Fill::Solid(common_rgb(
      import.styles.binary_shape_color(*c)?,
      1.,
    ))),
    super::GelFill::Linear(fill) => {
      let stops = fill
        .stops
        .iter()
        .map(|s| {
          Some(common::GradientStop {
            position: (s.position as f32 / 65536.).clamp(0., 1.),
            color: common_rgb(import.styles.binary_shape_color(s.color)?, 1.),
            scheme: None,
          })
        })
        .collect::<Option<Vec<_>>>()?;
      // The original color table selects the sampled two-stop brush
      // or linear multi-stop interpolation before focus reflection.
      Some(common::Fill::Gradient(common::GradientFill {
        interpolation: super::super::office_drawing_gradient_interpolation(stops.len()),
        reflect_linear_tile_for_pdf: true,
        stops: common::drawingml_gradient::legacy_linear_ramp(stops, fill.angle, fill.focus),
        angle_degrees: Some((90. - fill.angle).rem_euclid(360.)),
        ..Default::default()
      }))
    }
  }
}

fn series_fill(import: &ExcelImport, series: &Series, index: usize) -> common::Fill<'static> {
  if let Some(fill @ super::GelFill::Linear(_)) = &series.style.fill
    && let Some(brush) = gel_fill(import, fill)
  {
    return brush;
  }
  let palette = import.styles.binary_series_fill(index);
  super::series_color(import, series, palette).map_or(common::Fill::None, |c| {
    common::Fill::Solid(common_rgb(c, 1.))
  })
}

// Excel 12's built-in Theme has no fmtScheme stream. These are the
// effectStyleLst outer shadows, in EMU, for subtle and moderate/intense
// effects. A themed series inherits the chart style even if its downlevel
// SerFmt does not request a shadow.
fn theme_shadow(style: u8) -> Option<fx::ImageEffect> {
  let (distance, opacity) =
    match shared_chart::automatic_chart_data_point_effect_style_index(style)? {
      1 => (20_000., 0.38_f32),
      _ => (23_000., 0.35_f32),
    };
  Some(fx::ImageEffect::OuterShadow {
    blur_radius_px: 40_000. / 9_525.,
    distance_px: distance / 9_525.,
    raster_length_scale: 1.,
    distance_length_scale: 1.,
    bounds_radius_scale: 1.,
    bounds_radius_offset_px: 0.,
    blur_kernel: fx::ShadowBlurKernel::Direct2dGaussian,
    direction_degrees: 90.,
    distance_mode: fx::ShadowDistanceMode::PostTransformOffset,
    transform: fx::ImageEffectTransform::IDENTITY,
    alignment: (0.5, 0.5),
    rotate_with_shape: false,
    color: fx::ResolvedEffectColor {
      color: BLACK,
      alpha: (opacity * 255.).round() as u8,
    },
  })
}

fn contour(
  mut points: Vec<(f32, f32)>,
  clip: CellRect,
  fill: common::Fill<'static>,
) -> Option<common::PathItem<'static>> {
  super::super::clip_cell_polygon(&mut points, clip);
  let mut left = f32::INFINITY;
  let mut right = f32::NEG_INFINITY;
  let mut top = f32::INFINITY;
  let mut bottom = f32::NEG_INFINITY;
  let points = points
    .into_iter()
    .map(|(x, y)| {
      left = left.min(x);
      right = right.max(x);
      top = top.min(y);
      bottom = bottom.max(y);
      common_point(x, y)
    })
    .collect();
  (left < right && top < bottom).then_some(common::PathItem {
    bounds: common_rect(left, top, right - left, bottom - top),
    points,
    commands: Vec::new(),
    closed: true,
    fill,
    stroke: None,
  })
}

fn stack(values: &mut [f64], flags: Flags) {
  if flags.contains(Flags::DISPLAY_AS_PERCENTAGE) {
    super::normalize_percent(values);
  }
  if flags.contains(Flags::STACKED) {
    let mut sum = 0.;
    for v in values {
      sum += *v;
      *v = sum;
    }
  }
}

struct AreaPlot {
  plot: Plot,
  scale: LinearAxisScale,
  flags: Flags,
  shifted: bool,
  count: usize,
}

impl AreaPlot {
  fn category_x(&self, i: usize) -> f32 {
    let Self {
      plot,
      count,
      shifted,
      ..
    } = *self;

    if count == 1 {
      plot.left + plot.width * 0.5
    } else if shifted {
      plot.x(i)
    } else {
      plot.left + plot.step * i as f32
    }
  }

  fn draw_series(
    &self,
    paint: &mut Paint<'_>,
    samples: &[Vec<f64>],
    series: &[Series],
    fills: &[common::Fill<'static>],
    theme: Option<u8>,
    host: ChartHost,
  ) {
    let Self {
      plot,
      scale,
      flags,
      count,
      ..
    } = *self;
    let Plot {
      left,
      top,
      bottom,
      width,
      ..
    } = plot;
    // The upper and lower contours share every category. Draw the
    // shadows beneath all the fills and clip the offset to the plot.
    let bounds = CellRect {
      x_pt: left,
      y_pt: top,
      width_pt: width,
      height_pt: bottom - top,
    };
    let shadow_bounds =
      excel_chart::area_shadow_bounds(common_rect(left, top, width, bottom - top), 1.);
    let (print, dpi, _) = host.output();
    let mut foreground = Vec::with_capacity(fills.len());
    for (i, fill) in fills.iter().enumerate() {
      let point = |j: usize, upper: bool| {
        let v = if upper {
          samples[j][i]
        } else if i > 0 && flags.contains(Flags::STACKED) {
          samples[j][i - 1]
        } else {
          0.
        };
        (self.category_x(j), plot.y(v, scale))
      };
      let points = (0..count)
        .map(|j| point(j, true))
        .chain((0..count).rev().map(|j| point(j, false)));
      let Some(path) = contour(points.clone().collect(), bounds, fill.clone()) else {
        continue;
      };
      let style = &series[i].style;
      if let Some(id) = theme.filter(|_| style.automatic_fill) {
        if let Some(effect) = theme_shadow(id)
          && let Some(shadow) = worksheet_area_shadow(&path, &effect, shadow_bounds, dpi, print.0)
        {
          paint.items.push(PageItem::Image(shadow));
        }
      } else if style.shadow.unwrap_or(flags.contains(Flags::SHADOW)) {
        // The unthemed BIFF shadow is an opaque two-point translation.
        let clip = CellRect {
          x_pt: shadow_bounds.origin.x.0,
          y_pt: shadow_bounds.origin.y.0,
          width_pt: shadow_bounds.size.width.0,
          height_pt: shadow_bounds.size.height.0,
        };
        if let Some(shadow) = contour(
          points.map(|(x, y)| (x + 2., y + 2.)).collect(),
          clip,
          common::Fill::Solid(common_rgb(BLACK, 1.)),
        ) {
          paint.items.push(PageItem::Path(shadow));
        }
      }
      foreground.push(PageItem::Path(path));
    }
    paint.items.extend(foreground);
  }
}

pub(super) fn draw(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  flags: Flags,
  frame: CellRect,
  host: ChartHost,
) {
  let (print, _, _) = host.output();
  let mut scene = Paint {
    items: Vec::new(),
    metrics: paint.metrics,
  };
  draw_area(&mut scene, import, data, flags, print.frame(frame), host);
  paint.items.extend(print.compose(scene.items, None));
}

fn draw_area(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  flags: Flags,
  frame: ChartFrame,
  host: ChartHost,
) {
  let (_, _, screen) = host.output();
  let chart = data.chart;
  let count = data.categories.len();
  if count == 0 || chart.series.is_empty() {
    return;
  }
  let samples: Vec<_> = (0..count)
    .map(|point| {
      let mut row = chart
        .series
        .iter()
        .map(|series| value(import, series, point as u16).unwrap_or(0.))
        .collect::<Vec<_>>();
      stack(&mut row, flags);
      row
    })
    .collect();
  let Some(scale) = super::stack_scale(
    &data.chart.axes[0],
    flags.contains(Flags::DISPLAY_AS_PERCENTAGE),
    samples.iter().flatten().copied(),
  ) else {
    return;
  };
  let axis = &chart.axes[0];
  let fmt = if flags.contains(Flags::DISPLAY_AS_PERCENTAGE) && axis.number_format.is_none() {
    Some("0%")
  } else {
    axis_number_format(import, axis, &chart.series[0])
  };
  let ticks = shared_chart::axis_tick_values(scale)
    .into_iter()
    .map(|t| (t, shared_chart::format_chart_axis_number(t, fmt)))
    .collect::<Vec<_>>();
  let ChartFrame {
    x_pt: x,
    y_pt: y,
    width_pt: w,
    height_pt: h,
  } = frame;
  let mut style = data.axis_style.clone();
  let vertical = paint.metrics.vertical_metrics_for_text("0", &style);
  let tick = excel_chart::manual_major_tick_length(vertical);
  let gap = excel_chart::manual_value_label_gap(vertical);
  let cell = word_chart_symbol_line_height(vertical);
  let tick_width = ticks
    .iter()
    .map(|(_, s)| word_chart_tick_label_width(s, &style, paint.metrics))
    .fold(0., f32::max);
  let shifted = chart.between_categories();
  // Alignment uses design advances including trailing spaces. Trim
  // the terminal white space only when emitting the PDF text.
  let halves: Vec<_> = data
    .categories
    .iter()
    .map(|s| word_chart_tick_label_width(s, &style, paint.metrics) * 0.5)
    .collect();
  let trailing = if shifted || !chart.horizontal.labels_visible() {
    0.
  } else {
    halves[count - 1]
  };
  let legend = classic::Legend::measure(paint, import, data, data.series_labels(import), false);
  let right_band = legend.as_ref().map_or(0., classic::Legend::reserve);
  let modern = chart.layout.is_some();
  let border = classic::stroke_style(
    import,
    chart.frame_outline.as_deref(),
    super::frame_outline(chart),
  );
  cartesian::rectangle(
    paint,
    [x, y, w, h],
    cartesian::fill(chart.frame_fill, Some(rgb(0xffffff))),
    border,
  );
  let title = classic::title(paint, import, data, frame);

  // The outer plot keeps fixed point insets even when the chart's
  // two-cell anchor stretches differently on each print axis.
  let left = x + 6.5 + tick_width + gap;
  let top = y + title + 11.0_f32.max(5. + cell * 0.5);
  let right = x + w - 11. - trailing - right_band;
  let bottom = y + h - 6.5 - cell - 2. * tick;
  if right <= left || bottom <= top {
    return;
  }
  let width = right - left;
  let step = width / (count - usize::from(!shifted)).max(1) as f32;
  let plot = Plot {
    left,
    top,
    bottom,
    step,
    width,
  };
  let area = AreaPlot {
    plot,
    scale,
    flags,
    shifted,
    count,
  };
  let ordinate = |v: f64| plot.y(v, scale).clamp(top, bottom);
  let zero = ordinate(0.);
  cartesian::rectangle(
    paint,
    [left, top, width, bottom - top],
    cartesian::fill(chart.plot_fill, Some(rgb(0xffffff))),
    None,
  );
  let grid = if modern {
    classic::grid_pen(import, axis)
  } else {
    axis.gridlines.and_then(|l| cartesian::outline(Some(l), 1.))
  };
  if let Some((color, weight)) = grid {
    for (v, _) in &ticks {
      let yp = ordinate(*v);
      if yp != zero {
        paint.line((left, yp), (right, yp), weight, color);
      }
    }
  }
  let fills = chart
    .series
    .iter()
    .enumerate()
    .map(|(i, s)| series_fill(import, s, i))
    .collect::<Vec<_>>();
  let theme = import
    .excel_2007_chart_defaults
    .then_some(chart.style_id.unwrap_or(2));
  area.draw_series(paint, &samples, &chart.series, &fills, theme, host);
  let design_style = style.clone();
  style.font_size_pt = printer(style.font_size_pt);
  let pen = |axis: &super::Axis| {
    if modern {
      classic::axis_pen(import, axis)
    } else {
      cartesian::outline(axis.line, 0.25)
    }
  };
  let v_pen = pen(axis);
  let h_pen = pen(&chart.horizontal);
  if let Some((color, weight)) = v_pen {
    paint.line((left, top), (left, bottom), weight, color);
  }
  if let Some((color, weight)) = h_pen {
    paint.line((left, zero), (right, zero), weight, color);
  }
  for (v, label) in ticks {
    let yp = ordinate(v);
    if let Some((color, weight)) = v_pen {
      paint.line((left - tick, yp), (left, yp), weight, color);
    }
    if !axis.labels_visible() {
      continue;
    }
    let label_width = word_chart_tick_label_width(&label, &design_style, paint.metrics);
    paint.text(
      left - gap - label_width,
      yp + vertical.baseline_offset_pt - 0.5 * cell - 0.05 * vertical.line_height_pt(),
      0.,
      &label,
      &style,
    );
  }
  if let Some((color, weight)) = h_pen {
    for j in 0..count + usize::from(shifted) {
      let px = if shifted {
        left + step * j as f32
      } else {
        area.category_x(j)
      };
      paint.line((px, zero), (px, zero + tick), weight, color);
    }
  }
  if chart.horizontal.labels_visible() {
    for (j, (text, half_width)) in data.categories.iter().zip(halves).enumerate() {
      paint.text(
        area.category_x(j) - half_width,
        zero + 2. * tick + vertical.baseline_offset_pt,
        0.,
        text.trim_end(),
        &style,
      );
    }
  }
  if let Some(legend) = legend {
    let fixed = classic::worksheet_legend_frame(import, data, frame, screen, tick_width, None);
    legend.draw(paint, frame, title, fixed, |paint, i, x, y, width| {
      let rect = CellRect {
        x_pt: x,
        y_pt: y - width * 0.5,
        width_pt: width,
        height_pt: width,
      };
      paint
        .items
        .push(super::super::cell_background_path(rect, fills[i].clone()));
    });
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn area_normalizes_each_category_before_accumulating() {
    let percent = Flags::STACKED | Flags::DISPLAY_AS_PERCENTAGE;
    for (mut values, flags, expected) in [
      ([1., 2., 1.], Flags::empty(), [1., 2., 1.]),
      ([1., 2., 1.], Flags::STACKED, [1., 3., 4.]),
      ([1., 2., 1.], percent, [0.25, 0.75, 1.]),
      ([0.; 3], percent, [0.; 3]),
    ] {
      stack(&mut values, flags);
      assert_eq!(values, expected);
    }
  }
}
