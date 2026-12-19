use olecfsdk::doc::{
  DocContentTree, DocCp, DocDataNodeValue, DocDocumentPartRef, DocFile, DocSpecialContentRef,
  FfData, Field, FieldDocumentPart, FieldEndFlags, FormFieldType, NilPicfBinaryData,
  TextFormFieldKind,
};

use super::{InlineItem, TextSpan, TextStyle, flush_text};
use crate::docx::{self, DynamicFieldKind};
use crate::{LayoutOptions, Result};

mod references;

const IMPLICIT_REF_FIELD_TYPE: u8 = 0x02;
const REF_FIELD_TYPE: u8 = 0x03;
const SET_FIELD_TYPE: u8 = 0x06;
const TOC_FIELD_TYPE: u8 = 13;
const CREATE_DATE_FIELD_TYPE: u8 = 21;
const SAVE_DATE_FIELD_TYPE: u8 = 22;
const PRINT_DATE_FIELD_TYPE: u8 = 23;
const FILENAME_FIELD_TYPE: u8 = 29;
const DATE_FIELD_TYPE: u8 = 0x1f;
const TIME_FIELD_TYPE: u8 = 0x20;
const ASK_FIELD_TYPE: u8 = 0x26;
const MACRO_BUTTON_FIELD_TYPE: u8 = 0x33;
const FORM_TEXT_FIELD_TYPE: u8 = 0x46;

enum FieldState {
  ButtonLabel(std::ops::Range<u32>),
  Instruction {
    begin: u32,
    uncached_style: Option<Box<TextStyle>>,
  },
  CachedResult {
    table_of_contents: bool,
  },
  Replacement(Option<FieldReplacement>),
}

enum FieldReplacement {
  Text(String),
  ButtonLabel(String),
  BlankFormText,
  Dynamic(String, DynamicFieldKind),
}

pub(super) struct Fields {
  stack: Vec<FieldState>,
  pub(super) language: docx::field_language::Context,
  pub(super) references: references::References,
}

impl Fields {
  pub(super) fn new(
    file: &DocFile,
    tree: &DocContentTree<'_>,
    ui_language: Option<&str>,
  ) -> Result<Self> {
    let references = references::References::new(file, tree, &tree.bookmarks()?, ui_language);
    Ok(Self {
      stack: Vec::new(),
      language: Default::default(),
      references,
    })
  }

  pub(super) fn clear(&mut self) {
    self.stack.clear();
    self.language = Default::default();
  }

  pub(super) fn in_table_of_contents(&self) -> bool {
    self.stack.iter().any(|field| {
      matches!(
        field,
        FieldState::CachedResult {
          table_of_contents: true
        }
      )
    })
  }

  // Keep text and object handling in the story importer. Consume only the
  // field boundary, instruction or result replaced by a generated run.
  pub(super) fn consume(
    &mut self,
    character: char,
    position: u32,
    span: &TextSpan<'_, '_>,
    style: &TextStyle,
    items: &mut Vec<InlineItem>,
    buffer: &mut String,
  ) -> bool {
    let fields = &mut self.stack;
    if fields.is_empty() && character != '\u{13}' {
      return !span.visible || matches!(character, '\u{14}' | '\u{15}');
    }
    // A MACROBUTTON displays part of the instruction itself. Emit each
    // intersecting character run with its own font, size and position,
    // independent of the field delimiters and any stale cached result.
    if let Some(FieldState::ButtonLabel(label)) = fields.last() {
      if character == '\u{15}' {
        fields.pop();
      } else if span.visible
        && position == label.start.max(span.range.start.value())
        && position < label.end
      {
        let text = field_text(span.part, position..label.end.min(span.range.end.value()));
        flush_text(items, buffer, style);
        items.push(field_run(
          style.clone(),
          FieldReplacement::ButtonLabel(text),
        ));
      }
      return true;
    }
    match character {
      '\u{13}' => {
        let source = span
          .part
          .field_at_marker(DocCp::new(position))
          .map(|field| field.source());
        if let Some(source) = source
          && source.begin.field_type == MACRO_BUTTON_FIELD_TYPE
          && source.instruction_fields.is_empty()
          && source.result_fields.is_empty()
          && fields.iter().all(FieldState::shows_result)
          && let Some(label) = button_label_range(span.part, source)
        {
          fields.push(FieldState::ButtonLabel(label));
          return true;
        }
        if source.is_some_and(|field| field.begin.field_type == CREATE_DATE_FIELD_TYPE) {
          flush_text(items, buffer, style);
          self.language.update(items);
        }
        // Word also recognizes CFFldVanish instructions omitted from the
        // story's Plcfld. Only retain a begin style for a possible result
        // without a separator. A real separator owns its own formatting.
        let uncached_style = (span.visible
          && source.map_or(span.field_vanish, |field| {
            field.separator.is_none()
              && (field.begin.field_type == MACRO_BUTTON_FIELD_TYPE
                || !field.end.flags.contains(FieldEndFlags::LOCKED))
          })
          && fields.iter().all(FieldState::shows_result))
        .then(|| Box::new(style.clone()));
        fields.push(FieldState::Instruction {
          begin: position,
          uncached_style,
        });
        return true;
      }
      '\u{14}' => {
        if let Some(field) = fields.last_mut() {
          let source = span
            .part
            .field_at_marker(DocCp::new(position))
            .map(|field| field.source());
          *field = if let Some(source) = source {
            field_result(
              span,
              source,
              position,
              style,
              &self.references,
              &self.language,
            )
          } else {
            FieldState::CachedResult {
              table_of_contents: false,
            }
          };
          if let Some(source) = source
            && position + 1 == source.end.position
            && !source.end.flags.contains(FieldEndFlags::LOCKED)
            && span.visible
            && fields.iter().all(FieldState::shows_result)
            && let Some(run) =
              self.uncached_field(span, source.begin.position..position, style.clone())
          {
            flush_text(items, buffer, style);
            items.push(run);
          }
        }
        return true;
      }
      '\u{15}' => {
        let Some(field) = fields.pop() else {
          return true;
        };
        if span.visible && fields.iter().all(FieldState::shows_result) {
          match field {
            FieldState::Replacement(Some(result)) => push_field_replacement(
              items,
              buffer,
              style,
              result,
              span.options.ui_language.as_deref(),
            ),
            FieldState::Instruction {
              begin,
              uncached_style: Some(owner),
            } => {
              if let Some(run) = self.uncached_field(span, begin..position, *owner) {
                flush_text(items, buffer, style);
                items.push(run);
              }
            }
            _ => {}
          }
        }
        return true;
      }
      _ => {}
    }
    if !span.visible
      || fields
        .iter()
        .any(|field| matches!(field, FieldState::Instruction { .. }))
    {
      return true;
    }
    if let Some(result) = fields.iter_mut().find_map(|field| match field {
      FieldState::Replacement(result) => Some(result),
      _ => None,
    }) {
      if !character.is_control()
        && !character.is_whitespace()
        && let Some(result) = result.take()
      {
        push_field_replacement(
          items,
          buffer,
          style,
          result,
          span.options.ui_language.as_deref(),
        );
      }
      return true;
    }
    false
  }

  fn uncached_field(
    &self,
    span: &TextSpan<'_, '_>,
    range: std::ops::Range<u32>,
    style: TextStyle,
  ) -> Option<InlineItem> {
    let start = range.start + 1;
    let code = field_text(span.part, start..range.end);
    if let Some(label) = button_label(&code) {
      return Some(field_run(
        style,
        FieldReplacement::ButtonLabel(label.to_owned()),
      ));
    }
    if let Some((prefix, _)) = code.split_once('\u{1}')
      && let Some(name) = prefix.split_ascii_whitespace().next()
      && let Some(kind) = form_field_type(name)
    {
      let position = start.checked_add(u32::try_from(prefix.encode_utf16().count()).ok()?)?;
      return form_field(span.part, position, kind, style);
    }
    if let Some(value) = clock_field(&code, &style, span, &self.language) {
      return Some(field_run(style, value));
    }
    self.evaluate_uncached(
      &code,
      style,
      span.options.ui_language.as_deref(),
      span.part.part(),
      range.start,
    )
  }

  fn evaluate_uncached(
    &self,
    code: &str,
    mut style: TextStyle,
    language: Option<&str>,
    part: FieldDocumentPart,
    begin: u32,
  ) -> Option<InlineItem> {
    // CFData's inline data marker is not an argument to the field instruction.
    let instruction = code.trim_end_matches('\u{1}').trim_end();
    if let Some(kind) = pagination_field(instruction) {
      return Some(pagination_run(style, kind));
    }
    let (kind, name) = docx::field_reference::parse(instruction)?;
    if let Some(target) = self.references.bookmark(&name) {
      let text = target.reference_text(
        instruction,
        part,
        begin,
        style.language.as_deref(),
        language,
      )?;
      return (!text.is_empty()).then(|| field_run(style, FieldReplacement::Text(text)));
    }
    let message = match kind {
      docx::field_reference::Kind::Implicit => {
        docx::field_localization::apply_undefined_bookmark_style(&mut style, language);
        docx::FieldMessage::UndefinedBookmark
      }
      docx::field_reference::Kind::Explicit => {
        docx::field_localization::apply_reference_separator_message_style(&mut style, language);
        docx::FieldMessage::ReferenceSourceNotFound
      }
    };
    let text = docx::run_display_text(docx::localized_field_message(message, language), &style);
    docx::text::apply_wordprocessingml_cjk_text_metrics(&text, &mut style);
    Some(docx::plain_text_inline(text, style))
  }
}

impl FieldState {
  fn shows_result(&self) -> bool {
    matches!(self, Self::CachedResult { .. })
  }
}

fn form_field_type(name: &str) -> Option<FormFieldType> {
  if name.eq_ignore_ascii_case("FORMCHECKBOX") {
    Some(FormFieldType::CheckBox)
  } else if name.eq_ignore_ascii_case("FORMDROPDOWN") {
    Some(FormFieldType::DropDown)
  } else {
    None
  }
}

fn form_data(
  part: DocDocumentPartRef<'_>,
  position: u32,
  expected: FormFieldType,
) -> Option<&FfData> {
  let DocSpecialContentRef::Binary { data_node, .. } =
    part.special_content_at(DocCp::new(position)).ok()??
  else {
    return None;
  };
  let DocDataNodeValue::Binary(data) = &data_node.value else {
    return None;
  };
  let NilPicfBinaryData::Form { field_type, value } = &data.binary_data else {
    return None;
  };
  (*field_type == expected).then_some(value)
}

fn form_field(
  part: DocDocumentPartRef<'_>,
  position: u32,
  expected: FormFieldType,
  mut style: TextStyle,
) -> Option<InlineItem> {
  let value = form_data(part, position, expected)?;
  // Native Word uses FFData.wDef when iRes is undefined (25) for both
  // controls. An explicit unchecked result (0) overrides a checked default.
  let current = (value.bits.result != 25).then_some(usize::from(value.bits.result));
  let default = value.default_selection.map(usize::from);
  match expected {
    FormFieldType::CheckBox => {
      let exact_size = value
        .bits
        .use_check_box_size
        .then(|| f32::from(value.check_box_size_half_points) / 2.0);
      docx::LegacyFormControl::check_box(style, None, current.or(default) == Some(1), exact_size)
        .map(InlineItem::LegacyFormControl)
    }
    FormFieldType::DropDown => {
      let entries = &value.drop_down_list.as_ref()?.entries;
      if entries.is_empty() {
        return Some(InlineItem::LegacyFormControl(docx::LegacyFormControl {
          kind: docx::LegacyFormControlKind::EmptyDropDown,
          style,
          hyperlink_url: None,
        }));
      }
      let entry = docx::selected_drop_down_entry(entries, current, default)?;
      let text = String::from_utf16_lossy(entry);
      docx::text::apply_wordprocessingml_cjk_text_metrics(&text, &mut style);
      Some(docx::plain_text_inline(text, style))
    }
    FormFieldType::Text => None,
  }
}

pub(super) fn pagination_run(style: TextStyle, kind: DynamicFieldKind) -> InlineItem {
  field_run(style, FieldReplacement::Dynamic("1".into(), kind))
}

fn pagination_field(instruction: &str) -> Option<DynamicFieldKind> {
  match docx::dynamic_field_kind(instruction)? {
    kind @ (DynamicFieldKind::Page { .. }
    | DynamicFieldKind::NumPages { .. }
    | DynamicFieldKind::Section { .. }
    | DynamicFieldKind::SectionPages { .. }) => Some(kind),
    _ => None,
  }
}

fn field_settings(options: &LayoutOptions) -> docx::ImportSettings {
  docx::ImportSettings {
    update_fields_at_print: options.update_fields_at_print,
    field_update_datetime: options.field_update_datetime,
    field_open_datetime: options.field_open_datetime,
    ..Default::default()
  }
}

// DATE and TIME read the same opening snapshot as WordprocessingML. A
// print refresh may happen later. Without a supplied clock retain the cache.
fn clock_field(
  code: &str,
  style: &TextStyle,
  span: &TextSpan<'_, '_>,
  language: &docx::field_language::Context,
) -> Option<FieldReplacement> {
  let name = code.split_ascii_whitespace().next()?;
  let options = span.options;
  let created = if name.eq_ignore_ascii_case("CREATEDATE") {
    // Unlike an absolute package timestamp, DOP.dttmCreated already
    // holds local civil time to the minute. A refresh is still explicit.
    options.field_update_datetime?;
    let value = span
      .file
      .table
      .document_properties
      .as_ref()?
      .value
      .word97
      .base
      .created;
    Some(crate::options::FieldUpdateDateTime {
      year: 1900_u16.checked_add(value.year_offset)?,
      month: value.month,
      day: value.day,
      hour: value.hour,
      minute: value.minute,
      second: 0,
    })
  } else if ["DATE", "TIME", "SAVEDATE", "PRINTDATE"]
    .iter()
    .any(|clock| name.eq_ignore_ascii_case(clock))
  {
    None
  } else {
    return None;
  };
  let text = docx::format_word_date_time_field(
    code,
    style,
    docx::ImportSettings {
      document_created_datetime: created,
      ..field_settings(options)
    },
    options.default_document_language.as_deref(),
    Some(language),
  )?;
  Some(FieldReplacement::Text(text))
}

fn form_clock_field<'a>(source: &'a Field, options: &LayoutOptions) -> Option<&'a Field> {
  // A clock in the instruction refreshes the parent on open. A clock
  // nested in the result only replaces that whole range on explicit
  // Field.Update. Opening alone preserves any text following the clock.
  options
    .field_open_datetime
    .or(options.field_update_datetime)?;
  let results = if options.field_update_datetime.is_some() {
    source.result_fields.as_slice()
  } else {
    &[]
  };
  source
    .instruction_fields
    .iter()
    .chain(results)
    .find(|child| {
      matches!(child.begin.field_type, DATE_FIELD_TYPE | TIME_FIELD_TYPE)
        && !child.end.flags.contains(FieldEndFlags::LOCKED)
    })
}

fn refreshed_text_form(
  span: &TextSpan<'_, '_>,
  source: &Field,
  instruction: &str,
  style: &TextStyle,
  language: &docx::field_language::Context,
) -> Option<FieldReplacement> {
  let child = form_clock_field(source, span.options)?;
  // MS-DOC NilPICF.binData stores FFData at the instruction's data
  // character. A nested instruction may precede it. CPs count UTF-16 units.
  let (prefix, _) = instruction.rsplit_once('\u{1}')?;
  let position =
    (source.begin.position + 1).checked_add(u32::try_from(prefix.encode_utf16().count()).ok()?)?;
  let form = form_data(span.part, position, FormFieldType::Text)?;
  match form.bits.text_kind {
    TextFormFieldKind::CurrentTime | TextFormFieldKind::CurrentDate => {
      // Word uses the nested field's effective picture, which can differ
      // from FFData.xstzTextFormat. Keep the opening clock snapshot.
      let stop = child.separator.map_or(child.end.position, |s| s.position);
      let code = field_text(span.part, child.begin.position + 1..stop);
      clock_field(&code, style, span, language)
    }
    TextFormFieldKind::Regular | TextFormFieldKind::DateOrTime => {
      let units = &form.default_text.as_ref()?.characters;
      Some(if units.is_empty() {
        FieldReplacement::BlankFormText
      } else {
        FieldReplacement::Text(String::from_utf16_lossy(units))
      })
    }
    TextFormFieldKind::Number | TextFormFieldKind::Calculated => None,
  }
}

fn button_label_range(
  part: DocDocumentPartRef<'_>,
  source: &Field,
) -> Option<std::ops::Range<u32>> {
  let end = source
    .separator
    .map_or(source.end.position, |separator| separator.position);
  let instruction = field_text(part, source.begin.position + 1..end);
  let label = button_label(&instruction)?;
  let length = u32::try_from(label.encode_utf16().count()).ok()?;
  Some(end.checked_sub(length)?..end)
}

fn button_label(instruction: &str) -> Option<&str> {
  let name = instruction.split_ascii_whitespace().next()?;
  if !name.eq_ignore_ascii_case("MACROBUTTON") {
    return None;
  }
  let label = docx::button_display_tail(instruction)?;
  // Inline pictures and nested instructions need their own content runs.
  (!label.is_empty() && !label.chars().any(char::is_control)).then_some(label)
}

fn field_result(
  span: &TextSpan<'_, '_>,
  source: &Field,
  position: u32,
  style: &TextStyle,
  references: &references::References,
  language: &docx::field_language::Context,
) -> FieldState {
  let part = span.part;
  let options = span.options;
  let cached = FieldState::CachedResult {
    table_of_contents: false,
  };
  // MS-DOC flt and ECMA-376 §17.16.5. SET and ASK assign bookmarks
  // without displaying the stored result, even when the field is locked.
  if matches!(source.begin.field_type, SET_FIELD_TYPE | ASK_FIELD_TYPE) {
    return FieldState::Replacement(None);
  }
  if source.begin.field_type == TOC_FIELD_TYPE {
    return FieldState::CachedResult {
      table_of_contents: true,
    };
  }
  if source.end.flags.contains(FieldEndFlags::LOCKED) {
    return cached;
  }
  if let Some(field) = references.field(part.part(), position) {
    let text = references
      .initial_text(field)
      .map(str::to_owned)
      .unwrap_or_else(|| field_text(part, position + 1..source.end.position));
    return FieldState::Replacement(Some(FieldReplacement::Dynamic(text, field.clone())));
  }
  let instruction = field_text(part, source.begin.position + 1..position);
  if matches!(
    source.begin.field_type,
    IMPLICIT_REF_FIELD_TYPE | REF_FIELD_TYPE
  ) && source.instruction_fields.is_empty()
    && source.result_fields.is_empty()
    && let Some((_, name)) = docx::field_reference::parse(&instruction)
    && let Some(target) = references.bookmark(&name)
    && let Some(text) = target.reference_text(
      &instruction,
      part.part(),
      source.begin.position,
      style.language.as_deref(),
      options.ui_language.as_deref(),
    )
  {
    return FieldState::Replacement((!text.is_empty()).then_some(FieldReplacement::Text(text)));
  }
  if source.begin.field_type == FORM_TEXT_FIELD_TYPE
    && let Some(result) = refreshed_text_form(span, source, &instruction, style, language)
  {
    return FieldState::Replacement(Some(result));
  }
  if matches!(
    source.begin.field_type,
    CREATE_DATE_FIELD_TYPE
      | SAVE_DATE_FIELD_TYPE
      | PRINT_DATE_FIELD_TYPE
      | DATE_FIELD_TYPE
      | TIME_FIELD_TYPE
  ) && let Some(result) = clock_field(&instruction, style, span, language)
  {
    return FieldState::Replacement(Some(result));
  }
  if source.begin.field_type == FILENAME_FIELD_TYPE {
    let settings = field_settings(options);
    let repeating = matches!(
      part.part(),
      FieldDocumentPart::Header | FieldDocumentPart::HeaderTextbox
    );
    // Word refreshes a repeating FILENAME in its print view even when it
    // preserves the body field cache. Both paths respect the field lock.
    if settings.requests_field_evaluation()
      && (repeating || settings.refresh_field_at_print(&instruction))
    {
      let tokens = docx::field_instruction_tokens(&instruction);
      if let Some((name, switches)) = tokens.split_first()
        && name.eq_ignore_ascii_case("FILENAME")
        && let Some(text) = docx::storage_name_field_value(
          switches,
          options.source_file_name.as_deref(),
          options.source_file_path.as_deref(),
        )
      {
        return FieldState::Replacement(Some(FieldReplacement::Text(text)));
      }
    }
    return cached;
  }
  match pagination_field(&instruction) {
    Some(kind) => {
      let result = field_text(part, position + 1..source.end.position);
      FieldState::Replacement(Some(FieldReplacement::Dynamic(
        if result.trim().is_empty() {
          "1".to_string()
        } else {
          result
        },
        kind,
      )))
    }
    _ => cached,
  }
}

pub(super) fn field_text(part: DocDocumentPartRef<'_>, range: std::ops::Range<u32>) -> String {
  let units: Vec<_> = range
    .filter_map(|cp| part.character_at(DocCp::new(cp)))
    .collect();
  String::from_utf16_lossy(&units)
}

fn push_field_replacement(
  items: &mut Vec<InlineItem>,
  buffer: &mut String,
  style: &TextStyle,
  mut result: FieldReplacement,
  ui_language: Option<&str>,
) {
  flush_text(items, buffer, style);
  let mut style = style.clone();
  // A missing style expands before measuring the header. The cached result
  // supplies the Latin face while the UI resource supplies the other slots.
  if let FieldReplacement::Dynamic(
    _,
    DynamicFieldKind::StyleRef {
      style_name,
      target_style_exists: false,
      ..
    },
  ) = &result
  {
    let message = docx::FieldMessage::MissingStyle(style_name);
    docx::field_localization::apply_generated_field_message_style(&mut style, message, ui_language);
    // Word wraps the generated message with its full resource spaces.
    style.cjk_punctuation_compression_ratio = 0.0;
    result = FieldReplacement::Text(docx::localized_field_message(message, ui_language));
  }
  items.push(field_run(style, result));
}

fn field_run(mut style: TextStyle, result: FieldReplacement) -> InlineItem {
  style.wordprocessingml_field_group = true;
  let (text, dynamic) = match result {
    FieldReplacement::Text(text) => (text, None),
    FieldReplacement::ButtonLabel(text) => {
      style.wordprocessingml_button_label = true;
      // The displayed byte uses the selected symbol face even if the
      // containing instruction has an East Asian script hint.
      if let Some(family) = style.font_family.clone()
        && docx::shared_symbol::symbol_transport_font(&family)
      {
        let alternate = style.fallback_font_family.clone();
        docx::properties::set_symbol_character_font(&mut style, family, alternate);
      }
      (text, None)
    }
    FieldReplacement::BlankFormText => (docx::blank_form_text(&mut style), None),
    FieldReplacement::Dynamic(text, kind) => (text, Some(kind)),
  };
  let text = docx::run_display_text(text, &style);
  let InlineItem::Text(mut run) = docx::plain_text_inline(text, style) else {
    unreachable!("plain text creates a text run");
  };
  run.dynamic_field = dynamic;
  InlineItem::Text(run)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn macro_button_label_keeps_literal_spaces_and_excludes_object_markers() {
    assert_eq!(
      button_label(r#" MACROBUTTON "NoMacro" "X  Y" "#),
      Some("\"X  Y\" ")
    );
    assert!(button_label(" MACROBUTTON NoMacro \u{1}").is_none());
    assert!(button_label(" MACROBUTTON NoMacro ").is_none());
  }

  #[test]
  fn nested_form_clocks_distinguish_opening_from_explicit_refresh() {
    use olecfsdk::doc::{FieldBegin, FieldEnd};
    let field = |field_type| Field {
      begin: FieldBegin {
        position: 0,
        reserved: 0,
        field_type,
      },
      instruction_fields: Vec::new(),
      separator: None,
      result_fields: Vec::new(),
      end: FieldEnd {
        position: 1,
        reserved: 0,
        flags: FieldEndFlags::empty(),
      },
    };
    let mut form = field(FORM_TEXT_FIELD_TYPE);
    form.result_fields.push(field(DATE_FIELD_TYPE));
    let mut options = LayoutOptions::default();
    let opened = crate::options::FieldUpdateDateTime {
      year: 2026,
      month: 12,
      day: 11,
      hour: 11,
      minute: 4,
      second: 33,
    };
    options.field_open_datetime = Some(opened);
    assert!(form_clock_field(&form, &options).is_none());
    options.field_update_datetime = Some(opened);
    assert_eq!(
      form_clock_field(&form, &options),
      form.result_fields.first()
    );
    form.result_fields[0]
      .end
      .flags
      .insert(FieldEndFlags::LOCKED);
    assert!(form_clock_field(&form, &options).is_none());
    form.instruction_fields.push(field(TIME_FIELD_TYPE));
    options.field_update_datetime = None;
    assert_eq!(
      form_clock_field(&form, &options),
      form.instruction_fields.first()
    );
    options.field_open_datetime = None;
    assert!(form_clock_field(&form, &options).is_none());
  }

  #[test]
  fn uncached_binary_fields_follow_the_instruction_and_ui_language() {
    let mut references = references::References::default();
    references.add_bookmark("Present".into(), FieldDocumentPart::Main, 20..22);
    let fields = Fields {
      stack: Vec::new(),
      language: Default::default(),
      references,
    };
    let run = |code: &str, language: &str, bold| {
      fields.evaluate_uncached(
        code,
        TextStyle {
          bold,
          font_family: Some("Book Antiqua".into()),
          ..Default::default()
        },
        Some(language),
        FieldDocumentPart::Main,
        0,
      )
    };
    for code in ["abc-123", "ADDIN", "PRIVATE", "PrEsEnt", "REF Present"] {
      assert!(run(code, "ko-KR", false).is_none(), "{code}");
    }
    for bold in [false, true] {
      let Some(InlineItem::Text(message)) = run("Missing \u{1}", "ko-KR", bold) else {
        panic!("implicit reference");
      };
      assert_eq!(message.text, "오류! 책갈피가 정의되어 있지 않습니다.");
      assert_eq!(message.style.bold, !bold);
      assert_eq!(message.style.font_family.as_deref(), Some("Book Antiqua"));
      assert_eq!(
        message.style.east_asia_font_family.as_deref(),
        Some("Batang")
      );
    }
    let Some(InlineItem::Text(message)) = run("REF Missing \u{1}", "zh-TW", false) else {
      panic!("explicit reference");
    };
    assert_eq!(message.text, "錯誤! 找不到參照來源。");
    let Some(InlineItem::Text(page)) = run("PAGE \u{1}", "zh-TW", false) else {
      panic!("page number");
    };
    assert!(matches!(
      page.dynamic_field,
      Some(DynamicFieldKind::Page { .. })
    ));
  }
}
