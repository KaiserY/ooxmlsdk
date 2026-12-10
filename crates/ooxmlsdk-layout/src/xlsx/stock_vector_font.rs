use std::sync::Arc;

use ooxmlsdk_fonts::WindowsVectorFont;

use crate::model::TextStyle;
use crate::units::quantize_points_to_office_print_grid;

use super::worksheet::PrinterFontVerticalMetrics;

/// Windows supplies Roman, Modern and Script as OEM stroke fonts. They have
/// no SFNT outlines to shape, but their device metrics still drive Excel's
/// cell sizing and General precision. The advances cover printable ASCII,
/// which uses the same byte codes across the Windows OEM code pages.
pub(super) struct StockVectorFont {
  widths: [u8; 95],
  cell_height: u8,
}

impl StockVectorFont {
  pub(super) fn for_style(style: &TextStyle) -> Option<&'static Self> {
    let font = WindowsVectorFont::from_family(style.font_family.as_deref()?, style.font_charset)?;
    Some(match font {
      WindowsVectorFont::Roman => &ROMAN,
      WindowsVectorFont::Modern => &MODERN,
      WindowsVectorFont::Script => &SCRIPT,
    })
  }

  fn advance_pt(&self, byte: u8, size_pt: f32) -> Option<f32> {
    let width = self.widths.get(usize::from(byte.checked_sub(b' ')?))?;
    // The Windows FNT resources have four units of internal leading and
    // resolutions of 3 horizontally and 2 vertically.
    Some(f32::from(*width) * size_pt * 2.0 / (3.0 * self.vertical_em()))
  }

  pub(super) fn width_pt(&self, text: &str, size_pt: f32) -> Option<f32> {
    text
      .bytes()
      .map(|byte| self.advance_pt(byte, size_pt))
      .sum()
  }

  pub(super) fn printer_advance_pt(&self, byte: u8, size_pt: f32) -> Option<f32> {
    self
      .advance_pt(byte, size_pt)
      .map(quantize_points_to_office_print_grid)
  }

  pub(super) fn printer_advances_pt(&self, text: &str, size_pt: f32) -> Option<Arc<[f32]>> {
    text
      .bytes()
      .map(|byte| self.printer_advance_pt(byte, size_pt))
      .collect::<Option<Vec<_>>>()
      .map(Arc::from)
  }

  pub(super) fn printer_metrics(&self, ppem: u16) -> PrinterFontVerticalMetrics {
    let scale = f32::from(ppem) / self.vertical_em();
    PrinterFontVerticalMetrics {
      ascent_px: (25.0 * scale).round(),
      descent_px: (f32::from(self.cell_height - 25) * scale).round(),
      external_leading_px: (2.0 * scale).round(),
    }
  }

  fn vertical_em(&self) -> f32 {
    f32::from(self.cell_height - 4)
  }
}

const ROMAN: StockVectorFont = StockVectorFont {
  cell_height: 32,
  widths: [
    16, 10, 16, 21, 20, 24, 25, 10, 14, 14, 16, 26, 10, 26, 10, 22, 20, 20, 20, 20, 20, 20, 20, 20,
    20, 20, 10, 10, 24, 26, 24, 18, 27, 20, 22, 21, 22, 21, 20, 23, 24, 11, 15, 22, 18, 25, 23, 22,
    22, 22, 22, 20, 19, 24, 20, 24, 20, 21, 20, 14, 14, 14, 22, 20, 10, 20, 21, 19, 21, 19, 13, 19,
    22, 11, 11, 21, 11, 33, 22, 20, 21, 20, 17, 17, 15, 22, 18, 24, 20, 19, 18, 14, 8, 14, 24,
  ],
};

const MODERN: StockVectorFont = StockVectorFont {
  cell_height: 32,
  widths: [
    16, 10, 16, 21, 20, 24, 26, 10, 14, 14, 16, 26, 10, 26, 10, 22, 20, 20, 20, 20, 20, 20, 20, 20,
    20, 20, 10, 10, 24, 26, 24, 18, 27, 18, 21, 21, 21, 19, 18, 21, 22, 8, 16, 21, 17, 24, 22, 22,
    21, 22, 21, 20, 16, 22, 18, 24, 20, 18, 20, 14, 14, 14, 22, 14, 10, 19, 19, 18, 19, 18, 12, 19,
    19, 8, 10, 17, 8, 30, 19, 19, 19, 19, 13, 17, 12, 19, 16, 22, 17, 16, 17, 14, 8, 14, 24,
  ],
};

const SCRIPT: StockVectorFont = StockVectorFont {
  cell_height: 37,
  widths: [
    16, 10, 16, 21, 20, 24, 26, 10, 14, 14, 16, 26, 10, 26, 10, 22, 20, 20, 20, 20, 20, 20, 20, 20,
    20, 20, 10, 10, 24, 26, 24, 18, 27, 20, 23, 20, 23, 20, 20, 23, 24, 17, 15, 24, 19, 33, 24, 21,
    25, 22, 25, 20, 19, 24, 23, 28, 24, 23, 21, 14, 14, 14, 22, 16, 11, 16, 14, 11, 16, 10, 8, 15,
    15, 7, 7, 14, 8, 25, 18, 14, 15, 15, 13, 11, 9, 15, 15, 21, 16, 15, 14, 14, 8, 14, 24,
  ],
};
