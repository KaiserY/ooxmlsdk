//! Worksheet Forms list boxes print as a single raster, including the labels.
use super::*;
use crate::common::drawingml_shape_raster as raster;
use crate::xlsx::drawing::ListBoxModel;

// The Forms font follows the Office UI. Excel prints the same em through
// sheet zoom and print/screen resampling, independent of the Normal style.
fn label_style(language: &str) -> TextStyle {
  let (family, points) = match language {
    "zh-CN" => ("Microsoft YaHei UI", 9.0),
    "zh-TW" => ("Microsoft JhengHei UI", 9.0),
    "ja-JP" => ("Meiryo UI", 9.0),
    "ko-KR" => ("Malgun Gothic", 9.0),
    _ => ("Segoe UI", 8.0),
  };
  TextStyle {
    font_family: Some(family.into()),
    font_size_pt: crate::xlsx::text::fixed_output_font_size_pt(points, 1.0),
    use_windows_font_metrics: true,
    ..Default::default()
  }
}

// Excel realizes Forms controls on a 600 dpi grid. The reserved strip
// stays fixed, but the scrollbar buttons follow print zoom. Varying
// FtSbs.dxScroll from 0 to 40 leaves the printed size unchanged.
const SCROLLBAR: u32 = 122;
const FRAME: u32 = 8;
const INSET: u32 = 2;

fn slot_boundary(height: u32, slots: u32, index: u32) -> u32 {
  let inset = INSET.min(height / 2);
  let inner = height - 2 * inset;
  inset + ((u64::from(inner) * u64::from(index) + u64::from(slots / 2)) / u64::from(slots)) as u32
}

struct Scrollbar {
  left: u32,
  side: u32,
  height: u32,
  thumb: Option<std::ops::Range<u32>>,
}

impl Scrollbar {
  fn new(
    list: &ListBoxModel,
    geometry: FixedOutputControlGeometry,
    scale: f32,
    slots: u32,
  ) -> Self {
    let height = geometry.painter_height_px;
    let extra = height - geometry.source_height_px;
    let side = list
      .scroll_limit
      .map_or(0, |_| (SCROLLBAR as f32 * scale).round() as u32);
    let left = (geometry.source_width_px + extra).saturating_sub(side);
    let track = height.saturating_sub(side * 2);
    let thumb = list.scroll_limit.filter(|&limit| limit > 0).map(|limit| {
      // FtSbs.imax is the last scroll position. Its page increment
      // covers the remaining items, including a partially filled page.
      let total = u64::from(slots) + u64::from(limit);
      let position = |i: u32| side + (u64::from(track) * u64::from(i) / total) as u32;
      let first = (list.first as u32).min(u32::from(limit));
      position(first)..position(first + slots)
    });
    Self {
      left,
      side,
      height,
      thumb,
    }
  }

  fn gray(&self, x: u32, y: u32) -> u8 {
    if y < self.side || self.height - y <= self.side {
      return 240;
    }
    let last = x + 1 == self.left + self.side;
    let Some(thumb) = &self.thumb else {
      return if last { 102 } else { 255 };
    };
    let edge = thumb.end.saturating_sub(INSET);
    if y == edge + FRAME {
      0
    } else if (edge..edge + FRAME).contains(&y) {
      if last { 0 } else { 160 }
    } else if !thumb.contains(&y) {
      if last { 102 } else { 200 }
    } else if last {
      80
    } else if y == thumb.start + 1 || x == self.left + 1 {
      255
    } else {
      240
    }
  }
}

// Forms draws the label into an opaque, clipped row. Rasterize only
// that strip so descenders never leak into the following selection.
fn label_mask(
  text: String,
  mut style: TextStyle,
  x: f32,
  width: u32,
  height: u32,
  metrics: &mut TextMetrics,
) -> Option<image::RgbaImage> {
  let dot = XLSX_GRID_DOT_PT;
  style.semantic_character_advances_pt =
    metrics.excel_unrotated_character_advances_pt(&text, &style);
  let mut label = common_display_item(plain_text_item(
    x,
    (height + 1) as f32 * dot,
    text,
    style,
    height as f32 * dot,
  ));
  if let common::DisplayItem::Text(run) = &mut label {
    run.origin_is_baseline = true;
  }
  let mapping = raster::PageToRasterMapping {
    width_px: width,
    height_px: height,
    scale_x: 1.0 / dot,
    scale_y: 1.0 / dot,
    translate_x: 0.0,
    translate_y: 0.0,
    text_hinting: Some((raster::RasterTextHinting::GdiDeviceAdvances, 1.0 / dot)),
  };
  raster::rasterize_vector_items_at_mapping(
    &[label],
    mapping,
    raster::RasterPrimitiveAntialiasing::PerPrimitive,
  )
}

// Approximate the RGB subpixel coverage of the printer bitmap before
// downsampling. Each color channel samples one third of a dot apart.
fn label_pixel(row: &[u8], x: usize) -> [u8; 4] {
  let ink = row[x];
  let neighbor = |value| 255 - ((2 * u16::from(ink) + u16::from(value) + 1) / 3) as u8;
  [
    neighbor(row[x - 1]),
    255 - ink,
    neighbor(row.get(x + 1).copied().unwrap_or(0)),
    255,
  ]
}

pub(super) fn snapshot(
  import: &ExcelImport,
  list: &ListBoxModel,
  geometry: FixedOutputControlGeometry,
  layout: DrawingAreaRenderLayout,
) -> Option<Bytes> {
  let width = geometry.source_width_px;
  let height = geometry.source_height_px;
  if width == 0 || height == 0 || !raster::fixed_output_effect_raster_size_fits(width, height) {
    return None;
  }
  let output = vml_printer_control_half_open_output_size(geometry, layout.raster_dpi);
  let dot = XLSX_GRID_DOT_PT;
  let extent = |px: u16| (f32::from(px) * units::POINTS_PER_CSS_PIXEL / dot).round() as u32;
  // The saved FtSbs page size divides the available height into whole
  // slots. Resizing the control in Excel can change it even at the same
  // height. Zoom scales the resulting bitmap and leaves the slots intact.
  let slots = if list.visible == 0 {
    (height / extent(14)).max(1) as usize
  } else {
    list.visible.min(height as usize)
  };
  let rail = Scrollbar::new(list, geometry, layout.zoom_scale, slots as u32);
  let right = if rail.side == 0 {
    width
  } else {
    width.saturating_sub(SCROLLBAR + 1)
  };
  let source = list.source.and_then(|(index, range)| {
    let sheet = import.sheets.iter().find(|s| s.workbook_index == index)?;
    Some((sheet, range))
  });
  let style = label_style(import.styles.output_ui_language());
  let mut ink = vec![0u8; width as usize * height as usize];
  let mut highlights = vec![None; height as usize];
  let mut filled = false;
  let mut metrics = TextMetrics::new();
  for slot in 0..slots {
    let i = list.first + slot;
    let text = if let Some((sheet, range)) = source {
      let row = range.start.row + i as u32;
      if row > range.end.row {
        break;
      }
      sheet
        .cell_at(CellAddress {
          row,
          col: range.start.col,
        })
        .map(|cell| cell.number_formatted_text(&import.styles).into_owned())
        .unwrap_or_default()
    } else if let Some(line) = list.lines.get(i) {
      line.clone()
    } else {
      break;
    };
    // The frame occupies two dots at either end. Rounding the cumulative
    // row boundary distributes the remaining dots across all slots.
    let boundary = |i| slot_boundary(geometry.painter_height_px, slots as u32, i);
    let top = boundary(slot as u32);
    let bottom = boundary(slot as u32 + 1);
    filled = slot + 1 == slots;
    let x = (extent(2) + 1) as f32 * dot;
    if list.selected.binary_search(&i).is_ok() {
      let end = ((x + metrics.measure_text(&text, &style)) / dot).ceil() as u32;
      for y in top..bottom.min(height) {
        highlights[y as usize] = Some((end, y - top < FRAME || bottom - y <= FRAME));
      }
    }
    if !text.is_empty() && top < bottom && right > 0 {
      let label = label_mask(text, style.clone(), x, right, bottom - top, &mut metrics)?;
      for (row, target) in label
        .rows()
        .zip(ink.chunks_exact_mut(width as usize).skip(top as usize))
      {
        for (pixel, target) in row.zip(target) {
          *target = pixel[3];
        }
      }
    }
  }
  let gray = |value| [value, value, value, 255];
  let paint = |x: u32, y: u32| {
    if x >= rail.left {
      return gray(rail.gray(x, y));
    }
    if x >= right {
      // The gap between the list and the scrollbar is transparent except
      // where the two horizontal frame bands cross it.
      let frame = y < FRAME || geometry.painter_height_px - y <= FRAME;
      return [0, 0, 0, if frame { 255 } else { 0 }];
    }
    if x == 0
      || y < INSET
      || geometry.painter_height_px - y <= 1 + u32::from(filled)
      || (rail.side == 0 && x + 1 == right)
    {
      return gray(if list.flat { 0 } else { 128 });
    }
    if !list.flat && (x == 1 || y == 2 || y + 1 == height) {
      return gray(160);
    }
    // Excel outlines the selected row and paints an opaque text run on top.
    if let Some((after, edge)) = highlights[y as usize]
      && (x <= FRAME || right - x <= FRAME || x >= after && edge)
    {
      return gray(0);
    }
    let offset = y as usize * width as usize;
    label_pixel(&ink[offset..offset + width as usize], x as usize)
  };
  encode_vml_control_snapshot_png(sample_control_bitmap(
    (width, height),
    output,
    paint,
    |[r, g, b, a]| {
      if a == 255 {
        image::Rgba([r, g, b, a])
      } else {
        // Only the gap between the frame and scrollbar has transparency.
        ControlBitmapAlpha::BlackMatte.pixel([g, a])
      }
    },
  )?)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn list_slots_share_the_inner_height_with_rounded_boundaries() {
    // Excel printer rows at 100% and the two adjacent control heights.
    for (height, slots, start, end) in [
      (448, 6, 224, 298),
      (437, 5, 262, 348),
      (442, 5, 265, 352),
      (487, 6, 244, 324),
      (563, 7, 242, 321),
    ] {
      assert_eq!(slot_boundary(height, slots, 3), start);
      assert_eq!(slot_boundary(height, slots, 4), end);
    }
  }
}
