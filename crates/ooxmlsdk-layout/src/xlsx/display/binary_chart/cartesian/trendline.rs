//! BIFF scatter trendline strokes and automatic equation labels.
mod polynomial;

use super::super::super::{common_point, common_rect};
use super::super::{PageItem, TextStyle, common, common_rgb, printer, scatter_x, text_style};
use super::{ChartData, ExcelImport, Paint, Plot, Series, TracePoint, outline, value};
use crate::pptx::chart::trendline_label::format_number;
use crate::xlsx::legacy::chart::Trendline;
use polynomial::Polynomial;

pub(super) fn draw(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  plot: Plot,
  series: &Series,
  zoom: f32,
) {
  let (Some(axis), Some(vertical)) = (data.scatter_axis(series), data.scales[series.axis]) else {
    return;
  };
  let points = (0..series.count)
    .filter_map(|i| {
      let p = u16::try_from(i).ok()?;
      Some((scatter_x(import, series, p)?, value(import, series, p)?))
    })
    .filter(|(x, y)| x.is_finite() && y.is_finite())
    .collect::<Vec<_>>();
  let Some(min) = points.iter().map(|v| v.0).reduce(f64::min) else {
    return;
  };
  let max = points.iter().map(|v| v.0).fold(min, f64::max);
  for line in &series.trendlines {
    let options = line.options;
    if options.regression_type != 0 {
      continue;
    }
    let intercept = f64::from_bits(options.intercept_bits);
    let Some(model) = Polynomial::fit(
      &points,
      usize::from(options.order_or_period),
      intercept.is_finite().then_some(intercept),
    ) else {
      continue;
    };
    let forecast = |bits| f64::from_bits(bits).max(0.);
    let start = (min - forecast(options.backcast_bits)).max(axis.scale.minimum);
    let end = (max + forecast(options.forecast_bits)).min(axis.scale.maximum);
    if start >= end {
      continue;
    }
    // Excel samples a full plot's worth of 96 dpi pixels across the
    // series domain, even when its endpoints are inside the axis range.
    let count = (plot.width / (0.75 * zoom)).floor().clamp(1., 16384.) as usize;
    let project = |x| TracePoint::scatter(plot, x, model.value(x), axis.scale, vertical);
    let mut last = None::<TracePoint>;
    if let Some((color, width)) = outline(line.line, 1.) {
      let mut path = Vec::new();
      let mut append = |p: &mut Vec<_>| {
        if p.len() > 1 {
          paint.items.push(PageItem::Path(common::PathItem {
            bounds: common_rect(plot.left, plot.top, plot.width, plot.bottom - plot.top),
            points: std::mem::take(p),
            commands: Vec::new(),
            closed: false,
            fill: common::Fill::None,
            stroke: Some(common::Stroke {
              width: common::Pt(width * zoom),
              color: common_rgb(color, 1.),
              ..Default::default()
            }),
          }));
        }
      };
      for i in 0..=count {
        let x = start + (end - start) * i as f64 / count as f64;
        let current = project(x);
        if let Some((a, b)) = last.zip(current).and_then(|(a, b)| a.segment(b, plot)) {
          if path.is_empty() {
            path.push(common_point(a.0, a.1));
          }
          path.push(if i == count {
            common_point(b.0, b.1)
          } else {
            common_point(printer(b.0), printer(b.1))
          });
          if !current.is_some_and(|p| p.inside) {
            append(&mut path);
          }
        } else {
          append(&mut path);
        }
        last = current;
      }
      append(&mut path);
    }
    if (options.show_equation != 0 || options.show_r_squared != 0)
      && let Some(endpoint) = project(end)
    {
      let id = line
        .caption
        .as_ref()
        .and_then(|c| c.font)
        .or(data.chart.default_font);
      let mut style = text_style(import, id);
      if let Some(basis) = data.chart.font_basis(id) {
        style.font_size_pt = f32::from(basis.height_basis) / 20.;
        if let Some((w, h)) = data.chart.extent
          && basis.scale != 0
        {
          style.font_size_pt = super::scaled_size(
            basis,
            data.chart.plot_growth,
            [w / super::PIXEL, h / super::PIXEL],
          );
        }
      }
      style.font_size_pt *= zoom;
      caption(
        paint,
        import,
        line,
        &model,
        style,
        (endpoint.anchor.0, endpoint.anchor.1.max(plot.top)),
        zoom,
      );
    }
  }
}

fn caption(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  line: &Trendline,
  model: &Polynomial,
  mut style: TextStyle,
  end: (f32, f32),
  zoom: f32,
) {
  let fmt = line
    .caption
    .as_ref()
    .and_then(|c| c.number_format)
    .and_then(|id| import.styles.number_format_code(id.into()))
    .filter(|f| !super::shared_chart::is_general_chart_number_format(f));
  let size = style.font_size_pt;
  let mut small = style.clone();
  small.font_size_pt = printer(size * 2. / 3.);
  style.font_size_pt = printer(size);
  let mut lines = Vec::new();
  if line.options.show_equation != 0 {
    let mut line = Vec::new();
    let mut part = String::from("y = ");
    let mut first = true;
    for (degree, c) in model.coefficients().into_iter().enumerate().rev() {
      if c == 0. {
        continue;
      }
      if first {
        if c < 0. {
          part.push('-');
        }
        first = false;
      } else {
        part.push_str(if c < 0. { " - " } else { " + " });
      }
      if degree == 0 || c.abs() != 1. {
        part.push_str(&format_number(c.abs(), fmt));
      }
      if degree != 0 {
        part.push('x');
      }
      if degree > 1 {
        line.push((std::mem::take(&mut part), false));
        line.push((degree.to_string(), true));
      }
    }
    if first {
      part.push('0');
    }
    if !part.is_empty() {
      line.push((part, false));
    }
    lines.push(line);
  }
  if line.options.show_r_squared != 0
    && let Some(r) = model.r_squared
  {
    lines.push(vec![(format!("R² = {}", format_number(r, fmt)), false)]);
  }
  let mut width = 0.0_f32;
  let widths = lines
    .iter()
    .map(|line| {
      let w = line
        .iter()
        .map(|(t, s)| {
          paint
            .metrics
            .measure_text(t, if *s { &small } else { &style })
        })
        .sum::<f32>();
      width = width.max(w);
      w
    })
    .collect::<Vec<_>>();
  // Place the box before quantizing the text to the printer. Each
  // side has 3 pt of padding, plus a 6 pt gap from the curve endpoint.
  let center = end.0 - 9. * zoom - width * size / style.font_size_pt / 2.;
  let pitch = 1.15 * size;
  let mut y = end.1 + 0.37 * size - 0.5 * pitch * (lines.len() as f32 - 1.);
  for (line, w) in lines.iter().zip(widths) {
    let mut x = center - w * size / style.font_size_pt / 2.;
    for (t, s) in line {
      let (font, shift) = if *s {
        (&small, 0.3 * size)
      } else {
        (&style, 0.)
      };
      paint.text(x, y - shift, 0., t, font);
      x += paint.metrics.measure_text(t, font) * size / style.font_size_pt;
    }
    y += pitch;
  }
}
