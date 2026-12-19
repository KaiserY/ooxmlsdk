//! Excel prints its circular-reference trace after CalculateFull.
//! Follow flagged BIFF formulas without replacing the saved cell values.
use super::{
  BiffRecordData, CellAddress, CellRange, ExcelImport, FixedU16RecordKind, FormulaTokenData,
  XlsWorkbookView, address,
};
use olecfsdk::xls::FormulaRecord;

pub(super) fn attach(import: &mut ExcelImport, workbook: &XlsWorkbookView<'_>) {
  for (index, model) in import.sheets.iter().enumerate() {
    let sheet = workbook.sheets()[model.workbook_index];
    if sheet.kind() != super::BiffSubstreamKind::WorksheetOrDialogSheet {
      continue;
    }
    let mut cells = Vec::new();
    for record in sheet.direct_records() {
      match &record.data {
        BiffRecordData::FixedU16 {
          kind: FixedU16RecordKind::Iteration,
          value: 1,
        } => return,
        // MS-XLS Formula.fAlwaysCalc also marks dependents and volatile
        // functions. Only a back edge in the active dependency path counts.
        BiffRecordData::Formula(formula) if formula.flags & 1 != 0 => {
          let cell = formula.cell;
          cells.push((address(cell.row, cell.column), formula));
        }
        _ => {}
      }
    }
    if cells.is_empty() {
      continue;
    }
    cells.sort_by_key(|(a, _)| (a.row, a.col));
    cells.dedup_by_key(|(a, _)| *a);
    let mut trace = first_cycle(&cells, |i| direct_references(cells[i].1));
    if trace.is_some() && cells.iter().any(|(_, f)| has_if(f)) {
      trace = first_cycle(&cells, |i| precedents(import, index, cells[i].1));
    }
    if let Some(trace) = trace {
      // A direct self-reference stops the search but has no connector.
      if trace.len() > 1 {
        import.sheets[index].resources.circular_trace = trace.into_boxed_slice();
      }
      return;
    }
  }
}

fn has_if(formula: &FormulaRecord) -> bool {
  formula
    .tokens
    .rgce
    .tokens
    .iter()
    .any(|t| matches!(t.data, FormulaTokenData::Attribute{ options, .. } if options & 2 != 0))
}

fn precedents(import: &ExcelImport, sheet: usize, formula: &FormulaRecord) -> Vec<CellRange> {
  let stream = &formula.tokens.rgce;
  // Let the scalar evaluator choose IF arms against the imported values.
  // Straight references and ranges need no text translation or evaluation.
  if has_if(formula) {
    let cell = formula.cell;
    if let Some(text) = stream.to_a1(cell.row, cell.column) {
      return import.relative_formula_context().local_precedents(
        sheet,
        address(cell.row, cell.column),
        text,
      );
    }
    return Vec::new();
  }
  direct_references(formula)
}

fn direct_references(formula: &FormulaRecord) -> Vec<CellRange> {
  formula
    .tokens
    .rgce
    .tokens
    .iter()
    .filter_map(|token| {
      // PtgRef and PtgArea store absolute coordinates even with relative
      // copy flags in the column word. PtgRefN uses different semantics.
      let point = |row, col| address(row, col & 0x3fff);
      match token.data {
        FormulaTokenData::Reference { row, column } => {
          let at = point(row, column);
          Some(CellRange::new(at, at))
        }
        FormulaTokenData::Area {
          first_row,
          last_row,
          first_column,
          last_column,
        } => Some(CellRange::new(
          point(first_row, first_column),
          point(last_row, last_column),
        )),
        _ => None,
      }
    })
    .collect()
}

// Walk the formula stack in operand order. Keep ranges sparse and lazy:
// SUM(A:A) should not allocate a dependency per row or recurse on the host stack.
fn first_cycle<T>(
  cells: &[(CellAddress, T)],
  references: impl Fn(usize) -> Vec<CellRange>,
) -> Option<Vec<CellAddress>> {
  let neighbors = |i| {
    references(i).into_iter().flat_map(|range| {
      let first = cells.partition_point(|(a, _)| a.row < range.start.row);
      let end = cells.partition_point(|(a, _)| a.row <= range.end.row);
      (first..end).filter(move |&j| range.contains(cells[j].0))
    })
  };
  #[derive(Clone, Copy)]
  enum State {
    Unseen,
    Active(usize),
    Done,
  }
  let mut state = vec![State::Unseen; cells.len()];
  let mut stack = Vec::new();
  for root in 0..cells.len() {
    if !matches!(state[root], State::Unseen) {
      continue;
    }
    state[root] = State::Active(0);
    stack.push((root, neighbors(root)));
    while let Some((id, edges)) = stack.last_mut() {
      let Some(next) = edges.next() else {
        state[*id] = State::Done;
        stack.pop();
        continue;
      };
      match state[next] {
        State::Unseen => {
          state[next] = State::Active(stack.len());
          stack.push((next, neighbors(next)));
        }
        State::Active(begin) => {
          return Some(stack[begin..].iter().map(|(id, _)| cells[*id].0).collect());
        }
        State::Done => {}
      }
    }
  }
  None
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn circular_trace_excludes_the_lead_in_and_later_cycles() {
    let a = |row| address(row, 0);
    let cells = [(a(0), 1), (a(1), 3), (a(3), 1), (a(4), 4)];
    let path = first_cycle(&cells, |i| {
      let target = a(cells[i].1);
      vec![CellRange::new(if i == 1 { a(2) } else { target }, target)]
    });
    assert_eq!(path, Some(vec![a(1), a(3)]));
  }
}
