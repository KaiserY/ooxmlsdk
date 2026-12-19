use olecfsdk::doc::{
  Brc, Brc80, CellRange, Cssa, DocDirectFormattingRef, DocFile, DocParagraphRef, DocTableRef,
  DocTableRowRef, DocTables, FibVersion, KnownSprm, Prl, SprmKind, SprmOperand, StyleKind, Tc80,
};

use crate::{LayoutError, Result};

use super::super::model::{
  BorderStyle, CellBordersModel, CellMargins, RgbColor, ShadingPaint, Table, TableAlignment,
  TableBordersModel, TableCell, TableCellSpacing, TableCellVerticalAlignment, TableLayoutMode,
  TableRow,
};
use super::{StoryImporter, rgb, shading};

fn row_hidden(
  importer: &StoryImporter<'_>,
  row: DocTableRowRef<'_>,
  mark: DocDirectFormattingRef<'_>,
) -> Result<bool> {
  if importer.options.print_hidden_text.unwrap_or(false) {
    return Ok(false);
  }
  let paragraph_style = |paragraph: DocParagraphRef<'_>| -> Result<_> {
    let mut style = importer.default_style.clone();
    if importer.file.table.styles.is_some() {
      let properties = paragraph.style()?.properties()?;
      super::apply_character_base_properties(
        &importer.fonts,
        &mut style,
        &properties.character_properties,
      );
    }
    Ok(style)
  };
  // The row terminator normally settles visibility without visiting cells.
  let end = row.terminating_paragraph();
  let (run, _) = importer.resolve_run(
    &paragraph_style(end)?,
    mark.character_run().properties.as_deref(),
    mark.text_piece().property_modifications()?,
  )?;
  if !run.hidden {
    return Ok(false);
  }
  // Word retains the whole row for even one visible character or cell mark.
  for paragraph in row.paragraphs() {
    if paragraph.local_cp_range().start == mark.local_cp() {
      break;
    }
    let style = paragraph_style(paragraph)?;
    for segment in paragraph.formatted_text_segments() {
      let segment = segment?;
      let (run, _) = importer.resolve_run(
        &style,
        segment.character_run().source().properties.as_deref(),
        segment.text().property_modifications()?,
      )?;
      if !run.hidden {
        return Ok(false);
      }
    }
  }
  Ok(true)
}

pub(super) struct VisibleRows<'a> {
  rows: Vec<DocTableRowRef<'a>>,
  hidden_tail: bool,
}

pub(super) fn visible_rows<'a>(
  importer: &StoryImporter<'_>,
  source: &DocTableRef<'a>,
) -> Result<Option<VisibleRows<'a>>> {
  let mut rows = Vec::with_capacity(source.rows().len());
  let mut hidden_tail = false;
  for &row in source.rows() {
    let mark = row.terminating_paragraph().formatting_at_mark()?;
    // A deleted row mark removes the row even if the cells contain text.
    if !super::mark_deleted(mark)? {
      hidden_tail = row_hidden(importer, row, mark)?;
      if !hidden_tail {
        rows.push(row);
      }
    }
  }
  Ok((!rows.is_empty()).then_some(VisibleRows { rows, hidden_tail }))
}

pub(super) fn import(
  importer: &mut StoryImporter<'_>,
  source: &DocTableRef<'_>,
  visible: &VisibleRows<'_>,
  tables: &DocTables<'_>,
  containing_table_layout: Option<TableLayoutMode>,
) -> Result<Table> {
  let source_rows = &visible.rows;
  let mut rows = Vec::with_capacity(source_rows.len());
  let mut placement = None;
  let mut allow_overlap = true;
  for &row in source_rows {
    let properties = row_properties(importer.file, row)?;
    if rows.is_empty() {
      // DocTableRef already separates rows with different positioning.
      placement = super::frame::table_placement(&properties);
      allow_overlap = properties
        .iter()
        .rev()
        .find_map(|property| match (property.sprm.kind(), &property.operand) {
          (SprmKind::Known(KnownSprm::TFNoAllowOverlap), SprmOperand::Byte(value)) => {
            Some(*value == 0)
          }
          _ => None,
        })
        .unwrap_or(true);
    }
    rows.push(Row::read(importer.file, row, properties)?);
  }
  let outer_left = rows
    .iter()
    .map(|row| row.boundaries[0] - row.width_before)
    .min()
    .unwrap_or_default();
  let outer_right = rows
    .iter()
    .map(|row| row.boundaries[row.boundaries.len() - 1] + row.width_after)
    .max()
    .unwrap_or_default();
  let compatibility = importer
    .file
    .table
    .document_properties
    .as_ref()
    .and_then(|properties| properties.value.extension.word2000())
    .map(|properties| &properties.compatibility_options);
  if compatibility.is_some_and(|options| options.align_tables_row_by_row) {
    // MS-DOC Copts.fAlignTablesRowByRow. Align the occupied cells before
    // merging row boundaries so border joins and vertical spans agree.
    // Left alignment retains TWidthBefore, even in this compatibility mode.
    for row in &mut rows {
      let before = row.boundaries[0] - outer_left;
      let after = outer_right - row.boundaries[row.boundaries.len() - 1];
      let shift = match row.model.alignment {
        Some(TableAlignment::Right) => after,
        Some(TableAlignment::Center) => (after - before) / 2,
        _ => continue,
      };
      for edge in &mut row.boundaries {
        *edge += shift;
      }
    }
  }
  let first = rows
    .first()
    .ok_or_else(|| LayoutError::InvalidInput("DOC table is empty".into()))?;
  let layout = first.model.layout.unwrap_or(TableLayoutMode::Fixed);
  let (preferred_width_pt, preferred_width_pct) = first.preferred_width;
  // TInsert and TDxaCol describe physical cells. Without a TDefTable,
  // a fixed percentage table with complete dxa preferences derives its
  // proportions from TCellWidth, even when the saved columns are wider.
  let use_cell_widths = preferred_width_pct.is_some_and(|pct| pct > 0.0)
    && placement.is_none()
    && containing_table_layout.is_none()
    && rows.iter().all(|row| {
      row.grid_origin.is_none()
        && row.model.layout.unwrap_or(layout) == TableLayoutMode::Fixed
        && row.boundaries == first.boundaries
        && row.width_before == 0
        && row.width_after == 0
        && row
          .cells
          .iter()
          .all(|(cell, merge)| *merge == 0 && cell.preferred_width_pt.is_some_and(|w| w > 0.0))
    });
  let mut grid: Vec<_> = rows
    .iter()
    .flat_map(|row| row.boundaries.iter().copied())
    .collect();
  grid.extend([outer_left, outer_right]);
  grid.sort_unstable();
  grid.dedup();
  // Word 2000+ reads the first text edge from the saved TDefTable grid.
  // For centered and right-aligned tables it shifts the aligned position
  // by the difference between that edge and TWidthIndent. Word usually
  // writes matching values, but other producers can omit the indent.
  let saved_grid_indent = (first.grid_origin.is_some()
    && first.legacy_indent.is_none()
    && !first.right_to_left
    && placement.is_none()
    && containing_table_layout.is_none()
    && source.document_part().part() == olecfsdk::doc::FieldDocumentPart::Main
    && importer.file.word_document.fib.version() != FibVersion::Word97)
    .then(|| points(first.indent.unwrap_or(0)));
  let indent_left_pt = match (saved_grid_indent, first.indent, first.legacy_indent) {
    (Some(_), _, _) => points(outer_left),
    (_, Some(indent), _) => points(indent),
    (_, None, legacy)
      if containing_table_layout.is_none() && (legacy.is_some() || first.grid_origin.is_some()) =>
    {
      // TDxaLeft includes the half gap. TDefTable already gives the grid
      // edge. In both cases the shared legacy layout expects the content
      // indent and subtracts the leading cell's actual padding itself.
      let edge = legacy.map_or(outer_left, |indent| indent - first.half_gap);
      points(edge) + first.cells[0].0.margins.left_pt
    }
    (_, None, Some(indent)) => points(indent),
    (_, None, None) => points(outer_left + first.half_gap),
  };
  let in_header_footer = source.document_part().part() == olecfsdk::doc::FieldDocumentPart::Header;
  let split_allowed = placement.is_some()
    && !compatibility.is_some_and(|options| options.do_not_break_wrapped_tables);
  let mut table = Table {
    recovered_absolute_grid: false,
    wordprocessing_shape_paint_grid: false,
    column_widths_pt: if use_cell_widths {
      Vec::new()
    } else {
      grid
        .windows(2)
        .map(|span| points(span[1] - span[0]))
        .collect()
    },
    preferred_width_pt,
    preferred_width_pct,
    layout,
    containing_table_layout,
    indent_left_pt,
    alignment: first.model.alignment.unwrap_or_default(),
    right_to_left: first.right_to_left,
    align_leading_cell_content: containing_table_layout.is_none(),
    in_header_footer,
    placement,
    allow_overlap,
    split_allowed,
    following_text_flow: super::super::floating_table_follows_text_flow(
      placement,
      containing_table_layout.is_some(),
      in_header_footer,
    ),
    wrap_on_all_pages: false,
    explicit_no_repeat_header: false,
    page_break_before: false,
    starts_after_last_rendered_page_break: false,
    borders: first.model.borders,
    cell_spacing: first.model.cell_spacing.unwrap_or_default(),
    rows: Vec::with_capacity(rows.len()),
  };
  let mut leading_headers = true;
  for (row, source_row) in rows.into_iter().zip(source_rows) {
    let mut model = row.finish(importer, *source_row, tables, &grid, layout)?;
    if table.rows.is_empty()
      && let Some(requested_indent) = saved_grid_indent
    {
      // TDefTable stores the grid, while the shared indent names the
      // first text edge. Wait for the resolved row so inherited borders
      // and merged cells use the same edit inset as final placement.
      table.indent_left_pt += super::super::layout::leading_cell_inset(&table, &model);
      model.grid_alignment_offset_pt = Some(table.indent_left_pt - requested_indent);
    }
    model.inset_bottom_border = visible.hidden_tail && table.rows.len() + 1 == source_rows.len();
    if !use_cell_widths && model.layout.unwrap_or(layout) == TableLayoutMode::Fixed {
      // Word reserves a point between the horizontal cell margins, even
      // for an empty cell. Apply the minimum to the complete merged cell
      // on the shared grid, so other rows inherit the expanded edge once.
      let mut start = model.grid_before;
      for cell in &mut model.cells {
        // Fixed TAP edges take precedence over the competing TC80 widths.
        cell.preferred_width_pt = None;
        cell.preferred_width_pct = None;
        let end = start + cell.grid_span;
        super::super::layout::grow_last_spanned_column_to_width(
          &mut table.column_widths_pt[start..end],
          cell.margins.left_pt + cell.margins.right_pt + 1.0,
        );
        start = end;
      }
    }
    // MS-DOC TTableBorders and TTableBorders80 apply to the current row.
    // Preserve an empty row border set when the shared model would otherwise
    // inherit the first row's borders.
    if table.borders.is_some() && model.borders.is_none() {
      model.borders = Some(TableBordersModel::default());
    }
    leading_headers &= model.repeat_header;
    model.repeat_header = leading_headers;
    table.rows.push(model);
  }
  if table.placement.is_some() {
    // Word repeats the table position as a frame on its cell paragraphs.
    // Only the table participates in wrapping the surrounding story.
    super::super::flatten_table_cell_paragraph_frames(&mut table.rows);
  }
  // Read the effective first paragraph before reordering RTL cells. An
  // inherited PFPageBreakBefore moves the outer table just like a direct one.
  table.page_break_before =
    super::super::transferred_table_page_break_before(&table.rows, source.table_depth() as usize);
  if table.right_to_left {
    super::super::normalize_right_to_left_table(&mut table);
  }
  Ok(table)
}

struct Row {
  boundaries: Vec<i32>,
  grid_origin: Option<i32>,
  cells: Vec<(TableCell, u8)>,
  model: TableRow,
  preferred_width: (Option<f32>, Option<f32>),
  indent: Option<i32>,
  legacy_indent: Option<i32>,
  half_gap: i32,
  width_before: i32,
  width_after: i32,
  right_to_left: bool,
}

fn row_properties(file: &DocFile, source: DocTableRowRef<'_>) -> Result<Vec<Prl>> {
  let end = source.terminating_paragraph().local_cp_range().end.value();
  let direct = file.direct_paragraph_formatting_at_cp(source.document_part().part(), end - 1)?;
  let mut properties = direct.applied_properties.properties;
  let style_index =
    properties
      .iter()
      .rev()
      .find_map(|property| match (property.sprm.kind(), &property.operand) {
        (SprmKind::Known(KnownSprm::TIstd), SprmOperand::Word(bytes)) => {
          Some(u16::from_le_bytes(*bytes))
        }
        _ => None,
      });
  if let Some(style_index) = style_index {
    let table_style = |index| {
      file
        .style_properties(index)
        .ok()
        .filter(|style| style.style_kind == StyleKind::Table)
    };
    // MS-DOC applies the resolved TAPX style hierarchy before the direct
    // row properties. An unavailable TIstd selects the default table style.
    if let Some(style) = table_style(style_index).or_else(|| table_style(0x000b)) {
      properties.splice(..0, style.table_properties.properties);
    }
  }
  Ok(properties)
}

impl Row {
  fn read(file: &DocFile, source: DocTableRowRef<'_>, properties: Vec<Prl>) -> Result<Self> {
    let version = file.word_document.fib.version();
    let half_gap = properties.iter().rev().find_map(|property| {
      match (property.sprm.kind(), &property.operand) {
        (SprmKind::Known(KnownSprm::TDxaGapHalf), SprmOperand::Word4(bytes)) => {
          Some(i32::from(i16::from_le_bytes(*bytes)).max(0))
        }
        _ => None,
      }
    });
    // Word 97 rows store their horizontal cell margins in the half gap.
    // Word 2000+ uses the 108-twip default. An explicit TCellPaddingDefault
    // replaces either fallback on the specified sides.
    let lateral_margin_pt = points(if version == FibVersion::Word97 {
      half_gap.unwrap_or(108)
    } else {
      108
    });
    let mut margins = CellMargins {
      left_pt: lateral_margin_pt,
      right_pt: lateral_margin_pt,
      ..CellMargins::zero()
    };
    for property in &properties {
      if property.sprm.kind() == SprmKind::Known(KnownSprm::TCellPaddingDefault)
        && let SprmOperand::TableCellSpacing(padding) = &property.operand
      {
        apply_margins(&mut margins, *padding);
      }
    }
    let cell_count = source.cell_count();
    let mut row = Self {
      boundaries: Vec::new(),
      grid_origin: None,
      cells: Vec::with_capacity(cell_count),
      model: TableRow::default(),
      preferred_width: (None, None),
      indent: None,
      legacy_indent: None,
      half_gap: half_gap.unwrap_or_default(),
      width_before: 0,
      width_after: 0,
      right_to_left: false,
    };
    let invalid_range =
      || LayoutError::InvalidInput("DOC table column operation has an invalid cell range".into());
    let mut widths = Vec::with_capacity(cell_count + 1);
    // MS-DOC permits a row to start with TDefTable or TInsert. Replay cell
    // geometry and formatting in order so later insertions retain earlier edits.
    for property in properties {
      let SprmKind::Known(sprm) = property.sprm.kind() else {
        continue;
      };
      match (sprm, property.operand) {
        // Word 2002 and later ignore the physical justification in TJc90.
        // A missing logical TJc then leaves the row at its default alignment.
        (KnownSprm::TJc90, _) if version.n_fib() >= FibVersion::Word2002.n_fib() => {}
        (KnownSprm::TDefTable, SprmOperand::TableDefinition(definition)) => {
          row.grid_origin = definition.column_boundaries.first().copied().map(i32::from);
          widths.clear();
          row.cells.clear();
          for (index, edges) in definition.column_boundaries.windows(2).enumerate() {
            widths.push(i32::from(edges[1]) - i32::from(edges[0]));
            row.cells.push(cell(definition.cells.get(index), margins));
          }
        }
        (KnownSprm::TInsert, SprmOperand::Dword([first, count, low, high])) => {
          let first = usize::from(first);
          let count = usize::from(count);
          if first > widths.len() || count == 0 || widths.len() + count > 63 {
            return Err(invalid_range());
          }
          let width = i32::from(u16::from_le_bytes([low, high]));
          widths.splice(first..first, std::iter::repeat_n(width, count));
          row
            .cells
            .splice(first..first, (0..count).map(|_| cell(None, margins)));
        }
        (KnownSprm::TDelete, SprmOperand::Word([first, limit])) => {
          let range = usize::from(first)..usize::from(limit);
          if range.is_empty() || range.end > widths.len() {
            return Err(invalid_range());
          }
          widths.drain(range.clone());
          row.cells.drain(range);
        }
        (KnownSprm::TDxaCol, SprmOperand::Dword([first, limit, low, high])) => {
          let range = usize::from(first)..usize::from(limit);
          let selected = widths.get_mut(range).ok_or_else(invalid_range)?;
          selected.fill(i32::from(u16::from_le_bytes([low, high])));
        }
        (sprm, operand) => row.apply(sprm, operand),
      }
    }
    if widths.is_empty() || widths.len() != cell_count || widths.iter().any(|&width| width <= 0) {
      return Err(LayoutError::InvalidInput(
        "DOC table grid does not match its cell marks".into(),
      ));
    }
    let left = row
      .grid_origin
      .unwrap_or_else(|| row.legacy_indent.or(row.indent).unwrap_or(0) - row.half_gap);
    let mut edge = left;
    for width in &mut widths {
      edge += *width;
      *width = edge;
    }
    widths.insert(0, left);
    row.boundaries = widths;
    Ok(row)
  }

  fn apply(&mut self, sprm: KnownSprm, operand: SprmOperand) {
    match (sprm, operand) {
      (KnownSprm::TJc | KnownSprm::TJc90, SprmOperand::Word(bytes)) => {
        self.model.alignment = match u16::from_le_bytes(bytes) {
          0 => Some(TableAlignment::Left),
          1 => Some(TableAlignment::Center),
          2 => Some(TableAlignment::Right),
          _ => None,
        };
      }
      (KnownSprm::TFBiDi | KnownSprm::TFBiDi90, SprmOperand::Word(bytes)) => {
        self.right_to_left |= u16::from_le_bytes(bytes) != 0;
      }
      (KnownSprm::TFAutofit, SprmOperand::Byte(value)) => {
        self.model.layout = Some(if value == 0 {
          TableLayoutMode::Fixed
        } else {
          TableLayoutMode::AutoFit
        });
      }
      (KnownSprm::TDxaLeft, SprmOperand::Word4(bytes)) => {
        self.legacy_indent = Some(i32::from(i16::from_le_bytes(bytes)));
      }
      (KnownSprm::TWidthIndent, SprmOperand::ThreeBytes([3, low, high])) => {
        self.indent = Some(i32::from(i16::from_le_bytes([low, high])));
      }
      (KnownSprm::TTableWidth, SprmOperand::ThreeBytes([unit, low, high])) => {
        self.preferred_width = width(unit, u16::from_le_bytes([low, high]));
      }
      (
        KnownSprm::TWidthBefore | KnownSprm::TWidthAfter,
        SprmOperand::ThreeBytes([3, low, high]),
      ) => {
        let value = u16::from_le_bytes([low, high]);
        if sprm == KnownSprm::TWidthBefore {
          self.width_before = i32::from(value);
        } else {
          self.width_after = i32::from(value);
        }
      }
      (KnownSprm::TDyaRowHeight, SprmOperand::Word4(bytes)) => {
        let height = i16::from_le_bytes(bytes);
        self.model.height_pt = (height != 0).then(|| points(height.unsigned_abs()));
        self.model.exact_height = height < 0;
      }
      (KnownSprm::TFCantSplit | KnownSprm::TFCantSplit90, SprmOperand::Byte(value)) => {
        self.model.cant_split = value != 0;
      }
      (KnownSprm::TTableHeader, SprmOperand::Byte(value)) => self.model.repeat_header = value != 0,
      (KnownSprm::TFKeepFollow, SprmOperand::Byte(value)) => self.model.keep_with_next = value != 0,
      (KnownSprm::TTextFlow, SprmOperand::Dword([first, limit, low, high])) => {
        // MS-DOC CellRangeTextFlow overrides TC80 on the physical cells
        // before grid spans or merges are resolved.
        let rotation = text_rotation(u16::from_le_bytes([low, high]));
        for cell in self.cells_mut(CellRange { first, limit }) {
          cell.text_rotation_deg = rotation;
        }
      }
      (KnownSprm::TVertMerge, SprmOperand::Variable8(bytes)) => {
        // MS-DOC 2.9.343 addresses one physical cell, even if the
        // preceding row uses a different number of cells for its grid.
        if let [index, flag @ (0 | 1 | 3)] = bytes.as_slice()
          && let Some((cell, _)) = self.cells.get_mut(usize::from(*index))
        {
          cell.vertical_merge_continue = *flag == 1;
        }
      }
      (KnownSprm::TVertAlign, SprmOperand::Variable8(bytes)) => {
        // MS-DOC CellRangeVertAlign also applies to cells constructed by
        // sprmTInsert, which need not have a corresponding TC80.
        if let [first, limit, alignment] = bytes.as_slice() {
          for cell in self.cells_mut(CellRange {
            first: *first,
            limit: *limit,
          }) {
            cell.vertical_alignment = vertical_alignment(*alignment);
          }
        }
      }
      (KnownSprm::TCellSpacingDefault, SprmOperand::TableCellSpacing(spacing)) => {
        self.model.cell_spacing = match spacing.width_type {
          0 => Some(TableCellSpacing::Collapsed),
          3 | 0x13 => Some(TableCellSpacing::Separated(points(spacing.width))),
          _ => None,
        };
      }
      (KnownSprm::TCellPadding, SprmOperand::TableCellSpacing(padding)) => {
        for cell in self.cells_mut(padding.cells) {
          apply_margins(&mut cell.margins, padding);
        }
      }
      (KnownSprm::TCellFHideMark, SprmOperand::TableCellHideMark(mark)) => {
        // MS-DOC CellHideMarkOperand overrides the TC80 flag, including
        // cells created by TInsert without a saved TC80.
        for cell in self.cells_mut(mark.cells) {
          cell.hide_end_mark = mark.hide_when_empty != 0;
        }
      }
      (KnownSprm::TCellWidth, SprmOperand::TableCellWidth(preferred)) => {
        for cell in self.cells_mut(preferred.cells) {
          (cell.preferred_width_pt, cell.preferred_width_pct) =
            width(preferred.width_type, preferred.width);
        }
      }
      (KnownSprm::TTableBorders, SprmOperand::TableBorders(value)) => {
        self.model.borders = Some(table_borders(value.borders.map(border)));
      }
      (KnownSprm::TTableBorders80, SprmOperand::TableBorders80(value)) => {
        self.model.borders = Some(table_borders(value.borders.map(border80)));
      }
      (KnownSprm::TDefTableShd80, SprmOperand::TableShading80(shadings)) => {
        for ((cell, _), shading) in self.cells.iter_mut().zip(shadings) {
          cell.shading = Some(shading::indexed(shading));
        }
      }
      (
        KnownSprm::TDefTableShd
        | KnownSprm::TDefTableShd2nd
        | KnownSprm::TDefTableShd3rd
        | KnownSprm::TDefTableShdRaw
        | KnownSprm::TDefTableShdRaw2nd
        | KnownSprm::TDefTableShdRaw3rd,
        SprmOperand::TableShading(shadings),
      ) => {
        let first = match sprm {
          KnownSprm::TDefTableShd2nd | KnownSprm::TDefTableShdRaw2nd => 22,
          KnownSprm::TDefTableShd3rd | KnownSprm::TDefTableShdRaw3rd => 44,
          _ => 0,
        };
        let inherits_nil = matches!(
          sprm,
          KnownSprm::TDefTableShdRaw
            | KnownSprm::TDefTableShdRaw2nd
            | KnownSprm::TDefTableShdRaw3rd
        );
        // Both generations are row edits. The saved order determines which
        // definition paints when their cell ranges overlap.
        for ((cell, _), shading) in self.cells.iter_mut().skip(first).zip(shadings) {
          if inherits_nil && shading::is_nil(shading) {
            continue;
          }
          cell.shading = Some(shading::direct(shading));
        }
      }
      (
        KnownSprm::TBrcTopCv
        | KnownSprm::TBrcLeftCv
        | KnownSprm::TBrcBottomCv
        | KnownSprm::TBrcRightCv,
        SprmOperand::TableBorderColors(colors),
      ) => {
        for ((cell, _), color) in self.cells.iter_mut().zip(colors) {
          let side = match sprm {
            KnownSprm::TBrcTopCv => &mut cell.borders.top,
            KnownSprm::TBrcLeftCv => &mut cell.borders.left,
            KnownSprm::TBrcBottomCv => &mut cell.borders.bottom,
            _ => &mut cell.borders.right,
          };
          if let Some(border) = side {
            border.color = rgb(color);
          }
        }
      }
      (KnownSprm::TSetBrc, SprmOperand::TableBorder(value)) => self.set_cell_borders(
        value.cells,
        value.borders_to_apply,
        border(value.border),
        value.border.border_type == 0xff,
      ),
      (KnownSprm::TSetBrc80, SprmOperand::TableBorder80(value)) => self.set_cell_borders(
        value.cells,
        value.borders_to_apply,
        border80(value.border),
        value.border.border_type == 0xff,
      ),
      _ => {}
    }
  }

  fn cells_mut(&mut self, range: CellRange) -> impl Iterator<Item = &mut TableCell> {
    self
      .cells
      .iter_mut()
      .take(usize::from(range.limit))
      .skip(usize::from(range.first))
      .map(|(cell, _)| cell)
  }

  fn set_cell_borders(
    &mut self,
    range: CellRange,
    sides: u8,
    border: Option<BorderStyle>,
    nil: bool,
  ) {
    for cell in self.cells_mut(range) {
      let edges = [
        &mut cell.borders.top,
        &mut cell.borders.left,
        &mut cell.borders.bottom,
        &mut cell.borders.right,
      ];
      let suppressions = [
        &mut cell.border_suppressions.top,
        &mut cell.border_suppressions.left,
        &mut cell.border_suppressions.bottom,
        &mut cell.border_suppressions.right,
      ];
      for (index, (edge, suppression)) in edges.into_iter().zip(suppressions).enumerate() {
        if sides & (1 << index) != 0 {
          *edge = border;
          *suppression = nil;
        }
      }
    }
  }

  fn finish(
    mut self,
    importer: &mut StoryImporter<'_>,
    source: DocTableRowRef<'_>,
    tables: &DocTables<'_>,
    grid: &[i32],
    table_layout: TableLayoutMode,
  ) -> Result<TableRow> {
    // TDefTable stores absolute cell edges separately for every row. Share
    // the union of those edges, retaining spans and omitted edge columns.
    let grid_index = |position| grid.partition_point(|&edge| edge < position);
    let first = grid_index(self.boundaries[0]);
    let last = grid_index(self.boundaries[self.boundaries.len() - 1]);
    self.model.grid_before = first;
    self.model.grid_after = grid.len() - 1 - last;
    self.model.width_before_pt = (first != 0).then(|| points(grid[first] - grid[0]));
    self.model.width_after_pt =
      (self.model.grid_after != 0).then(|| points(grid[grid.len() - 1] - grid[last]));
    let source_cells = source.cells()?;
    if source_cells.cells().len() != self.cells.len() {
      return Err(LayoutError::InvalidInput(
        "DOC table cell coverage changed".into(),
      ));
    }
    let mut merging = false;
    for (index, (&source_cell, (mut cell, merge))) in
      source_cells.cells().iter().zip(self.cells).enumerate()
    {
      let edges = &self.boundaries[index..=index + 1];
      cell.grid_span = grid_index(edges[1]) - grid_index(edges[0]);
      if merging
        && merge == 1
        && let Some(previous) = self.model.cells.last_mut()
      {
        previous.grid_span += cell.grid_span;
        previous.preferred_width_pt = previous
          .preferred_width_pt
          .map(|width| width + points(edges[1] - edges[0]));
        continue;
      }
      merging = merge >= 2;
      // Binary Word applies doNotVertAlignCellWithSp even with the Copts bit
      // clear. The whole cell starts at print top, preserving the distance
      // from earlier paragraphs to an anchor on a later line.
      if cell.vertical_alignment != TableCellVerticalAlignment::Top {
        let range = source_cell.global_cp_range();
        let anchors = &importer.cell_floating_anchors;
        let first = anchors.partition_point(|&cp| cp < range.start.value());
        if anchors.get(first).is_some_and(|&cp| cp < range.end.value()) {
          cell.vertical_alignment = TableCellVerticalAlignment::Top;
        }
      }
      // MS-DOC fvmMerge keeps the cell's geometry but hides its contents.
      // As in DOCX, retain the paragraphs without consuming list numbers
      // or start overrides that belong to the next visible cell.
      let counters = cell
        .vertical_merge_continue
        .then(|| importer.counters.clone());
      importer.import_story(
        source_cell.blocks_with_tables(tables)?.blocks(),
        tables,
        None,
        Some(table_layout),
        &mut cell.blocks,
      )?;
      if let Some(counters) = counters {
        importer.counters = counters;
      }
      super::super::strip_table_cell_page_breaks(&mut cell.blocks);
      if let Some(rotation) = cell.text_rotation_deg {
        super::super::rotate_blocks_text(&mut cell.blocks, rotation);
      }
      if let Some(background) = cell.shading.and_then(ShadingPaint::solid_color) {
        super::super::apply_table_cell_background(&mut cell.blocks, background, true);
      }
      self.model.cells.push(cell);
    }
    self.model.keep_with_next |=
      super::super::table_row_keep_with_next(&self.model.cells, source.table_depth() as usize);
    Ok(self.model)
  }
}

fn apply_margins(margins: &mut CellMargins, padding: Cssa) {
  let size = match padding.width_type {
    0 => 0.0,
    3 => points(padding.width),
    _ => return,
  };
  let sides = [
    &mut margins.top_pt,
    &mut margins.left_pt,
    &mut margins.bottom_pt,
    &mut margins.right_pt,
  ];
  for (index, side) in sides.into_iter().enumerate() {
    if padding.border_sides & (1 << index) != 0 {
      *side = size;
    }
  }
}

fn points(twips: impl Into<i32>) -> f32 {
  twips.into() as f32 / 20.0
}

fn width(unit: u8, value: u16) -> (Option<f32>, Option<f32>) {
  match unit {
    2 => (None, Some(f32::from(value) / 5000.0)),
    3 => (Some(points(value)), None),
    _ => (None, None),
  }
}

fn text_rotation(flow: u16) -> Option<f32> {
  match flow {
    1 | 5 => Some(90.0),
    3 => Some(-90.0),
    _ => None,
  }
}

fn vertical_alignment(value: u8) -> TableCellVerticalAlignment {
  match value {
    1 => TableCellVerticalAlignment::Center,
    2 => TableCellVerticalAlignment::Bottom,
    _ => TableCellVerticalAlignment::Top,
  }
}

fn cell(source: Option<&Tc80>, margins: CellMargins) -> (TableCell, u8) {
  let format = source.map(|source| source.formatting);
  let (preferred_width_pt, preferred_width_pct) = source.map_or((None, None), |source| {
    width(source.formatting.width_type, source.preferred_width)
  });
  let [top, left, bottom, right] = source.map_or([None; 4], |source| source.borders.map(border80));
  let [no_top, no_left, no_bottom, no_right] = source.map_or([false; 4], |source| {
    source.borders.map(|border| border.border_type == 0xff)
  });
  (
    TableCell {
      blocks: Vec::new(),
      shading: None,
      borders: CellBordersModel {
        top,
        left,
        bottom,
        right,
      },
      border_suppressions: super::super::model::CellBorderSuppressions {
        top: no_top,
        left: no_left,
        bottom: no_bottom,
        right: no_right,
      },
      margins,
      preferred_width_pt,
      preferred_width_pct,
      grid_span: 1,
      vertical_merge_continue: format.is_some_and(|format| format.vertical_merge == 1),
      no_wrap: format.is_some_and(|format| format.no_wrap && format.width_type != 3),
      fit_text: format.is_some_and(|format| format.fit_text),
      hide_end_mark: format.is_some_and(|format| format.hide_mark),
      vertical_alignment: vertical_alignment(format.map_or(0, |format| format.vertical_alignment)),
      text_rotation_deg: format.and_then(|flags| text_rotation(u16::from(flags.text_flow))),
    },
    format.map_or(0, |format| format.horizontal_merge),
  )
}

fn table_borders(
  [top, left, bottom, right, inside_horizontal, inside_vertical]: [Option<BorderStyle>; 6],
) -> TableBordersModel {
  TableBordersModel {
    top,
    left,
    bottom,
    right,
    inside_horizontal,
    inside_vertical,
  }
}

pub(super) fn border(value: Brc) -> Option<BorderStyle> {
  border_style(
    value.border_type,
    value.line_width,
    value.spacing,
    (value.color.auto != 0xff).then(|| rgb(value.color)),
    value.shadow,
  )
}

pub(super) fn border80(value: Brc80) -> Option<BorderStyle> {
  border_style(
    value.border_type,
    value.line_width,
    value.spacing,
    super::indexed_color(value.color_index),
    value.shadow,
  )
}

fn border_style(
  kind: u8,
  size: u8,
  spacing: u8,
  color: Option<RgbColor>,
  shadow: bool,
) -> Option<BorderStyle> {
  use super::w::BorderValues as B;
  // MS-DOC §2.9.22 maps BrcType to Word's border kinds. Both Brc and
  // Brc80 specify the authored component in eighths of a point. Layout
  // needs the complete footprint, including fixed rails and variable gaps.
  let value = match kind {
    0 | 0xff => return None,
    0x03 => B::Double,
    0x06 => B::Dotted,
    0x07 => B::Dashed,
    0x08 => B::DotDash,
    0x09 => B::DotDotDash,
    0x0a => B::Triple,
    0x0b => B::ThinThickSmallGap,
    0x0c => B::ThickThinSmallGap,
    0x0d => B::ThinThickThinSmallGap,
    0x0e => B::ThinThickMediumGap,
    0x0f => B::ThickThinMediumGap,
    0x10 => B::ThinThickThinMediumGap,
    0x11 => B::ThinThickLargeGap,
    0x12 => B::ThickThinLargeGap,
    0x13 => B::ThinThickThinLargeGap,
    0x14 => B::Wave,
    0x15 => B::DoubleWave,
    0x16 => B::DashSmallGap,
    0x17 => B::DashDotStroked,
    0x18 => B::ThreeDEmboss,
    0x19 => B::ThreeDEngrave,
    0x1a => B::Outset,
    0x1b => B::Inset,
    _ => B::Single,
  };
  // Word retains a one-eighth-point component when reopening DOC. Its
  // medium-gap thick rail is one printer dot, versus two at size 2.
  let mut border = super::super::compound_border_style(
    value,
    Some(u32::from(size)),
    Some(u32::from(spacing)),
    None,
    None,
  )?;
  border.color = color.unwrap_or_default();
  border.shadow = shadow;
  if let Some(relief) = &mut border.relief {
    relief.automatic_color = color.is_none();
  }
  Some(border)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn binary_border_records_share_word_layout_and_printer_widths() {
    // Native Word horizontal and vertical cell edges, in 600 dpi dots.
    for (kind, size, extent, rails) in [
      (0x03, 8, 3.0, [8, 8, 8, 0, 0]),
      (0x0c, 12, 3.0, [6, 6, 12, 0, 0]),
      (0x0e, 1, 0.25, [1, 1, 1, 0, 0]),
      (0x0e, 24, 6.0, [25, 12, 12, 0, 0]),
      (0x0f, 24, 6.0, [12, 12, 25, 0, 0]),
      (0x10, 24, 9.0, [12, 12, 25, 12, 12]),
      (0x12, 24, 5.25, [6, 25, 12, 0, 0]),
      (0x18, 18, 3.75, [6, 18, 6, 0, 0]),
      (0x19, 24, 6.0, [12, 25, 12, 0, 0]),
    ] {
      let current = border(Brc {
        color: olecfsdk::doc::ColorRef {
          red: 255,
          green: 0,
          blue: 0,
          auto: 0,
        },
        border_type: kind,
        line_width: size,
        spacing: 3,
        shadow: true,
        frame: false,
        reserved: 0,
      })
      .unwrap();
      let indexed = border80(Brc80 {
        color_index: 6,
        border_type: kind,
        line_width: size,
        spacing: 3,
        shadow: true,
        frame: false,
        reserved: false,
      })
      .unwrap();
      assert_eq!(current, indexed);
      assert!(current.shadow);
      assert_eq!(current.spacing_pt, 3.0);
      assert_eq!(current.width_pt, extent);
      assert_eq!(
        crate::docx::border_bands::device_widths(current),
        Some(rails)
      );
    }
  }
}
