use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use ooxmlsdk::parts::PartRef;
use ooxmlsdk::parts::chartsheet_part::ChartsheetPart;
use ooxmlsdk::parts::dialogsheet_part::DialogsheetPart;
use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
use ooxmlsdk::parts::worksheet_part::WorksheetPart;
use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;

use super::comments::CommentsCatalog;
use super::drawing::DrawingResourceCatalog;
use super::object_resources::WorksheetObjectResourceCatalog;
use super::page_settings::{CalcPageSettings, WindowsPrinterSettings};
use super::phonetics::PhoneticText;
use super::pivot::PivotTableCatalog;
use super::query::QueryTableCatalog;
use super::sheet_conditions::SheetConditionCatalog;
use super::sheet_objects::{ControlModel, ObjectAnchorModel, SheetObjectCatalog};
use super::sheet_relationships::SheetRelationshipCatalog;
use super::sheet_settings::SheetSettingsCatalog;
use super::sheet_view::SheetViewCatalog;
use super::styles::StylesCatalog;
use super::table::TableResourceCatalog;
use super::text::{XML_WHITESPACE, decode_excel_escaped_text, inline_string_text};
use super::workbook::{SharedStringModel, SharedStringRun};
use crate::error::Result;
use crate::render::chart as shared_chart;
use crate::text_metrics::TextMetrics;
use crate::units;

const CALC_DIGIT_WIDTH_MM: f32 = 2.0;
const CALC_BASE_COLUMN_PADDING_PX: f32 = 5.0;
pub(super) const XLSX_MAX_COLUMN: u32 = 16_384;
pub(super) const XLSX_MAX_ROW: u32 = 1_048_576;
// Microsoft 365 fixed-output geometry for the implicit Calibri 11/x14ac
// application profile: nine default columns occupy 470.76pt.
const OFFICE_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT: f32 = 52.306_667;
// Legacy Calibri 11 theme fixed output uses a 50.05pt implicit column. The
// repeated icon grid in complex_icon_set and POI's NewStyleConditional-
// Formattings independently expose the same boundary sequence.
const OFFICE_LEGACY_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT: f32 = 50.05;
// Excel 12 Japanese workbooks retain the same 417-dot implicit column in
// fixed output even though Excel 16 reports an 8.47-character, 51pt worksheet
// column after opening the file. The second horizontal page of POI 50299.xlsx
// exposes nine such columns before its continued A1 text.
const OFFICE_EXCEL12_JAPANESE_IMPLICIT_COLUMN_WIDTH_PT: f32 = 50.05;
// Excel 12's Calibri 11 worksheet drawing layer keeps its horizontal anchor
// offsets in the legacy screen-device coordinate space while fixed output
// paints the cell grid on the printer device. Apache POI and EPPlus both
// expose 9,525 EMU as one worksheet pixel; the Office 16 reference exporter
// maps that older horizontal pixel through a 26 mm100 device increment before
// snapping it to its 600dpi output grid. Keep this separate from ordinary EMU
// extents and from the 50.05pt cell grid: WithChart.xlsx independently exposes
// eight printer-grid columns plus a 26-pixel marker as 419.40pt.
const OFFICE_EXCEL12_DRAWING_HORIZONTAL_PIXEL_MM100: f64 = 26.0;
// Excel 12 stores 15pt as an automatic-row cache for this Calibri 11 profile,
// while Excel 16 exposes the recalculated worksheet row as 13.5pt. Fixed
// output then scales each row independently and rounds it to the 600dpi
// printer grid: 13.5pt becomes 113 dots at 100%, but 107 dots at 95%.
// Preserve the logical row here; the print transform owns that final device
// rounding so paper and worksheet scales do not accumulate a fractional dot
// per preceding row.
const OFFICE_EXCEL12_CALIBRI_11_AUTOMATIC_ROW_HEIGHT_PT: f32 = 13.5;
// MS-XLSX §2.5.3 defines x14ac:dyDescent as the baseline distance from
// the bottom of a cell in worksheet pixels. It is not extra row leading. The
// Excel 16 Calibri 11 minor-theme .55 profile rebuilds its automatic row on
// the 600dpi fixed-output device as 104 dots; treating .55 as points instead
// advances its drawing anchors on a 12.72pt grid. Excel 14's .25 profile is a
// counterexample and retains the font-metric path below.
const OFFICE_EXCEL16_CALIBRI_11_HALF_PIXEL_DESCENT_ROW_HEIGHT_PT: f32 =
  104.0 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
// Excel 14+ fixed output resolves the explicit Calibri 11 Normal-font maximum
// digit width to 47 dots on its 600dpi printer device. ECMA-376 Part 1
// §18.3.1.13 defines authored column widths in terms of that maximum digit
// width; keep it independent from the unhinted PDF glyph advance.
const OFFICE_CALIBRI_11_SCREEN_DIGIT_WIDTH_PX: u32 = 15;
const OFFICE_CALIBRI_11_EXPLICIT_DIGIT_WIDTH_PT: f32 =
  47.0 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
// Excel fixed output resolves LibreOffice-authored Arial 10 column widths on
// its 600dpi printer device. MS-OI29500 §2.1.598 defines col@width through
// the Normal style's maximum digit width; the immutable Office geometry for
// the LibreOffice chart family resolves that Arial maximum to 46 device dots.
const OFFICE_ARIAL_10_EXPLICIT_DIGIT_WIDTH_PT: f32 =
  46.0 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
// Excel 14+ fixed output restores explicit Arial 11 column widths on its
// 192dpi worksheet device with a 16-pixel maximum digit width, then maps each
// whole worksheet pixel through a 51-dot maximum digit width at 600dpi. The
// Office width ramp around col@width=19.125 distinguishes this two-device
// conversion from both the unhinted glyph advance and the Arial 10 profile.
const OFFICE_ARIAL_11_SCREEN_DIGIT_WIDTH_PX: u32 = 16;
const OFFICE_ARIAL_11_EXPLICIT_DIGIT_WIDTH_PT: f32 =
  51.0 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
// Excel 12 for Mac fixed output retains the worksheet's legacy screen grid
// for a Verdana 10 Normal style. The serialized baseColWidth=10 is 91.76
// screen pixels including the five pixels required by ECMA-376
// §18.3.1.81; Office's PDF coordinate grid resolves that to 68.82pt.
const OFFICE_MAC_EXCEL12_VERDANA10_BASE10_COLUMN_WIDTH_PT: f32 = 68.82;
// Excel 12 VML-only Forms hosts retain the pre-controlPr application grid for
// implicit columns. The repeated Radio/GBox anchors in tdf111980 expose a
// 50.1pt column before the host rectangle is snapped to fixed-output device
// dots. Explicit base/default widths remain authoritative.
const OFFICE_EXCEL12_VML_FORMS_IMPLICIT_COLUMN_WIDTH_PT: f32 = 50.1;
// Fixed-format printer leading measured after the 96dpi pixel and dyDescent
// terms for the Calibri 11 automatic-row profile.
const OFFICE_AUTOMATIC_ROW_PRINTER_LEADING_PT: f32 = 0.018;
// Excel's legacy explicit-font automatic row adds one eighth point after the
// font line box and one 96dpi worksheet pixel.
const OFFICE_LEGACY_FONT_ROW_PRINTER_LEADING_PT: f32 = 0.125;
// The configured Office worksheet device uses 200% display scaling. Explicit
// automatic rows retain this screen grid before fixed-output quantization.
pub(super) const OFFICE_WORKSHEET_FONT_DPI: f32 = 192.0;
// Excel caps AutoFit on the worksheet device before converting the height
// to printer dots. KYC's automatic and manual 409.5pt rows print alike.
const OFFICE_AUTOMATIC_ROW_HEIGHT_LIMIT_PT: f32 = 409.5;
// Without sheetFormatPr, Office initializes unlisted rows to 13.875pt on
// this worksheet device, independently of UI language and the Normal font.
const OFFICE_MISSING_SHEET_FORMAT_ROW_HEIGHT_PX: f32 = 37.0;

#[derive(Clone, Debug)]
pub(crate) struct CalcSheet {
  pub(crate) workbook_index: usize,
  pub(crate) name: String,
  pub(crate) sheet_type: SheetType,
  pub(crate) state: Option<x::SheetStateValues>,
  pub(crate) active: bool,
  pub(crate) page_settings: CalcPageSettings,
  pub(crate) metrics: SheetMetrics,
  pub(crate) resources: SheetResourceCatalog,
  pub(crate) rows: Vec<CalcRow>,
  geometry: SheetGeometry,
  implicit_chartsheet_print_grid: Option<ImplicitChartsheetPrintGrid>,
  cell_positions: HashMap<CellAddress, (usize, usize)>,
  row_positions: Box<[(u32, usize)]>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SpreadsheetProducerProfile {
  pub(crate) mso_document: bool,
  pub(crate) macintosh_excel: bool,
  pub(crate) excel_online: bool,
  pub(crate) libreoffice_document: bool,
  pub(crate) excel_major_version: Option<u16>,
  pub(crate) lowest_edited_version: Option<u16>,
}

type FixedOutputRowOffsetDeltas = Rc<RefCell<HashMap<(u32, bool), Box<[f32]>>>>;
type FixedOutputRowLowerExtents =
  Rc<RefCell<HashMap<(u32, u32), Option<FixedOutputRowLowerExtent>>>>;

// Imported sheets live inside one layout call. Clones share realized grids
// across pages, but these private caches never enter the returned display list.
#[derive(Clone, Debug)]
struct SheetGeometry {
  column_offsets_pt: Box<[f64]>,
  fixed_output_column_offsets: Rc<RefCell<HashMap<u32, Box<[f64]>>>>,
  fixed_output_row_offset_deltas: FixedOutputRowOffsetDeltas,
  fixed_output_row_lower_extents: FixedOutputRowLowerExtents,
  fixed_output_screen_font_lower_extents: Rc<RefCell<HashMap<Option<u32>, Option<f32>>>>,
  drawing_screen_grid: Rc<OnceCell<Option<DrawingScreenGrid>>>,
  row_overrides: Box<[RowGeometry]>,
  scaled_manual_rows: Box<[RowGeometry]>,
  merged_ranges: Rc<[CellRange]>,
  default_row_height_pt: f32,
  default_visible_row_height_pt: f32,
  quantize_default_row_scale: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FixedOutputRowLowerExtent {
  pub(super) printer_lower_px: f32,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FixedOutputRowLowerGrid {
  pub(super) normal_screen_lower_px: f32,
  pub(super) normal_printer_lower_px: f32,
  pub(super) inherited_screen_descent_px: Option<f32>,
}

impl FixedOutputRowLowerGrid {
  pub(super) fn scaled_printer_lower_px(
    self,
    screen_descent_px: f32,
    thick_bottom: bool,
    scale: f32,
  ) -> f32 {
    // Native Excel removes the row cache's one-pixel allowance before
    // converting through the Normal font's lower extents, then adds eight
    // printer dots. This ratio is independent of the Normal line-height
    // ratio: Arial10 uses26/7 here, versus103/34 for complete row heights.
    // thickBot contributes another screen allowance to the stored cache,
    // which Excel removes before this ratio, and another eight printer dots.
    // Our measured descent already excludes both screen allowances. Keep
    // the printer band inside the later percentage rounding: native47%
    // controls distinguish three- and four-dot shifts between font grids.
    let nominal_lower = (f64::from(screen_descent_px) * f64::from(self.normal_printer_lower_px)
      / f64::from(self.normal_screen_lower_px))
    .round()
      + if thick_bottom { 16.0 } else { 8.0 };
    let percentage = (f64::from(scale) * 100.0).round();
    (nominal_lower * percentage / 100.0).round() as f32
  }
}

#[derive(Clone, Copy, Debug)]
struct RowGeometry {
  index: u32,
  height_pt: f32,
  cumulative_delta_pt: f32,
  quantize_print_scale: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct SheetIdentity {
  pub(crate) workbook_index: usize,
  pub(crate) name: String,
  pub(crate) state: Option<x::SheetStateValues>,
  pub(crate) active: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct CellAddress {
  pub(crate) col: u32,
  pub(crate) row: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) struct CellRange {
  pub(crate) start: CellAddress,
  pub(crate) end: CellAddress,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CellRect {
  pub(crate) x_pt: f32,
  pub(crate) y_pt: f32,
  pub(crate) width_pt: f32,
  pub(crate) height_pt: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SheetType {
  Worksheet,
  Chartsheet,
  Dialogsheet,
  Unresolved,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct HeaderFooterPicture {
  pub name: String,
  pub size_px: [u32; 2],
  pub image: super::drawing::ImageResource,
  pub crop: crate::model::ImageCrop,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SheetResourceCatalog {
  pub(super) header_footer_pictures: Vec<HeaderFooterPicture>,
  pub(super) binary_chart: Option<Box<super::legacy::chart::Chart>>,
  pub(super) binary_notes: Vec<super::legacy::shape::Note>,
  pub(super) circular_trace: Box<[CellAddress]>,
  pub(crate) drawings: Vec<DrawingResourceCatalog>,
  pub(crate) object_resources: WorksheetObjectResourceCatalog,
  pub(crate) printer_settings: Option<WindowsPrinterSettings>,
  pub(crate) comments: CommentsCatalog,
  pub(crate) tables: Vec<TableResourceCatalog>,
  pub(crate) pivot_tables: PivotTableCatalog,
  pub(crate) query_tables: QueryTableCatalog,
  pub(crate) relationships: SheetRelationshipCatalog,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SheetMetrics {
  pub(crate) dimension: Option<String>,
  pub(super) row_span_end: u32,
  pub(super) row_paint_ends: Box<[CellAddress]>,
  pub(super) column_paint_rows: Box<[u32]>,
  print_heading_metrics: Option<PrintHeadingMetrics>,
  pub(crate) settings: SheetSettingsCatalog,
  pub(crate) views: SheetViewCatalog,
  /// The importer materialized the formula text for fixed output.
  pub(super) formula_view: bool,
  pub(crate) format: SheetFormatModel,
  pub(crate) digit_width_pt: f32,
  printer_digit_width_pt: f32,
  automatic_row_grid: Option<AutomaticRowGrid>,
  custom_row_print_grid: Option<AutomaticRowGrid>,
  row_font_columns: Vec<RowFontColumn>,
  default_drawing_screen_row_height_pt: Option<f32>,
  pub(crate) default_digit_width_pt: f32,
  indexed_scatter_print_grid: bool,
  modern_excel_explicit_calibri_grid: bool,
  modern_excel_arial_column_grid: bool,
  modern_excel_arial11_column_grid: bool,
  legacy_excel12_themed_print_grid: bool,
  theme_cell_text_grid: bool,
  unprofiled_excel_font_grid: bool,
  theme_column_grid: Option<PrinterColumnGrid>,
  legacy_themed_column_grid: Option<PrinterColumnGrid>,
  legacy_excel12_japanese_fixed_output_profile: bool,
  inferred_modern_excel_calibri_grid: bool,
  modern_excel_implicit_columns: bool,
  legacy_calibri_implicit_columns: bool,
  compatibility_mode_implicit_columns: bool,
  legacy_excel12_calibri_fixed_output_grid: bool,
  legacy_mac_excel12_verdana10_grid: bool,
  mac_excel12_shape_markers: bool,
  legacy_excel12_vml_control_snapshot_grid: bool,
  pub(crate) columns: Vec<ColumnModel>,
  pub(crate) merged_ranges: Rc<[CellRange]>,
  pub(crate) hyperlinks: Vec<HyperlinkModel>,
  pub(crate) row_breaks: Vec<PageBreakModel>,
  pub(crate) column_breaks: Vec<PageBreakModel>,
  pub(crate) conditions: SheetConditionCatalog,
  pub(crate) objects: SheetObjectCatalog,
  pub(crate) protected_ranges: usize,
  pub(crate) scenarios: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PrinterColumnGrid {
  screen_digit_width_px: u32,
  printer_digit_width_pt: f32,
}

#[derive(Clone, Copy, Debug)]
struct ImplicitChartsheetPrintGrid {
  columns: PrinterColumnGrid,
  rows: AutomaticRowGrid,
  used_for_paint: bool,
}

#[derive(Clone, Copy, Debug)]
struct NormalFontDeviceGrid {
  screen_width_px: u32,
  printer_width_px: u32,
  screen_height_px: u32,
  printer_height_px: u32,
}

impl NormalFontDeviceGrid {
  fn axes(self) -> [(u32, u32); 2] {
    [
      (self.screen_width_px, self.printer_width_px),
      (self.screen_height_px, self.printer_height_px),
    ]
  }
}

#[derive(Clone, Copy)]
pub(super) enum VmlPictureAnchorGrid {
  NormalFont,
  LegacySnapshot,
  OlePreview,
}

#[derive(Debug)]
struct DrawingScreenGrid {
  columns: DrawingScreenAxis,
  rows: DrawingScreenAxis,
}

#[derive(Debug, Default)]
struct DrawingScreenAxis {
  runs: Vec<DrawingScreenRun>,
  end_px: f64,
}

#[derive(Debug)]
struct DrawingScreenRun {
  first: u32,
  count: u32,
  origin_px: f64,
  size_px: f64,
}

impl DrawingScreenAxis {
  fn origin_px(&self, cell: u32) -> f64 {
    let next = self.runs.partition_point(|run| run.first <= cell);
    if next == 0 {
      return 0.;
    }
    let run = &self.runs[next - 1];
    run.origin_px + f64::from((cell - run.first).min(run.count)) * run.size_px
  }

  fn push(&mut self, first: u32, count: u32, extent_pt: f32) {
    let size_px = drawing_screen_pixels(extent_pt).floor();
    if count == 0 || !size_px.is_finite() || size_px <= 0.0 {
      return;
    }
    if let Some(previous) = self.runs.last_mut()
      && previous.first + previous.count == first
      && previous.size_px == size_px
    {
      previous.count += count;
    } else {
      self.runs.push(DrawingScreenRun {
        first,
        count,
        origin_px: self.end_px,
        size_px,
      });
    }
    self.end_px += f64::from(count) * size_px;
  }

  fn cell_at(&self, points: f32) -> Option<(u32, f64)> {
    self.cell_at_px(drawing_screen_pixels(points).round())
  }

  fn cell_at_px(&self, pixels: f64) -> Option<(u32, f64)> {
    if !pixels.is_finite() || pixels > self.end_px {
      return None;
    }
    let index = self.runs.partition_point(|run| run.origin_px <= pixels);
    let run = self.runs.get(index.saturating_sub(1))?;
    let relative = pixels - run.origin_px;
    let count = ((relative / run.size_px) as u32).min(run.count - 1);
    Some((run.first + count, relative - f64::from(count) * run.size_px))
  }

  // Excel first expands a too-small frame symmetrically to contain its
  // margins. The leading edge gets the odd pixel, even across a grid line.
  fn fit_insets(
    &self,
    index: i32,
    offset: i64,
    span_px: f32,
    insets_emu: i64,
  ) -> Option<(i32, i64)> {
    let missing = drawing_marker_screen_pixels(insets_emu).round() - f64::from(span_px);
    if missing <= 0. {
      return Some((index, offset));
    }
    let start = self.origin_px(u32::try_from(index).ok()?.checked_add(1)?)
      + drawing_marker_screen_pixels(offset).round();
    let (cell, pixels) = self.cell_at_px((start - (missing * 0.5).ceil()).max(0.))?;
    Some((i32::try_from(cell - 1).ok()?, drawing_screen_emu(pixels)))
  }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FixedOutputControlGeometry {
  /// Scaled worksheet coordinates, before the physical page translation.
  pub(crate) rect: CellRect,
  pub(super) extent_hundredths_px: (u64, u64),
  pub(crate) source_width_px: u32,
  pub(crate) source_height_px: u32,
  pub(crate) painter_height_px: u32,
}

#[derive(Clone, Copy, Debug)]
struct ControlAnchorAxis {
  device_px: i64,
  projected_hundredths_px: i64,
}

pub(super) fn initial_column_characters(ui_language: &str) -> u32 {
  match ui_language.split('-').next() {
    Some("de" | "es" | "fr") => 10,
    _ => 8,
  }
}

impl PrinterColumnGrid {
  const ARIAL_10: Self = Self {
    screen_digit_width_px: 15,
    printer_digit_width_pt: OFFICE_ARIAL_10_EXPLICIT_DIGIT_WIDTH_PT,
  };

  const ARIAL_11: Self = Self {
    screen_digit_width_px: OFFICE_ARIAL_11_SCREEN_DIGIT_WIDTH_PX,
    printer_digit_width_pt: OFFICE_ARIAL_11_EXPLICIT_DIGIT_WIDTH_PT,
  };

  fn from_style(style: &crate::model::TextStyle) -> Option<Self> {
    use skrifa::MetadataProvider;
    use skrifa::raw::TableProvider;

    let mut metrics = TextMetrics::new();
    let face = crate::fonts::cached_text_face(style);
    let mut maximum_digit_width = |dpi: f32| {
      if face.as_ref().is_some_and(|face| face.synthetic_bold) {
        // GDI adds one device pixel to a synthesized bold digit even when
        // the underlying face has an hdmx record for the regular advance.
        // Realize the requested point size before measuring that advance.
        let pixel_pt = units::POINTS_PER_INCH / dpi;
        let realized_style = crate::model::TextStyle {
          font_size_pt: (style.font_size_pt / pixel_pt).round() * pixel_pt,
          ..style.clone()
        };
        return measure_maximum_digit_width(|digit| {
          metrics.excel_gdi_text_extent_pt(digit, &realized_style, dpi)
        });
      }
      // OpenType hdmx stores the device's integer advances. In particular,
      // TNR11's 29-ppem digits are14px in both hdmx and native GDI, whereas
      // re-running a different hinter can produce15px. Use the authored
      // device record when complete, and hint missing sizes/fonts below.
      let hdmx_width = face.as_ref().and_then(|data| {
        let font = skrifa::FontRef::from_index(data.data.as_slice(), data.index).ok()?;
        let ppem = (style.font_size_pt * dpi / units::POINTS_PER_INCH).round() as u16;
        let table = font.hdmx().ok()?;
        let record = table.record_for_size(u8::try_from(ppem).ok()?)?;
        let charmap = font.charmap();
        ('0'..='9')
          .map(|digit| {
            record
              .widths()
              .get(charmap.map(digit)?.to_u32() as usize)
              .copied()
          })
          .collect::<Option<Vec<_>>>()
          .map(|widths| {
            f32::from(widths.into_iter().max().unwrap_or(0)) * units::POINTS_PER_INCH / dpi
          })
      });
      if hdmx_width.is_some() {
        return hdmx_width;
      }
      measure_maximum_digit_width(|digit| {
        metrics
          .gdi_hinted_text_extents_pt(digit, style, dpi)
          .map(|extent| extent.unpositioned_width_pt)
      })
    };
    let screen_digit_width_px =
      match super::text::bitmap_font_strike(style, OFFICE_WORKSHEET_FONT_DPI) {
        Some(strike) => u32::from(strike.digit_width_px),
        None => (maximum_digit_width(OFFICE_WORKSHEET_FONT_DPI)? * OFFICE_WORKSHEET_FONT_DPI
          / units::POINTS_PER_INCH)
          .round() as u32,
      };
    let printer_digit_width_pt = maximum_digit_width(units::OFFICE_FIXED_OUTPUT_DPI)?;
    (screen_digit_width_px > 0 && printer_digit_width_pt > 0.0).then_some(Self {
      screen_digit_width_px,
      printer_digit_width_pt,
    })
  }

  fn stored_width_pt(self, width: f64) -> f32 {
    stored_column_width_to_printer_points(
      width,
      self.screen_digit_width_px,
      self.printer_digit_width_pt,
    )
  }

  fn default_width_pt(self, format: &SheetFormatModel) -> f32 {
    if let Some(width) = format.default_column_width {
      return self.stored_width_pt(width);
    }
    // Realize the default screen column before converting through the Normal
    // font's printer MDW. Its base character count differs from authored
    // defaultColWidth, which already includes the stored-width allowance.
    let screen_pixels = self.default_screen_width_px(format);
    units::quantize_points_to_office_print_grid(
      screen_pixels * self.printer_digit_width_pt / self.screen_digit_width_px as f32,
    )
  }

  fn default_screen_width_px(self, format: &SheetFormatModel) -> f32 {
    if let Some(width) = format.default_column_width {
      return stored_column_width_to_screen_pixels(width, self.screen_digit_width_px);
    }
    if let Some(width) = format.default_column_screen_width_px {
      return width;
    }
    // Native base-width 8..11 controls across six Normal font/size profiles
    // establish quarter-digit side padding and an eight-device-pixel block.
    // 8.43 is a displayed character-width result, not an authored default
    // base: reusing it fails for both baseColWidth=10 and larger Normal fonts.
    self.base_screen_width_px(format.base_column_width.unwrap_or(8))
  }

  fn base_screen_width_px(self, characters: u32) -> f32 {
    let characters = f64::from(characters);
    let digit_width = f64::from(self.screen_digit_width_px);
    ((characters * digit_width + self.screen_padding_px()) / 8.0).ceil() as f32 * 8.0
  }

  fn resolve_binary_columns(self, columns: &mut [ColumnModel], ui_language: &str) {
    // Excel recognizes an unmarked ColInfo width against its localized
    // initial grid, then applies DefColWidth to those default columns.
    // fUserSet and fBestFit retain the authored width even at that size.
    let initial = self.base_screen_width_px(initial_column_characters(ui_language));
    for column in columns {
      if column.custom_width || column.best_fit {
        continue;
      }
      if let Some(width) = column.width {
        if stored_column_width_to_screen_pixels(width, self.screen_digit_width_px) == initial {
          column.width = None;
        } else {
          column.custom_width = true;
        }
      }
    }
  }

  fn screen_padding_px(self) -> f64 {
    2.0 * (f64::from(self.screen_digit_width_px) / 4.0).ceil() + 1.0
  }

  fn rounded_character_width(self, pixels: f32) -> u32 {
    // Office reports the small-column fraction against a complete one-digit
    // cell. Above that boundary only the digit advances count toward width.
    let pixels = f64::from(pixels);
    let digit = f64::from(self.screen_digit_width_px);
    let padding = self.screen_padding_px();
    let characters = if pixels <= digit + padding {
      pixels / (digit + padding)
    } else {
      (pixels - padding) / digit
    };
    characters.round() as u32
  }
}

fn measure_maximum_digit_width(mut measure: impl FnMut(&str) -> Option<f32>) -> Option<f32> {
  ('0'..='9').try_fold(0.0_f32, |maximum, digit| {
    Some(maximum.max(measure(digit.encode_utf8(&mut [0; 4]))?))
  })
}

/// XML Spreadsheet widths are in points. Excel snaps them on the Normal
/// font's screen grid before storing them in 1/256 character units.
pub(super) fn spreadsheetml_column_width(
  styles: &StylesCatalog,
) -> impl Fn(f64) -> f64 + Copy + use<> {
  let grid = PrinterColumnGrid::from_style(&styles.default_font_text_style())
    .unwrap_or(PrinterColumnGrid::ARIAL_10);
  move |pt| {
    let pixels =
      (pt * f64::from(OFFICE_WORKSHEET_FONT_DPI) / f64::from(units::POINTS_PER_INCH)).round();
    (pixels * 256. / f64::from(grid.screen_digit_width_px)).round() / 256.
  }
}

pub(super) fn formula_column_widths(
  sheets: &[CalcSheet],
  styles: &StylesCatalog,
) -> BTreeMap<ooxmlsdk_formula::SheetId, Vec<ooxmlsdk_formula::FormulaColumnWidth>> {
  let fallback_grid = OnceCell::new();
  sheets
    .iter()
    .filter_map(|sheet| {
      let metrics = &sheet.metrics;
      let grid = metrics
        .theme_column_grid
        .or(metrics.legacy_themed_column_grid)
        .or_else(|| {
          *fallback_grid.get_or_init(|| {
            let normal = styles
              .document_font_text_style_for_column_width()
              .unwrap_or_else(|| styles.default_font_text_style());
            PrinterColumnGrid::from_style(&normal)
          })
        })?;
      let default_pixels = grid.default_screen_width_px(&metrics.format);
      let default = ooxmlsdk_formula::FormulaColumnWidth {
        first_column: 0,
        last_column: XLSX_MAX_COLUMN - 1,
        characters: grid.rounded_character_width(default_pixels),
        is_default: true,
      };
      let mut widths = Vec::with_capacity(metrics.columns.len() + 1);
      for column in metrics.columns.iter().filter(|column| {
        (1..=XLSX_MAX_COLUMN).contains(&column.first) && column.first <= column.last
      }) {
        let pixels = if column.hidden {
          0.0
        } else {
          column.width.map_or(default_pixels, |width| {
            stored_column_width_to_screen_pixels(width, grid.screen_digit_width_px)
          })
        };
        widths.push(ooxmlsdk_formula::FormulaColumnWidth {
          first_column: column.first - 1,
          last_column: column.last.min(XLSX_MAX_COLUMN) - 1,
          characters: grid.rounded_character_width(pixels),
          is_default: !column.custom_width,
        });
      }
      widths.push(default);
      Some((
        ooxmlsdk_formula::SheetId(sheet.workbook_index as u32),
        widths,
      ))
    })
    .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SheetFormatModel {
  pub(crate) base_column_width: Option<u32>,
  pub(crate) default_column_width: Option<f64>,
  default_column_screen_width_px: Option<f32>,
  pub(crate) default_row_height: f64,
  pub(crate) custom_height: bool,
  pub(crate) zero_height: bool,
  pub(crate) thick_top: bool,
  pub(crate) thick_bottom: bool,
  dy_descent_pt: Option<f32>,
  mso_document: bool,
  recalculate_uncalibrated_letter_rows: bool,
  recalculate_explicit_font_rows: bool,
}

impl Default for SheetFormatModel {
  fn default() -> Self {
    Self {
      base_column_width: None,
      default_column_width: None,
      default_column_screen_width_px: None,
      // ScGlobal::nStdRowHeight = 256 twips.
      default_row_height: 256.0 / units::TWIPS_PER_POINT as f64,
      custom_height: false,
      zero_height: false,
      thick_top: false,
      thick_bottom: false,
      dy_descent_pt: None,
      mso_document: false,
      recalculate_uncalibrated_letter_rows: false,
      recalculate_explicit_font_rows: false,
    }
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ColumnModel {
  pub(crate) first: u32,
  pub(crate) last: u32,
  pub(crate) width: Option<f64>,
  pub(crate) style_index: Option<u32>,
  pub(crate) hidden: bool,
  pub(crate) best_fit: bool,
  pub(crate) custom_width: bool,
  pub(crate) phonetic: bool,
  pub(crate) outline_level: u8,
  pub(crate) collapsed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HyperlinkModel {
  pub(crate) reference: String,
  pub(crate) relationship_id: Option<String>,
  pub(crate) location: Option<String>,
  pub(crate) display: Option<String>,
  pub(crate) tooltip: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PageBreakModel {
  pub(crate) id: u32,
  pub(crate) min: u32,
  pub(crate) max: u32,
  pub(crate) manual: bool,
  pub(crate) pivot: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CalcRow {
  pub(crate) row_index: Option<u32>,
  pub(super) binary_span_start: u16,
  pub(super) span_end_column: u32,
  pub(crate) height: Option<f64>,
  /// MS-XLSX §2.5.3 stores this baseline descent in 96dpi pixels.
  pub(crate) dy_descent_pt: Option<f32>,
  explicit_wrapped_line_count: Option<usize>,
  automatic_font_height_pt: Option<f32>,
  /// The realized worksheet extent before the Normal font's printer conversion.
  automatic_screen_height_pt: Option<f32>,
  automatic_printer_height_pt: Option<f32>,
  pub(crate) custom_height: bool,
  pub(crate) thick_top: bool,
  pub(crate) thick_bottom: bool,
  pub(crate) style_index: Option<u32>,
  pub(crate) hidden: bool,
  pub(crate) cells: Vec<CalcCell>,
}

impl CalcRow {
  pub(super) fn has_automatic_print_height(&self) -> bool {
    self.automatic_printer_height_pt.is_some()
  }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CalcCell {
  address: Option<CellAddress>,
  pub(crate) cell_metadata_index: Option<u32>,
  pub(crate) value_metadata_index: Option<u32>,
  pub(crate) style_index: Option<u32>,
  pub(crate) data_type: Option<x::CellValues>,
  has_inline_value: bool,
  pub(crate) formula: Option<FormulaModel>,
  pub(crate) cached_value: Option<String>,
  pub(crate) display_text: String,
  pub(crate) rich_text_runs: Vec<SharedStringRun>,
  pub(super) phonetics: Option<Rc<PhoneticText>>,
}

impl CalcCell {
  pub(super) fn from_binary_value(
    address: CellAddress,
    style: u32,
    data_type: Option<x::CellValues>,
    value: Option<String>,
  ) -> Self {
    let display_text = if data_type == Some(x::CellValues::Boolean) {
      boolean_display_text(value.as_deref())
    } else {
      value.clone().unwrap_or_default()
    };
    Self {
      address: Some(address),
      style_index: Some(style),
      data_type,
      display_text,
      cached_value: value,
      ..Self::default()
    }
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FormulaModel {
  pub(crate) formula_type: x::CellFormulaValues,
  pub(crate) reference: Option<String>,
  pub(crate) shared_index: Option<u32>,
  pub(crate) text: String,
  pub(crate) always_calculate_array: bool,
  pub(crate) calculate_cell: bool,
  pub(crate) data_table_2d: bool,
  pub(crate) data_table_row: bool,
  pub(crate) input1_deleted: bool,
  pub(crate) input2_deleted: bool,
  pub(crate) input1_reference: Option<String>,
  pub(crate) input2_reference: Option<String>,
  pub(crate) assigns_value_to_name: bool,
}

impl CalcSheet {
  pub(super) fn from_binary_worksheet(
    identity: SheetIdentity,
    page_settings: CalcPageSettings,
    mut metrics: SheetMetrics,
    mut rows: Vec<CalcRow>,
    styles: &StylesCatalog,
  ) -> Self {
    metrics.format.mso_document = true;
    let font = styles.default_font_text_style();
    metrics.digit_width_pt = quantize_digit_width_to_screen_pixel(measured_digit_width_pt(&font));
    metrics.default_digit_width_pt = metrics.digit_width_pt;
    metrics.printer_digit_width_pt = metrics.digit_width_pt;
    metrics.theme_column_grid = PrinterColumnGrid::from_style(&font);
    if let Some(grid) = metrics.theme_column_grid {
      grid.resolve_binary_columns(&mut metrics.columns, styles.output_ui_language());
      metrics.theme_cell_text_grid = styles.default_font_uses_theme();
      metrics.unprofiled_excel_font_grid = !metrics.theme_cell_text_grid;
    }
    metrics.apply_binary_font_rows(&mut rows, styles);
    if page_settings.print_headings {
      metrics.print_heading_metrics = Some(PrintHeadingMetrics::from_styles(styles));
    }
    let mut geometry = SheetGeometry::new(&metrics, &rows, None, None);
    if apply_automatic_text_row_heights(&mut rows, &geometry, &metrics, styles, SheetSource::Biff) {
      geometry = SheetGeometry::new(&metrics, &rows, None, None);
    }
    let cell_positions = cell_positions(&rows);
    let row_positions = row_positions(&rows);
    metrics.set_paint_extents(&rows, styles, &row_positions, &cell_positions, |position| {
      let row = &rows[position];
      (row.binary_span_start != 0)
        .then_some((u32::from(row.binary_span_start), row.span_end_column))
    });
    Self {
      workbook_index: identity.workbook_index,
      name: identity.name,
      sheet_type: SheetType::Worksheet,
      state: identity.state,
      active: identity.active,
      page_settings,
      metrics,
      resources: SheetResourceCatalog::default(),
      rows,
      geometry,
      implicit_chartsheet_print_grid: None,
      cell_positions,
      row_positions,
    }
  }

  pub(crate) fn from_worksheet(
    identity: SheetIdentity,
    worksheet: x::Worksheet,
    resources: SheetResourceCatalog,
    shared_strings: &[SharedStringModel],
    styles: &StylesCatalog,
    producer: SpreadsheetProducerProfile,
  ) -> Self {
    Self::from_worksheet_with_print_context(
      identity,
      worksheet,
      resources,
      shared_strings,
      styles,
      producer,
      false,
    )
  }

  pub(crate) fn from_worksheet_with_print_context(
    identity: SheetIdentity,
    worksheet: x::Worksheet,
    resources: SheetResourceCatalog,
    shared_strings: &[SharedStringModel],
    styles: &StylesCatalog,
    producer: SpreadsheetProducerProfile,
    has_chartsheet: bool,
  ) -> Self {
    let producer = worksheet_excel_extension_producer_profile(&worksheet, styles, producer);
    let page_settings = CalcPageSettings::from_worksheet(
      &worksheet,
      producer.mso_document,
      resources.printer_settings.as_ref(),
    )
    .with_localized_worksheet_margins(styles.output_ui_language());
    let mut metrics = SheetMetrics::from_worksheet(&worksheet, styles, producer);
    if page_settings.print_headings {
      metrics.print_heading_metrics = Some(PrintHeadingMetrics::from_styles(styles));
    }
    let implicit_chartsheet_print_grid =
      (producer.mso_document && has_chartsheet && worksheet.page_setup.is_none())
        .then(|| {
          metrics
            .implicit_chartsheet_print_grid(styles, identity.active && identity.workbook_index == 0)
        })
        .flatten();
    let mut vml_shapes = resources
      .object_resources
      .vml_drawings
      .iter()
      .flat_map(|drawing| &drawing.shapes);
    let has_legacy_form_controls = vml_shapes.clone().any(|shape| {
      shape
        .object_type
        .as_deref()
        .is_some_and(|object_type| matches!(object_type, "Checkbox" | "Radio" | "GBox"))
    });
    let has_modern_control_anchors = metrics
      .objects
      .controls
      .iter()
      .any(|control| control.has_control_properties && control.anchor.is_some());
    metrics.legacy_excel12_vml_control_snapshot_grid = legacy_excel12_vml_control_snapshot_grid(
      producer,
      has_legacy_form_controls,
      has_modern_control_anchors,
    );
    if metrics.legacy_excel12_vml_control_snapshot_grid
      && metrics.theme_column_grid.is_none()
      && vml_shapes
        .any(|shape| shape.object_type.as_deref() == Some("Checkbox") && shape.anchor.is_some())
    {
      // A VML-only checkbox projects both its cell and its offset through
      // the Normal font, including the implicit widths of preceding columns.
      metrics.theme_column_grid = PrinterColumnGrid::from_style(&styles.default_font_text_style());
    }
    if metrics.legacy_excel12_vml_control_snapshot_grid
      && styles.normal_style_uses_explicit_arial_10()
      && !metrics.format.custom_height
    {
      // Excel 12 stores a cached 12.75pt default row for this legacy Arial 10
      // control profile, but Office fixed output rebuilds the automatic row
      // grid from the Normal font. The old VML-only Radio/GBox fixture exposes
      // 12.36pt rows in every nonzero control anchor. Modern controlPr anchors
      // and authored/custom row heights are the unchanged counterexamples.
      metrics.format.default_row_height =
        f64::from(automatic_explicit_font_row_height_pt(styles, None));
    }
    metrics.indexed_scatter_print_grid = resources_have_indexed_scatter_print_grid(&resources);
    let has_sheet_drawing = resources
      .drawings
      .iter()
      .flat_map(|drawing| &drawing.anchors)
      // Hidden DrawingML companions of Forms controls do not select the
      // visible-drawing row grid. Native control bounds retain the normal
      // quarter-descent printer rows, as do the surrounding cells.
      .any(super::drawing::DrawingAnchorModel::prints_with_sheet);
    let has_extended_chart = resources
      .drawings
      .iter()
      .any(|drawing| !drawing.extended_charts.is_empty());
    let chart_uses_normal_printer_rows = producer
      .excel_major_version
      .is_some_and(|version| version >= 14)
      && styles.normal_style_uses_calibri_minor_theme()
      && resources.drawings.iter().any(|drawing| {
        drawing.anchors.iter().any(|anchor| {
          anchor.prints_with_sheet()
            && drawing
              .chart_for_anchor(anchor)
              .is_some_and(|chart| chart.chart_space.is_some())
        })
      });
    if ((has_modern_control_anchors && !has_sheet_drawing) || chart_uses_normal_printer_rows)
      && metrics.format.mso_document
      && !metrics.format.custom_height
      && let Some(grid) = metrics.automatic_row_grid
    {
      // Modern Forms controls and embedded charts with the Calibri minor
      // theme use the realized Normal printer grid for unlisted rows. The
      // theme may resolve to a locale-specific face. Native chart controls
      // keep the pitch independent of cached defaultRowHeight and dyDescent.
      metrics.format.default_row_height = f64::from(grid.print_height_pt(grid.column_extents));
    }
    let needs_compatibility_rows = has_sheet_drawing
      && !has_extended_chart
      && (has_legacy_form_controls
        || has_modern_control_anchors
        || resources.drawings.iter().any(|drawing| {
          drawing.anchors.iter().any(|anchor| {
            anchor.prints_with_sheet()
              && (anchor.object.kind != super::drawing::DrawingObjectKind::Picture
                || !drawing
                  .image_for_anchor(anchor)
                  .is_some_and(super::drawing::ImageResource::is_bitmap))
          })
        }));
    apply_excel16_quarter_descent_row_printer_grid(&mut metrics, needs_compatibility_rows);
    apply_excel16_chartex_implicit_row_printer_grid(&mut metrics, has_extended_chart);
    let mut rows = worksheet_rows(&worksheet, shared_strings, styles, &metrics);
    let mut resources = resources;
    let mut positions = cell_positions(&rows);
    if restore_query_table_headers(
      &mut rows,
      &mut resources.tables,
      &positions,
      styles.output_ui_language(),
    ) {
      positions = cell_positions(&rows);
    }
    let column_grid = metrics
      .theme_column_grid
      .or(metrics.legacy_themed_column_grid);
    let pivot_widths = resources.pivot_tables.apply_worksheet_refresh(
      &mut rows,
      &positions,
      styles,
      column_grid.map(|grid| grid.screen_digit_width_px),
    );
    for (column, width) in pivot_widths {
      metrics.set_autofit_column_width(column, width);
    }
    for table in &mut resources.tables {
      table.set_row_visibility(&rows);
    }
    let authored_date_chart_printer_grid = resources
      .drawings
      .iter()
      .flat_map(|drawing| &drawing.charts)
      .filter_map(|resource| resource.chart_space.as_deref())
      .filter_map(|chart_space| shared_chart::cartesian_chart_for_ui_language(chart_space, None))
      .any(|chart| {
        chart.date_axis.is_some()
          && chart
            .plot_layout
            .is_some_and(|layout| layout.targets_inner_plot)
      });
    let horizontal_dpi = (authored_date_chart_printer_grid || metrics.indexed_scatter_print_grid)
      .then(|| {
        worksheet
          .page_setup
          .as_ref()
          .and_then(|setup| setup.horizontal_dpi)
      })
      .flatten()
      .filter(|dpi| *dpi > 0);
    let vertical_dpi = authored_date_chart_printer_grid
      .then(|| {
        worksheet
          .page_setup
          .as_ref()
          .and_then(|setup| setup.vertical_dpi)
      })
      .flatten()
      .filter(|dpi| *dpi > 0);
    let mut geometry = SheetGeometry::new(&metrics, &rows, horizontal_dpi, vertical_dpi);
    if apply_automatic_text_row_heights(
      &mut rows,
      &geometry,
      &metrics,
      styles,
      SheetSource::SpreadsheetMl,
    ) {
      geometry = SheetGeometry::new(&metrics, &rows, horizontal_dpi, vertical_dpi);
    }
    let row_positions = row_positions(&rows);
    metrics.set_paint_extents(&rows, styles, &row_positions, &positions, |position| {
      worksheet_row_spans(&worksheet.sheet_data.row[position])
    });
    Self {
      workbook_index: identity.workbook_index,
      name: identity.name,
      sheet_type: SheetType::Worksheet,
      state: identity.state,
      active: identity.active,
      page_settings,
      metrics,
      resources,
      rows,
      geometry,
      implicit_chartsheet_print_grid,
      cell_positions: positions,
      row_positions,
    }
  }

  pub(crate) fn from_chartsheet(
    identity: SheetIdentity,
    chartsheet: x::Chartsheet,
    resources: SheetResourceCatalog,
  ) -> Self {
    let page_settings =
      CalcPageSettings::from_chartsheet(&chartsheet, resources.printer_settings.as_ref());
    Self::chartsheet(identity, page_settings, resources)
  }

  pub(super) fn chartsheet(
    identity: SheetIdentity,
    page_settings: CalcPageSettings,
    resources: SheetResourceCatalog,
  ) -> Self {
    let metrics = SheetMetrics::default();
    let rows = Vec::new();
    let geometry = SheetGeometry::new(&metrics, &rows, None, None);
    Self {
      workbook_index: identity.workbook_index,
      name: identity.name,
      sheet_type: SheetType::Chartsheet,
      state: identity.state,
      active: identity.active,
      page_settings,
      metrics,
      resources,
      rows,
      geometry,
      implicit_chartsheet_print_grid: None,
      cell_positions: HashMap::new(),
      row_positions: Box::default(),
    }
  }

  pub(crate) fn from_dialogsheet(
    identity: SheetIdentity,
    dialogsheet: x::DialogSheet,
    resources: SheetResourceCatalog,
    shared_strings: &[SharedStringModel],
    styles: &StylesCatalog,
    producer: SpreadsheetProducerProfile,
  ) -> Self {
    // Calc imports dialog sheets through WorksheetFragment. Preserve the
    // shared sheet/page fields in the worksheet model so the existing VML
    // and fixed-output paths use the authored dialog grid and margins.
    let worksheet = x::Worksheet {
      xmlns: dialogsheet.xmlns,
      mc_ignorable: dialogsheet.mc_ignorable,
      sheet_properties: dialogsheet.sheet_properties,
      sheet_views: dialogsheet.sheet_views,
      sheet_format_properties: dialogsheet.sheet_format_properties,
      sheet_protection: dialogsheet.sheet_protection,
      custom_sheet_views: dialogsheet.custom_sheet_views,
      print_options: dialogsheet.print_options,
      page_margins: dialogsheet.page_margins,
      page_setup: dialogsheet.page_setup,
      header_footer: dialogsheet.header_footer,
      drawing: dialogsheet.drawing,
      legacy_drawing: Some(dialogsheet.legacy_drawing),
      legacy_drawing_header_footer: dialogsheet.legacy_drawing_header_footer,
      drawing_header_footer: dialogsheet.drawing_header_footer,
      ole_objects: dialogsheet.ole_objects,
      controls: dialogsheet.controls,
      ..x::Worksheet::default()
    };
    let mut sheet = Self::from_worksheet(
      identity,
      worksheet,
      resources,
      shared_strings,
      styles,
      producer,
    );
    sheet.sheet_type = SheetType::Dialogsheet;
    sheet
  }

  pub(crate) fn unresolved(identity: SheetIdentity) -> Self {
    let metrics = SheetMetrics::default();
    let rows = Vec::new();
    let geometry = SheetGeometry::new(&metrics, &rows, None, None);
    Self {
      workbook_index: identity.workbook_index,
      name: identity.name,
      sheet_type: SheetType::Unresolved,
      state: identity.state,
      active: identity.active,
      page_settings: CalcPageSettings::default(),
      metrics,
      resources: SheetResourceCatalog::default(),
      rows,
      geometry,
      implicit_chartsheet_print_grid: None,
      cell_positions: HashMap::new(),
      row_positions: Box::default(),
    }
  }

  pub(crate) fn visible(&self) -> bool {
    self.active
      || !matches!(
        self.state,
        Some(x::SheetStateValues::Hidden | x::SheetStateValues::VeryHidden)
      )
  }

  pub(super) fn right_to_left(&self) -> bool {
    self
      .metrics
      .views
      .views
      .first()
      .is_some_and(|view| view.right_to_left == Some(true))
  }

  pub(crate) fn has_nondefault_direct_cell_formatting_in_range(
    &self,
    styles: &StylesCatalog,
    range: CellRange,
  ) -> bool {
    self
      .rows_intersecting_print_area(range)
      .any(|(row_index, row)| {
        row.cells.iter().enumerate().any(|(cell_position, cell)| {
          let Some(style_index) = cell.style_index else {
            return false;
          };
          let address = cell.address().unwrap_or(CellAddress {
            col: cell_position as u32 + 1,
            row: row_index,
          });
          range.contains(address) && styles.direct_cell_format_differs_from_parent(style_index)
        })
      })
  }

  pub(crate) fn used_range(&self, styles: &StylesCatalog) -> Option<CellRange> {
    let mut used: Option<CellRange> = None;
    for (row_position, row) in self.rows.iter().enumerate() {
      let row_index = row.row_index.unwrap_or(row_position as u32 + 1);
      for (cell_position, cell) in row.cells.iter().enumerate() {
        let address = cell.address().unwrap_or(CellAddress {
          col: cell_position as u32 + 1,
          row: row_index,
        });
        let style_index = cell.style_index;
        if !cell.has_print_data(styles, style_index) {
          continue;
        }
        let Some(print_address) = super::pivot::pivot_print_address(self, address) else {
          continue;
        };
        used = Some(match used {
          Some(range) => range.union_address(print_address),
          None => CellRange::single(print_address),
        });
      }
    }
    for merged in self.merged_ranges() {
      // An authored merge is a rectangular worksheet object even when its
      // anchor is blank. Office includes distant blank merges in the implicit
      // print extent (the POI many-merges fixture spans hundreds of pages).
      let extent = merged.implicit_print_merge_extent();
      used = Some(used.map_or(extent, |used| used.union(extent)));
    }
    for pivot in &self.resources.pivot_tables.tables {
      used = Some(match used {
        Some(used) => used.union(pivot.output_geometry.whole_range),
        None => pivot.output_geometry.whole_range,
      });
    }
    for table in &self.resources.tables {
      let Some(range) = table.range else {
        continue;
      };
      used = Some(match used {
        Some(used) => used.union(range),
        None => range,
      });
    }
    for address in self.metrics.conditions.sparkline_targets() {
      used = Some(used.map_or_else(
        || CellRange::single(address),
        |range| range.union_address(address),
      ));
    }
    for anchor in self
      .resources
      .drawings
      .iter()
      .flat_map(|drawing| drawing.anchors.iter())
    {
      if !anchor.prints_with_sheet() {
        continue;
      }
      let Some(range) = self.drawing_anchor_range(anchor) else {
        continue;
      };
      used = Some(match used {
        Some(used) => used.union(range),
        None => range,
      });
    }
    for shape in self
      .resources
      .object_resources
      .vml_drawings
      .iter()
      .flat_map(|drawing| drawing.shapes.iter())
    {
      if !self.vml_shape_prints_with_sheet(shape) {
        continue;
      }
      let Some(anchor) = shape.anchor else {
        continue;
      };
      used = Some(match used {
        Some(used) => used.union(anchor.cell_range()),
        None => anchor.cell_range(),
      });
    }
    used
  }

  pub(crate) fn vml_shape_prints_with_sheet(
    &self,
    shape: &super::object_resources::VmlShapeModel,
  ) -> bool {
    // pageSetup.cellComments defaults to none. Screen visibility alone does
    // not make a note printable; atEnd notes do not occupy their sheet anchor.
    if shape.hidden
      || shape.object_type.as_deref() == Some("Note")
        && self.page_settings.cell_comments != x::CellCommentsValues::AsDisplayed
    {
      return false;
    }
    // Modern Forms restore controlPr@print (default true) before consulting
    // the VML fallback. A conflicting clientData PrintObject or hidden
    // DrawingML companion cannot override the control setting.
    self
      .control_for_vml_shape(shape)
      .and_then(|control| control.print_with_sheet)
      .unwrap_or(shape.print_object)
  }

  fn drawing_anchor_range(&self, anchor: &super::drawing::DrawingAnchorModel) -> Option<CellRange> {
    match anchor.kind {
      super::drawing::DrawingAnchorKind::TwoCell => {
        let start = marker_address(anchor.from.as_ref()?);
        let end = marker_address(anchor.to.as_ref()?);
        Some(CellRange::new(start, end))
      }
      super::drawing::DrawingAnchorKind::OneCell => {
        let start = marker_address(anchor.from.as_ref()?);
        Some(CellRange::single(start))
      }
      super::drawing::DrawingAnchorKind::Absolute => {
        Some(CellRange::single(CellAddress { col: 1, row: 1 }))
      }
    }
  }

  pub(crate) fn cell_rect(&self, address: CellAddress) -> CellRect {
    self.cell_rect_with_merge(address, true)
  }

  pub(crate) fn cell_rect_with_merge(
    &self,
    address: CellAddress,
    include_merged_cell: bool,
  ) -> CellRect {
    let x_pt = self.geometry.column_offset_pt(address.col) as f32;
    let y_pt = self.geometry.row_offset_pt(address.row);
    let end = if include_merged_cell {
      self
        .merged_range_for_cell(address)
        .filter(|range| range.start == address)
        .map_or(address, |range| range.end)
    } else {
      address
    };
    CellRect {
      x_pt,
      y_pt,
      width_pt: self.geometry.column_range_width_pt(address.col, end.col),
      height_pt: self.geometry.row_range_height_pt(address.row, end.row),
    }
  }

  pub(crate) fn merged_range_for_cell(&self, address: CellAddress) -> Option<CellRange> {
    self
      .merged_ranges()
      .iter()
      .copied()
      .find(|range| range.contains(address))
  }

  pub(super) fn merged_ranges(&self) -> &[CellRange] {
    &self.geometry.merged_ranges
  }

  pub(crate) fn is_covered_merged_cell(&self, address: CellAddress) -> bool {
    self
      .merged_range_for_cell(address)
      .is_some_and(|range| range.start != address)
  }

  pub(crate) fn uses_legacy_excel12_fixed_output_grid(&self) -> bool {
    self.metrics.legacy_excel12_calibri_fixed_output_grid
  }

  pub(crate) fn uses_modern_excel_arial11_cell_text_grid(&self) -> bool {
    self.metrics.modern_excel_arial11_column_grid
  }

  pub(crate) fn uses_modern_excel_arial10_cell_text_grid(&self) -> bool {
    self.metrics.modern_excel_arial_column_grid
  }

  pub(crate) fn uses_printer_cell_text_horizontal_grid(&self) -> bool {
    self.metrics.modern_excel_arial_column_grid
      || self.metrics.modern_excel_arial11_column_grid
      || self.metrics.theme_cell_text_grid
      // Legacy themed sheets also use this text grid when the Normal font
      // realizes their authored column widths on the printer.
      || self.metrics.legacy_themed_column_grid.is_some()
      || self.metrics.unprofiled_excel_font_grid
  }

  pub(super) fn uses_printer_general_number_grid(&self) -> bool {
    self.uses_printer_cell_text_horizontal_grid() || self.uses_legacy_excel12_themed_print_grid()
  }

  pub(super) fn uses_legacy_calibri_default_columns(&self) -> bool {
    self.metrics.uses_legacy_calibri_default_columns()
  }

  pub(crate) fn uses_unprofiled_excel_font_grid(&self) -> bool {
    self.metrics.unprofiled_excel_font_grid
  }

  pub(super) fn uses_normal_font_drawing_marker_grid(&self) -> bool {
    self.metrics.modern_excel_arial_column_grid
      || self.uses_unprofiled_excel_font_grid()
      // Legacy themed sheets with authored column defaults map whole
      // worksheet pixels through the same Normal font device grid.
      || (self.metrics.legacy_excel12_themed_print_grid
        && self.metrics.format.has_authored_column_defaults()
        && self.metrics.theme_column_grid.is_some())
  }

  pub(crate) fn uses_fixed_output_drawing_marker_grid(&self) -> bool {
    self.metrics.theme_column_grid.is_some() || self.metrics.modern_excel_arial_column_grid
  }

  pub(super) fn uses_bounded_chart_markers(&self) -> bool {
    self.uses_fixed_output_drawing_marker_grid() || self.uses_legacy_themed_drawing_marker_grid()
  }

  pub(super) fn uses_mac_excel12_shape_markers(&self) -> bool {
    self.metrics.mac_excel12_shape_markers
  }

  pub(crate) fn uses_legacy_excel12_japanese_fixed_output_profile(&self) -> bool {
    self.metrics.legacy_excel12_japanese_fixed_output_profile
  }

  pub(super) fn uses_legacy_excel12_themed_print_grid(&self) -> bool {
    self.metrics.legacy_excel12_themed_print_grid
  }

  pub(super) fn uses_legacy_themed_drawing_marker_grid(&self) -> bool {
    self.uses_legacy_excel12_themed_print_grid()
      && !self.uses_legacy_excel12_fixed_output_grid()
      && (self.metrics.theme_column_grid.is_some()
        || self.metrics.legacy_themed_column_grid.is_some())
  }

  pub(crate) fn range_rect(&self, range: CellRange) -> CellRect {
    let start = self.cell_rect_with_merge(range.start, false);
    let width_pt = self
      .geometry
      .column_range_width_pt(range.start.col, range.end.col);
    let height_pt = self
      .geometry
      .row_range_height_pt(range.start.row, range.end.row);
    CellRect {
      width_pt,
      height_pt,
      ..start
    }
  }

  pub(crate) fn fixed_output_cell_rect(&self, address: CellAddress, scale: f32) -> CellRect {
    let start = self.fixed_output_cell_rect_with_merge(address, false, scale);
    let end = self
      .merged_range_for_cell(address)
      .filter(|range| range.start == address)
      .map_or(address, |range| range.end);
    CellRect {
      width_pt: self.fixed_output_column_range_width_pt(address.col, end.col, scale),
      height_pt: self.fixed_output_row_range_height_pt(address.row, end.row, scale),
      ..start
    }
  }

  pub(crate) fn fixed_output_range_rect(&self, range: CellRange, scale: f32) -> CellRect {
    let start = self.fixed_output_cell_rect_with_merge(range.start, false, scale);
    CellRect {
      width_pt: self.fixed_output_column_range_width_pt(range.start.col, range.end.col, scale),
      height_pt: self.fixed_output_row_range_height_pt(range.start.row, range.end.row, scale),
      ..start
    }
  }

  pub(crate) fn fixed_output_column_offset_pt(&self, column: u32, scale: f32) -> f32 {
    self
      .geometry
      .fixed_output_column_offset_pt(column, scale, self.uses_printer_cell_column_grid()) as f32
  }

  fn uses_printer_cell_column_grid(&self) -> bool {
    self.metrics.legacy_excel12_calibri_fixed_output_grid
      || self.metrics.legacy_excel12_themed_print_grid
      || self.metrics.modern_excel_arial_column_grid
      || self.metrics.modern_excel_arial11_column_grid
      || self.metrics.theme_column_grid.is_some()
  }

  pub(crate) fn fixed_output_row_offset_pt(&self, row: u32, scale: f32) -> f32 {
    self
      .geometry
      .fixed_output_row_offset_pt(row, scale, self.uses_printer_cell_row_grid())
  }

  fn uses_printer_cell_row_grid(&self) -> bool {
    // Native themed-row controls at 20..200% realize each scaled row before
    // accumulating its position, just like the explicit Arial device grid.
    // Rounding only the accumulated endpoint makes equal rows alternate in
    // height and shifts the borders of subsequent thick automatic rows.
    self.metrics.legacy_excel12_calibri_fixed_output_grid
      || self.metrics.legacy_excel12_themed_print_grid
      || self.metrics.modern_excel_arial_column_grid
      || self.metrics.theme_cell_text_grid
      || self.metrics.unprofiled_excel_font_grid
  }

  pub(crate) fn fixed_output_column_range_width_pt(&self, start: u32, end: u32, scale: f32) -> f32 {
    self.geometry.fixed_output_column_range_width_pt(
      start,
      end,
      scale,
      self.uses_printer_cell_column_grid(),
    )
  }

  pub(crate) fn fixed_output_row_range_height_pt(&self, start: u32, end: u32, scale: f32) -> f32 {
    self.geometry.fixed_output_row_range_height_pt(
      start,
      end,
      scale,
      self.uses_printer_cell_row_grid(),
    )
  }

  pub(crate) fn fixed_output_row_height_pt(&self, row: u32, scale: f32) -> f32 {
    self
      .geometry
      .fixed_output_row_height_pt(row, scale, self.uses_printer_cell_row_grid())
  }

  pub(super) fn print_heading_size_pt(&self, last_printed_row: u32, scale: f32) -> (f32, f32) {
    self
      .metrics
      .print_heading_metrics
      .map_or((0.0, 0.0), |headings| {
        headings.size_pt(last_printed_row, scale)
      })
  }

  pub(crate) fn uses_implicit_chartsheet_print_grid(&self) -> bool {
    self.implicit_chartsheet_print_grid.is_some()
  }

  pub(crate) fn uses_printer_column_pagination(&self) -> bool {
    self.uses_printer_cell_column_grid() && !self.uses_implicit_chartsheet_print_grid()
  }

  pub(crate) fn printer_column_width_at_zoom_pt(&self, column: u32, zoom_percent: f32) -> f32 {
    printer_scaled_extent_pt(
      f64::from(self.column_width_pt(column)),
      f64::from(zoom_percent).round(),
    ) as f32
  }

  pub(crate) fn pagination_column_width_pt(&self, column: u32) -> f32 {
    if let Some(grid) = self
      .implicit_chartsheet_print_grid
      .filter(|grid| !grid.used_for_paint)
    {
      column_width_from_metrics(
        &self.metrics,
        column,
        grid.columns.default_width_pt(&self.metrics.format),
        Some(grid.columns),
      )
    } else {
      self.column_width_pt(column)
    }
  }

  pub(crate) fn pagination_column_range_width_pt(&self, range: CellRange) -> f32 {
    if self
      .implicit_chartsheet_print_grid
      .is_some_and(|grid| !grid.used_for_paint)
    {
      (range.start.col..=range.end.col)
        .map(|column| self.pagination_column_width_pt(column))
        .sum()
    } else {
      self
        .geometry
        .column_range_width_pt(range.start.col, range.end.col)
    }
  }

  pub(crate) fn pagination_row_height_pt(&self, row: u32, scale: f32) -> f32 {
    let Some(grid) = self
      .implicit_chartsheet_print_grid
      .filter(|grid| !grid.used_for_paint)
    else {
      return self.fixed_output_row_height_pt(row, scale);
    };
    let metrics = &self.metrics;
    let format = &metrics.format;
    let default_height = if format.custom_height {
      grid
        .rows
        .print_manual_height_pt(metrics.loaded_default_row_height_pt())
    } else {
      grid.rows.print_height_pt(grid.rows.column_extents)
    };
    let height = match self.row_at(row) {
      None if format.zero_height => 0.0,
      None => default_height,
      Some(row) if row.hidden => 0.0,
      Some(row) if row.custom_height => grid
        .rows
        .print_manual_height_pt(metrics.loaded_manual_row_height_pt(row)),
      Some(row) => row
        .automatic_screen_height_pt
        .map_or(default_height, |height| {
          grid.rows.print_height_from_screen_pixels(
            height * OFFICE_WORKSHEET_FONT_DPI / units::POINTS_PER_INCH,
          )
        }),
    };
    units::quantize_points_to_office_print_grid(height * scale)
  }

  pub(crate) fn pagination_row_range_height_pt(&self, range: CellRange, scale: f32) -> f32 {
    if self
      .implicit_chartsheet_print_grid
      .is_some_and(|grid| !grid.used_for_paint)
    {
      (range.start.row..=range.end.row)
        .map(|row| self.pagination_row_height_pt(row, scale))
        .sum()
    } else {
      self.fixed_output_row_range_height_pt(range.start.row, range.end.row, scale)
    }
  }

  pub(crate) fn fixed_output_centering_width_pt(&self, range: CellRange, scale: f32) -> f32 {
    self.fixed_output_range_rect(range, scale).width_pt
  }

  pub(crate) fn fixed_output_centering_offset_pt(
    &self,
    offset: f32,
    snap_to_half_dot: bool,
  ) -> f32 {
    let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
    let offset_dots = offset / dot;
    // The landscape worksheet divides a whole-dot width difference into
    // two halves. Restore that half-dot value before truncating the origin.
    let offset_dots = if snap_to_half_dot {
      (offset_dots * 2.0).round() / 2.0
    } else {
      offset_dots + 1.0e-4
    };
    offset_dots.floor() * dot - 8.0 * dot
  }

  fn fixed_output_cell_rect_with_merge(
    &self,
    address: CellAddress,
    include_merged_cell: bool,
    scale: f32,
  ) -> CellRect {
    let x_pt = self.fixed_output_column_offset_pt(address.col, scale);
    let y_pt = self.fixed_output_row_offset_pt(address.row, scale);
    let end = if include_merged_cell {
      self
        .merged_range_for_cell(address)
        .filter(|range| range.start == address)
        .map_or(address, |range| range.end)
    } else {
      address
    };
    CellRect {
      x_pt,
      y_pt,
      width_pt: self.fixed_output_column_range_width_pt(address.col, end.col, scale),
      height_pt: self.fixed_output_row_range_height_pt(address.row, end.row, scale),
    }
  }

  pub(super) fn drawing_screen_size_pt(&self, size: [u32; 2], scale: f32) -> [f32; 2] {
    let axes = self
      .metrics
      .normal_font_device_grid()
      .map(NormalFontDeviceGrid::axes);
    std::array::from_fn(|i| {
      axes
        .and_then(|grid| {
          fixed_output_drawing_screen_offset_pt(f64::from(size[i]), grid[i], None, scale)
        })
        .unwrap_or_else(|| {
          units::quantize_points_to_office_print_grid(
            size[i] as f32 * units::POINTS_PER_INCH / OFFICE_WORKSHEET_FONT_DPI * scale,
          )
        })
    })
  }

  pub(super) fn trace_anchor(&self, at: CellAddress, scale: f32) -> CellRect {
    let mut rect = self.fixed_output_cell_rect_with_merge(at, false, scale);
    // Excel divides the integer worksheet dimensions before converting the
    // offset to the printer grid. A 99-pixel column anchors at pixel 24.
    let width = self
      .theme_drawing_screen_column_width_pt(at.col)
      .or_else(|| self.modern_excel_arial_drawing_screen_column_width_pt(at.col));
    let height = self.drawing_screen_row_height_pt(at.row);
    let pixels =
      |extent: Option<f32>| extent.map(|value| drawing_screen_pixels(value).round() as u32);
    let [x, y] = self.drawing_screen_size_pt(
      [
        pixels(width).unwrap_or_default() / 4,
        pixels(height).unwrap_or_default() / 2,
      ],
      scale,
    );
    rect.x_pt += if width.is_some() {
      x
    } else {
      rect.width_pt * 0.25
    };
    rect.y_pt += if height.is_some() {
      y
    } else {
      rect.height_pt * 0.5
    };
    rect.width_pt = 0.;
    rect.height_pt = 0.;
    rect
  }

  // MS-XLS OfficeArtClientAnchorSheet stores 1/1024 of a column and
  // 1/256 of a row, measured on the worksheet before printer scaling.
  pub(super) fn binary_drawing_marker(
    &self,
    col: u16,
    dx: u16,
    row: u16,
    dy: u16,
  ) -> super::drawing::DrawingMarkerModel {
    let [x, y] = self.binary_marker_offsets_px([col, dx, row, dy]);
    // The BIFF host caches whole worksheet pixels before mapping
    // the offset through the Normal font's device ratio.
    super::drawing::DrawingMarkerModel {
      column: i32::from(col),
      column_offset_emu: drawing_screen_emu(x.round()),
      row: i32::from(row),
      row_offset_emu: drawing_screen_emu(y.round()),
    }
  }

  pub(super) fn binary_marker_offsets_px(&self, [col, dx, row, dy]: [u16; 4]) -> [f64; 2] {
    let c = u32::from(col) + 1;
    let r = u32::from(row) + 1;
    let width = self
      .theme_drawing_screen_column_width_pt(c)
      .unwrap_or_else(|| self.column_width_pt(c));
    let height = self
      .drawing_screen_row_height_pt(r)
      .unwrap_or_else(|| self.row_height_pt(r));
    [
      drawing_screen_pixels(width) * f64::from(dx as i16) / 1024.,
      drawing_screen_pixels(height) * f64::from(dy as i16) / 256.,
    ]
  }

  pub(crate) fn marker_position_pt(
    &self,
    marker: &super::drawing::DrawingMarkerModel,
  ) -> (f32, f32) {
    let column = u32::try_from(marker.column).unwrap_or(0).saturating_add(1);
    let row = u32::try_from(marker.row).unwrap_or(0).saturating_add(1);
    let base = self.cell_rect(CellAddress { col: column, row });
    let x_pt = if self.metrics.legacy_excel12_calibri_fixed_output_grid {
      legacy_excel12_calibri_marker_x_pt(marker.column, marker.column_offset_emu)
    } else {
      base.x_pt + units::emu_to_points(marker.column_offset_emu)
    };
    (
      x_pt,
      base.y_pt + units::emu_to_points(marker.row_offset_emu),
    )
  }

  pub(crate) fn fixed_output_drawing_row_offset_pt(&self, row: u32, scale: f32) -> f32 {
    self.geometry.fixed_output_drawing_row_offset_pt(
      row,
      scale,
      self.metrics.legacy_excel12_calibri_fixed_output_grid,
    )
  }

  pub(crate) fn fixed_output_drawing_marker_position_pt(
    &self,
    marker: &super::drawing::DrawingMarkerModel,
    scale: f32,
  ) -> (f32, f32) {
    let font_device_grid = self.uses_normal_font_drawing_marker_grid();
    if font_device_grid || self.metrics.theme_column_grid.is_some() {
      let column = u32::try_from(marker.column).unwrap_or(0).saturating_add(1);
      let row = u32::try_from(marker.row).unwrap_or(0).saturating_add(1);
      let column_offset_pt = units::emu_to_points(marker.column_offset_emu);
      let row_offset_pt = units::emu_to_points(marker.row_offset_emu);
      let font_grid = font_device_grid
        .then(|| self.metrics.normal_font_device_grid())
        .flatten();
      let x_pt = self.fixed_output_column_offset_pt(column, scale)
        + font_grid
          .and_then(|grid| {
            fixed_output_drawing_marker_font_offset_pt(
              marker.column_offset_emu,
              (grid.screen_width_px, grid.printer_width_px),
              scale,
            )
          })
          .unwrap_or_else(|| {
            fixed_output_drawing_marker_offset_pt(
              column_offset_pt,
              self
                .theme_drawing_screen_column_width_pt(column)
                .or_else(|| self.modern_excel_arial_drawing_screen_column_width_pt(column)),
              self.fixed_output_column_range_width_pt(column, column, scale),
              scale,
            )
          });
      let y_pt = self.fixed_output_row_offset_pt(row, scale)
        + if font_device_grid {
          font_grid
            .and_then(|grid| {
              fixed_output_drawing_marker_font_offset_pt(
                marker.row_offset_emu,
                (grid.screen_height_px, grid.printer_height_px),
                scale,
              )
            })
            .unwrap_or_else(|| {
              fixed_output_drawing_marker_offset_pt(
                row_offset_pt,
                self.drawing_screen_row_height_pt(row),
                self.fixed_output_row_range_height_pt(row, row, scale),
                scale,
              )
            })
        } else {
          row_offset_pt * scale
        };
      return (x_pt, y_pt);
    }
    let (x, _) = self.marker_position_pt(marker);
    let row = u32::try_from(marker.row).unwrap_or(0).saturating_add(1);
    (
      x * scale,
      self.fixed_output_drawing_row_offset_pt(row, scale)
        + units::emu_to_points(marker.row_offset_emu) * scale,
    )
  }

  pub(crate) fn fixed_output_bounded_drawing_marker_position_pt(
    &self,
    marker: &super::drawing::DrawingMarkerModel,
    scale: f32,
  ) -> Option<(f32, f32)> {
    let column = u32::try_from(marker.column).unwrap_or(0).saturating_add(1);
    let row = u32::try_from(marker.row).unwrap_or(0).saturating_add(1);
    let marker_offset = |offset, screen_extent, grid| {
      // Excel clamps the integer 192-DPI marker to its cell, maps it
      // through the Normal font's device ratio, then restores the fraction.
      // Offsets beyond the cell can therefore still move within a pixel.
      fixed_output_drawing_screen_offset_pt(
        drawing_marker_screen_pixels(offset),
        grid,
        Some(drawing_screen_pixels(screen_extent)),
        scale,
      )
    };
    let legacy_columns = self.metrics.legacy_themed_column_grid;
    let screen_extents = self
      .metrics
      .theme_column_grid
      .or(legacy_columns)
      .and_then(|grid| self.metrics.screen_column_width_pt(column, grid))
      .or_else(|| self.modern_excel_arial_drawing_screen_column_width_pt(column))
      .zip(self.drawing_screen_row_height_pt(row));
    let device_grid = self.metrics.normal_font_device_grid().or_else(|| {
      legacy_columns.and_then(|columns| self.metrics.normal_font_device_grid_for_columns(columns))
    });
    let offsets = screen_extents
      .zip(device_grid)
      .and_then(|((width, height), grid)| {
        let [x_grid, y_grid] = grid.axes();
        marker_offset(marker.column_offset_emu, width, x_grid).zip(marker_offset(
          marker.row_offset_emu,
          height,
          y_grid,
        ))
      });
    offsets.map(|(x, y)| {
      (
        self.fixed_output_column_offset_pt(column, scale) + x,
        self.fixed_output_row_offset_pt(row, scale) + y,
      )
    })
  }

  pub(super) fn bounded_print_extent_marker_position_pt(
    &self,
    marker: &super::drawing::DrawingMarkerModel,
  ) -> Option<(f32, f32)> {
    let (x, y) = self.fixed_output_bounded_drawing_marker_position_pt(marker, 1.0)?;
    let address = marker_address(marker);
    let cell = self.cell_rect_with_merge(address, false);
    // Pagination uses logical worksheet columns and rows. Keep the bounded
    // device offset within that cell's coordinate origin at nominal size.
    Some((
      cell.x_pt + (x - self.fixed_output_column_offset_pt(address.col, 1.0)),
      cell.y_pt + (y - self.fixed_output_row_offset_pt(address.row, 1.0)),
    ))
  }

  fn modern_excel_arial_drawing_screen_column_width_pt(&self, column: u32) -> Option<f32> {
    let model = self
      .metrics
      .columns
      .iter()
      .find(|model| column >= model.first && column <= model.last)?;
    if model.hidden {
      return None;
    }
    model.width.map(|width| {
      stored_column_width_to_screen_pixels(width, 15) * units::POINTS_PER_INCH
        / OFFICE_WORKSHEET_FONT_DPI
    })
  }

  fn theme_drawing_screen_column_width_pt(&self, column: u32) -> Option<f32> {
    self
      .metrics
      .screen_column_width_pt(column, self.metrics.theme_column_grid?)
  }

  fn drawing_screen_row_height_pt(&self, row: u32) -> Option<f32> {
    let Some(model) = self.row_at(row) else {
      return self.metrics.default_drawing_screen_row_height_pt;
    };
    self.drawing_screen_row_model_height_pt(model)
  }

  fn drawing_screen_row_model_height_pt(&self, model: &CalcRow) -> Option<f32> {
    if model.hidden {
      return None;
    }
    if model.custom_height {
      model.height.map(|height| {
        worksheet_device_manual_row_height_pt(self.metrics.views.load_manual_row_height_pt(height))
      })
    } else if row_uses_custom_default_height(
      self.metrics.format.custom_height,
      self.metrics.format.default_row_height,
      model.height,
    ) {
      self.metrics.default_drawing_screen_row_height_pt
    } else {
      model.automatic_screen_height_pt
    }
  }

  fn drawing_screen_grid(&self) -> Option<&DrawingScreenGrid> {
    self
      .geometry
      .drawing_screen_grid
      .get_or_init(|| self.build_drawing_screen_grid())
      .as_ref()
  }

  fn build_drawing_screen_grid(&self) -> Option<DrawingScreenGrid> {
    // VML group frames and BIFF chart layout address the worksheet screen grid.
    // Build its spans lazily only for sheets that need these coordinates.
    self.metrics.theme_column_grid?;
    let default_height = self.metrics.default_drawing_screen_row_height_pt?;
    let implicit_height = if self.metrics.format.zero_height {
      0.0
    } else {
      default_height
    };
    let mut columns = DrawingScreenAxis::default();
    for column in 1..=XLSX_MAX_COLUMN {
      columns.push(
        column,
        1,
        self
          .theme_drawing_screen_column_width_pt(column)
          .unwrap_or(0.0),
      );
    }
    let mut rows = DrawingScreenAxis::default();
    let mut next = 1;
    for &(row, position) in self.row_positions.iter() {
      if row < next || row > XLSX_MAX_ROW {
        continue;
      }
      rows.push(next, row - next, implicit_height);
      let model = &self.rows[position];
      if !model.hidden {
        let height = self
          .drawing_screen_row_model_height_pt(model)
          .unwrap_or(default_height);
        rows.push(row, 1, height);
      }
      next = row + 1;
    }
    rows.push(next, XLSX_MAX_ROW + 1 - next, implicit_height);
    Some(DrawingScreenGrid { columns, rows })
  }

  pub(super) fn fixed_output_vml_client_picture_rect_pt(
    &self,
    anchor: super::object_resources::VmlClientAnchor,
    scale: f32,
    grid: VmlPictureAnchorGrid,
  ) -> Option<CellRect> {
    let coordinates = |col: u32, row: u32, x, y| {
      let column = col.saturating_add(1);
      let row = row.saturating_add(1);
      if matches!(grid, VmlPictureAnchorGrid::LegacySnapshot) {
        Some(self.fixed_output_vml_legacy_picture_position_pt(column, row, x, y, scale))
      } else {
        self.fixed_output_vml_screen_position_pt(
          (column, f64::from(x)),
          (row, f64::from(y)),
          scale,
          matches!(grid, VmlPictureAnchorGrid::OlePreview),
        )
      }
    };
    let (left, top) = coordinates(
      anchor.from_col,
      anchor.from_row,
      anchor.from_col_offset_px,
      anchor.from_row_offset_px,
    )?;
    let (right, bottom) = coordinates(
      anchor.to_col,
      anchor.to_row,
      anchor.to_col_offset_px,
      anchor.to_row_offset_px,
    )?;
    Some(CellRect {
      x_pt: left,
      y_pt: top,
      width_pt: right - left,
      height_pt: bottom - top,
    })
  }

  fn fixed_output_vml_legacy_picture_position_pt(
    &self,
    column: u32,
    row: u32,
    x_px: i32,
    y_px: i32,
    scale: f32,
  ) -> (f32, f32) {
    // Legacy Calibri snapshots use the implicit column's 51pt screen span
    // and 417 printer dots for offsets even inside resized columns. Round
    // and limit each offset at nominal size before applying printer zoom.
    let default_printer_width = units::quantize_points_to_office_print_grid(
      OFFICE_LEGACY_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT,
    );
    let screen_pixel_pt = units::POINTS_PER_INCH / OFFICE_WORKSHEET_FONT_DPI;
    let x = units::quantize_points_to_office_print_grid(
      x_px as f32 * screen_pixel_pt * default_printer_width / 51.0,
    )
    .min(self.fixed_output_column_range_width_pt(column, column, 1.0));
    let y = units::quantize_points_to_office_print_grid(y_px as f32 * screen_pixel_pt)
      .min(self.fixed_output_row_height_pt(row, 1.0));
    (
      self.fixed_output_column_offset_pt(column, scale) + x * scale,
      self.fixed_output_row_offset_pt(row, scale) + y * scale,
    )
  }

  // Legacy chart auto-layout runs on the worksheet screen grid before
  // the host maps the two cell markers to the printer.
  pub(super) fn drawing_screen_extent_px(
    &self,
    anchor: &super::drawing::DrawingAnchorModel,
  ) -> Option<[f32; 2]> {
    self.drawing_screen_span_px(anchor.from.as_ref()?, anchor.to.as_ref()?)
  }

  pub(super) fn autofit_text_origin(
    &self,
    anchor: &super::drawing::DrawingAnchorModel,
    insets_emu: [i64; 2],
  ) -> Option<super::drawing::DrawingMarkerModel> {
    let start = anchor.from.as_ref()?;
    let [width, height] = self.drawing_screen_extent_px(anchor)?;
    let grid = self.drawing_screen_grid()?;
    let (column, column_offset_emu) =
      grid
        .columns
        .fit_insets(start.column, start.column_offset_emu, width, insets_emu[0])?;
    let (row, row_offset_emu) =
      grid
        .rows
        .fit_insets(start.row, start.row_offset_emu, height, insets_emu[1])?;
    Some(super::drawing::DrawingMarkerModel {
      column,
      column_offset_emu,
      row,
      row_offset_emu,
    })
  }

  pub(super) fn drawing_screen_span_px(
    &self,
    from: &super::drawing::DrawingMarkerModel,
    to: &super::drawing::DrawingMarkerModel,
  ) -> Option<[f32; 2]> {
    let origin = self.drawing_origin_span_px(from, to)?;
    let size = [
      origin[0] + drawing_marker_screen_pixels(to.column_offset_emu)
        - drawing_marker_screen_pixels(from.column_offset_emu),
      origin[1] + drawing_marker_screen_pixels(to.row_offset_emu)
        - drawing_marker_screen_pixels(from.row_offset_emu),
    ]
    .map(|v| v.round() as f32);
    size.iter().all(|&v| v > 0.).then_some(size)
  }

  pub(super) fn drawing_origin_span_px(
    &self,
    from: &super::drawing::DrawingMarkerModel,
    to: &super::drawing::DrawingMarkerModel,
  ) -> Option<[f64; 2]> {
    let grid = self.drawing_screen_grid()?;
    let position = |m: &super::drawing::DrawingMarkerModel| {
      let address = marker_address(m);
      [
        grid.columns.origin_px(address.col),
        grid.rows.origin_px(address.row),
      ]
    };
    let start = position(from);
    let end = position(to);
    Some(std::array::from_fn(|i| end[i] - start[i]))
  }

  pub(super) fn bounded_drawing_span_px(
    &self,
    from: &super::drawing::DrawingMarkerModel,
    to: &super::drawing::DrawingMarkerModel,
  ) -> Option<[f64; 2]> {
    let grid = self.drawing_screen_grid()?;
    // Like the printer mapping, clamp only the whole-pixel part of
    // each offset. A resized cell can be shorter than the saved marker.
    let bounded = |axis: &DrawingScreenAxis, cell: u32, emu: i64| {
      let limit = axis.origin_px(cell.saturating_add(1)) - axis.origin_px(cell);
      let px = drawing_marker_screen_pixels(emu);
      px.round().min(limit) + (px - px.round())
    };
    let offsets = |m: &super::drawing::DrawingMarkerModel| {
      let address = marker_address(m);
      [
        bounded(&grid.columns, address.col, m.column_offset_emu),
        bounded(&grid.rows, address.row, m.row_offset_emu),
      ]
    };
    let origin = self.drawing_origin_span_px(from, to)?;
    let start = offsets(from);
    let end = offsets(to);
    Some(std::array::from_fn(|i| origin[i] + end[i] - start[i]))
  }

  pub(super) fn fixed_output_vml_group_rect_pt(
    &self,
    rect: CellRect,
    scale: f32,
  ) -> Option<CellRect> {
    let grid = self.drawing_screen_grid()?;
    let position = |x, y| {
      self.fixed_output_vml_screen_position_pt(
        grid.columns.cell_at(x)?,
        grid.rows.cell_at(y)?,
        scale,
        false,
      )
    };
    let (left, top) = position(rect.x_pt, rect.y_pt)?;
    let (right, bottom) = position(rect.x_pt + rect.width_pt, rect.y_pt + rect.height_pt)?;
    Some(CellRect {
      x_pt: left,
      y_pt: top,
      width_pt: right - left,
      height_pt: bottom - top,
    })
  }

  fn fixed_output_vml_screen_position_pt(
    &self,
    (column, x_px): (u32, f64),
    (row, y_px): (u32, f64),
    scale: f32,
    ole_preview: bool,
  ) -> Option<(f32, f32)> {
    let [x_grid, mut y_grid] = self.metrics.normal_font_device_grid()?.axes();
    if ole_preview && let Some(screen_height) = self.metrics.default_drawing_screen_row_height_pt {
      // VML-only OLE previews retain offsets in 192-DPI worksheet pixels.
      // The vertical offsets follow the full default row (34 worksheet vs
      // 103 printer dots in the native anchor and zoom controls).
      let printer_height = self.geometry.default_visible_row_height_pt;
      let row_grid = (
        drawing_screen_pixels(screen_height).round() as u32,
        (printer_height * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round() as u32,
      );
      if row_grid.0 > 0 && row_grid.1 > 0 {
        y_grid = row_grid;
      }
    }
    let offset = |pixels, grid| fixed_output_drawing_screen_offset_pt(pixels, grid, None, scale);
    let x =
      offset(x_px, x_grid)?.min(self.fixed_output_column_range_width_pt(column, column, scale));
    let y = offset(y_px, y_grid)?.min(self.fixed_output_row_height_pt(row, scale));
    Some((
      self.fixed_output_column_offset_pt(column, scale) + x,
      self.fixed_output_row_offset_pt(row, scale) + y,
    ))
  }

  pub(super) fn vml_shape_rect_pt(
    &self,
    shape: &super::object_resources::VmlShapeModel,
    anchor_end_padding_pt: f32,
  ) -> Option<(f32, f32, f32, f32)> {
    // Modern worksheet OLE/control records pair their Choice objectPr anchor
    // with the VML preview by shapeId. Apache POI deliberately prefers that
    // copy over the anchorless AlternateContent fallback. Only when no modern
    // object anchor exists does the VML ClientData/CSS snapshot own placement.
    if let Some(rect) = self.object_anchor_rect_pt(shape) {
      return Some(rect);
    }
    // Spreadsheet VML ClientData anchors are the cell-relative placement
    // authority. The CSS margin box is a cached absolute snapshot and can
    // disagree after Excel has recalculated column/row geometry. LibreOffice's
    // ShapeAnchor::calcAnchorRectEmu likewise uses the ClientData from/to cells
    // for ANCHOR_VML and falls back only when no client anchor is available.
    shape
      .anchor
      .and_then(|anchor| self.vml_anchor_rect(shape, anchor, anchor_end_padding_pt))
      .or_else(|| {
        shape
          .style
          .as_deref()
          .and_then(super::object_resources::vml_style_rect)
      })
  }

  fn vml_anchor_rect(
    &self,
    shape: &super::object_resources::VmlShapeModel,
    anchor: super::object_resources::VmlClientAnchor,
    anchor_end_padding_pt: f32,
  ) -> Option<(f32, f32, f32, f32)> {
    let x1 = self.vml_anchor_x(shape, anchor.from_col, anchor.from_col_offset_px);
    let y1 = self.vml_anchor_y(shape, anchor.from_row, anchor.from_row_offset_px);
    let x2 = self.vml_anchor_x(shape, anchor.to_col, anchor.to_col_offset_px);
    let y2 = self.vml_anchor_y(shape, anchor.to_row, anchor.to_row_offset_px);
    if x2 < x1 || y2 < y1 {
      return None;
    }
    Some((
      x1,
      y1,
      x2 - x1 + anchor_end_padding_pt,
      y2 - y1 + anchor_end_padding_pt,
    ))
  }

  fn vml_anchor_x(
    &self,
    shape: &super::object_resources::VmlShapeModel,
    zero_based_col: u32,
    offset_px: i32,
  ) -> f32 {
    let col = zero_based_col.saturating_add(1);
    let cell = self.cell_rect(CellAddress { col, row: 1 });
    let next_cell = self.cell_rect(CellAddress {
      col: col.saturating_add(1),
      row: 1,
    });
    let x = cell.x_pt + self.vml_anchor_offset_pt(shape, offset_px, true);
    x.min(next_cell.x_pt - units::twips_to_points(1.0))
  }

  fn vml_anchor_y(
    &self,
    shape: &super::object_resources::VmlShapeModel,
    zero_based_row: u32,
    offset_px: i32,
  ) -> f32 {
    let row = zero_based_row.saturating_add(1);
    let cell = self.cell_rect(CellAddress { col: 1, row });
    let next_cell = self.cell_rect(CellAddress {
      col: 1,
      row: row.saturating_add(1),
    });
    let y = cell.y_pt + self.vml_anchor_offset_pt(shape, offset_px, false);
    y.min(next_cell.y_pt - units::twips_to_points(1.0))
  }

  pub(crate) fn object_anchor_rect_pt(
    &self,
    shape: &super::object_resources::VmlShapeModel,
  ) -> Option<(f32, f32, f32, f32)> {
    let anchor = self.metrics.objects.anchor_for_vml_shape(shape)?;
    let [from, to] = anchor.markers();
    let (x1, y1) = self.marker_position_pt(&from);
    let (x2, y2) = self.marker_position_pt(&to);
    Some((x1.min(x2), y1.min(y2), (x2 - x1).abs(), (y2 - y1).abs()))
  }

  pub(crate) fn fixed_output_control_geometry(
    &self,
    shape: &super::object_resources::VmlShapeModel,
    scale: f32,
  ) -> Option<FixedOutputControlGeometry> {
    let [from, to] = if let Some(anchor) = self.metrics.objects.anchor_for_vml_shape(shape) {
      anchor.markers()
    } else if self.uses_legacy_excel12_vml_control_snapshot_grid()
      && shape.object_type.as_deref() == Some("Checkbox")
    {
      shape.anchor?.control_markers()?
    } else {
      return None;
    };
    self.printed_control_geometry(&from, &to, scale)
  }

  pub(super) fn drawing_control_geometry(
    &self,
    anchor: &super::drawing::DrawingAnchorModel,
    scale: f32,
  ) -> Option<FixedOutputControlGeometry> {
    self.printed_control_geometry(anchor.from.as_ref()?, anchor.to.as_ref()?, scale)
  }

  fn printed_control_geometry(
    &self,
    from: &super::drawing::DrawingMarkerModel,
    to: &super::drawing::DrawingMarkerModel,
    scale: f32,
  ) -> Option<FixedOutputControlGeometry> {
    let (from, to, percentage) = self.fixed_output_control_axes(from, to, scale)?;
    fixed_output_control_geometry_from_axes(from, to, percentage)
  }

  pub(super) fn fixed_output_object_picture_rect_pt(
    &self,
    anchor: &ObjectAnchorModel,
    scale: f32,
  ) -> Option<CellRect> {
    let [from, to] = anchor.markers();
    let (from, to, percentage) = self.fixed_output_control_axes(&from, &to, scale)?;
    projected_control_anchor_rect(from, to, percentage).map(|(rect, _)| rect)
  }

  pub(super) fn control_for_vml_shape(
    &self,
    shape: &super::object_resources::VmlShapeModel,
  ) -> Option<&ControlModel> {
    self.metrics.objects.control_for_vml_shape(shape)
  }

  fn fixed_output_control_axes(
    &self,
    from: &super::drawing::DrawingMarkerModel,
    to: &super::drawing::DrawingMarkerModel,
    scale: f32,
  ) -> Option<([ControlAnchorAxis; 2], [ControlAnchorAxis; 2], u32)> {
    let grid = self.metrics.normal_font_device_grid().or_else(|| {
      // The Forms anchor stores whole worksheet pixels even when ordinary
      // DrawingML markers on the explicit Calibri profile use cell ratios.
      self
        .metrics
        .modern_excel_explicit_calibri_grid
        .then(|| {
          self
            .metrics
            .normal_font_device_grid_for_columns(PrinterColumnGrid {
              screen_digit_width_px: OFFICE_CALIBRI_11_SCREEN_DIGIT_WIDTH_PX,
              printer_digit_width_pt: OFFICE_CALIBRI_11_EXPLICIT_DIGIT_WIDTH_PT,
            })
        })
        .flatten()
    })?;
    if !scale.is_finite() || scale <= 0.0 {
      return None;
    }
    let percentage = (scale * 100.0).round() as u32;
    if percentage == 0 {
      return None;
    }
    let endpoint = |marker: &super::drawing::DrawingMarkerModel| {
      let column = u32::try_from(marker.column).ok()?.checked_add(1)?;
      let row = u32::try_from(marker.row).ok()?.checked_add(1)?;
      Some([
        fixed_output_control_axis(
          marker.column_offset_emu,
          (grid.screen_width_px, grid.printer_width_px),
          self.fixed_output_column_range_width_pt(column, column, 1.0),
          (
            self.fixed_output_column_offset_pt(column, scale),
            self.fixed_output_column_range_width_pt(column, column, scale),
          ),
          percentage,
        )?,
        fixed_output_control_axis(
          marker.row_offset_emu,
          (grid.screen_height_px, grid.printer_height_px),
          self.fixed_output_row_range_height_pt(row, row, 1.0),
          (
            self.fixed_output_row_offset_pt(row, scale),
            self.fixed_output_row_range_height_pt(row, row, scale),
          ),
          percentage,
        )?,
      ])
    };
    Some((endpoint(from)?, endpoint(to)?, percentage))
  }

  pub(crate) fn column_width_pt(&self, column: u32) -> f32 {
    self.geometry.column_width_pt(column)
  }

  pub(super) fn neighboring_visible_column(&self, column: u32, ascending: bool) -> Option<u32> {
    let offsets = &self.geometry.column_offsets_pt;
    // Hidden and zero-width columns repeat the same boundary. Search the
    // offsets directly so long runs of hidden columns need only one lookup.
    if ascending {
      let remaining = offsets.get(column as usize..)?;
      let origin = *remaining.first()?;
      let next = remaining.partition_point(|&offset| offset <= origin);
      (next < remaining.len()).then_some(column + next as u32)
    } else {
      let preceding = offsets.get(..column as usize)?;
      let origin = *preceding.last()?;
      let previous = preceding.partition_point(|&offset| offset < origin);
      (previous != 0).then_some(previous as u32)
    }
  }

  pub(crate) fn row_height_pt(&self, row_index: u32) -> f32 {
    self.geometry.row_height_pt(row_index)
  }

  pub(super) fn range_has_visible_cells(&self, range: CellRange) -> bool {
    if self
      .geometry
      .column_range_width_pt(range.start.col, range.end.col)
      == 0.0
    {
      return false;
    }
    // Test the actual heights. Subtracting two accumulated f32 offsets
    // can give a hidden row a small nonzero height far down the sheet.
    let rows = &self.geometry.row_overrides;
    let first = rows.partition_point(|r| r.index < range.start.row);
    let end = rows.partition_point(|r| r.index <= range.end.row);
    (self.geometry.default_row_height_pt > 0.0
      && end - first < (range.end.row - range.start.row + 1) as usize)
      || rows[first..end].iter().any(|r| r.height_pt > 0.0)
  }

  pub(crate) fn default_text_line_height_pt(&self) -> f32 {
    if self.metrics.format.custom_height
      && let Some(grid) = self.metrics.custom_row_print_grid
    {
      // A manual sheet default sizes otherwise unspecified rows. It does not
      // enlarge text line spacing: Office keeps the same wrapped baselines
      // when defaultRowHeight changes from 15 to 20 points.
      return grid.normal_print_height_px * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
    }
    self.geometry.default_visible_row_height_pt
  }

  pub(crate) fn row_has_custom_height(&self, row_index: u32) -> bool {
    self
      .row_positions
      .binary_search_by_key(&row_index, |(index, _)| *index)
      .ok()
      .map_or(self.metrics.format.custom_height, |position| {
        self.rows[self.row_positions[position].1].custom_height
      })
  }

  pub(crate) fn vml_anchor_offset_pt(
    &self,
    shape: &super::object_resources::VmlShapeModel,
    value: i32,
    horizontal: bool,
  ) -> f32 {
    let legacy_snapshot_grid = self.metrics.legacy_excel12_vml_control_snapshot_grid
      || self.uses_legacy_excel12_vml_picture_snapshot_grid(shape);
    if !legacy_snapshot_grid
      && shape
        .object_type
        .as_deref()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("Shape"))
      && let Some(grid) = self.metrics.normal_font_device_grid()
    {
      // Ordinary VML vectors cache whole 192dpi worksheet pixels. Convert
      // them through the Normal font with MulDiv rounding before the caller
      // applies the continuous print scale. Native offset/scale controls
      // distinguish this from both CSS pixels and a second device rounding.
      let (screen, printer) = if horizontal {
        (grid.screen_width_px, grid.printer_width_px)
      } else {
        (grid.screen_height_px, grid.printer_height_px)
      };
      return (f64::from(value) * f64::from(printer) / f64::from(screen)).round() as f32
        * units::POINTS_PER_INCH
        / units::OFFICE_FIXED_OUTPUT_DPI;
    }
    let dpi = if legacy_snapshot_grid {
      200.0
    } else {
      units::CSS_PIXELS_PER_INCH
    };
    value as f32 * units::POINTS_PER_INCH / dpi
  }

  pub(crate) fn uses_legacy_excel12_vml_control_snapshot_grid(&self) -> bool {
    self.metrics.legacy_excel12_vml_control_snapshot_grid
  }

  pub(crate) fn uses_legacy_excel12_vml_picture_snapshot_grid(
    &self,
    shape: &super::object_resources::VmlShapeModel,
  ) -> bool {
    self.metrics.legacy_excel12_calibri_fixed_output_grid
      && (shape.auto_size_picture || self.control_for_vml_shape(shape).is_some())
      && shape
        .object_type
        .as_deref()
        .is_some_and(|object_type| object_type.eq_ignore_ascii_case("Pict"))
      && self.metrics.objects.anchor_for_vml_shape(shape).is_none()
  }

  pub(crate) fn cell_at(&self, address: CellAddress) -> Option<&CalcCell> {
    let &(row, cell) = self.cell_positions.get(&address)?;
    self.rows.get(row)?.cells.get(cell)
  }

  pub(super) fn center_across_end_column(&self, start: CellAddress, styles: &StylesCatalog) -> u32 {
    self
      .geometry
      .center_across_end_column(start, styles, |address| self.cell_at(address))
  }

  pub(super) fn row_at(&self, row: u32) -> Option<&CalcRow> {
    let position = self
      .row_positions
      .partition_point(|(index, _)| *index < row);
    let (_, position) = self
      .row_positions
      .get(position)
      .filter(|(index, _)| *index == row)?;
    self.rows.get(*position)
  }

  pub(crate) fn effective_cell_style_index_at(&self, address: CellAddress) -> Option<u32> {
    // A serialized <c> without s uses XF zero, even inside a styled row or
    // column. Only absent cells inherit row/column formatting in Excel.
    self.cell_at(address).and_then(|cell| cell.style_index)
  }

  pub(crate) fn cell_at_mut(&mut self, address: CellAddress) -> Option<&mut CalcCell> {
    let &(row, cell) = self.cell_positions.get(&address)?;
    self.rows.get_mut(row)?.cells.get_mut(cell)
  }

  pub(crate) fn rows_intersecting_print_area(
    &self,
    area: CellRange,
  ) -> impl Iterator<Item = (u32, &CalcRow)> {
    let first_row = self
      .geometry
      .merged_ranges
      .iter()
      .filter(|merged| merged.intersects(area))
      .map(|merged| merged.start.row)
      .fold(area.start.row, u32::min);
    let start = self
      .row_positions
      .partition_point(|(row, _)| *row < first_row);
    let end = self
      .row_positions
      .partition_point(|(row, _)| *row <= area.end.row);
    self.row_positions[start..end]
      .iter()
      .filter_map(|(row_index, position)| self.rows.get(*position).map(|row| (*row_index, row)))
  }

  pub(crate) fn column_style_index(&self, column: u32) -> Option<u32> {
    self
      .metrics
      .column_at(column)
      .and_then(|model| model.style_index)
  }

  pub(crate) fn row_style_index(&self, row_index: u32) -> Option<u32> {
    let position = self
      .row_positions
      .binary_search_by_key(&row_index, |(index, _)| *index)
      .ok()?;
    self.rows[self.row_positions[position].1].style_index
  }

  pub(super) fn fixed_output_row_lower_grid(&self) -> Option<FixedOutputRowLowerGrid> {
    let grid = self
      .metrics
      .custom_row_print_grid
      .or(self.metrics.automatic_row_grid)?;
    Some(FixedOutputRowLowerGrid {
      normal_screen_lower_px: grid.normal_screen_lower_px?,
      normal_printer_lower_px: grid.normal_print_lower_px?,
      inherited_screen_descent_px: grid.column_baseline_descent_px,
    })
  }

  pub(super) fn fixed_output_screen_font_lower_extent(
    &self,
    style_index: Option<u32>,
    styles: &StylesCatalog,
  ) -> Option<f32> {
    if let Some(result) = self
      .geometry
      .fixed_output_screen_font_lower_extents
      .borrow()
      .get(&style_index)
      .copied()
    {
      return result;
    }
    let style = styles.text_style_for_cell(style_index);
    let char_set = if styles.font_charset_for_cell(style_index) == Some(2) {
      2
    } else {
      0
    };
    let result = screen_font_has_row_baseline(&style)
      .then(|| automatic_text_font_row_extents(&style, char_set).map(|font| font.descent_px))
      .flatten();
    self
      .geometry
      .fixed_output_screen_font_lower_extents
      .borrow_mut()
      .insert(style_index, result);
    result
  }

  pub(super) fn fixed_output_row_lower_extent(
    &self,
    row_index: u32,
    scale: f32,
    measure: impl FnOnce(&CalcRow) -> Option<FixedOutputRowLowerExtent>,
  ) -> Option<FixedOutputRowLowerExtent> {
    let key = (row_index, scale.to_bits());
    if let Some(result) = self
      .geometry
      .fixed_output_row_lower_extents
      .borrow()
      .get(&key)
      .copied()
    {
      return result;
    }
    let position = self
      .row_positions
      .binary_search_by_key(&row_index, |(index, _)| *index)
      .ok()?;
    let result = measure(&self.rows[self.row_positions[position].1]);
    // A wide row can span thousands of physical pages. Its complete font
    // context includes cells outside each page and must be measured only once
    // per sheet/scale. Uniform rows use the same native row-cache owner.
    self
      .geometry
      .fixed_output_row_lower_extents
      .borrow_mut()
      .insert(key, result);
    result
  }
}

fn worksheet_excel_extension_producer_profile(
  worksheet: &x::Worksheet,
  styles: &StylesCatalog,
  mut producer: SpreadsheetProducerProfile,
) -> SpreadsheetProducerProfile {
  let has_excel14_cell_grid = worksheet
    .sheet_format_properties
    .as_ref()
    .and_then(|format| format.dy_descent)
    .is_some();
  if should_infer_excel14_worksheet_profile(
    producer,
    has_excel14_cell_grid,
    styles.normal_style_uses_explicit_calibri_11(),
  ) {
    // [MS-XLSX] 2.5.3 defines x14ac:dyDescent as an Excel worksheet-pixel
    // grid extension and requires it to be carried through MCE.  Some OOXML
    // transformations retain that authored worksheet/styles pair while
    // dropping both docProps/app.xml and workbook/fileVersion.  Treat the
    // surviving extension as the missing Excel 14 producer boundary so the
    // Normal-font MDW still owns explicit and implicit column geometry.
    // A declared LibreOffice producer and every package with an explicit
    // Excel AppVersion remain counterexamples and keep their own profiles.
    producer.mso_document = true;
    producer.excel_major_version = Some(14);
  }
  producer
}

fn should_infer_excel14_worksheet_profile(
  producer: SpreadsheetProducerProfile,
  has_excel14_cell_grid: bool,
  normal_style_uses_explicit_calibri_11: bool,
) -> bool {
  !producer.mso_document
    && !producer.libreoffice_document
    && producer.excel_major_version.is_none()
    && has_excel14_cell_grid
    && normal_style_uses_explicit_calibri_11
}

impl SheetGeometry {
  fn center_across_end_column<'a>(
    &self,
    start: CellAddress,
    styles: &StylesCatalog,
    mut cell_at: impl FnMut(CellAddress) -> Option<&'a CalcCell>,
  ) -> u32 {
    // Center Across Selection spans adjacent, empty cells with the same
    // horizontal alignment. Their individual fills and borders still paint.
    let mut end = start.col;
    while end < XLSX_MAX_COLUMN {
      let address = CellAddress {
        col: end + 1,
        ..start
      };
      let Some(cell) = cell_at(address) else {
        break;
      };
      if cell.has_value()
        || styles
          .alignment_for_cell(cell.style_index)
          .and_then(|alignment| alignment.horizontal)
          != Some(x::HorizontalAlignmentValues::CenterContinuous)
        || self
          .merged_ranges
          .iter()
          .any(|range| range.contains(address))
      {
        break;
      }
      end = address.col;
    }
    end
  }

  fn new(
    metrics: &SheetMetrics,
    rows: &[CalcRow],
    horizontal_dpi: Option<u32>,
    vertical_dpi: Option<u32>,
  ) -> Self {
    let authored_legacy_best_fit_profile = metrics.modern_excel_implicit_columns
      && (metrics.compatibility_mode_implicit_columns
        || metrics
          .format
          .dy_descent_pt
          .is_some_and(|value| (value - 0.35).abs() <= f32::EPSILON))
      && metrics
        .columns
        .iter()
        .any(|column| column.best_fit && column.width.is_some());
    let default_column_width_pt = if let Some(grid) = metrics.theme_column_grid {
      grid.default_width_pt(&metrics.format)
    } else if metrics.modern_excel_arial_column_grid
      && !metrics.format.has_authored_column_defaults()
    {
      // Excel realizes the implicit Arial 10 column on the same worksheet
      // device as an authored width. The 136-screen-pixel default maps to
      // 417 printer dots before the fixed-output zoom is applied.
      PrinterColumnGrid::ARIAL_10.default_width_pt(&metrics.format)
    } else if metrics.indexed_scatter_print_grid
      && metrics.format.mso_document
      && metrics.format.default_column_width.is_none()
      && metrics.format.base_column_width.is_none()
    {
      // ECMA-376 §18.3.1.13 and MS-OI29500 §2.1.116 define the implicit
      // width through the Normal font's maximum digit width plus five device
      // pixels. Excel fixed output keeps that application metric independent
      // of the installed Calibri-compatible fallback: nine default columns in
      // the Excel 16 Calibri 11 profile occupy 470.76pt (52.306667pt each).
      // AppVersion 14/15 retains the 50.05pt legacy profile below.
      // Explicit base/default widths and explicit document fonts retain the
      // established font-dependent conversion.
      OFFICE_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT
    } else if metrics.legacy_excel12_vml_control_snapshot_grid
      && metrics.format.default_column_width.is_none()
      && metrics.format.base_column_width.is_none()
    {
      // VML-only Excel 12 Forms controls predate controlPr/xdr anchors. Their
      // cached Arial 10 sheet uses the legacy application column grid in
      // fixed output; modern anchors and any authored sheet width bypass it.
      OFFICE_EXCEL12_VML_FORMS_IMPLICIT_COLUMN_WIDTH_PT
    } else if metrics.legacy_excel12_calibri_fixed_output_grid
      && metrics.format.default_column_width.is_none()
      && metrics.format.base_column_width.is_none()
    {
      // The Excel 12 Calibri drawing profile paints implicit columns on the
      // 600dpi printer grid. Keep the sheet range origin on the same 417-dot
      // boundary used by marker_position_pt; leaving the logical 50.05pt
      // width unquantized makes every continuation page disagree with its
      // otherwise-correct drawing anchor by one device dot per preceding
      // column.
      units::quantize_points_to_office_print_grid(OFFICE_LEGACY_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT)
    } else if metrics.legacy_excel12_japanese_fixed_output_profile
      && metrics.format.default_column_width.is_none()
      && metrics.format.base_column_width.is_none()
    {
      // The serialized Japanese Normal style still owns authored widths, but
      // an absent base/default width selects Excel 12's legacy application
      // grid. Keep the localized SimSun text face from changing that implicit
      // fixed-output boundary.
      units::quantize_points_to_office_print_grid(OFFICE_EXCEL12_JAPANESE_IMPLICIT_COLUMN_WIDTH_PT)
    } else if metrics.legacy_mac_excel12_verdana10_grid {
      // ECMA-376 Part 1 §18.3.1.81 defines baseColWidth through the Normal
      // font's maximum digit width plus five screen pixels. Excel 12 for Mac
      // writes its printer-unavailable sentinel into pageSetup and preserves
      // the corresponding legacy screen grid in fixed output.
      OFFICE_MAC_EXCEL12_VERDANA10_BASE10_COLUMN_WIDTH_PT
    } else if let Some(grid) = metrics.legacy_themed_column_grid {
      // In Invoice Tracking's Summary sheet, omitting baseColWidth and
      // setting it to 8 both resolve the gap between one-cell chart anchors
      // to 48.60pt per implicit column at the 95% print scale.
      grid.default_width_pt(&metrics.format)
    } else if authored_legacy_best_fit_profile
      && metrics.format.mso_document
      && metrics.format.default_column_width.is_none()
      && metrics.format.base_column_width.is_none()
    {
      // ECMA-376 Part 1 §18.3.1.13 says bestFit marks an authored,
      // non-default column whose width was derived from its contents. The
      // Excel 16's compatibility-mode and Calibri-minor/0.35-descent
      // producer profiles preserve the accompanying legacy application
      // default for un-authored columns. tdf134118 carries
      // fileVersion@lowestEdited=6 and resolves its implicit B column to
      // 50.05pt; tdf116818 independently exposes the same boundary through
      // its 0.35-descent best-fit A column. Explicit best-fit widths retain
      // the Normal-font MDW path. Do not generalize this to every legacy file:
      // the best-fit marker is the authored compatibility-grid evidence.
      OFFICE_LEGACY_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT
    } else if metrics.modern_excel_implicit_columns
      && metrics.format.mso_document
      && metrics.format.default_column_width.is_none()
      && metrics.format.base_column_width.is_none()
    {
      OFFICE_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT
    } else if metrics.uses_legacy_calibri_default_columns() {
      // In this themed grid, explicitly storing the schema's base width
      // of eight selects the same application width as omitting it.
      OFFICE_LEGACY_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT
    } else if metrics
      .columns
      .iter()
      .any(|column| column.best_fit && column.width.is_some())
      && metrics.format.mso_document
      && metrics.format.default_column_width.is_none()
      && metrics.format.base_column_width.is_none()
    {
      metrics
        .format
        .font_dependent_default_column_width_points(metrics.default_digit_width_pt)
    } else {
      metrics
        .format
        .default_column_width_points(metrics.default_digit_width_pt)
    };
    let stored_column_grid = metrics
      .theme_column_grid
      .or(metrics.legacy_themed_column_grid);
    // Far columns still need printer-dot precision when subtracting two sheet offsets.
    let mut column_offsets_pt = Vec::with_capacity(XLSX_MAX_COLUMN as usize + 1);
    column_offsets_pt.push(0.0);
    // Excel doubles the realized column pitch in formula view. Doubling
    // the stored character count instead changes the initial MDW rounding.
    let pitch = if metrics.formula_view { 2.0 } else { 1.0 };
    for column in 1..=XLSX_MAX_COLUMN {
      let width = quantize_points_to_printer_dpi(
        column_width_from_metrics(metrics, column, default_column_width_pt, stored_column_grid),
        horizontal_dpi,
      );
      column_offsets_pt
        .push(column_offsets_pt.last().copied().unwrap_or(0.0) + f64::from(width) * pitch);
    }

    let default_manual_grid = metrics
      .custom_row_print_grid
      .filter(|_| metrics.format.custom_height);
    let loaded_default_height = metrics.loaded_default_row_height_pt();
    // zeroHeight changes the visibility of omitted row records, not the
    // fallback size or font line height of an explicit visible row. ECMA-376
    // Part 1 §18.3.1.81 stores the visible exceptions to this hidden default;
    // each explicit row then owns its own hidden attribute (§18.3.1.73).
    let default_visible_row_height_pt = quantize_points_to_printer_dpi(
      // Manual sheet defaults use the same screen-to-printer conversion as
      // explicit row@ht before the worksheet print scale is applied.
      default_manual_grid.map_or(loaded_default_height as f32, |grid| {
        grid.print_manual_height_pt(loaded_default_height)
      }),
      vertical_dpi,
    );
    let default_row_height_pt = if metrics.format.zero_height {
      0.0
    } else {
      default_visible_row_height_pt
    };
    let mut row_overrides = rows
      .iter()
      .filter_map(|row| {
        let index = row.row_index?;
        let custom_default = row.automatic_printer_height_pt.is_none()
          && row_uses_custom_default_height(
            metrics.format.custom_height,
            metrics.format.default_row_height,
            row.height,
          );
        let height_pt = if row.hidden {
          0.0
        } else if !row.custom_height && !custom_default && (row.thick_top || row.thick_bottom) {
          // The flags add one worksheet-device pixel each. Office recomputes
          // the automatic font box even for blank styled cells, ignoring the
          // cached ht. At 192dpi, 61652's 14pt row is 17.625 + 0.375 = 18pt.
          row.automatic_printer_height_pt.unwrap_or_else(|| {
            row
              .automatic_font_height_pt
              .unwrap_or(default_visible_row_height_pt)
              + (u8::from(row.thick_top) + u8::from(row.thick_bottom)) as f32
                * units::POINTS_PER_INCH
                / OFFICE_WORKSHEET_FONT_DPI
          })
        } else if row.custom_height || custom_default {
          // ht remains authored screen-space points in CalcRow. Office's
          // fixed output converts manual sizes through the Normal font's
          // screen/printer grids before applying the worksheet print scale.
          let height = metrics.loaded_manual_row_height_pt(row);
          metrics.custom_row_print_grid.map_or_else(
            || height as f32 + vertical_dpi.and(row.dy_descent_pt).unwrap_or(0.0),
            |grid| grid.print_manual_height_pt(height),
          )
        } else if let Some(line_count) = row.explicit_wrapped_line_count {
          // WorkbookGlobals::finalize calls UpdateAllRowHeights after OOXML
          // import. A cached ht without customHeight is therefore not a
          // manual size. For an explicitly line-broken wrapText cell, Calc's
          // optimal height is one default text line per retained paragraph.
          default_visible_row_height_pt * line_count as f32
        } else if let Some(height) = row.automatic_printer_height_pt {
          height
        } else if metrics.format.recalculate_uncalibrated_letter_rows
          || metrics.format.recalculate_explicit_font_rows
        {
          // ECMA-376 Part 1 §18.3.1.73: ht is only a custom row
          // measurement when customHeight is true. Producers may retain a
          // cached automatic height while leaving customHeight false.
          default_visible_row_height_pt
        } else {
          // Preserve the established cached-height compatibility path for
          // calibrated A4 and printer-settings documents. It carries useful
          // per-row automatic font expansion such as a 17pt Tahoma row.
          row
            .height
            .map_or(default_visible_row_height_pt, |height| height as f32)
        };
        Some((
          index,
          quantize_points_to_printer_dpi(height_pt, vertical_dpi),
          (row.custom_height || custom_default) && metrics.custom_row_print_grid.is_some(),
        ))
      })
      .collect::<Vec<_>>();
    row_overrides.sort_by_key(|(index, _, _)| *index);
    row_overrides.dedup_by_key(|(index, _, _)| *index);
    let mut cumulative_delta_pt = 0.0;
    let row_overrides: Box<[_]> = row_overrides
      .into_iter()
      .map(|(index, height_pt, quantize_print_scale)| {
        cumulative_delta_pt += height_pt - default_row_height_pt;
        RowGeometry {
          index,
          height_pt,
          cumulative_delta_pt,
          quantize_print_scale,
        }
      })
      .collect();
    let scaled_manual_rows = row_overrides
      .iter()
      .copied()
      .filter(|geometry| geometry.quantize_print_scale)
      .collect();

    Self {
      column_offsets_pt: column_offsets_pt.into_boxed_slice(),
      fixed_output_column_offsets: Rc::new(RefCell::new(HashMap::new())),
      fixed_output_row_offset_deltas: Rc::new(RefCell::new(HashMap::new())),
      fixed_output_row_lower_extents: Rc::new(RefCell::new(HashMap::new())),
      fixed_output_screen_font_lower_extents: Rc::new(RefCell::new(HashMap::new())),
      drawing_screen_grid: Rc::new(OnceCell::new()),
      row_overrides,
      scaled_manual_rows,
      merged_ranges: Rc::clone(&metrics.merged_ranges),
      default_row_height_pt,
      default_visible_row_height_pt,
      quantize_default_row_scale: default_manual_grid.is_some(),
    }
  }

  fn column_offset_pt(&self, column: u32) -> f64 {
    let preceding_columns = column.saturating_sub(1) as usize;
    self
      .column_offsets_pt
      .get(preceding_columns)
      .copied()
      .unwrap_or_else(|| *self.column_offsets_pt.last().unwrap_or(&0.0))
  }

  fn column_width_pt(&self, column: u32) -> f32 {
    self.column_range_width_pt(column, column)
  }

  fn column_range_width_pt(&self, start: u32, end: u32) -> f32 {
    if start == 0 || end < start {
      return 0.0;
    }
    let start = start.saturating_sub(1) as usize;
    let end = end as usize;
    match (
      self.column_offsets_pt.get(start),
      self.column_offsets_pt.get(end),
    ) {
      (Some(start), Some(end)) => (end - start) as f32,
      _ => 0.0,
    }
  }

  fn fixed_output_column_offset_pt(
    &self,
    column: u32,
    scale: f32,
    quantize_each_column: bool,
  ) -> f64 {
    if !quantize_each_column {
      return self.column_offset_pt(column) * f64::from(scale);
    }
    let preceding_columns = column.saturating_sub(1) as usize;
    let mut cache = self.fixed_output_column_offsets.borrow_mut();
    let offsets = cache.entry(scale.to_bits()).or_insert_with(|| {
      // Realize the integral nominal printer width and integral print
      // percentage before rounding each scaled column. Multiplying f32
      // points by 0.29/0.59 puts a native half-dot boundary just below it:
      // Office's 5750-dot column becomes 1668/3393 dots, not 1667/3392.
      let percentage = (f64::from(scale) * 100.0).round();
      let mut offsets = Vec::with_capacity(self.column_offsets_pt.len());
      offsets.push(0.0);
      for columns in self.column_offsets_pt.windows(2) {
        let width = printer_scaled_extent_pt(columns[1] - columns[0], percentage);
        offsets.push(offsets.last().copied().unwrap_or(0.0) + width);
      }
      offsets.into_boxed_slice()
    });
    offsets
      .get(preceding_columns)
      .copied()
      .unwrap_or_else(|| *offsets.last().unwrap_or(&0.0))
  }

  fn fixed_output_column_range_width_pt(
    &self,
    start: u32,
    end: u32,
    scale: f32,
    quantize_each_column: bool,
  ) -> f32 {
    if start == 0 || end < start {
      return 0.0;
    }
    (self.fixed_output_column_offset_pt(end.saturating_add(1), scale, quantize_each_column)
      - self.fixed_output_column_offset_pt(start, scale, quantize_each_column)) as f32
  }

  fn row_height_pt(&self, row: u32) -> f32 {
    self
      .row_overrides
      .binary_search_by_key(&row, |geometry| geometry.index)
      .ok()
      .map_or(self.default_row_height_pt, |index| {
        self.row_overrides[index].height_pt
      })
  }

  fn row_offset_pt(&self, row: u32) -> f32 {
    let preceding_rows = row.saturating_sub(1);
    let override_count = self
      .row_overrides
      .partition_point(|geometry| geometry.index <= preceding_rows);
    let override_delta = override_count
      .checked_sub(1)
      .map_or(0.0, |index| self.row_overrides[index].cumulative_delta_pt);
    preceding_rows as f32 * self.default_row_height_pt + override_delta
  }

  fn fixed_output_row_height_pt(&self, row: u32, scale: f32, quantize_each_row: bool) -> f32 {
    let (height, quantize) = self
      .row_overrides
      .binary_search_by_key(&row, |geometry| geometry.index)
      .ok()
      .map_or(
        (self.default_row_height_pt, self.quantize_default_row_scale),
        |index| {
          let geometry = self.row_overrides[index];
          (geometry.height_pt, geometry.quantize_print_scale)
        },
      );
    if quantize {
      printer_scaled_manual_row_height_pt(height, scale)
    } else if quantize_each_row {
      units::quantize_points_to_office_print_grid(height * scale)
    } else {
      height * scale
    }
  }

  fn fixed_output_row_offset_pt(&self, row: u32, scale: f32, quantize_each_row: bool) -> f32 {
    if !quantize_each_row {
      // Manual rows retain their individual printer-pixel sizes after
      // scaling too. Rounding the accumulated position makes equal rows
      // alternate in height and drifts away from Office down the page.
      let mut correction = self
        .scaled_manual_rows
        .iter()
        .take_while(|geometry| geometry.index < row)
        .map(|geometry| {
          printer_scaled_manual_row_height_pt(geometry.height_pt, scale)
            - geometry.height_pt * scale
        })
        .sum::<f32>();
      if self.quantize_default_row_scale {
        let explicit_rows = self
          .row_overrides
          .partition_point(|geometry| geometry.index < row);
        let default_rows = row.saturating_sub(1).saturating_sub(explicit_rows as u32);
        correction += default_rows as f32
          * (printer_scaled_manual_row_height_pt(self.default_row_height_pt, scale)
            - self.default_row_height_pt * scale);
      }
      return self.row_offset_pt(row) * scale + correction;
    }
    self.mapped_row_offset_pt(row, scale, false)
  }

  fn fixed_output_drawing_row_offset_pt(
    &self,
    row: u32,
    scale: f32,
    realize_each_row: bool,
  ) -> f32 {
    if !realize_each_row {
      return self.row_offset_pt(row) * scale;
    }
    // DrawingML markers refer to the realized cell grid (ECMA-376
    // §20.5.2.15/27/28), not a sum of logical row heights. Excel's legacy
    // drawing owner first realizes each row on its 600dpi device and then
    // realizes the scaled row. Office controls at 20/60/120/160% distinguish
    // this from both a single rounding and a blanket upward rounding.
    self.mapped_row_offset_pt(row, scale, true)
  }

  fn mapped_row_offset_pt(&self, row: u32, scale: f32, quantize_before_scale: bool) -> f32 {
    let map_height = |height, quantize_print_scale| {
      if quantize_print_scale {
        return printer_scaled_manual_row_height_pt(height, scale);
      }
      let height = if quantize_before_scale {
        units::quantize_points_to_office_print_grid(height)
      } else {
        height
      };
      units::quantize_points_to_office_print_grid(height * scale)
    };
    let preceding_rows = row.saturating_sub(1);
    let default_height_pt = map_height(self.default_row_height_pt, self.quantize_default_row_scale);
    let mut cache = self.fixed_output_row_offset_deltas.borrow_mut();
    let deltas = cache
      .entry((scale.to_bits(), quantize_before_scale))
      .or_insert_with(|| {
        // The geometry is immutable. Realize each override once and retain
        // its cumulative difference from the default row, as row_offset_pt
        // does for the logical grid. Repeated cell/page queries then need
        // only a binary search rather than a scan of every preceding row.
        // Cell and drawing grids own different nominal rounding stages.
        let mut delta = 0.0;
        self
          .row_overrides
          .iter()
          .map(|geometry| {
            delta +=
              map_height(geometry.height_pt, geometry.quantize_print_scale) - default_height_pt;
            delta
          })
          .collect::<Vec<_>>()
          .into_boxed_slice()
      });
    let override_count = self
      .row_overrides
      .partition_point(|geometry| geometry.index <= preceding_rows);
    let delta = override_count
      .checked_sub(1)
      .map_or(0.0, |index| deltas[index]);
    preceding_rows as f32 * default_height_pt + delta
  }

  fn fixed_output_row_range_height_pt(
    &self,
    start: u32,
    end: u32,
    scale: f32,
    quantize_each_row: bool,
  ) -> f32 {
    if start == 0 || end < start {
      return 0.0;
    }
    self.fixed_output_row_offset_pt(end.saturating_add(1), scale, quantize_each_row)
      - self.fixed_output_row_offset_pt(start, scale, quantize_each_row)
  }

  fn row_range_height_pt(&self, start: u32, end: u32) -> f32 {
    if start == 0 || end < start {
      return 0.0;
    }
    self.row_offset_pt(end.saturating_add(1)) - self.row_offset_pt(start)
  }
}

fn printer_scaled_extent_pt(nominal_pt: f64, zoom_percent: f64) -> f64 {
  let dot = f64::from(units::POINTS_PER_INCH) / f64::from(units::OFFICE_FIXED_OUTPUT_DPI);
  let nominal_dots = (nominal_pt / dot).round();
  let scaled_dots = (nominal_dots * zoom_percent / 100.0).round();
  scaled_dots * dot
}

fn printer_scaled_manual_row_height_pt(height_pt: f32, scale: f32) -> f32 {
  let percentage = (f64::from(scale) * 100.0).round();
  if percentage as f32 / 100.0 == scale
    && units::quantize_points_to_office_print_grid(height_pt) == height_pt
  {
    // The manual row and column grids both scale the realized nominal dot
    // count. At 95%, Excel rounds a 170-dot row's 161.5 dots up to 162.
    // Keep fractional zooms and heights on an authored DPI on their own grid.
    printer_scaled_extent_pt(f64::from(height_pt), percentage) as f32
  } else {
    units::quantize_points_to_office_print_grid(height_pt * scale)
  }
}

fn quantize_points_to_printer_dpi(value_pt: f32, dpi: Option<u32>) -> f32 {
  let Some(dpi) = dpi.filter(|dpi| *dpi > 0) else {
    return value_pt;
  };
  (value_pt * dpi as f32 / units::POINTS_PER_INCH).round() * units::POINTS_PER_INCH / dpi as f32
}

fn column_width_from_metrics(
  metrics: &SheetMetrics,
  column: u32,
  default_width_pt: f32,
  printer_grid: Option<PrinterColumnGrid>,
) -> f32 {
  if let Some(model) = metrics
    .columns
    .iter()
    .find(|model| column >= model.first && column <= model.last)
  {
    if model.hidden {
      return 0.0;
    }
    if let Some(width) = model.width {
      if let Some(grid) = printer_grid {
        return grid.stored_width_pt(width);
      }
      if metrics.modern_excel_arial_column_grid {
        return PrinterColumnGrid::ARIAL_10.stored_width_pt(width);
      }
      if metrics.modern_excel_arial11_column_grid {
        return PrinterColumnGrid::ARIAL_11.stored_width_pt(width);
      }
      if metrics.inferred_modern_excel_calibri_grid {
        return digit_width_to_lo_points(width as f32, OFFICE_CALIBRI_11_EXPLICIT_DIGIT_WIDTH_PT);
      }
      let digit_width_pt = if metrics.indexed_scatter_print_grid {
        metrics.printer_digit_width_pt
      } else {
        metrics.digit_width_pt
      };
      return digit_width_to_lo_points(width as f32, digit_width_pt);
    }
  }
  if metrics
    .columns
    .iter()
    .any(|model| model.hidden && column >= model.first && column <= model.last)
  {
    return 0.0;
  }
  default_width_pt
}

fn cell_positions(rows: &[CalcRow]) -> HashMap<CellAddress, (usize, usize)> {
  let mut positions = HashMap::with_capacity(rows.iter().map(|row| row.cells.len()).sum());
  for (row_index, row) in rows.iter().enumerate() {
    for (cell_index, cell) in row.cells.iter().enumerate() {
      if let Some(address) = cell.address {
        positions.entry(address).or_insert((row_index, cell_index));
      }
    }
  }
  positions
}

fn restore_query_table_headers(
  rows: &mut Vec<CalcRow>,
  tables: &mut [TableResourceCatalog],
  positions: &HashMap<CellAddress, (usize, usize)>,
  ui_language: &str,
) -> bool {
  let mut extended_rows = BTreeSet::new();
  for table in tables {
    let Some(range) = table.query_table_range().filter(|_| table.header_rows > 0) else {
      continue;
    };
    let mut missing = Vec::new();
    let mut taken = BTreeSet::new();
    for (index, col) in (range.start.col..=range.end.col)
      .take(table.columns.len())
      .enumerate()
    {
      let address = CellAddress {
        col,
        row: range.start.row,
      };
      let cell = positions
        .get(&address)
        .map(|&(row, cell)| &rows[row].cells[cell]);
      if let Some(cell) = cell.filter(|cell| cell.has_stored_content()) {
        taken.insert(cell.value_text().to_uppercase());
      } else {
        missing.push((index, address));
      }
    }
    if missing.is_empty() {
      continue;
    }
    // Excel regenerates empty query headers in the UI language, starting at
    // one and skipping captions already present anywhere in the header row.
    let prefix = crate::localization::office_excel_table_column_prefix(ui_language);
    let captions = (1..)
      .map(|number| format!("{prefix}{number}"))
      .filter(|name| !taken.contains(&name.to_uppercase()));
    let row_number = Some(range.start.row);
    let row_index = rows
      .iter()
      .position(|row| row.row_index == row_number)
      .unwrap_or_else(|| {
        let position = rows.len();
        rows.push(CalcRow {
          row_index: row_number,
          ..CalcRow::default()
        });
        position
      });
    for ((index, address), name) in missing.into_iter().zip(captions) {
      let cell = if let Some(&(row, cell)) = positions.get(&address) {
        &mut rows[row].cells[cell]
      } else {
        extended_rows.insert(row_index);
        rows[row_index].cells.push(CalcCell {
          address: Some(address),
          ..CalcCell::default()
        });
        rows[row_index].cells.last_mut().unwrap()
      };
      table.columns[index].name = name.clone();
      cell.data_type = Some(x::CellValues::String);
      cell.cached_value = Some(name.clone());
      cell.display_text = name;
    }
  }
  for &index in &extended_rows {
    rows[index].cells.sort_by_key(|cell| cell.address);
  }
  !extended_rows.is_empty()
}

fn row_positions(rows: &[CalcRow]) -> Box<[(u32, usize)]> {
  let mut positions = rows
    .iter()
    .enumerate()
    .map(|(position, row)| (row.row_index.unwrap_or(position as u32 + 1), position))
    .collect::<Vec<_>>();
  positions.sort_unstable();
  positions.into_boxed_slice()
}

fn worksheet_row_spans(row: &x::Row) -> impl Iterator<Item = (u32, u32)> + '_ {
  row.spans.iter().flatten().filter_map(|span| {
    let (first, last) = span.split_once(':')?;
    let first = first.parse::<u32>().ok()?;
    let last = last.parse::<u32>().ok()?;
    (first > 0 && first <= last && last <= XLSX_MAX_COLUMN).then_some((first, last))
  })
}

fn worksheet_row_span_block(row: u32) -> u32 {
  const ROWS_PER_SPAN_BLOCK: u32 = 16;
  row.saturating_sub(1) / ROWS_PER_SPAN_BLOCK
}

impl SheetMetrics {
  // Excel realizes BIFF heights with the current Normal font's device
  // metrics. Authored rows use the same grid as automatic font extents.
  fn apply_binary_font_rows(&mut self, rows: &mut [CalcRow], styles: &StylesCatalog) {
    let Some(height) = automatic_device_font_row_height_pt(styles) else {
      return;
    };
    let columns = RowFontColumn::from_ranges(
      self
        .columns
        .iter()
        .map(|c| (c.first, c.last, c.style_index)),
    );
    let Some(mut grid) = AutomaticRowGrid::for_source(&columns, styles, height, SheetSource::Biff)
    else {
      return;
    };
    // BIFF Big5 Ming uses a distinct lower-extent conversion. With
    // 12 pt Normal, Excel maps 6, 8 and 13 screen dots of descent to
    // 24, 32 and 52 printer dots independently of the row height.
    if styles.font_records.first().is_some_and(|f| {
      f.charset == Some(136)
        && f
          .name
          .as_deref()
          .is_some_and(|n| n == "新細明體" || n.eq_ignore_ascii_case("PMingLiU"))
        && f.size_pt.is_some_and(|pt| pt.get() == 12.)
    }) {
      grid.normal_print_lower_px = grid.normal_screen_lower_px.map(|v| v * 4.);
    }
    self.custom_row_print_grid = Some(grid);
    self.automatic_row_grid = Some(grid);
    self.row_font_columns = columns;
    // Keep the screen pitch for two-cell objects before substituting the
    // printer pitch. BIFF anchors measure fractional rows on the former.
    self.default_drawing_screen_row_height_pt = Some(if self.format.custom_height {
      worksheet_device_manual_row_height_pt(self.loaded_default_row_height_pt())
    } else {
      let (screen, printer) = grid.row_heights(grid.column_extents, false, false);
      self.format.default_row_height = f64::from(printer);
      screen
    });
    let mut font_extents = HashMap::new();
    for row in rows.iter_mut().filter(|row| !row.custom_height) {
      let fonts = automatic_row_cell_fonts(
        &row.cells,
        row.style_index,
        &self.row_font_columns,
        styles,
        &mut font_extents,
        &self.merged_ranges,
        &HashMap::new(),
      );
      let (screen, printer) = grid.row_heights(fonts, row.thick_top, row.thick_bottom);
      row.automatic_screen_height_pt = Some(screen);
      row.automatic_printer_height_pt = Some(printer);
    }
  }

  fn uses_legacy_calibri_default_columns(&self) -> bool {
    self.legacy_calibri_implicit_columns
      && self.format.mso_document
      && self.format.default_column_width.is_none()
      && self.format.base_column_width.is_none_or(|width| width == 8)
  }

  fn set_paint_extents<I: IntoIterator<Item = (u32, u32)>>(
    &mut self,
    rows: &[CalcRow],
    styles: &StylesCatalog,
    row_positions: &[(u32, usize)],
    cells: &HashMap<CellAddress, (usize, usize)>,
    spans: impl Fn(usize) -> I,
  ) {
    self.row_span_end = rows
      .iter()
      .map(|row| row.span_end_column)
      .max()
      .unwrap_or(0);
    self.row_paint_ends = inherited_row_paint_ends(rows, styles, row_positions, cells);
    self.column_paint_rows =
      inherited_column_paint_rows(spans, &self.columns, styles, cells, row_positions);
  }

  pub(super) fn inherited_row_paint_extends_to(&self, address: CellAddress) -> bool {
    let block = worksheet_row_span_block(address.row);
    self
      .row_paint_ends
      .binary_search_by_key(&block, |end| worksheet_row_span_block(end.row))
      .ok()
      .is_some_and(|index| address.col <= self.row_paint_ends[index].col)
  }
}

fn inherited_row_paint_ends(
  rows: &[CalcRow],
  styles: &StylesCatalog,
  row_positions: &[(u32, usize)],
  cells: &HashMap<CellAddress, (usize, usize)>,
) -> Box<[CellAddress]> {
  let mut paint_by_style = HashMap::new();
  let mut ends = Vec::new();
  // Excel bounds inherited row paint by the cells and spans in its 16-row
  // block. A record outside the block does not enlarge the implicit area.
  for block in row_positions.chunk_by(|&(left, _), &(right, _)| {
    worksheet_row_span_block(left) == worksheet_row_span_block(right)
  }) {
    let mut painted_rows = block
      .iter()
      .rev()
      .filter(|&&(row, position)| {
        (1..=XLSX_MAX_ROW).contains(&row)
          && !rows[position].hidden
          && rows[position].style_index.is_some_and(|style| {
            *paint_by_style
              .entry(style)
              .or_insert_with(|| styles.cell_has_visible_paint(Some(style)))
          })
      })
      .peekable();
    if painted_rows.peek().is_none() {
      continue;
    }
    let Some(last_column) = block
      .iter()
      .flat_map(|&(_, position)| {
        let row = &rows[position];
        (row.span_end_column > 0)
          .then_some(row.span_end_column)
          .into_iter()
          .chain(row.cells.iter().filter_map(|cell| {
            cell
              .address()
              .map(|address| address.col)
              .filter(|col| (1..=XLSX_MAX_COLUMN).contains(col))
          }))
      })
      .max()
    else {
      continue;
    };
    // A stored cell owns its format, even when it is a blank clearing the
    // row border. Its own paint is accounted for in used_range. Only gaps
    // in the block can extend the printed sheet through row inheritance.
    let mut end = CellAddress { col: 0, row: 0 };
    for &(row, _) in painted_rows {
      let mut col = last_column;
      while col > end.col && cells.contains_key(&CellAddress { col, row }) {
        col -= 1;
      }
      if col > end.col {
        end.col = col;
        end.row = end.row.max(row);
        if col == last_column {
          break;
        }
      }
    }
    if end.col > 0 {
      ends.push(end);
    }
  }
  ends.into_boxed_slice()
}

fn inherited_column_paint_rows<I: IntoIterator<Item = (u32, u32)>>(
  spans: impl Fn(usize) -> I,
  columns: &[ColumnModel],
  styles: &StylesCatalog,
  cell_positions: &HashMap<CellAddress, (usize, usize)>,
  row_positions: &[(u32, usize)],
) -> Box<[u32]> {
  let mut paint_by_style = HashMap::new();
  let mut has_paint = |style| {
    *paint_by_style
      .entry(style)
      .or_insert_with(|| styles.cell_has_visible_paint(style))
  };
  let default_paint = has_paint(None);
  if !default_paint
    && !columns
      .iter()
      .any(|column| !column.hidden && has_paint(column.style_index))
  {
    return Box::default();
  }
  let mut painted = vec![default_paint; XLSX_MAX_COLUMN as usize + 1];
  for column in columns.iter().rev() {
    let first = column.first.max(1) as usize;
    let last = column.last.min(XLSX_MAX_COLUMN) as usize;
    if let Some(span) = painted.get_mut(first..=last) {
      span.fill(!column.hidden && column.width != Some(0.0) && has_paint(column.style_index));
    }
  }
  let mut last_rows = vec![0u32; painted.len()];
  for address in cell_positions.keys() {
    let col = address.col as usize;
    if painted.get(col).copied().unwrap_or_default() {
      last_rows[col] = last_rows[col].max(address.row);
    }
  }
  // Excel also admits column paint within an authored row span. Visit spans
  // from the bottom and resolve each painted column at most once.
  let mut pending: BTreeSet<_> = (1..=XLSX_MAX_COLUMN)
    .filter(|&col| painted[col as usize])
    .collect();
  for &(row_index, position) in row_positions.iter().rev() {
    for (first, last) in spans(position) {
      while let Some(&col) = pending.range(first..=last).next() {
        last_rows[col as usize] = last_rows[col as usize].max(row_index);
        pending.remove(&col);
      }
    }
    if pending.is_empty() {
      break;
    }
  }
  last_rows.truncate(
    last_rows
      .iter()
      .rposition(|&row| row > 0)
      .map_or(0, |col| col + 1),
  );
  last_rows.into_boxed_slice()
}

fn marker_address(marker: &super::drawing::DrawingMarkerModel) -> CellAddress {
  CellAddress {
    col: u32::try_from(marker.column).unwrap_or(0).saturating_add(1),
    row: u32::try_from(marker.row).unwrap_or(0).saturating_add(1),
  }
}

fn resources_have_indexed_scatter_print_grid(resources: &SheetResourceCatalog) -> bool {
  resources
    .drawings
    .iter()
    .flat_map(|drawing| drawing.charts.iter())
    .filter_map(|resource| resource.chart_space.as_deref())
    .any(|chart_space| {
      if shared_chart::has_indexed_scatter_multicomponent_data_labels(chart_space) {
        return true;
      }
      let Some(chart) = shared_chart::cartesian_chart_for_ui_language(chart_space, None) else {
        return false;
      };
      let indexed_scatter = chart.series.iter().all(|series| {
        matches!(
          series.kind,
          shared_chart::ChartSeriesKind::Scatter | shared_chart::ChartSeriesKind::Bubble
        )
      }) && chart
        .series
        .iter()
        .any(|series| !series.x_values.is_empty())
        && chart
          .series
          .iter()
          .flat_map(|series| &series.x_values)
          .all(Option::is_none);
      indexed_scatter
        && matches!(
          chart.title.as_ref(),
          Some(shared_chart::ChartTitleText::Explicit(_))
        )
        && !chart.title_overlay
        && chart.legend_position.is_none()
        && chart
          .series
          .iter()
          .flat_map(|series| &series.data_labels)
          .any(|label| label.text_properties.is_some())
    })
}

fn apply_excel16_quarter_descent_row_printer_grid(
  metrics: &mut SheetMetrics,
  needs_compatibility_rows: bool,
) {
  let quarter_pixel_descent = metrics
    .format
    .dy_descent_pt
    .is_some_and(|value| (value - 0.25).abs() <= f32::EPSILON);
  let calibri_minor_base_row = (metrics.format.default_row_height - 12.36).abs() <= 1.0e-6;
  if (needs_compatibility_rows && !metrics.indexed_scatter_print_grid)
    || !metrics.modern_excel_implicit_columns
    || metrics.format.custom_height
    || !quarter_pixel_descent
    || !calibri_minor_base_row
  {
    return;
  }
  // MS-XLSX §2.5.3 defines x14ac:dyDescent on the 100%-zoom worksheet grid.
  // Excel 16 advances automatic rows by 12.48pt on this 600dpi printer grid.
  // Native raster picture anchors and nearby cells share that pitch. Indexed
  // scatter and ChartEx use it too. Compatibility shapes and form controls on
  // the legacy drawing grid use the 12.36pt Calibri minor-theme row pitch.
  metrics.format.default_row_height +=
    f64::from(units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI);
}

fn apply_excel16_chartex_implicit_row_printer_grid(
  metrics: &mut SheetMetrics,
  has_extended_chart: bool,
) {
  let calibri_minor_implicit_row = (metrics.format.default_row_height - 12.75).abs() <= 1.0e-6;
  if !has_extended_chart
    || !metrics.modern_excel_implicit_columns
    || metrics.format.custom_height
    || metrics.format.dy_descent_pt.is_some()
    || !calibri_minor_implicit_row
  {
    return;
  }
  // Excel 16 ChartEx workbooks without x14ac:dyDescent are a distinct fixed-
  // output producer profile. SimpleHistogram.xlsx advances its implicit rows
  // by 12.48pt on the 600dpi printer grid even though sheetFormatPr records
  // the nominal 15pt row. Restrict this to a Calibri-minor ChartEx sheet: an
  // ordinary two-cell drawing without dyDescent retains the 12.75pt screen-
  // compatibility row grid.
  metrics.format.default_row_height = 12.48;
}

impl CalcCell {
  fn has_print_data(&self, styles: &StylesCatalog, style_index: Option<u32>) -> bool {
    // A serialized cell XF makes a cell part of the worksheet's broad used
    // range, but font, number-format, alignment, and protection metadata have
    // no visible body when the cell is blank. Office fixed output extends the
    // implicit print range only for visible blank-cell paint here.
    self.has_value() || styles.cell_has_visible_paint(style_index)
  }

  pub(super) fn has_value(&self) -> bool {
    self.formula.is_some()
      || self.cached_value.is_some()
      || !self.display_text.is_empty()
      || !self.rich_text_runs.is_empty()
      || self.data_type.is_some()
  }

  pub(super) fn has_stored_content(&self) -> bool {
    self.has_inline_value
      || self.formula.is_some()
      || self
        .cached_value
        .as_ref()
        .is_some_and(|value| !value.is_empty())
  }
}

impl CellAddress {
  pub(crate) fn parse_a1(reference: &str) -> Option<Self> {
    let reference = reference
      .rsplit(['!', ':'])
      .next()
      .unwrap_or(reference)
      .trim_matches('\'')
      .trim_start_matches('$');
    let mut col = 0u32;
    let mut row = 0u32;
    let mut seen_digit = false;
    for ch in reference.chars().filter(|ch| *ch != '$') {
      if ch.is_ascii_alphabetic() && !seen_digit {
        col = col
          .saturating_mul(26)
          .saturating_add(ch.to_ascii_uppercase() as u32 - 'A' as u32 + 1);
      } else if ch.is_ascii_digit() {
        seen_digit = true;
        row = row
          .saturating_mul(10)
          .saturating_add(ch as u32 - '0' as u32);
      } else {
        return None;
      }
    }
    (col > 0 && row > 0).then_some(Self { col, row })
  }
}

impl CellRange {
  pub(super) fn to_a1_range_string(self) -> String {
    format!(
      "{}{}:{}{}",
      column_name(self.start.col),
      self.start.row,
      column_name(self.end.col),
      self.end.row
    )
  }
}

fn column_name(mut col: u32) -> String {
  let mut chars = Vec::new();
  while col > 0 {
    col -= 1;
    chars.push((b'A' + (col % 26) as u8) as char);
    col /= 26;
  }
  chars.iter().rev().collect()
}

impl CellRange {
  pub(super) fn implicit_print_merge_extent(self) -> Self {
    // An edge-reaching merge keeps its formatting and geometry, but the
    // final grid row or column does not extend the implicit print area.
    // Excel prints the populated band for B1:B1048576 and B2:B1048576,
    // while the finite B1:B1000 merge keeps its intermediate blank pages.
    Self::new(
      self.start,
      CellAddress {
        row: if self.end.row == XLSX_MAX_ROW {
          self.start.row
        } else {
          self.end.row
        },
        col: if self.end.col == XLSX_MAX_COLUMN {
          self.start.col
        } else {
          self.end.col
        },
      },
    )
  }

  pub(crate) fn single(address: CellAddress) -> Self {
    Self {
      start: address,
      end: address,
    }
  }

  pub(crate) fn parse_a1_range(reference: &str) -> Option<Self> {
    let reference = reference.trim();
    let reference = reference
      .rsplit_once('!')
      .map_or(reference, |(_, range)| range)
      .trim_matches('\'');
    let (start, end) = reference.split_once(':').unwrap_or((reference, reference));
    let start = CellAddress::parse_a1(start)?;
    let end = CellAddress::parse_a1(end)?;
    Some(Self::new(start, end))
  }

  pub(crate) fn new(start: CellAddress, end: CellAddress) -> Self {
    Self {
      start: CellAddress {
        col: start.col.min(end.col),
        row: start.row.min(end.row),
      },
      end: CellAddress {
        col: start.col.max(end.col),
        row: start.row.max(end.row),
      },
    }
  }

  pub(crate) fn contains(&self, address: CellAddress) -> bool {
    address.col >= self.start.col
      && address.col <= self.end.col
      && address.row >= self.start.row
      && address.row <= self.end.row
  }

  pub(crate) fn intersects(&self, other: Self) -> bool {
    self.start.col <= other.end.col
      && self.end.col >= other.start.col
      && self.start.row <= other.end.row
      && self.end.row >= other.start.row
  }

  pub(crate) fn union_address(self, address: CellAddress) -> Self {
    Self {
      start: CellAddress {
        col: self.start.col.min(address.col),
        row: self.start.row.min(address.row),
      },
      end: CellAddress {
        col: self.end.col.max(address.col),
        row: self.end.row.max(address.row),
      },
    }
  }

  pub(crate) fn union(self, other: Self) -> Self {
    Self {
      start: CellAddress {
        col: self.start.col.min(other.start.col),
        row: self.start.row.min(other.start.row),
      },
      end: CellAddress {
        col: self.end.col.max(other.end.col),
        row: self.end.row.max(other.end.row),
      },
    }
  }
}

impl SheetMetrics {
  fn loaded_default_row_height_pt(&self) -> f64 {
    let height = self.format.default_row_height;
    if self.format.custom_height {
      self.views.load_manual_row_height_pt(height)
    } else {
      height
    }
  }

  fn loaded_manual_row_height_pt(&self, row: &CalcRow) -> f64 {
    row.height.filter(|_| row.custom_height).map_or_else(
      || self.loaded_default_row_height_pt(),
      |height| self.views.load_manual_row_height_pt(height),
    )
  }

  fn set_autofit_column_width(&mut self, column: u32, width: f64) {
    let existing = self
      .columns
      .iter()
      .position(|entry| (entry.first..=entry.last).contains(&column));
    let mut fitted = existing
      .map(|position| self.columns[position].clone())
      .unwrap_or_default();
    if fitted.hidden {
      return;
    }
    fitted.first = column;
    fitted.last = column;
    fitted.width = Some(width);
    fitted.custom_width = true;
    if let Some(position) = existing {
      if self.columns[position].first == column && self.columns[position].last == column {
        self.columns[position] = fitted;
      } else {
        // The first matching column record owns width, formatting and visibility.
        self.columns.insert(position, fitted);
      }
    } else {
      self.columns.push(fitted);
    }
  }

  fn column_at(&self, column: u32) -> Option<&ColumnModel> {
    self
      .columns
      .iter()
      .find(|model| column >= model.first && column <= model.last)
  }

  fn screen_column_width_pt(&self, column: u32, grid: PrinterColumnGrid) -> Option<f32> {
    let model = self.column_at(column);
    if model.is_some_and(|model| model.hidden) {
      return None;
    }
    Some(self.authored_screen_column_width_pt(model, grid))
  }

  fn authored_screen_column_width_pt(
    &self,
    model: Option<&ColumnModel>,
    grid: PrinterColumnGrid,
  ) -> f32 {
    let pixels = model.and_then(|model| model.width).map_or_else(
      || grid.default_screen_width_px(&self.format),
      |width| stored_column_width_to_screen_pixels(width, grid.screen_digit_width_px),
    );
    pixels * units::POINTS_PER_INCH / OFFICE_WORKSHEET_FONT_DPI
  }

  fn implicit_chartsheet_print_grid(
    &mut self,
    styles: &StylesCatalog,
    used_for_paint: bool,
  ) -> Option<ImplicitChartsheetPrintGrid> {
    let normal_style = if styles.normal_style_uses_calibri_11_minor_theme() {
      styles.default_font_text_style()
    } else if !styles.default_font_uses_theme() {
      styles.document_font_text_style_for_column_width()?
    } else {
      return None;
    };
    let normal_columns = self
      .theme_column_grid
      .or_else(|| PrinterColumnGrid::from_style(&normal_style))?;
    let realized_rows = self.custom_row_print_grid.or(self.automatic_row_grid);
    let normal_rows = realized_rows.or_else(|| {
      let height = automatic_device_font_row_height_pt(styles)?;
      AutomaticRowGrid::new(&self.row_font_columns, styles, height)
    })?;
    // With a registered chartsheet and no worksheet pageSetup, Excel maps
    // 192dpi worksheet pixels to 600dpi printer dots with independent scales.
    // Native explicit and themed font controls retain the Normal baseline
    // clearance and apply these ratios before rounding each dimension.
    let rows = AutomaticRowGrid {
      normal_print_height_px: normal_rows.normal_extents.height_px() * 2.8125,
      ..normal_rows
    };
    let columns = PrinterColumnGrid {
      printer_digit_width_pt: normal_columns.screen_digit_width_px as f32
        * 3.2
        * units::POINTS_PER_INCH
        / units::OFFICE_FIXED_OUTPUT_DPI,
      ..normal_columns
    };
    // Preflight uses this grid even when the chartsheet is hidden or first.
    // Painting uses it only on the first worksheet when that sheet is active.
    self.theme_column_grid = Some(if used_for_paint {
      columns
    } else {
      normal_columns
    });
    self.theme_cell_text_grid = true;
    if used_for_paint || realized_rows.is_none() {
      let paint_rows = if used_for_paint { rows } else { normal_rows };
      self.custom_row_print_grid = Some(paint_rows);
      self.automatic_row_grid = Some(paint_rows);
      self.format.recalculate_explicit_font_rows = true;
      if !self.format.custom_height {
        self.format.default_row_height =
          f64::from(paint_rows.print_height_pt(paint_rows.column_extents));
      }
    } else {
      self.automatic_row_grid = self.automatic_row_grid.or(self.custom_row_print_grid);
    }
    Some(ImplicitChartsheetPrintGrid {
      columns,
      rows,
      used_for_paint,
    })
  }

  fn normal_font_device_grid(&self) -> Option<NormalFontDeviceGrid> {
    // Use the worksheet's realized Normal font grid for control anchors.
    let columns = self.theme_column_grid.or({
      if self.modern_excel_arial_column_grid {
        Some(PrinterColumnGrid::ARIAL_10)
      } else if self.modern_excel_arial11_column_grid {
        Some(PrinterColumnGrid::ARIAL_11)
      } else {
        None
      }
    })?;
    self.normal_font_device_grid_for_columns(columns)
  }

  fn normal_font_device_grid_for_columns(
    &self,
    columns: PrinterColumnGrid,
  ) -> Option<NormalFontDeviceGrid> {
    let rows = self.custom_row_print_grid.or(self.automatic_row_grid)?;
    Some(NormalFontDeviceGrid {
      screen_width_px: columns.screen_digit_width_px,
      printer_width_px: (columns.printer_digit_width_pt * units::OFFICE_FIXED_OUTPUT_DPI
        / units::POINTS_PER_INCH)
        .round() as u32,
      screen_height_px: (rows.normal_extents.ascent_px + rows.normal_extents.descent_px).round()
        as u32,
      printer_height_px: rows.normal_print_height_px.round() as u32,
    })
  }

  fn from_worksheet(
    worksheet: &x::Worksheet,
    styles: &StylesCatalog,
    producer: SpreadsheetProducerProfile,
  ) -> Self {
    let mso_document = producer.mso_document;
    let views = SheetViewCatalog::from_worksheet(worksheet);
    // WorksheetFragment imports dimensions, sheetFormatPr, cols,
    // mergeCells, hyperlinks, rowBreaks, and colBreaks before page layout.
    let column_font = styles.document_font_text_style_for_column_width();
    let raw_digit_width_pt = column_font
      .as_ref()
      .map(measured_digit_width_pt)
      // UnitConverter starts with 1 digit = 2mm. finalizeImport() only
      // replaces it when StylesBuffer::getDefaultFont() finds an XF/font.
      .unwrap_or_else(|| units::millimeters_to_points(CALC_DIGIT_WIDTH_MM));
    let inferred_modern_excel_calibri_grid = should_infer_modern_excel_calibri_grid(
      producer,
      styles.normal_style_uses_explicit_calibri_11(),
      styles.has_modern_excel_stylesheet_extensions(),
    );
    let modern_excel_explicit_calibri_grid = mso_document
      && producer
        .excel_major_version
        .is_some_and(|version| version >= 14)
      && styles.normal_style_uses_explicit_calibri_11();
    let digit_width_pt = if modern_excel_explicit_calibri_grid {
      // MS-OI29500 §18.3.1.13(f) defines every authored column width
      // through the Normal style's maximum digit width. Excel 14+'s own
      // explicit Calibri 11 profile uses the fixed-output printer metric;
      // third-party producers retain their document-font measurement because
      // they may have authored the stored width against a different MDW.
      OFFICE_CALIBRI_11_EXPLICIT_DIGIT_WIDTH_PT
    } else if mso_document {
      units::quantize_points_to_office_print_grid(raw_digit_width_pt)
    } else {
      raw_digit_width_pt
    };
    let latin_calibri_implicit_columns = producer
      .excel_major_version
      .is_some_and(|version| (14..16).contains(&version))
      && styles.normal_style_uses_calibri_11_minor_theme()
      && styles.normal_style_resolves_to_calibri_11()
      && worksheet
        .sheet_format_properties
        .as_ref()
        .is_none_or(|format| {
          format.base_column_width.is_none() && format.default_column_width.is_none()
        });
    let default_digit_width_pt =
      if inferred_modern_excel_calibri_grid || mso_document && latin_calibri_implicit_columns {
        // Excel 14/15 controls with Calibri retained by the theme agree with
        // explicit Calibri for implicit columns. The historical 50.05pt
        // application grid belongs to the substituted theme face. Authored
        // widths still use their existing document-font digit metric.
        OFFICE_CALIBRI_11_EXPLICIT_DIGIT_WIDTH_PT
      } else if styles.column_width_uses_implicit_minor_theme() {
        quantize_digit_width_to_screen_pixel(measured_digit_width_pt(
          &styles.default_font_text_style(),
        ))
      } else {
        // A missing theme part does not replace an explicit Normal-font
        // snapshot.  ECMA-376 18.3.1.13 defines both authored and default
        // column widths through that Normal font's maximum digit width; POI's
        // XSSFSheet contract and LibreOffice UnitConverter::finalizeImport keep
        // the same owner.  A missing or theme-backed Normal font uses the
        // installed application theme metric when theme1.xml is absent.
        digit_width_pt
      };
    let legacy_mac_excel12_verdana10_grid = producer.macintosh_excel
      && producer.excel_major_version == Some(12)
      && styles.normal_style_uses_explicit_verdana_10()
      && worksheet
        .sheet_format_properties
        .as_ref()
        .is_some_and(|format| {
          format.base_column_width == Some(10)
            && format.default_column_width.is_none()
            && (format.default_row_height - 13.0).abs() <= f64::EPSILON
        })
      && worksheet.page_setup.as_ref().is_some_and(|setup| {
        setup.paper_size == Some(0)
          && setup.horizontal_dpi == Some(u32::MAX - 3)
          && setup.vertical_dpi == Some(u32::MAX - 3)
      });
    let mut format = worksheet
      .sheet_format_properties
      .as_ref()
      .map(|format| SheetFormatModel::from_sheet_format_properties(format, mso_document))
      .unwrap_or_default();
    let localized_default_column_grid = if worksheet.sheet_format_properties.is_none()
      && styles.output_ui_language().split('-').next() == Some("de")
    {
      // With the sheet format absent, the German Excel UI initializes a
      // 60pt screen column. The Normal printer font still owns its printed
      // width. Native Calibri 11 and Arial 10 use 501 and 491 printer dots.
      format.default_column_screen_width_px =
        Some(60.0 * OFFICE_WORKSHEET_FONT_DPI / units::POINTS_PER_INCH);
      PrinterColumnGrid::from_style(&styles.default_font_text_style())
    } else {
      None
    };
    if legacy_mac_excel12_verdana10_grid {
      // defaultRowHeight is already in points (§18.3.1.81). LibreOffice's
      // general MSO import path floors it to 0.75pt, but Office fixed output
      // preserves this Excel-for-Mac legacy grid height.
      format.default_row_height = worksheet
        .sheet_format_properties
        .as_ref()
        .map_or(format.default_row_height, |format| {
          format.default_row_height
        });
    }
    format.mso_document = mso_document;
    let legacy_excel12_themed_print_grid = mso_document
      && !producer.macintosh_excel
      && producer.excel_major_version == Some(12)
      && styles.default_font_uses_theme();
    let legacy_excel12_calibri_fixed_output_grid = mso_document
      && producer.excel_major_version == Some(12)
      && styles.normal_style_uses_calibri_11_minor_theme()
      && !format.has_authored_column_defaults()
      && !format.custom_height
      && format.dy_descent_pt.is_none()
      && (format.default_row_height - 15.0).abs() <= f64::EPSILON
      && worksheet
        .columns
        .iter()
        .all(|columns| columns.column.is_empty());
    // The themed East Asian Normal face participates in the same per-cell
    // font grid as modern workbooks. In ExcelWithHyperlinks, explicit
    // Calibri and themed SimSun compose their row extents together. The
    // native style-only and saved-version controls retain the 39-pixel
    // mixed row and the same font-derived horizontal insets.
    let themed_east_asian_normal = styles.normal_style_uses_theme_east_asian_font();
    let legacy_east_asian_font_grid =
      legacy_excel12_calibri_fixed_output_grid && themed_east_asian_normal;
    // An implicit Normal font uses the application's resolved theme face.
    // Third-party workbooks can store Calibri with the minor scheme and
    // still use the current DengXian font's device grid when the theme is absent.
    let implicit_theme_font_grid = styles.column_width_uses_implicit_minor_theme()
      && (column_font.is_none()
        || (!mso_document && !styles.normal_style_uses_legacy_implicit_minor_theme()));
    // The authored East Asian theme still selects the printer text grid
    // when the package omits AppVersion. Native SimSun controls retain the
    // same column widths and wrapping with omitted, 12, 14 and 16 versions.
    let unversioned_east_asian_font_grid =
      producer.excel_major_version.is_none() && themed_east_asian_normal;
    let theme_cell_text_grid = implicit_theme_font_grid
      || unversioned_east_asian_font_grid
      || mso_document
        && (legacy_east_asian_font_grid
          || producer
            .excel_major_version
            .is_some_and(|version| version >= 14))
        && (styles.default_font_uses_theme() || styles.has_implicit_minor_theme());
    format.recalculate_uncalibrated_letter_rows =
      worksheet.page_setup.as_ref().is_some_and(|setup| {
        setup.id.is_none()
          && (setup.paper_size == Some(1) || producer.excel_online && setup.paper_size.is_none())
      });
    format.recalculate_explicit_font_rows = producer.excel_online && !format.custom_height;
    let columns_use_default_font = columns_use_default_font(worksheet, styles);
    let libreoffice_uniform_cached_row_grid =
      producer.libreoffice_document
        && columns_use_default_font
        && worksheet.sheet_data.row.iter().any(|row| {
          row.height.is_some() && !row.custom_height.is_some_and(|value| value.as_bool())
        })
        && worksheet.sheet_data.row.iter().all(|row| {
          row.custom_height.is_some_and(|value| value.as_bool())
            || row
              .height
              .is_none_or(|height| (height - format.default_row_height).abs() <= 1.0e-6)
        });
    // The remaining explicit Windows Excel fonts still own a worksheet and
    // printer device grid. Native Lucida/TNR/Arial/Calibri controls establish
    // the inverse stored-width conversion and Normal-font row realization;
    // AppVersion 12/16 and altered automatic ht caches do not change them.
    // Excel 12 Arial 10 uses the same devices. 49156 and the companion
    // workbooks retain their native column coordinates and automatic row
    // heights when only AppVersion changes.
    // A versionless Calibri workbook uses the realized Normal font for both
    // authored columns and text insets. Removing its x14/x15 metadata leaves
    // the converted width and text origin unchanged in native Excel.
    // Modern Mac-authored workbooks use the same font-device realization
    // when opened by the configured Windows Excel exporter. Native A3, A4 and
    // Letter sheets with explicit fonts also use these grids regardless of
    // producer. In tdf81396 the stored default and explicit 11.5703125 widths
    // share both the printed column positions and the General digit budget.
    // Excel uses the same Normal-font grid when pageSetup is omitted or is
    // present without printer calibration. The native A4 controls agree
    // for implicit widths, authored base/default widths and col@width.
    // Excel also resolves paperSize=0 to the active paper. The forcepoint97
    // width ramp matches explicit A4 even though the stored DPI is zero.
    let uncalibrated_explicit_font_grid = !producer.macintosh_excel
      && column_font.is_some()
      && !styles.default_font_uses_theme()
      && worksheet.page_setup.as_ref().is_none_or(|setup| {
        setup.id.is_none() && matches!(setup.paper_size, None | Some(0 | 1 | 8 | 9))
      });
    let has_known_column_grid = legacy_excel12_calibri_fixed_output_grid
      || mso_document
        && producer
          .excel_major_version
          .is_some_and(|version| version >= 14)
        && ((!uncalibrated_explicit_font_grid && styles.normal_style_uses_explicit_calibri_11())
          || styles.normal_style_uses_explicit_arial_10()
          || styles.normal_style_uses_explicit_arial_11());
    let explicit_normal_font =
      !styles.default_font_uses_theme() && !styles.column_width_uses_implicit_minor_theme();
    // Office realizes explicit-font Excel 12 Mac sheets on the same devices
    // as Windows-authored sheets. The producer, row-cache and printer sentinel
    // controls agree for cell text and for both endpoints of a shape.
    let mac_excel12_explicit_font_grid = producer.macintosh_excel
      && producer.excel_major_version == Some(12)
      && explicit_normal_font
      && column_font.is_some();
    // Excel's missing-theme Office 2007 controls share the columns, row
    // baselines and text insets of a direct SimSun Normal font. The grid
    // survives changes to the stored producer version.
    let legacy_implicit_normal_font = styles.normal_style_uses_legacy_implicit_minor_theme();
    let printer_font_grid = legacy_implicit_normal_font
      || (mso_document
        && (!producer.macintosh_excel
          || producer
            .excel_major_version
            .is_some_and(|version| version >= 14)
          || mac_excel12_explicit_font_grid))
      || uncalibrated_explicit_font_grid;
    let unprofiled_column_grid = localized_default_column_grid.or_else(|| {
      (printer_font_grid
        && (explicit_normal_font || legacy_implicit_normal_font)
        && !has_known_column_grid)
        .then(|| column_font.as_ref().and_then(PrinterColumnGrid::from_style))
        .flatten()
    });
    let unprofiled_excel_font_grid = unprofiled_column_grid.is_some();
    // Office also realizes non-Excel-authored Letter sheets on these font
    // devices when no printer-settings calibration is present. Native Calc/
    // Excel controls at four fonts and three manual heights have identical
    // printer rows; the producer label does not bypass this conversion.
    let row_printer_font_grid = printer_font_grid
      || format.recalculate_uncalibrated_letter_rows
      || implicit_theme_font_grid
      || unversioned_east_asian_font_grid;
    let row_font_columns = RowFontColumn::from_worksheet(worksheet);
    let columns_set_row_font =
      !columns_use_default_font && row_font_columns.iter().all(|column| column.style.is_some());
    let custom_row_print_grid = row_printer_font_grid
      .then(|| automatic_device_font_row_height_pt(styles))
      .flatten()
      .and_then(|height| AutomaticRowGrid::new(&row_font_columns, styles, height));
    let mut automatic_row_grid = if custom_row_print_grid.is_some()
      && (implicit_theme_font_grid
        || format.dy_descent_pt.is_some()
        || format.recalculate_uncalibrated_letter_rows
        || styles.default_font_uses_theme()
          && (!legacy_excel12_calibri_fixed_output_grid || legacy_east_asian_font_grid)
        || unprofiled_excel_font_grid
        || producer
          .excel_major_version
          .is_some_and(|version| version >= 14)
          && !columns_use_default_font)
    {
      // Excel rows can also carry stale automatic ht caches. The
      // 61605 Office replay prints its Tahoma 17 row at 20.64pt despite the
      // serialized 21.75pt; thick flags join the font box in screen pixels.
      // EscapedApostrophe's unthemed Arial 10 rows likewise ignore altered
      // default/automatic height caches and retain the same printer grid.
      // BloodPressureTracker's themed Excel 12 rows do the same without
      // dyDescent: changing the title cache to 40pt leaves its native row
      // unchanged, while customHeight=true preserves the authored size.
      // Modern Excel also realizes a different column font without dyDescent.
      // Native mixed Arial 10/7 controls ignore altered default/automatic ht
      // caches; the column and cell font boxes own these automatic heights.
      // A custom sheet default does not make explicit rows manual: their own
      // customHeight controls whether an ht cache is recalculated. Keep this
      // font grid available while retaining the default height below.
      format.recalculate_explicit_font_rows = true;
      custom_row_print_grid
    } else {
      None
    };
    if !format.custom_height {
      format.default_row_height =
        if (producer.excel_online
          || libreoffice_uniform_cached_row_grid
          || worksheet.sheet_format_properties.is_none()
          || unprofiled_excel_font_grid)
          && let Some(height) = automatic_device_font_row_height_pt(styles)
        {
          // Excel Online's cached ht values are recalculated on desktop open.
          // Office controls retain identical grids after changing/removing ht;
          // the realized Normal and cell fonts own the automatic row heights.
          // LibreOffice's uniform default-height caches likewise retain the
          // same Arial/TNR printer grid after cache edits. Extend this path
          // to that profile; mixed caches/column fonts keep their conversion.
          format.recalculate_explicit_font_rows = true;
          automatic_row_grid = AutomaticRowGrid::new(&row_font_columns, styles, height);
          automatic_row_grid.map_or(height, |grid| {
            if worksheet.sheet_format_properties.is_none() {
              // Explicit row elements, even empty rows without ht, use the
              // font grid below. Unlisted rows keep Office's missing-format
              // default, converted through the same Normal-font device ratio.
              grid.print_height_from_screen_pixels(OFFICE_MISSING_SHEET_FORMAT_ROW_HEIGHT_PX)
            } else {
              grid.print_height_pt(grid.column_extents)
            }
          })
        } else if (!styles.default_font_uses_theme()
          || themed_east_asian_normal && columns_use_default_font
          || format.dy_descent_pt.is_none()
          || columns_set_row_font)
          && let Some(grid) = automatic_row_grid
        {
          // Whole-sheet column formatting supplies the font box for omitted
          // rows as well as stored ones. The mountain screenshot's lower
          // marker keeps its height across changes to both cached defaults.
          // With uniform column fonts, a resolved East Asian Normal font
          // also supplies its printer row box for gaps. DengXian's stored
          // and omitted rows share 104 dots across changes to cached
          // descent and height. Mixed column styles keep their existing
          // division between implicit rows and inherited cell fonts.
          grid.print_height_pt(grid.column_extents)
        } else if legacy_excel12_calibri_fixed_output_grid {
          OFFICE_EXCEL12_CALIBRI_11_AUTOMATIC_ROW_HEIGHT_PT
        } else if excel16_calibri_half_pixel_descent_row_profile(
          producer,
          styles.normal_style_uses_calibri_11_minor_theme(),
          &format,
        ) {
          OFFICE_EXCEL16_CALIBRI_11_HALF_PIXEL_DESCENT_ROW_HEIGHT_PT
        } else if styles.default_font_uses_theme() {
          let height = automatic_default_row_height_pt(styles, format.dy_descent_pt);
          // The East Asian theme font owns the same printer row as a direct
          // assignment of that face. Reuse the baseline grid when the two
          // paths agree on the automatic height.
          if automatic_row_grid.is_none()
            && themed_east_asian_normal
            && automatic_device_font_row_height_pt(styles)
              .is_some_and(|direct_height| (direct_height - height).abs() < 0.001)
          {
            automatic_row_grid = AutomaticRowGrid::new(&row_font_columns, styles, height);
          }
          height
        } else if !legacy_mac_excel12_verdana10_grid
          && worksheet.sheet_data.row.iter().all(|row| {
            row.height.is_none() || row.custom_height.is_some_and(|value| value.as_bool())
          })
          && (worksheet
            .sheet_data
            .row
            .iter()
            .all(|row| row.height.is_none())
            || columns_use_default_font)
          && let Some(height) = automatic_device_font_row_height_pt(styles)
        {
          // Realize automatic rows from the printer font when every explicit
          // height is manual. Excel's singlecontrol.xlsx keeps 13.56pt automatic
          // rows even when its cached default is changed from 14.25 to 30pt.
          // Cached automatic heights and different column fonts need their
          // existing conversion. In 58325_db.xlsx the column theme font grows
          // the printed default to 14.88pt; Normal alone gives only 14.52pt.
          automatic_row_grid = AutomaticRowGrid::new(&row_font_columns, styles, height);
          automatic_row_grid.map_or(height, |grid| grid.print_height_pt(grid.column_extents))
        } else if mso_document
          && producer
            .excel_major_version
            .is_some_and(|version| version >= 14)
          && format.dy_descent_pt.is_some()
          || format.recalculate_uncalibrated_letter_rows
          || format.recalculate_explicit_font_rows
        {
          // MS-XLSX §2.5.3 makes dyDescent the explicit font-baseline input for
          // the automatic-row path. Recalculate that Excel 14+ profile just as
          // the uncalibrated Letter fallback does. Without dyDescent,
          // sheetFormatPr@defaultRowHeight remains the point-size authority
          // described by ECMA-376 Part 1 §18.3.1.81; replacing it from the
          // installed font would move legacy VML anchors such as 58325_db.
          automatic_explicit_font_row_height_pt(styles, format.dy_descent_pt)
        } else {
          format.default_row_height as f32
        } as f64;
    }
    // The Normal font owns authored base and default column widths in both
    // Excel generations. Changing AppVersion in 47668 leaves the native
    // column, anchor and continuation positions unchanged.
    let theme_column_grid = (theme_cell_text_grid
      || (legacy_excel12_themed_print_grid && format.has_authored_column_defaults()))
    .then(|| PrinterColumnGrid::from_style(&styles.default_font_text_style()))
    .flatten()
    .or(unprofiled_column_grid);
    // Excel 12 also realizes explicit col@width through the Normal font
    // when sheetFormatPr leaves the default un-authored. On a Letter canvas,
    // Invoice Tracking's P:V occupies 728.40pt and breaks before V. Changing
    // AppVersion or spelling out the same Normal font preserves that break.
    let legacy_themed_column_grid = (legacy_excel12_themed_print_grid
      && theme_column_grid.is_none()
      && worksheet
        .columns
        .iter()
        .flat_map(|columns| &columns.column)
        .any(|column| column.width.is_some()))
    .then(|| column_font.as_ref().and_then(PrinterColumnGrid::from_style))
    .flatten();
    Self {
      dimension: worksheet
        .sheet_dimension
        .as_ref()
        .map(|dimension| dimension.reference.clone()),
      row_span_end: 0,
      row_paint_ends: Box::default(),
      column_paint_rows: Box::default(),
      print_heading_metrics: None,
      settings: SheetSettingsCatalog::from_worksheet(worksheet),
      format,
      digit_width_pt,
      // UnitConverter::finalizeImport obtains the maximum digit width from
      // XFont::getCharWidth(), whose result is an integral twip measurement.
      // Preserve that device boundary before applying col@width; quantizing
      // the font advance directly to the fixed-output DPI loses a different
      // amount for fonts such as Arial 10.
      printer_digit_width_pt: (raw_digit_width_pt * units::TWIPS_PER_POINT).round()
        / units::TWIPS_PER_POINT,
      automatic_row_grid,
      custom_row_print_grid,
      row_font_columns,
      default_drawing_screen_row_height_pt: match &worksheet.sheet_format_properties {
        Some(format) if format.custom_height.is_some_and(|value| value.as_bool()) => {
          Some(worksheet_device_manual_row_height_pt(
            views.load_manual_row_height_pt(format.default_row_height),
          ))
        }
        format => automatic_row_grid.map(|grid| {
          let pixels = if format.is_none() {
            OFFICE_MISSING_SHEET_FORMAT_ROW_HEIGHT_PX
          } else {
            grid.column_extents.height_px()
          };
          pixels * units::POINTS_PER_INCH / OFFICE_WORKSHEET_FONT_DPI
        }),
      },
      views,
      formula_view: false,
      default_digit_width_pt,
      indexed_scatter_print_grid: false,
      modern_excel_explicit_calibri_grid,
      modern_excel_arial_column_grid: mso_document
        && producer
          .excel_major_version
          .is_some_and(|version| version >= 14)
        && styles.normal_style_uses_explicit_arial_10(),
      modern_excel_arial11_column_grid: mso_document
        && producer
          .excel_major_version
          .is_some_and(|version| version >= 14)
        && styles.normal_style_uses_explicit_arial_11(),
      // Excel 12's themed worksheets retain whole printer dots for each
      // column and row. GraphPaper and ExpenseBudget distinguish those
      // sizes from rounding their cumulative endpoints.
      legacy_excel12_themed_print_grid,
      theme_cell_text_grid,
      unprofiled_excel_font_grid,
      theme_column_grid,
      legacy_themed_column_grid,
      legacy_excel12_japanese_fixed_output_profile: mso_document
        && !producer.macintosh_excel
        && producer.excel_major_version == Some(12)
        && styles.normal_style_uses_japanese_gothic_11_minor_theme(),
      inferred_modern_excel_calibri_grid,
      modern_excel_implicit_columns: mso_document
        && producer
          .excel_major_version
          .is_some_and(|version| version >= 16)
        && styles.normal_style_uses_calibri_11_minor_theme(),
      legacy_calibri_implicit_columns: mso_document
        && styles.normal_style_uses_calibri_11_minor_theme()
        && !latin_calibri_implicit_columns,
      // Excel Online keeps a historical lowestEdited value even when its
      // implicit columns use the modern grid. Changing 4 to 7 in the Office
      // control leaves every column and PDF text position unchanged.
      compatibility_mode_implicit_columns: mso_document
        && !producer.excel_online
        && producer
          .excel_major_version
          .is_some_and(|version| version >= 16)
        && producer
          .lowest_edited_version
          .is_some_and(|version| version < 7),
      legacy_excel12_calibri_fixed_output_grid,
      legacy_mac_excel12_verdana10_grid,
      mac_excel12_shape_markers: mac_excel12_explicit_font_grid && unprofiled_excel_font_grid,
      legacy_excel12_vml_control_snapshot_grid: false,
      columns: worksheet
        .columns
        .iter()
        .flat_map(|columns| columns.column.iter().map(ColumnModel::from_column))
        .collect(),
      merged_ranges: worksheet
        .merge_cells
        .as_ref()
        .map(|merge_cells| {
          merge_cells
            .merge_cell
            .iter()
            .filter_map(|merge_cell| CellRange::parse_a1_range(&merge_cell.reference))
            .collect()
        })
        .unwrap_or_default(),
      hyperlinks: worksheet
        .hyperlinks
        .as_ref()
        .map(|hyperlinks| {
          hyperlinks
            .hyperlink
            .iter()
            .map(HyperlinkModel::from_hyperlink)
            .collect()
        })
        .unwrap_or_default(),
      row_breaks: worksheet
        .row_breaks
        .as_ref()
        .map(|breaks| {
          breaks
            .r#break
            .iter()
            .map(PageBreakModel::from_break)
            .collect()
        })
        .unwrap_or_default(),
      column_breaks: worksheet
        .column_breaks
        .as_ref()
        .map(|breaks| {
          breaks
            .r#break
            .iter()
            .map(PageBreakModel::from_break)
            .collect()
        })
        .unwrap_or_default(),
      conditions: SheetConditionCatalog::from_worksheet(worksheet),
      objects: SheetObjectCatalog::from_worksheet(worksheet),
      protected_ranges: worksheet
        .protected_ranges
        .as_ref()
        .map_or(0, |ranges| ranges.protected_range.len()),
      scenarios: worksheet
        .scenarios
        .as_ref()
        .map_or(0, |scenarios| scenarios.scenario.len()),
    }
  }
}

fn should_infer_modern_excel_calibri_grid(
  producer: SpreadsheetProducerProfile,
  normal_style_uses_explicit_calibri_11: bool,
  has_modern_excel_stylesheet_extensions: bool,
) -> bool {
  // ClosedXML's Office-compatible package profile declares Microsoft Excel
  // but can omit docProps/AppVersion while retaining typed x14/x15 stylesheet
  // extensions. Controlled Office exports with AppVersion absent, 12, and 16
  // produce identical column geometry. Treat the surviving extension as the
  // modern profile boundary for Calibri 11 columns. Packages without that
  // typed version evidence retain their existing grid.
  producer.mso_document
    && !producer.macintosh_excel
    && producer.excel_major_version.is_none()
    && normal_style_uses_explicit_calibri_11
    && has_modern_excel_stylesheet_extensions
}

fn legacy_excel12_calibri_marker_x_pt(column: i32, column_offset_emu: i64) -> f32 {
  let column = u32::try_from(column).unwrap_or(0);
  let printer_column_width_pt =
    units::quantize_points_to_office_print_grid(OFFICE_LEGACY_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT);
  let screen_pixels = column_offset_emu.max(0) as f64 / ooxmlsdk::units::EMUS_PER_CSS_PIXEL as f64;
  let offset_pt = screen_pixels * OFFICE_EXCEL12_DRAWING_HORIZONTAL_PIXEL_MM100
    / ooxmlsdk::units::MM100_PER_MILLIMETER as f64
    * units::POINTS_PER_INCH as f64
    / units::MILLIMETERS_PER_INCH as f64;
  let printer_offset_pt =
    (offset_pt * units::OFFICE_FIXED_OUTPUT_DPI as f64 / units::POINTS_PER_INCH as f64).floor()
      * units::POINTS_PER_INCH as f64
      / units::OFFICE_FIXED_OUTPUT_DPI as f64;
  column as f32 * printer_column_width_pt + printer_offset_pt as f32
}

fn fixed_output_drawing_marker_offset_pt(
  screen_offset_pt: f32,
  screen_cell_extent_pt: Option<f32>,
  output_cell_extent_pt: f32,
  scale: f32,
) -> f32 {
  // Retain the reconstructed cell-fraction fallback for profiles without a
  // calibrated DrawingML Normal-font device grid. If the source cell extent
  // is also unavailable, retain the authored physical offset and print scale.
  screen_cell_extent_pt
    .filter(|extent| *extent > f32::EPSILON)
    .map_or(screen_offset_pt * scale, |screen_cell_extent_pt| {
      screen_offset_pt * output_cell_extent_pt / screen_cell_extent_pt
    })
}

fn fixed_output_drawing_marker_font_offset_pt(
  offset_emu: i64,
  device_grid: (u32, u32),
  scale: f32,
) -> Option<f32> {
  fixed_output_drawing_screen_offset_pt(
    drawing_marker_screen_pixels(offset_emu),
    device_grid,
    None,
    scale,
  )
}

pub(super) fn drawing_screen_emu(pixels: f64) -> i64 {
  (pixels * ooxmlsdk::units::EMUS_PER_INCH as f64 / f64::from(OFFICE_WORKSHEET_FONT_DPI)).round()
    as i64
}

fn drawing_marker_screen_pixels(offset_emu: i64) -> f64 {
  offset_emu as f64 * f64::from(OFFICE_WORKSHEET_FONT_DPI) / ooxmlsdk::units::EMUS_PER_INCH as f64
}

fn drawing_screen_pixels(points: f32) -> f64 {
  f64::from(points) * f64::from(OFFICE_WORKSHEET_FONT_DPI) / f64::from(units::POINTS_PER_INCH)
}

fn drawing_screen_fraction_pt(pixels: f64) -> f64 {
  (pixels - pixels.round()) * f64::from(units::POINTS_PER_INCH)
    / f64::from(OFFICE_WORKSHEET_FONT_DPI)
}

pub(super) fn drawing_marker_fraction_pt(offset_emu: i64, scale: f32) -> f32 {
  (drawing_screen_fraction_pt(drawing_marker_screen_pixels(offset_emu)) * f64::from(scale)) as f32
}

fn fixed_output_drawing_screen_offset_pt(
  screen_offset: f64,
  (screen_unit, printer_unit): (u32, u32),
  screen_limit: Option<f64>,
  scale: f32,
) -> Option<f32> {
  if screen_unit == 0 || printer_unit == 0 || !scale.is_finite() || scale <= 0.0 {
    return None;
  }
  // Native fractional one-cell controls separate these two terms: whole
  // 192-DPI worksheet pixels use the Normal font's integer MulDiv mapping;
  // the remaining authored fraction keeps its physical length. Mapping the
  // entire offset by a cell-extent ratio loses both the printer-pixel jumps
  // and the subpixel remainder. Two-cell endpoints use the same conversion.
  let whole_screen = screen_offset.round();
  let clamped = screen_limit.map_or(whole_screen, |limit| whole_screen.min(limit));
  let whole_printer = (clamped * f64::from(printer_unit) / f64::from(screen_unit)).round();
  let nominal_pt = whole_printer * f64::from(units::POINTS_PER_INCH)
    / f64::from(units::OFFICE_FIXED_OUTPUT_DPI)
    + drawing_screen_fraction_pt(screen_offset);
  Some((nominal_pt * f64::from(scale)) as f32)
}

fn fixed_output_control_axis(
  offset_emu: i64,
  device_grid: (u32, u32),
  nominal_extent_pt: f32,
  scaled_cell: (f32, f32),
  percentage: u32,
) -> Option<ControlAnchorAxis> {
  let (screen_unit, printer_unit) = device_grid;
  if screen_unit == 0 || printer_unit == 0 {
    return None;
  }
  // The Forms client anchor caches signed 192dpi offsets. Excel's 43b310
  // owner converts them with the Normal font's printer/screen unit ratio,
  // then independently MulDiv-scales and clamps to the containing cell.
  // This differs from a DrawingML marker's continuous cell fraction.
  let cached = (offset_emu as f64 * f64::from(OFFICE_WORKSHEET_FONT_DPI)
    / ooxmlsdk::units::EMUS_PER_INCH as f64)
    .round();
  if cached < f64::from(i16::MIN) || cached > f64::from(i16::MAX) {
    return None;
  }
  let nominal_offset = (cached * f64::from(printer_unit) / f64::from(screen_unit)).round();
  let dots = |points: f32| {
    (f64::from(points) * f64::from(units::OFFICE_FIXED_OUTPUT_DPI)
      / f64::from(units::POINTS_PER_INCH))
    .round() as i64
  };
  let logical_offset = (nominal_offset as i64).min(dots(nominal_extent_pt));
  let device_offset =
    ((nominal_offset * f64::from(percentage) / 100.0).round() as i64).min(dots(scaled_cell.1));
  let cell_start_px = dots(scaled_cell.0);
  Some(ControlAnchorAxis {
    device_px: cell_start_px + device_offset,
    // The PDF shape transform retains the fractional scaled logical offset;
    // the independently rounded device offset only owns its bitmap host.
    projected_hundredths_px: 100 * cell_start_px + logical_offset * i64::from(percentage),
  })
}

fn projected_control_anchor_rect(
  from: [ControlAnchorAxis; 2],
  to: [ControlAnchorAxis; 2],
  percentage: u32,
) -> Option<(CellRect, (u64, u64))> {
  // Live controls and their previews both paint between the independently
  // projected endpoints. Rows and columns round separately at print zoom.
  // Keep the extent in hundredths of a printer pixel through resampling
  // so neither coordinate subtraction nor DPI division drops an exact sample.
  let extent = |axis: usize| {
    to[axis].projected_hundredths_px - from[axis].projected_hundredths_px + i64::from(percentage)
  };
  let (width, height) = (extent(0), extent(1));
  let points = |value: i64| {
    (value as f64 * f64::from(units::POINTS_PER_INCH)
      / (100.0 * f64::from(units::OFFICE_FIXED_OUTPUT_DPI))) as f32
  };
  (width > 0 && height > 0).then_some((
    CellRect {
      x_pt: points(from[0].projected_hundredths_px),
      y_pt: points(from[1].projected_hundredths_px),
      width_pt: points(width),
      height_pt: points(height),
    },
    (width as u64, height as u64),
  ))
}

fn fixed_output_control_geometry_from_axes(
  from: [ControlAnchorAxis; 2],
  to: [ControlAnchorAxis; 2],
  percentage: u32,
) -> Option<FixedOutputControlGeometry> {
  if percentage == 0 {
    return None;
  }
  let (rect, extent_hundredths_px) = projected_control_anchor_rect(from, to, percentage)?;
  let source_pixels = |axis: usize| {
    let device = to[axis].device_px - from[axis].device_px + 1;
    if device <= 0 {
      return None;
    }
    // EXCEL 53a670 first includes the last device pixel, then truncates its
    // f32 inverse-scale product. This host differs from the projected rect
    // used by MSO's physical shape transform, so keep both sizes.
    let source = (device as f32 * (100.0 / percentage as f32)).trunc();
    if source < 1.0 || source > i32::MAX as f32 {
      return None;
    }
    Some(source as u32)
  };
  let source_width_px = source_pixels(0)?;
  let source_height_px = source_pixels(1)?;
  Some(FixedOutputControlGeometry {
    rect,
    extent_hundredths_px,
    source_width_px,
    source_height_px,
    // The unit-scale snapshot passes its RECT directly to the painter.
    // Inverse-scaled snapshots retain one additional endpoint there, even
    // though the bitmap allocation truncates its width/height separately.
    painter_height_px: source_height_px + u32::from(percentage != 100),
  })
}

fn worksheet_device_manual_row_height_pt(height_pt: f64) -> f32 {
  let screen_quarters = (height_pt * f64::from(OFFICE_WORKSHEET_FONT_DPI) * 4.0
    / f64::from(units::POINTS_PER_INCH))
  .round();
  (screen_quarters / 4.0 * f64::from(units::POINTS_PER_INCH) / f64::from(OFFICE_WORKSHEET_FONT_DPI))
    as f32
}

fn row_uses_custom_default_height(
  custom_default: bool,
  default_height_pt: f64,
  row_height_pt: Option<f64>,
) -> bool {
  if !custom_default {
    return false;
  }
  // An absent height, or the default's own cached height, retains the custom
  // sheet default even when row@customHeight is false. Native controls also
  // retain it for a larger cell font. Excel stores this comparison in whole
  // twips, then the worksheet quarter-pixel grid; neither raw f64 equality
  // nor a point-size epsilon has the observed cache/default boundaries.
  let normalized = |height: f64| {
    let twips = (height * f64::from(units::TWIPS_PER_POINT)).trunc();
    worksheet_device_manual_row_height_pt(twips / f64::from(units::TWIPS_PER_POINT))
  };
  row_height_pt.is_none_or(|height| normalized(height) == normalized(default_height_pt))
}

fn excel16_calibri_half_pixel_descent_row_profile(
  producer: SpreadsheetProducerProfile,
  calibri_11_minor_theme: bool,
  format: &SheetFormatModel,
) -> bool {
  producer.mso_document
    && producer
      .excel_major_version
      .is_some_and(|version| version >= 16)
    && calibri_11_minor_theme
    && !format.custom_height
    && format
      .dy_descent_pt
      .is_some_and(|value| (value - 0.55).abs() <= 1.0e-6)
}

fn legacy_excel12_vml_control_snapshot_grid(
  producer: SpreadsheetProducerProfile,
  has_legacy_form_controls: bool,
  has_modern_control_anchors: bool,
) -> bool {
  // Excel 14+ writes an explicit controlPr/xdr anchor whose EMU offsets keep
  // the 96dpi worksheet-pixel contract. Excel 12 VML-only Forms controls do
  // not have that second geometry owner. Office 16 fixed output rasterizes
  // those legacy control hosts on the same 200dpi grid as their snapshots;
  // tdf111980 independently exposes the conversion on both horizontal pages
  // and on its ActiveX Pict fallbacks. Keep the profile structural and
  // producer-scoped so modern checkbox/radio controlPr packages stay on EMU.
  producer.mso_document
    && producer
      .excel_major_version
      .is_some_and(|version| version <= 12)
    && has_legacy_form_controls
    && !has_modern_control_anchors
}

impl SheetFormatModel {
  fn has_authored_column_defaults(&self) -> bool {
    self.base_column_width.is_some() || self.default_column_width.is_some()
  }

  fn font_dependent_default_column_width_points(&self, digit_width_pt: f32) -> f32 {
    digit_width_to_lo_points(
      8.43 + CALC_BASE_COLUMN_PADDING_PX * screen_pixel_width_pt() / digit_width_pt,
      digit_width_pt,
    )
  }

  fn from_sheet_format_properties(format: &x::SheetFormatProperties, mso_document: bool) -> Self {
    Self {
      base_column_width: format.base_column_width,
      default_column_width: format.default_column_width,
      default_column_screen_width_px: None,
      // ECMA-376 Part 1 §18.3.1.81 defines defaultRowHeight in points.
      // Keep the serialized measurement intact; producer-specific screen or
      // printer grids belong to the later geometry/output stages. In
      // particular, Excel 12's 49156.xlsx contains both 18pt and 20.1pt
      // custom rows, and its Office PDF disproves a shared 0.75pt import-time
      // truncation for those values.
      default_row_height: format.default_row_height,
      custom_height: format.custom_height.is_some_and(|value| value.as_bool()),
      zero_height: format.zero_height.is_some_and(|value| value.as_bool()),
      thick_top: format.thick_top.is_some_and(|value| value.as_bool()),
      thick_bottom: format.thick_bottom.is_some_and(|value| value.as_bool()),
      dy_descent_pt: format.dy_descent.map(|value| value as f32),
      mso_document,
      recalculate_uncalibrated_letter_rows: false,
      recalculate_explicit_font_rows: false,
    }
  }

  fn default_column_width_points(&self, digit_width_pt: f32) -> f32 {
    if let Some(width) = self.default_column_width {
      return digit_width_to_lo_points(width as f32, digit_width_pt);
    }
    // setBaseColumnWidth() uses baseColWidth plus 5 screen pixels converted
    // through UnitConverter after UnitConverter::finalizeImport() has replaced
    // Unit::Digit with the default font's maximum digit width.
    // When neither width attribute is serialized, Excel uses its application
    // default of 8.43 characters. ECMA-376 Part 1 §18.3.1.13 then adds the
    // four margin pixels and one gridline pixel using the Normal font's
    // maximum digit width. Non-Microsoft producers such as Apache POI use the
    // schema base-column default of 8 instead, so retain the producer branch.
    let base = self.base_column_width.map_or_else(
      || if self.mso_document { 8.43 } else { 8.0 },
      |width| width as f32,
    );
    digit_width_to_lo_points(
      base + CALC_BASE_COLUMN_PADDING_PX * screen_pixel_width_pt() / digit_width_pt,
      digit_width_pt,
    )
  }
}

impl ColumnModel {
  fn from_column(column: &x::Column) -> Self {
    Self {
      first: column.min,
      last: column.max,
      width: column.width,
      style_index: column.style,
      hidden: column.hidden.is_some_and(|value| value.as_bool()),
      best_fit: column.best_fit.is_some_and(|value| value.as_bool()),
      custom_width: column.custom_width.is_some_and(|value| value.as_bool()),
      phonetic: column.phonetic.is_some_and(|value| value.as_bool()),
      outline_level: column.outline_level.unwrap_or(0),
      collapsed: column.collapsed.is_some_and(|value| value.as_bool()),
    }
  }
}

impl HyperlinkModel {
  fn from_hyperlink(hyperlink: &x::Hyperlink) -> Self {
    Self {
      reference: hyperlink.reference.clone(),
      relationship_id: hyperlink.id.clone(),
      location: hyperlink.location.clone(),
      display: hyperlink.display.clone(),
      tooltip: hyperlink.tooltip.clone(),
    }
  }
}

impl PageBreakModel {
  fn from_break(page_break: &x::Break) -> Self {
    let id = page_break.id.unwrap_or(0);
    Self {
      id,
      min: page_break.min.unwrap_or(id),
      max: page_break.max.unwrap_or(id),
      manual: page_break
        .manual_page_break
        .is_some_and(|value| value.as_bool()),
      pivot: page_break
        .pivot_table_page_break
        .is_some_and(|value| value.as_bool()),
    }
  }
}

impl SheetResourceCatalog {
  pub(crate) fn from_worksheet_part(
    package: &SpreadsheetDocument,
    part: &WorksheetPart,
    context: WorksheetResourceImportContext<'_>,
  ) -> Result<Self> {
    let printer_settings = part
      .spreadsheet_printer_settings_parts(package)
      .find_map(|part| {
        part
          .data(package)
          .and_then(WindowsPrinterSettings::from_bytes)
      });
    // A relationship can outlive the worksheet's drawing element. Excel
    // prints only the drawing selected by that element's relationship ID.
    let drawings = match context
      .worksheet
      .drawing
      .as_ref()
      .and_then(|drawing| part.get_part_by_id(package, drawing.id.as_str()))
    {
      Some(PartRef::DrawingsPart(drawing)) => vec![DrawingResourceCatalog::from_part(
        package,
        &drawing,
        Some(context.styles.output_ui_language()),
      )?],
      _ => Vec::new(),
    };
    let table_parts = part.table_definition_parts(package).collect::<Vec<_>>();
    let tables = table_parts
      .iter()
      .map(|table| TableResourceCatalog::from_part(package, table))
      .collect::<Result<Vec<_>>>()?;
    let comments_part = part.worksheet_comments_part(package);
    let threaded_comment_parts = part
      .worksheet_threaded_comments_parts(package)
      .collect::<Vec<_>>();
    let comments =
      CommentsCatalog::from_worksheet_part(package, comments_part, threaded_comment_parts)?;
    let pivot_table_parts = part.pivot_table_parts(package).collect::<Vec<_>>();
    let pivot_tables = PivotTableCatalog::from_parts(
      package,
      &pivot_table_parts,
      super::pivot::PivotTableImportContext {
        current_worksheet: context.worksheet,
        current_sheet_name: context.sheet_name,
        shared_strings: context.shared_strings,
        styles: context.styles,
        date_1904: context.date_1904,
        repair_captions: context.repair_pivot_captions,
      },
    )?;
    let query_table_parts = part.query_table_parts(package).collect::<Vec<_>>();
    let query_tables = QueryTableCatalog::from_parts(package, &query_table_parts)?;
    let relationships = SheetRelationshipCatalog::from_worksheet_part(package, part)?;
    let object_resources = WorksheetObjectResourceCatalog::from_worksheet_part(package, part)?;
    Ok(Self {
      drawings,
      object_resources,
      binary_chart: None,
      binary_notes: Vec::new(),
      circular_trace: Box::default(),
      header_footer_pictures: Vec::new(),
      printer_settings,
      comments,
      tables,
      pivot_tables,
      query_tables,
      relationships,
    })
  }

  pub(crate) fn from_chartsheet_part(
    package: &SpreadsheetDocument,
    part: &ChartsheetPart,
    styles: &StylesCatalog,
  ) -> Result<Self> {
    let printer_settings = part
      .spreadsheet_printer_settings_parts(package)
      .find_map(|part| {
        part
          .data(package)
          .and_then(WindowsPrinterSettings::from_bytes)
      });
    let drawings = part
      .drawings_part(package)
      .map(|drawing| {
        DrawingResourceCatalog::from_part(package, &drawing, Some(styles.output_ui_language()))
      })
      .transpose()?
      .map(|drawing| vec![drawing])
      .unwrap_or_default();
    Ok(Self {
      drawings,
      object_resources: WorksheetObjectResourceCatalog::from_chartsheet_part(package, part),
      printer_settings,
      ..Self::default()
    })
  }

  pub(crate) fn from_dialogsheet_part(
    package: &SpreadsheetDocument,
    part: &DialogsheetPart,
    styles: &StylesCatalog,
  ) -> Result<Self> {
    let printer_settings = part
      .spreadsheet_printer_settings_parts(package)
      .find_map(|part| {
        part
          .data(package)
          .and_then(WindowsPrinterSettings::from_bytes)
      });
    let drawings = part
      .drawings_part(package)
      .map(|drawing| {
        DrawingResourceCatalog::from_part(package, &drawing, Some(styles.output_ui_language()))
      })
      .transpose()?
      .map(|drawing| vec![drawing])
      .unwrap_or_default();
    Ok(Self {
      drawings,
      object_resources: WorksheetObjectResourceCatalog::from_dialogsheet_part(package, part),
      printer_settings,
      ..Self::default()
    })
  }
}

pub(crate) struct WorksheetResourceImportContext<'a> {
  pub(crate) sheet_name: &'a str,
  pub(crate) worksheet: &'a x::Worksheet,
  pub(crate) shared_strings: &'a [SharedStringModel],
  pub(crate) styles: &'a StylesCatalog,
  pub(crate) date_1904: bool,
  pub(crate) repair_pivot_captions: bool,
}

pub(super) fn worksheet_row_cells(
  row_index: u32,
  row: &x::Row,
) -> impl Iterator<Item = (CellAddress, &x::Cell)> {
  let mut current_col = 0u32;
  row.cell.iter().map(move |cell| {
    // SheetDataContext::importCell uses the next column in the current row
    // when the serialized address is missing or invalid.
    let address = cell
      .cell_reference
      .as_deref()
      .and_then(CellAddress::parse_a1)
      .unwrap_or_else(|| CellAddress {
        col: current_col.saturating_add(1),
        row: row_index,
      });
    current_col = address.col;
    (address, cell)
  })
}

fn worksheet_rows(
  worksheet: &x::Worksheet,
  shared_strings: &[SharedStringModel],
  styles: &StylesCatalog,
  metrics: &SheetMetrics,
) -> Vec<CalcRow> {
  // Office retains the custom sheet default for unlisted rows. A manual
  // row flag or a different cached height enables individual row heights in
  // fixed output. Listed automatic rows then use their font grid, including
  // rows whose own height cache equals or omits the sheet default.
  let uniform_custom_default = worksheet
    .sheet_format_properties
    .as_ref()
    .is_some_and(|format| {
      format.custom_height.is_some_and(|value| value.as_bool())
        && worksheet.sheet_data.row.iter().all(|row| {
          !row.custom_height.is_some_and(|value| value.as_bool())
            && row_uses_custom_default_height(true, format.default_row_height, row.height)
        })
    });
  let normal_extents = automatic_font_row_extents(styles, None);
  let mut font_extents = HashMap::from([(None, normal_extents)]);
  let merged_ranges = worksheet
    .merge_cells
    .iter()
    .flat_map(|cells| &cells.merge_cell)
    .filter_map(|cell| CellRange::parse_a1_range(&cell.reference))
    .collect::<Vec<_>>();
  ooxmlsdk_formula::worksheet_rows_with_numbers(worksheet)
    .map(|(row_index, row)| {
      let row_style_index = row
        .style_index
        .filter(|_| row.custom_format.is_some_and(|value| value.as_bool()));
      let cells: Vec<CalcCell> = worksheet_row_cells(row_index, row)
        .map(|(address, cell)| {
          let mut cell =
            CalcCell::from_cell(cell, shared_strings, Some(address), styles.date_system);
          for run in &mut cell.rich_text_runs {
            styles.resolve_rich_text_run(run);
          }
          cell
        })
        .collect();
      let custom_height = row.custom_height.is_some_and(|value| value.as_bool());
      // Thick rows already require recalculation instead of their cached ht.
      // Keep ordinary automatic rows on their printer-metric path: COM's
      // screen height is not a printable lower bound (DengXian 11 reports
      // 13.875pt but prints 12.48pt; Times New Roman 10 also differs).
      let automatic_font_height_pt = (!custom_height
        && (row.thick_top.is_some_and(|value| value.as_bool())
          || row.thick_bot.is_some_and(|value| value.as_bool())))
      .then(|| {
        let normal = normal_extents?;
        let mut extents = normal;
        let cell_styles = cells.iter().filter_map(|cell| {
          let address = cell.address()?;
          if merged_ranges
            .iter()
            .any(|range| range.start.row != range.end.row && range.contains(address))
          {
            return None;
          }
          Some(cell.style_index)
        });
        for style in row_style_index.map(Some).into_iter().chain(cell_styles) {
          if let Some(font) = *font_extents
            .entry(style)
            .or_insert_with(|| automatic_font_row_extents(styles, style))
          {
            extents.include(font);
          }
        }
        // An unchanged font box retains the sheet's default printer height.
        // Only an expanded box needs the independently measured row extents.
        (extents.height_pt() > normal.height_pt()).then(|| extents.height_pt())
      })
      .flatten();
      let explicit_wrapped_line_count = (!custom_height)
        .then(|| {
          cells
            .iter()
            .filter(|cell| {
              styles
                .text_alignment_for_cell(cell.style_index, cell.phonetics.is_some())
                .is_some_and(|alignment| alignment.wrap_text)
            })
            .filter(|cell| cell.display_text.contains('\r') || cell.display_text.contains('\n'))
            // Explicit line breaks do not enable AutoFit for merged cells.
            // Match the exclusion in apply_automatic_text_row_heights and
            // pagination, while retaining other cells in the same row.
            .filter(|cell| {
              !cell
                .address()
                .is_some_and(|address| merged_ranges.iter().any(|range| range.contains(address)))
            })
            .map(|cell| cell.display_text.lines().count().max(1))
            .max()
        })
        .flatten();
      let automatic_row_extents = metrics
        .automatic_row_grid
        .filter(|_| {
          !custom_height
            && !uniform_custom_default
            && (row.height.is_none()
              || metrics.format.recalculate_explicit_font_rows
              || cells.iter().any(|cell| cell.phonetics.is_some())
              || row.thick_top.is_some_and(|value| value.as_bool())
              || row.thick_bot.is_some_and(|value| value.as_bool()))
        })
        .map(|grid| {
          if worksheet
            .sheet_format_properties
            .as_ref()
            .is_some_and(|format| format.custom_height.is_some_and(|value| value.as_bool()))
            && let Some(height) = row.height
            && cells.iter().any(|cell| {
              styles
                .alignment_for_cell(cell.style_index)
                .and_then(|alignment| alignment.text_rotation)
                .is_some_and(|rotation| rotation == 255)
            })
          {
            // Stacked text uses a separate vertical layout, not an angle.
            return (None, height as f32);
          }
          let fonts = automatic_row_cell_fonts(
            &cells,
            row_style_index,
            &metrics.row_font_columns,
            styles,
            &mut font_extents,
            &merged_ranges,
            &HashMap::new(),
          );
          let (screen, printer) = grid.row_heights(
            fonts,
            row.thick_top.is_some_and(|value| value.as_bool()),
            row.thick_bot.is_some_and(|value| value.as_bool()),
          );
          (Some(screen), printer)
        });
      let automatic_screen_height_pt = automatic_row_extents.and_then(|(screen, _)| screen);
      let automatic_printer_height_pt = automatic_row_extents.map(|(_, printer)| printer);
      CalcRow {
        row_index: Some(row_index),
        binary_span_start: 0,
        span_end_column: worksheet_row_spans(row)
          .map(|(_, last)| last)
          .max()
          .unwrap_or(0),
        // ECMA-376 Part 1 §18.3.1.73 defines ht in points. Do not replace
        // authored XML with LibreOffice's supplemental 0.75pt compatibility
        // import grid; fixed-output scaling and device quantization happen
        // after the worksheet geometry has retained this value.
        height: row.height,
        dy_descent_pt: row
          .dy_descent
          .filter(|value| value.is_finite() && *value >= 0.0)
          .map(|value| value as f32 * screen_pixel_width_pt()),
        explicit_wrapped_line_count,
        automatic_font_height_pt,
        automatic_screen_height_pt,
        automatic_printer_height_pt,
        custom_height,
        thick_top: row.thick_top.is_some_and(|value| value.as_bool()),
        thick_bottom: row.thick_bot.is_some_and(|value| value.as_bool()),
        style_index: row_style_index,
        hidden: row.hidden.is_some_and(|value| value.as_bool()),
        cells,
      }
    })
    .collect()
}

fn automatic_rich_run_style(
  base_style: &crate::model::TextStyle,
  run: &super::workbook::SharedStringRun,
) -> crate::model::TextStyle {
  let mut style = super::display::xlsx_rich_text_run_style(base_style, run, 1.0);
  let nominal_size = run.font_size_pt.unwrap_or(
    base_style
      .automatic_escapement_font_size_pt
      .unwrap_or(base_style.font_size_pt),
  );
  if let Some(size) = &mut style.automatic_escapement_font_size_pt {
    *size = nominal_size;
  } else {
    style.font_size_pt = nominal_size;
  }
  style
}

fn automatic_rich_cell_spans(
  cell: &CalcCell,
  base_style: &crate::model::TextStyle,
) -> (
  String,
  Vec<(std::ops::Range<usize>, crate::model::TextStyle)>,
) {
  let mut text = String::new();
  let spans = cell
    .rich_text_runs
    .iter()
    .map(|run| {
      let start = text.len();
      text.push_str(&run.text);
      (start..text.len(), automatic_rich_run_style(base_style, run))
    })
    .collect();
  (text, spans)
}

fn automatic_rich_font_row_extents(style: &crate::model::TextStyle) -> Option<AutomaticRowExtents> {
  let char_set = if style.font_charset == Some(ooxmlsdk_fonts::FontCharset::Symbol) {
    2
  } else {
    0
  };
  automatic_text_font_row_extents(style, char_set)
}

fn phonetic_font_row_band_px(style: &crate::model::TextStyle) -> Option<f32> {
  let face_data = crate::fonts::cached_text_face(style)?;
  let face = skrifa::FontRef::from_index(face_data.data.as_slice(), face_data.index).ok()?;
  let char_set = if style.font_charset == Some(ooxmlsdk_fonts::FontCharset::Symbol) {
    2
  } else {
    0
  };
  let (_, font) = worksheet_font_metrics(&face, style, worksheet_font_ppem(style), char_set)?;
  // The reading band adds the screen font's Windows ascent and descent
  // and one pixel of clearance above the base text. Convert the complete
  // row to printer dots through the same Normal font grid as other rows.
  Some(font.height_px() + 1.0)
}

fn automatic_rich_line_box(
  spans: &[(std::ops::Range<usize>, crate::model::TextStyle)],
  lines: &[std::ops::Range<usize>],
  base_font: AutomaticRowExtents,
) -> AutomaticRowExtents {
  let run_fonts: Vec<_> = spans
    .iter()
    .map(|(range, style)| {
      (
        range,
        automatic_rich_font_row_extents(style).unwrap_or(base_font),
      )
    })
    .collect();
  let mut remaining = run_fonts.as_slice();
  let mut line_boxes = lines.iter().map(|line| {
    while let Some((range, _)) = remaining.first()
      && range.end <= line.start
    {
      remaining = &remaining[1..];
    }
    let mut fonts = remaining
      .iter()
      .take_while(|(range, _)| range.start < line.end)
      .map(|(_, font)| *font);
    let mut box_extents = fonts.next().unwrap_or(base_font);
    for font in fonts {
      box_extents.include(font);
    }
    box_extents
  });
  let mut block = line_boxes.next().unwrap_or(base_font);
  for line in line_boxes {
    let preceding_height = block.height_px();
    block = AutomaticRowExtents {
      ascent_px: preceding_height + line.ascent_px,
      descent_px: line.descent_px,
      minimum_height_px: preceding_height + line.minimum_height_px,
    };
  }
  block
}

fn automatic_row_cell_fonts(
  cells: &[CalcCell],
  row_style_index: Option<u32>,
  columns: &[RowFontColumn],
  styles: &StylesCatalog,
  font_extents: &mut HashMap<Option<u32>, Option<AutomaticRowExtents>>,
  merged_ranges: &[CellRange],
  rich_final_lines: &HashMap<CellAddress, std::ops::Range<usize>>,
) -> AutomaticRowFonts {
  let mut fonts = row_style_index
    .and_then(|index| {
      automatic_font_row_extents(styles, Some(index)).map(|font| {
        let mut fonts = AutomaticRowFonts::default();
        fonts.include(font, styles.alignment_for_cell(Some(index)));
        fonts
      })
    })
    .unwrap_or_else(|| {
      let mut fonts = AutomaticRowFonts::default();
      let occupied = RowFontColumn::occupied_columns(cells, columns);
      for column in columns {
        if !column.is_covered_by(&occupied)
          && let Some(font) = *font_extents
            .entry(column.style)
            .or_insert_with(|| automatic_font_row_extents(styles, column.style))
        {
          fonts.include(font, styles.alignment_for_cell(column.style));
        }
      }
      fonts
    });
  for cell in cells {
    let Some(address) = cell.address() else {
      continue;
    };
    let alignment = styles.text_alignment_for_cell(cell.style_index, cell.phonetics.is_some());
    // At a quarter turn AutoFit uses the projected advance below. The
    // unrotated font box would impose a second minimum, even on empty
    // formatted cells. Excel's 18 and 32 pt controls keep the same row
    // height for blanks, then grow with the width of the first letter.
    if matches!(alignment.and_then(|a| a.text_rotation), Some(90 | 180)) {
      continue;
    }
    let wrapped_content =
      alignment.is_some_and(|alignment| alignment.wrap_text) && cell.has_stored_content();
    let merged = merged_ranges.iter().find(|range| {
      (range.start.row != range.end.row || wrapped_content && range.start == address)
        && range.contains(address)
    });
    if merged.is_some_and(|range| range.start.row != range.end.row) {
      continue;
    }
    // A wrapped horizontal merge with a value contributes only the final
    // line's descent for bottom alignment. An explicitly empty string is a
    // value. A cell with formatting alone still contributes its font box.
    let descent_only = merged.is_some_and(|range| range.start.col != range.end.col);
    if descent_only && !font_participates_in_fixed_output_row_baseline(alignment) {
      continue;
    }
    let phonetic_band_px = cell.phonetics.as_ref().and_then(|phonetics| {
      phonetic_font_row_band_px(&styles.indexed_text_style(phonetics.font_id))
    });
    let mut include = |mut font: AutomaticRowExtents| {
      if descent_only {
        font.ascent_px = 0.0;
        font.minimum_height_px = 0.0;
      } else if let Some(band) = phonetic_band_px {
        // A visible phonetic row reserves its font band even when there
        // are no saved readings. Its ascent is above the cell's baseline.
        font.ascent_px += band;
        font.minimum_height_px += band;
      }
      fonts.include(font, alignment);
    };
    if (!descent_only || cell.rich_text_runs.iter().all(|run| run.text.is_empty()))
      && let Some(font) = *font_extents
        .entry(cell.style_index)
        .or_insert_with(|| automatic_font_row_extents(styles, cell.style_index))
    {
      include(font);
    }
    if cell.rich_text_runs.is_empty() {
      continue;
    }
    let base_style = styles.text_style_for_cell(cell.style_index);
    let last_line = rich_final_lines.get(&address);
    let mut offset = 0;
    for run in &cell.rich_text_runs {
      let start = offset;
      offset += run.text.len();
      if run.text.is_empty()
        || last_line.is_some_and(|range| start >= range.end || offset <= range.start)
      {
        continue;
      }
      // AutoFit measures authored screen fonts, even when a number format
      // subsequently paints the value using the cell font.
      let style = automatic_rich_run_style(&base_style, run);
      if let Some(font) = automatic_rich_font_row_extents(&style) {
        include(font);
      }
    }
  }
  fonts
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SheetSource {
  Biff,
  SpreadsheetMl,
}

fn apply_automatic_text_row_heights(
  rows: &mut [CalcRow],
  geometry: &SheetGeometry,
  metrics: &SheetMetrics,
  styles: &StylesCatalog,
  source: SheetSource,
) -> bool {
  let Some(grid) = metrics.automatic_row_grid else {
    return false;
  };
  let printer_height_limit_pt =
    grid.print_manual_height_pt(f64::from(OFFICE_AUTOMATIC_ROW_HEIGHT_LIMIT_PT));
  let mut text_metrics = TextMetrics::new();
  let mut font_extents = HashMap::new();
  let mut screen_grid = None;
  let mut worksheet_grid = |text_metrics: &mut TextMetrics| {
    *screen_grid.get_or_insert_with(|| {
      let normal = styles.default_font_text_style();
      let columns = metrics
        .theme_column_grid
        .or(metrics.legacy_themed_column_grid)
        .or_else(|| PrinterColumnGrid::from_style(&normal));
      let increment = text_metrics
        .gdi_device_character_advances_pt("   ", &normal, OFFICE_WORKSHEET_FONT_DPI)
        .map_or_else(
          || styles.fixed_output_alignment_indent_increment_pt(text_metrics),
          |advances| advances.iter().sum::<f32>(),
        );
      (columns, increment)
    })
  };
  // Japanese and Big5 sheets fit on the screen grid. At 192 dpi a
  // 169-pixel column fits six proportional Japanese glyphs on one line
  // even when the print device can paint only five.
  let use_screen_width = styles.normal_style_uses_theme_east_asian_font()
    || metrics.unprofiled_excel_font_grid
      && matches!(styles.font_charset_for_cell(None), Some(128 | 136));
  let mut changed = false;
  for row in rows {
    let Some(mut height) = row
      .automatic_printer_height_pt
      .filter(|_| !row.custom_height)
    else {
      continue;
    };
    let mut screen_height_pt = row.automatic_screen_height_pt;
    let mut wrapped = false;
    let mut rich_final_lines = HashMap::new();
    let mut wrapped_cell_fonts = Vec::new();
    for cell in &row.cells {
      if screen_height_pt.is_none() || cell.rich_text_runs.is_empty() {
        continue;
      }
      let Some(address) = cell.address() else {
        continue;
      };
      let alignment = styles.text_alignment_for_cell(cell.style_index, cell.phonetics.is_some());
      if !alignment.is_some_and(|alignment| {
        alignment.wrap_text
          && alignment
            .vertical
            .is_none_or(|vertical| vertical == x::VerticalAlignmentValues::Bottom)
          && alignment.text_rotation.unwrap_or(0) == 0
          && !alignment.shrink_to_fit
      }) || !geometry.merged_ranges.iter().any(|range| {
        range.start.row == range.end.row
          && range.start.col != range.end.col
          && range.start == address
      }) {
        continue;
      }
      let base_style = styles.text_style_for_cell(cell.style_index);
      if base_style.baseline_shift_pt.abs() > f32::EPSILON
        || cell.display_text.contains(['\r', '\n'])
      {
        continue;
      }
      let (text, spans) = automatic_rich_cell_spans(cell, &base_style);
      if spans
        .iter()
        .any(|(_, style)| style.baseline_shift_pt.abs() > f32::EPSILON)
      {
        continue;
      }
      // Office's merged AutoFit limitation does not suppress the final
      // line's baseline descent. Native font/width/tail controls distinguish
      // the anchor column width from the merged range and the final line
      // from a whole-string font maximum. Printing scale does not own it.
      if let Some(range) = super::display::rich_cell_screen_line_ranges(
        &text,
        &spans,
        geometry.column_width_pt(address.col),
        &mut text_metrics,
        styles.auxiliary_line_break_font(),
        false,
      )
      .and_then(|mut lines| lines.pop())
      {
        rich_final_lines.insert(address, range);
      }
    }
    for (position, cell) in row.cells.iter().enumerate() {
      let Some(address) = cell.address() else {
        continue;
      };
      if cell.display_text.is_empty()
        || geometry
          .merged_ranges
          .iter()
          .any(|range| range.contains(address))
      {
        continue;
      }
      let alignment = styles.text_alignment_for_cell(cell.style_index, cell.phonetics.is_some());
      if let Some(stacked) = alignment.filter(|a| a.text_rotation == Some(255)) {
        let measured = automatic_font_row_extents(styles, cell.style_index).map(|font| {
          let slots = super::display::stacked_cell_text_slot_count(&cell.display_text);
          // AutoFit measures vertical indentation on the worksheet grid.
          // Arial 10 reserves 24 screen pixels per level (9 pt at 192 dpi).
          let levels = stacked.indent_levels();
          let indent_px = if levels > 0 {
            let (_, step) = worksheet_grid(&mut text_metrics);
            step * levels as f32 * OFFICE_WORKSHEET_FONT_DPI / units::POINTS_PER_INCH
          } else {
            0.0
          };
          // Excel retains a two-pixel outer allowance around the upright
          // slots. With a 38-pixel Calibri pitch, twenty slots make 762 px.
          (font.ascent_px + font.descent_px) * slots as f32 + 2.0 + indent_px
        });
        if let Some(screen_height) = measured {
          let extra_pixels = u8::from(row.thick_top) + u8::from(row.thick_bottom);
          let screen_pixels = screen_height + f32::from(extra_pixels);
          height = height.max(grid.print_height_from_screen_pixels(screen_pixels));
          screen_height_pt = screen_height_pt
            .map(|old| old.max(screen_pixels * units::POINTS_PER_INCH / OFFICE_WORKSHEET_FONT_DPI));
        } else if let Some(cached) = row.height {
          if cached as f32 > height {
            screen_height_pt = None;
          }
          height = height.max(cached as f32);
        }
        wrapped = true;
        continue;
      }
      if let Some(alignment) = alignment
        && let Some(degrees) = alignment
          .text_rotation
          .and_then(super::text::cell_text_rotation_degrees)
      {
        let style = styles.text_style_for_cell(cell.style_index);
        let measured = automatic_font_row_extents(styles, cell.style_index).and_then(|font| {
          rotated_text_row_height_px(
            &cell.display_text,
            &cell.rich_text_runs,
            &style,
            font,
            degrees,
            alignment
              .wrap_text
              .then_some(row.height.unwrap_or_default() as f32),
            &mut text_metrics,
          )
        });
        if let Some(screen_height) = measured {
          let extra_pixels = u8::from(row.thick_top) + u8::from(row.thick_bottom);
          let screen_pixels = screen_height + f32::from(extra_pixels);
          height = height.max(grid.print_height_from_screen_pixels(screen_pixels));
          screen_height_pt = screen_height_pt
            .map(|old| old.max(screen_pixels * units::POINTS_PER_INCH / OFFICE_WORKSHEET_FONT_DPI));
        } else if let Some(cached) = row.height {
          // Complex clusters or unavailable device metrics retain the prior
          // cache until their rotated measurement path is supported.
          if cached as f32 > height {
            screen_height_pt = None;
          }
          height = height.max(cached as f32);
        }
        wrapped = true;
        continue;
      }
      let Some(wrap_alignment) = alignment.filter(|alignment| alignment.wrap_text) else {
        continue;
      };
      let style = styles.text_style_for_cell(cell.style_index);
      let synthetic_bold = style.bold
        && crate::fonts::cached_text_face(&style).is_some_and(|face| face.synthetic_bold);
      // Wrapped Center Across Selection fits the same span that paints
      // the caption. Keep its individual cells for grid and border layout.
      let end_column =
        if wrap_alignment.horizontal == Some(x::HorizontalAlignmentValues::CenterContinuous) {
          let mut following = row.cells[position + 1..].iter();
          geometry.center_across_end_column(address, styles, |next| {
            following.find(|other| other.address() == Some(next))
          })
        } else {
          address.col
        };
      let width = geometry.column_range_width_pt(address.col, end_column);
      let hidden_column = (width <= 0.0)
        .then(|| {
          metrics
            .column_at(address.col)
            .filter(|column| column.hidden)
        })
        .flatten();
      if width <= 0.0 && hidden_column.is_none() {
        continue;
      }
      // AutoFit reserves the indent on the worksheet lattice. The print
      // lattice can still wrap a word past the resulting row's paint clip.
      // Hidden columns participate at their stored worksheet widths. A
      // synthesized-bold face adds a screen pixel per glyph during fitting.
      let levels = wrap_alignment.indent_levels();
      // The Normal font determines the worksheet column width. A Latin
      // BIFF run with an explicit face still uses its own integer advances
      // and insets when Normal resolves to an East Asian theme font.
      let integer_screen = source == SheetSource::Biff
        && levels == 0
        && hidden_column.is_none()
        && (!use_screen_width || styles.cell_overrides_east_asian_font(cell.style_index))
        && (cell.display_text.is_ascii()
          || !encoding_rs::WINDOWS_1252.encode(&cell.display_text).2);
      let (width, screen_metrics) = if levels > 0
        || hidden_column.is_some()
        || synthetic_bold
        || use_screen_width
        || integer_screen
      {
        let (columns, increment) = worksheet_grid(&mut text_metrics);
        let screen_width = columns.and_then(|grid| {
          if let Some(column) = hidden_column {
            Some(metrics.authored_screen_column_width_pt(Some(column), grid))
          } else if end_column > address.col {
            Some(
              (address.col..=end_column)
                .filter_map(|col| metrics.screen_column_width_pt(col, grid))
                .sum(),
            )
          } else {
            metrics.screen_column_width_pt(address.col, grid)
          }
        });
        let width = screen_width.unwrap_or(width);
        if width <= 0.0 {
          continue;
        }
        (width - increment * levels as f32, screen_width.is_some())
      } else {
        (width, false)
      };
      use super::display::CellTextWrapMetrics;
      let measurement = if !screen_metrics {
        CellTextWrapMetrics::Natural
      } else if synthetic_bold {
        CellTextWrapMetrics::WorksheetSyntheticBold
      } else if integer_screen {
        CellTextWrapMetrics::WorksheetInteger {
          fixed_inset_px: None,
        }
      } else if style
        .font_family
        .as_deref()
        .is_some_and(|family| family.eq_ignore_ascii_case("Verdana"))
      {
        // The indented Verdana controls reserve twelve screen pixels.
        CellTextWrapMetrics::WorksheetInteger {
          fixed_inset_px: Some(12),
        }
      } else {
        CellTextWrapMetrics::WorksheetScreen
      };
      let Some(mut block) = automatic_font_row_extents(styles, cell.style_index) else {
        continue;
      };
      if !cell.rich_text_runs.is_empty() {
        let (text, spans) = automatic_rich_cell_spans(cell, &style);
        if let Some(lines) = super::display::rich_cell_screen_line_ranges(
          &text,
          &spans,
          width,
          &mut text_metrics,
          styles.auxiliary_line_break_font(),
          integer_screen && screen_metrics,
        ) {
          if let Some((last, [_, ..])) = lines.split_last() {
            // Earlier rich lines contribute their full heights. The last
            // line supplies the baseline extents shared with adjacent cells.
            let block = automatic_rich_line_box(&spans, &lines, block);
            rich_final_lines.insert(address, last.clone());
            wrapped_cell_fonts.push((block, alignment));
          }
          continue;
        }
      }
      let lines = super::display::cell_text_wrapped_line_count(
        &cell.number_formatted_text(styles),
        width,
        &style,
        &mut text_metrics,
        styles.auxiliary_line_break_font(),
        measurement,
      );
      if lines <= 1 {
        continue;
      }
      // A bottom-aligned block contributes all preceding lines above the
      // final row baseline. The neighboring cells can deepen that baseline's
      // lower extent. Native 48962 controls vary the neighboring font and
      // line count independently. Top and center own their own block heights.
      block.ascent_px += block.height_px() * (lines - 1) as f32;
      wrapped_cell_fonts.push((block, alignment));
    }
    if !rich_final_lines.is_empty() || !wrapped_cell_fonts.is_empty() {
      let mut fonts = automatic_row_cell_fonts(
        &row.cells,
        row.style_index,
        &metrics.row_font_columns,
        styles,
        &mut font_extents,
        &geometry.merged_ranges,
        &rich_final_lines,
      );
      for (block, alignment) in wrapped_cell_fonts {
        fonts.include(block, alignment);
      }
      let extra_pixels = u8::from(row.thick_top) + u8::from(row.thick_bottom);
      let screen_pixels = fonts.height_px() + f32::from(extra_pixels);
      let print_height = grid.print_height_from_screen_pixels(screen_pixels);
      let screen_height = screen_pixels * units::POINTS_PER_INCH / OFFICE_WORKSHEET_FONT_DPI;
      if wrapped {
        height = height.max(print_height);
        screen_height_pt = screen_height_pt.map(|old| old.max(screen_height));
      } else {
        height = print_height;
        screen_height_pt = Some(screen_height);
      }
      wrapped = true;
    }
    if wrapped {
      let height = height.min(printer_height_limit_pt);
      changed |= row.automatic_printer_height_pt != Some(height)
        || row.explicit_wrapped_line_count.is_some();
      row.automatic_printer_height_pt = Some(height);
      row.automatic_screen_height_pt =
        screen_height_pt.map(|height| height.min(OFFICE_AUTOMATIC_ROW_HEIGHT_LIMIT_PT));
      row.explicit_wrapped_line_count = None;
    }
  }
  changed
}

fn rotated_text_row_height_px(
  text: &str,
  runs: &[SharedStringRun],
  style: &crate::model::TextStyle,
  font: AutomaticRowExtents,
  degrees: f32,
  wrap_height_pt: Option<f32>,
  metrics: &mut TextMetrics,
) -> Option<f32> {
  // Office AutoFit measures the screen font before rotating the text block.
  // Its two horizontal insets are quarter-digit widths, rounded to screen
  // pixels; the extent includes one final pixel. The 90-degree font/size/
  // bold/length controls establish this width independently of the angle.
  let mut digit = rotated_screen_text_width_px("0", style, metrics)?;
  let font_height = font.ascent_px + font.descent_px;
  if let Some(height) = wrap_height_pt
    && degrees.abs() == 90.0
    && height.is_finite()
    && height > 0.0
    && runs.is_empty()
  {
    // A quarter turn makes the saved row height the wrapping extent.
    // Excel AutoFit keeps the longest resulting line, so changing only
    // the starting row height can change the final height.
    let inset = 2.0 * (digit / 4.0).ceil() + 1.0;
    let available = (height * OFFICE_WORKSHEET_FONT_DPI / units::POINTS_PER_INCH).round() - inset;
    let lines = super::display::wrapped_cell_text_ranges(
      text,
      available.max(1.0),
      false,
      None,
      true,
      |range| rotated_screen_text_width_px(&text[range], style, metrics).unwrap_or(f32::INFINITY),
    );
    let longest = lines.into_iter().try_fold(0.0_f32, |width, range| {
      Some(width.max(rotated_screen_text_width_px(&text[range], style, metrics)?))
    })?;
    return Some(longest.round() + inset);
  }
  let (width, height) = if wrap_height_pt.is_some() {
    let width = text.lines().try_fold(0.0_f32, |width, line| {
      Some(width.max(rotated_screen_text_width_px(line, style, metrics)?))
    })?;
    (width, font_height * text.lines().count().max(1) as f32)
  } else if runs.is_empty() {
    let text = super::text::unwrapped_cell_text(text);
    (
      rotated_screen_text_width_px(&text, style, metrics)?,
      font_height,
    )
  } else {
    // Excel fits an unwrapped rich value as one line, even across stored
    // breaks. Each portion contributes its own font advances and extents.
    let mut line = font;
    let mut width = 0.0;
    for run in runs {
      let text = super::text::unwrapped_cell_text(&run.text);
      if text.is_empty() {
        continue;
      }
      let style = automatic_rich_run_style(style, run);
      line.include(automatic_rich_font_row_extents(&style)?);
      digit = digit.max(rotated_screen_text_width_px("0", &style, metrics)?);
      width += rotated_screen_text_width_px(&text, &style, metrics)?;
    }
    (width, line.ascent_px + line.descent_px)
  };
  let padded_width = width + 2.0 * (digit / 4.0).ceil() + 1.0;
  let (sin, cos) = degrees.abs().to_radians().sin_cos();
  Some((padded_width * sin + height * cos.max(0.0)).ceil())
}

fn rotated_screen_text_width_px(
  text: &str,
  style: &crate::model::TextStyle,
  metrics: &mut TextMetrics,
) -> Option<f32> {
  // Worksheet GDI positions each character independently, including "ti".
  let mut style = style.clone();
  style.ligatures = Some(crate::common::OpenTypeLigatures::default());
  let face = crate::fonts::cached_text_face(&style)?;
  let pixels_per_point = OFFICE_WORKSHEET_FONT_DPI / units::POINTS_PER_INCH;
  if !face.synthetic_bold
    && let Some(extent) =
      metrics.gdi_printer_text_extents_pt(text, &style, OFFICE_WORKSHEET_FONT_DPI)
  {
    return Some(extent.unpositioned_width_pt * pixels_per_point);
  }
  // hdmx also supplies widths for spaces without a hintable outline.
  let advances =
    metrics.gdi_device_character_advances_pt(text, &style, OFFICE_WORKSHEET_FONT_DPI)?;
  let synthetic_bold_width = if face.synthetic_bold {
    advances.len() as f32
  } else {
    0.0
  };
  Some(advances.iter().sum::<f32>() * pixels_per_point + synthetic_bold_width)
}

fn digit_width_to_points(value: f32, digit_width_pt: f32) -> f32 {
  // UnitConverter::scaleValue(value, Unit::Digit, Unit::Twip).
  value * digit_width_pt
}

fn digit_width_to_lo_points(value: f32, digit_width_pt: f32) -> f32 {
  (digit_width_to_points(value, digit_width_pt) * units::TWIPS_PER_POINT).round()
    / units::TWIPS_PER_POINT
}

fn stored_column_width_to_screen_pixels(width: f64, maximum_digit_width_px: u32) -> f32 {
  let maximum_digit_width_px = f64::from(maximum_digit_width_px.max(1));
  // Excel first loads the authored value into whole 1/256-character units.
  // The half-MDW correction then restores the whole worksheet pixel count.
  let stored_units = (256.0 * width).trunc();
  let width_px = (((stored_units + (128.0 / maximum_digit_width_px).trunc()) / 256.0)
    * maximum_digit_width_px)
    .trunc();
  width_px as f32
}

fn stored_column_width_to_printer_points(
  width: f64,
  screen_digit_width_px: u32,
  printer_digit_width_pt: f32,
) -> f32 {
  // Excel first restores col@width to integral worksheet pixels using the
  // Normal font's MDW (ECMA-376 18.3.1.13), then realizes that width on the
  // printer. Arial 10 uses 15 pixels at the 192dpi worksheet device and
  // 46 dots at 600dpi. InvalidPrintArea's 5.5703125 restores 84 pixels,
  // hence 258 printer dots: multiplying col@width directly by 46 dots
  // loses enough width to put an extra column on its first printed page.
  let pixels = stored_column_width_to_screen_pixels(width, screen_digit_width_px);
  units::quantize_points_to_office_print_grid(
    pixels * printer_digit_width_pt / screen_digit_width_px.max(1) as f32,
  )
}

fn measured_digit_width_pt(style: &crate::model::TextStyle) -> f32 {
  // Unit::Digit to 2mm, then UnitConverter::finalizeImport() replaces it with
  // the default font XFont maximum width across '0'..'9'. Explicit column
  // widths retain this document-font measure. The caller separately derives
  // the localized application default width when theme1.xml is absent.
  let mut text_metrics = TextMetrics::new();
  let digit_width = ('0'..='9')
    .map(|ch| {
      let mut encoded = [0; 4];
      text_metrics.measure_text(ch.encode_utf8(&mut encoded), style)
    })
    .fold(0.0_f32, f32::max);
  if digit_width > 0.0 {
    digit_width
  } else {
    units::millimeters_to_points(CALC_DIGIT_WIDTH_MM)
  }
}

fn quantize_digit_width_to_screen_pixel(width_pt: f32) -> f32 {
  (width_pt / screen_pixel_width_pt()).round().max(1.0) * screen_pixel_width_pt()
}

fn automatic_default_row_height_pt(styles: &StylesCatalog, dy_descent_pt: Option<f32>) -> f32 {
  // A false sheetFormatPr@customHeight marks the default row height as
  // automatic. LibreOffice's tdf#124741/tdf#168892 calibration keeps that
  // distinction because Excel otherwise recalculates the stored height.
  // Derive the printable height from the resolved Normal font rather than
  // treating the serialized defaultRowHeight as a manual measurement. Excel
  // leaves one screen-pixel worth of leading above and below the font box and
  // stores row heights on the 96 dpi (0.75 pt) grid.
  let style = styles.default_font_text_style();
  let mut text_metrics = TextMetrics::new();
  let natural_height = text_metrics.vertical_metrics(&style).line_height_pt();
  if let Some(dy_descent_pt) = dy_descent_pt.filter(|value| value.is_finite() && *value >= 0.0) {
    // x14ac:dyDescent carries the font-dependent descent that Excel adds to
    // an automatic row. The remaining leading is one 96dpi worksheet pixel.
    // The computed height is not rounded back to the 0.75pt storage grid, but
    // Excel fixed output does truncate it to the 600dpi printer-device grid:
    // the Aptos Narrow 12 / dyDescent=0.25 fixture is emitted as 13.44pt.
    // The fixed-format printer device contributes a small fractional leading
    // after the screen-pixel and dyDescent terms. Calibri 11 with
    // dyDescent=0.25 resolves to Office's observed 12.48pt automatic row.
    // Japanese Gothic 11 retains the legacy device leading with an authored
    // dyDescent. Native height-cache and manual-row controls distinguish its
    // 113-dot automatic row from the 112-dot result of the modern leading.
    let leading = if styles.normal_style_uses_japanese_gothic_11_minor_theme() {
      OFFICE_LEGACY_FONT_ROW_PRINTER_LEADING_PT
    } else {
      OFFICE_AUTOMATIC_ROW_PRINTER_LEADING_PT
    };
    let printer_height = natural_height + screen_pixel_width_pt() + dy_descent_pt + leading;
    return (printer_height * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).floor()
      * units::POINTS_PER_INCH
      / units::OFFICE_FIXED_OUTPUT_DPI;
  }
  let padded_height = natural_height + 2.0 * screen_pixel_width_pt();
  // MSO row measurements are truncated to the device grid; LO mirrors this
  // for imported OOXML heights in WorksheetFragment::importSheetFormatPr.
  (padded_height / screen_pixel_width_pt()).floor() * screen_pixel_width_pt()
}

fn automatic_explicit_font_row_height_pt(
  styles: &StylesCatalog,
  dy_descent_pt: Option<f32>,
) -> f32 {
  // A cached defaultRowHeight with customHeight=false is recalculated from
  // the Normal font by Excel's print device. For explicit legacy fonts such
  // as Arial, the fixed-output row box is the font line box plus one 96 dpi
  // worksheet pixel and one eighth point of printer-device leading. When
  // x14ac:dyDescent is present it contributes the authored bottom-to-baseline
  // distance for the explicit Calibri 11 application profile before Office
  // truncates the result to its 600dpi print grid. Legacy Arial profiles keep
  // their established font-box path; their cached dyDescent is not an
  // additional default-row term.
  let style = styles.default_font_text_style();
  let mut text_metrics = TextMetrics::new();
  automatic_explicit_font_row_height_from_natural(
    text_metrics.vertical_metrics(&style).line_height_pt(),
    styles
      .normal_style_uses_explicit_calibri_11()
      .then_some(dy_descent_pt)
      .flatten(),
  )
}

fn columns_use_default_font(worksheet: &x::Worksheet, styles: &StylesCatalog) -> bool {
  let default = styles.default_font_text_style();
  worksheet
    .columns
    .iter()
    .flat_map(|columns| &columns.column)
    .filter_map(|column| column.style)
    .all(|index| {
      let style = styles.text_style_for_cell(Some(index));
      style.font_family == default.font_family
        && style.fallback_font_family == default.fallback_font_family
        && style.east_asia_font_family == default.east_asia_font_family
        && style.font_size_pt == default.font_size_pt
        && style.bold == default.bold
        && style.italic == default.italic
    })
}

fn automatic_device_font_row_height_pt(styles: &StylesCatalog) -> Option<f32> {
  let font = styles.font_records.first();
  if font.is_none() && !styles.has_implicit_minor_theme() {
    return None;
  }
  let style = styles.default_font_text_style();
  let char_set = if font.is_some_and(|font| font.charset == Some(2)) {
    2
  } else {
    0
  };
  printer_font_line_height_pt(&style, char_set, &mut TextMetrics::new())
}

pub(super) fn printer_font_line_height_pt(
  style: &crate::model::TextStyle,
  char_set: u8,
  text_metrics: &mut TextMetrics,
) -> Option<f32> {
  printer_font_line_extents_px(style, char_set, text_metrics)
    .map(|(height, _)| height * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI)
}

pub(super) fn printer_font_line_extents_px(
  style: &crate::model::TextStyle,
  char_set: u8,
  text_metrics: &mut TextMetrics,
) -> Option<(f32, f32)> {
  let metrics = printer_font_vertical_metrics(style, char_set, text_metrics)?;
  let (height, upper) = metrics.line_extents_px(f32::from(printer_font_ppem(style)));
  // Accounting underlines extend the lower part of a printer edit line.
  // The wrapped Verdana controls measure this pitch between its baselines.
  let reserve = match style.spreadsheet_underline {
    Some(x::UnderlineValues::SingleAccounting) => {
      3.0 * super::text::printer_single_underline_thickness_px(style, text_metrics)
    }
    Some(x::UnderlineValues::DoubleAccounting) => {
      3.0 * super::text::double_underline_thickness_px(metrics.descent_px) + 1.0
    }
    _ => 0.0,
  };
  Some((height + reserve, upper))
}

pub(super) fn printer_script_line_extents_px(
  style: &crate::model::TextStyle,
  char_set: u8,
  text_metrics: &mut TextMetrics,
) -> Option<(f32, f32)> {
  let alignment = super::text::automatic_vertical_alignment(style)?;
  let mut nominal = style.clone();
  super::text::restore_automatic_escapement(&mut nominal);
  let (height, upper) = printer_font_line_extents_px(&nominal, char_set, text_metrics)?;
  let font = printer_font_vertical_metrics(&nominal, char_set, text_metrics)?;
  let (size, shift) = super::text::vertical_alignment_device_metrics(
    f32::from(printer_font_ppem(&nominal)),
    alignment,
  );
  nominal.font_size_pt = size * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let script = printer_font_vertical_metrics(&nominal, char_set, text_metrics)?;
  // Excel retains the nominal printer box. A raised run moves the
  // shared baseline down by its excess ascent. Lowering a run leaves
  // that baseline in place and extends the line below it.
  let excess = font.script_overflow_px(script, shift);
  Some((
    height + excess,
    upper + if shift > 0.0 { excess } else { 0.0 },
  ))
}

fn printer_font_ppem(style: &crate::model::TextStyle) -> u16 {
  (style.font_size_pt * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH)
    .round()
    .clamp(1.0, f32::from(u16::MAX)) as u16
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PrintHeadingMetrics {
  digit_width_pt: f32,
  line_height_pt: f32,
}

impl PrintHeadingMetrics {
  fn from_styles(styles: &StylesCatalog) -> Self {
    let mut font = styles.default_font_text_style();
    super::text::scale_text_style_for_fixed_output(&mut font, 1.0);
    let mut text_metrics = TextMetrics::new();
    let digit_width_pt = text_metrics
      .excel_unrotated_character_advances_pt("0123456789", &font)
      .and_then(|widths| widths.iter().copied().reduce(f32::max))
      .unwrap_or_else(|| text_metrics.measure_text("0", &font));
    let line_height_pt = printer_font_vertical_metrics(&font, 0, &mut text_metrics).map_or_else(
      || text_metrics.vertical_metrics(&font).line_height_pt(),
      |metrics| {
        (metrics.height_px() + metrics.external_leading_px) * units::POINTS_PER_INCH
          / units::OFFICE_FIXED_OUTPUT_DPI
      },
    );
    Self {
      digit_width_pt,
      line_height_pt,
    }
  }

  fn size_pt(self, last_printed_row: u32, scale: f32) -> (f32, f32) {
    let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
    // The reservation belongs to the Normal font. Changing the first row or
    // column leaves it fixed. Allow three digits plus side padding, increasing
    // the width by one digit for each additional digit in the print range.
    let row_digits = last_printed_row.max(100).ilog10() + 1;
    let width = self.digit_width_pt * (row_digits as f32 + 0.5) + 9.0 * dot;
    let height = self.line_height_pt + 8.0 * dot;
    let snap = units::quantize_points_to_office_print_grid;
    (snap(width * scale), snap(height * scale))
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PrinterFontVerticalMetrics {
  pub(super) ascent_px: f32,
  pub(super) descent_px: f32,
  pub(super) external_leading_px: f32,
}

impl PrinterFontVerticalMetrics {
  fn script_overflow_px(self, script: Self, shift_px: f32) -> f32 {
    if shift_px > 0.0 {
      (script.ascent_px + shift_px - self.ascent_px).max(0.0)
    } else {
      (script.descent_px - shift_px - self.descent_px).max(0.0)
    }
  }

  pub(super) fn height_px(self) -> f32 {
    self.ascent_px + self.descent_px
  }

  fn line_extents_px(self, em_px: f32) -> (f32, f32) {
    // Excel's nominal printer cache constructs the upper and lower extents
    // independently before adding device padding. In particular, internal
    // leading can exceed descent: Symbol18 has A151/D33/I34 and a193-dot
    // complete line, one dot taller than TM height + external leading +8.
    // Native constructor controls cover67 metric sets, including the split
    // of odd external leading and the minimum extents of very small fonts.
    // GDI's negative lfHeight selects the em box, so I = TM height - em.
    let internal = self.height_px() - em_px;
    let leading = self.external_leading_px;
    let half_leading = (leading / 2.0).floor();
    let padding = ((screen_pixel_width_pt() + OFFICE_LEGACY_FONT_ROW_PRINTER_LEADING_PT)
      * units::OFFICE_FIXED_OUTPUT_DPI
      / units::POINTS_PER_INCH)
      .ceil();
    let minimum_lower = if self.height_px() >= 2.0 { 2.0 } else { 1.0 };
    let lower = (internal + half_leading)
      .max(self.descent_px + (leading - half_leading - padding).max(0.0))
      .max(minimum_lower);
    let minimum_body = if self.descent_px == 1.0 { 0.0 } else { 2.0 };
    let upper = (lower - internal + self.ascent_px)
      .min(self.ascent_px - internal + (internal + leading).max(minimum_body));
    (upper + lower + padding, upper)
  }
}

pub(super) fn printer_font_vertical_metrics(
  style: &crate::model::TextStyle,
  char_set: u8,
  text_metrics: &mut TextMetrics,
) -> Option<PrinterFontVerticalMetrics> {
  let ppem = printer_font_ppem(style);
  if let Some(font) = super::stock_vector_font::StockVectorFont::for_style(style) {
    return Some(font.printer_metrics(ppem));
  }
  let face_data = text_metrics.cached_text_face(style)?;
  let face = skrifa::FontRef::from_index(face_data.data.as_slice(), face_data.index).ok()?;
  device_font_vertical_metrics(&face, ppem, char_set)
}

fn device_font_vertical_metrics(
  face: &skrifa::FontRef<'_>,
  ppem: u16,
  char_set: u8,
) -> Option<PrinterFontVerticalMetrics> {
  use skrifa::raw::TableProvider;
  use skrifa::raw::types::Tag;

  let units_per_em = f32::from(face.head().ok()?.units_per_em());
  if units_per_em <= 0.0 {
    return None;
  }
  let hhea = face.hhea().ok()?;
  let os2 = face.os2().ok()?;
  let (ascent_px, descent_px) = face
    .table_data(Tag::new(b"VDMX"))
    .and_then(|table| {
      emfsdk_render::font::vdmx_vertical_device_metrics(table.as_bytes(), ppem, char_set)
    })
    .map_or_else(
      || {
        // Without VDMX, GDI rounds the Windows ascent and descent separately.
        // Liberation Sans 11 at 600dpi gives 83 + 19 pixels, whereas Arial's
        // VDMX raises the same design descent to 20. Office marker controls
        // distinguish the resulting 13.56pt and 13.68pt automatic rows.
        let scale = f32::from(ppem) / units_per_em;
        (
          (f32::from(os2.us_win_ascent()) * scale).round(),
          (f32::from(os2.us_win_descent()) * scale).round(),
        )
      },
      |metrics| (metrics.ascent as f32, metrics.descent as f32),
    );
  let design_leading = i32::from(hhea.ascender().to_i16()) - i32::from(hhea.descender().to_i16())
    + i32::from(hhea.line_gap().to_i16())
    - i32::from(os2.us_win_ascent())
    - i32::from(os2.us_win_descent());
  let external_leading_px = (design_leading.max(0) as f32 * f32::from(ppem) / units_per_em).round();
  Some(PrinterFontVerticalMetrics {
    ascent_px,
    descent_px,
    external_leading_px,
  })
}

pub(super) fn rotated_printer_font_ascent_delta_px(
  style: &crate::model::TextStyle,
  char_set: u8,
  text_metrics: &mut TextMetrics,
) -> Option<f32> {
  let font = printer_font_vertical_metrics(style, char_set, text_metrics)?;
  let (ascent, _) = rotated_printer_font_extents_px(style, text_metrics)?;
  Some(ascent - font.ascent_px)
}

pub(super) fn rotated_printer_font_extents_px(
  style: &crate::model::TextStyle,
  text_metrics: &mut TextMetrics,
) -> Option<(f32, f32)> {
  use skrifa::raw::TableProvider;

  let face = text_metrics.cached_text_face(style)?;
  let head = skrifa::FontRef::from_index(face.data.as_slice(), face.index)
    .ok()?
    .head()
    .ok()?;
  let units_per_em = f32::from(head.units_per_em());
  if units_per_em <= 0.0 {
    return None;
  }
  // Off-axis GetTextMetrics uses the face's full outline bounds and GDI's
  // rotation reserve. An axis-aligned font uses its Windows extents.
  let ppem = f32::from(printer_font_ppem(style));
  let extent = |bound: f32| {
    ((bound / units_per_em + crate::text_metrics::GDI_ROTATED_FONT_EM_PADDING) * ppem).ceil()
  };
  Some((
    extent(f32::from(head.y_max())),
    extent(-f32::from(head.y_min())),
  ))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct AutomaticRowExtents {
  ascent_px: f32,
  descent_px: f32,
  minimum_height_px: f32,
}

impl AutomaticRowExtents {
  fn include(&mut self, other: Self) {
    self.ascent_px = self.ascent_px.max(other.ascent_px);
    self.descent_px = self.descent_px.max(other.descent_px);
    self.minimum_height_px = self.minimum_height_px.max(other.minimum_height_px);
  }

  fn from_device_metrics(em_px: f32, descent_px: f32, leading_px: f32) -> Self {
    // Excel's xlScreen EMF verifies the separate extents: the baseline sits
    // one pixel below the em box, with half of the excess external leading
    // on each side. The upper extent uses em, not the Windows ascent. This
    // explains both the 11-size SimSun/Calibri/Arial grids and their mixed
    // Normal-font controls; max(scalar font height) loses that composition.
    let side_leading = ((leading_px - 1.0) / 2.0).floor().max(0.0);
    // Small fonts with a zero- or one-pixel GDI descent reserve a row
    // box with at least four em pixels and four pixels of clearance.
    // Mixed Arial/Calibri rows retain the full small-font minimum
    // independently of their combined baseline.
    let minimum_height_px = if descent_px <= 1.0 {
      em_px.max(4.0) + 4.0 + 2.0 * side_leading
    } else {
      0.0
    };
    Self {
      ascent_px: em_px + 1.0 + side_leading,
      descent_px: descent_px + side_leading,
      minimum_height_px,
    }
  }

  fn height_px(self) -> f32 {
    (self.ascent_px + self.descent_px).max(self.minimum_height_px)
  }

  fn height_pt(self) -> f32 {
    self.height_px() * units::POINTS_PER_INCH / OFFICE_WORKSHEET_FONT_DPI
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct AutomaticRowGrid {
  normal_extents: AutomaticRowExtents,
  normal_print_height_px: f32,
  normal_print_lower_px: Option<f32>,
  normal_screen_lower_px: Option<f32>,
  column_baseline_descent_px: Option<f32>,
  column_extents: AutomaticRowFonts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct AutomaticRowFonts {
  baseline_extents: Option<AutomaticRowExtents>,
  independent_height_px: f32,
}

impl AutomaticRowFonts {
  fn include(
    &mut self,
    font: AutomaticRowExtents,
    alignment: Option<super::styles::AlignmentRecord>,
  ) {
    if alignment
      .and_then(|alignment| alignment.vertical)
      .is_none_or(|alignment| alignment == x::VerticalAlignmentValues::Bottom)
    {
      self.baseline_extents.get_or_insert(font).include(font);
    } else {
      // Only bottom-aligned cells share a row baseline. Office's centered
      // and top-aligned TNR 10 / SimSun 10 controls keep the taller scalar
      // font box; combining their separate ascent/descent grows a false row.
      self.independent_height_px = self.independent_height_px.max(font.height_px());
    }
  }

  fn height_px(self) -> f32 {
    self.independent_height_px.max(
      self
        .baseline_extents
        .map_or(0.0, AutomaticRowExtents::height_px),
    )
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct RowFontColumn {
  first: u32,
  last: u32,
  style: Option<u32>,
}

impl RowFontColumn {
  fn from_worksheet(worksheet: &x::Worksheet) -> Vec<Self> {
    Self::from_ranges(
      worksheet
        .columns
        .iter()
        .flat_map(|columns| &columns.column)
        .map(|column| (column.min, column.max, column.style)),
    )
  }

  fn from_ranges(ranges: impl Iterator<Item = (u32, u32, Option<u32>)>) -> Vec<Self> {
    let mut styled = ranges
      .filter_map(|(first, last, style)| {
        let first = first.max(1);
        let last = last.min(XLSX_MAX_COLUMN);
        (style.is_some() && first <= last).then_some(Self { first, last, style })
      })
      .collect::<Vec<_>>();
    styled.sort_by_key(|column| column.first);
    let mut spans = Vec::new();
    let mut next = 1;
    for mut span in styled {
      if next < span.first {
        spans.push(Self {
          first: next,
          last: span.first - 1,
          style: None,
        });
      }
      span.first = span.first.max(next);
      if span.first <= span.last {
        next = span.last + 1;
        spans.push(span);
      }
    }
    if next <= XLSX_MAX_COLUMN {
      spans.push(Self {
        first: next,
        last: XLSX_MAX_COLUMN,
        style: None,
      });
    }
    spans
  }

  fn column_count(self) -> usize {
    (self.last - self.first + 1) as usize
  }

  fn occupied_columns(cells: &[CalcCell], columns: &[Self]) -> Vec<u32> {
    if columns
      .iter()
      .all(|column| column.column_count() > cells.len())
    {
      return Vec::new();
    }
    // Every explicit cell record has an XF, with omitted s resolving to
    // cell XF 0. A column's default font participates at the addresses
    // left unoccupied, even outside the print area.
    let mut occupied = cells
      .iter()
      .filter_map(|cell| cell.address().map(|address| address.col))
      .collect::<Vec<_>>();
    if !occupied.is_sorted() {
      occupied.sort_unstable();
    }
    occupied.dedup();
    occupied
  }

  fn is_covered_by(self, occupied: &[u32]) -> bool {
    occupied.partition_point(|&column| column <= self.last)
      - occupied.partition_point(|&column| column < self.first)
      == self.column_count()
  }
}

impl AutomaticRowGrid {
  fn new(
    columns: &[RowFontColumn],
    styles: &StylesCatalog,
    normal_print_height_pt: f32,
  ) -> Option<Self> {
    Self::for_source(
      columns,
      styles,
      normal_print_height_pt,
      SheetSource::SpreadsheetMl,
    )
  }

  fn for_source(
    columns: &[RowFontColumn],
    styles: &StylesCatalog,
    normal_print_height_pt: f32,
    source: SheetSource,
  ) -> Option<Self> {
    let cell_extents = automatic_font_row_extents(styles, None)?;
    let normal_style = styles.default_font_text_style();
    let char_set = if normal_style.font_charset == Some(ooxmlsdk_fonts::FontCharset::Symbol) {
      2
    } else {
      0
    };
    let normal_metrics =
      printer_font_vertical_metrics(&normal_style, char_set, &mut TextMetrics::new());
    let normal_print_height_px =
      (normal_print_height_pt * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round();
    let normal_screen = automatic_text_font_row_extents(&normal_style, char_set);
    // In BIFF, XF 0 is a style XF. Excel varies both devices with FONT 0
    // even when XF 0 points at another face. Arial 12 over Helv 10 thus
    // maps 40 screen pixels to 123 printer dots. Keep the column font separate.
    let normal_extents = match source {
      SheetSource::Biff => normal_screen.unwrap_or(cell_extents),
      SheetSource::SpreadsheetMl => cell_extents,
    };
    let normal_screen_lower_px = normal_screen.map(|font| font.descent_px + 1.0);
    let mut extents = AutomaticRowFonts::default();
    let mut column_baseline_descent_px = Some(0.0_f32);
    let mut include = |font: AutomaticRowExtents, style_index| {
      let alignment = styles.alignment_for_cell(style_index);
      extents.include(font, alignment);
      if font_participates_in_fixed_output_row_baseline(alignment) {
        let style = styles.text_style_for_cell(style_index);
        column_baseline_descent_px = column_baseline_descent_px.and_then(|lower| {
          screen_font_has_row_baseline(&style).then_some(lower.max(font.descent_px))
        });
      }
    };
    let mut fonts = HashMap::from([(None, Some(cell_extents))]);
    for column in columns {
      let font = (*fonts
        .entry(column.style)
        .or_insert_with(|| automatic_font_row_extents(styles, column.style)))?;
      include(font, column.style);
    }
    Some(Self {
      normal_extents,
      normal_print_height_px,
      normal_print_lower_px: normal_metrics
        .map(|metrics| normal_print_height_px - metrics.ascent_px - metrics.external_leading_px),
      normal_screen_lower_px,
      column_baseline_descent_px,
      column_extents: extents,
    })
  }

  fn row_heights(
    self,
    fonts: AutomaticRowFonts,
    thick_top: bool,
    thick_bottom: bool,
  ) -> (f32, f32) {
    let extra_pixels = u8::from(thick_top) + u8::from(thick_bottom);
    let pixels = fonts.height_px() + f32::from(extra_pixels);
    let screen = (pixels * units::POINTS_PER_INCH / OFFICE_WORKSHEET_FONT_DPI)
      .min(OFFICE_AUTOMATIC_ROW_HEIGHT_LIMIT_PT);
    (screen, self.print_height_from_screen_pixels(pixels))
  }

  fn print_height_pt(self, fonts: AutomaticRowFonts) -> f32 {
    // Excel's screen and printer CopyPicture EMFs establish this conversion
    // independently of PDF text baselines: the Normal font defines the ratio
    // between the two row grids. Nine Normal-font controls keep the same
    // 82-pixel Calibri 24 screen row but print different integer device rows.
    // Arial 10 maps 38px to 115 printer dots (13.8pt).
    // Columns participate even outside the print area; Normal contributes
    // to the font box only where row/column/cell styling actually uses it.
    self.print_height_from_screen_pixels(fonts.height_px())
  }

  fn print_height_from_screen_pixels(self, height_px: f32) -> f32 {
    let limit_px =
      OFFICE_AUTOMATIC_ROW_HEIGHT_LIMIT_PT * OFFICE_WORKSHEET_FONT_DPI / units::POINTS_PER_INCH;
    self.print_height_from_screen_quarters(f64::from(height_px.min(limit_px)) * 4.0)
  }

  fn print_manual_height_pt(self, height_pt: f64) -> f32 {
    // Excel realizes authored heights on quarter-pixel grids at both
    // devices before truncating the printer height to whole pixels. Office
    // controls cover four Normal fonts and a 0.05pt XML height sweep:
    // Arial 10's 36.75pt row becomes 297 dots, while 48pt stays at 387.
    // Rounding the final pixel count instead would incorrectly grow 48pt.
    let screen_quarters = (height_pt * f64::from(OFFICE_WORKSHEET_FONT_DPI) * 4.0
      / f64::from(units::POINTS_PER_INCH))
    .round();
    self.print_height_from_screen_quarters(screen_quarters)
  }

  fn print_height_from_screen_quarters(self, screen_quarters: f64) -> f32 {
    // Automatic rows use the same quarter-dot printer grid as manual rows.
    // With a 113:36 ratio, the 49-pixel and 50-pixel font controls print at
    // 153 and 157 dots respectively after the intermediate quarter rounding.
    let printer_quarters = (screen_quarters * f64::from(self.normal_print_height_px)
      / f64::from(self.normal_extents.height_px()))
    .round();
    ((printer_quarters / 4.0).floor() * f64::from(units::POINTS_PER_INCH)
      / f64::from(units::OFFICE_FIXED_OUTPUT_DPI)) as f32
  }
}

fn automatic_font_row_extents(
  styles: &StylesCatalog,
  style_index: Option<u32>,
) -> Option<AutomaticRowExtents> {
  let style = styles.text_style_for_cell(style_index);
  let char_set = if styles.font_charset_for_cell(style_index) == Some(2) {
    2
  } else {
    0
  };
  automatic_text_font_row_extents(&style, char_set)
}

fn worksheet_font_ppem(style: &crate::model::TextStyle) -> u16 {
  let nominal_size = style
    .automatic_escapement_font_size_pt
    .unwrap_or(style.font_size_pt);
  (nominal_size * OFFICE_WORKSHEET_FONT_DPI / units::POINTS_PER_INCH)
    .round()
    .clamp(1.0, f32::from(u16::MAX)) as u16
}

fn worksheet_font_metrics(
  face: &skrifa::FontRef<'_>,
  style: &crate::model::TextStyle,
  ppem: u16,
  char_set: u8,
) -> Option<(f32, PrinterFontVerticalMetrics)> {
  if let Some(strike) = super::text::bitmap_font_strike_for_ppem(style, ppem) {
    return Some((
      f32::from(strike.em_px),
      PrinterFontVerticalMetrics {
        ascent_px: f32::from(strike.ascent_px),
        descent_px: f32::from(strike.descent_px),
        external_leading_px: 0.0,
      },
    ));
  }
  Some((
    f32::from(ppem),
    device_font_vertical_metrics(face, ppem, char_set)?,
  ))
}

fn automatic_text_font_row_extents(
  style: &crate::model::TextStyle,
  char_set: u8,
) -> Option<AutomaticRowExtents> {
  use skrifa::raw::TableProvider;

  let face_data = crate::fonts::cached_text_face(style)?;
  let face = skrifa::FontRef::from_index(face_data.data.as_slice(), face_data.index).ok()?;
  let ppem = worksheet_font_ppem(style);
  let (em, font) = worksheet_font_metrics(&face, style, ppem, char_set)?;
  let units_per_em = f32::from(face.head().ok()?.units_per_em());
  let ascent = font.ascent_px;
  let descent = font.descent_px;
  let scale = em / units_per_em;
  // Native screen EMFs place Lucida 10's baseline 29px into a 36px row.
  // Its hinted ascent of 28 exceeds the 27px em. Keep that overshoot on
  // both sides of the row baseline, including for selected bitmap strikes.
  let overshoot = (ascent - em).max(0.0);
  let mut extents = AutomaticRowExtents::from_device_metrics(
    em + overshoot,
    descent + overshoot,
    font.external_leading_px,
  );
  // Accounting formats reserve three screen stroke widths below the font.
  // The double band uses the GDI descent before applying font overshoot.
  // Office's size and mixed-font controls measure the complete row cache.
  let accounting_thickness_px = match style.spreadsheet_underline {
    Some(x::UnderlineValues::SingleAccounting) => face.post().ok().map_or(0.0, |post| {
      let thickness = f32::from(post.underline_thickness().to_i16());
      (thickness * scale).round().max(1.0)
    }),
    Some(x::UnderlineValues::DoubleAccounting) => {
      super::text::double_underline_thickness_px(descent)
    }
    _ => 0.0,
  };
  extents.descent_px += 3.0 * accounting_thickness_px;
  if let Some(alignment) = super::text::automatic_vertical_alignment(style) {
    let (size_px, shift_px) =
      super::text::vertical_alignment_device_metrics(f32::from(ppem), alignment);
    let (_, script) = worksheet_font_metrics(&face, style, size_px as u16, char_set)?;
    // Screen AutoFit retains the nominal font box and uses the part of a
    // script that projects past its GDI ascent or descent. Superscript adds
    // the upper excess. Subscript adds its lower excess on both sides.
    let excess = font.script_overflow_px(script, shift_px);
    extents.ascent_px += excess;
    if alignment == x::VerticalAlignmentRunValues::Subscript {
      extents.descent_px += excess;
    }
  }
  Some(extents)
}

pub(super) fn screen_text_font_lower_extent_px(style: &crate::model::TextStyle) -> Option<f32> {
  if !screen_font_has_row_baseline(style) {
    return None;
  }
  let char_set = if style.font_charset == Some(ooxmlsdk_fonts::FontCharset::Symbol) {
    2
  } else {
    0
  };
  automatic_text_font_row_extents(style, char_set).map(|font| font.descent_px)
}

fn screen_font_has_row_baseline(style: &crate::model::TextStyle) -> bool {
  style.baseline_shift_pt.abs() <= f32::EPSILON
    || super::text::automatic_vertical_alignment(style).is_some()
}

pub(super) fn font_participates_in_fixed_output_row_baseline(
  alignment: Option<super::styles::AlignmentRecord>,
) -> bool {
  // Shrink-to-fit affects the painted run. The original bottom-aligned
  // font still contributes its descent to the common row baseline.
  alignment.is_none_or(|alignment| {
    alignment
      .vertical
      .is_none_or(|vertical| vertical == x::VerticalAlignmentValues::Bottom)
      && alignment.text_rotation.unwrap_or(0) == 0
  })
}

fn automatic_explicit_font_row_height_from_natural(
  natural_height_pt: f32,
  dy_descent_pt: Option<f32>,
) -> f32 {
  let height =
    natural_height_pt + screen_pixel_width_pt() + OFFICE_LEGACY_FONT_ROW_PRINTER_LEADING_PT;
  let Some(dy_descent_pt) = dy_descent_pt.filter(|value| value.is_finite() && *value >= 0.0) else {
    return height;
  };
  ((height + dy_descent_pt) * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).floor()
    * units::POINTS_PER_INCH
    / units::OFFICE_FIXED_OUTPUT_DPI
}

fn screen_pixel_width_pt() -> f32 {
  // Unit::ScreenX from GraphicHelper device pixels. The headless Calc export
  // path used by the upstream fixtures has a 96dpi reference device, i.e. one
  // screen pixel is 0.75pt.
  units::POINTS_PER_INCH / units::CSS_PIXELS_PER_INCH
}

impl CalcCell {
  pub(crate) fn address(&self) -> Option<CellAddress> {
    self.address
  }

  pub(super) fn value_text(&self) -> &str {
    // A shared-string cell's raw value is an SST index. Numeric and formula
    // caches hold the scalar itself, independently of its display format.
    match self.data_type {
      Some(x::CellValues::SharedString | x::CellValues::InlineString) => &self.display_text,
      _ => self.cached_value.as_deref().unwrap_or(&self.display_text),
    }
  }

  pub(super) fn raw_print_text(&self) -> &str {
    // Formula display strings can already be rounded. Number formats and
    // width fitting use the full evaluated number stored in the cache.
    let display = self.display_text.as_str();
    if self.formula.is_some()
      && self.data_type == Some(x::CellValues::Number)
      && !display.starts_with('#')
    {
      self.cached_value.as_deref().unwrap_or(display)
    } else {
      display
    }
  }

  pub(super) fn number_formatted_text(&self, styles: &StylesCatalog) -> Cow<'_, str> {
    // AutoFit and linked chart labels use the displayed number. A raw
    // numeric cache can contain a date serial or additional decimal places.
    if !matches!(self.data_type, None | Some(x::CellValues::Number)) || self.display_text.is_empty()
    {
      return Cow::Borrowed(&self.display_text);
    }
    let (text, _) = super::print::rendered_number_text_for_locale(
      &self.display_text,
      styles.number_format_code_for_cell(self.style_index),
      self.data_type,
      styles.date_system,
      styles.output_format_locale(),
    );
    Cow::Owned(text)
  }

  fn from_cell(
    cell: &x::Cell,
    shared_strings: &[SharedStringModel],
    resolved_address: Option<CellAddress>,
    date_system: ooxmlsdk_formula::DateSystem,
  ) -> Self {
    let raw_value = cell
      .cell_value
      .as_ref()
      .and_then(|value| value.xml_content.as_deref());
    let cell_value = raw_value.map(|value| {
      let value = if matches!(cell.data_type, None | Some(x::CellValues::Number)) {
        // Numeric <v> uses the number's lexical value. Office reads padded
        // decimals as numbers, including values from older XLSX generators.
        value.trim_matches(XML_WHITESPACE)
      } else {
        value
      };
      decode_excel_escaped_text(value)
    });
    let date_serial = cell_value
      .as_deref()
      .filter(|_| cell.data_type == Some(x::CellValues::Date))
      .and_then(|value| {
        ooxmlsdk_formula::calc::datetime::spreadsheetml_date_serial(value, date_system)
      });
    let shared = (cell.data_type == Some(x::CellValues::SharedString))
      .then(|| {
        let index = raw_value?
          .trim_matches(XML_WHITESPACE)
          .parse::<usize>()
          .ok()?;
        shared_strings.get(index)
      })
      .flatten();
    let data_type = date_serial
      .as_ref()
      .map(|_| x::CellValues::Number)
      .or(cell.data_type);
    let cached_value = date_serial.map(|serial| serial.to_string()).or(cell_value);
    let display_text = cell_text(cell, shared, cached_value.as_deref());
    let phonetics = (cell.show_phonetic.is_some_and(|value| value.as_bool())
      && !display_text.is_empty()
      && matches!(
        cell.data_type,
        Some(x::CellValues::SharedString | x::CellValues::InlineString | x::CellValues::String)
      ))
    .then(|| {
      if let Some(phonetics) = shared.and_then(|shared| shared.phonetics.as_ref()) {
        return Rc::clone(phonetics);
      }
      Rc::new(
        cell
          .inline_string
          .as_ref()
          .and_then(|inline| {
            PhoneticText::from_string(
              &display_text,
              &inline.phonetic_run,
              inline.phonetic_properties.as_ref(),
            )
          })
          .unwrap_or_default(),
      )
    });
    Self {
      address: resolved_address.or_else(|| {
        cell
          .cell_reference
          .as_deref()
          .and_then(CellAddress::parse_a1)
      }),
      style_index: cell.style_index,
      cell_metadata_index: cell.cell_meta_index,
      value_metadata_index: cell.value_meta_index,
      data_type,
      has_inline_value: cell.data_type == Some(x::CellValues::InlineString)
        && cell.inline_string.is_some(),
      formula: cell
        .cell_formula
        .as_deref()
        .filter(|formula| {
          !formula
            .xml_content
            .as_deref()
            .is_some_and(invalid_unquoted_external_reference)
        })
        .map(FormulaModel::from_formula),
      cached_value,
      display_text,
      rich_text_runs: cell_rich_text_runs(cell, shared),
      phonetics,
    }
  }
}

fn invalid_unquoted_external_reference(formula: &str) -> bool {
  // Office repair removes ['file:///.../book.xlsx']Sheet!A1 and the
  // unquoted [file:///.../book.xlsx]Sheet!A1, retaining the cached cell.
  // Quoting the whole qualifier makes '[file:///.../book.xlsx]Sheet'!A1
  // a real external reference, which must still recalculate to #REF! when
  // unavailable. Do this at cell import so dependents also see the cache.
  let bytes = formula.as_bytes();
  let mut index = 0;
  while index < bytes.len() {
    if matches!(bytes[index], b'\'' | b'"') {
      let quote = bytes[index];
      index += 1;
      while index < bytes.len() {
        if bytes[index] == quote {
          index += 1;
          if bytes.get(index) != Some(&quote) {
            break;
          }
        }
        index += 1;
      }
      continue;
    }
    if bytes[index] == b'['
      && let Some(close) = formula[index + 1..].find(']')
    {
      let close = index + 1 + close;
      let book = &bytes[index + 1..close];
      if book
        .iter()
        .any(|byte| matches!(byte, b'\'' | b'/' | b'\\' | b':'))
        && let Some((sheet, _)) = formula[close + 1..].split_once('!')
        && !sheet.bytes().any(|byte| {
          matches!(
            byte,
            b'['
              | b']'
              | b'('
              | b')'
              | b'+'
              | b'-'
              | b'*'
              | b'/'
              | b'^'
              | b'&'
              | b'='
              | b'<'
              | b'>'
              | b','
              | b';'
              | b'\''
              | b'"'
          )
        })
      {
        return true;
      }
      index = close + 1;
    } else {
      index += 1;
    }
  }
  false
}

impl FormulaModel {
  fn from_formula(formula: &x::CellFormula) -> Self {
    // sheetdatabuffer.cxx. These fields decide whether the cell is imported
    // as a normal formula, shared formula, array formula, or data-table
    // operation. Token conversion is a later FormulaBuffer responsibility.
    Self {
      formula_type: formula.formula_type.unwrap_or_default(),
      reference: formula.reference.clone(),
      shared_index: formula.shared_index,
      text: formula.xml_content.clone().unwrap_or_default(),
      always_calculate_array: formula
        .always_calculate_array
        .is_some_and(|value| value.as_bool()),
      calculate_cell: formula.calculate_cell.is_some_and(|value| value.as_bool()),
      data_table_2d: formula.data_table2_d.is_some_and(|value| value.as_bool()),
      data_table_row: formula.data_table_row.is_some_and(|value| value.as_bool()),
      input1_deleted: formula.input1_deleted.is_some_and(|value| value.as_bool()),
      input2_deleted: formula.input2_deleted.is_some_and(|value| value.as_bool()),
      input1_reference: formula.r1.clone(),
      input2_reference: formula.r2.clone(),
      assigns_value_to_name: formula.bx.is_some_and(|value| value.as_bool()),
    }
  }
}

fn cell_text(cell: &x::Cell, shared: Option<&SharedStringModel>, value: Option<&str>) -> String {
  match cell.data_type {
    Some(x::CellValues::SharedString) => {
      shared.map(|shared| shared.text.clone()).unwrap_or_default()
    }
    Some(x::CellValues::InlineString) => cell
      .inline_string
      .as_deref()
      .map(inline_string_text)
      .unwrap_or_default(),
    Some(x::CellValues::Boolean) => boolean_display_text(
      cell
        .cell_value
        .as_ref()
        .and_then(|value| value.xml_content.as_deref()),
    ),
    _ => value.unwrap_or_default().to_owned(),
  }
}

fn boolean_display_text(value: Option<&str>) -> String {
  match value {
    Some(value) if boolean_cell_value(value) => "TRUE".to_owned(),
    Some(_) => "FALSE".to_owned(),
    None => String::new(),
  }
}

fn cell_rich_text_runs(cell: &x::Cell, shared: Option<&SharedStringModel>) -> Vec<SharedStringRun> {
  match cell.data_type {
    Some(x::CellValues::SharedString) => {
      shared.map(|shared| shared.runs.clone()).unwrap_or_default()
    }
    Some(x::CellValues::InlineString) => cell
      .inline_string
      .as_ref()
      .map(|inline| {
        inline
          .run
          .iter()
          // CT_Rst owns both shared-string and inline-string rich runs. Keep
          // one parser so inline rPr does not silently lose the same font and
          // vertical-alignment properties.
          .map(super::workbook::shared_string_run)
          .collect()
      })
      .unwrap_or_default(),
    _ => Vec::new(),
  }
}

fn boolean_cell_value(value: &str) -> bool {
  match value.trim().to_ascii_lowercase().as_str() {
    "true" => true,
    "false" | "" => false,
    value => value.parse::<f64>().is_ok_and(|number| number != 0.0),
  }
}

#[cfg(test)]
mod tests {
  use std::sync::Arc;

  use super::*;

  #[test]
  fn worksheet_prints_only_its_referenced_drawing() {
    use ooxmlsdk::parts::drawings_part::DrawingsPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let book = package.add_workbook_part().unwrap();
    let sheet = book
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let drawing = sheet
      .add_new_part_auto_id::<_, DrawingsPart>(&mut package)
      .unwrap();
    drawing.set_data(&mut package, br#"<xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing"/>"#.to_vec()).unwrap();
    let drawing_id = sheet.get_id_of_part(&package, &drawing).unwrap();
    for (id, expected) in [(None, 0), (Some("missing"), 0), (Some(drawing_id), 1)] {
      let worksheet = x::Worksheet {
        drawing: id.map(|id| x::Drawing {
          id: id.into(),
          ..Default::default()
        }),
        ..Default::default()
      };
      let resources = SheetResourceCatalog::from_worksheet_part(
        &package,
        &sheet,
        WorksheetResourceImportContext {
          worksheet: &worksheet,
          sheet_name: "Sheet1",
          shared_strings: &[],
          styles: &StylesCatalog::default(),
          date_1904: false,
          repair_pivot_captions: false,
        },
      )
      .unwrap();
      assert_eq!(resources.drawings.len(), expected);
    }
  }

  fn metrics_with_sheet_view() -> SheetMetrics {
    let worksheet = x::Worksheet {
      sheet_views: Some(Box::new(x::SheetViews {
        sheet_view: vec![x::SheetView::default()],
        ..Default::default()
      })),
      ..Default::default()
    };
    SheetMetrics {
      views: SheetViewCatalog::from_worksheet(&worksheet),
      ..Default::default()
    }
  }

  #[test]
  fn drawing_marker_font_mapping_preserves_native_fractional_offsets() {
    // Native PDF/XPS controls vary only one-cell start markers. COM verifies
    // their authored deltas before printing; actual Normal grids are 15/46
    // horizontally and 34/103 vertically. PDF coordinates round to 0.01pt.
    for (delta_pt, native_x, native_y) in [
      (-0.3, 134.83, 322.01298),
      (-0.12, 134.93, 322.11299),
      (-0.06, 134.97, 322.14299),
      (0.0, 135.0, 322.18299),
      (0.03, 135.02, 322.20298),
      (0.06, 135.04, 322.21299),
      (0.09, 135.06, 322.23298),
      (0.12, 135.07, 322.25297),
      (0.18, 135.11, 322.29298),
      (0.24, 135.14, 322.31297),
      (0.3, 135.17, 322.35298),
      (0.375, 135.21, 322.39299),
      (0.45, 135.26, 322.44297),
      (0.6, 135.41, 322.52299),
      (0.75, 135.5, 322.60298),
      (1.0, 135.64, 322.74299),
      (1.5, 135.92, 323.03297),
      (3.0, 136.77, 323.88298),
    ] {
      let delta_emu = (delta_pt * 12_700.0_f64).round() as i64;
      let x = 101.16
        + fixed_output_drawing_marker_font_offset_pt(742_950 + delta_emu, (15, 46), 0.59).unwrap();
      let y = 271.56
        + fixed_output_drawing_marker_font_offset_pt(1_123_950 + delta_emu, (34, 103), 0.59)
          .unwrap();
      assert!((x - native_x).abs() < 0.0055, "x delta={delta_pt}: {x}");
      assert!((y - native_y).abs() < 0.0055, "y delta={delta_pt}: {y}");
    }
    // Independent two-cell controls retain both mapped endpoints, including
    // a nonintegral final screen pixel on the shorter picture.
    for (to_x, from_y, to_y, width, height) in [
      (6_134_100, 876_300, 1_171_575, 264.01, 13.31),
      (6_286_500, 1_343_025, 1_598_502, 270.95, 11.532),
    ] {
      let x = |emu| fixed_output_drawing_marker_font_offset_pt(emu, (15, 46), 0.59).unwrap();
      let y = |emu| fixed_output_drawing_marker_font_offset_pt(emu, (34, 103), 0.59).unwrap();
      assert!((x(to_x) - x(342_900) - width).abs() < 0.0055);
      assert!((y(to_y) - y(from_y) - height).abs() < 0.0055);
    }
  }

  #[test]
  fn nominal_printer_line_extents_preserve_internal_and_external_leading() {
    // Raw GDI metrics and the completed Excel printer cache, observed in the
    // same constructor calls. H/A are cache values, not raw font bounds.
    for (height, ascent, descent, internal, leading, expected) in [
      (122.0, 100.0, 22.0, 22.0, 0.0, (130.0, 100.0)),
      (184.0, 151.0, 33.0, 34.0, 0.0, (193.0, 151.0)),
      (112.0, 90.0, 22.0, 12.0, 3.0, (123.0, 93.0)),
      (114.0, 90.0, 24.0, 14.0, 4.0, (126.0, 94.0)),
      (92.0, 79.0, 13.0, 0.0, 13.0, (113.0, 92.0)),
      (150.0, 129.0, 21.0, 0.0, 21.0, (182.0, 150.0)),
      (10.0, 8.0, 2.0, 2.0, 0.0, (18.0, 8.0)),
    ] {
      let metrics = PrinterFontVerticalMetrics {
        ascent_px: ascent,
        descent_px: descent,
        external_leading_px: leading,
      };
      assert_eq!(metrics.line_extents_px(height - internal), expected);
    }
    for (family, size, expected) in [
      ("Symbol", 12.0, (130.0, 100.0)),
      ("Symbol", 18.0, (193.0, 151.0)),
      ("Arial", 12.0, (123.0, 93.0)),
      ("Times New Roman", 12.0, (126.0, 94.0)),
    ] {
      let style = crate::model::TextStyle {
        font_family: Some(Arc::from(family)),
        font_size_pt: size,
        ..Default::default()
      };
      assert_eq!(
        printer_font_line_extents_px(&style, 0, &mut TextMetrics::new()),
        Some(expected)
      );
    }
  }

  #[test]
  fn printer_row_lower_uses_independent_normal_device_extents() {
    for (family, size, screen_lower, printer_lower) in [
      ("Arial", 10.0, 7.0, 26.0),
      ("Calibri", 11.0, 9.0, 33.0),
      ("Times New Roman", 10.0, 8.0, 28.0),
      ("Lucida Sans Unicode", 10.0, 8.0, 26.0),
      ("SimSun", 11.0, 6.0, 21.0),
    ] {
      let style = crate::model::TextStyle {
        font_family: Some(Arc::from(family)),
        font_size_pt: size,
        ..Default::default()
      };
      let screen = automatic_text_font_row_extents(&style, 0).unwrap();
      let mut text_metrics = TextMetrics::new();
      let printer = printer_font_vertical_metrics(&style, 0, &mut text_metrics).unwrap();
      let height =
        (printer_font_line_height_pt(&style, 0, &mut text_metrics).unwrap() / 0.12).round();
      assert_eq!(screen.descent_px + 1.0, screen_lower, "{family}");
      assert_eq!(
        height - printer.ascent_px - printer.external_leading_px,
        printer_lower,
        "{family}"
      );
    }
    let grid = FixedOutputRowLowerGrid {
      normal_screen_lower_px: 7.0,
      normal_printer_lower_px: 26.0,
      inherited_screen_descent_px: Some(6.0),
    };
    // Actual Arial14 regular/bold row-cache and fixed-output observations.
    for (descent, thick_bottom, scale, expected) in [
      (8.0, false, 0.47, 18.0),
      (9.0, false, 0.47, 19.0),
      (8.0, false, 1.0, 38.0),
      (9.0, false, 1.0, 41.0),
      (8.0, true, 0.47, 22.0),
      (9.0, true, 0.47, 23.0),
      (8.0, true, 1.0, 46.0),
      (9.0, true, 1.0, 49.0),
    ] {
      assert_eq!(
        grid.scaled_printer_lower_px(descent, thick_bottom, scale),
        expected
      );
    }
  }

  #[test]
  fn printer_row_lower_keeps_column_eligibility_separate_from_height() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};
    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="4"><font><sz val="10"/><name val="Arial"/></font><font><sz val="8"/><name val="Arial"/></font><font><sz val="30"/><name val="Arial"/><vertAlign val="superscript"/></font><font><sz val="30"/><name val="Arial"/></font></fonts>
      <cellStyleXfs count="1"><xf fontId="0"/></cellStyleXfs>
      <cellXfs count="5"><xf fontId="0" xfId="0"/><xf fontId="1" xfId="0" applyFont="1"/><xf fontId="1" xfId="0" applyFont="1"><alignment textRotation="45"/></xf><xf fontId="2" xfId="0" applyFont="1"/><xf fontId="3" xfId="0" applyFont="1"/></cellXfs>
      <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#.to_vec()).unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::default(),
    )
    .unwrap();
    // A regular neighbor keeps the same baseline-to-row-bottom distance
    // with a 30pt normal or superscript column. The superscript grows above it.
    for (style, expected_lower) in [(1, 5.0), (2, 0.0), (3, 18.0), (4, 18.0)] {
      let worksheet = x::Worksheet::from_bytes(format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><cols><col min="1" max="16384" style="{style}"/></cols><sheetData/></worksheet>"#).as_bytes()).unwrap();
      let grid =
        AutomaticRowGrid::new(&RowFontColumn::from_worksheet(&worksheet), &styles, 12.36).unwrap();
      assert_eq!(grid.column_baseline_descent_px, Some(expected_lower));
      assert!(grid.column_extents.height_px() > 0.0);
      assert_eq!(grid.normal_screen_lower_px, Some(7.0));
      assert_eq!(grid.normal_print_lower_px, Some(26.0));
    }
  }

  #[test]
  fn printer_checkbox_anchor_keeps_logical_and_device_rectangles_separate() {
    let x = |points: i64| {
      fixed_output_control_axis(points * 12_700, (15, 46), 42.36, (0.36, 19.92), 47).unwrap()
    };
    let y = |points: i64| {
      fixed_output_control_axis(points * 12_700, (34, 103), 25.44, (25.08, 12.0), 47).unwrap()
    };
    let from = [x(7), y(3)];
    let to = [x(26), y(17)];
    // The bitmap canvas translation is irrelevant to its endpoint difference.
    assert_eq!([from[0].device_px, from[1].device_px], [30, 220]);
    assert_eq!([to[0].device_px, to[1].device_px], [103, 273]);
    let geometry = fixed_output_control_geometry_from_axes(from, to, 47).unwrap();
    assert_eq!(
      (geometry.source_width_px, geometry.source_height_px),
      (157, 114)
    );
    assert_eq!(geometry.painter_height_px, 115);
    assert!((geometry.rect.width_pt - 8.742).abs() < 0.0001);
    assert!((geometry.rect.height_pt - 6.3732).abs() < 0.0001);
    assert!((geometry.rect.x_pt - 3.6312).abs() < 0.0001);
    assert!((geometry.rect.y_pt - 26.4336).abs() < 0.0001);

    // This control crosses a row boundary at 95%. The PDF projects both
    // endpoints, while the bitmap uses their rounded printer coordinates.
    let from = [
      from[0],
      ControlAnchorAxis {
        device_px: 4413,
        projected_hundredths_px: 441_335,
      },
    ];
    let to = [
      to[0],
      ControlAnchorAxis {
        device_px: 4523,
        projected_hundredths_px: 452_300,
      },
    ];
    let geometry = fixed_output_control_geometry_from_axes(from, to, 95).unwrap();
    assert_eq!(geometry.source_height_px, 116);
    assert_eq!(geometry.extent_hundredths_px.1, 11_060);
    assert!((geometry.rect.height_pt - 13.272).abs() < 0.0001);
  }

  #[test]
  fn vml_checkbox_client_pixels_use_the_normal_grid_before_clamping() {
    let anchor = super::super::object_resources::VmlClientAnchor {
      from_col: 1,
      from_col_offset_px: 11,
      from_row: 1,
      from_row_offset_px: 904,
      to_col: 3,
      to_col_offset_px: 41,
      to_row: 3,
      to_row_offset_px: 1,
    };
    let [from, to] = anchor.control_markers().unwrap();
    let axis = |offset, grid, height| {
      fixed_output_control_axis(offset, grid, height, (0.0, height), 100)
        .unwrap()
        .device_px
    };
    assert_eq!(axis(from.column_offset_emu, (15, 46), 50.04), 34);
    assert_eq!(axis(to.column_offset_emu, (15, 46), 50.04), 126);
    assert_eq!(axis(from.row_offset_emu, (36, 113), 13.56), 113);
    assert_eq!(axis(to.row_offset_emu, (36, 113), 13.56), 3);
  }

  #[test]
  fn printer_checkbox_offsets_clamp_after_each_device_conversion() {
    let axis = fixed_output_control_axis(100 * 12_700, (15, 46), 42.36, (0.36, 19.92), 47).unwrap();
    assert_eq!(axis.device_px, 169);
    assert_eq!(axis.projected_hundredths_px, 16_891);
  }

  #[test]
  fn shared_string_indexes_preserve_text_and_rich_runs() {
    let shared = SharedStringModel {
      text: " Shared \t".into(),
      runs: vec![SharedStringRun {
        text: " Shared \t".into(),
        has_properties: true,
        bold: Some(true),
        ..Default::default()
      }],
      phonetics: None,
    };
    for (index_text, valid) in [
      ("0", true),
      ("0 ", true),
      (" 0", true),
      ("\t0\r\n", true),
      ("1", false),
      ("-1", false),
      ("0 0", false),
      ("\u{a0}0", false),
    ] {
      let mut cell = x::Cell {
        data_type: Some(x::CellValues::SharedString),
        cell_value: Some(x::CellValue(x::XstringType {
          xml_content: Some(index_text.into()),
          ..Default::default()
        })),
        ..Default::default()
      };
      let imported = CalcCell::from_cell(
        &cell,
        std::slice::from_ref(&shared),
        None,
        ooxmlsdk_formula::DateSystem::Date1900,
      );
      assert_eq!(imported.cached_value.as_deref(), Some(index_text));
      if valid {
        assert_eq!(imported.display_text, shared.text, "{index_text:?}");
        assert_eq!(imported.rich_text_runs, shared.runs, "{index_text:?}");
      } else {
        assert!(imported.display_text.is_empty(), "{index_text:?}");
        assert!(imported.rich_text_runs.is_empty(), "{index_text:?}");
      }
      cell.data_type = Some(x::CellValues::String);
      let literal = CalcCell::from_cell(
        &cell,
        std::slice::from_ref(&shared),
        None,
        ooxmlsdk_formula::DateSystem::Date1900,
      );
      assert_eq!(literal.display_text, index_text);
      assert!(literal.rich_text_runs.is_empty());
    }
  }

  #[test]
  fn invalid_external_qualifiers_import_as_cached_cells() {
    // Office repair controls of POI 52575_main.xlsx: the formulas are
    // removed, number/boolean caches survive, and an inlineStr without an
    // <is> remains blank even when its <v> contains text.
    for formula in [
      "['file:///home/source.xlsx']Sheet1!A1",
      "['missing.xlsx']Sheet1!A1",
      "[file:///home/source.xlsx]Sheet1!A1",
      "SUM(['file:///home/source.xlsx']Sheet1!A1)",
    ] {
      for (data_type, cached, expected) in [
        (x::CellValues::Number, "10", "10"),
        (x::CellValues::Boolean, "1", "TRUE"),
        (x::CellValues::InlineString, "POI rocks!", ""),
      ] {
        let cell = x::Cell {
          data_type: Some(data_type),
          cell_formula: Some(Box::new(x::CellFormula {
            xml_content: Some(formula.into()),
            ..Default::default()
          })),
          cell_value: Some(x::CellValue(x::XstringType {
            xml_content: Some(cached.into()),
            ..Default::default()
          })),
          ..Default::default()
        };
        let imported =
          CalcCell::from_cell(&cell, &[], None, ooxmlsdk_formula::DateSystem::Date1900);
        assert!(imported.formula.is_none(), "{formula}");
        assert_eq!(imported.display_text, expected);
        assert_eq!(imported.cached_value.as_deref(), Some(cached));
        assert!(cell.cell_formula.is_some());
      }
    }
    for formula in [
      "'[missing.xlsx]Sheet1'!A1",
      "'[file:///home/source.xlsx]Sheet1'!A1",
      "'[''missing.xlsx'']Sheet1'!A1",
      "'MissingSheet'!A1",
      "[1]Sheet1!A1",
      "SUM(Table1['Total']) + Sheet1!A1",
      "\"['file:///home/source.xlsx']Sheet1!A1\"",
      "\"a\"\"['file:///home/source.xlsx']Sheet1!A1\"",
    ] {
      assert!(!invalid_unquoted_external_reference(formula), "{formula}");
    }
  }

  fn empty_row(row_index: Option<u32>) -> CalcRow {
    CalcRow {
      row_index,
      ..Default::default()
    }
  }

  #[test]
  fn recalculated_font_grid_ignores_cached_heights_and_only_excludes_vertical_merges() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let styles_part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    styles_part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts count="3">
          <font><sz val="11"/><name val="DengXian"/></font>
          <font><b/><sz val="20"/><name val="DengXian"/></font>
          <font><sz val="11"/><name val="Courier New"/></font>
        </fonts><cellXfs count="3">
          <xf numFmtId="0" fontId="0" applyFont="1"/>
          <xf numFmtId="0" fontId="1" applyFont="1"/>
          <xf numFmtId="0" fontId="2" applyFont="1"/>
        </cellXfs></styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    // Office original/ht40/no-ht controls have the same row grid. Native GDI
    // verifies Normal:37 screen pixels ->104 printer dots; title:66px ->185
    // dots (22.2pt); mixed DengXian/Courier New:38px ->106 dots (12.72pt).
    for height in ["", " ht=\"26.25\"", " ht=\"40\""] {
      for (merge, anchor_style, blank_style, expected_title) in [
        ("", 1, 0, 22.2),
        ("A1:B1", 1, 0, 22.2),
        ("A1:B1", 0, 1, 22.2),
        ("A1:B2", 1, 0, 12.48),
        ("A1:B1", 0, 0, 12.48),
      ] {
        let merge_xml = if merge.is_empty() {
          String::new()
        } else {
          format!("<mergeCells><mergeCell ref=\"{merge}\"/></mergeCells>")
        };
        let xml = format!(
          r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetFormatPr defaultRowHeight="15"/><sheetData>
            <row r="1"{height}><c r="A1" s="{anchor_style}" t="inlineStr"><is><t>Title</t></is></c><c r="B1" s="{blank_style}"/></row>
            <row r="2"><c r="A2" s="0" t="inlineStr"><is><t>Value</t></is></c></row>
            <row r="3"><c r="A3" s="0"><v>1</v></c><c r="B3" s="2" t="inlineStr"><is><t>=A3</t></is></c></row>
          </sheetData>{merge_xml}</worksheet>"#
        );
        let worksheet = x::Worksheet::from_bytes(xml.as_bytes()).unwrap();
        let metrics = SheetMetrics::from_worksheet(
          &worksheet,
          &styles,
          SpreadsheetProducerProfile {
            mso_document: true,
            excel_online: true,
            excel_major_version: Some(16),
            ..Default::default()
          },
        );
        let rows = worksheet_rows(&worksheet, &[], &styles, &metrics);
        let geometry = SheetGeometry::new(&metrics, &rows, None, None);
        for (row, expected) in [(1, expected_title), (2, 12.48), (3, 12.72)] {
          let actual = geometry.row_height_pt(row);
          assert!(
            (actual - expected).abs() < 1.0e-4,
            "{height}, {merge}, styles {anchor_style}/{blank_style}, row{row}: {actual} != {expected}"
          );
        }
      }
    }
  }

  #[test]
  fn automatic_row_caches_and_missing_sheet_format_use_distinct_default_heights() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    for (family, size, expected, implicit) in [
      ("Arial", 8, 10.2, 13.92),
      ("Arial", 10, 12.36, 13.44),
      ("Times New Roman", 10, 12.72, 13.44),
      ("Arial", 11, 13.68, 14.04),
      ("Arial", 20, 24.0, 13.44),
    ] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let styles_part = workbook
        .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
        .unwrap();
      styles_part.set_data(&mut package, format!(r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts count="1"><font><sz val="{size}"/><name val="{family}"/><charset val="238"/></font></fonts>
        <cellXfs count="1"><xf numFmtId="0" fontId="0" applyFont="1"/></cellXfs></styleSheet>"#).into_bytes()).unwrap();
      let styles = StylesCatalog::from_workbook_part(
        &package,
        &workbook,
        &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
      )
      .unwrap();
      for cache in [12.8, 30.0] {
        for (missing_format, mso) in [(false, false), (true, false), (true, true)] {
          let format = if missing_format {
            String::new()
          } else {
            format!(r#"<sheetFormatPr defaultRowHeight="{cache}"/>"#)
          };
          let worksheet = x::Worksheet::from_bytes(
            format!(
              r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          {format}<sheetData>
          <row r="1" ht="{cache}" customHeight="false"><c r="A1" s="0"><v>1</v></c></row>
          <row r="2" ht="{cache}" customHeight="false"><c r="A2" s="0"><v>2</v></c></row>
          <row r="4"/></sheetData></worksheet>"#
            )
            .as_bytes(),
          )
          .unwrap();
          let metrics = SheetMetrics::from_worksheet(
            &worksheet,
            &styles,
            SpreadsheetProducerProfile {
              libreoffice_document: !mso,
              mso_document: mso,
              ..Default::default()
            },
          );
          let rows = worksheet_rows(&worksheet, &[], &styles, &metrics);
          let geometry = SheetGeometry::new(&metrics, &rows, None, None);
          for row in [1, 2, 3, 4, 10] {
            let expected = if missing_format && matches!(row, 3 | 10) {
              implicit
            } else {
              expected
            };
            let actual = geometry.row_height_pt(row);
            assert!(
              (actual - expected).abs() < 1.0e-4,
              "{family} {size}, cache={cache}, missing_format={missing_format}, mso={mso}, row={row}: {actual} != {expected}"
            );
          }
        }
      }
    }
  }

  #[test]
  fn print_row_index_is_sorted_once_with_implicit_row_fallback() {
    let rows = vec![empty_row(Some(9)), empty_row(None), empty_row(Some(3))];

    assert_eq!(row_positions(&rows).as_ref(), &[(2, 1), (3, 2), (9, 0)]);
  }

  #[test]
  fn explicit_font_grids_match_native_lucida_and_times_device_metrics() {
    // Actual GDI controls at worksheet 192 DPI and output 600 DPI. Natural
    // advances and a doubled 96-DPI MDW fail these independent font/size cases.
    for (family, size, screen, printer) in [
      ("Lucida Sans Unicode", 8.0, 13, 42.0),
      ("Lucida Sans Unicode", 10.0, 17, 52.0),
      ("Lucida Sans Unicode", 11.0, 18, 58.0),
      ("Lucida Sans Unicode", 12.0, 20, 63.0),
      ("Times New Roman", 8.0, 11, 34.0),
      ("Times New Roman", 10.0, 14, 42.0),
      ("Times New Roman", 11.0, 14, 46.0),
      ("Times New Roman", 12.0, 16, 50.0),
    ] {
      let grid = PrinterColumnGrid::from_style(&crate::model::TextStyle {
        font_family: Some(family.into()),
        font_size_pt: size,
        ..Default::default()
      })
      .unwrap();
      assert_eq!(grid.screen_digit_width_px, screen, "{family} {size}");
      assert!(
        (grid.printer_digit_width_pt - printer * 0.12).abs() < 0.0001,
        "{family} {size}: {grid:?}"
      );
    }
    let grid = PrinterColumnGrid::from_style(&crate::model::TextStyle {
      font_family: Some("Lucida Sans Unicode".into()),
      font_size_pt: 10.0,
      ..Default::default()
    })
    .unwrap();
    // Native authored-width controls; cumulative first-seven width is468.72pt.
    for (stored, expected) in [
      (10.6216216216216, 66.48),
      (11.2522522522523, 70.08),
      (11.1216216216216, 69.36),
      (9.0, 56.16),
      (10.9954954954955, 68.64),
    ] {
      assert!((grid.stored_width_pt(stored) - expected).abs() < 0.0001);
    }
  }

  #[test]
  fn automatic_font_boxes_include_native_hinted_ascent_overshoot() {
    // Independent xlScreen EMFs and Excel row heights cover both outline
    // overshoot and bitmap strikes shared across nominal sizes.
    for (family, size, pixels) in [
      ("Lucida Sans Unicode", 8.0, 26.0),
      ("Lucida Sans Unicode", 9.0, 30.0),
      ("Lucida Sans Unicode", 9.5, 33.0),
      ("Lucida Sans Unicode", 10.0, 36.0),
      ("Lucida Sans Unicode", 10.5, 35.0),
      ("Lucida Sans Unicode", 11.0, 36.0),
      ("Lucida Sans Unicode", 12.0, 40.0),
      ("Lucida Sans Unicode", 14.0, 46.0),
      ("MS Sans Serif", 8.0, 26.0),
      ("MS Sans Serif", 9.0, 31.0),
      ("MS Sans Serif", 10.0, 33.0),
      ("MS Sans Serif", 11.0, 33.0),
      ("MS Sans Serif", 12.0, 41.0),
      ("MS Sans Serif", 14.0, 51.0),
      ("Courier", 9.0, 25.0),
      ("Courier", 9.5, 31.0),
      ("Courier", 10.0, 31.0),
      ("Courier New", 9.5, 33.0),
      ("Times New Roman", 10.0, 35.0),
      ("Arial", 10.0, 34.0),
      ("Calibri", 11.0, 38.0),
    ] {
      let font = automatic_text_font_row_extents(
        &crate::model::TextStyle {
          font_family: Some(family.into()),
          font_size_pt: size,
          ..Default::default()
        },
        0,
      )
      .unwrap();
      assert_eq!(
        font.ascent_px + font.descent_px,
        pixels,
        "{family} {size}: {font:?}"
      );
    }
  }

  #[test]
  fn uncalibrated_a4_explicit_fonts_ignore_automatic_caches_across_producers() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts><font><sz val="11"/><name val="SimSun"/><charset val="134"/></font>
      <font><sz val="12"/><name val="SimSun"/><charset val="134"/></font></fonts>
      <cellXfs><xf fontId="0"><alignment vertical="center"/></xf>
      <xf fontId="1"><alignment vertical="center"/></xf></cellXfs></styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    // Native WPS/Excel/LO metadata controls retain 36/113 Normal grids,
    // a 42px automatic font row (131 printer dots), and a manual 40pt row
    // (335 dots). The cached automatic height is not a manual measurement.
    for producer in [
      SpreadsheetProducerProfile::default(),
      SpreadsheetProducerProfile {
        mso_document: true,
        excel_major_version: Some(16),
        ..Default::default()
      },
      SpreadsheetProducerProfile {
        libreoffice_document: true,
        ..Default::default()
      },
    ] {
      for cache in ["", " ht=\"14.25\"", " ht=\"40\""] {
        let worksheet = x::Worksheet::from_bytes(
          format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetViews><sheetView workbookViewId="0"/></sheetViews>
          <sheetFormatPr defaultColWidth="9" defaultRowHeight="13.5"/>
          <sheetData><row r="1"{cache}><c r="A1" s="1"/></row>
          <row r="2" ht="40" customHeight="1"><c r="A2" s="1"/></row></sheetData>
          <pageSetup paperSize="9"/></worksheet>"#
          )
          .as_bytes(),
        )
        .unwrap();
        let sheet = CalcSheet::from_worksheet(
          SheetIdentity {
            workbook_index: 0,
            name: "Font rows".into(),
            state: None,
            active: true,
          },
          worksheet,
          SheetResourceCatalog::default(),
          &[],
          &styles,
          producer,
        );
        assert!(sheet.uses_unprofiled_excel_font_grid());
        for (row, expected) in [(1, 15.72), (2, 40.2), (3, 13.56)] {
          assert!(
            (sheet.row_height_pt(row) - expected).abs() < 0.0001,
            "producer={producer:?}, cache={cache:?}, row={row}"
          );
        }
        assert!((sheet.column_width_pt(1) - 49.68).abs() < 0.0001);
        assert!((sheet.fixed_output_row_height_pt(1, 0.73) - 11.52).abs() < 0.0001);
        assert!((sheet.fixed_output_row_height_pt(3, 0.73) - 9.84).abs() < 0.0001);
        let vector = super::super::object_resources::VmlShapeModel {
          object_type: Some("Shape".into()),
          ..Default::default()
        };
        // Native 100/73/125% controls establish these nominal offsets;
        // print scaling follows this conversion without a second rounding.
        for (value, horizontal, expected) in [
          (3, true, 1.08),
          (9, true, 3.36),
          (251, true, 92.4),
          (1, false, 0.36),
          (4, false, 1.56),
          (18, false, 6.84),
        ] {
          assert!(
            (sheet.vml_anchor_offset_pt(&vector, value, horizontal) - expected).abs() < 0.0001
          );
        }
        let control = super::super::object_resources::VmlShapeModel {
          object_type: Some("Checkbox".into()),
          ..Default::default()
        };
        assert_eq!(sheet.vml_anchor_offset_pt(&control, 9, true), 6.75);
      }
    }
  }

  #[test]
  fn automatic_text_margins_expand_across_worksheet_cells_on_whole_pixels() {
    let mut axis = DrawingScreenAxis::default();
    axis.push(1, 30, 13.5);
    let top = drawing_screen_emu(16.);
    let margins = 3_600_000 + 45_720;
    for (span, row, offset) in [
      (726., 3, 32.),
      (727., 3, 32.),
      (728., 3, 33.),
      (766., 4, 16.),
    ] {
      assert_eq!(
        axis.fit_insets(4, top, span, margins),
        Some((row, drawing_screen_emu(offset)))
      );
    }
    assert_eq!(axis.fit_insets(0, top, 1., margins), Some((0, 0)));
  }

  #[test]
  fn unprofiled_drawingml_markers_follow_the_normal_font_device_grid() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts><font><sz val="10"/><name val="Arial"/></font></fonts>
      <cellXfs><xf fontId="0"/></cellXfs></styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    let worksheet = x::Worksheet::from_bytes(
      br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <sheetFormatPr defaultRowHeight="12.8"/>
      <cols><col min="1" max="20" width="11.5204081632653"/></cols>
      <sheetData/><pageSetup paperSize="9"/></worksheet>"#,
    )
    .unwrap();
    let sheet = CalcSheet::from_worksheet(
      SheetIdentity {
        workbook_index: 0,
        name: "Anchors".into(),
        state: None,
        active: true,
      },
      worksheet,
      SheetResourceCatalog::default(),
      &[],
      &styles,
      SpreadsheetProducerProfile {
        libreoffice_document: true,
        ..Default::default()
      },
    );
    assert!(sheet.uses_unprofiled_excel_font_grid());
    // Native PDF frame endpoints after removing the worksheet origin.
    // Six printer/cache/editAs/xfrm controls retain these same endpoints.
    for (column, row, column_offset_emu, row_offset_emu, expected_x, expected_y) in [
      (3, 0, 36_360, 36_000, 194.023, 2.714_645_6),
      (10, 20, 106_560, 60_120, 645.380_55, 251.738_86),
    ] {
      let marker = super::super::drawing::DrawingMarkerModel {
        column,
        row,
        column_offset_emu,
        row_offset_emu,
      };
      let (x, y) = sheet.fixed_output_drawing_marker_position_pt(&marker, 1.0);
      assert!((x - expected_x).abs() < 0.0001, "{x} != {expected_x}");
      assert!((y - expected_y).abs() < 0.0001, "{y} != {expected_y}");
    }
  }

  #[test]
  fn explicit_excel_fonts_ignore_automatic_caches_and_preserve_manual_heights() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    for (size, native_height) in [(8, 10.68), (10, 13.08), (12, 15.48)] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let part = workbook
        .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
        .unwrap();
      part.set_data(&mut package, format!(r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts><font><sz val="{size}"/><name val="Lucida Sans Unicode"/><charset val="177"/></font></fonts>
        <cellXfs><xf fontId="0"/></cellXfs></styleSheet>"#).into_bytes()).unwrap();
      let styles = StylesCatalog::from_workbook_part(
        &package,
        &workbook,
        &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
      )
      .unwrap();
      for version in [None, Some(12), Some(16)] {
        for cache in ["", " ht=\"30\""] {
          let worksheet = x::Worksheet::from_bytes(format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
            <sheetViews><sheetView workbookViewId="0"/></sheetViews>
            <sheetFormatPr defaultRowHeight="30"/>
            <sheetData>
              <row r="1"{cache}><c r="A1" t="inlineStr"><is><t>value</t></is></c></row>
              <row r="2" ht="30" customHeight="true"><c r="A2"><v>2</v></c></row>
              <row r="4"{cache}><c r="A4" t="inlineStr"><is><r><rPr><rFont val="Arial"/><sz val="10"/></rPr><t>rich</t></r></is></c></row>
            </sheetData></worksheet>"#).as_bytes()).unwrap();
          let metrics = SheetMetrics::from_worksheet(
            &worksheet,
            &styles,
            SpreadsheetProducerProfile {
              mso_document: true,
              excel_major_version: version,
              ..Default::default()
            },
          );
          assert!(metrics.unprofiled_excel_font_grid);
          let rows = worksheet_rows(&worksheet, &[], &styles, &metrics);
          let geometry = SheetGeometry::new(&metrics, &rows, None, None);
          for row in [1, 3] {
            assert!(
              (geometry.row_height_pt(row) - native_height).abs() < 0.0001,
              "size {size}, version {version:?}, cache {cache}, row {row}: {}",
              geometry.row_height_pt(row)
            );
          }
          assert_eq!(rows[1].height, Some(30.0));
          assert!(geometry.row_height_pt(2) > native_height);
          if size == 10 {
            // Native manual-height control:242 printer dots between rows.
            assert!((geometry.row_height_pt(2) - 29.04).abs() < 0.0001);
          }
          // The native Lucida8/Arial10 control grows only rich rows. At10/12
          // the Normal font already contains the Arial font's screen box.
          if size == 8 {
            assert!(geometry.row_height_pt(4) > native_height);
          } else {
            assert!((geometry.row_height_pt(4) - native_height).abs() < 0.0001);
          }
        }
      }
    }
  }

  #[test]
  fn application_default_maximum_digit_width_is_quantized_to_a_96_dpi_pixel() {
    assert_eq!(quantize_digit_width_to_screen_pixel(5.79), 6.0);
    assert_eq!(
      SheetFormatModel::default().default_column_width_points(6.0),
      51.75
    );
  }

  #[test]
  fn biff_default_width_recognition_uses_the_ui_grid_before_sheet_defaults() {
    let columns = |language| {
      let mut columns = [2722., 2723., 2739., 2740., 2738.].map(|w| ColumnModel {
        width: Some(w / 256.),
        ..Default::default()
      });
      columns[4].custom_width = true;
      PrinterColumnGrid::ARIAL_10.resolve_binary_columns(&mut columns, language);
      columns.map(|c| c.width.is_none())
    };
    assert_eq!(columns("es-MX"), [false, true, true, false, false]);
    assert_eq!(columns("en-US"), [false; 5]);
  }

  #[test]
  fn excel_stored_column_width_restores_integer_screen_pixels() {
    assert_eq!(stored_column_width_to_screen_pixels(5.0, 15), 75.0);
    assert_eq!(stored_column_width_to_screen_pixels(4.570_312_5, 15), 69.0);
    assert_eq!(stored_column_width_to_screen_pixels(12.37, 15), 185.0);
    assert_eq!(
      stored_column_width_to_screen_pixels(12.371_093_75, 15),
      186.0
    );
    assert_eq!(
      stored_column_width_to_screen_pixels(33.570_312_5, 15),
      504.0
    );
  }

  #[test]
  fn modern_arial_columns_match_office_width_and_zoom_controls() {
    // Native PDF fill widths, excluding the one-dot overlap, for the same
    // XML column-width matrix at 100%, 90% and 71%. Office's serialized PDF
    // coordinates have up to .024pt extra precision; these are device dots.
    for (width, expected) in [
      (0.5, [2.52, 2.28, 1.80]),
      (1.0, [5.52, 4.92, 3.96]),
      (2.285_156_25, [12.48, 11.28, 8.88]),
      (3.0, [16.56, 14.88, 11.76]),
      (4.0, [22.08, 19.92, 15.72]),
      (5.570_312_5, [30.96, 27.84, 21.96]),
      (5.855_468_75, [32.40, 29.16, 23.04]),
      (6.425_781_25, [35.28, 31.80, 25.08]),
      (8.0, [44.16, 39.72, 31.32]),
      (9.710_937_5, [53.76, 48.36, 38.16]),
      (10.425_781_25, [57.36, 51.60, 40.68]),
      (11.425_781_25, [62.88, 56.64, 44.64]),
      (15.570_312_5, [86.16, 77.52, 61.20]),
    ] {
      let actual =
        stored_column_width_to_printer_points(width, 15, OFFICE_ARIAL_10_EXPLICIT_DIGIT_WIDTH_PT);
      for (scale, expected) in [1.0, 0.9, 0.71].into_iter().zip(expected) {
        let actual = units::quantize_points_to_office_print_grid(actual * scale);
        assert!(
          (actual - expected).abs() < 1.0e-4,
          "{width} at {scale}: {actual}"
        );
      }
    }

    let mut metrics = SheetMetrics {
      modern_excel_arial_column_grid: true,
      columns: vec![ColumnModel {
        first: 1,
        last: 15,
        width: Some(5.570_312_5),
        style_index: None,
        hidden: false,
        best_fit: false,
        custom_width: true,
        phonetic: false,
        outline_level: 0,
        collapsed: false,
      }],
      ..Default::default()
    };
    let geometry = SheetGeometry::new(&metrics, &[], None, None);
    assert!((geometry.column_offset_pt(16) - 464.4).abs() < 1.0e-3);
    assert!(geometry.column_offset_pt(16) + 32.4 > 595.32 - 2.0 * 50.4);
    metrics.columns[0].hidden = true;
    assert_eq!(
      column_width_from_metrics(&metrics, 1, 50.0, metrics.theme_column_grid),
      0.0
    );
  }

  #[test]
  fn cached_printer_columns_preserve_device_grid_accumulation() {
    let metrics = SheetMetrics {
      default_digit_width_pt: 5.52,
      ..Default::default()
    };
    let geometry = SheetGeometry::new(&metrics, &[], None, None);
    for scale in [1.0, 0.95, 0.37, 1.43] {
      let nominal_dots = (f64::from(geometry.column_width_pt(1)) / 0.12).round();
      let scaled_dots = (nominal_dots * (f64::from(scale) * 100.0).round() / 100.0).round();
      for column in [0_u32, 1, 2, 17, 200, 10_001, 16_385, 16_400] {
        let count = column.saturating_sub(1).min(XLSX_MAX_COLUMN);
        let expected = f64::from(count) * scaled_dots * 0.12;
        let actual = geometry.fixed_output_column_offset_pt(column, scale, true);
        assert!(
          (actual - expected).abs() < 1.0e-6,
          "column {column}, scale {scale}: {actual}"
        );
      }
      assert_eq!(
        geometry.fixed_output_column_range_width_pt(XLSX_MAX_COLUMN, XLSX_MAX_COLUMN, scale, true),
        (scaled_dots * 0.12) as f32
      );
    }
    assert_eq!(geometry.fixed_output_column_offsets.borrow().len(), 4);
    let cloned = geometry.clone();
    assert!(Rc::ptr_eq(
      &geometry.fixed_output_column_offsets,
      &cloned.fixed_output_column_offsets
    ));
    assert_eq!(
      cloned.fixed_output_column_offset_pt(16_385, 0.95, true),
      geometry.fixed_output_column_offset_pt(16_385, 0.95, true)
    );
  }

  #[test]
  fn printer_columns_round_native_half_dots_at_integral_percentages() {
    let metrics = SheetMetrics {
      modern_excel_arial_column_grid: true,
      default_digit_width_pt: 5.52,
      columns: vec![ColumnModel {
        first: 4,
        last: 4,
        width: Some(125.019_531_25),
        style_index: None,
        hidden: false,
        best_fit: false,
        custom_width: true,
        phonetic: false,
        outline_level: 0,
        collapsed: false,
      }],
      ..Default::default()
    };
    let geometry = SheetGeometry::new(&metrics, &[], None, None);
    assert_eq!(geometry.column_width_pt(4), 690.0);
    // Native left/right witnesses establish this 5750-dot column's widths;
    // 29% and 59% end at half dots, independently of cell-font measurement.
    for (percentage, expected_dots) in [(29, 1668), (44, 2530), (56, 3220), (59, 3393)] {
      let width =
        geometry.fixed_output_column_range_width_pt(4, 4, percentage as f32 / 100.0, true);
      let dots = (width * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round();
      assert_eq!(dots as u32, expected_dots, "percentage {percentage}");
    }
  }

  #[test]
  fn bitmap_normal_font_uses_screen_digits_and_printer_outlines() {
    let grid = PrinterColumnGrid::from_style(&crate::model::TextStyle {
      font_family: Some("MS Sans Serif".into()),
      fallback_font_family: Some("Arial".into()),
      font_size_pt: 10.0,
      ..Default::default()
    })
    .unwrap();
    assert_eq!(grid.screen_digit_width_px, 14);
    assert!((grid.printer_digit_width_pt - 5.52).abs() < 0.001);
    assert!((grid.default_width_pt(&SheetFormatModel::default()) - 50.52).abs() < 0.001);
  }

  #[test]
  fn printer_column_font_metrics_match_native_gdi_devices() {
    for (family, size, screen, printer) in [
      ("DengXian", 8.0, 11, 35.0),
      ("DengXian", 10.0, 14, 44.0),
      ("DengXian", 11.0, 15, 48.0),
      ("DengXian", 12.0, 17, 53.0),
      ("DengXian", 20.0, 28, 88.0),
      ("Calibri", 8.0, 11, 34.0),
      ("Calibri", 10.0, 14, 42.0),
      ("Calibri", 11.0, 15, 47.0),
      ("Calibri", 12.0, 16, 51.0),
      ("Calibri", 20.0, 27, 85.0),
      ("Arial", 8.0, 12, 37.0),
      ("Arial", 10.0, 15, 46.0),
      ("Arial", 11.0, 16, 51.0),
      ("Arial", 12.0, 18, 56.0),
      ("Arial", 20.0, 29, 93.0),
      ("Courier", 9.5, 15, 47.0),
      ("Courier", 11.0, 16, 55.0),
      ("SimSun", 8.0, 11, 34.0),
      ("SimSun", 10.0, 14, 42.0),
      ("SimSun", 11.0, 15, 46.0),
      ("SimSun", 12.0, 16, 50.0),
      ("SimSun", 20.0, 27, 84.0),
    ] {
      let grid = PrinterColumnGrid::from_style(&crate::model::TextStyle {
        font_family: Some(family.into()),
        font_size_pt: size,
        ..Default::default()
      })
      .unwrap();
      assert_eq!(grid.screen_digit_width_px, screen, "{family} {size}");
      assert!(
        (grid.printer_digit_width_pt - printer * 0.12).abs() < 0.0001,
        "{family} {size}: {grid:?}"
      );
    }
  }

  #[test]
  fn theme_columns_match_native_default_and_authored_width_controls() {
    for (family, size, scaled_dots) in [
      ("DengXian", 11.0, 413.0),
      ("Calibri", 11.0, 405.0),
      ("Arial", 11.0, 436.0),
      ("Calibri", 10.0, 365.0),
      ("Calibri", 12.0, 436.0),
      ("Arial", 10.0, 396.0),
    ] {
      let grid = PrinterColumnGrid::from_style(&crate::model::TextStyle {
        font_family: Some(family.into()),
        font_size_pt: size,
        ..Default::default()
      })
      .unwrap();
      let width = grid.default_width_pt(&SheetFormatModel::default());
      let scaled = units::quantize_points_to_office_print_grid(width * 0.95);
      assert!(
        (scaled - scaled_dots * 0.12).abs() < 0.0001,
        "{family} {size}"
      );
    }
    let grid = PrinterColumnGrid::from_style(&crate::model::TextStyle {
      font_family: Some("DengXian".into()),
      font_size_pt: 11.0,
      ..Default::default()
    })
    .unwrap();
    for (base, stored, dots) in [
      (None, None, 413.0),
      (Some(8), None, 413.0),
      (Some(9), None, 438.0),
      (None, Some(8.43), 383.0),
      (None, Some(8.38), 383.0),
      (None, Some(8.0), 365.0),
    ] {
      let width = grid.default_width_pt(&SheetFormatModel {
        base_column_width: base,
        default_column_width: stored,
        ..Default::default()
      });
      assert!(
        (units::quantize_points_to_office_print_grid(width * 0.95) - dots * 0.12).abs() < 0.0001
      );
    }
    let grid = PrinterColumnGrid::from_style(&crate::model::TextStyle {
      font_family: Some("SimSun".into()),
      font_size_pt: 11.0,
      ..Default::default()
    })
    .unwrap();
    assert!((grid.default_width_pt(&SheetFormatModel::default()) - 50.04).abs() < 0.0001);
    for (width, dots) in [
      (11.425_781_25, 524.0),
      (23.570_312_5, 1086.0),
      (15.0, 690.0),
      (8.425_781_25, 386.0),
    ] {
      assert!((grid.stored_width_pt(width) - dots * 0.12).abs() < 0.0001);
    }
  }

  #[test]
  fn synthetic_bold_columns_follow_realized_normal_font_sizes() {
    // Native GetTextExtentPoint32W on SimSun at 192 and 600 dpi.
    for (size, screen, printer_dots) in [(11.0, 16, 47.0), (12.0, 17, 51.0), (13.0, 19, 55.0)] {
      let grid = PrinterColumnGrid::from_style(&crate::model::TextStyle {
        font_family: Some("SimSun".into()),
        font_size_pt: size,
        bold: true,
        ..Default::default()
      })
      .unwrap();
      assert_eq!(grid.screen_digit_width_px, screen, "{size} pt");
      assert!(
        (grid.printer_digit_width_pt - printer_dots * 0.12).abs() < 0.0001,
        "{size} pt"
      );
    }
  }

  #[test]
  fn default_column_blocks_match_native_base_and_normal_font_controls() {
    // Actual Excel screen widths (192 DPI), with baseColWidth=8/9/10/11.
    // In particular, the larger-font controls distinguish quarter-digit
    // padding from a fixed nine-pixel allowance.
    for (family, size, expected) in [
      ("SimSun", 11.0, [136.0, 144.0, 160.0, 176.0]),
      ("DengXian", 11.0, [136.0, 144.0, 160.0, 176.0]),
      ("DengXian", 12.0, [152.0, 168.0, 184.0, 200.0]),
      ("DengXian", 20.0, [240.0, 272.0, 296.0, 328.0]),
      ("Arial", 11.0, [144.0, 160.0, 176.0, 192.0]),
      ("Calibri", 12.0, [144.0, 160.0, 176.0, 192.0]),
    ] {
      let grid = PrinterColumnGrid::from_style(&crate::model::TextStyle {
        font_family: Some(family.into()),
        font_size_pt: size,
        ..Default::default()
      })
      .unwrap();
      for (base, expected) in (8..=11).zip(expected) {
        assert_eq!(
          grid.default_screen_width_px(&SheetFormatModel {
            base_column_width: Some(base),
            ..Default::default()
          }),
          expected,
          "{family} {size}, base {base}"
        );
      }
      assert_eq!(
        grid.default_screen_width_px(&SheetFormatModel::default()),
        expected[0]
      );
    }
  }

  #[test]
  fn theme_picture_offsets_match_native_screen_and_printer_owners() {
    for (family, base, stored, authored, expected) in [
      ("DengXian", None, None, None, 279.48),
      ("DengXian", None, Some(8.43), None, 260.28),
      ("DengXian", None, Some(8.0), None, 248.88),
      ("DengXian", Some(9), None, None, 295.08),
      ("SimSun", None, None, None, 267.84),
      ("Arial", None, None, None, 293.76),
      ("DengXian", None, None, Some(12.0), 364.08),
    ] {
      let grid = PrinterColumnGrid::from_style(&crate::model::TextStyle {
        font_family: Some(family.into()),
        font_size_pt: 11.0,
        ..Default::default()
      })
      .unwrap();
      let format = SheetFormatModel {
        base_column_width: base,
        default_column_width: stored,
        ..Default::default()
      };
      let screen_pixels = authored.map_or_else(
        || grid.default_screen_width_px(&format),
        |width| stored_column_width_to_screen_pixels(width, grid.screen_digit_width_px),
      );
      let printed_column = authored.map_or_else(
        || grid.default_width_pt(&format),
        |width| grid.stored_width_pt(width),
      );
      // Actual Office picture controls end in column F, 18 screen points
      // inside that column. EMU offsets preserve this fraction on the
      // printer grid; direct EMU-to-point addition is the counterexample.
      let offset = fixed_output_drawing_marker_offset_pt(
        18.0,
        Some(screen_pixels * units::POINTS_PER_INCH / OFFICE_WORKSHEET_FONT_DPI),
        printed_column,
        1.0,
      );
      let actual = units::quantize_points_to_office_print_grid(5.0 * printed_column + offset);
      assert!((actual - expected).abs() < 0.0001, "{family}: {actual}");
    }
  }

  #[test]
  fn modern_arial11_columns_match_office_width_ramp() {
    let widths = [19.0, 19.062_5, 19.125, 19.187_5, 19.25];
    let dots = widths.map(|width| {
      stored_column_width_to_printer_points(
        width,
        OFFICE_ARIAL_11_SCREEN_DIGIT_WIDTH_PX,
        OFFICE_ARIAL_11_EXPLICIT_DIGIT_WIDTH_PT,
      ) * units::OFFICE_FIXED_OUTPUT_DPI
        / units::POINTS_PER_INCH
    });
    assert_eq!(dots.map(f32::round), [969.0, 972.0, 975.0, 979.0, 982.0]);
    assert!(
      (dots[2] * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI - 117.0).abs() < 1.0e-4
    );

    let metrics = SheetMetrics {
      modern_excel_arial11_column_grid: true,
      columns: vec![ColumnModel {
        first: 2,
        last: 2,
        width: Some(19.125),
        style_index: None,
        hidden: false,
        best_fit: false,
        custom_width: true,
        phonetic: false,
        outline_level: 0,
        collapsed: false,
      }],
      ..Default::default()
    };
    assert!(
      (column_width_from_metrics(&metrics, 2, 50.0, metrics.theme_column_grid) - 117.0).abs()
        < 1.0e-4
    );
  }

  #[test]
  fn arial_print_centering_places_the_visible_clip_on_the_page_center() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="1"><font><sz val="10"/><name val="Arial"/></font></fonts>
      <cellXfs count="1"><xf fontId="0"/></cellXfs></styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    let widths = [
      10.42578125,
      61.28515625,
      6.42578125,
      9.7109375,
      9.85546875,
      15.5703125,
      13.28515625,
      11.7109375,
      11.42578125,
    ];
    let columns = widths
      .into_iter()
      .enumerate()
      .map(|(index, width)| {
        let column = index + 1;
        let hidden = matches!(column, 7 | 8);
        format!(r#"<col min="{column}" max="{column}" width="{width}" hidden="{hidden}"/>"#)
      })
      .collect::<String>();
    let worksheet = x::Worksheet::from_bytes(
      format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <sheetFormatPr defaultRowHeight="12.75"/><cols>{columns}</cols><sheetData/></worksheet>"#
      )
      .as_bytes(),
    )
    .unwrap();
    let sheet = CalcSheet::from_worksheet(
      SheetIdentity {
        workbook_index: 0,
        name: "Center".into(),
        state: None,
        active: true,
      },
      worksheet,
      SheetResourceCatalog::default(),
      &[],
      &styles,
      SpreadsheetProducerProfile {
        mso_document: true,
        excel_major_version: Some(16),
        ..Default::default()
      },
    );
    let available = 595.32 - 2.0 * units::quantize_points_to_office_print_grid(51.023_624);
    for (last_column, scale, expected) in [
      (9, 0.71, 1.44),
      (6, 0.71, 23.784),
      (4, 1.0, 3.36),
      (5, 0.9, 3.12),
    ] {
      let range = CellRange::new(
        CellAddress { row: 1, col: 1 },
        CellAddress {
          row: 1,
          col: last_column,
        },
      );
      let width = sheet.fixed_output_centering_width_pt(range, scale);
      let offset =
        sheet.fixed_output_centering_offset_pt(((available - width) / 2.0).max(0.0), false);
      // Native PDF serialization and column rounding can differ by one
      // device dot; omitting the clip inset is almost one point off.
      assert!(
        (offset - expected).abs() <= 0.12 + 1.0e-4,
        "{last_column}, {scale}: {offset}"
      );
    }
    assert!((sheet.fixed_output_row_range_height_pt(1, 30, 0.71) - 262.8).abs() < 1.0e-3);
  }

  #[test]
  fn simsun_print_centering_matches_office_zoom_and_explicit_area_controls() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="1"><font><sz val="11"/><name val="SimSun"/></font></fonts>
      <cellXfs count="1"><xf fontId="0"/></cellXfs></styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    let widths = [
      2.7109375,
      11.7109375,
      36.42578125,
      2.7109375,
      34.42578125,
      2.7109375,
      30.140625,
      2.7109375,
      34.140625,
    ];
    let columns = widths
      .into_iter()
      .enumerate()
      .map(|(index, width)| {
        let column = index + 1;
        let hidden = false;
        format!(r#"<col min="{column}" max="{column}" width="{width}" hidden="{hidden}"/>"#)
      })
      .collect::<String>();
    let worksheet = x::Worksheet::from_bytes(
      format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <sheetFormatPr defaultRowHeight="12.75"/><cols>{columns}</cols><sheetData/></worksheet>"#
      )
      .as_bytes(),
    )
    .unwrap();
    let sheet = CalcSheet::from_worksheet(
      SheetIdentity {
        workbook_index: 0,
        name: "Center".into(),
        state: None,
        active: true,
      },
      worksheet,
      SheetResourceCatalog::default(),
      &[],
      &styles,
      SpreadsheetProducerProfile {
        mso_document: true,
        excel_major_version: Some(16),
        ..Default::default()
      },
    );
    let available = 595.32 - 2.0 * 54.0;
    for (last_column, scale, expected) in [
      (9, 0.55, 3.24),
      (9, 0.54, 7.56),
      (9, 0.5, 24.96),
      (5, 0.55, 109.104),
      (5, 0.5, 121.224),
      (5, 1.0, -0.24),
    ] {
      let range = CellRange::new(
        CellAddress { row: 1, col: 1 },
        CellAddress {
          row: 1,
          col: last_column,
        },
      );
      let width = sheet.fixed_output_centering_width_pt(range, scale);
      let offset =
        sheet.fixed_output_centering_offset_pt(((available - width) / 2.0).max(0.0), false);
      // Native PDF serialization and column rounding can differ by one
      // device dot; omitting the clip inset is almost one point off.
      assert!(
        (offset - expected).abs() <= 0.12 + 1.0e-4,
        "{last_column}, {scale}: {offset}"
      );
    }
  }

  #[test]
  fn excel12_arial_columns_use_normal_font_printer_widths() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts><font><sz val="10"/><name val="Arial"/></font></fonts>
        <cellXfs><xf fontId="0"/></cellXfs></styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    let worksheet = x::Worksheet::from_bytes(
      br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <sheetFormatPr defaultColWidth="20.7109375" defaultRowHeight="12.75"/>
      <cols><col min="1" max="1" width="5" customWidth="1"/></cols>
      <sheetData/></worksheet>"#,
    )
    .unwrap();
    let metrics = SheetMetrics::from_worksheet(
      &worksheet,
      &styles,
      SpreadsheetProducerProfile {
        mso_document: true,
        excel_major_version: Some(12),
        ..Default::default()
      },
    );
    let geometry = SheetGeometry::new(&metrics, &[], None, None);

    assert!((geometry.column_width_pt(1) - 27.6).abs() < 0.0001);
    assert!((geometry.column_width_pt(2) - 114.48).abs() < 0.0001);
  }

  #[test]
  fn excel14_worksheet_extension_recovers_only_missing_producer_metadata() {
    let unknown = SpreadsheetProducerProfile::default();
    assert!(should_infer_excel14_worksheet_profile(unknown, true, true));
    assert!(!should_infer_excel14_worksheet_profile(
      unknown, false, true
    ));
    assert!(!should_infer_excel14_worksheet_profile(
      unknown, true, false
    ));

    let declared_excel = SpreadsheetProducerProfile {
      mso_document: true,
      excel_major_version: Some(16),
      ..unknown
    };
    assert!(!should_infer_excel14_worksheet_profile(
      declared_excel,
      true,
      true
    ));
    let declared_libreoffice = SpreadsheetProducerProfile {
      libreoffice_document: true,
      ..unknown
    };
    assert!(!should_infer_excel14_worksheet_profile(
      declared_libreoffice,
      true,
      true
    ));
  }

  #[test]
  fn modern_stylesheet_extension_recovers_missing_version_calibri_column_grid() {
    let missing_version_excel = SpreadsheetProducerProfile {
      mso_document: true,
      ..Default::default()
    };
    assert!(should_infer_modern_excel_calibri_grid(
      missing_version_excel,
      true,
      true
    ));
    assert!(!should_infer_modern_excel_calibri_grid(
      SpreadsheetProducerProfile {
        excel_major_version: Some(12),
        ..missing_version_excel
      },
      true,
      true
    ));
    assert!(!should_infer_modern_excel_calibri_grid(
      SpreadsheetProducerProfile::default(),
      true,
      true
    ));
    assert!(!should_infer_modern_excel_calibri_grid(
      missing_version_excel,
      false,
      true
    ));
    assert!(!should_infer_modern_excel_calibri_grid(
      missing_version_excel,
      true,
      false
    ));

    let mut metrics = SheetMetrics {
      digit_width_pt: 5.52,
      default_digit_width_pt: 5.52,
      inferred_modern_excel_calibri_grid: true,
      columns: vec![ColumnModel {
        first: 1,
        last: 1,
        width: Some(9.140_625),
        style_index: None,
        hidden: false,
        best_fit: false,
        custom_width: true,
        phonetic: false,
        outline_level: 0,
        collapsed: false,
      }],
      ..Default::default()
    };
    assert!(
      (column_width_from_metrics(&metrics, 1, 50.0, metrics.theme_column_grid) - 51.55).abs()
        < 1.0e-4
    );
    metrics.default_digit_width_pt = OFFICE_CALIBRI_11_EXPLICIT_DIGIT_WIDTH_PT;
    metrics.format.mso_document = true;
    let geometry = SheetGeometry::new(&metrics, &[], None, None);
    assert!((geometry.column_width_pt(2) - 51.3).abs() < 1.0e-4);
    metrics.inferred_modern_excel_calibri_grid = false;
    assert!(
      (column_width_from_metrics(&metrics, 1, 50.0, metrics.theme_column_grid) - 50.45).abs()
        < 1.0e-4
    );
  }

  #[test]
  fn hidden_default_preserves_explicit_rows_and_their_visible_height_fallback() {
    // Office zeroHeight=0/1 controls retain the same explicit row heights;
    // only absent records become hidden. Include cached, manual and wrapped
    // rows so the zero sparse default cannot leak into visible text metrics.
    for zero_height in [false, true] {
      let mut metrics = metrics_with_sheet_view();
      metrics.format.default_row_height = 15.0;
      metrics.format.zero_height = zero_height;
      let mut rows = [1, 3, 5, 7, 9, 11, 13].map(|index| empty_row(Some(index)));
      rows[2].custom_height = true;
      rows[2].height = Some(30.0);
      rows[3].height = Some(17.0);
      rows[4].hidden = true;
      rows[4].height = Some(35.0);
      rows[5].explicit_wrapped_line_count = Some(3);
      rows[6].automatic_printer_height_pt = Some(18.0);
      let geometry = SheetGeometry::new(&metrics, &rows, None, None);
      for (row, expected) in [
        (1, 15.0),
        (3, 15.0),
        (5, 30.0),
        (7, 17.0),
        (9, 0.0),
        (11, 45.0),
        (13, 18.0),
      ] {
        assert_eq!(
          geometry.row_height_pt(row),
          expected,
          "row={row} zeroHeight={zero_height}"
        );
      }
      let omitted_height = if zero_height { 0.0 } else { 15.0 };
      for row in [2, 4, 6, 8, 10, 12, 14] {
        assert_eq!(geometry.row_height_pt(row), omitted_height);
      }
      assert_eq!(geometry.row_offset_pt(15), 140.0 + 7.0 * omitted_height);
    }
  }

  #[test]
  fn hidden_default_keeps_explicit_visibility_and_text_line_height() {
    use ooxmlsdk::sdk::SdkType;

    let mut line_heights = Vec::new();
    for zero_height in [0, 1] {
      let worksheet = x::Worksheet::from_bytes(
        format!(
          r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <sheetFormatPr defaultRowHeight="15" zeroHeight="{zero_height}"/><sheetData>
        <row r="1"><c r="A1" t="inlineStr"><is><t>Visible</t></is></c></row>
        <row r="3" hidden="0"><c r="A3" t="inlineStr"><is><t>Visible false</t></is></c></row>
        <row r="5" hidden="1"><c r="A5" t="inlineStr"><is><t>Hidden true</t></is></c></row>
        </sheetData></worksheet>"#
        )
        .as_bytes(),
      )
      .unwrap();
      let sheet = CalcSheet::from_worksheet(
        SheetIdentity {
          workbook_index: 0,
          name: "Rows".into(),
          state: None,
          active: true,
        },
        worksheet,
        SheetResourceCatalog::default(),
        &[],
        &StylesCatalog::default(),
        SpreadsheetProducerProfile::default(),
      );
      assert!(sheet.row_height_pt(1) > 0.0);
      assert!(sheet.row_height_pt(3) > 0.0);
      assert_eq!(sheet.row_height_pt(5), 0.0);
      assert_eq!(sheet.row_height_pt(2) == 0.0, zero_height == 1);
      line_heights.push(sheet.default_text_line_height_pt());
    }
    assert!(line_heights[0] > 0.0);
    assert_eq!(line_heights[0], line_heights[1]);
  }

  #[test]
  fn automatic_wrapped_row_uses_one_default_height_per_explicit_line() {
    let metrics = SheetMetrics::default();
    let mut row = empty_row(Some(2));
    row.height = Some(45.0);
    row.explicit_wrapped_line_count = Some(3);

    let geometry = SheetGeometry::new(&metrics, &[row], None, None);

    assert_eq!(
      geometry.row_height_pt(2),
      geometry.default_row_height_pt * 3.0
    );
  }

  #[test]
  fn microsoft_implicit_default_column_width_uses_excel_application_default() {
    let format = SheetFormatModel {
      mso_document: true,
      ..SheetFormatModel::default()
    };

    assert_eq!(format.default_column_width_points(6.0), 54.35);
  }

  #[test]
  fn excel12_calibri_drawing_markers_use_the_horizontal_fixed_output_grid() {
    let px = ooxmlsdk::units::EMUS_PER_CSS_PIXEL;
    let cases = [
      (3, 0, 150.12),
      (4, 9 * px, 206.76),
      (8, 31 * px, 423.12),
      (0, 15 * px, 11.04),
      (3, 59 * px, 193.56),
      (8, 25 * px, 418.68),
      (8, 26 * px, 419.40),
    ];

    for (column, offset_emu, expected) in cases {
      let actual = legacy_excel12_calibri_marker_x_pt(column, offset_emu);
      assert!(
        (actual - expected).abs() <= 1.0e-4,
        "column={column} offset={offset_emu}: expected {expected}, got {actual}"
      );
    }
    let mut metrics = SheetMetrics::default();
    metrics.format.mso_document = true;
    metrics.legacy_excel12_calibri_fixed_output_grid = true;
    metrics.format.default_row_height =
      f64::from(OFFICE_EXCEL12_CALIBRI_11_AUTOMATIC_ROW_HEIGHT_PT);
    let geometry = SheetGeometry::new(&metrics, &[], None, None);
    assert_eq!(geometry.column_width_pt(1), 50.04);
    assert_eq!(geometry.default_row_height_pt, 13.5);
    assert_eq!(geometry.fixed_output_row_offset_pt(12, 1.0, true), 149.16);
    assert_eq!(geometry.fixed_output_row_offset_pt(12, 0.95, true), 141.24);
  }

  #[test]
  fn drawing_rows_realize_before_scaling_and_accumulating() {
    let mut metrics = SheetMetrics::default();
    metrics.format.default_row_height = 13.5;
    let geometry = SheetGeometry::new(&metrics, &[], None, None);
    // Same configured Office paper transform (95%) at several worksheet
    // zooms; 20/60% reject ceil, 120/160% reject a single rounding.
    for (scale, pitch) in [
      (1.0, 13.56),
      (0.19, 2.52),
      (0.57, 7.68),
      (0.76, 10.32),
      (0.9025, 12.24),
      (0.95, 12.84),
      (1.14, 15.48),
      (1.52, 20.64),
    ] {
      for row in [1, 2, 9, 17] {
        let expected = (row - 1) as f32 * pitch;
        assert!(
          (geometry.fixed_output_drawing_row_offset_pt(row, scale, true) - expected).abs() < 1.0e-4,
          "row={row}, scale={scale}"
        );
        assert_eq!(
          geometry.fixed_output_drawing_row_offset_pt(row, scale, false),
          geometry.row_offset_pt(row) * scale
        );
      }
    }
    // The logical grid and existing cell-text realization are not rewritten
    // to compensate for this drawing-owner defect.
    assert_eq!(geometry.default_row_height_pt, 13.5);
    assert!((geometry.fixed_output_row_offset_pt(2, 1.14, true) - 15.36).abs() < 1.0e-4);
  }

  #[test]
  fn automatic_drawing_markers_keep_realized_screen_row_extents() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <fonts count="1"><font><sz val="10"/><name val="Arial"/></font></fonts>
          <cellXfs count="2"><xf fontId="0"/><xf fontId="0"><alignment wrapText="1"/></xf></cellXfs>
        </styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    let worksheet = x::Worksheet::from_bytes(
      br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
        xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac">
        <sheetViews><sheetView workbookViewId="0"/></sheetViews>
        <sheetFormatPr defaultRowHeight="13" x14ac:dyDescent="0.15"/>
        <cols><col min="1" max="1" width="30"/></cols>
        <sheetData>
          <row r="1" ht="999"><c r="A1" t="inlineStr"><is><t>plain</t></is></c></row>
          <row r="2" ht="45.75" customHeight="1"/>
          <row r="4"><c r="A4" s="1" t="inlineStr"><is><t>first&#10;second</t></is></c></row>
          <row r="5" hidden="1"/>
        </sheetData>
      </worksheet>"#,
    )
    .unwrap();
    let sheet = CalcSheet::from_worksheet(
      SheetIdentity {
        workbook_index: 0,
        name: "Markers".into(),
        state: None,
        active: true,
      },
      worksheet,
      SheetResourceCatalog::default(),
      &[],
      &styles,
      SpreadsheetProducerProfile {
        mso_document: true,
        excel_major_version: Some(16),
        ..Default::default()
      },
    );
    // Native manual/automatic anchor controls give45.75/12.75pt. The stale
    // ht cache must not become the screen marker denominator. Existing native
    // two-line AutoFit controls give68 screen pixels and206 printer dots.
    for (row, height) in [(1, 12.75), (2, 45.75), (3, 12.75), (4, 25.5)] {
      assert_eq!(sheet.drawing_screen_row_height_pt(row), Some(height));
    }
    assert_eq!(sheet.drawing_screen_row_height_pt(5), None);
    assert!((sheet.row_height_pt(1) - 12.36).abs() < 0.0001);
    assert!((sheet.row_height_pt(4) - 24.72).abs() < 0.0001);
  }

  #[test]
  fn merged_wrapped_rich_rows_keep_cell_upper_and_final_screen_line_descent() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="3">
        <font><sz val="10"/><name val="Arial"/></font>
        <font><sz val="12"/><name val="Symbol"/><charset val="2"/></font>
        <font><sz val="12"/><name val="Arial"/></font>
      </fonts><cellXfs count="4">
        <xf fontId="0"/>
        <xf fontId="1"><alignment wrapText="1"/></xf>
        <xf fontId="2"><alignment wrapText="1"/></xf>
        <xf fontId="1"><alignment wrapText="0"/></xf>
      </cellXfs></styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    // Office controls vary family, size, anchor width, tail and merge state.
    // Screen COM heights are independent of print zoom and cached XML ht.
    for (size, width, family, long, tail, merged, wrap, expected) in [
      (
        12,
        20.0,
        "Times New Roman",
        false,
        false,
        true,
        true,
        15.375,
      ),
      (
        24,
        20.0,
        "Times New Roman",
        false,
        false,
        true,
        true,
        18.375,
      ),
      (
        36,
        20.0,
        "Times New Roman",
        false,
        false,
        true,
        true,
        21.375,
      ),
      (24, 80.0, "Times New Roman", true, false, true, true, 18.375),
      (24, 6.5, "Times New Roman", true, true, true, true, 18.375),
      (24, 1.5, "Times New Roman", false, false, true, true, 15.0),
      (24, 20.0, "Arial", false, false, true, true, 17.625),
      (
        36,
        20.0,
        "Times New Roman",
        false,
        false,
        false,
        true,
        45.75,
      ),
      (12, 6.5, "Times New Roman", true, false, true, true, 15.0),
      (24, 6.5, "Times New Roman", true, false, true, true, 15.0),
      (24, 6.5, "Times New Roman", false, false, true, true, 18.375),
      (
        24,
        20.0,
        "Times New Roman",
        false,
        false,
        true,
        false,
        30.75,
      ),
    ] {
      let text = if long {
        "No incluya los ingresos del Tutor sin ser padre/madre."
      } else {
        "A"
      };
      let tail = if tail {
        format!(r#"<r><rPr><sz val="{size}"/><rFont val="{family}"/></rPr><t>X</t></r>"#)
      } else {
        String::new()
      };
      let merge = if merged {
        r#"<mergeCells count="1"><mergeCell ref="C1:D1"/></mergeCells>"#
      } else {
        ""
      };
      let index = if wrap { 1 } else { 3 };
      let xml = format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
        xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac">
        <sheetFormatPr defaultRowHeight="13" x14ac:dyDescent="0.15"/>
        <cols><col min="3" max="3" width="{width}"/><col min="4" max="4" width="124.83203125"/></cols>
        <sheetData><row r="1" ht="999">
          <c r="B1" s="0"/><c r="C1" s="{index}" t="inlineStr"><is>
            <r><t>·</t></r>
            <r><rPr><sz val="{size}"/><rFont val="{family}"/></rPr><t xml:space="preserve">&#160;&#160; </t></r>
            <r><rPr><sz val="12"/><rFont val="Arial"/></rPr><t>{text}</t></r>{tail}
          </is></c><c r="D1" s="2"/><c r="F1" s="0"/>
        </row></sheetData>{merge}</worksheet>"#
      );
      let sheet = CalcSheet::from_worksheet(
        SheetIdentity {
          workbook_index: 0,
          name: "Rich AutoFit".into(),
          state: None,
          active: true,
        },
        x::Worksheet::from_bytes(xml.as_bytes()).unwrap(),
        SheetResourceCatalog::default(),
        &[],
        &styles,
        SpreadsheetProducerProfile {
          mso_document: true,
          excel_major_version: Some(16),
          ..Default::default()
        },
      );
      assert_eq!(
        sheet.rows[0].automatic_screen_height_pt,
        Some(expected),
        "{size} {width} {family} long={long} merged={merged} wrap={wrap}"
      );
      if long && size == 12 {
        assert!((sheet.row_height_pt(1) - 14.52).abs() < 0.0001);
      }
    }
  }

  #[test]
  fn modern_excel_arial_drawing_offsets_preserve_their_fraction_of_print_cells() {
    let screen_column_width_pt = stored_column_width_to_screen_pixels(26.109_375, 15)
      * units::POINTS_PER_INCH
      / OFFICE_WORKSHEET_FONT_DPI;
    let output_column_width_pt = stored_column_width_to_printer_points(
      26.109_375,
      15,
      OFFICE_ARIAL_10_EXPLICIT_DIGIT_WIDTH_PT,
    );
    assert_eq!(screen_column_width_pt, 147.0);
    assert_eq!(output_column_width_pt, 144.24);

    let left = fixed_output_drawing_marker_offset_pt(
      units::emu_to_points(158_003),
      Some(screen_column_width_pt),
      output_column_width_pt,
      1.0,
    );
    let right = fixed_output_drawing_marker_offset_pt(
      units::emu_to_points(1_206_765),
      Some(screen_column_width_pt),
      output_column_width_pt,
      1.0,
    );
    assert!(((right - left) - 81.03).abs() < 0.01);

    let screen_row_height_pt = worksheet_device_manual_row_height_pt(134.4);
    assert_eq!(screen_row_height_pt, 134.4375);
    let top = fixed_output_drawing_marker_offset_pt(
      units::emu_to_points(815_788),
      Some(screen_row_height_pt),
      130.32,
      1.0,
    );
    let bottom = fixed_output_drawing_marker_offset_pt(
      units::emu_to_points(1_530_725),
      Some(screen_row_height_pt),
      130.32,
      1.0,
    );
    assert!(((bottom - top) - 54.57).abs() < 0.01);

    assert_eq!(
      fixed_output_drawing_marker_offset_pt(20.0, None, 45.0, 0.8),
      16.0
    );
  }

  #[test]
  fn excel12_vml_only_forms_use_the_legacy_snapshot_anchor_grid() {
    let excel12 = SpreadsheetProducerProfile {
      mso_document: true,
      excel_major_version: Some(12),
      ..SpreadsheetProducerProfile::default()
    };
    assert!(legacy_excel12_vml_control_snapshot_grid(
      excel12, true, false
    ));
    assert!(!legacy_excel12_vml_control_snapshot_grid(
      excel12, true, true
    ));

    let excel15 = SpreadsheetProducerProfile {
      excel_major_version: Some(15),
      ..excel12
    };
    assert!(!legacy_excel12_vml_control_snapshot_grid(
      excel15, true, false
    ));
    assert!(!legacy_excel12_vml_control_snapshot_grid(
      excel12, false, false
    ));
  }

  #[test]
  fn excel12_vml_only_forms_keep_the_legacy_implicit_column_grid() {
    let mut metrics = SheetMetrics::default();
    metrics.format.mso_document = true;
    metrics.legacy_excel12_vml_control_snapshot_grid = true;

    let geometry = SheetGeometry::new(&metrics, &[], None, None);

    assert_eq!(
      geometry.column_width_pt(1),
      OFFICE_EXCEL12_VML_FORMS_IMPLICIT_COLUMN_WIDTH_PT
    );

    metrics.format.default_column_width = Some(9.0);
    let authored = SheetGeometry::new(&metrics, &[], None, None);
    assert_ne!(
      authored.column_width_pt(1),
      OFFICE_EXCEL12_VML_FORMS_IMPLICIT_COLUMN_WIDTH_PT
    );
  }

  #[test]
  fn excel12_japanese_fixed_output_uses_the_legacy_implicit_column_grid() {
    let mut metrics = SheetMetrics::default();
    metrics.format.mso_document = true;
    metrics.legacy_excel12_japanese_fixed_output_profile = true;

    let geometry = SheetGeometry::new(&metrics, &[], None, None);
    let expected =
      units::quantize_points_to_office_print_grid(OFFICE_EXCEL12_JAPANESE_IMPLICIT_COLUMN_WIDTH_PT);
    assert_eq!(geometry.column_width_pt(1), expected);
    assert!((geometry.column_offset_pt(10) - f64::from(expected) * 9.0).abs() < 1.0e-4);

    metrics.format.default_column_width = Some(9.0);
    let authored = SheetGeometry::new(&metrics, &[], None, None);
    assert_ne!(authored.column_width_pt(1), expected);
  }

  #[test]
  fn mac_excel12_verdana10_base10_uses_legacy_fixed_output_grid() {
    let mut metrics = SheetMetrics::default();
    metrics.format.mso_document = true;
    metrics.format.base_column_width = Some(10);
    metrics.format.default_row_height = 13.0;
    metrics.legacy_mac_excel12_verdana10_grid = true;

    let geometry = SheetGeometry::new(&metrics, &[], None, None);

    assert_eq!(
      geometry.column_width_pt(1),
      OFFICE_MAC_EXCEL12_VERDANA10_BASE10_COLUMN_WIDTH_PT
    );
    assert_eq!(geometry.default_row_height_pt, 13.0);
  }

  #[test]
  fn excel_16_implicit_columns_use_the_modern_application_profile_without_x14ac() {
    let mut legacy = SheetMetrics::default();
    legacy.format.mso_document = true;
    legacy.legacy_calibri_implicit_columns = true;
    let legacy_geometry = SheetGeometry::new(&legacy, &[], None, None);
    assert_eq!(
      legacy_geometry.column_width_pt(1),
      OFFICE_LEGACY_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT
    );

    let mut modern = legacy;
    modern.modern_excel_implicit_columns = true;
    let modern_geometry = SheetGeometry::new(&modern, &[], None, None);
    assert_eq!(
      modern_geometry.column_width_pt(1),
      OFFICE_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT
    );
  }

  #[test]
  fn excel_16_compatibility_best_fit_profile_keeps_un_authored_columns_legacy() {
    let mut metrics = SheetMetrics::default();
    metrics.format.mso_document = true;
    metrics.format.dy_descent_pt = Some(0.35);
    metrics.modern_excel_implicit_columns = true;
    metrics.legacy_calibri_implicit_columns = true;
    metrics.columns.push(ColumnModel {
      first: 1,
      last: 1,
      width: Some(10.179_687_5),
      style_index: Some(1),
      hidden: false,
      best_fit: true,
      custom_width: true,
      phonetic: false,
      outline_level: 0,
      collapsed: false,
    });

    let geometry = SheetGeometry::new(&metrics, &[], None, None);

    assert_eq!(
      geometry.column_width_pt(2),
      OFFICE_LEGACY_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT
    );
    metrics.format.dy_descent_pt = Some(0.25);
    metrics.compatibility_mode_implicit_columns = true;
    let compatibility_geometry = SheetGeometry::new(&metrics, &[], None, None);
    assert_eq!(
      compatibility_geometry.column_width_pt(2),
      OFFICE_LEGACY_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT
    );
    metrics.compatibility_mode_implicit_columns = false;
    let modern_geometry = SheetGeometry::new(&metrics, &[], None, None);
    assert_eq!(
      modern_geometry.column_width_pt(2),
      OFFICE_CALIBRI_11_IMPLICIT_COLUMN_WIDTH_PT
    );
  }

  #[test]
  fn style_only_blank_cell_is_not_used() {
    let cell = CalcCell {
      address: Some(CellAddress { col: 11, row: 20 }),
      cell_metadata_index: None,
      value_metadata_index: None,
      style_index: Some(5),
      data_type: None,
      has_inline_value: false,
      formula: None,
      cached_value: None,
      display_text: String::new(),
      rich_text_runs: Vec::new(),
      phonetics: None,
    };

    let styles = StylesCatalog::default();
    assert!(!cell.has_print_data(&styles, cell.style_index));
  }

  #[test]
  fn automatic_thick_border_row_recomputes_height_from_default() {
    let mut metrics = SheetMetrics::default();
    metrics.format.default_row_height = 13.5;
    let mut row = empty_row(Some(3));
    row.height = Some(15.75);
    row.thick_bottom = true;

    let geometry = SheetGeometry::new(&metrics, &[row], None, None);

    assert_eq!(geometry.row_height_pt(3), 13.875);
  }

  #[test]
  fn automatic_font_extents_match_office_screen_font_grids() {
    // Native GDI metrics and Excel xlScreen EMFs, sizes 11..20 and 24.
    // The row heights below are independent COM.Top differences at 192dpi.
    let em = [29., 32., 35., 37., 40., 43., 45., 48., 51., 53., 64.];
    let grids = [
      (
        [4., 5., 5., 5., 6., 6., 6., 7., 7., 7., 9.],
        [4., 5., 5., 5., 6., 6., 6., 7., 7., 7., 9.],
        [36., 42., 45., 47., 51., 54., 56., 62., 65., 67., 82.],
      ),
      (
        [8., 9., 9., 10., 11., 12., 12., 13., 14., 14., 17.],
        [0.; 11],
        [38., 42., 45., 48., 52., 56., 58., 62., 66., 68., 82.],
      ),
      (
        [6., 7., 8., 8., 9., 10., 10., 10., 11., 12., 14.],
        [1., 1., 1., 1., 1., 1., 1., 2., 2., 2., 2.],
        [36., 40., 44., 46., 50., 54., 56., 59., 63., 66., 79.],
      ),
    ];
    for (descent, leading, expected) in grids {
      for i in 0..em.len() {
        let font = AutomaticRowExtents::from_device_metrics(em[i], descent[i], leading[i]);
        assert_eq!(font.ascent_px + font.descent_px, expected[i], "index {i}");
      }
    }
    let normal = AutomaticRowExtents::from_device_metrics(29., 4., 4.);
    for (descent, expected) in [(8., 39.), (6., 37.)] {
      let cell = AutomaticRowExtents::from_device_metrics(29., descent, 0.);
      assert_eq!(
        normal.ascent_px.max(cell.ascent_px) + normal.descent_px.max(cell.descent_px),
        expected
      );
    }
    for (em, descent, expected) in [
      (3., 1., 8.),
      (5., 1., 9.),
      (6., 1., 10.),
      (6., 2., 9.),
      (7., 1., 11.),
      (7., 2., 10.),
    ] {
      let font = AutomaticRowExtents::from_device_metrics(em, descent, 0.0);
      assert_eq!(
        font.height_px(),
        expected,
        "{em} em pixels, descent {descent}"
      );
    }
    let mut small_arial = AutomaticRowExtents::from_device_metrics(7., 1., 0.);
    small_arial.include(AutomaticRowExtents::from_device_metrics(7., 2., 0.));
    assert_eq!(small_arial.height_px(), 11.0);
  }

  #[test]
  fn thick_automatic_row_keeps_font_growth_and_ignores_cached_height() {
    let mut metrics = metrics_with_sheet_view();
    metrics.format.default_row_height = 13.5;
    for cache in [None, Some(19.5), Some(60.)] {
      let mut row = empty_row(Some(9));
      row.height = cache;
      row.thick_bottom = true;
      row.automatic_font_height_pt = Some(17.625);
      let geometry = SheetGeometry::new(&metrics, &[row.clone()], None, None);
      assert_eq!(geometry.row_height_pt(9), 18.0);
      row.custom_height = true;
      let geometry = SheetGeometry::new(&metrics, &[row], None, None);
      assert_eq!(geometry.row_height_pt(9), cache.unwrap_or(13.5) as f32);
    }
  }

  #[test]
  fn scaled_manual_rows_keep_equal_heights_among_automatic_and_hidden_rows() {
    let mut geometry = SheetGeometry::new(&SheetMetrics::default(), &[], None, None);
    let mut delta = 0.0;
    geometry.row_overrides = [
      (1, 15.24, true),
      (2, 15.24, true),
      (4, 15.24, false),
      (5, 0.0, true),
      (6, 15.24, true),
    ]
    .into_iter()
    .map(|(index, height_pt, quantize_print_scale)| {
      delta += height_pt - geometry.default_row_height_pt;
      RowGeometry {
        index,
        height_pt,
        cumulative_delta_pt: delta,
        quantize_print_scale,
      }
    })
    .collect();
    geometry.scaled_manual_rows = geometry
      .row_overrides
      .iter()
      .copied()
      .filter(|row| row.quantize_print_scale)
      .collect();
    // Native monthly-budget row advances at 47%, 61%, 95%, and its
    // configured fit scale. Only the manual rows acquire this rounding.
    for (scale, height) in [(0.47, 7.2), (0.61, 9.24), (0.95, 14.52), (0.6935, 10.56)] {
      for row in [1, 2, 6] {
        let actual = geometry.fixed_output_row_range_height_pt(row, row, scale, false);
        assert!(
          (actual - height).abs() < 1.0e-4,
          "row {row}, scale {scale}: {actual}"
        );
      }
      let expected = 3.0 * height + (geometry.default_row_height_pt + 15.24) * scale;
      assert!((geometry.fixed_output_row_offset_pt(7, scale, false) - expected).abs() < 1.0e-4);
      assert!(
        geometry
          .fixed_output_row_range_height_pt(5, 5, scale, false)
          .abs()
          < 1.0e-4
      );
    }
  }

  #[test]
  fn uncalibrated_letter_rows_match_native_font_devices_for_both_producers() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    // Native 24 PDF controls retain these physical row steps after changing
    // only Calc/Excel metadata. The 95% paper transform follows the manual
    // screen/printer conversion; it does not scale the authored ht directly.
    for (family, size, expected) in [
      ("Arial", 10, [7.32, 11.76, 16.56]),
      ("Calibri", 11, [7.68, 12.48, 17.28]),
      ("Times New Roman", 10, [7.32, 11.76, 16.56]),
      ("SimSun", 11, [7.56, 12.24, 17.16]),
    ] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let part = workbook
        .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
        .unwrap();
      part.set_data(&mut package, format!(r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts count="1"><font><sz val="{size}"/><name val="{family}"/><family val="2"/><charset val="1"/></font></fonts>
        <cellStyleXfs count="1"><xf fontId="0"/></cellStyleXfs><cellXfs count="1"><xf fontId="0" xfId="0"/></cellXfs>
        <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#).into_bytes()).unwrap();
      let styles = StylesCatalog::from_workbook_part(
        &package,
        &workbook,
        &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
      )
      .unwrap();
      for (height, expected) in [8.0, 12.8, 18.0].into_iter().zip(expected) {
        for mso_document in [false, true] {
          let worksheet = x::Worksheet::from_bytes(format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
            <sheetViews><sheetView workbookViewId="0"/></sheetViews>
            <sheetFormatPr defaultRowHeight="{height}" customHeight="1"/>
            <sheetData><row r="1" ht="{height}" customHeight="1"><c r="A1"><v>1</v></c></row></sheetData>
            <pageSetup paperSize="1"/></worksheet>"#).as_bytes()).unwrap();
          let sheet = CalcSheet::from_worksheet(
            SheetIdentity {
              workbook_index: 0,
              name: "Rows".into(),
              state: None,
              active: true,
            },
            worksheet,
            SheetResourceCatalog::default(),
            &[],
            &styles,
            SpreadsheetProducerProfile {
              mso_document,
              libreoffice_document: !mso_document,
              excel_major_version: mso_document.then_some(16),
              ..Default::default()
            },
          );
          assert_eq!(sheet.rows[0].height, Some(height));
          for row in [1, 2] {
            let actual = sheet.fixed_output_row_height_pt(row, 0.95);
            assert!(
              (actual - expected).abs() < 0.0001,
              "{family} {size}, ht={height}, mso={mso_document}, row={row}: {actual} != {expected}"
            );
          }
        }
      }
    }
  }

  #[test]
  fn uncalibrated_letter_automatic_rows_do_not_inherit_a_manual_default_height() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="1"><font><sz val="10"/><name val="Arial"/></font></fonts>
      <cellStyleXfs count="1"><xf fontId="0"/></cellStyleXfs><cellXfs count="1"><xf fontId="0" xfId="0"/></cellXfs>
      <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#.to_vec()).unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::default(),
    )
    .unwrap();
    // Independent native default-height and automatic-cache mutations retain
    // 12.36pt Arial rows. Only omitted and explicitly manual rows use the
    // manual sheet default; source automatic ht remains a cache.
    for default in [8.0, 12.8, 18.0] {
      for cache in [8.0, 12.8, 18.0] {
        if cache == default {
          // Equal-default caches retain the manual default's ownership,
          // covered separately by the native cache-boundary controls.
          continue;
        }
        let worksheet = x::Worksheet::from_bytes(
          format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetFormatPr defaultRowHeight="{default}" customHeight="1"/>
          <sheetData><row r="1" ht="{cache}"><c r="A1"><v>1</v></c></row></sheetData>
          <pageSetup paperSize="1"/></worksheet>"#
          )
          .as_bytes(),
        )
        .unwrap();
        let sheet = CalcSheet::from_worksheet(
          SheetIdentity {
            workbook_index: 0,
            name: "Rows".into(),
            state: None,
            active: true,
          },
          worksheet,
          SheetResourceCatalog::default(),
          &[],
          &styles,
          SpreadsheetProducerProfile {
            libreoffice_document: true,
            ..Default::default()
          },
        );
        assert_eq!(sheet.rows[0].height, Some(cache));
        assert!(
          (sheet.row_height_pt(1) - 12.36).abs() < 0.0001,
          "default={default}, cache={cache}"
        );
      }
    }
  }

  #[test]
  fn custom_default_row_cache_ownership_matches_native_twip_boundaries() {
    // Independent native holdouts at three different sheet defaults. Row
    // caches first enter the whole-twip store, then the worksheet's existing
    // quarter-pixel height key. Raw point equality and direct pixel rounding
    // both fail these observed boundaries.
    for (default, cache, expected) in [
      (20.0, None, true),
      (20.0, Some(19.9249), false),
      (20.0, Some(19.9251), false),
      (20.0, Some(19.95), true),
      (20.0, Some(20.0249), true),
      (20.0, Some(20.0251), true),
      (20.0, Some(20.05), false),
      (8.0, Some(7.92), false),
      (8.0, Some(7.95), true),
      (8.0, Some(8.02), true),
      (8.0, Some(8.05), false),
      (30.0, Some(29.98), false),
      (30.0, Some(30.02), true),
      (30.0, Some(30.05), false),
    ] {
      assert_eq!(
        row_uses_custom_default_height(true, default, cache),
        expected,
        "default={default}, cache={cache:?}"
      );
      assert!(!row_uses_custom_default_height(false, default, cache));
    }
  }

  #[test]
  fn styled_rows_keep_a_custom_default_until_their_cache_changes_owner() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    for size in [11, 36] {
      part.set_data(&mut package, format!(r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts count="2"><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="{size}"/><name val="Calibri"/></font></fonts>
        <cellStyleXfs count="1"><xf fontId="0"/></cellStyleXfs>
        <cellXfs count="2"><xf fontId="0" xfId="0"/><xf fontId="1" xfId="0" applyFont="1"/></cellXfs>
        <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#).into_bytes()).unwrap();
      let styles = StylesCatalog::from_workbook_part(
        &package,
        &workbook,
        &crate::localization::OfficeLocaleContext::default(),
      )
      .unwrap();
      for cache in [None, Some(19.95), Some(20.0), Some(20.0249)] {
        let attr = cache.map_or_else(String::new, |height| {
          format!(r#" ht="{height}" customHeight="0""#)
        });
        let worksheet = x::Worksheet::from_bytes(format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetViews><sheetView workbookViewId="0"/></sheetViews>
          <sheetFormatPr defaultRowHeight="20" customHeight="1"/>
          <sheetData><row r="2" s="1" customFormat="1"{attr}/></sheetData><pageSetup paperSize="1"/></worksheet>"#).as_bytes()).unwrap();
        let sheet = CalcSheet::from_worksheet(
          SheetIdentity {
            workbook_index: 0,
            name: "Styles".into(),
            state: None,
            active: true,
          },
          worksheet,
          SheetResourceCatalog::default(),
          &[],
          &styles,
          SpreadsheetProducerProfile {
            mso_document: true,
            excel_major_version: Some(16),
            ..Default::default()
          },
        );
        // Native colored fill paths retain a19.32pt step at95%, including
        // the36pt styled-font counterexample. Per-row scale rounding belongs
        // to these inherited manual defaults just as to an explicit row ht.
        for row in [1, 2, 3] {
          assert!(
            (sheet.fixed_output_row_height_pt(row, 0.95) - 19.32).abs() < 0.0001,
            "size={size}, cache={cache:?}, row={row}"
          );
        }
        assert!((sheet.fixed_output_row_offset_pt(4, 0.95) - 57.96).abs() < 0.0001);
      }
    }
  }

  #[test]
  fn authored_custom_row_height_reaches_the_printer_grid_without_import_rounding() {
    let mut metrics = metrics_with_sheet_view();
    metrics.format.default_row_height = 12.0;
    let mut row = empty_row(Some(3));
    row.height = Some(14.15);
    row.dy_descent_pt = Some(0.25 * screen_pixel_width_pt());
    row.custom_height = true;

    let geometry = SheetGeometry::new(&metrics, &[row], None, Some(300));

    assert_eq!(geometry.row_height_pt(3), 14.4);
  }

  #[test]
  fn modern_excel_mixed_column_fonts_own_automatic_rows_without_descent_metadata() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="3"><font><sz val="10"/><name val="Arial"/></font><font><sz val="7"/><name val="Arial"/></font><font><sz val="9"/><name val="Arial"/></font></fonts>
      <cellStyleXfs count="1"><xf fontId="0"/></cellStyleXfs>
      <cellXfs count="3"><xf fontId="0" xfId="0"/><xf fontId="1" xfId="0" applyFont="1"/><xf fontId="2" xfId="0" applyFont="1"/></cellXfs>
      <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#.to_vec()).unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    // Eight native controls retain the same automatic rows after changing
    // defaultRowHeight and automatic ht caches. Explicit manual rows still
    // retain their authored size. This applies to modern Windows and Mac files.
    for macintosh_excel in [false, true] {
      for (default_cache, row_cache) in [(9.6, 11.4), (30.0, 30.0)] {
        let worksheet = x::Worksheet::from_bytes(
          format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetViews><sheetView workbookViewId="0"/></sheetViews>
          <sheetFormatPr defaultRowHeight="{default_cache}"/>
          <cols><col min="1" max="16384" style="1"/></cols><sheetData>
          <row r="1"><c r="A1" s="1"/></row>
          <row r="2" ht="{row_cache}"><c r="A2" s="2"/></row>
          <row r="3" ht="16.5" customHeight="1"><c r="A3" s="2"/></row>
          </sheetData></worksheet>"#
          )
          .as_bytes(),
        )
        .unwrap();
        let sheet = CalcSheet::from_worksheet(
          SheetIdentity {
            workbook_index: 0,
            name: "Mixed column fonts".into(),
            state: None,
            active: true,
          },
          worksheet,
          SheetResourceCatalog::default(),
          &[],
          &styles,
          SpreadsheetProducerProfile {
            mso_document: true,
            macintosh_excel,
            excel_major_version: Some(16),
            ..Default::default()
          },
        );
        assert!(sheet.uses_printer_cell_text_horizontal_grid());
        // Successive fill origins on the 9pt row are 94 printer dots apart.
        for (row, expected) in [(1, 8.64), (2, 11.28), (3, 15.96), (4, 8.64)] {
          assert!(
            (sheet.row_height_pt(row) - expected).abs() < 1.0e-4,
            "row {row}, default {default_cache}, cache {row_cache}, Mac {macintosh_excel}: {}",
            sheet.row_height_pt(row)
          );
        }
      }
    }
  }

  #[test]
  fn unthemed_excel_automatic_rows_ignore_stale_height_caches() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="3"><font><sz val="10"/><name val="Arial"/></font><font><b/><sz val="10"/><name val="Arial"/></font><font><sz val="24"/><name val="Tahoma"/></font></fonts>
      <cellStyleXfs count="1"><xf fontId="0"/></cellStyleXfs>
      <cellXfs count="4"><xf fontId="0" xfId="0"/><xf fontId="1" xfId="0" applyFont="1"/><xf fontId="2" xfId="0" applyFont="1"/><xf fontId="0" xfId="0" applyAlignment="1"><alignment wrapText="1"/></xf></cellXfs>
      <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#.to_vec()).unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    // Office keeps all three pages of EscapedApostrophe unchanged after
    // defaultRowHeight=30 and automatic ht=40. Its normal/bold stripe rows
    // print at 8.76/9pt under 71% scaling; manual sizes remain authored.
    for cache in [12.75, 30.0, 40.0] {
      let worksheet = x::Worksheet::from_bytes(format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac">
        <sheetViews><sheetView workbookViewId="0"/></sheetViews>
        <sheetFormatPr defaultRowHeight="{cache}" x14ac:dyDescent="0.2"/><sheetData>
        <row r="1" ht="{cache}"><c r="A1" s="0"/></row>
        <row r="2" ht="{cache}"><c r="A2" s="1"/></row>
        <row r="3" ht="16.5" customHeight="1"><c r="A3" s="2"/></row>
        </sheetData></worksheet>"#).as_bytes()).unwrap();
      let metrics = SheetMetrics::from_worksheet(
        &worksheet,
        &styles,
        SpreadsheetProducerProfile {
          mso_document: true,
          excel_major_version: Some(16),
          ..Default::default()
        },
      );
      let rows = worksheet_rows(&worksheet, &[], &styles, &metrics);
      let geometry = SheetGeometry::new(&metrics, &rows, None, None);
      for (row, expected) in [(1, 12.36), (2, 12.72), (3, 15.96), (4, 12.36)] {
        assert!(
          (geometry.row_height_pt(row) - expected).abs() < 1.0e-4,
          "row {row}, cache {cache}: {}",
          geometry.row_height_pt(row)
        );
      }
    }
    for cache in [25.5, 40.0] {
      let worksheet = x::Worksheet::from_bytes(format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac">
        <sheetViews><sheetView workbookViewId="0"/></sheetViews>
        <sheetFormatPr defaultRowHeight="12.75" x14ac:dyDescent="0.2"/><cols><col min="1" max="1" width="6" customWidth="1"/></cols><sheetData>
        <row r="1" ht="{cache}"><c r="A1" s="3" t="inlineStr"><is><t>Store name</t></is></c></row>
        <row r="2" ht="16.5" customHeight="1"><c r="A2" s="3" t="inlineStr"><is><t>Store name</t></is></c></row>
        </sheetData></worksheet>"#).as_bytes()).unwrap();
      let sheet = CalcSheet::from_worksheet(
        SheetIdentity {
          workbook_index: 0,
          name: "Wrapped".into(),
          state: None,
          active: true,
        },
        worksheet,
        SheetResourceCatalog::default(),
        &[],
        &styles,
        SpreadsheetProducerProfile {
          mso_document: true,
          excel_major_version: Some(16),
          ..Default::default()
        },
      );
      assert!(
        (sheet.row_height_pt(1) - 24.72).abs() < 1.0e-4,
        "wrapped cache {cache}"
      );
      assert!(
        (sheet.row_height_pt(2) - 15.96).abs() < 1.0e-4,
        "manual wrapped row"
      );
    }
  }

  #[test]
  fn office_manual_rows_keep_authored_height_and_use_normal_printer_metrics() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    // Measured from the original-source stripe controls: 61605, the Arial
    // worksheet, and the Corbel check register. A larger cell font must not
    // grow a manual row or replace the Normal font's conversion ratio.
    let with_view = [
      ("SimSun", 11, 43.5, 43.68),
      ("Arial", 10, 16.5, 15.96),
      ("Corbel", 10, 18.0, 17.88),
      ("Arial", 10, 13.25, 12.72),
      ("Arial", 10, 24.0, 23.28),
      ("Arial", 10, 36.75, 35.64),
      ("Arial", 10, 48.0, 46.44),
      ("Arial", 10, 216.0, 209.4),
      ("SimSun", 11, 18.75, 18.84),
      ("SimSun", 11, 36.7, 36.72),
      ("Corbel", 10, 12.75, 12.72),
      ("Corbel", 10, 72.0, 71.76),
      ("Corbel", 10, 216.0, 215.16),
      ("Calibri", 11, 18.0, 18.24),
      ("Calibri", 11, 36.85, 37.44),
      ("Arial", 10, 18.1322, 17.52),
    ];
    let sheet_view = r#"<sheetViews><sheetView workbookViewId="0"/></sheetViews>"#;
    let cases = with_view
      .into_iter()
      .map(|(family, size, height, expected)| (family, size, height, expected, sheet_view))
      .chain([("Arial", 10, 18.1322, 8.76, "")]);
    for (family, size, height, expected, views) in cases {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let part = workbook
        .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
        .unwrap();
      part.set_data(&mut package, format!(r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts count="2"><font><sz val="{size}"/><name val="{family}"/></font><font><sz val="24"/><name val="Tahoma"/></font></fonts>
        <cellStyleXfs count="1"><xf fontId="0"/></cellStyleXfs>
        <cellXfs count="2"><xf fontId="0" xfId="0"/><xf fontId="1" xfId="0" applyFont="1"/></cellXfs>
        <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#).into_bytes()).unwrap();
      let styles = StylesCatalog::from_workbook_part(
        &package,
        &workbook,
        &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
      )
      .unwrap();
      for cell_style in [0, 1] {
        let xml = format!(
          r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">{views}
          <sheetFormatPr defaultRowHeight="15"/><sheetData><row r="1" ht="{height}" customHeight="1">
          <c r="A1" s="{cell_style}"/></row></sheetData></worksheet>"#
        );
        let worksheet = x::Worksheet::from_bytes(xml.as_bytes()).unwrap();
        let metrics = SheetMetrics::from_worksheet(
          &worksheet,
          &styles,
          SpreadsheetProducerProfile {
            mso_document: true,
            excel_major_version: Some(16),
            ..Default::default()
          },
        );
        let rows = worksheet_rows(&worksheet, &[], &styles, &metrics);
        let geometry = SheetGeometry::new(&metrics, &rows, None, None);
        assert_eq!(rows[0].height, Some(height));
        assert!(
          (geometry.row_height_pt(1) - expected).abs() < 1.0e-4,
          "{family} {size}, style {cell_style}: {}",
          geometry.row_height_pt(1)
        );
      }
    }
  }

  #[test]
  fn themed_automatic_row_cache_and_thick_flags_use_the_printer_font_grid() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="2"><font><sz val="11"/><name val="SimSun"/><scheme val="minor"/></font>
      <font><b/><sz val="17"/><name val="Tahoma"/></font></fonts>
      <cellXfs count="2"><xf fontId="0"/><xf fontId="1" applyFont="1"/></cellXfs></styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    for cached_height in [21.75, 40.0] {
      let xml = format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
        xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac">
        <sheetFormatPr defaultRowHeight="15" x14ac:dyDescent="0.25"/>
        <sheetData><row r="1" ht="{cached_height}"><c r="A1" s="1"/></row>
        <row r="2" ht="15.75" thickBot="1"><c r="A2" s="0"/></row>
        <row r="3"><c r="A3" s="0"/></row></sheetData></worksheet>"#
      );
      let worksheet = x::Worksheet::from_bytes(xml.as_bytes()).unwrap();
      let metrics = SheetMetrics::from_worksheet(
        &worksheet,
        &styles,
        SpreadsheetProducerProfile {
          mso_document: true,
          excel_major_version: Some(15),
          ..Default::default()
        },
      );
      let rows = worksheet_rows(&worksheet, &[], &styles, &metrics);
      let geometry = SheetGeometry::new(&metrics, &rows, None, None);
      for (row, expected) in [(1, 20.64), (2, 13.92), (3, 13.56)] {
        assert!(
          (geometry.row_height_pt(row) - expected).abs() < 1.0e-4,
          "row {row}: {}",
          geometry.row_height_pt(row)
        );
      }
    }
  }

  #[test]
  fn realized_row_offsets_keep_sparse_hidden_rows_and_separate_drawing_grids() {
    let mut metrics = metrics_with_sheet_view();
    metrics.format.default_row_height = 13.5;
    let mut hidden = empty_row(Some(2));
    hidden.hidden = true;
    let mut manual = empty_row(Some(5));
    manual.custom_height = true;
    manual.height = Some(17.25);
    let geometry = SheetGeometry::new(&metrics, &[hidden, manual], None, None);
    // The 81% boundary distinguishes scaling authored points from first
    // realizing the nominal 113/144-dot drawing grid. Query in reverse order
    // and alternate scales so neither a previous row nor another grid owns
    // the cached result. Unlisted rows remain visible default rows.
    for (scale, cell_default, cell_manual, drawing_default, drawing_manual) in [
      (0.81, 91, 116, 92, 117),
      (0.95, 107, 137, 107, 137),
      (0.81, 91, 116, 92, 117),
    ] {
      for (row, defaults, manuals) in [(1000, 997, 1), (6, 3, 1), (1, 0, 0), (3, 1, 0)] {
        let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
        let expected_cell = (defaults * cell_default + manuals * cell_manual) as f32 * dot;
        let expected_drawing = (defaults * drawing_default + manuals * drawing_manual) as f32 * dot;
        assert!(
          (geometry.fixed_output_row_offset_pt(row, scale, true) - expected_cell).abs() < 0.002,
          "cell scale={scale} row={row}"
        );
        assert!(
          (geometry.fixed_output_drawing_row_offset_pt(row, scale, true) - expected_drawing).abs()
            < 0.002,
          "drawing scale={scale} row={row}"
        );
      }
    }
  }

  #[test]
  fn themed_scaled_rows_accumulate_realized_printer_heights() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts count="1"><font><sz val="11"/><name val="SimSun"/><scheme val="minor"/></font></fonts>
        <cellXfs count="1"><xf fontId="0"/></cellXfs></styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    let worksheet = x::Worksheet::from_bytes(
      br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
      xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac">
      <sheetFormatPr defaultRowHeight="15" x14ac:dyDescent="0.25"/>
      <sheetData><row r="1"><c r="A1"/></row><row r="2"><c r="A2"/></row>
      <row r="3" ht="15.75" thickBot="1"><c r="A3"/></row></sheetData></worksheet>"#,
    )
    .unwrap();
    let sheet = CalcSheet::from_worksheet(
      SheetIdentity {
        workbook_index: 0,
        name: "Rows".into(),
        state: None,
        active: true,
      },
      worksheet,
      SheetResourceCatalog::default(),
      &[],
      &styles,
      SpreadsheetProducerProfile {
        mso_document: true,
        excel_major_version: Some(14),
        ..Default::default()
      },
    );
    // Actual PatBlt row boundaries from eight native print-scale controls.
    // The stored automatic ht is not a manual size; thickBot enlarges the
    // font box before each row is realized on the scaled printer device.
    for (scale, ordinary_dots, thick_dots) in [
      (0.20, 23, 23),
      (0.50, 57, 58),
      (0.73, 82, 85),
      (0.95, 107, 110),
      (1.00, 113, 116),
      (1.20, 136, 139),
      (1.50, 170, 174),
      (2.00, 226, 232),
    ] {
      let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
      for (row, dots) in [(1, ordinary_dots), (2, ordinary_dots), (3, thick_dots)] {
        assert!(
          (sheet.fixed_output_row_height_pt(row, scale) - dots as f32 * dot).abs() < 1.0e-4,
          "scale={scale}, row={row}"
        );
      }
      let height = (2 * ordinary_dots + thick_dots) as f32 * dot;
      assert!((sheet.fixed_output_row_offset_pt(4, scale) - height).abs() < 1.0e-4);
      assert!((sheet.fixed_output_row_range_height_pt(1, 3, scale) - height).abs() < 1.0e-4);
    }
  }

  #[test]
  fn modern_mac_automatic_and_manual_rows_use_the_native_printer_grid() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="3"><font><sz val="10"/><name val="Arial"/></font><font><sz val="13"/><name val="Arial"/></font><font><sz val="18"/><name val="Arial"/></font></fonts>
      <cellStyleXfs count="1"><xf fontId="0"/></cellStyleXfs>
      <cellXfs count="6"><xf fontId="0" applyAlignment="1"><alignment vertical="bottom"/></xf><xf fontId="1" applyAlignment="1"><alignment vertical="bottom"/></xf><xf fontId="2" applyAlignment="1"><alignment vertical="bottom"/></xf>
      <xf fontId="0" applyAlignment="1"><alignment vertical="top"/></xf><xf fontId="1" applyAlignment="1"><alignment vertical="top"/></xf><xf fontId="2" applyAlignment="1"><alignment vertical="top"/></xf></cellXfs>
      <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#.to_vec()).unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    // Native 86% Letter controls realize 81% composed output scale. The
    // font owns automatic heights independently of ht caches; customHeight
    // selects the established Normal-font screen/printer conversion.
    for macintosh_excel in [false, true] {
      for (font_index, auto_pitch) in [(0, 9.96), (1, 12.96), (2, 17.28)] {
        for vertical_index in [0, 3] {
          for (cache, custom_height, expected) in [
            (None, false, auto_pitch),
            (Some(17), false, auto_pitch),
            (Some(30), false, auto_pitch),
            (Some(17), true, 13.32),
            (Some(30), true, 23.52),
          ] {
            let attributes = cache.map_or_else(String::new, |height| format!(r#" ht="{height}""#));
            let manual = if custom_height {
              r#" customHeight="1""#
            } else {
              ""
            };
            let style = font_index + vertical_index;
            let worksheet = x::Worksheet::from_bytes(format!(
              r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac">
              <sheetViews><sheetView workbookViewId="0"/></sheetViews>
              <sheetFormatPr defaultRowHeight="13" x14ac:dyDescent="0.15"/>
              <cols><col min="1" max="1" width="2.6640625" customWidth="1"/><col min="2" max="2" width="30" customWidth="1"/></cols>
              <sheetData><row r="2"{attributes}{manual}><c r="B2" s="{style}" t="inlineStr"><is><t>ROW2</t></is></c></row>
              <row r="3"{attributes}{manual}><c r="B3" s="{style}" t="inlineStr"><is><t>ROW3</t></is></c></row></sheetData></worksheet>"#
            ).as_bytes()).unwrap();
            let sheet = CalcSheet::from_worksheet(
              SheetIdentity {
                workbook_index: 0,
                name: "Rows".into(),
                state: None,
                active: true,
              },
              worksheet,
              SheetResourceCatalog::default(),
              &[],
              &styles,
              SpreadsheetProducerProfile {
                mso_document: true,
                macintosh_excel,
                excel_major_version: Some(15),
                ..Default::default()
              },
            );
            let pitch = sheet
              .geometry
              .fixed_output_row_range_height_pt(2, 2, 0.81, true);
            assert!(
              (pitch - expected).abs() < 0.001,
              "mac={macintosh_excel}, font={font_index}, vertical={vertical_index}, cache={cache:?}, manual={custom_height}: {pitch} != {expected}"
            );
          }
        }
      }
    }
  }

  #[test]
  fn custom_default_height_does_not_make_explicit_automatic_rows_manual() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="1"><font><sz val="10"/><name val="SimSun"/><scheme val="minor"/></font></fonts>
      <cellXfs count="3"><xf fontId="0"/><xf fontId="0" applyAlignment="1"><alignment wrapText="1"/></xf><xf fontId="0" applyAlignment="1"><alignment textRotation="45"/></xf></cellXfs></styleSheet>"#.to_vec()).unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    for default_height in [15.0, 20.0] {
      for cache in [30.0, 50.0] {
        let worksheet = x::Worksheet::from_bytes(
          format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetViews><sheetView workbookViewId="0"/></sheetViews>
          <sheetFormatPr defaultRowHeight="{default_height}" customHeight="1"/>
          <cols><col min="1" max="1" width="20" customWidth="1"/></cols><sheetData>
          <row r="1" ht="{cache}"><c r="A1" s="1" t="inlineStr"><is><t>Account
Number</t></is></c></row>
          <row r="2" ht="30" customHeight="1"><c r="A2" s="1" t="inlineStr"><is><t>Account
Number</t></is></c></row><row r="4" ht="{cache}"><c r="A4" s="2" t="inlineStr"><is><t>Method of Distribution</t></is></c></row></sheetData></worksheet>"#
          )
          .as_bytes(),
        )
        .unwrap();
        let sheet = CalcSheet::from_worksheet(
          SheetIdentity {
            workbook_index: 0,
            name: "Wrapped".into(),
            state: None,
            active: true,
          },
          worksheet,
          SheetResourceCatalog::default(),
          &[],
          &styles,
          SpreadsheetProducerProfile {
            mso_document: true,
            excel_major_version: Some(12),
            ..Default::default()
          },
        );
        assert_eq!(sheet.metrics.format.default_row_height, default_height);
        let default_print_height = sheet
          .metrics
          .custom_row_print_grid
          .unwrap()
          .print_manual_height_pt(default_height);
        assert!((sheet.row_height_pt(3) - default_print_height).abs() < 0.001);
        assert!((sheet.row_height_pt(1) - 24.72).abs() < 0.001);
        assert!((sheet.default_text_line_height_pt() - 12.36).abs() < 0.001);
        let manual_height = sheet
          .metrics
          .custom_row_print_grid
          .unwrap()
          .print_manual_height_pt(30.0);
        assert!((sheet.row_height_pt(2) - manual_height).abs() < 0.001);
        assert!(sheet.row_height_pt(2) > sheet.row_height_pt(1));
        // Office AutoFit: SimSun 10, 45 degrees, this text occupies 249
        // screen pixels, independently of either automatic height cache.
        let rotated_height = sheet
          .metrics
          .automatic_row_grid
          .unwrap()
          .print_height_from_screen_pixels(249.0);
        assert!((sheet.row_height_pt(4) - rotated_height).abs() < 0.001);
      }
    }
  }

  #[test]
  fn stacked_text_autofit_counts_character_slots_but_preserves_manual_rows() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="1"><font><sz val="11"/><name val="Calibri"/><family val="2"/></font></fonts>
      <cellXfs count="3"><xf fontId="0"/><xf fontId="0" applyAlignment="1"><alignment textRotation="255"/></xf>
      <xf fontId="0" applyAlignment="1"><alignment textRotation="255" horizontal="left" vertical="bottom" indent="2"/></xf></cellXfs></styleSheet>"#.to_vec()).unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("en-US"), None),
    )
    .unwrap();
    let worksheet = x::Worksheet::from_bytes(
      br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <sheetFormatPr defaultRowHeight="15"/><sheetData>
        <row r="1"><c r="A1" s="1" t="inlineStr"><is><t>A</t></is></c></row>
        <row r="2"><c r="A2" s="1" t="inlineStr"><is><t>A B</t></is></c></row>
        <row r="3" ht="30" customHeight="1"><c r="A3" s="1" t="inlineStr"><is><t>ABCDEFGHI</t></is></c></row>
        <row r="4"><c r="A4" s="2" t="inlineStr"><is><t>A</t></is></c></row>
        </sheetData></worksheet>"#,
    )
    .unwrap();
    let sheet = CalcSheet::from_worksheet(
      SheetIdentity {
        workbook_index: 0,
        name: "Stacked".into(),
        state: None,
        active: true,
      },
      worksheet,
      SheetResourceCatalog::default(),
      &[],
      &styles,
      SpreadsheetProducerProfile {
        mso_document: true,
        excel_major_version: Some(15),
        ..Default::default()
      },
    );
    let one_slot = sheet.row_height_pt(1);
    let three_slots = sheet.row_height_pt(2);
    assert!(three_slots > one_slot * 2.9, "{one_slot}, {three_slots}");
    assert!(three_slots < one_slot * 3.1, "{one_slot}, {three_slots}");
    assert!(sheet.row_height_pt(3) < three_slots);
    let indented = sheet.row_height_pt(4);
    assert!(one_slot < indented && indented < three_slots);
  }

  #[test]
  fn rotated_autofit_uses_screen_advances_and_font_dependent_insets() {
    use std::sync::Arc;
    // Native GDI + AutoFit controls, measured in 192dpi screen pixels.
    // Include proportional and synthesized-bold faces so natural outline
    // widths cannot accidentally replace the screen measurement.
    for (family, size, bold, ascent, descent, expected) in [
      (
        "SimSun",
        10.0,
        true,
        29.0,
        5.0,
        [199.0, 264.0, 310.0, 339.0],
      ),
      ("Arial", 10.0, true, 28.0, 7.0, [182.0, 240.0, 279.0, 303.0]),
      (
        "Book Antiqua",
        12.0,
        false,
        33.0,
        9.0,
        [205.0, 268.0, 311.0, 336.0],
      ),
    ] {
      let style = crate::model::TextStyle {
        font_family: Some(Arc::from(family)),
        font_size_pt: size,
        bold,
        ..Default::default()
      };
      let mut metrics = TextMetrics::new();
      for (angle, expected) in [30, 45, 60, 90].into_iter().zip(expected) {
        let actual = rotated_text_row_height_px(
          "Method of Distribution",
          &[],
          &style,
          AutomaticRowExtents {
            ascent_px: ascent,
            descent_px: descent,
            minimum_height_px: 0.0,
          },
          angle as f32,
          None,
          &mut metrics,
        )
        .unwrap();
        assert!(
          (actual - expected).abs() <= 2.0,
          "{family} {size} {angle}: {actual} vs {expected}"
        );
      }
    }
  }

  #[test]
  fn rotated_autofit_wraps_on_the_saved_height_before_measuring_the_longest_line() {
    let style = crate::model::TextStyle {
      font_family: Some("Arial".into()),
      font_size_pt: 6.,
      bold: true,
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    let font = AutomaticRowExtents {
      ascent_px: 16.,
      descent_px: 5.,
      minimum_height_px: 0.,
    };
    for (height, text, expected) in [
      (58.5, "Tolerance Analysis", 152.),
      (58.5, "Marketing Requirement Change", 105.),
      (96., "Marketing Requirement Change", 248.),
    ] {
      let measured =
        rotated_text_row_height_px(text, &[], &style, font, -90., Some(height), &mut metrics);
      assert_eq!(measured, Some(expected), "{text} at {height} pt");
    }
  }

  #[test]
  fn rotated_autofit_measures_calibri_ligatures_and_spaces_as_gdi_characters() {
    use std::sync::Arc;

    let style = crate::model::TextStyle {
      font_family: Some(Arc::from("Calibri")),
      font_size_pt: 11.0,
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    let height = rotated_text_row_height_px(
      "TextRotation = 45",
      &[],
      &style,
      AutomaticRowExtents {
        ascent_px: 30.0,
        descent_px: 8.0,
        minimum_height_px: 0.0,
      },
      45.0,
      None,
      &mut metrics,
    )
    .expect("Calibri GDI extent");
    assert!(height > 100.0, "{height}");
  }

  #[test]
  fn legacy_themed_rows_without_descent_recalculate_cached_heights() {
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="2"><font><sz val="10"/><name val="SimSun"/><scheme val="minor"/></font>
      <font><b/><sz val="14"/><name val="SimHei"/></font></fonts>
      <cellXfs count="2"><xf fontId="0"/><xf fontId="1" applyFont="1"/></cellXfs></styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    for cached_height in [21.75, 40.0] {
      let xml = format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
        xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac">
        <sheetViews><sheetView workbookViewId="0"/></sheetViews>
        <sheetFormatPr defaultRowHeight="15"/>
        <sheetData><row r="1" ht="{cached_height}"><c r="A1" s="1"/></row>
        <row r="2" ht="40" customHeight="1"><c r="A2" s="0"/></row>
        <row r="3"><c r="A3" s="0"/></row></sheetData></worksheet>"#
      );
      let worksheet = x::Worksheet::from_bytes(xml.as_bytes()).unwrap();
      let metrics = SheetMetrics::from_worksheet(
        &worksheet,
        &styles,
        SpreadsheetProducerProfile {
          mso_document: true,
          excel_major_version: Some(12),
          ..Default::default()
        },
      );
      let rows = worksheet_rows(&worksheet, &[], &styles, &metrics);
      let geometry = SheetGeometry::new(&metrics, &rows, None, None);
      for (row, expected) in [(1, 17.04), (2, 38.76), (3, 12.36)] {
        assert!(
          (geometry.row_height_pt(row) - expected).abs() < 1.0e-4,
          "row {row}: {}",
          geometry.row_height_pt(row)
        );
      }
    }
  }

  #[test]
  fn worksheet_row_and_default_height_keep_authored_point_values() {
    let worksheet = x::Worksheet {
      sheet_format_properties: Some(x::SheetFormatProperties {
        default_row_height: 12.75,
        ..Default::default()
      }),
      sheet_data: x::SheetData {
        row: vec![
          x::Row {
            row_index: Some(1),
            height: Some(20.1),
            custom_height: Some(true.into()),
            ..Default::default()
          },
          x::Row {
            row_index: Some(2),
            height: Some(18.0),
            custom_height: Some(true.into()),
            ..Default::default()
          },
        ],
      },
      ..Default::default()
    };
    let styles = StylesCatalog::default();

    let rows = worksheet_rows(&worksheet, &[], &styles, &SheetMetrics::default());
    let format = SheetFormatModel::from_sheet_format_properties(
      worksheet.sheet_format_properties.as_ref().unwrap(),
      true,
    );

    assert_eq!(format.default_row_height, 12.75);
    assert_eq!(rows[0].height, Some(20.1));
    assert_eq!(rows[1].height, Some(18.0));
  }

  #[test]
  fn explicit_font_automatic_row_applies_dy_descent_before_printer_truncation() {
    assert_eq!(
      automatic_explicit_font_row_height_from_natural(13.427_73, Some(0.25)),
      14.52
    );
  }

  #[test]
  fn excel16_quarter_descent_grid_excludes_drawing_and_other_descent_profiles() {
    let mut metrics = SheetMetrics {
      modern_excel_implicit_columns: true,
      ..SheetMetrics::default()
    };
    metrics.format.default_row_height = 12.36;
    metrics.format.dy_descent_pt = Some(0.25);

    apply_excel16_quarter_descent_row_printer_grid(&mut metrics, false);

    assert!((metrics.format.default_row_height - 12.48).abs() <= 1.0e-6);

    metrics.format.default_row_height = 12.36;
    apply_excel16_quarter_descent_row_printer_grid(&mut metrics, true);
    assert!((metrics.format.default_row_height - 12.36).abs() <= 1.0e-6);

    metrics.indexed_scatter_print_grid = true;
    apply_excel16_quarter_descent_row_printer_grid(&mut metrics, true);
    assert!((metrics.format.default_row_height - 12.48).abs() <= 1.0e-6);

    metrics.indexed_scatter_print_grid = false;
    metrics.format.default_row_height = 12.36;
    metrics.format.dy_descent_pt = Some(0.45);
    apply_excel16_quarter_descent_row_printer_grid(&mut metrics, false);
    assert!((metrics.format.default_row_height - 12.36).abs() <= 1.0e-6);

    metrics.format.dy_descent_pt = Some(0.25);
    metrics.format.custom_height = true;
    apply_excel16_quarter_descent_row_printer_grid(&mut metrics, false);
    assert!((metrics.format.default_row_height - 12.36).abs() <= 1.0e-6);
  }

  #[test]
  fn excel16_half_pixel_descent_profile_excludes_excel14_and_quarter_descent() {
    let excel16 = SpreadsheetProducerProfile {
      mso_document: true,
      excel_major_version: Some(16),
      ..SpreadsheetProducerProfile::default()
    };
    let mut format = SheetFormatModel {
      dy_descent_pt: Some(0.55),
      ..SheetFormatModel::default()
    };

    assert!(excel16_calibri_half_pixel_descent_row_profile(
      excel16, true, &format
    ));
    assert!(!excel16_calibri_half_pixel_descent_row_profile(
      SpreadsheetProducerProfile {
        excel_major_version: Some(14),
        ..excel16
      },
      true,
      &format
    ));

    format.dy_descent_pt = Some(0.25);
    assert!(!excel16_calibri_half_pixel_descent_row_profile(
      excel16, true, &format
    ));
    format.dy_descent_pt = Some(0.55);
    format.custom_height = true;
    assert!(!excel16_calibri_half_pixel_descent_row_profile(
      excel16, true, &format
    ));
  }
}
