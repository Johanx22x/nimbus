// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Magnet links and torrent info hashes.
//!
//! A [`Magnet`] is accepted only when it names a version 1 info hash
//! (`xt=urn:btih:` with 40 hex or 32 base32 characters). Other `xt`
//! values, version 2 hashes (`urn:btmh:`) among them, are ignored, so a
//! link with only a version 2 hash is refused for now.

use std::fmt;

/// Longest magnet link accepted, in bytes.
pub const MAX_MAGNET_BYTES: usize = 8 * 1024;

/// A torrent's version 1 info hash: the SHA-1 of the info dictionary.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InfoHash([u8; 20]);

impl InfoHash {
    /// Wraps raw hash bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 20]) -> Self {
        Self(bytes)
    }

    /// The raw hash bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }

    /// Parses 40 hexadecimal or 32 base32 (RFC 4648) characters, in
    /// either case. Anything else is `None`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        match text.len() {
            40 => hex(text).map(Self),
            32 => base32(text).map(Self),
            _ => None,
        }
    }

    /// Lower-case hexadecimal, the usual way to show and compare hashes.
    #[must_use]
    pub fn to_hex(&self) -> String {
        use fmt::Write as _;
        self.0.iter().fold(String::with_capacity(40), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }
}

impl fmt::Debug for InfoHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "InfoHash({})", self.to_hex())
    }
}

impl fmt::Display for InfoHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

fn hex(text: &str) -> Option<[u8; 20]> {
    let mut out = [0u8; 20];
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    for (i, pair) in pairs.iter().enumerate() {
        let high = char::from(pair[0]).to_digit(16)?;
        let low = char::from(pair[1]).to_digit(16)?;
        out[i] = u8::try_from(high << 4 | low).ok()?;
    }
    Some(out)
}

fn base32(text: &str) -> Option<[u8; 20]> {
    let mut out = [0u8; 20];
    let mut bits: u64 = 0;
    let mut count = 0u32;
    let mut at = 0;
    for b in text.bytes() {
        let value = match b.to_ascii_uppercase() {
            c @ b'A'..=b'Z' => c - b'A',
            c @ b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        bits = bits << 5 | u64::from(value);
        count += 5;
        if count >= 8 {
            count -= 8;
            out[at] = u8::try_from(bits >> count & 0xFF).ok()?;
            at += 1;
            bits &= (1 << count) - 1;
        }
    }
    (at == 20).then_some(out)
}

/// A validated magnet link.
#[derive(Clone, PartialEq, Eq)]
pub struct Magnet {
    uri: String,
    info_hash: InfoHash,
    display_name: Option<String>,
    trackers: Vec<String>,
}

/// Why a magnet link was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MagnetError {
    /// Longer than [`MAX_MAGNET_BYTES`].
    #[error("magnet link is longer than {MAX_MAGNET_BYTES} bytes")]
    TooLong,
    /// Not of the form `magnet:?…`.
    #[error("not a magnet link")]
    NotMagnet,
    /// Holds whitespace or control characters.
    #[error("magnet link holds whitespace or control characters")]
    InvalidCharacter,
    /// Has no `xt=urn:btih:` parameter, or its hash is malformed.
    #[error("magnet link has no valid version 1 info hash")]
    MissingInfoHash,
    /// Names two different version 1 info hashes.
    #[error("magnet link names more than one info hash")]
    ConflictingInfoHash,
}

impl Magnet {
    /// Validates a magnet link. Its parameters are read with
    /// percent-decoding; the link itself is kept as given (trimmed).
    ///
    /// # Errors
    ///
    /// A [`MagnetError`] for links that are too long, malformed, or that
    /// name no (or conflicting) version 1 info hashes.
    pub fn parse(text: &str) -> Result<Self, MagnetError> {
        let uri = text.trim();
        if uri.len() > MAX_MAGNET_BYTES {
            return Err(MagnetError::TooLong);
        }
        if uri.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(MagnetError::InvalidCharacter);
        }
        let query = uri
            .get(..8)
            .filter(|scheme| scheme.eq_ignore_ascii_case("magnet:?"))
            .map(|_| &uri[8..])
            .ok_or(MagnetError::NotMagnet)?;
        let mut info_hash = None;
        let mut display_name = None;
        let mut trackers = Vec::new();
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = percent_decode(value);
            // Numbered parameters (`xt.1`) mean the same as plain ones.
            let key = key.split('.').next().unwrap_or(key);
            match key.to_ascii_lowercase().as_str() {
                "xt" => {
                    let Some(hash) = value
                        .get(..9)
                        .filter(|p| p.eq_ignore_ascii_case("urn:btih:"))
                        .map(|_| &value[9..])
                    else {
                        continue;
                    };
                    let hash = InfoHash::parse(hash).ok_or(MagnetError::MissingInfoHash)?;
                    match info_hash {
                        Some(seen) if seen != hash => {
                            return Err(MagnetError::ConflictingInfoHash);
                        }
                        _ => info_hash = Some(hash),
                    }
                }
                "dn" if display_name.is_none() && !value.is_empty() => {
                    display_name = Some(value.replace('+', " "));
                }
                "tr" if trackers.len() < 64 && !value.is_empty() => trackers.push(value),
                _ => {}
            }
        }
        Ok(Self {
            uri: uri.to_owned(),
            info_hash: info_hash.ok_or(MagnetError::MissingInfoHash)?,
            display_name,
            trackers,
        })
    }

    /// The link as given.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.uri
    }

    /// Its version 1 info hash.
    #[must_use]
    pub const fn info_hash(&self) -> InfoHash {
        self.info_hash
    }

    /// The `dn` (display name) parameter, decoded.
    #[must_use]
    pub fn display_name(&self) -> Option<&str> {
        self.display_name.as_deref()
    }

    /// The `tr` (tracker) parameters, decoded, at most 64.
    #[must_use]
    pub fn trackers(&self) -> &[String] {
        &self.trackers
    }
}

impl fmt::Debug for Magnet {
    // Trackers can carry personal keys, so they are counted, not shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Magnet")
            .field("info_hash", &self.info_hash)
            .field("display_name", &self.display_name)
            .field("trackers", &self.trackers.len())
            .finish_non_exhaustive()
    }
}

/// Percent-decodes a query value; malformed escapes are kept literally and
/// invalid UTF-8 is replaced.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = text.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn parses_hex_and_base32_hashes() {
        let hex = InfoHash::parse(HEX).unwrap();
        assert_eq!(hex.to_hex(), HEX);
        assert_eq!(InfoHash::parse(&HEX.to_uppercase()), Some(hex));
        // The same 20 bytes in base32.
        let b32 = InfoHash::parse("AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH").unwrap();
        assert_eq!(b32, hex);
        assert_eq!(
            InfoHash::parse("aeruKZ4JVPG66AJDIVTYTK6N54ASGRLH"),
            Some(hex)
        );
    }

    #[test]
    fn refuses_bad_hashes() {
        assert_eq!(InfoHash::parse(""), None);
        assert_eq!(InfoHash::parse(&HEX[..39]), None);
        assert_eq!(InfoHash::parse(&format!("{}g", &HEX[..39])), None);
        assert_eq!(InfoHash::parse("AERUKZ4JVPG66AJDIVTYTK6N54ASGRL1"), None);
        assert_eq!(
            InfoHash::parse("é123456789abcdef0123456789abcdef0123456"),
            None
        );
    }

    #[test]
    fn parses_a_magnet() {
        let m = Magnet::parse(&format!(
            "magnet:?xt=urn:btih:{HEX}&dn=Sample+Title%20-%2001&tr=udp%3A%2F%2Ftracker.example.org%3A80"
        ))
        .unwrap();
        assert_eq!(m.info_hash().to_hex(), HEX);
        assert_eq!(m.display_name(), Some("Sample Title - 01"));
        assert_eq!(m.trackers(), ["udp://tracker.example.org:80"]);
        assert!(!format!("{m:?}").contains("tracker.example.org"));
    }

    #[test]
    fn refuses_bad_magnets() {
        assert_eq!(
            Magnet::parse("https://example.org/a"),
            Err(MagnetError::NotMagnet)
        );
        assert_eq!(
            Magnet::parse("magnet:?dn=x"),
            Err(MagnetError::MissingInfoHash)
        );
        assert_eq!(
            Magnet::parse("magnet:?xt=urn:btih:xyz"),
            Err(MagnetError::MissingInfoHash)
        );
        assert_eq!(
            Magnet::parse(&format!(
                "magnet:?xt=urn:btih:{HEX}&xt=urn:btih:{}",
                "f".repeat(40)
            )),
            Err(MagnetError::ConflictingInfoHash)
        );
        assert_eq!(
            Magnet::parse(&format!("magnet:?xt=urn:btih:{HEX} x")),
            Err(MagnetError::InvalidCharacter)
        );
        let long = format!(
            "magnet:?xt=urn:btih:{HEX}&dn={}",
            "a".repeat(MAX_MAGNET_BYTES)
        );
        assert_eq!(Magnet::parse(&long), Err(MagnetError::TooLong));
        // A version 2 only link is not accepted yet.
        assert_eq!(
            Magnet::parse(&format!("magnet:?xt=urn:btmh:1220{}", "a".repeat(64))),
            Err(MagnetError::MissingInfoHash)
        );
    }

    #[test]
    fn percent_decode_keeps_malformed_escapes() {
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode("%zz%41"), "%zzA");
        assert_eq!(percent_decode("%é"), "%é");
    }
}
