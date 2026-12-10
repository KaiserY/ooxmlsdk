use std::collections::HashMap;
use std::sync::Arc;

use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;

use super::styles::StylesCatalog;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MdxNumberFormat {
  Builtin(u32),
  Code(Arc<str>),
}

impl MdxNumberFormat {
  pub(crate) fn code<'a>(&'a self, styles: &'a StylesCatalog) -> Option<&'a str> {
    match self {
      Self::Builtin(id) => styles.number_format_code(*id),
      Self::Code(code) => Some(code),
    }
  }
}

pub(super) fn mdx_number_formats(metadata: &x::Metadata) -> HashMap<u32, MdxNumberFormat> {
  let (Some(types), Some(mdx), Some(values)) = (
    &metadata.metadata_types,
    &metadata.mdx_metadata,
    &metadata.value_metadata,
  ) else {
    return HashMap::new();
  };
  let Some(type_index) = types
    .metadata_type
    .iter()
    .position(|kind| kind.name.as_str() == "XLMDX")
    .map(|index| index + 1)
  else {
    return HashMap::new();
  };
  let mut currencies = HashMap::new();
  let formats = mdx
    .mdx
    .iter()
    .map(|record| {
      let Some(x::MdxChoice::MdxTuple(tuple)) = &record.mdx_choice else {
        return None;
      };
      if let Some(index) = tuple.formatting_string_index {
        let string = metadata
          .metadata_strings
          .as_ref()?
          .character_value
          .get(index as usize)?;
        return Some(MdxNumberFormat::Code(Arc::from(string.val.as_str())));
      }
      if let Some(index) = tuple.format_index {
        // MS-OI29500 §2.1.735 limits this built-in index to 58.
        return (index <= 58).then_some(MdxNumberFormat::Builtin(index));
      }
      let culture = tuple.culture_currency.as_deref()?;
      currencies
        .entry(culture)
        .or_insert_with(|| currency_number_format(culture).map(Arc::from))
        .clone()
        .map(MdxNumberFormat::Code)
    })
    .collect::<Vec<_>>();
  // Worksheet vm and metadata record types use one-based indexes. The
  // record value selects a zero-based entry in the MDX metadata collection.
  values
    .metadata_block
    .iter()
    .enumerate()
    .filter_map(|(index, block)| {
      let format = block
        .metadata_record
        .iter()
        .filter(|record| record.type_index as usize == type_index)
        .find_map(|record| formats.get(record.val as usize)?.clone())?;
      Some((u32::try_from(index + 1).ok()?, format))
    })
    .collect()
}

fn currency_number_format(culture: &str) -> Option<&'static str> {
  include_str!("mdx_currency_formats.tsv")
    .lines()
    .find_map(|line| {
      let (format, cultures) = line.split_once('\t')?;
      cultures
        .split_ascii_whitespace()
        .any(|name| name.eq_ignore_ascii_case(culture))
        .then_some(format)
    })
}
