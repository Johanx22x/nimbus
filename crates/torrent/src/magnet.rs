// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Magnet links (BEP 9, BEP 53 for v2), checked before the engine sees
//! them.
//!
//! Only what Teno needs is kept: the info hashes, a display name and the
//! trackers. Every other parameter is dropped, including those that make
//! the engine contact a host the user did not choose (`ws` web seeds,
//! `xs` and `as` sources, `x.pe` peers) and `so`, since Teno selects files
//! itself.

use std::fmt;

use crate::names::is_invisible;
use crate::{InfoHash, InfoHashes};

/// Longest magnet link accepted, in bytes.
pub const MAX_MAGNET_BYTES: usize = 8 * 1024;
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Magnet {
    /// The info hashes: at least one.
    pub info_hashes: InfoHashes,
    /// The `dn` parameter, for display only: invisible and control
    /// characters removed, whitespace collapsed, cut to
    /// [`MAX_DISPLAY_NAME`] characters. Never a file name.
    pub display_name: Option<String>,
    /// `tr` URLs that passed [`check_tracker`], in order, without
    /// repeats, at most [`MAX_TRACKERS`].
    pub trackers: Vec<String>,
    /// How many parameters were dropped: unknown or unwanted ones,
    /// trackers refused or past the cap.
    pub dropped: usize,
}

impl Magnet {
    /// Parses and checks a magnet link.
    ///
    /// # Errors
    ///
    /// See [`MagnetError`].
    pub fn parse(link: &str) -> Result<Self, MagnetError> {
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
            let key = decode(key)?;
            let value = decode(value)?;
            match key.as_str() {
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

        if v1.is_none() && v2.is_none() {
            return Err(MagnetError::MissingHash);
        }
        Ok(Self {
            info_hashes: InfoHashes {
                v1: v1.map(InfoHash::V1),
                v2: v2.map(InfoHash::V2),
            },
            display_name,
            trackers,
            dropped,
        })
    }
}

/// Whether a tracker URL may be kept: `http`, `https` or `udp`, a
/// non-empty host, no credentials, at most [`MAX_TRACKER_BYTES`], and no
/// whitespace, control or invisible characters.
#[must_use]
pub fn check_tracker(url: &str) -> bool {
    if url.len() > MAX_TRACKER_BYTES || url.chars().any(|c| c.is_whitespace() || is_invisible(c)) {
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
    if authority.contains('@') {
        return false;
    }
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split_once(']').map_or("", |(inside, _)| inside)
    } else {
        authority.split(':').next().unwrap_or("")
    };
    !host.is_empty()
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
                let hi = bytes.get(i + 1).and_then(|b| hex_digit(*b));
                let lo = bytes.get(i + 2).and_then(|b| hex_digit(*b));
                let (Some(hi), Some(lo)) = (hi, lo) else {
                    return Err(MagnetError::BadEncoding);
                };
                out.push(hi << 4 | lo);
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

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let bytes = text.as_bytes();
    if bytes.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (i, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        out[i] = hex_digit(pair[0])? << 4 | hex_digit(pair[1])?;
    }
    Some(out)
}

/// A v1 hash: 40 hex digits, or 32 base32 characters (RFC 4648).
fn btih(text: &str) -> Result<[u8; 20], MagnetError> {
    match text.len() {
        40 => hex(text).ok_or(MagnetError::BadHash),
        32 => base32(text).ok_or(MagnetError::BadHash),
        _ => Err(MagnetError::BadHash),
    }
}

/// A v2 hash: a multihash, SHA-256 (`12`) of 32 bytes (`20`), in hex.
fn btmh(text: &str) -> Result<[u8; 32], MagnetError> {
    text.strip_prefix("1220")
        .and_then(hex)
        .ok_or(MagnetError::BadHash)
}

fn base32(text: &str) -> Option<[u8; 20]> {
    let mut out = [0u8; 20];
    let mut buffer: u64 = 0;
    let mut bits = 0;
    let mut at = 0;
    for b in text.bytes() {
        let value = match b {
            b'a'..=b'z' => b - b'a',
            b'A'..=b'Z' => b - b'A',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        };
        buffer = buffer << 5 | u64::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out[at] = u8::try_from((buffer >> bits) & 0xff).ok()?;
            at += 1;
        }
    }
    (at == 20).then_some(out)
}

fn clean_display_name(text: &str) -> Option<String> {
    let visible: String = text
        .chars()
        .map(|c| if is_invisible(c) { ' ' } else { c })
        .collect();
    let collapsed: String = visible
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_DISPLAY_NAME)
        .collect();
    let trimmed = collapsed.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_matches_hex() {
        // 20 bytes of 0x00 .. 0x13.
        let bytes: Vec<u8> = (0u8..20).collect();
        let hex_text = "000102030405060708090a0b0c0d0e0f10111213";
        assert_eq!(hex::<20>(hex_text).map(|h| h.to_vec()), Some(bytes.clone()));
        assert_eq!(
            base32("AAAQEAYEAUDAOCAJBIFQYDIOB4IBCEQT").map(|h| h.to_vec()),
            Some(bytes)
        );
        assert_eq!(base32("AAAQEAYEAUDAOCAJBIFQYDIOB4IBCEQ1"), None);
    }

    #[test]
    fn percent_decoding_is_strict() {
        assert_eq!(decode("a%20b+c").as_deref(), Ok("a b c"));
        assert_eq!(decode("%e7%b4%99").as_deref(), Ok("紙"));
        assert_eq!(decode("%"), Err(MagnetError::BadEncoding));
        assert_eq!(decode("%2"), Err(MagnetError::BadEncoding));
        assert_eq!(decode("%zz"), Err(MagnetError::BadEncoding));
        assert_eq!(decode("%ff"), Err(MagnetError::BadEncoding));
    }

    #[test]
    fn trackers() {
        for ok in [
            "udp://tracker.example:6969/announce",
            "https://tracker.test/announce?key=1",
            "http://[::1]:8080/announce",
            "HTTP://TRACKER.EXAMPLE/a",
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
            "http://[]/",
        ] {
            assert!(!check_tracker(bad), "{bad}");
        }
        assert!(!check_tracker(&format!(
            "http://tracker.example/{}",
            "a".repeat(MAX_TRACKER_BYTES)
        )));
    }
}
