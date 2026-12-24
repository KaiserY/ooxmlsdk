//! The two plots in Word and Excel share a fitted radius and a single set of point frames.
//! The extra point represents the secondary total in the primary pie.
use super::{ChartFrame, PieChartModel, PlotRect, RadialChartKind, WordPieLabelSector};

#[derive(Clone, Copy)]
pub(super) enum Point {
  Sector(WordPieLabelSector),
  Bar(PlotRect),
}

type Position = (f32, f32);

pub(super) struct Geometry {
  pub(super) points: Vec<Option<Point>>,
  pub(super) connectors: Vec<(Position, Position)>,
  pub(super) bar_bounds: Option<PlotRect>,
}

impl Geometry {
  pub(super) fn new(
    frame: ChartFrame,
    plot: PlotRect,
    chart: &PieChartModel<'_>,
    aggregate: f64,
    total: f64,
  ) -> Self {
    let is_bar = chart.kind == RadialChartKind::BarOfPie;
    let secondary_size = (chart.secondary_size_percent / 100.0).clamp(0.05, 2.0) as f32;
    let secondary_diameter = if is_bar { 1.0 } else { 2.0 };
    let gap = (chart.secondary_gap_percent / 200.0).clamp(0.0, 2.5) as f32 * secondary_diameter;
    let group_width = 2.0 + gap + secondary_diameter * secondary_size;
    let radius = (plot.width / group_width).min(plot.height / (2.0 * secondary_size.max(1.0)));
    let left = plot.left + (plot.width - group_width * radius) * 0.5;
    let cy = plot.top + plot.height * 0.5;
    let primary_center = (left + radius, cy);
    let secondary_left = left + (2.0 + gap) * radius;
    let secondary_radius = radius * secondary_size;
    let secondary_center = (
      secondary_left + secondary_radius * secondary_diameter * 0.5,
      cy,
    );
    let fit = 1.0 + (chart.series_explosion_percent / 100.0) as f32;
    let aggregate_sweep = std::f64::consts::TAU * aggregate / total;
    let first = std::f64::consts::FRAC_PI_2 + aggregate_sweep * 0.5;
    let mut primary_angle = first;
    let mut secondary_angle = first;
    let mut y = cy - secondary_radius;
    let mut points = Vec::with_capacity(chart.painted_point_count());
    let values = chart
      .values
      .iter()
      .copied()
      .chain(std::iter::once(Some(aggregate)));
    for (i, value) in values.enumerate() {
      let Some(value) = value.filter(|v| v.is_finite()).map(f64::abs) else {
        points.push(None);
        continue;
      };
      let secondary = chart.secondary_indices.binary_search(&i).is_ok();
      let share = if secondary {
        if aggregate > 0.0 {
          value / aggregate
        } else {
          0.0
        }
      } else {
        value / total
      };
      let point = if secondary && is_bar {
        let height = 2.0 * secondary_radius * share as f32;
        let rect = PlotRect {
          left: secondary_left,
          top: y,
          width: secondary_radius,
          height,
        };
        y += height;
        Point::Bar(rect)
      } else {
        let (center, r, angle) = if secondary {
          (
            secondary_center,
            secondary_radius / fit,
            &mut secondary_angle,
          )
        } else {
          (primary_center, radius / fit, &mut primary_angle)
        };
        let sweep = std::f64::consts::TAU * share;
        let mid = (*angle + sweep * 0.5) as f32;
        let explosion = chart
          .point_explosion_percent
          .get(i)
          .copied()
          .flatten()
          .unwrap_or(chart.series_explosion_percent);
        let (dx, cos) = mid.sin_cos();
        let dy = -cos;
        // Series explosion sizes both pies. A point override translates
        // its own wedge until the radial midpoint of its arc reaches the
        // chart edge. Word retains authored percentages above 100 in both.
        let horizontal = distance_to_edge(center.0, dx, frame.x_pt, frame.width_pt);
        let vertical = distance_to_edge(center.1, dy, frame.y_pt, frame.height_pt);
        let offset = (r * (explosion / 100.0) as f32).min((horizontal.min(vertical) - r).max(0.0));
        *angle += sweep;
        Point::Sector(WordPieLabelSector {
          center: (center.0 + offset * dx, center.1 + offset * dy),
          radius: r,
          clockwise_from_top: mid,
          sweep,
        })
      };
      points.push(Some(point));
    }
    let mut connectors = Vec::new();
    if chart.split_series_lines.is_some()
      && let Some(Some(Point::Sector(sector))) = points.last()
    {
      for sign in [-1.0_f32, 1.0] {
        let angle = std::f32::consts::FRAC_PI_2 + sign * aggregate_sweep as f32 * 0.5;
        let start = (
          sector.center.0 + sector.radius * angle.sin(),
          cy - sector.radius * angle.cos(),
        );
        let end = if is_bar {
          Some((secondary_left, cy + sign * secondary_radius))
        } else {
          // Find the supporting ray that touches the exploded secondary pie.
          let mut limit: Option<(f32, Position)> = None;
          for &i in &chart.secondary_indices {
            if let Some(Point::Sector(s)) = points[i]
              && s.sweep > 0.0
            {
              let a = s.clockwise_from_top - 0.5 * s.sweep as f32;
              let b = a + s.sweep as f32;
              let dx = start.0 - s.center.0;
              let dy = start.1 - s.center.1;
              let distance = dx.hypot(dy);
              let tangent = dx.atan2(-dy) - sign * (s.radius / distance).clamp(0.0, 1.0).acos();
              for angle in [a, b].into_iter().chain(
                ((tangent - a).rem_euclid(std::f32::consts::TAU) <= s.sweep as f32)
                  .then_some(tangent),
              ) {
                let pt = (
                  s.center.0 + s.radius * angle.sin(),
                  s.center.1 - s.radius * angle.cos(),
                );
                let slope = sign * (pt.1 - start.1).atan2(pt.0 - start.0);
                if limit.is_none_or(|(best, _)| slope > best) {
                  limit = Some((slope, pt));
                }
              }
            }
          }
          limit.map(|(_, pt)| pt)
        };
        if let Some(end) = end {
          connectors.push((start, end));
        }
      }
    }
    let bar_bounds = is_bar.then_some(PlotRect {
      left: secondary_left,
      top: cy - secondary_radius,
      width: secondary_radius,
      height: 2.0 * secondary_radius,
    });
    Self {
      points,
      connectors,
      bar_bounds,
    }
  }
}

fn distance_to_edge(center: f32, direction: f32, near: f32, extent: f32) -> f32 {
  if direction > 0.0 {
    (near + extent - center) / direction
  } else if direction < 0.0 {
    (near - center) / direction
  } else {
    f32::INFINITY
  }
}
