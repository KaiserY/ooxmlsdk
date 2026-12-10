use super::EtsDataPoint;
use crate::calc::numeric::{KahanSum, kahan_sum};
use crate::calc::special::norm_s_inv;

// The nonseasonal Excel fit tries these level and trend coefficients in order.
// The first candidate with the minimum error wins, including exact-fit ties.
const COEFFICIENTS: [(f64, f64); 25] = [
  (0.9, 0.001),
  (0.75, 0.001),
  (0.5, 0.001),
  (0.25, 0.001),
  (0.126, 0.001),
  (0.1, 0.001),
  (0.002, 0.001),
  (0.833333, 0.0833333),
  (0.166667, 0.0833333),
  (0.998, 0.099),
  (0.1, 0.099),
  (0.126, 0.125),
  (0.666667, 0.166667),
  (0.333333, 0.166667),
  (0.998, 0.249),
  (0.25, 0.249),
  (0.5, 0.25),
  (0.998, 0.499),
  (0.5, 0.499),
  (0.666667, 0.5),
  (0.998, 0.749),
  (0.75, 0.749),
  (0.833333, 0.75),
  (0.998, 0.899),
  (0.9, 0.899),
];

#[derive(Clone, Copy, Debug)]
struct State {
  level: f64,
  slope: f64,
}

impl State {
  fn advance(&mut self, observed: f64, (alpha, beta): (f64, f64)) -> (f64, f64) {
    let prediction = self.level + self.slope;
    let error = observed - prediction;
    self.level = prediction + alpha * error;
    self.slope += beta * error;
    (prediction, error)
  }

  fn predict(self, steps: f64) -> f64 {
    self.level + steps * self.slope
  }
}

#[derive(Clone, Debug)]
pub(super) struct ExcelTrendFit {
  state: State,
  coefficients: (f64, f64),
  innovation_variance: f64,
  accuracy: [f64; 4],
}

impl ExcelTrendFit {
  pub(super) fn fit(data: &[EtsDataPoint]) -> Self {
    let count = data.len();
    let n = count as f64;
    let center = (n - 1.0) / 2.0;
    let first = data[0].y;
    let slope = kahan_sum(
      data
        .iter()
        .enumerate()
        .map(|(index, point)| (index as f64 - center) * (point.y - first)),
    ) / (n * (n * n - 1.0) / 12.0);
    let initial = State {
      level: first - slope,
      slope,
    };

    // For longer series, score forecasts of the held-out tail without
    // feeding those observations back into the state during model selection.
    let holdout = if count <= 10 {
      0
    } else {
      (count - count * 4 / 5).max(10).min(count * 2 / 5)
    };
    let train_count = count - holdout;
    let (training, validation) = data.split_at(train_count);
    let mut coefficients = COEFFICIENTS[0];
    let mut best_error = f64::INFINITY;
    for candidate in COEFFICIENTS {
      let mut state = initial;
      let mut squared_error = KahanSum::default();
      for point in training {
        let (_, error) = state.advance(point.y, candidate);
        squared_error.add(error * error);
      }
      for (index, point) in validation.iter().enumerate() {
        let error = point.y - state.predict((index + 1) as f64);
        squared_error.add(error * error);
      }
      let error = squared_error.finish();
      if error < best_error {
        coefficients = candidate;
        best_error = error;
        if error == 0.0 {
          break;
        }
      }
    }

    // Refit the selected coefficients with every observation. Prediction
    // variance uses all innovations, while STAT reports errors on the tail
    // when a validation window exists.
    let mut state = initial;
    let mut squared_error = KahanSum::default();
    let mut stat_squared_error = KahanSum::default();
    let mut stat_abs_error = KahanSum::default();
    let mut stat_percentage_error = KahanSum::default();
    let first_stat = if holdout == 0 { 0 } else { train_count };
    for (index, point) in data.iter().enumerate() {
      let (prediction, error) = state.advance(point.y, coefficients);
      squared_error.add(error * error);
      if index >= first_stat {
        stat_squared_error.add(error * error);
        stat_abs_error.add(error.abs());
        let magnitude = prediction.abs() + point.y.abs();
        if magnitude != 0.0 {
          stat_percentage_error.add(2.0 * error.abs() / magnitude);
        }
      }
    }
    let stat_count = (count - first_stat) as f64;
    let mae = stat_abs_error.finish() / stat_count;
    let naive_error = kahan_sum(
      training
        .windows(2)
        .map(|points| (points[1].y - points[0].y).abs()),
    ) / (train_count - 1) as f64;
    let mase = if naive_error == 0.0 {
      0.0
    } else {
      mae / naive_error
    };
    Self {
      state,
      coefficients,
      innovation_variance: squared_error.finish() / n,
      accuracy: [
        mase,
        stat_percentage_error.finish() / stat_count,
        mae,
        (stat_squared_error.finish() / stat_count).sqrt(),
      ],
    }
  }

  pub(super) fn forecast(&self, steps: f64) -> f64 {
    self.state.predict(steps)
  }

  pub(super) fn statistic(&self, index: i32) -> Option<f64> {
    match index {
      1 => Some(self.coefficients.0),
      2 => Some(self.coefficients.1),
      3 => Some(f64::EPSILON),
      4..=7 => Some(self.accuracy[(index - 4) as usize]),
      _ => None,
    }
  }

  fn forecast_variance(&self, steps: f64) -> f64 {
    if steps == 0.0 {
      return 0.0;
    }
    // Each earlier innovation contributes (alpha + k*beta) to the forecast.
    // Sum the squares in closed form to keep the cost independent of horizon.
    let count = steps - 1.0;
    let (alpha, beta) = self.coefficients;
    let sum_k = count * (count + 1.0) / 2.0;
    let sum_k_squared = sum_k * (2.0 * count + 1.0) / 3.0;
    self.innovation_variance
      * (1.0 + count * alpha * alpha + 2.0 * alpha * beta * sum_k + beta * beta * sum_k_squared)
  }

  pub(super) fn confidence_interval(&self, steps: f64, level: f64) -> f64 {
    let lower = self.forecast_variance(steps.floor());
    let upper = self.forecast_variance(steps.ceil());
    let variance = lower + steps.fract() * (upper - lower);
    norm_s_inv((1.0 + level) / 2.0) * variance.sqrt()
  }
}
