//! Simple page-border frames and shadows (ECMA-376 17.6.2/7/15/21).
//! Native independent-side, width, color, missing-side and text-offset controls
//! distinguish the border's reserved frame from its colored and shadow bands.
use super::{
  BorderDashPattern, BorderStyle, Page, RgbColor, paragraph_border_device::truncated_dots,
  push_border_fill, push_line_item, units, wordprocessing_table_device,
};
use crate::docx::CellBordersModel;

const BLACK: RgbColor = RgbColor { r: 0, g: 0, b: 0 };
const DOT: f32 = units::POINTS_PER_INCH / super::WORD_FIXED_OUTPUT_DPI;

#[derive(Clone, Copy, Default)]
struct Side {
  source: Option<BorderStyle>,
  width: i64,
  shadow: bool,
  color: RgbColor,
}

impl Side {
  fn new(source: Option<BorderStyle>) -> Option<Self> {
    let Some(border) = source else {
      return Some(Self::default());
    };
    if border.compound
      || border.relief.is_some()
      || !matches!(
        border.dash_pattern,
        BorderDashPattern::Solid
          | BorderDashPattern::Dashed
          | BorderDashPattern::Dotted
          | BorderDashPattern::DashDot
          | BorderDashPattern::DashDotDot
      )
      || !border.width_pt.is_finite()
      || border.width_pt <= 0.0
      || !border.spacing_pt.is_finite()
      || border.spacing_pt < 0.0
    {
      return None;
    }
    Some(Self {
      source,
      width: truncated_dots(border.width_pt)?.max(1),
      shadow: border.shadow,
      color: border.color,
    })
  }

  fn joins(self, other: Self) -> bool {
    matches!((self.source, other.source), (Some(a), Some(b))
      if a.width_pt == b.width_pt && a.shadow == b.shadow)
  }

  fn reserve(self) -> i64 {
    self.width * if self.shadow { 2 } else { 1 }
  }

  fn edge(self, position: f32, trailing: bool, from_text: bool) -> i64 {
    let space = self.source.map_or(0.0, |border| border.spacing_pt);
    let direction = if trailing { -1 } else { 1 };
    // Page distances are individual printer brushes. Text-relative
    // distances move the text frame before Word snaps its endpoints.
    if from_text {
      wordprocessing_table_device::source_coordinate(position - direction as f32 * space)
        - direction * self.reserve()
    } else {
      wordprocessing_table_device::source_coordinate(position)
        + direction * truncated_dots(space).unwrap_or_default()
    }
  }
}

type Bounds = (i64, i64, i64, i64);

struct Painter<'a> {
  page: &'a mut Page,
  device: Option<wordprocessing_table_device::PageCoordinates>,
}

impl Painter<'_> {
  // The EMF replay already includes the trailing printer dot.
  fn point(&self, x: i64, y: i64) -> (f32, f32) {
    self.device.map_or_else(
      || (x as f32 * DOT, y as f32 * DOT),
      |d| d.map_device_point(x, y),
    )
  }

  fn fill(&mut self, (x, y, right, bottom): Bounds, color: RgbColor) {
    let (x, y) = self.point(x, y);
    let (right, bottom) = self.point(right, bottom);
    push_border_fill(self.page, (x, y, right, bottom), color);
  }

  fn band(&mut self, side: Side, rect: Bounds, vertical: bool) {
    let Some(border) = side.source else { return };
    if border.dash_pattern == BorderDashPattern::Solid {
      self.fill(rect, side.color);
      return;
    }
    // Each segment restarts the dash. Odd widths put the pen center
    // at the lower integral half, even for a one-dot hairline.
    let (x, y, right, bottom) = rect;
    if right <= x || bottom <= y {
      return;
    }
    let (start, end) = if vertical {
      let center = x + side.width / 2;
      (self.point(center, y), self.point(center, bottom))
    } else {
      let center = y + side.width / 2;
      (self.point(x, center), self.point(right, center))
    };
    push_line_item(
      self.page,
      start,
      end,
      (side.width as f32 * DOT).max(0.14),
      side.color,
      border.dash_pattern,
    );
  }

  fn corner(&mut self, side: Side, adjacent: Side, rect: Bounds, vertical: bool) {
    // Both adjoining brushes cover a joined corner. Differing colors
    // produce solid caps, with the horizontal border painted last.
    if side.color != adjacent.color {
      self.fill(rect, adjacent.color);
      self.fill(rect, side.color);
    } else {
      self.band(adjacent, rect, vertical);
      self.band(side, rect, vertical);
    }
  }
}

pub(super) fn paint(
  page: &mut Page,
  reference: (f32, f32, f32, f32),
  borders: CellBordersModel,
) -> bool {
  let sources = [borders.top, borders.right, borders.bottom, borders.left];
  // The zero-shadow case uses these same filled bands and closed corners.
  // Independent centered strokes leave a missing quarter-square at each
  // join. Native plain/shadow controls share the device-grid frame rules.
  let Some(first) = sources.iter().flatten().next() else {
    return false;
  };
  if ![reference.0, reference.1, reference.2, reference.3]
    .into_iter()
    .all(f32::is_finite)
    || sources
      .iter()
      .flatten()
      .any(|side| side.dash_pattern != first.dash_pattern)
  {
    return false;
  }
  let mut sides = [Side::default(); 4];
  for (side, source) in sides.iter_mut().zip(sources) {
    let Some(value) = Side::new(source) else {
      return false;
    };
    *side = value;
  }
  let [top, right, bottom, left] = sides;
  let from_text = page.setup.borders_offset_from_text;
  let outer = (
    left.edge(reference.0, false, from_text),
    top.edge(reference.1, false, from_text),
    right.edge(reference.2, true, from_text),
    bottom.edge(reference.3, true, from_text),
  );
  let x_left = outer.0 + left.reserve() - left.width;
  let x_right = outer.2 - right.reserve();
  let y_top = outer.1 + top.reserve() - top.width;
  let y_bottom = outer.3 - bottom.reserve();
  let inner_top = y_top + top.width;
  if x_right <= x_left + left.width || y_bottom <= inner_top {
    return false;
  }
  let device =
    wordprocessing_table_device::page_coordinates(page.setup.width_pt, page.setup.height_pt);
  let mut painter = Painter { page, device };

  // Equal-width/equal-shadow sides join. Otherwise the horizontal border
  // owns the corner's full reserved width. Color alone does not break a join.
  let inner_left = x_left + left.width;
  let inner_bottom = y_bottom + bottom.width;
  let top_left = if top.joins(left) {
    painter.corner(top, left, (x_left, y_top, inner_left, inner_top), true);
    inner_left
  } else {
    outer.0
  };
  painter.band(top, (top_left, y_top, x_right, inner_top), false);
  if top.joins(right) {
    painter.corner(
      top,
      right,
      (x_right, y_top, x_right + right.width, inner_top),
      true,
    );
  } else {
    if top.shadow {
      painter.fill((x_right, outer.1, outer.2, y_top), BLACK);
    }
    painter.band(top, (x_right, y_top, outer.2, inner_top), false);
  }

  // Word paints each shadow before the adjacent pen. Their partially
  // covered pixels overlap even when the device rectangles only touch.
  painter.band(
    left,
    (x_left, inner_top, x_left + left.width, y_bottom),
    true,
  );
  if right.shadow {
    painter.fill((x_right + right.width, inner_top, outer.2, y_bottom), BLACK);
  }
  painter.band(
    right,
    (x_right, inner_top, x_right + right.width, y_bottom),
    true,
  );

  let bottom_left = if bottom.joins(left) {
    painter.corner(
      bottom,
      left,
      (x_left, y_bottom, inner_left, inner_bottom),
      false,
    );
    inner_left
  } else {
    outer.0
  };
  if bottom.shadow {
    painter.fill((bottom_left, inner_bottom, x_right, outer.3), BLACK);
  }
  painter.band(
    bottom,
    (bottom_left, y_bottom, x_right, inner_bottom),
    false,
  );
  if bottom.joins(right) {
    if bottom.shadow {
      // Native differently colored corner controls retain each border's
      // brush in the joined shadow extensions. Matching colors use black.
      let same_color = bottom.color == right.color;
      painter.fill(
        (x_right + right.width, y_bottom, outer.2, outer.3),
        if same_color { BLACK } else { right.color },
      );
      painter.fill(
        (x_right, y_bottom + bottom.width, outer.2, outer.3),
        if same_color { BLACK } else { bottom.color },
      );
    }
    painter.corner(
      bottom,
      right,
      (x_right, y_bottom, x_right + right.width, inner_bottom),
      false,
    );
  } else if bottom.shadow {
    painter.fill((x_right, y_bottom, outer.2, y_bottom + bottom.width), BLACK);
    painter.band(bottom, (x_right, inner_bottom, outer.2, outer.3), false);
  } else {
    painter.band(bottom, (x_right, y_bottom, outer.2, outer.3), false);
  }
  true
}

#[cfg(test)]
mod tests {
  use super::super::{PageItem, ShadingPaint};
  use super::*;
  use crate::docx::layout::{PageSetup, empty_page};

  const YELLOW: RgbColor = RgbColor {
    r: 255,
    g: 255,
    b: 0,
  };

  fn borders(mask: u8) -> CellBordersModel {
    let side = |bit: u8| {
      Some(BorderStyle {
        width_pt: 6.0,
        spacing_pt: 24.0,
        color: YELLOW,
        shadow: mask & (1u8 << bit) != 0u8,
        ..BorderStyle::default()
      })
    };
    CellBordersModel {
      top: side(0),
      left: side(1),
      bottom: side(2),
      right: side(3),
    }
  }

  fn frame() -> Page {
    empty_page(
      PageSetup {
        width_pt: 612.0,
        height_pt: 792.0,
        ..Default::default()
      },
      0,
    )
  }

  fn pixel(page: &Page, x: f32, y: f32) -> Option<RgbColor> {
    page.items.iter().rev().find_map(|item| match item {
      PageItem::Fill(fill)
        if x >= fill.x_pt
          && x < fill.x_pt + fill.width_pt
          && y >= fill.y_pt
          && y < fill.y_pt + fill.height_pt =>
      {
        let ShadingPaint::Solid(color) = fill.paint else {
          panic!("solid page border")
        };
        Some(color)
      }
      _ => None,
    })
  }

  #[test]
  fn page_shadow_reserves_space_and_keeps_independent_corner_flags() {
    // Actual native PDF samples; top-only and bottom-only differ at the
    // right corner and must not be normalized to a page-wide shadow flag.
    for (mask, samples) in [
      (
        15,
        [
          (33.0, 33.0, Some(YELLOW)),
          (25.0, 25.0, None),
          (585.0, 40.0, Some(BLACK)),
          (40.0, 765.0, Some(BLACK)),
        ],
      ),
      (
        1,
        [
          (25.0, 33.0, Some(YELLOW)),
          (25.0, 25.0, None),
          (585.0, 27.0, Some(BLACK)),
          (27.0, 40.0, Some(YELLOW)),
        ],
      ),
      (
        4,
        [
          (585.0, 759.0, Some(BLACK)),
          (585.0, 765.0, Some(YELLOW)),
          (25.0, 759.0, Some(YELLOW)),
          (25.0, 765.0, Some(BLACK)),
        ],
      ),
    ] {
      let mut page = frame();
      assert!(paint(&mut page, (0.0, 0.0, 612.0, 792.0), borders(mask)));
      for (x, y, expected) in samples {
        assert_eq!(pixel(&page, x, y), expected, "mask={mask} ({x},{y})");
      }
    }
  }

  #[test]
  fn page_shadow_native_width_and_text_reference_preserve_their_owners() {
    let mut page = frame();
    let mut sides = borders(15);
    for border in [
      &mut sides.top,
      &mut sides.right,
      &mut sides.bottom,
      &mut sides.left,
    ]
    .into_iter()
    .flatten()
    {
      border.width_pt = 2.25;
      border.spacing_pt = 0.0;
    }
    assert!(paint(&mut page, (0.0, 0.0, 612.0, 792.0), sides));
    assert_eq!(pixel(&page, 2.2, 2.2), Some(YELLOW));
    assert_eq!(pixel(&page, 2.0, 2.0), None);
    assert_eq!(pixel(&page, 610.0, 100.0), Some(BLACK));
    let mut page = frame();
    page.setup.borders_offset_from_text = true;
    let mut sides = borders(15);
    for border in [
      &mut sides.top,
      &mut sides.right,
      &mut sides.bottom,
      &mut sides.left,
    ]
    .into_iter()
    .flatten()
    {
      border.spacing_pt = 12.0;
    }
    assert!(paint(&mut page, (70.9, 70.9, 541.1, 721.1), sides));
    assert_eq!(pixel(&page, 55.0, 55.0), Some(YELLOW));
    assert_eq!(pixel(&page, 50.0, 50.0), None);
    assert_eq!(pixel(&page, 562.0, 100.0), Some(BLACK));
  }

  #[test]
  fn page_shadow_colored_join_and_absent_side_follow_native_paint() {
    let mut page = frame();
    let mut sides = borders(15);
    let blue = RgbColor { r: 0, g: 0, b: 255 };
    sides.bottom.as_mut().unwrap().color = blue;
    assert!(paint(&mut page, (0.0, 0.0, 612.0, 792.0), sides));
    assert_eq!(pixel(&page, 585.0, 759.0), Some(YELLOW));
    assert_eq!(pixel(&page, 585.0, 765.0), Some(blue));
    let mut page = frame();
    sides.left = None;
    assert!(paint(&mut page, (0.0, 0.0, 612.0, 792.0), sides));
    assert_eq!(pixel(&page, 1.0, 33.0), Some(YELLOW));
    assert_eq!(pixel(&page, 1.0, 765.0), Some(BLACK));
  }

  #[test]
  fn plain_page_frame_closes_all_four_corners_without_shadow() {
    let mut page = frame();
    assert!(paint(&mut page, (0.0, 0.0, 612.0, 792.0), borders(0)));
    for (x, y) in [(24.5, 24.5), (587.5, 24.5), (24.5, 767.5), (587.5, 767.5)] {
      assert_eq!(pixel(&page, x, y), Some(YELLOW));
    }
    assert_eq!(pixel(&page, 30.5, 30.5), None);
    assert_eq!(pixel(&page, 588.5, 40.0), None);
  }

  #[test]
  fn dashed_frame_restarts_after_corner_and_replays_trailing_dot_once() {
    for (space, start, end, center) in [(24.0, 24.96, 587.16, 24.72), (2.0, 2.88, 609.24, 2.64)] {
      let mut page = frame();
      let mut sides = borders(15);
      for side in [
        &mut sides.top,
        &mut sides.right,
        &mut sides.bottom,
        &mut sides.left,
      ]
      .into_iter()
      .flatten()
      {
        side.width_pt = 0.5;
        side.spacing_pt = space;
        side.dash_pattern = BorderDashPattern::Dashed;
      }
      assert!(paint(&mut page, (0.0, 0.0, 612.0, 792.0), sides));
      assert!(
        page
          .items
          .iter()
          .any(|item| matches!(item,PageItem::Line(pen)
        if (pen.x1_pt-start).abs()<0.001 && (pen.x2_pt-end).abs()<0.001
          && (pen.y1_pt-center).abs()<0.001 && (pen.width_pt-0.48).abs()<0.001
          && pen.dash_pattern == BorderDashPattern::Dashed))
      );
      assert_eq!(pixel(&page, end + 0.7, 100.0), Some(BLACK));
    }
  }

  #[test]
  fn page_shadow_does_not_take_other_border_painters() {
    for sides in [
      CellBordersModel::default(),
      {
        let mut b = borders(15);
        b.top.as_mut().unwrap().compound = true;
        b
      },
      {
        let mut b = borders(15);
        b.top.as_mut().unwrap().dash_pattern = BorderDashPattern::Dashed;
        b
      },
    ] {
      let mut page = frame();
      assert!(!paint(&mut page, (0.0, 0.0, 612.0, 792.0), sides));
      assert!(page.items.is_empty());
    }
  }
}
