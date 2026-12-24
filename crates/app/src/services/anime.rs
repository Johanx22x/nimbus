// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An anime work as the release finder and the file selection see it
//! (M3 plan, PR 16; flows G3 and G4), without the screen.
//!
//! - **The adapter** from the tracker's season chain to the parser's:
//!   [`chain`] keeps the seasons that count, with their counts and
//!   whether those are final; [`entry_kind`] reads the tracker format as
//!   the kind of entry the episode matcher wants; [`Episodes::new`] puts
//!   the two together for the entry the user is looking at. The parser
//!   does not depend on the tracker, so the conversion lives here, on
//!   the side that knows both.
//! - **What the user has** of that chain ([`holdings`]): each season's
//!   episodes in the library, the tracker's progress the caller passes,
//!   and where playback of an episode on disk stopped.
//!
//! Pure but for [`holdings`], which reads the library database: run it
//! off the UI thread.

use std::collections::BTreeMap;

use domain::{
    episode::{EpisodeNumber, PlaybackPosition, Season},
    ids::WorkId,
    tracker::TrackerKey,
};
use parser::episode_match::{Chain, ChainSeason, EntryHoldings, EntryKind, Target};
use storage::Store;
use tracker::{MediaFormat, RemoteId, SeasonChain};

use super::convert::to_domain_remote;

/// The kind of entry a tracker format is, for the episode matcher.
/// `counts` says the entry is a season of its chain: a web series
/// (`ONA`) is a series then, and released as extras otherwise. A format
/// the tracker does not give is taken for a series; a music video is
/// matched as a special.
#[must_use]
pub fn entry_kind(format: Option<MediaFormat>, counts: bool) -> EntryKind {
    match format {
        Some(MediaFormat::Movie) => EntryKind::Movie,
        Some(MediaFormat::Special | MediaFormat::Music) => EntryKind::Special,
        Some(MediaFormat::Ova) => EntryKind::Ova,
        Some(MediaFormat::Ona) if !counts => EntryKind::Ova,
        Some(
            MediaFormat::Tv
            | MediaFormat::TvShort
            | MediaFormat::Ona
            | MediaFormat::Manga
            | MediaFormat::Novel
            | MediaFormat::OneShot,
        )
        | None => EntryKind::Series,
    }
}

/// The parser's chain for the tracker's: the entries that count, in
/// order, each with its count as the tracker gives it and whether that
/// count is final ([`tracker::ChainWork::final_episodes`]).
#[must_use]
pub fn chain(chain: &SeasonChain) -> Chain<RemoteId> {
    Chain {
        seasons: chain
            .entries
            .iter()
            .filter(|e| e.counts)
            .map(|e| ChainSeason {
                id: e.work.id,
                episodes: e.work.episodes,
                final_count: e.work.final_episodes().is_some(),
            })
            .collect(),
        cut_before: chain.cut_before,
    }
}

/// The entry the user is looking at and its season chain: what releases
/// and files are matched for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Episodes {
    /// The entry.
    pub target: Target<RemoteId>,
    /// Its chain; [`Chain::unknown`] when none is known.
    pub chain: Chain<RemoteId>,
}

impl Episodes {
    /// The entry `id`, with the format and episode count its page has,
    /// on `season_chain` when one is known. What the page lacks is taken
    /// from the chain's own copy of the entry.
    #[must_use]
    pub fn new(
        id: RemoteId,
        format: Option<MediaFormat>,
        episodes: Option<u32>,
        season_chain: Option<&SeasonChain>,
    ) -> Self {
        let on_path = season_chain.and_then(|c| c.entries.iter().find(|e| e.work.id == id));
        let beside = season_chain.and_then(|c| c.extras.iter().find(|w| w.id == id));
        let listed = on_path.map(|e| &e.work).or(beside);
        let counts = on_path.is_some_and(|e| e.counts);
        let format = format.or_else(|| listed.and_then(|w| w.format));
        Self {
            target: Target {
                id,
                kind: entry_kind(format, counts),
                episodes: episodes.or_else(|| listed.and_then(|w| w.episodes)),
            },
            chain: season_chain.map_or_else(Chain::unknown, chain),
        }
    }

    /// The entry of season `season` of the chain, when the chain is
    /// known from its start.
    #[must_use]
    pub fn season_entry(&self, season: Season) -> Option<RemoteId> {
        if self.chain.cut_before {
            return None;
        }
        let i = usize::try_from(season.get()).ok()?.checked_sub(1)?;
        self.chain.seasons.get(i).map(|s| s.id)
    }

    /// The season number of the target on the chain, when it is one of
    /// its seasons and the chain is known from its start.
    #[must_use]
    pub fn target_season(&self) -> Option<Season> {
        if self.chain.cut_before || self.target.kind != EntryKind::Series {
            return None;
        }
        let i = self
            .chain
            .seasons
            .iter()
            .position(|s| s.id == self.target.id)?;
        u32::try_from(i + 1).ok().map(Season::new)
    }

    /// The entries whose episodes the user may have: the chain's seasons
    /// and the target, each once.
    fn entries(&self) -> Vec<RemoteId> {
        let mut ids: Vec<RemoteId> = self.chain.seasons.iter().map(|s| s.id).collect();
        if !ids.contains(&self.target.id) {
            ids.push(self.target.id);
        }
        ids
    }
}

/// What the user has of a chain: for each entry, its episodes in the
/// library and the tracker's progress; and where playback stopped of
/// the episodes on disk that are not watched yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnimeHoldings {
    /// Each entry's holdings, as [`parser::episode_match::status`] takes
    /// them.
    pub entries: Vec<(RemoteId, EntryHoldings)>,
    /// Saved positions, by entry and episode.
    pub positions: BTreeMap<(RemoteId, EpisodeNumber), PlaybackPosition>,
}

impl AnimeHoldings {
    /// The holdings of `entry`, if it has any.
    #[must_use]
    pub fn of(&self, entry: RemoteId) -> Option<&EntryHoldings> {
        self.entries
            .iter()
            .find(|(id, _)| *id == entry)
            .map(|(_, h)| h)
    }

    /// The tracker's progress of `entry`: episodes 1 to this are watched.
    #[must_use]
    pub fn watched(&self, entry: RemoteId) -> u32 {
        self.of(entry).map_or(0, |h| h.watched)
    }

    /// Whether the library has episode `episode` of `entry`.
    #[must_use]
    pub fn owns(&self, entry: RemoteId, episode: EpisodeNumber) -> bool {
        self.of(entry).is_some_and(|h| h.owned.contains(&episode))
    }

    /// Where playback of episode `episode` of `entry` stopped, when it
    /// is on disk, was played, and is not watched.
    #[must_use]
    pub fn position(&self, entry: RemoteId, episode: EpisodeNumber) -> Option<PlaybackPosition> {
        self.positions.get(&(entry, episode)).copied()
    }

    fn entry_mut(&mut self, entry: RemoteId) -> &mut EntryHoldings {
        let at = if let Some(at) = self.entries.iter().position(|(id, _)| *id == entry) {
            at
        } else {
            self.entries.push((entry, EntryHoldings::default()));
            self.entries.len() - 1
        };
        &mut self.entries[at].1
    }
}

/// What the user has of `episodes`' chain. The library's episodes of an
/// entry are those of the local works linked to it on `tracker`, and,
/// for the target, of `local` too (the page of a local work); an episode
/// whose file gives a season of the chain counts for that season's entry
/// instead (`Season 2/` inside a work linked to the first season).
/// `progress` is the tracker's progress of each entry the user has on a
/// list. Each work is read once.
///
/// # Errors
///
/// Database errors only.
pub fn holdings(
    store: &Store,
    tracker: &TrackerKey,
    local: Option<WorkId>,
    episodes: &Episodes,
    progress: &[(RemoteId, u32)],
) -> storage::Result<AnimeHoldings> {
    let mut have = AnimeHoldings::default();
    for &(entry, watched) in progress {
        let h = have.entry_mut(entry);
        h.watched = h.watched.max(watched);
    }
    // Each work with the entry it is linked to: a work has one link on a
    // tracker, so no work comes twice.
    let mut works: Vec<(WorkId, RemoteId)> = Vec::new();
    for entry in episodes.entries() {
        for work in store.works_linked_to(tracker, &to_domain_remote(entry))? {
            works.push((work, entry));
        }
    }
    if let Some(work) = local
        && !works.iter().any(|(w, _)| *w == work)
    {
        works.push((work, episodes.target.id));
    }
    for (work, linked) in works {
        for chapter in store.chapters(work)? {
            let Some(number) = chapter.number else {
                continue;
            };
            let season = store.chapter_extras(chapter.id)?.and_then(|e| e.season);
            let entry = season
                .and_then(|s| episodes.season_entry(s))
                .unwrap_or(linked);
            let episode = EpisodeNumber::from(number);
            have.entry_mut(entry).owned.insert(episode);
            if let Some(progress) = store.episode_progress(chapter.id)?
                && progress.watched.is_none()
                && let Some(position) = progress.position
            {
                have.positions.insert((entry, episode), position);
            }
        }
    }
    Ok(have)
}

#[cfg(test)]
pub(crate) mod tests {
    use domain::{
        library::{
            ChapterFile, ContentHash, MediaKind, Number, ScannedChapter, ScannedLibrary,
            ScannedVideo, ScannedWork,
        },
        playback::EpisodeProgress,
        time::Timestamp,
    };
    use parser::episode_match::Confidence;
    use tracker::{ChainEntry, ChainWork, ReleaseStatus};

    use super::*;

    /// A chain work: finished with `episodes` when `done`, airing else.
    pub(crate) fn work(
        id: u64,
        format: MediaFormat,
        episodes: Option<u32>,
        done: bool,
    ) -> ChainWork {
        ChainWork {
            id: RemoteId(id),
            format: Some(format),
            status: Some(if done {
                ReleaseStatus::Finished
            } else {
                ReleaseStatus::Releasing
            }),
            episodes,
            season: None,
            season_year: None,
            adult: Some(false),
        }
    }

    /// A fake chain of TV seasons `(id, episodes, finished)`, with a film
    /// between the first two and an OVA beside them.
    pub(crate) fn fake_chain(seasons: &[(u64, Option<u32>, bool)]) -> SeasonChain {
        let mut entries = Vec::new();
        for (i, &(id, n, done)) in seasons.iter().enumerate() {
            if i == 1 {
                entries.push(ChainEntry {
                    work: work(900, MediaFormat::Movie, Some(1), true),
                    counts: false,
                });
            }
            entries.push(ChainEntry {
                work: work(id, MediaFormat::Tv, n, done),
                counts: true,
            });
        }
        SeasonChain {
            start: RemoteId(seasons[0].0),
            entries,
            extras: vec![work(901, MediaFormat::Ova, Some(2), true)],
            cut_before: false,
            cut_after: false,
        }
    }

    #[test]
    fn formats_are_read_as_entry_kinds() {
        assert_eq!(entry_kind(Some(MediaFormat::Tv), true), EntryKind::Series);
        assert_eq!(
            entry_kind(Some(MediaFormat::TvShort), false),
            EntryKind::Series
        );
        assert_eq!(entry_kind(None, false), EntryKind::Series);
        assert_eq!(entry_kind(Some(MediaFormat::Ona), true), EntryKind::Series);
        assert_eq!(entry_kind(Some(MediaFormat::Ona), false), EntryKind::Ova);
        assert_eq!(entry_kind(Some(MediaFormat::Ova), true), EntryKind::Ova);
        assert_eq!(
            entry_kind(Some(MediaFormat::Movie), false),
            EntryKind::Movie
        );
        assert_eq!(
            entry_kind(Some(MediaFormat::Special), false),
            EntryKind::Special
        );
        assert_eq!(
            entry_kind(Some(MediaFormat::Music), false),
            EntryKind::Special
        );
    }

    #[test]
    fn the_chain_keeps_the_seasons_that_count_with_final_counts() {
        let c = chain(&fake_chain(&[(1, Some(12), true), (2, Some(12), false)]));
        assert_eq!(
            c.seasons,
            [
                ChainSeason {
                    id: RemoteId(1),
                    episodes: Some(12),
                    final_count: true
                },
                ChainSeason {
                    id: RemoteId(2),
                    episodes: Some(12),
                    final_count: false
                },
            ]
        );
        assert!(!c.cut_before);
        // Mapped the same way as the tracker maps it.
        let tracker = fake_chain(&[(1, Some(12), true), (2, Some(12), true)]);
        let parser = chain(&tracker);
        for n in 0..30 {
            assert_eq!(parser.map_absolute(n), tracker.map_absolute(n), "{n}");
        }
        let mut cut = tracker.clone();
        cut.cut_before = true;
        assert_eq!(chain(&cut).map_absolute(1), None);
    }

    #[test]
    fn the_target_takes_what_its_page_lacks_from_the_chain() {
        let sc = fake_chain(&[(1, Some(12), true), (2, Some(10), false)]);
        let e = Episodes::new(RemoteId(2), None, None, Some(&sc));
        assert_eq!(
            e.target,
            Target {
                id: RemoteId(2),
                kind: EntryKind::Series,
                episodes: Some(10)
            }
        );
        assert_eq!(e.target_season(), Some(Season::new(2)));
        assert_eq!(e.season_entry(Season::new(1)), Some(RemoteId(1)));
        assert_eq!(e.season_entry(Season::new(3)), None);
        assert_eq!(e.season_entry(Season::new(0)), None);
        // The film on the path and the OVA beside it are not seasons.
        let film = Episodes::new(RemoteId(900), None, None, Some(&sc));
        assert_eq!(film.target.kind, EntryKind::Movie);
        assert_eq!(film.target_season(), None);
        let ova = Episodes::new(RemoteId(901), None, Some(3), Some(&sc));
        assert_eq!(
            (ova.target.kind, ova.target.episodes),
            (EntryKind::Ova, Some(3))
        );
        // No chain: nothing is placed on seasons.
        let alone = Episodes::new(RemoteId(5), Some(MediaFormat::Tv), Some(24), None);
        assert_eq!(alone.chain, Chain::unknown());
        assert_eq!(alone.target_season(), None);
        assert_eq!(alone.season_entry(Season::new(1)), None);
        // The page's own values win.
        let e = Episodes::new(RemoteId(2), Some(MediaFormat::Ona), Some(13), Some(&sc));
        assert_eq!(
            (e.target.kind, e.target.episodes),
            (EntryKind::Series, Some(13))
        );
    }

    #[test]
    fn a_release_is_matched_through_the_adapted_chain() {
        let sc = fake_chain(&[(1, Some(12), true), (2, Some(12), true)]);
        let e = Episodes::new(RemoteId(1), Some(MediaFormat::Tv), Some(12), Some(&sc));
        let m = parser::episode_match::match_release(
            &parser::anime::parse("[Example Subs] Example Anime - 15 [1080p]"),
            &e.target,
            &e.chain,
        );
        assert_eq!(m.confidence(), Confidence::Exact);
        let parser::episode_match::Coverage::Episodes(spans) = m.best().unwrap() else {
            panic!("episodes");
        };
        assert_eq!(spans[0].entry, RemoteId(2));
        assert_eq!(spans[0].episodes.start(), EpisodeNumber::whole(3).unwrap());
    }

    /// Adds an anime work "Example Anime" with episodes `(season,
    /// number)` to `store`, and returns it.
    pub(crate) fn anime_work(
        store: &Store,
        folder: &std::path::Path,
        episodes: &[(Option<u32>, u32)],
    ) -> WorkId {
        let before = store.works(None).unwrap().len();
        let chapters = episodes
            .iter()
            .enumerate()
            .map(|(i, &(season, n))| {
                let mut hash = [0u8; 32];
                hash[0] = u8::try_from(i + 1).unwrap();
                hash[1] = u8::try_from(before + 1).unwrap();
                ScannedChapter {
                    volume: None,
                    number: Number::whole(n),
                    title: None,
                    file: ChapterFile {
                        path: format!("Example Anime/{i:02} - {n:02}.mkv").into(),
                        size: 10,
                        modified: Timestamp::from_millis(1),
                        hash: ContentHash::from_bytes(hash),
                    },
                    video: Some(ScannedVideo {
                        season: season.map(Season::new),
                        companions: Vec::new(),
                    }),
                }
            })
            .collect();
        store
            .upsert_library(
                ScannedLibrary {
                    folder: folder.to_owned(),
                    works: vec![ScannedWork {
                        path: "Example Anime".into(),
                        title: "Example Anime".into(),
                        kind: MediaKind::Anime,
                        chapters,
                    }],
                },
                Timestamp::from_millis(1),
            )
            .unwrap();
        store
            .works(None)
            .unwrap()
            .into_iter()
            .map(|w| w.id)
            .max()
            .unwrap()
    }

    #[test]
    fn holdings_place_each_episode_on_its_season_entry() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db.sqlite3")).unwrap();
        let tracker = TrackerKey::new("fake").unwrap();
        let work = anime_work(
            &store,
            &dir.path().join("library"),
            &[(None, 1), (None, 2), (Some(1), 3), (Some(2), 1)],
        );
        crate::feeds::find::tests::link(&store, work, "1");
        let chapters = store.chapters(work).unwrap();
        let second = chapters
            .iter()
            .find(|c| c.number == Number::whole(2))
            .unwrap()
            .id;
        let position = PlaybackPosition::from_millis(760_000, 1_440_000).unwrap();
        store
            .record_playback(
                second,
                EpisodeProgress {
                    position: Some(position),
                    played_ms: None,
                    watched: None,
                    updated_at: Timestamp::from_millis(5),
                },
                None,
            )
            .unwrap();
        let sc = fake_chain(&[(1, Some(12), true), (2, Some(12), false)]);
        let episodes = Episodes::new(RemoteId(1), None, None, Some(&sc));
        let have = holdings(
            &store,
            &tracker,
            None,
            &episodes,
            &[(RemoteId(1), 1), (RemoteId(1), 0)],
        )
        .unwrap();
        let ep = |n| EpisodeNumber::whole(n).unwrap();
        assert_eq!(
            have.of(RemoteId(1)).unwrap().owned,
            [ep(1), ep(2), ep(3)].into()
        );
        assert_eq!(have.of(RemoteId(2)).unwrap().owned, [ep(1)].into());
        assert_eq!(have.watched(RemoteId(1)), 1, "the highest progress");
        assert_eq!(have.watched(RemoteId(2)), 0);
        assert!(have.owns(RemoteId(2), ep(1)) && !have.owns(RemoteId(2), ep(2)));
        assert_eq!(have.position(RemoteId(1), ep(2)), Some(position));
        assert_eq!(have.position(RemoteId(1), ep(1)), None);
        // The same work, as the local page of the second season: read once.
        let on_two = Episodes::new(RemoteId(2), None, None, Some(&sc));
        let again = holdings(&store, &tracker, Some(work), &on_two, &[]).unwrap();
        assert_eq!(again.of(RemoteId(1)).unwrap().owned.len(), 3);
        // A page's own format wins: a film is no season, even on the path.
        let odd = Episodes::new(RemoteId(2), Some(MediaFormat::Movie), None, Some(&sc));
        assert_eq!(odd.target_season(), None);
        // A target off the chain has its linked works read too.
        let alone = anime_work(&store, &dir.path().join("alone"), &[(None, 4)]);
        crate::feeds::find::tests::link(&store, alone, "5");
        let off = Episodes::new(RemoteId(5), None, None, Some(&sc));
        let h = holdings(&store, &tracker, None, &off, &[]).unwrap();
        assert!(h.owns(RemoteId(5), ep(4)));
        // A local work with no link counts for the target.
        let other = anime_work(&store, &dir.path().join("other"), &[(None, 7)]);
        let local = holdings(&store, &tracker, Some(other), &on_two, &[]).unwrap();
        assert!(local.owns(RemoteId(2), ep(7)));
        assert!(local.owns(RemoteId(2), ep(1)));
    }

    #[test]
    fn a_watched_episode_has_no_position() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db.sqlite3")).unwrap();
        let work = anime_work(&store, &dir.path().join("library"), &[(None, 1)]);
        let chapter = store.chapters(work).unwrap()[0].id;
        store
            .record_playback(
                chapter,
                EpisodeProgress {
                    position: Some(PlaybackPosition::from_millis(1_000, 2_000).unwrap()),
                    played_ms: None,
                    watched: Some(domain::episode::Watched {
                        at: Timestamp::from_millis(3),
                    }),
                    updated_at: Timestamp::from_millis(3),
                },
                None,
            )
            .unwrap();
        let episodes = Episodes::new(RemoteId(1), None, Some(12), None);
        let have = holdings(
            &store,
            &TrackerKey::new("fake").unwrap(),
            Some(work),
            &episodes,
            &[],
        )
        .unwrap();
        assert!(have.positions.is_empty());
        assert!(have.owns(RemoteId(1), EpisodeNumber::whole(1).unwrap()));
    }
}
