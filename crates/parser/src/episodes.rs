// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Anime episode numbers, from what [`crate::anime`] parses to the
//! domain's types (M3 plan, PR 8).
//!
//! This is the one place where the parser's numbers become
//! [`domain::episode`] values: [`episode_number`], [`episode_range`],
//! [`seasons`] and [`file_numbers`]. The domain crate does not depend on
//! the parser, so the conversion lives here, on the side that knows both.
//!
//! The parser keeps a number as a whole part and thousandths; the domain
//! keeps it as thousandths in one `u32`. A number too large for that
//! converts to nothing, never to a wrapped value.

use domain::episode::{EpisodeNumber, EpisodeRange, Season};
use domain::library::Number as DomainNumber;

use crate::anime::{self, AnimeRelease};
use crate::manga::{Number, NumberRange};

/// The domain's episode number for a parsed number; `None` when it does
/// not fit in thousandths of a `u32`, or its fraction is not below one.
#[must_use]
pub fn episode_number(n: Number) -> Option<EpisodeNumber> {
    if n.thousandths >= 1000 {
        return None;
    }
    let thousandths = n
        .whole
        .checked_mul(1000)?
        .checked_add(u32::from(n.thousandths))?;
    Some(EpisodeNumber::new(DomainNumber::from_thousandths(
        thousandths,
    )))
}

/// The domain's episode range for a parsed range; `None` when either end
/// does not convert or the range is reversed.
#[must_use]
pub fn episode_range(range: NumberRange) -> Option<EpisodeRange> {
    EpisodeRange::new(episode_number(range.start)?, episode_number(range.end)?)
}

/// The first and last season of a parsed season or season range; `None`
/// when the range is reversed.
#[must_use]
pub fn seasons(season: anime::Season) -> Option<(Season, Season)> {
    (season.start <= season.end).then(|| (Season::new(season.start), Season::new(season.end)))
}

/// The season and episodes a release name gives, as a library or
/// download file row keeps them: the first season of a range, and the
/// episode range. Either is `None` when the name has none or it does
/// not convert.
#[must_use]
pub fn file_numbers(release: &AnimeRelease) -> (Option<Season>, Option<EpisodeRange>) {
    let season = release.season.and_then(seasons).map(|(first, _)| first);
    let episodes = release.episodes.and_then(|p| episode_range(p.range));
    (season, episodes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manga::Confidence;

    fn n(whole: u32, thousandths: u16) -> Number {
        Number { whole, thousandths }
    }

    #[test]
    fn numbers_convert_to_thousandths() {
        assert_eq!(
            episode_number(n(12, 500)).map(|e| e.number().thousandths()),
            Some(12_500)
        );
        assert_eq!(
            episode_number(n(0, 0)).map(|e| e.number().thousandths()),
            Some(0)
        );
        assert_eq!(episode_number(n(12, 1000)), None);
        assert_eq!(episode_number(n(u32::MAX, 0)), None);
        // The largest whole number that fits, and one past it.
        assert!(episode_number(n(u32::MAX / 1000, 0)).is_some());
        assert_eq!(episode_number(n(u32::MAX / 1000, 999)), None);
        assert!(episode_number(n(u32::MAX / 1000 - 1, 999)).is_some());
    }

    #[test]
    fn ranges_keep_their_order() {
        let r = episode_range(NumberRange {
            start: n(1, 0),
            end: n(12, 0),
        })
        .expect("in order");
        assert_eq!(r.to_string(), "1-12");
        assert_eq!(
            episode_range(NumberRange {
                start: n(3, 0),
                end: n(2, 0),
            }),
            None
        );
    }

    #[test]
    fn season_ranges_convert() {
        let s = |start, end| anime::Season {
            start,
            end,
            confidence: Confidence::High,
        };
        assert_eq!(seasons(s(2, 2)), Some((Season::new(2), Season::new(2))));
        assert_eq!(seasons(s(1, 3)), Some((Season::new(1), Season::new(3))));
        assert_eq!(seasons(s(3, 1)), None);
    }

    #[test]
    fn file_numbers_take_the_first_season() {
        let r = anime::parse("Example Anime S2 - 03v2 [1080p].mkv");
        let (season, episodes) = file_numbers(&r);
        assert_eq!(season, Some(Season::new(2)));
        assert_eq!(episodes.map(|e| e.to_string()), Some("3".to_owned()));
        assert_eq!(file_numbers(&AnimeRelease::default()), (None, None));
    }
}
