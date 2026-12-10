use std::borrow::Cow;
use std::collections::HashMap;

use roxmltree::Document;

use super::{child, field, number};

const HEADER_PAGE_SIZE: usize = 4096;
const STREAM_SIGNATURE: &str = "STREAM_STORAGE_SIGNATURE_)!@#$%^&*(";
const MAX_DECODED_FILE_BYTES: usize = 64 * 1024 * 1024;

pub(super) const DIMENSION: u32 = 100006;
pub(super) const MDX_SCRIPT: u32 = 100060;

pub(super) struct Backup<'a> {
  pub(super) groups: Vec<FileGroup<'a>>,
  compressed: bool,
}

pub(super) struct FileGroup<'a> {
  pub(super) class: u32,
  pub(super) id: String,
  pub(super) files: Vec<File<'a>>,
}

pub(super) struct File<'a> {
  pub(super) name: String,
  stored: &'a [u8],
  decoded_size: usize,
}

impl Backup<'_> {
  pub(super) fn open(data: &[u8]) -> Option<Backup<'_>> {
    // [MS-XLDM] 2.1. A raw backup starts with a UTF-16LE signature, then
    // describes the locations of the log and files in its virtual directory.
    let signature_end = 2 + STREAM_SIGNATURE.len() * 2;
    if !data.starts_with(&[0xff, 0xfe]) || utf16(data.get(2..signature_end)?)? != STREAM_SIGNATURE {
      return None;
    }
    let header_xml = utf16_xml(data.get(signature_end..HEADER_PAGE_SIZE)?)?;
    let header_doc = Document::parse(&header_xml).ok()?;
    let header = header_doc.root_element();
    if !header.has_tag_name("BackupLog") || boolean(field(header, "EncryptionFlag")?)? {
      return None;
    }
    let compressed = boolean(field(header, "ApplyCompression")?)?;
    let file_end_marker_size = usize::from(boolean(field(header, "ErrorCode")?)?) * 4;
    let directory_offset = number(header, "m_cbOffsetHeader")?;
    let directory_size = number(header, "DataSize")?;
    let directory_xml = utf16_xml(slice(data, directory_offset, directory_size)?)?;
    let directory = Document::parse(&directory_xml).ok()?;
    let directory = directory.root_element();
    if !directory.has_tag_name("VirtualDirectory") {
      return None;
    }
    let mut stored = HashMap::new();
    for entry in directory
      .children()
      .filter(|node| node.has_tag_name("BackupFile"))
    {
      let offset: usize = number(entry, "m_cbOffsetHeader")?;
      let size: usize = number(entry, "Size")?;
      if offset < HEADER_PAGE_SIZE || offset.checked_add(size)? > directory_offset {
        return None;
      }
      let name = field(entry, "Path")?;
      let body = slice(data, offset, size.checked_sub(file_end_marker_size)?)?;
      if stored.insert(name, body).is_some() {
        return None;
      }
    }
    let log_xml = utf16_xml(stored.get("LOG")?)?;
    let log_doc = Document::parse(&log_xml).ok()?;
    let log = log_doc.root_element();
    if !log.has_tag_name("BackupLog") {
      return None;
    }
    let mut groups = Vec::new();
    for group in child(log, "FileGroups")?
      .children()
      .filter(|node| node.has_tag_name("FileGroup"))
    {
      let class = number(group, "Class")?;
      if !matches!(class, DIMENSION | MDX_SCRIPT) {
        continue;
      }
      let id = field(group, "ID")?.to_owned();
      let mut files = Vec::new();
      for entry in child(group, "FileList")?
        .children()
        .filter(|node| node.has_tag_name("BackupFile"))
      {
        let name = field(entry, "Path")?.rsplit(['\\', '/']).next()?.to_owned();
        let body = *stored.get(field(entry, "StoragePath")?)?;
        files.push(File {
          name,
          stored: body,
          decoded_size: number(entry, "Size")?,
        });
      }
      groups.push(FileGroup { class, id, files });
    }
    Some(Backup { groups, compressed })
  }

  pub(super) fn read<'a>(&self, file: &File<'a>) -> Option<Cow<'a, [u8]>> {
    if file.decoded_size > MAX_DECODED_FILE_BYTES {
      return None;
    }
    if !self.compressed {
      return (file.stored.len() == file.decoded_size).then_some(Cow::Borrowed(file.stored));
    }
    let mut reader = Reader(file.stored);
    let mut output = Vec::new();
    while !reader.0.is_empty() {
      // Power Pivot uses two 16-bit sizes before a plain Xpress block.
      // Equal sizes identify a block stored verbatim.
      let decoded = usize::from(reader.u16()?);
      let stored = usize::from(reader.u16()?);
      let block = reader.take(stored)?;
      if decoded == 0 || stored == 0 || output.len().checked_add(decoded)? > file.decoded_size {
        return None;
      }
      if stored == decoded {
        output.extend_from_slice(block);
      } else {
        decode_xpress(block, decoded, &mut output)?;
      }
    }
    (output.len() == file.decoded_size).then_some(Cow::Owned(output))
  }
}

fn boolean(text: &str) -> Option<bool> {
  match text {
    "true" | "1" => Some(true),
    "false" | "0" => Some(false),
    _ => None,
  }
}

fn slice(data: &[u8], offset: usize, size: usize) -> Option<&[u8]> {
  data.get(offset..offset.checked_add(size)?)
}

pub(super) fn utf16(bytes: &[u8]) -> Option<String> {
  let (pairs, []) = bytes.as_chunks::<2>() else {
    return None;
  };
  char::decode_utf16(pairs.iter().copied().map(u16::from_le_bytes))
    .collect::<Result<String, _>>()
    .ok()
}

pub(super) fn utf16_xml(bytes: &[u8]) -> Option<String> {
  let text = utf16(bytes)?;
  Some(
    text
      .trim_start_matches('\u{feff}')
      .trim_end_matches('\0')
      .to_owned(),
  )
}

// [MS-XCA] 2.4. Each mask describes the next 32 literals or LZ77 copies.
fn decode_xpress(bytes: &[u8], decoded: usize, output: &mut Vec<u8>) -> Option<()> {
  let mut reader = Reader(bytes);
  let start = output.len();
  let mut next_nibble = None;
  while output.len() - start < decoded {
    let mask = reader.u32()?;
    for shift in (0..32).rev() {
      if output.len() - start == decoded {
        break;
      }
      if mask & (1 << shift) == 0 {
        output.push(reader.u8()?);
        continue;
      }
      let token = usize::from(reader.u16()?);
      let distance = (token >> 3) + 1;
      let length = xpress_length(token & 7, &mut reader, &mut next_nibble)?;
      let available = output.len() - start;
      if distance > available || length > decoded - available {
        return None;
      }
      for _ in 0..length {
        output.push(output[output.len() - distance]);
      }
    }
  }
  Some(())
}

fn xpress_length(short: usize, reader: &mut Reader<'_>, nibble: &mut Option<u8>) -> Option<usize> {
  if short < 7 {
    return Some(short + 3);
  }
  let length = match nibble.take() {
    Some(length) => length,
    None => {
      let pair = reader.u8()?;
      *nibble = Some(pair >> 4);
      pair & 15
    }
  };
  if length < 15 {
    return Some(usize::from(length) + 10);
  }
  let length = reader.u8()?;
  if length < 255 {
    return Some(usize::from(length) + 25);
  }
  let length = usize::from(reader.u16()?);
  let length = if length == 0 {
    usize::try_from(reader.u32()?).ok()?
  } else {
    length
  };
  (length >= 22).then_some(())?;
  length.checked_add(3)
}

pub(super) struct Reader<'a>(pub(super) &'a [u8]);

impl<'a> Reader<'a> {
  pub(super) fn take(&mut self, count: usize) -> Option<&'a [u8]> {
    let (value, remaining) = self.0.split_at_checked(count)?;
    self.0 = remaining;
    Some(value)
  }

  pub(super) fn u8(&mut self) -> Option<u8> {
    Some(*self.take(1)?.first()?)
  }

  pub(super) fn u16(&mut self) -> Option<u16> {
    Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
  }

  pub(super) fn u32(&mut self) -> Option<u32> {
    Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
  }

  pub(super) fn u64(&mut self) -> Option<u64> {
    Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
  }

  pub(super) fn count(&mut self) -> Option<usize> {
    usize::try_from(self.u64()?).ok()
  }
}
