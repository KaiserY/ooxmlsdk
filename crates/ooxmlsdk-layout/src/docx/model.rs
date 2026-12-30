use std::collections::BTreeMap;
use std::sync::Arc;

use bytes::Bytes;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart as c;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk::schemas::schemas_openxmlformats_org_wordprocessingml_2006_main as w;
use ooxmlsdk::schemas::{
  schemas_microsoft_com_office_drawing_2012_chart_style as cs,
  schemas_microsoft_com_office_drawing_2014_chartex as cx,
};

use crate::model::common_rgb;
pub(crate) use crate::model::{
  BorderCompoundPattern, BorderDashPattern, BorderRelief, BorderStyle, CellBordersModel,
  DynamicFieldKind, FieldNumberFormat, FormWidget, FormWidgetKind, ImageCrop, LegacyTextRelief,
  LineNumbering, PageBorderArt, PageBorderDisplay, PageSetup, RgbColor, TextStyle,
};
use crate::{common, units};

#[derive(Clone, Debug)]
pub(crate) struct DocxDocument {
  pub page: PageSetup,
  pub page_background_gradient: Option<super::page_background::LinearGradient>,
  pub page_background_pattern: Option<common::PatternFill>,
  pub page_background_texture: Option<InlineShapeImageFill>,
  pub line_number_style: TextStyle,
  pub note_separator_style: TextStyle,
  pub footnote_separator_stories: NoteSeparatorStories,
  pub endnote_separator_stories: NoteSeparatorStories,
  pub default_tab_stop_pt: f32,
  pub hyphenation: HyphenationSettings,
  pub compatibility_mode: u16,
  pub justify_lines_with_shrinking: bool,
  pub do_not_expand_shift_return: bool,
  pub suppress_top_spacing: bool,
  pub even_and_odd_headers: bool,
  pub split_page_break_and_paragraph_mark: bool,
  pub form_widgets: Vec<FormWidget>,
  pub sections: Vec<ImportedSection>,
  /// Print-time TOC reconstruction reads reference pages from the original
  /// cached story. Its bookmark destinations still use the final story.
  pub toc_print_cache: Option<Box<TocPrintCache>>,
  pub header_blocks: Vec<Block>,
  pub footer_blocks: Vec<Block>,
  pub first_header_blocks: Vec<Block>,
  pub first_footer_blocks: Vec<Block>,
  pub footnote_blocks: Vec<Block>,
  pub footnotes: BTreeMap<i64, Vec<Block>>,
  pub footnote_numbering: Vec<NoteNumberingSpec>,
  pub footnote_positions: Vec<w::FootnotePositionValues>,
  pub endnotes: BTreeMap<i64, Vec<Block>>,
  pub endnote_numbering: Vec<NoteNumberingSpec>,
  pub endnote_position: w::EndnotePositionValues,
  pub title_page: bool,
  /// A Cover Pages building block with first-section numbering from zero
  /// contributes a physical page, but Word excludes it from NUMPAGES.
  pub num_pages_excludes_cover: bool,
  pub blocks: Vec<Block>,
}

#[derive(Clone, Debug)]
pub(crate) struct TocPrintCache {
  pub source_blocks: Vec<Vec<Block>>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct NoteSeparatorStories {
  pub separator: Vec<Block>,
  pub continuation_separator: Vec<Block>,
  pub continuation_notice: Vec<Block>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HyphenationSettings {
  pub automatic: bool,
  pub automatic_languages: super::hyphenation::AvailableLanguages,
  pub consecutive_line_limit: u16,
  pub zone_pt: f32,
  pub do_not_hyphenate_caps: bool,
  pub page_bottom: PageBottomHyphenation,
}

impl Default for HyphenationSettings {
  fn default() -> Self {
    Self {
      automatic: false,
      automatic_languages: Default::default(),
      consecutive_line_limit: 0,
      // ECMA-376 Part 1 §17.15.1.53 initializes an omitted zone to
      // 360 twentieths of a point.
      zone_pt: 18.0,
      do_not_hyphenate_caps: false,
      // [MS-DOCX] makes an omitted useWord2013TrackBottomHyphenation setting
      // use the Word 2013 behavior: move the whole bottom line.
      page_bottom: PageBottomHyphenation::MoveLine,
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PageBottomHyphenation {
  Allow,
  MoveWord,
  #[default]
  MoveLine,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NoteNumberingSpec {
  pub format: w::NumberFormatValues,
  pub start: i32,
  pub restart: w::RestartNumberValues,
}

#[derive(Clone, Debug)]
pub(crate) struct DiscardedSectionCarrier {
  pub spacing_after_pt: f32,
  pub style_id: Option<Arc<str>>,
}

#[derive(Clone, Debug)]
pub(crate) struct ImportedSection {
  pub(super) note_reference_order: super::note_reference_order::Order,
  pub break_kind: SectionBreakKind,
  pub discarded_carrier: Option<DiscardedSectionCarrier>,
  pub section_properties: Option<w::SectionProperties>,
  pub page_vertical_alignment: w::VerticalJustificationValues,
  pub restart_line_numbers: bool,
  pub page: PageSetup,
  pub columns: SectionColumns,
  pub title_page: bool,
  pub header_blocks: Vec<Block>,
  pub footer_blocks: Vec<Block>,
  pub first_header_blocks: Vec<Block>,
  pub first_footer_blocks: Vec<Block>,
  pub even_header_blocks: Vec<Block>,
  pub even_footer_blocks: Vec<Block>,
  pub blocks: Vec<Block>,
}

impl ImportedSection {
  pub(super) fn story_blocks_mut(&mut self) -> [&mut [Block]; 7] {
    [
      &mut self.blocks,
      &mut self.header_blocks,
      &mut self.footer_blocks,
      &mut self.first_header_blocks,
      &mut self.first_footer_blocks,
      &mut self.even_header_blocks,
      &mut self.even_footer_blocks,
    ]
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SectionColumns {
  pub count: usize,
  pub gap_pt: f32,
  /// Horizontal grid pitch in the section's Normal style, independent of
  /// a paragraph's run size and vertical snapToGrid setting.
  pub character_pitch_pt: Option<f32>,
  /// Section-level flow order; independent of paragraph/text bidi direction.
  pub right_to_left: bool,
  pub separator: bool,
  pub unbalanced: bool,
  /// Unlike final-section balancing, an implicit follow caused by a wrapping
  /// drawing can rebalance an earlier section page. Only noColumnBalance
  /// suppresses this; the absence of a following continuous section does not.
  pub balance_on_wrap_follow: bool,
  pub balanced_height_pt: Option<f32>,
  /// Deferred balance of a multi-page section's final page. The page index
  /// is section-relative; earlier pages retain their full column height.
  pub pending_balance: Option<(usize, f32)>,
  /// Layout-only sum of the content heights in columns completed before the
  /// current column. Import initializes this to zero; pagination distinguishes
  /// a naturally filled column from an authored early column break.
  pub completed_content_height_pt: f32,
  /// Highest consumed column on the current physical page. An authored
  /// column break preserves unequal column heights at a section boundary.
  pub completed_column_max_height_pt: f32,
  /// Authored breaks fix the partition only on the physical page containing
  /// them. Later pages of the same section can still balance automatically.
  pub authored_column_break_on_page: bool,
  pub explicit_count: usize,
  pub explicit_widths_pt: [f32; 45],
  pub explicit_gaps_pt: [f32; 44],
}

impl Default for SectionColumns {
  fn default() -> Self {
    Self {
      count: 1,
      gap_pt: 36.0,
      character_pitch_pt: None,
      right_to_left: false,
      separator: false,
      unbalanced: false,
      balance_on_wrap_follow: true,
      balanced_height_pt: None,
      pending_balance: None,
      completed_content_height_pt: 0.0,
      completed_column_max_height_pt: 0.0,
      authored_column_break_on_page: false,
      explicit_count: 0,
      explicit_widths_pt: [0.0; 45],
      explicit_gaps_pt: [0.0; 44],
    }
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SectionBreakKind {
  Continuous,
  NextPage,
  NextColumn,
  EvenPage,
  OddPage,
}

#[derive(Clone, Debug)]
pub(crate) enum Block {
  Paragraph(Box<Paragraph>),
  Table(Table),
  Frame(FloatingFrame),
}

impl Block {
  pub(crate) fn paragraph(paragraph: Paragraph) -> Self {
    Self::Paragraph(Box::new(paragraph))
  }
}

#[derive(Clone, Debug)]
pub(crate) struct FloatingFrame {
  pub blocks: Vec<Block>,
  /// A drop-cap paragraph owns its own frame, even next to another frame
  /// with identical coordinates (ECMA-376 Part 1 §17.3.1.11).
  pub drop_cap: bool,
  /// The effective `w:pageBreakBefore` from the paragraph which starts this
  /// frame. Word applies the break to the frame's anchor in the outer story,
  /// not to the paragraph after it has moved into the frame story.
  pub page_break_before: bool,
  pub width_pt: Option<f32>,
  pub height_pt: Option<f32>,
  pub height_rule: FrameHeightRule,
  pub vertical_text_flow: Option<VerticalTextFlow>,
  pub placement: FloatingFramePlacement,
  pub suppress_overlap: bool,
  /// Decoration supplied by a non-content anchor paragraph.
  ///
  /// Ordinary `framePr` paragraphs retain their own `pBdr`/`shd` because
  /// adjacent paragraphs can share one frame while carrying different
  /// paragraph decoration.
  pub outer_fill_color: Option<ShadingPaint>,
  pub outer_borders: ParagraphBordersModel,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VerticalTextFlow {
  TopToBottomRightToLeft,
  BottomToTopLeftToRight,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FrameHeightRule {
  #[default]
  Auto,
  AtLeast,
  Exact,
}

#[derive(Clone, Debug)]
pub(crate) struct Paragraph {
  pub inlines: Vec<InlineItem>,
  /// Ordered field/bookmark markers retained from the source paragraph.
  ///
  /// Complex Word fields are allowed to start in one paragraph and end in a
  /// later paragraph (a TOC normally does exactly that), so the inline result
  /// alone is not enough to reconstruct document-level field ownership.
  pub field_events: Vec<ParagraphFieldEvent>,
  pub footnote_reference_ids: Vec<i64>,
  pub endnote_reference_ids: Vec<i64>,
  pub starts_after_last_rendered_page_break: bool,
  pub base_style: TextStyle,
  #[cfg(test)]
  pub runs: Vec<TextRun>,
  pub format: Box<ParagraphFormat>,
  pub style_ref_keys: Vec<Arc<str>>,
  pub style_ref_text: Option<Arc<str>>,
  pub style_ref_numbering_text: Option<Arc<str>>,
  pub list_label: Option<String>,
  pub list_label_image: Option<ListLabelImage>,
  pub list_label_style: TextStyle,
  pub list_label_hyperlink_url: Option<String>,
  pub list_label_tab_stop_pt: Option<f32>,
}

#[derive(Clone, Debug)]
pub(crate) struct ListLabelImage {
  pub image: InlineImage,
  /// The visible `w:lvlText` characters replaced by instances of the image.
  pub replacement_text: String,
  /// Natural bitmap height, including physical density, before list autosizing.
  pub intrinsic_height_pt: Option<f64>,
  pub follow: Option<char>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ParagraphFieldEvent {
  /// Visible story content. Field scanning uses this marker to distinguish a
  /// field that owns its boundary paragraphs from one embedded in surrounding
  /// paragraph text; the content itself remains in `Paragraph::inlines`.
  Content,
  /// A source character whose reference belongs to the page after its break.
  /// Keep it distinct from ordinary content without changing field boundaries.
  PageBreak,
  /// Derived range metadata: a break-only bookmark uses its caret for PAGEREF.
  BookmarkReferenceUsesCaret(String),
  Begin {
    locked: bool,
    dirty: bool,
    inserted: bool,
  },
  /// Regular legacy text input defaults are printed independently of their
  /// cached, potentially structural result. Only ffData/textInput owns this.
  FormTextDefault(String),
  /// A closing marker whose begin is in an earlier paragraph. Keep its
  /// character properties for a reconstructed block-spanning form result.
  FieldEndProperties(Arc<[w::RunProperties]>),
  Instruction(String),
  Separate {
    /// Resolved character context for a reconstructed ordinary empty TOC.
    /// Only TOC separators retain a style; other field syntax stays small.
    style: Option<Box<TextStyle>>,
  },
  End,
  Simple {
    instruction: String,
    locked: bool,
    dirty: bool,
    inserted: bool,
  },
  BookmarkStart {
    id: String,
    name: String,
  },
  BookmarkEnd {
    id: String,
  },
  /// A closed, text-only bookmark inside one source paragraph. Keep authored
  /// run properties until REF refresh: copying its computed paragraph style
  /// would incorrectly transport the source paragraph's font and size.
  BookmarkTextSource {
    name: String,
    paragraph: Box<w::Paragraph>,
  },
  /// The source paragraph delimiter is not part of the imported story.
  ///
  /// Word IF instructions can span source paragraphs even though the
  /// resulting conditional text is a single paragraph.  A completed IF/REF
  /// result uses the same suppression until its field closes, but remembers
  /// the delimiter so it can be materialized at that exact close position.
  SuppressParagraphBreak {
    deferred: bool,
  },
  /// Suppress a cached-result delimiter owned by one unlocked REF field.
  ///
  /// Until fixed-output refresh resolves that field from its bookmark, this
  /// has the same meaning as `SuppressParagraphBreak { deferred: true }`.
  /// The import-local id lets refresh remove only this REF's cached paragraph
  /// structure without changing nested or neighboring IF/REF fields.
  SuppressReferenceParagraphBreak {
    field_id: u64,
  },
  /// Materialize a paragraph delimiter that was deferred by an open IF/REF
  /// field. `inline_offset` is measured in the paragraph's imported inline
  /// sequence, immediately after the closing field result.
  DeferredParagraphBreak {
    inline_offset: usize,
  },
  /// A generated rich field paragraph owns both its delimiter and style.
  /// The following source paragraph/suffix retains its original formatting.
  GeneratedParagraphBreak {
    inline_offset: usize,
    format: Box<ParagraphFormat>,
    base_style: Box<TextStyle>,
  },
  /// Cached REF-result delimiter paired with
  /// `SuppressReferenceParagraphBreak` by `field_id`.
  DeferredReferenceParagraphBreak {
    field_id: u64,
    inline_offset: usize,
  },
  /// Exact inline span occupied by one top-level unlocked REF result.
  ///
  /// Word's fixed-format exporter refreshes this span from the referenced
  /// bookmark without mutating the open document. Keep the span internal to
  /// import/refresh so unrelated cached fields remain authoritative.
  /// Exact imported run owning a complex PAGEREF result, including a nested
  /// result buffered by its containing field. A missing
  /// bookmark's application diagnostic takes the separator's character
  /// properties, independently of the successful result's code/cache style.
  /// Consumed by the main-story structural refresh before line layout.
  PageReferenceResultStyle {
    inline_offset: usize,
    style: Box<TextStyle>,
  },
  ReferenceResultSpan {
    field_id: u64,
    bookmark_name: String,
    reference_kind: super::field_reference::Kind,
    inline_start: usize,
    inline_end: usize,
    merge_format: bool,
    copy_text: bool,
    numbering_only: bool,
    separator_style: Option<Box<TextStyle>>,
  },
  /// An unlocked positional formula's exact cache span. The complete table
  /// resolves its dependencies before text measurement or story normalization.
  FormulaResultSpan {
    formula: super::table_formula::Formula,
    style: Box<TextStyle>,
    inline_start: usize,
    inline_end: usize,
  },
  /// Cached pagination-dependent rich IF result. Repeating stories select
  /// its branch after the final page numbers and page count are available.
  ConditionalResultSpan {
    inline_start: usize,
    inline_end: usize,
    field: super::conditional_field::Field,
  },
}

impl ParagraphFieldEvent {
  pub(crate) fn remap_inline_offsets(&mut self, mut map: impl FnMut(usize) -> usize) {
    match self {
      Self::DeferredParagraphBreak { inline_offset }
      | Self::GeneratedParagraphBreak { inline_offset, .. }
      | Self::DeferredReferenceParagraphBreak { inline_offset, .. }
      | Self::PageReferenceResultStyle { inline_offset, .. } => {
        *inline_offset = map(*inline_offset);
      }
      Self::ReferenceResultSpan {
        inline_start,
        inline_end,
        ..
      }
      | Self::FormulaResultSpan {
        inline_start,
        inline_end,
        ..
      }
      | Self::ConditionalResultSpan {
        inline_start,
        inline_end,
        ..
      } => {
        *inline_start = map(*inline_start);
        *inline_end = map(*inline_end);
      }
      _ => {}
    }
  }
}

/// `dxa=0` keeps separate cell edges; `nil` selects collapsed borders.
/// MS-OE376 §2.1.559 also uses this distinction for inset/outset rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum TableCellSpacing {
  #[default]
  Collapsed,
  Separated(f32),
}

impl TableCellSpacing {
  pub(crate) fn points(self) -> f32 {
    match self {
      Self::Collapsed => 0.0,
      Self::Separated(points) => points.max(0.0),
    }
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableShapeHost {
  TextBox,
  EffectTextBox,
  GroupOrCanvas,
}

impl Table {
  pub(crate) fn uses_shape_paint_grid(&self) -> bool {
    matches!(
      self.shape_host,
      Some(TableShapeHost::GroupOrCanvas | TableShapeHost::EffectTextBox)
    )
  }
}

#[derive(Clone, Debug)]
pub(crate) struct Table {
  /// The incomplete source grid was rebuilt from absolute row boundaries.
  /// Word preserves these recovered separators and breaks overflowing text
  /// inside them instead of redistributing the normalized grid a second time.
  pub recovered_absolute_grid: bool,
  /// Only direct textbox tables belong to the drawing story. A real
  /// nested table retains its cell host, even inside a shape.
  pub shape_host: Option<TableShapeHost>,
  pub column_widths_pt: Vec<f32>,
  pub preferred_width_pt: Option<f32>,
  pub preferred_width_pct: Option<f32>,
  pub layout: TableLayoutMode,
  pub containing_table_layout: Option<TableLayoutMode>,
  pub indent_left_pt: f32,
  pub alignment: TableAlignment,
  pub right_to_left: bool,
  pub align_leading_cell_content: bool,
  pub in_header_footer: bool,
  pub placement: Option<FloatingFramePlacement>,
  pub allow_overlap: bool,
  pub split_allowed: bool,
  pub following_text_flow: bool,
  /// MS-DOCX2.3.6 permits later body content beside every split fly fragment.
  /// Ordinary parent-cell following-text-flow ownership remains independent.
  pub wrap_on_all_pages: bool,
  pub explicit_no_repeat_header: bool,
  pub page_break_before: bool,
  pub starts_after_last_rendered_page_break: bool,
  pub borders: Option<TableBordersModel>,
  pub cell_spacing: TableCellSpacing,
  pub rows: Vec<TableRow>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TableLayoutMode {
  #[default]
  AutoFit,
  Fixed,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TableAlignment {
  #[default]
  Left,
  Center,
  Right,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TableRow {
  pub cells: Vec<TableCell>,
  pub height_pt: Option<f32>,
  pub exact_height: bool,
  pub repeat_header: bool,
  pub keep_with_next: bool,
  pub cant_split: bool,
  pub cell_spacing: Option<TableCellSpacing>,
  pub grid_before: usize,
  pub grid_after: usize,
  /// Legacy w:trPr/w:jc; modern Word uses the table alignment.
  pub alignment: Option<TableAlignment>,
  /// Difference between the saved DOC grid's leading text edge and
  /// its requested indent when centering or right-aligning the grid.
  pub grid_alignment_offset_pt: Option<f32>,
  /// A collapsed bottom edge inside the last visible row takes no extra flow height.
  pub inset_bottom_border: bool,
  /// The first row continues an adjacent same-style body table (ECMA-376 §17.4.37).
  pub joins_previous_table: bool,
  pub width_before_pt: Option<f32>,
  pub width_after_pt: Option<f32>,
  pub layout: Option<TableLayoutMode>,
  pub borders: Option<TableBordersModel>,
  /// Row-scoped `w:tblPrEx/w:shd`, with the table-level paint as its base.
  pub spacing_shading: Option<ShadingPaint>,
  pub html_division_offset_pt: f32,
  pub redline_color: Option<RgbColor>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ShadingPaint {
  None,
  Solid(RgbColor),
  Pattern(common::PatternFill),
}

impl ShadingPaint {
  pub(crate) fn solid_color(self) -> Option<RgbColor> {
    match self {
      Self::Solid(color) => Some(color),
      Self::None | Self::Pattern(_) => None,
    }
  }

  pub(crate) fn common_fill(self) -> Option<common::Fill<'static>> {
    match self {
      Self::None => None,
      Self::Solid(color) => Some(common::Fill::Solid(common_rgb(color, 1.0))),
      Self::Pattern(pattern) => Some(common::Fill::Pattern(pattern)),
    }
  }

  pub(crate) fn is_visible(self) -> bool {
    !matches!(self, Self::None)
  }
}

#[derive(Clone, Debug)]
pub(crate) struct TableCell {
  pub blocks: Vec<Block>,
  pub shading: Option<ShadingPaint>,
  pub borders: CellBordersModel,
  pub border_suppressions: CellBorderSuppressions,
  pub margins: CellMargins,
  pub preferred_width_pt: Option<f32>,
  pub preferred_width_pct: Option<f32>,
  pub grid_span: usize,
  pub vertical_merge_continue: bool,
  pub no_wrap: bool,
  pub fit_text: bool,
  pub hide_end_mark: bool,
  pub vertical_alignment: TableCellVerticalAlignment,
  pub text_rotation_deg: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CellEdges<T> {
  pub top: T,
  pub right: T,
  pub bottom: T,
  pub left: T,
}

pub(crate) type CellBorderSuppressions = CellEdges<bool>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CellMargins {
  pub top_pt: f32,
  pub right_pt: f32,
  pub bottom_pt: f32,
  pub left_pt: f32,
}

// ECMA-376 Part 1, 17.4.11 and 17.4.34 specify 115 twentieths of a
// point when the style hierarchy supplies no trailing/leading cell margin.
const DEFAULT_TABLE_CELL_SIDE_MARGIN_TWIPS: f32 = 115.0;

impl Default for CellMargins {
  fn default() -> Self {
    Self {
      top_pt: 0.0,
      right_pt: units::twips_to_points(DEFAULT_TABLE_CELL_SIDE_MARGIN_TWIPS),
      bottom_pt: 0.0,
      left_pt: units::twips_to_points(DEFAULT_TABLE_CELL_SIDE_MARGIN_TWIPS),
    }
  }
}

impl CellMargins {
  pub(crate) const fn zero() -> Self {
    Self {
      top_pt: 0.0,
      right_pt: 0.0,
      bottom_pt: 0.0,
      left_pt: 0.0,
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TableCellVerticalAlignment {
  #[default]
  Top,
  Center,
  Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct TableBordersModel {
  pub top: Option<BorderStyle>,
  pub right: Option<BorderStyle>,
  pub bottom: Option<BorderStyle>,
  pub left: Option<BorderStyle>,
  pub inside_horizontal: Option<BorderStyle>,
  pub inside_vertical: Option<BorderStyle>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ParagraphBordersModel {
  pub top: Option<BorderStyle>,
  pub right: Option<BorderStyle>,
  pub bottom: Option<BorderStyle>,
  pub left: Option<BorderStyle>,
  pub between: Option<BorderStyle>,
  pub bar: Option<BorderStyle>,
}

impl ParagraphBordersModel {
  pub(crate) fn is_empty(self) -> bool {
    self == Self::default()
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ParagraphBorderOverrides {
  pub top: bool,
  pub right: bool,
  pub bottom: bool,
  pub left: bool,
  pub between: bool,
  pub bar: bool,
}

impl ParagraphBorderOverrides {
  pub(crate) fn merge(self, target: &mut ParagraphBordersModel, values: ParagraphBordersModel) {
    if self.top {
      target.top = values.top;
    }
    if self.right {
      target.right = values.right;
    }
    if self.bottom {
      target.bottom = values.bottom;
    }
    if self.left {
      target.left = values.left;
    }
    if self.between {
      target.between = values.between;
    }
    if self.bar {
      target.bar = values.bar;
    }
  }

  pub(crate) fn include(&mut self, values: Self) {
    self.top |= values.top;
    self.right |= values.right;
    self.bottom |= values.bottom;
    self.left |= values.left;
    self.between |= values.between;
    self.bar |= values.bar;
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PlainTextLayout {
  /// First inline after a form feed whose page advance moves to the paragraph end.
  pub deferred_break: Option<usize>,
  /// Text object boundaries in source order, by inline index and UTF-8 byte offset.
  /// These do not create word or line break opportunities.
  pub object_breaks: Vec<(usize, usize)>,
}

impl PlainTextLayout {
  pub fn breaks_in(
    &self,
    inline: usize,
    range: std::ops::Range<usize>,
  ) -> impl Iterator<Item = usize> + '_ {
    let first = self
      .object_breaks
      .partition_point(|&at| at < (inline, range.start));
    self.object_breaks[first..]
      .iter()
      .take_while(move |&&at| at < (inline, range.end))
      .map(move |&(_, offset)| offset - range.start)
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ParagraphFormat {
  /// Import-time source restarts retained when Word recovers repeated sizes.
  /// These character offsets belong to this paragraph, not an inherited style.
  pub complex_source_restarts: Vec<usize>,
  /// A VML textpath string retains authored trailing blanks when fitted to
  /// its envelope; ordinary paragraph-edge blank trimming does not apply.
  pub vml_text_path: bool,
  pub style_id: Option<Arc<str>>,
  pub numbering_id: Option<i32>,
  /// Resolved abstract definition shared by concrete numbering instances.
  /// Automatic list spacing follows this identity across instance restarts;
  /// explicit paragraph spacing still retains its ordinary collapse rules.
  pub numbering_abstract_id: Option<i32>,
  /// Resolved level after style-linked `ilvl` selection and instance overrides.
  /// TOC reconstruction needs its direct symbol properties without consuming
  /// another list counter or copying the heading's inherited run style.
  pub numbering_level_index: Option<i32>,
  /// Absolute and line-unit spacing remain independent through the style
  /// hierarchy. Word gives a nonzero line-unit value precedence at final
  /// resolution, while a later zero line-unit value exposes the inherited or
  /// authored absolute fallback ([MS-OI29500] Part 1 §17.3.1.33(a)).
  pub spacing_before_pt: f32,
  pub spacing_before_lines: Option<f32>,
  pub spacing_before_auto: Option<bool>,
  pub spacing_before_auto_pt: Option<f32>,
  pub spacing_after_pt: f32,
  pub spacing_after_lines: Option<f32>,
  pub spacing_after_auto: Option<bool>,
  pub spacing_after_auto_pt: Option<f32>,
  pub spacing_before_set: bool,
  pub spacing_after_set: bool,
  /// An empty source paragraph with a deleted mark precedes this paragraph's
  /// current content. Its removed boundary still supplies the matching-style
  /// context for contextualSpacing before the surviving paragraph. Spaces and
  /// tabs are real source content; they do not establish this empty boundary.
  pub empty_deleted_paragraph_prefix: bool,
  /// `w:doNotUseHTMLParagraphAutoSpacing` selects Word's historical
  /// non-HTML paragraph-spacing model. Adjacent ordinary margins add instead
  /// of collapsing to their maximum; keep the document setting on each
  /// imported paragraph so nested stories use the same rule during layout.
  pub additive_paragraph_spacing: bool,
  /// Effective w:suppressSpBfAfterPgBrk: a leading authored run break does
  /// not defer the paragraph's before-space to its first follow line/mark.
  /// Keep this document policy on nested-story paragraphs after style resolution.
  pub suppress_spacing_before_after_page_break: bool,
  /// Word repaired an undefined built-in heading through its application
  /// heading-base parent. The recovered upper spacing is real style state,
  /// but Word suppresses that application-supplied value on the first body
  /// paragraph; authored first-paragraph spacing must remain distinguishable.
  pub office_recovered_builtin_heading_spacing_before: bool,
  pub line_height_pt: Option<f32>,
  pub line_height_set: bool,
  /// Word supplied the line multiple while repairing a missing application
  /// paragraph default. ECMA-376 Part 1 §17.3.1.33 says an omitted direct
  /// `w:spacing@line` retains the value already set in the style hierarchy, so
  /// that authored value must remain distinct: both resolve with
  /// `line_height_set == false`, but only the repaired value permits the legacy
  /// East Asian paragraph-mark line box to remain authoritative.
  pub office_recovered_line_height: bool,
  /// The application line multiple was recovered while the package also
  /// omitted its Settings part. This is narrower than missing pPrDefault:
  /// packages with a real Settings part can carry document-grid and
  /// compatibility state even when their style defaults are incomplete.
  pub office_recovered_line_height_without_settings_part: bool,
  /// A direct w:pPr/w:rPr font size formats the physical paragraph mark.
  /// Keep this separate from an empty w:r/w:t insertion range: Word bases an
  /// otherwise empty line on the mark, while direct paragraph-mark formatting
  /// remains authoritative over application-recovered compatibility metrics.
  pub paragraph_mark_font_size_set: bool,
  /// Direct character style on the terminal mark, independent of the paragraph style.
  pub paragraph_mark_style_keys: Option<Arc<[Arc<str>]>>,
  /// The final paragraph belongs to a real table cell with `w:hideMark`.
  /// Its terminal mark has no line box, including after an authored soft break.
  /// This is cell ownership, not an inherited paragraph-style property.
  pub hidden_cell_end_mark: bool,
  /// An empty continuous-section ending follows only floating tables in
  /// this section. It can own a real mark in a side lane, but merges into
  /// the preceding table anchor when that fly covers the whole body origin.
  /// A sole mark in a following empty section has a different owner.
  pub floating_table_section_end: bool,
  /// The active numbering level owns an explicit `w:lvl/w:rPr/w:sz` or
  /// `w:szCs`.  Word/Writer keep that synthesized number portion's font box
  /// independent from paragraph hard attributes; retain the source bit after
  /// style resolution so legacy line-height recovery cannot scale it twice.
  pub numbering_level_font_size_set: bool,
  pub line_height_rule: LineHeightRule,
  /// A numbered source paragraph directly paints its mark with `w:highlight`
  /// or `w:shd`. Word retains that painted numbering mark as an independent
  /// CJK line-box participant; the resolved [`TextStyle`] alone cannot
  /// preserve which layer supplied the paint after style merging.
  pub numbered_paragraph_mark_background: bool,
  /// WPS `bodyPr@compatLnSpc` is a text-body compatibility switch, not a
  /// paragraph-style property. The importer annotates every paragraph in the
  /// completed textbox story so line layout can keep the state scoped to that
  /// shape; omission and an explicit false both remain the default here.
  pub wordprocessing_shape_compatible_line_spacing: bool,
  /// A direct paragraph in `wps:txbx/w:txbxContent` belongs to an independent
  /// WordprocessingML text-frame story. Layout currently reuses the table-cell
  /// formatter for clipping and pagination, so retain this owner bit to avoid
  /// inheriting real table-cell grid behavior from that implementation detail.
  /// Paragraphs in an actual table nested inside the textbox remain ordinary
  /// table-cell stories and deliberately leave this false.
  pub wordprocessing_shape_story: bool,
  /// A SmartArt paragraph retains DrawingML's text-cell baseline protocol;
  /// reusing the Word block formatter does not turn it into a WPS story.
  pub drawingml_diagram_story: bool,
  /// Body paragraphs in a vertical section measure their columns with rotated font metrics.
  pub vertical_section_body: bool,
  /// A standalone WPS story uses `bodyPr@vert=vert/vert270`. Its automatic
  /// line spacing advances columns with Word's vertical font-height basis;
  /// rotating a horizontal shape, grouped drawings, and nested table cells
  /// do not acquire that text-frame owner.
  pub wordprocessing_shape_vertical_text: bool,
  /// `eaVert`/`mongolianVert` format mixed upright and rotated characters.
  /// Their rotated font cells participate in line metrics before the final
  /// column transform; the quarter-turn frame's 125% minimum is independent.
  pub wordprocessing_shape_mixed_vertical_text: bool,
  /// The WPS text story belongs to a shape nested in `wpg:wgp`. Word realizes
  /// bitmap children of that grouped drawing through the group's bitmap
  /// surface before fixed-output compression. A top-level `wps:wsp` textbox
  /// remains a direct picture consumer, so keep group ownership independent
  /// from the general WPS story bit above.
  pub wordprocessing_group_shape_story: bool,
  /// A direct paragraph in a legacy VML `v:textbox` is formatted by Word's
  /// text-frame path against integer GDI reference-device advances. Keep this
  /// owner bit separate from the shared table-cell formatter so ordinary
  /// body, table, and DrawingML text retain their own line-fit metrics.
  /// Paragraphs in an actual table nested inside the textbox remain ordinary
  /// table-cell stories and deliberately leave this false.
  pub word_text_frame_story: bool,
  pub plain_text: Option<Arc<PlainTextLayout>>,
  /// w:wordWrap=false selects character-level wrapping. Word also retains
  /// terminal spaces in the alignment width on that LTR paragraph path.
  pub word_wrap: Option<bool>,
  pub snap_to_grid: Option<bool>,
  pub adjust_right_indent: Option<bool>,
  pub line_vertical_alignment: Option<common::LineVerticalAlignment>,
  pub indent_left_pt: f32,
  pub indent_right_pt: f32,
  /// Physical HTML division edges, independent of logical paragraph indents and tab stops.
  pub html_division_left_pt: f32,
  pub html_division_right_pt: f32,
  pub first_line_indent_pt: f32,
  pub indent_left_character_units: Option<f32>,
  pub indent_right_character_units: Option<f32>,
  pub first_line_indent_character_units: Option<f32>,
  pub character_indent_unit_pt: Option<f32>,
  pub first_line_character_indent_unit_pt: Option<f32>,
  pub indent_left_set: bool,
  pub indent_right_set: bool,
  pub first_line_indent_set: bool,
  pub tab_stops: Vec<TabStop>,
  pub tab_stop_clear_positions_pt: Vec<f32>,
  pub tab_stops_set: bool,
  /// Leader of the last authored tab declaration, before positional sorting.
  /// A TOC's opening code paragraph supplies the print-time default leader.
  /// This is independent of the generated entry style's own tab stops.
  pub toc_default_tab_leader: Option<TabLeader>,
  /// DrawingML bullets reserve the hanging margin without a Word list suffix.
  pub drawingml_character_bullet: bool,
  pub list_label_uses_explicit_tab_stop: bool,
  /// Authored w:suff="space" has its own font. Literal spaces in w:lvlText
  /// and the binary list follow character retain their own measurements.
  pub list_label_space_suffix: bool,
  /// Enabled transitional w:legacy geometry, independent of the tab ruler.
  pub list_label_legacy: Option<LegacyNumberingGeometry>,
  /// w:doNotUseIndentAsNumberingTabStop disables the hanging indent's
  /// virtual stop when the numbering suffix advances to an authored tab.
  pub list_label_ignores_indent_tab_stop: bool,
  pub suppress_trailing_space_underlines: bool,
  /// Intrinsic cell sizing has no flow frame; retain the same document tab
  /// grid used to place an overflowing numbering suffix in actual layout.
  pub list_label_default_tab_stop_pt: Option<f32>,
  /// The numbering suffix's ruler, merged from style, level and direct tabs.
  /// It remains separate from the ordinary text ruler so a direct paragraph
  /// tab does not discard unrelated numbering-level stops.
  pub list_label_suffix_tab_stops: Vec<TabStop>,
  /// A visible picture-bullet level whose referenced image cannot be
  /// resolved still owns Word's zero-width numbering margin. It paints
  /// neither the image nor `w:lvlText`, but its body starts at the effective
  /// numbered-paragraph text edge instead of the hanging label edge.
  pub suppressed_picture_bullet_owns_numbering_margin: bool,
  pub list_label_justification: w::LevelJustificationValues,
  pub alignment: ParagraphAlignment,
  pub justification: ParagraphJustification,
  pub justification_set: bool,
  pub bidi: bool,
  pub bidi_set: bool,
  /// A lone empty paragraph can still reserve a header or footer line.
  /// Import records a physical line here even when run content is absent.
  /// Slot selection separately accounts for section inheritance.
  pub reserves_empty_story_line: bool,
  /// Presence records an authored/inherited `w:shd`; `None` inside the paint
  /// is represented by [`ShadingPaint::None`] so `w:val="nil"` can cancel an
  /// inherited value without becoming indistinguishable from omission.
  pub shading: Option<ShadingPaint>,
  pub borders: ParagraphBordersModel,
  /// Tracks which individual `w:pBdr` children were authored. A missing side
  /// inherits through the style hierarchy, while `w:val="none"` is an
  /// authored side whose effective border is deliberately empty.
  pub border_overrides: ParagraphBorderOverrides,
  /// Word's right-border record can suppress hanging punctuation even when
  /// its line style paints nothing. A completely empty `none` record does
  /// not; retain this independently of side overrides and visible paint.
  pub right_border_blocks_overflow_punctuation: Option<bool>,
  pub page_break_before: bool,
  pub page_break_before_set: bool,
  pub keep_with_next: bool,
  pub keep_with_next_set: bool,
  pub keep_lines: bool,
  pub keep_lines_set: bool,
  pub widow_control: Option<bool>,
  pub contextual_spacing: bool,
  pub contextual_spacing_set: bool,
  /// The cell's final paragraph matches the next source cell's first style,
  /// or the implicit default mark at row end. Preserve this logical boundary
  /// when physical page fragments clone its blocks.
  pub cell_end_style_matches: bool,
  /// Compatibility modes before Word 2013 include both signed paragraph
  /// indents in a table cell's minimum content width.
  pub legacy_cell_autofit_indents: bool,
  pub suppress_auto_hyphens: Option<bool>,
  pub suppress_line_numbers: Option<bool>,
  pub suppress_overlap: Option<bool>,
  pub auto_space_de: Option<bool>,
  pub auto_space_dn: Option<bool>,
  /// MS-DOCX 2.3.3 document-level OpenType feature dispatch, omitted as false.
  pub enable_open_type_features: bool,
  /// Document-level Word 95 fullwidth/kana auto-spacing compatibility.
  pub auto_space_like_word95: bool,
  /// Apply the strict Japanese Kinsoku list only to Japanese-language text.
  pub strict_first_and_last_chars: bool,
  /// Document compatibility option that selects the alternate hanging list.
  pub use_alt_kinsoku_line_break_rules: bool,
  /// Effective `w:overflowPunct` value. ECMA-376 Part 1 §17.3.1.21
  /// defines omission as true, so `None` is resolved at line layout rather
  /// than collapsed here; an inherited or direct explicit false must remain
  /// distinguishable from omission while paragraph styles are merged.
  pub overflow_punctuation: Option<bool>,
  pub hidden_separator: bool,
  pub deleted_separator: bool,
  /// The first hidden delimiter's inline boundary when its visible leading
  /// paragraph retains format/outline ownership across subsequent joins.
  pub outline_text_inlines: Option<usize>,
  /// Effective outline level supplied by the paragraph style hierarchy,
  /// before direct paragraph properties are applied. TOC `\o` uses this
  /// value; `\u` uses the final `outline_level` below.
  pub style_outline_level: Option<u8>,
  pub outline_level: Option<u8>,
  /// An authored w:outlineLvl, including value 9 which clears an inherited
  /// heading level rather than leaving it unspecified.
  pub outline_level_set: bool,
  pub vertical_text_flow: Option<VerticalTextFlow>,
  pub frame: Option<ParagraphFrameProperties>,
  /// A cell keeps this paragraph in its text flow but resolves spacing
  /// above and below it independently of the surrounding paragraphs.
  pub cell_frame_spacing: bool,
}

impl ParagraphFormat {
  // Explicit false cancels inherited automatic spacing but preserves the
  // separate absolute value. DOC and DOCX both use the HTML spacing option.
  pub(super) fn set_automatic_spacing_before(&mut self, enabled: bool, fixed: bool) {
    self.spacing_before_auto = Some(enabled);
    if enabled {
      self.office_recovered_builtin_heading_spacing_before = false;
    }
    self.spacing_before_auto_pt = enabled.then_some(if fixed {
      super::OFFICE_FIXED_AUTOMATIC_PARAGRAPH_BEFORE_PT
    } else {
      super::OFFICE_AUTOMATIC_PARAGRAPH_SPACING_PT
    });
  }

  pub(super) fn set_automatic_spacing_after(&mut self, enabled: bool, fixed: bool) {
    self.spacing_after_auto = Some(enabled);
    self.spacing_after_auto_pt = enabled.then_some(if fixed {
      super::OFFICE_FIXED_AUTOMATIC_PARAGRAPH_AFTER_PT
    } else {
      super::OFFICE_AUTOMATIC_PARAGRAPH_SPACING_PT
    });
  }

  pub(super) fn clear_frame(&mut self) {
    self.frame = None;
    self.cell_frame_spacing = false;
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ParagraphFrameProperties {
  pub width_pt: Option<f32>,
  pub height_pt: Option<f32>,
  pub height_rule: FrameHeightRule,
  pub placement: FloatingFramePlacement,
  /// An inherited explicit vAnchor wins over defaults inferred from y/yAlign.
  pub vertical_anchor_explicit: bool,
  pub drop_cap: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FloatingFramePlacement {
  pub horizontal_anchor: FrameHorizontalAnchor,
  pub vertical_anchor: FrameVerticalAnchor,
  pub horizontal_alignment: Option<FrameHorizontalAlignment>,
  pub vertical_alignment: Option<FrameVerticalAlignment>,
  pub horizontal_offset_pt: f32,
  pub vertical_offset_pt: f32,
  pub vertical_offset_explicit: bool,
  pub wrap: FrameWrapMode,
  pub margin_top_pt: f32,
  pub margin_right_pt: f32,
  pub margin_bottom_pt: f32,
  pub margin_left_pt: f32,
}

impl Default for FloatingFramePlacement {
  fn default() -> Self {
    Self {
      horizontal_anchor: FrameHorizontalAnchor::Text,
      vertical_anchor: FrameVerticalAnchor::Text,
      horizontal_alignment: None,
      vertical_alignment: None,
      horizontal_offset_pt: 0.0,
      vertical_offset_pt: 0.0,
      vertical_offset_explicit: false,
      wrap: FrameWrapMode::Around,
      margin_top_pt: 0.0,
      margin_right_pt: 0.0,
      margin_bottom_pt: 0.0,
      margin_left_pt: 0.0,
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FrameHorizontalAnchor {
  #[default]
  Text,
  Margin,
  Page,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FrameVerticalAnchor {
  #[default]
  Text,
  Margin,
  Page,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FrameHorizontalAlignment {
  Left,
  Center,
  Right,
  Inside,
  Outside,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FrameVerticalAlignment {
  Inline,
  Top,
  Center,
  Bottom,
  Inside,
  Outside,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FrameWrapMode {
  #[default]
  Auto,
  Around,
  Tight,
  Through,
  None,
  NotBeside,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum LineHeightRule {
  #[default]
  Auto,
  AtLeast,
  Exact,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LegacyNumberingGeometry {
  pub indent_pt: f32,
  pub space_pt: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TabStop {
  pub position_pt: f32,
  pub alignment: TabStopAlignment,
  pub leader: TabLeader,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TabStopAlignment {
  #[default]
  Left,
  Center,
  Right,
  Decimal(crate::localization::OfficeNumberSeparators),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TabLeader {
  #[default]
  None,
  Dot,
  Hyphen,
  Underscore,
  Heavy,
  MiddleDot,
}

#[derive(Clone, Debug)]
pub(crate) struct PositionalTab {
  pub alignment: TabStopAlignment,
  pub relative_to: PositionalTabBase,
  pub leader: TabLeader,
  pub style: TextStyle,
  /// A zero-width Word ADVANCE field control. Ordinary positional tabs keep
  /// this unset; the field moves the following inline content without
  /// contributing a tab glyph or tab advance.
  pub advance_left_pt: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PositionalTabBase {
  #[default]
  Margin,
  Indent,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ParagraphAlignment {
  #[default]
  Left,
  Center,
  Right,
  Justify,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KashidaLevel {
  Low,
  Medium,
  High,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ParagraphJustification {
  pub adjust: ParagraphAdjust,
  /// The effective style-hierarchy value came from the logical `w:jc=start`
  /// token, rather than the physically spelled `left` or legacy `numTab`
  /// tokens which can resolve to the same painted edge in an LTR paragraph.
  pub logical_start: bool,
  /// The effective style-hierarchy value came from the explicit physical
  /// `w:jc=left` token. Keep it separate from `logical_start`, `numTab`, and
  /// the omitted/default state even when import resolves them to one edge.
  pub physical_left: bool,
  pub one_word_adjust: ParagraphAdjust,
  pub last_line_adjust: ParagraphAdjust,
  pub word_spacing: JustificationWordSpacing,
  pub kashida: Option<KashidaLevel>,
  /// Compatibility mode 15 uses modern completed-line printer policies.
  /// Kashida priorities remain independent of useWord97LineBreakRules.
  pub modern_wordprocessing: bool,
  pub letter_spacing_minimum_pct: i16,
  pub letter_spacing_maximum_pct: i16,
  pub scale_width_minimum_pct: i16,
  pub scale_width_maximum_pct: i16,
  pub paragraph_composer: bool,
}

impl Default for ParagraphJustification {
  fn default() -> Self {
    Self {
      adjust: ParagraphAdjust::Left,
      logical_start: false,
      physical_left: false,
      one_word_adjust: ParagraphAdjust::Left,
      last_line_adjust: ParagraphAdjust::Left,
      word_spacing: JustificationWordSpacing::default(),
      kashida: None,
      modern_wordprocessing: false,
      letter_spacing_minimum_pct: 0,
      letter_spacing_maximum_pct: 0,
      scale_width_minimum_pct: 100,
      scale_width_maximum_pct: 100,
      paragraph_composer: false,
    }
  }
}

impl ParagraphJustification {
  /// Word exports Medium/High Kashida as text-kashida:10%/20%. Reserve
  /// that fraction while fitting natural text; painting still uses the full
  /// line. Low Kashida has no minimum reservation.
  pub(crate) fn natural_line_right(self, left: f32, right: f32) -> f32 {
    let fraction = match self.kashida {
      Some(KashidaLevel::Medium) => 0.1,
      Some(KashidaLevel::High) => 0.2,
      Some(KashidaLevel::Low) | None => return right,
    };
    right - (right - left).max(0.0) * fraction
  }

  pub(crate) fn alignment(self) -> ParagraphAlignment {
    match self.adjust {
      ParagraphAdjust::Center => ParagraphAlignment::Center,
      ParagraphAdjust::Right | ParagraphAdjust::End => ParagraphAlignment::Right,
      ParagraphAdjust::Block => ParagraphAlignment::Justify,
      ParagraphAdjust::Left | ParagraphAdjust::Start => ParagraphAlignment::Left,
    }
  }

  pub(crate) fn is_block(self) -> bool {
    self.adjust == ParagraphAdjust::Block
  }

  pub(crate) fn can_shrink_word_spacing(self) -> bool {
    self.word_spacing.minimum_pct < self.word_spacing.desired_pct
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct JustificationWordSpacing {
  pub desired_pct: u16,
  pub minimum_pct: u16,
  pub maximum_pct: u16,
}

impl Default for JustificationWordSpacing {
  fn default() -> Self {
    Self {
      desired_pct: 100,
      minimum_pct: 100,
      maximum_pct: 100,
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ParagraphAdjust {
  #[default]
  Left,
  Right,
  Center,
  Block,
  Start,
  End,
}

#[derive(Clone, Debug)]
pub(crate) struct TextRun {
  pub text: String,
  pub style: TextStyle,
  pub hyperlink_url: Option<String>,
  pub dynamic_field: Option<DynamicFieldKind>,
  pub style_ref_keys: Vec<Arc<str>>,
  pub style_ref_text: Option<Arc<str>>,
  pub style_ref_numbering_text: Option<Arc<str>>,
  pub preserve_text_portion: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum RubyAlignment {
  #[default]
  Center,
  DistributeLetter,
  DistributeSpace,
  Left,
  Right,
  RightVertical,
}

#[derive(Clone, Debug)]
pub(crate) struct RubyInline {
  /// The enclosing run owns fit-text grouping; nested ruby run properties
  /// do not substitute for that owner.
  pub fit_text: Option<crate::model::WordprocessingFitText>,
  /// The carrier's nominal cell stays independent of the nested base runs.
  /// Right-side annotations overlap its trailing fifth before reserving a
  /// rotated annotation line, even when the base has a different font size.
  pub container_font_size_pt: f32,
  pub base: Vec<TextRun>,
  pub guide: Vec<TextRun>,
  pub alignment: RubyAlignment,
  pub raise_pt: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OverstrikeAlignment {
  Left,
  Center,
  Right,
}

/// EQ \o overlays complete styled operands in their widest character box.
#[derive(Clone, Debug)]
pub(crate) struct OverstrikeInline {
  pub operands: Vec<Vec<TextRun>>,
  pub alignment: OverstrikeAlignment,
}

/// Legacy EQ \a is one inline box containing a row-major array, not hard breaks.
#[derive(Clone, Debug)]
pub(crate) struct EqArrayInline {
  pub cells: Vec<Vec<TextRun>>,
  pub columns: usize,
  pub alignment: RubyAlignment,
  pub horizontal_gap_pt: f32,
  pub vertical_gap_pt: f32,
  pub style: TextStyle,
}

/// One regular line containing two smaller sub-lines, with styled source
/// runs retained in reading order. It is independent of ruby and EQ fields.
#[derive(Clone, Debug)]
pub(crate) struct TwoLinesInline {
  pub settings: crate::model::WordprocessingTwoLines,
  pub runs: Vec<TextRun>,
  pub justify: bool,
  pub auto_space_de: bool,
  pub auto_space_dn: bool,
  pub auto_space_like_word95: bool,
  pub compatibility_mode: u16,
  pub strict_japanese: bool,
  pub kashida: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FormWidgetIdAllocator {
  next_id: u32,
  widgets: Vec<FormWidget>,
}

impl FormWidgetIdAllocator {
  pub(crate) fn next_widget(&mut self, kind: FormWidgetKind, entries: Vec<String>) -> u32 {
    let id = self.next_id;
    self.next_id = self.next_id.saturating_add(1);
    self.widgets.push(FormWidget { id, kind, entries });
    id
  }

  pub(crate) fn into_widgets(self) -> Vec<FormWidget> {
    self.widgets
  }
}

#[derive(Clone, Debug)]
pub(crate) enum InlineItem {
  Text(TextRun),
  NoteReferenceMark(NoteReferenceMark),
  NoteSeparatorMark(NoteSeparatorMark),
  ClearLineBreak(LineBreakClear),
  PositionalTab(PositionalTab),
  Ruby(RubyInline),
  Overstrike(OverstrikeInline),
  EqArray(EqArrayInline),
  LegacyEquation(Box<super::eq::ExpressionInline>),
  TwoLines(TwoLinesInline),
  LegacyFormControl(LegacyFormControl),
  Image(InlineImage),
  Shape(InlineShape),
  DrawingGroupStart(InlineDrawingGroup),
  DrawingGroupEnd,
  BookmarkStart(String),
  /// A field-code SEQ is evaluated without contributing a visible portion.
  /// Unlike cached result content, this effect survives an entry field's
  /// discarded result. Keep it in story order until field resolution.
  SequenceCounter(Arc<str>),
  FormWidgetStart(u32),
  FormWidgetEnd(u32),
  LastRenderedPageBreak,
  PageBreak,
  ColumnBreak,
}

impl InlineItem {
  /// Whether this item leaves the host line's vertical metrics owned by its
  /// text portions. Floating drawings remain independent paint/wrap objects;
  /// only character-like drawings participate in the line box. A legacy
  /// checkbox still contributes its own minimum height during line layout,
  /// but does not disable a text line's authored proportional spacing.
  pub(crate) fn leaves_host_line_metrics_text_owned(&self) -> bool {
    match self {
      Self::Text(_)
      | Self::LegacyFormControl(_)
      | Self::ClearLineBreak(_)
      | Self::PositionalTab(_)
      | Self::Ruby(_)
      | Self::Overstrike(_)
      | Self::EqArray(_)
      | Self::LegacyEquation(_)
      | Self::TwoLines(_)
      | Self::BookmarkStart(_)
      | Self::SequenceCounter(_)
      | Self::FormWidgetStart(_)
      | Self::FormWidgetEnd(_)
      | Self::LastRenderedPageBreak
      | Self::PageBreak
      | Self::ColumnBreak
      | Self::DrawingGroupEnd => true,
      Self::Image(image) => !image.placement.participates_in_host_line_metrics(),
      Self::Shape(shape) => !shape.placement.participates_in_host_line_metrics(),
      Self::DrawingGroupStart(group) => !group.placement.participates_in_host_line_metrics(),
      Self::NoteReferenceMark(_) | Self::NoteSeparatorMark(_) => false,
    }
  }
}

/// Content traversal crosses canvas hosts without treating their children as
/// participants in the surrounding paragraph's layout.
pub(crate) fn canvas_content_inlines(
  inlines: &[InlineItem],
) -> Box<dyn Iterator<Item = &InlineItem> + '_> {
  Box::new(inlines.iter().flat_map(|inline| {
    if let InlineItem::Shape(shape) = inline
      && let Some(children) = &shape.canvas_children
    {
      canvas_content_inlines(children)
    } else {
      Box::new(std::iter::once(inline)) as Box<dyn Iterator<Item = &InlineItem>>
    }
  }))
}

pub(crate) fn canvas_content_inlines_mut(
  inlines: &mut [InlineItem],
) -> Box<dyn Iterator<Item = &mut InlineItem> + '_> {
  Box::new(inlines.iter_mut().flat_map(|inline| match inline {
    InlineItem::Shape(InlineShape {
      canvas_children: Some(children),
      ..
    }) => canvas_content_inlines_mut(children),
    inline => Box::new(std::iter::once(inline)) as Box<dyn Iterator<Item = &mut InlineItem>>,
  }))
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum NoteReferenceKind {
  Footnote,
  Endnote,
}

#[derive(Clone, Debug)]
pub(crate) struct NoteReferenceMark {
  pub kind: NoteReferenceKind,
  pub style: TextStyle,
  pub style_ref_keys: Vec<Arc<str>>,
}

#[derive(Clone, Debug)]
pub(crate) struct NoteSeparatorMark {
  pub continuation: bool,
  pub style: TextStyle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LineBreakClear {
  Left,
  Right,
  All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LegacyFormControlKind {
  CheckBox(bool),
  EmptyDropDown,
}

#[derive(Clone, Debug)]
pub(crate) struct LegacyFormControl {
  pub kind: LegacyFormControlKind,
  pub style: TextStyle,
  pub hyperlink_url: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct InlineDrawingGroup {
  /// Effects owned by a WPG/group container.  A locked canvas uses the same
  /// begin/end ownership boundary without necessarily carrying a group
  /// effect, so keep the two concerns independent.
  pub effects: Option<common::DrawingEffectSource>,
  /// Fixed-output viewport owned by a legacy DrawingML locked canvas.
  /// Children are first laid out in the authored `ext/chExt` coordinate
  /// space; layout then fits their realized paint union into this host
  /// extent as one object.
  pub locked_canvas_viewport: Option<InlineLockedCanvasViewport>,
  /// VML AutoSize changes a shared local viewport before children are mapped
  /// into the page. Preserve authored identity and source order across the
  /// separate geometry/text import passes.
  pub vml_viewport: Option<Box<InlineVmlGroupViewport>>,
  pub rotation_deg: f32,
  pub placement: ImagePlacement,
}

#[derive(Clone, Debug)]
pub(crate) struct InlineVmlGroupViewport {
  pub coordinates: [f64; 4],
  pub width_pt: f32,
  pub height_pt: f32,
  pub children: Vec<InlineVmlGroupChild>,
}

#[derive(Clone, Debug)]
pub(crate) struct InlineVmlGroupChild {
  pub id: Arc<str>,
  pub coordinates: [f64; 4],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InlineLockedCanvasViewport {
  pub width_pt: f32,
  pub height_pt: f32,
  /// The inline host's effectExtent precedes the bitmap. Child paint bounds
  /// determine its source viewport, not its position in the paragraph.
  pub content_offset_x_pt: f32,
  pub content_offset_y_pt: f32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum InlineImageLineBox {
  /// The host paragraph computes the line box around an ordinary inline
  /// picture, shape, OLE preview, or metafile.
  #[default]
  CharacterLike,
  /// A legacy picture or embedded-object preview remains a character-like frame for
  /// line measurement, while its parent run's w:position supplies the shared
  /// inline baseline. This is distinct from an object's intrinsic baseline:
  /// the run displacement must not shrink a grid line around the cached
  /// presentation.
  LegacyImageRunPosition,
  /// The OfficeMath renderer has already expanded the ink bounds with the
  /// OpenType MATH `MathLeading` contract. The host must not add the ordinary
  /// paragraph auto-line-spacing excess a second time.
  OfficeMathExternal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OfficeMathBreakKind {
  Automatic,
  Manual {
    align_at: Option<u8>,
  },
  /// Boundary between adjacent `m:oMath` instances in one `m:oMathPara`.
  /// Each instance is a separate display equation rather than a wrapping
  /// continuation of the preceding equation.
  Equation,
}

#[derive(Clone, Debug)]
pub(crate) struct OfficeMathLineFragment {
  pub image: InlineImage,
  /// Discardable OfficeMath atom spacing between the preceding fragment and
  /// this fragment when both remain on the same physical line.
  pub same_line_gap_pt: f32,
  pub break_before: Option<OfficeMathBreakKind>,
  /// `brkBin=repeat` realizes a second operator only after an actual wrap.
  pub wrapped_prefix: Option<InlineImage>,
  /// Alternate previous-fragment paint used only when a repeated subtraction
  /// changes the sign at the physical end of the line.
  pub line_end_variant: Option<InlineImage>,
}

#[derive(Clone, Debug)]
pub(crate) struct OfficeMathLineLayout {
  pub fragments: Vec<OfficeMathLineFragment>,
  pub has_manual_break: bool,
  pub display_wrap_indent_pt: Option<f32>,
  pub display_wrap_right: bool,
  /// Operator advances from the unwrapped math origin when an alnAt uses them.
  pub operator_offsets_pt: Vec<f32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OfficeMathDisplayAlignment {
  Left,
  Center,
  CenterGroup,
  Right,
}

/// Formula-owned line metrics, separate from the padded SVG paint surface.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OfficeMathImageMetrics {
  pub font_line_height_pt: f32,
  pub paint_padding_pt: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OfficeMathDisplayLayout {
  /// `None` means that Word's `m:dispDef=off` path delegates horizontal
  /// adjustment to the owning WordprocessingML paragraph.
  pub alignment: Option<OfficeMathDisplayAlignment>,
  pub left_margin_pt: f32,
  pub right_margin_pt: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct InlineImage {
  /// Character-indent unit of the owning run, including its scale and pitch.
  /// Word uses this for a leading inline picture's firstLineChars indent.
  pub source_run_character_indent_unit_pt: Option<f32>,
  pub run_border: Option<BorderStyle>,
  pub data: Bytes,
  /// Physical METAFILEPICT retained by an embedded print presentation.
  pub metafile_external_header: Option<crate::render::emf_wmf::WmfExternalHeader>,
  pub content_type: Option<String>,
  pub blip_compression_state: common::BlipCompressionState,
  pub picture_frame: Option<Box<InlineShape>>,
  /// Legacy Word picture borders are independent of the VML host's outline.
  /// Their per-side printer extents also participate in the inline line box.
  pub vml_picture_borders: Option<Box<ParagraphBordersModel>>,
  /// Whether the picture frame geometry clips the image surface. DrawingML
  /// picture geometry does; VML `imagedata` is painted on top of its host
  /// shape and therefore keeps the image's implied rectangle un-clipped.
  pub picture_frame_clips_image: bool,
  /// DrawingML picture geometry fitted inside its Wordprocessing host.
  /// The host width/height still own wrapping and the paragraph line box.
  pub picture_paint_size_pt: Option<(f32, f32)>,
  /// Unrounded PICF goal times scale for a legacy inline bitmap's baseline.
  /// Its character height remains integral twips.
  pub picture_scaled_height_pt: Option<f32>,
  pub effects: Option<common::DrawingEffectSource>,
  pub static3d: Option<common::drawingml_3d::Static3dStyle>,
  pub width_pt: f32,
  pub height_pt: f32,
  /// Word 2010+ exchanges the inline character frame axes near a quarter turn.
  /// The authored picture dimensions and visual rotation remain independent.
  pub inline_frame_axes_swapped: bool,
  /// Child-space offset inside an inline DrawingML group or canvas.
  pub inline_offset_x_pt: f32,
  pub inline_offset_y_pt: f32,
  pub effect_left_pt: f32,
  pub effect_top_pt: f32,
  pub effect_right_pt: f32,
  pub effect_bottom_pt: f32,
  /// Distance from the visible object's bottom edge to its inline baseline.
  ///
  /// Ordinary pictures derive this from `effectExtent`; Office Math uses a
  /// negative value because its baseline lies above scripts below the axis.
  pub inline_baseline_gap_pt: Option<f32>,
  pub line_box: InlineImageLineBox,
  /// Natural OfficeMath is retained as this image. When it cannot fit a line,
  /// the host lays out these source-backed break fragments without scaling the
  /// complete formula as though it were an ordinary picture.
  pub office_math_line_layout: Option<Arc<OfficeMathLineLayout>>,
  /// Display-zone alignment is independent of the owning `w:p` alignment.
  /// Keep it on the realized OfficeMath object so only its physical lines are
  /// adjusted; ordinary text lines in the same `w:p` remain untouched.
  pub office_math_display_layout: Option<OfficeMathDisplayLayout>,
  pub office_math_metrics: Option<OfficeMathImageMetrics>,
  pub crop: ImageCrop,
  pub rotation_deg: f32,
  pub flip_horizontal: bool,
  pub flip_vertical: bool,
  pub metafile_background_color: Option<[u8; 3]>,
  pub alt_text: Option<String>,
  pub hyperlink_url: Option<String>,
  pub semantic_metafile_text: bool,
  /// Whether the metafile text is the visible fixed-output representation,
  /// rather than only an invisible semantic overlay over a raster preview.
  pub metafile_semantic_text_includes_raster_backdrop: bool,
  pub signature_line: Option<common::SignatureLineProperties<'static>>,
  /// ActiveX TextProps font resolved from the control persistence. This is
  /// separate from the static preview LOGFONT because the Office host may
  /// provide its document font when TextProps omits FontName.
  pub semantic_metafile_font_family: Option<Arc<str>>,
  /// A Word OLE object owns a terminal paragraph mark when its preview overhangs the line.
  pub embedded_object: bool,
  pub native_ole_equation: Option<super::math_type::MathTypeEquation>,
  /// Whether Word should paint a near-native EMF Header.Frame inside the
  /// authored DrawingML extent.
  pub metafile_native_size: bool,
  pub metafile_fixed_output_profile: common::MetafileFixedOutputProfile,
  pub placement: ImagePlacement,
  /// Authored wrapping retained when a polygon proxy owns line exclusions.
  /// Table-wide picture clearance still needs this source mode even though
  /// the paint host must not add another rectangular text exclusion.
  pub contour_owned_wrap: Option<ImageWrapMode>,
}

impl InlineImage {
  pub(super) fn plain(
    data: Bytes,
    content_type: Option<String>,
    width_pt: f32,
    height_pt: f32,
    placement: ImagePlacement,
  ) -> Self {
    Self {
      source_run_character_indent_unit_pt: None,
      run_border: None,
      data,
      metafile_external_header: None,
      content_type,
      blip_compression_state: common::BlipCompressionState::NotApplicable,
      picture_frame: None,
      vml_picture_borders: None,
      picture_frame_clips_image: false,
      picture_paint_size_pt: None,
      picture_scaled_height_pt: None,
      effects: None,
      static3d: None,
      width_pt,
      height_pt,
      inline_frame_axes_swapped: false,
      inline_offset_x_pt: 0.0,
      inline_offset_y_pt: 0.0,
      effect_left_pt: 0.0,
      effect_top_pt: 0.0,
      effect_right_pt: 0.0,
      effect_bottom_pt: 0.0,
      inline_baseline_gap_pt: None,
      line_box: InlineImageLineBox::CharacterLike,
      office_math_line_layout: None,
      office_math_display_layout: None,
      office_math_metrics: None,
      crop: ImageCrop::default(),
      rotation_deg: 0.0,
      flip_horizontal: false,
      flip_vertical: false,
      metafile_background_color: None,
      alt_text: None,
      hyperlink_url: None,
      semantic_metafile_text: false,
      metafile_semantic_text_includes_raster_backdrop: false,
      signature_line: None,
      semantic_metafile_font_family: None,
      embedded_object: false,
      native_ole_equation: None,
      metafile_native_size: false,
      metafile_fixed_output_profile: common::MetafileFixedOutputProfile::Default,
      placement,
      contour_owned_wrap: None,
    }
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VmlAutoShapeKind {
  Rectangle,
  RoundRectangle { adjustment_21600: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VmlAutoShape {
  pub kind: VmlAutoShapeKind,
  /// Alignment overrides positioning margins, but their original values
  /// still determine Word's authored device enclosure.
  pub authored_offset_pt: (f32, f32),
}

#[derive(Clone, Debug)]
pub(crate) struct InlineShape {
  /// Character-indent unit of an authored VML picture run. Even a floating shape
  /// owns a leading positive firstLineChars indent independently of its
  /// painted extent and the following text's font.
  pub source_run_character_indent_unit_pt: Option<f32>,
  /// Authored wrapping retained when an independent polygon owns exclusions.
  /// Position constraints still belong to this visible DrawingML host.
  pub contour_owned_wrap: Option<ImageWrapMode>,
  /// Run decoration is independent of the DrawingML shape/chart outline.
  pub run_border: Option<BorderStyle>,
  pub width_pt: f32,
  pub height_pt: f32,
  /// Inline line-box size owned by `wp:inline` or a pseudo-inline OfficeArt frame.
  ///
  /// A WPG child keeps its mapped child geometry in `width_pt`/`height_pt`,
  /// while the parent `wp:extent` remains the character-like object which
  /// changes the paragraph line height.  Keep those two coordinate-space
  /// contracts separate so table-cell clipping cannot mistake a short,
  /// offset child for the complete inline object.
  pub inline_frame_size_pt: Option<(f32, f32)>,
  /// Measure regenerated inline SmartArt after fitting its DrawingML text.
  pub measure_diagram_text_extent: bool,
  pub effect_left_pt: f32,
  pub effect_top_pt: f32,
  pub effect_right_pt: f32,
  pub effect_bottom_pt: f32,
  pub geometry: InlineShapeGeometry,
  pub offset_x_pt: f32,
  pub offset_y_pt: f32,
  pub rotation_deg: f32,
  pub flip_horizontal: bool,
  pub flip_vertical: bool,
  pub fill_color: Option<RgbColor>,
  pub fill_pattern: Option<common::PatternFill>,
  pub fill_override: Option<Box<common::Fill<'static>>>,
  pub additional_fill_colors: Vec<RgbColor>,
  pub fill_image: Option<InlineShapeImageFill>,
  pub stroke: Option<BorderStyle>,
  pub stroke_pattern: Option<common::PatternFill>,
  pub stroke_override: Option<Box<common::Stroke<'static>>>,
  pub allow_outside_page: bool,
  /// VML `v:line` keeps its paragraph-relative origin inside a table cell
  /// even when `o:allowincell="f"` lets its stroke extend across cell edges.
  pub vml_line: bool,
  /// Retain the legacy preset handle independently of its initially resolved
  /// path: percentage sizing changes the shape's physical dimensions.
  pub vml_auto_shape: Option<VmlAutoShape>,
  /// Recognized legacy AutoShape fold faces use a shaded solid primary fill,
  /// independently of the gradient that paints the main serialized path.
  pub vml_autoshape_shaded_faces: bool,
  /// Authored legacy identity joins the paint and rich-text import passes.
  /// Equal extents alone cannot establish that two frames share an owner.
  pub vml_shape_id: Option<Arc<str>>,
  /// Authored VML textbox successor; distinct from WPS numeric story IDs.
  pub vml_next_textbox: Option<Box<str>>,
  /// Word's legacy VML horizontal-rule object is exposed as an inline shape,
  /// but it owns a complete physical line and resolves its width against the
  /// current text frame.  Keep that semantic object distinct from an
  /// ordinary VML rectangle so layout can apply those contracts without
  /// changing generic inline-shape behavior.
  pub horizontal_rule: Option<InlineHorizontalRule>,
  pub placement: ImagePlacement,
  pub chart: Option<Box<InlineChart>>,
  /// Children of an atomic WordprocessingCanvas or multi-child Word group.
  /// Their coordinates are local to this host; an empty canvas retains its extent.
  pub canvas_children: Option<Vec<InlineItem>>,
  /// The inline container came from `wpc:wpc`, whose authored effect extents
  /// move all child paint and text together. WPG containers have another policy.
  pub wordprocessing_canvas_host: bool,
  /// A legacy locked canvas rasterizes its sharp child shadows together with
  /// the foreground, rather than first allocating separate effect bitmaps.
  pub legacy_locked_canvas: bool,
  pub text_warp: Option<Box<a::PresetTextWarp>>,
  /// DrawingML envelope insets from the shape's text rectangle, independent
  /// of the body margins used to lay out its unwarped paragraphs.
  pub drawingml_text_warp_insets_pt: Option<[f32; 4]>,
  /// Parent-realized authored WPG frame for a single-path WPS text story.
  /// Ordinary paint geometry retains its independent DrawingML transform.
  pub wordprocessing_text_warp_frame: Option<Box<WordprocessingTextWarpFrame>>,
  /// SmartArt text has its own rectangle and rotation, independently of paint.
  pub diagram_text_frame: Option<Box<DiagramTextFrame>>,
  /// The unpainted root box of an inline VML group still supplies the
  /// character baseline shared with text following that group.
  pub vml_group_flow_frame: Option<RelativeGroupSize>,
  pub office_art_extrusion: Option<Box<olecfsdk::doc::DocOfficeArtExtrusion>>,
  pub vml_text_fit_shape: bool,
  pub vml_text_fit_path: bool,
  /// Integer textpath controls, independent of the approximate preset used
  /// for unsupported path operators and multi-boundary envelopes.
  pub vml_text_path_source: Option<Arc<super::vml_textpath::Source>>,
  pub vml_text_trim: bool,
  pub text_fill: Option<Box<common::Fill<'static>>>,
  /// Bitmap `v:fill` on legacy WordArt paints the textpath glyphs, not its
  /// host geometry. Keep the image and tile parameters until shape placement.
  pub text_image_fill: Option<InlineShapeImageFill>,
  pub effects: Option<common::DrawingEffectSource>,
  pub static3d: Option<common::drawingml_3d::Static3dStyle>,
  /// Whether this leaf is hosted by `wps:wsp`.
  ///
  /// WordprocessingShape fixed output owns a distinct 600-DPI effect-surface
  /// quantization contract. Keep that provenance after import instead of
  /// inferring it later from fill, textbox, or effect content.
  pub wordprocessing_shape_host: bool,
  /// The WPS text frame belongs to a group/canvas drawing renderer. Preserve
  /// this even for a story containing only tables: its cell paragraphs have
  /// independent layout provenance, but table paint uses the group surface.
  pub wordprocessing_group_textbox: bool,
  /// SmartArt uses Word's effect sampling bounds without the WPS canvas's
  /// far-edge transport extension. Preserve this independently of text layout.
  pub wordprocessing_diagram_host: bool,
  /// Projection of this member about the enclosing SmartArt scene's origin.
  pub diagram_projection: Option<Box<DiagramProjection>>,
  /// Exact authored pen width and physical basis for a standalone WPS effect.
  /// The foreground and each effect surface realize their own device widths.
  pub wordprocessing_shape_effect_pen: Option<Box<common::DrawingMlDeviceStroke>>,
  /// Half the effective WPS outline width added to the text frame insets.
  /// Retain it even for `a:noFill`, whose outline has no drawable stroke.
  pub wordprocessing_shape_outline_text_inset_pt: f32,
  /// Fixed WPG table paint uses the parent-realized text rectangle, distinct
  /// from the floating-point outline geometry and paragraph layout.
  pub wordprocessing_table_story_frame: Option<Box<WordprocessingTableStoryFrame>>,
  /// Authored standalone `wp:docPr@id` joins the WPS geometry and rich story
  /// import passes. Equal extents alone do not prove a shared drawing owner.
  pub wordprocessing_shape_id: Option<u32>,
  /// Native Word exports a linked WPS shape's title/description (or fallback
  /// ScreenTip) as invisible searchable text, independently of its rich story.
  pub wordprocessing_shape_hyperlink_description: Option<Arc<str>>,
  /// Whether the nearest `wpc:wpc` host owns background paint through
  /// `wpc:bg` or `wpc:whole`.
  ///
  /// This is authored-paint state, not a visibility test: Word's fixed PDF
  /// output distinguishes `a:noFill` from an explicitly transparent solid
  /// fill when placing a WPS shadow bitmap. Preserve the state from import so
  /// effect layout does not have to infer it from flattened sibling shapes.
  pub wordprocessing_canvas_has_background_paint: bool,
  pub text_upright: bool,
  pub text_box_writing_mode: TextBoxWritingMode,
  /// Whether the WPS non-visual properties explicitly mark this shape as a
  /// Word text frame (`wps:cNvSpPr/@txBox`).  The marker is independent of
  /// `text_box_blocks`: Word text frames may intentionally have an empty
  /// textbox story while still participating in paragraph wrapping.
  pub word_text_frame: bool,
  /// Legacy VML distances before the shape's inscribed text rectangle is
  /// applied. The original inline margins also expand its text paint clip.
  pub vml_text_box: Option<VmlTextBox>,
  /// Authored WPS story/sequence identity; independent of drawing order.
  pub text_box_link: Option<TextBoxLink>,
  pub text_box_blocks: Vec<Block>,
  pub text_inset_left_pt: f32,
  pub text_inset_top_pt: f32,
  pub text_inset_right_pt: f32,
  pub text_inset_bottom_pt: f32,
  pub text_box_auto_fit: bool,
  pub text_box_resizes_to_fit: bool,
  pub text_box_word_wrap: bool,
  pub text_box_clip_vertical_overflow: bool,
  pub text_vertical_alignment: TextBoxVerticalAlignment,
}

#[derive(Clone, Debug)]
pub(crate) struct WordprocessingTableStoryFrame {
  pub size_twips: [i64; 2],
  pub inset_twips: [i64; 4],
  pub horizontal_margin_dots: [i64; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DiagramProjection {
  pub camera: common::drawingml_3d::Static3dProjection,
  pub member_view: Option<common::drawingml_3d::DiagramMemberView>,
  /// Recorded in group coordinates, then placed on the page before member rasterization.
  pub camera_window: Option<common::Rect>,
  pub shadow_plane_z_pt: Option<f32>,
}

#[derive(Clone, Debug)]
pub(crate) struct DiagramTextFrame {
  pub offset_x_pt: f32,
  pub offset_y_pt: f32,
  pub width_pt: f32,
  pub height_pt: f32,
  pub rotation_deg: f32,
  pub flip_vertical: bool,
  pub auto_fit: Option<DiagramTextAutoFit>,
}

#[derive(Clone, Debug)]
pub(crate) struct DiagramTextAutoFit {
  pub fit_text: bool,
  pub maximum_font_size_pt: f32,
  pub minimum_font_size_pt: f32,
  pub sync_group: Option<String>,
  pub fitted_margins: [Option<crate::render::diagram::DiagramFontMargin>; 4],
  pub paragraphs: Vec<DiagramAutoFitParagraph>,
}

#[derive(Clone, Debug)]
pub(crate) struct DiagramAutoFitParagraph {
  pub properties: Option<Box<a::ParagraphProperties>>,
  pub synthesized_bullet_left_margin: bool,
  pub synthesized_bullet_indent: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct WordprocessingTextWarpFrame {
  pub bounds_emu: [i64; 4],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TextBoxLink {
  pub story_id: u16,
  pub sequence: u16,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct VmlTextBox {
  /// Alignment overrides CSS margins for placement but preserves their device phase.
  pub authored_offset_pt: Option<(f32, f32)>,
  pub insets_pt: [f32; 4],
  pub rectangle: VmlTextRectangle,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum VmlTextRectangle {
  Frame,
  Ellipse,
  Custom { limo: bool },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InlineHorizontalRule {
  pub width: InlineHorizontalRuleWidth,
  pub alignment: InlineHorizontalRuleAlignment,
  pub standard: bool,
  pub no_shade: bool,
  /// Resolved run background, independent of the VML rectangle's fill.
  pub run_background: Option<RgbColor>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum InlineHorizontalRuleWidth {
  /// Fraction of the current paragraph line/frame width. VML stores this as
  /// tenths of a percent (`o:hrpct=500` means 50%).
  Percent(f32),
  /// `o:hrpct=0` retains the authored CSS width.
  Fixed,
}

impl InlineHorizontalRuleWidth {
  pub(super) fn from_tenths_percent(value: f32) -> Self {
    if value.abs() <= f32::EPSILON {
      Self::Fixed
    } else {
      Self::Percent(value.clamp(0.0, 1000.0) / 1000.0)
    }
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum InlineHorizontalRuleAlignment {
  #[default]
  Left,
  Center,
  Right,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TextBoxWritingMode {
  #[default]
  Horizontal,
  TopToBottomRightToLeft,
  BottomToTopLeftToRight,
  EastAsianVerticalRightToLeft,
  MongolianVerticalLeftToRight,
  StackedLeftToRight,
  StackedRightToLeft,
}

impl TextBoxWritingMode {
  pub(crate) fn is_vertical(self) -> bool {
    !matches!(self, Self::Horizontal)
  }
}

#[derive(Clone, Debug)]
pub(crate) struct InlineChart {
  pub image_fills: BTreeMap<String, InlineShapeImageFill>,
  pub user_shapes: Vec<InlineChartUserShape>,
  pub chart_space: Option<Box<c::ChartSpace>>,
  pub extended_chart_space: Option<Box<cx::ChartSpace>>,
  pub extended_chart_styles: Vec<cs::ChartStyle>,
  pub extended_chart_color_styles: Vec<cs::ColorStyle>,
  pub extended_chart_theme: crate::render::chartex::ChartExTheme,
  pub ui_language: Option<String>,
  pub format_locale: Option<String>,
  pub automatic_title: String,
  /// Resolved using the source application's chart defaults, independently
  /// of Word's paragraph compatibility mode.
  pub title_overlay: bool,
  pub title_style: TextStyle,
  /// Legend text. Axis titles and tick labels have independent OOXML text
  /// bodies and therefore use the role-specific styles below.
  pub label_style: TextStyle,
  pub table_label_style: Option<Arc<TextStyle>>,
  pub category_axis_title_style: TextStyle,
  pub value_axis_title_style: TextStyle,
  pub additional_axis_title_styles: Vec<TextStyle>,
  pub category_label_style: TextStyle,
  pub value_label_style: TextStyle,
  pub series_label_style: TextStyle,
  pub data_label_style: TextStyle,
  pub data_label_styles: Vec<Vec<Option<TextStyle>>>,
  pub data_label_rich_text_styles: Vec<Vec<Vec<TextStyle>>>,
  pub data_label_leader_line_styles: Vec<Vec<common::ShapeStyle<'static>>>,
  pub gridline_color: RgbColor,
  pub automatic_series_line_width_pt: f32,
  pub value_gridline_width_pt: Option<f32>,
  pub axis_line_width_pt: Option<f32>,
  pub category_axis_line_color: Option<RgbColor>,
  pub value_axis_line_color: Option<RgbColor>,
  pub category_major_gridline: Option<(RgbColor, f32)>,
  pub category_minor_gridline: Option<(RgbColor, f32)>,
  pub value_minor_gridline: Option<crate::common::Stroke<'static>>,
  pub category_major_gridline_stroke: Option<crate::common::Stroke<'static>>,
  pub series_axis_strokes: Vec<Option<crate::common::Stroke<'static>>>,
  pub series_colors: Vec<RgbColor>,
  pub series_point_colors: Vec<Vec<Option<RgbColor>>>,
  pub series_styles: Vec<common::ShapeStyle<'static>>,
  pub series_marker_styles: Vec<common::ShapeStyle<'static>>,
  pub series_point_marker_styles: Vec<Vec<Option<common::ShapeStyle<'static>>>>,
  pub automatic_series_marker_strokes: Vec<common::ShapeStyleValue<common::Stroke<'static>>>,
  pub automatic_series_fills: Vec<common::ShapeStyleValue<common::Fill<'static>>>,
  pub automatic_series_point_fills:
    Vec<Vec<Option<common::ShapeStyleValue<common::Fill<'static>>>>>,
  pub automatic_series_point_marker_strokes:
    Vec<Vec<Option<common::ShapeStyleValue<common::Stroke<'static>>>>>,
  pub data_point_effect_style: crate::render::chart::ChartShapeEffects,
  pub series_effect_styles: Vec<crate::render::chart::ChartShapeEffects>,
  pub series_marker_effect_styles: Vec<crate::render::chart::ChartShapeEffects>,
  pub series_point_effect_styles: Vec<Vec<Option<crate::render::chart::ChartShapeEffects>>>,
  pub series_point_marker_effect_styles: Vec<Vec<Option<crate::render::chart::ChartShapeEffects>>>,
  pub trendline_styles: Vec<Vec<common::ShapeStyle<'static>>>,
  pub error_bar_styles: Vec<Vec<common::ShapeStyle<'static>>>,
  pub group_decoration_styles: Vec<crate::pptx::chart::CartesianChartGroupDecorationStyle>,
  pub series_point_styles: Vec<Vec<Option<common::ShapeStyle<'static>>>>,
  pub surface_band_colors: Vec<Vec<(u32, RgbColor)>>,
  pub surface_band_styles: Vec<Vec<(u32, crate::common::ShapeStyle<'static>)>>,
  pub data_label_fill_colors: Vec<Vec<Option<RgbColor>>>,
  pub pie_data_label_shape_styles: Vec<Option<common::ShapeStyle<'static>>>,
  pub pie_data_label_image_effects:
    Vec<Option<common::drawingml_image_effects::ImageEffectContainer>>,
  pub pie_point_colors: Vec<RgbColor>,
  pub pie_point_styles: Vec<common::ShapeStyle<'static>>,
  pub split_connector: Option<common::ShapeStyleValue<common::Stroke<'static>>>,
  pub pie_legend_key_strokes: Vec<common::ShapeStyleValue<common::Stroke<'static>>>,
  pub leader_line_style: common::ShapeStyle<'static>,
  pub title_frame_style: common::ShapeStyle<'static>,
  pub legend_frame_style: common::ShapeStyle<'static>,
  pub chart_area_style: common::ShapeStyle<'static>,
  pub plot_area_style: common::ShapeStyle<'static>,
  pub floor_style: common::ShapeStyle<'static>,
  pub side_wall_style: common::ShapeStyle<'static>,
  pub back_wall_style: common::ShapeStyle<'static>,
}

#[derive(Clone, Debug)]
pub(crate) struct InlineChartUserShape {
  pub anchor: InlineChartUserShapeAnchor,
  pub shape: InlineShape,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum InlineChartUserShapeAnchor {
  Relative {
    from_x: f32,
    from_y: f32,
    to_x: f32,
    to_y: f32,
  },
  Absolute {
    from_x: f32,
    from_y: f32,
    width_pt: f32,
    height_pt: f32,
  },
}

#[derive(Clone, Debug)]
pub(crate) struct InlineShapeImageFill {
  pub data: Bytes,
  pub content_type: Option<String>,
  pub blip_compression_state: common::BlipCompressionState,
  pub crop: ImageCrop,
  pub rotation_deg: f32,
  pub flip_horizontal: bool,
  pub flip_vertical: bool,
  pub rotate_with_shape: bool,
  pub mode: InlineShapeImageFillMode,
}

#[derive(Clone, Debug)]
pub(crate) enum InlineShapeImageFillMode {
  Stretch,
  DrawingMlStretch {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
  },
  Contain,
  Cover,
  DrawingMlTile {
    tile: Box<a::Tile>,
    natural_size_pt: Option<(f32, f32)>,
  },
  Tile {
    size: Option<String>,
    origin: Option<String>,
    position: Option<String>,
  },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum InlineShapeGeometry {
  Rectangle,
  Line,
  Path {
    paths: Vec<common::DrawingPath>,
    outline: Option<Box<a::Outline>>,
    /// Preserve semantic presets through resolution. A preset rectangle can
    /// use Word's rectangle paint primitive; an authored custom rectangle
    /// retains its own path start and dash direction.
    preset: Option<a::ShapeTypeValues>,
  },
  Polyline {
    points: Vec<(f32, f32)>,
    closed: bool,
  },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TextBoxVerticalAlignment {
  #[default]
  Top,
  Center,
  Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum ImagePlacement {
  #[default]
  Inline,
  Floating(FloatingImagePlacement),
}

impl ImagePlacement {
  /// ECMA-376 Part 1 §20.4.2.3 defines `wp:anchor` as a floating object
  /// not positioned in line with text, while §20.4.2.8 makes `wp:inline`
  /// character-like. LibreOffice mirrors that split by creating a
  /// `SwFlyCntPortion` only for `FLY_AS_CHAR` objects.
  pub(crate) fn participates_in_host_line_metrics(self) -> bool {
    matches!(self, Self::Inline)
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FloatingImagePlacement {
  pub horizontal_relative_to: HorizontalImageReference,
  pub vertical_relative_to: VerticalImageReference,
  pub horizontal_alignment: Option<HorizontalImageAlignment>,
  pub vertical_alignment: Option<VerticalImageAlignment>,
  /// The shared host extent used by `wp:align` for children of a DrawingML
  /// group. Child geometry still keeps its own mapped width and height.
  pub alignment_extent: Option<FloatingAlignmentExtent>,
  /// Child offset inside a percentage-sized VML group host. The host extent
  /// owns alignment; this offset is scaled with that host at layout time.
  pub group_child_offset_x_pt: f32,
  pub group_child_offset_y_pt: f32,
  pub horizontal_offset_pt: f32,
  pub vertical_offset_pt: f32,
  pub horizontal_offset_pct: Option<f32>,
  pub vertical_offset_pct: Option<f32>,
  pub wrap: ImageWrapMode,
  pub wrap_side: ImageWrapSide,
  pub behind_text: bool,
  pub layout_in_cell: bool,
  /// The serialized anchor requested layoutInCell=false, but a line/character
  /// reference makes Word position it within the cell nonetheless.
  pub layout_in_cell_forced: bool,
  pub allow_overlap: bool,
  pub paint_order: FloatingPaintOrder,
  pub relative_width_to: Option<HorizontalImageReference>,
  pub relative_width_pct: Option<f32>,
  pub relative_height_to: Option<VerticalImageReference>,
  pub relative_height_pct: Option<f32>,
  pub margin_top_pt: f32,
  pub margin_right_pt: f32,
  pub margin_bottom_pt: f32,
  pub margin_left_pt: f32,
}

impl FloatingImagePlacement {
  pub(super) fn has_percentage_offset(self) -> bool {
    self.horizontal_offset_pct.is_some() || self.vertical_offset_pct.is_some()
  }
}

/// Components of a rotated OfficeArt child's placement that move with the
/// opposite root axis during nonuniform resizing. Ordinary groups use zero.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct VmlChildResize {
  pub left_from_height_pt: f32,
  pub top_from_width_pt: f32,
  pub axes_exchanged: bool,
}

/// Percentage axes size the outer group frame against the current text flow.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RelativeGroupSize {
  pub width: Option<(HorizontalImageReference, f32)>,
  pub height: Option<(VerticalImageReference, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FloatingAlignmentExtent {
  pub vml_child_resize: VmlChildResize,
  pub width_pt: f32,
  pub height_pt: f32,
  /// The VML owner has already fitted its children and resolved their common
  /// viewport. Do not fit an individual child again after that transaction.
  pub vml_auto_fit_resolved: bool,
  /// A root floating WPG sizes and aligns its effect enclosure while retaining
  /// the authored group transform. Other group producers have separate rules.
  pub wordprocessing_effect_extent_pt: Option<[f32; 4]>,
  /// Legacy VML path groups align their 96-DPI conservative enclosure, then
  /// round the content origin to document twips before placing children.
  pub vml_path_effect_extent_pt: Option<[f32; 4]>,
  pub relative_width_to: Option<HorizontalImageReference>,
  pub relative_width_pct: Option<f32>,
  pub relative_height_to: Option<VerticalImageReference>,
  pub relative_height_pct: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct FloatingPaintOrder {
  pub source: FloatingPaintOrderSource,
  /// Import resolves mixed VML/DrawingML stories before pagination. Keep the
  /// authored producer separately: wrap and text-frame ownership use it too.
  pub normalized_key: Option<u32>,
}

impl FloatingPaintOrder {
  pub const UNSPECIFIED: Self = Self {
    source: FloatingPaintOrderSource::Unspecified,
    normalized_key: None,
  };

  pub(crate) const fn drawing_ml_relative_height(value: u32) -> Self {
    Self {
      source: FloatingPaintOrderSource::DrawingMlRelativeHeight(value),
      normalized_key: None,
    }
  }

  pub(crate) const fn vml_z_index(value: Option<i32>) -> Self {
    Self {
      source: FloatingPaintOrderSource::VmlZIndex(value),
      normalized_key: None,
    }
  }

  pub(crate) const fn office_art_z_order(value: u32) -> Self {
    Self {
      source: FloatingPaintOrderSource::OfficeArtZOrder(value),
      normalized_key: None,
    }
  }

  pub(crate) fn is_vml(self) -> bool {
    matches!(self.source, FloatingPaintOrderSource::VmlZIndex(_))
  }

  pub(crate) fn is_drawing_ml(self) -> bool {
    matches!(
      self.source,
      FloatingPaintOrderSource::DrawingMlRelativeHeight(_)
    )
  }

  pub(crate) fn is_office_art(self) -> bool {
    matches!(self.source, FloatingPaintOrderSource::OfficeArtZOrder(_))
  }

  pub(crate) fn is_legacy_drawing(self) -> bool {
    self.is_vml() || self.is_office_art()
  }

  pub(crate) fn has_vml_z_index(self) -> bool {
    matches!(self.source, FloatingPaintOrderSource::VmlZIndex(Some(_)))
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FloatingPaintOrderSource {
  #[default]
  Unspecified,
  DrawingMlRelativeHeight(u32),
  /// A missing VML z-index keeps unspecified paint ordering, while retaining
  /// the legacy anchor producer independently of whether this is a text frame.
  VmlZIndex(Option<i32>),
  /// Position in the binary document's OfficeArt drawing collection.
  OfficeArtZOrder(u32),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ImageWrapSide {
  #[default]
  BothSides,
  Left,
  Right,
  Largest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HorizontalImageAlignment {
  Left,
  Center,
  Right,
  Inside,
  Outside,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VerticalImageAlignment {
  Top,
  Center,
  Bottom,
  Inside,
  Outside,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum HorizontalImageReference {
  Page,
  #[default]
  Margin,
  Column,
  Character,
  LeftMargin,
  RightMargin,
  InsideMargin,
  OutsideMargin,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum VerticalImageReference {
  Page,
  #[default]
  Margin,
  Paragraph,
  Line,
  TopMargin,
  BottomMargin,
  InsideMargin,
  OutsideMargin,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ImageWrapMode {
  #[default]
  Inline,
  Square,
  Tight,
  Through,
  TopBottom,
  None,
}
