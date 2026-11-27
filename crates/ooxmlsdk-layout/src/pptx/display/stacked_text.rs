//! Upright DrawingML WordArt cells. Both orientations progress down a column.
//! The right-to-left variant reverses only the order of the columns.

use crate::fonts::FontStyleRef;
use icu_segmenter::LineSegmenter;
use icu_segmenter::options::{LineBreakOptions, LineBreakWordOption};

use super::{
  GraphemeClusterSegmenter, PageItem, ParagraphDisplayStyle, ParagraphLineSpacing, TextBody,
  TextFrame, TextMetrics, TextStyle, a, assign_drawingml_text_effect_line_anchor,
  is_breakable_wrap_space, pptx_text_baseline_offset, units,
};

const DEVICE_PIXEL_PT: f32 = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;

#[derive(Clone, Copy)]
struct FontCell {
  pitch: f32,
  baseline: f32,
  cross: f32,
  rotated_baseline: f32,
}

impl FontCell {
  fn measure(text: &str, style: &TextStyle, metrics: &mut TextMetrics) -> Self {
    // PowerPoint realizes the OS/2 alignment box, honoring USE_TYPO_METRICS,
    // then rounds ascent and descent separately on the fixed-output device.
    let m = metrics.vertical_metrics_for_text(text, style);
    let ascent = units::quantize_points_to_office_print_grid(m.baseline_offset_pt);
    let descent = units::quantize_points_to_office_print_grid(
      (m.windows_line_height_pt - m.baseline_offset_pt).max(0.0),
    );
    let height = ascent + descent;
    let leading = ((height / DEVICE_PIXEL_PT).round() / 6.0).floor() * DEVICE_PIXEL_PT;
    Self {
      pitch: height + leading,
      cross: m.windows_line_height_pt * (7.0 / 6.0),
      baseline: ascent + leading,
      rotated_baseline: (ascent - descent) * 0.5,
    }
  }
}

struct Cell {
  item: PageItem,
  font: FontCell,
  width: f32,
  advance: f32,
  byte_end: usize,
  blank: bool,
}

impl Cell {
  fn layout_advance(&self) -> f32 {
    (self.advance + self.font.cross - self.font.pitch).max(0.0)
  }
}

struct Column {
  cell_count: usize,
  pitch: f32,
  spacing: f32,
  alignment: a::TextAlignmentTypeValues,
}

pub(super) struct StackedText {
  rtl: bool,
  wrap: bool,
  overflow: Option<a::TextVerticalOverflowValues>,
  cells: Vec<Cell>,
  columns: Vec<Column>,
}

impl StackedText {
  pub(super) fn from_body(body: &TextBody) -> Option<Self> {
    let props = &body.display_properties;
    let rtl = match props.vertical? {
      a::TextVerticalValues::WordArtVertical => false,
      // This generated variant is serialized as wordArtVertRtl.
      a::TextVerticalValues::WordArtLeftToRight => true,
      _ => return None,
    };
    Some(Self {
      rtl,
      wrap: props.word_wrap,
      overflow: props.vertical_overflow,
      cells: Vec::new(),
      columns: Vec::new(),
    })
  }

  pub(super) fn collect_line(
    &mut self,
    items: impl Iterator<Item = PageItem>,
    frame: TextFrame,
    paragraph: &ParagraphDisplayStyle,
    fallback: &TextStyle,
    metrics: &mut TextMetrics,
  ) {
    let start = self.cells.len();
    let mut source = String::new();
    for item in items {
      match item {
        PageItem::Text(mut template) => {
          let text = std::mem::take(&mut template.text);
          let start_byte = source.len();
          source.push_str(&text);
          let style = &template.style;
          let mut natural = (**style).clone();
          natural.character_spacing_pt = 0.0;
          let font = FontCell::measure(&text, style, metrics);
          let edges = GraphemeClusterSegmenter::new()
            .segment_str(&text)
            .collect::<Vec<_>>();
          for (index, edge) in edges.windows(2).enumerate() {
            let grapheme = &text[edge[0]..edge[1]];
            let width = metrics.measure_text(grapheme, &natural);
            let mut advance = font.pitch + style.character_spacing_pt;
            if natural.kerning_enabled()
              && let Some(&next) = edges.get(index + 2)
            {
              // Normal kerning of an upright pair displaces the second cell
              // on the writing axis, while each glyph is centered separately.
              advance += metrics.measure_text(&text[edge[0]..next], &natural)
                - width
                - metrics.measure_text(&text[edge[1]..next], &natural);
            }
            let mut item = template.clone();
            item.text = grapheme.to_owned();
            self.cells.push(Cell {
              item: PageItem::Text(item),
              font,
              width,
              advance: advance.max(0.0),
              byte_end: start_byte + edge[1],
              blank: grapheme.chars().all(is_breakable_wrap_space),
            });
          }
        }
        item => {
          // Bullets and inline math emitted by the paragraph lowerer are
          // image objects and participate as indivisible cells.
          source.push('\u{fffc}');
          let (width, height) = match &item {
            PageItem::Image(image) => (image.width_pt, image.height_pt),
            _ => (0.0, 0.0),
          };
          self.cells.push(Cell {
            item,
            font: FontCell {
              pitch: width,
              baseline: height,
              cross: width,
              rotated_baseline: 0.0,
            },
            width,
            advance: height,
            byte_end: source.len(),
            blank: false,
          });
        }
      }
    }
    // Native threshold sweeps leave one device pixel past the last cell
    // on either writing axis. The first cell still fits an undersized box.
    let available = frame.height_pt - DEVICE_PIXEL_PT;
    let cells = &self.cells[start..];
    let mut ranges = Vec::new();
    if self.wrap && !cells.is_empty() {
      let mut line_start = 0;
      let mut word_start = 0;
      let mut used = 0.0;
      let mut options = LineBreakOptions::default();
      if !paragraph.east_asian_line_break {
        options.word_option = Some(LineBreakWordOption::KeepAll);
      }
      let breaks = LineSegmenter::new_auto(options);
      for byte in breaks.segment_str(&source).skip(1) {
        let Ok(last) = cells.binary_search_by_key(&byte, |c| c.byte_end) else {
          continue;
        };
        let end = last + 1;
        let word = &cells[word_start..end];
        let visible = word.iter().rposition(|c| !c.blank).map_or(0, |i| i + 1);
        let fit: f32 = word[..visible].iter().map(Cell::layout_advance).sum();
        if word_start > line_start && used + fit > available {
          ranges.push(line_start..word_start);
          line_start = word_start;
          used = 0.0;
        }
        for (i, c) in word.iter().enumerate() {
          let index = word_start + i;
          if index > line_start && i < visible && used + c.layout_advance() > available {
            ranges.push(line_start..index);
            line_start = index;
            used = 0.0;
          }
          used += c.layout_advance();
        }
        word_start = end;
      }
      ranges.push(line_start..cells.len());
    } else {
      ranges.push(0..cells.len());
    }
    for range in ranges {
      let pitch = cells[range.clone()]
        .iter()
        .map(|c| c.font.cross)
        .reduce(f32::max)
        .unwrap_or_else(|| FontCell::measure(" ", fallback, metrics).cross);
      let spacing = match paragraph.line_spacing {
        ParagraphLineSpacing::Default => pitch,
        ParagraphLineSpacing::Percent(ratio) => pitch * ratio,
        ParagraphLineSpacing::Points(points) => points,
      };
      self.columns.push(Column {
        cell_count: range.len(),
        pitch,
        spacing,
        alignment: paragraph.alignment,
      });
    }
  }

  pub(super) fn paint(
    self,
    frame: TextFrame,
    anchor: a::TextAnchoringTypeValues,
    compatible_line_spacing: bool,
    metrics: &mut TextMetrics,
    items: &mut Vec<PageItem>,
  ) {
    let clip = matches!(
      self.overflow,
      Some(a::TextVerticalOverflowValues::Clip | a::TextVerticalOverflowValues::Ellipsis)
    );
    let mut span = 0.0;
    let mut count = 0;
    for column in &self.columns {
      if clip && count > 0 && span + column.pitch > frame.width_pt - DEVICE_PIXEL_PT {
        break;
      }
      span += column.spacing;
      count += 1;
    }
    let truncated = count < self.columns.len();
    let slack = frame.width_pt - span;
    let mut across = match anchor {
      a::TextAnchoringTypeValues::Bottom => slack,
      a::TextAnchoringTypeValues::Top => {
        if clip {
          slack.min(0.0)
        } else {
          0.0
        }
      }
      _ => slack / 2.0,
    };
    let mut remaining = self.cells.into_iter();
    for (index, column) in self.columns.into_iter().take(count).enumerate() {
      let center = across + column.pitch * 0.5;
      let x = if self.rtl {
        frame.x_pt + frame.width_pt - center
      } else {
        frame.x_pt + center
      };
      across += column.spacing;
      let column_len = column.cell_count;
      let cells = &remaining.as_slice()[..column_len];
      let ink_end = cells.iter().rposition(|c| !c.blank).map_or(0, |i| i + 1);
      let mut end = cells.len();
      let mut length: f32 = cells[..ink_end].iter().map(Cell::layout_advance).sum();
      let mut mark = None;
      let last_clipped = truncated && index + 1 == count;
      if last_clipped && self.overflow == Some(a::TextVerticalOverflowValues::Ellipsis) {
        if let Some(Cell {
          item: PageItem::Text(template),
          font,
          ..
        }) = cells[..ink_end].last().or_else(|| cells.first())
        {
          let width = metrics.measure_text("…", &template.style);
          if frame.height_pt >= width {
            let mut keep = ink_end;
            while keep > 1 && length + width > frame.height_pt {
              keep -= 1;
              length -= cells[keep].layout_advance();
            }
            if keep < ink_end {
              end = keep;
            }
            mark = Some((template.clone(), *font));
          }
        }
      } else if last_clipped || clip && !self.wrap && length > frame.height_pt {
        end = ink_end;
      }
      let start_y = frame.y_pt
        + match column.alignment {
          a::TextAlignmentTypeValues::Center => (frame.height_pt - length) * 0.5,
          a::TextAlignmentTypeValues::Right => frame.height_pt - length,
          _ => 0.0,
        };
      let mut y = start_y;
      let mut previous_blank = false;
      let first = items.len();
      for (i, mut cell) in remaining.by_ref().take(column_len).enumerate() {
        if i >= end || clip && (!self.wrap || cell.blank) && y - start_y > frame.height_pt {
          continue;
        }
        // PowerPoint advances every blank cell and paints the first space
        // in each contiguous group in its searchable PDF text.
        let skip_blank = cell.blank && previous_blank;
        previous_blank = cell.blank;
        if skip_blank {
          y += cell.advance;
          continue;
        }
        match &mut cell.item {
          PageItem::Text(t) => {
            t.x_pt = x - cell.width / 2.0;
            t.y_pt = y + cell.font.baseline
              - t.style.baseline_shift_pt
              - pptx_text_baseline_offset(t, metrics);
          }
          PageItem::Image(im) => {
            im.x_pt = x - cell.width / 2.0;
            im.y_pt = y;
          }
          _ => {}
        }
        items.push(cell.item);
        y += cell.advance;
      }
      if let Some((mut ellipsis, font)) = mark {
        ellipsis.text = "…".into();
        let origin = (x - font.rotated_baseline, start_y + length);
        // Compose the turned mark with the body rotation about its own pivot.
        // Its origin follows the body and becomes the pivot for the glyph.
        let origin = ellipsis.rotation_center_pt.map_or(origin, |center| {
          super::rotate_point(
            origin.0,
            origin.1,
            center.0,
            center.1,
            ellipsis.style.rotation_deg.to_radians(),
          )
        });
        ellipsis.style.rotation_deg += 90.0;
        ellipsis.x_pt = origin.0;
        ellipsis.y_pt = origin.1 - pptx_text_baseline_offset(&ellipsis, metrics);
        ellipsis.rotation_center_pt = Some(origin);
        items.push(PageItem::Text(ellipsis));
      }
      assign_drawingml_text_effect_line_anchor(
        &mut items[first..],
        metrics,
        compatible_line_spacing,
        None,
      );
    }
  }
}
