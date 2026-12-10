use super::*;
use crate::cube::{LocalCube, Member};

pub(super) enum CubeFunction {
  Member,
  Value,
}

impl CubeFunction {
  pub(super) fn from_name(name: &str) -> Option<Self> {
    if name.eq_ignore_ascii_case("CUBEMEMBER") {
      Some(Self::Member)
    } else if name.eq_ignore_ascii_case("CUBEVALUE") {
      Some(Self::Value)
    } else {
      None
    }
  }

  pub(super) fn evaluate<'doc>(
    self,
    cube: &LocalCube,
    args: EvalArgs<'_, 'doc>,
    evaluator: &FormulaEvaluator<'_, 'doc>,
  ) -> Option<FormulaValue<'doc>> {
    if evaluator.call_depth >= 64 {
      return None;
    }
    let connection = read_text(args.get(0)?, evaluator)?;
    if !cube.has_connection(&connection) {
      return None;
    }
    match self {
      Self::Member => {
        let member = member_from_args(args, evaluator)?;
        let default_caption = cube.caption(&member)?;
        let caption = if let Some(arg) = args.get(2) {
          read_text(arg, evaluator)?
        } else {
          Cow::Owned(default_caption.to_owned())
        };
        Some(FormulaValue::String(caption))
      }
      Self::Value => {
        let members = (1..args.len())
          .map(|index| cube_value_member(args.get(index)?, evaluator, &connection))
          .collect::<Option<Vec<_>>>()?;
        Some(match cube.sum(&members)? {
          Some(total) => FormulaValue::Number(total),
          None => FormulaValue::String(Cow::Borrowed("")),
        })
      }
    }
  }
}

fn read_text<'doc>(
  arg: EvalArg<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<Cow<'doc, str>> {
  match evaluator.scalar_value(evaluate_arg_direct(arg, evaluator)?) {
    FormulaValue::String(text) => Some(text),
    _ => None,
  }
}

fn member_from_args<'doc>(
  args: EvalArgs<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
) -> Option<Member> {
  if !(2..=3).contains(&args.len()) {
    return None;
  }
  Member::parse(&read_text(args.get(1)?, evaluator)?)
}

fn member_call_args<'program, 'doc>(
  arg: EvalArg<'program, 'doc>,
) -> Option<EvalArgs<'program, 'doc>> {
  let node = arg.program.node(arg.id)?;
  let FormulaNodeKind::Function { name, args } = node.kind else {
    return None;
  };
  let name = crate::code::function_name_cow(arg.program, arg.borrowed_source, node.span, name)?;
  if !matches!(CubeFunction::from_name(&name), Some(CubeFunction::Member)) {
    return None;
  }
  Some(EvalArgs::new(
    arg.program,
    arg.program.args(args)?,
    arg.borrowed_source,
  ))
}

fn cube_value_member<'doc>(
  arg: EvalArg<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
  connection: &str,
) -> Option<Member> {
  if let Some(args) = member_call_args(arg) {
    return member_on_connection(args, evaluator, connection);
  }
  let value = evaluate_arg_direct(arg, evaluator)?;
  if let FormulaValue::Reference(reference) = &value
    && reference.range.start == reference.range.end
    && evaluator.reference_sheet_count(reference) == 1
  {
    let cell = reference.range.start;
    let sheet = evaluator.range_sheet(reference);
    if let Some(formula) = evaluator.book.formulas.get(&(sheet, cell)) {
      let parsed = parse_formula(
        sheet,
        Cow::Borrowed(formula.text.as_ref()),
        evaluator.grammar,
      );
      if let Some(program) = parsed.program.as_ref()
        && let Some(id) = program.root
        && let Some(args) = member_call_args(EvalArg {
          program,
          id,
          borrowed_source: None,
        })
      {
        // Cube functions consume the original MDX member from a reference,
        // even when CUBEMEMBER supplies a different display caption.
        let mut origin = evaluator.with_current_sheet(sheet);
        origin.current_cell = Some(cell);
        origin.call_depth += 1;
        return member_on_connection(args, &origin, connection);
      }
    }
  }
  match evaluator.scalar_value(value) {
    FormulaValue::String(text) => Member::parse(&text),
    _ => None,
  }
}

fn member_on_connection<'doc>(
  args: EvalArgs<'_, 'doc>,
  evaluator: &FormulaEvaluator<'_, 'doc>,
  connection: &str,
) -> Option<Member> {
  if read_text(args.get(0)?, evaluator)?.eq_ignore_ascii_case(connection) {
    member_from_args(args, evaluator)
  } else {
    None
  }
}
