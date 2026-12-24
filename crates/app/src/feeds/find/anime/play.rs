// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One-click "Play episode N" (ADR 0030): the release to stream picked
//! from a search, without asking, or the reason the list must open.
//!
//! [`pick_for_play`] takes the releases [`super::run`] found, the
//! episode wanted and the user's [`PlayPrefs`], and gives a [`Pick`] only
//! when nothing about it is in doubt. Every filter must pass:
//!
//! 1. the release covers the wanted episode of the page's entry;
//! 2. its title is a strong match ([`Strength::Strong`]);
//! 3. its episodes are an exact match ([`Confidence::Exact`]): never
//!    likely, never ambiguous;
//! 4. it is regular episodes, unless the page's entry is itself an
//!    extra (a film, an OVA), when it must be that entry's;
//! 5. its name does not end in a container M3 does not play (those the
//!    file selection lists as not playable);
//! 6. it has at least [`PlayPrefs::min_seeders`] seeders;
//! 7. when the user lists subtitle languages, it says one of them
//!    (as subtitles, or with no role, which in anime names is nearly
//!    always the subtitles); a name that says no language at all (no
//!    subtitle, audio or role-less language, nor "multi", "dual" or
//!    "raw") counts as English subtitles, since by scene convention
//!    those are rarely tagged. It ranks at English's place in the list,
//!    so a release that says a language listed earlier still wins, and
//!    one that says only other languages stays out.
//!
//! Among those that pass, the best by, in order: the earliest subtitle
//! language of the user's list ([`Lang::satisfies`]: plain `ES` takes any
//! Spanish, `ES Latino` only Latino); the resolution nearest the
//! preferred one (the higher on a tie, an unknown one last); the group
//! the user played last for this work; more seeders; a single episode
//! before a batch (of which only the episode's file, its companions and
//! the fonts are fetched: [`crate::services::selection::anime::AnimeChoice::play`]);
//! then the title, the feed and the order found, so the same results
//! always give the same pick.
//!
//! When none passes, [`PlayChoice::NeedsChoice`] says the furthest any
//! release got, for the list's heading; with
//! [`PlayPrefs::always_choose`] the list always opens. Pure.

use domain::episode::EpisodeNumber;
use parser::{
    anime::{Kind, Resolution},
    episode_match::{Confidence, Coverage, EntryKind},
    languages::{Lang, Variant},
    matching::Strength,
    release::Language,
};

use super::{AnimeFound, AnimeResults, Tag};
use crate::services::{anime::Episodes, selection::anime::OTHER_VIDEOS};

/// Fewest seeders a release picked on its own has, by default.
pub const DEFAULT_MIN_SEEDERS: u32 = 5;

/// How Play picks a release: Settings → Player. The default lists
/// English subtitles; [`PlayPrefs::for_ui_language`] follows the UI
/// language instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayPrefs {
    /// Subtitle languages, most wanted first; empty for no preference.
    pub subtitles: Vec<Lang>,
    /// The resolution preferred.
    pub quality: Resolution,
    /// Fewest seeders a release picked on its own has.
    pub min_seeders: u32,
    /// "Always let me choose": never pick on its own.
    pub always_choose: bool,
}

impl Default for PlayPrefs {
    fn default() -> Self {
        Self {
            subtitles: vec![Lang::plain(Language::English)],
            quality: Resolution::P1080,
            min_seeders: DEFAULT_MIN_SEEDERS,
            always_choose: false,
        }
    }
}

impl PlayPrefs {
    /// The defaults for a user whose UI is in `language`, a language tag
    /// such as [`crate::i18n::I18n::language`] gives (`es`, `en`): in
    /// Spanish, subtitles in Latin American Spanish, then any Spanish,
    /// then English; in any other language, English. The rest as
    /// [`PlayPrefs::default`].
    #[must_use]
    pub fn for_ui_language(language: &str) -> Self {
        let primary = language.split(['-', '_']).next().unwrap_or_default();
        let mut prefs = Self::default();
        if primary.eq_ignore_ascii_case("es") {
            prefs.subtitles = vec![
                Lang::with(Language::Spanish, Variant::Latino),
                Lang::plain(Language::Spanish),
                Lang::plain(Language::English),
            ];
        }
        prefs
    }
}

/// Why the list opens instead, worst first: the furthest any release
/// got through the filters of the [module](self).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NeedsChoice {
    /// The user asked to always choose.
    AlwaysChoose,
    /// No release covers the episode.
    NoRelease,
    /// The title matches only weakly.
    WeakTitle,
    /// The episode match is not exact.
    NotExact,
    /// A special, OVA, film or other extra for a series, or the other
    /// way round.
    NotRegular,
    /// Its container is not played.
    NotPlayable,
    /// Too few seeders.
    FewSeeders,
    /// None of the user's subtitle languages.
    NoLanguage,
}

/// A release picked to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pick {
    /// Its index into [`AnimeResults::found`].
    pub index: usize,
    /// It holds more episodes than the wanted one: only that file and
    /// what goes with it are fetched.
    pub batch: bool,
    /// The user's subtitle language it matched, if the user lists any.
    pub subtitles: Option<Lang>,
}

/// What Play does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayChoice {
    /// Plays this release at once.
    Pick(Pick),
    /// Opens the release list, saying why.
    NeedsChoice(NeedsChoice),
}

/// Picks the release of `results` to play episode `episode` of the page's
/// entry `on`, by `prefs` and the group `last_group` the user played last
/// for this work, as the [module](self) says.
#[must_use]
pub fn pick_for_play(
    results: &AnimeResults,
    on: &Episodes,
    episode: EpisodeNumber,
    prefs: &PlayPrefs,
    last_group: Option<&str>,
) -> PlayChoice {
    if prefs.always_choose {
        return PlayChoice::NeedsChoice(NeedsChoice::AlwaysChoose);
    }
    let mut furthest = NeedsChoice::NoRelease;
    let mut best: Option<(Rank<'_>, Pick)> = None;
    for (index, found) in results.found.iter().enumerate() {
        let Some(batch) = covers(found, on, episode) else {
            continue;
        };
        match check(found, on, prefs) {
            Err(reason) => furthest = furthest.max(reason),
            Ok(language) => {
                let rank = rank(found, index, language, batch, prefs, last_group);
                let pick = Pick {
                    index,
                    batch,
                    subtitles: language.map(|i| prefs.subtitles[i]),
                };
                if best.as_ref().is_none_or(|(b, _)| rank < *b) {
                    best = Some((rank, pick));
                }
            }
        }
    }
    best.map_or(PlayChoice::NeedsChoice(furthest), |(_, p)| {
        PlayChoice::Pick(p)
    })
}

/// Whether `found` covers episode `episode` of the page's entry, by any
/// of its readings, and if so whether it holds more than that episode.
fn covers(found: &AnimeFound, on: &Episodes, episode: EpisodeNumber) -> Option<bool> {
    let target = on.target.id;
    found.episodes.readings().iter().find_map(|r| match r {
        Coverage::Episodes(spans) => {
            let holds = spans
                .iter()
                .any(|s| s.entry == target && s.episodes.contains(episode));
            let single = matches!(spans.as_slice(), [s] if s.episodes.is_single());
            holds.then_some(!single)
        }
        Coverage::Extra(e) => {
            let holds = e.entry == target && e.episodes.is_none_or(|r| r.contains(episode));
            holds.then(|| e.episodes.is_some_and(|r| !r.is_single()))
        }
    })
}

/// Filters 2 to 7 of the [module](self); on success, the position of the
/// user's subtitle language it matched, if the user lists any.
fn check(
    found: &AnimeFound,
    on: &Episodes,
    prefs: &PlayPrefs,
) -> Result<Option<usize>, NeedsChoice> {
    if found.strength != Strength::Strong {
        return Err(NeedsChoice::WeakTitle);
    }
    if found.episodes.confidence() != Confidence::Exact {
        return Err(NeedsChoice::NotExact);
    }
    let regular = matches!(found.name.kind, Kind::Regular | Kind::Ona);
    let series = on.target.kind == EntryKind::Series;
    let episodes = matches!(found.episodes.best(), Some(Coverage::Episodes(_)));
    if series != (regular && episodes) {
        return Err(NeedsChoice::NotRegular);
    }
    let title = found.release.item.title.trim_end().to_ascii_lowercase();
    let not_played = title
        .rsplit_once('.')
        .is_some_and(|(_, ext)| OTHER_VIDEOS.contains(&ext));
    if not_played {
        return Err(NeedsChoice::NotPlayable);
    }
    if found.release.item.seeders.unwrap_or(0) < prefs.min_seeders {
        return Err(NeedsChoice::FewSeeders);
    }
    if prefs.subtitles.is_empty() {
        return Ok(None);
    }
    language(found, &prefs.subtitles)
        .map(Some)
        .ok_or(NeedsChoice::NoLanguage)
}

/// The earliest of `wanted` that a subtitle language of `found`, or one
/// it gives no role, satisfies. A name that says nothing of languages at
/// all (no subtitle, audio or role-less language, nor "multi", "dual" or
/// "raw") counts as English subtitles: the scene seldom tags those.
fn language(found: &AnimeFound, wanted: &[Lang]) -> Option<usize> {
    let mut said: Vec<Lang> = Vec::new();
    let mut untagged = true;
    for t in &found.tags {
        match t {
            Tag::Subtitles(l) | Tag::Language(l) => said.push(*l),
            Tag::Resolution(_) | Tag::Codec(_) | Tag::BitDepth(_) | Tag::Source(_) => continue,
            Tag::Audio(_) | Tag::DualAudio | Tag::MultiAudio | Tag::MultiSubs | Tag::Raw => {}
        }
        untagged = false;
    }
    if untagged {
        said.push(Lang::plain(Language::English));
    }
    wanted
        .iter()
        .position(|w| said.iter().any(|l| l.satisfies(*w)))
}

/// What a release is ranked by, best smallest.
type Rank<'a> = (
    usize,
    u32,
    std::cmp::Reverse<u16>,
    bool,
    std::cmp::Reverse<u32>,
    bool,
    &'a str,
    &'a str,
    usize,
);

fn rank<'a>(
    found: &'a AnimeFound,
    index: usize,
    language: Option<usize>,
    batch: bool,
    prefs: &PlayPrefs,
    last_group: Option<&str>,
) -> Rank<'a> {
    let height = found.name.tags.resolution.map(Resolution::height);
    let distance = height.map_or(u32::MAX, |h| u32::from(h.abs_diff(prefs.quality.height())));
    let same_group = last_group.is_some() && found.name.group.as_deref() == last_group;
    (
        language.unwrap_or(0),
        distance,
        std::cmp::Reverse(height.unwrap_or(0)),
        !same_group,
        std::cmp::Reverse(found.release.item.seeders.unwrap_or(0)),
        batch,
        found.release.item.title.as_str(),
        found.feed.as_str(),
        index,
    )
}

#[cfg(test)]
mod tests;
