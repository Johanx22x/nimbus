// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Image addresses from a tracker, checked before anything fetches them.
//!
//! A tracker response is untrusted input, and its image URLs go to a
//! separate fetcher. Only `https` URLs on a host the adapter allows are
//! kept, in a strict form: no user info, no port, no query or fragment,
//! and a path of plain characters. Anything else is dropped, so the rest of
//! the response still decodes.

use std::fmt;

/// Longest image URL accepted, in bytes.
pub const MAX_URL_LEN: usize = 2048;

/// An image URL that passed [`ImageUrl::parse`]: `https`, on an allowed
/// host, with a plain path.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImageUrl {
    /// The whole URL, with the host in lower case.
    url: String,
    /// Where the host ends in `url`.
    host_end: usize,
}

const SCHEME: &str = "https://";

impl ImageUrl {
    /// Checks `raw` and returns it when it is an `https` URL on one of
    /// `hosts` (compared without regard to case; `hosts` are lower case).
    ///
    /// Refused: other schemes (the scheme must be written in lower case),
    /// user info, ports, IP literals that are not listed, a query or a
    /// fragment, `.` or `..` path segments, malformed percent escapes or
    /// escapes of `.`, `/`, `\` and control characters,
    /// non-ASCII, whitespace and control characters, and anything longer
    /// than [`MAX_URL_LEN`].
    #[must_use]
    pub fn parse(raw: &str, hosts: &[&str]) -> Option<Self> {
        if raw.len() > MAX_URL_LEN || !raw.is_ascii() {
            return None;
        }
        let rest = raw.strip_prefix(SCHEME)?;
        let slash = rest.find('/')?;
        let (host, path) = rest.split_at(slash);
        let host = host.to_ascii_lowercase();
        if !hosts.contains(&host.as_str()) {
            return None;
        }
        if !valid_path(path) {
            return None;
        }
        Some(Self {
            url: format!("{SCHEME}{host}{path}"),
            host_end: SCHEME.len() + host.len(),
        })
    }

    /// The whole URL.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.url
    }

    /// The host, in lower case.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.url[SCHEME.len()..self.host_end]
    }

    /// The path, starting with `/`.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.url[self.host_end..]
    }
}

/// A path of unreserved characters, `/` and well-formed `%XX` escapes,
/// with no dot segments. Escapes of `.`, `/`, `\` and control characters
/// are refused in any case.
fn valid_path(path: &str) -> bool {
    let b = path.as_bytes();
    if b.first() != Some(&b'/') {
        return false;
    }
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => i += 1,
            b'%' if b.len() > i + 2
                && b[i + 1].is_ascii_hexdigit()
                && b[i + 2].is_ascii_hexdigit() =>
            {
                // An escaped dot, slash, backslash or control character
                // could turn into a path segment or worse once decoded.
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("00");
                let byte = u8::from_str_radix(hex, 16).unwrap_or(0);
                if matches!(byte, b'.' | b'/' | b'\\' | 0x00..=0x1f | 0x7f) {
                    return false;
                }
                i += 3;
            }
            _ => return false,
        }
    }
    !path.split('/').any(|s| s == "." || s == "..")
}

/// Written as the URL itself.
impl serde::Serialize for ImageUrl {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.url)
    }
}

/// Read back with every check of [`ImageUrl::parse`] but the host list,
/// which belongs to the adapter that first read the URL: a host must
/// still be a plain lower-case name. What reads it back (a copy kept on
/// disk) is checked again by the fetcher's own host list before anything
/// is downloaded.
impl<'de> serde::Deserialize<'de> for ImageUrl {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        let host = raw
            .strip_prefix(SCHEME)
            .and_then(|rest| rest.split('/').next())
            .filter(|h| {
                !h.is_empty()
                    && h.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-'
                    })
            })
            .ok_or_else(|| serde::de::Error::custom("not an image URL"))?;
        Self::parse(&raw, &[host]).ok_or_else(|| serde::de::Error::custom("not an image URL"))
    }
}

impl fmt::Debug for ImageUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ImageUrl").field(&self.url).finish()
    }
}

impl fmt::Display for ImageUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.url)
    }
}

/// A colour in 8-bit sRGB, e.g. a cover's dominant colour for a
/// placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// Reads `#rrggbb`; `None` for anything else.
    #[must_use]
    pub fn parse_hex(s: &str) -> Option<Self> {
        let hex = s.strip_prefix('#')?;
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let at = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        Some(Self(at(0)?, at(2)?, at(4)?))
    }
}

/// A work's cover in the sizes the tracker offers, largest first. Any of
/// them may be missing.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CoverImages {
    /// The largest size.
    pub extra_large: Option<ImageUrl>,
    /// The middle size.
    pub large: Option<ImageUrl>,
    /// The smallest size.
    pub medium: Option<ImageUrl>,
    /// The cover's dominant colour, for a placeholder while it loads.
    pub color: Option<Rgb>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTS: &[&str] = &["img.example.test"];

    #[test]
    fn a_url_read_back_passes_the_same_checks() {
        let url = ImageUrl::parse("https://img.example.test/a/b.png", HOSTS).unwrap();
        let text = serde_json::to_string(&url).unwrap();
        assert_eq!(text, r#""https://img.example.test/a/b.png""#);
        assert_eq!(serde_json::from_str::<ImageUrl>(&text).unwrap(), url);
        for bad in [
            r#""http://img.example.test/a.png""#,
            r#""https://img.example.test/../a.png""#,
            r#""https://IMG.example.test/a.png""#,
            r#""https://user@img.example.test/a.png""#,
            r#""https://img.example.test:8080/a.png""#,
            r#""https://img.example.test/a.png?x=1""#,
        ] {
            assert!(serde_json::from_str::<ImageUrl>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_plain_https_url_on_an_allowed_host_is_kept() {
        let u =
            ImageUrl::parse("https://img.example.test/media/cover/a-1_b~c%20.jpg", HOSTS).unwrap();
        assert_eq!(
            u.as_str(),
            "https://img.example.test/media/cover/a-1_b~c%20.jpg"
        );
        assert_eq!(u.host(), "img.example.test");
        assert_eq!(u.path(), "/media/cover/a-1_b~c%20.jpg");
        assert_eq!(u.to_string(), u.as_str());
        // The host is compared and kept in lower case.
        let upper = ImageUrl::parse("https://IMG.Example.TEST/a.png", HOSTS).unwrap();
        assert_eq!(upper.as_str(), "https://img.example.test/a.png");
    }

    #[test]
    fn everything_else_is_refused() {
        let long = format!("https://img.example.test/{}", "a".repeat(MAX_URL_LEN));
        for bad in [
            "",
            "http://img.example.test/a.jpg",
            "HTTPS://img.example.test/a.jpg",
            "ftp://img.example.test/a.jpg",
            "//img.example.test/a.jpg",
            "https://img.example.test",
            "https://other.example.test/a.jpg",
            "https://img.example.test.evil.test/a.jpg",
            "https://evil.test/img.example.test/a.jpg",
            "https://user@img.example.test/a.jpg",
            "https://img.example.test@evil.test/a.jpg",
            "https://img.example.test:8443/a.jpg",
            "https://img.example.test/a.jpg?size=1",
            "https://img.example.test/a.jpg#x",
            "https://img.example.test/../a.jpg",
            "https://img.example.test/a/./b.jpg",
            "https://img.example.test/a%2.jpg",
            "https://img.example.test/a%zz.jpg",
            "https://img.example.test/%2e%2e/a.jpg",
            "https://img.example.test/%2E%2E/a.jpg",
            "https://img.example.test/a/%2e/b.jpg",
            "https://img.example.test/a%2fb.jpg",
            "https://img.example.test/a%2Fb.jpg",
            "https://img.example.test/a%5cb.jpg",
            "https://img.example.test/a%5Cb.jpg",
            "https://img.example.test/a%00b.jpg",
            "https://img.example.test/a%0Ab.jpg",
            "https://img.example.test/a%1fb.jpg",
            "https://img.example.test/a%7Fb.jpg",
            "https://img.example.test/a b.jpg",
            "https://img.example.test/a\nb.jpg",
            "https://img.example.test/a\\b.jpg",
            "https://img.example.test/é.jpg",
            "javascript:alert(1)",
            &long,
        ] {
            assert_eq!(ImageUrl::parse(bad, HOSTS), None, "{bad:?}");
        }
        assert_eq!(ImageUrl::parse("https://img.example.test/a.jpg", &[]), None);
    }

    #[test]
    fn colours_are_read_from_hex() {
        assert_eq!(Rgb::parse_hex("#50c9FE"), Some(Rgb(0x50, 0xc9, 0xfe)));
        for bad in ["", "50c9fe", "#50c9f", "#50c9fe0", "#zzzzzz", "#+1+1+1"] {
            assert_eq!(Rgb::parse_hex(bad), None, "{bad:?}");
        }
    }
}
