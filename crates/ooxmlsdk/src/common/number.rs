//! Decimal conversions shared by schema values and units. The XML layer is
//! responsible for decoding references and reporting field diagnostics.

macro_rules! integer_parser {
  ($name:ident, $ty:ty, $signed:literal) => {
    #[inline]
    pub(crate) fn $name(value: &[u8]) -> Option<$ty> {
      let (negative, digits) = match value {
        [b'-', rest @ ..] if $signed => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, value),
      };
      if digits.is_empty() {
        return None;
      }
      // Accumulate negative values directly to handle MIN without negation.
      let mut parsed: $ty = 0;
      for &byte in digits {
        let digit = byte.wrapping_sub(b'0');
        if digit > 9 {
          return None;
        }
        let shifted = parsed.checked_mul(10)?;
        parsed = if negative {
          shifted.checked_sub(digit as $ty)?
        } else {
          shifted.checked_add(digit as $ty)?
        };
      }
      Some(parsed)
    }
  };
}

integer_parser!(parse_u8_bytes, u8, false);
integer_parser!(parse_i8_bytes, i8, true);
integer_parser!(parse_u16_bytes, u16, false);
integer_parser!(parse_i16_bytes, i16, true);
integer_parser!(parse_u32_bytes, u32, false);
integer_parser!(parse_i32_bytes, i32, true);
integer_parser!(parse_u64_bytes, u64, false);
integer_parser!(parse_i64_bytes, i64, true);

const POW10: [u64; 16] = {
  let mut powers = [1; 16];
  let mut i = 1;
  while i < powers.len() {
    powers[i] = powers[i - 1] * 10;
    i += 1;
  }
  powers
};

// Only accept digits and an optional sign and decimal point here. With at
// most 15 digits (7 for f32), both operands are exactly representable, so
// division rounds just once in the destination precision.
#[inline]
fn short_decimal(value: &[u8], limit: usize) -> Option<(u64, usize, bool)> {
  if value.len() > limit + 2 {
    return None;
  }
  let (negative, bytes) = match value {
    [b'-', rest @ ..] => (true, rest),
    [b'+', rest @ ..] => (false, rest),
    _ => (false, value),
  };
  let mut mantissa = 0u64;
  let mut point = None;
  for (i, &byte) in bytes.iter().enumerate() {
    let digit = byte.wrapping_sub(b'0');
    if digit <= 9 {
      mantissa = mantissa * 10 + u64::from(digit);
    } else if byte == b'.' && point.is_none() {
      point = Some(i);
    } else {
      return None;
    }
  }
  let digits = bytes.len() - usize::from(point.is_some());
  if digits == 0 || digits > limit {
    return None;
  }
  Some((mantissa, point.map_or(0, |i| digits - i), negative))
}

macro_rules! float_codec {
  ($parse:ident, $write:ident, $ty:ty, $limit:literal) => {
    pub(crate) fn $parse(value: &[u8]) -> Option<$ty> {
      let Some((mantissa, scale, negative)) = short_decimal(value, $limit) else {
        return std::str::from_utf8(value).ok()?.parse().ok();
      };
      let mut n = mantissa as $ty;
      if scale != 0 {
        n /= POW10[scale] as $ty;
      }
      Some(if negative { -n } else { n })
    }

    pub(crate) fn $write(writer: &mut impl std::io::Write, value: $ty) -> std::io::Result<()> {
      if value.is_finite() {
        writer.write_all(zmij::Buffer::new().format_finite(value).as_bytes())
      } else if value.is_nan() {
        writer.write_all(b"NaN")
      } else if value.is_sign_negative() {
        writer.write_all(b"-INF")
      } else {
        writer.write_all(b"INF")
      }
    }
  };
}

float_codec!(parse_f32_bytes, write_f32_value, f32, 7);
float_codec!(parse_f64_bytes, write_f64_value, f64, 15);

#[inline]
pub(crate) fn write_integer_value<I: itoa::Integer + Into<i128>>(
  writer: &mut impl std::io::Write,
  value: I,
) -> std::io::Result<()> {
  let n = value.into();
  if (0..=9).contains(&n) {
    return writer.write_all(&[b'0' + n as u8]);
  }
  write_decimal(writer, value)
}

// Keep the single-digit case inline without instantiating the formatter in
// every generated writer that emits an integer attribute.
#[inline(never)]
fn write_decimal(
  writer: &mut impl std::io::Write,
  value: impl itoa::Integer,
) -> std::io::Result<()> {
  writer.write_all(itoa::Buffer::new().format(value).as_bytes())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn signed_minima_and_overflows() {
    assert_eq!(parse_i8_bytes(b"-128"), Some(i8::MIN));
    assert_eq!(parse_i32_bytes(b"-2147483648"), Some(i32::MIN));
    assert_eq!(parse_i64_bytes(b"-9223372036854775808"), Some(i64::MIN));
    assert_eq!(parse_u64_bytes(b"+18446744073709551615"), Some(u64::MAX));
    assert_eq!(parse_u64_bytes(b"18446744073709551616"), None);
    assert_eq!(parse_i64_bytes(b"9223372036854775808"), None);
    assert_eq!(parse_i16_bytes(b"-32769"), None);
    assert_eq!(parse_u8_bytes(b"-0"), None);
    for bytes in [b"".as_slice(), b"+", b"-", b" 2", b"2 ", b"1.0", b"\xff"] {
      assert_eq!(parse_i32_bytes(bytes), None);
    }
  }

  #[test]
  fn decimals_round_once_in_the_destination_precision() {
    for text in [
      "0",
      "-0.0",
      "1.",
      "-.0000001",
      "+0012.345",
      "0000000000000000",
      "999999.9",
      "99999999999999.9",
      "9007199254740993",
      "1e400",
      "5e-324",
      "1.00000005960464477539062500001",
      "1.00000000000000011102230246251565404236316680908203125",
      "INF",
      "-INF",
      "",
      ".",
      "-.",
      "+",
      "--2",
      "1..0",
      "1e",
      " 2",
      "3,4",
    ] {
      assert_eq!(
        parse_f32_bytes(text.as_bytes()).map(f32::to_bits),
        text.parse::<f32>().ok().map(f32::to_bits),
        "{text}"
      );
      assert_eq!(
        parse_f64_bytes(text.as_bytes()).map(f64::to_bits),
        text.parse::<f64>().ok().map(f64::to_bits),
        "{text}"
      );
    }
  }

  #[test]
  fn schema_float_spellings_and_signed_zero() {
    let mut out = Vec::new();
    for (value, expected) in [
      (f64::NAN, "NaN"),
      (f64::INFINITY, "INF"),
      (f64::NEG_INFINITY, "-INF"),
      (-0.0, "-0.0"),
    ] {
      out.clear();
      write_f64_value(&mut out, value).unwrap();
      assert_eq!(out, expected.as_bytes());
      out.clear();
      write_f32_value(&mut out, value as f32).unwrap();
      assert_eq!(out, expected.as_bytes());
    }
  }
}
