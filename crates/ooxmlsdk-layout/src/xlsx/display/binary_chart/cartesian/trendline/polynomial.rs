//! Polynomial trendlines in Excel's classic chart renderer.
//!
//! Text can expose all 15 significant digits of each coefficient.
//! Excel solves for powers of a translated abscissa, then expands
//! the polynomial in the original coordinates for the equation only.

const MAX_ORDER: usize = 6;
const N: usize = MAX_ORDER + 1;
type Row = [f64; N];

pub(super) struct Polynomial {
  origin: f64,
  terms: Row,
  order: usize,
  pub(super) r_squared: Option<f64>,
}

impl Polynomial {
  pub(super) fn fit(points: &[(f64, f64)], order: usize, intercept: Option<f64>) -> Option<Self> {
    if !(1..=MAX_ORDER).contains(&order) || points.len() < order + usize::from(intercept.is_none())
    {
      return None;
    }
    let origin = if intercept.is_some() {
      0.
    } else {
      points.iter().map(|p| p.0).reduce(f64::min)?
    };
    let first = usize::from(intercept.is_some());
    let mut sums = [0.; 2 * N - 1];
    let mut moments = [0.; N];
    let mut squares = 0.;
    for &(x, y) in points {
      let x = x - origin;
      let y = y - intercept.unwrap_or_default();
      squares += y * y;
      let mut power = 1.;
      for (i, sum) in sums.iter_mut().take(2 * order + 1).enumerate() {
        *sum += power;
        if i <= order {
          moments[i] += power * y;
        }
        power *= x;
      }
    }
    let size = order + 1 - first;
    let inverse = invert(&sums[2 * first..], size)?;
    let mut terms = [0.; N];
    terms[0] = intercept.unwrap_or_default();
    let mut residual = squares;
    for (i, row) in inverse.iter().take(size).enumerate() {
      let value = row
        .iter()
        .zip(&moments[first..=order])
        .map(|(a, b)| a * b)
        .sum::<f64>();
      if !value.is_finite() {
        return None;
      }
      terms[i + first] = value;
      residual -= value * moments[i + first];
    }
    let total = squares - moments[0] * moments[0] / sums[0];
    let r_squared = (total > 0.)
      .then(|| 1. - residual / total)
      .filter(|r| r.is_finite());
    Some(Self {
      origin,
      terms,
      order,
      r_squared,
    })
  }

  pub(super) fn value(&self, x: f64) -> f64 {
    self.terms[..=self.order]
      .iter()
      .rev()
      .fold(0., |v, c| v * (x - self.origin) + c)
  }

  pub(super) fn coefficients(&self) -> Vec<f64> {
    let mut out = self.terms[..=self.order].to_vec();
    for (i, term) in out.iter_mut().enumerate() {
      let mut choose = 1.;
      let mut power = 1.;
      for j in i + 1..=self.order {
        choose *= j as f64 / (j - i) as f64;
        power *= -self.origin;
        *term += self.terms[j] * choose * power;
      }
    }
    out
  }
}

// Invert the moment matrix using scaled partial pivoting. The chart
// computes A⁻¹ first, then A⁻¹ b. Solving directly for b changes the
// printed trailing digits and the residual used in the R² label.
fn invert(sums: &[f64], size: usize) -> Option<[Row; N]> {
  let mut matrix = [[0.; N]; N];
  let mut inverse = [[0.; N]; N];
  let mut scale = [0.; N];
  for (i, row) in matrix.iter_mut().take(size).enumerate() {
    row[..size].copy_from_slice(&sums[i..i + size]);
    inverse[i][i] = 1.;
    let norm = row.iter().map(|v| v.abs()).fold(0., f64::max);
    if norm == 0. || !norm.is_finite() {
      return None;
    }
    scale[i] = norm.recip();
  }
  for i in 0..size {
    let score = |j: usize| matrix[j][i].abs() * scale[j];
    let pivot = (i..size).max_by(|&a, &b| score(a).total_cmp(&score(b)))?;
    if matrix[pivot][i] == 0. {
      return None;
    }
    matrix.swap(i, pivot);
    scale.swap(i, pivot);
    inverse.swap(i, pivot);
    let multiplier = matrix[i][i].recip();
    for j in i + 1..size {
      let ratio = matrix[j][i] * multiplier;
      subtract(&mut matrix, j, i, ratio);
      subtract(&mut inverse, j, i, ratio);
    }
  }
  for i in (0..size).rev() {
    for (j, &coefficient) in matrix[i][..size].iter().enumerate().skip(i + 1) {
      subtract(&mut inverse, i, j, coefficient);
    }
    for v in &mut inverse[i][..size] {
      *v /= matrix[i][i];
    }
  }
  Some(inverse)
}

fn subtract(rows: &mut [Row; N], dest: usize, src: usize, scale: f64) {
  let source = rows[src];
  for (d, s) in rows[dest].iter_mut().zip(source) {
    *d -= s * scale;
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn translated_abscissas_preserve_printed_precision() {
    let ys = [2577., 2870., 3197., 3049., 3422., 4007.];
    let pts = ys
      .iter()
      .enumerate()
      .map(|(i, y)| (2000. + i as f64 * 2., *y))
      .collect::<Vec<_>>();
    let fit = Polynomial::fit(&pts, 3, None).unwrap();
    assert_eq!(
      fit
        .coefficients()
        .into_iter()
        .map(|a| format!("{a:.14e}"))
        .collect::<Vec<_>>(),
      [
        "-3.61479457785929e10",
        "5.41013557824040e7",
        "-2.69905426587284e4",
        "4.48842592592564e0"
      ]
    );
    assert_eq!(
      format!("{:.14e}", fit.r_squared.unwrap()),
      "9.73131515447882e-1"
    );
    assert!((fit.value(2000.) - 2558.70634920646).abs() < 1.0e-9);
  }
  #[test]
  fn constrained_fit_keeps_intercept_and_rejects_singular_inputs() {
    let p = Polynomial::fit(&[(2., 11.), (3., 18.), (4., 27.)], 2, Some(3.)).unwrap();
    assert!((p.value(5.) - 38.).abs() < 1.0e-9);
    assert!(Polynomial::fit(&[(1., 3.); 4], 2, None).is_none());
  }
}
