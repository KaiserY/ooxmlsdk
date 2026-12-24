//! Paragraph borders are adjoining printer-grid brush bands.
//! Native width23/24/25, single-side, mixed-style and unequal-width controls
//! distinguish their corners and frame outsets from independent strokes.
use super::*;

#[derive(Clone, Copy, Default)]
struct Bands {
  widths: [i64; 5],
  colors: [Option<RgbColor>; 5],
}

impl Bands {
  fn from_border(border: Option<BorderStyle>, trailing: bool, ordinary: bool) -> Option<Self> {
    let Some(border) = border else {
      return Some(Self::default());
    };
    if border.relief.is_some() || !border.width_pt.is_finite() {
      return None;
    }
    if ordinary {
      if !ordinary_border(border) {
        return None;
      }
      if border.compound {
        let mut widths = super::super::border_bands::device_widths(border)?;
        // The asymmetric small-gap pens keep the same physical order
        // on both sides. The trailing painter walks from the far edge.
        if trailing
          && matches!(
            border.compound_pattern,
            BorderCompoundPattern::ThinThickSmallGap | BorderCompoundPattern::ThickThinSmallGap
          )
        {
          widths.swap(0, 2);
        }
        return Some(Self {
          widths,
          colors: std::array::from_fn(|i| (i % 2 == 0 && widths[i] > 0).then_some(border.color)),
        });
      }
      return Some(Self {
        widths: [
          paragraph_border_device::thickness(BorderStyle {
            shadow: false,
            ..border
          })?,
          0,
          0,
          0,
          0,
        ],
        colors: [Some(border.color), None, None, None, None],
      });
    }
    if border.shadow {
      return None;
    }
    let [a, b, c] = super::super::border_3d::device_band_widths(border)?;
    let mut colors = super::super::border_3d::band_colors(border);
    if trailing {
      colors.reverse();
    }
    Some(Self {
      widths: [a, b, c, 0, 0],
      colors: [
        Some(colors[0]),
        Some(colors[1]),
        Some(colors[2]),
        None,
        None,
      ],
    })
  }

  fn extent(self) -> i64 {
    self.widths.into_iter().sum()
  }
}

fn ordinary_border(border: BorderStyle) -> bool {
  (!border.compound
    || matches!(
      border.compound_pattern,
      BorderCompoundPattern::Equal
        | BorderCompoundPattern::Double
        | BorderCompoundPattern::ThinThickSmallGap
        | BorderCompoundPattern::ThickThinSmallGap
        | BorderCompoundPattern::ThinThickThinMediumGap
    ))
    && paragraph_border_device::solid(BorderStyle {
      compound: false,
      shadow: false,
      ..border
    })
}

struct Painter<'a> {
  page: &'a mut Page,
  device: wordprocessing_table_device::PageCoordinates,
}

impl Painter<'_> {
  fn fill(&mut self, (left, top, right, bottom): (i64, i64, i64, i64), color: RgbColor) {
    if right <= left || bottom <= top {
      return;
    }
    let (x, y, width, height) =
      self
        .device
        .map_device_rectangle((left, top, right - left, bottom - top));
    self.page.items.push(PageItem::Fill(FillItem {
      x_pt: x,
      y_pt: y,
      width_pt: width,
      height_pt: height,
      paint: ShadingPaint::Solid(color),
    }));
  }

  fn pattern(
    &mut self,
    (left, split, right): (i64, i64, i64),
    (top, bottom): (i64, i64),
    border: BorderStyle,
  ) {
    for (start, end) in [(left, split), (split, right)] {
      if end <= start {
        continue;
      }
      let (x, y, width, height) =
        self
          .device
          .map_device_rectangle((start, top, end - start, bottom - top));
      if border.dash_pattern == BorderDashPattern::FineDashed
        && let Some(axis) = WordTableDeviceAxis::new(self.page.setup.width_pt)
      {
        push_horizontal_fine_dash_tiles(
          self.page,
          axis,
          start as f64,
          end as f64,
          y,
          word_table_fine_dash_pattern(border.width_pt),
          border.color,
        );
      } else {
        let center = y + height / 2.0;
        push_styled_line(
          self.page,
          x,
          center,
          x + width,
          center,
          BorderStyle {
            width_pt: height,
            ..border
          },
        );
      }
    }
  }

  fn horizontal(&mut self, bands: Bands, bounds: (i64, i64, i64, i64), trailing: bool) {
    let (left, top, right, bottom) = bounds;
    let mut offset = 0;
    for (width, color) in bands.widths.into_iter().zip(bands.colors) {
      let y = if trailing {
        bottom - offset - width
      } else {
        top + offset
      };
      if let Some(color) = color {
        self.fill((left, y, right, y + width), color);
      }
      offset += width;
    }
  }

  fn vertical(&mut self, bands: Bands, bounds: (i64, i64, i64, i64), trailing: bool) {
    let (left, top, right, bottom) = bounds;
    let mut offset = 0;
    for (width, color) in bands.widths.into_iter().zip(bands.colors) {
      let x = if trailing {
        right - offset - width
      } else {
        left + offset
      };
      if let Some(color) = color {
        self.fill((x, top, x + width, bottom), color);
      }
      offset += width;
    }
  }

  fn corner(
    &mut self,
    horizontal: Bands,
    vertical: Bands,
    bounds: (i64, i64, i64, i64),
    right_corner: bool,
    bottom_corner: bool,
  ) {
    let (left, top, right, bottom) = bounds;
    if horizontal.widths != vertical.widths {
      // Native unequal joins belong entirely to the horizontal rule.
      self.horizontal(horizontal, bounds, bottom_corner);
      return;
    }
    let mut offset = 0;
    for (index, width) in horizontal.widths.into_iter().enumerate() {
      let x = if right_corner {
        right - offset - width
      } else {
        left + offset
      };
      let y = if bottom_corner {
        bottom - offset - width
      } else {
        top + offset
      };
      let (x_start, x_end) = if right_corner {
        (left, right - offset)
      } else {
        (left + offset, right)
      };
      let (y_start, y_end) = if bottom_corner {
        (top, bottom - offset)
      } else {
        (top + offset, bottom)
      };
      // Alternating vertical/horizontal fills retain the native shared square.
      if let Some(color) = vertical.colors[index] {
        self.fill((x, y_start, x + width, y_end), color);
      }
      if let Some(color) = horizontal.colors[index] {
        self.fill((x_start, y, x_end, y + width), color);
      }
      offset += width;
    }
  }
}

pub(super) fn paint(
  page: &mut Page,
  frame: (f32, f32, f32, f32),
  borders: ParagraphBordersModel,
) -> bool {
  paint_frame(page, frame, borders, Reference::Paragraph)
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Reference {
  Paragraph,
  Picture,
  Page,
}

fn horizontal_pattern(border: BorderStyle) -> bool {
  !border.compound
    && !border.shadow
    && matches!(
      border.dash_pattern,
      BorderDashPattern::Dotted | BorderDashPattern::FineDashed | BorderDashPattern::Dashed
    )
}

pub(super) fn paint_frame(
  page: &mut Page,
  frame: (f32, f32, f32, f32),
  borders: ParagraphBordersModel,
  reference: Reference,
) -> bool {
  let mut sources = [borders.top, borders.right, borders.bottom, borders.left];
  let patterned =
    borders.top.is_some_and(horizontal_pattern) || borders.bottom.is_some_and(horizontal_pattern);
  if patterned {
    // The horizontal brush owns unequal corners. Measure the same frame
    // as a solid brush, then apply the pattern across the leading corner
    // and start a new segment at the trailing side.
    // A paragraph with no side rails still uses this printer brush.
    // Picture and page frames retain their independent edge painters.
    if reference != Reference::Paragraph && borders.left.is_none() && borders.right.is_none() {
      return false;
    }
    for index in [0, 2] {
      if let Some(border) = &mut sources[index]
        && horizontal_pattern(*border)
      {
        border.dash_pattern = BorderDashPattern::Solid;
      }
    }
  } else if reference != Reference::Paragraph {
    return false;
  }
  if sources.iter().all(Option::is_none)
    || ![frame.0, frame.1, frame.2, frame.3]
      .into_iter()
      .all(f32::is_finite)
  {
    return false;
  }
  let mut bands = [Bands::default(); 4];
  // Native single/double controls retain gaps and black shadow brushes.
  // Three-D colors keep their separate owner; unsupported families fall back.
  let ordinary = sources.iter().flatten().copied().all(ordinary_border);
  let shadow = sources
    .iter()
    .flatten()
    .next()
    .is_some_and(|border| border.shadow);
  if ordinary
    && sources
      .iter()
      .flatten()
      .any(|border| border.shadow != shadow)
  {
    // Native mixed-shadow controls have a separate corner owner, including
    // black corner caps. Keep that existing route until it is represented.
    return false;
  }
  for (index, source) in sources.into_iter().enumerate() {
    let Some(mut side) = Bands::from_border(source, matches!(index, 1 | 2), ordinary) else {
      // Other border families keep the existing styled-line painter.
      return false;
    };
    if reference == Reference::Page
      && ordinary
      && let Some(border) = source.filter(|b| b.compound)
    {
      side.colors = page_border_bands::compound_colors(border.color).map(Some);
    }
    bands[index] = side;
  }
  let Some(device) =
    wordprocessing_table_device::page_coordinates(page.setup.width_pt, page.setup.height_pt)
  else {
    return false;
  };
  let coordinate = wordprocessing_table_device::source_coordinate;
  let mut distances = [0; 4];
  for (index, source) in sources.into_iter().enumerate() {
    if let Some(border) = source {
      distances[index] = if ordinary {
        let Some(distance) = paragraph_border_device::distance(BorderStyle {
          compound: false,
          shadow: false,
          ..border
        }) else {
          return false;
        };
        distance
      } else {
        coordinate(border.spacing_pt)
      };
    }
  }
  let [top_space, right_space, bottom_space, left_space] = distances;
  let [top, right, bottom, left] = bands;
  let (x1, y1, x2, y2) = (
    coordinate(frame.0),
    coordinate(frame.1),
    coordinate(frame.2),
    coordinate(frame.3),
  );
  let inner = match reference {
    // Word realizes the twelve-dot paragraph outsets independently of
    // each border distance. PICMID already describes the inner rectangle.
    Reference::Paragraph => (
      x1 - 12 - left_space,
      y1 - top_space,
      x2 + 12 + right_space,
      y2 + bottom_space,
    ),
    Reference::Picture => (x1, y1, x2, y2),
    // The page device maps the trailing edge to its output endpoint.
    Reference::Page if page.setup.borders_offset_from_text => (
      x1 - left_space,
      y1 - top_space,
      x2 + right_space,
      y2 + bottom_space,
    ),
    Reference::Page => (
      x1 + left_space + left.extent(),
      y1 + top_space + top.extent(),
      x2 - right_space - right.extent(),
      y2 - bottom_space - bottom.extent(),
    ),
  };
  if inner.2 <= inner.0 || inner.3 <= inner.1 {
    return false;
  }
  let outer = (
    inner.0 - left.extent(),
    inner.1 - top.extent(),
    inner.2 + right.extent(),
    inner.3 + bottom.extent(),
  );
  let mut painter = Painter { page, device };
  let between =
    reference == Reference::Paragraph && borders.between.is_some() && ordinary && !shadow;
  for (source, band, start, end, trailing) in [
    (borders.top, top, outer.1, inner.1, false),
    (borders.bottom, bottom, inner.3, outer.3, true),
  ] {
    if between && trailing {
      // The separator only covers the inner width. The paragraph group's
      // side brushes continue through both junctions without corner caps.
      if let Some(border) = source.filter(|border| horizontal_pattern(*border)) {
        painter.pattern((inner.0, inner.2, inner.2), (start, end), border);
      } else {
        painter.horizontal(band, (inner.0, start, inner.2, end), true);
      }
    } else if let Some(border) = source.filter(|border| horizontal_pattern(*border)) {
      painter.pattern((outer.0, inner.2, outer.2), (start, end), border);
    } else {
      painter.corner(band, left, (outer.0, start, inner.0, end), false, trailing);
      painter.horizontal(band, (inner.0, start, inner.2, end), trailing);
      painter.corner(band, right, (inner.2, start, outer.2, end), true, trailing);
    }
  }
  let side_end = if between { outer.3 } else { inner.3 };
  painter.vertical(left, (outer.0, inner.1, inner.0, side_end), false);
  painter.vertical(right, (inner.2, inner.1, outer.2, side_end), true);
  if ordinary && shadow {
    // Paragraph shadows are solid black brushes of the complete BRC extent,
    // including a double rule's gap. Native colored/partial-edge controls
    // distinguish these strips from offset copies of the individual rails.
    // Top and left add no strip; the lower-right corner joins both shadows.
    let black = RgbColor { r: 0, g: 0, b: 0 };
    painter.fill(
      (
        inner.0,
        outer.3,
        outer.2 + right.extent(),
        outer.3 + bottom.extent(),
      ),
      black,
    );
    painter.fill(
      (
        outer.2,
        inner.1,
        outer.2 + right.extent(),
        outer.3 + bottom.extent(),
      ),
      black,
    );
  }
  true
}

// A shared rule starts at the logical edge including paragraph spacing
// and the upper BRC distance. Its far edge adds the individually truncated
// printer bands. The following paragraph must resume at that same dot.
pub(super) fn separator_extent(border: BorderStyle) -> Option<i64> {
  if border.shadow {
    return None;
  }
  Some(Bands::from_border(Some(border), true, true)?.extent())
}

pub(super) fn shading_rectangle(
  page: &Page,
  frame: (f32, f32, f32, f32),
  borders: ParagraphBordersModel,
) -> Option<(f32, f32, f32, f32)> {
  if ![frame.0, frame.1, frame.2, frame.3]
    .into_iter()
    .all(f32::is_finite)
  {
    return None;
  }
  let device =
    wordprocessing_table_device::page_coordinates(page.setup.width_pt, page.setup.height_pt)?;
  let distance = |border: Option<BorderStyle>| {
    border.map_or(Some(0), |border| {
      paragraph_border_device::distance(BorderStyle {
        dash_pattern: if horizontal_pattern(border) {
          BorderDashPattern::Solid
        } else {
          border.dash_pattern
        },
        compound: false,
        shadow: false,
        ..border
      })
    })
  };
  // Native PatBlt background and border controls use the same realized
  // frame/outsets. Both horizontal background gaps belong to the right BRC;
  // absent sides remain unexpanded, independently of their ink families.
  let horizontal = distance(borders.right)?;
  let coordinate = wordprocessing_table_device::source_coordinate;
  let left = coordinate(frame.0)
    - 12
    - if borders.left.is_some() {
      horizontal
    } else {
      0
    };
  let right = coordinate(frame.2)
    + 12
    + if borders.right.is_some() {
      horizontal
    } else {
      0
    };
  let top = coordinate(frame.1) - distance(borders.top)?;
  let bottom = coordinate(frame.3) + distance(borders.bottom)?;
  (right > left && bottom > top)
    .then(|| device.map_device_rectangle((left, top, right - left, bottom - top)))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn bordered_background_uses_native_frame_outsets_and_truncated_distances() {
    let page = empty_page(
      PageSetup {
        width_pt: 612.0,
        height_pt: 792.0,
        ..Default::default()
      },
      0,
    );
    let border = BorderStyle {
      width_pt: 0.75,
      spacing_pt: 1.0,
      ..Default::default()
    };
    let mut borders = ParagraphBordersModel {
      top: Some(border),
      bottom: Some(border),
      left: Some(border),
      right: Some(border),
      ..Default::default()
    };
    let frame = (72.0, 73.8, 540.0, 82.92);
    let device = wordprocessing_table_device::page_coordinates(612.0, 792.0).unwrap();
    assert_eq!(
      shading_rectangle(&page, frame, borders),
      Some(device.map_device_rectangle((580, 607, 3940, 92)))
    );
    borders.right = None;
    assert_eq!(
      shading_rectangle(&page, frame, borders),
      Some(device.map_device_rectangle((588, 607, 3924, 92)))
    );
  }
  use ooxmlsdk::schemas::schemas_openxmlformats_org_wordprocessingml_2006_main as w;

  fn border(value: w::BorderValues, size: u32) -> BorderStyle {
    crate::docx::top_border_style(&w::TopBorder {
      val: value,
      size: Some(size),
      ..Default::default()
    })
    .unwrap()
  }

  #[test]
  fn native_solid_unequal_corner_keeps_horizontal_color_and_complete_brush() {
    let mut page = empty_page(
      PageSetup {
        width_pt: 595.3,
        height_pt: 841.9,
        ..Default::default()
      },
      0,
    );
    let device = wordprocessing_table_device::page_coordinates(595.3, 841.9).unwrap();
    let horizontal = BorderStyle {
      width_pt: 0.5,
      color: RgbColor {
        r: 204,
        g: 32,
        b: 32,
      },
      ..Default::default()
    };
    let vertical = BorderStyle {
      width_pt: 3.0,
      color: RgbColor {
        r: 170,
        g: 32,
        b: 170,
      },
      ..Default::default()
    };
    let h = Bands::from_border(Some(horizontal), false, true).unwrap();
    let v = Bands::from_border(Some(vertical), false, true).unwrap();
    // Actual unequal all-four-edge native control: the complete 3pt x.48pt
    // upper-left join is red, including the outermost left strip.
    Painter {
      page: &mut page,
      device,
    }
    .corner(h, v, (680, 616, 705, 620), false, false);
    let [PageItem::Fill(fill)] = page.items.as_slice() else {
      panic!("one opaque brush corner")
    };
    assert_eq!(fill.paint, ShadingPaint::Solid(horizontal.color));
    for (actual, expected) in [
      (fill.x_pt, 81.624),
      (fill.y_pt, 73.92),
      (fill.width_pt, 3.0),
      (fill.height_pt, 0.48),
    ] {
      assert!(
        (actual - expected).abs() <= 0.02401,
        "{actual} != {expected}"
      );
    }
  }

  #[test]
  fn native_paragraph_band_widths_and_trailing_colors_are_independent() {
    for (size, widths) in [
      (6, [6, 6, 6]),
      (23, [6, 23, 6]),
      (24, [12, 25, 12]),
      (25, [12, 25, 12]),
      (48, [12, 50, 12]),
    ] {
      for (value, shades) in [
        (w::BorderValues::ThreeDEmboss, [192, 96, 0]),
        (w::BorderValues::ThreeDEngrave, [0, 96, 192]),
      ] {
        let border = border(value, size);
        let leading = Bands::from_border(Some(border), false, false).unwrap();
        let trailing = Bands::from_border(Some(border), true, false).unwrap();
        let [a, b, c] = widths;
        assert_eq!(leading.widths, [a, b, c, 0, 0]);
        assert_eq!(trailing.widths, leading.widths);
        let [a, b, c] = shades.map(Some);
        assert_eq!(
          leading.colors.map(|color| color.map(|c| c.r)),
          [a, b, c, None, None]
        );
        assert_eq!(
          trailing.colors.map(|color| color.map(|c| c.r)),
          [c, b, a, None, None]
        );
      }
    }
  }

  #[test]
  fn ordinary_double_rails_keep_the_transparent_middle_band() {
    for (size, dots) in [(6, 6), (12, 12), (18, 18)] {
      let mut border = border(w::BorderValues::Double, size);
      border.color = RgbColor {
        r: 192,
        g: 48,
        b: 32,
      };
      for trailing in [false, true] {
        let bands = Bands::from_border(Some(border), trailing, true).unwrap();
        assert_eq!(bands.widths, [dots, dots, dots, 0, 0]);
        assert_eq!(
          bands.colors,
          [Some(border.color), None, Some(border.color), None, None]
        );
      }
    }
  }

  #[test]
  fn patterned_page_frame_fills_only_the_page_gap() {
    let borders = ParagraphBordersModel {
      top: Some(border(w::BorderValues::Dotted, 12)),
      right: Some(border(w::BorderValues::Double, 12)),
      ..Default::default()
    };
    let white = ShadingPaint::Solid(RgbColor {
      r: 255,
      g: 255,
      b: 255,
    });
    for reference in [Reference::Page, Reference::Paragraph, Reference::Picture] {
      let mut page = empty_page(
        PageSetup {
          width_pt: 612.,
          height_pt: 792.,
          ..Default::default()
        },
        0,
      );
      assert!(paint_frame(
        &mut page,
        (36., 36., 576., 756.),
        borders,
        reference
      ));
      let gaps = page.items.iter().filter(|item| matches!(item, PageItem::Fill(fill) if fill.paint == white && fill.height_pt>700. && (fill.width_pt-1.44).abs()<0.01)).count();
      assert_eq!(gaps, usize::from(reference == Reference::Page));
    }
  }

  #[test]
  fn paragraph_double_shadow_is_a_complete_black_brush_outside_colored_rails() {
    let mut border = border(w::BorderValues::Double, 6);
    border.shadow = true;
    border.color = RgbColor {
      r: 192,
      g: 48,
      b: 32,
    };
    let setup = PageSetup {
      width_pt: 612.0,
      height_pt: 792.0,
      ..Default::default()
    };
    let mut page = empty_page(setup, 0);
    let frame = (72.0, 100.0, 540.0, 118.0);
    assert!(paint(
      &mut page,
      frame,
      ParagraphBordersModel {
        top: Some(border),
        left: Some(border),
        bottom: Some(border),
        right: Some(border),
        ..Default::default()
      },
    ));
    let coordinate = wordprocessing_table_device::source_coordinate;
    let device = wordprocessing_table_device::page_coordinates(612.0, 792.0).unwrap();
    let inner = (
      coordinate(frame.0) - 12,
      coordinate(frame.1),
      coordinate(frame.2) + 12,
      coordinate(frame.3),
    );
    let expected = [
      (inner.0, inner.3 + 18, inner.2 + 36 - inner.0, 18),
      (inner.2 + 18, inner.1, 18, inner.3 + 36 - inner.1),
    ];
    for (item, rectangle) in page.items.iter().rev().take(2).rev().zip(expected) {
      let PageItem::Fill(fill) = item else {
        panic!("native black shadow brush")
      };
      let (x, y, width, height) = device.map_device_rectangle(rectangle);
      assert_eq!(
        (fill.x_pt, fill.y_pt, fill.width_pt, fill.height_pt),
        (x, y, width, height)
      );
      assert_eq!(
        fill.paint,
        ShadingPaint::Solid(RgbColor { r: 0, g: 0, b: 0 })
      );
    }
    // The main double line's gap stays transparent. The shadow below it is
    // eighteen dots deep, rather than two thin copies with a six-dot gap.
    let (gap_x, gap_y, _, _) =
      device.map_device_rectangle(((inner.0 + inner.2) / 2, inner.3 + 9, 1, 1));
    assert!(
      !page
        .items
        .iter()
        .any(|item| matches!(item, PageItem::Fill(fill)
      if gap_x > fill.x_pt && gap_x < fill.x_pt + fill.width_pt
        && gap_y > fill.y_pt && gap_y < fill.y_pt + fill.height_pt))
    );
  }

  #[test]
  fn top_left_shadow_is_inert_and_mixed_shadow_caps_keep_their_existing_owner() {
    let setup = PageSetup {
      width_pt: 612.0,
      height_pt: 792.0,
      ..Default::default()
    };
    let border = border(w::BorderValues::Double, 6);
    let frame = (72.0, 100.0, 540.0, 118.0);
    let mut pages = [empty_page(setup, 0), empty_page(setup, 0)];
    for (page, shadow) in pages.iter_mut().zip([false, true]) {
      let border = BorderStyle { shadow, ..border };
      assert!(paint(
        page,
        frame,
        ParagraphBordersModel {
          top: Some(border),
          left: Some(border),
          ..Default::default()
        },
      ));
    }
    assert_eq!(pages[0].items.len(), pages[1].items.len());
    for (a, b) in pages[0].items.iter().zip(&pages[1].items) {
      let (PageItem::Fill(a), PageItem::Fill(b)) = (a, b) else {
        panic!("native border bands")
      };
      assert_eq!(
        (a.x_pt, a.y_pt, a.width_pt, a.height_pt, a.paint),
        (b.x_pt, b.y_pt, b.width_pt, b.height_pt, b.paint)
      );
    }
    let mut page = empty_page(setup, 0);
    assert!(!paint(
      &mut page,
      frame,
      ParagraphBordersModel {
        top: Some(BorderStyle {
          shadow: true,
          ..border
        }),
        right: Some(border),
        ..Default::default()
      },
    ));
    assert!(page.items.is_empty());
  }

  #[test]
  fn native_paragraph_corners_interleave_neighbor_faces() {
    let mut page = empty_page(
      PageSetup {
        width_pt: 612.0,
        height_pt: 792.0,
        ..Default::default()
      },
      0,
    );
    let device = wordprocessing_table_device::page_coordinates(612.0, 792.0).unwrap();
    let h = Bands::from_border(
      Some(border(w::BorderValues::ThreeDEmboss, 24)),
      false,
      false,
    )
    .unwrap();
    let v = Bands::from_border(
      Some(border(w::BorderValues::ThreeDEngrave, 24)),
      false,
      false,
    )
    .unwrap();
    Painter {
      page: &mut page,
      device,
    }
    .corner(h, v, (506, 601, 555, 650), false, false);
    let expected = [
      ((506, 601, 12, 49), 0),
      ((506, 601, 49, 12), 192),
      ((518, 613, 25, 37), 96),
      ((518, 613, 37, 25), 96),
      ((543, 638, 12, 12), 192),
      ((543, 638, 12, 12), 0),
    ];
    assert_eq!(page.items.len(), expected.len());
    for (item, (rect, shade)) in page.items.iter().zip(expected) {
      let PageItem::Fill(fill) = item else {
        panic!("brush rectangle")
      };
      let (x, y, width, height) = device.map_device_rectangle(rect);
      assert_eq!(
        (fill.x_pt, fill.y_pt, fill.width_pt, fill.height_pt),
        (x, y, width, height)
      );
      assert_eq!(
        fill.paint,
        ShadingPaint::Solid(RgbColor {
          r: shade,
          g: shade,
          b: shade
        })
      );
    }
  }

  #[test]
  fn horizontal_only_paragraph_pattern_uses_the_same_printer_band() {
    let mut page = empty_page(
      PageSetup {
        width_pt: 612.1,
        height_pt: 792.1,
        ..Default::default()
      },
      0,
    );
    let rule = border(w::BorderValues::Dotted, 4);
    assert!(paint(
      &mut page,
      (56.7, 256.36, 555.4, 270.58),
      ParagraphBordersModel {
        top: Some(rule),
        bottom: Some(rule),
        ..Default::default()
      }
    ));
    assert_eq!(page.items.len(), 2);
    for item in &page.items {
      let PageItem::Line(line) = item else {
        panic!("dotted line")
      };
      assert_eq!(line.dash_pattern, BorderDashPattern::Dotted);
      assert!((line.width_pt - 0.48).abs() < 0.001);
      assert!((line.x1_pt - 55.2).abs() < 0.001, "{line:?}");
      assert!((line.x2_pt - 556.92).abs() < 0.001, "{line:?}");
    }
  }

  #[test]
  fn unequal_paragraph_joins_belong_to_horizontal_band_and_other_families_fall_back() {
    let mut page = empty_page(
      PageSetup {
        width_pt: 612.0,
        height_pt: 792.0,
        ..Default::default()
      },
      0,
    );
    let device = wordprocessing_table_device::page_coordinates(612.0, 792.0).unwrap();
    let h =
      Bands::from_border(Some(border(w::BorderValues::ThreeDEmboss, 6)), false, false).unwrap();
    let v = Bands::from_border(
      Some(border(w::BorderValues::ThreeDEngrave, 24)),
      false,
      false,
    )
    .unwrap();
    Painter {
      page: &mut page,
      device,
    }
    .corner(h, v, (506, 601, 555, 619), false, false);
    assert_eq!(page.items.len(), 3);
    for (item, shade) in page.items.iter().zip([192, 96, 0]) {
      let PageItem::Fill(fill) = item else {
        panic!("horizontal brush")
      };
      assert_eq!(
        fill.paint,
        ShadingPaint::Solid(RgbColor {
          r: shade,
          g: shade,
          b: shade
        })
      );
    }
    let count = page.items.len();
    assert!(!paint(
      &mut page,
      (72.0, 79.0, 540.0, 95.0),
      ParagraphBordersModel {
        top: Some(border(w::BorderValues::Wave, 24)),
        ..Default::default()
      }
    ));
    assert_eq!(page.items.len(), count);
  }
}
