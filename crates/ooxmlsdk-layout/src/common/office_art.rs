//! Embedded presentation and spreadsheet parts in binary Office files.
use std::io::{Cursor, Read};

pub(crate) fn embedded_xml(data: &[u8], path: &str) -> Option<String> {
  EmbeddedPackage::open(data)?.xml(path)
}

pub(crate) struct EmbeddedPackage<'a>(zip::ZipArchive<Cursor<&'a [u8]>>);

impl<'a> EmbeddedPackage<'a> {
  pub(crate) fn open(data: &'a [u8]) -> Option<Self> {
    Some(Self(zip::ZipArchive::new(Cursor::new(data)).ok()?))
  }

  // Bound each decompressed stream and reuse the central directory
  // for related parts. All lookups stay within this OfficeArt record.
  pub(crate) fn xml(&mut self, path: &str) -> Option<String> {
    const LIMIT: u64 = 1024 * 1024;
    let mut xml = String::new();
    self
      .0
      .by_name(path)
      .ok()?
      .take(LIMIT + 1)
      .read_to_string(&mut xml)
      .ok()?;
    (xml.len() as u64 <= LIMIT).then_some(xml)
  }
}
