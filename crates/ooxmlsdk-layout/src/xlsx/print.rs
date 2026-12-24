use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::{ControlFlow, RangeInclusive};
use std::sync::Arc;

use super::drawing::excel_unrotated_anchor_rect;
use super::import::ExcelImport;
use super::model::split_defined_name_ranges;
use super::page_settings::{CalcPageSettings, office_print_mul_div};
use super::pivot::{PivotPrintTitleField, pivot_print_address};
use super::styles::DefinedNameBuiltin;
use super::worksheet::{
  CalcCell, CalcRow, CalcSheet, CellAddress, CellRange, SheetType, XLSX_MAX_COLUMN, XLSX_MAX_ROW,
};
use crate::localization::OfficeStringCatalog;
use crate::model::{RgbColor, TextStyle};
use crate::text_metrics::TextMetrics;
use crate::units;
use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;
use ooxmlsdk_formula::DateSystem;
use ooxmlsdk_formula::calc::datetime::{date_from_serial_with_system, is_displayable_calendar_day};
use ooxmlsdk_formula::calc::number_format::{
  DateTimeFormatError, NumberFormatAtom, SpreadsheetNumerals, format_dbnum_general,
  format_elapsed_time_with_numerals, format_fixed_decimal_magnitude, format_general_number,
  fraction_layout, number_format_atoms, numeric_general_fallback,
  numeric_section_index as number_format_section_index, rounded_serial_time_picture,
  scientific_mantissa_and_exponent, selected_numeric_section,
  split_sections as split_number_format_sections,
};
use ooxmlsdk_formula::calc::numeric::round_to_decimal_places;
use ooxmlsdk_formula::calc::text::office_boolean_text;
const ZOOM_MIN: u32 = 10;
pub(super) const WORKSHEET_MINIMUM_LEADING_MARGIN_DOTS: i64 = 8;
const CALC_CELL_TEXT_MARGIN_PT: f32 = 4.0;
// LibreOffice sc/source/ui/view/printfun.cxx::ScPrintFunc::CalcZoom applies
// this interoperability adjustment for width-only fit-to-page output.
const LIBREOFFICE_FIT_TO_WIDTH_ZOOM_FACTOR: f32 = 0.98;
// LibreOffice sc/source/core/data/attarray.cxx::SC_VISATTR_STOP.
const SC_VISATTR_STOP: u32 = 84;

pub(super) fn fixed_output_content_scale(
  worksheet_scale_percent: u32,
  paper_scale_percent: u32,
) -> f32 {
  // Excel realizes the composed worksheet/paper scale as an integral
  // percentage before positioning the grid and selecting printer fonts.
  // Native Letter/A4 controls at eight zooms and five font sizes distinguish
  // this truncation from merely rounding the final font to a device dot.
  let percent = u64::from(worksheet_scale_percent) * u64::from(paper_scale_percent) / 100;
  percent as f32 / 100.0
}

#[derive(Clone, Debug)]
pub(crate) struct CalcPrintDocument<'a> {
  pub(crate) pages: Vec<CalcPrintPage<'a>>,
}

#[derive(Clone, Debug)]
pub(crate) struct CalcPrintPage<'a> {
  pub(crate) sheet: &'a CalcSheet,
  pub(crate) sheet_page_index: usize,
  pub(crate) starts_print_area_row: bool,
  pub(crate) has_explicit_print_area: bool,
  pub(crate) page_number: usize,
  pub(crate) total_pages: usize,
  /// Worksheet print zoom before the fixed-output paper transform.
  pub(crate) zoom: u32,
  pub(crate) paper_scale_percent: u32,
  pub(super) heading_size_pt: (f32, f32),
  pub(crate) page_settings: &'a CalcPageSettings,
  /// Margins retained from the preceding printed sheet's printer context.
  pub(crate) paper_mapping_settings: &'a CalcPageSettings,
  pub(crate) area: Option<CellRange>,
  pub(super) text_overflow_end_column: u32,
  pub(super) oblique_text_rows: Option<Arc<ObliqueTextRows>>,
  pub(crate) trailing_text_column: Option<u32>,
  pub(super) titles: PageTitles,
  pub(crate) cells: Vec<Arc<CalcPrintCell<'a>>>,
  pub(crate) repeated_row_cells: Vec<Arc<CalcPrintCell<'a>>>,
  pub(crate) repeated_column_cells: Vec<Arc<CalcPrintCell<'a>>>,
  pub(crate) repeated_corner_cells: Vec<Arc<CalcPrintCell<'a>>>,
  pub(crate) drawing_anchor_count: usize,
  pub(crate) chart_count: usize,
}

impl<'a> CalcPrintPage<'a> {
  pub(super) fn linked_picture_source(
    import: &'a ExcelImport,
    sheet: &'a CalcSheet,
    area: CellRange,
  ) -> Self {
    Self {
      sheet,
      sheet_page_index: 0,
      starts_print_area_row: true,
      has_explicit_print_area: true,
      page_number: 1,
      total_pages: 1,
      zoom: 100,
      paper_scale_percent: 100,
      heading_size_pt: (0.0, 0.0),
      page_settings: &sheet.page_settings,
      paper_mapping_settings: &sheet.page_settings,
      area: Some(area),
      text_overflow_end_column: 0,
      oblique_text_rows: None,
      trailing_text_column: None,
      titles: PageTitles::default(),
      cells: print_cells_for_area(
        import,
        sheet,
        area,
        &mut ConditionalFormatEvalCache::default(),
      ),
      repeated_row_cells: Vec::new(),
      repeated_column_cells: Vec::new(),
      repeated_corner_cells: Vec::new(),
      drawing_anchor_count: 0,
      chart_count: 0,
    }
  }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CalcPrintNamedRanges {
  pub(crate) resolved_print_areas: Vec<CellRange>,
  pub(crate) repeat_rows: Option<CellRange>,
  pub(crate) repeat_columns: Option<CellRange>,
}

#[derive(Clone, Debug)]
pub(crate) struct CalcPrintCell<'a> {
  pub(crate) address: CellAddress,
  pub(crate) pivot_title_field: Option<PivotPrintTitleField>,
  pub(crate) text: Cow<'a, str>,
  pub(crate) data_type: Option<x::CellValues>,
  pub(crate) style_index: Option<u32>,
  pub(crate) pivot_format_id: Option<u32>,
  pub(crate) rendered_text: String,
  pub(crate) rich_text_runs: &'a [super::workbook::SharedStringRun],
  pub(super) phonetics: Option<&'a super::phonetics::PhoneticText>,
  pub(crate) number_format_state: NumberFormatRenderState,
  pub(crate) number_format_color: Option<NumberFormatColor>,
  pub(crate) number_format_layout: Option<Vec<NumberFormatLayoutItem>>,
  pub(crate) formula: bool,
  pub(crate) icon_set: Option<CalcPrintIconSet>,
  pub(crate) data_bar: Option<CalcPrintDataBar>,
  pub(crate) color_scale_fill: Option<CalcPrintColorScaleFill>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NumberFormatColor {
  CellFont,
  Explicit(RgbColor),
}

impl CalcPrintCell<'_> {
  fn paint_only(address: CellAddress, style_index: Option<u32>) -> Self {
    Self {
      address,
      pivot_title_field: None,
      text: Cow::Borrowed(""),
      data_type: None,
      style_index,
      pivot_format_id: None,
      rendered_text: String::new(),
      rich_text_runs: &[],
      phonetics: None,
      number_format_state: NumberFormatRenderState::Raw,
      number_format_color: None,
      number_format_layout: None,
      formula: false,
      icon_set: None,
      data_bar: None,
      color_scale_fill: None,
    }
  }

  pub(crate) fn owns_cell_value(&self) -> bool {
    // A cached empty string or formula still owns its cell. A formatting
    // placeholder neither blocks overflow nor prevents a repeated item.
    !self.text.is_empty()
      || !self.rendered_text.is_empty()
      || self.formula
      || matches!(
        self.data_type,
        Some(x::CellValues::String | x::CellValues::SharedString | x::CellValues::InlineString)
      )
  }

  pub(super) fn retains_rich_text(&self, rendered_text: &str) -> bool {
    !self.rich_text_runs.is_empty()
      && self.number_format_layout.is_none()
      && rendered_text == self.text
  }

  pub(super) fn has_scan_value(&self) -> bool {
    !self.text.is_empty()
      || self.formula
      || self.data_type.is_some()
      || !self.rich_text_runs.is_empty()
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CalcPrintDataBar {
  pub(crate) start: f32,
  pub(crate) end: f32,
  pub(crate) axis: Option<f32>,
  pub(crate) color: RgbColor,
  pub(crate) border_color: Option<RgbColor>,
  pub(crate) axis_color: RgbColor,
  pub(crate) gradient: bool,
  pub(crate) show_value: bool,
  pub(crate) legacy: bool,
  pub(crate) direction: ooxmlsdk::schemas::x14::DataBarDirectionValues,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CalcPrintIconSet {
  pub(crate) icon: Option<(super::sheet_conditions::IconSetType, usize)>,
  pub(crate) show_value: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CalcPrintColorScaleFill {
  pub(crate) priority: i32,
  pub(crate) color: RgbColor,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NumberFormatRenderState {
  Raw,
  General,
  Text,
  Boolean,
  Error,
  Number,
  Percent,
  DateTime,
  ElapsedTime,
  InvalidDate,
  UnsupportedFormatCode,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum NumberFormatLayoutItem {
  Text(String),
  Reserve(char),
  Fill(char),
}

#[derive(Clone, Debug, Default)]
struct CalcPrintDrawingSummary {
  anchors: usize,
  charts: usize,
}

struct CalcPrintAreas {
  ranges: Vec<CellRange>,
  implicit_fit_range: Option<CellRange>,
  has_implicit_used_range: bool,
  text_overflow_end_column: u32,
}

type ObliqueTextRows = BTreeMap<u32, RangeInclusive<u32>>;

impl CalcPrintAreas {
  fn fit_ranges(&self) -> &[CellRange] {
    self
      .implicit_fit_range
      .as_ref()
      .map_or(self.ranges.as_slice(), std::slice::from_ref)
  }
}

impl<'a> CalcPrintDocument<'a> {
  pub(crate) fn from_import(import: &'a ExcelImport) -> Self {
    // This is the first ScPrintFunc-shaped owner. Full range, break, and page
    // count logic lands here; display only consumes the resulting print pages.
    let mut pages = Vec::new();
    let mut sheet_page_counts = Vec::new();
    let mut preflight_total_pages = 0;
    let mut text_metrics = TextMetrics::new();
    for sheet in import.sheets.iter().filter(|sheet| sheet.visible()) {
      let mut conditional_eval_cache = ConditionalFormatEvalCache::default();
      let mut prepared_cells = HashMap::new();
      let named_ranges = CalcPrintNamedRanges::from_import(import, sheet);
      let paper_scale_percent = if sheet.sheet_type == SheetType::Chartsheet {
        100
      } else {
        sheet.page_settings.fixed_output_paper_scale_percent()
      };
      let pagination_page_size = sheet
        .page_settings
        .worksheet_pagination_page_size_pt(paper_scale_percent);
      let page_column_capacity = fixed_zoom_column_capacity(
        sheet,
        pagination_page_size,
        sheet.page_settings.scale.max(ZOOM_MIN) as f32 / 100.,
      );
      let print_areas = print_areas_for_sheet(
        import,
        sheet,
        &named_ranges,
        page_column_capacity,
        &mut text_metrics,
      );
      let areas = &print_areas.ranges;
      let scale = print_scale_state(
        import,
        sheet,
        &print_areas,
        &named_ranges,
        &mut text_metrics,
      );
      let heading_size_pt = sheet.print_heading_size_pt(
        last_print_heading_row(areas, &named_ranges),
        fixed_output_content_scale(scale.zoom, paper_scale_percent),
      );
      let page_areas = page_areas_for_sheet(
        import,
        sheet,
        areas,
        &named_ranges,
        CalcPrintPageCanvas {
          zoom_percent: scale.zoom as f32,
          top_down: scale.top_down,
          page_size_pt: pagination_page_size,
        },
        &mut text_metrics,
      );
      let page_areas = printable_page_areas(
        import,
        sheet,
        page_areas,
        &named_ranges,
        print_areas.has_implicit_used_range,
        page_column_capacity,
        &mut text_metrics,
      );
      let preflight_page_count = scale.preflight.map_or(page_areas.len(), |canvas| {
        let preflight_areas = page_areas_for_sheet(
          import,
          sheet,
          areas,
          &named_ranges,
          canvas,
          &mut text_metrics,
        );
        printable_page_areas(
          import,
          sheet,
          preflight_areas,
          &named_ranges,
          print_areas.has_implicit_used_range,
          page_column_capacity,
          &mut text_metrics,
        )
        .len()
      });
      let first_sheet_page = pages.len();
      let oblique_text_rows = oblique_text_rows_by_print_area(import, sheet, areas, &page_areas);
      let implicit_column_ends = if print_areas.has_implicit_used_range {
        page_areas
          .iter()
          .filter_map(|(area, _)| area.map(|area| (area.start.col, area.end.col)))
          .collect::<HashMap<_, _>>()
      } else {
        HashMap::new()
      };
      let mut first_value_rows = None;
      for (sheet_page_index, (area, drawing_summary)) in page_areas.into_iter().enumerate() {
        let oblique_rows = area.and_then(|area| {
          oblique_text_rows
            .iter()
            .find(|(range, _)| range.contains(area.start) && range.contains(area.end))
            .map(|(_, rows)| rows)
        });
        let starts_print_area_row = area.is_some_and(|page_area| {
          areas.iter().any(|print_area| {
            print_area.contains(page_area.start) && page_area.start.row == print_area.start.row
          })
        });
        let (cells, trailing_text_column) = area
          .map(|area| {
            let mut scan_area = page_cell_scan_area(with_trailing_pivot_border_row(sheet, area));
            if let Some(rows) = oblique_rows {
              for (_, columns) in rows.range(area.start.row..=area.end.row) {
                scan_area.end.col = scan_area.end.col.max(*columns.end());
              }
            }
            if print_areas.has_implicit_used_range && area.start.col > 1 {
              let zoom = fixed_output_content_scale(scale.zoom, paper_scale_percent);
              let width_pt = sheet.page_settings.page_size_pt().0;
              let last_column = print_areas.ranges[0].end.col;
              // Include the cells across the paper edge for the continuation
              // text scan. Their paint still uses the logical print rectangle.
              while scan_area.end.col < last_column
                && sheet.fixed_output_column_range_width_pt(area.start.col, scan_area.end.col, zoom)
                  < width_pt
              {
                scan_area.end.col += 1;
              }
            }
            let mut cells = print_cells_for_area_with_cache(
              import,
              sheet,
              scan_area,
              &mut conditional_eval_cache,
              &mut prepared_cells,
            );
            append_pivot_item_print_titles(
              import,
              sheet,
              area,
              &mut cells,
              &mut conditional_eval_cache,
              &mut prepared_cells,
            );
            let next_column_end = if starts_print_area_row {
              None
            } else {
              implicit_column_ends.get(&(area.end.col + 1)).copied()
            };
            let trailing_text_column = first_trailing_print_text_column(
              sheet,
              area,
              &cells,
              &mut first_value_rows,
              next_column_end,
            );
            if let Some(col) = trailing_text_column
              && col > scan_area.end.col
            {
              let trailing_area = CellRange::new(
                CellAddress { col, ..area.start },
                CellAddress { col, ..area.end },
              );
              let mut trailing_cells = print_cells_for_area_with_cache(
                import,
                sheet,
                trailing_area,
                &mut conditional_eval_cache,
                &mut prepared_cells,
              );
              trailing_cells.retain(|cell| trailing_area.contains(cell.address));
              cells = merge_print_cells_by_scan_order(cells, trailing_cells);
            }
            (cells, trailing_text_column)
          })
          .unwrap_or_default();
        let titles = named_ranges.titles_for_page(area);
        let repeated_row_cells = titles
          .rows
          .map(|area| {
            // A repeated title can start outside the printed columns
            // and spill into them, just as it does on the first page.
            print_cells_for_area_with_cache(
              import,
              sheet,
              page_cell_scan_area(area),
              &mut conditional_eval_cache,
              &mut prepared_cells,
            )
          })
          .unwrap_or_default();
        let repeated_column_cells = titles
          .columns
          .map(|area| {
            print_cells_for_area_with_cache(
              import,
              sheet,
              area,
              &mut conditional_eval_cache,
              &mut prepared_cells,
            )
          })
          .unwrap_or_default();
        let repeated_corner_cells = titles
          .corner()
          .map(|area| {
            print_cells_for_area_with_cache(
              import,
              sheet,
              area,
              &mut conditional_eval_cache,
              &mut prepared_cells,
            )
          })
          .unwrap_or_default();
        pages.push(CalcPrintPage {
          sheet,
          sheet_page_index,
          starts_print_area_row,
          has_explicit_print_area: !named_ranges.resolved_print_areas.is_empty(),
          page_number: 0,
          total_pages: 0,
          zoom: scale.zoom,
          paper_scale_percent,
          heading_size_pt,
          page_settings: &sheet.page_settings,
          paper_mapping_settings: &sheet.page_settings,
          titles,
          area,
          text_overflow_end_column: print_areas.text_overflow_end_column,
          oblique_text_rows: oblique_rows.cloned(),
          trailing_text_column,
          cells,
          repeated_row_cells,
          repeated_column_cells,
          repeated_corner_cells,
          drawing_anchor_count: drawing_summary.anchors,
          chart_count: drawing_summary.charts,
        });
      }
      preflight_total_pages += preflight_page_count;
      sheet_page_counts.push((first_sheet_page..pages.len(), preflight_page_count));
    }
    // Excel preflights width/height-fit sheets on their requested paper, then
    // realizes the output printer canvas. &N replaces only the current
    // sheet's preliminary count; it does not accumulate prior replacements.
    // Native paper/margin controls distinguish both the fit boundary and this
    // per-sheet substitution when several sheets change their page count.
    assign_paper_mapping_settings(&mut pages);
    finalize_workbook_pages(&mut pages, sheet_page_counts, preflight_total_pages);
    Self { pages }
  }
}

fn oblique_text_rows_by_print_area(
  import: &ExcelImport,
  sheet: &CalcSheet,
  areas: &[CellRange],
  pages: &[(Option<CellRange>, CalcPrintDrawingSummary)],
) -> Vec<(CellRange, Arc<ObliqueTextRows>)> {
  if pages.len() < 2 {
    return Vec::new();
  }
  let oblique_styles: HashSet<u32> = import
    .styles
    .cell_xfs
    .iter()
    .enumerate()
    .filter(|(_, format)| {
      format.apply_alignment
        && format
          .alignment
          .is_some_and(|alignment| alignment.has_oblique_rotation())
    })
    .map(|(index, _)| index as u32)
    .collect();
  if oblique_styles.is_empty() {
    return Vec::new();
  }
  areas
    .iter()
    .copied()
    .filter(|&area| {
      pages.iter().filter_map(|(page, _)| *page).any(|page| {
        area.contains(page.start)
          && area.contains(page.end)
          && (page.start.col > area.start.col || page.end.col < area.end.col)
      })
    })
    .filter_map(|area| {
      let mut rows = ObliqueTextRows::new();
      visit_physical_print_cells(sheet, area, |_, address, row, cell| {
        if area.contains(address)
          && !row.hidden
          && oblique_styles.contains(&cell.style_index.unwrap_or_default())
          && cell.has_value()
          && !column_hidden(sheet, address.col)
        {
          rows
            .entry(address.row)
            .and_modify(|columns| {
              *columns = address.col.min(*columns.start())..=address.col.max(*columns.end());
            })
            .or_insert(address.col..=address.col);
        }
      });
      (!rows.is_empty()).then(|| (area, Arc::new(rows)))
    })
    .collect()
}

fn assign_paper_mapping_settings(pages: &mut [CalcPrintPage<'_>]) {
  let mut previous = None;
  for sheet_pages in pages.chunk_by_mut(|a, b| std::ptr::eq(a.sheet, b.sheet)) {
    let page = &sheet_pages[0];
    let worksheet = page.sheet.sheet_type == SheetType::Worksheet;
    let worksheet_mapping = worksheet && page.paper_scale_percent < 100;
    let landscape_chart_mapping = page.sheet.sheet_type == SheetType::Chartsheet
      && page.page_settings.orientation == Some(x::OrientationValues::Landscape)
      && page.page_settings.printer_default_paper_scale_percent() < 100;
    let worksheet_history_zoom = if worksheet_mapping {
      Some(page.zoom)
    } else if worksheet {
      page.page_settings.fitted_paper_history_zoom()
    } else {
      None
    };
    let previous = previous.replace((page.page_settings, worksheet_history_zoom));
    if !worksheet_mapping && !landscape_chart_mapping {
      continue;
    }
    // Landscape chart sheets reuse the preceding paper body at authored 100%
    // and after fit-to-page output. A manual zoom creates a separate canvas.
    // Excel has already initialized the active tab's printer. Its stored
    // DPI does not force another reset. Screen output handles the active
    // tab separately when choosing the body origin.
    let settings = previous
      .filter(|(settings, zoom)| {
        (if landscape_chart_mapping {
          settings.fit_to_page || settings.scale == 100
        } else {
          *zoom == Some(page.zoom)
            && (page.sheet.active || !page.page_settings.has_custom_print_dpi)
        }) && settings.requested_page_size_pt() == page.page_settings.requested_page_size_pt()
      })
      .map_or(page.page_settings, |(settings, _)| settings);
    for page in sheet_pages {
      page.paper_mapping_settings = settings;
    }
  }
}

fn finalize_workbook_pages(
  pages: &mut Vec<CalcPrintPage<'_>>,
  sheet_page_counts: Vec<(std::ops::Range<usize>, usize)>,
  preflight_total_pages: usize,
) {
  for (range, preflight_page_count) in sheet_page_counts {
    let total_pages = preflight_total_pages - preflight_page_count + range.len();
    // The per-sheet total also limits the workbook export. A previous
    // sheet may have consumed more pages than its preflight estimate.
    // Excel starts the next sheet even then, clamping its first number
    // to the new total, and stops on the page that reaches that total.
    for index in range {
      let page = &mut pages[index];
      page.total_pages = total_pages;
      page.page_number = (index + 1).min(total_pages);
      if page.page_number == total_pages {
        pages.truncate(index + 1);
        return;
      }
    }
  }
}

fn printable_page_areas(
  import: &ExcelImport,
  sheet: &CalcSheet,
  page_areas: Vec<Option<CellRange>>,
  named_ranges: &CalcPrintNamedRanges,
  has_implicit_used_range: bool,
  page_column_capacity: f32,
  text_metrics: &mut TextMetrics,
) -> Vec<(Option<CellRange>, CalcPrintDrawingSummary)> {
  let mut pages = page_areas
    .into_iter()
    .map(|area| {
      let drawing_summary = drawing_summary_for_area(import, sheet, area);
      (area, drawing_summary)
    })
    .collect::<Vec<_>>();
  if !named_ranges.resolved_print_areas.is_empty() {
    return pages;
  }

  // Only the trailing empty suffix of an implicit print range is skipped.
  // A drawing or repeated title can keep that suffix printable.
  while pages.last().is_some_and(|(area, drawings)| {
    let titles = named_ranges.titles_for_page(*area);
    drawings.anchors == 0
      && drawings.charts == 0
      && area.is_some_and(|area| {
        print_area_is_empty(
          import,
          sheet,
          area,
          has_implicit_used_range,
          page_column_capacity,
          text_metrics,
        )
      })
      && [titles.rows, titles.columns, titles.corner()]
        .into_iter()
        .flatten()
        .all(|titles| {
          print_area_is_empty(
            import,
            sheet,
            titles,
            has_implicit_used_range,
            page_column_capacity,
            text_metrics,
          )
        })
  }) {
    pages.pop();
  }
  pages
}

fn page_cell_scan_area(area: CellRange) -> CellRange {
  // A string can start several columns before this horizontal page and still
  // overflow into it. The Strict CGM-picture workbook's I13 text continues on
  // its second page. Retain preceding cells as overflow/occupancy context;
  // display culls their text against the page and paints no cell bodies.
  // Calc's FillInfo builds ScCellInfo through nCol2 + 1 so the logical page
  // can resolve occupied neighbours and text overflowing back from the first
  // following column. ScOutputData still owns paint only through mnX2; display
  // keeps the extra column as scan context rather than ordinary page content.
  CellRange::new(
    CellAddress {
      col: 1,
      row: area.start.row,
    },
    CellAddress {
      col: area.end.col.saturating_add(1).min(XLSX_MAX_COLUMN),
      row: area.end.row,
    },
  )
}

fn first_trailing_print_text_column(
  sheet: &CalcSheet,
  area: CellRange,
  cells: &[Arc<CalcPrintCell<'_>>],
  first_value_rows: &mut Option<BTreeMap<u32, u32>>,
  next_column_end: Option<u32>,
) -> Option<u32> {
  if area.end.col >= XLSX_MAX_COLUMN
    || cells
      .iter()
      .any(|cell| area.contains(cell.address) && cell.has_scan_value())
  {
    return None;
  }
  let next = area.end.col + 1;
  // Excel can write one clipped text column on a page whose body has no
  // values. The search reaches past empty columns and remembers earlier
  // rows when a vertical break splits the band. Only cells in this page's
  // own rows are drawn. Hidden values still bound the trailing column search.
  let first_rows = first_value_rows.get_or_insert_with(|| {
    let mut rows = BTreeMap::new();
    for (row_position, row) in sheet.rows.iter().enumerate() {
      let row_index = row.row_index.unwrap_or(row_position as u32 + 1);
      for (cell_position, cell) in row.cells.iter().enumerate() {
        if !cell.has_value() {
          continue;
        }
        let address = cell.address().unwrap_or(CellAddress {
          col: cell_position as u32 + 1,
          row: row_index,
        });
        if let Some(address) = pivot_print_address(sheet, address) {
          let first_row = rows.entry(address.col).or_insert(address.row);
          *first_row = (*first_row).min(address.row);
        }
      }
    }
    rows
  });
  let column = first_rows
    .range(next..=XLSX_MAX_COLUMN)
    .find_map(|(&column, &row)| (row <= area.end.row).then_some(column))?;
  // When the neighboring horizontal band starts with values in the first
  // printed row, that band owns its text on the later vertical slices as
  // well. This also holds when only a later column supplies the first row.
  if next_column_end
    .is_some_and(|end| column <= end && first_rows.range(next..=end).any(|(_, &row)| row == 1))
  {
    return None;
  }
  (!hidden_print_body_has_values(sheet, area)).then_some(column)
}

fn hidden_print_body_has_values(sheet: &CalcSheet, area: CellRange) -> bool {
  let has_hidden_columns = sheet
    .metrics
    .columns
    .iter()
    .any(|column| column.hidden && column.first <= area.end.col && column.last >= area.start.col);
  let body = sheet.range_rect(area);
  sheet
    .rows_intersecting_print_area(area)
    .filter(|(_, row)| row.hidden || has_hidden_columns)
    .any(|(row_index, row)| {
      row.cells.iter().enumerate().any(|(cell_position, cell)| {
        if !cell.has_value() {
          return false;
        }
        let address = cell.address().unwrap_or(CellAddress {
          col: cell_position as u32 + 1,
          row: row_index,
        });
        let hidden_column = column_hidden(sheet, address.col);
        if !(row.hidden || hidden_column) {
          return false;
        }
        let Some(print_address) = pivot_print_address(sheet, address) else {
          return false;
        };
        if !area.contains(print_address) {
          return false;
        }
        // The column search counts hidden values within the body, beyond
        // the leading edge. Hidden rows coinciding with the top or bottom
        // of the printed row band have already collapsed out of that band.
        let rect = sheet.cell_rect_with_merge(print_address, false);
        let device_extent = units::quantize_points_to_office_print_grid;
        (!hidden_column || device_extent(rect.x_pt - body.x_pt) > 0.0)
          && (!row.hidden || {
            let above = rect.y_pt - body.y_pt;
            // Prefix sums can leave a subpixel residual on a collapsed row.
            device_extent(above) > 0.0 && device_extent(body.height_pt - above) > 0.0
          })
      })
    })
}

fn with_trailing_pivot_border_row(sheet: &CalcSheet, mut area: CellRange) -> CellRange {
  let next_row = area.end.row + 1;
  // A named PivotTable stripe can begin on the next page while its top
  // border crosses the current page edge. Keep that row as border context.
  if next_row <= XLSX_MAX_ROW
    && sheet.resources.pivot_tables.tables.iter().any(|pivot| {
      let range = super::pivot::pivot_render_geometry(pivot).whole_range;
      pivot.style_name.is_some() && range.intersects(area) && range.end.row >= next_row
    })
  {
    area.end.row = next_row;
  }
  area
}

#[derive(Clone, Copy, Debug)]
struct CalcPrintScaleState {
  zoom: u32,
  top_down: bool,
  preflight: Option<CalcPrintPageCanvas>,
}

#[derive(Clone, Copy, Debug)]
struct CalcPrintPageCanvas {
  zoom_percent: f32,
  top_down: bool,
  page_size_pt: (f32, f32),
}

fn print_scale_state(
  import: &ExcelImport,
  sheet: &CalcSheet,
  areas: &CalcPrintAreas,
  named_ranges: &CalcPrintNamedRanges,
  text_metrics: &mut TextMetrics,
) -> CalcPrintScaleState {
  if sheet.sheet_type == SheetType::Chartsheet {
    // A chartsheet's absolute anchors are already physical point sizes.
    // Office keeps both dimensions when paper, margins or orientation change.
    return CalcPrintScaleState {
      zoom: 100,
      top_down: true,
      preflight: None,
    };
  }
  let (fit_to_width, fit_to_height) = fit_page_limits(sheet);
  let mut zoom = sheet.page_settings.scale;
  let top_down = matches!(
    sheet.page_settings.page_order,
    Some(x::PageOrderValues::DownThenOver) | None
  );
  let mut preflight = None;

  if fit_to_width > 0 || fit_to_height > 0 {
    zoom = fit_zoom_to_pages(
      import,
      sheet,
      areas,
      named_ranges,
      (fit_to_width, fit_to_height),
      sheet.page_settings.page_size_pt(),
      text_metrics,
    );
    let requested_page_size = sheet.page_settings.requested_page_size_pt();
    if requested_page_size != sheet.page_settings.page_size_pt() {
      preflight = Some(CalcPrintPageCanvas {
        zoom_percent: fit_zoom_to_pages(
          import,
          sheet,
          areas,
          named_ranges,
          (fit_to_width, fit_to_height),
          requested_page_size,
          text_metrics,
        ) as f32,
        top_down,
        page_size_pt: requested_page_size,
      });
    }
    // ECMA-376 pageSetup says fitToWidth/fitToHeight override scale. Keep the
    // metric-derived fit zoom even when it happens to equal the serialized
    // scale; equality does not switch the worksheet back to 100 percent.
    // A sheet that already fits horizontally at 100% keeps its natural
    // size when the vertical page count is unlimited.
    if zoom < 100
      && fit_to_width > 0
      && fit_to_height == 0
      && actual_row_page_count(
        import,
        sheet,
        &areas.ranges,
        named_ranges,
        zoom,
        text_metrics,
      ) > 1
    {
      let adjusted_zoom = ((zoom as f32) * LIBREOFFICE_FIT_TO_WIDTH_ZOOM_FACTOR)
        .floor()
        .max(ZOOM_MIN as f32) as u32;
      if adjusted_zoom < zoom
        && actual_row_page_count(
          import,
          sheet,
          &areas.ranges,
          named_ranges,
          adjusted_zoom,
          text_metrics,
        ) < actual_row_page_count(
          import,
          sheet,
          &areas.ranges,
          named_ranges,
          zoom,
          text_metrics,
        )
      {
        zoom = adjusted_zoom;
      }
    }
  } else if sheet.page_settings.scale > 0 {
    zoom = sheet.page_settings.scale.max(ZOOM_MIN);
  }
  CalcPrintScaleState {
    zoom,
    top_down,
    preflight,
  }
}

fn actual_row_page_count(
  import: &ExcelImport,
  sheet: &CalcSheet,
  areas: &[CellRange],
  named_ranges: &CalcPrintNamedRanges,
  zoom: u32,
  text_metrics: &mut TextMetrics,
) -> usize {
  let heading_height = sheet.print_heading_size_pt(1, zoom as f32 * 0.01).1;
  areas
    .iter()
    .map(|area| {
      split_range_by_page_metrics(
        import,
        sheet,
        *area,
        PageMetricSplit {
          breaks: &sheet.metrics.row_breaks,
          by_row: true,
          repeat: named_ranges.repeat_rows,
          heading_extent_pt: heading_height,
          zoom_percent: zoom as f32,
          page_size_pt: sheet.page_settings.page_size_pt(),
          text_metrics,
        },
      )
      .ranges
      .len()
    })
    .sum::<usize>()
    .max(1)
}

fn fit_page_limits(sheet: &CalcSheet) -> (usize, usize) {
  // The mode in sheetPr/pageSetUpPr activates the width and height operands.
  // In fixed zoom mode, pageSetup can still carry inactive fit settings.
  if !fit_to_page_enabled(sheet) {
    return (0, 0);
  }
  match (
    sheet.page_settings.fit_to_width,
    sheet.page_settings.fit_to_height,
  ) {
    // Preserve width-only fit when both imported operands are zero.
    (0, 0) => (1, 0),
    (width, height) => (width as usize, height as usize),
  }
}

fn fit_zoom_to_pages(
  import: &ExcelImport,
  sheet: &CalcSheet,
  areas: &CalcPrintAreas,
  named_ranges: &CalcPrintNamedRanges,
  (page_columns, page_rows): (usize, usize),
  page_size_pt: (f32, f32),
  text_metrics: &mut TextMetrics,
) -> u32 {
  let content = print_content_size_for_page(&sheet.page_settings, page_size_pt);
  let repeat_width = named_ranges
    .repeat_columns
    .map(|range| sheet.range_rect(range).width_pt)
    .unwrap_or(0.0);
  let page_width = (content.0 - repeat_width).max(1.0);
  let page_height = print_row_capacity_pt(&sheet.page_settings, page_size_pt.1);
  let last_heading_row = last_print_heading_row(&areas.ranges, named_ranges);
  let fit_axis =
    |fit_area: CellRange, by_row: bool, page_count: usize, text_metrics: &mut TextMetrics| {
      // Office chooses the largest whole percentage that fits the realized
      // printer grid. Its vertical fit estimate reserves the scaled title
      // height on every trial page. The final slices prepend titles only
      // when they precede the body of that page.
      let (mut low, mut high) = (ZOOM_MIN, 100u32);
      while low < high {
        let candidate = (low + high).div_ceil(2);
        let scale = candidate as f32 * 0.01;
        let (heading_width, heading_height) = sheet.print_heading_size_pt(last_heading_row, scale);
        let heading_extent_pt = if by_row {
          heading_height
            + named_ranges.repeat_rows.map_or(0.0, |rows| {
              sheet.pagination_row_range_height_pt(rows, scale)
            })
        } else {
          heading_width
        };
        let slices = split_range_by_page_metrics(
          import,
          sheet,
          fit_area,
          PageMetricSplit {
            breaks: &[],
            by_row,
            repeat: (!by_row).then_some(named_ranges.repeat_columns).flatten(),
            heading_extent_pt,
            zoom_percent: candidate as f32,
            page_size_pt,
            text_metrics: &mut *text_metrics,
          },
        );
        if slices.ranges.len() <= page_count && (by_row || !slices.oversized_item) {
          low = candidate;
        } else {
          high = candidate - 1;
        }
      }
      low
    };
  // The most restrictive authored print area determines the shared zoom.
  let print_headings = sheet.page_settings.print_headings;
  let measure_columns = sheet.uses_printer_column_pagination() || print_headings;
  let fit_multiple_printer_columns =
    page_columns > 1 && sheet.uses_printer_column_pagination() && !print_headings;
  areas
    .fit_ranges()
    .iter()
    .copied()
    .map(|fit_area| {
      let area_rect = sheet.range_rect(fit_area);
      let width_zoom = if fit_multiple_printer_columns {
        fitted_printer_column_zoom(
          sheet,
          fit_area,
          page_columns,
          page_size_pt.0,
          named_ranges.repeat_columns,
        )
      } else if page_columns > 0 && measure_columns {
        fit_axis(fit_area, false, page_columns, text_metrics)
      } else if page_columns > 0 && area_rect.width_pt > 0.0 {
        (page_width * page_columns as f32 * 100.0 / area_rect.width_pt).floor() as u32
      } else {
        100
      };
      let height_zoom = if page_rows > 0 && (print_headings || named_ranges.repeat_rows.is_some()) {
        fit_axis(fit_area, true, page_rows, text_metrics)
      } else if page_rows > 0 && area_rect.height_pt > 0.0 {
        (page_height * page_rows as f32 * 100.0 / area_rect.height_pt).floor() as u32
      } else {
        100
      };
      let zoom = width_zoom.min(height_zoom).clamp(ZOOM_MIN, 100);
      // The full-size estimate can round down at each row when scaled
      // as a single rectangle. A one-page fit must also hold after
      // realizing each row independently on the printer grid.
      if page_rows == 1
        && zoom > ZOOM_MIN
        && !print_headings
        && named_ranges.repeat_rows.is_none()
        && sheet.pagination_row_range_height_pt(fit_area, zoom as f32 * 0.01) > page_height
      {
        zoom.min(fit_axis(fit_area, true, 1, text_metrics))
      } else {
        zoom
      }
    })
    .min()
    .unwrap_or(100)
}

fn fitted_printer_column_zoom(
  sheet: &CalcSheet,
  area: CellRange,
  page_count: usize,
  page_width_pt: f32,
  repeat_columns: Option<CellRange>,
) -> u32 {
  let settings = &sheet.page_settings;
  let minimum_margin =
    WORKSHEET_MINIMUM_LEADING_MARGIN_DOTS as f64 / f64::from(units::OFFICE_FIXED_OUTPUT_DPI);
  let (mut left, mut right) = (settings.margin_left_in, settings.margin_right_in);
  if sheet.right_to_left() {
    right = right.max(minimum_margin);
  } else {
    left = left.max(minimum_margin);
  }
  let capacity = printer_axis_capacity_dots(page_width_pt, left, right);
  let page_count = page_count.min((area.end.col - area.start.col + 1) as usize) as i64;
  let allowed = capacity * page_count;
  let dots_per_point = units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH;
  let mut zoom = 100;
  loop {
    // The fit estimate charges the repeated band once per requested
    // page, even when those columns are inside the print area. Actual
    // page breaks only prepend it to continuation slices.
    let column_dots = |column| {
      (sheet.printer_column_width_at_zoom_pt(column, zoom as f32) * dots_per_point).round() as i64
    };
    let title = repeat_columns.map_or(0, |range| {
      (range.start.col..=range.end.col)
        .map(column_dots)
        .sum::<i64>()
    });
    let mut total = title * page_count;
    let (mut used, mut waste, mut breaks) = (0, 0, 0);
    for column in area.start.col..=area.end.col {
      let width = column_dots(column);
      total += width;
      if used + width >= capacity {
        waste += capacity - used;
        breaks += 1;
        used = 0;
      }
      used += width;
    }
    if total + waste <= allowed || zoom == ZOOM_MIN {
      return zoom;
    }
    // Excel's fit measurement starts at 100% and includes unused space at
    // column breaks. It estimates the next scale with the average unused
    // space for each requested break, then measures the scaled grid again.
    let estimated = total + (waste / breaks.max(1)) * (page_count - 1);
    zoom = office_print_mul_div(allowed, i64::from(zoom), estimated.max(1))
      .clamp(i64::from(ZOOM_MIN), i64::from(zoom - 1)) as u32;
  }
}

fn fit_scale_area(
  import: &ExcelImport,
  sheet: &CalcSheet,
  mut range: CellRange,
  text_overflow_end: u32,
) -> CellRange {
  // A chart-area shadow contributes to the fit range. Series and legend
  // effects stay inside the drawing's frame.
  for drawing in &sheet.resources.drawings {
    for anchor in drawing
      .anchors
      .iter()
      .filter(|anchor| anchor.prints_with_sheet())
    {
      let bounds = match anchor.object.kind {
        super::drawing::DrawingObjectKind::GraphicFrame => {
          drawing_effect_cell_range(import, sheet, drawing, anchor)
        }
        super::drawing::DrawingObjectKind::Picture
        | super::drawing::DrawingObjectKind::ListBox(_) => {
          drawing_anchor_cell_range(sheet, drawing, anchor, 0.0)
        }
        _ => None,
      };
      if let Some(bounds) = bounds {
        range = range.union_address(bounds.end);
      }
    }
  }
  let mut range = extend_print_area_for_merges(sheet, range);
  // Excel's fitted implicit range includes every cell reached by overflowing
  // text. The fit and the page breaks use the same measured overflow.
  range.end.col = range.end.col.max(text_overflow_end);
  range
}

#[cfg(test)]
fn print_content_size_pt(page_settings: &CalcPageSettings) -> (f32, f32) {
  print_content_size_for_page(page_settings, page_settings.page_size_pt())
}

fn print_content_size_for_page(
  page_settings: &CalcPageSettings,
  (mut width, mut height): (f32, f32),
) -> (f32, f32) {
  width -= (page_settings.margin_left_in + page_settings.margin_right_in) as f32
    * crate::units::POINTS_PER_INCH;
  height -= (page_settings.margin_top_in + page_settings.margin_bottom_in) as f32
    * crate::units::POINTS_PER_INCH;
  // ECMA-376 Part 1 §18.3.1.62 defines top/bottom as page margins and
  // header/footer as positions within those margins. LibreOffice's OOXML
  // PageSettingsConverter makes the same ownership explicit: with a header,
  // Calc TopMargin is the OOXML header margin and HeaderHeight is
  // top - header, so ScPrintFunc::GetDocPageSize subtracts exactly `top`.
  // Footer geometry is symmetric. Scaling changes worksheet content, not
  // these physical margins; subtracting header/footer again shrinks the body.
  (width.max(1.0), height.max(1.0))
}

fn print_row_capacity_pt(page_settings: &CalcPageSettings, page_height_pt: f32) -> f32 {
  // Excel's fixed-output row page breaks reserve eight 600dpi dots inside
  // the physical margins. Original/mixed-font and uniform-row Office controls
  // at 50/100/200% keep this physical allowance unchanged; print/screen PDF
  // quality also has no effect. Each margin is truncated on the device grid
  // before subtraction: 0.740 and 0.739 inches distinguish that boundary.
  printer_axis_capacity_pt(
    page_height_pt,
    page_settings.margin_top_in,
    page_settings.margin_bottom_in,
  )
}

fn printer_axis_capacity_pt(
  page_extent_pt: f32,
  leading_margin_in: f64,
  trailing_margin_in: f64,
) -> f32 {
  let dots = printer_axis_capacity_dots(page_extent_pt, leading_margin_in, trailing_margin_in);
  (dots as f64 * f64::from(units::POINTS_PER_INCH) / f64::from(units::OFFICE_FIXED_OUTPUT_DPI))
    .max(1.0) as f32
}

fn printer_axis_capacity_dots(
  page_extent_pt: f32,
  leading_margin_in: f64,
  trailing_margin_in: f64,
) -> i64 {
  let dpi = f64::from(crate::units::OFFICE_FIXED_OUTPUT_DPI);
  let points_per_inch = f64::from(crate::units::POINTS_PER_INCH);
  let page_dots = (f64::from(page_extent_pt) * dpi / points_per_inch).round();
  let leading_dots = (leading_margin_in * dpi).floor();
  let trailing_dots = (trailing_margin_in * dpi).floor();
  (page_dots - leading_dots - trailing_dots - 8.0).clamp(1.0, f64::from(i32::MAX)) as i64
}

fn drawing_summary_for_area(
  import: &ExcelImport,
  sheet: &CalcSheet,
  area: Option<CellRange>,
) -> CalcPrintDrawingSummary {
  let mut summary = CalcPrintDrawingSummary::default();
  for drawing in &sheet.resources.drawings {
    for anchor in &drawing.anchors {
      if !anchor.prints_with_sheet() {
        continue;
      }
      let stroke_outset_pt = if area.is_some() {
        super::display::worksheet_pie_3d_frame_outset_pt(import, drawing, anchor)
      } else {
        0.0
      };
      if !anchor_intersects_area(sheet, drawing, anchor, area, stroke_outset_pt) {
        continue;
      }
      summary.anchors += 1;
      if anchor.object.kind == super::drawing::DrawingObjectKind::GraphicFrame {
        summary.charts += 1;
      }
    }
  }
  // Print extent and page occupancy follow the same visibility as paint.
  for shape in sheet
    .resources
    .object_resources
    .vml_drawings
    .iter()
    .flat_map(|drawing| drawing.shapes.iter())
  {
    if !sheet.vml_shape_prints_with_sheet(shape) || !vml_shape_intersects_area(sheet, shape, area) {
      continue;
    }
    summary.anchors += 1;
  }
  summary
}

fn anchor_belongs_to_area(
  marker: Option<&super::drawing::DrawingMarkerModel>,
  area: Option<CellRange>,
) -> bool {
  match (marker, area) {
    (_, None) => true,
    (None, Some(_)) => false,
    (Some(marker), Some(area)) => {
      let col = u32::try_from(marker.column)
        .ok()
        .and_then(|col| col.checked_add(1));
      let row = u32::try_from(marker.row)
        .ok()
        .and_then(|row| row.checked_add(1));
      col
        .zip(row)
        .is_some_and(|(col, row)| area.contains(CellAddress { col, row }))
    }
  }
}

impl CalcPrintNamedRanges {
  fn from_import(import: &ExcelImport, sheet: &CalcSheet) -> Self {
    if let Some(ranges) = import
      .defined_names
      .resolved_print_names
      .get(&sheet.workbook_index)
    {
      let mut ranges = ranges.clone();
      super::legacy::bound_print_areas(&mut ranges.resolved_print_areas, || {
        implicit_print_used_range(import, sheet)
          .into_iter()
          .chain(drawing_print_area(import, sheet))
          .reduce(CellRange::union)
          .map_or(CellAddress { col: 1, row: 1 }, |range| range.end)
      });
      return ranges;
    }
    // DefinedName::convertFormula extracts print areas, repeated titles, and
    // filter database ranges. Keep built-in print defined names attached to
    // the ScPrintFunc owner; scalar formula evaluation lives in
    // ooxmlsdk-formula.
    let print_areas = import
      .defined_names
      .records_for_sheet(sheet.workbook_index, DefinedNameBuiltin::PrintArea);
    let print_titles = import
      .defined_names
      .records_for_sheet(sheet.workbook_index, DefinedNameBuiltin::PrintTitles);
    let resolved_print_areas = print_areas
      .iter()
      .flat_map(|record| {
        let ranges = parse_defined_name_ranges(&record.formula);
        if ranges.is_empty() {
          super::formula::evaluate_formula_as_ranges(import, sheet, &record.formula)
        } else {
          ranges
        }
      })
      .collect();
    let (repeat_rows, repeat_columns) =
      print_titles
        .iter()
        .fold((None, None), |(rows, columns), record| {
          let rows = rows.or_else(|| parse_print_title_rows(&record.formula));
          let columns = columns.or_else(|| parse_print_title_columns(&record.formula));
          (rows, columns)
        });
    Self {
      resolved_print_areas,
      repeat_rows,
      repeat_columns,
    }
  }
}

fn anchor_intersects_area(
  sheet: &CalcSheet,
  drawing: &super::drawing::DrawingResourceCatalog,
  anchor: &super::drawing::DrawingAnchorModel,
  area: Option<CellRange>,
  stroke_outset_pt: f32,
) -> bool {
  let Some(area) = area else {
    return true;
  };
  drawing_anchor_cell_range(sheet, drawing, anchor, stroke_outset_pt)
    .map(|range| range.intersects(area))
    .unwrap_or_else(|| anchor_belongs_to_area(anchor.from.as_ref(), Some(area)))
}

fn implicit_print_used_range(import: &ExcelImport, sheet: &CalcSheet) -> Option<CellRange> {
  let column_paint_ends = sheet
    .metrics
    .column_paint_rows
    .iter()
    .enumerate()
    .filter(|&(_, &row)| row > 0)
    .map(|(column, &row)| CellAddress {
      col: column as u32,
      row,
    });
  column_paint_ends
    .chain(sheet.metrics.row_paint_ends.iter().copied())
    .fold(sheet.used_range(&import.styles), |used, address| {
      Some(used.map_or_else(
        || CellRange::single(address),
        |range| range.union_address(address),
      ))
    })
}

fn print_areas_for_sheet(
  import: &ExcelImport,
  sheet: &CalcSheet,
  named_ranges: &CalcPrintNamedRanges,
  page_column_capacity: f32,
  text_metrics: &mut TextMetrics,
) -> CalcPrintAreas {
  if !named_ranges.resolved_print_areas.is_empty() {
    // _xlnm.Print_Area is an explicit output boundary. A merged cell can
    // intersect that boundary without admitting unrelated cells beyond it:
    // Office prints A:F in tdf100034 even though its title merges A1:G1.
    // Merge expansion belongs only to the implicit used-range path below.
    return CalcPrintAreas {
      ranges: named_ranges.resolved_print_areas.clone(),
      implicit_fit_range: None,
      has_implicit_used_range: false,
      text_overflow_end_column: 0,
    };
  }
  match implicit_print_used_range(import, sheet) {
    // Implicit print ranges start at A1; ScDocument::GetPrintArea() only
    // supplies the lower-right used cell. Empty leading rows/columns still
    // participate in page-break calculation and are skipped later by
    // ScDocument::IsPrintEmpty.
    Some(range) => {
      let used = CellRange::new(CellAddress { col: 1, row: 1 }, range.end);
      let mut range = used;
      if pivot_tabular_page_field_area_uses_dimension(sheet)
        && let Some(dimension) = sheet
          .metrics
          .dimension
          .as_deref()
          .and_then(CellRange::parse_a1_range)
      {
        range.end.col = range.end.col.max(dimension.end.col);
        range.end.row = range.end.row.max(dimension.end.row);
      }
      if let Some(attr_end_row) = last_visible_row_attribute(import, sheet, range.end.row) {
        range.end.row = range.end.row.max(attr_end_row);
      }
      if let Some(drawing_range) = drawing_print_area(import, sheet) {
        range.end.col = range.end.col.max(drawing_range.end.col);
        range.end.row = range.end.row.max(drawing_range.end.row);
      }
      range = extend_print_area_for_merges(sheet, range);
      let (range, overflow_end) =
        extend_print_area_for_overflow(import, sheet, range, page_column_capacity, text_metrics);
      let implicit_fit_range =
        fit_to_page_enabled(sheet).then(|| fit_scale_area(import, sheet, used, overflow_end));
      CalcPrintAreas {
        ranges: vec![range],
        implicit_fit_range,
        has_implicit_used_range: true,
        text_overflow_end_column: overflow_end,
      }
    }
    // The default A1 area lets blank worksheets reach the normal page filter.
    None => {
      let range = drawing_print_area(import, sheet)
        .unwrap_or(CellRange::single(CellAddress { col: 1, row: 1 }));
      CalcPrintAreas {
        ranges: vec![range],
        implicit_fit_range: None,
        has_implicit_used_range: false,
        text_overflow_end_column: 0,
      }
    }
  }
}

fn pivot_tabular_page_field_area_uses_dimension(sheet: &CalcSheet) -> bool {
  sheet
    .resources
    .pivot_tables
    .tables
    .iter()
    .any(|pivot| pivot.page_fields > 0 && pivot.row_fields > 1 && !pivot.compact)
}

fn extend_print_area_for_merges(sheet: &CalcSheet, mut range: CellRange) -> CellRange {
  // ScDocument::ExtendMerge before text-overflow expansion, and
  // sc/source/core/data/table2.cxx extends the print end to any merged-cell
  // start inside the current area.
  let old_end_col = range.end.col;
  let old_end_row = range.end.row;
  for merged in sheet.merged_ranges() {
    if merged.start.col >= range.start.col
      && merged.start.col <= old_end_col
      && merged.start.row >= range.start.row
      && merged.start.row <= old_end_row
    {
      range.end = range.union(merged.implicit_print_merge_extent()).end;
    }
  }
  range
}

fn drawing_print_area(import: &ExcelImport, sheet: &CalcSheet) -> Option<CellRange> {
  // merges ScDrawLayer::GetPrintArea into the sheet print area, and
  // sc/source/core/data/drwlayer.cxx::ScDrawLayer::GetPrintArea maps object
  // bounds back to start/end cells while excluding the hidden layer.
  let xdr_ranges = sheet.resources.drawings.iter().flat_map(|drawing| {
    drawing
      .anchors
      .iter()
      .filter(|anchor| anchor.prints_with_sheet())
      .filter_map(|anchor| {
        if let Some(range) = drawing_effect_cell_range(import, sheet, drawing, anchor) {
          return Some(range);
        }
        let stroke_outset_pt =
          super::display::worksheet_pie_3d_frame_outset_pt(import, drawing, anchor);
        drawing_anchor_cell_range(sheet, drawing, anchor, stroke_outset_pt)
      })
  });
  let vml_ranges = sheet
    .resources
    .object_resources
    .vml_drawings
    .iter()
    .flat_map(|drawing| drawing.shapes.iter())
    .filter(|shape| sheet.vml_shape_prints_with_sheet(shape))
    .filter_map(|shape| vml_shape_cell_range(sheet, shape));
  xdr_ranges.chain(vml_ranges).reduce(|acc, range| {
    CellRange::new(
      CellAddress {
        col: acc.start.col.min(range.start.col),
        row: acc.start.row.min(range.start.row),
      },
      CellAddress {
        col: acc.end.col.max(range.end.col),
        row: acc.end.row.max(range.end.row),
      },
    )
  })
}

fn drawing_anchor_cell_range(
  sheet: &CalcSheet,
  drawing: &super::drawing::DrawingResourceCatalog,
  anchor: &super::drawing::DrawingAnchorModel,
  stroke_outset_pt: f32,
) -> Option<CellRange> {
  let (x_pt, y_pt, width_pt, height_pt) = drawing_anchor_rect_pt(sheet, drawing, anchor)?;
  Some(drawing_bounds_to_cells(
    sheet,
    (x_pt - stroke_outset_pt, y_pt - stroke_outset_pt),
    (
      x_pt + width_pt + stroke_outset_pt,
      y_pt + height_pt + stroke_outset_pt,
    ),
  ))
}

fn drawing_effect_cell_range(
  import: &ExcelImport,
  sheet: &CalcSheet,
  drawing: &super::drawing::DrawingResourceCatalog,
  anchor: &super::drawing::DrawingAnchorModel,
) -> Option<CellRange> {
  use super::drawing::DrawingObjectKind;

  if !matches!(
    anchor.object.kind,
    DrawingObjectKind::GraphicFrame | DrawingObjectKind::Picture
  ) {
    return None;
  }
  let (x, y, width, height) = drawing_anchor_rect_pt(sheet, drawing, anchor)?;
  let effects = if anchor.object.kind == DrawingObjectKind::Picture {
    super::display::worksheet_picture_effect_print_bounds(import, drawing, anchor, width, height)?
  } else {
    super::display::worksheet_doughnut_effect_bounds(import, drawing, anchor, width, height)?
  };
  Some(drawing_bounds_to_cells(
    sheet,
    (x + effects.left_pt.min(0.0), y + effects.top_pt.min(0.0)),
    (
      x + effects.right_pt.max(width),
      y + effects.bottom_pt.max(height),
    ),
  ))
}

fn drawing_bounds_to_cells(
  sheet: &CalcSheet,
  (left, top): (f32, f32),
  (right, bottom): (f32, f32),
) -> CellRange {
  CellRange::new(
    CellAddress {
      col: sheet_column_for_x(sheet, left),
      row: sheet_row_for_y(sheet, top),
    },
    CellAddress {
      col: sheet_column_for_x(sheet, right),
      row: sheet_row_for_y(sheet, bottom),
    },
  )
}

fn drawing_anchor_rect_pt(
  sheet: &CalcSheet,
  drawing: &super::drawing::DrawingResourceCatalog,
  anchor: &super::drawing::DrawingAnchorModel,
) -> Option<(f32, f32, f32, f32)> {
  // ECMA-376 Part 1 20.5.2.1, 20.5.2.24, and 20.5.2.33 make the
  // SpreadsheetDrawing anchor the sheet-placement owner. Calc likewise
  // replaces a top-level shape's imported position and size with the anchor
  // rectangle before adding it to the draw layer. An inner a:xfrm can contain
  // stale coordinates and must not extend the worksheet print area.
  // The worksheet places classic, extended and binary charts on the same
  // Normal font grid. Use the same endpoints as the drawing pass.
  let bounded_chart_markers =
    sheet.uses_bounded_chart_markers() && drawing.chart_for_anchor(anchor).is_some();
  let marker_position = |marker| {
    if bounded_chart_markers
      && let Some(position) = sheet.bounded_print_extent_marker_position_pt(marker)
    {
      position
    } else {
      sheet.marker_position_pt(marker)
    }
  };
  let rect = match anchor.kind {
    super::drawing::DrawingAnchorKind::TwoCell => {
      let from = anchor.from.as_ref()?;
      let to = anchor.to.as_ref()?;
      let (x1, y1) = marker_position(from);
      let (x2, y2) = marker_position(to);
      Some((
        x1.min(x2),
        y1.min(y2),
        (x2 - x1).abs() + units::emu_to_points(1),
        (y2 - y1).abs() + units::emu_to_points(1),
      ))
    }
    super::drawing::DrawingAnchorKind::OneCell => {
      let from = anchor.from.as_ref()?;
      let (x, y) = marker_position(from);
      let (cx, cy) = anchor.extent?;
      Some((x, y, units::emu_to_points(cx), units::emu_to_points(cy)))
    }
    super::drawing::DrawingAnchorKind::Absolute => {
      let (x, y) = anchor.position?;
      let (cx, cy) = anchor.extent?;
      Some((
        units::emu_to_points(x),
        units::emu_to_points(y),
        units::emu_to_points(cx),
        units::emu_to_points(cy),
      ))
    }
  }?;
  let (x, y, width, height) = excel_unrotated_anchor_rect(rect, anchor.object.rotation_deg);
  // A camera can carry paint beyond the final anchor cell. Excel
  // includes those rows and columns in the implicit printable range.
  if let Some(bounds) = anchor
    .object
    .projected_drawing_bounds(super::worksheet::CellRect {
      x_pt: x,
      y_pt: y,
      width_pt: width,
      height_pt: height,
    })
  {
    return Some((bounds.x_pt, bounds.y_pt, bounds.width_pt, bounds.height_pt));
  }
  Some(rotated_drawing_bounds(
    x,
    y,
    width,
    height,
    anchor.object.rotation_deg,
  ))
}

fn rotated_drawing_bounds(
  x: f32,
  y: f32,
  width: f32,
  height: f32,
  rotation_deg: f32,
) -> (f32, f32, f32, f32) {
  // ScDrawLayer::GetPrintArea observes the transformed drawing-layer object,
  // not the unrotated a:xfrm extent. This matters for imported two-cell
  // anchors whose from/to markers already enclose a quarter-turned object:
  // using only the cached a:off/a:ext can suppress an otherwise printable
  // continuation page. Rotate around DrawingML's shape center and return the
  // axis-aligned bounds consumed by Calc's print-area cell lookup.
  let angle = rotation_deg.to_radians();
  let sin = angle.sin().abs();
  let cos = angle.cos().abs();
  let rotated_width = width * cos + height * sin;
  let rotated_height = width * sin + height * cos;
  let center_x = x + width / 2.0;
  let center_y = y + height / 2.0;
  (
    center_x - rotated_width / 2.0,
    center_y - rotated_height / 2.0,
    rotated_width,
    rotated_height,
  )
}

fn vml_shape_intersects_area(
  sheet: &CalcSheet,
  shape: &super::object_resources::VmlShapeModel,
  area: Option<CellRange>,
) -> bool {
  let Some(area) = area else {
    return true;
  };
  vml_shape_cell_range(sheet, shape)
    .map(|range| range.intersects(area))
    .unwrap_or(false)
}

fn vml_shape_cell_range(
  sheet: &CalcSheet,
  shape: &super::object_resources::VmlShapeModel,
) -> Option<CellRange> {
  // Include the last twip of a cell-relative anchor when finding its end cell.
  let (x_pt, y_pt, width_pt, height_pt) =
    sheet.vml_shape_rect_pt(shape, units::twips_to_points(1.0))?;
  Some(CellRange::new(
    CellAddress {
      col: sheet_column_for_x(sheet, x_pt),
      row: sheet_row_for_y(sheet, y_pt),
    },
    CellAddress {
      col: sheet_column_for_x(sheet, x_pt + width_pt),
      row: sheet_row_for_y(sheet, y_pt + height_pt),
    },
  ))
}

fn sheet_column_for_x(sheet: &CalcSheet, x_pt: f32) -> u32 {
  let mut width = 0.0f32;
  for column in 1..=XLSX_MAX_COLUMN {
    width += sheet.column_width_pt(column);
    if width > x_pt {
      return column;
    }
  }
  XLSX_MAX_COLUMN
}

fn sheet_row_for_y(sheet: &CalcSheet, y_pt: f32) -> u32 {
  let mut height = 0.0f32;
  for row in 1..=XLSX_MAX_ROW {
    height += sheet.row_height_pt(row);
    if height > y_pt {
      return row;
    }
  }
  XLSX_MAX_ROW
}

fn extend_print_area_for_overflow(
  import: &ExcelImport,
  sheet: &CalcSheet,
  mut range: CellRange,
  page_column_capacity: f32,
  text_metrics: &mut TextMetrics,
) -> (CellRange, u32) {
  // sc/source/core/data/table1.cxx ExtendPrintArea/MaybeAddExtraColumn.
  // A text cell can extend the implicit print area to the right when the next
  // cells are empty and the string does not fit into its own column.
  let mut overflow_end = 0;
  for (row_position, row) in sheet.rows.iter().enumerate() {
    let row_index = row.row_index.unwrap_or(row_position as u32 + 1);
    if row_index < range.start.row || row_index > range.end.row || row.hidden {
      continue;
    }
    for (cell_position, cell) in row.cells.iter().enumerate() {
      if cell.display_text.is_empty() || cell.display_text.parse::<f64>().is_ok() {
        continue;
      }
      let address = cell.address().unwrap_or(CellAddress {
        col: cell_position as u32 + 1,
        row: row_index,
      });
      if address.col < range.start.col || address.col > range.end.col {
        continue;
      }
      if row_cell_has_print_data_at(row, address.col + 1) {
        continue;
      }
      let (column, _) = text_overflow_end_columns(
        import,
        sheet,
        row,
        cell,
        address,
        page_column_capacity,
        text_metrics,
      );
      if column > address.col {
        overflow_end = overflow_end.max(column);
        range.end.col = range.end.col.max(column);
      }
    }
  }
  (range, overflow_end)
}

fn fit_to_page_enabled(sheet: &CalcSheet) -> bool {
  sheet.page_settings.fit_to_page || sheet.metrics.settings.properties.page_setup.fit_to_page
}

fn fixed_zoom_column_capacity(sheet: &CalcSheet, page_size_pt: (f32, f32), scale: f32) -> f32 {
  if fit_to_page_enabled(sheet) {
    // Fit derives its zoom from the final print extent.
    return f32::INFINITY;
  }
  let width = print_content_size_for_page(&sheet.page_settings, page_size_pt).0;
  let heading_width = sheet.print_heading_size_pt(1, scale).0;
  (width - heading_width).max(1.0) / scale
}

struct PrinterOverflow {
  style: TextStyle,
  scale: f32,
  inset_pt: f32,
}

fn printer_overflow(
  sheet: &CalcSheet,
  style: &TextStyle,
  continuation: bool,
  metrics: &mut TextMetrics,
) -> Option<PrinterOverflow> {
  // Before mapping the paper, Excel measures ordinary captions at
  // the worksheet zoom. Fit-to-page needs the unscaled range first.
  // A multi-band caption is clipped on the final paper grid. Realize
  // both the font and column widths on that grid before finding its end.
  let bitmap = super::text::bitmap_font_strike(style, units::OFFICE_FIXED_OUTPUT_DPI).is_some();
  let scale = if bitmap || fit_to_page_enabled(sheet) {
    1.0
  } else if continuation {
    fixed_output_content_scale(
      sheet.page_settings.scale.max(ZOOM_MIN),
      sheet.page_settings.fixed_output_paper_scale_percent(),
    )
  } else {
    sheet.page_settings.scale.max(ZOOM_MIN) as f32 / 100.0
  };
  let mut style = style.clone();
  super::text::scale_text_style_for_fixed_output(&mut style, scale);
  // Keep both measurements on the logical font when the printer
  // cannot realize its digits (synthetic bold).
  let inset_pt = if bitmap || continuation {
    super::display::printer_cell_text_leading_inset_pt(&style, metrics)
  } else {
    metrics.excel_cell_text_inset_pt(&style)?
  };
  Some(PrinterOverflow {
    style,
    scale,
    inset_pt,
  })
}

fn text_overflow_end_columns(
  import: &ExcelImport,
  sheet: &CalcSheet,
  row: &CalcRow,
  cell: &CalcCell,
  address: CellAddress,
  page_column_capacity: f32,
  text_metrics: &mut TextMetrics,
) -> (u32, u32) {
  // Excel clips text to a merged rectangle. Its visible extent is
  // already included by extend_print_area_for_merges. Hidden cells
  // cannot start a spill into the next visible column either.
  let column_width_pt = sheet.column_width_pt(address.col);
  if sheet.metrics.formula_view
    || column_width_pt <= 0.
    || sheet.merged_range_for_cell(address).is_some()
  {
    return (address.col, address.col);
  }
  let alignment = import.styles.alignment_for_cell(cell.style_index);
  // The implicit print range grows towards higher column indices. A
  // right-aligned caption does not extend that range, even on an RTL sheet.
  if alignment.is_some_and(|alignment| {
    alignment.wrap_text
      || alignment.text_rotation == Some(255)
      || alignment.horizontal == Some(x::HorizontalAlignmentValues::Right)
  }) {
    return (address.col, address.col);
  }
  let mut style = import.styles.text_style_for_cell(cell.style_index);
  // A report caption reserves space with its primary PivotTable style.
  // A continuation without report data can still paint the saved XF font.
  if !sheet.resources.pivot_tables.tables.is_empty() {
    let pivot = super::pivot::pivot_builtin_style_for_address(sheet, &import.styles, address, None);
    super::pivot::apply_builtin_pivot_text_style(pivot, &import.styles, &mut style);
  }
  let rotation = alignment
    .and_then(|alignment| alignment.text_rotation)
    .and_then(super::text::cell_text_rotation_degrees);
  let formatted_text = if rotation.is_none() {
    import
      .styles
      .number_format_code_for_cell(cell.style_index)
      .filter(|code| code.contains('@'))
      .and_then(|code| {
        number_format_layout(&cell.display_text, code, NumberFormatRenderState::Text)
      })
  } else {
    None
  };
  let realized_font_width = cell.formula.is_none()
    && rotation.is_none()
    && (!cell.rich_text_runs.is_empty()
      || (style.automatic_escapement_font_size_pt.is_some()
        && !cell.display_text.contains(['\r', '\n'])));
  let plain_text =
    if formatted_text.is_none() && cell.rich_text_runs.is_empty() && cell.phonetics.is_none() {
      super::text::plain_cell_print_text(&cell.display_text, alignment)
    } else {
      Cow::Borrowed(cell.display_text.as_str())
    };
  style.spreadsheet_emoji_selector_glyphs = super::text::uses_emoji_selector_glyphs(&plain_text);
  let mut painted_width_pt = None;
  let mut text_margin_pt = CALC_CELL_TEXT_MARGIN_PT;
  let mut column_scale = 1.0;
  let width_pt = if let Some(degrees) = rotation {
    super::text::scale_text_style_for_fixed_output(&mut style, 1.0);
    super::display::rotated_cell_print_width_pt(
      &cell.display_text,
      &cell.rich_text_runs,
      &style,
      degrees,
      sheet.row_height_pt(address.row),
      1.0,
      text_metrics,
    )
  } else if let Some(layout) = formatted_text {
    // The text section's reserved advances can reach a following page
    // even when the caption's visible glyphs fit on the first page.
    super::text::scale_text_style_for_fixed_output(&mut style, 1.0);
    layout
      .iter()
      .map(|item| super::display::measure_number_format_item(item, &style, text_metrics))
      .sum()
  } else if realized_font_width {
    // Each run has its own face and size. The base XF can be superscript
    // while the following run returns to the full normal font size.
    // On a whole superscript string the realized printer advances can also
    // add a terminal column, as the long 45540 footnote controls show.
    super::text::scale_text_style_for_fixed_output(&mut style, 1.0);
    if cell.rich_text_runs.is_empty() {
      super::display::measure_fixed_output_cell_text(&plain_text, &style, text_metrics)
    } else {
      super::display::measure_unwrapped_rich_cell_text(
        &cell.rich_text_runs,
        &style,
        1.0,
        text_metrics,
      )
    }
  } else {
    let printer = if sheet.uses_printer_cell_text_horizontal_grid()
      && cell.phonetics.is_none()
      && alignment.is_none_or(|alignment| !alignment.shrink_to_fit)
    {
      let continuation = page_column_capacity.is_finite()
        && (column_width_pt > page_column_capacity
          || text_metrics.measure_text(&plain_text, &style) > page_column_capacity);
      printer_overflow(sheet, &style, continuation, text_metrics)
    } else {
      None
    };
    if let Some(device) = &printer {
      column_scale = device.scale;
      text_margin_pt = device.inset_pt;
    }
    let measure = |text: &str, metrics: &mut TextMetrics| {
      if let Some(device) = &printer {
        super::display::measure_fixed_output_cell_text(text, &device.style, metrics)
      } else {
        metrics.measure_text(text, &style)
      }
    };
    // The layout retains the terminal break's width for centering. Paint
    // drops the break, so any continuation still needs printable text.
    let painted = plain_text.trim_end_matches(['\r', '\n']);
    if painted.len() != plain_text.len() {
      painted_width_pt = Some(measure(painted, text_metrics));
    }
    measure(&plain_text, text_metrics)
  };
  // A single wide column can occupy the full page band. The remaining
  // text extent keeps otherwise empty continuation bands printable.
  let column_width = |col| {
    if column_scale == 1.0 {
      sheet.column_width_pt(col)
    } else {
      sheet.fixed_output_column_range_width_pt(col, col, column_scale)
    }
  };
  // Excel finds page breaks on the requested paper. Only a column that
  // occupies a whole band is clipped to the mapped output width. Its
  // visible part and the following columns must use the same text scale.
  let mut visible_column_width = column_width(address.col);
  if column_width_pt > page_column_capacity {
    let settings = &sheet.page_settings;
    let scale = fixed_output_content_scale(
      settings.scale.max(ZOOM_MIN),
      settings.fixed_output_paper_scale_percent(),
    );
    let mapped = fixed_zoom_column_capacity(sheet, settings.page_size_pt(), scale);
    visible_column_width = visible_column_width.min(mapped * column_scale);
  }
  // Scaled column widths and the measured advances are whole printer dots.
  let tolerance = if column_scale == 1.0 {
    0.0
  } else {
    0.5 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI
  };
  let centered = rotation.is_none()
    && alignment.is_some_and(|a| a.horizontal == Some(x::HorizontalAlignmentValues::Center));
  let end_column = |width_pt| {
    let needed_width_pt = calc_cached_print_text_width_pt(width_pt + text_margin_pt);
    let mut missing = needed_width_pt - visible_column_width;
    // A centered string keeps its origin even if an occupied cell clips
    // its left half. Only the right half of the excess extends the page.
    if centered {
      missing *= 0.5;
    }
    let mut column = address.col;
    while missing > tolerance
      && let Some(next) = sheet.neighboring_visible_column(column, true)
      && !row_cell_has_print_data_at(row, next)
      && !sheet.is_covered_merged_cell(CellAddress {
        col: next,
        ..address
      })
    {
      column = next;
      missing -= column_width(column);
    }
    column
  };
  let layout_end = end_column(width_pt);
  (layout_end, painted_width_pt.map_or(layout_end, end_column))
}

fn calc_cached_print_text_width_pt(width_pt: f32) -> f32 {
  if width_pt <= 0.0 || !width_pt.is_finite() {
    return 0.0;
  }
  // GetNeededSize(..., bTotalSize=true) into ScColumnTextWidthIterator as a
  // sal_uInt16. sc/source/core/data/table1.cxx::MaybeAddExtraColumn then reads
  // that cached GetTextWidth() pixel value and converts it back through nPPTX.
  // Calc print layout calls GetPrinter(); the Unix generic printer resolves
  // its DPI through PPDContext::getRenderResolution(), and LibreOffice's
  // bundled SGENPRT.PS has *DefaultResolution: 600dpi.
  let pixels = (width_pt * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round() as i64;
  let cached_pixels = pixels as u16;
  f32::from(cached_pixels) * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI
}

fn row_cell_has_print_data_at(row: &CalcRow, col: u32) -> bool {
  row.cells.iter().enumerate().any(|(cell_position, cell)| {
    let address = cell.address().unwrap_or(CellAddress {
      col: cell_position as u32 + 1,
      row: row.row_index.unwrap_or(1),
    });
    address.col == col && cell.has_value()
  })
}

fn print_area_is_empty(
  import: &ExcelImport,
  sheet: &CalcSheet,
  area: CellRange,
  has_implicit_used_range: bool,
  page_column_capacity: f32,
  text_metrics: &mut TextMetrics,
) -> bool {
  // Excel retains pages containing visible cell paint even when their cells
  // have no values. This matters for wide formatted ranges whose trailing
  // columns fall on a separate horizontal page. Drawing content is checked by
  // the caller because it uses drawing anchors rather than cell records.
  for (row_position, row) in sheet.rows.iter().enumerate() {
    let row_index = row.row_index.unwrap_or(row_position as u32 + 1);
    if row_index < area.start.row || row_index > area.end.row || row.hidden {
      continue;
    }
    for (cell_position, cell) in row.cells.iter().enumerate() {
      let address = cell.address().unwrap_or(CellAddress {
        col: cell_position as u32 + 1,
        row: row_index,
      });
      let Some(print_address) = pivot_print_address(sheet, address) else {
        continue;
      };
      if !print_cell_intersects_area(sheet, address, print_address, area)
        || column_hidden(sheet, address.col)
      {
        continue;
      }
      if cell.has_value() || import.styles.cell_has_visible_paint(cell.style_index) {
        return false;
      }
    }
  }
  // The anchor itself may be hidden. A partially visible merge still
  // owns its page, but a zero-height or zero-width tail adds no page.
  let visible_on_page = |range: CellRange| {
    if !range.intersects(area) {
      return false;
    }
    sheet.range_has_visible_cells(CellRange {
      start: CellAddress {
        col: range.start.col.max(area.start.col),
        row: range.start.row.max(area.start.row),
      },
      end: CellAddress {
        col: range.end.col.min(area.end.col),
        row: range.end.row.min(area.end.row),
      },
    })
  };
  if sheet.merged_ranges().iter().copied().any(visible_on_page) {
    return false;
  }
  if sheet_area_has_left_text_overflow(import, sheet, area, page_column_capacity, text_metrics) {
    return false;
  }
  // An unrefreshed query table still has a printable rectangle. Office
  // retains its pages even when the body and named table style are absent.
  if sheet
    .resources
    .tables
    .iter()
    .filter_map(|table| table.query_table_range())
    .any(visible_on_page)
  {
    return false;
  }
  let blank_row_layout = area.end.col <= 2
    && sheet
      .rows_intersecting_print_area(area)
      .any(|(index, row)| {
        index >= area.start.row && !row.hidden && blank_row_has_different_height(sheet, row)
      });
  !(blank_row_layout
    || sheet.metrics.conditions.sparkline_targets().any(|address| {
      area.contains(address)
        && !column_hidden(sheet, address.col)
        && sheet.row_height_pt(address.row) > 0.0
    })
    || (has_implicit_used_range && print_area_has_inherited_paint(import, sheet, area)))
}

fn last_visible_row_attribute(
  import: &ExcelImport,
  sheet: &CalcSheet,
  data_end_row: u32,
) -> Option<u32> {
  // calls ScAttrArray::GetLastVisibleAttr after data detection. Explicit row
  // formatting near the data can extend the print area even when the rows
  // contain no cells. The scan stops at the first SC_VISATTR_STOP-sized run,
  // including the implicit default-format gap between authored row records;
  // attributes beyond that run are stale tail metadata, not print content.
  let mut last_row = None;
  let mut run_len = 0u32;
  let mut previous_row = None;
  let mut last_row_before_run = None;
  for row in sheet
    .rows
    .iter()
    .filter(|row| row_has_visible_attribute(import, sheet, row))
  {
    let row_index = row.row_index.unwrap_or(1);
    if row_index <= data_end_row {
      continue;
    }
    let previous = previous_row.unwrap_or(data_end_row);
    let default_gap = row_index.saturating_sub(previous.saturating_add(1));
    if default_gap >= SC_VISATTR_STOP {
      break;
    }
    if previous_row.is_some_and(|previous| previous + 1 == row_index) {
      run_len = run_len.saturating_add(1);
    } else {
      run_len = 1;
      last_row_before_run = last_row;
    }
    previous_row = Some(row_index);
    if run_len >= SC_VISATTR_STOP {
      last_row = last_row_before_run;
      break;
    }
    last_row = Some(row_index);
  }
  last_row
}

fn blank_row_has_different_height(sheet: &CalcSheet, row: &CalcRow) -> bool {
  row.cells.is_empty()
    && !row.custom_height
    && row.height.is_some_and(|height| {
      (height as f32 - sheet.metrics.format.default_row_height as f32).abs() > f32::EPSILON
    })
}

fn row_has_visible_attribute(import: &ExcelImport, sheet: &CalcSheet, row: &CalcRow) -> bool {
  if row.hidden {
    return false;
  }
  if blank_row_has_different_height(sheet, row) {
    return true;
  }
  let borders = import.styles.borders_for_cell(row.style_index);
  borders.left.is_some()
    || borders.right.is_some()
    || borders.top.is_some()
    || borders.bottom.is_some()
    || import.styles.fill_for_cell(row.style_index).color.is_some()
}

fn sheet_area_has_left_text_overflow(
  import: &ExcelImport,
  sheet: &CalcSheet,
  area: CellRange,
  page_column_capacity: f32,
  text_metrics: &mut TextMetrics,
) -> bool {
  if area.start.col <= 1 {
    return false;
  }
  sheet.rows.iter().enumerate().any(|(row_position, row)| {
    let row_index = row.row_index.unwrap_or(row_position as u32 + 1);
    if row_index < area.start.row || row_index > area.end.row || row.hidden {
      return false;
    }
    row.cells.iter().enumerate().any(|(cell_position, cell)| {
      if cell.display_text.is_empty() || cell.display_text.parse::<f64>().is_ok() {
        return false;
      }
      let address = cell.address().unwrap_or(CellAddress {
        col: cell_position as u32 + 1,
        row: row_index,
      });
      if address.col >= area.start.col {
        return false;
      }
      // ScDocument::IsPrintEmpty calls ExtendPrintArea() for the columns left
      // of the candidate page. If a left-side string extends into this page,
      // the page is not empty even when it has no cell bodies of its own.
      let (_, painted_end) = text_overflow_end_columns(
        import,
        sheet,
        row,
        cell,
        address,
        page_column_capacity,
        text_metrics,
      );
      painted_end >= area.start.col
    })
  })
}

fn page_areas_for_sheet(
  import: &ExcelImport,
  sheet: &CalcSheet,
  print_areas: &[CellRange],
  named_ranges: &CalcPrintNamedRanges,
  canvas: CalcPrintPageCanvas,
  text_metrics: &mut TextMetrics,
) -> Vec<Option<CellRange>> {
  if sheet.sheet_type == SheetType::Chartsheet {
    return vec![None];
  }
  let (heading_width, heading_height) = sheet.print_heading_size_pt(
    last_print_heading_row(print_areas, named_ranges),
    canvas.zoom_percent * 0.01,
  );
  // A positive fit limit makes Excel choose automatic breaks on that axis.
  // An unlimited axis still honors manual breaks, including width-only fit.
  let (fit_to_width, fit_to_height) = fit_page_limits(sheet);
  let row_breaks = if fit_to_height == 0 {
    sheet.metrics.row_breaks.as_slice()
  } else {
    &[]
  };
  let column_breaks = if fit_to_width == 0 {
    sheet.metrics.column_breaks.as_slice()
  } else {
    &[]
  };
  let mut pages = Vec::new();
  for area in print_areas {
    let row_slices = split_range_by_page_metrics(
      import,
      sheet,
      *area,
      PageMetricSplit {
        breaks: row_breaks,
        by_row: true,
        repeat: named_ranges.repeat_rows,
        heading_extent_pt: heading_height,
        zoom_percent: canvas.zoom_percent,
        page_size_pt: canvas.page_size_pt,
        text_metrics,
      },
    )
    .ranges;
    let column_slices = split_range_by_page_metrics(
      import,
      sheet,
      *area,
      PageMetricSplit {
        breaks: column_breaks,
        by_row: false,
        repeat: named_ranges.repeat_columns,
        heading_extent_pt: heading_width,
        zoom_percent: canvas.zoom_percent,
        page_size_pt: canvas.page_size_pt,
        text_metrics,
      },
    )
    .ranges;
    if canvas.top_down {
      // bTopDown prints all Y pages for one X page before advancing rightward.
      for column_slice in &column_slices {
        for row_slice in &row_slices {
          pages.push(Some(intersect_page_slices(*row_slice, *column_slice)));
        }
      }
    } else {
      for row_slice in &row_slices {
        for column_slice in &column_slices {
          pages.push(Some(intersect_page_slices(*row_slice, *column_slice)));
        }
      }
    }
  }
  pages
}

fn last_print_heading_row(areas: &[CellRange], named_ranges: &CalcPrintNamedRanges) -> u32 {
  areas
    .iter()
    .chain(named_ranges.repeat_rows.as_ref())
    .map(|range| range.end.row)
    .max()
    .unwrap_or(1)
}

fn intersect_page_slices(row_slice: CellRange, column_slice: CellRange) -> CellRange {
  CellRange::new(
    CellAddress {
      col: column_slice.start.col,
      row: row_slice.start.row,
    },
    CellAddress {
      col: column_slice.end.col,
      row: row_slice.end.row,
    },
  )
}

struct PageMetricSplit<'a> {
  breaks: &'a [super::worksheet::PageBreakModel],
  by_row: bool,
  repeat: Option<CellRange>,
  heading_extent_pt: f32,
  zoom_percent: f32,
  page_size_pt: (f32, f32),
  text_metrics: &'a mut TextMetrics,
}

struct PageMetricSlices {
  ranges: Vec<CellRange>,
  oversized_item: bool,
}

fn split_range_by_page_metrics(
  import: &ExcelImport,
  sheet: &CalcSheet,
  area: CellRange,
  split: PageMetricSplit<'_>,
) -> PageMetricSlices {
  let start = if split.by_row {
    area.start.row
  } else {
    area.start.col
  };
  let end = if split.by_row {
    area.end.row
  } else {
    area.end.col
  };
  let mut slices = Vec::new();
  let page_size = split.page_size_pt;
  let content_size = print_content_size_for_page(&sheet.page_settings, page_size);
  let zoom_percent = split.zoom_percent.max(ZOOM_MIN as f32);
  let zoom_scale = zoom_percent / 100.0;
  let implicit_chartsheet_grid = sheet.uses_implicit_chartsheet_print_grid();
  let printer_columns = sheet.uses_printer_column_pagination();
  let dots_per_point =
    zoom_scale * crate::units::OFFICE_FIXED_OUTPUT_DPI / crate::units::POINTS_PER_INCH;
  let title_size = |range: CellRange| {
    if split.by_row {
      sheet.pagination_row_range_height_pt(range, zoom_scale) / zoom_scale
    } else if printer_columns {
      (range.start.col..=range.end.col)
        .map(|column| sheet.printer_column_width_at_zoom_pt(column, zoom_percent))
        .sum::<f32>()
        / zoom_scale
    } else {
      sheet.pagination_column_range_width_pt(range)
    }
  };
  let repeat_size = split.repeat.map_or(0.0, title_size);
  let axis_capacity = if split.by_row {
    print_row_capacity_pt(&sheet.page_settings, page_size.1)
  } else if printer_columns || implicit_chartsheet_grid {
    // The eight-dot printer allowance also applies to realized columns.
    // At 0.6in margins GraphPaper's 95% width misses this boundary by 7 dots.
    printer_axis_capacity_pt(
      page_size.0,
      sheet.page_settings.margin_left_in,
      sheet.page_settings.margin_right_in,
    )
  } else {
    content_size.0
  };
  let page_capacity = (axis_capacity - split.heading_extent_pt).max(1.0) * 100.0 / zoom_percent;
  let mut current_start = start;
  let mut current = start;
  let mut used = 0.0f32;
  let mut oversized_item = false;
  let available = |slice_start| {
    let titles = split.repeat.map_or(0.0, |range| {
      let end = if split.by_row {
        range.end.row
      } else {
        range.end.col
      };
      if slice_start > end {
        repeat_size
      } else {
        title_prefix(area, range, split.by_row, slice_start).map_or(0.0, title_size)
      }
    });
    (page_capacity - titles).max(1.0)
  };
  let mut capacity = available(start);
  let exceeds_page = |extent: f32, capacity: f32| {
    if split.by_row || printer_columns || implicit_chartsheet_grid {
      // Compare realized edges, including at a scaled boundary.
      // Two 50% rows fit at the same device boundary as one 100% row;
      // floating-point summation must not move that break.
      (extent * dots_per_point).round() > (capacity * dots_per_point).round()
    } else {
      extent > capacity
    }
  };
  while current <= end {
    if split
      .breaks
      .iter()
      .any(|page_break| manual_page_break_starts_at(page_break, current, current_start))
    {
      slices.push(axis_slice(area, split.by_row, current_start, current - 1));
      current_start = current;
      capacity = available(current_start);
      used = 0.0;
    }
    let size = if split.by_row {
      uncalibrated_wrapped_row_height_pt(import, sheet, current, &mut *split.text_metrics)
        .unwrap_or_else(|| {
          // Realize each row at worksheet zoom on the same device grid as
          // paint, before the independent paper transform. Summing raw
          // heights changes Native's 40-row Letter boundary at 86% to 39 rows.
          sheet.pagination_row_height_pt(current, zoom_scale) / zoom_scale
        })
    } else if printer_columns {
      sheet.printer_column_width_at_zoom_pt(current, zoom_percent) / zoom_scale
    } else {
      sheet.pagination_column_width_pt(current)
    };
    if used > 0.0 && exceeds_page(used + size, capacity) {
      // CalcPages first derives every page boundary from the sheet metrics;
      // lcl_SetHidden/IsPrintEmpty then decides whether each complete slice
      // is printable.  Content in the first column after a break therefore
      // does not turn that column into a one-column page: it remains the first
      // column of the next metric-derived slice.
      slices.push(axis_slice(area, split.by_row, current_start, current - 1));
      current_start = current;
      capacity = available(current_start);
      used = 0.0;
    }
    // Pagination retains an oversized item on its own page. The fit
    // calculation also needs to know whether its full extent fits.
    if used == 0.0 {
      oversized_item |= exceeds_page(size, capacity);
    }
    used += size;
    current += 1;
  }
  if current_start <= end {
    slices.push(axis_slice(area, split.by_row, current_start, end));
  }
  PageMetricSlices {
    ranges: slices,
    oversized_item,
  }
}

fn manual_page_break_starts_at(
  page_break: &super::worksheet::PageBreakModel,
  current: u32,
  current_start: u32,
) -> bool {
  // ECMA-376 Part 1 §18.3.1.3 stores brk@id as a zero-based row or
  // column index and places the break above/left of that position. CalcSheet
  // addresses are one-based, so id=51 starts the next page at row 52. POI's
  // XSSFSheet::setBreak independently serializes its zero-based API index as
  // id + 1, which is the same boundary viewed from the caller side.
  page_break.manual && page_break.id.checked_add(1) == Some(current) && current > current_start
}

fn uncalibrated_wrapped_row_height_pt(
  import: &ExcelImport,
  sheet: &CalcSheet,
  row_index: u32,
  text_metrics: &mut TextMetrics,
) -> Option<f32> {
  let row = sheet.row_at(row_index)?;
  // Calibrated automatic rows already incorporate the worksheet's font
  // grid, wrapping and Excel's maximum row height. Measuring them again
  // here can inflate a 409.5 pt row past 600 pt and insert an extra page.
  if row.custom_height || row.has_automatic_print_height() {
    return None;
  }
  let base = sheet.row_height_pt(row_index);
  if base <= f32::EPSILON {
    return None;
  }
  let mut height = base;
  for (cell_position, cell) in row.cells.iter().enumerate() {
    if cell.display_text.is_empty() {
      continue;
    }
    let style_index = cell.style_index;
    let Some(alignment) = import.styles.alignment_for_cell(style_index) else {
      continue;
    };
    if !alignment.wrap_text {
      continue;
    }
    let address = cell.address().unwrap_or(CellAddress {
      col: cell_position as u32 + 1,
      row: row_index,
    });
    // Excel does not AutoFit merged cells (Microsoft support, "You cannot
    // use the AutoFit feature for rows or columns that contain merged
    // cells"). Native horizontal/vertical merge controls retain their row
    // height, including explicit line breaks; unmerged neighbors still fit.
    if sheet.merged_range_for_cell(address).is_some() {
      continue;
    }
    let style = import.styles.text_style_for_cell(style_index);
    let line_count = wrapped_print_line_count(
      &cell.number_formatted_text(&import.styles),
      sheet.column_width_pt(address.col),
      &style,
      text_metrics,
    );
    if line_count > 1 {
      // ScColumn::GetOptimalHeight uses GetNeededSize() for line-break cells;
      // one text line follows lcl_GetAttribHeight() at 1.18 * font height.
      height = height.max(style.font_size_pt * 1.18 * line_count as f32);
    }
  }
  (height > base + f32::EPSILON).then_some(height)
}

fn wrapped_print_line_count(
  text: &str,
  column_width_pt: f32,
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
) -> usize {
  let available = (column_width_pt - CALC_CELL_TEXT_MARGIN_PT).max(1.0);
  let mut lines = 0usize;
  for paragraph in text.split(['\n', '\r']) {
    if paragraph.is_empty() {
      lines += 1;
      continue;
    }
    let mut current_width = 0.0f32;
    for word in paragraph.split_whitespace() {
      let word_width = text_metrics.measure_text(word, style);
      let separator_width = if current_width > 0.0 {
        text_metrics.measure_text(" ", style)
      } else {
        0.0
      };
      if current_width > 0.0 && current_width + separator_width + word_width > available {
        lines += 1;
        current_width = word_width;
      } else {
        current_width += separator_width + word_width;
      }
    }
    lines += 1;
  }
  lines.max(1)
}

fn axis_slice(area: CellRange, by_row: bool, start: u32, end: u32) -> CellRange {
  if by_row {
    CellRange::new(
      CellAddress {
        col: area.start.col,
        row: start,
      },
      CellAddress {
        col: area.end.col,
        row: end,
      },
    )
  } else {
    CellRange::new(
      CellAddress {
        col: start,
        row: area.start.row,
      },
      CellAddress {
        col: end,
        row: area.end.row,
      },
    )
  }
}

fn print_cell_intersects_area(
  sheet: &CalcSheet,
  address: CellAddress,
  print_address: CellAddress,
  area: CellRange,
) -> bool {
  if area.contains(print_address) {
    return true;
  }
  // column before the page and resolves overlapped cells through
  // ScOutputData::GetMergeOrigin, so a merged cell whose origin is left of the
  // current page still paints on pages intersecting the merged range.
  sheet
    .merged_range_for_cell(address)
    .filter(|merged| merged.start == address)
    .is_some_and(|merged| merged.intersects(area))
}

// A page break may land inside the title band. Only the prefix before the
// first body cell is repeated. The remaining titles already occupy body space.
fn title_prefix(area: CellRange, titles: CellRange, by_row: bool, start: u32) -> Option<CellRange> {
  let (first, last) = if by_row {
    (titles.start.row, titles.end.row)
  } else {
    (titles.start.col, titles.end.col)
  };
  (first < start).then(|| axis_slice(area, by_row, first, last.min(start - 1)))
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct PageTitles {
  pub(super) rows: Option<CellRange>,
  pub(super) columns: Option<CellRange>,
}

impl PageTitles {
  pub(super) fn corner(self) -> Option<CellRange> {
    let columns = self.columns?;
    Some(axis_slice(
      self.rows?,
      false,
      columns.start.col,
      columns.end.col,
    ))
  }
}

impl CalcPrintNamedRanges {
  fn titles_for_page(&self, area: Option<CellRange>) -> PageTitles {
    let Some(area) = area else {
      return PageTitles::default();
    };
    PageTitles {
      rows: self
        .repeat_rows
        .and_then(|titles| title_prefix(area, titles, true, area.start.row)),
      columns: self
        .repeat_columns
        .and_then(|titles| title_prefix(area, titles, false, area.start.col)),
    }
  }
}

fn print_cells_for_area<'a>(
  import: &'a ExcelImport,
  sheet: &'a CalcSheet,
  area: CellRange,
  conditional_eval_cache: &mut ConditionalFormatEvalCache,
) -> Vec<Arc<CalcPrintCell<'a>>> {
  print_cells_for_area_with_cache(
    import,
    sheet,
    area,
    conditional_eval_cache,
    &mut HashMap::new(),
  )
}

fn print_cells_for_area_with_cache<'a>(
  import: &'a ExcelImport,
  sheet: &'a CalcSheet,
  area: CellRange,
  conditional_eval_cache: &mut ConditionalFormatEvalCache,
  prepared_cells: &mut HashMap<CellAddress, Arc<CalcPrintCell<'a>>>,
) -> Vec<Arc<CalcPrintCell<'a>>> {
  let strings = OfficeStringCatalog::for_ui_language(Some(import.styles.output_ui_language()));
  let mut physical_cells = Vec::new();
  let mut occupied = HashSet::new();
  visit_physical_print_cells(sheet, area, |address, print_address, row, cell| {
    occupied.insert(print_address);
    let hidden_column = column_hidden(sheet, address.col);
    if (row.hidden || hidden_column)
      && !sheet
        .merged_range_for_cell(address)
        .filter(|merged| merged.start == address)
        .is_some_and(|merged| {
          // A hidden anchor still owns the text of the visible merged
          // rectangle. Both of its dimensions need visible extent.
          let rect = sheet.range_rect(merged);
          rect.width_pt > 0.0 && rect.height_pt > 0.0
        })
    {
      return;
    }
    // The immutable sheet owns number formatting and conditional results.
    // Reuse the prepared cell when a neighbouring page needs scan context.
    let prepared = prepared_cells.entry(address).or_insert_with(|| {
      Arc::new(prepare_print_cell(
        import,
        sheet,
        address,
        print_address,
        cell,
        strings,
        conditional_eval_cache,
      ))
    });
    physical_cells.push(Arc::clone(prepared));
  });
  let mut virtual_cells = virtual_print_cells(import, sheet, area, &mut occupied);
  let _ = visit_inherited_print_formats(
    import,
    sheet,
    area,
    |address, _| !occupied.contains(&address),
    |address, style| {
      virtual_cells.push(CalcPrintCell::paint_only(address, style));
      ControlFlow::Continue(())
    },
  );
  virtual_cells.sort_unstable_by_key(|cell| (cell.address.row, cell.address.col));
  merge_print_cells_by_scan_order(
    physical_cells,
    virtual_cells.into_iter().map(Arc::new).collect(),
  )
}

fn visit_physical_print_cells<'a>(
  sheet: &'a CalcSheet,
  area: CellRange,
  mut visit: impl FnMut(CellAddress, CellAddress, &CalcRow, &'a CalcCell),
) {
  let has_rebuilt_pivot = sheet
    .resources
    .pivot_tables
    .tables
    .iter()
    .any(|pivot| pivot.rebuild_on_load);
  let mut visit_row = |row_index: u32, row: &'a CalcRow| {
    for (cell_position, cell) in row.cells.iter().enumerate() {
      let address = cell.address().unwrap_or(CellAddress {
        col: cell_position as u32 + 1,
        row: row_index,
      });
      let print_address = if has_rebuilt_pivot {
        pivot_print_address(sheet, address)
      } else {
        Some(address)
      };
      let Some(print_address) = print_address else {
        continue;
      };
      if print_cell_intersects_area(sheet, address, print_address, area) {
        visit(address, print_address, row, cell);
      }
    }
  };
  if !has_rebuilt_pivot {
    for (row_index, row) in sheet.rows_intersecting_print_area(area) {
      visit_row(row_index, row);
    }
  } else {
    // Pivot cache rows may move upward when firstHeaderRow is greater than
    // one, so their source row can sit outside the output page area.
    for (row_position, row) in sheet.rows.iter().enumerate() {
      visit_row(row.row_index.unwrap_or(row_position as u32 + 1), row);
    }
  }
}

fn prepare_print_cell<'a>(
  import: &'a ExcelImport,
  sheet: &'a CalcSheet,
  address: CellAddress,
  print_address: CellAddress,
  cell: &'a CalcCell,
  strings: &'static OfficeStringCatalog,
  conditional_eval_cache: &mut ConditionalFormatEvalCache,
) -> CalcPrintCell<'a> {
  let style_index = cell.style_index;
  let cell_text = cell.raw_print_text();
  let cell_format = style_index.and_then(|index| import.styles.cell_xfs.get(index as usize));
  let number_format_id = cell_format.and_then(|format| format.number_format_id);
  let number_format_code = number_format_id.and_then(|id| import.styles.number_format_code(id));
  let mdx_number_format_code = cell
    .value_metadata_index
    .filter(|_| number_format_id.unwrap_or_default() == 0)
    .and_then(|index| {
      import
        .workbook_catalog
        .relationship_resources
        .cell_metadata
        .as_ref()?
        .mdx_number_formats
        .get(&index)?
        .code(&import.styles)
    });
  let conditional_number_format_code =
    conditional_number_format_code(import, sheet, address, cell_text, conditional_eval_cache);
  let pivot_format_id = super::pivot::rebuilt_pivot_format_id_for_address(sheet, print_address);
  let pivot_format_number_format_code =
    pivot_format_id.and_then(|format_id| import.styles.differential_number_format_code(format_id));
  let pivot_header_number_format_code =
    pivot_header_number_format_code(import, sheet, print_address);
  let pivot_number_format_code = pivot_table_for_cell(sheet, print_address)
    .and_then(|pivot| pivot.data_number_format_id(print_address))
    .and_then(|id| {
      // Excel prints the applied style saved on result cells when available.
      number_format_code
        .filter(|_| cell_format.is_some_and(|format| format.apply_number_format))
        .or_else(|| import.styles.number_format_code(id))
    });
  let raw_text = pivot_data_cell_text_override(sheet, print_address).unwrap_or(cell_text);
  let effective_number_format_code = conditional_number_format_code
    .or(pivot_format_number_format_code)
    .or(pivot_header_number_format_code)
    .or(pivot_number_format_code)
    .or(mdx_number_format_code)
    .or(number_format_code);
  // Excel applies the text picture to the localized logical name. Keep
  // the cell type for alignment and the raw value for formula evaluation.
  let logical = (cell.data_type == Some(x::CellValues::Boolean)).then(|| {
    office_boolean_text(
      Some(import.styles.output_ui_language()),
      boolean_raw_value(raw_text),
    )
  });
  let (rendered_text, number_format_state) = if let Some(label) = logical {
    formatted_logical_text(label, effective_number_format_code)
  } else {
    rendered_number_text_for_locale(
      raw_text,
      effective_number_format_code,
      cell.data_type,
      import.globals.settings.date_system,
      import.styles.output_format_locale(),
    )
  };
  let rendered_text = if number_format_state == NumberFormatRenderState::Error {
    // Keep the formula model and conditional evaluation in canonical
    // error codes; only typed error cells use localized display text.
    crate::localization::office_spreadsheet_error_text(
      Some(import.styles.output_ui_language()),
      &rendered_text,
    )
    .to_owned()
  } else {
    rendered_text
  };
  let number_format_color = effective_number_format_code
    .and_then(|code| numeric_format_color(code, raw_text, cell.data_type, &import.styles));
  let mut number_format_layout = effective_number_format_code
    .and_then(|code| number_format_layout(logical.unwrap_or(raw_text), code, number_format_state));
  let mut rendered_text = pivot_display_text(
    sheet,
    print_address,
    rendered_text,
    import.styles.has_explicit_ui_language(),
    strings,
  );
  if number_format_layout.is_none()
    && cell.rich_text_runs.is_empty()
    && cell.phonetics.is_none()
    && rendered_text.len() > super::text::PLAIN_CELL_PRINT_BUFFER_UNITS
  {
    let prefix = super::text::plain_cell_print_text(
      &rendered_text,
      import.styles.alignment_for_cell(style_index),
    );
    if prefix.len() < rendered_text.len() {
      rendered_text = prefix.into_owned();
    }
  }
  if sheet
    .metrics
    .views
    .views
    .first()
    .is_some_and(|view| view.show_zeros == Some(false))
    && matches!(cell.data_type, None | Some(x::CellValues::Number))
    && raw_text.parse::<f64>().ok() == Some(0.0)
    && !effective_number_format_code.is_some_and(has_explicit_zero_picture)
  {
    // Excel hides typed numeric zero after selecting the effective cell
    // format. An explicit zero section owns the display, including the
    // accounting dash. The stored value still participates in layout.
    rendered_text.clear();
    number_format_layout = None;
  }
  let statistical_value = conditional_statistical_cell_value(cell_text, cell.data_type);
  let icon_set = statistical_value
    .and_then(|value| conditional_icon_set(import, sheet, address, value, conditional_eval_cache));
  let color_scale_fill = statistical_value.and_then(|value| {
    conditional_color_scale_fill(import, sheet, address, value, conditional_eval_cache)
  });
  let data_bar = statistical_value
    .and_then(|value| conditional_data_bar(import, sheet, address, value, conditional_eval_cache));
  let phonetics = cell
    .phonetics
    .as_deref()
    .filter(|_| rendered_text == cell_text);
  CalcPrintCell {
    address: print_address,
    pivot_title_field: None,
    text: Cow::Borrowed(cell_text),
    data_type: cell.data_type,
    style_index,
    pivot_format_id,
    rendered_text,
    rich_text_runs: &cell.rich_text_runs,
    phonetics,
    number_format_state,
    number_format_color,
    number_format_layout,
    formula: cell.formula.is_some(),
    icon_set,
    data_bar,
    color_scale_fill,
  }
}

fn has_explicit_zero_picture(code: &str) -> bool {
  let sections = split_number_format_sections(code);
  match sections.as_slice() {
    [_, _, last] => {
      number_format_atoms(last).is_none_or(|atoms| !atoms.contains(&NumberFormatAtom::Syntax('@')))
    }
    [_, _, _, ..] => true,
    _ => false,
  }
}

fn append_pivot_item_print_titles<'a>(
  import: &'a ExcelImport,
  sheet: &'a CalcSheet,
  area: CellRange,
  cells: &mut Vec<Arc<CalcPrintCell<'a>>>,
  conditional_eval_cache: &mut ConditionalFormatEvalCache,
  prepared_cells: &mut HashMap<CellAddress, Arc<CalcPrintCell<'a>>>,
) {
  let titles = super::pivot::pivot_item_print_titles(sheet, area);
  if titles.is_empty() {
    return;
  }
  let cached_positions = sheet
    .resources
    .pivot_tables
    .tables
    .iter()
    .all(|pivot| !pivot.rebuild_on_load);
  let strings = OfficeStringCatalog::for_ui_language(Some(import.styles.output_ui_language()));
  for title in titles {
    let repeated_row = title.field.row().is_some();
    if sheet.is_covered_merged_cell(title.target) {
      continue;
    }
    let slot = cells.binary_search_by_key(&(title.target.row, title.target.col), |cell| {
      (cell.address.row, cell.address.col)
    });
    if let Ok(index) = slot
      && cells[index].owns_cell_value()
    {
      if repeated_row {
        Arc::make_mut(&mut cells[index]).pivot_title_field = Some(title.field);
      }
      continue;
    }
    let source_cell = if cached_positions && repeated_row {
      // Hidden source rows can still supply the active captions. Read
      // their saved cells by address and reuse ordinary font and value
      // preparation without collecting them in the source page.
      let source = sheet.cell_at(title.source).or_else(|| {
        sheet
          .row_at(title.source.row)?
          .cells
          .get(title.source.col.checked_sub(1)? as usize)
          .filter(|cell| cell.address().is_none())
      });
      source.map(|cell| {
        Arc::clone(prepared_cells.entry(title.source).or_insert_with(|| {
          Arc::new(prepare_print_cell(
            import,
            sheet,
            title.source,
            title.source,
            cell,
            strings,
            conditional_eval_cache,
          ))
        }))
      })
    } else {
      print_cells_for_area_with_cache(
        import,
        sheet,
        CellRange::single(title.source),
        conditional_eval_cache,
        prepared_cells,
      )
      .into_iter()
      .find(|cell| cell.address == title.source && !cell.rendered_text.is_empty())
    };
    let Some(source_cell) = source_cell.filter(|cell| !cell.rendered_text.is_empty()) else {
      continue;
    };
    let mut cell = (*source_cell).clone();
    cell.address = title.target;
    cell.pivot_title_field = Some(title.field);
    match slot {
      Ok(index) => cells[index] = Arc::new(cell),
      Err(index) => cells.insert(index, Arc::new(cell)),
    }
  }
}

fn merge_print_cells_by_scan_order<'a>(
  physical_cells: Vec<Arc<CalcPrintCell<'a>>>,
  virtual_cells: Vec<Arc<CalcPrintCell<'a>>>,
) -> Vec<Arc<CalcPrintCell<'a>>> {
  let mut merged = Vec::with_capacity(physical_cells.len() + virtual_cells.len());
  let mut virtual_cells = virtual_cells.into_iter().peekable();
  for cell in physical_cells {
    while virtual_cells
      .peek()
      .is_some_and(|virtual_cell| cell_address_before(virtual_cell.address, cell.address))
    {
      if let Some(virtual_cell) = virtual_cells.next() {
        merged.push(virtual_cell);
      }
    }
    merged.push(cell);
  }
  merged.extend(virtual_cells);
  merged
}

fn cell_address_before(left: CellAddress, right: CellAddress) -> bool {
  left.row < right.row || (left.row == right.row && left.col < right.col)
}

fn pivot_virtual_print_cells<'a>(
  import: &ExcelImport,
  sheet: &'a CalcSheet,
  area: CellRange,
  occupied: &mut HashSet<CellAddress>,
  strings: &'static OfficeStringCatalog,
) -> Vec<CalcPrintCell<'a>> {
  let mut cells = Vec::new();
  for pivot in &sheet.resources.pivot_tables.tables {
    if !pivot.rebuild_on_load {
      if pivot.style_name.is_some() {
        // The cached report's named style paints its region, including
        // blank header cells with no serialized worksheet <c>. Reuse the
        // existing fill and border renderer within the selected page area.
        let geometry = super::pivot::pivot_render_geometry(pivot);
        let range = geometry.whole_range;
        for row in range.start.row.max(area.start.row)..=range.end.row.min(area.end.row) {
          if sheet.row_height_pt(row) <= 0.0 {
            continue;
          }
          let row_style = sheet.row_style_index(row);
          for col in range.start.col.max(area.start.col)..=range.end.col.min(area.end.col) {
            let address = CellAddress { col, row };
            if occupied.contains(&address) || sheet.column_width_pt(col) <= 0.0 {
              continue;
            }
            if super::pivot::pivot_named_style_for_address(pivot, &import.styles, geometry, address)
              .is_some_and(|style| style.has_paint())
            {
              occupied.insert(address);
              cells.push(CalcPrintCell::paint_only(
                address,
                row_style.or_else(|| sheet.column_style_index(col)),
              ));
            }
          }
        }
      }
      continue;
    }
    if import.styles.has_explicit_ui_language() {
      // Excel prints the report cells materialized on the worksheet.
      // The standalone measure caption below belongs to DataPilot output.
      continue;
    }
    let geometry = pivot.output_geometry;
    if !geometry.table_range.intersects(area) {
      continue;
    }
    // Calc's DataPilot emits a data description above the result column when
    // the report has one measure and no column fields.
    if geometry.data_columns == 1 && pivot.column_field_names.is_empty() {
      let Some(row) = geometry.data_start.row.checked_sub(1) else {
        continue;
      };
      let address = CellAddress {
        col: geometry.data_start.col,
        row,
      };
      if area.contains(address) && occupied.insert(address) {
        let text = pivot
          .data_field_names
          .first()
          .map(String::as_str)
          .unwrap_or(strings.pivot_empty());
        cells.push(CalcPrintCell {
          address,
          pivot_title_field: None,
          text: Cow::Borrowed(text),
          data_type: Some(x::CellValues::String),
          style_index: None,
          pivot_format_id: None,
          rendered_text: text.to_string(),
          rich_text_runs: &[],
          phonetics: None,
          number_format_state: NumberFormatRenderState::Raw,
          number_format_color: None,
          number_format_layout: None,
          formula: false,
          icon_set: None,
          data_bar: None,
          color_scale_fill: None,
        });
      }
    }
  }
  cells
}

fn virtual_print_cells<'a>(
  import: &ExcelImport,
  sheet: &'a CalcSheet,
  area: CellRange,
  occupied: &mut HashSet<CellAddress>,
) -> Vec<CalcPrintCell<'a>> {
  let strings = OfficeStringCatalog::for_ui_language(Some(import.styles.output_ui_language()));
  let mut cells = pivot_virtual_print_cells(import, sheet, area, occupied, strings);
  let table_cells = table_virtual_print_cells(sheet, area, occupied);
  occupied.extend(table_cells.iter().map(|cell| cell.address));
  cells.extend(table_cells);
  cells
}

fn print_area_has_inherited_paint(
  import: &ExcelImport,
  sheet: &CalcSheet,
  area: CellRange,
) -> bool {
  let mut occupied = None;
  visit_inherited_print_formats(
    import,
    sheet,
    area,
    |address, has_row_style| {
      // A row style can paint on an existing page past its last cell
      // block. Only the part within that block keeps a trailing page.
      let has_extent = if has_row_style {
        sheet.metrics.inherited_row_paint_extends_to(address)
      } else {
        sheet
          .metrics
          .column_paint_rows
          .get(address.col as usize)
          .is_some_and(|&last_row| address.row <= last_row)
      };
      if !has_extent {
        return false;
      }
      // A page with no visible inherited styles needs no occupancy scan.
      !occupied
        .get_or_insert_with(|| {
          let mut occupied = HashSet::new();
          visit_physical_print_cells(sheet, area, |_, address, _, _| {
            occupied.insert(address);
          });
          virtual_print_cells(import, sheet, area, &mut occupied);
          occupied
        })
        .contains(&address)
    },
    |_, _| ControlFlow::Break(()),
  )
  .is_break()
}

fn visit_inherited_print_formats(
  import: &ExcelImport,
  sheet: &CalcSheet,
  area: CellRange,
  mut accept: impl FnMut(CellAddress, bool) -> bool,
  mut visit: impl FnMut(CellAddress, Option<u32>) -> ControlFlow<()>,
) -> ControlFlow<()> {
  // Resolve inherited paint only in visible blanks inside a paginated area.
  let columns = (area.start.col..=area.end.col)
    .filter(|&col| sheet.column_width_pt(col) > 0.0)
    .map(|col| (col, sheet.column_style_index(col)))
    .collect::<Vec<_>>();
  let mut visible_styles = HashMap::new();
  let mut has_paint = |style| {
    *visible_styles
      .entry(style)
      .or_insert_with(|| import.styles.cell_has_visible_paint(style))
  };
  let painted_columns = columns
    .iter()
    .copied()
    .filter(|&(_, style)| has_paint(style))
    .collect::<Vec<_>>();
  for row in area.start.row..=area.end.row {
    if sheet.row_height_pt(row) <= 0.0 {
      continue;
    }
    let row_style = sheet.row_style_index(row);
    let candidates = if let Some(style) = row_style {
      // An explicit default row style clears a column's fill as well.
      if !has_paint(Some(style)) {
        continue;
      }
      &columns
    } else {
      &painted_columns
    };
    for &(col, column_style) in candidates {
      let address = CellAddress { col, row };
      if !accept(address, row_style.is_some()) {
        continue;
      }
      let style = row_style.or(column_style);
      if sheet.merged_range_for_cell(address).is_some_and(|merged| {
        merged.start != address
          && import
            .styles
            .borders_for_cell(style)
            .on_merged_perimeter(merged, address)
            .sides()
            .iter()
            .all(Option::is_none)
      }) {
        continue;
      }
      visit(address, style)?;
    }
  }
  ControlFlow::Continue(())
}

fn table_virtual_print_cells<'a>(
  sheet: &'a CalcSheet,
  area: CellRange,
  occupied: &HashSet<CellAddress>,
) -> Vec<CalcPrintCell<'a>> {
  let mut cells = Vec::new();
  for table in &sheet.resources.tables {
    let Some(range) = table.range else {
      continue;
    };
    let start_row = range.start.row.max(area.start.row);
    let end_row = range.end.row.min(area.end.row);
    let start_col = range.start.col.max(area.start.col);
    let end_col = range.end.col.min(area.end.col);
    if start_row > end_row || start_col > end_col {
      continue;
    }
    let rows = u64::from(end_row - start_row + 1);
    let columns = u64::from(end_col - start_col + 1);
    let additional = usize::try_from(rows.saturating_mul(columns))
      .unwrap_or(usize::MAX)
      .saturating_sub(occupied.len());
    cells.reserve(additional.min(16_384));
    for row in start_row..=end_row {
      for col in start_col..=end_col {
        let address = CellAddress { col, row };
        if occupied.contains(&address) {
          continue;
        }
        cells.push(CalcPrintCell::paint_only(address, None));
      }
    }
  }
  cells
}

fn conditional_number_format_code<'a>(
  import: &'a ExcelImport,
  sheet: &CalcSheet,
  address: CellAddress,
  raw: &str,
  cache: &mut ConditionalFormatEvalCache,
) -> Option<&'a str> {
  let value = raw.parse::<f64>().ok()?;
  for (references, rule) in conditional_rules_for_cell(sheet, address) {
    if !conditional_numeric_rule_matches(import, sheet, references, rule, address, value, cache) {
      continue;
    }
    if let Some(code) = rule
      .format_id
      .and_then(|format_id| import.styles.differential_number_format_code(format_id))
    {
      return Some(code);
    }
    if rule.stop_if_true {
      break;
    }
  }
  None
}

fn conditional_data_bar(
  import: &ExcelImport,
  sheet: &CalcSheet,
  address: CellAddress,
  value: f64,
  cache: &mut ConditionalFormatEvalCache,
) -> Option<CalcPrintDataBar> {
  let conditions = &sheet.metrics.conditions;
  let extensions = &conditions.extension_conditions.conditional_formats;
  let mut rules = conditions
    .conditional_formats
    .iter()
    .filter(|format| conditional_format_contains_cell(format, address))
    .flat_map(|format| {
      format
        .rules
        .iter()
        .filter(|rule| rule.data_bar.is_some() || rule.stop_if_true)
        .map(move |rule| (rule.priority, &format.ranges, Some(rule), None))
    })
    .collect::<Vec<_>>();
  for format in extensions {
    if conditional_references_contain_cell(&format.ranges, address) {
      rules.extend(format.rules.iter().filter_map(|rule| {
        Some((
          rule.priority?,
          &format.ranges,
          None,
          Some(rule.data_bar.as_ref()?),
        ))
      }));
    }
  }
  if !rules.iter().any(|(_, _, rule, standalone)| {
    rule.is_some_and(|rule| rule.data_bar.is_some()) || standalone.is_some()
  }) {
    return None;
  }
  rules.sort_by_key(|rule| rule.0);
  for (_, references, rule, standalone) in rules {
    let base = rule.and_then(|rule| rule.data_bar.as_ref());
    let extended = standalone.or_else(|| {
      let id = rule?.extension_id.as_deref()?;
      extensions
        .iter()
        .flat_map(|format| &format.rules)
        .find(|rule| {
          rule.priority.is_none()
            && rule
              .id
              .as_deref()
              .is_some_and(|other| other.eq_ignore_ascii_case(id))
        })?
        .data_bar
        .as_ref()
    });
    if (base.is_some() || extended.is_some())
      && let Some(bar) = evaluate_data_bar(
        import,
        sheet,
        references,
        (base, extended),
        address,
        value,
        cache,
      )
    {
      return Some(bar);
    }
    if let Some(rule) = rule
      && rule.stop_if_true
      && conditional_numeric_rule_matches(import, sheet, references, rule, address, value, cache)
    {
      break;
    }
  }
  None
}

fn evaluate_data_bar(
  import: &ExcelImport,
  sheet: &CalcSheet,
  references: &[CellRange],
  rules: (
    Option<&super::sheet_conditions::DataBarModel>,
    Option<&ooxmlsdk::schemas::x14::DataBar>,
  ),
  address: CellAddress,
  value: f64,
  cache: &mut ConditionalFormatEvalCache,
) -> Option<CalcPrintDataBar> {
  use super::sheet_conditions::IconSetThresholdType;
  use ooxmlsdk::schemas::x14::{DataBarAxisPositionValues as Axis, DataBarDirectionValues};

  let (base, extended) = rules;
  let range = conditional_reference_range(references, address)?;
  let stats = cache.stats_for_range(sheet, range);
  let minimum = *stats.sorted_values.first()?;
  let maximum = *stats.sorted_values.last()?;
  let origin = conditional_format_base_address(references, address)?;
  let context = ConditionalThresholdContext {
    import,
    sheet,
    base: origin,
    address: origin,
    minimum,
    maximum,
    sorted_values: &stats.sorted_values,
  };
  let threshold = |index: usize| {
    let legacy = base.and_then(|bar| bar.thresholds.get(index));
    let extension = extended.and_then(|bar| bar.conditional_formatting_value_object.get(index));
    // Excel's linked rules retain their base threshold values. In particular,
    // ClosedXML CFDataBar and CFDataBarNegative have conflicting x14 numeric
    // placeholders, but Office prints the base min/max/percent scale. The
    // automatic endpoint types only exist in x14 and augment that scale.
    let (threshold_type, source, legacy) = match (legacy, extension) {
      (_, Some(point))
        if matches!(
          point.r#type,
          ooxmlsdk::schemas::x14::ConditionalFormattingValueObjectTypeValues::AutoMin
            | ooxmlsdk::schemas::x14::ConditionalFormattingValueObjectTypeValues::AutoMax
        ) =>
      {
        (point.r#type.into(), None, false)
      }
      (Some(point), _) => (point.threshold_type, point.value.as_deref(), true),
      (None, Some(point)) => (
        point.r#type.into(),
        point.formula.as_deref().or(point.value.as_deref()),
        false,
      ),
      _ => return None,
    };
    let number: f64 = match threshold_type {
      IconSetThresholdType::AutomaticMinimum => minimum.min(0.0),
      IconSetThresholdType::AutomaticMaximum => maximum.max(0.0),
      IconSetThresholdType::Number | IconSetThresholdType::Formula if legacy => {
        // The base cfvo can store a formula in val even with type="num".
        let source = source?.trim();
        source.parse().ok().or_else(|| {
          super::formula::evaluate_range_threshold_formula_as_number(import, sheet, source, origin)
        })?
      }
      _ => conditional_threshold_value(threshold_type, source, context)?,
    };
    number.is_finite().then_some(number)
  };
  let minimum = threshold(0)?;
  let maximum = threshold(1)?;
  let min_length = extended
    .and_then(|bar| bar.min_length)
    .or_else(|| base.and_then(|bar| bar.min_length))
    .unwrap_or(10)
    .min(100) as f64
    / 100.0;
  let max_length = extended
    .and_then(|bar| bar.max_length)
    .or_else(|| base.and_then(|bar| bar.max_length))
    .unwrap_or(90)
    .min(100) as f64
    / 100.0;
  let axis = extended.map_or(Axis::None, |bar| bar.axis_position.unwrap_or_default());
  let (start, end, axis) = data_bar_extent(value, minimum, maximum, min_length, max_length, axis)?;
  // The schema has distinct color element types with the same CT_Color fields.
  macro_rules! color {
    ($color:expr) => {
      $color.and_then(|color| {
        import.styles.spreadsheet_color(&x::Color {
          auto: color.auto,
          indexed: color.indexed,
          rgb: color.rgb.clone(),
          theme: color.theme,
          tint: color.tint,
        })
      })
    };
  }
  let positive = color!(extended.and_then(|bar| bar.fill_color.as_ref()))
    .or_else(|| base.and_then(|bar| import.styles.spreadsheet_color(&bar.color)))?;
  let negative = value < 0.0
    && extended.is_some_and(|bar| {
      !bar
        .negative_bar_color_same_as_positive
        .is_some_and(|value| value.as_bool())
    });
  let color = if negative {
    color!(extended.and_then(|bar| bar.negative_fill_color.as_ref())).unwrap_or(RgbColor {
      r: 255,
      g: 0,
      b: 0,
    })
  } else {
    positive
  };
  let border_color = if extended.is_some_and(|bar| bar.border.is_some_and(|value| value.as_bool()))
  {
    let positive_border = color!(extended.and_then(|bar| bar.border_color.as_ref()));
    if value < 0.0
      && extended.is_some_and(|bar| {
        bar
          .negative_bar_border_color_same_as_positive
          .is_some_and(|value| !value.as_bool())
      })
    {
      color!(extended.and_then(|bar| bar.negative_border_color.as_ref())).or(positive_border)
    } else {
      positive_border
    }
  } else {
    None
  };
  Some(CalcPrintDataBar {
    start: start as f32,
    end: end as f32,
    axis: axis.map(|value| value as f32),
    color,
    border_color,
    axis_color: color!(extended.and_then(|bar| bar.bar_axis_color.as_ref())).unwrap_or(RgbColor {
      r: 0,
      g: 0,
      b: 0,
    }),
    gradient: extended.is_none_or(|bar| bar.gradient.is_none_or(|value| value.as_bool())),
    show_value: extended
      .and_then(|bar| bar.show_value)
      .map(|v| v.as_bool())
      .or_else(|| base.and_then(|bar| bar.show_value))
      .unwrap_or(true),
    legacy: extended.is_none(),
    direction: extended
      .and_then(|bar| bar.direction)
      .or_else(|| base.and_then(|bar| bar.direction))
      .unwrap_or(DataBarDirectionValues::Context),
  })
}

fn data_bar_extent(
  value: f64,
  minimum: f64,
  maximum: f64,
  min_length: f64,
  max_length: f64,
  axis: ooxmlsdk::schemas::x14::DataBarAxisPositionValues,
) -> Option<(f64, f64, Option<f64>)> {
  use ooxmlsdk::schemas::x14::DataBarAxisPositionValues as Axis;
  // Excel uses the authored order for axis-free bars. A negative span
  // makes values near the second threshold use the longer end of the scale.
  if min_length > max_length || (axis != Axis::None && minimum > maximum) {
    return None;
  }
  if axis == Axis::None || (axis == Axis::Automatic && minimum >= 0.0) {
    let fraction = if maximum != minimum {
      ((value - minimum) / (maximum - minimum)).clamp(0.0, 1.0)
    } else if axis == Axis::None {
      // Axis-free bars preserve both endpoints even when the threshold values
      // coincide. A cell equal to the shared threshold uses the midpoint.
      match value.partial_cmp(&minimum)? {
        std::cmp::Ordering::Less => 0.0,
        std::cmp::Ordering::Equal => 0.5,
        std::cmp::Ordering::Greater => 1.0,
      }
    } else {
      1.0
    };
    return Some((0.0, min_length + fraction * (max_length - min_length), None));
  }
  let zero = if axis == Axis::Middle {
    0.5
  } else if maximum <= 0.0 {
    1.0
  } else {
    -minimum / (maximum - minimum)
  };
  let clamped = value.clamp(minimum.min(0.0), maximum.max(0.0));
  let end = if axis == Axis::Middle {
    let magnitude = minimum.abs().max(maximum.abs());
    zero
      + if magnitude > 0.0 {
        clamped / magnitude * 0.5 * max_length
      } else {
        0.0
      }
  } else if clamped < 0.0 {
    let fraction = if minimum == maximum {
      // The constant scale has no interval to divide by, just as for
      // nonnegative bars above. Keep its geometry finite.
      1.0
    } else {
      ((clamped - maximum.min(0.0)) / (minimum - maximum.min(0.0))).clamp(0.0, 1.0)
    };
    zero - zero * fraction
  } else if maximum > 0.0 {
    zero + (1.0 - zero) * (clamped / maximum).clamp(0.0, 1.0)
  } else {
    zero
  };
  Some((zero, end, (zero > 0.0 && zero < 1.0).then_some(zero)))
}

fn conditional_icon_set(
  import: &ExcelImport,
  sheet: &CalcSheet,
  address: CellAddress,
  value: f64,
  cache: &mut ConditionalFormatEvalCache,
) -> Option<CalcPrintIconSet> {
  struct Rule<'a> {
    priority: i32,
    references: &'a [CellRange],
    icon_set: Option<&'a super::sheet_conditions::IconSetModel>,
    stop_rule: Option<&'a super::sheet_conditions::ConditionalFormatRuleModel>,
  }

  let mut rules = Vec::new();
  for format in &sheet
    .metrics
    .conditions
    .extension_conditions
    .conditional_formats
  {
    if !conditional_references_contain_cell(&format.ranges, address) {
      continue;
    }
    rules.extend(format.rules.iter().filter_map(|rule| {
      Some(Rule {
        priority: rule.priority?,
        references: &format.ranges,
        icon_set: Some(rule.icon_set.as_ref()?),
        stop_rule: None,
      })
    }));
  }
  for format in &sheet.metrics.conditions.conditional_formats {
    if !conditional_format_contains_cell(format, address) {
      continue;
    }
    // A matching higher-priority rule can stop icon formatting even when
    // it has no differential style or icon of its own (ECMA-376 18.3.1.10).
    rules.extend(
      format
        .rules
        .iter()
        .filter(|rule| rule.icon_set.is_some() || rule.stop_if_true)
        .map(|rule| Rule {
          priority: rule.priority,
          references: &format.ranges,
          icon_set: rule.icon_set.as_ref(),
          stop_rule: rule.stop_if_true.then_some(rule),
        }),
    );
  }
  if !rules.iter().any(|rule| rule.icon_set.is_some()) {
    return None;
  }
  rules.sort_by_key(|rule| rule.priority);

  for rule in rules {
    if let Some(icon_set) = rule.icon_set
      && let Some(selection) = evaluate_icon_set_rule(
        import,
        sheet,
        rule.references,
        icon_set,
        address,
        value,
        cache,
      )
    {
      return Some(selection);
    }
    if let Some(stop_rule) = rule.stop_rule
      && conditional_numeric_rule_matches(
        import,
        sheet,
        rule.references,
        stop_rule,
        address,
        value,
        cache,
      )
    {
      break;
    }
  }
  None
}

fn conditional_color_scale_fill(
  import: &ExcelImport,
  sheet: &CalcSheet,
  address: CellAddress,
  value: f64,
  cache: &mut ConditionalFormatEvalCache,
) -> Option<CalcPrintColorScaleFill> {
  let mut rules = sheet
    .metrics
    .conditions
    .conditional_formats
    .iter()
    .filter(|format| conditional_format_contains_cell(format, address))
    .flat_map(|format| {
      format.rules.iter().filter_map(|rule| {
        Some((
          rule.priority,
          format.ranges.as_slice(),
          rule.color_scale.as_ref()?,
        ))
      })
    })
    .collect::<Vec<_>>();
  rules.sort_by_key(|(priority, _, _)| *priority);
  rules.into_iter().find_map(|(priority, references, scale)| {
    evaluate_color_scale_rule(import, sheet, references, scale, address, value, cache)
      .map(|color| CalcPrintColorScaleFill { priority, color })
  })
}

fn evaluate_color_scale_rule(
  import: &ExcelImport,
  sheet: &CalcSheet,
  references: &[CellRange],
  scale: &super::sheet_conditions::ColorScaleModel,
  address: CellAddress,
  value: f64,
  cache: &mut ConditionalFormatEvalCache,
) -> Option<RgbColor> {
  if !(2..=3).contains(&scale.points.len()) || !value.is_finite() {
    return None;
  }
  let range = conditional_reference_range(references, address)?;
  let stats = cache.stats_for_range(sheet, range);
  let minimum = *stats.sorted_values.first()?;
  let maximum = *stats.sorted_values.last()?;
  let base = conditional_format_base_address(references, address)?;
  let context = ConditionalThresholdContext {
    import,
    sheet,
    base,
    address: base,
    minimum,
    maximum,
    sorted_values: &stats.sorted_values,
  };
  let points = scale
    .points
    .iter()
    .map(|point| {
      Some((
        conditional_threshold_value(point.threshold_type, point.value.as_deref(), context)?,
        import.styles.spreadsheet_color(&point.color)?,
      ))
    })
    .collect::<Option<Vec<_>>>()?;
  if points.len() != scale.points.len() {
    return None;
  }
  let segment = points
    .windows(2)
    .find(|pair| value <= pair[1].0)
    .unwrap_or_else(|| &points[points.len() - 2..]);
  Some(interpolate_color_scale(
    value,
    segment[0].0,
    segment[0].1,
    segment[1].0,
    segment[1].1,
  ))
}

fn interpolate_color_scale(
  value: f64,
  lower_value: f64,
  lower: RgbColor,
  upper_value: f64,
  upper: RgbColor,
) -> RgbColor {
  let ratio = if upper_value <= lower_value {
    if value <= lower_value { 0.0 } else { 1.0 }
  } else {
    ((value - lower_value) / (upper_value - lower_value)).clamp(0.0, 1.0)
  };
  let channel = |lower: u8, upper: u8| {
    (i32::from(lower) + (ratio * f64::from(i32::from(upper) - i32::from(lower))) as i32)
      .clamp(0, 255) as u8
  };
  RgbColor {
    r: channel(lower.r, upper.r),
    g: channel(lower.g, upper.g),
    b: channel(lower.b, upper.b),
  }
}

fn evaluate_icon_set_rule(
  import: &ExcelImport,
  sheet: &CalcSheet,
  references: &[CellRange],
  icon_set: &super::sheet_conditions::IconSetModel,
  address: CellAddress,
  value: f64,
  cache: &mut ConditionalFormatEvalCache,
) -> Option<CalcPrintIconSet> {
  let count = icon_set.icon_set.icon_count();
  if count == 0 || icon_set.thresholds.len() != count {
    return None;
  }
  let range = conditional_reference_range(references, address)?;
  let stats = cache.stats_for_range(sheet, range);
  let minimum = *stats.sorted_values.first()?;
  let maximum = *stats.sorted_values.last()?;
  let base = conditional_format_base_address(references, address)?;
  let context = ConditionalThresholdContext {
    import,
    sheet,
    base,
    address,
    minimum,
    maximum,
    sorted_values: &stats.sorted_values,
  };
  let thresholds = icon_set
    .thresholds
    .iter()
    .map(|threshold| {
      Some((
        conditional_threshold_value(
          threshold.threshold_type,
          threshold.value.as_deref(),
          context,
        )?,
        threshold.greater_than_or_equal,
      ))
    })
    .collect::<Option<Vec<_>>>()?;
  let selected = icon_set_selected_index(value, &thresholds, icon_set.reverse)?;
  let icon = if let Some(custom) = icon_set.custom_icons.as_ref() {
    custom.get(selected).copied().flatten().and_then(|icon| {
      (icon.icon_index < icon.icon_set.icon_count()).then_some((icon.icon_set, icon.icon_index))
    })
  } else {
    Some((icon_set.icon_set, selected))
  };
  Some(CalcPrintIconSet {
    icon,
    show_value: icon_set.show_value,
  })
}

fn icon_set_selected_index(value: f64, thresholds: &[(f64, bool)], reverse: bool) -> Option<usize> {
  let mut selected = thresholds
    .iter()
    .enumerate()
    .filter(|(_, (threshold, greater_than_or_equal))| {
      if *greater_than_or_equal {
        value >= *threshold
      } else {
        value > *threshold
      }
    })
    .map(|(index, _)| index)
    .next_back()?;
  if reverse {
    selected = thresholds.len() - 1 - selected;
  }
  Some(selected)
}

#[derive(Clone, Copy)]
struct ConditionalThresholdContext<'a> {
  import: &'a ExcelImport,
  sheet: &'a CalcSheet,
  base: CellAddress,
  address: CellAddress,
  minimum: f64,
  maximum: f64,
  sorted_values: &'a [f64],
}

fn conditional_threshold_value(
  threshold_type: super::sheet_conditions::IconSetThresholdType,
  source: Option<&str>,
  context: ConditionalThresholdContext<'_>,
) -> Option<f64> {
  use super::sheet_conditions::IconSetThresholdType;

  let numeric = || source?.parse::<f64>().ok();
  match threshold_type {
    IconSetThresholdType::Number => numeric(),
    IconSetThresholdType::Percent => numeric()
      .map(|percent| context.minimum + (context.maximum - context.minimum) * percent / 100.0),
    IconSetThresholdType::Maximum | IconSetThresholdType::AutomaticMaximum => Some(context.maximum),
    IconSetThresholdType::Minimum | IconSetThresholdType::AutomaticMinimum => Some(context.minimum),
    IconSetThresholdType::Formula => super::formula::evaluate_relative_formula_as_number(
      context.import,
      context.sheet,
      source?,
      context.base,
      context.address,
    ),
    IconSetThresholdType::Percentile => {
      let percentile = numeric()?.clamp(0.0, 100.0) / 100.0;
      let mut values = context.sorted_values.to_vec();
      ooxmlsdk_formula::calc::statistics::percentile_sorted(
        &mut values,
        percentile,
        ooxmlsdk_formula::calc::statistics::PercentileKind::Inc,
      )
    }
  }
}

pub(super) fn conditional_rules_for_cell(
  sheet: &CalcSheet,
  address: CellAddress,
) -> Vec<(
  &[CellRange],
  &super::sheet_conditions::ConditionalFormatRuleModel,
)> {
  let mut rules = sheet
    .metrics
    .conditions
    .conditional_formats
    .iter()
    .filter(|format| conditional_format_contains_cell(format, address))
    .flat_map(|format| {
      format
        .rules
        .iter()
        .map(move |rule| (format.ranges.as_slice(), rule))
    })
    .collect::<Vec<_>>();
  rules.sort_by_key(|(_, rule)| rule.priority);
  rules
}

fn conditional_format_contains_cell(
  format: &super::sheet_conditions::ConditionalFormatModel,
  address: CellAddress,
) -> bool {
  conditional_references_contain_cell(&format.ranges, address)
}

fn conditional_references_contain_cell(references: &[CellRange], address: CellAddress) -> bool {
  references.iter().any(|range| range.contains(address))
}

pub(super) fn conditional_numeric_rule_matches(
  import: &ExcelImport,
  sheet: &CalcSheet,
  references: &[CellRange],
  rule: &super::sheet_conditions::ConditionalFormatRuleModel,
  address: CellAddress,
  value: f64,
  cache: &mut ConditionalFormatEvalCache,
) -> bool {
  match rule.rule_type {
    x::ConditionalFormatValues::UniqueValues | x::ConditionalFormatValues::DuplicateValues => {
      cache.matches_duplicate_rule(sheet, references, address, rule.rule_type)
    }
    x::ConditionalFormatValues::Top10 => {
      conditional_top10_matches(sheet, references, rule, address, value, cache)
    }
    x::ConditionalFormatValues::AboveAverage => {
      conditional_average_matches(sheet, references, rule, address, value, cache)
    }
    x::ConditionalFormatValues::CellIs => {
      conditional_cell_is_matches(import, sheet, references, rule, address)
    }
    x::ConditionalFormatValues::Expression => {
      conditional_expression_matches(import, sheet, references, rule, address)
    }
    _ => false,
  }
}

fn conditional_top10_matches(
  sheet: &CalcSheet,
  references: &[CellRange],
  rule: &super::sheet_conditions::ConditionalFormatRuleModel,
  address: CellAddress,
  value: f64,
  cache: &mut ConditionalFormatEvalCache,
) -> bool {
  let Some(range) = conditional_reference_range(references, address) else {
    return false;
  };
  let stats = cache.stats_for_range(sheet, range);
  let values = &stats.sorted_values;
  if values.is_empty() {
    return false;
  }
  let mut rank = (rule.rank.unwrap_or(10) as usize).max(1);
  if rule.percent {
    // Excel truncates a percentage rank before selecting the cutoff, with
    // at least one numeric value. Twenty-one values at ten percent select
    // two; ties at that cutoff remain included by the comparisons below.
    rank = ((values.len() as f64 * rank as f64 / 100.0).floor() as usize).max(1);
  }
  rank = rank.min(values.len());
  if rule.bottom {
    value <= values[rank - 1]
  } else {
    value >= values[values.len() - rank]
  }
}

fn conditional_average_matches(
  sheet: &CalcSheet,
  references: &[CellRange],
  rule: &super::sheet_conditions::ConditionalFormatRuleModel,
  address: CellAddress,
  value: f64,
  cache: &mut ConditionalFormatEvalCache,
) -> bool {
  let Some(range) = conditional_reference_range(references, address) else {
    return false;
  };
  let Some(average) = cache.stats_for_range(sheet, range).average else {
    return false;
  };
  let equal = rule.equal_average;
  if rule.above_average {
    value > average || (equal && (value - average).abs() <= f64::EPSILON)
  } else {
    value < average || (equal && (value - average).abs() <= f64::EPSILON)
  }
}

pub(super) fn conditional_cell_is_matches(
  import: &ExcelImport,
  sheet: &CalcSheet,
  references: &[CellRange],
  rule: &super::sheet_conditions::ConditionalFormatRuleModel,
  address: CellAddress,
) -> bool {
  let Some(first) = rule.formulas.first() else {
    return false;
  };
  let Some(base) = conditional_format_base_address(references, address) else {
    return false;
  };
  // Office cellIs compares the underlying typed cell value. Numbers, text
  // and logical values keep their ordinary formula comparison ordering;
  // TRUE is not numeric 1 or the string "TRUE". A blank reference can compare
  // equal to either zero or FALSE, while errors never receive the format.
  // Translate the cell reference from the same sqref origin as the limits,
  // preserving relative/mixed references and recalculated formula types.
  let mut column = base.col;
  let mut value = String::new();
  while column > 0 {
    column -= 1;
    value.insert(0, (b'A' + (column % 26) as u8) as char);
    column /= 26;
  }
  value.push_str(&base.row.to_string());
  let first = first.trim().trim_start_matches('=');
  let compare = |operator| format!("{value}{operator}({first})");
  let predicate = match rule.operator.unwrap_or_default() {
    x::ConditionalFormattingOperatorValues::Equal => compare("="),
    x::ConditionalFormattingOperatorValues::NotEqual => compare("<>"),
    x::ConditionalFormattingOperatorValues::LessThan => compare("<"),
    x::ConditionalFormattingOperatorValues::LessThanOrEqual => compare("<="),
    x::ConditionalFormattingOperatorValues::GreaterThan => compare(">"),
    x::ConditionalFormattingOperatorValues::GreaterThanOrEqual => compare(">="),
    x::ConditionalFormattingOperatorValues::Between
    | x::ConditionalFormattingOperatorValues::NotBetween => {
      let Some(second) = rule.formulas.get(1) else {
        return false;
      };
      let second = second.trim().trim_start_matches('=');
      let between = format!(
        "OR(AND({value}>=({first}),{value}<=({second})),AND({value}>=({second}),{value}<=({first})))"
      );
      if rule.operator == Some(x::ConditionalFormattingOperatorValues::NotBetween) {
        format!("NOT({between})")
      } else {
        between
      }
    }
    _ => return false,
  };
  super::formula::evaluate_relative_formula_as_condition(
    import,
    sheet,
    &format!("IFERROR({predicate},FALSE())"),
    base,
    address,
  )
}

pub(super) fn conditional_text_rule_matches(
  import: &ExcelImport,
  sheet: &CalcSheet,
  rule: &super::sheet_conditions::ConditionalFormatRuleModel,
  address: CellAddress,
) -> bool {
  // ECMA-376 §18.18.12 defines these predicates using SEARCH, LEFT/RIGHT
  // comparisons and LEN(TRIM()). Reuse formula semantics for case handling,
  // wildcard escapes, numeric coercion and errors; formatted display text
  // must not replace the underlying cell value. A1 is a relative placeholder
  // translated by the existing evaluator to the cell currently being styled.
  let predicate = match rule.rule_type {
    x::ConditionalFormatValues::ContainsBlanks => "LEN(TRIM(A1))=0".to_string(),
    x::ConditionalFormatValues::NotContainsBlanks => "LEN(TRIM(A1))>0".to_string(),
    kind => {
      let Some(text) = rule.text.as_deref() else {
        return false;
      };
      let text = format!("\"{}\"", text.replace('"', "\"\""));
      match kind {
        x::ConditionalFormatValues::ContainsText => format!("NOT(ISERROR(SEARCH({text},A1)))"),
        x::ConditionalFormatValues::NotContainsText => format!("ISERROR(SEARCH({text},A1))"),
        x::ConditionalFormatValues::BeginsWith => format!("LEFT(A1,LEN({text}))={text}"),
        x::ConditionalFormatValues::EndsWith => format!("RIGHT(A1,LEN({text}))={text}"),
        _ => return false,
      }
    }
  };
  super::formula::evaluate_relative_formula_as_condition(
    import,
    sheet,
    &predicate,
    CellAddress { col: 1, row: 1 },
    address,
  )
}

pub(super) fn conditional_expression_matches(
  import: &ExcelImport,
  sheet: &CalcSheet,
  references: &[CellRange],
  rule: &super::sheet_conditions::ConditionalFormatRuleModel,
  address: CellAddress,
) -> bool {
  let Some(formula) = rule.formulas.first() else {
    return false;
  };
  let Some(base) = conditional_format_base_address(references, address) else {
    return false;
  };
  super::formula::evaluate_relative_formula_as_condition(import, sheet, formula, base, address)
}

fn conditional_format_base_address(
  references: &[CellRange],
  address: CellAddress,
) -> Option<CellAddress> {
  if !conditional_references_contain_cell(references, address) {
    return None;
  }
  // Excel anchors the formula at the top-left corner of the bounding range.
  // In the native A7/B2 controls, A2 is the origin in either sqref order,
  // even though neither component contains A2.
  references
    .iter()
    .copied()
    .reduce(CellRange::union)
    .map(|range| range.start)
}

fn conditional_reference_range(
  references: &[CellRange],
  address: CellAddress,
) -> Option<CellRange> {
  references
    .iter()
    .find(|range| range.contains(address))
    .copied()
}

#[derive(Debug, Default)]
pub(super) struct ConditionalFormatEvalCache {
  ranges: HashMap<CellRange, ConditionalRangeStats>,
  duplicates: HashMap<Vec<CellRange>, HashMap<CellAddress, bool>>,
}

pub(super) fn conditional_statistical_cell_value(
  text: &str,
  data_type: Option<x::CellValues>,
) -> Option<f64> {
  // Statistical rules operate on numeric cells, not text that merely parses
  // as a number or a boolean's serialized 0/1. Use the same population for
  // thresholds and for selecting the cells that receive the visual format.
  if !matches!(data_type, None | Some(x::CellValues::Number)) {
    return None;
  }
  text.parse::<f64>().ok().filter(|value| value.is_finite())
}

#[derive(Debug)]
struct ConditionalRangeStats {
  sorted_values: Vec<f64>,
  average: Option<f64>,
}

impl ConditionalFormatEvalCache {
  pub(super) fn matches_duplicate_rule(
    &mut self,
    sheet: &CalcSheet,
    references: &[CellRange],
    address: CellAddress,
    rule_type: x::ConditionalFormatValues,
  ) -> bool {
    if !self.duplicates.contains_key(references) {
      self.duplicates.insert(
        references.to_vec(),
        super::conditional_duplicates::evaluate(sheet, references),
      );
    }
    self.duplicates[references]
      .get(&address)
      .is_some_and(|&duplicate| {
        duplicate == (rule_type == x::ConditionalFormatValues::DuplicateValues)
      })
  }

  fn stats_for_range(&mut self, sheet: &CalcSheet, range: CellRange) -> &ConditionalRangeStats {
    self.ranges.entry(range).or_insert_with(|| {
      // Above-average and top/bottom rules use one invariant population for
      // every cell in the same sqref. Calc's conditional format evaluation
      // likewise evaluates the range aggregate independently of the current
      // cell; cache that aggregate instead of rescanning and sorting the
      // worksheet once per formatted cell.
      let mut values = sheet
        .rows
        .iter()
        .flat_map(|row| row.cells.iter())
        .filter_map(|cell| {
          let address = cell.address()?;
          range
            .contains(address)
            .then(|| conditional_statistical_cell_value(&cell.display_text, cell.data_type))
            .flatten()
        })
        .collect::<Vec<_>>();
      let average = (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64);
      values.sort_by(|left, right| left.total_cmp(right));
      ConditionalRangeStats {
        sorted_values: values,
        average,
      }
    })
  }
}

fn pivot_display_text(
  sheet: &CalcSheet,
  address: CellAddress,
  text: String,
  excel_output: bool,
  strings: &'static OfficeStringCatalog,
) -> String {
  if excel_output {
    // Worksheet import applies supported Excel refreshes before calculation.
    // The no-UI path retains the legacy DataPilot caption rules.
    return text;
  }
  if let Some(text) = pivot_page_field_display_text(sheet, address, strings) {
    return text;
  }
  let Some(pivot) = pivot_table_for_cell(sheet, address) else {
    return text;
  };
  // A PivotTable without refreshOnLoad keeps the materialized worksheet
  // report authoritative.  Its captions are persisted application strings,
  // and opening the workbook for fixed output does not turn absence of an
  // explicit UI locale into permission to regenerate or translate them.
  // Reconstruct DataPilot captions only for the same refresh path that moves
  // the cached cells into freshly calculated output geometry.
  if !pivot.rebuild_on_load {
    return text;
  }
  if super::pivot::pivot_render_geometry(pivot)
    .result_range
    .contains(address)
  {
    if pivot.show_missing && text.is_empty() {
      return pivot.missing_caption.clone().unwrap_or_default();
    }
    if pivot.show_error && is_spreadsheet_error_text(text.as_str()) {
      return pivot.error_caption.clone().unwrap_or_default();
    }
  }
  // field/member result captions from the imported pivot source instead of
  // keeping Excel's persisted generic "Row Labels"/"(blank)" strings.
  if pivot.calculated_only_data_fields {
    let table_start = pivot.output_geometry.table_start;
    if address == table_start
      && let Some(label) = pivot_row_label_text(pivot)
    {
      return label;
    }
    if address.row == table_start.row && address.col > table_start.col {
      return strings.pivot_empty().to_string();
    }
  }
  if is_pivot_row_labels_caption(pivot, text.as_str()) {
    return pivot_row_caption_text(pivot, text.as_str(), strings);
  }
  if is_pivot_column_labels_caption(pivot, text.as_str()) {
    return pivot_column_label_text(pivot, strings).unwrap_or(text);
  }
  if let Some(data_layout_caption) =
    pivot_data_layout_caption_text(pivot, address, text.as_str(), strings)
  {
    return data_layout_caption;
  }
  if address.col == pivot.output_geometry.data_start.col
    && address.row == pivot.output_geometry.data_start.row.saturating_sub(1)
    && let Some(name) = pivot.data_field_names.first()
    && name
      .strip_suffix(text.as_str())
      .is_some_and(|prefix| prefix.ends_with(" - "))
  {
    return name.clone();
  }
  match text.as_str() {
    value
      if pivot
        .grand_total_caption
        .as_deref()
        .is_some_and(|caption| caption == value) =>
    {
      value.to_string()
    }
    "Grand Total" => pivot_grand_total_caption(pivot, strings),
    "Gesamtergebnis"
    | "Végösszeg"
    | "\u{041e}\u{0431}\u{0449}\u{0438}\u{0439} \u{0438}\u{0442}\u{043e}\u{0433}" => {
      pivot_grand_total_caption(pivot, strings)
    }
    "Total general" => pivot_grand_total_caption(pivot, strings),
    "Total" => pivot.data_field_names.first().cloned().unwrap_or(text),
    "(blank)" => strings.pivot_empty().to_string(),
    "N.év1" => "Q1".to_string(),
    "N.év2" => "Q2".to_string(),
    "N.év3" => "Q3".to_string(),
    "N.év4" => "Q4".to_string(),
    _ => {
      let total_suffix = format!(" {}", strings.pivot_total());
      if let Some(prefix) = text
        .strip_suffix(total_suffix.as_str())
        .filter(|prefix| !prefix.is_empty())
      {
        format!("{prefix} {}", strings.pivot_result())
      } else {
        text
      }
    }
  }
}

fn pivot_data_layout_caption_text(
  pivot: &super::pivot::PivotTableModel,
  address: CellAddress,
  text: &str,
  strings: &'static OfficeStringCatalog,
) -> Option<String> {
  if text != pivot.data_caption.as_str() {
    return None;
  }
  let caption = if pivot.data_caption == "Values" || pivot.data_caption.is_empty() {
    strings.pivot_data()
  } else {
    pivot.data_caption.as_str()
  };
  if pivot
    .row_field_indexes
    .iter()
    .position(|index| *index == -2)
    .is_some_and(|position| {
      // persisted dataCaption when the row-axis data layout still has a row
      // grand-total result; when row grand totals are disabled, the emitted
      // FieldCell caption comes from the data-layout dimension.
      !pivot.row_grand_totals
        && address.row == pivot.output_geometry.data_start.row.saturating_sub(1)
        && address.col == pivot.output_geometry.table_start.col + position as u32
    })
  {
    return Some(caption.to_string());
  }
  if pivot
    .column_field_indexes
    .iter()
    .position(|index| *index == -2)
    .is_some_and(|position| {
      !pivot.column_grand_totals
        && address.col == pivot.output_geometry.data_start.col + position as u32
        && address.row == pivot.output_geometry.table_start.row
    })
  {
    return Some(caption.to_string());
  }
  None
}

fn pivot_page_field_display_text(
  sheet: &CalcSheet,
  address: CellAddress,
  strings: &'static OfficeStringCatalog,
) -> Option<String> {
  for pivot in &sheet.resources.pivot_tables.tables {
    if !pivot.rebuild_on_load {
      continue;
    }
    let page_fields = &pivot.page_field_models;
    if page_fields.is_empty() {
      continue;
    }
    let output_start = pivot.output_geometry.output_start;
    let first_page_row = output_start.row;
    let Some(page_field_index) = address
      .row
      .checked_sub(first_page_row)
      .map(|index| index as usize)
    else {
      continue;
    };
    if page_field_index >= page_fields.len() {
      continue;
    }
    let page_field = &page_fields[page_field_index];
    if address.col == output_start.col {
      return Some(page_field.field_name.clone());
    }
    if address.col == output_start.col + 1 {
      return Some(pivot_page_field_value_text(&page_field.value, strings));
    }
  }
  None
}

fn pivot_page_field_value_text(
  value: &super::pivot::PivotPageFieldValue,
  strings: &'static OfficeStringCatalog,
) -> String {
  match value {
    super::pivot::PivotPageFieldValue::All => strings.pivot_all().to_string(),
    super::pivot::PivotPageFieldValue::Multiple => strings.pivot_multiple().to_string(),
    super::pivot::PivotPageFieldValue::Member(text) if text.is_empty() => {
      strings.pivot_empty().to_string()
    }
    super::pivot::PivotPageFieldValue::Member(text) => text.clone(),
  }
}

fn is_pivot_row_labels_caption(pivot: &super::pivot::PivotTableModel, text: &str) -> bool {
  if pivot
    .row_header_caption
    .as_deref()
    .is_some_and(|caption| caption == text)
  {
    return true;
  }
  matches!(
    text,
    "Row Labels"
      | "Sorcímkék"
      | "Zeilenbeschriftungen"
      | "\u{041d}\u{0430}\u{0437}\u{0432}\u{0430}\u{043d}\u{0438}\u{044f} \u{0441}\u{0442}\u{0440}\u{043e}\u{043a}"
  )
}

fn is_pivot_column_labels_caption(pivot: &super::pivot::PivotTableModel, text: &str) -> bool {
  pivot
    .column_header_caption
    .as_deref()
    .is_some_and(|caption| caption == text)
    || matches!(
      text,
      "Column Labels" | "Spaltenbeschriftungen" | "Oszlopcímkék"
    )
}

fn pivot_grand_total_caption(
  pivot: &super::pivot::PivotTableModel,
  strings: &'static OfficeStringCatalog,
) -> String {
  pivot
    .grand_total_caption
    .clone()
    .unwrap_or_else(|| format!("{} {}", strings.pivot_total(), strings.pivot_result()))
}

fn is_spreadsheet_error_text(text: &str) -> bool {
  text.starts_with('#') && (text.ends_with('!') || text.ends_with('?') || text == "#N/A")
}

fn pivot_table_for_cell(
  sheet: &CalcSheet,
  address: CellAddress,
) -> Option<&super::pivot::PivotTableModel> {
  sheet.resources.pivot_tables.tables.iter().find(|pivot| {
    super::pivot::pivot_render_geometry(pivot)
      .table_range
      .contains(address)
  })
}

fn pivot_row_label_text(pivot: &super::pivot::PivotTableModel) -> Option<String> {
  if pivot.row_field_names.is_empty() {
    return None;
  }
  if pivot.compact && pivot.row_field_names.len() > 1 {
    return None;
  }
  Some(pivot.row_field_names.join(" "))
}

fn pivot_row_caption_text(
  pivot: &super::pivot::PivotTableModel,
  text: &str,
  strings: &'static OfficeStringCatalog,
) -> String {
  if let Some(caption) = pivot
    .row_header_caption
    .as_ref()
    .filter(|caption| !caption.is_empty())
  {
    return caption.clone();
  }
  pivot_row_label_text(pivot).unwrap_or_else(|| {
    // generic compact-layout row caption when multiple row fields share one
    // output column, while localized persisted captions are imported through
    // the DataPilot source as the generic "Row Labels" text.
    if pivot.compact && pivot.row_field_names.len() > 1 {
      strings.pivot_row_labels().to_string()
    } else {
      text.to_string()
    }
  })
}

fn pivot_column_label_text(
  pivot: &super::pivot::PivotTableModel,
  strings: &'static OfficeStringCatalog,
) -> Option<String> {
  pivot
    .column_header_caption
    .as_ref()
    .filter(|caption| !caption.is_empty())
    .cloned()
    .or_else(|| (!pivot.column_field_names.is_empty()).then(|| pivot.column_field_names.join(" ")))
    .or_else(|| Some(strings.pivot_column_labels().to_string()))
}

fn pivot_header_number_format_code<'a>(
  import: &'a ExcelImport,
  sheet: &CalcSheet,
  address: CellAddress,
) -> Option<&'a str> {
  let pivot = pivot_table_for_cell(sheet, address)?;
  // Field number formats belong to the reconstructed DataPilot output.  For
  // a non-refreshing PivotTable the persisted worksheet cell XF is the
  // visible Office result and may intentionally differ from the cache field.
  if !pivot.rebuild_on_load {
    return None;
  }
  let geometry = super::pivot::pivot_render_geometry(pivot);
  if address.row >= geometry.data_start.row
    && address.col >= geometry.table_range.start.col
    && address.col < geometry.data_start.col
  {
    let field_index = address.col.saturating_sub(geometry.table_range.start.col) as usize;
    return pivot
      .row_field_number_format_ids
      .get(field_index)
      .and_then(|id| id.and_then(|id| import.styles.number_format_code(id)));
  }
  if address.col >= geometry.data_start.col
    && address.row >= geometry.table_range.start.row + pivot.output_geometry.header_rows
    && address.row < geometry.data_start.row
  {
    let field_index = address
      .row
      .saturating_sub(geometry.table_range.start.row + pivot.output_geometry.header_rows)
      as usize;
    return pivot
      .column_field_number_format_ids
      .get(field_index)
      .and_then(|id| id.and_then(|id| import.styles.number_format_code(id)));
  }
  None
}

fn pivot_data_cell_text_override(sheet: &CalcSheet, address: CellAddress) -> Option<&str> {
  sheet
    .resources
    .pivot_tables
    .tables
    .iter()
    .filter(|pivot| pivot.rebuild_on_load)
    .flat_map(|pivot| pivot.data_cell_text_overrides.iter())
    .find(|override_text| override_text.address == address)
    .map(|override_text| override_text.text.as_str())
}

pub(crate) fn rendered_number_text(
  raw: &str,
  format_code: Option<&str>,
  data_type: Option<
    ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::CellValues,
  >,
  date_1904: bool,
) -> (String, NumberFormatRenderState) {
  rendered_number_text_for_locale(
    raw,
    format_code,
    data_type,
    DateSystem::excel_compatible(date_1904),
    None,
  )
}

pub(crate) fn rendered_number_text_for_locale(
  raw: &str,
  format_code: Option<&str>,
  data_type: Option<
    ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::CellValues,
  >,
  date_system: DateSystem,
  format_locale: Option<&str>,
) -> (String, NumberFormatRenderState) {
  match data_type {
    Some(ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::CellValues::Boolean) => {
      return formatted_logical_text(office_boolean_text(None, boolean_raw_value(raw)), format_code);
    }
    Some(ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::CellValues::Error) => {
      return (raw.to_string(), NumberFormatRenderState::Error);
    }
    Some(ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::CellValues::String)
    | Some(ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::CellValues::InlineString)
    | Some(ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::CellValues::SharedString) => {
      return (format_text_picture(raw, format_code), NumberFormatRenderState::Text);
    }
    _ => {}
  }

  let format_code = if let Some(format_code) = format_code {
    format_code
  } else if raw
    .parse::<f64>()
    .ok()
    .is_some_and(|value| value.is_finite())
  {
    "General"
  } else {
    return (raw.to_string(), NumberFormatRenderState::Raw);
  };
  if format_code.eq_ignore_ascii_case("General") {
    return (
      raw
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(format_general_number)
        .unwrap_or_else(|| raw.to_string()),
      NumberFormatRenderState::General,
    );
  }
  if format_code == "@" {
    return (raw.to_string(), NumberFormatRenderState::Text);
  }
  let Some(value) = raw.parse::<f64>().ok() else {
    return (
      raw.to_string(),
      NumberFormatRenderState::UnsupportedFormatCode,
    );
  };
  let sections = split_number_format_sections(format_code);
  let Some(section_index) = number_format_section_index(&sections, value) else {
    if let Some(number) = numeric_general_fallback(&sections, value) {
      return (
        format_general_number(number),
        NumberFormatRenderState::General,
      );
    }
    return (
      raw.to_string(),
      NumberFormatRenderState::UnsupportedFormatCode,
    );
  };
  let section = sections[section_index];
  let numerals = SpreadsheetNumerals::for_format(format_code);
  let selected_amount = || selected_numeric_section(&sections, section_index, value).0;
  if section.contains('[')
    && let Some(text) = format_dbnum_general(selected_amount(), section, format_locale)
  {
    return (text, NumberFormatRenderState::Number);
  }
  let cleaned_section = strip_number_format_markers(section);
  if sections.len() > 1 && cleaned_section.is_empty() {
    // An explicitly skipped numeric section suppresses the displayed value
    // (ECMA-376 18.8.31). For example, m/d/yyyy;; hides zero dates in Office.
    // Keep the numeric cell and its formatting so fills/borders still render.
    return (String::new(), NumberFormatRenderState::Number);
  }
  if cleaned_section.eq_ignore_ascii_case("General") {
    return (
      format_general_number(value),
      NumberFormatRenderState::General,
    );
  }
  if let Some(text) = literal_number_format_section(&cleaned_section) {
    // A literal number format changes the displayed text, not the cell's
    // value type. Even a number displayed as "TRUE" remains right-aligned
    // under General; only an actual boolean cell is centered.
    return (text, NumberFormatRenderState::Number);
  }
  let date_1904 = date_system == DateSystem::Date1904;
  if cleaned_section.contains('[') {
    let amount = selected_amount();
    let calendar_language = std::cell::OnceCell::new();
    match format_elapsed_time_with_numerals(
      amount,
      &cleaned_section,
      date_system,
      !date_1904 && value < 0.0,
      numerals,
      |serial, symbol, width| {
        let picture: String = std::iter::repeat_n(symbol, width).collect();
        let language = calendar_language
          .get_or_init(|| crate::field_datetime::spreadsheet_date_picture_language(section));
        format_serial_date_time_with_language(
          serial as f64,
          &picture,
          date_system,
          format_locale,
          language.as_deref(),
          SpreadsheetNumerals::default(),
        )
      },
    ) {
      Ok(Some(text)) => return (text, NumberFormatRenderState::ElapsedTime),
      Ok(None) => {}
      Err(DateTimeFormatError::InvalidDate) => {
        return (raw.to_string(), NumberFormatRenderState::InvalidDate);
      }
      Err(DateTimeFormatError::InvalidFormat) => {
        return (
          raw.to_string(),
          NumberFormatRenderState::UnsupportedFormatCode,
        );
      }
    }
  }
  let format = NumberFormatPattern::parse_section(section, section_index == 1);
  if format.date_time {
    if date_1904 || value >= 0.0 {
      let amount = selected_amount();
      if let Some(mut text) = format_serial_date_time_with_language(
        amount.abs(),
        section,
        date_system,
        format_locale,
        None,
        numerals,
      ) {
        if amount < 0.0 {
          text.insert(0, '-');
        }
        return (text, NumberFormatRenderState::DateTime);
      }
    }
    return (raw.to_string(), NumberFormatRenderState::InvalidDate);
  }
  if format.numeric {
    return (
      format_decimal_value(value, &format, numerals),
      if format.percent {
        NumberFormatRenderState::Percent
      } else {
        NumberFormatRenderState::Number
      },
    );
  }
  (
    raw.to_string(),
    NumberFormatRenderState::UnsupportedFormatCode,
  )
}

fn numeric_format_color(
  code: &str,
  raw: &str,
  data_type: Option<x::CellValues>,
  styles: &super::styles::StylesCatalog,
) -> Option<NumberFormatColor> {
  if !code.contains('[') {
    return None;
  }
  if matches!(
    data_type,
    Some(
      x::CellValues::Boolean
        | x::CellValues::Error
        | x::CellValues::String
        | x::CellValues::InlineString
        | x::CellValues::SharedString
        | x::CellValues::Date
    )
  ) {
    return None;
  }
  let value = raw.parse::<f64>().ok().filter(|value| value.is_finite())?;
  let sections = split_number_format_sections(code);
  let selected = number_format_section_index(&sections, value)?;
  let section_color = |section: &str| {
    let marker = super::styles::number_format_color_marker(section)?;
    styles.number_format_color(marker)
  };
  if let Some(color) = section_color(sections[selected]) {
    return Some(NumberFormatColor::Explicit(color));
  }
  // A colored format owns the numeric font color even when the selected
  // section is uncolored. Excel then retains the cell's font color.
  sections
    .iter()
    .any(|section| section_color(section).is_some())
    .then_some(NumberFormatColor::CellFont)
}

fn number_layout_atom(atom: &NumberFormatAtom) -> NumberFormatLayoutItem {
  match *atom {
    NumberFormatAtom::Literal(ch) | NumberFormatAtom::Syntax(ch) => {
      NumberFormatLayoutItem::Text(ch.to_string())
    }
    NumberFormatAtom::Reserve(ch) => NumberFormatLayoutItem::Reserve(ch),
    NumberFormatAtom::Fill(ch) => NumberFormatLayoutItem::Fill(ch),
  }
}

fn coalesce_number_layout(items: Vec<NumberFormatLayoutItem>) -> Vec<NumberFormatLayoutItem> {
  let mut result = Vec::new();
  for item in items {
    if let NumberFormatLayoutItem::Text(text) = &item {
      if text.is_empty() {
        continue;
      }
      if let Some(NumberFormatLayoutItem::Text(previous)) = result.last_mut() {
        previous.push_str(text);
        continue;
      }
    }
    result.push(item);
  }
  result
}

pub(super) fn number_format_layout(
  raw: &str,
  code: &str,
  state: NumberFormatRenderState,
) -> Option<Vec<NumberFormatLayoutItem>> {
  if !matches!(
    state,
    NumberFormatRenderState::Number
      | NumberFormatRenderState::Percent
      | NumberFormatRenderState::Text
      | NumberFormatRenderState::Boolean
  ) {
    return None;
  }
  let needs_layout = |atoms: &[NumberFormatAtom]| {
    atoms.iter().any(|atom| {
      matches!(
        atom,
        NumberFormatAtom::Reserve(_) | NumberFormatAtom::Fill(_) | NumberFormatAtom::Syntax('?')
      )
    }) && atoms
      .iter()
      .filter(|atom| matches!(atom, NumberFormatAtom::Fill(_)))
      .count()
      <= 1
  };
  if matches!(
    state,
    NumberFormatRenderState::Text | NumberFormatRenderState::Boolean
  ) {
    let picture = text_number_format_picture(code)?;
    return needs_layout(&picture).then(|| {
      coalesce_number_layout(
        picture
          .iter()
          .map(|atom| {
            if matches!(atom, NumberFormatAtom::Syntax('@')) {
              NumberFormatLayoutItem::Text(raw.to_string())
            } else {
              number_layout_atom(atom)
            }
          })
          .collect(),
      )
    });
  }
  let sections = split_number_format_sections(code);
  let value = raw.parse::<f64>().ok().filter(|value| value.is_finite())?;
  let index = number_format_section_index(&sections, value)?;
  let section = strip_number_format_markers(sections[index]);
  let atoms = number_format_atoms(&section)?;
  // Escaped blanks at the edges occupy glyph advances, even when this
  // section has no underscore or fill directive. The plain decimal
  // formatter trims its result for the cell value.
  if !needs_layout(&atoms)
    && !matches!(atoms.first(), Some(NumberFormatAtom::Literal(' ')))
    && !matches!(atoms.last(), Some(NumberFormatAtom::Literal(' ')))
  {
    return None;
  }
  let pattern = NumberFormatPattern::parse_section(&section, index == 1);
  let numerals = SpreadsheetNumerals::for_format(code);
  if pattern.date_time
    || pattern.scientific.is_some()
    || atoms
      .iter()
      .any(|atom| matches!(atom, NumberFormatAtom::Syntax('@' | '[' | ']')))
  {
    return None;
  }
  if atoms.contains(&NumberFormatAtom::Syntax('/')) {
    let items = pattern.fraction(pattern.scaled(value), numerals)?;
    return Some(coalesce_number_layout(
      items.iter().map(number_layout_atom).collect(),
    ));
  }
  let digit = |atom: &NumberFormatAtom| matches!(atom, NumberFormatAtom::Syntax('0' | '#' | '?'));
  let Some(first) = atoms.iter().position(digit) else {
    return Some(coalesce_number_layout(
      atoms.iter().map(number_layout_atom).collect(),
    ));
  };
  let last = atoms.iter().rposition(digit)?;
  let decimal = atoms[..=last]
    .iter()
    .position(|atom| matches!(atom, NumberFormatAtom::Syntax('.')));
  let integer_end = decimal.unwrap_or(last + 1);
  let integer_start = first.min(integer_end);
  let integer_atoms = &atoms[integer_start..integer_end];
  let fraction_atoms = decimal.map_or(&[][..], |index| &atoms[index + 1..=last]);
  let decimals = fraction_atoms.iter().filter(|atom| digit(atom)).count();
  if decimals > 30 {
    return None;
  }
  let scaled = pattern.scaled(value).abs();
  let formatted = format_fixed_decimal_magnitude(scaled, decimals);
  let (integer, fraction) = formatted.split_once('.').unwrap_or((&formatted, ""));
  let required_integer = integer_atoms
    .iter()
    .filter(|atom| matches!(atom, NumberFormatAtom::Syntax('0')))
    .count();
  let integer = if integer == "0" && required_integer == 0 {
    String::new()
  } else {
    format!("{integer:0>required_integer$}")
  };
  let mut result = Vec::new();
  if value < 0.0 && index != 1 {
    result.push(NumberFormatLayoutItem::Text("-".into()));
  }
  result.extend(atoms[..integer_start].iter().map(number_layout_atom));
  let grouped = integer_atoms
    .iter()
    .any(|atom| matches!(atom, NumberFormatAtom::Syntax(',')))
    && integer_atoms
      .iter()
      .all(|atom| matches!(atom, NumberFormatAtom::Syntax('0' | '#' | '?' | ',')));
  if grouped {
    let missing = integer_atoms
      .iter()
      .filter(|atom| digit(atom))
      .count()
      .saturating_sub(integer.len());
    let spaces = integer_atoms
      .iter()
      .filter(|atom| matches!(atom, NumberFormatAtom::Syntax('?')))
      .count()
      .min(missing);
    result.extend(std::iter::repeat_n(
      NumberFormatLayoutItem::Reserve(numerals.digit('0')),
      spaces,
    ));
    result.push(NumberFormatLayoutItem::Text(
      numerals.format(group_integer(&integer)).into_owned(),
    ));
  } else {
    let mut digits = integer.chars().rev();
    let mut reversed = Vec::new();
    for atom in integer_atoms.iter().rev() {
      match atom {
        NumberFormatAtom::Syntax('0' | '#' | '?') => {
          if let Some(ch) = digits.next() {
            reversed.push(NumberFormatLayoutItem::Text(numerals.digit(ch).to_string()));
          } else if matches!(atom, NumberFormatAtom::Syntax('0')) {
            reversed.push(NumberFormatLayoutItem::Text(
              numerals.digit('0').to_string(),
            ));
          } else if matches!(atom, NumberFormatAtom::Syntax('?')) {
            reversed.push(NumberFormatLayoutItem::Reserve(numerals.digit('0')));
          }
        }
        NumberFormatAtom::Syntax(',') => {}
        _ => reversed.push(number_layout_atom(atom)),
      }
    }
    result.push(NumberFormatLayoutItem::Text(
      digits
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|digit| numerals.digit(digit))
        .collect(),
    ));
    result.extend(reversed.into_iter().rev());
  }
  if decimal.is_some() {
    result.push(NumberFormatLayoutItem::Text(".".into()));
    let required = fraction_atoms
      .iter()
      .filter(|atom| digit(atom))
      .enumerate()
      .filter(|(_, atom)| matches!(atom, NumberFormatAtom::Syntax('0')))
      .map(|(index, _)| index + 1)
      .last()
      .unwrap_or(0);
    let significant = fraction
      .bytes()
      .rposition(|ch| ch != b'0')
      .map_or(0, |index| index + 1)
      .max(required);
    let mut digits = fraction.chars().enumerate();
    for atom in fraction_atoms {
      if digit(atom) {
        let (index, ch) = digits.next()?;
        if index < significant {
          result.push(NumberFormatLayoutItem::Text(numerals.digit(ch).to_string()));
        } else if matches!(atom, NumberFormatAtom::Syntax('?')) {
          result.push(NumberFormatLayoutItem::Reserve(numerals.digit('0')));
        }
      } else {
        result.push(number_layout_atom(atom));
      }
    }
  }
  result.extend(
    atoms[last + 1..]
      .iter()
      .skip(pattern.scale_commas)
      .map(number_layout_atom),
  );
  Some(coalesce_number_layout(result))
}

fn formatted_logical_text(label: &str, code: Option<&str>) -> (String, NumberFormatRenderState) {
  // The three numeric sections do not affect logical values. A fourth
  // section or a text placeholder works exactly as it does for a string.
  (
    format_text_picture(label, code),
    NumberFormatRenderState::Boolean,
  )
}

fn format_text_picture(raw: &str, format_code: Option<&str>) -> String {
  format_code
    .filter(|code| *code != "@")
    .and_then(text_number_format_picture)
    .map_or_else(
      || raw.to_string(),
      |picture| {
        let mut text = String::new();
        for atom in picture {
          match atom {
            NumberFormatAtom::Syntax('@') => text.push_str(raw),
            NumberFormatAtom::Syntax(ch) | NumberFormatAtom::Literal(ch) => text.push(ch),
            NumberFormatAtom::Reserve(_) => text.push(' '),
            NumberFormatAtom::Fill(_) => {}
          }
        }
        text
      },
    )
}

fn text_number_format_picture(code: &str) -> Option<Vec<NumberFormatAtom>> {
  if !code.contains(['@', ';']) {
    return None;
  }
  let sections = split_number_format_sections(code);
  let atoms = number_format_atoms(&strip_number_format_markers(sections.last()?))?;
  // A final section with @ also acts as a text picture in shorter formats,
  // including Excel's one-section escaped prefix and suffix.
  (sections.len() == 4 || atoms.contains(&NumberFormatAtom::Syntax('@'))).then_some(atoms)
}

fn literal_number_format_section(section: &str) -> Option<String> {
  let mut output = String::new();
  let mut in_quote = false;
  let mut escaped = false;
  let mut skip_next = false;
  let mut has_literal = false;
  for ch in section.chars() {
    if skip_next {
      skip_next = false;
      continue;
    }
    if escaped {
      output.push(ch);
      escaped = false;
      continue;
    }
    match ch {
      '\\' if !in_quote => {
        escaped = true;
        has_literal = true;
      }
      '"' => {
        in_quote = !in_quote;
        has_literal = true;
      }
      '_' | '*' if !in_quote => skip_next = true,
      _ if in_quote => output.push(ch),
      _ if ch.is_whitespace() => output.push(ch),
      _ => return None,
    }
  }
  if in_quote || escaped || !has_literal && output.is_empty() {
    return None;
  }
  Some(output)
}

#[derive(Clone, Debug, Default)]
struct NumberFormatPattern {
  numeric: bool,
  percent: bool,
  grouping: bool,
  decimals: usize,
  date_time: bool,
  prefix: String,
  suffix: String,
  suppress_negative_sign: bool,
  section: String,
  integer_pattern: String,
  scale_commas: usize,
  scientific: Option<ScientificNumberFormat>,
}

#[derive(Clone, Debug)]
struct ScientificNumberFormat {
  marker: char,
  positive_sign: bool,
  exponent_width: usize,
  mantissa_section: String,
  exponent_suffix: String,
}

fn split_scientific_number_format(section: &str) -> Option<(String, ScientificNumberFormat)> {
  let mut quoted = false;
  let mut escaped = false;
  for (index, ch) in section.char_indices() {
    if escaped {
      escaped = false;
      continue;
    }
    match ch {
      '"' => quoted = !quoted,
      '\\' | '_' | '*' if !quoted => escaped = true,
      'e' | 'E' if !quoted => {
        let rest = &section[index + 1..];
        let sign = rest.chars().next()?;
        if !matches!(sign, '+' | '-') || integer_placeholder_count(&section[..index]) == 0 {
          continue;
        }
        let exponent_width = rest[1..]
          .bytes()
          .take_while(|ch| matches!(*ch, b'0' | b'#'))
          .count();
        if exponent_width == 0 {
          continue;
        }
        let (mantissa_section, _) = strip_trailing_scaling_commas(&section[..index]);
        let suffix = &rest[1 + exponent_width..];
        let mut numeric_section = section[..index].to_string();
        numeric_section.push_str(suffix);
        return Some((
          numeric_section,
          ScientificNumberFormat {
            marker: ch,
            positive_sign: sign == '+',
            exponent_width,
            mantissa_section,
            exponent_suffix: scientific_number_format_suffix(suffix),
          },
        ));
      }
      _ => {}
    }
  }
  None
}

fn scientific_number_format_suffix(section: &str) -> String {
  let mut output = String::new();
  let mut quoted = false;
  let mut chars = section.chars();
  while let Some(ch) = chars.next() {
    match ch {
      '"' => quoted = !quoted,
      '\\' if !quoted => {
        if let Some(literal) = chars.next() {
          output.push(literal);
        }
      }
      '_' | '*' if !quoted => {
        chars.next();
      }
      _ => output.push(ch),
    }
  }
  output
}

impl NumberFormatPattern {
  fn scaled(&self, value: f64) -> f64 {
    let mut value = if self.percent { value * 100.0 } else { value };
    if self.scale_commas > 0 {
      value /= 1000_f64.powi(i32::try_from(self.scale_commas).unwrap_or(i32::MAX));
    }
    value
  }

  fn fraction(&self, scaled: f64, numerals: SpreadsheetNumerals) -> Option<Vec<NumberFormatAtom>> {
    if !self.section.contains('/') {
      return None;
    }
    let amount = if self.suppress_negative_sign {
      scaled.abs()
    } else {
      scaled
    };
    fraction_layout(amount, &number_format_atoms(&self.section)?, numerals)
  }

  fn parse_section(section: &str, suppress_negative_sign: bool) -> Self {
    let cleaned_section = strip_number_format_markers(section);
    let (cleaned_section, scientific) = match split_scientific_number_format(&cleaned_section) {
      Some((section, scientific)) => (section, Some(scientific)),
      None => (cleaned_section, None),
    };
    let (section, scale_commas) = strip_trailing_scaling_commas(&cleaned_section);
    let section = section.as_str();
    let mut pattern = Self {
      suppress_negative_sign,
      section: section.to_string(),
      scale_commas,
      scientific,
      ..Self::default()
    };
    let mut in_quote = false;
    let mut escaped = false;
    let mut skip_next = false;
    let mut emit_next_fill = false;
    let mut after_decimal = false;
    let mut seen_digit = false;
    let mut literal_prefix = true;
    let mut integer_pattern = String::new();
    for ch in section.chars() {
      if skip_next {
        skip_next = false;
        continue;
      }
      if emit_next_fill {
        if !after_decimal && !literal_prefix {
          integer_pattern.push(ch);
        }
        if literal_prefix {
          pattern.prefix.push(ch);
        } else if seen_digit && after_decimal {
          pattern.suffix.push(ch);
        }
        emit_next_fill = false;
        continue;
      }
      if escaped {
        if !after_decimal && !literal_prefix {
          integer_pattern.push('\\');
          integer_pattern.push(ch);
        }
        if literal_prefix {
          pattern.prefix.push(ch);
        } else if seen_digit && after_decimal {
          pattern.suffix.push(ch);
        }
        escaped = false;
        continue;
      }
      match ch {
        '\\' if !in_quote => escaped = true,
        '_' if !in_quote => skip_next = true,
        '*' if !in_quote => emit_next_fill = true,
        '"' => in_quote = !in_quote,
        _ if in_quote => {
          if !after_decimal && !literal_prefix {
            integer_pattern.push('\\');
            integer_pattern.push(ch);
          }
          if literal_prefix {
            pattern.prefix.push(ch);
          } else if seen_digit && after_decimal {
            pattern.suffix.push(ch);
          }
        }
        '[' => {
          literal_prefix = false;
          if !after_decimal {
            integer_pattern.push(ch);
          }
        }
        '0' | '#' | '?' => {
          pattern.numeric = true;
          seen_digit = true;
          literal_prefix = false;
          if after_decimal {
            pattern.decimals += 1;
          } else {
            integer_pattern.push(ch);
          }
        }
        // A decimal point can precede every placeholder (.00). Quoted
        // and escaped points have already been handled as literals.
        '.' => {
          after_decimal = true;
          literal_prefix = false;
        }
        ',' if pattern.numeric => {
          pattern.grouping = true;
          if !after_decimal {
            integer_pattern.push(ch);
          }
        }
        '%' => {
          pattern.percent = true;
          pattern.suffix.push('%');
          literal_prefix = false;
        }
        '$' | '€' | '£' | '¥' => {
          if !after_decimal && !literal_prefix {
            integer_pattern.push(ch);
          }
          if literal_prefix {
            pattern.prefix.push(ch);
          } else if seen_digit && after_decimal {
            pattern.suffix.push(ch);
          }
        }
        'd' | 'D' | 'm' | 'M' | 'y' | 'Y' | 'h' | 'H' | 's' | 'S' | 'g' | 'G' | 'e' | 'E' => {
          pattern.date_time = true;
          literal_prefix = false;
        }
        // ECMA-376 18.8.31 lists a space as displayed literal text even
        // without quotes or an escape (for example, "P" #,##0.00).
        _ if literal_prefix => {
          pattern.prefix.push(ch);
        }
        _ if seen_digit && after_decimal => pattern.suffix.push(ch),
        _ => {
          if !after_decimal {
            integer_pattern.push(ch);
          }
        }
      }
    }
    pattern.integer_pattern = integer_pattern;
    pattern.grouping = pattern.integer_pattern.contains(',');
    let trailing_suffix = trailing_integer_format_suffix(section);
    if !trailing_suffix.is_empty() && !pattern.suffix.contains(&trailing_suffix) {
      pattern.suffix.push_str(&trailing_suffix);
    }
    pattern
  }
}

fn boolean_raw_value(raw: &str) -> bool {
  match raw.trim().to_ascii_lowercase().as_str() {
    "true" => true,
    "false" | "" => false,
    value => value.parse::<f64>().is_ok_and(|number| number != 0.0),
  }
}

fn strip_number_format_markers(section: &str) -> String {
  let mut output = String::new();
  let mut chars = section.chars();
  let mut in_quote = false;
  while let Some(ch) = chars.next() {
    // ECMA-376 §18.8.31: quoted and escaped characters are literal text,
    // even when they spell a color, condition or currency marker. The next
    // character after _ or * belongs to that spacing/fill instruction too.
    if ch == '"' {
      in_quote = !in_quote;
      output.push(ch);
      continue;
    }
    if !in_quote && matches!(ch, '\\' | '_' | '*') {
      output.push(ch);
      if let Some(next) = chars.next() {
        output.push(next);
      }
      continue;
    }
    if ch != '[' || in_quote {
      output.push(ch);
      continue;
    }
    let mut marker = String::new();
    let mut closed = false;
    for next in chars.by_ref() {
      if next == ']' {
        closed = true;
        break;
      }
      marker.push(next);
    }
    if !closed {
      output.push('[');
      output.push_str(&marker);
      break;
    }
    if let Some(currency) = number_format_currency_marker(&marker) {
      // Currency names are literal content, not another format program.
      // For example, USD must not turn into seconds/day tokens, and a
      // currency containing 0 or % must not add numeric placeholders.
      for character in currency.chars() {
        output.push('\\');
        output.push(character);
      }
    } else if !is_ignored_number_format_marker(&marker) {
      output.push('[');
      output.push_str(&marker);
      output.push(']');
    }
  }
  output
}

fn number_format_currency_marker(marker: &str) -> Option<&str> {
  marker
    .strip_prefix('$')
    .and_then(|value| value.split('-').next())
    .filter(|value| !value.is_empty())
}

fn is_ignored_number_format_marker(marker: &str) -> bool {
  let marker = marker.trim();
  marker.eq_ignore_ascii_case("red")
    || marker.eq_ignore_ascii_case("black")
    || marker.eq_ignore_ascii_case("blue")
    || marker.eq_ignore_ascii_case("cyan")
    || marker.eq_ignore_ascii_case("green")
    || marker.eq_ignore_ascii_case("magenta")
    || marker.eq_ignore_ascii_case("white")
    || marker.eq_ignore_ascii_case("yellow")
    || marker.starts_with('<')
    || marker.starts_with('>')
    || marker.starts_with('=')
    || marker
      .strip_prefix('$')
      .is_some_and(|value| value.starts_with('-'))
    || marker.to_ascii_lowercase().starts_with("color")
}

fn format_decimal_value(
  value: f64,
  pattern: &NumberFormatPattern,
  numerals: SpreadsheetNumerals,
) -> String {
  let value = pattern.scaled(value);
  if let Some(scientific) = &pattern.scientific
    && let Some(text) = format_scientific_value(value, pattern, scientific, numerals)
  {
    return text;
  }
  // With one format section, Excel supplies the minus before any authored
  // prefix (for example -AMT 12.50). Only a selected negative section owns
  // the sign itself; a currency or text prefix does not suppress it.
  let sign = if value < 0.0 && !pattern.suppress_negative_sign {
    "-"
  } else {
    ""
  };
  if let Some(fraction) = pattern.fraction(value, numerals) {
    // The plain cell value omits unpainted slots. The print layout
    // measures them separately, including the slash on whole numbers.
    return fraction
      .into_iter()
      .filter_map(|atom| match atom {
        NumberFormatAtom::Syntax(ch) | NumberFormatAtom::Literal(ch) => Some(ch),
        NumberFormatAtom::Reserve(_) | NumberFormatAtom::Fill(_) => None,
      })
      .collect();
  }
  let decimals = fraction_placeholder_count(&pattern.section).unwrap_or(pattern.decimals);
  // Office rounds decimal ties away from zero and removes binary scaling
  // noise (decimal-format.xlsx: 1.005 -> 1.01, while 1.004 -> 1.00).
  // Share the spreadsheet ROUND policy before Rust formats the fixed digits.
  let formatted = format_fixed_decimal_magnitude(value.abs(), decimals);
  let (integer, fraction) = formatted.split_once('.').unwrap_or((&formatted, ""));
  let minimum_integer_digits = integer_pattern_tokens(&pattern.integer_pattern)
    .iter()
    .filter(|token| matches!(token, IntegerPatternToken::Placeholder('0')))
    .count();
  // # and ? do not display an insignificant integer zero. An authored
  // 0 placeholder still requires it (ECMA-376 18.8.31; 52348.xlsx).
  let integer = if integer == "0" && minimum_integer_digits == 0 {
    Cow::Borrowed("")
  } else if integer.len() < minimum_integer_digits {
    Cow::Owned(format!("{integer:0>minimum_integer_digits$}"))
  } else {
    Cow::Borrowed(integer)
  };
  let integer = if integer_pattern_has_literal_between_placeholders(&pattern.integer_pattern) {
    render_integer_pattern(&pattern.integer_pattern, &integer, numerals)
  } else if pattern.grouping {
    numerals.format(group_integer(&integer)).into_owned()
  } else {
    numerals.format(integer).into_owned()
  };
  let (fraction, fraction_includes_suffix) =
    if let Some(rendered) = render_fraction_pattern(&pattern.section, fraction, numerals) {
      (rendered, true)
    } else if pattern.decimals > 0 {
      let mut output = String::from(".");
      output.push_str(&numerals.format(fraction));
      (output, false)
    } else {
      (String::new(), false)
    };
  let mut output = String::new();
  // A decimal that rounds to zero loses the implicit sign. An authored
  // negative section still contributes its literals around the zero digits.
  if !sign.is_empty() && formatted.bytes().any(|byte| matches!(byte, b'1'..=b'9')) {
    output.push_str(sign);
  }
  output.push_str(&pattern.prefix);
  output.push_str(&integer);
  output.push_str(&fraction);
  if !fraction_includes_suffix {
    output.push_str(&pattern.suffix);
  }
  output.trim().to_string()
}

fn format_scientific_value(
  value: f64,
  pattern: &NumberFormatPattern,
  scientific: &ScientificNumberFormat,
  numerals: SpreadsheetNumerals,
) -> Option<String> {
  if !value.is_finite() {
    return None;
  }
  let (mut mantissa, decimal_exponent) = scientific_mantissa_and_exponent(value)?;
  // Multiple integer placeholders use engineering-style exponent groups.
  // This follows SvNumberformat's nCntPre exponent rescaling.
  let period = i32::try_from(integer_placeholder_count(&pattern.integer_pattern).max(1)).ok()?;
  let threshold = 10.0_f64.powi(period);
  if !threshold.is_finite() {
    return None;
  }
  let mut exponent = decimal_exponent.div_euclid(period) * period;
  mantissa *= 10.0_f64.powi(decimal_exponent - exponent);

  let mut mantissa_pattern =
    NumberFormatPattern::parse_section(&scientific.mantissa_section, false);
  // Percent and comma scaling have already been applied to the original
  // value. Preserve the selected negative section without applying it twice.
  mantissa_pattern.percent = false;
  mantissa_pattern.scale_commas = 0;
  mantissa_pattern.suppress_negative_sign = pattern.suppress_negative_sign;
  let rounded = round_to_decimal_places(mantissa, i32::try_from(mantissa_pattern.decimals).ok()?);
  if rounded >= threshold {
    mantissa /= threshold;
    exponent += period;
  }
  let mantissa = format_decimal_value(mantissa.copysign(value), &mantissa_pattern, numerals);
  let sign = if exponent < 0 {
    "-"
  } else if scientific.positive_sign {
    "+"
  } else {
    ""
  };
  let width = scientific.exponent_width;
  let exponent = format!("{:0width$}", exponent.unsigned_abs());
  Some(format!(
    "{mantissa}{}{sign}{}{}",
    scientific.marker,
    numerals.format(&exponent),
    scientific.exponent_suffix
  ))
}

fn strip_trailing_scaling_commas(section: &str) -> (String, usize) {
  let mut last_placeholder_end = None;
  let mut in_quote = false;
  let mut escaped = false;
  for (index, ch) in section.char_indices() {
    if escaped {
      escaped = false;
      continue;
    }
    match ch {
      '\\' => escaped = true,
      '"' => in_quote = !in_quote,
      '0' | '#' | '?' if !in_quote => last_placeholder_end = Some(index + ch.len_utf8()),
      _ => {}
    }
  }
  let Some(start) = last_placeholder_end else {
    return (section.to_string(), 0);
  };
  let count = section[start..].chars().take_while(|ch| *ch == ',').count();
  if count == 0 {
    return (section.to_string(), 0);
  }
  let end = start + count;
  let mut normalized = String::with_capacity(section.len() - count);
  normalized.push_str(&section[..start]);
  normalized.push_str(&section[end..]);
  (normalized, count)
}

fn integer_pattern_has_literal_between_placeholders(pattern: &str) -> bool {
  let tokens = integer_pattern_tokens(pattern);
  let mut seen_placeholder = false;
  let mut seen_literal_after_placeholder = false;
  for token in tokens {
    match token {
      IntegerPatternToken::Placeholder(_) => {
        if seen_literal_after_placeholder {
          return true;
        }
        seen_placeholder = true;
      }
      IntegerPatternToken::Literal(',') => {}
      IntegerPatternToken::Literal(ch) if ch.is_whitespace() && !seen_placeholder => {}
      IntegerPatternToken::Literal(_) if seen_placeholder => {
        seen_literal_after_placeholder = true;
      }
      IntegerPatternToken::Literal(_) => {}
    }
  }
  false
}

fn trailing_integer_format_suffix(section: &str) -> String {
  let integer = split_number_format_decimal(section)
    .map(|split| split.0)
    .unwrap_or(section);
  let mut last_placeholder_end = None;
  let mut in_quote = false;
  let mut escaped = false;
  for (index, ch) in integer.char_indices() {
    if escaped {
      escaped = false;
      continue;
    }
    match ch {
      '\\' if !in_quote => escaped = true,
      '"' => in_quote = !in_quote,
      '0' | '#' | '?' if !in_quote => last_placeholder_end = Some(index + ch.len_utf8()),
      _ => {}
    }
  }
  let Some(start) = last_placeholder_end else {
    return String::new();
  };
  let mut suffix = String::new();
  let mut chars = integer[start..].chars().peekable();
  let mut in_quote = false;
  while let Some(ch) = chars.next() {
    match ch {
      '\\' if !in_quote => {
        if let Some(next) = chars.next() {
          suffix.push(next);
        }
      }
      '_' if !in_quote => {
        if let Some(next) = chars.next()
          && matches!(next, '$' | '€' | '£' | '¥')
        {
          suffix.push(next);
        }
      }
      '*' if !in_quote => {
        chars.next();
      }
      '"' => in_quote = !in_quote,
      '[' if !in_quote => {
        for next in chars.by_ref() {
          if next == ']' {
            break;
          }
        }
      }
      ch if in_quote => suffix.push(ch),
      ch if matches!(ch, '$' | '€' | '£' | '¥' | '%' | ' ') => suffix.push(ch),
      _ => {}
    }
  }
  suffix
}

fn integer_placeholder_count(section: &str) -> usize {
  let mut count = 0usize;
  let mut in_quote = false;
  let mut escaped = false;
  for ch in section.chars() {
    if escaped {
      escaped = false;
      continue;
    }
    match ch {
      '\\' => escaped = true,
      '"' => in_quote = !in_quote,
      '0' | '#' | '?' if !in_quote => count += 1,
      _ => {}
    }
  }
  count
}

fn render_integer_pattern(pattern: &str, digits: &str, numerals: SpreadsheetNumerals) -> String {
  let tokens = integer_pattern_tokens(pattern);
  let mut output = Vec::new();
  let mut digit_iter = digits.chars().rev();
  for token in tokens.iter().rev() {
    match *token {
      IntegerPatternToken::Placeholder(ch) => {
        if let Some(digit) = digit_iter.next() {
          output.push(numerals.digit(digit));
        } else if ch == '0' {
          output.push(numerals.digit('0'));
        } else if ch == '?' {
          output.push(' ');
        }
      }
      IntegerPatternToken::Literal(ch) => output.push(ch),
    }
  }
  output.extend(digit_iter.map(|digit| numerals.digit(digit)));
  output
    .into_iter()
    .rev()
    .collect::<String>()
    .trim()
    .to_string()
}

#[derive(Clone, Copy, Debug)]
enum IntegerPatternToken {
  Placeholder(char),
  Literal(char),
}

fn integer_pattern_tokens(pattern: &str) -> Vec<IntegerPatternToken> {
  let mut tokens = Vec::new();
  let mut chars = pattern.chars().peekable();
  let mut in_quote = false;
  while let Some(ch) = chars.next() {
    match ch {
      '\\' if !in_quote => {
        if let Some(next) = chars.next() {
          tokens.push(IntegerPatternToken::Literal(next));
        }
      }
      '_' | '*' if !in_quote => {
        chars.next();
      }
      '"' => in_quote = !in_quote,
      '[' if !in_quote => {
        for next in chars.by_ref() {
          if next == ']' {
            break;
          }
        }
      }
      '0' | '#' | '?' if !in_quote => tokens.push(IntegerPatternToken::Placeholder(ch)),
      ch => tokens.push(IntegerPatternToken::Literal(ch)),
    }
  }
  tokens
}

fn group_integer(value: &str) -> String {
  let mut out = String::new();
  for (index, ch) in value.chars().rev().enumerate() {
    if index > 0 && index % 3 == 0 {
      out.push(',');
    }
    out.push(ch);
  }
  out.chars().rev().collect()
}

#[cfg(test)]
fn format_serial_date_time(
  value: f64,
  code: &str,
  date_1904: bool,
  format_locale: Option<&str>,
) -> String {
  format_serial_date_time_with_language(
    value,
    code,
    DateSystem::excel_compatible(date_1904),
    format_locale,
    None,
    SpreadsheetNumerals::for_format(code),
  )
  .unwrap()
}

fn format_serial_date_time_with_language(
  value: f64,
  code: &str,
  date_system: DateSystem,
  format_locale: Option<&str>,
  calendar_language: Option<&str>,
  numerals: SpreadsheetNumerals,
) -> Option<String> {
  let (seconds, code) = rounded_serial_time_picture(value, code, numerals);
  let day_carry = seconds / 86_400;
  let code = code.as_ref();
  // Excel rounds even a date-only picture to whole seconds. Rounding at the
  // displayed precision can carry into the next calendar day.
  let days = (value.floor() as i64).checked_add(day_carry)?;
  if !is_displayable_calendar_day(days, date_system) {
    return None;
  }
  let seconds = seconds - day_carry * 86_400;
  let (year, month, day) = if date_system == DateSystem::Date1900 && days == 0 {
    (1900, 1, 0)
  } else {
    date_from_serial_with_system(i32::try_from(days).ok()?, date_system)?
  };
  let compatibility_weekday = (date_system == DateSystem::Date1900 && (0..=60).contains(&days))
    .then(|| (days + 5).rem_euclid(7) as u8);
  let hour = seconds / 3_600;
  let minute = (seconds % 3_600) / 60;
  let second = seconds % 60;
  let field_value = u16::try_from(year).ok().and_then(|year| {
    Some(crate::options::FieldUpdateDateTime {
      year,
      month: u8::try_from(month).ok()?,
      day: u8::try_from(day).ok()?,
      hour: u8::try_from(hour).ok()?,
      minute: u8::try_from(minute).ok()?,
      second: u8::try_from(second).ok()?,
    })
  });
  if uses_system_long_date_format(code) {
    // NF_DATE_SYSTEM_LONG is resolved through the caller's format locale,
    // independently of the UI and document languages.
    if let Some(text) = field_value.and_then(|value| {
      crate::field_datetime::format_spreadsheet_system_long_date(
        format_locale,
        value,
        compatibility_weekday,
      )
    }) {
      return Some(text);
    }
  }
  if uses_system_date_time_format(code, "$-F400")
    && let Some(text) = field_value
      .and_then(|value| crate::field_datetime::format_spreadsheet_system_time(format_locale, value))
  {
    return Some(text);
  }
  if let Some(text) = field_value.and_then(|value| {
    // An ordinary SpreadsheetML formatCode keeps the package's invariant
    // month/day-name vocabulary. The host format locale belongs only to the
    // system F800/F400 formats handled above; a custom format selects another
    // language only through an embedded [$-LCID] marker.
    crate::field_datetime::format_spreadsheet_date_picture_with_weekday(
      code,
      calendar_language,
      value,
      compatibility_weekday,
      numerals,
    )
  }) {
    return Some(text);
  }
  Some(render_date_time_format(
    &strip_number_format_markers(code),
    i64::from(year),
    month,
    day,
    hour,
    minute,
    second,
  ))
}

fn uses_system_long_date_format(code: &str) -> bool {
  uses_system_date_time_format(code, "$-F800")
}

fn uses_system_date_time_format(code: &str, system_marker: &str) -> bool {
  let mut chars = code.chars();
  while let Some(ch) = chars.next() {
    match ch {
      ';' => break,
      '\\' | '_' | '*' => {
        chars.next();
      }
      '"' => {
        for ch in chars.by_ref() {
          if ch == '"' {
            break;
          }
        }
      }
      '[' => {
        let mut marker = String::new();
        let mut closed = false;
        for ch in chars.by_ref() {
          if ch == ']' {
            closed = true;
            break;
          }
          marker.push(ch);
        }
        if closed && marker.trim().eq_ignore_ascii_case(system_marker) {
          return true;
        }
      }
      _ => {}
    }
  }
  false
}

fn fraction_placeholder_count(section: &str) -> Option<usize> {
  let fraction = split_number_format_decimal(section)?.1;
  Some(integer_placeholder_count(fraction))
}

fn render_fraction_pattern(
  section: &str,
  digits: &str,
  numerals: SpreadsheetNumerals,
) -> Option<String> {
  let fraction = split_number_format_decimal(section)?.1;
  let mut output = String::new();
  let mut chars = fraction.chars().peekable();
  let mut digit_index = 0usize;
  let mut in_quote = false;
  let mut escaped = false;
  let digit_chars = digits.chars().collect::<Vec<_>>();
  let required_digits = integer_pattern_tokens(fraction)
    .into_iter()
    .filter_map(|token| match token {
      IntegerPatternToken::Placeholder(ch) => Some(ch),
      IntegerPatternToken::Literal(_) => None,
    })
    .enumerate()
    .filter_map(|(index, ch)| (ch == '0').then_some(index + 1))
    .last()
    .unwrap_or(0);
  let significant_digits = digit_chars
    .iter()
    .rposition(|digit| *digit != '0')
    .map_or(0, |index| index + 1)
    .max(required_digits);
  while let Some(ch) = chars.next() {
    if escaped {
      output.push(ch);
      escaped = false;
      continue;
    }
    match ch {
      '\\' if !in_quote => escaped = true,
      '_' | '*' if !in_quote => {
        chars.next();
      }
      '"' => in_quote = !in_quote,
      '[' if !in_quote => {
        for next in chars.by_ref() {
          if next == ']' {
            break;
          }
        }
      }
      '0' | '#' | '?' if !in_quote => {
        let digit = digit_chars.get(digit_index).copied().unwrap_or('0');
        digit_index += 1;
        if ch == '0' || digit_index <= significant_digits {
          output.push(numerals.digit(digit));
        } else if ch == '?' {
          output.push(' ');
        }
      }
      _ => output.push(ch),
    }
  }
  // A decimal separator remains visible when all fractional # digits are
  // omitted. Returning None here incorrectly reinstates fixed zero digits
  // in format_decimal_value (Office prints 0. and 1000. for #0.#).
  Some(format!(".{}", output.trim_end()))
}

fn split_number_format_decimal(section: &str) -> Option<(&str, &str)> {
  let mut in_quote = false;
  let mut escaped = false;
  for (index, ch) in section.char_indices() {
    if escaped {
      escaped = false;
      continue;
    }
    match ch {
      '\\' => escaped = true,
      '"' => in_quote = !in_quote,
      '.' if !in_quote => return Some((&section[..index], &section[index + 1..])),
      _ => {}
    }
  }
  None
}

fn render_date_time_format(
  code: &str,
  year: i64,
  month: u32,
  day: u32,
  hour: i64,
  minute: i64,
  second: i64,
) -> String {
  let sections = split_number_format_sections(code);
  let clean = strip_number_format_markers(sections.first().copied().unwrap_or(code));
  let lower = clean.to_ascii_lowercase();
  if let Some(text) =
    render_tokenized_date_time_format(&clean, year, month, day, hour, minute, second)
  {
    return text;
  }
  if lower.contains("dddd") && lower.contains("mmmm") {
    if lower.contains("[$-407]")
      || lower.contains("[$-0407]")
      || lower.contains("[$-1c1a]")
      || lower.contains("[$-de")
      || lower.find('d') < lower.find('m') && lower.contains("\\.")
    {
      return format!(
        "{}, {}. {} {}",
        weekday_name(year, month, day),
        day,
        month_name(month),
        year
      );
    }
    return format!(
      "{}, {} {}, {}",
      weekday_name(year, month, day),
      month_name(month),
      day,
      year
    );
  }
  if lower.contains("mmmm") {
    return format!("{} {} {}", month_name(month), day, year);
  }
  if lower.contains("mmm") && lower.contains("yy") {
    let yy = (year % 100) as u32;
    return format!("{day}-{}-{yy:02}", short_month_name(month));
  }
  if lower.contains('h') || lower.contains('s') {
    if lower.contains("am/pm") {
      let suffix = if hour >= 12 { "PM" } else { "AM" };
      let hour12 = match hour % 12 {
        0 => 12,
        value => value,
      };
      if lower.contains("yyyy") || lower.contains("yy") || lower.contains('d') {
        let yy = (year % 100) as u32;
        let date = if lower.contains("yyyy") {
          if lower.find('d') < lower.find('m') {
            format!("{day}/{month}/{year}")
          } else {
            format!("{month}/{day}/{year}")
          }
        } else if lower.find('d') < lower.find('m') {
          format!("{day}/{month}/{yy:02}")
        } else {
          format!("{month}/{day}/{yy:02}")
        };
        return format!("{date} {hour12}:{minute:02} {suffix}");
      }
      return format!("{hour12}:{minute:02} {suffix}");
    }
    if lower.contains("yyyy") || lower.contains("yy") || lower.contains('d') {
      return format!("{month}/{day}/{year} {hour:02}:{minute:02}");
    }
    return format!("{hour:02}:{minute:02}:{second:02}");
  }
  if lower.contains("yyyy") {
    if lower.find('d') < lower.find('m') {
      return format!("{day}/{month}/{year}");
    }
    return format!("{month}/{day}/{year}");
  }
  if lower.contains("yy") {
    let yy = (year % 100) as u32;
    if lower.find('d') < lower.find('m') {
      return format!("{day}/{month}/{yy:02}");
    }
    return format!("{month}/{day}/{yy:02}");
  }
  format!("{year:04}-{month:02}-{day:02}")
}

fn render_tokenized_date_time_format(
  code: &str,
  year: i64,
  month: u32,
  day: u32,
  hour: i64,
  minute: i64,
  second: i64,
) -> Option<String> {
  // SvNumberformat::ImpGetDateTimeOutput walks date/time tokens and emits
  // escaped format characters as literals. This mirrors that token/literal
  // split for OOXML date formats used by imported pivot fixtures.
  let lower = code.to_ascii_lowercase();
  if lower.contains("am/pm") || lower.contains("a/p") {
    return None;
  }
  let mut output = String::new();
  let mut index = 0usize;
  let bytes = code.as_bytes();
  let mut saw_date_or_time = false;
  let mut time_context = false;
  while index < bytes.len() {
    let rest = &code[index..];
    let lower_rest = &lower[index..];
    if bytes[index] == b'\\' {
      if let Some(ch) = rest[1..].chars().next() {
        output.push(ch);
        index += 1 + ch.len_utf8();
      } else {
        index += 1;
      }
      continue;
    }
    if bytes[index] == b'"' {
      let mut consumed = 1usize;
      for ch in rest[1..].chars() {
        consumed += ch.len_utf8();
        if ch == '"' {
          break;
        }
        output.push(ch);
      }
      index += consumed;
      continue;
    }
    let Some(ch) = rest.chars().next() else {
      break;
    };
    if lower_rest.starts_with("yyyy") {
      output.push_str(&format!("{year:04}"));
      index += 4;
      saw_date_or_time = true;
    } else if lower_rest.starts_with("yy") {
      output.push_str(&format!("{:02}", (year % 100) as u32));
      index += 2;
      saw_date_or_time = true;
    } else if lower_rest.starts_with("mmmm") {
      output.push_str(month_name(month));
      index += 4;
      saw_date_or_time = true;
    } else if lower_rest.starts_with("mmm") {
      output.push_str(short_month_name(month));
      index += 3;
      saw_date_or_time = true;
    } else if lower_rest.starts_with("mm") {
      if time_context {
        output.push_str(&format!("{minute:02}"));
      } else {
        output.push_str(&format!("{month:02}"));
      }
      index += 2;
      saw_date_or_time = true;
    } else if lower_rest.starts_with('m') {
      if time_context {
        output.push_str(&minute.to_string());
      } else {
        output.push_str(&month.to_string());
      }
      index += 1;
      saw_date_or_time = true;
    } else if lower_rest.starts_with("dddd") {
      output.push_str(weekday_name(year, month, day));
      index += 4;
      saw_date_or_time = true;
    } else if lower_rest.starts_with("ddd") {
      output.push_str(short_weekday_name(year, month, day));
      index += 3;
      saw_date_or_time = true;
    } else if lower_rest.starts_with("dd") {
      output.push_str(&format!("{day:02}"));
      index += 2;
      saw_date_or_time = true;
    } else if lower_rest.starts_with('d') {
      output.push_str(&day.to_string());
      index += 1;
      saw_date_or_time = true;
    } else if lower_rest.starts_with("hh") {
      output.push_str(&format!("{hour:02}"));
      index += 2;
      saw_date_or_time = true;
      time_context = true;
    } else if lower_rest.starts_with('h') {
      output.push_str(&hour.to_string());
      index += 1;
      saw_date_or_time = true;
      time_context = true;
    } else if lower_rest.starts_with("ss") {
      output.push_str(&format!("{second:02}"));
      index += 2;
      saw_date_or_time = true;
      time_context = true;
    } else if lower_rest.starts_with('s') {
      output.push_str(&second.to_string());
      index += 1;
      saw_date_or_time = true;
      time_context = true;
    } else {
      output.push(ch);
      index += ch.len_utf8();
    }
  }
  saw_date_or_time.then_some(output)
}

fn month_name(month: u32) -> &'static str {
  match month {
    1 => "January",
    2 => "February",
    3 => "March",
    4 => "April",
    5 => "May",
    6 => "June",
    7 => "July",
    8 => "August",
    9 => "September",
    10 => "October",
    11 => "November",
    12 => "December",
    _ => "",
  }
}

fn short_month_name(month: u32) -> &'static str {
  match month {
    1 => "Jan",
    2 => "Feb",
    3 => "Mar",
    4 => "Apr",
    5 => "May",
    6 => "Jun",
    7 => "Jul",
    8 => "Aug",
    9 => "Sep",
    10 => "Oct",
    11 => "Nov",
    12 => "Dec",
    _ => "",
  }
}

fn weekday_name(year: i64, month: u32, day: u32) -> &'static str {
  weekday_name_for_index(weekday_index(year, month, day))
}

fn short_weekday_name(year: i64, month: u32, day: u32) -> &'static str {
  match weekday_index(year, month, day) {
    0 => "Sat",
    1 => "Sun",
    2 => "Mon",
    3 => "Tue",
    4 => "Wed",
    5 => "Thu",
    6 => "Fri",
    _ => "",
  }
}

fn weekday_name_for_index(index: i64) -> &'static str {
  match index {
    0 => "Saturday",
    1 => "Sunday",
    2 => "Monday",
    3 => "Tuesday",
    4 => "Wednesday",
    5 => "Thursday",
    6 => "Friday",
    _ => "",
  }
}

fn weekday_index(year: i64, month: u32, day: u32) -> i64 {
  let y = if month < 3 { year - 1 } else { year };
  let m = if month < 3 { month + 12 } else { month } as i64;
  let k = y % 100;
  let j = y / 100;
  (i64::from(day) + ((13 * (m + 1)) / 5) + k + (k / 4) + (j / 4) + (5 * j)) % 7
}

fn column_hidden(sheet: &CalcSheet, col: u32) -> bool {
  sheet
    .metrics
    .columns
    .iter()
    .any(|column| column.hidden && col >= column.first && col <= column.last)
}

fn parse_defined_name_ranges(formula: &str) -> Vec<CellRange> {
  split_defined_name_ranges(formula)
    .into_iter()
    .filter_map(|range| {
      let range = range.trim().replace('$', "");
      CellRange::parse_a1_range(&range)
    })
    .collect()
}

fn parse_print_title_rows(formula: &str) -> Option<CellRange> {
  split_defined_name_ranges(formula)
    .into_iter()
    .find_map(|range| parse_row_or_column_title(range, true))
}

fn parse_print_title_columns(formula: &str) -> Option<CellRange> {
  split_defined_name_ranges(formula)
    .into_iter()
    .find_map(|range| parse_row_or_column_title(range, false))
}

fn parse_row_or_column_title(range: &str, rows: bool) -> Option<CellRange> {
  let range = range
    .trim()
    .rsplit_once('!')
    .map_or(range.trim(), |(_, range)| range)
    .replace('$', "");
  let (start, end) = range.split_once(':')?;
  if rows {
    let start = start.parse::<u32>().ok()?;
    let end = end.parse::<u32>().ok()?;
    Some(CellRange::new(
      CellAddress { col: 1, row: start },
      CellAddress { col: 1, row: end },
    ))
  } else {
    let start = column_name_to_index(start)?;
    let end = column_name_to_index(end)?;
    Some(CellRange::new(
      CellAddress { col: start, row: 1 },
      CellAddress { col: end, row: 1 },
    ))
  }
}

fn column_name_to_index(value: &str) -> Option<u32> {
  let mut col = 0u32;
  for ch in value.chars() {
    if !ch.is_ascii_alphabetic() {
      return None;
    }
    col = col
      .saturating_mul(26)
      .saturating_add(ch.to_ascii_uppercase() as u32 - 'A' as u32 + 1);
  }
  (col > 0).then_some(col)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn workbook_paper_mapping_resets_margin_history_when_requested_zoom_changes() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // The32 native mapper controls retain these cached top/bottom margins.
    //20/21 deliberately share the same post-mapping integer19% output scale.
    let scales = [
      63, 63, 63, 63, 63, 63, 63, 63, 20, 21, 20, 21, 20, 21, 20, 21, 63, 64, 63, 64, 63, 64, 63,
      64, 63, 63, 64, 64, 63, 63, 64, 64,
    ];
    let expected_margins = [
      1.0, 1.0, 0.5, 2.0, 0.25, 1.0, 0.5, 2.0, 1.0, 0.5, 2.0, 0.25, 1.0, 0.5, 2.0, 0.25, 1.0, 0.5,
      2.0, 0.25, 1.0, 0.5, 2.0, 0.25, 1.0, 1.0, 2.0, 2.0, 1.0, 1.0, 2.0, 2.0,
    ];
    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let mut sheets = String::new();
    for (index, scale) in scales.into_iter().enumerate() {
      let worksheet = workbook
        .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
        .unwrap();
      let id = workbook.get_id_of_part(&package, &worksheet).unwrap();
      sheets.push_str(&format!(
        r#"<sheet name="Sheet{index}" sheetId="{}" r:id="{id}"/>"#,
        index + 1
      ));
      let margin = [1.0, 0.5, 2.0, 0.25][index % 4];
      worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>probe{index}</t></is></c></row></sheetData><pageMargins left="0.75" right="0.75" top="{margin}" bottom="{margin}" header="0.5" footer="0.5"/><pageSetup paperSize="1" orientation="portrait" scale="{scale}" usePrinterDefaults="1"/></worksheet>"#).into_bytes()).unwrap();
    }
    workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>{sheets}</sheets></workbook>"#).into_bytes()).unwrap();
    let mut import =
      ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
    for sheet in &mut import.sheets {
      sheet.page_settings.valid_printer_settings = true;
    }
    let print = CalcPrintDocument::from_import(&import);
    assert_eq!(print.pages.len(), scales.len());
    for (index, page) in print.pages.iter().enumerate() {
      assert_eq!(page.zoom, scales[index]);
      assert_eq!(page.paper_scale_percent, 95);
      assert_eq!(
        page.paper_mapping_settings.margin_top_in, expected_margins[index],
        "worksheet{index} at requested zoom{}",
        page.zoom
      );
      assert_eq!(
        page.paper_mapping_settings.margin_bottom_in, expected_margins[index],
        "worksheet{index} at requested zoom{}",
        page.zoom
      );
    }
  }

  #[test]
  fn workbook_paper_mapping_keeps_previous_printed_matching_canvas_margins() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // Native controls: changing the first Letter portrait worksheet's top
    // and bottom margins from 1in to 2in moves the following worksheet up
    // 3.6pt at print quality. At screen quality the active sheet instead
    // starts with its own margins. Hiding the preceding worksheet or
    // giving it A4 or landscape paper removes that dependency. Alternating
    // margin controls establish that the third worksheet reads the second,
    // independently of the first. The reference is retained across page breaks.
    for (hidden, first_paper, first_orientation, active_tab, dpi, expected_delta) in [
      (false, 1, "portrait", 0, 200, -3.6),
      (false, 1, "portrait", 1, 200, -3.6),
      (false, 1, "portrait", 0, 96, -3.6),
      (false, 1, "portrait", 1, 96, 0.0),
      (true, 1, "portrait", 1, 200, 0.0),
      (false, 9, "portrait", 0, 200, 0.0),
      (false, 1, "landscape", 0, 200, 0.0),
    ] {
      let mut origins = Vec::new();
      let mut continuation_origins = Vec::new();
      let mut third_origins = Vec::new();
      for first_margin in [1.0, 2.0] {
        let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
        let workbook = package.add_workbook_part().unwrap();
        let mut sheets = String::new();
        for index in 0..3 {
          let worksheet = workbook
            .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
            .unwrap();
          let id = workbook.get_id_of_part(&package, &worksheet).unwrap();
          let state = if index == 0 && hidden {
            r#" state="hidden""#
          } else {
            ""
          };
          sheets.push_str(&format!(
            r#"<sheet name="Sheet{index}" sheetId="{}" r:id="{id}"{state}/>"#,
            index + 1
          ));
          let (paper, orientation, margin) = if index == 0 {
            (first_paper, first_orientation, first_margin)
          } else {
            (1, "portrait", 0.75)
          };
          let (continuation, breaks) = if index == 1 {
            (
              r#"<row r="2"><c r="A2" t="inlineStr"><is><t>probe1tail</t></is></c></row>"#,
              r#"<rowBreaks count="1" manualBreakCount="1"><brk id="1" min="0" max="16383" man="1"/></rowBreaks>"#,
            )
          } else {
            ("", "")
          };
          worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>probe{index}</t></is></c></row>{continuation}</sheetData><pageMargins left="0.7" right="0.7" top="{margin}" bottom="{margin}" header="0.3" footer="0.3"/><pageSetup paperSize="{paper}" orientation="{orientation}" scale="63" usePrinterDefaults="1"/>{breaks}</worksheet>"#).into_bytes()).unwrap();
        }
        workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><bookViews><workbookView activeTab="{active_tab}"/></bookViews><sheets>{sheets}</sheets></workbook>"#).into_bytes()).unwrap();
        let options = crate::LayoutOptions {
          fixed_output_raster_dpi: Some(dpi),
          ..Default::default()
        };
        let mut import = ExcelImport::import_document(&package, &options).unwrap();
        for sheet in &mut import.sheets {
          sheet.page_settings.valid_printer_settings = true;
        }
        let layout = super::super::display::lower_to_layout_document(&import, &options);
        for (label, samples) in [
          ("probe1", &mut origins),
          ("probe1tail", &mut continuation_origins),
          ("probe2", &mut third_origins),
        ] {
          let text = layout
            .pages
            .iter()
            .flat_map(|page| &page.items)
            .find_map(|item| match item {
              crate::common::DisplayItem::Text(text) if text.text == label => Some(text),
              _ => None,
            })
            .unwrap();
          samples.push(text.origin.y.0);
        }
      }
      assert!(
        (origins[1] - origins[0] - expected_delta).abs() < 0.025,
        "hidden={hidden}, paper={first_paper}, orientation={first_orientation}, active={active_tab}: {origins:?}"
      );
      assert!(
        (continuation_origins[1] - continuation_origins[0] - expected_delta).abs() < 0.025,
        "continuation: {continuation_origins:?}"
      );
      assert!(
        (third_origins[1] - third_origins[0]).abs() < 0.025,
        "third worksheet must read the second worksheet: {third_origins:?}"
      );
    }
  }

  #[test]
  fn footer_total_replaces_only_current_sheet_requested_paper_preflight() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let id = workbook
      .get_id_of_part(&package, &worksheet)
      .unwrap()
      .to_string();
    workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets></workbook>"#).into_bytes()).unwrap();
    worksheet.set_data(&mut package, br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#.to_vec()).unwrap();
    let import = ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
    let page = CalcPrintDocument::from_import(&import).pages.remove(0);
    // Native fixed-leading-sheet plus nine paper/margin fit controls: 19
    // physical pages, preliminary total 22, and &N=21 only on the three
    // sheets whose requested-paper preliminary count differs. This also
    // rejects accumulating replacements from earlier sheets.
    let mut pages = vec![page; 19];
    let counts = [
      (1, 1),
      (2, 2),
      (2, 2),
      (2, 2),
      (2, 2),
      (2, 3),
      (2, 3),
      (2, 3),
      (2, 2),
      (2, 2),
    ];
    let mut start = 0;
    let ranges = counts
      .into_iter()
      .map(|(actual, preliminary)| {
        let range = start..start + actual;
        start += actual;
        (range, preliminary)
      })
      .collect();
    finalize_workbook_pages(&mut pages, ranges, 22);
    for (index, page) in pages.iter().enumerate() {
      assert_eq!(
        page.total_pages,
        if (9..15).contains(&index) { 21 } else { 22 }
      );
    }

    // Native requested-paper count 6, actual 7. A following sheet with
    // three labelled pages prints only its first two. With a single
    // following page, both sheets finish on page number seven.
    for (count, printed, last_number) in [(3, 9, 9), (1, 8, 7)] {
      let mut output = vec![pages[0].clone(); 7 + count];
      finalize_workbook_pages(
        &mut output,
        vec![(0..7, 6), (7..7 + count, count)],
        6 + count,
      );
      assert_eq!(output.len(), printed);
      assert_eq!(output[6].total_pages, 7 + count);
      let last = output.last().unwrap();
      assert_eq!(
        (last.page_number, last.total_pages),
        (last_number, 6 + count)
      );
    }
  }

  #[test]
  fn hidden_merged_anchors_print_when_the_merged_rectangle_remains_visible() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let id = workbook
      .get_id_of_part(&package, &worksheet)
      .unwrap()
      .to_string();
    workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets></workbook>"#).into_bytes()).unwrap();
    let styles = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="12"/><name val="Arial"/></font></fonts><cellXfs count="1"><xf fontId="0"/></cellXfs></styleSheet>"#.to_vec()).unwrap();
    // Native nine-case matrix: each hidden row/column combination, plus a
    // hidden corner in a two-dimensional merge. Ordinary hidden cells stay out.
    for merge in ["A1:A2", "A1:B1", "A1:B2"] {
      for (anchor_hidden, continuation_hidden) in
        [(false, false), (true, false), (false, true), (true, true)]
      {
        let hidden = |value| if value { r#" hidden="1""# } else { "" };
        let rows_hidden = merge != "A1:B1";
        let cols_hidden = merge != "A1:A2";
        worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetFormatPr defaultRowHeight="20"/>
          <cols><col min="1" max="1" width="12"{} /><col min="2" max="2" width="12"{} /><col min="4" max="4" hidden="1"/></cols>
          <sheetData><row r="1" ht="20" customHeight="1"{}><c r="A1" t="inlineStr"><is><t>TARGET WIDER THAN THE MERGED CELLS</t></is></c></row>
          <row r="2" ht="20" customHeight="1"{}/>
          <row r="3" hidden="1"><c r="C3" t="inlineStr"><is><t>HIDDEN ROW</t></is></c></row>
          <row r="4"><c r="D4" t="inlineStr"><is><t>HIDDEN COLUMN</t></is></c></row></sheetData>
          <mergeCells><mergeCell ref="{merge}"/></mergeCells></worksheet>"#,
          hidden(cols_hidden && anchor_hidden), hidden(cols_hidden && continuation_hidden),
          hidden(rows_hidden && anchor_hidden), hidden(rows_hidden && continuation_hidden)).into_bytes()).unwrap();
        let import =
          ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
        let sheet = &import.sheets[0];
        let merged = CellRange::parse_a1_range(merge).unwrap();
        let full_area = CellRange::parse_a1_range("A1:D4").unwrap();
        // Neither the merged title nor the hidden cells should reduce
        // fit-to-page zoom by extending the implicit range past column D.
        assert_eq!(
          extend_print_area_for_overflow(
            &import,
            sheet,
            full_area,
            f32::INFINITY,
            &mut TextMetrics::new()
          ),
          (full_area, 0)
        );
        assert_eq!(
          print_area_is_empty(
            &import,
            sheet,
            full_area,
            true,
            f32::INFINITY,
            &mut TextMetrics::new()
          ),
          anchor_hidden && continuation_hidden,
          "{merge}, anchor {anchor_hidden}, continuation {continuation_hidden}"
        );
        // Also exercise a later page containing only the continuation cell;
        // the anchor need not be within that page's row/column bounds.
        for area in [full_area, CellRange::single(merged.end)] {
          let cells = print_cells_for_area(
            &import,
            sheet,
            area,
            &mut ConditionalFormatEvalCache::default(),
          );
          let expected = !(anchor_hidden && continuation_hidden);
          assert_eq!(
            cells
              .iter()
              .any(|cell| cell.text == "TARGET WIDER THAN THE MERGED CELLS"),
            expected,
            "{merge}, anchor {anchor_hidden}, continuation {continuation_hidden}, {area:?}"
          );
          assert!(cells.iter().all(|cell| !cell.text.starts_with("HIDDEN")));
        }
      }
    }
  }

  #[test]
  fn merged_cells_do_not_autofit_but_unmerged_neighbors_still_do() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let id = workbook
      .get_id_of_part(&package, &worksheet)
      .unwrap()
      .to_string();
    workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets></workbook>"#).into_bytes()).unwrap();
    let styles = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="12"/><name val="Arial"/></font></fonts><cellXfs count="1"><xf fontId="0" applyAlignment="1"><alignment wrapText="1"/></xf></cellXfs></styleSheet>"#.to_vec()).unwrap();
    let soft = "Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";
    let hard = "Alpha\nBeta\nGamma";
    // Native PDF/COM controls: horizontal and vertical merges never grow
    // from wrapping, including hard breaks; an authored manual height wins.
    for (merge, text, manual, neighbor) in [
      ("", soft, false, false),
      ("", hard, false, false),
      ("A1:B1", soft, false, false),
      ("A1:A2", soft, false, false),
      ("A1:B1", hard, false, false),
      ("A1:A2", hard, false, false),
      ("A1:B1", soft, true, false),
      ("", soft, true, false),
      ("A1:B1", soft, false, true),
      ("A1:B1", hard, false, true),
    ] {
      let merge_xml = if merge.is_empty() {
        String::new()
      } else {
        format!(r#"<mergeCells><mergeCell ref="{merge}"/></mergeCells>"#)
      };
      let height = if manual { 60 } else { 16 };
      let mut measure_height = |text: &str, neighbor_text: &str| {
        let neighbor_xml = if neighbor {
          format!(r#"<c r="C1" s="0" t="inlineStr"><is><t>{neighbor_text}</t></is></c>"#)
        } else {
          String::new()
        };
        worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetFormatPr defaultRowHeight="15"/><cols><col min="1" max="3" width="3" customWidth="1"/></cols><sheetData><row r="1" ht="{height}" customHeight="{}"><c r="A1" s="0" t="inlineStr"><is><t>{text}</t></is></c>{neighbor_xml}</row><row r="2" ht="16"/></sheetData>{merge_xml}</worksheet>"#, u8::from(manual)).into_bytes()).unwrap();
        let import =
          ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
        let sheet = &import.sheets[0];
        if manual {
          let row = sheet.row_at(1).unwrap();
          assert!(row.custom_height);
          assert_eq!(row.height, Some(f64::from(height)));
        }
        let base = sheet.row_height_pt(1);
        let actual = uncalibrated_wrapped_row_height_pt(&import, sheet, 1, &mut TextMetrics::new())
          .unwrap_or_else(|| sheet.pagination_row_height_pt(1, 1.0));
        (base, actual)
      };
      let (single_line_base, single_line_height) = measure_height("A", "A");
      let (base, actual) = measure_height(text, soft);
      let should_autofit = !manual && (merge.is_empty() || neighbor);
      if should_autofit {
        assert!(
          actual > single_line_height,
          "{merge} {text:?} {manual} {neighbor}: {actual}"
        );
      } else {
        // The base geometry and pagination each retain the single-line
        // height, including when the merged cell has explicit line breaks.
        assert_eq!(
          base, single_line_base,
          "{merge} {text:?} {manual} {neighbor}"
        );
        assert_eq!(
          actual, single_line_height,
          "{merge} {text:?} {manual} {neighbor}"
        );
      }
    }
  }

  #[test]
  fn absent_cells_inherit_row_column_paint_without_creating_print_data() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // Excel COM and exported PDF controls: serialized cells without s clear
    // inherited fills, row s=0 clears columns, and row s requires customFormat.
    // The same controls verify hidden rows/columns and cleared merged anchors.
    for variant in ["ordinary", "hidden", "merged", "serialized"] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let worksheet = workbook
        .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
        .unwrap();
      let id = workbook
        .get_id_of_part(&package, &worksheet)
        .unwrap()
        .to_string();
      workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets></workbook>"#).into_bytes()).unwrap();
      let styles = workbook
        .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
        .unwrap();
      styles
        .set_data(
          &mut package,
          br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fills count="5"><fill><patternFill patternType="none"/></fill>
          <fill><patternFill patternType="solid"><fgColor rgb="FFE0FFFF"/></patternFill></fill>
          <fill><patternFill patternType="solid"><fgColor rgb="FF0000FF"/></patternFill></fill>
          <fill><patternFill patternType="solid"><fgColor rgb="FFFFA500"/></patternFill></fill>
          <fill><patternFill patternType="solid"><fgColor rgb="FFFFC0CB"/></patternFill></fill>
        </fills><cellXfs count="5"><xf fillId="0" applyFill="1"/>
          <xf fillId="1" applyFill="1"/><xf fillId="2" applyFill="1"/>
          <xf fillId="3" applyFill="1"/><xf fillId="4" applyFill="1"/>
        </cellXfs></styleSheet>"#
            .to_vec(),
        )
        .unwrap();
      let hidden = if variant == "hidden" {
        r#" hidden="1""#
      } else {
        ""
      };
      let (row1, row2, row3, row4, row5, merges) = match variant {
        "merged" => (
          r#"<c r="C1"/>"#,
          "",
          "",
          r#"<c r="B4" s="0"/>"#,
          "",
          r#"<mergeCells><mergeCell ref="C1:C3"/><mergeCell ref="B4:D5"/></mergeCells>"#,
        ),
        "serialized" => (
          "",
          r#"<c r="A2"><v>2</v></c>"#,
          r#"<c r="D3" s="1"/>"#,
          r#"<c r="A4" s="2"/>"#,
          r#"<c r="B5"/>"#,
          "",
        ),
        _ => ("", "", "", "", "", ""),
      };
      let c2 = if variant == "serialized" {
        r#"<c r="C2"/>"#
      } else {
        ""
      };
      worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <sheetFormatPr defaultColWidth="10" defaultRowHeight="20" customHeight="1"/>
        <cols><col min="1" max="2" style="1"/><col min="3" max="3" style="3"{hidden}/><col min="4" max="16384" style="1"/></cols>
        <sheetData><row r="1"><c r="A1"><v>1</v></c>{row1}</row>
          <row r="2" s="2" customFormat="1">{row2}<c r="B2" s="0"/>{c2}<c r="D2" s="4"/></row>
          <row r="3" s="0" customFormat="1"{hidden}>{row3}</row>
          <row r="4" s="2" customFormat="0">{row4}</row>
          <row r="5" s="2">{row5}</row>
          <row r="6"><c r="E6" s="0"><v>6</v></c></row>
        </sheetData>{merges}</worksheet>"#).into_bytes()).unwrap();
      let import =
        ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
      let sheet = &import.sheets[0];
      let used = sheet.used_range(&import.styles);
      assert_eq!(used, CellRange::parse_a1_range("A1:E6"));
      let area = CellRange::parse_a1_range("A1:E7").unwrap();
      let cells = print_cells_for_area(
        &import,
        sheet,
        area,
        &mut ConditionalFormatEvalCache::default(),
      );
      assert!(cells.len() <= 35);
      assert_eq!(sheet.used_range(&import.styles), used);
      assert!(cells.iter().all(|cell| area.contains(cell.address)));
      assert!(
        cells
          .iter()
          .filter(|cell| sheet.cell_at(cell.address).is_none())
          .all(|cell| {
            cell.text.is_empty()
              && cell.rendered_text.is_empty()
              && !cell.formula
              && cell.data_type.is_none()
              && cell.rich_text_runs.is_empty()
          })
      );
      assert_eq!(
        sheet
          .cell_at(CellAddress::parse_a1("A1").unwrap())
          .unwrap()
          .style_index,
        None
      );
      let expected = if variant == "serialized" {
        [
          "WCOCC", "WWWPB", "WWWCW", "BCOCC", "CWOCC", "CCOCW", "CCOCC",
        ]
      } else {
        [
          "WCOCC", "BWBPB", "WWWWW", "CCOCC", "CCOCC", "CCOCW", "CCOCC",
        ]
      };
      for (r, row) in expected.iter().enumerate() {
        for (c, mut color) in row.chars().filter(|c| *c != ' ').enumerate() {
          let address = CellAddress {
            col: c as u32 + 1,
            row: r as u32 + 1,
          };
          if variant == "hidden" && (address.row == 3 || address.col == 3) {
            assert!(!cells.iter().any(|cell| cell.address == address));
            continue;
          }
          if variant == "merged"
            && (address.col == 3 && address.row <= 3
              || (2..=4).contains(&address.col) && (4..=5).contains(&address.row))
          {
            color = 'W';
          }
          let expected = match color {
            'W' => None,
            'C' => Some(RgbColor {
              r: 224,
              g: 255,
              b: 255,
            }),
            'O' => Some(RgbColor {
              r: 255,
              g: 165,
              b: 0,
            }),
            'B' => Some(RgbColor { r: 0, g: 0, b: 255 }),
            'P' => Some(RgbColor {
              r: 255,
              g: 192,
              b: 203,
            }),
            _ => unreachable!(),
          };
          let actual = cells
            .iter()
            .find(|cell| cell.address == address)
            .filter(|_| !sheet.is_covered_merged_cell(address))
            .and_then(|cell| import.styles.fill_for_cell(cell.style_index).color);
          assert_eq!(actual, expected, "{variant} {address:?}");
        }
      }
    }
  }

  #[test]
  fn conditional_percent_ranks_truncate_before_selecting_the_cutoff() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // Excel DisplayFormat counts for 1, 5, 10, 15, 25, 50, 99 and 100
    // percent, independently checked against exported PDF glyph colors.
    for (count, expected_counts) in [
      (4, [1, 1, 1, 1, 1, 2, 3, 4]),
      (21, [1, 1, 2, 3, 5, 10, 20, 21]),
      (29, [1, 1, 2, 4, 7, 14, 28, 29]),
    ] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let worksheet = workbook
        .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
        .unwrap();
      let id = workbook
        .get_id_of_part(&package, &worksheet)
        .unwrap()
        .to_string();
      workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets></workbook>"#).into_bytes()).unwrap();
      let mut rows = String::new();
      for row in 1..=count {
        rows.push_str(&format!(
          r#"<row r="{row}"><c r="A{row}"><v>{row}</v></c></row>"#
        ));
      }
      let mut rules = String::new();
      for bottom in [false, true] {
        for percent in [1, 5, 10, 15, 25, 50, 99, 100] {
          rules.push_str(&format!(r#"<conditionalFormatting sqref="A1:A{count}"><cfRule type="top10" percent="1" rank="{percent}" bottom="{}" priority="1"/></conditionalFormatting>"#, u8::from(bottom)));
        }
      }
      worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows}</sheetData>{rules}</worksheet>"#).into_bytes()).unwrap();
      let import =
        ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
      let sheet = &import.sheets[0];
      let mut cache = ConditionalFormatEvalCache::default();
      for (index, format) in sheet
        .metrics
        .conditions
        .conditional_formats
        .iter()
        .enumerate()
      {
        let expected_count = expected_counts[index % 8];
        for row in 1..=count {
          let expected = if index < 8 {
            row > count - expected_count
          } else {
            row <= expected_count
          };
          assert_eq!(
            conditional_top10_matches(
              sheet,
              &format.ranges,
              &format.rules[0],
              CellAddress { col: 1, row },
              f64::from(row),
              &mut cache
            ),
            expected,
            "count={count} rule={index} row={row}"
          );
        }
      }
    }
  }

  #[test]
  fn conditional_cell_is_keeps_logical_numeric_text_and_blank_types() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // Excel fixed-output controls: each row contains nine comparisons.
    // DisplayFormat observations were independently checked against PDF glyph colors.
    let values = [
      ("b", "<v>0</v>"),
      ("b", "<v>1</v>"),
      ("n", "<v>0</v>"),
      ("n", "<v>1</v>"),
      ("n", "<v>-1</v>"),
      ("n", "<v>2</v>"),
      ("inlineStr", "<is><t>FALSE</t></is>"),
      ("inlineStr", "<is><t>TRUE</t></is>"),
      ("inlineStr", "<is><t>0</t></is>"),
      ("inlineStr", "<is><t>1</t></is>"),
      ("inlineStr", "<is><t>a</t></is>"),
      ("e", "<f>1/0</f><v>#DIV/0!</v>"),
      ("e", "<f>NA()</f><v>#N/A</v>"),
      ("b", "<f>TRUE()</f><v>1</v>"),
      ("n", "<f>1</f><v>1</v>"),
      ("str", "<f>\"TRUE\"</f><v>TRUE</v>"),
      ("str", "<f>\"\"</f><v></v>"),
      ("n", ""),
    ];
    let first_limits = [
      "TRUE", "FALSE", "1", "0", "\"TRUE\"", "\"1\"", "$A$1", "TRUE()", "1/0",
    ];
    let second_limits = [
      "FALSE",
      "TRUE",
      "0",
      "1",
      "\"FALSE\"",
      "\"0\"",
      "FALSE()",
      "FALSE()",
      "TRUE",
    ];
    for (operator, expected) in [
      (
        "equal",
        [
          ".Y.......",
          "Y.....YY.",
          "...Y.....",
          "..Y......",
          ".........",
          ".........",
          ".........",
          "....Y....",
          ".........",
          ".....Y...",
          ".........",
          ".........",
          ".........",
          "Y.....YY.",
          "..Y......",
          "....Y....",
          ".........",
          ".Y.Y.....",
        ],
      ),
      (
        "notEqual",
        [
          "Y.YYYYYY.",
          ".YYYYY...",
          "YYY.YYYY.",
          "YY.YYYYY.",
          "YYYYYYYY.",
          "YYYYYYYY.",
          "YYYYYYYY.",
          "YYYY.YYY.",
          "YYYYYYYY.",
          "YYYYY.YY.",
          "YYYYYYYY.",
          ".........",
          ".........",
          ".YYYYY...",
          "YY.YYYYY.",
          "YYYY.YYY.",
          "YYYYYYYY.",
          "Y.Y.YYYY.",
        ],
      ),
      (
        "lessThan",
        [
          "Y.....YY.",
          ".........",
          "YYY.YYYY.",
          "YY..YYYY.",
          "YYYYYYYY.",
          "YY..YYYY.",
          "YY..Y.YY.",
          "YY....YY.",
          "YY..YYYY.",
          "YY..Y.YY.",
          "YY..Y.YY.",
          ".........",
          ".........",
          ".........",
          "YY..YYYY.",
          "YY....YY.",
          "YY..YYYY.",
          "Y.Y.YYYY.",
        ],
      ),
      (
        "lessThanOrEqual",
        [
          "YY....YY.",
          "Y.....YY.",
          "YYYYYYYY.",
          "YYY.YYYY.",
          "YYYYYYYY.",
          "YY..YYYY.",
          "YY..Y.YY.",
          "YY..Y.YY.",
          "YY..YYYY.",
          "YY..YYYY.",
          "YY..Y.YY.",
          ".........",
          ".........",
          "Y.....YY.",
          "YYY.YYYY.",
          "YY..Y.YY.",
          "YY..YYYY.",
          "YYYYYYYY.",
        ],
      ),
      (
        "greaterThan",
        [
          "..YYYY...",
          ".YYYYY...",
          ".........",
          "...Y.....",
          ".........",
          "..YY.....",
          "..YY.Y...",
          "..YY.Y...",
          "..YY.....",
          "..YY.....",
          "..YY.Y...",
          ".........",
          ".........",
          ".YYYYY...",
          "...Y.....",
          "..YY.Y...",
          "..YY.....",
          ".........",
        ],
      ),
      (
        "greaterThanOrEqual",
        [
          ".YYYYY...",
          "YYYYYYYY.",
          "...Y.....",
          "..YY.....",
          ".........",
          "..YY.....",
          "..YY.Y...",
          "..YYYY...",
          "..YY.....",
          "..YY.Y...",
          "..YY.Y...",
          ".........",
          ".........",
          "YYYYYYYY.",
          "..YY.....",
          "..YYYY...",
          "..YY.....",
          ".Y.Y.....",
        ],
      ),
      (
        "between",
        [
          "YY....YY.",
          "YY....YY.",
          "..YY.....",
          "..YY.....",
          ".........",
          ".........",
          "....Y....",
          "....Y....",
          ".....Y...",
          ".....Y...",
          ".........",
          ".........",
          ".........",
          "YY....YY.",
          "..YY.....",
          "....Y....",
          ".........",
          "YYYY..YY.",
        ],
      ),
      (
        "notBetween",
        [
          "..YYYY...",
          "..YYYY...",
          "YY..YYYY.",
          "YY..YYYY.",
          "YYYYYYYY.",
          "YYYYYYYY.",
          "YYYY.YYY.",
          "YYYY.YYY.",
          "YYYYY.YY.",
          "YYYYY.YY.",
          "YYYYYYYY.",
          ".........",
          ".........",
          "..YYYY...",
          "YY..YYYY.",
          "YYYY.YYY.",
          "YYYYYYYY.",
          "....YY...",
        ],
      ),
    ] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let worksheet = workbook
        .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
        .unwrap();
      let id = workbook
        .get_id_of_part(&package, &worksheet)
        .unwrap()
        .to_string();
      workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets></workbook>"#).into_bytes()).unwrap();
      let mut rows = String::from(r#"<row r="1"><c r="A1" t="b"><v>1</v></c></row>"#);
      for (index, (kind, payload)) in values.iter().enumerate() {
        let row = index + 3;
        rows.push_str(&format!(r#"<row r="{row}">"#));
        for col in 'B'..='J' {
          rows.push_str(&format!(r#"<c r="{col}{row}" t="{kind}">{payload}</c>"#));
        }
        rows.push_str("</row>");
      }
      let mut formats = String::new();
      for (index, col) in ('B'..='J').enumerate() {
        let first = first_limits[index];
        let second = if matches!(operator, "between" | "notBetween") {
          format!("<formula>{}</formula>", second_limits[index])
        } else {
          String::new()
        };
        formats.push_str(&format!(r#"<conditionalFormatting sqref="{col}3:{col}20"><cfRule type="cellIs" operator="{operator}" priority="1"><formula>{first}</formula>{second}</cfRule></conditionalFormatting>"#));
      }
      worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows}</sheetData>{formats}</worksheet>"#).into_bytes()).unwrap();
      let import =
        ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
      let sheet = &import.sheets[0];
      for (index, pattern) in expected.iter().enumerate() {
        for (column, expected) in pattern.bytes().enumerate() {
          let format = &sheet.metrics.conditions.conditional_formats[column];
          let address = CellAddress {
            col: column as u32 + 2,
            row: index as u32 + 3,
          };
          assert_eq!(
            conditional_cell_is_matches(&import, sheet, &format.ranges, &format.rules[0], address),
            expected == b'Y',
            "{operator}: {address:?}"
          );
        }
      }
    }
  }

  #[test]
  fn constant_data_bar_scales_have_finite_geometry() {
    use ooxmlsdk::schemas::x14::DataBarAxisPositionValues as Axis;
    for value in [-3.0, 0.0, 3.0] {
      for axis in [Axis::Automatic, Axis::Middle, Axis::None] {
        let (start, end, axis) = data_bar_extent(value, value, value, 0.0, 1.0, axis).unwrap();
        assert!(start.is_finite() && end.is_finite());
        assert!((0.0..=1.0).contains(&start) && (0.0..=1.0).contains(&end));
        assert!(axis.is_none_or(|axis| axis.is_finite()));
      }
    }
  }

  #[test]
  fn axis_free_data_bars_keep_both_lengths_when_thresholds_coincide() {
    use ooxmlsdk::schemas::x14::DataBarAxisPositionValues as Axis;
    for (value, expected) in [(-0.5, 0.2), (0.0, 0.4), (0.5, 0.6)] {
      let (start, end, axis) = data_bar_extent(value, 0.0, 0.0, 0.2, 0.6, Axis::None).unwrap();
      assert_eq!(start, 0.0);
      assert!((end - expected).abs() < 1.0e-12);
      assert_eq!(axis, None);
    }
  }

  #[test]
  fn data_bars_without_an_axis_keep_descending_thresholds() {
    use ooxmlsdk::schemas::x14::DataBarAxisPositionValues as Axis;
    for (value, expected) in [(-2.0, 0.9), (0.0, 0.9), (1.0, 0.74), (5.0, 0.1), (6.0, 0.1)] {
      let (start, end, axis) = data_bar_extent(value, 5.0, 0.0, 0.1, 0.9, Axis::None).unwrap();
      assert_eq!(start, 0.0);
      assert!((end - expected).abs() < 1.0e-12);
      assert_eq!(axis, None);
    }
  }

  #[test]
  fn print_area_unions_preserve_quoted_sheet_names() {
    // Splitting inside this actual sheet name used to interpret the fragment
    // 'Sheet1 as a cell address and invent a second empty print area.
    assert_eq!(
      parse_defined_name_ranges("'Sheet1, Sheet3'!$A$1:$H$17"),
      vec![CellRange::new(
        CellAddress { col: 1, row: 1 },
        CellAddress { col: 8, row: 17 },
      )]
    );
    let expected = vec![
      CellRange::new(
        CellAddress { col: 1, row: 1 },
        CellAddress { col: 2, row: 2 },
      ),
      CellRange::new(
        CellAddress { col: 4, row: 3 },
        CellAddress { col: 4, row: 5 },
      ),
    ];
    assert_eq!(
      parse_defined_name_ranges("='O''Brien, Q1'!$A$1:$B$2, 'O''Brien, Q1'!$D$3:$D$5"),
      expected
    );
    assert_eq!(
      parse_defined_name_ranges("Sheet1!$A$1:$B$2,Sheet1!$D$3:$D$5"),
      expected
    );
  }

  #[test]
  fn print_title_unions_preserve_quoted_sheet_names() {
    let formula = "='O''Brien, Q1'!$3:$4, 'O''Brien, Q1'!$C:$D";
    assert_eq!(
      parse_print_title_rows(formula),
      Some(CellRange::new(
        CellAddress { col: 1, row: 3 },
        CellAddress { col: 1, row: 4 },
      ))
    );
    assert_eq!(
      parse_print_title_columns(formula),
      Some(CellRange::new(
        CellAddress { col: 3, row: 1 },
        CellAddress { col: 4, row: 1 },
      ))
    );
    assert_eq!(parse_print_title_rows("'O''Brien, Q1'!$C:$D"), None);
    assert_eq!(parse_print_title_columns("'O''Brien, Q1'!$3:$4"), None);
  }

  #[test]
  fn dynamic_print_area_uses_the_evaluated_reference() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let id = workbook
      .get_id_of_part(&package, &worksheet)
      .unwrap()
      .to_string();
    workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets><definedNames><definedName name="Full_Print">'Sheet1'!$A$1:$J$497</definedName><definedName name="Header_Row">ROW('Sheet1'!$17:$17)</definedName><definedName name="Values_Entered">0</definedName><definedName name="Last_Row">IF(Values_Entered,99,Header_Row)</definedName><definedName name="_xlnm.Print_Area" localSheetId="0">OFFSET(Full_Print,0,0,Last_Row)</definedName></definedNames></workbook>"#).into_bytes()).unwrap();
    worksheet
      .set_data(
        &mut package,
        br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:J497"/><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#
          .to_vec(),
      )
      .unwrap();

    let import = ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
    let names = CalcPrintNamedRanges::from_import(&import, &import.sheets[0]);
    assert_eq!(
      names.resolved_print_areas,
      vec![CellRange::parse_a1_range("A1:J17").unwrap()]
    );
  }

  #[test]
  fn fit_zoom_ignores_trailing_font_only_cells_with_headers() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let id = workbook
      .get_id_of_part(&package, &worksheet)
      .unwrap()
      .to_string();
    workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets></workbook>"#).into_bytes()).unwrap();
    let styles = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="2"><font><sz val="10"/><name val="Arial"/></font><font><b/><sz val="10"/><name val="Arial"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FF000000"/></patternFill></fill></fills><cellXfs count="3"><xf fontId="0"/><xf fontId="1" applyFont="1"/><xf fillId="1" applyFill="1"/></cellXfs></styleSheet>"#.to_vec()).unwrap();
    let mut zooms = Vec::new();
    for (header, tail_style, explicit) in [
      (false, 1, false),
      (true, 1, false),
      (true, 2, false),
      (true, 1, true),
    ] {
      let footer = if header {
        "<headerFooter><oddFooter>Page &amp;P</oddFooter></headerFooter>"
      } else {
        ""
      };
      worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetPr><pageSetUpPr fitToPage="1"/></sheetPr><sheetFormatPr defaultColWidth="12" defaultRowHeight="15"/><sheetData><row r="1"><c r="L1"><v>1</v></c><c r="M1" s="{tail_style}"/></row></sheetData><pageMargins left="0.5" right="0.5" top="0.5" bottom="0.5" header="0.25" footer="0.25"/><pageSetup paperSize="9" fitToWidth="1" fitToHeight="0"/>{footer}</worksheet>"#).into_bytes()).unwrap();
      let mut import =
        ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
      let sheet = &import.sheets[0];
      let area = CellRange::parse_a1_range("A1:M1").unwrap();
      let named = CalcPrintNamedRanges {
        resolved_print_areas: if explicit { vec![area] } else { Vec::new() },
        ..Default::default()
      };
      let mut text_metrics = TextMetrics::new();
      let areas = print_areas_for_sheet(&import, sheet, &named, f32::INFINITY, &mut text_metrics);
      zooms.push(fit_zoom_to_pages(
        &import,
        sheet,
        &areas,
        &named,
        (1, 0),
        sheet.page_settings.page_size_pt(),
        &mut text_metrics,
      ));
      if !explicit {
        let fit = CalcPrintDocument::from_import(&import);
        let expected_end = if tail_style == 1 { 12 } else { 13 };
        assert_eq!(fit.pages.len(), 1);
        assert_eq!(fit.pages[0].area.unwrap().end.col, expected_end);

        import.sheets[0].page_settings.fit_to_page = false;
        import.sheets[0]
          .metrics
          .settings
          .properties
          .page_setup
          .fit_to_page = false;
        let fixed = CalcPrintDocument::from_import(&import);
        assert_eq!(
          fixed.pages.last().unwrap().area.unwrap().end.col,
          expected_end,
        );
      }
    }
    assert!(zooms[0] < 100);
    assert_eq!(zooms[0], zooms[1]);
    assert!(
      zooms[2] < zooms[1],
      "visible fill must enlarge the fit extent"
    );
    assert_eq!(zooms[2], zooms[3], "explicit print area keeps blank cells");
  }

  #[test]
  fn oversized_text_cell_keeps_physical_horizontal_page_extent() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let id = workbook
      .get_id_of_part(&package, &worksheet)
      .unwrap()
      .to_string();
    workbook
      .set_data(
        &mut package,
        format!(
          r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets></workbook>"#
        )
        .into_bytes(),
      )
      .unwrap();
    let styles = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    styles
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="2"><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="24"/><name val="Calibri"/></font></fonts><fills count="1"><fill><patternFill patternType="none"/></fill></fills><borders count="1"><border/></borders><cellXfs count="2"><xf fontId="0"/><xf fontId="1" applyFont="1"/></cellXfs></styleSheet>"#.to_vec(),
      )
      .unwrap();
    worksheet
      .set_data(
        &mut package,
        br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1"/><sheetFormatPr defaultRowHeight="15"/><cols><col min="1" max="1" width="255" customWidth="1"/></cols><sheetData><row r="1"><c r="A1" s="1" t="inlineStr"><is><t>Content of the table is not important. All fields must be used, in order to save values as shared items</t></is></c></row></sheetData><pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/><pageSetup paperSize="9" scale="100"/></worksheet>"#.to_vec(),
      )
      .unwrap();

    let import = ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
    let print = CalcPrintDocument::from_import(&import);
    assert_eq!(print.pages.len(), 3);
    assert_eq!(print.pages[0].area.unwrap().start.col, 1);
    assert!(print.pages[1].area.unwrap().start.col > 1);
  }

  #[test]
  fn scaled_header_footer_stays_inside_authored_page_margins() {
    let mut settings = CalcPageSettings::default();
    settings.margin_left_in = 0.5;
    settings.margin_right_in = 0.5;
    settings.margin_top_in = 1.0;
    settings.margin_bottom_in = 0.5;
    settings.margin_header_in = 0.5;
    settings.margin_footer_in = 0.25;
    settings.scale = 90;
    let without_footer = print_content_size_pt(&settings);
    settings.header_footer.odd_footer = Some("&L&F".to_string());
    let with_footer = print_content_size_pt(&settings);
    let (page_width, page_height) = settings.page_size_pt();

    assert_eq!(with_footer, without_footer);
    assert!((with_footer.0 - (page_width - 72.0)).abs() <= f32::EPSILON);
    assert!((with_footer.1 - (page_height - 108.0)).abs() <= f32::EPSILON);
  }

  #[test]
  fn native_letter_and_a4_row_breaks_share_the_realized_title_and_cell_grid() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // Native 24 controls distinguish requested paper from the final A4 PDF,
    // automatic caches from manual rows, and per-row from accumulated scale.
    // Simplify paint without changing the measured fonts and title-row grid.
    for (zoom, paper_size, manual, first_end) in [
      (86, None, false, 49),
      (86, None, true, 47),
      (86, Some(1), false, 49),
      (86, Some(1), true, 47),
      (86, Some(9), false, 52),
      (86, Some(9), true, 51),
      (100, None, false, 42),
      (100, None, true, 41),
      (100, Some(1), false, 42),
      (100, Some(1), true, 41),
      (100, Some(9), false, 45),
      (100, Some(9), true, 44),
    ] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let properties = package.add_extended_file_properties_part().unwrap();
      properties.set_data(&mut package, br#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>Microsoft Excel</Application><AppVersion>15.0300</AppVersion></Properties>"#.to_vec()).unwrap();
      let workbook = package.add_workbook_part().unwrap();
      let worksheet = workbook
        .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
        .unwrap();
      let id = workbook
        .get_id_of_part(&package, &worksheet)
        .unwrap()
        .to_string();
      workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Rows" sheetId="1" r:id="{id}"/></sheets><definedNames><definedName name="_xlnm.Print_Area" localSheetId="0">Rows!$A$1:$H$109</definedName><definedName name="_xlnm.Print_Titles" localSheetId="0">Rows!$1:$9</definedName></definedNames></workbook>"#).into_bytes()).unwrap();
      let styles = workbook
        .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
        .unwrap();
      styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="6"><font><sz val="10"/><name val="Arial"/></font><font><b/><sz val="10"/><name val="Arial"/></font><font><b/><sz val="18"/><name val="Arial"/></font><font><b/><sz val="14"/><name val="Arial"/></font><font><b/><sz val="12"/><name val="Arial"/></font><font><sz val="13"/><name val="Arial"/></font></fonts><cellXfs count="6"><xf fontId="0"/><xf fontId="1" applyAlignment="1"><alignment horizontal="center"/></xf><xf fontId="2" applyAlignment="1"><alignment horizontal="center"/></xf><xf fontId="3" applyAlignment="1"><alignment horizontal="center"/></xf><xf fontId="4" applyAlignment="1"><alignment horizontal="center"/></xf><xf fontId="5" applyAlignment="1"><alignment horizontal="justify" vertical="top" wrapText="1"/></xf></cellXfs></styleSheet>"#.to_vec()).unwrap();
      let manual_attribute = if manual { r#" customHeight="1""# } else { "" };
      let rows = (10..=109)
        .map(|row| format!(r#"<row r="{row}" ht="17"{manual_attribute}><c r="A{row}" s="5" t="inlineStr"><is><t>R{row:03}</t></is></c></row>"#))
        .collect::<String>();
      let paper_attribute =
        paper_size.map_or_else(String::new, |paper| format!(r#" paperSize="{paper}""#));
      worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac"><sheetViews><sheetView workbookViewId="0"/></sheetViews><sheetFormatPr defaultRowHeight="13" zeroHeight="1" x14ac:dyDescent="0.15"/><cols><col min="1" max="8" width="8" customWidth="1"/></cols><sheetData><row r="1"><c r="A1" s="2" t="inlineStr"><is><t>Title</t></is></c></row><row r="2"><c r="A2" s="2"/></row><row r="3" ht="18"><c r="A3" s="3" t="inlineStr"><is><t>Subtitle</t></is></c></row><row r="4" ht="17" thickBot="1"><c r="A4" s="4"/></row><row r="5"><c r="A5" s="1"/></row><row r="6"><c r="A6" s="1"/></row><row r="7"><c r="A7" s="1"/></row><row r="8" ht="14" thickBot="1"><c r="A8" s="1"/></row><row r="9" ht="7.5" customHeight="1"><c r="A9"/></row>{rows}</sheetData><mergeCells count="3"><mergeCell ref="A1:H2"/><mergeCell ref="A3:H3"/><mergeCell ref="A4:H4"/></mergeCells><pageMargins left="0.75" right="0.75" top="1" bottom="1" header="0.5" footer="0.5"/><pageSetup scale="{zoom}"{paper_attribute}/></worksheet>"#).into_bytes()).unwrap();
      let import =
        ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
      let print = CalcPrintDocument::from_import(&import);
      assert_eq!(
        print.pages[0].area.unwrap().end.row,
        first_end,
        "zoom={zoom}, paper={paper_size:?}, manual={manual}"
      );
      assert_eq!(print.pages[1].area.unwrap().start.row, first_end + 1);
      assert_eq!(
        print.pages[1].area.unwrap().end.row,
        (first_end + first_end - 9).min(109),
        "continuation: zoom={zoom}, paper={paper_size:?}, manual={manual}"
      );
    }
  }

  #[test]
  fn explicit_print_area_keeps_blank_pages_after_nonempty_cells() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // Native Normal Arial20 controls keep the empty horizontal page at 100%;
    // 50/63% and the implicit used range each have a single page.
    for explicit in [false, true] {
      for zoom in [50, 63, 100] {
        let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
        let properties = package.add_extended_file_properties_part().unwrap();
        properties.set_data(&mut package, br#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>Microsoft Excel</Application><AppVersion>15.0300</AppVersion></Properties>"#.to_vec()).unwrap();
        let workbook = package.add_workbook_part().unwrap();
        let worksheet = workbook
          .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
          .unwrap();
        let id = workbook
          .get_id_of_part(&package, &worksheet)
          .unwrap()
          .to_string();
        let area = if explicit {
          r#"<definedNames><definedName name="_xlnm.Print_Area" localSheetId="0">Area!$A$1:$E$13</definedName></definedNames>"#
        } else {
          ""
        };
        workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Area" sheetId="1" r:id="{id}"/></sheets>{area}</workbook>"#).into_bytes()).unwrap();
        let styles = workbook
          .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
          .unwrap();
        styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="2"><font><sz val="20"/><name val="Arial"/></font><font><sz val="12"/><name val="Arial"/></font></fonts><cellXfs count="2"><xf fontId="0"/><xf fontId="1"/></cellXfs></styleSheet>"#.to_vec()).unwrap();
        worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetFormatPr baseColWidth="10" defaultColWidth="0" defaultRowHeight="13"/><cols><col min="1" max="1" width="2.6640625" customWidth="1"/><col min="2" max="2" width="30" customWidth="1"/><col min="3" max="3" width="6.5" customWidth="1"/><col min="4" max="4" width="10" customWidth="1"/><col min="5" max="5" width="2.6640625" customWidth="1"/></cols><sheetData><row r="6" ht="50" customHeight="1"><c r="B6" s="1" t="inlineStr"><is><t>TARGET</t></is></c></row></sheetData><pageMargins left="0.75" right="0.75" top="1" bottom="1" header="0.5" footer="0.5"/><pageSetup scale="{zoom}"/></worksheet>"#).into_bytes()).unwrap();
        let import =
          ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
        let print = CalcPrintDocument::from_import(&import);
        assert_eq!(
          print.pages.len(),
          if explicit && zoom == 100 { 2 } else { 1 },
          "explicit={explicit}, zoom={zoom}"
        );
        assert!(
          print.pages[0]
            .cells
            .iter()
            .any(|cell| cell.rendered_text == "TARGET")
        );
        if print.pages.len() == 2 {
          assert!(print.pages[1].area.unwrap().start.col > 2);
          assert!(print.pages[1].has_explicit_print_area);
        }
      }
    }
  }

  #[test]
  fn row_page_breaks_use_physical_grid_capacity_at_each_zoom() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // These logical row metrics are isolated from font selection here. The
    // Office controls realize them from DengXian/Courier New; worksheet tests
    // cover that conversion separately. Last rows below are observed PDF and
    // Excel HPageBreaks results, including margins on either side of a dot.
    for (mixed, zoom, top, bottom, last_row) in [
      (true, 100, 0.75, 0.75, 56),
      (true, 100, 0.75, 0.74, 56),
      (true, 100, 0.75, 0.739, 57),
      (true, 100, 0.75, 0.73, 57),
      (true, 100, 0.74, 0.75, 56),
      (true, 100, 0.73, 0.75, 57),
      (false, 100, 0.75, 0.71, 58),
      (false, 100, 0.75, 0.705, 58),
      (false, 100, 0.75, 0.7045, 59),
      (false, 100, 0.75, 0.70, 59),
      (false, 50, 0.75, 0.705, 117),
      (false, 50, 0.75, 0.7045, 118),
      (false, 50, 0.75, 0.70, 118),
      (false, 200, 0.75, 0.525, 30),
      (false, 200, 0.75, 0.510, 30),
    ] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let worksheet = workbook
        .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
        .unwrap();
      let id = workbook.get_id_of_part(&package, &worksheet).unwrap();
      let xml = format!(
        r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets></workbook>"#
      );
      workbook.set_data(&mut package, xml.into_bytes()).unwrap();
      let rows = (1..=170)
        .map(|row| {
          let height = if mixed && row == 1 {
            r#" ht="22.2" customHeight="1""#
          } else if mixed && row >= 5 {
            r#" ht="12.72" customHeight="1""#
          } else {
            ""
          };
          format!(r#"<row r="{row}"{height}><c r="A{row}"><v>{row}</v></c></row>"#)
        })
        .collect::<String>();
      let xml = format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetViews><sheetView workbookViewId="0"/></sheetViews><sheetFormatPr defaultRowHeight="12.48" customHeight="1"/><sheetData>{rows}</sheetData><pageMargins left="0.7" right="0.7" top="{top}" bottom="{bottom}" header="0.3" footer="0.3"/><pageSetup paperSize="9" scale="{zoom}"/></worksheet>"#
      );
      worksheet.set_data(&mut package, xml.into_bytes()).unwrap();
      let import =
        ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
      assert!((import.sheets[0].row_height_pt(2) - 12.48).abs() < 1.0e-5);
      let print = CalcPrintDocument::from_import(&import);
      assert_eq!(
        print.pages[0].area.unwrap().end.row,
        last_row,
        "mixed={mixed} zoom={zoom} top={top} bottom={bottom}"
      );
      assert_eq!(print.pages[1].area.unwrap().start.row, last_row + 1);
    }
  }

  #[test]
  fn repeated_rows_reserve_scaled_space_only_on_continuation_pages() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // Isolate pagination from font realization with authored 20pt rows.
    // Office's 71/100% controls keep the same first-page boundary with and
    // without titles; subsequent pages prepend the title at document zoom.
    for (zoom, first_end, second_end) in [(50, 69, 136), (100, 34, 66), (200, 17, 32)] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let worksheet = workbook
        .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
        .unwrap();
      let id = workbook.get_id_of_part(&package, &worksheet).unwrap();
      let xml = format!(
        r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets><definedNames><definedName name="_xlnm.Print_Titles" localSheetId="0">Sheet1!$3:$4</definedName></definedNames></workbook>"#
      );
      workbook.set_data(&mut package, xml.into_bytes()).unwrap();
      let rows = (1..=150)
        .map(|row| {
          format!(r#"<row r="{row}" ht="20" customHeight="1"><c r="A{row}"><v>{row}</v></c></row>"#)
        })
        .collect::<String>();
      let xml = format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetViews><sheetView workbookViewId="0"/></sheetViews><sheetFormatPr defaultRowHeight="20" customHeight="1"/><sheetData>{rows}</sheetData><pageMargins left="0.5" right="0.5" top="1" bottom="1" header="0.3" footer="0.3"/><pageSetup paperSize="9" scale="{zoom}"/></worksheet>"#
      );
      worksheet.set_data(&mut package, xml.into_bytes()).unwrap();
      let import =
        ExcelImport::import_document(&package, &crate::LayoutOptions::default()).unwrap();
      let print = CalcPrintDocument::from_import(&import);
      assert_eq!(
        print.pages[0].area.unwrap().end.row,
        first_end,
        "zoom={zoom}"
      );
      assert!(print.pages[0].titles.rows.is_none());
      assert_eq!(print.pages[1].area.unwrap().start.row, first_end + 1);
      assert_eq!(
        print.pages[1].area.unwrap().end.row,
        second_end,
        "zoom={zoom}"
      );
      assert_eq!(print.pages[1].titles.rows.unwrap().start.row, 3);
      assert_eq!(print.pages[1].titles.rows.unwrap().end.row, 4);
    }
  }

  #[test]
  fn page_cell_scan_includes_preceding_and_one_following_column_without_changing_rows() {
    let page = CellRange::new(
      CellAddress { col: 2, row: 3 },
      CellAddress { col: 7, row: 19 },
    );

    assert_eq!(
      page_cell_scan_area(page),
      CellRange::new(
        CellAddress { col: 1, row: 3 },
        CellAddress { col: 8, row: 19 },
      )
    );
  }

  #[test]
  fn raw_zero_based_manual_break_starts_the_next_one_based_row() {
    let page_break = crate::xlsx::worksheet::PageBreakModel {
      id: 51,
      min: 0,
      max: 9,
      manual: true,
      pivot: false,
    };

    assert!(!manual_page_break_starts_at(&page_break, 51, 1));
    assert!(manual_page_break_starts_at(&page_break, 52, 1));
  }

  #[test]
  fn drawing_print_bounds_include_shape_rotation() {
    let anchor = (10.0, 20.0, 90.0, 30.0);
    let (x, y, width, height) = excel_unrotated_anchor_rect(anchor, 90.0);
    let (x, y, width, height) = rotated_drawing_bounds(x, y, width, height, 90.0);

    assert!((x - 10.0).abs() < 0.001);
    assert!((y - 20.0).abs() < 0.001);
    assert!((width - 90.0).abs() < 0.001);
    assert!((height - 30.0).abs() < 0.001);
  }

  #[test]
  fn print_titles_only_repeat_the_prefix_before_the_body() {
    let titles = CellRange::new(
      CellAddress { col: 1, row: 1 },
      CellAddress { col: 1, row: 2 },
    );
    let first_page = CellRange::new(
      CellAddress { col: 1, row: 1 },
      CellAddress { col: 8, row: 20 },
    );
    let later_page = CellRange::new(
      CellAddress { col: 1, row: 21 },
      CellAddress { col: 8, row: 40 },
    );

    let ranges = CalcPrintNamedRanges {
      repeat_rows: Some(titles),
      repeat_columns: Some(CellRange::new(
        CellAddress { col: 1, row: 1 },
        CellAddress { col: 4, row: 1 },
      )),
      ..CalcPrintNamedRanges::default()
    };
    assert_eq!(
      ranges.titles_for_page(Some(first_page)),
      PageTitles::default()
    );
    let overlap = ranges.titles_for_page(Some(CellRange::new(
      CellAddress { col: 3, row: 2 },
      first_page.end,
    )));
    assert_eq!(overlap.rows.unwrap().end.row, 1);
    assert_eq!(overlap.columns.unwrap().end.col, 2);
    assert_eq!(
      overlap.corner(),
      Some(CellRange::new(
        CellAddress { col: 1, row: 1 },
        CellAddress { col: 2, row: 1 }
      ))
    );
    assert_eq!(
      ranges.titles_for_page(Some(later_page)).rows,
      Some(CellRange::new(
        CellAddress { col: 1, row: 1 },
        CellAddress { col: 8, row: 2 },
      ))
    );
  }

  #[test]
  fn required_integer_zeroes_are_padded_without_reinterpreting_literals() {
    // ECMA-376 18.8.31: 0 is a required digit, whereas quoted/escaped 0 is text.
    for (raw, code, expected) in [
      ("12", "00000", "00012"),
      ("-12", "00000", "-00012"),
      ("0", "00000", "00000"),
      ("123456", "00000", "123456"),
      ("12.36", "000.0", "012.4"),
      ("45.63", ".0", "45.6"),
      ("1.51", ".00", "1.51"),
      ("0", ".00", ".00"),
      ("-0.225", ".00", "-.23"),
      ("0.25", ".00%", "25.00%"),
      ("1.51", r#""P ".00"#, "P 1.51"),
      ("1.51", r#"".".00"#, ".1.51"),
      ("1.51", r"\.00", ".02"),
      ("12", "000,000", "000,012"),
      ("12", "##0", "12"),
      ("12", r#"0"0"0"#, "102"),
      ("12", r"0\00", "102"),
      ("5", "000.0E+00", "005.0E+00"),
    ] {
      assert_eq!(
        rendered_number_text(raw, Some(code), None, false).0,
        expected,
        "{raw}: {code}"
      );
    }
  }

  #[test]
  fn numeric_format_colors_follow_sections_and_ignore_literal_markers() {
    let styles = super::super::styles::StylesCatalog::default();
    let red = Some(NumberFormatColor::Explicit(RgbColor { r: 255, g: 0, b: 0 }));
    let blue = Some(NumberFormatColor::Explicit(RgbColor { r: 0, g: 0, b: 255 }));
    let cell_font = Some(NumberFormatColor::CellFont);
    for (raw, code, expected) in [
      ("-130", r##"\€#,##0.00;[RED]"-€"#,##0.00"##, red),
      ("130", r##"\€#,##0.00;[RED]"-€"#,##0.00"##, cell_font),
      ("0", "0;[Red]-0;[Blue]0", blue),
      ("-1", "[Red]0", red),
      ("1", "[Color3]0", red),
      ("1", r#""[Red]"0"#, None),
      ("1", r"\[Red\]0", None),
      ("50", "[Red][<=100]0;[Blue][>100]0", red),
      ("150", "[Red][<=100]0;[Blue][>100]0", blue),
      ("10", "[Red][<0]0;[Blue][>100]0;0", cell_font),
      ("-1", "[Red]0;[Blue][<0]0", blue),
      ("7", "0;0;0;[Red]@", cell_font),
    ] {
      assert_eq!(
        numeric_format_color(code, raw, None, &styles),
        expected,
        "{raw}: {code}"
      );
    }
    for data_type in [
      x::CellValues::Boolean,
      x::CellValues::Error,
      x::CellValues::SharedString,
    ] {
      assert_eq!(
        numeric_format_color("[Red]0", "1", Some(data_type), &styles),
        None
      );
    }
  }

  #[test]
  fn fraction_formats_keep_mixed_parts_and_selected_negative_signs() {
    for (raw, code, expected) in [
      (
        "-3.1415926535897931",
        r"#\ ?/?;[Red]\-#\ #/#####",
        "-3 14093/99532",
      ),
      ("3.1415926535897931", r"#\ ?/?;[Red]\-#\ #/#####", "3 1/7"),
      ("3.1415926535897931", "??/?", "22/7"),
      ("7", "??/?", "7/1"),
      ("16", "??/?", "16/1"),
      ("7", "# ?/?", "7"),
      ("-0.25", "# ?/2", "-1/2"),
      ("1.25", "# ?/8", "1 2/8"),
      ("0.125", "# ??/100", "13/100"),
      ("-1.05", "# ?/10", "-1 1/10"),
      ("1.15", "# ?/10", "1 1/10"),
      ("1.095", "# ??/100", "1 10/100"),
      ("-0.01", "# ?/2", "-0"),
      ("1.875", "# ?/4", "2"),
      ("0.25", "# ?/?", "1/4"),
      ("0.25", "0 ?/?", "0 1/4"),
      ("1.999999", "# ?/?", "2"),
      ("0.00046296333332685726", r"#\ ??/?????????", "4051/8750153"),
      ("-1.01", "# ??/??", "-1 1/99"),
      ("-1.5", r##""AMT "# ?/?"##, "-AMT 1 1/2"),
      ("1.5", r#"# ?/?" 00""#, "1 1/2 00"),
    ] {
      assert_eq!(
        rendered_number_text(raw, Some(code), None, false).0,
        expected,
        "{raw}: {code}"
      );
    }
  }

  #[test]
  fn system_long_date_markers_ignore_literal_and_later_section_text() {
    assert!(uses_system_long_date_format(
      "[Red][$-f800]dddd, mmmm dd, yyyy"
    ));
    for code in [
      r#""[$-F800]"d-mmm"#,
      r"\[$-F800\]d-mmm",
      "d-mmm;[$-F800]dddd",
      "[$-F800",
    ] {
      assert!(!uses_system_long_date_format(code), "{code}");
    }
    assert_eq!(
      rendered_number_text_for_locale(
        "43486",
        Some(r#""[$-F800]"d-mmm"#),
        None,
        DateSystem::Date1900,
        Some("en-US")
      )
      .0,
      "[$-F800]21-Jan",
    );
  }

  #[test]
  fn optional_number_placeholders_omit_zeroes_but_keep_required_digits() {
    for (raw, code, expected) in [
      ("0", "#", ""),
      ("0", "?", ""),
      ("0", "0", "0"),
      ("0", "000", "000"),
      ("0.1", "#", ""),
      ("1", "#", "1"),
      ("0.25", "#.00", ".25"),
      ("0.25", "0.00", "0.25"),
      ("0", "#0.#", "0."),
      ("1000", "#0.#", "1000."),
      ("600.3", "#0.#", "600.3"),
      ("1.2", "0.###", "1.2"),
      ("1", "0.#0", "1.00"),
      ("1.2", "0.#0#", "1.20"),
      ("1.201", "0.#0#", "1.201"),
      ("1.2", r#"0.??" kg""#, "1.2  kg"),
      ("0", r#"[=0]?;0.00"#, ""),
      ("0", r#"[=0]?;0.00;"unused""#, ""),
    ] {
      assert_eq!(
        rendered_number_text(raw, Some(code), None, false).0,
        expected,
        "{raw}: {code}"
      );
    }
  }

  #[test]
  fn conditional_number_format_sections_share_value_and_color_selection() {
    let compact = r#"[>999999]#,,"M";[>999]#,"K";#"#;
    let precise = r#"[>999999]#.000,,"M";[>999]#.000,"K";#.000"#;
    for (raw, code, expected) in [
      ("1.02", compact, "1"),
      ("999", compact, "999"),
      ("1000", compact, "1K"),
      ("102102.102", compact, "102K"),
      ("999999", compact, "1000K"),
      ("1000000", compact, "1M"),
      ("1.02", precise, "1.020"),
      ("1021.02", precise, "1.021K"),
      ("1021021.02", precise, "1.021M"),
      ("1021021021.02", precise, "1021.021M"),
      ("0", r#"[=0]"none";0.00"#, "none"),
      ("0", r#"[=0]"A"\ "B";0"#, "A B"),
      ("0", r#"[=0]"A\B";0"#, r"A\B"),
      ("0.125", r#"[<0]"";0%"#, "13%"),
      ("1.0854695347222223", "[<0][h]:mm", "1.085469535"),
      (
        "1.25",
        "[=0]?;[<4.16666666666667][hh]:mm:ss;[hh]:mm",
        "30:00:00",
      ),
      ("5", "[=0]?;[<4.16666666666667][hh]:mm:ss;[hh]:mm", "120:00"),
      ("43486", "[>50000][$-804]dddd;[$-409]mmm", "Jan"),
      ("12345", "[>9999]0.00E+00;0.0", "1.23E+04"),
      ("123", "[>9999]0.00E+00;0.0", "123.0"),
      ("1.25", "[>10]0;[<0]0;General", "1.25"),
      ("0", "0;[<0]0", "0"),
    ] {
      assert_eq!(
        rendered_number_text(raw, Some(code), None, false).0,
        expected,
        "{raw}: {code}"
      );
    }
    let styles = super::super::styles::StylesCatalog::default();
    let colored = r#"[Red][<=100]0.0" low";[Blue][>100]0.00" high""#;
    for (raw, expected, color) in [
      ("100", "100.0 low", RgbColor { r: 255, g: 0, b: 0 }),
      ("101", "101.00 high", RgbColor { r: 0, g: 0, b: 255 }),
    ] {
      assert_eq!(
        rendered_number_text(raw, Some(colored), None, false).0,
        expected
      );
      assert_eq!(
        numeric_format_color(colored, raw, None, &styles),
        Some(NumberFormatColor::Explicit(color))
      );
    }
  }

  #[test]
  fn elapsed_time_formats_preserve_totals_padding_and_literal_brackets() {
    // Preserve the workbook's cached and authored decimal serials.
    let cached_serial = "3.14159265358979".parse::<f64>().unwrap();
    let authored_serial = "3.14159".parse::<f64>().unwrap();
    for (value, code, expected) in [
      (1.10538194444444, "[h]:mm:ss", "26:31:45"),
      (1.40650462962963, "[h]:mm:ss", "33:45:22"),
      (1.25, "[h]:mm:ss;@", "30:00:00"),
      (0.0625, "[h]:mm", "1:30"),
      (0.0625, "[HH]:mm", "01:30"),
      (90.0 / 86_400.0, "[m]:ss", "1:30"),
      (90.0 / 86_400.0, "[MM]:ss", "01:30"),
      (3_735.8 / 86_400.0, "[mm]:ss", "62:16"),
      (5.0 / 86_400.0, "[s]", "5"),
      (5.0 / 86_400.0, "[SS]", "05"),
      (0.25 / 86_400.0, "[s].00", "0.25"),
      (0.25 / 86_400.0, "[ss].00", "00.25"),
      (cached_serial, "[ss].00", "271433.61"),
      (authored_serial, "[h]:mm:ss.000", "75:23:53.376"),
      (authored_serial, r#"s:m" @ hour "[hh]"#, "53:23 @ hour 1293"),
      (
        authored_serial,
        r#""It was "[h]" [yes, "h"] hours and "mm:ss"#,
        "It was 75 [yes, 75] hours and 23:53",
      ),
      (-1.25, "[h]", "-30"),
      (1.25, r#""[hh] "[h]:mm"#, "[hh] 30:00"),
      (1.25, "_时[h]:mm", "30:00"),
    ] {
      let (text, state) = rendered_number_text(&value.to_string(), Some(code), None, false);
      assert_eq!(text, expected, "{value}: {code}");
      assert_eq!(state, NumberFormatRenderState::ElapsedTime, "{code}");
    }
    for code in [r#""[hh]" h:mm"#, r"\[hh\] h:mm", "h:mm:ss"] {
      assert_eq!(
        ooxmlsdk_formula::calc::number_format::format_elapsed_time(1.25, code, false, |_, _, _| {
          None
        }),
        Ok(None),
        "{code}"
      );
    }
    assert_eq!(
      rendered_number_text("-1.25", Some("[h]:mm;([h]:mm)"), None, true),
      ("(30:00)".to_owned(), NumberFormatRenderState::ElapsedTime)
    );
    assert_eq!(
      rendered_number_text("-1.25", Some("[h]:mm;([h]:mm)"), None, false).1,
      NumberFormatRenderState::InvalidDate
    );
  }

  #[test]
  fn negative_numbers_keep_the_sign_before_literal_prefixes() {
    for (raw, code, expected) in [
      ("-12.5", r#""AMT"\ #,##0.00"#, "-AMT 12.50"),
      ("12.5", r#""AMT"\ #,##0.00"#, "AMT 12.50"),
      ("-38", r##""$"#,##0"##, "-$38"),
      ("-5.2", r#""NEG"\ 0.00;("NEG"\ 0.00)"#, "(NEG 5.20)"),
      ("-1.2", r#""P "0.00;"N "0.00"#, "N 1.20"),
      ("1.2", r##""P" #,##0.00; "N" #,##0.00;0;@"##, "P 1.20"),
      ("-1.2", r##""P" #,##0.00; "N" #,##0.00;0;@"##, "N 1.20"),
      ("1.2", r#""P"  0.00"#, "P  1.20"),
      ("1.2", r#"0.00 "units""#, "1.20 units"),
      ("-0.125", r#""rate "0.0%"#, "-rate 12.5%"),
      ("-12300", r#""mass "0.00E+00"#, "-mass 1.23E+04"),
      (
        "-12300",
        r#""mass "0.00E+00;("mass "0.00E+00)"#,
        "(mass 1.23E+04)",
      ),
    ] {
      assert_eq!(
        rendered_number_text(raw, Some(code), None, false).0,
        expected,
        "{raw}: {code}",
      );
    }
  }

  #[test]
  fn decimal_format_rounding_preserves_half_ties_and_scientific_carries() {
    for (raw, code, expected) in [
      ("1.005", "0.00", "1.01"),
      ("1.004", "0.00", "1.00"),
      ("1.0049", "0.00", "1.00"),
      ("-1.005", "0.00", "-1.01"),
      ("1.25", "0.0", "1.3"),
      ("-1.25", "0.0", "-1.3"),
      ("9.995", "0.00", "10.00"),
      ("999.995", "#,##0.00", "1,000.00"),
      ("0.01005", "0.00%", "1.01%"),
      ("1005", "0.00,", "1.01"),
      ("1.005", "0.00E+00", "1.01E+00"),
      ("9.995", "0.00E+00", "1.00E+01"),
      ("999.95", "##0.0E+00", "1.0E+03"),
      ("-9.995", "0.00E+00;(0.00E+00)", "(1.00E+01)"),
    ] {
      assert_eq!(
        rendered_number_text(raw, Some(code), None, false).0,
        expected,
        "{raw}: {code}",
      );
    }
  }

  #[test]
  fn scientific_number_formats_separate_mantissa_and_exponent() {
    // ECMA-376 §18.8.31: E+/E- select the exponent sign policy, and
    // placeholders after E belong to the exponent rather than the fraction.
    for (raw, code, expected) in [
      ("103000000", "0.00E+00", "1.03E+08"),
      ("0.00123", "0.00E+00", "1.23E-03"),
      ("-12300", "0.00E-00", "-1.23E04"),
      ("0", "0.00E+00", "0.00E+00"),
      ("12300", "0.0e+000", "1.2e+004"),
      ("12345", "##0.0E+0", "12.3E+3"),
      ("0.012345", "##0.0E+0", "12.3E-3"),
      ("9.9996", "0.00E+00", "1.00E+01"),
      ("999.96", "##0.0E+0", "1.0E+3"),
      ("5e-324", "0.00E+00", "5.00E-324"),
      ("1.7976931348623157e308", "0.00E+00", "1.80E+308"),
      ("12300", r#""mass "0.00E+00" kg""#, "mass 1.23E+04 kg"),
      ("12300", r#"0.00"x"E+00" kg""#, "1.23xE+04 kg"),
      ("1.26", r#"0.0"0"E+00"#, "1.30E+00"),
      ("-12300", "0.00E+00;(0.00E+00)", "(1.23E+04)"),
      ("12300000", "0.0,,E+00", "1.2E+01"),
      ("12", r#""E+00 "0"#, "E+00 12"),
    ] {
      let (text, state) = rendered_number_text(raw, Some(code), None, false);
      assert_eq!(text, expected, "{raw}: {code}");
      assert_eq!(state, NumberFormatRenderState::Number, "{code}");
    }
    // Scientific notation does not remove the percentage value category.
    assert_eq!(
      rendered_number_text("0.0123", Some("0.00E+00%"), None, false),
      ("1.23E+00%".to_string(), NumberFormatRenderState::Percent)
    );
  }

  #[test]
  fn chinese_date_and_time_pictures_keep_localized_periods_and_minutes() {
    for (code, expected) in [
      (r#"yyyy"年"m"月"d"日""#, "2002年7月1日"),
      (r#"h"时"mm"分"ss"秒""#, "17时02分24秒"),
      (r#"上午/下午h"时"mm"分""#, "下午5时02分"),
      (r#"上午/下午h"时"mm"分"ss"秒""#, "下午5时02分24秒"),
    ] {
      let (text, _) = rendered_number_text("37438.71", Some(code), None, false);
      assert_eq!(text, expected, "{code}");
    }
    assert_eq!(
      format_serial_date_time(37438.0, r#"上午/下午h"时"mm"分""#, false, Some("zh-CN")),
      "上午12时00分"
    );
  }

  #[test]
  fn system_time_formats_use_the_format_locale_instead_of_the_saved_picture() {
    for (value, expected) in [
      (0.0, "0:00:00"),
      (0.25, "6:00:00"),
      (0.375, "9:00:00"),
      (0.5, "12:00:00"),
      (60.25, "6:00:00"),
      (40_000.25, "6:00:00"),
    ] {
      for picture in ["[$-F400]h:mm:ss", "[$-F400]hh:mm:ss"] {
        assert_eq!(
          format_serial_date_time(value, picture, false, Some("zh-CN")),
          expected
        );
      }
    }
    for language in ["zh-CN", "en-US"] {
      let expected = if language == "zh-CN" {
        "13:30:55"
      } else {
        "1:30:55 PM"
      };
      assert_eq!(
        rendered_number_text_for_locale(
          "0.56313888888888886",
          Some(r"[$-F400]h:mm:ss\ AM/PM"),
          None,
          DateSystem::Date1900,
          Some(language)
        )
        .0,
        expected,
      );
    }
    assert!(uses_system_date_time_format("[$-f400]h:mm:ss", "$-F400"));
    for code in [
      r#""[$-F400]"h:mm:ss"#,
      r"\[$-F400\]h:mm:ss",
      "h:mm:ss;[$-F400]h:mm",
      "[$-F400",
    ] {
      assert!(!uses_system_date_time_format(code, "$-F400"), "{code}");
    }
    assert!(!uses_system_long_date_format("[$-F400]h:mm:ss"));
    assert!(!uses_system_date_time_format("[$-F800]dddd", "$-F400"));
  }

  #[test]
  fn excel_1900_calendar_preserves_fictitious_days_and_localized_weekdays() {
    // Excel 20326 controls: serials 0/59/60/61, explicit 409/804 LCIDs,
    // system F800/F400, and the same numeric values under date1904.
    for (serial, iso, english, chinese) in [
      (
        0,
        "1900-01-00",
        "Saturday, January 0, 1900",
        "星期六 一月 0 1900",
      ),
      (
        1,
        "1900-01-01",
        "Sunday, January 1, 1900",
        "星期日 一月 1 1900",
      ),
      (
        59,
        "1900-02-28",
        "Tuesday, February 28, 1900",
        "星期二 二月 28 1900",
      ),
      (
        60,
        "1900-02-29",
        "Wednesday, February 29, 1900",
        "星期三 二月 29 1900",
      ),
      (
        61,
        "1900-03-01",
        "Thursday, March 1, 1900",
        "星期四 三月 1 1900",
      ),
    ] {
      for (picture, expected) in [
        ("yyyy-mm-dd", iso),
        ("[$-409]dddd, mmmm d, yyyy", english),
        ("[$-804]dddd mmmm d yyyy", chinese),
      ] {
        assert_eq!(
          format_serial_date_time(serial as f64, picture, false, None),
          expected
        );
      }
    }
    for (picture, expected) in [
      ("d", "0"),
      ("dd", "00"),
      ("mmmm", "January"),
      ("ddd", "Sat"),
      ("e", "1900"),
      (r#""d"dd"d" \d yyyy-mm-dd"#, "d00d d 1900-01-00"),
    ] {
      assert_eq!(format_serial_date_time(0.0, picture, false, None), expected);
    }
    for (picture, expected) in [
      ("[$-F800]dddd, mmmm dd, yyyy", "1900年1月0日"),
      ("[$-F400]h:mm:ss", "0:00:00"),
    ] {
      assert_eq!(
        format_serial_date_time(0.0, picture, false, Some("zh-CN")),
        expected
      );
    }
    for (serial, expected) in [
      (0, "1904-01-01"),
      (1, "1904-01-02"),
      (59, "1904-02-29"),
      (60, "1904-03-01"),
      (61, "1904-03-02"),
    ] {
      assert_eq!(
        format_serial_date_time(serial as f64, "yyyy-mm-dd", true, None),
        expected
      );
    }
  }

  #[test]
  fn calendar_bounds_follow_the_workbook_epoch_and_rounded_time() {
    for (use_1904, limit) in [(false, 2_958_466.0), (true, 2_957_004.0)] {
      for code in ["m/d/yyyy", "hh:mm:ss", "[h]:mm:ss"] {
        for value in [limit - 0.000001, limit, 123456789.0] {
          assert_eq!(
            rendered_number_text(&value.to_string(), Some(code), None, use_1904).1,
            NumberFormatRenderState::InvalidDate
          );
        }
      }
      assert_eq!(
        rendered_number_text(&(limit - 0.5).to_string(), Some("m/d/yyyy"), None, use_1904).0,
        "12/31/9999"
      );
      assert_eq!(
        rendered_number_text("123456789", Some("[h]"), None, use_1904).0,
        "2962962936"
      );
    }
    assert_eq!(
      rendered_number_text("-2", Some("m/d/yyyy"), None, true).0,
      "-1/3/1904"
    );
    assert_eq!(
      rendered_number_text("-2", Some("m/d/yyyy"), None, false).1,
      NumberFormatRenderState::InvalidDate
    );
  }

  #[test]
  fn date_only_pictures_carry_at_the_whole_second_boundary() {
    // Office brackets half a second before midnight at these two serials.
    for (serial, expected_date, expected_time) in [
      (0.999_994_21, "1900-01-00", "23:59:59"),
      (0.999_994_22, "1900-01-01", "00:00:00"),
      (1.999_994_21, "1900-01-01", "23:59:59"),
      (1.999_994_22, "1900-01-02", "00:00:00"),
      (59.999_999_995_4, "1900-02-29", "00:00:00"),
      (60.999_999_995_4, "1900-03-01", "00:00:00"),
    ] {
      assert_eq!(
        format_serial_date_time(serial, "yyyy-mm-dd", false, None),
        expected_date
      );
      assert_eq!(
        format_serial_date_time(serial, "yyyy-mm-dd hh:mm:ss", false, None),
        format!("{expected_date} {expected_time}")
      );
    }
  }

  #[test]
  fn excel_rounds_the_full_serial_before_splitting_clock_fields() {
    for (serial, code, expected) in [
      ("40293.57254050926", "hh:mm:ss", "13:44:27"),
      ("40293.569253472226", "hh:mm:ss", "13:39:44"),
      ("0.2331886574074074", "hh:mm:ss", "05:35:47"),
      ("40293.05628877315", "hh:mm:ss.0", "01:21:03.3"),
      ("40293.000694386574", "hh:mm:ss.00", "00:01:00.00"),
      ("40293.46959978588", "hh:mm:ss.000", "11:16:13.421"),
    ] {
      assert_eq!(
        rendered_number_text(serial, Some(code), None, false).0,
        expected,
        "{serial} {code}"
      );
    }
  }

  #[test]
  fn calendar_time_formats_preserve_subseconds_and_rounding_carries() {
    for (seconds, code, expected) in [
      (48_655.2, "mm:ss.0", "30:55.2"),
      (1_855.2, "mm:ss.0;@", "30:55.2"),
      (14_706.009, "hh:mm:ss.000", "04:05:06.009"),
      (14_706.009, "h:m:s.00", "4:5:6.01"),
      (59.9996, "mm:ss.000", "01:00.000"),
      (3_599.96, "hh:mm:ss.0", "01:00:00.0"),
      (48_655.2, r#"hh:mm:ss".000""#, "13:30:55.000"),
      (48_655.2, r"hh:mm:ss\.000", "13:30:55.000"),
      (48_655.2, r#"hh:mm:ss.0" seconds""#, "13:30:55.2 seconds"),
    ] {
      assert_eq!(
        rendered_number_text(&(seconds / 86_400.0).to_string(), Some(code), None, false).0,
        expected,
        "{code}"
      );
    }
    for (date_1904, expected) in [
      (false, "1900-01-02 00:00:00.000"),
      (true, "1904-01-03 00:00:00.000"),
    ] {
      let serial = 1.0 + 86_399.999_6 / 86_400.0;
      assert_eq!(
        rendered_number_text(
          &serial.to_string(),
          Some("yyyy-mm-dd hh:mm:ss.000"),
          None,
          date_1904
        )
        .0,
        expected
      );
    }
    let before_midnight = 1.0 + 86_399.999_6 / 86_400.0;
    assert_eq!(
      rendered_number_text(
        &before_midnight.to_string(),
        Some("yyyy-mm-dd"),
        None,
        false
      )
      .0,
      "1900-01-02"
    );
    for code in [
      r#"hh:mm:ss".000""#,
      r"hh:mm:ss\.000",
      "[$-0409]hh:mm:ss;ss.0",
      "hh:mm:ss_.000",
      "hh:mm:ss*时",
      "hh:mm:ss.0000",
    ] {
      assert_eq!(
        ooxmlsdk_formula::calc::number_format::rounded_calendar_time_picture(1.254, code),
        (1, Cow::Borrowed(code)),
        "{code}"
      );
    }
    assert_eq!(
      rendered_number_text_for_locale(
        "37653.170208437499",
        Some(r"[$-0409]dd\-mmm\-yyyy\ hh:mm:ss.000"),
        None,
        DateSystem::Date1900,
        Some("zh-CN")
      )
      .0,
      "01-Feb-2003 04:05:06.009",
    );
  }

  #[test]
  fn empty_numeric_sections_hide_only_the_selected_values() {
    for (raw, code) in [
      ("0", "m/d/yyyy;;"),
      ("-1", "m/d/yyyy;;"),
      ("12", ";0;0"),
      ("-12", "0;"),
      ("0", "0;0;;@"),
      ("0", "0;0;[Red]"),
      ("0", "[=0];0"),
      ("12", ";;;"),
      ("-12", ";;;"),
      ("0", ";;;"),
    ] {
      let (text, state) = rendered_number_text(raw, Some(code), None, false);
      assert!(text.is_empty(), "{raw}: {code}: {text}");
      assert_eq!(state, NumberFormatRenderState::Number, "{code}");
    }
    for (raw, code, expected) in [
      ("1", "m/d/yyyy;;", "1/1/1900"),
      ("12", "0;", "12"),
      ("-12", ";0;0", "12"),
      ("0", ";0;0", "0"),
      ("12", "[=0];0", "12"),
      ("12", "General;;", "12"),
      ("0", r#"0;0;";""#, ";"),
    ] {
      assert_eq!(
        rendered_number_text(raw, Some(code), None, false).0,
        expected,
        "{code}"
      );
    }
    assert_eq!(
      rendered_number_text(
        "authored text",
        Some("0;0;;@"),
        Some(x::CellValues::SharedString),
        false
      )
      .0,
      "authored text",
    );
    assert_eq!(
      rendered_number_text("#N/A", Some(";;;"), Some(x::CellValues::Error), false).0,
      "#N/A",
    );
    assert_eq!(
      rendered_number_text("12", Some(""), None, false).1,
      NumberFormatRenderState::UnsupportedFormatCode
    );
  }

  #[test]
  fn numeric_format_sections_preserve_literal_semicolons_and_spaces() {
    for (raw, code, expected) in [
      ("12", r#"0";kg";-0";kg";0"#, "12;kg"),
      ("-12", r#"0";kg";-0";kg";0"#, "-12;kg"),
      ("12", r"0\;0", "1;2"),
      ("1", " ", " "),
    ] {
      assert_eq!(
        rendered_number_text(raw, Some(code), None, false).0,
        expected,
        "{code}"
      );
    }
  }

  #[test]
  fn quoted_fraction_digits_do_not_change_numeric_rounding() {
    for code in [r#"0.0"0""#, r"0.0\0"] {
      assert_eq!(
        rendered_number_text("1.26", Some(code), None, false).0,
        "1.30",
        "{code}"
      );
    }
  }

  #[test]
  fn spreadsheet_number_pictures_apply_numerals_to_generated_fields() {
    for (raw, code, expected) in [
      ("123", "[$-3000401]0", "۱۲۳"),
      (
        "12345.6",
        "[$-3000401]\"v2:\"#,##0.00\" / 3\"",
        "v2:۱۲,۳۴۵.۶۰ / 3",
      ),
      ("123", "[$-en-US,0200]0", "١٢٣"),
      ("-12.5", "[$-3000401]0.0;[$-2000401](0.0)", "(۱۲.۵)"),
      ("12345.6", "[$-3000401]0.0E+00", "۱.۲E+۰۴"),
      (
        "45566.5",
        r#"[$-3010401]yyyy-mm-dd" ISO2""#,
        "۲۰۲۴-۱۰-۰۱ ISO2",
      ),
      ("1.523", "[$-3000401][hh]:mm:ss", "۳۶:۳۳:۰۷"),
    ] {
      assert_eq!(
        rendered_number_text(raw, Some(code), None, false).0,
        expected,
        "{code}"
      );
    }
  }

  #[test]
  fn quoted_number_format_markers_remain_visible_text() {
    for (raw, code, expected) in [
      ("12", r#""[Red]"0"#, "[Red]12"),
      ("12", r#""[>=10]"0"#, "[>=10]12"),
      ("12", r#""[$USD-409]"0"#, "[$USD-409]12"),
      ("12", r"\[0\]", "[12]"),
      ("12", r#"[Red]"[Blue]"0"#, "[Blue]12"),
      ("12", r#""[Red]";"[Blue]";"[Green]""#, "[Red]"),
      ("-12", r#""[Red]";"[Blue]";"[Green]""#, "[Blue]"),
      ("0", r#""[Red]";"[Blue]";"[Green]""#, "[Green]"),
      ("12", "[Red]0", "12"),
      ("12", "[$$-409]0", "$12"),
      ("12", "[$USD-409]0.00", "USD12.00"),
      ("12", "0.00[$USD-409]", "12.00USD"),
      ("12", "[$S/.-280A]0.00", "S/.12.00"),
    ] {
      let (text, state) = rendered_number_text(raw, Some(code), None, false);
      assert_eq!(text, expected, "{raw}: {code}");
      assert_eq!(state, NumberFormatRenderState::Number, "{code}");
    }
    // These brackets are actual elapsed-time/native-number instructions,
    // not color markers to discard or literals to reinterpret.
    assert_eq!(strip_number_format_markers("[Red][h]:mm"), "[h]:mm");
    assert_eq!(
      strip_number_format_markers("[DBNum1][$-804]General"),
      "[DBNum1]General"
    );
    assert_eq!(strip_number_format_markers(r"_[0"), r"_[0");
    assert_eq!(strip_number_format_markers(r"*[0"), r"*[0");
  }

  #[test]
  fn general_number_format_removes_binary_double_noise() {
    assert_eq!(
      rendered_number_text("4.0999999999999996", None, None, false).0,
      "4.1"
    );
    assert_eq!(
      rendered_number_text("4.0999999999999996", Some("General"), None, false).0,
      "4.1"
    );
  }

  #[test]
  fn general_number_format_matches_office_wide_column_controls() {
    for (raw, expected) in [
      ("0.7034962745892106", "0.703496275"),
      ("3.6512482151539434", "3.651248215"),
      ("0.123456789012345", "0.123456789"),
      ("-0.123456789012345", "-0.123456789"),
      ("1.23456789012345", "1.23456789"),
      ("1234.5678912345", "1234.567891"),
      ("12345.6789012345", "12345.6789"),
      ("-12345.6789012345", "-12345.6789"),
      ("123456789012.345", "1.23457E+11"),
      ("1.23456789e98", "1.23457E+98"),
      ("1.23456789e99", "1.2346E+99"),
      ("1.23456789e-98", "1.23457E-98"),
      ("1.23456789e-99", "1.2346E-99"),
      ("-1.23456789e-100", "-1.2346E-100"),
      ("3.0126600184576624e213", "3.0127E+213"),
      ("9.9999951e99", "1E+100"),
      ("99999999999", "99999999999"),
      ("100000000000", "1E+11"),
      ("99999999999.9", "1E+11"),
      ("0.9999999995", "1"),
      ("0.0001", "0.0001"),
      ("0.00001", "0.00001"),
      ("0.000000001", "0.000000001"),
      ("0.0000123456789", "1.23457E-05"),
      ("0.00000123456789", "1.23457E-06"),
      ("0.000000123456789", "1.23457E-07"),
    ] {
      assert_eq!(
        rendered_number_text(raw, None, None, false).0,
        expected,
        "{raw}"
      );
    }
  }

  #[test]
  fn error_cell_preserves_its_type_for_general_alignment() {
    let (text, state) = rendered_number_text(
      "#N/A",
      None,
      Some(
        ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::CellValues::Error,
      ),
      false,
    );

    assert_eq!(text, "#N/A");
    assert_eq!(state, NumberFormatRenderState::Error);
  }

  #[test]
  fn boolean_cell_ignores_custom_number_format_literals() {
    let boolean =
      ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::CellValues::Boolean;

    for (format, expected) in [
      (";;;", ""),
      (";;", "TRUE"),
      ("0;0;0;", ""),
      (r#";;;"yes "@"#, "yes TRUE"),
      (r#";;;@"/"@"#, "TRUE/TRUE"),
    ] {
      assert_eq!(
        rendered_number_text("1", Some(format), Some(boolean), false).0,
        expected
      );
    }
    assert_eq!(
      rendered_number_text(
        "1",
        Some("\"IGAZ\";\"IGAZ\";\"HAMIS\""),
        Some(boolean),
        false
      )
      .0,
      "TRUE"
    );
    assert_eq!(
      rendered_number_text(
        "0",
        Some("\"IGAZ\";\"IGAZ\";\"HAMIS\""),
        Some(boolean),
        false
      )
      .0,
      "FALSE"
    );
  }

  #[test]
  fn date_format_ignores_lcid_marker() {
    assert_eq!(
      rendered_number_text("45657", Some("[$-809]dd/mm/yy"), None, false).0,
      "31/12/24"
    );
  }

  #[test]
  fn japanese_era_number_formats_use_the_serial_date_without_fixed_offsets() {
    for date_1904 in [false, true] {
      let serial = if date_1904 { "43978" } else { "45440" };
      assert_eq!(
        rendered_number_text_for_locale(
          serial,
          Some(r#"[$-ja-JP-x-gannen]ggge"年"m"月"d"日";@"#),
          None,
          DateSystem::excel_compatible(date_1904),
          Some("zh-CN"),
        )
        .0,
        "令和6年5月28日",
      );
    }
    assert_eq!(
      rendered_number_text("45440", Some("[$-ja-JP]ge"), None, false).0,
      "R6",
    );
    assert_eq!(
      rendered_number_text("123000", Some("0.00E+00"), None, false).0,
      "1.23E+05",
    );
  }

  #[test]
  fn custom_date_names_keep_package_language_unless_lcid_overrides() {
    assert_eq!(
      rendered_number_text_for_locale(
        "43961",
        Some("[$-0409]d-mmm"),
        None,
        DateSystem::Date1900,
        Some("zh-CN"),
      )
      .0,
      "10-May"
    );
    assert_eq!(
      rendered_number_text_for_locale(
        "43961",
        Some("d-mmm"),
        None,
        DateSystem::Date1900,
        Some("zh-CN"),
      )
      .0,
      "10-May"
    );
    assert_eq!(
      rendered_number_text_for_locale(
        "43961",
        Some("[$-0804]d-mmm"),
        None,
        DateSystem::Date1900,
        Some("en-US"),
      )
      .0,
      "10-5月"
    );
  }

  #[test]
  fn long_weekday_date_format_uses_weekday_name() {
    assert_eq!(
      rendered_number_text("26467", Some("dddd, d. mmmm yyyy"), None, false).0,
      "Saturday, 17. June 1972"
    );
  }

  #[test]
  fn system_long_date_format_uses_unpadded_en_us_day() {
    // testTdf165180_date1904_XLSX fixes the system locale to en-US and
    // expects the NF_DATE_SYSTEM_LONG output.
    assert_eq!(
      rendered_number_text(
        "60",
        Some("[$-F800]dddd\\,\\ mmmm\\ dd\\,\\ yyyy"),
        None,
        true
      )
      .0,
      "Tuesday, March 1, 1904"
    );
  }

  #[test]
  fn quoted_spacing_operators_are_literal_in_number_affixes() {
    for (code, expected) in [
      ("\"*_\"0", "*_12"),
      ("0\"*_\"", "12*_"),
      ("0.0\"*_\"", "12.0*_"),
    ] {
      assert_eq!(
        rendered_number_text("12", Some(code), None, false).0,
        expected,
        "{code}"
      );
    }
  }

  #[test]
  fn accounting_layout_preserves_fill_and_nonprinting_digit_widths() {
    use NumberFormatLayoutItem::{Fill, Reserve, Text};
    let code = "_(\"$\"* #,##0.00_);_(\"$\"* \\(#,##0.00\\);_(\"$\"* \"-\"??_);_(@_)";
    for (raw, body) in [("1", "1.00"), ("-1", "(1.00)")] {
      let mut expected = vec![Reserve('('), Text("$".into()), Fill(' '), Text(body.into())];
      if raw == "1" {
        expected.push(Reserve(')'));
      }
      assert_eq!(
        number_format_layout(raw, code, NumberFormatRenderState::Number),
        Some(expected)
      );
    }
    assert_eq!(
      number_format_layout("0", code, NumberFormatRenderState::Number),
      Some(vec![
        Reserve('('),
        Text("$".into()),
        Fill(' '),
        Text("-".into()),
        Reserve('0'),
        Reserve('0'),
        Reserve(')'),
      ])
    );
    assert_eq!(
      number_format_layout("Total", code, NumberFormatRenderState::Text),
      Some(vec![Reserve('('), Text("Total".into()), Reserve(')'),])
    );
  }

  #[test]
  fn numeric_layout_reserves_internal_and_optional_placeholder_widths() {
    use NumberFormatLayoutItem::{Reserve, Text};
    for (raw, code, expected) in [
      (
        "12",
        "0_W0",
        vec![Text("1".into()), Reserve('W'), Text("2".into())],
      ),
      (
        "12",
        "_W0_i",
        vec![Reserve('W'), Text("12".into()), Reserve('i')],
      ),
      (
        "1.2",
        "???0.00",
        vec![
          Reserve('0'),
          Reserve('0'),
          Reserve('0'),
          Text("1.20".into()),
        ],
      ),
      ("1.2", "0.??", vec![Text("1.2".into()), Reserve('0')]),
      ("1250", "0.0,,_)", vec![Text("0.0".into()), Reserve(')')]),
    ] {
      assert_eq!(
        number_format_layout(raw, code, NumberFormatRenderState::Number),
        Some(expected),
        "{code}"
      );
    }
    assert!(number_format_layout("12", "\"*_\"0", NumberFormatRenderState::Number).is_none());
    assert_eq!(
      number_format_layout(
        "-259",
        r"#,##0_ ;[Red]\-#,##0\ ",
        NumberFormatRenderState::Number
      ),
      Some(vec![Text("-259 ".into())])
    );
    for (raw, code, expected) in [
      ("0.5", "# ?/?", vec![Reserve(' '), Text("1/2".into())]),
      (
        "-1.05",
        "# ??/??",
        vec![Text("-1 ".into()), Reserve('0'), Text("1/20".into())],
      ),
      (
        "1",
        "# ?/?",
        vec![
          Text("1".into()),
          Reserve(' '),
          Reserve('0'),
          Reserve('/'),
          Reserve('0'),
        ],
      ),
      (
        "1.25",
        "# ??/16",
        vec![Text("1 ".into()), Reserve('0'), Text("4/16".into())],
      ),
    ] {
      assert_eq!(
        number_format_layout(raw, code, NumberFormatRenderState::Number),
        Some(expected),
        "{raw}: {code}"
      );
    }
  }

  #[test]
  fn accounting_format_controls_are_not_visible_text() {
    // controls. They reserve width but do not emit the following character.
    assert_eq!(
      rendered_number_text(
        "1",
        Some("_(\"$\"* #,##0.00_);_(\"$\"* \\(#,##0.00\\);_(\"$\"* \"-\"??_);_(@_)"),
        None,
        false
      )
      .0,
      "$ 1.00"
    );
    assert_eq!(
      rendered_number_text(
        "2.75",
        Some("_-* #,##0.00\\ \"Ft\"_-;\\-* #,##0.00\\ \"Ft\"_-;_-* \"-\"??\\ \"Ft\"_-;_-@_-"),
        None,
        false
      )
      .0,
      "2.75 Ft"
    );
  }

  #[test]
  fn trailing_commas_scale_numbers_by_thousands() {
    // ECMA-376 Part 1's number-format examples define one trailing comma as
    // division by 1,000 and two as division by 1,000,000.
    assert_eq!(
      rendered_number_text("12000", Some("#,"), None, false).0,
      "12"
    );
    assert_eq!(
      rendered_number_text("12200000", Some("0.0,,"), None, false).0,
      "12.2"
    );
    assert_eq!(
      rendered_number_text("25396277490", Some("#,##0,,"), None, false).0,
      "25,396"
    );
  }

  #[test]
  fn icon_set_threshold_respects_exclusive_gte_and_reverse() {
    let exclusive_top = [(0.0, true), (0.0, true), (3.0, false)];
    assert_eq!(icon_set_selected_index(3.0, &exclusive_top, false), Some(1));
    assert_eq!(icon_set_selected_index(3.1, &exclusive_top, false), Some(2));
    assert_eq!(icon_set_selected_index(3.0, &exclusive_top, true), Some(1));

    let inclusive_top = [(0.0, true), (0.0, true), (3.0, true)];
    assert_eq!(icon_set_selected_index(3.0, &inclusive_top, false), Some(2));
    assert_eq!(icon_set_selected_index(-1.0, &inclusive_top, false), None);
  }

  #[test]
  fn color_scale_interpolation_clamps_and_truncates_each_rgb_channel() {
    let red = RgbColor { r: 255, g: 0, b: 0 };
    let blue = RgbColor { r: 0, g: 0, b: 255 };

    assert_eq!(interpolate_color_scale(-1.0, 0.0, red, 2.0, blue), red);
    assert_eq!(
      interpolate_color_scale(1.0, 0.0, red, 2.0, blue),
      RgbColor {
        r: 128,
        g: 0,
        b: 127,
      }
    );
    assert_eq!(interpolate_color_scale(3.0, 0.0, red, 2.0, blue), blue);
  }
}
