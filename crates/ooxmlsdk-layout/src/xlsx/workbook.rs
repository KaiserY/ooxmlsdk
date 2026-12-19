use std::rc::Rc;

use ooxmlsdk::parts::PartRef;
use ooxmlsdk::parts::chartsheet_part::ChartsheetPart;
use ooxmlsdk::parts::dialogsheet_part::DialogsheetPart;
use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
use ooxmlsdk::parts::workbook_part::WorkbookPart;
use ooxmlsdk::parts::worksheet_part::WorksheetPart;
use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;

use crate::error::Result;
use crate::localization::OfficeLocaleContext;
use crate::model::RgbColor;

use super::phonetics::PhoneticText;
use super::styles::{DefinedNamesCatalog, StylesCatalog};
use super::text::decode_text_element;
use super::worksheet::{
  CalcSheet, SheetIdentity, SheetResourceCatalog, SpreadsheetProducerProfile,
  WorksheetResourceImportContext,
};

#[derive(Debug)]
pub(crate) struct WorkbookFragment {
  workbook_part: WorkbookPart,
  workbook: x::Workbook,
  pub(crate) shared_strings: Vec<SharedStringModel>,
  pub(crate) styles: StylesCatalog,
  pub(crate) defined_names: DefinedNamesCatalog,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SharedStringModel {
  pub(crate) text: String,
  pub(crate) runs: Vec<SharedStringRun>,
  pub(super) phonetics: Option<Rc<PhoneticText>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SharedStringRun {
  pub(crate) text: String,
  /// A run with font properties supplies a run-font state. An empty
  /// `rPr` element inherits the cell font.
  pub(crate) has_properties: bool,
  pub(crate) font_family: Option<String>,
  pub(crate) east_asia_font_family: Option<String>,
  pub(crate) font_scheme: Option<x::FontSchemeValues>,
  pub(crate) fallback_font_family: Option<String>,
  pub(crate) font_size_pt: Option<f32>,
  pub(crate) color: Option<RgbColor>,
  /// Retain indexed/theme/tint ownership until the workbook styles are known.
  pub(crate) color_definition: Option<x::Color>,
  /// `None` preserves whether the corresponding element was absent. The
  /// renderer combines that fact with `has_properties` to distinguish a run
  /// that inherits the cell font from a regular property omitted from `rPr`.
  pub(crate) bold: Option<bool>,
  pub(crate) italic: Option<bool>,
  pub(crate) underline: Option<x::UnderlineValues>,
  pub(crate) strikethrough: Option<bool>,
  pub(crate) vertical_alignment: Option<x::VerticalAlignmentRunValues>,
}

impl WorkbookFragment {
  pub(crate) fn new(workbook_part: WorkbookPart, workbook: x::Workbook) -> Self {
    Self {
      workbook_part,
      workbook,
      shared_strings: Vec::new(),
      styles: StylesCatalog::default(),
      defined_names: DefinedNamesCatalog::default(),
    }
  }

  pub(crate) fn finalize_import(
    &mut self,
    package: &SpreadsheetDocument,
    producer: SpreadsheetProducerProfile,
    locales: &OfficeLocaleContext,
    repair_pivot_captions: bool,
  ) -> Result<Vec<CalcSheet>> {
    // WorkbookFragment::finalizeImport imports theme/styles/shared strings
    // before creating all sheet globals/fragments in workbook sheet order.
    self.styles = StylesCatalog::from_workbook_part(package, &self.workbook_part, locales)?;
    self.styles.date_system = ooxmlsdk_formula::DateSystem::from_spreadsheetml(&self.workbook);
    self.shared_strings = shared_strings(package, &self.workbook_part)?;
    self.defined_names = DefinedNamesCatalog::from_workbook(&self.workbook);
    let active_workbook_sheet = active_workbook_sheet(&self.workbook);
    let has_chartsheet = self.workbook.sheets.sheet.iter().any(|sheet| {
      matches!(
        self
          .workbook_part
          .get_part_by_id(package, sheet.id.as_str()),
        Some(PartRef::ChartsheetPart(_))
      )
    });

    let context = WorkbookSheetContext {
      shared_strings: &self.shared_strings,
      styles: &self.styles,
      producer,
      repair_pivot_captions,
    };
    self
      .workbook
      .sheets
      .sheet
      .iter()
      .enumerate()
      .map(|(workbook_index, sheet)| {
        let identity = SheetIdentity {
          workbook_index,
          name: sheet.name.as_str().to_owned(),
          state: sheet.state,
          active: active_workbook_sheet == Some(workbook_index),
        };
        match self
          .workbook_part
          .get_part_by_id(package, sheet.id.as_str())
        {
          Some(PartRef::WorksheetPart(part)) => {
            worksheet_sheet(package, &part, identity, &context, has_chartsheet)
          }
          Some(PartRef::ChartsheetPart(part)) => chartsheet(package, &part, identity, &self.styles),
          Some(PartRef::DialogsheetPart(part)) => dialogsheet(package, &part, identity, &context),
          _ => Ok(CalcSheet::unresolved(identity)),
        }
      })
      .collect()
  }
}

struct WorkbookSheetContext<'a> {
  shared_strings: &'a [SharedStringModel],
  styles: &'a StylesCatalog,
  producer: SpreadsheetProducerProfile,
  repair_pivot_captions: bool,
}

fn worksheet_sheet(
  package: &SpreadsheetDocument,
  part: &WorksheetPart,
  identity: SheetIdentity,
  context: &WorkbookSheetContext<'_>,
  has_chartsheet: bool,
) -> Result<CalcSheet> {
  let worksheet = part.root_element(package)?.clone();
  let resources = SheetResourceCatalog::from_worksheet_part(
    package,
    part,
    WorksheetResourceImportContext {
      sheet_name: &identity.name,
      worksheet: &worksheet,
      shared_strings: context.shared_strings,
      styles: context.styles,
      date_1904: context.styles.date_system == ooxmlsdk_formula::DateSystem::Date1904,
      repair_pivot_captions: context.repair_pivot_captions,
    },
  )?;
  let sheet = CalcSheet::from_worksheet_with_print_context(
    identity,
    worksheet,
    resources,
    context.shared_strings,
    context.styles,
    context.producer,
    has_chartsheet,
  );
  Ok(sheet)
}

fn chartsheet(
  package: &SpreadsheetDocument,
  part: &ChartsheetPart,
  identity: SheetIdentity,
  styles: &StylesCatalog,
) -> Result<CalcSheet> {
  let chartsheet = part.root_element(package)?.clone();
  let resources = SheetResourceCatalog::from_chartsheet_part(package, part, styles)?;
  Ok(CalcSheet::from_chartsheet(identity, chartsheet, resources))
}

fn dialogsheet(
  package: &SpreadsheetDocument,
  part: &DialogsheetPart,
  identity: SheetIdentity,
  context: &WorkbookSheetContext<'_>,
) -> Result<CalcSheet> {
  let dialogsheet = part.root_element(package)?.clone();
  let resources = SheetResourceCatalog::from_dialogsheet_part(package, part, context.styles)?;
  Ok(CalcSheet::from_dialogsheet(
    identity,
    dialogsheet,
    resources,
    context.shared_strings,
    context.styles,
    context.producer,
  ))
}

fn shared_strings(
  package: &SpreadsheetDocument,
  workbook_part: &WorkbookPart,
) -> Result<Vec<SharedStringModel>> {
  let Some(shared_string_part) = workbook_part.shared_string_table_part(package) else {
    return Ok(Vec::new());
  };
  let table = shared_string_part.root_element(package)?;
  Ok(
    table
      .shared_string_item
      .iter()
      .map(shared_string_item_model)
      .collect(),
  )
}

fn shared_string_item_model(item: &x::SharedStringItem) -> SharedStringModel {
  let runs = item.run.iter().map(shared_string_run).collect::<Vec<_>>();
  let text = item
    .text
    .as_ref()
    .and_then(decode_text_element)
    .unwrap_or_else(|| runs.iter().map(|run| run.text.as_str()).collect());
  let phonetics =
    PhoneticText::from_string(&text, &item.phonetic_run, item.phonetic_properties.as_ref())
      .map(Rc::new);
  SharedStringModel {
    text,
    runs,
    phonetics,
  }
}

pub(crate) fn shared_string_run(run: &x::Run) -> SharedStringRun {
  let mut model = SharedStringRun {
    text: decode_text_element(&run.text).unwrap_or_default(),
    has_properties: run
      .run_properties
      .as_ref()
      .is_some_and(|properties| !properties.run_properties_choice.is_empty()),
    ..SharedStringRun::default()
  };
  if let Some(properties) = &run.run_properties {
    for choice in &properties.run_properties_choice {
      match choice {
        x::RunPropertiesChoice::Bold(value) => {
          model.bold = Some(value.val.is_none_or(|value| value.as_bool()));
        }
        x::RunPropertiesChoice::Italic(value) => {
          model.italic = Some(value.val.is_none_or(|value| value.as_bool()));
        }
        x::RunPropertiesChoice::Strike(value) => {
          model.strikethrough = Some(value.val.is_none_or(|value| value.as_bool()));
        }
        x::RunPropertiesChoice::Underline(value) => {
          model.underline = Some(value.val.unwrap_or_default());
        }
        x::RunPropertiesChoice::VerticalTextAlignment(value) => {
          model.vertical_alignment = Some(value.val);
        }
        x::RunPropertiesChoice::FontSize(value) => {
          model.font_size_pt = Some(value.val as f32);
        }
        x::RunPropertiesChoice::Color(value) => {
          model.color = run_color(value);
          model.color_definition = Some(value.clone());
        }
        x::RunPropertiesChoice::RunFont(value) => {
          model.font_family = Some(value.val.clone());
        }
        x::RunPropertiesChoice::FontScheme(value) => {
          model.font_scheme = Some(value.val);
        }
        _ => {}
      }
    }
  }
  model
}

fn run_color(color: &x::Color) -> Option<RgbColor> {
  let rgb = color.rgb.as_deref()?;
  let value = rgb.strip_prefix('#').unwrap_or(rgb);
  let value = if value.len() == 8 { &value[2..] } else { value };
  if value.len() != 6 {
    return None;
  }
  Some(RgbColor {
    r: u8::from_str_radix(&value[0..2], 16).ok()?,
    g: u8::from_str_radix(&value[2..4], 16).ok()?,
    b: u8::from_str_radix(&value[4..6], 16).ok()?,
  })
}

fn active_workbook_sheet(workbook: &x::Workbook) -> Option<usize> {
  Some(
    super::workbook_settings::WorkbookGlobals::from_workbook(workbook)
      .active_tab()
      .map(|index| index as usize)
      .unwrap_or(0),
  )
}

#[cfg(test)]
mod tests {
  use super::*;
  use ooxmlsdk::simple_type::BooleanValue;

  #[test]
  fn rich_text_run_preserves_property_presence_and_vertical_alignment() {
    let run = x::Run {
      run_properties: Some(x::RunProperties {
        run_properties_choice: vec![
          x::RunPropertiesChoice::Bold(x::Bold {
            val: Some(BooleanValue::Zero),
          }),
          x::RunPropertiesChoice::Italic(x::Italic { val: None }),
          x::RunPropertiesChoice::Underline(x::Underline {
            val: Some(x::UnderlineValues::None),
          }),
          x::RunPropertiesChoice::VerticalTextAlignment(x::VerticalTextAlignment {
            val: x::VerticalAlignmentRunValues::Superscript,
          }),
          x::RunPropertiesChoice::FontSize(x::FontSize { val: 10.0 }),
          x::RunPropertiesChoice::RunFont(x::RunFont {
            val: "Arial".to_string(),
          }),
        ],
      }),
      text: Box::new(x::Text(x::XstringType {
        xml_content: Some("(1)".to_string()),
        ..Default::default()
      })),
    };

    let parsed = shared_string_run(&run);
    assert_eq!(parsed.text, "(1)");
    assert!(parsed.has_properties);
    assert_eq!(parsed.font_family.as_deref(), Some("Arial"));
    assert_eq!(parsed.font_size_pt, Some(10.0));
    assert_eq!(parsed.bold, Some(false));
    assert_eq!(parsed.italic, Some(true));
    assert_eq!(parsed.underline, Some(x::UnderlineValues::None));
    assert_eq!(parsed.strikethrough, None);
    assert_eq!(
      parsed.vertical_alignment,
      Some(x::VerticalAlignmentRunValues::Superscript)
    );
  }

  #[test]
  fn rich_text_run_without_properties_keeps_every_cell_style_slot_unspecified() {
    let parsed = shared_string_run(&x::Run {
      text: Box::new(x::Text(x::XstringType {
        xml_content: Some("inherits cell style".to_string()),
        ..Default::default()
      })),
      ..Default::default()
    });

    assert!(!parsed.has_properties);
    assert_eq!(parsed.font_family, None);
    assert_eq!(parsed.font_size_pt, None);
    assert_eq!(parsed.color, None);
    assert_eq!(parsed.bold, None);
    assert_eq!(parsed.italic, None);
    assert_eq!(parsed.underline, None);
    assert_eq!(parsed.strikethrough, None);
    assert_eq!(parsed.vertical_alignment, None);
  }
}
