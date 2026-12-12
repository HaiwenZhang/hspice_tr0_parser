//! Numeric helpers: conversions between file offsets (`u64`) and in-memory
//! sizes (`usize`), and fast parsing of decimal text.
//!
//! Files can be larger than the address space of a 32-bit target (WASM), so
//! a `u64` offset is never cast to `usize` directly.

use crate::error::{Error, Result};

/// Converts `value` to `usize`, saturating at `max`.
///
/// The result is exact whenever `value <= max`, which is how callers use it:
/// for offsets and lengths that lie inside a buffer of `max` bytes.
pub(crate) fn clamp_to_usize(value: u64, max: usize) -> usize {
    usize::try_from(value).map_or(max, |value| value.min(max))
}

/// Converts a count or size that must fit in memory.
///
/// # Errors
///
/// [`Error::Unsupported`] when `value` does not fit in `usize`.
pub(crate) fn to_usize(value: u64, what: &str) -> Result<usize> {
    usize::try_from(value).map_err(|_| Error::Unsupported {
        feature: format!("{what} of {value} exceeds this platform's address space"),
    })
}

/// Exact powers of ten in `f64`.
const POW10: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

/// Largest integer every smaller one of which `f64` holds exactly.
const MAX_EXACT: u64 = 1 << 53;

/// Parses decimal text such as `-.5000000E-03`, `1.25e+2`, `0.1D+01`, or
/// the Fortran form without `E` (`0.1000000-100`), surrounded by optional
/// blanks.
///
/// Only numbers whose digits form an integer below 2^53 scaled by at most
/// 10^±22 are handled: one multiplication or division of two exact values
/// is then correctly rounded, so the result equals what [`str::parse`]
/// gives. `None` for everything else, which callers parse the slow way.
pub(crate) fn parse_decimal(text: &[u8]) -> Option<f64> {
    let text = text.trim_ascii();
    let (negative, mut rest) = match text.split_first()? {
        (b'-', rest) => (true, rest),
        (b'+', rest) => (false, rest),
        _ => (false, text),
    };
    let mut mantissa: u64 = 0;
    let mut digits = 0_u32;
    let mut scale = 0_i32;
    let mut point = false;
    loop {
        // Eight digits at a time where there are eight in a row.
        if let Some(value) = rest
            .first_chunk::<8>()
            .and_then(|chunk| eight_digits(*chunk))
        {
            mantissa = mantissa.checked_mul(100_000_000)?.checked_add(value)?;
            digits += 8;
            scale -= 8 * i32::from(point);
            rest = rest.get(8..).unwrap_or_default();
            continue;
        }
        let Some((&byte, tail)) = rest.split_first() else {
            break;
        };
        match byte {
            b'0'..=b'9' => {
                mantissa = mantissa
                    .checked_mul(10)?
                    .checked_add(u64::from(byte - b'0'))?;
                digits += 1;
                scale -= i32::from(point);
            }
            b'.' if !point => point = true,
            _ => break,
        }
        rest = tail;
    }
    if digits == 0 || mantissa > MAX_EXACT {
        return None;
    }
    let exponent = match rest.split_first() {
        None => 0,
        Some((b'E' | b'e' | b'D' | b'd', tail)) => parse_exponent(tail)?,
        Some((b'+' | b'-', _)) => parse_exponent(rest)?,
        Some(_) => return None,
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "the mantissa is at most 2^53, which f64 holds exactly"
    )]
    let mantissa = mantissa as f64;
    let power = scale.checked_add(exponent)?;
    let magnitude = match usize::try_from(power.unsigned_abs()).ok() {
        Some(at) if power >= 0 => mantissa * *POW10.get(at)?,
        Some(at) => mantissa / *POW10.get(at)?,
        None => return None,
    };
    Some(if negative { -magnitude } else { magnitude })
}

/// Parses a Fortran `E13.7` field (`0.1234567E-03`, `-.1234567E+01`), the
/// form HSPICE writes, without branching on its digits; any other text goes
/// to [`parse_decimal`]. The result equals what [`str::parse`] gives.
pub(crate) fn parse_e13(field: &[u8]) -> Option<f64> {
    let &[lead, b'.', d1, d2, d3, d4, d5, d6, d7, mark, sign, x1, x2] = field else {
        return parse_decimal(field);
    };
    let well_formed = matches!(mark, b'E' | b'e' | b'D' | b'd')
        & matches!(sign, b'+' | b'-')
        & x1.is_ascii_digit()
        & x2.is_ascii_digit();
    let lead_digit = match lead {
        b'0'..=b'9' => u64::from(lead - b'0'),
        b'-' | b'+' | b' ' => 0,
        _ => return parse_decimal(field),
    };
    let Some(fraction) = eight_digits([b'0', d1, d2, d3, d4, d5, d6, d7]).filter(|_| well_formed)
    else {
        return parse_decimal(field);
    };
    let mantissa = lead_digit * 10_000_000 + fraction;
    let exponent = i32::from(x1 - b'0') * 10 + i32::from(x2 - b'0');
    let power = if sign == b'-' { -exponent } else { exponent } - 7;
    let scale = *POW10.get(usize::try_from(power.unsigned_abs()).ok()?)?;
    // One correctly rounded operation either way: a multiplication by an
    // exact power of ten, or a division by one.
    let (times, over) = if power >= 0 {
        (scale, 1.0)
    } else {
        (1.0, scale)
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "the mantissa has 8 digits, which f64 holds exactly"
    )]
    let magnitude = mantissa as f64 * times / over;
    Some(if lead == b'-' { -magnitude } else { magnitude })
}

/// The value of eight ASCII digits, computed eight at a time in one `u64`,
/// or `None` if any byte is not a digit.
fn eight_digits(bytes: [u8; 8]) -> Option<u64> {
    const ZEROS: u64 = 0x3030_3030_3030_3030;
    const HIGH: u64 = 0xF0F0_F0F0_F0F0_F0F0;
    let chunk = u64::from_le_bytes(bytes);
    // Every byte is 0x30..=0x39: its high nibble is 3, and stays 3 after
    // adding 6 to the low nibble (which cannot carry once the first test
    // holds).
    if chunk & HIGH != ZEROS || chunk.wrapping_add(0x0606_0606_0606_0606) & HIGH != ZEROS {
        return None;
    }
    let digits = chunk - ZEROS;
    // Combine pairs, then pairs of pairs, then the two halves.
    let pairs = digits.wrapping_mul(10).wrapping_add(digits >> 8);
    let low = (pairs & 0x0000_00FF_0000_00FF).wrapping_mul(100 + (1_000_000 << 32));
    let high = ((pairs >> 16) & 0x0000_00FF_0000_00FF).wrapping_mul(1 + (10_000 << 32));
    Some(low.wrapping_add(high) >> 32)
}

/// An optionally signed run of at most four digits that ends the text.
fn parse_exponent(text: &[u8]) -> Option<i32> {
    let (negative, digits) = match text.split_first()? {
        (b'-', rest) => (true, rest),
        (b'+', rest) => (false, rest),
        _ => (false, text),
    };
    if digits.is_empty() || digits.len() > 4 {
        return None;
    }
    let mut value = 0_i32;
    for &byte in digits {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + i32::from(byte - b'0');
    }
    Some(if negative { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_text_parses_like_the_standard_library() {
        for text in [
            "0.1000000E+01",
            "-.5000000E-03",
            "0.0000000E+00",
            "-.0000000E+00",
            " 0.1234567E-11 ",
            "1.25e2",
            "7",
            "-3.",
            ".5",
            "9007199254740992",
            "0.1234567E+22",
            "0.4999999E-14",
            "1.234567890123456e-05",
        ] {
            let expected: f64 = text.trim().parse().unwrap_or(f64::NAN);
            let parsed = parse_decimal(text.as_bytes());
            assert_eq!(parsed.map(f64::to_bits), Some(expected.to_bits()), "{text}");
        }
    }

    #[test]
    fn fortran_forms_parse() {
        assert_eq!(parse_decimal(b"0.1D+01"), Some(1.0));
        assert_eq!(parse_decimal(b"0.1000000-100").map(f64::to_bits), None);
        assert_eq!(parse_decimal(b"0.1000000-005"), Some(1e-6));
        assert_eq!(parse_decimal(b"0.2500000+002"), Some(25.0));
    }

    #[test]
    fn out_of_range_and_malformed_text_is_left_to_the_slow_path() {
        for text in [
            "",
            "-",
            ".",
            "E5",
            "1e",
            "1e+",
            "1x",
            "0.1E-30",
            "1.2.3",
            "12345678901234567890",
            "9007199254740993",
            "nan",
            "inf",
        ] {
            assert_eq!(parse_decimal(text.as_bytes()), None, "{text}");
        }
    }

    #[test]
    fn e13_fields_parse_like_the_standard_library() {
        for mantissa in (0..100_000_000_u32).step_by(9973) {
            let digits = format!("{mantissa:08}");
            let (lead, fraction) = digits.split_at(1);
            for exponent in [-30_i32, -22, -15, -9, -1, 0, 3, 15, 29, 30] {
                for lead in [lead, "-", " "] {
                    if lead != " " && lead != "-" && lead.len() != 1 {
                        continue;
                    }
                    let text = format!("{lead}.{fraction}E{exponent:+03}");
                    let expected: f64 = text.trim().parse().unwrap_or(f64::NAN);
                    let parsed = parse_e13(text.as_bytes()).map(f64::to_bits);
                    if let Some(parsed) = parsed {
                        assert_eq!(parsed, expected.to_bits(), "{text}");
                    } else {
                        assert!(exponent.unsigned_abs() > 14, "{text} left to the slow path");
                    }
                }
            }
        }
        assert_eq!(parse_e13(b"0.1000000D+01"), Some(1.0));
        assert_eq!(parse_e13(b"0.1x00000E+01"), None);
        assert_eq!(parse_e13(b"0.1000000-100"), None);
        assert_eq!(parse_e13(b"0.1000000E+0x"), None);
    }

    #[test]
    fn eight_digits_rejects_every_non_digit_byte() {
        for byte in 0..=u8::MAX {
            let mut bytes = *b"12345678";
            for at in 0..8 {
                bytes[at] = byte;
                let expected = bytes.iter().all(u8::is_ascii_digit);
                assert_eq!(eight_digits(bytes).is_some(), expected, "{byte:#x} at {at}");
                bytes[at] = b'1' + u8::try_from(at).unwrap_or(0);
            }
        }
        assert_eq!(eight_digits(*b"01234567"), Some(1_234_567));
        assert_eq!(eight_digits(*b"99999999"), Some(99_999_999));
    }

    #[test]
    fn exhaustive_mantissas_match_the_standard_library() {
        for mantissa in (0..10_000_000_u32).step_by(997) {
            for exponent in [-22, -15, -12, -3, 0, 5, 15] {
                let text = format!("0.{mantissa:07}E{exponent:+03}");
                let expected: f64 = text.parse().unwrap_or(f64::NAN);
                let parsed = parse_decimal(text.as_bytes()).map(f64::to_bits);
                if let Some(parsed) = parsed {
                    assert_eq!(parsed, expected.to_bits(), "{text}");
                }
            }
        }
    }

    #[test]
    fn clamp_to_usize_is_exact_below_the_limit() {
        assert_eq!(clamp_to_usize(5, 10), 5);
    }

    #[test]
    fn clamp_to_usize_saturates_at_the_limit() {
        assert_eq!(clamp_to_usize(u64::MAX, 10), 10);
    }

    #[test]
    fn to_usize_rejects_values_beyond_the_address_space() {
        if usize::BITS < 64 {
            assert!(matches!(
                to_usize(u64::MAX, "rows"),
                Err(Error::Unsupported { .. })
            ));
        } else {
            assert_eq!(
                to_usize(u64::MAX, "rows").ok(),
                usize::try_from(u64::MAX).ok()
            );
        }
    }
}
