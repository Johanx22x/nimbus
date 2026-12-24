// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The season chain of an anime: its seasons in order, as the tracker
//! links them by prequel and sequel, with their episode counts, so a
//! release numbered from the first season on (`Title - 27`) can be mapped
//! onto the right season's entry ([`SeasonChain::map_absolute`]).
//!
//! The chain is built by [`build`] from one read per work
//! ([`ChainNode`]: the work and its direct prequels and sequels), so
//! every adapter and the fake walk it the same way. The rules:
//!
//! - **What counts.** Television entries (TV, short TV) are seasons and
//!   count. Web series count too when the chain is asked for one (a show
//!   released online). Films, OVAs, specials and everything else never
//!   count: they are listed, on the path when they link two seasons, in
//!   [`SeasonChain::extras`] otherwise.
//! - **Which way.** From a work, the next season is the one of its
//!   sequels (prequels, going back) that counts; among several, the
//!   earliest by season and year (the latest, going back), then by id.
//!   The others go to the extras.
//! - **Gaps.** When no sequel counts, one that does not may link to the
//!   next season (`S1 → film → S2`): each is read, earliest first, and
//!   the first with a counting sequel of its own is the bridge. Only one
//!   such step at a time; two in a row end the chain.
//! - **Cycles.** A work already on the chain or read as a bridge is never
//!   taken again.
//! - **Bounds.** At most [`MAX_CHAIN_READS`] reads, the start included,
//!   back first: the side that ran out is marked cut
//!   ([`SeasonChain::cut_before`], [`SeasonChain::cut_after`]), and
//!   absolute numbers do not map when the start of the chain is not
//!   known. A work the tracker no longer has ends that side, cut.
//! - **Counts.** A season's count is used only once it is final
//!   ([`ChainWork::final_episodes`]): a season still airing, paused or
//!   not out yet has none, and takes every number after the seasons
//!   before it (see [`domain::absolute`]).
//! - **Adult works.** With [`AdultContent::Exclude`], a work not known
//!   to be safe is left out of the chain: never on the path or among
//!   the extras. The start is then not found. A walk that ends where it
//!   left one out is marked cut, as the numbers past it are not known.

use std::collections::HashSet;

use crate::{AdultContent, Error, MediaFormat, ReleaseStatus, RemoteId, Season};

/// Most reads one chain takes, the start's included.
pub const MAX_CHAIN_READS: usize = 12;

/// Most prequels and sequels kept from one read.
pub const MAX_NEIGHBOURS: usize = 32;

/// One work of a chain, as the tracker lists it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChainWork {
    /// The work.
    pub id: RemoteId,
    /// How it was released, if known.
    pub format: Option<MediaFormat>,
    /// Where it is in its release, if known.
    pub status: Option<ReleaseStatus>,
    /// Its episodes as the tracker gives them: for a work still airing,
    /// the planned count, if any. Use [`Self::final_episodes`] for
    /// numbering.
    pub episodes: Option<u32>,
    /// The season it started in, if known.
    pub season: Option<Season>,
    /// The year of that season, if known.
    pub season_year: Option<u16>,
    /// It is an adult work, if the tracker says.
    pub adult: Option<bool>,
}

impl ChainWork {
    /// The episode count, only once it is final: the work finished, or
    /// was cancelled with what it aired, and has at least one episode.
    #[must_use]
    pub fn final_episodes(&self) -> Option<u32> {
        match self.status {
            Some(ReleaseStatus::Finished | ReleaseStatus::Cancelled) => {
                self.episodes.filter(|n| *n > 0)
            }
            _ => None,
        }
    }
}

/// What one read of a work gives: the work, and its direct prequels and
/// sequels among anime, as the tracker links them.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChainNode {
    /// The work read.
    pub work: ChainWork,
    /// The works it names as its prequels.
    pub prequels: Vec<ChainWork>,
    /// The works it names as its sequels.
    pub sequels: Vec<ChainWork>,
}

/// One work on the path of a chain.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChainEntry {
    /// The work.
    pub work: ChainWork,
    /// It is a season, and its episodes count in absolute numbers; a
    /// film or special that links two seasons does not.
    pub counts: bool,
}

/// The seasons of an anime in order, with what lies between and beside
/// them. See the [module](self) for how it is built.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SeasonChain {
    /// The work the chain was asked for.
    pub start: RemoteId,
    /// The path, first season first: the seasons, and the works that
    /// link them.
    pub entries: Vec<ChainEntry>,
    /// Prequels and sequels off the path (films, specials, side
    /// entries), in the order they were found. None of them counts.
    pub extras: Vec<ChainWork>,
    /// The chain was cut before its first entry: earlier seasons may
    /// exist, so absolute numbers do not map.
    pub cut_before: bool,
    /// The chain was cut after its last entry: later seasons may exist.
    pub cut_after: bool,
}

impl SeasonChain {
    /// The seasons that count, in order, with their final counts.
    pub fn seasons(&self) -> impl Iterator<Item = (RemoteId, Option<u32>)> + '_ {
        self.entries
            .iter()
            .filter(|e| e.counts)
            .map(|e| (e.work.id, e.work.final_episodes()))
    }

    /// The season and episode that absolute episode `absolute` is, by the
    /// rules of [`domain::absolute`]. `None` when it cannot be told: the
    /// chain is [cut before](Self::cut_before), the number is 0 or past
    /// the last known season, or it lies beyond a season whose count is
    /// not final.
    #[must_use]
    pub fn map_absolute(&self, absolute: u32) -> Option<(RemoteId, u32)> {
        if self.cut_before {
            return None;
        }
        domain::absolute::map_absolute(self.seasons(), absolute)
    }

    /// The absolute number of episode `episode` of season `id`: the
    /// inverse of [`Self::map_absolute`], `None` under the same
    /// conditions or when `id` is not a season of this chain.
    #[must_use]
    pub fn to_absolute(&self, id: RemoteId, episode: u32) -> Option<u32> {
        if self.cut_before {
            return None;
        }
        domain::absolute::to_absolute(self.seasons(), &id, episode)
    }
}

/// Which way a walk goes.
#[derive(Clone, Copy)]
enum Way {
    Back,
    On,
}

impl Way {
    fn of(self, node: &ChainNode) -> &[ChainWork] {
        match self {
            Self::Back => &node.prequels,
            Self::On => &node.sequels,
        }
    }
}

/// What a walk needs throughout.
struct Walk<'a, F> {
    read: &'a mut F,
    /// Reads left.
    budget: usize,
    /// Web series count.
    online: bool,
    adult: AdultContent,
    /// Works on the path or read as a bridge.
    seen: HashSet<RemoteId>,
    extras: Vec<ChainWork>,
}

impl<F: FnMut(RemoteId) -> Result<ChainNode, Error>> Walk<'_, F> {
    fn counts(&self, w: &ChainWork) -> bool {
        match w.format {
            Some(MediaFormat::Tv | MediaFormat::TvShort) => true,
            Some(MediaFormat::Ona) => self.online,
            _ => false,
        }
    }

    /// The work may be shown, by the adult setting.
    fn shown(&self, w: &ChainWork) -> bool {
        self.adult == AdultContent::Include || w.adult == Some(false)
    }

    /// `node` names, one way, a work left out as adult (never one
    /// taken, as only works shown are).
    fn hides(&self, node: &ChainNode, way: Way) -> bool {
        way.of(node)
            .iter()
            .take(MAX_NEIGHBOURS)
            .any(|w| !self.shown(w))
    }

    /// `node`'s works one way that are not taken yet and may be shown,
    /// each once, in the order the next one is chosen.
    fn open(&self, node: &ChainNode, way: Way) -> Vec<ChainWork> {
        let mut out: Vec<ChainWork> = Vec::new();
        for w in way.of(node).iter().take(MAX_NEIGHBOURS) {
            if !self.seen.contains(&w.id) && self.shown(w) && !out.iter().any(|o| o.id == w.id) {
                out.push(w.clone());
            }
        }
        let key = |w: &ChainWork| {
            (
                w.season_year.is_none(),
                w.season_year,
                w.season.map(season_order),
                w.id,
            )
        };
        match way {
            Way::On => out.sort_by_key(key),
            Way::Back => out.sort_by(|a, b| {
                let (ka, kb) = (key(a), key(b));
                // Unknown dates last, the rest latest first.
                ka.0.cmp(&kb.0).then_with(|| kb.cmp(&ka))
            }),
        }
        out
    }

    /// One read, if the budget allows: `Ok(None)` when it does not or the
    /// tracker no longer has the work.
    fn read(&mut self, id: RemoteId) -> Result<Option<ChainNode>, Error> {
        if self.budget == 0 {
            return Ok(None);
        }
        self.budget -= 1;
        match (self.read)(id) {
            Ok(node) => Ok(Some(node)),
            Err(Error::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Walks from `from` one way: the works in the order met, and whether
    /// the walk was cut.
    fn walk(&mut self, from: &ChainNode, way: Way) -> Result<(Vec<ChainEntry>, bool), Error> {
        let mut out = Vec::new();
        let mut node = from.clone();
        loop {
            let open = self.open(&node, way);
            let (seasons, others): (Vec<_>, Vec<_>) =
                open.into_iter().partition(|w| self.counts(w));
            if let Some(next) = seasons.first().cloned() {
                self.extras.extend(seasons.into_iter().skip(1));
                self.extras.extend(others);
                self.seen.insert(next.id);
                let Some(n) = self.read(next.id)? else {
                    out.push(ChainEntry {
                        work: next,
                        counts: true,
                    });
                    return Ok((out, true));
                };
                out.push(ChainEntry {
                    work: n.work.clone(),
                    counts: true,
                });
                node = n;
                continue;
            }
            // No season next: look for a bridge to one.
            let mut bridge = None;
            let mut cut = false;
            for w in others {
                if bridge.is_some() {
                    self.extras.push(w);
                    continue;
                }
                self.seen.insert(w.id);
                let Some(n) = self.read(w.id)? else {
                    // Out of reads, or gone: it may have been the bridge,
                    // so what lies past it is not known.
                    cut = true;
                    self.extras.push(w);
                    continue;
                };
                if self.open(&n, way).iter().any(|s| self.counts(s)) {
                    bridge = Some(n);
                } else {
                    self.extras.push(n.work);
                }
            }
            match bridge {
                Some(n) => {
                    out.push(ChainEntry {
                        work: n.work.clone(),
                        counts: false,
                    });
                    node = n;
                }
                None => return Ok((out, cut || self.hides(&node, way))),
            }
        }
    }
}

fn season_order(s: Season) -> u8 {
    match s {
        Season::Winter => 0,
        Season::Spring => 1,
        Season::Summer => 2,
        Season::Fall => 3,
    }
}

/// Builds the season chain of `start` with `read`, which reads one work
/// and its direct prequels and sequels (an adapter's request, or a
/// cache), showing adult works only as `adult` allows. See the
/// [module](self) for the rules.
///
/// # Errors
///
/// [`Error::NotFound`] when there is no such anime, or it is left out as
/// adult; any other error of `read`, which ends the walk (nothing
/// partial is returned).
pub fn build(
    start: RemoteId,
    adult: AdultContent,
    mut read: impl FnMut(RemoteId) -> Result<ChainNode, Error>,
) -> Result<SeasonChain, Error> {
    let first = read(start)?;
    let online = first.work.format == Some(MediaFormat::Ona);
    let mut walk = Walk {
        read: &mut read,
        budget: MAX_CHAIN_READS - 1,
        online,
        adult,
        seen: HashSet::from([start]),
        extras: Vec::new(),
    };
    if !walk.shown(&first.work) {
        return Err(Error::NotFound);
    }
    let start_counts = walk.counts(&first.work);
    let (before, cut_before) = walk.walk(&first, Way::Back)?;
    let (after, cut_after) = walk.walk(&first, Way::On)?;
    let mut entries: Vec<ChainEntry> = before.into_iter().rev().collect();
    entries.push(ChainEntry {
        work: first.work,
        counts: start_counts,
    });
    entries.extend(after);
    let mut extras: Vec<ChainWork> = Vec::new();
    for w in walk.extras {
        let taken =
            entries.iter().any(|e| e.work.id == w.id) || extras.iter().any(|x| x.id == w.id);
        if !taken {
            extras.push(w);
        }
    }
    Ok(SeasonChain {
        start,
        entries,
        extras,
        cut_before,
        cut_after,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// A fictional graph of works, read one node at a time.
    #[derive(Default)]
    struct Graph {
        works: BTreeMap<u64, ChainWork>,
        prequels: BTreeMap<u64, Vec<u64>>,
        sequels: BTreeMap<u64, Vec<u64>>,
        reads: Vec<u64>,
    }

    impl Graph {
        fn work(
            &mut self,
            id: u64,
            format: MediaFormat,
            status: ReleaseStatus,
            episodes: Option<u32>,
            year: u16,
        ) -> &mut Self {
            self.works.insert(
                id,
                ChainWork {
                    id: RemoteId(id),
                    format: Some(format),
                    status: Some(status),
                    episodes,
                    season: Some(Season::Spring),
                    season_year: Some(year),
                    adult: Some(false),
                },
            );
            self
        }

        fn tv(&mut self, id: u64, episodes: u32, year: u16) -> &mut Self {
            self.work(
                id,
                MediaFormat::Tv,
                ReleaseStatus::Finished,
                Some(episodes),
                year,
            )
        }

        /// Sets when `id` started.
        fn when(&mut self, id: u64, season: Option<Season>, year: Option<u16>) -> &mut Self {
            let w = self.works.get_mut(&id).unwrap();
            w.season = season;
            w.season_year = year;
            self
        }

        fn special(&mut self, id: u64, year: u16) -> &mut Self {
            self.work(
                id,
                MediaFormat::Special,
                ReleaseStatus::Finished,
                Some(1),
                year,
            )
        }

        /// `a`'s sequel is `b`, and `b`'s prequel is `a`.
        fn link(&mut self, a: u64, b: u64) -> &mut Self {
            self.sequels.entry(a).or_default().push(b);
            self.prequels.entry(b).or_default().push(a);
            self
        }

        fn node(&mut self, id: u64) -> Result<ChainNode, Error> {
            self.reads.push(id);
            let work = self.works.get(&id).cloned().ok_or(Error::NotFound)?;
            let list = |m: &BTreeMap<u64, Vec<u64>>| -> Vec<ChainWork> {
                m.get(&id)
                    .into_iter()
                    .flatten()
                    .filter_map(|n| self.works.get(n).cloned())
                    .collect()
            };
            Ok(ChainNode {
                prequels: list(&self.prequels),
                sequels: list(&self.sequels),
                work,
            })
        }

        fn chain(&mut self, start: u64) -> SeasonChain {
            build(RemoteId(start), AdultContent::Exclude, |id| self.node(id.0)).unwrap()
        }
    }

    fn path(c: &SeasonChain) -> Vec<(u64, bool)> {
        c.entries.iter().map(|e| (e.work.id.0, e.counts)).collect()
    }

    fn extras(c: &SeasonChain) -> Vec<u64> {
        c.extras.iter().map(|w| w.id.0).collect()
    }

    #[test]
    fn the_chain_runs_from_the_first_season_whichever_is_asked() {
        let mut g = Graph::default();
        g.tv(1, 24, 2030).tv(2, 12, 2031).tv(3, 12, 2032);
        g.link(1, 2).link(2, 3);
        for start in [1, 2, 3] {
            let c = g.chain(start);
            assert_eq!(path(&c), vec![(1, true), (2, true), (3, true)]);
            assert!(!c.cut_before && !c.cut_after);
            assert_eq!(c.start, RemoteId(start));
            assert_eq!(c.map_absolute(27), Some((RemoteId(2), 3)));
            assert_eq!(c.map_absolute(37), Some((RemoteId(3), 1)));
            assert_eq!(c.map_absolute(49), None);
            assert_eq!(c.to_absolute(RemoteId(3), 1), Some(37));
        }
    }

    #[test]
    fn one_read_per_work_on_the_path() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2031);
        g.link(1, 2);
        g.chain(2);
        assert_eq!(g.reads, vec![2, 1]);
    }

    #[test]
    fn specials_beside_the_seasons_are_listed_and_do_not_count() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2031);
        g.work(10, MediaFormat::Ova, ReleaseStatus::Finished, Some(2), 2030)
            .work(
                11,
                MediaFormat::Special,
                ReleaseStatus::Finished,
                Some(1),
                2031,
            )
            .work(
                12,
                MediaFormat::Movie,
                ReleaseStatus::Finished,
                Some(1),
                2032,
            );
        // The OVA is a sequel of season 1 too, dated before season 2.
        g.link(1, 10).link(1, 2).link(2, 11).link(2, 12);
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true), (2, true)]);
        assert_eq!(extras(&c), vec![10, 11, 12]);
        assert_eq!(c.map_absolute(13), Some((RemoteId(2), 1)));
        // The OVA beside a season is not read; those after the last
        // season are, as they might lead to another.
        assert_eq!(g.reads, vec![1, 2, 11, 12]);
    }

    #[test]
    fn a_film_between_two_seasons_bridges_the_gap() {
        let mut g = Graph::default();
        g.tv(1, 24, 2030).tv(2, 12, 2032);
        g.work(
            10,
            MediaFormat::Movie,
            ReleaseStatus::Finished,
            Some(1),
            2031,
        );
        g.link(1, 10).link(10, 2);
        for start in [1, 2] {
            let c = g.chain(start);
            assert_eq!(path(&c), vec![(1, true), (10, false), (2, true)]);
            assert_eq!(c.map_absolute(25), Some((RemoteId(2), 1)));
            assert_eq!(extras(&c), Vec::<u64>::new());
        }
    }

    #[test]
    fn a_bridge_is_the_first_work_that_leads_to_a_season() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2033);
        g.work(
            10,
            MediaFormat::Special,
            ReleaseStatus::Finished,
            Some(1),
            2031,
        )
        .work(
            11,
            MediaFormat::Movie,
            ReleaseStatus::Finished,
            Some(1),
            2032,
        );
        // The special comes first but leads nowhere; the film leads on.
        g.link(1, 10).link(1, 11).link(11, 2);
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true), (11, false), (2, true)]);
        assert_eq!(extras(&c), vec![10]);
    }

    #[test]
    fn two_non_seasons_in_a_row_end_the_chain() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2033);
        g.work(10, MediaFormat::Ova, ReleaseStatus::Finished, Some(2), 2031)
            .work(
                11,
                MediaFormat::Movie,
                ReleaseStatus::Finished,
                Some(1),
                2032,
            );
        g.link(1, 10).link(10, 11).link(11, 2);
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true)]);
        assert_eq!(extras(&c), vec![10]);
        assert!(!c.cut_after);
        assert_eq!(c.map_absolute(13), None);
    }

    #[test]
    fn a_trailing_film_is_an_extra_not_part_of_the_path() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030);
        g.work(
            10,
            MediaFormat::Movie,
            ReleaseStatus::Finished,
            Some(1),
            2031,
        );
        g.link(1, 10);
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true)]);
        assert_eq!(extras(&c), vec![10]);
    }

    #[test]
    fn a_cycle_is_walked_once() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2031).tv(3, 12, 2032);
        // Season 3 names season 1 as its sequel, and season 1 names
        // season 3 as its prequel.
        g.link(1, 2).link(2, 3).link(3, 1);
        let c = g.chain(2);
        assert_eq!(path(&c).len(), 3);
        let ids: HashSet<u64> = path(&c).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids.len(), 3);
        assert!(g.reads.len() <= 3, "{:?}", g.reads);
    }

    #[test]
    fn a_work_naming_itself_is_not_taken_again() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030);
        g.link(1, 1);
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true)]);
        assert_eq!(g.reads, vec![1]);
    }

    #[test]
    fn split_cours_are_seasons_of_their_own() {
        let mut g = Graph::default();
        // Season 1 in two parts, each its own entry, then season 2.
        g.tv(1, 12, 2030).tv(2, 13, 2030).tv(3, 12, 2031);
        g.link(1, 2).link(2, 3);
        let c = g.chain(3);
        assert_eq!(c.map_absolute(12), Some((RemoteId(1), 12)));
        assert_eq!(c.map_absolute(13), Some((RemoteId(2), 1)));
        assert_eq!(c.map_absolute(25), Some((RemoteId(2), 13)));
        assert_eq!(c.map_absolute(26), Some((RemoteId(3), 1)));
    }

    #[test]
    fn an_airing_last_season_takes_every_number_after_the_last_known_one() {
        let mut g = Graph::default();
        g.tv(1, 24, 2030);
        // Announced as 12, still airing: not final.
        g.work(2, MediaFormat::Tv, ReleaseStatus::Releasing, Some(12), 2031);
        g.link(1, 2);
        let c = g.chain(1);
        assert_eq!(c.entries[1].work.final_episodes(), None);
        assert_eq!(c.entries[1].work.episodes, Some(12));
        assert_eq!(c.map_absolute(27), Some((RemoteId(2), 3)));
        assert_eq!(c.map_absolute(40), Some((RemoteId(2), 16)));
    }

    #[test]
    fn nothing_maps_past_a_season_whose_count_is_unknown() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(3, 12, 2032);
        g.work(2, MediaFormat::Tv, ReleaseStatus::Finished, None, 2031);
        g.link(1, 2).link(2, 3);
        let c = g.chain(1);
        assert_eq!(path(&c).len(), 3);
        assert_eq!(c.map_absolute(13), Some((RemoteId(2), 1)));
        assert_eq!(c.to_absolute(RemoteId(3), 1), None);
        // Paused and not out yet count as unknown too.
        for status in [ReleaseStatus::Hiatus, ReleaseStatus::NotYetReleased] {
            let mut g = Graph::default();
            g.tv(1, 12, 2030)
                .work(2, MediaFormat::Tv, status, Some(12), 2031)
                .tv(3, 12, 2032);
            g.link(1, 2).link(2, 3);
            assert_eq!(g.chain(1).to_absolute(RemoteId(3), 1), None);
        }
    }

    #[test]
    fn a_cancelled_season_counts_what_it_aired() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030)
            .work(2, MediaFormat::Tv, ReleaseStatus::Cancelled, Some(5), 2031)
            .tv(3, 12, 2032);
        g.link(1, 2).link(2, 3);
        assert_eq!(g.chain(1).map_absolute(18), Some((RemoteId(3), 1)));
    }

    #[test]
    fn web_series_count_only_in_a_chain_asked_for_one() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030);
        g.work(2, MediaFormat::Ona, ReleaseStatus::Finished, Some(10), 2031)
            .work(3, MediaFormat::Ona, ReleaseStatus::Finished, Some(10), 2032);
        g.link(1, 2).link(2, 3);
        // From the TV season, the web series lead nowhere that counts.
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true)]);
        assert_eq!(extras(&c), vec![2]);
        // From a web series, they are seasons, and so is the TV one.
        let c = g.chain(3);
        assert_eq!(path(&c), vec![(1, true), (2, true), (3, true)]);
        assert_eq!(c.map_absolute(13), Some((RemoteId(2), 1)));
    }

    #[test]
    fn of_two_sequel_seasons_the_earliest_is_next() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2032).tv(3, 12, 2031);
        g.link(1, 2).link(1, 3);
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true), (3, true)]);
        assert_eq!(extras(&c), vec![2]);
    }

    #[test]
    fn of_two_prequel_seasons_the_latest_is_next_back() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2031).tv(3, 12, 2032);
        g.link(1, 3).link(2, 3);
        let c = g.chain(3);
        assert_eq!(path(&c), vec![(2, true), (3, true)]);
        assert_eq!(extras(&c), vec![1]);
    }

    #[test]
    fn a_long_chain_is_cut_at_the_read_limit() {
        let mut g = Graph::default();
        let n = u64::try_from(MAX_CHAIN_READS).unwrap() + 5;
        for id in 1..=n {
            g.tv(id, 10, 2000 + u16::try_from(id).unwrap());
            if id > 1 {
                g.link(id - 1, id);
            }
        }
        // From the last season back: earlier seasons are cut off.
        let c = g.chain(n);
        assert_eq!(g.reads.len(), MAX_CHAIN_READS);
        assert!(c.cut_before && !c.cut_after);
        assert_eq!(c.map_absolute(1), None);
        assert_eq!(c.to_absolute(RemoteId(n), 1), None);
        // The work found past the last read is still listed.
        assert_eq!(c.entries.len(), MAX_CHAIN_READS + 1);
        // From the first season on, numbers still map, up to the cut.
        g.reads.clear();
        let c = g.chain(1);
        assert!(!c.cut_before && c.cut_after);
        assert_eq!(c.map_absolute(21), Some((RemoteId(3), 1)));
        assert_eq!(g.reads.len(), MAX_CHAIN_READS);
    }

    #[test]
    fn a_work_the_tracker_no_longer_has_cuts_that_side() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2031);
        g.link(1, 2);
        // Season 2 names a season 3 that cannot be read.
        g.sequels.entry(2).or_default().push(3);
        g.works.insert(
            3,
            ChainWork {
                id: RemoteId(3),
                format: Some(MediaFormat::Tv),
                status: None,
                episodes: None,
                season: None,
                season_year: None,
                adult: Some(false),
            },
        );
        let mut reads = 0;
        let c = build(RemoteId(1), AdultContent::Exclude, |id| {
            reads += 1;
            if id == RemoteId(3) {
                Err(Error::NotFound)
            } else {
                g.node(id.0)
            }
        })
        .unwrap();
        assert_eq!(reads, 3);
        assert_eq!(path(&c), vec![(1, true), (2, true), (3, true)]);
        assert!(c.cut_after);
    }

    #[test]
    fn an_unknown_start_is_not_found_and_other_errors_end_the_walk() {
        let mut g = Graph::default();
        assert_eq!(
            build(RemoteId(9), AdultContent::Exclude, |id| g.node(id.0)),
            Err(Error::NotFound)
        );
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2031);
        g.link(1, 2);
        let got = build(RemoteId(1), AdultContent::Exclude, |id| {
            if id == RemoteId(2) {
                Err(Error::Transport("offline".into()))
            } else {
                g.node(id.0)
            }
        });
        assert_eq!(got, Err(Error::Transport("offline".into())));
    }

    #[test]
    fn a_film_asked_for_is_on_the_path_and_does_not_count() {
        let mut g = Graph::default();
        g.tv(1, 24, 2030).tv(2, 12, 2032);
        g.work(
            10,
            MediaFormat::Movie,
            ReleaseStatus::Finished,
            Some(1),
            2031,
        );
        g.link(1, 10).link(10, 2);
        let c = g.chain(10);
        assert_eq!(path(&c), vec![(1, true), (10, false), (2, true)]);
        assert_eq!(c.map_absolute(25), Some((RemoteId(2), 1)));
        assert_eq!(c.to_absolute(RemoteId(10), 1), None);
    }

    #[test]
    fn a_missing_bridge_cuts_that_side() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2032);
        g.work(
            10,
            MediaFormat::Movie,
            ReleaseStatus::Finished,
            Some(1),
            2031,
        );
        g.link(1, 10).link(10, 2);
        // The film between the seasons cannot be read: season 2 might not
        // be the first, so nothing maps.
        let c = build(RemoteId(2), AdultContent::Exclude, |id| {
            if id == RemoteId(10) {
                Err(Error::NotFound)
            } else {
                g.node(id.0)
            }
        })
        .unwrap();
        assert_eq!(path(&c), vec![(2, true)]);
        assert!(c.cut_before);
        assert_eq!(c.map_absolute(1), None);
    }

    #[test]
    fn running_out_of_reads_among_bridges_cuts_that_side() {
        let reads = u64::try_from(MAX_CHAIN_READS).unwrap();
        for (specials, cut) in [(reads - 1, false), (reads, true)] {
            let mut g = Graph::default();
            g.tv(1, 12, 2030);
            for id in 0..specials {
                g.special(100 + id, 2031).link(1, 100 + id);
            }
            let c = g.chain(1);
            assert_eq!(c.cut_after, cut, "{specials}");
            assert_eq!(c.extras.len(), usize::try_from(specials).unwrap());
        }
    }

    #[test]
    fn a_season_set_aside_and_later_taken_is_not_an_extra() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2031).tv(3, 12, 2032);
        // Season 1 names both later seasons as sequels.
        g.link(1, 2).link(1, 3).link(2, 3);
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true), (2, true), (3, true)]);
        assert_eq!(extras(&c), Vec::<u64>::new());
    }

    #[test]
    fn a_work_beside_two_seasons_is_listed_once_and_read_once() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2031).special(10, 2031);
        g.link(1, 2).link(1, 10).link(2, 10);
        // Named twice by the same season, too.
        g.sequels.entry(2).or_default().push(10);
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true), (2, true)]);
        assert_eq!(extras(&c), vec![10]);
        assert_eq!(g.reads, vec![1, 2, 10]);
    }

    #[test]
    fn only_the_first_neighbours_of_a_read_are_considered() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030);
        let n = u64::try_from(MAX_NEIGHBOURS).unwrap() + 8;
        // The last sequel named is the earliest, but past the limit.
        for id in 0..n {
            g.tv(100 + id, 12, 2100 - u16::try_from(id).unwrap())
                .link(1, 100 + id);
        }
        let c = g.chain(1);
        let last_kept = 100 + u64::try_from(MAX_NEIGHBOURS).unwrap() - 1;
        assert_eq!(path(&c), vec![(1, true), (last_kept, true)]);
        assert_eq!(c.extras.len(), MAX_NEIGHBOURS - 1);
    }

    #[test]
    fn within_a_year_the_seasons_order_the_sequels() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030)
            .tv(2, 12, 2031)
            .tv(3, 12, 2031)
            .tv(4, 12, 2031);
        g.when(2, Some(Season::Fall), Some(2031))
            .when(3, Some(Season::Winter), Some(2031))
            .when(4, Some(Season::Summer), Some(2031));
        g.link(1, 2).link(1, 3).link(1, 4);
        assert_eq!(path(&g.chain(1)), vec![(1, true), (3, true)]);
        // Going back, the latest: Fall before Summer.
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2030).tv(5, 12, 2031);
        g.when(1, Some(Season::Fall), Some(2030))
            .when(2, Some(Season::Summer), Some(2030));
        g.link(1, 5).link(2, 5);
        assert_eq!(path(&g.chain(5)), vec![(1, true), (5, true)]);
    }

    #[test]
    fn going_back_an_undated_prequel_comes_last() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2031).tv(3, 12, 2032);
        g.when(1, None, None);
        g.link(1, 3).link(2, 3);
        let c = g.chain(3);
        assert_eq!(path(&c), vec![(2, true), (3, true)]);
        assert_eq!(extras(&c), vec![1]);
    }

    #[test]
    fn a_bridge_found_ends_the_search_for_one() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2032).tv(3, 12, 2034);
        g.work(
            10,
            MediaFormat::Movie,
            ReleaseStatus::Finished,
            Some(1),
            2031,
        )
        .special(11, 2033);
        // Both lead to a season; the earlier one is the bridge, and the
        // other is not read.
        g.link(1, 10).link(1, 11).link(10, 2).link(11, 3);
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true), (10, false), (2, true)]);
        assert_eq!(extras(&c), vec![11]);
        assert_eq!(g.reads, vec![1, 10, 2]);
    }

    #[test]
    fn a_bridge_named_both_ways_is_read_once() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2032);
        g.work(
            10,
            MediaFormat::Movie,
            ReleaseStatus::Finished,
            Some(1),
            2031,
        );
        g.link(1, 10).link(10, 2);
        // Season 2 also names the film as its sequel.
        g.sequels.entry(2).or_default().push(10);
        let c = g.chain(2);
        assert_eq!(path(&c), vec![(1, true), (10, false), (2, true)]);
        assert_eq!(g.reads, vec![2, 10, 1]);
    }

    #[test]
    fn short_tv_seasons_count() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).work(
            2,
            MediaFormat::TvShort,
            ReleaseStatus::Finished,
            Some(24),
            2031,
        );
        g.link(1, 2);
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true), (2, true)]);
        assert_eq!(c.map_absolute(13), Some((RemoteId(2), 1)));
    }

    #[test]
    fn adult_works_are_left_out_unless_allowed() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030)
            .tv(2, 12, 2031)
            .tv(3, 12, 2032)
            .special(10, 2031);
        g.link(1, 2).link(2, 3).link(1, 10);
        g.works.get_mut(&2).unwrap().adult = Some(true);
        g.works.get_mut(&10).unwrap().adult = None;
        let c = g.chain(1);
        // Season 2 and the special, whose flag is unknown, are not shown,
        // and the walk ends there, cut.
        assert_eq!(path(&c), vec![(1, true)]);
        assert_eq!(extras(&c), Vec::<u64>::new());
        assert!(c.cut_after && !c.cut_before);
        // Going back from season 3, earlier seasons are unknown.
        let c = g.chain(3);
        assert_eq!(path(&c), vec![(3, true)]);
        assert!(c.cut_before);
        assert_eq!(c.map_absolute(1), None);
        // An adult start is not there.
        assert_eq!(
            build(RemoteId(2), AdultContent::Exclude, |id| g.node(id.0)),
            Err(Error::NotFound)
        );
        // Allowed, all of it is.
        let c = build(RemoteId(1), AdultContent::Include, |id| g.node(id.0)).unwrap();
        assert_eq!(path(&c), vec![(1, true), (2, true), (3, true)]);
        assert_eq!(extras(&c), vec![10]);
        assert!(!c.cut_after);
    }

    #[test]
    fn an_adult_work_beside_a_season_does_not_cut() {
        let mut g = Graph::default();
        g.tv(1, 12, 2030).tv(2, 12, 2031).special(10, 2031);
        g.link(1, 2).link(1, 10);
        g.works.get_mut(&10).unwrap().adult = Some(true);
        let c = g.chain(1);
        assert_eq!(path(&c), vec![(1, true), (2, true)]);
        assert_eq!(extras(&c), Vec::<u64>::new());
        assert!(!c.cut_after);
    }
}
