// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Searching the user's feeds.
//!
//! A [`Feed`] runs one query and returns [`Release`]s: items that passed
//! the [link rules](crate::link), each with the link it may be fetched
//! by. [`HttpFeed`] is the real one, over the network rules of
//! [`Network`]; `FakeFeed` (behind the `test-support` feature) answers
//! from memory. [`search_all`] queries several feeds at once and hands
//! each feed's answer, or its error, back on its own.
//!
//! Every call blocks: run it on a worker thread. One feed runs one
//! request at a time, starting at least [`FetchLimits::min_interval`]
//! after the last, and all feeds share a [`Limiter`] that bounds how
//! many requests are in flight at once, so a search across many feeds
//! stays polite to each server and to the user's connection. A search
//! given a [`Cancel`] stops waiting for its turn or its place in the
//! limiter once it is set, and sends nothing more; a request already
//! sent runs to its answer or its timeout.
//!
//! The key never leaves [`ApiKey`] and the expanded URL: errors carry no
//! URL, server text is redacted ([`crate::template::redact`]) before it
//! is kept, and no type here prints a URL with its query.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use url::Url;

use crate::Limits;
use crate::feed::{self, Caps, CapsCategory, FeedError, FeedItem, FeedKind};
use domain::magnet::Magnet;

use crate::link::{self, DropCounts, ReleaseLink, TorrentUrl};
use crate::net::{Client, Expect, Fetched};
pub use crate::net::{MAX_REDIRECTS, Network};
use crate::template::{ApiKey, Placeholder, TemplateError, TemplateValues, UrlTemplate, redact};

#[cfg(test)]
mod tests;

/// Requests in flight at once across every feed, by default.
pub const DEFAULT_MAX_REQUESTS: usize = 4;
/// The default [`FetchLimits::min_interval`]: 2 s.
pub const DEFAULT_MIN_INTERVAL: Duration = Duration::from_secs(2);
/// The default [`FetchLimits::max_torrent_bytes`]: 4 MiB.
pub const DEFAULT_MAX_TORRENT_BYTES: usize = 4 * 1024 * 1024;
/// Titles a [`TestReport`] shows, at most.
pub const TEST_SAMPLE: usize = 5;

/// Time and size bounds for one feed request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FetchLimits {
    /// Name resolution and TCP connect, each.
    pub connect_timeout: Duration,
    /// The longest wait for any single read or write.
    pub read_timeout: Duration,
    /// The whole request, redirects and body included.
    pub total_timeout: Duration,
    /// The parser's bounds; the body is capped at
    /// [`Limits::max_document_bytes`] while it streams.
    pub parse: Limits,
    /// Largest .torrent file accepted, in bytes.
    pub max_torrent_bytes: usize,
    /// The shortest time between the starts of two requests to one feed
    /// (searches, caps and torrent files alike).
    pub min_interval: Duration,
}

impl Default for FetchLimits {
    /// Connect 10 s, each read 15 s, the whole answer 30 s; the parser's
    /// default bounds (8 MiB); .torrent files up to
    /// [`DEFAULT_MAX_TORRENT_BYTES`]; [`DEFAULT_MIN_INTERVAL`] between
    /// requests to one feed.
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(15),
            total_timeout: Duration::from_secs(30),
            parse: Limits::DEFAULT,
            max_torrent_bytes: DEFAULT_MAX_TORRENT_BYTES,
            min_interval: DEFAULT_MIN_INTERVAL,
        }
    }
}

/// How often a stopped search notices, at most, while it waits.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Stops a search: once set, it waits no longer for its turn and sends
/// no more requests. Clones share the flag.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    /// Stops every search given this token, or a clone of it.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether [`Cancel::cancel`] was called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// Sleeps for `wait`, or less if it is set meanwhile. Returns
    /// whether it is set.
    #[must_use]
    pub fn sleep(&self, wait: Duration) -> bool {
        let end = Instant::now() + wait;
        loop {
            if self.is_cancelled() {
                return true;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            std::thread::sleep(left.min(CANCEL_POLL));
        }
    }
}

/// What to search for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// The search text. A feed whose template has no `{query}` is
    /// fetched as is and its items filtered on this text.
    pub text: String,
    /// A season number, for `{season}`.
    pub season: Option<u32>,
    /// An episode number, for `{episode}`.
    pub episode: Option<u32>,
}

impl Query {
    /// A query for `text` alone.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

/// One item that passed the link rules.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// The item, its `link` cleared (the kept link is [`Release::link`])
    /// and the feed's key redacted from its text fields.
    pub item: FeedItem,
    /// Where its torrent comes from.
    pub link: ReleaseLink,
}

/// What one feed answered.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchResults {
    /// The format the answer was read as.
    pub kind: FeedKind,
    /// The items kept, in document order.
    pub releases: Vec<Release>,
    /// Items dropped by the link rules, per reason.
    pub dropped: DropCounts,
    /// Items the parser dropped for having no title or link at all.
    pub skipped: usize,
    /// Items of a feed without `{query}` left out for not matching the
    /// query text.
    pub filtered: usize,
    /// The parser's item cap was reached.
    pub truncated: bool,
    /// A syntax error ended the document early.
    pub incomplete: bool,
}

/// What a feed's "Test" button shows.
#[derive(Clone, Debug, PartialEq)]
pub struct TestReport {
    /// The format the answer was read as.
    pub kind: FeedKind,
    /// Items kept.
    pub kept: usize,
    /// Items dropped by the link rules, per reason.
    pub dropped: DropCounts,
    /// Items the parser dropped.
    pub skipped: usize,
    /// The parser's item cap was reached.
    pub truncated: bool,
    /// A syntax error ended the document early.
    pub incomplete: bool,
    /// The first titles kept, at most [`TEST_SAMPLE`].
    pub sample: Vec<String>,
    /// For a Torznab feed, what its capabilities request (`t=caps`)
    /// gave; `None` for other feeds. A failure here does not fail the
    /// test: some indexers search fine without answering it.
    pub caps: Option<Result<Caps, SearchError>>,
}

impl From<&SearchResults> for TestReport {
    fn from(r: &SearchResults) -> Self {
        Self {
            kind: r.kind,
            kept: r.releases.len(),
            dropped: r.dropped,
            skipped: r.skipped,
            truncated: r.truncated,
            incomplete: r.incomplete,
            sample: r
                .releases
                .iter()
                .take(TEST_SAMPLE)
                .map(|r| r.item.title.clone())
                .collect(),
            caps: None,
        }
    }
}

/// Why a redirect was not followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectError {
    /// More than [`MAX_REDIRECTS`].
    TooMany,
    /// To another scheme (`https` to `http` or the reverse).
    SchemeChanged,
    /// A `Location` that is not a URL.
    Invalid,
}

impl fmt::Display for RedirectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooMany => "too many redirects",
            Self::SchemeChanged => "to another scheme",
            Self::Invalid => "to an address that is not valid",
        })
    }
}

/// Why a search failed. None of these hold a URL or a key.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SearchError {
    /// The template could not be filled in (a key is missing, a value is
    /// too long).
    #[error("the feed address could not be built: {0}")]
    Template(TemplateError),
    /// Plain `http` to a feed that is not allowed it.
    #[error("this feed must use https")]
    PlainHttp,
    /// Not an `http` or `https` URL, or one with credentials.
    #[error("the feed address is not a valid https address")]
    BadUrl,
    /// A public feed reached for this machine or the local network.
    #[error("the feed's address is on this computer or the local network")]
    LocalAddress,
    /// A local feed reached for an address outside the local network.
    #[error("the feed's address is not on this computer or the local network")]
    NotLocal,
    /// A redirect the rules do not follow.
    #[error("the feed redirected in a way that is not followed: {0}")]
    Redirect(RedirectError),
    /// 401 or 403: the key is probably wrong.
    #[error("the feed refused access (HTTP {0}); check its key")]
    Unauthorized(u16),
    /// 429.
    #[error("the feed asks to slow down; try again later")]
    RateLimited,
    /// Another status that is not success.
    #[error("the feed answered with HTTP {0}")]
    Status(u16),
    /// The body is over the parser's document limit.
    #[error("the feed's answer is over {limit} bytes")]
    TooLarge {
        /// The limit, in bytes.
        limit: usize,
    },
    /// A `Content-Type` that is not a feed, as the server gave it
    /// (token characters only, at most 64).
    #[error("the feed answered with {0}, not a feed")]
    ContentType(String),
    /// A timeout, connecting or reading.
    #[error("the feed did not answer in time")]
    Timeout,
    /// The name did not resolve or nothing answered.
    #[error("the feed could not be reached")]
    Unreachable,
    /// The TLS handshake or certificate check failed.
    #[error("the feed's secure connection failed")]
    Tls,
    /// Any other transport failure.
    #[error("the connection to the feed failed")]
    Connection,
    /// The answer is not a feed, or is the indexer's error document
    /// (its description with the key redacted).
    #[error("{0}")]
    Feed(FeedError),
    /// A .torrent answer that is not a bencoded dictionary.
    #[error("the feed's torrent file is not a torrent")]
    NotATorrent,
    /// The feed's code failed unexpectedly; other feeds are unaffected.
    #[error("the feed failed unexpectedly")]
    Failed,
    /// The search was stopped ([`Cancel`]) before it sent its request.
    #[error("the search was stopped")]
    Cancelled,
}

/// A feed that can be searched.
pub trait Feed: Send + Sync {
    /// The caller's id for the feed, copied into every item.
    fn id(&self) -> &str;
    /// The user's name for the feed.
    fn name(&self) -> &str;
    /// Whether [`search_all`] queries it.
    fn enabled(&self) -> bool;
    /// Runs one query.
    ///
    /// # Errors
    ///
    /// A [`SearchError`]; it concerns this feed only.
    fn search(&self, query: &Query) -> Result<SearchResults, SearchError>;
    /// Runs one query unless `cancel` is set first. A feed that waits
    /// before it sends its request stops waiting once it is set.
    ///
    /// # Errors
    ///
    /// As [`Feed::search`]; [`SearchError::Cancelled`] once stopped.
    fn search_until(&self, query: &Query, cancel: &Cancel) -> Result<SearchResults, SearchError> {
        if cancel.is_cancelled() {
            return Err(SearchError::Cancelled);
        }
        self.search(query)
    }
    /// For a Torznab feed, its capabilities (`t=caps`): search modes and
    /// categories, so the editor offers the indexer's own. `None` for
    /// other feeds.
    fn caps(&self) -> Option<Result<Caps, SearchError>> {
        None
    }
    /// Runs one query, and [`Feed::caps`], and sums up what came back,
    /// for the feed editor.
    ///
    /// # Errors
    ///
    /// As [`Feed::search`].
    fn test(&self, query: &Query) -> Result<TestReport, SearchError> {
        let caps = self.caps();
        let mut report = TestReport::from(&self.search(query)?);
        report.caps = caps;
        Ok(report)
    }
    /// Fetches the torrent behind a link this feed returned.
    ///
    /// # Errors
    ///
    /// A [`SearchError`]; [`SearchError::NotATorrent`] when the answer is
    /// plainly not a .torrent file.
    fn torrent(&self, url: &TorrentUrl) -> Result<TorrentFile, SearchError>;
}

/// What a torrent link gave.
#[derive(Clone, PartialEq, Eq)]
pub enum TorrentFile {
    /// The .torrent file's bytes, unchecked beyond their first byte and
    /// their size: hand them to the torrent crate's metainfo validator.
    Bytes(Vec<u8>),
    /// The link redirected to a magnet.
    Magnet(Magnet),
}

impl fmt::Debug for TorrentFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bytes(b) => write!(f, "Bytes({} bytes)", b.len()),
            Self::Magnet(m) => f.debug_tuple("Magnet").field(m).finish(),
        }
    }
}

/// Bounds the requests in flight across feeds. Clones share the count.
#[derive(Clone)]
pub struct Limiter(Arc<LimiterInner>);

struct LimiterInner {
    max: usize,
    busy: Mutex<usize>,
    freed: Condvar,
    /// How often a waiter looks at its [`Cancel`] while it waits.
    poll: Duration,
    /// Waiters asleep on `freed`, for tests that need one waiting.
    #[cfg(test)]
    waiting: std::sync::atomic::AtomicUsize,
}

impl fmt::Debug for Limiter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Limiter").field("max", &self.0.max).finish()
    }
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_REQUESTS)
    }
}

impl Limiter {
    /// A limiter of `max` requests at once (at least one).
    #[must_use]
    pub fn new(max: usize) -> Self {
        Self::with_poll(max, CANCEL_POLL)
    }

    fn with_poll(max: usize, poll: Duration) -> Self {
        Self(Arc::new(LimiterInner {
            max: max.max(1),
            busy: Mutex::new(0),
            freed: Condvar::new(),
            poll,
            #[cfg(test)]
            waiting: std::sync::atomic::AtomicUsize::new(0),
        }))
    }

    /// Waits for a free slot, or for `cancel` to be set (`None`); the
    /// slot is given back when the guard drops.
    fn acquire(&self, cancel: &Cancel) -> Option<Slot<'_>> {
        let mut busy = self.0.busy.lock().unwrap_or_else(PoisonError::into_inner);
        while *busy >= self.0.max {
            if cancel.is_cancelled() {
                return None;
            }
            #[cfg(test)]
            self.0.waiting.fetch_add(1, Ordering::SeqCst);
            busy = self
                .0
                .freed
                .wait_timeout(busy, self.0.poll)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            #[cfg(test)]
            self.0.waiting.fetch_sub(1, Ordering::SeqCst);
        }
        if cancel.is_cancelled() {
            // A slot is free and this waiter does not take it: the wakeup
            // it may have taken from a freed slot goes to the next one,
            // which would otherwise sleep until its next poll.
            self.0.freed.notify_one();
            return None;
        }
        *busy += 1;
        Some(Slot(&self.0))
    }
}

struct Slot<'a>(&'a LimiterInner);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut busy = self.0.busy.lock().unwrap_or_else(PoisonError::into_inner);
        *busy -= 1;
        self.0.freed.notify_one();
    }
}

/// A feed as the user configured it.
#[derive(Clone)]
pub struct FeedConfig {
    /// The caller's id for the feed.
    pub id: String,
    /// The user's name for it.
    pub name: String,
    /// Its URL template.
    pub template: UrlTemplate,
    /// Its key, for `{apikey}`.
    pub api_key: Option<ApiKey>,
    /// Torznab category ids, sent comma separated in `{category}`.
    pub categories: Vec<u32>,
    /// Which addresses it may reach; see [`Network::of`].
    pub network: Network,
    /// What the user said it is. Only [`FeedKind::Torznab`] changes
    /// anything: it has [`Feed::caps`]. Answers are read whatever their
    /// format.
    pub kind: FeedKind,
    /// Whether [`search_all`] queries it.
    pub enabled: bool,
}

impl fmt::Debug for FeedConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FeedConfig")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("template", &self.template)
            .field("api_key", &self.api_key)
            .field("categories", &self.categories)
            .field("network", &self.network)
            .field("kind", &self.kind)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// A feed over HTTP.
pub struct HttpFeed {
    config: FeedConfig,
    client: Client,
    /// A local feed's client for torrent links on other origins, which
    /// the link rules allow only as `https` to public hosts.
    public: Option<Client>,
    limiter: Limiter,
    /// Held for the whole of a request: one at a time per feed. Holds
    /// when the last one started.
    turn: Mutex<Option<Instant>>,
    min_interval: Duration,
    parse: Limits,
}

impl fmt::Debug for HttpFeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpFeed")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl HttpFeed {
    /// A feed that shares `limiter` with the others.
    ///
    /// # Errors
    ///
    /// [`SearchError::Template`] when the template needs a key and none
    /// is given; the address errors of a request when the template's own
    /// host or scheme is not one `config.network` allows.
    pub fn new(
        config: FeedConfig,
        limiter: Limiter,
        limits: FetchLimits,
    ) -> Result<Self, SearchError> {
        let client = Client::new(config.network, limits);
        let public = matches!(config.network, Network::Local { .. })
            .then(|| Client::new(Network::Public, limits));
        Self::with_client(config, limiter, limits, client, public)
    }

    #[cfg(test)]
    fn with_test_net(
        config: FeedConfig,
        limiter: Limiter,
        limits: FetchLimits,
        test: crate::net::TestNet,
    ) -> Result<Self, SearchError> {
        let client = Client::with_test_net(config.network, limits, test.clone());
        let public = matches!(config.network, Network::Local { .. })
            .then(|| Client::with_test_net(Network::Public, limits, test));
        Self::with_client(config, limiter, limits, client, public)
    }

    fn with_client(
        config: FeedConfig,
        limiter: Limiter,
        limits: FetchLimits,
        client: Client,
        public: Option<Client>,
    ) -> Result<Self, SearchError> {
        if config.template.uses(Placeholder::ApiKey) && config.api_key.is_none() {
            return Err(SearchError::Template(TemplateError::MissingApiKey));
        }
        let origin = Url::parse(config.template.origin()).map_err(|_| SearchError::BadUrl)?;
        client.precheck(&origin)?;
        Ok(Self {
            config,
            client,
            public,
            limiter,
            turn: Mutex::new(None),
            min_interval: limits.min_interval,
            parse: limits.parse,
        })
    }

    /// The configuration it was built with.
    #[must_use]
    pub fn config(&self) -> &FeedConfig {
        &self.config
    }

    /// Runs one request in this feed's turn: after the previous one is
    /// done and at least [`FetchLimits::min_interval`] after it started,
    /// and within the shared [`Limiter`], which is not held while
    /// waiting out the interval. Once `cancel` is set it stops waiting
    /// and sends nothing ([`SearchError::Cancelled`]); a request it
    /// waits behind on this feed still runs to its end first.
    fn in_turn<T>(
        &self,
        cancel: &Cancel,
        request: impl FnOnce() -> Result<T, SearchError>,
    ) -> Result<T, SearchError> {
        let mut last = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(wait) = last.and_then(|t| self.min_interval.checked_sub(t.elapsed()))
            && cancel.sleep(wait)
        {
            return Err(SearchError::Cancelled);
        }
        let _slot = self.limiter.acquire(cancel).ok_or(SearchError::Cancelled)?;
        *last = Some(Instant::now());
        request()
    }

    fn run(&self, query: &Query, cancel: &Cancel) -> Result<SearchResults, SearchError> {
        let config = &self.config;
        let key = config.api_key.as_ref();
        let categories = config
            .categories
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let plain = !config.template.uses(Placeholder::Query);
        let values = TemplateValues {
            query: (!plain).then_some(query.text.as_str()),
            season: query.season,
            episode: query.episode,
            category: (!categories.is_empty()).then_some(categories.as_str()),
            api_key: key,
        };
        let expanded = config
            .template
            .expand(&values)
            .map_err(SearchError::Template)?;
        let url = Url::parse(expanded.expose()).map_err(|_| SearchError::BadUrl)?;
        let fetched = self.in_turn(cancel, || self.client.get(&url, Expect::Feed));
        let body = match fetched.map_err(|e| self.scrub_error(e))? {
            Fetched::Body(body) => body,
            Fetched::Magnet(_) => return Err(SearchError::Connection),
        };
        let parsed = feed::parse(&body, &config.id, &self.parse).map_err(|e| feed_error(e, key))?;
        Ok(keep(
            parsed,
            &url,
            key,
            plain.then_some(query.text.as_str()),
        ))
    }
}

impl HttpFeed {
    /// The capabilities URL: the template's path with `t=caps` and only
    /// the key parameters of its query. Like the expanded URL it holds the
    /// key; it is never shown.
    fn caps_url(&self) -> Result<Url, SearchError> {
        let values = TemplateValues {
            api_key: self.config.api_key.as_ref(),
            ..TemplateValues::default()
        };
        let expanded = self
            .config
            .template
            .expand(&values)
            .map_err(SearchError::Template)?;
        let mut url = Url::parse(expanded.expose()).map_err(|_| SearchError::BadUrl)?;
        let keys: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| KEY_PARAMS.iter().any(|p| k.eq_ignore_ascii_case(p)))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        url.set_fragment(None);
        url.set_query(None);
        url.query_pairs_mut()
            .append_pair("t", "caps")
            .extend_pairs(keys.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        Ok(url)
    }

    fn fetch_caps(&self) -> Result<Caps, SearchError> {
        let url = self.caps_url()?;
        let key = self.config.api_key.as_ref();
        let fetched = self.in_turn(&Cancel::default(), || self.client.get(&url, Expect::Feed));
        let body = match fetched.map_err(|e| self.scrub_error(e))? {
            Fetched::Body(body) => body,
            Fetched::Magnet(_) => return Err(SearchError::Connection),
        };
        feed::parse_caps(&body, &self.parse)
            .map(|caps| scrub_caps(caps, key))
            .map_err(|e| feed_error(e, key))
    }

    /// `e` with the key taken out of the server's text it may carry (a
    /// `Content-Type`, lower-cased).
    fn scrub_error(&self, e: SearchError) -> SearchError {
        match e {
            SearchError::ContentType(shown) => {
                SearchError::ContentType(scrub_folded(&shown, self.config.api_key.as_ref()))
            }
            other => other,
        }
    }
}

/// A capabilities answer with `key` redacted from its text; modes and
/// parameters come lower-cased, so the key is also looked for that way.
fn scrub_caps(mut caps: Caps, key: Option<&ApiKey>) -> Caps {
    fn categories(list: &mut [CapsCategory], key: Option<&ApiKey>) {
        for c in list {
            c.name = scrub_folded(&c.name, key);
            categories(&mut c.subcategories, key);
        }
    }
    if key.is_none() {
        return caps;
    }
    caps.server_title = caps.server_title.map(|t| scrub_folded(&t, key));
    for search in &mut caps.searches {
        search.mode = scrub_folded(&search.mode, key);
        for p in &mut search.params {
            *p = scrub_folded(p, key);
        }
    }
    categories(&mut caps.categories, key);
    caps
}

/// [`scrub`], then the same for the key in lower case, for text the
/// parser or the client lower-cased.
fn scrub_folded(text: &str, key: Option<&ApiKey>) -> String {
    let Some(k) = key else {
        return text.to_owned();
    };
    let once = redact(text, k);
    match ApiKey::new(&k.expose().to_ascii_lowercase()) {
        Ok(lower) => redact(&once, &lower),
        Err(_) => once,
    }
}

/// Query parameter names that carry a key, kept in the caps URL.
const KEY_PARAMS: [&str; 4] = ["apikey", "api_key", "api-key", "passkey"];

/// A parser error as a search error, an indexer's text redacted.
fn feed_error(e: FeedError, key: Option<&ApiKey>) -> SearchError {
    match e {
        FeedError::Indexer { code, description } => SearchError::Feed(FeedError::Indexer {
            code: scrub(&code, key),
            description: scrub(&description, key),
        }),
        other => SearchError::Feed(other),
    }
}

impl Feed for HttpFeed {
    fn caps(&self) -> Option<Result<Caps, SearchError>> {
        (self.config.kind == FeedKind::Torznab).then(|| self.fetch_caps())
    }

    fn id(&self) -> &str {
        &self.config.id
    }

    fn name(&self) -> &str {
        &self.config.name
    }

    fn enabled(&self) -> bool {
        self.config.enabled
    }

    fn search(&self, query: &Query) -> Result<SearchResults, SearchError> {
        self.run(query, &Cancel::default())
    }

    fn search_until(&self, query: &Query, cancel: &Cancel) -> Result<SearchResults, SearchError> {
        self.run(query, cancel)
    }

    fn torrent(&self, url: &TorrentUrl) -> Result<TorrentFile, SearchError> {
        let url = Url::parse(url.expose()).map_err(|_| SearchError::BadUrl)?;
        // The feed's own origin goes through the feed's rules; any other
        // origin is a public https host, as the link rules required.
        // A redirect off the feed's own origin is a link from elsewhere
        // too: it goes out under the public rules as well.
        let own = url.origin().ascii_serialization() == self.config.template.origin();
        let fetched = self.in_turn(&Cancel::default(), || match &self.public {
            Some(public) if !own => public.get(&url, Expect::Torrent),
            public => self
                .client
                .get_or_elsewhere(&url, Expect::Torrent, public.as_ref()),
        });
        let fetched = fetched.map_err(|e| self.scrub_error(e))?;
        match fetched {
            Fetched::Body(bytes) if bytes.first() == Some(&b'd') => Ok(TorrentFile::Bytes(bytes)),
            Fetched::Body(_) => Err(SearchError::NotATorrent),
            Fetched::Magnet(link) => Magnet::parse(&link)
                .map(TorrentFile::Magnet)
                .map_err(|_| SearchError::Redirect(RedirectError::Invalid)),
        }
    }
}

/// `text` with `key` redacted, if there is one.
fn scrub(text: &str, key: Option<&ApiKey>) -> String {
    key.map_or_else(|| text.to_owned(), |k| redact(text, k))
}

/// Applies the link rules (and, for a feed without `{query}`, the
/// client-side filter on `filter`) to a parsed feed. `url` is the URL it
/// was requested at.
fn keep(
    parsed: feed::Feed,
    url: &Url,
    key: Option<&ApiKey>,
    filter: Option<&str>,
) -> SearchResults {
    let mut out = SearchResults {
        kind: parsed.kind,
        releases: Vec::with_capacity(parsed.items.len()),
        dropped: DropCounts::default(),
        skipped: parsed.skipped,
        filtered: 0,
        truncated: parsed.truncated,
        incomplete: parsed.incomplete,
    };
    for mut item in parsed.items {
        if let Some(text) = filter
            && !matches_query(&item.title, text)
        {
            out.filtered += 1;
            continue;
        }
        match link::choose(&item, url, key) {
            Ok(link) => {
                item.link = None;
                if let Some(k) = key {
                    item.title = redact(&item.title, k);
                    item.guid = item.guid.map(|g| redact(&g, k));
                    for c in &mut item.categories {
                        *c = redact(c, k);
                    }
                    for (name, value) in &mut item.attributes {
                        *name = redact(name, k);
                        *value = redact(value, k);
                    }
                }
                out.releases.push(Release { item, link });
            }
            Err(reason) => out.dropped.add(reason),
        }
    }
    out
}

/// Whether `title` holds every word of `query`, both compared as anime
/// and manga titles are ([`parser::matching::romanise`]): case, width,
/// accents and punctuation folded, long vowels read as one (`ou`, `oo`,
/// `oh` and `uu` as `o` and `u`), and a hyphen inside a word either
/// splitting it or dropped (`Exam-ple` is `exam ple` and `example`), so
/// `Examplou` meets `Exam-plo`. An empty query matches everything.
#[must_use]
pub fn matches_query(title: &str, query: &str) -> bool {
    let title: std::collections::HashSet<String> = forms(title).into_iter().flatten().collect();
    forms(query)
        .iter()
        .any(|words| words.iter().all(|w| title.contains(w)))
}

/// The words of `text` respelled, with its in-word hyphens read as
/// spaces, then dropped.
fn forms(text: &str) -> [Vec<String>; 2] {
    let words = |s: &str| -> Vec<String> {
        parser::matching::romanise(s)
            .split(' ')
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect()
    };
    [words(text), words(&joined(text))]
}

/// `text` with every hyphen between two letters or digits taken out.
fn joined(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let hyphen = |c: char| matches!(c, '-' | '\u{2010}' | '\u{2011}');
    chars
        .iter()
        .enumerate()
        .filter(|&(i, &c)| {
            !(hyphen(c)
                && i > 0
                && chars[i - 1].is_alphanumeric()
                && chars.get(i + 1).is_some_and(|n| n.is_alphanumeric()))
        })
        .map(|(_, &c)| c)
        .collect()
}

/// One feed's answer from [`search_all`].
#[derive(Debug)]
pub struct FeedOutcome {
    /// Its position in the slice given to [`search_all`].
    pub index: usize,
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// What it answered.
    pub result: Result<SearchResults, SearchError>,
}

/// Runs `query` on every enabled feed of `feeds` at once and calls `each`
/// with each feed's outcome as soon as it is in, on the calling thread.
/// A slow feed never delays another's outcome; one failing, even by
/// panicking, never affects another. Returns once every feed is done.
/// Requests still go through each feed's own turn and the shared
/// [`Limiter`].
pub fn search_all(feeds: &[&dyn Feed], query: &Query, each: impl FnMut(FeedOutcome)) {
    search_all_until(feeds, query, &Cancel::default(), each);
}

/// [`search_all`], each feed searched with [`Feed::search_until`]: once
/// `cancel` is set, the feeds still waiting for their turn or their
/// place in the [`Limiter`] answer [`SearchError::Cancelled`] at once
/// and send nothing, so their places go to other searches.
pub fn search_all_until(
    feeds: &[&dyn Feed],
    query: &Query,
    cancel: &Cancel,
    mut each: impl FnMut(FeedOutcome),
) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        for (index, feed) in feeds.iter().enumerate() {
            if !feed.enabled() {
                continue;
            }
            let tx = tx.clone();
            scope.spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    feed.search_until(query, cancel)
                }))
                .unwrap_or(Err(SearchError::Failed));
                let _ = tx.send(FeedOutcome {
                    index,
                    id: feed.id().to_owned(),
                    name: feed.name().to_owned(),
                    result,
                });
            });
        }
        drop(tx);
        for outcome in rx {
            each(outcome);
        }
    });
}
