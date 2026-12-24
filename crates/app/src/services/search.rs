// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Search for the command palette: fuzzy ranking of library items by their
//! titles and synonyms, and [`SearchSource`], the seam for the tracker's
//! search. Pure: no I/O, no GPUI.
//!
//! The app uses [`super::tracker_search::TrackerSearch`], [`NoSearch`]
//! without a tracker; tests use [`FixedSearch`].

use std::sync::atomic::{AtomicUsize, Ordering};

use tracker::{ImageUrl, Media, MediaCard, TitleLanguage, sync::WorkKey as RemoteKey};

use super::{catalog::ReadTag, covers, library::Item, sync::normalise};

/// One work the tracker found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteHit {
    /// The work on the tracker.
    pub key: RemoteKey,
    /// Its display title.
    pub title: String,
    /// The year it started, if known.
    pub year: Option<u16>,
    /// Every title it has, so it can be titled again in another language
    /// ([`RemoteHit::retitle`]).
    pub titles: tracker::Title,
    /// The cover the tracker sent with it, if any: the address the
    /// app's cards use ([`covers::best`]), so the palette shares their
    /// downloaded and resized copy.
    pub cover: Option<ImageUrl>,
}

impl RemoteHit {
    /// A hit for `media`, titled in the default order.
    #[must_use]
    pub fn from_media(media: &Media) -> Self {
        Self::from_media_in(media, TitleLanguage::default())
    }

    /// A hit for `media`, titled in `language` first.
    #[must_use]
    pub fn from_media_in(media: &Media, language: TitleLanguage) -> Self {
        Self {
            key: RemoteKey {
                kind: media.kind,
                id: media.id,
            },
            title: media.title.preferred_in(language).unwrap_or("?").to_owned(),
            year: media.start_year,
            titles: media.title.clone(),
            cover: None,
        }
    }

    /// A hit for the work on `card`, titled in `language` first, with the
    /// card's cover.
    #[must_use]
    pub fn from_card_in(card: &MediaCard, language: TitleLanguage) -> Self {
        Self {
            cover: covers::best(&card.cover),
            ..Self::from_media_in(&card.media, language)
        }
    }

    /// Titles the hit in `language` first, as when the account's setting
    /// changed while it was shown. A hit with no titles keeps its own.
    pub fn retitle(&mut self, language: TitleLanguage) {
        if let Some(t) = self.titles.preferred_in(language) {
            t.clone_into(&mut self.title);
        }
    }
}

/// Where tracker search results come from.
///
/// A call may block on the network: the palette makes it off the UI
/// thread, after the typing has paused, and drops the answer if the
/// query changed meanwhile. An implementation must give up after a few
/// seconds (a request timeout) rather than wait forever: a call that
/// never returns holds a background thread for the rest of the session.
pub trait SearchSource: Send + Sync {
    /// Works matching `query`, best first.
    fn search(&self, query: &str) -> Vec<RemoteHit>;

    /// Runs `job`, a call to [`SearchSource::search`], where this source
    /// makes its blocking calls, so it never holds one of GPUI's shared
    /// threads. The default runs it at once, for sources that answer
    /// from memory.
    fn run(&self, job: super::catalog::Job) {
        job();
    }

    /// [`SearchSource::search`], with the [`ReadTag`] the hits were read
    /// under; `None` for a source whose answers do not depend on the
    /// session. The default is untagged.
    fn search_tagged(&self, query: &str) -> (Vec<RemoteHit>, Option<ReadTag>) {
        (self.search(query), None)
    }

    /// The tag a search made now would carry. Hits whose tag differs when
    /// they arrive were read for another session (a sign-out, or another
    /// account, came in between) and are dropped.
    fn tag(&self) -> Option<ReadTag> {
        None
    }
}

/// No tracker search: what the app uses without a tracker.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSearch;

impl SearchSource for NoSearch {
    fn search(&self, _: &str) -> Vec<RemoteHit> {
        Vec::new()
    }
}

/// A fixed catalogue searched by [`score`], counting its calls: for tests
/// and previews.
#[derive(Debug, Default)]
pub struct FixedSearch {
    catalogue: Vec<Media>,
    calls: AtomicUsize,
}

impl FixedSearch {
    /// A source over `catalogue`.
    #[must_use]
    pub fn new(catalogue: Vec<Media>) -> Self {
        Self {
            catalogue,
            calls: AtomicUsize::new(0),
        }
    }

    /// How many searches were made.
    #[must_use]
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl SearchSource for FixedSearch {
    fn search(&self, query: &str) -> Vec<RemoteHit> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let want = normalise(query);
        let mut hits: Vec<(u32, &Media)> = self
            .catalogue
            .iter()
            .filter_map(|m| {
                media_names(m)
                    .filter_map(|n| score(&want, &normalise(n)))
                    .max()
                    .map(|s| (s, m))
            })
            .collect();
        hits.sort_by_key(|h| std::cmp::Reverse(h.0));
        hits.into_iter()
            .map(|(_, m)| RemoteHit::from_media(m))
            .collect()
    }
}

fn media_names(m: &Media) -> impl Iterator<Item = &str> {
    let t = &m.title;
    [&t.english, &t.romaji, &t.native]
        .into_iter()
        .flatten()
        .chain(&m.synonyms)
        .map(String::as_str)
}

/// How well `name` matches `query`, both normalised; `None` when it does
/// not. Higher is better: the whole name, then a prefix, then the start
/// of a word, then anywhere inside, then the letters in order with a few
/// gaps, from the start of a word.
#[must_use]
pub fn score(query: &str, name: &str) -> Option<u32> {
    if query.is_empty() {
        return None;
    }
    let shorter = |base: u32| {
        let extra = u32::try_from(name.len().saturating_sub(query.len())).unwrap_or(u32::MAX);
        base.saturating_sub(extra.min(99))
    };
    if name == query {
        return Some(1000);
    }
    if name.starts_with(query) {
        return Some(shorter(900));
    }
    // At the start of any word: a match right after a space.
    if name
        .match_indices(query)
        .any(|(at, _)| name.as_bytes().get(at.wrapping_sub(1)) == Some(&b' '))
    {
        return Some(shorter(700));
    }
    if let Some(at) = name.find(query) {
        let at = u32::try_from(at).unwrap_or(u32::MAX);
        return Some(500u32.saturating_sub(at.min(99)));
    }
    gapped(query, name).map(|gaps| 300u32.saturating_sub(gaps))
}

/// The fewest letters skipped to find the letters of `query` (spaces
/// left out) in order in `name`, starting at the start of one of its
/// words; `None` when they are not there, or only spread so far apart
/// that they spell nothing: more skipped than matched. Without that
/// bound any long title holding the query's letters somewhere would
/// match ("blue lock" in a title with a b, then an l, … far apart).
fn gapped(query: &str, name: &str) -> Option<u32> {
    let want: Vec<char> = query.chars().filter(|c| *c != ' ').collect();
    let first = *want.first()?;
    let budget = u32::try_from(want.len()).unwrap_or(u32::MAX);
    let chars: Vec<char> = name.chars().collect();
    (0..chars.len())
        .filter(|at| chars[*at] == first && (*at == 0 || chars[at - 1] == ' '))
        .filter_map(|start| {
            let mut gaps = 0u32;
            let mut rest = chars[start + 1..].iter();
            for c in &want[1..] {
                loop {
                    let next = rest.next()?;
                    if next == c {
                        break;
                    }
                    gaps += 1;
                    if gaps > budget {
                        return None;
                    }
                }
            }
            Some(gaps)
        })
        .min()
}

/// The names an item is known by: its title, and the tracker's titles and
/// synonyms when it has an entry.
fn item_names(item: &Item) -> impl Iterator<Item = &str> {
    std::iter::once(item.title.as_str())
        .chain(item.entry.iter().flat_map(|e| media_names(&e.media)))
}

/// The library prepared for searching: every item with its names
/// normalised once, so a keystroke only compares strings.
#[derive(Debug, Clone, Default)]
pub struct LibraryIndex {
    items: Vec<Item>,
    names: Vec<Vec<String>>,
}

impl LibraryIndex {
    /// Indexes `items`.
    #[must_use]
    pub fn new(items: Vec<Item>) -> Self {
        let names = items
            .iter()
            .map(|i| {
                let mut n: Vec<String> = item_names(i).map(normalise).collect();
                n.sort();
                n.dedup();
                n
            })
            .collect();
        Self { items, names }
    }

    /// The items, in the order indices refer to.
    #[must_use]
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// The indices of the items matching `query`, best first; ties go to
    /// the most recent activity, then the title. An empty query matches
    /// nothing.
    #[must_use]
    pub fn rank(&self, query: &str) -> Vec<usize> {
        let want = normalise(query);
        let mut hits: Vec<(u32, usize)> = self
            .names
            .iter()
            .enumerate()
            .filter_map(|(ix, names)| {
                names
                    .iter()
                    .filter_map(|n| score(&want, n))
                    .max()
                    .map(|s| (s, ix))
            })
            .collect();
        let items = &self.items;
        hits.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| items[b.1].activity.cmp(&items[a.1].activity))
                .then_with(|| items[a.1].title.cmp(&items[b.1].title))
        });
        hits.into_iter().map(|(_, ix)| ix).collect()
    }
}

/// Whether a label matches `query`, for the palette's commands.
#[must_use]
pub fn matches(query: &str, label: &str) -> bool {
    score(&normalise(query), &normalise(label)).is_some()
}

#[cfg(test)]
mod tests {
    use tracker::{ListStatus, MediaKind as RKind, fake};

    use super::*;
    use crate::{
        nav::MediaKind,
        services::{
            library,
            model::{LocalSnapshot, RemoteSnapshot},
        },
    };

    fn items() -> Vec<Item> {
        let mut orchard = fake::entry(RKind::Anime, 3, "Garasu no Kaju-en", ListStatus::Current, 1);
        orchard.media.title.english = Some("Glass Orchard".into());
        orchard.media.synonyms = vec!["The Orchard of Glass".into()];
        let remote = RemoteSnapshot {
            entries: vec![
                fake::entry(RKind::Anime, 1, "Kite Season", ListStatus::Current, 3),
                fake::entry(RKind::Anime, 2, "Kitchen Tales", ListStatus::Planning, 0),
                fake::entry(RKind::Anime, 4, "Skies of Kites", ListStatus::Planning, 0),
                orchard,
                fake::entry(RKind::Anime, 5, "Quiet Station", ListStatus::Current, 3),
            ],
            ..RemoteSnapshot::default()
        };
        library::items(&LocalSnapshot::default(), &remote, MediaKind::Anime)
    }

    fn rank(items: &[Item], query: &str) -> Vec<String> {
        let index = LibraryIndex::new(items.to_vec());
        index
            .rank(query)
            .into_iter()
            .map(|ix| index.items()[ix].title.clone())
            .collect()
    }

    #[test]
    fn prefixes_beat_words_beat_letters_in_order() {
        let all = items();
        assert_eq!(
            rank(&all, "kit"),
            ["Kite Season", "Kitchen Tales", "Skies of Kites"]
        );
        // Letters in order, with gaps, from the start of a word: k-t-s,
        // closest together first.
        assert_eq!(rank(&all, "kts"), ["Skies of Kites", "Kite Season"]);
        assert_eq!(rank(&all, "zzz").len(), 0);
        assert_eq!(rank(&all, "").len(), 0);
    }

    #[test]
    fn letters_far_apart_in_a_long_title_do_not_match() {
        let name = normalise("The Bold Lullaby of an Endless Lonely Clockwork");
        assert_eq!(score("blue lock", &name), None, "scattered letters");
        assert_eq!(score("lue", &name), None, "not from the start of a word");
        // Typos and squashed words still find the title they spell.
        assert!(score("bluelock", "blue lock").is_some());
        assert!(score("kts", "kite season").is_some());
        assert!(score("blue lock", "blue lock").is_some());
    }

    #[test]
    fn synonyms_and_other_titles_match_with_the_shared_normalisation() {
        let all = items();
        assert_eq!(rank(&all, "ORCHARD of"), ["Glass Orchard"]);
        assert_eq!(rank(&all, "kaju-en"), ["Glass Orchard"]);
        assert_eq!(rank(&all, "quiet   station!"), ["Quiet Station"]);
    }

    #[test]
    fn the_fixed_search_ranks_its_catalogue_and_counts_calls() {
        let mut a = fake::entry(RKind::Manga, 7, "Ember Library", ListStatus::Current, 0).media;
        a.synonyms = vec!["Hoshi no Toshokan".into()];
        let b = fake::entry(RKind::Manga, 8, "Library of Embers", ListStatus::Current, 0).media;
        let source = FixedSearch::new(vec![b, a]);
        let hits = source.search("ember");
        assert_eq!(hits[0].title, "Ember Library");
        assert_eq!(hits.len(), 2);
        assert_eq!(source.search("toshokan")[0].title, "Ember Library");
        assert_eq!(source.calls(), 2);
        assert_eq!(NoSearch.search("ember"), []);
    }

    #[test]
    fn commands_match_by_label() {
        assert!(matches("sett", "Settings"));
        assert!(matches("sch", "Schedule"));
        assert!(!matches("lib", "Settings"));
    }
}
