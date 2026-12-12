//! Fast float formatting that matches `Display` exactly.
//!
//! `ryu` finds shortest round-trip digits like the standard library does,
//! about three times faster, but lays them out differently: it uses an
//! exponent for large and small values, and when a value lies exactly
//! halfway between two shortest candidates it picks the even one, where
//! `Display` picks the larger. [`push`] takes ryu's digits, moves an exact
//! tie up, and lays the digits out as `Display` does.

/// A float `ryu` can format, split into its exact binary parts.
pub(crate) trait Float: ryu::Float {
    /// The value's magnitude as `mantissa × 2^exponent`.
    fn parts(self) -> (u64, i32);
}

impl Float for f32 {
    fn parts(self) -> (u64, i32) {
        let bits = self.to_bits();
        let fraction = u64::from(bits & 0x007f_ffff);
        match (bits >> 23) & 0xff {
            0 => (fraction, -149),
            exponent => (
                fraction | 1 << 23,
                i32::try_from(exponent).unwrap_or(0) - 150,
            ),
        }
    }
}

impl Float for f64 {
    fn parts(self) -> (u64, i32) {
        let bits = self.to_bits();
        let fraction = bits & 0x000f_ffff_ffff_ffff;
        match (bits >> 52) & 0x7ff {
            0 => (fraction, -1074),
            exponent => (
                fraction | 1 << 52,
                i32::try_from(exponent).unwrap_or(0) - 1075,
            ),
        }
    }
}

/// Most significant digits ryu prints, with room to spare.
const MAX_DIGITS: usize = 32;

/// Appends `value` as `format!("{value}")` would.
pub(crate) fn push<F: Float>(text: &mut Vec<u8>, buffer: &mut ryu::Buffer, value: F) {
    let shortest = buffer.format(value).as_bytes();
    let (negative, unsigned) = match shortest.split_first() {
        Some((b'-', rest)) => (true, rest),
        _ => (false, shortest),
    };
    if !unsigned.first().is_some_and(u8::is_ascii_digit) {
        // `NaN`, `inf` and `-inf` are spelled the same by both.
        text.extend_from_slice(shortest);
        return;
    }
    let (mantissa, exponent) = match unsigned.iter().position(|&byte| byte == b'e') {
        Some(at) => {
            let (mantissa, exponent) = unsigned.split_at(at);
            (
                mantissa,
                parse_exponent(exponent.get(1..).unwrap_or_default()),
            )
        }
        None => (unsigned, 0),
    };
    // Digits without the point, and where the point falls among them.
    let mut digits = [0_u8; MAX_DIGITS];
    let mut count = 0;
    let mut point = None;
    for &byte in mantissa {
        if byte == b'.' {
            point = Some(count);
        } else if let Some(slot) = digits.get_mut(count) {
            *slot = byte;
            count += 1;
        }
    }
    let point = to_i64(point.unwrap_or(count)) + exponent;
    let leading = digits
        .get(..count)
        .unwrap_or_default()
        .iter()
        .take_while(|&&digit| digit == b'0')
        .count();
    let trailing = digits
        .get(leading..count)
        .unwrap_or_default()
        .iter()
        .rev()
        .take_while(|&&digit| digit == b'0')
        .count();
    let digits = digits
        .get_mut(leading..count - trailing)
        .unwrap_or_default();
    if negative {
        text.push(b'-');
    }
    if digits.is_empty() {
        text.push(b'0');
        return;
    }
    // The value is `0.digits × 10^point`, or `digits × 10^(point - len)`.
    let point = point - to_i64(leading);
    let len = to_i64(digits.len());
    let (binary, power) = value.parts();
    if is_midpoint(binary, power, digits, point - len) {
        // ryu kept the even lower candidate; `Display` rounds the tie up.
        // The lower digit is even, so this never carries.
        if let Some(last) = digits.last_mut() {
            *last += 1;
        }
    }
    let digits = &*digits;
    if point <= 0 {
        text.extend_from_slice(b"0.");
        zeros(text, -point);
        text.extend_from_slice(digits);
    } else if point >= len {
        text.extend_from_slice(digits);
        zeros(text, point - len);
    } else {
        let (whole, fraction) = digits.split_at(usize::try_from(point).unwrap_or(0));
        text.extend_from_slice(whole);
        text.push(b'.');
        text.extend_from_slice(fraction);
    }
}

/// Whether `mantissa × 2^power` lies exactly halfway between
/// `digits × 10^exponent` and the next number with as many digits, that
/// is, equals `(10 × digits + 5) × 10^(exponent - 1)`.
///
/// That midpoint is `N × 5^q × 2^q` with an odd `N`, so it equals
/// `m × 2^k` (with `m` odd) only if `k = q` and the odd parts match.
fn is_midpoint(mantissa: u64, power: i32, digits: &[u8], exponent: i64) -> bool {
    if mantissa == 0 {
        return false;
    }
    let shift = mantissa.trailing_zeros();
    let odd = mantissa >> shift;
    let exponent = exponent - 1;
    if i64::from(power) + i64::from(shift) != exponent {
        return false;
    }
    let midpoint = digits
        .iter()
        .try_fold(0_u64, |value, &digit| {
            value
                .checked_mul(10)?
                .checked_add(u64::from(digit.wrapping_sub(b'0')))
        })
        .and_then(|value| value.checked_mul(10)?.checked_add(5));
    let five = u32::try_from(exponent.unsigned_abs())
        .ok()
        .and_then(|power| 5_u64.checked_pow(power));
    let (Some(midpoint), Some(five)) = (midpoint, five) else {
        // Too large for 64 bits, while the mantissa fits: not equal.
        return false;
    };
    if exponent >= 0 {
        midpoint.checked_mul(five) == Some(odd)
    } else {
        odd.checked_mul(five) == Some(midpoint)
    }
}

/// Parses ryu's exponent: an optional `-` and decimal digits.
fn parse_exponent(text: &[u8]) -> i64 {
    let (sign, digits) = match text.split_first() {
        Some((b'-', rest)) => (-1, rest),
        _ => (1, text),
    };
    sign * digits.iter().fold(0_i64, |value, &digit| {
        value * 10 + i64::from(digit.wrapping_sub(b'0'))
    })
}

/// A digit count as a signed position; counts never exceed `MAX_DIGITS`.
fn to_i64(count: usize) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

/// Appends `count` zero digits.
fn zeros(text: &mut Vec<u8>, count: i64) {
    let count = usize::try_from(count).unwrap_or(0);
    text.resize(text.len() + count, b'0');
}

#[cfg(test)]
mod tests {
    use super::{push, Float};

    fn same_as_display<F: Float + std::fmt::Display>(values: impl IntoIterator<Item = F>) {
        let mut buffer = ryu::Buffer::new();
        let mut text = Vec::new();
        for value in values {
            text.clear();
            push(&mut text, &mut buffer, value);
            assert_eq!(String::from_utf8_lossy(&text), value.to_string());
        }
    }

    #[test]
    fn special_f32_values_match_display() {
        same_as_display([
            0.0,
            -0.0,
            1.0,
            -1.5,
            0.1,
            1e-7,
            1.234_567e-30,
            f32::MIN_POSITIVE,
            f32::from_bits(1),
            f32::MAX,
            f32::MIN,
            16_777_216.0,
            1e10,
            123_456.79,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ]);
    }

    #[test]
    fn special_f64_values_match_display() {
        same_as_display([
            0.0,
            -0.0,
            1.0,
            0.3,
            1e-300,
            5e-324,
            f64::MAX,
            f64::MIN_POSITIVE,
            9_007_199_254_740_993.0,
            1e15,
            1e16,
            1e21,
            1e22,
            123.456,
            f64::NAN,
            f64::NEG_INFINITY,
        ]);
    }

    #[test]
    fn exact_ties_round_up_like_display() {
        // 0.00244140625, its negation, 2097154.25 and 0.126953125.
        same_as_display([0x3b20_0000, 0xbb20_0000, 0x4a00_0009, 0x3e02_0000].map(f32::from_bits));
        // 2^-25 and 1.0728836059570312e-6 (= 9 × 2^-23).
        same_as_display(
            [
                0x3e60_0000_0000_0000,
                0x3eb2_0000_0000_0000,
                0xbec5_0000_0000_0000,
            ]
            .map(f64::from_bits),
        );
    }

    #[test]
    fn spread_of_f32_bit_patterns_matches_display() {
        same_as_display((0..=u32::MAX).step_by(65_521).map(f32::from_bits));
    }

    #[test]
    fn spread_of_f64_bit_patterns_matches_display() {
        same_as_display(
            (0..=u64::MAX)
                .step_by(0x0000_3fff_ffff_fffb)
                .map(f64::from_bits),
        );
    }

    #[test]
    fn f64_values_with_short_mantissas_match_display() {
        // Exact ties need few significant bits; cover them at every scale,
        // subnormals included.
        let normal = (0_u64..0x7ff).flat_map(|exponent| {
            (0_u64..64).map(move |top| f64::from_bits(exponent << 52 | top << 46))
        });
        let subnormal =
            (0_u32..52).flat_map(|shift| (1_u64..64).map(move |low| f64::from_bits(low << shift)));
        same_as_display(normal.chain(subnormal));
    }
}
