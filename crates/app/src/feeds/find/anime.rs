// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! "Find episodes" (flows G3 and G4) without the screen: the feeds
//! marked Anime are searched at once ([`run`]), every item's title is
//! read as an anime release name, scored against the work's titles and
//! placed on its season chain ([`score`]), and [`AnimeResults`] groups
//! what matched by the episodes it covers, with what the user has of
//! them ([`AnimeHoldings`]).
//!
//! How a release is judged:
//!
//! - **The title** is scored by [`Work::score_anime`] (ADR 0021): the
//!   strong (≥ 0.8) and weak (0.5 to 0.8) thresholds are the manga ones.
//! - **The season** the episode matcher is given is the one the name
//!   says, else the one its title's words say ([`AnimeMatch::season_hint`]:
//!   `Example Anime II - 03`). When the work's own title says that same
//!   season, the words name the page's entry: its season on the chain is
//!   taken instead.
//! - **The episodes** come from [`match_listed`] against the page's
//!   entry and its chain (ADR 0023). A release that cannot be placed, or
//!   whose every reading lies on other entries (a sequel's episodes on a
//!   first season's page), is at best a weak match: it shows under "Show
//!   N weak matches", with its raw numbers.
//! - **Unnumbered packs.** A release with no episode number and no
//!   batch marker (`Example Show (BD 1080p)`) is placed as a whole
//!   season by [`match_listed`], with the item's size, when its tags or
//!   size say it holds several episodes and the season is certain (ADR
//!   0023, 2026-12-23). It is a likely match, and inside its group it
//!   ranks after the releases whose names give their numbers.
//! - **Disc volumes** (`Volume 1-3`) hold unknown episodes: a weak match
//!   with no numbers, shown as a batch.
//! - **Ambiguous** matches keep their readings, best first. One is
//!   chosen until the user picks another ([`AnimeResults::choose`]):
//!   for a split cour (a season numbered on past its entry, or a part)
//!   the reading reaching furthest along the chain, the next season from
//!   its episode 1, as the design preselects; else the first
//!   ([`AnimeFound::preselected`]). Groups follow the chosen reading.
//! - **Tags** ([`Tag`]): resolution, codec, bit depth and source, then
//!   the audio and subtitle languages kept apart
//!   ([`parser::languages`]), with Spanish Castellano and Latino as the
//!   name says them.
//!
//! [`play::pick_for_play`] picks a release on its own for one-click Play
//! (ADR 0030).
//!
//! [`run`] blocks on the keyring and the network: run it off the UI
//! thread. Everything else is pure.

use domain::episode::{EpisodeNumber, EpisodeRange, PlaybackPosition, Season};
use parser::{
    anime::{self, AnimeRelease, AudioTracks, BitDepth, Resolution, Source, Subtitles, VideoCodec},
    episode_match::{
        Confidence, Counts, Coverage, EpisodeMatch, Listing, Reason, Status, counts, match_listed,
    },
    episodes,
    languages::{self, Lang},
    matching::{AnimeMatch, HintSource, Strength, Titles, Work},
    release::Language,
};
use sources::{Cancel, search::Release};
use tracker::RemoteId;

use super::{FeedFailure, FeedId, FeedRow, FeedState, Picked, Update, search};
use crate::{
    feeds::{FeedMedia, FeedsService},
    services::{
        anime::{AnimeHoldings, Episodes},
        match_titles::MatchTitles,
    },
};

/// An anime work as releases are judged against it: its titles, and the
/// entry and chain its episodes are placed on.
#[derive(Debug, Clone)]
pub struct AnimeWork {
    /// The titles, ready to score.
    pub work: Work,
    /// The entry and its chain.
    pub episodes: Episodes,
}

impl AnimeWork {
    /// The work of `titles`, for the entry and chain of `episodes`.
    #[must_use]
    pub fn new(titles: &MatchTitles, episodes: Episodes) -> Self {
        Self {
            work: Work::new(
                domain::library::MediaKind::Anime,
                Titles {
                    romaji: titles.romaji.as_deref(),
                    english: titles.english.as_deref(),
                    native: titles.native.as_deref(),
                    synonyms: &titles.synonyms,
                },
            ),
            episodes,
        }
    }
}

/// A chip of a release row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tag {
    /// Its resolution.
    Resolution(Resolution),
    /// Its video codec.
    Codec(VideoCodec),
    /// Its bit depth.
    BitDepth(BitDepth),
    /// Where its video comes from.
    Source(Source),
    /// Two audio languages, the name naming none of them.
    DualAudio,
    /// More than two audio languages, the name naming none of them.
    MultiAudio,
    /// An audio language. One other than Japanese is a dub
    /// ([`Tag::is_dub`]): "Audio JP", "Dub ES Latino".
    Audio(Lang),
    /// A subtitle language: "Sub EN", "Sub ES Castellano".
    Subtitles(Lang),
    /// Several subtitle languages, the name naming none of them.
    MultiSubs,
    /// No subtitles.
    Raw,
    /// A language the name gives no role: "ES".
    Language(Lang),
}

impl Tag {
    /// Whether it is an audio language other than the original Japanese.
    #[must_use]
    pub fn is_dub(&self) -> bool {
        matches!(self, Self::Audio(l) if l.language != Language::Japanese)
    }
}

/// The chips of a release name, in the order shown: resolution, codec,
/// bit depth, source, then audio, then subtitles, then languages with no
/// role. Each once.
#[must_use]
pub fn tags(name: &AnimeRelease, said: &languages::Languages) -> Vec<Tag> {
    let t = &name.tags;
    let mut out: Vec<Tag> = Vec::new();
    out.extend(t.resolution.map(Tag::Resolution));
    out.extend(t.video.map(Tag::Codec));
    out.extend(t.bit_depth.map(Tag::BitDepth));
    out.extend(t.source.map(Tag::Source));
    if said.audio.len() < 2 {
        match t.audio_tracks {
            Some(AudioTracks::Dual) => out.push(Tag::DualAudio),
            Some(AudioTracks::Multi) => out.push(Tag::MultiAudio),
            None => {}
        }
    }
    out.extend(said.audio.iter().copied().map(Tag::Audio));
    out.extend(said.subtitles.iter().copied().map(Tag::Subtitles));
    if said.subtitles.len() < 2 && t.subtitles.contains(&Subtitles::Multi) {
        out.push(Tag::MultiSubs);
    }
    if t.subtitles.contains(&Subtitles::Raw) && said.subtitles.is_empty() {
        out.push(Tag::Raw);
    }
    out.extend(said.unsaid.iter().copied().map(Tag::Language));
    out
}

/// A release a feed returned, read, scored and placed.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimeFound {
    /// The feed it came from.
    pub feed: FeedId,
    /// The item, as the feed gave it after the link rules.
    pub release: Release,
    /// Its title, read as an anime release name.
    pub name: AnimeRelease,
    /// Its title scored against the work.
    pub title: AnimeMatch,
    /// The episodes it covers on the work's chain.
    pub episodes: EpisodeMatch<RemoteId>,
    /// How it is shown: the title's strength, at most weak when the
    /// episodes could not be placed on the page's entry.
    pub strength: Strength,
    /// Its chips.
    pub tags: Vec<Tag>,
    /// The reading chosen until the user picks another, an index into
    /// [`EpisodeMatch::readings`]: see the [module](self).
    pub preselected: usize,
}

impl AnimeFound {
    /// The pick of this release, for the file selection that follows.
    #[must_use]
    pub fn picked(&self) -> Picked {
        Picked {
            feed: self.feed.clone(),
            link: self.release.link.clone(),
            release: self.release.clone(),
        }
    }

    /// Whether the name says it is a batch: a `Batch` or `Complete`
    /// marker, or disc volumes. A group of more than one episode is a
    /// batch anyway ([`EpisodeGroup::batch`]).
    #[must_use]
    pub fn batch(&self) -> bool {
        self.name.batch || self.name.complete || self.name.volumes.is_some()
    }

    /// Whether its episodes were inferred: an unnumbered release read as
    /// a whole-season pack ([`Reason::UnnumberedPack`]).
    #[must_use]
    pub fn inferred(&self) -> bool {
        self.episodes.reasons().contains(&Reason::UnnumberedPack)
    }
}

/// `release` from `feed`, read, scored and placed for `work`, by the
/// rules of the [module](self).
#[must_use]
pub fn score(feed: &FeedId, release: Release, work: &AnimeWork) -> AnimeFound {
    let name = anime::parse(&release.item.title);
    let title = work.work.score_anime(&name);
    let listing = Listing {
        size: release.item.size,
    };
    let episodes = place(&name, &title, &work.episodes, listing);
    let target = work.episodes.target.id;
    let on_target = episodes.readings().iter().any(|r| touches(r, target));
    let strength = match title.strength {
        Strength::Strong if episodes.confidence() == Confidence::NoMatch || !on_target => {
            Strength::Weak
        }
        s => s,
    };
    let said = languages::read(&release.item.title);
    let tags = tags(&name, &said);
    let preselected = preselect(&episodes, &work.episodes);
    AnimeFound {
        feed: feed.clone(),
        release,
        name,
        title,
        episodes,
        strength,
        tags,
        preselected,
    }
}

/// The reading of `m` chosen before the user picks one: for a split
/// cour ([`Reason::SeasonContinued`], [`Reason::PartMarker`]) read more
/// than one way, the reading whose last entry lies furthest along the
/// chain of `on`, the earlier one on a tie; else the first.
fn preselect(m: &EpisodeMatch<RemoteId>, on: &Episodes) -> usize {
    let split = m
        .reasons()
        .iter()
        .any(|r| matches!(r, Reason::SeasonContinued | Reason::PartMarker));
    if !split {
        return 0;
    }
    let place = |id: RemoteId| on.chain.seasons.iter().position(|s| s.id == id);
    let last = |c: &Coverage<RemoteId>| match c {
        Coverage::Episodes(spans) => spans.last().and_then(|s| place(s.entry)),
        Coverage::Extra(e) => place(e.entry),
    };
    let mut best = 0;
    for (i, reading) in m.readings().iter().enumerate() {
        if last(reading) > m.readings().get(best).and_then(last) {
            best = i;
        }
    }
    best
}

/// The episode match of `name`, with the season its title's words say
/// when its name says none.
fn place(
    name: &AnimeRelease,
    title: &AnimeMatch,
    on: &Episodes,
    listing: Listing,
) -> EpisodeMatch<RemoteId> {
    // A hint read from the name is already its season: only one from the
    // title's words is new.
    let hint = title
        .season_hint()
        .filter(|h| h.source == HintSource::Title);
    let Some(hint) = hint else {
        return match_listed(name, &on.target, &on.chain, listing);
    };
    let names_page = title
        .work
        .season
        .is_some_and(|w| w.start <= hint.end && hint.start <= w.end);
    let season = if names_page {
        on.target_season().map(|s| (s.get(), s.get()))
    } else {
        Some((hint.start, hint.end))
    };
    let mut hinted = name.clone();
    hinted.season = season.map(|(start, end)| anime::Season {
        start,
        end,
        confidence: parser::manga::Confidence::Low,
    });
    match_listed(&hinted, &on.target, &on.chain, listing)
}

/// Whether `coverage` holds anything of entry `id`.
fn touches(coverage: &Coverage<RemoteId>, id: RemoteId) -> bool {
    match coverage {
        Coverage::Episodes(spans) => spans.iter().any(|s| s.entry == id),
        Coverage::Extra(extra) => extra.entry == id,
    }
}

/// Searches every enabled feed marked Anime of `service` for `query`
/// and judges what comes back for `work`, telling `send` as it goes, as
/// [`super::run`] does for manga.
pub fn run(
    service: &FeedsService,
    query: &str,
    work: &AnimeWork,
    cancel: &Cancel,
    send: impl FnMut(Update<AnimeFound>),
) {
    if cancel.is_cancelled() {
        return;
    }
    search(
        &service.searchable(FeedMedia::Anime),
        query,
        cancel,
        |feed, r| score(feed, r, work),
        send,
    );
}

/// What a group covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Covers {
    /// Episodes placed on the chain: the chosen reading.
    Placed(Coverage<RemoteId>),
    /// Numbers that could not be placed, as the name gives them.
    Raw {
        /// The season, if any.
        season: Option<Season>,
        /// The episodes, if any.
        episodes: Option<EpisodeRange>,
    },
}

impl Covers {
    /// Whether it holds episode `episode` of entry `entry`: placed on
    /// that entry, as regular episodes or numbered extras, or raw numbers
    /// that hold it. A release with no numbers at all (disc volumes, an
    /// unnumbered name) may hold any episode, so it does: only numbers
    /// that leave the episode out exclude it.
    #[must_use]
    pub fn holds(&self, entry: RemoteId, episode: EpisodeNumber) -> bool {
        match self {
            Self::Placed(Coverage::Episodes(spans)) => spans
                .iter()
                .any(|s| s.entry == entry && s.episodes.contains(episode)),
            Self::Placed(Coverage::Extra(e)) => {
                e.entry == entry && e.episodes.is_some_and(|r| r.contains(episode))
            }
            Self::Raw { episodes, .. } => episodes.is_none_or(|r| r.contains(episode)),
        }
    }
}

/// The coverage tag of a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageTag {
    /// None of it is on disk or watched.
    New,
    /// `have` of its `total` episodes are on disk or watched.
    OnDiskOf {
        /// On disk or watched.
        have: u64,
        /// In all.
        total: u64,
    },
    /// All of it is on disk or watched.
    OnDisk,
    /// All of it is watched.
    Watched,
    /// One episode on disk, played to this position and not watched.
    Watching(PlaybackPosition),
    /// Nothing to compare: raw numbers, or an unnumbered film.
    Unknown,
}

impl CoverageTag {
    /// The tag of `covers`, compared with `have`.
    #[must_use]
    pub fn of(covers: &Covers, have: &AnimeHoldings) -> Self {
        let Covers::Placed(coverage) = covers else {
            return Self::Unknown;
        };
        let c: Counts = counts(coverage, &have.entries);
        if let Coverage::Episodes(spans) = coverage
            && let [span] = spans.as_slice()
            && span.episodes.is_single()
            && c.watched == 0
            && let Some(p) = have.position(span.entry, span.episodes.start())
        {
            return Self::Watching(p);
        }
        match c.status() {
            Status::New => Self::New,
            Status::PartlyNew => Self::OnDiskOf {
                have: c.have,
                total: c.total,
            },
            Status::Owned => Self::OnDisk,
            Status::Watched => Self::Watched,
            Status::Unknown => Self::Unknown,
        }
    }
}

/// Releases that cover the same episodes, as the drawer shows them.
#[derive(Debug, Clone, PartialEq)]
pub struct EpisodeGroup {
    /// What they cover.
    pub covers: Covers,
    /// More than one episode, or a release says it is a batch.
    pub batch: bool,
    /// What the user has of it.
    pub tag: CoverageTag,
    /// Indices into [`AnimeResults::found`], best first.
    pub items: Vec<usize>,
}

impl EpisodeGroup {
    /// The best release of the group.
    #[must_use]
    pub fn best(&self) -> usize {
        self.items[0]
    }
}

/// A search for episodes as it stands: the feeds, what they returned,
/// and the reading chosen for each release.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnimeResults {
    /// The enabled anime feeds; `None` until [`run`] listed them.
    pub feeds: Option<Vec<FeedRow>>,
    /// How many feeds marked Anime the file has, enabled or not: none
    /// is the "No anime feeds" state.
    pub total: usize,
    /// Every release returned, in the order they came.
    pub found: Vec<AnimeFound>,
    /// The chosen reading of each release, by index.
    chosen: Vec<usize>,
}

impl AnimeResults {
    /// Takes in one update of [`run`].
    pub fn apply(&mut self, update: Update<AnimeFound>) {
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
                        self.chosen.extend(found.iter().map(|f| f.preselected));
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

    /// How many releases are weak matches: the "Show N weak matches"
    /// chip.
    #[must_use]
    pub fn weak(&self) -> usize {
        self.count(Strength::Weak)
    }

    fn count(&self, strength: Strength) -> usize {
        self.found.iter().filter(|f| f.strength == strength).count()
    }

    /// The reading chosen for release `ix`: an index into its
    /// [`EpisodeMatch::readings`], [`AnimeFound::preselected`] until the
    /// user picks another.
    #[must_use]
    pub fn reading(&self, ix: usize) -> usize {
        self.chosen.get(ix).copied().unwrap_or(0)
    }

    /// Chooses reading `reading` of release `ix`, as the segmented
    /// choice of an ambiguous row does. Returns whether anything changed.
    pub fn choose(&mut self, ix: usize, reading: usize) -> bool {
        let Some(found) = self.found.get(ix) else {
            return false;
        };
        if reading >= found.episodes.readings().len() {
            return false;
        }
        let slot = &mut self.chosen[ix];
        let changed = *slot != reading;
        *slot = reading;
        changed
    }

    /// What release `ix` covers by its chosen reading, or its raw numbers
    /// when it has none.
    #[must_use]
    pub fn covers(&self, ix: usize) -> Option<Covers> {
        let found = self.found.get(ix)?;
        if let Some(c) = found.episodes.readings().get(self.reading(ix)) {
            return Some(Covers::Placed(c.clone()));
        }
        let (season, episodes) = episodes::file_numbers(&found.name);
        Some(Covers::Raw { season, episodes })
    }

    /// The releases grouped by what they cover, compared with `have`;
    /// weak matches only `with_weak`, dropped ones never. Strong groups
    /// come first, then in chain and episode order (a single episode
    /// before a range from it), raw numbers last; inside a group, strong
    /// releases first, then by confidence, a name with numbers before an
    /// inferred pack, then score and seeders.
    #[must_use]
    pub fn groups(
        &self,
        with_weak: bool,
        have: &AnimeHoldings,
        on: &Episodes,
    ) -> Vec<EpisodeGroup> {
        let mut groups: Vec<EpisodeGroup> = Vec::new();
        for (i, found) in self.found.iter().enumerate() {
            let shown = match found.strength {
                Strength::Strong => true,
                Strength::Weak => with_weak,
                Strength::Dropped => false,
            };
            let Some(covers) = self.covers(i).filter(|_| shown) else {
                continue;
            };
            if let Some(g) = groups.iter_mut().find(|g| g.covers == covers) {
                g.items.push(i);
                g.batch |= found.batch();
            } else {
                groups.push(EpisodeGroup {
                    batch: found.batch() || many(&covers),
                    tag: CoverageTag::of(&covers, have),
                    covers,
                    items: vec![i],
                });
            }
        }
        for g in &mut groups {
            g.items.sort_by(|&a, &b| {
                self.rank(b)
                    .cmp(&self.rank(a))
                    .then(
                        self.found[b]
                            .title
                            .score
                            .total_cmp(&self.found[a].title.score),
                    )
                    .then(seeders(&self.found[b]).cmp(&seeders(&self.found[a])))
            });
        }
        let strong = |g: &EpisodeGroup| self.found[g.best()].strength == Strength::Strong;
        groups.sort_by(|a, b| {
            strong(b)
                .cmp(&strong(a))
                .then_with(|| order(&a.covers, on).cmp(&order(&b.covers, on)))
        });
        groups
    }

    /// [`Self::groups`], narrowed to the groups holding episode
    /// `episode` of the page's entry when one is given: the episode
    /// field of the drawer.
    #[must_use]
    pub fn groups_for(
        &self,
        with_weak: bool,
        have: &AnimeHoldings,
        on: &Episodes,
        episode: Option<EpisodeNumber>,
    ) -> Vec<EpisodeGroup> {
        let mut groups = self.groups(with_weak, have, on);
        if let Some(e) = episode {
            groups.retain(|g| g.covers.holds(on.target.id, e));
        }
        groups
    }

    /// How many weak matches hold episode `episode` of the page's entry
    /// by their chosen reading, or how many there are with no episode:
    /// the count of the "Show N weak matches" chip.
    #[must_use]
    pub fn weak_for(&self, on: &Episodes, episode: Option<EpisodeNumber>) -> usize {
        let Some(e) = episode else {
            return self.weak();
        };
        (0..self.found.len())
            .filter(|&i| self.found[i].strength == Strength::Weak)
            .filter(|&i| self.covers(i).is_some_and(|c| c.holds(on.target.id, e)))
            .count()
    }

    /// Strength, then confidence, then numbers the name gives before a
    /// pack inferred from a name with none.
    fn rank(&self, ix: usize) -> (u8, Confidence, bool) {
        let f = &self.found[ix];
        let strength = match f.strength {
            Strength::Strong => 2,
            Strength::Weak => 1,
            Strength::Dropped => 0,
        };
        (strength, f.episodes.confidence(), !f.inferred())
    }
}

fn seeders(found: &AnimeFound) -> u32 {
    found.release.item.seeders.unwrap_or(0)
}

/// Whether `covers` holds more than one episode.
fn many(covers: &Covers) -> bool {
    match covers {
        Covers::Placed(Coverage::Episodes(spans)) => {
            spans.len() > 1 || spans.iter().any(|s| !s.episodes.is_single())
        }
        Covers::Placed(Coverage::Extra(e)) => e.episodes.is_some_and(|r| !r.is_single()),
        Covers::Raw { episodes, .. } => episodes.is_some_and(|r| !r.is_single()),
    }
}

/// Where a group sorts: placed before raw; then the chain position of its
/// first entry (the target when off the chain), regular episodes before
/// extras, its first episode, and its last.
fn order(covers: &Covers, on: &Episodes) -> (u8, usize, u8, u32, u32) {
    let place = |id: RemoteId| {
        on.chain
            .seasons
            .iter()
            .position(|s| s.id == id)
            .unwrap_or(usize::MAX)
    };
    let thousandths = |r: Option<EpisodeRange>| {
        r.map_or((0, 0), |r| {
            (
                r.start().number().thousandths(),
                r.end().number().thousandths(),
            )
        })
    };
    match covers {
        Covers::Placed(Coverage::Episodes(spans)) => {
            let first = spans.first();
            let (lo, _) = thousandths(first.map(|s| s.episodes));
            let (_, hi) = thousandths(spans.last().map(|s| s.episodes));
            let at = first.map_or(usize::MAX, |s| place(s.entry));
            (0, at, 0, lo, hi)
        }
        Covers::Placed(Coverage::Extra(e)) => {
            let (lo, hi) = thousandths(e.episodes);
            (0, place(e.entry), 1, lo, hi)
        }
        Covers::Raw { season, episodes } => {
            let (lo, hi) = thousandths(*episodes);
            let s = season.map_or(usize::MAX, |s| {
                usize::try_from(s.get()).unwrap_or(usize::MAX)
            });
            (1, s, 0, lo, hi)
        }
    }
}

pub mod play;

#[cfg(test)]
mod tests;
