// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! "Find volumes" (flow F3) without the screen: the enabled feeds are
//! searched at once ([`run`]), every item's title is parsed as a release
//! name and scored against the work's titles ([`parser::matching`]), and
//! [`Results`] groups what matched by what it covers, with what the
//! library already has ([`holdings`]).
//!
//! [`run`] blocks on the keyring and the network: run it off the UI
//! thread. Everything else is pure.

use domain::{
    ids::WorkId,
    library::MediaKind,
    tracker::{RemoteId, TrackerKey},
};
use parser::{
    manga::Number,
    matching::{self, Comparison, Coverage, Holdings, Match, Strength, Titles, Work},
    release::{self, ReleaseName},
};
use sources::{Cancel, Query, SearchError, link::ReleaseLink, search::Release};
use storage::Store;

use super::{
    FeedId, FeedMedia,
    service::{FeedsService, OpenError, Searchable},
};
use crate::services::match_titles::MatchTitles;

/// The work's titles, ready to score releases against.
#[must_use]
pub fn work(titles: &MatchTitles) -> Work {
    Work::new(
        MediaKind::Manga,
        Titles {
            romaji: titles.romaji.as_deref(),
            english: titles.english.as_deref(),
            native: titles.native.as_deref(),
            synonyms: &titles.synonyms,
        },
    )
}

/// What the library has of the work `id`: the volumes and chapters of
/// its files on disk.
///
/// # Errors
///
/// Database errors only.
pub fn holdings(store: &Store, id: WorkId) -> storage::Result<Holdings> {
    let volumes: std::collections::BTreeMap<_, _> = store
        .volumes(id)?
        .into_iter()
        .map(|v| (v.id, v.number))
        .collect();
    let mut have = Holdings::default();
    for chapter in store.chapters(id)? {
        if let Some(n) = chapter.volume.and_then(|v| volumes.get(&v)) {
            have.volumes.insert(number(*n));
        }
        if let Some(n) = chapter.number {
            have.chapters.insert(number(n));
        }
    }
    Ok(have)
}

/// What the library has of a work: of the local work `local`, and of
/// every local work linked to the tracker entry `linked` (a page of a
/// tracker entry knows no local work; the same series may sit in two
/// folders). Each work counts once.
///
/// # Errors
///
/// Database errors only.
pub fn holdings_of(
    store: &Store,
    local: Option<WorkId>,
    linked: Option<(&TrackerKey, &RemoteId)>,
) -> storage::Result<Holdings> {
    let mut works: Vec<WorkId> = local.into_iter().collect();
    if let Some((tracker, remote)) = linked {
        works.extend(store.works_linked_to(tracker, remote)?);
    }
    works.sort_unstable();
    works.dedup();
    let mut have = Holdings::default();
    for work in works {
        let more = holdings(store, work)?;
        have.volumes.extend(more.volumes);
        have.chapters.extend(more.chapters);
    }
    Ok(have)
}

/// The library's number as the parser's.
fn number(n: domain::library::Number) -> Number {
    let t = n.thousandths();
    Number {
        whole: t / 1000,
        thousandths: u16::try_from(t % 1000).unwrap_or(0),
    }
}

/// One feed's part of a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedState {
    /// Waiting for its answer.
    Searching,
    /// It answered with this many items.
    Done(usize),
    /// It could not be searched or did not answer.
    Failed(FeedFailure),
}

/// Why one feed gave nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedFailure {
    /// It could not be opened: its key, or its address.
    Open(OpenError),
    /// It was searched and failed.
    Search(SearchError),
}

/// One feed of a search, as the panel lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedRow {
    /// Its id.
    pub id: FeedId,
    /// The user's name for it.
    pub name: String,
    /// How it went.
    pub state: FeedState,
    /// What its answer held that was left out, once it answered.
    pub left_out: LeftOut,
}

/// The items of one feed's answer that never became releases, by why.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// A feed without `{query}`: items whose title lacks a query word.
    pub query: usize,
    /// Items the link rules dropped.
    pub links: usize,
    /// Items with no title or link at all.
    pub unreadable: usize,
    /// The parser's item cap was reached: more items were not read.
    pub capped: bool,
}

impl LeftOut {
    /// What `results` left out.
    #[must_use]
    pub fn of(results: &sources::search::SearchResults) -> Self {
        Self {
            query: results.filtered,
            links: results.dropped.total(),
            unreadable: results.skipped,
            capped: results.truncated,
        }
    }

    /// The items left out, counted.
    #[must_use]
    pub fn total(&self) -> usize {
        self.query + self.links + self.unreadable
    }

    /// Whether anything was left out, or the cap was reached.
    #[must_use]
    pub fn any(&self) -> bool {
        self.total() > 0 || self.capped
    }
}

/// A release a feed returned, read and scored.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// The feed it came from.
    pub feed: FeedId,
    /// The item, as the feed gave it after the link rules.
    pub release: Release,
    /// Its title, read as a release name.
    pub name: ReleaseName,
    /// Its score against the work.
    pub matched: Match,
}

/// What [`run`] reports, in order: the feeds first, then each one's
/// answer as soon as it is in. `T` is a release as read and scored:
/// [`Found`] for manga, [`anime::AnimeFound`] for anime.
#[derive(Debug)]
pub enum Update<T = Found> {
    /// The feeds being searched, those that could not be opened already
    /// failed, and how many feeds of the file are searched for the media.
    Feeds {
        /// The enabled feeds of the media, in the file's order.
        rows: Vec<FeedRow>,
        /// The feeds of the file searched for the media, enabled or not.
        total: usize,
    },
    /// The feed at `index` of the rows answered.
    Answer {
        /// Its place among the rows.
        index: usize,
        /// Its releases, read and scored, or why it failed.
        result: Result<Vec<T>, SearchError>,
        /// What its answer left out; nothing when it failed.
        left_out: LeftOut,
    },
}

/// Searches every enabled feed of `service` searched for `media` (manga
/// for "Find volumes", anime for "Find episodes") for `query` and scores
/// what comes back against `work`, telling `send` as it goes
/// ([`Update`]).
/// Once `cancel` is set nothing more is sent, and the feeds still
/// waiting for their turn stop waiting and send no request
/// ([`sources::search_all_until`]); one already sent ends on its own.
/// Blocks until every feed is done.
pub fn run(
    service: &FeedsService,
    media: FeedMedia,
    query: &str,
    work: &Work,
    cancel: &Cancel,
    send: impl FnMut(Update),
) {
    if cancel.is_cancelled() {
        return;
    }
    search(
        &service.searchable(media),
        query,
        cancel,
        |feed, r| score(feed, r, work),
        send,
    );
}

/// Searches the feeds of `searchable` for `query`, reads each release
/// with `score`, and tells `send` as [`run`] does.
pub(crate) fn search<T>(
    searchable: &Searchable,
    query: &str,
    cancel: &Cancel,
    score: impl Fn(&FeedId, Release) -> T,
    mut send: impl FnMut(Update<T>),
) {
    let rows: Vec<FeedRow> = searchable
        .feeds
        .iter()
        .map(|f| FeedRow {
            id: f.id.clone(),
            name: f.name.clone(),
            state: match &f.opened {
                Ok(_) => FeedState::Searching,
                Err(e) => FeedState::Failed(FeedFailure::Open(e.clone())),
            },
            left_out: LeftOut::default(),
        })
        .collect();
    if cancel.is_cancelled() {
        return;
    }
    send(Update::Feeds {
        rows,
        total: searchable.total,
    });
    // Only the opened feeds are searched; `places` maps each back to its
    // row.
    let (places, opened): (Vec<usize>, Vec<_>) = searchable
        .feeds
        .iter()
        .enumerate()
        .filter_map(|(i, f)| f.opened.as_ref().ok().map(|o| (i, o.clone())))
        .unzip();
    if opened.is_empty() {
        return;
    }
    let feeds: Vec<&dyn sources::Feed> = opened.iter().map(AsRef::as_ref).collect();
    let query = Query::text(query.trim());
    sources::search_all_until(&feeds, &query, cancel, |outcome| {
        if cancel.is_cancelled() {
            return;
        }
        let Some(&index) = places.get(outcome.index) else {
            return;
        };
        let feed = &searchable.feeds[index].id;
        let left_out = outcome
            .result
            .as_ref()
            .map_or_else(|_| LeftOut::default(), LeftOut::of);
        let result = outcome
            .result
            .map(|r| r.releases.into_iter().map(|r| score(feed, r)).collect());
        send(Update::Answer {
            index,
            result,
            left_out,
        });
    });
}

/// `release` from `feed`, read and scored against `work`.
#[must_use]
pub fn score(feed: &FeedId, release: Release, work: &Work) -> Found {
    let name = release::parse(&release.item.title);
    let matched = work.score(&name);
    Found {
        feed: feed.clone(),
        release,
        name,
        matched,
    }
}

/// A release the user picked: the feed that returned it and its link,
/// for the file selection that follows (flow F3), and the item itself to
/// show there.
#[derive(Debug, Clone, PartialEq)]
pub struct Picked {
    /// The id of the feed it came from: a .torrent link is fetched
    /// through that feed only.
    pub feed: FeedId,
    /// Where its torrent comes from.
    pub link: ReleaseLink,
    /// The item.
    pub release: Release,
}

impl Picked {
    /// The pick of `found`.
    #[must_use]
    pub fn of(found: &Found) -> Self {
        Self {
            feed: found.feed.clone(),
            link: found.release.link.clone(),
            release: found.release.clone(),
        }
    }
}

/// Releases that cover the same thing, as the picker shows them.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// What they cover.
    pub coverage: Coverage,
    /// The library compared with it.
    pub comparison: Comparison,
    /// Indices into [`Results::found`], best first.
    pub items: Vec<usize>,
}

impl Group {
    /// The best release of the group.
    #[must_use]
    pub fn best(&self) -> usize {
        self.items[0]
    }
}

/// A search as it stands: the feeds and what they returned.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Results {
    /// The enabled feeds of the media; `None` until [`run`] listed them.
    pub feeds: Option<Vec<FeedRow>>,
    /// How many feeds of the file are searched for the media, enabled or
    /// not: none means there is no feed to turn on, only one to add.
    pub total: usize,
    /// Every release returned, in the order they came.
    pub found: Vec<Found>,
}

impl Results {
    /// Takes in one update of [`run`].
    pub fn apply(&mut self, update: Update) {
        match update {
            Update::Feeds { rows, total } => {
                self.feeds = Some(rows);
                self.total = total;
            }
            Update::Answer {
                index,
                result,
                left_out,
            } => {
                let Some(row) = self.feeds.as_mut().and_then(|f| f.get_mut(index)) else {
                    return;
                };
                row.left_out = left_out;
                row.state = match result {
                    Ok(found) => {
                        let n = found.len();
                        self.found.extend(found);
                        FeedState::Done(n)
                    }
                    Err(e) => FeedState::Failed(FeedFailure::Search(e)),
                };
            }
        }
    }

    /// Whether a feed is still searching, or the feeds are not listed yet.
    #[must_use]
    pub fn running(&self) -> bool {
        self.feeds
            .as_ref()
            .is_none_or(|f| f.iter().any(|r| r.state == FeedState::Searching))
    }

    /// How many releases matched well enough to show.
    #[must_use]
    pub fn strong(&self) -> usize {
        self.count(Strength::Strong)
    }

    /// How many releases are weak matches, shown only on request.
    #[must_use]
    pub fn weak(&self) -> usize {
        self.count(Strength::Weak)
    }

    fn count(&self, strength: Strength) -> usize {
        self.found
            .iter()
            .filter(|f| f.matched.strength == strength)
            .count()
    }

    /// The releases grouped by what they cover, best group first, each
    /// compared with `have`; weak matches only `with_weak`. Dropped ones
    /// never show.
    #[must_use]
    pub fn groups(&self, with_weak: bool, have: &Holdings) -> Vec<Group> {
        let shown: Vec<usize> = (0..self.found.len())
            .filter(|&i| match self.found[i].matched.strength {
                Strength::Strong => true,
                Strength::Weak => with_weak,
                Strength::Dropped => false,
            })
            .collect();
        let matches: Vec<Match> = shown
            .iter()
            .map(|&i| self.found[i].matched.clone())
            .collect();
        matching::group_by_coverage(&matches)
            .into_iter()
            .map(|g| Group {
                comparison: have.compare(&g.coverage),
                coverage: g.coverage,
                items: g.items.into_iter().map(|i| shown[i]).collect(),
            })
            .collect()
    }
}

/// A size as the picker shows it, in decimal units: "312 MB", "2.6 GB".
#[must_use]
pub fn size_text(bytes: u64) -> String {
    #[expect(clippy::cast_precision_loss, reason = "a size to one decimal")]
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} KB", b / 1e3)
    } else {
        format!("{bytes} B")
    }
}

pub mod anime;

#[cfg(test)]
pub(crate) mod tests;
