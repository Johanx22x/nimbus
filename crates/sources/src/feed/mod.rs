// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Parsing feed documents into neutral release items.
//!
//! [`parse`] reads RSS 2.0 (and RSS 1.0), Atom 1.0 and Torznab, which is
//! RSS 2.0 with `attr` extension elements (`<torznab:attr name="seeders"
//! value="12"/>`; Newznab's `newznab:attr` reads the same). Elements are
//! matched by local name, whatever their namespace prefix, so the common
//! extension elements for sizes, peers, info hashes and magnet links are
//! read too. [`parse_caps`] reads a Torznab capabilities (`t=caps`)
//! document.
//!
//! Parsing is tolerant: bad dates, missing fields, lone ampersands and
//! mismatched end tags do not fail the feed. A syntax error after the
//! root element ends parsing with the items read so far and
//! [`Feed::incomplete`] set. Fields that do not validate (a link that is
//! not `http`/`https`, a malformed magnet or info hash, a size that does
//! not parse) are left empty rather than failing the item.
//!
//! No DTD is read and no entity is expanded except the five predefined
//! ones and character references; see ADR 0017.

mod caps;

pub use caps::{Caps, CapsCategory, CapsLimits, SearchCapability, parse_caps};
use jiff::Timestamp;
use quick_xml::events::{BytesStart, Event};

use domain::download::InfoHash;
use domain::magnet::Magnet;

use crate::Limits;
use crate::size::parse_size;
use crate::text::{self, Capped};

/// Most categories kept per item.
const MAX_CATEGORIES: usize = 16;
/// Most link candidates, and most magnet candidates, kept per item.
const MAX_CANDIDATES: usize = 8;
/// Longest attribute name kept, in bytes.
const MAX_NAME_BYTES: usize = 64;

/// The format a document was read as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedKind {
    /// RSS 2.0 (or RSS 1.0) with no Torznab attributes.
    Rss,
    /// Atom 1.0.
    Atom,
    /// RSS 2.0 whose items carry Torznab (or Newznab) attributes.
    Torznab,
}

/// A parsed feed: its metadata and its items, in document order.
#[derive(Clone, Debug, PartialEq)]
pub struct Feed {
    /// The format it was read as.
    pub kind: FeedKind,
    /// The channel (or Atom feed) title.
    pub title: Option<String>,
    /// The channel (or Atom feed) link.
    pub link: Option<String>,
    /// The channel description (or Atom subtitle).
    pub description: Option<String>,
    /// The items, at most [`Limits::max_items`].
    pub items: Vec<FeedItem>,
    /// Items past [`Limits::max_items`] were dropped.
    pub truncated: bool,
    /// A syntax error ended parsing early; `items` holds what came before.
    pub incomplete: bool,
    /// Items dropped for having no title, link, magnet or info hash.
    pub skipped: usize,
}

/// One release from a feed, in a form that does not depend on the format.
#[derive(Clone, Debug, PartialEq)]
pub struct FeedItem {
    /// The title, with whitespace collapsed (and markup removed for Atom
    /// `type="html"` titles). Empty if the item had none.
    pub title: String,
    /// The torrent file URL (`http` or `https` only): a torrent
    /// enclosure first, then any enclosure, then the item link.
    pub link: Option<String>,
    /// A valid magnet link, if the item has one consistent with
    /// `infohash`: the first Torznab `magneturl` attribute is preferred,
    /// then the others in document order.
    pub magnet: Option<Magnet>,
    /// The info hash: given by the item (v1 or v2), or else the magnet's
    /// primary one.
    pub infohash: Option<InfoHash>,
    /// Size in bytes.
    pub size: Option<u64>,
    /// When it was published (or else last updated).
    pub published: Option<Timestamp>,
    /// Seeders, when the feed reports them.
    pub seeders: Option<u32>,
    /// Leechers, when the feed reports them (Torznab `peers` minus
    /// `seeders` when only those are given).
    pub leechers: Option<u32>,
    /// Categories as the feed names them, at most 16.
    pub categories: Vec<String>,
    /// The item's unique id (RSS `guid`, Atom `id`).
    pub guid: Option<String>,
    /// The Torznab download volume factor (0 means it does not count).
    pub download_volume_factor: Option<f64>,
    /// The Torznab upload volume factor.
    pub upload_volume_factor: Option<f64>,
    /// Other Torznab attributes, as name and value, at most
    /// [`Limits::max_attributes`].
    pub attributes: Vec<(String, String)>,
    /// The caller's id for the feed this item came from.
    pub source_feed: String,
}

/// Why a document could not be read as a feed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FeedError {
    /// The document is larger than [`Limits::max_document_bytes`].
    #[error("the document is {size} bytes, over the limit of {limit}")]
    TooLarge {
        /// Its size.
        size: usize,
        /// The limit.
        limit: usize,
    },
    /// Elements nest deeper than [`Limits::max_depth`].
    #[error("elements nest deeper than {limit} levels")]
    TooDeep {
        /// The limit.
        limit: usize,
    },
    /// Not XML, or broken before its root element.
    #[error("the document is not well-formed XML")]
    Malformed,
    /// Well-formed, but its root is not one this parser reads.
    #[error("the document is not an RSS, Atom or Torznab feed")]
    NotAFeed,
    /// A Torznab or Newznab error response (`<error code=… description=…/>`).
    #[error("the indexer answered with error {code}: {description}")]
    Indexer {
        /// The error code, as given.
        code: String,
        /// The description, as given (cut to the field limit).
        description: String,
    },
}

/// Parses a feed document. `source_feed` is the caller's id for the feed,
/// copied into every item.
///
/// # Errors
///
/// A [`FeedError`] when the document is too large or too deep, not a
/// feed, broken before its root element, or an indexer error response.
pub fn parse(bytes: &[u8], source_feed: &str, limits: &Limits) -> Result<Feed, FeedError> {
    if bytes.len() > limits.max_document_bytes {
        return Err(FeedError::TooLarge {
            size: bytes.len(),
            limit: limits.max_document_bytes,
        });
    }
    let text = text::decode(bytes);
    Parser::new(source_feed, limits).run(&text)
}

/// Parses a date as feeds write it: RFC 2822 (RSS, with the obsolete zone
/// names and a wrong weekday tolerated), RFC 3339 (Atom), or a date and
/// time with no offset, read as UTC. Anything else is `None`.
#[must_use]
pub fn parse_date(text: &str) -> Option<Timestamp> {
    let text = text.trim();
    if text.is_empty() || text.len() > 128 {
        return None;
    }
    jiff::fmt::rfc2822::DateTimeParser::new()
        .relaxed_weekday(true)
        .parse_timestamp(text)
        .ok()
        .or_else(|| text.parse::<Timestamp>().ok())
        .or_else(|| {
            let civil = text.parse::<jiff::civil::DateTime>().ok()?;
            jiff::tz::TimeZone::UTC.to_timestamp(civil).ok()
        })
}

/// Which item or channel field a text capture fills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Title,
    Link,
    Guid,
    Published,
    Updated,
    Category,
    Size,
    Seeders,
    Leechers,
    Peers,
    InfoHash,
    Magnet,
    Description,
}

/// Text being collected for one field, until the element at `depth` ends.
struct Capture {
    field: Field,
    depth: usize,
    html: bool,
    buffer: Capped,
}

/// Fields of an item as read, before validation.
#[derive(Default)]
struct RawItem {
    title: Option<String>,
    title_html: bool,
    /// Link candidates with their rank (lower wins), at most
    /// [`MAX_CANDIDATES`].
    links: Vec<(u8, String)>,
    /// The first Torznab `magneturl` attribute, preferred over the rest.
    preferred_magnet: Option<String>,
    /// Other magnet candidates, at most [`MAX_CANDIDATES`].
    magnets: Vec<String>,
    guid: Option<String>,
    published: Option<String>,
    updated: Option<String>,
    categories: Vec<String>,
    /// Sizes with their rank (lower wins).
    sizes: Vec<(u8, String)>,
    seeders: Option<String>,
    leechers: Option<String>,
    peers: Option<String>,
    infohash: Option<String>,
    download_volume_factor: Option<String>,
    upload_volume_factor: Option<String>,
    attributes: Vec<(String, String)>,
}

struct Parser<'a> {
    source_feed: &'a str,
    limits: &'a Limits,
    feed: Feed,
    /// Local names of the open elements, lower-cased.
    stack: Vec<String>,
    /// The open item and the depth of its element.
    item: Option<(usize, RawItem)>,
    capture: Option<Capture>,
    torznab: bool,
}

impl<'a> Parser<'a> {
    fn new(source_feed: &'a str, limits: &'a Limits) -> Self {
        Self {
            source_feed,
            limits,
            feed: Feed {
                kind: FeedKind::Rss,
                title: None,
                link: None,
                description: None,
                items: Vec::new(),
                truncated: false,
                incomplete: false,
                skipped: 0,
            },
            stack: Vec::new(),
            item: None,
            capture: None,
            torznab: false,
        }
    }

    fn run(mut self, text: &str) -> Result<Feed, FeedError> {
        let mut reader = text::reader(text);
        let mut rooted = false;
        loop {
            let event = match reader.read_event() {
                Ok(event) => event,
                Err(_) if rooted => {
                    self.feed.incomplete = true;
                    break;
                }
                Err(_) => return Err(FeedError::Malformed),
            };
            match event {
                Event::Start(tag) => {
                    if !rooted {
                        self.root(&tag)?;
                        rooted = true;
                    }
                    self.open(&tag, false)?;
                    self.stack.push(text::local_name(&tag));
                }
                Event::Empty(tag) => {
                    if !rooted {
                        self.root(&tag)?;
                        // An empty root: a feed with nothing in it.
                        break;
                    }
                    self.open(&tag, true)?;
                }
                Event::End(_) => {
                    self.stack.pop();
                    self.close();
                    if self.feed.truncated || (rooted && self.stack.is_empty()) {
                        break;
                    }
                }
                Event::Text(t) => self.push_text(&t.xml10_content()),
                Event::CData(t) => self.push_text(&t.xml10_content()),
                Event::GeneralRef(r) => {
                    if let Some(capture) = &mut self.capture {
                        text::push_reference(&mut capture.buffer, &r);
                    }
                }
                Event::Eof => {
                    if !rooted {
                        return Err(FeedError::NotAFeed);
                    }
                    if !self.stack.is_empty() {
                        self.feed.incomplete = true;
                    }
                    break;
                }
                // The DTD is never read: `<!DOCTYPE …>` is skipped whole.
                Event::DocType(_) | Event::Decl(_) | Event::PI(_) | Event::Comment(_) => {}
            }
        }
        // An item cut off by an early end is still kept.
        if let Some((_, raw)) = self.item.take()
            && !self.feed.truncated
        {
            self.finish_item(raw);
        }
        if self.torznab {
            self.feed.kind = FeedKind::Torznab;
        }
        Ok(self.feed)
    }

    fn root(&mut self, tag: &BytesStart<'_>) -> Result<(), FeedError> {
        let max = self.limits.max_field_bytes;
        match text::local_name(tag).as_str() {
            "rss" | "rdf" => self.feed.kind = FeedKind::Rss,
            "feed" => self.feed.kind = FeedKind::Atom,
            "error" => {
                return Err(FeedError::Indexer {
                    code: text::attribute(tag, "code", MAX_NAME_BYTES).unwrap_or_default(),
                    description: text::attribute(tag, "description", max).unwrap_or_default(),
                });
            }
            _ => return Err(FeedError::NotAFeed),
        }
        Ok(())
    }

    fn push_text(&mut self, text: &str) {
        if let Some(capture) = &mut self.capture {
            capture.buffer.push_str(text);
        }
    }

    fn start_capture(&mut self, field: Field, html: bool) {
        if self.capture.is_none() {
            self.capture = Some(Capture {
                field,
                depth: self.stack.len(),
                html,
                buffer: Capped::new(self.limits.max_field_bytes),
            });
        }
    }

    /// Handles an opening (or `empty`) tag at depth `self.stack.len()`.
    /// Empty tags give attributes only: they start no item and no text.
    fn open(&mut self, tag: &BytesStart<'_>, empty: bool) -> Result<(), FeedError> {
        let depth = self.stack.len();
        if depth >= self.limits.max_depth {
            return Err(FeedError::TooDeep {
                limit: self.limits.max_depth,
            });
        }
        if self.capture.is_some() {
            // Inside a field (Atom xhtml text, say): only its text counts.
            return Ok(());
        }
        let name = text::local_name(tag);
        let max = self.limits.max_field_bytes;
        match &mut self.item {
            None if name == "item" || name == "entry" => {
                if empty {
                    self.feed.skipped += 1;
                } else if self.feed.items.len() >= self.limits.max_items {
                    self.feed.truncated = true;
                } else {
                    self.item = Some((depth, RawItem::default()));
                }
            }
            None => {
                let parent = self.stack.last().map(String::as_str);
                if matches!(parent, Some("channel" | "feed")) {
                    self.open_channel_field(tag, &name, empty);
                }
            }
            Some((item_depth, raw)) if depth == *item_depth + 1 => {
                let field = match name.as_str() {
                    "title" => {
                        raw.title_html = is_html(tag);
                        Some(Field::Title)
                    }
                    "link" => {
                        if let Some(href) = text::attribute(tag, "href", max) {
                            let rel = text::attribute(tag, "rel", MAX_NAME_BYTES);
                            let kind = text::attribute(tag, "type", MAX_NAME_BYTES);
                            let rank = match (rel.as_deref(), kind.as_deref()) {
                                (_, Some(t)) if is_bittorrent(t) => 0,
                                (Some("enclosure"), _) => 1,
                                _ => 3,
                            };
                            raw.add_link(rank, href);
                            None
                        } else {
                            Some(Field::Link)
                        }
                    }
                    "enclosure" => {
                        if let Some(url) = text::attribute(tag, "url", max) {
                            let kind = text::attribute(tag, "type", MAX_NAME_BYTES);
                            let rank = u8::from(!kind.as_deref().is_some_and(is_bittorrent));
                            raw.add_link(rank, url);
                        }
                        if let Some(length) = text::attribute(tag, "length", MAX_NAME_BYTES) {
                            raw.sizes.push((2, length));
                        }
                        None
                    }
                    "guid" | "id" => Some(Field::Guid),
                    "pubdate" | "published" | "issued" => Some(Field::Published),
                    "updated" | "date" | "modified" => Some(Field::Updated),
                    "category" => {
                        if let Some(term) = text::attribute(tag, "term", max) {
                            raw.add_category(term);
                            None
                        } else {
                            Some(Field::Category)
                        }
                    }
                    "size" | "contentlength" => Some(Field::Size),
                    "seeders" | "seeds" => Some(Field::Seeders),
                    "leechers" => Some(Field::Leechers),
                    "peers" => Some(Field::Peers),
                    "infohash" => Some(Field::InfoHash),
                    "magneturi" | "magneturl" | "magnet" => Some(Field::Magnet),
                    "attr" => {
                        self.torznab = true;
                        raw.add_attr(tag, self.limits);
                        None
                    }
                    _ => None,
                };
                if let Some(field) = field
                    && !empty
                {
                    let html = field == Field::Title && raw.title_html;
                    self.start_capture(field, html);
                }
            }
            Some(_) => {}
        }
        Ok(())
    }

    fn open_channel_field(&mut self, tag: &BytesStart<'_>, name: &str, empty: bool) {
        let max = self.limits.max_field_bytes;
        let field = match name {
            "title" => Some(Field::Title),
            "description" | "subtitle" => Some(Field::Description),
            "link" => {
                if let Some(href) = text::attribute(tag, "href", max) {
                    let rel = text::attribute(tag, "rel", MAX_NAME_BYTES);
                    if matches!(rel.as_deref(), None | Some("alternate"))
                        && self.feed.link.is_none()
                    {
                        self.feed.link = http_url(&href);
                    }
                    None
                } else {
                    Some(Field::Link)
                }
            }
            _ => None,
        };
        if let Some(field) = field
            && !empty
        {
            self.start_capture(field, is_html(tag));
        }
    }

    /// Handles an end tag; `self.stack` has already been popped.
    fn close(&mut self) {
        let depth = self.stack.len();
        if let Some(capture) = self.capture.take_if(|c| c.depth == depth) {
            let html = capture.html;
            let value = capture.buffer.finish();
            let value = if html {
                text::strip_html(&value)
            } else {
                value
            };
            match &mut self.item {
                Some((_, raw)) => raw.set(capture.field, value),
                None => self.set_channel(capture.field, value),
            }
            return;
        }
        if let Some((_, raw)) = self.item.take_if(|(d, _)| *d == depth) {
            self.finish_item(raw);
        }
    }

    fn set_channel(&mut self, field: Field, value: String) {
        if value.is_empty() {
            return;
        }
        match field {
            Field::Title => {
                self.feed.title.get_or_insert(value);
            }
            Field::Description => {
                self.feed.description.get_or_insert(value);
            }
            Field::Link if self.feed.link.is_none() => self.feed.link = http_url(&value),
            _ => {}
        }
    }

    fn finish_item(&mut self, raw: RawItem) {
        let item = raw.build(self.source_feed);
        if item.title.is_empty()
            && item.link.is_none()
            && item.magnet.is_none()
            && item.infohash.is_none()
        {
            self.feed.skipped += 1;
        } else {
            self.feed.items.push(item);
        }
    }
}

impl RawItem {
    fn add_link(&mut self, rank: u8, url: String) {
        if url.len() >= 7 && url[..7].eq_ignore_ascii_case("magnet:") {
            self.add_magnet(url);
        } else if self.links.len() < MAX_CANDIDATES {
            self.links.push((rank, url));
        }
    }

    fn add_magnet(&mut self, magnet: String) {
        if self.magnets.len() < MAX_CANDIDATES {
            self.magnets.push(magnet);
        }
    }

    fn add_category(&mut self, category: String) {
        if !category.is_empty()
            && self.categories.len() < MAX_CATEGORIES
            && !self.categories.contains(&category)
        {
            self.categories.push(category);
        }
    }

    fn add_attr(&mut self, tag: &BytesStart<'_>, limits: &Limits) {
        let (Some(name), Some(value)) = (
            text::attribute(tag, "name", MAX_NAME_BYTES),
            text::attribute(tag, "value", limits.max_field_bytes),
        ) else {
            return;
        };
        match name.to_ascii_lowercase().as_str() {
            "size" => self.sizes.push((0, value)),
            "seeders" => self.seeders = Some(value),
            "leechers" => self.leechers = Some(value),
            "peers" => self.peers = Some(value),
            "infohash" => self.infohash = Some(value),
            "magneturl" if self.preferred_magnet.is_none() => {
                self.preferred_magnet = Some(value);
            }
            "magneturl" => self.add_magnet(value),
            "category" => self.add_category(value),
            "downloadvolumefactor" => self.download_volume_factor = Some(value),
            "uploadvolumefactor" => self.upload_volume_factor = Some(value),
            _ if self.attributes.len() < limits.max_attributes => {
                self.attributes.push((name, value));
            }
            _ => {}
        }
    }

    fn set(&mut self, field: Field, value: String) {
        if value.is_empty() {
            return;
        }
        match field {
            Field::Title => {
                self.title.get_or_insert(value);
            }
            Field::Link => self.add_link(2, value),
            Field::Guid => {
                self.guid.get_or_insert(value);
            }
            Field::Published => {
                self.published.get_or_insert(value);
            }
            Field::Updated => {
                self.updated.get_or_insert(value);
            }
            Field::Category => self.add_category(value),
            Field::Size => self.sizes.push((1, value)),
            Field::Seeders => {
                self.seeders.get_or_insert(value);
            }
            Field::Leechers => {
                self.leechers.get_or_insert(value);
            }
            Field::Peers => {
                self.peers.get_or_insert(value);
            }
            Field::InfoHash => {
                self.infohash.get_or_insert(value);
            }
            Field::Magnet => self.add_magnet(value),
            Field::Description => {}
        }
    }

    fn build(mut self, source_feed: &str) -> FeedItem {
        self.links.sort_by_key(|(rank, _)| *rank);
        let link = self.links.iter().find_map(|(_, url)| http_url(url));
        let given_hash = self
            .infohash
            .as_deref()
            .and_then(|h| h.trim().parse::<InfoHash>().ok());
        let magnet = self
            .preferred_magnet
            .iter()
            .chain(&self.magnets)
            .filter_map(|m| Magnet::parse(m).ok())
            .find(|m| given_hash.is_none_or(|h| m.info_hashes().contains(h)));
        let infohash = given_hash.or_else(|| magnet.as_ref().map(|m| m.info_hashes().primary()));
        self.sizes.sort_by_key(|(rank, _)| *rank);
        let size = self.sizes.iter().find_map(|(_, s)| parse_size(s));
        let seeders = self.seeders.as_deref().and_then(count);
        let leechers = self.leechers.as_deref().and_then(count).or_else(|| {
            let peers = self.peers.as_deref().and_then(count)?;
            Some(peers.saturating_sub(seeders.unwrap_or(0)))
        });
        let published = self
            .published
            .as_deref()
            .and_then(parse_date)
            .or_else(|| self.updated.as_deref().and_then(parse_date));
        FeedItem {
            title: self.title.unwrap_or_default(),
            link,
            magnet,
            infohash,
            size,
            published,
            seeders,
            leechers,
            categories: self.categories,
            guid: self.guid,
            download_volume_factor: self.download_volume_factor.as_deref().and_then(factor),
            upload_volume_factor: self.upload_volume_factor.as_deref().and_then(factor),
            attributes: self.attributes,
            source_feed: source_feed.to_owned(),
        }
    }
}

fn is_html(tag: &BytesStart<'_>) -> bool {
    text::attribute(tag, "type", MAX_NAME_BYTES).is_some_and(|t| t.eq_ignore_ascii_case("html"))
}

fn is_bittorrent(media_type: &str) -> bool {
    media_type
        .trim()
        .eq_ignore_ascii_case("application/x-bittorrent")
}

/// An absolute `http` or `https` URL, as given (trimmed), or `None`.
fn http_url(text: &str) -> Option<String> {
    let text = text.trim();
    let url = url::Url::parse(text).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.host().is_some()).then(|| text.to_owned())
}

/// A non-negative count; values past `u32::MAX` are clamped.
fn count(text: &str) -> Option<u32> {
    let value: u64 = text.trim().parse().ok()?;
    Some(u32::try_from(value).unwrap_or(u32::MAX))
}

/// A finite volume factor between 0 and 1000.
fn factor(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.len() > 16 {
        return None;
    }
    text.parse::<f64>()
        .ok()
        .filter(|f| f.is_finite() && (0.0..=1000.0).contains(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_in_the_usual_forms() {
        let utc = |s: &str| parse_date(s).map(|t| t.to_string());
        let want = Some("2026-03-01T12:30:00Z".to_owned());
        assert_eq!(utc("Sun, 01 Mar 2026 12:30:00 +0000"), want);
        assert_eq!(utc("Mon, 01 Mar 2026 12:30:00 GMT"), want);
        assert_eq!(utc("01 Mar 2026 07:30:00 EST"), want);
        assert_eq!(utc("2026-03-01T12:30:00Z"), want);
        assert_eq!(utc("2026-03-01T14:30:00+02:00"), want);
        assert_eq!(utc("2026-03-01 12:30:00"), want);
        for bad in [
            "",
            "yesterday",
            "32 Mar 2026 00:00:00 +0000",
            "2026-13-01T00:00:00Z",
        ] {
            assert_eq!(parse_date(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn counts_and_factors() {
        assert_eq!(count(" 12 "), Some(12));
        assert_eq!(count("99999999999"), Some(u32::MAX));
        assert_eq!(count("-1"), None);
        assert_eq!(factor("0.5"), Some(0.5));
        assert_eq!(factor("NaN"), None);
        assert_eq!(factor("-1"), None);
    }

    #[test]
    fn only_http_links() {
        assert!(http_url("https://files.example.org/a.torrent").is_some());
        assert!(http_url("file:///etc/passwd").is_none());
        assert!(http_url("javascript:alert(1)").is_none());
        assert!(http_url("/relative.torrent").is_none());
    }
}
