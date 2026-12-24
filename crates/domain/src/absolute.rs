// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Absolute episode numbers across the seasons of a show.
//!
//! A tracker keeps one entry per season, while a release may number its
//! episodes from the first season on: `Title - 27` is episode 3 of the
//! second season when the first has 24. The seasons are given in order,
//! each with its id and its episode count, `None` when the count is not
//! known yet (a season still airing, or one the tracker has no count
//! for).
//!
//! The rules, the same in both directions:
//!
//! - Episodes count from 1; episode 0 maps to nothing.
//! - A season with a known count takes that many numbers; a count of 0
//!   is taken as unknown.
//! - A season with an unknown count takes every number from its first
//!   on, and nothing after it maps: the numbers of later seasons cannot
//!   be told.
//! - A number past the last season maps to nothing.

/// Where absolute episode `absolute` falls: the season's id and the
/// episode within it, by the rules of the [module](self). `None` when it
/// cannot be told.
#[must_use]
pub fn map_absolute<Id>(
    seasons: impl IntoIterator<Item = (Id, Option<u32>)>,
    absolute: u32,
) -> Option<(Id, u32)> {
    if absolute == 0 {
        return None;
    }
    let mut before: u32 = 0;
    for (id, count) in seasons {
        // `before < absolute` holds here, so the subtraction cannot wrap.
        let within = absolute - before;
        match count.filter(|n| *n > 0) {
            Some(n) if within <= n => return Some((id, within)),
            Some(n) => before = before.checked_add(n)?,
            None => return Some((id, within)),
        }
    }
    None
}

/// The absolute number of `episode` of the season `id`: the inverse of
/// [`map_absolute`]. `None` when the season is not among `seasons`, an
/// earlier season's count is unknown, or `episode` is 0 or past the
/// season's known count.
#[must_use]
pub fn to_absolute<Id: PartialEq>(
    seasons: impl IntoIterator<Item = (Id, Option<u32>)>,
    id: &Id,
    episode: u32,
) -> Option<u32> {
    if episode == 0 {
        return None;
    }
    let mut before: u32 = 0;
    for (season, count) in seasons {
        let count = count.filter(|n| *n > 0);
        if season == *id {
            if count.is_some_and(|n| episode > n) {
                return None;
            }
            return before.checked_add(episode);
        }
        before = before.checked_add(count?)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn seasons(counts: &[Option<u32>]) -> Vec<(usize, Option<u32>)> {
        counts.iter().copied().enumerate().collect()
    }

    #[test]
    fn a_number_past_the_first_season_falls_in_the_second() {
        let s = seasons(&[Some(24), Some(12)]);
        assert_eq!(map_absolute(s.clone(), 1), Some((0, 1)));
        assert_eq!(map_absolute(s.clone(), 24), Some((0, 24)));
        assert_eq!(map_absolute(s.clone(), 25), Some((1, 1)));
        assert_eq!(map_absolute(s.clone(), 27), Some((1, 3)));
        assert_eq!(map_absolute(s.clone(), 36), Some((1, 12)));
        assert_eq!(map_absolute(s, 37), None);
    }

    #[test]
    fn episode_zero_maps_to_nothing() {
        assert_eq!(map_absolute(seasons(&[Some(12)]), 0), None);
        assert_eq!(to_absolute(seasons(&[Some(12)]), &0, 0), None);
    }

    #[test]
    fn an_unknown_count_takes_every_later_number_and_hides_later_seasons() {
        let s = seasons(&[Some(12), None, Some(10)]);
        assert_eq!(map_absolute(s.clone(), 13), Some((1, 1)));
        assert_eq!(map_absolute(s.clone(), 500), Some((1, 488)));
        // Season 2's numbers are known, season 3's are not.
        assert_eq!(to_absolute(s.clone(), &1, 4), Some(16));
        assert_eq!(to_absolute(s, &2, 1), None);
    }

    #[test]
    fn a_zero_count_is_unknown() {
        let s = seasons(&[Some(12), Some(0), Some(10)]);
        assert_eq!(map_absolute(s.clone(), 30), Some((1, 18)));
        assert_eq!(to_absolute(s, &2, 1), None);
    }

    #[test]
    fn an_airing_last_season_takes_the_numbers_after_the_last_known_one() {
        let s = seasons(&[Some(24), None]);
        assert_eq!(map_absolute(s.clone(), 27), Some((1, 3)));
        assert_eq!(to_absolute(s, &1, 3), Some(27));
    }

    #[test]
    fn no_seasons_map_nothing() {
        assert_eq!(map_absolute(Vec::<(usize, Option<u32>)>::new(), 1), None);
        assert_eq!(to_absolute(Vec::<(usize, Option<u32>)>::new(), &0, 1), None);
    }

    #[test]
    fn to_absolute_refuses_an_episode_past_the_season() {
        let s = seasons(&[Some(24), Some(12)]);
        assert_eq!(to_absolute(s.clone(), &1, 12), Some(36));
        assert_eq!(to_absolute(s.clone(), &1, 13), None);
        assert_eq!(to_absolute(s, &9, 1), None);
    }

    #[test]
    fn counts_that_overflow_map_nothing_past_them() {
        let s = seasons(&[Some(u32::MAX), Some(u32::MAX), Some(1)]);
        assert_eq!(map_absolute(s.clone(), u32::MAX), Some((0, u32::MAX)));
        assert_eq!(to_absolute(s, &1, 1), None);
    }

    proptest! {
        #[test]
        fn mapping_and_back_is_the_identity(
            counts in proptest::collection::vec(proptest::option::of(0u32..40), 0..8),
            absolute in 1u32..400,
        ) {
            let s = seasons(&counts);
            if let Some((id, episode)) = map_absolute(s.clone(), absolute) {
                prop_assert!(episode >= 1);
                prop_assert_eq!(to_absolute(s, &id, episode), Some(absolute));
            }
        }

        #[test]
        fn every_known_episode_maps_back_to_itself(
            counts in proptest::collection::vec(proptest::option::of(0u32..40), 1..8),
            pick in 0usize..8,
            episode in 1u32..60,
        ) {
            let s = seasons(&counts);
            let id = pick % counts.len();
            if let Some(absolute) = to_absolute(s.clone(), &id, episode) {
                prop_assert_eq!(map_absolute(s, absolute), Some((id, episode)));
            }
        }
    }
}
