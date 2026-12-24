// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! URL templates for user-added feeds.
//!
//! A template is an `http` or `https` URL with placeholders in its path or
//! query: `{query}`, `{season}`, `{episode}`, `{category}` and `{apikey}`,
//! the last only in the query. `{{` and `}}` stand for literal braces.
//! For example, a Torznab search:
//!
//! ```text
//! https://indexer.example.org/api?t=tvsearch&q={query}&season={season}&ep={episode}&apikey={apikey}
//! ```
//!
//! Values are percent-encoded strictly: everything but the RFC 3986
//! unreserved characters (`A-Z a-z 0-9 - . _ ~`) is escaped, so a value can
//! never add a parameter, a path segment or a fragment. A value that would
//! make a path segment of only dots (`.`, `..`), which URL parsers resolve
//! away, is refused, so a value can never change the path either.
//! Placeholders are refused in the scheme, host and port, so a value can
//! never change where the request goes.
//!
//! [`UrlTemplate`] never shows its path or query in `Debug`;
//! [`ExpandedUrl`] shows its path only when no value went into it, and
//! never its query; [`ApiKey`] never shows its value. As `{apikey}` is
//! accepted only in the query, logging any of them cannot leak a key.
//! [`redact`] takes a key out of any other text (a link in an item, a
//! server's message) in every form a URL gives it.
//!
//! # Wiping the key
//!
//! The key, and every URL built with it, live in buffers that are wiped
//! when dropped ([`Zeroizing`]), sized up front so that they never
//! reallocate and leave a copy behind. What cannot be wiped from here:
//! the text a key was read from before [`ApiKey::new`], a key typed into
//! the template literally, the url crate's own short-lived buffers while
//! it checks an expanded URL, and whatever the HTTP client copies.

use std::fmt;

use url::Url;
use zeroize::Zeroizing;

/// Longest template accepted, in bytes.
pub const MAX_TEMPLATE_BYTES: usize = 2048;
/// Longest value accepted for a placeholder, in bytes before encoding.
pub const MAX_VALUE_BYTES: usize = 512;
/// Longest API key accepted, in bytes.
pub const MAX_API_KEY_BYTES: usize = 256;

/// A placeholder in a template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placeholder {
    /// `{query}`: the search text.
    Query,
    /// `{season}`: a season number.
    Season,
    /// `{episode}`: an episode number.
    Episode,
    /// `{category}`: a category, as the feed names it.
    Category,
    /// `{apikey}`: the user's API key for the feed.
    ApiKey,
}

impl Placeholder {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "query" => Self::Query,
            "season" => Self::Season,
            "episode" => Self::Episode,
            "category" => Self::Category,
            "apikey" => Self::ApiKey,
            _ => return None,
        })
    }
}

/// Why a template or an expansion was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    /// Longer than [`MAX_TEMPLATE_BYTES`].
    #[error("the template is longer than {MAX_TEMPLATE_BYTES} bytes")]
    TooLong,
    /// Holds whitespace or control characters.
    #[error("the template holds whitespace or control characters")]
    InvalidCharacter,
    /// A `{` without its `}`, or a lone `}`.
    #[error("the template has an unbalanced brace")]
    UnbalancedBrace,
    /// A placeholder that is not one of the five known names.
    #[error("unknown placeholder {{{0}}}")]
    UnknownPlaceholder(String),
    /// A placeholder in the scheme, host or port.
    #[error("placeholders are allowed only in the path and query")]
    PlaceholderInOrigin,
    /// `{apikey}` in the path or the fragment.
    #[error("the API key placeholder is allowed only in the query")]
    ApiKeyOutsideQuery,
    /// A path segment of only dots (`.`, `..`, or their escapes), in the
    /// template or made by a value.
    #[error("a path segment would be '.' or '..'")]
    DotSegment,
    /// Not a valid absolute URL.
    #[error("the template is not a valid URL")]
    InvalidUrl,
    /// A scheme other than `http` or `https`.
    #[error("only http and https feeds are supported")]
    UnsupportedScheme,
    /// A user name or password in the URL.
    #[error("the URL must not hold a user name or password")]
    Credentials,
    /// The template uses `{apikey}` and no key was given.
    #[error("the template needs an API key")]
    MissingApiKey,
    /// A value longer than [`MAX_VALUE_BYTES`].
    #[error("a value is longer than {MAX_VALUE_BYTES} bytes")]
    ValueTooLong,
    /// An API key that is empty, too long or holds control characters.
    #[error("the API key is empty, too long or holds control characters")]
    InvalidApiKey,
}

#[derive(Clone, PartialEq, Eq)]
enum Part {
    Literal(String),
    Placeholder(Placeholder),
}

/// A validated URL template.
#[derive(Clone, PartialEq, Eq)]
pub struct UrlTemplate {
    raw: String,
    parts: Vec<Part>,
    origin: String,
    /// The path as written, placeholders included, when it has any.
    path_pattern: Option<String>,
}

impl UrlTemplate {
    /// Validates a template.
    ///
    /// # Errors
    ///
    /// A [`TemplateError`] when the template is too long, malformed, uses
    /// an unknown placeholder or a placeholder outside the path and query,
    /// is not an `http`/`https` URL, or holds credentials.
    pub fn parse(template: &str) -> Result<Self, TemplateError> {
        let raw = template.trim();
        if raw.len() > MAX_TEMPLATE_BYTES {
            return Err(TemplateError::TooLong);
        }
        if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(TemplateError::InvalidCharacter);
        }
        let parts = tokenize(raw)?;
        // The origin (scheme, host, port) ends at the first '/', '?' or
        // '#' after "scheme://"; no brace may appear before that.
        let after_scheme = raw.find("://").ok_or(TemplateError::InvalidUrl)? + 3;
        let origin_end = raw[after_scheme..]
            .find(['/', '?', '#'])
            .map_or(raw.len(), |i| after_scheme + i);
        if raw[..origin_end].contains(['{', '}']) {
            return Err(TemplateError::PlaceholderInOrigin);
        }
        let mut section = Section::Path;
        let mut in_path = false;
        for part in &parts {
            match part {
                Part::Literal(text) => section = section.after(text),
                Part::Placeholder(Placeholder::ApiKey) if section != Section::Query => {
                    return Err(TemplateError::ApiKeyOutsideQuery);
                }
                Part::Placeholder(_) => in_path |= section == Section::Path,
            }
        }
        let mut sample = String::new();
        render_into(&parts, &mut sample, |_, out| out.push('x'));
        if has_dot_segment(&sample) {
            return Err(TemplateError::DotSegment);
        }
        let url = check_url(&sample)?;
        let path_pattern = in_path.then(|| {
            let rest = &raw[origin_end..];
            rest[..rest.find(['?', '#']).unwrap_or(rest.len())].to_owned()
        });
        Ok(Self {
            raw: raw.to_owned(),
            parts,
            origin: url.origin().ascii_serialization(),
            path_pattern,
        })
    }

    /// The scheme, host and port the template requests, as
    /// `https://host[:port]`: they never depend on a value.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The template as given (trimmed), for storing in the configuration.
    /// It may hold a key the user typed in literally: do not log it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Whether the template uses this placeholder.
    #[must_use]
    pub fn uses(&self, placeholder: Placeholder) -> bool {
        self.parts.contains(&Part::Placeholder(placeholder))
    }

    /// Fills in the placeholders. Missing values expand to nothing, except
    /// `{apikey}`, which is required when used.
    ///
    /// # Errors
    ///
    /// [`TemplateError::MissingApiKey`] when the template uses `{apikey}`
    /// and `values` has none, [`TemplateError::ValueTooLong`] for an
    /// oversized value, and the URL errors of [`UrlTemplate::parse`] if
    /// the result is somehow not a valid URL.
    pub fn expand(&self, values: &TemplateValues<'_>) -> Result<ExpandedUrl, TemplateError> {
        for value in [values.query, values.category].into_iter().flatten() {
            if value.len() > MAX_VALUE_BYTES {
                return Err(TemplateError::ValueTooLong);
            }
        }
        if self.uses(Placeholder::ApiKey) && values.api_key.is_none() {
            return Err(TemplateError::MissingApiKey);
        }
        // Room for every value at its longest encoding (three bytes per
        // byte), so the buffer holding the key never reallocates.
        let room = self
            .parts
            .iter()
            .map(|part| match part {
                Part::Literal(text) => text.len(),
                Part::Placeholder(Placeholder::Query) => 3 * values.query.map_or(0, str::len),
                Part::Placeholder(Placeholder::Category) => 3 * values.category.map_or(0, str::len),
                Part::Placeholder(Placeholder::ApiKey) => {
                    3 * values.api_key.map_or(0, |k| k.expose().len())
                }
                Part::Placeholder(Placeholder::Season | Placeholder::Episode) => 10,
            })
            .sum::<usize>();
        let mut text = Zeroizing::new(String::with_capacity(room));
        render_into(
            &self.parts,
            &mut text,
            |placeholder, out| match placeholder {
                Placeholder::Query => encode_into(values.query.unwrap_or(""), out),
                Placeholder::Season => push_number(values.season, out),
                Placeholder::Episode => push_number(values.episode, out),
                Placeholder::Category => encode_into(values.category.unwrap_or(""), out),
                Placeholder::ApiKey => {
                    if let Some(key) = values.api_key {
                        encode_into(key.expose(), out);
                    }
                }
            },
        );
        if has_dot_segment(&text) {
            return Err(TemplateError::DotSegment);
        }
        let url = check_url(&text)?;
        let path = match &self.path_pattern {
            Some(pattern) => pattern.clone(),
            None => url.path().to_owned(),
        };
        // The parsed URL's own buffer is moved out, not copied, so the one
        // copy left is wiped on drop.
        Ok(ExpandedUrl {
            origin: self.origin.clone(),
            path,
            url: Zeroizing::new(String::from(url)),
        })
    }
}

impl fmt::Debug for UrlTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UrlTemplate")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

/// Values for the placeholders of a template.
#[derive(Clone, Copy, Debug, Default)]
pub struct TemplateValues<'a> {
    /// The search text, for `{query}`.
    pub query: Option<&'a str>,
    /// A season number, for `{season}`.
    pub season: Option<u32>,
    /// An episode number, for `{episode}`.
    pub episode: Option<u32>,
    /// A category, for `{category}`.
    pub category: Option<&'a str>,
    /// The key, for `{apikey}`.
    pub api_key: Option<&'a ApiKey>,
}

/// A feed API key. Its `Debug` never shows the value, and the memory is
/// wiped when it is dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(Zeroizing<String>);

impl ApiKey {
    /// Wraps a key, trimmed.
    ///
    /// # Errors
    ///
    /// [`TemplateError::InvalidApiKey`] when the key is empty, longer than
    /// [`MAX_API_KEY_BYTES`] or holds whitespace or control characters.
    pub fn new(key: &str) -> Result<Self, TemplateError> {
        let key = key.trim();
        if key.is_empty()
            || key.len() > MAX_API_KEY_BYTES
            || key.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(TemplateError::InvalidApiKey);
        }
        Ok(Self(Zeroizing::new(key.to_owned())))
    }

    /// The key itself, for the secret store.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(<redacted>)")
    }
}

/// What a key, or text it was in, prints as once redacted.
pub const REDACTED: &str = "<redacted>";

/// `text` with every copy of `key` replaced by [`REDACTED`], in any of
/// the forms it takes in a URL: as it is, percent-encoded with upper- or
/// lowercase hex digits, form-encoded (a space as `+`), or any mix of
/// these within one copy, as a client that encodes only some characters
/// produces.
#[must_use]
pub fn redact(text: &str, key: &ApiKey) -> String {
    let key = key.expose().as_bytes();
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if let Some(end) = match_key(bytes, at, key) {
            out.extend_from_slice(REDACTED.as_bytes());
            at = end;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    // A match starts at a key's first byte or at '%', and covers whole
    // characters, so the bytes left are still UTF-8.
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Where a copy of `key` that starts at `at` in `text` ends, if one does.
/// Each byte of the key may appear as itself or as `%XX` (either case);
/// a space also as `+`.
fn match_key(text: &[u8], at: usize, key: &[u8]) -> Option<usize> {
    if key.is_empty() {
        return None;
    }
    let mut i = at;
    for &k in key {
        match text.get(i)? {
            &b if b == k => i += 1,
            b'+' if k == b' ' => i += 1,
            b'%' => {
                let hex = text.get(i + 1..i + 3)?;
                let value = std::str::from_utf8(hex)
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())?;
                if value != k {
                    return None;
                }
                i += 3;
            }
            _ => return None,
        }
    }
    Some(i)
}

/// A template with its values filled in, ready to request. `Debug` shows
/// only the origin and the path, and the path as the template wrote it
/// when values went into it; the query, where keys live, is hidden.
#[derive(Clone, PartialEq, Eq)]
pub struct ExpandedUrl {
    origin: String,
    path: String,
    url: Zeroizing<String>,
}

impl ExpandedUrl {
    /// The full URL, key included: hand it to the HTTP client, never to a
    /// log.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.url
    }
}

impl fmt::Debug for ExpandedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExpandedUrl")
            .field("origin", &self.origin)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

fn tokenize(raw: &str) -> Result<Vec<Part>, TemplateError> {
    let mut parts = Vec::new();
    let mut literal = String::new();
    let mut chars = raw.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '{' if chars.peek().is_some_and(|&(_, n)| n == '{') => {
                chars.next();
                literal.push('{');
            }
            '}' if chars.peek().is_some_and(|&(_, n)| n == '}') => {
                chars.next();
                literal.push('}');
            }
            '}' => return Err(TemplateError::UnbalancedBrace),
            '{' => {
                let rest = &raw[at + 1..];
                let end = rest.find('}').ok_or(TemplateError::UnbalancedBrace)?;
                let name = &rest[..end];
                if name.contains('{') {
                    return Err(TemplateError::UnbalancedBrace);
                }
                let placeholder = Placeholder::from_name(name).ok_or_else(|| {
                    TemplateError::UnknownPlaceholder(name.chars().take(32).collect())
                })?;
                if !literal.is_empty() {
                    parts.push(Part::Literal(std::mem::take(&mut literal)));
                }
                parts.push(Part::Placeholder(placeholder));
                for _ in 0..=name.chars().count() {
                    chars.next();
                }
            }
            _ => literal.push(c),
        }
    }
    if !literal.is_empty() {
        parts.push(Part::Literal(literal));
    }
    Ok(parts)
}

/// Where in the URL a part of the template sits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Path,
    Query,
    Fragment,
}

impl Section {
    /// The section after a literal: a `?` starts the query, a `#` the
    /// fragment. Values cannot hold either, as they are encoded.
    fn after(self, literal: &str) -> Self {
        let mut section = self;
        for c in literal.chars() {
            section = match (section, c) {
                (Self::Path, '?') => Self::Query,
                (Self::Path | Self::Query, '#') => Self::Fragment,
                (section, _) => section,
            };
        }
        section
    }
}

fn render_into(parts: &[Part], out: &mut String, mut value: impl FnMut(Placeholder, &mut String)) {
    for part in parts {
        match part {
            Part::Literal(text) => out.push_str(text),
            Part::Placeholder(p) => value(*p, out),
        }
    }
}

fn push_number(number: Option<u32>, out: &mut String) {
    use fmt::Write as _;
    if let Some(n) = number {
        let _ = write!(out, "{n}");
    }
}

/// Whether the path of an absolute URL has a segment that URL parsers
/// resolve away: `.` or `..`, with any dot written `%2e`. Backslashes
/// count as slashes, as they do in `http` URLs.
fn has_dot_segment(text: &str) -> bool {
    let Some(after_scheme) = text.find("://").map(|i| i + 3) else {
        return false;
    };
    let rest = &text[after_scheme..];
    let Some(start) = rest.find(['/', '\\', '?', '#']) else {
        return false;
    };
    let path = &rest[start..];
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
    path.split(['/', '\\']).any(|segment| {
        let dots = segment.to_ascii_lowercase().replace("%2e", ".");
        dots == "." || dots == ".."
    })
}

fn check_url(text: &str) -> Result<Url, TemplateError> {
    let url = Url::parse(text).map_err(|_| TemplateError::InvalidUrl)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(TemplateError::UnsupportedScheme);
    }
    if url.host().is_none() {
        return Err(TemplateError::InvalidUrl);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(TemplateError::Credentials);
    }
    Ok(url)
}

/// Percent-encodes everything but the RFC 3986 unreserved characters.
///
/// The result is an ordinary `String`, not wiped on drop: secrets go
/// through [`UrlTemplate::expand`], which encodes them into a wiped buffer.
#[must_use]
pub fn encode(value: &str) -> String {
    let mut out = String::with_capacity(3 * value.len());
    encode_into(value, &mut out);
    out
}

/// [`encode`], appending to `out`.
fn encode_into(value: &str, out: &mut String) {
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(b"0123456789ABCDEF"[usize::from(byte >> 4)]));
            out.push(char::from(b"0123456789ABCDEF"[usize::from(byte & 0xF)]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str =
        "https://indexer.example.org/api?t=search&q={query}&cat={category}&apikey={apikey}";

    fn key() -> ApiKey {
        ApiKey::new("secret-key-123").unwrap()
    }

    #[test]
    fn expands_with_strict_encoding() {
        let template = UrlTemplate::parse(SEARCH).unwrap();
        let key = key();
        let url = template
            .expand(&TemplateValues {
                query: Some("Sample Title & more/#?=ü"),
                category: Some("5000"),
                api_key: Some(&key),
                ..TemplateValues::default()
            })
            .unwrap();
        assert_eq!(
            url.expose(),
            "https://indexer.example.org/api?t=search&q=Sample%20Title%20%26%20more%2F%23%3F%3D%C3%BC&cat=5000&apikey=secret-key-123"
        );
    }

    #[test]
    fn season_and_episode() {
        let template =
            UrlTemplate::parse("http://feed.example.com/rss/{season}/{episode}?q={query}").unwrap();
        let url = template
            .expand(&TemplateValues {
                season: Some(2),
                episode: Some(13),
                ..TemplateValues::default()
            })
            .unwrap();
        assert_eq!(url.expose(), "http://feed.example.com/rss/2/13?q=");
    }

    #[test]
    fn debug_never_shows_the_key() {
        let template = UrlTemplate::parse(SEARCH).unwrap();
        let key = key();
        let url = template
            .expand(&TemplateValues {
                api_key: Some(&key),
                ..TemplateValues::default()
            })
            .unwrap();
        for shown in [
            format!("{template:?}"),
            format!("{url:?}"),
            format!("{key:?}"),
        ] {
            assert!(!shown.contains("secret-key-123"), "{shown}");
            assert!(!shown.contains("apikey"), "{shown}");
        }
        assert!(format!("{url:?}").contains("indexer.example.org"));
        let literal = UrlTemplate::parse("https://a.example.org/x?apikey=typed-in").unwrap();
        assert!(!format!("{literal:?}").contains("typed-in"));
    }

    #[test]
    fn literal_braces() {
        let template = UrlTemplate::parse("https://a.example.org/{{x}}?q={query}").unwrap();
        let url = template.expand(&TemplateValues::default()).unwrap();
        assert_eq!(url.expose(), "https://a.example.org/%7Bx%7D?q=");
    }

    #[test]
    fn refuses_bad_templates() {
        let cases = [
            ("file:///etc/feed.xml", TemplateError::UnsupportedScheme),
            (
                "ftp://a.example.org/{query}",
                TemplateError::UnsupportedScheme,
            ),
            ("javascript:alert(1)", TemplateError::InvalidUrl),
            ("https://user:pw@a.example.org/", TemplateError::Credentials),
            ("https://user@a.example.org/", TemplateError::Credentials),
            (
                "https://{query}.example.org/",
                TemplateError::PlaceholderInOrigin,
            ),
            (
                "https://a.example.org:{season}/",
                TemplateError::PlaceholderInOrigin,
            ),
            (
                "{query}://a.example.org/",
                TemplateError::PlaceholderInOrigin,
            ),
            (
                "https://a.example.org/{nope}",
                TemplateError::UnknownPlaceholder("nope".into()),
            ),
            (
                "https://a.example.org/{query",
                TemplateError::UnbalancedBrace,
            ),
            (
                "https://a.example.org/query}",
                TemplateError::UnbalancedBrace,
            ),
            (
                "https://a.example.org/{{query}",
                TemplateError::UnbalancedBrace,
            ),
            ("https://a.example.org/a b", TemplateError::InvalidCharacter),
            (
                "https://a.example.org/\u{7}",
                TemplateError::InvalidCharacter,
            ),
            ("not a url", TemplateError::InvalidCharacter),
            ("relative/{query}", TemplateError::InvalidUrl),
        ];
        for (template, error) in cases {
            assert_eq!(UrlTemplate::parse(template), Err(error), "{template}");
        }
        let long = format!("https://a.example.org/{}", "a".repeat(MAX_TEMPLATE_BYTES));
        assert_eq!(UrlTemplate::parse(&long), Err(TemplateError::TooLong));
    }

    #[test]
    fn the_key_goes_only_in_the_query() {
        for template in [
            "https://a.example.org/{apikey}/rss",
            "https://a.example.org/rss/{apikey}?q={query}",
            "https://a.example.org/rss?q={query}#{apikey}",
        ] {
            assert_eq!(
                UrlTemplate::parse(template),
                Err(TemplateError::ApiKeyOutsideQuery),
                "{template}"
            );
        }
        // A `?` written as a literal brace pair's neighbour still starts
        // the query.
        assert!(UrlTemplate::parse("https://a.example.org/{{x}}?k={apikey}").is_ok());
    }

    #[test]
    fn debug_hides_values_in_the_path() {
        let template =
            UrlTemplate::parse("http://feed.example.com/rss/{season}/{query}?x=1").unwrap();
        let url = template
            .expand(&TemplateValues {
                query: Some("private-search"),
                season: Some(2),
                ..TemplateValues::default()
            })
            .unwrap();
        assert_eq!(
            url.expose(),
            "http://feed.example.com/rss/2/private-search?x=1"
        );
        let shown = format!("{url:?}");
        assert!(!shown.contains("private-search"), "{shown}");
        assert!(shown.contains("/rss/{season}/{query}"), "{shown}");
        // With no value in the path, the path itself is shown.
        let plain = UrlTemplate::parse("https://a.example.org/api?q={query}").unwrap();
        let url = plain.expand(&TemplateValues::default()).unwrap();
        assert!(format!("{url:?}").contains("\"/api\""));
    }

    #[test]
    fn values_never_make_dot_segments() {
        let template = UrlTemplate::parse("https://a.example.org/rss/{query}/feed").unwrap();
        let dotted = UrlTemplate::parse("https://a.example.org/rss/.{query}/feed").unwrap();
        for (t, value) in [
            (&template, "."),
            (&template, ".."),
            (&dotted, "."),
            (&dotted, ""),
        ] {
            assert_eq!(
                t.expand(&TemplateValues {
                    query: Some(value),
                    ..TemplateValues::default()
                }),
                Err(TemplateError::DotSegment),
                "{value:?}"
            );
        }
        for value in ["...", "a..", "..a", "%2e%2e", "./..", "\\.."] {
            let url = template
                .expand(&TemplateValues {
                    query: Some(value),
                    ..TemplateValues::default()
                })
                .unwrap();
            let parsed = Url::parse(url.expose()).unwrap();
            assert_eq!(
                parsed.path_segments().unwrap().count(),
                3,
                "{value:?} gave {}",
                url.expose()
            );
        }
        // Dots in the query are only text.
        let query = UrlTemplate::parse("https://a.example.org/rss?q={query}").unwrap();
        assert!(
            query
                .expand(&TemplateValues {
                    query: Some(".."),
                    ..TemplateValues::default()
                })
                .is_ok()
        );
        for literal in [
            "https://a.example.org/a/../b",
            "https://a.example.org/a/./b",
            "https://a.example.org/a/%2E%2e/b",
            "https://a.example.org/a\\..\\b",
        ] {
            assert_eq!(
                UrlTemplate::parse(literal),
                Err(TemplateError::DotSegment),
                "{literal}"
            );
        }
    }

    #[test]
    fn refuses_bad_values() {
        let template = UrlTemplate::parse(SEARCH).unwrap();
        assert_eq!(
            template.expand(&TemplateValues::default()),
            Err(TemplateError::MissingApiKey)
        );
        let key = key();
        let long = "a".repeat(MAX_VALUE_BYTES + 1);
        assert_eq!(
            template.expand(&TemplateValues {
                query: Some(&long),
                api_key: Some(&key),
                ..TemplateValues::default()
            }),
            Err(TemplateError::ValueTooLong)
        );
        for bad in ["", "  ", "a b", "a\nb", &"k".repeat(MAX_API_KEY_BYTES + 1)] {
            assert_eq!(
                ApiKey::new(bad),
                Err(TemplateError::InvalidApiKey),
                "{bad:?}"
            );
        }
    }

    const KEY: &str = "FICTIONAL-feed-key/0001+x";

    #[test]
    fn redaction_covers_mixed_and_form_encodings() {
        let k = ApiKey::new(KEY).unwrap();
        for url in [
            // Only some characters encoded, in either case.
            "https://indexer.example/api?apikey=FICTIONAL-feed-key/0001%2Bx&q=a",
            "https://indexer.example/api?apikey=FICTIONAL-feed-key%2F0001+x&q=a",
            "https://indexer.example/api?apikey=FICTIONAL-feed-key%2f0001%2Bx&q=a",
            // Unreserved characters needlessly encoded.
            "https://indexer.example/api?apikey=%46ICTIONAL-feed-key%2f0001%2bx&q=a",
            "https://indexer.example/api?apikey=%46%49CTIONAL%2Dfeed-key/0001+x&q=a",
        ] {
            assert_eq!(
                redact(url, &k),
                "https://indexer.example/api?apikey=<redacted>&q=a",
                "{url}"
            );
        }
        // Twice in one address, and next to text that only looks like it.
        let twice = format!("a={KEY}&b=FICTIONAL-feed-key%2F0001%2Bx&c=FICTIONAL-feed");
        assert_eq!(
            redact(&twice, &k),
            "a=<redacted>&b=<redacted>&c=FICTIONAL-feed"
        );
        // A '+' in the key stands for itself, not a space; a space in a
        // key (none are accepted, but the matcher allows it) as '+'.
        let spaced = ApiKey::new("FICTIONAL").unwrap();
        assert_eq!(redact("x=FICTIONAL%20", &spaced), "x=<redacted>%20");
        // Text that is not a URL, with other characters around it.
        assert_eq!(redact("é FICTIONAL é", &spaced), "é <redacted> é");
    }
}
