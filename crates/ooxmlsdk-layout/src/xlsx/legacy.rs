mod auto_open;
pub(super) mod chart;
mod circular;
mod condition;
mod external;
mod picture;
pub(super) mod shape;
mod spreadsheetml;
mod text;

use olecfsdk::xls::formula::NameResolution;
use olecfsdk::xls::{
  BiffRecordData, BiffSubstreamKind, CellErrorCode, FixedF64RecordKind, FixedU16RecordKind,
  FormulaCachedResult, FormulaTokenData, HeaderFooterRecord, NameFlags, PrintSetupRecord,
  SupBookLink, XlStringCharacters, XlsCellValue, XlsCellValueRef, XlsFile, XlsFormulaCachedValue,
  XlsFormulaDefinitionRef, XlsSheetRef, XlsSparseCellIndex, XlsStreamName, XlsWorkbookView,
};
use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;
use ooxmlsdk_formula::DateSystem;

use crate::localization::OfficeLocaleContext;
use crate::{LayoutError, LayoutOptions, Result, common};

use super::import::ExcelImport;
use super::page_settings::CalcPageSettings;
use super::sheet_view::SheetViewModel;
use super::styles::{DefinedNamesCatalog, StylesCatalog};
use super::workbook::SharedStringRun;
use super::workbook_settings::WorkbookGlobals;
use super::worksheet::{
  CalcCell, CalcRow, CalcSheet, CellAddress, CellRange, ColumnModel, PageBreakModel, SheetIdentity,
  SheetMetrics,
};

// A leading tab and a control byte can also spell a BIFF BOF record ID.
// Keep truncated headers and any recognizable BOF version or substream.
fn has_biff_header(source: &[u8]) -> bool {
  let [9, 0 | 2 | 4 | 8, rest @ ..] = source else {
    return false;
  };
  let [_, _, _, version_hi, lo, hi, ..] = rest else {
    return true;
  };
  let kind = u16::from_le_bytes([*lo, *hi]);
  matches!(version_hi, 0 | 2..=6)
    || kind == 0x0100 // Workspace
    || !matches!(BiffSubstreamKind::from_document_type(kind), BiffSubstreamKind::Compatibility(_))
}

/// Excel fixed output can open a standalone BIFF worksheet, SpreadsheetML
/// 2003 and tab-delimited text under an XLS extension.
pub fn try_layout_excel_flat(
  source: &[u8],
  options: &LayoutOptions,
) -> Option<common::LayoutDocument<'static>> {
  if source.starts_with(b"\xd0\xcf")
    || source.starts_with(b"PK\x03\x04")
    || source.starts_with(b"%PDF-")
    || source.starts_with(b"{\\rtf")
  {
    return None;
  }
  let locales = OfficeLocaleContext::new(
    options.ui_language.as_deref(),
    options.format_locale.as_deref(),
    options.default_document_language.as_deref(),
  );
  let (sheets, styles, names) = if let Some(xml) = spreadsheetml::xml_input(source) {
    spreadsheetml::workbook(&xml, &locales)?
  } else {
    let styles = StylesCatalog::application_defaults(&locales);
    let ui = styles.output_ui_language();
    let (rows, settings, metrics) = if has_biff_header(source) {
      // Without Globals, BIFF still has the legacy margins and the
      // default eight-character grid, independent of the text wizard.
      let mut metrics = SheetMetrics::default();
      metrics.format.base_column_width = Some(8);
      (
        standalone_biff_rows(source, options)?,
        CalcPageSettings::binary_defaults(ui),
        metrics,
      )
    } else {
      (
        text::rows(source, options, &locales, &styles)?,
        CalcPageSettings::application_defaults(ui),
        initial_metrics(&styles),
      )
    };
    let sheet = flat_worksheet(rows, settings, metrics, options, &styles)?;
    (vec![sheet], styles, DefinedNamesCatalog::default())
  };
  let mut globals = WorkbookGlobals::default();
  globals.settings.date_system = styles.date_system;
  let import = ExcelImport::from_binary_sheets(
    sheets,
    globals,
    styles,
    names,
    Vec::new(),
    &locales,
    options,
  );
  Some(super::display::lower_to_layout_document(&import, options))
}

fn biff5_print_text(
  stream: &olecfsdk::xls::BiffStream,
  options: &LayoutOptions,
) -> impl Fn(String) -> String + Copy {
  // Excel reads BIFF5 byte strings with the host ANSI code page. Recreate
  // their original bytes only for layout, preserving the workbook's text.
  let ansi = stream
    .biff5_code_page()
    .zip(options.windows_ansi_code_page)
    .filter(|(source, target)| source.0 != *target);
  move |value: String| {
    if let Some((source, target)) = ansi
      && !value.is_ascii()
      && let Ok(bytes) = source.encode(&value)
      && let Some(text) = crate::legacy_text::TextSource::Biff5.decode_ansi(&bytes, target)
    {
      return text;
    }
    value
  }
}

fn standalone_biff_rows(source: &[u8], options: &LayoutOptions) -> Option<Vec<CalcRow>> {
  use olecfsdk::xls::BiffWorkbookTree;
  use std::collections::BTreeMap;

  let tree = BiffWorkbookTree::from_bytes(source).ok()?;
  let [sheet] = tree.substreams.as_slice() else {
    return None;
  };
  if !tree.stream.is_biff5()
    || !tree.outside_substream_ranges.is_empty()
    || !matches!(
      sheet.kind,
      BiffSubstreamKind::WorksheetOrDialogSheet | BiffSubstreamKind::Compatibility(0x1000)
    )
  {
    return None;
  }
  let print_text = biff5_print_text(&tree.stream, options);
  let mut rows = BTreeMap::new();
  for cell in sheet.cells(&tree)? {
    let cell = cell.ok()?;
    let header = cell.cell();
    let pos = address(header.row, header.column);
    let value = match cell.inline_value().ok()? {
      XlsCellValue::Blank => continue,
      XlsCellValue::String(text) => XlsCellValue::String(print_text(text)),
      other => other,
    };
    let row = rows.entry(pos.row).or_insert_with(|| {
      let mut row = CalcRow::default();
      row.row_index = Some(pos.row);
      row
    });
    // There is no Globals XF table. Excel uses its normal application style.
    let (kind, value) = cached_value(value);
    row
      .cells
      .push(CalcCell::from_binary_value(pos, 0, kind, value));
  }
  for row in rows.values_mut() {
    row.cells.sort_by_key(|cell| cell.address().map(|a| a.col));
    row.cells.dedup_by_key(|cell| cell.address());
  }
  Some(rows.into_values().collect())
}

fn flat_worksheet(
  rows: Vec<CalcRow>,
  settings: CalcPageSettings,
  metrics: SheetMetrics,
  options: &LayoutOptions,
  styles: &StylesCatalog,
) -> Option<CalcSheet> {
  if rows.is_empty() {
    return None;
  }
  let identity = SheetIdentity {
    workbook_index: 0,
    name: options
      .source_file_name
      .as_deref()
      .and_then(|n| n.rsplit_once('.'))
      .map_or("Sheet1", |(stem, _)| stem)
      .to_owned(),
    active: true,
    state: None,
  };
  Some(CalcSheet::from_binary_worksheet(
    identity, settings, metrics, rows, styles,
  ))
}

fn initial_metrics(styles: &StylesCatalog) -> SheetMetrics {
  let mut metrics = SheetMetrics::default();
  metrics.format.base_column_width = Some(super::worksheet::initial_column_characters(
    styles.output_ui_language(),
  ));
  metrics
}

fn workbook_stream(file: &XlsFile) -> Result<&olecfsdk::xls::XlsWorkbookStream> {
  file
    .workbook_stream(XlsStreamName::Workbook)
    .or_else(|| file.workbook_stream(XlsStreamName::Book))
    .ok_or_else(|| LayoutError::InvalidInput("XLS workbook stream is missing".into()))
}

/// Lay out an Excel binary workbook using its native BIFF records.
pub fn layout_binary_workbook(
  file: &XlsFile,
  options: &LayoutOptions,
) -> Result<common::LayoutDocument<'static>> {
  let readable = auto_open::readable_copy(file)?;
  let stream = workbook_stream(readable.as_ref().unwrap_or(file))?;
  let workbook = stream.relationships_compatible()?;
  if !workbook.unresolved_sheets().is_empty() {
    return Err(LayoutError::InvalidInput(
      "XLS workbook has unresolved sheets".into(),
    ));
  }
  let locales = OfficeLocaleContext::new(
    options.ui_language.as_deref(),
    options.format_locale.as_deref(),
    options.default_document_language.as_deref(),
  );
  let mut globals = WorkbookGlobals::default();
  let mut active_index = 0;
  for record in workbook.globals_records() {
    match &record.data {
      BiffRecordData::FixedU16 {
        kind: FixedU16RecordKind::Date1904,
        value: 1,
      } => {
        globals.settings.date_system = DateSystem::Date1904;
      }
      BiffRecordData::Window1(window) => active_index = usize::from(window.active_sheet),
      BiffRecordData::Theme(theme) => globals.settings.default_theme_version = Some(theme.version),
      _ => {}
    }
  }
  let mut styles =
    StylesCatalog::from_binary_workbook(&workbook, globals.settings.date_system, &locales)?;
  let print_text = biff5_print_text(&stream.tree.stream, options);
  let links = external::ExternalLinks::read(&workbook);
  let mut sheets = Vec::new();
  for (index, sheet) in workbook.sheets().iter().copied().enumerate() {
    if sheet.metadata().state & 3 != 0 || sheet.kind() == BiffSubstreamKind::VisualBasicModule {
      continue;
    }
    let identity = SheetIdentity {
      workbook_index: index,
      name: print_text(sheet.metadata().name.value.clone()),
      state: None,
      active: index == active_index,
    };
    let (mut page_settings, mut metrics) = worksheet_settings(sheet, styles.output_ui_language());
    let hf = &mut page_settings.header_footer;
    hf.odd_header = hf.odd_header.take().map(print_text);
    hf.odd_footer = hf.odd_footer.take().map(print_text);
    sheets.push(match sheet.kind() {
      BiffSubstreamKind::WorksheetOrDialogSheet | BiffSubstreamKind::MacroSheet => {
        metrics.conditions.conditional_formats = condition::read(sheet, &mut styles);
        metrics.formula_view = metrics
          .views
          .views
          .first()
          .and_then(|view| view.show_formulas)
          .unwrap_or(false);
        let rows = worksheet_rows(
          &workbook,
          sheet,
          &styles,
          metrics.formula_view,
          &links,
          print_text,
        )?;
        let mut model =
          CalcSheet::from_binary_worksheet(identity, page_settings, metrics, rows, &styles);
        model.resources.tables = super::table::TableResourceCatalog::from_binary_sheet(sheet);
        model.resources.pivot_tables = super::pivot::PivotTableCatalog::from_binary_sheet(sheet);
        for table in &mut model.resources.tables {
          table.set_row_visibility(&model.rows);
        }
        if model.page_settings.cell_comments == x::CellCommentsValues::AsDisplayed {
          model.resources.binary_notes = shape::notes(sheet, &styles)?;
        }
        model
      }
      BiffSubstreamKind::ChartSheet => CalcSheet::chartsheet(
        identity,
        page_settings,
        super::worksheet::SheetResourceCatalog {
          binary_chart: Some(Box::new(chart::read(&workbook, sheet, &styles)?)),
          ..Default::default()
        },
      ),
      kind => {
        return Err(LayoutError::Unsupported(format!(
          "binary Excel sheet type {kind:?}"
        )));
      }
    });
  }
  picture::attach(&workbook, &mut sheets, &styles)?;
  let names = binary_defined_names(&workbook);
  let mut import = ExcelImport::from_binary_sheets(
    sheets,
    globals,
    styles,
    names,
    links.into_sheets(),
    &locales,
    options,
  );
  circular::attach(&mut import, &workbook);
  Ok(super::display::lower_to_layout_document(&import, options))
}

impl CellRange {
  fn spans_binary_columns(self) -> bool {
    self.start.col == 1 && self.end.col == 256
  }

  fn spans_binary_rows(self) -> bool {
    self.start.row == 1 && self.end.row == 65_536
  }
}

// Excel bounds the open axis of A:F or 1:25 by printable content.
// A finite rectangle keeps its trailing blank pages, even at A1.
pub(super) fn bound_print_areas(areas: &mut [CellRange], extent: impl FnOnce() -> CellAddress) {
  let extent = std::cell::LazyCell::new(extent);
  for area in areas {
    if area.spans_binary_columns() {
      area.end.col = area.end.col.min(extent.col);
    }
    if area.spans_binary_rows() {
      area.end.row = area.end.row.min(extent.row);
    }
  }
}

// MS-XLS Lbl stores the local sheet as a one-based itab. Resolve the
// formula's independent XTI before handing native ranges to pagination.
fn binary_defined_names(workbook: &XlsWorkbookView<'_>) -> DefinedNamesCatalog {
  use olecfsdk::xls::NameValue;
  let mut names = DefinedNamesCatalog::default();
  // Bind constants once per workbook. PtgName references keep their
  // worksheet scope and do not copy array payloads into every formula.
  for record in workbook.defined_names() {
    if record.is_visible_constant()
      && let NameValue::User(name) = &record.name
      && let Some(name) = name.decoded_text()
      && let Some(formula) = record.formula.to_a1(0, 0)
    {
      let local_sheet_id = record.sheet_index.checked_sub(1).map(u32::from);
      names.local_names += usize::from(local_sheet_id.is_some());
      names.records.push(super::styles::DefinedNameRecord {
        name,
        formula,
        local_sheet_id,
        hidden: false,
        builtin: None,
      });
    }
  }
  let mut seen = std::collections::HashSet::new();
  for name in workbook.defined_names().iter().rev() {
    let NameValue::BuiltIn(kind @ (6 | 7)) = name.name else {
      continue;
    };
    let Some(index) = name.sheet_index.checked_sub(1) else {
      continue;
    };
    // Excel binds the last Lbl in a sheet's scope before resolving its
    // formula. An external name can shadow a local area. Multiple areas
    // within one Lbl are still combined by PtgUnion.
    if !seen.insert((index, kind)) {
      continue;
    }
    let Some(ranges) = print_name_ranges(workbook, index, &name.formula) else {
      continue;
    };
    let print = names
      .resolved_print_names
      .entry(usize::from(index))
      .or_default();
    if kind == 6 {
      print.resolved_print_areas.extend(ranges);
    } else {
      // Print_Titles uses whole rows or columns in the BIFF8 grid.
      for range in ranges {
        if range.spans_binary_columns() {
          print.repeat_rows = Some(CellRange::new(
            range.start,
            CellAddress {
              col: 1,
              ..range.end
            },
          ));
        } else if range.spans_binary_rows() {
          print.repeat_columns = Some(CellRange::new(
            range.start,
            CellAddress {
              row: 1,
              ..range.end
            },
          ));
        }
      }
    }
  }
  names
}

fn local_sheet_index(workbook: &XlsWorkbookView<'_>, token: &FormulaTokenData) -> Option<u16> {
  let target = workbook
    .resolve_formula_token_external_sheet(token)
    .ok()??;
  let link = workbook.supporting_link(target.supporting_link_id()?)?;
  let index = target.source().first_sheet_index;
  (matches!(link.value().link, SupBookLink::SelfReference)
    && target.source().last_sheet_index == index)
    .then_some(index)
}

fn local_reference(
  workbook: &XlsWorkbookView<'_>,
  token: &FormulaTokenData,
) -> Option<(u16, CellRange)> {
  Some((local_sheet_index(workbook, token)?, absolute_range(token)?))
}

fn absolute_range(token: &FormulaTokenData) -> Option<CellRange> {
  let (first_row, last_row, first_column, last_column) = match *token {
    FormulaTokenData::Area {
      first_row,
      last_row,
      first_column,
      last_column,
    }
    | FormulaTokenData::Area3d {
      first_row,
      last_row,
      first_column,
      last_column,
      ..
    } => (first_row, last_row, first_column, last_column),
    FormulaTokenData::Reference { row, column }
    | FormulaTokenData::Reference3d { row, column, .. } => (row, row, column, column),
    _ => return None,
  };
  if first_column > 255 || last_column > 255 {
    return None;
  }
  Some(CellRange::new(
    address(first_row, first_column),
    address(last_row, last_column),
  ))
}

fn print_name_ranges(
  workbook: &XlsWorkbookView<'_>,
  sheet: u16,
  formula: &olecfsdk::xls::FormulaTokenStream,
) -> Option<Vec<CellRange>> {
  use olecfsdk::xls::FormulaOperator;
  if !formula.unparsed_tail.is_empty() {
    return None;
  }
  // Accept complete unions of absolute references only. In particular
  // PtgAreaErr3d carries old coordinates but denotes a deleted range.
  let mut depth = 0;
  let mut ranges = Vec::new();
  for token in &formula.tokens {
    match token.data {
      FormulaTokenData::MemFunction { .. } => continue,
      FormulaTokenData::Operator(FormulaOperator::Parenthesis) if depth > 0 => continue,
      FormulaTokenData::Operator(FormulaOperator::Union) if depth >= 2 => {
        depth -= 1;
        continue;
      }
      _ => {}
    }
    let (index, range) = local_reference(workbook, &token.data)?;
    if index != sheet {
      return None;
    }
    ranges.push(range);
    depth += 1;
  }
  (depth == 1).then_some(ranges)
}

fn worksheet_settings(
  sheet: XlsSheetRef<'_>,
  ui_language: &str,
) -> (CalcPageSettings, SheetMetrics) {
  let mut page = CalcPageSettings::binary_defaults(ui_language);
  // Chart sheets start in landscape, including when Setup.fNoPls
  // invalidates the saved orientation. An explicit portrait still wins.
  if sheet.kind() == BiffSubstreamKind::ChartSheet {
    page.orientation = Some(x::OrientationValues::Landscape);
  }
  let mut metrics = SheetMetrics::default();
  metrics.format.default_row_height = 12.75;
  let mut merges = Vec::new();
  // MS-XLS CUSTOMVIEW can contain a second, independent set of page
  // settings and breaks. Only skip complete views paired by the reader.
  let mut views = sheet
    .custom_sheet_views_compatible()
    .0
    .into_iter()
    .peekable();
  for record in sheet.direct_records() {
    if let Some(view) = views.peek()
      && record.offset >= view.begin_record().offset
    {
      if record.offset == view.end_record().offset {
        views.next();
      }
      continue;
    }
    match &record.data {
      BiffRecordData::Window2(window) => metrics.views.views.push(binary_sheet_view(window)),
      BiffRecordData::PrintSetup(setup) => apply_print_setup(&mut page, setup),
      BiffRecordData::WsBool(settings) => page.fit_to_page = settings.fit_to_page,
      BiffRecordData::Header(header) => page.header_footer.odd_header = header_footer_text(header),
      BiffRecordData::Footer(footer) => page.header_footer.odd_footer = header_footer_text(footer),
      BiffRecordData::ExtendedHeaderFooter(hf) if hf.sheet_view_guid == [0; 16] => {
        use olecfsdk::xls::ExtendedHeaderFooterFlags as Flags;
        let settings = &mut page.header_footer;
        settings.align_with_margins = hf.flags.contains(Flags::ALIGN_MARGINS);
        settings.scale_with_doc = hf.flags.contains(Flags::SCALE_WITH_DOCUMENT);
        settings.different_first = hf.flags.contains(Flags::DIFFERENT_FIRST);
        settings.different_odd_even = hf.flags.contains(Flags::DIFFERENT_ODD_EVEN);
        let text = |s: &olecfsdk::xls::BiffUnicodeString| binary_text(&s.characters);
        settings.first_header = hf.first_header.as_ref().map(text);
        settings.first_footer = hf.first_footer.as_ref().map(text);
        settings.even_header = hf.even_header.as_ref().map(text);
        settings.even_footer = hf.even_footer.as_ref().map(text);
      }
      BiffRecordData::FixedF64Bits { kind, bits } => {
        let value = f64::from_bits(*bits);
        if !value.is_finite() || value < 0.0 {
          continue;
        }
        let margin = match kind {
          FixedF64RecordKind::LeftMargin => &mut page.margin_left_in,
          FixedF64RecordKind::RightMargin => &mut page.margin_right_in,
          FixedF64RecordKind::TopMargin => &mut page.margin_top_in,
          FixedF64RecordKind::BottomMargin => &mut page.margin_bottom_in,
          FixedF64RecordKind::CalcDelta => continue,
        };
        *margin = value;
        page.has_margins = true;
      }
      BiffRecordData::FixedU16 { kind, value } => match kind {
        FixedU16RecordKind::PrintHeaders => page.print_headings = *value != 0,
        FixedU16RecordKind::PrintGridlines => page.print_grid_lines = *value != 0,
        FixedU16RecordKind::HCenter => page.horizontal_centered = *value != 0,
        FixedU16RecordKind::VCenter => page.vertical_centered = *value != 0,
        FixedU16RecordKind::DefaultColWidth => {
          metrics.format.base_column_width = Some(u32::from(*value))
        }
        FixedU16RecordKind::StandardWidth => {
          metrics.format.default_column_width = Some(f64::from(*value) / 256.0)
        }
        _ => {}
      },
      BiffRecordData::DefaultRowHeight(height) => {
        if height.height >= 0 {
          metrics.format.default_row_height = f64::from(height.height) / 20.0;
        }
        metrics.format.custom_height = height.flags & 1 != 0;
        metrics.format.zero_height = height.flags & 2 != 0;
        metrics.format.thick_top = height.flags & 4 != 0;
        metrics.format.thick_bottom = height.flags & 8 != 0;
      }
      BiffRecordData::MergeCells(value) => merges.extend(value.ranges.iter().map(|range| {
        CellRange::new(
          address(range.first_row, range.first_column),
          address(range.last_row, range.last_column),
        )
      })),
      BiffRecordData::HorizontalPageBreaks(value) => metrics.row_breaks.extend(
        value
          .breaks
          .iter()
          .map(|entry| page_break(entry.row, entry.first_column, entry.last_column)),
      ),
      BiffRecordData::VerticalPageBreaks(value) => metrics.column_breaks.extend(
        value
          .breaks
          .iter()
          .map(|entry| page_break(entry.column, entry.first_row, entry.last_row)),
      ),
      _ => {}
    }
  }
  metrics.merged_ranges = merges.into();
  metrics.columns = sheet
    .column_infos()
    .map(|column| ColumnModel {
      first: u32::from(column.first_column) + 1,
      // MS-XLS Col256U uses 0x0100 for the default formatting beyond
      // the last BIFF column. Carry that style across the layout grid
      // so implicit columns participate in automatic row heights too.
      last: if column.last_column == 0x0100 {
        super::worksheet::XLSX_MAX_COLUMN
      } else {
        u32::from(column.last_column) + 1
      },
      width: Some(f64::from(column.width) / 256.0),
      style_index: Some(u32::from(column.format_index)),
      hidden: column.flags & 1 != 0,
      best_fit: column.flags & 4 != 0,
      custom_width: column.flags & 2 != 0,
      outline_level: ((column.flags >> 8) & 7) as u8,
      collapsed: column.flags & 0x1000 != 0,
      ..ColumnModel::default()
    })
    .collect();
  (page, metrics)
}

// Window2 establishes the worksheet view used to realize manual row
// heights. The interactive zoom (Scl) is independent of the print scale.
fn binary_sheet_view(window: &olecfsdk::xls::Window2Record) -> SheetViewModel {
  use olecfsdk::xls::Window2Flags as Flags;
  let flags = window.flags;
  SheetViewModel {
    view_type: Some(if flags.contains(Flags::PAGE_BREAK_PREVIEW) {
      x::SheetViewValues::PageBreakPreview
    } else {
      x::SheetViewValues::Normal
    }),
    color_id: Some(u32::from(window.header_color)),
    show_formulas: Some(flags.contains(Flags::DISPLAY_FORMULAS)),
    show_grid_lines: Some(flags.contains(Flags::DISPLAY_GRIDLINES)),
    show_row_col_headers: Some(flags.contains(Flags::DISPLAY_ROW_COLUMN_HEADINGS)),
    show_zeros: Some(flags.contains(Flags::DISPLAY_ZEROS)),
    right_to_left: Some(flags.contains(Flags::RIGHT_TO_LEFT)),
    tab_selected: Some(flags.contains(Flags::SELECTED)),
    show_outline_symbols: Some(flags.contains(Flags::DISPLAY_OUTLINE)),
    default_grid_color: Some(flags.contains(Flags::DEFAULT_HEADER)),
    ..SheetViewModel::default()
  }
}

fn apply_print_setup(page: &mut CalcPageSettings, setup: &PrintSetupRecord) {
  let flags = setup.options;
  if !flags.no_printer_settings {
    page.apply_binary_paper_size(setup.paper_size);
    // Negative DEVMODE quality presets are not DPI values.
    let dpi = |value: u16| (value as i16 > 0).then_some(u32::from(value));
    page.apply_print_resolution(
      dpi(setup.horizontal_resolution),
      dpi(setup.vertical_resolution),
    );
    if !flags.no_orientation {
      page.orientation = Some(if flags.portrait {
        x::OrientationValues::Portrait
      } else {
        x::OrientationValues::Landscape
      });
    }
    if (10..=400).contains(&setup.scale) {
      page.scale = u32::from(setup.scale);
    }
  }
  page.fit_to_width = u32::from(setup.fit_width);
  page.fit_to_height = u32::from(setup.fit_height);
  page.first_page_number = flags
    .use_first_page_number
    .then_some(i64::from(setup.page_start));
  page.page_order = Some(if flags.left_to_right {
    x::PageOrderValues::OverThenDown
  } else {
    x::PageOrderValues::DownThenOver
  });
  page.black_and_white = flags.black_and_white;
  page.draft = flags.draft;
  if flags.print_comments {
    page.cell_comments = if flags.comments_at_end {
      x::CellCommentsValues::AtEnd
    } else {
      x::CellCommentsValues::AsDisplayed
    };
  }
  for (margin, value) in [
    (&mut page.margin_header_in, setup.header_margin_bits),
    (&mut page.margin_footer_in, setup.footer_margin_bits),
  ] {
    let value = f64::from_bits(value);
    if value.is_finite() && value >= 0.0 {
      *margin = value;
    }
  }
}

fn header_footer_text(source: &HeaderFooterRecord) -> Option<String> {
  let HeaderFooterRecord::Text { characters, .. } = source else {
    return None;
  };
  Some(binary_text(characters))
}

pub(super) fn binary_text(characters: &XlStringCharacters) -> String {
  match characters {
    XlStringCharacters::Compressed(bytes) => bytes.iter().copied().map(char::from).collect(),
    XlStringCharacters::Unicode(units) => String::from_utf16_lossy(units),
  }
}

fn page_break(id: u16, min: u16, max: u16) -> PageBreakModel {
  PageBreakModel {
    id: u32::from(id),
    min: u32::from(min),
    max: u32::from(max),
    manual: true,
    pivot: false,
  }
}

// An operator can consume a text date or time without an explicit VALUE.
// Ordinary numeric calculations do not need a regional refresh.
fn coerces_text(
  stream: &olecfsdk::xls::FormulaTokenStream,
  cells: &XlsSparseCellIndex<'_>,
) -> bool {
  use olecfsdk::xls::FormulaOperator as Op;
  let mut text = false;
  let mut arithmetic = false;
  // BIFF is postfix. Reject other operations before looking up cells.
  for token in stream.tokens.iter().rev() {
    match token.data {
      FormulaTokenData::Reference { row, column } if arithmetic && !text => {
        text = cells
          .cells_at(row, column & 0x3fff)
          .iter()
          .any(|c| match c.value() {
            XlsCellValueRef::Label(_) | XlsCellValueRef::LabelSst(_) => true,
            XlsCellValueRef::Formula(f) | XlsCellValueRef::Formula4Compatibility(f) => {
              matches!(f.cached_result, FormulaCachedResult::Special(v) if v.kind == 0)
            }
            _ => false,
          });
      }
      FormulaTokenData::String { .. } => text = true,
      FormulaTokenData::Operator(
        Op::Add
        | Op::Subtract
        | Op::Multiply
        | Op::Divide
        | Op::Power
        | Op::UnaryMinus
        | Op::Percent,
      ) => arithmetic = true,
      FormulaTokenData::Integer(_)
      | FormulaTokenData::NumberBits(_)
      | FormulaTokenData::Reference { .. }
      | FormulaTokenData::Operator(Op::Parenthesis) => {}
      _ => return false,
    }
  }
  arithmetic && text
}

// A standalone PtgErr fixes the result without any dependencies. Some
// producers leave an unrelated error in Formula.val. In automatic mode
// this also invalidates the cached results of dependent cells.
fn stale_error_literal(
  stream: &olecfsdk::xls::FormulaTokenStream,
  cache: FormulaCachedResult,
) -> bool {
  let [token] = stream.tokens.as_slice() else {
    return false;
  };
  let FormulaTokenData::Error(code) = token.data else {
    return false;
  };
  stream.unparsed_tail.is_empty()
    && olecfsdk::xls::formula::error_literal(code).is_some()
    && !matches!(cache, FormulaCachedResult::Special(v) if v.kind == 2 && v.value == code)
}

// Linked report cells can have placeholder results alongside valid dates.
// Refresh local links, volatile formulas (PtgAttrSemi) and FIXED together.
// FIXED caches text with the previous regional separators. Excel regenerates
// it for automatic calculation even if the BIFF Country record matches.
// An external reference can be recalculated when its sheet has a CRN
// cache. Unavailable targets retain the stored formula result.
fn needs_formula_refresh(
  workbook: &XlsWorkbookView<'_>,
  sheet: XlsSheetRef<'_>,
  cells: &XlsSparseCellIndex<'_>,
  ui_language: &str,
  links: &external::ExternalLinks<'_, '_>,
) -> bool {
  let localized_logicals =
    ooxmlsdk_formula::calc::text::office_boolean_text(Some(ui_language), true) != "TRUE";
  let mut refresh = false;
  for record in sheet.direct_records() {
    let stream = match &record.data {
      BiffRecordData::FixedU16 {
        kind: FixedU16RecordKind::CalcMode,
        value: 0,
      } => return false,
      BiffRecordData::FixedU16 {
        kind: FixedU16RecordKind::Uncalced,
        ..
      } => {
        refresh = true;
        continue;
      }
      _ if refresh => continue,
      BiffRecordData::Formula(formula) => {
        let stream = &formula.tokens.rgce;
        if stale_error_literal(stream, formula.cached_result) {
          refresh = true;
          continue;
        }
        stream
      }
      BiffRecordData::SharedFormula(shared) => &shared.tokens.rgce,
      _ => continue,
    };
    // Some writers save AND, OR and NOT results as numeric 0 or 1.
    // Only a logical result has to print as a localized Boolean. Leave
    // numeric consumers of the same functions to their own result type.
    let logical_result = stream.unparsed_tail.is_empty()
      && matches!(
        stream.tokens.last().map(|token| &token.data),
        Some(
          FormulaTokenData::Function { function_index: 38 }
            | FormulaTokenData::FunctionVar {
              function_index: 36 | 37,
              ..
            }
        )
      );
    refresh = logical_result
      || matches!(
        stream.tokens.first().map(|token| &token.data),
        Some(FormulaTokenData::Attribute { options, .. }) if options & 1 != 0
      )
      || stream.tokens.iter().any(|token| {
        match token.data {
          // Older statistical caches can substitute a different error or
          // a zero for invalid probabilities and small tail results.
          FormulaTokenData::Function {
            function_index: 275 | 278,
          }
          | FormulaTokenData::FunctionVar {
            function_index: 324,
            ..
          } => true,
          // VALUE and DATEVALUE depend on regional date order and the refresh
          // year. ASC and DBCS use the host's width conversions. Database
          // functions also need the live criteria ranges.
          // Older BIFF caches can disagree on typed or calculated criteria.
          FormulaTokenData::Function {
            function_index: 33 | 40..=45 | 47 | 140 | 189 | 195 | 196 | 199 | 214 | 215 | 235,
          } => true,
          FormulaTokenData::FunctionVar {
            // NPV, FIXED, IRR and H/VLOOKUP. The old lookup caches can
            // predate Excel's current text-to-index and logical coercion.
            function_index: 11 | 14 | 62 | 101 | 102,
            ..
          } => true,
          // Logical words in IF, COUNTIF and SUMIF criteria, like
          // logicals converted to text by &, follow the UI language.
          FormulaTokenData::Operator(olecfsdk::xls::FormulaOperator::Concat)
          | FormulaTokenData::Function {
            function_index: 31 | 32 | 48 | 112..=114 | 117 | 118 | 121 | 162 | 346,
          }
          | FormulaTokenData::FunctionVar {
            function_index: 1 | 115 | 116 | 255 | 336 | 345,
            ..
          } => localized_logicals,
          // Older applications may store only the error from the hidden
          // _xlfn. placeholder, including in shared formulas.
          FormulaTokenData::Name { name_index } => workbook
            .defined_name(name_index)
            .is_some_and(|name| name.future_function_name().is_some()),
          // Excel recalculates Analysis ToolPak functions even when the
          // saved numeric cache came from another spreadsheet engine.
          // Refresh the sheet so dependent cells see the new values too.
          FormulaTokenData::ExternalName { .. } => workbook
            .resolve_formula_token_external_name(&token.data)
            .ok()
            .flatten()
            .is_some_and(|external| {
              matches!(
                external.supporting_link().value().link,
                SupBookLink::AddInFunctions
              )
            }),
          FormulaTokenData::Reference3d { .. }
          | FormulaTokenData::Area3d { .. }
          | FormulaTokenData::DeletedReference3d { .. }
          | FormulaTokenData::DeletedArea3d { .. } => {
            local_sheet_index(workbook, &token.data).is_some()
              || links.sheet_name(workbook, &token.data).is_some()
          }
          _ => false,
        }
      })
      || coerces_text(stream, cells);
  }
  refresh
}

fn worksheet_rows<'a>(
  workbook: &XlsWorkbookView<'a>,
  sheet: XlsSheetRef<'a>,
  styles: &StylesCatalog,
  show_formulas: bool,
  links: &external::ExternalLinks<'_, '_>,
  print_text: impl Fn(String) -> String,
) -> Result<Vec<CalcRow>> {
  let cells = sheet.sparse_cell_index_compatible()?;
  let calculate = !show_formulas && sheet.kind() != BiffSubstreamKind::MacroSheet;
  let refresh =
    calculate && needs_formula_refresh(workbook, sheet, &cells, styles.output_ui_language(), links);
  let sheet_name = |token: &FormulaTokenData| {
    if calculate && let Some(name) = links.sheet_name(workbook, token) {
      return Some(name);
    }
    let index = local_sheet_index(workbook, token)?;
    let target = workbook.sheets().get(usize::from(index))?.metadata();
    // Hidden sheets still have printable names, but only visible sheets
    // participate in the calculation book.
    (show_formulas || target.state & 3 == 0).then_some(target.name.value.as_str())
  };
  cells
    .rows()
    .map(|row| {
      let mut output = CalcRow::default();
      output.row_index = Some(u32::from(row.row()) + 1);
      if let Some(definition) = row.definition()? {
        // MS-XLS Row.colMic and colMac form one half-open range. An
        // empty range does not contribute any inherited column paint.
        if definition.first_column < definition.last_column_exclusive
          && definition.last_column_exclusive <= 256
        {
          output.binary_span_start = definition.first_column + 1;
          output.span_end_column = u32::from(definition.last_column_exclusive);
        }
        output.height = Some(f64::from(definition.height & 0x7fff) / 20.0);
        output.hidden = definition.flags & 0x0020 != 0;
        output.custom_height = definition.flags & 0x0040 != 0;
        output.style_index =
          (definition.flags & 0x0080 != 0).then_some((definition.flags >> 16) & 0x0fff);
        output.thick_top = definition.flags & 0x1000_0000 != 0;
        output.thick_bottom = definition.flags & 0x2000_0000 != 0;
      }
      // The sparse index groups duplicate records in stream order. Excel
      // keeps the first value at each address, skipping blank placeholders
      // left by producers formatting a merged range before writing its label.
      let mut records = row.cells().peekable();
      while let Some(mut cell) = records.next() {
        let column = cell.cell().column;
        while let Some(next) = records.next_if(|c| c.cell().column == column) {
          if matches!(
            cell.value(),
            XlsCellValueRef::Blank(_) | XlsCellValueRef::MulBlank { .. }
          ) {
            cell = next;
          }
        }
        let position = cell.cell();
        let mut expression = None;
        let value = if let Some(formula) = cells.resolve_cell_formula_compatible(cell)? {
          // A dangling PtgExp becomes an ordinary =#REF! formula on
          // open, even when the file stores a numeric result. A valid
          // array or data table can still use its cached value.
          if matches!(
            formula.definition(),
            XlsFormulaDefinitionRef::UnresolvedExp { .. }
          ) {
            let error = CellErrorCode::Reference;
            if show_formulas {
              XlsCellValue::String(format!("={}", error.formula_literal()))
            } else {
              expression = Some(super::worksheet::FormulaModel {
                text: error.formula_literal().into(),
                ..Default::default()
              });
              XlsCellValue::Error(error)
            }
          } else if show_formulas {
            // Window2.fDspFmlaRt prints literal text. Keep it out of
            // FormulaModel, including on Excel 4.0 macro sheets.
            if let Some(text) = formula.display_a1(workbook, sheet_name) {
              XlsCellValue::String(text)
            } else {
              XlsCellValue::Formula(formula.cached_value()?)
            }
          } else {
            let text = unavailable_name_expression(
              workbook,
              formula.definition(),
              (position.row, position.column),
              sheet_name,
              styles.output_ui_language(),
            );
            if text.as_deref() == Some(CellErrorCode::Name.formula_literal()) {
              XlsCellValue::Error(CellErrorCode::Name)
            } else {
              let text = match text {
                // CalculateFull also updates cached links in manual mode.
                None
                  if refresh
                    || (calculate && links.references_cache(workbook, formula.definition())) =>
                {
                  formula.to_a1_with_unresolved_names(workbook, sheet_name)
                }
                other => other,
              };
              expression = text.map(|text| super::worksheet::FormulaModel {
                text,
                calculate_cell: formula.formula().flags & 1 != 0,
                ..Default::default()
              });
              XlsCellValue::Formula(formula.cached_value()?)
            }
          }
        } else {
          workbook.resolve_cell_value_compatible(&cells, cell)?
        };
        let (kind, mut value) = cached_value(value);
        if kind == Some(x::CellValues::String) {
          value = value.map(&print_text);
        }
        let mut model = CalcCell::from_binary_value(
          address(position.row, position.column),
          u32::from(position.format_index),
          kind,
          value,
        );
        model.formula = expression;
        if let Some(shared) = workbook.resolve_cell_shared_string(cell)?
          && !shared.format_runs.is_empty()
        {
          model.rich_text_runs = rich_string(&model.display_text, &shared.format_runs, styles);
        }
        output.cells.push(model);
      }
      Ok(output)
    })
    .collect()
}

// FormatRun.ich is a UTF-16 offset. The prefix before the first run keeps
// the cell XF. Never split a supplementary character at an invalid offset.
fn rich_string(
  text: &str,
  formats: &[olecfsdk::xls::FormatRun],
  styles: &StylesCatalog,
) -> Vec<SharedStringRun> {
  font_runs(text, formats, |text, font| {
    styles.binary_string_run(text, font)
  })
}

// SST, TxO and chart AlRuns all index UTF-16 code units. Skip a
// malformed boundary inside a surrogate pair and omit the terminal run.
fn font_runs<'a, T>(
  text: &'a str,
  formats: &[olecfsdk::xls::FormatRun],
  mut make: impl FnMut(&'a str, Option<u16>) -> T,
) -> Vec<T> {
  let mut runs = Vec::new();
  let mut formats = formats.iter().peekable();
  let mut offset = 0;
  let mut start = 0;
  let mut font = None;
  for (byte, ch) in text.char_indices() {
    while let Some(format) = formats.next_if(|f| usize::from(f.character_index) <= offset) {
      if offset != usize::from(format.character_index) {
        continue;
      }
      if start < byte {
        runs.push(make(&text[start..byte], font));
      }
      font = Some(format.font_index);
      start = byte;
    }
    offset += ch.len_utf16();
  }
  if start < text.len() {
    runs.push(make(&text[start..], font));
  }
  runs
}

fn formula_stream(
  definition: XlsFormulaDefinitionRef<'_>,
) -> Option<&olecfsdk::xls::FormulaTokenStream> {
  match definition {
    XlsFormulaDefinitionRef::Inline(formula) => Some(&formula.rgce),
    XlsFormulaDefinitionRef::Shared(shared) => Some(&shared.tokens.rgce),
    XlsFormulaDefinitionRef::Array(array) => Some(&array.tokens.rgce),
    _ => None,
  }
}

// A defined name can end in an Excel 4.0 information function. Excel
// blocks the value of the name itself with macros disabled. MS-XLS Ftab
// distinguishes these GET.* functions from ordinary worksheet functions.
fn blocked_macro_name(name: &olecfsdk::xls::NameRecord) -> bool {
  name.formula.unparsed_tail.is_empty()
    && matches!(
      name.formula.tokens.last().map(|token| &token.data),
      Some(
        FormulaTokenData::FunctionVar {
          function_index: 185..=188 | 191 | 268,
          ..
        } | FormulaTokenData::Function {
          function_index: 185..=188 | 191 | 268
        }
      )
    )
}

// CalculateFull resolves disabled macro names, UDFs and localized add-ins
// even when the stored result predates the current Office environment.
fn unavailable_name_expression<'a, 's>(
  workbook: &XlsWorkbookView<'a>,
  definition: XlsFormulaDefinitionRef<'a>,
  origin: (u16, u16),
  sheet_name: impl Fn(&FormulaTokenData) -> Option<&'s str>,
  ui_language: &str,
) -> Option<String> {
  let mut stream = formula_stream(definition)?;
  let resolve = |token: &FormulaTokenData| {
    let unavailable = match token {
      FormulaTokenData::Name { name_index } => {
        let Some(name) = workbook.defined_name(*name_index) else {
          return NameResolution::Workbook;
        };
        if blocked_macro_name(name) {
          return NameResolution::Blocked;
        }
        // Some writers encode a compatibility name as a procedure with
        // no body. Bind only registered Excel names to worksheet calls.
        if name
          .flags
          .contains(NameFlags::FUNCTION | NameFlags::VBA_MACRO | NameFlags::PROCEDURE)
          && name.declared_formula_byte_count == 0
          && let olecfsdk::xls::NameValue::User(text) = &name.name
          && let Some(text) = text.decoded_text()
          && let Some(function) = ooxmlsdk_formula::excel_future_function_name(&text)
        {
          return NameResolution::WorksheetFunction(function);
        }
        name
          .flags
          .contains(NameFlags::FUNCTION | NameFlags::VBA_MACRO)
      }
      FormulaTokenData::ExternalName { .. } => workbook
        .resolve_formula_token_external_name(token)
        .ok()
        .flatten()
        .is_some_and(|external| match &external.supporting_link().value().link {
          SupBookLink::AddInFunctions => {
            needs_local_addin_name(&external.name().name.characters, ui_language)
          }
          // A closed workbook cannot supply a UDF. MS-XLS XTI uses -2 for
          // workbook scope. DDE and OLE links have no sheet names.
          SupBookLink::VirtualPath { sheet_names, .. } => {
            !sheet_names.is_empty()
              && external.external_sheet().source().first_sheet_index == 0xfffe
          }
          _ => false,
        }),
      _ => false,
    };
    if unavailable {
      NameResolution::UnavailableFunction
    } else {
      NameResolution::Workbook
    }
  };
  // A longer alias chain necessarily repeats a Lbl.
  for _ in 0..=workbook.defined_names().len() {
    if !stream.unparsed_tail.is_empty() {
      return None;
    }
    // Volatile and spacing attributes have no stack effect. In particular
    // an AddinUdf can start with a leading PtgAttrSemi.
    let mut tokens = stream.tokens.iter().map(|token| &token.data).filter(
      |token| !matches!(token, FormulaTokenData::Attribute { options, .. } if options & 0x1e == 0),
    );
    let first = tokens.next()?;
    let Some(last) = tokens.next_back() else {
      let FormulaTokenData::Name { name_index } = first else {
        return None;
      };
      if resolve(first) == NameResolution::Blocked {
        return Some(
          ooxmlsdk_formula::FormulaErrorValue::Blocked
            .literal()
            .into(),
        );
      }
      stream = &workbook.defined_name(*name_index)?.formula;
      continue;
    };
    let is_call = |t: &FormulaTokenData| {
      matches!(
        t,
        FormulaTokenData::FunctionVar {
          function_index: 0xff,
          argument_count: 1..
        }
      )
    };
    if is_call(last) && resolve(first) == NameResolution::UnavailableFunction {
      // The outer call alone determines the result. This includes calls
      // whose arguments cannot be represented as worksheet expressions.
      return Some(CellErrorCode::Name.formula_literal().into());
    }
    if !stream
      .tokens
      .iter()
      .any(|token| resolve(&token.data) != NameResolution::Workbook)
    {
      return None;
    }
    return stream.to_a1_with_name_resolution(origin, workbook, sheet_name, resolve);
  }
  None
}

// MS-XLS AddinUdf stores a literal name. Excel looks up the old Analysis
// ToolPak names in the UI language, even when the saved result is numeric.
// Only the English spellings that differ from the local ones fail lookup.
fn needs_local_addin_name(characters: &XlStringCharacters, ui_language: &str) -> bool {
  let language = ui_language.split('-').next().unwrap_or_default();
  if !matches!(language, "de" | "es" | "fr") {
    return false;
  }
  let mut name = binary_text(characters);
  name.make_ascii_uppercase();
  match name.as_str() {
    "IMSUB" | "IMDIV" | "IMABS" | "IMLN" | "IMLOG2" | "IMLOG10" | "IMSIN" | "IMCOS" | "IMEXP"
    | "IMARGUMENT" | "NOMINAL" | "DURATION" | "MDURATION" => language != "de",
    "FACTDOUBLE" | "ERF" | "ERFC" | "AMORDEGRC" | "AMORLINC" | "CONVERT" => language != "fr",
    "QUOTIENT" => language == "es",
    "MULTINOMIAL" => language != "es",
    "HEX2BIN" | "HEX2DEC" | "HEX2OCT" | "DEC2BIN" | "DEC2HEX" | "DEC2OCT" | "OCT2BIN"
    | "OCT2HEX" | "OCT2DEC" | "BIN2DEC" | "BIN2OCT" | "BIN2HEX" | "IMPOWER" | "IMSQRT"
    | "IMCONJUGATE" | "IMAGINARY" | "IMREAL" | "COMPLEX" | "IMSUM" | "IMPRODUCT" | "SERIESSUM"
    | "SQRTPI" | "GESTEP" | "ISEVEN" | "ISODD" | "MROUND" | "XIRR" | "XNPV" | "PRICEMAT"
    | "YIELDMAT" | "INTRATE" | "RECEIVED" | "DISC" | "PRICEDISC" | "YIELDDISC" | "TBILLEQ"
    | "TBILLPRICE" | "TBILLYIELD" | "PRICE" | "YIELD" | "DOLLARDE" | "DOLLARFR" | "EFFECT"
    | "CUMPRINC" | "CUMIPMT" | "EDATE" | "EOMONTH" | "YEARFRAC" | "COUPDAYBS" | "COUPDAYS"
    | "COUPDAYSNC" | "COUPNCD" | "COUPNUM" | "COUPPCD" | "ODDLPRICE" | "ODDLYIELD"
    | "ODDFPRICE" | "ODDFYIELD" | "RANDBETWEEN" | "WEEKNUM" | "ACCRINT" | "ACCRINTM"
    | "WORKDAY" | "NETWORKDAYS" | "GCD" | "LCM" | "FVSCHEDULE" => true,
    _ => false,
  }
}

pub(super) fn address(row: u16, column: u16) -> CellAddress {
  CellAddress {
    row: u32::from(row) + 1,
    col: u32::from(column) + 1,
  }
}

fn cached_value(value: XlsCellValue) -> (Option<x::CellValues>, Option<String>) {
  use x::CellValues as Kind;
  let (kind, value) = match value {
    XlsCellValue::Blank => return (None, None),
    // MS-XLS FormulaValue type 3 is a zero-length string. The cell still
    // owns print area and blocks overflow even without recalculation.
    XlsCellValue::Formula(XlsFormulaCachedValue::Empty) => (Kind::String, String::new()),
    XlsCellValue::Number(value) | XlsCellValue::Formula(XlsFormulaCachedValue::Number(value)) => {
      // MS-XLS Xnum excludes non-finite values, denormals and negative
      // zero. Preserve the original bits in the workbook. Excel recovers
      // the cell before applying its number format and UI language.
      if !value.is_finite() {
        (Kind::Error, CellErrorCode::Number.formula_literal().into())
      } else if value.is_normal() {
        (Kind::Number, value.to_string())
      } else {
        (Kind::Number, "0".into())
      }
    }
    XlsCellValue::Boolean(value) | XlsCellValue::Formula(XlsFormulaCachedValue::Boolean(value)) => {
      (Kind::Boolean, if value { "1" } else { "0" }.into())
    }
    XlsCellValue::String(value) | XlsCellValue::Formula(XlsFormulaCachedValue::String(value)) => {
      (Kind::String, value)
    }
    XlsCellValue::Error(value) | XlsCellValue::Formula(XlsFormulaCachedValue::Error(value)) => {
      (Kind::Error, value.formula_literal().into())
    }
    XlsCellValue::CompatibilityBoolErr { value, is_error: 0 } => {
      (Kind::Boolean, if value != 0 { "1" } else { "0" }.into())
    }
    XlsCellValue::CompatibilityBoolErr { .. } => (Kind::Error, "#VALUE!".into()),
  };
  (Some(kind), Some(value))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn biff_error_literals_detect_stale_results_only_for_complete_expressions() {
    use olecfsdk::xls::{FormulaSpecialCachedResult, FormulaTokenStream};
    let cached = FormulaCachedResult::Special(FormulaSpecialCachedResult {
      kind: 2,
      reserved1: 0,
      value: CellErrorCode::Name as u8,
      reserved2: [0; 3],
    });
    let stale =
      |bytes: &[u8]| stale_error_literal(&FormulaTokenStream::from_bytes(bytes).unwrap(), cached);
    assert!(stale(&[0x1c, 0x2a]));
    assert!(!stale(&[0x1c, 0x1d]));
    assert!(!stale(&[0x1c, 0xfe]));
    assert!(!stale(&[0x1c, 0x2a, 0xff]));
    assert!(!stale(&[0x1c, 0x2a, 0x21, 0x03, 0x00])); // ISERROR(#N/A)
  }

  #[test]
  fn biff_addin_lookup_only_rejects_untranslated_names_that_differ_in_the_ui() {
    let check = |name: &str, language| {
      needs_local_addin_name(
        &XlStringCharacters::Compressed(name.as_bytes().to_vec()),
        language,
      )
    };
    assert!(check("complex", "es-MX"));
    assert!(!check("COMPLEJO", "es-MX"));
    assert!(!check("COMPLEX", "zh-TW"));
    assert!(!check("DELTA", "de-DE"));
    assert!(!check("AMORDEGRC", "fr-CA"));
    assert!(check("AMORDEGRC", "de-DE"));
    assert!(!check("IMABS", "de-DE"));
    assert!(check("IMABS", "fr-CA"));
    assert!(check("QUOTIENT", "es-MX"));
    assert!(!check("MULTINOMIAL", "es-MX"));
    assert!(!check("custom_function", "es-MX"));
  }

  #[test]
  fn empty_formula_cache_keeps_a_printable_string_cell() {
    let cell = |value| {
      let (kind, text) = cached_value(value);
      CalcCell::from_binary_value(address(0, 0), 15, kind, text)
    };
    let result = cell(XlsCellValue::Formula(XlsFormulaCachedValue::Empty));
    assert!(result.has_value());
    assert_eq!(result.data_type, Some(x::CellValues::String));
    assert_eq!(result.cached_value.as_deref(), Some(""));
    assert!(!cell(XlsCellValue::Blank).has_value());
  }

  #[test]
  fn biff_numbers_and_formula_caches_use_excel_xnum_recovery() {
    for (number, kind, text) in [
      (f64::NAN, x::CellValues::Error, "#NUM!"),
      (f64::INFINITY, x::CellValues::Error, "#NUM!"),
      (f64::NEG_INFINITY, x::CellValues::Error, "#NUM!"),
      (f64::from_bits(1), x::CellValues::Number, "0"),
      (-0., x::CellValues::Number, "0"),
      (1.25, x::CellValues::Number, "1.25"),
    ] {
      for value in [
        XlsCellValue::Number(number),
        XlsCellValue::Formula(XlsFormulaCachedValue::Number(number)),
      ] {
        let (actual, cached) = cached_value(value);
        assert_eq!(actual.as_ref(), Some(&kind));
        assert_eq!(cached.as_deref(), Some(text));
      }
    }
  }

  #[test]
  fn only_whole_axes_of_biff_print_areas_follow_content() {
    let start = address(0, 0);
    let mut areas = [
      CellRange::new(start, address(u16::MAX, 255)),
      CellRange::new(start, address(u16::MAX, 16)),
      CellRange::new(start, address(239, 255)),
      CellRange::new(start, address(239, 16)),
      CellRange::new(address(1, 1), address(u16::MAX, 255)),
    ];
    bound_print_areas(&mut areas, || address(6, 2));
    assert_eq!(
      areas.map(|a| a.end),
      [
        address(6, 2),
        address(6, 16),
        address(239, 2),
        address(239, 16),
        address(u16::MAX, 255),
      ]
    );
  }
}
