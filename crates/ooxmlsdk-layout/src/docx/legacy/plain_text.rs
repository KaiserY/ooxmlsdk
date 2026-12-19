use crate::legacy_text::decode_word_dbcs;
use std::sync::Arc;

use olecfsdk::cfb::CompoundFile;
use olecfsdk::common::Guid;
use olecfsdk::doc::{
  FibBase, FibBaseFlags, TABLE0_STREAM_PATH, TABLE1_STREAM_PATH, WORD_DOCUMENT_STREAM_PATH,
  WORD97_FILE_IDENTIFIER,
};
use olecfsdk::xls::{BOOK_STREAM_PATH, WORKBOOK_STREAM_PATH};

use super::{Block, InlineItem, LineHeightRule, TextStyle};
use crate::docx::{PlainTextLayout, seed_word_typography_defaults, text_paragraph};
use crate::{LayoutOptions, Result, common};

const WORD_DOCUMENT_8: Guid = Guid::from_fields(0x0002_0906, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);
const TEXT_FETCH_UNITS: usize = 512;

/// Word's Plain Text converter may consume a stream or the full CFB image.
pub fn try_layout_word_plain_text(
  storage: std::result::Result<&CompoundFile, &olecfsdk::Error>,
  source: &[u8],
  options: &LayoutOptions,
) -> Result<Option<common::LayoutDocument<'static>>> {
  let bytes = match storage {
    Ok(storage) => plain_text_source(storage, source),
    // Word sees the original bytes from the CFB signature onward when
    // the directory ends mid-sector. Do not reinterpret a bad FAT,
    // a rejected stream, a read limit or a DOC parse failure as text.
    Err(olecfsdk::Error::InvalidData {
      kind: olecfsdk::error::InvalidDataKind::TruncatedCfbDirectory,
      ..
    }) => Some(source),
    Err(_) => None,
  };
  let Some(bytes) = bytes else {
    return Ok(None);
  };
  layout_text(bytes, encoding_rs::GBK, options)
}

/// Try Word's text converters on a standalone input before opening CFB storage.
pub fn try_layout_word_flat_text(
  source: &[u8],
  options: &LayoutOptions,
) -> Result<Option<common::LayoutDocument<'static>>> {
  if let Some(encoding) = flat_text_encoding(source) {
    return layout_text(source, encoding, options);
  }
  if starts_with_dbcs_text(source) || is_ascii_plain_text(source) {
    return layout_text(source, encoding_rs::GBK, options);
  }
  Ok(None)
}

// In a zh-CN fixed export Word uses the same Plain Text page for printable
// ASCII (SaveFormat 2) and CP936 (SaveFormat 4). Leave formatted inputs to
// their own readers even when the whole file happens to be ASCII.
fn is_ascii_plain_text(source: &[u8]) -> bool {
  if source.is_empty()
    || !source
      .iter()
      .all(|b| matches!(b, b' '..=b'~' | b'\r' | b'\n' | b'\t'))
  {
    return false;
  }
  let start = source.trim_ascii_start();
  !start.starts_with(b"<")
    && !start.starts_with(b"{\\rtf")
    && !start.starts_with(b"%PDF-")
    && !start.starts_with(b"MIME-Version:")
}

fn early_word_identifier(id: u16) -> bool {
  matches!(id, 0xa59b | 0xa59c | 0xa5db | 0xa5dc)
}

// Plain Text can start with two GBK ideographs separated by Latin text.
// Do not select it on the first pair alone. D0 CF at the start of a CFB
// header also decodes to an ideograph, followed by the control byte 11.
fn starts_with_dbcs_text(source: &[u8]) -> bool {
  let Some((first, rest)) = source.split_first_chunk::<2>() else {
    return false;
  };
  let id = u16::from_le_bytes(*first);
  if id == WORD97_FILE_IDENTIFIER || early_word_identifier(id) {
    return false;
  }
  let ideograph = |pair: &[u8]| {
    encoding_rs::GBK
      .decode_without_bom_handling_and_without_replacement(pair)
      .is_some_and(|s| matches!(s.chars().next(), Some('\u{4e00}'..='\u{9fff}')))
  };
  if !ideograph(first) {
    return false;
  }
  let Some(index) = rest
    .iter()
    .position(|b| !(b.is_ascii_graphic() || *b == b' '))
  else {
    return false;
  };
  rest[index..].get(..2).is_some_and(ideograph) && std::str::from_utf8(source).is_err()
}

fn layout_text(
  bytes: &[u8],
  encoding: &'static encoding_rs::Encoding,
  options: &LayoutOptions,
) -> Result<Option<common::LayoutDocument<'static>>> {
  let locales = super::document_locales(options);
  if !locales
    .default_document_resource_locale()
    .is_simplified_chinese()
  {
    return Ok(None);
  }

  let mut section = super::normal_section(&locales);
  let mut style = TextStyle {
    font_size_pt: 12.0,
    wordprocessingml_font_slots: true,
    use_windows_font_metrics: true,
    ..TextStyle::default()
  };
  let japanese = encoding == encoding_rs::SHIFT_JIS;
  let dbcs = japanese || encoding == encoding_rs::GBK;
  let text = if dbcs {
    let (family, language) = if japanese {
      ("MS Gothic", "ja-JP")
    } else {
      ("SimSun", "zh-CN")
    };
    style.font_family = Some(Arc::from(family));
    style.east_asia_font_family = style.font_family.clone();
    style.east_asia_language = Some(Arc::from(language));
    style.wordprocessingml_font_hint = Some(ooxmlsdk_fonts::WordprocessingFontTypeHint::EastAsia);
    style.wordprocessingml_cjk_line_metrics = true;
    section.page.margin_left_pt = 1724.0 / 20.0;
    section.page.margin_right_pt = 1725.0 / 20.0;
    decode_word_dbcs(bytes, encoding).into()
  } else {
    // Single-byte Encoded Text for early Word signatures fits 80 Courier New cells.
    style.font_family = Some(Arc::from("Courier New"));
    section.page.margin_left_pt = 192.0 / 20.0;
    section.page.margin_right_pt = 192.0 / 20.0;
    encoding.decode_without_bom_handling(bytes).0
  };
  seed_word_typography_defaults(&mut style, false);
  let mut cp = 0usize;
  for (paragraph_index, raw) in text.split_inclusive('\n').enumerate() {
    let crlf = dbcs && raw.ends_with("\r\n");
    let bare_lf = raw.ends_with('\n') && !raw.ends_with("\r\n");
    let line = raw.strip_suffix('\n').unwrap_or(raw);
    let line = line.strip_suffix('\r').unwrap_or(line);
    let delayed_break = if bare_lf && dbcs {
      trailing_form_feed(line)
    } else {
      None
    };
    // Neither converter sees literal U+2011. Keep the control in its surrounding
    // token so a separate formatting run cannot create a wrap opportunity.
    let mut style = style.clone();
    style.wordprocessingml_no_break_hyphen = line.contains('\u{1e}');
    let mut inlines = Vec::new();
    let mut plain_text = PlainTextLayout::default();
    let mut buffer = String::new();
    for (index, ch) in line.char_indices() {
      // A fetch boundary splits Western padding and controls. Mixed
      // scripts already separate at paint time. Splitting them here
      // would change the word that is measured for wrapping.
      let control = plain_text_control_cell(ch);
      let preceding_control = buffer.ends_with(plain_text_control_cell);
      let fetch_break = cp.is_multiple_of(TEXT_FETCH_UNITS)
        && (control || preceding_control || ch == ' ')
        && ch.is_ascii()
        && buffer.as_bytes().last().is_some_and(u8::is_ascii);
      // CR and the end-of-cell mark also isolate the next character.
      let first_after_break = (control || preceding_control)
        && match line[..index].chars().nth_back(1) {
          Some('\r') => !crlf,
          Some('\u{7}') => true,
          _ => false,
        };
      if fetch_break || first_after_break || ch == '\u{1f}' {
        plain_text.object_breaks.push((inlines.len(), buffer.len()));
      }
      cp += ch.len_utf16();
      match ch {
        '\u{c}' if hard_break_after_form_feed(&line[index + 1..], crlf) => {}
        '\u{c}' if delayed_break == Some((index, TrailingBreak::Wrap)) => buffer.push('\n'),
        '\u{c}' if delayed_break == Some((index, TrailingBreak::Page)) => {
          super::flush_text(&mut inlines, &mut buffer, &style);
          // Word retains this single-byte token in Content.Text but omits
          // its paint in the first paragraph or when the LF and the start
          // of the token are fetched in different blocks.
          let lf_cp = cp + line[index + 1..].len();
          if paragraph_index == 0 || cp / TEXT_FETCH_UNITS != lf_cp / TEXT_FETCH_UNITS {
            cp = lf_cp;
            break;
          }
          plain_text.deferred_break = Some(inlines.len());
        }
        '\u{c}' | '\u{e}' => {
          super::flush_text(&mut inlines, &mut buffer, &style);
          inlines.push(if ch == '\u{c}' {
            InlineItem::PageBreak
          } else {
            InlineItem::ColumnBreak
          });
        }
        // Within a CRLF-terminated Plain Text paragraph, other CRs
        // delimit text runs without consuming horizontal or vertical space.
        '\r' if crlf => super::flush_text(&mut inlines, &mut buffer, &style),
        '\r' | '\u{7}' | '\u{b}' => buffer.push('\n'),
        '\u{1e}' => buffer.push('\u{2011}'),
        '\u{1f}' => buffer.push('\u{ad}'),
        _ => buffer.push(ch),
      }
    }
    // CRLF produces one paragraph boundary but occupies both source units.
    cp += raw.len() - line.len();
    super::flush_text(&mut inlines, &mut buffer, &style);
    if let Some((_, TrailingBreak::Page)) = delayed_break {
      inlines.push(InlineItem::PageBreak);
    }
    // Word paints the positioned portions separately. Merging the same
    // font across a script change loses the quarter-em gap before Latin
    // text, or rejoins padding divided at a fetch boundary.
    for inline in &mut inlines {
      if let InlineItem::Text(run) = inline {
        run.preserve_text_portion = true;
      }
    }
    let mut p = text_paragraph(inlines, style);
    p.format.plain_text = Some(Arc::new(plain_text));
    // Plain Text moves the preceding character with a closing mark that
    // cannot fit, even when only the mark would cross the right margin.
    if dbcs {
      p.format.overflow_punctuation = Some(false);
    }
    p.format.line_height_rule = LineHeightRule::Auto;
    p.format.line_height_pt = Some(278.0 / 240.0);
    p.format.line_height_set = true;
    p.format.spacing_after_pt = 8.0;
    section.blocks.push(Block::paragraph(p));
  }
  let mut document = super::imported_document(vec![section], style, None, None);
  // Word keeps a fitting discretionary hyphen on the final line of a
  // Plain Text page when the remaining word fills two lines on the next.
  document.hyphenation.page_bottom = crate::docx::PageBottomHyphenation::Allow;
  super::layout_imported(document, options).map(Some)
}

fn plain_text_control_cell(ch: char) -> bool {
  matches!(ch, '\x01'..='\x06' | '\x08' | '\x0f'..='\x1d' | '\x7f')
}

fn hard_break_after_form_feed(tail: &str, crlf: bool) -> bool {
  // Only a hard line break replaces the page break. In CRLF paragraphs
  // an internal CR is a zero-width boundary, so look through it.
  if crlf {
    tail
      .trim_start_matches('\r')
      .starts_with(['\u{7}', '\u{b}'])
  } else {
    tail.starts_with(['\r', '\u{7}', '\u{b}'])
  }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TrailingBreak {
  Page,
  Wrap,
}

fn plain_text_half_cells(ch: char) -> usize {
  match ch {
    '\u{1f}' => 0,
    '\u{1e}' | ' '..='\x7f' => 1,
    _ => 2,
  }
}

// Before bare LF the CP936 converter can finish one single-byte token on
// the current line, then advance at the paragraph mark. Hyphens, backslashes
// and NUL padding can form their own runs but split a surrounding word.
fn trailing_form_feed(line: &str) -> Option<(usize, TrailingBreak)> {
  let (prefix, tail) = line.rsplit_once('\u{c}')?;
  let first = *tail.as_bytes().first()?;
  let single_token = if matches!(first, 0 | 0x1e | 0x1f | b'-' | b'\\') {
    tail.bytes().all(|b| b == first)
  } else {
    tail
      .bytes()
      .all(|b| matches!(b, 1..=6 | 8 | 0xf..=0x1d | 0x20..=0x7f) && !matches!(b, b'-' | b'\\'))
  };
  if !single_token {
    return None;
  }
  // SimSun 12 pt on Word's Plain Text page fits 70 half-width cells.
  // Width sweeps with both Han and ASCII prefixes show a second boundary
  // at 85 cells. Between them a normal wrap consumes the page break.
  let head = prefix
    .rsplit(['\r', '\u{7}', '\u{b}', '\u{c}', '\u{e}'])
    .next()?;
  let cells = head.chars().map(plain_text_half_cells).sum::<usize>();
  let last_line = if cells == 0 { 0 } else { (cells - 1) % 70 + 1 };
  let occupied = last_line + tail.chars().map(plain_text_half_cells).sum::<usize>();
  let action = match occupied {
    ..=70 => TrailingBreak::Page,
    71..=85 => TrailingBreak::Wrap,
    _ => return None,
  };
  Some((prefix.len(), action))
}

// Word for DOS and Windows Write share wIdent, dty and wTool. A DOS
// file has no Write font table at offset 96. Check fcMac before inspecting
// the text and trailing format pages that Word imports as one byte stream.
fn dos_word_uses_japanese_text(bytes: &[u8]) -> bool {
  let Some((header, body)) = bytes.split_first_chunk::<128>() else {
    return false;
  };
  if !matches!(header[..6], [0x31 | 0x32, 0xbe, 0, 0, 0, 0xab]) || header[96..98] != [0, 0] {
    return false;
  }
  let end = u32::from_le_bytes([header[14], header[15], header[16], header[17]]) as usize;
  if !(header.len()..=bytes.len()).contains(&end) {
    return false;
  }
  // Code page detection is payload-dependent. In the Japanese text path
  // half-width kana can dominate even if the main text is mostly ASCII.
  let high = body.iter().filter(|&&b| b >= 0x80).count();
  let kana = body.iter().filter(|&&b| matches!(b, 0xa1..=0xdf)).count();
  kana > high - kana
    || encoding_rs::SHIFT_JIS
      .decode_without_bom_handling_and_without_replacement(&bytes[header.len()..end])
      .is_some_and(|text| {
        text
          .chars()
          .any(|c| matches!(c, '\u{3041}'..='\u{3096}' | '\u{30a1}'..='\u{30fa}'))
      })
}

fn flat_text_encoding(bytes: &[u8]) -> Option<&'static encoding_rs::Encoding> {
  if dos_word_uses_japanese_text(bytes) {
    return Some(encoding_rs::SHIFT_JIS);
  }
  // Old standalone Word signatures with an unrecognized version can open
  // as Encoded Text. Keep plausible binary versions and protected documents
  // out of the text converter, as well as partial CFB archives.
  let base = FibBase::from_word_document(bytes).ok()?;
  if !early_word_identifier(base.file_identifier)
    || base.n_fib <= 0x112
    || base
      .flags
      .intersects(FibBaseFlags::ENCRYPTED | FibBaseFlags::OBFUSCATED)
    || !bytes.iter().any(|b| matches!(b, 0x01..=0x08 | 0x0e..=0x1f))
    || std::str::from_utf8(bytes).is_ok()
  {
    return None;
  }
  // Approximate Word's single-byte detection on binary padding. In the
  // zh-CN converter, dense NUL padding favors 1254 over Western 1252.
  let zeros = bytes.iter().filter(|&&b| b == 0).count();
  Some(if zeros > bytes.len() / 4 {
    encoding_rs::WINDOWS_1254
  } else {
    encoding_rs::WINDOWS_1252
  })
}

fn plain_text_source<'a>(storage: &'a CompoundFile, source: &'a [u8]) -> Option<&'a [u8]> {
  // A BIFF workbook opened as a Word document goes through the text
  // converter from byte zero, including the CFB header and sector padding.
  // Never use this fallback for a damaged Word stream or an embedded object.
  if !storage.is_stream(WORD_DOCUMENT_STREAM_PATH)
    && [WORKBOOK_STREAM_PATH, BOOK_STREAM_PATH].iter().any(|path| {
      storage.stream(path).is_some_and(|bytes| {
        // BIFF5 and BIFF8 BOF records for the workbook globals substream.
        matches!(bytes,
          [0x09, 0x08, 8, 0, 0, 5, 5, 0, ..] if bytes.len() >= 12
        ) || matches!(bytes,
          [0x09, 0x08, 16, 0, 0, 6, 5, 0, ..] if bytes.len() >= 20
        )
      })
    })
  {
    return Some(source);
  }
  plain_text_stream(storage)
}

fn plain_text_stream(storage: &CompoundFile) -> Option<&[u8]> {
  if storage.root_entry().clsid != WORD_DOCUMENT_8 {
    return None;
  }
  let bytes = storage.stream(WORD_DOCUMENT_STREAM_PATH)?;
  let base = FibBase::from_word_document(bytes).ok()?;
  // Probe the signature before parsing. Errors inside a binary Word file
  // (including older FIBs and encrypted streams) never trigger text import.
  if base.file_identifier >> 8 == 0xa5
    || (0x65..=0x112).contains(&base.n_fib)
    || base
      .flags
      .intersects(FibBaseFlags::ENCRYPTED | FibBaseFlags::OBFUSCATED)
  {
    return None;
  }
  storage
    .stream(TABLE0_STREAM_PATH)
    .or_else(|| storage.stream(TABLE1_STREAM_PATH))?;
  Some(bytes)
}

#[cfg(test)]
mod tests {
  use super::*;
  use olecfsdk::cfb::Version;

  #[test]
  fn ascii_plain_text_accepts_text_and_rejects_structured_or_binary_inputs() {
    for text in ["Q", "\tHello\r\n3 < 4", "  ", "{Hello}", r"X:\Users\Y"] {
      assert!(is_ascii_plain_text(text.as_bytes()));
    }
    for data in [
      "",
      "\0",
      "A\u{7f}",
      "中文",
      " <html>",
      r"{\rtf1 Sample}",
      "%PDF-1.4",
      "MIME-Version: 1.0",
    ] {
      assert!(!is_ascii_plain_text(data.as_bytes()));
    }
  }

  #[test]
  fn plain_text_recognizes_gbk_words_without_claiming_word_or_cfb_headers() {
    for text in ["中文", "甲A乙B丙C丁D"] {
      assert!(starts_with_dbcs_text(&encoding_rs::GBK.encode(text).0));
      assert!(!starts_with_dbcs_text(text.as_bytes()));
    }
    let signature = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1";
    for len in 0..=signature.len() {
      assert!(!starts_with_dbcs_text(&signature[..len]));
    }
    assert!(!starts_with_dbcs_text(b"\xec\xa5\xd6\xd0"));
    assert!(!starts_with_dbcs_text(b"\xd6\xd0\xce"));
  }

  #[test]
  fn flat_text_requires_an_unrecognized_unprotected_legacy_header() {
    let mut bytes = [0; 128];
    bytes[..4].copy_from_slice(&[0xdc, 0xa5, 0x20, 0x20]);
    bytes[35..39].copy_from_slice(b"\x01\x8b\x80\xf0");
    let encoding = flat_text_encoding(&bytes).unwrap();
    assert_eq!(
      encoding.decode_without_bom_handling(&bytes[36..39]).0,
      "‹€ğ"
    );
    assert!(flat_text_encoding(&bytes[..31]).is_none());
    for flags in [FibBaseFlags::ENCRYPTED, FibBaseFlags::OBFUSCATED] {
      bytes[10..12].copy_from_slice(&flags.bits().to_le_bytes());
      assert!(flat_text_encoding(&bytes).is_none());
    }
    bytes[10..12].fill(0);
    for header in [
      [0xdb, 0xa5, 0x2d, 0],
      [0xec, 0xa5, 0xc1, 0],
      [0xd0, 0xcf, 0x11, 0xe0],
    ] {
      bytes[..4].copy_from_slice(&header);
      assert!(flat_text_encoding(&bytes).is_none());
    }
  }

  #[test]
  fn flat_text_recognizes_japanese_dos_word_but_not_write_or_truncated_input() {
    let mut bytes = [0; 140];
    bytes[..6].copy_from_slice(&[0x31, 0xbe, 0, 0, 0, 0xab]);
    bytes[14..18].copy_from_slice(&136_u32.to_le_bytes());
    bytes[128..136].copy_from_slice(b"Test\r\nAB");
    assert!(flat_text_encoding(&bytes).is_none());
    bytes[136..].fill(0xdc);
    assert_eq!(flat_text_encoding(&bytes), Some(encoding_rs::SHIFT_JIS));
    bytes[96] = 1;
    assert!(flat_text_encoding(&bytes).is_none());
    bytes[96] = 0;
    bytes[0] = 0x32;
    bytes[128..136].copy_from_slice(&encoding_rs::SHIFT_JIS.encode("かなかな").0);
    assert_eq!(
      flat_text_encoding(&bytes[..136]),
      Some(encoding_rs::SHIFT_JIS)
    );
    assert!(flat_text_encoding(&bytes[..135]).is_none());
    assert!(flat_text_encoding(&bytes[..127]).is_none());
    bytes[4] = 1;
    assert!(flat_text_encoding(&bytes).is_none());
  }

  #[test]
  fn plain_text_windows_932_preserves_single_bytes_and_invalid_pair_boundaries() {
    assert_eq!(
      decode_word_dbcs(
        b"\x82\xa0\x80\xa0\xa1\xdf\xfd\xfe\xff\x81=E\x81\0F\x81\tG\x81\x0cH\r\nI\x81",
        encoding_rs::SHIFT_JIS,
      ),
      "あ\u{80}\u{f8f0}｡ﾟ\u{f8f1}\u{f8f2}\u{f8f3}・E・\0F・G・H\r\nI"
    );
  }

  #[test]
  fn plain_text_uses_file_image_only_for_workbook_globals_without_word_stream() {
    let source = b"original file image".as_slice();
    for (path, version, len) in [(BOOK_STREAM_PATH, 5, 8), (WORKBOOK_STREAM_PATH, 6, 16)] {
      let mut storage = CompoundFile::new(Version::V3).unwrap();
      let mut bof = vec![9, 8, len, 0, 0, version, 5, 0];
      storage.create_stream(path, bof.clone()).unwrap();
      assert_eq!(plain_text_source(&storage, source), None);
      bof.resize(4 + usize::from(len), 0);
      bof[6] = 0x10; // Worksheet
      storage.create_or_replace_stream(path, bof.clone()).unwrap();
      assert_eq!(plain_text_source(&storage, source), None);
      bof[6] = 5;
      storage.create_or_replace_stream(path, bof).unwrap();
      assert_eq!(plain_text_source(&storage, source), Some(source));
      storage
        .create_stream(WORD_DOCUMENT_STREAM_PATH, vec![0; 4])
        .unwrap();
      assert_eq!(plain_text_source(&storage, source), None);
    }
  }

  #[test]
  fn windows_936_retains_the_private_use_mappings_of_double_byte_cells() {
    assert_eq!(
      decode_word_dbcs(
        b"\x80\xa2\xe3\xa3\xa0\xa6\xdc\xfe\x50\xfe\x7e\xfe\x80\xfe\xa0",
        encoding_rs::GBK
      ),
      "€\u{e76c}\u{e5e5}\u{e790}\u{e815}\u{e843}\u{e844}\u{e864}"
    );
  }

  #[test]
  fn text_object_boundaries_stay_with_their_source_segment() {
    let text = PlainTextLayout {
      deferred_break: None,
      object_breaks: vec![(0, 9), (1, 3), (1, 5), (1, 7), (2, 0)],
    };
    assert_eq!(text.breaks_in(1, 3..7).collect::<Vec<_>>(), [0, 2]);
    assert_eq!(text.breaks_in(1, 7..12).collect::<Vec<_>>(), [0]);
    assert!(text.breaks_in(1, 0..3).next().is_none());
  }

  #[test]
  fn internal_cr_does_not_consume_a_page_break_in_a_crlf_paragraph() {
    assert!(!hard_break_after_form_feed("\rB", true));
    assert!(hard_break_after_form_feed("\rB", false));
    assert!(hard_break_after_form_feed("\r\r\u{b}B", true));
    assert!(!hard_break_after_form_feed("\r\u{e}B", true));
  }

  #[test]
  fn plain_text_trailing_form_feed_observes_the_last_line() {
    for (count, expected) in [
      (66, Some((6, TrailingBreak::Page))),
      (67, Some((6, TrailingBreak::Wrap))),
      (81, Some((6, TrailingBreak::Wrap))),
      (82, None),
    ] {
      let line = format!("中文\x0c{}", "x".repeat(count));
      assert_eq!(trailing_form_feed(&line), expected);
    }
    for tail in ["", "a-b", "a\\b", "a\0b", "中", "a\tb", "a\rb"] {
      assert_eq!(trailing_form_feed(&format!("中文\x0c{tail}")), None);
    }
    for (cells, tail, action) in [
      (34, "\x7f\x7f", TrailingBreak::Page),
      (34, "\x7f\x15", TrailingBreak::Wrap),
      (34, "--", TrailingBreak::Page),
      (35, "A", TrailingBreak::Wrap),
      (36, "A", TrailingBreak::Page),
    ] {
      let head = "甲".repeat(cells);
      let line = format!("{head}\x0c{tail}");
      assert_eq!(trailing_form_feed(&line), Some((head.len(), action)));
    }
  }

  #[test]
  fn plain_text_dbcs_invalid_pairs_preserve_cell_boundaries() {
    assert_eq!(
      decode_word_dbcs(
        b"\xd6\xd0\x80\x90\x01a\xfd\0\xfd\xaa\xff\x81",
        encoding_rs::GBK
      ),
      "中€?a?\0\u{e413}\u{f8f5}"
    );
    assert_eq!(decode_word_dbcs(b"ABC?\xfe", encoding_rs::GBK), "ABC?");
    assert_eq!(decode_word_dbcs(b"ABC\xfe\x20", encoding_rs::GBK), "ABC?");
    assert_eq!(
      decode_word_dbcs(b"ABC\xfe\x40", encoding_rs::GBK),
      "ABC\u{fa0c}"
    );
  }

  #[test]
  fn plain_text_requires_word_storage_and_unrecognized_unencrypted_header() {
    let mut storage = CompoundFile::new(Version::V3).unwrap();
    let mut bytes = [0; 32];
    storage
      .create_stream(WORD_DOCUMENT_STREAM_PATH, bytes.to_vec())
      .unwrap();
    assert!(plain_text_stream(&storage).is_none());
    storage
      .replace_storage_class_id("/", WORD_DOCUMENT_8)
      .unwrap();
    assert!(plain_text_stream(&storage).is_none());
    storage
      .create_stream(TABLE1_STREAM_PATH, vec![0; 16])
      .unwrap();
    assert_eq!(plain_text_stream(&storage), Some(bytes.as_slice()));
    for (offset, value) in [
      (0, olecfsdk::doc::WORD97_FILE_IDENTIFIER),
      (0, 0xa5dc),
      (2, 0x00c1),
      (10, FibBaseFlags::ENCRYPTED.bits()),
      (10, FibBaseFlags::OBFUSCATED.bits()),
    ] {
      bytes.fill(0);
      bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
      storage
        .create_or_replace_stream(WORD_DOCUMENT_STREAM_PATH, bytes.to_vec())
        .unwrap();
      assert!(plain_text_stream(&storage).is_none());
    }
  }
}
