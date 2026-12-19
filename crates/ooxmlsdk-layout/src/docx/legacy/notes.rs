use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap};

use olecfsdk::doc::{
  DocContentTree, DocCp, DocNoteKind, DocNoteRef, DocNotes, DocSectionRef, DocumentProperties,
  EndnotePlacement, FieldDocumentPart, FootnotePlacement, KnownSprm, NoteNumbering,
  NoteNumberingRestart, SprmKind, SprmOperand,
};

use super::{Block, DocxDocument, InlineItem, StoryImporter, TextStyle, numbering, w};
use crate::Result;
use crate::docx::model::{NoteNumberingSpec, NoteReferenceKind, NoteReferenceMark};
use crate::docx::{self, NoteKind, NoteLabel, automatic_escapement};

pub(super) fn separator_mark(style: &TextStyle, continuation: bool) -> InlineItem {
  InlineItem::NoteSeparatorMark(docx::model::NoteSeparatorMark {
    continuation,
    style: style.clone(),
  })
}

// Absent PlcfHdd separators are Word special paragraphs in Normal (istd 0).
// Their line box and rule come from the same font metrics as authored marks.
fn default_separator(importer: &StoryImporter<'_>, continuation: bool) -> Block {
  let mut style = importer.default_style.clone();
  let mut format = super::ParagraphFormat::default();
  if let Ok(normal) = importer.file.style_properties(0) {
    super::apply_character_base_properties(
      &importer.fonts,
      &mut style,
      &normal.character_properties,
    );
    super::apply_paragraph_properties(
      &mut format,
      &normal.paragraph_properties,
      importer.decimal_tab_symbols,
      importer.justification,
    );
  }
  let mut paragraph = docx::text_paragraph(vec![separator_mark(&style, continuation)], style);
  *paragraph.format = format;
  Block::paragraph(paragraph)
}

pub(super) struct Notes<'a> {
  footnotes: DocNotes<'a>,
  endnotes: DocNotes<'a>,
  has_custom: bool,
  fonts: OnceCell<automatic_escapement::Fonts>,
}

#[derive(Default)]
pub(super) struct References {
  pub footnotes: Vec<i64>,
  pub endnotes: Vec<i64>,
}

// An FRD's nAuto value distinguishes automatic and custom marks. The
// reference PLC index identifies the story even if numbering restarts.
fn id(note: DocNoteRef<'_>) -> i64 {
  note.index() as i64 + 1
}

impl References {
  pub(super) fn push(&mut self, note: DocNoteRef<'_>) {
    match note.kind() {
      DocNoteKind::Footnote => self.footnotes.push(id(note)),
      DocNoteKind::Endnote => self.endnotes.push(id(note)),
    }
  }
}

fn name(kind: DocNoteKind) -> &'static str {
  match kind {
    DocNoteKind::Footnote => "footnote",
    DocNoteKind::Endnote => "endnote",
  }
}

impl<'a> Notes<'a> {
  pub(super) fn new(tree: &DocContentTree<'a>) -> Result<Self> {
    let footnotes = tree.footnotes()?;
    let endnotes = tree.endnotes()?;
    let has_custom = footnotes
      .notes()
      .iter()
      .chain(endnotes.notes())
      .any(|note| !note.is_automatically_numbered());
    Ok(Self {
      footnotes,
      endnotes,
      has_custom,
      fonts: OnceCell::new(),
    })
  }

  pub(super) fn reference(&self, position: u32, character: char) -> Option<DocNoteRef<'a>> {
    if character != '\u{2}' && !self.has_custom {
      return None;
    }
    let cp = DocCp::new(position);
    self
      .footnotes
      .note_at_reference_cp(cp)
      .or_else(|| self.endnotes.note_at_reference_cp(cp))
  }

  pub(super) fn body_mark(&self, part: FieldDocumentPart, style: &TextStyle) -> Option<InlineItem> {
    let kind = match part {
      FieldDocumentPart::Footnote => NoteReferenceKind::Footnote,
      FieldDocumentPart::Endnote => NoteReferenceKind::Endnote,
      _ => return None,
    };
    // The note story can style its own mark independently of the reference.
    let mut style = style.clone();
    self.fonts.get_or_init(Default::default).resolve(&mut style);
    Some(InlineItem::NoteReferenceMark(NoteReferenceMark {
      kind,
      style,
      style_ref_keys: Vec::new(),
    }))
  }

  pub(super) fn push_mark(
    &self,
    note: DocNoteRef<'_>,
    items: &mut Vec<InlineItem>,
    style: &TextStyle,
  ) {
    docx::push_note_reference(
      items,
      id(note),
      style,
      Some(docx::note_reference_url(name(note.kind()), id(note))),
      self.fonts.get_or_init(Default::default),
    );
  }

  pub(super) fn attach(
    &self,
    importer: &mut StoryImporter<'_>,
    document: &mut DocxDocument,
    sections: &[DocSectionRef<'_>],
    properties: Option<&DocumentProperties>,
  ) -> Result<()> {
    if self.footnotes.notes().is_empty() && self.endnotes.notes().is_empty() {
      return Ok(());
    }
    for (source, stories) in [
      (&self.footnotes, &mut document.footnote_separator_stories),
      (&self.endnotes, &mut document.endnote_separator_stories),
    ] {
      if source.notes().is_empty() {
        continue;
      }
      if stories.separator.is_empty() {
        stories.separator.push(default_separator(importer, false));
      }
      if stories.continuation_separator.is_empty() {
        stories
          .continuation_separator
          .push(default_separator(importer, true));
      }
    }
    apply_numbering(document, sections, properties);
    let language = importer.options.format_locale.as_deref();
    let foot_labels = docx::note_labels_for_sections(
      &document.sections,
      NoteKind::Footnote,
      &document.footnote_numbering,
      language,
    );
    let end_labels = docx::note_labels_for_sections(
      &document.sections,
      NoteKind::Endnote,
      &document.endnote_numbering,
      language,
    );
    docx::apply_note_reference_labels(&mut document.sections, &foot_labels, &end_labels);
    document.footnotes = stories(importer, &self.footnotes, &foot_labels)?;
    document.footnote_blocks = docx::flatten_note_blocks(&document.footnotes);
    document.endnotes = stories(importer, &self.endnotes, &end_labels)?;
    Ok(())
  }
}

fn apply_numbering(
  document: &mut DocxDocument,
  sections: &[DocSectionRef<'_>],
  properties: Option<&DocumentProperties>,
) {
  let mut foot = NoteNumberingSpec::default_for(NoteKind::Footnote);
  let mut end = NoteNumberingSpec::default_for(NoteKind::Endnote);
  let mut placement = w::FootnotePositionValues::PageBottom;
  if let Some(properties) = properties {
    let dop = &properties.word97;
    foot = numbering_spec(
      dop.base.footnote_numbering,
      dop.footnote_number_format.code(),
    );
    end = numbering_spec(dop.base.endnote_numbering, dop.endnote_number_format.code());
    placement = match dop.base.format_flags.footnote_placement {
      FootnotePlacement::BottomOfPage => w::FootnotePositionValues::PageBottom,
      FootnotePlacement::BeneathText => w::FootnotePositionValues::BeneathText,
      FootnotePlacement::EndOfSection => w::FootnotePositionValues::SectionEnd,
    };
    document.endnote_position = match dop.base.endnote_options.placement {
      EndnotePlacement::EndOfDocument => w::EndnotePositionValues::DocumentEnd,
      EndnotePlacement::EndOfSection => w::EndnotePositionValues::SectionEnd,
    };
  }
  for index in 0..document.sections.len() {
    let mut footnote = foot;
    let mut endnote = end;
    if let Some(sep) = sections
      .get(index)
      .and_then(|section| section.properties().value.as_ref())
    {
      for property in &sep.properties.properties {
        let SprmKind::Known(sprm) = property.sprm.kind() else {
          continue;
        };
        match (sprm, &property.operand) {
          (KnownSprm::SRncFtn, SprmOperand::Byte(value)) => restart(&mut footnote, *value),
          (KnownSprm::SRncEdn, SprmOperand::Byte(value)) => restart(&mut endnote, *value),
          (KnownSprm::SNFtn, SprmOperand::Word(value)) => {
            footnote.start = i32::from(u16::from_le_bytes(*value))
          }
          (KnownSprm::SNEdn, SprmOperand::Word(value)) => {
            endnote.start = i32::from(u16::from_le_bytes(*value))
          }
          (KnownSprm::SNfcFtnRef, SprmOperand::Word([code, 0])) => {
            footnote.format = numbering::number_format(*code)
          }
          (KnownSprm::SNfcEdnRef, SprmOperand::Word([code, 0])) => {
            endnote.format = numbering::number_format(*code)
          }
          _ => {}
        }
      }
    }
    document.footnote_positions.push(placement);
    document.footnote_numbering.push(footnote);
    document.endnote_numbering.push(endnote);
  }
}

fn numbering_spec(numbering: NoteNumbering, format: u8) -> NoteNumberingSpec {
  NoteNumberingSpec {
    start: i32::from(numbering.starting_number),
    format: numbering::number_format(format),
    restart: match numbering.restart {
      NoteNumberingRestart::Continuous => w::RestartNumberValues::Continuous,
      NoteNumberingRestart::EachSection => w::RestartNumberValues::EachSection,
      NoteNumberingRestart::EachPage => w::RestartNumberValues::EachPage,
    },
  }
}

fn restart(spec: &mut NoteNumberingSpec, value: u8) {
  spec.restart = match value {
    0 => w::RestartNumberValues::Continuous,
    1 => w::RestartNumberValues::EachSection,
    2 => w::RestartNumberValues::EachPage,
    _ => return,
  };
}

fn stories(
  importer: &mut StoryImporter<'_>,
  notes: &DocNotes<'_>,
  labels: &HashMap<i64, String>,
) -> Result<BTreeMap<i64, Vec<Block>>> {
  let mut stories = BTreeMap::new();
  let Some(first) = notes.notes().first() else {
    return Ok(stories);
  };
  let part = first.text().document_part();
  let tables = part.tables()?;
  let blocks = part.blocks_with_tables(&tables)?;
  importer.counters = Default::default();
  for &note in notes.notes() {
    let range = note.text().local_cp_range();
    let start = blocks
      .blocks()
      .partition_point(|block| block.local_cp_range().start < range.start);
    let remaining = &blocks.blocks()[start..];
    // Each PLC range includes the note's own paragraph mark. Only the
    // extra paragraph at the end of the whole subdocument is a guard.
    let count = remaining.partition_point(|block| block.local_cp_range().start < range.end);
    let mut story = Vec::new();
    importer.fields.clear();
    importer.import_story(&remaining[..count], &tables, None, None, &mut story)?;
    for block in &mut story {
      docx::preserve_note_text_portions_in_block(block);
    }
    let label = labels.get(&id(note)).map(|text| {
      NoteLabel::new(
        match note.kind() {
          DocNoteKind::Footnote => NoteReferenceKind::Footnote,
          DocNoteKind::Endnote => NoteReferenceKind::Endnote,
        },
        text.clone(),
        Some(docx::note_backlink_url(name(note.kind()), id(note))),
      )
    });
    docx::resolve_note_reference_marks_in_blocks(&mut story, label.as_ref());
    stories.insert(id(note), story);
  }
  Ok(stories)
}
