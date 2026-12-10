use super::*;

pub(crate) struct FormulaEvaluatorEngine<'book, 'engine, 'doc> {
  pub(crate) book: &'book FormulaEvaluationBook<'doc>,
  pub(crate) engine: &'engine CalcEngine,
  pub(crate) current_sheet: SheetId,
  pub(crate) current_cell: Option<CellAddress>,
  pub(crate) grammar: FormulaGrammar,
  pub(crate) array_context: bool,
  pub(crate) calc_a1_indirect_bang_reference: bool,
}

pub(crate) fn evaluate_parsed_formula_raw<'doc>(
  book: &FormulaEvaluationBook<'doc>,
  current_sheet: SheetId,
  current_cell: Option<CellAddress>,
  formula: &ParsedFormula<'doc>,
  array_context: bool,
) -> Option<FormulaValue<'doc>> {
  if !formula.unsupported.is_empty() {
    return Some(FormulaValue::Error(FormulaErrorValue::Error));
  }
  if let Some(value) = book.evaluate_special_formula_text(
    current_sheet,
    current_cell,
    formula.source.as_ref(),
    formula.grammar,
  ) {
    return Some(value);
  }
  if formula.grammar == FormulaGrammar::OpenFormula
    && formula_contains_unquoted_getting_data(formula.source.as_ref())
  {
    return Some(FormulaValue::Error(FormulaErrorValue::PairExpected));
  }
  let engine = CalcEngine::new();
  FormulaEvaluatorEngine {
    book,
    engine: &engine,
    current_sheet,
    current_cell,
    grammar: formula.grammar,
    array_context,
    calc_a1_indirect_bang_reference: formula.grammar == FormulaGrammar::CalcA1
      && !formula.source.trim_start().starts_with('=')
      && formula.source.to_ascii_uppercase().contains("INDIRECT")
      && formula.source.contains('!')
      && !formula.source.to_ascii_uppercase().contains(";0)")
      && !formula.source.to_ascii_uppercase().contains(",0)"),
  }
  .evaluate_program(formula.program.as_ref()?, program_borrowed_source(formula))
}

fn formula_contains_unquoted_getting_data(formula: &str) -> bool {
  let mut quoted = false;
  let mut index = 0;
  while index < formula.len() {
    let rest = &formula[index..];
    let ch = rest.chars().next().expect("valid formula char");
    match ch {
      '"' => {
        index += ch.len_utf8();
        if quoted && formula[index..].starts_with('"') {
          index += '"'.len_utf8();
        } else {
          quoted = !quoted;
        }
      }
      _ if !quoted
        && rest
          .get(.."#getting_data".len())
          .is_some_and(|value| value.eq_ignore_ascii_case("#getting_data")) =>
      {
        return true;
      }
      _ => {
        index += ch.len_utf8();
      }
    }
  }
  false
}

pub(crate) fn evaluate_formula_text_raw<'doc>(
  book: &FormulaEvaluationBook<'doc>,
  current_sheet: SheetId,
  current_cell: Option<CellAddress>,
  formula: &str,
  grammar: FormulaGrammar,
) -> Option<FormulaValue<'doc>> {
  let parsed = parse_formula(current_sheet, Cow::Owned(formula.to_string()), grammar);
  evaluate_parsed_formula_raw(book, current_sheet, current_cell, &parsed, false)
    .map(FormulaValue::into_owned)
}

impl<'book, 'engine, 'doc> FormulaEvaluatorEngine<'book, 'engine, 'doc> {
  pub(crate) fn evaluate_program(
    &self,
    program: &FormulaProgram,
    borrowed_source: Option<&'doc str>,
  ) -> Option<FormulaValue<'doc>> {
    self
      .engine
      .start_formula(self.book.random_seed, self.current_sheet, self.current_cell);
    let evaluator = self.compat_evaluator();
    evaluate_program_with_context(program, borrowed_source, &evaluator)
  }

  pub(crate) fn compat_evaluator(&self) -> FormulaEvaluator<'_, 'doc> {
    FormulaEvaluator {
      book: self.book,
      engine: self.engine,
      current_sheet: self.current_sheet,
      current_cell: self.current_cell,
      grammar: self.grammar,
      locals: BTreeMap::new(),
      call_depth: 0,
      array_context: self.array_context,
      current_value: None,
      calc_a1_indirect_bang_reference: self.calc_a1_indirect_bang_reference,
    }
  }
}

fn program_borrowed_source<'doc>(formula: &ParsedFormula<'doc>) -> Option<&'doc str> {
  match &formula.source {
    Cow::Borrowed(source) => Some(*source),
    Cow::Owned(_) => None,
  }
}

pub(crate) fn evaluate_program_with_context<'doc>(
  program: &FormulaProgram,
  borrowed_source: Option<&'doc str>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<FormulaValue<'doc>> {
  let root = program.root?;
  match evaluate_node_value(program, borrowed_source, root, evaluator) {
    DirectEvaluation::Value(value) => Some(value),
    DirectEvaluation::Unsupported => None,
  }
}

enum DirectEvaluation<'doc> {
  Value(FormulaValue<'doc>),
  Unsupported,
}

fn evaluate_node_value<'doc>(
  program: &FormulaProgram,
  borrowed_source: Option<&'doc str>,
  id: FormulaExprId,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> DirectEvaluation<'doc> {
  evaluate_node_operand(program, borrowed_source, id, evaluator)
    .and_then(|value| value.into_value(evaluator))
    .map(DirectEvaluation::Value)
    .unwrap_or(DirectEvaluation::Unsupported)
}

pub(crate) fn evaluate_arg_direct<'doc>(
  arg: EvalArg<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<FormulaValue<'doc>> {
  match evaluate_node_value(arg.program, arg.borrowed_source, arg.id, evaluator) {
    DirectEvaluation::Value(value) => Some(value),
    DirectEvaluation::Unsupported => None,
  }
}

pub(super) fn evaluate_node_operand<'doc>(
  program: &FormulaProgram,
  borrowed_source: Option<&'doc str>,
  id: FormulaExprId,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<EvalOperand<'doc>> {
  let node = program.node(id)?;
  match &node.kind {
    FormulaNodeKind::Blank | FormulaNodeKind::MissingArgument => {
      Some(EvalOperand::Value(FormulaValue::Blank))
    }
    FormulaNodeKind::Text(value) => Some(EvalOperand::Value(FormulaValue::String(
      crate::code::program_text_cow(program, borrowed_source, node.span, *value)?,
    ))),
    FormulaNodeKind::Number(value) => Some(EvalOperand::Value(FormulaValue::Number(match value {
      FormulaNumberLiteral::Integer(value) => *value as f64,
      FormulaNumberLiteral::Number(value) => *value,
    }))),
    FormulaNodeKind::Boolean(value) => Some(EvalOperand::Value(FormulaValue::Boolean(*value))),
    FormulaNodeKind::Error(value) => Some(EvalOperand::Value(FormulaValue::Error(*value))),
    FormulaNodeKind::Reference(reference) => {
      program_reference_operand(program, borrowed_source, node.span, reference, evaluator)
    }
    FormulaNodeKind::Unary { op, expr } => {
      let value =
        evaluate_node_operand(program, borrowed_source, *expr, evaluator)?.into_value(evaluator)?;
      let value = evaluator.evaluate_unary_value(*op, value)?;
      Some(EvalOperand::Value(value))
    }
    FormulaNodeKind::Binary { op, left, right } => {
      let right = evaluate_node_operand(program, borrowed_source, *right, evaluator)?;
      if matches!(
        op,
        FormulaOperator::Range | FormulaOperator::Union | FormulaOperator::Intersection
      ) {
        let left = evaluate_node_operand(program, borrowed_source, *left, evaluator)?;
        let value = evaluate_reference_binary(evaluator, *op, left, right)?;
        return Some(EvalOperand::Value(value));
      }
      let left =
        evaluate_node_operand(program, borrowed_source, *left, evaluator)?.into_value(evaluator)?;
      let right_evaluator = evaluator.with_current_value(left.clone());
      let right = right.into_value(&right_evaluator)?;
      let value = evaluator.evaluate_binary_values(*op, left, right)?;
      Some(EvalOperand::Value(value))
    }
    FormulaNodeKind::Function { name, args } => {
      let args = program.args(*args)?;
      let name = crate::code::function_name_cow(program, borrowed_source, node.span, *name)?;
      let function = crate::function::resolve_function_name(name.as_ref());
      let eval_args = EvalArgs::new(program, args, borrowed_source);
      if let Some(cube) = evaluator.book.local_cube.as_deref()
        && let Some(function) = super::cube::CubeFunction::from_name(&name)
      {
        return function
          .evaluate(cube, eval_args, evaluator)
          .map(EvalOperand::Value);
      }
      if evaluator.call_depth == 0
        && let Some(
          random @ (crate::function::FormulaFunctionId::Rand
          | crate::function::FormulaFunctionId::Randbetween),
        ) = function
        && let Some(draws) = evaluator
          .book
          .recorded_random_draws(evaluator.current_sheet, evaluator.current_cell)
        && let Some(draw) = recorded_draw_for_node(draws, program, id)
      {
        let args = crate::function::FunctionArgs::new_lazy(eval_args).reader(evaluator);
        return crate::function::evaluate_scalar_random(evaluator, random, args, Some(draw))
          .map(EvalOperand::Value);
      }
      if let Some(value) = super::lambda::evaluate_function_operand(&name, eval_args, evaluator) {
        return value;
      }
      match crate::code::control_for_function(function) {
        Some(control) => evaluate_control_call(control, eval_args, evaluator),
        None => crate::function::evaluate_function(
          evaluator,
          function,
          &name,
          crate::function::FunctionArgs::new_lazy(eval_args),
        )
        .map(EvalOperand::Value),
      }
    }
    FormulaNodeKind::Array(span) => {
      let elements = program.array_elements(*span)?;
      let cols = usize::from(span.cols);
      let rows_len = usize::from(span.rows);
      let mut rows = Vec::with_capacity(rows_len);
      for row_elements in elements.chunks(cols) {
        let mut row = Vec::with_capacity(row_elements.len());
        for element in row_elements {
          let value = evaluate_node_operand(program, borrowed_source, *element, evaluator)?
            .into_value(evaluator)?;
          row.push(value);
        }
        rows.push(row);
      }
      Some(EvalOperand::Value(FormulaValue::Matrix(rows)))
    }
    FormulaNodeKind::Call { callee, args } => {
      let callee = evaluate_node_operand(program, borrowed_source, *callee, evaluator)?;
      super::lambda::invoke(
        callee,
        EvalArgs::new(program, program.args(*args)?, borrowed_source),
        evaluator,
      )
    }
    FormulaNodeKind::Unsupported(_) => None,
  }
}

fn recorded_draw_for_node(
  draws: &RecordedRandomDraws,
  program: &FormulaProgram,
  id: FormulaExprId,
) -> Option<f64> {
  match draws {
    RecordedRandomDraws::Scalar(bits) => (program.root == Some(id)).then(|| f64::from_bits(*bits)),
    RecordedRandomDraws::Calls(values) => {
      // The evaluator may visit the right operand first. Bind each observation
      // to the source call, independent of evaluation order and skipped branches.
      let start = program.nodes.get(id.0 as usize)?.span?.start;
      let index = program
        .nodes
        .iter()
        .filter(|node| {
          let FormulaNodeKind::Function { name, .. } = node.kind else {
            return false;
          };
          node.span.is_some_and(|span| span.start < start)
            && crate::code::function_name_cow(program, None, node.span, name).is_some_and(|name| {
              matches!(
                crate::function::resolve_function_name(&name),
                Some(
                  crate::function::FormulaFunctionId::Rand
                    | crate::function::FormulaFunctionId::Randbetween
                )
              )
            })
        })
        .count();
      values.get(index)?.map(f64::from_bits)
    }
  }
}

fn program_reference_operand<'doc>(
  program: &FormulaProgram,
  borrowed_source: Option<&'doc str>,
  span: Option<crate::program::SourceSpan>,
  reference: &FormulaReference,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<EvalOperand<'doc>> {
  match reference {
    FormulaReference::Cell(reference) => {
      if let FormulaSheetReference::External { book, sheet } = reference.target.sheet {
        return Some(EvalOperand::ExternalReference(
          crate::code::external_reference_from_cell(
            program,
            book,
            sheet,
            reference.target,
            reference.flags,
          )?,
        ));
      }
      Some(EvalOperand::Reference(
        crate::code::qualified_range_from_points(
          evaluator.current_sheet,
          program,
          reference.target,
          reference.target,
          reference.flags,
        )?,
      ))
    }
    FormulaReference::Range(reference) => {
      if let FormulaSheetReference::External { book, sheet } = reference.start.sheet {
        return Some(EvalOperand::ExternalReference(
          crate::code::external_reference_from_range(
            program,
            book,
            sheet,
            reference.start,
            reference.end,
            reference.flags,
          )?,
        ));
      }
      Some(EvalOperand::Reference(
        crate::code::qualified_range_from_points(
          evaluator.current_sheet,
          program,
          reference.start,
          reference.end,
          reference.flags,
        )?,
      ))
    }
    FormulaReference::Named(reference) => Some(EvalOperand::Name(crate::code::scoped_name_cow(
      program,
      borrowed_source,
      span,
      &reference.scope,
      reference.name,
    )?)),
    FormulaReference::Structured(reference) => Some(EvalOperand::Name(Cow::Owned(
      crate::code::structured_reference_text(program, reference)?,
    ))),
    FormulaReference::ExternalName(reference) => {
      Some(EvalOperand::ExternalReference(ExternalReferenceId {
        book: Some(Cow::Owned(program.symbols.get(reference.book)?.to_string())),
        sheet: match reference.sheet {
          Some(sheet) => Some(Cow::Owned(crate::code::sheet_name_text(program, sheet)?)),
          None => None,
        },
        name: Some(Cow::Owned(program.symbols.get(reference.name)?.to_string())),
      }))
    }
    FormulaReference::Deleted(_) => Some(EvalOperand::Value(FormulaValue::Error(
      FormulaErrorValue::Ref,
    ))),
  }
}

fn evaluate_control_call<'doc>(
  control: FormulaControlOp,
  args: EvalArgs<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<EvalOperand<'doc>> {
  let value = match control {
    FormulaControlOp::IfJump => return evaluate_if_operand(args, evaluator),
    FormulaControlOp::IfErrorJump => evaluate_if_error_control(args, evaluator, false),
    FormulaControlOp::IfNaJump => evaluate_if_error_control(args, evaluator, true),
    FormulaControlOp::ChooseJump => evaluate_choose_control(args, evaluator),
    FormulaControlOp::IfsJump => evaluate_ifs_control(args, evaluator),
    FormulaControlOp::SwitchJump => evaluate_switch_control(args, evaluator),
    FormulaControlOp::LetBind => return evaluate_let_control(args, evaluator),
  }?;
  Some(EvalOperand::Value(value))
}

fn evaluate_if_operand<'doc>(
  args: EvalArgs<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<EvalOperand<'doc>> {
  let condition = evaluate_arg_direct(args.get(0)?, evaluator)?;
  let excel = matches!(
    evaluator.grammar,
    FormulaGrammar::ExcelA1 | FormulaGrammar::ExcelR1C1
  );
  // Legacy Excel intersects a range in a scalar condition, but keeps a
  // computed array such as FREQUENCY(...) > 0 elementwise. Evaluate each
  // branch in its original context so scalar range expressions still
  // intersect as they would without the array condition.
  let array_condition = match &condition {
    FormulaValue::Matrix(rows) if excel => rows.len() != 1 || rows[0].len() != 1,
    FormulaValue::Reference(reference) if excel => {
      evaluator.array_context
        && (reference.range.start != reference.range.end || reference.end_sheet_name.is_some())
    }
    FormulaValue::Reference(_) | FormulaValue::RefList(_) | FormulaValue::Matrix(_) => {
      evaluator.array_context
    }
    _ => false,
  };
  if array_condition {
    let branch = |index, default| match args.get(index) {
      Some(arg) => evaluate_arg_direct(arg, evaluator),
      None => Some(FormulaValue::Boolean(default)),
    };
    return evaluator
      .map_if_values(condition, branch(1, true)?, branch(2, false)?)
      .map(EvalOperand::Value);
  }
  if let FormulaValue::Error(error) = evaluator.first_value(&condition) {
    return Some(EvalOperand::Value(FormulaValue::Error(error)));
  }
  let test = evaluator.truthy(&condition);
  let selected = if test { 1 } else { 2 };
  match args.get(selected) {
    // A scalar Excel IF can return a lambda for the caller to invoke.
    Some(arg) if excel => super::lambda::evaluate_argument(arg, evaluator),
    Some(arg) => evaluate_arg_direct(arg, evaluator).map(EvalOperand::Value),
    None => Some(EvalOperand::Value(FormulaValue::Boolean(test))),
  }
}

fn evaluate_if_error_control<'doc>(
  args: EvalArgs<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
  na_only: bool,
) -> Option<FormulaValue<'doc>> {
  if args.len() != 2 {
    return Some(FormulaValue::Error(FormulaErrorValue::Value));
  }
  let value_arg = args.get(0)?;
  if is_missing_arg(value_arg) {
    return Some(FormulaValue::Error(FormulaErrorValue::Parameter));
  }
  // None denotes an unsupported evaluation, not an Excel error value.
  // IFERROR must not turn an unimplemented function into a computed fallback.
  let value = evaluate_arg_direct(value_arg, evaluator)?;
  if evaluator.array_context
    && matches!(
      value,
      FormulaValue::Reference(_) | FormulaValue::RefList(_) | FormulaValue::Matrix(_)
    )
  {
    let fallback = evaluate_arg_direct(args.get(1)?, evaluator)?;
    return evaluator.map_if_error_values(value, fallback, na_only);
  }
  let value = evaluator.scalar_value(value);
  if value_error_matches(&value, na_only) {
    evaluate_arg_direct(args.get(1)?, evaluator)
  } else {
    Some(value)
  }
}

fn evaluate_choose_control<'doc>(
  args: EvalArgs<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<FormulaValue<'doc>> {
  let index_value = evaluator.scalar_binary_operand(evaluate_arg_direct(args.get(0)?, evaluator)?);
  if let FormulaValue::Error(error) = index_value {
    return Some(FormulaValue::Error(error));
  }
  let Some(index_value) = evaluator.number(&index_value) else {
    return Some(FormulaValue::Error(FormulaErrorValue::Value));
  };
  let index_value = index_value.floor();
  if !index_value.is_finite() || index_value < 1.0 || index_value > usize::MAX as f64 {
    return Some(FormulaValue::Error(FormulaErrorValue::Value));
  }
  let index = index_value as usize;
  if index == 0 || index >= args.len() {
    return Some(FormulaValue::Error(FormulaErrorValue::Value));
  }
  let selected = args.get(index)?;
  if is_missing_arg(selected) {
    Some(FormulaValue::Blank)
  } else {
    evaluate_arg_direct(selected, evaluator)
  }
}

fn evaluate_ifs_control<'doc>(
  args: EvalArgs<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<FormulaValue<'doc>> {
  if args.len() < 2 || !args.len().is_multiple_of(2) {
    return None;
  }
  let mut index = 0;
  while index < args.len() {
    let condition = evaluate_arg_direct(args.get(index)?, evaluator)?;
    if let FormulaValue::Error(error) = condition {
      return Some(FormulaValue::Error(error));
    }
    if evaluator.truthy(&condition) {
      return evaluate_arg_direct(args.get(index + 1)?, evaluator);
    }
    index += 2;
  }
  Some(FormulaValue::Error(FormulaErrorValue::NA))
}

fn evaluate_switch_control<'doc>(
  args: EvalArgs<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<FormulaValue<'doc>> {
  if args.len() < 3 {
    return None;
  }
  let selector = evaluator.scalar_value(evaluate_arg_direct(args.get(0)?, evaluator)?);
  if let FormulaValue::Error(error) = &selector {
    return Some(FormulaValue::Error(*error));
  }
  let pairs_len = if args.len().is_multiple_of(2) {
    args.len() - 2
  } else {
    args.len() - 1
  };
  let mut index = 1;
  while index <= pairs_len {
    let candidate = evaluator.scalar_value(evaluate_arg_direct(args.get(index)?, evaluator)?);
    if let FormulaValue::Error(error) = &candidate {
      return Some(FormulaValue::Error(*error));
    }
    let matches = match (&selector, &candidate) {
      (FormulaValue::String(left), FormulaValue::String(right)) => left.eq_ignore_ascii_case(right),
      (FormulaValue::Boolean(_), FormulaValue::Number(_))
      | (FormulaValue::Number(_), FormulaValue::Boolean(_)) => evaluator
        .number(&selector)
        .zip(evaluator.number(&candidate))
        .is_some_and(|(left, right)| left == right),
      _ => evaluator.compare(&selector, &candidate, FormulaOperator::Equal),
    };
    if matches {
      return Some(evaluator.scalar_value(evaluate_arg_direct(args.get(index + 1)?, evaluator)?));
    }
    index += 2;
  }
  if args.len().is_multiple_of(2) {
    Some(evaluator.scalar_value(evaluate_arg_direct(args.get(args.len() - 1)?, evaluator)?))
  } else {
    Some(FormulaValue::Error(FormulaErrorValue::NA))
  }
}

fn evaluate_let_control<'doc>(
  args: EvalArgs<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<EvalOperand<'doc>> {
  if args.len() < 3 || args.len().is_multiple_of(2) {
    return Some(EvalOperand::Value(FormulaValue::Error(
      FormulaErrorValue::Value,
    )));
  }
  let mut local_evaluator = evaluator.clone();
  let mut local_names = BTreeMap::new();
  let mut index = 0;
  while index + 2 < args.len() {
    let name = let_binding_name_from_arg(args.get(index)?)?;
    if name.is_empty() || local_names.insert(name.clone(), ()).is_some() {
      return Some(EvalOperand::Value(FormulaValue::Error(
        FormulaErrorValue::Value,
      )));
    }
    let value = super::lambda::evaluate_argument(args.get(index + 1)?, &local_evaluator)?;
    local_evaluator.locals.insert(name, value);
    index += 2;
  }
  super::lambda::evaluate_argument(args.get(args.len() - 1)?, &local_evaluator)
}

fn is_missing_arg(arg: EvalArg<'_, '_>) -> bool {
  matches!(
    arg.program.node(arg.id).map(|node| &node.kind),
    Some(FormulaNodeKind::Blank | FormulaNodeKind::MissingArgument)
  )
}

fn value_error_matches(value: &FormulaValue<'_>, na_only: bool) -> bool {
  matches!(
    value,
    FormulaValue::Error(error) if !na_only || *error == FormulaErrorValue::NA
  )
}

fn let_binding_name_from_arg(arg: EvalArg<'_, '_>) -> Option<String> {
  let node = arg.program.node(arg.id)?;
  let FormulaNodeKind::Reference(FormulaReference::Named(reference)) = &node.kind else {
    return None;
  };
  let name = arg.program.symbols.get(reference.name)?;
  Some(name.trim_start_matches("_xlpm.").to_ascii_uppercase())
}

fn evaluate_reference_binary<'doc>(
  evaluator: &FormulaEvaluator<'_, 'doc>,
  op: FormulaOperator,
  left: EvalOperand<'doc>,
  right: EvalOperand<'doc>,
) -> Option<FormulaValue<'doc>> {
  match op {
    FormulaOperator::Intersection => {
      let left_ranges = reference_ranges_from_operand(evaluator, left)?;
      let right_ranges = reference_ranges_from_operand(evaluator, right)?;
      evaluator.evaluate_intersection_ranges(left_ranges, right_ranges)
    }
    FormulaOperator::Range => {
      let left_ranges = reference_ranges_from_operand(evaluator, left)?;
      let right_ranges = reference_ranges_from_operand(evaluator, right)?;
      let ranges = evaluator.range_reference_ranges_from_ranges(left_ranges, right_ranges);
      evaluator.evaluate_range_ranges(ranges)
    }
    FormulaOperator::Union => {
      let left = left.into_value(evaluator)?;
      let right_evaluator = evaluator.with_current_value(left.clone());
      let right = right.into_value(&right_evaluator)?;
      let left_ranges = evaluator.reference_ranges_from_value(&left);
      let right_ranges = evaluator.reference_ranges_from_value(&right);
      evaluator
        .evaluate_union_ranges(left_ranges, right_ranges)
        .or_else(|| evaluator.evaluate_binary_values(op, left, right))
    }
    _ => None,
  }
}

fn reference_ranges_from_operand<'doc>(
  evaluator: &FormulaEvaluator<'_, 'doc>,
  operand: EvalOperand<'doc>,
) -> Option<Vec<QualifiedRange<'doc>>> {
  match operand {
    EvalOperand::Reference(reference) => Some(vec![reference]),
    EvalOperand::Value(value) => Some(evaluator.reference_ranges_from_value(&value)),
    EvalOperand::ExternalReference(_)
    | EvalOperand::Name(_)
    | EvalOperand::Lambda(_)
    | EvalOperand::Builtin(_)
    | EvalOperand::Omitted => {
      let value = operand.into_value(evaluator)?;
      Some(evaluator.reference_ranges_from_value(&value))
    }
  }
}
