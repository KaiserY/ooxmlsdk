//! Iterative traversal for the Word table → row → cell → table cycle.
//! Generated code handles each schema's fields up to the next recursive
//! edge. The same frame drivers work for all three entry points.
use super::{SdkError, XmlReader};
use crate::schemas::w::{
  Table, TableCell, TableCellChoice, TableChoice2, TableRow, TableRowChoice,
};

pub(crate) enum TableReadFrame {
  Table(Table),
  Row(TableRow),
  Cell(TableCell),
}

impl TableReadFrame {
  pub(crate) fn read(mut self, reader: &mut XmlReader<'_>) -> Result<Self, SdkError> {
    let mut parents = Vec::new();
    loop {
      let next = match &mut self {
        Self::Table(value) => value.table_read_next(reader),
        Self::Row(value) => value.table_read_next(reader),
        Self::Cell(value) => value.table_read_next(reader),
      };
      match next {
        Ok(Some(child)) => {
          parents.push(self);
          self = child;
        }
        Ok(None) => {
          let Some(mut parent) = parents.pop() else {
            return Ok(self);
          };
          match (&mut parent, self) {
            (Self::Table(table), Self::Row(row)) => table
              .table_choice2
              .push(TableChoice2::TableRow(Box::new(row))),
            (Self::Row(row), Self::Cell(cell)) => row
              .table_row_choice
              .push(TableRowChoice::TableCell(Box::new(cell))),
            (Self::Cell(cell), Self::Table(table)) => cell
              .table_cell_choice
              .push(TableCellChoice::Table(Box::new(table))),
            _ => unreachable!("invalid table continuation"),
          }
          self = parent;
        }
        Err(error) => {
          // A malformed sibling can follow a completed, deeply nested table.
          for mut frame in parents.into_iter().chain([self]) {
            match &mut frame {
              Self::Table(t) => t.clear_recursive_tables(),
              Self::Row(r) => clear_row(r),
              Self::Cell(c) => clear_cell(c),
            }
          }
          return Err(error);
        }
      }
    }
  }
}

pub(crate) enum TableWriteFrame<'a> {
  Table(std::slice::Iter<'a, TableChoice2>),
  Row(std::slice::Iter<'a, TableRowChoice>),
  Cell(std::slice::Iter<'a, TableCellChoice>),
}

impl TableWriteFrame<'_> {
  pub(crate) fn write(mut self, writer: &mut impl std::io::Write) -> std::io::Result<()> {
    let mut parents = Vec::new();
    loop {
      let next = match &mut self {
        Self::Table(items) => Table::table_write_next(writer, items)?,
        Self::Row(items) => TableRow::table_write_next(writer, items)?,
        Self::Cell(items) => TableCell::table_write_next(writer, items)?,
      };
      if let Some(child) = next {
        parents.push(self);
        self = child;
      } else {
        // The caller of write_inner owns the root's closing tag.
        let Some(parent) = parents.pop() else {
          return Ok(());
        };
        writer.write_all(match self {
          Self::Table(_) => b"</w:tbl>",
          Self::Row(_) => b"</w:tr>",
          Self::Cell(_) => b"</w:tc>",
        })?;
        self = parent;
      }
    }
  }
}

fn clear_cell(cell: &mut TableCell) {
  for child in &mut cell.table_cell_choice {
    if let TableCellChoice::Table(t) = child {
      t.clear_recursive_tables();
    }
  }
}

fn clear_row(row: &mut TableRow) {
  for child in &mut row.table_row_choice {
    if let TableRowChoice::TableCell(cell) = child {
      clear_cell(cell);
    }
  }
}

impl Table {
  /// Remove nested tables iteratively before dropping very deep documents.
  pub fn clear_recursive_tables(&mut self) {
    let mut pending = Vec::new();
    fn detach(table: &mut Table, pending: &mut Vec<Table>) {
      for item in &mut table.table_choice2 {
        let TableChoice2::TableRow(row) = item else {
          continue;
        };
        for item in &mut row.table_row_choice {
          let TableRowChoice::TableCell(cell) = item else {
            continue;
          };
          for child in cell
            .table_cell_choice
            .extract_if(.., |c| matches!(c, TableCellChoice::Table(_)))
          {
            if let TableCellChoice::Table(t) = child {
              pending.push(*t);
            }
          }
        }
      }
    }
    detach(self, &mut pending);
    while let Some(mut table) = pending.pop() {
      detach(&mut table, &mut pending);
    }
  }
}
