use ooxmlsdk_formula::LocalCubeColumn;
use roxmltree::Node;

use super::backup::{Backup, FileGroup, Reader, utf16};
use super::{child, field, named_object, property};

const MAX_COLUMN_ROWS: usize = 16_777_216;

pub(super) fn read_column(
  backup: &Backup<'_>,
  group: &FileGroup<'_>,
  column: Node<'_, '_>,
) -> Option<LocalCubeColumn> {
  let stats = named_object(column, "Members", "Member", "ColumnStats")?;
  let rows: usize = property(stats, "RowCount")?.parse().ok()?;
  if rows > MAX_COLUMN_ROWS || property(stats, "HasNulls")? != "false" {
    return None;
  }
  let mut objects = child(column, "DataObjects")?
    .children()
    .filter(|node| node.has_tag_name("DataObject"))
    .filter_map(|node| child(node, "XMObject"));
  let dictionary = objects.next()?;
  let partition = objects.next()?;
  if objects.next().is_some() || partition.attribute("class")? != "XMRawColumnPartitionDataObject" {
    return None;
  }
  let file_name = partition.attribute("name")?;
  let file = group.files.iter().find(|file| file.name == file_name)?;
  let data = backup.read(file)?;
  let segment_count = property(partition, "SegmentCount")?.parse().ok()?;
  let layouts = child(column, "Collections")?
    .children()
    .find(|node| node.has_tag_name("Collection") && field(*node, "Name") == Some("Segments"))?;
  let ids = column_ids(&data, layouts, segment_count, rows)?;

  match dictionary.attribute("class")? {
    "XMValueDataDictionary<XM_Long>" => {
      let base: i64 = property(dictionary, "BaseId")?.parse().ok()?;
      let magnitude: f64 = property(dictionary, "Magnitude")?.parse().ok()?;
      let values = ids
        .into_iter()
        .map(|id| {
          let value = i64::from(id).checked_add(base)? as f64 * magnitude;
          value.is_finite().then_some(value)
        })
        .collect::<Option<Vec<_>>>()?;
      Some(LocalCubeColumn::Number(values))
    }
    "XMHashDataDictionary<XM_String>" => {
      let name = dictionary.attribute("name")?;
      let file = group.files.iter().find(|file| file.name == name)?;
      let flags: u32 = property(dictionary, "DictionaryFlags")?.parse().ok()?;
      if flags & 0x100 != 0 {
        return None;
      }
      let strings = string_dictionary(&backup.read(file)?, flags & 1 != 0)?;
      let last_id: usize = property(dictionary, "LastId")?.parse().ok()?;
      let first_id = last_id.checked_add(1)?.checked_sub(strings.len())?;
      let rows = ids
        .into_iter()
        .map(|id| {
          let index = usize::try_from(id).ok()?.checked_sub(first_id)?;
          (index < strings.len()).then_some(index)
        })
        .collect::<Option<Vec<_>>>()?;
      Some(LocalCubeColumn::Text {
        dictionary: strings,
        rows,
      })
    }
    _ => None,
  }
}

fn column_ids(
  bytes: &[u8],
  layouts: Node<'_, '_>,
  segments: usize,
  rows: usize,
) -> Option<Vec<u32>> {
  let mut reader = Reader(bytes);
  let mut output = Vec::new();
  let mut count = 0;
  for layout in layouts
    .children()
    .filter(|node| node.has_tag_name("XMObject"))
  {
    if layout.attribute("class")? != "XMColumnSegment" || count == segments {
      return None;
    }
    let records: usize = property(layout, "Records")?.parse().ok()?;
    if output.len().checked_add(records)? > rows {
      return None;
    }
    let primary_count = reader.count()?;
    let primary = reader.take(primary_count.checked_mul(8)?)?;
    let packed_count = reader.count()?;
    let packed = reader.take(packed_count.checked_mul(8)?)?;
    if records > 0 {
      let compression = named_object(layout, "Members", "Member", "CompressionInfo")?;
      if !compression
        .attribute("class")?
        .starts_with("XMHybridRLECompressionInfo<")
      {
        return None;
      }
      let sub = named_object(compression, "Members", "Member", "SubCompression")?;
      let width: u32 = sub
        .attribute("class")?
        .strip_prefix("XMRENoSplitCompressionInfo<")?
        .strip_suffix('>')?
        .parse()
        .ok()?;
      if !(1..=32).contains(&width) {
        return None;
      }
      let min = property(sub, "Min")?.parse().ok()?;
      decode_segment(primary, packed, width, min, records, &mut output)?;
    }
    count += 1;
  }
  (count == segments && output.len() == rows && reader.0.is_empty()).then_some(output)
}

fn decode_segment(
  primary: &[u8],
  packed: &[u8],
  width: u32,
  min: u32,
  records: usize,
  output: &mut Vec<u32>,
) -> Option<()> {
  // [MS-XLDM] 2.7.3. The high bit marks a negated one-based offset
  // into the bit-packed values. Values never straddle their 64-bit word.
  let limit = output.len().checked_add(records)?;
  let per_word = usize::try_from(64 / width).ok()?;
  let mask = (1u64 << width) - 1;
  let mut primary = Reader(primary);
  while output.len() < limit {
    let value = primary.u32()?;
    let count = usize::try_from(primary.u32()?).ok()?;
    if count == 0 || count > limit - output.len() {
      return None;
    }
    if value <= i32::MAX as u32 {
      output.resize(output.len() + count, value);
    } else {
      let offset = usize::try_from(u32::MAX - value).ok()?;
      for index in offset..offset.checked_add(count)? {
        let start = (index / per_word).checked_mul(8)?;
        let word = u64::from_le_bytes(packed.get(start..start.checked_add(8)?)?.try_into().ok()?);
        let delta = ((word >> ((index % per_word) as u32 * width)) & mask) as u32;
        output.push(min.checked_add(delta)?);
      }
    }
  }
  Some(())
}

fn string_dictionary(bytes: &[u8], has_hash_header: bool) -> Option<Vec<String>> {
  // [MS-XLDM] 2.3.2.1.2. The hash header is followed by pages and a
  // record-handle vector ordered by data ID.
  let mut reader = Reader(bytes);
  if reader.u32()? != 2 {
    return None;
  }
  if has_hash_header {
    reader.take(16)?;
    if reader.u64()? != u64::MAX {
      return None;
    }
  }
  let strings = reader.count()?;
  // Excel can set the store-wide compression flag with uncompressed pages.
  // Read each page's own flags to determine its encoding.
  reader.take(1 + 8)?;
  let page_count = reader.count()?;
  let mut pages = Vec::new();
  let mut page_strings = 0usize;
  for _ in 0..page_count {
    if reader.u64()? != 0 || reader.u8()? != 0 {
      return None;
    }
    reader.u64()?;
    page_strings = page_strings.checked_add(reader.count()?)?;
    if reader.u8()? != 0 || reader.u32()? != 0xaabbccdd {
      return None;
    }
    reader.u64()?;
    let used_bytes = reader.count()?.checked_mul(2)?;
    let allocated = reader.count()?;
    pages.push(reader.take(allocated)?.get(..used_bytes)?);
    if reader.u32()? != 0xabcdabcd {
      return None;
    }
  }
  if reader.count()? != strings
    || page_strings != strings
    || reader.u32()? != 8
    || reader.0.len() != strings.checked_mul(8)?
  {
    return None;
  }
  let mut dictionary = Vec::new();
  for _ in 0..strings {
    // Excel stores uncompressed offsets in UTF-16 code units.
    let offset = usize::try_from(reader.u32()?).ok()?.checked_mul(2)?;
    let page = pages
      .get(usize::try_from(reader.u32()?).ok()?)?
      .get(offset..)?;
    let end = page
      .as_chunks::<2>()
      .0
      .iter()
      .position(|&pair| pair == [0, 0])?
      * 2;
    dictionary.push(utf16(&page[..end])?);
  }
  Some(dictionary)
}
