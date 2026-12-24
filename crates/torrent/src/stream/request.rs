// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Request head and `Range` parsing for the stream server, kept apart from
//! the sockets so that it can be tested and fuzzed (`stream_request`) on
//! its own.
//!
//! Parsing is strict: the only client is mpv, which sends a short,
//! well-formed HTTP/1.1 head, so anything unusual is refused rather than
//! interpreted. Every byte of the head must be visible ASCII, a space or a
//! tab, and lines end in CRLF; no folded lines, no bare CR or LF, no
//! whitespace before a header's colon, exactly one `Host`, at most one
//! `Range`, and no request body.

/// The largest request head accepted, request line, headers and the blank
/// line included. Anything longer is answered with 431.
pub const MAX_HEAD: usize = 16 * 1024;

/// The most header lines a head may hold.
pub const MAX_HEADERS: usize = 64;

/// The request methods the server answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// `GET`: the head and the body.
    Get,
    /// `HEAD`: the head only.
    Head,
}

/// A parsed request head. The strings borrow from the bytes read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head<'a> {
    /// The method.
    pub method: Method,
    /// The request target as sent, starting with `/`. Never decoded or
    /// normalised: the server compares it byte for byte.
    pub target: &'a str,
    /// The one `Host` header's value, without surrounding whitespace.
    pub host: &'a str,
    /// The `Range` header's value, if there is one, without surrounding
    /// whitespace.
    pub range: Option<&'a str>,
}

/// Why a head was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadError {
    /// Not a well-formed HTTP/1.1 head under the rules above (400).
    Malformed,
    /// A well-formed head with a method other than GET or HEAD (405).
    Method,
}

/// What a `Range` header asks for, against a file of a known length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ranged {
    /// Bytes `first..=last`, with `first <= last < len` (206).
    Part {
        /// The first byte served.
        first: u64,
        /// The last byte served, inclusive.
        last: u64,
    },
    /// Anything else: more than one range, another unit, bad syntax, or
    /// a range that starts at or past the end (416).
    Unsatisfiable,
}

/// The offset just past the blank line that ends a head, if `buf` holds
/// one.
#[must_use]
pub fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|at| at + 4)
}

/// Parses a request head: the bytes up to and including the blank line
/// that ends it, as [`head_end`] finds it.
///
/// # Errors
///
/// [`HeadError::Method`] for a well-formed head whose method is not GET or
/// HEAD, [`HeadError::Malformed`] for everything else that breaks the
/// rules in the module documentation.
pub fn parse_head(buf: &[u8]) -> Result<Head<'_>, HeadError> {
    if buf.len() > MAX_HEAD {
        return Err(HeadError::Malformed);
    }
    let body = buf.strip_suffix(b"\r\n\r\n").ok_or(HeadError::Malformed)?;
    if !body.iter().all(|&b| b == b'\r' || b == b'\n' || is_text(b)) {
        return Err(HeadError::Malformed);
    }
    // Only visible ASCII, space, tab, CR and LF are left, so this cannot
    // fail; it saves a second check.
    let text = std::str::from_utf8(body).map_err(|_| HeadError::Malformed)?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or(HeadError::Malformed)?;
    let (method, target) = parse_request_line(request_line)?;

    let mut host = None;
    let mut range = None;
    let mut count = 0;
    for line in lines {
        count += 1;
        if count > MAX_HEADERS {
            return Err(HeadError::Malformed);
        }
        // A bare CR or LF left inside a line, or a folded line.
        if line.contains(['\r', '\n']) || line.starts_with([' ', '\t']) {
            return Err(HeadError::Malformed);
        }
        let (name, value) = line.split_once(':').ok_or(HeadError::Malformed)?;
        if name.is_empty() || !name.bytes().all(is_tchar) {
            return Err(HeadError::Malformed);
        }
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("host") {
            if host.replace(value).is_some() {
                return Err(HeadError::Malformed);
            }
        } else if name.eq_ignore_ascii_case("range") {
            if range.replace(value).is_some() {
                return Err(HeadError::Malformed);
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            || (name.eq_ignore_ascii_case("content-length") && value != "0")
        {
            // No request here carries a body; one that claims to is not
            // from mpv, and reading it would be a way to smuggle a second
            // request.
            return Err(HeadError::Malformed);
        }
    }
    let host = host.ok_or(HeadError::Malformed)?;
    let method = match method {
        "GET" => Method::Get,
        "HEAD" => Method::Head,
        _ => return Err(HeadError::Method),
    };
    Ok(Head {
        method,
        target,
        host,
        range,
    })
}

/// `METHOD SP target SP HTTP/1.1`, single spaces, origin-form target.
fn parse_request_line(line: &str) -> Result<(&str, &str), HeadError> {
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HeadError::Malformed);
    };
    if method.is_empty() || !method.bytes().all(is_tchar) {
        return Err(HeadError::Malformed);
    }
    if !target.starts_with('/') || !target.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(HeadError::Malformed);
    }
    if version != "HTTP/1.1" {
        return Err(HeadError::Malformed);
    }
    Ok((method, target))
}

/// Visible ASCII, space or tab: what a header line may hold.
fn is_text(b: u8) -> bool {
    b.is_ascii_graphic() || b == b' ' || b == b'\t'
}

/// A token character (RFC 9110, section 5.6.2).
fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// Parses a `Range` header's value against a file of `len` bytes.
///
/// Accepted: `bytes=first-last`, `bytes=first-` and `bytes=-suffix`, with
/// decimal digits only, the unit in any case, and no whitespace. `last`
/// past the end is cut to the end, and a suffix longer than the file
/// gives the whole file, as RFC 9110 says. Everything else, more than one
/// range included, is [`Ranged::Unsatisfiable`]: stricter than RFC 9110,
/// which lets a server ignore a header it cannot parse, because a client
/// that sends one is not ours.
#[must_use]
pub fn parse_range(value: &str, len: u64) -> Ranged {
    let Some(spec) = value
        .get(..6)
        .filter(|unit| unit.eq_ignore_ascii_case("bytes="))
        .and_then(|_| value.get(6..))
    else {
        return Ranged::Unsatisfiable;
    };
    let Some((first, last)) = spec.split_once('-') else {
        return Ranged::Unsatisfiable;
    };
    if len == 0 {
        return Ranged::Unsatisfiable;
    }
    let end = len - 1;
    match (first.is_empty(), last.is_empty()) {
        // `bytes=-suffix`: the last `suffix` bytes.
        (true, false) => match number(last) {
            Some(0) | None => Ranged::Unsatisfiable,
            Some(suffix) => Ranged::Part {
                first: len.saturating_sub(suffix),
                last: end,
            },
        },
        // `bytes=first-`: from `first` to the end.
        (false, true) => match number(first) {
            Some(first) if first <= end => Ranged::Part { first, last: end },
            _ => Ranged::Unsatisfiable,
        },
        // `bytes=first-last`.
        (false, false) => match (number(first), number(last)) {
            (Some(first), Some(last)) if first <= last && first <= end => Ranged::Part {
                first,
                last: last.min(end),
            },
            _ => Ranged::Unsatisfiable,
        },
        (true, true) => Ranged::Unsatisfiable,
    }
}

/// A decimal number of at most 20 digits (the most a `u64` holds), digits
/// only; one that overflows is refused.
fn number(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::fmt::Write as _;

    const GOOD: &[u8] = b"GET /t/video.mkv HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nRange: bytes=0-\r\nUser-Agent: x\r\n\r\n";

    #[test]
    fn a_plain_head_parses() {
        let head = parse_head(GOOD).unwrap();
        assert_eq!(head.method, Method::Get);
        assert_eq!(head.target, "/t/video.mkv");
        assert_eq!(head.host, "127.0.0.1:4000");
        assert_eq!(head.range, Some("bytes=0-"));
        assert_eq!(head_end(GOOD), Some(GOOD.len()));
    }

    #[test]
    fn head_and_other_methods() {
        let head = parse_head(b"HEAD / HTTP/1.1\r\nHost: h\r\n\r\n").unwrap();
        assert_eq!(head.method, Method::Head);
        assert_eq!(head.range, None);
        for method in ["POST", "PUT", "DELETE", "OPTIONS", "get", "CONNECT"] {
            let raw = format!("{method} / HTTP/1.1\r\nHost: h\r\n\r\n");
            assert_eq!(
                parse_head(raw.as_bytes()),
                Err(HeadError::Method),
                "{method}"
            );
        }
    }

    #[test]
    fn malformed_heads_are_refused() {
        let cases: &[&[u8]] = &[
            b"",
            b"\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: h\r\n",
            b"GET / HTTP/1.0\r\nHost: h\r\n\r\n",
            b"GET / HTTP/2\r\nHost: h\r\n\r\n",
            b"GET  / HTTP/1.1\r\nHost: h\r\n\r\n",
            b"GET / HTTP/1.1 \r\nHost: h\r\n\r\n",
            b"GET http://h/ HTTP/1.1\r\nHost: h\r\n\r\n",
            b"GET * HTTP/1.1\r\nHost: h\r\n\r\n",
            b"GET / HTTP/1.1\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: h\r\nRange: bytes=0-\r\nRange: bytes=1-\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost : h\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: h\r\n folded\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: h\nX: y\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: h\rX: y\r\n\r\n",
            b"GET / HTTP/1.1\r\nNoColon\r\nHost: h\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: h\r\nContent-Length: 5\r\n\r\n",
            b"GET /\x00 HTTP/1.1\r\nHost: h\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: h\x7f\r\n\r\n",
            b"GET /\xc3\xa9 HTTP/1.1\r\nHost: h\r\n\r\n",
            b"P\xc3\xa9ST / HTTP/1.1\r\nHost: h\r\n\r\n",
        ];
        for case in cases {
            assert_eq!(
                parse_head(case),
                Err(HeadError::Malformed),
                "{:?}",
                String::from_utf8_lossy(case)
            );
        }
        let many = format!(
            "GET / HTTP/1.1\r\nHost: h\r\n{}\r\n",
            "X: y\r\n".repeat(MAX_HEADERS)
        );
        assert_eq!(parse_head(many.as_bytes()), Err(HeadError::Malformed));
        let big = format!(
            "GET / HTTP/1.1\r\nHost: h\r\nX: {}\r\n\r\n",
            "a".repeat(MAX_HEAD)
        );
        assert_eq!(parse_head(big.as_bytes()), Err(HeadError::Malformed));
    }

    #[test]
    fn content_length_zero_is_allowed() {
        let raw = b"GET / HTTP/1.1\r\nHost: h\r\nContent-Length: 0\r\n\r\n";
        assert!(parse_head(raw).is_ok());
    }

    #[test]
    fn ranges() {
        use Ranged::{Part, Unsatisfiable};
        let part = |first, last| Part { first, last };
        assert_eq!(parse_range("bytes=0-", 10), part(0, 9));
        assert_eq!(parse_range("bytes=2-4", 10), part(2, 4));
        assert_eq!(parse_range("bytes=2-400", 10), part(2, 9));
        assert_eq!(parse_range("bytes=9-9", 10), part(9, 9));
        assert_eq!(parse_range("bytes=-3", 10), part(7, 9));
        assert_eq!(parse_range("bytes=-30", 10), part(0, 9));
        assert_eq!(parse_range("BYTES=1-2", 10), part(1, 2));
        for bad in [
            "bytes=10-",
            "bytes=10-12",
            "bytes=5-2",
            "bytes=-0",
            "bytes=-",
            "bytes=x-",
            "bytes=1-x",
            "bytes=+1-2",
            "bytes= 1-2",
            "bytes=1 -2",
            "bytes=1-2 ",
            "bytes=0-1,4-5",
            "bytes=0-1,",
            "bytes=1-2-3",
            "bytes=",
            "bytes",
            "items=0-1",
            "",
            "bytes=000000000000000000001-2",
            "bytes=18446744073709551616-",
        ] {
            assert_eq!(parse_range(bad, 10), Unsatisfiable, "{bad}");
        }
        assert_eq!(parse_range("bytes=0-", 0), Unsatisfiable);
        assert_eq!(parse_range("bytes=-1", 0), Unsatisfiable);
        assert_eq!(
            parse_range("bytes=0-18446744073709551615", u64::MAX),
            part(0, u64::MAX - 1)
        );
    }

    proptest! {
        #[test]
        fn parse_head_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
            let _ = parse_head(&bytes);
            let _ = head_end(&bytes);
        }

        #[test]
        fn parse_range_never_panics(value in "\\PC{0,40}", len in any::<u64>()) {
            check_part(parse_range(&value, len), len)?;
        }

        #[test]
        fn first_last_ranges(first in any::<u64>(), last in any::<u64>(), len in any::<u64>()) {
            let got = parse_range(&format!("bytes={first}-{last}"), len);
            if len > 0 && first <= last && first < len {
                prop_assert_eq!(got, Ranged::Part { first, last: last.min(len - 1) });
            } else {
                prop_assert_eq!(got, Ranged::Unsatisfiable);
            }
        }

        #[test]
        fn open_ended_ranges(first in any::<u64>(), len in any::<u64>()) {
            let got = parse_range(&format!("bytes={first}-"), len);
            if first < len {
                prop_assert_eq!(got, Ranged::Part { first, last: len - 1 });
            } else {
                prop_assert_eq!(got, Ranged::Unsatisfiable);
            }
        }

        #[test]
        fn suffix_ranges(suffix in any::<u64>(), len in any::<u64>()) {
            let got = parse_range(&format!("bytes=-{suffix}"), len);
            if len > 0 && suffix > 0 {
                prop_assert_eq!(got, Ranged::Part { first: len - suffix.min(len), last: len - 1 });
            } else {
                prop_assert_eq!(got, Ranged::Unsatisfiable);
            }
        }

        #[test]
        fn more_than_one_range_is_refused(
            a in any::<u32>(), b in any::<u32>(), c in any::<u32>(), d in any::<u32>(),
            sep in prop::sample::select(vec![",", ", ", " ,"]),
        ) {
            let value = format!("bytes={a}-{b}{sep}{c}-{d}");
            prop_assert_eq!(parse_range(&value, u64::MAX), Ranged::Unsatisfiable);
        }

        #[test]
        fn generated_heads_round_trip(
            get in any::<bool>(),
            target in "/[A-Za-z0-9._~/-]{0,40}",
            host in "[a-z0-9.:]{1,30}",
            range in proptest::option::of("bytes=[0-9]{1,5}-[0-9]{0,5}"),
            extra in proptest::collection::vec(("[A-Za-z-]{1,12}", "[ -~]{0,20}"), 0..8),
        ) {
            let mut raw = format!("{} {target} HTTP/1.1\r\nHost: {host}\r\n", if get { "GET" } else { "HEAD" });
            if let Some(range) = &range {
                write!(raw, "Range: {range}\r\n").unwrap();
            }
            for (name, value) in &extra {
                let lower = name.to_ascii_lowercase();
                if ["host", "range", "transfer-encoding", "content-length"].contains(&lower.as_str()) {
                    continue;
                }
                write!(raw, "{name}: {value}\r\n").unwrap();
            }
            raw.push_str("\r\n");
            let head = parse_head(raw.as_bytes()).unwrap();
            prop_assert_eq!(head.method, if get { Method::Get } else { Method::Head });
            prop_assert_eq!(head.target, target.as_str());
            prop_assert_eq!(head.host, host.as_str());
            prop_assert_eq!(head.range, range.as_deref());
        }
    }

    fn check_part(got: Ranged, len: u64) -> Result<(), TestCaseError> {
        if let Ranged::Part { first, last } = got {
            prop_assert!(first <= last);
            prop_assert!(last < len);
        }
        Ok(())
    }
}
