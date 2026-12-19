use std::borrow::Cow;

use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;
use ooxmlsdk::schemas::xml::SpaceProcessingModeValues;

use crate::model::TextStyle;
use crate::text_metrics::TextMetrics;
use crate::units;

const XLSX_SCRIPT_FONT_SCALE: f32 = 2.0 / 3.0;
pub(super) const XML_WHITESPACE: [char; 4] = [' ', '\t', '\r', '\n'];
pub(super) const PLAIN_CELL_PRINT_BUFFER_UNITS: usize = 1024;

// DengXian printer cells in Excel's Chinese text converter. Differencing
// the same string with and without each control removes the average-cell
// padding of the PDF mask. GDI realizes the linked faces at different
// sizes, so rounding a single scale factor can shift the entire line.
// Columns are the control box, STX, form feed, DEL and DEL beside a control.
pub(super) fn dengxian_control_advances(em: f32) -> [f32; 5] {
  let dots = match em as u32 {
    58 => [15, 22, 34, 15, 26],
    67 => [18, 25, 39, 17, 31],
    75 => [20, 29, 44, 20, 34],
    83 => [22, 31, 49, 21, 38],
    92 => [25, 35, 54, 24, 43],
    100 => [27, 39, 59, 26, 46],
    108 => [29, 41, 63, 28, 49],
    117 => [32, 45, 70, 30, 54],
    125 => [34, 48, 74, 32, 58],
    133 => [36, 51, 78, 34, 61],
    142 => [38, 54, 84, 37, 65],
    150 => [40, 57, 89, 39, 69],
    167 => [45, 64, 100, 43, 77],
    183 => [49, 70, 109, 47, 84],
    200 => [54, 76, 119, 52, 92],
    233 => [63, 89, 139, 60, 107],
    267 => [72, 102, 159, 69, 123],
    300 => [81, 115, 179, 77, 138],
    _ => return [0.27, 0.382, 0.594, 0.258, 0.46].map(|ratio| (em * ratio).round()),
  };
  dots.map(|v| v as f32)
}

pub(super) fn private_cell(c: char) -> bool {
  matches!(c, '\u{e000}'..='\u{f8ff}')
}

// A simple form feed is a square. Excel resolves the linked face over
// the full run, including controls after the form feed. Punctuation and
// spaces inherit the adjacent character's script.
pub(super) fn dengxian_form_feeds(
  text: &str,
  em: f32,
  normal: f32,
) -> impl FnMut(usize) -> f32 + '_ {
  let mut linked = false;
  let mut controls = false;
  if text.contains('\x0c') {
    for c in text.chars().filter(|&c| c != '\x0c') {
      controls |= c.is_ascii_control();
      linked |= controls || (!c.is_ascii() && !private_cell(c));
    }
  }
  crate::common::fixed_output_device::excel_control_runs(text, 12, move |left, right| {
    if !linked {
      return em;
    }
    let neutral = |c: char| c == ' ' || c.is_ascii_punctuation();
    // A leading neutral span takes its script from the right. Digits
    // are neutral too, unless another control selects complex layout.
    let before = left
      .trim_end_matches(|c: char| neutral(c) || (!controls && c.is_ascii_digit()))
      .chars()
      .next_back();
    // With complex layout, fullwidth digits and numbers with a full
    // stop inherit from the right like ASCII digits. Circled numbers
    // retain their symbol strike.
    let context = before
      .filter(|&c| {
        !controls || !(c.is_ascii_control() || matches!(c, '0'..='9' | '０'..='９' | '⒈'..='⒛'))
      })
      .or_else(|| right.trim_start_matches(neutral).chars().next());
    if context.is_some_and(private_cell) {
      return em;
    }
    // A symbol selects the larger Segoe UI Symbol strike.
    if matches!(
      context,
      Some(
        '\u{2013}'..='\u{2015}'
        | '\u{2018}'..='\u{2019}'
        | '\u{201c}'..='\u{201d}'
        | '\u{2025}'..='\u{2026}'
        | '\u{2030}'
        | '\u{2032}'..='\u{2033}'
        | '\u{2035}'
        | '\u{203b}'
        | '\u{2100}'..='\u{214f}'
        | '\u{2190}'..='\u{25ff}'
        | '\u{2605}'
        | '\u{2606}',
      )
    ) {
      return ((em * 0.76).round() * (1764.0 / 2048.0)).round();
    }
    normal
  })
}

pub(super) struct BitmapFontStrike {
  pub(super) em_px: u16,
  pub(super) digit_width_px: u16,
  pub(super) ascent_px: u16,
  pub(super) descent_px: u16,
}

// Excel measures printer text with outlines (Arial for MS Sans Serif,
// Courier New for Courier), but selects a bitmap strike for the screen
// grid and the em painted into the PDF.
// GDI CreateFont / GetTextMetrics / GetTextExtentPoint32 controls at
// 192 and 600 dpi. Use outlines outside the measured strikes.
pub(super) fn bitmap_font_strike(style: &TextStyle, dpi: f32) -> Option<BitmapFontStrike> {
  let ppem = (style.font_size_pt * dpi / units::POINTS_PER_INCH).round() as u16;
  bitmap_font_strike_for_ppem(style, ppem)
}

pub(super) fn bitmap_font_strike_for_ppem(
  style: &TextStyle,
  ppem: u16,
) -> Option<BitmapFontStrike> {
  if style.italic {
    return None;
  }
  let family = style.font_family.as_deref()?;
  let (em_px, digit_width_px, ascent_px, descent_px) =
    if family.eq_ignore_ascii_case("MS Sans Serif") {
      ms_sans_serif_metrics(ppem)?
    } else if family.eq_ignore_ascii_case("Courier") {
      courier_metrics(ppem)?
    } else {
      return None;
    };
  // GDI synthesizes bold with a one-pixel overhang on every strike.
  Some(BitmapFontStrike {
    em_px,
    digit_width_px: digit_width_px + u16::from(style.bold),
    ascent_px,
    descent_px,
  })
}

fn ms_sans_serif_metrics(ppem: u16) -> Option<(u16, u16, u16, u16)> {
  // The em excludes internal leading. All these strikes have zero external leading.
  Some(match ppem {
    20..=21 => (20, 11, 20, 5),
    22 => (22, 12, 22, 4),
    23 => (23, 13, 23, 6),
    24..=25 => (24, 13, 23, 6),
    26..=29 => (26, 14, 26, 6),
    30..=31 => (30, 17, 29, 7),
    32..=35 => (32, 18, 29, 8),
    36..=38 => (36, 20, 38, 10),
    39 => (39, 21, 39, 9),
    40..=43 => (40, 22, 37, 9),
    44..=45 => (44, 24, 44, 8),
    46..=47 => (46, 26, 46, 12),
    48..=51 => (48, 26, 46, 12),
    52..=53 => (52, 28, 52, 12),
    54 => (54, 30, 57, 15),
    55..=59 => (55, 30, 55, 10),
    60..=63 => (60, 34, 58, 14),
    64 => (64, 36, 58, 16),
    65..=68 => (65, 35, 65, 15),
    69..=71 => (69, 39, 69, 18),
    72..=77 => (72, 39, 69, 18),
    78..=87 => (80, 44, 74, 18),
    88..=91 => (90, 51, 87, 21),
    92..=95 => (92, 52, 92, 24),
    96..=99 => (96, 54, 87, 24),
    100..=107 => (100, 55, 100, 25),
    108..=110 => (108, 50, 114, 30),
    111..=119 => (115, 65, 115, 30),
    _ => return None,
  })
}

fn courier_metrics(ppem: u16) -> Option<(u16, u16, u16, u16)> {
  // Courier has no internal or external leading. At 9.5 pt Excel uses
  // the 25px screen strike but paints the 75px strike with advances from
  // a 79px Courier New outline.
  Some(match ppem {
    1..=15 => (13, 8, 11, 2),
    16..=19 => (16, 9, 13, 3),
    20..=24 => (20, 12, 16, 4),
    25 => (25, 15, 20, 5),
    26..=31 => (26, 16, 22, 4),
    32..=37 => (32, 18, 26, 6),
    38..=39 => (39, 24, 33, 6),
    40..=46 => (40, 24, 32, 8),
    47..=49 => (48, 27, 39, 9),
    50..=51 => (50, 30, 40, 10),
    52..=57 => (52, 32, 44, 8),
    58..=63 => (60, 36, 48, 12),
    64 => (64, 36, 52, 12),
    65..=71 => (65, 40, 55, 10),
    72..=79 => (75, 45, 60, 15),
    80..=90 => (80, 48, 64, 16),
    91..=93 => (91, 40, 77, 14),
    94..=95 => (100, 60, 80, 20),
    96 => (96, 45, 78, 18),
    97..=111 => (100, 60, 80, 20),
    112..=116 => (112, 45, 91, 21),
    117..=118 => (120, 60, 96, 24),
    119 => (125, 75, 100, 25),
    120..=121 => (120, 60, 96, 24),
    122..=139 => (125, 75, 100, 25),
    140..=145 => (140, 60, 112, 28),
    146..=159 => (150, 75, 120, 30),
    160..=168 => (160, 60, 128, 32),
    169..=193 => (175, 75, 140, 35),
    194..=210 => (200, 75, 160, 40),
    _ => return None,
  })
}

pub(super) fn cell_text_rotation_degrees(rotation: u32) -> Option<f32> {
  match rotation {
    1..=90 => Some(-(rotation as f32)),
    91..=180 => Some(rotation as f32 - 90.0),
    _ => None,
  }
}

pub(super) fn unwrapped_cell_text(text: &str) -> Cow<'_, str> {
  if text.contains(['\r', '\n']) {
    Cow::Owned(text.replace(['\r', '\n'], ""))
  } else {
    Cow::Borrowed(text)
  }
}

pub(super) fn plain_cell_print_text(
  text: &str,
  alignment: Option<super::styles::AlignmentRecord>,
) -> Cow<'_, str> {
  if text.len() <= PLAIN_CELL_PRINT_BUFFER_UNITS
    || alignment
      .is_some_and(|alignment| alignment.wrap_text || alignment.text_rotation.unwrap_or(0) != 0)
  {
    return Cow::Borrowed(text);
  }
  let mut units = 0;
  for (offset, character) in text.char_indices() {
    units += character.len_utf16();
    if units > PLAIN_CELL_PRINT_BUFFER_UNITS {
      // The single-line print buffer truncates in UTF-16 units. A
      // terminal half-surrogate has no extractable character in the PDF.
      let prefix = &text[..offset];
      return if prefix.contains(['\r', '\n']) {
        Cow::Owned(prefix.replace(['\r', '\n'], " "))
      } else {
        Cow::Borrowed(prefix)
      };
    }
  }
  Cow::Borrowed(text)
}

pub(super) fn uses_emoji_selector_glyphs(text: &str) -> bool {
  text.contains("\u{fe0f}\u{fe0f}")
}

pub(super) fn apply_underline(style: &mut TextStyle, underline: Option<x::UnderlineValues>) {
  style.spreadsheet_underline = underline;
  style.underline = underline.is_some_and(|value| value != x::UnderlineValues::None);
}

pub(super) fn double_underline_thickness_px(descent_px: f32) -> f32 {
  ((descent_px - 3.0) / 3.0).floor().max(1.0)
}

pub(super) fn printer_single_underline_thickness_px(
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
) -> f32 {
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  (text_metrics
    .text_decoration_metrics(style)
    .underline_width_pt
    / dot)
    .round()
    .max(1.0)
}

pub(crate) use ooxmlsdk_formula::decode_xstring as decode_excel_escaped_text;

pub(super) fn decode_text_element(text: &x::Text) -> Option<String> {
  // MS-OI29500 2.1.678 applies XML whitespace handling to x:t.
  decode_xstring_element(&text.0, |content| content.trim_matches(XML_WHITESPACE))
}

pub(super) fn decode_xstring_element(
  value: &x::XstringType,
  trim_default_space: impl FnOnce(&str) -> &str,
) -> Option<String> {
  let content = value.xml_content.as_deref()?;
  let content = if value.space == Some(SpaceProcessingModeValues::Preserve) {
    content
  } else {
    trim_default_space(content)
  };
  // Escaped boundary whitespace remains significant after XML trimming.
  Some(decode_excel_escaped_text(content))
}

pub(super) fn inline_string_text(value: &x::InlineString) -> String {
  value
    .text
    .as_ref()
    .and_then(decode_text_element)
    .unwrap_or_else(|| {
      value
        .run
        .iter()
        .filter_map(|run| decode_text_element(&run.text))
        .collect()
    })
}

pub(crate) fn apply_vertical_text_alignment(
  style: &mut TextStyle,
  vertical_alignment: x::VerticalAlignmentRunValues,
) {
  restore_automatic_escapement(style);
  if vertical_alignment == x::VerticalAlignmentRunValues::Baseline {
    return;
  }

  let original_size_pt = style.font_size_pt;
  let original_complex_size_pt = style.complex_font_size_pt;
  let (font_scale, baseline_shift_scale) = vertical_alignment_parameters(vertical_alignment);
  style.automatic_escapement_font_size_pt = Some(original_size_pt);
  style.automatic_escapement_complex_font_size_pt = original_complex_size_pt;
  style.font_size_pt = (original_size_pt * font_scale).max(1.0);
  style.complex_font_size_pt =
    original_complex_size_pt.map(|size_pt| (size_pt * font_scale).max(1.0));
  style.baseline_shift_pt = original_size_pt * baseline_shift_scale;
}

pub(crate) fn apply_fixed_output_vertical_text_alignment(
  style: &mut TextStyle,
  vertical_alignment: x::VerticalAlignmentRunValues,
) {
  restore_automatic_escapement(style);
  if vertical_alignment == x::VerticalAlignmentRunValues::Baseline {
    return;
  }

  let original_size_pt = style.font_size_pt;
  let original_complex_size_pt = style.complex_font_size_pt;
  style.automatic_escapement_font_size_pt = Some(original_size_pt);
  style.automatic_escapement_complex_font_size_pt = original_complex_size_pt;
  let device_metrics = |size_pt: f32| {
    let nominal_px = (size_pt * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round();
    vertical_alignment_device_metrics(nominal_px, vertical_alignment)
  };
  let (font_px, shift_px) = device_metrics(original_size_pt);
  let to_points = |pixels: f32| pixels * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  style.font_size_pt = to_points(font_px).max(1.0);
  style.complex_font_size_pt =
    original_complex_size_pt.map(|size_pt| to_points(device_metrics(size_pt).0).max(1.0));
  style.baseline_shift_pt = to_points(shift_px);
}

pub(super) fn automatic_vertical_alignment(
  style: &TextStyle,
) -> Option<x::VerticalAlignmentRunValues> {
  style.automatic_escapement_font_size_pt.map(|_| {
    if style.baseline_shift_pt.is_sign_negative() {
      x::VerticalAlignmentRunValues::Subscript
    } else {
      x::VerticalAlignmentRunValues::Superscript
    }
  })
}

/// Excel realizes the nominal font on the output device before setting the
/// script size and displacement. Screen EMFs and the configured PDF agree:
/// both scripts round a two-thirds size, then truncate the signed shift.
pub(super) fn vertical_alignment_device_metrics(
  nominal_px: f32,
  alignment: x::VerticalAlignmentRunValues,
) -> (f32, f32) {
  let (size_scale, shift_scale) = vertical_alignment_parameters(alignment);
  (
    (nominal_px * size_scale).round().max(1.0),
    (nominal_px * shift_scale).trunc(),
  )
}

pub(crate) fn scale_text_style_for_fixed_output(style: &mut TextStyle, print_scale: f32) {
  if let Some(vertical_alignment) = automatic_vertical_alignment(style) {
    let original_size_pt = style
      .automatic_escapement_font_size_pt
      .expect("automatic alignment retains its original size");
    let original_complex_size_pt = style.automatic_escapement_complex_font_size_pt;
    restore_automatic_escapement(style);
    style.font_size_pt = fixed_output_font_size_pt(original_size_pt, print_scale);
    style.complex_font_size_pt =
      original_complex_size_pt.map(|size_pt| fixed_output_font_size_pt(size_pt, print_scale));
    apply_fixed_output_vertical_text_alignment(style, vertical_alignment);
    return;
  }

  style.font_size_pt = fixed_output_font_size_pt(style.font_size_pt, print_scale);
  style.complex_font_size_pt = style
    .complex_font_size_pt
    .map(|size_pt| fixed_output_font_size_pt(size_pt, print_scale));
  style.baseline_shift_pt *= print_scale;
}

pub(super) fn fixed_output_font_size_pt(font_size_pt: f32, print_scale: f32) -> f32 {
  // The integral print percentage scales the font in twips before the
  // 600dpi device realizes the character height. At 74%, 9pt becomes
  // 133 twips and 55 dots. At 71%, 8pt becomes 114 twips and 48 dots.
  let percentage = (f64::from(print_scale) * 100.0).round();
  let twips_per_point = f64::from(units::TWIPS_PER_POINT);
  let twips = (f64::from(font_size_pt) * percentage * twips_per_point / 100.0).round();
  let dots_per_point =
    f64::from(units::OFFICE_FIXED_OUTPUT_DPI) / f64::from(units::POINTS_PER_INCH);
  ((twips * dots_per_point / twips_per_point).round() / dots_per_point) as f32
}

pub(super) fn restore_automatic_escapement(style: &mut TextStyle) {
  if let Some(original_size_pt) = style.automatic_escapement_font_size_pt {
    style.font_size_pt = original_size_pt;
    style.complex_font_size_pt = style.automatic_escapement_complex_font_size_pt;
  }
  style.baseline_shift_pt = 0.0;
  style.automatic_escapement_font_size_pt = None;
  style.automatic_escapement_complex_font_size_pt = None;
}

fn vertical_alignment_parameters(vertical_alignment: x::VerticalAlignmentRunValues) -> (f32, f32) {
  match vertical_alignment {
    x::VerticalAlignmentRunValues::Superscript => (XLSX_SCRIPT_FONT_SCALE, 0.5),
    x::VerticalAlignmentRunValues::Subscript => (XLSX_SCRIPT_FONT_SCALE, -0.2),
    x::VerticalAlignmentRunValues::Baseline => (1.0, 0.0),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn form_feed_uses_printer_run_context() {
    let dots = |value: &str| dengxian_form_feeds(value, 92., 54.)(value.find('\x0c').unwrap());
    assert_eq!(dots("A3\x0c??\u{e123}甲"), 54.);
    assert_eq!(dots("A3\x0c??\u{e123}甲\x03"), 92.);
    assert_eq!(dots("A\x03?-\x0c\u{e123}甲"), 92.);
    assert_eq!(dots("A\x03K\x0c\u{e123}甲"), 54.);
    assert_eq!(dots("t\x06\x0c?┬甲"), 60.);
    assert_eq!(dots("t\x0c?┬甲"), 54.);
    assert_eq!(dots("甲′\x0c乙"), 60.);
    assert_eq!(dots("甲。\x0c乙"), 54.);
    assert_eq!(dots("①^\x0c甲"), 60.);
    assert_eq!(dots("①3\x0c甲"), 60.);
    assert_eq!(dots("\u{e123}3\x0c甲"), 92.);
    assert_eq!(dots("⒕\x0c甲"), 60.);
    assert_eq!(dots("⒕\x0c\x10甲"), 54.);
    assert_eq!(dots("\x03⒈\x0c\u{e123}甲"), 92.);
    assert_eq!(dots("\x03１\x0c※甲"), 60.);
    assert_eq!(dots("\x03①\x0c甲"), 60.);
    assert_eq!(dots("?\x0c}\u{e123}甲"), 92.);
    assert_eq!(dots("\x0c\u{e123}甲\x03"), 92.);
    assert_eq!(dots("\x0cA\u{e123}甲\x03"), 54.);
    let mut repeated = dengxian_form_feeds("k\x0c\x0c\u{e123}甲\x07", 92., 54.);
    assert_eq!([repeated(1), repeated(2)], [54., 54.]);
  }

  #[test]
  fn excel_text_keeps_quoted_and_malformed_escapes_literal() {
    assert_eq!(decode_excel_escaped_text("_x005F_x000D_"), "_x000D_");
    assert_eq!(
      decode_excel_escaped_text("_x文文甲文_x0041_"),
      "_x文文甲文A"
    );
    assert_eq!(decode_excel_escaped_text("_x文文甲文"), "_x文文甲文");
  }

  #[test]
  fn fixed_output_font_height_preserves_half_dot_percentage_ties() {
    // Native font controls at 59/95% print both plain and inherited rich 6pt
    // characters at 30/48 dots. Keep superscript's separately calibrated path.
    for (size, scale, expected) in [
      (6.0, 0.59, 3.6),
      (6.0, 0.95, 5.76),
      (12.0, 0.95, 11.4),
      (8.0, 0.71, 5.76),
      (9.0, 0.74, 6.6),
    ] {
      assert!((fixed_output_font_size_pt(size, scale) - expected).abs() < 1.0e-5);
      let mut style = TextStyle {
        font_size_pt: size,
        complex_font_size_pt: Some(size),
        ..Default::default()
      };
      scale_text_style_for_fixed_output(&mut style, scale);
      assert!((style.font_size_pt - expected).abs() < 1.0e-5);
      assert!((style.complex_font_size_pt.unwrap() - expected).abs() < 1.0e-5);
    }
  }

  #[test]
  fn excel_superscript_fixed_output_uses_the_frozen_printer_device_transform() {
    let mut style = TextStyle {
      font_size_pt: 10.0,
      ..TextStyle::default()
    };
    apply_vertical_text_alignment(&mut style, x::VerticalAlignmentRunValues::Superscript);
    scale_text_style_for_fixed_output(&mut style, 0.95);

    assert_eq!(style.automatic_escapement_font_size_pt, Some(9.48));
    assert!((style.font_size_pt - 6.36).abs() < 1.0e-5);
    assert!((style.baseline_shift_pt - 4.68).abs() < 1.0e-5);
  }

  #[test]
  fn explicit_baseline_restores_the_unshrunk_font() {
    let mut style = TextStyle {
      font_size_pt: 10.0,
      ..TextStyle::default()
    };
    apply_vertical_text_alignment(&mut style, x::VerticalAlignmentRunValues::Superscript);
    apply_vertical_text_alignment(&mut style, x::VerticalAlignmentRunValues::Baseline);

    assert_eq!(style.font_size_pt, 10.0);
    assert_eq!(style.baseline_shift_pt, 0.0);
    assert_eq!(style.automatic_escapement_font_size_pt, None);
  }
}
