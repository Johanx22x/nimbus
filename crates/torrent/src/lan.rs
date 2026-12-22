// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The peer blocklist that keeps the engine off the local network, in
//! the text format librqbit 9.1.0 reads (`name:first-last`, one range a
//! line, both ends included).
//!
//! The ranges are those of [`domain::net::is_local_ip`], so trackers and
//! peers follow one rule; a test below holds the two together.

use std::fmt::Write as _;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

/// IPv4 ranges, first and last address.
const V4: [(Ipv4Addr, Ipv4Addr); 10] = [
    (Ipv4Addr::UNSPECIFIED, Ipv4Addr::new(0, 255, 255, 255)),
    (Ipv4Addr::new(10, 0, 0, 0), Ipv4Addr::new(10, 255, 255, 255)),
    (
        Ipv4Addr::new(100, 64, 0, 0),
        Ipv4Addr::new(100, 127, 255, 255),
    ),
    (
        Ipv4Addr::new(127, 0, 0, 0),
        Ipv4Addr::new(127, 255, 255, 255),
    ),
    (
        Ipv4Addr::new(169, 254, 0, 0),
        Ipv4Addr::new(169, 254, 255, 255),
    ),
    (
        Ipv4Addr::new(172, 16, 0, 0),
        Ipv4Addr::new(172, 31, 255, 255),
    ),
    // IETF protocol assignments.
    (Ipv4Addr::new(192, 0, 0, 0), Ipv4Addr::new(192, 0, 0, 255)),
    (
        Ipv4Addr::new(192, 168, 0, 0),
        Ipv4Addr::new(192, 168, 255, 255),
    ),
    // Benchmarking.
    (
        Ipv4Addr::new(198, 18, 0, 0),
        Ipv4Addr::new(198, 19, 255, 255),
    ),
    // Multicast, then reserved up to the broadcast address.
    (Ipv4Addr::new(224, 0, 0, 0), Ipv4Addr::BROADCAST),
];

/// IPv6 ranges of their own, first and last address.
const V6: [(Ipv6Addr, Ipv6Addr); 5] = [
    // IPv4-compatible, `::/96`, unspecified and loopback among them.
    (
        Ipv6Addr::UNSPECIFIED,
        Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0xffff, 0xffff),
    ),
    // IPv4-translated, `::ffff:0:0:0/96`.
    (
        Ipv6Addr::new(0, 0, 0, 0, 0xffff, 0, 0, 0),
        Ipv6Addr::new(0, 0, 0, 0, 0xffff, 0, 0xffff, 0xffff),
    ),
    // Unique local, fc00::/7.
    (
        Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0),
        Ipv6Addr::new(
            0xfdff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff,
        ),
    ),
    // Link local and site local, fe80::/10 and fec0::/10.
    (
        Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0),
        Ipv6Addr::new(
            0xfeff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff,
        ),
    ),
    // Multicast, ff00::/8.
    (
        Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0),
        Ipv6Addr::new(
            0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff,
        ),
    ),
];

/// The IPv4 ranges again inside IPv6: mapped (`::ffff:0:0/96`), NAT64
/// (`64:ff9b::/96`) and 6to4 (`2002::/16`, the address in the next 32
/// bits). `end` gives the last address of a range rather than the first:
/// a 6to4 range runs to the end of its /48.
fn embedded(v4: Ipv4Addr, end: bool) -> [Ipv6Addr; 3] {
    let [a, b, c, d] = v4.octets();
    let hi = u16::from_be_bytes([a, b]);
    let lo = u16::from_be_bytes([c, d]);
    let tail = if end { 0xffff } else { 0 };
    [
        Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, hi, lo),
        Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, hi, lo),
        Ipv6Addr::new(0x2002, hi, lo, tail, tail, tail, tail, tail),
    ]
}

/// Every range, as librqbit's blocklist text.
pub(crate) fn blocklist() -> String {
    let mut out = String::from("# Local and private networks (Teno).\n");
    for (first, last) in V4 {
        let _ = writeln!(out, "lan:{first}-{last}");
    }
    for (first, last) in V6 {
        let _ = writeln!(out, "lan:{first}-{last}");
    }
    for (first, last) in V4 {
        for (first, last) in embedded(first, false).into_iter().zip(embedded(last, true)) {
            let _ = writeln!(out, "lan:{first}-{last}");
        }
    }
    out
}

/// A `file://` URL for `path`, every byte outside the unreserved set and
/// `/` percent-encoded, as librqbit's URL parser reads it back.
pub(crate) fn file_url(path: &Path) -> String {
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::net::is_local_ip;
    use std::net::IpAddr;

    /// Each range's ends, and the addresses just outside them, agree with
    /// `is_local_ip`, so the blocklist and the tracker rule never drift.
    #[test]
    fn ranges_match_is_local_ip() {
        for (first, last) in V4 {
            assert!(is_local_ip(first.into()) && is_local_ip(last.into()));
            for (f, l) in embedded(first, false).into_iter().zip(embedded(last, true)) {
                assert!(is_local_ip(f.into()) && is_local_ip(l.into()), "{f} {l}");
            }
            let before = first.to_bits().checked_sub(1).map(Ipv4Addr::from_bits);
            let after = last.to_bits().checked_add(1).map(Ipv4Addr::from_bits);
            for outside in before.into_iter().chain(after) {
                // A neighbour is local only if another range holds it.
                let inside = V4.iter().any(|(a, b)| (*a..=*b).contains(&outside));
                assert_eq!(is_local_ip(outside.into()), inside, "{outside}");
            }
        }
        for (first, last) in V6 {
            assert!(is_local_ip(first.into()) && is_local_ip(last.into()));
        }
        for public in [
            "192.0.2.1",
            "2001:db8::1",
            "::ffff:192.0.2.1",
            "2002:c000:201::1",
            "::1:0:0:1",
        ] {
            let ip: IpAddr = public.parse().expect("ip");
            assert!(!is_local_ip(ip), "{public}");
            assert!(!blocklist().contains(&format!(":{public}-")), "{public}");
        }
    }

    #[test]
    fn file_urls_escape_the_path() {
        assert_eq!(
            file_url(Path::new("/home/a b/.engine/.state/x%")),
            "file:///home/a%20b/.engine/.state/x%25"
        );
    }
}
