//! A DrawingML table has one painted border per shared grid edge.
//! Record each merge origin on the underlying grid before joining equal lines.
use super::*;
use common::DisplayItem;
use std::{collections::BTreeMap, ops::Range};

pub(super) struct GridBorders {
  row_count: usize,
  horizontal: Edges,
  vertical: Edges,
}

type Edges = BTreeMap<(usize, usize), Edge>;

// PowerPoint applies the table regions to the grid in this order. An
// edge can belong to two adjacent bands, even when one declares noFill.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Layer {
  Automatic,
  Whole,
  Band1Horizontal,
  Band2Horizontal,
  Band1Vertical,
  Band2Vertical,
  LastColumn,
  FirstColumn,
  LastRow,
  FirstRow,
  Corner,
  Direct,
}

struct StyledLine {
  line: LineProperties,
  layer: Layer,
}

#[derive(Default)]
pub(super) struct StyledBorders {
  left: Option<StyledLine>,
  right: Option<StyledLine>,
  top: Option<StyledLine>,
  bottom: Option<StyledLine>,
  pub(super) top_left_to_bottom_right: Option<LineProperties>,
  pub(super) bottom_left_to_top_right: Option<LineProperties>,
}

fn table_style_border_line(
  context: PptxLoweringContext<'_>,
  direct: &Option<LineProperties>,
  reference: &Option<super::super::drawingml::shape::ShapeStyleReference>,
) -> Option<LineProperties> {
  direct.clone().or_else(|| {
    reference.as_ref().and_then(|reference| {
      slide_theme(context.import, context.slide)?
        .format_scheme
        .get_line_style(reference.index)
        .cloned()
        .map(|line| line.with_placeholder_color(reference.placeholder_color.clone()))
    })
  })
}

impl StyledBorders {
  pub(super) fn merge(&mut self, context: PptxLoweringContext<'_>, region: TableStyleRegion<'_>) {
    let source = &region.part.borders;
    let edges = region.edges;
    let layer = region.layer;
    if edges.left
      && let Some(line) = table_style_border_line(context, &source.left, &source.left_reference)
    {
      self.left = Some(StyledLine { line, layer });
    }
    if edges.right
      && let Some(line) = table_style_border_line(context, &source.right, &source.right_reference)
    {
      self.right = Some(StyledLine { line, layer });
    }
    if edges.top
      && let Some(line) = table_style_border_line(context, &source.top, &source.top_reference)
    {
      self.top = Some(StyledLine { line, layer });
    }
    if edges.bottom
      && let Some(line) = table_style_border_line(context, &source.bottom, &source.bottom_reference)
    {
      self.bottom = Some(StyledLine { line, layer });
    }
    if let Some(line) = table_style_border_line(
      context,
      &source.inside_horizontal,
      &source.inside_horizontal_reference,
    ) {
      if !edges.top {
        self.top = Some(StyledLine {
          line: line.clone(),
          layer,
        });
      }
      if !edges.bottom {
        self.bottom = Some(StyledLine { line, layer });
      }
    }
    if let Some(line) = table_style_border_line(
      context,
      &source.inside_vertical,
      &source.inside_vertical_reference,
    ) {
      if !edges.left {
        self.left = Some(StyledLine {
          line: line.clone(),
          layer,
        });
      }
      if !edges.right {
        self.right = Some(StyledLine { line, layer });
      }
    }
    if let Some(line) = table_style_border_line(
      context,
      &source.top_left_to_bottom_right,
      &source.top_left_to_bottom_right_reference,
    ) {
      self.top_left_to_bottom_right = Some(line);
    }
    if let Some(line) = table_style_border_line(
      context,
      &source.bottom_left_to_top_right,
      &source.bottom_left_to_top_right_reference,
    ) {
      self.bottom_left_to_top_right = Some(line);
    }
  }
}

struct Edge {
  line: LineProperties,
  layer: Layer,
  extended: bool,
}

pub(super) fn default_edge(automatic: bool) -> LineProperties {
  LineProperties {
    fill: if automatic {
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
  pub(super) fn new(row_count: usize) -> Self {
    Self {
      row_count,
      horizontal: Edges::new(),
      vertical: Edges::new(),
    }
  }

  pub(super) fn cell(
    &mut self,
    rows: Range<usize>,
    cols: Range<usize>,
    right_to_left: bool,
    direct: &TableCellBorders,
    style: Option<&StyledBorders>,
    default: &LineProperties,
  ) {
    let (origin, left, right) = if right_to_left {
      (cols.end - 1, cols.end, cols.start)
    } else {
      (cols.start, cols.start, cols.end)
    };
    for (boundary, direct, styled) in [
      (
        rows.start,
        direct.top.as_ref(),
        style.and_then(|s| s.top.as_ref()),
      ),
      (
        rows.end,
        direct.bottom.as_ref(),
        style.and_then(|s| s.bottom.as_ref()),
      ),
    ] {
      let perimeter = boundary == 0 || boundary == self.row_count;
      for col in cols.clone() {
        // The origin supplies its direct border across the table perimeter.
        // At a shared row boundary it supplies only its own grid column.
        let extended = col != origin;
        let direct = direct.filter(|_| perimeter || !extended);
        record(
          &mut self.horizontal,
          (boundary, col),
          direct,
          styled,
          default,
          extended,
        );
      }
    }
    for (boundary, direct, styled) in [
      (
        left,
        direct.left.as_ref(),
        style.and_then(|s| s.left.as_ref()),
      ),
      (
        right,
        direct.right.as_ref(),
        style.and_then(|s| s.right.as_ref()),
      ),
    ] {
      for row in rows.clone() {
        record(
          &mut self.vertical,
          (boundary, row),
          direct,
          styled,
          default,
          false,
        );
      }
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
  key: (usize, usize),
  direct: Option<&LineProperties>,
  styled: Option<&StyledLine>,
  default: &LineProperties,
  extended: bool,
) {
  use std::collections::btree_map::Entry;

  // Direct formatting belongs to the earlier logical origin. A covered
  // merge column has no such origin, so the neighbor can supply it.
  let entry = edges.entry(key);
  let owns_direct = match &entry {
    Entry::Vacant(_) => true,
    Entry::Occupied(slot) => slot.get().extended,
  };
  let (line, layer) = if let Some(line) = direct.filter(|_| owns_direct) {
    (line, Layer::Direct)
  } else if let Some(style) = styled {
    (&style.line, style.layer)
  } else {
    (default, Layer::Automatic)
  };
  let candidate = || Edge {
    line: line.clone(),
    layer,
    extended,
  };
  entry
    .and_modify(|edge| {
      if layer > edge.layer {
        *edge = candidate();
      }
    })
    .or_insert_with(candidate);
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
    // Both segments end at the same coordinate. Equal pens meet on
    // the grid, otherwise the heavier pen owns the whole intersection.
    let visible = |edge: &Edge| {
      !matches!(
        edge.line.fill,
        LineFill::None | LineFill::Unspecified | LineFill::Solid(None)
      )
    };
    let outset = |position, neighbor: Option<usize>| {
      let adjacent = neighbor
        .and_then(|index| edges.get(&(boundary, index)))
        .filter(|edge| visible(edge));
      let crossing = [Some(boundary), boundary.checked_sub(1)]
        .into_iter()
        .flatten()
        .filter_map(|index| perpendicular.get(&(position, index)))
        .filter(|edge| visible(edge))
        .map(|edge| line_width_points(&edge.line) * 0.5)
        .fold(0.0, f32::max);
      let Some(adjacent) = adjacent else {
        return crossing;
      };
      match line_width_points(line).total_cmp(&line_width_points(&adjacent.line)) {
        std::cmp::Ordering::Less => -crossing,
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => crossing,
      }
    };
    paint(
      boundaries[boundary],
      positions[start] - outset(start, start.checked_sub(1)),
      positions[end] + outset(end, Some(end)),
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
      if let Some(line) = powerpoint_line_surface_bounds(single, frame) {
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

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn adjacent_bands_share_the_higher_priority_pen_even_for_no_fill() {
    let mut edges = Edges::new();
    let automatic = default_edge(true);
    let first = StyledLine {
      line: automatic.clone(),
      layer: Layer::Band1Horizontal,
    };
    let second = StyledLine {
      line: default_edge(false),
      layer: Layer::Band2Horizontal,
    };
    for (col, pair) in [[&first, &second], [&second, &first]]
      .into_iter()
      .enumerate()
    {
      for style in pair {
        record(&mut edges, (1, col), None, Some(style), &automatic, false);
      }
      assert_eq!(edges[&(1, col)].line, second.line);
    }
  }

  #[test]
  fn a_direct_top_edge_can_override_only_the_continuation_of_a_merged_header() {
    let mut grid = GridBorders::new(2);
    let automatic = default_edge(true);
    let header = StyledBorders {
      bottom: Some(StyledLine {
        line: automatic.clone(),
        layer: Layer::FirstRow,
      }),
      ..Default::default()
    };
    grid.cell(
      0..1,
      0..2,
      false,
      &TableCellBorders::default(),
      Some(&header),
      &automatic,
    );
    let body = TableCellBorders {
      top: Some(default_edge(false)),
      ..Default::default()
    };
    for col in 0..2 {
      grid.cell(1..2, col..col + 1, false, &body, None, &automatic);
    }
    assert_eq!(grid.horizontal[&(1, 0)].line, automatic);
    assert_eq!(grid.horizontal[&(1, 1)].line, body.top.unwrap());
  }
}
