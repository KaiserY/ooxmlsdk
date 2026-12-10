use super::*;

impl<'a, 'doc> FormulaEvaluator<'a, 'doc> {
  pub(crate) fn evaluate_unary_value(
    &self,
    op: FormulaOperator,
    value: FormulaValue<'doc>,
  ) -> Option<FormulaValue<'doc>> {
    if self.array_context
      && op != FormulaOperator::ImplicitIntersection
      && matches!(
        value,
        FormulaValue::Reference(_) | FormulaValue::RefList(_) | FormulaValue::Matrix(_)
      )
    {
      return self.map_unary_values(value, |evaluator, value| {
        evaluator.evaluate_unary_value(op, value.clone())
      });
    }
    if let FormulaValue::Error(error) = value {
      return Some(FormulaValue::Error(error));
    }
    if matches!(value, FormulaValue::Reference(_) | FormulaValue::RefList(_)) {
      return self.evaluate_unary_reference_value(op, value);
    }
    match op {
      FormulaOperator::ImplicitIntersection => Some(self.implicit_intersection_scalar_value(value)),
      FormulaOperator::UnaryPlus => Some(FormulaValue::Number(self.number(&value)?)),
      FormulaOperator::UnaryMinus => match value {
        FormulaValue::String(_) => self
          .number(&value)
          .map(|number| FormulaValue::Number(-number))
          .or(Some(FormulaValue::Error(FormulaErrorValue::Value))),
        value => Some(FormulaValue::Number(-self.number(&value)?)),
      },
      FormulaOperator::Percent => Some(FormulaValue::Number(self.number(&value)? / 100.0)),
      _ => None,
    }
  }

  fn evaluate_unary_reference_value(
    &self,
    op: FormulaOperator,
    value: FormulaValue<'doc>,
  ) -> Option<FormulaValue<'doc>> {
    let value = match value {
      FormulaValue::Reference(reference) => match self.implicit_intersection_value(&reference) {
        Some(value) => value,
        None if matches!(op, FormulaOperator::UnaryPlus) => FormulaValue::Reference(reference),
        None => FormulaValue::Error(FormulaErrorValue::Value),
      },
      FormulaValue::RefList(ranges) if ranges.len() == 1 => {
        match self.implicit_intersection_value(&ranges[0]) {
          Some(value) => value,
          None if matches!(op, FormulaOperator::UnaryPlus) => FormulaValue::RefList(ranges),
          None => FormulaValue::Error(FormulaErrorValue::Value),
        }
      }
      FormulaValue::RefList(_) => FormulaValue::Error(FormulaErrorValue::Value),
      value => value,
    };
    match op {
      FormulaOperator::ImplicitIntersection => Some(value),
      FormulaOperator::UnaryPlus => match value {
        FormulaValue::Error(error) => Some(FormulaValue::Error(error)),
        FormulaValue::Reference(_) | FormulaValue::RefList(_) => Some(value),
        FormulaValue::Blank => Some(FormulaValue::Number(0.0)),
        FormulaValue::Number(_) | FormulaValue::String(_) => Some(value),
        FormulaValue::Boolean(_) => Some(FormulaValue::Number(self.number(&value)?)),
        _ => None,
      },
      FormulaOperator::UnaryMinus => match value {
        FormulaValue::Error(error) => Some(FormulaValue::Error(error)),
        FormulaValue::String(_) => self
          .number(&value)
          .map(|number| FormulaValue::Number(-number))
          .or(Some(FormulaValue::Error(FormulaErrorValue::Value))),
        value => Some(FormulaValue::Number(-self.number(&value)?)),
      },
      FormulaOperator::Percent => Some(FormulaValue::Number(self.number(&value)? / 100.0)),
      _ => None,
    }
  }

  fn implicit_intersection_scalar_value(&self, value: FormulaValue<'doc>) -> FormulaValue<'doc> {
    match value {
      FormulaValue::Matrix(rows) => rows
        .first()
        .and_then(|row| row.first())
        .cloned()
        .unwrap_or(FormulaValue::Blank),
      value => value,
    }
  }

  pub(crate) fn evaluate_binary_values(
    &self,
    op: FormulaOperator,
    left: FormulaValue<'doc>,
    right: FormulaValue<'doc>,
  ) -> Option<FormulaValue<'doc>> {
    if self.grammar.is_excel()
      && matches!(
        op,
        FormulaOperator::Add
          | FormulaOperator::Subtract
          | FormulaOperator::Multiply
          | FormulaOperator::Divide
          | FormulaOperator::Power
      )
    {
      return self.evaluate_excel_arithmetic(op, left, right);
    }
    if let Some(error) = propagate_binary_error(&left, &right) {
      return Some(FormulaValue::Error(error));
    }
    if op == FormulaOperator::Union {
      let left_ranges = self.reference_ranges_from_value(&left);
      let right_ranges = self.reference_ranges_from_value(&right);
      if let Some(value) = self.evaluate_union_ranges(left_ranges, right_ranges) {
        return Some(value);
      }
    }
    let (left, right) = self.binary_operands(left, right);
    if let Some(error) = propagate_binary_error(&left, &right) {
      return Some(FormulaValue::Error(error));
    }
    match op {
      FormulaOperator::Add => self.numeric_binary(left, right, approx_add),
      FormulaOperator::Subtract => self.numeric_binary(left, right, formula_subtract),
      FormulaOperator::Multiply => self.numeric_binary(left, right, |a, b| a * b),
      FormulaOperator::Divide => {
        if arithmetic_has_array_operand(&left, &right) {
          self.map_binary_values(left, right, |evaluator, left, right| {
            Some(evaluator.calc_divide(left, right))
          })
        } else {
          Some(self.calc_divide(&left, &right))
        }
      }
      FormulaOperator::Power => self.numeric_binary(left, right, formula_power),
      FormulaOperator::Concat => {
        if self.array_context && (is_matrix_argument(&left) || is_matrix_argument(&right)) {
          return self.map_binary_values(left, right, |evaluator, left, right| {
            Some(FormulaValue::String(Cow::Owned(format!(
              "{}{}",
              evaluator.text(left),
              evaluator.text(right)
            ))))
          });
        }
        Some(FormulaValue::String(Cow::Owned(format!(
          "{}{}",
          self.text(&left),
          self.text(&right)
        ))))
      }
      FormulaOperator::Union => {
        let mut rows = self.matrix_values(&left);
        rows.extend(self.matrix_values(&right));
        Some(FormulaValue::Matrix(rows))
      }
      FormulaOperator::Equal
      | FormulaOperator::NotEqual
      | FormulaOperator::Less
      | FormulaOperator::LessOrEqual
      | FormulaOperator::Greater
      | FormulaOperator::GreaterOrEqual => {
        let left_is_matrix_compare = matches!(left, FormulaValue::Matrix(_))
          || matches!(
            &left,
            FormulaValue::Reference(reference) if reference.range.cell_count_hint() != 1
          )
          || matches!(left, FormulaValue::RefList(_));
        let right_is_matrix_compare = matches!(right, FormulaValue::Matrix(_))
          || matches!(
            &right,
            FormulaValue::Reference(reference) if reference.range.cell_count_hint() != 1
          )
          || matches!(right, FormulaValue::RefList(_));
        if left_is_matrix_compare || right_is_matrix_compare {
          return self.map_binary_values(left, right, |evaluator, left, right| {
            Some(FormulaValue::Boolean(evaluator.compare(left, right, op)))
          });
        }
        let left = self.scalar_value(left);
        let right = self.scalar_value(right);
        Some(FormulaValue::Boolean(self.compare(&left, &right, op)))
      }
      _ => None,
    }
  }

  fn binary_operands(
    &self,
    left: FormulaValue<'doc>,
    right: FormulaValue<'doc>,
  ) -> (FormulaValue<'doc>, FormulaValue<'doc>) {
    if self.array_context {
      (left, right)
    } else {
      (
        self.scalar_binary_operand(left),
        self.scalar_binary_operand(right),
      )
    }
  }

  fn evaluate_excel_arithmetic(
    &self,
    op: FormulaOperator,
    left: FormulaValue<'doc>,
    right: FormulaValue<'doc>,
  ) -> Option<FormulaValue<'doc>> {
    let (left, right) = self.binary_operands(left, right);
    let evaluate = |evaluator: &Self, left: &FormulaValue<'doc>, right: &FormulaValue<'doc>| {
      evaluator
        .excel_arithmetic_value(op, left, right)
        .unwrap_or_else(FormulaValue::Error)
    };
    if arithmetic_has_array_operand(&left, &right) {
      return self.map_binary_operands(left, right, |evaluator, left, right| {
        // An absent array element is padding and takes precedence over coercion.
        Some(match left.zip(right) {
          Some((left, right)) => evaluate(evaluator, left, right),
          None => FormulaValue::Error(FormulaErrorValue::NA),
        })
      });
    }
    Some(evaluate(self, &left, &right))
  }

  fn excel_arithmetic_value(
    &self,
    op: FormulaOperator,
    left: &FormulaValue<'doc>,
    right: &FormulaValue<'doc>,
  ) -> Result<FormulaValue<'doc>, FormulaErrorValue> {
    let number = |value: &FormulaValue<'doc>| match value {
      FormulaValue::Error(error) => Err(*error),
      _ => self.number(value).ok_or(FormulaErrorValue::Value),
    };
    // A failed coercion on the left precedes an error carried by the right.
    let left = number(left)?;
    let right = number(right)?;
    let result = match op {
      FormulaOperator::Add => approx_add(left, right),
      FormulaOperator::Subtract => formula_subtract(left, right),
      FormulaOperator::Multiply => left * right,
      FormulaOperator::Divide if right == 0.0 => return Err(FormulaErrorValue::Div0),
      FormulaOperator::Divide => left / right,
      FormulaOperator::Power if left == 0.0 && right == 0.0 => return Err(FormulaErrorValue::Num),
      FormulaOperator::Power if left == 0.0 && right < 0.0 => return Err(FormulaErrorValue::Div0),
      FormulaOperator::Power => left.powf(right),
      _ => unreachable!("Excel arithmetic operator: {op:?}"),
    };
    Ok(arithmetic_number_result(result))
  }

  fn calc_divide(
    &self,
    left: &FormulaValue<'doc>,
    right: &FormulaValue<'doc>,
  ) -> FormulaValue<'doc> {
    let Some(denominator) = self.number(right) else {
      return FormulaValue::Error(FormulaErrorValue::Value);
    };
    if denominator == 0.0 {
      FormulaValue::Error(FormulaErrorValue::Div0)
    } else if let Some(numerator) = self.number(left) {
      FormulaValue::Number(numerator / denominator)
    } else {
      FormulaValue::Error(FormulaErrorValue::Value)
    }
  }
}

fn formula_power(left: f64, right: f64) -> f64 {
  let result = left.powf(right);
  if result.is_finite() { result } else { f64::NAN }
}
