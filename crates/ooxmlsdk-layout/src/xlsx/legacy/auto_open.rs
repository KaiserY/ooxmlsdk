//! Excel can open some FilePass workbooks without an opening prompt.
//! Follow HSSF RecordFactoryInputStream for that case. Keep the transient
//! layout view separate from the caller's stored records and CFB streams.
use olecfsdk::cfb::CompoundFile;
use olecfsdk::xls::{BiffRecordData, XlsFile, XlsStreamName};

use super::workbook_stream;
use crate::{LayoutError, Result};

pub(super) fn readable_copy(file: &XlsFile) -> Result<Option<XlsFile>> {
  let stream = workbook_stream(file)?;
  let records = &stream.tree.stream.records;
  let Some(record) = records
    .iter()
    .find(|r| matches!(r.data, BiffRecordData::FilePass { .. }))
  else {
    return Ok(None);
  };

  let readable = if stream.name == XlsStreamName::Book && stream.tree.stream.is_biff5() {
    read_book(file, record.offset as usize)?
  } else {
    XlsFile::from_vec(open_default(&file.to_bytes()?)?)?
  };
  Ok(Some(readable))
}

fn open_default(bytes: &[u8]) -> Result<Vec<u8>> {
  const EXCEL_DEFAULT: &str = "VelvetSweatshop";
  msoffice_crypto::decrypt_binary_office(bytes, EXCEL_DEFAULT).map_err(|error| match error {
    msoffice_crypto::Error::WrongPassword => {
      LayoutError::Unsupported("XLS workbook requires an opening password".into())
    }
    _ => LayoutError::Unsupported(format!("encrypted XLS workbook: {error}")),
  })
}

fn read_book(file: &XlsFile, offset: usize) -> Result<XlsFile> {
  // BIFF5 FilePass is the four-byte payload of the BIFF8 type-zero
  // variant (LibreOffice xicontent.cxx, lclReadFilepass5 / 8). Adapt
  // only its framing for the library. A padding record before the next
  // header keeps all data aligned on the same 16-byte period.
  const BOOK: XlsStreamName = XlsStreamName::Book;
  const WORKBOOK: XlsStreamName = XlsStreamName::Workbook;
  const STORED: usize = 8;
  const EXTRA: usize = 16;
  let invalid = || LayoutError::InvalidInput("invalid BIFF5 FilePass framing".into());
  let mut storage = file.to_compound_file()?;
  let book = storage.stream_mut(BOOK.path()).ok_or_else(invalid)?;
  let record = book
    .get(offset..)
    .and_then(|tail| tail.first_chunk::<STORED>())
    .ok_or_else(invalid)?;
  if !record.starts_with(&[0x2f, 0, 4, 0]) {
    return Err(invalid());
  }
  let mut adapted = [0; STORED + EXTRA];
  adapted[..4].copy_from_slice(&[0x2f, 0, 6, 0]);
  adapted[6..10].copy_from_slice(&record[4..]);
  adapted[12..14].copy_from_slice(&10u16.to_le_bytes());
  book.splice(offset..offset + STORED, adapted);
  storage.rename_entry(BOOK.path(), WORKBOOK.name())?;
  let mut readable = CompoundFile::from_vec(open_default(&storage.to_bytes()?)?)?;
  let decoded = readable.stream_mut(WORKBOOK.path()).ok_or_else(invalid)?;
  let slot = decoded
    .get_mut(offset..)
    .and_then(|tail| tail.first_chunk_mut::<{ STORED + EXTRA }>())
    .ok_or_else(invalid)?;
  // Restore the original offsets of all sheet and cell indexes.
  slot[..STORED].copy_from_slice(&[0, 0, 4, 0, 0, 0, 0, 0]);
  decoded.drain(offset + STORED..offset + STORED + EXTRA);
  readable.rename_entry(WORKBOOK.path(), BOOK.name())?;
  Ok(XlsFile::from_compound_file(readable)?)
}
