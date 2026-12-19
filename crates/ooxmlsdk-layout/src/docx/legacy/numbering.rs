use std::collections::HashMap;

use olecfsdk::doc::{
  DocFile, GrpPrl, KnownSprm, ListDefinition, ListLevel, ListOverride, SprmKind, SprmOperand,
};

use super::super::{
  AbstractNumbering, LevelOverride, NumberingCounterState, NumberingInstance,
  NumberingLabelFormatContext, NumberingLevel, NumberingSuffix, model::Paragraph,
  numbering_suffix_text, w,
};
use super::{ParagraphFormat, apply_character_base_properties};

#[derive(Clone, Copy, Default)]
pub(super) struct ListReference {
  id: i16,
  level: u8,
}

impl ListReference {
  fn list_id(self) -> Option<u16> {
    let id = self.id.unsigned_abs();
    (1..=0x07fe).contains(&id).then_some(id)
  }

  pub(super) fn apply_unresolved_label(self, paragraph: &mut Paragraph) {
    // MS-DOC sprmPIlvl 0x0c skips numbering. In fixed output Word still
    // emits the empty label's tab for an active list, also for recovered
    // levels 9–11 and missing LFOs. A cancelled list leaves no tab.
    if self.list_id().is_some() && self.level <= 0x0c {
      paragraph.list_label = Some(numbering_suffix_text(NumberingSuffix::Tab).into());
      paragraph.list_label_style = paragraph.base_style.clone();
      paragraph.list_label_tab_stop_pt = Some(18.0);
      paragraph.format.list_label_uses_explicit_tab_stop = true;
    }
  }

  /// An explicit list or level reapplies the LVL even when its value is unchanged.
  fn apply(&mut self, properties: &GrpPrl) -> bool {
    let mut specified = false;
    for property in &properties.properties {
      match (property.sprm.kind(), &property.operand) {
        (SprmKind::Known(KnownSprm::PIlfo), SprmOperand::Word(bytes)) => {
          self.id = i16::from_le_bytes(*bytes);
        }
        (SprmKind::Known(KnownSprm::PIlvl), SprmOperand::Byte(level)) => self.level = *level,
        _ => continue,
      }
      specified = true;
    }
    specified
  }
}

#[derive(Default)]
struct ListSelection {
  reference: ListReference,
  level_layer: Option<usize>,
  indent_layer: Option<(usize, ListReference)>,
}

impl ListSelection {
  fn resolve<'a>(layers: impl Iterator<Item = &'a GrpPrl>) -> Self {
    let mut result = Self::default();
    for (index, layer) in layers.enumerate() {
      if result.reference.apply(layer) {
        // MS-DOC sprmPIlfo=0 removes earlier list formatting, including
        // indents. A negative override alone preserves the inherited pair.
        if result.reference.list_id().is_none() {
          result.level_layer = None;
          result.indent_layer = None;
          continue;
        }
        result.level_layer = Some(index);
        if result.reference.id > 0 {
          result.indent_layer = Some((index, result.reference));
        }
      }
    }
    result
  }
}

pub(super) struct Lists<'a> {
  overrides: &'a [ListOverride],
  definitions: HashMap<i32, Definition<'a>>,
  instances: Vec<NumberingInstance>,
}

struct Definition<'a> {
  source: &'a ListDefinition,
  numbering: AbstractNumbering,
}

impl<'a> Lists<'a> {
  pub(super) fn new(file: &'a DocFile) -> Self {
    let definitions = file
      .table
      .list_definitions
      .iter()
      .flat_map(|table| &table.value.definitions)
      .map(|source| {
        let numbering = AbstractNumbering {
          single_level: source.info.simple,
          levels: source
            .levels
            .iter()
            .enumerate()
            .map(|(index, level)| (index as i32, lower_level(level)))
            .collect(),
          ..AbstractNumbering::default()
        };
        (source.info.list_id, Definition { source, numbering })
      })
      .collect();
    let overrides = file
      .table
      .list_overrides
      .as_ref()
      .map_or(&[][..], |table| table.value.overrides.as_slice());
    let instances = overrides
      .iter()
      .map(|source| NumberingInstance {
        abstract_num_id: source.info.list_id,
        overrides: source
          .data
          .levels
          .iter()
          .map(|level| {
            (
              i32::from(level.level_index),
              LevelOverride {
                start: level.overrides_start.then_some(level.start_at),
                level: level.level.as_ref().map(lower_level),
              },
            )
          })
          .collect(),
      })
      .collect();
    Self {
      overrides,
      definitions,
      instances,
    }
  }

  /// Apply the effective LVL at its selecting layer, after the parent style
  /// but before that layer's indents and tabs. Leave direct paragraph
  /// properties to the caller so it can compare inherited header geometry.
  pub(super) fn apply_layers<'p>(
    &self,
    styles: impl Iterator<Item = &'p GrpPrl> + Clone,
    direct: &'p GrpPrl,
    format: &mut ParagraphFormat,
    apply: impl Fn(&mut ParagraphFormat, &GrpPrl),
  ) -> (ListReference, Option<AppliedList<'_>>) {
    let selection = ListSelection::resolve(styles.clone().chain(std::iter::once(direct)));
    let mut list = None;
    for (index, style) in styles.map(Some).chain(std::iter::once(None)).enumerate() {
      if selection.level_layer == Some(index) {
        list = self.apply_level(selection.reference, format, &apply);
      } else if let Some((layer, reference)) = selection.indent_layer
        && layer == index
      {
        self.apply_level(reference, format, &apply);
      }
      if let Some(properties) = style {
        apply(format, properties);
      }
    }
    (selection.reference, list)
  }

  fn apply_level(
    &self,
    reference: ListReference,
    format: &mut ParagraphFormat,
    apply: impl FnOnce(&mut ParagraphFormat, &GrpPrl),
  ) -> Option<AppliedList<'_>> {
    let list = self.resolve(reference)?;
    let left = (format.indent_left_pt, format.indent_left_set);
    let first = (format.first_line_indent_pt, format.first_line_indent_set);
    apply(format, &list.level.paragraph_properties);
    if reference.id < 0 {
      // MS-DOC sprmPIlfo preserves both leading indents for negative indexes.
      (format.indent_left_pt, format.indent_left_set) = left;
      (format.first_line_indent_pt, format.first_line_indent_set) = first;
    }
    Some(list)
  }

  fn resolve(&self, reference: ListReference) -> Option<AppliedList<'_>> {
    let id = reference.list_id()?;
    // Only numbered levels fall back to the sole LVL of a simple list.
    if usize::from(reference.level) >= super::super::LEVEL_COUNT {
      return None;
    }
    let index = usize::from(id - 1);
    let instance = self.instances.get(index)?;
    let definition = self.definitions.get(&instance.abstract_num_id)?;
    let level_index = if definition.source.info.simple {
      0
    } else {
      usize::from(reference.level)
    };
    let level_override = self.overrides[index]
      .data
      .levels
      .iter()
      .rfind(|level| usize::from(level.level_index) == level_index);
    let level = level_override
      .and_then(|overrides| overrides.level.as_ref())
      .or_else(|| definition.source.levels.get(level_index))?;
    let numbering_level = instance
      .overrides
      .get(&(level_index as i32))
      .and_then(|overrides| overrides.level.as_ref())
      .or_else(|| definition.numbering.levels.get(&(level_index as i32)))?;
    Some(AppliedList {
      level,
      numbering_level,
      instance,
      numbering: &definition.numbering,
      id: i32::from(id),
      level_index,
    })
  }
}

pub(super) struct AppliedList<'a> {
  level: &'a ListLevel,
  numbering_level: &'a NumberingLevel,
  instance: &'a NumberingInstance,
  numbering: &'a AbstractNumbering,
  id: i32,
  level_index: usize,
}

impl AppliedList<'_> {
  pub(super) fn apply_label(
    &self,
    fonts: &super::FontTable,
    paragraph: &mut Paragraph,
    counters: &mut NumberingCounterState,
    language: Option<&str>,
  ) {
    let numbering_level = self.numbering_level;
    let mut style = paragraph.base_style.clone();
    style.underline = false;
    style.small_caps = false;
    style.kerning_minimum_size_pt = Some(f32::INFINITY);
    if numbering_level.format == w::NumberFormatValues::Bullet {
      style.bold = false;
      style.italic = false;
    }
    apply_character_base_properties(fonts, &mut style, &self.level.number_properties);

    let (value, levels) =
      counters.advance(self.id, self.instance, self.numbering, self.level_index);
    let context = NumberingLabelFormatContext {
      level_index: self.level_index as i32,
      current_value: value,
      abstract_num: self.numbering,
      overrides: &self.instance.overrides,
      counters: levels,
      language: style.language.as_deref().or(language),
    };
    let mut text = String::new();
    if numbering_level.format == w::NumberFormatValues::Bullet {
      text = String::from_utf16_lossy(&self.level.number_text);
      super::super::finalize_numbering_symbol_transport_style(
        &mut style,
        numbering_level.format,
        None,
        &mut text,
      );
      if let Some(font) = style
        .font_family
        .as_ref()
        .filter(|font| crate::render::symbol::symbol_transport_font(font))
      {
        style.symbol_font_family = Some(font.clone());
        style.explicit_symbol_character = true;
      }
    } else {
      let mut begin = 0;
      // MS-DOC §2.9.150 stores one-based UTF-16 offsets into the number
      // text. An adjacent literal percent sign is ordinary label text.
      for offset in self
        .level
        .info
        .placeholder_offsets
        .into_iter()
        .take_while(|offset| *offset != 0)
      {
        let index = usize::from(offset - 1);
        let Some(&reference) = self.level.number_text.get(index) else {
          break;
        };
        if index < begin || usize::from(reference) > self.level_index {
          continue;
        }
        text.push_str(&String::from_utf16_lossy(
          &self.level.number_text[begin..index],
        ));
        context.append_level_reference(&mut text, i32::from(reference), numbering_level.is_legal);
        begin = index + 1;
      }
      text.push_str(&String::from_utf16_lossy(&self.level.number_text[begin..]));
      // Expand the level references before applying the number's own
      // symbol font. Word stores even decimal digits as U+F0xx selectors
      // for a Symbol level. The following text and tab use their own runs.
      if let std::borrow::Cow::Owned(mapped) =
        crate::render::symbol::font_symbol_transport_text(style.font_family.as_deref(), &text)
      {
        text = mapped;
      }
    }
    text.push_str(numbering_suffix_text(numbering_level.suffix));
    // Word keeps the level's hanging indent when both the expanded label
    // and ixchFollow are empty. A lone space or tab still owns an advance.
    paragraph.list_label = (!text.is_empty()).then_some(text);
    paragraph.list_label_style = style;
    // Consecutive levels and restarted LFOs of the same list share Word's
    // automatic paragraph spacing. Keep both identities for layout.
    paragraph.format.numbering_id = Some(self.id);
    paragraph.format.numbering_abstract_id = Some(self.instance.abstract_num_id);
    paragraph.format.numbering_level_index = Some(self.level_index as i32);
    paragraph.format.list_label_justification = numbering_level.justification;
    paragraph.format.list_label_suffix_tab_stops = paragraph.format.tab_stops.clone();
  }
}

fn lower_level(level: &ListLevel) -> NumberingLevel {
  NumberingLevel {
    start: level.info.start_at,
    restart_level: level
      .info
      .no_restart
      .then_some(i32::from(level.info.restart_limit)),
    is_legal: level.info.legal,
    format: number_format(level.info.number_format),
    suffix: match level.info.follow_character {
      0 => NumberingSuffix::Tab,
      1 => NumberingSuffix::Space,
      _ => NumberingSuffix::Nothing,
    },
    justification: match level.info.justification {
      1 => w::LevelJustificationValues::Center,
      2 => w::LevelJustificationValues::Right,
      _ => w::LevelJustificationValues::Left,
    },
    text: String::new(),
    paragraph_style_id: None,
    custom_format: None,
    discarded_indents: None,
    list_tab_stop_pt: None,
    picture_bullet_id: None,
    format_properties: Default::default(),
    symbol_run_properties: None,
  }
}

pub(super) fn number_format(code: u8) -> w::NumberFormatValues {
  use w::NumberFormatValues::*;
  // MS-OSHARED §2.2.1.3. The schema enum has a different order after 0x27.
  const FORMATS: [w::NumberFormatValues; 0x3c] = [
    Decimal,
    UpperRoman,
    LowerRoman,
    UpperLetter,
    LowerLetter,
    Ordinal,
    CardinalText,
    OrdinalText,
    Hex,
    Chicago,
    IdeographDigital,
    JapaneseCounting,
    Aiueo,
    Iroha,
    DecimalFullWidth,
    DecimalHalfWidth,
    JapaneseLegal,
    JapaneseDigitalTenThousand,
    DecimalEnclosedCircle,
    DecimalFullWidth2,
    AiueoFullWidth,
    IrohaFullWidth,
    DecimalZero,
    Bullet,
    Ganada,
    Chosung,
    DecimalEnclosedFullstop,
    DecimalEnclosedParen,
    DecimalEnclosedCircleChinese,
    IdeographEnclosedCircle,
    IdeographTraditional,
    IdeographZodiac,
    IdeographZodiacTraditional,
    TaiwaneseCounting,
    IdeographLegalTraditional,
    TaiwaneseCountingThousand,
    TaiwaneseDigital,
    ChineseCounting,
    ChineseLegalSimplified,
    ChineseCountingThousand,
    Decimal,
    KoreanDigital,
    KoreanCounting,
    KoreanLegal,
    KoreanDigital2,
    Hebrew1,
    ArabicAlpha,
    Hebrew2,
    ArabicAbjad,
    HindiVowels,
    HindiConsonants,
    HindiNumbers,
    HindiCounting,
    ThaiLetters,
    ThaiNumbers,
    ThaiCounting,
    VietnameseCounting,
    NumberInDash,
    RussianLower,
    RussianUpper,
  ];
  FORMATS.get(usize::from(code)).copied().unwrap_or(None)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn cancelling_a_parent_list_removes_its_indent_through_descendants() {
    let parent = GrpPrl::from_bytes(&[0x0b, 0x46, 8, 0]).unwrap();
    let cancel = GrpPrl::from_bytes(&[0x0b, 0x46, 0, 0]).unwrap();
    let preserve = GrpPrl::from_bytes(&[0x0b, 0x46, 0xf8, 0xff]).unwrap();
    let child = GrpPrl::from_bytes(&[]).unwrap();
    let selection = ListSelection::resolve([&parent, &cancel, &child].into_iter());
    assert_eq!(selection.reference.id, 0);
    assert!(selection.level_layer.is_none());
    assert!(selection.indent_layer.is_none());
    let selection = ListSelection::resolve([&parent, &child, &preserve].into_iter());
    assert_eq!(selection.reference.id, -8);
    assert_eq!(selection.indent_layer.unwrap().0, 0);
  }

  #[test]
  fn explicit_list_reference_reapplies_the_level_even_without_a_value_change() {
    let mut reference = ListReference::default();
    let index = GrpPrl::from_bytes(&[0x0b, 0x46, 9, 0]).unwrap();
    let level = GrpPrl::from_bytes(&[0x0a, 0x26, 8]).unwrap();
    let indent = GrpPrl::from_bytes(&[0x0f, 0x84, 33, 1]).unwrap();
    for _ in 0..2 {
      assert!(reference.apply(&index));
      assert!(reference.apply(&level));
      assert!(!reference.apply(&indent));
      assert_eq!((reference.id, reference.level), (9, 8));
    }
  }
}
