//! Bounds of Word's wrap polygon on the 48 dpi diagram recording.

use kurbo::Rect;

type Pixel = (i32, i32);

struct Mask<'a> {
  alpha: &'a image::GrayImage,
  origin: Pixel,
}

impl Mask<'_> {
  fn hits(&self, a: Pixel, b: Pixel, shift: Pixel) -> bool {
    // The scan includes the starting pixel and excludes the terminal pixel.
    let (mut x, mut y) = a;
    let (dx, dy) = ((b.0 - x).abs(), (b.1 - y).abs());
    let (sx, sy) = ((b.0 - x).signum(), (b.1 - y).signum());
    let steps = dx.max(dy);
    let mut error = steps / 2;
    for _ in 0..steps {
      if self
        .alpha
        .get_pixel_checked((x + shift.0) as u32, (y + shift.1) as u32)
        .is_some_and(|v| v.0[0] >= 2)
      {
        return true;
      }
      if dy >= dx {
        y += sy;
        error -= dx;
        if error < 0 {
          x += sx;
          error += dy;
        }
      } else {
        x += sx;
        error -= dy;
        if error < 0 {
          y += sy;
          error += dx;
        }
      }
    }
    false
  }

  fn simplify(&self, points: &mut Vec<Pixel>) {
    loop {
      let mut i = 0;
      while i + 2 < points.len() {
        let [a, b, c] = [points[i], points[i + 1], points[i + 2]];
        let dx = i64::from(a.0 - b.0);
        let dy = i64::from(a.1 - b.1);
        if dx * dx + dy * dy <= 9 && !self.hits(a, c, (0, 0)) {
          points.remove(i + 1);
        } else {
          i += 1;
        }
      }
      let before = points.len();
      i = 0;
      while i + 2 < points.len() {
        let [a, b, c] = [points[i], points[i + 1], points[i + 2]];
        let distance =
          |a: Pixel, b: Pixel| (i64::from((a.0 - b.0).abs()), i64::from((a.1 - b.1).abs()));
        let (ax, ay) = distance(a, b);
        let (bx, by) = distance(b, c);
        let (cx, cy) = distance(a, c);
        let short = ax.max(ay).min(ay.max(by)).min(ax.max(bx)) < 4;
        let straight = (ax * cy - ay * cx).abs() < cx * cy / 20;
        if (ax == 0 && bx == 0)
          || (ay == 0 && by == 0)
          || ((short || straight) && !self.hits(a, c, (0, 0)))
        {
          points.remove(i + 1);
        }
        i += 1;
      }
      if points.len() == before {
        break;
      }
    }
  }

  fn chain(&self, edges: &[Option<Pixel>], top: usize, bottom: usize, left: bool) -> Vec<Pixel> {
    let width = self.alpha.width() as i32;
    let edge = |row: Option<Pixel>| row.map(|(l, r)| if left { l } else { r });
    let outer = |x: Option<i32>, padding: i32| {
      x.map_or(width / 2, |x| {
        (x + if left { -padding } else { padding }).clamp(0, width - 1)
      })
    };
    let mut points = Vec::new();
    let shift = (-self.origin.0, -self.origin.1);
    for y in (top..=bottom).step_by(16) {
      let end = (y + 16).min(bottom);
      let a = (outer(edge(edges[y]), 2), y as i32);
      let d = (outer(edge(edges[end]), 2), end as i32);
      let band = edges[y..=end].iter().copied().filter_map(edge);
      let x = if left {
        outer(band.min(), 2)
      } else {
        outer(band.max(), 4)
      };
      let mut by = a.1;
      let mut cy = d.1;
      for yy in a.1..=d.1 {
        if self.hits(a, (x, yy), shift) {
          break;
        }
        by = yy;
      }
      for yy in (by..=d.1).rev() {
        if self.hits((x, yy), d, shift) {
          break;
        }
        cy = yy;
      }
      let mut b = (x, by);
      let mut c = (x, cy);
      let span = (a.0 - x)
        .abs()
        .max((by - a.1).abs())
        .max((d.0 - x).abs())
        .max((d.1 - cy).abs());
      for step in 0..span {
        let interpolate = |start: i32, end: i32| {
          let product = i64::from(end - start) * i64::from(step);
          start
            + (product.signum() * ((product.abs() + i64::from(span) / 2) / i64::from(span))) as i32
        };
        let u = (interpolate(x, a.0), interpolate(by, a.1));
        let v = (interpolate(x, d.0), interpolate(cy, d.1));
        if self.hits(u, v, shift) {
          break;
        }
        b = u;
        c = v;
      }
      points.push(if y == top { (a.0, (a.1 - 2).max(0)) } else { a });
      if b != a {
        points.push(b);
      }
      if c != a && c != b && c != d {
        points.push(c);
      }
    }
    points.push((
      outer(edge(edges[bottom]), 2),
      (bottom as i32 + 2).min(self.alpha.height() as i32 - 1),
    ));
    self.simplify(&mut points);
    points
  }
}

pub(super) fn bounds(alpha: &image::GrayImage, origin: Pixel) -> Option<Rect> {
  if alpha.width() == 0 {
    return None;
  }
  let edges: Vec<_> = alpha
    .as_raw()
    .chunks_exact(alpha.width() as usize)
    .map(|row| {
      Some((
        row.iter().position(|&a| a >= 2)? as i32,
        row.iter().rposition(|&a| a >= 2)? as i32,
      ))
    })
    .collect();
  let top = edges.iter().position(Option::is_some)?;
  let bottom = edges.iter().rposition(Option::is_some)?;
  let mask = Mask { alpha, origin };
  let mut points = mask.chain(&edges, top, bottom, true);
  points.extend(mask.chain(&edges, top, bottom, false));
  points
    .into_iter()
    .map(|(x, y)| {
      let p = kurbo::Point::new(f64::from(x + origin.0), f64::from(y + origin.1));
      Rect::from_points(p, p)
    })
    .reduce(|left, right| left.union(right))
}
