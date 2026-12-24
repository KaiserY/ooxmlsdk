//! Text styles and ruler positions on native PowerPoint paragraphs.
use olecfsdk::ppt::{
  PptLiveShapeRef, PptLiveTextAtomRef, PptRecord, PptRecordData, PptTextType, TextAutoNumberScheme,
  TextCharacterException, TextParagraphException, TextParagraphException9, TextTabStop,
};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk::simple_type::{Coordinate32Value, DrawingmlPercentageValue};

use super::{PresentationFont, PropertyMap, SlideContext, master_to_emu, number, rgb_string};
use crate::pptx::drawingml::text_body::{
  TextBody, TextBodyDisplayProperties, TextParagraph, TextRun, TextRunKind,
};
use crate::render::symbol::symbol_transport_character;

const SYMBOL_CHARSET: u8 = 2;

#[derive(Clone, Copy, Eq, PartialEq)]
struct Languages<'a> {
  primary: Option<&'a str>,
  alternate: Option<&'a str>,
}

// TextSpecInfo runs share the UTF-16 offsets of the character exceptions.
// Do not split a shaping run at a spelling-only change.
fn text_languages<'a>(
  records: &[PptRecord],
  default: Languages<'a>,
  include_primary: bool,
) -> Vec<(usize, Languages<'a>)> {
  use ooxmlsdk_formula::calc::number_format::windows_language_tag;
  let mut ranges = Vec::new();
  let mut end = 0usize;
  for record in records {
    let PptRecordData::TextSpecialInfo(info) = &record.data else {
      continue;
    };
    for run in &info.runs {
      end = end.saturating_add(run.character_count as usize);
      let language = Languages {
        primary: if include_primary {
          run
            .language_id
            .and_then(windows_language_tag)
            .or(default.primary)
        } else {
          None
        },
        alternate: run
          .alternate_language_id
          .and_then(windows_language_tag)
          .or(default.alternate),
      };
      if let Some((limit, previous)) = ranges.last_mut()
        && *previous == language
      {
        *limit = end;
      } else {
        ranges.push((end, language));
      }
    }
  }
  ranges
}

// MS-PPT StyleTextProp9Atom groups consecutive runs by pp9rt. Skip
// unused entries and wrap the four-bit group number at 16.
fn style9_group(current: usize, font_style: Option<u16>) -> usize {
  let id = usize::from(font_style.unwrap_or_default() >> 10) & 15;
  current + (id.wrapping_sub(current) & 15)
}

// PowerPoint steps the body master's size down for table cells. Work in
// whole points as stored in TextCFException. Explicit runs override this.
fn table_body_size(hundredths: i32) -> i32 {
  let pt = hundredths / 100;
  let reduction = match pt {
    ..=5 => 0,
    6..=11 => 1,
    12..=23 => 2,
    24..=53 => 4,
    // The large type presets do not step uniformly around 60, 80,
    // 88 and 96 pt. These are PowerPoint table-cell font sizes.
    54..=58 | 60..=78 => 6,
    59 | 79 => 7,
    80..=85 | 88..=93 | 96..=102 => 8,
    86..=87 | 94..=95 => 9,
    // Above the preset range the new em rounds to pt / 1.1.
    _ => (pt + 5) / 11,
  };
  (pt - reduction) * 100
}

pub(super) fn import_text(
  source: PptLiveShapeRef<'_>,
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
  saved_body: Option<&ooxmlsdk::schemas::p::TextBody>,
  background: u32,
  table_cell: bool,
  invert_preset: bool,
) -> Option<TextBody> {
  let body = source
    .outline_text
    .map(|link| link.text_body)
    .or_else(|| source.text_bodies().into_iter().next())?;
  // Converting a table group to cells binds its column placeholders to
  // the body master. Ordinary groups keep the half/quarter-body overrides.
  let master_type = match body.header.text_type {
    PptTextType::HalfBody | PptTextType::QuarterBody if table_cell => PptTextType::Body,
    kind => kind,
  };
  let mut units = Vec::new();
  for atom in body.character_atoms() {
    match atom {
      PptLiveTextAtomRef::String { value, .. } => units.extend(value.encode_utf16()),
      PptLiveTextAtomRef::CompatibilityUtf16 { code_units, .. } => {
        units.extend_from_slice(code_units)
      }
    }
  }
  // Each metacharacter consumes one UTF-16 code unit. A field run
  // retains the original character styling while a slide supplies its value.
  let mut fields = body
    .records
    .iter()
    .filter_map(|r| match &r.data {
      PptRecordData::SlideNumberMeta(at) => Some((at.position as usize, "slidenum".to_owned())),
      PptRecordData::FooterMeta(at) => Some((at.position as usize, "footer".to_owned())),
      PptRecordData::GenericDateMeta(at) => Some((at.position as usize, "datetime".to_owned())),
      PptRecordData::DateTimeMeta(at) => Some((
        at.position as usize,
        format!("datetime{}", at.format_index.min(12) + 1),
      )),
      _ => None,
    })
    .collect::<Vec<_>>();
  let has_date = fields.iter().any(|(_, kind)| kind.starts_with("datetime"));
  fields.sort_by_key(|&(at, _)| at);
  let mut fields = fields.into_iter().peekable();
  let mut links = super::links::text_links(body.records, &units, context.hyperlinks)
    .into_iter()
    .peekable();
  let style = body.style_text_properties().next();
  let saved_ranges = saved_body.and_then(|body| super::metro::run_ranges(body, &units));
  let saved_paragraphs = saved_body.filter(|_| saved_ranges.is_some());
  let mut saved_runs = saved_ranges.unwrap_or_default().into_iter().peekable();
  let defaults = Languages {
    primary: context.language,
    alternate: context.alternate_language,
  };
  let mut languages = text_languages(body.records, defaults, has_date)
    .into_iter()
    .peekable();
  // MS-PPT §2.9.76. OutlineAtom keeps its optional ruler next to
  // OutlineTextRefAtom in the client textbox, outside SlideListWithText.
  let outline_ruler = source.outline_text.and_then(|link| {
    source
      .source_record
      .children()
      .iter()
      .flat_map(|child| child.children().windows(2))
      .find(|pair| std::ptr::eq(&pair[0], link.source_record))
      .map(|pair| &pair[1])
  });
  let ruler = outline_ruler
    .into_iter()
    .chain(body.records)
    .find_map(|record| match &record.data {
      PptRecordData::TextRuler(value) => Some(value),
      _ => None,
    });
  let mut paragraph_end = 0usize;
  let mut paragraph_runs = style
    .into_iter()
    .flat_map(|style| &style.paragraph_runs)
    .map(|run| {
      paragraph_end = paragraph_end.saturating_add(run.character_count as usize);
      (paragraph_end, run)
    })
    .peekable();
  let style9 = if let Some(link) = source.outline_text {
    context
      .outline_styles
      .get(&(context.slide_id, link.value.index))
      .copied()
  } else {
    super::media::shape_style9(source.source_record)
  };
  let mut group = 0usize;
  let mut character_end = 0usize;
  let mut character_runs = style
    .into_iter()
    .flat_map(|style| &style.character_runs)
    .map(|run| {
      character_end = character_end.saturating_add(run.character_count as usize);
      group = style9_group(group, run.properties.font_style);
      (character_end, &run.properties, group)
    })
    .peekable();
  let mut character_at = |position| {
    while character_runs
      .next_if(|(limit, _, _)| *limit <= position)
      .is_some()
    {}
    character_runs.peek().copied()
  };
  let mut start = 0;
  let mut paragraphs = Vec::new();
  for units in units.split(|unit| *unit == 0x000d) {
    while paragraph_runs
      .peek()
      .is_some_and(|(limit, _)| *limit <= start)
    {
      paragraph_runs.next();
    }
    let paragraph_style = paragraph_runs.peek().map(|(_, run)| *run);
    let saved_paragraph = saved_paragraphs.and_then(|body| body.paragraph.get(paragraphs.len()));
    let level = paragraph_style.map_or(0, |run| run.indent_level);
    let mut format = a::ParagraphProperties::default();
    let mut bullet = BulletStyle::default();
    // PowerPoint's binary master styles use a 12 pt kerning threshold.
    let mut run_format = a::RunProperties {
      kerning: Some(1200),
      ..Default::default()
    };
    let mut paint = CharacterPaint::default();
    for inherited in context.text_levels(master_type, level) {
      bullet.inherit(&inherited.paragraph);
      paint.inherit(&inherited.character, context);
      apply_paragraph(&mut format, &inherited.paragraph);
      apply_characters(
        &mut run_format,
        &inherited.character,
        context,
        CharacterSource::Master,
      );
    }
    if table_cell && master_type == PptTextType::Body {
      run_format.font_size = run_format.font_size.map(table_body_size);
    }
    if let Some(ruler) = ruler {
      if let Some(level) = ruler.levels.get(usize::from(level)) {
        apply_margins(&mut format, level.left_margin, level.indent);
      }
      apply_tabs(
        &mut format,
        ruler.default_tab_size,
        ruler.tab_stops.as_deref(),
      );
    }
    if let Some(style) = paragraph_style {
      bullet.inherit(&style.properties);
      apply_paragraph(&mut format, &style.properties);
    }
    let group = character_at(start).map_or(0, |(_, _, group)| group);
    if let Some(master) = context.master_bullet(master_type, level) {
      bullet.inherit_extended(master);
    }
    if let Some(run) = style9.and_then(|s| s.runs.get(group)) {
      bullet.inherit_extended(run.paragraph);
    }
    bullet.apply(&mut format, context);
    // The binary ruler has one pair of offsets per level. A matched
    // Metro text body retains independent margins and hanging indents
    // for paragraphs sharing that level, even beyond the left inset.
    if let Some(saved) = saved_paragraph.and_then(|p| p.paragraph_properties.as_deref()) {
      format.left_margin = saved.left_margin.or(format.left_margin);
      format.indent = saved.indent.or(format.indent);
    }
    let mut paragraph = TextParagraph {
      level: Some(level.min(8) as u8),
      paragraph_properties: Some(Box::new(format)),
      ..TextParagraph::default()
    };
    let end = start + units.len();
    let mut position = start;
    // A trailing soft break leaves an empty line. Its metrics come from
    // the paragraph mark, which can have a different font than the break.
    let blank_last_line = units.is_empty() || units.last() == Some(&0x000b);
    while position < end || blank_last_line {
      let run = character_at(position);
      let mut stop = run.map_or(end, |(limit, _, _)| limit.min(end));
      let mut format = run_format.clone();
      while languages.next_if(|(limit, _)| *limit <= position).is_some() {}
      let language = languages.peek().map_or(defaults, |&(limit, language)| {
        stop = stop.min(limit);
        language
      });
      format.alternative_language = language.alternate.map(str::to_owned);
      while saved_runs
        .next_if(|(limit, _)| *limit <= position)
        .is_some()
      {}
      if let Some(&(limit, Some(saved))) = saved_runs.peek() {
        stop = stop.min(limit);
        format.kerning = saved.kerning.or(format.kerning);
        format.spacing = saved.spacing;
        format.language.clone_from(&saved.language);
        if saved.alternative_language.is_some() {
          format
            .alternative_language
            .clone_from(&saved.alternative_language);
        }
      }
      let mut paint = paint;
      if let Some((_, run, _)) = run {
        apply_characters(&mut format, run, context, CharacterSource::Run);
        paint.inherit(run, context);
      }
      // Older presentations can omit the East Asian slot entirely.
      // PowerPoint materializes it from the alternate language even on
      // Latin runs, where it supplies the underline metrics.
      if format.east_asian_font.is_none() {
        let script = format
          .alternative_language
          .as_deref()
          .and_then(crate::localization::drawingml_theme_script);
        let face = match script.as_deref() {
          Some("Hans") => Some("SimSun"),
          Some("Jpan") => Some("MS PGothic"),
          _ => None,
        };
        format.east_asian_font = face.map(|name| a::EastAsianFont {
          typeface: Some(name.into()),
          ..Default::default()
        });
      }
      if position == end {
        paragraph.end_paragraph_run_properties = Some(Box::new(a::EndParagraphRunProperties {
          font_size: format.font_size,
          latin_font: format.latin_font,
          east_asian_font: format.east_asian_font,
          ..Default::default()
        }));
        break;
      }
      paint.apply(&mut format, context, background);
      while links.next_if(|link| link.end <= position).is_some() {}
      let url = links.peek().and_then(|link| {
        if position < link.begin {
          stop = stop.min(link.begin);
          None
        } else {
          stop = stop.min(link.end);
          format.hyperlink_on_click = Some(Box::default());
          link.url
        }
      });
      while fields.next_if(|(at, _)| *at < position).is_some() {}
      if let Some((_, kind)) = fields.next_if(|(at, _)| *at == position) {
        // MS-PPT §2.9.50 uses lid, then altLid, for the format index.
        if kind.starts_with("datetime") && format.language.is_none() {
          format.language = language.primary.or(language.alternate).map(str::to_owned);
        }
        paragraph.runs.push(TextRun {
          kind: TextRunKind::Field,
          field_type: Some(kind),
          hyperlink_url: url.map(str::to_owned),
          text: String::from_utf16_lossy(&units[position - start..position - start + 1]),
          run_properties: Some(Box::new(format)),
          ..Default::default()
        });
        position += 1;
        continue;
      }
      let stop = fields.peek().map_or(stop, |(at, _)| stop.min(*at));
      let text = String::from_utf16_lossy(&units[position - start..stop - start]);
      let ansi = if text.is_ascii() {
        None
      } else {
        paint.ansi_face(&format, context)
      };
      for (index, line) in text.split('\u{b}').enumerate() {
        if index != 0 {
          paragraph.runs.push(TextRun {
            kind: TextRunKind::Break,
            // A blank line takes its font metrics from the soft break.
            run_properties: Some(Box::new(format.clone())),
            ..TextRun::default()
          });
        }
        if !line.is_empty() {
          push_text_line(&mut paragraph.runs, line, &format, ansi.as_ref(), url);
        }
      }
      position = stop;
    }
    // The mark also contributes to the last line's descent when it is
    // nonempty. Keep the live character style for an empty last line.
    if paragraph.end_paragraph_run_properties.is_none() {
      paragraph.end_paragraph_run_properties = saved_paragraph
        .and_then(|saved| saved.end_paragraph_run_properties.as_ref())
        .filter(|mark| super::metro::has_explicit_face(mark))
        .cloned();
    }
    // A separate TextCFException can cover just the paragraph mark.
    // Its font slot inherits from the master, not the last visible run.
    // The compatible line uses that face at the visible text size.
    let separate_mark =
      !blank_last_line && character_at(end - 1).is_some_and(|(limit, _, _)| limit == end);
    let shifted = paragraph
      .runs
      .last()
      .and_then(|run| run.run_properties.as_deref()?.baseline)
      .is_some_and(|value| value.as_drawingml_percent() != 0);
    if (separate_mark || shifted)
      && let Some((_, mark, _)) = character_at(end)
    {
      apply_characters(&mut run_format, mark, context, CharacterSource::Run);
      if separate_mark && paragraph.end_paragraph_run_properties.is_none() {
        paragraph.end_paragraph_run_properties = Some(Box::new(a::EndParagraphRunProperties {
          latin_font: run_format.latin_font,
          east_asian_font: run_format.east_asian_font,
          bold: run_format.bold,
          italic: run_format.italic,
          ..Default::default()
        }));
      }
      if shifted {
        paragraph
          .end_paragraph_run_properties
          .get_or_insert_default()
          .baseline = run_format.baseline;
      }
    }
    start = end + 1;
    paragraphs.push(paragraph);
  }
  let inset = |id| number(properties, id).map(|value| Coordinate32Value::Emu(value as i32));
  // MS-ODRAW cdirFont. Odd quarters use East Asian vertical layout.
  // Only the authored vertical flip turns text. Cancel the additional
  // half turn introduced by mapping an inverted preset to DrawingML.
  let direction = number(properties, 0x0089)
    .filter(|&v| v <= 3)
    .unwrap_or_default();
  let body_properties = a::BodyProperties {
    vertical: (direction & 1 != 0).then_some(a::TextVerticalValues::EastAsianVetical),
    rotation: ((direction & 2 != 0) ^ invert_preset).then_some(10_800_000),
    left_inset: inset(0x0081),
    top_inset: inset(0x0082),
    right_inset: inset(0x0083),
    bottom_inset: inset(0x0084),
    anchor_center: number(properties, 0x0087).map(|v| matches!(v, 3..=5 | 8..=9).into()),
    wrap: number(properties, 0x0085).map(|value| {
      if value == 2 {
        a::TextWrappingValues::None
      } else {
        a::TextWrappingValues::Square
      }
    }),
    anchor: number(properties, 0x0087).map(|mode| match mode % 3 {
      1 => a::TextAnchoringTypeValues::Center,
      2 => a::TextAnchoringTypeValues::Bottom,
      _ => a::TextAnchoringTypeValues::Top,
    }),
    ..a::BodyProperties::default()
  };
  Some(TextBody {
    has_body_properties: true,
    has_noninherited_body_properties: true,
    display_properties: TextBodyDisplayProperties::from_body_properties(&body_properties),
    body_properties: Some(Box::new(body_properties)),
    paragraphs,
    ..TextBody::default()
  })
}

// MS-PPT TextPFException stores the presence of each bullet override
// separately from its value. A paragraph can re-enable a master bullet
// while retaining its character, or turn off only its explicit font.
#[derive(Default)]
struct BulletStyle {
  flags: u16,
  character: Option<u16>,
  font: Option<u16>,
  size: Option<i16>,
  color: Option<u32>,
  picture: Option<u16>,
  auto_numbered: bool,
  numbering: Option<TextAutoNumberScheme>,
}

impl BulletStyle {
  fn inherit(&mut self, properties: &TextParagraphException) {
    if let Some(flags) = properties.bullet_flags {
      let mask = properties.mask as u16 & 15;
      self.flags = (self.flags & !mask) | (flags & mask);
    }
    self.character = properties.bullet_character.or(self.character);
    self.font = properties.bullet_font_ref.or(self.font);
    self.size = properties.bullet_size.or(self.size);
    self.color = properties.bullet_color.or(self.color);
  }

  // TextPFException9 carries the marker, its enable bit and the numbering
  // scheme independently. A local 0xffff cancels an inherited picture.
  fn inherit_extended(&mut self, properties: TextParagraphException9) {
    self.picture = properties.bullet_blip_ref.or(self.picture);
    if let Some(enabled) = properties.bullet_has_auto_number {
      self.auto_numbered = enabled == 1;
    }
    self.numbering = properties.auto_number_scheme.or(self.numbering);
  }

  fn auto_number(&self) -> Option<a::AutoNumberedBullet> {
    if !self.auto_numbered {
      return None;
    }
    // PP9 permits the flag without a scheme. PowerPoint starts such
    // lists at 1 with Arabic numerals followed by a period.
    let number = self.numbering.unwrap_or(TextAutoNumberScheme {
      scheme: 3,
      start_number: 1,
    });
    Some(a::AutoNumberedBullet {
      r#type: number_scheme(number.scheme)?,
      start_at: Some(i32::from(number.start_number.max(1))),
    })
  }

  fn apply(self, format: &mut a::ParagraphProperties, context: &SlideContext<'_>) {
    use a::ParagraphPropertiesChoice2 as Size;
    use a::ParagraphPropertiesChoice4 as Bullet;
    if self.flags & 1 == 0 {
      format.paragraph_properties_choice4 = Some(Bullet::NoBullet);
      return;
    }
    let font = self
      .font
      .filter(|_| self.flags & 2 != 0)
      .and_then(|index| context.fonts.get(&index));
    format.paragraph_properties_choice4 = Some(
      if let Some(id) = self.picture.and_then(|index| context.bullet_picture(index)) {
        Bullet::PictureBullet(Box::new(a::PictureBullet {
          blip: Box::new(a::Blip {
            embed: Some(id),
            ..Default::default()
          }),
        }))
      } else if let Some(number) = self.auto_number() {
        Bullet::AutoNumberedBullet(number)
      } else {
        let character = self
          .character
          .and_then(|c| char::from_u32(u32::from(c)))
          .filter(|c| *c != '\0')
          .unwrap_or('•');
        Bullet::CharacterBullet(a::CharacterBullet {
          // MS-PPT FontEntityAtom.charSet = SYMBOL_CHARSET. Even an
          // uninstalled typeface can carry a single-byte symbol selector.
          char: if font.is_some_and(|font| font.character_set == SYMBOL_CHARSET) {
            symbol_transport_character(character)
          } else {
            character
          }
          .to_string(),
        })
      },
    );
    if let Some(font) = font {
      format.paragraph_properties_choice3 =
        Some(a::ParagraphPropertiesChoice3::BulletFont(a::BulletFont {
          typeface: Some(font.family.clone()),
          character_set: Some(font.character_set as i8),
          ..Default::default()
        }));
    }
    if self.flags & 4 != 0
      && let Some(color) = self.color.and_then(|value| context.text_color(value))
    {
      format.paragraph_properties_choice1 = Some(a::ParagraphPropertiesChoice::BulletColor(
        Box::new(a::BulletColor {
          bullet_color_choice: Some(a::BulletColorChoice::RgbColorModelHex(Box::new(
            a::RgbColorModelHex {
              val: rgb_string(color),
              ..Default::default()
            },
          ))),
        }),
      ));
    }
    if self.flags & 8 != 0
      && let Some(size) = self.size.filter(|&v| v != 0)
    {
      format.paragraph_properties_choice2 = Some(if size < 0 {
        Size::BulletSizePoints(a::BulletSizePoints {
          val: -i32::from(size) * 100,
        })
      } else {
        Size::BulletSizePercentage(a::BulletSizePercentage {
          val: ooxmlsdk::simple_type::TextBulletSizeValue::Decimal(i32::from(size) * 1000),
        })
      });
    }
  }
}

fn apply_margins(format: &mut a::ParagraphProperties, margin: Option<i16>, indent: Option<i16>) {
  if margin.is_none() && indent.is_none() {
    return;
  }
  // Ruler levels and TextPFException both measure from the left edge.
  // DrawingML measures the first line relative to the body margin.
  let to_emu = |v: i16| master_to_emu(i64::from(v)) as i32;
  let left = format.left_margin.unwrap_or(0);
  let first = indent
    .map(to_emu)
    .unwrap_or_else(|| left + format.indent.unwrap_or(0));
  let margin = margin.map(to_emu).unwrap_or(left);
  format.left_margin = Some(margin);
  format.indent = Some(first - margin);
}

fn apply_tabs(
  format: &mut a::ParagraphProperties,
  default_size: Option<u16>,
  stops: Option<&[TextTabStop]>,
) {
  use a::TextTabAlignmentValues as Alignment;
  let position = |v: i16| Coordinate32Value::Emu(master_to_emu(i64::from(v)) as i32);
  // MS-PPT TabSize is signed, in units of 1/576 inch.
  if let Some(size) = default_size
    .map(|size| size as i16)
    .filter(|size| *size > 0)
  {
    format.default_tab_size = Some(position(size));
  }
  if let Some(stops) = stops {
    format.tab_stop_list = Some(a::TabStopList {
      tab_stop: stops
        .iter()
        .map(|stop| a::TabStop {
          position: Some(position(stop.position)),
          alignment: Some(match stop.kind {
            1 => Alignment::Center,
            2 => Alignment::Right,
            3 => Alignment::Decimal,
            _ => Alignment::Left,
          }),
        })
        .collect(),
    });
  }
}

fn apply_paragraph(format: &mut a::ParagraphProperties, properties: &TextParagraphException) {
  use a::TextAlignmentTypeValues as Alignment;
  use a::TextFontAlignmentValues as FontAlignment;
  if let Some(value) = properties.font_alignment {
    format.font_alignment = Some(match value {
      1 => FontAlignment::Top,
      2 => FontAlignment::Center,
      3 => FontAlignment::Bottom,
      _ => FontAlignment::Baseline,
    });
  }
  // MS-PPT PFWrapFlags. PFMasks.overflow owns only the hanging
  // punctuation bit, independently of the two other wrapping flags.
  if properties.mask & 0x0008_0000 != 0
    && let Some(flags) = properties.wrap_flags
  {
    format.height = Some((flags & 4 != 0).into());
  }
  if let Some(value) = properties.text_alignment {
    format.alignment = Some(match value {
      1 => Alignment::Center,
      2 => Alignment::Right,
      3 => Alignment::Justified,
      4 => Alignment::Distributed,
      5 => Alignment::ThaiDistributed,
      6 => Alignment::JustifiedLow,
      _ => Alignment::Left,
    });
  }
  apply_margins(format, properties.left_margin, properties.indent);
  apply_tabs(
    format,
    properties.default_tab_size,
    properties.tab_stops.as_deref(),
  );
  // MS-PPT 2.2.20 ParaSpacing. Negative values are absolute distances
  // in 1/576 inch. Nonnegative values are percentages of one line.
  let percent = |value: i16| a::SpacingPercent {
    val: DrawingmlPercentageValue::Decimal(i32::from(value) * 1000),
  };
  let points = |value: i16| a::SpacingPoints {
    val: (-i32::from(value) * 100 + 4) / 8,
  };
  if let Some(value) = properties.line_spacing {
    format.line_spacing = Some(Box::new(a::LineSpacing {
      line_spacing_choice: Some(if value < 0 {
        a::LineSpacingChoice::SpacingPoints(points(value))
      } else {
        a::LineSpacingChoice::SpacingPercent(percent(value))
      }),
    }));
  }
  if let Some(value) = properties.space_before {
    format.space_before = Some(Box::new(a::SpaceBefore {
      space_before_choice: Some(if value < 0 {
        a::SpaceBeforeChoice::SpacingPoints(points(value))
      } else {
        a::SpaceBeforeChoice::SpacingPercent(percent(value))
      }),
    }));
  }
  if let Some(value) = properties.space_after {
    format.space_after = Some(Box::new(a::SpaceAfter {
      space_after_choice: Some(if value < 0 {
        a::SpaceAfterChoice::SpacingPoints(points(value))
      } else {
        a::SpaceAfterChoice::SpacingPercent(percent(value))
      }),
    }));
  }
  if let Some(direction) = properties.text_direction {
    format.right_to_left = Some((direction != 0).into());
  }
}

#[derive(Clone, Copy)]
enum CharacterSource {
  Master,
  Run,
}

impl CharacterSource {
  // PowerPoint treats bold and italic in StyleTextPropAtom as toggles
  // against the master. The mask alone flips them. Underline, like the
  // master style itself, uses the actual FontStyle value.
  fn emphasis(
    self,
    inherited: Option<ooxmlsdk::simple_type::BooleanValue>,
    value: bool,
  ) -> ooxmlsdk::simple_type::BooleanValue {
    match self {
      Self::Master => value,
      Self::Run => !inherited.is_some_and(|value| value.as_bool()),
    }
    .into()
  }
}

fn apply_characters(
  format: &mut a::RunProperties,
  properties: &TextCharacterException,
  context: &SlideContext<'_>,
  source: CharacterSource,
) {
  if let Some(size) = properties.font_size.filter(|size| *size > 0) {
    format.font_size = Some(i32::from(size) * 100);
  }
  // MS-PPT TextCFException.position is a signed percent of the font height.
  if let Some(position) = properties.position.filter(|p| (-100..=100).contains(p)) {
    format.baseline = Some(DrawingmlPercentageValue::Decimal(
      i32::from(position) * 1000,
    ));
  }
  if let Some(font) = properties
    .font_ref
    .and_then(|index| context.fonts.get(&index))
  {
    format.latin_font = Some(latin_face(Some(font)));
  }
  if let Some(font) = properties
    .old_east_asian_font_ref
    .and_then(|index| context.fonts.get(&index))
  {
    format.east_asian_font = Some(a::EastAsianFont {
      typeface: Some(font.family.clone()),
      character_set: Some(font.character_set as i8),
      ..Default::default()
    });
  }
  // TextCFException.symbolFontRef applies to the F000–F0FF selectors
  // within a run. Preserve the Latin face for the surrounding text.
  if let Some(font) = properties
    .symbol_font_ref
    .and_then(|index| context.fonts.get(&index))
  {
    format.symbol_font = Some(a::SymbolFont {
      typeface: Some(font.family.clone()),
      character_set: Some(font.character_set as i8),
      ..Default::default()
    });
  }
  if let Some(style) = properties.font_style {
    if properties.mask & 1 != 0 {
      format.bold = Some(source.emphasis(format.bold, style & 1 != 0));
    }
    if properties.mask & 2 != 0 {
      format.italic = Some(source.emphasis(format.italic, style & 2 != 0));
    }
    if properties.mask & 4 != 0 {
      format.underline = Some(if style & 4 != 0 {
        a::TextUnderlineValues::Single
      } else {
        a::TextUnderlineValues::None
      });
    }
  }
}

// An explicitly empty FontEntityAtom selects PowerPoint's default
// Latin face even when a different font was inherited.
fn latin_face(font: Option<&PresentationFont>) -> a::LatinFont {
  a::LatinFont {
    typeface: Some(
      font
        .map(|f| f.family.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Arial")
        .to_owned(),
    ),
    character_set: font.map(|f| f.character_set as i8),
    ..Default::default()
  }
}

// TextCFException.ansiFontRef selects a separate set of characters.
// PowerPoint's legacy set is narrower than Windows-1252 in Latin-1
// and includes additional punctuation such as U+201B and U+2027.
fn uses_ansi_face(ch: char) -> bool {
  matches!(ch as u32,
    0xa0..=0xa6 | 0xa9..=0xaf | 0xb2..=0xb3 | 0xb5 | 0xb7..=0xc1 |
    0xc4..=0xc9 | 0xcb | 0xcd..=0xcf | 0xd1 | 0xd3 | 0xd6 | 0xd8..=0xdc |
    0xdf..=0xe1 | 0xe4..=0xe9 | 0xeb..=0xef | 0xf1 | 0xf3 | 0xf6 | 0xf8..=0xfc | 0xff |
    0x152..=0x153 | 0x160..=0x161 | 0x178 | 0x192 | 0x2c6 | 0x2dc |
    0x2013..=0x2014 | 0x2018..=0x201e | 0x2020..=0x2022 | 0x2026..=0x2027 |
    0x2030 | 0x2038..=0x203a | 0x20ac | 0x2122)
}

// Split only after resolving the UTF-16 field and hyperlink ranges.
fn push_text_line(
  runs: &mut Vec<TextRun>,
  line: &str,
  format: &a::RunProperties,
  ansi: Option<&a::LatinFont>,
  url: Option<&str>,
) {
  #[derive(Clone, Copy, PartialEq)]
  enum Portion {
    Base,
    Ansi,
    RtlMark,
  }
  let mut push = |part: &str, portion: Portion| {
    let mut properties = Box::new(format.clone());
    match portion {
      Portion::Base => {}
      Portion::Ansi => properties.latin_font = ansi.cloned(),
      // PowerPoint gives an RLM its own Arabic portion even after a Latin
      // title. It has no ink, but its complex-script descent fits the line.
      Portion::RtlMark => properties.language = Some("ar-SA".into()),
    }
    // TextBytesAtom can retain the low byte of a symbol.
    let symbol = properties
      .latin_font
      .as_ref()
      .and_then(|font| font.character_set)
      == Some(SYMBOL_CHARSET as i8);
    runs.push(TextRun {
      text: if symbol {
        part.chars().map(symbol_transport_character).collect()
      } else {
        part.to_owned()
      },
      kind: if url.is_some() {
        TextRunKind::Field
      } else {
        TextRunKind::Run
      },
      hyperlink_url: url.map(str::to_owned),
      run_properties: Some(properties),
      ..Default::default()
    });
  };
  if ansi.is_none() && !line.contains('\u{200f}') {
    return push(line, Portion::Base);
  }
  let mut start = 0;
  let mut selected = Portion::Base;
  for at in icu_segmenter::GraphemeClusterSegmenter::new().segment_str(line) {
    let Some(ch) = line[at..].chars().next() else {
      break;
    };
    let next = match ch {
      '\u{200f}' => Portion::RtlMark,
      _ if ansi.is_some() && uses_ansi_face(ch) => Portion::Ansi,
      _ => Portion::Base,
    };
    if selected != next {
      if start < at {
        push(&line[start..at], selected);
      }
      start = at;
      selected = next;
    }
  }
  push(&line[start..], selected);
}

#[derive(Clone, Copy, Default)]
struct CharacterPaint {
  ansi_font: Option<u16>,
  color: Option<u32>,
  shadow: bool,
}

impl CharacterPaint {
  fn ansi_face(
    self,
    format: &a::RunProperties,
    context: &SlideContext<'_>,
  ) -> Option<a::LatinFont> {
    let latin = format.latin_font.as_ref();
    let charset = latin.and_then(|f| f.character_set);
    if charset == Some(SYMBOL_CHARSET as i8) {
      return None;
    }
    let ansi = self.ansi_font.and_then(|index| context.fonts.get(&index));
    let family = latin.and_then(|f| f.typeface.as_deref());
    // DEFAULT_CHARSET leaves the ANSI slot at its default unless the
    // regular and old East Asian slots designate the same face.
    if ansi.is_none()
      && (charset != Some(1)
        || family
          == format
            .east_asian_font
            .as_ref()
            .and_then(|f| f.typeface.as_deref()))
    {
      return None;
    }
    let face = latin_face(ansi);
    (family != face.typeface.as_deref()).then_some(face)
  }

  fn inherit(&mut self, properties: &TextCharacterException, context: &SlideContext<'_>) {
    self.ansi_font = properties.ansi_font_ref.or(self.ansi_font);
    self.color = properties
      .color
      .and_then(|color| context.text_color(color))
      .or(self.color);
    if properties.mask & 0x10 != 0 {
      self.shadow = properties.font_style.is_some_and(|style| style & 0x10 != 0);
    }
  }

  fn apply(self, format: &mut a::RunProperties, context: &SlideContext<'_>, background: u32) {
    if let Some(value) = self.color {
      format.run_properties_choice1 =
        Some(a::RunPropertiesChoice::SolidFill(Box::new(a::SolidFill {
          solid_fill_choice: Some(a::SolidFillChoice::RgbColorModelHex(Box::new(
            a::RgbColorModelHex {
              val: rgb_string(value),
              ..a::RgbColorModelHex::default()
            },
          ))),
          ..a::SolidFill::default()
        })));
    }
    if self.shadow {
      let text = self.color.unwrap_or(context.colors[1]);
      format.run_properties_choice2 = Some(character_shadow(text, background, context.colors[2]));
    }
  }
}

fn character_shadow(text: u32, background: u32, shadow: u32) -> a::RunPropertiesChoice2 {
  use ooxmlsdk::simple_type::CoordinateValue;
  // PowerPoint converts CFStyle.shadow to a 3 pt offset and blur. It
  // chooses contrast from the high nibbles of the shape's solid fill
  // before compositing, falling back to the page for an unfilled frame.
  let color = match (background & 0xf0f0f0, text & 0xf0f0f0) {
    (0, 0xf0f0f0) => shadow,
    (0, _) => 0xffffff,
    (0xf0f0f0, _) => 0xc0c0c0,
    (_, 0) => 0xffffff,
    _ => 0,
  };
  a::RunPropertiesChoice2::EffectList(Box::new(a::EffectList {
    outer_shadow: Some(Box::new(a::OuterShadow {
      distance: Some(CoordinateValue::Emu(38_100)),
      blur_radius: Some(CoordinateValue::Emu(38_100)),
      direction: Some(2_700_000),
      alignment: Some(a::RectangleAlignmentValues::TopLeft),
      outer_shadow_choice: Some(a::OuterShadowChoice::RgbColorModelHex(Box::new(
        a::RgbColorModelHex {
          val: rgb_string(color),
          ..Default::default()
        },
      ))),
      ..Default::default()
    })),
    ..Default::default()
  }))
}

// MS-PPT §2.13.28 orders schemes differently from DrawingML. Keep the
// native identity and let the presentation counter format each level.
fn number_scheme(index: u16) -> Option<a::TextAutoNumberSchemeValues> {
  use a::TextAutoNumberSchemeValues as S;
  const SCHEMES: [S; 41] = [
    S::AlphaLowerCharacterPeriod,
    S::AlphaUpperCharacterPeriod,
    S::ArabicParenR,
    S::ArabicPeriod,
    S::RomanLowerCharacterParenBoth,
    S::RomanLowerCharacterParenR,
    S::RomanLowerCharacterPeriod,
    S::RomanUpperCharacterPeriod,
    S::AlphaLowerCharacterParenBoth,
    S::AlphaLowerCharacterParenR,
    S::AlphaUpperCharacterParenBoth,
    S::AlphaUpperCharacterParenR,
    S::ArabicParenBoth,
    S::ArabicPlain,
    S::RomanUpperCharacterParenBoth,
    S::RomanUpperCharacterParenR,
    S::EastAsianSimplifiedChinesePlain,
    S::EastAsianSimplifiedChinesePeriod,
    S::CircleNumberDoubleBytePlain,
    S::CircleNumberWingdingsWhitePlain,
    S::CircleNumberWingdingsBlackPlain,
    S::EastAsianTraditionalChinesePlain,
    S::EastAsianTraditionalChinesePeriod,
    S::Arabic1Minus,
    S::Arabic2Minus,
    S::Hebrew2Minus,
    S::EastAsianJapaneseKoreanPlain,
    S::EastAsianJapaneseKoreanPeriod,
    S::ArabicDoubleBytePlain,
    S::ArabicDoubleBytePeriod,
    S::ThaiAlphaPeriod,
    S::ThaiAlphaParenthesisRight,
    S::ThaiAlphaParenthesisBoth,
    S::ThaiNumberPeriod,
    S::ThaiNumberParenthesisRight,
    S::ThaiNumberParenthesisBoth,
    S::HindiAlphaPeriod,
    S::HindiNumPeriod,
    S::EastAsianJapaneseDoubleBytePeriod,
    S::HindiNumberParenthesisRight,
    S::HindiAlpha1Period,
  ];
  SCHEMES.get(usize::from(index)).copied()
}

#[cfg(test)]
mod tests {
  use super::CharacterSource;

  #[test]
  fn extended_bullets_preserve_independent_scheme_and_enable_overrides() {
    use super::{BulletStyle, TextAutoNumberScheme, TextParagraphException9, a};
    use a::TextAutoNumberSchemeValues as Scheme;
    let local = TextParagraphException9 {
      mask: 0x0280_0000,
      bullet_blip_ref: Some(u16::MAX),
      bullet_has_auto_number: Some(1),
      auto_number_scheme: None,
    };
    let mut style = BulletStyle::default();
    style.inherit_extended(local);
    let number = style.auto_number().unwrap();
    assert_eq!(
      (number.r#type, number.start_at),
      (Scheme::ArabicPeriod, Some(1))
    );
    style.inherit_extended(TextParagraphException9 {
      mask: 0x0380_0000,
      bullet_blip_ref: Some(0),
      bullet_has_auto_number: Some(0),
      auto_number_scheme: Some(TextAutoNumberScheme {
        scheme: 7,
        start_number: 4,
      }),
    });
    assert!(style.auto_number().is_none());
    style.inherit_extended(local);
    assert_eq!(style.picture, Some(u16::MAX));
    let number = style.auto_number().unwrap();
    assert_eq!(
      (number.r#type, number.start_at),
      (Scheme::RomanUpperCharacterPeriod, Some(4))
    );
  }

  #[test]
  fn style9_run_group_skips_unused_entries_and_wraps() {
    use super::style9_group;
    assert_eq!(style9_group(0, None), 0);
    assert_eq!(style9_group(0, Some(0x0c01)), 3);
    assert_eq!(style9_group(3, Some(0x0c02)), 3);
    assert_eq!(style9_group(15, None), 16);
    assert_eq!(style9_group(16, Some(0x0400)), 17);
  }

  #[test]
  fn table_cells_step_down_the_inherited_body_size() {
    for (master, cell) in [
      (5, 5),
      (6, 5),
      (11, 10),
      (12, 10),
      (23, 21),
      (24, 20),
      (32, 28),
      (53, 49),
      (54, 48),
      (59, 52),
      (60, 54),
      (78, 72),
      (79, 72),
      (80, 72),
      (86, 77),
      (88, 80),
      (94, 85),
      (96, 88),
      (102, 94),
      (103, 94),
      (144, 131),
    ] {
      assert_eq!(super::table_body_size(master * 100), cell * 100);
    }
  }

  #[test]
  fn legacy_ansi_font_preserves_graphemes_and_link_ranges() {
    use super::{a, latin_face, push_text_line};
    let mut runs = Vec::new();
    let format = a::RunProperties {
      latin_font: Some(a::LatinFont {
        typeface: Some("Times".into()),
        ..Default::default()
      }),
      ..Default::default()
    };
    let url = Some("https://example.org/");
    let ansi = latin_face(None);
    push_text_line(&mut runs, "A–é\u{301}Ω×", &format, Some(&ansi), url);
    assert_eq!(
      runs.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
      ["A", "–é\u{301}", "Ω×"]
    );
    assert!(runs.iter().all(|r| r.hyperlink_url.as_deref() == url));
    let faces = runs
      .iter()
      .map(|r| {
        r.run_properties
          .as_ref()?
          .latin_font
          .as_ref()?
          .typeface
          .as_deref()
      })
      .collect::<Vec<_>>();
    assert_eq!(faces, [Some("Times"), Some("Arial"), Some("Times")]);
    runs.clear();
    push_text_line(&mut runs, "A\u{200f}B", &format, None, url);
    assert_eq!(
      runs
        .iter()
        .map(|r| r.run_properties.as_ref()?.language.as_deref())
        .collect::<Vec<_>>(),
      [None, Some("ar-SA"), None]
    );
    assert!(runs.iter().all(|r| r.hyperlink_url.as_deref() == url));
  }

  #[test]
  fn run_emphasis_toggles_the_master_independently_of_the_stored_bit() {
    for value in [false, true] {
      let master = CharacterSource::Master.emphasis(None, value);
      assert_eq!(master.as_bool(), value);
      for bit in [false, true] {
        assert_eq!(
          CharacterSource::Run.emphasis(Some(master), bit).as_bool(),
          !value
        );
      }
    }
  }
}
