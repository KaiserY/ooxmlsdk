//! Slide footer and date fields in MS-PPT §2.4.15.
use olecfsdk::ppt::{PptPlaceholderType, PptRecord, PptRecordData};
use ooxmlsdk::schemas::schemas_openxmlformats_org_presentationml_2006_main::PlaceholderValues;

use super::Shape;
use crate::options::FieldUpdateDateTime;
use crate::pptx::drawingml::text_body::{TextRun, TextRunKind};
use crate::pptx::slide::ShapeLocation;

const HEADERS_FOOTERS: u16 = 0x0fd9;

#[derive(Default, Clone, Copy)]
pub(super) struct Footer<'a> {
  flags: Option<u16>,
  format: i16,
  date: &'a str,
  footer: &'a str,
}

impl<'a> Footer<'a> {
  pub(super) fn document(record: &'a PptRecord) -> Self {
    // At document scope, instance 3 selects slides and 4 selects notes.
    Self::default().overlay(record, Some(3))
  }

  pub(super) fn overlay(mut self, parent: &'a PptRecord, instance: Option<u16>) -> Self {
    let Some(container) = parent.children().iter().find(|r| {
      r.header.record_type == HEADERS_FOOTERS && instance.is_none_or(|i| r.header.instance == i)
    }) else {
      return self;
    };
    for item in container.children() {
      match &item.data {
        PptRecordData::HeadersFooters(value) => {
          self.flags = Some(value.flags);
          self.format = value.format_id;
        }
        PptRecordData::CString(text) => match item.header.instance {
          0 => self.date = text,
          2 => self.footer = text,
          _ => {}
        },
        _ => {}
      }
    }
    self
  }

  // Visibility flags govern master placeholders. GenericDateMCAtom and
  // FooterMCAtom also occur in ordinary text boxes and groups. Resolve
  // their values on the slide copy, leaving the shared master intact.
  pub(super) fn instantiate(
    self,
    shape: &mut Shape,
    omit: bool,
    clock: Option<FieldUpdateDateTime>,
  ) -> bool {
    let flag = match shape.sub_type {
      Some(PlaceholderValues::DateAndTime) => 1,
      Some(PlaceholderValues::Footer) => 32,
      Some(PlaceholderValues::SlideNumber) => 8,
      _ => 0,
    };
    if flag != 0 {
      // With no header/footer settings a master DateTimeMCAtom
      // supplies its own format. GenericDateMCAtom needs the container.
      // An explicit zero mask hides both.
      let visible = self.flags.map_or_else(
        || {
          flag == 1
            && shape
              .text_body
              .iter()
              .flat_map(|body| &body.paragraphs)
              .flat_map(|p| &p.runs)
              .filter_map(|run| run.field_type.as_deref())
              .any(|field| field != "datetime" && field.starts_with("datetime"))
        },
        |flags| flags & flag != 0,
      );
      if omit || !visible {
        return false;
      }
      shape.shape_location = Some(ShapeLocation::Slide);
    }
    shape
      .children
      .retain_mut(|child| self.instantiate(child, omit, clock));
    for p in shape
      .text_body
      .iter_mut()
      .flat_map(|body| &mut body.paragraphs)
    {
      for run in &mut p.runs {
        if let Some(value) = self.field_value(run, clock) {
          run.text = value;
          run.kind = TextRunKind::Run;
          run.field_type = None;
        }
      }
    }
    true
  }

  fn field_value(self, run: &TextRun, clock: Option<FieldUpdateDateTime>) -> Option<String> {
    let field = run.field_type.as_deref()?;
    let generic;
    let field = match field {
      "footer" => return Some(self.footer.to_owned()),
      // MS-PPT §2.9.51. fHasUserDate selects the literal even outside
      // a footer. With neither flag set PowerPoint retains the live date.
      "datetime" if self.flags.unwrap_or_default() & 4 != 0 || clock.is_none() => {
        return Some(self.date.to_owned());
      }
      "datetime" => {
        generic = format!("datetime{}", self.format.clamp(0, 12) + 1);
        &generic
      }
      other if other.starts_with("datetime") => other,
      _ => return None,
    };
    let value = clock?;
    let language = run
      .run_properties
      .as_ref()
      .and_then(|p| p.language.as_deref());
    format_date(field, language, value)
  }
}

fn format_date(field: &str, language: Option<&str>, value: FieldUpdateDateTime) -> Option<String> {
  let picture = match language {
    // MS-OSHARED §2.4.4.4.7 and German PowerPoint's indexed fields.
    // An empty Windows AM/PM designator leaves the preceding space.
    Some("de-DE") => match field {
      "datetime1" => "dd.MM.yyyy",
      "datetime2" => "dddd, d. MMMM yyyy",
      "datetime3" => "dd/MM/yy",
      "datetime4" => "d. MMMM yyyy",
      "datetime5" => "yy-MM-dd",
      "datetime6" => "MMMM yy",
      "datetime7" => return crate::field_datetime::format_short_month_year("de-DE", value),
      "datetime8" => "dd.MM.yyyy HH:mm",
      "datetime9" => "dd.MM.yyyy HH:mm:ss",
      "datetime10" => "HH:mm",
      "datetime11" => "HH:mm:ss",
      "datetime12" => "h:mm ",
      "datetime13" => "h:mm:ss ",
      _ => return None,
    },
    // MS-PPT §2.9.50, China. AMPM is a day period, and the
    // hour in the mixed date/time pictures is twelve-hour too.
    Some("zh-CN") => match field {
      "datetime1" | "datetime5" => "yyyy/M/d",
      "datetime2" => "yyyy'年'M'月'd'日'",
      "datetime3" | "datetime4" => "yyyy'年'M'月'd'日'dddd",
      "datetime6" => "yyyy'年'M'月'",
      "datetime7" => "yy.MM.dd",
      "datetime8" => "yyyy'年'M'月'd'日'h'时'm'分'",
      "datetime9" => "yyyy'年'M'月'd'日'ddddh'时'm'分's'秒'",
      "datetime10" => "HH:mm",
      "datetime11" => "HH:mm:ss",
      "datetime12" => "am/pmh'时'm'分'",
      "datetime13" => "am/pmh'时'm'分's'秒'",
      _ => return None,
    },
    _ => return super::super::display::format_presentation_date_time_field(field, language, value),
  };
  crate::field_datetime::format_date_time_picture(picture, language, value)
}

pub(super) fn placeholder(kind: PptPlaceholderType) -> Option<PlaceholderValues> {
  match kind {
    PptPlaceholderType::MasterDate => Some(PlaceholderValues::DateAndTime),
    PptPlaceholderType::MasterFooter => Some(PlaceholderValues::Footer),
    PptPlaceholderType::MasterSlideNumber => Some(PlaceholderValues::SlideNumber),
    _ => None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn german_indexed_fields_follow_the_powerpoint_pictures() {
    let clock = FieldUpdateDateTime {
      year: 2026,
      month: 12,
      day: 11,
      hour: 13,
      minute: 35,
      second: 5,
    };
    for (i, expected) in [
      "11.12.2026",
      "Freitag, 11. Dezember 2026",
      "11/12/26",
      "11. Dezember 2026",
      "26-12-11",
      "Dezember 26",
      "Dez-26",
      "11.12.2026 13:35",
      "11.12.2026 13:35:05",
      "13:35",
      "13:35:05",
      "1:35 ",
      "1:35:05 ",
    ]
    .iter()
    .enumerate()
    {
      let field = format!("datetime{}", i + 1);
      assert_eq!(
        format_date(&field, Some("de-DE"), clock).as_deref(),
        Some(*expected),
        "{field}"
      );
    }
    let morning = FieldUpdateDateTime {
      month: 6,
      day: 1,
      hour: 1,
      ..clock
    };
    assert_eq!(
      format_date("datetime7", Some("de-DE"), morning).as_deref(),
      Some("Jun-26")
    );
    assert_eq!(
      format_date("datetime9", Some("de-DE"), morning).as_deref(),
      Some("01.06.2026 01:35:05")
    );
  }
}
