// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! URL templates for user-added feeds.
//!
//! A template is an `http` or `https` URL with placeholders in its path or
//! query: `{query}`, `{season}`, `{episode}`, `{category}` and `{apikey}`.
//! `{{` and `}}` stand for literal braces. For example, a Torznab search:
//!
//! ```text
//! https://indexer.example.org/api?t=tvsearch&q={query}&season={season}&ep={episode}&apikey={apikey}
//! ```
//!
//! Values are percent-encoded strictly: everything but the RFC 3986
//! unreserved characters (`A-Z a-z 0-9 - . _ ~`) is escaped, so a value can
//! never add a parameter, a path segment or a fragment. Placeholders are
//! refused in the scheme, host and port, so a value can never change where
//! the request goes.
//!
//! Neither [`UrlTemplate`] nor [`ExpandedUrl`] shows its path or query in
//! `Debug`, and [`ApiKey`] never shows its value, so logging any of them
//! cannot leak a key.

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
        let sample = render(&parts, |_| "x".to_owned());
        let url = check_url(&sample)?;
        Ok(Self {
            raw: raw.to_owned(),
            parts,
            origin: url.origin().ascii_serialization(),
        })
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
        let text = Zeroizing::new(render(&self.parts, |placeholder| match placeholder {
            Placeholder::Query => encode(values.query.unwrap_or("")),
            Placeholder::Season => values.season.map_or_else(String::new, |n| n.to_string()),
            Placeholder::Episode => values.episode.map_or_else(String::new, |n| n.to_string()),
            Placeholder::Category => encode(values.category.unwrap_or("")),
            Placeholder::ApiKey => values
                .api_key
                .map_or_else(String::new, |k| encode(k.expose())),
        }));
        let url = check_url(&text)?;
        Ok(ExpandedUrl {
            origin: self.origin.clone(),
            path: url.path().to_owned(),
            url: Zeroizing::new(url.as_str().to_owned()),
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

/// A template with its values filled in, ready to request. `Debug` shows
/// only the origin and the path; the query, where keys live, is hidden.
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

fn render(parts: &[Part], mut value: impl FnMut(Placeholder) -> String) -> String {
    let mut out = String::new();
    for part in parts {
        match part {
            Part::Literal(text) => out.push_str(text),
            Part::Placeholder(p) => out.push_str(&value(*p)),
        }
    }
    out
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
#[must_use]
pub fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(b"0123456789ABCDEF"[usize::from(byte >> 4)]));
            out.push(char::from(b"0123456789ABCDEF"[usize::from(byte & 0xF)]));
        }
    }
    out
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
}
