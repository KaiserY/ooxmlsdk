use crate::render::chart::{
  ChartErrorBarValues, ChartErrorBars, ChartHostApplication, ChartSeriesKind, ClusteredColumnSeries,
};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart::ErrorBarDirectionValues;
use ooxmlsdk_formula::calc::statistics::{mean, variance_slice};

pub(crate) struct ErrorBarData<'a> {
  pub(super) model: &'a ChartErrorBars<'a>,
  data: &'a [Option<f64>],
  mean_center: Option<f64>,
  statistical_delta: Option<f64>,
}

impl<'a> ErrorBarData<'a> {
  pub(super) fn new(
    model: &'a ChartErrorBars<'a>,
    series: &'a ClusteredColumnSeries<'a>,
    host: ChartHostApplication,
  ) -> Self {
    let data = match model.direction {
      ErrorBarDirectionValues::X => &series.x_values,
      ErrorBarDirectionValues::Y => &series.values,
    };
    let excel_scatter =
      host == ChartHostApplication::Spreadsheet && series.kind == ChartSeriesKind::Scatter;
    Self::from_values(model, data, excel_scatter)
  }

  pub(crate) fn from_values(
    model: &'a ChartErrorBars<'a>,
    data: &'a [Option<f64>],
    excel_scatter: bool,
  ) -> Self {
    let mut result = Self {
      model,
      data,
      mean_center: None,
      statistical_delta: None,
    };
    if !matches!(
      model.values,
      ChartErrorBarValues::StandardDeviation(_) | ChartErrorBarValues::StandardError
    ) {
      return result;
    }
    let values: Vec<_> = data
      .iter()
      .flatten()
      .copied()
      .filter(|v| v.is_finite())
      .collect();
    let Some(variance) = variance_slice(&values, excel_scatter) else {
      return result;
    };
    result.statistical_delta = match model.values {
      ChartErrorBarValues::StandardDeviation(weight) => {
        // Excel scatters draw a shared band about the mean of the
        // selected coordinate. Standard error remains point-relative.
        if excel_scatter {
          result.mean_center = mean(&values);
        }
        Some(variance.sqrt() * weight)
      }
      ChartErrorBarValues::StandardError => Some((variance / values.len() as f64).sqrt()),
      _ => None,
    };
    result
  }

  pub(crate) fn center(&self, point: f64) -> f64 {
    self.mean_center.unwrap_or(point)
  }

  pub(crate) fn delta(&self, point_index: usize, positive: bool) -> Option<f64> {
    if !(if positive {
      self.model.show_positive
    } else {
      self.model.show_negative
    }) {
      return None;
    }
    let delta = match &self.model.values {
      ChartErrorBarValues::Custom {
        positive_values,
        negative_values,
        ..
      } => if positive {
        positive_values.get(point_index)
      } else {
        negative_values.get(point_index)
      }
      .copied()
      .flatten()?,
      ChartErrorBarValues::Fixed(value) => *value,
      ChartErrorBarValues::Percentage(percent) => {
        self.data.get(point_index).copied().flatten()?.abs() * percent / 100.0
      }
      ChartErrorBarValues::StandardDeviation(_) | ChartErrorBarValues::StandardError => {
        self.statistical_delta?
      }
    };
    delta.is_finite().then(|| delta.abs())
  }
}
