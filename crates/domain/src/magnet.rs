// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Magnet links (BEP 9, BEP 53 for v2): the one parser every crate uses.
//!
//! Only what Nimbus needs is kept: the info hashes, a display name and the
//! trackers. Every other parameter is dropped, including those that make
//! the engine contact a host the user did not choose (`ws` web seeds,
//! `xs` and `as` sources, `x.pe` peers) and `so`, since Nimbus selects files
//! itself. Keys compare without ASCII case, and a numbered key (`xt.1`,
//! `tr.2`) means the same as the plain one.

use std::fmt::{self, Write as _};
use std::net::{IpAddr, Ipv6Addr};

use crate::download::InfoHash;
use crate::download::{InfoHashes, MAX_MAGNET_LEN, hex};
use crate::net::{is_ambiguous_ipv4, is_local_host};
use crate::text::single_line;

/// Longest magnet link accepted, in bytes.
pub const MAX_MAGNET_BYTES: usize = MAX_MAGNET_LEN;
/// Most trackers kept, from a magnet link or a .torrent file.
pub const MAX_TRACKERS: usize = 32;
/// Longest tracker URL kept, in bytes.
pub const MAX_TRACKER_BYTES: usize = 1024;
/// Longest display name kept, in characters; a longer one is cut.
pub const MAX_DISPLAY_NAME: usize = 256;

/// Why a magnet link is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagnetError {
    /// Longer than [`MAX_MAGNET_BYTES`].
    TooLong,
    /// Not a `magnet:?` URI.
    NotMagnet,
    /// A malformed percent escape, or text that is not UTF-8 once decoded.
    BadEncoding,
    /// No `xt=urn:btih:` or `xt=urn:btmh:` parameter.
    MissingHash,
    /// A hash that does not decode to the right length.
    BadHash,
    /// Two different hashes of the same version.
    ConflictingHashes,
}

impl fmt::Display for MagnetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLong => "the magnet link is too long",
            Self::NotMagnet => "not a magnet link",
            Self::BadEncoding => "the magnet link is malformed",
            Self::MissingHash => "the magnet link has no torrent hash",
            Self::BadHash => "the magnet link's torrent hash is malformed",
            Self::ConflictingHashes => "the magnet link has two different torrent hashes",
        })
    }
}

impl std::error::Error for MagnetError {}

/// A checked magnet link.
#[derive(Clone, PartialEq, Eq)]
pub struct Magnet {
    info_hashes: InfoHashes,
    display_name: Option<String>,
    trackers: Vec<String>,
    dropped: usize,
}

impl Magnet {
    /// Parses and checks a magnet link. Surrounding whitespace is
    /// ignored.
    ///
    /// # Errors
    ///
    /// See [`MagnetError`].
    pub fn parse(link: &str) -> Result<Self, MagnetError> {
        let link = link.trim();
        if link.len() > MAX_MAGNET_BYTES {
            return Err(MagnetError::TooLong);
        }
        let query = link
            .get(..8)
            .filter(|scheme| scheme.eq_ignore_ascii_case("magnet:?"))
            .map(|_| &link[8..])
            .ok_or(MagnetError::NotMagnet)?;

        let mut v1: Option<[u8; 20]> = None;
        let mut v2: Option<[u8; 32]> = None;
        let mut display_name = None;
        let mut trackers: Vec<String> = Vec::new();
        let mut dropped = 0;

        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = decode(key)?.to_ascii_lowercase();
            let value = decode(value)?;
            match base_key(&key) {
                "xt" => {
                    let lower = value.to_ascii_lowercase();
                    if let Some(hash) = lower.strip_prefix("urn:btih:") {
                        let hash = btih(hash)?;
                        if v1.is_some_and(|h| h != hash) {
                            return Err(MagnetError::ConflictingHashes);
                        }
                        v1 = Some(hash);
                    } else if let Some(hash) = lower.strip_prefix("urn:btmh:") {
                        let hash = btmh(hash)?;
                        if v2.is_some_and(|h| h != hash) {
                            return Err(MagnetError::ConflictingHashes);
                        }
                        v2 = Some(hash);
                    } else {
                        dropped += 1;
                    }
                }
                "dn" if display_name.is_none() => {
                    display_name = clean_display_name(&value);
                }
                "tr" => {
                    if trackers.len() < MAX_TRACKERS
                        && check_tracker(&value)
                        && !trackers.contains(&value)
                    {
                        trackers.push(value);
                    } else {
                        dropped += 1;
                    }
                }
                _ => dropped += 1,
            }
        }

        let info_hashes = InfoHashes::new(v1, v2).ok_or(MagnetError::MissingHash)?;
        let mut magnet = Self {
            info_hashes,
            display_name,
            trackers,
            dropped,
        };
        // The rebuilt link escapes what this one may have carried bare,
        // three bytes for one, so it can outgrow the cap: the trackers it
        // has no room for are dropped, last first, so that it can be
        // stored and parsed again.
        let mut len = magnet.to_link().len();
        while len > MAX_MAGNET_BYTES {
            let Some(last) = magnet.trackers.pop() else {
                break;
            };
            len -= "&tr=".len() + encoded_len(&last);
            magnet.dropped += 1;
        }
        Ok(magnet)
    }

    /// The info hashes: at least one.
    #[must_use]
    pub const fn info_hashes(&self) -> InfoHashes {
        self.info_hashes
    }

    /// The `dn` parameter, for display only: control and invisible
    /// characters removed, whitespace collapsed, cut to
    /// [`MAX_DISPLAY_NAME`] characters. Never a file name.
    #[must_use]
    pub fn display_name(&self) -> Option<&str> {
        self.display_name.as_deref()
    }

    /// `tr` URLs that passed [`check_tracker`], in order, without
    /// repeats, at most [`MAX_TRACKERS`], and only as many as
    /// [`Magnet::to_link`] has room for.
    #[must_use]
    pub fn trackers(&self) -> &[String] {
        &self.trackers
    }

    /// How many parameters were dropped: unknown or unwanted ones,
    /// trackers refused or past the cap.
    #[must_use]
    pub const fn dropped(&self) -> usize {
        self.dropped
    }

    /// The link rebuilt from what was kept: the hashes, the display name
    /// and the trackers, nothing else. This is the link to store and to
    /// hand to the engine; it is never longer than [`MAX_MAGNET_BYTES`]
    /// and parses back to the same magnet.
    #[must_use]
    pub fn to_link(&self) -> String {
        let mut out = String::from("magnet:?");
        let mut sep = "";
        if let Some(v1) = self.info_hashes.v1() {
            let _ = write!(out, "xt=urn:btih:{v1}");
            sep = "&";
        }
        if let Some(v2) = self.info_hashes.v2() {
            let _ = write!(out, "{sep}xt=urn:btmh:1220{v2}");
        }
        if let Some(name) = &self.display_name {
            out.push_str("&dn=");
            encode_into(name, &mut out);
        }
        for tracker in &self.trackers {
            out.push_str("&tr=");
            encode_into(tracker, &mut out);
        }
        out
    }
}

/// Trackers can carry personal keys, so they are counted, not shown.
impl fmt::Debug for Magnet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Magnet")
            .field("info_hashes", &self.info_hashes)
            .field("display_name", &self.display_name)
            .field("trackers", &self.trackers.len())
            .field("dropped", &self.dropped)
            .finish()
    }
}

/// `xt` for `xt` and for a numbered `xt.1`; any other key as it is.
fn base_key(key: &str) -> &str {
    match key.split_once('.') {
        Some((base, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => key,
    }
}

/// Whether a tracker URL may be kept: `http`, `https` or `udp`, an ASCII
/// host that is not on this machine or the local network
/// ([`is_local_host`]) nor a numeric form other than a dotted quad, no
/// credentials, at most [`MAX_TRACKER_BYTES`], and no whitespace,
/// control or invisible characters.
///
/// Announcing to a LAN address would let a torrent probe the user's
/// network, so those trackers are dropped; [`check_tracker_with`] can
/// keep them.
#[must_use]
pub fn check_tracker(url: &str) -> bool {
    check_tracker_with(url, false)
}

/// [`check_tracker`], keeping local trackers when `allow_local` is set.
#[must_use]
pub fn check_tracker_with(url: &str, allow_local: bool) -> bool {
    if url.len() > MAX_TRACKER_BYTES
        || url
            .chars()
            .any(|c| c.is_whitespace() || crate::text::is_hidden(c))
    {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    let Some(rest) = ["http://", "https://", "udp://"]
        .iter()
        .find_map(|scheme| lower.strip_prefix(scheme))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') || authority.contains('\\') {
        return false;
    }
    let host = if let Some(v6) = authority.strip_prefix('[') {
        let Some((inside, _)) = v6.split_once(']') else {
            return false;
        };
        if inside.parse::<Ipv6Addr>().is_err() {
            return false;
        }
        inside
    } else {
        let host = authority.split(':').next().unwrap_or("");
        let plain = host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
        if !plain || is_ambiguous_ipv4(host) {
            return false;
        }
        host
    };
    if host.is_empty() {
        return false;
    }
    if allow_local {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(ip) => !crate::net::is_local_ip(ip),
        Err(_) => !is_local_host(host),
    }
}

/// Strict percent decoding: `%` must be followed by two hex digits, `+`
/// is a space (as browsers write query strings), and the result must be
/// UTF-8.
fn decode(text: &str) -> Result<String, MagnetError> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let byte = text.get(i + 1..i + 3).and_then(hex::<1>);
                let Some([byte]) = byte else {
                    return Err(MagnetError::BadEncoding);
                };
                out.push(byte);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| MagnetError::BadEncoding)
}

/// Whether `byte` is an RFC 3986 unreserved character, kept bare.
fn unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

/// The length of `text` once [`encode_into`] escapes it.
fn encoded_len(text: &str) -> usize {
    text.bytes()
        .map(|b| if unreserved(b) { 1 } else { 3 })
        .sum()
}

/// Percent-encodes everything but the RFC 3986 unreserved characters.
fn encode_into(text: &str, out: &mut String) {
    for byte in text.bytes() {
        if unreserved(byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(b"0123456789ABCDEF"[usize::from(byte >> 4)]));
            out.push(char::from(b"0123456789ABCDEF"[usize::from(byte & 0xf)]));
        }
    }
}

/// A v1 hash: 40 hex digits, or 32 base32 characters (RFC 4648).
fn btih(text: &str) -> Result<[u8; 20], MagnetError> {
    if !matches!(text.len(), 32 | 40) {
        return Err(MagnetError::BadHash);
    }
    match text.parse::<InfoHash>() {
        Ok(InfoHash::V1(hash)) => Ok(hash),
        _ => Err(MagnetError::BadHash),
    }
}

/// A v2 hash: a multihash, SHA-256 (`12`) of 32 bytes (`20`), in hex.
fn btmh(text: &str) -> Result<[u8; 32], MagnetError> {
    text.strip_prefix("1220")
        .and_then(hex::<32>)
        .ok_or(MagnetError::BadHash)
}

fn clean_display_name(text: &str) -> Option<String> {
    let mut name = single_line(text);
    if let Some((at, _)) = name.char_indices().nth(MAX_DISPLAY_NAME) {
        name.truncate(at);
        name.truncate(name.trim_end().len());
    }
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn percent_decoding_is_strict() {
        assert_eq!(decode("a%20b+c").as_deref(), Ok("a b c"));
        assert_eq!(decode("%e7%b4%99").as_deref(), Ok("紙"));
        assert_eq!(decode("%"), Err(MagnetError::BadEncoding));
        assert_eq!(decode("%2"), Err(MagnetError::BadEncoding));
        assert_eq!(decode("%zz"), Err(MagnetError::BadEncoding));
        assert_eq!(decode("%ff"), Err(MagnetError::BadEncoding));
        assert_eq!(decode("%é"), Err(MagnetError::BadEncoding));
    }

    #[test]
    fn keys_ignore_case_and_numbering() {
        let m = Magnet::parse(&format!(
            "magnet:?XT=urn:btih:{HEX}&xt.1=urn:btmh:1220{}&DN=Sample&Tr.2=udp://tracker.example:1",
            "ab".repeat(32)
        ))
        .unwrap();
        assert_eq!(
            m.info_hashes(),
            InfoHashes::hybrid(hex(HEX).unwrap(), [0xab; 32])
        );
        assert_eq!(m.display_name(), Some("Sample"));
        assert_eq!(m.trackers(), ["udp://tracker.example:1"]);
        assert_eq!(m.dropped(), 0);
        // `xt.` with no number, or another suffix, is another key.
        let m = Magnet::parse(&format!("magnet:?xt=urn:btih:{HEX}&xt.=x&xt.a=y")).unwrap();
        assert_eq!(m.dropped(), 2);
    }

    #[test]
    fn rebuilt_links_parse_to_the_same_magnet() {
        let m = Magnet::parse(&format!(
            "magnet:?xt=urn:btih:{HEX}&dn=A%20%26%20B&tr=https://t.example/a?k=1&ws=http://x.example/"
        ))
        .unwrap();
        let link = m.to_link();
        assert!(!link.contains("ws="), "{link}");
        let again = Magnet::parse(&link).unwrap();
        assert_eq!(again.info_hashes(), m.info_hashes());
        assert_eq!(again.display_name(), Some("A & B"));
        assert_eq!(again.trackers(), m.trackers());
    }

    #[test]
    fn a_rebuilt_link_always_fits_the_cap() {
        // Characters a link may carry bare are escaped when it is rebuilt,
        // three bytes each: trackers that would not fit are dropped.
        let path = "/".repeat(900);
        let mut link = format!("magnet:?xt=urn:btih:{HEX}");
        for i in 0..8 {
            let _ = write!(link, "&tr=udp://t{i}.example:1{path}");
        }
        assert!(link.len() <= MAX_MAGNET_BYTES);
        let m = Magnet::parse(&link).unwrap();
        let rebuilt = m.to_link();
        assert!(rebuilt.len() <= MAX_MAGNET_BYTES, "{}", rebuilt.len());
        let again = Magnet::parse(&rebuilt).unwrap();
        assert_eq!(again.trackers(), m.trackers());
        assert_eq!(m.trackers().len() + m.dropped(), 8);
    }

    #[test]
    fn debug_hides_trackers() {
        let m = Magnet::parse(&format!(
            "magnet:?xt=urn:btih:{HEX}&tr=https://t.example/passkey123/announce"
        ))
        .unwrap();
        assert!(!format!("{m:?}").contains("passkey123"));
    }

    #[test]
    fn trackers() {
        for ok in [
            "udp://tracker.example:6969/announce",
            "https://tracker.test/announce?key=1",
            "http://[2001:db8::1]:8080/announce",
            "HTTP://TRACKER.EXAMPLE/a",
            "http://203.0.113.7/announce",
        ] {
            assert!(check_tracker(ok), "{ok}");
        }
        for bad in [
            "file:///etc/passwd",
            "wss://tracker.example/",
            "javascript:alert(1)",
            "http://",
            "http:///announce",
            "udp://:6969",
            "http://user:pass@tracker.example/",
            "http://tracker.example/a b",
            "http://tracker.example/\u{202e}",
            "http://tracker.example/\u{fe0f}",
            "http://[]/",
            "http://[nope]/",
            "http://tr\u{0430}cker.example/",
            "http://%31%32%37.0.0.1/",
            "http://tracker.example\\@evil.example/",
        ] {
            assert!(!check_tracker(bad), "{bad}");
        }
        assert!(!check_tracker(&format!(
            "http://tracker.example/{}",
            "a".repeat(MAX_TRACKER_BYTES)
        )));
    }

    #[test]
    fn local_trackers_are_dropped_by_default() {
        for local in [
            "http://127.0.0.1:8080/announce",
            "udp://192.168.1.10:6969",
            "http://10.0.0.1/a",
            "http://[::1]/a",
            "http://[fd12::1]/a",
            "http://[::ffff:127.0.0.1]/a",
            "http://localhost/a",
            "http://LOCALHOST./a",
            "http://nas.local/a",
            "http://router/a",
            "http://169.254.1.1/a",
        ] {
            assert!(!check_tracker(local), "{local}");
            assert!(check_tracker_with(local, true), "{local}");
        }
        // Numeric forms URL parsers read as IPv4 are never kept.
        for numeric in [
            "http://127.1/a",
            "http://2130706433/a",
            "http://0x7f.0.0.1/a",
            "http://010.0.0.1/a",
        ] {
            assert!(!check_tracker_with(numeric, true), "{numeric}");
        }
        let m = Magnet::parse(&format!(
            "magnet:?xt=urn:btih:{HEX}&tr=http://192.168.0.1/a&tr=udp://tracker.example:1"
        ))
        .unwrap();
        assert_eq!(m.trackers(), ["udp://tracker.example:1"]);
        assert_eq!(m.dropped(), 1);
    }
}
