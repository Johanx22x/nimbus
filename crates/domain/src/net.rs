// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether a host is this machine or the local network.
//!
//! One answer for every crate: trackers named in a torrent or a magnet
//! link must not make Nimbus announce to the user's LAN, and plain `http`
//! is only acceptable on it.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Whether `ip` is this machine or a network that is not the internet:
/// unspecified, loopback, private (RFC 1918), shared (RFC 6598), link
/// local, IETF protocol assignments (`192.0.0.0/24`), benchmarking
/// (`198.18.0.0/15`), reserved (`240.0.0.0/4`, broadcast included) or
/// multicast for IPv4; unspecified, loopback, the deprecated
/// IPv4-compatible and IPv4-translated forms (`::/96`,
/// `::ffff:0:0:0/96`), unique local (`fc00::/7`), link local, site local
/// or multicast for IPv6, and any IPv4 address carried in IPv6 (mapped,
/// `::ffff:0:0/96`; the NAT64 prefix `64:ff9b::/96`; 6to4, `2002::/16`)
/// that is one of the IPv4 ones.
#[must_use]
pub fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_local_v4(v4),
        IpAddr::V6(v6) => is_local_v6(&v6),
    }
}

fn is_local_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 0
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        // Shared address space, 100.64.0.0/10 (carrier-grade NAT).
        || (a == 100 && (b & 0xc0) == 64)
        // IETF protocol assignments, 192.0.0.0/24.
        || ip.octets()[..3] == [192, 0, 0]
        // Benchmarking, 198.18.0.0/15: often a lab or VPN network.
        || (a == 198 && (b & 0xfe) == 18)
        // Reserved, 240.0.0.0/4, with the broadcast address.
        || a >= 240
}

fn is_local_v6(ip: &Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_local_v4(v4);
    }
    let segments = ip.segments();
    let v4 = |hi: u16, lo: u16| {
        let [o1, o2] = hi.to_be_bytes();
        let [o3, o4] = lo.to_be_bytes();
        Ipv4Addr::new(o1, o2, o3, o4)
    };
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return is_local_v4(v4(segments[6], segments[7]));
    }
    // 6to4: the IPv4 address of the relay's other end follows 2002::.
    if segments[0] == 0x2002 {
        return is_local_v4(v4(segments[1], segments[2]));
    }
    // IPv4-compatible (`::a.b.c.d`, `::` and `::1` among them) and
    // IPv4-translated (`::ffff:0:a.b.c.d`): deprecated, never the internet.
    segments[..6] == [0; 6]
        || segments[..6] == [0, 0, 0, 0, 0xffff, 0]
        || ip.is_multicast()
        || (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80
        || (segments[0] & 0xffc0) == 0xfec0
}

/// Whether `host`, as a URL's host part, may name this machine or the
/// local network: an [`is_local_ip`] address (IPv6 in brackets or not),
/// `localhost` and names under `.localhost`, `.local`, `.lan`,
/// `.internal` or `.home.arpa`, and names of a single label (`nas`),
/// which resolve through the local search domains. A trailing dot is
/// ignored and names compare without ASCII case.
///
/// Other names are not local here, as their address is not known until
/// they resolve. Callers that accept a host should also refuse the
/// numeric forms that are not plain dotted quads (`127.1`, `0x7f.0.0.1`,
/// `2130706433`), which URL parsers read as IPv4 addresses:
/// [`is_ambiguous_ipv4`].
#[must_use]
pub fn is_local_host(host: &str) -> bool {
    let inner = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = inner.parse::<IpAddr>() {
        return is_local_ip(ip);
    }
    let name = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    if name.is_empty() || !name.contains('.') {
        return true;
    }
    ["localhost", "local", "lan", "internal", "home.arpa"]
        .iter()
        .any(|zone| {
            name == *zone
                || name
                    .strip_suffix(zone)
                    .is_some_and(|rest| rest.ends_with('.'))
        })
}

/// Whether `host` is a name that URL parsers read as an IPv4 address
/// although it is not a plain dotted quad: its last label (a trailing dot
/// ignored) is all digits or starts with `0x`, as in `127.1`,
/// `0x7f.0.0.1`, `2130706433` or `010.0.0.1`.
#[must_use]
pub fn is_ambiguous_ipv4(host: &str) -> bool {
    if host.parse::<Ipv4Addr>().is_ok() {
        return false;
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    let last = name.rsplit('.').next().unwrap_or(name);
    let hex = last
        .strip_prefix("0x")
        .or_else(|| last.strip_prefix("0X"))
        .is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
    (!last.is_empty() && last.bytes().all(|b| b.is_ascii_digit())) || hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_hosts() {
        for host in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.0.1",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "[::1]",
            "::",
            "[fd00::1]",
            "[fe80::1]",
            "[::ffff:192.168.0.1]",
            "[64:ff9b::7f00:1]",
            "192.0.0.8",
            "198.18.0.1",
            "198.19.255.254",
            "240.0.0.1",
            "[::127.0.0.1]",
            "[::8.8.8.8]",
            "[::ffff:0:127.0.0.1]",
            "[2002:c0a8:101::1]",
            "[2002:7f00:1::]",
            "localhost",
            "LOCALHOST.",
            "tracker.localhost",
            "nas.local",
            "box.lan",
            "svc.internal",
            "router.home.arpa",
            "nas",
            "",
        ] {
            assert!(is_local_host(host), "{host}");
        }
        for host in [
            "tracker.example",
            "203.0.113.7",
            "8.8.8.8",
            "100.128.0.1",
            "[2001:db8::1]",
            "[::ffff:8.8.8.8]",
            "[2002:cb00:7107::1]",
            "198.17.255.255",
            "198.20.0.0",
            "192.0.1.1",
            "223.255.255.254",
            "notlocal.example",
            "mylocal.example",
            "xlocalhost.example",
        ] {
            assert!(!is_local_host(host), "{host}");
        }
    }

    #[test]
    fn ambiguous_ipv4() {
        for host in [
            "127.1",
            "0x7f.0.0.1",
            "2130706433",
            "010.0.0.1",
            "1.2.3.4.",
            "a.0x10",
        ] {
            assert!(is_ambiguous_ipv4(host), "{host}");
        }
        for host in ["127.0.0.1", "tracker.example", "a1.example", "0xg.example"] {
            assert!(!is_ambiguous_ipv4(host), "{host}");
        }
    }
}
