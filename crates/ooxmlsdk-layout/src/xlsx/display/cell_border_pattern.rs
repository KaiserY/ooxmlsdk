use crate::common;
use crate::model::{BorderDashPattern, BorderStyle, PageItem, RectItem, common_point, common_rect};
use crate::units;

use super::{
  CellBorderRenderContext, CellRect, clip_cell_polygon, clip_cell_rect, common_rgb,
  rect_intersects_clip,
};

const DOT: f32 = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;

pub(super) fn uses_device_endpoints(border: BorderStyle) -> bool {
  border.width_pt == 0.5
    || matches!(
      border.dash_pattern,
      BorderDashPattern::Dotted
        | BorderDashPattern::DashDot
        | BorderDashPattern::DashDotDot
        | BorderDashPattern::SlantDashDot
    )
}

pub(super) fn paint_band(
  items: &mut Vec<PageItem>,
  border: BorderStyle,
  vertical: bool,
  band: CellRect,
  context: CellBorderRenderContext,
  gaps: impl Iterator<Item = CellRect>,
) {
  let rect = if let Some(clip) = context.clip {
    let Some(rect) = clip_cell_rect(band, clip) else {
      return;
    };
    rect
  } else {
    band
  };
  let mut gaps = gaps
    .filter(|&gap| {
      rect_intersects_clip(
        band.x_pt,
        band.y_pt,
        band.x_pt + band.width_pt,
        band.y_pt + band.height_pt,
        gap,
      )
    })
    .peekable();
  if gaps.peek().is_none() {
    paint_band_piece(items, border, vertical, band, rect, context);
    return;
  }
  // Clip the band before expanding the brush. This keeps compound gaps
  // transparent even for bitmap and slanted strokes, and keeps their phase
  // tied to the page when a neighboring double border splits the band.
  let mut remaining = vec![rect];
  let mut pieces = Vec::new();
  for gap in gaps {
    for rect in remaining.drain(..) {
      subtract_gap(rect, gap, &mut pieces);
    }
    std::mem::swap(&mut remaining, &mut pieces);
  }
  for piece in remaining {
    paint_band_piece(items, border, vertical, band, piece, context);
  }
}

fn subtract_gap(rect: CellRect, gap: CellRect, pieces: &mut Vec<CellRect>) {
  let left = rect.x_pt.max(gap.x_pt);
  let top = rect.y_pt.max(gap.y_pt);
  let right = (rect.x_pt + rect.width_pt).min(gap.x_pt + gap.width_pt);
  let bottom = (rect.y_pt + rect.height_pt).min(gap.y_pt + gap.height_pt);
  if right <= left + 1.0e-4 || bottom <= top + 1.0e-4 {
    pieces.push(rect);
    return;
  }
  for (x_pt, y_pt, width_pt, height_pt) in [
    (rect.x_pt, rect.y_pt, rect.width_pt, top - rect.y_pt),
    (
      rect.x_pt,
      bottom,
      rect.width_pt,
      rect.y_pt + rect.height_pt - bottom,
    ),
    (rect.x_pt, top, left - rect.x_pt, bottom - top),
    (right, top, rect.x_pt + rect.width_pt - right, bottom - top),
  ] {
    if width_pt > 1.0e-4 && height_pt > 1.0e-4 {
      pieces.push(CellRect {
        x_pt,
        y_pt,
        width_pt,
        height_pt,
      });
    }
  }
}

fn paint_band_piece(
  items: &mut Vec<PageItem>,
  border: BorderStyle,
  vertical: bool,
  band: CellRect,
  rect: CellRect,
  context: CellBorderRenderContext,
) {
  if border.dash_pattern == BorderDashPattern::Dotted && context.scale == 1.0 {
    paint_dotted_brush(items, border, vertical, rect, context);
    return;
  }
  let scale_dots = |dots: i64| (dots as f32 * context.scale).round().max(1.0) as i64;
  let mut origin = 0;
  let lengths: &[(i64, i64)] = match border.dash_pattern {
    BorderDashPattern::Dashed => {
      let medium = border.width_pt > 1.0;
      let on = scale_dots(if medium { 72 } else { 24 });
      let period = scale_dots(if medium { 96 } else { 32 });
      // Excel rounds each centered dash-dot segment, but rounds an ordinary
      // dashed border's whole period independently. Unscaled thin dashes
      // retain a four-dot brush phase.
      if !medium && context.scale == 1.0 {
        origin = 4;
      }
      &[(on, (period - on).max(1))]
    }
    BorderDashPattern::Dotted => {
      let dot = scale_dots(8);
      &[(dot, dot)]
    }
    BorderDashPattern::DashDot | BorderDashPattern::SlantDashDot => {
      let short = scale_dots(24);
      &[(scale_dots(72), short), (short, short)]
    }
    BorderDashPattern::DashDotDot => {
      let short = scale_dots(24);
      &[(scale_dots(72), short), (short, short), (short, short)]
    }
    _ => {
      push_solid(items, border, rect);
      return;
    }
  };
  let (band_start, extent) = axis_extent(rect, vertical);
  let (page_start, page_extent) = axis_extent(context.page, vertical);
  let (_, band_width) = axis_extent(band, !vertical);
  // Bound expansion on the printable page before walking the device phase.
  // Large merged ranges can extend thousands of columns beyond this slice.
  let start = band_start.max(page_start - band_width);
  let end = (band_start + extent).min(page_start + page_extent + band_width);
  if end <= start {
    return;
  }
  let slanted = border.dash_pattern == BorderDashPattern::SlantDashDot;
  let period: i64 = lengths.iter().map(|(ink, gap)| ink + gap).sum();
  let first = if slanted { start - band_width } else { start };
  let floor_dot = (f64::from(first) / f64::from(DOT)).floor() as i64;
  let mut position = origin + (floor_dot - origin).div_euclid(period) * period;
  let to_points =
    |dots: i64| (dots as f64 * 72.0 / f64::from(units::OFFICE_FIXED_OUTPUT_DPI)) as f32;
  while to_points(position) < end {
    let mut offset = position;
    for &(ink, gap) in lengths {
      let dash_start = to_points(offset);
      let dash_end = to_points(offset + ink);
      if slanted {
        if dash_end + band_width > start && dash_start < end {
          paint_slanted_dash(
            items,
            border,
            vertical,
            band,
            axis_slice(rect, vertical, start, end),
            (dash_start, dash_end),
            context,
          );
        }
      } else {
        let left = dash_start.max(start);
        let right = dash_end.min(end);
        if right > left {
          push_solid(items, border, axis_slice(rect, vertical, left, right));
        }
      }
      offset += ink + gap;
    }
    position += period;
  }
}

fn axis_extent(rect: CellRect, vertical: bool) -> (f32, f32) {
  if vertical {
    (rect.y_pt, rect.height_pt)
  } else {
    (rect.x_pt, rect.width_pt)
  }
}

fn axis_slice(rect: CellRect, vertical: bool, start: f32, end: f32) -> CellRect {
  if vertical {
    CellRect {
      y_pt: start,
      height_pt: end - start,
      ..rect
    }
  } else {
    CellRect {
      x_pt: start,
      width_pt: end - start,
      ..rect
    }
  }
}

fn push_solid(items: &mut Vec<PageItem>, border: BorderStyle, rect: CellRect) {
  items.push(PageItem::Rect(RectItem {
    x_pt: rect.x_pt,
    y_pt: rect.y_pt,
    width_pt: rect.width_pt,
    height_pt: rect.height_pt,
    fill_color: Some(border.color),
    fill_opacity: 1.0,
    stroke: None,
    stroke_opacity: 1.0,
  }));
}

fn paint_dotted_brush(
  items: &mut Vec<PageItem>,
  border: BorderStyle,
  vertical: bool,
  rect: CellRect,
  context: CellBorderRenderContext,
) {
  let (x, y, w, h) = (rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt);
  let (x, y, w, h) = context
    .device
    .map_or((x, y, w, h), |device| device.map_rectangle((x, y, w, h)));
  let rows = if vertical {
    [0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0]
  } else {
    [0xf0; 8]
  };
  // The unscaled XL brush has four colored and four white pixels. Its
  // white pixels also paint over a nonwhite cell background.
  let mut pattern = common::PatternFill::bitmap8(
    rows,
    960,
    common_rgb(border.color, 1.0),
    common::Color {
      r: 255,
      g: 255,
      b: 255,
      a: 255,
    },
  );
  pattern.page_origin = true;
  items.push(PageItem::Path(common::PathItem {
    bounds: common_rect(x, y, w, h),
    points: vec![
      common_point(x, y),
      common_point(x + w, y),
      common_point(x + w, y + h),
      common_point(x, y + h),
    ],
    closed: true,
    fill: common::Fill::Pattern(pattern),
    ..Default::default()
  }));
}

fn paint_slanted_dash(
  items: &mut Vec<PageItem>,
  border: BorderStyle,
  vertical: bool,
  band: CellRect,
  clip: CellRect,
  (start, end): (f32, f32),
  context: CellBorderRenderContext,
) {
  let half = DOT * 0.5;
  let (cross, width) = axis_extent(band, !vertical);
  let point = |along, across| {
    if vertical {
      (across, along)
    } else {
      (along, across)
    }
  };
  // Both axes use the same medium-weight parallelogram. The cosmetic outline
  // follows source pixel centers, so the fill is one dot narrower than the
  // full band and the shear spans the full band width.
  let cross_end = cross + width - half;
  let cross_start = cross + half;
  let mut points = vec![
    point(start + half, cross_end),
    point(end + half, cross_end),
    point(end + half + width, cross_start),
    point(start + half + width, cross_start),
  ];
  clip_cell_polygon(
    &mut points,
    CellRect {
      x_pt: clip.x_pt + half,
      y_pt: clip.y_pt + half,
      width_pt: (clip.width_pt - DOT).max(0.0),
      height_pt: (clip.height_pt - DOT).max(0.0),
    },
  );
  if points.len() < 3 {
    return;
  }
  if let Some(device) = context.device {
    for (x, y) in &mut points {
      let (left, top) = device.map_point(*x - half, *y - half);
      *x = left + half;
      *y = top + half;
    }
  }
  let (left, top, right, bottom) = super::cell_polygon_bounds(&points);
  let color = common_rgb(border.color, 1.0);
  items.push(PageItem::Path(common::PathItem {
    bounds: common_rect(left, top, right - left, bottom - top),
    points: points
      .into_iter()
      .map(|(x, y)| common_point(x, y))
      .collect(),
    closed: true,
    fill: common::Fill::Solid(color),
    stroke: Some(common::Stroke {
      width: common::Pt(0.14),
      color,
      cap: Some(common::StrokeCap::Flat),
      join: Some(common::StrokeJoin::Round),
      ..Default::default()
    }),
    ..Default::default()
  }));
}

pub(super) fn paint_diagonal(
  items: &mut Vec<PageItem>,
  grid: CellRect,
  borders: super::super::styles::BorderRecord,
  diagonal: super::super::styles::DiagonalBorder,
  scale: f32,
  page: CellRect,
  shear: Option<f32>,
) {
  // Medium and thick perimeter rules use the next inner Excel grid unit.
  // The diagonal endpoints themselves are at printer pixel centers.
  let inset = |edge: Option<BorderStyle>| {
    if edge.is_some_and(|edge| edge.width_pt >= 2.0) {
      super::fixed_output_cell_border_width_pt(1.0, scale)
    } else {
      0.0
    }
  };
  let cell = CellRect {
    x_pt: grid.x_pt + inset(borders.left) + DOT / 2.0,
    y_pt: grid.y_pt + inset(borders.top) + DOT / 2.0,
    width_pt: grid.width_pt - inset(borders.left) - inset(borders.right),
    height_pt: grid.height_pt - inset(borders.top) - inset(borders.bottom),
  };
  if cell.width_pt <= 0.0 || cell.height_pt <= 0.0 {
    return;
  }
  let style = diagonal.style;
  let weight = if style.compound { 1.0 } else { style.width_pt };
  let width = super::fixed_output_cell_border_width_pt(weight, scale);
  let length = cell.width_pt.hypot(cell.height_pt);
  let color = common_rgb(style.color, 1.0);
  let shear_extent = shear.unwrap_or_default().abs() * (cell.height_pt + DOT);
  let clip = CellRect {
    x_pt: page.x_pt - shear_extent,
    width_pt: page.width_pt + 2.0 * shear_extent,
    ..page
  };
  for (up, enabled) in [(false, diagonal.down), (true, diagonal.up)] {
    if !enabled {
      continue;
    }
    let dx = cell.width_pt / length;
    let dy = (if up { -cell.height_pt } else { cell.height_pt }) / length;
    let y0 = if up {
      cell.y_pt + cell.height_pt
    } else {
      cell.y_pt
    };
    let point = |along: f32, across: f32| {
      (
        cell.x_pt + dx * along - dy * across,
        y0 + dy * along + dx * across,
      )
    };
    let mut band = |start, end, offset| {
      let mut points = vec![
        point(start, offset - width / 2.0),
        point(end, offset - width / 2.0),
        point(end, offset + width / 2.0),
        point(start, offset + width / 2.0),
      ];
      clip_cell_polygon(&mut points, cell);
      clip_cell_polygon(&mut points, clip);
      if points.len() < 3 {
        return;
      }
      let (x, y, right, bottom) = super::cell_polygon_bounds(&points);
      items.push(PageItem::Path(common::PathItem {
        bounds: common_rect(x, y, right - x, bottom - y),
        points: points
          .into_iter()
          .map(|(x, y)| common_point(x, y))
          .collect(),
        closed: true,
        fill: common::Fill::Solid(color),
        ..Default::default()
      }));
    };
    if style.compound {
      band(-2.0 * width, length + 2.0 * width, -width);
      band(-2.0 * width, length + 2.0 * width, width);
    } else if let Some(dashes) = diagonal_dashes(style, scale) {
      let period: f64 = dashes.iter().map(|value| f64::from(value.0)).sum();
      // Project the printed slice onto the line before expanding its dash
      // pattern. Merged cells can span far beyond a single page.
      let along = |x, y| (x - cell.x_pt) * dx + (y - y0) * dy;
      let y1 = clip.y_pt + clip.height_pt;
      let first = along(clip.x_pt, if up { y1 } else { clip.y_pt });
      let last = along(clip.x_pt + clip.width_pt, if up { clip.y_pt } else { y1 });
      let mut cursor = ((f64::from(first) / period).floor() * period).max(0.0);
      let stop = f64::from(length.min(last + width));
      while cursor < stop {
        for [dash, gap] in dashes.as_chunks::<2>().0 {
          band(cursor as f32, (cursor as f32 + dash.0).min(length), 0.0);
          cursor += f64::from(dash.0 + gap.0);
          if cursor >= stop {
            break;
          }
        }
      }
    } else {
      band(-width, length + width, 0.0);
    }
  }
}

fn diagonal_dashes(style: BorderStyle, scale: f32) -> Option<Vec<common::Pt>> {
  let (pattern, unit) = match style.dash_pattern {
    BorderDashPattern::Dashed if style.width_pt > 1.0 => (BorderDashPattern::Dashed, 3.0),
    BorderDashPattern::DashDot | BorderDashPattern::SlantDashDot => {
      (BorderDashPattern::DashDot, 3.0)
    }
    BorderDashPattern::DashDotDot => (BorderDashPattern::DashDotDot, 3.0),
    pattern => (pattern, 1.0),
  };
  pattern.common_dash(super::fixed_output_cell_border_width_pt(unit, scale))
}
