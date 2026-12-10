use std::collections::BTreeMap;

/// Data available from an embedded workbook cube, independent of its file format.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalCube {
  pub connections: Vec<String>,
  pub tables: BTreeMap<String, LocalCubeTable>,
  pub sums: BTreeMap<String, LocalCubeSum>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalCubeTable {
  pub all_member_caption: String,
  pub columns: BTreeMap<String, LocalCubeColumn>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LocalCubeColumn {
  Text {
    dictionary: Vec<String>,
    rows: Vec<usize>,
  },
  Number(Vec<f64>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct LocalCubeSum {
  pub table: String,
  pub column: String,
}

pub(crate) enum Member {
  Measure(String),
  Attribute {
    table: String,
    column: String,
    key: Option<String>,
  },
}

impl Member {
  pub(crate) fn parse(mut mdx: &str) -> Option<Self> {
    mdx = mdx.trim();
    let table = mdx_identifier(&mut mdx)?;
    mdx = mdx.strip_prefix('.')?;
    let column = mdx_identifier(&mut mdx)?;
    if table.eq_ignore_ascii_case("Measures") && mdx.is_empty() {
      return Some(Self::Measure(column));
    }
    mdx = mdx.strip_prefix('.')?;
    let key = if let Some(rest) = mdx.strip_prefix('&') {
      mdx = rest;
      Some(mdx_identifier(&mut mdx)?)
    } else {
      if !mdx_identifier(&mut mdx)?.eq_ignore_ascii_case("All") {
        return None;
      }
      None
    };
    mdx
      .is_empty()
      .then_some(Self::Attribute { table, column, key })
  }
}

fn mdx_identifier(source: &mut &str) -> Option<String> {
  let mut rest = source.strip_prefix('[')?;
  let mut value = String::new();
  loop {
    let (prefix, suffix) = rest.split_once(']')?;
    value.push_str(prefix);
    if let Some(suffix) = suffix.strip_prefix(']') {
      value.push(']');
      rest = suffix;
    } else {
      *source = suffix;
      return Some(value);
    }
  }
}

impl LocalCube {
  pub(crate) fn has_connection(&self, name: &str) -> bool {
    self
      .connections
      .iter()
      .any(|connection| connection.eq_ignore_ascii_case(name))
  }

  pub(crate) fn caption(&self, member: &Member) -> Option<&str> {
    match member {
      Member::Measure(name) => Some(find_named(&self.sums, name)?.0),
      Member::Attribute { table, column, key } => {
        let table = find_named(&self.tables, table)?.1;
        let column = find_named(&table.columns, column)?.1;
        match (key, column) {
          (None, _) => Some(&table.all_member_caption),
          (Some(key), LocalCubeColumn::Text { dictionary, .. }) => {
            let index = dictionary_index(dictionary, key)?;
            Some(&dictionary[index])
          }
          (Some(_), LocalCubeColumn::Number(_)) => None,
        }
      }
    }
  }

  pub(crate) fn sum(&self, members: &[Member]) -> Option<Option<f64>> {
    let mut measures = members.iter().filter_map(|member| match member {
      Member::Measure(name) => Some(name),
      Member::Attribute { .. } => None,
    });
    let measure = find_named(&self.sums, measures.next()?)?.1;
    if measures.next().is_some() {
      return None;
    }
    let (table_name, table) = find_named(&self.tables, &measure.table)?;
    let LocalCubeColumn::Number(values) = find_named(&table.columns, &measure.column)?.1 else {
      return None;
    };
    let mut filters = Vec::new();
    for member in members {
      let Member::Attribute {
        table: member_table,
        column,
        key,
      } = member
      else {
        continue;
      };
      if !member_table.eq_ignore_ascii_case(table_name) {
        return None;
      }
      let column = find_named(&table.columns, column)?.1;
      let Some(key) = key else {
        continue;
      };
      let LocalCubeColumn::Text { dictionary, rows } = column else {
        return None;
      };
      if rows.len() != values.len() {
        return None;
      }
      filters.push((rows, dictionary_index(dictionary, key)?));
    }
    let mut total = None;
    for (row, number) in values.iter().enumerate() {
      if filters.iter().all(|(rows, index)| rows[row] == *index) {
        total = Some(total.unwrap_or(0.0) + number);
      }
    }
    Some(total)
  }
}

fn find_named<'a, V>(map: &'a BTreeMap<String, V>, name: &str) -> Option<(&'a str, &'a V)> {
  let (key, value) = map
    .get_key_value(name)
    .or_else(|| map.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)))?;
  Some((key, value))
}

fn dictionary_index(dictionary: &[String], key: &str) -> Option<usize> {
  dictionary
    .iter()
    .position(|value| value == key)
    .or_else(|| {
      dictionary
        .iter()
        .position(|value| value.eq_ignore_ascii_case(key))
    })
}
