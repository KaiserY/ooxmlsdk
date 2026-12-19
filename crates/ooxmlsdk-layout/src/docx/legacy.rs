use std::sync::Arc;

use olecfsdk::doc::{
  AddedTabStop, Brc80, ColorRef, CompatibilityOptions80, DocBlockRef, DocDirectFormattingRef,
  DocDocumentPartRef, DocFile, DocParagraphRef, DocSectionRef, DocTables, DocTextPieceValueRef,
  DocumentProperties, Fib, FibBaseFlags, FibVersion, FieldDocumentPart, GrpPrl,
  HeaderStoryBoundary, KnownSprm, PrmPropertiesRef, Sprm, SprmKind, SprmOperand, SprmOperandSize,
  StyleKind, TypographyJustification,
};
use olecfsdk::io::{Reader, SdkRead};
use ooxmlsdk::schemas::schemas_openxmlformats_org_wordprocessingml_2006_main as w;

use crate::localization::{OfficeLocaleContext, OfficeNumberSeparators};
use crate::{LayoutError, LayoutOptions, Result, common};

use super::NumberingCounterState;
use super::model::{
  Block, BorderStyle, DiscardedSectionCarrier, DocxDocument, FieldNumberFormat, ImportedSection,
  InlineItem, KashidaLevel, LegacyTextRelief, LineBreakClear, LineHeightRule, LineNumbering,
  Paragraph, ParagraphAdjust, ParagraphFormat, RgbColor, SectionBreakKind, TabLeader, TabStop,
  TabStopAlignment, TableLayoutMode, TextStyle,
};

mod drawing;
pub(super) use drawing::rgb as office_art_rgb;
mod fields;
mod fonts;
use fonts::FontTable;
mod frame;
mod notes;
mod numbering;
mod picture;
mod plain_text;
pub use plain_text::{try_layout_word_flat_text, try_layout_word_plain_text};
mod shading;
mod table;
mod wordart;

const LINE_NUMBER_STYLE_ID: u16 = 40;
const HYPERLINK_STYLE_ID: u16 = 85;

fn document_locales(options: &LayoutOptions) -> OfficeLocaleContext {
  OfficeLocaleContext::new(
    options.ui_language.as_deref(),
    options.format_locale.as_deref(),
    options.default_document_language.as_deref(),
  )
}

fn normal_section(locales: &OfficeLocaleContext) -> ImportedSection {
  let mut section = import_section(None, true);
  if locales
    .default_document_resource_locale()
    .is_simplified_chinese()
  {
    // Word's zh-CN Normal template uses A4 and 3.175 cm side margins.
    section.page.width_pt = 11906.0 / 20.0;
    section.page.height_pt = 16838.0 / 20.0;
    section.page.header_distance_pt = 851.0 / 20.0;
    section.page.footer_distance_pt = 992.0 / 20.0;
  }
  section
}

/// Lay out the single empty Normal paragraph Word creates for a zero-byte file.
pub fn layout_empty_document(options: &LayoutOptions) -> Result<common::LayoutDocument<'static>> {
  let locales = document_locales(options);
  let locale = locales.default_document_resource_locale();
  let mut section = normal_section(&locales);
  let mut style = TextStyle {
    font_family: Some(super::office_default_font_family_for_resource_locale(
      locale,
    )),
    font_size_pt: if locale.is_simplified_chinese() {
      12.0
    } else {
      11.0
    },
    wordprocessingml_font_slots: true,
    use_windows_font_metrics: true,
    ..super::word_doc_default_run_seed(false, &locales)
  };
  super::seed_word_typography_defaults(&mut style, false);
  section.blocks.push(Block::paragraph(super::text_paragraph(
    Vec::new(),
    style.clone(),
  )));
  layout_imported(imported_document(vec![section], style, None, None), options)
}

/// Lay out a Word 97–2003 document using its native text, styles, and sections.
pub fn layout_binary_document(
  file: &DocFile,
  options: &LayoutOptions,
) -> Result<common::LayoutDocument<'static>> {
  let tree = file.content_tree_compatible()?;
  let main = tree
    .part(FieldDocumentPart::Main)
    .ok_or_else(|| LayoutError::InvalidInput("DOC Main Document is missing".into()))?;
  let document_properties = file
    .table
    .document_properties
    .as_ref()
    .map(|table| &table.value);
  let adjust_table_line_heights_to_grid = document_properties
    .and_then(|properties| properties.extension.word2000())
    .is_none_or(|properties| {
      !properties
        .compatibility_options
        .do_not_adjust_line_height_in_table
    });
  let sections = main.sections()?;
  let source_sections = sections.sections();
  let mut imported_sections: Vec<_> = source_sections
    .iter()
    .map(|&section| import_section(Some(section), adjust_table_line_heights_to_grid))
    .collect();
  if imported_sections.is_empty() {
    imported_sections.push(import_section(None, adjust_table_line_heights_to_grid));
  }
  if let Some(dop) = document_properties.map(|properties| &properties.word97) {
    // MS-DOC DopBase.fMirrorMargins, iGutterPos and DopTypography.f2on1.
    super::resolve_page_binding(
      &mut imported_sections,
      dop.base.document_flags.mirror_margins,
      dop.base.saved_view.gutter_at_top,
      dop.typography.print_two_on_one,
    );
  }
  super::resolve_section_column_balance(
    &mut imported_sections,
    document_properties
      .is_some_and(|properties| compatibility_options_80(properties).word6.no_column_balance),
  );

  let locales = document_locales(options);
  let (fonts, default_style) = FontTable::read_with_default_style(file, &locales);
  let decimal_tab_symbols = locales.number_separators();
  let notes = notes::Notes::new(&tree)?;
  let mut importer = StoryImporter {
    justification: JustificationMode::new(
      file.word_document.fib.version(),
      file.word_document.fib.base.language_id,
    ),
    notes: &notes,
    file,
    fonts,
    options,
    default_style: &default_style,
    decimal_tab_symbols,
    fields: fields::Fields::new(file, &tree, options.ui_language.as_deref())?,
    lists: numbering::Lists::new(file),
    counters: NumberingCounterState::default(),
    pictures: picture::PictureSources::default(),
    main_drawings: Vec::new(),
    header_drawings: Vec::new(),
    cell_floating_anchors: Vec::new(),
  };
  let mut page_background = None;
  if file.table.office_art.is_some() {
    let drawings = tree.main_textboxes()?;
    page_background = drawing::page_background(&drawings);
    importer.main_drawings = drawing::import(&mut importer, &drawings)?;
    importer.header_drawings = drawing::import(&mut importer, &tree.header_textboxes()?)?;
    importer.cell_floating_anchors.sort_unstable();
  }
  let tables = main.tables()?;
  let main_blocks = main.blocks_with_tables(&tables)?;
  let mut remaining_blocks = main_blocks.blocks();
  for (section_index, section) in imported_sections.iter_mut().enumerate() {
    let section_break_at = source_sections
      .get(section_index + 1)
      .map(|section| section.local_cp_range().start.value());
    let count = section_break_at.map_or(remaining_blocks.len(), |boundary| {
      remaining_blocks.partition_point(|block| block.local_cp_range().start.value() < boundary)
    });
    let (blocks, rest) = remaining_blocks.split_at(count);
    section.discarded_carrier =
      importer.import_story(blocks, &tables, section_break_at, None, &mut section.blocks)?;
    remaining_blocks = rest;
  }
  let mut document = imported_document(
    imported_sections,
    default_style.clone(),
    document_properties,
    Some(file.word_document.fib.version()),
  );
  apply_section_typography(file, &importer.fonts, &mut document);
  if let Some(header) = tree.part(FieldDocumentPart::Header) {
    importer.import_repeating_stories(header, &mut document)?;
  }
  if let Some(background) = page_background {
    document.page.background = Some(background);
    for section in &mut document.sections {
      section.page.background = Some(background);
      for blocks in section.story_blocks_mut() {
        super::apply_automatic_text_color_to_blocks(
          blocks,
          super::AutomaticTextColor::Background(background),
        );
      }
    }
  }
  if default_style.wordprocessingml_balance_single_byte_double_byte_width {
    resolve_space_references(&mut document.sections);
  }
  notes.attach(
    &mut importer,
    &mut document,
    source_sections,
    document_properties,
  )?;
  layout_imported(document, options)
}

fn layout_imported(
  mut document: DocxDocument,
  options: &LayoutOptions,
) -> Result<common::LayoutDocument<'static>> {
  document.blocks = document
    .sections
    .iter()
    .flat_map(|section| section.blocks.iter().cloned())
    .collect();
  super::layout::try_layout_common_document(&document, options)
}

fn imported_document(
  imported_sections: Vec<ImportedSection>,
  default_style: TextStyle,
  document_properties: Option<&DocumentProperties>,
  version: Option<FibVersion>,
) -> DocxDocument {
  let page = imported_sections[0].page;
  let title_page = imported_sections[0].title_page;
  DocxDocument {
    page,
    page_background_gradient: None,
    page_background_pattern: None,
    page_background_texture: None,
    line_number_style: default_style.clone(),
    note_separator_style: default_style,
    footnote_separator_stories: Default::default(),
    endnote_separator_stories: Default::default(),
    default_tab_stop_pt: document_properties
      .map(|properties| properties.word97.base.default_tab_width)
      .filter(|width| *width > 0)
      .map_or(36.0, |width| f32::from(width) / 20.0),
    hyphenation: Default::default(),
    compatibility_mode: if version.is_some() { 11 } else { 15 },
    justify_lines_with_shrinking: false,
    // MS-DOC Copts60.fExpShRtn is the inverse of doNotExpandShiftReturn.
    do_not_expand_shift_return: document_properties.is_some_and(|properties| {
      !compatibility_options_80(properties)
        .word6
        .expand_shift_return
    }),
    suppress_top_spacing: false,
    even_and_odd_headers: document_properties
      .is_some_and(|properties| properties.word97.base.format_flags.facing_pages),
    // MS-DOC Dop2000 only defines this bit for Word 2007 and later. Older
    // files retain the authored paragraph mark after a terminal hard break.
    split_page_break_and_paragraph_mark: matches!(
      version,
      Some(FibVersion::Word97 | FibVersion::Word2000 | FibVersion::Word2002 | FibVersion::Word2003)
    ) || document_properties
      .and_then(|properties| properties.extension.word2000())
      .is_some_and(|properties| {
        properties
          .compatibility_options
          .split_page_break_and_paragraph_mark
      }),
    form_widgets: Vec::new(),
    sections: imported_sections,
    toc_print_cache: None,
    header_blocks: Vec::new(),
    footer_blocks: Vec::new(),
    first_header_blocks: Vec::new(),
    first_footer_blocks: Vec::new(),
    footnote_blocks: Vec::new(),
    footnotes: Default::default(),
    footnote_numbering: Vec::new(),
    footnote_positions: Vec::new(),
    endnotes: Default::default(),
    endnote_numbering: Vec::new(),
    endnote_position: w::EndnotePositionValues::DocumentEnd,
    title_page,
    num_pages_excludes_cover: false,
    blocks: Vec::new(),
  }
}

fn apply_section_typography(file: &DocFile, fonts: &FontTable, document: &mut DocxDocument) {
  if !document.sections.iter().any(|section| {
    section.page.line_numbering.is_some() || section.page.doc_grid_character_spacing_pt.is_some()
  }) {
    return;
  }
  // Both the grid pitch and the Line Number character style inherit Normal.
  // Resolve the pitch before applying any overrides from the character style.
  let style = &mut document.line_number_style;
  if let Ok(properties) = file.style_properties(0) {
    apply_character_base_properties(fonts, style, &properties.character_properties);
  }
  for section in &mut document.sections {
    section.columns.character_pitch_pt = section
      .page
      .doc_grid_character_spacing_pt
      .map(|extra| style.font_size_pt + extra)
      .filter(|pitch| *pitch > 0.0);
  }
  if !document
    .sections
    .iter()
    .any(|section| section.page.line_numbering.is_some())
  {
    return;
  }
  if let Some(styles) = &file.table.styles
    && let Some(index) = styles.value.styles.iter().position(|style| {
      style.definition.as_ref().is_some_and(|definition| {
        definition.base.style_kind == StyleKind::Character
          && definition.base.invariant_style_id == LINE_NUMBER_STYLE_ID
      })
    })
    && let Ok(properties) = file.style_properties(index as u16)
  {
    apply_character_base_properties(fonts, style, &properties.character_properties);
  }
}

fn import_section(
  source: Option<DocSectionRef<'_>>,
  adjust_table_line_heights_to_grid: bool,
) -> ImportedSection {
  let mut section = super::default_section(Vec::new());
  section.page.width_pt = 612.0;
  section.page.height_pt = 792.0;
  let Some(properties) = source.and_then(|section| section.properties().value.as_ref()) else {
    return section;
  };
  let page = &mut section.page;
  // MS-DOC SPgbPropOperand defaults to pgbFromText.
  page.borders_offset_from_text = true;
  let mut restart_page_numbering = false;
  let mut page_number_start = None;
  let mut numbering = LineNumbering {
    count_by: 0,
    start: 0,
    distance_pt: super::OFFICE_AUTOMATIC_LINE_NUMBER_DISTANCE_PT,
    restart_each_page: true,
  };
  let mut grid_mode = 0;
  let mut grid_line_pitch = None;
  let mut grid_character_space = 0.0;
  for property in &properties.properties.properties {
    let SprmKind::Known(sprm) = property.sprm.kind() else {
      continue;
    };
    match (sprm, &property.operand) {
      (KnownSprm::SBkc, SprmOperand::Byte(value)) => {
        section.break_kind = match value {
          0 => SectionBreakKind::Continuous,
          1 => SectionBreakKind::NextColumn,
          3 => SectionBreakKind::EvenPage,
          4 => SectionBreakKind::OddPage,
          _ => SectionBreakKind::NextPage,
        }
      }
      (KnownSprm::SVjc, SprmOperand::Byte(value)) => {
        // MS-DOC sprmSVjc (0x301A) uses Vjc for the complete section.
        section.page_vertical_alignment = match value {
          1 => w::VerticalJustificationValues::Center,
          2 => w::VerticalJustificationValues::Both,
          3 => w::VerticalJustificationValues::Bottom,
          _ => w::VerticalJustificationValues::Top,
        };
      }
      (KnownSprm::SXaPage, SprmOperand::Word5(bytes)) => {
        let twips = u16::from_le_bytes(*bytes);
        if (144..=31_680).contains(&twips) {
          page.width_pt = f32::from(twips) / 20.0;
        }
      }
      (KnownSprm::SYaPage, SprmOperand::Word5(bytes)) => {
        let twips = u16::from_le_bytes(*bytes);
        if (144..=31_680).contains(&twips) {
          page.height_pt = f32::from(twips) / 20.0;
        }
      }
      (KnownSprm::SDxaLeft, SprmOperand::Word5(bytes)) => {
        page.margin_left_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
      }
      (KnownSprm::SDxaRight, SprmOperand::Word5(bytes)) => {
        page.margin_right_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
      }
      (KnownSprm::SDyaTop, SprmOperand::Word4(bytes)) => {
        let margin = i16::from_le_bytes(*bytes);
        page.margin_top_pt = f32::from(margin.unsigned_abs()) / 20.0;
        page.top_margin_was_negative = margin < 0;
      }
      (KnownSprm::SDyaBottom, SprmOperand::Word4(bytes)) => {
        let margin = i16::from_le_bytes(*bytes);
        page.margin_bottom_pt = f32::from(margin.unsigned_abs()) / 20.0;
        page.bottom_margin_was_negative = margin < 0;
      }
      (KnownSprm::SDyaHdrTop, SprmOperand::Word5(bytes)) => {
        page.header_distance_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
      }
      (KnownSprm::SDyaHdrBottom, SprmOperand::Word5(bytes)) => {
        page.footer_distance_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
      }
      (KnownSprm::SDzaGutter, SprmOperand::Word5(bytes)) => {
        page.gutter_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
      }
      (KnownSprm::SFRTLGutter, SprmOperand::Byte(value)) => page.rtl_gutter = *value != 0,
      (KnownSprm::SPgbProp, SprmOperand::Word(bytes)) => {
        use crate::model::PageBorderDisplay;
        page.page_border_display = match bytes[0] & 7 {
          1 => PageBorderDisplay::FirstPage,
          2 => PageBorderDisplay::NotFirstPage,
          _ => PageBorderDisplay::AllPages,
        };
        page.borders_offset_from_text = (bytes[0] >> 5) != 1;
      }
      (KnownSprm::SBrcTop | KnownSprm::SBrcTop80, operand) => {
        page.borders.top = border_operand(operand).flatten();
      }
      (KnownSprm::SBrcLeft | KnownSprm::SBrcLeft80, operand) => {
        page.borders.left = border_operand(operand).flatten();
      }
      (KnownSprm::SBrcBottom | KnownSprm::SBrcBottom80, operand) => {
        page.borders.bottom = border_operand(operand).flatten();
      }
      (KnownSprm::SBrcRight | KnownSprm::SBrcRight80, operand) => {
        page.borders.right = border_operand(operand).flatten();
      }
      (KnownSprm::SClm, SprmOperand::Word(bytes)) => {
        grid_mode = u16::from_le_bytes(*bytes);
      }
      (KnownSprm::SDyaLinePitch, SprmOperand::Word4(bytes)) => {
        let pitch = u16::from_le_bytes(*bytes);
        grid_line_pitch = (1..=31_680)
          .contains(&pitch)
          .then_some(f32::from(pitch) / 20.0);
      }
      (KnownSprm::SDxtCharSpace, SprmOperand::Dword(bytes)) => {
        grid_character_space = i32::from_le_bytes(*bytes) as f32 / 4096.0;
      }
      (KnownSprm::SCcolumns, SprmOperand::Word(bytes)) => {
        section.columns.count = usize::from(u16::from_le_bytes(*bytes).min(43)) + 1;
      }
      (KnownSprm::SDxaColumns, SprmOperand::Word4(bytes)) => {
        section.columns.gap_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
      }
      (KnownSprm::SLBetween, SprmOperand::Byte(value)) => section.columns.separator = *value != 0,
      (KnownSprm::SFBiDi, SprmOperand::Byte(value)) => section.columns.right_to_left = *value != 0,
      (KnownSprm::SFTitlePage, SprmOperand::Byte(value)) => section.title_page = *value != 0,
      (KnownSprm::SNLnnMod, SprmOperand::Word(bytes)) => {
        numbering.count_by = i16::from_le_bytes(*bytes);
      }
      (KnownSprm::SLnnMin, SprmOperand::Word(bytes)) => {
        // Both importers store the number of lines skipped on restart.
        numbering.start = u16::from_le_bytes(*bytes).min(32766) as i16;
      }
      (KnownSprm::SDxaLnn, SprmOperand::Word4(bytes)) => {
        let twips = u16::from_le_bytes(*bytes);
        numbering.distance_pt = if twips == 0 {
          super::OFFICE_AUTOMATIC_LINE_NUMBER_DISTANCE_PT
        } else {
          f32::from(twips) / 20.0
        };
      }
      (KnownSprm::SLnc, SprmOperand::Byte(value)) => {
        numbering.restart_each_page = *value == 0;
        section.restart_line_numbers = *value == 1;
      }
      (KnownSprm::SFPgnRestart, SprmOperand::Byte(value)) => restart_page_numbering = *value != 0,
      (KnownSprm::SPgnStart97, SprmOperand::Word(bytes)) => {
        page_number_start = Some(i32::from(u16::from_le_bytes(*bytes)));
      }
      (KnownSprm::SPgnStart, SprmOperand::Dword(bytes)) => {
        page_number_start = Some(i32::from_le_bytes(*bytes));
      }
      (KnownSprm::SNfcPgn, SprmOperand::Byte(value)) => {
        page.page_number_format =
          FieldNumberFormat::WordprocessingMl(numbering::number_format(*value));
      }
      _ => {}
    }
  }
  if matches!(grid_mode, 1..=3) {
    page.doc_grid_line_pitch_pt = grid_line_pitch;
    page.table_cell_doc_grid_line_pitch_pt = grid_line_pitch;
    page.adjust_table_line_heights_to_grid = adjust_table_line_heights_to_grid;
    page.doc_grid_snap_to_chars = grid_mode == 3;
    if matches!(grid_mode, 1 | 3) {
      page.doc_grid_character_spacing_pt = Some(grid_character_space);
    }
  }
  page.page_number_start = restart_page_numbering.then(|| page_number_start.unwrap_or(1));
  page.line_numbering = (1..=100).contains(&numbering.count_by).then_some(numbering);
  section
}

// Word shares the fullwidth reference across matching Western font runs
// in the story, even when the reference first occurs in a later table cell.
// Neither the painted slots nor the reference for another weight changes.
fn resolve_space_references(sections: &mut [ImportedSection]) {
  use std::collections::HashMap;

  #[derive(PartialEq, Eq, Hash)]
  struct Face {
    ascii: Option<Arc<str>>,
    high_ansi: Option<Arc<str>>,
    size: u32,
    bold: bool,
    italic: bool,
  }

  fn collect<'a>(blocks: &'a mut [Block], groups: &mut HashMap<Face, Vec<&'a mut TextStyle>>) {
    for block in blocks {
      match block {
        Block::Frame(frame) => collect(&mut frame.blocks, groups),
        Block::Table(table) => {
          for cell in table.rows.iter_mut().flat_map(|row| &mut row.cells) {
            collect(&mut cell.blocks, groups);
          }
        }
        Block::Paragraph(paragraph) => {
          let styles = paragraph.inlines.iter_mut().filter_map(|item| match item {
            InlineItem::Text(run) => Some(&mut run.style),
            _ => None,
          });
          for style in styles.chain([&mut paragraph.base_style]) {
            if !style.wordprocessingml_balance_with_run_average
              || style
                .east_asia_font_family
                .as_deref()
                .is_none_or(crate::fonts::is_word_default_space_reference)
            {
              continue;
            }
            let face = Face {
              ascii: style.font_family.clone(),
              high_ansi: style.high_ansi_font_family.clone(),
              size: style.font_size_pt.to_bits(),
              bold: style.bold,
              italic: style.italic,
            };
            groups.entry(face).or_default().push(style);
          }
        }
      }
    }
  }

  let mut groups = HashMap::new();
  for section in sections {
    collect(&mut section.blocks, &mut groups);
  }
  let mut fonts = crate::fonts::FontResolver::default();
  for group in groups.into_values() {
    if group
      .iter()
      .all(|s| s.east_asia_font_family == group[0].east_asia_font_family)
    {
      continue;
    }
    if let Some(reference) = group
      .iter()
      .find(|style| fonts.has_fullwidth_space_reference(style))
      .and_then(|s| s.east_asia_font_family.clone())
    {
      for style in group {
        style.wordprocessingml_balance_reference_font_family = Some(reference.clone());
      }
    }
  }
}

// DOPs repeat the older compatibility bits. Word uses the newest available
// copy when an older producer left the earlier fields out of sync.
fn compatibility_options_80(properties: &DocumentProperties) -> &CompatibilityOptions80 {
  properties
    .extension
    .word2000()
    .map_or(&properties.word97.compatibility_options_80, |word2000| {
      &word2000.compatibility_options.word8
    })
}

// MS-DOC FibBase.lid names the producer's install language. Word uses
// this Windows LANGID when upgrading Word 97 paragraph and spacing rules.
fn rtl_install_language(lid: u16) -> bool {
  match (lid & 0x03ff, lid >> 10) {
    (0x01 | 0x0d | 0x20 | 0x29 | 0x3d | 0x5a | 0x63 | 0x65, _) => true,
    (0x46 | 0x59, sub) => matches!(sub, 2 | 31), // Punjabi and Sindhi in Arabic script
    (0x5f | 0x60, sub) => sub != 2,              // Tamazight and Kashmiri
    (0x80 | 0x8c, sub) => sub <= 1,              // Uyghur and Dari
    (0x92, sub) => matches!(sub, 0 | 1 | 31),    // Central Kurdish
    _ => false,
  }
}

fn uses_width_balance_option(fib: &Fib) -> bool {
  // Outside Far East installations Word forces balancing off through
  // 0xC1, and through 0xC2 for RTL installations.
  let version = fib.version();
  fib.base.flags.contains(FibBaseFlags::FAR_EAST)
    || (version.n_fib() > FibVersion::Word97.n_fib()
      && !(version == FibVersion::Compatibility(0xc2)
        && rtl_install_language(fib.base.language_id)))
}

fn default_text_style(file: &DocFile, fonts: &FontTable) -> TextStyle {
  let word97_layout = file
    .table
    .document_properties
    .as_ref()
    .and_then(|properties| properties.value.extension.word2000())
    .map_or(
      // Word 97 DOPs have no serialized Copts flag for their measurement
      // font. Word opens them with the legacy profile enabled.
      file.word_document.fib.version() == FibVersion::Word97,
      |properties| {
        properties
          .compatibility_options
          .use_word97_line_breaking_rules
      },
    );
  let mut style = TextStyle {
    font_family: Some(Arc::from("Times New Roman")),
    // MS-DOC sprmCHps defaults to 20 half-points before style and run overrides.
    font_size_pt: 10.0,
    wordprocessingml_font_slots: true,
    wordprocessingml_han_fallback: true,
    use_windows_font_metrics: true,
    wordprocessing_legacy_font_measurement: Some(word97_layout),
    wordprocessingml_legacy_escapement_rounding: word97_layout,
    ..TextStyle::default()
  };
  super::seed_word_typography_defaults(&mut style, true);
  if let Some(properties) = &file.table.document_properties {
    let fib = &file.word_document.fib;
    let word97 = &properties.value.word97;
    let compatibility = compatibility_options_80(&properties.value);
    style.wordprocessingml_cjk_line_metrics = compatibility.no_external_leading;
    style.wordprocessingml_no_leading = compatibility.no_external_leading;
    style.wordprocessingml_static_leading = compatibility.two_point_external_leading_only;
    let typography = &word97.typography;
    style.wordprocessingml_punctuation_spacing = typography.kern_punctuation;
    style.wordprocessingml_balance_single_byte_double_byte_width =
      !compatibility.word6.do_not_balance_single_double_byte_width
        && uses_width_balance_option(fib);
    style.wordprocessingml_balance_with_run_average =
      style.wordprocessingml_balance_single_byte_double_byte_width;
    if typography.justification != TypographyJustification::DoNotCompress {
      style.cjk_punctuation_compression_ratio = 1.0;
    }
  }
  if let Some(styles) = &file.table.styles {
    let info = &styles.value.info;
    let names = |index: i16| {
      u16::try_from(index)
        .ok()
        .map(|index| fonts.names(index))
        .unwrap_or_default()
    };
    let (ascii, fallback) = names(info.header.ascii_font_index);
    if ascii.is_some() {
      style.font_family = ascii;
      style.fallback_font_family = fallback;
    }
    (
      style.east_asia_font_family,
      style.east_asia_fallback_font_family,
    ) = names(info.header.east_asian_font_index);
    (
      style.high_ansi_font_family,
      style.high_ansi_fallback_font_family,
    ) = names(info.header.other_font_index);
    (
      style.complex_font_family,
      style.complex_fallback_font_family,
    ) = info.bidi_font_index.map(names).unwrap_or_default();
    if let Some(properties) = &info.standard_character_properties {
      apply_character_base_properties(fonts, &mut style, properties);
    }
  }
  style
}

struct StoryImporter<'a> {
  justification: JustificationMode,
  notes: &'a notes::Notes<'a>,
  fonts: FontTable,
  file: &'a DocFile,
  options: &'a LayoutOptions,
  default_style: &'a TextStyle,
  decimal_tab_symbols: OfficeNumberSeparators,
  fields: fields::Fields,
  lists: numbering::Lists<'a>,
  counters: NumberingCounterState,
  pictures: picture::PictureSources,
  main_drawings: Vec<drawing::AnchoredDrawing>,
  header_drawings: Vec<drawing::AnchoredDrawing>,
  // Global CPs keep cell queries independent of the anchor's story.
  cell_floating_anchors: Vec<u32>,
}

struct StoryParagraph<'a> {
  source: DocParagraphRef<'a>,
  in_table: bool,
  before_deleted_table: bool,
}

impl StoryImporter<'_> {
  fn import_repeating_stories(
    &mut self,
    header: DocDocumentPartRef<'_>,
    document: &mut DocxDocument,
  ) -> Result<()> {
    let Some(table) = &self.file.table.header_text else {
      return Ok(());
    };
    let tables = header.tables()?;
    let blocks = header.blocks_with_tables(&tables)?;
    let mut interval = |story: &mut Vec<Block>, bounds: &[HeaderStoryBoundary]| -> Result<()> {
      let [
        HeaderStoryBoundary::Position(start),
        HeaderStoryBoundary::Position(end),
      ] = *bounds
      else {
        return Ok(());
      };
      if end <= start || end > header.local_cp_range().end.value() {
        return Ok(());
      }
      self.fields.clear();
      self.counters = NumberingCounterState::default();
      story.clear();
      let first = blocks
        .blocks()
        .partition_point(|block| block.local_cp_range().start.value() < start);
      let story_blocks = &blocks.blocks()[first..];
      // The final CP is the guard between stories, outside print content.
      let count = story_blocks.partition_point(|block| block.local_cp_range().end.value() < end);
      self.import_story(&story_blocks[..count], &tables, None, None, story)?;
      Ok(())
    };
    // MS-DOC PlcfHdd precedes the section groups with two sets of three
    // note separator stories, in footnote then endnote order.
    let bounds = &table.value.boundaries;
    let foot = &mut document.footnote_separator_stories;
    let end = &mut document.endnote_separator_stories;
    for (story, pair) in [
      &mut foot.separator,
      &mut foot.continuation_separator,
      &mut foot.continuation_notice,
      &mut end.separator,
      &mut end.continuation_separator,
      &mut end.continuation_notice,
    ]
    .into_iter()
    .zip(bounds.windows(2))
    {
      interval(story, pair)?;
    }
    // An empty interval inherits the corresponding preceding section story.
    let mut stories: [Vec<Block>; 6] = Default::default();
    for (index, section) in document.sections.iter_mut().enumerate() {
      let first = 6 + index * stories.len();
      if let Some(group) = bounds.get(first..=first + stories.len()) {
        for (story, pair) in stories.iter_mut().zip(group.windows(2)) {
          interval(story, pair)?;
        }
      }
      [
        section.even_header_blocks,
        section.header_blocks,
        section.even_footer_blocks,
        section.footer_blocks,
        section.first_header_blocks,
        section.first_footer_blocks,
      ] = stories.clone();
    }
    Ok(())
  }

  fn import_story(
    &mut self,
    blocks: &[DocBlockRef<'_>],
    tables: &DocTables<'_>,
    section_break_at: Option<u32>,
    containing_table_layout: Option<TableLayoutMode>,
    story: &mut Vec<Block>,
  ) -> Result<Option<DiscardedSectionCarrier>> {
    let in_body = containing_table_layout.is_none()
      && blocks.first().is_some_and(|block| {
        let part = match block {
          DocBlockRef::Paragraph(paragraph) => paragraph.document_part().part(),
          DocBlockRef::Table(table) => table.document_part().part(),
        };
        part == FieldDocumentPart::Main
      });
    let mut pending = Vec::new();
    let mut discarded_carrier = None;
    for block in blocks {
      match block {
        DocBlockRef::Paragraph(source) => {
          pending.push(StoryParagraph {
            source: *source,
            in_table: containing_table_layout.is_some(),
            before_deleted_table: false,
          });
          if source.terminal_character()? != 0x0d || !mark_deleted(source.formatting_at_mark()?)? {
            discarded_carrier = self
              .import_paragraphs(story, &mut pending, section_break_at, in_body)?
              .or(discarded_carrier);
          }
        }
        DocBlockRef::Table(source) => {
          let Some(rows) = table::visible_rows(self, source)? else {
            // Word's fixed view removes the table and borrows the following
            // mark's formatting, while retaining a paragraph on either side.
            if let Some(previous) = pending.last_mut() {
              previous.before_deleted_table = true;
            }
            continue;
          };
          discarded_carrier = self
            .import_paragraphs(story, &mut pending, section_break_at, in_body)?
            .or(discarded_carrier);
          let table = table::import(self, source, &rows, tables, containing_table_layout)?;
          push_block(story, Block::Table(table), in_body);
        }
      }
    }
    Ok(
      self
        .import_paragraphs(story, &mut pending, section_break_at, in_body)?
        .or(discarded_carrier),
    )
  }

  fn import_paragraphs(
    &mut self,
    story: &mut Vec<Block>,
    pending: &mut Vec<StoryParagraph<'_>>,
    section_break_at: Option<u32>,
    in_body: bool,
  ) -> Result<Option<DiscardedSectionCarrier>> {
    let Some(owner) = pending.last() else {
      return Ok(None);
    };
    let mut discarded_carrier = None;
    for group in pending.split_inclusive(|paragraph| paragraph.before_deleted_table) {
      let mark = group.last().expect("nonempty DOC paragraph group");
      // The surviving mark supplies the inherited style for retained text.
      // The text still carries direct formatting from its original runs.
      let paragraph = self.import_paragraph(owner.source, group, mark, section_break_at)?;
      if section_break_at == Some(mark.source.local_cp_range().end.value())
        && !story.is_empty()
        && super::section_carrier_has_no_content(&paragraph)
      {
        discarded_carrier = Some(DiscardedSectionCarrier {
          spacing_after_pt: super::layout::paragraph_lower_space(&paragraph, None),
          style_id: paragraph.format.style_id.clone(),
        });
      } else {
        push_block(story, Block::paragraph(paragraph), in_body);
      }
    }
    pending.clear();
    Ok(discarded_carrier)
  }

  fn resolve_run(
    &self,
    style: &TextStyle,
    chpx: Option<&GrpPrl>,
    piece: PrmPropertiesRef<'_>,
  ) -> Result<(TextStyle, CharacterMarks)> {
    let mut run = style.clone();
    let mut marks = CharacterMarks::default();
    let piece_properties = match piece {
      PrmPropertiesRef::Complex(properties) => Some(properties),
      _ => None,
    };
    for properties in chpx.into_iter().chain(piece_properties) {
      apply_character_run_properties(
        self.file,
        &self.fonts,
        &mut run,
        style,
        properties,
        self.fields.in_table_of_contents(),
        &mut marks,
      )?;
    }
    if let PrmPropertiesRef::Simple { sprm, value } = piece
      && !marks.apply(sprm, value)
    {
      let operand = if Sprm::from_opcode(sprm.opcode()).operand_size == SprmOperandSize::Toggle {
        SprmOperand::Toggle(value)
      } else {
        SprmOperand::Byte(value)
      };
      apply_character_property(&self.fonts, &mut run, sprm, &operand);
    }
    // Explicit RTL text uses the complex face's own spaces even when the
    // surrounding Western text balances adjacent blanks against a wide cell.
    if run.right_to_left == Some(true) {
      run.wordprocessingml_balance_single_byte_double_byte_width = false;
      run.wordprocessingml_balance_with_run_average = false;
    }
    // Highlight overlays the final run shading, independently of the order
    // of sprmCHighlight, sprmCShd and character style changes.
    run.highlight = run.highlight.or(run.wordprocessing_run_shading);
    Ok((run, marks))
  }

  fn import_paragraph(
    &mut self,
    format_source: DocParagraphRef<'_>,
    group: &[StoryParagraph<'_>],
    mark: &StoryParagraph<'_>,
    section_break_at: Option<u32>,
  ) -> Result<Paragraph> {
    let file = self.file;
    let decimal_tab_symbols = self.decimal_tab_symbols;
    let justification = self.justification;
    let apply_format = |format: &mut ParagraphFormat, properties: &GrpPrl| {
      apply_paragraph_properties(format, properties, decimal_tab_symbols, justification);
    };
    let part = format_source.document_part().part();
    let drawings = match part {
      FieldDocumentPart::Main => self.main_drawings.as_slice(),
      FieldDocumentPart::Header => self.header_drawings.as_slice(),
      _ => &[],
    };
    let start = format_source.local_cp_range().start.value();
    let mut style = self.default_style.clone();
    let document_properties = file
      .table
      .document_properties
      .as_ref()
      .map(|table| &table.value);
    let compatibility = document_properties
      .and_then(|properties| properties.extension.word2000())
      .map(|properties| &properties.compatibility_options);
    let mut format = ParagraphFormat {
      // Binary Word includes both signed paragraph indents in a cell's
      // AutoFit minimum, including a negative after-text indent.
      legacy_cell_autofit_indents: mark.in_table,
      // Word 97 predates HTML paragraph spacing. When the Copts80 option is
      // absent, Word opens the story with the additive spacing rule enabled.
      additive_paragraph_spacing: compatibility
        .is_none_or(|options| options.do_not_use_html_paragraph_auto_spacing),
      // Word enables the alternate hanging rules when opening binary DOCs.
      // This also holds for Word 2007 FIBs with a cleared fFELineBreak11 bit.
      use_alt_kinsoku_line_break_rules: true,
      suppress_spacing_before_after_page_break: document_properties.is_some_and(|properties| {
        compatibility_options_80(properties)
          .word6
          .suppress_space_before_after_page_break
      }),
      ..Default::default()
    };
    let (paragraph_style_index, lineage, direct) = if file.table.styles.is_some() {
      let (paragraph_style, direct) = format_source.style_with_overrides()?;
      format.style_id = Some(Arc::from(paragraph_style.style_index().to_string()));
      let properties = paragraph_style.properties()?;
      apply_character_base_properties(&self.fonts, &mut style, &properties.character_properties);
      (
        Some(paragraph_style.style_index()),
        properties.lineage,
        direct,
      )
    } else {
      (
        None,
        Vec::new(),
        file
          .direct_paragraph_formatting_at_cp(part, start)?
          .applied_properties,
      )
    };
    let layers = file.table.styles.iter().flat_map(|table| {
      let styles = lineage.iter().filter_map(|&index| {
        table.value.styles[usize::from(index)]
          .definition
          .as_ref()?
          .formatting
          .paragraph_properties()
      });
      table
        .value
        .info
        .standard_paragraph_properties
        .iter()
        .chain(styles)
    });
    let (list_reference, list) =
      self
        .lists
        .apply_layers(layers, &direct, &mut format, apply_format);
    if list.is_some() {
      // Word opens binary lists with Compatibility(52) enabled even when
      // Copts.fDontUseIndentAsNumberingTabStop is clear. An authored stop
      // takes precedence over the hanging indent for the numbering suffix.
      format.list_label_ignores_indent_tab_stop = true;
    }
    let direct_mode = justification.for_direct_format(format.bidi);
    apply_paragraph_properties(&mut format, &direct, decimal_tab_symbols, direct_mode);
    frame::resolve_inline_position(&mut format);
    if mark.in_table {
      // Word opens binary documents in compatibility mode 11 and enables
      // allowSpaceOfSameStyleInTable even with the Copts bit cleared. Keep
      // explicit cell spacing after resolving both style and direct sprms.
      format.contextual_spacing = false;
    }
    // MS-DOC §2.3.3: PlcfHdd omits a missing story. A paragraph
    // imported before its guard owns a physical header or footer line,
    // including a lone mark formatted solely by its paragraph style.
    format.reserves_empty_story_line = part == FieldDocumentPart::Header;
    let mut inlines = Vec::new();
    let mut references = notes::References::default();
    let mut mark_style = None;
    let mut cell_mark = false;
    let mut deleted_mark = false;
    let mut anchors = if part == FieldDocumentPart::Main {
      let first = group[0].source.local_cp_range().start.value();
      self
        .fields
        .references
        .anchors(first..mark.source.local_cp_range().end.value())
    } else {
      Default::default()
    };
    let segments = group.iter().flat_map(|paragraph| {
      paragraph
        .source
        .formatted_text_segments()
        .map(move |segment| (paragraph.source, segment))
    });
    for (paragraph, segment) in segments {
      let segment = segment?;
      let (mut run, marks) = self.resolve_run(
        &style,
        segment.character_run().source().properties.as_deref(),
        segment.text().property_modifications()?,
      )?;
      let text = match segment.text().value()? {
        DocTextPieceValueRef::String { value, .. } => std::borrow::Cow::Borrowed(value),
        DocTextPieceValueRef::CompatibilityUtf16(units) => {
          std::borrow::Cow::Owned(String::from_utf16_lossy(units))
        }
      };
      let suppress_final_section_break =
        section_break_at == Some(segment.local_cp_range().end.value());
      let deleted = revision_enabled(marks.deleted_revision);
      let visible = !run.hidden || self.options.print_hidden_text.unwrap_or(false);
      if visible {
        run.hidden = false;
      }
      if segment.local_cp_range().end == mark.source.local_cp_range().end
        && (text.ends_with(['\r', '\u{7}'])
          || (suppress_final_section_break && text.ends_with('\u{c}')))
      {
        mark_style = Some(run.clone());
        cell_mark = text.ends_with('\u{7}');
        deleted_mark = deleted && !cell_mark && !mark.before_deleted_table;
      }
      if deleted {
        // A deleted leading manual break leaves the surviving text on a
        // continuation line. The first line's indent, upper spacing and
        // top border belonged to the discarded portion before the break.
        if segment.local_cp_range().start.value() == start
          && text.starts_with('\u{c}')
          && !suppress_final_section_break
        {
          format.first_line_indent_pt = 0.0;
          format.spacing_before_pt = 0.0;
          format.set_automatic_spacing_before(false, format.additive_paragraph_spacing);
          format.borders.top = None;
        }
        // In the final revision view a picture line joined to a bare
        // separator retains its upper space below the line as well. Only
        // deletion of an original separator has this effect. An inserted
        // mark deleted again never separated two lines in the original.
        if text.ends_with('\r')
          && !revision_enabled(marks.inserted_revision)
          && format.additive_paragraph_spacing
          && mark.source.local_cp_range().len() == 1
          && segment.local_cp_range().end == mark.source.local_cp_range().start
          && inlines
            .iter()
            .any(|item| matches!(item, InlineItem::Image(_)))
        {
          format.spacing_after_pt += format.spacing_before_pt;
        }
        // Fixed output uses the final revision view. Tracked deletions also
        // remove their own field delimiters and other inline controls.
        continue;
      }
      let symbol = marks
        .symbol
        .and_then(|(font, code)| bind_symbol(&self.fonts, &mut run, font, code));
      append_text(
        &mut inlines,
        &text,
        run,
        TextSpan {
          file,
          notes: self.notes,
          references: &mut references,
          pictures: &mut self.pictures,
          in_table: mark.in_table,
          drawings,
          anchors: &mut anchors,
          field_vanish: marks.field_vanish,
          special: marks.special,
          line_break_clear: marks.line_break_clear,
          range: segment.local_cp_range(),
          paragraph_end: paragraph.local_cp_range().end.value(),
          part: paragraph.document_part(),
          options: self.options,
          visible,
          suppress_final_section_break,
          symbol,
        },
        &mut self.fields,
      );
    }
    // A cell containing only a PICF takes its height directly from the
    // picture. Preserve sub-twip scale through the row calculation. Word's
    // scale controls distinguish this from a text line's character height.
    if cell_mark
      && let [InlineItem::Image(image)] = inlines.as_mut_slice()
      && image.metafile_fixed_output_profile
        == common::MetafileFixedOutputProfile::WordInlinePicfBitmap
      && let Some((_, height)) = image.picture_paint_size_pt
    {
      image.height_pt = height;
    }
    let hidden_mark = mark_style.as_ref().is_some_and(|style| style.hidden);
    format.hidden_separator = hidden_mark && !cell_mark;
    format.hidden_cell_end_mark = hidden_mark && cell_mark;
    // A separate PAPX interval for a leading manual page break has no
    // paragraph mark. Its successor supplies the paragraph's properties.
    format.deleted_separator = deleted_mark
      || (mark_style.is_none()
        && !inlines.is_empty()
        && inlines
          .iter()
          .all(|inline| matches!(inline, InlineItem::PageBreak)));
    super::text::resolve_balanced_space_portions(&mut inlines, &mut []);
    let mut paragraph = super::text_paragraph(inlines, mark_style.unwrap_or(style));
    paragraph.footnote_reference_ids = references.footnotes;
    paragraph.endnote_reference_ids = references.endnotes;
    *paragraph.format = format;
    if !paragraph.format.deleted_separator
      && (section_break_at != Some(mark.source.local_cp_range().end.value())
        || !super::section_carrier_has_no_content(&paragraph))
    {
      if let Some(list) = list {
        list.apply_label(
          &self.fonts,
          &mut paragraph,
          &mut self.counters,
          self.options.format_locale.as_deref(),
        );
      } else {
        list_reference.apply_unresolved_label(&mut paragraph);
      }
    }
    if part == FieldDocumentPart::Main
      && let Some(index) = paragraph_style_index
    {
      self.fields.references.bind_paragraph(&mut paragraph, index);
    }
    self.fields.language.update(&paragraph.inlines);
    Ok(paragraph)
  }
}

#[derive(Default)]
struct CharacterMarks {
  field_vanish: bool,
  special: bool,
  line_break_clear: Option<LineBreakClear>,
  symbol: Option<(u16, u16)>,
  deleted_revision: Option<u8>,
  inserted_revision: Option<u8>,
}

impl CharacterMarks {
  fn apply(&mut self, sprm: KnownSprm, value: u8) -> bool {
    match sprm {
      KnownSprm::CFSpec => apply_toggle(&mut self.special, value),
      KnownSprm::CFFldVanish => apply_toggle(&mut self.field_vanish, value),
      // MS-DOC 2.9.129 LBCOperand applies only to the U+000B in this
      // segment. The empty Prm0 is filtered by property_modifications.
      KnownSprm::CLbcCRJ => {
        self.line_break_clear = match value {
          1 => Some(LineBreakClear::Left),
          2 => Some(LineBreakClear::Right),
          3 => Some(LineBreakClear::All),
          _ => None,
        };
      }
      KnownSprm::CFRMarkDel => self.deleted_revision = Some(value),
      KnownSprm::CFRMarkIns => self.inserted_revision = Some(value),
      _ => return false,
    }
    true
  }
}

fn revision_enabled(toggle: Option<u8>) -> bool {
  matches!(toggle, Some(1 | 129))
}

fn mark_deleted(mark: DocDirectFormattingRef<'_>) -> Result<bool> {
  fn deletion_toggle(properties: &GrpPrl) -> Option<u8> {
    properties.properties.iter().rev().find_map(|property| {
      match (property.sprm.kind(), &property.operand) {
        (SprmKind::Known(KnownSprm::CFRMarkDel), SprmOperand::Toggle(value)) => Some(*value),
        _ => None,
      }
    })
  }
  let piece_toggle = match mark.text_piece().property_modifications()? {
    PrmPropertiesRef::Simple {
      sprm: KnownSprm::CFRMarkDel,
      value,
    } => Some(value),
    PrmPropertiesRef::Complex(properties) => deletion_toggle(properties),
    _ => None,
  };
  let toggle = piece_toggle.or_else(|| {
    mark
      .character_run()
      .properties
      .as_deref()
      .and_then(deletion_toggle)
  });
  Ok(revision_enabled(toggle))
}

fn bind_symbol(fonts: &FontTable, style: &mut TextStyle, font: u16, code: u16) -> Option<char> {
  let (family, alternate) = fonts.names(font);
  let family = family?;
  let code = if code <= 0xff && super::shared_symbol::symbol_transport_font(&family) {
    0xf000 | code
  } else {
    code
  };
  let character = char::from_u32(u32::from(code))?;
  super::properties::set_symbol_character_font(style, family, alternate);
  Some(character)
}

fn push_block(blocks: &mut Vec<Block>, block: Block, transfer_frame_page_break_before: bool) {
  match block {
    Block::Paragraph(paragraph) => {
      super::push_joined_paragraph(blocks, *paragraph, transfer_frame_page_break_before);
    }
    block @ Block::Table(_) => {
      super::discard_empty_hidden_paragraph_before_table(blocks);
      super::push_story_table_block(blocks, block);
    }
    block => blocks.push(block),
  }
}

struct TextSpan<'file, 'story> {
  file: &'file DocFile,
  notes: &'story notes::Notes<'file>,
  references: &'story mut notes::References,
  pictures: &'story mut picture::PictureSources,
  anchors: &'story mut std::collections::VecDeque<(u32, String)>,
  field_vanish: bool,
  special: bool,
  line_break_clear: Option<LineBreakClear>,
  in_table: bool,
  drawings: &'story [drawing::AnchoredDrawing],
  range: olecfsdk::doc::DocCpRange,
  paragraph_end: u32,
  part: DocDocumentPartRef<'file>,
  options: &'story LayoutOptions,
  visible: bool,
  suppress_final_section_break: bool,
  symbol: Option<char>,
}

fn append_text(
  items: &mut Vec<InlineItem>,
  text: &str,
  style: TextStyle,
  span: TextSpan<'_, '_>,
  fields: &mut fields::Fields,
) {
  let mut buffer = String::new();
  let mut text = text
    .chars()
    .scan(span.range.start.value(), |offset, character| {
      let position = *offset;
      *offset = offset.saturating_add(character.len_utf16() as u32);
      Some((position, character))
    })
    .peekable();
  while let Some((position, character)) = text.next() {
    // A bookmark inside tracked deletions follows the next surviving CP
    // of the joined paragraph, including an inserted replacement heading.
    while span.anchors.front().is_some_and(|(cp, _)| *cp <= position)
      && let Some((_, name)) = span.anchors.pop_front()
    {
      flush_text(items, &mut buffer, &style);
      items.push(InlineItem::BookmarkStart(name));
    }
    if fields.consume(character, position, &span, &style, items, &mut buffer) {
      continue;
    }
    if span.part.part() == FieldDocumentPart::Main
      && let Some(note) = span.notes.reference(position, character)
    {
      span.references.push(note);
      if note.is_automatically_numbered() && character == '\u{2}' {
        flush_text(items, &mut buffer, &style);
        span.notes.push_mark(note, items, &style);
        continue;
      }
    }
    match character {
      // Word saves w:pgNum as a special NUL in DOC, including in the
      // body. A plain NUL has no visible advance in the fixed output.
      '\0' if span.special => {
        flush_text(items, &mut buffer, &style);
        items.push(fields::pagination_run(
          style.clone(),
          super::DynamicFieldKind::Page {
            number_format: FieldNumberFormat::PageStyle,
          },
        ));
      }
      '\u{3}' | '\u{4}' if span.part.part() == FieldDocumentPart::Header => {
        flush_text(items, &mut buffer, &style);
        items.push(notes::separator_mark(&style, character == '\u{4}'));
      }
      '\u{2}' => {
        if let Some(mark) = span.notes.body_mark(span.part.part(), &style) {
          flush_text(items, &mut buffer, &style);
          items.push(mark);
        }
      }
      '\u{1}' => {
        if let Some(mut item) = picture::import(span.file, span.pictures, span.part, position) {
          flush_text(items, &mut buffer, &style);
          if let InlineItem::Image(image) = &mut item {
            super::apply_legacy_image_run_metrics(image, &style);
          }
          items.push(item);
        }
      }
      '\u{8}' => {
        let first = span
          .drawings
          .partition_point(|drawing| drawing.cp < position);
        for drawing in span.drawings[first..]
          .iter()
          .take_while(|drawing| drawing.cp == position)
        {
          flush_text(items, &mut buffer, &style);
          items.push(drawing.item_for_paragraph(span.in_table));
        }
      }
      '\u{c}' => {
        flush_text(items, &mut buffer, &style);
        if !span.suppress_final_section_break || text.peek().is_some() {
          items.push(InlineItem::PageBreak);
        }
      }
      '\u{b}' => {
        if let Some(clear) = span.line_break_clear {
          flush_text(items, &mut buffer, &style);
          items.push(InlineItem::ClearLineBreak(clear));
        } else {
          buffer.push('\n');
        }
      }
      '\r' if position + 1 < span.paragraph_end => buffer.push('\n'),
      '\t' => buffer.push('\t'),
      '\u{1e}' => {
        flush_text(items, &mut buffer, &style);
        let mut hyphen_style = style.clone();
        hyphen_style.wordprocessingml_no_break_hyphen = true;
        items.push(super::plain_text_inline("\u{2011}".into(), hyphen_style));
      }
      '\u{1f}' => buffer.push('\u{00ad}'),
      // MS-DOC Copts60.fLeaveBackslashAlone is the inverse of
      // ECMA-376 §17.15.3.6. Convert only displayed text, after processing
      // field instructions and without changing the original character CP.
      '\\'
        if span.symbol.is_none()
          && span
            .file
            .table
            .document_properties
            .as_ref()
            .is_some_and(|properties| {
              !compatibility_options_80(&properties.value)
                .word6
                .leave_backslash_alone
            }) =>
      {
        buffer.push('¥')
      }
      character if !character.is_control() => buffer.push(span.symbol.unwrap_or(character)),
      _ => {}
    }
  }
  if !buffer.is_empty() {
    let text = super::run_display_text(buffer, &style);
    items.push(super::plain_text_inline(text, style));
  }
}

fn flush_text(items: &mut Vec<InlineItem>, buffer: &mut String, style: &TextStyle) {
  if !buffer.is_empty() {
    let text = super::run_display_text(std::mem::take(buffer), style);
    items.push(super::plain_text_inline(text, style.clone()));
  }
}

fn apply_character_base_properties(fonts: &FontTable, target: &mut TextStyle, props: &GrpPrl) {
  for property in &props.properties {
    if let SprmKind::Known(sprm) = property.sprm.kind() {
      apply_character_property(fonts, target, sprm, &property.operand);
    }
  }
}

fn apply_character_run_properties(
  file: &DocFile,
  fonts: &FontTable,
  target: &mut TextStyle,
  paragraph_style: &TextStyle,
  props: &GrpPrl,
  suppress_toc_hyperlink_style: bool,
  marks: &mut CharacterMarks,
) -> Result<()> {
  for property in &props.properties {
    if let SprmKind::Known(sprm) = property.sprm.kind() {
      match (sprm, &property.operand) {
        (KnownSprm::CSymbol, SprmOperand::Dword([f0, f1, c0, c1])) => {
          marks.symbol = Some((
            u16::from_le_bytes([*f0, *f1]),
            u16::from_le_bytes([*c0, *c1]),
          ));
        }
        (_, SprmOperand::Toggle(value) | SprmOperand::Byte(value)) if marks.apply(sprm, *value) => {
        }
        (KnownSprm::CIstd, SprmOperand::Word(bytes)) => {
          let style_index = u16::from_le_bytes(*bytes);
          let highlight = target.highlight;
          let right_to_left = target.right_to_left;
          target.clone_from(paragraph_style);
          let definition = file
            .table
            .styles
            .as_ref()
            .and_then(|styles| styles.value.styles.get(usize::from(style_index)))
            .and_then(|style| style.definition.as_ref());
          if definition.is_some_and(|style| {
            style.base.style_kind == StyleKind::Character
              && !(suppress_toc_hyperlink_style
                && style.base.invariant_style_id == HYPERLINK_STYLE_ID)
          }) {
            let style = file.style_properties(style_index)?;
            apply_character_base_properties(fonts, target, &style.character_properties);
          }
          // MS-DOC preserves direction, highlight, symbols, and revision
          // marks across a character style change.
          target.highlight = highlight;
          target.right_to_left = right_to_left;
        }
        _ => apply_character_property(fonts, target, sprm, &property.operand),
      }
    }
  }
  Ok(())
}

fn run_language(bytes: [u8; 2]) -> Option<Arc<str>> {
  ooxmlsdk_formula::calc::number_format::windows_language_tag(u16::from_le_bytes(bytes))
    .map(Arc::from)
}

fn apply_character_property(
  fonts: &FontTable,
  target: &mut TextStyle,
  sprm: KnownSprm,
  operand: &SprmOperand,
) {
  match (sprm, operand) {
    (KnownSprm::CHps | KnownSprm::CHpsBi, SprmOperand::Word(bytes)) => {
      let half_points = u16::from_le_bytes(*bytes);
      if half_points <= 3276 {
        // Word preserves even zero in CHps and CHpsBi on reopen. Both
        // zero and one render at the minimum half-point em in either slot.
        let size = f32::from(half_points.max(1)) / 2.0;
        if sprm == KnownSprm::CHps {
          super::properties::set_font_size_preserving_automatic_escapement(target, size);
        } else {
          super::properties::set_complex_font_size_preserving_automatic_escapement(target, size);
        }
      }
    }
    (KnownSprm::CIss, SprmOperand::Byte(value)) => {
      let alignment = match value {
        0 => w::VerticalPositionValues::Baseline,
        1 => w::VerticalPositionValues::Superscript,
        2 => w::VerticalPositionValues::Subscript,
        _ => return,
      };
      super::properties::apply_vertical_text_alignment(target, alignment);
    }
    (KnownSprm::CHpsPos, SprmOperand::Word(bytes)) => {
      let half_points = i16::from_le_bytes(*bytes);
      if (-3168..=3168).contains(&half_points) {
        super::properties::set_run_position(target, f32::from(half_points) / 2.0);
      }
    }
    (KnownSprm::CDxaSpace, SprmOperand::Word4(bytes)) => {
      target.character_spacing_pt = f32::from(i16::from_le_bytes(*bytes)) / 20.0;
    }
    (KnownSprm::CHpsKern, SprmOperand::Word(bytes)) => {
      let minimum = u16::from_le_bytes(*bytes);
      target.kerning_minimum_size_pt = Some(if minimum == 0 {
        f32::INFINITY
      } else {
        f32::from(minimum) / 2.0
      });
    }
    (KnownSprm::CRgLid0 | KnownSprm::CRgLid0_80, SprmOperand::Word(bytes)) => {
      target.language = run_language(*bytes);
    }
    (KnownSprm::CRgLid1 | KnownSprm::CRgLid1_80, SprmOperand::Word(bytes)) => {
      target.east_asia_language = run_language(*bytes);
    }
    (KnownSprm::CLidBi, SprmOperand::Word(bytes)) => {
      target.bidi_language = run_language(*bytes);
    }
    (KnownSprm::CIdctHint, SprmOperand::Byte(value)) => {
      // MS-DOC sprmCIdctHint selects the same ambiguous-character
      // font slots as ST_Hint. 0xff explicitly removes inherited guidance.
      use ooxmlsdk_fonts::WordprocessingFontTypeHint;
      target.wordprocessingml_font_hint = match value {
        0 => Some(WordprocessingFontTypeHint::Default),
        1 => Some(WordprocessingFontTypeHint::EastAsia),
        2 => Some(WordprocessingFontTypeHint::ComplexScript),
        0xff => None,
        _ => return,
      };
    }
    (KnownSprm::CRgFtc0, SprmOperand::Word(bytes)) => {
      (target.font_family, target.fallback_font_family) = fonts.names(u16::from_le_bytes(*bytes));
    }
    (KnownSprm::CRgFtc1, SprmOperand::Word(bytes)) => {
      (
        target.east_asia_font_family,
        target.east_asia_fallback_font_family,
      ) = fonts.names(u16::from_le_bytes(*bytes));
    }
    (KnownSprm::CRgFtc2, SprmOperand::Word(bytes)) => {
      (
        target.high_ansi_font_family,
        target.high_ansi_fallback_font_family,
      ) = fonts.names(u16::from_le_bytes(*bytes));
    }
    (KnownSprm::CFtcBi, SprmOperand::Word(bytes)) => {
      (
        target.complex_font_family,
        target.complex_fallback_font_family,
      ) = fonts.names(u16::from_le_bytes(*bytes));
    }
    (KnownSprm::CFBold, SprmOperand::Toggle(value)) => apply_toggle(&mut target.bold, *value),
    (KnownSprm::CFItalic, SprmOperand::Toggle(value)) => apply_toggle(&mut target.italic, *value),
    (KnownSprm::CFOutline, SprmOperand::Toggle(value)) => {
      apply_toggle(&mut target.legacy_outline, *value)
    }
    (KnownSprm::CFShadow, SprmOperand::Toggle(value)) => {
      apply_toggle(&mut target.legacy_shadow, *value)
    }
    (kind @ (KnownSprm::CFEmboss | KnownSprm::CFImprint), SprmOperand::Toggle(value)) => {
      let effect = if kind == KnownSprm::CFEmboss {
        LegacyTextRelief::Embossed
      } else {
        LegacyTextRelief::Engraved
      };
      let mut enabled = target.legacy_relief == effect;
      apply_toggle(&mut enabled, *value);
      target.legacy_relief.set_effect(effect, enabled);
    }
    (KnownSprm::CFCaps, SprmOperand::Toggle(value)) => apply_toggle(&mut target.uppercase, *value),
    (KnownSprm::CFSmallCaps, SprmOperand::Toggle(value)) => {
      apply_toggle(&mut target.small_caps, *value)
    }
    (KnownSprm::CFStrike, SprmOperand::Toggle(value)) => {
      apply_toggle(&mut target.strikethrough, *value)
    }
    (KnownSprm::CFVanish, SprmOperand::Toggle(value)) => apply_toggle(&mut target.hidden, *value),
    (KnownSprm::CFBiDi, SprmOperand::Toggle(value @ (0 | 1 | 129))) => {
      let mut rtl = target.right_to_left.unwrap_or_default();
      apply_toggle(&mut rtl, *value);
      target.right_to_left = Some(rtl);
    }
    (KnownSprm::CKul, SprmOperand::Byte(value)) => target.underline = *value != 0,
    (KnownSprm::CShd | KnownSprm::CShd80, operand) => {
      if let Some(shading) = shading::text(operand) {
        target.wordprocessing_run_shading = shading.solid_color();
      }
    }
    (KnownSprm::CHighlight, SprmOperand::Byte(value @ 0..=16)) => {
      target.highlight = indexed_color(*value);
    }
    (KnownSprm::CBrc | KnownSprm::CBrc80, operand) => {
      if let Some(border) = border_operand(operand) {
        target.word_run_border = Some(border.or_else(|| {
          let space = match operand {
            SprmOperand::Border(brc) if brc.border_type == 0 => brc.spacing,
            SprmOperand::Dword([_, 0, _, flags]) => flags & 31,
            _ => 0,
          };
          super::run_border_gap(f32::from(space))
        }));
      }
    }
    (KnownSprm::CIco, SprmOperand::Byte(value @ 0..=16)) => {
      target.color = indexed_color(*value).unwrap_or_default();
      target.color_is_automatic = *value == 0;
    }
    (KnownSprm::CCv, SprmOperand::Dword([r, g, b, 0])) => {
      target.color = RgbColor {
        r: *r,
        g: *g,
        b: *b,
      };
      target.color_is_automatic = false;
    }
    (KnownSprm::CCv, SprmOperand::Dword([_, _, _, 0xff])) => {
      target.color = RgbColor::default();
      target.color_is_automatic = true;
    }
    _ => {}
  }
}

fn border_operand(operand: &SprmOperand) -> Option<Option<BorderStyle>> {
  match operand {
    SprmOperand::Border(border) => Some(table::border(*border)),
    SprmOperand::Dword(bytes) => {
      let mut reader = Reader::new(std::io::Cursor::new(bytes)).ok()?;
      Some(table::border80(Brc80::read_from(&mut reader).ok()?))
    }
    _ => None,
  }
}

fn rgb(color: ColorRef) -> RgbColor {
  if color.auto == 0xff {
    RgbColor { r: 0, g: 0, b: 0 }
  } else {
    RgbColor {
      r: color.red,
      g: color.green,
      b: color.blue,
    }
  }
}

fn indexed_color(index: u8) -> Option<RgbColor> {
  // Ico zero is automatic. Its effective color depends on the property.
  const COLORS: [u32; 16] = [
    0x000000, 0x0000ff, 0x00ffff, 0x00ff00, 0xff00ff, 0xff0000, 0xffff00, 0xffffff, 0x000080,
    0x008080, 0x008000, 0x800080, 0x800000, 0x808000, 0x808080, 0xc0c0c0,
  ];
  let [_, r, g, b] = COLORS
    .get(usize::from(index.checked_sub(1)?))?
    .to_be_bytes();
  Some(RgbColor { r, g, b })
}

fn apply_toggle(value: &mut bool, operand: u8) {
  match operand {
    0 => *value = false,
    1 => *value = true,
    129 => *value = !*value,
    _ => {}
  }
}

#[derive(Clone, Copy)]
struct JustificationMode {
  version: FibVersion,
  install_language: u16,
  default_rtl: bool,
}

impl JustificationMode {
  fn new(version: FibVersion, install_language: u16) -> Self {
    Self {
      version,
      install_language,
      default_rtl: rtl_install_language(install_language),
    }
  }

  fn for_direct_format(self, inherited_rtl: bool) -> Self {
    // Word upgrades styles using FibBase.lid. For direct PJc80, Word
    // 2000 uses the style direction. The transition starts at 0xC2 for
    // RTL installations. An explicit PFBiDi always takes precedence.
    let inherited = self.version.n_fib() > 0xc2
      || (self.version == FibVersion::Compatibility(0xc2) && self.default_rtl);
    Self {
      default_rtl: if inherited {
        inherited_rtl
      } else {
        self.default_rtl
      },
      ..self
    }
  }
}

fn apply_paragraph_properties(
  format: &mut ParagraphFormat,
  props: &GrpPrl,
  decimal_tab_symbols: OfficeNumberSeparators,
  mode: JustificationMode,
) {
  frame::apply(format, props);
  let mut justification = None;
  let mut direction = None;
  for property in &props.properties {
    let SprmKind::Known(sprm) = property.sprm.kind() else {
      continue;
    };
    match (sprm, &property.operand) {
      (KnownSprm::PShd | KnownSprm::PShd80, operand) => {
        if let Some(shading) = shading::text(operand) {
          format.shading = Some(shading);
        }
      }
      (KnownSprm::PJc80, _) if mode.version.n_fib() >= FibVersion::Word2002.n_fib() => {
        // Word imports the obsolete physical value when upgrading older FIBs.
        // Word 2002 and later FIBs use the logical sprmPJc.
      }
      (KnownSprm::PJc | KnownSprm::PJc80, SprmOperand::Byte(value)) => {
        use ParagraphAdjust::{Block, Center, End, Left, Right, Start};
        // MS-DOC sprmPJc. Word upgrades PJc80=4 as distribute too.
        // Direct formatting replaces all three settings, including an
        // inherited stretched last line or a Kashida reservation.
        justification = Some(match value {
          0 if sprm == KnownSprm::PJc => (Start, Left, None),
          0 => (Left, Left, None),
          1 => (Center, Left, None),
          2 if sprm == KnownSprm::PJc => (End, Left, None),
          2 => (Right, Left, None),
          3 | 9 => (Block, Left, None),
          4 => (Block, Block, None),
          5 => (Block, Left, Some(KashidaLevel::Medium)),
          7 => (Block, Left, Some(KashidaLevel::High)),
          8 => (Block, Left, Some(KashidaLevel::Low)),
          _ => continue,
        });
      }
      (KnownSprm::PFBiDi, SprmOperand::Byte(value)) => {
        direction = Some(*value != 0);
      }
      (KnownSprm::PFPageBreakBefore, SprmOperand::Byte(value)) => {
        format.page_break_before = *value != 0;
        format.page_break_before_set = true;
      }
      (KnownSprm::PFKeep, SprmOperand::Byte(value)) => {
        format.keep_lines = *value != 0;
        format.keep_lines_set = true;
      }
      (KnownSprm::PFKeepFollow, SprmOperand::Byte(value)) => {
        format.keep_with_next = *value != 0;
        format.keep_with_next_set = true;
      }
      (KnownSprm::PFWidowControl, SprmOperand::Byte(value)) => {
        format.widow_control = Some(*value != 0);
      }
      (KnownSprm::PFNoLineNumb, SprmOperand::Byte(value)) => {
        format.suppress_line_numbers = Some(*value != 0);
      }
      (KnownSprm::PFOverflowPunct, SprmOperand::Byte(value)) => {
        format.overflow_punctuation = Some(*value != 0);
      }
      (KnownSprm::PFUsePgsuSettings, SprmOperand::Byte(value)) => {
        format.snap_to_grid = Some(*value != 0);
      }
      (KnownSprm::PFAdjustRight, SprmOperand::Byte(value)) => {
        format.adjust_right_indent = Some(*value != 0);
      }
      (KnownSprm::PDxaLeft | KnownSprm::PDxaLeft80, SprmOperand::Word4(bytes)) => {
        format.indent_left_pt = f32::from(i16::from_le_bytes(*bytes)) / 20.0;
        format.indent_left_set = true;
      }
      (KnownSprm::PDxaRight | KnownSprm::PDxaRight80, SprmOperand::Word4(bytes)) => {
        format.indent_right_pt = f32::from(i16::from_le_bytes(*bytes)) / 20.0;
        format.indent_right_set = true;
      }
      (KnownSprm::PDxaLeft1 | KnownSprm::PDxaLeft180, SprmOperand::Word4(bytes)) => {
        format.first_line_indent_pt = f32::from(i16::from_le_bytes(*bytes)) / 20.0;
        format.first_line_indent_set = true;
      }
      (KnownSprm::PDyaBefore, SprmOperand::Word5(bytes)) => {
        format.spacing_before_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
        format.spacing_before_set = true;
      }
      (KnownSprm::PDyaAfter, SprmOperand::Word5(bytes)) => {
        format.spacing_after_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
        format.spacing_after_set = true;
      }
      (KnownSprm::PFDyaBeforeAuto, SprmOperand::Byte(value)) => {
        // MS-DOC 2.6.1 only overrides PDyaBefore/After when HTML auto
        // spacing is supported. With fDontUseHTMLParagraphAutoSpacing,
        // Word keeps the stored twips on both sides of a binary paragraph.
        format
          .set_automatic_spacing_before(*value != 0 && !format.additive_paragraph_spacing, false);
      }
      (KnownSprm::PFDyaAfterAuto, SprmOperand::Byte(value)) => {
        format
          .set_automatic_spacing_after(*value != 0 && !format.additive_paragraph_spacing, false);
      }
      (KnownSprm::PFContextualSpacing, SprmOperand::Byte(value)) => {
        format.contextual_spacing = *value != 0;
        format.contextual_spacing_set = true;
      }
      (
        KnownSprm::PBrcTop
        | KnownSprm::PBrcLeft
        | KnownSprm::PBrcBottom
        | KnownSprm::PBrcRight
        | KnownSprm::PBrcBetween
        | KnownSprm::PBrcBar
        | KnownSprm::PBrcTop80
        | KnownSprm::PBrcLeft80
        | KnownSprm::PBrcBottom80
        | KnownSprm::PBrcRight80
        | KnownSprm::PBrcBetween80
        | KnownSprm::PBrcBar80,
        operand,
      ) => {
        let Some(border) = border_operand(operand) else {
          continue;
        };
        let side = match sprm {
          KnownSprm::PBrcTop | KnownSprm::PBrcTop80 => &mut format.borders.top,
          KnownSprm::PBrcLeft | KnownSprm::PBrcLeft80 => &mut format.borders.left,
          KnownSprm::PBrcBottom | KnownSprm::PBrcBottom80 => &mut format.borders.bottom,
          KnownSprm::PBrcRight | KnownSprm::PBrcRight80 => &mut format.borders.right,
          KnownSprm::PBrcBetween | KnownSprm::PBrcBetween80 => &mut format.borders.between,
          _ => &mut format.borders.bar,
        };
        *side = border;
      }
      (KnownSprm::PDyaLine, SprmOperand::Dword([a, b, c, d])) => {
        let line = i16::from_le_bytes([*a, *b]);
        let multiple = u16::from_le_bytes([*c, *d]);
        let (rule, value) = match (line, multiple) {
          (value, 0) if value < 0 => (
            LineHeightRule::Exact,
            f32::from(value.unsigned_abs()) / 20.0,
          ),
          (value, 0) => (LineHeightRule::AtLeast, f32::from(value) / 20.0),
          (value, 1) if value >= 0 => (
            LineHeightRule::Auto,
            f32::from(value) / crate::units::WORD_LINE_HEIGHT_UNITS_PER_LINE,
          ),
          _ => continue,
        };
        format.line_height_rule = rule;
        format.line_height_pt = Some(value);
        format.line_height_set = true;
      }
      (KnownSprm::PChgTabsPapx, SprmOperand::ParagraphChangeTabsPapx(changes)) => {
        apply_tab_changes(
          format,
          changes
            .deleted_positions
            .iter()
            .map(|&position| (position, 25)),
          &changes.added,
          decimal_tab_symbols,
        );
      }
      (KnownSprm::PChgTabs, SprmOperand::ParagraphChangeTabs(changes)) => {
        apply_tab_changes(
          format,
          changes
            .deleted
            .iter()
            .map(|stop| (stop.position, stop.close_distance)),
          &changes.added,
          decimal_tab_symbols,
        );
      }
      _ => {}
    }
  }
  if let Some(rtl) = direction {
    // Word 97 en-US consumes the direction for PJc80 conversion only.
    if mode.version != FibVersion::Word97 || mode.install_language != 0x0409 {
      format.bidi = rtl;
      format.bidi_set = true;
    }
    // Switching an RTL installation's paragraph to LTR supplies a right
    // edge when that layer has no explicit justification.
    if !rtl && mode.version.n_fib() <= 0xc2 && rtl_install_language(mode.install_language) {
      justification.get_or_insert((ParagraphAdjust::End, ParagraphAdjust::Left, None));
    }
  }
  if let Some((adjust, last_line_adjust, kashida)) = justification {
    // sprmPJc80 names a physical edge. Word upgrades each property group
    // with its own direction or the applicable default before inheritance.
    // sprmPJc already names a logical edge.
    let exchange = direction.unwrap_or(mode.default_rtl);
    format.justification.adjust = match (adjust, exchange) {
      (ParagraphAdjust::Left, true) => ParagraphAdjust::End,
      (ParagraphAdjust::Right, true) => ParagraphAdjust::Start,
      _ => adjust,
    };
    format.justification.last_line_adjust = last_line_adjust;
    format.justification.kashida = kashida;
    format.justification.logical_start = adjust == ParagraphAdjust::Start;
    format.justification.physical_left = adjust == ParagraphAdjust::Left;
    format.alignment = format.justification.alignment();
    format.justification_set = true;
  }
}

fn apply_tab_changes(
  format: &mut ParagraphFormat,
  deleted: impl Iterator<Item = (i16, i16)>,
  added: &[AddedTabStop],
  decimal_tab_symbols: OfficeNumberSeparators,
) {
  for (position, distance) in deleted {
    let position = i32::from(position);
    let distance = i32::from(distance.max(25));
    format.tab_stops.retain(|stop| {
      let twips = (stop.position_pt * 20.0).round() as i32;
      (twips - position).abs() > distance
    });
  }
  for stop in added {
    let alignment = match stop.descriptor.alignment {
      0 | 6 => TabStopAlignment::Left,
      1 => TabStopAlignment::Center,
      2 => TabStopAlignment::Right,
      3 => TabStopAlignment::Decimal(decimal_tab_symbols),
      _ => continue,
    };
    let leader = match stop.descriptor.leader {
      1 => TabLeader::Dot,
      2 => TabLeader::Hyphen,
      3 => TabLeader::Underscore,
      4 => TabLeader::Heavy,
      5 => TabLeader::MiddleDot,
      _ => TabLeader::None,
    };
    let position_pt = f32::from(stop.position) / 20.0;
    format
      .tab_stops
      .retain(|stop| stop.position_pt != position_pt);
    format.tab_stops.push(TabStop {
      position_pt,
      alignment,
      leader,
    });
  }
  format
    .tab_stops
    .sort_by(|a, b| a.position_pt.total_cmp(&b.position_pt));
  format.tab_stops_set = true;
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn packed_picture_colors_resolve_theme_slots_and_luminance() {
    use olecfsdk::doc::DocOfficeArtColor::Other;
    assert_eq!(
      drawing::rgb(Other(0xd500_ffff)),
      Some(RgbColor {
        r: 233,
        g: 113,
        b: 50
      })
    );
    assert_eq!(
      drawing::rgb(Other(0xd000_ff99)),
      Some(RgbColor {
        r: 102,
        g: 102,
        b: 102
      })
    );
    assert_eq!(
      drawing::rgb(Other(0xd100_99ff)),
      Some(RgbColor {
        r: 153,
        g: 153,
        b: 153
      })
    );
    assert_eq!(drawing::rgb(Other(0xdf00_ffff)), None);
  }

  #[test]
  fn physical_justification_uses_the_direction_in_its_own_property_group() {
    use FibVersion::{Compatibility, Word97, Word2000, Word2007};
    use ParagraphAdjust::{Center, End, Left, Right, Start};
    let apply = |format: &mut ParagraphFormat, bytes: &[u8], mode| {
      apply_paragraph_properties(
        format,
        &GrpPrl::from_bytes(bytes).unwrap(),
        Default::default(),
        mode,
      );
    };
    for (version, lid, bidi, explicit, inherited, reset) in [
      (Word97, 0x0409, false, Start, Right, Center),
      (Word97, 0x040d, true, Start, Start, End),
      (Compatibility(0xc2), 0x0409, true, Start, Right, Center),
      (Compatibility(0xc2), 0x040d, true, Start, Start, End),
      (Word2000, 0x0409, true, Start, Start, Center),
      (Word2007, 0x0409, true, Left, Left, Center),
    ] {
      let mode = JustificationMode::new(version, lid);
      let mut format = ParagraphFormat::default();
      apply(&mut format, &[0x03, 0x24, 2, 0x41, 0x24, 1], mode);
      assert_eq!((format.bidi, format.justification.adjust), (bidi, explicit));
      let direct = mode.for_direct_format(format.bidi);
      apply(&mut format, &[0x03, 0x24, 2], direct);
      assert_eq!(format.justification.adjust, inherited);
      apply(&mut format, &[0x41, 0x24, 1, 0x61, 0x24, 1], mode);
      apply(&mut format, &[0x41, 0x24, 0], direct);
      assert_eq!(format.justification.adjust, reset);
    }
    for (version, expected) in [
      (Word97, Start),
      (Compatibility(0xc2), Right),
      (Word2000, Right),
    ] {
      let mut format = ParagraphFormat::default();
      let mode = JustificationMode::new(version, 0x040d);
      apply(&mut format, &[0x03, 0x24, 2], mode);
      assert_eq!(format.justification.adjust, Start);
      apply(&mut format, &[0x03, 0x24, 2], mode.for_direct_format(false));
      assert_eq!(format.justification.adjust, expected);
    }
  }

  #[test]
  fn direct_justification_replaces_the_styles_last_line_and_kashida() {
    use ParagraphAdjust::{Block, Left};
    let mut format = ParagraphFormat::default();
    for (property, value, last_line, kashida) in [
      (0x03, 4, Block, None),
      (0x61, 3, Left, None),
      (0x61, 5, Left, Some(KashidaLevel::Medium)),
      (0x61, 7, Left, Some(KashidaLevel::High)),
      (0x61, 8, Left, Some(KashidaLevel::Low)),
      (0x61, 4, Block, None),
      (0x61, 9, Left, None),
    ] {
      apply_paragraph_properties(
        &mut format,
        &GrpPrl::from_bytes(&[property, 0x24, value]).unwrap(),
        Default::default(),
        JustificationMode::new(FibVersion::Word2000, 0x0409),
      );
      assert_eq!(format.justification.adjust, Block);
      assert_eq!(format.justification.last_line_adjust, last_line);
      assert_eq!(format.justification.kashida, kashida);
    }
  }

  #[test]
  fn zero_multiple_overrides_inherited_spacing_without_becoming_a_minimum() {
    let mut format = ParagraphFormat {
      line_height_rule: LineHeightRule::Exact,
      line_height_pt: Some(14.0),
      ..Default::default()
    };
    for (multiple, expected) in [(1, LineHeightRule::Auto), (0, LineHeightRule::AtLeast)] {
      let props = GrpPrl::from_bytes(&[0x12, 0x64, 0, 0, multiple, 0]).unwrap();
      apply_paragraph_properties(
        &mut format,
        &props,
        Default::default(),
        JustificationMode::new(FibVersion::Word2007, 0x0409),
      );
      assert!(format.line_height_set);
      assert_eq!(format.line_height_rule, expected);
      assert_eq!(format.line_height_pt, Some(0.0));
    }
  }
}
