// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sizes as feeds write them: a plain byte count (`734003200`) or a number
//! with a unit (`700 MB`, `1.5 GiB`).

/// Parses a size in bytes. Accepts a non-negative decimal number with up
/// to nine fractional digits, optionally followed by a unit: `B`, `KB`,
/// `MB`, `GB`, `TB` (powers of 1000), `KiB`, `MiB`, `GiB`, `TiB` (powers
/// of 1024), case-insensitive. `K`, `M`, `G` and `T` alone are read as
/// powers of 1024, as most feeds that use them mean.
///
/// Fractions of a byte are dropped. Negative numbers, exponents, unknown
/// units and values over [`u64::MAX`] give `None`.
#[must_use]
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() || text.len() > 64 {
        return None;
    }
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ','))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    // A comma is read only as a thousands separator (`1,048,576`); a
    // decimal comma (`1,5`) is ambiguous and refused.
    if number.contains(',') {
        let whole = number.split('.').next().unwrap_or(number);
        let mut groups = whole.split(',');
        let first = groups.next().unwrap_or("");
        let fraction_comma = number.split('.').nth(1).is_some_and(|f| f.contains(','));
        if fraction_comma || first.is_empty() || first.len() > 3 || groups.any(|g| g.len() != 3) {
            return None;
        }
    }
    let number = number.replace(',', "");
    let multiplier = unit_multiplier(unit.trim())?;
    let (whole, fraction) = number.split_once('.').unwrap_or((&number, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    if fraction.len() > 9 || fraction.contains('.') {
        return None;
    }
    let whole: u128 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let scale = 10u128.pow(u32::try_from(fraction.len()).ok()?);
    let fraction: u128 = if fraction.is_empty() {
        0
    } else {
        fraction.parse().ok()?
    };
    let bytes = whole
        .checked_mul(multiplier)?
        .checked_add(fraction.checked_mul(multiplier)? / scale)?;
    u64::try_from(bytes).ok()
}

fn unit_multiplier(unit: &str) -> Option<u128> {
    const UNITS: [(&str, u128); 16] = [
        ("", 1),
        ("b", 1),
        ("bytes", 1),
        ("kb", 1000),
        ("mb", 1000_u128.pow(2)),
        ("gb", 1000_u128.pow(3)),
        ("tb", 1000_u128.pow(4)),
        ("kib", 1024),
        ("mib", 1024_u128.pow(2)),
        ("gib", 1024_u128.pow(3)),
        ("tib", 1024_u128.pow(4)),
        ("k", 1024),
        ("m", 1024_u128.pow(2)),
        ("g", 1024_u128.pow(3)),
        ("t", 1024_u128.pow(4)),
        ("byte", 1),
    ];
    let unit = unit.to_ascii_lowercase();
    UNITS
        .iter()
        .find(|(name, _)| *name == unit)
        .map(|&(_, multiplier)| multiplier)
}

#[cfg(test)]
mod tests {
    use super::parse_size;

    #[test]
    fn plain_and_unit_sizes() {
        assert_eq!(parse_size("734003200"), Some(734_003_200));
        assert_eq!(parse_size(" 1,048,576 "), Some(1_048_576));
        assert_eq!(parse_size("700 MB"), Some(700_000_000));
        assert_eq!(parse_size("700MiB"), Some(734_003_200));
        assert_eq!(parse_size("1.5 GiB"), Some(1_610_612_736));
        assert_eq!(parse_size("0.5 kib"), Some(512));
        assert_eq!(parse_size(".5 KiB"), Some(512));
        assert_eq!(parse_size("2 T"), Some(2 * 1024_u64.pow(4)));
        assert_eq!(parse_size("12 B"), Some(12));
    }

    #[test]
    fn refuses_what_is_not_a_size() {
        for bad in [
            "",
            " ",
            ".",
            "-5",
            "1,5 GB",
            "1.5,000",
            ",100",
            "1e9",
            "1.2.3",
            "5 parsecs",
            "NaN",
            "inf",
            "1.0000000001 GB",
            "99999999999999999999999",
        ] {
            assert_eq!(parse_size(bad), None, "{bad:?}");
        }
        assert_eq!(parse_size("18446744073709551615"), Some(u64::MAX));
        assert_eq!(parse_size("18446744073709551616"), None);
        assert_eq!(parse_size("17000000 TiB"), None);
    }
}
