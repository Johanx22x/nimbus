// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What watching an episode sends to the tracker (ADR 0024).
//!
//! Two steps, both pure:
//!
//! 1. **Which entry an episode is** ([`Placement::entry_of`]). A local
//!    anime work is linked to one tracker entry, but its files may number
//!    episodes from the show's first season on (`Title - 27`). An episode
//!    within the linked entry's known count is that entry's. One past it
//!    is mapped through the season chain by the rules of
//!    [`crate::absolute`] (ADR 0023), and goes to the entry it lands in
//!    when that is the linked entry or a later season; otherwise it stays
//!    the linked entry's, and the update is clamped to its count. Without
//!    a chain (offline, or not read yet) it goes nowhere: it may be a
//!    sequel's, and clamped onto the linked entry it would complete it. A file
//!    that names a season is only taken when that season is the work's
//!    own, the one every episode of the work that names a season names:
//!    a release's season numbers need not be the tracker's, so a work
//!    mixing seasons maps none of its season-named files.
//! 2. **What to send for that entry** ([`update`]): the highest watched
//!    episode, as for manga (Q4: never lower), clamped to the entry's
//!    known count, and only when it is above what the tracker last
//!    confirmed. Status follows the progress where that is a fact:
//!    a planned entry becomes current, and one whose count is reached is
//!    completed. A work on no list syncs nothing (ADR 0020); a completed
//!    or dropped entry is never touched. A rewatch the user kept
//!    (`rewatch_from`, settled on the conflicts screen) counts the
//!    episode just watched, not the highest ever watched. A repeating
//!    entry keeps its status, and hears of an episode only when nothing
//!    higher was watched here before: an earlier watch through cannot be
//!    told from the repeat, and the conflicts screen settles it, as it
//!    does when the tracker goes below this device.
//!
//! Pending updates coalesce in the outbox: one per entry, the larger
//! count kept.

use crate::absolute;
use crate::outbox::ProgressUpdate;
use crate::tracker::ListStatus;

/// Where the episodes of one local work go on the tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement<'a, Id> {
    /// The entry the work is linked to.
    pub linked: Id,
    /// The linked entry's episodes, if known.
    pub linked_total: Option<u32>,
    /// The work's own season: the one every episode of it that names a
    /// season names, if they agree.
    pub own_season: Option<u32>,
    /// The seasons of the show, first first, with their final counts
    /// (`SeasonChain::seasons`), when the chain is known and not cut
    /// before its first. A chain the linked entry is not a season of
    /// maps nothing.
    pub seasons: Option<&'a [(Id, Option<u32>)]>,
}

impl<Id: Clone + PartialEq> Placement<'_, Id> {
    /// The entry episode `episode` of the work is, and its number there;
    /// `None` when it cannot be told: episode 0, a season that is not
    /// the work's own, or a number past the linked entry's known count
    /// with no season chain to place it. See the [module](self).
    #[must_use]
    pub fn entry_of(&self, season: Option<u32>, episode: u32) -> Option<(Id, u32)> {
        if episode == 0 || season.is_some_and(|s| Some(s) != self.own_season) {
            return None;
        }
        let past_linked = self.linked_total.is_some_and(|t| t > 0 && episode > t);
        if !past_linked {
            return Some((self.linked.clone(), episode));
        }
        // Past the linked entry's count, whose it is waits for a chain:
        // clamped onto the linked entry, it could complete it.
        let seasons = self.seasons?;
        if let Some((id, within)) = absolute::map_absolute(seasons.iter().cloned(), episode)
            && self.is_linked_or_later(seasons, &id)
        {
            return Some((id, within));
        }
        Some((self.linked.clone(), episode))
    }

    /// Whether `id` is the linked entry or a season after it.
    fn is_linked_or_later(&self, seasons: &[(Id, Option<u32>)], id: &Id) -> bool {
        let at = |which: &Id| seasons.iter().position(|(s, _)| s == which);
        matches!((at(&self.linked), at(id)), (Some(l), Some(i)) if i >= l)
    }
}

/// What is known of a tracker entry an episode goes to: what the tracker
/// last confirmed, not what is queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryState {
    /// Its list status; `None` when it is on no list.
    pub status: Option<ListStatus>,
    /// Its progress, if known.
    pub progress: Option<u32>,
    /// Its episodes, if known.
    pub total: Option<u32>,
    /// The user kept a reset on the tracker below this device's
    /// progress (`rewatch_from`): progress follows the episode watched.
    pub rewatch: bool,
}

/// The update watching episode `this` of an entry calls for, with
/// `highest` the highest episode of it watched here (that one included or
/// not). `None` when nothing is to be sent. See the [module](self).
#[must_use]
pub fn update(entry: &EntryState, highest: u32, this: u32) -> Option<ProgressUpdate> {
    let status = entry.status?;
    if matches!(status, ListStatus::Completed | ListStatus::Dropped) {
        return None;
    }
    let watched = if entry.rewatch {
        this
    } else if status == ListStatus::Repeating && highest > this {
        return None;
    } else {
        highest.max(this)
    };
    let total = entry.total.filter(|t| *t > 0);
    let count = total.map_or(watched, |t| watched.min(t));
    if count == 0 || entry.progress.is_some_and(|p| p >= count) {
        return None;
    }
    let finished = total.is_some_and(|t| count >= t);
    let status = match status {
        ListStatus::Repeating => None,
        _ if finished => Some(ListStatus::Completed),
        ListStatus::Planning => Some(ListStatus::Current),
        _ => None,
    };
    Some(ProgressUpdate {
        chapters: count,
        volumes: None,
        status,
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use ListStatus::{Completed, Current, Dropped, Paused, Planning, Repeating};

    fn entry(status: Option<ListStatus>, progress: Option<u32>, total: Option<u32>) -> EntryState {
        EntryState {
            status,
            progress,
            total,
            rewatch: false,
        }
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "compared with what `update` returns"
    )]
    fn sent(chapters: u32, status: Option<ListStatus>) -> Option<ProgressUpdate> {
        Some(ProgressUpdate {
            chapters,
            volumes: None,
            status,
        })
    }

    #[test]
    fn the_highest_watched_is_sent_when_it_is_above_the_tracker() {
        let e = entry(Some(Current), Some(2), Some(12));
        assert_eq!(update(&e, 5, 5), sent(5, None), "watching ahead");
        assert_eq!(update(&e, 5, 3), sent(5, None), "the highest, not this one");
        assert_eq!(
            update(&e, 1, 3),
            sent(3, None),
            "this one counts as watched"
        );
        assert_eq!(update(&e, 2, 2), None, "the tracker has it");
        assert_eq!(update(&e, 2, 1), None, "never lower");
        let unknown = entry(Some(Current), None, Some(12));
        assert_eq!(update(&unknown, 1, 1), sent(1, None));
    }

    #[test]
    fn the_count_is_held_to_the_known_total_and_completes_it() {
        let e = entry(Some(Current), Some(10), Some(12));
        assert_eq!(update(&e, 11, 11), sent(11, None));
        assert_eq!(update(&e, 12, 12), sent(12, Some(Completed)));
        assert_eq!(update(&e, 30, 30), sent(12, Some(Completed)), "clamped");
        let done = entry(Some(Current), Some(12), Some(12));
        assert_eq!(update(&done, 30, 30), None, "nothing past the total");
        // Unknown, or zero taken as unknown: sent as watched, never
        // completed.
        for total in [None, Some(0)] {
            let open = entry(Some(Current), Some(10), total);
            assert_eq!(update(&open, 30, 30), sent(30, None));
        }
    }

    #[test]
    fn a_planned_entry_starts_and_may_finish_at_once() {
        let e = entry(Some(Planning), Some(0), Some(12));
        assert_eq!(update(&e, 1, 1), sent(1, Some(Current)));
        let film = entry(Some(Planning), None, Some(1));
        assert_eq!(update(&film, 1, 1), sent(1, Some(Completed)));
        let paused = entry(Some(Paused), Some(3), Some(12));
        assert_eq!(update(&paused, 4, 4), sent(4, None), "paused stays paused");
        assert_eq!(update(&paused, 12, 12), sent(12, Some(Completed)));
    }

    #[test]
    fn some_lists_are_never_touched() {
        for status in [None, Some(Completed), Some(Dropped)] {
            let e = entry(status, Some(0), Some(12));
            assert_eq!(update(&e, 5, 5), None, "{status:?}");
        }
    }

    #[test]
    fn a_kept_rewatch_counts_the_episode_just_watched_and_a_repeat_waits() {
        let repeat = entry(Some(Repeating), Some(2), Some(12));
        assert_eq!(update(&repeat, 3, 3), sent(3, None));
        assert_eq!(update(&repeat, 2, 3), sent(3, None));
        assert_eq!(update(&repeat, 12, 3), None, "an earlier watch through");
        assert_eq!(update(&repeat, 2, 2), None);
        assert_eq!(update(&repeat, 12, 12), sent(12, None), "keeps its status");
        let kept_repeat = EntryState {
            rewatch: true,
            ..repeat
        };
        assert_eq!(update(&kept_repeat, 12, 3), sent(3, None));
        let kept = EntryState {
            rewatch: true,
            ..entry(Some(Current), Some(1), Some(12))
        };
        assert_eq!(update(&kept, 12, 4), sent(4, None));
        assert_eq!(update(&kept, 12, 1), None);
        assert_eq!(update(&kept, 12, 12), sent(12, Some(Completed)));
    }

    #[test]
    fn episode_zero_sends_nothing() {
        let e = entry(Some(Planning), None, None);
        assert_eq!(update(&e, 0, 0), None);
    }

    fn placement(
        linked: u32,
        total: Option<u32>,
        seasons: Option<&[(u32, Option<u32>)]>,
    ) -> Placement<'_, u32> {
        Placement {
            linked,
            linked_total: total,
            own_season: Some(1),
            seasons,
        }
    }

    #[test]
    fn an_episode_within_the_linked_entry_is_its_own() {
        let p = placement(10, Some(12), None);
        assert_eq!(p.entry_of(None, 1), Some((10, 1)));
        assert_eq!(p.entry_of(None, 12), Some((10, 12)));
        assert_eq!(p.entry_of(Some(1), 5), Some((10, 5)), "its own season");
        assert_eq!(p.entry_of(None, 0), None);
    }

    #[test]
    fn a_number_past_the_linked_entry_goes_to_the_sequel_it_maps_to() {
        let chain = [(10, Some(12)), (20, Some(12)), (30, None)];
        let p = placement(10, Some(12), Some(&chain));
        assert_eq!(p.entry_of(None, 13), Some((20, 1)));
        assert_eq!(p.entry_of(None, 24), Some((20, 12)));
        assert_eq!(p.entry_of(None, 27), Some((30, 3)), "the airing one");
        // Linked to the second season, numbered from the first.
        let p = placement(20, Some(12), Some(&chain));
        assert_eq!(p.entry_of(None, 15), Some((20, 3)));
        assert_eq!(p.entry_of(None, 25), Some((30, 1)));
    }

    #[test]
    fn a_number_that_maps_nowhere_or_backwards_stays_the_linked_entrys() {
        let chain = [(10, Some(24)), (20, Some(12))];
        // 13 of a 12-episode second season maps into the first: never.
        let p = placement(20, Some(12), Some(&chain));
        assert_eq!(p.entry_of(None, 13), Some((20, 13)));
        // Past the last season, or without a chain.
        let p = placement(20, Some(12), Some(&chain));
        assert_eq!(p.entry_of(None, 40), Some((20, 40)));
        // A linked entry that is not one of the seasons.
        let p = placement(99, Some(1), Some(&chain));
        assert_eq!(p.entry_of(None, 2), Some((99, 2)));
        // An unknown count maps nothing: the number is the entry's; a
        // count of 0 is unknown.
        let p = placement(10, None, Some(&chain));
        assert_eq!(p.entry_of(None, 30), Some((10, 30)));
        let p = placement(10, Some(0), Some(&chain));
        assert_eq!(p.entry_of(None, 30), Some((10, 30)));
    }

    #[test]
    fn a_number_past_the_linked_entry_waits_for_a_chain() {
        // Offline, or the chain not read yet: whose 30 is cannot be told,
        // and clamping it onto the linked entry would complete it.
        let p = placement(10, Some(24), None);
        assert_eq!(p.entry_of(None, 30), None);
        assert_eq!(p.entry_of(None, 25), None);
        assert_eq!(p.entry_of(None, 24), Some((10, 24)), "its last is its own");
    }

    #[test]
    fn the_last_episode_of_the_linked_entry_is_its_own_whatever_the_chain_says() {
        // The lists give 12, the chain's count is 11: 12 is still the
        // linked entry's, only 13 is past it.
        let chain = [(10, Some(11)), (20, Some(12))];
        let p = placement(10, Some(12), Some(&chain));
        assert_eq!(p.entry_of(None, 12), Some((10, 12)));
        assert_eq!(p.entry_of(None, 13), Some((20, 2)));
    }

    #[test]
    fn a_season_that_is_not_the_works_own_is_not_told() {
        let chain = [(10, Some(12)), (20, Some(12))];
        let p = placement(10, Some(12), Some(&chain));
        assert_eq!(p.entry_of(Some(2), 3), None);
        assert_eq!(p.entry_of(Some(0), 3), None, "specials");
        let mixed = Placement {
            own_season: None,
            ..p
        };
        assert_eq!(mixed.entry_of(Some(1), 3), None);
        assert_eq!(mixed.entry_of(None, 3), Some((10, 3)));
    }

    fn any_status() -> impl Strategy<Value = Option<ListStatus>> {
        proptest::option::of(proptest::sample::select(vec![
            Current, Planning, Completed, Dropped, Paused, Repeating,
        ]))
    }

    proptest! {
        /// Whatever is watched, the update never lowers what the tracker
        /// confirmed, never passes the known total, and completes only
        /// what it fills.
        #[test]
        fn an_update_never_lowers_nor_overflows(
            status in any_status(),
            progress in proptest::option::of(0u32..30),
            total in proptest::option::of(0u32..30),
            rewatch in any::<bool>(),
            highest in 0u32..40,
            this in 0u32..40,
        ) {
            let e = EntryState { status, progress, total, rewatch };
            if let Some(u) = update(&e, highest, this) {
                prop_assert!(u.chapters >= 1);
                prop_assert!(progress.is_none_or(|p| u.chapters > p));
                prop_assert!(u.chapters <= highest.max(this));
                if let Some(t) = total.filter(|t| *t > 0) {
                    prop_assert!(u.chapters <= t);
                }
                prop_assert!(matches!(status, Some(Current | Planning | Paused | Repeating)));
                if u.status == Some(Completed) {
                    prop_assert_eq!(Some(u.chapters), total);
                }
                prop_assert_eq!(u.volumes, None);
            }
        }
    }
}
