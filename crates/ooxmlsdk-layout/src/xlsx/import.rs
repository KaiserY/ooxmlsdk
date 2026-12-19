use std::sync::{Arc, OnceLock};

use crate::error::Result;
use crate::localization::OfficeLocaleContext;
use crate::options::LayoutOptions;
use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;

use super::formula::{FormulaContext, RelativeFormulaEvaluationContext};
use super::styles::{DefinedNamesCatalog, StylesCatalog};
use super::workbook::WorkbookFragment;
use super::workbook_catalog::WorkbookCatalog;
use super::workbook_settings::WorkbookGlobals;
use super::worksheet::{CalcSheet, SpreadsheetProducerProfile};

#[derive(Debug)]
pub(crate) struct ExcelImport {
  pub(crate) sheets: Vec<CalcSheet>,
  pub(crate) globals: WorkbookGlobals,
  pub(crate) styles: StylesCatalog,
  pub(crate) defined_names: DefinedNamesCatalog,
  pub(crate) workbook_catalog: WorkbookCatalog,
  pub(crate) excel_2007_chart_defaults: bool,
  pub(crate) legacy_chart_paint_defaults: bool,
  pub(crate) source_file_name: Option<String>,
  pub(crate) source_file_directory: Option<String>,
  pub(crate) field_update_datetime: Option<crate::options::FieldUpdateDateTime>,
  pub(super) refreshed_formula_cells: super::formula::RefreshedCells,
  formula_context: FormulaContext,
  relative_formula_context: OnceLock<RelativeFormulaEvaluationContext>,
}

impl ExcelImport {
  pub(super) fn from_binary_sheets(
    mut sheets: Vec<CalcSheet>,
    globals: WorkbookGlobals,
    styles: StylesCatalog,
    defined_names: DefinedNamesCatalog,
    cached_sheets: Vec<super::formula::CachedSheet>,
    locales: &OfficeLocaleContext,
    options: &LayoutOptions,
  ) -> Self {
    let mut formula_context = FormulaContext::new(
      globals.settings.date_system,
      options.field_update_datetime,
      locales.ui_language(),
    )
    .with_excel_clock(options.excel_now_serial_millis)
    .with_format_locale(locales.format_locale())
    .with_workbook_calculation(&globals.calculation, &sheets)
    .with_worksheet_geometry(&sheets, &styles);
    formula_context.cached_sheets = cached_sheets;
    let workbook_catalog = WorkbookCatalog::default();
    formula_context.recorded_random_values = options.excel_random_values.clone();
    let (source_file_name, source_file_directory) = source_file_location(options);
    let refreshed_formula_cells = if sheets
      .iter()
      .flat_map(|s| &s.rows)
      .flat_map(|r| &r.cells)
      .any(|cell| cell.formula.is_some())
    {
      super::formula::recalculate_formula_cells(
        &mut sheets,
        &defined_names,
        &workbook_catalog,
        &formula_context,
      )
    } else {
      Default::default()
    };
    let excel_2007_chart_defaults =
      super::styles::office_2007_theme(globals.settings.default_theme_version);
    Self {
      sheets,
      globals,
      styles,
      defined_names,
      workbook_catalog,
      excel_2007_chart_defaults,
      legacy_chart_paint_defaults: true,
      source_file_name,
      source_file_directory,
      field_update_datetime: options.field_update_datetime,
      refreshed_formula_cells,
      formula_context,
      relative_formula_context: OnceLock::new(),
    }
  }

  pub(crate) fn import_document(
    package: &SpreadsheetDocument,
    options: &LayoutOptions,
  ) -> Result<Self> {
    // ExcelFilter::importDocument creates workbook-global state and delegates
    // workbook XML/substream order to WorkbookFragment. Document properties,
    // link-update state, and overflow warnings are represented as structured
    // gaps until the Calc model owner exists in Rust.
    let workbook_part = package.workbook_part()?;
    let workbook = workbook_part.root_element(package)?.clone();
    let globals = WorkbookGlobals::from_workbook(&workbook);
    let workbook_catalog = WorkbookCatalog::from_workbook_part(package, &workbook_part)?;
    let producer = spreadsheet_producer_profile(package, &workbook);
    // Excel selects the 2007 chart defaults from either producer stamp.
    // `lowestEdited` describes an earlier editor and does not select them.
    let excel_2007_chart_defaults = producer.mso_document
      && (producer.excel_major_version == Some(12)
        || workbook
          .file_version
          .as_ref()
          .and_then(|version| version.last_edited.as_deref())
          .is_some_and(|version| version.parse::<u16>() == Ok(4)));
    // Earlier Excel stamps also retain the square frame and legacy axis pen.
    let legacy_chart_paint_defaults = excel_2007_chart_defaults
      || (producer.mso_document && producer.excel_major_version.is_some_and(|major| major < 12));
    let locales = OfficeLocaleContext::new(
      options.ui_language.as_deref(),
      options.format_locale.as_deref(),
      options.default_document_language.as_deref(),
    );

    let mut fragment = WorkbookFragment::new(workbook_part.clone(), workbook.clone());
    let mut sheets = fragment.finalize_import(
      package,
      producer,
      &locales,
      options.excel_repair_pivot_captions,
    )?;
    let mut formula_context = FormulaContext::new(
      globals.settings.date_system,
      options.field_update_datetime,
      locales.ui_language(),
    )
    .with_excel_clock(options.excel_now_serial_millis)
    .with_format_locale(locales.format_locale())
    .with_workbook_calculation(&globals.calculation, &sheets)
    .with_worksheet_geometry(&sheets, &fragment.styles);
    formula_context.recorded_random_values = options.excel_random_values.clone();
    formula_context.local_cube =
      super::data_model::read_local_cube(package, &workbook_part, &sheets).map(Arc::new);
    let (source_file_name, source_file_directory) = source_file_location(options);
    formula_context.workbook_location = source_file_name.as_ref().map(|name| {
      let directory = source_file_directory.as_deref().unwrap_or_default();
      format!("{directory}{name}")
    });
    let refreshed_formula_cells = super::formula::recalculate_formula_cells(
      &mut sheets,
      &fragment.defined_names,
      &workbook_catalog,
      &formula_context,
    );
    Ok(Self {
      sheets,
      globals,
      styles: fragment.styles,
      defined_names: fragment.defined_names,
      workbook_catalog,
      excel_2007_chart_defaults,
      legacy_chart_paint_defaults,
      source_file_name,
      source_file_directory,
      field_update_datetime: options.field_update_datetime,
      refreshed_formula_cells,
      formula_context,
      relative_formula_context: OnceLock::new(),
    })
  }

  pub(crate) fn relative_formula_context(&self) -> &RelativeFormulaEvaluationContext {
    self.relative_formula_context.get_or_init(|| {
      RelativeFormulaEvaluationContext::from_import(
        &self.sheets,
        &self.defined_names,
        &self.workbook_catalog,
        &self.formula_context,
      )
    })
  }
}

fn source_file_location(options: &LayoutOptions) -> (Option<String>, Option<String>) {
  let (directory, file) = options
    .source_file_path
    .as_deref()
    .and_then(|path| path.rfind(['/', '\\']).map(|end| path.split_at(end + 1)))
    .unwrap_or_default();
  let name = options
    .source_file_name
    .clone()
    .or_else(|| (!file.is_empty()).then(|| file.to_owned()));
  (name, (!directory.is_empty()).then(|| directory.to_owned()))
}

fn spreadsheet_producer_profile(
  package: &SpreadsheetDocument,
  workbook: &ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::Workbook,
) -> SpreadsheetProducerProfile {
  let extended_properties_part = {
    package
      .get_parts_of_type::<
        ooxmlsdk::parts::extended_file_properties_part::ExtendedFilePropertiesPart,
      >()
      .next()
  };
  let properties = extended_properties_part
    .and_then(|part| part.root_element(package).ok())
    .cloned();
  let application = properties
    .as_ref()
    .and_then(|properties| properties.application.as_deref())
    .filter(|application| !application.trim().is_empty());
  let workbook_application = workbook
    .file_version
    .as_ref()
    .and_then(|version| version.application_name.as_deref());
  let excel_major_version = properties
    .as_ref()
    .and_then(|properties| properties.application_version.as_deref())
    .and_then(|version| version.split('.').next())
    .and_then(|major| major.parse::<u16>().ok());
  let lowest_edited_version = workbook
    .file_version
    .as_ref()
    .and_then(|version| version.lowest_edited.as_deref())
    .and_then(|version| version.parse::<u16>().ok());
  SpreadsheetProducerProfile {
    // Excel templates can omit the extended Application property while
    // retaining fileVersion@appName="xl". Use that workbook declaration when
    // the producer name is absent; a declared later producer still wins.
    mso_document: application.map_or(workbook_application == Some("xl"), |value| {
      value.contains("Microsoft")
    }),
    macintosh_excel: application.is_some_and(|value| value == "Microsoft Macintosh Excel"),
    excel_online: application.is_some_and(|value| value == "Microsoft Excel Online"),
    libreoffice_document: application.is_some_and(|value| value.contains("LibreOffice")),
    excel_major_version,
    lowest_edited_version,
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main::Workbook;
  use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

  #[test]
  fn workbook_application_identifies_excel_only_without_a_declared_producer() {
    let workbook = Workbook::from_bytes(br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fileVersion appName="xl" lowestEdited="4"/><sheets/></workbook>"#).unwrap();
    for (application, expected_excel, expected_libreoffice) in [
      (None, true, false),
      (Some(""), true, false),
      (Some("Microsoft Excel"), true, false),
      (Some("LibreOffice"), false, true),
      (Some("Another Producer"), false, false),
    ] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      if let Some(application) = application {
        let part = package.add_extended_file_properties_part().unwrap();
        part.set_data(&mut package, format!(r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>{application}</Application><AppVersion>12.0000</AppVersion></Properties>"#).into_bytes()).unwrap();
      }
      let profile = spreadsheet_producer_profile(&package, &workbook);
      assert_eq!(profile.mso_document, expected_excel, "{application:?}");
      assert_eq!(profile.libreoffice_document, expected_libreoffice);
      assert_eq!(profile.lowest_edited_version, Some(4));
    }
    let package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let unknown = Workbook::from_bytes(br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets/></workbook>"#).unwrap();
    assert!(!spreadsheet_producer_profile(&package, &unknown).mso_document);
  }
}
