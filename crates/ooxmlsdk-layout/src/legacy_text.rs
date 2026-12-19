// Windows CP936 retains private-use cells that GB18030 and the web GBK
// decoder reassign. Compare the source pair before Unicode conversion,
// since the single-byte euro sign and the ideographic space are distinct.
fn windows_936_private_pair(pair: u16) -> Option<char> {
  let value = match pair {
    0xa2e3 => 0xe76c,
    0xa3a0 => 0xe5e5,
    0xa6d9..=0xa6df => 0xe78d + (pair - 0xa6d9),
    0xa6ec..=0xa6ed => 0xe794 + (pair - 0xa6ec),
    0xa6f3 => 0xe796,
    0xa8bc => 0xe7c7,
    0xa8bf => 0xe7c8,
    0xa989..=0xa995 => 0xe7e7 + (pair - 0xa989),
    0xfe50..=0xfe7e => 0xe815 + (pair - 0xfe50),
    0xfe80..=0xfea0 => 0xe844 + (pair - 0xfe80),
    _ => return None,
  };
  char::from_u32(u32::from(value))
}

pub(crate) fn decode_word_dbcs(bytes: &[u8], encoding: &'static encoding_rs::Encoding) -> String {
  decode_dbcs(bytes, encoding, TextSource::Word)
}

#[derive(Clone, Copy)]
pub(crate) enum TextSource {
  Word,
  ExcelText,
  Biff5,
}

impl TextSource {
  pub(crate) fn decode_ansi(self, bytes: &[u8], code_page: u16) -> Option<String> {
    let encoding = match code_page {
      936 => encoding_rs::GBK,
      932 => encoding_rs::SHIFT_JIS,
      page => return olecfsdk::common::CodePage(page).decode(bytes).ok(),
    };
    Some(decode_dbcs(bytes, encoding, self))
  }
}

// Word leaves the NUL after an invalid lead byte to occupy its own cell.
// Excel consumes the whole pair before splitting rows and drops lone NULs.
fn decode_dbcs(
  mut bytes: &[u8],
  encoding: &'static encoding_rs::Encoding,
  source: TextSource,
) -> String {
  let japanese = encoding == encoding_rs::SHIFT_JIS;
  let replacement = if japanese { '・' } else { '?' };
  let mut text = String::with_capacity(bytes.len());
  while let Some((&first, rest)) = bytes.split_first() {
    match first {
      0..=0x7f => text.push(char::from(first)),
      0x80 if japanese => text.push('\u{80}'),
      0xa0 if japanese => text.push('\u{f8f0}'),
      0xa1..=0xdf if japanese => {
        text.push(char::from_u32(0xff61 + u32::from(first - 0xa1)).unwrap())
      }
      0xfd..=0xff if japanese => {
        text.push(char::from_u32(0xf8f1 + u32::from(first - 0xfd)).unwrap())
      }
      0x80 => text.push('€'),
      0xff => text.push('\u{f8f5}'),
      // Excel pads an incomplete BIFF5 string with a space. The plain
      // text converters discard the final unpaired lead byte.
      _ if rest.is_empty() => {
        if matches!(source, TextSource::Biff5) {
          text.push(' ');
        }
        break;
      }
      _ if matches!(source, TextSource::Word) && rest[0] == 0 => text.push(replacement),
      _ => {
        if !japanese
          && let Some(cell) = windows_936_private_pair(u16::from_be_bytes([first, rest[0]]))
        {
          text.push(cell);
        } else if let Some(pair) =
          encoding.decode_without_bom_handling_and_without_replacement(&bytes[..2])
        {
          text.push_str(&pair);
        } else {
          text.push(replacement);
        }
        bytes = &rest[1..];
        continue;
      }
    }
    bytes = rest;
  }
  text
}

#[cfg(test)]
mod tests {
  use super::TextSource;

  #[test]
  fn incomplete_dbcs_leads_are_padded_only_in_length_delimited_biff_strings() {
    let bytes = b"\xd0!A\xef\xecB\xe5\xf5XY\xf2";
    let decode = |source: TextSource| source.decode_ansi(bytes, 936).unwrap();
    assert_eq!(decode(TextSource::Biff5), "?A镬B艴XY ");
    assert_eq!(decode(TextSource::ExcelText), "?A镬B艴XY");
    assert_eq!(decode(TextSource::Word), "?A镬B艴XY");
  }
}
