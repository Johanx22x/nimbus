// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An in-memory [`Feed`] for other crates' tests and for building screens
//! before a real feed exists, behind the `test-support` feature. It never
//! touches the network.
//!
//! It answers from the releases [`FakeFeed::put`] gave it, keeping those
//! whose title holds every word of the query ([`matches_query`]), and
//! records every query in [`FakeFeed::queries`]. Failures are scripted:
//! [`FakeFeed::fail_next`] fails the next call, [`FakeFeed::set_error`]
//! every call, and [`FakeFeed::set_delay`] makes it slow.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use domain::download::InfoHash;
use domain::magnet::Magnet;

use crate::feed::{Caps, FeedItem, FeedKind};
use crate::link::{DropCounts, ReleaseLink, TorrentUrl};
use crate::search::{
    Cancel, Feed, Query, Release, SearchError, SearchResults, TorrentFile, matches_query,
};

/// A feed that answers from memory.
#[derive(Debug)]
pub struct FakeFeed {
    id: String,
    name: String,
    enabled: bool,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    releases: Vec<Release>,
    dropped: DropCounts,
    queries: Vec<Query>,
    fail_next: VecDeque<SearchError>,
    error: Option<SearchError>,
    delay: Duration,
    torrents: Vec<(String, TorrentFile)>,
    caps: Option<Result<Caps, SearchError>>,
    kind: Option<FeedKind>,
}

impl FakeFeed {
    /// An enabled, empty feed.
    #[must_use]
    pub fn new(id: &str, name: &str) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            enabled: true,
            state: Mutex::new(State::default()),
        }
    }

    /// The same feed, disabled.
    #[must_use]
    pub fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds releases to what it answers.
    pub fn put(&self, releases: impl IntoIterator<Item = Release>) {
        self.state().releases.extend(releases);
    }

    /// Reports these drop counts with every answer.
    pub fn set_dropped(&self, dropped: DropCounts) {
        self.state().dropped = dropped;
    }

    /// Fails the next call with `error`; queued calls fail in order.
    pub fn fail_next(&self, error: SearchError) {
        self.state().fail_next.push_back(error);
    }

    /// Fails every call with `error` until it is set to `None`.
    pub fn set_error(&self, error: Option<SearchError>) {
        self.state().error = error;
    }

    /// Waits this long before each answer.
    pub fn set_delay(&self, delay: Duration) {
        self.state().delay = delay;
    }

    /// Answers [`Feed::torrent`] for the link `url` with `file`; other
    /// links answer HTTP 404.
    pub fn put_torrent(&self, url: &str, file: TorrentFile) {
        self.state().torrents.push((url.to_owned(), file));
    }

    /// Answers as `kind` (Torznab, the default, when never set).
    pub fn set_kind(&self, kind: FeedKind) {
        self.state().kind = Some(kind);
    }

    /// What [`Feed::caps`] answers (`None`, the default, for a feed that
    /// is not Torznab).
    pub fn set_caps(&self, caps: Option<Result<Caps, SearchError>>) {
        self.state().caps = caps;
    }

    /// The queries it was asked, in order.
    #[must_use]
    pub fn queries(&self) -> Vec<Query> {
        self.state().queries.clone()
    }
}

impl Feed for FakeFeed {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    fn search(&self, query: &Query) -> Result<SearchResults, SearchError> {
        self.search_until(query, &Cancel::default())
    }

    /// Stopped before its delay is over, it answers
    /// [`SearchError::Cancelled`]; stopped before it starts, it records
    /// no query.
    fn search_until(&self, query: &Query, cancel: &Cancel) -> Result<SearchResults, SearchError> {
        if cancel.is_cancelled() {
            return Err(SearchError::Cancelled);
        }
        let delay = {
            let mut s = self.state();
            s.queries.push(query.clone());
            s.delay
        };
        if cancel.sleep(delay) {
            return Err(SearchError::Cancelled);
        }
        let mut s = self.state();
        if let Some(e) = s.fail_next.pop_front() {
            return Err(e);
        }
        if let Some(e) = &s.error {
            return Err(e.clone());
        }
        let releases: Vec<Release> = s
            .releases
            .iter()
            .filter(|r| matches_query(&r.item.title, &query.text))
            .cloned()
            .collect();
        Ok(SearchResults {
            kind: s.kind.unwrap_or(FeedKind::Torznab),
            filtered: s.releases.len() - releases.len(),
            releases,
            dropped: s.dropped,
            skipped: 0,
            truncated: false,
            incomplete: false,
        })
    }

    fn caps(&self) -> Option<Result<Caps, SearchError>> {
        self.state().caps.clone()
    }

    fn torrent(&self, url: &TorrentUrl) -> Result<TorrentFile, SearchError> {
        let s = self.state();
        if let Some(e) = &s.error {
            return Err(e.clone());
        }
        s.torrents
            .iter()
            .find(|(u, _)| u == url.expose())
            .map(|(_, f)| f.clone())
            .ok_or(SearchError::Status(404))
    }
}

/// A fictional release titled `title` whose torrent is at `url`, for feed
/// `feed`; [`FakeFeed::put_torrent`] gives what `url` answers.
#[must_use]
pub fn torrent_release(feed: &str, title: &str, url: &str) -> Release {
    let mut r = release(feed, title, 0);
    r.item.magnet = None;
    r.item.infohash = None;
    r.link = ReleaseLink::Torrent(TorrentUrl::new(url.to_owned(), None));
    r
}

/// A fictional release titled `title`, with a magnet made from `n`, for
/// feed `feed`.
///
/// # Panics
///
/// Never: the magnet it builds is always valid.
#[must_use]
pub fn release(feed: &str, title: &str, n: u8) -> Release {
    let hash = InfoHash::V1([n; 20]);
    let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{hash}")).expect("a valid magnet");
    Release {
        item: FeedItem {
            title: title.to_owned(),
            link: None,
            magnet: Some(magnet.clone()),
            infohash: Some(hash),
            size: Some(u64::from(n) * 100 * 1024 * 1024),
            published: None,
            seeders: Some(u32::from(n)),
            leechers: Some(1),
            categories: Vec::new(),
            guid: None,
            download_volume_factor: None,
            upload_volume_factor: None,
            attributes: Vec::new(),
            source_feed: feed.to_owned(),
        },
        link: ReleaseLink::Magnet(magnet),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_by_query_and_scripts_failures() {
        let f = FakeFeed::new("f1", "Fake");
        f.put([
            release("f1", "Example Manga v01", 1),
            release("f1", "Example Manga v02", 2),
            release("f1", "Other Story v01", 3),
        ]);
        let r = f.search(&Query::text("example manga")).unwrap();
        assert_eq!(r.releases.len(), 2);
        assert_eq!(r.filtered, 1);
        f.fail_next(SearchError::Timeout);
        assert_eq!(
            f.search(&Query::text("x")).unwrap_err(),
            SearchError::Timeout
        );
        assert!(f.search(&Query::text("other")).is_ok());
        f.set_error(Some(SearchError::Status(500)));
        assert_eq!(
            f.test(&Query::text("x")).unwrap_err(),
            SearchError::Status(500)
        );
        f.set_error(None);
        let report = f.test(&Query::text("v01")).unwrap();
        assert_eq!(report.kept, 2);
        assert_eq!(report.sample, ["Example Manga v01", "Other Story v01"]);
        assert_eq!(report.caps, None);
        f.set_caps(Some(Ok(Caps::default())));
        assert_eq!(
            f.test(&Query::text("")).unwrap().caps,
            Some(Ok(Caps::default()))
        );
        assert_eq!(f.queries().len(), 6);
        assert!(!FakeFeed::new("f2", "Off").disabled().enabled());

        let url = "https://files.example.test/v01.torrent";
        let r = torrent_release("f1", "Example Manga v01", url);
        let ReleaseLink::Torrent(link) = &r.link else {
            panic!("a torrent link");
        };
        assert_eq!(f.torrent(link).unwrap_err(), SearchError::Status(404));
        f.put_torrent(url, TorrentFile::Bytes(b"de".to_vec()));
        assert_eq!(f.torrent(link).unwrap(), TorrentFile::Bytes(b"de".to_vec()));
    }
}
