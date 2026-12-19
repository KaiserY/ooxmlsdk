//! Map BIFF rules and their future records onto the shared worksheet
//! conditions. CFEx can extend a CF or add a separate CF12 to its CondFmt.
use std::collections::HashMap;

use olecfsdk::xls::{
  self, BiffRecordData as Record, Cf12ConditionData, CfExTemplateParams, CfFilterFlags,
  CfMultistateFlags, ConditionalFormatting12Record, XlsSheetRef,
};
use ooxmlsdk::schemas::x14::DataBarDirectionValues;
use x::{ConditionalFormatValues as Type, ConditionalFormattingOperatorValues as Operator};

use super::{CellRange, StylesCatalog, address, x};
use crate::xlsx::sheet_conditions::{
  ColorScaleModel, ColorScalePointModel, ConditionalFormatModel,
  ConditionalFormatRuleModel as Rule, DataBarModel, IconSetModel, IconSetThresholdModel,
  IconSetThresholdType, IconSetType,
};

pub(super) fn read(
  sheet: XlsSheetRef<'_>,
  styles: &mut StylesCatalog,
) -> Vec<ConditionalFormatModel> {
  // MS-XLS CFEx uses CondFmt.nID and a zero-based ordinal, even when
  // extensions follow the complete run of groups.
  let mut extensions = HashMap::new();
  let mut extra = HashMap::<_, Vec<_>>::new();
  let mut records = sheet.direct_records().peekable();
  while let Some(record) = records.next() {
    if let Record::ConditionalFormattingExtension(ext) = &record.data {
      if let Some(rule) = &ext.content {
        extensions.insert((ext.group_id, rule.rule_index), rule);
      } else if ext.is_cf12 == 1
        && let Some(Record::ConditionalFormatting12(rule)) = records.peek().map(|r| &r.data)
      {
        extra.entry(ext.group_id).or_default().push(rule.as_ref());
      }
    }
  }

  let mut formats = Vec::new();
  let mut records = sheet.direct_records().peekable();
  let mut priority = 0;
  while let Some(record) = records.next() {
    let (group, modern) = match &record.data {
      Record::ConditionalFormattingGroup(group) => (group, false),
      Record::ConditionalFormattingGroup12(record) => (&record.group, true),
      _ => continue,
    };
    let id = group.flags_and_id >> 1;
    let mut rules = Vec::new();
    for ordinal in 0..group.rule_count {
      let rule = match records.peek().map(|r| &r.data) {
        Some(Record::ConditionalFormatting(rule)) if !modern => {
          priority += 1;
          let extension = extensions.get(&(id, ordinal)).copied();
          base_rule(rule, group.bounds, extension, priority, styles)
        }
        Some(Record::ConditionalFormatting12(rule)) if modern => {
          modern_rule(rule, group.bounds, styles)
        }
        _ => break,
      };
      records.next();
      rules.extend(rule);
    }
    if !modern && let Some(added) = extra.remove(&id) {
      rules.extend(
        added
          .into_iter()
          .filter_map(|rule| modern_rule(rule, group.bounds, styles)),
      );
    }
    if !rules.is_empty() {
      formats.push(ConditionalFormatModel {
        ranges: group
          .ranges
          .iter()
          .map(|range| {
            CellRange::new(
              address(range.first_row, range.first_column),
              address(range.last_row, range.last_column),
            )
          })
          .collect(),
        pivot: false,
        rules,
        has_extensions: false,
      });
    }
  }
  formats
}

fn base_rule(
  rule: &xls::ConditionalFormattingRecord,
  origin: xls::CellRange,
  ext: Option<&xls::CfExNonCf12>,
  priority: i32,
  styles: &mut StylesCatalog,
) -> Option<Rule> {
  if ext.is_some_and(|ex| ex.flags & 1 == 0) {
    return None;
  }
  let mut model = ext
    .and_then(|ex| {
      template(
        ex.template_id.into(),
        &ex.template_parameters,
        &rule.formula1,
      )
    })
    .or_else(|| {
      comparison(
        rule.condition_type,
        ext.map_or(rule.comparison_operator, |ex| ex.comparison_operator),
        origin,
        &rule.formula1,
        &rule.formula2,
      )
    })?;
  model.priority = ext.map_or(priority, |ex| i32::from(ex.priority));
  model.stop_if_true = ext.is_none_or(|ex| ex.flags & 2 != 0);
  model.format_id =
    styles.push_binary_differential(Some(&rule.format), ext.and_then(|ex| ex.format.as_ref()));
  Some(model)
}

fn modern_rule(
  rule: &ConditionalFormatting12Record,
  origin: xls::CellRange,
  styles: &mut StylesCatalog,
) -> Option<Rule> {
  let mut model = match &rule.condition_data {
    Cf12ConditionData::None => rule
      .template_parameters
      .as_ref()
      .and_then(|params| template(rule.template_id, params, &rule.formula1))
      .or_else(|| {
        comparison(
          rule.condition_type,
          rule.comparison_operator,
          origin,
          &rule.formula1,
          &rule.formula2,
        )
      })?,
    Cf12ConditionData::Filter(filter) => top(filter.flags, filter.parameter),
    Cf12ConditionData::Multistate(icons) => Rule {
      rule_type: Type::IconSet,
      icon_set: Some(icon_set(icons, origin)?),
      ..Default::default()
    },
    Cf12ConditionData::Gradient(scale) => Rule {
      rule_type: Type::ColorScale,
      color_scale: Some(color_scale(scale, origin)?),
      ..Default::default()
    },
    Cf12ConditionData::DataBar(bar) => Rule {
      rule_type: Type::DataBar,
      data_bar: Some(DataBarModel {
        min_length: Some(bar.minimum_percent.into()),
        max_length: Some(bar.maximum_percent.into()),
        show_value: Some(!bar.flags.contains(xls::CfDataBarFlags::HIDE_VALUE)),
        thresholds: vec![
          threshold(&bar.minimum, origin)?,
          threshold(&bar.maximum, origin)?,
        ],
        color: color(bar.color)?,
        direction: Some(if bar.flags.contains(xls::CfDataBarFlags::RIGHT_TO_LEFT) {
          DataBarDirectionValues::RightToLeft
        } else {
          DataBarDirectionValues::LeftToRight
        }),
      }),
      ..Default::default()
    },
  };
  model.priority = rule.priority.into();
  model.stop_if_true = rule.option_flags & 2 != 0;
  model.format_id = styles.push_binary_differential(None, Some(&rule.format));
  Some(model)
}

fn comparison(
  kind: u8,
  compare: u8,
  origin: xls::CellRange,
  first: &xls::FormulaTokenStream,
  second: &xls::FormulaTokenStream,
) -> Option<Rule> {
  let (rule_type, operator) = match kind {
    1 => (
      Type::CellIs,
      Some(match compare {
        1 => Operator::Between,
        2 => Operator::NotBetween,
        3 => Operator::Equal,
        4 => Operator::NotEqual,
        5 => Operator::GreaterThan,
        6 => Operator::LessThan,
        7 => Operator::GreaterThanOrEqual,
        8 => Operator::LessThanOrEqual,
        _ => return None,
      }),
    ),
    2 => (Type::Expression, None),
    _ => return None,
  };
  let mut formulas = vec![first.to_a1(origin.first_row, origin.first_column)?];
  if matches!(operator, Some(Operator::Between | Operator::NotBetween)) {
    formulas.push(second.to_a1(origin.first_row, origin.first_column)?);
  }
  Some(Rule {
    rule_type,
    operator,
    formulas,
    ..Default::default()
  })
}

// Excel writes compatibility formulas for older readers. Range statistics
// and ties follow the actual template when it is available.
fn template(
  id: u16,
  params: &CfExTemplateParams,
  formula: &xls::FormulaTokenStream,
) -> Option<Rule> {
  let rule_type = match (id, params) {
    (
      5,
      CfExTemplateParams::Filter {
        flags, parameter, ..
      },
    ) => return Some(top(CfFilterFlags::from_bits_retain(*flags), *parameter)),
    (7, _) => Type::UniqueValues,
    (
      8,
      CfExTemplateParams::Text {
        comparison_type, ..
      },
    ) => {
      let rule_type = match comparison_type {
        0 => Type::ContainsText,
        1 => Type::NotContainsText,
        2 => Type::BeginsWith,
        3 => Type::EndsWith,
        _ => return None,
      };
      // CFEx stores the operator. The operand is the text literal in
      // the companion SEARCH, LEFT or RIGHT expression.
      let text = formula.tokens.iter().find_map(|token| match &token.data {
        xls::FormulaTokenData::String { characters, .. } => Some(super::binary_text(characters)),
        _ => None,
      })?;
      return Some(Rule {
        rule_type,
        text: Some(text),
        ..Default::default()
      });
    }
    (9, _) => Type::ContainsBlanks,
    (10, _) => Type::NotContainsBlanks,
    (11, _) => Type::ContainsErrors,
    (12, _) => Type::NotContainsErrors,
    (27, _) => Type::DuplicateValues,
    (25 | 26 | 29 | 30, CfExTemplateParams::Averages { parameter, .. }) => {
      return Some(Rule {
        rule_type: Type::AboveAverage,
        above_average: matches!(id, 25 | 29),
        equal_average: matches!(id, 29 | 30),
        std_dev: Some((*parameter).into()),
        ..Default::default()
      });
    }
    _ => return None,
  };
  Some(Rule {
    rule_type,
    ..Default::default()
  })
}

fn top(flags: CfFilterFlags, rank: u16) -> Rule {
  Rule {
    rule_type: Type::Top10,
    rank: Some(rank.into()),
    bottom: !flags.contains(CfFilterFlags::TOP),
    percent: flags.contains(CfFilterFlags::PERCENT),
    ..Default::default()
  }
}

fn threshold(point: &xls::CfVo, origin: xls::CellRange) -> Option<IconSetThresholdModel> {
  use IconSetThresholdType as Kind;
  let threshold_type = match point.value_type {
    1 => Kind::Number,
    2 => Kind::Minimum,
    3 => Kind::Maximum,
    4 => Kind::Percent,
    5 => Kind::Percentile,
    7 => Kind::Formula,
    _ => return None,
  };
  let value = match point.value_bits {
    Some(value) => Some(f64::from_bits(value).to_string()),
    None if matches!(threshold_type, Kind::Minimum | Kind::Maximum) => None,
    None => Some(point.formula.to_a1(origin.first_row, origin.first_column)?),
  };
  Some(IconSetThresholdModel {
    threshold_type,
    value,
    greater_than_or_equal: true,
  })
}

fn icon_set(icons: &xls::CfMultistate, origin: xls::CellRange) -> Option<IconSetModel> {
  use IconSetType::*;
  // MS-XLS CFMultistate.iIconSet, in Excel's wire order.
  const SETS: [IconSetType; 17] = [
    ThreeArrows,
    ThreeArrowsGray,
    ThreeFlags,
    ThreeTrafficLights1,
    ThreeTrafficLights2,
    ThreeSigns,
    ThreeSymbols,
    ThreeSymbols2,
    FourArrows,
    FourArrowsGray,
    FourRedToBlack,
    FourRating,
    FourTrafficLights,
    FiveArrows,
    FiveArrowsGray,
    FiveRating,
    FiveQuarters,
  ];
  let icon_set = *SETS.get(usize::from(icons.icon_set))?;
  if icons.states.len() != icon_set.icon_count() {
    return None;
  }
  let thresholds = icons
    .states
    .iter()
    .map(|item| {
      Some(IconSetThresholdModel {
        greater_than_or_equal: item.equal != 0,
        ..threshold(&item.value, origin)?
      })
    })
    .collect::<Option<_>>()?;
  Some(IconSetModel {
    icon_set,
    show_value: !icons.flags.contains(CfMultistateFlags::ICON_ONLY),
    reverse: icons.flags.contains(CfMultistateFlags::REVERSE),
    thresholds,
    custom_icons: None,
  })
}

fn color_scale(scale: &xls::CfGradient, origin: xls::CellRange) -> Option<ColorScaleModel> {
  if scale.gradient.len() != scale.interpolation.len() {
    return None;
  }
  let points = scale
    .interpolation
    .iter()
    .zip(&scale.gradient)
    .map(|(stop, shade)| {
      let value = threshold(&stop.value, origin)?;
      Some(ColorScalePointModel {
        threshold_type: value.threshold_type,
        value: value.value,
        color: color(shade.color)?,
      })
    })
    .collect::<Option<_>>()?;
  Some(ColorScaleModel { points })
}

fn color(source: xls::CfColor) -> Option<x::Color> {
  let mut target = x::Color {
    tint: Some(f64::from_bits(source.tint_bits)),
    ..Default::default()
  };
  match source.color_type {
    1 => target.indexed = Some(source.color_value),
    2 => {
      let [r, g, b, _] = source.color_value.to_le_bytes();
      target.rgb = Some(format!("FF{r:02X}{g:02X}{b:02X}"));
    }
    3 => target.theme = Some(source.color_value),
    _ => return None,
  }
  Some(target)
}
