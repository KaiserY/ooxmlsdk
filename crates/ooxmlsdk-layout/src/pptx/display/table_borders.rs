//! A DrawingML table has one painted border per shared grid edge.
//! Record each merge origin on the underlying grid before joining equal lines.
use super::*;
use common::DisplayItem;
use std::{collections::BTreeMap, ops::Range};

#[derive(Default)]
pub(super) struct GridBorders {
  horizontal: Edges,
  vertical: Edges,
}

type Edges = BTreeMap<(usize, usize), Edge>;

struct Edge {
  line: LineProperties,
  extended: bool,
}

pub(super) fn default_edge(unstyled: bool) -> LineProperties {
  LineProperties {
    fill: if unstyled {
      LineFill::Solid(Some(diagram_rgb_color(RgbColor::default(), 1.0)))
    } else {
      LineFill::None
    },
    width_emu: Some(12_700),
    placeholder_color: None,
    source_outline: None,
  }
}

impl GridBorders {
  pub(super) fn cell(
    &mut self,
    rows: Range<usize>,
    cols: Range<usize>,
    borders: &TableCellBorders,
  ) {
    for col in cols.clone() {
      // PowerPoint extends the merge origin's border over its perimeter.
      // Beyond its own column that extension defers to a neighboring origin.
      // Direct formatting in covered tc records does not paint an edge.
      let extended = col != cols.start;
      record(
        &mut self.horizontal,
        rows.start,
        col,
        &borders.top,
        extended,
      );
      record(
        &mut self.horizontal,
        rows.end,
        col,
        &borders.bottom,
        extended,
      );
    }
    for row in rows {
      record(&mut self.vertical, cols.start, row, &borders.left, false);
      record(&mut self.vertical, cols.end, row, &borders.right, false);
    }
  }

  pub(super) fn paint(
    self,
    context: PptxLoweringContext<'_>,
    xs: &[f32],
    ys: &[f32],
    items: &mut Vec<PageItem>,
  ) {
    paint_axis(
      &self.vertical,
      &self.horizontal,
      xs,
      ys,
      |x, y0, y1, line| push_table_border_line(context, Some(line), x, y0, x, y1, items),
    );
    paint_axis(
      &self.horizontal,
      &self.vertical,
      ys,
      xs,
      |y, x0, x1, line| push_table_border_line(context, Some(line), x0, y, x1, y, items),
    );
  }
}

fn record(
  edges: &mut Edges,
  boundary: usize,
  index: usize,
  border: &Option<LineProperties>,
  extended: bool,
) {
  let Some(line) = border else { return };
  let new_edge = || Edge {
    line: line.clone(),
    extended,
  };
  // Among declarations of equal priority the upper/left origin paints first,
  // including an explicit noFill.
  edges
    .entry((boundary, index))
    .and_modify(|edge| {
      if edge.extended && !extended {
        *edge = new_edge();
      }
    })
    .or_insert_with(new_edge);
}

fn paint_axis(
  edges: &Edges,
  perpendicular: &Edges,
  boundaries: &[f32],
  positions: &[f32],
  mut paint: impl FnMut(f32, f32, f32, &LineProperties),
) {
  let mut segments = edges
    .iter()
    .map(|(&position, edge)| (position, &edge.line))
    .peekable();
  while let Some(((boundary, start), line)) = segments.next() {
    let mut end = start + 1;
    while segments
      .next_if(|((b, i), l)| *b == boundary && *i == end && *l == line)
      .is_some()
    {
      end += 1;
    }
    // A grid segment starts and stops at the outside of the pen that it
    // meets. On a T junction either adjacent segment may supply that pen.
    let outset = |position| {
      [Some(boundary), boundary.checked_sub(1)]
        .into_iter()
        .flatten()
        .filter_map(|index| perpendicular.get(&(position, index)))
        .filter(|edge| {
          !matches!(
            edge.line.fill,
            LineFill::None | LineFill::Unspecified | LineFill::Solid(None)
          )
        })
        .map(|edge| line_width_points(&edge.line) * 0.5)
        .fold(0.0, f32::max)
    };
    paint(
      boundaries[boundary],
      positions[start] - outset(start),
      positions[end] + outset(end),
      line,
    );
  }
}

/// Enclose the actual table paint before the fixed-output shadow samples it.
/// Each line retains the same conservative end cap as a standalone line.
pub(super) fn shadow_bounds(
  items: &[DisplayItem<'_>],
  frame: common::Rect,
) -> Option<common::drawingml_image_effects::EffectOutputBounds> {
  use common::drawingml_image_effects::EffectOutputBounds;

  let origin = frame.origin;
  items
    .iter()
    .filter_map(|item| {
      let single = std::slice::from_ref(item);
      if let Some(line) = powerpoint_line_shadow_surface_bounds(single, frame) {
        return Some(line);
      }
      let mut bounds = common::drawingml_stroke::display_items_stroke_bounds(single);
      let fill = match item {
        DisplayItem::Path(path) if !matches!(path.fill, common::Fill::None) => Some(path.bounds),
        DisplayItem::Rect(rect) if !matches!(rect.fill, common::Fill::None) => Some(rect.bounds),
        DisplayItem::Image(image) if image.clip_path.is_empty() => Some(image.bounds),
        DisplayItem::Image(image) => {
          let path = kurbo::BezPath::from_vec(common::drawingml_geometry::mapped_path_elements(
            &image.clip_path,
            |point| kurbo::Point::new(f64::from(point.x.0), f64::from(point.y.0)),
          ));
          let left = f64::from(image.bounds.origin.x.0);
          let top = f64::from(image.bounds.origin.y.0);
          let frame = KurboRect::new(
            left,
            top,
            left + f64::from(image.bounds.size.width.0),
            top + f64::from(image.bounds.size.height.0),
          );
          let painted = kurbo::Shape::bounding_box(&path).intersect(frame);
          (!painted.is_zero_area()).then(|| {
            common_rect(
              painted.x0 as f32,
              painted.y0 as f32,
              painted.width() as f32,
              painted.height() as f32,
            )
          })
        }
        _ => None,
      };
      if let Some(fill) = fill {
        bounds = common::drawingml_stroke::union_optional_rect(bounds, Some(fill));
      }
      let bounds = bounds?;
      Some(EffectOutputBounds {
        left_pt: bounds.origin.x.0 - origin.x.0,
        top_pt: bounds.origin.y.0 - origin.y.0,
        right_pt: bounds.origin.x.0 - origin.x.0 + bounds.size.width.0,
        bottom_pt: bounds.origin.y.0 - origin.y.0 + bounds.size.height.0,
      })
    })
    .reduce(|a, b| EffectOutputBounds {
      left_pt: a.left_pt.min(b.left_pt),
      top_pt: a.top_pt.min(b.top_pt),
      right_pt: a.right_pt.max(b.right_pt),
      bottom_pt: a.bottom_pt.max(b.bottom_pt),
    })
}
