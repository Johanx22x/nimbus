// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Natural sort order for page names: `page2` before `page10`.

use std::cmp::Ordering;

/// Compares two names in natural order.
///
/// Runs of ASCII digits compare by numeric value, of any length, and the
/// rest compares case-insensitively. Ties fall back to fewer leading zeros
/// first, then to the raw bytes, so the order is total and only equal
/// strings compare equal.
///
/// ```
/// use std::cmp::Ordering;
/// assert_eq!(reader::natural_cmp("page2", "page10"), Ordering::Less);
/// assert_eq!(reader::natural_cmp("Page 3", "page 3a"), Ordering::Less);
/// ```
#[must_use]
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    let mut zeros_tiebreak = Ordering::Equal;
    loop {
        match (x.first(), y.first()) {
            (None, None) => break,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(cx), Some(cy)) if cx.is_ascii_digit() && cy.is_ascii_digit() => {
                let (dx, rx) = split_digits(x);
                let (dy, ry) = split_digits(y);
                let (vx, vy) = (trim_zeros(dx), trim_zeros(dy));
                let by_value = vx.len().cmp(&vy.len()).then_with(|| vx.cmp(vy));
                if by_value != Ordering::Equal {
                    return by_value;
                }
                if zeros_tiebreak == Ordering::Equal {
                    zeros_tiebreak = dx.len().cmp(&dy.len());
                }
                (x, y) = (rx, ry);
            }
            _ => {
                let (cx, rx) = next_char(x);
                let (cy, ry) = next_char(y);
                let by_char = fold(cx).cmp(&fold(cy));
                if by_char != Ordering::Equal {
                    return by_char;
                }
                (x, y) = (rx, ry);
            }
        }
    }
    zeros_tiebreak.then_with(|| a.cmp(b))
}

fn split_digits(s: &[u8]) -> (&[u8], &[u8]) {
    let end = s
        .iter()
        .position(|c| !c.is_ascii_digit())
        .unwrap_or(s.len());
    s.split_at(end)
}

fn trim_zeros(digits: &[u8]) -> &[u8] {
    let start = digits
        .iter()
        .position(|&c| c != b'0')
        .unwrap_or(digits.len());
    &digits[start..]
}

/// Splits off one character; the input is always valid UTF-8 because it
/// comes from a `&str` and digit runs are ASCII.
fn next_char(s: &[u8]) -> (char, &[u8]) {
    let len = match s[0] {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
    .min(s.len());
    let c = std::str::from_utf8(&s[..len])
        .ok()
        .and_then(|t| t.chars().next())
        .unwrap_or(char::REPLACEMENT_CHARACTER);
    (c, &s[len..])
}

/// Case folding for comparison: the first char of the lowercase form.
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

#[cfg(test)]
mod tests {
    use super::natural_cmp;
    use proptest::prelude::*;
    use std::cmp::Ordering;

    #[test]
    fn numbers_compare_by_value() {
        let mut names = vec!["page10", "page2", "page1", "page002", "page20", "Page3"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            ["page1", "page2", "page002", "Page3", "page10", "page20"]
        );
    }

    #[test]
    fn huge_digit_runs_do_not_overflow() {
        let a = "p99999999999999999999999999999998";
        let b = "p99999999999999999999999999999999";
        assert_eq!(natural_cmp(a, b), Ordering::Less);
    }

    #[test]
    fn non_ascii_text_is_compared() {
        assert_eq!(natural_cmp("頁2", "頁10"), Ordering::Less);
        assert_eq!(natural_cmp("É1", "é1"), Ordering::Less);
    }

    proptest! {
        #[test]
        fn equal_only_when_identical(a in "\\PC{0,12}", b in "\\PC{0,12}") {
            prop_assert_eq!(natural_cmp(&a, &b) == Ordering::Equal, a == b);
        }

        #[test]
        fn antisymmetric(a in "[a-c0-9 ]{0,8}", b in "[a-c0-9 ]{0,8}") {
            prop_assert_eq!(natural_cmp(&a, &b), natural_cmp(&b, &a).reverse());
        }

        #[test]
        fn transitive(mut v in prop::collection::vec("[aA0-9.]{0,6}", 3)) {
            v.sort_by(|a, b| natural_cmp(a, b));
            prop_assert_ne!(natural_cmp(&v[0], &v[1]), Ordering::Greater);
            prop_assert_ne!(natural_cmp(&v[1], &v[2]), Ordering::Greater);
            prop_assert_ne!(natural_cmp(&v[0], &v[2]), Ordering::Greater);
        }

        #[test]
        fn numeric_order_matches_integers(n in 0u64..1_000_000, m in 0u64..1_000_000) {
            let (a, b) = (format!("p{n}.png"), format!("p{m}.png"));
            prop_assert_eq!(natural_cmp(&a, &b), n.cmp(&m));
        }
    }
}
