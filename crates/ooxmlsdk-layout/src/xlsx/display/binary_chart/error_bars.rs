//! A BIFF error series supplies one direction of its parent's error bars.
use super::{
  ChartData, ExcelImport, Paint, Plot, Series, cartesian, linked_range_cell, numeric_cell,
  scatter_x, value,
};
use crate::pptx::chart::ErrorBarData;
use crate::render::chart::{ChartErrorBarValues as Amount, ChartErrorBars};
use crate::xlsx::legacy::chart::ErrorBar;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart::ErrorBarDirectionValues as Direction;

fn model(import: &ExcelImport, bar: &ErrorBar, count: usize) -> Option<ChartErrorBars<'static>> {
  let options = bar.options;
  let (direction, positive) = match options.direction {
    1 => (Direction::X, true),
    2 => (Direction::X, false),
    3 => (Direction::Y, true),
    4 => (Direction::Y, false),
    _ => return None,
  };
  let number = f64::from_bits(options.value_bits);
  let values = match options.source_type {
    1 => Amount::Percentage(number),
    2 => Amount::Fixed(number),
    3 => Amount::StandardDeviation(number),
    4 => {
      // SerAuxErrBar.numValue is unused for custom errors. BRAI may
      // reference a live range or an inline array in the SIIndex cache.
      let custom = (0..count.min(usize::from(options.value_count)))
        .map(|i| {
          let i = i as u16;
          match bar.link.and_then(|link| linked_range_cell(import, link, i)) {
            Some(cell) => numeric_cell(cell),
            None => bar.values.get(&i).copied(),
          }
        })
        .collect();
      let (positive_values, negative_values) = if positive {
        (custom, Vec::new())
      } else {
        (Vec::new(), custom)
      };
      Amount::Custom {
        positive_formula: None,
        positive_values,
        negative_formula: None,
        negative_values,
      }
    }
    5 => Amount::StandardError,
    _ => return None,
  };
  Some(ChartErrorBars {
    direction,
    show_positive: positive,
    show_negative: !positive,
    no_end_cap: options.tee_top == 0,
    values,
    shape_properties: None,
  })
}

// The category axis is sized before the strokes are resolved. A hidden
// positive X error still participates in the extent.
pub(super) fn category_extent(import: &ExcelImport, series: &Series) -> usize {
  let xs = (0..series.count)
    .map(|i| scatter_x(import, series, i as u16))
    .collect::<Vec<_>>();
  let mut hi = xs.iter().flatten().copied().fold(0., f64::max);
  for bar in series
    .error_bars
    .iter()
    .filter(|b| b.options.direction == 1)
  {
    let Some(model) = model(import, bar, series.count) else {
      continue;
    };
    let errors = ErrorBarData::from_values(&model, &xs, true);
    for (i, x) in xs.iter().enumerate() {
      if let Some((x, delta)) = x.zip(errors.delta(i, true)) {
        hi = hi.max(errors.center(x) + delta);
      }
    }
  }
  containing_slot(hi)
}

// One-based centers put the right edge of slot n at n + 0.5.
// Keep the result within the BIFF category count domain.
fn containing_slot(hi: f64) -> usize {
  usize::from((hi - 0.5).ceil() as u16)
}

pub(super) fn draw(
  paint: &mut Paint<'_>,
  import: &ExcelImport,
  data: &ChartData<'_>,
  plot: Plot,
  series: &Series,
) {
  if series.error_bars.is_empty() {
    return;
  }
  let Some(scale) = data.scales[series.axis] else {
    return;
  };
  let scatter = data.scatter_axis(series);
  // Positive and negative bars are separate BIFF series. Both consume
  // the same observations, including any gaps in a linked range.
  let ys: Vec<_> = (0..series.count)
    .map(|i| value(import, series, i as u16))
    .collect();
  let xs = scatter.map(|_| {
    (0..series.count)
      .map(|i| scatter_x(import, series, i as u16))
      .collect::<Vec<_>>()
  });
  for bar in &series.error_bars {
    let Some(model) = model(import, bar, series.count) else {
      continue;
    };
    let pen = if data.chart.layout.is_some() {
      super::classic::stroke_style(import, bar.outline.as_deref(), Some((super::BLACK, 0.75)))
    } else {
      cartesian::outline(bar.line, 1.)
    };
    let Some((color, width)) = pen else {
      continue;
    };
    let horizontal = scatter.filter(|_| model.direction == Direction::X);
    let (values, range) = match (model.direction, horizontal, &xs) {
      (Direction::X, Some(axis), Some(xs)) => (xs, axis.scale),
      (Direction::X, _, _) => continue,
      (Direction::Y, _, _) => (&ys, scale),
    };
    let errors = ErrorBarData::from_values(&model, values, scatter.is_some());
    let positive = model.show_positive;
    let (lo, hi) = (range.minimum, range.maximum);
    for (i, &v) in values.iter().enumerate() {
      let Some((v, delta)) = v.zip(errors.delta(i, positive)) else {
        continue;
      };
      let center = errors.center(v);
      let end = if positive {
        center + delta
      } else {
        center - delta
      };
      let Some(y) = ys[i].filter(|y| (scale.minimum..=scale.maximum).contains(y)) else {
        continue;
      };
      let x = if let (Some(axis), Some(xs)) = (scatter, &xs) {
        let Some(x) = xs[i].filter(|x| (axis.scale.minimum..=axis.scale.maximum).contains(x))
        else {
          continue;
        };
        axis.x(plot, x)
      } else {
        plot.x(i)
      };
      let at = |v: f64, offset: f32| {
        let v = v.clamp(lo, hi);
        if let Some(axis) = horizontal {
          (axis.x(plot, v), plot.y(y, scale) + offset)
        } else {
          (x + offset, plot.y(v, scale))
        }
      };
      paint.line(at(center, 0.), at(end, 0.), width, color);
      if !model.no_end_cap && (lo..=hi).contains(&end) {
        paint.line(at(end, -2.25), at(end, 2.25), width, color);
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::containing_slot;

  #[test]
  fn horizontal_error_extent_includes_the_right_edge() {
    assert_eq!(containing_slot(10.5 + 1.), 11);
    assert_eq!(containing_slot(10.8 + 1.), 12);
    assert_eq!(containing_slot(f64::MAX), usize::from(u16::MAX));
  }
}
