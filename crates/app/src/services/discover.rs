// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Discover, without GPUI: the filters a tab is narrowed by, the seasons
//! they follow, what each set of filters asks the tracker for, and the
//! pages read so far, kept in memory per tab and filters so that coming
//! back to one is instant.
//!
//! [`Discover`] hands out [`Request`]s and takes their answers back. Each
//! request carries a generation; an answer whose generation is no longer
//! the one its list waits for (the list was reset, or asked again) is
//! dropped. A list holds at most [`MAX_ITEMS`] works and reads at most
//! [`MAX_PAGES`] pages.
//!
//! A list whose pages keep nothing (every work left out after the fact)
//! asks for the next page as soon as it is opened again, until a page
//! keeps something or there is no more: [`Discover::open`].
//!
//! Adult works: the catalogue already reads with the account's policy
//! ([`super::catalog::adult_content`]). Every answer is filtered again
//! here with the stricter of the policy it was read with and the one
//! [`Discover`] holds, and the whole cache is dropped when the read tag
//! (policy and account) changes, so a list read while adult works were
//! allowed never shows after they stop being allowed. Genres and tags
//! follow the same rule, failing closed: while adult works are left out,
//! a request carries only the genres and tags the tracker said are not
//! adult ([`Discover::set_vocabulary`]); with no such word yet, none.
//!
//! A list is cached under what it sends ([`Discover::key`]), not under
//! what was picked: a name left out for now, or a title order that
//! follows the account, is a different list once it is sent.

use std::{
    collections::{HashMap, HashSet},
    hash::BuildHasher,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tracker::{
    AdultContent, DiscoverFilters, DiscoverList, DiscoverSort, Error, Genre, ImageUrl, ListStatus,
    MediaCard, MediaFormat, PageRequest, ReleaseStatus, RemoteId, ResultPage, Season, SeasonYear,
    Tag, TitleOrder, sync::WorkKey as RemoteKey,
};

use super::{
    catalog::ReadTag,
    convert, covers, home,
    library::{self, Item},
    model::{LocalSnapshot, RemoteSnapshot},
};
use crate::nav::{MediaKind, Route, WorkKey};

/// Works asked for per page.
pub const PER_PAGE: u8 = 50;

/// Most works one list holds; it stops loading there.
pub const MAX_ITEMS: usize = 500;

/// Most pages read for one list, even if pages come back short.
pub const MAX_PAGES: u32 = 20;

/// Fewest works of a tab's medium the shared trending list must hold
/// for the tab's trending view to start from it ([`Discover::seed`]):
/// about a screenful of cards in a common window. With fewer, the last
/// row shows at once and the tab's first page is read anyway, so the
/// view reads it itself from the start rather than show a few cards and
/// then reshuffle.
pub const MIN_SHARED: usize = 24;

/// Most lists kept in memory; the least recently shown goes first.
pub const MAX_FEEDS: usize = 24;

/// The season now and the one after, by calendar quarter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Seasons {
    /// The season `now` is in.
    pub current: SeasonYear,
    /// The one after it.
    pub next: SeasonYear,
}

/// The seasons at `now`, by calendar quarter (UTC): Winter is January to
/// March of its own year, so December 2026 is Fall 2026 and the next
/// season is Winter 2027. `None` before 1970 or past the last year.
#[must_use]
pub fn seasons_at(now: SystemTime) -> Option<Seasons> {
    let current = SeasonYear::at(now)?;
    Some(Seasons {
        current,
        next: next_season(current)?,
    })
}

/// The season after `s`: Fall is followed by the next year's Winter.
#[must_use]
pub fn next_season(s: SeasonYear) -> Option<SeasonYear> {
    let (season, year) = match s.season {
        Season::Winter => (Season::Spring, s.year),
        Season::Spring => (Season::Summer, s.year),
        Season::Summer => (Season::Fall, s.year),
        Season::Fall => (Season::Winter, s.year.checked_add(1)?),
    };
    Some(SeasonYear { season, year })
}

/// When the season `now` is in ends, by calendar quarter (UTC): the
/// first day of the next season's first month. `None` where
/// [`seasons_at`] has none.
#[must_use]
pub fn season_ends_at(now: SystemTime) -> Option<SystemTime> {
    let next = seasons_at(now)?.next;
    let year = i64::from(next.year);
    let (year, month) = match next.season {
        Season::Winter => (year, 1),
        Season::Spring => (year, 4),
        Season::Summer => (year, 7),
        Season::Fall => (year, 10),
    };
    let days = u64::try_from(days_from_civil(year, month)).ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(days * 86_400))
}

/// Days from 1970-01-01 to the first of `month` in `year` (proleptic
/// Gregorian).
fn days_from_civil(year: i64, month: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// What a tab is narrowed by and in which order. Genres and tags are
/// kept sorted, so the same choice is the same list whatever order it was
/// made in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Filters {
    /// The order. [`DiscoverSort::Relevance`] only goes with a search.
    pub sort: DiscoverSort,
    /// Title text, trimmed; `None` for no search.
    pub search: Option<String>,
    /// Genre names.
    pub genres: Vec<String>,
    /// Tag names.
    pub tags: Vec<String>,
    /// The year the works started, or the year of [`Self::season`].
    pub year: Option<u16>,
    /// The season (anime). Without a year, the most recent of that name
    /// that has started: see [`season_year`].
    pub season: Option<Season>,
    /// The format; one of the tab's.
    pub format: Option<MediaFormat>,
    /// Where the works are in their release.
    pub status: Option<ReleaseStatus>,
}

impl Filters {
    /// Whether anything narrows the list, the order aside.
    #[must_use]
    pub fn narrowed(&self) -> bool {
        self.search.is_some()
            || !self.genres.is_empty()
            || !self.tags.is_empty()
            || self.year.is_some()
            || self.season.is_some()
            || self.format.is_some()
            || self.status.is_some()
    }

    /// Sets the search text: trimmed, at most [`MAX_SEARCH_CHARS`], and
    /// none when blank. A search sorts by relevance when the order was
    /// the default; clearing it puts the default back.
    pub fn set_search(&mut self, text: &str) {
        let text: String = text.trim().chars().take(MAX_SEARCH_CHARS).collect();
        let text = text.trim().to_owned();
        self.search = (!text.is_empty()).then_some(text);
        match (self.search.is_some(), self.sort) {
            (true, DiscoverSort::Trending) => self.sort = DiscoverSort::Relevance,
            (false, DiscoverSort::Relevance) => self.sort = DiscoverSort::Trending,
            _ => {}
        }
    }

    /// Picks or unpicks the genre `name`.
    pub fn toggle_genre(&mut self, name: &str) {
        toggle(&mut self.genres, name);
    }

    /// Picks or unpicks the tag `name`.
    pub fn toggle_tag(&mut self, name: &str) {
        toggle(&mut self.tags, name);
    }

    /// Keeps only the genres and tags `keep` allows; returns whether any
    /// was dropped.
    pub fn retain_names(
        &mut self,
        keep_genre: impl Fn(&str) -> bool,
        keep_tag: impl Fn(&str) -> bool,
    ) -> bool {
        let before = (self.genres.len(), self.tags.len());
        self.genres.retain(|g| keep_genre(g));
        self.tags.retain(|t| keep_tag(t));
        before != (self.genres.len(), self.tags.len())
    }
}

/// Adds `name` to the sorted `names`, or takes it out.
fn toggle(names: &mut Vec<String>, name: &str) {
    match names.binary_search_by(|n| n.as_str().cmp(name)) {
        Ok(at) => {
            names.remove(at);
        }
        Err(at) => {
            if names.len() < MAX_NAMES {
                names.insert(at, name.to_owned());
            }
        }
    }
}

/// Longest search text sent, in characters.
pub const MAX_SEARCH_CHARS: usize = 100;

/// Most genres, and most tags, picked at once.
pub const MAX_NAMES: usize = 20;

/// Which list is shown: one cache entry each.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FeedKey {
    /// Anime or manga.
    pub tab: MediaKind,
    /// What narrows it.
    pub filters: Filters,
}

/// The year a season picked without one stands for, in `seasons`: the
/// most recent time that season started, the current one included.
/// Seasons are calendar quarters of their own year. In December 2026
/// (Fall 2026), every season is that of 2026; in February 2027 (Winter
/// 2027), "Winter" is Winter 2027 and the others are those of 2026. Never
/// a season still to come, so a list opened with a season and no year is
/// never one of works not out yet.
#[must_use]
pub fn season_year(season: Season, seasons: Seasons) -> Option<u16> {
    let order = |s: Season| match s {
        Season::Winter => 0,
        Season::Spring => 1,
        Season::Summer => 2,
        Season::Fall => 3,
    };
    let now = seasons.current;
    if order(season) <= order(now.season) {
        Some(now.year)
    } else {
        now.year.checked_sub(1)
    }
}

/// The year `filters` send on `tab`: the one picked, or for a season
/// picked without one (anime only) the year [`season_year`] gives it in
/// `seasons`. What the Year control shows and the caption says, so that
/// both always match the query.
#[must_use]
pub fn sent_year(tab: MediaKind, filters: &Filters, seasons: Option<Seasons>) -> Option<u16> {
    let season = filters.season.filter(|_| tab == MediaKind::Anime);
    match (season, filters.year, seasons) {
        (Some(s), None, Some(now)) => season_year(s, now),
        (_, year, _) => year,
    }
}

/// The genre and tag names a request may carry while adult works are
/// left out: those the tracker said are not adult.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vocabulary {
    genres: Option<HashSet<String>>,
    tags: Option<HashSet<String>>,
}

impl Vocabulary {
    /// Whether the genre `name` may be sent under `adult`.
    #[must_use]
    pub fn genre_allowed(&self, name: &str, adult: AdultContent) -> bool {
        adult == AdultContent::Include || self.genres.as_ref().is_some_and(|g| g.contains(name))
    }

    /// Whether the tag `name` may be sent under `adult`.
    #[must_use]
    pub fn tag_allowed(&self, name: &str, adult: AdultContent) -> bool {
        adult == AdultContent::Include || self.tags.as_ref().is_some_and(|t| t.contains(name))
    }
}

/// The list `filters` show on `tab`, as it is sent: a format of the
/// other kind, a season for manga and the genres and tags `vocabulary`
/// does not allow under `adult` are left out; relevance without a search
/// is trending, and a title order is `title`'s.
#[must_use]
pub fn sent_key(
    tab: MediaKind,
    filters: &Filters,
    vocabulary: &Vocabulary,
    adult: AdultContent,
    title: TitleOrder,
) -> FeedKey {
    let f = filters;
    let kind = convert::tab_kind(tab);
    let sort = match (f.sort, &f.search) {
        (DiscoverSort::Relevance, None) => DiscoverSort::Trending,
        (DiscoverSort::Title(_), _) => DiscoverSort::Title(title),
        (sort, _) => sort,
    };
    let names = |names: &[String], ok: &dyn Fn(&str) -> bool| -> Vec<String> {
        names
            .iter()
            .filter(|n| ok(n))
            .take(MAX_NAMES)
            .cloned()
            .collect()
    };
    FeedKey {
        tab,
        filters: Filters {
            sort,
            search: f.search.clone(),
            genres: names(&f.genres, &|g| vocabulary.genre_allowed(g, adult)),
            tags: names(&f.tags, &|t| vocabulary.tag_allowed(t, adult)),
            year: f.year,
            season: f.season.filter(|_| tab == MediaKind::Anime),
            format: f.format.filter(|x| x.kind() == kind),
            status: f.status,
        },
    }
}

/// What a list asks the tracker for, in `seasons` and under `adult`. A
/// format of the other kind, a season for manga and any genre or tag
/// `vocabulary` does not allow are left out.
#[must_use]
pub fn query_for(
    key: &FeedKey,
    seasons: Seasons,
    vocabulary: &Vocabulary,
    adult: AdultContent,
) -> (DiscoverList, DiscoverFilters) {
    let f = &key.filters;
    let kind = convert::tab_kind(key.tab);
    let anime = key.tab == MediaKind::Anime;
    let season = f.season.filter(|_| anime);
    let year = sent_year(key.tab, f, Some(seasons));
    let sort = match (f.sort, &f.search) {
        (DiscoverSort::Relevance, None) => DiscoverSort::Trending,
        (sort, _) => sort,
    };
    let filters = DiscoverFilters {
        sort: Some(sort),
        search: f.search.clone(),
        format: f.format.filter(|x| x.kind() == kind),
        status: f.status,
        genres: f
            .genres
            .iter()
            .filter(|g| vocabulary.genre_allowed(g, adult))
            .take(MAX_NAMES)
            .cloned()
            .collect(),
        tags: f
            .tags
            .iter()
            .filter(|t| vocabulary.tag_allowed(t, adult))
            .take(MAX_NAMES)
            .cloned()
            .collect(),
        year,
        season,
    };
    (DiscoverList::Browse, filters)
}

/// The genre names offered under `adult`: an adult-only genre would only
/// ever show an empty list while adult works are excluded.
#[must_use]
pub fn shown_genres(all: &[Genre], adult: AdultContent) -> Vec<String> {
    all.iter()
        .filter(|g| adult == AdultContent::Include || !g.adult_only)
        .map(|g| g.name.clone())
        .collect()
}

/// The tags offered under `adult`: no adult tag while adult works are
/// excluded.
#[must_use]
pub fn shown_tags(all: &[Tag], adult: AdultContent) -> Vec<Tag> {
    all.iter()
        .filter(|t| adult == AdultContent::Include || !t.adult)
        .cloned()
        .collect()
}

/// Whether `card` may be shown under `adult`: when adult works are left
/// out, only works the tracker marks as not adult are kept.
#[must_use]
pub fn allowed(card: &MediaCard, adult: AdultContent) -> bool {
    adult == AdultContent::Include || card.media.is_adult == Some(false)
}

/// The stricter of two policies.
#[must_use]
pub fn stricter(a: AdultContent, b: AdultContent) -> AdultContent {
    if a == AdultContent::Include && b == AdultContent::Include {
        AdultContent::Include
    } else {
        AdultContent::Exclude
    }
}

/// The library's works by their tracker key, for the "in your list"
/// marker and where a card opens.
#[must_use]
pub fn library_index(local: &LocalSnapshot, remote: &RemoteSnapshot) -> HashMap<RemoteKey, Item> {
    let mut out = HashMap::new();
    for tab in MediaKind::ALL {
        for item in library::items(local, remote, tab) {
            if let Some(key) = item.remote {
                out.entry(key).or_insert(item);
            }
        }
    }
    out
}

/// The tracker key of a card.
#[must_use]
pub fn key_of(card: &MediaCard) -> RemoteKey {
    RemoteKey {
        kind: card.media.kind,
        id: card.media.id,
    }
}

/// The cover `card` shows: the largest the catalogue read sent, else the
/// one the tracker sent with the work's entry in the user's lists.
#[must_use]
pub fn cover_of<S: BuildHasher>(
    index: &HashMap<RemoteKey, Item, S>,
    card: &MediaCard,
) -> Option<ImageUrl> {
    covers::best(&card.cover)
        .or_else(|| index.get(&key_of(card)).and_then(Item::list_cover).cloned())
}

/// Where `card` opens, and its status in the user's lists if it is in
/// the library: a work in the library opens as Home and the schedule open
/// it, any other on its read-only tracker page.
#[must_use]
pub fn target<S: BuildHasher>(
    index: &HashMap<RemoteKey, Item, S>,
    card: &MediaCard,
) -> (Route, Option<ListStatus>) {
    let key = key_of(card);
    match index.get(&key) {
        Some(item) => (home::open_target(item), Some(item.status)),
        None => (Route::Work(WorkKey::Remote(key)), None),
    }
}

/// Why a list could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The tracker could not be reached, or asked to wait. Retry.
    Offline,
    /// No tracker, or one without Discover lists.
    Unavailable,
    /// Anything else. Retry.
    Other,
}

impl Failure {
    /// The failure behind `e`.
    #[must_use]
    pub fn of(e: &Error) -> Self {
        match e {
            Error::Unsupported(_) => Self::Unavailable,
            e if e.is_transient() => Self::Offline,
            _ => Self::Other,
        }
    }

    /// Whether trying again may help.
    #[must_use]
    pub fn retryable(self) -> bool {
        self != Self::Unavailable
    }
}

/// What a list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedState {
    /// Nothing yet: the first page is on its way.
    Loading,
    /// The tracker has nothing for it.
    Empty,
    /// The first page failed.
    Failed(Failure),
    /// Works to show. More may be loading, or have failed.
    Ready,
}

/// One list: the works read so far and where reading stopped.
#[derive(Clone, Debug)]
pub struct Feed {
    /// Shared with the grid, which draws them without copying.
    items: Arc<Vec<MediaCard>>,
    ids: HashSet<RemoteId>,
    /// The page to read next; `None` when there is no more.
    next: Option<PageRequest>,
    /// The generation of the read under way.
    pending: Option<u64>,
    failure: Option<Failure>,
    /// Works an answer had that the policy left out.
    /// The works the adult policy left out, each counted once however
    /// often it comes back.
    hidden: HashSet<RemoteId>,
    used: u64,
}

impl Feed {
    fn new(used: u64) -> Self {
        Self {
            items: Arc::default(),
            ids: HashSet::new(),
            next: Some(PageRequest::first(PER_PAGE)),
            pending: None,
            failure: None,
            hidden: HashSet::new(),
            used,
        }
    }

    /// The works, in the tracker's order.
    #[must_use]
    pub fn items(&self) -> &[MediaCard] {
        &self.items
    }

    /// The works, shared: a cheap copy for the grid.
    #[must_use]
    pub fn shared(&self) -> Arc<Vec<MediaCard>> {
        Arc::clone(&self.items)
    }

    /// Nothing kept yet and a page to read, with no read under way and
    /// no failure: [`Discover::open`] reads it.
    fn wants_page(&self) -> bool {
        self.items.is_empty()
            && self.pending.is_none()
            && self.failure.is_none()
            && self.next.is_some()
    }

    /// Whether a read is under way.
    #[must_use]
    pub fn loading(&self) -> bool {
        self.pending.is_some()
    }

    /// Whether another page may be read.
    #[must_use]
    pub fn has_more(&self) -> bool {
        self.next.is_some()
    }

    /// Why the last read failed, until the next one starts.
    #[must_use]
    pub fn failure(&self) -> Option<Failure> {
        self.failure
    }

    /// Works the adult policy left out of the answers.
    #[must_use]
    pub fn hidden(&self) -> usize {
        self.hidden.len()
    }

    /// What the list shows.
    #[must_use]
    pub fn state(&self) -> FeedState {
        if !self.items.is_empty() {
            return FeedState::Ready;
        }
        match (self.failure, self.pending, self.next) {
            (Some(f), None, _) => FeedState::Failed(f),
            (_, Some(_), _) | (None, None, Some(_)) => FeedState::Loading,
            (None, None, None) => FeedState::Empty,
        }
    }
}

/// A page to read: hand it to the catalogue and give the answer to
/// [`Discover::finish`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// Whose page.
    pub key: FeedKey,
    /// The generation the answer must carry back.
    pub generation: u64,
    /// Anime or manga, as the tracker names it.
    pub kind: tracker::MediaKind,
    /// The list.
    pub list: DiscoverList,
    /// Its filters.
    pub filters: DiscoverFilters,
    /// Which page.
    pub page: PageRequest,
}

/// What a read returned: the page, and the tag it was read under.
pub type Answer = (Result<ResultPage<MediaCard>, Error>, ReadTag);

/// Every list read so far, and the reads under way.
#[derive(Debug)]
pub struct Discover {
    feeds: HashMap<FeedKey, Feed>,
    generation: u64,
    clock: u64,
    tag: ReadTag,
    seasons: Option<Seasons>,
    vocabulary: Vocabulary,
    title: TitleOrder,
}

impl Discover {
    /// Nothing read yet, under `tag` and in `seasons`.
    #[must_use]
    pub fn new(tag: ReadTag, seasons: Option<Seasons>) -> Self {
        Self {
            feeds: HashMap::new(),
            generation: 0,
            clock: 0,
            tag,
            seasons,
            vocabulary: Vocabulary::default(),
            title: TitleOrder::default(),
        }
    }

    /// The list `filters` show on `tab`, as it would be sent now: the key
    /// it is cached under. See [`sent_key`].
    #[must_use]
    pub fn key(&self, tab: MediaKind, filters: &Filters) -> FeedKey {
        sent_key(tab, filters, &self.vocabulary, self.tag.adult, self.title)
    }

    /// Which title an A to Z order follows: the one the cards show.
    pub fn set_title_order(&mut self, title: TitleOrder) {
        self.title = title;
    }

    /// Notes the genres and tags the tracker offers, for what a request
    /// may carry while adult works are left out. `None` keeps what was
    /// known of that one. The lists read so far stay: each is cached
    /// under what it sent, and a name allowed now makes [`Discover::key`]
    /// another list.
    pub fn set_vocabulary(&mut self, genres: Option<&[Genre]>, tags: Option<&[Tag]>) {
        if let Some(genres) = genres {
            self.vocabulary.genres = Some(
                genres
                    .iter()
                    .filter(|g| !g.adult_only)
                    .map(|g| g.name.clone())
                    .collect(),
            );
        }
        if let Some(tags) = tags {
            self.vocabulary.tags = Some(
                tags.iter()
                    .filter(|t| !t.adult)
                    .map(|t| t.name.clone())
                    .collect(),
            );
        }
    }

    /// The genres and tags known to be allowed to everyone.
    #[must_use]
    pub fn vocabulary(&self) -> &Vocabulary {
        &self.vocabulary
    }

    /// The tag the lists are held to.
    #[must_use]
    pub fn tag(&self) -> ReadTag {
        self.tag
    }

    /// The policy the lists are held to.
    #[must_use]
    pub fn adult(&self) -> AdultContent {
        self.tag.adult
    }

    /// The seasons the lists were read in.
    #[must_use]
    pub fn seasons(&self) -> Option<Seasons> {
        self.seasons
    }

    /// The list `key`, if it was opened.
    #[must_use]
    pub fn feed(&self, key: &FeedKey) -> Option<&Feed> {
        self.feeds.get(key)
    }

    /// How many lists are kept.
    #[must_use]
    pub fn len(&self) -> usize {
        self.feeds.len()
    }

    /// Whether no list is kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.feeds.is_empty()
    }

    /// Drops every list and read under way if the tag or the season
    /// changed. Returns whether it did.
    pub fn reset_if_changed(&mut self, tag: ReadTag, seasons: Option<Seasons>) -> bool {
        if tag == self.tag && seasons == self.seasons {
            return false;
        }
        self.tag = tag;
        self.seasons = seasons;
        self.feeds.clear();
        true
    }

    /// Starts reading `key` unless it is already read, being read, or
    /// failed (see [`Discover::retry`]). A list that kept nothing yet
    /// and has a page to read (its last read was abandoned, or kept
    /// nothing) reads it. Marks the list as just shown.
    pub fn open(&mut self, key: &FeedKey) -> Option<Request> {
        self.clock += 1;
        let clock = self.clock;
        if let Some(feed) = self.feeds.get_mut(key) {
            feed.used = clock;
            return if feed.wants_page() {
                self.request(key)
            } else {
                None
            };
        }
        self.evict();
        self.feeds.insert(key.clone(), Feed::new(clock));
        self.request(key)
    }

    /// Whether `key` is the list [`Discover::seed`] may start from the
    /// shared trending list: a tab's trending order, nothing narrowing
    /// it.
    #[must_use]
    pub fn shares_trending(key: &FeedKey) -> bool {
        key.filters == Filters::default()
    }

    /// Starts `key`, a tab's trending list (see
    /// [`Discover::shares_trending`]), from `cards`: a mixed trending list
    /// read under `read_with`, in the tracker's order, from its first
    /// page on. Its works of the tab's medium, in order, are the top of
    /// the tab's own list, so they are kept, filtered as an answer is,
    /// and the next read is the tab's first page: what it repeats is
    /// dropped, and the list goes on from there. `hidden` are the works
    /// of the medium the policy left out of the shared list; a page that
    /// brings them again does not count them twice.
    ///
    /// The tab's first page is read later than the shared list was, and
    /// the ranking may have moved in between: its works already kept stay
    /// where they are and only new ones are added, so the order may drift
    /// a little from the tracker's until the list is read afresh.
    ///
    /// Does nothing, returning false, for another list, under another
    /// account or policy, for a list already kept or being read, or
    /// when fewer than [`MIN_SHARED`] works are left: a screenful of
    /// cards would read the first page at once anyway.
    pub fn seed(
        &mut self,
        key: &FeedKey,
        cards: &[MediaCard],
        hidden: &HashSet<RemoteId>,
        read_with: ReadTag,
    ) -> bool {
        if !Self::shares_trending(key)
            || read_with != self.tag
            || self.feeds.get(key).is_some_and(|f| !f.wants_page())
        {
            return false;
        }
        let kind = convert::tab_kind(key.tab);
        let adult = stricter(self.tag.adult, read_with.adult);
        let mut ids = HashSet::new();
        let mut hidden = hidden.clone();
        let mut items = Vec::new();
        for card in cards.iter().filter(|c| c.media.kind == kind) {
            if !allowed(card, adult) {
                hidden.insert(card.media.id);
            } else if items.len() < MAX_ITEMS && ids.insert(card.media.id) {
                items.push(card.clone());
            }
        }
        if items.len() < MIN_SHARED {
            return false;
        }
        self.clock += 1;
        if !self.feeds.contains_key(key) {
            self.evict();
        }
        let mut feed = Feed::new(self.clock);
        feed.items = Arc::new(items);
        feed.ids = ids;
        feed.hidden = hidden;
        self.feeds.insert(key.clone(), feed);
        true
    }

    /// Forgets the read under way for `key`: its answer will be dropped,
    /// and opening the list again reads afresh.
    pub fn abandon(&mut self, key: &FeedKey) {
        if let Some(feed) = self.feeds.get_mut(key) {
            feed.pending = None;
        }
    }

    /// The read `generation` of `key` will never answer (its job was
    /// dropped, or it panicked): the list fails, and can be retried.
    /// Returns false for a read its list no longer waits for.
    pub fn lost(&mut self, key: &FeedKey, generation: u64) -> bool {
        let Some(feed) = self.feeds.get_mut(key) else {
            return false;
        };
        if feed.pending != Some(generation) {
            return false;
        }
        feed.pending = None;
        feed.failure = Some(Failure::Other);
        true
    }

    /// Reads the next page of `key`, if it has one and nothing is being
    /// read or has failed.
    pub fn more(&mut self, key: &FeedKey) -> Option<Request> {
        let feed = self.feeds.get(key)?;
        if feed.pending.is_some() || feed.failure.is_some() || feed.next.is_none() {
            return None;
        }
        self.request(key)
    }

    /// Reads again the page that failed.
    pub fn retry(&mut self, key: &FeedKey) -> Option<Request> {
        let feed = self.feeds.get_mut(key)?;
        if feed.pending.is_some() || !feed.failure.is_some_and(Failure::retryable) {
            return None;
        }
        feed.failure = None;
        self.request(key)
    }

    fn request(&mut self, key: &FeedKey) -> Option<Request> {
        let adult = self.tag.adult;
        let query = self
            .seasons
            .map(|s| query_for(key, s, &self.vocabulary, adult));
        let feed = self.feeds.get_mut(key)?;
        let page = feed.next?;
        let Some((list, filters)) = query else {
            feed.failure = Some(Failure::Other);
            return None;
        };
        self.generation += 1;
        feed.pending = Some(self.generation);
        Some(Request {
            key: key.clone(),
            generation: self.generation,
            kind: convert::tab_kind(key.tab),
            list,
            filters,
            page,
        })
    }

    /// Takes the answer to a request. Returns false, changing nothing,
    /// for an answer its list no longer waits for.
    pub fn finish(&mut self, key: &FeedKey, generation: u64, answer: Answer) -> bool {
        let policy = self.tag.adult;
        let Some(feed) = self.feeds.get_mut(key) else {
            return false;
        };
        if feed.pending != Some(generation) {
            return false;
        }
        feed.pending = None;
        let asked = feed.next;
        let (result, read_with) = answer;
        match result {
            Err(e) => {
                tracing::info!("cannot read a Discover list: {e}");
                feed.failure = Some(Failure::of(&e));
            }
            Ok(page) => {
                let adult = stricter(policy, read_with.adult);
                let kind = convert::tab_kind(key.tab);
                let items = Arc::make_mut(&mut feed.items);
                for card in page.items {
                    if !allowed(&card, adult) {
                        feed.hidden.insert(card.media.id);
                        continue;
                    }
                    if card.media.kind == kind
                        && items.len() < MAX_ITEMS
                        && feed.ids.insert(card.media.id)
                    {
                        items.push(card);
                    }
                }
                feed.next = asked
                    .filter(|p| page.has_next && p.page < MAX_PAGES)
                    .filter(|_| feed.items.len() < MAX_ITEMS)
                    .map(PageRequest::next);
            }
        }
        true
    }

    /// Makes room for one more list.
    fn evict(&mut self) {
        while self.feeds.len() >= MAX_FEEDS {
            let Some(oldest) = self
                .feeds
                .iter()
                .min_by_key(|(_, f)| f.used)
                .map(|(k, _)| k.clone())
            else {
                return;
            };
            self.feeds.remove(&oldest);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use tracker::{ListStatus, Media, MediaKind as RKind, Title, fake};

    use super::*;

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn sy(season: Season, year: u16) -> SeasonYear {
        SeasonYear { season, year }
    }

    // 2026-12-18T12:00:00Z.
    const DEC_2026: u64 = 1_797_595_200;

    fn now() -> Seasons {
        seasons_at(at(DEC_2026)).unwrap()
    }

    #[test]
    fn seasons_are_calendar_quarters() {
        // 2026-12-18: Fall 2026, followed by Winter 2027.
        assert_eq!(
            now(),
            Seasons {
                current: sy(Season::Fall, 2026),
                next: sy(Season::Winter, 2027),
            }
        );
        let current = |secs: u64| seasons_at(at(secs)).map(|s| s.current);
        // Each boundary: the last second of a quarter and the next one.
        let boundaries = [
            // 2026-03-31T23:59:59Z / 2026-04-01T00:00:00Z.
            (
                1_775_001_599,
                sy(Season::Winter, 2026),
                sy(Season::Spring, 2026),
            ),
            // 2026-06-30T23:59:59Z / 2026-07-01T00:00:00Z.
            (
                1_782_863_999,
                sy(Season::Spring, 2026),
                sy(Season::Summer, 2026),
            ),
            // 2026-09-30T23:59:59Z / 2026-10-01T00:00:00Z.
            (
                1_790_812_799,
                sy(Season::Summer, 2026),
                sy(Season::Fall, 2026),
            ),
            // 2026-12-31T23:59:59Z / 2027-01-01T00:00:00Z.
            (
                1_798_761_599,
                sy(Season::Fall, 2026),
                sy(Season::Winter, 2027),
            ),
        ];
        for (last, before, after) in boundaries {
            assert_eq!(current(last), Some(before), "{last}");
            assert_eq!(current(last + 1), Some(after), "{last} + 1");
        }
        assert_eq!(
            seasons_at(at(1_798_761_600)).map(|s| s.next),
            Some(sy(Season::Spring, 2027))
        );
        assert_eq!(
            next_season(sy(Season::Summer, 2027)),
            Some(sy(Season::Fall, 2027))
        );
        assert_eq!(next_season(sy(Season::Fall, u16::MAX)), None);
        assert_eq!(seasons_at(UNIX_EPOCH - Duration::from_secs(1)), None);
    }

    fn key(tab: MediaKind, sort: DiscoverSort) -> FeedKey {
        FeedKey {
            tab,
            filters: Filters {
                sort,
                ..Filters::default()
            },
        }
    }

    fn vocabulary(genres: &[(&str, bool)], tags: &[(&str, bool)]) -> Discover {
        let mut d = discover();
        let genres: Vec<_> = genres
            .iter()
            .map(|(n, a)| Genre {
                name: (*n).into(),
                label: (*n).into(),
                adult_only: *a,
            })
            .collect();
        let tags: Vec<_> = tags
            .iter()
            .map(|(n, a)| Tag {
                name: (*n).into(),
                label: (*n).into(),
                category: None,
                adult: *a,
            })
            .collect();
        d.set_vocabulary(Some(&genres), Some(&tags));
        d
    }

    #[test]
    fn filters_become_the_query_with_seasons_and_sorts_resolved() {
        let none = Vocabulary::default();
        let query = |k: &FeedKey| query_for(k, now(), &none, AdultContent::Include);
        let (list, sent) = query(&key(MediaKind::Anime, DiscoverSort::Trending));
        assert_eq!(list, DiscoverList::Browse);
        assert_eq!(
            sent,
            DiscoverFilters {
                sort: Some(DiscoverSort::Trending),
                ..DiscoverFilters::default()
            }
        );
        // A season without a year: the most recent of that name that has
        // started. In December 2026 that is Winter 2026, Fall 2026.
        let mut winter = key(MediaKind::Anime, DiscoverSort::Popularity);
        winter.filters.season = Some(Season::Winter);
        assert_eq!(
            (query(&winter).1.season, query(&winter).1.year),
            (Some(Season::Winter), Some(2026)),
            "never a winter to come"
        );
        winter.filters.season = Some(Season::Fall);
        assert_eq!(query(&winter).1.year, Some(2026), "the current fall");
        winter.filters.year = Some(2019);
        assert_eq!(query(&winter).1.year, Some(2019), "a year picked wins");
        // Manga has no seasons, and a format of the other kind goes.
        let mut m = key(MediaKind::Manga, DiscoverSort::Score);
        m.filters.season = Some(Season::Spring);
        m.filters.format = Some(MediaFormat::Tv);
        let (_, manga) = query(&m);
        assert_eq!((manga.season, manga.year, manga.format), (None, None, None));
        // Relevance needs a search.
        let mut r = key(MediaKind::Anime, DiscoverSort::Relevance);
        assert_eq!(query(&r).1.sort, Some(DiscoverSort::Trending));
        r.filters.search = Some("kite".into());
        assert_eq!(query(&r).1.sort, Some(DiscoverSort::Relevance));
    }

    #[test]
    fn a_season_without_a_year_is_the_last_one_that_started() {
        use Season::{Fall, Spring, Summer, Winter};
        let year = |secs: u64, s: Season| season_year(s, seasons_at(at(secs)).unwrap());
        let all = |secs: u64| [Winter, Spring, Summer, Fall].map(|s| year(secs, s));
        // 2026-12-18, Fall 2026: every season is 2026's.
        let dec = all(DEC_2026);
        assert_eq!(dec, [Some(2026), Some(2026), Some(2026), Some(2026)]);
        // 2026-12-31T23:59:59Z: still Fall 2026, Winter 2027 is to come.
        assert_eq!(all(1_798_761_599), dec);
        // 2027-01-01T00:00:00Z, the first moment of Winter 2027.
        let jan = all(1_798_761_600);
        assert_eq!(jan, [Some(2027), Some(2026), Some(2026), Some(2026)]);
        // 2027-02-10T00:00:00Z, Winter 2027: Fall is last year's.
        assert_eq!(year(1_802_217_600, Fall), Some(2026));
        assert_eq!(year(1_802_217_600, Winter), Some(2027));
        // 2026-07-15T12:00:00Z, Summer 2026: Fall is last year's.
        let jul = all(1_784_116_800);
        assert_eq!(jul, [Some(2026), Some(2026), Some(2026), Some(2025)]);
        // 2026-03-31T23:59:59Z, Winter 2026, then Spring 2026 a second on.
        let mar = all(1_775_001_599);
        assert_eq!(mar, [Some(2026), Some(2025), Some(2025), Some(2025)]);
        let apr = all(1_775_001_600);
        assert_eq!(apr, [Some(2026), Some(2026), Some(2025), Some(2025)]);
        // None before the first year.
        let first = Seasons {
            current: sy(Winter, 0),
            next: sy(Spring, 0),
        };
        assert_eq!(season_year(Fall, first), None);
    }

    #[test]
    fn the_sent_year_is_the_picked_one_or_the_seasons() {
        let mut f = Filters {
            season: Some(Season::Fall),
            ..Filters::default()
        };
        let anime = MediaKind::Anime;
        assert_eq!(sent_year(anime, &f, Some(now())), Some(2026));
        assert_eq!(sent_year(anime, &f, None), None, "no calendar yet");
        // Manga has no season: no year of one.
        assert_eq!(sent_year(MediaKind::Manga, &f, Some(now())), None);
        f.year = Some(2011);
        assert_eq!(sent_year(anime, &f, Some(now())), Some(2011));
        assert_eq!(sent_year(MediaKind::Manga, &f, Some(now())), Some(2011));
        // The query sends the same year.
        let k = FeedKey {
            tab: anime,
            filters: Filters {
                year: None,
                ..f.clone()
            },
        };
        let none = Vocabulary::default();
        let sent = query_for(&k, now(), &none, AdultContent::Include).1;
        assert_eq!(sent.year, sent_year(anime, &k.filters, Some(now())));
    }

    #[test]
    fn a_search_sorts_by_relevance_until_it_is_cleared() {
        let mut f = Filters::default();
        f.set_search("  kite  ");
        assert_eq!(
            (f.search.as_deref(), f.sort),
            (Some("kite"), DiscoverSort::Relevance)
        );
        f.set_search("   ");
        assert_eq!(
            (f.search.as_deref(), f.sort),
            (None, DiscoverSort::Trending)
        );
        f.sort = DiscoverSort::Score;
        f.set_search("kite");
        assert_eq!(f.sort, DiscoverSort::Score, "an order picked stays");
        f.set_search(&"x".repeat(500));
        assert_eq!(f.search.unwrap().chars().count(), MAX_SEARCH_CHARS);
    }

    #[test]
    fn genres_and_tags_are_kept_sorted_and_toggle() {
        let mut f = Filters::default();
        for g in ["Mystery", "Drama", "Mystery", "Comedy"] {
            f.toggle_genre(g);
        }
        assert_eq!(f.genres, ["Comedy", "Drama"]);
        f.toggle_tag("Time Skip");
        assert!(f.narrowed());
        for n in 0..MAX_NAMES + 5 {
            f.toggle_tag(&format!("T{n:02}"));
        }
        assert_eq!(f.tags.len(), MAX_NAMES, "capped");
        assert!(f.retain_names(|g| g == "Drama", |_| false));
        assert_eq!(
            (f.genres.as_slice(), f.tags.len()),
            (&["Drama".to_owned()][..], 0)
        );
    }

    #[test]
    fn a_list_is_keyed_by_what_it_sends() {
        let mut d = discover();
        let mut picked = Filters::default();
        picked.toggle_genre("Drama");
        picked.toggle_tag("Time Skip");
        picked.format = Some(MediaFormat::Tv);
        picked.season = Some(Season::Spring);
        // Nothing vouched for yet: the key, and so the cache and the
        // caption, carry none of the names; nor a format or season the
        // tab does not have.
        let early = d.key(MediaKind::Manga, &picked);
        assert_eq!(early.filters, Filters::default());
        let r = d.open(&early).unwrap();
        assert!(r.filters.genres.is_empty() && r.filters.tags.is_empty());
        // Once the names arrive, the same pick is another list.
        d.set_vocabulary(
            Some(&[Genre {
                name: "Drama".into(),
                label: "Drama".into(),
                adult_only: false,
            }]),
            None,
        );
        let later = d.key(MediaKind::Manga, &picked);
        assert_ne!(later, early);
        assert_eq!(later.filters.genres, ["Drama"]);
        assert!(later.filters.tags.is_empty(), "tags still unread");
        assert_eq!(d.open(&later).unwrap().filters.genres, ["Drama"]);
        // A title order follows the account's, and relevance needs a search.
        let mut sorted = Filters {
            sort: DiscoverSort::Title(TitleOrder::Romaji),
            ..Filters::default()
        };
        d.set_title_order(TitleOrder::Native);
        assert_eq!(
            d.key(MediaKind::Anime, &sorted).filters.sort,
            DiscoverSort::Title(TitleOrder::Native)
        );
        sorted.sort = DiscoverSort::Relevance;
        assert_eq!(
            d.key(MediaKind::Anime, &sorted).filters.sort,
            DiscoverSort::Trending
        );
    }

    #[test]
    fn adult_genres_and_tags_are_never_sent_while_adult_works_are_out() {
        let d = vocabulary(
            &[("Drama", false), ("Adult only", true)],
            &[("Time Skip", false), ("Adult tag", true)],
        );
        let mut k = key(MediaKind::Anime, DiscoverSort::Trending);
        for g in ["Drama", "Adult only", "Unknown"] {
            k.filters.toggle_genre(g);
        }
        for t in ["Time Skip", "Adult tag"] {
            k.filters.toggle_tag(t);
        }
        let (_, f) = query_for(&k, now(), d.vocabulary(), AdultContent::Exclude);
        assert_eq!(
            (f.genres.as_slice(), f.tags.as_slice()),
            (&["Drama".to_owned()][..], &["Time Skip".to_owned()][..])
        );
        let (_, f) = query_for(&k, now(), d.vocabulary(), AdultContent::Include);
        assert_eq!(
            (f.genres.len(), f.tags.len()),
            (3, 2),
            "the account allows them"
        );
        // Nothing known yet: nothing sent.
        let (_, f) = query_for(&k, now(), &Vocabulary::default(), AdultContent::Exclude);
        assert!(f.genres.is_empty() && f.tags.is_empty());
        // The request itself carries the policy the lists are held to.
        let mut d = d;
        let r = d.open(&k).unwrap();
        assert_eq!(r.filters.genres, ["Drama"]);

        let tags = [
            Tag {
                name: "Time Skip".into(),
                label: "Time Skip".into(),
                category: None,
                adult: false,
            },
            Tag {
                name: "Adult tag".into(),
                label: "Adult tag".into(),
                category: None,
                adult: true,
            },
        ];
        assert_eq!(shown_tags(&tags, AdultContent::Exclude), tags[..1]);
        assert_eq!(shown_tags(&tags, AdultContent::Include), tags);
    }

    fn card(id: u64, kind: RKind, adult: Option<bool>) -> MediaCard {
        MediaCard {
            media: Media {
                id: RemoteId(id),
                kind,
                title: Title {
                    romaji: Some(format!("Work {id}")),
                    ..Title::default()
                },
                synonyms: Vec::new(),
                episodes: None,
                chapters: None,
                volumes: None,
                start_year: Some(2031),
                is_adult: adult,
            },
            format: None,
            status: None,
            season: None,
            season_year: None,
            genres: Vec::new(),
            average_score: None,
            cover: tracker::CoverImages::default(),
            next_airing: None,
        }
    }

    fn page(ids: std::ops::Range<u64>, page: u32, has_next: bool) -> ResultPage<MediaCard> {
        ResultPage {
            items: ids.map(|id| card(id, RKind::Anime, Some(false))).collect(),
            page,
            has_next,
            skipped: 0,
        }
    }

    fn ok(p: ResultPage<MediaCard>) -> Answer {
        (Ok(p), ReadTag::anonymous())
    }

    /// A signed-in read whose account allows adult works.
    fn open_tag() -> ReadTag {
        ReadTag {
            adult: AdultContent::Include,
            viewer: Some(tracker::UserId(7)),
        }
    }

    fn discover() -> Discover {
        Discover::new(ReadTag::anonymous(), Some(now()))
    }

    #[test]
    fn pages_follow_has_next_and_stop_at_the_cap() {
        let mut d = discover();
        let k = key(MediaKind::Anime, DiscoverSort::Trending);
        let first = d.open(&k).unwrap();
        assert_eq!(first.page, PageRequest::first(PER_PAGE));
        assert_eq!(d.feed(&k).unwrap().state(), FeedState::Loading);
        assert!(d.more(&k).is_none(), "one read at a time");
        assert!(d.finish(&k, first.generation, ok(page(0..50, 1, true))));
        let mut asked = 1;
        while let Some(r) = d.more(&k) {
            asked += 1;
            assert_eq!(r.page.page, asked);
            // 60 new works a page, past the cap on the ninth; each page
            // also repeats one work of the one before, which is kept once.
            let start = 50 + u64::from(r.page.page - 2) * 60;
            let p = page(start - 1..start + 60, r.page.page, true);
            assert!(d.finish(&k, r.generation, ok(p)));
        }
        let feed = d.feed(&k).unwrap();
        assert_eq!(feed.items().len(), MAX_ITEMS);
        assert!(!feed.has_more());
        assert_eq!(asked, 9);
        let ids: HashSet<_> = feed.items().iter().map(|c| c.media.id).collect();
        assert_eq!(ids.len(), MAX_ITEMS, "no work twice");
    }

    #[test]
    fn short_pages_stop_at_the_page_cap_and_the_last_page_ends_it() {
        let mut d = discover();
        let k = key(MediaKind::Anime, DiscoverSort::Score);
        let mut r = d.open(&k);
        let mut pages = 0;
        while let Some(req) = r {
            pages += 1;
            let id = u64::from(req.page.page);
            d.finish(
                &k,
                req.generation,
                ok(page(id..id + 1, req.page.page, true)),
            );
            r = d.more(&k);
        }
        assert_eq!(pages, MAX_PAGES);

        let k = key(MediaKind::Anime, DiscoverSort::Popularity);
        let req = d.open(&k).unwrap();
        d.finish(&k, req.generation, ok(page(0..3, 1, false)));
        assert!(!d.feed(&k).unwrap().has_more());
        assert!(d.more(&k).is_none());
    }

    #[test]
    fn late_answers_are_dropped() {
        let mut d = discover();
        let k = key(MediaKind::Anime, DiscoverSort::Trending);
        let old = d.open(&k).unwrap();
        // The account's policy changes while the read is under way.
        assert!(d.reset_if_changed(open_tag(), Some(now())));
        let new = d.open(&k).unwrap();
        assert!(new.generation > old.generation);
        assert!(!d.finish(&k, old.generation, ok(page(0..5, 1, false))));
        assert_eq!(d.feed(&k).unwrap().state(), FeedState::Loading);
        assert!(d.finish(&k, new.generation, ok(page(10..12, 1, false))));
        let ids: Vec<_> = d
            .feed(&k)
            .unwrap()
            .items()
            .iter()
            .map(|c| c.media.id.0)
            .collect();
        assert_eq!(ids, [10, 11]);
        // The same answer twice is taken once.
        assert!(!d.finish(&k, new.generation, ok(page(20..22, 1, false))));
        // An answer for a list that was dropped is dropped too.
        let other = key(MediaKind::Manga, DiscoverSort::Score);
        assert!(!d.finish(&other, new.generation, ok(page(0..1, 1, false))));
    }

    #[test]
    fn a_new_season_drops_the_lists_read_in_the_old_one() {
        let mut d = discover();
        let mut k = key(MediaKind::Anime, DiscoverSort::Popularity);
        k.filters.season = Some(Season::Spring);
        let r = d.open(&k).unwrap();
        assert_eq!(r.filters.year, Some(2026));
        d.finish(&k, r.generation, ok(page(0..2, 1, false)));
        assert!(!d.reset_if_changed(ReadTag::anonymous(), Some(now())));
        assert!(d.open(&k).is_none(), "cached");
        // 2027-04-02, Spring 2027.
        let spring = seasons_at(at(DEC_2026 + 105 * 86_400));
        assert!(d.reset_if_changed(ReadTag::anonymous(), spring));
        let r = d.open(&k).unwrap();
        assert_eq!(r.filters.year, Some(2027), "this spring, now it began");
    }

    #[test]
    fn every_state_is_told_apart() {
        let mut d = discover();
        let k = key(MediaKind::Anime, DiscoverSort::Trending);
        let r = d.open(&k).unwrap();
        d.finish(&k, r.generation, ok(page(0..0, 1, false)));
        assert_eq!(d.feed(&k).unwrap().state(), FeedState::Empty);

        let k = key(MediaKind::Anime, DiscoverSort::Score);
        let r = d.open(&k).unwrap();
        d.finish(
            &k,
            r.generation,
            (
                Err(Error::Transport("offline".into())),
                ReadTag::anonymous(),
            ),
        );
        assert_eq!(
            d.feed(&k).unwrap().state(),
            FeedState::Failed(Failure::Offline)
        );
        assert!(d.open(&k).is_none() && d.more(&k).is_none());
        let r = d.retry(&k).unwrap();
        assert_eq!(r.page.page, 1);
        assert_eq!(d.feed(&k).unwrap().state(), FeedState::Loading);
        d.finish(&k, r.generation, ok(page(0..50, 1, true)));
        assert_eq!(d.feed(&k).unwrap().state(), FeedState::Ready);
        // A failed second page keeps the first, and its retry reads page 2.
        let r = d.more(&k).unwrap();
        d.finish(
            &k,
            r.generation,
            (Err(Error::Decode("bad".into())), ReadTag::anonymous()),
        );
        let feed = d.feed(&k).unwrap();
        assert_eq!(
            (feed.state(), feed.failure()),
            (FeedState::Ready, Some(Failure::Other))
        );
        assert_eq!(d.retry(&k).unwrap().page.page, 2);

        let k = key(MediaKind::Manga, DiscoverSort::Trending);
        let r = d.open(&k).unwrap();
        d.finish(
            &k,
            r.generation,
            (Err(Error::Unsupported("Discover")), ReadTag::anonymous()),
        );
        assert_eq!(
            d.feed(&k).unwrap().state(),
            FeedState::Failed(Failure::Unavailable)
        );
        assert!(d.retry(&k).is_none(), "nothing to retry");
    }

    #[test]
    fn adult_works_never_get_in_under_the_exclude_policy() {
        let mut d = discover();
        let k = key(MediaKind::Anime, DiscoverSort::Trending);
        let r = d.open(&k).unwrap();
        let p = ResultPage {
            items: vec![
                card(1, RKind::Anime, Some(false)),
                card(2, RKind::Anime, Some(true)),
                card(3, RKind::Anime, None),
                // The other kind never shows in this tab either.
                card(4, RKind::Manga, Some(false)),
            ],
            page: 1,
            has_next: false,
            skipped: 0,
        };
        // Even an answer that says it was read with adult works included.
        d.finish(&k, r.generation, (Ok(p), open_tag()));
        let feed = d.feed(&k).unwrap();
        let ids: Vec<_> = feed.items().iter().map(|c| c.media.id.0).collect();
        assert_eq!(ids, [1]);
        assert_eq!(feed.hidden(), 2);

        // Allowed by the account, they show; read anonymously, they do not.
        let mut d = Discover::new(open_tag(), Some(now()));
        let r = d.open(&k).unwrap();
        let p = page(0..0, 1, false);
        let mut p2 = p.clone();
        p2.items.push(card(2, RKind::Anime, Some(true)));
        d.finish(&k, r.generation, (Ok(p2.clone()), open_tag()));
        assert_eq!(d.feed(&k).unwrap().items().len(), 1);
        let k2 = key(MediaKind::Anime, DiscoverSort::Score);
        let r = d.open(&k2).unwrap();
        d.finish(&k2, r.generation, (Ok(p2), ReadTag::anonymous()));
        assert_eq!(d.feed(&k2).unwrap().items(), []);

        let genre = |name: &str, adult_only| Genre {
            name: name.into(),
            label: name.into(),
            adult_only,
        };
        let genres = [genre("Drama", false), genre("Adult only", true)];
        assert_eq!(shown_genres(&genres, AdultContent::Exclude), ["Drama"]);
        assert_eq!(
            shown_genres(&genres, AdultContent::Include),
            ["Drama", "Adult only"]
        );
    }

    #[test]
    fn a_page_that_keeps_nothing_reads_the_next_until_there_is_no_more() {
        let mut d = discover();
        let k = key(MediaKind::Anime, DiscoverSort::Trending);
        let adult_page = |page_no, has_next| ResultPage {
            items: vec![card(u64::from(page_no), RKind::Anime, Some(true))],
            page: page_no,
            has_next,
            skipped: 0,
        };
        let r = d.open(&k).unwrap();
        d.finish(&k, r.generation, ok(adult_page(1, true)));
        assert_eq!(d.feed(&k).unwrap().state(), FeedState::Loading);
        let r = d.open(&k).expect("the next page is read at once");
        assert_eq!(r.page.page, 2);
        d.finish(&k, r.generation, ok(adult_page(2, false)));
        let feed = d.feed(&k).unwrap();
        assert_eq!((feed.state(), feed.hidden()), (FeedState::Empty, 2));
        assert!(d.open(&k).is_none());

        // Bounded by the page cap.
        let k = key(MediaKind::Anime, DiscoverSort::Score);
        let mut pages = 0;
        while let Some(r) = d.open(&k) {
            pages += 1;
            d.finish(&k, r.generation, ok(adult_page(r.page.page, true)));
        }
        assert_eq!(pages, MAX_PAGES);
        assert_eq!(d.feed(&k).unwrap().state(), FeedState::Empty);
    }

    #[test]
    fn an_abandoned_read_is_dropped_and_read_afresh() {
        let mut d = discover();
        let k = key(MediaKind::Anime, DiscoverSort::Trending);
        let old = d.open(&k).unwrap();
        d.abandon(&k);
        assert!(!d.finish(&k, old.generation, ok(page(0..3, 1, false))));
        let new = d.open(&k).expect("read again");
        assert_eq!(new.page.page, 1);
        assert!(d.finish(&k, new.generation, ok(page(0..3, 1, false))));
        assert_eq!(d.feed(&k).unwrap().items().len(), 3);
    }

    #[test]
    fn a_read_that_never_answers_fails_and_can_be_retried() {
        let mut d = discover();
        let k = key(MediaKind::Anime, DiscoverSort::Trending);
        let r = d.open(&k).unwrap();
        assert!(!d.lost(&k, r.generation + 1), "not the read it waits for");
        assert!(d.lost(&k, r.generation));
        let feed = d.feed(&k).unwrap();
        assert_eq!(feed.state(), FeedState::Failed(Failure::Other));
        assert!(!feed.loading());
        let again = d.retry(&k).expect("retried");
        assert!(d.finish(&k, again.generation, ok(page(0..2, 1, false))));
        assert_eq!(d.feed(&k).unwrap().items().len(), 2);
    }

    #[test]
    fn a_season_ends_on_the_first_day_of_the_next_one() {
        // Fall 2026 ends on 2027-01-01T00:00:00Z, where Winter 2027 starts.
        assert_eq!(season_ends_at(at(DEC_2026)), Some(at(1_798_761_600)));
        assert_eq!(season_ends_at(at(1_798_761_599)), Some(at(1_798_761_600)));
        // Winter 2027 ends on 2027-04-01T00:00:00Z.
        assert_eq!(season_ends_at(at(1_798_761_600)), Some(at(1_806_537_600)));
        // Summer 2026 (July) ends on 2026-10-01T00:00:00Z.
        assert_eq!(season_ends_at(at(1_783_000_000)), Some(at(1_790_812_800)));
    }

    #[test]
    fn the_least_recently_shown_list_goes_first() {
        let mut d = discover();
        let genre = |n: usize| {
            let mut k = key(MediaKind::Anime, DiscoverSort::Trending);
            k.filters.toggle_genre(&format!("g{n}"));
            k
        };
        for n in 0..MAX_FEEDS {
            d.open(&genre(n));
        }
        d.open(&genre(0));
        d.open(&genre(MAX_FEEDS));
        assert_eq!(d.len(), MAX_FEEDS);
        assert!(d.feed(&genre(0)).is_some(), "shown again");
        assert!(d.feed(&genre(1)).is_none(), "the oldest");
    }

    #[test]
    fn library_works_are_marked_and_open_where_home_opens_them() {
        let remote = RemoteSnapshot {
            entries: vec![fake::entry(
                RKind::Anime,
                5,
                "Kite Season",
                ListStatus::Current,
                1,
            )],
            ..RemoteSnapshot::default()
        };
        let index = library_index(&LocalSnapshot::default(), &remote);
        let listed = card(5, RKind::Anime, Some(false));
        let (route, status) = target(&index, &listed);
        let item = &index[&key_of(&listed)];
        assert_eq!(status, Some(ListStatus::Current));
        assert_eq!(route, home::open_target(item));
        let other = card(6, RKind::Anime, Some(false));
        assert_eq!(
            target(&index, &other),
            (Route::Work(WorkKey::Remote(key_of(&other))), None)
        );
        // The same id of the other kind is another work.
        assert!(
            target(&index, &card(5, RKind::Manga, Some(false)))
                .1
                .is_none()
        );
    }

    /// A mixed trending page: anime 1.., with a manga every fourth.
    fn mixed(anime: u64) -> Vec<MediaCard> {
        let mut out = Vec::new();
        for id in 1..=anime {
            out.push(card(id, RKind::Anime, Some(false)));
            if id % 4 == 0 {
                out.push(card(1000 + id, RKind::Manga, Some(false)));
            }
        }
        out
    }

    #[test]
    fn a_tabs_trending_list_starts_from_the_mixed_one_and_goes_on() {
        let mut d = discover();
        let k = key(MediaKind::Anime, DiscoverSort::Trending);
        assert!(Discover::shares_trending(&k));
        let shared = mixed(MIN_SHARED as u64 + 2);
        let hidden: HashSet<RemoteId> = (7000..7003).map(RemoteId).collect();
        assert!(d.seed(&k, &shared, &hidden, ReadTag::anonymous()));
        let feed = d.feed(&k).unwrap();
        let ids: Vec<u64> = feed.items().iter().map(|c| c.media.id.0).collect();
        let want: Vec<u64> = (1..=MIN_SHARED as u64 + 2).collect();
        assert_eq!(ids, want, "the anime alone, in order");
        assert_eq!(feed.hidden(), 3);
        assert_eq!(feed.state(), FeedState::Ready);
        assert!(d.open(&k).is_none(), "nothing to read on showing it");
        // The next read is the tab's own first page: what it repeats is
        // dropped, the rest follows.
        let r = d.more(&k).expect("the list goes on");
        assert_eq!(r.page, PageRequest::first(PER_PAGE));
        assert_eq!(r.kind, RKind::Anime);
        assert!(d.finish(&k, r.generation, ok(page(1..51, 1, true))));
        let ids: Vec<u64> = d
            .feed(&k)
            .unwrap()
            .items()
            .iter()
            .map(|c| c.media.id.0)
            .collect();
        assert_eq!(ids, (1..51).collect::<Vec<u64>>(), "no repeats, no gaps");
        assert_eq!(d.more(&k).unwrap().page.page, 2);
    }

    #[test]
    fn only_an_unnarrowed_trending_list_under_the_same_tag_is_seeded() {
        let shared = mixed(MIN_SHARED as u64 * 2);
        let mut d = discover();
        let other_sort = key(MediaKind::Anime, DiscoverSort::Score);
        assert!(!Discover::shares_trending(&other_sort));
        assert!(!d.seed(&other_sort, &shared, &HashSet::new(), ReadTag::anonymous()));
        let mut narrowed = key(MediaKind::Anime, DiscoverSort::Trending);
        narrowed.filters.year = Some(2026);
        assert!(!d.seed(&narrowed, &shared, &HashSet::new(), ReadTag::anonymous()));
        let k = key(MediaKind::Anime, DiscoverSort::Trending);
        assert!(
            !d.seed(&k, &shared, &HashSet::new(), open_tag()),
            "another account's read"
        );
        // A list being read is left to its read.
        let r = d.open(&k).unwrap();
        assert!(!d.seed(&k, &shared, &HashSet::new(), ReadTag::anonymous()));
        assert!(d.finish(&k, r.generation, ok(page(1..3, 1, false))));
        assert!(
            !d.seed(&k, &shared, &HashSet::new(), ReadTag::anonymous()),
            "already kept"
        );
        assert_eq!(d.feed(&k).unwrap().items().len(), 2);
    }

    #[test]
    fn too_few_works_of_the_medium_are_not_seeded() {
        let mut d = discover();
        let manga = key(MediaKind::Manga, DiscoverSort::Trending);
        // 4 * MIN_SHARED anime bring MIN_SHARED manga; one less is short.
        let shared = mixed(MIN_SHARED as u64 * 4 - 4);
        assert!(!d.seed(&manga, &shared, &HashSet::new(), ReadTag::anonymous()));
        assert!(d.feed(&manga).is_none(), "nothing kept");
        let shared = mixed(MIN_SHARED as u64 * 4);
        assert!(d.seed(&manga, &shared, &HashSet::new(), ReadTag::anonymous()));
        assert!(
            d.feed(&manga)
                .unwrap()
                .items()
                .iter()
                .all(|c| c.media.kind == RKind::Manga)
        );
    }

    #[test]
    fn a_seed_holds_to_the_stricter_policy() {
        let mut d = Discover::new(open_tag(), Some(now()));
        let k = key(MediaKind::Anime, DiscoverSort::Trending);
        let mut shared = mixed(MIN_SHARED as u64 + 1);
        shared[0].media.is_adult = Some(true);
        shared[1].media.is_adult = None;
        assert!(d.seed(&k, &shared, &HashSet::new(), open_tag()));
        assert_eq!(d.feed(&k).unwrap().items().len(), MIN_SHARED + 1, "allowed");
        let mut d = discover();
        let tag = ReadTag::anonymous();
        assert!(
            !d.seed(&k, &shared, &HashSet::new(), tag),
            "two left out: too few"
        );
        shared.extend((5000..5002).map(|id| card(id, RKind::Anime, Some(false))));
        assert!(d.seed(&k, &shared, &HashSet::new(), tag));
        let items = d.feed(&k).unwrap().items();
        assert!(items.iter().all(|c| c.media.is_adult == Some(false)));
    }

    #[test]
    fn a_work_left_out_of_the_seed_is_not_counted_again() {
        let mut d = discover();
        let k = key(MediaKind::Anime, DiscoverSort::Trending);
        let mut shared = mixed(MIN_SHARED as u64);
        // One adult work in the shared list, one the list already left out.
        shared.push(card(8000, RKind::Anime, Some(true)));
        let hidden: HashSet<RemoteId> = std::iter::once(RemoteId(8001)).collect();
        assert!(d.seed(&k, &shared, &hidden, ReadTag::anonymous()));
        assert_eq!(d.feed(&k).unwrap().hidden(), 2);
        // The tab's first page brings both again, and one new one.
        let r = d.more(&k).unwrap();
        let mut p = page(1..3, 1, false);
        p.items.extend(
            [8000, 8001, 8002]
                .into_iter()
                .map(|id| card(id, RKind::Anime, Some(true))),
        );
        assert!(d.finish(&k, r.generation, ok(p)));
        assert_eq!(d.feed(&k).unwrap().hidden(), 3, "each counted once");
    }
}
