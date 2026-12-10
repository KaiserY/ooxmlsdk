use std::collections::{HashMap, HashSet};
use std::ops::Range;

use ooxmlsdk_formula::{FormulaDependency, FormulaEvaluationBook, SheetId};

use super::{FormulaCell, formula_address};

#[derive(Clone, Copy)]
pub(super) struct CalculationCell<'a> {
  pub(super) sheet: usize,
  pub(super) formula: &'a FormulaCell,
}

pub(super) struct IterationPlan<'a> {
  pub(super) precedents: Vec<CalculationCell<'a>>,
  pub(super) circular: Vec<CalculationCell<'a>>,
  pub(super) iterative: Vec<CalculationCell<'a>>,
}

impl<'a> IterationPlan<'a> {
  pub(super) fn new(formulas: &'a [Vec<FormulaCell>], book: &FormulaEvaluationBook<'_>) -> Self {
    let mut cells = Vec::new();
    let sheet_cells: Vec<Range<usize>> = formulas
      .iter()
      .enumerate()
      .map(|(sheet, formulas)| {
        let start = cells.len();
        cells.extend(
          formulas
            .iter()
            .map(|formula| CalculationCell { sheet, formula }),
        );
        cells[start..].sort_unstable_by_key(|cell| {
          let address = cell.formula.address;
          (address.row, address.col)
        });
        start..cells.len()
      })
      .collect();
    let indices: HashMap<_, _> = cells
      .iter()
      .enumerate()
      .map(|(index, cell)| {
        let sheet = book.sheet_names[cell.sheet].id;
        ((sheet, formula_address(cell.formula.address)), index)
      })
      .collect();
    let mut precedents = Vec::with_capacity(cells.len());
    let mut dependents = vec![Vec::new(); cells.len()];
    for (index, cell) in cells.iter().enumerate() {
      let sheet = book.sheet_names[cell.sheet].id;
      let address = formula_address(cell.formula.address);
      let parsed = ooxmlsdk_formula::parse_formula_text(sheet, cell.formula.formula.as_str());
      let mut dependencies: Vec<(SheetId, FormulaDependency<'_>)> = parsed
        .dependencies
        .into_iter()
        .map(|dependency| (sheet, dependency))
        .collect();
      let mut visited_names = HashSet::new();
      let mut edges = Vec::new();
      while let Some((evaluation_sheet, dependency)) = dependencies.pop() {
        match dependency {
          FormulaDependency::Cell { sheet, address } => {
            edges.extend(indices.get(&(sheet, address)).copied());
          }
          FormulaDependency::Range(range) => {
            let sheet_id = match &range.sheet_name {
              Some(name) => book.sheet_id_by_name(&name.0),
              None => Some(range.sheet),
            };
            let end_sheet_id = match &range.end_sheet_name {
              Some(name) => book.sheet_id_by_name(&name.0),
              None => sheet_id,
            };
            let sheet_index = |id| {
              book
                .sheet_names
                .iter()
                .position(|sheet| Some(sheet.id) == id)
            };
            if let Some(start) = sheet_index(sheet_id)
              && let Some(end) = sheet_index(end_sheet_id)
            {
              let range = range.range;
              let top = range.start.row.min(range.end.row).saturating_add(1);
              let bottom = range.start.row.max(range.end.row).saturating_add(1);
              let columns =
                range.start.column.min(range.end.column)..=range.start.column.max(range.end.column);
              for span in &sheet_cells[start.min(end)..=start.max(end)] {
                let candidates = &cells[span.clone()];
                let first = candidates.partition_point(|cell| cell.formula.address.row < top);
                let end = candidates.partition_point(|cell| cell.formula.address.row <= bottom);
                edges.extend((first..end).filter_map(|offset| {
                  let address = formula_address(candidates[offset].formula.address);
                  columns
                    .contains(&address.column)
                    .then_some(span.start + offset)
                }));
              }
            }
          }
          FormulaDependency::Name(name) => {
            if visited_names.insert((evaluation_sheet, name.to_ascii_uppercase()))
              && let Some((scope, expanded)) =
                book.defined_name_dependencies_at(evaluation_sheet, address, &name)
            {
              dependencies.extend(expanded.into_iter().map(|dependency| (scope, dependency)));
            }
          }
          FormulaDependency::External(_) | FormulaDependency::Volatile => {}
        }
      }
      edges.sort_unstable();
      edges.dedup();
      for &dependency in &edges {
        dependents[dependency].push(index);
      }
      precedents.push(edges);
    }

    // Reverse DFS order on dependents identifies strongly connected
    // components with their precedents first. Within a circular component,
    // the workbook's row order lets later cells read the new values.
    let mut plan = Self {
      precedents: Vec::new(),
      circular: Vec::new(),
      iterative: Vec::new(),
    };
    let mut assigned = vec![false; cells.len()];
    let mut affected = vec![false; cells.len()];
    let mut stack = Vec::new();
    let mut component = Vec::new();
    for root in finishing_order(&dependents).into_iter().rev() {
      if std::mem::replace(&mut assigned[root], true) {
        continue;
      }
      stack.push(root);
      while let Some(index) = stack.pop() {
        component.push(index);
        for &dependency in &precedents[index] {
          if !std::mem::replace(&mut assigned[dependency], true) {
            stack.push(dependency);
          }
        }
      }
      component.sort_unstable();
      let circular = component.len() > 1 || precedents[root].contains(&root);
      for index in component.drain(..) {
        let cell = cells[index];
        if circular {
          plan.circular.push(cell);
        }
        affected[index] = circular || precedents[index].iter().any(|&index| affected[index]);
        if affected[index] {
          plan.iterative.push(cell);
        } else {
          plan.precedents.push(cell);
        }
      }
    }
    plan
  }
}

fn finishing_order(edges: &[Vec<usize>]) -> Vec<usize> {
  let mut visited = vec![false; edges.len()];
  let mut order = Vec::with_capacity(edges.len());
  let mut stack = Vec::new();
  for root in 0..edges.len() {
    stack.push((root, false));
    while let Some((index, finishing)) = stack.pop() {
      if finishing {
        order.push(index);
      } else if !std::mem::replace(&mut visited[index], true) {
        stack.push((index, true));
        stack.extend(edges[index].iter().map(|&index| (index, false)));
      }
    }
  }
  order
}
